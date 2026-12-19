//! x86_64 Local APIC (xAPIC MMIO) timer/IPI controller and I/O APIC MMIO probe.

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use crate::arch::pit;
use crate::mem::vmm;

const IA32_APIC_BASE: u32 = 0x1B;
const LAPIC_MMIO_VIRT: u64 = 0xFFFF_B002_0000_0000;
const IOAPIC_MMIO_VIRT: u64 = 0xFFFF_B003_0000_0000;

const REG_ID: u64 = 0x020;
const REG_VERSION: u64 = 0x030;
const REG_TPR: u64 = 0x080;
const REG_EOI: u64 = 0x0B0;
const REG_SVR: u64 = 0x0F0;
const REG_ICR_LOW: u64 = 0x300;
const REG_ICR_HIGH: u64 = 0x310;
const REG_LVT_TIMER: u64 = 0x320;
const REG_TIMER_INIT: u64 = 0x380;
const REG_TIMER_CUR: u64 = 0x390;
const REG_TIMER_DIV: u64 = 0x3E0;

pub const VEC_APIC_TIMER: u8 = 64; // 0x40
pub const VEC_SMP_IPI: u8 = 65; // 0x41
pub const VEC_RESCHEDULE_IPI: u8 = 0xF1; // 241
pub const VEC_APIC_SPURIOUS: u8 = 255; // 0xFF

static LAPIC_READY: AtomicBool = AtomicBool::new(false);
static LAPIC_PHYS: AtomicU64 = AtomicU64::new(0xFEE0_0000);
static LAPIC_TICKS_PER_20MS: AtomicU32 = AtomicU32::new(100_000);
static IOAPIC_ENTRIES: AtomicU32 = AtomicU32::new(0);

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

#[inline]
unsafe fn reg_read(off: u64) -> u32 {
    unsafe { read_volatile((LAPIC_MMIO_VIRT + off) as *const u32) }
}

#[inline]
unsafe fn reg_write(off: u64, val: u32) {
    unsafe { write_volatile((LAPIC_MMIO_VIRT + off) as *mut u32, val) }
}

/// Maps the Local APIC MMIO page and enables xAPIC software delivery on BSP.
pub fn init(lapic_phys_hint: u64, ioapic_phys_opt: Option<u64>) -> bool {
    let msr = unsafe { rdmsr(IA32_APIC_BASE) };
    let phys = if lapic_phys_hint != 0 {
        lapic_phys_hint & !0xFFF
    } else {
        msr & 0xFFFF_F000
    };
    if phys == 0 {
        return false;
    }

    if vmm::translate(LAPIC_MMIO_VIRT).is_none() {
        let flags = vmm::PRESENT | vmm::WRITABLE | vmm::CACHE_DISABLE | vmm::WRITE_THROUGH;
        if vmm::map_page(LAPIC_MMIO_VIRT, phys, flags).is_err() {
            return false;
        }
    }

    LAPIC_PHYS.store(phys, Ordering::Release);
    LAPIC_READY.store(true, Ordering::Release);
    enable_local_apic();

    // Probe primary I/O APIC MMIO hardware version & max redirection entries (keep 8259 PIC active on BSP)
    if let Some(io_phys) = ioapic_phys_opt {
        let aligned = io_phys & !0xFFF;
        if aligned != 0 && vmm::translate(IOAPIC_MMIO_VIRT).is_none() {
            let flags = vmm::PRESENT | vmm::WRITABLE | vmm::CACHE_DISABLE | vmm::WRITE_THROUGH;
            if vmm::map_page(IOAPIC_MMIO_VIRT, aligned, flags).is_ok() {
                unsafe {
                    write_volatile(IOAPIC_MMIO_VIRT as *mut u32, 0x01); // IOAPICVER
                    let ver = read_volatile((IOAPIC_MMIO_VIRT + 0x10) as *const u32);
                    let max_redir = ((ver >> 16) & 0xFF) + 1;
                    IOAPIC_ENTRIES.store(max_redir, Ordering::Release);
                }
            }
        }
    }

    true
}

/// Enables this CPU's Local APIC (`IA32_APIC_BASE.EN` + `SVR = 0x1FF`, `TPR = 0`).
pub fn enable_local_apic() {
    if !LAPIC_READY.load(Ordering::Acquire) {
        return;
    }
    unsafe {
        let msr = rdmsr(IA32_APIC_BASE);
        wrmsr(IA32_APIC_BASE, msr | (1 << 11));
        reg_write(REG_TPR, 0);
        reg_write(REG_SVR, 0x100 | (VEC_APIC_SPURIOUS as u32));
    }
}

/// Calibrates the Local APIC timer against the 100 Hz PIT (requires interrupts enabled on BSP).
pub fn calibrate_timer_with_pit() -> u32 {
    if !LAPIC_READY.load(Ordering::Acquire) {
        return 100_000;
    }
    unsafe {
        reg_write(REG_TIMER_DIV, 0x03); // divide by 16
        reg_write(REG_LVT_TIMER, (1 << 16) | (VEC_APIC_TIMER as u32)); // masked one-shot
        let t0 = pit::ticks();
        while pit::ticks() == t0 {
            core::hint::spin_loop();
        }
        let start = pit::ticks();
        reg_write(REG_TIMER_INIT, 0xFFFF_FFFF);
        while pit::ticks().wrapping_sub(start) < 2 {
            core::hint::spin_loop();
        }
        let remain = reg_read(REG_TIMER_CUR);
        reg_write(REG_TIMER_INIT, 0);
        let elapsed = 0xFFFF_FFFFu32.wrapping_sub(remain).clamp(10_000, 50_000_000);
        LAPIC_TICKS_PER_20MS.store(elapsed, Ordering::Release);
        elapsed
    }
}

/// Starts a periodic hardware Local APIC timer on the calling CPU core (~50 Hz).
pub fn start_ap_periodic_timer() {
    if !LAPIC_READY.load(Ordering::Acquire) {
        return;
    }
    let init_cnt = LAPIC_TICKS_PER_20MS.load(Ordering::Acquire).max(10_000);
    unsafe {
        reg_write(REG_TIMER_DIV, 0x03); // divide by 16
        reg_write(REG_LVT_TIMER, (1 << 17) | (VEC_APIC_TIMER as u32)); // periodic mode
        reg_write(REG_TIMER_INIT, init_cnt);
    }
}

/// Returns the calling CPU's hardware Local APIC ID.
#[inline]
pub fn lapic_id() -> u32 {
    if !LAPIC_READY.load(Ordering::Acquire) {
        return 0;
    }
    unsafe { reg_read(REG_ID) >> 24 }
}

/// Returns Local APIC hardware version byte.
pub fn version() -> u8 {
    if !LAPIC_READY.load(Ordering::Acquire) {
        return 0;
    }
    unsafe { (reg_read(REG_VERSION) & 0xFF) as u8 }
}

/// Returns the mapped Local APIC physical address.
pub fn phys_base() -> u64 {
    LAPIC_PHYS.load(Ordering::Acquire)
}

/// Returns the number of redirection entries probed from the primary I/O APIC.
pub fn ioapic_entries() -> u32 {
    IOAPIC_ENTRIES.load(Ordering::Acquire)
}

/// Signals End-Of-Interrupt (EOI) to the calling CPU's Local APIC.
#[inline]
pub fn eoi() {
    if LAPIC_READY.load(Ordering::Acquire) {
        unsafe {
            reg_write(REG_EOI, 0);
        }
    }
}

/// Sends a fixed-delivery hardware Inter-Processor Interrupt (IPI) to `dest_lapic_id`.
pub fn send_ipi(dest_lapic_id: u32, vector: u8) {
    if !LAPIC_READY.load(Ordering::Acquire) {
        return;
    }
    unsafe {
        for _ in 0..10_000 {
            if (reg_read(REG_ICR_LOW) & (1 << 12)) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        reg_write(REG_ICR_HIGH, dest_lapic_id << 24);
        reg_write(REG_ICR_LOW, (1 << 14) | (vector as u32));
        for _ in 0..10_000 {
            if (reg_read(REG_ICR_LOW) & (1 << 12)) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

/// Sends a reschedule Inter-Processor Interrupt (`VEC_RESCHEDULE_IPI = 0xF1`) to `dest_lapic_id`.
#[allow(dead_code)]
#[inline]
pub fn send_reschedule_ipi(dest_lapic_id: u32) {
    send_ipi(dest_lapic_id, VEC_RESCHEDULE_IPI);
}
