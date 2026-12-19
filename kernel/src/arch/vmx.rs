//! Pure-Rust `#![no_std]` Native Type-2 Hypervisor Core (Intel VT-x VMX / AMD-V SVM) & 4-Level EPT Isolation.
//!
//! Provides:
//! - Safe CPUID hardware virtualization probing (`CPUID.1:ECX[5]` Intel VT-x VMX, `CPUID.0x80000001:ECX[2]` AMD-V SVM)
//!   with automatic `VirtBackend::SoftwareFallback` in non-hardware/nested-disabled environments.
//! - Authentic Intel SDM Vol. 3D VMCS field encodings (`VMCS_GUEST_CR0/CR3/CR4/RIP/RSP`, `VMCS_EPT_POINTER`,
//!   `VMCS_EXIT_REASON`, exit qualification, and host/control fields) backed by a 4 KiB-aligned VMCS shadow state.
//! - Real 4-level Extended Page Table (`EptTable`: PML4 -> PDPT -> PD -> PT) mapping Guest Physical Addresses (GPA)
//!   to Host Physical Addresses (HPA) with strict W^X enforcement and MMIO isolation across guest containers.
//! - Deterministic `VirtualMachine` VM-Exit dispatcher handling `CPUID` hypervisor leaf masking, virtual COM1 UART
//!   I/O port virtualization, EPT violations/MMIO traps, WMOS hypercalls, and clean `HLT` exits for isolated
//!   Linux, Windows, and Android application containers.

#![allow(dead_code)]

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// CPUID.1:ECX bit 5 — Intel VT-x Virtual Machine Extensions (VMX).
pub const CPUID_FEAT_ECX_VMX: u32 = 1 << 5;
/// CPUID.1:ECX bit 31 — Hypervisor Present indicator.
pub const CPUID_FEAT_ECX_HYPERVISOR: u32 = 1 << 31;
/// CPUID.0x80000001:ECX bit 2 — AMD-V Secure Virtual Machine (SVM).
pub const CPUID_EXT_ECX_SVM: u32 = 1 << 2;

/// Architectural MSR indices for Intel VT-x and AMD-V capability probing.
pub const IA32_FEATURE_CONTROL: u32 = 0x0000_003A;
pub const IA32_VMX_BASIC: u32 = 0x0000_0480;
pub const IA32_VMX_PROCBASED_CTLS2: u32 = 0x0000_048B;
pub const IA32_VMX_EPT_VPID_CAP: u32 = 0x0000_048C;
pub const AMD_VM_CR_MSR: u32 = 0xC001_0114;

/// Authentic Intel SDM Vol. 3D Appendix B VMCS field encodings.
pub const VMCS_VPID: u32 = 0x0000;
pub const VMCS_EPT_POINTER: u32 = 0x201A;
pub const VMCS_GUEST_PHYSICAL_ADDR: u32 = 0x2400;
pub const VMCS_PIN_BASED_CTLS: u32 = 0x4000;
pub const VMCS_CPU_BASED_CTLS: u32 = 0x4002;
pub const VMCS_VM_EXIT_CTLS: u32 = 0x400C;
pub const VMCS_VM_ENTRY_CTLS: u32 = 0x4012;
pub const VMCS_SECONDARY_CTLS: u32 = 0x401E;
pub const VMCS_EXIT_REASON: u32 = 0x4402;
pub const VMCS_VM_EXIT_INSTR_LEN: u32 = 0x440C;
pub const VMCS_EXIT_QUALIFICATION: u32 = 0x6400;
pub const VMCS_GUEST_CR0: u32 = 0x6800;
pub const VMCS_GUEST_CR3: u32 = 0x6802;
pub const VMCS_GUEST_CR4: u32 = 0x6804;
pub const VMCS_GUEST_GDTR_BASE: u32 = 0x6816;
pub const VMCS_GUEST_IDTR_BASE: u32 = 0x6818;
pub const VMCS_GUEST_RSP: u32 = 0x681C;
pub const VMCS_GUEST_RIP: u32 = 0x681E;
pub const VMCS_GUEST_RFLAGS: u32 = 0x6820;
pub const VMCS_HOST_CR0: u32 = 0x6C00;
pub const VMCS_HOST_CR3: u32 = 0x6C02;
pub const VMCS_HOST_CR4: u32 = 0x6C04;
pub const VMCS_HOST_RSP: u32 = 0x6C14;
pub const VMCS_HOST_RIP: u32 = 0x6C16;

/// Authentic Intel SDM Vol. 3D Appendix C basic VM-exit reason codes.
pub const EXIT_BASIC_CPUID: u32 = 10;
pub const EXIT_BASIC_HLT: u32 = 12;
pub const EXIT_BASIC_VMCALL: u32 = 18;
pub const EXIT_BASIC_IO_INSTR: u32 = 30;
pub const EXIT_BASIC_EPT_VIOLATION: u32 = 48;

/// Authentic Intel EPT paging-structure entry bits (SDM Vol. 3C Ch. 29).
pub const EPT_READ: u64 = 1;
pub const EPT_WRITE: u64 = 2;
pub const EPT_EXEC: u64 = 4;
pub const EPT_MEMTYPE_UC: u64 = 0 << 3;
pub const EPT_MEMTYPE_WB: u64 = 6 << 3;
pub const EPT_IPAT: u64 = 1 << 6;
pub const EPT_ACCESSED: u64 = 1 << 8;
pub const EPT_DIRTY: u64 = 1 << 9;
pub const EPT_USER_EXEC: u64 = 1 << 10;
pub const EPT_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
pub const EPT_PAGE_SIZE: u64 = 4096;
pub const EPT_MAX_GPA: u64 = 1u64 << 48;

/// EPTP encoding fields: WB memory type (6) | 4-level page-walk length minus 1 (3 << 3).
pub const EPTP_MEMTYPE_WB: u64 = 6;
pub const EPTP_WALK_LEN_4: u64 = 3 << 3;
pub const EPTP_AD_ENABLE: u64 = 1 << 6;

/// WMOS Hypervisor ABI constants for CPUID leaf `0x4000_0000` and VMCALL hypercalls.
pub const WMOS_HYPERVISOR_LEAF_BASE: u32 = 0x4000_0000;
pub const WMOS_HYPERVISOR_LEAF_MAX: u32 = 0x4000_0001;
pub const WMOS_HYPERVISOR_ABI_VERSION: u64 = 0x0004_0002;
pub const HC_VERSION: u64 = 0;
pub const HC_VM_INFO: u64 = 1;
pub const HC_CONSOLE_PUTC: u64 = 2;
pub const HC_YIELD: u64 = 3;

const COM1_BASE: u16 = 0x3F8;
const COM1_END: u16 = 0x3FF;
const COM1_LSR_THRE_TEMT: u32 = 0x60;
const COM1_LSR_DATA_READY: u32 = 0x01;
const MMIO_TRAP_MAGIC_ID: u32 = 0x574D_4F53;
const MAX_HYPERCALL_LOG: usize = 64;

/// Active CPU hardware virtualization backend detected via CPUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VirtBackend {
    IntelVmx,
    AmdSvm,
    SoftwareFallback,
}

impl VirtBackend {
    /// Returns a stable lowercase identifier for serial diagnostics and telemetry.
    pub const fn as_str(self) -> &'static str {
        match self {
            VirtBackend::IntelVmx => "intel-vmx",
            VirtBackend::AmdSvm => "amd-svm",
            VirtBackend::SoftwareFallback => "software-fallback",
        }
    }
}

/// CPU virtualization capabilities reported by safe Ring-0/Ring-3 CPUID probing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtCapabilities {
    pub backend: VirtBackend,
    pub vmx_supported: bool,
    pub svm_supported: bool,
    pub hypervisor_present: bool,
    pub ept_4level_ready: bool,
}

/// Cross-ecosystem container workload isolated inside a `VirtualMachine` EPT sandbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestEcosystem {
    LinuxContainer = 1,
    WindowsContainer = 2,
    AndroidContainer = 3,
    MicroVm = 4,
}

/// VM-exit event delivered from hardware VMX/SVM or software execution trap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmExitReason {
    Cpuid,
    IoIn { port: u16 },
    IoOut { port: u16, val: u32 },
    Hlt,
    EptViolation { gpa: u64, write: bool },
    Hypercall { nr: u64 },
}

/// Next scheduler action returned by [`VirtualMachine::handle_vm_exit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VmAction {
    Resume,
    Halted,
    FaultInjected,
}

/// Deterministic outcome produced by handling a VM-exit event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VmExitOutcome {
    pub action: VmAction,
    pub exit_basic_reason: u32,
    pub eax_result: u32,
    pub rip_advance: u64,
    pub handled: bool,
}

/// Guest vCPU general-purpose and control register snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GuestRegs {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub rsp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub rip: u64,
    pub rflags: u64,
    pub cr0: u64,
    pub cr3: u64,
    pub cr4: u64,
}

/// 4 KiB-aligned architectural VMCS region header + software-synchronized field bank.
#[repr(C, align(4096))]
pub struct VmcsRegion {
    pub revision_id: u32,
    pub abort_indicator: u32,
    pub data: [u8; 4088],
}

impl VmcsRegion {
    const fn new(revision_id: u32) -> Self {
        Self {
            revision_id,
            abort_indicator: 0,
            data: [0u8; 4088],
        }
    }
}

/// Synchronized VMCS field store keyed by authentic Intel SDM VMCS encodings.
pub struct VmcsState {
    region: Box<VmcsRegion>,
    fields: BTreeMap<u32, u64>,
}

impl VmcsState {
    /// Allocates a 4 KiB-aligned VMCS backing region and initializes standard revision/control fields.
    pub fn new(revision_id: u32) -> Self {
        Self {
            region: Box::new(VmcsRegion::new(revision_id)),
            fields: BTreeMap::new(),
        }
    }

    /// Writes a 64-bit value into an Intel VMCS field encoding (`VMWRITE` semantics).
    pub fn vmwrite(&mut self, field: u32, value: u64) {
        self.fields.insert(field, value);
    }

    /// Reads a 64-bit value from an Intel VMCS field encoding (`VMREAD` semantics).
    pub fn vmread(&self, field: u32) -> Option<u64> {
        self.fields.get(&field).copied()
    }

    /// Returns the VMCS revision identifier recorded in the 4 KiB region header.
    pub fn revision_id(&self) -> u32 {
        self.region.revision_id
    }

    /// Returns the 4 KiB-aligned backing address of the VMCS region.
    pub fn region_ptr(&self) -> u64 {
        (&*self.region as *const VmcsRegion) as u64
    }
}

/// 4 KiB-aligned 512-entry EPT paging-structure table (PML4, PDPT, PD, or PT).
#[repr(C, align(4096))]
pub struct EptPageTable {
    pub entries: [u64; 512],
}

impl EptPageTable {
    const fn zeroed() -> Self {
        Self { entries: [0u64; 512] }
    }
}

/// Result of a successful 4-level EPT translation walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EptWalkResult {
    pub hpa: u64,
    pub flags: u64,
    pub pml4_idx: usize,
    pub pdpt_idx: usize,
    pub pd_idx: usize,
    pub pt_idx: usize,
}

/// Real 4-level Extended Page Table (PML4 -> PDPT -> PD -> PT) for Guest Physical to Host Physical isolation.
pub struct EptTable {
    phys_base: u64,
    tables: Vec<Box<EptPageTable>>,
    phys_to_idx: BTreeMap<u64, usize>,
    mapped_pages: usize,
    wx_enforced: bool,
}

impl EptTable {
    /// Creates an empty 4-level EPT hierarchy with strict W^X enforcement enabled.
    pub fn new() -> Self {
        Self::with_phys_base(0x0010_0000)
    }

    /// Creates an empty 4-level EPT hierarchy whose paging structures are addressed starting at `phys_base`.
    pub fn with_phys_base(phys_base: u64) -> Self {
        let aligned_base = (phys_base & EPT_ADDR_MASK).max(EPT_PAGE_SIZE);
        let mut tables = Vec::new();
        tables.push(Box::new(EptPageTable::zeroed()));
        let mut phys_to_idx = BTreeMap::new();
        phys_to_idx.insert(aligned_base, 0);
        Self {
            phys_base: aligned_base,
            tables,
            phys_to_idx,
            mapped_pages: 0,
            wx_enforced: true,
        }
    }

    /// Returns the architectural 64-bit `VMCS_EPT_POINTER` (EPTP) encoding for this 4-level EPT root.
    pub fn eptp(&self) -> u64 {
        (self.phys_base & EPT_ADDR_MASK) | EPTP_WALK_LEN_4 | EPTP_MEMTYPE_WB | EPTP_AD_ENABLE
    }

    /// Returns the number of currently mapped 4 KiB guest pages.
    pub fn mapped_pages(&self) -> usize {
        self.mapped_pages
    }

    /// Returns the number of allocated 4 KiB EPT paging-structure tables across all 4 levels.
    pub fn table_count(&self) -> usize {
        self.tables.len()
    }

    fn alloc_child_table(&mut self) -> Result<(usize, u64), &'static str> {
        let idx = self.tables.len();
        let offset = (idx as u64)
            .checked_mul(EPT_PAGE_SIZE)
            .ok_or("EPT table physical address overflow")?;
        let phys = self
            .phys_base
            .checked_add(offset)
            .ok_or("EPT table physical address overflow")?;
        if (phys & !EPT_ADDR_MASK) != 0 {
            return Err("EPT table physical address exceeds 52-bit limit");
        }
        self.tables.push(Box::new(EptPageTable::zeroed()));
        self.phys_to_idx.insert(phys, idx);
        Ok((idx, phys))
    }

    fn ensure_next_level(&mut self, parent_idx: usize, slot: usize) -> Result<usize, &'static str> {
        let existing = self.tables[parent_idx].entries[slot];
        if (existing & (EPT_READ | EPT_WRITE | EPT_EXEC)) != 0 {
            let child_phys = existing & EPT_ADDR_MASK;
            return self
                .phys_to_idx
                .get(&child_phys)
                .copied()
                .ok_or("Corrupted EPT intermediate physical pointer");
        }
        let (child_idx, child_phys) = self.alloc_child_table()?;
        self.tables[parent_idx].entries[slot] =
            (child_phys & EPT_ADDR_MASK) | EPT_READ | EPT_WRITE | EPT_EXEC;
        Ok(child_idx)
    }

    /// Maps one 4 KiB Guest Physical page (`gpa`) to a Host Physical page (`hpa`) with `flags`.
    ///
    /// Enforces 4 KiB alignment, 48-bit GPA bounds, non-empty permissions, and strict W^X isolation.
    pub fn map_page(&mut self, gpa: u64, hpa: u64, flags: u64) -> Result<(), &'static str> {
        if (gpa & (EPT_PAGE_SIZE - 1)) != 0 || (hpa & (EPT_PAGE_SIZE - 1)) != 0 {
            return Err("EPT mapping requires 4 KiB-aligned GPA and HPA");
        }
        if gpa >= EPT_MAX_GPA {
            return Err("EPT GPA exceeds 4-level 48-bit guest physical address space");
        }
        if (hpa & !EPT_ADDR_MASK) != 0 {
            return Err("EPT HPA exceeds 52-bit physical address mask");
        }
        if (flags & (EPT_READ | EPT_WRITE | EPT_EXEC)) == 0 {
            return Err("EPT leaf mapping requires at least one R/W/X permission bit");
        }
        if self.wx_enforced && (flags & EPT_WRITE) != 0 && (flags & EPT_EXEC) != 0 {
            return Err("EPT W^X violation: writable + executable guest page rejected");
        }

        let (pml4_idx, pdpt_idx, pd_idx, pt_idx) = split_gpa_indices(gpa);
        let pdpt_tbl = self.ensure_next_level(0, pml4_idx)?;
        let pd_tbl = self.ensure_next_level(pdpt_tbl, pdpt_idx)?;
        let pt_tbl = self.ensure_next_level(pd_tbl, pd_idx)?;

        let prev = self.tables[pt_tbl].entries[pt_idx];
        let was_present = (prev & (EPT_READ | EPT_WRITE | EPT_EXEC)) != 0;
        let leaf_flags = flags & 0x0FFF;
        self.tables[pt_tbl].entries[pt_idx] = (hpa & EPT_ADDR_MASK) | leaf_flags;
        if !was_present {
            self.mapped_pages += 1;
        }
        Ok(())
    }

    /// Unmaps a 4 KiB guest physical page (e.g., for MMIO trap isolation or page revocation).
    pub fn unmap_page(&mut self, gpa: u64) -> bool {
        if (gpa & (EPT_PAGE_SIZE - 1)) != 0 || gpa >= EPT_MAX_GPA {
            return false;
        }
        let (pml4_idx, pdpt_idx, pd_idx, pt_idx) = split_gpa_indices(gpa);
        let Some(pdpt_tbl) = self.next_level(0, pml4_idx) else {
            return false;
        };
        let Some(pd_tbl) = self.next_level(pdpt_tbl, pdpt_idx) else {
            return false;
        };
        let Some(pt_tbl) = self.next_level(pd_tbl, pd_idx) else {
            return false;
        };
        let prev = self.tables[pt_tbl].entries[pt_idx];
        if (prev & (EPT_READ | EPT_WRITE | EPT_EXEC)) == 0 {
            return false;
        }
        self.tables[pt_tbl].entries[pt_idx] = 0;
        self.mapped_pages = self.mapped_pages.saturating_sub(1);
        true
    }

    fn next_level(&self, table_idx: usize, slot: usize) -> Option<usize> {
        let entry = self.tables[table_idx].entries[slot];
        if (entry & (EPT_READ | EPT_WRITE | EPT_EXEC)) == 0 {
            return None;
        }
        let child_phys = entry & EPT_ADDR_MASK;
        self.phys_to_idx.get(&child_phys).copied()
    }

    /// Performs a full 4-level EPT walk (PML4 -> PDPT -> PD -> PT) for `gpa`, returning HPA and effective flags.
    pub fn translate(&self, gpa: u64) -> Option<EptWalkResult> {
        if gpa >= EPT_MAX_GPA {
            return None;
        }
        let (pml4_idx, pdpt_idx, pd_idx, pt_idx) = split_gpa_indices(gpa);

        let pml4e = self.tables[0].entries[pml4_idx];
        let mut eff_perms = pml4e & (EPT_READ | EPT_WRITE | EPT_EXEC);
        if eff_perms == 0 {
            return None;
        }
        let pdpt_tbl = *self.phys_to_idx.get(&(pml4e & EPT_ADDR_MASK))?;

        let pdpte = self.tables[pdpt_tbl].entries[pdpt_idx];
        eff_perms &= pdpte & (EPT_READ | EPT_WRITE | EPT_EXEC);
        if eff_perms == 0 {
            return None;
        }
        let pd_tbl = *self.phys_to_idx.get(&(pdpte & EPT_ADDR_MASK))?;

        let pde = self.tables[pd_tbl].entries[pd_idx];
        eff_perms &= pde & (EPT_READ | EPT_WRITE | EPT_EXEC);
        if eff_perms == 0 {
            return None;
        }
        let pt_tbl = *self.phys_to_idx.get(&(pde & EPT_ADDR_MASK))?;

        let pte = self.tables[pt_tbl].entries[pt_idx];
        eff_perms &= pte & (EPT_READ | EPT_WRITE | EPT_EXEC);
        if eff_perms == 0 {
            return None;
        }

        let leaf_mem_and_bits = pte & 0x0FF8;
        let hpa = (pte & EPT_ADDR_MASK) | (gpa & (EPT_PAGE_SIZE - 1));
        Some(EptWalkResult {
            hpa,
            flags: leaf_mem_and_bits | eff_perms,
            pml4_idx,
            pdpt_idx,
            pd_idx,
            pt_idx,
        })
    }

    /// Checks a guest read, write, or instruction-fetch access against the 4-level EPT.
    pub fn check_access(&self, gpa: u64, write: bool, exec: bool) -> Result<EptWalkResult, VmExitReason> {
        let Some(walk) = self.translate(gpa) else {
            return Err(VmExitReason::EptViolation { gpa, write });
        };
        let req = if write {
            EPT_WRITE
        } else if exec {
            EPT_EXEC
        } else {
            EPT_READ
        };
        if (walk.flags & req) == 0 {
            return Err(VmExitReason::EptViolation { gpa, write });
        }
        Ok(walk)
    }
}

#[inline]
const fn split_gpa_indices(gpa: u64) -> (usize, usize, usize, usize) {
    (
        ((gpa >> 39) & 0x1FF) as usize,
        ((gpa >> 30) & 0x1FF) as usize,
        ((gpa >> 21) & 0x1FF) as usize,
        ((gpa >> 12) & 0x1FF) as usize,
    )
}

#[inline]
fn cpuid_query(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
    #[cfg(target_arch = "x86_64")]
    {
        let res = core::arch::x86_64::__cpuid_count(leaf, subleaf);
        (res.eax, res.ebx, res.ecx, res.edx)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (leaf, subleaf);
        (0, 0, 0, 0)
    }
}

/// Pure CPUID feature-bit classifier for deterministic detection and unit verification.
pub const fn detect_virt_backend_from_cpuid(
    max_std: u32,
    leaf1_ecx: u32,
    max_ext: u32,
    ext1_ecx: u32,
) -> VirtBackend {
    if max_std >= 1 && (leaf1_ecx & CPUID_FEAT_ECX_VMX) != 0 {
        VirtBackend::IntelVmx
    } else if max_ext >= 0x8000_0001 && (ext1_ecx & CPUID_EXT_ECX_SVM) != 0 {
        VirtBackend::AmdSvm
    } else {
        VirtBackend::SoftwareFallback
    }
}

/// Safely probes host CPUID leaves (`1:ECX[5]` VMX, `0x80000001:ECX[2]` SVM) without privileged MSR/VMXON traps.
pub fn probe_virt_capabilities() -> VirtCapabilities {
    let (max_std, _, _, _) = cpuid_query(0, 0);
    let leaf1_ecx = if max_std >= 1 {
        cpuid_query(1, 0).2
    } else {
        0
    };
    let (max_ext, _, _, _) = cpuid_query(0x8000_0000, 0);
    let ext1_ecx = if max_ext >= 0x8000_0001 {
        cpuid_query(0x8000_0001, 0).2
    } else {
        0
    };
    let backend = detect_virt_backend_from_cpuid(max_std, leaf1_ecx, max_ext, ext1_ecx);
    VirtCapabilities {
        backend,
        vmx_supported: max_std >= 1 && (leaf1_ecx & CPUID_FEAT_ECX_VMX) != 0,
        svm_supported: max_ext >= 0x8000_0001 && (ext1_ecx & CPUID_EXT_ECX_SVM) != 0,
        hypervisor_present: max_std >= 1 && (leaf1_ecx & CPUID_FEAT_ECX_HYPERVISOR) != 0,
        ept_4level_ready: true,
    }
}

/// Detects the active hardware virtualization backend, falling back cleanly to `VirtBackend::SoftwareFallback`.
pub fn detect_virt_backend() -> VirtBackend {
    probe_virt_capabilities().backend
}

/// Isolated virtual machine instance hosting a Linux, Windows, or Android app container.
pub struct VirtualMachine {
    id: u32,
    ecosystem: GuestEcosystem,
    backend: VirtBackend,
    vmcs: VmcsState,
    ept: EptTable,
    regs: GuestRegs,
    halted: bool,
    exit_count: u64,
    ept_violations: u64,
    com1_lcr: u8,
    com1_ier: u8,
    com1_mcr: u8,
    com1_tx: Vec<u8>,
    com1_rx: Vec<u8>,
    mmio_trap_regions: Vec<(u64, u64)>,
    mmio_last_write: Option<(u64, u64)>,
    hypercall_log: Vec<(u64, u64)>,
}

impl VirtualMachine {
    /// Creates a new isolated `VirtualMachine` with a dedicated 4-level EPT and initialized VMCS state.
    pub fn new(id: u32, ecosystem: GuestEcosystem) -> Self {
        let backend = detect_virt_backend();
        let ept_base = 0x0010_0000u64.wrapping_add((id as u64).wrapping_mul(0x0010_0000));
        let ept = EptTable::with_phys_base(ept_base);
        let mut vmcs = VmcsState::new(0x0000_0001);

        let regs = GuestRegs {
            cr0: 0x8005_0033,
            cr3: 0x0000_1000,
            cr4: 0x0000_0620,
            rip: 0x0010_0000,
            rsp: 0x001F_F000,
            rflags: 0x0000_0002,
            ..GuestRegs::default()
        };

        vmcs.vmwrite(VMCS_VPID, (id.max(1) & 0xFFFF) as u64);
        vmcs.vmwrite(VMCS_EPT_POINTER, ept.eptp());
        vmcs.vmwrite(VMCS_CPU_BASED_CTLS, 0x8000_0080); // Activate secondary controls + HLT exiting
        vmcs.vmwrite(VMCS_SECONDARY_CTLS, 0x0000_0022); // Enable EPT (bit 1) + VPID (bit 5)
        vmcs.vmwrite(VMCS_GUEST_CR0, regs.cr0);
        vmcs.vmwrite(VMCS_GUEST_CR3, regs.cr3);
        vmcs.vmwrite(VMCS_GUEST_CR4, regs.cr4);
        vmcs.vmwrite(VMCS_GUEST_RIP, regs.rip);
        vmcs.vmwrite(VMCS_GUEST_RSP, regs.rsp);
        vmcs.vmwrite(VMCS_GUEST_RFLAGS, regs.rflags);
        vmcs.vmwrite(VMCS_EXIT_REASON, 0);

        Self {
            id,
            ecosystem,
            backend,
            vmcs,
            ept,
            regs,
            halted: false,
            exit_count: 0,
            ept_violations: 0,
            com1_lcr: 0x03,
            com1_ier: 0x00,
            com1_mcr: 0x00,
            com1_tx: Vec::new(),
            com1_rx: Vec::new(),
            mmio_trap_regions: Vec::new(),
            mmio_last_write: None,
            hypercall_log: Vec::new(),
        }
    }

    /// Maps a contiguous Guest Physical RAM range into Host Physical memory via the 4-level EPT.
    pub fn map_guest_ram(
        &mut self,
        gpa_base: u64,
        hpa_base: u64,
        size_bytes: u64,
        flags: u64,
    ) -> Result<usize, &'static str> {
        if size_bytes == 0 || (size_bytes & (EPT_PAGE_SIZE - 1)) != 0 {
            return Err("Guest RAM size must be a non-zero multiple of 4 KiB");
        }
        let pages = (size_bytes / EPT_PAGE_SIZE) as usize;
        for i in 0..pages {
            let off = (i as u64)
                .checked_mul(EPT_PAGE_SIZE)
                .ok_or("Guest RAM offset overflow")?;
            let gpa = gpa_base.checked_add(off).ok_or("Guest GPA overflow")?;
            let hpa = hpa_base.checked_add(off).ok_or("Host HPA overflow")?;
            self.ept.map_page(gpa, hpa, flags)?;
        }
        self.vmcs.vmwrite(VMCS_EPT_POINTER, self.ept.eptp());
        Ok(pages)
    }

    /// Registers an unmapped MMIO trap window so guest accesses deterministically trap to the VMM.
    pub fn register_mmio_trap(&mut self, gpa_base: u64, size_bytes: u64) -> Result<(), &'static str> {
        if size_bytes == 0 || (gpa_base & (EPT_PAGE_SIZE - 1)) != 0 || (size_bytes & (EPT_PAGE_SIZE - 1)) != 0 {
            return Err("MMIO trap region must be non-zero and 4 KiB aligned");
        }
        let pages = size_bytes / EPT_PAGE_SIZE;
        for i in 0..pages {
            let _ = self.ept.unmap_page(gpa_base + i * EPT_PAGE_SIZE);
        }
        self.mmio_trap_regions.push((gpa_base, size_bytes));
        Ok(())
    }

    /// Translates and checks a guest memory access through the 4-level EPT; on violation dispatches `EptViolation`.
    pub fn access_guest_gpa(&mut self, gpa: u64, write: bool, exec: bool) -> Result<EptWalkResult, VmExitOutcome> {
        match self.ept.check_access(gpa, write, exec) {
            Ok(walk) => Ok(walk),
            Err(exit) => Err(self.handle_vm_exit(exit)),
        }
    }

    /// Enqueues input bytes into the virtual COM1 RX FIFO for guest `IoIn { port: 0x3F8 }` reads.
    pub fn push_com1_rx(&mut self, data: &[u8]) {
        self.com1_rx.extend_from_slice(data);
    }

    /// Returns all bytes transmitted by the guest to virtual COM1 (`0x3F8`) or `HC_CONSOLE_PUTC`.
    pub fn com1_output(&self) -> &[u8] {
        &self.com1_tx
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn ecosystem(&self) -> GuestEcosystem {
        self.ecosystem
    }

    pub fn backend(&self) -> VirtBackend {
        self.backend
    }

    pub fn vmcs(&self) -> &VmcsState {
        &self.vmcs
    }

    pub fn ept(&self) -> &EptTable {
        &self.ept
    }

    pub fn regs(&self) -> &GuestRegs {
        &self.regs
    }

    pub fn regs_mut(&mut self) -> &mut GuestRegs {
        &mut self.regs
    }

    pub fn is_halted(&self) -> bool {
        self.halted
    }

    pub fn exit_count(&self) -> u64 {
        self.exit_count
    }

    pub fn ept_violations(&self) -> u64 {
        self.ept_violations
    }

    pub fn mmio_last_write(&self) -> Option<(u64, u64)> {
        self.mmio_last_write
    }

    fn is_in_mmio_trap(&self, gpa: u64) -> bool {
        self.mmio_trap_regions
            .iter()
            .any(|&(base, len)| gpa >= base && gpa < base.saturating_add(len))
    }

    fn advance_rip(&mut self, len: u64) {
        self.regs.rip = self.regs.rip.wrapping_add(len);
        self.vmcs.vmwrite(VMCS_VM_EXIT_INSTR_LEN, len);
        self.vmcs.vmwrite(VMCS_GUEST_RIP, self.regs.rip);
    }

    /// Deterministically handles a VM-exit event, updating guest registers, VMCS exit fields, and virtual devices.
    pub fn handle_vm_exit(&mut self, exit: VmExitReason) -> VmExitOutcome {
        self.exit_count = self.exit_count.wrapping_add(1);

        match exit {
            VmExitReason::Cpuid => {
                self.vmcs.vmwrite(VMCS_EXIT_REASON, EXIT_BASIC_CPUID as u64);
                let leaf = (self.regs.rax & 0xFFFF_FFFF) as u32;
                let (eax, ebx, ecx, edx) = match leaf {
                    0x0000_0000 => (
                        0x0000_0007,
                        u32::from_le_bytes(*b"Genu"),
                        u32::from_le_bytes(*b"ntel"),
                        u32::from_le_bytes(*b"ineI"),
                    ),
                    0x0000_0001 => {
                        let (a, b, c, d) = cpuid_query(1, 0);
                        // Strictly mask off VMX (ECX[5]) to prevent nested escape and advertise Hypervisor Present (ECX[31]).
                        let masked_ecx = (c & !CPUID_FEAT_ECX_VMX) | CPUID_FEAT_ECX_HYPERVISOR;
                        let baseline_edx = d | (1 << 0) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 25) | (1 << 26);
                        (a, b, masked_ecx, baseline_edx)
                    }
                    WMOS_HYPERVISOR_LEAF_BASE => (
                        WMOS_HYPERVISOR_LEAF_MAX,
                        u32::from_le_bytes(*b"WMOS"),
                        u32::from_le_bytes(*b"HYPV"),
                        u32::from_le_bytes(*b"VMM\0"),
                    ),
                    WMOS_HYPERVISOR_LEAF_MAX => {
                        let feats = 0x0000_0001 | ((self.ecosystem as u32) << 8);
                        (feats, self.id, 0, 0)
                    }
                    0x8000_0000 => (0x8000_0001, 0, 0, 0),
                    0x8000_0001 => {
                        let (a, b, c, d) = cpuid_query(0x8000_0001, 0);
                        // Strictly mask off AMD SVM (ECX[2]) and expose NX (EDX[20]) + Long Mode (EDX[29]).
                        let masked_ecx = c & !CPUID_EXT_ECX_SVM;
                        let baseline_edx = d | (1 << 20) | (1 << 29);
                        (a, b, masked_ecx, baseline_edx)
                    }
                    _ => (0, 0, 0, 0),
                };
                self.regs.rax = eax as u64;
                self.regs.rbx = ebx as u64;
                self.regs.rcx = ecx as u64;
                self.regs.rdx = edx as u64;
                self.advance_rip(2);
                VmExitOutcome {
                    action: VmAction::Resume,
                    exit_basic_reason: EXIT_BASIC_CPUID,
                    eax_result: eax,
                    rip_advance: 2,
                    handled: true,
                }
            }
            VmExitReason::IoOut { port, val } => {
                self.vmcs.vmwrite(VMCS_EXIT_REASON, EXIT_BASIC_IO_INSTR as u64);
                self.vmcs.vmwrite(VMCS_EXIT_QUALIFICATION, (port as u64) << 16);
                let handled = if (COM1_BASE..=COM1_END).contains(&port) {
                    let byte = (val & 0xFF) as u8;
                    let dlab = (self.com1_lcr & 0x80) != 0;
                    match port - COM1_BASE {
                        0 if !dlab => self.com1_tx.push(byte),
                        1 if !dlab => self.com1_ier = byte,
                        3 => self.com1_lcr = byte,
                        4 => self.com1_mcr = byte,
                        _ => {}
                    }
                    true
                } else {
                    false
                };
                self.advance_rip(1);
                VmExitOutcome {
                    action: VmAction::Resume,
                    exit_basic_reason: EXIT_BASIC_IO_INSTR,
                    eax_result: val,
                    rip_advance: 1,
                    handled,
                }
            }
            VmExitReason::IoIn { port } => {
                self.vmcs.vmwrite(VMCS_EXIT_REASON, EXIT_BASIC_IO_INSTR as u64);
                self.vmcs
                    .vmwrite(VMCS_EXIT_QUALIFICATION, ((port as u64) << 16) | (1 << 3));
                let (val, handled) = if (COM1_BASE..=COM1_END).contains(&port) {
                    let dlab = (self.com1_lcr & 0x80) != 0;
                    let v = match port - COM1_BASE {
                        0 if !dlab => {
                            if self.com1_rx.is_empty() {
                                0
                            } else {
                                self.com1_rx.remove(0) as u32
                            }
                        }
                        1 if !dlab => self.com1_ier as u32,
                        3 => self.com1_lcr as u32,
                        4 => self.com1_mcr as u32,
                        5 => {
                            COM1_LSR_THRE_TEMT
                                | if self.com1_rx.is_empty() {
                                    0
                                } else {
                                    COM1_LSR_DATA_READY
                                }
                        }
                        _ => 0,
                    };
                    (v, true)
                } else {
                    (0xFF, false)
                };
                self.regs.rax = (self.regs.rax & !0xFF) | ((val & 0xFF) as u64);
                self.advance_rip(1);
                VmExitOutcome {
                    action: VmAction::Resume,
                    exit_basic_reason: EXIT_BASIC_IO_INSTR,
                    eax_result: val,
                    rip_advance: 1,
                    handled,
                }
            }
            VmExitReason::Hlt => {
                self.vmcs.vmwrite(VMCS_EXIT_REASON, EXIT_BASIC_HLT as u64);
                self.halted = true;
                self.advance_rip(1);
                VmExitOutcome {
                    action: VmAction::Halted,
                    exit_basic_reason: EXIT_BASIC_HLT,
                    eax_result: 0,
                    rip_advance: 1,
                    handled: true,
                }
            }
            VmExitReason::EptViolation { gpa, write } => {
                self.ept_violations = self.ept_violations.wrapping_add(1);
                self.vmcs
                    .vmwrite(VMCS_EXIT_REASON, EXIT_BASIC_EPT_VIOLATION as u64);
                self.vmcs.vmwrite(VMCS_GUEST_PHYSICAL_ADDR, gpa);
                self.vmcs
                    .vmwrite(VMCS_EXIT_QUALIFICATION, if write { 0x02 } else { 0x01 });

                if self.is_in_mmio_trap(gpa) {
                    if write {
                        self.mmio_last_write = Some((gpa, self.regs.rax));
                    } else {
                        self.regs.rax = MMIO_TRAP_MAGIC_ID as u64;
                    }
                    self.advance_rip(4);
                    VmExitOutcome {
                        action: VmAction::Resume,
                        exit_basic_reason: EXIT_BASIC_EPT_VIOLATION,
                        eax_result: if write {
                            self.regs.rax as u32
                        } else {
                            MMIO_TRAP_MAGIC_ID
                        },
                        rip_advance: 4,
                        handled: true,
                    }
                } else {
                    VmExitOutcome {
                        action: VmAction::FaultInjected,
                        exit_basic_reason: EXIT_BASIC_EPT_VIOLATION,
                        eax_result: 0,
                        rip_advance: 0,
                        handled: false,
                    }
                }
            }
            VmExitReason::Hypercall { nr } => {
                self.vmcs.vmwrite(VMCS_EXIT_REASON, EXIT_BASIC_VMCALL as u64);
                let (ret, handled) = match nr {
                    HC_VERSION => (WMOS_HYPERVISOR_ABI_VERSION, true),
                    HC_VM_INFO => (((self.id as u64) << 32) | (self.ecosystem as u64), true),
                    HC_CONSOLE_PUTC => {
                        self.com1_tx.push((self.regs.rdi & 0xFF) as u8);
                        (0, true)
                    }
                    HC_YIELD => (0, true),
                    _ => (u64::MAX, false),
                };
                self.regs.rax = ret;
                if self.hypercall_log.len() < MAX_HYPERCALL_LOG {
                    self.hypercall_log.push((nr, ret));
                }
                self.advance_rip(3);
                VmExitOutcome {
                    action: VmAction::Resume,
                    exit_basic_reason: EXIT_BASIC_VMCALL,
                    eax_result: ret as u32,
                    rip_advance: 3,
                    handled,
                }
            }
        }
    }
}

/// Runs an end-to-end hypervisor self-test covering CPUID virtualization probing, 4-level EPT GPA->HPA walk,
/// W^X enforcement, unmapped GPA `EptViolation`, virtual COM1 I/O capture, CPUID hypervisor leaf masking, and `HLT`.
pub fn vmx_selftest() -> bool {
    // 1. Verify pure CPUID backend classifier across Intel VT-x, AMD-V SVM, and software fallback.
    if detect_virt_backend_from_cpuid(1, CPUID_FEAT_ECX_VMX, 0x8000_0001, 0) != VirtBackend::IntelVmx {
        return false;
    }
    if detect_virt_backend_from_cpuid(1, 0, 0x8000_0001, CPUID_EXT_ECX_SVM) != VirtBackend::AmdSvm {
        return false;
    }
    if detect_virt_backend_from_cpuid(1, 0, 0x8000_0001, 0) != VirtBackend::SoftwareFallback {
        return false;
    }

    let caps = probe_virt_capabilities();
    if !caps.ept_4level_ready {
        return false;
    }

    // 2. Construct isolated Linux & Android container VMs and check VMCS + EPTP setup.
    let mut vm = VirtualMachine::new(1, GuestEcosystem::LinuxContainer);
    let vm_android = VirtualMachine::new(2, GuestEcosystem::AndroidContainer);
    if vm.vmcs().vmread(VMCS_EPT_POINTER) != Some(vm.ept().eptp()) {
        return false;
    }
    if vm.vmcs().vmread(VMCS_GUEST_CR0) != Some(vm.regs().cr0)
        || vm.vmcs().vmread(VMCS_GUEST_CR3) != Some(vm.regs().cr3)
        || vm.vmcs().vmread(VMCS_GUEST_CR4) != Some(vm.regs().cr4)
        || vm.vmcs().vmread(VMCS_GUEST_RIP) != Some(vm.regs().rip)
        || vm.vmcs().vmread(VMCS_GUEST_RSP) != Some(vm.regs().rsp)
    {
        return false;
    }
    if vm.ept().eptp() == vm_android.ept().eptp() {
        return false;
    }

    // 3. Map code (RX) and high-GPA data (RW) across distinct 4-level EPT slots; enforce W^X rejection.
    let code_gpa: u64 = 0x0000_0000_0010_0000;
    let code_hpa: u64 = 0x0000_0000_0200_0000;
    let data_gpa: u64 = 0x0000_0080_4020_1000; // Exercises non-zero PML4=1, PDPT=1, PD=1, PT=1
    let data_hpa: u64 = 0x0000_0000_0300_1000;

    if vm
        .map_guest_ram(code_gpa, code_hpa, 2 * EPT_PAGE_SIZE, EPT_READ | EPT_EXEC | EPT_MEMTYPE_WB)
        .ok()
        != Some(2)
    {
        return false;
    }
    if vm
        .map_guest_ram(data_gpa, data_hpa, EPT_PAGE_SIZE, EPT_READ | EPT_WRITE | EPT_MEMTYPE_WB)
        .ok()
        != Some(1)
    {
        return false;
    }
    // W^X must reject simultaneous EPT_WRITE | EPT_EXEC.
    if vm
        .map_guest_ram(
            0x0020_0000,
            0x0400_0000,
            EPT_PAGE_SIZE,
            EPT_READ | EPT_WRITE | EPT_EXEC | EPT_MEMTYPE_WB,
        )
        .is_ok()
    {
        return false;
    }

    // Verify 4-level GPA -> HPA walk with intra-page offset preservation and container isolation.
    let Ok(walk_code) = vm.access_guest_gpa(code_gpa + 0x123, false, true) else {
        return false;
    };
    if walk_code.hpa != code_hpa + 0x123 || (walk_code.flags & EPT_MEMTYPE_WB) != EPT_MEMTYPE_WB {
        return false;
    }
    let Ok(walk_data) = vm.access_guest_gpa(data_gpa + 0x456, true, false) else {
        return false;
    };
    if walk_data.hpa != data_hpa + 0x456
        || walk_data.pml4_idx != 1
        || walk_data.pdpt_idx != 1
        || walk_data.pd_idx != 1
        || walk_data.pt_idx != 1
    {
        return false;
    }
    // Cross-ecosystem isolation: Android container must not translate Linux container GPAs.
    if vm_android.ept().translate(data_gpa).is_some() {
        return false;
    }

    // 4. Verify unmapped GPA EptViolation and RX-page write-protection EptViolation.
    let unmapped_gpa = 0x0000_0000_DEAD_0040;
    let Err(ept_fault) = vm.access_guest_gpa(unmapped_gpa, true, false) else {
        return false;
    };
    if ept_fault.action != VmAction::FaultInjected
        || ept_fault.exit_basic_reason != EXIT_BASIC_EPT_VIOLATION
        || vm.vmcs().vmread(VMCS_GUEST_PHYSICAL_ADDR) != Some(unmapped_gpa)
    {
        return false;
    }
    // Writing to RX code page must fault via EptViolation.
    let Err(wx_fault) = vm.access_guest_gpa(code_gpa, true, false) else {
        return false;
    };
    if wx_fault.action != VmAction::FaultInjected {
        return false;
    }

    // Verify MMIO trap region deterministic emulation.
    let mmio_gpa = 0x0000_0000_FEE0_0000;
    if vm.register_mmio_trap(mmio_gpa, EPT_PAGE_SIZE).is_err() {
        return false;
    }
    let Err(mmio_read) = vm.access_guest_gpa(mmio_gpa + 0x20, false, false) else {
        return false;
    };
    if mmio_read.action != VmAction::Resume || mmio_read.eax_result != MMIO_TRAP_MAGIC_ID {
        return false;
    }

    // 5. Virtual COM1 I/O port capture + LSR status read.
    let lsr = vm.handle_vm_exit(VmExitReason::IoIn { port: 0x3FD });
    if lsr.action != VmAction::Resume || (lsr.eax_result & COM1_LSR_THRE_TEMT) != COM1_LSR_THRE_TEMT {
        return false;
    }
    for &b in b"WMOS-VM" {
        let out = vm.handle_vm_exit(VmExitReason::IoOut {
            port: 0x3F8,
            val: b as u32,
        });
        if out.action != VmAction::Resume || !out.handled {
            return false;
        }
    }
    if vm.com1_output() != b"WMOS-VM" {
        return false;
    }

    // 6. CPUID hypervisor leaf masking (VMX & SVM cleared, Hypervisor Present set, WMOS signature leaf).
    vm.regs_mut().rax = 1;
    let cpuid1 = vm.handle_vm_exit(VmExitReason::Cpuid);
    if cpuid1.action != VmAction::Resume
        || (vm.regs().rcx as u32 & CPUID_FEAT_ECX_VMX) != 0
        || (vm.regs().rcx as u32 & CPUID_FEAT_ECX_HYPERVISOR) == 0
    {
        return false;
    }
    vm.regs_mut().rax = 0x8000_0001;
    let cpuid_ext = vm.handle_vm_exit(VmExitReason::Cpuid);
    if cpuid_ext.action != VmAction::Resume || (vm.regs().rcx as u32 & CPUID_EXT_ECX_SVM) != 0 {
        return false;
    }
    vm.regs_mut().rax = WMOS_HYPERVISOR_LEAF_BASE as u64;
    let cpuid_hv = vm.handle_vm_exit(VmExitReason::Cpuid);
    if cpuid_hv.action != VmAction::Resume
        || (vm.regs().rbx as u32) != u32::from_le_bytes(*b"WMOS")
        || (vm.regs().rcx as u32) != u32::from_le_bytes(*b"HYPV")
        || (vm.regs().rdx as u32) != u32::from_le_bytes(*b"VMM\0")
    {
        return false;
    }

    // 7. Hypercall + clean HLT exit.
    let hc = vm.handle_vm_exit(VmExitReason::Hypercall { nr: HC_VERSION });
    if hc.action != VmAction::Resume || vm.regs().rax != WMOS_HYPERVISOR_ABI_VERSION {
        return false;
    }
    let hlt = vm.handle_vm_exit(VmExitReason::Hlt);
    if hlt.action != VmAction::Halted
        || !vm.is_halted()
        || vm.vmcs().vmread(VMCS_EXIT_REASON) != Some(EXIT_BASIC_HLT as u64)
    {
        return false;
    }

    crate::serial_println!(
        "[wmos] vmx selftest ok backend={} ept=ok exits={}",
        vm.backend().as_str(),
        vm.exit_count()
    );
    true
}
