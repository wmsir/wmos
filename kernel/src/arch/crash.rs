//! Kernel Panic Crash Minidump (`WMOSDUMP1`) & 16 KiB Black-Box Telemetry (`arch/crash.rs`).
//!
//! Captures CPU registers (`RIP`, `RSP`, `RBP`, `CR2`, `CR3`, `RFLAGS`), frame-pointer stack
//! unwind frames, RTC wall-clock timestamp, uptime ticks, and the last 4 KiB of the lock-free
//! serial black-box ring buffer into `/disk/crash/last.dmp` for post-mortem diagnostics.

use alloc::format;
use alloc::string::String;
use core::arch::asm;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{pit, rtc, serial};
use crate::fs;
use crate::serial_println;

pub const CRASH_DUMP_PATH: &str = "disk/crash/last.dmp";
static DUMP_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static PREV_DUMP_FOUND: AtomicBool = AtomicBool::new(false);

#[derive(Clone)]
pub struct CrashStatus {
    pub has_dump: bool,
    pub bytes: usize,
    pub previous_on_boot: bool,
    pub ring_bytes: usize,
}

/// Checks at boot whether a crash minidump from a prior panic exists on `/disk/crash/last.dmp`.
pub fn check_previous_crash() {
    if let Some(raw) = fs::read(CRASH_DUMP_PATH) {
        if raw.starts_with(b"WMOSDUMP1") {
            PREV_DUMP_FOUND.store(true, Ordering::Release);
            serial_println!(
                "[wmos] crash previous dump found path=/disk/crash/last.dmp bytes={}",
                raw.len()
            );
            return;
        }
    }
    PREV_DUMP_FOUND.store(false, Ordering::Release);
    serial_println!("[wmos] crash clean boot");
}

pub fn status() -> CrashStatus {
    let bytes = fs::read(CRASH_DUMP_PATH)
        .or_else(|| fs::read("crash_last.dmp"))
        .map_or(0, |v| v.len());
    let mut probe = [0u8; 4096];
    let ring_bytes = serial::snapshot_ring(&mut probe);
    CrashStatus {
        has_dump: bytes > 0,
        bytes,
        previous_on_boot: PREV_DUMP_FOUND.load(Ordering::Acquire),
        ring_bytes,
    }
}

/// Captures live register state, walks up to 8 frame-pointer stack frames, and persists `/disk/crash/last.dmp`.
pub fn write_minidump(reason: &str, rip_hint: Option<u64>, cr2_hint: Option<u64>) -> Result<usize, &'static str> {
    if DUMP_IN_PROGRESS
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return Err("Crash dump already in progress");
    }

    let (rsp, rbp, cr2_reg, cr3_reg, rflags, rip_now): (u64, u64, u64, u64, u64, u64);
    unsafe {
        asm!(
            "mov {rsp_out}, rsp",
            "mov {rbp_out}, rbp",
            "mov {cr2_out}, cr2",
            "mov {cr3_out}, cr3",
            "pushfq",
            "pop {rf_out}",
            "lea {rip_out}, [rip + 0]",
            rsp_out = out(reg) rsp,
            rbp_out = out(reg) rbp,
            cr2_out = out(reg) cr2_reg,
            cr3_out = out(reg) cr3_reg,
            rf_out = out(reg) rflags,
            rip_out = out(reg) rip_now,
            options(nomem)
        );
    }

    let rip = rip_hint.unwrap_or(rip_now);
    let cr2 = cr2_hint.unwrap_or(cr2_reg);
    let now = rtc::read();
    let ticks = pit::ticks();

    let mut frames = [0u64; 8];
    let mut frame_cnt = 0usize;
    let mut cur_rbp = rbp;
    for _ in 0..8 {
        if cur_rbp < 0xFFFF_8000_0000_0000 || (cur_rbp & 7) != 0 {
            break;
        }
        let next_rbp = unsafe { *(cur_rbp as *const u64) };
        let ret_ip = unsafe { *((cur_rbp + 8) as *const u64) };
        if ret_ip == 0 {
            break;
        }
        frames[frame_cnt] = ret_ip;
        frame_cnt += 1;
        if next_rbp <= cur_rbp || next_rbp.saturating_sub(cur_rbp) > 1024 * 1024 {
            break;
        }
        cur_rbp = next_rbp;
    }

    let mut report = format!(
        "WMOSDUMP1\n\
         version=70.0.0\n\
         timestamp={:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z\n\
         uptime_ticks={}\n\
         reason={}\n\
         rip={:#018x}\n\
         rsp={:#018x}\n\
         rbp={:#018x}\n\
         cr2={:#018x}\n\
         cr3={:#018x}\n\
         rflags={:#018x}\n\
         frames={}\n",
        now.year,
        now.month,
        now.day,
        now.hour,
        now.minute,
        now.second,
        ticks,
        reason,
        rip,
        rsp,
        rbp,
        cr2,
        cr3_reg,
        rflags,
        frame_cnt
    );
    for (idx, &addr) in frames[..frame_cnt].iter().enumerate() {
        report.push_str(&format!("frame[{}]={:#018x}\n", idx, addr));
    }
    report.push_str("--- BLACKBOX_SERIAL_TAIL (4 KiB) ---\n");
    report.push_str(&serial::tail_string(4096));
    report.push_str("\n--- END_WMOSDUMP1 ---\n");

    let res = if fs::is_disk_mounted() && !fs::is_disk_readonly() {
        let _ = fs::mkdir("disk/crash");
        fs::write(CRASH_DUMP_PATH, report.as_bytes())
    } else {
        fs::write("crash_last.dmp", report.as_bytes())
    };
    DUMP_IN_PROGRESS.store(false, Ordering::Release);

    match res {
        Ok(n) => {
            serial_println!(
                "[wmos] crash minidump saved path=/disk/crash/last.dmp bytes={} frames={}",
                n,
                frame_cnt
            );
            Ok(n)
        }
        Err(e) => Err(e),
    }
}

/// Reads the persisted crash minidump text if present.
pub fn read_dump() -> Option<String> {
    fs::read_to_string(CRASH_DUMP_PATH).or_else(|| fs::read_to_string("crash_last.dmp"))
}

/// Clears any persisted crash minidump.
pub fn clear_dump() -> bool {
    let a = fs::remove(CRASH_DUMP_PATH).is_ok();
    let b = fs::remove("crash_last.dmp").is_ok();
    if a || b {
        PREV_DUMP_FOUND.store(false, Ordering::Release);
        serial_println!("[wmos] crash dump cleared");
        true
    } else {
        false
    }
}

/// Pure parser converting a `WMOSDUMP1` text block into a concise 1-line summary.
pub fn parse_human_summary(raw: &str) -> Option<String> {
    let mut lines = raw.lines();
    let header = lines.next()?.trim();
    if header != "WMOSDUMP1" {
        return None;
    }

    let mut version: Option<&str> = None;
    let mut reason: Option<&str> = None;
    let mut rip: Option<&str> = None;
    let mut cr2: Option<&str> = None;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.starts_with("--- ") {
            break;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let val = v.trim();
            if val.is_empty() {
                continue;
            }
            match k.trim() {
                "version" => version = Some(val),
                "reason" => reason = Some(val),
                "rip" => rip = Some(val),
                "cr2" => cr2 = Some(val),
                _ => {}
            }
        }
    }

    let r = reason?;
    let v = version?;
    let rip_s = rip?;
    let cr2_s = cr2?;
    Some(format!(
        "Crash: reason={} ver={} rip={} cr2={}",
        r, v, rip_s, cr2_s
    ))
}

/// Parses the persisted `WMOSDUMP1` crash minidump (`read_dump()`) into a concise 1-line summary
/// suitable for Settings UI and Shell `crash summary`.
pub fn human_summary() -> Option<String> {
    let raw = read_dump()?;
    parse_human_summary(&raw)
}

/// Self-test verifying `WMOSDUMP1` human-summary parsing and rejection of missing/corrupt input.
#[allow(dead_code)]
pub fn crash_ux_selftest() -> bool {
    let valid_dump = "\
WMOSDUMP1\n\
version=70.0.0\n\
timestamp=2026-12-23T12:00:00Z\n\
uptime_ticks=4200\n\
reason=page_fault\n\
rip=0xffffffff80102030\n\
rsp=0xffff800001000000\n\
rbp=0xffff800001000020\n\
cr2=0x00000000deadbeef\n\
cr3=0x0000000000100000\n\
rflags=0x0000000000000246\n\
frames=1\n\
frame[0]=0xffffffff80101000\n\
--- BLACKBOX_SERIAL_TAIL (4 KiB) ---\n\
reason=injected_tail_should_be_ignored\n\
--- END_WMOSDUMP1 ---\n";

    let expected = "Crash: reason=page_fault ver=70.0.0 rip=0xffffffff80102030 cr2=0x00000000deadbeef";
    let parsed_ok = parse_human_summary(valid_dump).as_deref() == Some(expected);

    let corrupt_cases = [
        "",
        "NOTADUMP\nversion=70.0.0\nreason=oops\nrip=0x1\ncr2=0x0\n",
        "WMOSDUMP1\nversion=70.0.0\nreason=truncated_no_regs\n",
        "WMOSDUMP1\nversion=\nreason=empty_ver\nrip=0x1\ncr2=0x0\n",
    ];
    let corrupt_rejected = corrupt_cases
        .iter()
        .all(|bad| parse_human_summary(bad).is_none());

    if parsed_ok && corrupt_rejected {
        serial_println!("[wmos] crash_ux selftest ok parse=ok corrupt_reject=ok");
        true
    } else {
        serial_println!("[wmos] crash_ux selftest FAILED");
        false
    }
}
