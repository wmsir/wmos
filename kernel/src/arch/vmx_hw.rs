//! Real hardware Intel VT-x (VMX + 4-level EPT) and AMD-V (SVM + 4-level NPT) hypervisor engine.
//!
//! Pure Rust Stable `#![no_std]` plus `core::arch::global_asm!` execution trampolines.
//! Safely probes BIOS/MSR lock bits before touching virtualization registers so non-VT-x /
//! locked-off hosts never panic or triple-fault.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;
use core::arch::{asm, global_asm};
use core::ptr::{copy_nonoverlapping, read_unaligned, read_volatile, write_bytes, write_volatile};

use crate::mem::{pmm, vmm};
use crate::serial_println;

const PAGE_SIZE: u64 = 4096;
const PAGE_MASK: u64 = 0x000F_FFFF_FFFF_F000;

// Architectural MSRs (Intel SDM Vol. 3C/3D & AMD APM Vol. 2).
const IA32_FEATURE_CONTROL: u32 = 0x0000_003A;
const IA32_SYSENTER_CS: u32 = 0x0000_0174;
const IA32_SYSENTER_ESP: u32 = 0x0000_0175;
const IA32_SYSENTER_EIP: u32 = 0x0000_0176;
const IA32_PAT: u32 = 0x0000_0277;
const IA32_VMX_BASIC: u32 = 0x0000_0480;
const IA32_VMX_PINBASED_CTLS: u32 = 0x0000_0481;
const IA32_VMX_PROCBASED_CTLS: u32 = 0x0000_0482;
const IA32_VMX_EXIT_CTLS: u32 = 0x0000_0483;
const IA32_VMX_ENTRY_CTLS: u32 = 0x0000_0484;
const IA32_VMX_CR0_FIXED0: u32 = 0x0000_0486;
const IA32_VMX_CR0_FIXED1: u32 = 0x0000_0487;
const IA32_VMX_CR4_FIXED0: u32 = 0x0000_0488;
const IA32_VMX_CR4_FIXED1: u32 = 0x0000_0489;
const IA32_VMX_PROCBASED_CTLS2: u32 = 0x0000_048B;
const IA32_VMX_EPT_VPID_CAP: u32 = 0x0000_048C;
const IA32_VMX_TRUE_PINBASED_CTLS: u32 = 0x0000_048D;
const IA32_VMX_TRUE_PROCBASED_CTLS: u32 = 0x0000_048E;
const IA32_VMX_TRUE_EXIT_CTLS: u32 = 0x0000_048F;
const IA32_VMX_TRUE_ENTRY_CTLS: u32 = 0x0000_0490;
const IA32_EFER: u32 = 0xC000_0080;
const IA32_STAR: u32 = 0xC000_0081;
const IA32_LSTAR: u32 = 0xC000_0082;
const IA32_CSTAR: u32 = 0xC000_0083;
const IA32_FMASK: u32 = 0xC000_0084;
const IA32_FS_BASE: u32 = 0xC000_0100;
const IA32_GS_BASE: u32 = 0xC000_0101;
const IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;
const AMD_VM_CR: u32 = 0xC001_0114;
const AMD_VM_HSAVE_PA: u32 = 0xC001_0117;

// Control register / EFER / IA32_FEATURE_CONTROL bits.
const FC_LOCK: u64 = 1 << 0;
const FC_ENABLE_VMX_OUTSIDE_SMX: u64 = 1 << 2;
const CR4_PAE: u64 = 1 << 5;
const CR4_VMXE: u64 = 1 << 13;
const CR4_OSXSAVE: u64 = 1 << 18;
const EFER_SVME: u64 = 1 << 12;
const GUEST_EFER_INTEL: u64 = 0x0500; // LME | LMA
const GUEST_EFER_AMD: u64 = 0x1501; // SCE | LME | LMA | SVME
const DEFAULT_PAT: u64 = 0x0007_0406_0007_0406;
const VM_CR_SVMDIS: u64 = 1 << 4;

// Guest page-table entry bits and physical address masks.
const PTE_PRESENT: u64 = 1 << 0;
const PTE_PS: u64 = 1 << 7;
const PHYS_ADDR_MASK_2M: u64 = 0x000F_FFFF_FFE0_0000;
const PHYS_ADDR_MASK_1G: u64 = 0x000F_FFFF_C000_0000;

// Intel EPT paging-structure bits.
const EPT_RWX: u64 = 0x07;
const EPT_MEMTYPE_WB_FIELD: u64 = 6 << 3;
const EPT_IPAT: u64 = 1 << 6;
const EPTP_WB: u64 = 6;
const EPTP_WALK_LEN_4: u64 = 3 << 3;
const NPT_RWU: u64 = 0x07;

// Intel VMX control bits.
const PIN_EXT_INTR_EXITING: u32 = 1 << 0;
const CPU_HLT_EXITING: u32 = 1 << 7;
const CPU_UNCOND_IO_EXITING: u32 = 1 << 24;
const CPU_ACTIVATE_SECONDARY: u32 = 1 << 31;
const CPU2_ENABLE_EPT: u32 = 1 << 1;
const CPU2_UNRESTRICTED_GUEST: u32 = 1 << 7;
const EXIT_HOST_ADDR_SPACE_SIZE: u32 = 1 << 9;
const EXIT_LOAD_IA32_EFER: u32 = 1 << 21;
const ENTRY_IA32E_MODE_GUEST: u32 = 1 << 9;
const ENTRY_LOAD_IA32_EFER: u32 = 1 << 15;

// Intel SDM Vol. 3D Appendix B VMCS field encodings.
const VMCS_EPT_POINTER: u32 = 0x201A;
const VMCS_GUEST_PHYSICAL_ADDR: u32 = 0x2400;
const VMCS_LINK_POINTER: u32 = 0x2800;
const VMCS_GUEST_IA32_PAT: u32 = 0x2804;
const VMCS_GUEST_IA32_EFER: u32 = 0x2806;
const VMCS_HOST_IA32_EFER: u32 = 0x2C02;

const VMCS_PIN_BASED_CTLS: u32 = 0x4000;
const VMCS_PROC_BASED_CTLS: u32 = 0x4002;
const VMCS_EXCEPTION_BITMAP: u32 = 0x4004;
const VMCS_VM_EXIT_CTLS: u32 = 0x400C;
const VMCS_VM_ENTRY_CTLS: u32 = 0x4012;
const VMCS_VM_ENTRY_INTR_INFO: u32 = 0x4016;
const VMCS_PROC_BASED_CTLS2: u32 = 0x401E;
const VMCS_VM_INSTR_ERROR: u32 = 0x4400;
const VMCS_EXIT_REASON: u32 = 0x4402;
const VMCS_EXIT_INSTR_LEN: u32 = 0x440C;
const VMCS_EXIT_INSTR_INFO: u32 = 0x440E;

const VMCS_GUEST_ES_SEL: u32 = 0x0800;
const VMCS_GUEST_CS_SEL: u32 = 0x0802;
const VMCS_GUEST_SS_SEL: u32 = 0x0804;
const VMCS_GUEST_DS_SEL: u32 = 0x0806;
const VMCS_GUEST_FS_SEL: u32 = 0x0808;
const VMCS_GUEST_GS_SEL: u32 = 0x080A;
const VMCS_GUEST_LDTR_SEL: u32 = 0x080C;
const VMCS_GUEST_TR_SEL: u32 = 0x080E;

const VMCS_HOST_ES_SEL: u32 = 0x0C00;
const VMCS_HOST_CS_SEL: u32 = 0x0C02;
const VMCS_HOST_SS_SEL: u32 = 0x0C04;
const VMCS_HOST_DS_SEL: u32 = 0x0C06;
const VMCS_HOST_FS_SEL: u32 = 0x0C08;
const VMCS_HOST_GS_SEL: u32 = 0x0C0A;
const VMCS_HOST_TR_SEL: u32 = 0x0C0C;

const VMCS_GUEST_ES_LIMIT: u32 = 0x4800;
const VMCS_GUEST_CS_LIMIT: u32 = 0x4802;
const VMCS_GUEST_SS_LIMIT: u32 = 0x4804;
const VMCS_GUEST_DS_LIMIT: u32 = 0x4806;
const VMCS_GUEST_FS_LIMIT: u32 = 0x4808;
const VMCS_GUEST_GS_LIMIT: u32 = 0x480A;
const VMCS_GUEST_LDTR_LIMIT: u32 = 0x480C;
const VMCS_GUEST_TR_LIMIT: u32 = 0x480E;
const VMCS_GUEST_GDTR_LIMIT: u32 = 0x4810;
const VMCS_GUEST_IDTR_LIMIT: u32 = 0x4812;

const VMCS_GUEST_ES_AR: u32 = 0x4814;
const VMCS_GUEST_CS_AR: u32 = 0x4816;
const VMCS_GUEST_SS_AR: u32 = 0x4818;
const VMCS_GUEST_DS_AR: u32 = 0x481A;
const VMCS_GUEST_FS_AR: u32 = 0x481C;
const VMCS_GUEST_GS_AR: u32 = 0x481E;
const VMCS_GUEST_LDTR_AR: u32 = 0x4820;
const VMCS_GUEST_TR_AR: u32 = 0x4822;
const VMCS_GUEST_INTERRUPTIBILITY: u32 = 0x4824;
const VMCS_GUEST_ACTIVITY_STATE: u32 = 0x4826;
const VMCS_GUEST_SYSENTER_CS: u32 = 0x482A;
const VMCS_HOST_SYSENTER_CS: u32 = 0x4C00;

const VMCS_CR0_GUEST_HOST_MASK: u32 = 0x6000;
const VMCS_CR4_GUEST_HOST_MASK: u32 = 0x6002;
const VMCS_CR0_READ_SHADOW: u32 = 0x6004;
const VMCS_CR4_READ_SHADOW: u32 = 0x6006;
const VMCS_EXIT_QUALIFICATION: u32 = 0x6400;

const VMCS_GUEST_CR0: u32 = 0x6800;
const VMCS_GUEST_CR3: u32 = 0x6802;
const VMCS_GUEST_CR4: u32 = 0x6804;
const VMCS_GUEST_ES_BASE: u32 = 0x6806;
const VMCS_GUEST_CS_BASE: u32 = 0x6808;
const VMCS_GUEST_SS_BASE: u32 = 0x680A;
const VMCS_GUEST_DS_BASE: u32 = 0x680C;
const VMCS_GUEST_FS_BASE: u32 = 0x680E;
const VMCS_GUEST_GS_BASE: u32 = 0x6810;
const VMCS_GUEST_LDTR_BASE: u32 = 0x6812;
const VMCS_GUEST_TR_BASE: u32 = 0x6814;
const VMCS_GUEST_GDTR_BASE: u32 = 0x6816;
const VMCS_GUEST_IDTR_BASE: u32 = 0x6818;
const VMCS_GUEST_DR7: u32 = 0x681A;
const VMCS_GUEST_RSP: u32 = 0x681C;
const VMCS_GUEST_RIP: u32 = 0x681E;
const VMCS_GUEST_RFLAGS: u32 = 0x6820;
const VMCS_GUEST_SYSENTER_ESP: u32 = 0x6824;
const VMCS_GUEST_SYSENTER_EIP: u32 = 0x6826;

const VMCS_HOST_CR0: u32 = 0x6C00;
const VMCS_HOST_CR3: u32 = 0x6C02;
const VMCS_HOST_CR4: u32 = 0x6C04;
const VMCS_HOST_FS_BASE: u32 = 0x6C06;
const VMCS_HOST_GS_BASE: u32 = 0x6C08;
const VMCS_HOST_TR_BASE: u32 = 0x6C0A;
const VMCS_HOST_GDTR_BASE: u32 = 0x6C0C;
const VMCS_HOST_IDTR_BASE: u32 = 0x6C0E;
const VMCS_HOST_SYSENTER_ESP: u32 = 0x6C10;
const VMCS_HOST_SYSENTER_EIP: u32 = 0x6C12;

// Intel VMX basic exit reasons.
const VMX_EXIT_EXT_INTR: u32 = 1;
const VMX_EXIT_CPUID: u32 = 10;
const VMX_EXIT_HLT: u32 = 12;
const VMX_EXIT_VMCALL: u32 = 18;
const VMX_EXIT_CR_ACCESS: u32 = 28;
const VMX_EXIT_IO: u32 = 30;
const VMX_EXIT_RDMSR: u32 = 31;
const VMX_EXIT_WRMSR: u32 = 32;
const VMX_EXIT_EPT_VIOLATION: u32 = 48;
const VMX_EXIT_XSETBV: u32 = 55;
const MAX_INTERNAL_VMX_EXITS: u32 = 64;

// AMD APM Vol. 2 Appendix B VMCB offsets.
const VMCB_INTERCEPT_VEC3: usize = 0x00C;
const VMCB_INTERCEPT_VEC4: usize = 0x010;
const VMCB_IOPM_BASE_PA: usize = 0x040;
const VMCB_MSRPM_BASE_PA: usize = 0x048;
const VMCB_GUEST_ASID: usize = 0x058;
const VMCB_TLB_CONTROL: usize = 0x05C;
const VMCB_INTERRUPT_SHADOW: usize = 0x060;
const VMCB_EXITCODE: usize = 0x070;
const VMCB_EXITINFO1: usize = 0x078;
const VMCB_EXITINFO2: usize = 0x080;
const VMCB_NP_ENABLE: usize = 0x090;
const VMCB_EVENTINJ: usize = 0x0A8;
const VMCB_N_CR3: usize = 0x0B0;
const VMCB_NRIP: usize = 0x0C8;

const VMCB_ES: usize = 0x400;
const VMCB_CS: usize = 0x410;
const VMCB_SS: usize = 0x420;
const VMCB_DS: usize = 0x430;
const VMCB_FS: usize = 0x440;
const VMCB_GS: usize = 0x450;
const VMCB_GDTR: usize = 0x460;
const VMCB_LDTR: usize = 0x470;
const VMCB_IDTR: usize = 0x480;
const VMCB_TR: usize = 0x490;
const VMCB_CPL: usize = 0x4CB;
const VMCB_EFER: usize = 0x4D0;
const VMCB_CR4: usize = 0x548;
const VMCB_CR3: usize = 0x550;
const VMCB_CR0: usize = 0x558;
const VMCB_DR7: usize = 0x560;
const VMCB_DR6: usize = 0x568;
const VMCB_RFLAGS: usize = 0x570;
const VMCB_RIP: usize = 0x578;
const VMCB_RSP: usize = 0x5D8;
const VMCB_RAX: usize = 0x5F8;
const VMCB_STAR: usize = 0x600;
const VMCB_LSTAR: usize = 0x608;
const VMCB_CSTAR: usize = 0x610;
const VMCB_SFMASK: usize = 0x618;
const VMCB_KERNEL_GS_BASE: usize = 0x620;
const VMCB_SYSENTER_CS: usize = 0x628;
const VMCB_SYSENTER_ESP: usize = 0x630;
const VMCB_SYSENTER_EIP: usize = 0x638;
const VMCB_G_PAT: usize = 0x6A8;

// AMD SVM intercept bits and exit codes.
const SVM_INT3_INTR: u32 = 1 << 0;
const SVM_INT3_CPUID: u32 = 1 << 18;
const SVM_INT3_HLT: u32 = 1 << 24;
const SVM_INT3_IOIO_PROT: u32 = 1 << 27;
const SVM_INT3_MSR_PROT: u32 = 1 << 28;
const SVM_INT3_SHUTDOWN: u32 = 1 << 31;
const SVM_INT4_VMRUN: u32 = 1 << 0;
const SVM_INT4_VMMCALL: u32 = 1 << 1;

const SVM_EXIT_INTR: u64 = 0x60;
const SVM_EXIT_CPUID: u64 = 0x72;
const SVM_EXIT_HLT: u64 = 0x78;
const SVM_EXIT_IOIO: u64 = 0x7B;
const SVM_EXIT_MSR: u64 = 0x7C;
const SVM_EXIT_SHUTDOWN: u64 = 0x7F;
const SVM_EXIT_VMMCALL: u64 = 0x81;
const SVM_EXIT_NPF: u64 = 0x400;
const SVM_EXIT_INVALID: u64 = u64::MAX;

// Event injection bit (valid external interrupt, type 0).
const INTR_INJ_VALID: u64 = 1 << 31;

// WMOS MicroVM ABI constants.
const WMOS_CPUID_LEAF: u32 = 0x4000_0000;
const WMOS_CPUID_MAX_LEAF: u32 = 0x4000_0001;
const WMOS_HC_VERSION: u64 = 0;
const WMOS_HC_ABI_VERSION: u64 = 0x0004_0002;
const COM1_DATA_PORT: u16 = 0x3F8;
const MAX_GUEST_OUT_BYTES: usize = 256;
const MAX_STRING_IO_STEPS: u64 = 4096;

const SELFTEST_RAM_BYTES: usize = 2 * 1024 * 1024;
const SELFTEST_PML4_GPA: u64 = 0x9000;
const SELFTEST_PDPT_GPA: u64 = 0xA000;
const SELFTEST_PD_GPA: u64 = 0xB000;
const SELFTEST_PD3_GPA: u64 = 0xC000;
const SELFTEST_CODE_GPA: u64 = 0x10_0000;
const SELFTEST_MSG_GPA: u64 = 0x10_0100;
const SELFTEST_STACK_GPA: u64 = 0x1F_F000;
const SELFTEST_SHM_GPA: u64 = 0xE000_0000;
const SELFTEST_SHM_MAGIC: u32 = 0x574D_4642; // "WMFB"
const SELFTEST_MSG: &[u8] = b"HELLO_FROM_HW_MICROVM\n";

global_asm!(
    r#"
.section .text,"ax",@progbits

.global wmos_svm_run
wmos_svm_run:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    pushfq
    cli

    push rdi
    push rsi
    push rdx

    clgi

    mov rax, rsi
    vmsave rax

    mov rax, rdi
    vmload rax

    mov rbx, [rdx + 0x08]
    mov rcx, [rdx + 0x10]
    mov rsi, [rdx + 0x20]
    mov rdi, [rdx + 0x28]
    mov rbp, [rdx + 0x30]
    mov r8,  [rdx + 0x40]
    mov r9,  [rdx + 0x48]
    mov r10, [rdx + 0x50]
    mov r11, [rdx + 0x58]
    mov r12, [rdx + 0x60]
    mov r13, [rdx + 0x68]
    mov r14, [rdx + 0x70]
    mov r15, [rdx + 0x78]
    mov rax, [rsp + 16]
    mov rdx, [rdx + 0x18]

    vmrun rax

    push rax
    mov rax, [rsp + 8]
    mov [rax + 0x08], rbx
    mov [rax + 0x10], rcx
    mov [rax + 0x18], rdx
    mov [rax + 0x20], rsi
    mov [rax + 0x28], rdi
    mov [rax + 0x30], rbp
    mov [rax + 0x40], r8
    mov [rax + 0x48], r9
    mov [rax + 0x50], r10
    mov [rax + 0x58], r11
    mov [rax + 0x60], r12
    mov [rax + 0x68], r13
    mov [rax + 0x70], r14
    mov [rax + 0x78], r15
    pop rax

    pop rdx
    pop rsi
    pop rdi

    mov rax, rdi
    vmsave rax
    mov rax, rsi
    vmload rax

    stgi
    popfq
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret

.global wmos_vmx_run
wmos_vmx_run:
    push rbx
    push rbp
    push r12
    push r13
    push r14
    push r15
    pushfq
    cli

    push rdi

    mov rax, 0x6C14
    vmwrite rax, rsp

    mov rax, 0x6C16
    lea rcx, [rip + wmos_vmx_exit_handler]
    vmwrite rax, rcx

    mov eax, esi

    mov rbx, [rdi + 0x08]
    mov rcx, [rdi + 0x10]
    mov rdx, [rdi + 0x18]
    mov rsi, [rdi + 0x20]
    mov rbp, [rdi + 0x30]
    mov r8,  [rdi + 0x40]
    mov r9,  [rdi + 0x48]
    mov r10, [rdi + 0x50]
    mov r11, [rdi + 0x58]
    mov r12, [rdi + 0x60]
    mov r13, [rdi + 0x68]
    mov r14, [rdi + 0x70]
    mov r15, [rdi + 0x78]

    test al, al
    mov rax, [rdi + 0x00]
    mov rdi, [rdi + 0x28]
    jnz 2f
    vmlaunch
    jmp 3f
2:
    vmresume
3:
    mov eax, 1
    jz 4f
    jmp 5f
4:
    mov eax, 2
5:
    pop rdi
    popfq
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    ret

wmos_vmx_exit_handler:
    push rdi
    mov rdi, [rsp + 8]
    mov [rdi + 0x00], rax
    mov [rdi + 0x08], rbx
    mov [rdi + 0x10], rcx
    mov [rdi + 0x18], rdx
    mov [rdi + 0x20], rsi
    pop rax
    mov [rdi + 0x28], rax
    mov [rdi + 0x30], rbp
    mov [rdi + 0x40], r8
    mov [rdi + 0x48], r9
    mov [rdi + 0x50], r10
    mov [rdi + 0x58], r11
    mov [rdi + 0x60], r12
    mov [rdi + 0x68], r13
    mov [rdi + 0x70], r14
    mov [rdi + 0x78], r15

    pop rdi
    popfq
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbp
    pop rbx
    xor eax, eax
    ret
"#
);

extern "C" {
    fn wmos_svm_run(guest_vmcb_phys: u64, host_vmcb_phys: u64, regs: *mut HwGuestRegs);
    fn wmos_vmx_run(regs: *mut HwGuestRegs, launched: u8) -> u32;
}

/// Active hardware virtualization engine selected by [`probe_hw_virt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwVirtBackend {
    IntelVmx,
    AmdSvm,
    None,
}

impl HwVirtBackend {
    /// Returns a stable lowercase identifier for serial diagnostics.
    pub const fn as_str(self) -> &'static str {
        match self {
            HwVirtBackend::IntelVmx => "intel-vmx",
            HwVirtBackend::AmdSvm => "amd-svm",
            HwVirtBackend::None => "none",
        }
    }
}

/// Hardware virtualization capabilities probed via CPUID and architectural lock MSRs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HwVirtCaps {
    pub intel_vmx_usable: bool,
    pub intel_ept_usable: bool,
    pub intel_unrestricted_guest: bool,
    pub amd_svm_usable: bool,
    pub amd_npt_usable: bool,
    pub amd_nrip_save: bool,
    pub vmx_revision_id: u32,
    pub vmx_true_ctls: bool,
    pub backend: HwVirtBackend,
}

/// Guest vCPU register bank matching the exact offsets consumed by `wmos_svm_run` / `wmos_vmx_run`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HwGuestRegs {
    pub rax: u64,    // +0x00
    pub rbx: u64,    // +0x08
    pub rcx: u64,    // +0x10
    pub rdx: u64,    // +0x18
    pub rsi: u64,    // +0x20
    pub rdi: u64,    // +0x28
    pub rbp: u64,    // +0x30
    pub rsp: u64,    // +0x38
    pub r8: u64,     // +0x40
    pub r9: u64,     // +0x48
    pub r10: u64,    // +0x50
    pub r11: u64,    // +0x58
    pub r12: u64,    // +0x60
    pub r13: u64,    // +0x68
    pub r14: u64,    // +0x70
    pub r15: u64,    // +0x78
    pub rip: u64,    // +0x80
    pub rflags: u64, // +0x88
}

/// Configuration used to initialize a hardware-backed [`HwMicroVm`] for Linux or custom guests.
#[derive(Clone, Copy, Debug)]
pub struct HwGuestConfig {
    pub ram_bytes: usize,
    pub guest_cr3: u64,
    pub entry_rip: u64,
    pub entry_rsp: u64,
    pub entry_rsi: u64,
    pub gdtr_base: u64,
    pub gdtr_limit: u32,
    pub tr_base: u64,
    pub tr_limit: u32,
    pub intercept_msrs: bool,
}

/// Normalized hardware VM-exit reason decoded from VMCS or VMCB state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwVmExit {
    Cpuid,
    Hlt,
    IoIn {
        port: u16,
        size: u8,
    },
    IoOut {
        port: u16,
        size: u8,
        val: u32,
    },
    IoString {
        port: u16,
        size: u8,
        is_in: bool,
        rep: bool,
        addr_size: u8,
    },
    Rdmsr {
        msr: u32,
    },
    Wrmsr {
        msr: u32,
        val: u64,
    },
    Hypercall,
    ExternalInterrupt,
    NpfOrEpt {
        gpa: u64,
        qual: u64,
    },
    Shutdown,
    Other {
        code: u64,
    },
}

/// Outcome returned by [`hw_microvm_selftest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HwMicroVmReport {
    pub backend: HwVirtBackend,
    pub hw_executed: bool,
    pub ept_or_npt_built: bool,
    pub ept_or_npt_root: u64,
    pub exits: u64,
    pub cpuid_exits: u64,
    pub io_exits: u64,
    pub hypercalls: u64,
    pub halted: bool,
    pub shm_zc_ok: bool,
    pub guest_out: String,
    pub error: Option<&'static str>,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct DescriptorTablePtr {
    limit: u16,
    base: u64,
}

#[inline]
pub fn cpuid_raw(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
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

#[inline]
unsafe fn xsetbv_raw(xcr: u32, val: u64) {
    let lo = (val & 0xFFFF_FFFF) as u32;
    let hi = (val >> 32) as u32;
    unsafe {
        asm!(
            "xsetbv",
            in("ecx") xcr,
            in("eax") lo,
            in("edx") hi,
            options(nomem, nostack, preserves_flags)
        );
    }
}

#[inline]
fn save_and_cli() -> bool {
    let rflags: u64;
    unsafe {
        asm!(
            "pushfq",
            "pop {}",
            "cli",
            out(reg) rflags,
            options(nomem, preserves_flags)
        );
    }
    (rflags & (1 << 9)) != 0
}

#[inline]
fn restore_if(enabled: bool) {
    if enabled {
        unsafe {
            asm!("sti", options(nomem, nostack, preserves_flags));
        }
    }
}

fn get_gpr(regs: &HwGuestRegs, idx: u8) -> u64 {
    match idx & 0x0F {
        0 => regs.rax,
        1 => regs.rcx,
        2 => regs.rdx,
        3 => regs.rbx,
        4 => regs.rsp,
        5 => regs.rbp,
        6 => regs.rsi,
        7 => regs.rdi,
        8 => regs.r8,
        9 => regs.r9,
        10 => regs.r10,
        11 => regs.r11,
        12 => regs.r12,
        13 => regs.r13,
        14 => regs.r14,
        _ => regs.r15,
    }
}

fn set_gpr(regs: &mut HwGuestRegs, idx: u8, val: u64) {
    match idx & 0x0F {
        0 => regs.rax = val,
        1 => regs.rcx = val,
        2 => regs.rdx = val,
        3 => regs.rbx = val,
        4 => regs.rsp = val,
        5 => regs.rbp = val,
        6 => regs.rsi = val,
        7 => regs.rdi = val,
        8 => regs.r8 = val,
        9 => regs.r9 = val,
        10 => regs.r10 = val,
        11 => regs.r11 = val,
        12 => regs.r12 = val,
        13 => regs.r13 = val,
        14 => regs.r14 = val,
        _ => regs.r15 = val,
    }
}

#[inline]
fn read_cr0() -> u64 {
    let v: u64;
    unsafe {
        asm!("mov {}, cr0", out(reg) v, options(nomem, nostack, preserves_flags));
    }
    v
}

#[inline]
unsafe fn write_cr0(val: u64) {
    unsafe {
        asm!("mov cr0, {}", in(reg) val, options(nomem, nostack, preserves_flags));
    }
}

#[inline]
fn read_cr4() -> u64 {
    let v: u64;
    unsafe {
        asm!("mov {}, cr4", out(reg) v, options(nomem, nostack, preserves_flags));
    }
    v
}

#[inline]
unsafe fn write_cr4(val: u64) {
    unsafe {
        asm!("mov cr4, {}", in(reg) val, options(nomem, nostack, preserves_flags));
    }
}

#[inline]
fn read_seg_cs() -> u16 {
    let s: u16;
    unsafe {
        asm!("mov {0:x}, cs", out(reg) s, options(nomem, nostack, preserves_flags));
    }
    s
}

#[inline]
fn read_seg_ds() -> u16 {
    let s: u16;
    unsafe {
        asm!("mov {0:x}, ds", out(reg) s, options(nomem, nostack, preserves_flags));
    }
    s
}

#[inline]
fn read_seg_es() -> u16 {
    let s: u16;
    unsafe {
        asm!("mov {0:x}, es", out(reg) s, options(nomem, nostack, preserves_flags));
    }
    s
}

#[inline]
fn read_seg_fs() -> u16 {
    let s: u16;
    unsafe {
        asm!("mov {0:x}, fs", out(reg) s, options(nomem, nostack, preserves_flags));
    }
    s
}

#[inline]
fn read_seg_gs() -> u16 {
    let s: u16;
    unsafe {
        asm!("mov {0:x}, gs", out(reg) s, options(nomem, nostack, preserves_flags));
    }
    s
}

#[inline]
fn read_seg_ss() -> u16 {
    let s: u16;
    unsafe {
        asm!("mov {0:x}, ss", out(reg) s, options(nomem, nostack, preserves_flags));
    }
    s
}

#[inline]
fn read_tr() -> u16 {
    let s: u16;
    unsafe {
        asm!("str {0:x}", out(reg) s, options(nomem, nostack, preserves_flags));
    }
    s
}

#[inline]
fn sgdt() -> DescriptorTablePtr {
    let mut ptr = DescriptorTablePtr { limit: 0, base: 0 };
    unsafe {
        asm!("sgdt [{}]", in(reg) &mut ptr, options(nostack, preserves_flags));
    }
    ptr
}

#[inline]
fn sidt() -> DescriptorTablePtr {
    let mut ptr = DescriptorTablePtr { limit: 0, base: 0 };
    unsafe {
        asm!("sidt [{}]", in(reg) &mut ptr, options(nostack, preserves_flags));
    }
    ptr
}

fn read_tr_base(gdtr: DescriptorTablePtr, tr_sel: u16) -> Result<u64, &'static str> {
    let offset = (tr_sel & 0xFFF8) as usize;
    if offset + 15 > gdtr.limit as usize {
        return Err("Host TSS selector outside GDTR limit");
    }
    let desc_ptr = (gdtr.base + offset as u64) as *const u64;
    let low = unsafe { read_unaligned(desc_ptr) };
    let high = unsafe { read_unaligned(desc_ptr.add(1)) };
    let base = ((low >> 16) & 0x00FF_FFFF)
        | (((low >> 56) & 0xFF) << 24)
        | ((high & 0xFFFF_FFFF) << 32);
    Ok(base)
}

#[inline]
fn adjust_vmx_ctl(msr: u32, desired: u32) -> u32 {
    let val = unsafe { rdmsr(msr) };
    let allowed0 = (val & 0xFFFF_FFFF) as u32;
    let allowed1 = (val >> 32) as u32;
    (desired | allowed0) & allowed1
}

#[inline]
unsafe fn vmxon(phys: u64) -> bool {
    let ok: u8;
    unsafe {
        asm!(
            "vmxon [{ptr}]",
            "seta {ok}",
            ptr = in(reg) &phys,
            ok = out(reg_byte) ok,
            options(nostack)
        );
    }
    ok != 0
}

#[inline]
unsafe fn vmclear(phys: u64) -> bool {
    let ok: u8;
    unsafe {
        asm!(
            "vmclear [{ptr}]",
            "seta {ok}",
            ptr = in(reg) &phys,
            ok = out(reg_byte) ok,
            options(nostack)
        );
    }
    ok != 0
}

#[inline]
unsafe fn vmptrld(phys: u64) -> bool {
    let ok: u8;
    unsafe {
        asm!(
            "vmptrld [{ptr}]",
            "seta {ok}",
            ptr = in(reg) &phys,
            ok = out(reg_byte) ok,
            options(nostack)
        );
    }
    ok != 0
}

#[inline]
unsafe fn vmxoff() {
    unsafe {
        asm!("vmxoff", options(nomem, nostack));
    }
}

#[inline]
unsafe fn vmwrite(field: u32, val: u64) -> bool {
    let ok: u8;
    unsafe {
        asm!(
            "vmwrite {f:r}, {v:r}",
            "seta {ok}",
            f = in(reg) field as u64,
            v = in(reg) val,
            ok = out(reg_byte) ok,
            options(nomem, nostack)
        );
    }
    ok != 0
}

#[inline]
unsafe fn vmread(field: u32) -> u64 {
    let val: u64;
    unsafe {
        asm!(
            "vmread {v:r}, {f:r}",
            f = in(reg) field as u64,
            v = out(reg) val,
            options(nomem, nostack)
        );
    }
    val
}

#[inline]
fn phys_to_virt(phys: u64) -> *mut u8 {
    (phys + vmm::hhdm_offset()) as *mut u8
}

#[inline]
fn zero_frame(phys: u64) {
    unsafe {
        write_bytes(phys_to_virt(phys), 0, PAGE_SIZE as usize);
    }
}

/// Safely probes Intel VT-x/EPT and AMD-V SVM/NPT availability without triggering `#GP`.
pub fn probe_hw_virt() -> HwVirtCaps {
    let mut caps = HwVirtCaps {
        intel_vmx_usable: false,
        intel_ept_usable: false,
        intel_unrestricted_guest: false,
        amd_svm_usable: false,
        amd_npt_usable: false,
        amd_nrip_save: false,
        vmx_revision_id: 0,
        vmx_true_ctls: false,
        backend: HwVirtBackend::None,
    };

    let (max_std, _, _, _) = cpuid_raw(0, 0);
    if max_std >= 1 {
        let (_, _, ecx1, _) = cpuid_raw(1, 0);
        if (ecx1 & (1 << 5)) != 0 {
            let fc = unsafe { rdmsr(IA32_FEATURE_CONTROL) };
            let vmx_allowed = (fc & FC_LOCK) == 0 || (fc & FC_ENABLE_VMX_OUTSIDE_SMX) != 0;
            if vmx_allowed {
                caps.intel_vmx_usable = true;
                let basic = unsafe { rdmsr(IA32_VMX_BASIC) };
                caps.vmx_revision_id = (basic as u32) & 0x7FFF_FFFF;
                caps.vmx_true_ctls = (basic & (1u64 << 55)) != 0;

                let proc_msr = if caps.vmx_true_ctls {
                    IA32_VMX_TRUE_PROCBASED_CTLS
                } else {
                    IA32_VMX_PROCBASED_CTLS
                };
                let proc_allowed1 = (unsafe { rdmsr(proc_msr) } >> 32) as u32;
                if (proc_allowed1 & CPU_ACTIVATE_SECONDARY) != 0 {
                    let proc2_allowed1 = (unsafe { rdmsr(IA32_VMX_PROCBASED_CTLS2) } >> 32) as u32;
                    let has_ept_ctl = (proc2_allowed1 & CPU2_ENABLE_EPT) != 0;
                    caps.intel_unrestricted_guest = (proc2_allowed1 & CPU2_UNRESTRICTED_GUEST) != 0;
                    if has_ept_ctl {
                        let ept_cap = unsafe { rdmsr(IA32_VMX_EPT_VPID_CAP) };
                        let walk_4 = (ept_cap & (1 << 6)) != 0;
                        let wb_mem = (ept_cap & (1 << 14)) != 0;
                        caps.intel_ept_usable = walk_4 && wb_mem;
                    }
                }
            }
        }
    }

    let (max_ext, _, _, _) = cpuid_raw(0x8000_0000, 0);
    if max_ext >= 0x8000_0001 {
        let (_, _, ecx_ext, _) = cpuid_raw(0x8000_0001, 0);
        if (ecx_ext & (1 << 2)) != 0 {
            let vm_cr = unsafe { rdmsr(AMD_VM_CR) };
            if (vm_cr & VM_CR_SVMDIS) == 0 {
                let _efer = unsafe { rdmsr(IA32_EFER) };
                let mut asid_ok = true;
                if max_ext >= 0x8000_000A {
                    let (_, ebx_svm, _, edx_svm) = cpuid_raw(0x8000_000A, 0);
                    asid_ok = ebx_svm >= 2;
                    caps.amd_npt_usable = (edx_svm & (1 << 0)) != 0;
                    caps.amd_nrip_save = (edx_svm & (1 << 2)) != 0;
                }
                caps.amd_svm_usable = asid_ok;
            }
        }
    }

    caps.backend = if caps.intel_vmx_usable && caps.intel_ept_usable {
        HwVirtBackend::IntelVmx
    } else if caps.amd_svm_usable && caps.amd_npt_usable {
        HwVirtBackend::AmdSvm
    } else if caps.intel_vmx_usable {
        HwVirtBackend::IntelVmx
    } else if caps.amd_svm_usable {
        HwVirtBackend::AmdSvm
    } else {
        HwVirtBackend::None
    };

    caps
}

/// Real PMM-backed Guest Physical RAM with lazy Intel 4-level EPT and AMD 4-level NPT builders.
pub struct HwGuestMemory {
    pages: Vec<u64>,
    external_maps: Vec<(u64, Vec<u64>)>,
    ept_root: Option<u64>,
    npt_root: Option<u64>,
    pt_frames: Vec<u64>,
    npt_dirty: bool,
}

impl HwGuestMemory {
    /// Allocates `size_bytes` (rounded up to 4 KiB) of zeroed physical frames from the PMM.
    pub fn new(size_bytes: usize) -> Result<Self, &'static str> {
        let page_count = size_bytes.div_ceil(PAGE_SIZE as usize);
        if page_count == 0 {
            return Err("Guest RAM size must be non-zero");
        }
        let mut mem = Self {
            pages: Vec::with_capacity(page_count),
            external_maps: Vec::new(),
            ept_root: None,
            npt_root: None,
            pt_frames: Vec::new(),
            npt_dirty: false,
        };
        for _ in 0..page_count {
            let phys = pmm::alloc_frame().ok_or("Out of PMM frames for guest RAM")?;
            zero_frame(phys);
            mem.pages.push(phys);
        }
        Ok(mem)
    }

    /// Returns the total guest RAM size in bytes.
    #[inline]
    pub fn size_bytes(&self) -> usize {
        self.pages.len() * PAGE_SIZE as usize
    }

    /// Translates a guest physical address within guest RAM into a host HHDM virtual pointer.
    #[inline]
    pub fn gpa_to_hva(&self, gpa: u64) -> Option<*mut u8> {
        let size = (self.pages.len() as u64) * PAGE_SIZE;
        if gpa >= size {
            return None;
        }
        let idx = (gpa / PAGE_SIZE) as usize;
        let off = gpa & (PAGE_SIZE - 1);
        Some(unsafe { phys_to_virt(self.pages[idx]).add(off as usize) })
    }

    /// Copies `bytes` into guest physical memory starting at `gpa`, spanning 4 KiB pages safely.
    pub fn write_guest(&mut self, gpa: u64, bytes: &[u8]) -> Result<(), &'static str> {
        let end = gpa
            .checked_add(bytes.len() as u64)
            .ok_or("Guest write overflow")?;
        if end > self.size_bytes() as u64 {
            return Err("Guest write out of bounds");
        }
        let mut written = 0usize;
        while written < bytes.len() {
            let cur_gpa = gpa + written as u64;
            let page_off = (cur_gpa & (PAGE_SIZE - 1)) as usize;
            let chunk = (PAGE_SIZE as usize - page_off).min(bytes.len() - written);
            let dst = self.gpa_to_hva(cur_gpa).ok_or("Invalid guest write GPA")?;
            unsafe {
                copy_nonoverlapping(bytes.as_ptr().add(written), dst, chunk);
            }
            written += chunk;
        }
        Ok(())
    }

    /// Reads guest physical memory starting at `gpa` into `buf`, spanning 4 KiB pages safely.
    pub fn read_guest(&self, gpa: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        let end = gpa
            .checked_add(buf.len() as u64)
            .ok_or("Guest read overflow")?;
        if end > self.size_bytes() as u64 {
            return Err("Guest read out of bounds");
        }
        let mut read = 0usize;
        while read < buf.len() {
            let cur_gpa = gpa + read as u64;
            let page_off = (cur_gpa & (PAGE_SIZE - 1)) as usize;
            let chunk = (PAGE_SIZE as usize - page_off).min(buf.len() - read);
            let src = self.gpa_to_hva(cur_gpa).ok_or("Invalid guest read GPA")?;
            unsafe {
                copy_nonoverlapping(src as *const u8, buf.as_mut_ptr().add(read), chunk);
            }
            read += chunk;
        }
        Ok(())
    }

    fn read_guest_u64(&self, gpa: u64) -> Option<u64> {
        let mut raw = [0u8; 8];
        self.read_guest(gpa, &mut raw).ok()?;
        Some(u64::from_le_bytes(raw))
    }

    /// Walks guest 4-level x86-64 page tables inside guest RAM (1 GiB, 2 MiB, and 4 KiB leaves).
    pub fn walk_guest_pt(&self, guest_cr3: u64, gva: u64) -> Option<u64> {
        let canon = (gva as i64) >> 47;
        if canon != 0 && canon != -1 {
            return None;
        }
        let pml4_base = guest_cr3 & PAGE_MASK;
        let pml4_idx = (gva >> 39) & 0x1FF;
        let pml4e = self.read_guest_u64(pml4_base.checked_add(pml4_idx * 8)?)?;
        if (pml4e & PTE_PRESENT) == 0 {
            return None;
        }

        let pdpt_base = pml4e & PAGE_MASK;
        let pdpt_idx = (gva >> 30) & 0x1FF;
        let pdpte = self.read_guest_u64(pdpt_base.checked_add(pdpt_idx * 8)?)?;
        if (pdpte & PTE_PRESENT) == 0 {
            return None;
        }
        if (pdpte & PTE_PS) != 0 {
            return Some((pdpte & PHYS_ADDR_MASK_1G) | (gva & 0x3FFF_FFFF));
        }

        let pd_base = pdpte & PAGE_MASK;
        let pd_idx = (gva >> 21) & 0x1FF;
        let pde = self.read_guest_u64(pd_base.checked_add(pd_idx * 8)?)?;
        if (pde & PTE_PRESENT) == 0 {
            return None;
        }
        if (pde & PTE_PS) != 0 {
            return Some((pde & PHYS_ADDR_MASK_2M) | (gva & 0x1F_FFFF));
        }

        let pt_base = pde & PAGE_MASK;
        let pt_idx = (gva >> 12) & 0x1FF;
        let pte = self.read_guest_u64(pt_base.checked_add(pt_idx * 8)?)?;
        if (pte & PTE_PRESENT) == 0 {
            return None;
        }
        Some((pte & PAGE_MASK) | (gva & (PAGE_SIZE - 1)))
    }

    /// Reads guest virtual memory via `guest_cr3` (identity-mapped if `guest_cr3 == 0`), crossing page boundaries safely.
    pub fn read_guest_va(&self, guest_cr3: u64, gva: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        let mut done = 0usize;
        while done < buf.len() {
            let cur_gva = gva
                .checked_add(done as u64)
                .ok_or("Guest VA read overflow")?;
            let page_off = (cur_gva & (PAGE_SIZE - 1)) as usize;
            let chunk = (PAGE_SIZE as usize - page_off).min(buf.len() - done);
            let gpa = if guest_cr3 == 0 {
                cur_gva
            } else {
                self.walk_guest_pt(guest_cr3, cur_gva)
                    .ok_or("Guest VA unmapped during read")?
            };
            self.read_guest(gpa, &mut buf[done..done + chunk])?;
            done += chunk;
        }
        Ok(())
    }

    /// Writes guest virtual memory via `guest_cr3` (identity-mapped if `guest_cr3 == 0`), crossing page boundaries safely.
    pub fn write_guest_va(&mut self, guest_cr3: u64, gva: u64, bytes: &[u8]) -> Result<(), &'static str> {
        let mut done = 0usize;
        while done < bytes.len() {
            let cur_gva = gva
                .checked_add(done as u64)
                .ok_or("Guest VA write overflow")?;
            let page_off = (cur_gva & (PAGE_SIZE - 1)) as usize;
            let chunk = (PAGE_SIZE as usize - page_off).min(bytes.len() - done);
            let gpa = if guest_cr3 == 0 {
                cur_gva
            } else {
                self.walk_guest_pt(guest_cr3, cur_gva)
                    .ok_or("Guest VA unmapped during write")?
            };
            self.write_guest(gpa, &bytes[done..done + chunk])?;
            done += chunk;
        }
        Ok(())
    }

    fn take_npt_dirty(&mut self) -> bool {
        let dirty = self.npt_dirty;
        self.npt_dirty = false;
        dirty
    }

    fn alloc_pt_frame(&mut self) -> Result<u64, &'static str> {
        let frame = pmm::alloc_frame().ok_or("Out of PMM frames for EPT/NPT table")?;
        zero_frame(frame);
        self.pt_frames.push(frame);
        Ok(frame)
    }

    fn next_table(&mut self, table_phys: u64, idx: usize, flags: u64) -> Result<u64, &'static str> {
        let table = unsafe { &mut *(phys_to_virt(table_phys) as *mut [u64; 512]) };
        let entry = table[idx];
        if (entry & 0x07) != 0 {
            return Ok(entry & PAGE_MASK);
        }
        let child = self.alloc_pt_frame()?;
        let table = unsafe { &mut *(phys_to_virt(table_phys) as *mut [u64; 512]) };
        table[idx] = (child & PAGE_MASK) | flags;
        Ok(child)
    }

    fn map_ept_4k(&mut self, pml4_phys: u64, gpa: u64, hpa: u64) -> Result<(), &'static str> {
        let leaf_flags = EPT_RWX | EPT_MEMTYPE_WB_FIELD | EPT_IPAT;
        let i4 = ((gpa >> 39) & 0x1FF) as usize;
        let i3 = ((gpa >> 30) & 0x1FF) as usize;
        let i2 = ((gpa >> 21) & 0x1FF) as usize;
        let i1 = ((gpa >> 12) & 0x1FF) as usize;
        let pdpt = self.next_table(pml4_phys, i4, EPT_RWX)?;
        let pd = self.next_table(pdpt, i3, EPT_RWX)?;
        let pt = self.next_table(pd, i2, EPT_RWX)?;
        let pt_entries = unsafe { &mut *(phys_to_virt(pt) as *mut [u64; 512]) };
        pt_entries[i1] = (hpa & PAGE_MASK) | leaf_flags;
        Ok(())
    }

    fn map_npt_4k(&mut self, pml4_phys: u64, gpa: u64, hpa: u64) -> Result<(), &'static str> {
        let i4 = ((gpa >> 39) & 0x1FF) as usize;
        let i3 = ((gpa >> 30) & 0x1FF) as usize;
        let i2 = ((gpa >> 21) & 0x1FF) as usize;
        let i1 = ((gpa >> 12) & 0x1FF) as usize;
        let pdpt = self.next_table(pml4_phys, i4, NPT_RWU)?;
        let pd = self.next_table(pdpt, i3, NPT_RWU)?;
        let pt = self.next_table(pd, i2, NPT_RWU)?;
        let pt_entries = unsafe { &mut *(phys_to_virt(pt) as *mut [u64; 512]) };
        pt_entries[i1] = (hpa & PAGE_MASK) | NPT_RWU;
        Ok(())
    }

    /// Maps caller-owned host physical 4 KiB frames directly into EPT/NPT without copying or taking ownership.
    ///
    /// Frames recorded here are never freed when [`HwGuestMemory`] is dropped.
    pub fn map_external_frames(
        &mut self,
        base_gpa: u64,
        host_phys_frames: &[u64],
    ) -> Result<(), &'static str> {
        if (base_gpa & (PAGE_SIZE - 1)) != 0 {
            return Err("External mapping base GPA must be 4 KiB aligned");
        }
        let byte_len = (host_phys_frames.len() as u64)
            .checked_mul(PAGE_SIZE)
            .ok_or("External mapping size overflow")?;
        base_gpa
            .checked_add(byte_len)
            .ok_or("External mapping GPA overflow")?;
        if host_phys_frames.is_empty() {
            return Ok(());
        }
        for &hpa in host_phys_frames {
            if (hpa & (PAGE_SIZE - 1)) != 0 {
                return Err("External host frame must be 4 KiB aligned");
            }
        }
        if let Some(ept_root) = self.ept_root {
            for (idx, &hpa) in host_phys_frames.iter().enumerate() {
                self.map_ept_4k(ept_root, base_gpa + (idx as u64) * PAGE_SIZE, hpa)?;
            }
        }
        if let Some(npt_root) = self.npt_root {
            for (idx, &hpa) in host_phys_frames.iter().enumerate() {
                self.map_npt_4k(npt_root, base_gpa + (idx as u64) * PAGE_SIZE, hpa)?;
            }
            self.npt_dirty = true;
        }
        self.external_maps.push((base_gpa, host_phys_frames.to_vec()));
        Ok(())
    }

    /// Builds an Intel 4-level EPT mapping every guest RAM page and external frame and returns `EPTP`.
    pub fn build_intel_ept(&mut self) -> Result<u64, &'static str> {
        if let Some(root) = self.ept_root {
            return Ok((root & PAGE_MASK) | EPTP_WB | EPTP_WALK_LEN_4);
        }
        let pml4_phys = self.alloc_pt_frame()?;
        let count = self.pages.len();
        for idx in 0..count {
            let hpa = self.pages[idx];
            self.map_ept_4k(pml4_phys, (idx as u64) * PAGE_SIZE, hpa)?;
        }
        for m_idx in 0..self.external_maps.len() {
            let base_gpa = self.external_maps[m_idx].0;
            let frame_count = self.external_maps[m_idx].1.len();
            for f_idx in 0..frame_count {
                let hpa = self.external_maps[m_idx].1[f_idx];
                self.map_ept_4k(pml4_phys, base_gpa + (f_idx as u64) * PAGE_SIZE, hpa)?;
            }
        }
        self.ept_root = Some(pml4_phys);
        Ok((pml4_phys & PAGE_MASK) | EPTP_WB | EPTP_WALK_LEN_4)
    }

    /// Builds an AMD 4-level NPT mapping every guest RAM page and external frame and returns `n_cr3`.
    pub fn build_amd_npt(&mut self) -> Result<u64, &'static str> {
        if let Some(root) = self.npt_root {
            return Ok(root & PAGE_MASK);
        }
        let pml4_phys = self.alloc_pt_frame()?;
        let count = self.pages.len();
        for idx in 0..count {
            let hpa = self.pages[idx];
            self.map_npt_4k(pml4_phys, (idx as u64) * PAGE_SIZE, hpa)?;
        }
        for m_idx in 0..self.external_maps.len() {
            let base_gpa = self.external_maps[m_idx].0;
            let frame_count = self.external_maps[m_idx].1.len();
            for f_idx in 0..frame_count {
                let hpa = self.external_maps[m_idx].1[f_idx];
                self.map_npt_4k(pml4_phys, base_gpa + (f_idx as u64) * PAGE_SIZE, hpa)?;
            }
        }
        self.npt_root = Some(pml4_phys);
        Ok(pml4_phys & PAGE_MASK)
    }
}

impl Drop for HwGuestMemory {
    fn drop(&mut self) {
        // External frames in `self.external_maps` remain owned by their caller and are never freed here.
        self.external_maps.clear();
        for frame in self.pt_frames.drain(..) {
            pmm::free_frame(frame);
        }
        for frame in self.pages.drain(..) {
            pmm::free_frame(frame);
        }
    }
}

#[inline]
unsafe fn vmcb_write_u8(vmcb_phys: u64, off: usize, val: u8) {
    unsafe {
        write_volatile(phys_to_virt(vmcb_phys).add(off), val);
    }
}

#[inline]
unsafe fn vmcb_write_u16(vmcb_phys: u64, off: usize, val: u16) {
    unsafe {
        write_volatile(phys_to_virt(vmcb_phys).add(off) as *mut u16, val);
    }
}

#[inline]
unsafe fn vmcb_write_u32(vmcb_phys: u64, off: usize, val: u32) {
    unsafe {
        write_volatile(phys_to_virt(vmcb_phys).add(off) as *mut u32, val);
    }
}

#[inline]
unsafe fn vmcb_write_u64(vmcb_phys: u64, off: usize, val: u64) {
    unsafe {
        write_volatile(phys_to_virt(vmcb_phys).add(off) as *mut u64, val);
    }
}

#[inline]
unsafe fn vmcb_read_u64(vmcb_phys: u64, off: usize) -> u64 {
    unsafe { read_volatile(phys_to_virt(vmcb_phys).add(off) as *const u64) }
}

unsafe fn vmcb_write_seg(vmcb_phys: u64, off: usize, sel: u16, attrib: u16, limit: u32, base: u64) {
    unsafe {
        vmcb_write_u16(vmcb_phys, off, sel);
        vmcb_write_u16(vmcb_phys, off + 2, attrib);
        vmcb_write_u32(vmcb_phys, off + 4, limit);
        vmcb_write_u64(vmcb_phys, off + 8, base);
    }
}

struct SvmVcpu {
    guest_vmcb_phys: u64,
    host_vmcb_phys: u64,
    hsave_phys: u64,
    iopm_phys: u64,
    msrpm_phys: Option<u64>,
    prev_efer: u64,
    prev_hsave: u64,
    has_nrip_save: bool,
    first_entry: bool,
    tlb_flush_pending: bool,
}

impl SvmVcpu {
    fn new(caps: &HwVirtCaps, npt_root: u64, cfg: &HwGuestConfig) -> Result<Self, &'static str> {
        if !caps.amd_svm_usable {
            return Err("AMD-V SVM unavailable or locked off");
        }
        if !caps.amd_npt_usable {
            return Err("AMD-V NPT unavailable");
        }
        let guest_vmcb_phys = pmm::alloc_frame().ok_or("Out of PMM frames for guest VMCB")?;
        let host_vmcb_phys = match pmm::alloc_frame() {
            Some(p) => p,
            None => {
                pmm::free_frame(guest_vmcb_phys);
                return Err("Out of PMM frames for host VMCB");
            }
        };
        let hsave_phys = match pmm::alloc_frame() {
            Some(p) => p,
            None => {
                pmm::free_frame(host_vmcb_phys);
                pmm::free_frame(guest_vmcb_phys);
                return Err("Out of PMM frames for SVM HSAVE");
            }
        };
        let iopm_phys = match pmm::alloc_contiguous_frames(3) {
            Some(p) => p,
            None => {
                pmm::free_frame(hsave_phys);
                pmm::free_frame(host_vmcb_phys);
                pmm::free_frame(guest_vmcb_phys);
                return Err("Out of contiguous PMM frames for SVM IOPM");
            }
        };
        let msrpm_phys = if cfg.intercept_msrs {
            match pmm::alloc_contiguous_frames(2) {
                Some(p) => Some(p),
                None => {
                    pmm::free_frame(iopm_phys);
                    pmm::free_frame(iopm_phys + PAGE_SIZE);
                    pmm::free_frame(iopm_phys + 2 * PAGE_SIZE);
                    pmm::free_frame(hsave_phys);
                    pmm::free_frame(host_vmcb_phys);
                    pmm::free_frame(guest_vmcb_phys);
                    return Err("Out of contiguous PMM frames for SVM MSRPM");
                }
            }
        } else {
            None
        };

        zero_frame(guest_vmcb_phys);
        zero_frame(host_vmcb_phys);
        zero_frame(hsave_phys);
        unsafe {
            write_bytes(phys_to_virt(iopm_phys), 0xFF, 3 * PAGE_SIZE as usize);
            if let Some(msrpm) = msrpm_phys {
                write_bytes(phys_to_virt(msrpm), 0xFF, 2 * PAGE_SIZE as usize);
            }
        }

        let prev_efer = unsafe { rdmsr(IA32_EFER) };
        let prev_hsave = unsafe { rdmsr(AMD_VM_HSAVE_PA) };
        unsafe {
            wrmsr(IA32_EFER, prev_efer | EFER_SVME);
            wrmsr(AMD_VM_HSAVE_PA, hsave_phys & PAGE_MASK);

            let mut int3 = SVM_INT3_CPUID | SVM_INT3_HLT | SVM_INT3_IOIO_PROT | SVM_INT3_SHUTDOWN;
            if let Some(msrpm) = msrpm_phys {
                int3 |= SVM_INT3_MSR_PROT | SVM_INT3_INTR;
                vmcb_write_u64(guest_vmcb_phys, VMCB_MSRPM_BASE_PA, msrpm & PAGE_MASK);
            }
            let int4 = SVM_INT4_VMRUN | SVM_INT4_VMMCALL;
            vmcb_write_u32(guest_vmcb_phys, VMCB_INTERCEPT_VEC3, int3);
            vmcb_write_u32(guest_vmcb_phys, VMCB_INTERCEPT_VEC4, int4);
            vmcb_write_u64(guest_vmcb_phys, VMCB_IOPM_BASE_PA, iopm_phys & PAGE_MASK);
            vmcb_write_u32(guest_vmcb_phys, VMCB_GUEST_ASID, 1);
            vmcb_write_u8(guest_vmcb_phys, VMCB_TLB_CONTROL, 1);
            vmcb_write_u64(guest_vmcb_phys, VMCB_NP_ENABLE, 1);
            vmcb_write_u64(guest_vmcb_phys, VMCB_N_CR3, npt_root & PAGE_MASK);

            vmcb_write_seg(guest_vmcb_phys, VMCB_CS, 0x08, 0x029B, 0xFFFF_FFFF, 0);
            vmcb_write_seg(guest_vmcb_phys, VMCB_DS, 0x10, 0x0C93, 0xFFFF_FFFF, 0);
            vmcb_write_seg(guest_vmcb_phys, VMCB_ES, 0x10, 0x0C93, 0xFFFF_FFFF, 0);
            vmcb_write_seg(guest_vmcb_phys, VMCB_SS, 0x10, 0x0C93, 0xFFFF_FFFF, 0);
            vmcb_write_seg(guest_vmcb_phys, VMCB_FS, 0x10, 0x0C93, 0xFFFF_FFFF, 0);
            vmcb_write_seg(guest_vmcb_phys, VMCB_GS, 0x10, 0x0C93, 0xFFFF_FFFF, 0);
            vmcb_write_seg(
                guest_vmcb_phys,
                VMCB_GDTR,
                0,
                0,
                cfg.gdtr_limit,
                cfg.gdtr_base,
            );
            vmcb_write_seg(guest_vmcb_phys, VMCB_LDTR, 0, 0, 0, 0);
            vmcb_write_seg(guest_vmcb_phys, VMCB_IDTR, 0, 0, 0xFFFF, 0);
            vmcb_write_seg(
                guest_vmcb_phys,
                VMCB_TR,
                0x18,
                0x008B,
                cfg.tr_limit,
                cfg.tr_base,
            );

            vmcb_write_u8(guest_vmcb_phys, VMCB_CPL, 0);
            vmcb_write_u64(guest_vmcb_phys, VMCB_EFER, GUEST_EFER_AMD);
            vmcb_write_u64(guest_vmcb_phys, VMCB_CR4, CR4_PAE);
            vmcb_write_u64(guest_vmcb_phys, VMCB_CR3, cfg.guest_cr3 & PAGE_MASK);
            vmcb_write_u64(guest_vmcb_phys, VMCB_CR0, 0x8005_0033);
            vmcb_write_u64(guest_vmcb_phys, VMCB_DR7, 0x400);
            vmcb_write_u64(guest_vmcb_phys, VMCB_DR6, 0xFFFF_0FF0);
            vmcb_write_u64(guest_vmcb_phys, VMCB_RFLAGS, 0x2);
            vmcb_write_u64(guest_vmcb_phys, VMCB_RIP, cfg.entry_rip);
            vmcb_write_u64(guest_vmcb_phys, VMCB_RSP, cfg.entry_rsp);
            vmcb_write_u64(guest_vmcb_phys, VMCB_RAX, 0);
            vmcb_write_u64(guest_vmcb_phys, VMCB_G_PAT, DEFAULT_PAT);
        }

        Ok(Self {
            guest_vmcb_phys,
            host_vmcb_phys,
            hsave_phys,
            iopm_phys,
            msrpm_phys,
            prev_efer,
            prev_hsave,
            has_nrip_save: caps.amd_nrip_save,
            first_entry: true,
            tlb_flush_pending: false,
        })
    }

    fn guest_cr3(&self) -> u64 {
        unsafe { vmcb_read_u64(self.guest_vmcb_phys, VMCB_CR3) }
    }

    fn sync_guest_msr(&mut self, msr: u32, val: u64) {
        unsafe {
            match msr {
                IA32_EFER => vmcb_write_u64(self.guest_vmcb_phys, VMCB_EFER, val | EFER_SVME),
                IA32_FS_BASE => vmcb_write_u64(self.guest_vmcb_phys, VMCB_FS + 8, val),
                IA32_GS_BASE => vmcb_write_u64(self.guest_vmcb_phys, VMCB_GS + 8, val),
                IA32_KERNEL_GS_BASE => {
                    vmcb_write_u64(self.guest_vmcb_phys, VMCB_KERNEL_GS_BASE, val);
                }
                IA32_STAR => vmcb_write_u64(self.guest_vmcb_phys, VMCB_STAR, val),
                IA32_LSTAR => vmcb_write_u64(self.guest_vmcb_phys, VMCB_LSTAR, val),
                IA32_CSTAR => vmcb_write_u64(self.guest_vmcb_phys, VMCB_CSTAR, val),
                IA32_FMASK => vmcb_write_u64(self.guest_vmcb_phys, VMCB_SFMASK, val),
                IA32_SYSENTER_CS => vmcb_write_u64(self.guest_vmcb_phys, VMCB_SYSENTER_CS, val),
                IA32_SYSENTER_ESP => vmcb_write_u64(self.guest_vmcb_phys, VMCB_SYSENTER_ESP, val),
                IA32_SYSENTER_EIP => vmcb_write_u64(self.guest_vmcb_phys, VMCB_SYSENTER_EIP, val),
                IA32_PAT => vmcb_write_u64(self.guest_vmcb_phys, VMCB_G_PAT, val),
                _ => {}
            }
        }
    }

    fn inject_external_irq(&mut self, vector: u8) -> bool {
        unsafe {
            if (vmcb_read_u64(self.guest_vmcb_phys, VMCB_INTERRUPT_SHADOW) & 1) != 0 {
                return false;
            }
            if (vmcb_read_u64(self.guest_vmcb_phys, VMCB_EVENTINJ) & INTR_INJ_VALID) != 0 {
                return false;
            }
            vmcb_write_u64(self.guest_vmcb_phys, VMCB_EVENTINJ, INTR_INJ_VALID | (vector as u64));
        }
        true
    }

    fn run_once(&mut self, regs: &mut HwGuestRegs) -> Result<(HwVmExit, u64), &'static str> {
        unsafe {
            vmcb_write_u64(self.guest_vmcb_phys, VMCB_RAX, regs.rax);
            vmcb_write_u64(self.guest_vmcb_phys, VMCB_RIP, regs.rip);
            vmcb_write_u64(self.guest_vmcb_phys, VMCB_RSP, regs.rsp);
            vmcb_write_u64(self.guest_vmcb_phys, VMCB_RFLAGS, regs.rflags);
            if self.tlb_flush_pending {
                vmcb_write_u8(self.guest_vmcb_phys, VMCB_TLB_CONTROL, 1);
                self.tlb_flush_pending = false;
            } else if !self.first_entry {
                vmcb_write_u8(self.guest_vmcb_phys, VMCB_TLB_CONTROL, 0);
            }

            wmos_svm_run(self.guest_vmcb_phys, self.host_vmcb_phys, regs as *mut HwGuestRegs);

            self.first_entry = false;
            regs.rax = vmcb_read_u64(self.guest_vmcb_phys, VMCB_RAX);
            regs.rip = vmcb_read_u64(self.guest_vmcb_phys, VMCB_RIP);
            regs.rsp = vmcb_read_u64(self.guest_vmcb_phys, VMCB_RSP);
            regs.rflags = vmcb_read_u64(self.guest_vmcb_phys, VMCB_RFLAGS);

            let exitcode = vmcb_read_u64(self.guest_vmcb_phys, VMCB_EXITCODE);
            let exitinfo1 = vmcb_read_u64(self.guest_vmcb_phys, VMCB_EXITINFO1);
            let exitinfo2 = vmcb_read_u64(self.guest_vmcb_phys, VMCB_EXITINFO2);
            let nrip = vmcb_read_u64(self.guest_vmcb_phys, VMCB_NRIP);

            if exitcode == SVM_EXIT_INVALID {
                return Err("SVM VMRUN failed with VMEXIT_INVALID");
            }

            let next_rip = if exitcode == SVM_EXIT_INTR {
                regs.rip
            } else if self.has_nrip_save && nrip != 0 && nrip != regs.rip {
                nrip
            } else if exitcode == SVM_EXIT_IOIO && exitinfo2 != 0 && exitinfo2 != regs.rip {
                exitinfo2
            } else {
                match exitcode {
                    SVM_EXIT_CPUID => regs.rip.wrapping_add(2),
                    SVM_EXIT_MSR => regs.rip.wrapping_add(2),
                    SVM_EXIT_VMMCALL => regs.rip.wrapping_add(3),
                    SVM_EXIT_HLT => regs.rip.wrapping_add(1),
                    SVM_EXIT_IOIO => regs.rip.wrapping_add(1),
                    _ => regs.rip,
                }
            };

            let exit = match exitcode {
                SVM_EXIT_INTR => HwVmExit::ExternalInterrupt,
                SVM_EXIT_CPUID => HwVmExit::Cpuid,
                SVM_EXIT_HLT => HwVmExit::Hlt,
                SVM_EXIT_VMMCALL => HwVmExit::Hypercall,
                SVM_EXIT_SHUTDOWN => HwVmExit::Shutdown,
                SVM_EXIT_MSR => {
                    if exitinfo1 == 0 {
                        HwVmExit::Rdmsr {
                            msr: regs.rcx as u32,
                        }
                    } else {
                        HwVmExit::Wrmsr {
                            msr: regs.rcx as u32,
                            val: ((regs.rdx & 0xFFFF_FFFF) << 32) | (regs.rax & 0xFFFF_FFFF),
                        }
                    }
                }
                SVM_EXIT_IOIO => {
                    let port = ((exitinfo1 >> 16) & 0xFFFF) as u16;
                    let is_in = (exitinfo1 & 1) != 0;
                    let is_str = (exitinfo1 & (1 << 2)) != 0;
                    let rep = (exitinfo1 & (1 << 3)) != 0;
                    let size = if (exitinfo1 & (1 << 6)) != 0 {
                        4
                    } else if (exitinfo1 & (1 << 5)) != 0 {
                        2
                    } else {
                        1
                    };
                    if is_str {
                        let addr_size = if (exitinfo1 & (1 << 7)) != 0 {
                            2
                        } else if (exitinfo1 & (1 << 8)) != 0 {
                            4
                        } else {
                            8
                        };
                        HwVmExit::IoString {
                            port,
                            size,
                            is_in,
                            rep,
                            addr_size,
                        }
                    } else if is_in {
                        HwVmExit::IoIn { port, size }
                    } else {
                        let mask = match size {
                            4 => 0xFFFF_FFFF,
                            2 => 0xFFFF,
                            _ => 0xFF,
                        };
                        HwVmExit::IoOut {
                            port,
                            size,
                            val: (regs.rax as u32) & mask,
                        }
                    }
                }
                SVM_EXIT_NPF => HwVmExit::NpfOrEpt {
                    gpa: exitinfo2,
                    qual: exitinfo1,
                },
                code => HwVmExit::Other { code },
            };
            Ok((exit, next_rip))
        }
    }
}

impl Drop for SvmVcpu {
    fn drop(&mut self) {
        unsafe {
            wrmsr(AMD_VM_HSAVE_PA, self.prev_hsave);
            wrmsr(IA32_EFER, self.prev_efer);
        }
        if let Some(msrpm) = self.msrpm_phys {
            pmm::free_frame(msrpm);
            pmm::free_frame(msrpm + PAGE_SIZE);
        }
        pmm::free_frame(self.iopm_phys);
        pmm::free_frame(self.iopm_phys + PAGE_SIZE);
        pmm::free_frame(self.iopm_phys + 2 * PAGE_SIZE);
        pmm::free_frame(self.hsave_phys);
        pmm::free_frame(self.host_vmcb_phys);
        pmm::free_frame(self.guest_vmcb_phys);
    }
}

struct VmxVcpu {
    vmxon_phys: u64,
    vmcs_phys: u64,
    orig_cr0: u64,
    orig_cr4: u64,
    cr0_fixed0: u64,
    cr0_fixed1: u64,
    cr4_fixed0: u64,
    cr4_fixed1: u64,
    guest_star: u64,
    guest_lstar: u64,
    guest_cstar: u64,
    guest_sfmask: u64,
    guest_kernel_gs_base: u64,
    swap_syscall_msrs: bool,
    launched: bool,
    vmx_active: bool,
}

impl VmxVcpu {
    fn new(caps: &HwVirtCaps, eptp: u64, cfg: &HwGuestConfig) -> Result<Self, &'static str> {
        if !caps.intel_vmx_usable {
            return Err("Intel VT-x unavailable or locked off");
        }
        if !caps.intel_ept_usable {
            return Err("Intel EPT unavailable");
        }
        let vmxon_phys = pmm::alloc_frame().ok_or("Out of PMM frames for VMXON region")?;
        let vmcs_phys = match pmm::alloc_frame() {
            Some(p) => p,
            None => {
                pmm::free_frame(vmxon_phys);
                return Err("Out of PMM frames for VMCS region");
            }
        };

        zero_frame(vmxon_phys);
        zero_frame(vmcs_phys);
        unsafe {
            write_volatile(phys_to_virt(vmxon_phys) as *mut u32, caps.vmx_revision_id);
            write_volatile(phys_to_virt(vmcs_phys) as *mut u32, caps.vmx_revision_id);
        }

        let fc = unsafe { rdmsr(IA32_FEATURE_CONTROL) };
        if (fc & FC_LOCK) == 0 {
            unsafe {
                wrmsr(IA32_FEATURE_CONTROL, fc | FC_LOCK | FC_ENABLE_VMX_OUTSIDE_SMX);
            }
        }

        let orig_cr0 = read_cr0();
        let orig_cr4 = read_cr4();
        let cr0_fixed0 = unsafe { rdmsr(IA32_VMX_CR0_FIXED0) };
        let cr0_fixed1 = unsafe { rdmsr(IA32_VMX_CR0_FIXED1) };
        let cr4_fixed0 = unsafe { rdmsr(IA32_VMX_CR4_FIXED0) };
        let cr4_fixed1 = unsafe { rdmsr(IA32_VMX_CR4_FIXED1) };

        let host_cr0 = (orig_cr0 | cr0_fixed0) & cr0_fixed1;
        let host_cr4 = ((orig_cr4 | CR4_VMXE) | cr4_fixed0) & cr4_fixed1;

        let mut vcpu = Self {
            vmxon_phys,
            vmcs_phys,
            orig_cr0,
            orig_cr4,
            cr0_fixed0,
            cr0_fixed1,
            cr4_fixed0,
            cr4_fixed1,
            guest_star: 0,
            guest_lstar: 0,
            guest_cstar: 0,
            guest_sfmask: 0,
            guest_kernel_gs_base: 0,
            swap_syscall_msrs: cfg.intercept_msrs,
            launched: false,
            vmx_active: false,
        };

        unsafe {
            write_cr0(host_cr0);
            write_cr4(host_cr4);
            if !vmxon(vmxon_phys) {
                write_cr4(orig_cr4);
                write_cr0(orig_cr0);
                return Err("VMXON failed");
            }
            vcpu.vmx_active = true;

            if !vmclear(vmcs_phys) {
                return Err("VMCLEAR failed");
            }
            if !vmptrld(vmcs_phys) {
                return Err("VMPTRLD failed");
            }

            let (pin_msr, proc_msr, exit_msr, entry_msr) = if caps.vmx_true_ctls {
                (
                    IA32_VMX_TRUE_PINBASED_CTLS,
                    IA32_VMX_TRUE_PROCBASED_CTLS,
                    IA32_VMX_TRUE_EXIT_CTLS,
                    IA32_VMX_TRUE_ENTRY_CTLS,
                )
            } else {
                (
                    IA32_VMX_PINBASED_CTLS,
                    IA32_VMX_PROCBASED_CTLS,
                    IA32_VMX_EXIT_CTLS,
                    IA32_VMX_ENTRY_CTLS,
                )
            };

            let desired_pin = if cfg.intercept_msrs {
                PIN_EXT_INTR_EXITING
            } else {
                0
            };
            let pin_ctls = adjust_vmx_ctl(pin_msr, desired_pin);
            let proc_ctls = adjust_vmx_ctl(
                proc_msr,
                CPU_HLT_EXITING | CPU_UNCOND_IO_EXITING | CPU_ACTIVATE_SECONDARY,
            );
            let mut desired_proc2 = CPU2_ENABLE_EPT;
            if caps.intel_unrestricted_guest {
                desired_proc2 |= CPU2_UNRESTRICTED_GUEST;
            }
            let proc_ctls2 = adjust_vmx_ctl(IA32_VMX_PROCBASED_CTLS2, desired_proc2);
            let exit_ctls = adjust_vmx_ctl(exit_msr, EXIT_HOST_ADDR_SPACE_SIZE | EXIT_LOAD_IA32_EFER);
            let entry_ctls = adjust_vmx_ctl(entry_msr, ENTRY_IA32E_MODE_GUEST | ENTRY_LOAD_IA32_EFER);

            let gdtr = sgdt();
            let idtr = sidt();
            let tr_sel = read_tr();
            let tr_base = read_tr_base(gdtr, tr_sel)?;
            let host_efer = rdmsr(IA32_EFER);
            let host_pat = rdmsr(IA32_PAT);
            let guest_cr0 = (0x8005_0033u64 | cr0_fixed0) & cr0_fixed1;
            let guest_cr4 = (CR4_PAE | cr4_fixed0) & cr4_fixed1;

            let mut ok = true;
            ok &= vmwrite(VMCS_PIN_BASED_CTLS, pin_ctls as u64);
            ok &= vmwrite(VMCS_PROC_BASED_CTLS, proc_ctls as u64);
            ok &= vmwrite(VMCS_PROC_BASED_CTLS2, proc_ctls2 as u64);
            ok &= vmwrite(VMCS_VM_EXIT_CTLS, exit_ctls as u64);
            ok &= vmwrite(VMCS_VM_ENTRY_CTLS, entry_ctls as u64);
            ok &= vmwrite(VMCS_EXCEPTION_BITMAP, 0);
            ok &= vmwrite(VMCS_EPT_POINTER, eptp);
            ok &= vmwrite(VMCS_LINK_POINTER, u64::MAX);

            ok &= vmwrite(VMCS_CR0_GUEST_HOST_MASK, 0);
            // Trap guest attempts to toggle CR4.VMXE while exposing CR4_PAE in shadow (VMXE=0).
            ok &= vmwrite(VMCS_CR4_GUEST_HOST_MASK, CR4_VMXE);
            ok &= vmwrite(VMCS_CR0_READ_SHADOW, guest_cr0);
            ok &= vmwrite(VMCS_CR4_READ_SHADOW, CR4_PAE);

            // Host state.
            ok &= vmwrite(VMCS_HOST_CR0, host_cr0);
            ok &= vmwrite(VMCS_HOST_CR3, vmm::kernel_cr3());
            ok &= vmwrite(VMCS_HOST_CR4, host_cr4);
            ok &= vmwrite(VMCS_HOST_ES_SEL, (read_seg_es() & 0xF8) as u64);
            ok &= vmwrite(VMCS_HOST_CS_SEL, (read_seg_cs() & 0xF8) as u64);
            ok &= vmwrite(VMCS_HOST_SS_SEL, (read_seg_ss() & 0xF8) as u64);
            ok &= vmwrite(VMCS_HOST_DS_SEL, (read_seg_ds() & 0xF8) as u64);
            ok &= vmwrite(VMCS_HOST_FS_SEL, (read_seg_fs() & 0xF8) as u64);
            ok &= vmwrite(VMCS_HOST_GS_SEL, (read_seg_gs() & 0xF8) as u64);
            ok &= vmwrite(VMCS_HOST_TR_SEL, (tr_sel & 0xF8) as u64);
            ok &= vmwrite(VMCS_HOST_FS_BASE, rdmsr(IA32_FS_BASE));
            ok &= vmwrite(VMCS_HOST_GS_BASE, rdmsr(IA32_GS_BASE));
            ok &= vmwrite(VMCS_HOST_TR_BASE, tr_base);
            ok &= vmwrite(VMCS_HOST_GDTR_BASE, gdtr.base);
            ok &= vmwrite(VMCS_HOST_IDTR_BASE, idtr.base);
            ok &= vmwrite(VMCS_HOST_SYSENTER_CS, rdmsr(IA32_SYSENTER_CS));
            ok &= vmwrite(VMCS_HOST_SYSENTER_ESP, rdmsr(IA32_SYSENTER_ESP));
            ok &= vmwrite(VMCS_HOST_SYSENTER_EIP, rdmsr(IA32_SYSENTER_EIP));
            ok &= vmwrite(VMCS_HOST_IA32_EFER, host_efer);

            // Guest 64-bit Long Mode state.
            ok &= vmwrite(VMCS_GUEST_CR0, guest_cr0);
            ok &= vmwrite(VMCS_GUEST_CR3, cfg.guest_cr3 & PAGE_MASK);
            ok &= vmwrite(VMCS_GUEST_CR4, guest_cr4);
            ok &= vmwrite(VMCS_GUEST_DR7, 0x400);
            ok &= vmwrite(VMCS_GUEST_RSP, cfg.entry_rsp);
            ok &= vmwrite(VMCS_GUEST_RIP, cfg.entry_rip);
            ok &= vmwrite(VMCS_GUEST_RFLAGS, 0x2);
            ok &= vmwrite(VMCS_GUEST_IA32_EFER, GUEST_EFER_INTEL);
            ok &= vmwrite(VMCS_GUEST_IA32_PAT, if host_pat != 0 { host_pat } else { DEFAULT_PAT });
            ok &= vmwrite(VMCS_GUEST_SYSENTER_CS, 0);
            ok &= vmwrite(VMCS_GUEST_SYSENTER_ESP, 0);
            ok &= vmwrite(VMCS_GUEST_SYSENTER_EIP, 0);
            ok &= vmwrite(VMCS_GUEST_INTERRUPTIBILITY, 0);
            ok &= vmwrite(VMCS_GUEST_ACTIVITY_STATE, 0);

            ok &= vmwrite(VMCS_GUEST_CS_SEL, 0x08);
            ok &= vmwrite(VMCS_GUEST_CS_BASE, 0);
            ok &= vmwrite(VMCS_GUEST_CS_LIMIT, 0xFFFF_FFFF);
            ok &= vmwrite(VMCS_GUEST_CS_AR, 0xA09B);

            for (sel_f, base_f, lim_f, ar_f) in [
                (VMCS_GUEST_ES_SEL, VMCS_GUEST_ES_BASE, VMCS_GUEST_ES_LIMIT, VMCS_GUEST_ES_AR),
                (VMCS_GUEST_SS_SEL, VMCS_GUEST_SS_BASE, VMCS_GUEST_SS_LIMIT, VMCS_GUEST_SS_AR),
                (VMCS_GUEST_DS_SEL, VMCS_GUEST_DS_BASE, VMCS_GUEST_DS_LIMIT, VMCS_GUEST_DS_AR),
                (VMCS_GUEST_FS_SEL, VMCS_GUEST_FS_BASE, VMCS_GUEST_FS_LIMIT, VMCS_GUEST_FS_AR),
                (VMCS_GUEST_GS_SEL, VMCS_GUEST_GS_BASE, VMCS_GUEST_GS_LIMIT, VMCS_GUEST_GS_AR),
            ] {
                ok &= vmwrite(sel_f, 0x10);
                ok &= vmwrite(base_f, 0);
                ok &= vmwrite(lim_f, 0xFFFF_FFFF);
                ok &= vmwrite(ar_f, 0xC093);
            }

            ok &= vmwrite(VMCS_GUEST_LDTR_SEL, 0);
            ok &= vmwrite(VMCS_GUEST_LDTR_BASE, 0);
            ok &= vmwrite(VMCS_GUEST_LDTR_LIMIT, 0);
            ok &= vmwrite(VMCS_GUEST_LDTR_AR, 0x10000);

            ok &= vmwrite(VMCS_GUEST_TR_SEL, 0x18);
            ok &= vmwrite(VMCS_GUEST_TR_BASE, cfg.tr_base);
            ok &= vmwrite(VMCS_GUEST_TR_LIMIT, cfg.tr_limit as u64);
            ok &= vmwrite(VMCS_GUEST_TR_AR, 0x008B);

            ok &= vmwrite(VMCS_GUEST_GDTR_BASE, cfg.gdtr_base);
            ok &= vmwrite(VMCS_GUEST_GDTR_LIMIT, cfg.gdtr_limit as u64);
            ok &= vmwrite(VMCS_GUEST_IDTR_BASE, 0);
            ok &= vmwrite(VMCS_GUEST_IDTR_LIMIT, 0xFFFF);

            if !ok {
                return Err("VMWRITE rejected one or more VMCS fields");
            }
        }

        Ok(vcpu)
    }

    fn guest_cr3(&self) -> u64 {
        unsafe { vmread(VMCS_GUEST_CR3) }
    }

    fn sync_guest_msr(&mut self, msr: u32, val: u64) {
        unsafe {
            match msr {
                IA32_EFER => {
                    let _ = vmwrite(VMCS_GUEST_IA32_EFER, val);
                }
                IA32_FS_BASE => {
                    let _ = vmwrite(VMCS_GUEST_FS_BASE, val);
                }
                IA32_GS_BASE => {
                    let _ = vmwrite(VMCS_GUEST_GS_BASE, val);
                }
                IA32_KERNEL_GS_BASE => {
                    self.guest_kernel_gs_base = val;
                    self.swap_syscall_msrs = true;
                }
                IA32_STAR => {
                    self.guest_star = val;
                    self.swap_syscall_msrs = true;
                }
                IA32_LSTAR => {
                    self.guest_lstar = val;
                    self.swap_syscall_msrs = true;
                }
                IA32_CSTAR => {
                    self.guest_cstar = val;
                    self.swap_syscall_msrs = true;
                }
                IA32_FMASK => {
                    self.guest_sfmask = val;
                    self.swap_syscall_msrs = true;
                }
                IA32_SYSENTER_CS => {
                    let _ = vmwrite(VMCS_GUEST_SYSENTER_CS, val);
                }
                IA32_SYSENTER_ESP => {
                    let _ = vmwrite(VMCS_GUEST_SYSENTER_ESP, val);
                }
                IA32_SYSENTER_EIP => {
                    let _ = vmwrite(VMCS_GUEST_SYSENTER_EIP, val);
                }
                IA32_PAT => {
                    let _ = vmwrite(VMCS_GUEST_IA32_PAT, val);
                }
                _ => {}
            }
        }
    }

    fn inject_external_irq(&mut self, vector: u8) -> bool {
        unsafe {
            if (vmread(VMCS_GUEST_INTERRUPTIBILITY) & 0x03) != 0 {
                return false;
            }
            if (vmread(VMCS_VM_ENTRY_INTR_INFO) & INTR_INJ_VALID) != 0 {
                return false;
            }
            let _ = vmwrite(VMCS_VM_ENTRY_INTR_INFO, INTR_INJ_VALID | (vector as u64));
        }
        true
    }

    fn handle_cr_access(&mut self, regs: &mut HwGuestRegs, qual: u64) -> bool {
        let cr_num = (qual & 0x0F) as u8;
        let access_type = ((qual >> 4) & 0x03) as u8;
        let gpr_idx = ((qual >> 8) & 0x0F) as u8;
        unsafe {
            match (access_type, cr_num) {
                (0, 0) => {
                    let val = get_gpr(regs, gpr_idx);
                    let _ = vmwrite(VMCS_CR0_READ_SHADOW, val);
                    let _ = vmwrite(VMCS_GUEST_CR0, (val | self.cr0_fixed0) & self.cr0_fixed1);
                    true
                }
                (0, 3) => {
                    let val = get_gpr(regs, gpr_idx);
                    let _ = vmwrite(VMCS_GUEST_CR3, val & PAGE_MASK);
                    true
                }
                (0, 4) => {
                    let val = get_gpr(regs, gpr_idx);
                    let _ = vmwrite(VMCS_CR4_READ_SHADOW, val);
                    let _ = vmwrite(
                        VMCS_GUEST_CR4,
                        ((val | CR4_VMXE) | self.cr4_fixed0) & self.cr4_fixed1,
                    );
                    true
                }
                (1, 0) => {
                    set_gpr(regs, gpr_idx, vmread(VMCS_CR0_READ_SHADOW));
                    true
                }
                (1, 3) => {
                    set_gpr(regs, gpr_idx, vmread(VMCS_GUEST_CR3));
                    true
                }
                (1, 4) => {
                    set_gpr(regs, gpr_idx, vmread(VMCS_CR4_READ_SHADOW));
                    true
                }
                (2, 0) => {
                    let shadow = vmread(VMCS_CR0_READ_SHADOW) & !(1u64 << 3);
                    let _ = vmwrite(VMCS_CR0_READ_SHADOW, shadow);
                    let _ = vmwrite(VMCS_GUEST_CR0, (shadow | self.cr0_fixed0) & self.cr0_fixed1);
                    true
                }
                (3, 0) => {
                    let src = (qual >> 16) & 0x0F;
                    let cur = vmread(VMCS_CR0_READ_SHADOW);
                    let shadow = (cur & !0x0E) | (src & 0x0F);
                    let _ = vmwrite(VMCS_CR0_READ_SHADOW, shadow);
                    let _ = vmwrite(VMCS_GUEST_CR0, (shadow | self.cr0_fixed0) & self.cr0_fixed1);
                    true
                }
                _ => false,
            }
        }
    }

    fn handle_xsetbv(&mut self, regs: &HwGuestRegs) {
        if (regs.rcx as u32) != 0 || (read_cr4() & CR4_OSXSAVE) == 0 {
            return;
        }
        let (eax_ok, _, _, edx_ok) = cpuid_raw(0x0D, 0);
        let allowed = ((edx_ok as u64) << 32) | (eax_ok as u64);
        let requested = ((regs.rdx & 0xFFFF_FFFF) << 32) | (regs.rax & 0xFFFF_FFFF);
        let safe_val = requested & allowed;
        if (safe_val & 1) != 0 && (safe_val & 0x06) != 0x04 {
            unsafe {
                xsetbv_raw(0, safe_val);
            }
        }
    }

    fn run_once(&mut self, regs: &mut HwGuestRegs) -> Result<(HwVmExit, u64), &'static str> {
        let mut internal_steps = 0u32;
        loop {
            unsafe {
                let _ = vmwrite(VMCS_GUEST_RIP, regs.rip);
                let _ = vmwrite(VMCS_GUEST_RSP, regs.rsp);
                let _ = vmwrite(VMCS_GUEST_RFLAGS, regs.rflags);

                let saved_if = if self.swap_syscall_msrs {
                    Some(save_and_cli())
                } else {
                    None
                };
                let saved_host_msrs = if self.swap_syscall_msrs {
                    let s = (
                        rdmsr(IA32_STAR),
                        rdmsr(IA32_LSTAR),
                        rdmsr(IA32_CSTAR),
                        rdmsr(IA32_FMASK),
                        rdmsr(IA32_KERNEL_GS_BASE),
                    );
                    wrmsr(IA32_STAR, self.guest_star);
                    wrmsr(IA32_LSTAR, self.guest_lstar);
                    wrmsr(IA32_CSTAR, self.guest_cstar);
                    wrmsr(IA32_FMASK, self.guest_sfmask);
                    wrmsr(IA32_KERNEL_GS_BASE, self.guest_kernel_gs_base);
                    Some(s)
                } else {
                    None
                };

                let rc = wmos_vmx_run(regs as *mut HwGuestRegs, u8::from(self.launched));

                if let Some((star, lstar, cstar, fmask, kgs)) = saved_host_msrs {
                    self.guest_kernel_gs_base = rdmsr(IA32_KERNEL_GS_BASE);
                    wrmsr(IA32_STAR, star);
                    wrmsr(IA32_LSTAR, lstar);
                    wrmsr(IA32_CSTAR, cstar);
                    wrmsr(IA32_FMASK, fmask);
                    wrmsr(IA32_KERNEL_GS_BASE, kgs);
                }
                if let Some(prev_if) = saved_if {
                    restore_if(prev_if);
                }

                if rc != 0 {
                    let err_code = if rc == 2 {
                        vmread(VMCS_VM_INSTR_ERROR)
                    } else {
                        0
                    };
                    serial_println!("[wmos] vmx entry error rc={} vm_instr_err={}", rc, err_code);
                    return Err("Intel VT-x VMLAUNCH/VMRESUME failed");
                }
                self.launched = true;

                regs.rip = vmread(VMCS_GUEST_RIP);
                regs.rsp = vmread(VMCS_GUEST_RSP);
                regs.rflags = vmread(VMCS_GUEST_RFLAGS);

                let reason = (vmread(VMCS_EXIT_REASON) & 0xFFFF) as u32;
                let instr_len = vmread(VMCS_EXIT_INSTR_LEN);
                let qual = vmread(VMCS_EXIT_QUALIFICATION);
                let next_rip = if reason == VMX_EXIT_EXT_INTR {
                    regs.rip
                } else {
                    regs.rip.wrapping_add(instr_len)
                };

                if internal_steps < MAX_INTERNAL_VMX_EXITS {
                    if reason == VMX_EXIT_CR_ACCESS && self.handle_cr_access(regs, qual) {
                        regs.rip = next_rip;
                        internal_steps += 1;
                        continue;
                    }
                    if reason == VMX_EXIT_XSETBV {
                        self.handle_xsetbv(regs);
                        regs.rip = next_rip;
                        internal_steps += 1;
                        continue;
                    }
                }

                let exit = match reason {
                    VMX_EXIT_EXT_INTR => HwVmExit::ExternalInterrupt,
                    VMX_EXIT_CPUID => HwVmExit::Cpuid,
                    VMX_EXIT_HLT => HwVmExit::Hlt,
                    VMX_EXIT_VMCALL => HwVmExit::Hypercall,
                    VMX_EXIT_RDMSR => HwVmExit::Rdmsr {
                        msr: regs.rcx as u32,
                    },
                    VMX_EXIT_WRMSR => HwVmExit::Wrmsr {
                        msr: regs.rcx as u32,
                        val: ((regs.rdx & 0xFFFF_FFFF) << 32) | (regs.rax & 0xFFFF_FFFF),
                    },
                    VMX_EXIT_IO => {
                        let port = ((qual >> 16) & 0xFFFF) as u16;
                        let is_in = (qual & (1 << 3)) != 0;
                        let is_str = (qual & (1 << 4)) != 0;
                        let rep = (qual & (1 << 5)) != 0;
                        let size = ((qual & 0x07) as u8) + 1;
                        if is_str {
                            let instr_info = vmread(VMCS_EXIT_INSTR_INFO);
                            let addr_size = match (instr_info >> 7) & 0x07 {
                                0 => 2,
                                1 => 4,
                                _ => 8,
                            };
                            HwVmExit::IoString {
                                port,
                                size,
                                is_in,
                                rep,
                                addr_size,
                            }
                        } else if is_in {
                            HwVmExit::IoIn { port, size }
                        } else {
                            let mask = match size {
                                4 => 0xFFFF_FFFF,
                                2 => 0xFFFF,
                                _ => 0xFF,
                            };
                            HwVmExit::IoOut {
                                port,
                                size,
                                val: (regs.rax as u32) & mask,
                            }
                        }
                    }
                    VMX_EXIT_EPT_VIOLATION => HwVmExit::NpfOrEpt {
                        gpa: vmread(VMCS_GUEST_PHYSICAL_ADDR),
                        qual,
                    },
                    code => HwVmExit::Other { code: code as u64 },
                };
                return Ok((exit, next_rip));
            }
        }
    }
}

impl Drop for VmxVcpu {
    fn drop(&mut self) {
        if self.vmx_active {
            unsafe {
                let _ = vmclear(self.vmcs_phys);
                vmxoff();
                write_cr4(self.orig_cr4);
                write_cr0(self.orig_cr0);
            }
            self.vmx_active = false;
        }
        pmm::free_frame(self.vmcs_phys);
        pmm::free_frame(self.vmxon_phys);
    }
}

enum HwVcpu {
    Intel(VmxVcpu),
    Amd(SvmVcpu),
}

/// Hardware-backed MicroVM pairing isolated PMM guest memory with a real VT-x or AMD-V vCPU.
pub struct HwMicroVm {
    backend: HwVirtBackend,
    memory: HwGuestMemory,
    vcpu: HwVcpu,
    regs: HwGuestRegs,
    ept_or_npt_root: u64,
}

impl HwMicroVm {
    /// Creates a hardware MicroVM on the active VT-x/EPT or AMD-V/NPT backend with full guest configuration.
    pub fn new_with_config(cfg: HwGuestConfig) -> Result<Self, &'static str> {
        let caps = probe_hw_virt();
        let mut memory = HwGuestMemory::new(cfg.ram_bytes)?;
        let (backend, ept_or_npt_root, vcpu) = match caps.backend {
            HwVirtBackend::IntelVmx if caps.intel_ept_usable => {
                let eptp = memory.build_intel_ept()?;
                let v = VmxVcpu::new(&caps, eptp, &cfg)?;
                (HwVirtBackend::IntelVmx, eptp, HwVcpu::Intel(v))
            }
            HwVirtBackend::AmdSvm if caps.amd_npt_usable => {
                let n_cr3 = memory.build_amd_npt()?;
                let v = SvmVcpu::new(&caps, n_cr3, &cfg)?;
                (HwVirtBackend::AmdSvm, n_cr3, HwVcpu::Amd(v))
            }
            HwVirtBackend::IntelVmx => return Err("Intel VT-x present but EPT unusable"),
            HwVirtBackend::AmdSvm => return Err("AMD-V SVM present but NPT unusable"),
            HwVirtBackend::None => return Err("No usable hardware VT-x or AMD-V SVM"),
        };

        let regs = HwGuestRegs {
            rsi: cfg.entry_rsi,
            rip: cfg.entry_rip,
            rsp: cfg.entry_rsp,
            rflags: 0x2,
            ..HwGuestRegs::default()
        };

        Ok(Self {
            backend,
            memory,
            vcpu,
            regs,
            ept_or_npt_root,
        })
    }

    /// Creates a hardware MicroVM on the active VT-x/EPT or AMD-V/NPT backend with default descriptors.
    pub fn new(ram_bytes: usize, guest_cr3: u64, entry_rip: u64, entry_rsp: u64) -> Result<Self, &'static str> {
        Self::new_with_config(HwGuestConfig {
            ram_bytes,
            guest_cr3,
            entry_rip,
            entry_rsp,
            entry_rsi: 0,
            gdtr_base: 0,
            gdtr_limit: 0xFFFF,
            tr_base: 0,
            tr_limit: 0x67,
            intercept_msrs: false,
        })
    }

    /// Returns the active hardware backend for this MicroVM.
    #[inline]
    pub fn backend(&self) -> HwVirtBackend {
        self.backend
    }

    /// Returns the active Intel `EPTP` or AMD `n_cr3` root value.
    #[inline]
    pub fn ept_or_npt_root(&self) -> u64 {
        self.ept_or_npt_root
    }

    /// Grants immutable access to the guest register bank.
    #[inline]
    pub fn regs(&self) -> &HwGuestRegs {
        &self.regs
    }

    /// Grants mutable access to the guest register bank.
    #[inline]
    pub fn regs_mut(&mut self) -> &mut HwGuestRegs {
        &mut self.regs
    }

    /// Grants immutable access to the guest physical RAM backing this MicroVM.
    #[inline]
    pub fn memory(&self) -> &HwGuestMemory {
        &self.memory
    }

    /// Grants mutable access to the guest physical RAM backing this MicroVM.
    #[inline]
    pub fn memory_mut(&mut self) -> &mut HwGuestMemory {
        &mut self.memory
    }

    /// Reads the live guest `CR3` from the backing VMCS or VMCB.
    #[inline]
    pub fn guest_cr3(&self) -> u64 {
        match &self.vcpu {
            HwVcpu::Intel(v) => v.guest_cr3(),
            HwVcpu::Amd(v) => v.guest_cr3(),
        }
    }

    /// Synchronizes an intercepted guest MSR into the active VMCS/VMCB or shadow MSR bank.
    #[inline]
    pub fn sync_guest_msr(&mut self, msr: u32, val: u64) {
        match &mut self.vcpu {
            HwVcpu::Intel(v) => v.sync_guest_msr(msr, val),
            HwVcpu::Amd(v) => v.sync_guest_msr(msr, val),
        }
    }

    /// Injects an external hardware interrupt vector when guest `RFLAGS.IF == 1` and no shadow/event blocks it.
    pub fn inject_external_irq(&mut self, vector: u8) -> bool {
        if (self.regs.rflags & (1 << 9)) == 0 {
            return false;
        }
        match &mut self.vcpu {
            HwVcpu::Intel(v) => v.inject_external_irq(vector),
            HwVcpu::Amd(v) => v.inject_external_irq(vector),
        }
    }

    /// Executes a single hardware `VMRUN` / `VMLAUNCH` / `VMRESUME` step and returns `(exit, next_rip)`.
    pub fn step_once(&mut self) -> Result<(HwVmExit, u64), &'static str> {
        let npt_dirty = self.memory.take_npt_dirty();
        match &mut self.vcpu {
            HwVcpu::Intel(v) => v.run_once(&mut self.regs),
            HwVcpu::Amd(v) => {
                if npt_dirty {
                    v.tlb_flush_pending = true;
                }
                v.run_once(&mut self.regs)
            }
        }
    }

    /// Executes guest code until `HLT`, shutdown, unexpected fault, or `max_exits`.
    pub fn run_until_halt(&mut self, max_exits: u64) -> HwMicroVmReport {
        let mut exits = 0u64;
        let mut cpuid_exits = 0u64;
        let mut io_exits = 0u64;
        let mut hypercalls = 0u64;
        let mut halted = false;
        let mut out_bytes = Vec::new();
        let mut error = None;

        while exits < max_exits {
            let (exit, next_rip) = match self.step_once() {
                Ok(pair) => pair,
                Err(msg) => {
                    error = Some(msg);
                    break;
                }
            };
            exits += 1;

            match exit {
                HwVmExit::Cpuid => {
                    cpuid_exits += 1;
                    let leaf = self.regs.rax as u32;
                    let subleaf = self.regs.rcx as u32;
                    if leaf == WMOS_CPUID_LEAF {
                        self.regs.rax = WMOS_CPUID_MAX_LEAF as u64;
                        self.regs.rbx = u32::from_le_bytes(*b"WMOS") as u64;
                        self.regs.rcx = u32::from_le_bytes(*b"Micr") as u64;
                        self.regs.rdx = u32::from_le_bytes(*b"oVM\0") as u64;
                    } else {
                        let (a, b, c, d) = cpuid_raw(leaf, subleaf);
                        self.regs.rax = a as u64;
                        self.regs.rbx = b as u64;
                        self.regs.rcx = c as u64;
                        self.regs.rdx = d as u64;
                    }
                    self.regs.rip = next_rip;
                }
                HwVmExit::IoOut { port, val, .. } => {
                    io_exits += 1;
                    if port == COM1_DATA_PORT && out_bytes.len() < MAX_GUEST_OUT_BYTES {
                        out_bytes.push((val & 0xFF) as u8);
                    }
                    self.regs.rip = next_rip;
                }
                HwVmExit::IoIn { port, .. } => {
                    io_exits += 1;
                    self.regs.rax = if port == COM1_DATA_PORT + 5 { 0x60 } else { 0 };
                    self.regs.rip = next_rip;
                }
                HwVmExit::IoString {
                    port,
                    size,
                    is_in,
                    rep,
                    addr_size,
                } => {
                    io_exits += 1;
                    let addr_mask = match addr_size {
                        2 => 0xFFFFu64,
                        4 => 0xFFFF_FFFFu64,
                        _ => u64::MAX,
                    };
                    let count = if rep {
                        (self.regs.rcx & addr_mask).min(MAX_STRING_IO_STEPS)
                    } else {
                        1
                    };
                    let step = size as u64;
                    let df = (self.regs.rflags & (1 << 10)) != 0;
                    let cr3 = self.guest_cr3();
                    let mut io_err = None;
                    for _ in 0..count {
                        if is_in {
                            let val = if port == COM1_DATA_PORT + 5 { 0x60u32 } else { 0u32 };
                            let raw = val.to_le_bytes();
                            let ptr = self.regs.rdi & addr_mask;
                            if let Err(msg) = self.memory.write_guest_va(cr3, ptr, &raw[..size as usize]) {
                                io_err = Some(msg);
                                break;
                            }
                            let next_ptr = if df {
                                ptr.wrapping_sub(step)
                            } else {
                                ptr.wrapping_add(step)
                            } & addr_mask;
                            self.regs.rdi = (self.regs.rdi & !addr_mask) | next_ptr;
                        } else {
                            let mut raw = [0u8; 4];
                            let ptr = self.regs.rsi & addr_mask;
                            if let Err(msg) = self.memory.read_guest_va(cr3, ptr, &mut raw[..size as usize]) {
                                io_err = Some(msg);
                                break;
                            }
                            if port == COM1_DATA_PORT {
                                for &b in &raw[..size as usize] {
                                    if out_bytes.len() < MAX_GUEST_OUT_BYTES {
                                        out_bytes.push(b);
                                    }
                                }
                            }
                            let next_ptr = if df {
                                ptr.wrapping_sub(step)
                            } else {
                                ptr.wrapping_add(step)
                            } & addr_mask;
                            self.regs.rsi = (self.regs.rsi & !addr_mask) | next_ptr;
                        }
                        if rep {
                            let next_rcx = (self.regs.rcx & addr_mask).wrapping_sub(1) & addr_mask;
                            self.regs.rcx = (self.regs.rcx & !addr_mask) | next_rcx;
                        }
                    }
                    if let Some(msg) = io_err {
                        error = Some(msg);
                        break;
                    }
                    self.regs.rip = next_rip;
                }
                HwVmExit::Rdmsr { .. } => {
                    self.regs.rax = 0;
                    self.regs.rdx = 0;
                    self.regs.rip = next_rip;
                }
                HwVmExit::Wrmsr { msr, val } => {
                    self.sync_guest_msr(msr, val);
                    self.regs.rip = next_rip;
                }
                HwVmExit::Hypercall => {
                    hypercalls += 1;
                    if self.regs.rax == WMOS_HC_VERSION {
                        self.regs.rax = WMOS_HC_ABI_VERSION;
                    }
                    self.regs.rip = next_rip;
                }
                HwVmExit::ExternalInterrupt => {}
                HwVmExit::Hlt => {
                    halted = true;
                    break;
                }
                HwVmExit::Shutdown => {
                    error = Some("Guest triple-faulted (shutdown VM-exit)");
                    break;
                }
                HwVmExit::NpfOrEpt { .. } => {
                    error = Some("Unexpected guest EPT/NPT violation");
                    break;
                }
                HwVmExit::Other { .. } => {
                    error = Some("Unhandled hardware VM-exit");
                    break;
                }
            }
        }

        if !halted && error.is_none() {
            error = Some("Guest exceeded max VM-exit budget");
        }

        let guest_out = String::from(String::from_utf8_lossy(&out_bytes));
        HwMicroVmReport {
            backend: self.backend,
            hw_executed: exits > 0 && error.is_none(),
            ept_or_npt_built: true,
            ept_or_npt_root: self.ept_or_npt_root,
            exits,
            cpuid_exits,
            io_exits,
            hypercalls,
            halted,
            shm_zc_ok: false,
            guest_out,
            error,
        }
    }
}

fn build_selftest_guest_code(backend: HwVirtBackend) -> Vec<u8> {
    let hc_op: u8 = match backend {
        HwVirtBackend::AmdSvm => 0xD9, // VMMCALL (0F 01 D9)
        _ => 0xC1,                     // VMCALL  (0F 01 C1)
    };
    let mut code = Vec::with_capacity(56);
    // mov eax, 0x4000_0000
    code.push(0xB8);
    code.extend_from_slice(&WMOS_CPUID_LEAF.to_le_bytes());
    // cpuid
    code.extend_from_slice(&[0x0F, 0xA2]);
    // mov esi, SELFTEST_MSG_GPA
    code.push(0xBE);
    code.extend_from_slice(&(SELFTEST_MSG_GPA as u32).to_le_bytes());
    // mov ecx, SELFTEST_MSG.len()
    code.push(0xB9);
    code.extend_from_slice(&(SELFTEST_MSG.len() as u32).to_le_bytes());
    // mov edx, COM1_DATA_PORT
    code.push(0xBA);
    code.extend_from_slice(&(COM1_DATA_PORT as u32).to_le_bytes());
    // loop: lodsb; out dx, al; dec ecx; jnz -6
    code.extend_from_slice(&[0xAC, 0xEE, 0xFF, 0xC9, 0x75, 0xFA]);
    // xor eax, eax
    code.extend_from_slice(&[0x31, 0xC0]);
    // vmcall / vmmcall
    code.extend_from_slice(&[0x0F, 0x01, hc_op]);
    // mov edi, SELFTEST_SHM_GPA
    code.push(0xBF);
    code.extend_from_slice(&(SELFTEST_SHM_GPA as u32).to_le_bytes());
    // mov dword ptr [rdi], SELFTEST_SHM_MAGIC ("WMFB")
    code.extend_from_slice(&[0xC7, 0x07]);
    code.extend_from_slice(&SELFTEST_SHM_MAGIC.to_le_bytes());
    // hlt
    code.push(0xF4);
    code
}

fn populate_selftest_guest(mem: &mut HwGuestMemory, backend: HwVirtBackend) -> Result<(), &'static str> {
    // 4-level guest identity page tables mapping 0..2 MiB and 0xE000_0000..0xE020_0000.
    let pml4e = (SELFTEST_PDPT_GPA | 0x03).to_le_bytes();
    let pdpte = (SELFTEST_PD_GPA | 0x03).to_le_bytes();
    let pdpte3 = (SELFTEST_PD3_GPA | 0x03).to_le_bytes();
    let pde = 0x83u64.to_le_bytes(); // PRESENT | WRITABLE | PS (2 MiB)
    let pde_shm = (SELFTEST_SHM_GPA | 0x83).to_le_bytes();
    mem.write_guest(SELFTEST_PML4_GPA, &pml4e)?;
    mem.write_guest(SELFTEST_PDPT_GPA, &pdpte)?;
    mem.write_guest(SELFTEST_PDPT_GPA + 3 * 8, &pdpte3)?;
    mem.write_guest(SELFTEST_PD_GPA, &pde)?;
    mem.write_guest(SELFTEST_PD3_GPA + 256 * 8, &pde_shm)?;

    let code = build_selftest_guest_code(backend);
    mem.write_guest(SELFTEST_CODE_GPA, &code)?;
    mem.write_guest(SELFTEST_MSG_GPA, SELFTEST_MSG)?;
    Ok(())
}

/// Runs a live hardware VT-x or AMD-V MicroVM guest proof, falling back safely to EPT/NPT verification when unavailable.
pub fn hw_microvm_selftest() -> HwMicroVmReport {
    let caps = probe_hw_virt();
    let zc_frame = pmm::alloc_frame();
    if let Some(frame) = zc_frame {
        zero_frame(frame);
    }

    let mut report = match HwMicroVm::new(
        SELFTEST_RAM_BYTES,
        SELFTEST_PML4_GPA,
        SELFTEST_CODE_GPA,
        SELFTEST_STACK_GPA,
    ) {
        Ok(mut vm) => {
            let backend = vm.backend();
            let map_res = match zc_frame {
                Some(frame) => vm.memory_mut().map_external_frames(SELFTEST_SHM_GPA, &[frame]),
                None => Err("Out of PMM frames for zero-copy selftest page"),
            };
            let pop_res = populate_selftest_guest(vm.memory_mut(), backend);
            match map_res.and(pop_res) {
                Err(msg) => HwMicroVmReport {
                    backend: vm.backend(),
                    hw_executed: false,
                    ept_or_npt_built: true,
                    ept_or_npt_root: vm.ept_or_npt_root(),
                    exits: 0,
                    cpuid_exits: 0,
                    io_exits: 0,
                    hypercalls: 0,
                    halted: false,
                    shm_zc_ok: false,
                    guest_out: String::new(),
                    error: Some(msg),
                },
                Ok(()) => vm.run_until_halt(256),
            }
        }
        Err(reason) => {
            let mut root = 0u64;
            let mut built = false;
            let mut err = Some(reason);
            if let Ok(mut mem) = HwGuestMemory::new(SELFTEST_RAM_BYTES) {
                let map_ok = match zc_frame {
                    Some(frame) => mem.map_external_frames(SELFTEST_SHM_GPA, &[frame]).is_ok(),
                    None => true,
                };
                if map_ok && populate_selftest_guest(&mut mem, caps.backend).is_ok() {
                    if let Ok(eptp) = mem.build_intel_ept() {
                        if mem.build_amd_npt().is_ok() {
                            root = eptp;
                            built = true;
                        }
                    }
                }
            } else {
                err = Some("Out of PMM frames for fallback EPT/NPT selftest");
            }
            HwMicroVmReport {
                backend: HwVirtBackend::None,
                hw_executed: false,
                ept_or_npt_built: built,
                ept_or_npt_root: root,
                exits: 0,
                cpuid_exits: 0,
                io_exits: 0,
                hypercalls: 0,
                halted: false,
                shm_zc_ok: false,
                guest_out: String::new(),
                error: if caps.backend == HwVirtBackend::None && built {
                    None
                } else {
                    err
                },
            }
        }
    };

    // Verify and free `zc_frame` only after `vm` (and its EPT/NPT) has dropped.
    if let Some(frame) = zc_frame {
        let marker = unsafe { read_volatile(phys_to_virt(frame) as *const u32) };
        report.shm_zc_ok = report.hw_executed && marker == SELFTEST_SHM_MAGIC;
        pmm::free_frame(frame);
    }

    serial_println!(
        "[wmos] hw_microvm ok backend={} hw_exec={} exits={} shm_zc={} guest_out={}",
        report.backend.as_str(),
        report.hw_executed,
        report.exits,
        report.shm_zc_ok,
        report.guest_out.trim_end_matches('\n')
    );
    report
}
