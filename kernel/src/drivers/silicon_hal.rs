#![allow(dead_code)]

//! Bare-Metal Silicon Driver & Mobile Power HAL.
//!
//! Provides four pure-integer, `#![no_std]` hardware abstraction subsystems:
//! 1. [`GttVramAllocator`]: 4 KiB page-granular GPU GTT/TTM VRAM aperture allocator
//!    for Intel Gen9-Xe, AMD RDNA, and VirtIO Virgl with fence-based deferred reclamation.
//! 2. [`S3SleepManager`]: ACPI S3 suspend/resume context manager saving and SHA-256
//!    verifying PCI BAR/Cmd, LAPIC LVT, GOP scanout, NIC MAC/RX, and xHCI USBCMD state.
//! 3. [`Usb4Topology`]: USB4 / Thunderbolt 4 route-string tree (`Depth 0..=6`),
//!    PCIe/DP/USB3 tunneling bandwidth accounting (`40_000 Mbps` budget), and safe
//!    deepest-first hot-unplug teardown.
//! 4. [`TouchGestureTracker`] & [`AppNapManager`]: pure-integer Q8 pinch-zoom, swipe
//!    velocity with friction inertia, and iOS-style background app tombstone freezer
//!    with SHA-256 integrity checks and wake-on-IPC thawing.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::crypto::sha256;
use crate::serial_println;

/// 4 KiB VRAM page granularity used by GTT/TTM apertures.
pub const VRAM_PAGE_SIZE: u64 = 4096;

/// Magic header tag (`"WM3S"`) marking an authentic ACPI S3 resume context block.
pub const ACPI_S3_MAGIC: u32 = 0x5333_574D;

/// Wire schema version for [`S3ContextSnapshot`].
pub const S3_CTX_VERSION: u32 = 1;

/// Maximum cascaded USB4 / Thunderbolt 4 topology hop depth (`0..=6`).
pub const USB4_MAX_DEPTH: u8 = 6;

/// Default USB4 / Thunderbolt 4 aggregate tunneling bandwidth budget in Mbps.
pub const USB4_LINK_BUDGET_MBPS: u32 = 40_000;

/// Maximum valid USB4 downstream port index encoded per 6-bit hop slot.
pub const USB4_MAX_ROUTE_PORT: u8 = 63;

/// Q8 fixed-point unity (`1.0x`) for pinch-zoom and inertia math.
pub const SCALE_Q8_ONE: i32 = 256;
/// Minimum clamped Q8 pinch-zoom scale (`0.25x`).
pub const SCALE_Q8_MIN: i32 = 64;
/// Maximum clamped Q8 pinch-zoom scale (`4.00x`).
pub const SCALE_Q8_MAX: i32 = 1024;
/// Default per-step Q8 velocity retention (`230 / 256`, roughly 10% decay per tick).
pub const DEFAULT_FRICTION_Q8: i32 = 230;

const S3_DOMAIN_TAG: &[u8] = b"WMOS-ACPI-S3-CTX-V1\0";
const APP_NAP_DOMAIN_TAG: &[u8] = b"WMOS-APP-NAP-TOMBSTONE-V1\0";

#[inline]
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

#[inline]
fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut bit = 1u64 << 62;
    while bit > n {
        bit >>= 2;
    }
    let mut rem = n;
    let mut res = 0u64;
    while bit != 0 {
        if rem >= res + bit {
            rem -= res + bit;
            res = (res >> 1) + bit;
        } else {
            res >>= 1;
        }
        bit >>= 2;
    }
    res
}

// ============================================================================
// 1. GPU GTT / TTM VRAM Aperture Allocator
// ============================================================================

/// GPU aperture architecture managed by [`GttVramAllocator`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GttBackend {
    IntelGen9ToXe,
    AmdRdna,
    VirtioVirgl,
}

impl GttBackend {
    pub const fn name(self) -> &'static str {
        match self {
            Self::IntelGen9ToXe => "intel-gtt",
            Self::AmdRdna => "amd-ttm",
            Self::VirtioVirgl => "virtio-virgl",
        }
    }
}

/// Single 4 KiB page-granular allocation carved from a GPU aperture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GttAllocation {
    pub id: u64,
    pub aperture_offset: u64,
    pub start_page: usize,
    pub page_count: usize,
    pub size_bytes: u64,
    pub fence_seq: u64,
}

/// 4 KiB page-granular GTT/TTM VRAM allocator with GPU fence-based deferred reclamation.
pub struct GttVramAllocator {
    backend: GttBackend,
    aperture_base: u64,
    total_pages: usize,
    used_bitmap: Vec<u64>,
    occupied_pages: usize,
    active: BTreeMap<u64, GttAllocation>,
    pending_reclaim: Vec<GttAllocation>,
    completed_fence: u64,
    next_alloc_id: u64,
}

impl GttVramAllocator {
    /// Initializes an aperture covering `[aperture_base, aperture_base + aperture_size_bytes)`.
    pub fn new(
        backend: GttBackend,
        aperture_base: u64,
        aperture_size_bytes: u64,
    ) -> Result<Self, &'static str> {
        if (aperture_base & (VRAM_PAGE_SIZE - 1)) != 0 {
            return Err("GTT_BASE_UNALIGNED");
        }
        let total_pages_u64 = aperture_size_bytes / VRAM_PAGE_SIZE;
        if total_pages_u64 == 0 {
            return Err("GTT_APERTURE_EMPTY");
        }
        let total_pages = usize::try_from(total_pages_u64).map_err(|_| "GTT_APERTURE_TOO_LARGE")?;
        let words = total_pages.div_ceil(64);
        Ok(Self {
            backend,
            aperture_base,
            total_pages,
            used_bitmap: vec![0u64; words],
            occupied_pages: 0,
            active: BTreeMap::new(),
            pending_reclaim: Vec::new(),
            completed_fence: 0,
            next_alloc_id: 1,
        })
    }

    pub const fn backend(&self) -> GttBackend {
        self.backend
    }

    pub const fn total_pages(&self) -> usize {
        self.total_pages
    }

    pub const fn used_pages(&self) -> usize {
        self.occupied_pages
    }

    pub const fn free_pages(&self) -> usize {
        self.total_pages - self.occupied_pages
    }

    pub fn pending_reclaim_count(&self) -> usize {
        self.pending_reclaim.len()
    }

    pub const fn completed_fence(&self) -> u64 {
        self.completed_fence
    }

    pub fn phys_addr(&self, alloc: &GttAllocation) -> u64 {
        self.aperture_base.saturating_add(alloc.aperture_offset)
    }

    /// Allocates a contiguous 4 KiB page-granular buffer aligned to `align_pages` pages.
    pub fn alloc(&mut self, size_bytes: u64, align_pages: usize) -> Result<GttAllocation, &'static str> {
        if size_bytes == 0 {
            return Err("GTT_ZERO_SIZE");
        }
        let page_count_u64 = size_bytes.div_ceil(VRAM_PAGE_SIZE);
        let page_count = usize::try_from(page_count_u64).map_err(|_| "GTT_OUT_OF_VRAM")?;
        if page_count > self.free_pages() {
            return Err("GTT_OUT_OF_VRAM");
        }
        let align = align_pages.max(1);
        let start_page = self
            .find_free_run(page_count, align)
            .ok_or("GTT_OUT_OF_VRAM")?;
        self.mark_pages(start_page, page_count, true);
        self.occupied_pages += page_count;

        let id = self.next_alloc_id;
        self.next_alloc_id = self.next_alloc_id.saturating_add(1);
        let alloc = GttAllocation {
            id,
            aperture_offset: (start_page as u64) * VRAM_PAGE_SIZE,
            start_page,
            page_count,
            size_bytes: (page_count as u64) * VRAM_PAGE_SIZE,
            fence_seq: 0,
        };
        self.active.insert(id, alloc);
        Ok(alloc)
    }

    /// Releases an allocation after `fence_seq` retires on the GPU timeline.
    ///
    /// If `fence_seq <= completed_fence`, pages return to the free pool immediately;
    /// otherwise they remain pinned in `pending_reclaim` until [`Self::retire_fences`].
    pub fn free_with_fence(&mut self, alloc_id: u64, fence_seq: u64) -> Result<(), &'static str> {
        let mut alloc = self.active.remove(&alloc_id).ok_or("GTT_ALLOC_NOT_FOUND")?;
        alloc.fence_seq = fence_seq;
        if fence_seq <= self.completed_fence {
            self.release_pages(&alloc);
        } else {
            self.pending_reclaim.push(alloc);
        }
        Ok(())
    }

    /// Advances the signaled GPU fence timeline and reclaims all allocations whose
    /// `fence_seq <= completed_fence`, returning the number of reclaimed allocations.
    pub fn retire_fences(&mut self, completed_fence: u64) -> usize {
        if completed_fence > self.completed_fence {
            self.completed_fence = completed_fence;
        }
        let ceiling = self.completed_fence;
        let mut reclaimed = Vec::new();
        let mut remaining = Vec::with_capacity(self.pending_reclaim.len());
        for alloc in self.pending_reclaim.drain(..) {
            if alloc.fence_seq <= ceiling {
                reclaimed.push(alloc);
            } else {
                remaining.push(alloc);
            }
        }
        self.pending_reclaim = remaining;
        let count = reclaimed.len();
        for alloc in reclaimed {
            self.release_pages(&alloc);
        }
        count
    }

    #[inline]
    fn is_page_used(&self, page: usize) -> bool {
        (self.used_bitmap[page / 64] & (1u64 << (page % 64))) != 0
    }

    fn mark_pages(&mut self, start_page: usize, page_count: usize, used: bool) {
        for page in start_page..start_page + page_count {
            let word = page / 64;
            let bit = 1u64 << (page % 64);
            if used {
                self.used_bitmap[word] |= bit;
            } else {
                self.used_bitmap[word] &= !bit;
            }
        }
    }

    fn release_pages(&mut self, alloc: &GttAllocation) {
        self.mark_pages(alloc.start_page, alloc.page_count, false);
        self.occupied_pages = self.occupied_pages.saturating_sub(alloc.page_count);
    }

    fn find_free_run(&self, page_count: usize, align: usize) -> Option<usize> {
        let mut cand = 0usize;
        while cand + page_count <= self.total_pages {
            let rem = cand % align;
            if rem != 0 {
                cand += align - rem;
                continue;
            }
            let mut offset = 0usize;
            let mut blocked = false;
            while offset < page_count {
                if self.is_page_used(cand + offset) {
                    blocked = true;
                    break;
                }
                offset += 1;
            }
            if !blocked {
                return Some(cand);
            }
            cand += offset + 1;
        }
        None
    }
}

// ============================================================================
// 2. ACPI S3 Suspend / Resume Context Manager
// ============================================================================

/// Saved PCI configuration header and BAR registers for S3 restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PciRegSnapshot {
    pub bdf: u16,
    pub command: u16,
    pub bar0: u32,
    pub bar1: u32,
    pub bar2: u32,
    pub cache_line_size: u8,
    pub latency_timer: u8,
}

/// Saved Local APIC LVT and timer registers for S3 restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LapicLvtSnapshot {
    pub apic_id: u32,
    pub spurious_vec: u32,
    pub lvt_timer: u32,
    pub lvt_lint0: u32,
    pub lvt_lint1: u32,
    pub lvt_error: u32,
    pub timer_initial_count: u32,
    pub timer_divide_cfg: u32,
}

/// Saved GOP linear scanout geometry and physical base address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GopScanoutSnapshot {
    pub fb_phys: u64,
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    pub bpp: u32,
}

/// Saved NIC MAC address and RX/TX descriptor ring control state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NicRegSnapshot {
    pub mac: [u8; 6],
    pub rx_ring_phys: u64,
    pub rx_ring_len: u32,
    pub rx_ctl: u32,
    pub tx_ctl: u32,
    pub int_mask: u32,
}

/// Saved xHCI host controller operational registers for S3 wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct XhciRegSnapshot {
    pub mmio_base: u64,
    pub usbcmd: u32,
    pub usbsts: u32,
    pub dnctrl: u32,
    pub dcbaap: u64,
    pub config: u32,
}

/// Complete ACPI S3 suspend context protected by [`ACPI_S3_MAGIC`] and SHA-256 checksum.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3ContextSnapshot {
    pub magic: u32,
    pub version: u32,
    pub sleep_epoch: u64,
    pub wake_vector: u64,
    pub pci_devices: Vec<PciRegSnapshot>,
    pub lapic: LapicLvtSnapshot,
    pub gop: GopScanoutSnapshot,
    pub nic: NicRegSnapshot,
    pub xhci: XhciRegSnapshot,
    pub checksum: [u8; 32],
}

/// Current lifecycle state of [`S3SleepManager`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum S3State {
    Awake,
    Suspended,
    CorruptionDetected,
}

/// Computes the canonical SHA-256 digest over every hardware register field in `snap`.
pub fn compute_s3_checksum(snap: &S3ContextSnapshot) -> [u8; 32] {
    let mut preimage = Vec::new();
    preimage.extend_from_slice(S3_DOMAIN_TAG);
    preimage.extend_from_slice(&snap.magic.to_le_bytes());
    preimage.extend_from_slice(&snap.version.to_le_bytes());
    preimage.extend_from_slice(&snap.sleep_epoch.to_le_bytes());
    preimage.extend_from_slice(&snap.wake_vector.to_le_bytes());

    preimage.extend_from_slice(&(snap.pci_devices.len() as u64).to_le_bytes());
    for dev in &snap.pci_devices {
        preimage.extend_from_slice(&dev.bdf.to_le_bytes());
        preimage.extend_from_slice(&dev.command.to_le_bytes());
        preimage.extend_from_slice(&dev.bar0.to_le_bytes());
        preimage.extend_from_slice(&dev.bar1.to_le_bytes());
        preimage.extend_from_slice(&dev.bar2.to_le_bytes());
        preimage.push(dev.cache_line_size);
        preimage.push(dev.latency_timer);
    }

    preimage.extend_from_slice(&snap.lapic.apic_id.to_le_bytes());
    preimage.extend_from_slice(&snap.lapic.spurious_vec.to_le_bytes());
    preimage.extend_from_slice(&snap.lapic.lvt_timer.to_le_bytes());
    preimage.extend_from_slice(&snap.lapic.lvt_lint0.to_le_bytes());
    preimage.extend_from_slice(&snap.lapic.lvt_lint1.to_le_bytes());
    preimage.extend_from_slice(&snap.lapic.lvt_error.to_le_bytes());
    preimage.extend_from_slice(&snap.lapic.timer_initial_count.to_le_bytes());
    preimage.extend_from_slice(&snap.lapic.timer_divide_cfg.to_le_bytes());

    preimage.extend_from_slice(&snap.gop.fb_phys.to_le_bytes());
    preimage.extend_from_slice(&snap.gop.width.to_le_bytes());
    preimage.extend_from_slice(&snap.gop.height.to_le_bytes());
    preimage.extend_from_slice(&snap.gop.pitch.to_le_bytes());
    preimage.extend_from_slice(&snap.gop.bpp.to_le_bytes());

    preimage.extend_from_slice(&snap.nic.mac);
    preimage.extend_from_slice(&snap.nic.rx_ring_phys.to_le_bytes());
    preimage.extend_from_slice(&snap.nic.rx_ring_len.to_le_bytes());
    preimage.extend_from_slice(&snap.nic.rx_ctl.to_le_bytes());
    preimage.extend_from_slice(&snap.nic.tx_ctl.to_le_bytes());
    preimage.extend_from_slice(&snap.nic.int_mask.to_le_bytes());

    preimage.extend_from_slice(&snap.xhci.mmio_base.to_le_bytes());
    preimage.extend_from_slice(&snap.xhci.usbcmd.to_le_bytes());
    preimage.extend_from_slice(&snap.xhci.usbsts.to_le_bytes());
    preimage.extend_from_slice(&snap.xhci.dnctrl.to_le_bytes());
    preimage.extend_from_slice(&snap.xhci.dcbaap.to_le_bytes());
    preimage.extend_from_slice(&snap.xhci.config.to_le_bytes());

    sha256::digest(&preimage)
}

/// ACPI S3 suspend/resume context manager protecting saved hardware state against corruption.
pub struct S3SleepManager {
    state: S3State,
    sleep_epoch: u64,
    wake_count: u64,
    saved: Option<S3ContextSnapshot>,
}

impl Default for S3SleepManager {
    fn default() -> Self {
        Self::new()
    }
}

impl S3SleepManager {
    pub const fn new() -> Self {
        Self {
            state: S3State::Awake,
            sleep_epoch: 0,
            wake_count: 0,
            saved: None,
        }
    }

    pub const fn state(&self) -> S3State {
        self.state
    }

    pub const fn wake_count(&self) -> u64 {
        self.wake_count
    }

    /// Saves and SHA-256 seals device register snapshots prior to ACPI S3 entry.
    pub fn suspend(
        &mut self,
        wake_vector: u64,
        pci_devices: Vec<PciRegSnapshot>,
        lapic: LapicLvtSnapshot,
        gop: GopScanoutSnapshot,
        nic: NicRegSnapshot,
        xhci: XhciRegSnapshot,
    ) -> Result<u64, &'static str> {
        if self.state == S3State::Suspended {
            return Err("S3_ALREADY_SUSPENDED");
        }
        if wake_vector == 0 {
            return Err("S3_INVALID_WAKE_VECTOR");
        }
        let epoch = self.sleep_epoch.saturating_add(1);
        let mut snap = S3ContextSnapshot {
            magic: ACPI_S3_MAGIC,
            version: S3_CTX_VERSION,
            sleep_epoch: epoch,
            wake_vector,
            pci_devices,
            lapic,
            gop,
            nic,
            xhci,
            checksum: [0u8; 32],
        };
        snap.checksum = compute_s3_checksum(&snap);
        self.sleep_epoch = epoch;
        self.saved = Some(snap);
        self.state = S3State::Suspended;
        Ok(epoch)
    }

    /// Validates magic, schema version, and SHA-256 checksum on the saved S3 context block.
    pub fn verify_saved(&self) -> Result<(), &'static str> {
        let snap = self.saved.as_ref().ok_or("S3_NO_SAVED_CONTEXT")?;
        if snap.magic != ACPI_S3_MAGIC {
            return Err("S3_MAGIC_INVALID");
        }
        if snap.version != S3_CTX_VERSION {
            return Err("S3_VERSION_INVALID");
        }
        let expected = compute_s3_checksum(snap);
        if !ct_eq_32(&expected, &snap.checksum) {
            return Err("S3_CONTEXT_CHECKSUM_MISMATCH");
        }
        Ok(())
    }

    /// Verifies and returns the saved hardware register context on S3 wake.
    pub fn resume(&mut self) -> Result<S3ContextSnapshot, &'static str> {
        if self.state != S3State::Suspended {
            return Err("S3_NOT_SUSPENDED");
        }
        if let Err(err) = self.verify_saved() {
            self.state = S3State::CorruptionDetected;
            return Err(err);
        }
        let snap = self.saved.take().ok_or("S3_NO_SAVED_CONTEXT")?;
        self.state = S3State::Awake;
        self.wake_count = self.wake_count.saturating_add(1);
        Ok(snap)
    }
}

// ============================================================================
// 3. USB4 / Thunderbolt 4 Topology & Hotplug Manager
// ============================================================================

/// Encoded USB4 route string (8-bit hop slot per level, bits 0..5 carrying port 1..=63).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RouteString(pub u64);

impl RouteString {
    /// Host router root at depth 0.
    pub const ROOT: Self = Self(0);

    /// Appends `port` (`1..=63`) below `self` at `parent_depth + 1` (max depth 6).
    pub fn child(self, parent_depth: u8, port: u8) -> Result<Self, &'static str> {
        if parent_depth >= USB4_MAX_DEPTH {
            return Err("USB4_MAX_DEPTH_EXCEEDED");
        }
        if port == 0 || port > USB4_MAX_ROUTE_PORT {
            return Err("USB4_INVALID_PORT");
        }
        let shift = (parent_depth as u32) * 8;
        if ((self.0 >> shift) & 0xFF) != 0 {
            return Err("USB4_ROUTE_SLOT_OCCUPIED");
        }
        Ok(Self(self.0 | ((port as u64) << shift)))
    }

    /// Returns hop depth (`0..=6`), or `Err` if non-contiguous slots are set.
    pub fn depth(self) -> Result<u8, &'static str> {
        let mut d = 0u8;
        let mut seen_zero = false;
        for level in 0..USB4_MAX_DEPTH {
            let slot = (self.0 >> ((level as u32) * 8)) & 0xFF;
            if slot == 0 {
                seen_zero = true;
            } else if seen_zero || slot > (USB4_MAX_ROUTE_PORT as u64) {
                return Err("USB4_MALFORMED_ROUTE");
            } else {
                d += 1;
            }
        }
        if (self.0 >> 48) != 0 {
            return Err("USB4_MALFORMED_ROUTE");
        }
        Ok(d)
    }

    /// Returns `true` when `self` equals `ancestor` or sits strictly downstream of it.
    pub fn is_same_or_descendant_of(self, ancestor: Self) -> bool {
        let Ok(anc_depth) = ancestor.depth() else {
            return false;
        };
        if anc_depth == 0 {
            return true;
        }
        let mask = (1u64 << ((anc_depth as u32) * 8)) - 1;
        (self.0 & mask) == ancestor.0
    }
}

/// Protocol tunnel multiplexed over the USB4 / Thunderbolt 4 fabric.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TunnelKind {
    Pcie,
    DisplayPort,
    Usb3,
    HostInterface,
}

/// Active bandwidth reservation anchored to a USB4 route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usb4Tunnel {
    pub tunnel_id: u32,
    pub route: RouteString,
    pub kind: TunnelKind,
    pub bandwidth_mbps: u32,
}

/// Enumerated USB4 host router, hub, or peripheral node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Usb4Device {
    pub route: RouteString,
    pub depth: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub label: String,
}

/// Summary emitted after a cascading deepest-first USB4 hot-unplug teardown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotUnplugReport {
    pub removed_routes: Vec<RouteString>,
    pub torn_down_tunnels: Vec<u32>,
    pub reclaimed_mbps: u32,
}

/// USB4 / Thunderbolt 4 topology tree and tunneling bandwidth accounting manager.
pub struct Usb4Topology {
    link_budget_mbps: u32,
    devices: BTreeMap<u64, Usb4Device>,
    tunnels: BTreeMap<u32, Usb4Tunnel>,
    next_tunnel_id: u32,
}

impl Default for Usb4Topology {
    fn default() -> Self {
        Self::new()
    }
}

impl Usb4Topology {
    /// Creates a topology rooted at `RouteString::ROOT` with a `40_000 Mbps` link budget.
    pub fn new() -> Self {
        Self::with_budget(USB4_LINK_BUDGET_MBPS)
    }

    /// Creates a topology with a custom aggregate bandwidth ceiling in Mbps.
    pub fn with_budget(link_budget_mbps: u32) -> Self {
        let mut devices = BTreeMap::new();
        devices.insert(
            RouteString::ROOT.0,
            Usb4Device {
                route: RouteString::ROOT,
                depth: 0,
                vendor_id: 0x8086,
                product_id: 0x0004,
                label: String::from("host-router"),
            },
        );
        Self {
            link_budget_mbps,
            devices,
            tunnels: BTreeMap::new(),
            next_tunnel_id: 1,
        }
    }

    /// Attaches a downstream USB4 device beneath `parent_route` on `port`.
    pub fn attach_device(
        &mut self,
        parent_route: RouteString,
        port: u8,
        vendor_id: u16,
        product_id: u16,
        label: &str,
    ) -> Result<RouteString, &'static str> {
        let parent_depth = self
            .devices
            .get(&parent_route.0)
            .ok_or("USB4_PARENT_NOT_FOUND")?
            .depth;
        let child_route = parent_route.child(parent_depth, port)?;
        if self.devices.contains_key(&child_route.0) {
            return Err("USB4_ROUTE_ALREADY_ATTACHED");
        }
        self.devices.insert(
            child_route.0,
            Usb4Device {
                route: child_route,
                depth: parent_depth + 1,
                vendor_id,
                product_id,
                label: String::from(label),
            },
        );
        Ok(child_route)
    }

    /// Reserves `bandwidth_mbps` for a protocol tunnel ending at `route`.
    pub fn allocate_tunnel(
        &mut self,
        route: RouteString,
        kind: TunnelKind,
        bandwidth_mbps: u32,
    ) -> Result<u32, &'static str> {
        if !self.devices.contains_key(&route.0) {
            return Err("USB4_DEVICE_NOT_FOUND");
        }
        if bandwidth_mbps == 0 {
            return Err("USB4_ZERO_BANDWIDTH");
        }
        let next_total = self
            .allocated_bandwidth_mbps()
            .checked_add(bandwidth_mbps)
            .ok_or("USB4_BANDWIDTH_EXCEEDED")?;
        if next_total > self.link_budget_mbps {
            return Err("USB4_BANDWIDTH_EXCEEDED");
        }
        let id = self.next_tunnel_id;
        self.next_tunnel_id = self.next_tunnel_id.saturating_add(1);
        self.tunnels.insert(
            id,
            Usb4Tunnel {
                tunnel_id: id,
                route,
                kind,
                bandwidth_mbps,
            },
        );
        Ok(id)
    }

    /// Safely tears down `route` and every downstream device deepest-first, releasing tunnels.
    pub fn hot_unplug(&mut self, route: RouteString) -> Result<HotUnplugReport, &'static str> {
        if route == RouteString::ROOT {
            return Err("USB4_CANNOT_UNPLUG_ROOT");
        }
        if !self.devices.contains_key(&route.0) {
            return Err("USB4_DEVICE_NOT_FOUND");
        }

        let mut victims: Vec<(u8, RouteString)> = self
            .devices
            .values()
            .filter(|d| d.route.is_same_or_descendant_of(route))
            .map(|d| (d.depth, d.route))
            .collect();
        victims.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

        let removed_routes: Vec<RouteString> = victims.into_iter().map(|(_, r)| r).collect();
        let mut torn_down_tunnels = Vec::new();
        let mut reclaimed_mbps = 0u32;

        for target in &removed_routes {
            let matching_ids: Vec<u32> = self
                .tunnels
                .values()
                .filter(|t| t.route == *target)
                .map(|t| t.tunnel_id)
                .collect();
            for tid in matching_ids {
                if let Some(tunnel) = self.tunnels.remove(&tid) {
                    reclaimed_mbps = reclaimed_mbps.saturating_add(tunnel.bandwidth_mbps);
                    torn_down_tunnels.push(tid);
                }
            }
            self.devices.remove(&target.0);
        }

        Ok(HotUnplugReport {
            removed_routes,
            torn_down_tunnels,
            reclaimed_mbps,
        })
    }

    pub fn allocated_bandwidth_mbps(&self) -> u32 {
        let mut total = 0u32;
        for tunnel in self.tunnels.values() {
            total = total.saturating_add(tunnel.bandwidth_mbps);
        }
        total
    }

    pub fn available_bandwidth_mbps(&self) -> u32 {
        self.link_budget_mbps
            .saturating_sub(self.allocated_bandwidth_mbps())
    }

    pub fn device_count(&self) -> usize {
        self.devices.len()
    }

    pub fn tunnel_count(&self) -> usize {
        self.tunnels.len()
    }

    pub fn device(&self, route: RouteString) -> Option<&Usb4Device> {
        self.devices.get(&route.0)
    }
}

// ============================================================================
// 4. Mobile Multi-Touch Inertia Tracker & App-Nap Tombstone Freezer
// ============================================================================

/// Single multi-touch finger contact sample in pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchSample {
    pub id: u8,
    pub x: i32,
    pub y: i32,
}

/// Output snapshot emitted by [`TouchGestureTracker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GestureSnapshot {
    pub active_fingers: usize,
    /// Pinch-zoom scale factor in Q8 (`256 == 1.0x`).
    pub zoom_q8: i32,
    /// Accumulated horizontal pan offset in Q8 pixels.
    pub pan_x_q8: i32,
    /// Accumulated vertical pan offset in Q8 pixels.
    pub pan_y_q8: i32,
    /// Horizontal swipe velocity in Q8 pixels per second.
    pub vel_x_q8: i32,
    /// Vertical swipe velocity in Q8 pixels per second.
    pub vel_y_q8: i32,
}

/// Pure-integer multi-touch gesture tracker supporting Q8 pinch-zoom and swipe inertia.
pub struct TouchGestureTracker {
    zoom_q8: i32,
    pan_x_q8: i32,
    pan_y_q8: i32,
    vel_x_q8: i32,
    vel_y_q8: i32,
    friction_q8: i32,
    active_fingers: usize,
    prev_cx: i32,
    prev_cy: i32,
    pinch_start_dist: u64,
    pinch_start_zoom_q8: i32,
}

impl Default for TouchGestureTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl TouchGestureTracker {
    pub const fn new() -> Self {
        Self {
            zoom_q8: SCALE_Q8_ONE,
            pan_x_q8: 0,
            pan_y_q8: 0,
            vel_x_q8: 0,
            vel_y_q8: 0,
            friction_q8: DEFAULT_FRICTION_Q8,
            active_fingers: 0,
            prev_cx: 0,
            prev_cy: 0,
            pinch_start_dist: 0,
            pinch_start_zoom_q8: SCALE_Q8_ONE,
        }
    }

    pub fn set_friction_q8(&mut self, friction_q8: i32) {
        self.friction_q8 = friction_q8.clamp(0, SCALE_Q8_ONE - 1);
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub const fn snapshot(&self) -> GestureSnapshot {
        GestureSnapshot {
            active_fingers: self.active_fingers,
            zoom_q8: self.zoom_q8,
            pan_x_q8: self.pan_x_q8,
            pan_y_q8: self.pan_y_q8,
            vel_x_q8: self.vel_x_q8,
            vel_y_q8: self.vel_y_q8,
        }
    }

    /// Processes the latest contact slice over elapsed `dt_ms` milliseconds.
    pub fn update_contacts(&mut self, contacts: &[TouchSample], dt_ms: u32) -> GestureSnapshot {
        let count = contacts.len();
        if count == 0 {
            self.active_fingers = 0;
            self.pinch_start_dist = 0;
            return self.snapshot();
        }

        let dt = (dt_ms.max(1)) as i64;
        if count == 1 {
            let cx = contacts[0].x;
            let cy = contacts[0].y;
            if self.active_fingers == 1 {
                let dx = (cx - self.prev_cx) as i64;
                let dy = (cy - self.prev_cy) as i64;
                self.pan_x_q8 = self
                    .pan_x_q8
                    .saturating_add((dx * (SCALE_Q8_ONE as i64)) as i32);
                self.pan_y_q8 = self
                    .pan_y_q8
                    .saturating_add((dy * (SCALE_Q8_ONE as i64)) as i32);
                let vx = (dx * (SCALE_Q8_ONE as i64) * 1000) / dt;
                let vy = (dy * (SCALE_Q8_ONE as i64) * 1000) / dt;
                self.vel_x_q8 = vx.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                self.vel_y_q8 = vy.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
            } else {
                self.vel_x_q8 = 0;
                self.vel_y_q8 = 0;
            }
            self.prev_cx = cx;
            self.prev_cy = cy;
            self.pinch_start_dist = 0;
            self.active_fingers = 1;
            return self.snapshot();
        }

        // Two or more contacts: compute pairwise distance and centroid for Q8 pinch-zoom.
        let p0 = contacts[0];
        let p1 = contacts[1];
        let cx = ((p0.x as i64 + p1.x as i64) / 2) as i32;
        let cy = ((p0.y as i64 + p1.y as i64) / 2) as i32;
        let sep_x = (p1.x as i64) - (p0.x as i64);
        let sep_y = (p1.y as i64) - (p0.y as i64);
        let dist_sq = (sep_x * sep_x + sep_y * sep_y) as u64;
        let dist = isqrt_u64(dist_sq).max(1);

        if self.active_fingers < 2 || self.pinch_start_dist == 0 {
            self.pinch_start_dist = dist;
            self.pinch_start_zoom_q8 = self.zoom_q8;
            self.vel_x_q8 = 0;
            self.vel_y_q8 = 0;
        } else {
            let scaled = ((self.pinch_start_zoom_q8 as i64) * (dist as i64))
                / (self.pinch_start_dist as i64);
            self.zoom_q8 = scaled.clamp(SCALE_Q8_MIN as i64, SCALE_Q8_MAX as i64) as i32;
            let dx = (cx - self.prev_cx) as i64;
            let dy = (cy - self.prev_cy) as i64;
            self.pan_x_q8 = self
                .pan_x_q8
                .saturating_add((dx * (SCALE_Q8_ONE as i64)) as i32);
            self.pan_y_q8 = self
                .pan_y_q8
                .saturating_add((dy * (SCALE_Q8_ONE as i64)) as i32);
        }

        self.prev_cx = cx;
        self.prev_cy = cy;
        self.active_fingers = count;
        self.snapshot()
    }

    /// Advances inertial coasting after finger lift and applies Q8 friction deceleration.
    pub fn step_inertia(&mut self, dt_ms: u32) -> GestureSnapshot {
        if self.active_fingers != 0 {
            return self.snapshot();
        }
        let dt = (dt_ms.max(1)) as i64;
        let dx_q8 = ((self.vel_x_q8 as i64) * dt) / 1000;
        let dy_q8 = ((self.vel_y_q8 as i64) * dt) / 1000;
        self.pan_x_q8 = self
            .pan_x_q8
            .saturating_add(dx_q8.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
        self.pan_y_q8 = self
            .pan_y_q8
            .saturating_add(dy_q8.clamp(i32::MIN as i64, i32::MAX as i64) as i32);

        let next_vx = ((self.vel_x_q8 as i64) * (self.friction_q8 as i64)) / (SCALE_Q8_ONE as i64);
        let next_vy = ((self.vel_y_q8 as i64) * (self.friction_q8 as i64)) / (SCALE_Q8_ONE as i64);
        self.vel_x_q8 = if next_vx.abs() < 16 { 0 } else { next_vx as i32 };
        self.vel_y_q8 = if next_vy.abs() < 16 { 0 } else { next_vy as i32 };
        self.snapshot()
    }
}

/// Power lifecycle state of an application managed by [`AppNapManager`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppPowerState {
    Active,
    BackgroundIdle,
    TombstoneFrozen,
}

/// Per-PID accounting entry for the iOS-style App-Nap tombstone freezer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppNapEntry {
    pub pid: u32,
    pub app_name: String,
    pub state: AppPowerState,
    pub last_activity_tick: u64,
    pub pending_ipc_wake_events: u32,
    pub cpu_budget_pct: u8,
    pub tombstone_hash: [u8; 32],
    pub freeze_count: u64,
    pub wake_count: u64,
}

fn compute_tombstone_hash(entry: &AppNapEntry) -> [u8; 32] {
    let mut preimage = Vec::new();
    preimage.extend_from_slice(APP_NAP_DOMAIN_TAG);
    preimage.extend_from_slice(&entry.pid.to_le_bytes());
    preimage.extend_from_slice(&(entry.app_name.len() as u64).to_le_bytes());
    preimage.extend_from_slice(entry.app_name.as_bytes());
    preimage.extend_from_slice(&entry.last_activity_tick.to_le_bytes());
    preimage.extend_from_slice(&entry.freeze_count.to_le_bytes());
    sha256::digest(&preimage)
}

/// iOS-style background app tombstone freezer preserving wake-on-IPC delivery.
pub struct AppNapManager {
    idle_freeze_threshold_ticks: u64,
    apps: BTreeMap<u32, AppNapEntry>,
}

impl AppNapManager {
    pub fn new(idle_freeze_threshold_ticks: u64) -> Self {
        Self {
            idle_freeze_threshold_ticks: idle_freeze_threshold_ticks.max(1),
            apps: BTreeMap::new(),
        }
    }

    /// Registers a running application PID with the App-Nap scheduler.
    pub fn register_app(
        &mut self,
        pid: u32,
        app_name: &str,
        now_tick: u64,
        foreground: bool,
    ) -> Result<(), &'static str> {
        if pid == 0 || app_name.is_empty() {
            return Err("APP_NAP_INVALID_APP");
        }
        let (state, cpu_budget_pct) = if foreground {
            (AppPowerState::Active, 100)
        } else {
            (AppPowerState::BackgroundIdle, 25)
        };
        self.apps.insert(
            pid,
            AppNapEntry {
                pid,
                app_name: String::from(app_name),
                state,
                last_activity_tick: now_tick,
                pending_ipc_wake_events: 0,
                cpu_budget_pct,
                tombstone_hash: [0u8; 32],
                freeze_count: 0,
                wake_count: 0,
            },
        );
        Ok(())
    }

    /// Removes a terminated PID from App-Nap tracking.
    pub fn unregister_app(&mut self, pid: u32) -> bool {
        self.apps.remove(&pid).is_some()
    }

    /// Promotes `pid` to foreground `Active` and demotes other active apps to `BackgroundIdle`.
    pub fn set_foreground(&mut self, pid: u32, now_tick: u64) -> Result<(), &'static str> {
        if !self.apps.contains_key(&pid) {
            return Err("APP_NAP_PID_NOT_FOUND");
        }
        for (&other_pid, entry) in self.apps.iter_mut() {
            if other_pid == pid {
                if entry.state == AppPowerState::TombstoneFrozen {
                    entry.wake_count = entry.wake_count.saturating_add(1);
                    entry.tombstone_hash = [0u8; 32];
                }
                entry.state = AppPowerState::Active;
                entry.cpu_budget_pct = 100;
                entry.last_activity_tick = now_tick;
            } else if entry.state == AppPowerState::Active {
                entry.state = AppPowerState::BackgroundIdle;
                entry.cpu_budget_pct = 25;
                entry.last_activity_tick = now_tick;
            }
        }
        Ok(())
    }

    /// Refreshes activity timestamp for a non-frozen app.
    pub fn record_activity(&mut self, pid: u32, now_tick: u64) -> Result<(), &'static str> {
        let entry = self.apps.get_mut(&pid).ok_or("APP_NAP_PID_NOT_FOUND")?;
        if entry.state == AppPowerState::TombstoneFrozen {
            return Err("APP_NAP_PID_FROZEN");
        }
        entry.last_activity_tick = now_tick;
        Ok(())
    }

    /// Freezes all idle background apps past `idle_freeze_threshold_ticks` into tombstones.
    pub fn sweep_idle(&mut self, now_tick: u64) -> Vec<u32> {
        let threshold = self.idle_freeze_threshold_ticks;
        let mut frozen = Vec::new();
        for entry in self.apps.values_mut() {
            if entry.state == AppPowerState::BackgroundIdle
                && now_tick.saturating_sub(entry.last_activity_tick) >= threshold
            {
                entry.state = AppPowerState::TombstoneFrozen;
                entry.cpu_budget_pct = 0;
                entry.freeze_count = entry.freeze_count.saturating_add(1);
                entry.tombstone_hash = compute_tombstone_hash(entry);
                frozen.push(entry.pid);
            }
        }
        frozen
    }

    /// Delivers a wake-on-IPC event, thawing a tombstone-frozen PID after verifying its seal.
    ///
    /// Returns `Ok(true)` if the PID was thawed from `TombstoneFrozen`, or `Ok(false)` if awake.
    pub fn deliver_ipc_wake(&mut self, pid: u32, now_tick: u64) -> Result<bool, &'static str> {
        let entry = self.apps.get_mut(&pid).ok_or("APP_NAP_PID_NOT_FOUND")?;
        entry.pending_ipc_wake_events = entry.pending_ipc_wake_events.saturating_add(1);
        if entry.state == AppPowerState::TombstoneFrozen {
            let expected = compute_tombstone_hash(entry);
            if !ct_eq_32(&expected, &entry.tombstone_hash) {
                return Err("APP_NAP_TOMBSTONE_CORRUPTED");
            }
            entry.state = AppPowerState::Active;
            entry.cpu_budget_pct = 100;
            entry.last_activity_tick = now_tick;
            entry.tombstone_hash = [0u8; 32];
            entry.wake_count = entry.wake_count.saturating_add(1);
            return Ok(true);
        }
        entry.last_activity_tick = now_tick;
        Ok(false)
    }

    pub fn verify_tombstone(&self, pid: u32) -> bool {
        let Some(entry) = self.apps.get(&pid) else {
            return false;
        };
        if entry.state != AppPowerState::TombstoneFrozen {
            return true;
        }
        let expected = compute_tombstone_hash(entry);
        ct_eq_32(&expected, &entry.tombstone_hash)
    }

    pub fn entry(&self, pid: u32) -> Option<&AppNapEntry> {
        self.apps.get(&pid)
    }

    pub fn frozen_count(&self) -> usize {
        self.apps
            .values()
            .filter(|e| e.state == AppPowerState::TombstoneFrozen)
            .count()
    }
}

// ============================================================================
// Unified Self-Test Across All 4 Silicon & Mobile Power HAL Subsystems
// ============================================================================

/// End-to-end self-test covering GPU GTT/TTM allocation + fence reclamation,
/// ACPI S3 suspend/resume + corruption detection, USB4 topology + hot-unplug,
/// and multi-touch Q8 pinch/inertia + App-Nap tombstone wake-on-IPC.
pub fn silicon_hal_selftest() -> bool {
    // 1. GTT/TTM 4 KiB VRAM allocator with deferred fence reclamation.
    for backend in [
        GttBackend::IntelGen9ToXe,
        GttBackend::AmdRdna,
        GttBackend::VirtioVirgl,
    ] {
        let mut gtt = match GttVramAllocator::new(backend, 0xD000_0000, 16 * VRAM_PAGE_SIZE) {
            Ok(g) => g,
            Err(_) => return false,
        };
        let a1 = match gtt.alloc(6 * VRAM_PAGE_SIZE, 1) {
            Ok(a) => a,
            Err(_) => return false,
        };
        let a2 = match gtt.alloc(4 * VRAM_PAGE_SIZE, 4) {
            Ok(a) => a,
            Err(_) => return false,
        };
        if (a2.start_page % 4) != 0 || gtt.phys_addr(&a1) != 0xD000_0000 {
            return false;
        }
        if gtt.free_pages() != 6 {
            return false;
        }
        // Release a1 behind fence 10: pages remain pinned until fence 10 completes.
        if gtt.free_with_fence(a1.id, 10).is_err() {
            return false;
        }
        if gtt.pending_reclaim_count() != 1 || gtt.free_pages() != 6 {
            return false;
        }
        if gtt.alloc(8 * VRAM_PAGE_SIZE, 1).is_ok() {
            return false;
        }
        // Fence 9 is not enough; fence 10 reclaims all 6 pages cleanly.
        if gtt.retire_fences(9) != 0 || gtt.free_pages() != 6 {
            return false;
        }
        if gtt.retire_fences(10) != 1 || gtt.free_pages() != 12 {
            return false;
        }
        if gtt.alloc(8 * VRAM_PAGE_SIZE, 1).is_err() {
            return false;
        }
    }

    // 2. ACPI S3 suspend/resume context save, exact restore, and corruption detection.
    let mut s3 = S3SleepManager::new();
    let pci = vec![PciRegSnapshot {
        bdf: 0x0010,
        command: 0x0007,
        bar0: 0xE000_0000,
        bar1: 0xE100_0000,
        bar2: 0x0000_0000,
        cache_line_size: 16,
        latency_timer: 64,
    }];
    let lapic = LapicLvtSnapshot {
        apic_id: 0,
        spurious_vec: 0x1FF,
        lvt_timer: 0x0002_0020,
        lvt_lint0: 0x0001_0000,
        lvt_lint1: 0x0000_0400,
        lvt_error: 0x0000_00FE,
        timer_initial_count: 100_000,
        timer_divide_cfg: 3,
    };
    let gop = GopScanoutSnapshot {
        fb_phys: 0xFD00_0000,
        width: 1920,
        height: 1080,
        pitch: 7680,
        bpp: 32,
    };
    let nic = NicRegSnapshot {
        mac: [0x52, 0x54, 0x00, 0x12, 0x34, 0x56],
        rx_ring_phys: 0x0020_0000,
        rx_ring_len: 256,
        rx_ctl: 0x0000_8002,
        tx_ctl: 0x0000_0002,
        int_mask: 0x0000_009D,
    };
    let xhci = XhciRegSnapshot {
        mmio_base: 0xFEB0_0000,
        usbcmd: 0x0000_0005,
        usbsts: 0x0000_0000,
        dnctrl: 0x0000_0002,
        dcbaap: 0x0030_0000,
        config: 32,
    };
    let epoch = match s3.suspend(0x0000_8000, pci.clone(), lapic, gop, nic, xhci) {
        Ok(e) => e,
        Err(_) => return false,
    };
    if epoch != 1 || s3.state() != S3State::Suspended {
        return false;
    }
    let restored = match s3.resume() {
        Ok(r) => r,
        Err(_) => return false,
    };
    if restored.magic != ACPI_S3_MAGIC
        || restored.pci_devices != pci
        || restored.lapic != lapic
        || restored.gop != gop
        || restored.nic != nic
        || restored.xhci != xhci
        || s3.wake_count() != 1
    {
        return false;
    }
    // Second suspend cycle with bit-flip corruption must fail cleanly on resume.
    if s3.suspend(0x0000_8000, pci, lapic, gop, nic, xhci).is_err() {
        return false;
    }
    if let Some(saved) = s3.saved.as_mut() {
        saved.xhci.usbcmd ^= 0x01;
    }
    if s3.resume() != Err("S3_CONTEXT_CHECKSUM_MISMATCH")
        || s3.state() != S3State::CorruptionDetected
    {
        return false;
    }

    // 3. USB4 / Thunderbolt 4 route-string depth 0..=6, bandwidth budget, safe hot-unplug.
    let mut usb4 = Usb4Topology::new();
    let dock = match usb4.attach_device(RouteString::ROOT, 1, 0x8086, 0x1137, "tb4-dock") {
        Ok(r) => r,
        Err(_) => return false,
    };
    let ssd = match usb4.attach_device(dock, 2, 0x144D, 0xA80A, "nvme-enclosure") {
        Ok(r) => r,
        Err(_) => return false,
    };
    let mon = match usb4.attach_device(dock, 3, 0x05AC, 0x9243, "dp-display") {
        Ok(r) => r,
        Err(_) => return false,
    };
    // Verify depth chain reaches USB4_MAX_DEPTH (6) and rejects depth 7.
    let mut chain = mon;
    for d in 3..=USB4_MAX_DEPTH {
        let _ = d;
        chain = match usb4.attach_device(chain, 1, 0x1D6B, 0x0004, "hub") {
            Ok(r) => r,
            Err(_) => return false,
        };
    }
    if usb4.attach_device(chain, 1, 0x1D6B, 0x0004, "too-deep") != Err("USB4_MAX_DEPTH_EXCEEDED") {
        return false;
    }
    if usb4.allocate_tunnel(ssd, TunnelKind::Pcie, 24_000).is_err() {
        return false;
    }
    if usb4.allocate_tunnel(mon, TunnelKind::DisplayPort, 12_000).is_err() {
        return false;
    }
    if usb4.allocate_tunnel(dock, TunnelKind::Usb3, 6_000) != Err("USB4_BANDWIDTH_EXCEEDED") {
        return false;
    }
    if usb4.available_bandwidth_mbps() != 4_000 {
        return false;
    }
    // Hot-unplugging the dock cascades deepest-first and reclaims all 36_000 Mbps.
    let report = match usb4.hot_unplug(dock) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if report.reclaimed_mbps != 36_000
        || report.torn_down_tunnels.len() != 2
        || report.removed_routes.first().copied() != Some(chain)
        || report.removed_routes.last().copied() != Some(dock)
        || usb4.device_count() != 1
        || usb4.available_bandwidth_mbps() != USB4_LINK_BUDGET_MBPS
    {
        return false;
    }

    // 4a. Mobile Multi-Touch Q8 pinch-zoom and swipe inertia deceleration.
    let mut touch = TouchGestureTracker::new();
    let g0 = touch.update_contacts(
        &[
            TouchSample { id: 0, x: 100, y: 100 },
            TouchSample { id: 1, x: 200, y: 100 },
        ],
        16,
    );
    if g0.zoom_q8 != SCALE_Q8_ONE {
        return false;
    }
    let g1 = touch.update_contacts(
        &[
            TouchSample { id: 0, x: 50, y: 100 },
            TouchSample { id: 1, x: 250, y: 100 },
        ],
        16,
    );
    if g1.zoom_q8 != 512 {
        return false;
    }
    // Lift fingers, perform a single-finger swipe, lift, and verify friction deceleration.
    touch.update_contacts(&[], 16);
    touch.update_contacts(&[TouchSample { id: 0, x: 10, y: 20 }], 16);
    let swipe = touch.update_contacts(&[TouchSample { id: 0, x: 50, y: 20 }], 16);
    if swipe.vel_x_q8 <= 0 || swipe.vel_y_q8 != 0 {
        return false;
    }
    touch.update_contacts(&[], 16);
    let pan_before = touch.snapshot().pan_x_q8;
    let coast1 = touch.step_inertia(16);
    let coast2 = touch.step_inertia(16);
    if coast1.pan_x_q8 <= pan_before
        || coast1.vel_x_q8 >= swipe.vel_x_q8
        || coast2.vel_x_q8 >= coast1.vel_x_q8
    {
        return false;
    }

    // 4b. App-Nap tombstone freezer suspending idle PIDs with wake-on-IPC thaw.
    let mut nap = AppNapManager::new(100);
    if nap.register_app(101, "notes", 0, true).is_err()
        || nap.register_app(202, "music", 0, false).is_err()
    {
        return false;
    }
    if !nap.sweep_idle(50).is_empty() {
        return false;
    }
    let frozen = nap.sweep_idle(100);
    if frozen != vec![202u32] || nap.frozen_count() != 1 || !nap.verify_tombstone(202) {
        return false;
    }
    if nap.entry(202).map(|e| e.cpu_budget_pct) != Some(0) {
        return false;
    }
    // Delivering IPC thaws PID 202 back to Active with wake counter incremented.
    let thawed = match nap.deliver_ipc_wake(202, 120) {
        Ok(t) => t,
        Err(_) => return false,
    };
    if !thawed
        || nap.frozen_count() != 0
        || nap.entry(202).map(|e| (e.state, e.pending_ipc_wake_events, e.wake_count))
            != Some((AppPowerState::Active, 1, 1))
    {
        return false;
    }

    serial_println!(
        "[wmos] silicon_hal selftest ok gtt=ok s3=verified usb4=ok touch=q8 app_nap=ok"
    );
    true
}
