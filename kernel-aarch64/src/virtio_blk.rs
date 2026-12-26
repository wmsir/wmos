//! Native ARM64 VirtIO-MMIO Block Device Driver (`virtio-blk-device`, ID=2).
//!
//! Zero-alloc, `#![no_std]` driver targeting QEMU `virt` (`0x0A00_0000`, stride `0x200`, 32 slots)
//! and Android AVF/pKVM virtual machines. Supports both VirtIO-MMIO v2 (modern) and v1 (legacy)
//! transports over a 4 KiB-aligned static `.bss` split virtqueue with 3-descriptor chained
//! `VIRTIO_BLK_T_IN` / `VIRTIO_BLK_T_OUT` 512-byte sector I/O.

use core::cell::UnsafeCell;
use core::mem::{align_of, size_of};
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{compiler_fence, AtomicBool, Ordering};

pub const SECTOR_SIZE: usize = 512;

const VIRTIO_MMIO_BASE: usize = 0x0A00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_SLOTS: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_DEVICE_BLK: u32 = 2;

// VirtIO-MMIO register offsets (VirtIO 1.1 §4.2.2 & §4.2.4)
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
const REG_CONFIG_GENERATION: usize = 0x0FC; // v2 modern
const REG_CONFIG_CAPACITY_LOW: usize = 0x100;
const REG_CONFIG_CAPACITY_HIGH: usize = 0x104;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const STATUS_FAILED: u32 = 128;

const QUEUE_SIZE: usize = 16;
const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;

pub const VIRTIO_BLK_T_IN: u32 = 0;
pub const VIRTIO_BLK_T_OUT: u32 = 1;

pub const VIRTIO_BLK_S_OK: u8 = 0;
pub const VIRTIO_BLK_S_IOERR: u8 = 1;
pub const VIRTIO_BLK_S_UNSUPP: u8 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmVirtioBlkInfo {
    pub mmio_base: usize,
    pub mmio_version: u32,
    pub sectors: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtqDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqAvail {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE],
    used_event: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqUsedElem {
    id: u32,
    len: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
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

/// VirtIO Block Request Header (VirtIO 1.1 §5.2.6): 16 bytes, little-endian fields.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtioBlkReqHdr {
    pub req_type: u32,
    pub reserved: u32,
    pub sector: u64,
}

impl VirtioBlkReqHdr {
    pub const fn new(req_type: u32, sector: u64) -> Self {
        Self {
            req_type: req_type.to_le(),
            reserved: 0u32.to_le(),
            sector: sector.to_le(),
        }
    }

    pub fn to_le_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        let t = u32::from_le(self.req_type).to_le_bytes();
        let r = u32::from_le(self.reserved).to_le_bytes();
        let s = u64::from_le(self.sector).to_le_bytes();
        out[0..4].copy_from_slice(&t);
        out[4..8].copy_from_slice(&r);
        out[8..16].copy_from_slice(&s);
        out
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
struct BlkState {
    info: ArmVirtioBlkInfo,
    avail_idx: u16,
    last_used_idx: u16,
}

impl BlkState {
    const fn uninit() -> Self {
        Self {
            info: ArmVirtioBlkInfo {
                mmio_base: 0,
                mmio_version: 0,
                sectors: 0,
            },
            avail_idx: 0,
            last_used_idx: 0,
        }
    }
}

static BLK_VQ: AlignedDma<Virtq> = AlignedDma::new(Virtq::zeroed());
static BLK_REQ: AlignedDma<VirtioBlkReqHdr> = AlignedDma::new(VirtioBlkReqHdr::new(0, 0));
static BLK_DATA: AlignedDma<[u8; SECTOR_SIZE]> = AlignedDma::new([0u8; SECTOR_SIZE]);
static BLK_STATUS: AlignedDma<[u8; 64]> = AlignedDma::new([0xFFu8; 64]);
static BLK_STATE: StateCell<BlkState> = StateCell::new(BlkState::uninit());
static BLK_READY: AtomicBool = AtomicBool::new(false);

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

#[inline]
fn decode_capacity_le(lo: u32, hi: u32) -> u64 {
    (u32::from_le(lo) as u64) | ((u32::from_le(hi) as u64) << 32)
}

#[inline]
fn validate_sector_bounds(lba: u64, total_sectors: u64) -> bool {
    total_sectors > 0 && lba < total_sectors
}

/// Builds the 3-descriptor chained VirtIO block request:
/// - `desc[0]`: 16-byte `VirtioBlkReqHdr` (device-readable, `NEXT -> 1`)
/// - `desc[1]`: 512-byte sector buffer (`NEXT -> 2`, plus `WRITE` for `VIRTIO_BLK_T_IN` reads)
/// - `desc[2]`: 1-byte status byte (`WRITE`, chain terminator)
#[inline]
fn build_descriptor_chain(
    is_read: bool,
    hdr_addr: u64,
    data_addr: u64,
    status_addr: u64,
) -> [VirtqDesc; 3] {
    let data_flags = if is_read {
        VIRTQ_DESC_F_NEXT | VIRTQ_DESC_F_WRITE
    } else {
        VIRTQ_DESC_F_NEXT
    };
    [
        VirtqDesc {
            addr: hdr_addr,
            len: size_of::<VirtioBlkReqHdr>() as u32,
            flags: VIRTQ_DESC_F_NEXT,
            next: 1,
        },
        VirtqDesc {
            addr: data_addr,
            len: SECTOR_SIZE as u32,
            flags: data_flags,
            next: 2,
        },
        VirtqDesc {
            addr: status_addr,
            len: 1,
            flags: VIRTQ_DESC_F_WRITE,
            next: 0,
        },
    ]
}

fn find_virtio_blk() -> Option<(usize, u32)> {
    for slot in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_BASE + slot * VIRTIO_MMIO_STRIDE;
        let magic = unsafe { mmio_read32(base, REG_MAGIC_VALUE) };
        if magic != VIRTIO_MAGIC {
            continue;
        }
        let ver = unsafe { mmio_read32(base, REG_VERSION) };
        let dev_id = unsafe { mmio_read32(base, REG_DEVICE_ID) };
        if dev_id == VIRTIO_DEVICE_BLK && (ver == 1 || ver == 2) {
            return Some((base, ver));
        }
    }
    None
}

unsafe fn read_capacity_sectors(base: usize, ver: u32) -> u64 {
    if ver == 2 {
        for _ in 0..64u32 {
            let gen0 = mmio_read32(base, REG_CONFIG_GENERATION);
            dsb_sy();
            let lo = mmio_read32(base, REG_CONFIG_CAPACITY_LOW);
            let hi = mmio_read32(base, REG_CONFIG_CAPACITY_HIGH);
            dsb_sy();
            let gen1 = mmio_read32(base, REG_CONFIG_GENERATION);
            if gen0 == gen1 {
                return decode_capacity_le(lo, hi);
            }
        }
    }
    let lo = mmio_read32(base, REG_CONFIG_CAPACITY_LOW);
    let hi = mmio_read32(base, REG_CONFIG_CAPACITY_HIGH);
    decode_capacity_le(lo, hi)
}

fn setup_transport(base: usize, ver: u32) -> bool {
    let vq = BLK_VQ.as_ptr();
    unsafe {
        write_bytes(vq as *mut u8, 0, size_of::<Virtq>());
        write_bytes(BLK_DATA.as_ptr() as *mut u8, 0, SECTOR_SIZE);
        write_bytes(BLK_STATUS.as_ptr() as *mut u8, 0xFF, 64);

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
            // VirtIO-MMIO v2 (modern): negotiate VIRTIO_F_VERSION_1 (bit 32) if offered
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

            // Configure Queue 0 (requestq)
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

fn submit_sector_io(is_read: bool, lba: u64) -> bool {
    if !BLK_READY.load(Ordering::Acquire) {
        return false;
    }

    let state = unsafe { &mut *BLK_STATE.as_ptr() };
    if !validate_sector_bounds(lba, state.info.sectors) {
        return false;
    }

    let req_type = if is_read {
        VIRTIO_BLK_T_IN
    } else {
        VIRTIO_BLK_T_OUT
    };
    let hdr = VirtioBlkReqHdr::new(req_type, lba);
    let chain = build_descriptor_chain(
        is_read,
        BLK_REQ.as_ptr() as u64,
        BLK_DATA.as_ptr() as u64,
        BLK_STATUS.as_ptr() as u64,
    );

    let vq = BLK_VQ.as_ptr();
    unsafe {
        write_volatile(BLK_REQ.as_ptr(), hdr);
        write_volatile(BLK_STATUS.as_ptr() as *mut u8, 0xFF);

        for (idx, desc) in chain.iter().enumerate() {
            write_volatile(addr_of_mut!((*vq).page0.desc[idx]), *desc);
        }

        let ring_slot = (state.avail_idx as usize) % QUEUE_SIZE;
        write_volatile(addr_of_mut!((*vq).page0.avail.ring[ring_slot]), 0u16);
        dsb_sy();

        state.avail_idx = state.avail_idx.wrapping_add(1);
        write_volatile(addr_of_mut!((*vq).page0.avail.idx), state.avail_idx);
        dsb_sy();

        mmio_write32(state.info.mmio_base, REG_QUEUE_NOTIFY, 0);
        dsb_sy();

        let mut done = false;
        for _ in 0..4_000_000u32 {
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
            return false;
        }

        let isr = mmio_read32(state.info.mmio_base, REG_INTERRUPT_STATUS);
        if isr != 0 {
            mmio_write32(state.info.mmio_base, REG_INTERRUPT_ACK, isr);
        }

        let status = read_volatile(BLK_STATUS.as_ptr() as *const u8);
        status == VIRTIO_BLK_S_OK
    }
}

/// Scans VirtIO-MMIO for `virtio-blk-device` (ID=2), initializes Queue 0 (`requestq`),
/// and reads the 64-bit sector capacity from device configuration space (`base + 0x100`).
pub fn init() -> Option<ArmVirtioBlkInfo> {
    let (base, ver) = find_virtio_blk()?;
    if !setup_transport(base, ver) {
        return None;
    }

    let sectors = unsafe { read_capacity_sectors(base, ver) };
    let info = ArmVirtioBlkInfo {
        mmio_base: base,
        mmio_version: ver,
        sectors,
    };

    unsafe {
        *BLK_STATE.as_ptr() = BlkState {
            info,
            avail_idx: 0,
            last_used_idx: 0,
        };
    }
    BLK_READY.store(true, Ordering::Release);
    Some(info)
}

/// Returns information about the initialized VirtIO-Blk device, or `None` if absent.
pub fn info() -> Option<ArmVirtioBlkInfo> {
    if !BLK_READY.load(Ordering::Acquire) {
        return None;
    }
    Some(unsafe { (*BLK_STATE.as_ptr()).info })
}

/// Reads one 512-byte sector at logical block address `lba` into `buf` via `VIRTIO_BLK_T_IN`.
pub fn read_sector(lba: u64, buf: &mut [u8; 512]) -> bool {
    if !BLK_READY.load(Ordering::Acquire) {
        return false;
    }
    if !submit_sector_io(true, lba) {
        return false;
    }
    dsb_sy();
    unsafe {
        let src = &*BLK_DATA.as_ptr();
        buf.copy_from_slice(src);
    }
    true
}

/// Writes one 512-byte sector from `buf` to logical block address `lba` via `VIRTIO_BLK_T_OUT`.
pub fn write_sector(lba: u64, buf: &[u8; 512]) -> bool {
    if !BLK_READY.load(Ordering::Acquire) {
        return false;
    }
    unsafe {
        let dst = &mut *BLK_DATA.as_ptr();
        dst.copy_from_slice(buf);
    }
    dsb_sy();
    submit_sector_io(false, lba)
}

/// Verifies VirtIO-Blk request header layout, little-endian encoding, 3-descriptor chain flags,
/// 4 KiB virtqueue alignment/offsets, 64-bit capacity decoding, and bounds checks without
/// touching MMIO registers when hardware is absent.
pub fn virtio_blk_selftest() -> bool {
    // 1. ABI struct sizes and 4 KiB split-virtqueue page offsets
    if size_of::<VirtioBlkReqHdr>() != 16 || size_of::<VirtqDesc>() != 16 {
        return false;
    }
    if align_of::<Virtq>() != 4096 || size_of::<Virtq>() < 8192 {
        return false;
    }
    let vq_ptr = BLK_VQ.as_ptr();
    let base_addr = vq_ptr as usize;
    let desc_addr = unsafe { addr_of!((*vq_ptr).page0.desc) as usize };
    let avail_addr = unsafe { addr_of!((*vq_ptr).page0.avail) as usize };
    let used_addr = unsafe { addr_of!((*vq_ptr).page1.used) as usize };
    if (base_addr & 0xFFF) != 0
        || desc_addr != base_addr
        || avail_addr != base_addr + QUEUE_SIZE * size_of::<VirtqDesc>()
        || used_addr != base_addr + 4096
    {
        return false;
    }

    // 2. Request header little-endian encoding for IN and OUT
    let hdr_in = VirtioBlkReqHdr::new(VIRTIO_BLK_T_IN, 0x0102_0304_0506_0708);
    let bytes_in = hdr_in.to_le_bytes();
    let expected_in: [u8; 16] = [
        0x00, 0x00, 0x00, 0x00, // VIRTIO_BLK_T_IN
        0x00, 0x00, 0x00, 0x00, // reserved
        0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // sector LE
    ];
    if bytes_in != expected_in {
        return false;
    }

    let hdr_out = VirtioBlkReqHdr::new(VIRTIO_BLK_T_OUT, 42);
    let bytes_out = hdr_out.to_le_bytes();
    if bytes_out[0] != 1 || bytes_out[8] != 42 || bytes_out[9] != 0 {
        return false;
    }

    // 3. 3-descriptor chain layout for READ (VIRTIO_BLK_T_IN)
    let read_chain = build_descriptor_chain(true, 0x4010_0000, 0x4010_1000, 0x4010_2000);
    if read_chain[0].len != 16
        || read_chain[0].flags != VIRTQ_DESC_F_NEXT
        || read_chain[0].next != 1
        || read_chain[1].len != SECTOR_SIZE as u32
        || read_chain[1].flags != (VIRTQ_DESC_F_NEXT | VIRTQ_DESC_F_WRITE)
        || read_chain[1].next != 2
        || read_chain[2].len != 1
        || read_chain[2].flags != VIRTQ_DESC_F_WRITE
        || read_chain[2].next != 0
    {
        return false;
    }

    // 4. 3-descriptor chain layout for WRITE (VIRTIO_BLK_T_OUT)
    let write_chain = build_descriptor_chain(false, 0x4010_0000, 0x4010_1000, 0x4010_2000);
    if write_chain[1].flags != VIRTQ_DESC_F_NEXT
        || (write_chain[1].flags & VIRTQ_DESC_F_WRITE) != 0
        || write_chain[2].flags != VIRTQ_DESC_F_WRITE
    {
        return false;
    }

    // 5. 64-bit capacity decode and LBA bounds validation
    if decode_capacity_le(0x8000_0000u32.to_le(), 0x0000_0001u32.to_le()) != 0x0000_0001_8000_0000 {
        return false;
    }
    if validate_sector_bounds(0, 0)
        || !validate_sector_bounds(0, 1)
        || validate_sector_bounds(1, 1)
        || validate_sector_bounds(u64::MAX, 1024)
        || !validate_sector_bounds(1023, 1024)
    {
        return false;
    }

    // 6. Status constants and non-faulting safe rejection when hardware absent or OOB
    if VIRTIO_BLK_S_OK != 0 || VIRTIO_BLK_S_IOERR != 1 || VIRTIO_BLK_S_UNSUPP != 2 {
        return false;
    }

    let mut sector = [0xA5u8; SECTOR_SIZE];
    if let Some(dev) = info() {
        if read_sector(dev.sectors, &mut sector) || write_sector(dev.sectors, &sector) {
            return false;
        }
    } else if read_sector(0, &mut sector) || write_sector(0, &sector) {
        return false;
    }

    true
}

// ============================================================================
// Wave 2 (v81.0.0): Mobile Flash Storage HAL — SDHCI ADMA2 & JEDEC UFS UPIU
// ============================================================================

/// SDHCI ADMA2 descriptor attribute bit: Valid (`1 << 0`).
pub const ADMA2_ATTR_VALID: u16 = 0x0001;
/// SDHCI ADMA2 descriptor attribute bit: End of descriptor table (`1 << 1`).
pub const ADMA2_ATTR_END: u16 = 0x0002;
/// SDHCI ADMA2 descriptor attribute bit: Interrupt on completion (`1 << 2`).
pub const ADMA2_ATTR_INT: u16 = 0x0004;
/// SDHCI ADMA2 descriptor action (`Act = 0b10 << 4`): Transfer Data (`Tran`).
pub const ADMA2_ACT_TRAN: u16 = 0x0020;

/// SD/MMC Command 0: `GO_IDLE_STATE`.
pub const SD_CMD0_GO_IDLE_STATE: u8 = 0;
/// eMMC Command 1: `SEND_OP_COND`.
pub const MMC_CMD1_SEND_OP_COND: u8 = 1;
/// SD/MMC Command 2: `ALL_SEND_CID`.
pub const SD_CMD2_ALL_SEND_CID: u8 = 2;
/// SD/MMC Command 3: `SET_RELATIVE_ADDR`.
pub const SD_CMD3_SET_RELATIVE_ADDR: u8 = 3;
/// eMMC/SD Command 6: `SWITCH` (HS200 / HS400 timing mode).
pub const MMC_CMD6_SWITCH: u8 = 6;
/// SD/MMC Command 7: `SELECT_CARD`.
pub const SD_CMD7_SELECT_CARD: u8 = 7;
/// SD/MMC Command 18: `READ_MULTIPLE_BLOCK`.
pub const SD_CMD18_READ_MULTIPLE_BLOCK: u8 = 18;
/// SD/MMC Command 25: `WRITE_MULTIPLE_BLOCK`.
pub const SD_CMD25_WRITE_MULTIPLE_BLOCK: u8 = 25;
/// SD Command 55: `APP_CMD` prefix for `ACMD41`.
pub const SD_CMD55_APP_CMD: u8 = 55;
/// SD Application Command 41: `SD_SEND_OP_COND`.
pub const SD_ACMD41_SD_SEND_OP_COND: u8 = 41;

/// Maximum 64-bit ADMA2 scatter-gather descriptors per transfer table.
pub const MAX_ADMA2_DESCS: usize = 16;

/// 64-bit SDHCI v4 ADMA2 Descriptor (128-bit aligned: `[attr_len, addr_lo, addr_hi, reserved]`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdhciAdma2Desc64 {
    pub attr_len: u32,
    pub addr_lo: u32,
    pub addr_hi: u32,
    pub reserved: u32,
}

impl SdhciAdma2Desc64 {
    pub const fn zeroed() -> Self {
        Self {
            attr_len: 0,
            addr_lo: 0,
            addr_hi: 0,
            reserved: 0,
        }
    }

    /// Low 16-bit ADMA2 attribute word (`Valid | End | Int | Act`).
    pub const fn attr(&self) -> u16 {
        (self.attr_len & 0xFFFF) as u16
    }

    /// Decoded transfer byte count (`0` in upper 16 bits encodes `65536` bytes per SDHCI spec).
    pub const fn transfer_bytes(&self) -> u32 {
        let raw = (self.attr_len >> 16) & 0xFFFF;
        if raw == 0 && (self.attr_len & (ADMA2_ATTR_VALID as u32)) != 0 {
            65_536
        } else {
            raw
        }
    }

    /// 64-bit physical DMA buffer address.
    pub const fn phys_addr(&self) -> u64 {
        (self.addr_lo as u64) | ((self.addr_hi as u64) << 32)
    }
}

/// Prepared SDHCI multi-block DMA command (`CMD18` / `CMD25`) and transfer-mode register state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdhciTransferPlan {
    pub cmd_index: u8,
    pub is_read: bool,
    pub arg_lba: u32,
    pub block_count: u16,
    pub xfer_mode_reg: u16,
    pub desc_count: usize,
    pub total_bytes: u32,
}

/// SDHCI 64-bit ADMA2 descriptor table builder for multi-block `CMD18` / `CMD25` transfers.
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdhciAdma2Table {
    pub descs: [SdhciAdma2Desc64; MAX_ADMA2_DESCS],
    pub count: usize,
}

impl SdhciAdma2Table {
    pub const fn new() -> Self {
        Self {
            descs: [SdhciAdma2Desc64::zeroed(); MAX_ADMA2_DESCS],
            count: 0,
        }
    }

    /// Populates 64-bit ADMA2 `Valid | Act=Tran` (plus `End` on the last entry) descriptors
    /// for a multi-block `CMD18 READ_MULTIPLE_BLOCK` or `CMD25 WRITE_MULTIPLE_BLOCK` transfer.
    pub fn build_multi_block_transfer(
        &mut self,
        cmd_index: u8,
        lba: u32,
        phys_buf: u64,
        block_count: u16,
    ) -> Result<SdhciTransferPlan, &'static str> {
        let is_read = match cmd_index {
            SD_CMD18_READ_MULTIPLE_BLOCK => true,
            SD_CMD25_WRITE_MULTIPLE_BLOCK => false,
            _ => return Err("sdhci: expected CMD18 or CMD25 for multi-block ADMA2"),
        };
        if block_count == 0 {
            return Err("sdhci: block_count must be non-zero");
        }
        if (phys_buf & 3) != 0 {
            return Err("sdhci: ADMA2 buffer address must be 4-byte aligned");
        }
        let total_bytes = (block_count as usize) * SECTOR_SIZE;
        let needed = (total_bytes + 65_535) / 65_536;
        if needed > MAX_ADMA2_DESCS {
            return Err("sdhci: transfer exceeds ADMA2 descriptor table capacity");
        }

        self.descs = [SdhciAdma2Desc64::zeroed(); MAX_ADMA2_DESCS];
        let mut remaining = total_bytes;
        let mut cur_addr = phys_buf;
        let mut idx = 0usize;

        while remaining > 0 {
            let chunk = remaining.min(65_536);
            let is_last = chunk == remaining;
            let mut attr = ADMA2_ATTR_VALID | ADMA2_ACT_TRAN;
            if is_last {
                attr |= ADMA2_ATTR_END | ADMA2_ATTR_INT;
            }
            let len_field = if chunk == 65_536 { 0u32 } else { chunk as u32 };
            self.descs[idx] = SdhciAdma2Desc64 {
                attr_len: (attr as u32) | (len_field << 16),
                addr_lo: (cur_addr & 0xFFFF_FFFF) as u32,
                addr_hi: (cur_addr >> 32) as u32,
                reserved: 0,
            };
            cur_addr = cur_addr.saturating_add(chunk as u64);
            remaining -= chunk;
            idx += 1;
        }
        self.count = idx;

        // SDHCI Transfer Mode Register bits:
        // Bit 0: DMA Enable, Bit 1: Block Count Enable, Bit 2: Auto CMD12,
        // Bit 4: Data Transfer Direction (1=Read, 0=Write), Bit 5: Multi Block Select
        let mut xfer_mode: u16 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 5);
        if is_read {
            xfer_mode |= 1 << 4;
        }

        Ok(SdhciTransferPlan {
            cmd_index,
            is_read,
            arg_lba: lba,
            block_count,
            xfer_mode_reg: xfer_mode,
            desc_count: idx,
            total_bytes: total_bytes as u32,
        })
    }

    /// Active ADMA2 descriptor slice.
    pub fn active_descriptors(&self) -> &[SdhciAdma2Desc64] {
        &self.descs[..self.count]
    }
}

/// Target eMMC high-speed bus timing mode programmed via `CMD6 SWITCH` (`EXT_CSD[185]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmmcTimingMode {
    Hs200,
    Hs400,
}

/// One step in an eMMC / SD card initialization state machine sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SdhciCardInitCmd {
    pub cmd_index: u8,
    pub is_app_cmd: bool,
    pub arg: u32,
}

/// Builds the 6-step JEDEC eMMC card initialization sequence:
/// `CMD0 -> CMD1 -> CMD2 -> CMD3 -> CMD7 -> CMD6 (HS200 / HS400)`.
pub const fn build_emmc_init_sequence(rca: u16, timing: EmmcTimingMode) -> [SdhciCardInitCmd; 6] {
    let rca_arg = (rca as u32) << 16;
    // JEDEC JESD84-B51 CMD6 SWITCH arg: [Access=0x03 WriteByte | Index=185 (0xB9 HS_TIMING) | Value | CmdSet=1]
    let hs_val: u32 = match timing {
        EmmcTimingMode::Hs200 => 2,
        EmmcTimingMode::Hs400 => 3,
    };
    let switch_arg = (0x03u32 << 24) | (185u32 << 16) | (hs_val << 8) | 0x01;
    [
        SdhciCardInitCmd {
            cmd_index: SD_CMD0_GO_IDLE_STATE,
            is_app_cmd: false,
            arg: 0,
        },
        SdhciCardInitCmd {
            cmd_index: MMC_CMD1_SEND_OP_COND,
            is_app_cmd: false,
            arg: 0x40FF_8080,
        },
        SdhciCardInitCmd {
            cmd_index: SD_CMD2_ALL_SEND_CID,
            is_app_cmd: false,
            arg: 0,
        },
        SdhciCardInitCmd {
            cmd_index: SD_CMD3_SET_RELATIVE_ADDR,
            is_app_cmd: false,
            arg: rca_arg,
        },
        SdhciCardInitCmd {
            cmd_index: SD_CMD7_SELECT_CARD,
            is_app_cmd: false,
            arg: rca_arg,
        },
        SdhciCardInitCmd {
            cmd_index: MMC_CMD6_SWITCH,
            is_app_cmd: false,
            arg: switch_arg,
        },
    ]
}

/// Builds the removable SDXC card `CMD0 -> CMD55 -> ACMD41` high-capacity OCR handshake sequence.
pub const fn build_sd_acmd41_init_prefix() -> [SdhciCardInitCmd; 3] {
    [
        SdhciCardInitCmd {
            cmd_index: SD_CMD0_GO_IDLE_STATE,
            is_app_cmd: false,
            arg: 0,
        },
        SdhciCardInitCmd {
            cmd_index: SD_CMD55_APP_CMD,
            is_app_cmd: false,
            arg: 0,
        },
        SdhciCardInitCmd {
            cmd_index: SD_ACMD41_SD_SEND_OP_COND,
            is_app_cmd: true,
            arg: 0x41FF_8000,
        },
    ]
}

/// JEDEC UFS logical block size (`4096` bytes).
pub const UFS_BLOCK_SIZE: u32 = 4096;
/// JEDEC UFS UPIU Transaction Code: `Command UPIU` (`0x01`, Initiator -> Target).
pub const UFS_UPIU_TX_COMMAND: u8 = 0x01;
/// JEDEC UFS UPIU Transaction Code: `Response UPIU` (`0x21`, Target -> Initiator).
pub const UFS_UPIU_TX_RESPONSE: u8 = 0x21;
/// JEDEC UFS Command UPIU Flag: Read data transfer (`0x40`).
pub const UFS_CMD_FLAG_READ: u8 = 0x40;
/// JEDEC UFS Command UPIU Flag: Write data transfer (`0x20`).
pub const UFS_CMD_FLAG_WRITE: u8 = 0x20;

/// SCSI CDB Opcode: `INQUIRY` (`0x12`).
pub const SCSI_OP_INQUIRY: u8 = 0x12;
/// SCSI CDB Opcode: `READ CAPACITY (10)` (`0x25`).
pub const SCSI_OP_READ_CAPACITY_10: u8 = 0x25;
/// SCSI CDB Opcode: `READ (10)` (`0x28`).
pub const SCSI_OP_READ_10: u8 = 0x28;
/// SCSI CDB Opcode: `WRITE (10)` (`0x2A`).
pub const SCSI_OP_WRITE_10: u8 = 0x2A;
/// SCSI CDB Opcode: `SYNCHRONIZE CACHE (10)` (`0x35`).
pub const SCSI_OP_SYNCHRONIZE_CACHE_10: u8 = 0x35;

/// UFSHCI Overall Command Status (`OCS`): Success (`0x00`).
pub const UFS_OCS_SUCCESS: u8 = 0x00;
/// UFSHCI Overall Command Status (`OCS`): Invalid/Pending pre-doorbell value (`0x0F`).
pub const UFS_OCS_INVALID: u8 = 0x0F;

/// Decoded JEDEC UFS Response UPIU (`0x21`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UfsResponseUpiu {
    pub flags: u8,
    pub lun: u8,
    pub task_tag: u8,
    pub target_response: u8,
    pub scsi_status: u8,
    pub data_segment_len: u16,
    pub residual_count: u32,
    pub sense_key: u8,
}

impl UfsResponseUpiu {
    /// Parses a 32+ byte JEDEC UFS Response UPIU (`0x21`) buffer.
    pub fn parse(raw: &[u8]) -> Result<Self, &'static str> {
        if raw.len() < 32 {
            return Err("ufs: response UPIU shorter than 32-byte header");
        }
        if (raw[0] & 0x3F) != UFS_UPIU_TX_RESPONSE {
            return Err("ufs: invalid response UPIU transaction type (expected 0x21)");
        }
        let data_seg_len = u16::from_be_bytes([raw[10], raw[11]]);
        let residual = u32::from_be_bytes([raw[12], raw[13], raw[14], raw[15]]);
        let mut sense_key = 0u8;
        if data_seg_len >= 5 && raw.len() >= 37 {
            sense_key = raw[36] & 0x0F;
        }
        Ok(Self {
            flags: raw[1],
            lun: raw[2],
            task_tag: raw[3],
            target_response: raw[6],
            scsi_status: raw[7],
            data_segment_len: data_seg_len,
            residual_count: residual,
            sense_key,
        })
    }

    /// Encodes a 32-byte JEDEC UFS Response UPIU (`0x21`) frame.
    pub fn encode(
        lun: u8,
        task_tag: u8,
        target_response: u8,
        scsi_status: u8,
        residual_count: u32,
    ) -> [u8; 32] {
        let mut out = [0u8; 32];
        out[0] = UFS_UPIU_TX_RESPONSE;
        out[2] = lun;
        out[3] = task_tag;
        out[6] = target_response;
        out[7] = scsi_status;
        out[12..16].copy_from_slice(&residual_count.to_be_bytes());
        out
    }

    /// Returns true when both UFS target response and SCSI status report `GOOD` (`0x00`).
    pub const fn is_good(&self) -> bool {
        self.target_response == 0 && self.scsi_status == 0
    }
}

/// 32-byte JEDEC UFSHCI v3.1/v4.0 UTP Transfer Request Descriptor (`UTRD`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UfsUtpTransferReqDesc {
    pub dw0_cmd_dir_intr: u32,
    pub dw1_dunl: u32,
    pub dw2_ocs: u32,
    pub dw3_dunu: u32,
    pub dw4_ucdba: u32,
    pub dw5_ucdbau: u32,
    pub dw6_resp_upiu_len_off: u32,
    pub dw7_prdt_len_off: u32,
}

impl UfsUtpTransferReqDesc {
    pub const fn zeroed() -> Self {
        Self {
            dw0_cmd_dir_intr: 0,
            dw1_dunl: 0,
            dw2_ocs: UFS_OCS_INVALID as u32,
            dw3_dunu: 0,
            dw4_ucdba: 0,
            dw5_ucdbau: 0,
            dw6_resp_upiu_len_off: 0,
            dw7_prdt_len_off: 0,
        }
    }

    /// Extracts the 64-bit UTP Command Descriptor Base Address (`UCDBA`).
    pub const fn ucd_phys_addr(&self) -> u64 {
        (self.dw4_ucdba as u64) | ((self.dw5_ucdbau as u64) << 32)
    }

    /// Extracts `(prdt_offset_dwords, prdt_entry_count)` from `DW7`.
    pub const fn prdt_offset_and_len(&self) -> (u16, u16) {
        let len = (self.dw7_prdt_len_off & 0xFFFF) as u16;
        let off = ((self.dw7_prdt_len_off >> 16) & 0xFFFF) as u16;
        (off, len)
    }
}

/// 16-byte JEDEC UFSHCI Physical Region Description Table (`PRDT`) scatter-gather entry.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UfsPrdtEntry {
    pub dba: u32,
    pub dbau: u32,
    pub reserved: u32,
    pub dbc: u32,
}

impl UfsPrdtEntry {
    pub const fn zeroed() -> Self {
        Self {
            dba: 0,
            dbau: 0,
            reserved: 0,
            dbc: 0,
        }
    }

    /// Physical DMA buffer address of this scatter-gather segment.
    pub const fn phys_addr(&self) -> u64 {
        (self.dba as u64) | ((self.dbau as u64) << 32)
    }

    /// Transfer byte count (`DBC + 1` per JEDEC UFSHCI specification).
    pub const fn byte_count(&self) -> u32 {
        (self.dbc & 0x0003_FFFF) + 1
    }
}

const _: () = assert!(size_of::<UfsUtpTransferReqDesc>() == 32);
const _: () = assert!(size_of::<UfsPrdtEntry>() == 16);

/// Maximum UFSHCI slots and PRDT scatter-gather segments per command slot in `UfsHciRing`.
pub const UFS_RING_SLOTS: usize = 8;
pub const UFS_MAX_PRDT_ENTRIES: usize = 8;

/// High-level SCSI command variants supported by `UfsHciRing`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UfsScsiCommand {
    Inquiry { alloc_len: u8 },
    ReadCapacity10,
    Read10 { lba: u32, blocks: u16 },
    Write10 { lba: u32, blocks: u16 },
    SynchronizeCache10 { lba: u32, blocks: u16 },
}

/// JEDEC UFS 3.1/4.0 Host Controller Interface (`UFSHCI`) command ring builder (`Command UPIU` +
/// 32-byte `UTRD` + `PRDT` scatter-gather descriptors + `Response UPIU` parser).
pub struct UfsHciRing {
    pub utrds: [UfsUtpTransferReqDesc; UFS_RING_SLOTS],
    pub cmd_upius: [[u8; 32]; UFS_RING_SLOTS],
    pub prdts: [[UfsPrdtEntry; UFS_MAX_PRDT_ENTRIES]; UFS_RING_SLOTS],
    next_tag: u8,
}

impl UfsHciRing {
    pub const fn new() -> Self {
        Self {
            utrds: [UfsUtpTransferReqDesc::zeroed(); UFS_RING_SLOTS],
            cmd_upius: [[0u8; 32]; UFS_RING_SLOTS],
            prdts: [[UfsPrdtEntry::zeroed(); UFS_MAX_PRDT_ENTRIES]; UFS_RING_SLOTS],
            next_tag: 1,
        }
    }

    /// Encodes a 32-byte JEDEC UFS `Command UPIU` (`0x01`) containing a 16-byte SCSI CDB,
    /// populates the slot's 32-byte `UTRD` (`ucd_phys_base` 128-byte aligned) and `PRDT`
    /// scatter-gather entries for `dma_phys_buf`, and returns `(task_tag, expected_bytes)`.
    pub fn build_command_slot(
        &mut self,
        slot: usize,
        lun: u8,
        cmd: UfsScsiCommand,
        ucd_phys_base: u64,
        dma_phys_buf: u64,
    ) -> Result<(u8, u32), &'static str> {
        if slot >= UFS_RING_SLOTS {
            return Err("ufs: UTRD slot out of range");
        }
        if (ucd_phys_base & 0x7F) != 0 {
            return Err("ufs: UTP Command Descriptor base must be 128-byte aligned");
        }

        let mut cdb = [0u8; 16];
        let (flags, data_dir_bits, expected_bytes): (u8, u32, u32) = match cmd {
            UfsScsiCommand::Inquiry { alloc_len } => {
                if alloc_len == 0 {
                    return Err("ufs: INQUIRY alloc_len must be non-zero");
                }
                cdb[0] = SCSI_OP_INQUIRY;
                cdb[4] = alloc_len;
                (UFS_CMD_FLAG_READ, 0b10, alloc_len as u32)
            }
            UfsScsiCommand::ReadCapacity10 => {
                cdb[0] = SCSI_OP_READ_CAPACITY_10;
                (UFS_CMD_FLAG_READ, 0b10, 8)
            }
            UfsScsiCommand::Read10 { lba, blocks } => {
                if blocks == 0 {
                    return Err("ufs: READ(10) block count must be non-zero");
                }
                cdb[0] = SCSI_OP_READ_10;
                cdb[2..6].copy_from_slice(&lba.to_be_bytes());
                cdb[7..9].copy_from_slice(&blocks.to_be_bytes());
                let bytes = (blocks as u32)
                    .checked_mul(UFS_BLOCK_SIZE)
                    .ok_or("ufs: READ(10) byte length overflow")?;
                (UFS_CMD_FLAG_READ, 0b10, bytes)
            }
            UfsScsiCommand::Write10 { lba, blocks } => {
                if blocks == 0 {
                    return Err("ufs: WRITE(10) block count must be non-zero");
                }
                cdb[0] = SCSI_OP_WRITE_10;
                cdb[2..6].copy_from_slice(&lba.to_be_bytes());
                cdb[7..9].copy_from_slice(&blocks.to_be_bytes());
                let bytes = (blocks as u32)
                    .checked_mul(UFS_BLOCK_SIZE)
                    .ok_or("ufs: WRITE(10) byte length overflow")?;
                (UFS_CMD_FLAG_WRITE, 0b01, bytes)
            }
            UfsScsiCommand::SynchronizeCache10 { lba, blocks } => {
                cdb[0] = SCSI_OP_SYNCHRONIZE_CACHE_10;
                cdb[2..6].copy_from_slice(&lba.to_be_bytes());
                cdb[7..9].copy_from_slice(&blocks.to_be_bytes());
                (0x00, 0b00, 0)
            }
        };

        if expected_bytes > 0 && (dma_phys_buf & 3) != 0 {
            return Err("ufs: PRDT DMA buffer must be 4-byte aligned");
        }

        let tag = self.next_tag;
        self.next_tag = if self.next_tag >= 250 {
            1
        } else {
            self.next_tag + 1
        };

        let mut upiu = [0u8; 32];
        upiu[0] = UFS_UPIU_TX_COMMAND;
        upiu[1] = flags;
        upiu[2] = lun;
        upiu[3] = tag;
        upiu[4] = 0x00; // SCSI command set
        upiu[12..16].copy_from_slice(&expected_bytes.to_be_bytes());
        upiu[16..32].copy_from_slice(&cdb);
        self.cmd_upius[slot] = upiu;

        // Build PRDT scatter-gather segments (up to 256 KiB = 262144 bytes per PRDT entry)
        self.prdts[slot] = [UfsPrdtEntry::zeroed(); UFS_MAX_PRDT_ENTRIES];
        let mut prdt_cnt = 0usize;
        let mut rem = expected_bytes;
        let mut addr = dma_phys_buf;
        while rem > 0 {
            if prdt_cnt >= UFS_MAX_PRDT_ENTRIES {
                return Err("ufs: transfer exceeds PRDT scatter-gather table capacity");
            }
            let seg = rem.min(262_144);
            // Round odd/small inquiry transfers up to 4-byte dword multiple in DBC if needed, or exact-1
            let aligned_seg = (seg + 3) & !3;
            self.prdts[slot][prdt_cnt] = UfsPrdtEntry {
                dba: (addr & 0xFFFF_FFFF) as u32,
                dbau: (addr >> 32) as u32,
                reserved: 0,
                dbc: aligned_seg - 1,
            };
            addr = addr.saturating_add(aligned_seg as u64);
            rem = rem.saturating_sub(seg);
            prdt_cnt += 1;
        }

        // Standard UCD layout:
        // - Command UPIU at offset 0 dwords (128 dwords = 512B reserved)
        // - Response UPIU at offset 128 dwords, length 128 dwords (512B)
        // - PRDT at offset 256 dwords (byte offset 1024)
        let dw0 = (1u32 << 28) | (data_dir_bits << 25) | (1u32 << 24);
        let dw6 = (128u32 << 16) | 128u32;
        let dw7 = (256u32 << 16) | (prdt_cnt as u32);

        self.utrds[slot] = UfsUtpTransferReqDesc {
            dw0_cmd_dir_intr: dw0,
            dw1_dunl: 0,
            dw2_ocs: UFS_OCS_INVALID as u32,
            dw3_dunu: 0,
            dw4_ucdba: (ucd_phys_base & 0xFFFF_FFFF) as u32,
            dw5_ucdbau: (ucd_phys_base >> 32) as u32,
            dw6_resp_upiu_len_off: dw6,
            dw7_prdt_len_off: dw7,
        };

        Ok((tag, expected_bytes))
    }

    /// Completes a UTRD slot by validating `OCS == 0x00` and decoding its `Response UPIU` (`0x21`).
    pub fn complete_slot(
        &mut self,
        slot: usize,
        ocs: u8,
        resp_bytes: &[u8],
    ) -> Result<UfsResponseUpiu, &'static str> {
        if slot >= UFS_RING_SLOTS {
            return Err("ufs: UTRD slot out of range");
        }
        self.utrds[slot].dw2_ocs = ocs as u32;
        if ocs != UFS_OCS_SUCCESS {
            return Err("ufs: UTRD completed with non-zero OCS error");
        }
        let parsed = UfsResponseUpiu::parse(resp_bytes)?;
        let expected_tag = self.cmd_upius[slot][3];
        if parsed.task_tag != expected_tag {
            return Err("ufs: Response UPIU task tag mismatch");
        }
        Ok(parsed)
    }
}
