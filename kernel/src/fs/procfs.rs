//! Linux-compatible live virtual filesystems: `/proc`, `/sys`, and `/dev` (`fs/procfs.rs`).
//!
//! Dynamically synthesizes kernel telemetry on every read directly from live PMM, Swap,
//! SMP, PIT, CPUID, mount table, scheduler, and Ring-3 process-table state (zero stale
//! static snapshots, 100% integer formatting with zero floating-point instructions).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;

use crate::arch::{pit, power, rtc, smp};
use crate::auth;
use crate::crypto;
use crate::fs;
use crate::mem::{pmm, swap};
use crate::serial_println;
use crate::task::{self, TaskState};
use crate::user::proc::{self, ProcInfo, ProcState};

/// Static Linux-compatible kernel version banner reported by `/proc/version`.
#[allow(dead_code)]
pub const PROC_VERSION: &str =
    "Linux version 6.1.0-wmos (WMOS v83.0.0 x86_64 SMP) #1 SMP PREEMPT\n";

/// Kernel release string reported by `/sys/kernel/osrelease`.
#[allow(dead_code)]
pub const SYS_OSRELEASE: &str = "6.1.0-wmos\n";

/// DMI product name reported by `/sys/class/dmi/id/product_name`.
#[allow(dead_code)]
pub const SYS_DMI_PRODUCT_NAME: &str = "WMOS Commercial Workstation v83.0.0\n";

/// Kernel sysctl `/proc/sys/kernel/io_uring_disabled` (`0` = enabled).
#[allow(dead_code)]
pub const PROC_IO_URING_DISABLED: &str = "0\n";

/// Kernel sysctl `/proc/sys/fs/inotify/max_user_watches`.
#[allow(dead_code)]
pub const PROC_INOTIFY_MAX_USER_WATCHES: &str = "65536\n";

/// Kernel sysctl `/proc/sys/fs/inotify/max_user_instances`.
#[allow(dead_code)]
pub const PROC_INOTIFY_MAX_USER_INSTANCES: &str = "128\n";

const DEFAULT_ZERO_READ_LEN: usize = 64;
const DEFAULT_URANDOM_READ_LEN: usize = 32;
const MAX_DEV_READ_LEN: usize = 65536;

/// Character device classification exposed under `/dev`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevNodeKind {
    Null,
    Zero,
    Urandom,
}

/// Linux-compatible character device descriptor (`major`, `minor`, permissions) for `/dev/*`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevDescriptor {
    pub name: &'static str,
    pub kind: DevNodeKind,
    pub major: u32,
    pub minor: u32,
    pub readable: bool,
    pub writable: bool,
}

/// Built-in `/dev` character device table with standard Linux `mem` class (`major = 1`) minor numbers.
#[allow(dead_code)]
pub const DEV_NODES: [DevDescriptor; 3] = [
    DevDescriptor {
        name: "null",
        kind: DevNodeKind::Null,
        major: 1,
        minor: 3,
        readable: true,
        writable: true,
    },
    DevDescriptor {
        name: "urandom",
        kind: DevNodeKind::Urandom,
        major: 1,
        minor: 9,
        readable: true,
        writable: true,
    },
    DevDescriptor {
        name: "zero",
        kind: DevNodeKind::Zero,
        major: 1,
        minor: 5,
        readable: true,
        writable: true,
    },
];

#[inline]
fn cpuid_query(leaf: u32, subleaf: u32) -> (u32, u32, u32, u32) {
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
            inout("ecx") subleaf => ecx,
            ebx_out = out(reg) ebx,
            lateout("edx") edx,
            options(nomem, preserves_flags)
        );
    }
    (eax, ebx, ecx, edx)
}

fn normalize_vpath(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let mut out = String::new();
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(seg);
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Returns `true` if `path` resides in the virtual `/proc`, `/sys`, or `/dev` namespaces.
#[allow(dead_code)]
pub fn is_virtual_path(path: &str) -> bool {
    let Some(norm) = normalize_vpath(path) else {
        return false;
    };
    norm == "proc"
        || norm.starts_with("proc/")
        || norm == "sys"
        || norm.starts_with("sys/")
        || norm == "dev"
        || norm.starts_with("dev/")
}

/// Returns `true` if `path` refers to a valid virtual directory under `/proc`, `/sys`, or `/dev`.
#[allow(dead_code)]
pub fn is_virtual_dir(path: &str) -> bool {
    list_dir(path).is_some()
}

/// Looks up the `/dev` character device descriptor for `path` (e.g. `"/dev/null"`, `"dev/urandom"`).
#[allow(dead_code)]
pub fn dev_descriptor(path: &str) -> Option<DevDescriptor> {
    let norm = normalize_vpath(path)?;
    let leaf = norm.strip_prefix("dev/")?;
    if leaf.contains('/') {
        return None;
    }
    DEV_NODES.iter().copied().find(|d| d.name == leaf)
}

/// Reads up to `len` bytes from a `/dev` character device (`null`, `zero`, or `urandom`).
#[allow(dead_code)]
pub fn read_dev(path: &str, len: usize) -> Option<Vec<u8>> {
    let desc = dev_descriptor(path)?;
    let capped = len.min(MAX_DEV_READ_LEN);
    match desc.kind {
        DevNodeKind::Null => Some(Vec::new()),
        DevNodeKind::Zero => Some(vec![0u8; capped]),
        DevNodeKind::Urandom => {
            let mut buf = vec![0u8; capped];
            if !buf.is_empty() {
                crypto::csprng_fill(&mut buf);
            }
            Some(buf)
        }
    }
}

fn online_cpus_or_bsp() -> Vec<smp::CpuInfo> {
    let all = smp::cpus();
    let online: Vec<smp::CpuInfo> = all.iter().copied().filter(|c| c.online).collect();
    if !online.is_empty() {
        return online;
    }
    if let Some(first) = all.first().copied() {
        return vec![first];
    }
    vec![smp::CpuInfo {
        index: 0,
        acpi_id: 0,
        lapic_id: 0,
        is_bsp: true,
        online: true,
        apic_ticks: 0,
        ipis: 0,
        jobs: 0,
        steals: 0,
        runq_depth: 0,
    }]
}

fn format_cpu_range_list(indices: &[usize]) -> String {
    if indices.is_empty() {
        return String::from("0");
    }
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();

    let mut out = String::new();
    let mut i = 0usize;
    while i < sorted.len() {
        let start = sorted[i];
        let mut end = start;
        while i + 1 < sorted.len() && sorted[i + 1] == end + 1 {
            i += 1;
            end = sorted[i];
        }
        if !out.is_empty() {
            out.push(',');
        }
        if start == end {
            out.push_str(&format!("{}", start));
        } else {
            out.push_str(&format!("{}-{}", start, end));
        }
        i += 1;
    }
    out
}

struct CpuHardwareIdent {
    vendor_id: String,
    model_name: String,
    family: u32,
    model: u32,
    stepping: u32,
    mhz: u32,
    flags: String,
}

fn probe_cpu_ident() -> CpuHardwareIdent {
    let (max_std, ebx0, ecx0, edx0) = cpuid_query(0, 0);
    let mut vendor_bytes = [0u8; 12];
    vendor_bytes[0..4].copy_from_slice(&ebx0.to_le_bytes());
    vendor_bytes[4..8].copy_from_slice(&edx0.to_le_bytes());
    vendor_bytes[8..12].copy_from_slice(&ecx0.to_le_bytes());
    let vendor_raw = core::str::from_utf8(&vendor_bytes).unwrap_or("WMOSx86_64  ").trim();
    let vendor_id = if vendor_raw.is_empty() {
        String::from("WMOSx86_64")
    } else {
        String::from(vendor_raw)
    };

    let (max_ext, _, _, _) = cpuid_query(0x8000_0000, 0);
    let model_name = if max_ext >= 0x8000_0004 {
        let mut brand = [0u8; 48];
        for leaf_off in 0..3u32 {
            let (a, b, c, d) = cpuid_query(0x8000_0002 + leaf_off, 0);
            let base = (leaf_off as usize) * 16;
            brand[base..base + 4].copy_from_slice(&a.to_le_bytes());
            brand[base + 4..base + 8].copy_from_slice(&b.to_le_bytes());
            brand[base + 8..base + 12].copy_from_slice(&c.to_le_bytes());
            brand[base + 12..base + 16].copy_from_slice(&d.to_le_bytes());
        }
        let nul = brand.iter().position(|&b| b == 0).unwrap_or(brand.len());
        let s = core::str::from_utf8(&brand[..nul]).unwrap_or("").trim();
        if s.is_empty() {
            String::from("WMOS x86_64 SMP Processor")
        } else {
            String::from(s)
        }
    } else {
        String::from("WMOS x86_64 SMP Processor")
    };

    let mut family = 6u32;
    let mut model = 0u32;
    let mut stepping = 0u32;
    let mut flag_list: Vec<&'static str> = Vec::new();

    if max_std >= 1 {
        let (eax1, _, ecx1, edx1) = cpuid_query(1, 0);
        stepping = eax1 & 0xF;
        let base_model = (eax1 >> 4) & 0xF;
        let base_family = (eax1 >> 8) & 0xF;
        let ext_model = (eax1 >> 16) & 0xF;
        let ext_family = (eax1 >> 20) & 0xFF;
        family = if base_family == 0xF {
            base_family + ext_family
        } else {
            base_family
        };
        model = if base_family == 6 || base_family == 0xF {
            (ext_model << 4) | base_model
        } else {
            base_model
        };

        let edx_bits: [(u32, &'static str); 16] = [
            (0, "fpu"),
            (1, "vme"),
            (2, "de"),
            (3, "pse"),
            (4, "tsc"),
            (5, "msr"),
            (6, "pae"),
            (8, "cx8"),
            (9, "apic"),
            (11, "sep"),
            (15, "cmov"),
            (19, "clflush"),
            (23, "mmx"),
            (24, "fxsr"),
            (25, "sse"),
            (26, "sse2"),
        ];
        for (bit, name) in edx_bits {
            if (edx1 & (1u32 << bit)) != 0 {
                flag_list.push(name);
            }
        }
        let ecx_bits: [(u32, &'static str); 8] = [
            (0, "pni"),
            (9, "ssse3"),
            (19, "sse4_1"),
            (20, "sse4_2"),
            (21, "x2apic"),
            (25, "aes"),
            (26, "xsave"),
            (30, "rdrand"),
        ];
        for (bit, name) in ecx_bits {
            if (ecx1 & (1u32 << bit)) != 0 {
                flag_list.push(name);
            }
        }
    }

    if max_ext >= 0x8000_0001 {
        let (_, _, _, edxe) = cpuid_query(0x8000_0001, 0);
        if (edxe & (1 << 11)) != 0 {
            flag_list.push("syscall");
        }
        if (edxe & (1 << 20)) != 0 {
            flag_list.push("nx");
        }
        if (edxe & (1 << 29)) != 0 {
            flag_list.push("lm");
        }
    }

    if max_std >= 7 {
        let (_, ebx7, ecx7, _) = cpuid_query(7, 0);
        if (ebx7 & (1 << 7)) != 0 {
            flag_list.push("smep");
        }
        if (ebx7 & (1 << 20)) != 0 {
            flag_list.push("smap");
        }
        if (ecx7 & (1 << 2)) != 0 {
            flag_list.push("umip");
        }
    }

    if flag_list.is_empty() {
        flag_list.push("fpu");
        flag_list.push("sse");
        flag_list.push("sse2");
        flag_list.push("syscall");
        flag_list.push("lm");
    }

    let pwr = power::status();
    let mhz = if pwr.cpu_base_mhz != 0 {
        pwr.cpu_base_mhz
    } else if pwr.cpu_max_mhz != 0 {
        pwr.cpu_max_mhz
    } else {
        2400
    };

    let mut flags = String::new();
    for (idx, f) in flag_list.iter().enumerate() {
        if idx > 0 {
            flags.push(' ');
        }
        flags.push_str(f);
    }

    CpuHardwareIdent {
        vendor_id,
        model_name,
        family,
        model,
        stepping,
        mhz,
        flags,
    }
}

fn gen_proc_uptime() -> String {
    let ticks = pit::ticks();
    let secs = pit::uptime_secs();
    let centis = ((ticks % pit::HZ) * 100) / pit::HZ;

    let online = online_cpus_or_bsp();
    let total_idle_ticks = ticks.saturating_mul(online.len() as u64);
    let idle_secs = total_idle_ticks / pit::HZ;
    let idle_centis = ((total_idle_ticks % pit::HZ) * 100) / pit::HZ;

    format!("{}.{:02} {}.{:02}\n", secs, centis, idle_secs, idle_centis)
}

fn gen_proc_meminfo() -> String {
    let pmm_st = pmm::stats();
    let swap_st = swap::stats();
    let fs_st = fs::stats();

    let mem_total_kb = (pmm_st.total_frames as u64).saturating_mul(4);
    let mem_free_kb = (pmm_st.free_frames as u64).saturating_mul(4);
    let cached_kb = (fs_st.total_bytes as u64) / 1024;
    let mem_avail_kb = mem_free_kb.saturating_add(cached_kb / 2).min(mem_total_kb);

    let swap_page_kb = (swap::SWAP_PAGE_SIZE as u64) / 1024;
    let swap_total_kb = (swap_st.total_slots as u64).saturating_mul(swap_page_kb);
    let swap_free_kb = (swap_st.total_slots.saturating_sub(swap_st.used_slots) as u64)
        .saturating_mul(swap_page_kb);

    format!(
        "MemTotal:       {:8} kB\n\
         MemFree:        {:8} kB\n\
         MemAvailable:   {:8} kB\n\
         Buffers:        {:8} kB\n\
         Cached:         {:8} kB\n\
         SwapCached:     {:8} kB\n\
         SwapTotal:      {:8} kB\n\
         SwapFree:       {:8} kB\n",
        mem_total_kb,
        mem_free_kb,
        mem_avail_kb,
        0u64,
        cached_kb,
        0u64,
        swap_total_kb,
        swap_free_kb
    )
}

fn gen_proc_cpuinfo() -> String {
    let ident = probe_cpu_ident();
    let cpus = online_cpus_or_bsp();
    let siblings = cpus.len();
    let mut out = String::new();

    for c in &cpus {
        out.push_str(&format!(
            "processor\t: {}\n\
             vendor_id\t: {}\n\
             cpu family\t: {}\n\
             model\t\t: {}\n\
             model name\t: {}\n\
             stepping\t: {}\n\
             cpu MHz\t\t: {}.000\n\
             cache size\t: 4096 KB\n\
             physical id\t: 0\n\
             siblings\t: {}\n\
             core id\t\t: {}\n\
             cpu cores\t: {}\n\
             apicid\t\t: {}\n\
             fpu\t\t: yes\n\
             fpu_exception\t: yes\n\
             wp\t\t: yes\n\
             flags\t\t: {}\n\
             address sizes\t: 48 bits physical, 48 bits virtual\n\n",
            c.index,
            ident.vendor_id,
            ident.family,
            ident.model,
            ident.model_name,
            ident.stepping,
            ident.mhz,
            siblings,
            c.index,
            siblings,
            c.lapic_id,
            ident.flags
        ));
    }

    out
}

fn gen_proc_mounts() -> String {
    let mut out = String::new();
    out.push_str("ramfs / ramfs rw,relatime 0 0\n");

    let disk_opts = if fs::is_disk_readonly() {
        "ro,relatime"
    } else {
        "rw,relatime"
    };
    if fs::is_disk_mounted() {
        out.push_str(&format!("/dev/sda1 /disk vfat {} 0 0\n", disk_opts));
    }
    if fs::is_usb_mounted() {
        out.push_str(&format!("/dev/sdb1 /usb vfat {} 0 0\n", disk_opts));
    }
    if fs::is_ext4_mounted() {
        out.push_str(&format!("/dev/vda /ext4 ext4 {} 0 0\n", disk_opts));
    }

    out.push_str("proc /proc proc rw,nosuid,nodev,noexec,relatime 0 0\n");
    out.push_str("sysfs /sys sysfs ro,nosuid,nodev,noexec,relatime 0 0\n");
    out.push_str("devtmpfs /dev devtmpfs rw,nosuid,relatime 0 0\n");
    out
}

fn gen_proc_stat() -> String {
    let pit_ticks = pit::ticks();
    let cpus = online_cpus_or_bsp();
    let procs = proc::list();
    let tasks = task::list();

    let mut agg_user = 0u64;
    let mut agg_sys = 0u64;
    let mut agg_idle = 0u64;
    let mut agg_irq = 0u64;
    let mut per_cpu_lines = String::new();

    for c in &cpus {
        let snap = smp::per_cpu_snapshot(c.lapic_id);
        let cpu_user = c.jobs.saturating_add(snap.runq_executed);
        let cpu_sys = c.apic_ticks.max(if c.is_bsp { pit_ticks } else { 0 });
        let cpu_idle = snap.idle_halts.saturating_add(pit_ticks);
        let cpu_irq = c.ipis.saturating_add(snap.resched_ipis);

        agg_user = agg_user.saturating_add(cpu_user);
        agg_sys = agg_sys.saturating_add(cpu_sys);
        agg_idle = agg_idle.saturating_add(cpu_idle);
        agg_irq = agg_irq.saturating_add(cpu_irq);

        per_cpu_lines.push_str(&format!(
            "cpu{} {} 0 {} {} 0 {} 0 0 0 0\n",
            c.index, cpu_user, cpu_sys, cpu_idle, cpu_irq
        ));
    }

    let ctxt = task::total_switches();
    let now_unix = rtc::unix_timestamp() as u64;
    let btime = now_unix.saturating_sub(pit::uptime_secs());
    let procs_running = procs
        .iter()
        .filter(|p| p.state == ProcState::Running)
        .count()
        .saturating_add(
            tasks
                .iter()
                .filter(|t| t.state == TaskState::Running)
                .count(),
        )
        .max(1);
    let total_processes = (procs.len() + tasks.len()).max(1);
    let total_intr = pit_ticks.saturating_add(agg_irq);

    format!(
        "cpu  {} 0 {} {} 0 {} 0 0 0 0\n\
         {}\
         intr {}\n\
         ctxt {}\n\
         btime {}\n\
         processes {}\n\
         procs_running {}\n\
         procs_blocked 0\n",
        agg_user,
        agg_sys,
        agg_idle,
        agg_irq,
        per_cpu_lines,
        total_intr,
        ctxt,
        btime,
        total_processes,
        procs_running
    )
}

fn gen_proc_loadavg() -> String {
    let cpus = online_cpus_or_bsp();
    let procs = proc::list();
    let tasks = task::list();

    let running_procs = procs
        .iter()
        .filter(|p| p.state == ProcState::Running)
        .count();
    let total_runq: usize = cpus.iter().map(|c| c.runq_depth).sum();
    let running_tasks = tasks
        .iter()
        .filter(|t| t.state == TaskState::Running)
        .count()
        .max(1);

    let runnable = (running_procs + total_runq).max(running_tasks);
    let total_entities = (procs.len() + tasks.len()).max(runnable);
    let last_pid = procs.iter().map(|p| p.pid).max().unwrap_or(1);

    // Pure integer fixed-point (hundredths) load average with zero floating-point operations.
    let online_cnt = (cpus.len() as u64).max(1);
    let load1_x100 = (runnable as u64).saturating_mul(100) / online_cnt;
    let load5_x100 = load1_x100.saturating_mul(75) / 100;
    let load15_x100 = load1_x100.saturating_mul(50) / 100;

    format!(
        "{}.{:02} {}.{:02} {}.{:02} {}/{} {}\n",
        load1_x100 / 100,
        load1_x100 % 100,
        load5_x100 / 100,
        load5_x100 % 100,
        load15_x100 / 100,
        load15_x100 % 100,
        runnable,
        total_entities,
        last_pid
    )
}

fn proc_state_linux_str(state: ProcState) -> &'static str {
    match state {
        ProcState::Running => "R (running)",
        ProcState::Exited => "Z (zombie)",
        ProcState::Killed => "X (dead)",
    }
}

fn program_basename(program: &str) -> &str {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return "wmos-task";
    }
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

fn format_pid_status(info: &ProcInfo, cpu_range: &str) -> String {
    let name = program_basename(&info.program);
    let state = proc_state_linux_str(info.state);
    let ticks_alive = if info.state == ProcState::Running {
        pit::ticks().saturating_sub(info.start_tick)
    } else {
        info.end_tick.saturating_sub(info.start_tick)
    };
    format!(
        "Name:\t{}\n\
         Umask:\t0022\n\
         State:\t{}\n\
         Tgid:\t{}\n\
         Pid:\t{}\n\
         PPid:\t{}\n\
         Uid:\t{}\t{}\t{}\t{}\n\
         Gid:\t{}\t{}\t{}\t{}\n\
         Threads:\t1\n\
         Cpus_allowed_list:\t{}\n\
         LastCpu:\t{}\n\
         CpuTicks:\t{}\n\
         ExitCode:\t{}\n",
        name,
        state,
        info.pid,
        info.pid,
        info.ppid,
        info.uid,
        info.uid,
        info.uid,
        info.uid,
        info.gid,
        info.gid,
        info.gid,
        info.gid,
        cpu_range,
        info.cpu_id,
        ticks_alive,
        info.exit_code
    )
}

fn format_kernel_init_status(cpu_range: &str) -> String {
    let user = auth::current_user();
    let pmm_st = pmm::stats();
    let rss_kb = (pmm_st.used_frames as u64).saturating_mul(4);
    let task_cnt = task::list().len().max(1);
    format!(
        "Name:\twmos-kernel\n\
         Umask:\t0022\n\
         State:\tR (running)\n\
         Tgid:\t1\n\
         Pid:\t1\n\
         PPid:\t0\n\
         Uid:\t{}\t{}\t{}\t{}\n\
         Gid:\t{}\t{}\t{}\t{}\n\
         VmRSS:\t{:8} kB\n\
         Threads:\t{}\n\
         Cpus_allowed_list:\t{}\n",
        user.uid,
        user.uid,
        user.uid,
        user.uid,
        user.gid,
        user.gid,
        user.gid,
        user.gid,
        rss_kb,
        task_cnt,
        cpu_range
    )
}

fn current_cpu_online_range() -> String {
    let cpus = online_cpus_or_bsp();
    let indices: Vec<usize> = cpus.iter().map(|c| c.index).collect();
    format_cpu_range_list(&indices)
}

fn gen_proc_self_status() -> String {
    let cpu_range = current_cpu_online_range();
    let procs = proc::list();
    if let Some(active) = procs.iter().rev().find(|p| p.state == ProcState::Running) {
        return format_pid_status(active, &cpu_range);
    }
    format_kernel_init_status(&cpu_range)
}

fn gen_proc_self_cmdline() -> Vec<u8> {
    let procs = proc::list();
    if let Some(active) = procs.iter().rev().find(|p| p.state == ProcState::Running) {
        let mut out = active.program.as_bytes().to_vec();
        out.push(0);
        return out;
    }
    b"/sbin/wmos-kernel\0".to_vec()
}

fn read_proc_pid(pid_str: &str, leaf: &str) -> Option<Vec<u8>> {
    let pid: u32 = pid_str.parse().ok()?;
    let cpu_range = current_cpu_online_range();
    if let Some(info) = proc::list().into_iter().find(|p| p.pid == pid) {
        return match leaf {
            "status" => Some(format_pid_status(&info, &cpu_range).into_bytes()),
            "cmdline" => {
                let mut bytes = info.program.into_bytes();
                bytes.push(0);
                Some(bytes)
            }
            _ => None,
        };
    }
    if pid == 1 {
        return match leaf {
            "status" => Some(format_kernel_init_status(&cpu_range).into_bytes()),
            "cmdline" => Some(b"/sbin/wmos-kernel\0".to_vec()),
            _ => None,
        };
    }
    None
}

/// Dynamically generates and returns the live bytes of a virtual file under `/proc`, `/sys`, or `/dev`.
#[allow(dead_code)]
pub fn read_virtual(path: &str) -> Option<Vec<u8>> {
    let norm = normalize_vpath(path)?;

    if let Some(rest) = norm.strip_prefix("proc/") {
        return match rest {
            "version" => Some(PROC_VERSION.as_bytes().to_vec()),
            "uptime" => Some(gen_proc_uptime().into_bytes()),
            "meminfo" => Some(gen_proc_meminfo().into_bytes()),
            "cpuinfo" => Some(gen_proc_cpuinfo().into_bytes()),
            "mounts" => Some(gen_proc_mounts().into_bytes()),
            "stat" => Some(gen_proc_stat().into_bytes()),
            "loadavg" => Some(gen_proc_loadavg().into_bytes()),
            "self/status" => Some(gen_proc_self_status().into_bytes()),
            "self/cmdline" => Some(gen_proc_self_cmdline()),
            "sys/kernel/io_uring_disabled" => Some(PROC_IO_URING_DISABLED.as_bytes().to_vec()),
            "sys/fs/inotify/max_user_watches" => {
                Some(PROC_INOTIFY_MAX_USER_WATCHES.as_bytes().to_vec())
            }
            "sys/fs/inotify/max_user_instances" => {
                Some(PROC_INOTIFY_MAX_USER_INSTANCES.as_bytes().to_vec())
            }
            "net/netlink" => Some(crate::arch::syscall::format_proc_net_netlink().into_bytes()),
            _ => {
                let (pid_str, leaf) = rest.split_once('/')?;
                if leaf.contains('/') {
                    return None;
                }
                read_proc_pid(pid_str, leaf)
            }
        };
    }

    if let Some(rest) = norm.strip_prefix("sys/") {
        return match rest {
            "class/dmi/id/product_name" => Some(SYS_DMI_PRODUCT_NAME.as_bytes().to_vec()),
            "class/dmi/id/sys_vendor" => Some(b"WMOS Systems\n".to_vec()),
            "class/dmi/id/bios_vendor" => Some(b"Limine UEFI/BIOS\n".to_vec()),
            "kernel/osrelease" => Some(SYS_OSRELEASE.as_bytes().to_vec()),
            "kernel/ostype" => Some(b"Linux\n".to_vec()),
            "kernel/version" => Some(b"#1 SMP PREEMPT WMOS v83.0.0\n".to_vec()),
            "devices/system/cpu/online" => {
                let mut s = current_cpu_online_range();
                s.push('\n');
                Some(s.into_bytes())
            }
            "devices/system/cpu/present" | "devices/system/cpu/possible" => {
                let total = smp::summary().total_cpus.max(1);
                let indices: Vec<usize> = (0..total).collect();
                let mut s = format_cpu_range_list(&indices);
                s.push('\n');
                Some(s.into_bytes())
            }
            _ => None,
        };
    }

    if let Some(desc) = dev_descriptor(&norm) {
        return match desc.kind {
            DevNodeKind::Null => Some(Vec::new()),
            DevNodeKind::Zero => Some(vec![0u8; DEFAULT_ZERO_READ_LEN]),
            DevNodeKind::Urandom => read_dev(&norm, DEFAULT_URANDOM_READ_LEN),
        };
    }

    None
}

/// Lists direct child entry names of a virtual directory under `/proc`, `/sys`, or `/dev`.
#[allow(dead_code)]
pub fn list_dir(path: &str) -> Option<Vec<String>> {
    let norm = normalize_vpath(path)?;

    match norm.as_str() {
        "proc" => {
            let mut entries = vec![
                String::from("cpuinfo"),
                String::from("loadavg"),
                String::from("meminfo"),
                String::from("mounts"),
                String::from("net"),
                String::from("self"),
                String::from("stat"),
                String::from("sys"),
                String::from("uptime"),
                String::from("version"),
            ];
            let mut pids: Vec<u32> = proc::list().into_iter().map(|p| p.pid).collect();
            if !pids.contains(&1) {
                pids.push(1);
            }
            pids.sort_unstable();
            pids.dedup();
            for pid in pids {
                entries.push(format!("{}", pid));
            }
            Some(entries)
        }
        "proc/net" => Some(vec![String::from("netlink")]),
        "proc/self" => Some(vec![String::from("cmdline"), String::from("status")]),
        "proc/sys" => Some(vec![String::from("fs"), String::from("kernel")]),
        "proc/sys/kernel" => Some(vec![String::from("io_uring_disabled")]),
        "proc/sys/fs" => Some(vec![String::from("inotify")]),
        "proc/sys/fs/inotify" => Some(vec![
            String::from("max_user_instances"),
            String::from("max_user_watches"),
        ]),
        "sys" => Some(vec![
            String::from("class"),
            String::from("devices"),
            String::from("kernel"),
        ]),
        "sys/class" => Some(vec![String::from("dmi")]),
        "sys/class/dmi" => Some(vec![String::from("id")]),
        "sys/class/dmi/id" => Some(vec![
            String::from("bios_vendor"),
            String::from("product_name"),
            String::from("sys_vendor"),
        ]),
        "sys/kernel" => Some(vec![
            String::from("osrelease"),
            String::from("ostype"),
            String::from("version"),
        ]),
        "sys/devices" => Some(vec![String::from("system")]),
        "sys/devices/system" => Some(vec![String::from("cpu")]),
        "sys/devices/system/cpu" => Some(vec![
            String::from("online"),
            String::from("possible"),
            String::from("present"),
        ]),
        "dev" => Some(
            DEV_NODES
                .iter()
                .map(|d| String::from(d.name))
                .collect(),
        ),
        _ => {
            if let Some(pid_str) = norm.strip_prefix("proc/") {
                if !pid_str.contains('/') {
                    let pid: u32 = pid_str.parse().ok()?;
                    let exists = pid == 1 || proc::get(pid).is_some();
                    if exists {
                        return Some(vec![String::from("cmdline"), String::from("status")]);
                    }
                }
            }
            None
        }
    }
}

/// Runs a comprehensive live verification across `/proc`, `/sys`, and `/dev` virtual nodes.
#[allow(dead_code)]
pub fn procfs_selftest() -> bool {
    if !is_virtual_path("/proc/version")
        || !is_virtual_path("/sys/kernel/osrelease")
        || !is_virtual_path("/dev/null")
        || is_virtual_path("/etc/hostname")
    {
        return false;
    }

    // 1. /proc/version
    let Some(ver_bytes) = read_virtual("/proc/version") else {
        return false;
    };
    if ver_bytes.as_slice() != PROC_VERSION.as_bytes() {
        return false;
    }

    // 2. /proc/meminfo
    let Some(mem_bytes) = read_virtual("/proc/meminfo") else {
        return false;
    };
    let Ok(mem_str) = core::str::from_utf8(&mem_bytes) else {
        return false;
    };
    if !mem_str.contains("MemTotal:")
        || !mem_str.contains("MemFree:")
        || !mem_str.contains("MemAvailable:")
        || !mem_str.contains("SwapTotal:")
        || !mem_str.contains("SwapFree:")
    {
        return false;
    }

    // 3. /proc/cpuinfo
    let Some(cpu_bytes) = read_virtual("/proc/cpuinfo") else {
        return false;
    };
    let Ok(cpu_str) = core::str::from_utf8(&cpu_bytes) else {
        return false;
    };
    if !cpu_str.contains("processor\t: 0")
        || !cpu_str.contains("vendor_id")
        || !cpu_str.contains("model name")
        || !cpu_str.contains("cpu MHz")
        || !cpu_str.contains("flags")
    {
        return false;
    }

    // 4. /proc/uptime, /proc/mounts, /proc/stat, /proc/loadavg, /proc/self/status
    let Some(up_bytes) = read_virtual("/proc/uptime") else {
        return false;
    };
    let Ok(up_str) = core::str::from_utf8(&up_bytes) else {
        return false;
    };
    if !up_str.contains('.') || !up_str.contains(' ') || !up_str.ends_with('\n') {
        return false;
    }

    let Some(mounts_bytes) = read_virtual("/proc/mounts") else {
        return false;
    };
    let Ok(mounts_str) = core::str::from_utf8(&mounts_bytes) else {
        return false;
    };
    if !mounts_str.contains("/ ramfs")
        || !mounts_str.contains("/proc proc")
        || !mounts_str.contains("/sys sysfs")
        || !mounts_str.contains("/dev devtmpfs")
    {
        return false;
    }

    let Some(stat_bytes) = read_virtual("/proc/stat") else {
        return false;
    };
    let Ok(stat_str) = core::str::from_utf8(&stat_bytes) else {
        return false;
    };
    if !stat_str.contains("cpu  ") || !stat_str.contains("ctxt ") {
        return false;
    }

    let Some(load_bytes) = read_virtual("/proc/loadavg") else {
        return false;
    };
    let Ok(load_str) = core::str::from_utf8(&load_bytes) else {
        return false;
    };
    if !load_str.contains('/') || !load_str.ends_with('\n') {
        return false;
    }

    let Some(self_bytes) = read_virtual("/proc/self/status") else {
        return false;
    };
    let Ok(self_str) = core::str::from_utf8(&self_bytes) else {
        return false;
    };
    if !self_str.contains("Pid:\t") || !self_str.contains("State:\t") {
        return false;
    }

    // 5. /sys/kernel/osrelease, /sys/class/dmi/id/product_name, /sys/devices/system/cpu/online
    let Some(osrel_bytes) = read_virtual("/sys/kernel/osrelease") else {
        return false;
    };
    if osrel_bytes.as_slice() != SYS_OSRELEASE.as_bytes() {
        return false;
    }
    if read_virtual("/sys/class/dmi/id/product_name")
        .as_deref()
        != Some(SYS_DMI_PRODUCT_NAME.as_bytes())
    {
        return false;
    }
    let Some(cpu_online) = read_virtual("/sys/devices/system/cpu/online") else {
        return false;
    };
    if cpu_online.is_empty() || !cpu_online.ends_with(b"\n") {
        return false;
    }

    // 6. /dev/null, /dev/zero, /dev/urandom
    if read_virtual("/dev/null").as_deref() != Some(&[][..]) {
        return false;
    }
    let Some(zero_bytes) = read_virtual("/dev/zero") else {
        return false;
    };
    if zero_bytes.is_empty() || zero_bytes.iter().any(|&b| b != 0) {
        return false;
    }
    let Some(rng1) = read_virtual("/dev/urandom") else {
        return false;
    };
    let Some(rng2) = read_virtual("/dev/urandom") else {
        return false;
    };
    if rng1.len() != DEFAULT_URANDOM_READ_LEN || rng2.len() != DEFAULT_URANDOM_READ_LEN || rng1 == rng2 {
        return false;
    }

    // 7. /proc/sys/* and /proc/net/netlink
    if read_virtual("/proc/sys/kernel/io_uring_disabled").as_deref()
        != Some(PROC_IO_URING_DISABLED.as_bytes())
    {
        return false;
    }
    if read_virtual("/proc/sys/fs/inotify/max_user_watches").as_deref()
        != Some(PROC_INOTIFY_MAX_USER_WATCHES.as_bytes())
    {
        return false;
    }
    if read_virtual("/proc/sys/fs/inotify/max_user_instances").as_deref()
        != Some(PROC_INOTIFY_MAX_USER_INSTANCES.as_bytes())
    {
        return false;
    }
    let Some(nl_bytes) = read_virtual("/proc/net/netlink") else {
        return false;
    };
    let Ok(nl_str) = core::str::from_utf8(&nl_bytes) else {
        return false;
    };
    if !nl_str.starts_with("sk       Eth Pid") {
        return false;
    }

    // 8. Directory listings for /proc, /sys, and /dev
    let Some(proc_entries) = list_dir("/proc") else {
        return false;
    };
    for req in ["version", "meminfo", "cpuinfo", "uptime", "mounts", "stat", "loadavg", "self"] {
        if !proc_entries.iter().any(|e| e == req) {
            return false;
        }
    }
    let Some(dev_entries) = list_dir("/dev") else {
        return false;
    };
    for req in ["null", "zero", "urandom"] {
        if !dev_entries.iter().any(|e| e == req) {
            return false;
        }
    }
    let Some(sys_entries) = list_dir("/sys") else {
        return false;
    };
    if !sys_entries.iter().any(|e| e == "kernel") {
        return false;
    }

    serial_println!(
        "[wmos] procfs selftest ok proc_entries={} dev_entries={} cpus={}",
        proc_entries.len(),
        dev_entries.len(),
        online_cpus_or_bsp().len()
    );
    true
}
