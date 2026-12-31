use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, Ordering};

use crate::arch::cpu;
use crate::drivers::pci;
use crate::mem::{pmm, vmm};

const AHCI_MMIO_VIRT: u64 = 0xFFFF_B000_0000_0000;
const HBA_GHC: u64 = 0x04;
const HBA_PI: u64 = 0x0C;

const PORT_BASE_OFF: u64 = 0x100;
const PORT_STRIDE: u64 = 0x80;

/// Maximum number of SATA AHCI disks discovered and managed concurrently (`ports 0..32`).
pub const MAX_AHCI_DISKS: usize = 4;

/// Maximum 4 KiB physical DMA bounce pages per AHCI disk (`16 * 4 KiB = 64 KiB = 128 sectors`).
const AHCI_DMA_PAGES: usize = 16;
const AHCI_SECTORS_PER_PAGE: u16 = 8;

const PX_CLB: u64 = 0x00;
const PX_CLBU: u64 = 0x04;
const PX_FB: u64 = 0x08;
const PX_FBU: u64 = 0x0C;
const PX_IS: u64 = 0x10;
const PX_CMD: u64 = 0x18;
const PX_TFD: u64 = 0x20;
const PX_SIG: u64 = 0x24;
const PX_SSTS: u64 = 0x28;
const PX_SERR: u64 = 0x30;
const PX_CI: u64 = 0x38;

const SATA_SIG_ATA: u32 = 0x0000_0101;
const ATA_CMD_IDENTIFY: u8 = 0xEC;
const ATA_CMD_READ_DMA_EXT: u8 = 0x25;
const ATA_CMD_WRITE_DMA_EXT: u8 = 0x35;
const ATA_CMD_FLUSH_CACHE_EXT: u8 = 0xEA;

/// Metadata for the active AHCI SATA disk.
#[derive(Clone, Copy)]
pub struct DiskInfo {
    pub port: usize,
    pub sectors: u64,
    pub model: [u8; 40],
}

impl DiskInfo {
    /// Returns the trimmed ASCII model name string.
    pub fn model_str(&self) -> &str {
        core::str::from_utf8(&self.model)
            .unwrap_or("SATA Disk")
            .trim_end()
    }
}

#[repr(C)]
struct HbaCmdHeader {
    flags: u16,
    prdtl: u16,
    prdbc: u32,
    ctba: u32,
    ctbau: u32,
    reserved: [u32; 4],
}

#[repr(C)]
struct HbaPrdtEntry {
    dba: u32,
    dbau: u32,
    reserved: u32,
    dbc: u32,
}

struct AhciPortState {
    port_base: u64,
    ctrl_phys: u64,
    dma_phys: [u64; AHCI_DMA_PAGES],
    dma_pages: usize,
    cmd_slot: u8,
    info: DiskInfo,
}

impl AhciPortState {
    #[inline]
    fn max_chunk_sectors(&self) -> u16 {
        (self.dma_pages as u16).saturating_mul(AHCI_SECTORS_PER_PAGE)
    }

    fn release_frames(&mut self) {
        stop_port(self.port_base);
        pmm::free_frame(self.ctrl_phys);
        for i in 0..self.dma_pages {
            if self.dma_phys[i] != 0 {
                pmm::free_frame(self.dma_phys[i]);
                self.dma_phys[i] = 0;
            }
        }
        self.dma_pages = 0;
    }
}

struct AhciController {
    disks: [Option<AhciPortState>; MAX_AHCI_DISKS],
    count: usize,
}

impl AhciController {
    fn new() -> Self {
        Self {
            disks: [const { None }; MAX_AHCI_DISKS],
            count: 0,
        }
    }

    #[inline]
    fn disk(&self, slot: usize) -> Option<&AhciPortState> {
        if slot >= MAX_AHCI_DISKS {
            return None;
        }
        self.disks[slot].as_ref()
    }

    fn release_all(&mut self) {
        for slot in &mut self.disks {
            if let Some(mut st) = slot.take() {
                st.release_frames();
            }
        }
        self.count = 0;
    }
}

struct AhciLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<AhciController>>,
}

unsafe impl Sync for AhciLock {}

static AHCI: AhciLock = AhciLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct IrqGuard<'a> {
    lock: &'a AhciLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a AhciLock) -> Self {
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

    #[inline]
    fn inner_mut(&mut self) -> &mut Option<AhciController> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[inline]
unsafe fn mmio_read(addr: u64) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

#[inline]
unsafe fn mmio_write(addr: u64, val: u32) {
    unsafe { write_volatile(addr as *mut u32, val) }
}

fn stop_port(port_base: u64) {
    unsafe {
        let mut cmd = mmio_read(port_base + PX_CMD);
        cmd &= !(1 << 0);
        cmd &= !(1 << 4);
        mmio_write(port_base + PX_CMD, cmd);

        for _ in 0..500_000 {
            let cur = mmio_read(port_base + PX_CMD);
            if (cur & ((1 << 14) | (1 << 15))) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

fn start_port(port_base: u64) {
    unsafe {
        for _ in 0..500_000 {
            if (mmio_read(port_base + PX_CMD) & (1 << 15)) == 0 {
                break;
            }
            core::hint::spin_loop();
        }
        let cmd = mmio_read(port_base + PX_CMD);
        mmio_write(port_base + PX_CMD, cmd | (1 << 4));
        let cmd2 = mmio_read(port_base + PX_CMD);
        mmio_write(port_base + PX_CMD, cmd2 | (1 << 0));
    }
}

fn wait_port_ready(port_base: u64) -> bool {
    unsafe {
        for _ in 0..1_000_000 {
            let tfd = mmio_read(port_base + PX_TFD);
            if (tfd & 0x88) == 0 {
                return true;
            }
            core::hint::spin_loop();
        }
    }
    false
}

fn issue_dma_cmd(
    port_base: u64,
    ctrl_phys: u64,
    dma_phys: &[u64],
    cmd_slot: u8,
    ata_cmd: u8,
    lba: u64,
    sectors: u16,
    is_write: bool,
) -> Result<(), &'static str> {
    let is_flush = ata_cmd == ATA_CMD_FLUSH_CACHE_EXT;
    let max_sectors = (dma_phys.len().min(AHCI_DMA_PAGES) as u16).saturating_mul(AHCI_SECTORS_PER_PAGE);
    if !is_flush && (sectors == 0 || sectors > max_sectors) {
        return Err("Invalid AHCI sector chunk count");
    }

    if !wait_port_ready(port_base) {
        return Err("AHCI port timed out waiting for ready");
    }

    let hhdm = vmm::hhdm_offset();
    let ctrl_virt = (ctrl_phys + hhdm) as *mut u8;
    let slot_idx = (cmd_slot as usize) & 0x1F;
    let slot_bit = 1u32 << slot_idx;

    unsafe {
        mmio_write(port_base + PX_IS, 0xFFFF_FFFF);

        let flags = if is_write && !is_flush {
            5 | (1 << 6)
        } else {
            5
        };
        let total_bytes = (sectors as usize) * 512;
        let prdtl = if is_flush {
            0u16
        } else {
            total_bytes.div_ceil(4096) as u16
        };

        let cmd_hdr = (ctrl_virt as *mut HbaCmdHeader).add(slot_idx);
        write_volatile(
            cmd_hdr,
            HbaCmdHeader {
                flags,
                prdtl,
                prdbc: 0,
                ctba: ((ctrl_phys + 0x800) & 0xFFFF_FFFF) as u32,
                ctbau: ((ctrl_phys + 0x800) >> 32) as u32,
                reserved: [0; 4],
            },
        );

        let ct_virt = ctrl_virt.add(0x800);
        write_bytes(ct_virt, 0, 0x80 + (AHCI_DMA_PAGES * core::mem::size_of::<HbaPrdtEntry>()));

        let cfis = ct_virt;
        *cfis.add(0) = 0x27; // Host-to-Device Register FIS
        *cfis.add(1) = 0x80; // Command bit
        *cfis.add(2) = ata_cmd;
        if !is_flush {
            *cfis.add(4) = (lba & 0xFF) as u8;
            *cfis.add(5) = ((lba >> 8) & 0xFF) as u8;
            *cfis.add(6) = ((lba >> 16) & 0xFF) as u8;
            *cfis.add(7) = if ata_cmd == ATA_CMD_IDENTIFY { 0x00 } else { 0x40 };
            *cfis.add(8) = ((lba >> 24) & 0xFF) as u8;
            *cfis.add(9) = ((lba >> 32) & 0xFF) as u8;
            *cfis.add(10) = ((lba >> 40) & 0xFF) as u8;
            *cfis.add(12) = (sectors & 0xFF) as u8;
            *cfis.add(13) = ((sectors >> 8) & 0xFF) as u8;

            let prdt_base = ct_virt.add(0x80) as *mut HbaPrdtEntry;
            let mut rem_bytes = total_bytes;
            for idx in 0..(prdtl as usize) {
                let seg_bytes = rem_bytes.min(4096) as u32;
                let phys = dma_phys[idx];
                write_volatile(
                    prdt_base.add(idx),
                    HbaPrdtEntry {
                        dba: (phys & 0xFFFF_FFFF) as u32,
                        dbau: (phys >> 32) as u32,
                        reserved: 0,
                        dbc: (seg_bytes - 1) & 0x003F_FFFF,
                    },
                );
                rem_bytes -= seg_bytes as usize;
            }
        } else {
            *cfis.add(7) = 0x40;
        }

        fence(Ordering::Release);
        mmio_write(port_base + PX_CI, slot_bit);

        for _ in 0..4_000_000 {
            let is = mmio_read(port_base + PX_IS);
            if (is & (1 << 30)) != 0 {
                return Err("AHCI task file error");
            }
            if (mmio_read(port_base + PX_CI) & slot_bit) == 0 {
                fence(Ordering::Acquire);
                let tfd = mmio_read(port_base + PX_TFD);
                if (tfd & 0x01) != 0 {
                    return Err("AHCI command error");
                }
                return Ok(());
            }
            core::hint::spin_loop();
        }
    }

    Err("AHCI command timed out")
}

fn init_sata_port(port: usize, port_base: u64) -> Option<AhciPortState> {
    stop_port(port_base);

    let ctrl_phys = pmm::alloc_frame()?;
    let mut dma_phys = [0u64; AHCI_DMA_PAGES];
    let mut dma_pages = 0usize;
    for slot in dma_phys.iter_mut() {
        match pmm::alloc_frame() {
            Some(frame) => {
                *slot = frame;
                dma_pages += 1;
            }
            None => break,
        }
    }
    if dma_pages == 0 {
        pmm::free_frame(ctrl_phys);
        return None;
    }

    let hhdm = vmm::hhdm_offset();
    unsafe {
        write_bytes((ctrl_phys + hhdm) as *mut u8, 0, 4096);
        for &phys in &dma_phys[..dma_pages] {
            write_bytes((phys + hhdm) as *mut u8, 0, 4096);
        }

        mmio_write(port_base + PX_CLB, (ctrl_phys & 0xFFFF_FFFF) as u32);
        mmio_write(port_base + PX_CLBU, (ctrl_phys >> 32) as u32);
        mmio_write(port_base + PX_FB, ((ctrl_phys + 0x400) & 0xFFFF_FFFF) as u32);
        mmio_write(port_base + PX_FBU, ((ctrl_phys + 0x400) >> 32) as u32);
        mmio_write(port_base + PX_IS, 0xFFFF_FFFF);
        mmio_write(port_base + PX_SERR, 0xFFFF_FFFF);
    }

    start_port(port_base);

    if issue_dma_cmd(
        port_base,
        ctrl_phys,
        &dma_phys[..dma_pages],
        0,
        ATA_CMD_IDENTIFY,
        0,
        1,
        false,
    )
    .is_err()
    {
        stop_port(port_base);
        pmm::free_frame(ctrl_phys);
        for &phys in &dma_phys[..dma_pages] {
            pmm::free_frame(phys);
        }
        return None;
    }

    let mut id_buf = [0u8; 512];
    unsafe {
        copy_nonoverlapping((dma_phys[0] + hhdm) as *const u8, id_buf.as_mut_ptr(), 512);
    }

    let lba48 = u64::from_le_bytes([
        id_buf[200], id_buf[201], id_buf[202], id_buf[203], id_buf[204], id_buf[205],
        id_buf[206], id_buf[207],
    ]);
    let sectors = if lba48 != 0 {
        lba48
    } else {
        u32::from_le_bytes([id_buf[120], id_buf[121], id_buf[122], id_buf[123]]) as u64
    };

    let mut model = [b' '; 40];
    for word in 0..20 {
        let hi = id_buf[54 + word * 2 + 1];
        let lo = id_buf[54 + word * 2];
        model[word * 2] = if (0x20..=0x7E).contains(&hi) { hi } else { b' ' };
        model[word * 2 + 1] = if (0x20..=0x7E).contains(&lo) { lo } else { b' ' };
    }

    Some(AhciPortState {
        port_base,
        ctrl_phys,
        dma_phys,
        dma_pages,
        cmd_slot: 0,
        info: DiskInfo {
            port,
            sectors,
            model,
        },
    })
}

/// Probes PCI for an AHCI SATA controller, initializes up to [`MAX_AHCI_DISKS`] active SATA disks
/// across ports `0..32`, runs `IDENTIFY` on each, and returns slot 0 metadata if present.
pub fn init() -> Option<DiskInfo> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.class_code == 0x01 && d.subclass == 0x06 && d.prog_if == 0x01)?;

    let bar5_raw = dev.bar5 & !0xF;
    if bar5_raw == 0 {
        return None;
    }

    let cmd = pci::read_u32(dev.bus, dev.device, dev.function, 0x04);
    pci::write_u32(dev.bus, dev.device, dev.function, 0x04, cmd | 0x06);

    let bar5_phys = (bar5_raw & 0xFFFF_F000) as u64;
    let bar5_off = (bar5_raw & 0x0FFF) as u64;
    let mmio_flags = vmm::PRESENT | vmm::WRITABLE | vmm::WRITE_THROUGH | vmm::CACHE_DISABLE;
    let mmio_pages = (bar5_off + PORT_BASE_OFF + 32 * PORT_STRIDE).div_ceil(4096);

    for page in 0..mmio_pages {
        let virt = AHCI_MMIO_VIRT + page * 4096;
        if vmm::translate(virt).is_none()
            && vmm::map_page(virt, bar5_phys + page * 4096, mmio_flags).is_err()
        {
            return None;
        }
    }

    let abar = AHCI_MMIO_VIRT + bar5_off;
    unsafe {
        let ghc = mmio_read(abar + HBA_GHC);
        mmio_write(abar + HBA_GHC, ghc | (1 << 31));
    }

    let pi = unsafe { mmio_read(abar + HBA_PI) };
    let mut ctrl = AhciController::new();

    for port in 0..32usize {
        if ctrl.count >= MAX_AHCI_DISKS {
            break;
        }
        if (pi & (1 << port)) == 0 {
            continue;
        }
        let port_base = abar + PORT_BASE_OFF + (port as u64) * PORT_STRIDE;
        let ssts = unsafe { mmio_read(port_base + PX_SSTS) };
        let det = ssts & 0x0F;
        let ipm = (ssts >> 8) & 0x0F;
        let sig = unsafe { mmio_read(port_base + PX_SIG) };

        if det == 3 && ipm == 1 && sig == SATA_SIG_ATA {
            if let Some(st) = init_sata_port(port, port_base) {
                ctrl.disks[ctrl.count] = Some(st);
                ctrl.count += 1;
            }
        }
    }

    let primary_info = ctrl.disk(0).map(|st| st.info);
    let mut guard = IrqGuard::acquire(&AHCI);
    if let Some(mut old) = guard.inner_mut().take() {
        old.release_all();
    }
    if ctrl.count > 0 {
        *guard.inner_mut() = Some(ctrl);
    }

    primary_info
}

/// Returns the number of initialized AHCI SATA disks (`0..=MAX_AHCI_DISKS`).
pub fn disk_count() -> usize {
    let mut guard = IrqGuard::acquire(&AHCI);
    guard.inner_mut().as_ref().map_or(0, |c| c.count)
}

/// Returns information about the AHCI SATA disk at `slot` (`0..MAX_AHCI_DISKS`), if present.
pub fn disk_info_at(slot: usize) -> Option<DiskInfo> {
    let mut guard = IrqGuard::acquire(&AHCI);
    guard
        .inner_mut()
        .as_ref()
        .and_then(|c| c.disk(slot))
        .map(|st| st.info)
}

/// Returns information about the primary AHCI SATA disk (slot 0) if present.
pub fn disk_info() -> Option<DiskInfo> {
    disk_info_at(0)
}

/// Reads `count` 512-byte sectors starting at `lba` from AHCI disk `slot` into `buf` via DMA.
pub fn read_sectors_at(
    slot: usize,
    lba: u64,
    count: u16,
    buf: &mut [u8],
) -> Result<(), &'static str> {
    let needed = (count as usize) * 512;
    if buf.len() < needed {
        return Err("Destination buffer smaller than requested sector read");
    }
    if count == 0 {
        return Ok(());
    }

    let mut guard = IrqGuard::acquire(&AHCI);
    let state = guard
        .inner_mut()
        .as_ref()
        .and_then(|c| c.disk(slot))
        .ok_or("No AHCI disk active")?;

    if lba.saturating_add(count as u64) > state.info.sectors {
        return Err("Sector read beyond disk capacity");
    }

    let hhdm = vmm::hhdm_offset();
    let max_chunk = state.max_chunk_sectors();
    let mut remaining = count;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(max_chunk);
        issue_dma_cmd(
            state.port_base,
            state.ctrl_phys,
            &state.dma_phys[..state.dma_pages],
            state.cmd_slot,
            ATA_CMD_READ_DMA_EXT,
            cur_lba,
            chunk,
            false,
        )?;
        let mut bytes_left = (chunk as usize) * 512;
        let mut page_idx = 0usize;
        while bytes_left > 0 {
            let take = bytes_left.min(4096);
            unsafe {
                copy_nonoverlapping(
                    (state.dma_phys[page_idx] + hhdm) as *const u8,
                    buf.as_mut_ptr().add(offset),
                    take,
                );
            }
            offset += take;
            bytes_left -= take;
            page_idx += 1;
        }
        remaining -= chunk;
        cur_lba += chunk as u64;
    }

    Ok(())
}

/// Reads `count` 512-byte sectors starting at `lba` from the primary AHCI disk (slot 0) into `buf`.
pub fn read_sectors(lba: u64, count: u16, buf: &mut [u8]) -> Result<(), &'static str> {
    read_sectors_at(0, lba, count, buf)
}

/// Writes `count` 512-byte sectors from `buf` starting at `lba` to AHCI disk `slot` and flushes cache.
pub fn write_sectors_at(
    slot: usize,
    lba: u64,
    count: u16,
    buf: &[u8],
) -> Result<(), &'static str> {
    let needed = (count as usize) * 512;
    if buf.len() < needed {
        return Err("Source buffer smaller than requested sector write");
    }
    if count == 0 {
        return Ok(());
    }

    let mut guard = IrqGuard::acquire(&AHCI);
    let state = guard
        .inner_mut()
        .as_ref()
        .and_then(|c| c.disk(slot))
        .ok_or("No AHCI disk active")?;

    if lba.saturating_add(count as u64) > state.info.sectors {
        return Err("Sector write beyond disk capacity");
    }

    let hhdm = vmm::hhdm_offset();
    let max_chunk = state.max_chunk_sectors();
    let mut remaining = count;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(max_chunk);
        let mut bytes_left = (chunk as usize) * 512;
        let mut page_idx = 0usize;
        while bytes_left > 0 {
            let take = bytes_left.min(4096);
            unsafe {
                copy_nonoverlapping(
                    buf.as_ptr().add(offset),
                    (state.dma_phys[page_idx] + hhdm) as *mut u8,
                    take,
                );
            }
            offset += take;
            bytes_left -= take;
            page_idx += 1;
        }
        issue_dma_cmd(
            state.port_base,
            state.ctrl_phys,
            &state.dma_phys[..state.dma_pages],
            state.cmd_slot,
            ATA_CMD_WRITE_DMA_EXT,
            cur_lba,
            chunk,
            true,
        )?;
        remaining -= chunk;
        cur_lba += chunk as u64;
    }

    issue_dma_cmd(
        state.port_base,
        state.ctrl_phys,
        &state.dma_phys[..state.dma_pages],
        state.cmd_slot,
        ATA_CMD_FLUSH_CACHE_EXT,
        0,
        0,
        false,
    )?;

    Ok(())
}

/// Writes `count` 512-byte sectors from `buf` starting at `lba` to the primary AHCI disk (slot 0).
pub fn write_sectors(lba: u64, count: u16, buf: &[u8]) -> Result<(), &'static str> {
    write_sectors_at(0, lba, count, buf)
}
