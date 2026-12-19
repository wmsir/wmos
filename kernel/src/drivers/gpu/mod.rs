//! Unified DRM/KMS Display Abstraction Layer (`drivers/gpu/mod.rs`).
//!
//! Coordinates VirtIO-GPU (2D/Virgl 3D), Intel Display Engine (Gen9-Xe) KMS,
//! AMD Display Core (GCN4-RDNA3) KMS, and UEFI GOP linear framebuffer fallback
//! behind an IRQ-safe CRTC / connector / double-buffered page-flip state machine.

pub mod amd_kms;
pub mod intel_kms;

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_DRIVER};
use crate::drivers::virtio_gpu;

/// Active DRM/KMS display backend driver.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuBackend {
    VirtioGpu,
    IntelKms,
    AmdKms,
    GopFramebuffer,
}

impl GpuBackend {
    /// Returns the short canonical DRM backend identifier.
    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::VirtioGpu => "virtio-gpu",
            Self::IntelKms => "intel-kms",
            Self::AmdKms => "amd-kms",
            Self::GopFramebuffer => "gop-fb",
        }
    }
}

/// Active display scanout timing and pixel layout mode.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub bpp: u32,
    pub pitch: u32,
}

/// Display connector attachment and active mode state.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmConnectorState {
    pub connected: bool,
    pub name: &'static str,
    pub active_mode: DrmMode,
}

/// Unified DRM/KMS subsystem status snapshot.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DrmStatus {
    pub backend: GpuBackend,
    pub connector: DrmConnectorState,
    pub crtc_id: u32,
    pub fb_count: u32,
    pub page_flips: u64,
    pub virgl_3d: bool,
    pub intel_detected: bool,
    pub amd_detected: bool,
}

#[derive(Clone, Copy)]
struct DrmState {
    initialized: bool,
    status: DrmStatus,
    active_fb_index: u32,
    intel_dev: Option<intel_kms::IntelKmsDevice>,
    amd_dev: Option<amd_kms::AmdKmsDevice>,
}

impl DrmState {
    const fn const_default() -> Self {
        Self {
            initialized: false,
            status: DrmStatus {
                backend: GpuBackend::GopFramebuffer,
                connector: DrmConnectorState {
                    connected: false,
                    name: "GOP-FB-1",
                    active_mode: DrmMode {
                        width: 0,
                        height: 0,
                        refresh_hz: 60,
                        bpp: 32,
                        pitch: 0,
                    },
                },
                crtc_id: 0,
                fb_count: 2,
                page_flips: 0,
                virgl_3d: false,
                intel_detected: false,
                amd_detected: false,
            },
            active_fb_index: 0,
            intel_dev: None,
            amd_dev: None,
        }
    }
}

static DRM_STATE: TicketSpinLock<DrmState> =
    TicketSpinLock::with_level(DrmState::const_default(), LOCK_LEVEL_DRIVER, "drm_kms");

#[inline]
const fn compute_pitch(backend: GpuBackend, width: u32, height: u32, bpp: u32) -> u32 {
    match backend {
        GpuBackend::IntelKms => intel_kms::plan_modeset(width, height, bpp).stride_bytes,
        GpuBackend::AmdKms => amd_kms::plan_modeset(width, height, bpp).pitch_bytes,
        GpuBackend::VirtioGpu | GpuBackend::GopFramebuffer => {
            let effective_bpp = if bpp < 8 { 8 } else { bpp };
            let bytes_per_pixel = effective_bpp.saturating_add(7) / 8;
            width.saturating_mul(bytes_per_pixel)
        }
    }
}

/// Probes available GPU backends (VirtIO-GPU, Intel KMS, AMD KMS, GOP framebuffer fallback)
/// and initializes the IRQ-safe DRM/KMS state machine.
#[allow(dead_code)]
pub fn init(fb_w: u32, fb_h: u32, fb_bpp: u32) -> DrmStatus {
    // Probe PCI/VirtIO backends outside DRM_STATE lock to preserve lock-ordering hierarchy.
    let virtio_info = virtio_gpu::info();
    let intel_dev = intel_kms::probe();
    let amd_dev = amd_kms::probe();

    let (backend, connector_name, crtc_id) = if virtio_info.is_some() {
        (GpuBackend::VirtioGpu, "Virtual-1", 1)
    } else if intel_dev.is_some() {
        (GpuBackend::IntelKms, "eDP-1", 1)
    } else if amd_dev.is_some() {
        (GpuBackend::AmdKms, "DP-1", 1)
    } else {
        (GpuBackend::GopFramebuffer, "GOP-FB-1", 0)
    };

    let width = if fb_w > 0 {
        fb_w
    } else if let Some(vi) = virtio_info {
        vi.scanout_w.max(320)
    } else {
        1280
    };
    let height = if fb_h > 0 {
        fb_h
    } else if let Some(vi) = virtio_info {
        vi.scanout_h.max(200)
    } else {
        800
    };
    let bpp = if fb_bpp >= 16 { fb_bpp } else { 32 };
    let pitch = compute_pitch(backend, width, height, bpp);

    let new_status = DrmStatus {
        backend,
        connector: DrmConnectorState {
            connected: width > 0 && height > 0,
            name: connector_name,
            active_mode: DrmMode {
                width,
                height,
                refresh_hz: 60,
                bpp,
                pitch,
            },
        },
        crtc_id,
        fb_count: 2,
        page_flips: 0,
        virgl_3d: virtio_info.map(|v| v.virgl_3d).unwrap_or(false),
        intel_detected: intel_dev.is_some(),
        amd_detected: amd_dev.is_some(),
    };

    let mut guard = DRM_STATE.lock();
    guard.initialized = true;
    guard.status = new_status;
    guard.active_fb_index = 0;
    guard.intel_dev = intel_dev;
    guard.amd_dev = amd_dev;
    guard.status
}

/// Schedules an atomic double-buffered page flip to `fb_index` and returns the monotonic flip sequence number.
#[allow(dead_code)]
pub fn request_page_flip(fb_index: u32) -> u64 {
    let mut guard = DRM_STATE.lock();
    let fb_count = guard.status.fb_count.max(1);
    guard.active_fb_index = fb_index % fb_count;
    guard.status.page_flips = guard.status.page_flips.saturating_add(1);
    guard.status.page_flips
}

/// Validates and applies a new DRM/KMS display mode `(w, h, hz)` on the active connector.
#[allow(dead_code)]
pub fn modeset(w: u32, h: u32, hz: u32) -> Result<DrmMode, &'static str> {
    if !(320..=7680).contains(&w) {
        return Err("DRM modeset: width out of range (320..=7680)");
    }
    if !(200..=4320).contains(&h) {
        return Err("DRM modeset: height out of range (200..=4320)");
    }
    if !(24..=240).contains(&hz) {
        return Err("DRM modeset: refresh_hz out of range (24..=240)");
    }

    let mut guard = DRM_STATE.lock();
    let bpp = if guard.status.connector.active_mode.bpp >= 16 {
        guard.status.connector.active_mode.bpp
    } else {
        32
    };
    let pitch = compute_pitch(guard.status.backend, w, h, bpp);
    let mode = DrmMode {
        width: w,
        height: h,
        refresh_hz: hz,
        bpp,
        pitch,
    };
    guard.status.connector.connected = true;
    guard.status.connector.active_mode = mode;
    Ok(mode)
}

/// Returns an IRQ-safe snapshot of the current unified DRM/KMS subsystem status.
#[allow(dead_code)]
pub fn status() -> DrmStatus {
    DRM_STATE.lock().status
}

/// Returns the probed Intel KMS PCI device descriptor, if detected during [`init`].
#[allow(dead_code)]
pub fn intel_device() -> Option<intel_kms::IntelKmsDevice> {
    DRM_STATE.lock().intel_dev
}

/// Returns the probed AMD KMS PCI device descriptor, if detected during [`init`].
#[allow(dead_code)]
pub fn amd_device() -> Option<amd_kms::AmdKmsDevice> {
    DRM_STATE.lock().amd_dev
}

/// Self-test verifying VirtIO-Virgl 3D command encoding, Intel & AMD KMS modeset stride/pitch
/// alignment math, and the unified DRM/KMS modeset + page-flip state machine.
#[allow(dead_code)]
pub fn drm_kms_selftest() -> bool {
    // 1. VirtIO-GPU 3D (Virgl) protocol encoders & packet layout.
    if !virtio_gpu::virgl3d_selftest() {
        return false;
    }

    // 2. Intel Display Engine generation classification, register map & 64-byte stride alignment.
    if intel_kms::PIPE_A_CONF != 0x70008
        || intel_kms::PLANE_A_CTL != 0x70180
        || intel_kms::PLANE_A_STRIDE != 0x70188
        || intel_kms::PLANE_A_SURF != 0x7019C
        || intel_kms::GMBUS0 != 0x05100
    {
        return false;
    }
    if intel_kms::classify_gen(0x5916) != intel_kms::IntelGen::Gen9SkylakeKabyLake
        || intel_kms::classify_gen(0x8A52) != intel_kms::IntelGen::Gen11IceLake
        || intel_kms::classify_gen(0x46A6) != intel_kms::IntelGen::Gen12TigerAlderLake
        || intel_kms::classify_gen(0x56A0) != intel_kms::IntelGen::XeArcMeteorBattlemage
        || intel_kms::classify_gen(0xE20B) != intel_kms::IntelGen::XeArcMeteorBattlemage
    {
        return false;
    }
    let intel_unaligned = intel_kms::plan_modeset(1366, 768, 32);
    if intel_unaligned.stride_bytes != 5504
        || (intel_unaligned.stride_bytes % intel_kms::INTEL_STRIDE_ALIGN) != 0
        || intel_unaligned.plane_stride != 86
        || intel_unaligned.front_surf != 0
        || intel_unaligned.back_surf == 0
        || (intel_unaligned.back_surf % intel_kms::INTEL_SURF_ALIGN) != 0
        || (intel_unaligned.back_surf as u64) < intel_unaligned.fb_size_bytes
        || intel_unaligned.surf_for_buffer(0) != 0
        || intel_unaligned.surf_for_buffer(1) != intel_unaligned.back_surf
        || (intel_unaligned.pipe_conf & intel_kms::PIPE_CONF_ENABLE) == 0
        || (intel_unaligned.plane_ctl & intel_kms::PLANE_CTL_ENABLE) == 0
    {
        return false;
    }
    let intel_fhd = intel_kms::plan_modeset(1920, 1080, 32);
    if intel_fhd.stride_bytes != 7680 || intel_fhd.plane_stride != 120 {
        return false;
    }

    // 3. AMD Display Core family classification, register map & 256-byte tile-aligned pitch.
    if amd_kms::MM_CRTC0_CONTROL == 0
        || amd_kms::MM_GRPH_PRIMARY_SURFACE_ADDRESS == 0
        || amd_kms::MM_GRPH_PITCH == 0
        || amd_kms::MM_GRPH_UPDATE == 0
    {
        return false;
    }
    if amd_kms::classify_family(0x67DF) != amd_kms::AmdFamily::Gcn4Polaris
        || amd_kms::classify_family(0x73BF) != amd_kms::AmdFamily::Rdna12Navi
        || amd_kms::classify_family(0x744C) != amd_kms::AmdFamily::Rdna3PhoenixNavi3x
        || amd_kms::classify_family(0x15BF) != amd_kms::AmdFamily::Rdna3PhoenixNavi3x
    {
        return false;
    }
    let amd_unaligned = amd_kms::plan_modeset(1366, 768, 32);
    if amd_unaligned.pitch_bytes != 5632
        || (amd_unaligned.pitch_bytes % amd_kms::AMD_PITCH_ALIGN_BYTES) != 0
        || amd_unaligned.grph_pitch != 1408
        || amd_unaligned.front_surface_addr != 0
        || amd_unaligned.back_surface_addr == 0
        || (amd_unaligned.back_surface_addr % amd_kms::AMD_SURF_ALIGN_BYTES) != 0
        || (amd_unaligned.back_surface_addr as u64) < amd_unaligned.fb_size_bytes
        || amd_unaligned.surface_for_buffer(0) != 0
        || amd_unaligned.surface_for_buffer(1) != amd_unaligned.back_surface_addr
        || (amd_unaligned.crtc_control & amd_kms::CRTC_MASTER_EN) == 0
    {
        return false;
    }
    let amd_svga = amd_kms::plan_modeset(800, 600, 32);
    if amd_svga.pitch_bytes != 3328 || amd_svga.grph_pitch != 832 {
        return false;
    }

    // 4. Unified DRM/KMS modeset validation and monotonic page-flip state machine.
    let saved = *DRM_STATE.lock();
    let base_flips = saved.status.page_flips;
    let mut state_ok = true;

    if modeset(0, 1080, 60).is_ok()
        || modeset(1920, 100, 60).is_ok()
        || modeset(1920, 1080, 10).is_ok()
        || modeset(8192, 1080, 60).is_ok()
    {
        state_ok = false;
    }

    if state_ok {
        match modeset(1920, 1080, 60) {
            Ok(mode) => {
                let snap = status();
                if mode.width != 1920
                    || mode.height != 1080
                    || mode.refresh_hz != 60
                    || mode.pitch < 1920 * 4
                    || snap.connector.active_mode != mode
                    || !snap.connector.connected
                {
                    state_ok = false;
                }
            }
            Err(_) => {
                state_ok = false;
            }
        }
    }

    if state_ok {
        let seq1 = request_page_flip(0);
        let seq2 = request_page_flip(1);
        let snap = status();
        if seq1 != base_flips + 1 || seq2 != base_flips + 2 || snap.page_flips != seq2 {
            state_ok = false;
        }
    }

    // Restore pre-test DRM state so selftest leaves live framebuffer mode and flip counter clean.
    *DRM_STATE.lock() = saved;
    state_ok
}
