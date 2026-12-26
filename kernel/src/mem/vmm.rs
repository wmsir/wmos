use core::arch::asm;
use core::ptr::{copy_nonoverlapping, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::cpu;
use crate::mem::pmm;

pub const PRESENT: u64 = 1 << 0;
pub const WRITABLE: u64 = 1 << 1;
pub const USER_ACCESSIBLE: u64 = 1 << 2;
pub const WRITE_THROUGH: u64 = 1 << 3;
pub const CACHE_DISABLE: u64 = 1 << 4;
/// OS-available x86_64 PTE bit 9 marking a Copy-on-Write shared user leaf page.
pub const PTE_COW: u64 = 1 << 9;
#[allow(dead_code)]
pub const NO_EXECUTE: u64 = 1 << 63;

/// Page-Directory / PDPT HugePage bit (`PS = 1`, bit 7).
#[allow(dead_code)]
pub const HUGE_PAGE: u64 = 1 << 7;
/// Size in bytes of an x86_64 Page-Directory 2 MiB HugePage (`512` x 4 KiB).
#[allow(dead_code)]
pub const HUGE_PAGE_2M_SIZE: u64 = 2 * 1024 * 1024;
/// Architectural MSR number for `IA32_PAT` (Page Attribute Table).
pub const IA32_PAT_MSR: u32 = 0x0000_0277;
/// `IA32_PAT` memory-type encoding: Write-Back (`WB`).
#[allow(dead_code)]
pub const PAT_TYPE_WB: u8 = 0x06;
/// `IA32_PAT` memory-type encoding: Write-Through (`WT`).
#[allow(dead_code)]
pub const PAT_TYPE_WT: u8 = 0x04;
/// `IA32_PAT` memory-type encoding: Uncached-Minus (`UC-`).
#[allow(dead_code)]
pub const PAT_TYPE_UC_MINUS: u8 = 0x07;
/// `IA32_PAT` memory-type encoding: Uncacheable (`UC`).
#[allow(dead_code)]
pub const PAT_TYPE_UC: u8 = 0x00;
/// `IA32_PAT` memory-type encoding: Write-Combining (`WC`).
pub const PAT_TYPE_WC: u8 = 0x01;
/// 4 KiB leaf PTE PAT bit (bit 7; combined with `PCD=0, PWT=0` selects slot `PA4`).
pub const PTE_PAT_4K: u64 = 1 << 7;
/// 2 MiB leaf PDE (and 1 GiB leaf PDPTE) PAT bit (bit 12; `PS` occupies bit 7).
pub const PDE_PAT_2M: u64 = 1 << 12;

const ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const HUGE_2M_ADDR_MASK: u64 = 0x000F_FFFF_FFE0_0000;
const PAGE_SIZE: u64 = 4096;

static HHDM_OFFSET: AtomicU64 = AtomicU64::new(0);
static COW_FAULTS: AtomicU64 = AtomicU64::new(0);
static PAT_WC_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Sets `IA32_PAT` slot `PA4` (bits `32..40`, selected by `PAT=1, PCD=0, PWT=0`) to
/// [`PAT_TYPE_WC`] (`0x01`) while preserving slots `PA0..PA3` and `PA5..PA7`.
#[inline]
pub const fn patch_pat_msr_slot4_wc(current: u64) -> u64 {
    (current & !(0xFFu64 << 32)) | ((PAT_TYPE_WC as u64) << 32)
}

#[inline]
fn cpuid_pat_supported() -> bool {
    let max_std: u32;
    unsafe {
        asm!(
            "push rbx",
            "cpuid",
            "pop rbx",
            inout("eax") 0u32 => max_std,
            inout("ecx") 0u32 => _,
            lateout("edx") _,
            options(preserves_flags)
        );
    }
    if max_std < 1 {
        return false;
    }
    let edx: u32;
    unsafe {
        asm!(
            "push rbx",
            "cpuid",
            "pop rbx",
            inout("eax") 1u32 => _,
            inout("ecx") 0u32 => _,
            lateout("edx") edx,
            options(preserves_flags)
        );
    }
    (edx & (1 << 16)) != 0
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

/// Programs `IA32_PAT` slot `PA4` (`PAT=1, PCD=0, PWT=0`) to Write-Combining (`WC`) when
/// supported by `CPUID.1:EDX[16]`. Safe to call repeatedly.
pub fn init_pat_write_combining() -> bool {
    if !cpuid_pat_supported() {
        PAT_WC_ACTIVE.store(false, Ordering::Release);
        return false;
    }
    let current = unsafe { rdmsr(IA32_PAT_MSR) };
    let patched = patch_pat_msr_slot4_wc(current);
    if patched != current {
        unsafe {
            wrmsr(IA32_PAT_MSR, patched);
            asm!("mfence", options(nostack, preserves_flags));
            write_cr3(kernel_cr3());
        }
    }
    let verify = unsafe { rdmsr(IA32_PAT_MSR) };
    let ok = ((verify >> 32) & 0xFF) == (PAT_TYPE_WC as u64);
    PAT_WC_ACTIVE.store(ok, Ordering::Release);
    ok
}

/// Returns `true` when `IA32_PAT` slot `PA4` is active as Write-Combining (`WC`).
#[inline]
pub fn pat_wc_active() -> bool {
    PAT_WC_ACTIVE.load(Ordering::Acquire)
}

/// Returns the 4 KiB PTE PAT flag selecting slot `PA4` (`PAT=1, PCD=0, PWT=0`).
/// Callers updating existing entries should clear [`WRITE_THROUGH`] and [`CACHE_DISABLE`].
#[allow(dead_code)]
#[inline]
pub const fn pat_wc_pte_flags() -> u64 {
    PTE_PAT_4K
}

/// Initializes the virtual memory manager with Limine's HHDM offset, activates `4..256 GiB` PMM
/// zones, and programs `IA32_PAT` slot `PA4` for Write-Combining (`WC`) when supported.
pub fn init(hhdm_offset: u64) {
    HHDM_OFFSET.store(hhdm_offset, Ordering::Release);
    let _ = pmm::activate_high_zones(hhdm_offset);
    let _ = init_pat_write_combining();
}

/// Returns the total number of Copy-on-Write page faults resolved since boot.
#[allow(dead_code)]
#[inline]
pub fn cow_fault_count() -> u64 {
    COW_FAULTS.load(Ordering::Acquire)
}

/// Returns the active Limine Higher-Half Direct Map physical-to-virtual offset.
#[inline]
pub fn hhdm_offset() -> u64 {
    HHDM_OFFSET.load(Ordering::Acquire)
}

/// Returns the physical address of the active kernel PML4 page table.
#[inline]
pub fn kernel_cr3() -> u64 {
    cpu::read_cr3() & ADDR_MASK
}

/// Loads a new PML4 physical base address into CR3.
///
/// # Safety
/// The caller must ensure `pml4_phys` points to a valid 4-level page table mapping the kernel.
#[allow(dead_code)]
#[inline]
pub unsafe fn write_cr3(pml4_phys: u64) {
    unsafe {
        asm!("mov cr3, {}", in(reg) (pml4_phys & ADDR_MASK), options(nostack, preserves_flags));
    }
}

#[inline]
unsafe fn table_mut<'a>(phys: u64) -> &'a mut [u64; 512] {
    let virt = (phys + hhdm_offset()) as *mut [u64; 512];
    unsafe { &mut *virt }
}

#[inline]
unsafe fn table_ref<'a>(phys: u64) -> &'a [u64; 512] {
    let virt = (phys + hhdm_offset()) as *const [u64; 512];
    unsafe { &*virt }
}

#[inline]
const fn indices(virt: u64) -> [usize; 4] {
    [
        ((virt >> 39) & 0x1FF) as usize,
        ((virt >> 30) & 0x1FF) as usize,
        ((virt >> 21) & 0x1FF) as usize,
        ((virt >> 12) & 0x1FF) as usize,
    ]
}

unsafe fn next_table_or_alloc(table: &mut [u64; 512], idx: usize) -> Result<u64, &'static str> {
    let entry = table[idx];
    if (entry & PRESENT) != 0 {
        if (entry & HUGE_PAGE) != 0 {
            return Err("Encountered huge page while walking page tables");
        }
        return Ok(entry & ADDR_MASK);
    }

    let frame = pmm::alloc_frame().ok_or("Out of physical frames for page table")?;
    let child = unsafe { table_mut(frame) };
    child.fill(0);
    table[idx] = frame | PRESENT | WRITABLE;
    Ok(frame)
}

/// Isolated per-process 4-level page table space sharing the kernel higher half (`256..512`).
pub struct UserAddressSpace {
    pml4_phys: u64,
}

impl UserAddressSpace {
    /// Allocates a new PML4 copying the kernel upper-half entries and zeroing the lower half.
    pub fn create_user_space() -> Result<Self, &'static str> {
        let pml4_phys = pmm::alloc_frame().ok_or("Out of physical frames for user PML4")?;
        let k_cr3 = kernel_cr3();

        unsafe {
            let k_pml4 = table_ref(k_cr3);
            let u_pml4 = table_mut(pml4_phys);
            for i in 0..256 {
                u_pml4[i] = 0;
            }
            for i in 256..512 {
                u_pml4[i] = k_pml4[i];
            }
        }

        Ok(Self { pml4_phys })
    }

    /// Returns the physical address of this user address space's PML4 table.
    #[inline]
    pub fn pml4_phys(&self) -> u64 {
        self.pml4_phys
    }

    unsafe fn next_user_table_or_alloc(
        table_phys: u64,
        idx: usize,
    ) -> Result<u64, &'static str> {
        let table = unsafe { table_mut(table_phys) };
        let entry = table[idx];
        if (entry & PRESENT) != 0 {
            if (entry & HUGE_PAGE) != 0 {
                return Err("Encountered huge page in user address space");
            }
            return Ok(entry & ADDR_MASK);
        }

        let frame = pmm::alloc_frame().ok_or("Out of physical frames for user page table")?;
        let child = unsafe { table_mut(frame) };
        child.fill(0);
        table[idx] = frame | PRESENT | WRITABLE | USER_ACCESSIBLE;
        Ok(frame)
    }

    /// Maps a 4 KiB user virtual page `virt` to physical frame `phys` with explicit W^X permissions.
    pub fn map_user_page_perms(
        &mut self,
        virt: u64,
        phys: u64,
        writable: bool,
        executable: bool,
    ) -> Result<(), &'static str> {
        if (virt & (PAGE_SIZE - 1)) != 0 || (phys & (PAGE_SIZE - 1)) != 0 {
            return Err("User virtual or physical address is not 4 KiB aligned");
        }
        if virt >= 0x0000_8000_0000_0000 {
            return Err("User page address outside canonical lower half");
        }

        let [i4, i3, i2, i1] = indices(virt);
        unsafe {
            let pdpt_phys = Self::next_user_table_or_alloc(self.pml4_phys, i4)?;
            let pd_phys = Self::next_user_table_or_alloc(pdpt_phys, i3)?;
            let pt_phys = Self::next_user_table_or_alloc(pd_phys, i2)?;
            let pt = table_mut(pt_phys);

            if (pt[i1] & PRESENT) != 0 {
                return Err("User virtual page already mapped");
            }

            let mut leaf_flags = PRESENT | USER_ACCESSIBLE;
            if writable {
                leaf_flags |= WRITABLE;
            }
            if !executable && cpu::nx_enabled() {
                leaf_flags |= NO_EXECUTE;
            }
            pt[i1] = (phys & ADDR_MASK) | leaf_flags;
        }

        cpu::invlpg(virt);
        Ok(())
    }

    /// Maps a 4 KiB user virtual page `virt` to physical frame `phys` (non-executable by default).
    #[allow(dead_code)]
    pub fn map_user_page(
        &mut self,
        virt: u64,
        phys: u64,
        writable: bool,
    ) -> Result<(), &'static str> {
        self.map_user_page_perms(virt, phys, writable, false)
    }

    /// Returns the physical frame mapped at `virt`, or allocates and maps a zeroed user frame with explicit W^X flags.
    pub fn ensure_user_page_perms(
        &mut self,
        virt: u64,
        writable: bool,
        executable: bool,
    ) -> Result<u64, &'static str> {
        let page_virt = virt & !(PAGE_SIZE - 1);
        let [i4, i3, i2, i1] = indices(page_virt);

        let existing = unsafe {
            let pml4 = table_ref(self.pml4_phys);
            let e4 = pml4[i4];
            if (e4 & PRESENT) != 0 && (e4 & HUGE_PAGE) == 0 {
                let pdpt = table_ref(e4 & ADDR_MASK);
                let e3 = pdpt[i3];
                if (e3 & PRESENT) != 0 && (e3 & HUGE_PAGE) == 0 {
                    let pd = table_ref(e3 & ADDR_MASK);
                    let e2 = pd[i2];
                    if (e2 & PRESENT) != 0 && (e2 & HUGE_PAGE) == 0 {
                        let pt_phys = e2 & ADDR_MASK;
                        let e1 = table_ref(pt_phys)[i1];
                        if (e1 & PRESENT) != 0 {
                            Some((pt_phys, e1))
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        };

        if let Some((pt_phys, e1)) = existing {
            if writable && ((e1 & PTE_COW) != 0 || pmm::ref_count(e1 & ADDR_MASK) > 1) {
                if (e1 & PTE_COW) == 0 {
                    unsafe {
                        table_mut(pt_phys)[i1] = (e1 & !WRITABLE) | PTE_COW;
                    }
                }
                if !self.handle_cow_fault(page_virt) {
                    if (e1 & PTE_COW) == 0 {
                        unsafe {
                            table_mut(pt_phys)[i1] = e1;
                        }
                    }
                    return Err("Out of physical frames resolving CoW page");
                }
                unsafe {
                    let pt = table_mut(pt_phys);
                    let resolved = pt[i1];
                    let mut updated = resolved;
                    if executable {
                        updated &= !NO_EXECUTE;
                    }
                    if updated != resolved {
                        pt[i1] = updated;
                        cpu::invlpg(page_virt);
                    }
                    return Ok(resolved & ADDR_MASK);
                }
            }

            unsafe {
                let pt = table_mut(pt_phys);
                let mut updated = e1;
                if writable {
                    updated |= WRITABLE;
                }
                if executable {
                    updated &= !NO_EXECUTE;
                }
                if updated != e1 {
                    pt[i1] = updated;
                    cpu::invlpg(page_virt);
                }
                return Ok(e1 & ADDR_MASK);
            }
        }

        let phys = pmm::alloc_frame().ok_or("Out of physical frames for user page")?;
        unsafe {
            core::ptr::write_bytes((phys + hhdm_offset()) as *mut u8, 0, PAGE_SIZE as usize);
        }
        if let Err(e) = self.map_user_page_perms(page_virt, phys, writable, executable) {
            pmm::free_frame(phys);
            return Err(e);
        }
        Ok(phys)
    }

    /// Returns the physical frame mapped at `virt`, or allocates and maps a zeroed non-executable user frame.
    pub fn ensure_user_page(&mut self, virt: u64, writable: bool) -> Result<u64, &'static str> {
        self.ensure_user_page_perms(virt, writable, false)
    }

    /// Updates W^X PTE flags (`WRITABLE` / `NO_EXECUTE`) on an existing user page (for `SYS_MPROTECT`).
    pub fn protect_user_page(&mut self, virt: u64, writable: bool, executable: bool) -> bool {
        let page_virt = virt & !(PAGE_SIZE - 1);
        if page_virt >= 0x0000_8000_0000_0000 {
            return false;
        }
        let [i4, i3, i2, i1] = indices(page_virt);
        unsafe {
            let pml4 = table_ref(self.pml4_phys);
            let e4 = pml4[i4];
            if (e4 & PRESENT) == 0 || (e4 & HUGE_PAGE) != 0 {
                return false;
            }
            let pdpt = table_ref(e4 & ADDR_MASK);
            let e3 = pdpt[i3];
            if (e3 & PRESENT) == 0 || (e3 & HUGE_PAGE) != 0 {
                return false;
            }
            let pd = table_ref(e3 & ADDR_MASK);
            let e2 = pd[i2];
            if (e2 & PRESENT) == 0 || (e2 & HUGE_PAGE) != 0 {
                return false;
            }
            let pt = table_mut(e2 & ADDR_MASK);
            let e1 = pt[i1];
            if (e1 & PRESENT) == 0 {
                return false;
            }
            let phys = e1 & ADDR_MASK;
            let mut next = e1 & !(WRITABLE | PTE_COW | NO_EXECUTE);
            if writable {
                if pmm::ref_count(phys) > 1 {
                    next |= PTE_COW;
                } else {
                    next |= WRITABLE;
                }
            }
            if !executable && cpu::nx_enabled() {
                next |= NO_EXECUTE;
            }
            pt[i1] = next;
            cpu::invlpg(page_virt);
            true
        }
    }

    /// Unmaps a 4 KiB user virtual page and decrements its physical frame reference count.
    pub fn unmap_user_page(&mut self, virt: u64) -> bool {
        let page_virt = virt & !(PAGE_SIZE - 1);
        if page_virt >= 0x0000_8000_0000_0000 {
            return false;
        }
        let [i4, i3, i2, i1] = indices(page_virt);
        unsafe {
            let pml4 = table_ref(self.pml4_phys);
            let e4 = pml4[i4];
            if (e4 & PRESENT) == 0 || (e4 & HUGE_PAGE) != 0 {
                return false;
            }
            let pdpt = table_ref(e4 & ADDR_MASK);
            let e3 = pdpt[i3];
            if (e3 & PRESENT) == 0 || (e3 & HUGE_PAGE) != 0 {
                return false;
            }
            let pd = table_ref(e3 & ADDR_MASK);
            let e2 = pd[i2];
            if (e2 & PRESENT) == 0 || (e2 & HUGE_PAGE) != 0 {
                return false;
            }
            let pt = table_mut(e2 & ADDR_MASK);
            let e1 = pt[i1];
            if (e1 & PRESENT) == 0 {
                return false;
            }
            pt[i1] = 0;
            cpu::invlpg(page_virt);
            pmm::dec_ref(e1 & ADDR_MASK);
            true
        }
    }

    /// Clones this user address space using Copy-on-Write semantics for `fork()`.
    ///
    /// Copies kernel upper-half PML4 entries (`256..512`), deep-copies user page-table
    /// levels (PDPT/PD/PT), clears [`WRITABLE`] and sets [`PTE_COW`] on every writable
    /// user leaf page in both parent and child, increments PMM reference counts on all
    /// shared leaf frames, and flushes the parent's TLB when active.
    #[allow(dead_code)]
    pub fn clone_cow(&mut self) -> Option<UserAddressSpace> {
        let child = UserAddressSpace::create_user_space().ok()?;
        let mut ok = true;

        unsafe {
            let p_pml4 = table_ref(self.pml4_phys);
            let c_pml4 = table_mut(child.pml4_phys);

            'outer: for i4 in 0..256 {
                let e4 = p_pml4[i4];
                if (e4 & PRESENT) == 0 || (e4 & HUGE_PAGE) != 0 {
                    continue;
                }
                let Some(c_pdpt_phys) = pmm::alloc_frame() else {
                    ok = false;
                    break 'outer;
                };
                table_mut(c_pdpt_phys).fill(0);
                c_pml4[i4] = c_pdpt_phys | (e4 & !ADDR_MASK);

                let p_pdpt = table_ref(e4 & ADDR_MASK);
                let c_pdpt = table_mut(c_pdpt_phys);

                for i3 in 0..512 {
                    let e3 = p_pdpt[i3];
                    if (e3 & PRESENT) == 0 || (e3 & HUGE_PAGE) != 0 {
                        continue;
                    }
                    let Some(c_pd_phys) = pmm::alloc_frame() else {
                        ok = false;
                        break 'outer;
                    };
                    table_mut(c_pd_phys).fill(0);
                    c_pdpt[i3] = c_pd_phys | (e3 & !ADDR_MASK);

                    let p_pd = table_ref(e3 & ADDR_MASK);
                    let c_pd = table_mut(c_pd_phys);

                    for i2 in 0..512 {
                        let e2 = p_pd[i2];
                        if (e2 & PRESENT) == 0 || (e2 & HUGE_PAGE) != 0 {
                            continue;
                        }
                        let Some(c_pt_phys) = pmm::alloc_frame() else {
                            ok = false;
                            break 'outer;
                        };
                        table_mut(c_pt_phys).fill(0);
                        c_pd[i2] = c_pt_phys | (e2 & !ADDR_MASK);

                        let p_pt = table_mut(e2 & ADDR_MASK);
                        let c_pt = table_mut(c_pt_phys);

                        for i1 in 0..512 {
                            let e1 = p_pt[i1];
                            if (e1 & PRESENT) == 0 {
                                continue;
                            }
                            let phys = e1 & ADDR_MASK;
                            if pmm::ref_count(phys) == u16::MAX {
                                ok = false;
                                break 'outer;
                            }
                            let shared_e1 = if (e1 & WRITABLE) != 0 {
                                (e1 & !WRITABLE) | PTE_COW
                            } else {
                                e1
                            };
                            if shared_e1 != e1 {
                                p_pt[i1] = shared_e1;
                            }
                            c_pt[i1] = shared_e1;
                            pmm::inc_ref(phys);
                        }
                    }
                }
            }
        }

        if (cpu::read_cr3() & ADDR_MASK) == self.pml4_phys {
            unsafe {
                write_cr3(self.pml4_phys);
            }
        }

        if !ok {
            drop(child);
            return None;
        }

        Some(child)
    }

    /// Resolves a Ring-3 write `#PF` on a present [`PTE_COW`] leaf page at `fault_addr`.
    ///
    /// When `pmm::ref_count(old_phys) > 1`, allocates a fresh physical frame, copies
    /// 4096 bytes via HHDM, maps the new frame writable without [`PTE_COW`], invalidates
    /// the TLB entry, decrements the old frame's refcount, and increments `COW_FAULTS`.
    /// When `ref_count == 1`, restores [`WRITABLE`] and clears [`PTE_COW`] in place.
    #[allow(dead_code)]
    pub fn handle_cow_fault(&mut self, fault_addr: u64) -> bool {
        let page_virt = fault_addr & !(PAGE_SIZE - 1);
        if page_virt >= 0x0000_8000_0000_0000 {
            return false;
        }

        let [i4, i3, i2, i1] = indices(page_virt);
        unsafe {
            let pml4 = table_ref(self.pml4_phys);
            let e4 = pml4[i4];
            if (e4 & PRESENT) == 0 || (e4 & HUGE_PAGE) != 0 {
                return false;
            }
            let pdpt = table_ref(e4 & ADDR_MASK);
            let e3 = pdpt[i3];
            if (e3 & PRESENT) == 0 || (e3 & HUGE_PAGE) != 0 {
                return false;
            }
            let pd = table_ref(e3 & ADDR_MASK);
            let e2 = pd[i2];
            if (e2 & PRESENT) == 0 || (e2 & HUGE_PAGE) != 0 {
                return false;
            }
            let pt = table_mut(e2 & ADDR_MASK);
            let e1 = pt[i1];
            if (e1 & PRESENT) == 0 || (e1 & PTE_COW) == 0 {
                return false;
            }

            let old_phys = e1 & ADDR_MASK;
            let new_flags = (e1 & !ADDR_MASK & !PTE_COW) | WRITABLE;

            if pmm::ref_count(old_phys) > 1 {
                let Some(new_phys) = pmm::alloc_frame() else {
                    return false;
                };
                let hhdm = hhdm_offset();
                copy_nonoverlapping(
                    (old_phys + hhdm) as *const u8,
                    (new_phys + hhdm) as *mut u8,
                    PAGE_SIZE as usize,
                );
                pt[i1] = (new_phys & ADDR_MASK) | new_flags;
                cpu::invlpg(page_virt);
                pmm::dec_ref(old_phys);
            } else {
                pt[i1] = (old_phys & ADDR_MASK) | new_flags;
                cpu::invlpg(page_virt);
            }

            COW_FAULTS.fetch_add(1, Ordering::Release);
            true
        }
    }

    /// Translates `virt` in this user address space without needing `CR3` loaded.
    pub fn translate_user(&self, virt: u64) -> Option<u64> {
        translate_in(self.pml4_phys, virt)
    }
}

impl Drop for UserAddressSpace {
    fn drop(&mut self) {
        unsafe {
            {
                let pml4 = table_ref(self.pml4_phys);
                for i4 in 0..256 {
                    let e4 = pml4[i4];
                    if (e4 & PRESENT) == 0 || (e4 & HUGE_PAGE) != 0 {
                        continue;
                    }
                    let pdpt_phys = e4 & ADDR_MASK;
                    {
                        let pdpt = table_ref(pdpt_phys);
                        for i3 in 0..512 {
                            let e3 = pdpt[i3];
                            if (e3 & PRESENT) == 0 || (e3 & HUGE_PAGE) != 0 {
                                continue;
                            }
                            let pd_phys = e3 & ADDR_MASK;
                            {
                                let pd = table_ref(pd_phys);
                                for i2 in 0..512 {
                                    let e2 = pd[i2];
                                    if (e2 & PRESENT) == 0 {
                                        continue;
                                    }
                                    if (e2 & HUGE_PAGE) != 0 {
                                        pmm::free_contiguous_frames(e2 & HUGE_2M_ADDR_MASK, 9);
                                        continue;
                                    }
                                    let pt_phys = e2 & ADDR_MASK;
                                    {
                                        let pt = table_ref(pt_phys);
                                        for i1 in 0..512 {
                                            let e1 = pt[i1];
                                            if (e1 & PRESENT) != 0 {
                                                pmm::free_frame(e1 & ADDR_MASK);
                                            }
                                        }
                                    }
                                    pmm::free_frame(pt_phys);
                                }
                            }
                            pmm::free_frame(pd_phys);
                        }
                    }
                    pmm::free_frame(pdpt_phys);
                }
            }
            pmm::free_frame(self.pml4_phys);
        }
    }
}

/// Maps a 4 KiB virtual page `virt` to physical frame `phys` with the given PTE flags.
pub fn map_page(virt: u64, phys: u64, flags: u64) -> Result<(), &'static str> {
    if (virt & (PAGE_SIZE - 1)) != 0 || (phys & (PAGE_SIZE - 1)) != 0 {
        return Err("Virtual or physical address is not 4 KiB aligned");
    }

    let [i4, i3, i2, i1] = indices(virt);
    let pml4_phys = cpu::read_cr3() & ADDR_MASK;

    unsafe {
        let pml4 = table_mut(pml4_phys);
        let pdpt_phys = next_table_or_alloc(pml4, i4)?;
        let pdpt = table_mut(pdpt_phys);
        let pd_phys = next_table_or_alloc(pdpt, i3)?;
        let pd = table_mut(pd_phys);
        let pt_phys = next_table_or_alloc(pd, i2)?;
        let pt = table_mut(pt_phys);

        if (pt[i1] & PRESENT) != 0 {
            return Err("Virtual page is already mapped");
        }

        let allowed =
            PRESENT | WRITABLE | USER_ACCESSIBLE | WRITE_THROUGH | CACHE_DISABLE | NO_EXECUTE;
        pt[i1] = (phys & ADDR_MASK) | (flags & allowed) | PRESENT;
    }

    cpu::invlpg(virt);
    Ok(())
}

/// Unmaps a 4 KiB virtual page `virt` and returns its previously mapped physical frame.
pub fn unmap_page(virt: u64) -> Option<u64> {
    if (virt & (PAGE_SIZE - 1)) != 0 {
        return None;
    }

    let [i4, i3, i2, i1] = indices(virt);
    let mut table_phys = cpu::read_cr3() & ADDR_MASK;

    unsafe {
        for idx in [i4, i3, i2] {
            let table = table_ref(table_phys);
            let entry = table[idx];
            if (entry & PRESENT) == 0 || (entry & HUGE_PAGE) != 0 {
                return None;
            }
            table_phys = entry & ADDR_MASK;
        }

        let pt = table_mut(table_phys);
        let entry = pt[i1];
        if (entry & PRESENT) == 0 {
            return None;
        }

        pt[i1] = 0;
        cpu::invlpg(virt);
        Some(entry & ADDR_MASK)
    }
}

/// Maps a 2 MiB virtual HugePage `virt` to a 2 MiB-aligned physical block `phys_2m`
/// in page table `pml4_phys` using a Page-Directory leaf entry (`PS = 1`).
#[allow(dead_code)]
pub fn map_huge_page_2m(
    pml4_phys: u64,
    virt: u64,
    phys_2m: u64,
    flags: u64,
) -> Result<(), &'static str> {
    if (virt & (HUGE_PAGE_2M_SIZE - 1)) != 0 || (phys_2m & (HUGE_PAGE_2M_SIZE - 1)) != 0 {
        return Err("Virtual or physical address is not 2 MiB aligned");
    }
    if (pml4_phys & (PAGE_SIZE - 1)) != 0 {
        return Err("PML4 physical address is not 4 KiB aligned");
    }

    let root_phys = if (pml4_phys & ADDR_MASK) == 0 {
        kernel_cr3()
    } else {
        pml4_phys & ADDR_MASK
    };
    let want_user = (flags & USER_ACCESSIBLE) != 0;
    let [i4, i3, i2, _] = indices(virt);

    unsafe {
        let pml4 = table_mut(root_phys);
        let pdpt_phys = next_table_or_alloc(pml4, i4)?;
        if want_user {
            pml4[i4] |= USER_ACCESSIBLE;
        }

        let pdpt = table_mut(pdpt_phys);
        let pd_phys = next_table_or_alloc(pdpt, i3)?;
        if want_user {
            pdpt[i3] |= USER_ACCESSIBLE;
        }

        let pd = table_mut(pd_phys);
        if (pd[i2] & PRESENT) != 0 {
            return Err("2 MiB PDE slot is already mapped");
        }

        let allowed =
            PRESENT | WRITABLE | USER_ACCESSIBLE | WRITE_THROUGH | CACHE_DISABLE | NO_EXECUTE;
        pd[i2] = (phys_2m & HUGE_2M_ADDR_MASK) | (flags & allowed) | PRESENT | HUGE_PAGE;
    }

    if root_phys == kernel_cr3() {
        cpu::invlpg(virt);
    }
    Ok(())
}

/// Unmaps a 2 MiB virtual HugePage `virt` from `pml4_phys` and returns its 2 MiB physical base.
#[allow(dead_code)]
pub fn unmap_huge_page_2m(pml4_phys: u64, virt: u64) -> Option<u64> {
    if (virt & (HUGE_PAGE_2M_SIZE - 1)) != 0 || (pml4_phys & (PAGE_SIZE - 1)) != 0 {
        return None;
    }

    let root_phys = if (pml4_phys & ADDR_MASK) == 0 {
        kernel_cr3()
    } else {
        pml4_phys & ADDR_MASK
    };
    let [i4, i3, i2, _] = indices(virt);

    unsafe {
        let pml4 = table_ref(root_phys);
        let e4 = pml4[i4];
        if (e4 & PRESENT) == 0 || (e4 & HUGE_PAGE) != 0 {
            return None;
        }

        let pdpt = table_ref(e4 & ADDR_MASK);
        let e3 = pdpt[i3];
        if (e3 & PRESENT) == 0 || (e3 & HUGE_PAGE) != 0 {
            return None;
        }

        let pd = table_mut(e3 & ADDR_MASK);
        let e2 = pd[i2];
        if (e2 & PRESENT) == 0 || (e2 & HUGE_PAGE) == 0 {
            return None;
        }

        pd[i2] = 0;
        if root_phys == kernel_cr3() {
            cpu::invlpg(virt);
        }
        Some(e2 & HUGE_2M_ADDR_MASK)
    }
}

/// Translates `virt` to its mapped physical address inside the specified `pml4_phys` page table,
/// supporting 1 GiB PDPTEs, 2 MiB `HUGE_PAGE` PDEs, and 4 KiB PTEs.
#[allow(dead_code)]
pub fn translate_in(pml4_phys: u64, virt: u64) -> Option<u64> {
    if (pml4_phys & (PAGE_SIZE - 1)) != 0 {
        return None;
    }
    let root_phys = pml4_phys & ADDR_MASK;
    if root_phys == 0 {
        return None;
    }
    let [i4, i3, i2, i1] = indices(virt);

    unsafe {
        let pml4 = table_ref(root_phys);
        let e4 = pml4[i4];
        if (e4 & PRESENT) == 0 {
            return None;
        }

        let pdpt = table_ref(e4 & ADDR_MASK);
        let e3 = pdpt[i3];
        if (e3 & PRESENT) == 0 {
            return None;
        }
        if (e3 & HUGE_PAGE) != 0 {
            return Some((e3 & 0x000F_FFFF_C000_0000) | (virt & 0x3FFF_FFFF));
        }

        let pd = table_ref(e3 & ADDR_MASK);
        let e2 = pd[i2];
        if (e2 & PRESENT) == 0 {
            return None;
        }
        if (e2 & HUGE_PAGE) != 0 {
            return Some((e2 & HUGE_2M_ADDR_MASK) | (virt & 0x001F_FFFF));
        }

        let pt = table_ref(e2 & ADDR_MASK);
        let e1 = pt[i1];
        if (e1 & PRESENT) == 0 {
            return None;
        }

        Some((e1 & ADDR_MASK) | (virt & 0xFFF))
    }
}

/// Translates a virtual address to its mapped physical address using the active CR3 page tables.
pub fn translate(virt: u64) -> Option<u64> {
    translate_in(cpu::read_cr3() & ADDR_MASK, virt)
}

/// Runs a live 4-level map/write/HHDM-verify/unmap self-test and returns `true` if all checks pass.
pub fn self_test() -> bool {
    const TEST_BASE: u64 = 0xFFFF_9000_0000_0000;
    const MAGIC: u64 = 0x574D_4F53_CAFE_BABE;

    let mut test_virt = None;
    for page in 0..4096u64 {
        let candidate = TEST_BASE + page * PAGE_SIZE;
        if translate(candidate).is_none() {
            test_virt = Some(candidate);
            break;
        }
    }

    let virt = match test_virt {
        Some(v) => v,
        None => return false,
    };

    let phys = match pmm::alloc_frame() {
        Some(p) => p,
        None => return false,
    };

    if map_page(virt, phys, PRESENT | WRITABLE).is_err() {
        pmm::free_frame(phys);
        return false;
    }

    let mut passed = true;

    unsafe {
        write_volatile(virt as *mut u64, MAGIC);
        let read_virt = read_volatile(virt as *const u64);
        let read_hhdm = read_volatile((phys + hhdm_offset()) as *const u64);
        if read_virt != MAGIC || read_hhdm != MAGIC {
            passed = false;
        }
    }

    if translate(virt) != Some(phys) {
        passed = false;
    }

    if unmap_page(virt) != Some(phys) {
        passed = false;
    }

    if translate(virt).is_some() {
        passed = false;
    }

    pmm::free_frame(phys);
    passed
}

/// Walks the active 4-level page tables over `[virt_base .. virt_base + byte_len)` and switches
/// present 4 KiB PTEs (`PTE_PAT_4K`) and 2 MiB PDEs (`PDE_PAT_2M`) to `IA32_PAT` slot `PA4`
/// (`PAT=1, PCD=0, PWT=0`, Write-Combining), issuing `invlpg` per remapped entry.
///
/// Returns `Ok(remapped_entry_count)` on success or `Err` if `PAT WC` is inactive, the range
/// overflows, a 1 GiB huge page is encountered, or any page in the range is unmapped.
pub fn remap_range_write_combining(virt_base: u64, byte_len: usize) -> Result<usize, &'static str> {
    if !pat_wc_active() {
        return Err("PAT write-combining is not active");
    }
    if byte_len == 0 {
        return Ok(0);
    }

    let start = virt_base & !(PAGE_SIZE - 1);
    let end = virt_base
        .checked_add(byte_len as u64)
        .ok_or("Virtual range overflow")?;
    let end_aligned = end
        .checked_add(PAGE_SIZE - 1)
        .ok_or("Virtual range alignment overflow")?
        & !(PAGE_SIZE - 1);
    if end_aligned <= start {
        return Ok(0);
    }

    let root_phys = kernel_cr3();
    let mut cur = start;
    let mut remapped = 0usize;

    unsafe {
        asm!("mfence", options(nostack, preserves_flags));
        while cur < end_aligned {
            let [i4, i3, i2, i1] = indices(cur);
            let pml4 = table_ref(root_phys);
            let e4 = pml4[i4];
            if (e4 & PRESENT) == 0 {
                return Err("Target PML4E is not mapped");
            }
            if (e4 & HUGE_PAGE) != 0 {
                return Err("Invalid huge page flag in PML4E");
            }

            let pdpt = table_ref(e4 & ADDR_MASK);
            let e3 = pdpt[i3];
            if (e3 & PRESENT) == 0 {
                return Err("Target PDPTE is not mapped");
            }
            if (e3 & HUGE_PAGE) != 0 {
                return Err("Refusing to remap 1 GiB huge page as write-combining");
            }

            let pd = table_mut(e3 & ADDR_MASK);
            let e2 = pd[i2];
            if (e2 & PRESENT) == 0 {
                return Err("Target PDE is not mapped");
            }
            if (e2 & HUGE_PAGE) != 0 {
                let next_e2 = (e2 & !(WRITE_THROUGH | CACHE_DISABLE)) | PDE_PAT_2M;
                pd[i2] = next_e2;
                cpu::invlpg(cur);
                remapped += 1;
                let Some(next_cur) = (cur & !(HUGE_PAGE_2M_SIZE - 1)).checked_add(HUGE_PAGE_2M_SIZE)
                else {
                    break;
                };
                cur = next_cur;
                continue;
            }

            let pt = table_mut(e2 & ADDR_MASK);
            let e1 = pt[i1];
            if (e1 & PRESENT) == 0 {
                return Err("Target PTE is not mapped");
            }
            let next_e1 = (e1 & !(WRITE_THROUGH | CACHE_DISABLE)) | PTE_PAT_4K;
            pt[i1] = next_e1;
            cpu::invlpg(cur);
            remapped += 1;

            let Some(next_cur) = cur.checked_add(PAGE_SIZE) else {
                break;
            };
            cur = next_cur;
        }
        asm!("mfence", options(nostack, preserves_flags));
    }

    Ok(remapped)
}

#[allow(dead_code)]
fn read_leaf_entry(virt: u64) -> Option<(u64, bool)> {
    let [i4, i3, i2, i1] = indices(virt);
    unsafe {
        let pml4 = table_ref(kernel_cr3());
        let e4 = pml4[i4];
        if (e4 & PRESENT) == 0 || (e4 & HUGE_PAGE) != 0 {
            return None;
        }
        let pdpt = table_ref(e4 & ADDR_MASK);
        let e3 = pdpt[i3];
        if (e3 & PRESENT) == 0 || (e3 & HUGE_PAGE) != 0 {
            return None;
        }
        let pd = table_ref(e3 & ADDR_MASK);
        let e2 = pd[i2];
        if (e2 & PRESENT) == 0 {
            return None;
        }
        if (e2 & HUGE_PAGE) != 0 {
            return Some((e2, true));
        }
        let pt = table_ref(e2 & ADDR_MASK);
        let e1 = pt[i1];
        if (e1 & PRESENT) == 0 {
            return None;
        }
        Some((e1, false))
    }
}

/// Validates `IA32_PAT` Write-Combining (`WC`) slot `PA4` programming, 4 KiB PTE PAT remapping,
/// and 64-byte unrolled scanline copy + `sfence` byte-for-byte integrity across aligned and
/// unaligned lengths (`0`, `7`, `64`, `131`, `512` bytes).
#[allow(dead_code)]
pub fn pat_wc_fb_v85_selftest() -> bool {
    const DEFAULT_PAT: u64 = 0x0007_0406_0007_0406;
    const EXPECTED_DEFAULT: u64 = 0x0007_0401_0007_0406;
    if patch_pat_msr_slot4_wc(DEFAULT_PAT) != EXPECTED_DEFAULT {
        return false;
    }

    const PATTERN_PAT: u64 = 0x0605_0403_0702_0100;
    let patched = patch_pat_msr_slot4_wc(PATTERN_PAT);
    if (patched & 0xFFFF_FFFF) != (PATTERN_PAT & 0xFFFF_FFFF)
        || ((patched >> 32) & 0xFF) != (PAT_TYPE_WC as u64)
        || (patched >> 40) != (PATTERN_PAT >> 40)
    {
        return false;
    }

    if pat_wc_pte_flags() != PTE_PAT_4K
        || (pat_wc_pte_flags() & (WRITE_THROUGH | CACHE_DISABLE)) != 0
    {
        return false;
    }

    let pat_hw = cpuid_pat_supported();
    let pat_init_ok = init_pat_write_combining();
    if pat_init_ok != pat_hw || pat_wc_active() != pat_hw {
        return false;
    }
    if pat_hw {
        let live_msr = unsafe { rdmsr(IA32_PAT_MSR) };
        if ((live_msr >> 32) & 0xFF) != (PAT_TYPE_WC as u64) {
            return false;
        }
    }

    const TEST_BASE: u64 = 0xFFFF_9000_0000_0000;
    let mut scratch_virt = None;
    let mut unmapped_virt = None;
    for page in 0..4096u64 {
        let candidate = TEST_BASE + page * PAGE_SIZE;
        if translate(candidate).is_none() {
            if scratch_virt.is_none() {
                scratch_virt = Some(candidate);
            } else {
                unmapped_virt = Some(candidate);
                break;
            }
        }
    }
    let Some(virt) = scratch_virt else {
        return false;
    };
    let Some(phys) = pmm::alloc_frame() else {
        return false;
    };

    if map_page(
        virt,
        phys,
        PRESENT | WRITABLE | WRITE_THROUGH | CACHE_DISABLE,
    )
    .is_err()
    {
        pmm::free_frame(phys);
        return false;
    }

    let mut passed = true;

    if pat_hw {
        match remap_range_write_combining(virt, PAGE_SIZE as usize) {
            Ok(1) => match read_leaf_entry(virt) {
                Some((pte, false)) => {
                    if (pte & PTE_PAT_4K) == 0
                        || (pte & WRITE_THROUGH) != 0
                        || (pte & CACHE_DISABLE) != 0
                    {
                        passed = false;
                    }
                }
                _ => passed = false,
            },
            _ => passed = false,
        }
        if let Some(bad_va) = unmapped_virt {
            if remap_range_write_combining(bad_va, PAGE_SIZE as usize).is_ok() {
                passed = false;
            }
        }
    } else if remap_range_write_combining(virt, PAGE_SIZE as usize).is_ok() {
        passed = false;
    }

    if passed {
        const SENTINEL: u8 = 0xA5;
        let lengths = [0usize, 7, 64, 131, 512];
        let mut src = [0u8; 512];
        let dst = virt as *mut u8;

        for (case_idx, &len) in lengths.iter().enumerate() {
            let dst_off = if case_idx == 3 { 3usize } else { 0usize };
            for (i, b) in src[..len].iter_mut().enumerate() {
                *b = ((i.wrapping_mul(37)).wrapping_add(len).wrapping_add(11)) as u8;
            }
            unsafe {
                core::ptr::write_bytes(dst, SENTINEL, dst_off + len + 1);
                crate::gfx::fb::copy_scanline_wc_64b(dst.add(dst_off), src.as_ptr(), len);
                asm!("sfence", options(nostack, preserves_flags));
                for i in 0..dst_off {
                    if read_volatile(dst.add(i)) != SENTINEL {
                        passed = false;
                        break;
                    }
                }
                for (i, &expected) in src[..len].iter().enumerate() {
                    if read_volatile(dst.add(dst_off + i)) != expected {
                        passed = false;
                        break;
                    }
                }
                if read_volatile(dst.add(dst_off + len)) != SENTINEL {
                    passed = false;
                }
            }
            if !passed {
                break;
            }
        }
    }

    unsafe {
        asm!("mfence", options(nostack, preserves_flags));
    }
    let _ = unmap_page(virt);
    pmm::free_frame(phys);

    if !passed {
        return false;
    }

    crate::serial_println!(
        "[wmos] pat_wc_v85 selftest ok ia32_pat_msr=ok pte_wc_flags=ok burst_sfence=ok"
    );
    true
}
