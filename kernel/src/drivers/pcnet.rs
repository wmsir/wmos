//! AMD PCnet-PCI II (`Am79C970A` / `Am79C973`, PCI `0x1022:0x2000` / `0x2001`) Ethernet driver.
//!
//! Uses 32-bit DWIO mode (`SWSTYLE = 2`, `SSIZE32 = 1`) for out-of-the-box networking on VMware
//! `vlance` VMs, VirtualBox PCnet adapters, and QEMU `-device pcnet`.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

use crate::arch::cpu;
use crate::arch::io::{inb, inl, inw, io_wait, outl};
use crate::drivers::e1000::NicInfo;
use crate::drivers::pci;
use crate::mem::{pmm, vmm};

const PCNET_VENDOR_AMD: u16 = 0x1022;
const PCNET_DEV_79C970A: u16 = 0x2000;
const PCNET_DEV_79C973: u16 = 0x2001;

const DWIO_RDP: u16 = 0x10;
const DWIO_RAP: u16 = 0x14;
const DWIO_RESET: u16 = 0x18;
const DWIO_BDP: u16 = 0x1C;

const CSR0_INIT: u32 = 0x0001;
const CSR0_STRT: u32 = 0x0002;
const CSR0_TDMD: u32 = 0x0008;
const CSR0_IDON: u32 = 0x0100;

const CSR4_APAD_XMT: u32 = 1 << 11;
const CSR4_MFCOM: u32 = 1 << 12;

const BCR2_ASEL: u32 = 0x0002;
const BCR20_SWSTYLE_PCNET_PCI_32: u32 = 0x0102;

const RING_LOG2: u8 = 4;
const RING_LEN: usize = 1 << (RING_LOG2 as usize); // 16 descriptors
const BUF_SIZE: usize = 2048;
const MIN_TX_LEN: usize = 60;
const DMA_LIMIT_32BIT: u64 = 0x1_0000_0000;

const INIT_BLOCK_OFFSET: usize = 0x000;
const RX_RING_OFFSET: usize = 0x100;
const TX_RING_OFFSET: usize = 0x200;

const DESC_OWN: u32 = 0x8000_0000;
const DESC_ERR: u32 = 0x4000_0000;
const DESC_STP: u32 = 0x0200_0000;
const DESC_ENP: u32 = 0x0100_0000;
const DESC_ONES: u32 = 0x0000_F000;

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct PcnetInitBlock32 {
    mode: u16,
    rlen: u8,
    tlen: u8,
    padr: [u8; 6],
    res: u16,
    ladrf: [u8; 8],
    rdra: u32,
    tdra: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PcnetRxDesc32 {
    addr: u32,
    flags: u32,
    msg_len: u32,
    reserved: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PcnetTxDesc32 {
    addr: u32,
    flags: u32,
    misc: u32,
    reserved: u32,
}

struct PcnetState {
    io_base: u16,
    info: NicInfo,
    rx_ring_phys: u64,
    tx_ring_phys: u64,
    rx_buf_frames: [u64; 8],
    tx_buf_frames: [u64; 8],
    rx_cur: usize,
    tx_cur: usize,
}

struct PcnetLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<PcnetState>>,
}

unsafe impl Sync for PcnetLock {}

static PCNET: PcnetLock = PcnetLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};
static TX_PACKETS: AtomicU64 = AtomicU64::new(0);
static RX_PACKETS: AtomicU64 = AtomicU64::new(0);

struct Guard<'a> {
    lock: &'a PcnetLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a PcnetLock) -> Self {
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
    fn inner_mut(&mut self) -> &mut Option<PcnetState> {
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
const fn encode_bcnt(len: usize) -> u32 {
    ((-(len as i32)) as u32) & 0x0FFF
}

#[inline]
const fn rx_arm_flags(buf_size: usize) -> u32 {
    DESC_OWN | DESC_ONES | encode_bcnt(buf_size)
}

#[inline]
const fn tx_arm_flags(tx_len: usize) -> u32 {
    DESC_OWN | DESC_STP | DESC_ENP | DESC_ONES | encode_bcnt(tx_len)
}

#[inline]
unsafe fn read_csr(io_base: u16, reg: u32) -> u32 {
    unsafe {
        outl(io_base + DWIO_RAP, reg);
        inl(io_base + DWIO_RDP)
    }
}

#[inline]
unsafe fn write_csr(io_base: u16, reg: u32, val: u32) {
    unsafe {
        outl(io_base + DWIO_RAP, reg);
        outl(io_base + DWIO_RDP, val);
    }
}

#[inline]
unsafe fn read_bcr(io_base: u16, reg: u32) -> u32 {
    unsafe {
        outl(io_base + DWIO_RAP, reg);
        inl(io_base + DWIO_BDP)
    }
}

#[inline]
unsafe fn write_bcr(io_base: u16, reg: u32, val: u32) {
    unsafe {
        outl(io_base + DWIO_RAP, reg);
        outl(io_base + DWIO_BDP, val);
    }
}

fn free_frames(frames: &[u64]) {
    for &phys in frames {
        if phys != 0 {
            pmm::free_frame(phys);
        }
    }
}

fn alloc_dma32_frame() -> Option<u64> {
    let phys = pmm::alloc_contiguous_frames(1)?;
    if phys >= DMA_LIMIT_32BIT {
        pmm::free_frame(phys);
        return None;
    }
    Some(phys)
}

/// Probes PCI for an AMD PCnet-PCI II (`0x1022:0x2000` / `0x2001`) NIC, configures 32-bit DWIO
/// (`SWSTYLE = 2`), initializes 16-entry RX/TX DMA rings below 4 GiB, and returns [`NicInfo`].
pub fn init() -> Option<NicInfo> {
    let dev = pci::devices().into_iter().find(|d| {
        d.vendor_id == PCNET_VENDOR_AMD
            && d.class_code == 0x02
            && d.subclass == 0x00
            && (d.device_id == PCNET_DEV_79C970A || d.device_id == PCNET_DEV_79C973)
    })?;

    let bar0 = pci::read_u32(dev.bus, dev.device, dev.function, 0x10);
    if (bar0 & 1) == 0 {
        return None;
    }
    let io_base = (bar0 & !0x3) as u16;
    if io_base == 0 {
        return None;
    }

    pci::enable_io_and_bus_master(dev.bus, dev.device, dev.function);

    let meta_phys = alloc_dma32_frame()?;
    let mut rx_buf_frames = [0u64; 8];
    for slot in &mut rx_buf_frames {
        match alloc_dma32_frame() {
            Some(p) => *slot = p,
            None => {
                free_frames(&rx_buf_frames);
                pmm::free_frame(meta_phys);
                return None;
            }
        }
    }
    let mut tx_buf_frames = [0u64; 8];
    for slot in &mut tx_buf_frames {
        match alloc_dma32_frame() {
            Some(p) => *slot = p,
            None => {
                free_frames(&tx_buf_frames);
                free_frames(&rx_buf_frames);
                pmm::free_frame(meta_phys);
                return None;
            }
        }
    }

    let rx_ring_phys = meta_phys + RX_RING_OFFSET as u64;
    let tx_ring_phys = meta_phys + TX_RING_OFFSET as u64;
    let hhdm = vmm::hhdm_offset();

    let mut mac = [0u8; 6];
    unsafe {
        // Software reset works whether the controller boots in 32-bit DWIO or 16-bit WIO mode.
        let _ = inl(io_base + DWIO_RESET);
        let _ = inw(io_base + DWIO_RAP);
        for _ in 0..16 {
            io_wait();
        }
        // Read permanent station MAC from APROM after reset settles.
        for (i, slot) in mac.iter_mut().enumerate() {
            *slot = inb(io_base + i as u16);
        }
        // Switch controller into 32-bit DWIO mode and select PCnet-PCI II software style 2.
        outl(io_base + DWIO_RDP, 0);
        write_bcr(io_base, 20, BCR20_SWSTYLE_PCNET_PCI_32);
        let bcr2 = read_bcr(io_base, 2);
        write_bcr(io_base, 2, bcr2 | BCR2_ASEL);

        write_bytes((meta_phys + hhdm) as *mut u8, 0, 4096);
        for &p in &rx_buf_frames {
            write_bytes((p + hhdm) as *mut u8, 0, 4096);
        }
        for &p in &tx_buf_frames {
            write_bytes((p + hhdm) as *mut u8, 0, 4096);
        }

        let rx_ring = (rx_ring_phys + hhdm) as *mut PcnetRxDesc32;
        for i in 0..RING_LEN {
            let buf_phys = rx_buf_frames[i / 2] + ((i % 2) * BUF_SIZE) as u64;
            write_volatile(
                rx_ring.add(i),
                PcnetRxDesc32 {
                    addr: buf_phys as u32,
                    flags: rx_arm_flags(BUF_SIZE),
                    msg_len: 0,
                    reserved: 0,
                },
            );
        }

        let tx_ring = (tx_ring_phys + hhdm) as *mut PcnetTxDesc32;
        for i in 0..RING_LEN {
            let buf_phys = tx_buf_frames[i / 2] + ((i % 2) * BUF_SIZE) as u64;
            write_volatile(
                tx_ring.add(i),
                PcnetTxDesc32 {
                    addr: buf_phys as u32,
                    flags: 0,
                    misc: 0,
                    reserved: 0,
                },
            );
        }

        let init_block = (meta_phys + INIT_BLOCK_OFFSET as u64 + hhdm) as *mut PcnetInitBlock32;
        write_volatile(
            init_block,
            PcnetInitBlock32 {
                mode: 0,
                rlen: RING_LOG2 << 4,
                tlen: RING_LOG2 << 4,
                padr: mac,
                res: 0,
                ladrf: [0xFF; 8],
                rdra: rx_ring_phys as u32,
                tdra: tx_ring_phys as u32,
            },
        );

        fence(Ordering::Release);

        write_csr(io_base, 1, (meta_phys & 0xFFFF) as u32);
        write_csr(io_base, 2, ((meta_phys >> 16) & 0xFFFF) as u32);
        let csr4 = read_csr(io_base, 4);
        write_csr(io_base, 4, csr4 | CSR4_APAD_XMT | CSR4_MFCOM);
        write_csr(io_base, 0, CSR0_INIT);
    }

    let mut idon_ok = false;
    for _ in 0..500_000 {
        if (unsafe { read_csr(io_base, 0) } & CSR0_IDON) != 0 {
            idon_ok = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !idon_ok {
        free_frames(&tx_buf_frames);
        free_frames(&rx_buf_frames);
        pmm::free_frame(meta_phys);
        return None;
    }

    unsafe {
        // Clear IDON (RW1C) and start TX/RX with interrupts masked (IENA = 0).
        write_csr(io_base, 0, CSR0_IDON | CSR0_STRT);
    }

    let info = NicInfo {
        mac,
        vendor_id: dev.vendor_id,
        device_id: dev.device_id,
    };

    TX_PACKETS.store(0, Ordering::Release);
    RX_PACKETS.store(0, Ordering::Release);
    let mut g = Guard::acquire(&PCNET);
    *g.inner_mut() = Some(PcnetState {
        io_base,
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

/// Returns [`NicInfo`] if the AMD PCnet-PCI II NIC is active.
pub fn info() -> Option<NicInfo> {
    let mut g = Guard::acquire(&PCNET);
    g.inner_mut().as_ref().map(|s| s.info)
}

/// Transmits a raw Ethernet frame (`14..=1514` bytes) over the PCnet32 TX ring.
pub fn send_frame(frame: &[u8]) -> Result<(), &'static str> {
    if frame.len() < 14 || frame.len() > 1514 {
        return Err("Invalid Ethernet frame length");
    }

    let mut g = Guard::acquire(&PCNET);
    let st = g.inner_mut().as_mut().ok_or("No PCnet32 NIC active")?;

    let hhdm = vmm::hhdm_offset();
    let idx = st.tx_cur;
    let tx_ring = (st.tx_ring_phys + hhdm) as *mut PcnetTxDesc32;

    let mut ready = false;
    for _ in 0..100_000 {
        let desc = unsafe { read_volatile(tx_ring.add(idx)) };
        if (desc.flags & DESC_OWN) == 0 {
            ready = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !ready {
        return Err("PCnet32 TX ring full");
    }

    let tx_len = frame.len().max(MIN_TX_LEN);
    let buf_phys = st.tx_buf_frames[idx / 2] + ((idx % 2) * BUF_SIZE) as u64;
    let buf_virt = (buf_phys + hhdm) as *mut u8;

    unsafe {
        if tx_len > frame.len() {
            write_bytes(buf_virt.add(frame.len()), 0, tx_len - frame.len());
        }
        copy_nonoverlapping(frame.as_ptr(), buf_virt, frame.len());
        let slot = tx_ring.add(idx);
        write_volatile(
            slot,
            PcnetTxDesc32 {
                addr: buf_phys as u32,
                flags: 0,
                misc: 0,
                reserved: 0,
            },
        );
        fence(Ordering::Release);
        write_volatile(&mut (*slot).flags, tx_arm_flags(tx_len));
        fence(Ordering::Release);
        write_csr(st.io_base, 0, CSR0_TDMD);
    }

    st.tx_cur = (idx + 1) % RING_LEN;
    TX_PACKETS.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Polls the PCnet32 RX ring for a received Ethernet frame, stripping the 4-byte FCS into `buf`.
pub fn poll_recv(buf: &mut [u8]) -> Option<usize> {
    let mut g = Guard::acquire(&PCNET);
    let st = g.inner_mut().as_mut()?;

    let hhdm = vmm::hhdm_offset();
    let idx = st.rx_cur;
    let rx_ring = (st.rx_ring_phys + hhdm) as *mut PcnetRxDesc32;

    fence(Ordering::Acquire);
    let desc = unsafe { read_volatile(rx_ring.add(idx)) };
    if (desc.flags & DESC_OWN) != 0 {
        return None;
    }

    let mcnt = (desc.msg_len & 0x0FFF) as usize;
    let out = if (desc.flags & DESC_ERR) == 0 && mcnt >= 18 && mcnt <= BUF_SIZE {
        let payload_len = mcnt.saturating_sub(4).min(buf.len());
        let buf_phys = st.rx_buf_frames[idx / 2] + ((idx % 2) * BUF_SIZE) as u64;
        let buf_virt = (buf_phys + hhdm) as *const u8;
        unsafe {
            copy_nonoverlapping(buf_virt, buf.as_mut_ptr(), payload_len);
        }
        RX_PACKETS.fetch_add(1, Ordering::Relaxed);
        Some(payload_len)
    } else {
        None
    };

    unsafe {
        let slot = rx_ring.add(idx);
        write_volatile(&mut (*slot).msg_len, 0);
        write_volatile(&mut (*slot).reserved, 0);
        fence(Ordering::Release);
        write_volatile(&mut (*slot).flags, rx_arm_flags(BUF_SIZE));
    }

    st.rx_cur = (idx + 1) % RING_LEN;
    out
}

/// Returns `(tx_packets, rx_packets)` counters since PCnet32 initialization.
#[inline]
pub fn stats() -> (u64, u64) {
    (
        TX_PACKETS.load(Ordering::Relaxed),
        RX_PACKETS.load(Ordering::Relaxed),
    )
}

/// Verifies `SWSTYLE = 2` descriptor sizes, initialization block size, and two's-complement `bcnt` flags.
pub fn pcnet_layout_selftest() -> bool {
    let sizes_ok = size_of::<PcnetInitBlock32>() == 28
        && size_of::<PcnetRxDesc32>() == 16
        && size_of::<PcnetTxDesc32>() == 16;
    let rx_flags = rx_arm_flags(BUF_SIZE);
    let tx_flags_60 = tx_arm_flags(MIN_TX_LEN);
    let rx_ok = rx_flags == 0x8000_F800;
    let tx_bcnt_60 = tx_flags_60 & 0x0FFF;
    let tx_ok = (tx_flags_60 & (DESC_OWN | DESC_STP | DESC_ENP | DESC_ONES))
        == (DESC_OWN | DESC_STP | DESC_ENP | DESC_ONES)
        && tx_bcnt_60 == (((-(60i32)) as u32) & 0x0FFF);
    let ring_fits = TX_RING_OFFSET + RING_LEN * size_of::<PcnetTxDesc32>() <= 4096
        && RX_RING_OFFSET >= INIT_BLOCK_OFFSET + size_of::<PcnetInitBlock32>();
    sizes_ok && rx_ok && tx_ok && ring_fits
}
