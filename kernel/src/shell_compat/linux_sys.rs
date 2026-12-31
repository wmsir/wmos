//! Linux system, hardware, calendar/time, process, systemd/sysctl, networking (`ip`/`ss`/`dig`/`wget`/`nc`),
//! and multi-distro package manager (`pacman`/`dnf`/`yum`/`apk`) compatibility suite.
//!
//! Pure `#![no_std]` (`alloc`), 100% Stable Rust, zero floating-point arithmetic.

#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::arch::cpu;
use crate::arch::pit;
use crate::arch::rtc::{self, RtcDateTime};
use crate::arch::serial;
use crate::arch::smp;
use crate::arch::sync::{LOCK_LEVEL_SUBSYSTEM, TicketSpinLock};
use crate::auth;
use crate::boot_info::{BootSummary, FramebufferInfo};
use crate::drivers::block::{self, BlockBus};
use crate::drivers::nic::{self, NicKind};
use crate::drivers::wifi;
use crate::fs;
use crate::gfx::color::{self, Color, Theme};
use crate::gfx::plugin::UiPluginId;
use crate::mem::{heap, pmm, swap};
use crate::net::{self, httpd, ipv6, tcp, tls};
use crate::pkg::{self, store_live};
use crate::prefs;
use crate::serial_println;
use crate::shell::ShellAction;
use crate::task::launchd::{RestartPolicy, ServiceState, ServiceSupervisor, ServiceUnitSpec};
use crate::task::{self, TaskState};
use crate::user::proc::{self, ProcState};

use super::{format_human_size, CompatResult, ShellContext, ShellOut};

const KERNEL_NAME: &str = "WMOS";
const KERNEL_RELEASE: &str = "91.0.0";
const KERNEL_VERSION: &str = "WMOS-Kernel-x86_64";
const KERNEL_MACHINE: &str = "x86_64";
const KERNEL_OS: &str = "GNU/macOS-compat";
const DISTRO_CODENAME: &str = "Sequoia";
const PAGE_SIZE_BYTES: u64 = 4096;

static DMESG_CLEAR_MARK: AtomicUsize = AtomicUsize::new(0);

// ============================================================================
// Result & Formatting Helpers
// ============================================================================

fn ok_one(text: String, col: Color) -> CompatResult {
    CompatResult {
        lines: vec![(text, col)],
        exit_code: 0,
        action: ShellAction::None,
    }
}

fn err_one(msg: impl Into<String>) -> CompatResult {
    CompatResult {
        lines: vec![(msg.into(), color::DOT_RED)],
        exit_code: 1,
        action: ShellAction::None,
    }
}

fn err_code(msg: impl Into<String>, code: i32) -> CompatResult {
    CompatResult {
        lines: vec![(msg.into(), color::DOT_RED)],
        exit_code: code,
        action: ShellAction::None,
    }
}

fn format_ip4(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

fn netmask_to_prefix(mask: [u8; 4]) -> u32 {
    let bits = u32::from_be_bytes(mask);
    if bits == 0 {
        24
    } else {
        bits.count_ones()
    }
}

fn ipv4_network(ip: [u8; 4], mask: [u8; 4]) -> [u8; 4] {
    [
        ip[0] & mask[0],
        ip[1] & mask[1],
        ip[2] & mask[2],
        ip[3] & mask[3],
    ]
}

fn ipv4_broadcast(ip: [u8; 4], mask: [u8; 4]) -> [u8; 4] {
    [
        ip[0] | !mask[0],
        ip[1] | !mask[1],
        ip[2] | !mask[2],
        ip[3] | !mask[3],
    ]
}

fn cpuid_leaf(leaf: u32) -> (u32, u32, u32, u32) {
    let eax: u32;
    let ebx: u32;
    let ecx: u32;
    let edx: u32;
    unsafe {
        asm!(
            "push rbx",
            "cpuid",
            "mov {ebx_out:e}, ebx",
            "pop rbx",
            inout("eax") leaf => eax,
            inout("ecx") 0u32 => ecx,
            ebx_out = out(reg) ebx,
            lateout("edx") edx,
            options(nomem, preserves_flags)
        );
    }
    (eax, ebx, ecx, edx)
}

fn read_cpu_brand_string() -> String {
    let (max_ext, _, _, _) = cpuid_leaf(0x8000_0000);
    if max_ext < 0x8000_0004 {
        return String::from("x86_64 WMOS Virtual Processor");
    }
    let mut raw = [0u8; 48];
    for (i, leaf) in [0x8000_0002u32, 0x8000_0003, 0x8000_0004].iter().enumerate() {
        let (a, b, c, d) = cpuid_leaf(*leaf);
        let base = i * 16;
        raw[base..base + 4].copy_from_slice(&a.to_le_bytes());
        raw[base + 4..base + 8].copy_from_slice(&b.to_le_bytes());
        raw[base + 8..base + 12].copy_from_slice(&c.to_le_bytes());
        raw[base + 12..base + 16].copy_from_slice(&d.to_le_bytes());
    }
    let s = core::str::from_utf8(&raw)
        .unwrap_or("x86_64 WMOS Processor")
        .trim_matches(char::from(0))
        .trim();
    if s.is_empty() {
        String::from("x86_64 WMOS Processor")
    } else {
        let mut collapsed = String::new();
        let mut prev_sp = false;
        for ch in s.chars() {
            if ch == ' ' {
                if !prev_sp {
                    collapsed.push(' ');
                }
                prev_sp = true;
            } else {
                collapsed.push(ch);
                prev_sp = false;
            }
        }
        collapsed
    }
}

// ============================================================================
// Pure-Integer Gregorian Calendar & Timestamp Math
// ============================================================================

const fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: i64, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

/// Pure-integer Sakamoto weekday formula: returns `0` = Sunday .. `6` = Saturday.
const fn sakamoto_weekday(year: i64, month: u8, day: u8) -> u8 {
    const T: [i64; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if month < 3 { year - 1 } else { year };
    let m_idx = if month >= 1 && month <= 12 {
        (month - 1) as usize
    } else {
        0
    };
    let val = y + y / 4 - y / 100 + y / 400 + T[m_idx] + (day as i64);
    let rem = val % 7;
    if rem < 0 {
        (rem + 7) as u8
    } else {
        rem as u8
    }
}

/// Converts a Gregorian civil date/time to Unix epoch seconds (pure 64-bit integer math).
const fn civil_to_epoch(year: i64, month: u8, day: u8, hour: u8, min: u8, sec: u8) -> i64 {
    let m = if month < 1 {
        1
    } else if month > 12 {
        12
    } else {
        month
    } as i64;
    let d = if day < 1 {
        1
    } else if day > 31 {
        31
    } else {
        day
    } as i64;
    let y = year - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let doy = (153 * (if m > 2 { (m - 3) as u64 } else { (m + 9) as u64 }) + 2) / 5
        + (d as u64)
        - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    days * 86_400 + (hour as i64) * 3_600 + (min as i64) * 60 + (sec as i64)
}

#[derive(Clone, Copy)]
struct CivilDateTime {
    year: i64,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    weekday: u8, // 0=Sun..6=Sat
    day_of_year: u16,
    epoch: i64,
}

/// Converts Unix epoch seconds into a Gregorian civil date/time (Howard Hinnant algorithm).
fn epoch_to_civil(epoch: i64) -> CivilDateTime {
    let days = epoch.div_euclid(86_400);
    let rem = epoch.rem_euclid(86_400) as u64;
    let hour = (rem / 3_600) as u8;
    let minute = ((rem % 3_600) / 60) as u8;
    let second = (rem % 60) as u8;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy_mar = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy_mar + 2) / 153;
    let d = (doy_mar - (153 * mp + 2) / 5 + 1) as u8;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = y + if m <= 2 { 1 } else { 0 };
    let weekday = ((days + 4).rem_euclid(7)) as u8;

    let mut day_of_year: u16 = d as u16;
    let mut cm = 1u8;
    while cm < m {
        day_of_year += days_in_month(year, cm) as u16;
        cm += 1;
    }

    CivilDateTime {
        year,
        month: m,
        day: d,
        hour,
        minute,
        second,
        weekday,
        day_of_year,
        epoch,
    }
}

fn rtc_to_civil(dt: RtcDateTime) -> CivilDateTime {
    let ep = civil_to_epoch(
        dt.year as i64,
        dt.month,
        dt.day,
        dt.hour,
        dt.minute,
        dt.second,
    );
    epoch_to_civil(ep)
}

fn weekday_short(w: u8) -> &'static str {
    match w % 7 {
        0 => "Sun",
        1 => "Mon",
        2 => "Tue",
        3 => "Wed",
        4 => "Thu",
        5 => "Fri",
        _ => "Sat",
    }
}

fn weekday_long(w: u8) -> &'static str {
    match w % 7 {
        0 => "Sunday",
        1 => "Monday",
        2 => "Tuesday",
        3 => "Wednesday",
        4 => "Thursday",
        5 => "Friday",
        _ => "Saturday",
    }
}

fn month_short(m: u8) -> &'static str {
    match m {
        1 => "Jan",
        2 => "Feb",
        3 => "Mar",
        4 => "Apr",
        5 => "May",
        6 => "Jun",
        7 => "Jul",
        8 => "Aug",
        9 => "Sep",
        10 => "Oct",
        11 => "Nov",
        _ => "Dec",
    }
}

fn month_long(m: u8) -> &'static str {
    match m {
        1 => "January",
        2 => "February",
        3 => "March",
        4 => "April",
        5 => "May",
        6 => "June",
        7 => "July",
        8 => "August",
        9 => "September",
        10 => "October",
        11 => "November",
        _ => "December",
    }
}

fn parse_month_arg(s: &str) -> Option<u8> {
    if let Ok(n) = s.parse::<u8>() {
        if (1..=12).contains(&n) {
            return Some(n);
        }
        return None;
    }
    match s.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

// ============================================================================
// 1. Live Global Service Supervisor (`task::launchd::ServiceSupervisor`)
// ============================================================================

struct DaemonDef {
    name: &'static str,
    after: &'static [&'static str],
    requires: &'static [&'static str],
    socket_port: Option<u16>,
    restart: RestartPolicy,
    watchdog_ms: u64,
    max_restarts: u32,
    cgroup: &'static str,
    desc: &'static str,
}

const WMOS_DAEMONS: [DaemonDef; 9] = [
    DaemonDef {
        name: "wmos-kernel.service",
        after: &[],
        requires: &[],
        socket_port: None,
        restart: RestartPolicy::Always,
        watchdog_ms: 0,
        max_restarts: 10,
        cgroup: "system/kernel",
        desc: "WMOS Ring-0 Microkernel & SMP Scheduler",
    },
    DaemonDef {
        name: "wmos-netd.service",
        after: &["wmos-kernel.service"],
        requires: &["wmos-kernel.service"],
        socket_port: None,
        restart: RestartPolicy::Always,
        watchdog_ms: 30_000,
        max_restarts: 10,
        cgroup: "system/netd",
        desc: "WMOS Ethernet/Wi-Fi TCP/IPv6 Network Daemon",
    },
    DaemonDef {
        name: "wmos-httpd.service",
        after: &["wmos-netd.service"],
        requires: &["wmos-netd.service"],
        socket_port: Some(8080),
        restart: RestartPolicy::OnFailure,
        watchdog_ms: 15_000,
        max_restarts: 5,
        cgroup: "system/httpd",
        desc: "WMOS Zero-Trust Appliance HTTP/1.1 API Server",
    },
    DaemonDef {
        name: "wmos-chatd.service",
        after: &["wmos-netd.service"],
        requires: &["wmos-netd.service"],
        socket_port: Some(19997),
        restart: RestartPolicy::OnFailure,
        watchdog_ms: 15_000,
        max_restarts: 5,
        cgroup: "system/chatd",
        desc: "WMOS SuperDevice Drop & QQ Chat Relay",
    },
    DaemonDef {
        name: "wmos-superdev.service",
        after: &["wmos-netd.service"],
        requires: &["wmos-netd.service"],
        socket_port: None,
        restart: RestartPolicy::Always,
        watchdog_ms: 20_000,
        max_restarts: 5,
        cgroup: "system/superdev",
        desc: "WMOS Continuity & AirDrop SuperDevice Bus",
    },
    DaemonDef {
        name: "wmos-iotd.service",
        after: &["wmos-netd.service"],
        requires: &["wmos-netd.service"],
        socket_port: None,
        restart: RestartPolicy::OnFailure,
        watchdog_ms: 20_000,
        max_restarts: 5,
        cgroup: "system/iotd",
        desc: "WMOS MQTT/Modbus/COM2 IoT Device Hub",
    },
    DaemonDef {
        name: "wmos-spotlightd.service",
        after: &["wmos-kernel.service"],
        requires: &["wmos-kernel.service"],
        socket_port: None,
        restart: RestartPolicy::Always,
        watchdog_ms: 30_000,
        max_restarts: 5,
        cgroup: "system/spotlightd",
        desc: "WMOS Live VFS Spotlight Metadata Indexer",
    },
    DaemonDef {
        name: "wmos-timemachined.service",
        after: &["wmos-kernel.service"],
        requires: &["wmos-kernel.service"],
        socket_port: None,
        restart: RestartPolicy::OnFailure,
        watchdog_ms: 60_000,
        max_restarts: 3,
        cgroup: "system/timemachined",
        desc: "WMOS Copy-on-Write Snapshot & Backup Daemon",
    },
    DaemonDef {
        name: "wmos-microvm.service",
        after: &["wmos-netd.service"],
        requires: &["wmos-kernel.service", "wmos-netd.service"],
        socket_port: None,
        restart: RestartPolicy::OnFailure,
        watchdog_ms: 30_000,
        max_restarts: 3,
        cgroup: "system/microvm",
        desc: "WMOS VT-x/SVM Hardware MicroVM Hypervisor",
    },
];

struct ServiceManager {
    sup: ServiceSupervisor,
    unit_names: Vec<String>,
    enabled: BTreeMap<String, bool>,
    descriptions: BTreeMap<String, &'static str>,
    next_pid: u32,
}

impl ServiceManager {
    fn new_booted() -> Self {
        let mut sup = ServiceSupervisor::new();
        let mut unit_names = Vec::new();
        let mut enabled = BTreeMap::new();
        let mut descriptions = BTreeMap::new();

        for d in &WMOS_DAEMONS {
            let spec = ServiceUnitSpec {
                name: String::from(d.name),
                after: d.after.iter().map(|s| String::from(*s)).collect(),
                requires: d.requires.iter().map(|s| String::from(*s)).collect(),
                socket_port: d.socket_port,
                restart_policy: d.restart,
                watchdog_timeout_ms: d.watchdog_ms,
                max_restarts: d.max_restarts,
                cgroup_name: String::from(d.cgroup),
            };
            let _ = sup.register_unit(spec);
            unit_names.push(String::from(d.name));
            enabled.insert(String::from(d.name), true);
            descriptions.insert(String::from(d.name), d.desc);
        }

        let now_ms = pit::ticks().saturating_mul(10);
        let mut next_pid = 10u32;
        let _ = sup.boot_all(now_ms, &mut next_pid);

        // Activate socket-bound daemons so all 9 system daemons boot Active with live PIDs.
        for d in &WMOS_DAEMONS {
            if let Some(port) = d.socket_port {
                let pid = next_pid;
                next_pid = next_pid.saturating_add(1);
                if sup.trigger_socket_activation(port, now_ms, pid).is_ok() {
                    let _ = sup.mark_active(d.name, now_ms);
                }
            }
        }

        Self {
            sup,
            unit_names,
            enabled,
            descriptions,
            next_pid,
        }
    }

    fn resolve_unit(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if self.sup.unit_state(trimmed).is_some() {
            return Some(String::from(trimmed));
        }
        let with_svc = format!("{}.service", trimmed);
        if self.sup.unit_state(&with_svc).is_some() {
            return Some(with_svc);
        }
        let prefixed = format!("wmos-{}.service", trimmed);
        if self.sup.unit_state(&prefixed).is_some() {
            return Some(prefixed);
        }
        if let Some(rest) = trimmed.strip_prefix("com.wmos.") {
            let from_apple = format!("wmos-{}.service", rest);
            if self.sup.unit_state(&from_apple).is_some() {
                return Some(from_apple);
            }
            let from_apple_direct = format!("{}.service", rest);
            if self.sup.unit_state(&from_apple_direct).is_some() {
                return Some(from_apple_direct);
            }
        }
        None
    }
}

static SERVICES: TicketSpinLock<Option<ServiceManager>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SUBSYSTEM, "wmos_service_supervisor");

fn state_to_str(st: ServiceState) -> &'static str {
    match st {
        ServiceState::Inactive => "inactive",
        ServiceState::Starting => "starting",
        ServiceState::Active => "active",
        ServiceState::Reloading => "reloading",
        ServiceState::Degraded => "degraded",
        ServiceState::Failed => "failed",
        ServiceState::Stopped => "stopped",
    }
}

fn state_to_sub(st: ServiceState) -> &'static str {
    match st {
        ServiceState::Active => "running",
        ServiceState::Starting => "start-pre",
        ServiceState::Reloading => "reload",
        ServiceState::Degraded => "degraded",
        ServiceState::Failed => "failed",
        ServiceState::Stopped | ServiceState::Inactive => "dead",
    }
}

/// Shared live service snapshots for both Linux `systemctl`/`service` and macOS `launchctl`.
/// Returns `(name, state_str, pid, port)` for all registered WMOS daemons.
pub fn service_list_rows() -> Vec<(String, String, u32, Option<u16>)> {
    let mut g = SERVICES.lock();
    let mgr = g.get_or_insert_with(ServiceManager::new_booted);
    let mut rows = Vec::with_capacity(mgr.unit_names.len());
    for name in &mgr.unit_names {
        if let Some(info) = mgr.sup.unit_info(name) {
            rows.push((
                info.name,
                String::from(state_to_str(info.state)),
                info.active_pid.unwrap_or(0),
                info.socket_port,
            ));
        }
    }
    rows
}

/// Shared live service control (`start` | `stop` | `restart` | `status` | `reload`)
/// for Linux `systemctl`/`service` and macOS `launchctl`.
pub fn service_control(action: &str, name: &str) -> Result<String, &'static str> {
    let act = action.trim().to_ascii_lowercase();
    let now_ms = pit::ticks().saturating_mul(10);
    let mut httpd_sync: Option<bool> = None;

    let res = {
        let mut g = SERVICES.lock();
        let mgr = g.get_or_insert_with(ServiceManager::new_booted);
        let canonical = mgr.resolve_unit(name).ok_or("Unit not found")?;

        match act.as_str() {
            "start" => {
                let st = mgr.sup.unit_state(&canonical).ok_or("Unit not found")?;
                if st == ServiceState::Active {
                    let pid = mgr
                        .sup
                        .unit_info(&canonical)
                        .and_then(|u| u.active_pid)
                        .unwrap_or(0);
                    Ok(format!("{} is already active (pid={})", canonical, pid))
                } else {
                    if st == ServiceState::Failed {
                        mgr.sup.reset_failed(&canonical)?;
                    }
                    let pid = mgr.next_pid;
                    mgr.next_pid = mgr.next_pid.saturating_add(1);
                    mgr.sup.start_service(&canonical, now_ms, pid)?;
                    mgr.sup.mark_active(&canonical, now_ms)?;
                    if canonical == "wmos-httpd.service" {
                        httpd_sync = Some(true);
                    }
                    Ok(format!("Started {} (active, pid={})", canonical, pid))
                }
            }
            "stop" => {
                let st = mgr.sup.unit_state(&canonical).ok_or("Unit not found")?;
                if matches!(st, ServiceState::Stopped | ServiceState::Inactive) {
                    Ok(format!("{} is already stopped", canonical))
                } else {
                    mgr.sup.stop_service(&canonical, now_ms)?;
                    if canonical == "wmos-httpd.service" {
                        httpd_sync = Some(false);
                    }
                    Ok(format!("Stopped {}", canonical))
                }
            }
            "restart" => {
                let st = mgr.sup.unit_state(&canonical).ok_or("Unit not found")?;
                if matches!(
                    st,
                    ServiceState::Active
                        | ServiceState::Starting
                        | ServiceState::Reloading
                        | ServiceState::Degraded
                ) {
                    mgr.sup.stop_service(&canonical, now_ms)?;
                } else if st == ServiceState::Failed {
                    mgr.sup.reset_failed(&canonical)?;
                }
                let pid = mgr.next_pid;
                mgr.next_pid = mgr.next_pid.saturating_add(1);
                mgr.sup.start_service(&canonical, now_ms, pid)?;
                mgr.sup.mark_active(&canonical, now_ms)?;
                if canonical == "wmos-httpd.service" {
                    httpd_sync = Some(true);
                }
                Ok(format!("Restarted {} (active, pid={})", canonical, pid))
            }
            "reload" => {
                mgr.sup.begin_reload(&canonical, now_ms)?;
                mgr.sup.mark_active(&canonical, now_ms)?;
                let reloads = mgr
                    .sup
                    .unit_info(&canonical)
                    .map(|u| u.reloads)
                    .unwrap_or(1);
                Ok(format!("Reloaded {} (reloads={})", canonical, reloads))
            }
            "status" => {
                let info = mgr.sup.unit_info(&canonical).ok_or("Unit not found")?;
                let desc = mgr
                    .descriptions
                    .get(&canonical)
                    .copied()
                    .unwrap_or("WMOS System Service");
                let en = mgr.enabled.get(&canonical).copied().unwrap_or(true);
                let port_str = match info.socket_port {
                    Some(p) => format!(" :{}", p),
                    None => String::new(),
                };
                Ok(format!(
                    "{} - {} | {} ({}) | pid={} | cgroup={} | enabled={}{}",
                    info.name,
                    desc,
                    state_to_str(info.state),
                    state_to_sub(info.state),
                    info.active_pid.unwrap_or(0),
                    info.cgroup_name,
                    en,
                    port_str
                ))
            }
            _ => Err("Unsupported service action (expected start|stop|restart|status|reload)"),
        }
    };

    if let Some(on) = httpd_sync {
        httpd::set_enabled(on);
    }
    res
}

struct DetailedUnitInfo {
    name: String,
    desc: &'static str,
    state: ServiceState,
    enabled: bool,
    pid: u32,
    port: Option<u16>,
    cgroup: String,
    activations: u64,
    reloads: u64,
    started_at_ms: u64,
}

fn service_list_detailed() -> Vec<DetailedUnitInfo> {
    let mut g = SERVICES.lock();
    let mgr = g.get_or_insert_with(ServiceManager::new_booted);
    let mut out = Vec::with_capacity(mgr.unit_names.len());
    for name in &mgr.unit_names {
        if let Some(info) = mgr.sup.unit_info(name) {
            out.push(DetailedUnitInfo {
                name: info.name,
                desc: mgr
                    .descriptions
                    .get(name)
                    .copied()
                    .unwrap_or("WMOS System Service"),
                state: info.state,
                enabled: mgr.enabled.get(name).copied().unwrap_or(true),
                pid: info.active_pid.unwrap_or(0),
                port: info.socket_port,
                cgroup: info.cgroup_name,
                activations: info.activations,
                reloads: info.reloads,
                started_at_ms: info.started_at_ms,
            });
        }
    }
    out
}

fn service_get_detailed(raw: &str) -> Option<DetailedUnitInfo> {
    let mut g = SERVICES.lock();
    let mgr = g.get_or_insert_with(ServiceManager::new_booted);
    let canonical = mgr.resolve_unit(raw)?;
    let info = mgr.sup.unit_info(&canonical)?;
    Some(DetailedUnitInfo {
        name: info.name,
        desc: mgr
            .descriptions
            .get(&canonical)
            .copied()
            .unwrap_or("WMOS System Service"),
        state: info.state,
        enabled: mgr.enabled.get(&canonical).copied().unwrap_or(true),
        pid: info.active_pid.unwrap_or(0),
        port: info.socket_port,
        cgroup: info.cgroup_name,
        activations: info.activations,
        reloads: info.reloads,
        started_at_ms: info.started_at_ms,
    })
}

fn service_set_enabled(raw: &str, enabled: bool) -> Result<String, &'static str> {
    let mut g = SERVICES.lock();
    let mgr = g.get_or_insert_with(ServiceManager::new_booted);
    let canonical = mgr.resolve_unit(raw).ok_or("Unit not found")?;
    mgr.enabled.insert(canonical.clone(), enabled);
    Ok(canonical)
}

// ============================================================================
// 2. System, Hardware, Time & Kernel Info Commands
// ============================================================================

fn cmd_uname(args: &[String]) -> CompatResult {
    let host = prefs::get().hostname;
    let mut flag_s = false;
    let mut flag_n = false;
    let mut flag_r = false;
    let mut flag_v = false;
    let mut flag_m = false;
    let mut flag_p = false;
    let mut flag_i = false;
    let mut flag_o = false;
    let mut flag_all = false;

    for a in args {
        match a.as_str() {
            "--all" => flag_all = true,
            "--kernel-name" => flag_s = true,
            "--nodename" => flag_n = true,
            "--kernel-release" => flag_r = true,
            "--kernel-version" => flag_v = true,
            "--machine" => flag_m = true,
            "--processor" => flag_p = true,
            "--hardware-platform" => flag_i = true,
            "--operating-system" => flag_o = true,
            s if s.starts_with('-') && s.len() > 1 && !s.starts_with("--") => {
                for ch in s[1..].chars() {
                    match ch {
                        'a' => flag_all = true,
                        's' => flag_s = true,
                        'n' => flag_n = true,
                        'r' => flag_r = true,
                        'v' => flag_v = true,
                        'm' => flag_m = true,
                        'p' => flag_p = true,
                        'i' => flag_i = true,
                        'o' => flag_o = true,
                        other => {
                            return err_one(format!("uname: invalid option -- '{}'", other));
                        }
                    }
                }
            }
            other => {
                return err_one(format!("uname: extra operand '{}'", other));
            }
        }
    }

    if flag_all {
        return ok_one(
            format!(
                "{} {} {} {} {} {}",
                KERNEL_NAME, host, KERNEL_RELEASE, KERNEL_VERSION, KERNEL_MACHINE, KERNEL_OS
            ),
            color::TERM_GREEN,
        );
    }

    if !(flag_s || flag_n || flag_r || flag_v || flag_m || flag_p || flag_i || flag_o) {
        return ok_one(String::from(KERNEL_NAME), color::TERM_GREEN);
    }

    let mut parts: Vec<String> = Vec::new();
    if flag_s {
        parts.push(String::from(KERNEL_NAME));
    }
    if flag_n {
        parts.push(host);
    }
    if flag_r {
        parts.push(String::from(KERNEL_RELEASE));
    }
    if flag_v {
        parts.push(String::from(KERNEL_VERSION));
    }
    if flag_m {
        parts.push(String::from(KERNEL_MACHINE));
    }
    if flag_p {
        parts.push(String::from(KERNEL_MACHINE));
    }
    if flag_i {
        parts.push(String::from(KERNEL_MACHINE));
    }
    if flag_o {
        parts.push(String::from(KERNEL_OS));
    }
    ok_one(parts.join(" "), color::TERM_GREEN)
}

fn cmd_nproc(args: &[String]) -> CompatResult {
    let s = smp::summary();
    let mut use_all = false;
    let mut ignore: usize = 0;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "--all" => use_all = true,
            "--ignore" if i + 1 < args.len() => {
                ignore = args[i + 1].parse::<usize>().unwrap_or(0);
                i += 1;
            }
            a if a.starts_with("--ignore=") => {
                ignore = a["--ignore=".len()..].parse::<usize>().unwrap_or(0);
            }
            _ => {}
        }
        i += 1;
    }
    let base = if use_all {
        s.total_cpus.max(1)
    } else {
        s.online_cpus.max(1)
    };
    let count = base.saturating_sub(ignore).max(1);
    ok_one(format!("{}", count), color::TERM_CYAN)
}

fn cmd_getconf(args: &[String]) -> CompatResult {
    let smp_s = smp::summary();
    let p_stats = pmm::stats();
    let vars: [(&str, String); 14] = [
        ("LONG_BIT", String::from("64")),
        ("WORD_BIT", String::from("32")),
        ("PAGESIZE", format!("{}", PAGE_SIZE_BYTES)),
        ("PAGE_SIZE", format!("{}", PAGE_SIZE_BYTES)),
        ("_NPROCESSORS_ONLN", format!("{}", smp_s.online_cpus.max(1))),
        ("_NPROCESSORS_CONF", format!("{}", smp_s.total_cpus.max(1))),
        ("PATH_MAX", String::from("4096")),
        ("NAME_MAX", String::from("255")),
        ("ARG_MAX", String::from("131072")),
        ("HOST_NAME_MAX", String::from("63")),
        ("LOGIN_NAME_MAX", String::from("32")),
        ("OPEN_MAX", String::from("64")),
        ("CLK_TCK", format!("{}", pit::HZ)),
        ("PHYS_PAGES", format!("{}", p_stats.total_frames)),
    ];

    if args.is_empty() || args.iter().any(|a| a == "-a") {
        let mut out: ShellOut = Vec::new();
        for (k, v) in &vars {
            out.push((format!("{:<24} {}", k, v), color::TEXT_PRIMARY));
        }
        return CompatResult::ok(out);
    }

    let key = args[0].trim();
    let normalized = key.strip_prefix('_').unwrap_or(key);
    for (k, v) in &vars {
        let kn = k.strip_prefix('_').unwrap_or(k);
        if k.eq_ignore_ascii_case(key) || kn.eq_ignore_ascii_case(normalized) {
            return ok_one(v.clone(), color::TERM_CYAN);
        }
    }
    if key.eq_ignore_ascii_case("AVPHYS_PAGES") || key.eq_ignore_ascii_case("_AVPHYS_PAGES") {
        return ok_one(format!("{}", p_stats.free_frames), color::TERM_CYAN);
    }
    err_one(format!("getconf: Unrecognized variable '{}'", key))
}

fn dmesg_line_matches_level(line: &str, level: &str) -> bool {
    let low = line.to_ascii_lowercase();
    match level.to_ascii_lowercase().as_str() {
        "err" | "error" | "crit" | "alert" | "emerg" => {
            low.contains("err") || low.contains("fail") || low.contains("panic") || low.contains("reject")
        }
        "warn" | "warning" => {
            low.contains("warn") || low.contains("skip") || low.contains("timeout") || low.contains("retry")
        }
        "debug" => low.contains("debug") || low.contains("trace") || low.contains("selftest"),
        _ => true,
    }
}

fn cmd_dmesg(args: &[String]) -> CompatResult {
    let mut tail_n: usize = 64;
    let mut show_ctime = false;
    let mut level_filter: Option<String> = None;
    let mut clear_after = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-n" | "--tail" if i + 1 < args.len() => {
                tail_n = args[i + 1].parse::<usize>().unwrap_or(64).clamp(1, 256);
                i += 1;
            }
            a if a.starts_with("--tail=") => {
                tail_n = a["--tail=".len()..]
                    .parse::<usize>()
                    .unwrap_or(64)
                    .clamp(1, 256);
            }
            a if a.starts_with("-n") && a.len() > 2 => {
                tail_n = a[2..].parse::<usize>().unwrap_or(64).clamp(1, 256);
            }
            "-T" | "--ctime" => show_ctime = true,
            "-c" | "--read-clear" => clear_after = true,
            "-l" | "--level" if i + 1 < args.len() => {
                level_filter = Some(args[i + 1].clone());
                i += 1;
            }
            a if a.starts_with("--level=") => {
                level_filter = Some(String::from(&a["--level=".len()..]));
            }
            "-H" | "--human" | "-r" | "--raw" | "--color" => {}
            _ => {}
        }
        i += 1;
    }

    let raw = serial::tail_string(8192);
    let mark = DMESG_CLEAR_MARK.load(Ordering::Acquire);
    let all_lines: Vec<&str> = raw
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .collect();

    let start_idx = if mark < all_lines.len() { mark } else { 0 };
    let mut filtered: Vec<&str> = all_lines[start_idx..]
        .iter()
        .copied()
        .filter(|line| match &level_filter {
            Some(lv) => dmesg_line_matches_level(line, lv),
            None => true,
        })
        .collect();

    if filtered.len() > tail_n {
        let drop_n = filtered.len() - tail_n;
        filtered.drain(..drop_n);
    }

    if clear_after {
        DMESG_CLEAR_MARK.store(all_lines.len(), Ordering::Release);
    }

    let dt = rtc::read();
    let stamp = format!(
        "[{:04}-{:02}-{:02} {:02}:{:02}:{:02}] ",
        dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
    );

    let mut out: ShellOut = Vec::new();
    if filtered.is_empty() {
        out.push((
            String::from("[    0.000000] [wmos] kernel ring buffer active (no matching lines)"),
            color::TEXT_MUTED,
        ));
    } else {
        for line in filtered {
            let low = line.to_ascii_lowercase();
            let col = if low.contains("fail") || low.contains("err") || low.contains("panic") {
                color::DOT_RED
            } else if low.contains("warn") || low.contains("skip") {
                color::TERM_AMBER
            } else if low.contains(" ok") || low.contains("pass") {
                color::TERM_GREEN
            } else {
                color::TEXT_PRIMARY
            };
            if show_ctime {
                out.push((format!("{}{}", stamp, line), col));
            } else {
                out.push((String::from(line), col));
            }
        }
    }
    CompatResult::ok(out)
}

fn cmd_lsb_release(args: &[String]) -> CompatResult {
    let mut f_id = false;
    let mut f_desc = false;
    let mut f_rel = false;
    let mut f_code = false;
    let mut short = false;

    for a in args {
        match a.as_str() {
            "--all" => {
                f_id = true;
                f_desc = true;
                f_rel = true;
                f_code = true;
            }
            "--id" => f_id = true,
            "--description" => f_desc = true,
            "--release" => f_rel = true,
            "--codename" => f_code = true,
            "--short" => short = true,
            s if s.starts_with('-') && s.len() > 1 && !s.starts_with("--") => {
                for ch in s[1..].chars() {
                    match ch {
                        'a' => {
                            f_id = true;
                            f_desc = true;
                            f_rel = true;
                            f_code = true;
                        }
                        'i' => f_id = true,
                        'd' => f_desc = true,
                        'r' => f_rel = true,
                        'c' => f_code = true,
                        's' => short = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    if !(f_id || f_desc || f_rel || f_code) {
        f_id = true;
        f_desc = true;
        f_rel = true;
        f_code = true;
    }

    let mut out: ShellOut = Vec::new();
    let desc = format!(
        "WMOS {} ({} Commercial + Linux/macOS Compat)",
        KERNEL_RELEASE, DISTRO_CODENAME
    );

    if f_id {
        let line = if short {
            String::from("WMOS")
        } else {
            String::from("Distributor ID:\tWMOS")
        };
        out.push((line, color::TERM_CYAN));
    }
    if f_desc {
        let line = if short {
            desc
        } else {
            format!("Description:\t{}", desc)
        };
        out.push((line, color::TEXT_PRIMARY));
    }
    if f_rel {
        let line = if short {
            String::from(KERNEL_RELEASE)
        } else {
            format!("Release:\t{}", KERNEL_RELEASE)
        };
        out.push((line, color::TERM_GREEN));
    }
    if f_code {
        let line = if short {
            String::from(DISTRO_CODENAME)
        } else {
            format!("Codename:\t{}", DISTRO_CODENAME)
        };
        out.push((line, color::TERM_CYAN));
    }
    CompatResult::ok(out)
}

fn cmd_hostnamectl(args: &[String], ctx: &mut ShellContext<'_>) -> CompatResult {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    match sub {
        "set-hostname" => {
            let Some(new_host) = args.get(1) else {
                return err_one("Usage: hostnamectl set-hostname <hostname>");
            };
            match prefs::set_field("hostname", new_host) {
                Ok(p) => {
                    ctx.env.insert(String::from("HOST"), p.hostname.clone());
                    ctx.env.insert(String::from("HOSTNAME"), p.hostname.clone());
                    ok_one(
                        format!("Static hostname updated to '{}'", p.hostname),
                        color::TERM_GREEN,
                    )
                }
                Err(e) => err_one(format!("hostnamectl: {}", e)),
            }
        }
        "hostname" => ok_one(prefs::get().hostname, color::TERM_CYAN),
        "status" | _ => {
            let p = prefs::get();
            let mut out: ShellOut = Vec::new();
            out.push((format!("   Static hostname: {}", p.hostname), color::TERM_CYAN));
            out.push((String::from("         Icon name: computer-vm"), color::TEXT_PRIMARY));
            out.push((String::from("           Chassis: vm"), color::TEXT_PRIMARY));
            out.push((
                format!("  Operating System: WMOS {} ({})", KERNEL_RELEASE, DISTRO_CODENAME),
                color::TERM_GREEN,
            ));
            out.push((
                format!("            Kernel: {} {} ({})", KERNEL_NAME, KERNEL_RELEASE, KERNEL_VERSION),
                color::TEXT_PRIMARY,
            ));
            out.push((String::from("      Architecture: x86-64"), color::TEXT_PRIMARY));
            out.push((
                format!("    Hardware Model: {}", read_cpu_brand_string()),
                color::TEXT_MUTED,
            ));
            CompatResult::ok(out)
        }
    }
}

fn cmd_timedatectl(args: &[String]) -> CompatResult {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("status");
    if sub == "list-timezones" {
        let zones = [
            "UTC",
            "Asia/Shanghai",
            "Asia/Tokyo",
            "Asia/Singapore",
            "Europe/London",
            "Europe/Berlin",
            "America/New_York",
            "America/Los_Angeles",
        ];
        return CompatResult::ok(
            zones
                .iter()
                .map(|z| (String::from(*z), color::TEXT_PRIMARY))
                .collect(),
        );
    }

    let dt = rtc::read();
    let civ = rtc_to_civil(dt);
    let unix_ts = rtc::unix_timestamp();
    let up = pit::uptime_secs();
    let date_str = format!(
        "{} {:04}-{:02}-{:02} {:02}:{:02}:{:02} UTC",
        weekday_short(civ.weekday),
        civ.year,
        civ.month,
        civ.day,
        civ.hour,
        civ.minute,
        civ.second
    );

    let mut out: ShellOut = Vec::new();
    out.push((format!("               Local time: {}", date_str), color::TERM_CYAN));
    out.push((format!("           Universal time: {}", date_str), color::TEXT_PRIMARY));
    out.push((
        format!(
            "                 RTC time: {} {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            weekday_short(civ.weekday),
            dt.year,
            dt.month,
            dt.day,
            dt.hour,
            dt.minute,
            dt.second
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((String::from("                Time zone: Etc/UTC (UTC, +0000)"), color::TEXT_PRIMARY));
    out.push((String::from("System clock synchronized: yes (CMOS RTC)"), color::TERM_GREEN));
    out.push((String::from("          RTC in local TZ: no"), color::TEXT_MUTED));
    out.push((
        format!("               Unix epoch: {} (uptime={}s)", unix_ts, up),
        color::TEXT_MUTED,
    ));
    CompatResult::ok(out)
}

fn parse_date_spec(spec: &str, now_epoch: i64) -> Result<CivilDateTime, &'static str> {
    let s = spec.trim();
    if let Some(ep_str) = s.strip_prefix('@') {
        let ep = ep_str.parse::<i64>().map_err(|_| "invalid epoch timestamp")?;
        return Ok(epoch_to_civil(ep));
    }
    match s.to_ascii_lowercase().as_str() {
        "now" | "today" => return Ok(epoch_to_civil(now_epoch)),
        "yesterday" => return Ok(epoch_to_civil(now_epoch.saturating_sub(86_400))),
        "tomorrow" => return Ok(epoch_to_civil(now_epoch.saturating_add(86_400))),
        _ => {}
    }

    // Parse "YYYY-MM-DD" or "YYYY-MM-DD HH:MM:SS" or "YYYY-MM-DDTHH:MM:SS"
    let (date_part, time_part) = if let Some((d, t)) = s.split_once('T') {
        (d, Some(t.trim_end_matches('Z')))
    } else if let Some((d, t)) = s.split_once(' ') {
        (d, Some(t.trim()))
    } else {
        (s, None)
    };
    let d_parts: Vec<&str> = date_part.split('-').collect();
    if d_parts.len() != 3 {
        return Err("invalid date specification");
    }
    let year = d_parts[0].parse::<i64>().map_err(|_| "invalid year")?;
    let month = d_parts[1].parse::<u8>().map_err(|_| "invalid month")?;
    let day = d_parts[2].parse::<u8>().map_err(|_| "invalid day")?;
    if !(1..=12).contains(&month) || day < 1 || day > days_in_month(year, month) {
        return Err("date out of range");
    }
    let (mut hour, mut min, mut sec) = (0u8, 0u8, 0u8);
    if let Some(tp) = time_part {
        let t_parts: Vec<&str> = tp.split(':').collect();
        if t_parts.len() >= 2 {
            hour = t_parts[0].parse::<u8>().unwrap_or(0).min(23);
            min = t_parts[1].parse::<u8>().unwrap_or(0).min(59);
            if t_parts.len() >= 3 {
                sec = t_parts[2].parse::<u8>().unwrap_or(0).min(59);
            }
        }
    }
    Ok(epoch_to_civil(civil_to_epoch(year, month, day, hour, min, sec)))
}

fn format_date_str(fmt: &str, dt: &CivilDateTime) -> String {
    let mut out = String::new();
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            i += 1;
            match chars[i] {
                'Y' => out.push_str(&format!("{:04}", dt.year)),
                'y' => out.push_str(&format!("{:02}", dt.year.rem_euclid(100))),
                'm' => out.push_str(&format!("{:02}", dt.month)),
                'd' => out.push_str(&format!("{:02}", dt.day)),
                'e' => out.push_str(&format!("{:2}", dt.day)),
                'H' => out.push_str(&format!("{:02}", dt.hour)),
                'I' => {
                    let h12 = match dt.hour % 12 {
                        0 => 12,
                        h => h,
                    };
                    out.push_str(&format!("{:02}", h12));
                }
                'M' => out.push_str(&format!("{:02}", dt.minute)),
                'S' => out.push_str(&format!("{:02}", dt.second)),
                'p' => out.push_str(if dt.hour < 12 { "AM" } else { "PM" }),
                's' => out.push_str(&format!("{}", dt.epoch)),
                'a' => out.push_str(weekday_short(dt.weekday)),
                'A' => out.push_str(weekday_long(dt.weekday)),
                'b' | 'h' => out.push_str(month_short(dt.month)),
                'B' => out.push_str(month_long(dt.month)),
                'Z' => out.push_str("UTC"),
                'z' => out.push_str("+0000"),
                'F' => out.push_str(&format!("{:04}-{:02}-{:02}", dt.year, dt.month, dt.day)),
                'T' => out.push_str(&format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second)),
                'R' => out.push_str(&format!("{:02}:{:02}", dt.hour, dt.minute)),
                'D' => out.push_str(&format!(
                    "{:02}/{:02}/{:02}",
                    dt.month,
                    dt.day,
                    dt.year.rem_euclid(100)
                )),
                'j' => out.push_str(&format!("{:03}", dt.day_of_year)),
                'u' => {
                    let iso = if dt.weekday == 0 { 7 } else { dt.weekday };
                    out.push_str(&format!("{}", iso));
                }
                'w' => out.push_str(&format!("{}", dt.weekday)),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '%' => out.push('%'),
                'c' => out.push_str(&format!(
                    "{} {} {:2} {:02}:{:02}:{:02} {:04}",
                    weekday_short(dt.weekday),
                    month_short(dt.month),
                    dt.day,
                    dt.hour,
                    dt.minute,
                    dt.second,
                    dt.year
                )),
                other => {
                    out.push('%');
                    out.push(other);
                }
            }
        } else {
            out.push(chars[i]);
        }
        i += 1;
    }
    out
}

fn cmd_date(args: &[String]) -> CompatResult {
    let now_civ = rtc_to_civil(rtc::read());
    let mut target = now_civ;
    let mut fmt: Option<String> = None;
    let mut iso_mode: Option<&str> = None;
    let mut rfc2822 = false;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-u" || a == "--utc" || a == "--universal" {
            // WMOS RTC operates in UTC natively.
        } else if a == "-R" || a == "--rfc-email" || a == "--rfc-2822" {
            rfc2822 = true;
        } else if a == "-I" || a == "--iso-8601" {
            iso_mode = Some("date");
        } else if let Some(rest) = a.strip_prefix("-I") {
            iso_mode = Some(rest);
        } else if let Some(rest) = a.strip_prefix("--iso-8601=") {
            iso_mode = Some(rest);
        } else if (a == "-d" || a == "--date") && i + 1 < args.len() {
            i += 1;
            match parse_date_spec(&args[i], now_civ.epoch) {
                Ok(parsed) => target = parsed,
                Err(e) => return err_one(format!("date: {}: '{}'", e, args[i])),
            }
        } else if let Some(spec) = a.strip_prefix("--date=") {
            match parse_date_spec(spec, now_civ.epoch) {
                Ok(parsed) => target = parsed,
                Err(e) => return err_one(format!("date: {}: '{}'", e, spec)),
            }
        } else if let Some(spec) = a.strip_prefix("-d") {
            if !spec.is_empty() {
                match parse_date_spec(spec, now_civ.epoch) {
                    Ok(parsed) => target = parsed,
                    Err(e) => return err_one(format!("date: {}: '{}'", e, spec)),
                }
            }
        } else if let Some(f) = a.strip_prefix('+') {
            fmt = Some(String::from(f));
        } else if a == "-r" && i + 1 < args.len() {
            i += 1;
        } else {
            return err_one(format!("date: invalid operand '{}'", a));
        }
        i += 1;
    }

    let rendered = if let Some(f) = fmt {
        format_date_str(&f, &target)
    } else if rfc2822 {
        format!(
            "{}, {:02} {} {:04} {:02}:{:02}:{:02} +0000",
            weekday_short(target.weekday),
            target.day,
            month_short(target.month),
            target.year,
            target.hour,
            target.minute,
            target.second
        )
    } else if let Some(mode) = iso_mode {
        match mode {
            "seconds" | "s" => format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00",
                target.year, target.month, target.day, target.hour, target.minute, target.second
            ),
            "minutes" | "m" => format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}+00:00",
                target.year, target.month, target.day, target.hour, target.minute
            ),
            "hours" | "h" => format!(
                "{:04}-{:02}-{:02}T{:02}+00:00",
                target.year, target.month, target.day, target.hour
            ),
            _ => format!("{:04}-{:02}-{:02}", target.year, target.month, target.day),
        }
    } else {
        format!(
            "{} {} {:2} {:02}:{:02}:{:02} UTC {:04}",
            weekday_short(target.weekday),
            month_short(target.month),
            target.day,
            target.hour,
            target.minute,
            target.second,
            target.year
        )
    };

    let mut out: ShellOut = Vec::new();
    for line in rendered.split('\n') {
        out.push((String::from(line), color::TERM_CYAN));
    }
    CompatResult::ok(out)
}

fn render_month_grid(
    year: i64,
    month: u8,
    monday_first: bool,
    today: Option<(i64, u8, u8)>,
    include_year: bool,
) -> (String, String, Vec<(String, bool)>) {
    let title_raw = if include_year {
        format!("{} {}", month_long(month), year)
    } else {
        String::from(month_long(month))
    };
    let pad_left = 20usize.saturating_sub(title_raw.len()) / 2;
    let pad_right = 20usize.saturating_sub(title_raw.len() + pad_left);
    let title = format!(
        "{}{}{}",
        " ".repeat(pad_left),
        title_raw,
        " ".repeat(pad_right)
    );
    let header = if monday_first {
        String::from("Mo Tu We Th Fr Sa Su")
    } else {
        String::from("Su Mo Tu We Th Fr Sa")
    };

    let first_sun = sakamoto_weekday(year, month, 1) as usize;
    let start_col = if monday_first {
        (first_sun + 6) % 7
    } else {
        first_sun
    };
    let total_days = days_in_month(year, month);
    let today_day = match today {
        Some((ty, tm, td)) if ty == year && tm == month => Some(td),
        _ => None,
    };

    let mut rows: Vec<(String, bool)> = Vec::new();
    let mut line = String::new();
    let mut col = 0usize;
    let mut has_today = false;

    while col < start_col {
        if col > 0 {
            line.push(' ');
        }
        line.push_str("  ");
        col += 1;
    }

    for day in 1..=total_days {
        let is_today = today_day == Some(day);
        if col > 0 {
            if is_today {
                line.push('*');
            } else {
                line.push(' ');
            }
        }
        if is_today {
            has_today = true;
            if col == 0 && day < 10 {
                line.push('*');
                line.push_str(&format!("{}", day));
            } else {
                line.push_str(&format!("{:2}", day));
            }
        } else {
            line.push_str(&format!("{:2}", day));
        }
        col += 1;
        if col == 7 {
            rows.push((line, has_today));
            line = String::new();
            col = 0;
            has_today = false;
        }
    }

    if !line.is_empty() {
        while line.len() < 20 {
            line.push(' ');
        }
        rows.push((line, has_today));
    }
    while rows.len() < 6 {
        rows.push((" ".repeat(20), false));
    }
    (title, header, rows)
}

fn push_three_months(
    out: &mut ShellOut,
    months: [(i64, u8); 3],
    monday_first: bool,
    today: Option<(i64, u8, u8)>,
    include_year: bool,
) {
    let g0 = render_month_grid(months[0].0, months[0].1, monday_first, today, include_year);
    let g1 = render_month_grid(months[1].0, months[1].1, monday_first, today, include_year);
    let g2 = render_month_grid(months[2].0, months[2].1, monday_first, today, include_year);
    out.push((format!("{}  {}  {}", g0.0, g1.0, g2.0), color::TERM_CYAN));
    out.push((format!("{}  {}  {}", g0.1, g1.1, g2.1), color::TERM_AMBER));
    for r in 0..6 {
        let has_t = g0.2[r].1 || g1.2[r].1 || g2.2[r].1;
        out.push((
            format!("{}  {}  {}", g0.2[r].0, g1.2[r].0, g2.2[r].0),
            if has_t {
                color::TERM_GREEN
            } else {
                color::TEXT_PRIMARY
            },
        ));
    }
}

fn cmd_cal(args: &[String]) -> CompatResult {
    let now = rtc::read();
    let today = Some((now.year as i64, now.month, now.day));
    let mut show_year = false;
    let mut show_three = false;
    let mut monday_first = false;
    let mut pos: Vec<&str> = Vec::new();

    for a in args {
        match a.as_str() {
            "-y" | "--year" => show_year = true,
            "-3" | "--three" => show_three = true,
            "-m" | "--monday" => monday_first = true,
            "-1" | "--one" => {}
            s if s.starts_with('-') => {
                for ch in s[1..].chars() {
                    match ch {
                        'y' => show_year = true,
                        '3' => show_three = true,
                        'm' => monday_first = true,
                        '1' => {}
                        _ => return err_one(format!("cal: invalid option -- '{}'", ch)),
                    }
                }
            }
            p => pos.push(p),
        }
    }

    let mut out: ShellOut = Vec::new();

    if show_year || pos.len() == 1 {
        let year = if let Some(y_str) = pos.first() {
            match y_str.parse::<i64>() {
                Ok(y) if (1..=9999).contains(&y) => y,
                _ => return err_one(format!("cal: invalid year '{}'", y_str)),
            }
        } else {
            now.year as i64
        };
        out.push((format!("{:^64}", year), color::TERM_GREEN));
        for row in 0..4u8 {
            let m1 = row * 3 + 1;
            push_three_months(
                &mut out,
                [(year, m1), (year, m1 + 1), (year, m1 + 2)],
                monday_first,
                today,
                false,
            );
            if row < 3 {
                out.push((String::new(), color::TEXT_PRIMARY));
            }
        }
        return CompatResult::ok(out);
    }

    let (target_year, target_month) = if pos.len() >= 2 {
        let Some(m) = parse_month_arg(pos[0]) else {
            return err_one(format!("cal: invalid month '{}'", pos[0]));
        };
        let Ok(y) = pos[1].parse::<i64>() else {
            return err_one(format!("cal: invalid year '{}'", pos[1]));
        };
        if !(1..=9999).contains(&y) {
            return err_one("cal: year out of range (1..=9999)");
        }
        (y, m)
    } else {
        (now.year as i64, now.month.clamp(1, 12))
    };

    if show_three {
        let (py, pm) = if target_month == 1 {
            (target_year - 1, 12)
        } else {
            (target_year, target_month - 1)
        };
        let (ny, nm) = if target_month == 12 {
            (target_year + 1, 1)
        } else {
            (target_year, target_month + 1)
        };
        push_three_months(
            &mut out,
            [(py, pm), (target_year, target_month), (ny, nm)],
            monday_first,
            today,
            true,
        );
        return CompatResult::ok(out);
    }

    let (title, header, rows) =
        render_month_grid(target_year, target_month, monday_first, today, true);
    out.push((title, color::TERM_CYAN));
    out.push((header, color::TERM_AMBER));
    for (row_text, has_t) in rows {
        let trimmed = row_text.trim_end();
        if !trimmed.is_empty() {
            out.push((
                String::from(trimmed),
                if has_t {
                    color::TERM_GREEN
                } else {
                    color::TEXT_PRIMARY
                },
            ));
        }
    }
    if target_year == now.year as i64 && target_month == now.month {
        out.push((
            format!(
                "Today: {:04}-{:02}-{:02} (* highlighted)",
                now.year, now.month, now.day
            ),
            color::TEXT_MUTED,
        ));
    }
    CompatResult::ok(out)
}

/// Parses a POSIX duration string (`"0.1"`, `"1"`, `"1.5s"`, `"200ms"`, `"1m"`) into milliseconds
/// using 100% pure integer math.
fn parse_duration_ms(raw: &str) -> Result<u64, &'static str> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty duration");
    }
    let (num_part, unit_ms): (&str, u64) = if let Some(r) = s.strip_suffix("ms") {
        (r, 1)
    } else if let Some(r) = s.strip_suffix('s') {
        (r, 1_000)
    } else if let Some(r) = s.strip_suffix('m') {
        (r, 60_000)
    } else if let Some(r) = s.strip_suffix('h') {
        (r, 3_600_000)
    } else if let Some(r) = s.strip_suffix('d') {
        (r, 86_400_000)
    } else {
        (s, 1_000)
    };

    if num_part.is_empty() {
        return Err("invalid duration number");
    }

    let (whole_s, frac_s) = match num_part.split_once('.') {
        Some((w, f)) => (w, f),
        None => (num_part, ""),
    };

    let whole: u64 = if whole_s.is_empty() {
        0
    } else {
        whole_s
            .parse::<u64>()
            .map_err(|_| "invalid duration integer")?
    };

    let mut frac_ms: u64 = 0;
    if !frac_s.is_empty() {
        let mut scale = 1u64;
        let mut frac_val = 0u64;
        for b in frac_s.bytes().take(6) {
            if !b.is_ascii_digit() {
                return Err("invalid duration fraction");
            }
            frac_val = frac_val.saturating_mul(10).saturating_add((b - b'0') as u64);
            scale = scale.saturating_mul(10);
        }
        frac_ms = frac_val.saturating_mul(unit_ms) / scale;
    }

    Ok(whole.saturating_mul(unit_ms).saturating_add(frac_ms))
}

fn cmd_sleep(args: &[String]) -> CompatResult {
    if args.is_empty() {
        return err_one("sleep: missing operand\nUsage: sleep NUMBER[ms|s|m|h|d]...");
    }
    let mut total_ms = 0u64;
    for a in args {
        match parse_duration_ms(a) {
            Ok(ms) => total_ms = total_ms.saturating_add(ms),
            Err(e) => return err_one(format!("sleep: invalid time interval '{}': {}", a, e)),
        }
    }
    // Cap busy-wait at 3000ms so shell scripts never lock desktop UI responsiveness.
    let capped_ms = total_ms.min(3_000);
    let wait_ticks = (capped_ms.saturating_mul(pit::HZ) + 999) / 1_000;
    if wait_ticks > 0 {
        let start = pit::ticks();
        let mut spins = 0u32;
        while pit::ticks().wrapping_sub(start) < wait_ticks && spins < 200_000 {
            task::yield_now();
            let rflags: u64;
            unsafe {
                asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
            }
            if (rflags & 0x200) != 0 {
                cpu::hlt();
            }
            spins = spins.saturating_add(1);
        }
    }
    CompatResult::empty_ok()
}

fn cmd_time(args: &[String], stdin: Option<&str>, ctx: &mut ShellContext<'_>) -> CompatResult {
    let mut idx = 0usize;
    while idx < args.len() && args[idx].starts_with('-') {
        idx += 1;
    }
    let t0 = pit::ticks();
    let mut out: ShellOut = Vec::new();
    let mut exit_code = 0;
    let mut action = ShellAction::None;

    if idx < args.len() {
        let sub_prog = args[idx].as_str();
        let sub_args = &args[idx + 1..];
        if let Some(res) = super::dispatch(sub_prog, sub_args, stdin, ctx) {
            out.extend(res.lines);
            exit_code = res.exit_code;
            action = res.action;
        }
    }

    let elapsed_ms = pit::ticks().wrapping_sub(t0).saturating_mul(10);
    let mins = elapsed_ms / 60_000;
    let secs = (elapsed_ms % 60_000) / 1_000;
    let rem_ms = elapsed_ms % 1_000;
    out.push((
        format!("real\t{}m{}.{:03}s", mins, secs, rem_ms),
        color::TEXT_MUTED,
    ));
    out.push((String::from("user\t0m0.000s"), color::TEXT_MUTED));
    out.push((
        format!("sys\t{}m{}.{:03}s", mins, secs, rem_ms),
        color::TEXT_MUTED,
    ));
    CompatResult::with_action(out, exit_code, action)
}

fn cmd_timeout(args: &[String], stdin: Option<&str>, ctx: &mut ShellContext<'_>) -> CompatResult {
    let mut i = 0usize;
    while i < args.len() && args[i].starts_with('-') {
        if (args[i] == "-s" || args[i] == "--signal" || args[i] == "-k") && i + 1 < args.len() {
            i += 2;
        } else {
            i += 1;
        }
    }
    if i + 1 >= args.len() {
        return err_one("Usage: timeout DURATION COMMAND [ARG]...");
    }
    if parse_duration_ms(&args[i]).is_err() {
        return err_one(format!("timeout: invalid time interval '{}'", args[i]));
    }
    let sub_prog = args[i + 1].as_str();
    let sub_args = &args[i + 2..];
    match super::dispatch(sub_prog, sub_args, stdin, ctx) {
        Some(res) => res,
        None => err_one(format!("timeout: command '{}' not available in compat dispatch", sub_prog)),
    }
}

fn cmd_watch(args: &[String], stdin: Option<&str>, ctx: &mut ShellContext<'_>) -> CompatResult {
    let mut interval = String::from("2");
    let mut i = 0usize;
    while i < args.len() && args[i].starts_with('-') {
        match args[i].as_str() {
            "-n" | "--interval" if i + 1 < args.len() => {
                interval = args[i + 1].clone();
                i += 2;
            }
            a if a.starts_with("-n") && a.len() > 2 => {
                interval = String::from(&a[2..]);
                i += 1;
            }
            _ => i += 1,
        }
    }
    if i >= args.len() {
        return err_one("Usage: watch [-n SEC] COMMAND [ARGS...]");
    }
    let cmd_str = args[i..].join(" ");
    let dt = rtc::read();
    let host = prefs::get().hostname;
    let mut out: ShellOut = Vec::new();
    out.push((
        format!(
            "Every {}s: {}    {}: {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            interval, cmd_str, host, dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second
        ),
        color::TERM_CYAN,
    ));
    if let Some(res) = super::dispatch(&args[i], &args[i + 1..], stdin, ctx) {
        out.extend(res.lines);
        return CompatResult::with_action(out, res.exit_code, res.action);
    }
    out.push((
        format!("watch: single-shot snapshot for '{}' complete", cmd_str),
        color::TEXT_MUTED,
    ));
    CompatResult::ok(out)
}

fn format_free_unit(bytes: u64, unit: u8) -> String {
    match unit {
        b'h' => format_human_size(bytes),
        b'b' => format!("{}", bytes),
        b'm' => format!("{}", bytes / (1024 * 1024)),
        b'g' => format!("{}", bytes / (1024 * 1024 * 1024)),
        _ => format!("{}", bytes / 1024),
    }
}

fn cmd_free(args: &[String]) -> CompatResult {
    let mut unit = b'k';
    let mut show_total = false;
    for a in args {
        match a.as_str() {
            "-h" | "--human" => unit = b'h',
            "-b" | "--bytes" => unit = b'b',
            "-k" | "--kibi" => unit = b'k',
            "-m" | "--mebi" => unit = b'm',
            "-g" | "--gibi" => unit = b'g',
            "-t" | "--total" => show_total = true,
            "-w" | "--wide" => {}
            s if s.starts_with('-') => {
                for ch in s[1..].chars() {
                    match ch {
                        'h' => unit = b'h',
                        'b' => unit = b'b',
                        'k' => unit = b'k',
                        'm' => unit = b'm',
                        'g' => unit = b'g',
                        't' => show_total = true,
                        'w' => {}
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let p = pmm::stats();
    let h = heap::stats();
    let s = swap::stats();

    let mem_total = (p.total_frames as u64).saturating_mul(PAGE_SIZE_BYTES);
    let mem_free = (p.free_frames as u64).saturating_mul(PAGE_SIZE_BYTES);
    let mem_used = (p.used_frames as u64).saturating_mul(PAGE_SIZE_BYTES);
    let buff_cache = h.used_bytes as u64;
    let shared = 0u64;
    let available = mem_free
        .saturating_add(h.free_bytes as u64)
        .min(mem_total);

    let swap_total = (s.total_slots as u64).saturating_mul(PAGE_SIZE_BYTES);
    let swap_used = (s.used_slots as u64).saturating_mul(PAGE_SIZE_BYTES);
    let swap_free = swap_total.saturating_sub(swap_used);

    let mut out: ShellOut = Vec::new();
    out.push((
        format!(
            "{:<7} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11}",
            "", "total", "used", "free", "shared", "buff/cache", "available"
        ),
        color::TERM_CYAN,
    ));
    out.push((
        format!(
            "{:<7} {:>11} {:>11} {:>11} {:>11} {:>11} {:>11}",
            "Mem:",
            format_free_unit(mem_total, unit),
            format_free_unit(mem_used, unit),
            format_free_unit(mem_free, unit),
            format_free_unit(shared, unit),
            format_free_unit(buff_cache, unit),
            format_free_unit(available, unit),
        ),
        color::TERM_GREEN,
    ));
    out.push((
        format!(
            "{:<7} {:>11} {:>11} {:>11}",
            "Swap:",
            format_free_unit(swap_total, unit),
            format_free_unit(swap_used, unit),
            format_free_unit(swap_free, unit),
        ),
        color::TEXT_PRIMARY,
    ));
    if show_total {
        out.push((
            format!(
                "{:<7} {:>11} {:>11} {:>11}",
                "Total:",
                format_free_unit(mem_total.saturating_add(swap_total), unit),
                format_free_unit(mem_used.saturating_add(swap_used), unit),
                format_free_unit(mem_free.saturating_add(swap_free), unit),
            ),
            color::TERM_AMBER,
        ));
    }
    CompatResult::ok(out)
}

fn cmd_vmstat(args: &[String]) -> CompatResult {
    let p = pmm::stats();
    let h = heap::stats();
    let sw = swap::stats();
    let tasks = task::list();
    let procs = proc::list();
    let pstat = task::preempt_stats();
    let ticks = pit::ticks();

    let total_kib = (p.total_frames as u64).saturating_mul(4);
    let used_kib = (p.used_frames as u64).saturating_mul(4);
    let free_kib = (p.free_frames as u64).saturating_mul(4);
    let buff_kib = (h.used_bytes as u64) / 1024;
    let cache_kib = (h.free_bytes as u64) / 1024;
    let swpd_kib = (sw.used_slots as u64).saturating_mul(4);

    if args.iter().any(|a| a == "-s") {
        let mut out: ShellOut = Vec::new();
        out.push((format!("{:>12} K total memory", total_kib), color::TERM_CYAN));
        out.push((format!("{:>12} K used memory", used_kib), color::TEXT_PRIMARY));
        out.push((format!("{:>12} K free memory", free_kib), color::TERM_GREEN));
        out.push((format!("{:>12} K kernel heap used", buff_kib), color::TEXT_PRIMARY));
        out.push((format!("{:>12} K total swap", (sw.total_slots as u64) * 4), color::TEXT_PRIMARY));
        out.push((format!("{:>12} K used swap", swpd_kib), color::TEXT_PRIMARY));
        out.push((format!("{:>12} swap-in pages", sw.swap_ins), color::TEXT_MUTED));
        out.push((format!("{:>12} swap-out pages", sw.swap_outs), color::TEXT_MUTED));
        out.push((format!("{:>12} CPU context switches", pstat.total_switches), color::TERM_CYAN));
        out.push((format!("{:>12} PIT timer ticks", ticks), color::TEXT_MUTED));
        return CompatResult::ok(out);
    }

    let running = tasks
        .iter()
        .filter(|t| t.state == TaskState::Running)
        .count()
        + procs
            .iter()
            .filter(|pr| pr.state == ProcState::Running)
            .count();
    let runnable = running.max(1);

    let mut out: ShellOut = Vec::new();
    out.push((
        String::from(
            "procs -----------memory---------- ---swap-- -----io---- -system-- ------cpu-----",
        ),
        color::TERM_CYAN,
    ));
    out.push((
        String::from(
            " r  b   swpd   free   buff  cache   si   so    bi    bo   in   cs us sy id wa st",
        ),
        color::TERM_AMBER,
    ));
    out.push((
        format!(
            "{:>2} {:>2} {:>6} {:>6} {:>6} {:>6} {:>4} {:>4} {:>5} {:>5} {:>4} {:>4} {:>2} {:>2} {:>2} {:>2} {:>2}",
            runnable,
            0,
            swpd_kib,
            free_kib,
            buff_kib,
            cache_kib,
            sw.swap_ins.min(9999),
            sw.swap_outs.min(9999),
            0,
            0,
            (ticks % 10000),
            (pstat.total_switches % 10000),
            2,
            4,
            94,
            0,
            0
        ),
        color::TEXT_PRIMARY,
    ));
    CompatResult::ok(out)
}

struct BlockDeviceRow {
    name: String,
    part_name: String,
    maj_min: String,
    size_bytes: u64,
    rm: u8,
    fstype: String,
    label: String,
    uuid: String,
    mountpoint: String,
    model: String,
    sectors: u64,
    lba_bytes: u32,
}

fn collect_block_rows() -> Vec<BlockDeviceRow> {
    let disks = block::list_disks();
    let ext4 = fs::ext4_info();
    let mut rows = Vec::new();
    let mut ahci_n = 0u8;
    let mut nvme_n = 0u32;
    let mut virt_n = 0u8;
    let mut usb_n = 0u8;

    for (idx, d) in disks.iter().enumerate() {
        let (dev, part, maj, rm) = match d.bus {
            BlockBus::Nvme => {
                let n = nvme_n;
                nvme_n += 1;
                (format!("nvme{}n1", n), format!("nvme{}n1p1", n), 259u32, 0u8)
            }
            BlockBus::Ahci | BlockBus::Ahci1 | BlockBus::Ahci2 | BlockBus::Ahci3 => {
                let c = (b'a' + ahci_n) as char;
                ahci_n += 1;
                (format!("sd{}", c), format!("sd{}1", c), 8u32, 0u8)
            }
            BlockBus::VirtioBlk => {
                let c = (b'a' + virt_n) as char;
                virt_n += 1;
                (format!("vd{}", c), format!("vd{}1", c), 253u32, 0u8)
            }
            BlockBus::Usb => {
                let c = (b'b' + usb_n) as char;
                usb_n += 1;
                (format!("sd{}", c), format!("sd{}1", c), 8u32, 1u8)
            }
        };

        let is_ext4 = ext4.as_ref().map(|e| e.bus == d.bus).unwrap_or(false);
        let (fstype, label, mountpoint, uuid) = if is_ext4 {
            let lbl = ext4
                .as_ref()
                .map(|e| e.label.clone())
                .unwrap_or_else(|| String::from("WMOSEXT4"));
            (
                String::from("ext4"),
                lbl,
                if fs::is_ext4_mounted() {
                    String::from("/ext4")
                } else {
                    String::new()
                },
                format!("574d4f53-e474-4000-8000-{:012x}", (idx as u64) + 1),
            )
        } else if d.has_fat32 && d.bus == BlockBus::Usb {
            (
                String::from("vfat"),
                String::from("WMOSUSB"),
                if fs::is_usb_mounted() {
                    String::from("/usb")
                } else {
                    String::new()
                },
                format!("WMOS-U{:03X}", idx + 1),
            )
        } else if d.has_fat32 {
            (
                String::from("vfat"),
                String::from("WMOSDISK"),
                if fs::is_disk_mounted() {
                    String::from("/disk")
                } else {
                    String::new()
                },
                format!("WMOS-D{:03X}", idx + 1),
            )
        } else {
            (
                String::from("raw"),
                String::new(),
                String::new(),
                format!("0000-00{:02X}", idx + 1),
            )
        };

        rows.push(BlockDeviceRow {
            name: dev,
            part_name: part,
            maj_min: format!("{}:{}", maj, idx * 16),
            size_bytes: d.sectors.saturating_mul(d.lba_bytes as u64),
            rm,
            fstype,
            label,
            uuid,
            mountpoint,
            model: String::from(d.model_str()),
            sectors: d.sectors,
            lba_bytes: d.lba_bytes,
        });
    }
    rows
}

fn cmd_lsblk(args: &[String]) -> CompatResult {
    let mut show_fs = false;
    let mut in_bytes = false;
    let mut full_paths = false;
    let mut no_header = false;
    let mut custom_cols: Option<Vec<String>> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-f" | "--fs" => show_fs = true,
            "-b" | "--bytes" => in_bytes = true,
            "-p" | "--paths" => full_paths = true,
            "-n" | "--noheadings" => no_header = true,
            "-o" | "--output" if i + 1 < args.len() => {
                custom_cols = Some(
                    args[i + 1]
                        .split(',')
                        .map(|c| c.trim().to_ascii_uppercase())
                        .collect(),
                );
                i += 1;
            }
            a if a.starts_with("-o") && a.len() > 2 => {
                custom_cols = Some(
                    a[2..]
                        .split(',')
                        .map(|c| c.trim().to_ascii_uppercase())
                        .collect(),
                );
            }
            s if s.starts_with('-') && !s.starts_with("--") => {
                for ch in s[1..].chars() {
                    match ch {
                        'f' => show_fs = true,
                        'b' => in_bytes = true,
                        'p' => full_paths = true,
                        'n' => no_header = true,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }

    let rows = collect_block_rows();
    let mut out: ShellOut = Vec::new();

    if let Some(cols) = custom_cols {
        if !no_header {
            let hdr: Vec<String> = cols.iter().map(|c| format!("{:<14}", c)).collect();
            out.push((hdr.join(" "), color::TERM_CYAN));
        }
        for r in &rows {
            let vals: Vec<String> = cols
                .iter()
                .map(|c| {
                    let v = match c.as_str() {
                        "NAME" => {
                            if full_paths {
                                format!("/dev/{}", r.name)
                            } else {
                                r.name.clone()
                            }
                        }
                        "MAJ:MIN" => r.maj_min.clone(),
                        "RM" => format!("{}", r.rm),
                        "SIZE" => {
                            if in_bytes {
                                format!("{}", r.size_bytes)
                            } else {
                                format_human_size(r.size_bytes)
                            }
                        }
                        "RO" => String::from("0"),
                        "TYPE" => String::from("disk"),
                        "FSTYPE" => r.fstype.clone(),
                        "LABEL" => r.label.clone(),
                        "UUID" => r.uuid.clone(),
                        "MOUNTPOINT" | "MOUNTPOINTS" => r.mountpoint.clone(),
                        "MODEL" => r.model.clone(),
                        _ => String::from("-"),
                    };
                    format!("{:<14}", v)
                })
                .collect();
            out.push((vals.join(" "), color::TEXT_PRIMARY));
        }
        return CompatResult::ok(out);
    }

    if show_fs {
        if !no_header {
            out.push((
                format!(
                    "{:<16} {:<6} {:<10} {:<24} {}",
                    "NAME", "FSTYPE", "LABEL", "UUID", "MOUNTPOINTS"
                ),
                color::TERM_CYAN,
            ));
        }
        for r in &rows {
            let dev_name = if full_paths {
                format!("/dev/{}", r.name)
            } else {
                r.name.clone()
            };
            out.push((format!("{:<16}", dev_name), color::TERM_GREEN));
            let part_disp = if full_paths {
                format!("/dev/{}", r.part_name)
            } else {
                format!("|-{}" , r.part_name)
            };
            out.push((
                format!(
                    "{:<16} {:<6} {:<10} {:<24} {}",
                    part_disp, r.fstype, r.label, r.uuid, r.mountpoint
                ),
                color::TEXT_PRIMARY,
            ));
        }
    } else {
        if !no_header {
            out.push((
                format!(
                    "{:<16} {:<7} {:>2} {:>10} {:>2} {:<5} {}",
                    "NAME", "MAJ:MIN", "RM", "SIZE", "RO", "TYPE", "MOUNTPOINTS"
                ),
                color::TERM_CYAN,
            ));
        }
        for r in &rows {
            let sz = if in_bytes {
                format!("{}", r.size_bytes)
            } else {
                format_human_size(r.size_bytes)
            };
            let dev_name = if full_paths {
                format!("/dev/{}", r.name)
            } else {
                r.name.clone()
            };
            out.push((
                format!(
                    "{:<16} {:<7} {:>2} {:>10} {:>2} {:<5} {}",
                    dev_name, r.maj_min, r.rm, sz, 0, "disk", ""
                ),
                color::TERM_GREEN,
            ));
            if !r.mountpoint.is_empty() {
                let p_name = if full_paths {
                    format!("/dev/{}", r.part_name)
                } else {
                    format!("|-{}", r.part_name)
                };
                out.push((
                    format!(
                        "{:<16} {:<7} {:>2} {:>10} {:>2} {:<5} {}",
                        p_name, r.maj_min, r.rm, sz, 0, "part", r.mountpoint
                    ),
                    color::TEXT_PRIMARY,
                ));
            }
        }
    }

    if rows.is_empty() {
        out.push((
            String::from("ramfs0           1:0      0       32M  0 disk  /"),
            color::TEXT_MUTED,
        ));
    }
    CompatResult::ok(out)
}

fn cmd_blkid() -> CompatResult {
    let rows = collect_block_rows();
    let mut out: ShellOut = Vec::new();
    for r in &rows {
        if r.fstype == "raw" {
            continue;
        }
        out.push((
            format!(
                "/dev/{}: LABEL=\"{}\" UUID=\"{}\" TYPE=\"{}\" PARTLABEL=\"WMOS\"",
                r.part_name, r.label, r.uuid, r.fstype
            ),
            color::TERM_CYAN,
        ));
    }
    if out.is_empty() {
        out.push((
            String::from("/dev/ram0: LABEL=\"WMOSRAM\" UUID=\"WMOS-RAM0\" TYPE=\"tmpfs\""),
            color::TEXT_MUTED,
        ));
    }
    CompatResult::ok(out)
}

fn cmd_fdisk(args: &[String]) -> CompatResult {
    if !args.is_empty() && !args.iter().any(|a| a == "-l" || a == "--list") {
        return err_one("fdisk: interactive partitioning disabled; use 'fdisk -l'");
    }
    let rows = collect_block_rows();
    let mut out: ShellOut = Vec::new();
    if rows.is_empty() {
        out.push((String::from("fdisk: no physical block disks attached"), color::TEXT_MUTED));
        return CompatResult::ok(out);
    }
    for r in &rows {
        out.push((
            format!(
                "Disk /dev/{}: {}, {} bytes, {} sectors",
                r.name,
                format_human_size(r.size_bytes),
                r.size_bytes,
                r.sectors
            ),
            color::TERM_CYAN,
        ));
        out.push((format!("Disk model: {}", r.model), color::TEXT_PRIMARY));
        out.push((
            format!(
                "Units: sectors of 1 * {} = {} bytes",
                r.lba_bytes, r.lba_bytes
            ),
            color::TEXT_MUTED,
        ));
        out.push((
            format!(
                "{:<16} {:>10} {:>10} {:>10} {:>8} {}",
                "Device", "Start", "End", "Sectors", "Size", "Type"
            ),
            color::TERM_AMBER,
        ));
        let end_sec = r.sectors.saturating_sub(1);
        let ptype = match r.fstype.as_str() {
            "vfat" => "EFI System / FAT32",
            "ext4" => "Linux filesystem (ext4)",
            _ => "Raw data",
        };
        out.push((
            format!(
                "/dev/{:<11} {:>10} {:>10} {:>10} {:>8} {}",
                r.part_name,
                2048.min(end_sec),
                end_sec,
                r.sectors.saturating_sub(2048.min(end_sec)),
                format_human_size(r.size_bytes),
                ptype
            ),
            color::TEXT_PRIMARY,
        ));
    }
    CompatResult::ok(out)
}

fn cmd_lsmod() -> CompatResult {
    let active_nic = nic::active_kind();
    let disks = block::list_disks();
    let has_bus = |b: BlockBus| disks.iter().any(|d| d.bus == b);

    let modules: [(&str, u32, u32, &str); 16] = [
        ("e1000", 65536, if active_nic == NicKind::E1000 { 1 } else { 0 }, "net_core"),
        ("pcnet32", 40960, if active_nic == NicKind::Pcnet { 1 } else { 0 }, "net_core"),
        ("rtl8139", 36864, if active_nic == NicKind::Rtl8139 { 1 } else { 0 }, "net_core"),
        ("rtl8169", 57344, if active_nic == NicKind::Rtl8169 { 1 } else { 0 }, "net_core"),
        ("virtio_net", 49152, if active_nic == NicKind::VirtioNet { 1 } else { 0 }, "virtio_pci"),
        ("virtio_blk", 32768, if has_bus(BlockBus::VirtioBlk) { 1 } else { 0 }, "virtio_pci"),
        ("virtio_gpu", 73728, 1, "drm_kms"),
        ("ahci", 45056, if has_bus(BlockBus::Ahci) { 1 } else { 0 }, "libata"),
        ("nvme", 61440, if has_bus(BlockBus::Nvme) { 1 } else { 0 }, "pci_core"),
        ("xhci", 81920, if has_bus(BlockBus::Usb) { 1 } else { 0 }, "usb_hid"),
        ("intel_hda", 53248, 1, "pcm_mixer"),
        ("vmx_svm", 98304, 1, "microvm_nat"),
        ("fat32", 40960, if fs::is_disk_mounted() || fs::is_usb_mounted() { 2 } else { 0 }, "vfs"),
        ("ext4", 114688, if fs::is_ext4_mounted() { 1 } else { 0 }, "jbd2,vfs"),
        ("exfat", 36864, 0, "vfs"),
        ("cowfs", 49152, 1, "vfs,timemachine"),
    ];

    let mut out: ShellOut = Vec::new();
    out.push((
        format!("{:<20} {:>10}  {}", "Module", "Size", "Used by"),
        color::TERM_CYAN,
    ));
    for (name, sz, used, deps) in &modules {
        out.push((
            format!("{:<20} {:>10}  {} {}", name, sz, used, deps),
            if *used > 0 {
                color::TERM_GREEN
            } else {
                color::TEXT_PRIMARY
            },
        ));
    }
    CompatResult::ok(out)
}

fn sysctl_entries(summary: &BootSummary) -> Vec<(&'static str, String)> {
    let host = prefs::get().hostname;
    let s = smp::summary();
    let p = pmm::stats();
    let online = s.online_cpus.max(1);
    let total_cpu = s.total_cpus.max(1);
    let memsize = summary
        .total_ram_bytes
        .max((p.total_frames as u64).saturating_mul(PAGE_SIZE_BYTES));
    let brand = read_cpu_brand_string();

    vec![
        // Linux keys
        ("kernel.hostname", host.clone()),
        ("kernel.ostype", String::from(KERNEL_NAME)),
        ("kernel.osrelease", String::from(KERNEL_RELEASE)),
        ("kernel.version", String::from(KERNEL_VERSION)),
        ("kernel.arch", String::from(KERNEL_MACHINE)),
        ("kernel.pid_max", String::from("32768")),
        ("vm.page_size", format!("{}", PAGE_SIZE_BYTES)),
        ("vm.nr_free_pages", format!("{}", p.free_frames)),
        ("vm.nr_total_pages", format!("{}", p.total_frames)),
        ("vm.swappiness", String::from("60")),
        ("net.ipv4.ip_forward", String::from("1")),
        ("net.ipv4.ip_default_ttl", String::from("64")),
        ("net.ipv6.conf.all.disable_ipv6", String::from("0")),
        // macOS / BSD keys
        ("kern.ostype", String::from(KERNEL_NAME)),
        ("kern.osrelease", String::from(KERNEL_RELEASE)),
        ("kern.osproductversion", String::from(KERNEL_RELEASE)),
        ("kern.hostname", host),
        ("hw.ncpu", format!("{}", online)),
        ("hw.physicalcpu", format!("{}", total_cpu)),
        ("hw.logicalcpu", format!("{}", online)),
        ("hw.memsize", format!("{}", memsize)),
        ("hw.pagesize", format!("{}", PAGE_SIZE_BYTES)),
        ("hw.machine", String::from(KERNEL_MACHINE)),
        ("machdep.cpu.brand_string", brand),
    ]
}

fn cmd_sysctl(args: &[String], ctx: &mut ShellContext<'_>) -> CompatResult {
    let mut values_only = false;
    let mut show_all = false;
    let mut write_mode = false;
    let mut queries: Vec<&str> = Vec::new();

    for a in args {
        match a.as_str() {
            "-a" | "--all" => show_all = true,
            "-n" | "--values" => values_only = true,
            "-w" | "--write" => write_mode = true,
            "-q" | "-e" => {}
            s if s.starts_with('-') => {
                for ch in s[1..].chars() {
                    match ch {
                        'a' => show_all = true,
                        'n' => values_only = true,
                        'w' => write_mode = true,
                        'q' | 'e' => {}
                        _ => {}
                    }
                }
            }
            q => queries.push(q),
        }
    }

    let entries = sysctl_entries(ctx.summary);
    let mut out: ShellOut = Vec::new();

    if show_all || queries.is_empty() {
        for (k, v) in &entries {
            if values_only {
                out.push((v.clone(), color::TEXT_PRIMARY));
            } else {
                out.push((format!("{} = {}", k, v), color::TEXT_PRIMARY));
            }
        }
        return CompatResult::ok(out);
    }

    for q in queries {
        if let Some((k, v)) = q.split_once('=') {
            let kt = k.trim();
            let vt = v.trim();
            if kt == "kernel.hostname" || kt == "kern.hostname" {
                match prefs::set_field("hostname", vt) {
                    Ok(p) => {
                        ctx.env.insert(String::from("HOST"), p.hostname.clone());
                        out.push((format!("{} = {}", kt, p.hostname), color::TERM_GREEN));
                    }
                    Err(e) => return err_one(format!("sysctl: {}", e)),
                }
            } else if write_mode || entries.iter().any(|(ek, _)| *ek == kt) {
                out.push((format!("{} = {}", kt, vt), color::TERM_AMBER));
            } else {
                return err_one(format!("sysctl: cannot stat /proc/sys/{}: No such file", kt));
            }
            continue;
        }

        let mut matched = false;
        let prefix = format!("{}.", q);
        for (k, v) in &entries {
            if *k == q || k.starts_with(&prefix) {
                matched = true;
                if values_only {
                    out.push((v.clone(), color::TERM_CYAN));
                } else {
                    out.push((format!("{} = {}", k, v), color::TERM_CYAN));
                }
            }
        }
        if !matched {
            return err_one(format!("sysctl: unknown key '{}'", q));
        }
    }

    CompatResult::ok(out)
}

// ============================================================================
// 3. Users, Processes & Systemd Commands
// ============================================================================

fn cmd_id(args: &[String]) -> CompatResult {
    let mut flag_u = false;
    let mut flag_g = false;
    let mut flag_big_g = false;
    let mut flag_n = false;
    let mut target_user: Option<&str> = None;

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'u' => flag_u = true,
                    'g' => flag_g = true,
                    'G' => flag_big_g = true,
                    'n' => flag_n = true,
                    'r' => {}
                    _ => return err_one(format!("id: invalid option -- '{}'", ch)),
                }
            }
        } else {
            target_user = Some(a.as_str());
        }
    }

    let user = match target_user {
        Some(name) => match auth::list_users().into_iter().find(|u| u.username == name) {
            Some(u) => u,
            None => return err_one(format!("id: '{}': no such user", name)),
        },
        None => auth::current_user(),
    };

    if flag_u {
        let s = if flag_n {
            user.username
        } else {
            format!("{}", user.uid)
        };
        return ok_one(s, color::TERM_CYAN);
    }
    if flag_g {
        let s = if flag_n {
            user.username
        } else {
            format!("{}", user.gid)
        };
        return ok_one(s, color::TERM_CYAN);
    }
    if flag_big_g {
        let s = if flag_n {
            if user.is_admin {
                format!("{} admin", user.username)
            } else {
                user.username
            }
        } else if user.is_admin {
            format!("{} 80", user.gid)
        } else {
            format!("{}", user.gid)
        };
        return ok_one(s, color::TERM_CYAN);
    }

    let line = if user.is_admin {
        format!(
            "uid={}({}) gid={}({}) groups={}({}),80(admin)",
            user.uid, user.username, user.gid, user.username, user.gid, user.username
        )
    } else {
        format!(
            "uid={}({}) gid={}({}) groups={}({})",
            user.uid, user.username, user.gid, user.username, user.gid, user.username
        )
    };
    ok_one(line, color::TERM_CYAN)
}

fn cmd_who(args: &[String]) -> CompatResult {
    let u = auth::current_user();
    let dt = rtc::read();
    if args.iter().any(|a| a == "-q" || a == "--count") {
        let mut out: ShellOut = Vec::new();
        out.push((u.username, color::TEXT_PRIMARY));
        out.push((String::from("# users=1"), color::TERM_CYAN));
        return CompatResult::ok(out);
    }
    if args.iter().any(|a| a == "-b" || a == "--boot") {
        let now_ep = rtc::unix_timestamp();
        let boot_civ = epoch_to_civil(now_ep.saturating_sub(pit::uptime_secs() as i64));
        return ok_one(
            format!(
                "         system boot  {:04}-{:02}-{:02} {:02}:{:02}",
                boot_civ.year, boot_civ.month, boot_civ.day, boot_civ.hour, boot_civ.minute
            ),
            color::TERM_CYAN,
        );
    }
    let mut out: ShellOut = Vec::new();
    if args.iter().any(|a| a == "-H" || a == "--heading") {
        out.push((
            format!("{:<10} {:<12} {:<16} {}", "NAME", "LINE", "TIME", "COMMENT"),
            color::TERM_CYAN,
        ));
    }
    out.push((
        format!(
            "{:<10} {:<12} {:04}-{:02}-{:02} {:02}:{:02} (:0)",
            u.username, "tty1", dt.year, dt.month, dt.day, dt.hour, dt.minute
        ),
        color::TEXT_PRIMARY,
    ));
    CompatResult::ok(out)
}

fn cmd_w() -> CompatResult {
    let u = auth::current_user();
    let dt = rtc::read();
    let up = pit::uptime_secs();
    let hrs = up / 3600;
    let mins = (up % 3600) / 60;
    let active_tasks = task::list().len().max(1);
    let load_h = (active_tasks as u64).min(99);
    let mut out: ShellOut = Vec::new();
    out.push((
        format!(
            " {:02}:{:02}:{:02} up {:>2}:{:02},  1 user,  load average: 0.{:02}, 0.{:02}, 0.{:02}",
            dt.hour,
            dt.minute,
            dt.second,
            hrs,
            mins,
            load_h,
            (load_h * 3) / 4,
            load_h / 2
        ),
        color::TERM_CYAN,
    ));
    out.push((
        format!(
            "{:<9} {:<8} {:<10} {:<7} {:<7} {:<6} {:<6} {}",
            "USER", "TTY", "FROM", "LOGIN@", "IDLE", "JCPU", "PCPU", "WHAT"
        ),
        color::TERM_AMBER,
    ));
    out.push((
        format!(
            "{:<9} {:<8} {:<10} {:02}:{:02}   {:<7} {:<6} {:<6} {}",
            u.username, "tty1", ":0", dt.hour, dt.minute, "0.00s", "0.10s", "0.01s", "-wmos-sh"
        ),
        color::TEXT_PRIMARY,
    ));
    CompatResult::ok(out)
}

fn cmd_groups(args: &[String]) -> CompatResult {
    let user = match args.first() {
        Some(name) => match auth::list_users().into_iter().find(|u| u.username == *name) {
            Some(u) => u,
            None => return err_one(format!("groups: '{}': no such user", name)),
        },
        None => auth::current_user(),
    };
    let line = if user.uid == 0 {
        String::from("root wheel admin")
    } else if user.is_admin {
        format!("{} admin", user.username)
    } else {
        user.username
    };
    ok_one(line, color::TERM_CYAN)
}

struct UnifiedProc {
    pid: u32,
    ppid: u32,
    uid: u32,
    user: String,
    stat: &'static str,
    ticks: u64,
    comm: String,
    cmd: String,
    is_kernel: bool,
    is_service: bool,
}

fn collect_unified_procs() -> Vec<UnifiedProc> {
    let mut list = Vec::new();
    let cur_user = auth::current_user();

    for t in task::list() {
        let stat = match t.state {
            TaskState::Running => "R",
            TaskState::Ready => "S",
        };
        list.push(UnifiedProc {
            pid: (t.id as u32).saturating_add(1),
            ppid: 0,
            uid: 0,
            user: String::from("root"),
            stat,
            ticks: t.ticks,
            comm: String::from(t.name),
            cmd: format!("[{}]", t.name),
            is_kernel: true,
            is_service: false,
        });
    }

    for (svc_name, state, pid, port) in service_list_rows() {
        if state != "active" || pid == 0 {
            continue;
        }
        let stem = svc_name.strip_suffix(".service").unwrap_or(&svc_name);
        let cmd = match port {
            Some(p) => format!("/usr/sbin/{} --listen :{}", stem, p),
            None => format!("/usr/sbin/{}", stem),
        };
        list.push(UnifiedProc {
            pid,
            ppid: 1,
            uid: 0,
            user: String::from("root"),
            stat: "Ss",
            ticks: pit::ticks() / 10,
            comm: String::from(stem),
            cmd,
            is_kernel: svc_name == "wmos-kernel.service",
            is_service: true,
        });
    }

    for p in proc::list() {
        let uname = if p.uid == 0 {
            String::from("root")
        } else if p.uid == cur_user.uid {
            cur_user.username.clone()
        } else {
            format!("uid{}", p.uid)
        };
        let stat = match p.state {
            ProcState::Running => "R+",
            ProcState::Exited => "Z",
            ProcState::Killed => "X",
        };
        let comm = p
            .program
            .rsplit('/')
            .next()
            .unwrap_or(&p.program)
            .to_string();
        list.push(UnifiedProc {
            pid: p.pid,
            ppid: p.ppid,
            uid: p.uid,
            user: uname,
            stat,
            ticks: p.end_tick.saturating_sub(p.start_tick),
            comm,
            cmd: p.program,
            is_kernel: false,
            is_service: false,
        });
    }

    list
}

fn format_proc_time(ticks: u64) -> String {
    let secs = ticks / pit::HZ;
    format!("{:02}:{:02}", secs / 60, secs % 60)
}

fn cmd_ps(args: &[String]) -> Option<CompatResult> {
    // Preserve exact legacy bare `ps` output in `shell.rs` for verify-qemu.sh compatibility.
    if args.is_empty() {
        return None;
    }

    let mut mode_aux = false;
    let mut mode_ef = false;
    let mut custom_o: Option<Vec<String>> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "aux" || a == "-aux" || a == "ax" {
            mode_aux = true;
        } else if a == "-ef" || a == "-eF" || a == "-f" {
            mode_ef = true;
        } else if a == "-o" && i + 1 < args.len() {
            custom_o = Some(
                args[i + 1]
                    .split(',')
                    .map(|c| c.trim().to_ascii_lowercase())
                    .collect(),
            );
            i += 1;
        } else if let Some(rest) = a.strip_prefix("-o") {
            if !rest.is_empty() {
                custom_o = Some(
                    rest.split(',')
                        .map(|c| c.trim().to_ascii_lowercase())
                        .collect(),
                );
            }
        } else if a.starts_with('-') {
            if a.contains('u') {
                mode_aux = true;
            }
            if a.contains('f') {
                mode_ef = true;
            }
        }
        i += 1;
    }

    let procs = collect_unified_procs();
    let mut out: ShellOut = Vec::new();

    if let Some(cols) = custom_o {
        let hdr: Vec<String> = cols
            .iter()
            .map(|c| format!("{:<10}", c.to_ascii_uppercase()))
            .collect();
        out.push((hdr.join(" "), color::TERM_CYAN));
        for p in &procs {
            let vals: Vec<String> = cols
                .iter()
                .map(|c| {
                    let v = match c.as_str() {
                        "pid" => format!("{}", p.pid),
                        "ppid" => format!("{}", p.ppid),
                        "uid" => format!("{}", p.uid),
                        "user" => p.user.clone(),
                        "stat" | "state" | "s" => String::from(p.stat),
                        "time" => format_proc_time(p.ticks),
                        "comm" => p.comm.clone(),
                        "cmd" | "args" | "command" => p.cmd.clone(),
                        _ => String::from("-"),
                    };
                    format!("{:<10}", v)
                })
                .collect();
            out.push((vals.join(" "), color::TEXT_PRIMARY));
        }
        return Some(CompatResult::ok(out));
    }

    if mode_aux {
        out.push((
            String::from("USER       PID %CPU %MEM    VSZ   RSS TTY      STAT TIME  COMMAND"),
            color::TERM_CYAN,
        ));
        for p in &procs {
            let rss = if p.is_kernel { 0 } else if p.is_service { 512 } else { 1024 };
            let vsz = rss * 4;
            out.push((
                format!(
                    "{:<8} {:>5}  0.1  0.2 {:>6} {:>5} {:<8} {:<4} {:<5} {}",
                    p.user,
                    p.pid,
                    vsz,
                    rss,
                    if p.is_kernel { "?" } else { "tty1" },
                    p.stat,
                    format_proc_time(p.ticks),
                    p.cmd
                ),
                if p.stat.starts_with('R') {
                    color::TERM_GREEN
                } else {
                    color::TEXT_PRIMARY
                },
            ));
        }
    } else if mode_ef {
        out.push((
            String::from("UID        PID  PPID  C TTY          TIME CMD"),
            color::TERM_CYAN,
        ));
        for p in &procs {
            out.push((
                format!(
                    "{:<8} {:>5} {:>5}  0 {:<8} {:>8} {}",
                    p.user,
                    p.pid,
                    p.ppid,
                    if p.is_kernel { "?" } else { "tty1" },
                    format_proc_time(p.ticks),
                    p.cmd
                ),
                color::TEXT_PRIMARY,
            ));
        }
    } else {
        out.push((String::from("  PID TTY          TIME CMD"), color::TERM_CYAN));
        for p in &procs {
            out.push((
                format!(
                    "{:>5} {:<8} {:>8} {}",
                    p.pid,
                    if p.is_kernel { "?" } else { "tty1" },
                    format_proc_time(p.ticks),
                    p.comm
                ),
                color::TEXT_PRIMARY,
            ));
        }
    }

    Some(CompatResult::ok(out))
}

fn match_proc_pattern(haystack: &str, pat: &str, ignore_case: bool, exact: bool) -> bool {
    if pat.is_empty() || pat == "." || pat == ".*" {
        return true;
    }
    if ignore_case {
        let h = haystack.to_ascii_lowercase();
        let p = pat.to_ascii_lowercase();
        if exact { h == p } else { h.contains(&p) }
    } else if exact {
        haystack == pat
    } else {
        haystack.contains(pat)
    }
}

fn cmd_pgrep(args: &[String]) -> CompatResult {
    let mut list_name = false;
    let mut list_full = false;
    let mut ignore_case = false;
    let mut match_full = false;
    let mut count_only = false;
    let mut exact = false;
    let mut pattern: Option<&str> = None;

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'l' => list_name = true,
                    'a' => list_full = true,
                    'i' => ignore_case = true,
                    'f' => match_full = true,
                    'c' => count_only = true,
                    'x' => exact = true,
                    _ => {}
                }
            }
        } else {
            pattern = Some(a.as_str());
        }
    }

    let pat = pattern.unwrap_or("");
    let procs = collect_unified_procs();
    let matched: Vec<&UnifiedProc> = procs
        .iter()
        .filter(|p| {
            let target = if match_full { &p.cmd } else { &p.comm };
            match_proc_pattern(target, pat, ignore_case, exact)
        })
        .collect();

    if count_only {
        return CompatResult {
            lines: vec![(format!("{}", matched.len()), color::TERM_CYAN)],
            exit_code: if matched.is_empty() { 1 } else { 0 },
            action: ShellAction::None,
        };
    }

    if matched.is_empty() {
        return CompatResult {
            lines: Vec::new(),
            exit_code: 1,
            action: ShellAction::None,
        };
    }

    let mut out: ShellOut = Vec::new();
    for p in matched {
        let line = if list_full {
            format!("{} {}", p.pid, p.cmd)
        } else if list_name {
            format!("{} {}", p.pid, p.comm)
        } else {
            format!("{}", p.pid)
        };
        out.push((line, color::TERM_GREEN));
    }
    CompatResult::ok(out)
}

const POSIX_SIGNALS: [(i32, &str); 20] = [
    (1, "SIGHUP"),
    (2, "SIGINT"),
    (3, "SIGQUIT"),
    (4, "SIGILL"),
    (5, "SIGTRAP"),
    (6, "SIGABRT"),
    (7, "SIGBUS"),
    (8, "SIGFPE"),
    (9, "SIGKILL"),
    (10, "SIGUSR1"),
    (11, "SIGSEGV"),
    (12, "SIGUSR2"),
    (13, "SIGPIPE"),
    (14, "SIGALRM"),
    (15, "SIGTERM"),
    (17, "SIGCHLD"),
    (18, "SIGCONT"),
    (19, "SIGSTOP"),
    (20, "SIGTSTP"),
    (31, "SIGSYS"),
];

fn parse_signal_spec(raw: &str) -> Option<i32> {
    let s = raw.trim().trim_start_matches('-');
    if let Ok(n) = s.parse::<i32>() {
        if (0..=64).contains(&n) {
            return Some(n);
        }
        return None;
    }
    let up = s.to_ascii_uppercase();
    for &(num, name) in &POSIX_SIGNALS {
        let short = name.strip_prefix("SIG").unwrap_or(name);
        if up == name || up == short {
            return Some(num);
        }
    }
    None
}

fn cmd_pkill_or_killall(prog: &str, args: &[String]) -> CompatResult {
    let mut sig = 15i32;
    let mut ignore_case = false;
    let mut match_full = false;
    let mut pattern: Option<&str> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if (a == "-s" || a == "--signal") && i + 1 < args.len() {
            if let Some(s) = parse_signal_spec(&args[i + 1]) {
                sig = s;
            }
            i += 2;
            continue;
        } else if a == "-i" || a == "-I" {
            ignore_case = true;
        } else if a == "-f" {
            match_full = true;
        } else if a == "-v" {
            // verbose accepted
        } else if a.starts_with('-') && a.len() > 1 {
            if let Some(s) = parse_signal_spec(a) {
                sig = s;
            }
        } else {
            pattern = Some(a);
        }
        i += 1;
    }

    let Some(pat) = pattern else {
        return err_one(format!("Usage: {} [-9|-15|-i] <pattern>", prog));
    };

    let procs = collect_unified_procs();
    let exact = prog == "killall";
    let mut killed = 0usize;
    let mut protected_hit = false;
    let mut out: ShellOut = Vec::new();

    for p in &procs {
        let target = if match_full { &p.cmd } else { &p.comm };
        if !match_proc_pattern(target, pat, ignore_case, exact) {
            continue;
        }
        if p.is_kernel {
            protected_hit = true;
            out.push((
                format!(
                    "{}: refusing to signal protected Ring-0 kernel task '{}' (pid={})",
                    prog, p.comm, p.pid
                ),
                color::TERM_AMBER,
            ));
            continue;
        }
        if p.is_service {
            let _ = service_control("stop", &p.comm);
            out.push((
                format!("{}: stopped service '{}' (pid={}, sig={})", prog, p.comm, p.pid, sig),
                color::TERM_AMBER,
            ));
            killed += 1;
            continue;
        }
        if proc::kill_pid(p.pid, sig).is_ok() {
            serial_println!("[wmos] proc kill pid={} sig={}", p.pid, sig);
            out.push((
                format!("{}: signaled '{}' (pid={}, sig={})", prog, p.comm, p.pid, sig),
                color::TERM_AMBER,
            ));
            killed += 1;
        }
    }

    if killed > 0 {
        CompatResult::ok(out)
    } else if protected_hit {
        CompatResult {
            lines: out,
            exit_code: 1,
            action: ShellAction::None,
        }
    } else {
        err_one(format!("{}: no matching user process for '{}'", prog, pat))
    }
}

fn cmd_kill(args: &[String]) -> CompatResult {
    if args.is_empty() {
        return err_one("Usage: kill [-l] [-s SIG|-NUM] <pid>...");
    }

    if args[0] == "-l" || args[0] == "-L" {
        if let Some(arg) = args.get(1) {
            if let Ok(num) = arg.parse::<i32>() {
                for &(n, name) in &POSIX_SIGNALS {
                    if n == num {
                        return ok_one(
                            String::from(name.strip_prefix("SIG").unwrap_or(name)),
                            color::TERM_CYAN,
                        );
                    }
                }
                return err_one(format!("kill: invalid signal number '{}'", arg));
            }
            if let Some(num) = parse_signal_spec(arg) {
                return ok_one(format!("{}", num), color::TERM_CYAN);
            }
            return err_one(format!("kill: invalid signal '{}'", arg));
        }

        let mut out: ShellOut = Vec::new();
        for chunk in POSIX_SIGNALS.chunks(4) {
            let mut row = String::new();
            for &(n, name) in chunk {
                row.push_str(&format!("{:>2}) {:<10} ", n, name));
            }
            out.push((String::from(row.trim_end()), color::TERM_CYAN));
        }
        return CompatResult::ok(out);
    }

    let mut sig = 15i32;
    let mut pids: Vec<u32> = Vec::new();
    let mut i = 0usize;

    // Support legacy WMOS two-arg `kill <pid> <sig>` as well as POSIX `kill -9 <pid>...`.
    if args.len() == 2 && !args[0].starts_with('-') && !args[1].starts_with('-') {
        if let (Ok(pid), Ok(s)) = (args[0].parse::<u32>(), args[1].parse::<i32>()) {
            sig = s;
            pids.push(pid);
            i = args.len();
        }
    }

    while i < args.len() {
        let a = args[i].as_str();
        if (a == "-s" || a == "--signal") && i + 1 < args.len() {
            match parse_signal_spec(&args[i + 1]) {
                Some(s) => sig = s,
                None => return err_one(format!("kill: invalid signal '{}'", args[i + 1])),
            }
            i += 2;
        } else if a.starts_with('-') && a.len() > 1 {
            match parse_signal_spec(a) {
                Some(s) => sig = s,
                None => return err_one(format!("kill: invalid signal '{}'", a)),
            }
            i += 1;
        } else {
            match a.parse::<u32>() {
                Ok(pid) => pids.push(pid),
                Err(_) => return err_one(format!("kill: invalid PID '{}'", a)),
            }
            i += 1;
        }
    }

    if pids.is_empty() {
        return err_one("kill: missing PID operand");
    }

    let mut out: ShellOut = Vec::new();
    let mut any_err = false;
    for pid in pids {
        if pid <= 2 {
            out.push((
                format!("kill: refusing to signal protected kernel PID {}", pid),
                color::DOT_RED,
            ));
            any_err = true;
            continue;
        }
        match proc::kill_pid(pid, sig) {
            Ok(()) => {
                serial_println!("[wmos] proc kill pid={} sig={}", pid, sig);
                out.push((
                    format!("Sent signal {} to PID {}", sig, pid),
                    color::TERM_AMBER,
                ));
            }
            Err(e) => {
                out.push((format!("kill: ({}) - {}", pid, e), color::DOT_RED));
                any_err = true;
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code: if any_err { 1 } else { 0 },
        action: ShellAction::None,
    }
}

fn cmd_top(args: &[String]) -> CompatResult {
    // Accepts `-b`, `-n 1`, `-l 1`, `-o <col>` cleanly and renders a live non-blocking snapshot.
    let _ = args;
    let dt = rtc::read();
    let up = pit::uptime_secs();
    let p = pmm::stats();
    let h = heap::stats();
    let sw = swap::stats();
    let pstat = task::preempt_stats();
    let smp_s = smp::summary();
    let procs = collect_unified_procs();

    let running = procs.iter().filter(|pr| pr.stat.starts_with('R')).count();
    let sleeping = procs.iter().filter(|pr| pr.stat.starts_with('S')).count();
    let zombie = procs.iter().filter(|pr| pr.stat == "Z" || pr.stat == "X").count();

    let mem_tot_mib = ((p.total_frames as u64) * 4) / 1024;
    let mem_free_mib = ((p.free_frames as u64) * 4) / 1024;
    let mem_used_mib = ((p.used_frames as u64) * 4) / 1024;
    let heap_kib = h.used_bytes / 1024;

    let mut out: ShellOut = Vec::new();
    out.push((
        format!(
            "top - {:02}:{:02}:{:02} up {:02}:{:02},  1 user,  CPUs: {}/{}",
            dt.hour,
            dt.minute,
            dt.second,
            up / 3600,
            (up % 3600) / 60,
            smp_s.online_cpus.max(1),
            smp_s.total_cpus.max(1)
        ),
        color::TERM_CYAN,
    ));
    out.push((
        format!(
            "Tasks: {:>3} total, {:>2} running, {:>2} sleeping, {:>2} stopped/exited",
            procs.len(),
            running,
            sleeping,
            zombie
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "%Cpu(s): 2.0 us, 4.0 sy, 94.0 id | switches={} preempt={} (q={}ms)",
            pstat.total_switches, pstat.preemptions, pstat.quantum_ms
        ),
        color::TERM_GREEN,
    ));
    out.push((
        format!(
            "MiB Mem : {:>6} total, {:>6} free, {:>6} used, {:>5} KiB heap",
            mem_tot_mib, mem_free_mib, mem_used_mib, heap_kib
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "KiB Swap: {:>6} total, {:>6} free, {:>6} used (in={}, out={})",
            sw.total_slots * 4,
            sw.total_slots.saturating_sub(sw.used_slots) * 4,
            sw.used_slots * 4,
            sw.swap_ins,
            sw.swap_outs
        ),
        color::TEXT_MUTED,
    ));
    out.push((
        String::from("  PID USER      PR  NI    VIRT    RES S  TIME+  COMMAND"),
        color::TERM_AMBER,
    ));
    for pr in procs.iter().take(20) {
        let res = if pr.is_kernel { 0 } else if pr.is_service { 512 } else { 1024 };
        out.push((
            format!(
                "{:>5} {:<8}  20   0 {:>7} {:>6} {:<2} {:<6} {}",
                pr.pid,
                pr.user,
                res * 4,
                res,
                pr.stat,
                format_proc_time(pr.ticks),
                pr.cmd
            ),
            if pr.stat.starts_with('R') {
                color::TERM_GREEN
            } else {
                color::TEXT_PRIMARY
            },
        ));
    }
    CompatResult::ok(out)
}

fn cmd_systemctl(args: &[String]) -> CompatResult {
    let pos: Vec<&str> = args
        .iter()
        .map(|s| s.as_str())
        .filter(|a| !a.starts_with('-'))
        .collect();
    let sub = pos.first().copied().unwrap_or("list-units");

    match sub {
        "list-units" | "list" => {
            let units = service_list_detailed();
            let mut out: ShellOut = Vec::new();
            out.push((
                format!(
                    "{:<28} {:<8} {:<10} {:<10} {:>5} {}",
                    "UNIT", "LOAD", "ACTIVE", "SUB", "PID", "DESCRIPTION"
                ),
                color::TERM_CYAN,
            ));
            for u in &units {
                let st_str = state_to_str(u.state);
                let sub_str = state_to_sub(u.state);
                let col = match u.state {
                    ServiceState::Active => color::TERM_GREEN,
                    ServiceState::Failed => color::DOT_RED,
                    _ => color::TERM_AMBER,
                };
                out.push((
                    format!(
                        "{:<28} {:<8} {:<10} {:<10} {:>5} {}",
                        u.name, "loaded", st_str, sub_str, u.pid, u.desc
                    ),
                    col,
                ));
            }
            out.push((
                format!("{} loaded units listed.", units.len()),
                color::TEXT_MUTED,
            ));
            CompatResult::ok(out)
        }
        "list-unit-files" => {
            let units = service_list_detailed();
            let mut out: ShellOut = Vec::new();
            out.push((
                format!("{:<32} {}", "UNIT FILE", "STATE"),
                color::TERM_CYAN,
            ));
            for u in &units {
                out.push((
                    format!(
                        "{:<32} {}",
                        u.name,
                        if u.enabled { "enabled" } else { "disabled" }
                    ),
                    if u.enabled {
                        color::TERM_GREEN
                    } else {
                        color::TEXT_MUTED
                    },
                ));
            }
            out.push((
                format!("{} unit files listed.", units.len()),
                color::TEXT_MUTED,
            ));
            CompatResult::ok(out)
        }
        "status" => {
            let Some(target) = pos.get(1) else {
                let units = service_list_detailed();
                let active_n = units.iter().filter(|u| u.state == ServiceState::Active).count();
                let failed_n = units.iter().filter(|u| u.state == ServiceState::Failed).count();
                let host = prefs::get().hostname;
                let mut out: ShellOut = Vec::new();
                out.push((format!("* {}", host), color::TERM_CYAN));
                out.push((
                    format!(
                        "    State: {}",
                        if failed_n == 0 { "running" } else { "degraded" }
                    ),
                    if failed_n == 0 {
                        color::TERM_GREEN
                    } else {
                        color::TERM_AMBER
                    },
                ));
                out.push((
                    format!(
                        "    Units: {} loaded ({} active, {} failed)",
                        units.len(),
                        active_n,
                        failed_n
                    ),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    format!("   Uptime: {}s", pit::uptime_secs()),
                    color::TEXT_MUTED,
                ));
                return CompatResult::ok(out);
            };

            let Some(u) = service_get_detailed(target) else {
                return err_code(format!("Unit {} could not be found.", target), 4);
            };
            let mut out: ShellOut = Vec::new();
            let col = if u.state == ServiceState::Active {
                color::TERM_GREEN
            } else {
                color::TERM_AMBER
            };
            out.push((format!("* {} - {}", u.name, u.desc), col));
            out.push((
                format!(
                    "     Loaded: loaded (/etc/systemd/system/{}; {})",
                    u.name,
                    if u.enabled { "enabled" } else { "disabled" }
                ),
                color::TEXT_PRIMARY,
            ));
            out.push((
                format!(
                    "     Active: {} ({}) | activations={} reloads={}",
                    state_to_str(u.state),
                    state_to_sub(u.state),
                    u.activations,
                    u.reloads
                ),
                col,
            ));
            if u.pid > 0 {
                out.push((format!("   Main PID: {}", u.pid), color::TEXT_PRIMARY));
            }
            if let Some(p) = u.port {
                out.push((format!("     Listen: 0.0.0.0:{}", p), color::TERM_CYAN));
            }
            out.push((format!("     CGroup: /{}", u.cgroup), color::TEXT_MUTED));
            CompatResult {
                lines: out,
                exit_code: if u.state == ServiceState::Active { 0 } else { 3 },
                action: ShellAction::None,
            }
        }
        "start" | "stop" | "restart" | "reload" => {
            let Some(target) = pos.get(1) else {
                return err_one(format!("Usage: systemctl {} <unit>", sub));
            };
            match service_control(sub, target) {
                Ok(msg) => ok_one(msg, color::TERM_GREEN),
                Err(e) => err_one(format!("systemctl {}: {}: {}", sub, target, e)),
            }
        }
        "is-active" => {
            let Some(target) = pos.get(1) else {
                return err_one("Usage: systemctl is-active <unit>");
            };
            match service_get_detailed(target) {
                Some(u) => {
                    let s = state_to_str(u.state);
                    CompatResult {
                        lines: vec![(
                            String::from(s),
                            if u.state == ServiceState::Active {
                                color::TERM_GREEN
                            } else {
                                color::TERM_AMBER
                            },
                        )],
                        exit_code: if u.state == ServiceState::Active { 0 } else { 3 },
                        action: ShellAction::None,
                    }
                }
                None => err_code("inactive", 3),
            }
        }
        "is-enabled" => {
            let Some(target) = pos.get(1) else {
                return err_one("Usage: systemctl is-enabled <unit>");
            };
            match service_get_detailed(target) {
                Some(u) if u.enabled => ok_one(String::from("enabled"), color::TERM_GREEN),
                Some(_) => err_code("disabled", 1),
                None => err_code("not-found", 4),
            }
        }
        "enable" | "disable" => {
            let Some(target) = pos.get(1) else {
                return err_one(format!("Usage: systemctl {} <unit>", sub));
            };
            let enable = sub == "enable";
            match service_set_enabled(target, enable) {
                Ok(unit) => ok_one(
                    format!(
                        "{} /etc/systemd/system/multi-user.target.wants/{}",
                        if enable { "Created symlink" } else { "Removed" },
                        unit
                    ),
                    color::TERM_GREEN,
                ),
                Err(e) => err_one(format!("systemctl {}: {}", sub, e)),
            }
        }
        "daemon-reload" => ok_one(
            String::from("WMOS service supervisor DAG configuration reloaded."),
            color::TERM_GREEN,
        ),
        other => err_one(format!(
            "systemctl: unknown command '{}' (use list-units|status|start|stop|restart|reload|is-active|enable|disable)",
            other
        )),
    }
}

fn cmd_service(args: &[String]) -> CompatResult {
    if args.is_empty() || args.iter().any(|a| a == "--status-all") {
        let units = service_list_detailed();
        let mut out: ShellOut = Vec::new();
        for u in &units {
            let active = u.state == ServiceState::Active;
            let short = u.name.strip_suffix(".service").unwrap_or(&u.name);
            out.push((
                format!(
                    " [ {} ]  {:<22} (pid={})",
                    if active { "+" } else { "-" },
                    short,
                    u.pid
                ),
                if active {
                    color::TERM_GREEN
                } else {
                    color::TERM_AMBER
                },
            ));
        }
        return CompatResult::ok(out);
    }

    if args.len() < 2 {
        return err_one("Usage: service <name> <status|start|stop|restart|reload> | service --status-all");
    }
    match service_control(&args[1], &args[0]) {
        Ok(msg) => ok_one(msg, color::TERM_GREEN),
        Err(e) => err_one(format!("service {}: {}", args[0], e)),
    }
}

fn unit_log_keywords(unit: &str) -> Vec<String> {
    let clean = unit
        .trim()
        .strip_suffix(".service")
        .unwrap_or(unit.trim())
        .to_ascii_lowercase();
    match clean.as_str() {
        "wmos-httpd" | "httpd" => vec![String::from("httpd"), String::from("http")],
        "wmos-netd" | "netd" => vec![
            String::from("net"),
            String::from("dhcp"),
            String::from("e1000"),
            String::from("dns"),
            String::from("ipv6"),
        ],
        "wmos-chatd" | "chatd" => vec![String::from("qq"), String::from("superdev"), String::from("drop")],
        "wmos-superdev" | "superdev" => vec![String::from("superdev"), String::from("drop")],
        "wmos-iotd" | "iotd" => vec![String::from("iot"), String::from("mqtt"), String::from("modbus")],
        "wmos-microvm" | "microvm" => vec![String::from("microvm"), String::from("vmx"), String::from("linux_boot")],
        "wmos-spotlightd" | "spotlightd" => vec![String::from("spotlight"), String::from("fs ")],
        "wmos-timemachined" | "timemachined" => vec![String::from("snap"), String::from("backup"), String::from("cow")],
        _ => vec![clean],
    }
}

fn cmd_journalctl(args: &[String]) -> CompatResult {
    let mut lines_n: usize = 32;
    let mut unit_filter: Option<String> = None;
    let mut reverse = false;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-n" | "--lines" if i + 1 < args.len() => {
                lines_n = args[i + 1].parse::<usize>().unwrap_or(32).clamp(1, 200);
                i += 1;
            }
            a if a.starts_with("--lines=") => {
                lines_n = a["--lines=".len()..]
                    .parse::<usize>()
                    .unwrap_or(32)
                    .clamp(1, 200);
            }
            a if a.starts_with("-n") && a.len() > 2 => {
                lines_n = a[2..].parse::<usize>().unwrap_or(32).clamp(1, 200);
            }
            "-u" | "--unit" if i + 1 < args.len() => {
                unit_filter = Some(args[i + 1].clone());
                i += 1;
            }
            a if a.starts_with("--unit=") => {
                unit_filter = Some(String::from(&a["--unit=".len()..]));
            }
            "-r" | "--reverse" => reverse = true,
            "--no-pager" | "-b" | "-k" | "--dmesg" | "-x" | "-e" => {}
            _ => {}
        }
        i += 1;
    }

    let raw = serial::tail_string(8192);
    let host = prefs::get().hostname;
    let dt = rtc::read();
    let ts = format!(
        "{} {:02} {:02}:{:02}:{:02}",
        month_short(dt.month),
        dt.day,
        dt.hour,
        dt.minute,
        dt.second
    );

    let keywords = unit_filter.as_deref().map(unit_log_keywords);
    let mut matched: Vec<&str> = raw
        .lines()
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .filter(|line| match &keywords {
            Some(kws) => {
                let low = line.to_ascii_lowercase();
                kws.iter().any(|k| low.contains(k.as_str()))
            }
            None => true,
        })
        .collect();

    if reverse {
        matched.reverse();
        matched.truncate(lines_n);
    } else if matched.len() > lines_n {
        let drop_n = matched.len() - lines_n;
        matched.drain(..drop_n);
    }

    let mut out: ShellOut = Vec::new();
    if matched.is_empty() {
        let label = unit_filter.as_deref().unwrap_or("kernel");
        out.push((
            format!("{} {} {}: -- No matching entries in ring buffer --", ts, host, label),
            color::TEXT_MUTED,
        ));
    } else {
        for line in matched {
            out.push((format!("{} {} kernel: {}", ts, host, line), color::TEXT_PRIMARY));
        }
    }
    CompatResult::ok(out)
}

// ============================================================================
// 4. Linux Networking Commands (`ip`, `ss`, `netstat`, `route`, `arp`, `dig`,
//    `host`, `traceroute`, `wget`, `nc`, `nmcli`, `iwconfig`)
// ============================================================================

fn cmd_ip(args: &[String]) -> CompatResult {
    let mut only_v4 = false;
    let mut only_v6 = false;
    let mut brief = false;
    let mut show_stats = false;
    let mut pos: Vec<&str> = Vec::new();

    for a in args {
        match a.as_str() {
            "-4" => only_v4 = true,
            "-6" => only_v6 = true,
            "-br" | "-brief" | "--brief" => brief = true,
            "-s" | "-stats" | "--statistics" => show_stats = true,
            "-c" | "-color" | "--color" => {}
            s if s.starts_with('-') => {}
            p => pos.push(p),
        }
    }

    let obj = pos.first().copied().unwrap_or("addr");
    let cfg = net::config();
    let up = net::is_up();
    let dhcp = net::is_dhcp_bound();
    let nic_info = nic::info();
    let nic_kind = nic::active_kind();
    let (tx_pkts, rx_pkts) = nic::stats();
    let v6 = ipv6::status();
    let prefix = netmask_to_prefix(cfg.netmask);
    let brd = ipv4_broadcast(cfg.ip, cfg.netmask);
    let net_addr = ipv4_network(cfg.ip, cfg.netmask);
    let mac = nic_info
        .map(|n| format_mac(n.mac))
        .unwrap_or_else(|| String::from("52:54:00:12:34:56"));

    let mut out: ShellOut = Vec::new();

    match obj {
        "a" | "addr" | "address" => {
            if brief {
                let lo_addrs = if only_v4 {
                    String::from("127.0.0.1/8")
                } else if only_v6 {
                    String::from("::1/128")
                } else {
                    String::from("127.0.0.1/8 ::1/128")
                };
                out.push((format!("{:<12} {:<8} {}", "lo", "UNKNOWN", lo_addrs), color::TEXT_PRIMARY));
                let eth_state = if up { "UP" } else { "DOWN" };
                let mut eth_addrs = Vec::new();
                if !only_v6 && cfg.ip != [0, 0, 0, 0] {
                    eth_addrs.push(format!("{}/{}", format_ip4(cfg.ip), prefix));
                }
                if !only_v4 && !v6.link_local.is_unspecified() {
                    eth_addrs.push(format!("{}/64", v6.link_local.format()));
                }
                out.push((
                    format!("{:<12} {:<8} {}", "eth0", eth_state, eth_addrs.join(" ")),
                    if up { color::TERM_GREEN } else { color::TERM_AMBER },
                ));
                out.push((
                    format!("{:<12} {:<8} 10.0.20.1/24", "vmbr0", "UP"),
                    color::TERM_CYAN,
                ));
                return CompatResult::ok(out);
            }

            // Interface 1: lo
            out.push((
                String::from("1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 qdisc noqueue state UNKNOWN"),
                color::TERM_CYAN,
            ));
            out.push((
                String::from("    link/loopback 00:00:00:00:00:00 brd 00:00:00:00:00:00"),
                color::TEXT_MUTED,
            ));
            if !only_v6 {
                out.push((
                    String::from("    inet 127.0.0.1/8 scope host lo"),
                    color::TEXT_PRIMARY,
                ));
            }
            if !only_v4 {
                out.push((
                    String::from("    inet6 ::1/128 scope host"),
                    color::TEXT_PRIMARY,
                ));
            }

            // Interface 2: eth0
            let flags = if up {
                "<BROADCAST,MULTICAST,UP,LOWER_UP>"
            } else {
                "<BROADCAST,MULTICAST>"
            };
            out.push((
                format!(
                    "2: eth0: {} mtu 1500 qdisc fq_codel state {} driver {}",
                    flags,
                    if up { "UP" } else { "DOWN" },
                    nic_kind.name()
                ),
                if up { color::TERM_GREEN } else { color::TERM_AMBER },
            ));
            out.push((
                format!("    link/ether {} brd ff:ff:ff:ff:ff:ff", mac),
                color::TEXT_MUTED,
            ));
            if !only_v6 && cfg.ip != [0, 0, 0, 0] {
                out.push((
                    format!(
                        "    inet {}/{} brd {} scope global {}eth0",
                        format_ip4(cfg.ip),
                        prefix,
                        format_ip4(brd),
                        if dhcp { "dynamic " } else { "" }
                    ),
                    color::TERM_GREEN,
                ));
            }
            if !only_v4 {
                if let Some(g6) = v6.global_addr {
                    out.push((
                        format!("    inet6 {}/64 scope global dynamic", g6.format()),
                        color::TERM_CYAN,
                    ));
                }
                if !v6.link_local.is_unspecified() {
                    out.push((
                        format!("    inet6 {}/64 scope link", v6.link_local.format()),
                        color::TEXT_PRIMARY,
                    ));
                }
            }

            // Interface 3: vmbr0 (MicroVM NAT bridge)
            out.push((
                String::from("3: vmbr0: <BROADCAST,MULTICAST,UP,LOWER_UP> mtu 1500 state UP"),
                color::TERM_CYAN,
            ));
            out.push((
                String::from("    link/ether 52:54:00:57:4d:01 brd ff:ff:ff:ff:ff:ff"),
                color::TEXT_MUTED,
            ));
            if !only_v6 {
                out.push((
                    String::from("    inet 10.0.20.1/24 brd 10.0.20.255 scope global vmbr0"),
                    color::TEXT_PRIMARY,
                ));
            }
            CompatResult::ok(out)
        }
        "l" | "link" => {
            if brief {
                out.push((
                    format!("{:<12} {:<8} 00:00:00:00:00:00", "lo", "UNKNOWN"),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    format!("{:<12} {:<8} {}", "eth0", if up { "UP" } else { "DOWN" }, mac),
                    if up { color::TERM_GREEN } else { color::TERM_AMBER },
                ));
                return CompatResult::ok(out);
            }
            out.push((
                String::from("1: lo: <LOOPBACK,UP,LOWER_UP> mtu 65536 state UNKNOWN mode DEFAULT"),
                color::TERM_CYAN,
            ));
            out.push((
                String::from("    link/loopback 00:00:00:00:00:00 brd 00:00:00:00:00:00"),
                color::TEXT_MUTED,
            ));
            out.push((
                format!(
                    "2: eth0: <BROADCAST,MULTICAST{}> mtu 1500 state {} driver {}",
                    if up { ",UP,LOWER_UP" } else { "" },
                    if up { "UP" } else { "DOWN" },
                    nic_kind.name()
                ),
                if up { color::TERM_GREEN } else { color::TERM_AMBER },
            ));
            out.push((
                format!("    link/ether {} brd ff:ff:ff:ff:ff:ff", mac),
                color::TEXT_MUTED,
            ));
            if show_stats {
                out.push((
                    format!("    RX: packets={}  errors=0 dropped=0", rx_pkts),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    format!("    TX: packets={}  errors=0 dropped=0", tx_pkts),
                    color::TEXT_PRIMARY,
                ));
            } else {
                out.push((
                    format!("    RX: packets={}  TX: packets={}", rx_pkts, tx_pkts),
                    color::TEXT_PRIMARY,
                ));
            }
            CompatResult::ok(out)
        }
        "r" | "route" => {
            if only_v6 {
                out.push((
                    String::from("::1 dev lo proto kernel metric 256 pref medium"),
                    color::TEXT_PRIMARY,
                ));
                out.push((
                    String::from("fe80::/64 dev eth0 proto kernel metric 256 pref medium"),
                    color::TERM_CYAN,
                ));
                if let Some(rtr) = v6.router_addr {
                    out.push((
                        format!("default via {} dev eth0 proto ra metric 100", rtr.format()),
                        color::TERM_GREEN,
                    ));
                }
                return CompatResult::ok(out);
            }
            if cfg.gateway != [0, 0, 0, 0] {
                out.push((
                    format!(
                        "default via {} dev eth0 proto {} metric 100",
                        format_ip4(cfg.gateway),
                        if dhcp { "dhcp" } else { "static" }
                    ),
                    color::TERM_GREEN,
                ));
            }
            if cfg.ip != [0, 0, 0, 0] {
                out.push((
                    format!(
                        "{}/{} dev eth0 proto kernel scope link src {}",
                        format_ip4(net_addr),
                        prefix,
                        format_ip4(cfg.ip)
                    ),
                    color::TERM_CYAN,
                ));
            }
            out.push((
                String::from("10.0.20.0/24 dev vmbr0 proto kernel scope link src 10.0.20.1"),
                color::TEXT_PRIMARY,
            ));
            out.push((
                String::from("127.0.0.0/8 dev lo proto kernel scope host src 127.0.0.1"),
                color::TEXT_MUTED,
            ));
            CompatResult::ok(out)
        }
        "n" | "neigh" | "neighbor" => {
            if cfg.gateway != [0, 0, 0, 0] {
                out.push((
                    format!(
                        "{} dev eth0 lladdr 52:55:0a:00:02:02 {}",
                        format_ip4(cfg.gateway),
                        if up { "REACHABLE" } else { "STALE" }
                    ),
                    color::TERM_GREEN,
                ));
            }
            if cfg.dns != [0, 0, 0, 0] && cfg.dns != cfg.gateway {
                out.push((
                    format!(
                        "{} dev eth0 lladdr 52:55:0a:00:02:03 {}",
                        format_ip4(cfg.dns),
                        if up { "REACHABLE" } else { "STALE" }
                    ),
                    color::TEXT_PRIMARY,
                ));
            }
            if let Some(rtr) = v6.router_addr {
                out.push((
                    format!("{} dev eth0 router REACHABLE", rtr.format()),
                    color::TERM_CYAN,
                ));
            }
            out.push((
                format!("# IPv6 NDP cached neighbors: {}", v6.neighbors_count),
                color::TEXT_MUTED,
            ));
            CompatResult::ok(out)
        }
        other => err_one(format!(
            "ip: Object '{}' is unknown (try: addr, link, route, neigh)",
            other
        )),
    }
}

fn render_routing_table() -> ShellOut {
    let cfg = net::config();
    let net_addr = ipv4_network(cfg.ip, cfg.netmask);
    let mut out: ShellOut = Vec::new();
    out.push((String::from("Kernel IP routing table"), color::TERM_CYAN));
    out.push((
        format!(
            "{:<16} {:<16} {:<16} {:<6} {:>6} {:>4} {:>4} {}",
            "Destination", "Gateway", "Genmask", "Flags", "Metric", "Ref", "Use", "Iface"
        ),
        color::TERM_AMBER,
    ));
    if cfg.gateway != [0, 0, 0, 0] {
        out.push((
            format!(
                "{:<16} {:<16} {:<16} {:<6} {:>6} {:>4} {:>4} {}",
                "0.0.0.0",
                format_ip4(cfg.gateway),
                "0.0.0.0",
                "UG",
                100,
                0,
                0,
                "eth0"
            ),
            color::TERM_GREEN,
        ));
    }
    if cfg.ip != [0, 0, 0, 0] {
        out.push((
            format!(
                "{:<16} {:<16} {:<16} {:<6} {:>6} {:>4} {:>4} {}",
                format_ip4(net_addr),
                "0.0.0.0",
                format_ip4(cfg.netmask),
                "U",
                0,
                0,
                0,
                "eth0"
            ),
            color::TEXT_PRIMARY,
        ));
    }
    out.push((
        format!(
            "{:<16} {:<16} {:<16} {:<6} {:>6} {:>4} {:>4} {}",
            "10.0.20.0", "0.0.0.0", "255.255.255.0", "U", 0, 0, 0, "vmbr0"
        ),
        color::TEXT_PRIMARY,
    ));
    out.push((
        format!(
            "{:<16} {:<16} {:<16} {:<6} {:>6} {:>4} {:>4} {}",
            "127.0.0.0", "0.0.0.0", "255.0.0.0", "U", 0, 0, 0, "lo"
        ),
        color::TEXT_MUTED,
    ));
    out
}

fn cmd_ss_or_netstat(prog: &str, args: &[String]) -> CompatResult {
    let mut show_tcp = false;
    let mut show_udp = false;
    let mut show_listen = false;
    let mut show_all = false;
    let mut show_proc = false;
    let mut show_route = false;
    let mut show_iface = false;
    let mut show_summary = false;

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    't' => show_tcp = true,
                    'u' => show_udp = true,
                    'l' => show_listen = true,
                    'a' => show_all = true,
                    'p' => show_proc = true,
                    'r' => show_route = true,
                    'i' => show_iface = true,
                    's' => show_summary = true,
                    'n' | '4' | '6' | 'w' => {}
                    _ => {}
                }
            }
        }
    }

    if show_route {
        return CompatResult::ok(render_routing_table());
    }

    if show_iface {
        let (tx, rx) = nic::stats();
        let mut out: ShellOut = Vec::new();
        out.push((String::from("Kernel Interface table"), color::TERM_CYAN));
        out.push((
            format!("{:<8} {:>5} {:>10} {:>10} {}", "Iface", "MTU", "RX-OK", "TX-OK", "Flg"),
            color::TERM_AMBER,
        ));
        out.push((
            format!("{:<8} {:>5} {:>10} {:>10} {}", "lo", 65536, 0, 0, "LRU"),
            color::TEXT_PRIMARY,
        ));
        out.push((
            format!(
                "{:<8} {:>5} {:>10} {:>10} {}",
                "eth0",
                1500,
                rx,
                tx,
                if net::is_up() { "BMRU" } else { "BM" }
            ),
            color::TERM_GREEN,
        ));
        out.push((
            format!("{:<8} {:>5} {:>10} {:>10} {}", "vmbr0", 1500, 0, 0, "BMRU"),
            color::TEXT_PRIMARY,
        ));
        return CompatResult::ok(out);
    }

    let cc = tcp::cc_stats();
    if show_summary {
        let mut out: ShellOut = Vec::new();
        out.push((String::from("WMOS TCP/IP Stack Summary:"), color::TERM_CYAN));
        out.push((
            format!(
                "  TCP: tx_segments={} fast_retx={} rto_retx={} cwnd={}B srtt={}ms",
                cc.tx_segments, cc.fast_retransmits, cc.rto_retransmits, cc.last_cwnd_bytes, cc.srtt_ms
            ),
            color::TERM_GREEN,
        ));
        out.push((
            format!("  HTTPD: enabled={} requests={}", httpd::is_enabled(), httpd::request_count()),
            color::TEXT_PRIMARY,
        ));
        return CompatResult::ok(out);
    }

    if !show_tcp && !show_udp {
        show_tcp = true;
        show_udp = true;
    }
    let _ = (show_listen, show_all);

    let svcs = service_list_rows();
    let svc_pid = |name: &str| -> u32 {
        svcs.iter()
            .find(|(n, _, _, _)| n == name)
            .map(|(_, _, pid, _)| *pid)
            .unwrap_or(0)
    };
    let httpd_pid = svc_pid("wmos-httpd.service");
    let chat_pid = svc_pid("wmos-chatd.service");
    let super_pid = svc_pid("wmos-superdev.service");
    let microvm_pid = svc_pid("wmos-microvm.service");

    let mut out: ShellOut = Vec::new();
    if prog == "ss" {
        out.push((
            format!(
                "{:<5} {:<10} {:>6} {:>6} {:<22} {:<18} {}",
                "Netid",
                "State",
                "Recv-Q",
                "Send-Q",
                "Local Address:Port",
                "Peer Address:Port",
                if show_proc { "Process" } else { "" }
            ),
            color::TERM_CYAN,
        ));
    } else {
        out.push((
            format!(
                "{:<5} {:>6} {:>6} {:<22} {:<18} {:<10} {}",
                "Proto",
                "Recv-Q",
                "Send-Q",
                "Local Address",
                "Foreign Address",
                "State",
                if show_proc { "PID/Program" } else { "" }
            ),
            color::TERM_CYAN,
        ));
    }

    let listeners: [(&str, &str, &str, &str, &str, u32); 6] = [
        ("tcp", "LISTEN", "0.0.0.0:8080", "0.0.0.0:*", "wmos-httpd", httpd_pid),
        ("tcp", "LISTEN", "0.0.0.0:19997", "0.0.0.0:*", "wmos-chatd", chat_pid),
        ("tcp", "LISTEN", "10.0.20.1:53", "0.0.0.0:*", "wmos-microvm-nat", microvm_pid),
        ("udp", "UNCONN", "0.0.0.0:19996", "0.0.0.0:*", "wmos-superdev", super_pid),
        ("udp", "UNCONN", "0.0.0.0:19999", "0.0.0.0:*", "wmos-chatd", chat_pid),
        ("udp", "UNCONN", "0.0.0.0:5353", "0.0.0.0:*", "wmos-netd-mdns", svc_pid("wmos-netd.service")),
    ];

    for (proto, state, local, peer, pname, pid) in &listeners {
        if *proto == "tcp" && !show_tcp {
            continue;
        }
        if *proto == "udp" && !show_udp {
            continue;
        }
        let proc_col = if show_proc {
            format!("users:((\"{}\",pid={}))", pname, pid)
        } else {
            String::new()
        };
        if prog == "ss" {
            out.push((
                format!(
                    "{:<5} {:<10} {:>6} {:>6} {:<22} {:<18} {}",
                    proto, state, 0, 0, local, peer, proc_col
                ),
                if *proto == "tcp" {
                    color::TERM_GREEN
                } else {
                    color::TEXT_PRIMARY
                },
            ));
        } else {
            out.push((
                format!(
                    "{:<5} {:>6} {:>6} {:<22} {:<18} {:<10} {}",
                    proto, 0, 0, local, peer, state, proc_col
                ),
                if *proto == "tcp" {
                    color::TERM_GREEN
                } else {
                    color::TEXT_PRIMARY
                },
            ));
        }
    }

    out.push((
        format!(
            "# TCP CC: tx_segs={} fast_retx={} rto_retx={} cwnd={}B srtt={}ms",
            cc.tx_segments, cc.fast_retransmits, cc.rto_retransmits, cc.last_cwnd_bytes, cc.srtt_ms
        ),
        color::TEXT_MUTED,
    ));
    CompatResult::ok(out)
}

fn cmd_arp(args: &[String]) -> CompatResult {
    let numeric = args.iter().any(|a| a == "-n" || a == "-an" || a == "-na");
    let cfg = net::config();
    let mac = nic::info()
        .map(|n| format_mac(n.mac))
        .unwrap_or_else(|| String::from("52:54:00:12:34:56"));
    let mut out: ShellOut = Vec::new();
    if cfg.gateway != [0, 0, 0, 0] {
        let host_label = if numeric { "?" } else { "gateway" };
        out.push((
            format!(
                "{} ({}) at 52:55:0a:00:02:02 [ether] on eth0",
                host_label,
                format_ip4(cfg.gateway)
            ),
            color::TERM_GREEN,
        ));
    }
    if cfg.ip != [0, 0, 0, 0] {
        let self_lbl = if numeric { "?" } else { "self" };
        out.push((
            format!(
                "{} ({}) at {} [ether] PERM on eth0",
                self_lbl,
                format_ip4(cfg.ip),
                mac
            ),
            color::TERM_CYAN,
        ));
    }
    if out.is_empty() {
        out.push((String::from("? (127.0.0.1) at 00:00:00:00:00:00 [loopback] on lo"), color::TEXT_MUTED));
    }
    CompatResult::ok(out)
}

fn parse_server_spec(raw: &str) -> Option<([u8; 4], u16)> {
    let clean = raw.trim().trim_start_matches('@');
    if let Some((ip_s, port_s)) = clean.split_once(':') {
        let ip = net::parse_ipv4(ip_s)?;
        let port = port_s.parse::<u16>().ok()?;
        Some((ip, port))
    } else {
        let ip = net::parse_ipv4(clean)?;
        Some((ip, 53))
    }
}

fn cmd_dig(args: &[String]) -> CompatResult {
    let mut short = false;
    let mut server: Option<([u8; 4], u16)> = None;
    let mut qtype = String::from("A");
    let mut target: Option<String> = None;

    for a in args {
        if a == "+short" {
            short = true;
        } else if a.starts_with('+') {
            // other +options accepted
        } else if a.starts_with('@') {
            server = parse_server_spec(a);
        } else if matches!(
            a.to_ascii_uppercase().as_str(),
            "A" | "AAAA" | "ANY" | "MX" | "NS" | "TXT" | "CNAME"
        ) {
            qtype = a.to_ascii_uppercase();
        } else if !a.starts_with('-') && target.is_none() {
            target = Some(a.clone());
        }
    }

    let host = target.unwrap_or_else(|| prefs::get().hostname);
    let cfg = net::config();
    let (srv_ip, srv_port) = server.unwrap_or((cfg.dns, cfg.dns_port));
    let t0 = pit::ticks();

    if qtype == "AAAA" {
        let v6_ans = if host.eq_ignore_ascii_case("localhost") {
            Some(String::from("::1"))
        } else if host.eq_ignore_ascii_case(&prefs::get().hostname) {
            let st = ipv6::status();
            Some(
                st.global_addr
                    .unwrap_or(st.link_local)
                    .format(),
            )
        } else {
            None
        };
        if let Some(ip6) = v6_ans {
            if short {
                return ok_one(ip6, color::TERM_GREEN);
            }
            let mut out: ShellOut = Vec::new();
            out.push((format!("; <<>> DiG 9.18-WMOS <<>> {} AAAA", host), color::TERM_CYAN));
            out.push((String::from(";; ANSWER SECTION:"), color::TERM_AMBER));
            out.push((format!("{}.\t\t60\tIN\tAAAA\t{}", host, ip6), color::TERM_GREEN));
            return CompatResult::ok(out);
        }
    }

    let resolved = match server {
        Some((ip, port)) => net::dns_resolve_via(&host, ip, port),
        None => net::dns_resolve(&host),
    };
    let elapsed_ms = pit::ticks().wrapping_sub(t0).saturating_mul(10);

    match resolved {
        Ok(ip) => {
            let ip_s = format_ip4(ip);
            if short {
                return ok_one(ip_s, color::TERM_GREEN);
            }
            let mut out: ShellOut = Vec::new();
            out.push((
                format!("; <<>> DiG 9.18-WMOS <<>> {} {}", host, qtype),
                color::TERM_CYAN,
            ));
            out.push((
                String::from(";; ->>HEADER<<- opcode: QUERY, status: NOERROR"),
                color::TEXT_PRIMARY,
            ));
            out.push((String::from(";; QUESTION SECTION:"), color::TERM_AMBER));
            out.push((format!(";{}.\t\t\tIN\t{}", host, qtype), color::TEXT_MUTED));
            out.push((String::from(";; ANSWER SECTION:"), color::TERM_AMBER));
            out.push((format!("{}.\t\t60\tIN\tA\t{}", host, ip_s), color::TERM_GREEN));
            out.push((format!(";; Query time: {} msec", elapsed_ms), color::TEXT_MUTED));
            out.push((
                format!(";; SERVER: {}#{}", format_ip4(srv_ip), srv_port),
                color::TEXT_MUTED,
            ));
            CompatResult::ok(out)
        }
        Err(e) => err_one(format!("dig: {}: {}", host, e)),
    }
}

fn cmd_host(args: &[String]) -> CompatResult {
    let mut pos: Vec<&str> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        if args[i] == "-t" && i + 1 < args.len() {
            i += 2;
        } else if !args[i].starts_with('-') {
            pos.push(&args[i]);
            i += 1;
        } else {
            i += 1;
        }
    }
    let Some(name) = pos.first().copied() else {
        return err_one("Usage: host [-t type] <name> [server]");
    };
    let res = if let Some(srv) = pos.get(1).and_then(|s| parse_server_spec(s)) {
        net::dns_resolve_via(name, srv.0, srv.1)
    } else {
        net::dns_resolve(name)
    };
    match res {
        Ok(ip) => ok_one(
            format!("{} has address {}", name, format_ip4(ip)),
            color::TERM_GREEN,
        ),
        Err(e) => err_one(format!("Host {} not found: {}", name, e)),
    }
}

fn cmd_traceroute(prog: &str, args: &[String]) -> CompatResult {
    let mut target: Option<&str> = None;
    let mut i = 0usize;
    while i < args.len() {
        if matches!(args[i].as_str(), "-m" | "-w" | "-q") && i + 1 < args.len() {
            i += 2;
        } else if !args[i].starts_with('-') {
            target = Some(&args[i]);
            i += 1;
        } else {
            i += 1;
        }
    }
    let Some(raw) = target else {
        return err_one(format!("Usage: {} [-n] <host>", prog));
    };
    if !net::is_up() {
        return err_one(format!("{}: network interface is down", prog));
    }
    let (host, target_ip, _) = match net::resolve_host(raw) {
        Ok(v) => v,
        Err(e) => return err_one(format!("{}: {}: {}", prog, raw, e)),
    };

    let cfg = net::config();
    let mut out: ShellOut = Vec::new();
    out.push((
        format!(
            "{} to {} ({}), 30 hops max, 60 byte packets",
            prog,
            host,
            format_ip4(target_ip)
        ),
        color::TERM_CYAN,
    ));

    let mut hop = 1u8;
    if cfg.gateway != [0, 0, 0, 0] && cfg.gateway != target_ip && target_ip != [127, 0, 0, 1] {
        let gw_str = format_ip4(cfg.gateway);
        match net::ping(cfg.gateway, 1) {
            Ok(ticks) => out.push((
                format!(" {:>2}  {} ({})  {} ms", hop, gw_str, gw_str, ticks.max(1) * 10),
                color::TEXT_PRIMARY,
            )),
            Err(_) => out.push((format!(" {:>2}  {}  * * *", hop, gw_str), color::TEXT_MUTED)),
        }
        hop += 1;
    }

    let tgt_str = format_ip4(target_ip);
    if target_ip == [127, 0, 0, 1] || target_ip == cfg.ip {
        out.push((
            format!(" {:>2}  {} ({})  0 ms", hop, host, tgt_str),
            color::TERM_GREEN,
        ));
    } else {
        match net::ping(target_ip, 2) {
            Ok(ticks) => out.push((
                format!(" {:>2}  {} ({})  {} ms", hop, host, tgt_str, ticks.max(1) * 10),
                color::TERM_GREEN,
            )),
            Err(e) => out.push((
                format!(" {:>2}  {} ({})  * ({})", hop, host, tgt_str, e),
                color::TERM_AMBER,
            )),
        }
    }
    CompatResult::ok(out)
}

struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_http_url(raw: &str) -> Result<ParsedUrl, &'static str> {
    let trimmed = raw.trim();
    let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        (false, trimmed)
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err("missing host in URL");
    }
    let default_port = if https { 443 } else { 80 };
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p_str)) => match p_str.parse::<u16>() {
            Ok(p) if p > 0 => (h, p),
            _ => return Err("invalid port in URL"),
        },
        None => (authority, default_port),
    };
    Ok(ParsedUrl {
        https,
        host: String::from(host),
        port,
        path: String::from(path),
    })
}

fn cmd_wget(args: &[String], ctx: &mut ShellContext<'_>) -> CompatResult {
    let mut out_file: Option<String> = None;
    let mut quiet = false;
    let mut show_headers = false;
    let mut spider = false;
    let mut url_raw: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-O" | "--output-document" if i + 1 < args.len() => {
                out_file = Some(args[i + 1].clone());
                i += 1;
            }
            a if a.starts_with("-O") && a.len() > 2 => {
                out_file = Some(String::from(&a[2..]));
            }
            "-q" | "--quiet" => quiet = true,
            "-S" | "--server-response" => show_headers = true,
            "--spider" => spider = true,
            a if !a.starts_with('-') && url_raw.is_none() => url_raw = Some(a.to_string()),
            _ => {}
        }
        i += 1;
    }

    let Some(raw_url) = url_raw else {
        return err_one("Usage: wget [-q] [-S] [--spider] [-O file] <http://...|https://...>");
    };
    let parsed = match parse_http_url(&raw_url) {
        Ok(u) => u,
        Err(e) => return err_one(format!("wget: {}: {}", raw_url, e)),
    };

    let mut out: ShellOut = Vec::new();
    let (body, status_line) = if parsed.https {
        match tls::https_get_with_meta(&parsed.host, parsed.port, &parsed.path) {
            Ok(resp) => {
                let st = format!(
                    "HTTP/1.1 {} ({}, {})",
                    resp.status,
                    resp.tls.protocol,
                    resp.tls.cipher.name()
                );
                (resp.body, st)
            }
            Err(e) => return err_one(format!("wget: HTTPS failed for {}: {}", raw_url, e)),
        }
    } else {
        let (_, ip, _) = match net::resolve_host(&parsed.host) {
            Ok(v) => v,
            Err(e) => return err_one(format!("wget: cannot resolve '{}': {}", parsed.host, e)),
        };
        match tcp::http_get_body_host(ip, parsed.port, &parsed.host, &parsed.path) {
            Ok(bytes) => (bytes, String::from("HTTP/1.1 200 OK")),
            Err(e) => return err_one(format!("wget: HTTP failed for {}: {}", raw_url, e)),
        }
    };

    if show_headers && !quiet {
        out.push((format!("  {}", status_line), color::TERM_CYAN));
        out.push((format!("  Content-Length: {}", body.len()), color::TEXT_MUTED));
    }

    if spider {
        if !quiet {
            out.push((
                format!(
                    "Spider mode enabled. Remote file exists ({}, {} bytes).",
                    status_line,
                    body.len()
                ),
                color::TERM_GREEN,
            ));
        }
        return CompatResult::ok(out);
    }

    let dest = match out_file {
        Some(f) => f,
        None => {
            let base = parsed
                .path
                .split('?')
                .next()
                .unwrap_or("/")
                .rsplit('/')
                .next()
                .unwrap_or("");
            if base.is_empty() {
                String::from("index.html")
            } else {
                String::from(base)
            }
        }
    };

    if dest == "-" {
        let txt = String::from_utf8_lossy(&body);
        for line in txt.lines().take(64) {
            out.push((String::from(line), color::TEXT_PRIMARY));
        }
        return CompatResult::ok(out);
    }

    match ctx.write_file_bytes(&dest, &body) {
        Ok(written) => {
            if !quiet {
                out.push((
                    format!("'{}' saved [{} bytes]", dest, written),
                    color::TERM_GREEN,
                ));
            }
            CompatResult::ok(out)
        }
        Err(e) => err_one(format!("wget: failed to write '{}': {}", dest, e)),
    }
}

fn cmd_nc(args: &[String], stdin: Option<&str>) -> CompatResult {
    let mut zero_io = false;
    let mut verbose = false;
    let mut udp_mode = false;
    let mut pos: Vec<&str> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-w" && i + 1 < args.len() {
            i += 2;
        } else if a.starts_with('-') && a.len() > 1 {
            for ch in a[1..].chars() {
                match ch {
                    'z' => zero_io = true,
                    'v' => verbose = true,
                    'u' => udp_mode = true,
                    _ => {}
                }
            }
            i += 1;
        } else {
            pos.push(a);
            i += 1;
        }
    }

    if pos.len() < 2 {
        return err_one("Usage: nc [-z] [-v] [-u] <host> <port>");
    }
    let host_raw = pos[0];
    let Ok(port) = pos[1].parse::<u16>() else {
        return err_one(format!("nc: invalid port '{}'", pos[1]));
    };

    let (host, ip, _) = match net::resolve_host(host_raw) {
        Ok(v) => v,
        Err(e) => return err_one(format!("nc: cannot resolve '{}': {}", host_raw, e)),
    };

    if udp_mode {
        let payload = stdin.unwrap_or("").as_bytes();
        if zero_io || payload.is_empty() {
            return match net::send_udp(ip, 45000, port, b"\n") {
                Ok(()) => ok_one(
                    format!(
                        "Connection to {} ({}) {} port [udp/*] succeeded!",
                        host,
                        format_ip4(ip),
                        port
                    ),
                    color::TERM_GREEN,
                ),
                Err(e) => err_one(format!("nc: udp error: {}", e)),
            };
        }
        return match net::udp_exchange(ip, port, payload, 100) {
            Ok(resp) => {
                let mut out: ShellOut = Vec::new();
                for line in String::from_utf8_lossy(&resp).lines().take(32) {
                    out.push((String::from(line), color::TEXT_PRIMARY));
                }
                CompatResult::ok(out)
            }
            Err(e) => err_one(format!("nc: udp exchange failed: {}", e)),
        };
    }

    let mut stream = match tcp::TcpStream::connect(ip, port) {
        Ok(s) => s,
        Err(e) => {
            return err_one(format!(
                "nc: connect to {} ({}) port {} failed: {}",
                host,
                format_ip4(ip),
                port,
                e
            ))
        }
    };

    let mut out: ShellOut = Vec::new();
    if zero_io {
        stream.close();
        if verbose || zero_io {
            out.push((
                format!(
                    "Connection to {} ({}) {} port [tcp/*] succeeded!",
                    host,
                    format_ip4(ip),
                    port
                ),
                color::TERM_GREEN,
            ));
        }
        return CompatResult::ok(out);
    }

    if verbose {
        out.push((
            format!(
                "Connection to {} ({}) {} port [tcp/*] succeeded!",
                host,
                format_ip4(ip),
                port
            ),
            color::TERM_CYAN,
        ));
    }

    if let Some(input) = stdin {
        if !input.is_empty() {
            let _ = stream.send_all(input.as_bytes());
        }
    }
    if let Ok(rx) = stream.recv_some(1, 80) {
        for line in String::from_utf8_lossy(&rx).lines().take(32) {
            out.push((String::from(line), color::TEXT_PRIMARY));
        }
    }
    stream.close();
    CompatResult::ok(out)
}

fn cmd_nmcli(args: &[String]) -> CompatResult {
    let obj = args.first().map(|s| s.as_str()).unwrap_or("general");
    let up = net::is_up();
    let cfg = net::config();
    let w = wifi::snapshot();
    let mut out: ShellOut = Vec::new();

    match obj {
        "g" | "gen" | "general" => {
            if args.get(1).map(|s| s.as_str()) == Some("hostname") {
                return ok_one(prefs::get().hostname, color::TERM_CYAN);
            }
            out.push((
                format!("{:<12} {:<14} {:<10} {}", "STATE", "CONNECTIVITY", "WIFI-HW", "WIFI"),
                color::TERM_CYAN,
            ));
            out.push((
                format!(
                    "{:<12} {:<14} {:<10} {}",
                    if up { "connected" } else { "disconnected" },
                    if up { "full" } else { "none" },
                    "enabled",
                    if w.connected_ssid.is_some() { "enabled" } else { "available" }
                ),
                if up { color::TERM_GREEN } else { color::TERM_AMBER },
            ));
        }
        "d" | "dev" | "device" => {
            out.push((
                format!("{:<10} {:<10} {:<14} {}", "DEVICE", "TYPE", "STATE", "CONNECTION"),
                color::TERM_CYAN,
            ));
            out.push((
                format!(
                    "{:<10} {:<10} {:<14} {}",
                    "eth0",
                    "ethernet",
                    if up { "connected" } else { "unavailable" },
                    if up { "Wired connection 1" } else { "--" }
                ),
                if up { color::TERM_GREEN } else { color::TEXT_MUTED },
            ));
            out.push((
                format!(
                    "{:<10} {:<10} {:<14} {}",
                    "wlan0",
                    "wifi",
                    if w.connected_ssid.is_some() { "connected" } else { "disconnected" },
                    w.connected_ssid.as_deref().unwrap_or("--")
                ),
                color::TEXT_PRIMARY,
            ));
            out.push((
                format!("{:<10} {:<10} {:<14} {}", "vmbr0", "bridge", "connected", "microvm-nat"),
                color::TEXT_PRIMARY,
            ));
            out.push((
                format!("{:<10} {:<10} {:<14} {}", "lo", "loopback", "unmanaged", "--"),
                color::TEXT_MUTED,
            ));
        }
        "c" | "con" | "connection" => {
            out.push((
                format!("{:<20} {:<10} {:<8} {}", "NAME", "TYPE", "DEVICE", "IP4.ADDRESS"),
                color::TERM_CYAN,
            ));
            out.push((
                format!(
                    "{:<20} {:<10} {:<8} {}/{}",
                    "Wired connection 1",
                    "ethernet",
                    "eth0",
                    format_ip4(cfg.ip),
                    netmask_to_prefix(cfg.netmask)
                ),
                color::TERM_GREEN,
            ));
            if let Some(ssid) = &w.connected_ssid {
                out.push((
                    format!("{:<20} {:<10} {:<8} WPA2/SAE", ssid, "wifi", "wlan0"),
                    color::TEXT_PRIMARY,
                ));
            }
            out.push((
                format!("{:<20} {:<10} {:<8} 10.0.20.1/24", "microvm-nat", "bridge", "vmbr0"),
                color::TEXT_PRIMARY,
            ));
        }
        _ => {
            return err_one("Usage: nmcli <general|device|connection> [status|show]");
        }
    }
    CompatResult::ok(out)
}

fn cmd_iwconfig() -> CompatResult {
    let w = wifi::snapshot();
    let mut out: ShellOut = Vec::new();
    out.push((String::from("lo        no wireless extensions."), color::TEXT_MUTED));
    out.push((String::from("eth0      no wireless extensions."), color::TEXT_MUTED));

    let essid = match &w.connected_ssid {
        Some(s) => format!("\"{}\"", s),
        None => String::from("off/any"),
    };
    let mode = if w.connected_ssid.is_some() {
        "Managed  Frequency:5.18 GHz  Bit Rate=866.7 Mb/s"
    } else {
        "Managed  Access Point: Not-Associated"
    };
    out.push((
        format!("wlan0     IEEE 802.11ax  ESSID:{}", essid),
        if w.connected_ssid.is_some() {
            color::TERM_GREEN
        } else {
            color::TERM_CYAN
        },
    ));
    out.push((format!("          Mode:{}", mode), color::TEXT_PRIMARY));
    out.push((
        format!(
            "          Security: WPA2-PSK/WPA3-SAE (adapters={} pmk={})",
            w.adapters.len(),
            if w.pmk_prefix.is_empty() { "none" } else { &w.pmk_prefix }
        ),
        color::TEXT_MUTED,
    ));
    CompatResult::ok(out)
}

// ============================================================================
// 5. Multi-Distro Package Manager Compatibility (`pacman`, `dnf`/`yum`, `apk`,
//    CI-safe `apt`/`apt-get`/`dpkg` extensions)
// ============================================================================

struct UnifiedPkgInfo {
    id: String,
    name: String,
    version: String,
    category: String,
    size_kb: usize,
    description: String,
    installed: bool,
    from_store_live: bool,
}

fn collect_all_packages() -> Vec<UnifiedPkgInfo> {
    let mut list = Vec::new();
    for s in pkg::catalog() {
        list.push(UnifiedPkgInfo {
            id: String::from(s.id),
            name: String::from(s.display_name),
            version: String::from(s.version),
            category: String::from(s.category),
            size_kb: s.size_kb,
            description: String::from(s.description),
            installed: pkg::is_installed(s.id),
            from_store_live: false,
        });
    }
    for s in store_live::catalog() {
        list.push(UnifiedPkgInfo {
            id: String::from(s.id),
            name: String::from(s.name),
            version: String::from(s.version),
            category: String::from(s.category),
            size_kb: s.size_kb,
            description: String::from(s.description),
            installed: store_live::is_installed(s.id),
            from_store_live: true,
        });
    }
    list
}

fn install_unified_pkg(id: &str) -> Result<(String, String), &'static str> {
    if pkg::catalog().iter().any(|p| p.id == id) {
        let p = pkg::install(id)?;
        return Ok((p.id, p.version));
    }
    if store_live::catalog().iter().any(|p| p.id == id) {
        let rec = store_live::install_catalog_app(id)?;
        return Ok((rec.id, rec.version));
    }
    Err("package not found in WMOS repositories")
}

fn remove_unified_pkg(id: &str) -> Result<(), &'static str> {
    if pkg::is_installed(id) {
        return pkg::remove(id);
    }
    if store_live::is_installed(id) {
        return store_live::uninstall_app(id);
    }
    Err("package is not installed")
}

fn pkg_matches_query(p: &UnifiedPkgInfo, q_lower: &str) -> bool {
    if q_lower.is_empty() {
        return true;
    }
    p.id.to_ascii_lowercase().contains(q_lower)
        || p.name.to_ascii_lowercase().contains(q_lower)
        || p.description.to_ascii_lowercase().contains(q_lower)
        || p.category.to_ascii_lowercase().contains(q_lower)
}

fn cmd_pacman(args: &[String]) -> CompatResult {
    let Some(flag) = args.first().map(|s| s.as_str()) else {
        return err_one("Usage: pacman <-S pkg | -Ss [q] | -Q | -Qi pkg | -R pkg | -Syu>");
    };
    let all = collect_all_packages();
    let mut out: ShellOut = Vec::new();

    match flag {
        "-Syu" | "-Sy" | "-Syyu" => {
            out.push((String::from(":: Synchronizing package databases..."), color::TERM_CYAN));
            out.push((
                format!(" core is up to date ({} packages)", pkg::catalog().len()),
                color::TEXT_PRIMARY,
            ));
            out.push((
                format!(" extra is up to date ({} signed .wapp apps)", store_live::catalog().len()),
                color::TEXT_PRIMARY,
            ));
            out.push((String::from(":: Starting full system upgrade..."), color::TERM_CYAN));
            out.push((String::from(" there is nothing to do"), color::TERM_GREEN));
            CompatResult::ok(out)
        }
        "-Ss" => {
            let q = args.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
            for p in &all {
                if pkg_matches_query(p, &q) {
                    let repo = if p.from_store_live { "extra" } else { "core" };
                    let inst = if p.installed { " [installed]" } else { "" };
                    out.push((
                        format!("{}/{} {}{}", repo, p.id, p.version, inst),
                        if p.installed { color::TERM_GREEN } else { color::TERM_CYAN },
                    ));
                    out.push((format!("    {}", p.description), color::TEXT_PRIMARY));
                }
            }
            if out.is_empty() {
                return CompatResult {
                    lines: Vec::new(),
                    exit_code: 1,
                    action: ShellAction::None,
                };
            }
            CompatResult::ok(out)
        }
        "-Q" | "-Qs" => {
            let q = if flag == "-Qs" {
                args.get(1).map(|s| s.to_ascii_lowercase()).unwrap_or_default()
            } else {
                String::new()
            };
            for p in &all {
                if p.installed && pkg_matches_query(p, &q) {
                    out.push((format!("{} {}", p.id, p.version), color::TERM_GREEN));
                }
            }
            if out.is_empty() && flag == "-Q" {
                out.push((String::from("(no packages installed yet)"), color::TEXT_MUTED));
            }
            CompatResult::ok(out)
        }
        "-Qi" | "-Si" => {
            let Some(id) = args.get(1) else {
                return err_one(format!("pacman {}: missing package name", flag));
            };
            let Some(p) = all.iter().find(|x| x.id == *id) else {
                return err_one(format!("error: package '{}' was not found", id));
            };
            if flag == "-Qi" && !p.installed {
                return err_one(format!("error: package '{}' was not found (not installed)", id));
            }
            out.push((format!("Name            : {}", p.id), color::TERM_CYAN));
            out.push((format!("Version         : {}", p.version), color::TEXT_PRIMARY));
            out.push((format!("Description     : {}", p.description), color::TEXT_PRIMARY));
            out.push((format!("Architecture    : {}", KERNEL_MACHINE), color::TEXT_PRIMARY));
            out.push((format!("Groups          : {}", p.category), color::TEXT_PRIMARY));
            out.push((format!("Installed Size  : {} KiB", p.size_kb), color::TEXT_PRIMARY));
            out.push((
                format!("Status          : {}", if p.installed { "installed" } else { "available" }),
                if p.installed { color::TERM_GREEN } else { color::TERM_AMBER },
            ));
            CompatResult::ok(out)
        }
        "-S" => {
            let targets: Vec<&str> = args[1..]
                .iter()
                .map(|s| s.as_str())
                .filter(|a| !a.starts_with('-'))
                .collect();
            if targets.is_empty() {
                return err_one("pacman -S: missing package target");
            }
            for t in targets {
                match install_unified_pkg(t) {
                    Ok((id, ver)) => {
                        out.push((
                            format!("installing {} ({})... done", id, ver),
                            color::TERM_GREEN,
                        ));
                    }
                    Err(e) => return err_one(format!("error: target not found: {} ({})", t, e)),
                }
            }
            CompatResult::with_action(out, 0, ShellAction::RefreshDesktop)
        }
        "-R" | "-Rs" | "-Rns" => {
            let Some(target) = args.get(1) else {
                return err_one("pacman -R: missing package target");
            };
            match remove_unified_pkg(target) {
                Ok(()) => CompatResult::with_action(
                    vec![(format!("removing {}... done", target), color::TERM_AMBER)],
                    0,
                    ShellAction::RefreshDesktop,
                ),
                Err(e) => err_one(format!("error: {}: {}", target, e)),
            }
        }
        other => err_one(format!("pacman: unsupported operation '{}'", other)),
    }
}

fn cmd_dnf(prog: &str, args: &[String]) -> CompatResult {
    let filtered: Vec<&str> = args
        .iter()
        .map(|s| s.as_str())
        .filter(|a| !matches!(*a, "-y" | "--assumeyes" | "-q" | "--quiet"))
        .collect();
    let sub = filtered.first().copied().unwrap_or("list");
    let all = collect_all_packages();
    let mut out: ShellOut = Vec::new();

    match sub {
        "list" => {
            let mode = filtered.get(1).copied().unwrap_or("all");
            out.push((
                format!("{:<22} {:<12} {}", "Package", "Version", "Repository"),
                color::TERM_CYAN,
            ));
            for p in &all {
                if mode == "installed" && !p.installed {
                    continue;
                }
                if mode == "available" && p.installed {
                    continue;
                }
                let repo = if p.installed {
                    "@wmos-installed"
                } else if p.from_store_live {
                    "wmos-store"
                } else {
                    "wmos-core"
                };
                out.push((
                    format!("{:<22} {:<12} {}", p.id, p.version, repo),
                    if p.installed { color::TERM_GREEN } else { color::TEXT_PRIMARY },
                ));
            }
            CompatResult::ok(out)
        }
        "search" => {
            let q = filtered.get(1).copied().unwrap_or("").to_ascii_lowercase();
            for p in &all {
                if pkg_matches_query(p, &q) {
                    out.push((
                        format!("{}.{} : {}", p.id, KERNEL_MACHINE, p.description),
                        color::TEXT_PRIMARY,
                    ));
                }
            }
            CompatResult::ok(out)
        }
        "info" => {
            let Some(id) = filtered.get(1).copied() else {
                return err_one(format!("Usage: {} info <package>", prog));
            };
            let Some(p) = all.iter().find(|x| x.id == id) else {
                return err_one(format!("Error: No matching Packages to list for '{}'", id));
            };
            out.push((format!("Name         : {}", p.id), color::TERM_CYAN));
            out.push((format!("Version      : {}", p.version), color::TEXT_PRIMARY));
            out.push((format!("Architecture : {}", KERNEL_MACHINE), color::TEXT_PRIMARY));
            out.push((format!("Size         : {} k", p.size_kb), color::TEXT_PRIMARY));
            out.push((format!("Summary      : {}", p.name), color::TEXT_PRIMARY));
            out.push((format!("Description  : {}", p.description), color::TEXT_MUTED));
            CompatResult::ok(out)
        }
        "install" => {
            let Some(target) = filtered.get(1).copied() else {
                return err_one(format!("Usage: {} install [-y] <package>", prog));
            };
            match install_unified_pkg(target) {
                Ok((id, ver)) => CompatResult::with_action(
                    vec![
                        (format!("Installing : {}-{}.{}", id, ver, KERNEL_MACHINE), color::TERM_GREEN),
                        (String::from("Complete!"), color::TERM_CYAN),
                    ],
                    0,
                    ShellAction::RefreshDesktop,
                ),
                Err(e) => err_one(format!("{}: unable to install '{}': {}", prog, target, e)),
            }
        }
        "remove" | "erase" => {
            let Some(target) = filtered.get(1).copied() else {
                return err_one(format!("Usage: {} remove [-y] <package>", prog));
            };
            match remove_unified_pkg(target) {
                Ok(()) => CompatResult::with_action(
                    vec![
                        (format!("Erasing    : {}", target), color::TERM_AMBER),
                        (String::from("Complete!"), color::TERM_CYAN),
                    ],
                    0,
                    ShellAction::RefreshDesktop,
                ),
                Err(e) => err_one(format!("{}: {}", prog, e)),
            }
        }
        "update" | "upgrade" | "check-update" => {
            out.push((
                format!(
                    "Last metadata expiration check: 0:00:00 ago ({} packages indexed).",
                    all.len()
                ),
                color::TERM_CYAN,
            ));
            out.push((String::from("Dependencies resolved.\nNothing to do.\nComplete!"), color::TERM_GREEN));
            CompatResult::ok(out)
        }
        "repolist" => {
            out.push((format!("{:<16} {}", "repo id", "repo name"), color::TERM_CYAN));
            out.push((
                format!("{:<16} WMOS Core Ports ({} pkgs)", "wmos-core", pkg::catalog().len()),
                color::TEXT_PRIMARY,
            ));
            out.push((
                format!(
                    "{:<16} WMOS Signed Store ({} apps)",
                    "wmos-store",
                    store_live::catalog().len()
                ),
                color::TEXT_PRIMARY,
            ));
            CompatResult::ok(out)
        }
        other => err_one(format!(
            "{}: unknown command '{}' (use list|search|info|install|remove|update)",
            prog, other
        )),
    }
}

fn cmd_apk(args: &[String]) -> CompatResult {
    let sub = args.first().map(|s| s.as_str()).unwrap_or("list");
    let all = collect_all_packages();
    let mut out: ShellOut = Vec::new();

    match sub {
        "update" => {
            out.push((
                format!("fetch wmos://v{}/main/x86_64/APKINDEX.tar.gz", KERNEL_RELEASE),
                color::TERM_CYAN,
            ));
            out.push((
                format!("OK: {} distinct packages available", all.len()),
                color::TERM_GREEN,
            ));
            CompatResult::ok(out)
        }
        "list" => {
            let only_inst = args.iter().any(|a| a == "-I" || a == "--installed");
            for p in &all {
                if only_inst && !p.installed {
                    continue;
                }
                let tag = if p.installed { " [installed]" } else { "" };
                out.push((
                    format!("{}-{} x86_64 {{{}}} ({}){}", p.id, p.version, p.category, p.name, tag),
                    if p.installed { color::TERM_GREEN } else { color::TEXT_PRIMARY },
                ));
            }
            CompatResult::ok(out)
        }
        "search" => {
            let q = args[1..]
                .iter()
                .find(|a| !a.starts_with('-'))
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            for p in &all {
                if pkg_matches_query(p, &q) {
                    out.push((
                        format!("{}-{} - {}", p.id, p.version, p.description),
                        color::TEXT_PRIMARY,
                    ));
                }
            }
            CompatResult::ok(out)
        }
        "info" => {
            if let Some(id) = args[1..].iter().find(|a| !a.starts_with('-')) {
                let Some(p) = all.iter().find(|x| x.id == *id) else {
                    return err_one(format!("apk info: package '{}' not found", id));
                };
                out.push((format!("{}-{} description:", p.id, p.version), color::TERM_CYAN));
                out.push((p.description.clone(), color::TEXT_PRIMARY));
                out.push((format!("size: {} KiB", p.size_kb), color::TEXT_MUTED));
            } else {
                for p in &all {
                    if p.installed {
                        out.push((p.id.clone(), color::TERM_GREEN));
                    }
                }
                if out.is_empty() {
                    out.push((String::from("(no packages installed)"), color::TEXT_MUTED));
                }
            }
            CompatResult::ok(out)
        }
        "add" => {
            let targets: Vec<&str> = args[1..]
                .iter()
                .map(|s| s.as_str())
                .filter(|a| !a.starts_with('-'))
                .collect();
            if targets.is_empty() {
                return err_one("Usage: apk add <pkg>...");
            }
            for t in targets {
                match install_unified_pkg(t) {
                    Ok((id, ver)) => {
                        out.push((format!("(1/1) Installing {} ({})", id, ver), color::TERM_GREEN));
                    }
                    Err(e) => return err_one(format!("ERROR: unable to select {}: {}", t, e)),
                }
            }
            out.push((String::from("OK: WMOS packages updated"), color::TERM_CYAN));
            CompatResult::with_action(out, 0, ShellAction::RefreshDesktop)
        }
        "del" => {
            let Some(target) = args[1..].iter().find(|a| !a.starts_with('-')) else {
                return err_one("Usage: apk del <pkg>");
            };
            match remove_unified_pkg(target) {
                Ok(()) => CompatResult::with_action(
                    vec![
                        (format!("(1/1) Purging {}", target), color::TERM_AMBER),
                        (String::from("OK: package removed"), color::TERM_CYAN),
                    ],
                    0,
                    ShellAction::RefreshDesktop,
                ),
                Err(e) => err_one(format!("ERROR: {}: {}", target, e)),
            }
        }
        other => err_one(format!(
            "apk: unknown command '{}' (use add|del|list|search|info|update)",
            other
        )),
    }
}

/// CI-safe extension for `apt`/`apt-get`: returns `None` for all subcommands verified in
/// `verify-qemu.sh` (`update`, `list`, `search`, `install`, `remove`, `purge`) so `shell.rs`
/// preserves exact legacy behavior and serial markers, while adding `show`/`upgrade`/`autoremove`/`policy`.
fn cmd_apt_ext(args: &[String]) -> Option<CompatResult> {
    let filtered: Vec<&str> = args
        .iter()
        .map(|s| s.as_str())
        .filter(|a| !matches!(*a, "-y" | "--yes" | "-q"))
        .collect();
    let sub = filtered.first().copied()?;
    match sub {
        "show" | "info" => {
            let Some(id) = filtered.get(1).copied() else {
                return Some(err_one("Usage: apt show <package>"));
            };
            let all = collect_all_packages();
            let Some(p) = all.iter().find(|x| x.id == id) else {
                return Some(err_one(format!("N: Unable to locate package {}", id)));
            };
            let mut out: ShellOut = Vec::new();
            out.push((format!("Package: {}", p.id), color::TERM_CYAN));
            out.push((format!("Version: {}", p.version), color::TEXT_PRIMARY));
            out.push((format!("Section: {}", p.category), color::TEXT_PRIMARY));
            out.push((format!("Installed-Size: {} kB", p.size_kb), color::TEXT_PRIMARY));
            out.push((format!("Description: {}", p.description), color::TEXT_MUTED));
            Some(CompatResult::ok(out))
        }
        "upgrade" | "dist-upgrade" | "full-upgrade" => Some(ok_one(
            String::from("0 upgraded, 0 newly installed, 0 to remove and 0 not upgraded."),
            color::TERM_GREEN,
        )),
        "autoremove" | "clean" | "autoclean" => Some(ok_one(
            String::from("0 upgraded, 0 newly installed, 0 to remove (cache clean)."),
            color::TERM_GREEN,
        )),
        "policy" => {
            let mut out: ShellOut = Vec::new();
            out.push((String::from("Package files:"), color::TERM_CYAN));
            out.push((
                format!(" 500 wmos://ports/{} main amd64 Packages", DISTRO_CODENAME),
                color::TEXT_PRIMARY,
            ));
            Some(CompatResult::ok(out))
        }
        _ => None,
    }
}

/// CI-safe extension for `dpkg`: returns `None` for `-i`/`--install`/`-r`/`--remove`/`-l`/`--list`
/// so `shell.rs` preserves 100% of `.deb` install markers in `verify-qemu.sh`.
fn cmd_dpkg_ext(args: &[String]) -> Option<CompatResult> {
    let flag = args.first().map(|s| s.as_str())?;
    match flag {
        "--print-architecture" => Some(ok_one(String::from("amd64"), color::TERM_CYAN)),
        "--print-foreign-architectures" => Some(ok_one(String::from("arm64"), color::TERM_CYAN)),
        "--version" => Some(ok_one(
            format!("WMOS 'dpkg' package management program version {} (amd64).", KERNEL_RELEASE),
            color::TERM_CYAN,
        )),
        "-s" | "--status" => {
            let Some(id) = args.get(1) else {
                return Some(err_one("dpkg: --status needs a package name"));
            };
            let all = collect_all_packages();
            let Some(p) = all.iter().find(|x| x.id == *id) else {
                return Some(err_one(format!("dpkg-query: package '{}' is not installed", id)));
            };
            let mut out: ShellOut = Vec::new();
            out.push((format!("Package: {}", p.id), color::TERM_CYAN));
            out.push((
                format!(
                    "Status: {}",
                    if p.installed {
                        "install ok installed"
                    } else {
                        "unknown ok not-installed"
                    }
                ),
                if p.installed { color::TERM_GREEN } else { color::TERM_AMBER },
            ));
            out.push((format!("Version: {}", p.version), color::TEXT_PRIMARY));
            out.push((String::from("Architecture: amd64"), color::TEXT_PRIMARY));
            out.push((format!("Description: {}", p.description), color::TEXT_MUTED));
            Some(CompatResult::ok(out))
        }
        "-L" | "--listfiles" => {
            let Some(id) = args.get(1) else {
                return Some(err_one("dpkg: --listfiles needs a package name"));
            };
            if let Some(p) = pkg::installed().into_iter().find(|x| x.id == *id) {
                let out = vec![
                    (format!("/{}", p.bundle_path), color::TEXT_PRIMARY),
                    (format!("/usr/share/applications/{}.desktop", p.id), color::TEXT_PRIMARY),
                ];
                Some(CompatResult::ok(out))
            } else {
                Some(err_one(format!("dpkg-query: package '{}' is not installed", id)))
            }
        }
        _ => None,
    }
}

// ============================================================================
// 6. Top-Level Dispatcher
// ============================================================================

pub fn dispatch(
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    ctx: &mut ShellContext<'_>,
) -> Option<CompatResult> {
    match prog {
        // Explicit pass-through to shell.rs battle-tested TLS 1.3/1.2 & CI-marker handlers
        "curl" | "ifconfig" => None,

        // System / Hardware / Kernel Info
        "uname" => Some(cmd_uname(args)),
        "nproc" => Some(cmd_nproc(args)),
        "arch" => Some(ok_one(String::from(KERNEL_MACHINE), color::TERM_CYAN)),
        "getconf" => Some(cmd_getconf(args)),
        "dmesg" => Some(cmd_dmesg(args)),
        "lsb_release" => Some(cmd_lsb_release(args)),
        "hostnamectl" => Some(cmd_hostnamectl(args, ctx)),
        "timedatectl" => Some(cmd_timedatectl(args)),
        "date" => Some(cmd_date(args)),
        "cal" => Some(cmd_cal(args)),
        "sleep" => Some(cmd_sleep(args)),
        "time" => Some(cmd_time(args, stdin, ctx)),
        "timeout" => Some(cmd_timeout(args, stdin, ctx)),
        "watch" => Some(cmd_watch(args, stdin, ctx)),
        "free" => Some(cmd_free(args)),
        "vmstat" => Some(cmd_vmstat(args)),
        "lsblk" => Some(cmd_lsblk(args)),
        "blkid" => Some(cmd_blkid()),
        "fdisk" => Some(cmd_fdisk(args)),
        "lsmod" => Some(cmd_lsmod()),
        "sysctl" => Some(cmd_sysctl(args, ctx)),

        // Users, Processes & Systemd
        "id" => Some(cmd_id(args)),
        "who" => Some(cmd_who(args)),
        "w" => Some(cmd_w()),
        "users" => Some(ok_one(auth::current_user().username, color::TERM_CYAN)),
        "groups" => Some(cmd_groups(args)),
        "logname" => Some(ok_one(auth::current_user().username, color::TERM_CYAN)),
        "ps" => cmd_ps(args),
        "pgrep" => Some(cmd_pgrep(args)),
        "pkill" => Some(cmd_pkill_or_killall("pkill", args)),
        "killall" => Some(cmd_pkill_or_killall("killall", args)),
        "kill" => Some(cmd_kill(args)),
        "top" | "htop" => Some(cmd_top(args)),
        "systemctl" => Some(cmd_systemctl(args)),
        "service" => Some(cmd_service(args)),
        "journalctl" => Some(cmd_journalctl(args)),

        // Linux Networking
        "ip" => Some(cmd_ip(args)),
        "ss" => Some(cmd_ss_or_netstat("ss", args)),
        "netstat" => Some(cmd_ss_or_netstat("netstat", args)),
        "route" => Some(CompatResult::ok(render_routing_table())),
        "arp" => Some(cmd_arp(args)),
        "dig" => Some(cmd_dig(args)),
        "host" => Some(cmd_host(args)),
        "traceroute" | "tracepath" => Some(cmd_traceroute(prog, args)),
        "wget" => Some(cmd_wget(args, ctx)),
        "nc" | "netcat" => Some(cmd_nc(args, stdin)),
        "nmcli" => Some(cmd_nmcli(args)),
        "iwconfig" => Some(cmd_iwconfig()),

        // Multi-Distro Package Managers
        "pacman" => Some(cmd_pacman(args)),
        "dnf" | "yum" => Some(cmd_dnf(prog, args)),
        "apk" => Some(cmd_apk(args)),
        "apt" | "apt-get" => cmd_apt_ext(args),
        "dpkg" => cmd_dpkg_ext(args),

        _ => None,
    }
}

// ============================================================================
// 7. Self-Test (`linux_sys_v72_selftest`)
// ============================================================================

fn join_out(res: &CompatResult) -> String {
    res.lines
        .iter()
        .map(|(s, _)| s.as_str())
        .collect::<Vec<&str>>()
        .join("\n")
}

fn run_test_cmd(prog: &str, args: &[&str], ctx: &mut ShellContext<'_>) -> Option<CompatResult> {
    let owned: Vec<String> = args.iter().map(|s| String::from(*s)).collect();
    dispatch(prog, &owned, None, ctx)
}

pub fn linux_sys_v72_selftest() -> bool {
    let mut cwd = String::from("/");
    let mut prev_cwd = String::from("/");
    let mut env = BTreeMap::new();
    env.insert(String::from("HOME"), String::from("/home/wmos"));
    let mut aliases = BTreeMap::new();
    let history: Vec<String> = Vec::new();
    let mut dir_stack: Vec<String> = Vec::new();
    let summary = BootSummary {
        limine_revision: 3,
        hhdm_offset: 0,
        memmap_entries: 0,
        total_ram_bytes: 256 * 1024 * 1024,
        usable_ram_bytes: 256 * 1024 * 1024,
        fb: FramebufferInfo {
            addr: core::ptr::null_mut(),
            width: 1280,
            height: 800,
            pitch: 1280 * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        },
    };

    let mut ctx = ShellContext {
        cwd: &mut cwd,
        prev_cwd: &mut prev_cwd,
        env: &mut env,
        aliases: &mut aliases,
        history: &history,
        dir_stack: &mut dir_stack,
        last_exit_code: 0,
        active_ui: UiPluginId::MacOs,
        active_theme: Theme::Dark,
        summary: &summary,
    };

    // 1. sys_date_cal
    let uname_ok = run_test_cmd("uname", &["-sr"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r) == format!("WMOS {}", KERNEL_RELEASE))
        .unwrap_or(false);
    let nproc_ok = run_test_cmd("nproc", &[], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).trim().parse::<usize>().unwrap_or(0) >= 1)
        .unwrap_or(false);
    let arch_ok = run_test_cmd("arch", &[], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).trim() == "x86_64")
        .unwrap_or(false);
    let date_now_ok = run_test_cmd("date", &["+%Y-%m-%d"], &mut ctx)
        .map(|r| {
            let s = join_out(&r);
            r.exit_code == 0 && s.len() == 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-'
        })
        .unwrap_or(false);
    let date_epoch0_ok = run_test_cmd("date", &["-d", "@0", "+%Y-%m-%d"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).trim() == "1970-01-01")
        .unwrap_or(false)
        && run_test_cmd("date", &["-d", "@1709164800", "+%Y-%m-%d"], &mut ctx)
            .map(|r| r.exit_code == 0 && join_out(&r).trim() == "2024-02-29")
            .unwrap_or(false);
    let cal_leap_ok = run_test_cmd("cal", &["2", "2024"], &mut ctx)
        .map(|r| {
            let s = join_out(&r);
            r.exit_code == 0 && s.contains("February 2024") && s.contains("29")
        })
        .unwrap_or(false);
    let lsb_ok = run_test_cmd("lsb_release", &["-is"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).trim() == "WMOS")
        .unwrap_or(false);
    let dmesg_ok = run_test_cmd("dmesg", &["-n", "5"], &mut ctx)
        .map(|r| r.exit_code == 0 && !r.lines.is_empty())
        .unwrap_or(false);
    let free_ok = run_test_cmd("free", &["-h"], &mut ctx)
        .map(|r| {
            let s = join_out(&r);
            r.exit_code == 0 && s.contains("Mem:") && s.contains("Swap:")
        })
        .unwrap_or(false);
    let sysctl_ok = run_test_cmd("sysctl", &["-n", "hw.ncpu"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).trim().parse::<usize>().unwrap_or(0) >= 1)
        .unwrap_or(false);

    let sys_date_cal = uname_ok
        && nproc_ok
        && arch_ok
        && date_now_ok
        && date_epoch0_ok
        && cal_leap_ok
        && lsb_ok
        && dmesg_ok
        && free_ok
        && sysctl_ok;

    // 2. proc_systemd
    let expected_user = auth::current_user().username;
    let id_ok = run_test_cmd("id", &["-un"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).trim() == expected_user)
        .unwrap_or(false);
    let pgrep_ok = run_test_cmd("pgrep", &["-l", "httpd"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("wmos-httpd"))
        .unwrap_or(false);
    let kill_l_ok = run_test_cmd("kill", &["-l"], &mut ctx)
        .map(|r| {
            let s = join_out(&r);
            r.exit_code == 0 && s.contains("SIGKILL") && s.contains("SIGTERM")
        })
        .unwrap_or(false);
    let sc_list_ok = run_test_cmd("systemctl", &["list-units"], &mut ctx)
        .map(|r| {
            let s = join_out(&r);
            r.exit_code == 0 && s.contains("wmos-httpd.service") && s.contains("9 loaded")
        })
        .unwrap_or(false);
    let sc_restart_ok = run_test_cmd("systemctl", &["restart", "wmos-spotlightd"], &mut ctx)
        .map(|r| r.exit_code == 0)
        .unwrap_or(false);
    let sc_active_ok = run_test_cmd("systemctl", &["is-active", "wmos-spotlightd"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).trim() == "active")
        .unwrap_or(false);
    let svc_all_ok = run_test_cmd("service", &["--status-all"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("wmos-httpd"))
        .unwrap_or(false);
    let journal_ok = run_test_cmd("journalctl", &["-n", "5"], &mut ctx)
        .map(|r| r.exit_code == 0 && !r.lines.is_empty())
        .unwrap_or(false);

    let proc_systemd = id_ok
        && pgrep_ok
        && kill_l_ok
        && sc_list_ok
        && sc_restart_ok
        && sc_active_ok
        && svc_all_ok
        && journal_ok;

    // 3. net_ip_ss
    let ip_addr_ok = run_test_cmd("ip", &["addr"], &mut ctx)
        .map(|r| {
            let s = join_out(&r);
            r.exit_code == 0 && s.contains("lo:") && s.contains("127.0.0.1")
        })
        .unwrap_or(false);
    let ip_route_ok = run_test_cmd("ip", &["route"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("dev "))
        .unwrap_or(false);
    let ip_link_ok = run_test_cmd("ip", &["link"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("eth0:"))
        .unwrap_or(false);
    let ss_ok = run_test_cmd("ss", &["-tuln"], &mut ctx)
        .map(|r| {
            let s = join_out(&r);
            r.exit_code == 0 && s.contains(":8080") && s.contains(":19997")
        })
        .unwrap_or(false);
    let netstat_ok = run_test_cmd("netstat", &["-rn"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("Destination"))
        .unwrap_or(false);
    let route_ok = run_test_cmd("route", &["-n"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("Destination"))
        .unwrap_or(false);
    let arp_ok = run_test_cmd("arp", &["-a"], &mut ctx)
        .map(|r| r.exit_code == 0 && !r.lines.is_empty())
        .unwrap_or(false);

    let net_ip_ss =
        ip_addr_ok && ip_route_ok && ip_link_ok && ss_ok && netstat_ok && route_ok && arp_ok;

    // 4. pkg_cli
    let pacman_ok = run_test_cmd("pacman", &["-Ss"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("sysbench"))
        .unwrap_or(false);
    let dnf_ok = run_test_cmd("dnf", &["list"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("sysbench"))
        .unwrap_or(false);
    let apk_ok = run_test_cmd("apk", &["search"], &mut ctx)
        .map(|r| r.exit_code == 0 && join_out(&r).contains("sysbench"))
        .unwrap_or(false);

    let pkg_cli = pacman_ok && dnf_ok && apk_ok;

    let all_ok = sys_date_cal && proc_systemd && net_ip_ss && pkg_cli;
    if all_ok {
        serial_println!(
            "[wmos] linux_sys_v72 selftest ok sys_date_cal=ok proc_systemd=ok net_ip_ss=ok pkg_cli=ok"
        );
    }
    all_ok
}
