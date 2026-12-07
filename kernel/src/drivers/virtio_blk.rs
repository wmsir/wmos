//! VirtIO 1.0 Modern PCI Block Storage driver (`0x1AF4:0x1001` transitional / `0x1042` modern).
//!
//! Enables native paravirtualized block disk I/O and FAT32 root mounting on KVM/QEMU,
//! AWS EC2, Google Cloud Platform, and Alibaba Cloud virtual machines.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, Ordering};

use crate::arch::cpu;
use crate::drivers::pci;
use crate::drivers::virtio::{
    SplitVirtqueue, VirtioTransport, VirtqDesc, VIRTQ_DESC_F_NEXT, VIRTQ_DESC_F_WRITE,
    VIRTIO_PCI_VENDOR,
};
use crate::mem::{pmm, vmm};

const VIRTIO_BLK_MMIO_VIRT: u64 = 0xFFFF_B005_0000_0000;

const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
const VIRTIO_BLK_T_IN: u32 = 0;
const VIRTIO_BLK_T_OUT: u32 = 1;
const VIRTIO_BLK_T_FLUSH: u32 = 4;
const VIRTIO_BLK_S_OK: u8 = 0;

/// Metadata for an initialized VirtIO-Blk storage device.
#[derive(Clone, Copy)]
pub struct VirtioBlkInfo {
    pub sectors: u64,
    pub device_id: u16,
    pub has_flush: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtioBlkReqHeader {
    req_type: u32,
    reserved: u32,
    sector: u64,
}

struct VirtioBlkState {
    #[allow(dead_code)]
    transport: VirtioTransport,
    vq: SplitVirtqueue,
    req_phys: u64,
    dma_phys: u64,
    info: VirtioBlkInfo,
}

struct VirtioBlkLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<VirtioBlkState>>,
}

unsafe impl Sync for VirtioBlkLock {}

static VIRTIO_BLK: VirtioBlkLock = VirtioBlkLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct IrqGuard<'a> {
    lock: &'a VirtioBlkLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a VirtioBlkLock) -> Self {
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
    fn inner_mut(&mut self) -> &mut Option<VirtioBlkState> {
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

/// Probes the PCI bus for a VirtIO 1.0 Block device (`0x1AF4:0x1001` or `0x1042`).
pub fn init() -> Option<VirtioBlkInfo> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.vendor_id == VIRTIO_PCI_VENDOR && (d.device_id == 0x1001 || d.device_id == 0x1042))?;

    let transport = VirtioTransport::probe(&dev, VIRTIO_BLK_MMIO_VIRT)?;
    let negotiated = transport.negotiate_features(VIRTIO_BLK_F_FLUSH)?;
    let has_flush = (negotiated & VIRTIO_BLK_F_FLUSH) != 0;

    let vq = transport.setup_queue(0, 64)?;

    let req_phys = pmm::alloc_frame()?;
    let dma_phys = pmm::alloc_frame()?;
    let hhdm = vmm::hhdm_offset();
    unsafe {
        write_bytes((req_phys + hhdm) as *mut u8, 0, 4096);
        write_bytes((dma_phys + hhdm) as *mut u8, 0, 4096);
    }

    transport.mark_driver_ok();

    let cap_lo = unsafe { read_volatile(transport.device_virt as *const u32) };
    let cap_hi = unsafe { read_volatile((transport.device_virt + 4) as *const u32) };
    let sectors = ((cap_hi as u64) << 32) | (cap_lo as u64);
    if sectors == 0 {
        return None;
    }

    let info = VirtioBlkInfo {
        sectors,
        device_id: dev.device_id,
        has_flush,
    };

    let mut guard = IrqGuard::acquire(&VIRTIO_BLK);
    *guard.inner_mut() = Some(VirtioBlkState {
        transport,
        vq,
        req_phys,
        dma_phys,
        info,
    });
    Some(info)
}

/// Returns [`VirtioBlkInfo`] if a VirtIO Block disk is active.
pub fn disk_info() -> Option<VirtioBlkInfo> {
    let mut guard = IrqGuard::acquire(&VIRTIO_BLK);
    guard.inner_mut().as_ref().map(|s| s.info)
}

fn issue_rw(
    state: &mut VirtioBlkState,
    req_type: u32,
    sector: u64,
    byte_len: u32,
    device_writes_data: bool,
) -> Result<(), &'static str> {
    let hhdm = vmm::hhdm_offset();
    let hdr_ptr = (state.req_phys + hhdm) as *mut VirtioBlkReqHeader;
    let status_ptr = (state.req_phys + 64 + hhdm) as *mut u8;

    unsafe {
        write_volatile(
            hdr_ptr,
            VirtioBlkReqHeader {
                req_type,
                reserved: 0,
                sector,
            },
        );
        write_volatile(status_ptr, 0xFF);
    }

    state.vq.set_desc(
        0,
        VirtqDesc {
            addr: state.req_phys,
            len: 16,
            flags: VIRTQ_DESC_F_NEXT,
            next: 1,
        },
    );

    if byte_len > 0 {
        let data_flags = if device_writes_data {
            VIRTQ_DESC_F_NEXT | VIRTQ_DESC_F_WRITE
        } else {
            VIRTQ_DESC_F_NEXT
        };
        state.vq.set_desc(
            1,
            VirtqDesc {
                addr: state.dma_phys,
                len: byte_len,
                flags: data_flags,
                next: 2,
            },
        );
        state.vq.set_desc(
            2,
            VirtqDesc {
                addr: state.req_phys + 64,
                len: 1,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );
    } else {
        state.vq.set_desc(
            1,
            VirtqDesc {
                addr: state.req_phys + 64,
                len: 1,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );
    }

    state.vq.push_avail(0);
    state.vq.notify();

    for _ in 0..8_000_000 {
        if state.vq.pop_used().is_some() {
            fence(Ordering::Acquire);
            let st = unsafe { read_volatile(status_ptr) };
            return if st == VIRTIO_BLK_S_OK {
                Ok(())
            } else {
                Err("VirtIO-Blk request returned I/O error status")
            };
        }
        core::hint::spin_loop();
    }

    Err("VirtIO-Blk request timed out")
}

/// Reads `count` 512-byte sectors starting at `lba` via VirtIO-Blk DMA.
pub fn read_sectors(lba: u64, count: u16, buf: &mut [u8]) -> Result<(), &'static str> {
    let needed = (count as usize) * 512;
    if buf.len() < needed {
        return Err("Destination buffer smaller than requested VirtIO-Blk read");
    }
    if count == 0 {
        return Ok(());
    }

    let mut guard = IrqGuard::acquire(&VIRTIO_BLK);
    let state = guard.inner_mut().as_mut().ok_or("No VirtIO-Blk disk active")?;
    if lba.saturating_add(count as u64) > state.info.sectors {
        return Err("VirtIO-Blk read beyond disk capacity");
    }

    let hhdm = vmm::hhdm_offset();
    let mut remaining = count;
    let mut cur_lba = lba;
    let mut offset = 0usize;

    while remaining > 0 {
        let chunk = remaining.min(8);
        let bytes = (chunk as usize) * 512;
        issue_rw(state, VIRTIO_BLK_T_IN, cur_lba, bytes as u32, true)?;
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

/// Writes `count` 512-byte sectors starting at `lba` via VirtIO-Blk DMA and flushes if supported.
pub fn write_sectors(lba: u64, count: u16, buf: &[u8]) -> Result<(), &'static str> {
    let needed = (count as usize) * 512;
    if buf.len() < needed {
        return Err("Source buffer smaller than requested VirtIO-Blk write");
    }
    if count == 0 {
        return Ok(());
    }

    let mut guard = IrqGuard::acquire(&VIRTIO_BLK);
    let state = guard.inner_mut().as_mut().ok_or("No VirtIO-Blk disk active")?;
    if lba.saturating_add(count as u64) > state.info.sectors {
        return Err("VirtIO-Blk write beyond disk capacity");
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
        issue_rw(state, VIRTIO_BLK_T_OUT, cur_lba, bytes as u32, false)?;
        remaining -= chunk;
        cur_lba += chunk as u64;
        offset += bytes;
    }

    if state.info.has_flush {
        let _ = issue_rw(state, VIRTIO_BLK_T_FLUSH, 0, 0, false);
    }

    Ok(())
}
