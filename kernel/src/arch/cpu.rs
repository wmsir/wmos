use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

const IA32_EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const CR4_SMEP: u64 = 1 << 20;

static NX_ENABLED: AtomicBool = AtomicBool::new(false);
static SMEP_ENABLED: AtomicBool = AtomicBool::new(false);
static SMAP_HW: AtomicBool = AtomicBool::new(false);
static UMIP_HW: AtomicBool = AtomicBool::new(false);

/// Hardware CPU privilege & memory-execution hardening state.
#[derive(Clone, Copy)]
pub struct CpuHardeningInfo {
    pub nx_enabled: bool,
    pub smep_enabled: bool,
    pub smap_hw: bool,
    pub umip_hw: bool,
}

#[inline]
fn cpuid_raw(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    let eax: u32;
    let ebx: u32;
    let ecx: u32;
    let edx: u32;
    unsafe {
        asm!(
            "push rbx",
            "cpuid",
            "mov {ebx_out:e}, ebx",
            "pop rbx",
            inout("eax") leaf => eax,
            inout("ecx") subleaf => ecx,
            ebx_out = out(reg) ebx,
            lateout("edx") edx,
            options(preserves_flags)
        );
    }
    (eax, ebx, ecx, edx)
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

/// Probes CPUID for NX, SMEP, SMAP, and UMIP and enables `IA32_EFER.NXE` and `CR4.SMEP` on the calling core.
pub fn init_hardening() -> CpuHardeningInfo {
    let (max_std, _, _, _) = cpuid_raw(0, 0);
    let (max_ext, _, _, _) = cpuid_raw(0x8000_0000, 0);

    let mut nx = false;
    if max_ext >= 0x8000_0001 {
        let (_, _, _, edx) = cpuid_raw(0x8000_0001, 0);
        if (edx & (1 << 20)) != 0 {
            unsafe {
                let efer = rdmsr(IA32_EFER);
                if (efer & EFER_NXE) == 0 {
                    wrmsr(IA32_EFER, efer | EFER_NXE);
                }
            }
            nx = true;
        }
    }

    let mut smep = false;
    let mut smap = false;
    let mut umip = false;
    if max_std >= 7 {
        let (_, ebx, ecx, _) = cpuid_raw(7, 0);
        if (ebx & (1 << 7)) != 0 {
            unsafe {
                let mut cr4: u64;
                asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
                if (cr4 & CR4_SMEP) == 0 {
                    cr4 |= CR4_SMEP;
                    asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
                }
            }
            smep = true;
        }
        smap = (ebx & (1 << 20)) != 0;
        umip = (ecx & (1 << 2)) != 0;
    }

    NX_ENABLED.store(nx, Ordering::Release);
    SMEP_ENABLED.store(smep, Ordering::Release);
    SMAP_HW.store(smap, Ordering::Release);
    UMIP_HW.store(umip, Ordering::Release);

    CpuHardeningInfo {
        nx_enabled: nx,
        smep_enabled: smep,
        smap_hw: smap,
        umip_hw: umip,
    }
}

/// Applies BSP-discovered `IA32_EFER.NXE` and `CR4.SMEP` hardening bits on an Application Processor.
pub fn init_ap_hardening() {
    if NX_ENABLED.load(Ordering::Acquire) {
        unsafe {
            let efer = rdmsr(IA32_EFER);
            if (efer & EFER_NXE) == 0 {
                wrmsr(IA32_EFER, efer | EFER_NXE);
            }
        }
    }
    if SMEP_ENABLED.load(Ordering::Acquire) {
        unsafe {
            let mut cr4: u64;
            asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
            if (cr4 & CR4_SMEP) == 0 {
                cr4 |= CR4_SMEP;
                asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
            }
        }
    }
}

#[inline]
pub fn nx_enabled() -> bool {
    NX_ENABLED.load(Ordering::Acquire)
}

pub fn hardening_info() -> CpuHardeningInfo {
    CpuHardeningInfo {
        nx_enabled: NX_ENABLED.load(Ordering::Acquire),
        smep_enabled: SMEP_ENABLED.load(Ordering::Acquire),
        smap_hw: SMAP_HW.load(Ordering::Acquire),
        umip_hw: UMIP_HW.load(Ordering::Acquire),
    }
}

/// Disables maskable hardware interrupts on the current CPU.
#[inline]
pub fn cli() {
    unsafe {
        asm!("cli", options(nomem, nostack));
    }
}

/// Enables maskable hardware interrupts on the current CPU.
#[inline]
pub fn sti() {
    unsafe {
        asm!("sti", options(nomem, nostack));
    }
}

/// Halts the CPU until the next external interrupt arrives.
#[inline]
pub fn hlt() {
    unsafe {
        asm!("hlt", options(nomem, nostack, preserves_flags));
    }
}

/// Atomically enables interrupts and halts until the next interrupt arrives.
#[inline]
pub fn sti_and_hlt() {
    unsafe {
        asm!("sti", "hlt", options(nomem, nostack));
    }
}

/// Disables interrupts and halts the CPU indefinitely.
pub fn halt_loop() -> ! {
    cli();
    loop {
        hlt();
    }
}

/// Reads the 64-bit CPU time-stamp counter via `rdtsc`.
#[allow(dead_code)]
#[inline]
pub fn rdtsc() -> u64 {
    let lo: u32;
    let hi: u32;
    unsafe {
        asm!(
            "rdtsc",
            out("eax") lo,
            out("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
    ((hi as u64) << 32) | (lo as u64)
}

/// Reads the current CR3 page-table base register.
#[inline]
pub fn read_cr3() -> u64 {
    let cr3: u64;
    unsafe {
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
    }
    cr3
}

/// Invalidates the TLB entry for the virtual page containing `addr`.
#[inline]
pub fn invlpg(addr: u64) {
    unsafe {
        asm!("invlpg [{}]", in(reg) addr, options(nostack, preserves_flags));
    }
}

/// Attempts a hardware reset via ACPI FADT RESET_REG, PCI 0xCF9, and 8042 PS/2 controller.
pub fn reboot() -> ! {
    crate::arch::acpi::reboot();
}

/// Powers off the machine via ACPI FADT PM1a_CNT_BLK (`_S5`) with QEMU/Bochs/VirtualBox fallbacks.
pub fn shutdown() -> ! {
    crate::arch::acpi::shutdown();
}
