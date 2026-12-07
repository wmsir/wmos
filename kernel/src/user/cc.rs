//! Native Ring-3 C99 Compiler & Runner backed by real TinyCC (`/disk/bin/tcc.elf`)
//! and the lightweight WMOS C99 SDK (`/disk/sdk/{crt0.o,libwmos.a,libtcc1.a,include/*.h}`).
//!
//! Compiles standard C89/C99 source files directly into standalone static `x86_64` `ET_EXEC`
//! ELF64 binaries that execute in hardware-isolated Ring-3 and can be installed into `/disk/bin/`
//! as native WMOS commands.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::fs;
use crate::serial_println;
use crate::user::elf::{self, ExecOutput, SandboxPolicy};

pub const TCC_DISK_PATH: &str = "disk/bin/tcc.elf";
pub const TCC_RAM_PATH: &str = "bin/tcc.elf";
const SDK_CRT0_FS: &str = "disk/sdk/crt0.o";
const SDK_LIBWMOS_FS: &str = "disk/sdk/libwmos.a";
const SDK_LIBTCC1_FS: &str = "disk/sdk/libtcc1.a";
const TMP_RUN_ELF: &str = "/tmp/wmos_c_run.elf";
const TMP_RUN_FS: &str = "tmp/wmos_c_run.elf";
const TMP_INLINE_C: &str = "/tmp/wmos_inline.c";
const TMP_INLINE_FS: &str = "tmp/wmos_inline.c";

const TCC_POLICY: SandboxPolicy = SandboxPolicy {
    max_syscalls: 200_000,
    allow_write: true,
};

struct TccCacheLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<Arc<Vec<u8>>>>,
}

unsafe impl Sync for TccCacheLock {}

static TCC_CACHE: TccCacheLock = TccCacheLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct CacheGuard<'a> {
    lock: &'a TccCacheLock,
    saved_if: bool,
}

impl<'a> CacheGuard<'a> {
    fn acquire(lock: &'a TccCacheLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    fn inner_mut(&mut self) -> &mut Option<Arc<Vec<u8>>> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for CacheGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Output metadata of a successful on-device TinyCC compilation.
pub struct CompileResult {
    pub src_path: String,
    pub out_path: String,
    pub elf_bytes: usize,
    pub diagnostics: String,
}

/// Output metadata of a compile-and-run execution.
pub struct RunCResult {
    pub src_path: String,
    pub elf_bytes: usize,
    pub exec: ExecOutput,
}

/// Returns `true` when TinyCC (`/disk/bin/tcc.elf`) and the WMOS C SDK are mounted.
pub fn is_available() -> bool {
    (fs::file_size(TCC_DISK_PATH).is_some() || fs::file_size(TCC_RAM_PATH).is_some())
        && fs::file_size(SDK_CRT0_FS).is_some()
        && fs::file_size(SDK_LIBWMOS_FS).is_some()
}

fn load_tcc_binary() -> Result<Arc<Vec<u8>>, &'static str> {
    {
        let mut g = CacheGuard::acquire(&TCC_CACHE);
        if let Some(ref cached) = *g.inner_mut() {
            return Ok(Arc::clone(cached));
        }
    }
    let bytes = fs::read(TCC_DISK_PATH)
        .or_else(|| fs::read(TCC_RAM_PATH))
        .ok_or("TinyCC compiler (/disk/bin/tcc.elf) not found — mount wmos.img disk")?;
    let arc = Arc::new(bytes);
    {
        let mut g = CacheGuard::acquire(&TCC_CACHE);
        *g.inner_mut() = Some(Arc::clone(&arc));
    }
    Ok(arc)
}

/// Queries TinyCC version by running `/disk/bin/tcc.elf -v` in Ring-3.
pub fn version() -> Result<String, &'static str> {
    let bin = load_tcc_binary()?;
    let out = elf::run_elf_with_io(&bin, &["tcc", "-v"], &[], TCC_POLICY, false)?;
    let ver = out.stdout.lines().next().unwrap_or("tcc (WMOS x86_64)").trim();
    Ok(String::from(ver))
}

/// Compiles `src_abs` into a standalone static x86_64 ELF64 executable at `out_abs`.
pub fn compile_file(
    src_abs: &str,
    out_abs: &str,
    extra_flags: &[&str],
) -> Result<CompileResult, String> {
    let src_fs = src_abs.trim().trim_start_matches('/');
    if fs::file_size(src_fs).is_none() {
        return Err(format!("Source file not found: {}", src_abs));
    }
    if fs::file_size(SDK_CRT0_FS).is_none() || fs::file_size(SDK_LIBWMOS_FS).is_none() {
        return Err(String::from(
            "WMOS C SDK (/disk/sdk/crt0.o & libwmos.a) not mounted",
        ));
    }
    let bin = load_tcc_binary().map_err(String::from)?;
    let abs_src = format!("/{}", src_fs);
    let out_fs = out_abs.trim().trim_start_matches('/');
    if out_fs.is_empty() {
        return Err(String::from("Invalid output path"));
    }
    let abs_out = format!("/{}", out_fs);

    let mut args: Vec<&str> = Vec::with_capacity(16 + extra_flags.len());
    args.push("tcc");
    args.push("-nostdinc");
    args.push("-nostdlib");
    args.push("-static");
    args.push("-B/disk/sdk");
    args.push("-I/disk/sdk/include");
    for &f in extra_flags {
        args.push(f);
    }
    args.push("/disk/sdk/crt0.o");
    args.push(&abs_src);
    args.push("/disk/sdk/libwmos.a");
    if fs::file_size(SDK_LIBTCC1_FS).is_some() {
        args.push("/disk/sdk/libtcc1.a");
    }
    args.push("-o");
    args.push(&abs_out);

    let res = elf::run_elf_with_io(&bin, &args, &[], TCC_POLICY, false)
        .map_err(|e| format!("TinyCC launch failed: {}", e))?;

    if res.exit_code != 0 {
        let diag = res.stdout.trim();
        return Err(if diag.is_empty() {
            format!("TinyCC failed with exit code {}", res.exit_code)
        } else {
            String::from(diag)
        });
    }

    let elf_sz = fs::file_size(out_fs)
        .ok_or_else(|| format!("TinyCC exited 0 but output missing: {}", abs_out))?;
    if elf_sz < 64 {
        return Err(format!("Compiled ELF truncated ({} B)", elf_sz));
    }

    serial_println!(
        "[wmos] cc compile ok src={} out={} bytes={}",
        abs_src,
        abs_out,
        elf_sz
    );
    Ok(CompileResult {
        src_path: abs_src,
        out_path: abs_out,
        elf_bytes: elf_sz,
        diagnostics: res.stdout,
    })
}

/// Compiles a C source file with TinyCC into `/tmp/wmos_c_run.elf` and immediately runs it in Ring-3.
pub fn compile_and_run(src_abs: &str, prog_args: &[&str]) -> Result<RunCResult, String> {
    let comp = compile_file(src_abs, TMP_RUN_ELF, &[])?;
    let bin = fs::read(TMP_RUN_FS)
        .ok_or_else(|| String::from("Compiled ELF disappeared before execution"))?;
    let mut exec_argv: Vec<&str> = Vec::with_capacity(1 + prog_args.len());
    let prog_name = comp
        .src_path
        .rsplit('/')
        .next()
        .unwrap_or("a.out");
    exec_argv.push(prog_name);
    for &a in prog_args {
        exec_argv.push(a);
    }
    let exec = elf::run_elf_with_io(
        &bin,
        &exec_argv,
        &[],
        SandboxPolicy::default_unrestricted(),
        true,
    )
    .map_err(|e| format!("ELF execution failed: {}", e))?;
    let _ = fs::remove(TMP_RUN_FS);

    serial_println!(
        "[wmos] cc run ok src={} exit={} bytes={}",
        comp.src_path,
        exec.exit_code,
        exec.stdout.len()
    );
    Ok(RunCResult {
        src_path: comp.src_path,
        elf_bytes: comp.elf_bytes,
        exec,
    })
}

/// Wraps an inline C snippet (or full program if `main(` is already present), compiles with TinyCC, and runs it.
pub fn run_inline(snippet: &str) -> Result<RunCResult, String> {
    let trimmed = snippet.trim();
    let source = if trimmed.contains("main(") || trimmed.contains("main (") {
        String::from(trimmed)
    } else {
        format!(
            "#include <stdio.h>\n#include <stdlib.h>\n#include <string.h>\n#include <math.h>\n#include <wmos.h>\nint main(void) {{\n{}\nreturn 0;\n}}\n",
            trimmed
        )
    };
    fs::write(TMP_INLINE_FS, source.as_bytes()).map_err(String::from)?;
    let res = compile_and_run(TMP_INLINE_C, &[]);
    let _ = fs::remove(TMP_INLINE_FS);
    res
}
