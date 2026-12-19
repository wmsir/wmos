//! Intel Display Engine (Gen9 Skylake/KabyLake through Xe/Arc) PCI Probe & KMS Modeset Planner.

use crate::drivers::pci;

#[allow(dead_code)]
pub const INTEL_PCI_VENDOR_ID: u16 = 0x8086;
#[allow(dead_code)]
pub const PCI_CLASS_DISPLAY: u8 = 0x03;

/// Standard Intel Display Engine KMS MMIO register offsets.
#[allow(dead_code)]
pub const PIPE_A_CONF: u32 = 0x70008;
#[allow(dead_code)]
pub const PLANE_A_CTL: u32 = 0x70180;
#[allow(dead_code)]
pub const PLANE_A_STRIDE: u32 = 0x70188;
#[allow(dead_code)]
pub const PLANE_A_SURF: u32 = 0x7019C;
#[allow(dead_code)]
pub const GMBUS0: u32 = 0x05100;

#[allow(dead_code)]
pub const PIPE_CONF_ENABLE: u32 = 1 << 31;
#[allow(dead_code)]
pub const PLANE_CTL_ENABLE: u32 = 1 << 31;
#[allow(dead_code)]
pub const PLANE_CTL_FORMAT_XRGB_8888: u32 = 4 << 24;
#[allow(dead_code)]
pub const PLANE_CTL_FORMAT_RGB_565: u32 = 14 << 24;
#[allow(dead_code)]
pub const INTEL_STRIDE_ALIGN: u32 = 64;
#[allow(dead_code)]
pub const INTEL_SURF_ALIGN: u32 = 4096;

/// Intel graphics microarchitecture display generation family.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntelGen {
    Gen9SkylakeKabyLake,
    Gen11IceLake,
    Gen12TigerAlderLake,
    XeArcMeteorBattlemage,
    Unknown,
}

impl IntelGen {
    /// Returns a human-readable Intel GPU generation label.
    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Gen9SkylakeKabyLake => "Gen9 Skylake/KabyLake",
            Self::Gen11IceLake => "Gen11 IceLake",
            Self::Gen12TigerAlderLake => "Gen12 TigerLake/AlderLake",
            Self::XeArcMeteorBattlemage => "Xe/Arc MeteorLake/Battlemage",
            Self::Unknown => "Intel Display (Generic)",
        }
    }
}

/// Discovered Intel PCI Display Controller descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntelKmsDevice {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub gen: IntelGen,
    pub mmio_bar0: u64,
    pub gmadr_bar2: u64,
    pub irq_line: u8,
}

/// Pure register-value plan for an Intel Display Engine double-buffered KMS modeset.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntelModePlan {
    pub width: u32,
    pub height: u32,
    pub bpp: u32,
    pub stride_bytes: u32,
    pub fb_size_bytes: u64,
    pub pipe_conf: u32,
    pub plane_ctl: u32,
    pub plane_stride: u32,
    pub front_surf: u32,
    pub back_surf: u32,
}

impl IntelModePlan {
    /// Selects the 4 KiB-aligned `PLANE_A_SURF` base offset for front (`0`) or back (`1`) scanout buffer.
    #[allow(dead_code)]
    pub const fn surf_for_buffer(&self, fb_index: u32) -> u32 {
        if (fb_index & 1) == 0 {
            self.front_surf
        } else {
            self.back_surf
        }
    }
}

/// Classifies an Intel Display Controller PCI device ID into its generation family.
#[allow(dead_code)]
pub const fn classify_gen(device_id: u16) -> IntelGen {
    match device_id {
        0x1900..=0x193F
        | 0x3E90..=0x3EAF
        | 0x5900..=0x593F
        | 0x5A84..=0x5A85
        | 0x9B00..=0x9BFF => IntelGen::Gen9SkylakeKabyLake,
        0x4500..=0x45FF | 0x4E00..=0x4EFF | 0x8A50..=0x8A7F => IntelGen::Gen11IceLake,
        0x4680..=0x46DF
        | 0x4905..=0x4909
        | 0x4C80..=0x4C9F
        | 0x9A40..=0x9A7F
        | 0xA780..=0xA7BF => IntelGen::Gen12TigerAlderLake,
        0x5690..=0x56CF
        | 0x64A0..=0x64BF
        | 0x7D40..=0x7D7F
        | 0xE200..=0xE21F => IntelGen::XeArcMeteorBattlemage,
        _ => IntelGen::Unknown,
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

/// Probes the PCI bus for an Intel Display Controller (`vendor_id == 0x8086`, `class == 0x03`).
#[allow(dead_code)]
pub fn probe() -> Option<IntelKmsDevice> {
    let dev = pci::devices()
        .into_iter()
        .find(|d| d.vendor_id == INTEL_PCI_VENDOR_ID && d.class_code == PCI_CLASS_DISPLAY)?;
    let mmio_bar0 = pci::read_bar64(dev.bus, dev.device, dev.function, 0);
    let gmadr_bar2 = pci::read_bar64(dev.bus, dev.device, dev.function, 2);
    Some(IntelKmsDevice {
        bus: dev.bus,
        device: dev.device,
        function: dev.function,
        vendor_id: dev.vendor_id,
        device_id: dev.device_id,
        gen: classify_gen(dev.device_id),
        mmio_bar0,
        gmadr_bar2,
        irq_line: dev.irq_line,
    })
}

/// Computes pure Intel Display Engine KMS register values for a double-buffered linear scanout
/// with 64-byte stride alignment and 4 KiB page-flip surface offsets.
#[allow(dead_code)]
pub const fn plan_modeset(width: u32, height: u32, bpp: u32) -> IntelModePlan {
    let w = if width == 0 { 1 } else { width };
    let h = if height == 0 { 1 } else { height };
    let effective_bpp = if bpp < 8 { 8 } else { bpp };
    let bytes_per_pixel = effective_bpp.saturating_add(7) / 8;
    let raw_stride = w.saturating_mul(bytes_per_pixel);
    let stride_bytes = align_up_u32(raw_stride, INTEL_STRIDE_ALIGN);
    let fb_size_bytes = (stride_bytes as u64).saturating_mul(h as u64);
    let back_aligned = align_up_u64(fb_size_bytes, INTEL_SURF_ALIGN as u64);
    let back_surf = if back_aligned > u32::MAX as u64 {
        u32::MAX & !(INTEL_SURF_ALIGN - 1)
    } else {
        back_aligned as u32
    };
    let fmt_bits = if effective_bpp <= 16 {
        PLANE_CTL_FORMAT_RGB_565
    } else {
        PLANE_CTL_FORMAT_XRGB_8888
    };

    IntelModePlan {
        width: w,
        height: h,
        bpp: effective_bpp,
        stride_bytes,
        fb_size_bytes,
        pipe_conf: PIPE_CONF_ENABLE,
        plane_ctl: PLANE_CTL_ENABLE | fmt_bits,
        plane_stride: stride_bytes / INTEL_STRIDE_ALIGN,
        front_surf: 0,
        back_surf,
    }
}
