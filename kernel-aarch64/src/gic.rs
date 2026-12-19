//! ARM64 GICv2 Interrupt Controller & ARM Generic Virtual Timer (`PPI 27`).
//!
//! Targets QEMU `virt` (`GICD_BASE = 0x0800_0000`, `GICC_BASE = 0x0801_0000`) and
//! compatible ARMv8-A EL1 virtual machines. Architecture-specific MMIO and system
//! register accesses are gated under `#[cfg(target_arch = "aarch64")]` with a
//! deterministic register-level simulation model on non-AArch64 hosts for verification.

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// QEMU `virt` GICv2 Distributor MMIO base address.
#[allow(dead_code)]
pub const GICD_BASE: usize = 0x0800_0000;
/// QEMU `virt` GICv2 CPU Interface MMIO base address.
#[allow(dead_code)]
pub const GICC_BASE: usize = 0x0801_0000;
/// ARM Generic Virtual Timer Private Peripheral Interrupt (PPI 11 = INTID 27).
pub const IRQ_VTIMER: u32 = 27;
/// GICv2 spurious interrupt ID threshold (`INTID >= 1020` must not be EOI'd).
pub const IRQ_SPURIOUS_MIN: u32 = 1020;

// GICv2 Distributor register offsets (ARM IHI 0048B §4.3).
const GICD_CTLR: usize = 0x000;
const GICD_TYPER: usize = 0x004;
const GICD_ISENABLER0: usize = 0x100;
const GICD_IPRIORITYR: usize = 0x400;

// GICv2 CPU Interface register offsets (ARM IHI 0048B §4.4).
const GICC_CTLR: usize = 0x000;
const GICC_PMR: usize = 0x004;
const GICC_IAR: usize = 0x00C;
const GICC_EOIR: usize = 0x010;

// Timer control bits (`CNTV_CTL_EL0`).
const CNTV_CTL_ENABLE: u64 = 1 << 0;

static GIC_INITIALIZED: AtomicBool = AtomicBool::new(false);
static TICKS: AtomicU64 = AtomicU64::new(0);
static TIMER_HZ: AtomicU64 = AtomicU64::new(0);
static TIMER_FREQ_HZ: AtomicU64 = AtomicU64::new(0);
static TIMER_RELOAD: AtomicU64 = AtomicU64::new(0);

#[cfg(not(target_arch = "aarch64"))]
mod host_sim {
    use core::sync::atomic::{AtomicU32, AtomicU64};

    pub const SIM_CNTFRQ_HZ: u64 = 62_500_000;
    pub const SIM_GICD_TYPER: u32 = 0x0000_0007; // 256 supported interrupt lines

    pub static SIM_GICD_CTLR: AtomicU32 = AtomicU32::new(0);
    pub static SIM_GICD_ISENABLER0: AtomicU32 = AtomicU32::new(0);
    pub static SIM_GICD_IPRIORITYR_VTIMER: AtomicU32 = AtomicU32::new(0xFF00_0000);
    pub static SIM_GICC_CTLR: AtomicU32 = AtomicU32::new(0);
    pub static SIM_GICC_PMR: AtomicU32 = AtomicU32::new(0);
    pub static SIM_PENDING_IRQ: AtomicU32 = AtomicU32::new(1023);
    pub static SIM_LAST_EOI: AtomicU32 = AtomicU32::new(1023);
    pub static SIM_CNTV_TVAL: AtomicU64 = AtomicU64::new(0);
    pub static SIM_CNTV_CTL: AtomicU64 = AtomicU64::new(0);
    pub static SIM_CNTVCT: AtomicU64 = AtomicU64::new(0);
}

#[inline]
fn gicd_read(offset: usize) -> u32 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::ptr::read_volatile((GICD_BASE + offset) as *const u32)
    }
    #[cfg(not(target_arch = "aarch64"))]
    match offset {
        GICD_CTLR => host_sim::SIM_GICD_CTLR.load(Ordering::Acquire),
        GICD_TYPER => host_sim::SIM_GICD_TYPER,
        GICD_ISENABLER0 => host_sim::SIM_GICD_ISENABLER0.load(Ordering::Acquire),
        off if off == GICD_IPRIORITYR + ((IRQ_VTIMER as usize / 4) * 4) => {
            host_sim::SIM_GICD_IPRIORITYR_VTIMER.load(Ordering::Acquire)
        }
        _ => 0,
    }
}

#[inline]
fn gicd_write(offset: usize, val: u32) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::ptr::write_volatile((GICD_BASE + offset) as *mut u32, val);
    }
    #[cfg(not(target_arch = "aarch64"))]
    match offset {
        GICD_CTLR => host_sim::SIM_GICD_CTLR.store(val, Ordering::Release),
        GICD_ISENABLER0 => {
            host_sim::SIM_GICD_ISENABLER0.fetch_or(val, Ordering::AcqRel);
        }
        off if off == GICD_IPRIORITYR + ((IRQ_VTIMER as usize / 4) * 4) => {
            host_sim::SIM_GICD_IPRIORITYR_VTIMER.store(val, Ordering::Release);
        }
        _ => {}
    }
}

#[inline]
fn gicc_read(offset: usize) -> u32 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::ptr::read_volatile((GICC_BASE + offset) as *const u32)
    }
    #[cfg(not(target_arch = "aarch64"))]
    match offset {
        GICC_CTLR => host_sim::SIM_GICC_CTLR.load(Ordering::Acquire),
        GICC_PMR => host_sim::SIM_GICC_PMR.load(Ordering::Acquire),
        GICC_IAR => host_sim::SIM_PENDING_IRQ.swap(1023, Ordering::AcqRel),
        _ => 0,
    }
}

#[inline]
fn gicc_write(offset: usize, val: u32) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::ptr::write_volatile((GICC_BASE + offset) as *mut u32, val);
    }
    #[cfg(not(target_arch = "aarch64"))]
    match offset {
        GICC_CTLR => host_sim::SIM_GICC_CTLR.store(val, Ordering::Release),
        GICC_PMR => host_sim::SIM_GICC_PMR.store(val, Ordering::Release),
        GICC_EOIR => host_sim::SIM_LAST_EOI.store(val, Ordering::Release),
        _ => {}
    }
}

#[inline]
fn dsb_isb() {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", "isb", options(nostack));
    }
}

/// Reads the architectural counter frequency (`CNTFRQ_EL0`) in Hz.
#[allow(dead_code)]
pub fn read_cntfrq_el0() -> u64 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let freq: u64;
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
        freq
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        host_sim::SIM_CNTFRQ_HZ
    }
}

/// Reads the virtual counter (`CNTVCT_EL0`).
#[allow(dead_code)]
pub fn read_cntvct_el0() -> u64 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let cnt: u64;
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) cnt, options(nomem, nostack));
        cnt
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        host_sim::SIM_CNTVCT.load(Ordering::Relaxed)
    }
}

#[inline]
fn read_cntv_ctl_el0() -> u64 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let ctl: u64;
        core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) ctl, options(nomem, nostack));
        ctl
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        host_sim::SIM_CNTV_CTL.load(Ordering::Acquire)
    }
}

#[inline]
fn write_cntv_tval_el0(tval: u64) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!(
            "msr cntv_tval_el0, {v}",
            "isb",
            v = in(reg) tval,
            options(nostack)
        );
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        host_sim::SIM_CNTV_TVAL.store(tval, Ordering::Release);
    }
}

#[inline]
fn write_cntv_ctl_el0(ctl: u64) {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!(
            "msr cntv_ctl_el0, {v}",
            "isb",
            v = in(reg) ctl,
            options(nostack)
        );
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        host_sim::SIM_CNTV_CTL.store(ctl, Ordering::Release);
    }
}

/// Enables an interrupt ID (`0..1020`) in the GICv2 Distributor and assigns highest priority (`0x00`).
#[allow(dead_code)]
pub fn enable_irq(irq: u32) {
    if irq >= IRQ_SPURIOUS_MIN {
        return;
    }
    let reg_idx = (irq as usize) / 32;
    let bit = 1u32 << (irq % 32);

    // Ensure IRQ priority byte is 0x00 (< GICC_PMR = 0xFF) so it is never masked by priority.
    let prio_off = GICD_IPRIORITYR + ((irq as usize) / 4) * 4;
    let byte_shift = (irq % 4) * 8;
    let cur = gicd_read(prio_off);
    gicd_write(prio_off, cur & !(0xFFu32 << byte_shift));

    gicd_write(GICD_ISENABLER0 + reg_idx * 4, bit);
    dsb_isb();
}

/// Initializes the QEMU `virt` GICv2 Distributor and CPU Interface.
///
/// Enables the Distributor (`GICD_CTLR = 1`), enables virtual timer PPI 27 in
/// `GICD_ISENABLER0`, unmasks all interrupt priorities (`GICC_PMR = 0xFF`), and
/// enables the CPU Interface (`GICC_CTLR = 1`).
pub fn init() {
    // Quiesce Distributor during setup.
    gicd_write(GICD_CTLR, 0);
    dsb_isb();

    // Prioritize and enable Virtual Timer PPI 27 in GICD_ISENABLER0.
    enable_irq(IRQ_VTIMER);

    // Enable Distributor Group 0 forwarding.
    gicd_write(GICD_CTLR, 1);

    // Allow all interrupt priorities and enable CPU Interface.
    gicc_write(GICC_PMR, 0xFF);
    gicc_write(GICC_CTLR, 1);
    dsb_isb();

    GIC_INITIALIZED.store(true, Ordering::Release);
}

/// Returns whether [`init`] has completed.
#[allow(dead_code)]
pub fn is_initialized() -> bool {
    GIC_INITIALIZED.load(Ordering::Acquire)
}

/// Acknowledges the highest-priority pending interrupt by reading `GICC_IAR`.
pub fn ack_irq() -> u32 {
    gicc_read(GICC_IAR)
}

/// Signals End-Of-Interrupt to the GICv2 CPU Interface by writing `GICC_EOIR`.
pub fn eoi(iar: u32) {
    gicc_write(GICC_EOIR, iar);
}

/// Arms the ARM Generic Virtual Timer (`CNTV_*_EL0`) to fire periodically at `hz` Hz.
///
/// Programs `CNTV_TVAL_EL0 = CNTFRQ_EL0 / hz` and `CNTV_CTL_EL0 = 1` (`ENABLE = 1`, `IMASK = 0`).
pub fn init_vtimer_hz(hz: u64) {
    let clamped_hz = if hz == 0 { 1 } else { hz };
    let freq = read_cntfrq_el0();
    let effective_freq = if freq == 0 { 62_500_000 } else { freq };
    // CNTV_TVAL_EL0 is a signed 32-bit countdown; clamp to [1, i32::MAX].
    let raw_reload = effective_freq / clamped_hz;
    let reload = raw_reload.clamp(1, i32::MAX as u64);

    TIMER_HZ.store(clamped_hz, Ordering::Release);
    TIMER_FREQ_HZ.store(effective_freq, Ordering::Release);
    TIMER_RELOAD.store(reload, Ordering::Release);

    write_cntv_tval_el0(reload);
    write_cntv_ctl_el0(CNTV_CTL_ENABLE);
}

/// Handles a Virtual Timer (`PPI 27`) interrupt: reloads `CNTV_TVAL_EL0` and increments `TICKS`.
pub fn on_vtimer_irq() {
    let reload = TIMER_RELOAD.load(Ordering::Relaxed);
    if reload > 0 {
        write_cntv_tval_el0(reload);
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        host_sim::SIM_CNTVCT.fetch_add(reload, Ordering::Relaxed);
    }
    TICKS.fetch_add(1, Ordering::Relaxed);
}

/// Returns the total number of Virtual Timer ticks handled since boot.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Returns the configured Virtual Timer tick rate in Hz (`0` if not yet armed).
#[allow(dead_code)]
pub fn timer_hz() -> u64 {
    TIMER_HZ.load(Ordering::Relaxed)
}

/// Returns system uptime in milliseconds using pure integer arithmetic.
pub fn uptime_ms() -> u64 {
    let t = TICKS.load(Ordering::Relaxed);
    let hz = TIMER_HZ.load(Ordering::Relaxed);
    if t > 0 && hz > 0 {
        let whole_ms = (t / hz).saturating_mul(1000);
        let frac_ms = ((t % hz).saturating_mul(1000)) / hz;
        return whole_ms.saturating_add(frac_ms);
    }

    #[cfg(target_arch = "aarch64")]
    {
        let freq = read_cntfrq_el0();
        if freq > 0 {
            let cnt = read_cntvct_el0();
            let whole_ms = (cnt / freq).saturating_mul(1000);
            let frac_ms = ((cnt % freq).saturating_mul(1000)) / freq;
            return whole_ms.saturating_add(frac_ms);
        }
    }

    0
}

/// Injects a synthetic pending IRQ into the host simulation register bank (host testing only).
#[cfg(not(target_arch = "aarch64"))]
#[allow(dead_code)]
pub fn sim_inject_irq(irq: u32) {
    host_sim::SIM_PENDING_IRQ.store(irq, Ordering::Release);
}

/// Runs a self-test verifying GICv2 Distributor, CPU Interface, and Generic Virtual Timer state.
#[allow(dead_code)]
pub fn gic_selftest() -> bool {
    if !is_initialized() {
        init();
    }
    if TIMER_HZ.load(Ordering::Acquire) == 0 {
        init_vtimer_hz(100);
    }

    let dist_enabled = (gicd_read(GICD_CTLR) & 1) == 1;
    let ppi27_enabled = (gicd_read(GICD_ISENABLER0) & (1u32 << IRQ_VTIMER)) != 0;
    let cpu_enabled = (gicc_read(GICC_CTLR) & 1) == 1;
    let pmr_ok = (gicc_read(GICC_PMR) & 0xFF) >= 0xF0;
    let typer_lines = gicd_read(GICD_TYPER) & 0x1F;
    let typer_ok = typer_lines <= 31;
    let timer_enabled = (read_cntv_ctl_el0() & CNTV_CTL_ENABLE) != 0;
    let reload_ok = TIMER_RELOAD.load(Ordering::Acquire) > 0;
    let freq_ok = TIMER_FREQ_HZ.load(Ordering::Acquire) > 0;

    if !(dist_enabled
        && ppi27_enabled
        && cpu_enabled
        && pmr_ok
        && typer_ok
        && timer_enabled
        && reload_ok
        && freq_ok)
    {
        return false;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        let before_ticks = ticks();
        let expected_reload = host_sim::SIM_CNTFRQ_HZ / TIMER_HZ.load(Ordering::Acquire);
        if host_sim::SIM_CNTV_TVAL.load(Ordering::Acquire) != expected_reload {
            return false;
        }
        // Exercise full ACK -> Virtual Timer reload/tick -> EOI cycle in simulation.
        sim_inject_irq(IRQ_VTIMER);
        let iar = ack_irq();
        if (iar & 0x3FF) != IRQ_VTIMER {
            return false;
        }
        on_vtimer_irq();
        eoi(iar);
        let spurious = ack_irq();
        if (spurious & 0x3FF) < IRQ_SPURIOUS_MIN {
            return false;
        }
        if ticks() != before_ticks + 1 {
            return false;
        }
        if host_sim::SIM_LAST_EOI.load(Ordering::Acquire) != IRQ_VTIMER {
            return false;
        }
        if uptime_ms() == 0 {
            return false;
        }
    }

    true
}
