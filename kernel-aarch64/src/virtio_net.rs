//! Native ARM64 VirtIO-MMIO Network Device Driver (`virtio-net-device`, ID=1).
//!
//! Zero-alloc, `#![no_std]` driver targeting QEMU `virt` (`0x0A00_0000`, stride `0x200`, 32 slots)
//! and Android AVF/pKVM virtual machines. Negotiates `VIRTIO_NET_F_MAC` (bit 5), reads the 6-byte
//! hardware MAC address from `base + 0x100..0x106`, configures Queue 0 (RX) and Queue 1 (TX) in
//! static `.bss`, handles 10-byte (v1 legacy) and 12-byte (v2 modern) `VirtioNetHdr` framing,
//! and provides pure-integer Ethernet + ARP + ICMP Echo frame builders and parsers.

use core::cell::UnsafeCell;
use core::mem::{align_of, size_of};
use core::ptr::{addr_of, addr_of_mut, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{compiler_fence, AtomicBool, Ordering};

const VIRTIO_MMIO_BASE: usize = 0x0A00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_SLOTS: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_DEVICE_NET: u32 = 1;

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
const REG_CONFIG_MAC: usize = 0x100;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const STATUS_FAILED: u32 = 128;

const VIRTIO_NET_F_MAC: u32 = 1 << 5;

const QUEUE_RX: u32 = 0;
const QUEUE_TX: u32 = 1;
const QUEUE_SIZE: usize = 16;
const VIRTQ_DESC_F_WRITE: u16 = 2;

pub const VIRTIO_NET_HDR_LEN_V1: usize = 10;
pub const VIRTIO_NET_HDR_LEN_V2: usize = 12;
pub const ETH_HDR_LEN: usize = 14;
pub const ARP_FRAME_LEN: usize = 42;
pub const MAX_ETH_FRAME_LEN: usize = 1522;
const PKT_BUF_SIZE: usize = 2048;

pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;
pub const IP_PROTO_ICMP: u8 = 1;
pub const ARP_OP_REQUEST: u16 = 1;
pub const ARP_OP_REPLY: u16 = 2;
pub const ICMP_ECHO_REPLY: u8 = 0;
pub const ICMP_ECHO_REQUEST: u8 = 8;

const FALLBACK_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmVirtioNetInfo {
    pub mmio_base: usize,
    pub mmio_version: u32,
    pub mac: [u8; 6],
}

/// VirtIO 1.1 §5.1.6 network packet header (12 bytes for v2 modern; first 10 bytes for v1 legacy).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtioNetHdr {
    pub flags: u8,
    pub gso_type: u8,
    pub hdr_len: u16,
    pub gso_size: u16,
    pub csum_start: u16,
    pub csum_offset: u16,
    pub num_buffers: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedArp {
    pub opcode: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: [u8; 4],
    pub target_mac: [u8; 6],
    pub target_ip: [u8; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedIcmpEcho {
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
    pub icmp_type: u8,
    pub icmp_code: u8,
    pub ident: u16,
    pub seq: u16,
    pub payload_len: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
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

#[repr(C, align(4096))]
struct VirtqPage0 {
    desc: [VirtqDesc; QUEUE_SIZE],
    avail: VirtqAvail,
}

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
struct NetState {
    info: ArmVirtioNetInfo,
    hdr_len: usize,
    rx_avail_idx: u16,
    rx_last_used_idx: u16,
    tx_avail_idx: u16,
    tx_last_used_idx: u16,
}

impl NetState {
    const fn uninit() -> Self {
        Self {
            info: ArmVirtioNetInfo {
                mmio_base: 0,
                mmio_version: 0,
                mac: [0; 6],
            },
            hdr_len: VIRTIO_NET_HDR_LEN_V2,
            rx_avail_idx: 0,
            rx_last_used_idx: 0,
            tx_avail_idx: 0,
            tx_last_used_idx: 0,
        }
    }
}

static RX_VQ: AlignedDma<Virtq> = AlignedDma::new(Virtq::zeroed());
static TX_VQ: AlignedDma<Virtq> = AlignedDma::new(Virtq::zeroed());
static RX_BUFS: AlignedDma<[[u8; PKT_BUF_SIZE]; QUEUE_SIZE]> =
    AlignedDma::new([[0u8; PKT_BUF_SIZE]; QUEUE_SIZE]);
static TX_BUF: AlignedDma<[u8; PKT_BUF_SIZE]> = AlignedDma::new([0u8; PKT_BUF_SIZE]);
static NET_STATE: StateCell<NetState> = StateCell::new(NetState::uninit());
static NET_READY: AtomicBool = AtomicBool::new(false);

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
unsafe fn mmio_read8(base: usize, offset: usize) -> u8 {
    read_volatile((base + offset) as *const u8)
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
fn hdr_len_for_transport(version: u32, version_1_acked: bool) -> usize {
    if version == 2 && version_1_acked {
        VIRTIO_NET_HDR_LEN_V2
    } else {
        VIRTIO_NET_HDR_LEN_V1
    }
}

/// Encapsulates an Ethernet frame behind a zeroed 10- or 12-byte `VirtioNetHdr`.
#[inline]
fn encode_virtio_net_frame(hdr_len: usize, eth_frame: &[u8], out: &mut [u8]) -> Option<usize> {
    if (hdr_len != VIRTIO_NET_HDR_LEN_V1 && hdr_len != VIRTIO_NET_HDR_LEN_V2)
        || eth_frame.len() < ETH_HDR_LEN
        || eth_frame.len() > MAX_ETH_FRAME_LEN
    {
        return None;
    }
    let total = hdr_len.checked_add(eth_frame.len())?;
    if total > out.len() {
        return None;
    }
    for b in &mut out[..hdr_len] {
        *b = 0;
    }
    out[hdr_len..total].copy_from_slice(eth_frame);
    Some(total)
}

/// Strips a 10- or 12-byte `VirtioNetHdr` from a received VirtIO packet buffer.
#[inline]
fn decode_virtio_net_frame<'a>(hdr_len: usize, raw: &'a [u8]) -> Option<&'a [u8]> {
    if (hdr_len != VIRTIO_NET_HDR_LEN_V1 && hdr_len != VIRTIO_NET_HDR_LEN_V2)
        || raw.len() <= hdr_len
    {
        return None;
    }
    let eth = &raw[hdr_len..];
    if eth.len() < ETH_HDR_LEN {
        return None;
    }
    Some(eth)
}

fn find_virtio_net() -> Option<(usize, u32)> {
    for slot in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_BASE + slot * VIRTIO_MMIO_STRIDE;
        let magic = unsafe { mmio_read32(base, REG_MAGIC_VALUE) };
        if magic != VIRTIO_MAGIC {
            continue;
        }
        let ver = unsafe { mmio_read32(base, REG_VERSION) };
        let dev_id = unsafe { mmio_read32(base, REG_DEVICE_ID) };
        if dev_id == VIRTIO_DEVICE_NET && (ver == 1 || ver == 2) {
            return Some((base, ver));
        }
    }
    None
}

unsafe fn setup_queue(base: usize, ver: u32, queue_idx: u32, vq: *mut Virtq) -> bool {
    mmio_write32(base, REG_QUEUE_SEL, queue_idx);
    dsb_sy();
    if ver == 2 && mmio_read32(base, REG_QUEUE_READY) != 0 {
        return false;
    }
    let qmax = mmio_read32(base, REG_QUEUE_NUM_MAX);
    if qmax < QUEUE_SIZE as u32 {
        return false;
    }
    mmio_write32(base, REG_QUEUE_NUM, QUEUE_SIZE as u32);

    if ver == 2 {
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
    } else {
        mmio_write32(base, REG_QUEUE_ALIGN, 4096);
        let ring_pfn = ((vq as u64) >> 12) as u32;
        mmio_write32(base, REG_QUEUE_PFN, ring_pfn);
        dsb_sy();
    }
    true
}

unsafe fn prefill_rx_queue(rx_vq: *mut Virtq) -> u16 {
    let rx_bufs = RX_BUFS.as_ptr();
    for i in 0..QUEUE_SIZE {
        let buf_addr = addr_of!((*rx_bufs)[i]) as u64;
        write_volatile(
            addr_of_mut!((*rx_vq).page0.desc[i]),
            VirtqDesc {
                addr: buf_addr,
                len: PKT_BUF_SIZE as u32,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );
        write_volatile(addr_of_mut!((*rx_vq).page0.avail.ring[i]), i as u16);
    }
    dsb_sy();
    let idx = QUEUE_SIZE as u16;
    write_volatile(addr_of_mut!((*rx_vq).page0.avail.idx), idx);
    dsb_sy();
    idx
}

/// Scans VirtIO-MMIO for `virtio-net-device` (ID=1), negotiates `VIRTIO_NET_F_MAC` (bit 5),
/// reads the 6-byte hardware MAC address, sets up Queue 0 (RX) & Queue 1 (TX), and posts
/// initial receive buffers.
pub fn init() -> Option<ArmVirtioNetInfo> {
    let (base, ver) = find_virtio_net()?;
    let rx_vq = RX_VQ.as_ptr();
    let tx_vq = TX_VQ.as_ptr();

    let (mac, hdr_len, rx_avail_idx) = unsafe {
        write_bytes(rx_vq as *mut u8, 0, size_of::<Virtq>());
        write_bytes(tx_vq as *mut u8, 0, size_of::<Virtq>());
        write_bytes(TX_BUF.as_ptr() as *mut u8, 0, PKT_BUF_SIZE);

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

        // Negotiate VIRTIO_NET_F_MAC (bit 5) and, for v2, VIRTIO_F_VERSION_1 (bit 32)
        mmio_write32(base, REG_DEVICE_FEATURES_SEL, 0);
        dsb_sy();
        let dev_feat_lo = mmio_read32(base, REG_DEVICE_FEATURES);
        let has_mac = (dev_feat_lo & VIRTIO_NET_F_MAC) != 0;
        let drv_feat_lo = if has_mac { VIRTIO_NET_F_MAC } else { 0 };

        let version_1_acked = if ver == 2 {
            mmio_write32(base, REG_DEVICE_FEATURES_SEL, 1);
            dsb_sy();
            let feat_hi = mmio_read32(base, REG_DEVICE_FEATURES) & 1;

            mmio_write32(base, REG_DRIVER_FEATURES_SEL, 0);
            dsb_sy();
            mmio_write32(base, REG_DRIVER_FEATURES, drv_feat_lo);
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
                return None;
            }
            feat_hi != 0
        } else {
            mmio_write32(base, REG_DRIVER_FEATURES_SEL, 0);
            dsb_sy();
            mmio_write32(base, REG_DRIVER_FEATURES, drv_feat_lo);
            dsb_sy();
            mmio_write32(base, REG_GUEST_PAGE_SIZE, 4096);
            dsb_sy();
            false
        };

        if !setup_queue(base, ver, QUEUE_RX, rx_vq) || !setup_queue(base, ver, QUEUE_TX, tx_vq) {
            mmio_write32(base, REG_STATUS, STATUS_FAILED);
            return None;
        }

        let mut mac = FALLBACK_MAC;
        if has_mac {
            for (i, slot) in mac.iter_mut().enumerate() {
                *slot = mmio_read8(base, REG_CONFIG_MAC + i);
            }
        }

        let rx_avail = prefill_rx_queue(rx_vq);

        let final_status = if ver == 2 {
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK
        } else {
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK
        };
        mmio_write32(base, REG_STATUS, final_status);
        dsb_sy();

        // Notify Queue 0 (RX) now that DRIVER_OK is active
        mmio_write32(base, REG_QUEUE_NOTIFY, QUEUE_RX);
        dsb_sy();

        (mac, hdr_len_for_transport(ver, version_1_acked), rx_avail)
    };

    let info = ArmVirtioNetInfo {
        mmio_base: base,
        mmio_version: ver,
        mac,
    };

    unsafe {
        *NET_STATE.as_ptr() = NetState {
            info,
            hdr_len,
            rx_avail_idx,
            rx_last_used_idx: 0,
            tx_avail_idx: 0,
            tx_last_used_idx: 0,
        };
    }
    NET_READY.store(true, Ordering::Release);
    Some(info)
}

/// Returns information about the initialized VirtIO-Net device, or `None` if absent.
pub fn info() -> Option<ArmVirtioNetInfo> {
    if !NET_READY.load(Ordering::Acquire) {
        return None;
    }
    Some(unsafe { (*NET_STATE.as_ptr()).info })
}

/// Transmits a raw Ethernet frame over Queue 1 (TX), prepending the negotiated 10/12-byte `VirtioNetHdr`.
pub fn send_frame(eth_frame: &[u8]) -> bool {
    if !NET_READY.load(Ordering::Acquire) {
        return false;
    }

    let state = unsafe { &mut *NET_STATE.as_ptr() };
    let tx_buf = unsafe { &mut *TX_BUF.as_ptr() };
    let total_len = match encode_virtio_net_frame(state.hdr_len, eth_frame, tx_buf) {
        Some(n) => n,
        None => return false,
    };

    let tx_vq = TX_VQ.as_ptr();
    unsafe {
        write_volatile(
            addr_of_mut!((*tx_vq).page0.desc[0]),
            VirtqDesc {
                addr: TX_BUF.as_ptr() as u64,
                len: total_len as u32,
                flags: 0,
                next: 0,
            },
        );

        let ring_slot = (state.tx_avail_idx as usize) % QUEUE_SIZE;
        write_volatile(addr_of_mut!((*tx_vq).page0.avail.ring[ring_slot]), 0u16);
        dsb_sy();

        state.tx_avail_idx = state.tx_avail_idx.wrapping_add(1);
        write_volatile(addr_of_mut!((*tx_vq).page0.avail.idx), state.tx_avail_idx);
        dsb_sy();

        mmio_write32(state.info.mmio_base, REG_QUEUE_NOTIFY, QUEUE_TX);
        dsb_sy();

        let mut done = false;
        for _ in 0..2_000_000u32 {
            let cur_used = read_volatile(addr_of!((*tx_vq).page1.used.idx));
            if cur_used != state.tx_last_used_idx {
                dsb_sy();
                state.tx_last_used_idx = cur_used;
                done = true;
                break;
            }
            core::hint::spin_loop();
        }

        let isr = mmio_read32(state.info.mmio_base, REG_INTERRUPT_STATUS);
        if isr != 0 {
            mmio_write32(state.info.mmio_base, REG_INTERRUPT_ACK, isr);
        }

        done
    }
}

/// Polls Queue 0 (RX) for a completed Ethernet frame, strips the 10/12-byte `VirtioNetHdr`,
/// copies the Ethernet payload into `out`, and immediately reposts the RX descriptor.
pub fn poll_rx(out: &mut [u8]) -> Option<usize> {
    if !NET_READY.load(Ordering::Acquire) {
        return None;
    }

    let state = unsafe { &mut *NET_STATE.as_ptr() };
    let rx_vq = RX_VQ.as_ptr();

    unsafe {
        let cur_used = read_volatile(addr_of!((*rx_vq).page1.used.idx));
        if cur_used == state.rx_last_used_idx {
            return None;
        }
        dsb_sy();

        let used_slot = (state.rx_last_used_idx as usize) % QUEUE_SIZE;
        let elem = read_volatile(addr_of!((*rx_vq).page1.used.ring[used_slot]));
        state.rx_last_used_idx = state.rx_last_used_idx.wrapping_add(1);

        let desc_idx = (elem.id as usize) % QUEUE_SIZE;
        let raw_len = (elem.len as usize).min(PKT_BUF_SIZE);
        let rx_bufs = &*RX_BUFS.as_ptr();
        let raw = &rx_bufs[desc_idx][..raw_len];

        let copied = match decode_virtio_net_frame(state.hdr_len, raw) {
            Some(eth) if eth.len() <= out.len() => {
                out[..eth.len()].copy_from_slice(eth);
                Some(eth.len())
            }
            _ => None,
        };

        // Immediately recycle descriptor back into RX available ring
        let avail_slot = (state.rx_avail_idx as usize) % QUEUE_SIZE;
        write_volatile(
            addr_of_mut!((*rx_vq).page0.avail.ring[avail_slot]),
            desc_idx as u16,
        );
        dsb_sy();
        state.rx_avail_idx = state.rx_avail_idx.wrapping_add(1);
        write_volatile(addr_of_mut!((*rx_vq).page0.avail.idx), state.rx_avail_idx);
        dsb_sy();

        mmio_write32(state.info.mmio_base, REG_QUEUE_NOTIFY, QUEUE_RX);
        let isr = mmio_read32(state.info.mmio_base, REG_INTERRUPT_STATUS);
        if isr != 0 {
            mmio_write32(state.info.mmio_base, REG_INTERRUPT_ACK, isr);
        }

        copied
    }
}

/// Computes an RFC 1071 16-bit one's-complement Internet checksum in pure integer arithmetic.
pub fn internet_checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0usize;
    while i + 1 < data.len() {
        let word = u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        sum = sum.wrapping_add(word);
        i += 2;
    }
    if i < data.len() {
        sum = sum.wrapping_add((data[i] as u32) << 8);
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Builds a 42-byte Ethernet + ARP Who-Has request frame into `out`.
pub fn build_arp_request(
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    target_ip: [u8; 4],
    out: &mut [u8],
) -> Option<usize> {
    if out.len() < ARP_FRAME_LEN {
        return None;
    }
    // Ethernet header (14 bytes)
    out[0..6].copy_from_slice(&[0xFF; 6]); // Broadcast destination
    out[6..12].copy_from_slice(&src_mac);
    out[12..14].copy_from_slice(&ETHERTYPE_ARP.to_be_bytes());

    // ARP payload (28 bytes)
    out[14..16].copy_from_slice(&1u16.to_be_bytes()); // HTYPE = Ethernet
    out[16..18].copy_from_slice(&ETHERTYPE_IPV4.to_be_bytes()); // PTYPE = IPv4
    out[18] = 6; // HLEN
    out[19] = 4; // PLEN
    out[20..22].copy_from_slice(&ARP_OP_REQUEST.to_be_bytes());
    out[22..28].copy_from_slice(&src_mac);
    out[28..32].copy_from_slice(&src_ip);
    out[32..38].copy_from_slice(&[0u8; 6]);
    out[38..42].copy_from_slice(&target_ip);
    Some(ARP_FRAME_LEN)
}

/// Parses an Ethernet + IPv4 ARP packet from `frame`.
pub fn parse_arp_frame(frame: &[u8]) -> Option<ParsedArp> {
    if frame.len() < ARP_FRAME_LEN {
        return None;
    }
    let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
    let htype = u16::from_be_bytes([frame[14], frame[15]]);
    let ptype = u16::from_be_bytes([frame[16], frame[17]]);
    if ethertype != ETHERTYPE_ARP || htype != 1 || ptype != ETHERTYPE_IPV4 || frame[18] != 6 || frame[19] != 4 {
        return None;
    }
    let opcode = u16::from_be_bytes([frame[20], frame[21]]);
    let mut sender_mac = [0u8; 6];
    let mut sender_ip = [0u8; 4];
    let mut target_mac = [0u8; 6];
    let mut target_ip = [0u8; 4];
    sender_mac.copy_from_slice(&frame[22..28]);
    sender_ip.copy_from_slice(&frame[28..32]);
    target_mac.copy_from_slice(&frame[32..38]);
    target_ip.copy_from_slice(&frame[38..42]);
    Some(ParsedArp {
        opcode,
        sender_mac,
        sender_ip,
        target_mac,
        target_ip,
    })
}

/// Builds a complete Ethernet + IPv4 + ICMP Echo Request frame with valid RFC 1071 checksums.
#[allow(clippy::too_many_arguments)]
pub fn build_icmp_echo(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    ident: u16,
    seq: u16,
    payload: &[u8],
    out: &mut [u8],
) -> Option<usize> {
    let icmp_len = 8usize.checked_add(payload.len())?;
    let ip_total_len = 20usize.checked_add(icmp_len)?;
    if ip_total_len > 1500 {
        return None;
    }
    let frame_len = ETH_HDR_LEN.checked_add(ip_total_len)?;
    if out.len() < frame_len {
        return None;
    }

    // Ethernet header (0..14)
    out[0..6].copy_from_slice(&dst_mac);
    out[6..12].copy_from_slice(&src_mac);
    out[12..14].copy_from_slice(&ETHERTYPE_IPV4.to_be_bytes());

    // IPv4 header (14..34)
    let ip = &mut out[14..34];
    ip[0] = 0x45; // Version 4, IHL 5 (20 bytes)
    ip[1] = 0x00; // DSCP / ECN
    ip[2..4].copy_from_slice(&(ip_total_len as u16).to_be_bytes());
    ip[4..6].copy_from_slice(&ident.to_be_bytes());
    ip[6..8].copy_from_slice(&0x4000u16.to_be_bytes()); // Don't Fragment
    ip[8] = 64; // TTL
    ip[9] = IP_PROTO_ICMP;
    ip[10] = 0;
    ip[11] = 0;
    ip[12..16].copy_from_slice(&src_ip);
    ip[16..20].copy_from_slice(&dst_ip);
    let ip_csum = internet_checksum(ip);
    ip[10..12].copy_from_slice(&ip_csum.to_be_bytes());

    // ICMP Echo Request (34..frame_len)
    let icmp = &mut out[34..frame_len];
    icmp[0] = ICMP_ECHO_REQUEST;
    icmp[1] = 0;
    icmp[2] = 0;
    icmp[3] = 0;
    icmp[4..6].copy_from_slice(&ident.to_be_bytes());
    icmp[6..8].copy_from_slice(&seq.to_be_bytes());
    icmp[8..].copy_from_slice(payload);
    let icmp_csum = internet_checksum(icmp);
    icmp[2..4].copy_from_slice(&icmp_csum.to_be_bytes());

    Some(frame_len)
}

/// Parses and checksum-verifies an Ethernet + IPv4 + ICMP Echo (Request or Reply) frame.
pub fn parse_icmp_echo(frame: &[u8]) -> Option<ParsedIcmpEcho> {
    if frame.len() < ETH_HDR_LEN + 20 + 8 {
        return None;
    }
    if u16::from_be_bytes([frame[12], frame[13]]) != ETHERTYPE_IPV4 {
        return None;
    }
    let ver_ihl = frame[14];
    if (ver_ihl >> 4) != 4 {
        return None;
    }
    let ihl_bytes = ((ver_ihl & 0x0F) as usize) * 4;
    if ihl_bytes < 20 || frame.len() < ETH_HDR_LEN + ihl_bytes + 8 {
        return None;
    }
    let ip_total_len = u16::from_be_bytes([frame[16], frame[17]]) as usize;
    if ip_total_len < ihl_bytes + 8 || frame.len() < ETH_HDR_LEN + ip_total_len {
        return None;
    }
    let ip_hdr = &frame[ETH_HDR_LEN..ETH_HDR_LEN + ihl_bytes];
    if internet_checksum(ip_hdr) != 0 {
        return None;
    }
    if ip_hdr[9] != IP_PROTO_ICMP {
        return None;
    }

    let icmp_start = ETH_HDR_LEN + ihl_bytes;
    let icmp_end = ETH_HDR_LEN + ip_total_len;
    let icmp = &frame[icmp_start..icmp_end];
    if internet_checksum(icmp) != 0 {
        return None;
    }

    let icmp_type = icmp[0];
    if icmp_type != ICMP_ECHO_REQUEST && icmp_type != ICMP_ECHO_REPLY {
        return None;
    }

    let mut dst_mac = [0u8; 6];
    let mut src_mac = [0u8; 6];
    let mut src_ip = [0u8; 4];
    let mut dst_ip = [0u8; 4];
    dst_mac.copy_from_slice(&frame[0..6]);
    src_mac.copy_from_slice(&frame[6..12]);
    src_ip.copy_from_slice(&ip_hdr[12..16]);
    dst_ip.copy_from_slice(&ip_hdr[16..20]);

    Some(ParsedIcmpEcho {
        src_mac,
        dst_mac,
        src_ip,
        dst_ip,
        icmp_type,
        icmp_code: icmp[1],
        ident: u16::from_be_bytes([icmp[4], icmp[5]]),
        seq: u16::from_be_bytes([icmp[6], icmp[7]]),
        payload_len: icmp.len() - 8,
    })
}

/// Verifies VirtIO-Net ABI layout, 10/12-byte header framing, ARP & ICMP Echo packet synthesis,
/// RFC 1071 checksum verification (including corruption rejection), and safe absent-device handling.
pub fn virtio_net_selftest() -> bool {
    // 1. Struct layout, header lengths, and 4 KiB split-virtqueue alignment
    if size_of::<VirtioNetHdr>() != VIRTIO_NET_HDR_LEN_V2
        || hdr_len_for_transport(1, false) != VIRTIO_NET_HDR_LEN_V1
        || hdr_len_for_transport(2, true) != VIRTIO_NET_HDR_LEN_V2
        || align_of::<Virtq>() != 4096
    {
        return false;
    }
    let rx_ptr = RX_VQ.as_ptr();
    let tx_ptr = TX_VQ.as_ptr();
    if ((rx_ptr as usize) & 0xFFF) != 0 || ((tx_ptr as usize) & 0xFFF) != 0 {
        return false;
    }
    let rx_used_off = unsafe { (addr_of!((*rx_ptr).page1.used) as usize) - (rx_ptr as usize) };
    let tx_used_off = unsafe { (addr_of!((*tx_ptr).page1.used) as usize) - (tx_ptr as usize) };
    if rx_used_off != 4096 || tx_used_off != 4096 {
        return false;
    }

    // 2. ARP request + reply round-trip + short-buffer rejection
    let src_mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    let dst_mac = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x02];
    let src_ip = [10, 0, 2, 15];
    let gw_ip = [10, 0, 2, 2];

    let mut tiny = [0u8; 16];
    if build_arp_request(src_mac, src_ip, gw_ip, &mut tiny).is_some() {
        return false;
    }

    let mut arp_buf = [0u8; 64];
    let arp_len = match build_arp_request(src_mac, src_ip, gw_ip, &mut arp_buf) {
        Some(len) if len == ARP_FRAME_LEN => len,
        _ => return false,
    };
    let parsed_arp = match parse_arp_frame(&arp_buf[..arp_len]) {
        Some(p) => p,
        None => return false,
    };
    if parsed_arp.opcode != ARP_OP_REQUEST
        || parsed_arp.sender_mac != src_mac
        || parsed_arp.sender_ip != src_ip
        || parsed_arp.target_ip != gw_ip
        || parsed_arp.target_mac != [0; 6]
    {
        return false;
    }

    // Mutate into ARP Reply and verify parse_arp_frame handles ARP_OP_REPLY cleanly
    let mut arp_reply = arp_buf;
    arp_reply[20..22].copy_from_slice(&ARP_OP_REPLY.to_be_bytes());
    arp_reply[22..28].copy_from_slice(&dst_mac);
    arp_reply[28..32].copy_from_slice(&gw_ip);
    arp_reply[32..38].copy_from_slice(&src_mac);
    arp_reply[38..42].copy_from_slice(&src_ip);
    match parse_arp_frame(&arp_reply[..arp_len]) {
        Some(rep)
            if rep.opcode == ARP_OP_REPLY
                && rep.sender_mac == dst_mac
                && rep.sender_ip == gw_ip
                && rep.target_mac == src_mac
                && rep.target_ip == src_ip => {}
        _ => return false,
    }

    // 3. ICMP Echo Request builder + checksum verification + corruption detection
    let payload = b"WMOS-ARM64-PING";
    let mut icmp_buf = [0u8; 128];
    let icmp_len = match build_icmp_echo(
        src_mac,
        dst_mac,
        src_ip,
        gw_ip,
        0x4242,
        7,
        payload,
        &mut icmp_buf,
    ) {
        Some(len) if len == ETH_HDR_LEN + 20 + 8 + payload.len() => len,
        _ => return false,
    };
    let parsed_icmp = match parse_icmp_echo(&icmp_buf[..icmp_len]) {
        Some(p) => p,
        None => return false,
    };
    if parsed_icmp.src_mac != src_mac
        || parsed_icmp.dst_mac != dst_mac
        || parsed_icmp.src_ip != src_ip
        || parsed_icmp.dst_ip != gw_ip
        || parsed_icmp.icmp_type != ICMP_ECHO_REQUEST
        || parsed_icmp.icmp_code != 0
        || parsed_icmp.ident != 0x4242
        || parsed_icmp.seq != 7
        || parsed_icmp.payload_len != payload.len()
    {
        return false;
    }

    // Corrupt ICMP payload byte -> checksum must fail
    let mut bad_icmp = icmp_buf;
    bad_icmp[icmp_len - 1] ^= 0x01;
    if parse_icmp_echo(&bad_icmp[..icmp_len]).is_some() {
        return false;
    }

    // Corrupt IPv4 header TTL byte -> IPv4 checksum must fail
    let mut bad_ip = icmp_buf;
    bad_ip[14 + 8] ^= 0x01;
    if parse_icmp_echo(&bad_ip[..icmp_len]).is_some() {
        return false;
    }

    // 4. VirtioNetHdr 10-byte (v1) and 12-byte (v2) encapsulation/decapsulation round-trip
    let mut wire = [0xAAu8; 128];
    for &hlen in &[VIRTIO_NET_HDR_LEN_V1, VIRTIO_NET_HDR_LEN_V2] {
        let total = match encode_virtio_net_frame(hlen, &arp_buf[..arp_len], &mut wire) {
            Some(n) if n == hlen + arp_len => n,
            _ => return false,
        };
        if wire[..hlen].iter().any(|&b| b != 0) {
            return false;
        }
        match decode_virtio_net_frame(hlen, &wire[..total]) {
            Some(decoded) if decoded == &arp_buf[..arp_len] => {}
            _ => return false,
        }
    }

    // 5. Safe non-faulting rejection when hardware is absent (or invalid short frame if present)
    let mut rx_tmp = [0u8; 64];
    if info().is_some() {
        if send_frame(&[0u8; 4]) {
            return false;
        }
    } else if send_frame(&arp_buf[..arp_len]) || poll_rx(&mut rx_tmp).is_some() {
        return false;
    }

    true
}
