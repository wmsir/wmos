//! AMD Display Core (GCN4 Polaris through RDNA3 Phoenix/Navi3x) PCI Probe & KMS Modeset Planner.

use crate::drivers::pci;

#[allow(dead_code)]
pub const AMD_PCI_VENDOR_ID: u16 = 0x1002;
#[allow(dead_code)]
pub const PCI_CLASS_DISPLAY: u8 = 0x03;

/// Standard AMD Display Core KMS MMIO register byte offsets.
#[allow(dead_code)]
pub const MM_CRTC0_CONTROL: u32 = 0x6E70;
#[allow(dead_code)]
pub const MM_GRPH_PRIMARY_SURFACE_ADDRESS: u32 = 0x6810;
#[allow(dead_code)]
pub const MM_GRPH_PITCH: u32 = 0x6820;
#[allow(dead_code)]
pub const MM_GRPH_UPDATE: u32 = 0x6844;

#[allow(dead_code)]
pub const CRTC_MASTER_EN: u32 = 1 << 0;
#[allow(dead_code)]
pub const GRPH_UPDATE_LOCK: u32 = 1 << 16;
#[allow(dead_code)]
pub const GRPH_SURFACE_UPDATE_PENDING: u32 = 1 << 2;
#[allow(dead_code)]
pub const AMD_PITCH_ALIGN_BYTES: u32 = 256;
#[allow(dead_code)]
pub const AMD_SURF_ALIGN_BYTES: u32 = 4096;

/// AMD Radeon graphics architecture family.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AmdFamily {
    Gcn4Polaris,
    Rdna12Navi,
    Rdna3PhoenixNavi3x,
    Unknown,
}

impl AmdFamily {
    /// Returns a human-readable AMD GPU family label.
    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Gcn4Polaris => "GCN4 Polaris",
            Self::Rdna12Navi => "RDNA1/2 Navi",
            Self::Rdna3PhoenixNavi3x => "RDNA3 Phoenix/Navi3x",
            Self::Unknown => "AMD Radeon (Generic)",
        }
    }
}

/// Discovered AMD/ATI PCI Display Controller descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AmdKmsDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub family: AmdFamily,
    pub vram_bar0: u64,
    pub mmio_bar5: u64,
    pub irq_line: u8,
}

/// Pure register-value plan for an AMD Display Core double-buffered KMS modeset
/// with 256-byte tile-aligned scanout pitch.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AmdModePlan {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    pub pitch_bytes: u32,
    pub grph_pitch: u32,
    pub fb_size_bytes: u64,
    pub crtc_control: u32,
    pub grph_update_lock: u32,
    pub grph_update_commit: u32,
    pub front_surface_addr: u32,
    pub back_surface_addr: u32,
}

impl AmdModePlan {
    /// Selects the 4 KiB-aligned `MM_GRPH_PRIMARY_SURFACE_ADDRESS` for front (`0`) or back (`1`) scanout buffer.
    #[allow(dead_code)]
    pub const fn surface_for_buffer(&self, fb_index: u32) -> u32 {
        if (fb_index & 1) == 0 {
            self.front_surface_addr
        } else {
            self.back_surface_addr
        }
    }
}

/// Classifies an AMD/ATI Display Controller PCI device ID into its architecture family.
#[allow(dead_code)]
pub const fn classify_family(device_id: u16) -> AmdFamily {
    match device_id {
        0x67C0..=0x67FF | 0x6980..=0x699F | 0x6FDF => AmdFamily::Gcn4Polaris,
        0x164D..=0x164E
        | 0x1681
        | 0x7310..=0x731F
        | 0x7340..=0x734F
        | 0x7360..=0x736F
        | 0x73A0..=0x73FF
        | 0x7420..=0x743F => AmdFamily::Rdna12Navi,
        0x150E
        | 0x1586
        | 0x15BF
        | 0x15C8
        | 0x1900
        | 0x7440..=0x748F => AmdFamily::Rdna3PhoenixNavi3x,
        _ => AmdFamily::Unknown,
    }
}

#[inline]
const fn align_up_u32(value: u32, align: u32) -> u32 {
    let mask = align - 1;
    value.saturating_add(mask) & !mask
}

#[inline]
const fn align_up_u64(value: u64, align: u64) -> u64 {
    let mask = align - 1;
    value.saturating_add(mask) & !mask
}

/// Probes the PCI bus for an AMD/ATI Display Controller (`vendor_id == 0x1002`, `class == 0x03`).
#[allow(dead_code)]
pub fn probe() -> Option<AmdKmsDevice> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.vendor_id == AMD_PCI_VENDOR_ID && d.class_code == PCI_CLASS_DISPLAY)?;
    let vram_bar0 = pci::read_bar64(dev.bus, dev.device, dev.function, 0);
    let bar5 = pci::read_bar64(dev.bus, dev.device, dev.function, 5);
    let mmio_bar5 = if bar5 != 0 {
        bar5
    } else {
        pci::read_bar64(dev.bus, dev.device, dev.function, 2)
    };
    Some(AmdKmsDevice {
        bus: dev.bus,
        device: dev.device,
        function: dev.function,
        vendor_id: dev.vendor_id,
        device_id: dev.device_id,
        family: classify_family(dev.device_id),
        vram_bar0,
        mmio_bar5,
        irq_line: dev.irq_line,
    })
}

/// Computes pure AMD Display Core KMS register values with 256-byte tile-aligned pitch
/// and 4 KiB-aligned double-buffered primary surface addresses.
#[allow(dead_code)]
pub const fn plan_modeset(width: u32, height: u32, bpp: u32) -> AmdModePlan {
    let w = if width == 0 { 1 } else { width };
    let h = if height == 0 { 1 } else { height };
    let effective_bpp = if bpp < 8 { 8 } else { bpp };
    let bytes_per_pixel = effective_bpp.saturating_add(7) / 8;
    let raw_pitch = w.saturating_mul(bytes_per_pixel);
    let pitch_bytes = align_up_u32(raw_pitch, AMD_PITCH_ALIGN_BYTES);
    let grph_pitch = pitch_bytes / bytes_per_pixel;
    let fb_size_bytes = (pitch_bytes as u64).saturating_mul(h as u64);
    let back_aligned = align_up_u64(fb_size_bytes, AMD_SURF_ALIGN_BYTES as u64);
    let back_surface_addr = if back_aligned > u32::MAX as u64 {
        u32::MAX & !(AMD_SURF_ALIGN_BYTES - 1)
    } else {
        back_aligned as u32
    };

    AmdModePlan {
        width: w,
        height: h,
        bpp: effective_bpp,
        pitch_bytes,
        grph_pitch,
        fb_size_bytes,
        crtc_control: CRTC_MASTER_EN,
        grph_update_lock: GRPH_UPDATE_LOCK,
        grph_update_commit: 0,
        front_surface_addr: 0,
        back_surface_addr,
    }
}
