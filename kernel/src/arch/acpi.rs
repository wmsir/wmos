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
use crate::arch::io::{outb, outw};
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

/// Parsed ACPI FADT (`"FACP"`) + DSDT `_S5` hardware power management descriptor.
#[derive(Clone, Copy)]
pub struct FadtPowerInfo {
    pub pm1a_cnt_blk: u16,
    pub pm1b_cnt_blk: u16,
    pub slp_typa: u8,
    pub slp_typb: u8,
    pub has_s5: bool,
    pub reset_reg_addr: u64,
    pub reset_reg_space: u8,
    pub reset_val: u8,
    pub dsdt_phys: u64,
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
    power: UnsafeCell<Option<FadtPowerInfo>>,
}

unsafe impl Sync for AcpiLock {}

static ACPI: AcpiLock = AcpiLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
    power: UnsafeCell::new(None),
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

fn parse_aml_byte_int(b: &[u8], pos: &mut usize) -> Option<u8> {
    if *pos >= b.len() {
        return None;
    }
    let op = b[*pos];
    *pos += 1;
    match op {
        0x00 => Some(0), // ZeroOp
        0x01 => Some(1), // OneOp
        0x0A => {
            // BytePrefix
            let v = *b.get(*pos)?;
            *pos += 1;
            Some(v)
        }
        0x0B => {
            // WordPrefix
            let v = *b.get(*pos)?;
            *pos += 2;
            Some(v)
        }
        0x0C => {
            // DWordPrefix
            let v = *b.get(*pos)?;
            *pos += 4;
            Some(v)
        }
        _ => Some(op),
    }
}

fn scan_dsdt_s5(dsdt_phys: u64) -> Option<(u8, u8)> {
    let hdr = read_phys_bytes(dsdt_phys, 36)?;
    if &hdr[0..4] != b"DSDT" {
        return None;
    }
    let total_len = (le_u32(&hdr, 4) as usize).min(ACPI_MAX_TABLE_BYTES);
    if total_len <= 36 {
        return None;
    }
    let full = read_phys_bytes(dsdt_phys, total_len)?;
    let mut i = 36usize;
    while i + 8 < full.len() {
        if &full[i..i + 4] == b"_S5_" {
            // Look ahead a few bytes for PackageOp (0x12)
            let mut p = i + 4;
            while p < full.len().min(i + 12) && full[p] != 0x12 {
                p += 1;
            }
            if p + 4 < full.len() && full[p] == 0x12 {
                p += 1; // skip PackageOp
                let pkg_lead = full[p];
                let pkg_len_bytes = ((pkg_lead >> 6) & 0x03) as usize + 1;
                p += pkg_len_bytes;
                if p < full.len() {
                    p += 1; // skip NumElements
                    if let Some(a) = parse_aml_byte_int(&full, &mut p) {
                        let b = parse_aml_byte_int(&full, &mut p).unwrap_or(a);
                        return Some((a & 0x07, b & 0x07));
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn try_load_fadt_at(phys: u64) -> Option<FadtPowerInfo> {
    let hdr = read_phys_bytes(phys, 36)?;
    if &hdr[0..4] != b"FACP" {
        return None;
    }
    let total_len = le_u32(&hdr, 4) as usize;
    if total_len < 116 || total_len > ACPI_MAX_TABLE_BYTES {
        return None;
    }
    let full = read_phys_bytes(phys, total_len)?;
    if !acpi_checksum(&full) {
        return None;
    }
    let dsdt32 = le_u32(&full, 40) as u64;
    let x_dsdt = if total_len >= 148 {
        le_u64(&full, 140)
    } else {
        0
    };
    let dsdt_phys = if x_dsdt != 0 { x_dsdt } else { dsdt32 };
    let pm1a_cnt_blk = le_u32(&full, 64) as u16;
    let pm1b_cnt_blk = le_u32(&full, 68) as u16;
    let (reset_reg_space, reset_reg_addr, reset_val) = if total_len >= 129 {
        (full[116], le_u64(&full, 120), full[128])
    } else {
        (0, 0, 0)
    };
    let (slp_typa, slp_typb, has_s5) = match scan_dsdt_s5(dsdt_phys) {
        Some((a, b)) => (a, b, true),
        None => (0, 0, false),
    };
    Some(FadtPowerInfo {
        pm1a_cnt_blk,
        pm1b_cnt_blk,
        slp_typa,
        slp_typb,
        has_s5,
        reset_reg_addr,
        reset_reg_space,
        reset_val,
        dsdt_phys,
    })
}

/// Parses the ACPI RSDP (provided by Limine) to extract MADT (`"APIC"`) and FADT (`"FACP"`) tables.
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
    let mut found_fadt: Option<FadtPowerInfo> = None;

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
                                        if found_madt.is_none() {
                                            if let Some(m) = try_load_madt_at(ent_phys, revision) {
                                                found_madt = Some(m);
                                            }
                                        }
                                        if found_fadt.is_none() {
                                            if let Some(f) = try_load_fadt_at(ent_phys) {
                                                found_fadt = Some(f);
                                            }
                                        }
                                        if found_madt.is_some() && found_fadt.is_some() {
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

    if found_madt.is_none() || found_fadt.is_none() {
        let rsdt_phys = le_u32(&rsdp, 16) as u64;
        if let Some(hdr) = read_phys_bytes(rsdt_phys, 36) {
            let sdt_len = le_u32(&hdr, 4) as usize;
            if &hdr[0..4] == b"RSDT" && sdt_len >= 36 && sdt_len <= ACPI_MAX_TABLE_BYTES {
                if let Some(rsdt) = read_phys_bytes(rsdt_phys, sdt_len) {
                    if acpi_checksum(&rsdt) {
                        let count = (sdt_len - 36) / 4;
                        for i in 0..count {
                            let ent_phys = le_u32(&rsdt, 36 + i * 4) as u64;
                            if found_madt.is_none() {
                                if let Some(m) = try_load_madt_at(ent_phys, revision) {
                                    found_madt = Some(m);
                                }
                            }
                            if found_fadt.is_none() {
                                if let Some(f) = try_load_fadt_at(ent_phys) {
                                    found_fadt = Some(f);
                                }
                            }
                            if found_madt.is_some() && found_fadt.is_some() {
                                break;
                            }
                        }
                    }
                }
            }
        }
    }

    {
        let _g = Guard::acquire(&ACPI);
        unsafe {
            if let Some(ref info) = found_madt {
                *ACPI.inner.get() = Some(info.clone());
            }
            if let Some(pwr) = found_fadt {
                *ACPI.power.get() = Some(pwr);
            }
        }
    }
    found_madt
}

/// Returns a cloned snapshot of the parsed ACPI MADT topology, if discovered.
pub fn info() -> Option<MadtInfo> {
    let _g = Guard::acquire(&ACPI);
    unsafe { (*ACPI.inner.get()).clone() }
}

/// Returns parsed ACPI FADT + DSDT `_S5` hardware power registers, if discovered.
pub fn power_info() -> Option<FadtPowerInfo> {
    let _g = Guard::acquire(&ACPI);
    unsafe { *ACPI.power.get() }
}

/// Executes a real hardware ACPI S5 soft power-off via FADT `PM1a_CNT_BLK` with QEMU/Bochs fallbacks.
pub fn shutdown() -> ! {
    crate::serial_println!("[wmos] acpi poweroff");
    let pwr = power_info();
    cpu::cli();
    unsafe {
        if let Some(p) = pwr {
            if p.pm1a_cnt_blk != 0 && p.has_s5 {
                let val_a = ((p.slp_typa as u16) << 10) | (1 << 13);
                outw(p.pm1a_cnt_blk, val_a);
                if p.pm1b_cnt_blk != 0 {
                    let val_b = ((p.slp_typb as u16) << 10) | (1 << 13);
                    outw(p.pm1b_cnt_blk, val_b);
                }
            }
        }
        // QEMU Q35 / i440FX / Bochs / VirtualBox hardware S5 power-off ports
        outw(0x0604, 0x2000);
        outw(0xB004, 0x2000);
        outw(0x4004, 0x3400);
    }
    loop {
        cpu::hlt();
    }
}

/// Executes a real hardware system reset via ACPI FADT `RESET_REG`, PCI `0xCF9`, or 8042 KBC.
pub fn reboot() -> ! {
    crate::serial_println!("[wmos] acpi reboot");
    let pwr = power_info();
    cpu::cli();
    unsafe {
        if let Some(p) = pwr {
            if p.reset_reg_space == 1 && p.reset_reg_addr != 0 && p.reset_reg_addr <= 0xFFFF {
                outb(p.reset_reg_addr as u16, p.reset_val);
            }
        }
        // Standard PCI Reset Control Register (0xCF9) full reset
        outb(0x0CF9, 0x06);
        // Classic 8042 keyboard controller CPU reset pulse
        outb(0x0064, 0xFE);
    }
    loop {
        cpu::hlt();
    }
}
