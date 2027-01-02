//! Native ARM64 VirtIO-GPU-MMIO 2D Framebuffer Driver (`virtio-gpu-device`, ID=16).
//!
//! Zero-alloc, `#![no_std]` driver targeting QEMU `virt` (`0x0A00_0000`, stride `0x200`, 32 slots)
//! and Android AVF/pKVM virtual machines. Supports both VirtIO-MMIO v2 (modern) and v1 (legacy)
//! transports over a single 4 KiB-aligned static `.bss` split virtqueue and `640x480` `B8G8R8X8`
//! linear framebuffer (`1.2 MiB` in `.bss`).

use core::cell::UnsafeCell;
use core::mem::size_of;
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{compiler_fence, AtomicBool, AtomicU16, AtomicU32, Ordering};

pub const FB_W: usize = 640;
pub const FB_H: usize = 480;
pub const FB_PIXELS: usize = FB_W * FB_H;
pub const FB_BYTES: usize = FB_PIXELS * 4;

pub const HD_FB_W: usize = 1280;
pub const HD_FB_H: usize = 800;
pub const HD_FB_PIXELS: usize = HD_FB_W * HD_FB_H;
pub const HD_FB_BYTES: usize = HD_FB_PIXELS * 4;

const VIRTIO_MMIO_BASE: usize = 0x0A00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_SLOTS: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_DEVICE_GPU: u32 = 16;

// VirtIO-MMIO register offsets (VirtIO 1.1 §4.2.2 & §4.2.4 legacy)
const REG_MAGIC_VALUE: usize = 0x000;
const REG_VERSION: usize = 0x004;
const REG_DEVICE_ID: usize = 0x008;
const REG_DEVICE_FEATURES: usize = 0x010;
const REG_DEVICE_FEATURES_SEL: usize = 0x014;
const REG_DRIVER_FEATURES: usize = 0x020;
const REG_DRIVER_FEATURES_SEL: usize = 0x024;
const REG_GUEST_PAGE_SIZE: usize = 0x028; // v1 legacy
const REG_QUEUE_SEL: usize = 0x030;
const REG_QUEUE_NUM_MAX: usize = 0x034;
const REG_QUEUE_NUM: usize = 0x038;
const REG_QUEUE_ALIGN: usize = 0x03C; // v1 legacy
const REG_QUEUE_PFN: usize = 0x040; // v1 legacy
const REG_QUEUE_READY: usize = 0x044; // v2 modern
const REG_QUEUE_NOTIFY: usize = 0x050;
const REG_INTERRUPT_STATUS: usize = 0x060;
const REG_INTERRUPT_ACK: usize = 0x064;
const REG_STATUS: usize = 0x070;
const REG_QUEUE_DESC_LOW: usize = 0x080; // v2 modern
const REG_QUEUE_DESC_HIGH: usize = 0x084; // v2 modern
const REG_QUEUE_DRIVER_LOW: usize = 0x090; // v2 modern
const REG_QUEUE_DRIVER_HIGH: usize = 0x094; // v2 modern
const REG_QUEUE_DEVICE_LOW: usize = 0x0A0; // v2 modern
const REG_QUEUE_DEVICE_HIGH: usize = 0x0A4; // v2 modern

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const STATUS_FAILED: u32 = 128;

const QUEUE_SIZE: usize = 16;
const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;

const RESOURCE_ID: u32 = 1;
const RESOURCE_ID_HD: u32 = 2;

pub const VIRTIO_GPU_CMD_GET_DISPLAY_INFO: u32 = 0x0100;
pub const VIRTIO_GPU_CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
pub const VIRTIO_GPU_CMD_SET_SCANOUT: u32 = 0x0103;
pub const VIRTIO_GPU_CMD_RESOURCE_FLUSH: u32 = 0x0104;
pub const VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
pub const VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;

pub const VIRTIO_GPU_RESP_OK_NODATA: u32 = 0x1100;
pub const VIRTIO_GPU_RESP_OK_DISPLAY_INFO: u32 = 0x1101;
pub const VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM: u32 = 2;

#[derive(Clone, Copy)]
pub struct ArmGpuInfo {
    pub width: u32,
    pub height: u32,
    pub scanout_w: u32,
    pub scanout_h: u32,
    pub mmio_version: u32,
    pub resource_id: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct VirtqDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct VirtqAvail {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE],
    used_event: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct VirtqUsedElem {
    id: u32,
    len: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct VirtqUsed {
    flags: u16,
    idx: u16,
    ring: [VirtqUsedElem; QUEUE_SIZE],
    avail_event: u16,
}

/// Page 0 of the split virtqueue: 16 descriptors (`0x000..0x100`) followed immediately by
/// the available ring (`0x100..0x126`), satisfying both VirtIO v1 legacy and v2 modern layouts.
#[repr(C, align(4096))]
struct VirtqPage0 {
    desc: [VirtqDesc; QUEUE_SIZE],
    avail: VirtqAvail,
}

/// Page 1 of the split virtqueue: used ring aligned to `QUEUE_ALIGN = 4096` (`offset 0x1000`).
#[repr(C, align(4096))]
struct VirtqPage1 {
    used: VirtqUsed,
}

#[repr(C, align(4096))]
struct Virtq {
    page0: VirtqPage0,
    page1: VirtqPage1,
}

impl Virtq {
    const fn zeroed() -> Self {
        Self {
            page0: VirtqPage0 {
                desc: [VirtqDesc {
                    addr: 0,
                    len: 0,
                    flags: 0,
                    next: 0,
                }; QUEUE_SIZE],
                avail: VirtqAvail {
                    flags: 0,
                    idx: 0,
                    ring: [0; QUEUE_SIZE],
                    used_event: 0,
                },
            },
            page1: VirtqPage1 {
                used: VirtqUsed {
                    flags: 0,
                    idx: 0,
                    ring: [VirtqUsedElem { id: 0, len: 0 }; QUEUE_SIZE],
                    avail_event: 0,
                },
            },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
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
pub struct GpuRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl GpuRect {
    pub const fn full() -> Self {
        Self {
            x: 0,
            y: 0,
            width: FB_W as u32,
            height: FB_H as u32,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuDisplayOne {
    pub r: GpuRect,
    pub enabled: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuRespDisplayInfo {
    pub hdr: GpuCtrlHdr,
    pub pmodes: [GpuDisplayOne; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuResourceCreate2d {
    pub hdr: GpuCtrlHdr,
    pub resource_id: u32,
    pub format: u32,
    pub width: u32,
    pub height: u32,
}

impl GpuResourceCreate2d {
    pub const fn new(resource_id: u32, format: u32, width: u32, height: u32) -> Self {
        Self {
            hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_CREATE_2D),
            resource_id,
            format,
            width,
            height,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuAttachBacking {
    pub hdr: GpuCtrlHdr,
    pub resource_id: u32,
    pub nr_entries: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuMemEntry {
    pub addr: u64,
    pub length: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuAttachBackingReq {
    pub attach: GpuAttachBacking,
    pub entry: GpuMemEntry,
}

impl GpuAttachBackingReq {
    pub const fn new(resource_id: u32, addr: u64, length: u32) -> Self {
        Self {
            attach: GpuAttachBacking {
                hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING),
                resource_id,
                nr_entries: 1,
            },
            entry: GpuMemEntry {
                addr,
                length,
                padding: 0,
            },
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuSetScanout {
    pub hdr: GpuCtrlHdr,
    pub r: GpuRect,
    pub scanout_id: u32,
    pub resource_id: u32,
}

impl GpuSetScanout {
    pub const fn new(scanout_id: u32, resource_id: u32, r: GpuRect) -> Self {
        Self {
            hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_SET_SCANOUT),
            r,
            scanout_id,
            resource_id,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuTransferToHost2d {
    pub hdr: GpuCtrlHdr,
    pub r: GpuRect,
    pub offset: u64,
    pub resource_id: u32,
    pub padding: u32,
}

impl GpuTransferToHost2d {
    pub const fn new(resource_id: u32, r: GpuRect, offset: u64) -> Self {
        Self {
            hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D),
            r,
            offset,
            resource_id,
            padding: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct GpuResourceFlush {
    pub hdr: GpuCtrlHdr,
    pub r: GpuRect,
    pub resource_id: u32,
    pub padding: u32,
}

impl GpuResourceFlush {
    pub const fn new(resource_id: u32, r: GpuRect) -> Self {
        Self {
            hdr: GpuCtrlHdr::new(VIRTIO_GPU_CMD_RESOURCE_FLUSH),
            r,
            resource_id,
            padding: 0,
        }
    }
}

#[repr(C, align(4096))]
struct AlignedDma<T>(UnsafeCell<T>);

unsafe impl<T> Sync for AlignedDma<T> {}

impl<T> AlignedDma<T> {
    const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

#[repr(transparent)]
struct StateCell<T>(UnsafeCell<T>);

unsafe impl<T> Sync for StateCell<T> {}

impl<T> StateCell<T> {
    const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

#[derive(Clone, Copy)]
struct GpuState {
    mmio_base: usize,
    avail_idx: u16,
    last_used_idx: u16,
    hd_resource_ready: bool,
    info: ArmGpuInfo,
}

impl GpuState {
    const fn uninit() -> Self {
        Self {
            mmio_base: 0,
            avail_idx: 0,
            last_used_idx: 0,
            hd_resource_ready: false,
            info: ArmGpuInfo {
                width: FB_W as u32,
                height: FB_H as u32,
                scanout_w: FB_W as u32,
                scanout_h: FB_H as u32,
                mmio_version: 0,
                resource_id: RESOURCE_ID,
            },
        }
    }
}

static FB: AlignedDma<[u32; FB_PIXELS]> = AlignedDma::new([0u32; FB_PIXELS]);
static HD_FB: AlignedDma<[u32; HD_FB_PIXELS]> = AlignedDma::new([0u32; HD_FB_PIXELS]);
static ACTIVE_W: AtomicU32 = AtomicU32::new(FB_W as u32);
static ACTIVE_H: AtomicU32 = AtomicU32::new(FB_H as u32);
static CTRL_VQ: AlignedDma<Virtq> = AlignedDma::new(Virtq::zeroed());
static CTRL_CMD: AlignedDma<[u8; 4096]> = AlignedDma::new([0u8; 4096]);
static CTRL_RESP: AlignedDma<[u8; 4096]> = AlignedDma::new([0u8; 4096]);
static GPU_STATE: StateCell<GpuState> = StateCell::new(GpuState::uninit());
static GPU_READY: AtomicBool = AtomicBool::new(false);

#[inline]
fn dsb_sy() {
    compiler_fence(Ordering::SeqCst);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        core::sync::atomic::fence(Ordering::SeqCst);
    }
    compiler_fence(Ordering::SeqCst);
}

#[inline]
unsafe fn mmio_read32(base: usize, offset: usize) -> u32 {
    read_volatile((base + offset) as *const u32)
}

#[inline]
unsafe fn mmio_write32(base: usize, offset: usize, val: u32) {
    write_volatile((base + offset) as *mut u32, val);
}

fn find_virtio_gpu() -> Option<(usize, u32)> {
    for slot in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_BASE + slot * VIRTIO_MMIO_STRIDE;
        let magic = unsafe { mmio_read32(base, REG_MAGIC_VALUE) };
        if magic != VIRTIO_MAGIC {
            continue;
        }
        let ver = unsafe { mmio_read32(base, REG_VERSION) };
        let dev_id = unsafe { mmio_read32(base, REG_DEVICE_ID) };
        if dev_id == VIRTIO_DEVICE_GPU && (ver == 1 || ver == 2) {
            return Some((base, ver));
        }
    }
    None
}

fn send_ctrl_cmd(state: &mut GpuState, cmd_len: u32, resp_len: u32) -> Option<u32> {
    if (cmd_len as usize) > 4096 || (resp_len as usize) > 4096 {
        return None;
    }

    let vq = CTRL_VQ.as_ptr();
    let cmd_addr = CTRL_CMD.as_ptr() as u64;
    let resp_addr = CTRL_RESP.as_ptr() as u64;

    unsafe {
        write_bytes(CTRL_RESP.as_ptr() as *mut u8, 0, resp_len as usize);

        write_volatile(
            addr_of_mut!((*vq).page0.desc[0]),
            VirtqDesc {
                addr: cmd_addr,
                len: cmd_len,
                flags: VIRTQ_DESC_F_NEXT,
                next: 1,
            },
        );
        write_volatile(
            addr_of_mut!((*vq).page0.desc[1]),
            VirtqDesc {
                addr: resp_addr,
                len: resp_len,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );

        let ring_slot = (state.avail_idx as usize) % QUEUE_SIZE;
        write_volatile(addr_of_mut!((*vq).page0.avail.ring[ring_slot]), 0u16);
        dsb_sy();

        state.avail_idx = state.avail_idx.wrapping_add(1);
        write_volatile(addr_of_mut!((*vq).page0.avail.idx), state.avail_idx);
        dsb_sy();

        mmio_write32(state.mmio_base, REG_QUEUE_NOTIFY, 0);
        dsb_sy();

        let mut done = false;
        for _ in 0..2_000_000u32 {
            let cur_used = read_volatile(addr_of!((*vq).page1.used.idx));
            if cur_used != state.last_used_idx {
                dsb_sy();
                state.last_used_idx = cur_used;
                done = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !done {
            return None;
        }

        let isr = mmio_read32(state.mmio_base, REG_INTERRUPT_STATUS);
        if isr != 0 {
            mmio_write32(state.mmio_base, REG_INTERRUPT_ACK, isr);
        }

        Some(read_volatile(CTRL_RESP.as_ptr() as *const u32))
    }
}

fn setup_transport(base: usize, ver: u32) -> bool {
    let vq = CTRL_VQ.as_ptr();
    unsafe {
        write_bytes(vq as *mut u8, 0, size_of::<Virtq>());
        write_bytes(CTRL_CMD.as_ptr() as *mut u8, 0, 4096);
        write_bytes(CTRL_RESP.as_ptr() as *mut u8, 0, 4096);

        // Reset device
        mmio_write32(base, REG_STATUS, 0);
        dsb_sy();
        for _ in 0..10_000u32 {
            if mmio_read32(base, REG_STATUS) == 0 {
                break;
            }
            core::hint::spin_loop();
        }

        // Acknowledge device and claim driver ownership
        mmio_write32(base, REG_STATUS, STATUS_ACKNOWLEDGE);
        dsb_sy();
        mmio_write32(base, REG_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);
        dsb_sy();

        if ver == 2 {
            // VirtIO-MMIO v2 (modern): accept VIRTIO_F_VERSION_1 (bit 32) if offered, 0 for low 32 bits
            mmio_write32(base, REG_DEVICE_FEATURES_SEL, 1);
            dsb_sy();
            let feat_hi = mmio_read32(base, REG_DEVICE_FEATURES) & 1;

            mmio_write32(base, REG_DRIVER_FEATURES_SEL, 0);
            dsb_sy();
            mmio_write32(base, REG_DRIVER_FEATURES, 0);
            dsb_sy();
            mmio_write32(base, REG_DRIVER_FEATURES_SEL, 1);
            dsb_sy();
            mmio_write32(base, REG_DRIVER_FEATURES, feat_hi);
            dsb_sy();

            mmio_write32(
                base,
                REG_STATUS,
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
            );
            dsb_sy();
            if (mmio_read32(base, REG_STATUS) & STATUS_FEATURES_OK) == 0 {
                mmio_write32(base, REG_STATUS, STATUS_FAILED);
                return false;
            }

            // Configure Queue 0 (controlq)
            mmio_write32(base, REG_QUEUE_SEL, 0);
            dsb_sy();
            if mmio_read32(base, REG_QUEUE_READY) != 0 {
                mmio_write32(base, REG_STATUS, STATUS_FAILED);
                return false;
            }
            let qmax = mmio_read32(base, REG_QUEUE_NUM_MAX);
            if qmax < QUEUE_SIZE as u32 {
                mmio_write32(base, REG_STATUS, STATUS_FAILED);
                return false;
            }
            mmio_write32(base, REG_QUEUE_NUM, QUEUE_SIZE as u32);

            let desc_addr = addr_of!((*vq).page0.desc) as u64;
            let avail_addr = addr_of!((*vq).page0.avail) as u64;
            let used_addr = addr_of!((*vq).page1.used) as u64;

            mmio_write32(base, REG_QUEUE_DESC_LOW, desc_addr as u32);
            mmio_write32(base, REG_QUEUE_DESC_HIGH, (desc_addr >> 32) as u32);
            mmio_write32(base, REG_QUEUE_DRIVER_LOW, avail_addr as u32);
            mmio_write32(base, REG_QUEUE_DRIVER_HIGH, (avail_addr >> 32) as u32);
            mmio_write32(base, REG_QUEUE_DEVICE_LOW, used_addr as u32);
            mmio_write32(base, REG_QUEUE_DEVICE_HIGH, (used_addr >> 32) as u32);
            dsb_sy();

            mmio_write32(base, REG_QUEUE_READY, 1);
            dsb_sy();
            mmio_write32(
                base,
                REG_STATUS,
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK,
            );
            dsb_sy();
            true
        } else {
            // VirtIO-MMIO v1 (legacy)
            mmio_write32(base, REG_DRIVER_FEATURES_SEL, 0);
            dsb_sy();
            mmio_write32(base, REG_DRIVER_FEATURES, 0);
            dsb_sy();
            mmio_write32(base, REG_GUEST_PAGE_SIZE, 4096);
            dsb_sy();

            mmio_write32(base, REG_QUEUE_SEL, 0);
            dsb_sy();
            let qmax = mmio_read32(base, REG_QUEUE_NUM_MAX);
            if qmax < QUEUE_SIZE as u32 {
                mmio_write32(base, REG_STATUS, STATUS_FAILED);
                return false;
            }
            mmio_write32(base, REG_QUEUE_NUM, QUEUE_SIZE as u32);
            mmio_write32(base, REG_QUEUE_ALIGN, 4096);
            let ring_pfn = ((vq as u64) >> 12) as u32;
            mmio_write32(base, REG_QUEUE_PFN, ring_pfn);
            dsb_sy();

            mmio_write32(
                base,
                REG_STATUS,
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK,
            );
            dsb_sy();
            true
        }
    }
}

/// Scans VirtIO-MMIO for `virtio-gpu-device` (ID=16), initializes Queue 0 (`controlq`),
/// attaches the static `640x480` `.bss` framebuffer as resource `1`, and binds scanout `0`.
pub fn init() -> Option<ArmGpuInfo> {
    let (base, ver) = find_virtio_gpu()?;
    if !setup_transport(base, ver) {
        return None;
    }

    let mut state = GpuState {
        mmio_base: base,
        avail_idx: 0,
        last_used_idx: 0,
        hd_resource_ready: false,
        info: ArmGpuInfo {
            width: FB_W as u32,
            height: FB_H as u32,
            scanout_w: FB_W as u32,
            scanout_h: FB_H as u32,
            mmio_version: ver,
            resource_id: RESOURCE_ID,
        },
    };

    // 1. VIRTIO_GPU_CMD_GET_DISPLAY_INFO
    unsafe {
        write_volatile(
            CTRL_CMD.as_ptr() as *mut GpuCtrlHdr,
            GpuCtrlHdr::new(VIRTIO_GPU_CMD_GET_DISPLAY_INFO),
        );
    }
    if send_ctrl_cmd(
        &mut state,
        size_of::<GpuCtrlHdr>() as u32,
        size_of::<GpuRespDisplayInfo>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_DISPLAY_INFO)
    {
        let di = unsafe { read_volatile(CTRL_RESP.as_ptr() as *const GpuRespDisplayInfo) };
        if di.pmodes[0].enabled != 0 && di.pmodes[0].r.width > 0 && di.pmodes[0].r.height > 0 {
            state.info.scanout_w = di.pmodes[0].r.width;
            state.info.scanout_h = di.pmodes[0].r.height;
        }
    }

    // 2. VIRTIO_GPU_CMD_RESOURCE_CREATE_2D (res_id=1, B8G8R8X8_UNORM, 640x480)
    unsafe {
        write_volatile(
            CTRL_CMD.as_ptr() as *mut GpuResourceCreate2d,
            GpuResourceCreate2d::new(
                RESOURCE_ID,
                VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM,
                FB_W as u32,
                FB_H as u32,
            ),
        );
    }
    if send_ctrl_cmd(
        &mut state,
        size_of::<GpuResourceCreate2d>() as u32,
        size_of::<GpuCtrlHdr>() as u32,
    ) != Some(VIRTIO_GPU_RESP_OK_NODATA)
    {
        return None;
    }

    // 3. VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING (single contiguous .bss framebuffer)
    let fb_phys = FB.as_ptr() as u64;
    unsafe {
        write_volatile(
            CTRL_CMD.as_ptr() as *mut GpuAttachBackingReq,
            GpuAttachBackingReq::new(RESOURCE_ID, fb_phys, FB_BYTES as u32),
        );
    }
    if send_ctrl_cmd(
        &mut state,
        size_of::<GpuAttachBackingReq>() as u32,
        size_of::<GpuCtrlHdr>() as u32,
    ) != Some(VIRTIO_GPU_RESP_OK_NODATA)
    {
        return None;
    }

    // 4. VIRTIO_GPU_CMD_SET_SCANOUT (scanout_id=0, res_id=1, 0,0,640,480)
    unsafe {
        write_volatile(
            CTRL_CMD.as_ptr() as *mut GpuSetScanout,
            GpuSetScanout::new(0, RESOURCE_ID, GpuRect::full()),
        );
    }
    if send_ctrl_cmd(
        &mut state,
        size_of::<GpuSetScanout>() as u32,
        size_of::<GpuCtrlHdr>() as u32,
    ) != Some(VIRTIO_GPU_RESP_OK_NODATA)
    {
        return None;
    }

    unsafe {
        *GPU_STATE.as_ptr() = state;
    }
    ACTIVE_W.store(FB_W as u32, Ordering::Release);
    ACTIVE_H.store(FB_H as u32, Ordering::Release);
    GPU_READY.store(true, Ordering::Release);
    Some(state.info)
}

/// Returns the active framebuffer resolution `(width, height)`. Defaults to `(640, 480)`.
pub fn active_resolution() -> (u32, u32) {
    (
        ACTIVE_W.load(Ordering::Acquire),
        ACTIVE_H.load(Ordering::Acquire),
    )
}

/// Dynamically switches the ARM64 framebuffer resolution between `(640, 480)` and `(1280, 800)`.
/// When live VirtIO-GPU MMIO hardware is active, lazily creates/attaches the HD 2D resource
/// (`RESOURCE_ID_HD = 2`) and rebinds scanout `0`. In offscreen/software mode (before `init()`
/// or on host test targets), reconfigures the active backing buffer metadata cleanly.
pub fn set_resolution(w: u32, h: u32) -> bool {
    let (target_res_id, target_scale, target_bytes, target_ptr) =
        if w == FB_W as u32 && h == FB_H as u32 {
            (RESOURCE_ID, 100u16, FB_BYTES as u32, FB.as_ptr() as u64)
        } else if w == HD_FB_W as u32 && h == HD_FB_H as u32 {
            (
                RESOURCE_ID_HD,
                200u16,
                HD_FB_BYTES as u32,
                HD_FB.as_ptr() as u64,
            )
        } else {
            return false;
        };

    if is_ready() {
        let state = unsafe { &mut *GPU_STATE.as_ptr() };
        if target_res_id == RESOURCE_ID_HD && !state.hd_resource_ready {
            unsafe {
                write_volatile(
                    CTRL_CMD.as_ptr() as *mut GpuResourceCreate2d,
                    GpuResourceCreate2d::new(
                        RESOURCE_ID_HD,
                        VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM,
                        HD_FB_W as u32,
                        HD_FB_H as u32,
                    ),
                );
            }
            if send_ctrl_cmd(
                state,
                size_of::<GpuResourceCreate2d>() as u32,
                size_of::<GpuCtrlHdr>() as u32,
            ) != Some(VIRTIO_GPU_RESP_OK_NODATA)
            {
                return false;
            }

            unsafe {
                write_volatile(
                    CTRL_CMD.as_ptr() as *mut GpuAttachBackingReq,
                    GpuAttachBackingReq::new(RESOURCE_ID_HD, target_ptr, target_bytes),
                );
            }
            if send_ctrl_cmd(
                state,
                size_of::<GpuAttachBackingReq>() as u32,
                size_of::<GpuCtrlHdr>() as u32,
            ) != Some(VIRTIO_GPU_RESP_OK_NODATA)
            {
                return false;
            }
            state.hd_resource_ready = true;
        }

        let rect = GpuRect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        unsafe {
            write_volatile(
                CTRL_CMD.as_ptr() as *mut GpuSetScanout,
                GpuSetScanout::new(0, target_res_id, rect),
            );
        }
        if send_ctrl_cmd(
            state,
            size_of::<GpuSetScanout>() as u32,
            size_of::<GpuCtrlHdr>() as u32,
        ) != Some(VIRTIO_GPU_RESP_OK_NODATA)
        {
            return false;
        }

        state.info.width = w;
        state.info.height = h;
        state.info.resource_id = target_res_id;
    } else {
        let state = unsafe { &mut *GPU_STATE.as_ptr() };
        state.info.width = w;
        state.info.height = h;
        state.info.resource_id = target_res_id;
    }

    ACTIVE_W.store(w, Ordering::Release);
    ACTIVE_H.store(h, Ordering::Release);
    ACTIVE_HIDPI_SCALE_X100.store(target_scale, Ordering::Release);
    true
}

/// Returns mutable access to the active backing framebuffer slice along with `(width, height)`.
pub fn active_framebuffer_mut() -> (&'static mut [u32], usize, usize) {
    let (w, h) = active_resolution();
    if w == HD_FB_W as u32 && h == HD_FB_H as u32 {
        (
            unsafe { core::slice::from_raw_parts_mut(HD_FB.as_ptr() as *mut u32, HD_FB_PIXELS) },
            HD_FB_W,
            HD_FB_H,
        )
    } else {
        (
            unsafe { core::slice::from_raw_parts_mut(FB.as_ptr() as *mut u32, FB_PIXELS) },
            FB_W,
            FB_H,
        )
    }
}

/// Returns mutable access to the static `640x480` `B8G8R8X8` (`0x00RRGGBB`) framebuffer.
pub fn framebuffer_mut() -> &'static mut [u32; FB_W * FB_H] {
    unsafe { &mut *FB.as_ptr() }
}

/// Transfers the active framebuffer (`640x480` or `1280x800`) to host memory and flushes scanout `0`.
pub fn flush() -> bool {
    if !is_ready() {
        return false;
    }
    dsb_sy();
    let state = unsafe { &mut *GPU_STATE.as_ptr() };
    let rect = GpuRect {
        x: 0,
        y: 0,
        width: state.info.width,
        height: state.info.height,
    };

    unsafe {
        write_volatile(
            CTRL_CMD.as_ptr() as *mut GpuTransferToHost2d,
            GpuTransferToHost2d::new(state.info.resource_id, rect, 0),
        );
    }
    let ok_xfer = send_ctrl_cmd(
        state,
        size_of::<GpuTransferToHost2d>() as u32,
        size_of::<GpuCtrlHdr>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_NODATA);
    if !ok_xfer {
        return false;
    }

    unsafe {
        write_volatile(
            CTRL_CMD.as_ptr() as *mut GpuResourceFlush,
            GpuResourceFlush::new(state.info.resource_id, rect),
        );
    }
    send_ctrl_cmd(
        state,
        size_of::<GpuResourceFlush>() as u32,
        size_of::<GpuCtrlHdr>() as u32,
    ) == Some(VIRTIO_GPU_RESP_OK_NODATA)
}

pub fn is_ready() -> bool {
    GPU_READY.load(Ordering::Acquire)
}

pub fn info() -> Option<ArmGpuInfo> {
    if !is_ready() {
        return None;
    }
    Some(unsafe { (*GPU_STATE.as_ptr()).info })
}

/// Standard ARM64 Apple/mobile/desktop display mode descriptor with integer HiDPI scale (`scale_x100`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmDisplayMode {
    pub width: u32,
    pub height: u32,
    pub scale_x100: u16,
    pub refresh_hz: u16,
    pub profile: &'static str,
}

impl ArmDisplayMode {
    /// Logical width in density-independent points (`width * 100 / scale_x100`).
    pub const fn logical_width(&self) -> u32 {
        let s = if self.scale_x100 == 0 {
            100
        } else {
            self.scale_x100 as u64
        };
        (((self.width as u64) * 100) / s) as u32
    }

    /// Logical height in density-independent points (`height * 100 / scale_x100`).
    pub const fn logical_height(&self) -> u32 {
        let s = if self.scale_x100 == 0 {
            100
        } else {
            self.scale_x100 as u64
        };
        (((self.height as u64) * 100) / s) as u32
    }

    /// Returns true when the mode renders at Retina (`>= 2x`) pixel density.
    pub const fn is_retina(&self) -> bool {
        self.scale_x100 >= 200
    }

    /// Returns true when the panel orientation is portrait (`height > width`).
    pub const fn is_portrait(&self) -> bool {
        self.height > self.width
    }
}

/// Four standard ARM64 display modes spanning desktop SD, tablet HiDPI, Retina 2x, and mobile portrait.
pub const ARM_DISPLAY_MODES: [ArmDisplayMode; 4] = [
    ArmDisplayMode {
        width: 640,
        height: 480,
        scale_x100: 100,
        refresh_hz: 60,
        profile: "Desktop 1x",
    },
    ArmDisplayMode {
        width: 1024,
        height: 768,
        scale_x100: 150,
        refresh_hz: 60,
        profile: "Tablet HiDPI 1.5x",
    },
    ArmDisplayMode {
        width: 1280,
        height: 800,
        scale_x100: 200,
        refresh_hz: 120,
        profile: "Retina 2x",
    },
    ArmDisplayMode {
        width: 544,
        height: 960,
        scale_x100: 200,
        refresh_hz: 120,
        profile: "Mobile Portrait 2x",
    },
];

/// Returns the static table of all 4 standard ARM64 display modes.
pub const fn standard_display_modes() -> &'static [ArmDisplayMode; 4] {
    &ARM_DISPLAY_MODES
}

static ACTIVE_HIDPI_SCALE_X100: AtomicU16 = AtomicU16::new(100);

/// Returns the active HiDPI pixel scale factor in hundredths (`100` = 1x, `150` = 1.5x, `200` = 2x).
pub fn active_hidpi_scale_x100() -> u16 {
    ACTIVE_HIDPI_SCALE_X100.load(Ordering::Acquire)
}

/// Sets the active HiDPI pixel scale factor in hundredths, clamped to `100..=300`.
pub fn set_hidpi_scale_x100(scale_x100: u16) -> u16 {
    let clamped = if scale_x100 < 100 {
        100
    } else if scale_x100 > 300 {
        300
    } else {
        scale_x100
    };
    ACTIVE_HIDPI_SCALE_X100.store(clamped, Ordering::Release);
    clamped
}

/// Pure-integer rounded logical-to-physical coordinate scaler (`(logical * scale_x100 + 50) / 100`).
#[inline]
pub const fn scale_px(logical: usize, scale_x100: u16) -> usize {
    let s = if scale_x100 == 0 {
        100
    } else {
        scale_x100 as u64
    };
    (((logical as u64).saturating_mul(s).saturating_add(50)) / 100) as usize
}

/// Selects the matching standard `ArmDisplayMode` from DTB/scanout panel dimensions.
pub const fn detect_display_mode_from_dtb(dtb_w: u32, dtb_h: u32) -> ArmDisplayMode {
    if dtb_w == 0 || dtb_h == 0 {
        return ARM_DISPLAY_MODES[0];
    }
    if dtb_h > dtb_w {
        return ARM_DISPLAY_MODES[3];
    }
    if dtb_w >= 1200 || dtb_h >= 800 {
        return ARM_DISPLAY_MODES[2];
    }
    if dtb_w >= 900 || dtb_h >= 640 {
        return ARM_DISPLAY_MODES[1];
    }
    ARM_DISPLAY_MODES[0]
}

/// Returns the standard display mode matching the active HiDPI scale factor.
pub fn active_display_mode() -> ArmDisplayMode {
    let scale = active_hidpi_scale_x100();
    if scale >= 200 {
        ARM_DISPLAY_MODES[2]
    } else if scale >= 150 {
        ARM_DISPLAY_MODES[1]
    } else {
        ARM_DISPLAY_MODES[0]
    }
}

// ============================================================================
// Wave 2 (v92.0.0): MIPI-DSI DCS Packetizer & SimpleFB Orientation Handoff
// ============================================================================

/// MIPI-DSI Data Type: DCS Short Write, 0 parameters.
pub const DSI_DT_DCS_SHORT_WRITE_0: u8 = 0x05;
/// MIPI-DSI Data Type: DCS Short Write, 1 parameter.
pub const DSI_DT_DCS_SHORT_WRITE_1: u8 = 0x15;
/// MIPI-DSI Data Type: DCS Long Write (16-bit WC + payload + 16-bit CCITT CRC).
pub const DSI_DT_DCS_LONG_WRITE: u8 = 0x39;

/// MIPI DCS Command: Software Reset (`0x01`).
pub const DCS_CMD_SWRESET: u8 = 0x01;
/// MIPI DCS Command: Sleep Out (`0x11`).
pub const DCS_CMD_SLPOUT: u8 = 0x11;
/// MIPI DCS Command: Display On (`0x29`).
pub const DCS_CMD_DISPON: u8 = 0x29;
/// MIPI DCS Command: Column Address Set (`0x2A`).
pub const DCS_CMD_CASET: u8 = 0x2A;
/// MIPI DCS Command: Page Address Set (`0x2B`).
pub const DCS_CMD_PASET: u8 = 0x2B;
/// MIPI DCS Command: Tearing Effect Line On (`0x35`, VSync).
pub const DCS_CMD_TEON: u8 = 0x35;
/// MIPI DCS Command: Interface Pixel Format (`0x3A`).
pub const DCS_CMD_COLMOD: u8 = 0x3A;
/// MIPI DCS `COLMOD` 24-bit RGB888 value (`0x77`).
pub const DCS_COLMOD_24BPP: u8 = 0x77;

const DSI_ECC_MASKS: [u32; 6] = [
    0x00F1_2CB7, // P0
    0x00F2_555B, // P1
    0x0074_9A6D, // P2
    0x00B8_E38E, // P3
    0x00DF_03F0, // P4
    0x00EF_FC00, // P5
];

/// Computes the exact 6-bit MIPI-DSI v1.3 Hamming SEC-DED ECC byte (`P5..P0`, `P7=P6=0`)
/// over the 24-bit little-endian packet header word `b0 | (b1 << 8) | (b2 << 16)`.
pub const fn compute_mipi_dsi_ecc(hdr24: u32) -> u8 {
    let data = hdr24 & 0x00FF_FFFF;
    let mut ecc = 0u8;
    let mut bit = 0usize;
    while bit < 6 {
        let parity = (data & DSI_ECC_MASKS[bit]).count_ones() & 1;
        if parity != 0 {
            ecc |= 1u8 << bit;
        }
        bit += 1;
    }
    ecc
}

/// Computes the MIPI-DSI 16-bit CCITT CRC (`0x8408` reflected polynomial, `0xFFFF` seed)
/// over a Long Write packet payload.
pub const fn compute_mipi_dsi_crc16(payload: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    let mut i = 0usize;
    while i < payload.len() {
        crc ^= payload[i] as u16;
        let mut bit = 0u8;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x8408;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        i += 1;
    }
    crc
}

/// Framed MIPI-DSI Short (`0x05` / `0x15`) or Long (`0x39`) DCS packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MipiDsiPacket {
    pub vc: u8,
    pub data_type: u8,
    pub header: [u8; 4],
    pub wire: [u8; 72],
    pub wire_len: usize,
    pub crc16: Option<u16>,
}

impl MipiDsiPacket {
    /// Frames a 4-byte MIPI-DSI DCS Short Write (0 parameters, DT `0x05`).
    pub const fn short_write_0(vc: u8, dcs_cmd: u8) -> Self {
        let data_id = ((vc & 0x03) << 6) | (DSI_DT_DCS_SHORT_WRITE_0 & 0x3F);
        let hdr24 = (data_id as u32) | ((dcs_cmd as u32) << 8);
        let ecc = compute_mipi_dsi_ecc(hdr24);
        let header = [data_id, dcs_cmd, 0x00, ecc];
        let mut wire = [0u8; 72];
        wire[0] = header[0];
        wire[1] = header[1];
        wire[2] = header[2];
        wire[3] = header[3];
        Self {
            vc: vc & 0x03,
            data_type: DSI_DT_DCS_SHORT_WRITE_0,
            header,
            wire,
            wire_len: 4,
            crc16: None,
        }
    }

    /// Frames a 4-byte MIPI-DSI DCS Short Write (1 parameter, DT `0x15`).
    pub const fn short_write_1(vc: u8, dcs_cmd: u8, param: u8) -> Self {
        let data_id = ((vc & 0x03) << 6) | (DSI_DT_DCS_SHORT_WRITE_1 & 0x3F);
        let hdr24 = (data_id as u32) | ((dcs_cmd as u32) << 8) | ((param as u32) << 16);
        let ecc = compute_mipi_dsi_ecc(hdr24);
        let header = [data_id, dcs_cmd, param, ecc];
        let mut wire = [0u8; 72];
        wire[0] = header[0];
        wire[1] = header[1];
        wire[2] = header[2];
        wire[3] = header[3];
        Self {
            vc: vc & 0x03,
            data_type: DSI_DT_DCS_SHORT_WRITE_1,
            header,
            wire,
            wire_len: 4,
            crc16: None,
        }
    }

    /// Frames a MIPI-DSI DCS Long Write (DT `0x39`) with 16-bit little-endian Word Count,
    /// 6-bit header Hamming ECC, payload (`1..=64` bytes), and trailing 16-bit CCITT CRC.
    pub fn long_write(vc: u8, payload: &[u8]) -> Result<Self, &'static str> {
        if payload.is_empty() || payload.len() > 64 {
            return Err("mipi-dsi: long write payload must be 1..=64 bytes");
        }
        let wc = payload.len() as u16;
        let wc_lo = (wc & 0xFF) as u8;
        let wc_hi = (wc >> 8) as u8;
        let data_id = ((vc & 0x03) << 6) | (DSI_DT_DCS_LONG_WRITE & 0x3F);
        let hdr24 = (data_id as u32) | ((wc_lo as u32) << 8) | ((wc_hi as u32) << 16);
        let ecc = compute_mipi_dsi_ecc(hdr24);
        let header = [data_id, wc_lo, wc_hi, ecc];
        let crc = compute_mipi_dsi_crc16(payload);
        let crc_bytes = crc.to_le_bytes();

        let mut wire = [0u8; 72];
        wire[0..4].copy_from_slice(&header);
        wire[4..4 + payload.len()].copy_from_slice(payload);
        wire[4 + payload.len()] = crc_bytes[0];
        wire[5 + payload.len()] = crc_bytes[1];

        Ok(Self {
            vc: vc & 0x03,
            data_type: DSI_DT_DCS_LONG_WRITE,
            header,
            wire,
            wire_len: 6 + payload.len(),
            crc16: Some(crc),
        })
    }

    /// Returns the complete on-wire MIPI-DSI packet byte slice.
    pub fn as_bytes(&self) -> &[u8] {
        &self.wire[..self.wire_len]
    }

    /// Returns the Long Write payload slice, or an empty slice for Short Writes.
    pub fn payload_bytes(&self) -> &[u8] {
        if self.data_type == DSI_DT_DCS_LONG_WRITE && self.wire_len >= 6 {
            &self.wire[4..self.wire_len - 2]
        } else {
            &[]
        }
    }

    /// Validates both the 6-bit header Hamming ECC and (for Long Writes) the 16-bit CCITT CRC.
    pub fn verify(&self) -> bool {
        if self.wire_len < 4 || self.wire_len > self.wire.len() {
            return false;
        }
        let hdr24 =
            (self.wire[0] as u32) | ((self.wire[1] as u32) << 8) | ((self.wire[2] as u32) << 16);
        if compute_mipi_dsi_ecc(hdr24) != self.wire[3] {
            return false;
        }
        let dt = self.wire[0] & 0x3F;
        match dt {
            DSI_DT_DCS_SHORT_WRITE_0 | DSI_DT_DCS_SHORT_WRITE_1 => self.wire_len == 4,
            DSI_DT_DCS_LONG_WRITE => {
                let wc = u16::from_le_bytes([self.wire[1], self.wire[2]]) as usize;
                if wc == 0 || self.wire_len != 6 + wc {
                    return false;
                }
                let payload = &self.wire[4..4 + wc];
                let rx_crc = u16::from_le_bytes([self.wire[4 + wc], self.wire[5 + wc]]);
                compute_mipi_dsi_crc16(payload) == rx_crc
            }
            _ => false,
        }
    }
}

/// Builds the 7-command MIPI-DSI DCS panel power-on initialization sequence:
/// `SWRESET (0x01)` -> `SLPOUT (0x11)` -> `COLMOD (0x3A=0x77 24bpp)` ->
/// `CASET (0x2A)` -> `PASET (0x2B)` -> `TEON (0x35 VSync)` -> `DISPON (0x29)`.
pub fn build_mipi_dsi_power_on_sequence(
    vc: u8,
    width: u16,
    height: u16,
) -> Result<[MipiDsiPacket; 7], &'static str> {
    if width == 0 || height == 0 {
        return Err("mipi-dsi: panel width and height must be non-zero");
    }
    let x_end = width - 1;
    let y_end = height - 1;
    let caset = MipiDsiPacket::long_write(
        vc,
        &[
            DCS_CMD_CASET,
            0x00,
            0x00,
            (x_end >> 8) as u8,
            (x_end & 0xFF) as u8,
        ],
    )?;
    let paset = MipiDsiPacket::long_write(
        vc,
        &[
            DCS_CMD_PASET,
            0x00,
            0x00,
            (y_end >> 8) as u8,
            (y_end & 0xFF) as u8,
        ],
    )?;
    Ok([
        MipiDsiPacket::short_write_0(vc, DCS_CMD_SWRESET),
        MipiDsiPacket::short_write_0(vc, DCS_CMD_SLPOUT),
        MipiDsiPacket::short_write_1(vc, DCS_CMD_COLMOD, DCS_COLMOD_24BPP),
        caset,
        paset,
        MipiDsiPacket::short_write_1(vc, DCS_CMD_TEON, 0x00),
        MipiDsiPacket::short_write_0(vc, DCS_CMD_DISPON),
    ])
}

/// Mobile panel clockwise display orientation (`0°` / `90°` / `180°` / `270°`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayRotation {
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

/// Maps raw unrotated touch coordinates `(raw_x, raw_y)` on a `panel_w x panel_h` panel
/// into logical rotated display coordinates for `0°` / `90°` / `180°` / `270°`.
pub const fn transform_touch_to_display(
    raw_x: u16,
    raw_y: u16,
    panel_w: u16,
    panel_h: u16,
    rotation: DisplayRotation,
) -> (u16, u16) {
    if panel_w == 0 || panel_h == 0 {
        return (0, 0);
    }
    let w_max = panel_w - 1;
    let h_max = panel_h - 1;
    let x = if raw_x > w_max { w_max } else { raw_x };
    let y = if raw_y > h_max { h_max } else { raw_y };
    match rotation {
        DisplayRotation::Deg0 => (x, y),
        DisplayRotation::Deg90 => (h_max - y, x),
        DisplayRotation::Deg180 => (w_max - x, h_max - y),
        DisplayRotation::Deg270 => (y, w_max - x),
    }
}

/// Bootloader `simple-framebuffer` scanout handoff descriptor with portrait/landscape rotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimpleFbHandoff {
    pub phys_base: u64,
    pub size_bytes: u64,
    pub hw_width: u32,
    pub hw_height: u32,
    pub stride_bytes: u32,
    pub has_alpha: bool,
    pub rotation: DisplayRotation,
}

impl SimpleFbHandoff {
    /// Validates and constructs a `SimpleFbHandoff` from FDT `simple-framebuffer` properties.
    pub const fn from_params(
        phys_base: u64,
        size_bytes: u64,
        hw_width: u32,
        hw_height: u32,
        stride_bytes: u32,
        has_alpha: bool,
        rotation: DisplayRotation,
    ) -> Result<Self, &'static str> {
        if phys_base == 0 || hw_width == 0 || hw_height == 0 {
            return Err("simplefb: zero base address or dimensions");
        }
        let min_stride = match hw_width.checked_mul(4) {
            Some(v) => v,
            None => return Err("simplefb: stride overflow"),
        };
        if stride_bytes < min_stride {
            return Err("simplefb: stride smaller than width * 4");
        }
        let min_size = (stride_bytes as u64) * (hw_height as u64);
        if size_bytes < min_size {
            return Err("simplefb: memory region smaller than framebuffer");
        }
        Ok(Self {
            phys_base,
            size_bytes,
            hw_width,
            hw_height,
            stride_bytes,
            has_alpha,
            rotation,
        })
    }

    /// Logical rotated display dimensions `(width, height)`.
    pub const fn display_dimensions(&self) -> (u32, u32) {
        match self.rotation {
            DisplayRotation::Deg0 | DisplayRotation::Deg180 => (self.hw_width, self.hw_height),
            DisplayRotation::Deg90 | DisplayRotation::Deg270 => (self.hw_height, self.hw_width),
        }
    }

    /// Computes the byte offset in the physical scanout buffer for logical display pixel `(disp_x, disp_y)`.
    pub const fn pixel_offset_bytes(&self, disp_x: u32, disp_y: u32) -> Option<usize> {
        let (disp_w, disp_h) = self.display_dimensions();
        if disp_x >= disp_w || disp_y >= disp_h {
            return None;
        }
        let w_max = self.hw_width - 1;
        let h_max = self.hw_height - 1;
        let (hw_x, hw_y) = match self.rotation {
            DisplayRotation::Deg0 => (disp_x, disp_y),
            DisplayRotation::Deg90 => (disp_y, h_max - disp_x),
            DisplayRotation::Deg180 => (w_max - disp_x, h_max - disp_y),
            DisplayRotation::Deg270 => (w_max - disp_y, disp_x),
        };
        let off = (hw_y as u64) * (self.stride_bytes as u64) + (hw_x as u64) * 4;
        Some(off as usize)
    }
}
