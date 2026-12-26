//! Native Ring-3 Real GNU GCC + GNU Binutils Driver & Toolchain Discovery (`/opt/gcc`).
//!
//! Discovers a full static musl-backed GNU GCC toolchain tree (mounted via FAT32 `WMOSGCC` at
//! `/opt/gcc`, or fallback `/disk/gcc` / `/usr`), executes real `gcc` (`cc1`, `as`, `ld`, `ar`,
//! `nm`, `objdump`, `strip`, `ranlib`, `readelf`) inside Ring-3 with complete `envp` propagation
//! (`GCC_EXEC_PREFIX`, `COMPILER_PATH`, `LIBRARY_PATH`, `CPATH`, `TMPDIR`, `PATH`), enforces
//! WMOS-safe static x86-64 linking defaults, and immediately releases multi-MiB ELF buffers
//! after execution.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::fs;
use crate::serial_println;
use crate::user::cc;
use crate::user::elf::{self, ExecOutput, SandboxPolicy};

/// Generous Ring-3 syscall ceiling for multi-stage GNU GCC (`gcc` -> `cc1` -> `as` -> `ld`).
const GCC_POLICY: SandboxPolicy = SandboxPolicy {
    max_syscalls: 5_000_000,
    allow_write: true,
};

const TMP_GCC_RUN_ELF: &str = "/tmp/wmos_gcc_run.elf";
const TMP_GCC_RUN_FS: &str = "tmp/wmos_gcc_run.elf";

/// Allowlisted GNU Binutils command names dispatched through [`invoke_binutil`].
pub const BINUTILS_ALLOWLIST: [&str; 8] = [
    "as", "ld", "ar", "nm", "objdump", "strip", "ranlib", "readelf",
];

/// Discovered layout of a mounted real GNU GCC + musl + Binutils toolchain tree.
#[allow(dead_code)]
#[derive(Clone)]
pub struct GccToolchainInfo {
    pub root: String,
    pub root_fs: String,
    pub gcc_path: String,
    pub cc1_path: Option<String>,
    pub libexec_dir: Option<String>,
    pub target_triple: String,
    pub gcc_version_dir: String,
    pub as_path: Option<String>,
    pub ld_path: Option<String>,
    pub ar_path: Option<String>,
    pub ranlib_path: Option<String>,
    pub strip_path: Option<String>,
    pub objdump_path: Option<String>,
    pub nm_path: Option<String>,
    pub readelf_path: Option<String>,
    pub libc_path: Option<String>,
    pub include_dir: Option<String>,
    pub lib_dir: String,
    pub gcc_exec_prefix: String,
    pub file_count: usize,
}

/// Output of a GNU GCC or GNU Binutils Ring-3 invocation.
#[allow(dead_code)]
pub struct GccInvokeResult {
    pub tool: String,
    pub exe_path: String,
    pub exit_code: i64,
    pub stdout: String,
    pub out_path: Option<String>,
    pub out_bytes: usize,
    pub run_exec: Option<ExecOutput>,
}

/// Output of a GNU GCC / multi-file Makefile build via [`run_gnu_makefile`].
pub struct GnuMakeResult {
    pub dir: String,
    pub cc_name: String,
    pub target: String,
    pub files: usize,
    pub out_bytes: usize,
    pub cleaned: bool,
    pub is_archive: bool,
    pub diagnostics: String,
}

/// Parsed and normalized GNU GCC invocation plan ready for Ring-3 execution.
#[allow(dead_code)]
#[derive(Clone)]
pub struct GccInvocationPlan {
    pub argv: Vec<String>,
    pub out_path: Option<String>,
    pub input_files: Vec<String>,
    pub run_after_compile: bool,
    pub run_args: Vec<String>,
    pub is_query_only: bool,
    pub is_full_link: bool,
    pub auto_static_added: bool,
    pub auto_no_pie_added: bool,
    pub auto_march_added: bool,
}

fn exec_gcc_binary(
    bin: &[u8],
    args: &[&str],
    envp: &[&str],
    exe_path: &str,
) -> Result<ExecOutput, &'static str> {
    elf::run_elf_with_io_and_env(bin, args, envp, &[], GCC_POLICY, false, Some(exe_path))
}

fn load_and_exec_binary(
    fs_path: &str,
    exe_path: &str,
    args: &[&str],
    envp: &[&str],
) -> Result<ExecOutput, String> {
    let bin = fs::read(fs_path)
        .ok_or_else(|| format!("GNU toolchain binary not found: {}", exe_path))?;
    let res = exec_gcc_binary(&bin, args, envp, exe_path)
        .map_err(|e| format!("Failed to execute {}: {}", exe_path, e));
    drop(bin);
    res
}

fn resolve_path_against(cwd: &str, raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::from("/");
    }
    let combined = if trimmed.starts_with('/') {
        String::from(trimmed)
    } else if trimmed == "~" {
        String::from("/home/wmos")
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        format!("/home/wmos/{}", rest)
    } else {
        let base = cwd.trim().trim_end_matches('/');
        if base.is_empty() || base == "/" {
            format!("/{}", trimmed)
        } else {
            format!("{}/{}", base, trimmed)
        }
    };

    let mut stack: Vec<&str> = Vec::new();
    for seg in combined.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            let _ = stack.pop();
        } else {
            stack.push(seg);
        }
    }
    if stack.is_empty() {
        String::from("/")
    } else {
        format!("/{}", stack.join("/"))
    }
}

fn probe_file_abs(fs_path: &str) -> Option<String> {
    let sz = fs::file_size(fs_path)?;
    if sz >= 16 {
        Some(format!("/{}", fs_path.trim_start_matches('/')))
    } else {
        None
    }
}

fn probe_tool_in_root(root_fs: &str, triple: &str, name: &str) -> Option<String> {
    let p1 = format!("{}/bin/{}", root_fs, name);
    if let Some(abs) = probe_file_abs(&p1) {
        return Some(abs);
    }
    let p2 = format!("{}/bin/{}-{}", root_fs, triple, name);
    if let Some(abs) = probe_file_abs(&p2) {
        return Some(abs);
    }
    let p3 = format!("{}/{}/bin/{}", root_fs, triple, name);
    probe_file_abs(&p3)
}

fn discover_cc1_in_root(root_fs: &str) -> Option<(String, String, String, String)> {
    for sub in ["libexec", "lib/gcc"] {
        let base = format!("{}/{}", root_fs, sub);
        let files = fs::list_files(&base);
        for f in files {
            let leaf = f.name.rsplit('/').next().unwrap_or("");
            if !leaf.eq_ignore_ascii_case("cc1") {
                continue;
            }
            let abs = format!("/{}", f.name.trim_start_matches('/'));
            let libexec_dir = abs
                .rsplit_once('/')
                .map(|(d, _)| String::from(d))
                .unwrap_or_else(|| format!("/{}/libexec/gcc/x86_64-linux-musl", root_fs));
            let mut triple = String::from("x86_64-linux-musl");
            let mut ver = String::from("unknown");
            let segs: Vec<&str> = f.name.split('/').collect();
            if let Some(gcc_idx) = segs.iter().position(|s| s.eq_ignore_ascii_case("gcc")) {
                if let Some(&t) = segs.get(gcc_idx + 1) {
                    if !t.is_empty() && !t.eq_ignore_ascii_case("cc1") {
                        triple = String::from(t);
                    }
                }
                if let Some(&v) = segs.get(gcc_idx + 2) {
                    if !v.is_empty() && !v.eq_ignore_ascii_case("cc1") {
                        ver = String::from(v);
                    }
                }
            }
            return Some((abs, libexec_dir, triple, ver));
        }
    }
    None
}

fn discover_at_root(root_fs: &str) -> Option<GccToolchainInfo> {
    let gcc_candidates = [
        format!("{}/bin/gcc", root_fs),
        format!("{}/bin/x86_64-linux-musl-gcc", root_fs),
        format!("{}/bin/x86_64-wmos-gcc", root_fs),
    ];
    let gcc_path = gcc_candidates.iter().find_map(|p| {
        let sz = fs::file_size(p)?;
        if sz >= 64 {
            Some(format!("/{}", p))
        } else {
            None
        }
    })?;

    let (cc1_path, libexec_dir, target_triple, gcc_version_dir) =
        match discover_cc1_in_root(root_fs) {
            Some((cc1, dir, triple, ver)) => (Some(cc1), Some(dir), triple, ver),
            None => (
                None,
                None,
                String::from("x86_64-linux-musl"),
                String::from("unknown"),
            ),
        };

    let as_path = probe_tool_in_root(root_fs, &target_triple, "as");
    let ld_path = probe_tool_in_root(root_fs, &target_triple, "ld");
    let ar_path = probe_tool_in_root(root_fs, &target_triple, "ar");
    let ranlib_path = probe_tool_in_root(root_fs, &target_triple, "ranlib");
    let strip_path = probe_tool_in_root(root_fs, &target_triple, "strip");
    let objdump_path = probe_tool_in_root(root_fs, &target_triple, "objdump");
    let nm_path = probe_tool_in_root(root_fs, &target_triple, "nm");
    let readelf_path = probe_tool_in_root(root_fs, &target_triple, "readelf");

    let libc_path = probe_file_abs(&format!("{}/lib/libc.a", root_fs))
        .or_else(|| probe_file_abs(&format!("{}/{}/lib/libc.a", root_fs, target_triple)));

    let include_dir = if fs::is_dir(&format!("{}/include", root_fs)) {
        Some(format!("/{}/include", root_fs))
    } else if fs::is_dir(&format!("{}/{}/include", root_fs, target_triple)) {
        Some(format!("/{}/{}/include", root_fs, target_triple))
    } else {
        None
    };

    let lib_dir = if fs::is_dir(&format!("{}/lib", root_fs)) {
        format!("/{}/lib", root_fs)
    } else if fs::is_dir(&format!("{}/{}/lib", root_fs, target_triple)) {
        format!("/{}/{}/lib", root_fs, target_triple)
    } else {
        format!("/{}/lib", root_fs)
    };

    let file_count = fs::list_files(root_fs).len();

    Some(GccToolchainInfo {
        root: format!("/{}", root_fs),
        root_fs: String::from(root_fs),
        gcc_path,
        cc1_path,
        libexec_dir,
        target_triple,
        gcc_version_dir,
        as_path,
        ld_path,
        ar_path,
        ranlib_path,
        strip_path,
        objdump_path,
        nm_path,
        readelf_path,
        libc_path,
        include_dir,
        lib_dir,
        gcc_exec_prefix: format!("/{}/lib/gcc/", root_fs),
        file_count,
    })
}

/// Discovers a real GNU GCC toolchain under `/opt/gcc`, `/disk/gcc`, or `/usr`.
pub fn toolchain_info() -> Option<GccToolchainInfo> {
    for root in ["opt/gcc", "disk/gcc", "usr"] {
        if let Some(info) = discover_at_root(root) {
            return Some(info);
        }
    }
    None
}

/// Returns `true` when a real GNU GCC toolchain binary (`bin/gcc`) is available on VFS.
pub fn is_real_gcc_available() -> bool {
    toolchain_info().is_some()
}

/// Builds the full POSIX `envp` vector for executing GNU GCC / Binutils inside Ring-3.
pub fn build_gcc_envp(tc: &GccToolchainInfo) -> Vec<String> {
    let compiler_path = match tc.libexec_dir {
        Some(ref dir) => format!("{}:{}/bin", dir, tc.root),
        None => format!(
            "{}/libexec/gcc/{}:{}/bin",
            tc.root, tc.target_triple, tc.root
        ),
    };
    let cpath = match tc.include_dir {
        Some(ref inc) => format!("{}:/disk/sdk/include", inc),
        None => format!("{}/include:/disk/sdk/include", tc.root),
    };
    vec![
        format!("PATH={}/bin:/disk/bin:/bin", tc.root),
        String::from("TMPDIR=/tmp"),
        String::from("HOME=/home/wmos"),
        format!("GCC_EXEC_PREFIX={}", tc.gcc_exec_prefix),
        format!("COMPILER_PATH={}", compiler_path),
        format!("LIBRARY_PATH={}:/disk/sdk", tc.lib_dir),
        format!("CPATH={}", cpath),
        String::from("LC_ALL=C"),
    ]
}

/// Formats a human-readable diagnostic report of the real GNU GCC toolchain and TinyCC fallback.
pub fn format_toolchain_status() -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(String::from("=== WMOS C/GNU Toolchain Status ==="));
    if let Some(info) = fs::gcc_disk_info() {
        let lbl = if info.volume_label.is_empty() {
            "WMOSGCC"
        } else {
            info.volume_label.as_str()
        };
        lines.push(format!(
            "GCC Disk : mounted at /opt/gcc (bus={} label={} files={} dirs={})",
            info.bus.name(),
            lbl,
            info.file_count,
            info.dir_count
        ));
    } else {
        lines.push(String::from(
            "GCC Disk : not mounted (attach FAT32 volume labeled WMOSGCC to mount /opt/gcc)",
        ));
    }

    if let Some(tc) = toolchain_info() {
        lines.push(format!(
            "GNU GCC  : READY (root={} target={} ver={} files={})",
            tc.root, tc.target_triple, tc.gcc_version_dir, tc.file_count
        ));
        lines.push(format!("  gcc    : {}", tc.gcc_path));
        lines.push(format!(
            "  cc1    : {}",
            tc.cc1_path.as_deref().unwrap_or("<missing>")
        ));
        lines.push(format!(
            "  as/ld  : {} | {}",
            tc.as_path.as_deref().unwrap_or("<missing>"),
            tc.ld_path.as_deref().unwrap_or("<missing>")
        ));
        lines.push(format!(
            "  ar/ran : {} | {}",
            tc.ar_path.as_deref().unwrap_or("<missing>"),
            tc.ranlib_path.as_deref().unwrap_or("<missing>")
        ));
        lines.push(format!(
            "  obj/str: {} | {}",
            tc.objdump_path.as_deref().unwrap_or("<missing>"),
            tc.strip_path.as_deref().unwrap_or("<missing>")
        ));
        lines.push(format!(
            "  libc.a : {} | include={}",
            tc.libc_path.as_deref().unwrap_or("<missing>"),
            tc.include_dir.as_deref().unwrap_or("<missing>")
        ));
    } else {
        lines.push(String::from(
            "GNU GCC  : unavailable (falling back to TinyCC for 'gcc')",
        ));
    }

    let tcc_ready = cc::is_available();
    lines.push(format!(
        "TinyCC   : {} (/disk/bin/tcc.elf + /disk/sdk/)",
        if tcc_ready { "READY" } else { "not mounted" }
    ));
    lines.push(format!(
        "Dispatch : 'gcc' -> {} | 'cc'/'tcc' -> TinyCC",
        if is_real_gcc_available() {
            "Real GNU GCC (/opt/gcc)"
        } else {
            "TinyCC fallback (/disk/bin/tcc.elf)"
        }
    ));
    lines.join("\n")
}

fn is_source_or_obj_file(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower.ends_with(".c")
        || lower.ends_with(".i")
        || lower.ends_with(".s")
        || lower.ends_with(".o")
        || lower.ends_with(".a")
        || lower.ends_with(".so")
}

/// Parses raw GNU GCC shell arguments into a normalized execution plan with WMOS Ring-3 safety flags.
pub fn prepare_gcc_invocation(raw_args: &[String], cwd: &str) -> GccInvocationPlan {
    let mut argv: Vec<String> = Vec::with_capacity(raw_args.len() + 6);
    argv.push(String::from("gcc"));

    let mut input_files: Vec<String> = Vec::new();
    let mut out_path: Option<String> = None;
    let mut run_after_compile = false;
    let mut run_args: Vec<String> = Vec::new();

    let mut has_c = false;
    let mut has_s = false;
    let mut has_e = false;
    let mut has_shared = false;
    let mut has_static = false;
    let mut has_no_pie = false;
    let mut has_pie = false;
    let mut has_march = false;
    let mut has_v = false;
    let mut has_version = false;
    let mut has_dumpmachine = false;
    let mut has_dumpversion = false;
    let mut has_help = false;

    let mut after_double_dash = false;
    let mut i = 0usize;
    while i < raw_args.len() {
        let tok = raw_args[i].as_str();
        if after_double_dash {
            run_args.push(String::from(tok));
            i += 1;
            continue;
        }
        if tok == "--" && run_after_compile {
            after_double_dash = true;
            i += 1;
            continue;
        }
        if tok == "--run" || tok == "-run" {
            run_after_compile = true;
            i += 1;
            continue;
        }

        // In `--run <src.c> [prog_args...]`, trailing tokens after source files that are not
        // compiler flags or C/object inputs are forwarded to the compiled Ring-3 program.
        if run_after_compile && !input_files.is_empty() && !tok.starts_with('-') && !is_source_or_obj_file(tok) {
            run_args.push(String::from(tok));
            i += 1;
            continue;
        }

        match tok {
            "-c" => {
                has_c = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-S" => {
                has_s = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-E" => {
                has_e = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-shared" => {
                has_shared = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-static" => {
                has_static = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-no-pie" | "-nopie" | "-fno-pie" => {
                if tok != "-fno-pie" {
                    has_no_pie = true;
                }
                argv.push(String::from(tok));
                i += 1;
            }
            "-pie" | "-static-pie" => {
                has_pie = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-v" => {
                has_v = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "--version" => {
                has_version = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-dumpmachine" => {
                has_dumpmachine = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-dumpversion" | "-dumpfullversion" => {
                has_dumpversion = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "--help" | "-help" => {
                has_help = true;
                argv.push(String::from(tok));
                i += 1;
            }
            "-o" if i + 1 < raw_args.len() => {
                let resolved = resolve_path_against(cwd, &raw_args[i + 1]);
                out_path = Some(resolved.clone());
                argv.push(String::from("-o"));
                argv.push(resolved);
                i += 2;
            }
            "-I" | "-L" | "-isystem" | "-include" if i + 1 < raw_args.len() => {
                let resolved = resolve_path_against(cwd, &raw_args[i + 1]);
                argv.push(String::from(tok));
                argv.push(resolved);
                i += 2;
            }
            "-D" | "-U" | "-l" | "-x" | "-Xlinker" | "-MT" | "-MF" if i + 1 < raw_args.len() => {
                argv.push(String::from(tok));
                argv.push(raw_args[i + 1].clone());
                i += 2;
            }
            other if other.starts_with("-o") && other.len() > 2 => {
                let resolved = resolve_path_against(cwd, &other[2..]);
                out_path = Some(resolved.clone());
                argv.push(String::from("-o"));
                argv.push(resolved);
                i += 1;
            }
            other if other.starts_with("-I") && other.len() > 2 => {
                let dir = &other[2..];
                let resolved = resolve_path_against(cwd, dir);
                argv.push(format!("-I{}", resolved));
                i += 1;
            }
            other if other.starts_with("-L") && other.len() > 2 => {
                let dir = &other[2..];
                let resolved = resolve_path_against(cwd, dir);
                argv.push(format!("-L{}", resolved));
                i += 1;
            }
            other if other.starts_with("-march=") => {
                has_march = true;
                argv.push(String::from(other));
                i += 1;
            }
            other if other.starts_with('-') => {
                argv.push(String::from(other));
                i += 1;
            }
            pos => {
                let resolved = resolve_path_against(cwd, pos);
                input_files.push(resolved.clone());
                argv.push(resolved);
                i += 1;
            }
        }
    }

    let is_query_only = has_version
        || has_dumpmachine
        || has_dumpversion
        || has_help
        || (has_v && input_files.is_empty());

    let is_full_link = !is_query_only && !has_c && !has_s && !has_e && !has_shared && !has_v;

    if run_after_compile && out_path.is_none() && !is_query_only {
        out_path = Some(String::from(TMP_GCC_RUN_ELF));
        argv.push(String::from("-o"));
        argv.push(String::from(TMP_GCC_RUN_ELF));
    } else if out_path.is_none() && !is_query_only && !has_e && !input_files.is_empty() {
        let leaf = input_files[0].rsplit('/').next().unwrap_or("a");
        let stem = leaf.rsplit_once('.').map(|(s, _)| s).unwrap_or(leaf);
        let default_out = if has_c {
            resolve_path_against(cwd, &format!("{}.o", stem))
        } else if has_s {
            resolve_path_against(cwd, &format!("{}.s", stem))
        } else {
            resolve_path_against(cwd, "a.out")
        };
        out_path = Some(default_out.clone());
        argv.push(String::from("-o"));
        argv.push(default_out);
    }

    let mut auto_march_added = false;
    if !is_query_only && !has_e && !has_march {
        argv.push(String::from("-march=x86-64"));
        auto_march_added = true;
    }

    let mut auto_static_added = false;
    let mut auto_no_pie_added = false;
    if is_full_link && !has_static {
        argv.push(String::from("-static"));
        auto_static_added = true;
        if !has_no_pie && !has_pie {
            argv.push(String::from("-no-pie"));
            auto_no_pie_added = true;
        }
    }

    GccInvocationPlan {
        argv,
        out_path,
        input_files,
        run_after_compile,
        run_args,
        is_query_only,
        is_full_link,
        auto_static_added,
        auto_no_pie_added,
        auto_march_added,
    }
}

/// Queries the real GNU GCC version by executing `<root>/bin/gcc --version` in Ring-3.
pub fn version() -> Result<String, String> {
    let tc = toolchain_info().ok_or_else(|| {
        String::from("Real GNU GCC toolchain not mounted (/opt/gcc/bin/gcc not found)")
    })?;
    let env_owned = build_gcc_envp(&tc);
    let env_refs: Vec<&str> = env_owned.iter().map(|s| s.as_str()).collect();
    let gcc_fs = tc.gcc_path.trim_start_matches('/');
    let res = load_and_exec_binary(gcc_fs, &tc.gcc_path, &["gcc", "--version"], &env_refs)?;
    if res.exit_code != 0 {
        return Err(format!(
            "gcc --version failed (exit={}): {}",
            res.exit_code,
            res.stdout.trim()
        ));
    }
    let first_line = res
        .stdout
        .lines()
        .next()
        .unwrap_or("gcc (WMOS x86_64-linux-musl)")
        .trim();
    serial_println!("[wmos] gnu-gcc version ok {}", first_line);
    Ok(String::from(first_line))
}

/// Invokes real GNU GCC (`<root>/bin/gcc`) inside Ring-3 with full flags, envp, and optional `--run`.
pub fn invoke_gcc(raw_args: &[String], cwd: &str) -> Result<GccInvokeResult, String> {
    let tc = toolchain_info().ok_or_else(|| {
        String::from("Real GNU GCC toolchain not mounted (/opt/gcc/bin/gcc not found)")
    })?;
    let _ = fs::mkdir("tmp");

    let plan = prepare_gcc_invocation(raw_args, cwd);
    let env_owned = build_gcc_envp(&tc);
    let env_refs: Vec<&str> = env_owned.iter().map(|s| s.as_str()).collect();
    let mut exec_argv_owned: Vec<String> = Vec::with_capacity(plan.argv.len() + 4);
    exec_argv_owned.push(tc.gcc_path.clone());
    if !plan.is_query_only {
        let has_sysroot = plan
            .argv
            .iter()
            .any(|a| a == "--sysroot" || a.starts_with("--sysroot="));
        if !has_sysroot {
            exec_argv_owned.push(format!("--sysroot={}", tc.root));
        }
        exec_argv_owned.push(format!("-B{}/bin", tc.root));
        exec_argv_owned.push(format!("-B{}/lib", tc.root));
    }
    for a in plan.argv.iter().skip(1) {
        exec_argv_owned.push(a.clone());
    }
    let arg_refs: Vec<&str> = exec_argv_owned.iter().map(|s| s.as_str()).collect();
    let gcc_fs = tc.gcc_path.trim_start_matches('/');

    let res = load_and_exec_binary(gcc_fs, &tc.gcc_path, &arg_refs, &env_refs)?;
    if res.exit_code != 0 {
        let diag = res.stdout.trim();
        return Err(if diag.is_empty() {
            format!("gcc exited with code {}", res.exit_code)
        } else {
            String::from(diag)
        });
    }

    if plan.is_query_only {
        let first = res.stdout.lines().next().unwrap_or("gcc").trim();
        serial_println!("[wmos] gnu-gcc version ok {}", first);
        return Ok(GccInvokeResult {
            tool: String::from("gcc"),
            exe_path: tc.gcc_path,
            exit_code: res.exit_code,
            stdout: res.stdout,
            out_path: None,
            out_bytes: 0,
            run_exec: None,
        });
    }

    let out_bytes = match plan.out_path {
        Some(ref p) => fs::file_size(p.trim_start_matches('/')).unwrap_or(0),
        None => 0,
    };

    serial_println!(
        "[wmos] gnu-gcc compile ok out={} bytes={} exit={}",
        plan.out_path.as_deref().unwrap_or("<stdout>"),
        out_bytes,
        res.exit_code
    );

    let mut run_exec: Option<ExecOutput> = None;
    if plan.run_after_compile {
        let out_abs = plan
            .out_path
            .as_deref()
            .unwrap_or(TMP_GCC_RUN_ELF);
        let out_fs = out_abs.trim_start_matches('/');
        let bin = fs::read(out_fs)
            .ok_or_else(|| format!("Compiled GNU GCC ELF missing before --run: {}", out_abs))?;
        let prog_name = out_abs.rsplit('/').next().unwrap_or("wmos_gcc_run.elf");
        let mut exec_argv: Vec<&str> = Vec::with_capacity(1 + plan.run_args.len());
        exec_argv.push(prog_name);
        for a in &plan.run_args {
            exec_argv.push(a.as_str());
        }
        let exec_res = elf::run_elf_with_io_and_env(
            &bin,
            &exec_argv,
            &env_refs,
            &[],
            SandboxPolicy::default_unrestricted(),
            true,
            Some(out_abs),
        )
        .map_err(|e| format!("GNU GCC output execution failed: {}", e));
        drop(bin);
        if out_abs == TMP_GCC_RUN_ELF {
            let _ = fs::remove(TMP_GCC_RUN_FS);
        }
        let exec = exec_res?;
        serial_println!(
            "[wmos] gnu-gcc run ok out={} exit={} bytes={}",
            out_abs,
            exec.exit_code,
            exec.stdout.len()
        );
        run_exec = Some(exec);
    }

    Ok(GccInvokeResult {
        tool: String::from("gcc"),
        exe_path: tc.gcc_path,
        exit_code: res.exit_code,
        stdout: res.stdout,
        out_path: plan.out_path,
        out_bytes,
        run_exec,
    })
}

/// Returns `true` if `tool` is an allowlisted GNU Binutils command.
pub fn is_allowed_binutil(tool: &str) -> bool {
    BINUTILS_ALLOWLIST.contains(&tool)
}

/// Builds normalized `argv` for a GNU Binutils tool, preserving `ar` modifier flags cleanly.
pub fn prepare_binutil_argv(tool: &str, raw_args: &[String], cwd: &str) -> Vec<String> {
    let mut argv: Vec<String> = Vec::with_capacity(1 + raw_args.len());
    argv.push(String::from(tool));
    let mut i = 0usize;
    let mut ar_ops_seen = false;
    while i < raw_args.len() {
        let tok = raw_args[i].as_str();
        if tool == "ar" && !ar_ops_seen && !tok.starts_with('-') {
            ar_ops_seen = true;
            argv.push(String::from(tok));
            i += 1;
            continue;
        }
        match tok {
            "-o" | "-L" | "-T" if i + 1 < raw_args.len() => {
                argv.push(String::from(tok));
                argv.push(resolve_path_against(cwd, &raw_args[i + 1]));
                i += 2;
            }
            other if other.starts_with("-o") && other.len() > 2 => {
                argv.push(String::from("-o"));
                argv.push(resolve_path_against(cwd, &other[2..]));
                i += 1;
            }
            other if other.starts_with("-L") && other.len() > 2 => {
                argv.push(format!("-L{}", resolve_path_against(cwd, &other[2..])));
                i += 1;
            }
            other if other.starts_with('-') => {
                argv.push(String::from(other));
                i += 1;
            }
            pos => {
                argv.push(resolve_path_against(cwd, pos));
                i += 1;
            }
        }
    }
    argv
}

/// Executes an allowlisted GNU Binutils program (`as`, `ld`, `ar`, `nm`, `objdump`, `strip`, `ranlib`, `readelf`).
pub fn invoke_binutil(tool: &str, raw_args: &[String], cwd: &str) -> Result<GccInvokeResult, String> {
    if !is_allowed_binutil(tool) {
        return Err(format!("Unsupported GNU binutil tool: {}", tool));
    }
    let tc = toolchain_info().ok_or_else(|| {
        format!(
            "{}: GNU Binutils requires /opt/gcc toolchain disk (label WMOSGCC)",
            tool
        )
    })?;
    let exe_path = match tool {
        "as" => tc.as_path.clone(),
        "ld" => tc.ld_path.clone(),
        "ar" => tc.ar_path.clone(),
        "nm" => tc.nm_path.clone(),
        "objdump" => tc.objdump_path.clone(),
        "strip" => tc.strip_path.clone(),
        "ranlib" => tc.ranlib_path.clone(),
        "readelf" => tc.readelf_path.clone(),
        _ => None,
    }
    .ok_or_else(|| format!("GNU binutil '{}' not found under {}", tool, tc.root))?;

    let _ = fs::mkdir("tmp");
    let argv_owned = prepare_binutil_argv(tool, raw_args, cwd);
    let arg_refs: Vec<&str> = argv_owned.iter().map(|s| s.as_str()).collect();
    let env_owned = build_gcc_envp(&tc);
    let env_refs: Vec<&str> = env_owned.iter().map(|s| s.as_str()).collect();
    let exe_fs = exe_path.trim_start_matches('/');

    let res = load_and_exec_binary(exe_fs, &exe_path, &arg_refs, &env_refs)?;
    if res.exit_code != 0 {
        let diag = res.stdout.trim();
        return Err(if diag.is_empty() {
            format!("{} exited with code {}", tool, res.exit_code)
        } else {
            String::from(diag)
        });
    }

    serial_println!("[wmos] gnu-binutil ok tool={} exit=0", tool);
    Ok(GccInvokeResult {
        tool: String::from(tool),
        exe_path,
        exit_code: res.exit_code,
        stdout: res.stdout,
        out_path: None,
        out_bytes: 0,
        run_exec: None,
    })
}

fn expand_make_vars(raw: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = String::from(raw);
    for _ in 0..4 {
        let mut changed = false;
        let bytes = out.as_bytes();
        let mut rebuilt = String::with_capacity(out.len());
        let mut idx = 0usize;
        while idx < bytes.len() {
            if bytes[idx] == b'$' && idx + 1 < bytes.len() {
                let open = bytes[idx + 1];
                if open == b'(' || open == b'{' {
                    let close = if open == b'(' { b')' } else { b'}' };
                    if let Some(rel_end) = bytes[idx + 2..].iter().position(|&b| b == close) {
                        let key = &out[idx + 2..idx + 2 + rel_end];
                        if let Some(val) = vars.get(key) {
                            rebuilt.push_str(val);
                            changed = true;
                        }
                        idx = idx + 3 + rel_end;
                        continue;
                    }
                }
            }
            if let Some(ch) = out[idx..].chars().next() {
                rebuilt.push(ch);
                idx += ch.len_utf8();
            } else {
                break;
            }
        }
        out = rebuilt;
        if !changed {
            break;
        }
    }
    out
}

fn parse_makefile_vars(text: &str, dir_norm: &str) -> BTreeMap<String, String> {
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    vars.insert(String::from("CURDIR"), String::from(dir_norm));

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, op, val_raw) = if let Some((k, v)) = line.split_once("+=") {
            (k.trim(), "+=", v.trim())
        } else if let Some((k, v)) = line.split_once(":=") {
            (k.trim(), ":=", v.trim())
        } else if let Some((k, v)) = line.split_once("?=") {
            (k.trim(), "?=", v.trim())
        } else if let Some((k, v)) = line.split_once('=') {
            (k.trim(), "=", v.trim())
        } else {
            continue;
        };
        if key.is_empty() || key.contains(' ') || key.contains(':') {
            continue;
        }
        let expanded = expand_make_vars(val_raw, &vars);
        let key_up = key.to_ascii_uppercase();
        match op {
            "+=" => {
                let entry = vars.entry(key_up).or_default();
                if !entry.is_empty() && !expanded.is_empty() {
                    entry.push(' ');
                }
                entry.push_str(&expanded);
            }
            "?=" => {
                vars.entry(key_up).or_insert(expanded);
            }
            _ => {
                vars.insert(key_up, expanded);
            }
        }
    }
    vars
}

/// Returns `true` if `<dir_abs>/Makefile` explicitly declares `CC=gcc` (or `x86_64-wmos-gcc`).
pub fn makefile_requests_gcc(dir_abs: &str) -> bool {
    let dir_clean = dir_abs.trim().trim_end_matches('/');
    let dir_norm = if dir_clean.is_empty() { "/" } else { dir_clean };
    let mk_fs = if dir_norm == "/" {
        String::from("Makefile")
    } else {
        format!("{}/Makefile", dir_norm.trim_start_matches('/'))
    };
    let Some(text) = fs::read_to_string(&mk_fs) else {
        return false;
    };
    let vars = parse_makefile_vars(&text, dir_norm);
    vars.get("CC").map_or(false, |cc_val| {
        let v = cc_val.trim();
        v.eq_ignore_ascii_case("gcc")
            || v.ends_with("/gcc")
            || v.eq_ignore_ascii_case("x86_64-wmos-gcc")
    })
}

/// Builds or cleans a multi-file C project from `<dir_abs>/Makefile` using real GNU GCC (`CC=gcc`)
/// with `.c -> .o -> .elf` and static `.a` archive (`ar` + `ranlib`) support, or `CC=tcc` fallback.
pub fn run_gnu_makefile(dir_abs: &str, clean_only: bool) -> Result<GnuMakeResult, String> {
    let dir_clean = dir_abs.trim().trim_end_matches('/');
    let dir_norm = if dir_clean.is_empty() { "/" } else { dir_clean };
    let mk_fs = if dir_norm == "/" {
        String::from("Makefile")
    } else {
        format!("{}/Makefile", dir_norm.trim_start_matches('/'))
    };
    let text = fs::read_to_string(&mk_fs)
        .ok_or_else(|| format!("Makefile not found at /{}", mk_fs))?;
    let vars = parse_makefile_vars(&text, dir_norm);

    let target_raw = vars
        .get("TARGET")
        .or_else(|| vars.get("OUT"))
        .map(|s| s.trim())
        .unwrap_or("");
    if target_raw.is_empty() {
        return Err(String::from("Makefile missing TARGET=<output.elf|libfoo.a>"));
    }
    let target = resolve_path_against(dir_norm, target_raw);

    let srcs_raw = vars
        .get("SRCS")
        .or_else(|| vars.get("SOURCES"))
        .cloned()
        .unwrap_or_default();
    let srcs: Vec<String> = srcs_raw
        .split_whitespace()
        .map(|tok| resolve_path_against(dir_norm, tok))
        .collect();

    let cc_name = vars
        .get("CC")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("gcc");
    let ar_name = vars
        .get("AR")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("ar");
    let cflags: Vec<String> = vars
        .get("CFLAGS")
        .or_else(|| vars.get("FLAGS"))
        .map(|s| s.split_whitespace().map(String::from).collect())
        .unwrap_or_default();
    let ldflags: Vec<String> = vars
        .get("LDFLAGS")
        .map(|s| s.split_whitespace().map(String::from).collect())
        .unwrap_or_default();

    let obj_paths: Vec<String> = srcs
        .iter()
        .filter(|s| s.ends_with(".c") || s.ends_with(".s") || s.ends_with(".S"))
        .map(|s| {
            let stem = s.rsplit_once('.').map(|(p, _)| p).unwrap_or(s.as_str());
            format!("{}.o", stem)
        })
        .collect();

    if clean_only {
        let _ = fs::remove(target.trim_start_matches('/'));
        for obj in &obj_paths {
            let _ = fs::remove(obj.trim_start_matches('/'));
        }
        serial_println!("[wmos] gnu-make clean ok target={}", target);
        return Ok(GnuMakeResult {
            dir: String::from(dir_norm),
            cc_name: String::from(cc_name),
            target,
            files: 0,
            out_bytes: 0,
            cleaned: true,
            is_archive: false,
            diagnostics: String::new(),
        });
    }

    if srcs.is_empty() {
        return Err(String::from("Makefile missing SRCS=<a.c b.c ...>"));
    }

    if cc_name.eq_ignore_ascii_case("tcc") || cc_name.eq_ignore_ascii_case("cc") {
        let flag_refs: Vec<&str> = cflags.iter().map(|s| s.as_str()).collect();
        let comp = cc::compile_multi(&srcs, &target, &flag_refs)?;
        serial_println!(
            "[wmos] gnu-make ok cc=tcc dir={} target={} files={} bytes={}",
            dir_norm,
            comp.out_path,
            srcs.len(),
            comp.elf_bytes
        );
        return Ok(GnuMakeResult {
            dir: String::from(dir_norm),
            cc_name: String::from("tcc"),
            target: comp.out_path,
            files: srcs.len(),
            out_bytes: comp.elf_bytes,
            cleaned: false,
            is_archive: false,
            diagnostics: comp.diagnostics,
        });
    }

    if !is_real_gcc_available() {
        return Err(String::from(
            "Makefile specifies GNU GCC, but /opt/gcc toolchain disk is not mounted",
        ));
    }

    let mut all_diag = String::new();
    let mut link_inputs: Vec<String> = Vec::with_capacity(srcs.len());

    for src in &srcs {
        if src.ends_with(".o") || src.ends_with(".a") {
            link_inputs.push(src.clone());
            continue;
        }
        let stem = src.rsplit_once('.').map(|(p, _)| p).unwrap_or(src.as_str());
        let obj = format!("{}.o", stem);
        let mut comp_args: Vec<String> = Vec::with_capacity(cflags.len() + 4);
        comp_args.push(String::from("-c"));
        for fl in &cflags {
            comp_args.push(fl.clone());
        }
        comp_args.push(src.clone());
        comp_args.push(String::from("-o"));
        comp_args.push(obj.clone());

        let step = invoke_gcc(&comp_args, dir_norm)?;
        if !step.stdout.trim().is_empty() {
            if !all_diag.is_empty() {
                all_diag.push('\n');
            }
            all_diag.push_str(step.stdout.trim());
        }
        link_inputs.push(obj);
    }

    let is_archive = target.ends_with(".a");
    if is_archive {
        let ar_tool = ar_name.rsplit('/').next().unwrap_or("ar");
        let mut ar_args: Vec<String> = Vec::with_capacity(2 + link_inputs.len());
        ar_args.push(String::from("rcs"));
        ar_args.push(target.clone());
        for obj in &link_inputs {
            ar_args.push(obj.clone());
        }
        let ar_res = invoke_binutil(ar_tool, &ar_args, dir_norm)?;
        if !ar_res.stdout.trim().is_empty() {
            if !all_diag.is_empty() {
                all_diag.push('\n');
            }
            all_diag.push_str(ar_res.stdout.trim());
        }
        if toolchain_info().and_then(|t| t.ranlib_path).is_some() {
            let _ = invoke_binutil("ranlib", &[target.clone()], dir_norm);
        }
    } else {
        let mut link_args: Vec<String> = Vec::with_capacity(link_inputs.len() + ldflags.len() + 2);
        for inp in &link_inputs {
            link_args.push(inp.clone());
        }
        for fl in &ldflags {
            link_args.push(fl.clone());
        }
        link_args.push(String::from("-o"));
        link_args.push(target.clone());
        let link_res = invoke_gcc(&link_args, dir_norm)?;
        if !link_res.stdout.trim().is_empty() {
            if !all_diag.is_empty() {
                all_diag.push('\n');
            }
            all_diag.push_str(link_res.stdout.trim());
        }
    }

    let out_bytes = fs::file_size(target.trim_start_matches('/'))
        .ok_or_else(|| format!("GNU make target missing after build: {}", target))?;
    serial_println!(
        "[wmos] gnu-make ok cc={} dir={} target={} files={} bytes={}",
        cc_name,
        dir_norm,
        target,
        srcs.len(),
        out_bytes
    );

    Ok(GnuMakeResult {
        dir: String::from(dir_norm),
        cc_name: String::from(cc_name),
        target,
        files: srcs.len(),
        out_bytes,
        cleaned: false,
        is_archive,
        diagnostics: all_diag,
    })
}

/// Deterministic kernel boot self-test for the WMOS v87.0.0 GNU GCC driver, flag parser,
/// auto static/no-pie/x86-64 link policy, envp builder, binutils allowlist, and status formatter.
#[allow(dead_code)]
pub fn gnu_gcc_driver_v87_selftest() -> bool {
    let s = |v: &str| String::from(v);

    // 1. Full link flag parsing + automatic -static -no-pie -march=x86-64 policy
    let full_args = vec![
        s("-O2"),
        s("-Wall"),
        s("-Wextra"),
        s("-std=gnu11"),
        s("-Iinclude"),
        s("-DWMOS=87"),
        s("-Wl,--gc-sections"),
        s("main.c"),
        s("-o"),
        s("app.elf"),
    ];
    let p_full = prepare_gcc_invocation(&full_args, "/home/wmos/Code");
    if !p_full.is_full_link
        || p_full.is_query_only
        || !p_full.auto_static_added
        || !p_full.auto_no_pie_added
        || !p_full.auto_march_added
    {
        return false;
    }
    if p_full.out_path.as_deref() != Some("/home/wmos/Code/app.elf")
        || p_full.input_files.as_slice() != [s("/home/wmos/Code/main.c")]
    {
        return false;
    }
    if !p_full.argv.iter().any(|a| a == "-I/home/wmos/Code/include")
        || !p_full.argv.iter().any(|a| a == "/home/wmos/Code/main.c")
        || !p_full.argv.iter().any(|a| a == "-Wl,--gc-sections")
        || !p_full.argv.iter().any(|a| a == "-static")
        || !p_full.argv.iter().any(|a| a == "-no-pie")
        || !p_full.argv.iter().any(|a| a == "-march=x86-64")
    {
        return false;
    }

    // 2. Compile-only (-c), assembly-only (-S), preprocess-only (-E), shared (-shared), and queries
    let p_obj = prepare_gcc_invocation(&[s("-c"), s("-O2"), s("util.c")], "/home/wmos/Code");
    if p_obj.is_full_link
        || p_obj.auto_static_added
        || p_obj.auto_no_pie_added
        || !p_obj.auto_march_added
        || p_obj.out_path.as_deref() != Some("/home/wmos/Code/util.o")
    {
        return false;
    }

    let p_asm = prepare_gcc_invocation(&[s("-S"), s("util.c")], "/home/wmos/Code");
    if p_asm.is_full_link || p_asm.auto_static_added || p_asm.out_path.as_deref() != Some("/home/wmos/Code/util.s") {
        return false;
    }

    let p_pre = prepare_gcc_invocation(&[s("-E"), s("-DFOO=1"), s("util.c")], "/home/wmos/Code");
    if p_pre.is_full_link || p_pre.auto_static_added || p_pre.auto_march_added || p_pre.out_path.is_some() {
        return false;
    }

    let p_sh = prepare_gcc_invocation(&[s("-shared"), s("lib.c"), s("-o"), s("libx.so")], "/tmp");
    if p_sh.is_full_link || p_sh.auto_static_added || p_sh.auto_no_pie_added {
        return false;
    }

    for q in ["--version", "-dumpmachine", "-dumpversion", "-v"] {
        let pq = prepare_gcc_invocation(&[s(q)], "/");
        if !pq.is_query_only || pq.is_full_link || pq.auto_static_added || pq.auto_march_added {
            return false;
        }
    }

    // 3. Explicit -static and -march= must not be duplicated; --run defaults to /tmp/wmos_gcc_run.elf
    let p_exp = prepare_gcc_invocation(
        &[s("-static"), s("-march=x86-64-v2"), s("--run"), s("hi.c"), s("arg1")],
        "/home/wmos",
    );
    if !p_exp.run_after_compile
        || p_exp.auto_static_added
        || p_exp.auto_march_added
        || p_exp.out_path.as_deref() != Some(TMP_GCC_RUN_ELF)
        || p_exp.run_args.as_slice() != [s("arg1")]
    {
        return false;
    }

    // 4. envp construction validation
    let mock_tc = GccToolchainInfo {
        root: s("/opt/gcc"),
        root_fs: s("opt/gcc"),
        gcc_path: s("/opt/gcc/bin/gcc"),
        cc1_path: Some(s("/opt/gcc/libexec/gcc/x86_64-linux-musl/13.2.0/cc1")),
        libexec_dir: Some(s("/opt/gcc/libexec/gcc/x86_64-linux-musl/13.2.0")),
        target_triple: s("x86_64-linux-musl"),
        gcc_version_dir: s("13.2.0"),
        as_path: Some(s("/opt/gcc/bin/as")),
        ld_path: Some(s("/opt/gcc/bin/ld")),
        ar_path: Some(s("/opt/gcc/bin/ar")),
        ranlib_path: Some(s("/opt/gcc/bin/ranlib")),
        strip_path: Some(s("/opt/gcc/bin/strip")),
        objdump_path: Some(s("/opt/gcc/bin/objdump")),
        nm_path: Some(s("/opt/gcc/bin/nm")),
        readelf_path: Some(s("/opt/gcc/bin/readelf")),
        libc_path: Some(s("/opt/gcc/lib/libc.a")),
        include_dir: Some(s("/opt/gcc/include")),
        lib_dir: s("/opt/gcc/lib"),
        gcc_exec_prefix: s("/opt/gcc/lib/gcc/"),
        file_count: 512,
    };
    let envp = build_gcc_envp(&mock_tc);
    let has_env = |needle: &str| envp.iter().any(|e| e == needle);
    if !has_env("PATH=/opt/gcc/bin:/disk/bin:/bin")
        || !has_env("TMPDIR=/tmp")
        || !has_env("HOME=/home/wmos")
        || !has_env("GCC_EXEC_PREFIX=/opt/gcc/lib/gcc/")
        || !has_env("COMPILER_PATH=/opt/gcc/libexec/gcc/x86_64-linux-musl/13.2.0:/opt/gcc/bin")
        || !has_env("LIBRARY_PATH=/opt/gcc/lib:/disk/sdk")
        || !has_env("CPATH=/opt/gcc/include:/disk/sdk/include")
    {
        return false;
    }

    // 5. Binutils allowlist & `ar` modifier preservation
    for tool in BINUTILS_ALLOWLIST {
        if !is_allowed_binutil(tool) {
            return false;
        }
    }
    if is_allowed_binutil("rm") || is_allowed_binutil("sh") {
        return false;
    }
    let ar_argv = prepare_binutil_argv("ar", &[s("rcs"), s("libdemo.a"), s("a.o")], "/tmp");
    if ar_argv != vec![s("ar"), s("rcs"), s("/tmp/libdemo.a"), s("/tmp/a.o")] {
        return false;
    }

    // 6. Toolchain status report formatting
    let status = format_toolchain_status();
    status.contains("WMOS C/GNU Toolchain Status")
        && status.contains("/opt/gcc")
        && status.contains("/disk/bin/tcc.elf")
}
