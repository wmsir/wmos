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
