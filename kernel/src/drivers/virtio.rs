//! VirtIO 1.0 Modern PCI transport (`cap_id = 0x09`) and Split Virtqueue engine.
//!
//! Shared by [`super::virtio_blk`] and [`super::virtio_net`] for cloud hypervisors
//! (QEMU/KVM, AWS Nitro/EC2, GCP Compute Engine, Alibaba Cloud ECS).

use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, Ordering};

use crate::drivers::pci::{self, PciDevice};
use crate::mem::{pmm, vmm};

pub const VIRTIO_PCI_VENDOR: u16 = 0x1AF4;

pub const VIRTIO_STATUS_ACK: u8 = 1;
pub const VIRTIO_STATUS_DRIVER: u8 = 2;
pub const VIRTIO_STATUS_DRIVER_OK: u8 = 4;
pub const VIRTIO_STATUS_FEATURES_OK: u8 = 8;

pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;

pub const VIRTQ_DESC_F_NEXT: u16 = 1;
pub const VIRTQ_DESC_F_WRITE: u16 = 2;

const CAP_TYPE_COMMON: u8 = 1;
const CAP_TYPE_NOTIFY: u8 = 2;
const CAP_TYPE_ISR: u8 = 3;
const CAP_TYPE_DEVICE: u8 = 4;

// virtio_pci_common_cfg offsets (VirtIO 1.0 §4.1.4.3)
const COMMON_DEV_FEAT_SEL: u64 = 0x00;
const COMMON_DEV_FEAT: u64 = 0x04;
const COMMON_DRV_FEAT_SEL: u64 = 0x08;
const COMMON_DRV_FEAT: u64 = 0x0C;
const COMMON_STATUS: u64 = 0x14;
const COMMON_Q_SELECT: u64 = 0x16;
const COMMON_Q_SIZE: u64 = 0x18;
const COMMON_Q_MSIX_VEC: u64 = 0x1A;
const COMMON_Q_ENABLE: u64 = 0x1C;
const COMMON_Q_NOTIFY_OFF: u64 = 0x1E;
const COMMON_Q_DESC_LO: u64 = 0x20;
const COMMON_Q_DESC_HI: u64 = 0x24;
const COMMON_Q_DRIVER_LO: u64 = 0x28;
const COMMON_Q_DRIVER_HI: u64 = 0x2C;
const COMMON_Q_DEVICE_LO: u64 = 0x30;
const COMMON_Q_DEVICE_HI: u64 = 0x34;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VirtqDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct VirtqUsedElem {
    pub id: u32,
    pub len: u32,
}

/// Mapped VirtIO 1.0 Modern PCI MMIO configuration regions.
pub struct VirtioTransport {
    pub common_virt: u64,
    pub notify_virt: u64,
    pub notify_off_mul: u32,
    #[allow(dead_code)]
    pub isr_virt: u64,
    pub device_virt: u64,
}

/// Configured VirtIO 1.0 Split Virtqueue (`qsize <= 64`).
pub struct SplitVirtqueue {
    pub queue_idx: u16,
    pub qsize: u16,
    pub desc_phys: u64,
    pub avail_phys: u64,
    pub used_phys: u64,
    pub notify_virt: u64,
    pub avail_idx: u16,
    pub last_used_idx: u16,
}

fn map_region(
    virt_cursor: &mut u64,
    virt_end: u64,
    phys_addr: u64,
    len: u32,
) -> Option<u64> {
    let phys_page = phys_addr & !0xFFF;
    let page_off = phys_addr & 0xFFF;
    let span = page_off + (len.max(64).min(16384) as u64);
    let pages = (span + 4095) / 4096;
    if *virt_cursor + pages * 4096 > virt_end {
        return None;
    }

    let base_virt = *virt_cursor;
    let flags = vmm::PRESENT | vmm::WRITABLE | vmm::CACHE_DISABLE | vmm::WRITE_THROUGH;
    for p in 0..pages {
        let v = base_virt + p * 4096;
        if vmm::translate(v).is_none() {
            vmm::map_page(v, phys_page + p * 4096, flags).ok()?;
        }
    }
    *virt_cursor += pages * 4096;
    Some(base_virt + page_off)
}

#[derive(Clone, Copy)]
struct CapLoc {
    bar: u8,
    offset: u32,
    length: u32,
}

impl VirtioTransport {
    /// Discovers VirtIO 1.0 PCI capabilities and maps their MMIO regions into `[virt_base, virt_base + 64 KiB)`.
    pub fn probe(dev: &PciDevice, virt_base: u64) -> Option<Self> {
        let status = pci::read_u16(dev.bus, dev.device, dev.function, 0x06);
        if (status & 0x0010) == 0 {
            return None;
        }

        let mut common: Option<CapLoc> = None;
        let mut notify: Option<(CapLoc, u32)> = None;
        let mut isr: Option<CapLoc> = None;
        let mut device: Option<CapLoc> = None;

        let mut ptr = pci::read_u8(dev.bus, dev.device, dev.function, 0x34) & !3;
        for _ in 0..48 {
            if ptr < 0x40 {
                break;
            }
            let cap_id = pci::read_u8(dev.bus, dev.device, dev.function, ptr);
            let next = pci::read_u8(dev.bus, dev.device, dev.function, ptr + 1) & !3;
            if cap_id == 0x09 {
                let cfg_type = pci::read_u8(dev.bus, dev.device, dev.function, ptr + 3);
                let bar = pci::read_u8(dev.bus, dev.device, dev.function, ptr + 4);
                let offset = pci::read_u32(dev.bus, dev.device, dev.function, ptr + 8);
                let length = pci::read_u32(dev.bus, dev.device, dev.function, ptr + 12);
                if bar <= 5 {
                    let loc = CapLoc {
                        bar,
                        offset,
                        length,
                    };
                    match cfg_type {
                        CAP_TYPE_COMMON if common.is_none() => common = Some(loc),
                        CAP_TYPE_NOTIFY if notify.is_none() => {
                            let mul = pci::read_u32(dev.bus, dev.device, dev.function, ptr + 16);
                            notify = Some((loc, mul));
                        }
                        CAP_TYPE_ISR if isr.is_none() => isr = Some(loc),
                        CAP_TYPE_DEVICE if device.is_none() => device = Some(loc),
                        _ => {}
                    }
                }
            }
            if next == ptr {
                break;
            }
            ptr = next;
        }

        let common_loc = common?;
        let (notify_loc, notify_off_mul) = notify?;
        let device_loc = device?;

        pci::enable_mem_and_bus_master(dev.bus, dev.device, dev.function);

        let common_bar = pci::read_bar64(dev.bus, dev.device, dev.function, common_loc.bar);
        let notify_bar = pci::read_bar64(dev.bus, dev.device, dev.function, notify_loc.bar);
        let device_bar = pci::read_bar64(dev.bus, dev.device, dev.function, device_loc.bar);
        if common_bar == 0 || notify_bar == 0 || device_bar == 0 {
            return None;
        }

        let mut cursor = virt_base;
        let virt_end = virt_base + 16 * 4096;

        let common_virt = map_region(
            &mut cursor,
            virt_end,
            common_bar + common_loc.offset as u64,
            common_loc.length,
        )?;
        let notify_virt = map_region(
            &mut cursor,
            virt_end,
            notify_bar + notify_loc.offset as u64,
            notify_loc.length,
        )?;
        let device_virt = map_region(
            &mut cursor,
            virt_end,
            device_bar + device_loc.offset as u64,
            device_loc.length,
        )?;
        let isr_virt = if let Some(isr_loc) = isr {
            let isr_bar = pci::read_bar64(dev.bus, dev.device, dev.function, isr_loc.bar);
            if isr_bar != 0 {
                map_region(
                    &mut cursor,
                    virt_end,
                    isr_bar + isr_loc.offset as u64,
                    isr_loc.length,
                )
                .unwrap_or(0)
            } else {
                0
            }
        } else {
            0
        };

        Some(Self {
            common_virt,
            notify_virt,
            notify_off_mul,
            isr_virt,
            device_virt,
        })
    }

    #[inline]
    pub fn read_status(&self) -> u8 {
        unsafe { read_volatile((self.common_virt + COMMON_STATUS) as *const u8) }
    }

    #[inline]
    pub fn write_status(&self, status: u8) {
        unsafe {
            write_volatile((self.common_virt + COMMON_STATUS) as *mut u8, status);
        }
    }

    /// Performs VirtIO 1.0 reset + feature negotiation (`wanted_mask | VIRTIO_F_VERSION_1`).
    /// Returns the negotiated 64-bit feature mask upon `FEATURES_OK`.
    pub fn negotiate_features(&self, wanted_mask: u64) -> Option<u64> {
        self.write_status(0);
        for _ in 0..100_000 {
            if self.read_status() == 0 {
                break;
            }
            core::hint::spin_loop();
        }

        self.write_status(VIRTIO_STATUS_ACK);
        self.write_status(VIRTIO_STATUS_ACK | VIRTIO_STATUS_DRIVER);

        let dev_lo = unsafe {
            write_volatile((self.common_virt + COMMON_DEV_FEAT_SEL) as *mut u32, 0);
            read_volatile((self.common_virt + COMMON_DEV_FEAT) as *const u32)
        };
        let dev_hi = unsafe {
            write_volatile((self.common_virt + COMMON_DEV_FEAT_SEL) as *mut u32, 1);
            read_volatile((self.common_virt + COMMON_DEV_FEAT) as *const u32)
        };
        let dev_feats = ((dev_hi as u64) << 32) | (dev_lo as u64);
        if (dev_feats & VIRTIO_F_VERSION_1) == 0 {
            return None;
        }

        let negotiated = (dev_feats & wanted_mask) | VIRTIO_F_VERSION_1;
        unsafe {
            write_volatile((self.common_virt + COMMON_DRV_FEAT_SEL) as *mut u32, 0);
            write_volatile(
                (self.common_virt + COMMON_DRV_FEAT) as *mut u32,
                (negotiated & 0xFFFF_FFFF) as u32,
            );
            write_volatile((self.common_virt + COMMON_DRV_FEAT_SEL) as *mut u32, 1);
            write_volatile(
                (self.common_virt + COMMON_DRV_FEAT) as *mut u32,
                (negotiated >> 32) as u32,
            );
        }

        self.write_status(VIRTIO_STATUS_ACK | VIRTIO_STATUS_DRIVER | VIRTIO_STATUS_FEATURES_OK);
        if (self.read_status() & VIRTIO_STATUS_FEATURES_OK) == 0 {
            return None;
        }

        Some(negotiated)
    }

    /// Allocates and enables a Split Virtqueue (`queue_idx`, size `<= max_qsize.min(64)`).
    pub fn setup_queue(&self, queue_idx: u16, max_qsize: u16) -> Option<SplitVirtqueue> {
        unsafe {
            write_volatile((self.common_virt + COMMON_Q_SELECT) as *mut u16, queue_idx);
        }
        let hw_max = unsafe { read_volatile((self.common_virt + COMMON_Q_SIZE) as *const u16) };
        if hw_max == 0 {
            return None;
        }
        let qsize = hw_max.min(max_qsize).min(64);
        if qsize < 4 {
            return None;
        }

        let frame0 = pmm::alloc_frame()?;
        let frame1 = pmm::alloc_frame()?;
        let hhdm = vmm::hhdm_offset();
        unsafe {
            write_bytes((frame0 + hhdm) as *mut u8, 0, 4096);
            write_bytes((frame1 + hhdm) as *mut u8, 0, 4096);
        }

        let desc_phys = frame0;
        let avail_phys = frame0 + 2048;
        let used_phys = frame1;

        // Suppress device interrupts on this polled queue (VIRTQ_AVAIL_F_NO_INTERRUPT = 1).
        unsafe {
            write_volatile((avail_phys + hhdm) as *mut u16, 1);
            write_volatile((self.common_virt + COMMON_Q_SIZE) as *mut u16, qsize);
            write_volatile((self.common_virt + COMMON_Q_MSIX_VEC) as *mut u16, 0xFFFF);

            write_volatile(
                (self.common_virt + COMMON_Q_DESC_LO) as *mut u32,
                (desc_phys & 0xFFFF_FFFF) as u32,
            );
            write_volatile(
                (self.common_virt + COMMON_Q_DESC_HI) as *mut u32,
                (desc_phys >> 32) as u32,
            );
            write_volatile(
                (self.common_virt + COMMON_Q_DRIVER_LO) as *mut u32,
                (avail_phys & 0xFFFF_FFFF) as u32,
            );
            write_volatile(
                (self.common_virt + COMMON_Q_DRIVER_HI) as *mut u32,
                (avail_phys >> 32) as u32,
            );
            write_volatile(
                (self.common_virt + COMMON_Q_DEVICE_LO) as *mut u32,
                (used_phys & 0xFFFF_FFFF) as u32,
            );
            write_volatile(
                (self.common_virt + COMMON_Q_DEVICE_HI) as *mut u32,
                (used_phys >> 32) as u32,
            );
            fence(Ordering::SeqCst);
            write_volatile((self.common_virt + COMMON_Q_ENABLE) as *mut u16, 1);
        }

        let notify_off =
            unsafe { read_volatile((self.common_virt + COMMON_Q_NOTIFY_OFF) as *const u16) };
        let notify_virt =
            self.notify_virt + (notify_off as u64) * (self.notify_off_mul as u64);

        Some(SplitVirtqueue {
            queue_idx,
            qsize,
            desc_phys,
            avail_phys,
            used_phys,
            notify_virt,
            avail_idx: 0,
            last_used_idx: 0,
        })
    }

    /// Marks the VirtIO device live (`DRIVER_OK`).
    pub fn mark_driver_ok(&self) {
        self.write_status(
            VIRTIO_STATUS_ACK
                | VIRTIO_STATUS_DRIVER
                | VIRTIO_STATUS_FEATURES_OK
                | VIRTIO_STATUS_DRIVER_OK,
        );
    }
}

impl SplitVirtqueue {
    /// Writes descriptor slot `idx`.
    #[inline]
    pub fn set_desc(&self, idx: u16, desc: VirtqDesc) {
        let ptr = (self.desc_phys + vmm::hhdm_offset()) as *mut VirtqDesc;
        unsafe {
            write_volatile(ptr.add(idx as usize), desc);
        }
    }

    /// Pushes descriptor head `head_idx` onto the available ring and advances `avail.idx`.
    pub fn push_avail(&mut self, head_idx: u16) {
        let avail_base = self.avail_phys + vmm::hhdm_offset();
        let slot = (self.avail_idx % self.qsize) as u64;
        unsafe {
            write_volatile((avail_base + 4 + slot * 2) as *mut u16, head_idx);
            fence(Ordering::Release);
            self.avail_idx = self.avail_idx.wrapping_add(1);
            write_volatile((avail_base + 2) as *mut u16, self.avail_idx);
        }
    }

    /// Rings the VirtIO PCI notify doorbell for this queue.
    #[inline]
    pub fn notify(&self) {
        fence(Ordering::SeqCst);
        unsafe {
            write_volatile(self.notify_virt as *mut u16, self.queue_idx);
        }
    }

    /// Pops the next completed element from the device used ring, if available.
    pub fn pop_used(&mut self) -> Option<VirtqUsedElem> {
        let used_base = self.used_phys + vmm::hhdm_offset();
        fence(Ordering::Acquire);
        let used_idx = unsafe { read_volatile((used_base + 2) as *const u16) };
        if used_idx == self.last_used_idx {
            return None;
        }
        let slot = (self.last_used_idx % self.qsize) as u64;
        let elem = unsafe { read_volatile((used_base + 4 + slot * 8) as *const VirtqUsedElem) };
        self.last_used_idx = self.last_used_idx.wrapping_add(1);
        Some(elem)
    }
}
