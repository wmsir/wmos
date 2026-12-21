//! Pure-Rust `#![no_std]` MicroVM Chipset, Guest MSR Bank, CPUID Sanitizer, Virtual LAPIC,
//! and x86-64 MMIO Instruction Decoder.
//!
//! Enables real hardware VT-x/EPT and AMD-V SVM/NPT MicroVM execution to boot an upstream
//! `x86_64` Linux `bzImage` with deterministic legacy PC I/O, MSR/CPUID virtualization,
//! LAPIC MMIO handling (`0xFEE0_0000..0xFEE0_1000`), and instruction-decoded MMIO exits.

#![allow(dead_code)]

use crate::arch::cpu;
use crate::arch::microvm_dev::{VirtualUart16550, UART_COM1_BASE, UART_COM1_END};

/// Guest physical base address and window size of the virtual Local APIC MMIO page.
pub const LAPIC_GPA: u64 = 0xFEE0_0000;
pub const LAPIC_SIZE: u64 = 0x1000;

/// Architectural x86-64 MSR indices emulated by [`GuestMsrBank`].
pub const MSR_IA32_TSC: u32 = 0x0000_0010;
pub const MSR_KVM_WALL_CLOCK_OLD: u32 = 0x0000_0011;
pub const MSR_KVM_SYSTEM_TIME_OLD: u32 = 0x0000_0012;
pub const MSR_IA32_PLATFORM_ID: u32 = 0x0000_0017;
pub const MSR_IA32_APIC_BASE: u32 = 0x0000_001B;
pub const MSR_IA32_BIOS_SIGN_ID: u32 = 0x0000_008B;
pub const MSR_IA32_MTRRCAP: u32 = 0x0000_00FE;
pub const MSR_IA32_ARCH_CAPABILITIES: u32 = 0x0000_010A;
pub const MSR_IA32_SYSENTER_CS: u32 = 0x0000_0174;
pub const MSR_IA32_SYSENTER_ESP: u32 = 0x0000_0175;
pub const MSR_IA32_SYSENTER_EIP: u32 = 0x0000_0176;
pub const MSR_IA32_MISC_ENABLE: u32 = 0x0000_01A0;
pub const MSR_IA32_PAT: u32 = 0x0000_0277;
pub const MSR_IA32_MTRR_DEF_TYPE: u32 = 0x0000_02FF;
pub const MSR_KVM_WALL_CLOCK_NEW: u32 = 0x4B56_4D00;
pub const MSR_KVM_SYSTEM_TIME_NEW: u32 = 0x4B56_4D01;
pub const MSR_IA32_EFER: u32 = 0xC000_0080;
pub const MSR_IA32_STAR: u32 = 0xC000_0081;
pub const MSR_IA32_LSTAR: u32 = 0xC000_0082;
pub const MSR_IA32_CSTAR: u32 = 0xC000_0083;
pub const MSR_IA32_SFMASK: u32 = 0xC000_0084;
pub const MSR_IA32_FS_BASE: u32 = 0xC000_0100;
pub const MSR_IA32_GS_BASE: u32 = 0xC000_0101;
pub const MSR_IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;
pub const MSR_IA32_TSC_AUX: u32 = 0xC000_0103;

const EFER_SVME_BIT: u64 = 1 << 12;
const DEFAULT_EFER_LONG_MODE: u64 = (1 << 8) | (1 << 10); // LME | LMA
const DEFAULT_PAT: u64 = 0x0007_0406_0007_0406;
const DEFAULT_APIC_BASE: u64 = 0xFEE0_0900; // BSP | XAPIC enable
const DEFAULT_MISC_ENABLE: u64 = 0x1;
const DEFAULT_MTRR_DEF_TYPE: u64 = 0xC06; // MTRR enable | WB default type

/// Virtual LAPIC register offsets within [`LAPIC_GPA`] (`0xFEE0_0000..0xFEE0_1000`).
const LAPIC_REG_ID: u64 = 0x020;
const LAPIC_REG_VER: u64 = 0x030;
const LAPIC_REG_TPR: u64 = 0x080;
const LAPIC_REG_EOI: u64 = 0x0B0;
const LAPIC_REG_LDR: u64 = 0x0D0;
const LAPIC_REG_DFR: u64 = 0x0E0;
const LAPIC_REG_SVR: u64 = 0x0F0;
const LAPIC_REG_ESR: u64 = 0x280;
const LAPIC_REG_ICR_LO: u64 = 0x300;
const LAPIC_REG_ICR_HI: u64 = 0x310;
const LAPIC_REG_LVT_TIMER: u64 = 0x320;
const LAPIC_REG_LVT_ERR: u64 = 0x370;
const LAPIC_REG_TIMER_INIT: u64 = 0x380;
const LAPIC_REG_TIMER_CUR: u64 = 0x390;
const LAPIC_REG_TIMER_DIV: u64 = 0x3E0;
const LAPIC_VER_DEFAULT: u32 = 0x0005_0014;
const LAPIC_SVR_DEFAULT: u32 = 0x0000_01FF;
const LAPIC_LVT_MASKED: u32 = 0x0001_0000;

/// CPUID feature sanitization masks.
const CPUID_LEAF1_ECX_CLEAR: u32 = (1 << 5)   // VMX
    | (1 << 6)                                // SMX
    | (1 << 7)                                // EST
    | (1 << 8)                                // TM2
    | (1 << 17)                               // PCID
    | (1 << 18)                               // DCA
    | (1 << 21)                               // X2APIC
    | (1 << 24)                               // TSC_DEADLINE
    | (1 << 26)                               // XSAVE
    | (1 << 27)                               // OSXSAVE
    | (1 << 28)                               // AVX
    | (1 << 29)                               // F16C
    | (1 << 30);                              // RDRAND
const CPUID_LEAF1_ECX_HYPERVISOR: u32 = 1 << 31;
const CPUID_LEAF1_EDX_KEEP: u32 = (1 << 0)    // FPU
    | (1 << 1)                                // VME
    | (1 << 2)                                // DE
    | (1 << 3)                                // PSE
    | (1 << 4)                                // TSC
    | (1 << 5)                                // MSR
    | (1 << 6)                                // PAE
    | (1 << 7)                                // MCE
    | (1 << 8)                                // CX8
    | (1 << 9)                                // APIC
    | (1 << 11)                               // SEP
    | (1 << 12)                               // MTRR
    | (1 << 13)                               // PGE
    | (1 << 14)                               // MCA
    | (1 << 15)                               // CMOV
    | (1 << 16)                               // PAT
    | (1 << 17)                               // PSE36
    | (1 << 19)                               // CLFSH
    | (1 << 24)                               // FXSR
    | (1 << 25)                               // SSE
    | (1 << 26);                              // SSE2
const CPUID_EXT1_ECX_CLEAR: u32 = (1 << 2)    // SVM
    | (1 << 5)                                // ABM
    | (1 << 11)                               // XOP
    | (1 << 16);                              // FMA4
const CPUID_EXT1_EDX_KEEP: u32 = (1 << 11)    // SYSCALL
    | (1 << 20)                               // NX
    | (1 << 27)                               // RDTSCP
    | (1 << 29);                              // LM

/// Fast deterministic PIT channel 2 expiration threshold in host TSC cycles.
const PIT_CH2_EXPIRE_TICKS: u64 = 2000;
const MAX_X86_INSN_LEN: usize = 15;

/// Tracked architectural x86-64 guest MSR bank for VMCS/VMCB MSR interception.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestMsrBank {
    pub efer: u64,
    pub star: u64,
    pub lstar: u64,
    pub cstar: u64,
    pub sfmask: u64,
    pub fs_base: u64,
    pub gs_base: u64,
    pub kernel_gs_base: u64,
    pub pat: u64,
    pub apic_base: u64,
    pub misc_enable: u64,
    pub mtrr_def_type: u64,
    pub sysenter_cs: u64,
    pub sysenter_esp: u64,
    pub sysenter_eip: u64,
    pub tsc_aux: u64,
}

impl Default for GuestMsrBank {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestMsrBank {
    /// Initializes guest MSRs to safe 64-bit direct-boot architectural defaults with `SVME` hidden.
    pub fn new() -> Self {
        Self {
            efer: DEFAULT_EFER_LONG_MODE,
            star: 0,
            lstar: 0,
            cstar: 0,
            sfmask: 0,
            fs_base: 0,
            gs_base: 0,
            kernel_gs_base: 0,
            pat: DEFAULT_PAT,
            apic_base: DEFAULT_APIC_BASE,
            misc_enable: DEFAULT_MISC_ENABLE,
            mtrr_def_type: DEFAULT_MTRR_DEF_TYPE,
            sysenter_cs: 0,
            sysenter_esp: 0,
            sysenter_eip: 0,
            tsc_aux: 0,
        }
    }

    /// Reads a guest-visible MSR, returning `0` safely for unsupported or unmapped MSR indices.
    pub fn read_msr(&self, msr: u32) -> u64 {
        match msr {
            MSR_IA32_TSC => cpu::rdtsc(),
            MSR_IA32_PLATFORM_ID => 0,
            MSR_IA32_APIC_BASE => self.apic_base,
            MSR_IA32_BIOS_SIGN_ID => 0,
            MSR_IA32_MTRRCAP => 0,
            MSR_IA32_ARCH_CAPABILITIES => 0,
            MSR_IA32_SYSENTER_CS => self.sysenter_cs,
            MSR_IA32_SYSENTER_ESP => self.sysenter_esp,
            MSR_IA32_SYSENTER_EIP => self.sysenter_eip,
            MSR_IA32_MISC_ENABLE => self.misc_enable,
            MSR_IA32_PAT => self.pat,
            MSR_IA32_MTRR_DEF_TYPE => self.mtrr_def_type,
            MSR_KVM_WALL_CLOCK_OLD
            | MSR_KVM_SYSTEM_TIME_OLD
            | MSR_KVM_WALL_CLOCK_NEW..=0x4B56_4D05 => 0,
            MSR_IA32_EFER => self.efer,
            MSR_IA32_STAR => self.star,
            MSR_IA32_LSTAR => self.lstar,
            MSR_IA32_CSTAR => self.cstar,
            MSR_IA32_SFMASK => self.sfmask,
            MSR_IA32_FS_BASE => self.fs_base,
            MSR_IA32_GS_BASE => self.gs_base,
            MSR_IA32_KERNEL_GS_BASE => self.kernel_gs_base,
            MSR_IA32_TSC_AUX => self.tsc_aux,
            _ => 0,
        }
    }

    /// Writes a guest MSR; masks `IA32_EFER.SVME` (bit 12) so SVM remains hidden from the guest.
    pub fn write_msr(&mut self, msr: u32, val: u64) {
        match msr {
            MSR_IA32_APIC_BASE => self.apic_base = val,
            MSR_IA32_SYSENTER_CS => self.sysenter_cs = val,
            MSR_IA32_SYSENTER_ESP => self.sysenter_esp = val,
            MSR_IA32_SYSENTER_EIP => self.sysenter_eip = val,
            MSR_IA32_MISC_ENABLE => self.misc_enable = val,
            MSR_IA32_PAT => self.pat = val,
            MSR_IA32_MTRR_DEF_TYPE => self.mtrr_def_type = val,
            MSR_IA32_EFER => self.efer = val & !EFER_SVME_BIT,
            MSR_IA32_STAR => self.star = val,
            MSR_IA32_LSTAR => self.lstar = val,
            MSR_IA32_CSTAR => self.cstar = val,
            MSR_IA32_SFMASK => self.sfmask = val,
            MSR_IA32_FS_BASE => self.fs_base = val,
            MSR_IA32_GS_BASE => self.gs_base = val,
            MSR_IA32_KERNEL_GS_BASE => self.kernel_gs_base = val,
            MSR_IA32_TSC_AUX => self.tsc_aux = val,
            _ => {}
        }
    }
}

/// Sanitizes host CPUID results to expose a rock-solid single-vCPU `x86-64-v1` WMOS MicroVM ABI.
pub fn sanitize_cpuid(leaf: u32, subleaf: u32, raw: (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
    match (leaf, subleaf) {
        (0x4000_0000, _) => (
            0x4000_0001,
            u32::from_le_bytes(*b"WMOS"),
            u32::from_le_bytes(*b"Micr"),
            u32::from_le_bytes(*b"oVM\0"),
        ),
        (0x4000_0001, _) => (0x0006_0000, 0, 0, 0),
        (0, _) => (raw.0.min(0x0D), raw.1, raw.2, raw.3),
        (1, _) => {
            let ebx = (raw.1 & 0x0000_FFFF) | (1u32 << 16);
            let ecx = (raw.2 & !CPUID_LEAF1_ECX_CLEAR) | CPUID_LEAF1_ECX_HYPERVISOR;
            let edx = raw.3 & CPUID_LEAF1_EDX_KEEP;
            (raw.0, ebx, ecx, edx)
        }
        (7, _) | (0x0A, _) | (0x0B, _) | (0x0D, _) | (0x1F, _) => (0, 0, 0, 0),
        (0x8000_0000, _) => (raw.0.min(0x8000_0008), raw.1, raw.2, raw.3),
        (0x8000_0001, _) => {
            let ecx = raw.2 & !CPUID_EXT1_ECX_CLEAR;
            let edx = raw.3 & CPUID_EXT1_EDX_KEEP;
            (raw.0, raw.1, ecx, edx)
        }
        (0x8000_0008, _) => (0x0000_3028, 0, 0, 0),
        _ => raw,
    }
}

/// Minimal virtual Local APIC register bank mapped at [`LAPIC_GPA`] (`0xFEE0_0000..0xFEE0_1000`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualLapic {
    pub id: u32,
    pub tpr: u32,
    pub ldr: u32,
    pub dfr: u32,
    pub svr: u32,
    pub esr: u32,
    pub icr_lo: u32,
    pub icr_hi: u32,
    pub lvt: [u32; 6],
    pub timer_init: u32,
    pub timer_div: u32,
    timer_start_tsc: u64,
}

impl Default for VirtualLapic {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualLapic {
    /// Creates a reset LAPIC with software-enable SVR `0x1FF` and all LVT entries masked.
    pub fn new() -> Self {
        Self {
            id: 0,
            tpr: 0,
            ldr: 0,
            dfr: 0xFFFF_FFFF,
            svr: LAPIC_SVR_DEFAULT,
            esr: 0,
            icr_lo: 0,
            icr_hi: 0,
            lvt: [LAPIC_LVT_MASKED; 6],
            timer_init: 0,
            timer_div: 0,
            timer_start_tsc: 0,
        }
    }

    /// Reads a 32-bit LAPIC register at byte offset `offset` within the 4 KiB LAPIC page.
    pub fn read(&self, offset: u64) -> u32 {
        match offset {
            LAPIC_REG_ID => self.id,
            LAPIC_REG_VER => LAPIC_VER_DEFAULT,
            LAPIC_REG_TPR => self.tpr,
            LAPIC_REG_EOI => 0,
            LAPIC_REG_LDR => self.ldr,
            LAPIC_REG_DFR => self.dfr,
            LAPIC_REG_SVR => self.svr,
            LAPIC_REG_ESR => self.esr,
            LAPIC_REG_ICR_LO => self.icr_lo,
            LAPIC_REG_ICR_HI => self.icr_hi,
            LAPIC_REG_LVT_TIMER..=LAPIC_REG_LVT_ERR if (offset & 0x0F) == 0 => {
                let idx = ((offset - LAPIC_REG_LVT_TIMER) / 0x10) as usize;
                self.lvt[idx]
            }
            LAPIC_REG_TIMER_INIT => self.timer_init,
            LAPIC_REG_TIMER_CUR => self.timer_current(cpu::rdtsc()),
            LAPIC_REG_TIMER_DIV => self.timer_div,
            _ => 0,
        }
    }

    /// Writes a 32-bit LAPIC register at byte offset `offset` within the 4 KiB LAPIC page.
    pub fn write(&mut self, offset: u64, val: u32) {
        match offset {
            LAPIC_REG_ID => self.id = val,
            LAPIC_REG_TPR => self.tpr = val,
            LAPIC_REG_EOI => {}
            LAPIC_REG_LDR => self.ldr = val,
            LAPIC_REG_DFR => self.dfr = val,
            LAPIC_REG_SVR => self.svr = val,
            LAPIC_REG_ESR => self.esr = 0,
            LAPIC_REG_ICR_LO => self.icr_lo = val,
            LAPIC_REG_ICR_HI => self.icr_hi = val,
            LAPIC_REG_LVT_TIMER..=LAPIC_REG_LVT_ERR if (offset & 0x0F) == 0 => {
                let idx = ((offset - LAPIC_REG_LVT_TIMER) / 0x10) as usize;
                self.lvt[idx] = val;
            }
            LAPIC_REG_TIMER_INIT => {
                self.timer_init = val;
                self.timer_start_tsc = cpu::rdtsc();
            }
            LAPIC_REG_TIMER_DIV => self.timer_div = val,
            _ => {}
        }
    }

    fn timer_current(&self, now_tsc: u64) -> u32 {
        if self.timer_init == 0 {
            return 0;
        }
        let elapsed = now_tsc.wrapping_sub(self.timer_start_tsc);
        self.timer_init.saturating_sub(elapsed.min(u32::MAX as u64) as u32)
    }
}

/// Legacy PC I/O port chipset state (8259 PIC, 8254 PIT, Port 0x61, CMOS RTC, PCI stub, Reset).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VirtualChipset {
    pub pic_master_imr: u8,
    pub pic_slave_imr: u8,
    pic_master_vector_base: u8,
    pic_slave_vector_base: u8,
    pic_master_icw_left: u8,
    pic_slave_icw_left: u8,
    pic_master_icw_idx: u8,
    pic_slave_icw_idx: u8,
    pic_master_ready: bool,
    pub pit_ch0_reload: u16,
    pub pit_ch2_reload: u16,
    pub pit_ch2_start_tsc: u64,
    pit_ch0_start_tsc: u64,
    pub pit_latch: u16,
    pub pit_toggle: u8,
    pit_latched_mask: u8,
    pub port61: u8,
    pub cmos_index: u8,
    pub pci_addr: u32,
    pub reboot_requested: bool,
}

impl Default for VirtualChipset {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualChipset {
    /// Creates a reset legacy PC chipset with masked PIC lines and monotonic TSC-backed PIT.
    pub fn new() -> Self {
        let now = cpu::rdtsc();
        Self {
            pic_master_imr: 0xFF,
            pic_slave_imr: 0xFF,
            pic_master_vector_base: 0x20,
            pic_slave_vector_base: 0x28,
            pic_master_icw_left: 0,
            pic_slave_icw_left: 0,
            pic_master_icw_idx: 0,
            pic_slave_icw_idx: 0,
            pic_master_ready: false,
            pit_ch0_reload: 0,
            pit_ch2_reload: 0,
            pit_ch2_start_tsc: now,
            pit_ch0_start_tsc: now,
            pit_latch: 0,
            pit_toggle: 0,
            pit_latched_mask: 0,
            port61: 0,
            cmos_index: 0,
            pci_addr: 0,
            reboot_requested: false,
        }
    }

    /// Handles a guest `IN` instruction on legacy PC I/O ports (masked by operand `size` in bytes).
    pub fn io_in(&mut self, port: u16, size: u8, uart: &mut VirtualUart16550) -> u32 {
        let raw = match port {
            UART_COM1_BASE..=UART_COM1_END => uart.read_port(port) as u32,
            0x20 | 0xA0 => 0,
            0x21 => self.pic_master_imr as u32,
            0xA1 => self.pic_slave_imr as u32,
            0x40..=0x42 => self.read_pit_counter((port - 0x40) as u8) as u32,
            0x61 => self.read_port61() as u32,
            0x71 => self.read_cmos() as u32,
            0xCF8..=0xCFF => 0xFFFF_FFFF,
            0x60 | 0x64 => 0xFF,
            _ => 0xFF,
        };
        match size {
            1 => raw & 0xFF,
            2 => raw & 0xFFFF,
            _ => raw,
        }
    }

    /// Returns `true` after Linux completes 8259A master PIC init and unmasks legacy `irq` (`0..8`).
    pub fn is_irq_unmasked(&self, irq: u8) -> bool {
        self.pic_master_ready && irq < 8 && (self.pic_master_imr & (1u8 << irq)) == 0
    }

    /// Returns the guest interrupt vector programmed via 8259A ICW2 for legacy `irq` (`0..16`).
    pub fn irq_vector(&self, irq: u8) -> u8 {
        if irq < 8 {
            self.pic_master_vector_base.wrapping_add(irq)
        } else {
            self.pic_slave_vector_base.wrapping_add(irq.saturating_sub(8) & 0x07)
        }
    }

    /// Handles a guest `OUT` instruction on legacy PC I/O ports.
    pub fn io_out(&mut self, port: u16, _size: u8, val: u32, uart: &mut VirtualUart16550) {
        let b = (val & 0xFF) as u8;
        match port {
            UART_COM1_BASE..=UART_COM1_END => uart.write_port(port, b),
            0x20 => {
                if (b & 0x10) != 0 {
                    self.pic_master_icw_left = if (b & 0x01) != 0 { 3 } else { 2 };
                    self.pic_master_icw_idx = 2;
                    self.pic_master_ready = false;
                    self.pic_master_imr = 0xFF;
                }
            }
            0xA0 => {
                if (b & 0x10) != 0 {
                    self.pic_slave_icw_left = if (b & 0x01) != 0 { 3 } else { 2 };
                    self.pic_slave_icw_idx = 2;
                    self.pic_slave_imr = 0xFF;
                }
            }
            0x21 => {
                if self.pic_master_icw_left > 0 {
                    if self.pic_master_icw_idx == 2 {
                        self.pic_master_vector_base = b & 0xF8;
                    }
                    self.pic_master_icw_idx = self.pic_master_icw_idx.saturating_add(1);
                    self.pic_master_icw_left -= 1;
                    if self.pic_master_icw_left == 0 {
                        self.pic_master_ready = true;
                        self.pic_master_icw_idx = 0;
                    }
                } else {
                    self.pic_master_imr = b;
                }
            }
            0xA1 => {
                if self.pic_slave_icw_left > 0 {
                    if self.pic_slave_icw_idx == 2 {
                        self.pic_slave_vector_base = b & 0xF8;
                    }
                    self.pic_slave_icw_idx = self.pic_slave_icw_idx.saturating_add(1);
                    self.pic_slave_icw_left -= 1;
                    if self.pic_slave_icw_left == 0 {
                        self.pic_slave_icw_idx = 0;
                    }
                } else {
                    self.pic_slave_imr = b;
                }
            }
            0x40..=0x43 => self.write_pit(port, b),
            0x61 => {
                let prev = self.port61;
                self.port61 = (val & 0x0F) as u8;
                if (prev & 0x01) == 0 && (self.port61 & 0x01) != 0 {
                    self.pit_ch2_start_tsc = cpu::rdtsc();
                }
            }
            0x70 => self.cmos_index = (val as u8) & 0x7F,
            0x64 if (val & 0xFF) == 0xFE => self.reboot_requested = true,
            0xCF9 if (val & 0x04) != 0 => self.reboot_requested = true,
            0xCF8 => self.pci_addr = val,
            0x80 => {}
            _ => {}
        }
    }

    fn pit_counter_value(&self, ch: u8, now_tsc: u64) -> u16 {
        let (reload, start_tsc) = match ch {
            0 => (self.pit_ch0_reload, self.pit_ch0_start_tsc),
            2 => (self.pit_ch2_reload, self.pit_ch2_start_tsc),
            _ => return 0xFFFF,
        };
        let period = if reload == 0 {
            0x1_0000u64
        } else {
            reload as u64
        };
        let elapsed = now_tsc.wrapping_sub(start_tsc);
        ((period - 1).wrapping_sub(elapsed % period)) as u16
    }

    fn read_pit_counter(&mut self, ch: u8) -> u8 {
        if ch > 2 {
            return 0xFF;
        }
        let bit = 1u8 << ch;
        let value = if (self.pit_latched_mask & bit) != 0 {
            self.pit_latch
        } else {
            self.pit_counter_value(ch, cpu::rdtsc())
        };
        let is_high = (self.pit_toggle & bit) != 0;
        self.pit_toggle ^= bit;
        if is_high {
            self.pit_latched_mask &= !bit;
            (value >> 8) as u8
        } else {
            (value & 0xFF) as u8
        }
    }

    fn write_pit(&mut self, port: u16, val: u8) {
        let now = cpu::rdtsc();
        match port {
            0x43 => {
                let ch = (val >> 6) & 0x03;
                let access = (val >> 4) & 0x03;
                if ch <= 2 {
                    let bit = 1u8 << ch;
                    self.pit_toggle &= !bit;
                    if access == 0 {
                        self.pit_latch = self.pit_counter_value(ch, now);
                        self.pit_latched_mask |= bit;
                    } else if ch == 0 {
                        self.pit_latched_mask &= !bit;
                        self.pit_ch0_start_tsc = now;
                    } else if ch == 2 {
                        self.pit_latched_mask &= !bit;
                        self.pit_ch2_start_tsc = now;
                    }
                }
            }
            0x40 => {
                let bit = 1u8 << 0;
                if (self.pit_toggle & bit) == 0 {
                    self.pit_ch0_reload = (self.pit_ch0_reload & 0xFF00) | (val as u16);
                } else {
                    self.pit_ch0_reload = (self.pit_ch0_reload & 0x00FF) | ((val as u16) << 8);
                    self.pit_ch0_start_tsc = now;
                }
                self.pit_toggle ^= bit;
            }
            0x42 => {
                let bit = 1u8 << 2;
                if (self.pit_toggle & bit) == 0 {
                    self.pit_ch2_reload = (self.pit_ch2_reload & 0xFF00) | (val as u16);
                } else {
                    self.pit_ch2_reload = (self.pit_ch2_reload & 0x00FF) | ((val as u16) << 8);
                }
                self.pit_ch2_start_tsc = now;
                self.pit_toggle ^= bit;
            }
            _ => {}
        }
    }

    fn read_port61(&self) -> u8 {
        let mut out = self.port61 & 0x0F;
        if cpu::rdtsc().wrapping_sub(self.pit_ch2_start_tsc) > PIT_CH2_EXPIRE_TICKS {
            out |= 0x20;
        }
        out
    }

    fn read_cmos(&self) -> u8 {
        // Static valid BCD timestamp: 2026-12-20 12:00:00 (Sunday), UIP=0, 24-hour BCD mode.
        match self.cmos_index {
            0x00 => 0x00, // seconds
            0x02 => 0x00, // minutes
            0x04 => 0x12, // hours
            0x06 => 0x01, // weekday (Sunday)
            0x07 => 0x20, // day of month
            0x08 => 0x12, // month
            0x09 => 0x26, // year
            0x0A => 0x26, // Status A (UIP bit 7 = 0)
            0x0B => 0x02, // Status B (24-hour BCD)
            0x32 => 0x20, // century
            _ => 0x00,
        }
    }
}

/// Decoded x86-64 memory-mapped I/O instruction (`MOV` / `MOVZX`) for EPT/NPT MMIO exits.
///
/// When `zero_extend` is `true` (`0x0F 0xB6` / `0x0F 0xB7`), the caller should load `size` bytes
/// from MMIO and store them with [`gpr_write`] at width `4` (zero-extending to 64 bits).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedMmioInsn {
    pub len: u8,
    pub is_write: bool,
    pub size: u8,
    pub reg: u8,
    pub imm: Option<u32>,
    pub zero_extend: bool,
}

/// Decodes a memory-referencing x86-64 `MOV` or `MOVZX` instruction starting at `bytes[0]`.
///
/// Supports legacy prefixes (`0x66`, `0x67`, `0xF0`/`0xF2`/`0xF3`, segment overrides), `REX`,
/// `ModR/M` (including RIP-relative `disp32`), `SIB` (including `mod=0, base=5` `disp32`), and
/// `disp8`/`disp32` displacements. Returns `None` for truncated, register-only, or unsupported encodings.
pub fn decode_mmio_insn(bytes: &[u8]) -> Option<DecodedMmioInsn> {
    let mut idx = 0usize;
    let mut op_size_66 = false;
    let mut rex = 0u8;

    while idx < bytes.len() && idx < MAX_X86_INSN_LEN {
        let b = bytes[idx];
        match b {
            0x66 => op_size_66 = true,
            0x67 | 0xF0 | 0xF2 | 0xF3 | 0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 => {}
            0x40..=0x4F => {
                rex = b;
                idx += 1;
                break;
            }
            _ => break,
        }
        idx += 1;
    }

    let rex_w = (rex & 0x08) != 0;
    let rex_r = (rex & 0x04) != 0;
    let op_size_var = if rex_w {
        8
    } else if op_size_66 {
        2
    } else {
        4
    };

    let op = *bytes.get(idx)?;
    idx += 1;

    let (is_write, size, zero_extend, imm_len, require_reg_zero) = match op {
        0x88 => (true, 1u8, false, 0usize, false),
        0x89 => (true, op_size_var, false, 0usize, false),
        0x8A => (false, 1u8, false, 0usize, false),
        0x8B => (false, op_size_var, false, 0usize, false),
        0xC6 => (true, 1u8, false, 1usize, true),
        0xC7 => (
            true,
            op_size_var,
            false,
            if op_size_66 && !rex_w { 2 } else { 4 },
            true,
        ),
        0x0F => {
            let op2 = *bytes.get(idx)?;
            idx += 1;
            match op2 {
                0xB6 => (false, 1u8, true, 0usize, false),
                0xB7 => (false, 2u8, true, 0usize, false),
                _ => return None,
            }
        }
        _ => return None,
    };

    let modrm = *bytes.get(idx)?;
    idx += 1;
    let mod_bits = (modrm >> 6) & 0x03;
    let reg_field = (modrm >> 3) & 0x07;
    let rm = modrm & 0x07;

    if mod_bits == 0x03 {
        return None;
    }
    if require_reg_zero && reg_field != 0 {
        return None;
    }

    let mut disp_len = 0usize;
    if rm == 0x04 {
        let sib = *bytes.get(idx)?;
        idx += 1;
        let base = sib & 0x07;
        if mod_bits == 0x00 && base == 0x05 {
            disp_len = 4;
        }
    } else if mod_bits == 0x00 && rm == 0x05 {
        disp_len = 4;
    }

    match mod_bits {
        0x01 => disp_len = 1,
        0x02 => disp_len = 4,
        _ => {}
    }

    idx = idx.checked_add(disp_len)?;
    if idx > bytes.len() {
        return None;
    }

    let imm = match imm_len {
        0 => None,
        1 => {
            let b0 = *bytes.get(idx)?;
            idx += 1;
            Some(b0 as u32)
        }
        2 => {
            let slice = bytes.get(idx..idx.checked_add(2)?)?;
            idx += 2;
            Some(u16::from_le_bytes([slice[0], slice[1]]) as u32)
        }
        4 => {
            let slice = bytes.get(idx..idx.checked_add(4)?)?;
            idx += 4;
            Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
        }
        _ => return None,
    };

    if idx > MAX_X86_INSN_LEN {
        return None;
    }

    let reg = reg_field | if rex_r { 8 } else { 0 };
    Some(DecodedMmioInsn {
        len: idx as u8,
        is_write,
        size,
        reg,
        imm,
        zero_extend,
    })
}

/// Reads a 64-bit guest general-purpose register (`0..=15`) using standard x86-64 indexing.
#[inline]
pub fn gpr_read(regs: &[u64; 16], reg: u8) -> u64 {
    regs.get(reg as usize).copied().unwrap_or(0)
}

/// Writes `val` to guest general-purpose register `reg` (`0..=15`) with architectural width semantics.
///
/// 32-bit writes (`size == 4`) zero-extend into the full 64-bit register; 8-bit and 16-bit writes
/// preserve the upper bits.
#[inline]
pub fn gpr_write(regs: &mut [u64; 16], reg: u8, size: u8, val: u64) {
    let Some(slot) = regs.get_mut(reg as usize) else {
        return;
    };
    match size {
        1 => *slot = (*slot & !0xFF) | (val & 0xFF),
        2 => *slot = (*slot & !0xFFFF) | (val & 0xFFFF),
        4 => *slot = val & 0xFFFF_FFFF,
        _ => *slot = val,
    }
}

/// Self-tests the guest MSR bank, CPUID sanitizer, legacy chipset, virtual LAPIC, and MMIO decoder.
pub fn microvm_io_selftest() -> bool {
    // 1. Guest MSR bank.
    let mut msrs = GuestMsrBank::new();
    if msrs.read_msr(MSR_IA32_APIC_BASE) != DEFAULT_APIC_BASE
        || msrs.read_msr(MSR_IA32_MISC_ENABLE) != DEFAULT_MISC_ENABLE
        || msrs.read_msr(MSR_IA32_MTRR_DEF_TYPE) != DEFAULT_MTRR_DEF_TYPE
        || msrs.read_msr(MSR_IA32_MTRRCAP) != 0
        || msrs.read_msr(MSR_IA32_ARCH_CAPABILITIES) != 0
        || msrs.read_msr(MSR_IA32_BIOS_SIGN_ID) != 0
        || msrs.read_msr(MSR_IA32_PLATFORM_ID) != 0
        || msrs.read_msr(MSR_KVM_WALL_CLOCK_NEW) != 0
        || msrs.read_msr(0xDEAD_BEEF) != 0
    {
        return false;
    }
    let _ = msrs.read_msr(MSR_IA32_TSC);
    msrs.write_msr(MSR_IA32_EFER, DEFAULT_EFER_LONG_MODE | EFER_SVME_BIT | (1 << 11));
    msrs.write_msr(MSR_IA32_LSTAR, 0xFFFF_8000_0000_1234);
    msrs.write_msr(MSR_IA32_KERNEL_GS_BASE, 0xFFFF_9000_0000_5678);
    if (msrs.read_msr(MSR_IA32_EFER) & EFER_SVME_BIT) != 0
        || (msrs.read_msr(MSR_IA32_EFER) & (1 << 11)) == 0
        || msrs.read_msr(MSR_IA32_LSTAR) != 0xFFFF_8000_0000_1234
        || msrs.read_msr(MSR_IA32_KERNEL_GS_BASE) != 0xFFFF_9000_0000_5678
    {
        return false;
    }

    // 2. CPUID sanitization.
    let hv0 = sanitize_cpuid(0x4000_0000, 0, (0, 0, 0, 0));
    let hv1 = sanitize_cpuid(0x4000_0001, 0, (0, 0, 0, 0));
    if hv0
        != (
            0x4000_0001,
            u32::from_le_bytes(*b"WMOS"),
            u32::from_le_bytes(*b"Micr"),
            u32::from_le_bytes(*b"oVM\0"),
        )
        || hv1 != (0x0006_0000, 0, 0, 0)
    {
        return false;
    }
    if sanitize_cpuid(0, 0, (0x20, 1, 2, 3)).0 != 0x0D {
        return false;
    }
    let l1 = sanitize_cpuid(1, 0, (0x0009_06EA, 0x0F08_0800, 0x7FFF_FFFF, 0xFFFF_FFFF));
    if (l1.1 >> 16) != 0x01
        || (l1.2 & CPUID_LEAF1_ECX_HYPERVISOR) == 0
        || (l1.2 & CPUID_LEAF1_ECX_CLEAR) != 0
        || (l1.3 & ((1 << 22) | (1 << 29) | (1 << 31))) != 0
    {
        return false;
    }
    if sanitize_cpuid(7, 0, (1, 0xFFFF, 0xFFFF, 0xFFFF)) != (0, 0, 0, 0)
        || sanitize_cpuid(0x0A, 0, (1, 2, 3, 4)) != (0, 0, 0, 0)
        || sanitize_cpuid(0x0B, 0, (1, 2, 3, 4)) != (0, 0, 0, 0)
        || sanitize_cpuid(0x0D, 0, (1, 2, 3, 4)) != (0, 0, 0, 0)
        || sanitize_cpuid(0x1F, 0, (1, 2, 3, 4)) != (0, 0, 0, 0)
        || sanitize_cpuid(0x8000_0000, 0, (0x8000_0020, 0, 0, 0)).0 != 0x8000_0008
        || sanitize_cpuid(0x8000_0008, 0, (0, 0, 0, 0)) != (0x0000_3028, 0, 0, 0)
    {
        return false;
    }
    let ext1 = sanitize_cpuid(0x8000_0001, 0, (0, 0, 0xFFFF_FFFF, 0xFFFF_FFFF));
    if (ext1.2 & CPUID_EXT1_ECX_CLEAR) != 0 || ext1.3 != CPUID_EXT1_EDX_KEEP {
        return false;
    }

    // 3. Legacy chipset (PIC, PIT, Port 0x61, CMOS, PCI, reboot, UART).
    let mut uart = VirtualUart16550::new();
    uart.set_forward_serial(false);
    let mut chip = VirtualChipset::new();
    chip.io_out(0x21, 1, 0xB8, &mut uart);
    chip.io_out(0xA1, 1, 0xFE, &mut uart);
    chip.io_out(0x43, 1, 0x36, &mut uart);
    chip.io_out(0x40, 1, 0x34, &mut uart);
    chip.io_out(0x40, 1, 0x12, &mut uart);
    chip.io_out(0x61, 1, 0x01, &mut uart);
    chip.pit_ch2_start_tsc = cpu::rdtsc().wrapping_sub(PIT_CH2_EXPIRE_TICKS + 100);
    chip.io_out(0x70, 1, 0x0A, &mut uart);
    let cmos_a = chip.io_in(0x71, 1, &mut uart);
    chip.io_out(0x70, 1, 0x0B, &mut uart);
    let cmos_b = chip.io_in(0x71, 1, &mut uart);
    chip.io_out(0x70, 1, 0x32, &mut uart);
    let cmos_c = chip.io_in(0x71, 1, &mut uart);
    chip.io_out(0x70, 1, 0x09, &mut uart);
    let cmos_y = chip.io_in(0x71, 1, &mut uart);
    chip.io_out(UART_COM1_BASE, 1, b'H' as u32, &mut uart);
    let _pit_lo = chip.io_in(0x40, 1, &mut uart);
    let _pit_hi = chip.io_in(0x40, 1, &mut uart);
    if chip.io_in(0x21, 1, &mut uart) != 0xB8
        || chip.io_in(0xA1, 1, &mut uart) != 0xFE
        || (chip.io_in(0x61, 1, &mut uart) & 0x20) == 0
        || cmos_a != 0x26
        || cmos_b != 0x02
        || cmos_c != 0x20
        || cmos_y != 0x26
        || chip.io_in(0xCF8, 4, &mut uart) != 0xFFFF_FFFF
        || chip.io_in(0x60, 1, &mut uart) != 0xFF
        || chip.io_in(0x1234, 1, &mut uart) != 0xFF
        || uart.tx_bytes() != b"H"
    {
        return false;
    }
    chip.io_out(0x64, 1, 0xFE, &mut uart);
    if !chip.reboot_requested {
        return false;
    }
    chip.reboot_requested = false;
    chip.io_out(0xCF9, 1, 0x06, &mut uart);
    if !chip.reboot_requested {
        return false;
    }
    // Verify 8259A ICW1..ICW4 vector base remapping (Linux uses master 0x30, slave 0x38).
    chip.io_out(0x20, 1, 0x11, &mut uart);
    chip.io_out(0x21, 1, 0x30, &mut uart);
    chip.io_out(0x21, 1, 0x04, &mut uart);
    chip.io_out(0x21, 1, 0x01, &mut uart);
    chip.io_out(0x21, 1, 0xDE, &mut uart);
    if chip.irq_vector(0) != 0x30
        || chip.irq_vector(5) != 0x35
        || !chip.is_irq_unmasked(0)
        || !chip.is_irq_unmasked(5)
    {
        return false;
    }

    // 4. Virtual LAPIC.
    let mut lapic = VirtualLapic::new();
    lapic.write(LAPIC_REG_TPR, 0x40);
    lapic.write(LAPIC_REG_TIMER_DIV, 0x03);
    lapic.write(LAPIC_REG_TIMER_INIT, 100_000);
    lapic.write(LAPIC_REG_LVT_TIMER, 0x0002_00EF);
    lapic.write(LAPIC_REG_EOI, 0);
    if lapic.read(LAPIC_REG_VER) != LAPIC_VER_DEFAULT
        || lapic.read(LAPIC_REG_SVR) != LAPIC_SVR_DEFAULT
        || lapic.read(LAPIC_REG_TPR) != 0x40
        || lapic.read(LAPIC_REG_TIMER_DIV) != 0x03
        || lapic.read(LAPIC_REG_TIMER_INIT) != 100_000
        || lapic.read(LAPIC_REG_LVT_TIMER) != 0x0002_00EF
        || lapic.timer_current(lapic.timer_start_tsc.wrapping_add(250)) != 99_750
    {
        return false;
    }

    // 5. Pure-Rust x86-64 MMIO instruction decoder + GPR width semantics.
    let cases: [(&[u8], DecodedMmioInsn); 10] = [
        (
            &[0x8B, 0x07],
            DecodedMmioInsn { len: 2, is_write: false, size: 4, reg: 0, imm: None, zero_extend: false },
        ),
        (
            &[0x48, 0x8B, 0x44, 0x24, 0x08],
            DecodedMmioInsn { len: 5, is_write: false, size: 8, reg: 0, imm: None, zero_extend: false },
        ),
        (
            &[0x44, 0x89, 0x4C, 0x85, 0x10],
            DecodedMmioInsn { len: 5, is_write: true, size: 4, reg: 9, imm: None, zero_extend: false },
        ),
        (
            &[0x66, 0x89, 0x07],
            DecodedMmioInsn { len: 3, is_write: true, size: 2, reg: 0, imm: None, zero_extend: false },
        ),
        (
            &[0x8A, 0x15, 0x10, 0x00, 0x00, 0x00],
            DecodedMmioInsn { len: 6, is_write: false, size: 1, reg: 2, imm: None, zero_extend: false },
        ),
        (
            &[0x88, 0x04, 0x25, 0x00, 0x00, 0x00, 0xE0],
            DecodedMmioInsn { len: 7, is_write: true, size: 1, reg: 0, imm: None, zero_extend: false },
        ),
        (
            &[0xC7, 0x07, 0x78, 0x56, 0x34, 0x12],
            DecodedMmioInsn { len: 6, is_write: true, size: 4, reg: 0, imm: Some(0x1234_5678), zero_extend: false },
        ),
        (
            &[0xC6, 0x47, 0x04, 0xAB],
            DecodedMmioInsn { len: 4, is_write: true, size: 1, reg: 0, imm: Some(0xAB), zero_extend: false },
        ),
        (
            &[0x0F, 0xB6, 0x4F, 0x05],
            DecodedMmioInsn { len: 4, is_write: false, size: 1, reg: 1, imm: None, zero_extend: true },
        ),
        (
            &[0x0F, 0xB7, 0x16],
            DecodedMmioInsn { len: 3, is_write: false, size: 2, reg: 2, imm: None, zero_extend: true },
        ),
    ];
    for (bytes, expected) in cases {
        if decode_mmio_insn(bytes) != Some(expected) {
            return false;
        }
    }
    if decode_mmio_insn(&[0x89, 0xC0]).is_some() || decode_mmio_insn(&[0xC7, 0x0F, 0, 0, 0, 0]).is_some() {
        return false;
    }

    let mut regs = [0xFFFF_FFFF_FFFF_FFFFu64; 16];
    gpr_write(&mut regs, 0, 1, 0x42);
    gpr_write(&mut regs, 1, 2, 0x1234);
    gpr_write(&mut regs, 2, 4, 0xDEAD_BEEF);
    if gpr_read(&regs, 0) != 0xFFFF_FFFF_FFFF_FF42
        || gpr_read(&regs, 1) != 0xFFFF_FFFF_FFFF_1234
        || gpr_read(&regs, 2) != 0x0000_0000_DEAD_BEEF
    {
        return false;
    }

    crate::serial_println!(
        "[wmos] microvm_io selftest ok msr=ok cpuid=ok chipset=ok lapic=ok mmio_dec=ok"
    );
    true
}
