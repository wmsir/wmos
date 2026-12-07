//! ACPI RSDP / RSDT / XSDT and MADT (`"APIC"`) table parser for multi-core SMP & APIC discovery.
//!
//! Maps physical ACPI firmware pages transiently through a dedicated kernel virtual window
//! (`ACPI_SCRATCH_VIRT = 0xFFFF_B007_0000_0000`) rather than assuming Limine's HHDM covers
//! BIOS ROM (`0xE0000..0xFFFFF`), `ACPI_NVS`, or `RESERVED` firmware memory regions.

use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::copy_nonoverlapping;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::mem::vmm;

const ACPI_SCRATCH_VIRT: u64 = 0xFFFF_B007_0000_0000;
const ACPI_MAX_TABLE_BYTES: usize = 65536;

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

/// Transiently maps physical bytes `[phys, phys + len)` into `ACPI_SCRATCH_VIRT`, copies them
/// to a kernel `Vec<u8>`, and unmaps the scratch pages cleanly.
fn read_phys_bytes(phys: u64, len: usize) -> Option<Vec<u8>> {
    if phys == 0 || len == 0 || len > ACPI_MAX_TABLE_BYTES {
        return None;
    }

    let phys_base = phys & !0xFFF;
    let page_off = (phys & 0xFFF) as usize;
    let pages = (page_off + len + 4095) / 4096;
    if pages > 17 {
        return None;
    }

    let mut mapped = 0usize;
    for p in 0..pages {
        let virt = ACPI_SCRATCH_VIRT + (p as u64) * 4096;
        let frame = phys_base.checked_add((p as u64) * 4096)?;
        if vmm::map_page(virt, frame, vmm::PRESENT).is_err() {
            for u in 0..mapped {
                let _ = vmm::unmap_page(ACPI_SCRATCH_VIRT + (u as u64) * 4096);
            }
            return None;
        }
        mapped += 1;
    }

    let mut out = vec![0u8; len];
    unsafe {
        copy_nonoverlapping(
            (ACPI_SCRATCH_VIRT + page_off as u64) as *const u8,
            out.as_mut_ptr(),
            len,
        );
    }

    for u in 0..mapped {
        let _ = vmm::unmap_page(ACPI_SCRATCH_VIRT + (u as u64) * 4096);
    }

    Some(out)
}

fn acpi_checksum(bytes: &[u8]) -> bool {
    let mut sum: u8 = 0;
    for &b in bytes {
        sum = sum.wrapping_add(b);
    }
    sum == 0
}

#[inline]
fn le_u16(b: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([b[off], b[off + 1]])
}

#[inline]
fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn le_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

fn parse_madt_bytes(data: &[u8], revision: u8) -> Option<MadtInfo> {
    if data.len() < 44 || !acpi_checksum(data) {
        return None;
    }

    let mut lapic_phys = le_u32(data, 36) as u64;
    let mut cpus = Vec::new();
    let mut ioapics = Vec::new();
    let mut isos = Vec::new();

    let mut off = 44usize;
    while off + 2 <= data.len() {
        let rec_type = data[off];
        let rec_len = data[off + 1] as usize;
        if rec_len < 2 || off + rec_len > data.len() {
            break;
        }
        match rec_type {
            0 if rec_len >= 8 => {
                let acpi_id = data[off + 2];
                let apic_id = data[off + 3];
                let flags = le_u32(data, off + 4);
                let enabled = (flags & 0x03) != 0;
                cpus.push(AcpiCpu {
                    acpi_id,
                    apic_id,
                    enabled,
                });
            }
            1 if rec_len >= 12 => {
                let id = data[off + 2];
                let mmio_phys = le_u32(data, off + 4) as u64;
                let gsi_base = le_u32(data, off + 8);
                ioapics.push(IoApicInfo {
                    id,
                    mmio_phys,
                    gsi_base,
                });
            }
            2 if rec_len >= 10 => {
                let bus_irq = data[off + 3];
                let gsi = le_u32(data, off + 4);
                let flags = le_u16(data, off + 8);
                isos.push(IrqOverride {
                    bus_irq,
                    gsi,
                    flags,
                });
            }
            5 if rec_len >= 12 => {
                lapic_phys = le_u64(data, off + 4);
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

fn try_load_madt_at(phys: u64, revision: u8) -> Option<MadtInfo> {
    let hdr = read_phys_bytes(phys, 36)?;
    if &hdr[0..4] != b"APIC" {
        return None;
    }
    let total_len = le_u32(&hdr, 4) as usize;
    if total_len < 44 || total_len > ACPI_MAX_TABLE_BYTES {
        return None;
    }
    let full = read_phys_bytes(phys, total_len)?;
    parse_madt_bytes(&full, revision)
}

/// Parses the ACPI RSDP (provided by Limine) to extract the MADT (`"APIC"`) topology.
pub fn init(rsdp_addr: Option<usize>) -> Option<MadtInfo> {
    let raw_addr = rsdp_addr? as u64;
    if raw_addr == 0 {
        return None;
    }
    let hhdm = vmm::hhdm_offset();
    let rsdp_phys = if raw_addr >= hhdm {
        raw_addr - hhdm
    } else {
        raw_addr
    };

    let rsdp = read_phys_bytes(rsdp_phys, 36)?;
    if &rsdp[0..8] != b"RSD PTR " || !acpi_checksum(&rsdp[0..20]) {
        return None;
    }

    let revision = rsdp[15];
    let mut found_madt: Option<MadtInfo> = None;

    if revision >= 2 {
        let ext_len = (le_u32(&rsdp, 20) as usize).min(64);
        if ext_len >= 36 {
            let rsdp_ext = if ext_len > 36 {
                read_phys_bytes(rsdp_phys, ext_len)
            } else {
                Some(rsdp.clone())
            };
            if let Some(ext) = rsdp_ext {
                if acpi_checksum(&ext) {
                    let xsdt_phys = le_u64(&ext, 24);
                    if let Some(hdr) = read_phys_bytes(xsdt_phys, 36) {
                        let sdt_len = le_u32(&hdr, 4) as usize;
                        if &hdr[0..4] == b"XSDT" && sdt_len >= 36 && sdt_len <= ACPI_MAX_TABLE_BYTES {
                            if let Some(xsdt) = read_phys_bytes(xsdt_phys, sdt_len) {
                                if acpi_checksum(&xsdt) {
                                    let count = (sdt_len - 36) / 8;
                                    for i in 0..count {
                                        let ent_phys = le_u64(&xsdt, 36 + i * 8);
                                        if let Some(m) = try_load_madt_at(ent_phys, revision) {
                                            found_madt = Some(m);
                                            break;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if found_madt.is_none() {
        let rsdt_phys = le_u32(&rsdp, 16) as u64;
        if let Some(hdr) = read_phys_bytes(rsdt_phys, 36) {
            let sdt_len = le_u32(&hdr, 4) as usize;
            if &hdr[0..4] == b"RSDT" && sdt_len >= 36 && sdt_len <= ACPI_MAX_TABLE_BYTES {
                if let Some(rsdt) = read_phys_bytes(rsdt_phys, sdt_len) {
                    if acpi_checksum(&rsdt) {
                        let count = (sdt_len - 36) / 4;
                        for i in 0..count {
                            let ent_phys = le_u32(&rsdt, 36 + i * 4) as u64;
                            if let Some(m) = try_load_madt_at(ent_phys, revision) {
                                found_madt = Some(m);
                                break;
                            }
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
