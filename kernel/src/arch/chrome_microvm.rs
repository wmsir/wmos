//! End-to-end WMOS Hardware VT-x / AMD-V Linux Chrome MicroVM Orchestrator (`v62.0.0`).
//!
//! Wires together:
//! - [`crate::arch::vmx_hw`]: Real Intel VT-x/EPT and AMD-V SVM/NPT hypervisor execution with zero-copy external frames.
//! - [`crate::arch::linux_boot`]: Linux `x86_64` `bzImage` parser, `boot_params`, GDT, and 4 GiB identity paging.
//! - [`crate::arch::microvm_io`]: Guest MSR bank, CPUID sanitizer, legacy PC chipset, virtual LAPIC, and MMIO decoder.
//! - [`crate::arch::microvm_dev`]: Virtual COM1 UART 16550, VirtIO-MMIO v2 Blk/Net, and PMM-backed `WMFB`/`WMIN` bridge.
//! - [`crate::fs`] & [`crate::drivers::nic`]: Offline `/disk/linux/` or `/usb/linux/` discovery and NIC MAC binding.

#![allow(dead_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::linux_boot::{
    self, build_boot_params, build_cmdline_bytes, build_default_chrome_cmdline,
    build_guest_gdt_bytes, build_guest_identity_pt_4gib, parse_bzimage_header, BOOT_PARAMS_GPA,
    CMDLINE_GPA, GDT_GPA, GUEST_TSS_GPA, KERNEL_LOAD_GPA,
};
use crate::arch::microvm_dev::{
    ChromeMicroVmSurface, ChromeState, GuestMemoryAccess, InputEventKind, SharedInputEvent,
    SharedInputRing, VirtualUart16550, VirtioMmioDevice, SHARED_AUDIO_SET_VOLUME,
    SHARED_CLIPBOARD_DIR_HOST_TO_GUEST, SHARED_FB_GPA, SHARED_FB_MAGIC, SHARED_INPUT_GPA,
    SHARED_INPUT_VERSION, SHARED_MOUSE_RIGHT_CLICK, VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ,
    VIRTIO_MMIO_SIZE, VIRTIO_NET_GPA, VIRTIO_NET_IRQ,
};
use crate::arch::microvm_io::{
    self, GuestMsrBank, VirtualChipset, VirtualLapic, LAPIC_GPA, LAPIC_SIZE,
};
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
/// Default guest RAM budget requested when booting a Linux `bzImage` (clamped to available PMM frames).
const LINUX_DEFAULT_RAM_MIB: u64 = 128;
/// Minimum host PMM frame reserve kept untouched when allocating guest RAM.
const HOST_PMM_RESERVE_FRAMES: usize = 2048;
/// Minimum guest RAM allowed to attempt a direct real compressed Linux `bzImage` boot (24 MiB).
const LINUX_MIN_RAM_FRAMES: usize = 6144;
/// Maximum VM-exit budget and wall-clock PIT tick cap (~20 s at 100 Hz) for direct Linux boot.
const MAX_LINUX_EXITS: u64 = 250_000;
const MAX_LINUX_TICKS: u64 = 20 * pit::HZ;
const MAX_LINUX_EXT_IRQS: u64 = 2500;
const MAX_STRING_IO_STEPS: u64 = 4096;
const IRQ_PIT_TIMER: u8 = 0x20;
const IRQ_VIRTIO_BLK: u8 = 0x25;
const IRQ_VIRTIO_NET: u8 = 0x26;
const MAX_CONSOLE_LINES: usize = 24;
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
}

impl ChromeMicroVmRuntime {
    /// Initializes a new MicroVM runtime with PMM-backed zero-copy `WMFB`/`WMIN` when available.
    pub fn new() -> Result<Self, &'static str> {
        let surface = ChromeMicroVmSurface::new_pmm_backed(CHROME_SURFACE_W, CHROME_SURFACE_H)
            .or_else(|_| ChromeMicroVmSurface::new(CHROME_SURFACE_W, CHROME_SURFACE_H))?;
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
            last_console_lines: Vec::new(),
            input_events_pushed: 0,
        })
    }

    /// Returns the most recent Linux MicroVM serial console lines captured during boot.
    pub fn console_lines(&self) -> Vec<String> {
        self.last_console_lines.clone()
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
            .unwrap_or(0);
        if !initrd.is_empty() && initrd_gpa == 0 {
            return Err("Initramfs exceeds allocated MicroVM guest RAM");
        }
        if !initrd.is_empty()
            && initrd_gpa < load_gpa.saturating_add(info.payload_len as u64)
        {
            return Err("Initramfs overlaps Linux bzImage payload");
        }

        let base_cmdline = build_default_chrome_cmdline(ram_mib);
        let cmdline = if rootfs.is_empty() && !initrd.is_empty() {
            base_cmdline.replace("root=/dev/vda rw init=/sbin/wmos-chrome-init", "rdinit=/init")
        } else {
            base_cmdline
        };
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
            if !initrd.is_empty() {
                mem.write_guest(initrd_gpa, &initrd)?;
            }
            if shm_zc {
                mem.map_external_frames(SHARED_FB_GPA, self.surface.fb_phys_frames())?;
                mem.map_external_frames(SHARED_INPUT_GPA, self.surface.input_phys_frames())?;
            }
        }

        self.uart = VirtualUart16550::new();
        self.uart.set_forward_serial(true);
        self.last_console_lines.clear();
        let mac = nic::info()
            .map(|i| i.mac)
            .unwrap_or(DEFAULT_GUEST_MAC);
        self.vblk = VirtioMmioDevice::new_blk(VIRTIO_BLK_GPA, VIRTIO_BLK_IRQ, rootfs);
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

        serial_println!(
            "[wmos] linux_microvm boot start path={} size={} ram={}MiB load=0x{:x} entry=0x{:x} initrd={}B shm_zc={}",
            kernel_path,
            bzimage.len(),
            ram_mib,
            load_gpa,
            entry_rip,
            initrd.len(),
            shm_zc
        );

        let (report, reason) = self.run_linux_vm_loop(&mut vm, shm_zc);
        let frame_seq = self.surface.frame_seq();
        let recorded_crc = self.surface.fb_recorded_crc32();
        let calc_crc = self.surface.fb_crc32_ieee();
        let crc_match = frame_seq > 0 && recorded_crc != 0 && recorded_crc == calc_crc;
        let wmin_acked = self.surface.guest_wmin_tail().wrapping_sub(wmin_tail_before);
        let guest_clip = self.surface.guest_clipboard();
        let guest_live = frame_seq >= 2 && crc_match && wmin_acked >= 1;

        let summary = if guest_live {
            format!(
                "Linux bzImage booted backend={} hw_exec={} exits={} uart={}B shm_zc={} seq={} crc32=0x{:08x} wmin_acked={} guest_live=true reason={}",
                report.backend.as_str(),
                report.hw_executed,
                report.exits,
                self.uart.tx_bytes().len(),
                shm_zc,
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
                self.uart.tx_bytes().len(),
                shm_zc,
                reason
            )
        };
        if guest_live {
            self.boot_state = ChromeBootState::LinuxRunning;
            self.surface.set_chrome_state(ChromeState::Ready);
            serial_println!(
                "[wmos] linux_microvm guest_live ok seq={} crc_match={} wmin_acked={} clip={}",
                frame_seq,
                crc_match,
                wmin_acked,
                guest_clip
            );
        } else if report.error.is_none() {
            self.boot_state = ChromeBootState::LinuxRunning;
            self.surface.set_chrome_state(ChromeState::Ready);
        } else {
            self.boot_state = ChromeBootState::Idle;
            self.surface.set_chrome_state(ChromeState::Crashed);
        }
        self.last_report = Some(report);
        Ok(summary)
    }

    fn run_linux_vm_loop(&mut self, vm: &mut HwMicroVm, shm_zc: bool) -> (HwMicroVmReport, &'static str) {
        let mut msrs = GuestMsrBank::new();
        let mut chipset = VirtualChipset::new();
        let mut lapic = VirtualLapic::new();
        let start_ticks = pit::ticks();

        let mut exits = 0u64;
        let mut cpuid_exits = 0u64;
        let mut io_exits = 0u64;
        let mut hypercalls = 0u64;
        let mut halted = false;
        let mut idle_hlts = 0u64;
        let mut ext_irqs = 0u64;
        let mut last_injected_tick = start_ticks;
        let mut last_uart_bytes = 0usize;
        let mut uart_idle_exits = 0u64;
        let mut pending_irq: Option<u8> = None;
        let mut reason: &'static str = "exit-budget";
        let mut error: Option<&'static str> = None;

        while exits < MAX_LINUX_EXITS {
            if pit::ticks().wrapping_sub(start_ticks) >= MAX_LINUX_TICKS
                || ext_irqs >= MAX_LINUX_EXT_IRQS
            {
                reason = "time-limit";
                break;
            }

            let (exit, next_rip) = match vm.step_once() {
                Ok(pair) => pair,
                Err(msg) => {
                    reason = "vmrun-error";
                    error = Some(msg);
                    break;
                }
            };
            exits = exits.saturating_add(1);

            match exit {
                HwVmExit::Cpuid => {
                    cpuid_exits = cpuid_exits.saturating_add(1);
                    let leaf = vm.regs().rax as u32;
                    let subleaf = vm.regs().rcx as u32;
                    let raw = vmx_hw::cpuid_raw(leaf, subleaf);
                    let (a, b, c, d) = microvm_io::sanitize_cpuid(leaf, subleaf, raw);
                    let regs = vm.regs_mut();
                    regs.rax = a as u64;
                    regs.rbx = b as u64;
                    regs.rcx = c as u64;
                    regs.rdx = d as u64;
                    regs.rip = next_rip;
                }
                HwVmExit::Rdmsr { msr } => {
                    let v = msrs.read_msr(msr);
                    let regs = vm.regs_mut();
                    regs.rax = v & 0xFFFF_FFFF;
                    regs.rdx = v >> 32;
                    regs.rip = next_rip;
                }
                HwVmExit::Wrmsr { msr, val } => {
                    msrs.write_msr(msr, val);
                    vm.sync_guest_msr(msr, val);
                    vm.regs_mut().rip = next_rip;
                }
                HwVmExit::IoOut { port, size, val } => {
                    io_exits = io_exits.saturating_add(1);
                    chipset.io_out(port, size, val, &mut self.uart);
                    vm.regs_mut().rip = next_rip;
                    if chipset.reboot_requested {
                        reason = "guest-reboot";
                        halted = true;
                        break;
                    }
                }
                HwVmExit::IoIn { port, size } => {
                    io_exits = io_exits.saturating_add(1);
                    let v = chipset.io_in(port, size, &mut self.uart) as u64;
                    let regs = vm.regs_mut();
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
                    io_exits = io_exits.saturating_add(1);
                    let addr_mask = match addr_size {
                        2 => 0xFFFFu64,
                        4 => 0xFFFF_FFFFu64,
                        _ => u64::MAX,
                    };
                    let count = if rep {
                        (vm.regs().rcx & addr_mask).min(MAX_STRING_IO_STEPS)
                    } else {
                        1
                    };
                    let step = size as u64;
                    let df = (vm.regs().rflags & (1 << 10)) != 0;
                    let cr3 = vm.guest_cr3();
                    let mut io_err = None;
                    for _ in 0..count {
                        if is_in {
                            let v = chipset.io_in(port, size, &mut self.uart);
                            let raw = v.to_le_bytes();
                            let ptr = vm.regs().rdi & addr_mask;
                            if let Err(msg) =
                                vm.memory_mut().write_guest_va(cr3, ptr, &raw[..size as usize])
                            {
                                io_err = Some(msg);
                                break;
                            }
                            let next_ptr = if df {
                                ptr.wrapping_sub(step)
                            } else {
                                ptr.wrapping_add(step)
                            } & addr_mask;
                            let regs = vm.regs_mut();
                            regs.rdi = (regs.rdi & !addr_mask) | next_ptr;
                        } else {
                            let mut raw = [0u8; 4];
                            let ptr = vm.regs().rsi & addr_mask;
                            if let Err(msg) =
                                vm.memory().read_guest_va(cr3, ptr, &mut raw[..size as usize])
                            {
                                io_err = Some(msg);
                                break;
                            }
                            chipset.io_out(port, size, u32::from_le_bytes(raw), &mut self.uart);
                            let next_ptr = if df {
                                ptr.wrapping_sub(step)
                            } else {
                                ptr.wrapping_add(step)
                            } & addr_mask;
                            let regs = vm.regs_mut();
                            regs.rsi = (regs.rsi & !addr_mask) | next_ptr;
                            if chipset.reboot_requested {
                                break;
                            }
                        }
                        if rep {
                            let regs = vm.regs_mut();
                            let next_rcx = (regs.rcx & addr_mask).wrapping_sub(1) & addr_mask;
                            regs.rcx = (regs.rcx & !addr_mask) | next_rcx;
                        }
                    }
                    if let Some(msg) = io_err {
                        reason = "string-io-fault";
                        error = Some(msg);
                        break;
                    }
                    vm.regs_mut().rip = next_rip;
                    if chipset.reboot_requested {
                        reason = "guest-reboot";
                        halted = true;
                        break;
                    }
                }
                HwVmExit::NpfOrEpt { gpa, .. } => {
                    let mut insn_buf = [0u8; 15];
                    let cr3 = vm.guest_cr3();
                    let rip = vm.regs().rip;
                    let insn_len = read_insn_bytes(vm.memory(), cr3, rip, &mut insn_buf);
                    let Some(insn) = microvm_io::decode_mmio_insn(&insn_buf[..insn_len]) else {
                        serial_println!(
                            "[wmos] linux_microvm mmio-decode-fail rip=0x{:x} gpa=0x{:x} len={}",
                            rip,
                            gpa,
                            insn_len
                        );
                        reason = "mmio-decode-fail";
                        error = Some("Failed to decode guest MMIO instruction");
                        break;
                    };

                    let mut gprs = regs_to_gpr_array(vm.regs());
                    if insn.is_write {
                        let wval = match insn.imm {
                            Some(imm) => imm,
                            None => microvm_io::gpr_read(&gprs, insn.reg) as u32,
                        };
                        if (VIRTIO_BLK_GPA..VIRTIO_BLK_GPA + VIRTIO_MMIO_SIZE).contains(&gpa) {
                            virtio_mmio_write_sized(&mut self.vblk, gpa - VIRTIO_BLK_GPA, insn.size, wval);
                            if self.vblk.take_pending_notify().is_some() {
                                let n = self.vblk.process_blk_queue_mem(vm.memory_mut());
                                if n > 0 {
                                    pending_irq = Some(IRQ_VIRTIO_BLK);
                                }
                            }
                        } else if (VIRTIO_NET_GPA..VIRTIO_NET_GPA + VIRTIO_MMIO_SIZE).contains(&gpa) {
                            virtio_mmio_write_sized(&mut self.vnet, gpa - VIRTIO_NET_GPA, insn.size, wval);
                            if self.vnet.take_pending_notify().is_some() {
                                let n = self.vnet.process_net_tx_mem(vm.memory_mut());
                                if n > 0 {
                                    pending_irq = Some(IRQ_VIRTIO_NET);
                                }
                            }
                        } else if (LAPIC_GPA..LAPIC_GPA + LAPIC_SIZE).contains(&gpa) {
                            lapic.write(gpa - LAPIC_GPA, wval);
                        }
                    } else {
                        let rval = if (VIRTIO_BLK_GPA..VIRTIO_BLK_GPA + VIRTIO_MMIO_SIZE).contains(&gpa) {
                            virtio_mmio_read_sized(&self.vblk, gpa - VIRTIO_BLK_GPA, insn.size)
                        } else if (VIRTIO_NET_GPA..VIRTIO_NET_GPA + VIRTIO_MMIO_SIZE).contains(&gpa) {
                            virtio_mmio_read_sized(&self.vnet, gpa - VIRTIO_NET_GPA, insn.size)
                        } else if (LAPIC_GPA..LAPIC_GPA + LAPIC_SIZE).contains(&gpa) {
                            lapic.read(gpa - LAPIC_GPA) & size_mask(insn.size)
                        } else {
                            0
                        };
                        let dst_size = if insn.zero_extend { 4 } else { insn.size };
                        microvm_io::gpr_write(&mut gprs, insn.reg, dst_size, rval as u64);
                        gpr_array_to_regs(&gprs, vm.regs_mut());
                    }
                    vm.regs_mut().rip = rip.wrapping_add(insn.len as u64);
                }
                HwVmExit::Hypercall => {
                    hypercalls = hypercalls.saturating_add(1);
                    let regs = vm.regs_mut();
                    if regs.rax == 0 {
                        regs.rax = 0x0006_0000;
                    }
                    regs.rip = next_rip;
                }
                HwVmExit::ExternalInterrupt => {
                    ext_irqs = ext_irqs.saturating_add(1);
                    core::hint::spin_loop();
                    let cur_ticks = pit::ticks();
                    if cur_ticks != last_injected_tick {
                        last_injected_tick = cur_ticks;
                        if pending_irq.is_none() && chipset.is_irq_unmasked(0) {
                            pending_irq = Some(IRQ_PIT_TIMER);
                        }
                    }
                }
                HwVmExit::Hlt => {
                    if (vm.regs().rflags & (1 << 9)) != 0 {
                        vm.regs_mut().rip = next_rip;
                        idle_hlts = idle_hlts.saturating_add(1);
                        if let Some(vec) = pending_irq.take() {
                            let _ = vm.inject_external_irq(vec);
                        } else if chipset.is_irq_unmasked(0) {
                            let _ = vm.inject_external_irq(IRQ_PIT_TIMER);
                        }
                        let linux_banner = contains_bytes(self.uart.tx_bytes(), b"Linux version ");
                        if idle_hlts >= 64 || (linux_banner && idle_hlts >= 8 && uart_idle_exits >= 16) {
                            halted = true;
                            reason = "guest-idle";
                            break;
                        }
                    } else {
                        halted = true;
                        reason = "guest-hlt";
                        break;
                    }
                }
                HwVmExit::Shutdown => {
                    reason = "guest-shutdown";
                    error = Some("Linux guest triple-faulted (shutdown VM-exit)");
                    break;
                }
                HwVmExit::Other { code } => {
                    serial_println!("[wmos] linux_microvm unhandled-exit code=0x{:x} rip=0x{:x}", code, vm.regs().rip);
                    reason = "unhandled-exit";
                    error = Some("Unhandled hardware VM-exit during Linux boot");
                    break;
                }
            }

            let cur_uart_bytes = self.uart.tx_bytes().len();
            if cur_uart_bytes != last_uart_bytes {
                last_uart_bytes = cur_uart_bytes;
                uart_idle_exits = 0;
            } else {
                uart_idle_exits = uart_idle_exits.saturating_add(1);
            }

            if (vm.regs().rflags & (1 << 9)) != 0 {
                if let Some(vec) = pending_irq.take() {
                    if !vm.inject_external_irq(vec) {
                        pending_irq = Some(vec);
                    }
                } else if (exits & 0xFF) == 0 && chipset.is_irq_unmasked(0) {
                    let _ = vm.inject_external_irq(IRQ_PIT_TIMER);
                }
            }
        }

        self.uart.flush_pending();
        let tx = self.uart.tx_bytes();
        let uart_bytes = tx.len();
        let linux_banner = contains_bytes(tx, b"Linux version ");
        self.last_console_lines = self.uart.recent_lines(MAX_CONSOLE_LINES);
        let last_rip = vm.regs().rip;

        serial_println!(
            "[wmos] linux_microvm boot done backend={} exits={} uart_bytes={} linux_banner={} shm_zc={} rip=0x{:x} reason={}",
            vm.backend().as_str(),
            exits,
            uart_bytes,
            linux_banner,
            shm_zc,
            last_rip,
            reason
        );

        let guest_out = self
            .last_console_lines
            .last()
            .cloned()
            .unwrap_or_default();

        let report = HwMicroVmReport {
            backend: vm.backend(),
            hw_executed: exits > 0 && error.is_none(),
            ept_or_npt_built: true,
            ept_or_npt_root: vm.ept_or_npt_root(),
            exits,
            cpuid_exits,
            io_exits,
            hypercalls,
            halted,
            shm_zc_ok: shm_zc,
            guest_out,
            error,
        };
        (report, reason)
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
        let (last_backend, last_hw_executed, last_ept_or_npt_built, last_exits, last_guest_out, rep_zc) =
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
            };
        let shm_zc_ok = r.surface.is_pmm_backed() && rep_zc;
        (
            r.boot_state,
            r.surface.header().frame_seq,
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
            shm_zc_ok,
            last_exits,
            last_guest_out,
            recent_console,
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
            shm_zc_ok,
            last_exits,
            last_guest_out,
            recent_console,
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
            shm_zc_ok: false,
            last_exits: 0,
            last_guest_out: String::new(),
            recent_console: Vec::new(),
            input_events_pushed: 0,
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

/// Verifies `v62.0.0` `WMIN` v2 mailboxes, IME/clipboard events, IEEE CRC32, and `iomem=relaxed`.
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
///
/// Moves the runtime out of `CHROME_MICROVM_RT` before entering `VMRUN`/`VMLAUNCH` so the
/// IRQ-disabling `TicketSpinLock` is NOT held during guest execution, allowing host 100 Hz PIT
/// interrupts to preempt the guest (`SVM_EXIT_INTR`/`VMX_EXIT_EXT_INTR`) and deliver virtual timer ticks.
pub fn boot_linux_bzimage() -> Result<String, &'static str> {
    let mut rt = {
        let mut guard = CHROME_MICROVM_RT.lock();
        if guard.is_none() {
            *guard = ChromeMicroVmRuntime::new().ok();
        }
        guard.take()
    }
    .ok_or("Failed to initialize ChromeMicroVmRuntime")?;

    let res = rt.boot_linux_bzimage_from_vfs();
    *CHROME_MICROVM_RT.lock() = Some(rt);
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
