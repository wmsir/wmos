//! ACPI RSDP / RSDT / XSDT and MADT (`"APIC"`) table parser for multi-core SMP & APIC discovery.

use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::mem::vmm;

/// CPU Local APIC entry decoded from ACPI MADT Type 0 records.
#[derive(Clone, Copy)]
pub struct AcpiCpu {
    pub acpi_id: u8,
    pub apic_id: u8,
    pub enabled: bool,
}

/// I/O APIC controller entry decoded from ACPI MADT Type 1 records.
#[derive(Clone, Copy)]
pub struct IoApicInfo {
    pub id: u8,
    pub mmio_phys: u64,
    pub gsi_base: u32,
}

/// Interrupt Source Override decoded from ACPI MADT Type 2 records.
#[derive(Clone, Copy)]
pub struct IrqOverride {
    pub bus_irq: u8,
    pub gsi: u32,
    pub flags: u16,
}

/// Parsed ACPI MADT topology summary.
#[derive(Clone)]
pub struct MadtInfo {
    pub revision: u8,
    pub lapic_phys: u64,
    pub cpus: Vec<AcpiCpu>,
    pub ioapics: Vec<IoApicInfo>,
    pub isos: Vec<IrqOverride>,
}

struct AcpiLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<MadtInfo>>,
}

unsafe impl Sync for AcpiLock {}

static ACPI: AcpiLock = AcpiLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a AcpiLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a AcpiLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[inline]
fn phys_to_virt(addr: u64, hhdm: u64) -> u64 {
    if addr >= hhdm {
        addr
    } else {
        addr.wrapping_add(hhdm)
    }
}

fn acpi_checksum(ptr: *const u8, len: usize) -> bool {
    let mut sum: u8 = 0;
    for i in 0..len {
        let b = unsafe { core::ptr::read_unaligned(ptr.add(i)) };
        sum = sum.wrapping_add(b);
    }
    sum == 0
}

#[inline]
unsafe fn read_u32(ptr: *const u8, off: usize) -> u32 {
    unsafe { core::ptr::read_unaligned(ptr.add(off) as *const u32) }
}

#[inline]
unsafe fn read_u64(ptr: *const u8, off: usize) -> u64 {
    unsafe { core::ptr::read_unaligned(ptr.add(off) as *const u64) }
}

#[inline]
unsafe fn read_u16(ptr: *const u8, off: usize) -> u16 {
    unsafe { core::ptr::read_unaligned(ptr.add(off) as *const u16) }
}

fn parse_madt_table(madt_ptr: *const u8, revision: u8) -> Option<MadtInfo> {
    let total_len = unsafe { read_u32(madt_ptr, 4) } as usize;
    if total_len < 44 || total_len > 65536 || !acpi_checksum(madt_ptr, total_len) {
        return None;
    }

    let mut lapic_phys = unsafe { read_u32(madt_ptr, 36) } as u64;
    let mut cpus = Vec::new();
    let mut ioapics = Vec::new();
    let mut isos = Vec::new();

    let mut off = 44usize;
    while off + 2 <= total_len {
        let rec_type = unsafe { *madt_ptr.add(off) };
        let rec_len = unsafe { *madt_ptr.add(off + 1) } as usize;
        if rec_len < 2 || off + rec_len > total_len {
            break;
        }
        match rec_type {
            0 if rec_len >= 8 => {
                let acpi_id = unsafe { *madt_ptr.add(off + 2) };
                let apic_id = unsafe { *madt_ptr.add(off + 3) };
                let flags = unsafe { read_u32(madt_ptr, off + 4) };
                let enabled = (flags & 0x03) != 0;
                cpus.push(AcpiCpu {
                    acpi_id,
                    apic_id,
                    enabled,
                });
            }
            1 if rec_len >= 12 => {
                let id = unsafe { *madt_ptr.add(off + 2) };
                let mmio_phys = unsafe { read_u32(madt_ptr, off + 4) } as u64;
                let gsi_base = unsafe { read_u32(madt_ptr, off + 8) };
                ioapics.push(IoApicInfo {
                    id,
                    mmio_phys,
                    gsi_base,
                });
            }
            2 if rec_len >= 10 => {
                let bus_irq = unsafe { *madt_ptr.add(off + 3) };
                let gsi = unsafe { read_u32(madt_ptr, off + 4) };
                let flags = unsafe { read_u16(madt_ptr, off + 8) };
                isos.push(IrqOverride {
                    bus_irq,
                    gsi,
                    flags,
                });
            }
            5 if rec_len >= 12 => {
                lapic_phys = unsafe { read_u64(madt_ptr, off + 4) };
            }
            _ => {}
        }
        off += rec_len;
    }

    Some(MadtInfo {
        revision,
        lapic_phys,
        cpus,
        ioapics,
        isos,
    })
}

/// Parses the ACPI RSDP (provided by Limine) to extract the MADT (`"APIC"`) topology.
pub fn init(rsdp_addr: Option<usize>) -> Option<MadtInfo> {
    let raw_addr = rsdp_addr? as u64;
    if raw_addr == 0 {
        return None;
    }
    let hhdm = vmm::hhdm_offset();
    let rsdp_ptr = phys_to_virt(raw_addr, hhdm) as *const u8;

    let sig = unsafe { core::slice::from_raw_parts(rsdp_ptr, 8) };
    if sig != b"RSD PTR " || !acpi_checksum(rsdp_ptr, 20) {
        return None;
    }

    let revision = unsafe { *rsdp_ptr.add(15) };
    let mut found_madt: Option<MadtInfo> = None;

    if revision >= 2 {
        let xsdt_len = unsafe { read_u32(rsdp_ptr, 20) } as usize;
        if xsdt_len >= 36 && acpi_checksum(rsdp_ptr, xsdt_len.min(64)) {
            let xsdt_phys = unsafe { read_u64(rsdp_ptr, 24) };
            if xsdt_phys != 0 {
                let xsdt_ptr = phys_to_virt(xsdt_phys, hhdm) as *const u8;
                let sdt_sig = unsafe { core::slice::from_raw_parts(xsdt_ptr, 4) };
                let sdt_len = unsafe { read_u32(xsdt_ptr, 4) } as usize;
                if sdt_sig == b"XSDT" && sdt_len >= 36 && sdt_len <= 65536 && acpi_checksum(xsdt_ptr, sdt_len) {
                    let count = (sdt_len - 36) / 8;
                    for i in 0..count {
                        let ent_phys = unsafe { read_u64(xsdt_ptr, 36 + i * 8) };
                        if ent_phys == 0 {
                            continue;
                        }
                        let ent_ptr = phys_to_virt(ent_phys, hhdm) as *const u8;
                        let esig = unsafe { core::slice::from_raw_parts(ent_ptr, 4) };
                        if esig == b"APIC" {
                            found_madt = parse_madt_table(ent_ptr, revision);
                            if found_madt.is_some() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    if found_madt.is_none() {
        let rsdt_phys = unsafe { read_u32(rsdp_ptr, 16) } as u64;
        if rsdt_phys != 0 {
            let rsdt_ptr = phys_to_virt(rsdt_phys, hhdm) as *const u8;
            let sdt_sig = unsafe { core::slice::from_raw_parts(rsdt_ptr, 4) };
            let sdt_len = unsafe { read_u32(rsdt_ptr, 4) } as usize;
            if sdt_sig == b"RSDT" && sdt_len >= 36 && sdt_len <= 65536 && acpi_checksum(rsdt_ptr, sdt_len) {
                let count = (sdt_len - 36) / 4;
                for i in 0..count {
                    let ent_phys = unsafe { read_u32(rsdt_ptr, 36 + i * 4) } as u64;
                    if ent_phys == 0 {
                        continue;
                    }
                    let ent_ptr = phys_to_virt(ent_phys, hhdm) as *const u8;
                    let esig = unsafe { core::slice::from_raw_parts(ent_ptr, 4) };
                    if esig == b"APIC" {
                        found_madt = parse_madt_table(ent_ptr, revision);
                        if found_madt.is_some() {
                            break;
                        }
                    }
                }
            }
        }
    }

    if let Some(ref info) = found_madt {
        let _g = Guard::acquire(&ACPI);
        unsafe {
            *ACPI.inner.get() = Some(info.clone());
        }
    }
    found_madt
}

/// Returns a cloned snapshot of the parsed ACPI MADT topology, if discovered.
pub fn info() -> Option<MadtInfo> {
    let _g = Guard::acquire(&ACPI);
    unsafe { (*ACPI.inner.get()).clone() }
}
