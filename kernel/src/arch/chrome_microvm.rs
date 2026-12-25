//! End-to-end WMOS Hardware VT-x / AMD-V Linux Chrome MicroVM Orchestrator (`v72.0.0`).
//!
//! Wires together:
//! - [`crate::arch::vmx_hw`]: Real Intel VT-x/EPT and AMD-V SVM/NPT hypervisor execution with zero-copy external frames.
//! - [`crate::arch::linux_boot`]: Linux `x86_64` `bzImage` parser, `boot_params`, GDT, and 4 GiB identity paging.
//! - [`crate::arch::microvm_io`]: Guest MSR bank, CPUID sanitizer, legacy PC chipset, virtual LAPIC, and MMIO decoder.
//! - [`crate::arch::microvm_dev`]: Virtual COM1 UART 16550, VirtIO-MMIO v2 Blk/Net, and PMM-backed `WMFB`/`WMIN` bridge.
//! - [`crate::fs`] & [`crate::drivers::nic`]: Offline `/disk/linux/` or `/usb/linux/` discovery and NIC MAC binding.

#![allow(dead_code)]

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use crate::arch::linux_boot::{
    self, build_boot_params, build_cmdline_bytes, build_guest_gdt_bytes,
    build_guest_identity_pt_4gib, build_session_cmdline, parse_bzimage_header, BOOT_PARAMS_GPA,
    CMDLINE_GPA, GDT_GPA, GUEST_TSS_GPA, KERNEL_LOAD_GPA,
};
use crate::arch::microvm_dev::{
    self, ChromeMicroVmSurface, ChromeState, GuestMemoryAccess, InputEventKind, SharedInputEvent,
    SharedInputRing, VirtualUart16550, VirtioMmioDevice, MMIO_REG_CONFIG_BASE,
    MMIO_REG_DEVICE_FEATURES, MMIO_REG_DEVICE_FEATURES_SEL, MMIO_REG_QUEUE_DESC_LOW,
    MMIO_REG_QUEUE_DEVICE_LOW, MMIO_REG_QUEUE_DRIVER_LOW, MMIO_REG_QUEUE_NOTIFY,
    MMIO_REG_QUEUE_NUM, MMIO_REG_QUEUE_READY, MMIO_REG_QUEUE_SEL, MMIO_REG_STATUS,
    SHARED_AUDIO_SET_VOLUME, SHARED_CLIPBOARD_DIR_HOST_TO_GUEST, SHARED_FB_GPA, SHARED_FB_MAGIC,
    SHARED_FB_MAX_HEIGHT, SHARED_FB_MAX_WIDTH, SHARED_INPUT_GPA, SHARED_INPUT_VERSION,
    SHARED_MOUSE_RIGHT_CLICK, VIRTIO_BLK_F_RO, VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, VIRTIO_BLK_S_IOERR,
    VIRTIO_BLK_S_OK, VIRTIO_BLK_T_FLUSH, VIRTIO_BLK_T_OUT, VIRTIO_MMIO_SIZE, VIRTIO_NET_GPA,
    VIRTIO_NET_IRQ,
};
use crate::arch::microvm_io::{
    self, GuestMsrBank, VirtualChipset, VirtualLapic, LAPIC_GPA, LAPIC_SIZE,
};
use crate::arch::microvm_nat::{self, MicroVmNat, NatStats};
use crate::arch::pit;
use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};
use crate::arch::vmx_hw::{
    self, HwGuestConfig, HwGuestMemory, HwGuestRegs, HwMicroVm, HwMicroVmReport, HwVirtBackend,
    HwVirtCaps, HwVmExit,
};
use crate::drivers::nic;
use crate::fs;
use crate::gfx::fb::Framebuffer;
use crate::mem::pmm;
use crate::serial_println;

/// Shared framebuffer dimensions allocated for the MicroVM Chrome surface.
pub const CHROME_SURFACE_W: u32 = 320;
pub const CHROME_SURFACE_H: u32 = 200;

/// Default guest physical stack pointer below the EBDA / low-memory boundary during `startup_64`.
const LINUX_ENTRY_RSP: u64 = 0x0009_0000;
/// Default guest RAM budget requested when booting an initramfs-only Linux `bzImage`.
const LINUX_DEFAULT_INITRD_RAM_MIB: u64 = 128;
/// Default guest RAM cap when booting with an attached ext4 rootfs image.
const LINUX_DEFAULT_ROOTFS_RAM_MIB: u64 = 1024;
/// Allowed guest RAM bounds (MiB) on the session boot path.
const LINUX_MIN_RAM_MIB: u64 = 64;
const LINUX_MAX_RAM_MIB: u64 = 2048;
/// Host PMM frame reserve kept untouched on the rootfs session path (65536 * 4 KiB = 256 MiB).
const HOST_PMM_RESERVE_FRAMES_SESSION: usize = 65536;
/// Host PMM frame reserve for lightweight initramfs-only boots (2048 * 4 KiB = 8 MiB, matches v62).
const HOST_PMM_RESERVE_FRAMES_INITRD: usize = 2048;
/// Minimum guest RAM allowed to attempt a direct real compressed Linux `bzImage` boot (24 MiB).
const LINUX_MIN_RAM_FRAMES: usize = 6144;
/// Maximum VM-exits executed per host event-loop slice before yielding back to WMOS.
const SESSION_SLICE_MAX_EXITS: u64 = 4096;
/// Wall-clock PIT tick cap (~60 s at 100 Hz) for synchronous `microvm boot`.
const SYNC_BOOT_MAX_TICKS: u64 = 60 * pit::HZ;
const MAX_STRING_IO_STEPS: u64 = 4096;
const MAX_CONSOLE_LINES: usize = 24;
const MAX_PENDING_RX_FRAMES: usize = 32;
/// Default MAC address assigned to the MicroVM VirtIO-Net device when no host NIC is present.
const DEFAULT_GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x60, 0x00, 0x01];

impl GuestMemoryAccess for HwGuestMemory {
    fn read_bytes(&self, gpa: u64, buf: &mut [u8]) -> Result<(), &'static str> {
        self.read_guest(gpa, buf)
    }

    fn write_bytes(&mut self, gpa: u64, data: &[u8]) -> Result<(), &'static str> {
        self.write_guest(gpa, data)
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn regs_to_gpr_array(regs: &HwGuestRegs) -> [u64; 16] {
    [
        regs.rax, regs.rcx, regs.rdx, regs.rbx, regs.rsp, regs.rbp, regs.rsi, regs.rdi, regs.r8,
        regs.r9, regs.r10, regs.r11, regs.r12, regs.r13, regs.r14, regs.r15,
    ]
}

fn gpr_array_to_regs(arr: &[u64; 16], regs: &mut HwGuestRegs) {
    regs.rax = arr[0];
    regs.rcx = arr[1];
    regs.rdx = arr[2];
    regs.rbx = arr[3];
    regs.rsp = arr[4];
    regs.rbp = arr[5];
    regs.rsi = arr[6];
    regs.rdi = arr[7];
    regs.r8 = arr[8];
    regs.r9 = arr[9];
    regs.r10 = arr[10];
    regs.r11 = arr[11];
    regs.r12 = arr[12];
    regs.r13 = arr[13];
    regs.r14 = arr[14];
    regs.r15 = arr[15];
}

fn read_insn_bytes(mem: &HwGuestMemory, guest_cr3: u64, rip: u64, buf: &mut [u8; 15]) -> usize {
    if mem.read_guest_va(guest_cr3, rip, buf).is_ok() {
        return buf.len();
    }
    let page_rem = (4096u64 - (rip & 0xFFF)) as usize;
    let first_len = page_rem.min(buf.len());
    if first_len > 0 && mem.read_guest_va(guest_cr3, rip, &mut buf[..first_len]).is_ok() {
        return first_len;
    }
    0
}

fn size_mask(size: u8) -> u32 {
    match size {
        1 => 0xFF,
        2 => 0xFFFF,
        _ => 0xFFFF_FFFF,
    }
}

fn virtio_mmio_read_sized(dev: &VirtioMmioDevice, offset: u64, size: u8) -> u32 {
    let raw = if offset >= 0x100 {
        dev.mmio_read(offset)
    } else {
        let aligned = offset & !3;
        let shift = ((offset & 3) * 8) as u32;
        dev.mmio_read(aligned) >> shift
    };
    raw & size_mask(size)
}

fn virtio_mmio_write_sized(dev: &mut VirtioMmioDevice, offset: u64, size: u8, val: u32) {
    let masked = val & size_mask(size);
    if offset >= 0x100 {
        dev.mmio_write(offset, masked);
    } else {
        dev.mmio_write(offset & !3, masked);
    }
}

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
    pub shm_zc_ok: bool,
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
    pub shm_zc_ok: bool,
    pub last_exits: u64,
    pub last_guest_out: String,
    pub recent_console: Vec<String>,
    pub input_events_pushed: u64,
    pub session_running: bool,
    pub session_ram_mib: u64,
    pub nat_tx_frames: u64,
    pub nat_rx_frames: u64,
    pub nat_dns_queries: u64,
    pub nat_tcp_active: usize,
    pub nat_udp_proxied: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SliceOutcome {
    Running,
    Ended(&'static str),
}

struct LinuxVmSession {
    vm: HwMicroVm,
    msrs: GuestMsrBank,
    chipset: VirtualChipset,
    lapic: VirtualLapic,
    exits: u64,
    cpuid_exits: u64,
    io_exits: u64,
    hypercalls: u64,
    halted: bool,
    idle_hlts: u64,
    ext_irqs: u64,
    last_injected_tick: u64,
    start_ticks: u64,
    last_uart_bytes: usize,
    uart_idle_exits: u64,
    pending_blk_irq: bool,
    pending_net_irq: bool,
    pending_timer_irq: bool,
    nat: MicroVmNat,
    pending_rx_frames: VecDeque<Vec<u8>>,
    error: Option<&'static str>,
    ram_mib: u64,
    rootfs_bytes: u64,
    extents_count: usize,
    initrd_bytes: usize,
    shm_zc: bool,
    wmin_tail_before: u32,
    is_sync_boot: bool,
    kernel_path: String,
    kernel_bytes: usize,
    load_gpa: u64,
    entry_rip: u64,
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
    last_console_lines: Vec<String>,
    input_events_pushed: u64,
    last_ram_mib: u64,
    session: Option<LinuxVmSession>,
}

fn clamp_rootfs_pref_ram_mib(pref_ram_mib: u64, usable_mib: u64) -> u64 {
    let hi = usable_mib.min(LINUX_MAX_RAM_MIB);
    if hi <= LINUX_MIN_RAM_MIB {
        hi
    } else {
        pref_ram_mib.clamp(LINUX_MIN_RAM_MIB, hi)
    }
}

fn compute_session_ram_mib(
    requested: Option<u64>,
    has_rootfs: bool,
    pref_ram_mib: u64,
) -> Result<(usize, u64), &'static str> {
    let pmm_stats = pmm::stats();
    let reserve_frames = if has_rootfs {
        HOST_PMM_RESERVE_FRAMES_SESSION
    } else {
        HOST_PMM_RESERVE_FRAMES_INITRD
    };
    let usable_frames = pmm_stats.free_frames.saturating_sub(reserve_frames);
    let usable_mib = ((usable_frames as u64) * 4096) / (1024 * 1024);
    let default_mib = if has_rootfs {
        clamp_rootfs_pref_ram_mib(pref_ram_mib, usable_mib)
    } else {
        LINUX_DEFAULT_INITRD_RAM_MIB
    };
    let target_mib = requested
        .map(|m| m.clamp(LINUX_MIN_RAM_MIB, LINUX_MAX_RAM_MIB))
        .unwrap_or(default_mib);
    if has_rootfs && target_mib < 512 {
        serial_println!(
            "[wmos] linux_microvm warning: guest ram={}MiB < 512MiB (free_usable={}MiB)",
            target_mib,
            usable_mib
        );
    }
    let target_frames = ((target_mib as usize) * 1024 * 1024) / 4096;
    let ram_frames = target_frames.min(usable_frames);
    if ram_frames < LINUX_MIN_RAM_FRAMES {
        return Err("Insufficient free PMM RAM for Linux bzImage MicroVM");
    }
    let ram_bytes = ram_frames * 4096;
    let ram_mib = (ram_bytes as u64) / (1024 * 1024);
    Ok((ram_bytes, ram_mib))
}

impl ChromeMicroVmRuntime {
    /// Initializes a new MicroVM runtime with PMM-backed zero-copy `WMFB`/`WMIN` sized up to `1024x768`.
    pub fn new() -> Result<Self, &'static str> {
        let surface = ChromeMicroVmSurface::new_pmm_backed_with_cap(
            CHROME_SURFACE_W,
            CHROME_SURFACE_H,
            SHARED_FB_MAX_WIDTH,
            SHARED_FB_MAX_HEIGHT,
        )
        .or_else(|_| {
            ChromeMicroVmSurface::new_with_cap(
                CHROME_SURFACE_W,
                CHROME_SURFACE_H,
                SHARED_FB_MAX_WIDTH,
                SHARED_FB_MAX_HEIGHT,
            )
        })?;
        let mut uart = VirtualUart16550::new();
        uart.set_forward_serial(true);
        let mac = nic::info().map(|i| i.mac).unwrap_or(DEFAULT_GUEST_MAC);
        Ok(Self {
            surface,
            uart,
            vblk: VirtioMmioDevice::new_blk(VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, Vec::new()),
            vnet: VirtioMmioDevice::new_net(VIRTIO_NET_GPA, VIRTIO_NET_IRQ, mac),
            active_url: String::from("https://qq.com/"),
            boot_state: ChromeBootState::Idle,
            last_report: None,
            last_console_lines: Vec::new(),
            input_events_pushed: 0,
            last_ram_mib: 0,
            session: None,
        })
    }

    fn last_exits_value(&self) -> u64 {
        if let Some(ref s) = self.session {
            s.exits
        } else {
            self.last_report.as_ref().map(|r| r.exits).unwrap_or(0)
        }
    }

    fn active_or_last_ram_mib(&self) -> u64 {
        if let Some(ref s) = self.session {
            s.ram_mib
        } else {
            self.last_ram_mib
        }
    }

    /// Returns the most recent Linux MicroVM serial console lines captured during boot.
    pub fn console_lines(&self) -> Vec<String> {
        self.last_console_lines.clone()
    }

    /// Prepares and starts a persistent Linux MicroVM session backed by initramfs and optional ext4 extents.
    fn start_session_internal(
        &mut self,
        requested_ram_mib: Option<u64>,
        is_sync_boot: bool,
    ) -> Result<String, &'static str> {
        if self.session.is_some() {
            return Err("MicroVM session already running");
        }
        let assets = probe_offline_assets();
        let Some(kernel_path) = assets.vmlinuz_path.clone() else {
            self.boot_state = ChromeBootState::DiskMissing;
            return Err("Offline Linux kernel missing (/disk/linux/vmlinuz or /usb/linux/vmlinuz)");
        };
        let Some(initrd_path) = assets.initramfs_path.clone() else {
            self.boot_state = ChromeBootState::DiskMissing;
            return Err(
                "Offline Linux initramfs missing (/disk/linux/initramfs.cpio.gz or /usb/linux/initramfs.cpio.gz)",
            );
        };

        let bzimage =
            fs::read(&kernel_path).ok_or("Failed to read offline Linux vmlinuz from VFS")?;
        let initrd =
            fs::read(&initrd_path).ok_or("Failed to read offline Linux initramfs from VFS")?;
        if initrd.is_empty() {
            return Err("Offline Linux initramfs is empty");
        }

        let rootfs_meta = match assets.rootfs_path.as_deref() {
            Some(path) => match fs::file_extents_with_bus(path) {
                Some((bus, extents, total_bytes)) if total_bytes > 0 && !extents.is_empty() => {
                    Some((bus, extents, total_bytes))
                }
                _ => {
                    return Err("Failed to map FAT32 extents for chrome-rootfs.ext4");
                }
            },
            None => None,
        };
        let has_rootfs = rootfs_meta.is_some();
        let (rootfs_bytes, extents_count) = match &rootfs_meta {
            Some((_, exts, bytes)) => (*bytes, exts.len()),
            None => (0u64, 0usize),
        };

        let info = parse_bzimage_header(&bzimage)?;
        let pref_ram_mib = if requested_ram_mib.is_none() && has_rootfs {
            crate::prefs::get().microvm_ram_mib as u64
        } else {
            LINUX_DEFAULT_ROOTFS_RAM_MIB
        };
        let (ram_bytes, ram_mib) =
            compute_session_ram_mib(requested_ram_mib, has_rootfs, pref_ram_mib)?;

        let need_span = (info.init_size as u64).max(info.payload_len as u64);
        let load_gpa = if info.pref_address >= 0x0100_0000
            && info.pref_address.saturating_add(need_span) <= ram_bytes as u64
        {
            info.pref_address
        } else if 0x0020_0000u64.saturating_add(info.payload_len as u64) <= ram_bytes as u64 {
            0x0020_0000
        } else {
            KERNEL_LOAD_GPA
        };
        if load_gpa.saturating_add(info.payload_len as u64) > ram_bytes as u64 {
            return Err("Linux bzImage payload exceeds allocated MicroVM guest RAM");
        }

        let initrd_gpa = linux_boot::compute_initrd_gpa(ram_bytes as u64, initrd.len() as u64)
            .ok_or("Initramfs exceeds allocated MicroVM guest RAM")?;
        if initrd_gpa < load_gpa.saturating_add(info.payload_len as u64) {
            return Err("Initramfs overlaps Linux bzImage payload");
        }

        let cmdline = build_session_cmdline(ram_mib, has_rootfs);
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
        let entry_rip = load_gpa.saturating_add(info.entry_64_offset);
        let shm_zc = self.surface.is_pmm_backed();

        let mut vm = HwMicroVm::new_with_config(HwGuestConfig {
            ram_bytes,
            guest_cr3: linux_boot::PML4_GPA,
            entry_rip,
            entry_rsp: LINUX_ENTRY_RSP,
            entry_rsi: BOOT_PARAMS_GPA,
            gdtr_base: GDT_GPA,
            gdtr_limit: 0x27,
            tr_base: GUEST_TSS_GPA,
            tr_limit: 0x67,
            intercept_msrs: true,
        })?;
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
            mem.write_guest(load_gpa, &bzimage[info.payload_offset..])?;
            mem.write_guest(initrd_gpa, &initrd)?;
            if shm_zc {
                mem.map_external_frames(SHARED_FB_GPA, self.surface.fb_phys_frames())?;
                mem.map_external_frames(SHARED_INPUT_GPA, self.surface.input_phys_frames())?;
            }
        }

        self.uart = VirtualUart16550::new();
        self.uart.set_forward_serial(true);
        self.last_console_lines.clear();
        let mac = nic::info().map(|i| i.mac).unwrap_or(DEFAULT_GUEST_MAC);
        self.vblk = match rootfs_meta {
            Some((bus, extents, total_bytes)) => {
                VirtioMmioDevice::new_blk_extents(VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, bus, extents, total_bytes)
            }
            None => VirtioMmioDevice::new_blk(VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, Vec::new()),
        };
        self.vnet = VirtioMmioDevice::new_net(VIRTIO_NET_GPA, VIRTIO_NET_IRQ, mac);
        self.boot_state = ChromeBootState::LinuxBooting;
        self.surface.reset_frame_state();
        self.surface.reset_input_ring();
        let wmin_tail_before = self.surface.guest_wmin_tail();
        let _ = self.surface.write_url_and_navigate(0, "https://qq.com/");
        let _ = self.surface.set_host_clipboard("WMOS_HOST_CLIP_V62");
        let _ = self.surface.push_ime_utf8("中文");
        self.active_url = String::from("https://qq.com/");
        self.input_events_pushed = self.input_events_pushed.saturating_add(3);
        self.last_ram_mib = ram_mib;

        let start_ticks = pit::ticks();
        let kernel_bytes = bzimage.len();
        let initrd_bytes = initrd.len();

        serial_println!(
            "[wmos] linux_microvm session start ram={}MiB rootfs={}B extents={} initrd={}B shm_zc={}",
            ram_mib,
            rootfs_bytes,
            extents_count,
            initrd_bytes,
            shm_zc
        );
        if is_sync_boot {
            serial_println!(
                "[wmos] linux_microvm boot start path={} size={} ram={}MiB load=0x{:x} entry=0x{:x} initrd={}B shm_zc={}",
                kernel_path,
                kernel_bytes,
                ram_mib,
                load_gpa,
                entry_rip,
                initrd_bytes,
                shm_zc
            );
        }

        store_nat_stats(NatStats::default());
        self.session = Some(LinuxVmSession {
            vm,
            msrs: GuestMsrBank::new(),
            chipset: VirtualChipset::new(),
            lapic: VirtualLapic::new(),
            exits: 0,
            cpuid_exits: 0,
            io_exits: 0,
            hypercalls: 0,
            halted: false,
            idle_hlts: 0,
            ext_irqs: 0,
            last_injected_tick: start_ticks,
            start_ticks,
            last_uart_bytes: 0,
            uart_idle_exits: 0,
            pending_blk_irq: false,
            pending_net_irq: false,
            pending_timer_irq: false,
            nat: MicroVmNat::with_guest_mac(mac),
            pending_rx_frames: VecDeque::new(),
            error: None,
            ram_mib,
            rootfs_bytes,
            extents_count,
            initrd_bytes,
            shm_zc,
            wmin_tail_before,
            is_sync_boot,
            kernel_path,
            kernel_bytes,
            load_gpa,
            entry_rip,
        });
        self.boot_state = ChromeBootState::LinuxRunning;

        Ok(format!(
            "ram={}MiB rootfs={}B extents={} initrd={}B shm_zc={}",
            ram_mib, rootfs_bytes, extents_count, initrd_bytes, shm_zc
        ))
    }

    fn session_run_slice(&mut self, max_exits: u64) -> SliceOutcome {
        let outcome = self.session_run_slice_inner(max_exits);
        if let Some(ref s) = self.session {
            LAST_EXITS.store(s.exits, Ordering::Release);
            store_nat_stats(s.nat.stats());
        }
        LAST_FRAME_SEQ.store(self.surface.frame_seq(), Ordering::Release);
        outcome
    }

    fn session_run_slice_inner(&mut self, max_exits: u64) -> SliceOutcome {
        let Some(s) = self.session.as_mut() else {
            return SliceOutcome::Ended("no-session");
        };
        let slice_start_tick = pit::ticks();
        let mut exits_in_slice = 0u64;

        while exits_in_slice < max_exits {
            if exits_in_slice > 0 && pit::ticks() != slice_start_tick {
                break;
            }

            let (exit, next_rip) = match s.vm.step_once() {
                Ok(pair) => pair,
                Err(msg) => {
                    s.error = Some(msg);
                    return SliceOutcome::Ended("vmrun-error");
                }
            };
            s.exits = s.exits.saturating_add(1);
            exits_in_slice = exits_in_slice.saturating_add(1);

            match exit {
                HwVmExit::Cpuid => {
                    s.cpuid_exits = s.cpuid_exits.saturating_add(1);
                    let leaf = s.vm.regs().rax as u32;
                    let subleaf = s.vm.regs().rcx as u32;
                    let raw = vmx_hw::cpuid_raw(leaf, subleaf);
                    let (a, b, c, d) = microvm_io::sanitize_cpuid(leaf, subleaf, raw);
                    let regs = s.vm.regs_mut();
                    regs.rax = a as u64;
                    regs.rbx = b as u64;
                    regs.rcx = c as u64;
                    regs.rdx = d as u64;
                    regs.rip = next_rip;
                }
                HwVmExit::Rdmsr { msr } => {
                    let v = s.msrs.read_msr(msr);
                    let regs = s.vm.regs_mut();
                    regs.rax = v & 0xFFFF_FFFF;
                    regs.rdx = v >> 32;
                    regs.rip = next_rip;
                }
                HwVmExit::Wrmsr { msr, val } => {
                    s.msrs.write_msr(msr, val);
                    s.vm.sync_guest_msr(msr, val);
                    s.vm.regs_mut().rip = next_rip;
                }
                HwVmExit::IoOut { port, size, val } => {
                    s.io_exits = s.io_exits.saturating_add(1);
                    s.chipset.io_out(port, size, val, &mut self.uart);
                    s.vm.regs_mut().rip = next_rip;
                    if s.chipset.reboot_requested {
                        s.halted = true;
                        return SliceOutcome::Ended("guest-reboot");
                    }
                }
                HwVmExit::IoIn { port, size } => {
                    s.io_exits = s.io_exits.saturating_add(1);
                    let v = s.chipset.io_in(port, size, &mut self.uart) as u64;
                    let regs = s.vm.regs_mut();
                    match size {
                        1 => regs.rax = (regs.rax & !0xFF) | (v & 0xFF),
                        2 => regs.rax = (regs.rax & !0xFFFF) | (v & 0xFFFF),
                        _ => regs.rax = v & 0xFFFF_FFFF,
                    }
                    regs.rip = next_rip;
                }
                HwVmExit::IoString {
                    port,
                    size,
                    is_in,
                    rep,
                    addr_size,
                } => {
                    s.io_exits = s.io_exits.saturating_add(1);
                    let addr_mask = match addr_size {
                        2 => 0xFFFFu64,
                        4 => 0xFFFF_FFFFu64,
                        _ => u64::MAX,
                    };
                    let count = if rep {
                        (s.vm.regs().rcx & addr_mask).min(MAX_STRING_IO_STEPS)
                    } else {
                        1
                    };
                    let step = size as u64;
                    let df = (s.vm.regs().rflags & (1 << 10)) != 0;
                    let cr3 = s.vm.guest_cr3();
                    let mut io_err = None;
                    for _ in 0..count {
                        if is_in {
                            let v = s.chipset.io_in(port, size, &mut self.uart);
                            let raw = v.to_le_bytes();
                            let ptr = s.vm.regs().rdi & addr_mask;
                            if let Err(msg) = s
                                .vm
                                .memory_mut()
                                .write_guest_va(cr3, ptr, &raw[..size as usize])
                            {
                                io_err = Some(msg);
                                break;
                            }
                            let next_ptr = if df {
                                ptr.wrapping_sub(step)
                            } else {
                                ptr.wrapping_add(step)
                            } & addr_mask;
                            let regs = s.vm.regs_mut();
                            regs.rdi = (regs.rdi & !addr_mask) | next_ptr;
                        } else {
                            let mut raw = [0u8; 4];
                            let ptr = s.vm.regs().rsi & addr_mask;
                            if let Err(msg) = s
                                .vm
                                .memory()
                                .read_guest_va(cr3, ptr, &mut raw[..size as usize])
                            {
                                io_err = Some(msg);
                                break;
                            }
                            s.chipset
                                .io_out(port, size, u32::from_le_bytes(raw), &mut self.uart);
                            let next_ptr = if df {
                                ptr.wrapping_sub(step)
                            } else {
                                ptr.wrapping_add(step)
                            } & addr_mask;
                            let regs = s.vm.regs_mut();
                            regs.rsi = (regs.rsi & !addr_mask) | next_ptr;
                            if s.chipset.reboot_requested {
                                break;
                            }
                        }
                        if rep {
                            let regs = s.vm.regs_mut();
                            let next_rcx = (regs.rcx & addr_mask).wrapping_sub(1) & addr_mask;
                            regs.rcx = (regs.rcx & !addr_mask) | next_rcx;
                        }
                    }
                    if let Some(msg) = io_err {
                        s.error = Some(msg);
                        return SliceOutcome::Ended("string-io-fault");
                    }
                    s.vm.regs_mut().rip = next_rip;
                    if s.chipset.reboot_requested {
                        s.halted = true;
                        return SliceOutcome::Ended("guest-reboot");
                    }
                }
                HwVmExit::NpfOrEpt { gpa, .. } => {
                    let mut insn_buf = [0u8; 15];
                    let cr3 = s.vm.guest_cr3();
                    let rip = s.vm.regs().rip;
                    let insn_len = read_insn_bytes(s.vm.memory(), cr3, rip, &mut insn_buf);
                    let Some(insn) = microvm_io::decode_mmio_insn(&insn_buf[..insn_len]) else {
                        serial_println!(
                            "[wmos] linux_microvm mmio-decode-fail rip=0x{:x} gpa=0x{:x} len={}",
                            rip,
                            gpa,
                            insn_len
                        );
                        s.error = Some("Failed to decode guest MMIO instruction");
                        return SliceOutcome::Ended("mmio-decode-fail");
                    };

                    let mut gprs = regs_to_gpr_array(s.vm.regs());
                    if insn.is_write {
                        let wval = match insn.imm {
                            Some(imm) => imm,
                            None => microvm_io::gpr_read(&gprs, insn.reg) as u32,
                        };
                        if (VIRTIO_BLK_GPA..VIRTIO_BLK_GPA + VIRTIO_MMIO_SIZE).contains(&gpa) {
                            virtio_mmio_write_sized(
                                &mut self.vblk,
                                gpa - VIRTIO_BLK_GPA,
                                insn.size,
                                wval,
                            );
                            if self.vblk.take_pending_notify().is_some() {
                                let n = self.vblk.process_blk_queue_mem(s.vm.memory_mut());
                                if n > 0 {
                                    s.pending_blk_irq = true;
                                }
                            }
                        } else if (VIRTIO_NET_GPA..VIRTIO_NET_GPA + VIRTIO_MMIO_SIZE).contains(&gpa)
                        {
                            virtio_mmio_write_sized(
                                &mut self.vnet,
                                gpa - VIRTIO_NET_GPA,
                                insn.size,
                                wval,
                            );
                            if self.vnet.take_pending_notify().is_some() {
                                let n = self.vnet.process_net_tx_mem(s.vm.memory_mut());
                                if n > 0 {
                                    s.pending_net_irq = true;
                                    while let Some(frame) = self.vnet.pop_net_tx_frame() {
                                        let replies = s.nat.handle_guest_frame(&frame);
                                        enqueue_nat_rx(&mut s.pending_rx_frames, replies);
                                    }
                                }
                                let polled = s.nat.poll_rx();
                                enqueue_nat_rx(&mut s.pending_rx_frames, polled);
                                drain_nat_rx_to_guest(&mut self.vnet, s);
                            }
                        } else if (LAPIC_GPA..LAPIC_GPA + LAPIC_SIZE).contains(&gpa) {
                            s.lapic.write(gpa - LAPIC_GPA, wval);
                        }
                    } else {
                        let rval =
                            if (VIRTIO_BLK_GPA..VIRTIO_BLK_GPA + VIRTIO_MMIO_SIZE).contains(&gpa) {
                                virtio_mmio_read_sized(&self.vblk, gpa - VIRTIO_BLK_GPA, insn.size)
                            } else if (VIRTIO_NET_GPA..VIRTIO_NET_GPA + VIRTIO_MMIO_SIZE)
                                .contains(&gpa)
                            {
                                virtio_mmio_read_sized(&self.vnet, gpa - VIRTIO_NET_GPA, insn.size)
                            } else if (LAPIC_GPA..LAPIC_GPA + LAPIC_SIZE).contains(&gpa) {
                                s.lapic.read(gpa - LAPIC_GPA) & size_mask(insn.size)
                            } else {
                                0
                            };
                        let dst_size = if insn.zero_extend { 4 } else { insn.size };
                        microvm_io::gpr_write(&mut gprs, insn.reg, dst_size, rval as u64);
                        gpr_array_to_regs(&gprs, s.vm.regs_mut());
                    }
                    s.vm.regs_mut().rip = rip.wrapping_add(insn.len as u64);
                }
                HwVmExit::Hypercall => {
                    s.hypercalls = s.hypercalls.saturating_add(1);
                    let regs = s.vm.regs_mut();
                    if regs.rax == 0 {
                        regs.rax = 0x0006_0000;
                    }
                    regs.rip = next_rip;
                }
                HwVmExit::ExternalInterrupt => {
                    s.ext_irqs = s.ext_irqs.saturating_add(1);
                    core::hint::spin_loop();
                    let cur_ticks = pit::ticks();
                    if cur_ticks != s.last_injected_tick {
                        s.last_injected_tick = cur_ticks;
                        if s.chipset.is_irq_unmasked(0) {
                            s.pending_timer_irq = true;
                        }
                    }
                }
                HwVmExit::Hlt => {
                    if (s.vm.regs().rflags & (1 << 9)) != 0 {
                        s.vm.regs_mut().rip = next_rip;
                        s.idle_hlts = s.idle_hlts.saturating_add(1);
                        if s.nat.has_active_external() || !s.pending_rx_frames.is_empty() {
                            let polled = s.nat.poll_rx();
                            enqueue_nat_rx(&mut s.pending_rx_frames, polled);
                            drain_nat_rx_to_guest(&mut self.vnet, s);
                        }
                        let injected = inject_pending_irq(s, false);
                        if s.is_sync_boot {
                            if !injected && s.chipset.is_irq_unmasked(0) {
                                let _ = s.vm.inject_external_irq(s.chipset.irq_vector(0));
                            }
                            let linux_banner =
                                contains_bytes(self.uart.tx_bytes(), b"Linux version ");
                            if s.idle_hlts >= 64
                                || (linux_banner && s.idle_hlts >= 8 && s.uart_idle_exits >= 16)
                            {
                                s.halted = true;
                                return SliceOutcome::Ended("guest-idle");
                            }
                        } else if !injected {
                            return SliceOutcome::Running;
                        }
                    } else {
                        s.halted = true;
                        return SliceOutcome::Ended("guest-hlt");
                    }
                }
                HwVmExit::Shutdown => {
                    s.error = Some("Linux guest triple-faulted (shutdown VM-exit)");
                    return SliceOutcome::Ended("guest-shutdown");
                }
                HwVmExit::Other { code } => {
                    serial_println!(
                        "[wmos] linux_microvm unhandled-exit code=0x{:x} rip=0x{:x}",
                        code,
                        s.vm.regs().rip
                    );
                    s.error = Some("Unhandled hardware VM-exit during Linux boot");
                    return SliceOutcome::Ended("unhandled-exit");
                }
            }

            let cur_uart_bytes = self.uart.tx_bytes().len();
            if cur_uart_bytes != s.last_uart_bytes {
                s.last_uart_bytes = cur_uart_bytes;
                s.uart_idle_exits = 0;
            } else {
                s.uart_idle_exits = s.uart_idle_exits.saturating_add(1);
            }

            if (s.exits & 0x0F) == 0 {
                let polled = s.nat.poll_rx();
                enqueue_nat_rx(&mut s.pending_rx_frames, polled);
                drain_nat_rx_to_guest(&mut self.vnet, s);
            }

            if (s.vm.regs().rflags & (1 << 9)) != 0 {
                let _ = inject_pending_irq(s, (s.exits & 0xFF) == 0);
            }
        }

        SliceOutcome::Running
    }

    fn finish_session(&mut self, reason: &'static str) -> Option<(HwMicroVmReport, String, bool)> {
        let s = self.session.take()?;
        let mut final_nat = s.nat.stats();
        final_nat.tcp_active = 0;
        store_nat_stats(final_nat);
        self.uart.flush_pending();
        let tx = self.uart.tx_bytes();
        let uart_bytes = tx.len();
        let linux_banner = contains_bytes(tx, b"Linux version ");
        self.last_console_lines = self.uart.recent_lines(MAX_CONSOLE_LINES);
        let last_rip = s.vm.regs().rip;
        let uptime_ticks = pit::ticks().wrapping_sub(s.start_ticks);
        let frame_seq = self.surface.frame_seq();

        serial_println!(
            "[wmos] linux_microvm session stopped reason={} exits={} frame_seq={} uptime_ticks={}",
            reason,
            s.exits,
            frame_seq,
            uptime_ticks
        );
        if s.is_sync_boot {
            serial_println!(
                "[wmos] linux_microvm boot done backend={} exits={} uart_bytes={} linux_banner={} shm_zc={} rip=0x{:x} reason={}",
                s.vm.backend().as_str(),
                s.exits,
                uart_bytes,
                linux_banner,
                s.shm_zc,
                last_rip,
                reason
            );
        }

        let guest_out = self.last_console_lines.last().cloned().unwrap_or_default();
        let report = HwMicroVmReport {
            backend: s.vm.backend(),
            hw_executed: s.exits > 0 && s.error.is_none(),
            ept_or_npt_built: true,
            ept_or_npt_root: s.vm.ept_or_npt_root(),
            exits: s.exits,
            cpuid_exits: s.cpuid_exits,
            io_exits: s.io_exits,
            hypercalls: s.hypercalls,
            halted: s.halted,
            shm_zc_ok: s.shm_zc,
            guest_out,
            error: s.error,
        };

        let recorded_crc = self.surface.fb_recorded_crc32();
        let calc_crc = self.surface.fb_crc32_ieee();
        let crc_match = frame_seq > 0 && recorded_crc != 0 && recorded_crc == calc_crc;
        let wmin_acked = self
            .surface
            .guest_wmin_tail()
            .wrapping_sub(s.wmin_tail_before);
        let guest_clip = self.surface.guest_clipboard();
        let guest_live = frame_seq >= 2 && crc_match && wmin_acked >= 1;

        let summary = if guest_live {
            format!(
                "Linux bzImage booted backend={} hw_exec={} exits={} uart={}B shm_zc={} seq={} crc32=0x{:08x} wmin_acked={} guest_live=true reason={}",
                report.backend.as_str(),
                report.hw_executed,
                report.exits,
                uart_bytes,
                s.shm_zc,
                frame_seq,
                calc_crc,
                wmin_acked,
                reason
            )
        } else {
            format!(
                "Linux bzImage booted backend={} hw_exec={} exits={} uart={}B shm_zc={} reason={}",
                report.backend.as_str(),
                report.hw_executed,
                report.exits,
                uart_bytes,
                s.shm_zc,
                reason
            )
        };

        if guest_live {
            self.boot_state = ChromeBootState::LinuxRunning;
            self.surface.set_chrome_state(ChromeState::Ready);
            if s.is_sync_boot {
                serial_println!(
                    "[wmos] linux_microvm guest_live ok seq={} crc_match={} wmin_acked={} clip={}",
                    frame_seq,
                    crc_match,
                    wmin_acked,
                    guest_clip
                );
            }
        } else if report.error.is_none() {
            self.boot_state = ChromeBootState::Idle;
            self.surface.set_chrome_state(ChromeState::Ready);
        } else {
            self.boot_state = ChromeBootState::Idle;
            self.surface.set_chrome_state(ChromeState::Crashed);
        }
        let _ = (s.rootfs_bytes, s.extents_count, s.initrd_bytes, &s.kernel_path, s.kernel_bytes, s.load_gpa, s.entry_rip);
        self.last_ram_mib = s.ram_mib;
        self.last_report = Some(report.clone());
        Some((report, summary, guest_live))
    }

    /// Reads offline Linux `bzImage` + `initramfs` (+ optional ext4 extents) and runs synchronously up to 60 s.
    pub fn boot_linux_bzimage_from_vfs(&mut self) -> Result<String, &'static str> {
        let _ = self.start_session_internal(None, true)?;
        let start_ticks = pit::ticks();
        let reason = loop {
            if pit::ticks().wrapping_sub(start_ticks) >= SYNC_BOOT_MAX_TICKS {
                break "time-limit";
            }
            match self.session_run_slice(SESSION_SLICE_MAX_EXITS) {
                SliceOutcome::Running => {}
                SliceOutcome::Ended(r) => break r,
            }
        };
        let (_, summary, _) = self
            .finish_session(reason)
            .ok_or("MicroVM session disappeared during boot")?;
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

fn enqueue_nat_rx(pending: &mut VecDeque<Vec<u8>>, frames: Vec<Vec<u8>>) {
    for f in frames {
        if pending.len() >= MAX_PENDING_RX_FRAMES {
            pending.pop_front();
        }
        pending.push_back(f);
    }
}

fn drain_nat_rx_to_guest(vnet: &mut VirtioMmioDevice, s: &mut LinuxVmSession) {
    let mut injected = false;
    while !s.pending_rx_frames.is_empty() && vnet.has_net_rx_avail(s.vm.memory()) {
        let Some(frame) = s.pending_rx_frames.front() else {
            break;
        };
        if vnet.inject_net_rx_mem(s.vm.memory_mut(), frame) {
            let _ = s.pending_rx_frames.pop_front();
            injected = true;
        } else {
            break;
        }
    }
    if injected {
        s.pending_net_irq = true;
    }
}

fn inject_pending_irq(s: &mut LinuxVmSession, allow_periodic_timer: bool) -> bool {
    if s.pending_blk_irq && s.chipset.is_irq_unmasked(VIRTIO_BLK_IRQ as u8) {
        if s.vm
            .inject_external_irq(s.chipset.irq_vector(VIRTIO_BLK_IRQ as u8))
        {
            s.pending_blk_irq = false;
            return true;
        }
        return false;
    }
    if s.pending_net_irq && s.chipset.is_irq_unmasked(VIRTIO_NET_IRQ as u8) {
        if s.vm
            .inject_external_irq(s.chipset.irq_vector(VIRTIO_NET_IRQ as u8))
        {
            s.pending_net_irq = false;
            return true;
        }
        return false;
    }
    if s.pending_timer_irq && s.chipset.is_irq_unmasked(0) {
        if s.vm.inject_external_irq(s.chipset.irq_vector(0)) {
            s.pending_timer_irq = false;
            return true;
        }
        return false;
    }
    if allow_periodic_timer && s.chipset.is_irq_unmasked(0) {
        return s.vm.inject_external_irq(s.chipset.irq_vector(0));
    }
    false
}

static CHROME_MICROVM_RT: TicketSpinLock<Option<ChromeMicroVmRuntime>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "chrome_microvm_rt");
static SESSION_ACTIVE: AtomicBool = AtomicBool::new(false);
static RT_CHECKED_OUT: AtomicBool = AtomicBool::new(false);
static LAST_FRAME_SEQ: AtomicU32 = AtomicU32::new(0);
static LAST_EXITS: AtomicU64 = AtomicU64::new(0);
static LAST_RAM_MIB: AtomicU64 = AtomicU64::new(0);
static LAST_NAT_TX: AtomicU64 = AtomicU64::new(0);
static LAST_NAT_RX: AtomicU64 = AtomicU64::new(0);
static LAST_NAT_DNS: AtomicU64 = AtomicU64::new(0);
static LAST_NAT_TCP_ACTIVE: AtomicUsize = AtomicUsize::new(0);
static LAST_NAT_UDP: AtomicU64 = AtomicU64::new(0);

fn store_nat_stats(stats: NatStats) {
    LAST_NAT_TX.store(stats.tx_frames, Ordering::Release);
    LAST_NAT_RX.store(stats.rx_frames, Ordering::Release);
    LAST_NAT_DNS.store(stats.dns_queries, Ordering::Release);
    LAST_NAT_TCP_ACTIVE.store(stats.tcp_active, Ordering::Release);
    LAST_NAT_UDP.store(stats.udp_proxied, Ordering::Release);
}

/// Lock-free check returning `true` while a persistent Linux MicroVM session is active.
pub fn session_active() -> bool {
    SESSION_ACTIVE.load(Ordering::Acquire)
}

/// Lock-free read of the latest observed `WMFB` `frame_seq`.
pub fn current_frame_seq() -> u32 {
    LAST_FRAME_SEQ.load(Ordering::Acquire)
}

fn with_runtime<R>(f: impl FnOnce(&mut ChromeMicroVmRuntime) -> R) -> Option<R> {
    let mut guard = CHROME_MICROVM_RT.lock();
    if RT_CHECKED_OUT.load(Ordering::Acquire) {
        return None;
    }
    if guard.is_none() {
        *guard = ChromeMicroVmRuntime::new().ok();
    }
    let res = guard.as_mut().map(f);
    if let Some(rt) = guard.as_ref() {
        LAST_FRAME_SEQ.store(rt.surface.frame_seq(), Ordering::Release);
        LAST_EXITS.store(rt.last_exits_value(), Ordering::Release);
        LAST_RAM_MIB.store(rt.active_or_last_ram_mib(), Ordering::Release);
        SESSION_ACTIVE.store(rt.session.is_some(), Ordering::Release);
        if let Some(ref s) = rt.session {
            store_nat_stats(s.nat.stats());
        }
    }
    res
}

fn checkout_runtime() -> Option<ChromeMicroVmRuntime> {
    let mut guard = CHROME_MICROVM_RT.lock();
    if RT_CHECKED_OUT.load(Ordering::Acquire) {
        return None;
    }
    if guard.is_none() {
        *guard = ChromeMicroVmRuntime::new().ok();
    }
    let rt = guard.take()?;
    RT_CHECKED_OUT.store(true, Ordering::Release);
    Some(rt)
}

fn checkin_runtime(rt: ChromeMicroVmRuntime) {
    let active = rt.session.is_some();
    let seq = rt.surface.frame_seq();
    let exits = rt.last_exits_value();
    let ram = rt.active_or_last_ram_mib();
    let nat_stats = rt.session.as_ref().map(|s| s.nat.stats());
    let mut guard = CHROME_MICROVM_RT.lock();
    *guard = Some(rt);
    RT_CHECKED_OUT.store(false, Ordering::Release);
    SESSION_ACTIVE.store(active, Ordering::Release);
    LAST_FRAME_SEQ.store(seq, Ordering::Release);
    LAST_EXITS.store(exits, Ordering::Release);
    LAST_RAM_MIB.store(ram, Ordering::Release);
    if let Some(stats) = nat_stats {
        store_nat_stats(stats);
    }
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
        let (last_backend, last_hw_executed, last_ept_or_npt_built, last_exits, last_guest_out, rep_zc) =
            if let Some(ref s) = r.session {
                (
                    s.vm.backend(),
                    s.exits > 0 && s.error.is_none(),
                    true,
                    s.exits,
                    r.last_console_lines.last().cloned().unwrap_or_default(),
                    s.shm_zc,
                )
            } else {
                match &r.last_report {
                    Some(rep) => (
                        rep.backend,
                        rep.hw_executed,
                        rep.ept_or_npt_built,
                        rep.exits,
                        rep.guest_out.clone(),
                        rep.shm_zc_ok,
                    ),
                    None => (caps.backend, false, false, 0, String::new(), false),
                }
            };
        let shm_zc_ok = r.surface.is_pmm_backed() && rep_zc;
        let session_running = r.session.is_some();
        let session_ram_mib = r.active_or_last_ram_mib();
        (
            r.boot_state,
            r.surface.frame_seq(),
            r.surface.header().width,
            r.surface.header().height,
            r.active_url.clone(),
            last_backend,
            last_hw_executed,
            last_ept_or_npt_built,
            shm_zc_ok,
            last_exits,
            last_guest_out,
            r.last_console_lines.clone(),
            r.input_events_pushed,
            session_running,
            session_ram_mib,
        )
    });

    let nat_tx_frames = LAST_NAT_TX.load(Ordering::Acquire);
    let nat_rx_frames = LAST_NAT_RX.load(Ordering::Acquire);
    let nat_dns_queries = LAST_NAT_DNS.load(Ordering::Acquire);
    let nat_tcp_active = LAST_NAT_TCP_ACTIVE.load(Ordering::Acquire);
    let nat_udp_proxied = LAST_NAT_UDP.load(Ordering::Acquire);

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
            shm_zc_ok,
            last_exits,
            last_guest_out,
            recent_console,
            input_events_pushed,
            session_running,
            session_ram_mib,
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
            shm_zc_ok,
            last_exits,
            last_guest_out,
            recent_console,
            input_events_pushed,
            session_running,
            session_ram_mib,
            nat_tx_frames,
            nat_rx_frames,
            nat_dns_queries,
            nat_tcp_active,
            nat_udp_proxied,
        },
        None => MicroVmStatusSnapshot {
            caps,
            assets,
            boot_state: if session_active() {
                ChromeBootState::LinuxRunning
            } else {
                ChromeBootState::Idle
            },
            frame_seq: LAST_FRAME_SEQ.load(Ordering::Acquire),
            surface_w: CHROME_SURFACE_W,
            surface_h: CHROME_SURFACE_H,
            active_url: String::from("https://qq.com/"),
            last_backend: caps.backend,
            last_hw_executed: false,
            last_ept_or_npt_built: false,
            shm_zc_ok: false,
            last_exits: LAST_EXITS.load(Ordering::Acquire),
            last_guest_out: String::new(),
            recent_console: Vec::new(),
            input_events_pushed: 0,
            session_running: session_active(),
            session_ram_mib: LAST_RAM_MIB.load(Ordering::Acquire),
            nat_tx_frames,
            nat_rx_frames,
            nat_dns_queries,
            nat_tcp_active,
            nat_udp_proxied,
        },
    }
}

/// Returns recent Linux MicroVM serial console lines captured during boot.
pub fn console_lines() -> Vec<String> {
    with_runtime(|r| r.console_lines()).unwrap_or_default()
}

/// Forwards a URL navigation into the `WMIN` URL mailbox and refreshes the active demo frame if running.
pub fn navigate_url(url: &str) -> bool {
    with_runtime(|r| r.navigate_url(url)).unwrap_or(false)
}

/// Queues a URL navigation into the `WMIN` URL mailbox and logs the contract marker.
pub fn queue_nav(url: &str) -> bool {
    let trimmed = url.trim();
    let target = if trimmed.is_empty() {
        "https://qq.com/"
    } else {
        trimmed
    };
    let ok = navigate_url(target);
    if ok {
        serial_println!("[wmos] microvm nav queued url={}", target);
    }
    ok
}

/// Starts a persistent asynchronous Linux MicroVM session backed by initramfs and optional ext4 extents.
pub fn start_session(ram_mib: Option<u64>) -> Result<String, &'static str> {
    let mut rt = checkout_runtime().ok_or("MicroVM runtime busy or failed to initialize")?;
    let res = rt.start_session_internal(ram_mib, false);
    checkin_runtime(rt);
    res
}

/// Stops an active persistent Linux MicroVM session and logs the stop marker.
pub fn stop_session(reason: &'static str) -> bool {
    let Some(mut rt) = checkout_runtime() else {
        return false;
    };
    let stopped = rt.finish_session(reason).is_some();
    checkin_runtime(rt);
    stopped
}

/// Advances an active persistent Linux MicroVM session by one time-bounded slice with host `IF=1`.
/// Returns `true` while a session remains active.
pub fn service_tick() -> bool {
    if !session_active() {
        return false;
    }
    let Some(mut rt) = checkout_runtime() else {
        return session_active();
    };
    if rt.session.is_some() {
        let outcome = rt.session_run_slice(SESSION_SLICE_MAX_EXITS);
        if let Some(ref s) = rt.session {
            LAST_EXITS.store(s.exits, Ordering::Release);
            store_nat_stats(s.nat.stats());
        }
        LAST_FRAME_SEQ.store(rt.surface.frame_seq(), Ordering::Release);
        if let SliceOutcome::Ended(reason) = outcome {
            let _ = rt.finish_session(reason);
        }
    }
    let still_active = rt.session.is_some();
    checkin_runtime(rt);
    still_active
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

/// Forwards a committed UTF-8 IME string to the Linux guest via `WMIN` v2 `ime_mailbox`.
pub fn push_ime_utf8(text: &str) -> bool {
    with_runtime(|r| {
        let ok = r.surface.push_ime_utf8(text);
        if ok {
            r.input_events_pushed = r.input_events_pushed.saturating_add(1);
        }
        ok
    })
    .unwrap_or(false)
}

/// Synchronizes host clipboard text into the Linux guest via `WMIN` v2 `clipboard_host`.
pub fn sync_clipboard_to_guest(text: &str) -> bool {
    with_runtime(|r| {
        let ok = r.surface.set_host_clipboard(text);
        if ok {
            r.input_events_pushed = r.input_events_pushed.saturating_add(1);
        }
        ok
    })
    .unwrap_or(false)
}

/// Returns the latest UTF-8 text published by the guest inside `WMIN` v2 `clipboard_guest`.
pub fn guest_clipboard() -> String {
    with_runtime(|r| r.surface.guest_clipboard()).unwrap_or_default()
}

/// Verifies `v72.0.0` `WMIN` v2 mailboxes, IME/clipboard events, IEEE CRC32, and `iomem=relaxed`.
pub fn microvm_v62_selftest() -> bool {
    let size_ok = core::mem::size_of::<SharedInputRing>() == 4096
        && SHARED_INPUT_VERSION == 2;
    let cmdline_ok = linux_boot::build_default_chrome_cmdline(128).contains("iomem=relaxed");

    let mut surf = match ChromeMicroVmSurface::new_pmm_backed(32, 16)
        .or_else(|_| ChromeMicroVmSurface::new(32, 16))
    {
        Ok(s) => s,
        Err(_) => return false,
    };

    let tail0 = surf.guest_wmin_tail();
    let clip_push_ok = surf.set_host_clipboard("WMOS_HOST_CLIP_V62");
    let ime_push_ok = surf.push_ime_utf8("中文");
    let right_push_ok =
        surf.push_input_event(SharedInputEvent::mouse_right(64, 48, SHARED_MOUSE_RIGHT_CLICK));
    let audio_push_ok =
        surf.push_input_event(SharedInputEvent::audio_ctl(SHARED_AUDIO_SET_VOLUME, 75));

    let clip_pop_ok = surf.pop_input_event().and_then(|e| e.decode())
        == Some(InputEventKind::ClipboardSync {
            len: 18,
            dir: SHARED_CLIPBOARD_DIR_HOST_TO_GUEST,
        })
        && surf.host_clipboard() == "WMOS_HOST_CLIP_V62";
    let ime_pop_ok = surf.pop_input_event().and_then(|e| e.decode())
        == Some(InputEventKind::ImeUtf8 { len: 6 })
        && surf.ime_utf8_text() == "中文";
    let right_pop_ok = surf.pop_input_event().and_then(|e| e.decode())
        == Some(InputEventKind::MouseRight {
            x: 64,
            y: 48,
            action: SHARED_MOUSE_RIGHT_CLICK,
        });
    let audio_pop_ok = surf.pop_input_event().and_then(|e| e.decode())
        == Some(InputEventKind::AudioCtl {
            cmd: SHARED_AUDIO_SET_VOLUME,
            volume: 75,
        });
    let tail_ok = surf.guest_wmin_tail() == tail0.wrapping_add(4);

    let ack = "WMOS_GUEST_CLIP_ACK:https://qq.com/";
    surf.set_guest_clipboard(ack);
    let guest_clip_ok = surf.guest_clipboard() == ack;

    surf.set_pixel(0, 0, 0x001A_73E8);
    surf.set_pixel(31, 15, 0x0010_B981);
    let crc1 = surf.fb_crc32_ieee();
    surf.set_fb_recorded_crc32(crc1);
    surf.commit_frame(0, 0, 32, 16);
    let crc2 = surf.fb_crc32_ieee();
    let crc_ok = crc1 != 0 && crc1 == crc2 && surf.fb_recorded_crc32() == crc1;

    let ok = size_ok
        && cmdline_ok
        && clip_push_ok
        && ime_push_ok
        && right_push_ok
        && audio_push_ok
        && clip_pop_ok
        && ime_pop_ok
        && right_pop_ok
        && audio_pop_ok
        && tail_ok
        && guest_clip_ok
        && crc_ok;

    if ok {
        serial_println!(
            "[wmos] microvm_v62 selftest ok wmin_v2=ok ime=ok clip=ok crc32=ok iomem=relaxed"
        );
    } else {
        serial_println!(
            "[wmos] microvm_v62 selftest fail size={} cmdline={} clip={} ime={} right={} audio={} tail={} crc={}",
            size_ok,
            cmdline_ok,
            clip_push_ok && clip_pop_ok && guest_clip_ok,
            ime_push_ok && ime_pop_ok,
            right_push_ok && right_pop_ok,
            audio_push_ok && audio_pop_ok,
            tail_ok,
            crc_ok
        );
    }
    ok
}

/// Verifies `v72.0.0` extent mapping, read-only VirtIO-Blk, session lifecycle, resizable surface, and session cmdline.
pub fn microvm_v63_selftest() -> bool {
    // 1. Extent mapping & coalesced boundary math.
    let exts = [(100u64, 4u64), (200u64, 6u64)];
    let extents_ok = microvm_dev::map_extent_read(&exts, 0, 2) == Some((100, 2))
        && microvm_dev::map_extent_read(&exts, 2, 10) == Some((102, 2))
        && microvm_dev::map_extent_read(&exts, 4, 20) == Some((200, 6))
        && microvm_dev::map_extent_read(&exts, 9, 4) == Some((205, 1))
        && microvm_dev::map_extent_read(&exts, 10, 1).is_none()
        && microvm_dev::map_extent_read(&[(500, 256)], 0, 200) == Some((500, 128));

    // 2. VirtIO-Blk RO feature advertisement, write rejection, flush, and Memory RW compatibility.
    let mut vblk_ro = VirtioMmioDevice::new_blk_extents(
        VIRTIO_BLK_GPA,
        VIRTIO_BLK_IRQ,
        crate::drivers::block::BlockBus::Ahci,
        alloc::vec![(100, 4)],
        2048,
    );
    vblk_ro.mmio_write(MMIO_REG_DEVICE_FEATURES_SEL, 0);
    let ro_feats_lo = vblk_ro.mmio_read(MMIO_REG_DEVICE_FEATURES);
    let ro_cap = vblk_ro.mmio_read(MMIO_REG_CONFIG_BASE);
    let mut ram = alloc::vec![0u8; 4096];
    vblk_ro.mmio_write(MMIO_REG_QUEUE_SEL, 0);
    vblk_ro.mmio_write(MMIO_REG_QUEUE_NUM, 8);
    vblk_ro.mmio_write(MMIO_REG_QUEUE_DESC_LOW, 0x0000);
    vblk_ro.mmio_write(MMIO_REG_QUEUE_DRIVER_LOW, 0x0200);
    vblk_ro.mmio_write(MMIO_REG_QUEUE_DEVICE_LOW, 0x0400);
    vblk_ro.mmio_write(MMIO_REG_QUEUE_READY, 1);
    vblk_ro.mmio_write(MMIO_REG_STATUS, 0x0F);

    let write_desc = |buf: &mut [u8], idx: usize, addr: u64, len: u32, flags: u16, next: u16| {
        let off = idx * 16;
        buf[off..off + 8].copy_from_slice(&addr.to_le_bytes());
        buf[off + 8..off + 12].copy_from_slice(&len.to_le_bytes());
        buf[off + 12..off + 14].copy_from_slice(&flags.to_le_bytes());
        buf[off + 14..off + 16].copy_from_slice(&next.to_le_bytes());
    };
    // Attempt WRITE (must return VIRTIO_BLK_S_IOERR on RO extent device).
    ram[0x0800..0x0804].copy_from_slice(&VIRTIO_BLK_T_OUT.to_le_bytes());
    ram[0x0B00] = 0xFF;
    write_desc(&mut ram, 0, 0x0800, 16, 1, 1);
    write_desc(&mut ram, 1, 0x0900, 512, 1, 2);
    write_desc(&mut ram, 2, 0x0B00, 1, 2, 0);
    ram[0x0202..0x0204].copy_from_slice(&1u16.to_le_bytes());
    ram[0x0204..0x0206].copy_from_slice(&0u16.to_le_bytes());
    vblk_ro.mmio_write(MMIO_REG_QUEUE_NOTIFY, 0);
    let ro_write_rejected = vblk_ro.process_blk_queue(&mut ram) == 1 && ram[0x0B00] == VIRTIO_BLK_S_IOERR;
    // FLUSH must still succeed.
    ram[0x0800..0x0804].copy_from_slice(&VIRTIO_BLK_T_FLUSH.to_le_bytes());
    ram[0x0B00] = 0xFF;
    write_desc(&mut ram, 0, 0x0800, 16, 1, 1);
    write_desc(&mut ram, 1, 0x0B00, 1, 2, 0);
    ram[0x0202..0x0204].copy_from_slice(&2u16.to_le_bytes());
    ram[0x0206..0x0208].copy_from_slice(&0u16.to_le_bytes());
    let ro_flush_ok = vblk_ro.process_blk_queue(&mut ram) == 1 && ram[0x0B00] == VIRTIO_BLK_S_OK;

    let mut vblk_mem = VirtioMmioDevice::new_blk(VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, alloc::vec![0u8; 2048]);
    vblk_mem.mmio_write(MMIO_REG_DEVICE_FEATURES_SEL, 0);
    let mem_rw_ok = (vblk_mem.mmio_read(MMIO_REG_DEVICE_FEATURES) & (VIRTIO_BLK_F_RO as u32)) == 0
        && !vblk_mem.is_read_only()
        && vblk_mem.blk_total_bytes() == 2048;

    let blk_ro_ok = (ro_feats_lo & (VIRTIO_BLK_F_RO as u32)) != 0
        && vblk_ro.is_read_only()
        && ro_cap == 4
        && ro_write_rejected
        && ro_flush_ok
        && mem_rw_ok;

    // 3. Session state machine (idle safety) + capacity-allocated WMFB surface.
    let cap_surf_ok = ChromeMicroVmSurface::new_pmm_backed_with_cap(
        CHROME_SURFACE_W,
        CHROME_SURFACE_H,
        SHARED_FB_MAX_WIDTH,
        SHARED_FB_MAX_HEIGHT,
    )
    .or_else(|_| {
        ChromeMicroVmSurface::new_with_cap(
            CHROME_SURFACE_W,
            CHROME_SURFACE_H,
            SHARED_FB_MAX_WIDTH,
            SHARED_FB_MAX_HEIGHT,
        )
    })
    .map(|s| s.validate_header() && s.header().width == CHROME_SURFACE_W && s.header().height == CHROME_SURFACE_H)
    .unwrap_or(false);
    let session_ok = !session_active() && !stop_session("selftest-noop") && !service_tick() && cap_surf_ok;

    // 4. Session kernel cmdline contract.
    let c_no_root = linux_boot::build_session_cmdline(512, false);
    let c_root = linux_boot::build_session_cmdline(1024, true);
    let c_lo = linux_boot::build_session_cmdline(16, false);
    let c_hi = linux_boot::build_session_cmdline(4096, true);
    let cmdline_ok = c_no_root.contains("rdinit=/init")
        && c_no_root.contains("iomem=relaxed")
        && c_no_root.contains("mem=512M")
        && !c_no_root.contains("wmos_root=")
        && c_root.contains("rdinit=/init")
        && c_root.contains("mem=1024M")
        && c_root.contains("wmos_root=/dev/vda")
        && c_lo.contains("mem=64M")
        && c_hi.contains("mem=2048M")
        && c_hi.contains("wmos_root=/dev/vda");

    let ok = extents_ok && blk_ro_ok && session_ok && cmdline_ok;
    if ok {
        serial_println!(
            "[wmos] microvm_v63 selftest ok extents=ok blk_ro=ok session=ok cmdline=ok"
        );
    } else {
        serial_println!(
            "[wmos] microvm_v63 selftest fail extents={} blk_ro={} session={} cmdline={}",
            extents_ok,
            blk_ro_ok,
            session_ok,
            cmdline_ok
        );
    }
    ok
}

/// Verifies `v72.0.0` MicroVM Virtual NAT gateway protocols and paged VirtIO-Net `inject_net_rx_mem` round-trip.
pub fn microvm_v64_nat_selftest() -> bool {
    let nat_ok = microvm_nat::microvm_nat_selftest();

    struct FlatGuestMem(Vec<u8>);
    impl GuestMemoryAccess for FlatGuestMem {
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

    let guest_mac = DEFAULT_GUEST_MAC;
    let mut vnet = VirtioMmioDevice::new_net(VIRTIO_NET_GPA, VIRTIO_NET_IRQ, guest_mac);
    // Queue 0 (RX)
    vnet.mmio_write(MMIO_REG_QUEUE_SEL, 0);
    vnet.mmio_write(MMIO_REG_QUEUE_NUM, 8);
    vnet.mmio_write(MMIO_REG_QUEUE_DESC_LOW, 0x0000);
    vnet.mmio_write(MMIO_REG_QUEUE_DRIVER_LOW, 0x0200);
    vnet.mmio_write(MMIO_REG_QUEUE_DEVICE_LOW, 0x0400);
    vnet.mmio_write(MMIO_REG_QUEUE_READY, 1);
    // Queue 1 (TX)
    vnet.mmio_write(MMIO_REG_QUEUE_SEL, 1);
    vnet.mmio_write(MMIO_REG_QUEUE_NUM, 8);
    vnet.mmio_write(MMIO_REG_QUEUE_DESC_LOW, 0x0600);
    vnet.mmio_write(MMIO_REG_QUEUE_DRIVER_LOW, 0x0800);
    vnet.mmio_write(MMIO_REG_QUEUE_DEVICE_LOW, 0x0A00);
    vnet.mmio_write(MMIO_REG_QUEUE_READY, 1);
    vnet.mmio_write(MMIO_REG_STATUS, 0x0F);

    let mut mem = FlatGuestMem(alloc::vec![0u8; 8192]);
    let write_desc = |buf: &mut [u8], table: usize, idx: usize, addr: u64, len: u32, flags: u16| {
        let off = table + idx * 16;
        buf[off..off + 8].copy_from_slice(&addr.to_le_bytes());
        buf[off + 8..off + 12].copy_from_slice(&len.to_le_bytes());
        buf[off + 12..off + 14].copy_from_slice(&flags.to_le_bytes());
        buf[off + 14..off + 16].copy_from_slice(&0u16.to_le_bytes());
    };

    // Place a guest ARP request for 10.0.20.1 into TX queue 1 and a 256-byte RX buffer into queue 0.
    let mut arp_req = alloc::vec![0u8; 42];
    arp_req[0..6].fill(0xFF);
    arp_req[6..12].copy_from_slice(&guest_mac);
    arp_req[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
    arp_req[14..16].copy_from_slice(&1u16.to_be_bytes());
    arp_req[16..18].copy_from_slice(&0x0800u16.to_be_bytes());
    arp_req[18] = 6;
    arp_req[19] = 4;
    arp_req[20..22].copy_from_slice(&1u16.to_be_bytes());
    arp_req[22..28].copy_from_slice(&guest_mac);
    arp_req[28..32].copy_from_slice(&microvm_nat::NAT_GUEST_IP);
    arp_req[38..42].copy_from_slice(&microvm_nat::NAT_GATEWAY_IP);

    mem.0[0x0C0C..0x0C0C + arp_req.len()].copy_from_slice(&arp_req);
    write_desc(&mut mem.0, 0x0600, 0, 0x0C00, (12 + arp_req.len()) as u32, 0);
    mem.0[0x0802..0x0804].copy_from_slice(&1u16.to_le_bytes());
    mem.0[0x0804..0x0806].copy_from_slice(&0u16.to_le_bytes());

    write_desc(&mut mem.0, 0x0000, 0, 0x0E00, 256, 2); // VIRTQ_DESC_F_WRITE = 2
    mem.0[0x0202..0x0204].copy_from_slice(&1u16.to_le_bytes());
    mem.0[0x0204..0x0206].copy_from_slice(&0u16.to_le_bytes());

    let mut nat = MicroVmNat::with_guest_mac(guest_mac);
    let tx_cnt = vnet.process_net_tx_mem(&mut mem);
    let mut rx_mem_ok = false;
    if tx_cnt == 1 {
        if let Some(tx_frame) = vnet.pop_net_tx_frame() {
            let replies = nat.handle_guest_frame(&tx_frame);
            if replies.len() == 1
                && vnet.has_net_rx_avail(&mem)
                && vnet.inject_net_rx_mem(&mut mem, &replies[0])
                && !vnet.has_net_rx_avail(&mem)
            {
                let used_idx = u16::from_le_bytes([mem.0[0x0402], mem.0[0x0403]]);
                let num_bufs = u16::from_le_bytes([mem.0[0x0E0A], mem.0[0x0E0B]]);
                let rx_slice = &mem.0[0x0E0C..0x0E0C + replies[0].len()];
                rx_mem_ok = used_idx == 1
                    && num_bufs == 1
                    && rx_slice == replies[0].as_slice()
                    && rx_slice[22..28] == microvm_nat::NAT_GATEWAY_MAC;
            }
        }
    }

    let ok = nat_ok && rx_mem_ok;
    if ok {
        serial_println!("[wmos] microvm_v64_nat selftest ok nat=ok rx_mem=ok");
    } else {
        serial_println!(
            "[wmos] microvm_v64_nat selftest fail nat={} rx_mem={}",
            nat_ok,
            rx_mem_ok
        );
    }
    ok
}

/// Verifies `v72.0.0` `MicroVmNat` live stats progression, atomic snapshot plumbing,
/// and `prefs::get().microvm_ram_mib` clamping bounds.
pub fn microvm_v66_selftest() -> bool {
    let guest_mac = DEFAULT_GUEST_MAC;
    let mut nat = MicroVmNat::with_guest_mac(guest_mac);
    let s0 = nat.stats();
    let init_zero = s0 == NatStats::default();

    // 1. ARP request -> tx_frames=1, rx_frames=1.
    let mut arp_req = alloc::vec![0u8; 42];
    arp_req[0..6].fill(0xFF);
    arp_req[6..12].copy_from_slice(&guest_mac);
    arp_req[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
    arp_req[14..16].copy_from_slice(&1u16.to_be_bytes());
    arp_req[16..18].copy_from_slice(&0x0800u16.to_be_bytes());
    arp_req[18] = 6;
    arp_req[19] = 4;
    arp_req[20..22].copy_from_slice(&1u16.to_be_bytes());
    arp_req[22..28].copy_from_slice(&guest_mac);
    arp_req[28..32].copy_from_slice(&microvm_nat::NAT_GUEST_IP);
    arp_req[38..42].copy_from_slice(&microvm_nat::NAT_GATEWAY_IP);
    let arp_rep = nat.handle_guest_frame(&arp_req);
    let s1 = nat.stats();
    let step1_ok = arp_rep.len() == 1 && s1.tx_frames == 1 && s1.rx_frames == 1;

    // 2. UDP DNS query for wmos.local -> tx_frames=2, rx_frames=2, dns_queries=1.
    let dns_query: [u8; 28] = [
        0x66, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, b'w', b'm', b'o', b's', 0x05, b'l', b'o', b'c', b'a', b'l', 0x00,
        0x00, 0x01, 0x00, 0x01,
    ];
    let udp_len = 8 + dns_query.len();
    let mut udp = alloc::vec![0u8; udp_len];
    udp[0..2].copy_from_slice(&54001u16.to_be_bytes());
    udp[2..4].copy_from_slice(&53u16.to_be_bytes());
    udp[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    udp[8..].copy_from_slice(&dns_query);
    let udp_csum = crate::net::pseudo_header_checksum(
        microvm_nat::NAT_GUEST_IP,
        microvm_nat::NAT_GATEWAY_IP,
        17,
        &udp,
    );
    udp[6..8].copy_from_slice(&if udp_csum == 0 {
        [0xFF, 0xFF]
    } else {
        udp_csum.to_be_bytes()
    });
    let mut dns_frame = alloc::vec![0u8; 14 + 20 + udp_len];
    dns_frame[0..6].copy_from_slice(&microvm_nat::NAT_GATEWAY_MAC);
    dns_frame[6..12].copy_from_slice(&guest_mac);
    dns_frame[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    dns_frame[14] = 0x45;
    dns_frame[16..18].copy_from_slice(&((20 + udp_len) as u16).to_be_bytes());
    dns_frame[22] = 64;
    dns_frame[23] = 17;
    dns_frame[26..30].copy_from_slice(&microvm_nat::NAT_GUEST_IP);
    dns_frame[30..34].copy_from_slice(&microvm_nat::NAT_GATEWAY_IP);
    let ip_csum = crate::net::rfc1071_checksum(&dns_frame[14..34]);
    dns_frame[24..26].copy_from_slice(&ip_csum.to_be_bytes());
    dns_frame[34..].copy_from_slice(&udp);
    let dns_rep = nat.handle_guest_frame(&dns_frame);
    let s2 = nat.stats();
    let step2_ok = dns_rep.len() == 1
        && s2.tx_frames == 2
        && s2.rx_frames == 2
        && s2.dns_queries == 1;

    // 3. TCP SYN + RST against gateway port 80 -> tcp_opened=1, tcp_active: 1 -> 0.
    let build_tcp_ctrl = |flags: u8| -> Vec<u8> {
        let mut tcp = [0u8; 20];
        tcp[0..2].copy_from_slice(&44001u16.to_be_bytes());
        tcp[2..4].copy_from_slice(&80u16.to_be_bytes());
        tcp[4..8].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        tcp[12] = 0x50;
        tcp[13] = flags;
        tcp[14..16].copy_from_slice(&32768u16.to_be_bytes());
        let csum = crate::net::pseudo_header_checksum(
            microvm_nat::NAT_GUEST_IP,
            microvm_nat::NAT_GATEWAY_IP,
            6,
            &tcp,
        );
        tcp[16..18].copy_from_slice(&csum.to_be_bytes());
        let mut frame = alloc::vec![0u8; 14 + 20 + 20];
        frame[0..6].copy_from_slice(&microvm_nat::NAT_GATEWAY_MAC);
        frame[6..12].copy_from_slice(&guest_mac);
        frame[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
        frame[14] = 0x45;
        frame[16..18].copy_from_slice(&40u16.to_be_bytes());
        frame[22] = 64;
        frame[23] = 6;
        frame[26..30].copy_from_slice(&microvm_nat::NAT_GUEST_IP);
        frame[30..34].copy_from_slice(&microvm_nat::NAT_GATEWAY_IP);
        let hcsum = crate::net::rfc1071_checksum(&frame[14..34]);
        frame[24..26].copy_from_slice(&hcsum.to_be_bytes());
        frame[34..].copy_from_slice(&tcp);
        frame
    };
    let syn_rep = nat.handle_guest_frame(&build_tcp_ctrl(0x02));
    let s3 = nat.stats();
    let _ = nat.handle_guest_frame(&build_tcp_ctrl(0x04));
    let s4 = nat.stats();
    let step3_ok = syn_rep.len() == 1
        && s3.tx_frames == 3
        && s3.rx_frames == 3
        && s3.tcp_opened == 1
        && s3.tcp_active == 1
        && s4.tx_frames == 4
        && s4.tcp_opened == 1
        && s4.tcp_active == 0;

    let snap_plumbing_ok = if !session_active() {
        let prev = NatStats {
            tx_frames: LAST_NAT_TX.load(Ordering::Acquire),
            rx_frames: LAST_NAT_RX.load(Ordering::Acquire),
            dns_queries: LAST_NAT_DNS.load(Ordering::Acquire),
            tcp_opened: 0,
            tcp_active: LAST_NAT_TCP_ACTIVE.load(Ordering::Acquire),
            udp_proxied: LAST_NAT_UDP.load(Ordering::Acquire),
        };
        store_nat_stats(s3);
        let snap = status_snapshot();
        store_nat_stats(prev);
        snap.nat_tx_frames == s3.tx_frames
            && snap.nat_rx_frames == s3.rx_frames
            && snap.nat_dns_queries == s3.dns_queries
            && snap.nat_tcp_active == s3.tcp_active
            && snap.nat_udp_proxied == s3.udp_proxied
    } else {
        true
    };
    let nat_stats_ok = init_zero && step1_ok && step2_ok && step3_ok && snap_plumbing_ok;

    // 4. Verify prefs::get().microvm_ram_mib clamping helper across lower/usable/upper bounds.
    let pref_ram = crate::prefs::get().microvm_ram_mib as u64;
    let ram_pref_ok = (LINUX_MIN_RAM_MIB..=LINUX_MAX_RAM_MIB).contains(&pref_ram)
        && clamp_rootfs_pref_ram_mib(pref_ram, 2048) == pref_ram
        && clamp_rootfs_pref_ram_mib(16, 1024) == LINUX_MIN_RAM_MIB
        && clamp_rootfs_pref_ram_mib(512, 256) == 256
        && clamp_rootfs_pref_ram_mib(4096, 1024) == 1024
        && clamp_rootfs_pref_ram_mib(4096, 4096) == LINUX_MAX_RAM_MIB
        && clamp_rootfs_pref_ram_mib(512, 32) == 32;

    let ok = nat_stats_ok && ram_pref_ok;
    if ok {
        serial_println!("[wmos] microvm_v66 selftest ok nat_stats=ok ram_pref=ok");
    } else {
        serial_println!(
            "[wmos] microvm_v66 selftest fail nat_stats={} ram_pref={}",
            nat_stats_ok,
            ram_pref_ok
        );
    }
    ok
}

/// Blits the shared `WMFB` Chrome framebuffer into a WMOS [`Framebuffer`] rectangle and returns `frame_seq`.
pub fn blit_surface(fb: &mut Framebuffer, x: usize, y: usize, w: usize, h: usize) -> u32 {
    with_runtime(|r| {
        let seq = r.surface.frame_seq();
        if seq > 0 {
            r.surface.blit_to_wmos_fb(fb, x, y, w, h);
        }
        seq
    })
    .unwrap_or(0)
}

/// Attempts direct 64-bit boot of `/disk/linux/vmlinuz` (or `/usb/linux/vmlinuz`) inside the hardware MicroVM.
///
/// Moves the runtime out of `CHROME_MICROVM_RT` before entering `VMRUN`/`VMLAUNCH` so the
/// IRQ-disabling `TicketSpinLock` is NOT held during guest execution, allowing host 100 Hz PIT
/// interrupts to preempt the guest (`SVM_EXIT_INTR`/`VMX_EXIT_EXT_INTR`) and deliver virtual timer ticks.
pub fn boot_linux_bzimage() -> Result<String, &'static str> {
    let mut rt = checkout_runtime().ok_or("Failed to initialize ChromeMicroVmRuntime")?;
    let res = rt.boot_linux_bzimage_from_vfs();
    checkin_runtime(rt);
    res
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
        shm_zc_ok: hw_report.shm_zc_ok,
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

/// Runs end-to-end MicroVM self-tests across `linux_boot`, `microvm_dev`, `microvm_io`, `vmx_hw`, and `WMFB`/`WMIN` bridge.
pub fn chrome_microvm_selftest() -> bool {
    let linux_ok = linux_boot::linux_boot_selftest();
    let dev_ok = crate::arch::microvm_dev::microvm_dev_selftest();
    let io_ok = microvm_io::microvm_io_selftest();
    let demo = run_hw_microvm_chrome_demo("https://qq.com/");
    let zc_ok = demo.backend == HwVirtBackend::None || demo.shm_zc_ok;
    let ok = linux_ok && dev_ok && io_ok && demo.ok && zc_ok;
    if ok {
        serial_println!(
            "[wmos] chrome_microvm selftest ok backend={} hw_exec={} linux_boot=ok dev=ok io=ok shm_zc={} shm_chrome=ok",
            demo.backend.as_str(),
            demo.hw_executed,
            demo.shm_zc_ok
        );
    } else {
        serial_println!(
            "[wmos] chrome_microvm selftest fail backend={} hw_exec={} linux_boot={} dev={} io={} shm_zc={} shm_chrome={}",
            demo.backend.as_str(),
            demo.hw_executed,
            if linux_ok { "ok" } else { "fail" },
            if dev_ok { "ok" } else { "fail" },
            if io_ok { "ok" } else { "fail" },
            demo.shm_zc_ok,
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

    let crc = surf.fb_crc32_ieee();
    surf.set_fb_recorded_crc32(crc);
    surf.set_chrome_state(ChromeState::Ready);
    surf.commit_frame(0, 0, w, h);
}
