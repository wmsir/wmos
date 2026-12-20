//! Unified commercial Ethernet NIC facade routing `net/` over Intel e1000/e1000e,
//! Realtek RTL8168/8111/8169/8125, Realtek RTL8139, VirtIO 1.0 Net, or AMD PCnet-PCI II (`vlance`).

use core::sync::atomic::{AtomicU8, Ordering};

use crate::drivers::e1000::{self, NicInfo};
use crate::drivers::{pcnet, rtl8139, rtl8169, virtio_net};

/// Active network adapter backend.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NicKind {
    None,
    E1000,
    Rtl8169,
    Rtl8139,
    VirtioNet,
    Pcnet,
}

impl NicKind {
    /// Returns the short canonical NIC driver name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::E1000 => "e1000",
            Self::Rtl8169 => "rtl8169",
            Self::Rtl8139 => "rtl8139",
            Self::VirtioNet => "virtio-net",
            Self::Pcnet => "pcnet",
        }
    }
}

/// Active NIC metadata paired with its driver backend.
#[derive(Clone, Copy)]
pub struct ActiveNic {
    pub kind: NicKind,
    pub info: NicInfo,
}

const KIND_NONE: u8 = 0;
const KIND_E1000: u8 = 1;
const KIND_RTL8169: u8 = 2;
const KIND_RTL8139: u8 = 3;
const KIND_VIRTIO: u8 = 4;
const KIND_PCNET: u8 = 5;

static ACTIVE_KIND: AtomicU8 = AtomicU8::new(KIND_NONE);

/// Probes Intel e1000/e1000e, Realtek RTL8168/8111/8169, Realtek RTL8139, VirtIO 1.0 Net, and AMD PCnet-PCI II.
pub fn init() -> Option<ActiveNic> {
    if let Some(info) = e1000::init() {
        ACTIVE_KIND.store(KIND_E1000, Ordering::Release);
        return Some(ActiveNic {
            kind: NicKind::E1000,
            info,
        });
    }

    if let Some(info) = rtl8169::init() {
        ACTIVE_KIND.store(KIND_RTL8169, Ordering::Release);
        return Some(ActiveNic {
            kind: NicKind::Rtl8169,
            info,
        });
    }

    if let Some(info) = rtl8139::init() {
        ACTIVE_KIND.store(KIND_RTL8139, Ordering::Release);
        return Some(ActiveNic {
            kind: NicKind::Rtl8139,
            info,
        });
    }

    if let Some(info) = virtio_net::init() {
        ACTIVE_KIND.store(KIND_VIRTIO, Ordering::Release);
        return Some(ActiveNic {
            kind: NicKind::VirtioNet,
            info,
        });
    }

    if let Some(info) = pcnet::init() {
        ACTIVE_KIND.store(KIND_PCNET, Ordering::Release);
        return Some(ActiveNic {
            kind: NicKind::Pcnet,
            info,
        });
    }

    ACTIVE_KIND.store(KIND_NONE, Ordering::Release);
    None
}

/// Returns the active NIC backend kind.
#[inline]
pub fn active_kind() -> NicKind {
    match ACTIVE_KIND.load(Ordering::Acquire) {
        KIND_E1000 => NicKind::E1000,
        KIND_RTL8169 => NicKind::Rtl8169,
        KIND_RTL8139 => NicKind::Rtl8139,
        KIND_VIRTIO => NicKind::VirtioNet,
        KIND_PCNET => NicKind::Pcnet,
        _ => NicKind::None,
    }
}

/// Returns active NIC hardware metadata, if any Ethernet controller initialized.
pub fn info() -> Option<NicInfo> {
    match active_kind() {
        NicKind::E1000 => e1000::info(),
        NicKind::Rtl8169 => rtl8169::info(),
        NicKind::Rtl8139 => rtl8139::info(),
        NicKind::VirtioNet => virtio_net::info(),
        NicKind::Pcnet => pcnet::info(),
        NicKind::None => None,
    }
}

/// Transmits a raw Ethernet frame (`14..=1514` bytes) over the active NIC.
pub fn send_frame(frame: &[u8]) -> Result<(), &'static str> {
    match active_kind() {
        NicKind::E1000 => e1000::send_frame(frame),
        NicKind::Rtl8169 => rtl8169::send_frame(frame),
        NicKind::Rtl8139 => rtl8139::send_frame(frame),
        NicKind::VirtioNet => virtio_net::send_frame(frame),
        NicKind::Pcnet => pcnet::send_frame(frame),
        NicKind::None => Err("No active Ethernet NIC"),
    }
}

/// Polls the active NIC RX ring for a received Ethernet frame.
pub fn poll_recv(buf: &mut [u8]) -> Option<usize> {
    match active_kind() {
        NicKind::E1000 => e1000::poll_recv(buf),
        NicKind::Rtl8169 => rtl8169::poll_recv(buf),
        NicKind::Rtl8139 => rtl8139::poll_recv(buf),
        NicKind::VirtioNet => virtio_net::poll_recv(buf),
        NicKind::Pcnet => pcnet::poll_recv(buf),
        NicKind::None => None,
    }
}

/// Returns `(tx_packets, rx_packets)` for the active NIC.
pub fn stats() -> (u64, u64) {
    match active_kind() {
        NicKind::E1000 => e1000::stats(),
        NicKind::Rtl8169 => rtl8169::stats(),
        NicKind::Rtl8139 => rtl8139::stats(),
        NicKind::VirtioNet => virtio_net::stats(),
        NicKind::Pcnet => pcnet::stats(),
        NicKind::None => (0, 0),
    }
}
