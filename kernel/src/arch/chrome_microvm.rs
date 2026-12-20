//! End-to-end WMOS Hardware VT-x / AMD-V Linux Chrome MicroVM Orchestrator (`v59.0.0`).
//!
//! Wires together:
//! - [`crate::arch::vmx_hw`]: Real Intel VT-x/EPT and AMD-V SVM/NPT hypervisor execution.
//! - [`crate::arch::linux_boot`]: Linux `x86_64` `bzImage` parser, `boot_params`, GDT, and 4 GiB identity paging.
//! - [`crate::arch::microvm_dev`]: Virtual COM1 UART 16550, VirtIO-MMIO v2 Blk/Net, and `WMFB`/`WMIN` Chrome bridge.
//! - [`crate::fs`] & [`crate::drivers::nic`]: Offline `/disk/linux/` or `/usb/linux/` discovery and NIC MAC binding.

#![allow(dead_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::linux_boot::{
    self, build_boot_params, build_cmdline_bytes, build_default_chrome_cmdline,
    build_guest_gdt_bytes, build_guest_identity_pt_4gib, parse_bzimage_header, BOOT_PARAMS_GPA,
    CMDLINE_GPA, DEFAULT_INITRD_GPA, GDT_GPA, KERNEL_LOAD_GPA,
};
use crate::arch::microvm_dev::{
    ChromeMicroVmSurface, ChromeState, InputEventKind, SharedInputEvent, VirtualUart16550,
    VirtioMmioDevice, SHARED_FB_MAGIC, VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, VIRTIO_NET_GPA,
    VIRTIO_NET_IRQ,
};
use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::arch::vmx_hw::{self, HwMicroVm, HwMicroVmReport, HwVirtBackend, HwVirtCaps};
use crate::drivers::nic;
use crate::fs;
use crate::gfx::fb::Framebuffer;
use crate::mem::pmm;
use crate::serial_println;

/// Shared framebuffer dimensions allocated inside the kernel heap for the MicroVM Chrome surface.
pub const CHROME_SURFACE_W: u32 = 320;
pub const CHROME_SURFACE_H: u32 = 200;

/// Default guest physical stack pointer below the EBDA / low-memory boundary during `startup_64`.
const LINUX_ENTRY_RSP: u64 = 0x0009_0000;
/// Default guest RAM budget requested when booting a Linux `bzImage` (clamped to available PMM frames).
const LINUX_DEFAULT_RAM_MIB: u64 = 128;
/// Minimum host PMM frame reserve kept untouched when allocating guest RAM.
const HOST_PMM_RESERVE_FRAMES: usize = 2048;
/// Minimum guest RAM allowed to attempt a direct Linux `bzImage` boot (16 MiB).
const LINUX_MIN_RAM_FRAMES: usize = 4096;
/// Default MAC address assigned to the MicroVM VirtIO-Net device when no host NIC is present.
const DEFAULT_GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x59, 0x00, 0x01];

/// High-level lifecycle state of the integrated Linux Chrome MicroVM runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChromeBootState {
    Idle,
    DemoReady,
    LinuxBooting,
    LinuxRunning,
    DiskMissing,
}

impl ChromeBootState {
    /// Returns a concise identifier for serial and UI telemetry.
    pub const fn as_str(self) -> &'static str {
        match self {
            ChromeBootState::Idle => "idle",
            ChromeBootState::DemoReady => "demo-ready",
            ChromeBootState::LinuxBooting => "linux-booting",
            ChromeBootState::LinuxRunning => "linux-running",
            ChromeBootState::DiskMissing => "disk-missing",
        }
    }
}

/// Offline Linux Chrome MicroVM artifacts discovered under `/disk/linux/` or `/usb/linux/`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OfflineLinuxAssets {
    pub root: Option<&'static str>,
    pub vmlinuz_path: Option<String>,
    pub vmlinuz_bytes: Option<usize>,
    pub initramfs_path: Option<String>,
    pub initramfs_bytes: Option<usize>,
    pub rootfs_path: Option<String>,
    pub rootfs_bytes: Option<usize>,
}

impl OfflineLinuxAssets {
    /// Returns `true` when at least a bootable Linux `vmlinuz` (`bzImage`) is present offline.
    pub fn has_kernel(&self) -> bool {
        self.vmlinuz_bytes.is_some()
    }

    /// Returns `true` when both `vmlinuz` and `chrome-rootfs.ext4` are mounted offline.
    pub fn is_ready(&self) -> bool {
        self.vmlinuz_bytes.is_some() && self.rootfs_bytes.is_some()
    }
}

/// Result returned by [`run_hw_microvm_chrome_demo`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChromeDemoStatus {
    pub backend: HwVirtBackend,
    pub hw_executed: bool,
    pub ept_or_npt_built: bool,
    pub exits: u64,
    pub guest_out: String,
    pub url: String,
    pub frame_seq: u32,
    pub surface_w: u32,
    pub surface_h: u32,
    pub disk_ready: bool,
    pub ok: bool,
}

/// Lock-free telemetry snapshot consumed by `BrowserApp` and the `microvm` shell command.
#[derive(Clone, Debug)]
pub struct MicroVmStatusSnapshot {
    pub caps: HwVirtCaps,
    pub assets: OfflineLinuxAssets,
    pub boot_state: ChromeBootState,
    pub frame_seq: u32,
    pub surface_w: u32,
    pub surface_h: u32,
    pub active_url: String,
    pub last_backend: HwVirtBackend,
    pub last_hw_executed: bool,
    pub last_ept_or_npt_built: bool,
    pub last_exits: u64,
    pub last_guest_out: String,
    pub input_events_pushed: u64,
}

/// Global IRQ-safe MicroVM runtime coordinating devices, shared Chrome surface, and execution status.
pub struct ChromeMicroVmRuntime {
    surface: ChromeMicroVmSurface,
    uart: VirtualUart16550,
    vblk: VirtioMmioDevice,
    vnet: VirtioMmioDevice,
    active_url: String,
    boot_state: ChromeBootState,
    last_report: Option<HwMicroVmReport>,
    input_events_pushed: u64,
}

impl ChromeMicroVmRuntime {
    /// Initializes a new MicroVM runtime with default COM1, VirtIO-Blk/Net, and shared Chrome surface.
    pub fn new() -> Result<Self, &'static str> {
        let surface = ChromeMicroVmSurface::new(CHROME_SURFACE_W, CHROME_SURFACE_H)?;
        let mut uart = VirtualUart16550::new();
        uart.set_forward_serial(true);
        let mac = nic::info()
            .map(|i| i.mac)
            .unwrap_or(DEFAULT_GUEST_MAC);
        Ok(Self {
            surface,
            uart,
            vblk: VirtioMmioDevice::new_blk(VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, Vec::new()),
            vnet: VirtioMmioDevice::new_net(VIRTIO_NET_GPA, VIRTIO_NET_IRQ, mac),
            active_url: String::from("https://qq.com/"),
            boot_state: ChromeBootState::Idle,
            last_report: None,
            input_events_pushed: 0,
        })
    }

    /// Reads offline Linux `bzImage` (plus optional initramfs & rootfs) from VFS and executes direct 64-bit boot.
    pub fn boot_linux_bzimage_from_vfs(&mut self) -> Result<String, &'static str> {
        let assets = probe_offline_assets();
        let Some(kernel_path) = assets.vmlinuz_path.clone() else {
            self.boot_state = ChromeBootState::DiskMissing;
            return Err("Offline Linux kernel missing (/disk/linux/vmlinuz or /usb/linux/vmlinuz)");
        };

        let bzimage = fs::read(&kernel_path).ok_or("Failed to read offline Linux vmlinuz from VFS")?;
        let initrd = assets
            .initramfs_path
            .as_deref()
            .and_then(fs::read)
            .unwrap_or_default();
        let rootfs = assets
            .rootfs_path
            .as_deref()
            .and_then(fs::read)
            .unwrap_or_default();

        let info = parse_bzimage_header(&bzimage)?;
        let pmm_stats = pmm::stats();
        let usable_frames = pmm_stats.free_frames.saturating_sub(HOST_PMM_RESERVE_FRAMES);
        let target_frames = ((LINUX_DEFAULT_RAM_MIB as usize) * 1024 * 1024) / 4096;
        let ram_frames = target_frames.min(usable_frames);
        if ram_frames < LINUX_MIN_RAM_FRAMES {
            return Err("Insufficient free PMM RAM for Linux bzImage MicroVM");
        }
        let ram_bytes = ram_frames * 4096;
        let ram_mib = (ram_bytes as u64) / (1024 * 1024);

        let initrd_gpa = if initrd.is_empty() {
            0
        } else {
            DEFAULT_INITRD_GPA
        };
        let initrd_end = initrd_gpa.saturating_add(initrd.len() as u64);
        if !initrd.is_empty() && initrd_end > ram_bytes as u64 {
            return Err("Initramfs exceeds allocated MicroVM guest RAM");
        }

        let payload_end = KERNEL_LOAD_GPA.saturating_add(info.payload_len as u64);
        if payload_end > ram_bytes as u64 {
            return Err("Linux bzImage payload exceeds allocated MicroVM guest RAM");
        }

        let cmdline = build_default_chrome_cmdline(ram_mib);
        let boot_params = build_boot_params(
            ram_bytes as u64,
            &cmdline,
            initrd_gpa,
            initrd.len() as u64,
            &bzimage,
        );
        let cmdline_bytes = build_cmdline_bytes(&cmdline);
        let gdt_bytes = build_guest_gdt_bytes();
        let pt4g = build_guest_identity_pt_4gib();
        let entry_rip = KERNEL_LOAD_GPA.saturating_add(info.entry_64_offset);

        let mut vm = HwMicroVm::new(ram_bytes, linux_boot::PML4_GPA, entry_rip, LINUX_ENTRY_RSP)?;
        {
            let mem = vm.memory_mut();
            mem.write_guest(BOOT_PARAMS_GPA, &boot_params)?;
            mem.write_guest(GDT_GPA, &gdt_bytes)?;
            for i in 0..pt4g.page_count() {
                if let (Some(gpa), Some(page)) = (pt4g.page_gpa(i), pt4g.page_bytes(i)) {
                    mem.write_guest(gpa, &page)?;
                }
            }
            mem.write_guest(CMDLINE_GPA, &cmdline_bytes)?;
            mem.write_guest(KERNEL_LOAD_GPA, &bzimage[info.payload_offset..])?;
            if !initrd.is_empty() {
                mem.write_guest(DEFAULT_INITRD_GPA, &initrd)?;
            }
        }

        self.uart = VirtualUart16550::new();
        self.uart.set_forward_serial(true);
        let mac = nic::info()
            .map(|i| i.mac)
            .unwrap_or(DEFAULT_GUEST_MAC);
        self.vblk = VirtioMmioDevice::new_blk(VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, rootfs);
        self.vnet = VirtioMmioDevice::new_net(VIRTIO_NET_GPA, VIRTIO_NET_IRQ, mac);
        self.boot_state = ChromeBootState::LinuxBooting;
        self.surface.set_chrome_state(ChromeState::Booting);

        let report = vm.run_until_halt(1024);
        let summary = format!(
            "Linux bzImage booted backend={} hw_exec={} exits={} ram={}MiB initrd={}B guest_out={}",
            report.backend.as_str(),
            report.hw_executed,
            report.exits,
            ram_mib,
            initrd.len(),
            report.guest_out.trim_end_matches('\n')
        );
        self.boot_state = if report.error.is_none() {
            ChromeBootState::LinuxRunning
        } else {
            ChromeBootState::Idle
        };
        if report.error.is_none() {
            self.surface.set_chrome_state(ChromeState::Ready);
        } else {
            self.surface.set_chrome_state(ChromeState::Crashed);
        }
        self.last_report = Some(report);
        Ok(summary)
    }

    /// Writes `url` into the `WMIN` URL mailbox, triggers navigation, and repaints demo surface when active.
    pub fn navigate_url(&mut self, url: &str) -> bool {
        let trimmed = url.trim();
        let target = if trimmed.is_empty() {
            "https://qq.com/"
        } else {
            trimmed
        };
        if !self.surface.write_url_and_navigate(0, target) {
            return false;
        }
        self.active_url = String::from(target);
        self.input_events_pushed = self.input_events_pushed.saturating_add(1);
        if self.boot_state == ChromeBootState::DemoReady {
            let backend = self
                .last_report
                .as_ref()
                .map(|r| r.backend)
                .unwrap_or(HwVirtBackend::None);
            let hw_exec = self
                .last_report
                .as_ref()
                .map(|r| r.hw_executed)
                .unwrap_or(false);
            let exits = self.last_report.as_ref().map(|r| r.exits).unwrap_or(0);
            let guest_out = self
                .last_report
                .as_ref()
                .map(|r| r.guest_out.clone())
                .unwrap_or_default();
            render_demo_frame(
                &mut self.surface,
                backend,
                hw_exec,
                exits,
                &guest_out,
                &self.active_url,
            );
        }
        true
    }
}

static CHROME_MICROVM_RT: TicketSpinLock<Option<ChromeMicroVmRuntime>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "chrome_microvm_rt");

fn with_runtime<R>(f: impl FnOnce(&mut ChromeMicroVmRuntime) -> R) -> Option<R> {
    let mut guard = CHROME_MICROVM_RT.lock();
    if guard.is_none() {
        *guard = ChromeMicroVmRuntime::new().ok();
    }
    guard.as_mut().map(f)
}

fn check_asset(path: &str) -> Option<(String, usize)> {
    fs::file_size(path).map(|sz| (String::from(path), sz))
}

/// Probes `/disk/linux/` and `/usb/linux/` for offline Linux Chrome MicroVM images without reading file payloads.
pub fn probe_offline_assets() -> OfflineLinuxAssets {
    for root in ["/disk/linux", "/usb/linux"] {
        let vmlinuz = check_asset(&format!("{}/vmlinuz", root));
        let initramfs = check_asset(&format!("{}/initramfs.cpio.gz", root));
        let rootfs = check_asset(&format!("{}/chrome-rootfs.ext4", root));
        if vmlinuz.is_some() || initramfs.is_some() || rootfs.is_some() {
            return OfflineLinuxAssets {
                root: Some(root),
                vmlinuz_bytes: vmlinuz.as_ref().map(|(_, s)| *s),
                vmlinuz_path: vmlinuz.map(|(p, _)| p),
                initramfs_bytes: initramfs.as_ref().map(|(_, s)| *s),
                initramfs_path: initramfs.map(|(p, _)| p),
                rootfs_bytes: rootfs.as_ref().map(|(_, s)| *s),
                rootfs_path: rootfs.map(|(p, _)| p),
            };
        }
    }
    OfflineLinuxAssets::default()
}

/// Returns a lock-free snapshot of hardware virtualization caps, offline disk assets, and MicroVM status.
pub fn status_snapshot() -> MicroVmStatusSnapshot {
    let caps = vmx_hw::probe_hw_virt();
    let assets = probe_offline_assets();
    let rt = with_runtime(|r| {
        let (last_backend, last_hw_executed, last_ept_or_npt_built, last_exits, last_guest_out) =
            match &r.last_report {
                Some(rep) => (
                    rep.backend,
                    rep.hw_executed,
                    rep.ept_or_npt_built,
                    rep.exits,
                    rep.guest_out.clone(),
                ),
                None => (caps.backend, false, false, 0, String::new()),
            };
        (
            r.boot_state,
            r.surface.header().frame_seq,
            r.surface.header().width,
            r.surface.header().height,
            r.active_url.clone(),
            last_backend,
            last_hw_executed,
            last_ept_or_npt_built,
            last_exits,
            last_guest_out,
            r.input_events_pushed,
        )
    });

    match rt {
        Some((
            boot_state,
            frame_seq,
            surface_w,
            surface_h,
            active_url,
            last_backend,
            last_hw_executed,
            last_ept_or_npt_built,
            last_exits,
            last_guest_out,
            input_events_pushed,
        )) => MicroVmStatusSnapshot {
            caps,
            assets,
            boot_state,
            frame_seq,
            surface_w,
            surface_h,
            active_url,
            last_backend,
            last_hw_executed,
            last_ept_or_npt_built,
            last_exits,
            last_guest_out,
            input_events_pushed,
        },
        None => MicroVmStatusSnapshot {
            caps,
            assets,
            boot_state: ChromeBootState::Idle,
            frame_seq: 0,
            surface_w: CHROME_SURFACE_W,
            surface_h: CHROME_SURFACE_H,
            active_url: String::from("https://qq.com/"),
            last_backend: caps.backend,
            last_hw_executed: false,
            last_ept_or_npt_built: false,
            last_exits: 0,
            last_guest_out: String::new(),
            input_events_pushed: 0,
        },
    }
}

/// Forwards a URL navigation into the `WMIN` URL mailbox and refreshes the active demo frame if running.
pub fn navigate_url(url: &str) -> bool {
    with_runtime(|r| r.navigate_url(url)).unwrap_or(false)
}

/// Pushes an input event (mouse, wheel, or key) into the `WMIN` SPSC input ring.
pub fn push_input_event(ev: SharedInputEvent) -> bool {
    with_runtime(|r| {
        let ok = r.surface.push_input_event(ev);
        if ok {
            r.input_events_pushed = r.input_events_pushed.saturating_add(1);
        }
        ok
    })
    .unwrap_or(false)
}

/// Blits the shared `WMFB` Chrome framebuffer into a WMOS [`Framebuffer`] rectangle and returns `frame_seq`.
pub fn blit_surface(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize) -> u32 {
    with_runtime(|r| {
        let seq = r.surface.header().frame_seq;
        if seq > 0 {
            r.surface.blit_to_wmos_fb(fb, x, y, w, h);
        }
        seq
    })
    .unwrap_or(0)
}

/// Attempts direct 64-bit boot of `/disk/linux/vmlinuz` (or `/usb/linux/vmlinuz`) inside the hardware MicroVM.
pub fn boot_linux_bzimage() -> Result<String, &'static str> {
    with_runtime(|r| r.boot_linux_bzimage_from_vfs())
        .unwrap_or(Err("Failed to initialize ChromeMicroVmRuntime"))
}

/// Runs the real hardware VT-x / AMD-V MicroVM selftest and commits a live `WMFB` + `WMIN` Chrome frame.
pub fn run_hw_microvm_chrome_demo(url: &str) -> ChromeDemoStatus {
    let target_url = if url.trim().is_empty() {
        "https://qq.com/"
    } else {
        url.trim()
    };
    let assets = probe_offline_assets();
    let hw_report = vmx_hw::hw_microvm_selftest();

    let (frame_seq, surface_w, surface_h, mailbox_ok) = with_runtime(|r| {
        while r.surface.pop_input_event().is_some() {}
        let write_ok = r.surface.write_url_and_navigate(0, target_url);
        let popped = r.surface.pop_input_event().and_then(|ev| ev.decode());
        let roundtrip_ok = write_ok
            && popped == Some(InputEventKind::NavigateUrl { slot_idx: 0 })
            && r.surface.read_url_slot(0) == Some(target_url)
            && r.surface.validate_header()
            && r.surface.header().magic == SHARED_FB_MAGIC;

        r.active_url = String::from(target_url);
        r.boot_state = ChromeBootState::DemoReady;
        render_demo_frame(
            &mut r.surface,
            hw_report.backend,
            hw_report.hw_executed,
            hw_report.exits,
            &hw_report.guest_out,
            target_url,
        );
        let seq = r.surface.header().frame_seq;
        let w = r.surface.header().width;
        let h = r.surface.header().height;
        r.last_report = Some(hw_report.clone());
        (seq, w, h, roundtrip_ok)
    })
    .unwrap_or((0, 0, 0, false));

    let hw_ok = hw_report.ept_or_npt_built
        && (hw_report.backend == HwVirtBackend::None
            || (hw_report.hw_executed && hw_report.guest_out.contains("HELLO_FROM_HW_MICROVM")));

    ChromeDemoStatus {
        backend: hw_report.backend,
        hw_executed: hw_report.hw_executed,
        ept_or_npt_built: hw_report.ept_or_npt_built,
        exits: hw_report.exits,
        guest_out: hw_report.guest_out,
        url: String::from(target_url),
        frame_seq,
        surface_w,
        surface_h,
        disk_ready: assets.is_ready(),
        ok: hw_ok && mailbox_ok && frame_seq > 0,
    }
}

/// Runs end-to-end MicroVM self-tests across `linux_boot`, `microvm_dev`, `vmx_hw`, and `WMFB`/`WMIN` bridge.
pub fn chrome_microvm_selftest() -> bool {
    let linux_ok = linux_boot::linux_boot_selftest();
    let dev_ok = crate::arch::microvm_dev::microvm_dev_selftest();
    let demo = run_hw_microvm_chrome_demo("https://qq.com/");
    let ok = linux_ok && dev_ok && demo.ok;
    if ok {
        serial_println!(
            "[wmos] chrome_microvm selftest ok backend={} hw_exec={} linux_boot=ok dev=ok shm_chrome=ok",
            demo.backend.as_str(),
            demo.hw_executed
        );
    } else {
        serial_println!(
            "[wmos] chrome_microvm selftest fail backend={} hw_exec={} linux_boot={} dev={} shm_chrome={}",
            demo.backend.as_str(),
            demo.hw_executed,
            if linux_ok { "ok" } else { "fail" },
            if dev_ok { "ok" } else { "fail" },
            if demo.ok { "ok" } else { "fail" }
        );
    }
    ok
}

// Compact pure-integer 5x7 uppercase/ASCII bitmap glyphs for crisp `WMFB` demo frame text.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch.to_ascii_uppercase() {
        'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
        'D' => [0x1C, 0x12, 0x11, 0x11, 0x11, 0x12, 0x1C],
        'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
        'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
        'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
        'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
        'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
        'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
        'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
        'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
        'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
        'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
        'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
        'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
        'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
        'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
        'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F],
        '3' => [0x1E, 0x01, 0x01, 0x0E, 0x01, 0x01, 0x1E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x0E, 0x10, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x01, 0x0E],
        ':' => [0x00, 0x0C, 0x0C, 0x00, 0x0C, 0x0C, 0x00],
        '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
        '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
        '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
        '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
        ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
        '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
        ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
        '?' => [0x0E, 0x11, 0x01, 0x06, 0x04, 0x00, 0x04],
        '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
        '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
        ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
        ' ' => [0x00; 7],
        _ => [0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00],
    }
}

fn fill_rect(surf: &mut ChromeMicroVmSurface, x: u32, y: u32, w: u32, h: u32, bgra: u32) {
    let sw = surf.header().width;
    let sh = surf.header().height;
    let x1 = x.saturating_add(w).min(sw);
    let y1 = y.saturating_add(h).min(sh);
    for py in y..y1 {
        for px in x..x1 {
            surf.set_pixel(px, py, bgra);
        }
    }
}

fn draw_text(surf: &mut ChromeMicroVmSurface, x: u32, y: u32, text: &str, bgra: u32, max_chars: usize) {
    let mut cx = x;
    for ch in text.chars().take(max_chars) {
        let rows = glyph_5x7(ch);
        for (ry, bits) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if (bits & (1 << (4 - rx))) != 0 {
                    surf.set_pixel(cx + rx, y + ry as u32, bgra);
                }
            }
        }
        cx = cx.saturating_add(6);
    }
}

fn render_demo_frame(
    surf: &mut ChromeMicroVmSurface,
    backend: HwVirtBackend,
    hw_exec: bool,
    exits: u64,
    guest_out: &str,
    url: &str,
) {
    let w = surf.header().width;
    let h = surf.header().height;

    // Background canvas and top Linux Chrome window chrome strip.
    fill_rect(surf, 0, 0, w, h, 0x0011_1827);
    fill_rect(surf, 0, 0, w, 24, 0x001F_2937);
    // macOS/Chrome accent dots inside the guest frame.
    fill_rect(surf, 8, 9, 6, 6, 0x00EF_4444);
    fill_rect(surf, 18, 9, 6, 6, 0x00F5_9E0B);
    fill_rect(surf, 28, 9, 6, 6, 0x0010_B981);
    draw_text(surf, 44, 8, "WMOS LINUX CHROME MICROVM", 0x00F3_F4F6, 42);

    // Simulated inner omnibox bar displaying the WMIN mailbox URL.
    fill_rect(surf, 8, 30, w - 16, 18, 0x000F_172A);
    fill_rect(surf, 8, 30, w - 16, 1, 0x0033_4155);
    fill_rect(surf, 8, 47, w - 16, 1, 0x0033_4155);
    draw_text(surf, 14, 36, url, 0x0093_C5FD, 48);

    // Live hardware virtualization status card.
    fill_rect(surf, 12, 58, w - 24, 126, 0x001E_293B);
    fill_rect(surf, 12, 58, w - 24, 3, if hw_exec { 0x0010_B981 } else { 0x0038_BDF8 });

    let backend_line = format!(
        "BACKEND: {}  HW_EXEC: {}",
        backend.as_str(),
        if hw_exec { "TRUE" } else { "FALSE" }
    );
    draw_text(surf, 22, 72, &backend_line, if hw_exec { 0x006E_E7B7 } else { 0x007D_D3FC }, 46);

    let exits_line = format!("VM-EXITS: {}  FB: WMFB  IN: WMIN", exits);
    draw_text(surf, 22, 90, &exits_line, 0x00E2_E8F0, 46);

    let guest_line = format!(
        "UART: {}",
        if guest_out.trim().is_empty() {
            "EPT/NPT READY (ENABLE VT-X/SVM)"
        } else {
            guest_out.trim_end_matches('\n')
        }
    );
    draw_text(surf, 22, 108, &guest_line, 0x00FC_D34D, 46);

    // Subtle visual bar representing live Blink/V8 guest readiness.
    fill_rect(surf, 22, 128, w - 44, 10, 0x000F_172A);
    let fill_w = if hw_exec { w - 48 } else { (w - 48) / 2 };
    fill_rect(surf, 24, 130, fill_w, 6, if hw_exec { 0x0010_B981 } else { 0x003B_82F6 });

    draw_text(surf, 22, 150, "SHM 0XE0000000 -> WMOS CHROME", 0x00CB_D5E1, 46);
    draw_text(surf, 22, 166, "PUT VMLINUZ + ROOTFS IN /DISK/LINUX/", 0x0094_A3B8, 46);

    surf.set_chrome_state(ChromeState::Ready);
    surf.commit_frame(0, 0, w, h);
}
