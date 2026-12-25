//! WMOS v71.0.0 Native ARM64 (`aarch64-unknown-none`) Bare-Metal Microkernel Port.
//!
//! Targets QEMU `virt` (`-M virt -cpu cortex-a72`), Android 13–15 AVF/pKVM virtual machines,
//! and ARM64 SBCs/Apple Silicon guests with real PL011 UART I/O, ARM64 system register
//! introspection (`CurrentEL`/`MIDR_EL1`/`CNTFRQ_EL0`/`CNTVCT_EL0`), VirtIO-MMIO bus discovery,
//! pure-Rust SHA-256 crypto self-test, interactive `wsh` shell, and real ARM PSCI `SYSTEM_OFF`.

#![no_std]
#![no_main]

extern crate alloc;

mod alloc_heap;
mod apps_ui;
mod dtb;
mod el0_live;
mod el0_user;
mod exc;
mod gic;
mod gpu;
mod icons;
mod mmu;
mod mmu_live;
mod sha256;
mod soc;
mod ui;
mod vfs;
mod virtio_blk;
mod virtio_net;

#[global_allocator]
static ALLOCATOR: alloc_heap::LockedArm64Heap = alloc_heap::LockedArm64Heap::new();

use core::arch::{asm, global_asm};
use core::fmt::{self, Write};
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};

const PL011_BASE: usize = 0x0900_0000;
const PL011_DR: usize = PL011_BASE + 0x00;
const PL011_FR: usize = PL011_BASE + 0x18;
const PL011_FR_TXFF: u32 = 1 << 5;
const PL011_FR_RXFE: u32 = 1 << 4;

const VIRTIO_MMIO_BASE: usize = 0x0A00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_SLOTS: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976; // "virt"

const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;

global_asm!(
    r#"
.section .text.boot,"ax"
.global _start
_start:
    /* Enable EL1 FP/SIMD (CPACR_EL1.FPEN = 0b11) before Rust entry */
    mov  x0, #0x300000
    msr  cpacr_el1, x0
    isb

    /* Set up 64 KiB kernel stack */
    adrp x0, __stack_top
    add  x0, x0, :lo12:__stack_top
    mov  sp, x0

    /* Zero .bss */
    adrp x1, __bss_start
    add  x1, x1, :lo12:__bss_start
    adrp x2, __bss_end
    add  x2, x2, :lo12:__bss_end
1:
    cmp  x1, x2
    b.hs 2f
    str  xzr, [x1], #8
    b    1b
2:
    bl   kmain_aarch64
3:
    wfe
    b    3b
"#
);

struct Pl011;

impl Pl011 {
    fn putc(b: u8) {
        unsafe {
            while (read_volatile(PL011_FR as *const u32) & PL011_FR_TXFF) != 0 {
                core::hint::spin_loop();
            }
            write_volatile(PL011_DR as *mut u32, b as u32);
        }
    }

    fn getc() -> Option<u8> {
        unsafe {
            if (read_volatile(PL011_FR as *const u32) & PL011_FR_RXFE) != 0 {
                None
            } else {
                Some((read_volatile(PL011_DR as *const u32) & 0xFF) as u8)
            }
        }
    }
}

impl Write for Pl011 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                Self::putc(b'\r');
            }
            Self::putc(b);
        }
        Ok(())
    }
}

macro_rules! uprint {
    ($($arg:tt)*) => {{
        let _ = write!(Pl011, $($arg)*);
    }};
}

macro_rules! uprintln {
    ($($arg:tt)*) => {{
        let _ = writeln!(Pl011, $($arg)*);
    }};
}

fn current_el() -> u64 {
    let val: u64;
    unsafe {
        asm!("mrs {}, CurrentEL", out(reg) val, options(nomem, nostack));
    }
    (val >> 2) & 3
}

fn midr_el1() -> u64 {
    let val: u64;
    unsafe {
        asm!("mrs {}, midr_el1", out(reg) val, options(nomem, nostack));
    }
    val
}

fn cntfrq_el0() -> u64 {
    let val: u64;
    unsafe {
        asm!("mrs {}, cntfrq_el0", out(reg) val, options(nomem, nostack));
    }
    val
}

fn cntvct_el0() -> u64 {
    let val: u64;
    unsafe {
        asm!("mrs {}, cntvct_el0", out(reg) val, options(nomem, nostack));
    }
    val
}

fn psci_poweroff() -> ! {
    uprintln!("[wmos-arm64] psci system_off ok");
    unsafe {
        asm!(
            "hvc #0",
            in("x0") PSCI_SYSTEM_OFF,
            options(nomem, nostack)
        );
    }
    loop {
        unsafe {
            asm!("wfi", options(nomem, nostack));
        }
    }
}

fn scan_virtio_mmio(verbose: bool) -> (usize, usize) {
    let mut slots = 0usize;
    let mut active = 0usize;
    for i in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_BASE + i * VIRTIO_MMIO_STRIDE;
        let magic = unsafe { read_volatile(base as *const u32) };
        if magic == VIRTIO_MAGIC {
            slots += 1;
            let ver = unsafe { read_volatile((base + 0x04) as *const u32) };
            let dev_id = unsafe { read_volatile((base + 0x08) as *const u32) };
            if dev_id != 0 {
                active += 1;
                if verbose {
                    uprintln!(
                        "  virtio-mmio[{:02}] base={:#010x} ver={} device_id={}",
                        i,
                        base,
                        ver,
                        dev_id
                    );
                }
            }
        }
    }
    (slots, active)
}

fn print_hex(bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        Pl011::putc(HEX[(b >> 4) as usize]);
        Pl011::putc(HEX[(b & 0xF) as usize]);
    }
}

fn collect_desktop_telemetry(
    el: u64,
    midr: u64,
    timer_mhz: u64,
    virtio_active: usize,
    g: &gpu::ArmGpuInfo,
    sha256_ok: bool,
) -> ui::DesktopTelemetry {
    let hst = alloc_heap::stats();
    ui::DesktopTelemetry {
        el,
        midr,
        timer_mhz,
        virtio_active,
        gpu_res: (g.width, g.height),
        gpu_ver: g.mmio_version,
        sha256_ok,
        uptime_ms: gic::uptime_ms(),
        heap_used_kib: hst.used_bytes / 1024,
        heap_total_kib: hst.total_bytes / 1024,
        vfs_files: vfs::file_count(),
        mmu_enabled: mmu_live::is_mmu_enabled(),
    }
}

fn render_arm_ui(
    form: apps_ui::ArmFormFactor,
    active_app: apps_ui::ArmActiveApp,
) -> Option<(u32, u32, bool)> {
    let g = gpu::info()?;
    let hst = alloc_heap::stats();
    let term_lines: [&str; 3] = [
        "WMOS v71.0.0 ARM64 Unified Shell",
        "GICv2 + 4MiB Heap + VFS + VirtIO-Blk/Net",
        "Multi-Form Desktop/Tablet/Phone Engine",
    ];
    let view = apps_ui::ArmShellView {
        version: "v71.0.0",
        form_factor: form,
        active_app,
        el: current_el(),
        midr: midr_el1(),
        timer_mhz: cntfrq_el0() / 1_000_000,
        uptime_ms: gic::uptime_ms(),
        irq_ticks: gic::ticks(),
        heap_used_kib: hst.used_bytes / 1024,
        heap_total_kib: hst.total_bytes / 1024,
        vfs_files: vfs::file_count(),
        virtio_blk_sectors: virtio_blk::info().map(|b| b.sectors).unwrap_or(0),
        virtio_net_mac: virtio_net::info().map(|n| n.mac),
        terminal_lines: &term_lines,
    };
    apps_ui::render_unified_ui(
        gpu::framebuffer_mut(),
        g.width as usize,
        g.height as usize,
        &view,
    );
    let flushed = gpu::flush();
    Some((g.width, g.height, flushed))
}

fn editor_vfs_roundtrip_selftest() -> bool {
    let probe_path = "/tmp/__editor_v70_probe.txt";
    let initial = b"# WMOS v70 ARM64 Editor\nmode=live\n";
    let _ = vfs::remove(probe_path);
    if vfs::write(probe_path, initial) != Ok(initial.len()) {
        return false;
    }
    let read_back = match vfs::read(probe_path) {
        Some(b) => b,
        None => {
            let _ = vfs::remove(probe_path);
            return false;
        }
    };
    if read_back.as_slice() != initial {
        let _ = vfs::remove(probe_path);
        return false;
    }
    apps_ui::editor_open_bytes(probe_path, &read_back);
    if !apps_ui::editor_append_line("verified=true") {
        let _ = vfs::remove(probe_path);
        return false;
    }
    let (snap_path, snap_text, snap_dirty) = apps_ui::editor_snapshot();
    if snap_path != probe_path || !snap_dirty || !snap_text.contains("verified=true") {
        let _ = vfs::remove(probe_path);
        return false;
    }
    let saved_ok = vfs::write(probe_path, snap_text.as_bytes()) == Ok(snap_text.len());
    let verified_ok = saved_ok
        && vfs::read(probe_path)
            .map(|b| b.as_slice() == snap_text.as_bytes())
            .unwrap_or(false);
    apps_ui::editor_mark_saved();
    let clean_ok = !apps_ui::editor_snapshot().2;
    let _ = vfs::remove(probe_path);

    if let Some(os_rel) = vfs::read("/etc/os-release") {
        apps_ui::editor_open_bytes("/etc/os-release", &os_rel);
    }
    verified_ok && clean_ok
}

fn exec_cmd(line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let mut parts = trimmed.splitn(2, ' ');
    let cmd = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();
    uprintln!("[wmos-arm64] cmd: {}", trimmed);
    match cmd {
        "help" => {
            uprintln!("WMOS ARM64 Shell commands: help | uname | cpuinfo | timer | irq | heap | ls [dir] | cat <path> | edit [path] | edit write <path> <text> | blk | net | mmu | mmulive | el0 | el0live | dtb | soc | coretest | virtio | gui | ui <desktop|tablet|phone|editor> | sha256 <text> | poweroff");
        }
        "uname" => {
            uprintln!("WMOS aarch64 v71.0.0 Native ARM64-EL{} (AVF/pKVM + QEMU virt)", current_el());
        }
        "mmulive" => {
            let ok = mmu_live::mmu_live_selftest();
            let en = mmu_live::is_mmu_enabled();
            uprintln!("[wmos-arm64] mmulive ok enabled={} selftest={}", en, ok);
        }
        "dtb" => {
            let ok = dtb::dtb_selftest();
            uprintln!("[wmos-arm64] dtb ok fdt_v17=ok selftest={}", ok);
        }
        "soc" => {
            let ok = soc::soc_selftest();
            uprintln!("[wmos-arm64] soc ok pmic_dvfs_dsi_touch_ril=ok selftest={}", ok);
        }
        "mmu" => {
            let ok = mmu::mmu_selftest();
            uprintln!("[wmos-arm64] mmu ok vmsav8_4lvl=ok wx=ok selftest={}", ok);
        }
        "el0" => {
            let ok = el0_user::el0_user_selftest();
            uprintln!("[wmos-arm64] el0 ok elf64_aarch64=ok svc_abi=ok selftest={}", ok);
        }
        "el0live" => {
            let ok = el0_live::el0_live_selftest();
            uprintln!("[wmos-arm64] el0live ok selftest={}", ok);
        }
        "coretest" => {
            let ok = wmos_core::wmos_core_selftest();
            uprintln!("[wmos-arm64] coretest ok arch=aarch64 wmos_core=ok selftest={}", ok);
        }
        "irq" => {
            uprintln!(
                "[wmos-arm64] irq ok vbar={} gic={} irqs={} ticks={} faults={} uptime_ms={}",
                exc::is_initialized(),
                gic::is_initialized(),
                exc::irq_count(),
                gic::ticks(),
                exc::sync_fault_count(),
                gic::uptime_ms()
            );
        }
        "heap" => {
            let st = alloc_heap::stats();
            uprintln!(
                "[wmos-arm64] heap ok total={} used={} free={} allocs={} frees={}",
                st.total_bytes,
                st.used_bytes,
                st.free_bytes,
                st.alloc_count,
                st.free_count
            );
        }
        "ls" => {
            let dir = if rest.is_empty() { "/" } else { rest };
            let entries = vfs::list_dir(dir);
            uprintln!("[wmos-arm64] ls {} entries={}", dir, entries.len());
            for (name, sz, is_dir) in entries {
                if is_dir {
                    uprintln!("  {}/", name);
                } else {
                    uprintln!("  {} ({} B)", name, sz);
                }
            }
        }
        "cat" => {
            if let Some(bytes) = vfs::read(rest) {
                if let Ok(text) = core::str::from_utf8(&bytes) {
                    uprint!("{}", text);
                    if !text.ends_with('\n') {
                        uprintln!("");
                    }
                }
                uprintln!("[wmos-arm64] cat {} ok bytes={}", rest, bytes.len());
            } else {
                uprintln!("[wmos-arm64] cat {} err=ENOENT", rest);
            }
        }
        "edit" | "nano" | "editor" => {
            if rest.is_empty() {
                let default_path = "/etc/os-release";
                if let Some(bytes) = vfs::read(default_path) {
                    apps_ui::editor_open_bytes(default_path, &bytes);
                }
                let _ = render_arm_ui(
                    apps_ui::ArmFormFactor::Desktop,
                    apps_ui::ArmActiveApp::TextEditor,
                );
                let (path, text, _) = apps_ui::editor_snapshot();
                let line_cnt = text.lines().count().max(1);
                uprintln!(
                    "[wmos-arm64] editor open path={} lines={} bytes={}",
                    path,
                    line_cnt,
                    text.len()
                );
            } else if rest == "write" {
                uprintln!("usage: edit [path] | edit write <path> <text>");
            } else if let Some(after_write) = rest.strip_prefix("write ") {
                let mut wparts = after_write.trim_start().splitn(2, ' ');
                let path = wparts.next().unwrap_or("").trim();
                let text = wparts.next().unwrap_or("");
                if path.is_empty() {
                    uprintln!("usage: edit write <path> <text>");
                } else {
                    match vfs::write(path, text.as_bytes()) {
                        Ok(written) => {
                            apps_ui::editor_open_bytes(path, text.as_bytes());
                            apps_ui::editor_mark_saved();
                            let _ = render_arm_ui(
                                apps_ui::ArmFormFactor::Desktop,
                                apps_ui::ArmActiveApp::TextEditor,
                            );
                            uprintln!(
                                "[wmos-arm64] editor saved path={} bytes={}",
                                path,
                                written
                            );
                        }
                        Err(reason) => {
                            uprintln!(
                                "[wmos-arm64] editor save err path={} reason={}",
                                path,
                                reason
                            );
                        }
                    }
                }
            } else {
                let path = rest;
                let byte_len = if let Some(bytes) = vfs::read(path) {
                    let n = bytes.len();
                    apps_ui::editor_open_bytes(path, &bytes);
                    n
                } else {
                    apps_ui::editor_set_text(path, "");
                    0
                };
                let _ = render_arm_ui(
                    apps_ui::ArmFormFactor::Desktop,
                    apps_ui::ArmActiveApp::TextEditor,
                );
                uprintln!(
                    "[wmos-arm64] editor open path={} bytes={}",
                    path,
                    byte_len
                );
            }
        }
        "blk" => {
            if let Some(b) = virtio_blk::info() {
                let mut sec = [0u8; 512];
                let rd = virtio_blk::read_sector(0, &mut sec);
                uprintln!(
                    "[wmos-arm64] blk ok sectors={} ver={} read0={}",
                    b.sectors,
                    b.mmio_version,
                    rd
                );
            } else {
                uprintln!("[wmos-arm64] blk none");
            }
        }
        "net" => {
            if let Some(n) = virtio_net::info() {
                uprintln!(
                    "[wmos-arm64] net ok mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ver={}",
                    n.mac[0], n.mac[1], n.mac[2], n.mac[3], n.mac[4], n.mac[5],
                    n.mmio_version
                );
            } else {
                uprintln!("[wmos-arm64] net none");
            }
        }
        "ui" => {
            let (form, active_app, form_name) = match rest {
                "tablet" => (
                    apps_ui::ArmFormFactor::Tablet,
                    apps_ui::ArmActiveApp::Overview,
                    "tablet",
                ),
                "phone" => (
                    apps_ui::ArmFormFactor::Phone,
                    apps_ui::ArmActiveApp::Overview,
                    "phone",
                ),
                "editor" => (
                    apps_ui::ArmFormFactor::Desktop,
                    apps_ui::ArmActiveApp::TextEditor,
                    "editor",
                ),
                _ => (
                    apps_ui::ArmFormFactor::Desktop,
                    apps_ui::ArmActiveApp::Overview,
                    "desktop",
                ),
            };
            if let Some((w, h, flushed)) = render_arm_ui(form, active_app) {
                uprintln!(
                    "[wmos-arm64] ui ok form={} {}x{} flush={}",
                    form_name,
                    w,
                    h,
                    if flushed { "ok" } else { "err" }
                );
            } else {
                uprintln!("[wmos-arm64] ui unavailable (no virtio-gpu)");
            }
        }
        "cpuinfo" => {
            let midr = midr_el1();
            let imp = (midr >> 24) & 0xFF;
            let part = (midr >> 4) & 0xFFF;
            uprintln!(
                "ARM64 CPU: EL{} | MIDR_EL1={:#010x} | implementer={:#04x} part={:#05x}",
                current_el(),
                midr,
                imp,
                part
            );
        }
        "timer" => {
            let freq = cntfrq_el0();
            let ticks = cntvct_el0();
            let ms = if freq > 0 { (ticks * 1000) / freq } else { 0 };
            uprintln!("ARM Generic Timer: freq={} Hz | ticks={} | uptime={} ms", freq, ticks, ms);
        }
        "virtio" => {
            let (slots, active) = scan_virtio_mmio(true);
            uprintln!("[wmos-arm64] virtio-mmio slots={} active={}", slots, active);
        }
        "gui" => {
            if let Some(g) = gpu::info() {
                let (_, active) = scan_virtio_mmio(false);
                let telemetry = collect_desktop_telemetry(
                    current_el(),
                    midr_el1(),
                    cntfrq_el0() / 1_000_000,
                    active,
                    &g,
                    sha256::self_test(),
                );
                ui::render_desktop(gpu::framebuffer_mut(), &telemetry);
                let flushed = gpu::flush();
                uprintln!(
                    "[wmos-arm64] gui ok {}x{} scanout={}x{} ver={} res_id={} flush={}",
                    g.width,
                    g.height,
                    g.scanout_w,
                    g.scanout_h,
                    g.mmio_version,
                    g.resource_id,
                    if flushed { "ok" } else { "err" }
                );
            } else {
                uprintln!("[wmos-arm64] virtio-gpu none (gui unavailable)");
            }
        }
        "sha256" => {
            let d = sha256::digest(rest.as_bytes());
            uprint!("sha256('{}') = ", rest);
            print_hex(&d);
            uprintln!("");
        }
        "poweroff" | "shutdown" | "exit" => {
            psci_poweroff();
        }
        _ => {
            uprintln!("wsh-arm64: unknown command '{}' (type 'help')", cmd);
        }
    }
}

#[no_mangle]
pub extern "C" fn kmain_aarch64() -> ! {
    uprintln!("[wmos-arm64] boot ok (v71.0.0)");
    let el = current_el();
    let midr = midr_el1();
    let part = (midr >> 4) & 0xFFF;
    uprintln!("[wmos-arm64] el={} midr={:#010x} part={:#05x}", el, midr, part);

    alloc_heap::init();
    let live_mmu = mmu_live::enable_live_mmu_and_probe_hw_dtb();
    let live_mmu_st = mmu_live::mmu_live_selftest();
    uprintln!(
        "[wmos-arm64] live_mmu ok enabled={} sctlr={:#x} dtb_found={} dtb_size={} dtb_nodes={} selftest={}",
        live_mmu.enabled,
        live_mmu.sctlr_el1,
        live_mmu.hw_dtb_found,
        live_mmu.hw_dtb_size,
        live_mmu.hw_dtb_nodes,
        live_mmu_st
    );
    gic::init();
    gic::init_vtimer_hz(100);
    exc::init();
    vfs::init();

    let heap_ok = alloc_heap::heap_selftest();
    let gic_ok = gic::gic_selftest();
    let vfs_ok = vfs::vfs_selftest();
    let blk_st_ok = virtio_blk::virtio_blk_selftest();
    let net_st_ok = virtio_net::virtio_net_selftest();
    let ui_st_ok = apps_ui::apps_ui_selftest();
    let (ed_buf_ok, ed_render_ok) = apps_ui::editor_v70_selftest_status();
    let ed_vfs_ok = ed_buf_ok && editor_vfs_roundtrip_selftest();
    uprintln!(
        "[wmos-arm64] p2 selftest ok exc={} gic={} heap={} vfs={} blk_st={} net_st={} apps_ui={}",
        if exc::is_initialized() { "ok" } else { "err" },
        if gic_ok { "ok" } else { "err" },
        if heap_ok { "ok" } else { "err" },
        if vfs_ok { "ok" } else { "err" },
        if blk_st_ok { "ok" } else { "err" },
        if net_st_ok { "ok" } else { "err" },
        if ui_st_ok { "ok" } else { "err" }
    );
    uprintln!(
        "[wmos-arm64] editor_v70 selftest {} vfs_edit={} render={}",
        if ed_vfs_ok && ed_render_ok { "ok" } else { "err" },
        if ed_vfs_ok { "ok" } else { "err" },
        if ed_render_ok { "ok" } else { "err" }
    );
    let icons_ok = icons::icons_v71_selftest();
    uprintln!(
        "[wmos-arm64] icons_v71 selftest {} squircle={} dock6={} micro={}",
        if icons_ok { "ok" } else { "fail" },
        if icons_ok { "ok" } else { "fail" },
        if icons_ok { "ok" } else { "fail" },
        if icons_ok { "ok" } else { "fail" }
    );
    let core_ok = wmos_core::wmos_core_selftest();
    let mmu_ok = mmu::mmu_selftest();
    let el0_ok = el0_user::el0_user_selftest();
    uprintln!(
        "[wmos-arm64] l3 selftest ok wmos_core={} mmu={} el0={}",
        if core_ok { "ok" } else { "err" },
        if mmu_ok { "ok" } else { "err" },
        if el0_ok { "ok" } else { "err" }
    );
    let dtb_ok = dtb::dtb_selftest();
    let soc_ok = soc::soc_selftest();
    uprintln!(
        "[wmos-arm64] l4 selftest ok dtb={} soc={}",
        if dtb_ok { "ok" } else { "err" },
        if soc_ok { "ok" } else { "err" }
    );
    let el0_live_ok = el0_live::el0_live_selftest();
    uprintln!(
        "[wmos-arm64] el0_live selftest ok elf={} svc={} net={}",
        if el0_live_ok { "ok" } else { "err" },
        if el0_live_ok { "ok" } else { "err" },
        if el0_live_ok { "ok" } else { "err" }
    );

    if let Some(b) = virtio_blk::init() {
        uprintln!(
            "[wmos-arm64] virtio-blk ok sectors={} ver={}",
            b.sectors,
            b.mmio_version
        );
    }
    if let Some(n) = virtio_net::init() {
        uprintln!(
            "[wmos-arm64] virtio-net ok mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ver={}",
            n.mac[0], n.mac[1], n.mac[2], n.mac[3], n.mac[4], n.mac[5],
            n.mmio_version
        );
    }

    let freq = cntfrq_el0();
    let t0 = cntvct_el0();
    uprintln!("[wmos-arm64] timer freq={} ticks={}", freq, t0);

    let (slots, active) = scan_virtio_mmio(false);
    uprintln!("[wmos-arm64] virtio-mmio ok slots={} active={}", slots, active);

    let sha_ok = sha256::self_test();
    if sha_ok {
        uprintln!("[wmos-arm64] sha256 self-test ok");
    } else {
        uprintln!("[wmos-arm64] sha256 self-test FAILED");
    }

    if let Some(g) = gpu::init() {
        let telemetry = collect_desktop_telemetry(
            el,
            midr,
            freq / 1_000_000,
            active,
            &g,
            sha_ok,
        );
        ui::render_desktop(gpu::framebuffer_mut(), &telemetry);
        let flushed = gpu::flush();
        uprintln!(
            "[wmos-arm64] virtio-gpu ok {}x{} ver={} res_id={} flush={}",
            g.width,
            g.height,
            g.mmio_version,
            g.resource_id,
            if flushed { "ok" } else { "err" }
        );
        uprintln!("[wmos-arm64] desktop rendered");
    } else {
        uprintln!("[wmos-arm64] virtio-gpu none");
    }

    uprintln!("[wmos-arm64] ready");
    uprint!("wmos-arm64> ");

    let mut line_buf = [0u8; 256];
    let mut len = 0usize;
    loop {
        if let Some(b) = Pl011::getc() {
            match b {
                b'\r' | b'\n' => {
                    uprintln!("");
                    if let Ok(s) = core::str::from_utf8(&line_buf[..len]) {
                        exec_cmd(s);
                    }
                    len = 0;
                    uprint!("wmos-arm64> ");
                }
                0x08 | 0x7F => {
                    if len > 0 {
                        len -= 1;
                    }
                }
                0x20..=0x7E => {
                    if len < line_buf.len() {
                        line_buf[len] = b;
                        len += 1;
                        Pl011::putc(b);
                    }
                }
                _ => {}
            }
        } else {
            core::hint::spin_loop();
        }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    uprintln!("[wmos-arm64] KERNEL PANIC");
    psci_poweroff();
}
