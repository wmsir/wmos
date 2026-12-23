//! Pure-Rust `#![no_std]` VirtIO-MMIO v2 MicroVM Device Model & Shared-Memory Chrome Surface.
//!
//! Provides:
//! - Virtual 16550A COM1 UART (`0x3F8..=0x3FF`) with DLAB baud divisor latch, TX/RX FIFOs,
//!   loopback support, bounded TX capture ring, and optional `[microvm]` serial log forwarding.
//! - Authentic VirtIO 1.2 MMIO v2 transport (`MagicValue = 0x7472_6976`, `Version = 2`,
//!   `VendorID = 0x574D_4F53`) hosting VirtIO-Blk (`device_id = 2`, GPA `0xD000_0000`, IRQ 5)
//!   and VirtIO-Net (`device_id = 1`, GPA `0xD000_1000`, IRQ 6) over real split virtqueues.
//! - Shared-memory Chrome framebuffer header/pixels (`0xE000_0000`, `"WMFB"`) and 64-entry SPSC
//!   lock-free input ring with 4 x 256-byte URL navigation mailbox (`0xE100_0000`, `"WMIN"`).

#![allow(dead_code)]

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem::size_of;
use core::sync::atomic::{fence, Ordering};

use crate::gfx::color::Color;
use crate::gfx::fb::Framebuffer;
use crate::mem::{pmm, vmm};

/// Virtual 16550A COM1 I/O port range.
pub const UART_COM1_BASE: u16 = 0x3F8;
pub const UART_COM1_END: u16 = 0x3FF;
const UART_LSR_DR: u8 = 0x01;
const UART_LSR_THRE: u8 = 0x20;
const UART_LSR_TEMT: u8 = 0x40;
const UART_LSR_TX_IDLE: u8 = UART_LSR_THRE | UART_LSR_TEMT;
const UART_LCR_DLAB: u8 = 0x80;
const UART_MCR_LOOPBACK: u8 = 0x10;
const UART_MSR_CTS_DSR_DCD: u8 = 0xB0;
const UART_BASE_BAUD: u32 = 115_200;
const UART_TX_RING_CAP: usize = 16 * 1024;
const UART_RX_FIFO_CAP: usize = 256;
const UART_LINE_CAP: usize = 256;

/// VirtIO 1.2 MMIO v2 identification and layout constants.
pub const VIRTIO_MMIO_MAGIC: u32 = 0x7472_6976; // "virt"
pub const VIRTIO_MMIO_VERSION: u32 = 2;
pub const VIRTIO_MMIO_VENDOR_WMOS: u32 = 0x574D_4F53; // "WMOS"
pub const VIRTIO_DEV_NET: u32 = 1;
pub const VIRTIO_DEV_BLK: u32 = 2;
pub const VIRTIO_DEV_CONSOLE: u32 = 3;
pub const VIRTIO_MMIO_SIZE: u64 = 0x1000;
pub const VIRTIO_MMIO_QUEUE_NUM_MAX: u32 = 64;
pub const VIRTIO_BLK_GPA: u64 = 0xD000_0000;
pub const VIRTIO_BLK_IRQ: u32 = 5;
pub const VIRTIO_NET_GPA: u64 = 0xD000_1000;
pub const VIRTIO_NET_IRQ: u32 = 6;
pub const VIRTIO_AUX_GPA: u64 = 0xD000_2000;
pub const VIRTIO_AUX_IRQ: u32 = 7;

/// VirtIO-MMIO v2 register offsets (VirtIO 1.2 §4.2.2).
pub const MMIO_REG_MAGIC_VALUE: u64 = 0x000;
pub const MMIO_REG_VERSION: u64 = 0x004;
pub const MMIO_REG_DEVICE_ID: u64 = 0x008;
pub const MMIO_REG_VENDOR_ID: u64 = 0x00C;
pub const MMIO_REG_DEVICE_FEATURES: u64 = 0x010;
pub const MMIO_REG_DEVICE_FEATURES_SEL: u64 = 0x014;
pub const MMIO_REG_DRIVER_FEATURES: u64 = 0x020;
pub const MMIO_REG_DRIVER_FEATURES_SEL: u64 = 0x024;
pub const MMIO_REG_QUEUE_SEL: u64 = 0x030;
pub const MMIO_REG_QUEUE_NUM_MAX: u64 = 0x034;
pub const MMIO_REG_QUEUE_NUM: u64 = 0x038;
pub const MMIO_REG_QUEUE_READY: u64 = 0x044;
pub const MMIO_REG_QUEUE_NOTIFY: u64 = 0x050;
pub const MMIO_REG_INTERRUPT_STATUS: u64 = 0x060;
pub const MMIO_REG_INTERRUPT_ACK: u64 = 0x064;
pub const MMIO_REG_STATUS: u64 = 0x070;
pub const MMIO_REG_QUEUE_DESC_LOW: u64 = 0x080;
pub const MMIO_REG_QUEUE_DESC_HIGH: u64 = 0x084;
pub const MMIO_REG_QUEUE_DRIVER_LOW: u64 = 0x090;
pub const MMIO_REG_QUEUE_DRIVER_HIGH: u64 = 0x094;
pub const MMIO_REG_QUEUE_DEVICE_LOW: u64 = 0x0A0;
pub const MMIO_REG_QUEUE_DEVICE_HIGH: u64 = 0x0A4;
pub const MMIO_REG_CONFIG_GEN: u64 = 0x0FC;
pub const MMIO_REG_CONFIG_BASE: u64 = 0x100;
const MMIO_CONFIG_LEN: usize = 256;

/// VirtIO feature flags & split virtqueue descriptor flags.
pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;
pub const VIRTIO_BLK_F_RO: u64 = 1 << 5;
pub const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;
pub const VIRTIO_NET_F_MAC: u64 = 1 << 5;
pub const VIRTIO_NET_F_STATUS: u64 = 1 << 16;
pub const VIRTIO_NET_S_LINK_UP: u16 = 1;
pub const VIRTIO_NET_HDR_LEN: usize = 12;
pub const VIRTIO_BLK_T_IN: u32 = 0;
pub const VIRTIO_BLK_T_OUT: u32 = 1;
pub const VIRTIO_BLK_T_FLUSH: u32 = 4;
pub const VIRTIO_BLK_S_OK: u8 = 0;
pub const VIRTIO_BLK_S_IOERR: u8 = 1;
pub const VIRTIO_BLK_S_UNSUPP: u8 = 2;
const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;
const MAX_VIRTQUEUES: usize = 2;
const MAX_NET_TX_QUEUE: usize = 64;
const MAX_ETH_FRAME_LEN: usize = 2048;

/// Shared-memory Chrome framebuffer & input ring constants.
pub const SHARED_FB_GPA: u64 = 0xE000_0000;
pub const SHARED_INPUT_GPA: u64 = 0xE100_0000;
pub const SHARED_FB_MAGIC: u32 = 0x574D_4642; // "WMFB"
pub const SHARED_FB_VERSION: u32 = 1;
pub const SHARED_FB_MAX_WIDTH: u32 = 1024;
pub const SHARED_FB_MAX_HEIGHT: u32 = 768;
pub const SHARED_INPUT_MAGIC: u32 = 0x574D_494E; // "WMIN"
pub const SHARED_INPUT_VERSION: u32 = 2;
pub const SHARED_INPUT_RING_CAP: usize = 64;
pub const SHARED_URL_MAILBOX_CAP: usize = 256;
pub const SHARED_URL_SLOTS: usize = 4;
pub const SHARED_MAILBOX_CAP: usize = 256;
pub const SHARED_CLIPBOARD_DIR_HOST_TO_GUEST: u32 = 0;
pub const SHARED_CLIPBOARD_DIR_GUEST_TO_HOST: u32 = 1;
pub const SHARED_MOUSE_RIGHT_CLICK: u32 = 0;
pub const SHARED_MOUSE_RIGHT_DOWN: u32 = 1;
pub const SHARED_MOUSE_RIGHT_UP: u32 = 2;
pub const SHARED_AUDIO_MUTE: u32 = 0;
pub const SHARED_AUDIO_UNMUTE: u32 = 1;
pub const SHARED_AUDIO_SET_VOLUME: u32 = 2;

/// `SharedFbHeader::chrome_state` values.
pub const CHROME_STATE_BOOTING: u32 = 0;
pub const CHROME_STATE_READY: u32 = 1;
pub const CHROME_STATE_NAVIGATING: u32 = 2;
pub const CHROME_STATE_CRASHED: u32 = 3;

/// `SharedInputEvent::kind` discriminants (protocol v1 + v2).
pub const INPUT_EV_MOUSE_MOVE: u32 = 1;
pub const INPUT_EV_MOUSE_DOWN: u32 = 2;
pub const INPUT_EV_MOUSE_UP: u32 = 3;
pub const INPUT_EV_MOUSE_WHEEL: u32 = 4;
pub const INPUT_EV_KEY_CHAR: u32 = 5;
pub const INPUT_EV_KEY_SPECIAL: u32 = 6;
pub const INPUT_EV_NAVIGATE_URL: u32 = 7;
pub const INPUT_EV_IME_UTF8: u32 = 8;
pub const INPUT_EV_CLIPBOARD_SYNC: u32 = 9;
pub const INPUT_EV_MOUSE_RIGHT: u32 = 10;
pub const INPUT_EV_AUDIO_CTL: u32 = 11;

/// High-level lifecycle state of the guest Linux Chromium/Chrome instance.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromeState {
    Booting = CHROME_STATE_BOOTING,
    Ready = CHROME_STATE_READY,
    Navigating = CHROME_STATE_NAVIGATING,
    Crashed = CHROME_STATE_CRASHED,
}

impl ChromeState {
    pub fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            CHROME_STATE_BOOTING => Some(Self::Booting),
            CHROME_STATE_READY => Some(Self::Ready),
            CHROME_STATE_NAVIGATING => Some(Self::Navigating),
            CHROME_STATE_CRASHED => Some(Self::Crashed),
            _ => None,
        }
    }
}

/// Virtual 16550A COM1 UART (`0x3F8..=0x3FF`) for guest Linux serial console I/O.
pub struct VirtualUart16550 {
    ier: u8,
    fcr: u8,
    lcr: u8,
    mcr: u8,
    scr: u8,
    dll: u8,
    dlm: u8,
    rx_fifo: VecDeque<u8>,
    tx_ring: Vec<u8>,
    line_buf: Vec<u8>,
    forward_serial: bool,
}

impl Default for VirtualUart16550 {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualUart16550 {
    /// Creates a reset 16550A UART configured to 115200 baud, 8N1, with `[microvm]` forwarding enabled.
    pub fn new() -> Self {
        Self {
            ier: 0,
            fcr: 0,
            lcr: 0x03,
            mcr: 0,
            scr: 0,
            dll: 0x01,
            dlm: 0x00,
            rx_fifo: VecDeque::new(),
            tx_ring: Vec::new(),
            line_buf: Vec::new(),
            forward_serial: true,
        }
    }

    /// Controls whether completed guest console lines are forwarded to WMOS COM1 as `[microvm] ...`.
    pub fn set_forward_serial(&mut self, enabled: bool) {
        self.forward_serial = enabled;
    }

    /// Returns the latched 16-bit baud divisor (`DLM:DLL`).
    pub fn baud_divisor(&self) -> u16 {
        ((self.dlm as u16) << 8) | (self.dll as u16)
    }

    /// Returns the effective baud rate derived from `115200 / divisor`.
    pub fn baud_rate(&self) -> u32 {
        let div = self.baud_divisor().max(1) as u32;
        UART_BASE_BAUD / div
    }

    /// Enqueues one byte into the guest RX FIFO (returns `false` when full).
    pub fn push_rx_byte(&mut self, byte: u8) -> bool {
        if self.rx_fifo.len() >= UART_RX_FIFO_CAP {
            return false;
        }
        self.rx_fifo.push_back(byte);
        true
    }

    /// Enqueues a byte slice into the guest RX FIFO, returning the number accepted.
    pub fn push_rx_bytes(&mut self, bytes: &[u8]) -> usize {
        let mut accepted = 0;
        for &b in bytes {
            if !self.push_rx_byte(b) {
                break;
            }
            accepted += 1;
        }
        accepted
    }

    /// Handles a guest `IN` instruction on COM1 port `0x3F8..=0x3FF`.
    pub fn read_port(&mut self, port: u16) -> u8 {
        if !(UART_COM1_BASE..=UART_COM1_END).contains(&port) {
            return 0xFF;
        }
        let dlab = (self.lcr & UART_LCR_DLAB) != 0;
        match port - UART_COM1_BASE {
            0 => {
                if dlab {
                    self.dll
                } else {
                    self.rx_fifo.pop_front().unwrap_or(0)
                }
            }
            1 => {
                if dlab {
                    self.dlm
                } else {
                    self.ier
                }
            }
            2 => {
                let fifo_bits = if (self.fcr & 0x01) != 0 { 0xC0 } else { 0x00 };
                let int_id = if (self.ier & 0x01) != 0 && !self.rx_fifo.is_empty() {
                    0x04
                } else if (self.ier & 0x02) != 0 {
                    0x02
                } else {
                    0x01
                };
                fifo_bits | int_id
            }
            3 => self.lcr,
            4 => self.mcr,
            5 => {
                let mut lsr = UART_LSR_TX_IDLE;
                if !self.rx_fifo.is_empty() {
                    lsr |= UART_LSR_DR;
                }
                lsr
            }
            6 => UART_MSR_CTS_DSR_DCD,
            7 => self.scr,
            _ => 0xFF,
        }
    }

    /// Handles a guest `OUT` instruction on COM1 port `0x3F8..=0x3FF`.
    pub fn write_port(&mut self, port: u16, val: u8) {
        if !(UART_COM1_BASE..=UART_COM1_END).contains(&port) {
            return;
        }
        let dlab = (self.lcr & UART_LCR_DLAB) != 0;
        match port - UART_COM1_BASE {
            0 => {
                if dlab {
                    self.dll = val;
                } else if (self.mcr & UART_MCR_LOOPBACK) != 0 {
                    let _ = self.push_rx_byte(val);
                } else {
                    self.record_tx_byte(val);
                }
            }
            1 => {
                if dlab {
                    self.dlm = val;
                } else {
                    self.ier = val;
                }
            }
            2 => {
                self.fcr = val;
                if (val & 0x02) != 0 {
                    self.rx_fifo.clear();
                }
                if (val & 0x04) != 0 {
                    self.line_buf.clear();
                }
            }
            3 => self.lcr = val,
            4 => self.mcr = val,
            5 | 6 => {}
            7 => self.scr = val,
            _ => {}
        }
    }

    /// Returns the captured guest TX console bytes (bounded to 16 KiB).
    pub fn tx_bytes(&self) -> &[u8] {
        &self.tx_ring
    }

    /// Returns up to `max_lines` of the latest non-empty trimmed guest console lines.
    pub fn recent_lines(&self, max_lines: usize) -> Vec<String> {
        if max_lines == 0 {
            return Vec::new();
        }
        let mut lines = Vec::new();
        for raw in self.tx_ring.split(|&b| b == b'\n') {
            let line = String::from_utf8_lossy(raw);
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                lines.push(String::from(trimmed));
            }
        }
        if lines.len() > max_lines {
            let drop_n = lines.len() - max_lines;
            lines.drain(0..drop_n);
        }
        lines
    }

    /// Clears captured TX bytes and the pending line accumulator.
    pub fn clear_tx(&mut self) {
        self.tx_ring.clear();
        self.line_buf.clear();
    }

    /// Flushes any partial line currently buffered without waiting for a trailing newline.
    pub fn flush_pending(&mut self) {
        self.flush_line();
    }

    /// Returns the number of unread bytes waiting in the RX FIFO.
    pub fn rx_len(&self) -> usize {
        self.rx_fifo.len()
    }

    fn record_tx_byte(&mut self, byte: u8) {
        if self.tx_ring.len() >= UART_TX_RING_CAP {
            let drop_n = UART_TX_RING_CAP / 2;
            self.tx_ring.drain(0..drop_n);
        }
        self.tx_ring.push(byte);

        if byte == b'\n' {
            self.flush_line();
        } else if byte != b'\r' {
            self.line_buf.push(byte);
            if self.line_buf.len() >= UART_LINE_CAP {
                self.flush_line();
            }
        }
    }

    fn flush_line(&mut self) {
        if self.line_buf.is_empty() {
            return;
        }
        if self.forward_serial {
            let text = core::str::from_utf8(&self.line_buf).unwrap_or("<non-utf8>");
            crate::serial_println!("[microvm] {}", text);
        }
        self.line_buf.clear();
    }
}

/// Per-queue split virtqueue state configured via VirtIO-MMIO v2 registers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VirtqueueState {
    pub num: u32,
    pub ready: bool,
    pub desc_addr: u64,
    pub driver_addr: u64,
    pub device_addr: u64,
    pub last_avail_idx: u16,
    pub used_idx: u16,
}

#[derive(Clone, Copy)]
struct SplitDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

/// Authentic VirtIO 1.2 MMIO v2 device hosting either VirtIO-Blk or VirtIO-Net.
const BLK_EXTENT_CACHE_SECTORS: usize = 64;
const BLK_EXTENT_MAX_CHUNK_SECTORS: u64 = 128;

/// Maps a guest-relative sector offset into a `(phys_lba, avail_sectors)` slice within coalesced host extents.
///
/// Returned `avail_sectors` is clamped to `max_sectors` and `BLK_EXTENT_MAX_CHUNK_SECTORS` (`128`).
pub fn map_extent_read(
    extents: &[(u64, u64)],
    guest_sector: u64,
    max_sectors: u64,
) -> Option<(u64, u64)> {
    if max_sectors == 0 {
        return None;
    }
    let mut logical_base: u64 = 0;
    for &(lba_start, sec_count) in extents {
        if sec_count == 0 {
            continue;
        }
        let logical_end = logical_base.saturating_add(sec_count);
        if guest_sector >= logical_base && guest_sector < logical_end {
            let delta = guest_sector - logical_base;
            let phys_lba = lba_start.checked_add(delta)?;
            let avail = (sec_count - delta)
                .min(max_sectors)
                .min(BLK_EXTENT_MAX_CHUNK_SECTORS);
            return Some((phys_lba, avail));
        }
        logical_base = logical_end;
    }
    None
}

enum BlkBackend {
    Memory(Vec<u8>),
    HostExtents {
        bus: crate::drivers::block::BlockBus,
        extents: Vec<(u64, u64)>,
        total_bytes: u64,
        cache_lba: u64,
        cache_valid_sectors: usize,
        cache_data: Vec<u8>,
    },
}

impl BlkBackend {
    fn total_bytes(&self) -> u64 {
        match self {
            BlkBackend::Memory(buf) => buf.len() as u64,
            BlkBackend::HostExtents { total_bytes, .. } => *total_bytes,
        }
    }

    fn is_read_only(&self) -> bool {
        matches!(self, BlkBackend::HostExtents { .. })
    }

    fn read_at(&mut self, offset: u64, dst: &mut [u8]) -> Result<(), &'static str> {
        let len = dst.len() as u64;
        let end = offset.checked_add(len).ok_or("blk read overflow")?;
        if end > self.total_bytes() {
            return Err("blk read out of range");
        }
        if dst.is_empty() {
            return Ok(());
        }
        match self {
            BlkBackend::Memory(buf) => {
                dst.copy_from_slice(&buf[offset as usize..end as usize]);
                Ok(())
            }
            BlkBackend::HostExtents {
                bus,
                extents,
                cache_lba,
                cache_valid_sectors,
                cache_data,
                ..
            } => {
                let mut cur_off = offset;
                let mut dst_pos = 0usize;
                let mut rem = dst.len();
                while rem > 0 {
                    let guest_sec = cur_off / 512;
                    let sec_in_off = (cur_off % 512) as usize;
                    let need_secs = (rem + sec_in_off).div_ceil(512) as u64;
                    let (phys_lba, avail_secs) =
                        map_extent_read(extents, guest_sec, need_secs)
                            .ok_or("blk extent map out of range")?;

                    let cache_end_lba = cache_lba.saturating_add(*cache_valid_sectors as u64);
                    let in_cache = *cache_valid_sectors > 0
                        && phys_lba >= *cache_lba
                        && phys_lba < cache_end_lba;

                    if !in_cache {
                        let fetch_secs = avail_secs.min(BLK_EXTENT_CACHE_SECTORS as u64).max(1);
                        let fetch_bytes = (fetch_secs as usize) * 512;
                        if cache_data.len() < fetch_bytes {
                            cache_data.resize(fetch_bytes, 0);
                        }
                        crate::drivers::block::read_bus_sectors(
                            *bus,
                            phys_lba,
                            fetch_secs as u16,
                            &mut cache_data[..fetch_bytes],
                        )?;
                        *cache_lba = phys_lba;
                        *cache_valid_sectors = fetch_secs as usize;
                    }

                    let rel_sec = (phys_lba - *cache_lba) as usize;
                    let rel_byte = rel_sec * 512 + sec_in_off;
                    let avail_cache_secs = (*cache_valid_sectors - rel_sec) as u64;
                    let usable_secs = avail_cache_secs.min(avail_secs);
                    let usable_bytes = (usable_secs as usize * 512).saturating_sub(sec_in_off);
                    let take = rem.min(usable_bytes);
                    if take == 0 {
                        return Err("blk zero-progress read");
                    }
                    dst[dst_pos..dst_pos + take]
                        .copy_from_slice(&cache_data[rel_byte..rel_byte + take]);
                    cur_off += take as u64;
                    dst_pos += take;
                    rem -= take;
                }
                Ok(())
            }
        }
    }
}

pub struct VirtioMmioDevice {
    base_gpa: u64,
    irq: u32,
    device_id: u32,
    device_features: u64,
    device_features_sel: u32,
    driver_features: u64,
    driver_features_sel: u32,
    queue_sel: u32,
    queues: [VirtqueueState; MAX_VIRTQUEUES],
    interrupt_status: u32,
    status: u32,
    config_gen: u32,
    config: [u8; MMIO_CONFIG_LEN],
    pending_notify: Option<u16>,
    blk_backend: BlkBackend,
    net_tx_outbox: VecDeque<Vec<u8>>,
}

/// Abstract paged guest physical memory access used by VirtIO split-virtqueue processors.
pub trait GuestMemoryAccess {
    fn read_bytes(&self, gpa: u64, buf: &mut [u8]) -> Result<(), &'static str>;
    fn write_bytes(&mut self, gpa: u64, data: &[u8]) -> Result<(), &'static str>;
}

impl VirtioMmioDevice {
    /// Creates a VirtIO-Blk (`device_id = 2`) MMIO v2 device backed by `disk_image`.
    pub fn new_blk(base_gpa: u64, irq: u32, disk_image: Vec<u8>) -> Self {
        let capacity_sectors = (disk_image.len() / 512) as u64;
        let mut config = [0u8; MMIO_CONFIG_LEN];
        config[0..8].copy_from_slice(&capacity_sectors.to_le_bytes());

        Self {
            base_gpa,
            irq,
            device_id: VIRTIO_DEV_BLK,
            device_features: VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_FLUSH,
            device_features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            queues: [VirtqueueState::default(); MAX_VIRTQUEUES],
            interrupt_status: 0,
            status: 0,
            config_gen: 0,
            config,
            pending_notify: None,
            blk_backend: BlkBackend::Memory(disk_image),
            net_tx_outbox: VecDeque::new(),
        }
    }

    /// Creates a read-only VirtIO-Blk (`device_id = 2`) MMIO v2 device streaming directly from host FAT32 extents.
    pub fn new_blk_extents(
        base_gpa: u64,
        irq: u32,
        bus: crate::drivers::block::BlockBus,
        extents: Vec<(u64, u64)>,
        total_bytes: u64,
    ) -> Self {
        let capacity_sectors = total_bytes / 512;
        let mut config = [0u8; MMIO_CONFIG_LEN];
        config[0..8].copy_from_slice(&capacity_sectors.to_le_bytes());

        Self {
            base_gpa,
            irq,
            device_id: VIRTIO_DEV_BLK,
            device_features: VIRTIO_F_VERSION_1 | VIRTIO_BLK_F_RO | VIRTIO_BLK_F_FLUSH,
            device_features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            queues: [VirtqueueState::default(); MAX_VIRTQUEUES],
            interrupt_status: 0,
            status: 0,
            config_gen: 0,
            config,
            pending_notify: None,
            blk_backend: BlkBackend::HostExtents {
                bus,
                extents,
                total_bytes,
                cache_lba: u64::MAX,
                cache_valid_sectors: 0,
                cache_data: Vec::new(),
            },
            net_tx_outbox: VecDeque::new(),
        }
    }

    /// Creates a VirtIO-Net (`device_id = 1`) MMIO v2 device exposing `mac` with link up.
    pub fn new_net(base_gpa: u64, irq: u32, mac: [u8; 6]) -> Self {
        let mut config = [0u8; MMIO_CONFIG_LEN];
        config[0..6].copy_from_slice(&mac);
        config[6..8].copy_from_slice(&VIRTIO_NET_S_LINK_UP.to_le_bytes());

        Self {
            base_gpa,
            irq,
            device_id: VIRTIO_DEV_NET,
            device_features: VIRTIO_F_VERSION_1 | VIRTIO_NET_F_MAC | VIRTIO_NET_F_STATUS,
            device_features_sel: 0,
            driver_features: 0,
            driver_features_sel: 0,
            queue_sel: 0,
            queues: [VirtqueueState::default(); MAX_VIRTQUEUES],
            interrupt_status: 0,
            status: 0,
            config_gen: 0,
            config,
            pending_notify: None,
            blk_backend: BlkBackend::Memory(Vec::new()),
            net_tx_outbox: VecDeque::new(),
        }
    }

    pub fn base_gpa(&self) -> u64 {
        self.base_gpa
    }

    pub fn irq(&self) -> u32 {
        self.irq
    }

    pub fn device_id(&self) -> u32 {
        self.device_id
    }

    pub fn interrupt_status(&self) -> u32 {
        self.interrupt_status
    }

    pub fn status(&self) -> u32 {
        self.status
    }

    pub fn take_pending_notify(&mut self) -> Option<u16> {
        self.pending_notify.take()
    }

    pub fn queue_state(&self, index: usize) -> Option<VirtqueueState> {
        self.queues.get(index).copied()
    }

    pub fn is_read_only(&self) -> bool {
        self.blk_backend.is_read_only()
    }

    pub fn blk_total_bytes(&self) -> u64 {
        self.blk_backend.total_bytes()
    }

    pub fn disk_bytes(&self) -> &[u8] {
        match &self.blk_backend {
            BlkBackend::Memory(buf) => buf.as_slice(),
            BlkBackend::HostExtents { .. } => &[],
        }
    }

    /// Pops the oldest Ethernet frame transmitted by the guest Linux `eth0` driver.
    pub fn pop_net_tx_frame(&mut self) -> Option<Vec<u8>> {
        self.net_tx_outbox.pop_front()
    }

    /// Handles a 32-bit MMIO register read at byte offset `offset` within the 4 KiB device page.
    pub fn mmio_read(&self, offset: u64) -> u32 {
        if offset >= MMIO_REG_CONFIG_BASE {
            let rel = (offset - MMIO_REG_CONFIG_BASE) as usize;
            if rel >= MMIO_CONFIG_LEN {
                return 0;
            }
            let mut bytes = [0u8; 4];
            for (i, b) in bytes.iter_mut().enumerate() {
                if let Some(&src) = self.config.get(rel + i) {
                    *b = src;
                }
            }
            return u32::from_le_bytes(bytes);
        }

        match offset {
            MMIO_REG_MAGIC_VALUE => VIRTIO_MMIO_MAGIC,
            MMIO_REG_VERSION => VIRTIO_MMIO_VERSION,
            MMIO_REG_DEVICE_ID => self.device_id,
            MMIO_REG_VENDOR_ID => VIRTIO_MMIO_VENDOR_WMOS,
            MMIO_REG_DEVICE_FEATURES => {
                if self.device_features_sel == 0 {
                    self.device_features as u32
                } else if self.device_features_sel == 1 {
                    (self.device_features >> 32) as u32
                } else {
                    0
                }
            }
            MMIO_REG_QUEUE_NUM_MAX => {
                if (self.queue_sel as usize) < MAX_VIRTQUEUES {
                    VIRTIO_MMIO_QUEUE_NUM_MAX
                } else {
                    0
                }
            }
            MMIO_REG_QUEUE_READY => self
                .queues
                .get(self.queue_sel as usize)
                .map_or(0, |q| if q.ready { 1 } else { 0 }),
            MMIO_REG_INTERRUPT_STATUS => self.interrupt_status,
            MMIO_REG_STATUS => self.status,
            MMIO_REG_CONFIG_GEN => self.config_gen,
            _ => 0,
        }
    }

    /// Handles a 32-bit MMIO register write at byte offset `offset` within the 4 KiB device page.
    pub fn mmio_write(&mut self, offset: u64, val: u32) {
        if offset >= MMIO_REG_CONFIG_BASE {
            let rel = (offset - MMIO_REG_CONFIG_BASE) as usize;
            let bytes = val.to_le_bytes();
            for (i, &b) in bytes.iter().enumerate() {
                if let Some(dst) = self.config.get_mut(rel + i) {
                    *dst = b;
                }
            }
            self.config_gen = self.config_gen.wrapping_add(1);
            return;
        }

        match offset {
            MMIO_REG_DEVICE_FEATURES_SEL => self.device_features_sel = val,
            MMIO_REG_DRIVER_FEATURES => {
                if self.driver_features_sel == 0 {
                    self.driver_features =
                        (self.driver_features & 0xFFFF_FFFF_0000_0000) | (val as u64);
                } else if self.driver_features_sel == 1 {
                    self.driver_features =
                        (self.driver_features & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            MMIO_REG_DRIVER_FEATURES_SEL => self.driver_features_sel = val,
            MMIO_REG_QUEUE_SEL => self.queue_sel = val,
            MMIO_REG_QUEUE_NUM => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.num = val.min(VIRTIO_MMIO_QUEUE_NUM_MAX);
                }
            }
            MMIO_REG_QUEUE_READY => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.ready = (val & 1) != 0;
                }
            }
            MMIO_REG_QUEUE_NOTIFY => {
                self.pending_notify = Some(val as u16);
            }
            MMIO_REG_INTERRUPT_ACK => {
                self.interrupt_status &= !val;
            }
            MMIO_REG_STATUS => {
                if val == 0 {
                    self.reset();
                } else {
                    self.status = val;
                }
            }
            MMIO_REG_QUEUE_DESC_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.desc_addr = (q.desc_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            MMIO_REG_QUEUE_DESC_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.desc_addr = (q.desc_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            MMIO_REG_QUEUE_DRIVER_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.driver_addr = (q.driver_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            MMIO_REG_QUEUE_DRIVER_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.driver_addr = (q.driver_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            MMIO_REG_QUEUE_DEVICE_LOW => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.device_addr = (q.device_addr & 0xFFFF_FFFF_0000_0000) | (val as u64);
                }
            }
            MMIO_REG_QUEUE_DEVICE_HIGH => {
                if let Some(q) = self.queues.get_mut(self.queue_sel as usize) {
                    q.device_addr = (q.device_addr & 0x0000_0000_FFFF_FFFF) | ((val as u64) << 32);
                }
            }
            _ => {}
        }
    }

    /// Processes all pending split-virtqueue requests on VirtIO-Blk queue 0 against `guest_ram`.
    pub fn process_blk_queue(&mut self, guest_ram: &mut [u8]) -> usize {
        if self.device_id != VIRTIO_DEV_BLK {
            return 0;
        }
        let q_init = self.queues[0];
        if !q_init.ready || q_init.num == 0 || q_init.num > VIRTIO_MMIO_QUEUE_NUM_MAX {
            return 0;
        }

        let Some(avail_idx) = guest_read_u16(guest_ram, q_init.driver_addr + 2) else {
            return 0;
        };

        let mut processed = 0usize;
        let mut last_avail = q_init.last_avail_idx;
        let mut used_idx = q_init.used_idx;

        while last_avail != avail_idx {
            let slot = (last_avail as u32 % q_init.num) as u64;
            let Some(head) = guest_read_u16(guest_ram, q_init.driver_addr + 4 + slot * 2) else {
                break;
            };
            let chain = read_desc_chain(guest_ram, q_init.desc_addr, q_init.num, head);
            let used_len = self.handle_blk_chain(guest_ram, &chain);

            if !push_used_elem(
                guest_ram,
                q_init.device_addr,
                q_init.num,
                &mut used_idx,
                head as u32,
                used_len,
            ) {
                break;
            }
            last_avail = last_avail.wrapping_add(1);
            processed += 1;
        }

        self.queues[0].last_avail_idx = last_avail;
        self.queues[0].used_idx = used_idx;
        if processed > 0 {
            self.interrupt_status |= 0x01;
        }
        processed
    }

    /// Processes all pending VirtIO-Net TX frames on queue 1, queueing Ethernet frames in the outbox.
    pub fn process_net_tx(&mut self, guest_ram: &mut [u8]) -> usize {
        if self.device_id != VIRTIO_DEV_NET {
            return 0;
        }
        let q_init = self.queues[1];
        if !q_init.ready || q_init.num == 0 || q_init.num > VIRTIO_MMIO_QUEUE_NUM_MAX {
            return 0;
        }

        let Some(avail_idx) = guest_read_u16(guest_ram, q_init.driver_addr + 2) else {
            return 0;
        };

        let mut processed = 0usize;
        let mut last_avail = q_init.last_avail_idx;
        let mut used_idx = q_init.used_idx;

        while last_avail != avail_idx {
            let slot = (last_avail as u32 % q_init.num) as u64;
            let Some(head) = guest_read_u16(guest_ram, q_init.driver_addr + 4 + slot * 2) else {
                break;
            };
            let chain = read_desc_chain(guest_ram, q_init.desc_addr, q_init.num, head);
            let mut pkt = Vec::new();
            let mut valid = !chain.is_empty();

            for desc in &chain {
                if (desc.flags & VIRTQ_DESC_F_WRITE) != 0 {
                    continue;
                }
                let Some(slice) = guest_read_slice(guest_ram, desc.addr, desc.len as usize) else {
                    valid = false;
                    break;
                };
                if pkt.len().saturating_add(slice.len()) > VIRTIO_NET_HDR_LEN + MAX_ETH_FRAME_LEN {
                    valid = false;
                    break;
                }
                pkt.extend_from_slice(slice);
            }

            if valid && pkt.len() > VIRTIO_NET_HDR_LEN {
                let frame = pkt[VIRTIO_NET_HDR_LEN..].to_vec();
                if self.net_tx_outbox.len() >= MAX_NET_TX_QUEUE {
                    self.net_tx_outbox.pop_front();
                }
                self.net_tx_outbox.push_back(frame);
            }

            if !push_used_elem(
                guest_ram,
                q_init.device_addr,
                q_init.num,
                &mut used_idx,
                head as u32,
                0,
            ) {
                break;
            }
            last_avail = last_avail.wrapping_add(1);
            processed += 1;
        }

        self.queues[1].last_avail_idx = last_avail;
        self.queues[1].used_idx = used_idx;
        if processed > 0 {
            self.interrupt_status |= 0x01;
        }
        processed
    }

    /// Injects an incoming Ethernet frame with a 12-byte `virtio_net_hdr_v1` into RX queue 0.
    pub fn inject_net_rx(&mut self, guest_ram: &mut [u8], frame: &[u8]) -> bool {
        if self.device_id != VIRTIO_DEV_NET || frame.is_empty() || frame.len() > MAX_ETH_FRAME_LEN {
            return false;
        }
        let q = self.queues[0];
        if !q.ready || q.num == 0 || q.num > VIRTIO_MMIO_QUEUE_NUM_MAX {
            return false;
        }

        let Some(avail_idx) = guest_read_u16(guest_ram, q.driver_addr + 2) else {
            return false;
        };
        if q.last_avail_idx == avail_idx {
            return false;
        }
        let slot = (q.last_avail_idx as u32 % q.num) as u64;
        let Some(head) = guest_read_u16(guest_ram, q.driver_addr + 4 + slot * 2) else {
            return false;
        };
        let chain = read_desc_chain(guest_ram, q.desc_addr, q.num, head);

        let total_len = VIRTIO_NET_HDR_LEN + frame.len();
        let mut writable_cap = 0usize;
        for desc in &chain {
            if (desc.flags & VIRTQ_DESC_F_WRITE) != 0 {
                writable_cap = writable_cap.saturating_add(desc.len as usize);
            }
        }
        if writable_cap < total_len {
            return false;
        }

        let mut hdr = [0u8; VIRTIO_NET_HDR_LEN];
        hdr[10..12].copy_from_slice(&1u16.to_le_bytes()); // num_buffers = 1

        let mut cursor = 0usize;
        for desc in &chain {
            if (desc.flags & VIRTQ_DESC_F_WRITE) == 0 || cursor >= total_len {
                continue;
            }
            let take = (desc.len as usize).min(total_len - cursor);
            let Some(dst) = guest_write_slice(guest_ram, desc.addr, take) else {
                return false;
            };
            for (i, slot_byte) in dst.iter_mut().enumerate() {
                let pos = cursor + i;
                *slot_byte = if pos < VIRTIO_NET_HDR_LEN {
                    hdr[pos]
                } else {
                    frame[pos - VIRTIO_NET_HDR_LEN]
                };
            }
            cursor += take;
        }

        let mut used_idx = q.used_idx;
        if !push_used_elem(
            guest_ram,
            q.device_addr,
            q.num,
            &mut used_idx,
            head as u32,
            total_len as u32,
        ) {
            return false;
        }
        self.queues[0].last_avail_idx = q.last_avail_idx.wrapping_add(1);
        self.queues[0].used_idx = used_idx;
        self.interrupt_status |= 0x01;
        true
    }

    /// Processes pending VirtIO-Blk queue 0 requests through a paged guest physical memory backend.
    pub fn process_blk_queue_mem<M: GuestMemoryAccess>(&mut self, mem: &mut M) -> usize {
        if self.device_id != VIRTIO_DEV_BLK {
            return 0;
        }
        let q = self.queues[0];
        if !q.ready || q.num == 0 || q.num > VIRTIO_MMIO_QUEUE_NUM_MAX {
            return 0;
        }
        let Some(avail_idx) = guest_read_u16_mem(mem, q.driver_addr + 2) else {
            return 0;
        };

        let mut processed = 0usize;
        let mut last_avail = q.last_avail_idx;
        let mut used_idx = q.used_idx;

        while last_avail != avail_idx {
            let slot = (last_avail as u32 % q.num) as u64;
            let Some(head) = guest_read_u16_mem(mem, q.driver_addr + 4 + slot * 2) else {
                break;
            };
            let chain = read_desc_chain_mem(mem, q.desc_addr, q.num, head);
            let used_len = self.handle_blk_chain_mem(mem, &chain);
            if !push_used_elem_mem(mem, q.device_addr, q.num, &mut used_idx, head as u32, used_len) {
                break;
            }
            last_avail = last_avail.wrapping_add(1);
            processed += 1;
        }

        self.queues[0].last_avail_idx = last_avail;
        self.queues[0].used_idx = used_idx;
        if processed > 0 {
            self.interrupt_status |= 0x01;
        }
        processed
    }

    /// Processes pending VirtIO-Net TX queue 1 frames through a paged guest physical memory backend.
    pub fn process_net_tx_mem<M: GuestMemoryAccess>(&mut self, mem: &mut M) -> usize {
        if self.device_id != VIRTIO_DEV_NET {
            return 0;
        }
        let q = self.queues[1];
        if !q.ready || q.num == 0 || q.num > VIRTIO_MMIO_QUEUE_NUM_MAX {
            return 0;
        }
        let Some(avail_idx) = guest_read_u16_mem(mem, q.driver_addr + 2) else {
            return 0;
        };

        let mut processed = 0usize;
        let mut last_avail = q.last_avail_idx;
        let mut used_idx = q.used_idx;

        while last_avail != avail_idx {
            let slot = (last_avail as u32 % q.num) as u64;
            let Some(head) = guest_read_u16_mem(mem, q.driver_addr + 4 + slot * 2) else {
                break;
            };
            let chain = read_desc_chain_mem(mem, q.desc_addr, q.num, head);
            let mut pkt = Vec::new();
            let mut valid = !chain.is_empty();
            for desc in &chain {
                if (desc.flags & VIRTQ_DESC_F_WRITE) != 0 {
                    continue;
                }
                let len = desc.len as usize;
                if pkt.len().saturating_add(len) > VIRTIO_NET_HDR_LEN + MAX_ETH_FRAME_LEN {
                    valid = false;
                    break;
                }
                let start = pkt.len();
                pkt.resize(start + len, 0);
                if mem.read_bytes(desc.addr, &mut pkt[start..start + len]).is_err() {
                    valid = false;
                    break;
                }
            }
            if valid && pkt.len() > VIRTIO_NET_HDR_LEN {
                let frame = pkt[VIRTIO_NET_HDR_LEN..].to_vec();
                if self.net_tx_outbox.len() >= MAX_NET_TX_QUEUE {
                    self.net_tx_outbox.pop_front();
                }
                self.net_tx_outbox.push_back(frame);
            }
            if !push_used_elem_mem(mem, q.device_addr, q.num, &mut used_idx, head as u32, 0) {
                break;
            }
            last_avail = last_avail.wrapping_add(1);
            processed += 1;
        }

        self.queues[1].last_avail_idx = last_avail;
        self.queues[1].used_idx = used_idx;
        if processed > 0 {
            self.interrupt_status |= 0x01;
        }
        processed
    }

    /// Non-mutating check returning `true` when VirtIO-Net RX queue 0 has at least one available buffer.
    pub fn has_net_rx_avail<M: GuestMemoryAccess>(&self, mem: &M) -> bool {
        if self.device_id != VIRTIO_DEV_NET {
            return false;
        }
        let q = self.queues[0];
        if !q.ready || q.num == 0 || q.num > VIRTIO_MMIO_QUEUE_NUM_MAX {
            return false;
        }
        let Some(avail_idx) = guest_read_u16_mem(mem, q.driver_addr + 2) else {
            return false;
        };
        q.last_avail_idx != avail_idx
    }

    /// Injects an incoming Ethernet frame with a 12-byte `virtio_net_hdr_v1` into RX queue 0
    /// through a paged [`GuestMemoryAccess`] backend.
    pub fn inject_net_rx_mem<M: GuestMemoryAccess>(&mut self, mem: &mut M, frame: &[u8]) -> bool {
        if self.device_id != VIRTIO_DEV_NET || frame.is_empty() || frame.len() > MAX_ETH_FRAME_LEN {
            return false;
        }
        let q = self.queues[0];
        if !q.ready || q.num == 0 || q.num > VIRTIO_MMIO_QUEUE_NUM_MAX {
            return false;
        }

        let Some(avail_idx) = guest_read_u16_mem(mem, q.driver_addr + 2) else {
            return false;
        };
        if q.last_avail_idx == avail_idx {
            return false;
        }
        let slot = (q.last_avail_idx as u32 % q.num) as u64;
        let Some(head) = guest_read_u16_mem(mem, q.driver_addr + 4 + slot * 2) else {
            return false;
        };
        let chain = read_desc_chain_mem(mem, q.desc_addr, q.num, head);

        let total_len = VIRTIO_NET_HDR_LEN + frame.len();
        let mut writable_cap = 0usize;
        for desc in &chain {
            if (desc.flags & VIRTQ_DESC_F_WRITE) != 0 {
                writable_cap = writable_cap.saturating_add(desc.len as usize);
            }
        }
        if writable_cap < total_len {
            return false;
        }

        let mut pkt = [0u8; VIRTIO_NET_HDR_LEN + MAX_ETH_FRAME_LEN];
        pkt[10..12].copy_from_slice(&1u16.to_le_bytes()); // num_buffers = 1
        pkt[VIRTIO_NET_HDR_LEN..total_len].copy_from_slice(frame);

        let mut cursor = 0usize;
        for desc in &chain {
            if (desc.flags & VIRTQ_DESC_F_WRITE) == 0 || cursor >= total_len {
                continue;
            }
            let take = (desc.len as usize).min(total_len - cursor);
            if mem.write_bytes(desc.addr, &pkt[cursor..cursor + take]).is_err() {
                return false;
            }
            cursor += take;
        }

        let mut used_idx = q.used_idx;
        if !push_used_elem_mem(mem, q.device_addr, q.num, &mut used_idx, head as u32, total_len as u32) {
            return false;
        }
        self.queues[0].last_avail_idx = q.last_avail_idx.wrapping_add(1);
        self.queues[0].used_idx = used_idx;
        self.interrupt_status |= 0x01;
        true
    }

    fn handle_blk_chain_mem<M: GuestMemoryAccess>(
        &mut self,
        mem: &mut M,
        chain: &[SplitDesc],
    ) -> u32 {
        if chain.len() < 2 || chain[0].len < 16 {
            return 0;
        }
        let mut hdr = [0u8; 16];
        if mem.read_bytes(chain[0].addr, &mut hdr).is_err() {
            return 0;
        }
        let req_type = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let sector = u64::from_le_bytes([
            hdr[8], hdr[9], hdr[10], hdr[11], hdr[12], hdr[13], hdr[14], hdr[15],
        ]);
        let status_desc = chain[chain.len() - 1];
        if (status_desc.flags & VIRTQ_DESC_F_WRITE) == 0 || status_desc.len < 1 {
            return 0;
        }
        let data_descs = &chain[1..chain.len() - 1];

        let (status, bytes_written) = match req_type {
            VIRTIO_BLK_T_IN => {
                let mut disk_off = match sector.checked_mul(512) {
                    Some(v) => v,
                    None => {
                        let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
                        return 1;
                    }
                };
                let mut written = 0u32;
                let mut st = VIRTIO_BLK_S_OK;
                let mut tmp = [0u8; 4096];
                for desc in data_descs {
                    if (desc.flags & VIRTQ_DESC_F_WRITE) == 0 {
                        st = VIRTIO_BLK_S_IOERR;
                        break;
                    }
                    let len = desc.len as usize;
                    let Some(end) = disk_off.checked_add(len as u64) else {
                        st = VIRTIO_BLK_S_IOERR;
                        break;
                    };
                    if end > self.blk_backend.total_bytes() {
                        st = VIRTIO_BLK_S_IOERR;
                        break;
                    }
                    let mut rem = len;
                    let mut desc_off = 0usize;
                    while rem > 0 {
                        let take = rem.min(tmp.len());
                        if self.blk_backend.read_at(disk_off + desc_off as u64, &mut tmp[..take]).is_err()
                            || mem.write_bytes(desc.addr + desc_off as u64, &tmp[..take]).is_err()
                        {
                            st = VIRTIO_BLK_S_IOERR;
                            break;
                        }
                        desc_off += take;
                        rem -= take;
                    }
                    if st != VIRTIO_BLK_S_OK {
                        break;
                    }
                    disk_off = end;
                    written = written.saturating_add(len as u32);
                }
                (st, written)
            }
            VIRTIO_BLK_T_OUT => {
                if self.blk_backend.is_read_only() {
                    (VIRTIO_BLK_S_IOERR, 0)
                } else if let BlkBackend::Memory(ref mut buf) = self.blk_backend {
                    let mut disk_off = match (sector as usize).checked_mul(512) {
                        Some(v) => v,
                        None => {
                            let _ = mem.write_bytes(status_desc.addr, &[VIRTIO_BLK_S_IOERR]);
                            return 1;
                        }
                    };
                    let mut st = VIRTIO_BLK_S_OK;
                    for desc in data_descs {
                        let len = desc.len as usize;
                        let Some(end) = disk_off.checked_add(len) else {
                            st = VIRTIO_BLK_S_IOERR;
                            break;
                        };
                        if end > buf.len() || mem.read_bytes(desc.addr, &mut buf[disk_off..end]).is_err() {
                            st = VIRTIO_BLK_S_IOERR;
                            break;
                        }
                        disk_off = end;
                    }
                    (st, 0)
                } else {
                    (VIRTIO_BLK_S_IOERR, 0)
                }
            }
            VIRTIO_BLK_T_FLUSH => (VIRTIO_BLK_S_OK, 0),
            _ => (VIRTIO_BLK_S_UNSUPP, 0),
        };

        let _ = mem.write_bytes(status_desc.addr, &[status]);
        bytes_written.saturating_add(1)
    }

    fn handle_blk_chain(&mut self, guest_ram: &mut [u8], chain: &[SplitDesc]) -> u32 {
        if chain.len() < 2 || chain[0].len < 16 {
            return 0;
        }
        let Some(hdr) = guest_read_slice(guest_ram, chain[0].addr, 16) else {
            return 0;
        };
        let req_type = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let sector = u64::from_le_bytes([
            hdr[8], hdr[9], hdr[10], hdr[11], hdr[12], hdr[13], hdr[14], hdr[15],
        ]);

        let status_desc = chain[chain.len() - 1];
        if (status_desc.flags & VIRTQ_DESC_F_WRITE) == 0 || status_desc.len < 1 {
            return 0;
        }
        let data_descs = &chain[1..chain.len() - 1];

        let (status, bytes_written) = match req_type {
            VIRTIO_BLK_T_IN => self.blk_read(guest_ram, sector, data_descs),
            VIRTIO_BLK_T_OUT => self.blk_write(guest_ram, sector, data_descs),
            VIRTIO_BLK_T_FLUSH => (VIRTIO_BLK_S_OK, 0),
            _ => (VIRTIO_BLK_S_UNSUPP, 0),
        };

        if let Some(status_byte) = guest_write_slice(guest_ram, status_desc.addr, 1) {
            status_byte[0] = status;
        }
        bytes_written.saturating_add(1)
    }

    fn blk_read(
        &mut self,
        guest_ram: &mut [u8],
        sector: u64,
        data_descs: &[SplitDesc],
    ) -> (u8, u32) {
        let Some(mut disk_off) = sector.checked_mul(512) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let mut written = 0u32;

        for desc in data_descs {
            if (desc.flags & VIRTQ_DESC_F_WRITE) == 0 {
                return (VIRTIO_BLK_S_IOERR, written);
            }
            let len = desc.len as usize;
            let Some(end) = disk_off.checked_add(len as u64) else {
                return (VIRTIO_BLK_S_IOERR, written);
            };
            if end > self.blk_backend.total_bytes() {
                return (VIRTIO_BLK_S_IOERR, written);
            }
            let Some(dst) = guest_write_slice(guest_ram, desc.addr, len) else {
                return (VIRTIO_BLK_S_IOERR, written);
            };
            if self.blk_backend.read_at(disk_off, dst).is_err() {
                return (VIRTIO_BLK_S_IOERR, written);
            }
            disk_off = end;
            written = written.saturating_add(len as u32);
        }

        (VIRTIO_BLK_S_OK, written)
    }

    fn blk_write(
        &mut self,
        guest_ram: &[u8],
        sector: u64,
        data_descs: &[SplitDesc],
    ) -> (u8, u32) {
        let BlkBackend::Memory(ref mut buf) = self.blk_backend else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };
        let Some(mut disk_off) = (sector as usize).checked_mul(512) else {
            return (VIRTIO_BLK_S_IOERR, 0);
        };

        for desc in data_descs {
            let len = desc.len as usize;
            let Some(end) = disk_off.checked_add(len) else {
                return (VIRTIO_BLK_S_IOERR, 0);
            };
            if end > buf.len() {
                return (VIRTIO_BLK_S_IOERR, 0);
            }
            let Some(src) = guest_read_slice(guest_ram, desc.addr, len) else {
                return (VIRTIO_BLK_S_IOERR, 0);
            };
            buf[disk_off..end].copy_from_slice(src);
            disk_off = end;
        }

        (VIRTIO_BLK_S_OK, 0)
    }

    fn reset(&mut self) {
        self.device_features_sel = 0;
        self.driver_features = 0;
        self.driver_features_sel = 0;
        self.queue_sel = 0;
        self.queues = [VirtqueueState::default(); MAX_VIRTQUEUES];
        self.interrupt_status = 0;
        self.status = 0;
        self.pending_notify = None;
    }
}

fn guest_read_slice(guest_ram: &[u8], gpa: u64, len: usize) -> Option<&[u8]> {
    let start = usize::try_from(gpa).ok()?;
    let end = start.checked_add(len)?;
    guest_ram.get(start..end)
}

fn guest_write_slice(guest_ram: &mut [u8], gpa: u64, len: usize) -> Option<&mut [u8]> {
    let start = usize::try_from(gpa).ok()?;
    let end = start.checked_add(len)?;
    guest_ram.get_mut(start..end)
}

fn guest_read_u16(guest_ram: &[u8], gpa: u64) -> Option<u16> {
    let b = guest_read_slice(guest_ram, gpa, 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn guest_read_u32(guest_ram: &[u8], gpa: u64) -> Option<u32> {
    let b = guest_read_slice(guest_ram, gpa, 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn guest_read_u64(guest_ram: &[u8], gpa: u64) -> Option<u64> {
    let b = guest_read_slice(guest_ram, gpa, 8)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn read_desc_chain(guest_ram: &[u8], desc_table_gpa: u64, qnum: u32, head: u16) -> Vec<SplitDesc> {
    let mut chain = Vec::new();
    let mut idx = head;
    for _ in 0..qnum {
        if (idx as u32) >= qnum {
            break;
        }
        let base = desc_table_gpa + (idx as u64) * 16;
        let (Some(addr), Some(len), Some(flags), Some(next)) = (
            guest_read_u64(guest_ram, base),
            guest_read_u32(guest_ram, base + 8),
            guest_read_u16(guest_ram, base + 12),
            guest_read_u16(guest_ram, base + 14),
        ) else {
            break;
        };
        chain.push(SplitDesc {
            addr,
            len,
            flags,
            next,
        });
        if (flags & VIRTQ_DESC_F_NEXT) == 0 {
            break;
        }
        idx = next;
    }
    chain
}

fn push_used_elem(
    guest_ram: &mut [u8],
    used_ring_gpa: u64,
    qnum: u32,
    used_idx: &mut u16,
    id: u32,
    len: u32,
) -> bool {
    let slot = (*used_idx as u32 % qnum) as u64;
    let elem_gpa = used_ring_gpa + 4 + slot * 8;
    let Some(elem) = guest_write_slice(guest_ram, elem_gpa, 8) else {
        return false;
    };
    elem[0..4].copy_from_slice(&id.to_le_bytes());
    elem[4..8].copy_from_slice(&len.to_le_bytes());

    let next_idx = used_idx.wrapping_add(1);
    let Some(idx_bytes) = guest_write_slice(guest_ram, used_ring_gpa + 2, 2) else {
        return false;
    };
    idx_bytes.copy_from_slice(&next_idx.to_le_bytes());
    *used_idx = next_idx;
    true
}

fn guest_read_u16_mem<M: GuestMemoryAccess>(mem: &M, gpa: u64) -> Option<u16> {
    let mut b = [0u8; 2];
    mem.read_bytes(gpa, &mut b).ok()?;
    Some(u16::from_le_bytes(b))
}

fn read_desc_chain_mem<M: GuestMemoryAccess>(
    mem: &M,
    desc_table_gpa: u64,
    qnum: u32,
    head: u16,
) -> Vec<SplitDesc> {
    let mut chain = Vec::new();
    let mut idx = head;
    for _ in 0..qnum {
        if (idx as u32) >= qnum {
            break;
        }
        let base = desc_table_gpa + (idx as u64) * 16;
        let mut raw = [0u8; 16];
        if mem.read_bytes(base, &mut raw).is_err() {
            break;
        }
        let addr = u64::from_le_bytes([raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7]]);
        let len = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let flags = u16::from_le_bytes([raw[12], raw[13]]);
        let next = u16::from_le_bytes([raw[14], raw[15]]);
        chain.push(SplitDesc {
            addr,
            len,
            flags,
            next,
        });
        if (flags & VIRTQ_DESC_F_NEXT) == 0 {
            break;
        }
        idx = next;
    }
    chain
}

fn push_used_elem_mem<M: GuestMemoryAccess>(
    mem: &mut M,
    used_ring_gpa: u64,
    qnum: u32,
    used_idx: &mut u16,
    id: u32,
    len: u32,
) -> bool {
    let slot = (*used_idx as u32 % qnum) as u64;
    let elem_gpa = used_ring_gpa + 4 + slot * 8;
    let mut elem = [0u8; 8];
    elem[0..4].copy_from_slice(&id.to_le_bytes());
    elem[4..8].copy_from_slice(&len.to_le_bytes());
    if mem.write_bytes(elem_gpa, &elem).is_err() {
        return false;
    }
    let next_idx = used_idx.wrapping_add(1);
    if mem.write_bytes(used_ring_gpa + 2, &next_idx.to_le_bytes()).is_err() {
        return false;
    }
    *used_idx = next_idx;
    true
}

/// 64-byte shared-memory framebuffer header placed at [`SHARED_FB_GPA`] (`0xE000_0000`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedFbHeader {
    pub magic: u32,
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub frame_seq: u32,
    pub dirty_x: u32,
    pub dirty_y: u32,
    pub dirty_w: u32,
    pub dirty_h: u32,
    pub chrome_state: u32,
    pub reserved: [u32; 5],
}

/// 16-byte ABI-stable input event stored inside [`SharedInputRing`].
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SharedInputEvent {
    pub kind: u32,
    pub p0: i32,
    pub p1: i32,
    pub p2: u32,
}

/// Decoded typed view over a [`SharedInputEvent`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEventKind {
    MouseMove { x: i32, y: i32 },
    MouseDown { btn: u32, x: i32, y: i32 },
    MouseUp { btn: u32, x: i32, y: i32 },
    MouseWheel { delta: i32, x: i32, y: i32 },
    KeyChar(u32),
    KeySpecial(u32),
    NavigateUrl { slot_idx: u32 },
    ImeUtf8 { len: u32 },
    ClipboardSync { len: u32, dir: u32 },
    MouseRight { x: i32, y: i32, action: u32 },
    AudioCtl { cmd: u32, volume: u32 },
}

impl SharedInputEvent {
    pub const fn mouse_move(x: i32, y: i32) -> Self {
        Self {
            kind: INPUT_EV_MOUSE_MOVE,
            p0: x,
            p1: y,
            p2: 0,
        }
    }

    pub const fn mouse_down(btn: u32, x: i32, y: i32) -> Self {
        Self {
            kind: INPUT_EV_MOUSE_DOWN,
            p0: x,
            p1: y,
            p2: btn,
        }
    }

    pub const fn mouse_up(btn: u32, x: i32, y: i32) -> Self {
        Self {
            kind: INPUT_EV_MOUSE_UP,
            p0: x,
            p1: y,
            p2: btn,
        }
    }

    pub const fn mouse_wheel(delta: i32, x: i32, y: i32) -> Self {
        Self {
            kind: INPUT_EV_MOUSE_WHEEL,
            p0: x,
            p1: y,
            p2: delta as u32,
        }
    }

    pub const fn key_char(ch: char) -> Self {
        Self {
            kind: INPUT_EV_KEY_CHAR,
            p0: (ch as u32) as i32,
            p1: 0,
            p2: 0,
        }
    }

    pub const fn key_special(code: u32) -> Self {
        Self {
            kind: INPUT_EV_KEY_SPECIAL,
            p0: code as i32,
            p1: 0,
            p2: 0,
        }
    }

    pub const fn navigate_url(slot_idx: u32) -> Self {
        Self {
            kind: INPUT_EV_NAVIGATE_URL,
            p0: slot_idx as i32,
            p1: 0,
            p2: 0,
        }
    }

    pub const fn ime_utf8(len: u32) -> Self {
        Self {
            kind: INPUT_EV_IME_UTF8,
            p0: len as i32,
            p1: 0,
            p2: 0,
        }
    }

    pub const fn clipboard_sync(len: u32, dir: u32) -> Self {
        Self {
            kind: INPUT_EV_CLIPBOARD_SYNC,
            p0: len as i32,
            p1: dir as i32,
            p2: 0,
        }
    }

    pub const fn mouse_right(x: i32, y: i32, action: u32) -> Self {
        Self {
            kind: INPUT_EV_MOUSE_RIGHT,
            p0: x,
            p1: y,
            p2: action,
        }
    }

    pub const fn audio_ctl(cmd: u32, volume: u32) -> Self {
        Self {
            kind: INPUT_EV_AUDIO_CTL,
            p0: cmd as i32,
            p1: volume as i32,
            p2: 0,
        }
    }

    pub const fn decode(self) -> Option<InputEventKind> {
        match self.kind {
            INPUT_EV_MOUSE_MOVE => Some(InputEventKind::MouseMove {
                x: self.p0,
                y: self.p1,
            }),
            INPUT_EV_MOUSE_DOWN => Some(InputEventKind::MouseDown {
                btn: self.p2,
                x: self.p0,
                y: self.p1,
            }),
            INPUT_EV_MOUSE_UP => Some(InputEventKind::MouseUp {
                btn: self.p2,
                x: self.p0,
                y: self.p1,
            }),
            INPUT_EV_MOUSE_WHEEL => Some(InputEventKind::MouseWheel {
                delta: self.p2 as i32,
                x: self.p0,
                y: self.p1,
            }),
            INPUT_EV_KEY_CHAR => Some(InputEventKind::KeyChar(self.p0 as u32)),
            INPUT_EV_KEY_SPECIAL => Some(InputEventKind::KeySpecial(self.p0 as u32)),
            INPUT_EV_NAVIGATE_URL => Some(InputEventKind::NavigateUrl {
                slot_idx: self.p0 as u32,
            }),
            INPUT_EV_IME_UTF8 => Some(InputEventKind::ImeUtf8 {
                len: self.p0 as u32,
            }),
            INPUT_EV_CLIPBOARD_SYNC => Some(InputEventKind::ClipboardSync {
                len: self.p0 as u32,
                dir: self.p1 as u32,
            }),
            INPUT_EV_MOUSE_RIGHT => Some(InputEventKind::MouseRight {
                x: self.p0,
                y: self.p1,
                action: self.p2,
            }),
            INPUT_EV_AUDIO_CTL => Some(InputEventKind::AudioCtl {
                cmd: self.p0 as u32,
                volume: self.p1 as u32,
            }),
            _ => None,
        }
    }
}

/// 4 KiB SPSC lock-free input ring & WMIN v2 mailboxes placed at [`SHARED_INPUT_GPA`].
///
/// `reserved[0]`: `clipboard_host` byte length (`0..=255`).
/// `reserved[1]`: `clipboard_guest` byte length (`0..=255`).
/// `reserved[2]`: `ime_mailbox` byte length (`0..=255`).
#[repr(C)]
pub struct SharedInputRing {
    pub magic: u32,
    pub version: u32,
    pub head: u32,
    pub tail: u32,
    pub cap: u32,
    pub dropped: u32,
    pub url_lens: [u32; SHARED_URL_SLOTS],
    pub reserved: [u32; 6],
    pub events: [SharedInputEvent; SHARED_INPUT_RING_CAP],
    pub url_mailbox: [[u8; SHARED_URL_MAILBOX_CAP]; SHARED_URL_SLOTS],
    pub clipboard_host: [u8; SHARED_MAILBOX_CAP],
    pub clipboard_guest: [u8; SHARED_MAILBOX_CAP],
    pub ime_mailbox: [u8; SHARED_MAILBOX_CAP],
    pub pad: [u8; 1216],
}

const _: () = assert!(size_of::<SharedFbHeader>() == 64);
const _: () = assert!(size_of::<SharedInputEvent>() == 16);
const _: () = assert!(size_of::<SharedInputRing>() == 4096);

const fn build_crc32_ieee_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut b = 0u32;
        while b < 8 {
            crc = if (crc & 1) != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            b += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32_IEEE_TABLE: [u32; 256] = build_crc32_ieee_table();

#[inline]
fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_IEEE_TABLE[idx];
    }
    crc
}

fn copy_utf8_cstr(dst: &mut [u8; SHARED_MAILBOX_CAP], text: &str) -> usize {
    dst.fill(0);
    let max_len = SHARED_MAILBOX_CAP - 1;
    let mut end = text.len().min(max_len);
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    if end > 0 {
        dst[..end].copy_from_slice(&text.as_bytes()[..end]);
    }
    dst[end] = 0;
    end
}

fn read_utf8_cstr(src: &[u8; SHARED_MAILBOX_CAP], len_hint: u32) -> String {
    let mut raw = [0u8; SHARED_MAILBOX_CAP];
    for (i, dst) in raw.iter_mut().enumerate() {
        *dst = unsafe { core::ptr::read_volatile(&src[i]) };
    }
    let hinted = len_hint as usize;
    let len = if hinted > 0 && hinted < SHARED_MAILBOX_CAP {
        raw[..hinted].iter().position(|&b| b == 0).unwrap_or(hinted)
    } else {
        raw.iter().position(|&b| b == 0).unwrap_or(SHARED_MAILBOX_CAP - 1)
    };
    String::from(core::str::from_utf8(&raw[..len]).unwrap_or_else(|_| {
        let end = raw[..len]
            .iter()
            .position(|&b| b >= 0x80)
            .unwrap_or(0);
        core::str::from_utf8(&raw[..end]).unwrap_or("")
    }))
}

impl Default for SharedInputRing {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedInputRing {
    pub const fn new() -> Self {
        Self {
            magic: SHARED_INPUT_MAGIC,
            version: SHARED_INPUT_VERSION,
            head: 0,
            tail: 0,
            cap: SHARED_INPUT_RING_CAP as u32,
            dropped: 0,
            url_lens: [0; SHARED_URL_SLOTS],
            reserved: [0; 6],
            events: [SharedInputEvent {
                kind: 0,
                p0: 0,
                p1: 0,
                p2: 0,
            }; SHARED_INPUT_RING_CAP],
            url_mailbox: [[0; SHARED_URL_MAILBOX_CAP]; SHARED_URL_SLOTS],
            clipboard_host: [0; SHARED_MAILBOX_CAP],
            clipboard_guest: [0; SHARED_MAILBOX_CAP],
            ime_mailbox: [0; SHARED_MAILBOX_CAP],
            pad: [0; 1216],
        }
    }

    pub fn is_valid(&self) -> bool {
        self.magic == SHARED_INPUT_MAGIC
            && (self.version == 1 || self.version == SHARED_INPUT_VERSION)
            && self.cap == SHARED_INPUT_RING_CAP as u32
    }

    pub fn len(&self) -> usize {
        self.head.wrapping_sub(self.tail) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.head == self.tail
    }

    pub fn push(&mut self, ev: SharedInputEvent) -> bool {
        if !self.is_valid() || self.head.wrapping_sub(self.tail) >= self.cap {
            self.dropped = self.dropped.wrapping_add(1);
            return false;
        }
        let slot = (self.head as usize) % SHARED_INPUT_RING_CAP;
        self.events[slot] = ev;
        fence(Ordering::Release);
        self.head = self.head.wrapping_add(1);
        true
    }

    pub fn pop(&mut self) -> Option<SharedInputEvent> {
        if !self.is_valid() || self.head == self.tail {
            return None;
        }
        fence(Ordering::Acquire);
        let slot = (self.tail as usize) % SHARED_INPUT_RING_CAP;
        let ev = self.events[slot];
        self.tail = self.tail.wrapping_add(1);
        Some(ev)
    }

    pub fn write_url_slot(&mut self, slot_idx: usize, url: &str) -> bool {
        if slot_idx >= SHARED_URL_SLOTS || url.is_empty() || url.len() > SHARED_URL_MAILBOX_CAP {
            return false;
        }
        let slot = &mut self.url_mailbox[slot_idx];
        slot.fill(0);
        slot[..url.len()].copy_from_slice(url.as_bytes());
        fence(Ordering::Release);
        self.url_lens[slot_idx] = url.len() as u32;
        true
    }

    pub fn read_url_slot(&self, slot_idx: usize) -> Option<&str> {
        if slot_idx >= SHARED_URL_SLOTS {
            return None;
        }
        let len = self.url_lens[slot_idx] as usize;
        if len == 0 || len > SHARED_URL_MAILBOX_CAP {
            return None;
        }
        fence(Ordering::Acquire);
        core::str::from_utf8(&self.url_mailbox[slot_idx][..len]).ok()
    }

    pub fn write_ime_utf8(&mut self, text: &str) -> usize {
        let len = copy_utf8_cstr(&mut self.ime_mailbox, text);
        fence(Ordering::Release);
        self.reserved[2] = len as u32;
        len
    }

    pub fn read_ime_utf8(&self) -> String {
        fence(Ordering::Acquire);
        let len_hint = unsafe { core::ptr::read_volatile(&self.reserved[2]) };
        read_utf8_cstr(&self.ime_mailbox, len_hint)
    }

    pub fn write_host_clipboard(&mut self, text: &str) -> usize {
        let len = copy_utf8_cstr(&mut self.clipboard_host, text);
        fence(Ordering::Release);
        self.reserved[0] = len as u32;
        len
    }

    pub fn read_host_clipboard(&self) -> String {
        fence(Ordering::Acquire);
        let len_hint = unsafe { core::ptr::read_volatile(&self.reserved[0]) };
        read_utf8_cstr(&self.clipboard_host, len_hint)
    }

    pub fn write_guest_clipboard(&mut self, text: &str) -> usize {
        let len = copy_utf8_cstr(&mut self.clipboard_guest, text);
        fence(Ordering::Release);
        self.reserved[1] = len as u32;
        len
    }

    pub fn read_guest_clipboard(&self) -> String {
        fence(Ordering::Acquire);
        let len_hint = unsafe { core::ptr::read_volatile(&self.reserved[1]) };
        read_utf8_cstr(&self.clipboard_guest, len_hint)
    }
}

/// Combined host-side handle for the guest Chrome shared framebuffer (`0xE000_0000`) and input ring (`0xE100_0000`).
///
/// Supports both kernel-heap backing ([`Self::new`]) and zero-copy PMM page backing ([`Self::new_pmm_backed`])
/// for direct EPT/NPT mapping into a running hardware MicroVM guest.
pub struct ChromeMicroVmSurface {
    header: SharedFbHeader,
    pixels: Vec<u32>,
    input_ring: Option<Box<SharedInputRing>>,
    fb_pmm_frames: Vec<u64>,
    input_pmm_frames: Vec<u64>,
    hhdm: u64,
}

impl Drop for ChromeMicroVmSurface {
    fn drop(&mut self) {
        for &phys in &self.fb_pmm_frames {
            pmm::free_frame(phys);
        }
        for &phys in &self.input_pmm_frames {
            pmm::free_frame(phys);
        }
    }
}

impl ChromeMicroVmSurface {
    fn validate_dims(width: u32, height: u32) -> Result<usize, &'static str> {
        if width == 0
            || height == 0
            || width > SHARED_FB_MAX_WIDTH
            || height > SHARED_FB_MAX_HEIGHT
        {
            return Err("shared framebuffer dimensions out of bounds (1..=1024 x 1..=768)");
        }
        (width as usize)
            .checked_mul(height as usize)
            .ok_or("shared framebuffer pixel count overflow")
    }

    fn default_header(width: u32, height: u32) -> SharedFbHeader {
        SharedFbHeader {
            magic: SHARED_FB_MAGIC,
            version: SHARED_FB_VERSION,
            width,
            height,
            stride: width,
            frame_seq: 0,
            dirty_x: 0,
            dirty_y: 0,
            dirty_w: width,
            dirty_h: height,
            chrome_state: CHROME_STATE_BOOTING,
            reserved: [0; 5],
        }
    }

    /// Allocates a new shared framebuffer (`<= 1024x768`) and 4 KiB SPSC input ring on the kernel heap.
    pub fn new(width: u32, height: u32) -> Result<Self, &'static str> {
        Self::new_with_cap(width, height, width, height)
    }

    /// Allocates a heap-backed shared framebuffer sized for `max_w x max_h` with header dims set to `init_w x init_h`.
    pub fn new_with_cap(
        init_w: u32,
        init_h: u32,
        max_w: u32,
        max_h: u32,
    ) -> Result<Self, &'static str> {
        Self::validate_dims(init_w, init_h)?;
        let cap_w = max_w.max(init_w);
        let cap_h = max_h.max(init_h);
        let count = Self::validate_dims(cap_w, cap_h)?;
        Ok(Self {
            header: Self::default_header(init_w, init_h),
            pixels: alloc::vec![0u32; count],
            input_ring: Some(Box::new(SharedInputRing::new())),
            fb_pmm_frames: Vec::new(),
            input_pmm_frames: Vec::new(),
            hhdm: 0,
        })
    }

    /// Allocates zero-copy PMM-backed 4 KiB frames for the shared framebuffer (`WMFB`) and input ring (`WMIN`).
    ///
    /// Frames are allocated individually so fragmented physical memory never fails contiguity checks;
    /// header and pixel reads/writes translate page-by-page across `fb_pmm_frames` using HHDM.
    pub fn new_pmm_backed(width: u32, height: u32) -> Result<Self, &'static str> {
        Self::new_pmm_backed_with_cap(width, height, width, height)
    }

    /// Allocates zero-copy PMM-backed frames sized for `max_w x max_h` while initializing header dims to `init_w x init_h`.
    pub fn new_pmm_backed_with_cap(
        init_w: u32,
        init_h: u32,
        max_w: u32,
        max_h: u32,
    ) -> Result<Self, &'static str> {
        Self::validate_dims(init_w, init_h)?;
        let cap_w = max_w.max(init_w);
        let cap_h = max_h.max(init_h);
        let pixel_count = Self::validate_dims(cap_w, cap_h)?;
        let hhdm = vmm::hhdm_offset();
        if hhdm == 0 {
            return Err("HHDM offset not initialized for PMM-backed shared surface");
        }
        let fb_bytes = pixel_count
            .checked_mul(4)
            .and_then(|b| b.checked_add(size_of::<SharedFbHeader>()))
            .ok_or("shared framebuffer byte size overflow")?;
        let fb_frame_count = fb_bytes.div_ceil(4096);
        let input_frame_count = size_of::<SharedInputRing>().div_ceil(4096);

        let mut fb_pmm_frames = Vec::with_capacity(fb_frame_count);
        for _ in 0..fb_frame_count {
            let Some(phys) = pmm::alloc_frame() else {
                for f in fb_pmm_frames {
                    pmm::free_frame(f);
                }
                return Err("out of PMM frames for shared Chrome framebuffer");
            };
            unsafe {
                core::ptr::write_bytes((phys + hhdm) as *mut u8, 0, 4096);
            }
            fb_pmm_frames.push(phys);
        }

        let mut input_pmm_frames = Vec::with_capacity(input_frame_count);
        for _ in 0..input_frame_count {
            let Some(phys) = pmm::alloc_frame() else {
                for f in input_pmm_frames {
                    pmm::free_frame(f);
                }
                for f in fb_pmm_frames {
                    pmm::free_frame(f);
                }
                return Err("out of PMM frames for shared Chrome input ring");
            };
            unsafe {
                core::ptr::write_bytes((phys + hhdm) as *mut u8, 0, 4096);
            }
            input_pmm_frames.push(phys);
        }

        let hdr = Self::default_header(init_w, init_h);
        unsafe {
            core::ptr::write((fb_pmm_frames[0] + hhdm) as *mut SharedFbHeader, hdr);
            core::ptr::write(
                (input_pmm_frames[0] + hhdm) as *mut SharedInputRing,
                SharedInputRing::new(),
            );
        }

        Ok(Self {
            header: hdr,
            pixels: Vec::new(),
            input_ring: None,
            fb_pmm_frames,
            input_pmm_frames,
            hhdm,
        })
    }

    /// Returns `true` when backed by raw PMM 4 KiB pages suitable for zero-copy EPT/NPT mapping.
    pub fn is_pmm_backed(&self) -> bool {
        !self.fb_pmm_frames.is_empty() && !self.input_pmm_frames.is_empty()
    }

    /// Returns the physical addresses of the 4 KiB PMM frames backing `WMFB` (empty if heap-backed).
    pub fn fb_phys_frames(&self) -> &[u64] {
        &self.fb_pmm_frames
    }

    /// Returns the physical addresses of the 4 KiB PMM frames backing `WMIN` (empty if heap-backed).
    pub fn input_phys_frames(&self) -> &[u64] {
        &self.input_pmm_frames
    }

    pub fn header(&self) -> &SharedFbHeader {
        if let Some(&phys0) = self.fb_pmm_frames.first() {
            unsafe { &*((phys0 + self.hhdm) as *const SharedFbHeader) }
        } else {
            &self.header
        }
    }

    fn header_mut(&mut self) -> &mut SharedFbHeader {
        if let Some(&phys0) = self.fb_pmm_frames.first() {
            unsafe { &mut *((phys0 + self.hhdm) as *mut SharedFbHeader) }
        } else {
            &mut self.header
        }
    }

    fn input_ring_ref(&self) -> &SharedInputRing {
        if let Some(&phys0) = self.input_pmm_frames.first() {
            unsafe { &*((phys0 + self.hhdm) as *const SharedInputRing) }
        } else {
            self.input_ring
                .as_deref()
                .expect("heap-backed surface missing input ring")
        }
    }

    fn input_ring_mut(&mut self) -> &mut SharedInputRing {
        if let Some(&phys0) = self.input_pmm_frames.first() {
            unsafe { &mut *((phys0 + self.hhdm) as *mut SharedInputRing) }
        } else {
            self.input_ring
                .as_deref_mut()
                .expect("heap-backed surface missing input ring")
        }
    }

    #[inline]
    fn fb_byte_ptr(&self, offset: usize) -> Option<*mut u8> {
        let &phys = self.fb_pmm_frames.get(offset / 4096)?;
        Some((phys + self.hhdm + (offset % 4096) as u64) as *mut u8)
    }

    #[inline]
    fn read_pixel_raw(&self, idx: usize) -> u32 {
        if self.fb_pmm_frames.is_empty() {
            return self.pixels.get(idx).copied().unwrap_or(0);
        }
        let Some(byte_off) = idx
            .checked_mul(4)
            .and_then(|b| b.checked_add(size_of::<SharedFbHeader>()))
        else {
            return 0;
        };
        let Some(ptr) = self.fb_byte_ptr(byte_off) else {
            return 0;
        };
        unsafe { core::ptr::read_volatile(ptr as *const u32) }
    }

    #[inline]
    fn write_pixel_raw(&mut self, idx: usize, bgra: u32) {
        let masked = bgra & 0x00FF_FFFF;
        if self.fb_pmm_frames.is_empty() {
            if let Some(px) = self.pixels.get_mut(idx) {
                *px = masked;
            }
            return;
        }
        let Some(byte_off) = idx
            .checked_mul(4)
            .and_then(|b| b.checked_add(size_of::<SharedFbHeader>()))
        else {
            return;
        };
        let Some(ptr) = self.fb_byte_ptr(byte_off) else {
            return;
        };
        unsafe { core::ptr::write_volatile(ptr as *mut u32, masked) }
    }

    /// Returns contiguous heap pixels (empty when [`Self::is_pmm_backed`] is `true`).
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Returns contiguous mutable heap pixels (empty when [`Self::is_pmm_backed`] is `true`).
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        &mut self.pixels
    }

    pub fn chrome_state(&self) -> Option<ChromeState> {
        ChromeState::from_raw(self.header().chrome_state)
    }

    pub fn set_chrome_state(&mut self, state: ChromeState) {
        self.header_mut().chrome_state = state as u32;
    }

    pub fn validate_header(&self) -> bool {
        let hdr = self.header();
        if hdr.magic != SHARED_FB_MAGIC
            || hdr.version != SHARED_FB_VERSION
            || hdr.width == 0
            || hdr.height == 0
            || hdr.width > SHARED_FB_MAX_WIDTH
            || hdr.height > SHARED_FB_MAX_HEIGHT
            || hdr.stride < hdr.width
        {
            return false;
        }
        let Some(required) = (hdr.stride as usize).checked_mul(hdr.height as usize) else {
            return false;
        };
        if self.fb_pmm_frames.is_empty() {
            required <= self.pixels.len()
        } else {
            let Some(required_bytes) = required
                .checked_mul(4)
                .and_then(|b| b.checked_add(size_of::<SharedFbHeader>()))
            else {
                return false;
            };
            required_bytes <= self.fb_pmm_frames.len().saturating_mul(4096)
        }
    }

    /// Prepares the surface for a new frame write cycle before pixel updates and [`Self::commit_frame`].
    pub fn begin_frame(&mut self) {
        let hdr = self.header_mut();
        hdr.dirty_x = hdr.width;
        hdr.dirty_y = hdr.height;
        hdr.dirty_w = 0;
        hdr.dirty_h = 0;
    }

    pub fn set_pixel(&mut self, x: u32, y: u32, bgra: u32) {
        let (width, height, stride) = {
            let hdr = self.header();
            (hdr.width, hdr.height, hdr.stride)
        };
        if x >= width || y >= height {
            return;
        }
        let idx = (y as usize) * (stride as usize) + (x as usize);
        self.write_pixel_raw(idx, bgra);
    }

    /// Alias for [`Self::set_pixel`] matching the shared framebuffer drawing contract.
    pub fn put_pixel(&mut self, x: u32, y: u32, bgra: u32) {
        self.set_pixel(x, y, bgra);
    }

    pub fn commit_frame(&mut self, dirty_x: u32, dirty_y: u32, dirty_w: u32, dirty_h: u32) {
        fence(Ordering::Release);
        let hdr = self.header_mut();
        let x = dirty_x.min(hdr.width);
        let y = dirty_y.min(hdr.height);
        hdr.dirty_x = x;
        hdr.dirty_y = y;
        hdr.dirty_w = dirty_w.min(hdr.width - x);
        hdr.dirty_h = dirty_h.min(hdr.height - y);
        hdr.frame_seq = hdr.frame_seq.wrapping_add(1);
    }

    pub fn push_input_event(&mut self, ev: SharedInputEvent) -> bool {
        self.input_ring_mut().push(ev)
    }

    pub fn pop_input_event(&mut self) -> Option<SharedInputEvent> {
        self.input_ring_mut().pop()
    }

    pub fn input_dropped(&self) -> u32 {
        self.input_ring_ref().dropped
    }

    pub fn write_url_and_navigate(&mut self, slot_idx: usize, url: &str) -> bool {
        let ring = self.input_ring_mut();
        if !ring.write_url_slot(slot_idx, url) {
            return false;
        }
        ring.push(SharedInputEvent::navigate_url(slot_idx as u32))
    }

    pub fn read_url_slot(&self, slot_idx: usize) -> Option<&str> {
        self.input_ring_ref().read_url_slot(slot_idx)
    }

    /// Reads `frame_seq` directly from shared header memory using volatile semantics.
    pub fn frame_seq(&self) -> u32 {
        fence(Ordering::Acquire);
        unsafe { core::ptr::read_volatile(&self.header().frame_seq) }
    }

    /// Reads the guest-recorded IEEE 802.3 CRC32 stored in `SharedFbHeader::reserved[0]`.
    pub fn fb_recorded_crc32(&self) -> u32 {
        fence(Ordering::Acquire);
        unsafe { core::ptr::read_volatile(&self.header().reserved[0]) }
    }

    /// Stores an IEEE 802.3 CRC32 checksum in `SharedFbHeader::reserved[0]`.
    pub fn set_fb_recorded_crc32(&mut self, crc: u32) {
        unsafe { core::ptr::write_volatile(&mut self.header_mut().reserved[0], crc) };
        fence(Ordering::Release);
    }

    /// Computes standard IEEE 802.3 CRC32 (`0xEDB8_8320`) over `width * height * 4` BGRA pixel bytes.
    pub fn fb_crc32_ieee(&self) -> u32 {
        fence(Ordering::Acquire);
        let (width, height, stride) = {
            let hdr = self.header();
            (
                unsafe { core::ptr::read_volatile(&hdr.width) },
                unsafe { core::ptr::read_volatile(&hdr.height) },
                unsafe { core::ptr::read_volatile(&hdr.stride) },
            )
        };
        if width == 0
            || height == 0
            || width > SHARED_FB_MAX_WIDTH
            || height > SHARED_FB_MAX_HEIGHT
            || stride < width
        {
            return 0;
        }
        let Some(required) = (stride as usize).checked_mul(height as usize) else {
            return 0;
        };
        let fits = if self.fb_pmm_frames.is_empty() {
            required <= self.pixels.len()
        } else {
            required
                .checked_mul(4)
                .and_then(|b| b.checked_add(size_of::<SharedFbHeader>()))
                .is_some_and(|b| b <= self.fb_pmm_frames.len().saturating_mul(4096))
        };
        if !fits {
            return 0;
        }
        let (w, h, s) = (width as usize, height as usize, stride as usize);
        let mut crc = 0xFFFF_FFFFu32;
        for y in 0..h {
            let row = y * s;
            for x in 0..w {
                let px = self.read_pixel_raw(row + x);
                crc = crc32_update(crc, &px.to_le_bytes());
            }
        }
        !crc
    }

    /// Writes UTF-8 IME text into `ime_mailbox` (NUL-terminated) and enqueues `INPUT_EV_IME_UTF8`.
    pub fn push_ime_utf8(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        let ring = self.input_ring_mut();
        let len = ring.write_ime_utf8(text);
        if len == 0 {
            return false;
        }
        ring.push(SharedInputEvent::ime_utf8(len as u32))
    }

    /// Reads the latest UTF-8 text from `ime_mailbox`.
    pub fn ime_utf8_text(&self) -> String {
        self.input_ring_ref().read_ime_utf8()
    }

    /// Writes host clipboard text into `clipboard_host` and enqueues `INPUT_EV_CLIPBOARD_SYNC`.
    pub fn set_host_clipboard(&mut self, text: &str) -> bool {
        let ring = self.input_ring_mut();
        let len = ring.write_host_clipboard(text);
        ring.push(SharedInputEvent::clipboard_sync(
            len as u32,
            SHARED_CLIPBOARD_DIR_HOST_TO_GUEST,
        ))
    }

    /// Reads the latest UTF-8 text stored in `clipboard_host`.
    pub fn host_clipboard(&self) -> String {
        self.input_ring_ref().read_host_clipboard()
    }

    /// Writes guest clipboard text into `clipboard_guest` (used by loopback/self-tests).
    pub fn set_guest_clipboard(&mut self, text: &str) -> usize {
        self.input_ring_mut().write_guest_clipboard(text)
    }

    /// Reads the latest guest-written UTF-8 text from `clipboard_guest`.
    pub fn guest_clipboard(&self) -> String {
        self.input_ring_ref().read_guest_clipboard()
    }

    /// Returns the guest-updated `WMIN` consumer `tail` index via volatile read.
    pub fn guest_wmin_tail(&self) -> u32 {
        fence(Ordering::Acquire);
        unsafe { core::ptr::read_volatile(&self.input_ring_ref().tail) }
    }

    /// Resets the shared `WMIN` ring header, queue pointers, and mailboxes to a clean v2 state.
    pub fn reset_input_ring(&mut self) {
        let ring = self.input_ring_mut();
        *ring = SharedInputRing::new();
        fence(Ordering::Release);
    }

    /// Resets `WMFB` sequence counter, CRC32 slot, and state before booting a fresh Linux guest.
    pub fn reset_frame_state(&mut self) {
        let hdr = self.header_mut();
        unsafe {
            core::ptr::write_volatile(&mut hdr.frame_seq, 0);
            core::ptr::write_volatile(&mut hdr.reserved[0], 0);
            core::ptr::write_volatile(&mut hdr.chrome_state, CHROME_STATE_BOOTING);
        }
        fence(Ordering::Release);
    }

    /// Blits the shared Chrome framebuffer into a WMOS [`Framebuffer`] using pure-integer nearest scaling.
    pub fn blit_to_wmos_fb(
        &self,
        dst_fb: &mut Framebuffer,
        win_x: usize,
        win_y: usize,
        win_w: usize,
        win_h: usize,
    ) {
        if win_w == 0 || win_h == 0 {
            return;
        }
        fence(Ordering::Acquire);
        let (magic, version, w_u32, h_u32, s_u32) = {
            let hdr = self.header();
            unsafe {
                (
                    core::ptr::read_volatile(&hdr.magic),
                    core::ptr::read_volatile(&hdr.version),
                    core::ptr::read_volatile(&hdr.width),
                    core::ptr::read_volatile(&hdr.height),
                    core::ptr::read_volatile(&hdr.stride),
                )
            }
        };
        if magic != SHARED_FB_MAGIC
            || version != SHARED_FB_VERSION
            || w_u32 == 0
            || h_u32 == 0
            || w_u32 > SHARED_FB_MAX_WIDTH
            || h_u32 > SHARED_FB_MAX_HEIGHT
            || s_u32 < w_u32
        {
            return;
        }
        let Some(required) = (s_u32 as usize).checked_mul(h_u32 as usize) else {
            return;
        };
        let fits = if self.fb_pmm_frames.is_empty() {
            required <= self.pixels.len()
        } else {
            required
                .checked_mul(4)
                .and_then(|b| b.checked_add(size_of::<SharedFbHeader>()))
                .is_some_and(|b| b <= self.fb_pmm_frames.len().saturating_mul(4096))
        };
        if !fits {
            return;
        }

        let info = dst_fb.info();
        let copy_w = win_w.min(info.width.saturating_sub(win_x));
        let copy_h = win_h.min(info.height.saturating_sub(win_y));
        if copy_w == 0 || copy_h == 0 {
            return;
        }

        let (src_w, src_h, src_stride) = (w_u32 as usize, h_u32 as usize, s_u32 as usize);
        let is_bgra8888 = info.red_mask_size == 8
            && info.green_mask_size == 8
            && info.blue_mask_size == 8
            && info.red_mask_shift == 16
            && info.green_mask_shift == 8
            && info.blue_mask_shift == 0;

        for dy in 0..copy_h {
            let sy = scale_index(dy, src_h, win_h);
            let src_row = sy * src_stride;
            for dx in 0..copy_w {
                let sx = scale_index(dx, src_w, win_w);
                let bgra = self.read_pixel_raw(src_row + sx);
                let raw = if is_bgra8888 {
                    bgra & 0x00FF_FFFF
                } else {
                    let r = ((bgra >> 16) & 0xFF) as u8;
                    let g = ((bgra >> 8) & 0xFF) as u8;
                    let b = (bgra & 0xFF) as u8;
                    Color::rgb(r, g, b).pack(&info)
                };
                dst_fb.put_pixel_raw(win_x + dx, win_y + dy, raw);
            }
        }
    }

    /// Blits into a packed `0x00RRGGBB` slice using pure-integer nearest scaling (used by headless tests).
    pub fn blit_to_bgra_slice(
        &self,
        dst: &mut [u32],
        dst_stride: usize,
        dst_h: usize,
        win_x: usize,
        win_y: usize,
        win_w: usize,
        win_h: usize,
    ) {
        if !self.validate_header() || win_w == 0 || win_h == 0 {
            return;
        }
        let copy_w = win_w.min(dst_stride.saturating_sub(win_x));
        let copy_h = win_h.min(dst_h.saturating_sub(win_y));
        if copy_w == 0 || copy_h == 0 {
            return;
        }
        let (src_w, src_h, src_stride) = {
            let hdr = self.header();
            (hdr.width as usize, hdr.height as usize, hdr.stride as usize)
        };

        for dy in 0..copy_h {
            let sy = scale_index(dy, src_h, win_h);
            let src_row = sy * src_stride;
            let dst_row = (win_y + dy) * dst_stride;
            for dx in 0..copy_w {
                let sx = scale_index(dx, src_w, win_w);
                if let Some(out) = dst.get_mut(dst_row + win_x + dx) {
                    *out = self.read_pixel_raw(src_row + sx) & 0x00FF_FFFF;
                }
            }
        }
    }
}

#[inline]
fn scale_index(dst_pos: usize, src_len: usize, dst_len: usize) -> usize {
    if src_len == dst_len {
        dst_pos
    } else {
        ((dst_pos as u64) * (src_len as u64) / (dst_len as u64)) as usize
    }
}

fn write_desc(ram: &mut [u8], table_gpa: u64, idx: usize, addr: u64, len: u32, flags: u16, next: u16) {
    let off = table_gpa as usize + idx * 16;
    ram[off..off + 8].copy_from_slice(&addr.to_le_bytes());
    ram[off + 8..off + 12].copy_from_slice(&len.to_le_bytes());
    ram[off + 12..off + 14].copy_from_slice(&flags.to_le_bytes());
    ram[off + 14..off + 16].copy_from_slice(&next.to_le_bytes());
}

fn write_avail(ram: &mut [u8], avail_gpa: u64, slot: usize, head: u16, idx: u16) {
    let base = avail_gpa as usize;
    ram[base + 4 + slot * 2..base + 6 + slot * 2].copy_from_slice(&head.to_le_bytes());
    ram[base + 2..base + 4].copy_from_slice(&idx.to_le_bytes());
}

fn read_used_idx(ram: &[u8], used_gpa: u64) -> u16 {
    let base = used_gpa as usize;
    u16::from_le_bytes([ram[base + 2], ram[base + 3]])
}

/// Self-tests UART 16550A, VirtIO-Blk/Net split virtqueues, shared Chrome FB blit, and SPSC input ring.
pub fn microvm_dev_selftest() -> bool {
    // 1. Virtual 16550A COM1 UART.
    let mut uart = VirtualUart16550::new();
    uart.set_forward_serial(false);
    uart.write_port(UART_COM1_BASE + 3, UART_LCR_DLAB);
    uart.write_port(UART_COM1_BASE, 0x0C);
    uart.write_port(UART_COM1_BASE + 1, 0x00);
    if uart.baud_divisor() != 12 || uart.baud_rate() != 9600 {
        return false;
    }
    uart.write_port(UART_COM1_BASE + 3, 0x03);
    if uart.read_port(UART_COM1_BASE + 5) != UART_LSR_TX_IDLE {
        return false;
    }
    if uart.push_rx_bytes(b"OK") != 2
        || uart.read_port(UART_COM1_BASE + 5) != (UART_LSR_TX_IDLE | UART_LSR_DR)
        || uart.read_port(UART_COM1_BASE) != b'O'
        || uart.read_port(UART_COM1_BASE) != b'K'
        || uart.read_port(UART_COM1_BASE + 5) != UART_LSR_TX_IDLE
    {
        return false;
    }
    for &b in b"Linux" {
        uart.write_port(UART_COM1_BASE, b);
    }
    if uart.tx_bytes() != b"Linux" {
        return false;
    }
    uart.write_port(UART_COM1_BASE + 4, UART_MCR_LOOPBACK);
    uart.write_port(UART_COM1_BASE, b'Z');
    if uart.read_port(UART_COM1_BASE) != b'Z' {
        return false;
    }
    let mut uart_lines = VirtualUart16550::new();
    uart_lines.set_forward_serial(false);
    for &b in b"  first \r\n\nsecond\n  third  \n" {
        uart_lines.write_port(UART_COM1_BASE, b);
    }
    let latest = uart_lines.recent_lines(2);
    if latest.len() != 2 || latest[0] != "second" || latest[1] != "third" {
        return false;
    }

    // 2. VirtIO-MMIO v2 Blk split-virtqueue read/write/flush/OOB round-trip.
    let mut blk_ram = alloc::vec![0u8; 8192];
    let mut vblk = VirtioMmioDevice::new_blk(VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, alloc::vec![0u8; 2048]);
    if vblk.mmio_read(MMIO_REG_MAGIC_VALUE) != VIRTIO_MMIO_MAGIC
        || vblk.mmio_read(MMIO_REG_VERSION) != VIRTIO_MMIO_VERSION
        || vblk.mmio_read(MMIO_REG_DEVICE_ID) != VIRTIO_DEV_BLK
        || vblk.mmio_read(MMIO_REG_VENDOR_ID) != VIRTIO_MMIO_VENDOR_WMOS
        || vblk.mmio_read(MMIO_REG_QUEUE_NUM_MAX) != VIRTIO_MMIO_QUEUE_NUM_MAX
        || vblk.mmio_read(MMIO_REG_CONFIG_BASE) != 4
    {
        return false;
    }
    vblk.mmio_write(MMIO_REG_QUEUE_SEL, 0);
    vblk.mmio_write(MMIO_REG_QUEUE_NUM, 8);
    vblk.mmio_write(MMIO_REG_QUEUE_DESC_LOW, 0x0000);
    vblk.mmio_write(MMIO_REG_QUEUE_DRIVER_LOW, 0x0200);
    vblk.mmio_write(MMIO_REG_QUEUE_DEVICE_LOW, 0x0400);
    vblk.mmio_write(MMIO_REG_QUEUE_READY, 1);
    vblk.mmio_write(MMIO_REG_STATUS, 0x0F);

    // WRITE sector 1 with 0xA5 pattern.
    blk_ram[0x0800..0x0804].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
    blk_ram[0x0808..0x0810].copy_from_slice(&1u64.to_le_bytes());
    blk_ram[0x0900..0x0B00].fill(0xA5);
    blk_ram[0x0B00] = 0xFF;
    write_desc(&mut blk_ram, 0x0000, 0, 0x0800, 16, VIRTQ_DESC_F_NEXT, 1);
    write_desc(&mut blk_ram, 0x0000, 1, 0x0900, 512, VIRTQ_DESC_F_NEXT, 2);
    write_desc(&mut blk_ram, 0x0000, 2, 0x0B00, 1, VIRTQ_DESC_F_WRITE, 0);
    write_avail(&mut blk_ram, 0x0200, 0, 0, 1);
    vblk.mmio_write(MMIO_REG_QUEUE_NOTIFY, 0);
    if vblk.take_pending_notify() != Some(0)
        || vblk.process_blk_queue(&mut blk_ram) != 1
        || blk_ram[0x0B00] != VIRTIO_BLK_S_OK
        || (vblk.interrupt_status() & 1) == 0
        || read_used_idx(&blk_ram, 0x0400) != 1
    {
        return false;
    }
    vblk.mmio_write(MMIO_REG_INTERRUPT_ACK, 1);
    if vblk.interrupt_status() != 0 {
        return false;
    }

    // READ sector 1 back into 0x0C00.
    blk_ram[0x0800..0x0804].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
    blk_ram[0x0808..0x0810].copy_from_slice(&1u64.to_le_bytes());
    blk_ram[0x0C00..0x0E00].fill(0x00);
    blk_ram[0x0B00] = 0xFF;
    write_desc(&mut blk_ram, 0x0000, 0, 0x0800, 16, VIRTQ_DESC_F_NEXT, 1);
    write_desc(
        &mut blk_ram,
        0x0000,
        1,
        0x0C00,
        512,
        VIRTQ_DESC_F_NEXT | VIRTQ_DESC_F_WRITE,
        2,
    );
    write_desc(&mut blk_ram, 0x0000, 2, 0x0B00, 1, VIRTQ_DESC_F_WRITE, 0);
    write_avail(&mut blk_ram, 0x0200, 1, 0, 2);
    if vblk.process_blk_queue(&mut blk_ram) != 1
        || blk_ram[0x0B00] != VIRTIO_BLK_S_OK
        || !blk_ram[0x0C00..0x0E00].iter().all(|&b| b == 0xA5)
    {
        return false;
    }

    // FLUSH + out-of-range IOERR checks.
    blk_ram[0x0800..0x0804].copy_from_slice(&VIRTIO_BLK_T_FLUSH.to_le_bytes());
    blk_ram[0x0B00] = 0xFF;
    write_desc(&mut blk_ram, 0x0000, 0, 0x0800, 16, VIRTQ_DESC_F_NEXT, 1);
    write_desc(&mut blk_ram, 0x0000, 1, 0x0B00, 1, VIRTQ_DESC_F_WRITE, 0);
    write_avail(&mut blk_ram, 0x0200, 2, 0, 3);
    if vblk.process_blk_queue(&mut blk_ram) != 1 || blk_ram[0x0B00] != VIRTIO_BLK_S_OK {
        return false;
    }
    blk_ram[0x0800..0x0804].copy_from_slice(&VIRTIO_BLK_T_IN.to_le_bytes());
    blk_ram[0x0808..0x0810].copy_from_slice(&999u64.to_le_bytes());
    blk_ram[0x0B00] = 0xFF;
    write_desc(&mut blk_ram, 0x0000, 0, 0x0800, 16, VIRTQ_DESC_F_NEXT, 1);
    write_desc(
        &mut blk_ram,
        0x0000,
        1,
        0x0C00,
        512,
        VIRTQ_DESC_F_NEXT | VIRTQ_DESC_F_WRITE,
        2,
    );
    write_desc(&mut blk_ram, 0x0000, 2, 0x0B00, 1, VIRTQ_DESC_F_WRITE, 0);
    write_avail(&mut blk_ram, 0x0200, 3, 0, 4);
    if vblk.process_blk_queue(&mut blk_ram) != 1 || blk_ram[0x0B00] != VIRTIO_BLK_S_IOERR {
        return false;
    }

    // 3. VirtIO-MMIO v2 Net TX/RX round-trip.
    let mut net_ram = alloc::vec![0u8; 8192];
    let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    let mut vnet = VirtioMmioDevice::new_net(VIRTIO_NET_GPA, VIRTIO_NET_IRQ, mac);
    if vnet.mmio_read(MMIO_REG_DEVICE_ID) != VIRTIO_DEV_NET {
        return false;
    }
    // RX queue 0
    vnet.mmio_write(MMIO_REG_QUEUE_SEL, 0);
    vnet.mmio_write(MMIO_REG_QUEUE_NUM, 8);
    vnet.mmio_write(MMIO_REG_QUEUE_DESC_LOW, 0x0000);
    vnet.mmio_write(MMIO_REG_QUEUE_DRIVER_LOW, 0x0200);
    vnet.mmio_write(MMIO_REG_QUEUE_DEVICE_LOW, 0x0400);
    vnet.mmio_write(MMIO_REG_QUEUE_READY, 1);
    // TX queue 1
    vnet.mmio_write(MMIO_REG_QUEUE_SEL, 1);
    vnet.mmio_write(MMIO_REG_QUEUE_NUM, 8);
    vnet.mmio_write(MMIO_REG_QUEUE_DESC_LOW, 0x0600);
    vnet.mmio_write(MMIO_REG_QUEUE_DRIVER_LOW, 0x0800);
    vnet.mmio_write(MMIO_REG_QUEUE_DEVICE_LOW, 0x0A00);
    vnet.mmio_write(MMIO_REG_QUEUE_READY, 1);

    let mut tx_frame = alloc::vec![0x5Au8; 60];
    tx_frame[0..6].fill(0xFF);
    tx_frame[6..12].copy_from_slice(&mac);
    net_ram[0x0C00..0x0C0C].fill(0);
    net_ram[0x0C0C..0x0C0C + tx_frame.len()].copy_from_slice(&tx_frame);
    write_desc(
        &mut net_ram,
        0x0600,
        0,
        0x0C00,
        (VIRTIO_NET_HDR_LEN + tx_frame.len()) as u32,
        0,
        0,
    );
    write_avail(&mut net_ram, 0x0800, 0, 0, 1);
    if vnet.process_net_tx(&mut net_ram) != 1 || vnet.pop_net_tx_frame().as_deref() != Some(&tx_frame[..]) {
        return false;
    }

    let rx_frame = b"\x52\x54\x00\x12\x34\x56\xAA\xBB\xCC\xDD\xEE\xFF\x08\x00WMOS-ETH-RX";
    write_desc(&mut net_ram, 0x0000, 0, 0x0E00, 256, VIRTQ_DESC_F_WRITE, 0);
    write_avail(&mut net_ram, 0x0200, 0, 0, 1);
    if !vnet.inject_net_rx(&mut net_ram, rx_frame)
        || u16::from_le_bytes([net_ram[0x0E0A], net_ram[0x0E0B]]) != 1
        || &net_ram[0x0E0C..0x0E0C + rx_frame.len()] != rx_frame
        || read_used_idx(&net_ram, 0x0400) != 1
    {
        return false;
    }

    struct SliceMem<'a>(&'a mut [u8]);
    impl GuestMemoryAccess for SliceMem<'_> {
        fn read_bytes(&self, gpa: u64, buf: &mut [u8]) -> Result<(), &'static str> {
            let start = gpa as usize;
            let end = start.checked_add(buf.len()).ok_or("oob")?;
            if end > self.0.len() {
                return Err("oob");
            }
            buf.copy_from_slice(&self.0[start..end]);
            Ok(())
        }
        fn write_bytes(&mut self, gpa: u64, data: &[u8]) -> Result<(), &'static str> {
            let start = gpa as usize;
            let end = start.checked_add(data.len()).ok_or("oob")?;
            if end > self.0.len() {
                return Err("oob");
            }
            self.0[start..end].copy_from_slice(data);
            Ok(())
        }
    }

    let rx_frame_mem = b"\x52\x54\x00\x12\x34\x56\x52\x54\x00\x60\x00\xFE\x08\x00WMOS-ETH-MEM";
    write_desc(&mut net_ram, 0x0000, 1, 0x1000, 256, VIRTQ_DESC_F_WRITE, 0);
    write_avail(&mut net_ram, 0x0200, 1, 1, 2);
    {
        let mut smem = SliceMem(&mut net_ram);
        if !vnet.has_net_rx_avail(&smem)
            || !vnet.inject_net_rx_mem(&mut smem, rx_frame_mem)
            || vnet.has_net_rx_avail(&smem)
        {
            return false;
        }
    }
    if u16::from_le_bytes([net_ram[0x100A], net_ram[0x100B]]) != 1
        || &net_ram[0x100C..0x100C + rx_frame_mem.len()] != rx_frame_mem
        || read_used_idx(&net_ram, 0x0400) != 2
    {
        return false;
    }

    // 4. Shared-memory Chrome framebuffer + integer scaling blit.
    let Ok(mut surf) = ChromeMicroVmSurface::new(32, 16) else {
        return false;
    };
    if !surf.validate_header()
        || surf.header().magic != SHARED_FB_MAGIC
        || surf.header().version != SHARED_FB_VERSION
        || surf.chrome_state() != Some(ChromeState::Booting)
    {
        return false;
    }
    surf.set_pixel(0, 0, 0x0011_2233);
    surf.set_pixel(31, 0, 0x0044_5566);
    surf.set_pixel(0, 15, 0x0077_8899);
    surf.set_pixel(31, 15, 0x00AA_BBCC);
    surf.set_chrome_state(ChromeState::Ready);
    surf.commit_frame(0, 0, 32, 16);
    if surf.header().frame_seq != 1 || surf.chrome_state() != Some(ChromeState::Ready) {
        return false;
    }

    let mut dst_1to1 = alloc::vec![0u32; 32 * 16];
    surf.blit_to_bgra_slice(&mut dst_1to1, 32, 16, 0, 0, 32, 16);
    if dst_1to1[0] != 0x0011_2233
        || dst_1to1[31] != 0x0044_5566
        || dst_1to1[15 * 32] != 0x0077_8899
        || dst_1to1[15 * 32 + 31] != 0x00AA_BBCC
    {
        return false;
    }
    let mut dst_scaled = alloc::vec![0u32; 64 * 32];
    surf.blit_to_bgra_slice(&mut dst_scaled, 64, 32, 0, 0, 64, 32);
    if dst_scaled[0] != 0x0011_2233
        || dst_scaled[63] != 0x0044_5566
        || dst_scaled[31 * 64] != 0x0077_8899
        || dst_scaled[31 * 64 + 63] != 0x00AA_BBCC
    {
        return false;
    }

    // 5. SPSC input ring & URL mailbox round-trip + wraparound bounds.
    let evs = [
        SharedInputEvent::mouse_move(120, 45),
        SharedInputEvent::mouse_down(1, 120, 45),
        SharedInputEvent::key_char('A'),
        SharedInputEvent::key_special(0x0D),
    ];
    for &ev in &evs {
        if !surf.push_input_event(ev) {
            return false;
        }
    }
    for &expected in &evs {
        if surf.pop_input_event() != Some(expected) {
            return false;
        }
    }
    if surf.pop_input_event().is_some() {
        return false;
    }

    let url = "https://example.com/";
    if !surf.write_url_and_navigate(2, url)
        || surf.pop_input_event().and_then(|e| e.decode())
            != Some(InputEventKind::NavigateUrl { slot_idx: 2 })
        || surf.read_url_slot(2) != Some(url)
    {
        return false;
    }

    for i in 0..SHARED_INPUT_RING_CAP {
        if !surf.push_input_event(SharedInputEvent::mouse_move(i as i32, 0)) {
            return false;
        }
    }
    if surf.push_input_event(SharedInputEvent::mouse_move(999, 0)) || surf.input_dropped() != 1 {
        return false;
    }
    for i in 0..SHARED_INPUT_RING_CAP {
        let Some(ev) = surf.pop_input_event() else {
            return false;
        };
        if ev.decode() != Some(InputEventKind::MouseMove { x: i as i32, y: 0 }) {
            return false;
        }
    }
    if surf.pop_input_event().is_some() {
        return false;
    }

    // 6. PMM-backed zero-copy Chrome surface (multi-frame boundary + input ring round-trip).
    let Ok(mut pmm_surf) = ChromeMicroVmSurface::new_pmm_backed(64, 64) else {
        return false;
    };
    if !pmm_surf.is_pmm_backed()
        || pmm_surf.fb_phys_frames().len() != 5
        || pmm_surf.input_phys_frames().len() != 1
        || !pmm_surf.validate_header()
        || pmm_surf.chrome_state() != Some(ChromeState::Booting)
    {
        return false;
    }
    pmm_surf.begin_frame();
    pmm_surf.put_pixel(0, 0, 0x0012_3456);
    pmm_surf.put_pixel(63, 63, 0x0065_4321);
    pmm_surf.set_chrome_state(ChromeState::Ready);
    pmm_surf.commit_frame(0, 0, 64, 64);
    let mut pmm_dst = alloc::vec![0u32; 64 * 64];
    pmm_surf.blit_to_bgra_slice(&mut pmm_dst, 64, 64, 0, 0, 64, 64);
    if pmm_surf.header().frame_seq != 1
        || pmm_surf.chrome_state() != Some(ChromeState::Ready)
        || pmm_dst[0] != 0x0012_3456
        || pmm_dst[63 * 64 + 63] != 0x0065_4321
    {
        return false;
    }
    let pmm_url = "https://wmos.local/";
    if !pmm_surf.write_url_and_navigate(1, pmm_url)
        || pmm_surf.pop_input_event().and_then(|e| e.decode())
            != Some(InputEventKind::NavigateUrl { slot_idx: 1 })
        || pmm_surf.read_url_slot(1) != Some(pmm_url)
    {
        return false;
    }
    drop(pmm_surf);

    // 7. WMIN v2 layout offsets, IME UTF-8, host/guest clipboard, right-click, audio ctl, and CRC32.
    let mut v2_surf = match ChromeMicroVmSurface::new(32, 16) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let ring_base = v2_surf.input_ring_ref() as *const SharedInputRing as usize;
    let ring_ref = v2_surf.input_ring_ref();
    let off_events = (&ring_ref.events as *const _ as usize) - ring_base;
    let off_url = (&ring_ref.url_mailbox as *const _ as usize) - ring_base;
    let off_clip_h = (&ring_ref.clipboard_host as *const _ as usize) - ring_base;
    let off_clip_g = (&ring_ref.clipboard_guest as *const _ as usize) - ring_base;
    let off_ime = (&ring_ref.ime_mailbox as *const _ as usize) - ring_base;
    if off_events != 64
        || off_url != 1088
        || off_clip_h != 2112
        || off_clip_g != 2368
        || off_ime != 2624
    {
        return false;
    }
    let crc_vec = !crc32_update(0xFFFF_FFFFu32, b"123456789");
    if crc_vec != 0xCBF4_3926 {
        return false;
    }
    let tail0 = v2_surf.guest_wmin_tail();
    if !v2_surf.push_ime_utf8("中文")
        || !v2_surf.set_host_clipboard("WMOS_HOST_CLIP_V62")
        || !v2_surf.push_input_event(SharedInputEvent::mouse_right(10, 20, SHARED_MOUSE_RIGHT_CLICK))
        || !v2_surf.push_input_event(SharedInputEvent::audio_ctl(SHARED_AUDIO_SET_VOLUME, 75))
    {
        return false;
    }
    if v2_surf.pop_input_event().and_then(|e| e.decode()) != Some(InputEventKind::ImeUtf8 { len: 6 })
        || v2_surf.ime_utf8_text() != "中文"
        || v2_surf.pop_input_event().and_then(|e| e.decode())
            != Some(InputEventKind::ClipboardSync {
                len: 18,
                dir: SHARED_CLIPBOARD_DIR_HOST_TO_GUEST,
            })
        || v2_surf.host_clipboard() != "WMOS_HOST_CLIP_V62"
        || v2_surf.pop_input_event().and_then(|e| e.decode())
            != Some(InputEventKind::MouseRight {
                x: 10,
                y: 20,
                action: SHARED_MOUSE_RIGHT_CLICK,
            })
        || v2_surf.pop_input_event().and_then(|e| e.decode())
            != Some(InputEventKind::AudioCtl {
                cmd: SHARED_AUDIO_SET_VOLUME,
                volume: 75,
            })
        || v2_surf.guest_wmin_tail() != tail0.wrapping_add(4)
    {
        return false;
    }
    v2_surf.set_guest_clipboard("WMOS_GUEST_CLIP_ACK:https://qq.com/");
    if v2_surf.guest_clipboard() != "WMOS_GUEST_CLIP_ACK:https://qq.com/" {
        return false;
    }
    v2_surf.set_pixel(1, 1, 0x0012_3456);
    let crc1 = v2_surf.fb_crc32_ieee();
    v2_surf.set_fb_recorded_crc32(crc1);
    v2_surf.set_pixel(2, 1, 0x00AA_BBCC);
    let crc2 = v2_surf.fb_crc32_ieee();
    if crc1 == 0 || crc1 != v2_surf.fb_recorded_crc32() || crc1 == crc2 {
        return false;
    }

    crate::serial_println!(
        "[wmos] microvm_dev selftest ok uart=ok vblk=ok vnet=ok shm_fb=ok input_ring=ok wmin_v2=ok"
    );
    true
}
