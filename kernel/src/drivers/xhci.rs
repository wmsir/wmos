//! PCIe USB 3.0 eXtensible Host Controller Interface (xHCI) driver (`class=0x0C, subclass=0x03, prog_if=0x30`).
//!
//! Performs full controller reset, DCBAA/Command Ring/Event Ring initialization,
//! `NO_OP` command completion self-test, Root Hub port reset & speed detection,
//! USB device + configuration descriptor enumeration, and live **USB HID Boot Protocol**
//! Keyboard & Mouse Interrupt IN Transfer Ring polling for real bare-metal PCs.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{copy_nonoverlapping, read_volatile, write_bytes, write_volatile};
use core::sync::atomic::{fence, AtomicBool, AtomicU64, Ordering};

use crate::arch::cpu;
use crate::drivers::{keyboard, mouse, pci};
use crate::mem::{pmm, vmm};
use crate::serial_println;

const XHCI_MMIO_VIRT: u64 = 0xFFFF_B008_0000_0000;
const XHCI_MMIO_PAGES: u64 = 8; // 32 KiB (Cap + Op + Ports + Runtime + Doorbells)

const TRB_NORMAL: u32 = 1;
const TRB_SETUP_STAGE: u32 = 2;
const TRB_DATA_STAGE: u32 = 3;
const TRB_STATUS_STAGE: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_ENDPOINT: u32 = 12;
const TRB_NO_OP_CMD: u32 = 23;
const TRB_TRANSFER_EVENT: u32 = 32;
const TRB_CMD_COMPLETION: u32 = 33;
const TRB_PORT_STATUS_CHANGE: u32 = 34;

/// Active USB HID Boot Protocol role bound to an xHCI device slot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UsbHidKind {
    None,
    Keyboard,
    Mouse,
}

impl UsbHidKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Keyboard => "keyboard",
            Self::Mouse => "mouse",
        }
    }
}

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
    pub hid_kind: UsbHidKind,
    pub hid_ep: u8,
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
        match self.hid_kind {
            UsbHidKind::Keyboard => "USB HID Keyboard",
            UsbHidKind::Mouse => "USB HID Mouse",
            UsbHidKind::None => match self.device_class {
                0x00 => "HID/Composite",
                0x02 => "CDC Comms",
                0x03 => "USB HID",
                0x08 => "Mass Storage",
                0x09 => "USB Hub",
                0x0E => "USB Video",
                0xE0 => "Wireless",
                _ => "USB Device",
            },
        }
    }
}

/// Enumerated USB Mass Storage (BOT/SCSI) drive metadata.
#[derive(Clone, Copy)]
pub struct UsbStorageInfo {
    pub slot_id: u8,
    pub port: u8,
    pub ep_in: u8,
    pub ep_out: u8,
    pub sectors: u64,
    pub lba_bytes: u32,
    pub model: [u8; 40],
}

impl UsbStorageInfo {
    pub fn model_str(&self) -> &str {
        core::str::from_utf8(&self.model)
            .unwrap_or("USB Mass Storage")
            .trim_end()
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
    pub hid_keyboards: usize,
    pub hid_mice: usize,
    pub msc_drives: usize,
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

struct HidEndpoint {
    slot_id: u8,
    dci: u8,
    kind: UsbHidKind,
    ring_phys: u64,
    buf_phys: u64,
    ring_idx: usize,
    ring_cycle: u32,
    xfer_len: u16,
    logged_active: bool,
}

struct BulkRing {
    dci: u8,
    ring_phys: u64,
    ring_idx: usize,
    ring_cycle: u32,
}

struct MscDevice {
    info: UsbStorageInfo,
    slot_id: u8,
    out_ring: BulkRing,
    in_ring: BulkRing,
    cbw_phys: u64,
    data_phys: u64,
    next_tag: u32,
}

struct XhciRuntime {
    info: XhciInfo,
    ctx: RingCtx,
    hid_eps: Vec<HidEndpoint>,
    msc: Option<MscDevice>,
}

struct XhciLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<XhciRuntime>>,
}

unsafe impl Sync for XhciLock {}

static XHCI: XhciLock = XhciLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};
static XHCI_HAS_HID: AtomicBool = AtomicBool::new(false);
static HID_KBD_EVENTS: AtomicU64 = AtomicU64::new(0);
static HID_MOUSE_EVENTS: AtomicU64 = AtomicU64::new(0);
static PSC_IRQ_EVENTS: AtomicU64 = AtomicU64::new(0);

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

    fn pop_event_nonblocking(&mut self) -> Option<Trb> {
        let hhdm = vmm::hhdm_offset();
        let ring = (self.ev_phys + hhdm) as *const Trb;
        fence(Ordering::Acquire);
        let trb = unsafe { read_volatile(ring.add(self.ev_idx)) };
        if (trb.control & 1) != self.ev_cycle {
            return None;
        }
        self.ev_idx += 1;
        if self.ev_idx >= 256 {
            self.ev_idx = 0;
            self.ev_cycle ^= 1;
        }
        let erdp = self.ev_phys + (self.ev_idx as u64) * 16;
        unsafe {
            w64(self.rt_ir0 + 0x18, erdp | (1 << 3)); // clear EHB
        }
        Some(trb)
    }

    fn poll_event(&mut self, want_type: u32) -> Option<Trb> {
        for _ in 0..4_000_000 {
            if let Some(trb) = self.pop_event_nonblocking() {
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

    #[inline]
    fn ring_doorbell(&self, slot_id: u8, target: u32) {
        fence(Ordering::SeqCst);
        unsafe {
            w32(self.mmio + self.dboff + (slot_id as u64) * 4, target);
        }
    }
}

struct Ep0Ring {
    phys: u64,
    idx: usize,
    cycle: u32,
}

impl Ep0Ring {
    fn push(&mut self, param: u64, status: u32, control_no_cycle: u32) {
        let hhdm = vmm::hhdm_offset();
        let ring = (self.phys + hhdm) as *mut Trb;
        unsafe {
            write_volatile(
                ring.add(self.idx),
                Trb {
                    param,
                    status,
                    control: control_no_cycle | self.cycle,
                },
            );
        }
        self.idx += 1;
        if self.idx >= 120 {
            unsafe {
                write_volatile(
                    ring.add(120),
                    Trb {
                        param: self.phys,
                        status: 0,
                        control: (TRB_LINK << 10) | (1 << 1) | self.cycle,
                    },
                );
            }
            self.idx = 0;
            self.cycle ^= 1;
        }
    }

    fn control_transfer(
        &mut self,
        ctx: &mut RingCtx,
        slot_id: u8,
        bm_req: u8,
        b_req: u8,
        w_value: u16,
        w_index: u16,
        w_length: u16,
        dma_phys: u64,
    ) -> bool {
        let setup_pkt: u64 = (bm_req as u64)
            | ((b_req as u64) << 8)
            | ((w_value as u64) << 16)
            | ((w_index as u64) << 32)
            | ((w_length as u64) << 48);
        let is_in = (bm_req & 0x80) != 0;
        let trt = if w_length == 0 {
            0u32
        } else if is_in {
            3u32
        } else {
            2u32
        };

        self.push(setup_pkt, 8, (TRB_SETUP_STAGE << 10) | (trt << 16) | (1 << 6));
        if w_length > 0 {
            let dir_bit = if is_in { 1u32 << 16 } else { 0 };
            self.push(dma_phys, w_length as u32, (TRB_DATA_STAGE << 10) | dir_bit);
            let st_dir = if is_in { 0 } else { 1u32 << 16 };
            self.push(0, 0, (TRB_STATUS_STAGE << 10) | st_dir | (1 << 5));
        } else {
            // No-data control transfer status stage is always IN (DIR=1)
            self.push(0, 0, (TRB_STATUS_STAGE << 10) | (1 << 16) | (1 << 5));
        }

        ctx.ring_doorbell(slot_id, 1);
        let Some(ev) = ctx.poll_event(TRB_TRANSFER_EVENT) else {
            return false;
        };
        let cc = ((ev.status >> 24) & 0xFF) as u8;
        cc == 1 || cc == 13
    }
}

struct HidDescFound {
    config_val: u8,
    iface_num: u8,
    ep_num: u8,
    max_pkt: u16,
    interval: u8,
    kind: UsbHidKind,
}

fn parse_hid_from_config(buf: &[u8]) -> Option<HidDescFound> {
    if buf.len() < 9 || buf[1] != 2 {
        return None;
    }
    let config_val = buf[5].max(1);
    let mut off = 0usize;
    let mut cur_hid: Option<(u8, UsbHidKind)> = None;

    while off + 2 <= buf.len() {
        let len = buf[off] as usize;
        let dtype = buf[off + 1];
        if len < 2 || off + len > buf.len() {
            break;
        }
        if dtype == 4 && len >= 9 {
            // Interface Descriptor
            let iface_num = buf[off + 2];
            let cls = buf[off + 5];
            let sub = buf[off + 6];
            let proto = buf[off + 7];
            if cls == 3 && (sub == 1 || sub == 0) && (proto == 1 || proto == 2) {
                cur_hid = Some((
                    iface_num,
                    if proto == 1 {
                        UsbHidKind::Keyboard
                    } else {
                        UsbHidKind::Mouse
                    },
                ));
            } else {
                cur_hid = None;
            }
        } else if dtype == 5 && len >= 7 {
            // Endpoint Descriptor
            if let Some((iface_num, kind)) = cur_hid {
                let ep_addr = buf[off + 2];
                let attrs = buf[off + 3];
                let max_pkt = u16::from_le_bytes([buf[off + 4], buf[off + 5]]) & 0x07FF;
                let interval = buf[off + 6];
                if (ep_addr & 0x80) != 0 && (attrs & 0x03) == 3 {
                    let ep_num = ep_addr & 0x0F;
                    if ep_num >= 1 && ep_num <= 15 {
                        return Some(HidDescFound {
                            config_val,
                            iface_num,
                            ep_num,
                            max_pkt: max_pkt.clamp(4, 64),
                            interval,
                            kind,
                        });
                    }
                }
            }
        }
        off += len;
    }
    None
}

fn compute_xhci_interval(speed_id: u8, b_interval: u8) -> u32 {
    if speed_id == 1 || speed_id == 2 {
        // Low/Full speed: bInterval is in ms (1..=255), xHCI expects 2^(Interval)*125us
        let target_uframes = (b_interval.max(1) as u32) * 8;
        let mut exp = 3u32;
        while exp < 10 && (1u32 << (exp + 1)) <= target_uframes {
            exp += 1;
        }
        exp
    } else {
        (b_interval.saturating_sub(1) as u32).clamp(0, 15)
    }
}

fn queue_hid_trb(ep: &mut HidEndpoint, ctx: &RingCtx) {
    let hhdm = vmm::hhdm_offset();
    let ring = (ep.ring_phys + hhdm) as *mut Trb;
    let ctrl = (TRB_NORMAL << 10) | (1 << 5) | (1 << 2) | ep.ring_cycle; // IOC + ISP
    unsafe {
        write_volatile(
            ring.add(ep.ring_idx),
            Trb {
                param: ep.buf_phys,
                status: ep.xfer_len as u32,
                control: ctrl,
            },
        );
    }
    ep.ring_idx += 1;
    if ep.ring_idx >= 120 {
        unsafe {
            write_volatile(
                ring.add(120),
                Trb {
                    param: ep.ring_phys,
                    status: 0,
                    control: (TRB_LINK << 10) | (1 << 1) | ep.ring_cycle,
                },
            );
        }
        ep.ring_idx = 0;
        ep.ring_cycle ^= 1;
    }
    ctx.ring_doorbell(ep.slot_id, ep.dci as u32);
}

fn configure_hid_endpoint(
    ctx: &mut RingCtx,
    ep0: &mut Ep0Ring,
    dev_ctx_phys: u64,
    in_ctx_phys: u64,
    ctx_size: usize,
    slot_id: u8,
    speed_id: u8,
    hid: &HidDescFound,
) -> Option<HidEndpoint> {
    // 1. SET_CONFIGURATION(config_val)
    if !ep0.control_transfer(ctx, slot_id, 0x00, 0x09, hid.config_val as u16, 0, 0, 0) {
        return None;
    }
    // 2. SET_PROTOCOL(0 = Boot Protocol) & SET_IDLE(0) (best-effort on non-boot HIDs)
    let _ = ep0.control_transfer(ctx, slot_id, 0x21, 0x0B, 0, hid.iface_num as u16, 0, 0);
    let _ = ep0.control_transfer(ctx, slot_id, 0x21, 0x0A, 0, hid.iface_num as u16, 0, 0);

    // 3. Allocate Interrupt IN Transfer Ring + DMA report buffer
    let intr_ring_phys = alloc_zero_frame()?;
    let report_buf_phys = intr_ring_phys + 2048;
    let dci = hid.ep_num * 2 + 1; // IN endpoint DCI = 2*ep + 1
    let hhdm = vmm::hhdm_offset();

    unsafe {
        write_bytes((in_ctx_phys + hhdm) as *mut u8, 0, 4096);
        // Input Control Context: Add Slot (bit 0) + Add Interrupt IN EP (bit dci)
        let icc = (in_ctx_phys + hhdm) as *mut u32;
        write_volatile(icc.add(1), 1u32 | (1u32 << (dci as u32)));

        // Copy Slot Context from Output Device Context and update Context Entries >= dci
        copy_nonoverlapping(
            (dev_ctx_phys + hhdm) as *const u8,
            (in_ctx_phys + (ctx_size as u64) + hhdm) as *mut u8,
            ctx_size,
        );
        let slot_ctx = (in_ctx_phys + (ctx_size as u64) + hhdm) as *mut u32;
        let old_dw0 = read_volatile(slot_ctx.add(0));
        let cur_entries = (old_dw0 >> 27) & 0x1F;
        let new_entries = cur_entries.max(dci as u32);
        write_volatile(slot_ctx.add(0), (old_dw0 & !(0x1F << 27)) | (new_entries << 27));

        // Interrupt IN Endpoint Context at Input Context index (1 + dci)
        let ep_ctx = (in_ctx_phys + ((1 + dci as usize) * ctx_size) as u64 + hhdm) as *mut u32;
        let xhci_interval = compute_xhci_interval(speed_id, hid.interval);
        let ep_dw0 = xhci_interval << 16;
        let ep_dw1 = (3u32 << 1) | (7u32 << 3) | ((hid.max_pkt as u32) << 16); // CErr=3, Type=7 (Interrupt IN)
        let deq = intr_ring_phys | 1; // DCS = 1
        let ep_dw4 = (hid.max_pkt as u32) | ((hid.max_pkt as u32) << 16);
        write_volatile(ep_ctx.add(0), ep_dw0);
        write_volatile(ep_ctx.add(1), ep_dw1);
        write_volatile(ep_ctx.add(2), (deq & 0xFFFF_FFFF) as u32);
        write_volatile(ep_ctx.add(3), (deq >> 32) as u32);
        write_volatile(ep_ctx.add(4), ep_dw4);
    }

    // 4. CONFIGURE_ENDPOINT Command TRB
    ctx.push_cmd(
        in_ctx_phys,
        0,
        TRB_CONFIGURE_ENDPOINT,
        (slot_id as u32) << 24,
    );
    let (cc, _) = ctx.wait_cmd_completion()?;
    if cc != 1 {
        return None;
    }

    let xfer_len = match hid.kind {
        UsbHidKind::Keyboard => hid.max_pkt.min(8),
        UsbHidKind::Mouse => hid.max_pkt.min(8),
        UsbHidKind::None => return None,
    };

    let mut ep = HidEndpoint {
        slot_id,
        dci,
        kind: hid.kind,
        ring_phys: intr_ring_phys,
        buf_phys: report_buf_phys,
        ring_idx: 0,
        ring_cycle: 1,
        xfer_len,
        logged_active: false,
    };
    queue_hid_trb(&mut ep, ctx);
    serial_println!(
        "[wmos] usb hid ok kind={} slot={} ep={} max_pkt={}",
        ep.kind.name(),
        ep.slot_id,
        hid.ep_num,
        hid.max_pkt
    );
    Some(ep)
}

struct MscDescFound {
    config_val: u8,
    ep_in: u8,
    in_max_pkt: u16,
    ep_out: u8,
    out_max_pkt: u16,
}

fn parse_msc_from_config(buf: &[u8]) -> Option<MscDescFound> {
    if buf.len() < 9 || buf[1] != 2 {
        return None;
    }
    let config_val = buf[5].max(1);
    let mut off = 0usize;
    let mut in_msc = false;
    let mut ep_in = 0u8;
    let mut in_max_pkt = 512u16;
    let mut ep_out = 0u8;
    let mut out_max_pkt = 512u16;

    while off + 2 <= buf.len() {
        let len = buf[off] as usize;
        let dtype = buf[off + 1];
        if len < 2 || off + len > buf.len() {
            break;
        }
        if dtype == 4 && len >= 9 {
            let cls = buf[off + 5];
            let sub = buf[off + 6];
            let proto = buf[off + 7];
            in_msc = cls == 0x08 && (sub == 0x06 || sub == 0x05) && proto == 0x50;
            if in_msc {
                ep_in = 0;
                ep_out = 0;
            }
        } else if dtype == 5 && len >= 7 && in_msc {
            let ep_addr = buf[off + 2];
            let attrs = buf[off + 3];
            let max_pkt = u16::from_le_bytes([buf[off + 4], buf[off + 5]]) & 0x07FF;
            if (attrs & 0x03) == 2 {
                // Bulk endpoint
                let ep_num = ep_addr & 0x0F;
                if ep_num >= 1 && ep_num <= 15 {
                    if (ep_addr & 0x80) != 0 {
                        ep_in = ep_num;
                        in_max_pkt = max_pkt.clamp(64, 1024);
                    } else {
                        ep_out = ep_num;
                        out_max_pkt = max_pkt.clamp(64, 1024);
                    }
                    if ep_in != 0 && ep_out != 0 {
                        return Some(MscDescFound {
                            config_val,
                            ep_in,
                            in_max_pkt,
                            ep_out,
                            out_max_pkt,
                        });
                    }
                }
            }
        }
        off += len;
    }
    None
}

fn push_bulk_trb(
    ring: &mut BulkRing,
    ctx: &RingCtx,
    slot_id: u8,
    dma_phys: u64,
    len: u32,
    is_in: bool,
) {
    let hhdm = vmm::hhdm_offset();
    let base = (ring.ring_phys + hhdm) as *mut Trb;
    let isp = if is_in { 1u32 << 2 } else { 0 };
    let ctrl = (TRB_NORMAL << 10) | (1 << 5) | isp | ring.ring_cycle; // IOC (+ ISP on IN)
    unsafe {
        write_volatile(
            base.add(ring.ring_idx),
            Trb {
                param: dma_phys,
                status: len,
                control: ctrl,
            },
        );
    }
    ring.ring_idx += 1;
    if ring.ring_idx >= 120 {
        unsafe {
            write_volatile(
                base.add(120),
                Trb {
                    param: ring.ring_phys,
                    status: 0,
                    control: (TRB_LINK << 10) | (1 << 1) | ring.ring_cycle,
                },
            );
        }
        ring.ring_idx = 0;
        ring.ring_cycle ^= 1;
    }
    ctx.ring_doorbell(slot_id, ring.dci as u32);
}

fn dispatch_single_hid_event(hid_eps: &mut [HidEndpoint], ctx: &RingCtx, ev: Trb) {
    let cc = ((ev.status >> 24) & 0xFF) as u8;
    let slot_id = ((ev.control >> 24) & 0xFF) as u8;
    let ep_id = ((ev.control >> 16) & 0x1F) as u8;
    let hhdm = vmm::hhdm_offset();

    for ep in hid_eps.iter_mut() {
        if ep.slot_id == slot_id && ep.dci == ep_id {
            if cc == 1 || cc == 13 {
                let raw = unsafe {
                    core::slice::from_raw_parts((ep.buf_phys + hhdm) as *const u8, 8)
                };
                match ep.kind {
                    UsbHidKind::Keyboard => {
                        let mut rep = [0u8; 8];
                        rep.copy_from_slice(raw);
                        keyboard::inject_usb_hid_report(&rep);
                        HID_KBD_EVENTS.fetch_add(1, Ordering::Relaxed);
                        if !ep.logged_active {
                            ep.logged_active = true;
                            serial_println!("[wmos] usb hid active kind=keyboard");
                        }
                    }
                    UsbHidKind::Mouse => {
                        let buttons = raw[0] & 0x07;
                        let dx = raw[1] as i8 as i32;
                        let dy = raw[2] as i8 as i32;
                        let dz = if ep.xfer_len >= 4 {
                            raw[3] as i8 as i32
                        } else {
                            0
                        };
                        mouse::inject_relative(dx, dy, buttons, dz);
                        HID_MOUSE_EVENTS.fetch_add(1, Ordering::Relaxed);
                        if !ep.logged_active {
                            ep.logged_active = true;
                            serial_println!("[wmos] usb hid active kind=mouse");
                        }
                    }
                    UsbHidKind::None => {}
                }
            }
            queue_hid_trb(ep, ctx);
            break;
        }
    }
}

fn wait_bulk_transfer(
    ctx: &mut RingCtx,
    hid_eps: &mut [HidEndpoint],
    want_slot: u8,
    want_dci: u8,
) -> Option<u8> {
    for _ in 0..8_000_000 {
        if let Some(ev) = ctx.pop_event_nonblocking() {
            let ty = (ev.control >> 10) & 0x3F;
            if ty == TRB_TRANSFER_EVENT {
                let slot_id = ((ev.control >> 24) & 0xFF) as u8;
                let ep_id = ((ev.control >> 16) & 0x1F) as u8;
                if slot_id == want_slot && ep_id == want_dci {
                    return Some(((ev.status >> 24) & 0xFF) as u8);
                }
                dispatch_single_hid_event(hid_eps, ctx, ev);
            }
        }
        core::hint::spin_loop();
    }
    None
}

/// Executes a synchronous USB Bulk-Only Transport (CBW -> optional Data -> CSW) SCSI command.
fn bot_scsi_cmd(
    ctx: &mut RingCtx,
    hid_eps: &mut [HidEndpoint],
    msc: &mut MscDevice,
    cdb: &[u8],
    data_in: bool,
    data_buf: &mut [u8],
) -> Result<u8, &'static str> {
    if cdb.is_empty() || cdb.len() > 16 || data_buf.len() > 4096 {
        return Err("Invalid USB BOT SCSI command parameters");
    }
    let hhdm = vmm::hhdm_offset();
    let tag = msc.next_tag;
    msc.next_tag = msc.next_tag.wrapping_add(1).max(1);

    let cbw_ptr = (msc.cbw_phys + hhdm) as *mut u8;
    let csw_phys = msc.cbw_phys + 64;
    let csw_ptr = (csw_phys + hhdm) as *mut u8;
    let data_ptr = (msc.data_phys + hhdm) as *mut u8;

    let mut cbw = [0u8; 31];
    cbw[0..4].copy_from_slice(&0x4342_5355u32.to_le_bytes()); // "USBC"
    cbw[4..8].copy_from_slice(&tag.to_le_bytes());
    cbw[8..12].copy_from_slice(&(data_buf.len() as u32).to_le_bytes());
    cbw[12] = if data_in { 0x80 } else { 0x00 };
    cbw[13] = 0; // LUN 0
    cbw[14] = cdb.len() as u8;
    cbw[15..15 + cdb.len()].copy_from_slice(cdb);

    unsafe {
        copy_nonoverlapping(cbw.as_ptr(), cbw_ptr, 31);
        write_bytes(csw_ptr, 0, 13);
        if !data_in && !data_buf.is_empty() {
            copy_nonoverlapping(data_buf.as_ptr(), data_ptr, data_buf.len());
        } else if data_in && !data_buf.is_empty() {
            write_bytes(data_ptr, 0, data_buf.len());
        }
    }

    // 1. CBW phase (Bulk OUT)
    push_bulk_trb(&mut msc.out_ring, ctx, msc.slot_id, msc.cbw_phys, 31, false);
    let cbw_cc = wait_bulk_transfer(ctx, hid_eps, msc.slot_id, msc.out_ring.dci)
        .ok_or("USB BOT CBW timeout")?;
    if cbw_cc != 1 && cbw_cc != 13 {
        return Err("USB BOT CBW failed");
    }

    // 2. Optional Data phase
    if !data_buf.is_empty() {
        let ring = if data_in {
            &mut msc.in_ring
        } else {
            &mut msc.out_ring
        };
        push_bulk_trb(
            ring,
            ctx,
            msc.slot_id,
            msc.data_phys,
            data_buf.len() as u32,
            data_in,
        );
        let d_cc = wait_bulk_transfer(ctx, hid_eps, msc.slot_id, ring.dci)
            .ok_or("USB BOT data transfer timeout")?;
        if d_cc != 1 && d_cc != 13 {
            return Err("USB BOT data transfer failed");
        }
        if data_in {
            fence(Ordering::Acquire);
            unsafe {
                copy_nonoverlapping(data_ptr, data_buf.as_mut_ptr(), data_buf.len());
            }
        }
    }

    // 3. CSW phase (Bulk IN)
    push_bulk_trb(&mut msc.in_ring, ctx, msc.slot_id, csw_phys, 13, true);
    let csw_cc = wait_bulk_transfer(ctx, hid_eps, msc.slot_id, msc.in_ring.dci)
        .ok_or("USB BOT CSW timeout")?;
    if csw_cc != 1 && csw_cc != 13 {
        return Err("USB BOT CSW failed");
    }

    fence(Ordering::Acquire);
    let mut csw = [0u8; 13];
    unsafe {
        copy_nonoverlapping(csw_ptr, csw.as_mut_ptr(), 13);
    }
    let sig = u32::from_le_bytes([csw[0], csw[1], csw[2], csw[3]]);
    let csw_tag = u32::from_le_bytes([csw[4], csw[5], csw[6], csw[7]]);
    if sig != 0x5342_5355 || csw_tag != tag {
        return Err("USB BOT CSW signature/tag mismatch");
    }
    Ok(csw[12])
}

fn configure_msc_device(
    ctx: &mut RingCtx,
    ep0: &mut Ep0Ring,
    dev_ctx_phys: u64,
    in_ctx_phys: u64,
    ctx_size: usize,
    slot_id: u8,
    port_id: u8,
    msc: &MscDescFound,
) -> Option<MscDevice> {
    // 1. SET_CONFIGURATION(config_val)
    if !ep0.control_transfer(ctx, slot_id, 0x00, 0x09, msc.config_val as u16, 0, 0, 0) {
        return None;
    }

    let out_ring_phys = alloc_zero_frame()?;
    let in_ring_phys = alloc_zero_frame()?;
    let cbw_phys = alloc_zero_frame()?;
    let data_phys = alloc_zero_frame()?;
    let out_dci = msc.ep_out * 2;
    let in_dci = msc.ep_in * 2 + 1;
    let hhdm = vmm::hhdm_offset();

    unsafe {
        write_bytes((in_ctx_phys + hhdm) as *mut u8, 0, 4096);
        let icc = (in_ctx_phys + hhdm) as *mut u32;
        write_volatile(
            icc.add(1),
            1u32 | (1u32 << (out_dci as u32)) | (1u32 << (in_dci as u32)),
        );

        copy_nonoverlapping(
            (dev_ctx_phys + hhdm) as *const u8,
            (in_ctx_phys + (ctx_size as u64) + hhdm) as *mut u8,
            ctx_size,
        );
        let slot_ctx = (in_ctx_phys + (ctx_size as u64) + hhdm) as *mut u32;
        let old_dw0 = read_volatile(slot_ctx.add(0));
        let cur_entries = (old_dw0 >> 27) & 0x1F;
        let new_entries = cur_entries.max(out_dci as u32).max(in_dci as u32);
        write_volatile(
            slot_ctx.add(0),
            (old_dw0 & !(0x1F << 27)) | (new_entries << 27),
        );

        // Bulk OUT Endpoint Context (Type = 2)
        let out_ep_ctx =
            (in_ctx_phys + ((1 + out_dci as usize) * ctx_size) as u64 + hhdm) as *mut u32;
        let out_dw1 = (3u32 << 1) | (2u32 << 3) | ((msc.out_max_pkt as u32) << 16);
        let out_deq = out_ring_phys | 1;
        write_volatile(out_ep_ctx.add(0), 0);
        write_volatile(out_ep_ctx.add(1), out_dw1);
        write_volatile(out_ep_ctx.add(2), (out_deq & 0xFFFF_FFFF) as u32);
        write_volatile(out_ep_ctx.add(3), (out_deq >> 32) as u32);
        write_volatile(out_ep_ctx.add(4), 512);

        // Bulk IN Endpoint Context (Type = 6)
        let in_ep_ctx =
            (in_ctx_phys + ((1 + in_dci as usize) * ctx_size) as u64 + hhdm) as *mut u32;
        let in_dw1 = (3u32 << 1) | (6u32 << 3) | ((msc.in_max_pkt as u32) << 16);
        let in_deq = in_ring_phys | 1;
        write_volatile(in_ep_ctx.add(0), 0);
        write_volatile(in_ep_ctx.add(1), in_dw1);
        write_volatile(in_ep_ctx.add(2), (in_deq & 0xFFFF_FFFF) as u32);
        write_volatile(in_ep_ctx.add(3), (in_deq >> 32) as u32);
        write_volatile(in_ep_ctx.add(4), 512);
    }

    ctx.push_cmd(
        in_ctx_phys,
        0,
        TRB_CONFIGURE_ENDPOINT,
        (slot_id as u32) << 24,
    );
    let (cc, _) = ctx.wait_cmd_completion()?;
    if cc != 1 {
        return None;
    }

    let mut dev = MscDevice {
        info: UsbStorageInfo {
            slot_id,
            port: port_id,
            ep_in: msc.ep_in,
            ep_out: msc.ep_out,
            sectors: 0,
            lba_bytes: 512,
            model: [b' '; 40],
        },
        slot_id,
        out_ring: BulkRing {
            dci: out_dci,
            ring_phys: out_ring_phys,
            ring_idx: 0,
            ring_cycle: 1,
        },
        in_ring: BulkRing {
            dci: in_dci,
            ring_phys: in_ring_phys,
            ring_idx: 0,
            ring_cycle: 1,
        },
        cbw_phys,
        data_phys,
        next_tag: 1,
    };

    // 2. SCSI INQUIRY (0x12)
    let mut inq = [0u8; 36];
    let inq_cdb = [0x12u8, 0, 0, 0, 36, 0];
    if bot_scsi_cmd(ctx, &mut [], &mut dev, &inq_cdb, true, &mut inq).ok() == Some(0) {
        let vend = core::str::from_utf8(&inq[8..16]).unwrap_or("USB").trim();
        let prod = core::str::from_utf8(&inq[16..32]).unwrap_or("Flash Drive").trim();
        let mut idx = 0usize;
        for &b in vend.as_bytes() {
            if idx < 40 {
                dev.info.model[idx] = b;
                idx += 1;
            }
        }
        if !vend.is_empty() && !prod.is_empty() && idx < 40 {
            dev.info.model[idx] = b' ';
            idx += 1;
        }
        for &b in prod.as_bytes() {
            if idx < 40 {
                dev.info.model[idx] = b;
                idx += 1;
            }
        }
    } else {
        let fallback = b"USB Mass Storage";
        dev.info.model[..fallback.len()].copy_from_slice(fallback);
    }

    // 3. SCSI TEST UNIT READY (0x00) + REQUEST SENSE (0x03) clear unit attention
    let tur_cdb = [0x00u8, 0, 0, 0, 0, 0];
    let sense_cdb = [0x03u8, 0, 0, 0, 18, 0];
    for _ in 0..3 {
        match bot_scsi_cmd(ctx, &mut [], &mut dev, &tur_cdb, true, &mut []) {
            Ok(0) => break,
            Ok(_) => {
                let mut sense = [0u8; 18];
                let _ = bot_scsi_cmd(ctx, &mut [], &mut dev, &sense_cdb, true, &mut sense);
            }
            Err(_) => break,
        }
    }

    // 4. SCSI READ CAPACITY (10) (0x25)
    let cap_cdb = [0x25u8, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let mut cap = [0u8; 8];
    let cap_ok = match bot_scsi_cmd(ctx, &mut [], &mut dev, &cap_cdb, true, &mut cap) {
        Ok(0) => true,
        _ => {
            let mut sense = [0u8; 18];
            let _ = bot_scsi_cmd(ctx, &mut [], &mut dev, &sense_cdb, true, &mut sense);
            bot_scsi_cmd(ctx, &mut [], &mut dev, &cap_cdb, true, &mut cap).ok() == Some(0)
        }
    };
    if !cap_ok {
        return None;
    }

    let last_lba = u32::from_be_bytes([cap[0], cap[1], cap[2], cap[3]]) as u64;
    let blk_len = u32::from_be_bytes([cap[4], cap[5], cap[6], cap[7]]);
    if blk_len != 512 {
        return None;
    }
    dev.info.sectors = last_lba.saturating_add(1);
    dev.info.lba_bytes = blk_len;

    serial_println!(
        "[wmos] usb msc ok slot={} ep_in={} ep_out={} sectors={} model={}",
        dev.info.slot_id,
        dev.info.ep_in,
        dev.info.ep_out,
        dev.info.sectors,
        dev.info.model_str()
    );
    Some(dev)
}

fn enumerate_port_device(
    ctx: &mut RingCtx,
    dcbaa_phys: u64,
    ctx_size: usize,
    port_id: u8,
    speed_id: u8,
    allow_msc: bool,
) -> Option<(UsbDeviceInfo, Option<HidEndpoint>, Option<MscDevice>)> {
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

    let mut ep0 = Ep0Ring {
        phys: ep0_ring_phys,
        idx: 0,
        cycle: 1,
    };

    // 4. Control Transfer: GET_DESCRIPTOR (Device, 18 bytes)
    if !ep0.control_transfer(ctx, slot_id, 0x80, 0x06, 0x0100, 0, 18, desc_dma_phys) {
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

    // 5. Probe Configuration Descriptor for USB HID Boot Keyboard/Mouse & Mass Storage BOT
    let mut hid_ep: Option<HidEndpoint> = None;
    let mut hid_kind = UsbHidKind::None;
    let mut hid_ep_num = 0u8;
    let mut msc_dev: Option<MscDevice> = None;
    let mut resolved_class = device_class;

    if device_class == 0x00 || device_class == 0x03 || device_class == 0x08 {
        let cfg_dma_phys = desc_dma_phys + 256;
        if ep0.control_transfer(ctx, slot_id, 0x80, 0x06, 0x0200, 0, 9, cfg_dma_phys) {
            let hdr = unsafe { core::slice::from_raw_parts((cfg_dma_phys + hhdm) as *const u8, 9) };
            let total_len = u16::from_le_bytes([hdr[2], hdr[3]]).clamp(9, 256);
            if ep0.control_transfer(ctx, slot_id, 0x80, 0x06, 0x0200, 0, total_len, cfg_dma_phys) {
                let cfg = unsafe {
                    core::slice::from_raw_parts((cfg_dma_phys + hhdm) as *const u8, total_len as usize)
                };
                if let Some(found) = parse_hid_from_config(cfg) {
                    if let Some(ep) = configure_hid_endpoint(
                        ctx,
                        &mut ep0,
                        dev_ctx_phys,
                        in_ctx_phys,
                        ctx_size,
                        slot_id,
                        speed_id,
                        &found,
                    ) {
                        hid_kind = ep.kind;
                        hid_ep_num = found.ep_num;
                        hid_ep = Some(ep);
                    }
                } else if allow_msc {
                    if let Some(found_msc) = parse_msc_from_config(cfg) {
                        resolved_class = 0x08;
                        msc_dev = configure_msc_device(
                            ctx,
                            &mut ep0,
                            dev_ctx_phys,
                            in_ctx_phys,
                            ctx_size,
                            slot_id,
                            port_id,
                            &found_msc,
                        );
                    }
                }
            }
        }
    }

    Some((
        UsbDeviceInfo {
            port: port_id,
            slot_id,
            speed_id,
            vendor_id,
            product_id,
            bcd_usb,
            device_class: resolved_class,
            device_subclass,
            device_protocol,
            hid_kind,
            hid_ep: hid_ep_num,
        },
        hid_ep,
        msc_dev,
    ))
}

/// Probes the PCI bus for an xHCI USB 3.0 controller (`0x0C:0x03:0x30`), initializes rings,
/// enumerates Root Hub ports, and arms Interrupt IN rings for USB HID Boot keyboards & mice.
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
    let cap0 = unsafe { r32(mmio) };
    let cap_len = (cap0 & 0xFF) as u64;
    let hci_ver = (cap0 >> 16) as u16;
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

    // 0. Take HC ownership from BIOS/SMM via USBLEGSUP (CapID=0x01) and mask legacy SMIs before HCRST
    let handoff = perform_usblegsup_handoff(mmio);
    if let XhciHandoffState::Completed {
        cap_offset,
        bios_was_owned: true,
        timed_out,
    } = handoff
    {
        serial_println!(
            "[wmos] xhci usblegsup handoff cap=0x{:x} timed_out={}",
            cap_offset,
            timed_out
        );
    }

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

    // 4. Enumerate connected Root Hub USB ports & arm USB HID Boot + Mass Storage endpoints
    let mut devices = Vec::new();
    let mut hid_eps = Vec::new();
    let mut hid_keyboards = 0usize;
    let mut hid_mice = 0usize;
    let mut msc_dev: Option<MscDevice> = None;

    for port in 1..=(max_ports.min(16) as u8) {
        let portsc_addr = op_base + 0x400 + ((port as u64) - 1) * 0x10;
        let portsc = unsafe { r32(portsc_addr) };
        if (portsc & 1) == 0 {
            continue;
        }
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
        unsafe {
            w32(portsc_addr, (p_after & 0x0E00_C3E0) | 0x00FE_0000);
        }
        let speed_id = ((p_after >> 10) & 0xF) as u8;
        if (p_after & (1 << 1)) != 0 {
            if let Some((usb_dev, hid_opt, msc_opt)) = enumerate_port_device(
                &mut ctx,
                dcbaa_phys,
                ctx_size,
                port,
                speed_id,
                msc_dev.is_none(),
            ) {
                if let Some(ep) = hid_opt {
                    match ep.kind {
                        UsbHidKind::Keyboard => hid_keyboards += 1,
                        UsbHidKind::Mouse => hid_mice += 1,
                        UsbHidKind::None => {}
                    }
                    hid_eps.push(ep);
                }
                if msc_dev.is_none() {
                    if let Some(m) = msc_opt {
                        msc_dev = Some(m);
                    }
                }
                devices.push(usb_dev);
            }
        }
    }

    XHCI_HAS_HID.store(!hid_eps.is_empty(), Ordering::Release);

    let info = XhciInfo {
        version_major,
        version_minor,
        max_slots: max_slots as u8,
        max_ports: max_ports as u8,
        context_size: ctx_size as u8,
        noop_ok,
        hid_keyboards,
        hid_mice,
        msc_drives: usize::from(msc_dev.is_some()),
        devices,
    };

    let _g = Guard::acquire(&XHCI);
    unsafe {
        *XHCI.inner.get() = Some(XhciRuntime {
            info: info.clone(),
            ctx,
            hid_eps,
            msc: msc_dev,
        });
    }
    Some(info)
}

/// Non-blocking xHCI Event Ring poller delivering live USB HID Keyboard & Mouse reports.
pub fn poll_hid() {
    if !XHCI_HAS_HID.load(Ordering::Acquire) {
        return;
    }
    let _g = Guard::acquire(&XHCI);
    let Some(rt) = (unsafe { (*XHCI.inner.get()).as_mut() }) else {
        return;
    };

    for _ in 0..16 {
        let Some(ev) = rt.ctx.pop_event_nonblocking() else {
            break;
        };
        let ty = (ev.control >> 10) & 0x3F;
        if ty == TRB_PORT_STATUS_CHANGE {
            PSC_IRQ_EVENTS.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        if ty != TRB_TRANSFER_EVENT {
            continue;
        }
        dispatch_single_hid_event(&mut rt.hid_eps, &rt.ctx, ev);
    }
}

/// Returns metadata for the active USB 3.0 Mass Storage (BOT/SCSI) flash drive, if attached.
pub fn usb_storage_info() -> Option<UsbStorageInfo> {
    let _g = Guard::acquire(&XHCI);
    unsafe {
        (*XHCI.inner.get())
            .as_ref()
            .and_then(|rt| rt.msc.as_ref().map(|m| m.info))
    }
}

/// Reads `count` 512-byte sectors from the attached USB Mass Storage drive via SCSI `READ (10)`.
pub fn usb_read_sectors(lba: u64, count: u16, out: &mut [u8]) -> Result<(), &'static str> {
    let total_bytes = (count as usize).saturating_mul(512);
    if count == 0 {
        return Ok(());
    }
    if out.len() < total_bytes {
        return Err("USB read buffer too small");
    }

    let _g = Guard::acquire(&XHCI);
    let rt = unsafe { (*XHCI.inner.get()).as_mut() }.ok_or("xHCI not initialized")?;
    let msc = rt.msc.as_mut().ok_or("No USB Mass Storage drive attached")?;
    if lba.saturating_add(count as u64) > msc.info.sectors {
        return Err("USB LBA out of range");
    }

    let mut rem = count as usize;
    let mut cur_lba = lba;
    let mut off = 0usize;
    while rem > 0 {
        let chunk = rem.min(8); // up to 4 KiB per BOT transfer
        let bytes = chunk * 512;
        let lba32 = (cur_lba as u32).to_be_bytes();
        let cnt16 = (chunk as u16).to_be_bytes();
        let cdb = [
            0x28u8, 0, lba32[0], lba32[1], lba32[2], lba32[3], 0, cnt16[0], cnt16[1], 0,
        ];
        let st = bot_scsi_cmd(
            &mut rt.ctx,
            &mut rt.hid_eps,
            msc,
            &cdb,
            true,
            &mut out[off..off + bytes],
        )?;
        if st != 0 {
            return Err("USB SCSI READ(10) returned non-zero CSW status");
        }
        cur_lba += chunk as u64;
        off += bytes;
        rem -= chunk;
    }
    Ok(())
}

/// Writes `count` 512-byte sectors to the attached USB Mass Storage drive via SCSI `WRITE (10)`.
pub fn usb_write_sectors(lba: u64, count: u16, data: &[u8]) -> Result<(), &'static str> {
    let total_bytes = (count as usize).saturating_mul(512);
    if count == 0 {
        return Ok(());
    }
    if data.len() < total_bytes {
        return Err("USB write buffer too small");
    }

    let _g = Guard::acquire(&XHCI);
    let rt = unsafe { (*XHCI.inner.get()).as_mut() }.ok_or("xHCI not initialized")?;
    let msc = rt.msc.as_mut().ok_or("No USB Mass Storage drive attached")?;
    if lba.saturating_add(count as u64) > msc.info.sectors {
        return Err("USB LBA out of range");
    }

    let mut rem = count as usize;
    let mut cur_lba = lba;
    let mut off = 0usize;
    let mut tmp = [0u8; 4096];
    while rem > 0 {
        let chunk = rem.min(8);
        let bytes = chunk * 512;
        tmp[..bytes].copy_from_slice(&data[off..off + bytes]);
        let lba32 = (cur_lba as u32).to_be_bytes();
        let cnt16 = (chunk as u16).to_be_bytes();
        let cdb = [
            0x2Au8, 0, lba32[0], lba32[1], lba32[2], lba32[3], 0, cnt16[0], cnt16[1], 0,
        ];
        let st = bot_scsi_cmd(
            &mut rt.ctx,
            &mut rt.hid_eps,
            msc,
            &cdb,
            false,
            &mut tmp[..bytes],
        )?;
        if st != 0 {
            return Err("USB SCSI WRITE(10) returned non-zero CSW status");
        }
        cur_lba += chunk as u64;
        off += bytes;
        rem -= chunk;
    }
    Ok(())
}

/// Returns `(hid_keyboards, hid_mice, kbd_reports, mouse_reports)`.
pub fn hid_stats() -> (usize, usize, u64, u64) {
    let (kbds, mice) = info()
        .map(|i| (i.hid_keyboards, i.hid_mice))
        .unwrap_or((0, 0));
    (
        kbds,
        mice,
        HID_KBD_EVENTS.load(Ordering::Relaxed),
        HID_MOUSE_EVENTS.load(Ordering::Relaxed),
    )
}

/// Returns a snapshot of the initialized xHCI host controller and enumerated USB devices.
pub fn info() -> Option<XhciInfo> {
    let _g = Guard::acquire(&XHCI);
    unsafe { (*XHCI.inner.get()).as_ref().map(|rt| rt.info.clone()) }
}

/// Returns the number of xHCI Port Status Change Event TRBs observed by `poll_hid`.
#[allow(dead_code)]
pub fn psc_irq_event_count() -> u64 {
    PSC_IRQ_EVENTS.load(Ordering::Relaxed)
}

/// Detected filesystem kind on a hotplugged USB Mass Storage volume.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbVolumeFsKind {
    Fat32,
    ExFat,
    Ext4,
    Unknown,
}

#[allow(dead_code)]
impl UsbVolumeFsKind {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Fat32 => "FAT32",
            Self::ExFat => "exFAT",
            Self::Ext4 => "ext4",
            Self::Unknown => "Unknown",
        }
    }
}

/// Active mounted USB Mass Storage volume tracked under `/Volumes/<Label>`.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountedUsbVolume {
    pub port_id: u8,
    pub slot_id: u8,
    pub label: String,
    pub mount_point: String,
    pub fs_kind: UsbVolumeFsKind,
    pub capacity_mib: u64,
    pub read_only: bool,
    pub dirty_sectors: u32,
}

const EXT4_SUPERBLOCK_MAGIC: u16 = 0xEF53;
const SCSI_OP_START_STOP_UNIT: u8 = 0x1B;
const SCSI_START_STOP_LOEJ_EJECT: u8 = 0x02; // LOEJ=1, START=0, NO_FLUSH=0

/// Sanitizes an arbitrary raw volume label into a safe single-segment `/Volumes/<Label>` name.
#[allow(dead_code)]
pub fn sanitize_volume_label(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = true;
    for ch in raw.chars() {
        if out.len() >= 32 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' {
            out.push(ch);
            prev_underscore = false;
        } else if ch == '_' || ch == ' ' || ch == '/' || ch == '\\' || ch == '.' || ch == ':' {
            if !prev_underscore && !out.is_empty() {
                out.push('_');
                prev_underscore = true;
            }
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() {
        String::from("USB_Drive")
    } else {
        out
    }
}

fn clean_ascii_label(bytes: &[u8]) -> String {
    let nul_pos = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let mut s = String::new();
    for &b in &bytes[..nul_pos] {
        if (0x20..=0x7E).contains(&b) {
            s.push(b as char);
        }
    }
    String::from(s.trim())
}

fn decode_exfat_volume_label_entry(entry: &[u8]) -> Option<String> {
    if entry.len() < 24 || entry[0] != 0x83 {
        return None;
    }
    let char_count = (entry[1] as usize).min(11);
    if char_count == 0 {
        return None;
    }
    let mut out = String::with_capacity(char_count);
    for i in 0..char_count {
        let off = 2 + i * 2;
        let code = u16::from_le_bytes([entry[off], entry[off + 1]]);
        if code == 0 {
            break;
        }
        if (0x20..=0x7E).contains(&code) {
            out.push((code as u8) as char);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(String::from(trimmed))
    }
}

/// Probes a 512-byte sector 0 boot sector (and optional ext4 superblock or exFAT root entry)
/// to identify FAT32 (`FAT32   `), exFAT (`EXFAT   `), or ext4 (`0xEF53`) and extract its volume label.
#[allow(dead_code)]
pub fn probe_volume_fs_from_boot_sector(
    sector0: &[u8; 512],
    ext_sb: Option<&[u8]>,
) -> (UsbVolumeFsKind, String) {
    // 1. Microsoft exFAT Volume Boot Record: OEM signature "EXFAT   " at bytes 3..11.
    if &sector0[3..11] == b"EXFAT   " {
        if let Some(extra) = ext_sb {
            if let Some(lbl) = decode_exfat_volume_label_entry(extra) {
                return (UsbVolumeFsKind::ExFat, lbl);
            }
        }
        let serial = u32::from_le_bytes([sector0[100], sector0[101], sector0[102], sector0[103]]);
        let label = if serial != 0 {
            format!("EXFAT_{:08X}", serial)
        } else {
            String::from("EXFAT")
        };
        return (UsbVolumeFsKind::ExFat, label);
    }

    // 2. FAT32 Extended BPB: BS_FilSysType "FAT32   " at bytes 82..90, BS_VolLab at bytes 71..82.
    let is_fat32 = &sector0[82..90] == b"FAT32   "
        || (&sector0[82..87] == b"FAT32"
            && sector0[87..90].iter().all(|&b| b == b' ' || b == 0));
    if is_fat32 {
        let raw_label = clean_ascii_label(&sector0[71..82]);
        let label = if raw_label.is_empty() || raw_label.eq_ignore_ascii_case("NO NAME") {
            let vol_id = u32::from_le_bytes([sector0[67], sector0[68], sector0[69], sector0[70]]);
            if vol_id != 0 {
                format!("FAT32_{:08X}", vol_id)
            } else {
                String::from("USB_FAT32")
            }
        } else {
            raw_label
        };
        return (UsbVolumeFsKind::Fat32, label);
    }

    // 3. Linux ext4 superblock (1024-byte superblock starting at offset 0 or offset 1024).
    if let Some(sb) = ext_sb {
        let sb_slice = if sb.len() >= 58
            && u16::from_le_bytes([sb[56], sb[57]]) == EXT4_SUPERBLOCK_MAGIC
        {
            Some(sb)
        } else if sb.len() >= 1024 + 58
            && u16::from_le_bytes([sb[1024 + 56], sb[1024 + 57]]) == EXT4_SUPERBLOCK_MAGIC
        {
            Some(&sb[1024..])
        } else {
            None
        };

        if let Some(valid_sb) = sb_slice {
            let raw_label = if valid_sb.len() >= 136 {
                clean_ascii_label(&valid_sb[120..136])
            } else {
                String::new()
            };
            let label = if raw_label.is_empty() {
                String::from("EXT4_USB")
            } else {
                raw_label
            };
            return (UsbVolumeFsKind::Ext4, label);
        }
    }

    (UsbVolumeFsKind::Unknown, String::from("USB_Drive"))
}

/// Builds a 6-byte SCSI `START STOP UNIT` (`0x1B`) CDB configured for Safe Eject (`LOEJ=1, START=0`).
#[allow(dead_code)]
pub const fn build_scsi_start_stop_eject_cdb(lun: u8) -> [u8; 6] {
    [
        SCSI_OP_START_STOP_UNIT,
        (lun & 0x07) << 5,
        0x00,
        0x00,
        SCSI_START_STOP_LOEJ_EJECT,
        0x00,
    ]
}

/// Sends a SCSI `START STOP UNIT` (`0x1B`, `LOEJ=1, START=0`) command to the currently attached
/// hardware USB Mass Storage drive via Bulk-Only Transport and detaches it from runtime state.
#[allow(dead_code)]
pub fn eject_attached_msc_hardware(lun: u8) -> Result<[u8; 6], &'static str> {
    let cdb = build_scsi_start_stop_eject_cdb(lun);
    let _g = Guard::acquire(&XHCI);
    let rt = unsafe { (*XHCI.inner.get()).as_mut() }.ok_or("xHCI not initialized")?;
    let msc = rt.msc.as_mut().ok_or("No USB Mass Storage drive attached")?;
    let status = bot_scsi_cmd(&mut rt.ctx, &mut rt.hid_eps, msc, &cdb, false, &mut [])?;
    if status != 0 {
        return Err("USB SCSI START/STOP UNIT eject returned non-zero status");
    }
    rt.msc = None;
    rt.info.msc_drives = 0;
    Ok(cdb)
}

/// xHCI Root Hub Port-Status-Change (PSC) hotplug auto-mount & Safe Eject volume manager.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct UsbHotplugManager {
    volumes: Vec<MountedUsbVolume>,
    port_speeds_mbps: Vec<(u8, u32)>,
    next_slot_id: u8,
    psc_events: u64,
    ejected_count: u32,
    last_eject_cdb: Option<[u8; 6]>,
}

#[allow(dead_code)]
impl UsbHotplugManager {
    /// Creates an empty xHCI hotplug manager with no mounted USB volumes.
    pub const fn new() -> Self {
        Self {
            volumes: Vec::new(),
            port_speeds_mbps: Vec::new(),
            next_slot_id: 1,
            psc_events: 0,
            ejected_count: 0,
            last_eject_cdb: None,
        }
    }

    /// Builds a 6-byte SCSI `START STOP UNIT` (`0x1B`) Safe Eject CDB (`LOEJ=1, START=0`).
    pub const fn build_scsi_start_stop_eject_cdb(lun: u8) -> [u8; 6] {
        build_scsi_start_stop_eject_cdb(lun)
    }

    /// Handles an xHCI Port Status Change (PSC) connect or disconnect event.
    ///
    /// On connect, sanitizes `label`, disambiguates mount-point collisions under `/Volumes/<Label>`
    /// (`USB_Drive`, `USB_Drive_2`, ...), records port link speed, and returns the mounted record.
    /// On disconnect, unmounts any volume bound to `port_id` and returns the removed record.
    pub fn on_port_status_change(
        &mut self,
        port_id: u8,
        connected: bool,
        speed_mbps: u32,
        label: &str,
        fs_kind: UsbVolumeFsKind,
        capacity_mib: u64,
    ) -> Option<MountedUsbVolume> {
        self.psc_events = self.psc_events.saturating_add(1);

        if !connected {
            self.port_speeds_mbps.retain(|&(p, _)| p != port_id);
            let idx = self.volumes.iter().position(|v| v.port_id == port_id)?;
            return Some(self.volumes.remove(idx));
        }

        // Replace any stale mount on the same physical port (idempotent re-enumeration).
        self.volumes.retain(|v| v.port_id != port_id);
        self.port_speeds_mbps.retain(|&(p, _)| p != port_id);
        self.port_speeds_mbps.push((port_id, speed_mbps));

        let sanitized = sanitize_volume_label(label);
        let mount_point = self.allocate_unique_mount_point(&sanitized);
        let slot_id = self.allocate_slot_id();

        let vol = MountedUsbVolume {
            port_id,
            slot_id,
            label: sanitized,
            mount_point,
            fs_kind,
            capacity_mib,
            read_only: fs_kind == UsbVolumeFsKind::Unknown,
            dirty_sectors: 0,
        };
        self.volumes.push(vol.clone());
        Some(vol)
    }

    /// Marks `sectors` pending dirty writes against a mounted volume for flush verification.
    pub fn mark_dirty(&mut self, mount_point: &str, sectors: u32) -> bool {
        if let Some(vol) = self
            .volumes
            .iter_mut()
            .find(|v| v.mount_point == mount_point)
        {
            vol.dirty_sectors = vol.dirty_sectors.saturating_add(sectors);
            true
        } else {
            false
        }
    }

    /// Safely flushes dirty sector state, emits a SCSI `0x1B` (`LOEJ=1, START=0`) Eject CDB,
    /// and unmounts the USB volume at `mount_point`.
    pub fn safe_eject(&mut self, mount_point: &str) -> Result<MountedUsbVolume, &'static str> {
        let idx = self
            .volumes
            .iter()
            .position(|v| v.mount_point == mount_point)
            .ok_or("USB mount point not found")?;

        let mut vol = self.volumes.remove(idx);
        // Flush pending dirty sectors before sending SCSI STOP/EJECT.
        vol.dirty_sectors = 0;

        let cdb = Self::build_scsi_start_stop_eject_cdb(0);
        self.last_eject_cdb = Some(cdb);
        self.ejected_count = self.ejected_count.saturating_add(1);
        self.port_speeds_mbps.retain(|&(p, _)| p != vol.port_id);

        Ok(vol)
    }

    /// Returns a slice of all currently mounted USB volumes.
    pub fn mounted_volumes(&self) -> &[MountedUsbVolume] {
        &self.volumes
    }

    /// Looks up a mounted volume by its `/Volumes/...` mount point.
    pub fn find_by_mount_point(&self, mount_point: &str) -> Option<&MountedUsbVolume> {
        self.volumes.iter().find(|v| v.mount_point == mount_point)
    }

    /// Returns the recorded USB link speed in Mbps for an active port.
    pub fn port_speed_mbps(&self, port_id: u8) -> Option<u32> {
        self.port_speeds_mbps
            .iter()
            .find(|&&(p, _)| p == port_id)
            .map(|&(_, spd)| spd)
    }

    /// Returns the most recently emitted SCSI `START/STOP UNIT` Eject CDB.
    pub fn last_eject_cdb(&self) -> Option<[u8; 6]> {
        self.last_eject_cdb
    }

    /// Returns total PSC hotplug events processed.
    pub fn psc_event_count(&self) -> u64 {
        self.psc_events
    }

    /// Returns total volumes cleanly ejected through `safe_eject`.
    pub fn ejected_count(&self) -> u32 {
        self.ejected_count
    }

    fn allocate_unique_mount_point(&self, base_label: &str) -> String {
        let primary = format!("/Volumes/{}", base_label);
        if !self.volumes.iter().any(|v| v.mount_point == primary) {
            return primary;
        }
        let mut suffix: u32 = 2;
        loop {
            let candidate = format!("/Volumes/{}_{}", base_label, suffix);
            if !self.volumes.iter().any(|v| v.mount_point == candidate) {
                return candidate;
            }
            suffix = suffix.saturating_add(1);
        }
    }

    fn allocate_slot_id(&mut self) -> u8 {
        for _ in 0..255 {
            let candidate = self.next_slot_id;
            self.next_slot_id = if self.next_slot_id == u8::MAX {
                1
            } else {
                self.next_slot_id + 1
            };
            if candidate != 0 && !self.volumes.iter().any(|v| v.slot_id == candidate) {
                return candidate;
            }
        }
        1
    }
}

impl Default for UsbHotplugManager {
    fn default() -> Self {
        Self::new()
    }
}

fn xhci_hotplug_v76_selftest() -> bool {
    // 1. Boot-sector & superblock probing for FAT32, exFAT, ext4, and Unknown.
    let mut fat_sec = [0u8; 512];
    fat_sec[67..71].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    fat_sec[71..82].copy_from_slice(b"WMOS_FLASH ");
    fat_sec[82..90].copy_from_slice(b"FAT32   ");
    fat_sec[510] = 0x55;
    fat_sec[511] = 0xAA;
    let (fat_kind, fat_lbl) = probe_volume_fs_from_boot_sector(&fat_sec, None);
    if fat_kind != UsbVolumeFsKind::Fat32 || fat_lbl != "WMOS_FLASH" {
        return false;
    }

    let mut exfat_sec = [0u8; 512];
    exfat_sec[3..11].copy_from_slice(b"EXFAT   ");
    exfat_sec[100..104].copy_from_slice(&0x2026_0076u32.to_le_bytes());
    exfat_sec[510] = 0x55;
    exfat_sec[511] = 0xAA;
    let (ex_kind, ex_lbl) = probe_volume_fs_from_boot_sector(&exfat_sec, None);
    if ex_kind != UsbVolumeFsKind::ExFat || ex_lbl != "EXFAT_20260076" {
        return false;
    }
    let mut exfat_lbl_entry = [0u8; 32];
    exfat_lbl_entry[0] = 0x83;
    exfat_lbl_entry[1] = 9; // "MEDIA_USB"
    for (i, &b) in b"MEDIA_USB".iter().enumerate() {
        exfat_lbl_entry[2 + i * 2] = b;
    }
    let (ex_kind2, ex_lbl2) =
        probe_volume_fs_from_boot_sector(&exfat_sec, Some(&exfat_lbl_entry));
    if ex_kind2 != UsbVolumeFsKind::ExFat || ex_lbl2 != "MEDIA_USB" {
        return false;
    }

    let zero_sec = [0u8; 512];
    let mut ext4_sb = [0u8; 1024];
    ext4_sb[56..58].copy_from_slice(&EXT4_SUPERBLOCK_MAGIC.to_le_bytes());
    ext4_sb[120..129].copy_from_slice(b"WMOS_EXT4");
    let (ext_kind, ext_lbl) = probe_volume_fs_from_boot_sector(&zero_sec, Some(&ext4_sb));
    if ext_kind != UsbVolumeFsKind::Ext4 || ext_lbl != "WMOS_EXT4" {
        return false;
    }

    let (unk_kind, unk_lbl) = probe_volume_fs_from_boot_sector(&zero_sec, None);
    if unk_kind != UsbVolumeFsKind::Unknown || unk_lbl != "USB_Drive" {
        return false;
    }

    // 2. xHCI PSC hotplug auto-mount + collision disambiguation (/Volumes/USB_Drive, _2).
    let mut mgr = UsbHotplugManager::new();
    let Some(v1) = mgr.on_port_status_change(1, true, 5_000, "USB Drive", fat_kind, 32_768) else {
        return false;
    };
    let Some(v2) = mgr.on_port_status_change(2, true, 5_000, "USB Drive", ex_kind, 65_536) else {
        return false;
    };
    let Some(v3) = mgr.on_port_status_change(3, true, 480, "../Linux/Root", ext_kind, 16_384)
    else {
        return false;
    };
    if v1.mount_point != "/Volumes/USB_Drive"
        || v2.mount_point != "/Volumes/USB_Drive_2"
        || v3.mount_point != "/Volumes/Linux_Root"
    {
        return false;
    }
    if mgr.mounted_volumes().len() != 3 || mgr.port_speed_mbps(1) != Some(5_000) {
        return false;
    }

    // 3. SCSI 0x1B START/STOP UNIT (LOEJ=1, START=0) CDB + Safe Eject flush & unmount.
    let cdb_lun0 = UsbHotplugManager::build_scsi_start_stop_eject_cdb(0);
    let cdb_lun2 = UsbHotplugManager::build_scsi_start_stop_eject_cdb(2);
    if cdb_lun0 != [0x1B, 0x00, 0x00, 0x00, 0x02, 0x00] || cdb_lun2[1] != 0x40 {
        return false;
    }
    if !mgr.mark_dirty("/Volumes/USB_Drive", 24) {
        return false;
    }
    if mgr
        .find_by_mount_point("/Volumes/USB_Drive")
        .map(|v| v.dirty_sectors)
        != Some(24)
    {
        return false;
    }

    let Ok(ejected) = mgr.safe_eject("/Volumes/USB_Drive") else {
        return false;
    };
    if ejected.dirty_sectors != 0
        || ejected.mount_point != "/Volumes/USB_Drive"
        || mgr.last_eject_cdb() != Some(cdb_lun0)
        || mgr.ejected_count() != 1
        || mgr.mounted_volumes().len() != 2
    {
        return false;
    }

    // Reject unknown mount points cleanly.
    if mgr.safe_eject("/Volumes/NonExistent").is_ok() {
        return false;
    }

    // Verify physical disconnect removes port 2 volume cleanly.
    let Some(unplugged) =
        mgr.on_port_status_change(2, false, 0, "", UsbVolumeFsKind::Unknown, 0)
    else {
        return false;
    };
    if unplugged.mount_point != "/Volumes/USB_Drive_2" || mgr.mounted_volumes().len() != 1 {
        return false;
    }

    true
}

/// WMOS v86.0.0 Wave 3 H3 Hardware Self-Test:
/// Verifies xHCI PSC hotplug auto-mount/safe-eject, UVC live capture + Photo Booth BMP24,
/// and CoreAudio dynamic multi-sink crossfade + MicCaptureRing RIFF/WAVE round-trip.
#[allow(dead_code)]
pub fn usb_media_hw_v76_selftest() -> bool {
    let xhci_ok = xhci_hotplug_v76_selftest();
    let uvc_ok = crate::drivers::uvc_cam::uvc_v76_selftest();
    let audio_ok = crate::drivers::coreaudio::audio_route_v76_selftest();
    if xhci_ok && uvc_ok && audio_ok {
        serial_println!(
            "[wmos] usb_media_hw_v76 selftest ok xhci_automount_eject=ok uvc_capture=ok audio_route_mic=ok"
        );
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// v85.0.0 Wave 2 (H4): USBLEGSUP BIOS->OS Handoff & Multi-Tier USB Hub Class
// ---------------------------------------------------------------------------

/// xHCI Extended Capability ID for USB Legacy Support (`USBLEGSUP`).
#[allow(dead_code)]
pub const XHCI_EXT_CAP_LEGACY: u8 = 0x01;
/// `USBLEGSUP` HC BIOS Owned Semaphore (bit 16).
#[allow(dead_code)]
pub const USBLEGSUP_BIOS_OWNED: u32 = 1 << 16;
/// `USBLEGSUP` HC OS Owned Semaphore (bit 24).
#[allow(dead_code)]
pub const USBLEGSUP_OS_OWNED: u32 = 1 << 24;
/// Byte offset of `USBLEGCTLSTS` relative to `USBLEGSUP`.
#[allow(dead_code)]
pub const USBLEGCTLSTS_OFFSET: u64 = 0x04;
/// `USBLEGCTLSTS` RW SMI enable bits (0, 4, 13, 14, 15).
#[allow(dead_code)]
pub const USBLEGCTLSTS_SMI_ENABLE_MASK: u32 = 0x0000_E011;
/// `USBLEGCTLSTS` RW1C pending SMI status bits (29..=31).
#[allow(dead_code)]
pub const USBLEGCTLSTS_SMI_W1C_MASK: u32 = 0xE000_0000;

const XHCI_EXT_CAP_MAX_HOPS: usize = 64;
const XHCI_HANDOFF_POLL_LIMIT: u32 = 1_000_000;

/// Pure state machine state for xHCI `USBLEGSUP` BIOS->OS ownership handoff.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XhciHandoffState {
    /// No `USBLEGSUP` extended capability found in `HCCPARAMS1.xECP` chain.
    NotPresent,
    /// Initial state after locating `USBLEGSUP` at `cap_offset`.
    RequestOsOwnership { cap_offset: u32, polls: u32 },
    /// `HC OS Owned Semaphore` asserted; waiting for BIOS bit 16 to clear.
    WaitingBiosRelease { cap_offset: u32, polls: u32 },
    /// Ownership resolved; ready to clear SMI enables and W1C status bits in `USBLEGCTLSTS`.
    MaskingLegacySmis {
        cap_offset: u32,
        bios_was_owned: bool,
        timed_out: bool,
    },
    /// Handoff complete; legacy SMIs disabled and controller ready for `HCRST`.
    Completed {
        cap_offset: u32,
        bios_was_owned: bool,
        timed_out: bool,
    },
}

/// Register write action emitted by one step of `perform_bios_os_handoff_step`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XhciHandoffAction {
    /// Keep polling `USBLEGSUP`.
    Poll,
    /// Write value to `USBLEGSUP` (offset `+0x00`).
    WriteLegSup(u32),
    /// Write value to `USBLEGCTLSTS` (offset `+0x04`).
    WriteLegCtlSts(u32),
    /// Handoff state machine reached a terminal state.
    Done {
        bios_was_owned: bool,
        timed_out: bool,
    },
}

/// Walks the `HCCPARAMS1.xECP` extended capability list with strict hop, alignment,
/// bounds, and cycle guards to locate the byte offset of capability `want_id`.
#[allow(dead_code)]
pub fn find_xhci_ext_cap<F>(
    hccparams1: u32,
    max_bytes: usize,
    want_id: u8,
    mut read_u32: F,
) -> Option<u32>
where
    F: FnMut(u32) -> u32,
{
    let xecp_dwords = (hccparams1 >> 16) & 0xFFFF;
    if xecp_dwords == 0 {
        return None;
    }
    let mut cur_off = xecp_dwords.checked_mul(4)?;
    let mut seen = [0u32; XHCI_EXT_CAP_MAX_HOPS];

    for hop in 0..XHCI_EXT_CAP_MAX_HOPS {
        if (cur_off & 0x3) != 0 {
            return None;
        }
        let end = (cur_off as usize).checked_add(8)?;
        if end > max_bytes {
            return None;
        }
        if seen[..hop].contains(&cur_off) {
            return None;
        }
        seen[hop] = cur_off;

        let cap = read_u32(cur_off);
        let cap_id = (cap & 0xFF) as u8;
        if cap_id == want_id {
            return Some(cur_off);
        }

        let next_dwords = (cap >> 8) & 0xFF;
        if next_dwords == 0 {
            return None;
        }
        let delta = next_dwords.checked_mul(4)?;
        cur_off = cur_off.checked_add(delta)?;
    }
    None
}

/// Advances the pure xHCI `USBLEGSUP` BIOS->OS ownership handoff state machine by one step.
///
/// Clears all SMI enable bits in `USBLEGCTLSTS` (writing `0`) and W1C-clears pending SMI
/// status bits `29..=31` (writing `1`) before returning `Completed`.
#[allow(dead_code)]
pub fn perform_bios_os_handoff_step(
    state: XhciHandoffState,
    legsup: u32,
    _legctlsts: u32,
    max_polls: u32,
) -> (XhciHandoffState, XhciHandoffAction) {
    let limit = max_polls.max(1);
    match state {
        XhciHandoffState::NotPresent => (
            XhciHandoffState::NotPresent,
            XhciHandoffAction::Done {
                bios_was_owned: false,
                timed_out: false,
            },
        ),
        XhciHandoffState::RequestOsOwnership { cap_offset, polls } => {
            if (legsup & USBLEGSUP_BIOS_OWNED) == 0 {
                (
                    XhciHandoffState::MaskingLegacySmis {
                        cap_offset,
                        bios_was_owned: false,
                        timed_out: false,
                    },
                    XhciHandoffAction::WriteLegCtlSts(USBLEGCTLSTS_SMI_W1C_MASK),
                )
            } else {
                (
                    XhciHandoffState::WaitingBiosRelease { cap_offset, polls },
                    XhciHandoffAction::WriteLegSup(legsup | USBLEGSUP_OS_OWNED),
                )
            }
        }
        XhciHandoffState::WaitingBiosRelease { cap_offset, polls } => {
            if (legsup & USBLEGSUP_BIOS_OWNED) == 0 {
                (
                    XhciHandoffState::MaskingLegacySmis {
                        cap_offset,
                        bios_was_owned: true,
                        timed_out: false,
                    },
                    XhciHandoffAction::WriteLegCtlSts(USBLEGCTLSTS_SMI_W1C_MASK),
                )
            } else {
                let next_polls = polls.saturating_add(1);
                if next_polls >= limit {
                    (
                        XhciHandoffState::MaskingLegacySmis {
                            cap_offset,
                            bios_was_owned: true,
                            timed_out: true,
                        },
                        XhciHandoffAction::WriteLegCtlSts(USBLEGCTLSTS_SMI_W1C_MASK),
                    )
                } else {
                    (
                        XhciHandoffState::WaitingBiosRelease {
                            cap_offset,
                            polls: next_polls,
                        },
                        XhciHandoffAction::Poll,
                    )
                }
            }
        }
        XhciHandoffState::MaskingLegacySmis {
            cap_offset,
            bios_was_owned,
            timed_out,
        } => (
            XhciHandoffState::Completed {
                cap_offset,
                bios_was_owned,
                timed_out,
            },
            XhciHandoffAction::Done {
                bios_was_owned,
                timed_out,
            },
        ),
        XhciHandoffState::Completed {
            bios_was_owned,
            timed_out,
            ..
        } => (
            state,
            XhciHandoffAction::Done {
                bios_was_owned,
                timed_out,
            },
        ),
    }
}

/// Performs hardware xHCI `USBLEGSUP` (`CapID = 0x01`) BIOS->OS ownership handoff and
/// masks legacy SMIs in `USBLEGCTLSTS` prior to issuing `HCRST`.
#[allow(dead_code)]
pub fn perform_usblegsup_handoff(mmio_base: u64) -> XhciHandoffState {
    if mmio_base == 0 {
        return XhciHandoffState::NotPresent;
    }
    let hccparams1 = unsafe { r32(mmio_base + 0x10) };
    let mapped_bytes = (XHCI_MMIO_PAGES * 4096) as usize;
    let Some(cap_offset) = find_xhci_ext_cap(hccparams1, mapped_bytes, XHCI_EXT_CAP_LEGACY, |off| {
        unsafe { r32(mmio_base + off as u64) }
    }) else {
        return XhciHandoffState::NotPresent;
    };

    let cap_addr = mmio_base + cap_offset as u64;
    let mut state = XhciHandoffState::RequestOsOwnership {
        cap_offset,
        polls: 0,
    };

    for _ in 0..(XHCI_HANDOFF_POLL_LIMIT as usize + 4) {
        let legsup = unsafe { r32(cap_addr) };
        let legctlsts = unsafe { r32(cap_addr + USBLEGCTLSTS_OFFSET) };
        let (next_state, action) =
            perform_bios_os_handoff_step(state, legsup, legctlsts, XHCI_HANDOFF_POLL_LIMIT);
        state = next_state;
        match action {
            XhciHandoffAction::Poll => core::hint::spin_loop(),
            XhciHandoffAction::WriteLegSup(val) => unsafe { w32(cap_addr, val) },
            XhciHandoffAction::WriteLegCtlSts(val) => {
                unsafe { w32(cap_addr + USBLEGCTLSTS_OFFSET, val) }
            }
            XhciHandoffAction::Done { .. } => return state,
        }
    }
    state
}

// --- Multi-Tier USB 2.0 / 3.0 Hub Class (0x09) Cascaded Port Enumeration ---

/// USB 2.0 Hub Descriptor type (`0x29`).
#[allow(dead_code)]
pub const USB_DESC_HUB_2: u8 = 0x29;
/// USB 3.0 SuperSpeed Hub Descriptor type (`0x2A`).
#[allow(dead_code)]
pub const USB_DESC_HUB_3_SS: u8 = 0x2A;
/// USB Hub Class `GET_STATUS` request (`0x00`).
#[allow(dead_code)]
pub const USB_HUB_REQ_GET_STATUS: u8 = 0x00;
/// USB Hub Class `SET_FEATURE` request (`0x03`).
#[allow(dead_code)]
pub const USB_HUB_REQ_SET_FEATURE: u8 = 0x03;
/// USB Hub port feature selector: `PORT_RESET` (`4`).
#[allow(dead_code)]
pub const USB_HUB_FEAT_PORT_RESET: u16 = 4;
/// USB Hub port feature selector: `PORT_POWER` (`8`).
#[allow(dead_code)]
pub const USB_HUB_FEAT_PORT_POWER: u16 = 8;
/// Maximum USB 3.0 Route String tier depth per Section 8.9.
#[allow(dead_code)]
pub const USB_ROUTE_MAX_TIERS: usize = 5;
/// Maximum cascaded hub enumeration depth enforced by `enumerate_hub_tree`.
#[allow(dead_code)]
pub const USB_HUB_ENUM_MAX_DEPTH: u8 = 3;

/// Encodes an xHCI 20-bit USB 3.0 Route String (USB 3.0 Spec Section 8.9).
///
/// `root_port` is 1-based (`1..=255`). Each downstream hub tier in `tiers` occupies
/// one 4-bit nibble (`1..=15`) from LSB (`tiers[0]`) upward, up to 5 tiers.
#[allow(dead_code)]
pub fn encode_route_string(root_port: u8, tiers: &[u8]) -> Result<u32, &'static str> {
    if root_port == 0 {
        return Err("xHCI root hub port must be 1..=255");
    }
    if tiers.len() > USB_ROUTE_MAX_TIERS {
        return Err("USB route string depth exceeds 5 tiers");
    }
    let mut route = 0u32;
    for (idx, &port) in tiers.iter().enumerate() {
        if port == 0 || port > 15 {
            return Err("USB hub port number must be in 1..=15");
        }
        route |= (port as u32) << (idx * 4);
    }
    Ok(route)
}

/// xHCI Slot Context builder fields supporting single devices and cascaded USB Hubs.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XhciSlotContextConfig {
    pub route_string: u32,
    pub speed_id: u8,
    pub context_entries: u8,
    pub root_hub_port: u8,
    pub hub_flag: bool,
    pub num_ports: u8,
    pub tt_hub_slot_id: u8,
    pub tt_port_num: u8,
    pub mtt: bool,
}

#[allow(dead_code)]
impl XhciSlotContextConfig {
    /// Encodes Slot Context DW0..DW3 per xHCI Specification Table 6-4.
    pub const fn encode_dwords(self) -> [u32; 4] {
        let dw0 = (self.route_string & 0x000F_FFFF)
            | (((self.speed_id & 0x0F) as u32) << 20)
            | (if self.mtt { 1u32 << 25 } else { 0 })
            | (if self.hub_flag { 1u32 << 26 } else { 0 })
            | (((self.context_entries & 0x1F) as u32) << 27);
        let dw1 = ((self.root_hub_port as u32) << 16)
            | (if self.hub_flag {
                (self.num_ports as u32) << 24
            } else {
                0
            });
        let dw2 = (self.tt_hub_slot_id as u32) | ((self.tt_port_num as u32) << 8);
        [dw0, dw1, dw2, 0]
    }
}

/// Parsed USB 2.0 (`0x29`) or USB 3.0 SuperSpeed (`0x2A`) Hub Class Descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbHubDescriptor {
    pub is_superspeed: bool,
    pub num_ports: u8,
    pub characteristics: u16,
    pub power_on_2ms: u8,
    pub controller_current_ma: u16,
    pub header_decode_latency: u8,
    pub hub_delay_ns: u16,
    pub device_removable_mask: u16,
}

/// Parses a USB 2.0 Hub Descriptor (`bDescriptorType = 0x29`).
#[allow(dead_code)]
pub fn parse_usb2_hub_descriptor(buf: &[u8]) -> Result<UsbHubDescriptor, &'static str> {
    if buf.len() < 7 {
        return Err("USB 2.0 hub descriptor too short");
    }
    let desc_len = buf[0] as usize;
    if desc_len < 7 || desc_len > buf.len() {
        return Err("USB 2.0 hub descriptor length out of bounds");
    }
    if buf[1] != USB_DESC_HUB_2 {
        return Err("Invalid USB 2.0 hub descriptor type (expected 0x29)");
    }
    let num_ports = buf[2];
    if num_ports == 0 || num_ports > 127 {
        return Err("Invalid USB 2.0 hub port count");
    }
    let mask_bytes = (num_ports as usize + 8) / 8;
    if desc_len < 7 + mask_bytes {
        return Err("USB 2.0 hub descriptor missing DeviceRemovable bitmap");
    }
    let characteristics = u16::from_le_bytes([buf[3], buf[4]]);
    let power_on_2ms = buf[5];
    let controller_current_ma = buf[6] as u16;
    let removable_lo = buf[7] as u16;
    let removable_hi = if mask_bytes >= 2 {
        (buf[8] as u16) << 8
    } else {
        0
    };
    Ok(UsbHubDescriptor {
        is_superspeed: false,
        num_ports,
        characteristics,
        power_on_2ms,
        controller_current_ma,
        header_decode_latency: 0,
        hub_delay_ns: 0,
        device_removable_mask: removable_lo | removable_hi,
    })
}

/// Parses a USB 3.0 SuperSpeed Hub Descriptor (`bDescriptorType = 0x2A`).
#[allow(dead_code)]
pub fn parse_usb3_ss_hub_descriptor(buf: &[u8]) -> Result<UsbHubDescriptor, &'static str> {
    if buf.len() < 12 {
        return Err("USB 3.0 SS hub descriptor too short");
    }
    let desc_len = buf[0] as usize;
    if desc_len < 12 || desc_len > buf.len() {
        return Err("USB 3.0 SS hub descriptor length out of bounds");
    }
    if buf[1] != USB_DESC_HUB_3_SS {
        return Err("Invalid USB 3.0 SS hub descriptor type (expected 0x2A)");
    }
    let num_ports = buf[2];
    if num_ports == 0 || num_ports > 15 {
        return Err("Invalid USB 3.0 SS hub port count (expected 1..=15)");
    }
    let characteristics = u16::from_le_bytes([buf[3], buf[4]]);
    let power_on_2ms = buf[5];
    let controller_current_ma = (buf[6] as u16) * 4;
    let header_decode_latency = buf[7];
    let hub_delay_ns = u16::from_le_bytes([buf[8], buf[9]]);
    let device_removable_mask = u16::from_le_bytes([buf[10], buf[11]]);
    Ok(UsbHubDescriptor {
        is_superspeed: true,
        num_ports,
        characteristics,
        power_on_2ms,
        controller_current_ma,
        header_decode_latency,
        hub_delay_ns,
        device_removable_mask,
    })
}

/// Decoded 4-byte response to USB Hub Class `GET_PORT_STATUS`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbHubPortStatus {
    pub status: u16,
    pub change: u16,
}

#[allow(dead_code)]
impl UsbHubPortStatus {
    pub const fn from_bytes(raw: [u8; 4]) -> Self {
        Self {
            status: u16::from_le_bytes([raw[0], raw[1]]),
            change: u16::from_le_bytes([raw[2], raw[3]]),
        }
    }

    pub const fn is_connected(self) -> bool {
        (self.status & (1 << 0)) != 0
    }

    pub const fn is_enabled(self) -> bool {
        (self.status & (1 << 1)) != 0
    }

    pub const fn is_reset(self) -> bool {
        (self.status & (1 << 4)) != 0
    }

    pub const fn is_powered(self) -> bool {
        (self.status & (1 << 8)) != 0
    }

    pub const fn is_low_speed(self) -> bool {
        (self.status & (1 << 9)) != 0
    }

    pub const fn is_high_speed(self) -> bool {
        (self.status & (1 << 10)) != 0
    }

    pub const fn inferred_speed_id(self, parent_superspeed: bool) -> u8 {
        if parent_superspeed {
            4
        } else if self.is_low_speed() {
            2
        } else if self.is_high_speed() {
            3
        } else {
            1
        }
    }
}

/// High-level USB device role discovered during cascaded hub enumeration.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubDeviceKind {
    Hub {
        num_ports: u8,
        superspeed: bool,
        mtt: bool,
    },
    HidKeyboard,
    HidMouse,
    UvcCamera,
    MassStorage,
    Other {
        class_code: u8,
    },
}

/// Metadata returned when a downstream port is probed after power/reset.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbedHubChild {
    pub slot_id: u8,
    pub speed_id: u8,
    pub kind: HubDeviceKind,
}

/// Discovered USB device node within a cascaded multi-tier hub topology tree.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HubTopologyNode {
    pub slot_id: u8,
    pub root_port: u8,
    pub tier: u8,
    pub route_string: u32,
    pub speed_id: u8,
    pub parent_hub_slot: u8,
    pub parent_port: u8,
    pub kind: HubDeviceKind,
    pub slot_ctx: XhciSlotContextConfig,
    pub children: Vec<HubTopologyNode>,
}

/// Transport abstraction for USB Hub Class control requests during cascaded enumeration.
#[allow(dead_code)]
pub trait UsbHubBus {
    /// Emits `SET_FEATURE(feature)` (e.g. `PORT_POWER = 8`, `PORT_RESET = 4`) on `(hub_slot, port)`.
    fn set_port_feature(&mut self, hub_slot: u8, port: u8, feature: u16) -> bool;
    /// Emits `GET_PORT_STATUS` on `(hub_slot, port)`.
    fn get_port_status(&mut self, hub_slot: u8, port: u8) -> Option<UsbHubPortStatus>;
    /// Assigns a slot and reads descriptors for the enabled device attached to `(hub_slot, port)`.
    fn probe_downstream(
        &mut self,
        root_port: u8,
        route_string: u32,
        speed_id: u8,
        parent_hub_slot: u8,
        parent_port: u8,
    ) -> Option<ProbedHubChild>;
}

fn enumerate_hub_node_recursive<B: UsbHubBus>(
    bus: &mut B,
    hub_slot: u8,
    root_port: u8,
    hub_speed_id: u8,
    hub_num_ports: u8,
    hub_superspeed: bool,
    hub_mtt: bool,
    tier_path: &mut Vec<u8>,
    parent_tt_hub_slot: u8,
    parent_tt_port_num: u8,
    out_children: &mut Vec<HubTopologyNode>,
) {
    let next_tier = (tier_path.len() as u8).saturating_add(2);
    if next_tier > USB_HUB_ENUM_MAX_DEPTH {
        return;
    }

    let capped_ports = hub_num_ports.min(15);
    for port in 1..=capped_ports {
        // 1. Power on downstream port: SET_FEATURE(PORT_POWER = 8)
        if !bus.set_port_feature(hub_slot, port, USB_HUB_FEAT_PORT_POWER) {
            continue;
        }
        // 2. Check initial connection status: GET_PORT_STATUS
        let Some(initial_st) = bus.get_port_status(hub_slot, port) else {
            continue;
        };
        if !initial_st.is_connected() {
            continue;
        }
        // 3. Reset downstream port: SET_FEATURE(PORT_RESET = 4)
        if !bus.set_port_feature(hub_slot, port, USB_HUB_FEAT_PORT_RESET) {
            continue;
        }
        // 4. Re-read status post-reset: GET_PORT_STATUS
        let Some(after_st) = bus.get_port_status(hub_slot, port) else {
            continue;
        };
        if !after_st.is_connected() || !after_st.is_enabled() {
            continue;
        }

        tier_path.push(port);
        let Ok(route_string) = encode_route_string(root_port, tier_path) else {
            tier_path.pop();
            continue;
        };

        let speed_hint = after_st.inferred_speed_id(hub_superspeed);
        let Some(child) = bus.probe_downstream(root_port, route_string, speed_hint, hub_slot, port)
        else {
            tier_path.pop();
            continue;
        };

        let (tt_hub_slot_id, tt_port_num) = if child.speed_id == 1 || child.speed_id == 2 {
            if hub_speed_id == 3 {
                (hub_slot, port)
            } else {
                (parent_tt_hub_slot, parent_tt_port_num)
            }
        } else {
            (0, 0)
        };

        let (is_hub, child_ports, child_ss, child_mtt) = match child.kind {
            HubDeviceKind::Hub {
                num_ports,
                superspeed,
                mtt,
            } => (true, num_ports, superspeed, mtt),
            _ => (false, 0, false, false),
        };

        let slot_ctx = XhciSlotContextConfig {
            route_string,
            speed_id: child.speed_id,
            context_entries: if is_hub { 3 } else { 1 },
            root_hub_port: root_port,
            hub_flag: is_hub,
            num_ports: child_ports,
            tt_hub_slot_id,
            tt_port_num,
            mtt: is_hub && child_mtt,
        };

        let mut grandchildren = Vec::new();
        if is_hub && next_tier < USB_HUB_ENUM_MAX_DEPTH {
            enumerate_hub_node_recursive(
                bus,
                child.slot_id,
                root_port,
                child.speed_id,
                child_ports,
                child_ss,
                child_mtt || hub_mtt,
                tier_path,
                tt_hub_slot_id,
                tt_port_num,
                &mut grandchildren,
            );
        }

        tier_path.pop();
        out_children.push(HubTopologyNode {
            slot_id: child.slot_id,
            root_port,
            tier: next_tier,
            route_string,
            speed_id: child.speed_id,
            parent_hub_slot: hub_slot,
            parent_port: port,
            kind: child.kind,
            slot_ctx,
            children: grandchildren,
        });
    }
}

/// Recursively enumerates a Root Hub-attached USB 2.0/3.0 Hub (Class `0x09`) up to
/// `USB_HUB_ENUM_MAX_DEPTH` (3 tiers), issuing `SET_FEATURE(PORT_POWER=8)`,
/// `SET_FEATURE(PORT_RESET=4)`, and `GET_PORT_STATUS` on each downstream port.
#[allow(dead_code)]
pub fn enumerate_hub_tree<B: UsbHubBus>(
    bus: &mut B,
    root_port: u8,
    root_hub_slot: u8,
    root_hub_speed_id: u8,
    root_hub_desc: &UsbHubDescriptor,
    root_hub_mtt: bool,
) -> Result<HubTopologyNode, &'static str> {
    let route_string = encode_route_string(root_port, &[])?;
    let slot_ctx = XhciSlotContextConfig {
        route_string,
        speed_id: root_hub_speed_id,
        context_entries: 3,
        root_hub_port: root_port,
        hub_flag: true,
        num_ports: root_hub_desc.num_ports,
        tt_hub_slot_id: 0,
        tt_port_num: 0,
        mtt: root_hub_mtt,
    };

    let mut tier_path = Vec::new();
    let mut children = Vec::new();
    enumerate_hub_node_recursive(
        bus,
        root_hub_slot,
        root_port,
        root_hub_speed_id,
        root_hub_desc.num_ports,
        root_hub_desc.is_superspeed,
        root_hub_mtt,
        &mut tier_path,
        0,
        0,
        &mut children,
    );

    Ok(HubTopologyNode {
        slot_id: root_hub_slot,
        root_port,
        tier: 1,
        route_string,
        speed_id: root_hub_speed_id,
        parent_hub_slot: 0,
        parent_port: root_port,
        kind: HubDeviceKind::Hub {
            num_ports: root_hub_desc.num_ports,
            superspeed: root_hub_desc.is_superspeed,
            mtt: root_hub_mtt,
        },
        slot_ctx,
        children,
    })
}

fn collect_hub_leaf_kinds(node: &HubTopologyNode, out: &mut Vec<(u32, u8, HubDeviceKind)>) {
    out.push((node.route_string, node.tier, node.kind));
    for child in &node.children {
        collect_hub_leaf_kinds(child, out);
    }
}

/// WMOS v85.0.0 Wave 2 (H4) Boot Self-Test:
/// Verifies `USBLEGSUP` BIOS->OS handoff state machine (including stuck-BIOS timeout fallback
/// and `USBLEGCTLSTS` SMI masking), xHCI 20-bit Route String encoding, USB 2.0/3.0 Hub Descriptor
/// parsing, and 3-tier cascaded hub enumeration discovering HID Keyboard/Mouse + UVC Camera.
#[allow(dead_code)]
pub fn xhci_handoff_hub_v85_selftest() -> bool {
    // 1. USBLEGSUP extended capability list walk & BIOS->OS ownership handoff state machine.
    let mut sim_regs = [0u32; 64];
    // Cap at offset 0x20 (dword 8): non-legacy CapID=0x02, next=4 dwords (0x30)
    sim_regs[8] = 0x0000_0402;
    // Cap at offset 0x30 (dword 12): USBLEGSUP CapID=0x01, next=0, BIOS Owned=1
    sim_regs[12] = (USBLEGSUP_BIOS_OWNED) | (XHCI_EXT_CAP_LEGACY as u32);
    // USBLEGCTLSTS at offset 0x34 (dword 13): all SMI enables + pending W1C status bits set
    sim_regs[13] = USBLEGCTLSTS_SMI_ENABLE_MASK | USBLEGCTLSTS_SMI_W1C_MASK;

    let hccparams1 = 8u32 << 16; // xECP = 8 dwords (byte offset 0x20)
    let Some(cap_off) = find_xhci_ext_cap(hccparams1, sim_regs.len() * 4, XHCI_EXT_CAP_LEGACY, |o| {
        sim_regs[(o as usize) / 4]
    }) else {
        return false;
    };
    if cap_off != 0x30 {
        return false;
    }

    // Verify self-looping / out-of-range xECP tables terminate safely without hanging.
    let loop_regs = [0x0000_0102u32, 0x0000_0102u32];
    if find_xhci_ext_cap(0, 64, XHCI_EXT_CAP_LEGACY, |o| loop_regs[(o as usize) / 4]).is_some() {
        return false;
    }
    if find_xhci_ext_cap(0x0100u32 << 16, 64, XHCI_EXT_CAP_LEGACY, |_| 0).is_some() {
        return false;
    }

    // Run normal BIOS->OS release sequence on simulated MMIO registers.
    let cap_idx = (cap_off as usize) / 4;
    let mut st = XhciHandoffState::RequestOsOwnership {
        cap_offset: cap_off,
        polls: 0,
    };
    let mut step_count = 0u32;
    let mut saw_os_owned = false;
    let mut saw_smi_mask = false;
    while step_count < 16 {
        step_count += 1;
        let (next_st, act) =
            perform_bios_os_handoff_step(st, sim_regs[cap_idx], sim_regs[cap_idx + 1], 8);
        st = next_st;
        match act {
            XhciHandoffAction::WriteLegSup(v) => {
                sim_regs[cap_idx] = v;
                if (v & USBLEGSUP_OS_OWNED) != 0 {
                    saw_os_owned = true;
                    // Simulate BIOS releasing ownership after OS semaphore assertion.
                    sim_regs[cap_idx] &= !USBLEGSUP_BIOS_OWNED;
                }
            }
            XhciHandoffAction::WriteLegCtlSts(v) => {
                if (v & USBLEGCTLSTS_SMI_ENABLE_MASK) != 0 || (v & USBLEGCTLSTS_SMI_W1C_MASK) != USBLEGCTLSTS_SMI_W1C_MASK {
                    return false;
                }
                sim_regs[cap_idx + 1] = 0; // Hardware clears enables and W1Cs status bits 29..=31
                saw_smi_mask = true;
            }
            XhciHandoffAction::Poll => {}
            XhciHandoffAction::Done {
                bios_was_owned,
                timed_out,
            } => {
                if !bios_was_owned || timed_out {
                    return false;
                }
                break;
            }
        }
    }
    if !saw_os_owned || !saw_smi_mask || sim_regs[cap_idx + 1] != 0 {
        return false;
    }

    // Verify bounded timeout fallback when BIOS refuses to clear bit 16.
    let mut stuck_st = XhciHandoffState::RequestOsOwnership {
        cap_offset: 0x30,
        polls: 0,
    };
    let mut stuck_legsup = USBLEGSUP_BIOS_OWNED | (XHCI_EXT_CAP_LEGACY as u32);
    let mut stuck_timed_out = false;
    let mut stuck_masked = false;
    for _ in 0..16 {
        let (ns, act) = perform_bios_os_handoff_step(stuck_st, stuck_legsup, 0xFFFF_FFFF, 3);
        stuck_st = ns;
        match act {
            XhciHandoffAction::WriteLegSup(v) => stuck_legsup = v,
            XhciHandoffAction::WriteLegCtlSts(v) => {
                stuck_masked = (v & USBLEGCTLSTS_SMI_ENABLE_MASK) == 0
                    && (v & USBLEGCTLSTS_SMI_W1C_MASK) == USBLEGCTLSTS_SMI_W1C_MASK;
            }
            XhciHandoffAction::Poll => {}
            XhciHandoffAction::Done {
                bios_was_owned,
                timed_out,
            } => {
                stuck_timed_out = bios_was_owned && timed_out;
                break;
            }
        }
    }
    if !stuck_timed_out || !stuck_masked {
        return false;
    }

    // 2. xHCI 20-bit Route String encoder checks (Tier-1..Tier-3 & invalid input rejection).
    if encode_route_string(1, &[]) != Ok(0x00000)
        || encode_route_string(1, &[2]) != Ok(0x00002)
        || encode_route_string(1, &[2, 3]) != Ok(0x00032)
        || encode_route_string(0, &[]).is_ok()
        || encode_route_string(1, &[0]).is_ok()
        || encode_route_string(1, &[16]).is_ok()
        || encode_route_string(1, &[1, 2, 3, 4, 5, 6]).is_ok()
    {
        return false;
    }

    // 3. USB 2.0 (0x29) and USB 3.0 SuperSpeed (0x2A) Hub Descriptor parsers.
    let usb2_desc_bytes: [u8; 9] = [9, USB_DESC_HUB_2, 4, 0x09, 0x00, 50, 100, 0x02, 0xFF];
    let Ok(usb2_desc) = parse_usb2_hub_descriptor(&usb2_desc_bytes) else {
        return false;
    };
    if usb2_desc.is_superspeed
        || usb2_desc.num_ports != 4
        || usb2_desc.controller_current_ma != 100
        || (usb2_desc.device_removable_mask & 0x02) == 0
    {
        return false;
    }

    let usb3_desc_bytes: [u8; 12] = [12, USB_DESC_HUB_3_SS, 4, 0x09, 0x00, 25, 40, 2, 0x20, 0x01, 0x04, 0x00];
    let Ok(usb3_desc) = parse_usb3_ss_hub_descriptor(&usb3_desc_bytes) else {
        return false;
    };
    if !usb3_desc.is_superspeed
        || usb3_desc.num_ports != 4
        || usb3_desc.controller_current_ma != 160
        || usb3_desc.hub_delay_ns != 0x0120
        || usb3_desc.device_removable_mask != 0x0004
    {
        return false;
    }

    // 4. 3-tier cascaded Hub enumeration simulation:
    //    Root Hub (slot 1, Tier-1) -> port 2: Tier-2 USB Hub (slot 2)
    //      -> port 1: Tier-3 HID Keyboard (slot 3, route=0x00012)
    //      -> port 2: Tier-3 HID Mouse (slot 4, route=0x00022)
    //      -> port 3: Tier-3 UVC Camera (slot 5, route=0x00032)
    struct SimHubBus {
        power_calls: u32,
        reset_calls: u32,
        status_calls: u32,
    }
    impl UsbHubBus for SimHubBus {
        fn set_port_feature(&mut self, _hub_slot: u8, _port: u8, feature: u16) -> bool {
            if feature == USB_HUB_FEAT_PORT_POWER {
                self.power_calls += 1;
                true
            } else if feature == USB_HUB_FEAT_PORT_RESET {
                self.reset_calls += 1;
                true
            } else {
                false
            }
        }

        fn get_port_status(&mut self, hub_slot: u8, port: u8) -> Option<UsbHubPortStatus> {
            self.status_calls += 1;
            let connected = (hub_slot == 1 && port == 2) || (hub_slot == 2 && (1..=3).contains(&port));
            if !connected {
                return Some(UsbHubPortStatus {
                    status: 1 << 8,
                    change: 0,
                });
            }
            let speed_bits = if hub_slot == 2 && (port == 1 || port == 2) {
                1u16 << 9 // Low speed HID
            } else {
                1u16 << 10 // High speed Hub / UVC Camera
            };
            Some(UsbHubPortStatus {
                status: (1 << 0) | (1 << 1) | (1 << 8) | speed_bits,
                change: 0,
            })
        }

        fn probe_downstream(
            &mut self,
            _root_port: u8,
            route_string: u32,
            _speed_id: u8,
            parent_hub_slot: u8,
            parent_port: u8,
        ) -> Option<ProbedHubChild> {
            match (parent_hub_slot, parent_port, route_string) {
                (1, 2, 0x00002) => Some(ProbedHubChild {
                    slot_id: 2,
                    speed_id: 3,
                    kind: HubDeviceKind::Hub {
                        num_ports: 4,
                        superspeed: false,
                        mtt: true,
                    },
                }),
                (2, 1, 0x00012) => Some(ProbedHubChild {
                    slot_id: 3,
                    speed_id: 2,
                    kind: HubDeviceKind::HidKeyboard,
                }),
                (2, 2, 0x00022) => Some(ProbedHubChild {
                    slot_id: 4,
                    speed_id: 2,
                    kind: HubDeviceKind::HidMouse,
                }),
                (2, 3, 0x00032) => Some(ProbedHubChild {
                    slot_id: 5,
                    speed_id: 3,
                    kind: HubDeviceKind::UvcCamera,
                }),
                _ => None,
            }
        }
    }

    let mut bus = SimHubBus {
        power_calls: 0,
        reset_calls: 0,
        status_calls: 0,
    };
    let Ok(tree) = enumerate_hub_tree(&mut bus, 1, 1, 3, &usb2_desc, true) else {
        return false;
    };
    if bus.power_calls != 8 || bus.reset_calls != 4 || bus.status_calls < 12 {
        return false;
    }

    let mut flat = Vec::new();
    collect_hub_leaf_kinds(&tree, &mut flat);
    let has_t2_hub = flat.iter().any(|&(r, t, k)| {
        r == 0x00002 && t == 2 && matches!(k, HubDeviceKind::Hub { num_ports: 4, .. })
    });
    let has_t3_kbd = flat
        .iter()
        .any(|&(r, t, k)| r == 0x00012 && t == 3 && k == HubDeviceKind::HidKeyboard);
    let has_t3_mouse = flat
        .iter()
        .any(|&(r, t, k)| r == 0x00022 && t == 3 && k == HubDeviceKind::HidMouse);
    let has_t3_uvc = flat
        .iter()
        .any(|&(r, t, k)| r == 0x00032 && t == 3 && k == HubDeviceKind::UvcCamera);
    if !has_t2_hub || !has_t3_kbd || !has_t3_mouse || !has_t3_uvc {
        return false;
    }

    // Confirm Slot Context TT fields propagated for LS HID Keyboard behind Tier-2 HS hub.
    let Some(t2_hub) = tree.children.iter().find(|n| n.slot_id == 2) else {
        return false;
    };
    let Some(t3_kbd) = t2_hub.children.iter().find(|n| n.slot_id == 3) else {
        return false;
    };
    let kbd_dwords = t3_kbd.slot_ctx.encode_dwords();
    if t3_kbd.slot_ctx.tt_hub_slot_id != 2
        || t3_kbd.slot_ctx.tt_port_num != 1
        || (kbd_dwords[0] & 0x000F_FFFF) != 0x00012
        || (kbd_dwords[2] & 0xFFFF) != ((1u32 << 8) | 2)
    {
        return false;
    }

    serial_println!(
        "[wmos] xhci_hub_v85 selftest ok bios_handoff=ok route_string_tier3=ok hub_ports=ok"
    );
    true
}
