//! Realtek PCIe Gigabit Ethernet driver (`RTL8168` / `RTL8111` / `RTL8169` / `RTL8101E` / `RTL8125`).
//!
//! Covers the vast majority of consumer x86_64 Windows PC motherboards (`vendor=0x10EC`).

use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

use crate::arch::cpu;
use crate::drivers::e1000::NicInfo;
use crate::drivers::pci;
use crate::mem::{pmm, vmm};

const RTL8169_MMIO_VIRT: u64 = 0xFFFF_B00A_0000_0000;
const RING_LEN: usize = 16;
const BUF_SIZE: usize = 2048;

const REG_IDR0: u64 = 0x00;
const REG_TNPDS_LO: u64 = 0x20;
const REG_TNPDS_HI: u64 = 0x24;
const REG_CMD: u64 = 0x37;
const REG_TPPOLL: u64 = 0x38;
const REG_IMR: u64 = 0x3C;
const REG_ISR: u64 = 0x3E;
const REG_TCR: u64 = 0x40;
const REG_RCR: u64 = 0x44;
const REG_CFG9346: u64 = 0x50;
const REG_RMS: u64 = 0xDA;
const REG_CPCR: u64 = 0xE0;
const REG_RDSAR_LO: u64 = 0xE4;
const REG_RDSAR_HI: u64 = 0xE8;
const REG_MTPS: u64 = 0xEC;

const DESC_OWN: u32 = 1 << 31;
const DESC_EOR: u32 = 1 << 30;
const DESC_FS: u32 = 1 << 29;
const DESC_LS: u32 = 1 << 28;

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct RtlDesc {
    opts1: u32,
    opts2: u32,
    addr_lo: u32,
    addr_hi: u32,
}

struct Rtl8169State {
    mmio: u64,
    info: NicInfo,
    rx_ring_phys: u64,
    tx_ring_phys: u64,
    rx_buf_frames: [u64; 8],
    tx_buf_frames: [u64; 8],
    rx_cur: usize,
    tx_cur: usize,
}

struct RtlLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<Rtl8169State>>,
}

unsafe impl Sync for RtlLock {}

static RTL8169: RtlLock = RtlLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};
static TX_PACKETS: AtomicU64 = AtomicU64::new(0);
static RX_PACKETS: AtomicU64 = AtomicU64::new(0);

struct Guard<'a> {
    lock: &'a RtlLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a RtlLock) -> Self {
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
    fn inner_mut(&mut self) -> &mut Option<Rtl8169State> {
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

#[inline]
unsafe fn r8(base: u64, off: u64) -> u8 {
    unsafe { read_volatile((base + off) as *const u8) }
}
#[inline]
unsafe fn w8(base: u64, off: u64, v: u8) {
    unsafe { write_volatile((base + off) as *mut u8, v) }
}
#[inline]
unsafe fn w16(base: u64, off: u64, v: u16) {
    unsafe { write_volatile((base + off) as *mut u16, v) }
}
#[inline]
unsafe fn w32(base: u64, off: u64, v: u32) {
    unsafe { write_volatile((base + off) as *mut u32, v) }
}

/// Probes PCI for Realtek RTL8168/8111/8169/8101E/8125 Gigabit Ethernet controllers.
pub fn init() -> Option<NicInfo> {
    let dev = pci::devices().into_iter().find(|d| {
        d.vendor_id == 0x10EC
            && matches!(
                d.device_id,
                0x8168 | 0x8169 | 0x8136 | 0x8167 | 0x8161 | 0x8162 | 0x8125
            )
    })?;

    // PCIe RTL8168/8111 exposes MMIO on BAR2 (0x18); PCI RTL8169 uses BAR0/BAR1.
    let mut bar_phys = 0u64;
    for bar_idx in [2u8, 0, 1, 4] {
        let raw = pci::read_u32(dev.bus, dev.device, dev.function, 0x10 + bar_idx * 4);
        if raw != 0 && (raw & 1) == 0 {
            bar_phys = pci::read_bar64(dev.bus, dev.device, dev.function, bar_idx);
            if bar_phys != 0 {
                break;
            }
        }
    }
    if bar_phys == 0 {
        return None;
    }

    pci::enable_mem_and_bus_master(dev.bus, dev.device, dev.function);

    let page_phys = bar_phys & !0xFFF;
    let page_off = bar_phys & 0xFFF;
    let flags = vmm::PRESENT | vmm::WRITABLE | vmm::CACHE_DISABLE | vmm::WRITE_THROUGH;
    if vmm::translate(RTL8169_MMIO_VIRT).is_none()
        && vmm::map_page(RTL8169_MMIO_VIRT, page_phys, flags).is_err()
    {
        return None;
    }
    let mmio = RTL8169_MMIO_VIRT + page_off;

    // Software reset
    unsafe {
        w8(mmio, REG_CMD, 0x10);
    }
    let mut reset_ok = false;
    for _ in 0..2_000_000 {
        if (unsafe { r8(mmio, REG_CMD) } & 0x10) == 0 {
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
        *slot = unsafe { r8(mmio, REG_IDR0 + i as u64) };
    }

    let rx_ring_phys = pmm::alloc_frame()?;
    let tx_ring_phys = pmm::alloc_frame()?;
    let mut rx_buf_frames = [0u64; 8];
    let mut tx_buf_frames = [0u64; 8];
    for slot in &mut rx_buf_frames {
        *slot = pmm::alloc_frame()?;
    }
    for slot in &mut tx_buf_frames {
        *slot = pmm::alloc_frame()?;
    }

    let hhdm = vmm::hhdm_offset();
    unsafe {
        write_bytes((rx_ring_phys + hhdm) as *mut u8, 0, 4096);
        write_bytes((tx_ring_phys + hhdm) as *mut u8, 0, 4096);
        let rx_ring = (rx_ring_phys + hhdm) as *mut RtlDesc;
        let tx_ring = (tx_ring_phys + hhdm) as *mut RtlDesc;
        for i in 0..RING_LEN {
            let rx_buf = rx_buf_frames[i / 2] + ((i % 2) * BUF_SIZE) as u64;
            let eor = if i == RING_LEN - 1 { DESC_EOR } else { 0 };
            write_volatile(
                rx_ring.add(i),
                RtlDesc {
                    opts1: DESC_OWN | eor | (BUF_SIZE as u32),
                    opts2: 0,
                    addr_lo: (rx_buf & 0xFFFF_FFFF) as u32,
                    addr_hi: (rx_buf >> 32) as u32,
                },
            );
            let tx_buf = tx_buf_frames[i / 2] + ((i % 2) * BUF_SIZE) as u64;
            write_volatile(
                tx_ring.add(i),
                RtlDesc {
                    opts1: eor,
                    opts2: 0,
                    addr_lo: (tx_buf & 0xFFFF_FFFF) as u32,
                    addr_hi: (tx_buf >> 32) as u32,
                },
            );
        }

        // Unlock configuration registers, program DMA descriptors & RX/TX rules
        w8(mmio, REG_CFG9346, 0xC0);
        w16(mmio, REG_IMR, 0x0000);
        w16(mmio, REG_ISR, 0xFFFF);
        w16(mmio, REG_RMS, 0x0600); // 1536 bytes max RX
        w8(mmio, REG_MTPS, 0x3F); // Max TX packet size
        w16(mmio, REG_CPCR, 0x0000);
        w32(mmio, REG_RDSAR_LO, (rx_ring_phys & 0xFFFF_FFFF) as u32);
        w32(mmio, REG_RDSAR_HI, (rx_ring_phys >> 32) as u32);
        w32(mmio, REG_TNPDS_LO, (tx_ring_phys & 0xFFFF_FFFF) as u32);
        w32(mmio, REG_TNPDS_HI, (tx_ring_phys >> 32) as u32);
        w32(mmio, REG_RCR, 0x0000_E70F); // Accept Broadcast/Multicast/Phys/All, MXDMA unlimited
        w32(mmio, REG_TCR, 0x0300_0700); // IFG standard, MXDMA unlimited
        fence(Ordering::SeqCst);
        w8(mmio, REG_CMD, 0x0C); // Enable TX + RX
        w8(mmio, REG_CFG9346, 0x00); // Lock config registers
    }

    let info = NicInfo {
        mac,
        vendor_id: dev.vendor_id,
        device_id: dev.device_id,
    };

    TX_PACKETS.store(0, Ordering::Relaxed);
    RX_PACKETS.store(0, Ordering::Relaxed);
    let mut g = Guard::acquire(&RTL8169);
    *g.inner_mut() = Some(Rtl8169State {
        mmio,
        info,
        rx_ring_phys,
        tx_ring_phys,
        rx_buf_frames,
        tx_buf_frames,
        rx_cur: 0,
        tx_cur: 0,
    });
    Some(info)
}

pub fn info() -> Option<NicInfo> {
    let mut g = Guard::acquire(&RTL8169);
    g.inner_mut().as_ref().map(|s| s.info)
}

pub fn send_frame(frame: &[u8]) -> Result<(), &'static str> {
    if frame.len() < 14 || frame.len() > 1514 {
        return Err("Invalid Ethernet frame size");
    }
    let mut g = Guard::acquire(&RTL8169);
    let st = g.inner_mut().as_mut().ok_or("RTL8169 NIC not initialized")?;

    let idx = st.tx_cur;
    let hhdm = vmm::hhdm_offset();
    let tx_ring = (st.tx_ring_phys + hhdm) as *mut RtlDesc;

    for _ in 0..500_000 {
        if (unsafe { read_volatile(tx_ring.add(idx)).opts1 } & DESC_OWN) == 0 {
            break;
        }
        core::hint::spin_loop();
    }

    let tx_buf_phys = st.tx_buf_frames[idx / 2] + ((idx % 2) * BUF_SIZE) as u64;
    let send_len = frame.len().max(60);
    unsafe {
        let dst = (tx_buf_phys + hhdm) as *mut u8;
        if send_len > frame.len() {
            write_bytes(dst.add(frame.len()), 0, send_len - frame.len());
        }
        copy_nonoverlapping(frame.as_ptr(), dst, frame.len());
        let eor = if idx == RING_LEN - 1 { DESC_EOR } else { 0 };
        write_volatile(
            tx_ring.add(idx),
            RtlDesc {
                opts1: DESC_OWN | eor | DESC_FS | DESC_LS | (send_len as u32),
                opts2: 0,
                addr_lo: (tx_buf_phys & 0xFFFF_FFFF) as u32,
                addr_hi: (tx_buf_phys >> 32) as u32,
            },
        );
        fence(Ordering::SeqCst);
        w8(st.mmio, REG_TPPOLL, 0x40); // Normal Priority Queue polling trigger
    }

    st.tx_cur = (idx + 1) % RING_LEN;
    TX_PACKETS.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

pub fn poll_recv(buf: &mut [u8]) -> Option<usize> {
    let mut g = Guard::acquire(&RTL8169);
    let st = g.inner_mut().as_mut()?;

    let idx = st.rx_cur;
    let hhdm = vmm::hhdm_offset();
    let rx_ring = (st.rx_ring_phys + hhdm) as *mut RtlDesc;
    fence(Ordering::Acquire);
    let desc = unsafe { read_volatile(rx_ring.add(idx)) };
    if (desc.opts1 & DESC_OWN) != 0 {
        return None;
    }

    let raw_len = (desc.opts1 & 0x3FFF) as usize;
    let rx_buf_phys = st.rx_buf_frames[idx / 2] + ((idx % 2) * BUF_SIZE) as u64;
    let payload_len = raw_len.saturating_sub(4);
    let out = if payload_len >= 14 && payload_len <= buf.len() && payload_len <= BUF_SIZE {
        unsafe {
            copy_nonoverlapping((rx_buf_phys + hhdm) as *const u8, buf.as_mut_ptr(), payload_len);
        }
        RX_PACKETS.fetch_add(1, Ordering::Relaxed);
        Some(payload_len)
    } else {
        None
    };

    let eor = if idx == RING_LEN - 1 { DESC_EOR } else { 0 };
    unsafe {
        write_volatile(
            rx_ring.add(idx),
            RtlDesc {
                opts1: DESC_OWN | eor | (BUF_SIZE as u32),
                opts2: 0,
                addr_lo: (rx_buf_phys & 0xFFFF_FFFF) as u32,
                addr_hi: (rx_buf_phys >> 32) as u32,
            },
        );
        w16(st.mmio, REG_ISR, 0xFFFF);
    }
    st.rx_cur = (idx + 1) % RING_LEN;
    out
}

pub fn stats() -> (u64, u64) {
    (
        TX_PACKETS.load(Ordering::Relaxed),
        RX_PACKETS.load(Ordering::Relaxed),
    )
}
