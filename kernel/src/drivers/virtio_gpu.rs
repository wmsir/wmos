//! VirtIO 1.0 Modern PCI 2D Hardware GPU Display Driver (`0x1AF4:0x1050`).
//!
//! Probes `virtio-gpu-pci` via VirtIO 1.0 Modern PCI capabilities, configures controlq (queue 0),
//! queries host display geometry (`GET_DISPLAY_INFO`), creates a 2D B8G8R8X8 resource, attaches
//! DMA backing memory, binds scanout 0, transfers pixel data, and flushes to the host GPU.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, Ordering};

use crate::arch::cpu;
use crate::drivers::pci;
use crate::drivers::virtio::{
    SplitVirtqueue, VirtioTransport, VirtqDesc, VIRTQ_DESC_F_NEXT, VIRTQ_DESC_F_WRITE,
    VIRTIO_PCI_VENDOR,
};
use crate::mem::{pmm, vmm};

const VIRTIO_GPU_MMIO_VIRT: u64 = 0xFFFF_B008_0000_0000;
const VIRTIO_PCI_DEVICE_GPU: u16 = 0x1050;

const VIRTIO_GPU_CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const VIRTIO_GPU_CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const VIRTIO_GPU_CMD_SET_SCANOUT: u32 = 0x0103;
const VIRTIO_GPU_CMD_RESOURCE_FLUSH: u32 = 0x0104;
const VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;

const VIRTIO_GPU_RESP_OK_NODATA: u32 = 0x1100;
const VIRTIO_GPU_RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM: u32 = 2;

const SURF_W: u32 = 64;
const SURF_H: u32 = 16;
const SURF_BYTES: u32 = SURF_W * SURF_H * 4; // 4096 bytes = 1 physical frame

#[derive(Clone, Copy)]
pub struct VirtioGpuInfo {
    pub scanout_w: u32,
    pub scanout_h: u32,
    pub resource_id: u32,
    pub flush_ok: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuCtrlHdr {
    hdr_type: u32,
    flags: u32,
    fence_id: u64,
    ctx_id: u32,
    ring_idx: u8,
    padding: [u8; 3],
}

impl GpuCtrlHdr {
    const fn new(hdr_type: u32) -> Self {
        Self {
            hdr_type,
            flags: 0,
            fence_id: 0,
            ctx_id: 0,
            ring_idx: 0,
            padding: [0; 3],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuDisplayOne {
    r: GpuRect,
    enabled: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuRespDisplayInfo {
    hdr: GpuCtrlHdr,
    pmodes: [GpuDisplayOne; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuResourceCreate2d {
    hdr: GpuCtrlHdr,
    resource_id: u32,
    format: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuAttachBackingReq {
    hdr: GpuCtrlHdr,
    resource_id: u32,
    nr_entries: u32,
    mem_addr: u64,
    mem_length: u32,
    mem_padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuSetScanout {
    hdr: GpuCtrlHdr,
    r: GpuRect,
    scanout_id: u32,
    resource_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuTransferToHost2d {
    hdr: GpuCtrlHdr,
    r: GpuRect,
    offset: u64,
    resource_id: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuResourceFlush {
    hdr: GpuCtrlHdr,
    r: GpuRect,
    resource_id: u32,
    padding: u32,
}

struct VirtioGpuState {
    #[allow(dead_code)]
    transport: VirtioTransport,
    vq: SplitVirtqueue,
    cmd_phys: u64,
    resp_phys: u64,
    #[allow(dead_code)]
    surf_phys: u64,
    info: VirtioGpuInfo,
}

struct GpuLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<VirtioGpuState>>,
}

unsafe impl Sync for GpuLock {}

static GPU: GpuLock = GpuLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a GpuLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a GpuLock) -> Self {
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

    fn inner_mut(&mut self) -> &mut Option<VirtioGpuState> {
        unsafe { &mut *self.lock.inner.get() }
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

fn send_ctrl_cmd(
    vq: &mut SplitVirtqueue,
    cmd_phys: u64,
    cmd_len: u32,
    resp_phys: u64,
    resp_len: u32,
) -> Option<u32> {
    let hhdm = vmm::hhdm_offset();
    unsafe {
        write_bytes((resp_phys + hhdm) as *mut u8, 0, resp_len as usize);
    }
    vq.set_desc(
        0,
        VirtqDesc {
            addr: cmd_phys,
            len: cmd_len,
            flags: VIRTQ_DESC_F_NEXT,
            next: 1,
        },
    );
    vq.set_desc(
        1,
        VirtqDesc {
            addr: resp_phys,
            len: resp_len,
            flags: VIRTQ_DESC_F_WRITE,
            next: 0,
        },
    );
    fence(Ordering::SeqCst);
    vq.push_avail(0);
    vq.notify();

    for _ in 0..400_000 {
        if vq.pop_used().is_some() {
            fence(Ordering::Acquire);
            let resp_type = unsafe { read_volatile((resp_phys + hhdm) as *const u32) };
            return Some(resp_type);
        }
        core::hint::spin_loop();
    }
    None
}

/// Probes and initializes a VirtIO 1.0 PCI 2D GPU (`0x1AF4:0x1050`) if attached.
pub fn init() -> Option<VirtioGpuInfo> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.vendor_id == VIRTIO_PCI_VENDOR && d.device_id == VIRTIO_PCI_DEVICE_GPU)?;

    let transport = VirtioTransport::probe(&dev, VIRTIO_GPU_MMIO_VIRT)?;
    let _ = transport.negotiate_features(0)?;
    let mut vq = transport.setup_queue(0, 64)?;
    transport.mark_driver_ok();

    let cmd_phys = pmm::alloc_frame()?;
    let resp_phys = pmm::alloc_frame()?;
    let surf_phys = pmm::alloc_frame()?;
    let hhdm = vmm::hhdm_offset();
    unsafe {
        write_bytes((cmd_phys + hhdm) as *mut u8, 0, 4096);
        write_bytes((resp_phys + hhdm) as *mut u8, 0, 4096);
        // Paint crisp Sequoia blue-cyan gradient into 64x16 BGRA surface
        let px_ptr = (surf_phys + hhdm) as *mut u32;
        for y in 0..SURF_H {
            for x in 0..SURF_W {
                let r = (24 + x * 2) & 0xFF;
                let g = (90 + y * 8) & 0xFF;
                let b = 220u32;
                write_volatile(px_ptr.add((y * SURF_W + x) as usize), (r << 16) | (g << 8) | b);
            }
        }
    }

    // 1. GET_DISPLAY_INFO
    let mut scanout_w = 1280u32;
    let mut scanout_h = 800u32;
    unsafe {
        write_volatile((cmd_phys + hhdm) as *mut GpuCtrlHdr, GpuCtrlHdr::new(VIRTIO_GPU_CMD_GET_DISPLAY_INFO));
    }
    if send_ctrl_cmd(
        &mut vq,
        cmd_phys,
        core::mem::size_of::<GpuCtrlHdr>() as u32,
        resp_phys,
        core::mem::size_of::<GpuRespDisplayInfo>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_DISPLAY_INFO)
    {
        let di = unsafe { read_volatile((resp_phys + hhdm) as *const GpuRespDisplayInfo) };
        if di.pmodes[0].enabled != 0 && di.pmodes[0].r.width > 0 && di.pmodes[0].r.height > 0 {
            scanout_w = di.pmodes[0].r.width;
            scanout_h = di.pmodes[0].r.height;
        }
    }

    // 2. RESOURCE_CREATE_2D (id = 1)
    let create_req = GpuResourceCreate2d {
        hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_CREATE_2D),
        resource_id: 1,
        format: VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM,
        width: SURF_W,
        height: SURF_H,
    };
    unsafe {
        write_volatile((cmd_phys + hhdm) as *mut GpuResourceCreate2d, create_req);
    }
    let ok_create = send_ctrl_cmd(
        &mut vq,
        cmd_phys,
        core::mem::size_of::<GpuResourceCreate2d>() as u32,
        resp_phys,
        core::mem::size_of::<GpuCtrlHdr>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

    // 3. RESOURCE_ATTACH_BACKING
    let attach_req = GpuAttachBackingReq {
        hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING),
        resource_id: 1,
        nr_entries: 1,
        mem_addr: surf_phys,
        mem_length: SURF_BYTES,
        mem_padding: 0,
    };
    unsafe {
        write_volatile((cmd_phys + hhdm) as *mut GpuAttachBackingReq, attach_req);
    }
    let ok_attach = ok_create
        && send_ctrl_cmd(
            &mut vq,
            cmd_phys,
            core::mem::size_of::<GpuAttachBackingReq>() as u32,
            resp_phys,
            core::mem::size_of::<GpuCtrlHdr>() as u32,
        ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

    // 4. SET_SCANOUT
    let rect = GpuRect {
        x: 0,
        y: 0,
        width: SURF_W,
        height: SURF_H,
    };
    let scan_req = GpuSetScanout {
        hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_SET_SCANOUT),
        r: rect,
        scanout_id: 0,
        resource_id: 1,
    };
    unsafe {
        write_volatile((cmd_phys + hhdm) as *mut GpuSetScanout, scan_req);
    }
    let ok_scan = ok_attach
        && send_ctrl_cmd(
            &mut vq,
            cmd_phys,
            core::mem::size_of::<GpuSetScanout>() as u32,
            resp_phys,
            core::mem::size_of::<GpuCtrlHdr>() as u32,
        ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

    // 5. TRANSFER_TO_HOST_2D + RESOURCE_FLUSH
    let xfer_req = GpuTransferToHost2d {
        hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D),
        r: rect,
        offset: 0,
        resource_id: 1,
        padding: 0,
    };
    unsafe {
        write_volatile((cmd_phys + hhdm) as *mut GpuTransferToHost2d, xfer_req);
    }
    let ok_xfer = ok_scan
        && send_ctrl_cmd(
            &mut vq,
            cmd_phys,
            core::mem::size_of::<GpuTransferToHost2d>() as u32,
            resp_phys,
            core::mem::size_of::<GpuCtrlHdr>() as u32,
        ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

    let flush_req = GpuResourceFlush {
        hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_FLUSH),
        r: rect,
        resource_id: 1,
        padding: 0,
    };
    unsafe {
        write_volatile((cmd_phys + hhdm) as *mut GpuResourceFlush, flush_req);
    }
    let flush_ok = ok_xfer
        && send_ctrl_cmd(
            &mut vq,
            cmd_phys,
            core::mem::size_of::<GpuResourceFlush>() as u32,
            resp_phys,
            core::mem::size_of::<GpuCtrlHdr>() as u32,
        ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

    let info = VirtioGpuInfo {
        scanout_w,
        scanout_h,
        resource_id: 1,
        flush_ok,
    };
    let mut g = Guard::acquire(&GPU);
    *g.inner_mut() = Some(VirtioGpuState {
        transport,
        vq,
        cmd_phys,
        resp_phys,
        surf_phys,
        info,
    });
    Some(info)
}

pub fn info() -> Option<VirtioGpuInfo> {
    let mut g = Guard::acquire(&GPU);
    g.inner_mut().as_ref().map(|s| s.info)
}

/// Re-transfers and flushes the 2D VirtIO-GPU scanout surface to the host display.
pub fn flush_frame() -> bool {
    let mut g = Guard::acquire(&GPU);
    let Some(st) = g.inner_mut().as_mut() else {
        return false;
    };
    let hhdm = vmm::hhdm_offset();
    let rect = GpuRect {
        x: 0,
        y: 0,
        width: SURF_W,
        height: SURF_H,
    };
    let xfer_req = GpuTransferToHost2d {
        hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D),
        r: rect,
        offset: 0,
        resource_id: st.info.resource_id,
        padding: 0,
    };
    unsafe {
        write_volatile((st.cmd_phys + hhdm) as *mut GpuTransferToHost2d, xfer_req);
    }
    let ok1 = send_ctrl_cmd(
        &mut st.vq,
        st.cmd_phys,
        core::mem::size_of::<GpuTransferToHost2d>() as u32,
        st.resp_phys,
        core::mem::size_of::<GpuCtrlHdr>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_NODATA);
    let flush_req = GpuResourceFlush {
        hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_FLUSH),
        r: rect,
        resource_id: st.info.resource_id,
        padding: 0,
    };
    unsafe {
        write_volatile((st.cmd_phys + hhdm) as *mut GpuResourceFlush, flush_req);
    }
    ok1 && send_ctrl_cmd(
        &mut st.vq,
        st.cmd_phys,
        core::mem::size_of::<GpuResourceFlush>() as u32,
        st.resp_phys,
        core::mem::size_of::<GpuCtrlHdr>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_NODATA)
}
