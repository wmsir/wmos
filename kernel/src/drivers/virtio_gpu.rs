//! VirtIO 1.0 Modern PCI Hardware GPU Display Driver (`0x1AF4:0x1050`) — v81.0.0.
//!
//! Features:
//! - Probes `virtio-gpu-pci` via VirtIO 1.0 Modern PCI capabilities & negotiates `VIRTIO_GPU_F_VIRGL` when present
//! - Allocates contiguous 320x200 (256 KiB, 64 frames) hardware scanout surface + dirty-rect `TRANSFER_TO_HOST_2D`/`FLUSH`
//! - Configures Queue 1 (`cursorq`) with a 64x64 BGRA Sequoia hardware cursor (`UPDATE_CURSOR` / `MOVE_CURSOR`)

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
const VIRTIO_GPU_F_VIRGL: u64 = 1 << 0;

const VIRTIO_GPU_CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const VIRTIO_GPU_CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const VIRTIO_GPU_CMD_SET_SCANOUT: u32 = 0x0103;
const VIRTIO_GPU_CMD_RESOURCE_FLUSH: u32 = 0x0104;
const VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const VIRTIO_GPU_CMD_UPDATE_CURSOR: u32 = 0x0300;
const VIRTIO_GPU_CMD_MOVE_CURSOR: u32 = 0x0301;

#[allow(dead_code)]
pub const VIRTIO_GPU_CMD_CTX_CREATE: u32 = 0x0200;
#[allow(dead_code)]
pub const VIRTIO_GPU_CMD_CTX_DESTROY: u32 = 0x0201;
#[allow(dead_code)]
pub const VIRTIO_GPU_CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
#[allow(dead_code)]
pub const VIRTIO_GPU_CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
#[allow(dead_code)]
pub const VIRTIO_GPU_CMD_SUBMIT_3D: u32 = 0x0207;
#[allow(dead_code)]
pub const VIRGL_CCMD_CLEAR: u32 = 0x0400_0001;
#[allow(dead_code)]
pub const VIRGL_CCMD_CREATE_OBJECT: u32 = 0x0001_0000;

const VIRTIO_GPU_RESP_OK_NODATA: u32 = 0x1100;
const VIRTIO_GPU_RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM: u32 = 2;
const VIRTIO_GPU_FORMAT_B8G8R8A8_UNORM: u32 = 1;

const SURF_W: u32 = 320;
const SURF_H: u32 = 200;
const SURF_BYTES: u32 = SURF_W * SURF_H * 4; // 256,000 bytes (< 64 * 4096 = 262,144)
const SURF_FRAMES: usize = 64;

const CUR_W: u32 = 64;
const CUR_H: u32 = 64;
const CUR_BYTES: u32 = CUR_W * CUR_H * 4; // 16,384 bytes = 4 contiguous frames
const CUR_FRAMES: usize = 4;

#[derive(Clone, Copy)]
pub struct VirtioGpuInfo {
    pub scanout_w: u32,
    pub scanout_h: u32,
    pub surf_w: u32,
    pub surf_h: u32,
    pub resource_id: u32,
    pub cursor_res_id: u32,
    pub flush_ok: bool,
    pub cursor_ok: bool,
    pub virgl_3d: bool,
    pub hw_blits: u64,
    pub cursor_moves: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GpuCtrlHdr {
    pub hdr_type: u32,
    pub flags: u32,
    pub fence_id: u64,
    pub ctx_id: u32,
    pub ring_idx: u8,
    pub padding: [u8; 3],
}

impl GpuCtrlHdr {
    pub const fn new(hdr_type: u32) -> Self {
        Self::with_ctx(hdr_type, 0)
    }

    #[allow(dead_code)]
    pub const fn with_ctx(hdr_type: u32, ctx_id: u32) -> Self {
        Self {
            hdr_type,
            flags: 0,
            fence_id: 0,
            ctx_id,
            ring_idx: 0,
            padding: [0; 3],
        }
    }
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GpuCtxCreate {
    pub hdr: GpuCtrlHdr,
    pub nlen: u32,
    pub context_init: u32,
    pub debug_name: [u8; 64],
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GpuResourceCreate3d {
    pub hdr: GpuCtrlHdr,
    pub resource_id: u32,
    pub target: u32,
    pub format: u32,
    pub bind: u32,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub array_size: u32,
    pub last_level: u32,
    pub nr_samples: u32,
    pub flags: u32,
    pub padding: u32,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GpuSubmit3dHdr {
    pub hdr: GpuCtrlHdr,
    pub size: u32,
    pub padding: u32,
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

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuCursorPos {
    scanout_id: u32,
    x: u32,
    y: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct GpuUpdateCursor {
    hdr: GpuCtrlHdr,
    pos: GpuCursorPos,
    resource_id: u32,
    hot_x: u32,
    hot_y: u32,
    padding: u32,
}

struct VirtioGpuState {
    #[allow(dead_code)]
    transport: VirtioTransport,
    vq: SplitVirtqueue,
    cursor_vq: Option<SplitVirtqueue>,
    cmd_phys: u64,
    resp_phys: u64,
    surf_phys: u64,
    cur_cmd_phys: u64,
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

fn send_cursor_cmd(vq: &mut SplitVirtqueue, cmd_phys: u64, cmd_len: u32) -> bool {
    vq.set_desc(
        0,
        VirtqDesc {
            addr: cmd_phys,
            len: cmd_len,
            flags: 0,
            next: 0,
        },
    );
    fence(Ordering::SeqCst);
    vq.push_avail(0);
    vq.notify();
    for _ in 0..200_000 {
        if vq.pop_used().is_some() {
            fence(Ordering::Acquire);
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Probes and initializes a VirtIO 1.0 PCI Hardware GPU (`0x1AF4:0x1050`) with 320x200 surface & Queue 1 cursor.
pub fn init() -> Option<VirtioGpuInfo> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.vendor_id == VIRTIO_PCI_VENDOR && d.device_id == VIRTIO_PCI_DEVICE_GPU)?;

    let transport = VirtioTransport::probe(&dev, VIRTIO_GPU_MMIO_VIRT)?;
    let negotiated = transport.negotiate_features(VIRTIO_GPU_F_VIRGL)?;
    let virgl_3d = (negotiated & VIRTIO_GPU_F_VIRGL) != 0;
    let mut vq = transport.setup_queue(0, 64)?;
    let mut cursor_vq = transport.setup_queue(1, 16);
    transport.mark_driver_ok();

    let cmd_phys = pmm::alloc_frame()?;
    let resp_phys = pmm::alloc_frame()?;
    let cur_cmd_phys = pmm::alloc_frame()?;
    let surf_phys = pmm::alloc_contiguous_frames(SURF_FRAMES)?;
    let hhdm = vmm::hhdm_offset();

    unsafe {
        write_bytes((cmd_phys + hhdm) as *mut u8, 0, 4096);
        write_bytes((resp_phys + hhdm) as *mut u8, 0, 4096);
        write_bytes((cur_cmd_phys + hhdm) as *mut u8, 0, 4096);
        // Paint crisp Sequoia aurora gradient into 320x200 BGRA hardware surface
        let px_ptr = (surf_phys + hhdm) as *mut u32;
        for y in 0..SURF_H {
            for x in 0..SURF_W {
                let r = (18 + (x * 70 / SURF_W)) & 0xFF;
                let g = (48 + (y * 120 / SURF_H)) & 0xFF;
                let b = (160 + (x * 80 / SURF_W)) & 0xFF;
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

    // 2. RESOURCE_CREATE_2D (id = 1, 320x200)
    unsafe {
        write_volatile(
            (cmd_phys + hhdm) as *mut GpuResourceCreate2d,
            GpuResourceCreate2d {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_CREATE_2D),
                resource_id: 1,
                format: VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM,
                width: SURF_W,
                height: SURF_H,
            },
        );
    }
    let ok_create = send_ctrl_cmd(
        &mut vq,
        cmd_phys,
        core::mem::size_of::<GpuResourceCreate2d>() as u32,
        resp_phys,
        core::mem::size_of::<GpuCtrlHdr>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

    // 3. RESOURCE_ATTACH_BACKING
    unsafe {
        write_volatile(
            (cmd_phys + hhdm) as *mut GpuAttachBackingReq,
            GpuAttachBackingReq {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING),
                resource_id: 1,
                nr_entries: 1,
                mem_addr: surf_phys,
                mem_length: SURF_BYTES,
                mem_padding: 0,
            },
        );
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
    let rect = GpuRect { x: 0, y: 0, width: SURF_W, height: SURF_H };
    unsafe {
        write_volatile(
            (cmd_phys + hhdm) as *mut GpuSetScanout,
            GpuSetScanout {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_SET_SCANOUT),
                r: rect,
                scanout_id: 0,
                resource_id: 1,
            },
        );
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
    unsafe {
        write_volatile(
            (cmd_phys + hhdm) as *mut GpuTransferToHost2d,
            GpuTransferToHost2d {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D),
                r: rect,
                offset: 0,
                resource_id: 1,
                padding: 0,
            },
        );
    }
    let ok_xfer = ok_scan
        && send_ctrl_cmd(
            &mut vq,
            cmd_phys,
            core::mem::size_of::<GpuTransferToHost2d>() as u32,
            resp_phys,
            core::mem::size_of::<GpuCtrlHdr>() as u32,
        ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

    unsafe {
        write_volatile(
            (cmd_phys + hhdm) as *mut GpuResourceFlush,
            GpuResourceFlush {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_FLUSH),
                r: rect,
                resource_id: 1,
                padding: 0,
            },
        );
    }
    let flush_ok = ok_xfer
        && send_ctrl_cmd(
            &mut vq,
            cmd_phys,
            core::mem::size_of::<GpuResourceFlush>() as u32,
            resp_phys,
            core::mem::size_of::<GpuCtrlHdr>() as u32,
        ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

    // 6. Hardware Cursor Resource (id = 2, 64x64 BGRA) + Queue 1 UPDATE_CURSOR
    let mut cursor_ok = false;
    if let (Some(ref mut cvq), Some(cur_phys)) = (&mut cursor_vq, pmm::alloc_contiguous_frames(CUR_FRAMES)) {
        unsafe {
            write_bytes((cur_phys + hhdm) as *mut u8, 0, CUR_BYTES as usize);
            let cp = (cur_phys + hhdm) as *mut u32;
            // Draw crisp white-bordered macOS arrow cursor (18px tall)
            for y in 0..18u32 {
                for x in 0..=y.min(12) {
                    let is_edge = x == 0 || x == y || y == 17;
                    let col = if is_edge { 0xFF_FF_FF_FFu32 } else { 0xFF_11_18_27u32 };
                    write_volatile(cp.add((y * CUR_W + x) as usize), col);
                }
            }
            write_volatile(
                (cmd_phys + hhdm) as *mut GpuResourceCreate2d,
                GpuResourceCreate2d {
                    hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_CREATE_2D),
                    resource_id: 2,
                    format: VIRTIO_GPU_FORMAT_B8G8R8A8_UNORM,
                    width: CUR_W,
                    height: CUR_H,
                },
            );
        }
        let c1 = send_ctrl_cmd(
            &mut vq,
            cmd_phys,
            core::mem::size_of::<GpuResourceCreate2d>() as u32,
            resp_phys,
            core::mem::size_of::<GpuCtrlHdr>() as u32,
        ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

        unsafe {
            write_volatile(
                (cmd_phys + hhdm) as *mut GpuAttachBackingReq,
                GpuAttachBackingReq {
                    hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING),
                    resource_id: 2,
                    nr_entries: 1,
                    mem_addr: cur_phys,
                    mem_length: CUR_BYTES,
                    mem_padding: 0,
                },
            );
        }
        let c2 = c1
            && send_ctrl_cmd(
                &mut vq,
                cmd_phys,
                core::mem::size_of::<GpuAttachBackingReq>() as u32,
                resp_phys,
                core::mem::size_of::<GpuCtrlHdr>() as u32,
            ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

        unsafe {
            write_volatile(
                (cmd_phys + hhdm) as *mut GpuTransferToHost2d,
                GpuTransferToHost2d {
                    hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D),
                    r: GpuRect { x: 0, y: 0, width: CUR_W, height: CUR_H },
                    offset: 0,
                    resource_id: 2,
                    padding: 0,
                },
            );
        }
        let c3 = c2
            && send_ctrl_cmd(
                &mut vq,
                cmd_phys,
                core::mem::size_of::<GpuTransferToHost2d>() as u32,
                resp_phys,
                core::mem::size_of::<GpuCtrlHdr>() as u32,
            ) == Some(VIRTIO_GPU_RESP_OK_NODATA);

        if c3 {
            unsafe {
                write_volatile(
                    (cur_cmd_phys + hhdm) as *mut GpuUpdateCursor,
                    GpuUpdateCursor {
                        hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_UPDATE_CURSOR),
                        pos: GpuCursorPos { scanout_id: 0, x: 160, y: 100, padding: 0 },
                        resource_id: 2,
                        hot_x: 0,
                        hot_y: 0,
                        padding: 0,
                    },
                );
            }
            cursor_ok = send_cursor_cmd(cvq, cur_cmd_phys, core::mem::size_of::<GpuUpdateCursor>() as u32);
        }
    }

    let info = VirtioGpuInfo {
        scanout_w,
        scanout_h,
        surf_w: SURF_W,
        surf_h: SURF_H,
        resource_id: 1,
        cursor_res_id: 2,
        flush_ok,
        cursor_ok,
        virgl_3d,
        hw_blits: if flush_ok { 1 } else { 0 },
        cursor_moves: if cursor_ok { 1 } else { 0 },
    };
    let mut g = Guard::acquire(&GPU);
    *g.inner_mut() = Some(VirtioGpuState {
        transport,
        vq,
        cursor_vq,
        cmd_phys,
        resp_phys,
        surf_phys,
        cur_cmd_phys,
        info,
    });
    Some(info)
}

pub fn info() -> Option<VirtioGpuInfo> {
    let mut g = Guard::acquire(&GPU);
    g.inner_mut().as_ref().map(|s| s.info)
}

/// Transfers & flushes a dirty rectangle on the 320x200 hardware GPU surface.
pub fn blit_rect(x: u32, y: u32, w: u32, h: u32, rgb: u32) -> Option<u64> {
    let mut g = Guard::acquire(&GPU);
    let st = g.inner_mut().as_mut()?;
    let hhdm = vmm::hhdm_offset();
    let x0 = x.min(SURF_W.saturating_sub(1));
    let y0 = y.min(SURF_H.saturating_sub(1));
    let rw = w.min(SURF_W - x0).max(1);
    let rh = h.min(SURF_H - y0).max(1);

    unsafe {
        let px_ptr = (st.surf_phys + hhdm) as *mut u32;
        for row in y0..y0 + rh {
            for col in x0..x0 + rw {
                write_volatile(px_ptr.add((row * SURF_W + col) as usize), rgb);
            }
        }
    }

    let rect = GpuRect { x: x0, y: y0, width: rw, height: rh };
    let byte_off = ((y0 * SURF_W + x0) * 4) as u64;
    unsafe {
        write_volatile(
            (st.cmd_phys + hhdm) as *mut GpuTransferToHost2d,
            GpuTransferToHost2d {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D),
                r: rect,
                offset: byte_off,
                resource_id: st.info.resource_id,
                padding: 0,
            },
        );
    }
    let ok1 = send_ctrl_cmd(
        &mut st.vq,
        st.cmd_phys,
        core::mem::size_of::<GpuTransferToHost2d>() as u32,
        st.resp_phys,
        core::mem::size_of::<GpuCtrlHdr>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_NODATA);
    unsafe {
        write_volatile(
            (st.cmd_phys + hhdm) as *mut GpuResourceFlush,
            GpuResourceFlush {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_FLUSH),
                r: rect,
                resource_id: st.info.resource_id,
                padding: 0,
            },
        );
    }
    let ok2 = ok1
        && send_ctrl_cmd(
            &mut st.vq,
            st.cmd_phys,
            core::mem::size_of::<GpuResourceFlush>() as u32,
            st.resp_phys,
            core::mem::size_of::<GpuCtrlHdr>() as u32,
        ) == Some(VIRTIO_GPU_RESP_OK_NODATA);
    if ok2 {
        st.info.hw_blits = st.info.hw_blits.saturating_add(1);
        Some(st.info.hw_blits)
    } else {
        None
    }
}

/// Re-transfers and flushes the full 320x200 VirtIO-GPU scanout surface to the host display.
pub fn flush_frame() -> bool {
    blit_rect(0, 0, SURF_W, SURF_H, 0x001E_3A8A).is_some()
}

/// Moves the VirtIO-GPU Queue 1 hardware cursor to `(x, y)`.
pub fn move_cursor(x: u32, y: u32) -> bool {
    let mut g = Guard::acquire(&GPU);
    let Some(st) = g.inner_mut().as_mut() else {
        return false;
    };
    let Some(ref mut cvq) = st.cursor_vq else {
        return false;
    };
    let hhdm = vmm::hhdm_offset();
    unsafe {
        write_volatile(
            (st.cur_cmd_phys + hhdm) as *mut GpuUpdateCursor,
            GpuUpdateCursor {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_MOVE_CURSOR),
                pos: GpuCursorPos { scanout_id: 0, x, y, padding: 0 },
                resource_id: st.info.cursor_res_id,
                hot_x: 0,
                hot_y: 0,
                padding: 0,
            },
        );
    }
    let ok = send_cursor_cmd(cvq, st.cur_cmd_phys, core::mem::size_of::<GpuUpdateCursor>() as u32);
    if ok {
        st.info.cursor_moves = st.info.cursor_moves.saturating_add(1);
    }
    ok
}

#[allow(dead_code)]
fn write_ctrl_hdr(buf: &mut [u8], hdr: &GpuCtrlHdr) {
    buf[0..4].copy_from_slice(&hdr.hdr_type.to_le_bytes());
    buf[4..8].copy_from_slice(&hdr.flags.to_le_bytes());
    buf[8..16].copy_from_slice(&hdr.fence_id.to_le_bytes());
    buf[16..20].copy_from_slice(&hdr.ctx_id.to_le_bytes());
    buf[20] = hdr.ring_idx;
    buf[21..24].copy_from_slice(&hdr.padding);
}

#[allow(dead_code)]
const fn u8_to_unorm_ieee754_bits(channel: u8) -> u32 {
    if channel == 0 {
        return 0;
    }
    if channel == 255 {
        return 0x3F80_0000;
    }
    let scaled40 = ((channel as u64) << 40) / 255u64;
    let hi32 = (scaled40 >> 8) as u32;
    let lz = hi32.leading_zeros();
    let biased_exp = 126u32 - lz;
    let shifted = scaled40 << lz;
    let sig24 = ((shifted + (1u64 << 15)) >> 16) as u32;
    let mantissa = sig24 & 0x007F_FFFF;
    (biased_exp << 23) | mantissa
}

/// Encodes a VirtIO-GPU 3D `VIRTIO_GPU_CMD_CTX_CREATE` (`0x0200`) command packet (96 bytes).
#[allow(dead_code)]
pub fn encode_ctx_create(ctx_id: u32, name: &str) -> [u8; 96] {
    let mut out = [0u8; 96];
    let hdr = GpuCtrlHdr::with_ctx(VIRTIO_GPU_CMD_CTX_CREATE, ctx_id);
    write_ctrl_hdr(&mut out[0..24], &hdr);
    let raw = name.as_bytes();
    let nlen = raw.len().min(64);
    out[24..28].copy_from_slice(&(nlen as u32).to_le_bytes());
    out[28..32].copy_from_slice(&0u32.to_le_bytes());
    out[32..32 + nlen].copy_from_slice(&raw[..nlen]);
    out
}

/// Encodes a VirtIO-GPU 3D `VIRTIO_GPU_CMD_SUBMIT_3D` (`0x0207`) packet carrying a 32-byte
/// Gallium/Virgl `VIRGL_CCMD_CLEAR` command buffer with pure-integer RGBA unorm encoding (64 bytes).
#[allow(dead_code)]
pub fn encode_submit_3d_clear(ctx_id: u32, rgba_u32: u32) -> [u8; 64] {
    let mut out = [0u8; 64];
    let hdr = GpuCtrlHdr::with_ctx(VIRTIO_GPU_CMD_SUBMIT_3D, ctx_id);
    write_ctrl_hdr(&mut out[0..24], &hdr);
    out[24..28].copy_from_slice(&32u32.to_le_bytes());
    out[28..32].copy_from_slice(&0u32.to_le_bytes());

    let r = u8_to_unorm_ieee754_bits(((rgba_u32 >> 24) & 0xFF) as u8);
    let g = u8_to_unorm_ieee754_bits(((rgba_u32 >> 16) & 0xFF) as u8);
    let b = u8_to_unorm_ieee754_bits(((rgba_u32 >> 8) & 0xFF) as u8);
    let a = u8_to_unorm_ieee754_bits((rgba_u32 & 0xFF) as u8);
    let clear_buffers: u32 = 0x0000_0007;
    let depth_one: u32 = 0x3F80_0000;
    let stencil_zero: u32 = 0;

    out[32..36].copy_from_slice(&VIRGL_CCMD_CLEAR.to_le_bytes());
    out[36..40].copy_from_slice(&clear_buffers.to_le_bytes());
    out[40..44].copy_from_slice(&r.to_le_bytes());
    out[44..48].copy_from_slice(&g.to_le_bytes());
    out[48..52].copy_from_slice(&b.to_le_bytes());
    out[52..56].copy_from_slice(&a.to_le_bytes());
    out[56..60].copy_from_slice(&depth_one.to_le_bytes());
    out[60..64].copy_from_slice(&stencil_zero.to_le_bytes());
    out
}

#[allow(dead_code)]
fn read_le_u32(buf: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([
        buf[offset],
        buf[offset + 1],
        buf[offset + 2],
        buf[offset + 3],
    ])
}

/// Self-test verifying VirtIO-GPU 3D (Virgl) wire struct sizes, Gallium/Virgl command packet
/// layout, context creation encoding, and non-zero clear-color payload encoding.
#[allow(dead_code)]
pub fn virgl3d_selftest() -> bool {
    if core::mem::size_of::<GpuCtrlHdr>() != 24
        || core::mem::size_of::<GpuCtxCreate>() != 96
        || core::mem::size_of::<GpuResourceCreate3d>() != 72
        || core::mem::size_of::<GpuSubmit3dHdr>() != 32
    {
        return false;
    }

    if VIRTIO_GPU_CMD_CTX_CREATE != 0x0200
        || VIRTIO_GPU_CMD_CTX_DESTROY != 0x0201
        || VIRTIO_GPU_CMD_CTX_ATTACH_RESOURCE != 0x0202
        || VIRTIO_GPU_CMD_RESOURCE_CREATE_3D != 0x0204
        || VIRTIO_GPU_CMD_SUBMIT_3D != 0x0207
        || VIRGL_CCMD_CLEAR != 0x0400_0001
        || VIRGL_CCMD_CREATE_OBJECT != 0x0001_0000
    {
        return false;
    }

    let ctx_name = "wmos-virgl3d";
    let ctx_pkt = encode_ctx_create(7, ctx_name);
    if read_le_u32(&ctx_pkt, 0) != VIRTIO_GPU_CMD_CTX_CREATE
        || read_le_u32(&ctx_pkt, 16) != 7
        || read_le_u32(&ctx_pkt, 24) != ctx_name.len() as u32
        || read_le_u32(&ctx_pkt, 28) != 0
        || &ctx_pkt[32..32 + ctx_name.len()] != ctx_name.as_bytes()
    {
        return false;
    }
    for &pad in &ctx_pkt[32 + ctx_name.len()..96] {
        if pad != 0 {
            return false;
        }
    }

    let long_name = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdefEXTRA";
    let clamped_pkt = encode_ctx_create(9, long_name);
    if read_le_u32(&clamped_pkt, 24) != 64 || &clamped_pkt[32..96] != &long_name.as_bytes()[..64] {
        return false;
    }

    let clear_pkt = encode_submit_3d_clear(7, 0x1E3A_8AFF);
    let submit_type = read_le_u32(&clear_pkt, 0);
    let submit_ctx = read_le_u32(&clear_pkt, 16);
    let payload_size = read_le_u32(&clear_pkt, 24);
    let ccmd = read_le_u32(&clear_pkt, 32);
    let buffers = read_le_u32(&clear_pkt, 36);
    let r = read_le_u32(&clear_pkt, 40);
    let g = read_le_u32(&clear_pkt, 44);
    let b = read_le_u32(&clear_pkt, 48);
    let a = read_le_u32(&clear_pkt, 52);
    let depth = read_le_u32(&clear_pkt, 56);
    let stencil = read_le_u32(&clear_pkt, 60);

    if submit_type != VIRTIO_GPU_CMD_SUBMIT_3D
        || submit_ctx != 7
        || payload_size != 32
        || ccmd != VIRGL_CCMD_CLEAR
        || buffers != 0x0000_0007
        || r == 0
        || g == 0
        || b == 0
        || a != 0x3F80_0000
        || !(r < g && g < b && b < a)
        || depth != 0x3F80_0000
        || stencil != 0
    {
        return false;
    }

    let zero_pkt = encode_submit_3d_clear(7, 0x0000_0000);
    read_le_u32(&zero_pkt, 40) == 0
        && read_le_u32(&zero_pkt, 44) == 0
        && read_le_u32(&zero_pkt, 48) == 0
        && read_le_u32(&zero_pkt, 52) == 0
}

// ============================================================================
// Bare-Metal Intel Gen9/Gen12/Xe & AMD DCN Display Pipe HAL (v81.0.0)
// ============================================================================

/// Intel Gen9/Gen12/Xe Pipe A configuration register (`PIPECONF_A`).
#[allow(dead_code)]
pub const INTEL_PIPE_CONF_A: u32 = 0x70008;
/// Intel Skylake/Xe Universal Plane 1 Pipe A control register (`PLANE_CTL_1_A`).
#[allow(dead_code)]
pub const INTEL_PLANE_CTL_1_A: u32 = 0x70180;
/// Intel Skylake/Xe Universal Plane 1 Pipe A surface base address (`PLANE_SURF_1_A`, latches on VBlank).
#[allow(dead_code)]
pub const INTEL_PLANE_SURF_1_A: u32 = 0x7019C;
/// Intel Pipe A current vertical scanline counter (`PIPE_DSL_A` / `PIPE_SCANLINE_A`).
#[allow(dead_code)]
pub const INTEL_PIPE_SCANLINE_A: u32 = 0x70000;
/// Intel Gen8+/Xe Display Engine Pipe A Interrupt Status Register (`GEN8_DE_PIPE_A_ISR`).
#[allow(dead_code)]
pub const INTEL_GEN8_DE_PIPE_A_ISR: u32 = 0x44400;
/// Intel Pipe A hardware cursor control register (`CUR_CTL_A`).
#[allow(dead_code)]
pub const INTEL_CUR_CTL_A: u32 = 0x70080;
/// Intel Pipe A hardware cursor surface physical base register (`CUR_BASE_A`).
#[allow(dead_code)]
pub const INTEL_CUR_BASE_A: u32 = 0x70084;
/// Intel Pipe A hardware cursor sign-magnitude position register (`CUR_POS_A`).
#[allow(dead_code)]
pub const INTEL_CUR_POS_A: u32 = 0x70088;

/// AMD DCN CRTC vertical frame counter status register (`CRTC_STATUS_FRAME_COUNT`).
#[allow(dead_code)]
pub const AMD_DCN_CRTC_STATUS_FRAME_COUNT: u32 = 0x6E98;
/// AMD DCN primary graphics surface base address register (`GRPH_PRIMARY_SURFACE_ADDR`).
#[allow(dead_code)]
pub const AMD_DCN_GRPH_PRIMARY_SURFACE_ADDR: u32 = 0x6810;
/// AMD DCN hardware cursor mode/enable control register (`CUR_CONTROL`).
#[allow(dead_code)]
pub const AMD_DCN_CUR_CONTROL: u32 = 0x6998;
/// AMD DCN hardware cursor position register (`CUR_POSITION`).
#[allow(dead_code)]
pub const AMD_DCN_CUR_POSITION: u32 = 0x69A8;
/// AMD DCN DisplayPort/HDMI Hotplug Detect interrupt status register (`HPD_INT_STATUS`).
#[allow(dead_code)]
pub const AMD_DCN_HPD_INT_STATUS: u32 = 0x601C;

/// Sign bit for negative X cursor origin in Intel `CUR_POS_A` & AMD `CUR_POSITION`.
#[allow(dead_code)]
pub const CUR_POS_X_SIGN_BIT: u32 = 1 << 15;
/// Sign bit for negative Y cursor origin in Intel `CUR_POS_A` & AMD `CUR_POSITION`.
#[allow(dead_code)]
pub const CUR_POS_Y_SIGN_BIT: u32 = 1 << 31;
/// 13-bit X/Y magnitude mask for Intel `CUR_POS_A` (`0..=8191`).
#[allow(dead_code)]
pub const INTEL_CUR_POS_MAG_MASK: u32 = 0x1FFF;
/// 14-bit X/Y magnitude mask for AMD DCN `CUR_POSITION` (`0..=16383`).
#[allow(dead_code)]
pub const AMD_CUR_POS_MAG_MASK: u32 = 0x3FFF;

/// Hardware cursor sprite width and height in pixels (`64x64`).
#[allow(dead_code)]
pub const HW_CURSOR_SIDE: usize = 64;
/// Total pixel count in a `64x64` ARGB8888 hardware cursor plane (`4096`).
#[allow(dead_code)]
pub const HW_CURSOR_PIXEL_COUNT: usize = HW_CURSOR_SIDE * HW_CURSOR_SIDE;

/// Hardware display scanout pipeline architecture selected by the GPU HAL.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuDisplayPipeArch {
    IntelGen9XePipeA,
    AmdDcnPipe0,
    VirtioGpuScanout,
    EfifbLinearFallback,
}

#[allow(dead_code)]
impl GpuDisplayPipeArch {
    /// Human-readable display pipeline identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IntelGen9XePipeA => "intel-gen9-xe-pipe-a",
            Self::AmdDcnPipe0 => "amd-dcn-pipe0",
            Self::VirtioGpuScanout => "virtio-gpu-scanout",
            Self::EfifbLinearFallback => "efifb-linear-fallback",
        }
    }

    /// MMIO register offset that latches the primary scanout surface address on VBlank.
    pub const fn primary_surface_reg(self) -> Option<u32> {
        match self {
            Self::IntelGen9XePipeA => Some(INTEL_PLANE_SURF_1_A),
            Self::AmdDcnPipe0 => Some(AMD_DCN_GRPH_PRIMARY_SURFACE_ADDR),
            Self::VirtioGpuScanout | Self::EfifbLinearFallback => None,
        }
    }

    /// MMIO register offset reporting VBlank / frame count status.
    pub const fn vblank_status_reg(self) -> Option<u32> {
        match self {
            Self::IntelGen9XePipeA => Some(INTEL_GEN8_DE_PIPE_A_ISR),
            Self::AmdDcnPipe0 => Some(AMD_DCN_CRTC_STATUS_FRAME_COUNT),
            Self::VirtioGpuScanout | Self::EfifbLinearFallback => None,
        }
    }

    /// MMIO register offset for the hardware cursor position plane.
    pub const fn cursor_position_reg(self) -> Option<u32> {
        match self {
            Self::IntelGen9XePipeA => Some(INTEL_CUR_POS_A),
            Self::AmdDcnPipe0 => Some(AMD_DCN_CUR_POSITION),
            Self::VirtioGpuScanout | Self::EfifbLinearFallback => None,
        }
    }
}

/// Tear-free triple-buffered VSync page-flip ring for Intel Gen9/Xe and AMD DCN display pipes.
///
/// Guarantees that `front_idx` is never overwritten or switched during active scanout lines
/// (`0..v_active`); queued page flips latch strictly inside the vertical blanking interval
/// (`v_active..v_total`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VsyncFlipRing {
    pub arch: GpuDisplayPipeArch,
    pub surfaces: [u64; 3],
    pub front_idx: usize,
    pub queued_idx: usize,
    pub vblank_seq: u64,
    pub pending_flip: bool,
    pub dropped_flips: u64,
    pub v_active: u32,
    pub v_total: u32,
    pub tear_prevented: u64,
}

#[allow(dead_code)]
impl VsyncFlipRing {
    /// Creates a triple-buffer page-flip ring initialized with `surfaces[0]` on scanout.
    pub const fn new(
        arch: GpuDisplayPipeArch,
        surfaces: [u64; 3],
        v_active: u32,
        v_total: u32,
    ) -> Self {
        let active = if v_active == 0 { 1080 } else { v_active };
        let total = if v_total <= active { active + 45 } else { v_total };
        Self {
            arch,
            surfaces,
            front_idx: 0,
            queued_idx: 0,
            vblank_seq: 0,
            pending_flip: false,
            dropped_flips: 0,
            v_active: active,
            v_total: total,
            tear_prevented: 0,
        }
    }

    /// Updates the active/total vertical scanline timing bounds on mode change.
    pub fn set_vertical_timing(&mut self, v_active: u32, v_total: u32) {
        let active = if v_active == 0 { 768 } else { v_active };
        let total = if v_total <= active { active + 38 } else { v_total };
        self.v_active = active;
        self.v_total = total;
    }

    /// Physical address of the buffer currently scanned out by the CRTC.
    pub const fn front_surface(&self) -> u64 {
        self.surfaces[self.front_idx]
    }

    /// Physical address of the most recently queued backbuffer awaiting VBlank latch.
    pub const fn queued_surface(&self) -> u64 {
        self.surfaces[self.queued_idx]
    }

    /// Returns `true` iff `scanline` lies inside the vertical blanking interval `[v_active, v_total)`.
    pub const fn is_in_vblank(&self, scanline: u32) -> bool {
        scanline >= self.v_active && scanline < self.v_total
    }

    /// Queues `phys_addr` into an off-screen triple-buffer slot without disturbing active scanout.
    ///
    /// If an earlier flip is still awaiting VBlank, mailbox replacement swaps to the third free
    /// ring slot and increments `dropped_flips`. Returns the target `vblank_seq` at which the
    /// queued flip will latch.
    pub fn submit_page_flip(&mut self, phys_addr: u64) -> u64 {
        let slot = if !self.pending_flip {
            (self.front_idx + 1) % 3
        } else {
            self.dropped_flips = self.dropped_flips.saturating_add(1);
            let mut candidate = 0usize;
            let mut idx = 0usize;
            while idx < 3 {
                if idx != self.front_idx && idx != self.queued_idx {
                    candidate = idx;
                    break;
                }
                idx += 1;
            }
            if candidate == self.front_idx {
                (self.front_idx + 1) % 3
            } else {
                candidate
            }
        };

        self.surfaces[slot] = phys_addr;
        self.queued_idx = slot;
        self.pending_flip = true;
        self.vblank_seq.saturating_add(1)
    }

    /// Processes a vertical blank interrupt at `scanline`.
    ///
    /// Tearing prevention check: if `scanline` falls inside active scanout (`< v_active`) or
    /// outside `[v_active, v_total)`, the latch is rejected (`tear_prevented` increments) and
    /// `false` is returned. Inside VBlank, `vblank_seq` advances and any `pending_flip` is
    /// atomically latched into `front_idx`, returning `true` when a queued flip latched.
    pub fn on_vblank_irq(&mut self, scanline: u32) -> bool {
        if !self.is_in_vblank(scanline) {
            self.tear_prevented = self.tear_prevented.saturating_add(1);
            return false;
        }
        self.vblank_seq = self.vblank_seq.saturating_add(1);
        if self.pending_flip {
            self.front_idx = self.queued_idx;
            self.pending_flip = false;
            true
        } else {
            false
        }
    }

    /// Encodes the `(mmio_reg_offset, reg_value)` pair to program the latched primary surface
    /// on Intel Gen9/Xe (`PLANE_SURF_1_A`, 4 KiB aligned) or AMD DCN (`GRPH_PRIMARY_SURFACE_ADDR`,
    /// 256-byte aligned `[39:8]`).
    pub const fn encode_primary_surface_mmio(&self) -> Option<(u32, u32)> {
        let addr = self.surfaces[self.front_idx];
        match self.arch {
            GpuDisplayPipeArch::IntelGen9XePipeA => {
                Some((INTEL_PLANE_SURF_1_A, (addr as u32) & !0xFFF))
            }
            GpuDisplayPipeArch::AmdDcnPipe0 => {
                Some((AMD_DCN_GRPH_PRIMARY_SURFACE_ADDR, (addr >> 8) as u32))
            }
            GpuDisplayPipeArch::VirtioGpuScanout | GpuDisplayPipeArch::EfifbLinearFallback => None,
        }
    }
}

/// Hardware cursor overlay plane (`64x64` premultiplied ARGB8888) supporting Intel `CUR_POS_A`
/// and AMD DCN `CUR_POSITION` sign-magnitude MMIO packing plus clipped software scanline blending.
#[allow(dead_code)]
#[derive(Clone)]
pub struct HwCursorPlane {
    pub buffer: [u32; HW_CURSOR_PIXEL_COUNT],
    pub x: i32,
    pub y: i32,
    pub hotspot_x: u8,
    pub hotspot_y: u8,
    pub visible: bool,
}

impl Default for HwCursorPlane {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl HwCursorPlane {
    /// Creates an empty, hidden `64x64` hardware cursor plane at `(0, 0)`.
    pub const fn new() -> Self {
        Self {
            buffer: [0u32; HW_CURSOR_PIXEL_COUNT],
            x: 0,
            y: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            visible: false,
        }
    }

    /// Loads a `64x64` premultiplied `0xAARRGGBB` cursor image, clamping RGB channels to `<= A`.
    pub fn load_premultiplied_argb(&mut self, pixels: &[u32]) {
        let count = pixels.len().min(HW_CURSOR_PIXEL_COUNT);
        for i in 0..count {
            let px = pixels[i];
            let a = (px >> 24) & 0xFF;
            let r = ((px >> 16) & 0xFF).min(a);
            let g = ((px >> 8) & 0xFF).min(a);
            let b = (px & 0xFF).min(a);
            self.buffer[i] = (a << 24) | (r << 16) | (g << 8) | b;
        }
        for i in count..HW_CURSOR_PIXEL_COUNT {
            self.buffer[i] = 0;
        }
        self.visible = true;
    }

    /// Loads straight (unpremultiplied) `0xAARRGGBB` cursor pixels and converts them to
    /// premultiplied ARGB8888 using pure integer rounding.
    pub fn load_unpremultiplied_argb(&mut self, pixels: &[u32]) {
        let count = pixels.len().min(HW_CURSOR_PIXEL_COUNT);
        for i in 0..count {
            let px = pixels[i];
            let a = (px >> 24) & 0xFF;
            if a == 0 {
                self.buffer[i] = 0;
            } else if a == 255 {
                self.buffer[i] = px;
            } else {
                let r = (((px >> 16) & 0xFF) * a + 127) / 255;
                let g = (((px >> 8) & 0xFF) * a + 127) / 255;
                let b = ((px & 0xFF) * a + 127) / 255;
                self.buffer[i] = (a << 24) | (r << 16) | (g << 8) | b;
            }
        }
        for i in count..HW_CURSOR_PIXEL_COUNT {
            self.buffer[i] = 0;
        }
        self.visible = true;
    }

    /// Sets the cursor hotspot offset within the `64x64` sprite (clamped to `0..=63`).
    pub fn set_hotspot(&mut self, hotspot_x: u8, hotspot_y: u8) {
        self.hotspot_x = hotspot_x.min((HW_CURSOR_SIDE - 1) as u8);
        self.hotspot_y = hotspot_y.min((HW_CURSOR_SIDE - 1) as u8);
    }

    /// Moves the logical pointer tip to `(x, y)` without touching background framebuffer tiles.
    pub fn set_position(&mut self, x: i32, y: i32) {
        self.x = x;
        self.y = y;
    }

    /// Top-left sprite coordinate `(x - hotspot_x, y - hotspot_y)`, which may be negative near
    /// the top or left display edge.
    pub const fn sprite_origin(&self) -> (i32, i32) {
        (
            self.x.saturating_sub(self.hotspot_x as i32),
            self.y.saturating_sub(self.hotspot_y as i32),
        )
    }

    const fn pack_sign_magnitude(ox: i32, oy: i32, mag_mask: u32) -> u32 {
        let sx = if ox < 0 { CUR_POS_X_SIGN_BIT } else { 0 };
        let sy = if oy < 0 { CUR_POS_Y_SIGN_BIT } else { 0 };
        let raw_mx = ox.unsigned_abs();
        let raw_my = oy.unsigned_abs();
        let mx = if raw_mx > mag_mask { mag_mask } else { raw_mx };
        let my = if raw_my > mag_mask { mag_mask } else { raw_my };
        sy | (my << 16) | sx | mx
    }

    /// Packs `(x - hotspot_x, y - hotspot_y)` into Intel `CUR_POS_A` (`0x70088`) format:
    /// bit 15 = X sign, bits `12:0` = `|X|`, bit 31 = Y sign, bits `28:16` = `|Y|`.
    pub const fn pack_intel_cur_pos(&self) -> u32 {
        let (ox, oy) = self.sprite_origin();
        Self::pack_sign_magnitude(ox, oy, INTEL_CUR_POS_MAG_MASK)
    }

    /// Packs `(x - hotspot_x, y - hotspot_y)` into AMD DCN `CUR_POSITION` (`0x69A8`) sign-magnitude
    /// layout: bit 15 = X sign, bits `13:0` = `|X|`, bit 31 = Y sign, bits `29:16` = `|Y|`.
    pub const fn pack_amd_cur_position(&self) -> u32 {
        let (ox, oy) = self.sprite_origin();
        Self::pack_sign_magnitude(ox, oy, AMD_CUR_POS_MAG_MASK)
    }

    /// Returns `(mmio_reg_offset, encoded_position)` for hardware display pipes supporting
    /// dedicated cursor planes (`IntelGen9XePipeA` and `AmdDcnPipe0`).
    pub const fn pack_mmio_position(&self, arch: GpuDisplayPipeArch) -> Option<(u32, u32)> {
        match arch {
            GpuDisplayPipeArch::IntelGen9XePipeA => {
                Some((INTEL_CUR_POS_A, self.pack_intel_cur_pos()))
            }
            GpuDisplayPipeArch::AmdDcnPipe0 => {
                Some((AMD_DCN_CUR_POSITION, self.pack_amd_cur_position()))
            }
            GpuDisplayPipeArch::VirtioGpuScanout | GpuDisplayPipeArch::EfifbLinearFallback => None,
        }
    }

    /// Alpha-blends the intersecting row of the `64x64` premultiplied ARGB8888 cursor onto
    /// `dst_scanline` at vertical screen line `scanline_y`, clipping cleanly against negative
    /// left/top hotspot origins and right/bottom framebuffer bounds.
    ///
    /// Returns the number of non-transparent cursor pixels composited onto `dst_scanline`.
    pub fn composite_cursor_scanline(&self, scanline_y: i32, dst_scanline: &mut [u32]) -> usize {
        if !self.visible || dst_scanline.is_empty() {
            return 0;
        }
        let (ox, oy) = self.sprite_origin();
        let cy = scanline_y.saturating_sub(oy);
        if cy < 0 || cy >= (HW_CURSOR_SIDE as i32) {
            return 0;
        }

        let fb_w = dst_scanline.len().min(i32::MAX as usize) as i32;
        let start_x = ox.max(0);
        let end_x = ox.saturating_add(HW_CURSOR_SIDE as i32).min(fb_w);
        if start_x >= end_x {
            return 0;
        }

        let row_base = (cy as usize) * HW_CURSOR_SIDE;
        let mut blended = 0usize;

        for sx in start_x..end_x {
            let cx = (sx - ox) as usize;
            let src = self.buffer[row_base + cx];
            let sa = (src >> 24) & 0xFF;
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                dst_scanline[sx as usize] = src;
            } else {
                let sr = (src >> 16) & 0xFF;
                let sg = (src >> 8) & 0xFF;
                let sb = src & 0xFF;

                let dst = dst_scanline[sx as usize];
                let da = (dst >> 24) & 0xFF;
                let dr = (dst >> 16) & 0xFF;
                let dg = (dst >> 8) & 0xFF;
                let db = dst & 0xFF;

                let inv_a = 255 - sa;
                let out_a = (sa + (da * inv_a + 127) / 255).min(255);
                let out_r = (sr + (dr * inv_a + 127) / 255).min(255);
                let out_g = (sg + (dg * inv_a + 127) / 255).min(255);
                let out_b = (sb + (db * inv_a + 127) / 255).min(255);
                dst_scanline[sx as usize] = (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b;
            }
            blended += 1;
        }
        blended
    }
}
