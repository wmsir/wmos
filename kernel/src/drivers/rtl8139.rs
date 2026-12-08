//! Realtek RTL8139 PCI Fast Ethernet driver (`0x10EC:0x8139`).
//!
//! Works on real legacy PCs, VirtualBox, and QEMU `-device rtl8139` for live Realtek CI verification.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{copy_nonoverlapping, write_bytes};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

use crate::arch::cpu;
use crate::arch::io::{inb, outb, outl, outw};
use crate::drivers::e1000::NicInfo;
use crate::drivers::pci;
use crate::mem::{pmm, vmm};

const REG_IDR0: u16 = 0x00;
const REG_TSD0: u16 = 0x10;
const REG_TSAD0: u16 = 0x20;
const REG_RBSTART: u16 = 0x30;
const REG_CMD: u16 = 0x37;
const REG_CAPR: u16 = 0x38;
const REG_IMR: u16 = 0x3C;
const REG_ISR: u16 = 0x3E;
const REG_TCR: u16 = 0x40;
const REG_RCR: u16 = 0x44;
const REG_CONFIG1: u16 = 0x52;

const RX_RING_SIZE: usize = 8192;

struct Rtl8139State {
    io_base: u16,
    info: NicInfo,
    rx_phys: u64,
    tx_phys: [u64; 4],
    rx_off: usize,
    tx_cur: usize,
}

struct Rtl8139Lock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<Rtl8139State>>,
}

unsafe impl Sync for Rtl8139Lock {}

static RTL8139: Rtl8139Lock = Rtl8139Lock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};
static TX_PACKETS: AtomicU64 = AtomicU64::new(0);
static RX_PACKETS: AtomicU64 = AtomicU64::new(0);

struct Guard<'a> {
    lock: &'a Rtl8139Lock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a Rtl8139Lock) -> Self {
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
    fn inner_mut(&mut self) -> &mut Option<Rtl8139State> {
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

/// Probes PCI for Realtek RTL8139 (`0x10EC:0x8139`), allocates 12 KiB contiguous RX DMA ring,
/// and initializes I/O registers for polling TX/RX Ethernet operation.
pub fn init() -> Option<NicInfo> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.vendor_id == 0x10EC && d.device_id == 0x8139)?;

    let bar0 = pci::read_u32(dev.bus, dev.device, dev.function, 0x10);
    if (bar0 & 1) == 0 {
        return None;
    }
    let io_base = (bar0 & !0x3) as u16;
    if io_base == 0 {
        return None;
    }

    // Enable I/O Space (bit 0) + Bus Master (bit 2)
    let cmd = pci::read_u16(dev.bus, dev.device, dev.function, 0x04);
    pci::write_u32(dev.bus, dev.device, dev.function, 0x04, (cmd | 0x0005) as u32);

    // 12 KiB contiguous RX DMA buffer (8192 + 16 + 1536 WRAP slack) below 4 GiB
    let rx_phys = pmm::alloc_contiguous_frames(3)?;
    let mut tx_phys = [0u64; 4];
    for slot in &mut tx_phys {
        *slot = pmm::alloc_contiguous_frames(1)?;
    }

    let hhdm = vmm::hhdm_offset();
    unsafe {
        write_bytes((rx_phys + hhdm) as *mut u8, 0, 3 * 4096);
        for &p in &tx_phys {
            write_bytes((p + hhdm) as *mut u8, 0, 4096);
        }

        // Power on + Software Reset
        outb(io_base + REG_CONFIG1, 0x00);
        outb(io_base + REG_CMD, 0x10);
    }

    let mut reset_ok = false;
    for _ in 0..2_000_000 {
        if (unsafe { inb(io_base + REG_CMD) } & 0x10) == 0 {
            reset_ok = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !reset_ok {
        return None;
    }

    let mut mac = [0u8; 6];
    for (i, slot) in mac.iter_mut().enumerate() {
        *slot = unsafe { inb(io_base + REG_IDR0 + i as u16) };
    }

    unsafe {
        outl(io_base + REG_RBSTART, rx_phys as u32);
        outw(io_base + REG_IMR, 0x0000);
        outw(io_base + REG_ISR, 0xFFFF);
        // RBLEN=00 (8K+16) + WRAP(bit 7) + AB/AM/APM/AAP(0x0F)
        outl(io_base + REG_RCR, 0x0000_008F);
        outl(io_base + REG_TCR, 0x0300_0700);
        outb(io_base + REG_CMD, 0x0C); // Enable TX + RX
        outw(io_base + REG_CAPR, 0xFFF0); // Initial CAPR = 0 - 16
    }

    let info = NicInfo {
        mac,
        vendor_id: dev.vendor_id,
        device_id: dev.device_id,
    };

    TX_PACKETS.store(0, Ordering::Relaxed);
    RX_PACKETS.store(0, Ordering::Relaxed);
    let mut g = Guard::acquire(&RTL8139);
    *g.inner_mut() = Some(Rtl8139State {
        io_base,
        info,
        rx_phys,
        tx_phys,
        rx_off: 0,
        tx_cur: 0,
    });
    Some(info)
}

pub fn info() -> Option<NicInfo> {
    let mut g = Guard::acquire(&RTL8139);
    g.inner_mut().as_ref().map(|s| s.info)
}

pub fn send_frame(frame: &[u8]) -> Result<(), &'static str> {
    if frame.len() < 14 || frame.len() > 1514 {
        return Err("Invalid Ethernet frame size");
    }
    let mut g = Guard::acquire(&RTL8139);
    let st = g.inner_mut().as_mut().ok_or("RTL8139 NIC not initialized")?;

    let idx = st.tx_cur;
    let phys = st.tx_phys[idx];
    let hhdm = vmm::hhdm_offset();
    let send_len = frame.len().max(60);

    unsafe {
        let dst = (phys + hhdm) as *mut u8;
        if send_len > frame.len() {
            write_bytes(dst.add(frame.len()), 0, send_len - frame.len());
        }
        copy_nonoverlapping(frame.as_ptr(), dst, frame.len());
        fence(Ordering::SeqCst);
        outl(st.io_base + REG_TSAD0 + (idx as u16) * 4, phys as u32);
        outl(st.io_base + REG_TSD0 + (idx as u16) * 4, send_len as u32);
    }

    st.tx_cur = (idx + 1) & 3;
    TX_PACKETS.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

pub fn poll_recv(buf: &mut [u8]) -> Option<usize> {
    let mut g = Guard::acquire(&RTL8139);
    let st = g.inner_mut().as_mut()?;

    if (unsafe { inb(st.io_base + REG_CMD) } & 0x01) != 0 {
        return None; // BUFE = 1 (buffer empty)
    }

    fence(Ordering::Acquire);
    let hhdm = vmm::hhdm_offset();
    let base = (st.rx_phys + hhdm) as *const u8;
    let off = st.rx_off;
    let hdr = unsafe { core::slice::from_raw_parts(base.add(off), 4) };
    let status = u16::from_le_bytes([hdr[0], hdr[1]]);
    let pkt_len = u16::from_le_bytes([hdr[2], hdr[3]]) as usize;

    let out = if (status & 0x01) != 0 && pkt_len >= 18 && pkt_len <= 1518 {
        let payload_len = pkt_len - 4;
        if payload_len <= buf.len() {
            unsafe {
                copy_nonoverlapping(base.add(off + 4), buf.as_mut_ptr(), payload_len);
            }
            RX_PACKETS.fetch_add(1, Ordering::Relaxed);
            Some(payload_len)
        } else {
            None
        }
    } else {
        None
    };

    st.rx_off = (off + pkt_len + 4 + 3) & !3;
    st.rx_off %= RX_RING_SIZE;
    unsafe {
        outw(st.io_base + REG_CAPR, (st.rx_off as u16).wrapping_sub(16));
        outw(st.io_base + REG_ISR, 0xFFFF);
    }
    out
}

pub fn stats() -> (u64, u64) {
    (
        TX_PACKETS.load(Ordering::Relaxed),
        RX_PACKETS.load(Ordering::Relaxed),
    )
}
