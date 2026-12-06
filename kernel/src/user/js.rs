//! Ring-3 QuickJS ES2023 execution service backed by `/disk/bin/qjs.elf` (static musl ELF64).

use alloc::format;
use alloc::string::String;

use crate::fs;
use crate::serial_println;
use crate::user::elf::{self, ExecOutput, SandboxPolicy};

/// FAT32 path of the real QuickJS ES2023 Ring-3 ELF64 binary.
pub const QJS_DISK_PATH: &str = "disk/bin/qjs.elf";

const QJS_POLICY: SandboxPolicy = SandboxPolicy {
    max_syscalls: 50_000,
    allow_write: true,
};

fn load_qjs_binary() -> Result<alloc::vec::Vec<u8>, &'static str> {
    fs::read(QJS_DISK_PATH)
        .or_else(|| fs::read("bin/qjs.elf"))
        .ok_or("QuickJS Ring-3 binary (/disk/bin/qjs.elf) not found — mount wmos.img SATA disk")
}

/// Returns `true` when `/disk/bin/qjs.elf` is mounted and ready for Ring-3 JS execution.
pub fn is_available() -> bool {
    fs::read(QJS_DISK_PATH).is_some() || fs::read("bin/qjs.elf").is_some()
}

/// Queries the real QuickJS version string by executing `/disk/bin/qjs.elf --version` in Ring-3.
pub fn version() -> Result<String, &'static str> {
    let bin = load_qjs_binary()?;
    let out = elf::run_elf_with_io(&bin, &["qjs", "--version"], &[], QJS_POLICY, false)?;
    Ok(String::from(out.stdout.trim()))
}

/// Evaluates an inline ES2023 JavaScript expression or statement via Ring-3 QuickJS (`qjs -e <code>`).
pub fn eval_expr(code: &str) -> Result<ExecOutput, &'static str> {
    let bin = load_qjs_binary()?;
    let out = elf::run_elf_with_io(&bin, &["qjs", "-e", code], &[], QJS_POLICY, true)?;
    serial_println!(
        "[wmos] qjs eval ok exit={} bytes={}",
        out.exit_code,
        out.stdout.len()
    );
    Ok(out)
}

/// Evaluates a JavaScript `.js` file from RAMFS or `/disk/` via Ring-3 QuickJS (`qjs /<path>`).
pub fn eval_file(fs_path: &str) -> Result<ExecOutput, &'static str> {
    let bin = load_qjs_binary()?;
    let abs = format!("/{}", fs_path.trim_start_matches('/'));
    let out = elf::run_elf_with_io(&bin, &["qjs", &abs], &[], QJS_POLICY, true)?;
    serial_println!(
        "[wmos] qjs file ok path={} exit={} bytes={}",
        fs_path,
        out.exit_code,
        out.stdout.len()
    );
    Ok(out)
}

/// Evaluates webpage `<script>` JavaScript code in Ring-3 QuickJS DOM mode (`qjs --dom`, stdin payload).
pub fn eval_dom_script(script: &str) -> Result<ExecOutput, &'static str> {
    let bin = load_qjs_binary()?;
    let out = elf::run_elf_with_io(&bin, &["qjs", "--dom"], script.as_bytes(), QJS_POLICY, false)?;
    serial_println!(
        "[wmos] chrome js ok exit={} bytes={}",
        out.exit_code,
        out.stdout.len()
    );
    Ok(out)
}
