//! WMOS v45.0.0 Native ARM64 (`aarch64-unknown-none`) Bare-Metal Microkernel Port.
//!
//! Targets QEMU `virt` (`-M virt -cpu cortex-a72`), Android 13–15 AVF/pKVM virtual machines,
//! and ARM64 SBCs/Apple Silicon guests with real PL011 UART I/O, ARM64 system register
//! introspection (`CurrentEL`/`MIDR_EL1`/`CNTFRQ_EL0`/`CNTVCT_EL0`), VirtIO-MMIO bus discovery,
//! pure-Rust SHA-256 crypto self-test, interactive `wsh` shell, and real ARM PSCI `SYSTEM_OFF`.

#![no_std]
#![no_main]

mod gpu;
mod sha256;
mod ui;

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
            uprintln!("WMOS ARM64 Shell commands: help | uname | cpuinfo | timer | virtio | gui | sha256 <text> | poweroff");
        }
        "uname" => {
            uprintln!("WMOS aarch64 v45.0.0 Native ARM64-EL{} (AVF/pKVM + QEMU virt)", current_el());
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
                let telemetry = ui::DesktopTelemetry {
                    el: current_el(),
                    midr: midr_el1(),
                    timer_mhz: cntfrq_el0() / 1_000_000,
                    virtio_active: active,
                    gpu_res: (g.width, g.height),
                    gpu_ver: g.mmio_version,
                    sha256_ok: sha256::self_test(),
                };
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
    uprintln!("[wmos-arm64] boot ok (v45.0.0)");
    let el = current_el();
    let midr = midr_el1();
    let part = (midr >> 4) & 0xFFF;
    uprintln!("[wmos-arm64] el={} midr={:#010x} part={:#05x}", el, midr, part);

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
        let telemetry = ui::DesktopTelemetry {
            el,
            midr,
            timer_mhz: freq / 1_000_000,
            virtio_active: active,
            gpu_res: (g.width, g.height),
            gpu_ver: g.mmio_version,
            sha256_ok: sha_ok,
        };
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

    let mut line_buf = [0u8; 128];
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
