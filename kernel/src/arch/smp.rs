//! Multi-core x86_64 SMP bringup (Limine MP), per-CPU APIC timer/IPI accounting,
//! and Lock-Free Per-CPU Runqueues with cross-core Work Stealing.

use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use limine::mp::Cpu;
use limine::response::MpResponse;

use crate::arch::{apic, cpu, gdt, idt, pit, sync};
use crate::crypto::sha256;
use crate::mem::vmm;

pub const MAX_CPUS: usize = 16;
const RUNQ_CAP: usize = 8; // per-CPU lock-free ring buffer capacity (power of 2)
const RUNQ_MASK: usize = RUNQ_CAP - 1;
const MAX_BATCH_RESULTS: usize = 32;

/// Work item kind dispatched across per-CPU SMP runqueues.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SmpJobKind {
    Sha256Mix = 1,
    PipeChecksum = 2,
}

struct PerCpuRunq {
    head: AtomicUsize,
    tail: AtomicUsize,
    slot_ready: [AtomicBool; RUNQ_CAP],
    slot_kind: [AtomicU8; RUNQ_CAP],
    slot_seed: [AtomicU64; RUNQ_CAP],
    slot_batch_idx: [AtomicUsize; RUNQ_CAP],
}

impl PerCpuRunq {
    const fn new() -> Self {
        Self {
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            slot_ready: [const { AtomicBool::new(false) }; RUNQ_CAP],
            slot_kind: [const { AtomicU8::new(0) }; RUNQ_CAP],
            slot_seed: [const { AtomicU64::new(0) }; RUNQ_CAP],
            slot_batch_idx: [const { AtomicUsize::new(usize::MAX) }; RUNQ_CAP],
        }
    }

    fn push(&self, kind: SmpJobKind, seed: u64, batch_idx: usize) -> bool {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= RUNQ_CAP {
            return false;
        }
        let pos = tail & RUNQ_MASK;
        if self.slot_ready[pos].load(Ordering::Acquire) {
            return false;
        }
        self.slot_kind[pos].store(kind as u8, Ordering::Relaxed);
        self.slot_seed[pos].store(seed, Ordering::Relaxed);
        self.slot_batch_idx[pos].store(batch_idx, Ordering::Relaxed);
        self.slot_ready[pos].store(true, Ordering::Release);
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        true
    }

    fn pop(&self) -> Option<(u8, u64, usize)> {
        loop {
            let head = self.head.load(Ordering::Acquire);
            let tail = self.tail.load(Ordering::Acquire);
            if head == tail {
                return None;
            }
            let pos = head & RUNQ_MASK;
            if !self.slot_ready[pos].load(Ordering::Acquire) {
                return None;
            }
            if self
                .head
                .compare_exchange_weak(head, head.wrapping_add(1), Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                let kind = self.slot_kind[pos].load(Ordering::Relaxed);
                let seed = self.slot_seed[pos].load(Ordering::Relaxed);
                let bidx = self.slot_batch_idx[pos].load(Ordering::Relaxed);
                self.slot_ready[pos].store(false, Ordering::Release);
                return Some((kind, seed, bidx));
            }
            core::hint::spin_loop();
        }
    }

    fn len(&self) -> usize {
        let tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        tail.wrapping_sub(head).min(RUNQ_CAP)
    }
}

struct CpuSlot {
    online: AtomicBool,
    is_bsp: AtomicBool,
    acpi_id: AtomicU32,
    lapic_id: AtomicU32,
    apic_ticks: AtomicU64,
    ipis: AtomicU64,
    jobs: AtomicU64,
    steals: AtomicU64,
}

impl CpuSlot {
    const fn new() -> Self {
        Self {
            online: AtomicBool::new(false),
            is_bsp: AtomicBool::new(false),
            acpi_id: AtomicU32::new(0),
            lapic_id: AtomicU32::new(0),
            apic_ticks: AtomicU64::new(0),
            ipis: AtomicU64::new(0),
            jobs: AtomicU64::new(0),
            steals: AtomicU64::new(0),
        }
    }
}

/// Public snapshot of a single CPU core's live SMP & per-CPU runqueue counters.
#[derive(Clone, Copy)]
pub struct CpuInfo {
    pub index: usize,
    pub acpi_id: u32,
    pub lapic_id: u32,
    pub is_bsp: bool,
    pub online: bool,
    pub apic_ticks: u64,
    pub ipis: u64,
    pub jobs: u64,
    pub steals: u64,
    pub runq_depth: usize,
}

/// Aggregate SMP cluster status.
#[derive(Clone, Copy)]
pub struct SmpSummary {
    pub total_cpus: usize,
    pub online_cpus: usize,
    pub bsp_lapic_id: u32,
    pub total_ipis: u64,
    pub total_jobs: u64,
    pub total_steals: u64,
}

/// Cache-line-aligned per-CPU kernel descriptor (up to 16 CPUs, indexed by LAPIC ID).
#[repr(C, align(64))]
pub struct PerCpuData {
    pub lapic_id: AtomicU32,
    pub cpu_slot: AtomicU32,
    pub online: AtomicBool,
    pub is_bsp: AtomicBool,
    pub need_resched: AtomicBool,
    pub current_tid: AtomicU32,
    pub kernel_stack_top: AtomicU64,
    pub ticks: AtomicU64,
    pub resched_ipis: AtomicU64,
    pub resched_sent: AtomicU64,
    pub runq_enqueued: AtomicU64,
    pub runq_executed: AtomicU64,
    pub steals: AtomicU64,
    pub idle_halts: AtomicU64,
}

impl PerCpuData {
    const fn new() -> Self {
        Self {
            lapic_id: AtomicU32::new(0),
            cpu_slot: AtomicU32::new(0),
            online: AtomicBool::new(false),
            is_bsp: AtomicBool::new(false),
            need_resched: AtomicBool::new(false),
            current_tid: AtomicU32::new(0),
            kernel_stack_top: AtomicU64::new(0),
            ticks: AtomicU64::new(0),
            resched_ipis: AtomicU64::new(0),
            resched_sent: AtomicU64::new(0),
            runq_enqueued: AtomicU64::new(0),
            runq_executed: AtomicU64::new(0),
            steals: AtomicU64::new(0),
            idle_halts: AtomicU64::new(0),
        }
    }

    /// Captures a plain-value snapshot of this CPU's live per-CPU counters.
    #[allow(dead_code)]
    pub fn snapshot(&self) -> PerCpuSnapshot {
        PerCpuSnapshot {
            lapic_id: self.lapic_id.load(Ordering::Relaxed),
            cpu_slot: self.cpu_slot.load(Ordering::Relaxed),
            online: self.online.load(Ordering::Acquire),
            is_bsp: self.is_bsp.load(Ordering::Relaxed),
            need_resched: self.need_resched.load(Ordering::Acquire),
            current_tid: self.current_tid.load(Ordering::Relaxed),
            kernel_stack_top: self.kernel_stack_top.load(Ordering::Relaxed),
            ticks: self.ticks.load(Ordering::Relaxed),
            resched_ipis: self.resched_ipis.load(Ordering::Relaxed),
            resched_sent: self.resched_sent.load(Ordering::Relaxed),
            runq_enqueued: self.runq_enqueued.load(Ordering::Relaxed),
            runq_executed: self.runq_executed.load(Ordering::Relaxed),
            steals: self.steals.load(Ordering::Relaxed),
            idle_halts: self.idle_halts.load(Ordering::Relaxed),
        }
    }
}

/// Non-atomic snapshot of a [`PerCpuData`] descriptor for shell diagnostics and telemetry.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PerCpuSnapshot {
    pub lapic_id: u32,
    pub cpu_slot: u32,
    pub online: bool,
    pub is_bsp: bool,
    pub need_resched: bool,
    pub current_tid: u32,
    pub kernel_stack_top: u64,
    pub ticks: u64,
    pub resched_ipis: u64,
    pub resched_sent: u64,
    pub runq_enqueued: u64,
    pub runq_executed: u64,
    pub steals: u64,
    pub idle_halts: u64,
}

static CPUS: [CpuSlot; MAX_CPUS] = [const { CpuSlot::new() }; MAX_CPUS];
static PER_CPU: [PerCpuData; MAX_CPUS] = [const { PerCpuData::new() }; MAX_CPUS];
static RUNQS: [PerCpuRunq; MAX_CPUS] = [const { PerCpuRunq::new() }; MAX_CPUS];
static TOTAL_CPUS: AtomicUsize = AtomicUsize::new(1);
static ONLINE_CPUS: AtomicUsize = AtomicUsize::new(1);
static BSP_LAPIC_ID: AtomicU32 = AtomicU32::new(0);
static BSP_CR3: AtomicU64 = AtomicU64::new(0);

// Multi-core work-stealing stress benchmark state (guarded against overlapping runs).
static STRESS_BUSY: AtomicBool = AtomicBool::new(false);
static STRESS_ACTIVE: AtomicBool = AtomicBool::new(false);
static STRESS_INFLIGHT: AtomicUsize = AtomicUsize::new(0);
static STRESS_CHUNK_MAX: AtomicU64 = AtomicU64::new(16);
static STRESS_COMPLETED: AtomicU64 = AtomicU64::new(0);
static STRESS_USED_MASK: AtomicU32 = AtomicU32::new(0);
static STRESS_REMAINING: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static STRESS_ACCUM: sync::TicketSpinLock<u64> =
    sync::TicketSpinLock::with_level(0, sync::LOCK_LEVEL_SCHED, "smp_stress_accum");
static STRESS_RW_STATE: sync::RwSpinLock<u64> =
    sync::RwSpinLock::with_level(0, sync::LOCK_LEVEL_LEAF, "smp_stress_rw");

#[inline]
fn per_cpu_index(lapic_id: u32) -> usize {
    (lapic_id as usize) & (MAX_CPUS - 1)
}

#[inline]
fn current_rsp() -> u64 {
    let rsp: u64;
    unsafe {
        asm!("mov {}, rsp", out(reg) rsp, options(nomem, nostack, preserves_flags));
    }
    rsp
}

/// Returns the [`PerCpuData`] descriptor indexed by hardware `lapic_id`.
#[allow(dead_code)]
#[inline]
pub fn per_cpu(lapic_id: u32) -> &'static PerCpuData {
    &PER_CPU[per_cpu_index(lapic_id)]
}

/// Returns the calling CPU's [`PerCpuData`] descriptor.
#[allow(dead_code)]
#[inline]
pub fn current_per_cpu() -> &'static PerCpuData {
    per_cpu(apic::lapic_id())
}

/// Returns a [`PerCpuSnapshot`] for the CPU with hardware `lapic_id`.
#[allow(dead_code)]
pub fn per_cpu_snapshot(lapic_id: u32) -> PerCpuSnapshot {
    per_cpu(lapic_id).snapshot()
}

/// Sends a hardware reschedule IPI (vector `0xF1`) to `dest_lapic_id`.
#[allow(dead_code)]
pub fn send_reschedule_ipi(dest_lapic_id: u32) {
    let sender_idx = per_cpu_index(apic::lapic_id());
    PER_CPU[sender_idx]
        .resched_sent
        .fetch_add(1, Ordering::Relaxed);
    apic::send_reschedule_ipi(dest_lapic_id);
}

/// Broadcasts a hardware reschedule IPI (vector `0xF1`) to every online peer CPU.
/// Returns the number of remote CPUs signaled.
#[allow(dead_code)]
pub fn broadcast_reschedule_ipi() -> u32 {
    let my_lid = apic::lapic_id();
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let mut sent = 0u32;
    for i in 0..n {
        if CPUS[i].online.load(Ordering::Acquire) {
            let target = CPUS[i].lapic_id.load(Ordering::Acquire);
            if target != my_lid {
                send_reschedule_ipi(target);
                sent = sent.saturating_add(1);
            }
        }
    }
    sent
}

/// Returns total reschedule IPIs (`0xF1`) received across all CPUs.
#[allow(dead_code)]
pub fn total_resched_ipis() -> u64 {
    let mut sum = 0u64;
    for slot in &PER_CPU {
        sum = sum.saturating_add(slot.resched_ipis.load(Ordering::Relaxed));
    }
    sum
}

// Lock-free parallel compute job table (1 slot per AP core for benchmark/hash offloading)
static JOB_PENDING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static JOB_DONE: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static JOB_SEED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static JOB_RESULT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

// Per-CPU Runqueue batch completion slots
static BATCH_DONE: [AtomicBool; MAX_BATCH_RESULTS] =
    [const { AtomicBool::new(false) }; MAX_BATCH_RESULTS];
static BATCH_RESULT: [AtomicU64; MAX_BATCH_RESULTS] =
    [const { AtomicU64::new(0) }; MAX_BATCH_RESULTS];
static BATCH_CPU: [AtomicUsize; MAX_BATCH_RESULTS] =
    [const { AtomicUsize::new(0) }; MAX_BATCH_RESULTS];

fn compute_worker_hash(seed: u64) -> u64 {
    let mut state = seed.to_le_bytes();
    for _ in 0..64 {
        let d = sha256::digest(&state);
        state.copy_from_slice(&d[0..8]);
    }
    u64::from_le_bytes(state)
}

fn execute_runq_item(slot_idx: usize, kind: u8, seed: u64, batch_idx: usize, stolen: bool) {
    let res = if kind == SmpJobKind::PipeChecksum as u8 {
        compute_worker_hash(seed ^ 0xA5A5_5A5A_2000_0000)
    } else {
        compute_worker_hash(seed)
    };
    if slot_idx < MAX_CPUS {
        CPUS[slot_idx].jobs.fetch_add(1, Ordering::Relaxed);
        let pcpu = &PER_CPU[per_cpu_index(CPUS[slot_idx].lapic_id.load(Ordering::Relaxed))];
        pcpu.runq_executed.fetch_add(1, Ordering::Relaxed);
        if stolen {
            CPUS[slot_idx].steals.fetch_add(1, Ordering::Relaxed);
            pcpu.steals.fetch_add(1, Ordering::Relaxed);
        }
    }
    if batch_idx < MAX_BATCH_RESULTS {
        BATCH_RESULT[batch_idx].store(res, Ordering::Release);
        BATCH_CPU[batch_idx].store(slot_idx, Ordering::Release);
        BATCH_DONE[batch_idx].store(true, Ordering::Release);
    }
}

fn try_steal_from_peers(my_slot: usize) -> Option<(u8, u64, usize)> {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    for off in 1..n {
        let victim = (my_slot + off) % n;
        if let Some(item) = RUNQS[victim].pop() {
            return Some(item);
        }
    }
    None
}

fn find_slot_by_lapic(lapic: u32) -> Option<usize> {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    for i in 0..n {
        if CPUS[i].online.load(Ordering::Acquire) && CPUS[i].lapic_id.load(Ordering::Relaxed) == lapic {
            return Some(i);
        }
    }
    None
}

fn take_stress_from(bucket: usize, max_take: u64) -> u64 {
    loop {
        let avail = STRESS_REMAINING[bucket].load(Ordering::Acquire);
        if avail == 0 {
            return 0;
        }
        let take = avail.min(max_take);
        if STRESS_REMAINING[bucket]
            .compare_exchange_weak(avail, avail - take, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            return take;
        }
        core::hint::spin_loop();
    }
}

fn pop_stress_chunk(my_slot: usize) -> Option<(u64, bool)> {
    let chunk_max = STRESS_CHUNK_MAX.load(Ordering::Acquire).max(1);
    if my_slot < MAX_CPUS {
        let local = take_stress_from(my_slot, chunk_max);
        if local > 0 {
            return Some((local, false));
        }
    }
    let n = TOTAL_CPUS.load(Ordering::Acquire).clamp(1, MAX_CPUS);
    for off in 1..n {
        let victim = (my_slot + off) % n;
        let avail = STRESS_REMAINING[victim].load(Ordering::Acquire);
        if avail > 0 {
            let want = ((avail + 1) / 2).clamp(1, chunk_max);
            let stolen = take_stress_from(victim, want);
            if stolen > 0 {
                return Some((stolen, true));
            }
        }
    }
    None
}

fn run_stress_worker(my_slot: usize) -> bool {
    let lid = if my_slot < MAX_CPUS {
        CPUS[my_slot].lapic_id.load(Ordering::Relaxed)
    } else {
        apic::lapic_id()
    };
    let pcpu = &PER_CPU[per_cpu_index(lid)];
    let mut did_work = false;

    while STRESS_ACTIVE.load(Ordering::Acquire) {
        let Some((k, stolen)) = pop_stress_chunk(my_slot) else {
            break;
        };
        did_work = true;

        let mut acc = (my_slot as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ k
            ^ 0x574D_4F53_0041_0000;
        for _ in 0..k {
            acc = acc
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            acc ^= acc >> 33;
        }

        // Concurrent multi-reader lookup (read guard drops before taking TicketSpinLock).
        let rw_snap = *STRESS_RW_STATE.read();

        // Fair FIFO TicketSpinLock + valid ascending nested hierarchy (SCHED=20 -> LEAF=100).
        {
            let mut guard = STRESS_ACCUM.lock();
            *guard = guard.wrapping_add(acc ^ rw_snap);
            if (*guard & 0x7) == 0 {
                let mut rw = STRESS_RW_STATE.write();
                *rw = rw.wrapping_add(k);
            }
        }

        if my_slot < MAX_CPUS {
            STRESS_USED_MASK.fetch_or(1u32 << my_slot, Ordering::Relaxed);
            CPUS[my_slot].jobs.fetch_add(1, Ordering::Relaxed);
            pcpu.runq_executed.fetch_add(1, Ordering::Relaxed);
            if stolen {
                CPUS[my_slot].steals.fetch_add(1, Ordering::Relaxed);
                pcpu.steals.fetch_add(1, Ordering::Relaxed);
            }
        }
        STRESS_COMPLETED.fetch_add(k, Ordering::AcqRel);
    }
    did_work
}

unsafe extern "C" fn ap_entry(cpu_info: &Cpu) -> ! {
    cpu::cli();

    // Synchronize CR3 to BSP's kernel page tables (guaranteed fresh TLB with LAPIC MMIO mapped)
    let cr3 = BSP_CR3.load(Ordering::Acquire);
    if cr3 != 0 {
        unsafe {
            asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
        }
    }

    gdt::load_ap_gdt();
    idt::load_idtr();
    cpu::init_ap_hardening();
    apic::enable_local_apic();

    let slot_idx = cpu_info.extra.load(Ordering::Acquire) as usize;
    if slot_idx < MAX_CPUS {
        CPUS[slot_idx].acpi_id.store(cpu_info.id, Ordering::Release);
        CPUS[slot_idx].lapic_id.store(cpu_info.lapic_id, Ordering::Release);
        CPUS[slot_idx].is_bsp.store(false, Ordering::Release);
        CPUS[slot_idx].online.store(true, Ordering::Release);
    }
    let ap_pcpu = &PER_CPU[per_cpu_index(cpu_info.lapic_id)];
    ap_pcpu.lapic_id.store(cpu_info.lapic_id, Ordering::Release);
    ap_pcpu.cpu_slot.store(slot_idx as u32, Ordering::Release);
    ap_pcpu.is_bsp.store(false, Ordering::Release);
    ap_pcpu
        .kernel_stack_top
        .store(current_rsp(), Ordering::Release);
    ap_pcpu.online.store(true, Ordering::Release);
    ONLINE_CPUS.fetch_add(1, Ordering::AcqRel);

    apic::start_ap_periodic_timer();
    cpu::sti();

    loop {
        if STRESS_ACTIVE.load(Ordering::Acquire) {
            STRESS_INFLIGHT.fetch_add(1, Ordering::AcqRel);
            let did_work = if STRESS_ACTIVE.load(Ordering::Acquire) {
                run_stress_worker(slot_idx)
            } else {
                false
            };
            STRESS_INFLIGHT.fetch_sub(1, Ordering::AcqRel);
            if !did_work {
                core::hint::spin_loop();
            }
            continue;
        }
        if slot_idx < MAX_CPUS {
            // 1. Direct benchmark shard
            if JOB_PENDING[slot_idx].swap(false, Ordering::AcqRel) {
                let seed = JOB_SEED[slot_idx].load(Ordering::Acquire);
                let res = compute_worker_hash(seed);
                JOB_RESULT[slot_idx].store(res, Ordering::Release);
                CPUS[slot_idx].jobs.fetch_add(1, Ordering::Relaxed);
                JOB_DONE[slot_idx].store(true, Ordering::Release);
                continue;
            }
            // 2. Local Per-CPU Runqueue
            if let Some((kind, seed, bidx)) = RUNQS[slot_idx].pop() {
                execute_runq_item(slot_idx, kind, seed, bidx, false);
                continue;
            }
            // 3. Cross-core Work Stealing from overloaded sibling CPUs
            if let Some((kind, seed, bidx)) = try_steal_from_peers(slot_idx) {
                execute_runq_item(slot_idx, kind, seed, bidx, true);
                continue;
            }
        }
        cpu::cli();
        let has_work = (slot_idx < MAX_CPUS
            && (JOB_PENDING[slot_idx].load(Ordering::Acquire) || RUNQS[slot_idx].len() > 0))
            || STRESS_ACTIVE.load(Ordering::Acquire)
            || ap_pcpu.need_resched.swap(false, Ordering::AcqRel);
        if !has_work {
            ap_pcpu.idle_halts.fetch_add(1, Ordering::Relaxed);
            cpu::sti_and_hlt();
        } else {
            cpu::sti();
        }
    }
}

/// Called from IDT vector `64` (`0x40`) on each AP core's Local APIC periodic timer tick.
pub fn on_apic_timer_irq() {
    let lid = apic::lapic_id();
    PER_CPU[per_cpu_index(lid)]
        .ticks
        .fetch_add(1, Ordering::Relaxed);
    if let Some(idx) = find_slot_by_lapic(lid) {
        CPUS[idx].apic_ticks.fetch_add(1, Ordering::Relaxed);
    }
}

/// Called from IDT vector `65` (`0x41`) when a hardware SMP IPI arrives on an AP core.
pub fn on_ipi_irq() {
    let lid = apic::lapic_id();
    if let Some(idx) = find_slot_by_lapic(lid) {
        CPUS[idx].ipis.fetch_add(1, Ordering::Relaxed);
    }
}

/// Called from IDT vector `241` (`0xF1`) when a hardware reschedule IPI arrives on a CPU core.
pub fn on_reschedule_ipi() {
    let lid = apic::lapic_id();
    let pcpu = &PER_CPU[per_cpu_index(lid)];
    pcpu.resched_ipis.fetch_add(1, Ordering::Relaxed);
    pcpu.need_resched.store(true, Ordering::Release);
    if let Some(idx) = find_slot_by_lapic(lid) {
        CPUS[idx].ipis.fetch_add(1, Ordering::Relaxed);
    }
}

/// Brings up all Application Processors via Limine MP, sends hardware IPIs, and verifies online cores.
pub fn init(mp_resp: Option<&MpResponse>) -> SmpSummary {
    let bsp_cr3 = vmm::kernel_cr3();
    BSP_CR3.store(bsp_cr3, Ordering::Release);

    let Some(mp) = mp_resp else {
        let lid = apic::lapic_id();
        BSP_LAPIC_ID.store(lid, Ordering::Release);
        TOTAL_CPUS.store(1, Ordering::Release);
        ONLINE_CPUS.store(1, Ordering::Release);
        CPUS[0].acpi_id.store(0, Ordering::Release);
        CPUS[0].lapic_id.store(lid, Ordering::Release);
        CPUS[0].is_bsp.store(true, Ordering::Release);
        CPUS[0].online.store(true, Ordering::Release);
        let bsp_pcpu = &PER_CPU[per_cpu_index(lid)];
        bsp_pcpu.lapic_id.store(lid, Ordering::Release);
        bsp_pcpu.cpu_slot.store(0, Ordering::Release);
        bsp_pcpu.is_bsp.store(true, Ordering::Release);
        bsp_pcpu
            .kernel_stack_top
            .store(current_rsp(), Ordering::Release);
        bsp_pcpu.online.store(true, Ordering::Release);
        return summary();
    };

    let bsp_lid = mp.bsp_lapic_id();
    BSP_LAPIC_ID.store(bsp_lid, Ordering::Release);

    let cpu_list = mp.cpus();
    let count = cpu_list.len().clamp(1, MAX_CPUS);
    TOTAL_CPUS.store(count, Ordering::Release);
    ONLINE_CPUS.store(1, Ordering::Release);

    let mut next_ap_slot = 1usize;
    let mut bsp_set = false;
    for c in cpu_list.iter().take(MAX_CPUS) {
        if c.lapic_id == bsp_lid && !bsp_set {
            bsp_set = true;
            CPUS[0].acpi_id.store(c.id, Ordering::Release);
            CPUS[0].lapic_id.store(c.lapic_id, Ordering::Release);
            CPUS[0].is_bsp.store(true, Ordering::Release);
            CPUS[0].online.store(true, Ordering::Release);
        } else if next_ap_slot < MAX_CPUS {
            let slot = next_ap_slot;
            next_ap_slot += 1;
            c.extra.store(slot as u64, Ordering::Release);
            c.goto_address.write(ap_entry);
        }
    }

    if !bsp_set {
        CPUS[0].lapic_id.store(bsp_lid, Ordering::Release);
        CPUS[0].is_bsp.store(true, Ordering::Release);
        CPUS[0].online.store(true, Ordering::Release);
    }
    let bsp_pcpu = &PER_CPU[per_cpu_index(bsp_lid)];
    bsp_pcpu.lapic_id.store(bsp_lid, Ordering::Release);
    bsp_pcpu.cpu_slot.store(0, Ordering::Release);
    bsp_pcpu.is_bsp.store(true, Ordering::Release);
    bsp_pcpu
        .kernel_stack_top
        .store(current_rsp(), Ordering::Release);
    bsp_pcpu.online.store(true, Ordering::Release);

    let start = pit::ticks();
    while ONLINE_CPUS.load(Ordering::Acquire) < count {
        if pit::ticks().wrapping_sub(start) >= 50 {
            break;
        }
        core::hint::spin_loop();
    }

    let mut ap_count = 0u64;
    for i in 1..count {
        if CPUS[i].online.load(Ordering::Acquire) {
            let target = CPUS[i].lapic_id.load(Ordering::Acquire);
            apic::send_ipi(target, apic::VEC_SMP_IPI);
            ap_count += 1;
        }
    }
    if ap_count > 0 {
        let ipi_start = pit::ticks();
        while total_ipis() < ap_count {
            if pit::ticks().wrapping_sub(ipi_start) >= 30 {
                break;
            }
            core::hint::spin_loop();
        }
    }

    summary()
}

/// Runs a parallel SHA-256 compute workload across all online AP cores (and BSP), verifying exact results.
pub fn parallel_benchmark() -> (usize, u64, bool) {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let mut dispatched: Vec<(usize, u64)> = Vec::new();
    let t0 = pit::ticks();

    for i in 1..n {
        if CPUS[i].online.load(Ordering::Acquire) {
            let seed = 0x574D_4F53_0020_0000u64 ^ (i as u64) ^ t0;
            JOB_DONE[i].store(false, Ordering::Release);
            JOB_SEED[i].store(seed, Ordering::Release);
            JOB_PENDING[i].store(true, Ordering::Release);
            let lid = CPUS[i].lapic_id.load(Ordering::Acquire);
            apic::send_ipi(lid, apic::VEC_SMP_IPI);
            dispatched.push((i, seed));
        }
    }

    let bsp_seed = 0x574D_4F53_0020_0000u64 ^ t0;
    let bsp_res = compute_worker_hash(bsp_seed);
    CPUS[0].jobs.fetch_add(1, Ordering::Relaxed);

    let mut all_ok = bsp_res != 0;
    let deadline = pit::ticks().wrapping_add(100);
    for &(slot, seed) in &dispatched {
        while !JOB_DONE[slot].load(Ordering::Acquire) {
            if pit::ticks().wrapping_sub(deadline) < 0x8000_0000 {
                all_ok = false;
                break;
            }
            core::hint::spin_loop();
        }
        if JOB_DONE[slot].load(Ordering::Acquire) {
            let got = JOB_RESULT[slot].load(Ordering::Acquire);
            let expected = compute_worker_hash(seed);
            if got != expected {
                all_ok = false;
            }
        }
    }

    let elapsed_ms = pit::ticks().wrapping_sub(t0) * 10;
    (1 + dispatched.len(), elapsed_ms, all_ok)
}

/// Exercises the Per-CPU Lock-Free Runqueues + cross-core Work Stealing with 16 concurrent jobs.
/// Returns `(online_cpus, completed_jobs, distinct_cpus_used, steals_delta, elapsed_ms, all_ok)`.
pub fn run_per_cpu_runq_test() -> (usize, usize, usize, u64, u64, bool) {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let online = ONLINE_CPUS.load(Ordering::Acquire).max(1);
    let steals_before = total_steals();
    let t0 = pit::ticks();
    let job_count: usize = 16;

    let mut seeds = [0u64; 16];
    let mut kinds = [SmpJobKind::Sha256Mix; 16];

    for j in 0..job_count {
        BATCH_DONE[j].store(false, Ordering::Release);
        BATCH_RESULT[j].store(0, Ordering::Release);
        BATCH_CPU[j].store(0, Ordering::Release);
        seeds[j] = 0x2000_574D_4F53_0000u64 ^ ((j as u64).wrapping_mul(0x9E37_79B9)) ^ t0;
        kinds[j] = if (j & 1) == 0 {
            SmpJobKind::Sha256Mix
        } else {
            SmpJobKind::PipeChecksum
        };
    }

    // Skew initial placement onto CPU 0 & CPU 1 to exercise work-stealing across sibling APs.
    let mut queued_bsp = 0usize;
    for j in 0..job_count {
        let preferred = if online >= 2 {
            if j < 6 { 1 } else { j % online }
        } else {
            0
        };
        let mut pushed = false;
        for off in 0..online {
            let tgt = (preferred + off) % online;
            if CPUS[tgt].online.load(Ordering::Acquire) && RUNQS[tgt].push(kinds[j], seeds[j], j) {
                pushed = true;
                let lid = CPUS[tgt].lapic_id.load(Ordering::Relaxed);
                PER_CPU[per_cpu_index(lid)]
                    .runq_enqueued
                    .fetch_add(1, Ordering::Relaxed);
                if tgt == 0 {
                    queued_bsp += 1;
                }
                break;
            }
        }
        if !pushed {
            // Single-core or full-queue fallback: execute synchronously on BSP.
            execute_runq_item(0, kinds[j] as u8, seeds[j], j, false);
        }
    }

    // Wake every online AP core via real hardware IPI so idle cores pop & steal immediately.
    for i in 1..n {
        if CPUS[i].online.load(Ordering::Acquire) {
            apic::send_ipi(CPUS[i].lapic_id.load(Ordering::Acquire), apic::VEC_SMP_IPI);
        }
    }

    // BSP drains its own local runqueue and steals remaining work if APs are busy.
    let _ = queued_bsp;
    let deadline = pit::ticks().wrapping_add(150);
    loop {
        if let Some((kind, seed, bidx)) = RUNQS[0].pop() {
            execute_runq_item(0, kind, seed, bidx, false);
            continue;
        }
        let mut done_cnt = 0usize;
        for j in 0..job_count {
            if BATCH_DONE[j].load(Ordering::Acquire) {
                done_cnt += 1;
            }
        }
        if done_cnt >= job_count {
            break;
        }
        if let Some((kind, seed, bidx)) = try_steal_from_peers(0) {
            execute_runq_item(0, kind, seed, bidx, true);
            continue;
        }
        if pit::ticks().wrapping_sub(deadline) < 0x8000_0000 {
            break;
        }
        core::hint::spin_loop();
    }

    let mut completed = 0usize;
    let mut all_ok = true;
    let mut used_mask: u32 = 0;
    for j in 0..job_count {
        if BATCH_DONE[j].load(Ordering::Acquire) {
            completed += 1;
            let got = BATCH_RESULT[j].load(Ordering::Acquire);
            let expected = if kinds[j] == SmpJobKind::PipeChecksum {
                compute_worker_hash(seeds[j] ^ 0xA5A5_5A5A_2000_0000)
            } else {
                compute_worker_hash(seeds[j])
            };
            if got != expected {
                all_ok = false;
            }
            let c = BATCH_CPU[j].load(Ordering::Acquire);
            if c < 32 {
                used_mask |= 1u32 << c;
            }
        } else {
            all_ok = false;
        }
    }

    let steals_delta = total_steals().saturating_sub(steals_before);
    let elapsed_ms = pit::ticks().wrapping_sub(t0) * 10;
    (
        online,
        completed,
        used_mask.count_ones() as usize,
        steals_delta,
        elapsed_ms,
        all_ok && completed == job_count,
    )
}

/// Runs a multi-core work-stealing parallel stress benchmark across all online CPUs, exercising
/// reschedule IPIs (`0xF1`), per-CPU work stealing, `TicketSpinLock`, and `RwSpinLock`.
/// Returns `(active_cpus, completed_ops, elapsed_ms)`.
#[allow(dead_code)]
pub fn smp_stress_bench(iterations: u64) -> (u32, u64, u64) {
    let online = ONLINE_CPUS.load(Ordering::Acquire).max(1);
    if iterations == 0 {
        return (online as u32, 0, 0);
    }
    if STRESS_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return (online as u32, 0, 0);
    }

    let target = iterations.min(1_000_000);
    let n = TOTAL_CPUS.load(Ordering::Acquire).clamp(1, MAX_CPUS);
    let chunk_max = (target / 64).clamp(1, 256);

    // Ensure no stale AP worker remains from an earlier run.
    let mut quiesce_spin = 0u32;
    while STRESS_INFLIGHT.load(Ordering::Acquire) > 0 && quiesce_spin < 100_000 {
        quiesce_spin += 1;
        core::hint::spin_loop();
    }

    for slot in &STRESS_REMAINING {
        slot.store(0, Ordering::Release);
    }
    STRESS_COMPLETED.store(0, Ordering::Release);
    STRESS_USED_MASK.store(0, Ordering::Release);
    STRESS_CHUNK_MAX.store(chunk_max, Ordering::Release);

    // Collect online slots and skew initial placement to trigger cross-core work stealing.
    let mut online_slots = [0usize; MAX_CPUS];
    let mut online_len = 0usize;
    online_slots[0] = 0;
    online_len += 1;
    for i in 1..n {
        if CPUS[i].online.load(Ordering::Acquire) && online_len < MAX_CPUS {
            online_slots[online_len] = i;
            online_len += 1;
        }
    }

    if online_len == 1 {
        STRESS_REMAINING[0].store(target, Ordering::Release);
        PER_CPU[per_cpu_index(CPUS[0].lapic_id.load(Ordering::Relaxed))]
            .runq_enqueued
            .fetch_add(1, Ordering::Relaxed);
    } else {
        let primary_ap = online_slots[1];
        let ap_share = (target / 2).max(1);
        let bsp_share = (target - ap_share) / 2;
        let tail_share = target - ap_share - bsp_share;

        STRESS_REMAINING[primary_ap].store(ap_share, Ordering::Release);
        STRESS_REMAINING[0].store(bsp_share, Ordering::Release);
        if online_len >= 3 {
            // Leave the last online AP empty so it immediately steals from overloaded peers.
            let mid_slot = online_slots[2];
            STRESS_REMAINING[mid_slot].store(tail_share, Ordering::Release);
        } else {
            STRESS_REMAINING[primary_ap].fetch_add(tail_share, Ordering::Release);
        }
        for &slot in &online_slots[..online_len] {
            if STRESS_REMAINING[slot].load(Ordering::Relaxed) > 0 {
                let lid = CPUS[slot].lapic_id.load(Ordering::Relaxed);
                PER_CPU[per_cpu_index(lid)]
                    .runq_enqueued
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    let t0 = pit::ticks();
    STRESS_ACTIVE.store(true, Ordering::Release);

    // Wake all online peer cores with hardware reschedule IPI (0xF1).
    let _ = broadcast_reschedule_ipi();

    // BSP joins the work-stealing pool and waits until all target iterations finish.
    let deadline = t0.wrapping_add(500);
    loop {
        let _ = run_stress_worker(0);
        if STRESS_COMPLETED.load(Ordering::Acquire) >= target {
            break;
        }
        if pit::ticks().wrapping_sub(deadline) < 0x8000_0000 {
            break;
        }
        core::hint::spin_loop();
    }

    STRESS_ACTIVE.store(false, Ordering::Release);

    // Wait for any in-flight AP worker to finish its current micro-chunk before releasing busy flag.
    let exit_deadline = pit::ticks().wrapping_add(100);
    while STRESS_INFLIGHT.load(Ordering::Acquire) > 0 {
        if pit::ticks().wrapping_sub(exit_deadline) < 0x8000_0000 {
            break;
        }
        core::hint::spin_loop();
    }

    let active_cpus = STRESS_USED_MASK.load(Ordering::Acquire).count_ones().max(1);
    let completed = STRESS_COMPLETED.load(Ordering::Acquire);
    let elapsed_ms = pit::ticks().wrapping_sub(t0) * 10;

    STRESS_BUSY.store(false, Ordering::Release);
    (active_cpus, completed, elapsed_ms)
}

fn total_ipis() -> u64 {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let mut sum = 0u64;
    for i in 0..n {
        sum = sum.saturating_add(CPUS[i].ipis.load(Ordering::Relaxed));
    }
    sum
}

fn total_steals() -> u64 {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let mut sum = 0u64;
    for i in 0..n {
        sum = sum.saturating_add(CPUS[i].steals.load(Ordering::Relaxed));
    }
    sum
}

/// Returns aggregate SMP online core count, IPI total, completed jobs, and cross-core work steals.
pub fn summary() -> SmpSummary {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let mut ipis = 0u64;
    let mut jobs = 0u64;
    let mut steals = 0u64;
    for i in 0..n {
        ipis = ipis.saturating_add(CPUS[i].ipis.load(Ordering::Relaxed));
        jobs = jobs.saturating_add(CPUS[i].jobs.load(Ordering::Relaxed));
        steals = steals.saturating_add(CPUS[i].steals.load(Ordering::Relaxed));
    }
    SmpSummary {
        total_cpus: n,
        online_cpus: ONLINE_CPUS.load(Ordering::Acquire),
        bsp_lapic_id: BSP_LAPIC_ID.load(Ordering::Acquire),
        total_ipis: ipis,
        total_jobs: jobs,
        total_steals: steals,
    }
}

/// Returns per-CPU live snapshots for `lscpu` and Activity Monitor.
pub fn cpus() -> Vec<CpuInfo> {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        out.push(CpuInfo {
            index: i,
            acpi_id: CPUS[i].acpi_id.load(Ordering::Relaxed),
            lapic_id: CPUS[i].lapic_id.load(Ordering::Relaxed),
            is_bsp: CPUS[i].is_bsp.load(Ordering::Relaxed),
            online: CPUS[i].online.load(Ordering::Acquire),
            apic_ticks: CPUS[i].apic_ticks.load(Ordering::Relaxed),
            ipis: CPUS[i].ipis.load(Ordering::Relaxed),
            jobs: CPUS[i].jobs.load(Ordering::Relaxed),
            steals: CPUS[i].steals.load(Ordering::Relaxed),
            runq_depth: RUNQS[i].len(),
        });
    }
    out
}
