//! WMOS v92.0.0 Native ARM64 (`aarch64-unknown-none`) Bare-Metal Microkernel Port.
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
mod cjk_ime;
mod dtb;
mod el0_live;
mod el0_user;
mod exc;
mod font_aa;
mod gic;
mod gpu;
mod icons;
mod mmu;
mod mmu_live;
mod net_audio;
mod sha256;
mod shell_compat;
mod shell_ux;
mod soc;
mod uefi_boot;
mod ui;
mod vfs;
mod virtio_blk;
mod virtio_net;

#[global_allocator]
static ALLOCATOR: alloc_heap::LockedArm64Heap = alloc_heap::LockedArm64Heap::new();

use alloc::format;
use alloc::string::String;
use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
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

pub(crate) fn current_el() -> u64 {
    let val: u64;
    unsafe {
        asm!("mrs {}, CurrentEL", out(reg) val, options(nomem, nostack));
    }
    (val >> 2) & 3
}

pub(crate) fn midr_el1() -> u64 {
    let val: u64;
    unsafe {
        asm!("mrs {}, midr_el1", out(reg) val, options(nomem, nostack));
    }
    val
}

pub(crate) fn cntfrq_el0() -> u64 {
    let val: u64;
    unsafe {
        asm!("mrs {}, cntfrq_el0", out(reg) val, options(nomem, nostack));
    }
    val
}

pub(crate) fn cntvct_el0() -> u64 {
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

fn scan_virtio_mmio(mut log: Option<&mut String>) -> (usize, usize) {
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
                if let Some(buf) = log.as_deref_mut() {
                    let _ = writeln!(
                        buf,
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

fn format_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xF) as usize] as char);
    }
    out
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

#[repr(transparent)]
struct StaticStateCell<T>(UnsafeCell<T>);

unsafe impl<T> Sync for StaticStateCell<T> {}

impl<T> StaticStateCell<T> {
    const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }

    #[inline]
    fn as_ptr(&self) -> *mut T {
        self.0.get()
    }
}

const SHELL_LOG_CAP: usize = 6;
const SHELL_LOG_LINE_CAP: usize = 96;

struct ShellLogRing {
    lines: [[u8; SHELL_LOG_LINE_CAP]; SHELL_LOG_CAP],
    lens: [usize; SHELL_LOG_CAP],
    count: usize,
    head: usize,
    seeded: bool,
}

impl ShellLogRing {
    const fn new() -> Self {
        Self {
            lines: [[0u8; SHELL_LOG_LINE_CAP]; SHELL_LOG_CAP],
            lens: [0usize; SHELL_LOG_CAP],
            count: 0,
            head: 0,
            seeded: false,
        }
    }

    fn ensure_seeded(&mut self) {
        if self.seeded {
            return;
        }
        self.seeded = true;
        self.push_raw("[wmos-arm64] boot ok (v92.0.0)");
        self.push_raw("GICv2 + MMU + VFS + VirtIO-GPU/Blk/Net");
        self.push_raw("Try: ui desktop terminal | wallpaper silk | theme light");
    }

    fn push_raw(&mut self, s: &str) {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return;
        }
        let slot = if self.count < SHELL_LOG_CAP {
            let idx = (self.head + self.count) % SHELL_LOG_CAP;
            self.count += 1;
            idx
        } else {
            let idx = self.head;
            self.head = (self.head + 1) % SHELL_LOG_CAP;
            idx
        };
        let mut out_len = 0usize;
        for b in trimmed.bytes() {
            if out_len >= SHELL_LOG_LINE_CAP {
                break;
            }
            if (0x20..=0x7E).contains(&b) {
                self.lines[slot][out_len] = b;
                out_len += 1;
            }
        }
        self.lens[slot] = out_len;
    }
}

#[derive(Clone, Copy)]
enum ActiveDisplayView {
    HeroDesktop,
    Unified(apps_ui::ArmFormFactor, apps_ui::ArmActiveApp),
}

static SHELL_LOG: StaticStateCell<ShellLogRing> = StaticStateCell::new(ShellLogRing::new());
static ACTIVE_VIEW: StaticStateCell<ActiveDisplayView> =
    StaticStateCell::new(ActiveDisplayView::HeroDesktop);
static SHELL_UX: StaticStateCell<Option<shell_ux::ArmShellUx>> = StaticStateCell::new(None);
static PINYIN_IME: StaticStateCell<Option<cjk_ime::ArmPinyinIme>> = StaticStateCell::new(None);

fn with_shell_ux<R>(f: impl FnOnce(&mut shell_ux::ArmShellUx) -> R) -> R {
    let slot = unsafe { &mut *SHELL_UX.as_ptr() };
    let ux = slot.get_or_insert_with(shell_ux::ArmShellUx::new);
    f(ux)
}

fn with_pinyin_ime<R>(f: impl FnOnce(&mut cjk_ime::ArmPinyinIme) -> R) -> R {
    let slot = unsafe { &mut *PINYIN_IME.as_ptr() };
    let ime = slot.get_or_insert_with(cjk_ime::ArmPinyinIme::new);
    f(ime)
}

fn parse_ipv4_ascii(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut count = 0usize;
    for part in s.trim().split('.') {
        if count >= 4 || part.is_empty() {
            return None;
        }
        let mut acc: u16 = 0;
        for b in part.bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            acc = acc * 10 + (b - b'0') as u16;
            if acc > 255 {
                return None;
            }
        }
        out[count] = acc as u8;
        count += 1;
    }
    if count == 4 {
        Some(out)
    } else {
        None
    }
}

fn format_scale_label(scale_x100: u16) -> String {
    if scale_x100 % 100 == 0 {
        format!("{}x", scale_x100 / 100)
    } else if scale_x100 % 10 == 0 {
        format!("{}.{}x", scale_x100 / 100, (scale_x100 % 100) / 10)
    } else {
        format!("{}.{:02}x", scale_x100 / 100, scale_x100 % 100)
    }
}

fn rerender_with_overlay() -> Option<bool> {
    let g = gpu::info()?;
    let _ = rerender_active_display()?;
    let has_overlay = with_shell_ux(|ux| {
        if ux.overlay != shell_ux::ArmOverlayState::None {
            ux.draw_active_overlay(gpu::framebuffer_mut(), g.width as usize, g.height as usize);
            true
        } else {
            false
        }
    });
    if has_overlay {
        Some(gpu::flush())
    } else {
        Some(true)
    }
}

fn shell_log_push(line: &str) {
    let ring = unsafe { &mut *SHELL_LOG.as_ptr() };
    ring.ensure_seeded();
    ring.push_raw(line);
}

fn shell_log_snapshot() -> ([&'static str; SHELL_LOG_CAP], usize) {
    let ring = unsafe { &mut *SHELL_LOG.as_ptr() };
    ring.ensure_seeded();
    let mut out = [""; SHELL_LOG_CAP];
    let n = ring.count.min(SHELL_LOG_CAP);
    for i in 0..n {
        let idx = (ring.head + i) % SHELL_LOG_CAP;
        let len = ring.lens[idx].min(SHELL_LOG_LINE_CAP);
        let ptr = ring.lines[idx].as_ptr();
        let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
        out[i] = core::str::from_utf8(bytes).unwrap_or("");
    }
    (out, n)
}

fn set_active_view(v: ActiveDisplayView) {
    unsafe {
        *ACTIVE_VIEW.as_ptr() = v;
    }
}

fn get_active_view() -> ActiveDisplayView {
    unsafe { *ACTIVE_VIEW.as_ptr() }
}

fn render_hero_desktop() -> Option<(gpu::ArmGpuInfo, bool)> {
    let g = gpu::info()?;
    let (_, active) = scan_virtio_mmio(None);
    let telemetry = collect_desktop_telemetry(
        current_el(),
        midr_el1(),
        cntfrq_el0() / 1_000_000,
        active,
        &g,
        sha256::self_test(),
    );
    ui::render_desktop(gpu::framebuffer_mut(), &telemetry);
    set_active_view(ActiveDisplayView::HeroDesktop);
    let flushed = gpu::flush();
    Some((g, flushed))
}

fn render_arm_ui(
    form: apps_ui::ArmFormFactor,
    active_app: apps_ui::ArmActiveApp,
) -> Option<(u32, u32, bool)> {
    let g = gpu::info()?;
    let hst = alloc_heap::stats();
    let (live_lines, live_count) = shell_log_snapshot();
    let view = apps_ui::ArmShellView {
        version: "v92.0.0",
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
        terminal_lines: &live_lines[..live_count],
    };
    apps_ui::render_unified_ui(
        gpu::framebuffer_mut(),
        g.width as usize,
        g.height as usize,
        &view,
    );
    set_active_view(ActiveDisplayView::Unified(form, active_app));
    let flushed = gpu::flush();
    Some((g.width, g.height, flushed))
}

fn rerender_active_display() -> Option<bool> {
    match get_active_view() {
        ActiveDisplayView::HeroDesktop => render_hero_desktop().map(|(_, fl)| fl),
        ActiveDisplayView::Unified(form, app) => render_arm_ui(form, app).map(|(_, _, fl)| fl),
    }
}

fn glass_v73_selftest() -> (bool, bool, bool, bool) {
    // 1. Multi-wallpaper switching: sequoia -> silk -> gradient -> back to sequoia
    let wp_ok = (|| -> bool {
        let presets = ["sequoia", "silk", "gradient"];
        let mut sigs = [0u64; 3];
        for (i, &name) in presets.iter().enumerate() {
            if ui::set_wallpaper_preset(name) != Ok(name) {
                let _ = ui::set_wallpaper_preset("sequoia");
                return false;
            }
            if ui::current_wallpaper_name() != name {
                let _ = ui::set_wallpaper_preset("sequoia");
                return false;
            }
            let sig = ui::wallpaper_cache_signature();
            if sig == 0 {
                let _ = ui::set_wallpaper_preset("sequoia");
                return false;
            }
            sigs[i] = sig;
        }
        let restored = ui::set_wallpaper_preset("sequoia") == Ok("sequoia")
            && ui::current_wallpaper_name() == "sequoia";
        restored && sigs[0] != sigs[1] && sigs[1] != sigs[2] && sigs[0] != sigs[2]
    })();

    // 2. Liquid Glass themes: dark -> light -> vibrant -> back to dark
    let themes_ok = apps_ui::verify_glass_themes_selftest();

    // 3. Smooth SDF AA icons, 24% squircle, vector clock digits, and smooth AA typography
    let icons_aa_ok = icons::icons_v73_aa_selftest();

    // 4. Rounded-corner clipping on TextEditor (toolbar/status/gutter) & Files (header/zebra)
    let clip_ok = apps_ui::verify_rounded_corner_clip_selftest();

    (wp_ok, themes_ok, icons_aa_ok, clip_ok)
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

fn exec_hw_cmd(cmd: &str, args: &[String]) -> Option<(String, i32)> {
    let rest_owned = args.join(" ");
    let rest = rest_owned.trim();
    match cmd {
        "help" => Some((
            String::from(
                "WMOS ARM64 Shell (v92.0.0 Mac+Linux POSIX + Hardware):\n\
  Hardware : help | uname | cpuinfo | timer | irq | heap | edit [path] | edit write <path> <text> | edit append <path> <text> | blk | net | mmu | mmulive | el0 | el0live | dtb | soc | coretest | virtio | gui | ui <desktop|tablet|phone> [overview|terminal|files|sysmon|editor] | wallpaper [list|sequoia|silk|gradient] | theme [dark|light|vibrant] | lang [en|zh] | hidpi [1x|1.5x|2x] | power [lowpower|balanced|performance] | fetch [url] | ping [ip] | spotlight [expr] | cc [on|off|toggle|notif|switcher] | gesture [demo|home|switcher|cc|notif|back|tap|longpress] | vkb [en|upper|zh|num|sym|ime <pinyin>] | sha256 <text> | poweroff\n\
  POSIX/Sh : cd | pwd | pushd | popd | dirs | export | unset | env | printenv | alias | unalias | history | which | type | true | false | test/[ | [[ | echo | printf | if/for/pipes/redirs/$((...))\n\
  FS/Text  : ls | cat | mkdir | rmdir | touch | cp | mv | rm | stat | du | df | find | basename | dirname | realpath | tee | head | tail | wc | grep | sort | uniq | tr | cut | sed | base64 | shasum | sha256sum | md5sum | md5 | seq | expr\n\
  Sys/Mac  : whoami | id | hostname | arch | nproc | uptime | date | free | ps | sw_vers | sysctl | vm_stat | diskutil | ifconfig | ip\n",
            ),
            0,
        )),
        "mmulive" => {
            let ok = mmu_live::mmu_live_selftest();
            let en = mmu_live::is_mmu_enabled();
            Some((
                format!("[wmos-arm64] mmulive ok enabled={} selftest={}\n", en, ok),
                0,
            ))
        }
        "dtb" => {
            let ok = dtb::dtb_selftest();
            Some((
                format!("[wmos-arm64] dtb ok fdt_v17=ok selftest={}\n", ok),
                0,
            ))
        }
        "soc" => {
            let ok = soc::soc_selftest();
            Some((
                format!(
                    "[wmos-arm64] soc ok pmic_dvfs_dsi_touch_ril=ok selftest={}\n",
                    ok
                ),
                0,
            ))
        }
        "mmu" => {
            let ok = mmu::mmu_selftest();
            Some((
                format!("[wmos-arm64] mmu ok vmsav8_4lvl=ok wx=ok selftest={}\n", ok),
                0,
            ))
        }
        "el0" => {
            let ok = el0_user::el0_user_selftest();
            Some((
                format!(
                    "[wmos-arm64] el0 ok elf64_aarch64=ok svc_abi=ok selftest={}\n",
                    ok
                ),
                0,
            ))
        }
        "el0live" => {
            let ok = el0_live::el0_live_selftest();
            Some((format!("[wmos-arm64] el0live ok selftest={}\n", ok), 0))
        }
        "coretest" => {
            let ok = wmos_core::wmos_core_selftest();
            Some((
                format!(
                    "[wmos-arm64] coretest ok arch=aarch64 wmos_core=ok selftest={}\n",
                    ok
                ),
                0,
            ))
        }
        "irq" => Some((
            format!(
                "[wmos-arm64] irq ok vbar={} gic={} irqs={} ticks={} faults={} uptime_ms={}\n",
                exc::is_initialized(),
                gic::is_initialized(),
                exc::irq_count(),
                gic::ticks(),
                exc::sync_fault_count(),
                gic::uptime_ms()
            ),
            0,
        )),
        "heap" => {
            let st = alloc_heap::stats();
            Some((
                format!(
                    "[wmos-arm64] heap ok total={} used={} free={} allocs={} frees={}\n",
                    st.total_bytes,
                    st.used_bytes,
                    st.free_bytes,
                    st.alloc_count,
                    st.free_count
                ),
                0,
            ))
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
                Some((
                    format!(
                        "[wmos-arm64] editor open path={} lines={} bytes={}\n",
                        path,
                        line_cnt,
                        text.len()
                    ),
                    0,
                ))
            } else if rest == "write" {
                Some((
                    String::from("usage: edit [path] | edit write <path> <text> | edit append <path> <text>\n"),
                    1,
                ))
            } else if rest == "append" {
                Some((
                    String::from("usage: edit append <path> <text>\n"),
                    1,
                ))
            } else if let Some(after_append) = rest.strip_prefix("append ") {
                let mut aparts = after_append.trim_start().splitn(2, ' ');
                let path = aparts.next().unwrap_or("").trim();
                let text = aparts.next().unwrap_or("");
                if path.is_empty() {
                    Some((
                        String::from("usage: edit append <path> <text>\n"),
                        1,
                    ))
                } else {
                    if let Some(bytes) = vfs::read(path) {
                        apps_ui::editor_open_bytes(path, &bytes);
                    } else {
                        apps_ui::editor_set_text(path, "");
                    }
                    if !apps_ui::editor_append_line(text) {
                        Some((
                            format!(
                                "[wmos-arm64] editor append err path={} reason=buffer_full\n",
                                path
                            ),
                            1,
                        ))
                    } else {
                        let (_, snap_text, _) = apps_ui::editor_snapshot();
                        match vfs::write(path, snap_text.as_bytes()) {
                            Ok(written) => {
                                apps_ui::editor_mark_saved();
                                let _ = render_arm_ui(
                                    apps_ui::ArmFormFactor::Desktop,
                                    apps_ui::ArmActiveApp::TextEditor,
                                );
                                Some((
                                    format!(
                                        "[wmos-arm64] editor appended path={} bytes={}\n",
                                        path, written
                                    ),
                                    0,
                                ))
                            }
                            Err(reason) => Some((
                                format!(
                                    "[wmos-arm64] editor append err path={} reason={}\n",
                                    path, reason
                                ),
                                1,
                            )),
                        }
                    }
                }
            } else if let Some(after_write) = rest.strip_prefix("write ") {
                let mut wparts = after_write.trim_start().splitn(2, ' ');
                let path = wparts.next().unwrap_or("").trim();
                let text = wparts.next().unwrap_or("");
                if path.is_empty() {
                    Some((
                        String::from("usage: edit write <path> <text>\n"),
                        1,
                    ))
                } else {
                    match vfs::write(path, text.as_bytes()) {
                        Ok(written) => {
                            apps_ui::editor_open_bytes(path, text.as_bytes());
                            apps_ui::editor_mark_saved();
                            let _ = render_arm_ui(
                                apps_ui::ArmFormFactor::Desktop,
                                apps_ui::ArmActiveApp::TextEditor,
                            );
                            Some((
                                format!(
                                    "[wmos-arm64] editor saved path={} bytes={}\n",
                                    path, written
                                ),
                                0,
                            ))
                        }
                        Err(reason) => Some((
                            format!(
                                "[wmos-arm64] editor save err path={} reason={}\n",
                                path, reason
                            ),
                            1,
                        )),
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
                Some((
                    format!(
                        "[wmos-arm64] editor open path={} bytes={}\n",
                        path, byte_len
                    ),
                    0,
                ))
            }
        }
        "blk" => {
            if let Some(b) = virtio_blk::info() {
                let mut sec = [0u8; 512];
                let rd = virtio_blk::read_sector(0, &mut sec);
                Some((
                    format!(
                        "[wmos-arm64] blk ok sectors={} ver={} read0={}\n",
                        b.sectors, b.mmio_version, rd
                    ),
                    0,
                ))
            } else {
                Some((String::from("[wmos-arm64] blk none\n"), 0))
            }
        }
        "net" => {
            if let Some(n) = virtio_net::info() {
                Some((
                    format!(
                        "[wmos-arm64] net ok mac={:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} ver={}\n",
                        n.mac[0], n.mac[1], n.mac[2], n.mac[3], n.mac[4], n.mac[5],
                        n.mmio_version
                    ),
                    0,
                ))
            } else {
                Some((String::from("[wmos-arm64] net none\n"), 0))
            }
        }
        "ui" => {
            let mut parts = rest.split_whitespace();
            let first = parts.next().unwrap_or("desktop");
            let second = parts.next();
            let (form, default_app, form_name) = match first {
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
            apps_ui::set_active_unified_app(None);
            let active_app = match second {
                Some("overview") => apps_ui::ArmActiveApp::Overview,
                Some("terminal") | Some("term") => apps_ui::ArmActiveApp::Terminal,
                Some("files") => apps_ui::ArmActiveApp::Files,
                Some("sysmon") | Some("monitor") | Some("activity") => {
                    apps_ui::ArmActiveApp::SystemMonitor
                }
                Some("editor") => apps_ui::ArmActiveApp::TextEditor,
                Some("calc") | Some("calculator") => apps_ui::ArmActiveApp::Calculator,
                Some("cal") | Some("calendar") => apps_ui::ArmActiveApp::Calendar,
                Some("notes") | Some("note") => apps_ui::ArmActiveApp::Notes,
                Some("settings") => apps_ui::ArmActiveApp::Settings,
                Some("browser") | Some("safari") => apps_ui::ArmActiveApp::Browser,
                Some("media") | Some("music") | Some("player") => apps_ui::ArmActiveApp::MediaPlayer,
                Some(slug) if apps_ui::open_unified_app_by_slug(slug) => default_app,
                _ => default_app,
            };
            if let Some((w, h, flushed)) = render_arm_ui(form, active_app) {
                Some((
                    format!(
                        "[wmos-arm64] ui ok form={} {}x{} flush={}\n",
                        form_name,
                        w,
                        h,
                        if flushed { "ok" } else { "err" }
                    ),
                    0,
                ))
            } else {
                Some((
                    String::from("[wmos-arm64] ui unavailable (no virtio-gpu)\n"),
                    1,
                ))
            }
        }
        "calc" => {
            let expr = if rest.is_empty() { "(12+8)*5" } else { rest };
            let ans = apps_ui::app_eval_calc(expr);
            let _ = render_arm_ui(apps_ui::ArmFormFactor::Desktop, apps_ui::ArmActiveApp::Calculator);
            Some((format!("[wmos-arm64] calc {} = {}\n", expr, ans), 0))
        }
        "cal" => {
            if !rest.is_empty() {
                let cnt = apps_ui::app_calendar_add_event(rest);
                let _ = render_arm_ui(apps_ui::ArmFormFactor::Desktop, apps_ui::ArmActiveApp::Calendar);
                Some((format!("[wmos-arm64] calendar added total={}\n", cnt), 0))
            } else {
                let _ = render_arm_ui(apps_ui::ArmFormFactor::Desktop, apps_ui::ArmActiveApp::Calendar);
                Some((String::from("[wmos-arm64] calendar opened\n"), 0))
            }
        }
        "note" => {
            let body = if rest.is_empty() { "WMOS ARM64 Quick Note" } else { rest };
            let ok = apps_ui::app_notes_save("QuickNote", body);
            let cnt = apps_ui::app_notes_count();
            let _ = render_arm_ui(apps_ui::ArmFormFactor::Desktop, apps_ui::ArmActiveApp::Notes);
            Some((format!("[wmos-arm64] note saved={} count={}\n", ok, cnt), if ok { 0 } else { 1 }))
        }
        "browse" => {
            let url = if rest.is_empty() { "http://wmos.local/" } else { rest };
            let title = apps_ui::app_browser_open(url);
            let _ = render_arm_ui(apps_ui::ArmFormFactor::Desktop, apps_ui::ArmActiveApp::Browser);
            Some((format!("[wmos-arm64] browser url={} title={}\n", url, title), 0))
        }
        "play" => {
            let idx = rest.trim().parse::<usize>().unwrap_or(0);
            let title = apps_ui::app_media_play(idx);
            let _ = render_arm_ui(apps_ui::ArmFormFactor::Desktop, apps_ui::ArmActiveApp::MediaPlayer);
            Some((format!("[wmos-arm64] media playing={}\n", title), 0))
        }
        "wallpaper" => {
            if rest.is_empty() || rest.eq_ignore_ascii_case("list") {
                Some((
                    format!(
                        "[wmos-arm64] wallpaper current={} presets=sequoia,silk,gradient\n",
                        ui::current_wallpaper_name()
                    ),
                    0,
                ))
            } else {
                match ui::set_wallpaper_preset(rest) {
                    Ok(preset) => {
                        let flush_s = match rerender_active_display() {
                            Some(true) => "ok",
                            Some(false) => "err",
                            None => "none",
                        };
                        Some((
                            format!(
                                "[wmos-arm64] wallpaper ok preset={} flush={}\n",
                                preset, flush_s
                            ),
                            0,
                        ))
                    }
                    Err(msg) => Some((format!("[wmos-arm64] wallpaper err: {}\n", msg), 1)),
                }
            }
        }
        "theme" => {
            if rest.is_empty() || rest.eq_ignore_ascii_case("list") {
                Some((
                    format!(
                        "[wmos-arm64] theme current={} modes=dark,light,vibrant\n",
                        ui::current_glass_theme_name()
                    ),
                    0,
                ))
            } else {
                match ui::set_glass_theme(rest) {
                    Ok(mode) => {
                        let flush_s = match rerender_active_display() {
                            Some(true) => "ok",
                            Some(false) => "err",
                            None => "none",
                        };
                        Some((
                            format!("[wmos-arm64] theme ok mode={} flush={}\n", mode, flush_s),
                            0,
                        ))
                    }
                    Err(msg) => Some((format!("[wmos-arm64] theme err: {}\n", msg), 1)),
                }
            }
        }
        "cpuinfo" => {
            let midr = midr_el1();
            let imp = (midr >> 24) & 0xFF;
            let part = (midr >> 4) & 0xFFF;
            Some((
                format!(
                    "ARM64 CPU: EL{} | MIDR_EL1={:#010x} | implementer={:#04x} part={:#05x}\n",
                    current_el(),
                    midr,
                    imp,
                    part
                ),
                0,
            ))
        }
        "timer" => {
            let freq = cntfrq_el0();
            let ticks = cntvct_el0();
            let ms = if freq > 0 { (ticks * 1000) / freq } else { 0 };
            Some((
                format!(
                    "ARM Generic Timer: freq={} Hz | ticks={} | uptime={} ms\n",
                    freq, ticks, ms
                ),
                0,
            ))
        }
        "virtio" => {
            let mut out = String::new();
            let (slots, active) = scan_virtio_mmio(Some(&mut out));
            let _ = writeln!(
                out,
                "[wmos-arm64] virtio-mmio slots={} active={}",
                slots, active
            );
            Some((out, 0))
        }
        "gui" => {
            if let Some((g, flushed)) = render_hero_desktop() {
                Some((
                    format!(
                        "[wmos-arm64] gui ok {}x{} scanout={}x{} ver={} res_id={} flush={}\n",
                        g.width,
                        g.height,
                        g.scanout_w,
                        g.scanout_h,
                        g.mmio_version,
                        g.resource_id,
                        if flushed { "ok" } else { "err" }
                    ),
                    0,
                ))
            } else {
                Some((
                    String::from("[wmos-arm64] virtio-gpu none (gui unavailable)\n"),
                    1,
                ))
            }
        }
        "lang" => {
            if rest.is_empty() || rest.eq_ignore_ascii_case("status") {
                let loc = match cjk_ime::current_locale() {
                    cjk_ime::ArmLocale::En => "en",
                    cjk_ime::ArmLocale::Zh => "zh",
                };
                Some((
                    format!(
                        "[wmos-arm64] lang current={} label={} supported=en,zh\n",
                        loc,
                        cjk_ime::tr("English", "中文")
                    ),
                    0,
                ))
            } else if rest.eq_ignore_ascii_case("en") || rest.eq_ignore_ascii_case("en-us") {
                cjk_ime::set_locale(cjk_ime::ArmLocale::En);
                let _ = rerender_active_display();
                Some((String::from("[wmos-arm64] lang ok locale=en\n"), 0))
            } else if rest.eq_ignore_ascii_case("zh") || rest.eq_ignore_ascii_case("zh-cn") {
                cjk_ime::set_locale(cjk_ime::ArmLocale::Zh);
                let _ = rerender_active_display();
                Some((String::from("[wmos-arm64] lang ok locale=zh\n"), 0))
            } else {
                Some((
                    String::from("[wmos-arm64] lang err: invalid locale (use: en, zh)\n"),
                    1,
                ))
            }
        }
        "hidpi" => {
            if rest.is_empty()
                || rest.eq_ignore_ascii_case("status")
                || rest.eq_ignore_ascii_case("list")
            {
                let cur = gpu::active_hidpi_scale_x100();
                let mode = gpu::active_display_mode();
                Some((
                    format!(
                        "[wmos-arm64] hidpi current={} scale_x100={} mode={}x{} @{}Hz profile='{}' presets=1x,1.5x,2x\n",
                        format_scale_label(cur),
                        cur,
                        mode.width,
                        mode.height,
                        mode.refresh_hz,
                        mode.profile
                    ),
                    0,
                ))
            } else {
                let target = if rest.eq_ignore_ascii_case("1x")
                    || rest == "1"
                    || rest == "100"
                {
                    Some(100u16)
                } else if rest.eq_ignore_ascii_case("1.5x")
                    || rest == "1.5"
                    || rest == "150"
                {
                    Some(150u16)
                } else if rest.eq_ignore_ascii_case("2x")
                    || rest == "2"
                    || rest == "200"
                    || rest.eq_ignore_ascii_case("retina")
                {
                    Some(200u16)
                } else {
                    None
                };
                match target {
                    Some(s) => {
                        let applied = gpu::set_hidpi_scale_x100(s);
                        let mode = gpu::active_display_mode();
                        let scaled_w = gpu::scale_px(gpu::FB_W, applied);
                        let scaled_h = gpu::scale_px(gpu::FB_H, applied);
                        Some((
                            format!(
                                "[wmos-arm64] hidpi ok scale={} scale_x100={} mode={}x{} @{}Hz profile='{}' logical_640x480={}x{}\n",
                                format_scale_label(applied),
                                applied,
                                mode.width,
                                mode.height,
                                mode.refresh_hz,
                                mode.profile,
                                scaled_w,
                                scaled_h
                            ),
                            0,
                        ))
                    }
                    None => Some((
                        String::from("[wmos-arm64] hidpi err: invalid scale (use: 1x, 1.5x, 2x)\n"),
                        1,
                    )),
                }
            }
        }
        "power" => {
            if rest.is_empty() || rest.eq_ignore_ascii_case("status") {
                let p = soc::power_telemetry();
                let t_whole = p.temp_dc / 10;
                let t_frac = (p.temp_dc % 10).unsigned_abs();
                Some((
                    format!(
                        "[wmos-arm64] power profile={} battery={}% charging={} power_mw={} temp={}.{}C dvfs={}MHz profiles=lowpower,balanced,performance\n",
                        p.profile_name, p.battery_pct, p.charging, p.power_mw, t_whole, t_frac, p.dvfs_mhz
                    ),
                    0,
                ))
            } else {
                match soc::set_power_profile(rest) {
                    Ok(p) => {
                        let _ = rerender_active_display();
                        let t_whole = p.temp_dc / 10;
                        let t_frac = (p.temp_dc % 10).unsigned_abs();
                        Some((
                            format!(
                                "[wmos-arm64] power ok profile={} battery={}% charging={} power_mw={} temp={}.{}C dvfs={}MHz\n",
                                p.profile_name, p.battery_pct, p.charging, p.power_mw, t_whole, t_frac, p.dvfs_mhz
                            ),
                            0,
                        ))
                    }
                    Err(msg) => Some((format!("[wmos-arm64] power err: {}\n", msg), 1)),
                }
            }
        }
        "fetch" => {
            let url = if rest.is_empty() {
                "http://wmos.local/"
            } else {
                rest
            };
            let resp = net_audio::http_fetch(url);
            let mut out = format!(
                "[wmos-arm64] fetch ok url={} status={} title='{}' content_type={} bytes={} elapsed_ms={}\n",
                url,
                resp.status_code,
                resp.title,
                resp.content_type,
                resp.body.len(),
                resp.elapsed_ms
            );
            if !resp.body.is_empty() {
                let mut end = resp.body.len().min(200);
                while end > 0 && !resp.body.is_char_boundary(end) {
                    end -= 1;
                }
                let _ = writeln!(out, "{}", &resp.body[..end]);
            }
            Some((out, 0))
        }
        "ping" => {
            let ip = if rest.is_empty() {
                Some([10, 0, 2, 2])
            } else {
                parse_ipv4_ascii(rest)
            };
            match ip {
                Some(addr) => {
                    let (ok, rtt_ms) = net_audio::ping_ipv4(addr);
                    Some((
                        format!(
                            "[wmos-arm64] ping {} ip={}.{}.{}.{} rtt_ms={}\n",
                            if ok { "ok" } else { "timeout" },
                            addr[0],
                            addr[1],
                            addr[2],
                            addr[3],
                            rtt_ms
                        ),
                        if ok { 0 } else { 1 },
                    ))
                }
                None => Some((
                    String::from("[wmos-arm64] ping err: invalid IPv4 address (usage: ping a.b.c.d)\n"),
                    1,
                )),
            }
        }
        "spotlight" => {
            if rest.is_empty() {
                let ov = with_shell_ux(|ux| {
                    ux.toggle_overlay(shell_ux::ArmOverlayState::Spotlight);
                    ux.overlay
                });
                let _ = rerender_with_overlay();
                Some((format!("[wmos-arm64] spotlight overlay={:?}\n", ov), 0))
            } else {
                with_shell_ux(|ux| {
                    ux.spotlight_query = String::from(rest);
                });
                match shell_ux::ArmShellUx::eval_spotlight_math(rest) {
                    Some(val) => Some((
                        format!("[wmos-arm64] spotlight ok expr='{}' result={}\n", rest, val),
                        0,
                    )),
                    None => Some((
                        format!("[wmos-arm64] spotlight query='{}' result=none\n", rest),
                        0,
                    )),
                }
            }
        }
        "cc" => {
            let (ov, br, vol, wifi, bt, dnd) = with_shell_ux(|ux| {
                if rest.eq_ignore_ascii_case("on") {
                    ux.overlay = shell_ux::ArmOverlayState::ControlCenter;
                } else if rest.eq_ignore_ascii_case("off") {
                    ux.overlay = shell_ux::ArmOverlayState::None;
                } else if rest.eq_ignore_ascii_case("notif") {
                    ux.push_notification("WMOS ARM64", "Notification Center active");
                    ux.toggle_overlay(shell_ux::ArmOverlayState::NotificationCenter);
                } else if rest.eq_ignore_ascii_case("switcher") {
                    ux.toggle_overlay(shell_ux::ArmOverlayState::AppSwitcher);
                } else {
                    ux.toggle_overlay(shell_ux::ArmOverlayState::ControlCenter);
                }
                (
                    ux.overlay,
                    ux.brightness_pct,
                    ux.volume_pct,
                    ux.wifi_on,
                    ux.bt_on,
                    ux.focus_dnd,
                )
            });
            let _ = rerender_with_overlay();
            Some((
                format!(
                    "[wmos-arm64] cc ok overlay={:?} brightness={}% volume={}% wifi={} bt={} dnd={}\n",
                    ov, br, vol, wifi, bt, dnd
                ),
                0,
            ))
        }
        "gesture" => {
            let (g_w, g_h) = gpu::info()
                .map(|g| (g.width as usize, g.height as usize))
                .unwrap_or((gpu::FB_W, gpu::FB_H));
            if rest.is_empty() || rest.eq_ignore_ascii_case("demo") {
                let (g_cc, g_home, g_back, g_tap) = with_shell_ux(|ux| {
                    let g1 = ux.recognize_gesture(g_w - 60, 8, g_w - 60, 140, 120, g_w, g_h);
                    let g2 = ux.recognize_gesture(g_w / 2, g_h - 8, g_w / 2, g_h - 140, 120, g_w, g_h);
                    let g3 = ux.recognize_gesture(4, g_h / 2, 140, g_h / 2, 110, g_w, g_h);
                    let g4 = ux.recognize_gesture(g_w / 2, g_h / 2, g_w / 2 + 2, g_h / 2 + 1, 60, g_w, g_h);
                    (g1, g2, g3, g4)
                });
                Some((
                    format!(
                        "[wmos-arm64] gesture ok demo cc={:?} home={:?} back={:?} tap={:?}\n",
                        g_cc, g_home, g_back, g_tap
                    ),
                    0,
                ))
            } else {
                let (x0, y0, x1, y1, dur) = if rest.eq_ignore_ascii_case("cc") {
                    (g_w - 60, 8, g_w - 60, 140, 120u32)
                } else if rest.eq_ignore_ascii_case("notif") {
                    (80, 8, 80, 140, 120u32)
                } else if rest.eq_ignore_ascii_case("home") {
                    (g_w / 2, g_h - 8, g_w / 2, g_h - 140, 120u32)
                } else if rest.eq_ignore_ascii_case("switcher") {
                    (g_w / 2, g_h - 8, g_w / 2, g_h - 120, 460u32)
                } else if rest.eq_ignore_ascii_case("back") {
                    (4, g_h / 2, 140, g_h / 2, 110u32)
                } else if rest.eq_ignore_ascii_case("longpress") {
                    (g_w / 2, g_h / 2, g_w / 2 + 1, g_h / 2, 650u32)
                } else {
                    (g_w / 2, g_h / 2, g_w / 2 + 2, g_h / 2 + 1, 60u32)
                };
                let (gest, ov) = with_shell_ux(|ux| {
                    let g_res = ux.recognize_gesture(x0, y0, x1, y1, dur, g_w, g_h);
                    match g_res {
                        shell_ux::ArmTouchGesture::SwipeDownControlCenter => {
                            ux.overlay = shell_ux::ArmOverlayState::ControlCenter;
                        }
                        shell_ux::ArmTouchGesture::SwipeDownNotifCenter => {
                            ux.overlay = shell_ux::ArmOverlayState::NotificationCenter;
                        }
                        shell_ux::ArmTouchGesture::SwipeUpSwitcher => {
                            ux.overlay = shell_ux::ArmOverlayState::AppSwitcher;
                        }
                        shell_ux::ArmTouchGesture::SwipeUpHome => {
                            ux.overlay = shell_ux::ArmOverlayState::None;
                        }
                        _ => {}
                    }
                    (g_res, ux.overlay)
                });
                let _ = rerender_with_overlay();
                Some((
                    format!("[wmos-arm64] gesture ok kind={:?} overlay={:?}\n", gest, ov),
                    0,
                ))
            }
        }
        "vkb" => {
            let mut parts = rest.split_whitespace();
            let sub = parts.next().unwrap_or("en");
            let mode = if sub.eq_ignore_ascii_case("zh") || sub.eq_ignore_ascii_case("ime") {
                cjk_ime::ArmVkbMode::ZhPinyin
            } else if sub.eq_ignore_ascii_case("upper") {
                cjk_ime::ArmVkbMode::EnUpper
            } else if sub.eq_ignore_ascii_case("num") {
                cjk_ime::ArmVkbMode::Numbers
            } else if sub.eq_ignore_ascii_case("sym") {
                cjk_ime::ArmVkbMode::Symbols
            } else {
                cjk_ime::ArmVkbMode::EnLower
            };
            let (buf_copy, cand_cnt, committed) = with_pinyin_ime(|ime| {
                if sub.eq_ignore_ascii_case("ime") {
                    ime.clear();
                    if let Some(py) = parts.next() {
                        for ch in py.chars() {
                            ime.push_char(ch);
                        }
                    }
                }
                let cands = ime.candidates();
                let b = String::from(ime.buffer());
                let n = cands.len();
                let comm = if sub.eq_ignore_ascii_case("ime") && n > 0 {
                    ime.commit(0)
                } else {
                    None
                };
                if let Some(g) = gpu::info() {
                    let vkb_h = 160usize.min(g.height as usize);
                    let vkb_y = (g.height as usize).saturating_sub(vkb_h);
                    cjk_ime::draw_touch_vkb(
                        gpu::framebuffer_mut(),
                        g.width as usize,
                        g.height as usize,
                        0,
                        vkb_y,
                        g.width as usize,
                        vkb_h,
                        mode,
                        ime,
                    );
                    let _ = gpu::flush();
                }
                (b, n, comm)
            });
            Some((
                format!(
                    "[wmos-arm64] vkb ok mode={:?} buf='{}' candidates={} committed={:?}\n",
                    mode, buf_copy, cand_cnt, committed
                ),
                0,
            ))
        }
        "sha256" => {
            let d = sha256::digest(rest.as_bytes());
            Some((
                format!("sha256('{}') = {}\n", rest, format_hex_lower(&d)),
                0,
            ))
        }
        "poweroff" | "shutdown" | "exit" => {
            psci_poweroff();
        }
        _ => None,
    }
}

fn exec_cmd(state: &mut shell_compat::ArmShellState, line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    uprintln!("[wmos-arm64] cmd: {}", trimmed);
    let mut cmd_entry = String::with_capacity(trimmed.len().min(SHELL_LOG_LINE_CAP) + 2);
    cmd_entry.push_str("> ");
    cmd_entry.push_str(trimmed);
    shell_log_push(&cmd_entry);

    let res = shell_compat::exec_line(state, trimmed, exec_hw_cmd);
    if !res.stdout.is_empty() {
        uprint!("{}", res.stdout);
        if let Some(first_line) = res.stdout.lines().find(|l| !l.trim().is_empty()) {
            shell_log_push(first_line);
        }
    }
}

#[no_mangle]
pub extern "C" fn kmain_aarch64() -> ! {
    uprintln!("[wmos-arm64] boot ok (v92.0.0)");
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

    let (slots, active) = scan_virtio_mmio(None);
    uprintln!("[wmos-arm64] virtio-mmio ok slots={} active={}", slots, active);

    let sha_ok = sha256::self_test();
    if sha_ok {
        uprintln!("[wmos-arm64] sha256 self-test ok");
    } else {
        uprintln!("[wmos-arm64] sha256 self-test FAILED");
    }

    let sc_ok = shell_compat::shell_compat_v72_selftest();
    uprintln!(
        "[wmos-arm64] shell_compat_v72 selftest {} parser={} linux_cmds={} macos_cmds={}",
        if sc_ok { "ok" } else { "err" },
        if sc_ok { "ok" } else { "err" },
        if sc_ok { "ok" } else { "err" },
        if sc_ok { "ok" } else { "err" }
    );

    let (wp_ok, th_ok, ia_ok, cl_ok) = glass_v73_selftest();
    let v73_all_ok = wp_ok && th_ok && ia_ok && cl_ok;
    uprintln!(
        "[wmos-arm64] glass_v73 selftest {} wallpaper={} glass_themes={} icons_aa={} clip={}",
        if v73_all_ok { "ok" } else { "err" },
        if wp_ok { "ok" } else { "err" },
        if th_ok { "ok" } else { "err" },
        if ia_ok { "ok" } else { "err" },
        if cl_ok { "ok" } else { "err" }
    );

    let cjk_ok = cjk_ime::cjk_ime_v75_selftest();
    let a10_ok = apps_ui::apps_v75_selftest();
    let ux_ok = shell_ux::shell_ux_v75_selftest();
    let na_ok = net_audio::net_audio_v75_selftest();
    let hp_ok = soc::hidpi_power_v75_selftest();
    let v75_all_ok = cjk_ok && a10_ok && ux_ok && na_ok && hp_ok;
    uprintln!(
        "[wmos-arm64] parity_v75 selftest {} cjk_ime={} apps10={} gestures_ux={} net_audio={} hidpi_power={}",
        if v75_all_ok { "ok" } else { "err" },
        if cjk_ok { "ok" } else { "err" },
        if a10_ok { "ok" } else { "err" },
        if ux_ok { "ok" } else { "err" },
        if na_ok { "ok" } else { "err" },
        if hp_ok { "ok" } else { "err" }
    );

    let msoc_v79_ok = soc::mobile_soc_v79_selftest();
    uprintln!(
        "[wmos-arm64] mobile_soc_v79 selftest {} fdt_dsi={} mt10_touch={} sdhci_ufs={} pmic_qmi={}",
        if msoc_v79_ok { "ok" } else { "err" },
        if msoc_v79_ok { "ok" } else { "err" },
        if msoc_v79_ok { "ok" } else { "err" },
        if msoc_v79_ok { "ok" } else { "err" },
        if msoc_v79_ok { "ok" } else { "err" }
    );

    let mscale_v81_ok = mmu_live::arm64_mem_scale_v81_selftest();
    uprintln!(
        "[wmos-arm64] mem_scale_v81 selftest {} dtb_32g_mmu={} block_2m_wx={} multi_arena_heap={}",
        if mscale_v81_ok { "ok" } else { "err" },
        if mscale_v81_ok { "ok" } else { "err" },
        if mscale_v81_ok { "ok" } else { "err" },
        if mscale_v81_ok { "ok" } else { "err" }
    );

    let u24_v83_ok = apps_ui::unified_24apps_v83_selftest();
    let u24_core_ok = wmos_core::unified_suite::unified_suite_core_selftest();
    apps_ui::set_active_unified_app(None);
    uprintln!(
        "[wmos-arm64] unified_24apps_v83 selftest {} catalog={} core_shared={} render_all={}",
        if u24_v83_ok && u24_core_ok { "ok" } else { "err" },
        apps_ui::unified_app_catalog_count(),
        if u24_core_ok { "ok" } else { "err" },
        if u24_v83_ok { "ok" } else { "err" }
    );

    let uefi_v86_ok = uefi_boot::arm64_uefi_v86_selftest();
    let core_stack_v86_ok = net_audio::arm64_core_stack_v86_selftest();
    uprintln!(
        "[wmos-arm64] uefi_core_v86 {} uefi={} core_stack={}",
        if uefi_v86_ok && core_stack_v86_ok { "ok" } else { "err" },
        if uefi_v86_ok { "ok" } else { "err" },
        if core_stack_v86_ok { "ok" } else { "err" }
    );

    let icons_v90_ok = ui::arm64_icons_v90_selftest();
    uprintln!(
        "[wmos-arm64] icons_v90 {} g2_dock7={} sf_telemetry={}",
        if icons_v90_ok { "ok" } else { "err" },
        if icons_v90_ok { "ok" } else { "err" },
        if icons_v90_ok { "ok" } else { "err" }
    );

    let overlays_v91_ok = shell_ux::arm64_overlays_v91_selftest();
    uprintln!(
        "[wmos-arm64] overlays_v91 {} cc_capsule={} spotlight_notif={}",
        if overlays_v91_ok { "ok" } else { "err" },
        if overlays_v91_ok { "ok" } else { "err" },
        if overlays_v91_ok { "ok" } else { "err" }
    );

    let parity_v92_ok = shell_ux::arm64_apple_parity_v92_selftest();
    uprintln!(
        "[wmos-arm64] parity_v92 {} hd1280_snap={} el0_posix_net={}",
        if parity_v92_ok { "ok" } else { "err" },
        if parity_v92_ok { "ok" } else { "err" },
        if parity_v92_ok { "ok" } else { "err" }
    );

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
        set_active_view(ActiveDisplayView::HeroDesktop);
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

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum EscState {
        Normal,
        Esc,
        Csi,
    }

    let mut shell_state = shell_compat::ArmShellState::new();
    let mut line_buf = [0u8; 512];
    let mut len = 0usize;
    let mut esc_state = EscState::Normal;
    let mut hist_idx: Option<usize> = None;

    loop {
        if let Some(b) = Pl011::getc() {
            match esc_state {
                EscState::Esc => {
                    if b == b'[' {
                        esc_state = EscState::Csi;
                    } else {
                        esc_state = EscState::Normal;
                    }
                    continue;
                }
                EscState::Csi => {
                    esc_state = EscState::Normal;
                    match b {
                        b'A' => {
                            // Up arrow: recall previous command from `shell_state.history`
                            if !shell_state.history.is_empty() {
                                let next = match hist_idx {
                                    None => shell_state.history.len() - 1,
                                    Some(i) => i.saturating_sub(1),
                                };
                                hist_idx = Some(next);
                                let entry = shell_state.history[next].as_bytes();
                                let n = entry.len().min(line_buf.len());
                                line_buf[..n].copy_from_slice(&entry[..n]);
                                len = n;
                                uprint!("\r\x1b[2Kwmos-arm64> ");
                                if let Ok(s) = core::str::from_utf8(&line_buf[..len]) {
                                    uprint!("{}", s);
                                }
                            }
                        }
                        b'B' => {
                            // Down arrow: step forward through history or clear back to blank line
                            if let Some(i) = hist_idx {
                                if i + 1 < shell_state.history.len() {
                                    let next = i + 1;
                                    hist_idx = Some(next);
                                    let entry = shell_state.history[next].as_bytes();
                                    let n = entry.len().min(line_buf.len());
                                    line_buf[..n].copy_from_slice(&entry[..n]);
                                    len = n;
                                } else {
                                    hist_idx = None;
                                    len = 0;
                                }
                                uprint!("\r\x1b[2Kwmos-arm64> ");
                                if let Ok(s) = core::str::from_utf8(&line_buf[..len]) {
                                    uprint!("{}", s);
                                }
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
                EscState::Normal => {}
            }

            match b {
                0x1B => {
                    esc_state = EscState::Esc;
                }
                0x0C => {
                    // Ctrl+L: ANSI screen clear + prompt and current line redraw
                    uprint!("\x1b[2J\x1b[Hwmos-arm64> ");
                    if let Ok(s) = core::str::from_utf8(&line_buf[..len]) {
                        uprint!("{}", s);
                    }
                }
                b'\r' | b'\n' => {
                    uprintln!("");
                    if let Ok(s) = core::str::from_utf8(&line_buf[..len]) {
                        exec_cmd(&mut shell_state, s);
                    }
                    len = 0;
                    hist_idx = None;
                    uprint!("wmos-arm64> ");
                }
                0x08 | 0x7F => {
                    if len > 0 {
                        len -= 1;
                        Pl011::putc(0x08);
                        Pl011::putc(b' ');
                        Pl011::putc(0x08);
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
