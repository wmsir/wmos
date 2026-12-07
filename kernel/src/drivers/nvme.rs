//! NVMe 1.4 PCIe Solid-State Drive driver (`class=0x01, subclass=0x08, prog_if=0x02`).
//!
//! Initializes Admin Submission/Completion queues, queries Controller & Namespace 1 Identify,
//! creates I/O Queue Pair #1, and executes synchronous DMA sector reads, writes, and flushes.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, Ordering};

use crate::arch::cpu;
use crate::drivers::pci;
use crate::mem::{pmm, vmm};

const NVME_MMIO_VIRT: u64 = 0xFFFF_B004_0000_0000;
const NVME_MMIO_PAGES: u64 = 4; // 16 KiB (registers + doorbells)

const REG_CAP: u64 = 0x00;
const REG_VS: u64 = 0x08;
const REG_INTMS: u64 = 0x0C;
const REG_CC: u64 = 0x14;
const REG_CSTS: u64 = 0x1C;
const REG_AQA: u64 = 0x24;
const REG_ASQ: u64 = 0x28;
const REG_ACQ: u64 = 0x30;

const ADMIN_CMD_CREATE_IOSQ: u8 = 0x01;
const ADMIN_CMD_CREATE_IOCQ: u8 = 0x05;
const ADMIN_CMD_IDENTIFY: u8 = 0x06;

const NVM_CMD_FLUSH: u8 = 0x00;
const NVM_CMD_WRITE: u8 = 0x01;
const NVM_CMD_READ: u8 = 0x02;

const MAX_Q_DEPTH: usize = 64;

/// Metadata for an initialized NVMe PCIe namespace (`NSID=1`).
#[derive(Clone, Copy)]
pub struct NvmeDiskInfo {
    pub sectors: u64,
    pub lba_bytes: u32,
    pub version_major: u16,
    pub version_minor: u8,
    pub model: [u8; 40],
}

impl NvmeDiskInfo {
    /// Returns the trimmed ASCII controller model string.
    pub fn model_str(&self) -> &str {
        core::str::from_utf8(&self.model)
            .unwrap_or("NVMe SSD")
            .trim_end()
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvmeSqe {
    cdw0: u32,
    nsid: u32,
    rsvd: u64,
    mptr: u64,
    prp1: u64,
    prp2: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
    cdw13: u32,
    cdw14: u32,
    cdw15: u32,
}

impl NvmeSqe {
    const fn zeroed() -> Self {
        Self {
            cdw0: 0,
            nsid: 0,
            rsvd: 0,
            mptr: 0,
            prp1: 0,
            prp2: 0,
            cdw10: 0,
            cdw11: 0,
            cdw12: 0,
            cdw13: 0,
            cdw14: 0,
            cdw15: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct NvmeCqe {
    dw0: u32,
    dw1: u32,
    sq_head: u16,
    sq_id: u16,
    cid: u16,
    status_phase: u16,
}

struct NvmeQueue {
    sq_phys: u64,
    cq_phys: u64,
    sq_db_off: u64,
    cq_db_off: u64,
    depth: usize,
    sq_tail: usize,
    cq_head: usize,
    cq_phase: u16,
    next_cid: u16,
}

impl NvmeQueue {
    fn submit_and_wait(&mut self, mmio: u64, mut sqe: NvmeSqe) -> Result<u32, &'static str> {
        let hhdm = vmm::hhdm_offset();
        let cid = self.next_cid;
        self.next_cid = self.next_cid.wrapping_add(1);
        if self.next_cid == 0 {
            self.next_cid = 1;
        }
        sqe.cdw0 = (sqe.cdw0 & 0x0000_FFFF) | ((cid as u32) << 16);

        let sq_ptr = (self.sq_phys + hhdm) as *mut NvmeSqe;
        unsafe {
            write_volatile(sq_ptr.add(self.sq_tail), sqe);
        }

        self.sq_tail = (self.sq_tail + 1) % self.depth;
        fence(Ordering::SeqCst);
        unsafe {
            mmio_write32(mmio, self.sq_db_off, self.sq_tail as u32);
        }

        let cq_ptr = (self.cq_phys + hhdm) as *const NvmeCqe;
        for _ in 0..8_000_000 {
            fence(Ordering::Acquire);
            let cqe = unsafe { read_volatile(cq_ptr.add(self.cq_head)) };
            if (cqe.status_phase & 1) == self.cq_phase {
                self.cq_head = (self.cq_head + 1) % self.depth;
                if self.cq_head == 0 {
                    self.cq_phase ^= 1;
                }
                fence(Ordering::SeqCst);
                unsafe {
                    mmio_write32(mmio, self.cq_db_off, self.cq_head as u32);
                }
                let status = cqe.status_phase >> 1;
                if status != 0 {
                    return Err("NVMe command failed with hardware error status");
                }
                return Ok(cqe.dw0);
            }
            core::hint::spin_loop();
        }

        Err("NVMe completion queue timed out")
    }
}

struct NvmeState {
    mmio: u64,
    #[allow(dead_code)]
    admin_q: NvmeQueue,
    io_q: NvmeQueue,
    dma_phys: u64,
    info: NvmeDiskInfo,
}

struct NvmeLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<NvmeState>>,
}

unsafe impl Sync for NvmeLock {}

static NVME: NvmeLock = NvmeLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct IrqGuard<'a> {
    lock: &'a NvmeLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a NvmeLock) -> Self {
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
    fn inner_mut(&mut self) -> &mut Option<NvmeState> {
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
unsafe fn mmio_read32(base: u64, off: u64) -> u32 {
    unsafe { read_volatile((base + off) as *const u32) }
}

#[inline]
unsafe fn mmio_write32(base: u64, off: u64, val: u32) {
    unsafe { write_volatile((base + off) as *mut u32, val) }
}

#[inline]
unsafe fn mmio_read64(base: u64, off: u64) -> u64 {
    unsafe { read_volatile((base + off) as *const u64) }
}

#[inline]
unsafe fn mmio_write64(base: u64, off: u64, val: u64) {
    unsafe { write_volatile((base + off) as *mut u64, val) }
}

fn alloc_zero_frame() -> Option<u64> {
    let phys = pmm::alloc_frame()?;
    let virt = (phys + vmm::hhdm_offset()) as *mut u8;
    unsafe {
        write_bytes(virt, 0, 4096);
    }
    Some(phys)
}

/// Probes the PCI bus for an NVMe PCIe controller (`class=0x01, subclass=0x08, prog_if=0x02`).
pub fn init() -> Option<NvmeDiskInfo> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.class_code == 0x01 && d.subclass == 0x08 && d.prog_if == 0x02)?;

    let bar0_phys = pci::read_bar64(dev.bus, dev.device, dev.function, 0) & !0xFFF;
    if bar0_phys == 0 {
        return None;
    }

    pci::enable_mem_and_bus_master(dev.bus, dev.device, dev.function);

    let flags = vmm::PRESENT | vmm::WRITABLE | vmm::CACHE_DISABLE | vmm::WRITE_THROUGH;
    for page in 0..NVME_MMIO_PAGES {
        let virt = NVME_MMIO_VIRT + page * 4096;
        if vmm::translate(virt).is_none() {
            vmm::map_page(virt, bar0_phys + page * 4096, flags).ok()?;
        }
    }

    let mmio = NVME_MMIO_VIRT;
    let cap = unsafe { mmio_read64(mmio, REG_CAP) };
    let vs = unsafe { mmio_read32(mmio, REG_VS) };
    let version_major = ((vs >> 16) & 0xFFFF) as u16;
    let version_minor = ((vs >> 8) & 0xFF) as u8;

    let mqes = ((cap & 0xFFFF) as usize).saturating_add(1);
    let depth = MAX_Q_DEPTH.min(mqes).max(2);
    let dstrd_shift = ((cap >> 32) & 0xF) as u32;
    let dstrd = 4u64 << dstrd_shift;

    // 1. Disable controller and wait for CSTS.RDY == 0.
    let cc = unsafe { mmio_read32(mmio, REG_CC) };
    if (cc & 1) != 0 {
        unsafe {
            mmio_write32(mmio, REG_CC, cc & !1);
        }
    }
    let mut disabled = false;
    for _ in 0..5_000_000 {
        if (unsafe { mmio_read32(mmio, REG_CSTS) } & 1) == 0 {
            disabled = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !disabled {
        return None;
    }

    // 2. Allocate Admin SQ/CQ, I/O SQ/CQ, and 4 KiB DMA bounce buffer.
    let asq_phys = alloc_zero_frame()?;
    let acq_phys = alloc_zero_frame()?;
    let iosq_phys = alloc_zero_frame()?;
    let iocq_phys = alloc_zero_frame()?;
    let dma_phys = alloc_zero_frame()?;

    // 3. Configure Admin queues and enable controller (EN=1, IOSQES=6 -> 64B, IOCQES=4 -> 16B).
    let aqa = (((depth - 1) as u32) << 16) | ((depth - 1) as u32);
    unsafe {
        mmio_write32(mmio, REG_INTMS, 0xFFFF_FFFF);
        mmio_write32(mmio, REG_AQA, aqa);
        mmio_write64(mmio, REG_ASQ, asq_phys);
        mmio_write64(mmio, REG_ACQ, acq_phys);
        fence(Ordering::SeqCst);
        mmio_write32(mmio, REG_CC, (1 << 0) | (6 << 16) | (4 << 20));
    }

    let mut ready = false;
    for _ in 0..5_000_000 {
        let csts = unsafe { mmio_read32(mmio, REG_CSTS) };
        if (csts & 2) != 0 {
            return None; // Controller Fatal Status
        }
        if (csts & 1) != 0 {
            ready = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !ready {
        return None;
    }

    let mut admin_q = NvmeQueue {
        sq_phys: asq_phys,
        cq_phys: acq_phys,
        sq_db_off: 0x1000,
        cq_db_off: 0x1000 + dstrd,
        depth,
        sq_tail: 0,
        cq_head: 0,
        cq_phase: 1,
        next_cid: 1,
    };

    // 4. Identify Controller (CNS=1) for model string.
    let mut id_ctrl = NvmeSqe::zeroed();
    id_ctrl.cdw0 = ADMIN_CMD_IDENTIFY as u32;
    id_ctrl.prp1 = dma_phys;
    id_ctrl.cdw10 = 1;
    admin_q.submit_and_wait(mmio, id_ctrl).ok()?;

    let hhdm = vmm::hhdm_offset();
    let dma_slice = unsafe { core::slice::from_raw_parts((dma_phys + hhdm) as *const u8, 4096) };
    let mut model = [b' '; 40];
    for (i, dst) in model.iter_mut().enumerate() {
        let ch = dma_slice[24 + i];
        *dst = if ch >= 0x20 && ch <= 0x7E { ch } else { b' ' };
    }

    // 5. Identify Namespace 1 (CNS=0, NSID=1) for capacity and LBA size.
    unsafe {
        write_bytes((dma_phys + hhdm) as *mut u8, 0, 4096);
    }
    let mut id_ns = NvmeSqe::zeroed();
    id_ns.cdw0 = ADMIN_CMD_IDENTIFY as u32;
    id_ns.nsid = 1;
    id_ns.prp1 = dma_phys;
    id_ns.cdw10 = 0;
    admin_q.submit_and_wait(mmio, id_ns).ok()?;

    let dma_slice = unsafe { core::slice::from_raw_parts((dma_phys + hhdm) as *const u8, 4096) };
    let sectors = u64::from_le_bytes([
        dma_slice[0],
        dma_slice[1],
        dma_slice[2],
        dma_slice[3],
        dma_slice[4],
        dma_slice[5],
        dma_slice[6],
        dma_slice[7],
    ]);
    let flbas = (dma_slice[26] & 0x0F) as usize;
    let lbads = dma_slice[128 + flbas * 4 + 2] as u32;
    let lba_bytes = 1u32.checked_shl(lbads).unwrap_or(512);
    if sectors == 0 || lba_bytes != 512 {
        return None;
    }

    // 6. Create I/O Completion Queue #1 (PC=1, IEN=0).
    let mut mk_cq = NvmeSqe::zeroed();
    mk_cq.cdw0 = ADMIN_CMD_CREATE_IOCQ as u32;
    mk_cq.prp1 = iocq_phys;
    mk_cq.cdw10 = (((depth - 1) as u32) << 16) | 1;
    mk_cq.cdw11 = 1;
    admin_q.submit_and_wait(mmio, mk_cq).ok()?;

    // 7. Create I/O Submission Queue #1 bound to CQ #1 (PC=1, CQID=1).
    let mut mk_sq = NvmeSqe::zeroed();
    mk_sq.cdw0 = ADMIN_CMD_CREATE_IOSQ as u32;
    mk_sq.prp1 = iosq_phys;
    mk_sq.cdw10 = (((depth - 1) as u32) << 16) | 1;
    mk_sq.cdw11 = (1 << 16) | 1;
    admin_q.submit_and_wait(mmio, mk_sq).ok()?;

    let io_q = NvmeQueue {
        sq_phys: iosq_phys,
        cq_phys: iocq_phys,
        sq_db_off: 0x1000 + 2 * dstrd,
        cq_db_off: 0x1000 + 3 * dstrd,
        depth,
        sq_tail: 0,
        cq_head: 0,
        cq_phase: 1,
        next_cid: 1,
    };

    let info = NvmeDiskInfo {
        sectors,
        lba_bytes,
        version_major,
        version_minor,
        model,
    };

    let mut guard = IrqGuard::acquire(&NVME);
    *guard.inner_mut() = Some(NvmeState {
        mmio,
        admin_q,
        io_q,
        dma_phys,
        info,
    });
    Some(info)
}

/// Returns [`NvmeDiskInfo`] if an NVMe PCIe namespace is active.
pub fn disk_info() -> Option<NvmeDiskInfo> {
    let mut guard = IrqGuard::acquire(&NVME);
    guard.inner_mut().as_ref().map(|s| s.info)
}

/// Reads `count` 512-byte sectors starting at `lba` via NVMe I/O Queue #1 DMA.
pub fn read_sectors(lba: u64, count: u16, buf: &mut [u8]) -> Result<(), &'static str> {
    let needed = (count as usize) * 512;
    if buf.len() < needed {
        return Err("Destination buffer smaller than requested NVMe read");
    }
    if count == 0 {
        return Ok(());
    }

    let mut guard = IrqGuard::acquire(&NVME);
    let state = guard.inner_mut().as_mut().ok_or("No NVMe disk active")?;
    if lba.saturating_add(count as u64) > state.info.sectors {
        return Err("NVMe read beyond namespace capacity");
    }

    let hhdm = vmm::hhdm_offset();
    let mut remaining = count;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(8); // up to 4096 bytes = 1 physical page (PRP1 only)
        let mut sqe = NvmeSqe::zeroed();
        sqe.cdw0 = NVM_CMD_READ as u32;
        sqe.nsid = 1;
        sqe.prp1 = state.dma_phys;
        sqe.cdw10 = (cur_lba & 0xFFFF_FFFF) as u32;
        sqe.cdw11 = (cur_lba >> 32) as u32;
        sqe.cdw12 = (chunk - 1) as u32;

        state.io_q.submit_and_wait(state.mmio, sqe)?;

        let bytes = (chunk as usize) * 512;
        unsafe {
            copy_nonoverlapping(
                (state.dma_phys + hhdm) as *const u8,
                buf.as_mut_ptr().add(offset),
                bytes,
            );
        }
        remaining -= chunk;
        cur_lba += chunk as u64;
        offset += bytes;
    }

    Ok(())
}

/// Writes `count` 512-byte sectors starting at `lba` via NVMe I/O Queue #1 DMA and issues `FLUSH`.
pub fn write_sectors(lba: u64, count: u16, buf: &[u8]) -> Result<(), &'static str> {
    let needed = (count as usize) * 512;
    if buf.len() < needed {
        return Err("Source buffer smaller than requested NVMe write");
    }
    if count == 0 {
        return Ok(());
    }

    let mut guard = IrqGuard::acquire(&NVME);
    let state = guard.inner_mut().as_mut().ok_or("No NVMe disk active")?;
    if lba.saturating_add(count as u64) > state.info.sectors {
        return Err("NVMe write beyond namespace capacity");
    }

    let hhdm = vmm::hhdm_offset();
    let mut remaining = count;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(8);
        let bytes = (chunk as usize) * 512;
        unsafe {
            copy_nonoverlapping(
                buf.as_ptr().add(offset),
                (state.dma_phys + hhdm) as *mut u8,
                bytes,
            );
        }
        fence(Ordering::Release);

        let mut sqe = NvmeSqe::zeroed();
        sqe.cdw0 = NVM_CMD_WRITE as u32;
        sqe.nsid = 1;
        sqe.prp1 = state.dma_phys;
        sqe.cdw10 = (cur_lba & 0xFFFF_FFFF) as u32;
        sqe.cdw11 = (cur_lba >> 32) as u32;
        sqe.cdw12 = (chunk - 1) as u32;

        state.io_q.submit_and_wait(state.mmio, sqe)?;

        remaining -= chunk;
        cur_lba += chunk as u64;
        offset += bytes;
    }

    let mut flush = NvmeSqe::zeroed();
    flush.cdw0 = NVM_CMD_FLUSH as u32;
    flush.nsid = 1;
    state.io_q.submit_and_wait(state.mmio, flush)?;

    Ok(())
}
