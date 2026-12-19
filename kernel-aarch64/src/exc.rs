//! ARM64 EL1 Exception Vector Table (`VBAR_EL1`) & Trap Dispatch.
//!
//! Provides a 2048-byte aligned 16-entry ARMv8-A EL1 exception vector table
//! saving and restoring `x0..x30`, `ELR_EL1`, and `SPSR_EL1` on Synchronous and
//! IRQ entries, dispatching into [`arm64_irq_handler`] and [`arm64_sync_handler`].

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static VBAR_INSTALLED: AtomicBool = AtomicBool::new(false);
static IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
static SYNC_FAULT_COUNT: AtomicU64 = AtomicU64::new(0);
static LAST_ESR: AtomicU64 = AtomicU64::new(0);
static LAST_ELR: AtomicU64 = AtomicU64::new(0);
static LAST_FAR: AtomicU64 = AtomicU64::new(0);

#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    r#"
.section .text.vectors,"ax"
.balign 2048
.global __arm64_vector_table
__arm64_vector_table:
    /* Group 0: Current EL with SP_EL0 */
    .balign 128
    b __arm64_sync_entry
    .balign 128
    b __arm64_irq_entry
    .balign 128
    b __arm64_unhandled_entry
    .balign 128
    b __arm64_unhandled_entry

    /* Group 1: Current EL with SP_ELx (active EL1 kernel stack) */
    .balign 128
    b __arm64_sync_entry
    .balign 128
    b __arm64_irq_entry
    .balign 128
    b __arm64_unhandled_entry
    .balign 128
    b __arm64_unhandled_entry

    /* Group 2: Lower EL using AArch64 */
    .balign 128
    b __arm64_sync_entry
    .balign 128
    b __arm64_irq_entry
    .balign 128
    b __arm64_unhandled_entry
    .balign 128
    b __arm64_unhandled_entry

    /* Group 3: Lower EL using AArch32 */
    .balign 128
    b __arm64_sync_entry
    .balign 128
    b __arm64_irq_entry
    .balign 128
    b __arm64_unhandled_entry
    .balign 128
    b __arm64_unhandled_entry
    .balign 128

/* IRQ trap entry: save x0..x30, elr_el1, spsr_el1 (272-byte 16B-aligned frame). */
__arm64_irq_entry:
    sub  sp,  sp,  #272
    stp  x0,  x1,  [sp, #0]
    stp  x2,  x3,  [sp, #16]
    stp  x4,  x5,  [sp, #32]
    stp  x6,  x7,  [sp, #48]
    stp  x8,  x9,  [sp, #64]
    stp  x10, x11, [sp, #80]
    stp  x12, x13, [sp, #96]
    stp  x14, x15, [sp, #112]
    stp  x16, x17, [sp, #128]
    stp  x18, x19, [sp, #144]
    stp  x20, x21, [sp, #160]
    stp  x22, x23, [sp, #176]
    stp  x24, x25, [sp, #192]
    stp  x26, x27, [sp, #208]
    stp  x28, x29, [sp, #224]
    mrs  x0,  elr_el1
    mrs  x1,  spsr_el1
    stp  x30, x0,  [sp, #240]
    stp  x1,  xzr, [sp, #256]

    bl   arm64_irq_handler

    ldp  x30, x0,  [sp, #240]
    ldr  x1,  [sp, #256]
    msr  elr_el1,  x0
    msr  spsr_el1, x1
    ldp  x28, x29, [sp, #224]
    ldp  x26, x27, [sp, #208]
    ldp  x24, x25, [sp, #192]
    ldp  x22, x23, [sp, #176]
    ldp  x20, x21, [sp, #160]
    ldp  x18, x19, [sp, #144]
    ldp  x16, x17, [sp, #128]
    ldp  x14, x15, [sp, #112]
    ldp  x12, x13, [sp, #96]
    ldp  x10, x11, [sp, #80]
    ldp  x8,  x9,  [sp, #64]
    ldp  x6,  x7,  [sp, #48]
    ldp  x4,  x5,  [sp, #32]
    ldp  x2,  x3,  [sp, #16]
    ldp  x0,  x1,  [sp, #0]
    add  sp,  sp,  #272
    eret

/* Synchronous trap entry: save x0..x30, elr_el1, spsr_el1 and pass (esr, elr, far). */
__arm64_sync_entry:
    sub  sp,  sp,  #272
    stp  x0,  x1,  [sp, #0]
    stp  x2,  x3,  [sp, #16]
    stp  x4,  x5,  [sp, #32]
    stp  x6,  x7,  [sp, #48]
    stp  x8,  x9,  [sp, #64]
    stp  x10, x11, [sp, #80]
    stp  x12, x13, [sp, #96]
    stp  x14, x15, [sp, #112]
    stp  x16, x17, [sp, #128]
    stp  x18, x19, [sp, #144]
    stp  x20, x21, [sp, #160]
    stp  x22, x23, [sp, #176]
    stp  x24, x25, [sp, #192]
    stp  x26, x27, [sp, #208]
    stp  x28, x29, [sp, #224]
    mrs  x0,  elr_el1
    mrs  x1,  spsr_el1
    stp  x30, x0,  [sp, #240]
    stp  x1,  xzr, [sp, #256]

    mrs  x0,  esr_el1
    mrs  x1,  elr_el1
    mrs  x2,  far_el1
    bl   arm64_sync_handler

    /* Advance saved ELR_EL1 past BRK (#imm) (EC == 0x3C) so return resumes cleanly. */
    mrs  x0,  esr_el1
    lsr  x0,  x0,  #26
    and  x0,  x0,  #0x3f
    cmp  x0,  #0x3c
    b.ne 1f
    ldr  x1,  [sp, #248]
    add  x1,  x1,  #4
    str  x1,  [sp, #248]
1:
    ldp  x30, x0,  [sp, #240]
    ldr  x1,  [sp, #256]
    msr  elr_el1,  x0
    msr  spsr_el1, x1
    ldp  x28, x29, [sp, #224]
    ldp  x26, x27, [sp, #208]
    ldp  x24, x25, [sp, #192]
    ldp  x22, x23, [sp, #176]
    ldp  x20, x21, [sp, #160]
    ldp  x18, x19, [sp, #144]
    ldp  x16, x17, [sp, #128]
    ldp  x14, x15, [sp, #112]
    ldp  x12, x13, [sp, #96]
    ldp  x10, x11, [sp, #80]
    ldp  x8,  x9,  [sp, #64]
    ldp  x6,  x7,  [sp, #48]
    ldp  x4,  x5,  [sp, #32]
    ldp  x2,  x3,  [sp, #16]
    ldp  x0,  x1,  [sp, #0]
    add  sp,  sp,  #272
    eret

/* FIQ / SError fallback: record syndrome and park core safely. */
__arm64_unhandled_entry:
    sub  sp,  sp,  #272
    stp  x0,  x1,  [sp, #0]
    stp  x2,  x3,  [sp, #16]
    stp  x4,  x5,  [sp, #32]
    stp  x6,  x7,  [sp, #48]
    stp  x8,  x9,  [sp, #64]
    stp  x10, x11, [sp, #80]
    stp  x12, x13, [sp, #96]
    stp  x14, x15, [sp, #112]
    stp  x16, x17, [sp, #128]
    stp  x18, x19, [sp, #144]
    stp  x20, x21, [sp, #160]
    stp  x22, x23, [sp, #176]
    stp  x24, x25, [sp, #192]
    stp  x26, x27, [sp, #208]
    stp  x28, x29, [sp, #224]
    mrs  x0,  elr_el1
    mrs  x1,  spsr_el1
    stp  x30, x0,  [sp, #240]
    stp  x1,  xzr, [sp, #256]

    mrs  x0,  esr_el1
    mrs  x1,  elr_el1
    mrs  x2,  far_el1
    bl   arm64_sync_handler
2:
    wfi
    b    2b
.previous
"#
);

#[cfg(target_arch = "aarch64")]
extern "C" {
    static __arm64_vector_table: u8;
}

/// Installs the 2048-byte aligned EL1 vector table into `VBAR_EL1` and unmasks IRQs.
#[allow(dead_code)]
pub fn init() {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let vbar = core::ptr::addr_of!(__arm64_vector_table) as usize as u64;
        core::arch::asm!(
            "msr vbar_el1, x0",
            "isb",
            "msr daifclr, #2",
            in("x0") vbar,
            options(nostack)
        );
    }
    VBAR_INSTALLED.store(true, Ordering::Release);
}

/// Returns whether `VBAR_EL1` has been installed via [`init`].
#[allow(dead_code)]
pub fn is_initialized() -> bool {
    VBAR_INSTALLED.load(Ordering::Acquire)
}

/// Masks EL1 IRQs (`DAIFSet.I = 1`).
#[allow(dead_code)]
pub fn mask_irq() {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("msr daifset, #2", options(nostack));
    }
}

/// Unmasks EL1 IRQs (`DAIFClr.I = 1`).
#[allow(dead_code)]
pub fn unmask_irq() {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("msr daifclr, #2", options(nostack));
    }
}

/// Returns the total number of non-spurious IRQs dispatched through EL1.
pub fn irq_count() -> u64 {
    IRQ_COUNT.load(Ordering::Relaxed)
}

/// Returns the total number of synchronous exceptions dispatched through EL1.
pub fn sync_fault_count() -> u64 {
    SYNC_FAULT_COUNT.load(Ordering::Relaxed)
}

/// Returns the `(ESR_EL1, ELR_EL1, FAR_EL1)` tuple captured on the most recent synchronous exception.
#[allow(dead_code)]
pub fn last_fault() -> (u64, u64, u64) {
    (
        LAST_ESR.load(Ordering::Acquire),
        LAST_ELR.load(Ordering::Acquire),
        LAST_FAR.load(Ordering::Acquire),
    )
}

/// Decodes the 6-bit Exception Class (`ESR_EL1[31:26]`) into a human-readable description.
#[allow(dead_code)]
pub fn decode_esr_ec(esr: u64) -> &'static str {
    let ec = (esr >> 26) & 0x3F;
    match ec {
        0x00 => "Unknown reason",
        0x01 => "Trapped WFI/WFE",
        0x07 => "SVE/SIMD/FP access trapped",
        0x0E => "Illegal Execution state",
        0x11 => "SVC (AArch32)",
        0x15 => "SVC (AArch64)",
        0x16 => "HVC (AArch64)",
        0x17 => "SMC (AArch64)",
        0x18 => "Trapped MSR/MRS/System instruction",
        0x20 => "Instruction Abort (lower EL)",
        0x21 => "Instruction Abort (same EL)",
        0x22 => "PC alignment fault",
        0x24 => "Data Abort (lower EL)",
        0x25 => "Data Abort (same EL)",
        0x26 => "SP alignment fault",
        0x2C => "Trapped floating-point exception",
        0x2F => "SError interrupt",
        0x30 => "Breakpoint (lower EL)",
        0x31 => "Breakpoint (same EL)",
        0x32 => "Software Step (lower EL)",
        0x33 => "Software Step (same EL)",
        0x34 => "Watchpoint (lower EL)",
        0x35 => "Watchpoint (same EL)",
        0x3C => "BRK instruction (AArch64)",
        _ => "Reserved/Other exception",
    }
}

/// EL1 IRQ handler invoked from `__arm64_irq_entry` in the exception vector table.
#[no_mangle]
pub extern "C" fn arm64_irq_handler() {
    let iar = crate::gic::ack_irq();
    let irq_id = iar & 0x3FF;
    if irq_id >= crate::gic::IRQ_SPURIOUS_MIN {
        return;
    }

    IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
    if irq_id == crate::gic::IRQ_VTIMER {
        crate::gic::on_vtimer_irq();
    }
    crate::gic::eoi(iar);
}

/// EL1 Synchronous exception handler invoked from `__arm64_sync_entry`.
///
/// Records `(esr, elr, far)` and increments [`sync_fault_count`]. Recoverable
/// traps (`SVC` / `BRK`) return cleanly through `eret`; fatal EL1 aborts park
/// the core safely on AArch64 hardware to avoid an infinite fault loop.
#[no_mangle]
pub extern "C" fn arm64_sync_handler(esr: u64, elr: u64, far: u64) {
    SYNC_FAULT_COUNT.fetch_add(1, Ordering::Relaxed);
    LAST_ESR.store(esr, Ordering::Release);
    LAST_ELR.store(elr, Ordering::Release);
    LAST_FAR.store(far, Ordering::Release);

    #[cfg(target_arch = "aarch64")]
    {
        let ec = (esr >> 26) & 0x3F;
        let recoverable = matches!(ec, 0x15 | 0x16 | 0x17 | 0x3C);
        if !recoverable {
            loop {
                unsafe {
                    core::arch::asm!("wfi", options(nomem, nostack));
                }
            }
        }
    }
}
