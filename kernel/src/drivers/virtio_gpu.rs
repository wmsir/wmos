//! VirtIO 1.0 Modern PCI Hardware GPU Display Driver (`0x1AF4:0x1050`) — v39.0.0.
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
