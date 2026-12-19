//! Multi-core x86_64 SMP bringup (Limine MP), per-CPU APIC timer/IPI accounting,
//! and Lock-Free Per-CPU Runqueues with cross-core Work Stealing.

use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use limine::mp::Cpu;
use limine::response::MpResponse;

use crate::arch::{apic, cpu, gdt, idt, pit};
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

static CPUS: [CpuSlot; MAX_CPUS] = [const { CpuSlot::new() }; MAX_CPUS];
static RUNQS: [PerCpuRunq; MAX_CPUS] = [const { PerCpuRunq::new() }; MAX_CPUS];
static TOTAL_CPUS: AtomicUsize = AtomicUsize::new(1);
static ONLINE_CPUS: AtomicUsize = AtomicUsize::new(1);
static BSP_LAPIC_ID: AtomicU32 = AtomicU32::new(0);
static BSP_CR3: AtomicU64 = AtomicU64::new(0);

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
        if stolen {
            CPUS[slot_idx].steals.fetch_add(1, Ordering::Relaxed);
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
    ONLINE_CPUS.fetch_add(1, Ordering::AcqRel);

    apic::start_ap_periodic_timer();
    cpu::sti();

    loop {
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
        let has_work = slot_idx < MAX_CPUS
            && (JOB_PENDING[slot_idx].load(Ordering::Acquire) || RUNQS[slot_idx].len() > 0);
        if !has_work {
            cpu::sti_and_hlt();
        } else {
            cpu::sti();
        }
    }
}

/// Called from IDT vector `64` (`0x40`) on each AP core's Local APIC periodic timer tick.
pub fn on_apic_timer_irq() {
    let lid = apic::lapic_id();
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
