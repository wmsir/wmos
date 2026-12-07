//! VirtIO 1.0 Modern PCI Network driver (`0x1AF4:0x1000` transitional / `0x1041` modern).
//!
//! Uses 12-byte VirtIO 1.0 `virtio_net_hdr_v1` framing over Split Virtqueues (`rxq=0, txq=1`)
//! for zero-overhead Ethernet networking on KVM/QEMU, AWS, GCP, and Alibaba Cloud instances.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

use crate::arch::cpu;
use crate::drivers::e1000::NicInfo;
use crate::drivers::pci;
use crate::drivers::virtio::{
    SplitVirtqueue, VirtioTransport, VirtqDesc, VIRTQ_DESC_F_WRITE, VIRTIO_PCI_VENDOR,
};
use crate::mem::{pmm, vmm};

const VIRTIO_NET_MMIO_VIRT: u64 = 0xFFFF_B006_0000_0000;

const VIRTIO_NET_F_MAC: u64 = 1 << 5;
const VIRTIO_NET_F_STATUS: u64 = 1 << 16;

const VIRTIO_NET_HDR_LEN: usize = 12;
const RING_SLOTS: usize = 16;
const SLOT_BYTES: usize = 2048;

struct VirtioNetState {
    #[allow(dead_code)]
    transport: VirtioTransport,
    info: NicInfo,
    rxq: SplitVirtqueue,
    txq: SplitVirtqueue,
    rx_frames: [u64; 8],
    tx_frames: [u64; 8],
    tx_next: usize,
    tx_in_flight: usize,
}

struct VirtioNetLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<VirtioNetState>>,
}

unsafe impl Sync for VirtioNetLock {}

static VIRTIO_NET: VirtioNetLock = VirtioNetLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

static TX_PACKETS: AtomicU64 = AtomicU64::new(0);
static RX_PACKETS: AtomicU64 = AtomicU64::new(0);

struct IrqGuard<'a> {
    lock: &'a VirtioNetLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a VirtioNetLock) -> Self {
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
    fn inner_mut(&mut self) -> &mut Option<VirtioNetState> {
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
fn slot_phys(frames: &[u64; 8], idx: usize) -> u64 {
    frames[idx / 2] + ((idx % 2) * SLOT_BYTES) as u64
}

/// Probes the PCI bus for a VirtIO 1.0 Network device (`0x1AF4:0x1000` or `0x1041`).
pub fn init() -> Option<NicInfo> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.vendor_id == VIRTIO_PCI_VENDOR && (d.device_id == 0x1000 || d.device_id == 0x1041))?;

    let transport = VirtioTransport::probe(&dev, VIRTIO_NET_MMIO_VIRT)?;
    let negotiated = transport.negotiate_features(VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS)?;

    let mut rxq = transport.setup_queue(0, 64)?;
    let txq = transport.setup_queue(1, 64)?;
    if (rxq.qsize as usize) < RING_SLOTS || (txq.qsize as usize) < RING_SLOTS {
        return None;
    }

    let hhdm = vmm::hhdm_offset();
    let mut rx_frames = [0u64; 8];
    let mut tx_frames = [0u64; 8];
    for f in rx_frames.iter_mut() {
        let p = pmm::alloc_frame()?;
        unsafe {
            write_bytes((p + hhdm) as *mut u8, 0, 4096);
        }
        *f = p;
    }
    for f in tx_frames.iter_mut() {
        let p = pmm::alloc_frame()?;
        unsafe {
            write_bytes((p + hhdm) as *mut u8, 0, 4096);
        }
        *f = p;
    }

    let mut mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    if (negotiated & VIRTIO_NET_F_MAC) != 0 {
        for (i, byte) in mac.iter_mut().enumerate() {
            *byte = unsafe { read_volatile((transport.device_virt + i as u64) as *const u8) };
        }
    }

    // Pre-populate RX ring descriptors before marking DRIVER_OK.
    for i in 0..RING_SLOTS {
        let buf_phys = slot_phys(&rx_frames, i);
        rxq.set_desc(
            i as u16,
            VirtqDesc {
                addr: buf_phys,
                len: SLOT_BYTES as u32,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );
        rxq.push_avail(i as u16);
    }

    // Spec §3.1.1: mark DRIVER_OK before notifying queues!
    transport.mark_driver_ok();
    rxq.notify();

    let info = NicInfo {
        mac,
        vendor_id: dev.vendor_id,
        device_id: dev.device_id,
    };

    let mut guard = IrqGuard::acquire(&VIRTIO_NET);
    *guard.inner_mut() = Some(VirtioNetState {
        transport,
        info,
        rxq,
        txq,
        rx_frames,
        tx_frames,
        tx_next: 0,
        tx_in_flight: 0,
    });
    TX_PACKETS.store(0, Ordering::Release);
    RX_PACKETS.store(0, Ordering::Release);

    Some(info)
}

/// Returns [`NicInfo`] if a VirtIO-Net adapter is active.
pub fn info() -> Option<NicInfo> {
    let mut guard = IrqGuard::acquire(&VIRTIO_NET);
    guard.inner_mut().as_ref().map(|s| s.info)
}

/// Transmits a raw Ethernet frame (`14..=1514` bytes) prefixed with a 12-byte `virtio_net_hdr_v1`.
pub fn send_frame(frame: &[u8]) -> Result<(), &'static str> {
    if frame.len() < 14 || frame.len() > 1514 {
        return Err("Invalid Ethernet frame length");
    }

    let mut guard = IrqGuard::acquire(&VIRTIO_NET);
    let state = guard.inner_mut().as_mut().ok_or("No VirtIO-Net NIC active")?;

    // Reclaim completed TX descriptors.
    while state.txq.pop_used().is_some() {
        state.tx_in_flight = state.tx_in_flight.saturating_sub(1);
    }
    if state.tx_in_flight >= RING_SLOTS {
        for _ in 0..200_000 {
            if state.txq.pop_used().is_some() {
                state.tx_in_flight = state.tx_in_flight.saturating_sub(1);
                break;
            }
            core::hint::spin_loop();
        }
    }
    if state.tx_in_flight >= RING_SLOTS {
        return Err("VirtIO-Net TX ring full");
    }

    let idx = state.tx_next;
    state.tx_next = (idx + 1) % RING_SLOTS;

    let buf_phys = slot_phys(&state.tx_frames, idx);
    let buf_virt = (buf_phys + vmm::hhdm_offset()) as *mut u8;
    let total_len = VIRTIO_NET_HDR_LEN + frame.len();

    unsafe {
        write_bytes(buf_virt, 0, VIRTIO_NET_HDR_LEN);
        copy_nonoverlapping(frame.as_ptr(), buf_virt.add(VIRTIO_NET_HDR_LEN), frame.len());
    }
    fence(Ordering::Release);

    state.txq.set_desc(
        idx as u16,
        VirtqDesc {
            addr: buf_phys,
            len: total_len as u32,
            flags: 0,
            next: 0,
        },
    );
    state.txq.push_avail(idx as u16);
    state.txq.notify();
    state.tx_in_flight += 1;

    TX_PACKETS.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Polls the VirtIO-Net RX ring for an incoming Ethernet frame, stripping the 12-byte VirtIO header.
pub fn poll_recv(buf: &mut [u8]) -> Option<usize> {
    let mut guard = IrqGuard::acquire(&VIRTIO_NET);
    let state = guard.inner_mut().as_mut()?;

    let hhdm = vmm::hhdm_offset();
    for _ in 0..RING_SLOTS {
        let elem = state.rxq.pop_used()?;
        let slot = (elem.id as usize) % RING_SLOTS;
        let total = (elem.len as usize).min(SLOT_BYTES);
        let buf_phys = slot_phys(&state.rx_frames, slot);
        let buf_virt = (buf_phys + hhdm) as *const u8;

        let copy_len = if total > VIRTIO_NET_HDR_LEN {
            let payload_len = (total - VIRTIO_NET_HDR_LEN).min(buf.len());
            unsafe {
                copy_nonoverlapping(
                    buf_virt.add(VIRTIO_NET_HDR_LEN),
                    buf.as_mut_ptr(),
                    payload_len,
                );
            }
            payload_len
        } else {
            0
        };

        // Immediately replenish RX descriptor.
        state.rxq.set_desc(
            slot as u16,
            VirtqDesc {
                addr: buf_phys,
                len: SLOT_BYTES as u32,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );
        state.rxq.push_avail(slot as u16);
        state.rxq.notify();

        if copy_len > 0 {
            RX_PACKETS.fetch_add(1, Ordering::Relaxed);
            return Some(copy_len);
        }
    }

    None
}

/// Returns `(tx_packets, rx_packets)` counters since VirtIO-Net initialization.
#[inline]
pub fn stats() -> (u64, u64) {
    (
        TX_PACKETS.load(Ordering::Relaxed),
        RX_PACKETS.load(Ordering::Relaxed),
    )
}
