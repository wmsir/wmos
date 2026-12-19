use core::arch::asm;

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
