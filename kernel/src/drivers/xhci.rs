//! PCIe USB 3.0 eXtensible Host Controller Interface (xHCI) driver (`class=0x0C, subclass=0x03, prog_if=0x30`).
//!
//! Performs full controller reset, DCBAA/Command Ring/Event Ring initialization,
//! `NO_OP` command completion self-test, Root Hub port reset & speed detection,
//! USB device + configuration descriptor enumeration, and live **USB HID Boot Protocol**
//! Keyboard & Mouse Interrupt IN Transfer Ring polling for real bare-metal PCs.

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
