//! Multi-core x86_64 SMP bringup (Limine MP), per-CPU APIC timer/IPI accounting, and parallel AP worker pool.

use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use limine::mp::Cpu;
use limine::response::MpResponse;

use crate::arch::{apic, cpu, gdt, idt, pit};
use crate::crypto::sha256;
use crate::mem::vmm;

pub const MAX_CPUS: usize = 16;

struct CpuSlot {
    online: AtomicBool,
    is_bsp: AtomicBool,
    acpi_id: AtomicU32,
    lapic_id: AtomicU32,
    apic_ticks: AtomicU64,
    ipis: AtomicU64,
    jobs: AtomicU64,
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
        }
    }
}

/// Public snapshot of a single CPU core's live SMP counters.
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
}

/// Aggregate SMP cluster status.
#[derive(Clone, Copy)]
pub struct SmpSummary {
    pub total_cpus: usize,
    pub online_cpus: usize,
    pub bsp_lapic_id: u32,
    pub total_ipis: u64,
    pub total_jobs: u64,
}

static CPUS: [CpuSlot; MAX_CPUS] = [const { CpuSlot::new() }; MAX_CPUS];
static TOTAL_CPUS: AtomicUsize = AtomicUsize::new(1);
static ONLINE_CPUS: AtomicUsize = AtomicUsize::new(1);
static BSP_LAPIC_ID: AtomicU32 = AtomicU32::new(0);
static BSP_CR3: AtomicU64 = AtomicU64::new(0);

// Lock-free parallel compute job table (1 slot per AP core for benchmark/hash offloading)
static JOB_PENDING: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static JOB_DONE: [AtomicBool; MAX_CPUS] = [const { AtomicBool::new(false) }; MAX_CPUS];
static JOB_SEED: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];
static JOB_RESULT: [AtomicU64; MAX_CPUS] = [const { AtomicU64::new(0) }; MAX_CPUS];

fn compute_worker_hash(seed: u64) -> u64 {
    let mut state = seed.to_le_bytes();
    for _ in 0..64 {
        let d = sha256::digest(&state);
        state.copy_from_slice(&d[0..8]);
    }
    u64::from_le_bytes(state)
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
        if slot_idx < MAX_CPUS && JOB_PENDING[slot_idx].swap(false, Ordering::AcqRel) {
            let seed = JOB_SEED[slot_idx].load(Ordering::Acquire);
            let res = compute_worker_hash(seed);
            JOB_RESULT[slot_idx].store(res, Ordering::Release);
            CPUS[slot_idx].jobs.fetch_add(1, Ordering::Relaxed);
            JOB_DONE[slot_idx].store(true, Ordering::Release);
            continue;
        }
        cpu::cli();
        if slot_idx >= MAX_CPUS || !JOB_PENDING[slot_idx].load(Ordering::Acquire) {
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

/// Brings up all Application Processors via Limine MP, sends hardware IPIs, and verifies parallel execution.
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

    // Populate BSP in slot 0 and dispatch every AP into slots 1..count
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

    // Wait up to 500 ms (50 PIT ticks) for all AP cores to come online
    let start = pit::ticks();
    while ONLINE_CPUS.load(Ordering::Acquire) < count {
        if pit::ticks().wrapping_sub(start) >= 50 {
            break;
        }
        core::hint::spin_loop();
    }

    // Broadcast a real hardware IPI (Vector 0x41) to every online AP core and verify receipt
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
            let seed = 0x574D_4F53_0019_0000u64 ^ (i as u64) ^ t0;
            JOB_DONE[i].store(false, Ordering::Release);
            JOB_SEED[i].store(seed, Ordering::Release);
            JOB_PENDING[i].store(true, Ordering::Release);
            let lid = CPUS[i].lapic_id.load(Ordering::Acquire);
            apic::send_ipi(lid, apic::VEC_SMP_IPI);
            dispatched.push((i, seed));
        }
    }

    // BSP also performs its own shard concurrently
    let bsp_seed = 0x574D_4F53_0019_0000u64 ^ t0;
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

fn total_ipis() -> u64 {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let mut sum = 0u64;
    for i in 0..n {
        sum = sum.saturating_add(CPUS[i].ipis.load(Ordering::Relaxed));
    }
    sum
}

/// Returns aggregate SMP online core count, IPI total, and completed AP worker jobs.
pub fn summary() -> SmpSummary {
    let n = TOTAL_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    let mut ipis = 0u64;
    let mut jobs = 0u64;
    for i in 0..n {
        ipis = ipis.saturating_add(CPUS[i].ipis.load(Ordering::Relaxed));
        jobs = jobs.saturating_add(CPUS[i].jobs.load(Ordering::Relaxed));
    }
    SmpSummary {
        total_cpus: n,
        online_cpus: ONLINE_CPUS.load(Ordering::Acquire),
        bsp_lapic_id: BSP_LAPIC_ID.load(Ordering::Acquire),
        total_ipis: ipis,
        total_jobs: jobs,
    }
}

/// Returns live per-core SMP telemetry for all discovered CPUs.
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
        });
    }
    out
}
