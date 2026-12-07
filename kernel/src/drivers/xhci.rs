//! PCIe USB 3.0 eXtensible Host Controller Interface (xHCI) driver (`class=0x0C, subclass=0x03, prog_if=0x30`).
//!
//! Performs full controller reset, DCBAA/Command Ring/Event Ring initialization,
//! `NO_OP` command completion self-test, Root Hub port reset & speed detection, and
//! USB device enumeration (`ENABLE_SLOT` + `ADDRESS_DEVICE` + `GET_DESCRIPTOR(DEVICE)`).

use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, Ordering};

use crate::arch::cpu;
use crate::drivers::pci;
use crate::mem::{pmm, vmm};

const XHCI_MMIO_VIRT: u64 = 0xFFFF_B008_0000_0000;
const XHCI_MMIO_PAGES: u64 = 8; // 32 KiB (Cap + Op + Ports + Runtime + Doorbells)

const TRB_NORMAL_SETUP: u32 = 2;
const TRB_DATA_STAGE: u32 = 3;
const TRB_STATUS_STAGE: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_NO_OP_CMD: u32 = 23;
const TRB_TRANSFER_EVENT: u32 = 32;
const TRB_CMD_COMPLETION: u32 = 33;

/// Enumerated USB device discovered on an xHCI Root Hub port.
#[derive(Clone, Copy)]
pub struct UsbDeviceInfo {
    pub port: u8,
    pub slot_id: u8,
    pub speed_id: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_usb: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
}

impl UsbDeviceInfo {
    /// Returns human-readable USB link speed name.
    pub const fn speed_name(&self) -> &'static str {
        match self.speed_id {
            1 => "Full (12 Mbps)",
            2 => "Low (1.5 Mbps)",
            3 => "High (480 Mbps)",
            4 => "Super (5 Gbps)",
            5 => "Super+ (10 Gbps)",
            _ => "Unknown",
        }
    }

    /// Returns human-readable USB device class summary.
    pub const fn class_label(&self) -> &'static str {
        match self.device_class {
            0x00 => "HID/Composite",
            0x02 => "CDC Comms",
            0x03 => "USB HID",
            0x08 => "Mass Storage",
            0x09 => "USB Hub",
            0x0E => "USB Video",
            0xE0 => "Wireless",
            _ => "USB Device",
        }
    }
}

/// Active xHCI host controller topology summary.
#[derive(Clone)]
pub struct XhciInfo {
    pub version_major: u8,
    pub version_minor: u8,
    pub max_slots: u8,
    pub max_ports: u8,
    pub context_size: u8,
    pub noop_ok: bool,
    pub devices: Vec<UsbDeviceInfo>,
}

#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct Trb {
    param: u64,
    status: u32,
    control: u32,
}

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct ErstEntry {
    base: u64,
    size: u32,
    rsvd: u32,
}

struct XhciLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<XhciInfo>>,
}

unsafe impl Sync for XhciLock {}

static XHCI: XhciLock = XhciLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a XhciLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a XhciLock) -> Self {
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
unsafe fn r8(addr: u64) -> u8 {
    unsafe { read_volatile(addr as *const u8) }
}
#[inline]
unsafe fn r16(addr: u64) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}
#[inline]
unsafe fn r32(addr: u64) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}
#[inline]
unsafe fn w32(addr: u64, val: u32) {
    unsafe { write_volatile(addr as *mut u32, val) }
}
#[inline]
unsafe fn w64(addr: u64, val: u64) {
    unsafe {
        write_volatile(addr as *mut u32, (val & 0xFFFF_FFFF) as u32);
        write_volatile((addr + 4) as *mut u32, (val >> 32) as u32);
    }
}

fn alloc_zero_frame() -> Option<u64> {
    let p = pmm::alloc_frame()?;
    unsafe {
        write_bytes((p + vmm::hhdm_offset()) as *mut u8, 0, 4096);
    }
    Some(p)
}

struct RingCtx {
    mmio: u64,
    dboff: u64,
    rt_ir0: u64,
    cmd_phys: u64,
    cmd_idx: usize,
    cmd_cycle: u32,
    ev_phys: u64,
    ev_idx: usize,
    ev_cycle: u32,
}

impl RingCtx {
    fn push_cmd(&mut self, param: u64, status: u32, trb_type: u32, extra_ctrl: u32) {
        let hhdm = vmm::hhdm_offset();
        let ring = (self.cmd_phys + hhdm) as *mut Trb;
        let ctrl = (trb_type << 10) | extra_ctrl | self.cmd_cycle;
        unsafe {
            write_volatile(
                ring.add(self.cmd_idx),
                Trb {
                    param,
                    status,
                    control: ctrl,
                },
            );
        }
        self.cmd_idx += 1;
        if self.cmd_idx >= 255 {
            unsafe {
                write_volatile(
                    ring.add(255),
                    Trb {
                        param: self.cmd_phys,
                        status: 0,
                        control: (TRB_LINK << 10) | (1 << 1) | self.cmd_cycle,
                    },
                );
            }
            self.cmd_idx = 0;
            self.cmd_cycle ^= 1;
        }
        fence(Ordering::SeqCst);
        unsafe {
            w32(self.mmio + self.dboff, 0);
        }
    }

    fn poll_event(&mut self, want_type: u32) -> Option<Trb> {
        let hhdm = vmm::hhdm_offset();
        let ring = (self.ev_phys + hhdm) as *const Trb;

        for _ in 0..4_000_000 {
            fence(Ordering::Acquire);
            let trb = unsafe { read_volatile(ring.add(self.ev_idx)) };
            if (trb.control & 1) == self.ev_cycle {
                self.ev_idx += 1;
                if self.ev_idx >= 256 {
                    self.ev_idx = 0;
                    self.ev_cycle ^= 1;
                }
                let erdp = self.ev_phys + (self.ev_idx as u64) * 16;
                unsafe {
                    w64(self.rt_ir0 + 0x18, erdp | (1 << 3)); // clear EHB
                }
                let ty = (trb.control >> 10) & 0x3F;
                if ty == want_type {
                    return Some(trb);
                }
            }
            core::hint::spin_loop();
        }
        None
    }

    fn wait_cmd_completion(&mut self) -> Option<(u8, u8)> {
        let ev = self.poll_event(TRB_CMD_COMPLETION)?;
        let cc = ((ev.status >> 24) & 0xFF) as u8;
        let slot_id = ((ev.control >> 24) & 0xFF) as u8;
        Some((cc, slot_id))
    }
}

fn enumerate_port_device(
    ctx: &mut RingCtx,
    dcbaa_phys: u64,
    ctx_size: usize,
    port_id: u8,
    speed_id: u8,
) -> Option<UsbDeviceInfo> {
    // 1. ENABLE_SLOT command
    ctx.push_cmd(0, 0, TRB_ENABLE_SLOT, 0);
    let (cc, slot_id) = ctx.wait_cmd_completion()?;
    if cc != 1 || slot_id == 0 {
        return None;
    }

    // 2. Allocate Output Device Context, Input Context, and EP0 Transfer Ring + DMA Descriptor buffer
    let dev_ctx_phys = alloc_zero_frame()?;
    let in_ctx_phys = alloc_zero_frame()?;
    let ep0_ring_phys = alloc_zero_frame()?;
    let desc_dma_phys = ep0_ring_phys + 2048;

    let hhdm = vmm::hhdm_offset();
    unsafe {
        let dcbaa = (dcbaa_phys + hhdm) as *mut u64;
        write_volatile(dcbaa.add(slot_id as usize), dev_ctx_phys);

        // Input Control Context (at +0): Add Slot (bit 0) + Add EP0 (bit 1)
        let icc = (in_ctx_phys + hhdm) as *mut u32;
        write_volatile(icc.add(1), 0x0000_0003);

        // Slot Context (at +1 * ctx_size)
        let slot_ctx = (in_ctx_phys + (ctx_size as u64) + hhdm) as *mut u32;
        let slot_dw0 = (1u32 << 27) | ((speed_id as u32) << 20);
        let slot_dw1 = (port_id as u32) << 16;
        write_volatile(slot_ctx.add(0), slot_dw0);
        write_volatile(slot_ctx.add(1), slot_dw1);

        // EP0 Context (at +2 * ctx_size)
        let max_pkt: u32 = match speed_id {
            1 | 2 => 8,
            3 => 64,
            _ => 512,
        };
        let ep0_ctx = (in_ctx_phys + (2 * ctx_size as u64) + hhdm) as *mut u32;
        let ep0_dw1 = (3u32 << 1) | (4u32 << 3) | (max_pkt << 16);
        let deq = ep0_ring_phys | 1; // DCS = 1
        write_volatile(ep0_ctx.add(1), ep0_dw1);
        write_volatile(ep0_ctx.add(2), (deq & 0xFFFF_FFFF) as u32);
        write_volatile(ep0_ctx.add(3), (deq >> 32) as u32);
        write_volatile(ep0_ctx.add(4), 8);
    }

    // 3. ADDRESS_DEVICE command
    ctx.push_cmd(
        in_ctx_phys,
        0,
        TRB_ADDRESS_DEVICE,
        (slot_id as u32) << 24,
    );
    let (addr_cc, _) = ctx.wait_cmd_completion()?;
    if addr_cc != 1 {
        return None;
    }

    // 4. Control Transfer: GET_DESCRIPTOR (Device, 18 bytes) on EP0
    // Setup packet: bmRequestType=0x80, bRequest=0x06, wValue=0x0100, wIndex=0x0000, wLength=18
    let setup_pkt: u64 = 0x80u64 | (0x06u64 << 8) | (0x0100u64 << 16) | (18u64 << 48);
    let ep0_ring = (ep0_ring_phys + hhdm) as *mut Trb;
    unsafe {
        // Setup Stage TRB (type=2, IDT=1 bit 6, TRT=3 IN Data bits 16..17, cycle=1)
        write_volatile(
            ep0_ring.add(0),
            Trb {
                param: setup_pkt,
                status: 8,
                control: (TRB_NORMAL_SETUP << 10) | (3 << 16) | (1 << 6) | 1,
            },
        );
        // Data Stage TRB (type=3, DIR=1 IN bit 16, cycle=1)
        write_volatile(
            ep0_ring.add(1),
            Trb {
                param: desc_dma_phys,
                status: 18,
                control: (TRB_DATA_STAGE << 10) | (1 << 16) | 1,
            },
        );
        // Status Stage TRB (type=4, DIR=0 OUT, IOC=1 bit 5, cycle=1)
        write_volatile(
            ep0_ring.add(2),
            Trb {
                param: 0,
                status: 0,
                control: (TRB_STATUS_STAGE << 10) | (1 << 5) | 1,
            },
        );
        fence(Ordering::SeqCst);
        // Ring Device Doorbell slot_id with DB Target = 1 (EP0)
        w32(ctx.mmio + ctx.dboff + (slot_id as u64) * 4, 1);
    }

    let xfer_ev = ctx.poll_event(TRB_TRANSFER_EVENT)?;
    let xfer_cc = ((xfer_ev.status >> 24) & 0xFF) as u8;
    if xfer_cc != 1 && xfer_cc != 13 {
        // 1 = Success, 13 = Short Packet (valid for 8-byte / 18-byte descriptor reads)
        return None;
    }

    let desc = unsafe { core::slice::from_raw_parts((desc_dma_phys + hhdm) as *const u8, 18) };
    if desc[0] < 18 || desc[1] != 1 {
        return None;
    }

    let bcd_usb = u16::from_le_bytes([desc[2], desc[3]]);
    let device_class = desc[4];
    let device_subclass = desc[5];
    let device_protocol = desc[6];
    let vendor_id = u16::from_le_bytes([desc[8], desc[9]]);
    let product_id = u16::from_le_bytes([desc[10], desc[11]]);

    Some(UsbDeviceInfo {
        port: port_id,
        slot_id,
        speed_id,
        vendor_id,
        product_id,
        bcd_usb,
        device_class,
        device_subclass,
        device_protocol,
    })
}

/// Probes the PCI bus for an xHCI USB 3.0 controller (`0x0C:0x03:0x30`), initializes rings, and enumerates ports.
pub fn init() -> Option<XhciInfo> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.class_code == 0x0C && d.subclass == 0x03 && d.prog_if == 0x30)?;

    let bar0_phys = pci::read_bar64(dev.bus, dev.device, dev.function, 0) & !0xFFF;
    if bar0_phys == 0 {
        return None;
    }

    pci::enable_mem_and_bus_master(dev.bus, dev.device, dev.function);

    let flags = vmm::PRESENT | vmm::WRITABLE | vmm::CACHE_DISABLE | vmm::WRITE_THROUGH;
    for p in 0..XHCI_MMIO_PAGES {
        let virt = XHCI_MMIO_VIRT + p * 4096;
        if vmm::translate(virt).is_none() {
            vmm::map_page(virt, bar0_phys + p * 4096, flags).ok()?;
        }
    }

    let mmio = XHCI_MMIO_VIRT;
    let cap_len = unsafe { r8(mmio) } as u64;
    let hci_ver = unsafe { r16(mmio + 0x02) };
    let version_major = ((hci_ver >> 8) & 0xFF) as u8;
    let version_minor = (hci_ver & 0xFF) as u8;
    let hcsparams1 = unsafe { r32(mmio + 0x04) };
    let hcsparams2 = unsafe { r32(mmio + 0x08) };
    let hccparams1 = unsafe { r32(mmio + 0x10) };
    let dboff = (unsafe { r32(mmio + 0x14) } & !0x3) as u64;
    let rtsoff = (unsafe { r32(mmio + 0x18) } & !0x1F) as u64;

    let max_slots = ((hcsparams1 & 0xFF) as usize).clamp(1, 32);
    let max_ports = ((hcsparams1 >> 24) & 0xFF) as usize;
    let ctx_size = if (hccparams1 & (1 << 2)) != 0 { 64 } else { 32 };
    let op_base = mmio + cap_len;

    // 1. Wait for CNR == 0, halt controller, reset controller
    for _ in 0..2_000_000 {
        if (unsafe { r32(op_base + 0x04) } & (1 << 11)) == 0 {
            break;
        }
        core::hint::spin_loop();
    }
    let cmd = unsafe { r32(op_base) };
    unsafe {
        w32(op_base, cmd & !1);
    }
    for _ in 0..2_000_000 {
        if (unsafe { r32(op_base + 0x04) } & 1) != 0 {
            break;
        }
        core::hint::spin_loop();
    }
    unsafe {
        w32(op_base, 1 << 1); // HCRST
    }
    let mut reset_ok = false;
    for _ in 0..5_000_000 {
        let c = unsafe { r32(op_base) };
        let s = unsafe { r32(op_base + 0x04) };
        if (c & (1 << 1)) == 0 && (s & (1 << 11)) == 0 {
            reset_ok = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !reset_ok {
        return None;
    }

    // 2. Allocate DCBAA, Command Ring, Event Ring, and ERST
    let dcbaa_phys = alloc_zero_frame()?;
    let cmd_phys = alloc_zero_frame()?;
    let ev_phys = alloc_zero_frame()?;
    let erst_phys = alloc_zero_frame()?;
    let hhdm = vmm::hhdm_offset();

    // Handle optional scratchpad buffers if hardware requests them
    let max_sp_lo = (hcsparams2 >> 27) & 0x1F;
    let max_sp_hi = (hcsparams2 >> 21) & 0x1F;
    let max_sp = ((max_sp_hi << 5) | max_sp_lo) as usize;
    if max_sp > 0 && max_sp <= 16 {
        if let Some(sp_arr_phys) = alloc_zero_frame() {
            let sp_arr = (sp_arr_phys + hhdm) as *mut u64;
            for i in 0..max_sp {
                if let Some(buf) = alloc_zero_frame() {
                    unsafe {
                        write_volatile(sp_arr.add(i), buf);
                    }
                }
            }
            unsafe {
                write_volatile((dcbaa_phys + hhdm) as *mut u64, sp_arr_phys);
            }
        }
    }

    // Populate ERST entry 0
    unsafe {
        write_volatile(
            (erst_phys + hhdm) as *mut ErstEntry,
            ErstEntry {
                base: ev_phys,
                size: 256,
                rsvd: 0,
            },
        );
    }

    let rt_ir0 = mmio + rtsoff + 0x20;
    unsafe {
        w32(op_base + 0x38, max_slots as u32); // CONFIG
        w64(op_base + 0x30, dcbaa_phys); // DCBAAP
        w64(op_base + 0x18, cmd_phys | 1); // CRCR (RCS=1)
        w32(rt_ir0 + 0x08, 1); // ERSTSZ = 1
        w64(rt_ir0 + 0x18, ev_phys); // ERDP
        w64(rt_ir0 + 0x10, erst_phys); // ERSTBA
        fence(Ordering::SeqCst);
        w32(op_base, 1); // USBCMD.RS = 1
    }

    let mut running = false;
    for _ in 0..2_000_000 {
        if (unsafe { r32(op_base + 0x04) } & 1) == 0 {
            running = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !running {
        return None;
    }

    let mut ctx = RingCtx {
        mmio,
        dboff,
        rt_ir0,
        cmd_phys,
        cmd_idx: 0,
        cmd_cycle: 1,
        ev_phys,
        ev_idx: 0,
        ev_cycle: 1,
    };

    // 3. NO_OP Command Ring + Event Ring live verification
    ctx.push_cmd(0, 0, TRB_NO_OP_CMD, 0);
    let noop_ok = matches!(ctx.wait_cmd_completion(), Some((1, _)));

    // 4. Enumerate connected Root Hub USB ports
    let mut devices = Vec::new();
    for port in 1..=(max_ports.min(16) as u8) {
        let portsc_addr = op_base + 0x400 + ((port as u64) - 1) * 0x10;
        let portsc = unsafe { r32(portsc_addr) };
        if (portsc & 1) == 0 {
            continue;
        }
        // Reset port if not yet enabled (PED bit 1)
        if (portsc & (1 << 1)) == 0 {
            let preserve = portsc & 0x0E00_C3E0;
            unsafe {
                w32(portsc_addr, preserve | (1 << 4)); // PR = 1
            }
            for _ in 0..3_000_000 {
                let p = unsafe { r32(portsc_addr) };
                if (p & (1 << 4)) == 0 && (p & (1 << 1)) != 0 {
                    break;
                }
                core::hint::spin_loop();
            }
        }
        let p_after = unsafe { r32(portsc_addr) };
        // Clear port change status bits (CSC/PEC/PRC)
        unsafe {
            w32(portsc_addr, (p_after & 0x0E00_C3E0) | 0x00FE_0000);
        }
        let speed_id = ((p_after >> 10) & 0xF) as u8;
        if (p_after & (1 << 1)) != 0 {
            if let Some(usb_dev) = enumerate_port_device(&mut ctx, dcbaa_phys, ctx_size, port, speed_id) {
                devices.push(usb_dev);
            }
        }
    }

    let info = XhciInfo {
        version_major,
        version_minor,
        max_slots: max_slots as u8,
        max_ports: max_ports as u8,
        context_size: ctx_size as u8,
        noop_ok,
        devices,
    };

    let _g = Guard::acquire(&XHCI);
    unsafe {
        *XHCI.inner.get() = Some(info.clone());
    }
    Some(info)
}

/// Returns a snapshot of the initialized xHCI host controller and enumerated USB devices.
pub fn info() -> Option<XhciInfo> {
    let _g = Guard::acquire(&XHCI);
    unsafe { (*XHCI.inner.get()).clone() }
}
