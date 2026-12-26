//! Windows PE32+ (`x86_64`) Executable Inspector & Win32-to-WMOS Kernel Translation Layer.
//!
//! Provides a pure `#![no_std]`, zero-float parser for authentic 64-bit Windows PE32+
//! binaries (`MZ` DOS header, `PE\0\0` NT signature, COFF FileHeader, OptionalHeader64,
//! Section Headers, RVA-to-file-offset mapping, and Import Directory Table resolution)
//! paired with a Wine/Proton-style `Win32CompatShim` mapping core `kernel32.dll`,
//! `user32.dll`, and `msvcrt.dll` APIs onto WMOS POSIX/GUI kernel syscalls.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// DOS header magic `"MZ"` (`0x5A4D` little-endian).
#[allow(dead_code)]
pub const IMAGE_DOS_SIGNATURE: u16 = 0x5A4D;

/// NT headers signature `"PE\0\0"` (`0x0000_4550` little-endian).
#[allow(dead_code)]
pub const IMAGE_NT_SIGNATURE: u32 = 0x0000_4550;

/// COFF machine type for x86_64 / AMD64 binaries.
#[allow(dead_code)]
pub const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;

/// Optional header magic for 64-bit PE32+ images.
#[allow(dead_code)]
pub const IMAGE_NT_OPTIONAL_HDR64_MAGIC: u16 = 0x020B;

/// Windows GUI subsystem (`IMAGE_SUBSYSTEM_WINDOWS_GUI`).
#[allow(dead_code)]
pub const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;

/// Windows Console subsystem (`IMAGE_SUBSYSTEM_WINDOWS_CUI`).
#[allow(dead_code)]
pub const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;

/// Section contains executable code (`IMAGE_SCN_CNT_CODE`).
#[allow(dead_code)]
pub const IMAGE_SCN_CNT_CODE: u32 = 0x0000_0020;

/// Section contains initialized data (`IMAGE_SCN_CNT_INITIALIZED_DATA`).
#[allow(dead_code)]
pub const IMAGE_SCN_CNT_INITIALIZED_DATA: u32 = 0x0000_0040;

/// Section is executable (`IMAGE_SCN_MEM_EXECUTE`).
#[allow(dead_code)]
pub const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;

/// Section is readable (`IMAGE_SCN_MEM_READ`).
#[allow(dead_code)]
pub const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;

/// Section is writable (`IMAGE_SCN_MEM_WRITE`).
#[allow(dead_code)]
pub const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

/// Standard Windows `STD_INPUT_HANDLE` (`(DWORD)-10`).
#[allow(dead_code)]
pub const STD_INPUT_HANDLE: i32 = -10;

/// Standard Windows `STD_OUTPUT_HANDLE` (`(DWORD)-11`).
#[allow(dead_code)]
pub const STD_OUTPUT_HANDLE: i32 = -11;

/// Standard Windows `STD_ERROR_HANDLE` (`(DWORD)-12`).
#[allow(dead_code)]
pub const STD_ERROR_HANDLE: i32 = -12;

const DOS_HEADER_MIN_SIZE: usize = 64;
const COFF_HEADER_SIZE: usize = 20;
const OPT_HEADER64_FIXED_SIZE: usize = 112;
const DATA_DIR_ENTRY_SIZE: usize = 8;
const DATA_DIR_IMPORT_INDEX: usize = 1;
const SECTION_HEADER_SIZE: usize = 40;
const IMPORT_DESCRIPTOR_SIZE: usize = 20;
const MAX_SECTIONS: usize = 96;
const MAX_IMPORT_DESCRIPTORS: usize = 256;
const MAX_THUNKS_PER_DLL: usize = 4096;
const MAX_CSTRING_LEN: usize = 256;
const IMAGE_ORDINAL_FLAG64: u64 = 1u64 << 63;

// WMOS Linux/GUI x86_64 syscall numbers (mirrors kernel/src/arch/syscall.rs).
const SYS_READ: u64 = 0;
const SYS_WRITE: u64 = 1;
const SYS_OPEN: u64 = 2;
const SYS_CLOSE: u64 = 3;
const SYS_MMAP: u64 = 9;
const SYS_MUNMAP: u64 = 11;
const SYS_GETPID: u64 = 39;
const SYS_CLOCK_GETTIME: u64 = 228;
const SYS_EXIT_GROUP: u64 = 231;
const SYS_WMOS_WIN_OPEN: u64 = 510;
const SYS_WMOS_WIN_CLOSE: u64 = 513;

/// Typed parse failure returned at the PE32+ binary boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum PeError {
    TooSmall,
    InvalidDosMagic,
    InvalidPeOffset,
    InvalidPeSignature,
    UnsupportedMachine(u16),
    UnsupportedMagic(u16),
    InvalidOptionalHeaderSize,
    InvalidSectionTable,
    InvalidImportTable,
    RvaOutOfRange(u32),
    MalformedString,
}

impl PeError {
    /// Returns a concise human-readable diagnostic label for this parse error.
    #[allow(dead_code)]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TooSmall => "PE image too small",
            Self::InvalidDosMagic => "Missing DOS MZ signature",
            Self::InvalidPeOffset => "Invalid e_lfanew PE header offset",
            Self::InvalidPeSignature => "Missing PE\\0\\0 NT signature",
            Self::UnsupportedMachine(_) => "Unsupported COFF machine (expected x86_64 0x8664)",
            Self::UnsupportedMagic(_) => "Unsupported OptionalHeader magic (expected PE32+ 0x020B)",
            Self::InvalidOptionalHeaderSize => "Truncated or invalid PE32+ OptionalHeader",
            Self::InvalidSectionTable => "Invalid or out-of-bounds PE section table",
            Self::InvalidImportTable => "Invalid or truncated PE import directory",
            Self::RvaOutOfRange(_) => "PE RVA does not map into any raw section",
            Self::MalformedString => "Unterminated or non-ASCII PE import string",
        }
    }
}

/// Decoded Windows PE subsystem classification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum PeSubsystem {
    Native,
    WindowsGui,
    WindowsCui,
    PosixCui,
    EfiApplication,
    Unknown(u16),
}

impl PeSubsystem {
    /// Converts a raw PE `OptionalHeader.Subsystem` value into a typed enum.
    #[allow(dead_code)]
    pub const fn from_u16(raw: u16) -> Self {
        match raw {
            1 => Self::Native,
            IMAGE_SUBSYSTEM_WINDOWS_GUI => Self::WindowsGui,
            IMAGE_SUBSYSTEM_WINDOWS_CUI => Self::WindowsCui,
            7 => Self::PosixCui,
            10 => Self::EfiApplication,
            other => Self::Unknown(other),
        }
    }

    /// Returns the raw PE subsystem numeric identifier.
    #[allow(dead_code)]
    pub const fn as_u16(self) -> u16 {
        match self {
            Self::Native => 1,
            Self::WindowsGui => IMAGE_SUBSYSTEM_WINDOWS_GUI,
            Self::WindowsCui => IMAGE_SUBSYSTEM_WINDOWS_CUI,
            Self::PosixCui => 7,
            Self::EfiApplication => 10,
            Self::Unknown(v) => v,
        }
    }

    /// Returns a readable subsystem display name.
    #[allow(dead_code)]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::WindowsGui => "Windows GUI",
            Self::WindowsCui => "Windows Console",
            Self::PosixCui => "POSIX Console",
            Self::EfiApplication => "EFI Application",
            Self::Unknown(_) => "Unknown",
        }
    }
}

/// Parsed PE section header (`.text`, `.rdata`, `.data`, `.idata`, etc.).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct PeSection {
    pub name: String,
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub size_of_raw_data: u32,
    pub pointer_to_raw_data: u32,
    pub characteristics: u32,
}

impl PeSection {
    /// Returns `true` if `IMAGE_SCN_MEM_EXECUTE` is set.
    #[allow(dead_code)]
    pub const fn is_executable(&self) -> bool {
        (self.characteristics & IMAGE_SCN_MEM_EXECUTE) != 0
    }

    /// Returns `true` if `IMAGE_SCN_MEM_READ` is set.
    #[allow(dead_code)]
    pub const fn is_readable(&self) -> bool {
        (self.characteristics & IMAGE_SCN_MEM_READ) != 0
    }

    /// Returns `true` if `IMAGE_SCN_MEM_WRITE` is set.
    #[allow(dead_code)]
    pub const fn is_writable(&self) -> bool {
        (self.characteristics & IMAGE_SCN_MEM_WRITE) != 0
    }
}

/// A single imported symbol from a Windows DLL (either named or ordinal).
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum PeImportSymbol {
    ByName { hint: u16, name: String },
    ByOrdinal(u16),
}

impl PeImportSymbol {
    /// Returns the imported function name when imported by name.
    #[allow(dead_code)]
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::ByName { name, .. } => Some(name.as_str()),
            Self::ByOrdinal(_) => None,
        }
    }

    /// Formats the symbol as either the function name or `#<ordinal>`.
    #[allow(dead_code)]
    pub fn display_name(&self) -> String {
        match self {
            Self::ByName { name, .. } => name.clone(),
            Self::ByOrdinal(ord) => format!("#{}", ord),
        }
    }
}

/// Resolved entry from the PE32+ Import Directory Table.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct PeImportEntry {
    pub dll: String,
    pub symbol: PeImportSymbol,
    pub iat_rva: u32,
}

/// Translation mechanism used by [`Win32CompatShim`] for a Win32 API entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Win32ShimStatus {
    DirectSyscall,
    EmulatedKernel,
    UserlandRuntime,
}

/// Mapping from a Windows DLL import to its WMOS/POSIX kernel equivalent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct Win32Mapping {
    pub dll: &'static str,
    pub win32_func: &'static str,
    pub wmos_target: &'static str,
    pub posix_equiv: &'static str,
    pub syscall_nr: Option<u64>,
    pub status: Win32ShimStatus,
    pub notes: &'static str,
}

/// Compatibility analysis summary for a parsed PE32+ executable.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct Win32CompatReport {
    pub total_imports: usize,
    pub resolved_imports: usize,
    pub unresolved_imports: usize,
    pub coverage_pct: u8,
    pub runnable_under_shim: bool,
    pub resolved: Vec<(PeImportEntry, Win32Mapping)>,
    pub missing: Vec<PeImportEntry>,
}

/// Parsed 64-bit Windows PE32+ executable metadata, sections, and imports.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct Pe32PlusImage {
    pub machine: u16,
    pub magic: u16,
    pub characteristics: u16,
    pub dll_characteristics: u16,
    pub address_of_entry_point: u32,
    pub image_base: u64,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub subsystem: u16,
    pub subsystem_kind: PeSubsystem,
    pub import_dir_rva: u32,
    pub import_dir_size: u32,
    pub sections: Vec<PeSection>,
    pub imports: Vec<PeImportEntry>,
}

/// Built-in Win32-to-WMOS compatibility translation table.
const WIN32_TRANSLATION_TABLE: &[Win32Mapping] = &[
    // kernel32.dll core I/O, memory, timing, and process lifecycle
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "GetStdHandle",
        wmos_target: "wmos_std_fd_map (stdin=0/stdout=1/stderr=2)",
        posix_equiv: "STDIN_FILENO/STDOUT_FILENO/STDERR_FILENO",
        syscall_nr: None,
        status: Win32ShimStatus::EmulatedKernel,
        notes: "Translates STD_INPUT(-10)/OUTPUT(-11)/ERROR(-12) to POSIX fd 0/1/2",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "WriteFile",
        wmos_target: "sys_write",
        posix_equiv: "write(2)",
        syscall_nr: Some(SYS_WRITE),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Writes buffer to WMOS Ring-3 fd table (console/pipe/file)",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "ReadFile",
        wmos_target: "sys_read",
        posix_equiv: "read(2)",
        syscall_nr: Some(SYS_READ),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Reads bytes from WMOS Ring-3 fd table",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "CreateFileA",
        wmos_target: "sys_open",
        posix_equiv: "open(2)",
        syscall_nr: Some(SYS_OPEN),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Normalizes Win32 backslashes to POSIX paths and opens via VFS",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "CloseHandle",
        wmos_target: "sys_close",
        posix_equiv: "close(2)",
        syscall_nr: Some(SYS_CLOSE),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Releases open WMOS file descriptor or kernel handle",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "VirtualAlloc",
        wmos_target: "sys_mmap (MAP_PRIVATE|MAP_ANONYMOUS)",
        posix_equiv: "mmap(2)",
        syscall_nr: Some(SYS_MMAP),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Maps zeroed W^X pages in Ring-3 address space",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "VirtualFree",
        wmos_target: "sys_munmap",
        posix_equiv: "munmap(2)",
        syscall_nr: Some(SYS_MUNMAP),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Unmaps virtual address range from Ring-3 page tables",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "GetTickCount64",
        wmos_target: "sys_clock_gettime (CLOCK_MONOTONIC)",
        posix_equiv: "clock_gettime(2)",
        syscall_nr: Some(SYS_CLOCK_GETTIME),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Returns monotonic uptime milliseconds since boot",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "GetCurrentProcessId",
        wmos_target: "sys_getpid",
        posix_equiv: "getpid(2)",
        syscall_nr: Some(SYS_GETPID),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Returns active WMOS Ring-3 process identifier",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "ExitProcess",
        wmos_target: "sys_exit_group",
        posix_equiv: "_exit(2)",
        syscall_nr: Some(SYS_EXIT_GROUP),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Terminates process and delivers exit status to wait4",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "GetLastError",
        wmos_target: "teb_last_error_get",
        posix_equiv: "errno",
        syscall_nr: None,
        status: Win32ShimStatus::EmulatedKernel,
        notes: "Reads per-thread Win32 TEB LastError slot",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "SetLastError",
        wmos_target: "teb_last_error_set",
        posix_equiv: "errno",
        syscall_nr: None,
        status: Win32ShimStatus::EmulatedKernel,
        notes: "Updates per-thread Win32 TEB LastError slot",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "GetProcessHeap",
        wmos_target: "wmos_process_heap_handle",
        posix_equiv: "heap_handle",
        syscall_nr: None,
        status: Win32ShimStatus::UserlandRuntime,
        notes: "Returns default process heap descriptor for HeapAlloc/HeapFree",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "HeapAlloc",
        wmos_target: "sys_mmap / arena_alloc",
        posix_equiv: "malloc(3)",
        syscall_nr: Some(SYS_MMAP),
        status: Win32ShimStatus::UserlandRuntime,
        notes: "Allocates heap memory from Ring-3 Win32 heap arena",
    },
    Win32Mapping {
        dll: "kernel32.dll",
        win32_func: "HeapFree",
        wmos_target: "sys_munmap / arena_free",
        posix_equiv: "free(3)",
        syscall_nr: Some(SYS_MUNMAP),
        status: Win32ShimStatus::UserlandRuntime,
        notes: "Releases heap block back to Ring-3 Win32 heap arena",
    },
    // user32.dll native GUI windowing bridge
    Win32Mapping {
        dll: "user32.dll",
        win32_func: "MessageBoxA",
        wmos_target: "sys_wmos_win_open + sys_wmos_win_present",
        posix_equiv: "wmos_win_open / modal dialog",
        syscall_nr: Some(SYS_WMOS_WIN_OPEN),
        status: Win32ShimStatus::EmulatedKernel,
        notes: "Renders modal dialog box via WMOS compositor surface",
    },
    Win32Mapping {
        dll: "user32.dll",
        win32_func: "CreateWindowExA",
        wmos_target: "sys_wmos_win_open",
        posix_equiv: "wmos_win_open",
        syscall_nr: Some(SYS_WMOS_WIN_OPEN),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Creates Ring-3 compositor window and returns HWND handle",
    },
    Win32Mapping {
        dll: "user32.dll",
        win32_func: "DestroyWindow",
        wmos_target: "sys_wmos_win_close",
        posix_equiv: "wmos_win_close",
        syscall_nr: Some(SYS_WMOS_WIN_CLOSE),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Closes WMOS compositor window associated with HWND",
    },
    // msvcrt.dll C runtime bridge
    Win32Mapping {
        dll: "msvcrt.dll",
        win32_func: "puts",
        wmos_target: "sys_write (stdout + newline)",
        posix_equiv: "puts(3)",
        syscall_nr: Some(SYS_WRITE),
        status: Win32ShimStatus::UserlandRuntime,
        notes: "Writes NUL-terminated string and LF to stdout fd 1",
    },
    Win32Mapping {
        dll: "msvcrt.dll",
        win32_func: "malloc",
        wmos_target: "sys_mmap / libc_malloc",
        posix_equiv: "malloc(3)",
        syscall_nr: Some(SYS_MMAP),
        status: Win32ShimStatus::UserlandRuntime,
        notes: "Allocates Ring-3 dynamic heap memory",
    },
    Win32Mapping {
        dll: "msvcrt.dll",
        win32_func: "free",
        wmos_target: "sys_munmap / libc_free",
        posix_equiv: "free(3)",
        syscall_nr: Some(SYS_MUNMAP),
        status: Win32ShimStatus::UserlandRuntime,
        notes: "Frees Ring-3 dynamic heap allocation",
    },
    Win32Mapping {
        dll: "msvcrt.dll",
        win32_func: "exit",
        wmos_target: "sys_exit_group",
        posix_equiv: "exit(3)",
        syscall_nr: Some(SYS_EXIT_GROUP),
        status: Win32ShimStatus::DirectSyscall,
        notes: "Flushes buffers and terminates process with exit code",
    },
];

/// Win32-to-WMOS API compatibility shim facade.
#[allow(dead_code)]
pub struct Win32CompatShim;

impl Win32CompatShim {
    /// Returns the static table of supported Win32 API translations.
    #[allow(dead_code)]
    pub const fn table() -> &'static [Win32Mapping] {
        WIN32_TRANSLATION_TABLE
    }

    /// Resolves a `(dll, func)` Win32 import to its WMOS translation entry.
    #[allow(dead_code)]
    pub fn resolve(dll: &str, func: &str) -> Option<Win32Mapping> {
        resolve_win32_import(dll, func)
    }

    /// Translates a Win32 `GetStdHandle` constant (`-10`/`-11`/`-12`) to a POSIX fd (`0`/`1`/`2`).
    #[allow(dead_code)]
    pub const fn translate_std_handle(std_handle: i32) -> Option<u32> {
        match std_handle {
            STD_INPUT_HANDLE => Some(0),
            STD_OUTPUT_HANDLE => Some(1),
            STD_ERROR_HANDLE => Some(2),
            _ => None,
        }
    }

    /// Evaluates every import in `pe` against the Win32 translation table and computes coverage.
    #[allow(dead_code)]
    pub fn analyze(pe: &Pe32PlusImage) -> Win32CompatReport {
        let mut resolved = Vec::new();
        let mut missing = Vec::new();

        for imp in &pe.imports {
            match &imp.symbol {
                PeImportSymbol::ByName { name, .. } => {
                    if let Some(mapping) = resolve_win32_import(&imp.dll, name) {
                        resolved.push((imp.clone(), mapping));
                    } else {
                        missing.push(imp.clone());
                    }
                }
                PeImportSymbol::ByOrdinal(_) => {
                    missing.push(imp.clone());
                }
            }
        }

        let total_imports = pe.imports.len();
        let resolved_imports = resolved.len();
        let unresolved_imports = missing.len();
        let coverage_pct = if total_imports == 0 {
            100u8
        } else {
            ((resolved_imports * 100) / total_imports) as u8
        };

        Win32CompatReport {
            total_imports,
            resolved_imports,
            unresolved_imports,
            coverage_pct,
            runnable_under_shim: unresolved_imports == 0,
            resolved,
            missing,
        }
    }

    /// Formats a compact human-readable PE32+ inspection & compatibility summary.
    #[allow(dead_code)]
    pub fn format_report(pe: &Pe32PlusImage, report: &Win32CompatReport) -> String {
        let mut out = format!(
            "PE32+ x86_64: entry={:#x} (base={:#x} + rva={:#x}) subsystem={} ({}) sections={} imports={}/{} ({}%)\n",
            pe.entry_va(),
            pe.image_base,
            pe.address_of_entry_point,
            pe.subsystem_kind.name(),
            pe.subsystem,
            pe.sections.len(),
            report.resolved_imports,
            report.total_imports,
            report.coverage_pct,
        );
        for (imp, map) in &report.resolved {
            let sys_str = match map.syscall_nr {
                Some(nr) => format!("syscall#{}", nr),
                None => String::from("shim"),
            };
            out.push_str(&format!(
                "  [OK] {}!{} -> {} ({}, {})\n",
                imp.dll,
                imp.symbol.display_name(),
                map.wmos_target,
                map.posix_equiv,
                sys_str
            ));
        }
        for imp in &report.missing {
            out.push_str(&format!(
                "  [MISSING] {}!{}\n",
                imp.dll,
                imp.symbol.display_name()
            ));
        }
        out
    }
}

/// Resolves a Windows DLL and function name (DLL matched ASCII case-insensitively,
/// accepting with or without `.dll` suffix) to a WMOS compatibility mapping.
#[allow(dead_code)]
pub fn resolve_win32_import(dll: &str, func: &str) -> Option<Win32Mapping> {
    let clean_dll = dll.trim();
    let clean_func = func.trim();
    if clean_dll.is_empty() || clean_func.is_empty() {
        return None;
    }

    WIN32_TRANSLATION_TABLE
        .iter()
        .find(|entry| dll_matches(entry.dll, clean_dll) && entry.win32_func == clean_func)
        .copied()
}

fn dll_matches(canonical_dll: &str, candidate: &str) -> bool {
    if canonical_dll.eq_ignore_ascii_case(candidate) {
        return true;
    }
    if let Some(stem) = canonical_dll.strip_suffix(".dll") {
        if stem.eq_ignore_ascii_case(candidate) {
            return true;
        }
    }
    false
}

#[inline]
fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> Option<u64> {
    let slice = bytes.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn read_ascii_cstring(bytes: &[u8], off: usize) -> Result<String, PeError> {
    if off >= bytes.len() {
        return Err(PeError::MalformedString);
    }
    let tail = &bytes[off..];
    let limit = tail.len().min(MAX_CSTRING_LEN);
    let mut end = None;
    for (i, &b) in tail[..limit].iter().enumerate() {
        if b == 0 {
            end = Some(i);
            break;
        }
        if !(0x20..=0x7E).contains(&b) {
            return Err(PeError::MalformedString);
        }
    }
    let len = end.ok_or(PeError::MalformedString)?;
    if len == 0 {
        return Err(PeError::MalformedString);
    }
    let s = core::str::from_utf8(&tail[..len]).map_err(|_| PeError::MalformedString)?;
    Ok(String::from(s))
}

fn rva_to_file_offset_with_sections(
    sections: &[PeSection],
    size_of_headers: u32,
    rva: u32,
    image_len: usize,
) -> Option<usize> {
    for sec in sections {
        let span = sec.virtual_size.max(sec.size_of_raw_data);
        if span == 0 {
            continue;
        }
        if rva >= sec.virtual_address {
            let delta = rva - sec.virtual_address;
            if delta < span {
                if delta >= sec.size_of_raw_data {
                    return None;
                }
                let file_off = sec.pointer_to_raw_data.checked_add(delta)? as usize;
                return (file_off < image_len).then_some(file_off);
            }
        }
    }
    if rva < size_of_headers && (rva as usize) < image_len {
        Some(rva as usize)
    } else {
        None
    }
}

impl Pe32PlusImage {
    /// Parses a raw Windows PE32+ (`x86_64`) executable buffer, validating headers,
    /// sections, and resolving the Import Directory Table via RVA-to-file-offset mapping.
    #[allow(dead_code)]
    pub fn parse(bytes: &[u8]) -> Result<Self, PeError> {
        if bytes.len() < DOS_HEADER_MIN_SIZE {
            return Err(PeError::TooSmall);
        }

        let dos_magic = read_u16_le(bytes, 0).ok_or(PeError::TooSmall)?;
        if dos_magic != IMAGE_DOS_SIGNATURE {
            return Err(PeError::InvalidDosMagic);
        }

        let e_lfanew = read_u32_le(bytes, 0x3C).ok_or(PeError::TooSmall)? as usize;
        let nt_min_end = e_lfanew
            .checked_add(4 + COFF_HEADER_SIZE)
            .ok_or(PeError::InvalidPeOffset)?;
        if e_lfanew < DOS_HEADER_MIN_SIZE || nt_min_end > bytes.len() {
            return Err(PeError::InvalidPeOffset);
        }

        let pe_sig = read_u32_le(bytes, e_lfanew).ok_or(PeError::InvalidPeOffset)?;
        if pe_sig != IMAGE_NT_SIGNATURE {
            return Err(PeError::InvalidPeSignature);
        }

        let coff_off = e_lfanew + 4;
        let machine = read_u16_le(bytes, coff_off).ok_or(PeError::TooSmall)?;
        if machine != IMAGE_FILE_MACHINE_AMD64 {
            return Err(PeError::UnsupportedMachine(machine));
        }

        let num_sections = read_u16_le(bytes, coff_off + 2).ok_or(PeError::TooSmall)? as usize;
        let size_of_opt_header =
            read_u16_le(bytes, coff_off + 16).ok_or(PeError::TooSmall)? as usize;
        let characteristics = read_u16_le(bytes, coff_off + 18).ok_or(PeError::TooSmall)?;

        if num_sections == 0 || num_sections > MAX_SECTIONS {
            return Err(PeError::InvalidSectionTable);
        }
        if size_of_opt_header < OPT_HEADER64_FIXED_SIZE {
            return Err(PeError::InvalidOptionalHeaderSize);
        }

        let opt_off = coff_off + COFF_HEADER_SIZE;
        let sec_table_off = opt_off
            .checked_add(size_of_opt_header)
            .ok_or(PeError::InvalidOptionalHeaderSize)?;
        if sec_table_off > bytes.len() {
            return Err(PeError::InvalidOptionalHeaderSize);
        }

        let magic = read_u16_le(bytes, opt_off).ok_or(PeError::InvalidOptionalHeaderSize)?;
        if magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC {
            return Err(PeError::UnsupportedMagic(magic));
        }

        let address_of_entry_point =
            read_u32_le(bytes, opt_off + 16).ok_or(PeError::InvalidOptionalHeaderSize)?;
        let image_base =
            read_u64_le(bytes, opt_off + 24).ok_or(PeError::InvalidOptionalHeaderSize)?;
        let section_alignment =
            read_u32_le(bytes, opt_off + 32).ok_or(PeError::InvalidOptionalHeaderSize)?;
        let file_alignment =
            read_u32_le(bytes, opt_off + 36).ok_or(PeError::InvalidOptionalHeaderSize)?;
        let size_of_image =
            read_u32_le(bytes, opt_off + 56).ok_or(PeError::InvalidOptionalHeaderSize)?;
        let size_of_headers =
            read_u32_le(bytes, opt_off + 60).ok_or(PeError::InvalidOptionalHeaderSize)?;
        let subsystem =
            read_u16_le(bytes, opt_off + 68).ok_or(PeError::InvalidOptionalHeaderSize)?;
        let dll_characteristics =
            read_u16_le(bytes, opt_off + 70).ok_or(PeError::InvalidOptionalHeaderSize)?;
        let num_rva_and_sizes =
            read_u32_le(bytes, opt_off + 108).ok_or(PeError::InvalidOptionalHeaderSize)? as usize;

        let max_dirs_in_opt = (size_of_opt_header - OPT_HEADER64_FIXED_SIZE) / DATA_DIR_ENTRY_SIZE;
        let effective_dirs = num_rva_and_sizes.min(max_dirs_in_opt).min(16);

        let (import_dir_rva, import_dir_size) = if effective_dirs > DATA_DIR_IMPORT_INDEX {
            let dir_off = opt_off + OPT_HEADER64_FIXED_SIZE + DATA_DIR_IMPORT_INDEX * DATA_DIR_ENTRY_SIZE;
            let rva = read_u32_le(bytes, dir_off).ok_or(PeError::InvalidOptionalHeaderSize)?;
            let sz = read_u32_le(bytes, dir_off + 4).ok_or(PeError::InvalidOptionalHeaderSize)?;
            (rva, sz)
        } else {
            (0, 0)
        };

        let sec_table_bytes = num_sections
            .checked_mul(SECTION_HEADER_SIZE)
            .ok_or(PeError::InvalidSectionTable)?;
        let sec_table_end = sec_table_off
            .checked_add(sec_table_bytes)
            .ok_or(PeError::InvalidSectionTable)?;
        if sec_table_end > bytes.len() {
            return Err(PeError::InvalidSectionTable);
        }

        let mut sections = Vec::with_capacity(num_sections);
        for idx in 0..num_sections {
            let off = sec_table_off + idx * SECTION_HEADER_SIZE;
            let raw_name = &bytes[off..off + 8];
            let name_len = raw_name.iter().position(|&b| b == 0).unwrap_or(8);
            let name = match core::str::from_utf8(&raw_name[..name_len]) {
                Ok(s) => String::from(s),
                Err(_) => String::from_utf8_lossy(&raw_name[..name_len]).into_owned(),
            };
            let virtual_size = read_u32_le(bytes, off + 8).ok_or(PeError::InvalidSectionTable)?;
            let virtual_address =
                read_u32_le(bytes, off + 12).ok_or(PeError::InvalidSectionTable)?;
            let size_of_raw_data =
                read_u32_le(bytes, off + 16).ok_or(PeError::InvalidSectionTable)?;
            let pointer_to_raw_data =
                read_u32_le(bytes, off + 20).ok_or(PeError::InvalidSectionTable)?;
            let characteristics =
                read_u32_le(bytes, off + 36).ok_or(PeError::InvalidSectionTable)?;

            if size_of_raw_data > 0 {
                let raw_end = (pointer_to_raw_data as usize)
                    .checked_add(size_of_raw_data as usize)
                    .ok_or(PeError::InvalidSectionTable)?;
                if raw_end > bytes.len() {
                    return Err(PeError::InvalidSectionTable);
                }
            }

            sections.push(PeSection {
                name,
                virtual_size,
                virtual_address,
                size_of_raw_data,
                pointer_to_raw_data,
                characteristics,
            });
        }

        let mut imports = Vec::new();
        if import_dir_rva != 0 && import_dir_size > 0 {
            let desc_base = rva_to_file_offset_with_sections(
                &sections,
                size_of_headers,
                import_dir_rva,
                bytes.len(),
            )
            .ok_or(PeError::RvaOutOfRange(import_dir_rva))?;

            let mut desc_idx = 0usize;
            while desc_idx < MAX_IMPORT_DESCRIPTORS {
                let desc_off = desc_base
                    .checked_add(desc_idx * IMPORT_DESCRIPTOR_SIZE)
                    .ok_or(PeError::InvalidImportTable)?;
                if desc_off + IMPORT_DESCRIPTOR_SIZE > bytes.len() {
                    return Err(PeError::InvalidImportTable);
                }

                let orig_first_thunk =
                    read_u32_le(bytes, desc_off).ok_or(PeError::InvalidImportTable)?;
                let name_rva =
                    read_u32_le(bytes, desc_off + 12).ok_or(PeError::InvalidImportTable)?;
                let first_thunk =
                    read_u32_le(bytes, desc_off + 16).ok_or(PeError::InvalidImportTable)?;

                if orig_first_thunk == 0 && name_rva == 0 && first_thunk == 0 {
                    break;
                }

                let dll_off = rva_to_file_offset_with_sections(
                    &sections,
                    size_of_headers,
                    name_rva,
                    bytes.len(),
                )
                .ok_or(PeError::RvaOutOfRange(name_rva))?;
                let dll_name = read_ascii_cstring(bytes, dll_off)?;

                let lookup_rva = if orig_first_thunk != 0 {
                    orig_first_thunk
                } else {
                    first_thunk
                };
                if lookup_rva == 0 {
                    return Err(PeError::InvalidImportTable);
                }

                let thunk_base = rva_to_file_offset_with_sections(
                    &sections,
                    size_of_headers,
                    lookup_rva,
                    bytes.len(),
                )
                .ok_or(PeError::RvaOutOfRange(lookup_rva))?;

                let mut thunk_idx = 0usize;
                while thunk_idx < MAX_THUNKS_PER_DLL {
                    let thunk_off = thunk_base
                        .checked_add(thunk_idx * 8)
                        .ok_or(PeError::InvalidImportTable)?;
                    let thunk_val =
                        read_u64_le(bytes, thunk_off).ok_or(PeError::InvalidImportTable)?;
                    if thunk_val == 0 {
                        break;
                    }

                    let iat_rva = first_thunk.wrapping_add((thunk_idx * 8) as u32);
                    let symbol = if (thunk_val & IMAGE_ORDINAL_FLAG64) != 0 {
                        PeImportSymbol::ByOrdinal((thunk_val & 0xFFFF) as u16)
                    } else {
                        let ibn_rva = (thunk_val & 0x7FFF_FFFF) as u32;
                        let ibn_off = rva_to_file_offset_with_sections(
                            &sections,
                            size_of_headers,
                            ibn_rva,
                            bytes.len(),
                        )
                        .ok_or(PeError::RvaOutOfRange(ibn_rva))?;
                        let hint = read_u16_le(bytes, ibn_off).ok_or(PeError::InvalidImportTable)?;
                        let func_name = read_ascii_cstring(bytes, ibn_off + 2)?;
                        PeImportSymbol::ByName {
                            hint,
                            name: func_name,
                        }
                    };

                    imports.push(PeImportEntry {
                        dll: dll_name.clone(),
                        symbol,
                        iat_rva,
                    });
                    thunk_idx += 1;
                }

                desc_idx += 1;
            }
        }

        Ok(Self {
            machine,
            magic,
            characteristics,
            dll_characteristics,
            address_of_entry_point,
            image_base,
            section_alignment,
            file_alignment,
            size_of_image,
            size_of_headers,
            subsystem,
            subsystem_kind: PeSubsystem::from_u16(subsystem),
            import_dir_rva,
            import_dir_size,
            sections,
            imports,
        })
    }

    /// Computes the preferred virtual entry address (`ImageBase + AddressOfEntryPoint`).
    #[allow(dead_code)]
    pub const fn entry_va(&self) -> u64 {
        self.image_base
            .wrapping_add(self.address_of_entry_point as u64)
    }

    /// Looks up a parsed section header by name (e.g. `".text"` or `".idata"`).
    #[allow(dead_code)]
    pub fn find_section(&self, name: &str) -> Option<&PeSection> {
        self.sections.iter().find(|s| s.name == name)
    }

    /// Maps an image RVA into a raw file byte offset using the parsed section table.
    #[allow(dead_code)]
    pub fn rva_to_file_offset(&self, rva: u32, image_len: usize) -> Option<usize> {
        rva_to_file_offset_with_sections(&self.sections, self.size_of_headers, rva, image_len)
    }

    /// Runs [`Win32CompatShim::analyze`] against this PE32+ executable's imports.
    #[allow(dead_code)]
    pub fn analyze_compat(&self) -> Win32CompatReport {
        Win32CompatShim::analyze(self)
    }
}

#[inline]
fn write_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn write_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

#[inline]
fn write_u64_le(buf: &mut [u8], off: usize, val: u64) {
    buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
}

/// Synthesizes a valid minimal 64-bit Windows PE32+ (`x86_64`) Console executable
/// containing `.text` and `.idata` sections and importing `kernel32.dll!WriteFile`
/// and `kernel32.dll!ExitProcess`.
#[allow(dead_code)]
pub fn build_sample_pe32plus() -> Vec<u8> {
    const FILE_ALIGN: u32 = 0x200;
    const SEC_ALIGN: u32 = 0x1000;
    const PE_OFF: usize = 0x80;
    const COFF_OFF: usize = PE_OFF + 4;
    const OPT_OFF: usize = COFF_OFF + COFF_HEADER_SIZE;
    const OPT_SIZE: usize = 240; // 112 fixed + 16 * 8 data directories
    const SEC_OFF: usize = OPT_OFF + OPT_SIZE;
    const TEXT_RVA: u32 = 0x1000;
    const TEXT_RAW: usize = 0x200;
    const IDATA_RVA: u32 = 0x2000;
    const IDATA_RAW: usize = 0x400;
    const TOTAL_SIZE: usize = 0x600;

    let mut img = vec![0u8; TOTAL_SIZE];

    // 1. DOS header ("MZ") + e_lfanew = 0x80 + small DOS stub banner.
    write_u16_le(&mut img, 0x00, IMAGE_DOS_SIGNATURE);
    write_u32_le(&mut img, 0x3C, PE_OFF as u32);
    let dos_msg = b"WMOS Win32 PE32+ x86_64 compat binary\r\n$";
    img[0x40..0x40 + dos_msg.len()].copy_from_slice(dos_msg);

    // 2. NT signature ("PE\0\0").
    write_u32_le(&mut img, PE_OFF, IMAGE_NT_SIGNATURE);

    // 3. COFF File Header.
    write_u16_le(&mut img, COFF_OFF, IMAGE_FILE_MACHINE_AMD64);
    write_u16_le(&mut img, COFF_OFF + 2, 2); // .text + .idata
    write_u32_le(&mut img, COFF_OFF + 4, 0x6789_ABCD);
    write_u16_le(&mut img, COFF_OFF + 16, OPT_SIZE as u16);
    write_u16_le(&mut img, COFF_OFF + 18, 0x0022); // EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE

    // 4. Optional Header PE32+ (0x020B).
    write_u16_le(&mut img, OPT_OFF, IMAGE_NT_OPTIONAL_HDR64_MAGIC);
    img[OPT_OFF + 2] = 14; // MajorLinkerVersion
    img[OPT_OFF + 3] = 0; // MinorLinkerVersion
    write_u32_le(&mut img, OPT_OFF + 4, FILE_ALIGN); // SizeOfCode
    write_u32_le(&mut img, OPT_OFF + 8, FILE_ALIGN); // SizeOfInitializedData
    write_u32_le(&mut img, OPT_OFF + 16, TEXT_RVA); // AddressOfEntryPoint
    write_u32_le(&mut img, OPT_OFF + 20, TEXT_RVA); // BaseOfCode
    write_u64_le(&mut img, OPT_OFF + 24, 0x0000_0001_4000_0000); // ImageBase
    write_u32_le(&mut img, OPT_OFF + 32, SEC_ALIGN); // SectionAlignment
    write_u32_le(&mut img, OPT_OFF + 36, FILE_ALIGN); // FileAlignment
    write_u16_le(&mut img, OPT_OFF + 40, 6); // MajorOperatingSystemVersion
    write_u16_le(&mut img, OPT_OFF + 48, 6); // MajorSubsystemVersion
    write_u32_le(&mut img, OPT_OFF + 56, 0x3000); // SizeOfImage
    write_u32_le(&mut img, OPT_OFF + 60, FILE_ALIGN); // SizeOfHeaders
    write_u16_le(&mut img, OPT_OFF + 68, IMAGE_SUBSYSTEM_WINDOWS_CUI); // Subsystem = 3 (Console)
    write_u16_le(&mut img, OPT_OFF + 70, 0x8160); // HIGH_ENTROPY_VA | DYNAMIC_BASE | NX_COMPAT | TSAWARE
    write_u64_le(&mut img, OPT_OFF + 72, 0x0010_0000); // SizeOfStackReserve
    write_u64_le(&mut img, OPT_OFF + 80, 0x1000); // SizeOfStackCommit
    write_u64_le(&mut img, OPT_OFF + 88, 0x0010_0000); // SizeOfHeapReserve
    write_u64_le(&mut img, OPT_OFF + 96, 0x1000); // SizeOfHeapCommit
    write_u32_le(&mut img, OPT_OFF + 108, 16); // NumberOfRvaAndSizes

    // DataDirectory[1] = Import Table (RVA 0x2000, size 40 = 2 descriptors).
    write_u32_le(&mut img, OPT_OFF + 112 + DATA_DIR_IMPORT_INDEX * 8, IDATA_RVA);
    write_u32_le(
        &mut img,
        OPT_OFF + 112 + DATA_DIR_IMPORT_INDEX * 8 + 4,
        (IMPORT_DESCRIPTOR_SIZE * 2) as u32,
    );
    // DataDirectory[12] = IAT (RVA 0x2040, size 24 = 3 * 8 bytes).
    write_u32_le(&mut img, OPT_OFF + 112 + 12 * 8, IDATA_RVA + 0x40);
    write_u32_le(&mut img, OPT_OFF + 112 + 12 * 8 + 4, 24);

    // 5. Section Header 0: .text (executable + readable code).
    img[SEC_OFF..SEC_OFF + 8].copy_from_slice(b".text\0\0\0");
    write_u32_le(&mut img, SEC_OFF + 8, 0x40); // VirtualSize
    write_u32_le(&mut img, SEC_OFF + 12, TEXT_RVA); // VirtualAddress
    write_u32_le(&mut img, SEC_OFF + 16, FILE_ALIGN); // SizeOfRawData
    write_u32_le(&mut img, SEC_OFF + 20, TEXT_RAW as u32); // PointerToRawData
    write_u32_le(
        &mut img,
        SEC_OFF + 36,
        IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ,
    );

    // Section Header 1: .idata (initialized read/write import tables).
    let sec1 = SEC_OFF + SECTION_HEADER_SIZE;
    img[sec1..sec1 + 8].copy_from_slice(b".idata\0\0");
    write_u32_le(&mut img, sec1 + 8, 0x100); // VirtualSize
    write_u32_le(&mut img, sec1 + 12, IDATA_RVA); // VirtualAddress
    write_u32_le(&mut img, sec1 + 16, FILE_ALIGN); // SizeOfRawData
    write_u32_le(&mut img, sec1 + 20, IDATA_RAW as u32); // PointerToRawData
    write_u32_le(
        &mut img,
        sec1 + 36,
        IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
    );

    // 6. .text machine code stub: sub rsp,0x28; xor ecx,ecx; call [rip+0x103C]; add rsp,0x28; ret
    let stub: [u8; 17] = [
        0x48, 0x83, 0xEC, 0x28, // sub rsp, 0x28
        0x31, 0xC9, // xor ecx, ecx
        0xFF, 0x15, 0x3C, 0x10, 0x00, 0x00, // call qword ptr [rip + 0x103C] -> IAT[1] (ExitProcess)
        0x48, 0x83, 0xC4, 0x28, // add rsp, 0x28
        0xC3, // ret
    ];
    img[TEXT_RAW..TEXT_RAW + stub.len()].copy_from_slice(&stub);

    // 7. .idata layout (RVA 0x2000 == file offset 0x400):
    //   +0x00..+0x14: IMAGE_IMPORT_DESCRIPTOR[0] (kernel32.dll)
    //   +0x14..+0x28: IMAGE_IMPORT_DESCRIPTOR[1] (all-zero terminator)
    //   +0x28..+0x40: OriginalFirstThunk (ILT: WriteFile, ExitProcess, 0)
    //   +0x40..+0x58: FirstThunk         (IAT: WriteFile, ExitProcess, 0)
    //   +0x60..+0x6D: "kernel32.dll\0"
    //   +0x70..+0x7C: Hint(1) + "WriteFile\0"
    //   +0x80..+0x8E: Hint(2) + "ExitProcess\0"
    let ilt_rva = IDATA_RVA + 0x28;
    let iat_rva = IDATA_RVA + 0x40;
    let dll_name_rva = IDATA_RVA + 0x60;
    let write_file_rva = IDATA_RVA + 0x70;
    let exit_proc_rva = IDATA_RVA + 0x80;

    write_u32_le(&mut img, IDATA_RAW, ilt_rva); // OriginalFirstThunk
    write_u32_le(&mut img, IDATA_RAW + 12, dll_name_rva); // Name
    write_u32_le(&mut img, IDATA_RAW + 16, iat_rva); // FirstThunk

    // ILT entries
    write_u64_le(&mut img, IDATA_RAW + 0x28, write_file_rva as u64);
    write_u64_le(&mut img, IDATA_RAW + 0x30, exit_proc_rva as u64);
    write_u64_le(&mut img, IDATA_RAW + 0x38, 0);

    // IAT entries
    write_u64_le(&mut img, IDATA_RAW + 0x40, write_file_rva as u64);
    write_u64_le(&mut img, IDATA_RAW + 0x48, exit_proc_rva as u64);
    write_u64_le(&mut img, IDATA_RAW + 0x50, 0);

    // DLL name
    let dll_bytes = b"kernel32.dll\0";
    img[IDATA_RAW + 0x60..IDATA_RAW + 0x60 + dll_bytes.len()].copy_from_slice(dll_bytes);

    // IMAGE_IMPORT_BY_NAME: WriteFile
    write_u16_le(&mut img, IDATA_RAW + 0x70, 0x0001);
    let wf_bytes = b"WriteFile\0";
    img[IDATA_RAW + 0x72..IDATA_RAW + 0x72 + wf_bytes.len()].copy_from_slice(wf_bytes);

    // IMAGE_IMPORT_BY_NAME: ExitProcess
    write_u16_le(&mut img, IDATA_RAW + 0x80, 0x0002);
    let ep_bytes = b"ExitProcess\0";
    img[IDATA_RAW + 0x82..IDATA_RAW + 0x82 + ep_bytes.len()].copy_from_slice(ep_bytes);

    img
}

/// Self-test verifying authentic PE32+ parsing, RVA-to-offset resolution,
/// Win32-to-WMOS syscall translation coverage, and clean rejection of malformed binaries.
#[allow(dead_code)]
pub fn winpe_selftest() -> bool {
    let sample = build_sample_pe32plus();
    let Ok(pe) = Pe32PlusImage::parse(&sample) else {
        return false;
    };

    if pe.machine != IMAGE_FILE_MACHINE_AMD64
        || pe.magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC
        || pe.subsystem != IMAGE_SUBSYSTEM_WINDOWS_CUI
        || pe.subsystem_kind != PeSubsystem::WindowsCui
        || pe.address_of_entry_point != 0x1000
        || pe.image_base != 0x0000_0001_4000_0000
        || pe.entry_va() != 0x0000_0001_4000_1000
    {
        return false;
    }

    let Some(text_sec) = pe.find_section(".text") else {
        return false;
    };
    let Some(idata_sec) = pe.find_section(".idata") else {
        return false;
    };
    if !text_sec.is_executable() || !text_sec.is_readable() || text_sec.is_writable() {
        return false;
    }
    if idata_sec.is_executable() || !idata_sec.is_readable() || !idata_sec.is_writable() {
        return false;
    }

    if pe.rva_to_file_offset(0x1000, sample.len()) != Some(0x200)
        || pe.rva_to_file_offset(0x2000, sample.len()) != Some(0x400)
        || pe.rva_to_file_offset(0x9000, sample.len()).is_some()
    {
        return false;
    }

    if pe.imports.len() != 2 {
        return false;
    }
    let has_write_file = pe.imports.iter().any(|imp| {
        imp.dll.eq_ignore_ascii_case("kernel32.dll") && imp.symbol.name() == Some("WriteFile")
    });
    let has_exit_process = pe.imports.iter().any(|imp| {
        imp.dll.eq_ignore_ascii_case("kernel32.dll") && imp.symbol.name() == Some("ExitProcess")
    });
    if !has_write_file || !has_exit_process {
        return false;
    }

    // Verify core Win32 API shim table lookups across kernel32, user32, and msvcrt.
    let Some(wf_map) = resolve_win32_import("KERNEL32.DLL", "WriteFile") else {
        return false;
    };
    let Some(ep_map) = resolve_win32_import("kernel32.dll", "ExitProcess") else {
        return false;
    };
    let Some(mb_map) = resolve_win32_import("user32.dll", "MessageBoxA") else {
        return false;
    };
    let Some(cw_map) = resolve_win32_import("user32.dll", "CreateWindowExA") else {
        return false;
    };
    let Some(ma_map) = resolve_win32_import("msvcrt.dll", "malloc") else {
        return false;
    };
    if wf_map.syscall_nr != Some(SYS_WRITE)
        || ep_map.syscall_nr != Some(SYS_EXIT_GROUP)
        || mb_map.syscall_nr != Some(SYS_WMOS_WIN_OPEN)
        || cw_map.syscall_nr != Some(SYS_WMOS_WIN_OPEN)
        || ma_map.syscall_nr != Some(SYS_MMAP)
        || resolve_win32_import("kernel32.dll", "NonExistentWin32Api").is_some()
        || Win32CompatShim::translate_std_handle(STD_OUTPUT_HANDLE) != Some(1)
    {
        return false;
    }

    // Verify all 15 baseline Win32 imports resolve cleanly.
    for &(dll, func) in &[
        ("kernel32.dll", "GetStdHandle"),
        ("kernel32.dll", "WriteFile"),
        ("kernel32.dll", "ReadFile"),
        ("kernel32.dll", "CreateFileA"),
        ("kernel32.dll", "CloseHandle"),
        ("kernel32.dll", "VirtualAlloc"),
        ("kernel32.dll", "VirtualFree"),
        ("kernel32.dll", "GetTickCount64"),
        ("kernel32.dll", "GetCurrentProcessId"),
        ("kernel32.dll", "ExitProcess"),
        ("user32.dll", "MessageBoxA"),
        ("user32.dll", "CreateWindowExA"),
        ("msvcrt.dll", "puts"),
        ("msvcrt.dll", "malloc"),
        ("msvcrt.dll", "free"),
    ] {
        if resolve_win32_import(dll, func).is_none() {
            return false;
        }
    }

    let report = pe.analyze_compat();
    if report.total_imports != 2
        || report.resolved_imports != 2
        || report.unresolved_imports != 0
        || report.coverage_pct != 100
        || !report.runnable_under_shim
    {
        return false;
    }

    let rendered = Win32CompatShim::format_report(&pe, &report);
    if !rendered.contains("WriteFile") || !rendered.contains("ExitProcess") {
        return false;
    }

    // Negative / malformed binary rejection checks.
    if Pe32PlusImage::parse(&[]).err() != Some(PeError::TooSmall) {
        return false;
    }
    if Pe32PlusImage::parse(b"\x7fELF\x02\x01\x01\x00not-a-pe-binary-payload-padding-00000000000000000000000000000000").err()
        != Some(PeError::InvalidDosMagic)
    {
        return false;
    }
    if Pe32PlusImage::parse(&sample[..0x40]).is_ok()
        || Pe32PlusImage::parse(&sample[..0x90]).is_ok()
        || Pe32PlusImage::parse(&sample[..0x180]).is_ok()
    {
        return false;
    }

    let mut bad_sig = sample.clone();
    bad_sig[0x81] = b'X';
    if Pe32PlusImage::parse(&bad_sig).err() != Some(PeError::InvalidPeSignature) {
        return false;
    }

    let mut bad_machine = sample.clone();
    write_u16_le(&mut bad_machine, 0x84, 0x014C); // x86-32
    if Pe32PlusImage::parse(&bad_machine).err() != Some(PeError::UnsupportedMachine(0x014C)) {
        return false;
    }

    let mut bad_magic = sample.clone();
    write_u16_le(&mut bad_magic, 0x98, 0x010B); // PE32 (32-bit)
    if Pe32PlusImage::parse(&bad_magic).err() != Some(PeError::UnsupportedMagic(0x010B)) {
        return false;
    }

    let mut bad_lfanew = sample;
    write_u32_le(&mut bad_lfanew, 0x3C, 0xFFFF_FFF0);
    if Pe32PlusImage::parse(&bad_lfanew).err() != Some(PeError::InvalidPeOffset) {
        return false;
    }

    true
}

// ============================================================================
// v85.0.0: Win64 GS_BASE TEB Guard, MS-x64 <-> SysV Trampoline & .pdata/.xdata
// ============================================================================

/// x86_64 MSR holding the active `GS` segment base address (`IA32_GS_BASE`).
pub const IA32_GS_BASE: u32 = 0xC000_0101;
/// x86_64 MSR holding the swapped kernel `GS` segment base (`IA32_KERNEL_GS_BASE`).
pub const IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;
/// PE32+ DataDirectory index for the Exception Table (`.pdata`).
const DATA_DIR_EXCEPTION_INDEX: usize = 3;
/// Size in bytes of one PE32+ `RUNTIME_FUNCTION` entry (`Begin`, `End`, `UnwindData`).
const RUNTIME_FUNCTION_SIZE: usize = 12;
/// Maximum number of `.pdata` entries parsed from a single PE32+ image.
const MAX_PDATA_ENTRIES: usize = 16_384;
/// Minimum required home/shadow space bytes for Microsoft x64 ABI calls.
pub const MSX64_SHADOW_SPACE_BYTES: usize = 32;

/// Software-shadowed guard for Win64 `TEB` `GS_BASE` transitions.
///
/// Validates 48-bit canonical user-space addresses before updating shadow MSR
/// state, ensuring bogus non-canonical bases are never applied to hardware MSRs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win64GsBaseGuard {
    saved_gs_base: u64,
    saved_kernel_gs_base: u64,
    active_gs_base: u64,
    active_kernel_gs_base: u64,
    entered: bool,
}

impl Win64GsBaseGuard {
    /// Creates a new guard initialized with the caller's shadow `GS_BASE` and
    /// `KERNEL_GS_BASE` MSR values.
    #[allow(dead_code)]
    pub const fn new(initial_gs_base: u64, initial_kernel_gs_base: u64) -> Self {
        Self {
            saved_gs_base: initial_gs_base,
            saved_kernel_gs_base: initial_kernel_gs_base,
            active_gs_base: initial_gs_base,
            active_kernel_gs_base: initial_kernel_gs_base,
            entered: false,
        }
    }

    /// Returns `true` when `va` is a 48-bit sign-extended canonical x86_64 virtual address.
    #[allow(dead_code)]
    pub const fn is_canonical_va(va: u64) -> bool {
        let top = va >> 47;
        top == 0 || top == 0x1_FFFF
    }

    /// Returns `true` when `teb_va` is a non-zero, 16-byte aligned canonical user-space VA.
    #[allow(dead_code)]
    pub const fn is_valid_user_teb(teb_va: u64) -> bool {
        teb_va != 0 && (teb_va & 0xF) == 0 && (teb_va >> 47) == 0
    }

    /// Enters a Win64 TEB context by saving the prior shadow `IA32_GS_BASE` and
    /// installing `teb_va` after strict canonical user-space validation.
    #[allow(dead_code)]
    pub fn enter_win64_teb(&mut self, teb_va: u64) -> Result<u64, &'static str> {
        if self.entered {
            return Err("Win64 GS_BASE guard already active");
        }
        if !Self::is_canonical_va(teb_va) {
            return Err("Win64 TEB address is non-canonical");
        }
        if !Self::is_valid_user_teb(teb_va) {
            return Err("Win64 TEB address must be non-zero, 16-byte aligned user VA");
        }
        self.saved_gs_base = self.active_gs_base;
        self.saved_kernel_gs_base = self.active_kernel_gs_base;
        self.active_gs_base = teb_va;
        self.entered = true;
        Ok(self.saved_gs_base)
    }

    /// Restores the saved shadow `IA32_GS_BASE` and `IA32_KERNEL_GS_BASE` state.
    #[allow(dead_code)]
    pub fn leave_win64_teb(&mut self) -> Result<u64, &'static str> {
        if !self.entered {
            return Err("Win64 GS_BASE guard is not active");
        }
        self.active_gs_base = self.saved_gs_base;
        self.active_kernel_gs_base = self.saved_kernel_gs_base;
        self.entered = false;
        Ok(self.active_gs_base)
    }

    /// Returns the currently active shadow `IA32_GS_BASE` value.
    #[allow(dead_code)]
    pub const fn active_gs_base(&self) -> u64 {
        self.active_gs_base
    }

    /// Returns the saved outer `IA32_GS_BASE` value.
    #[allow(dead_code)]
    pub const fn saved_gs_base(&self) -> u64 {
        self.saved_gs_base
    }

    /// Returns the saved outer `IA32_KERNEL_GS_BASE` value.
    #[allow(dead_code)]
    pub const fn saved_kernel_gs_base(&self) -> u64 {
        self.saved_kernel_gs_base
    }

    /// Returns `true` while a Win64 TEB context is active on this guard.
    #[allow(dead_code)]
    pub const fn is_active(&self) -> bool {
        self.entered
    }
}

impl Drop for Win64GsBaseGuard {
    fn drop(&mut self) {
        if self.entered {
            self.active_gs_base = self.saved_gs_base;
            self.active_kernel_gs_base = self.saved_kernel_gs_base;
            self.entered = false;
        }
    }
}

/// Incoming Microsoft x64 ABI argument snapshot (`RCX, RDX, R8, R9` + stack slots).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Msx64CallFrame {
    pub rcx: u64,
    pub rdx: u64,
    pub r8: u64,
    pub r9: u64,
    pub stack_arg5: u64,
    pub stack_arg6: u64,
    pub shadow_space_bytes: usize,
}

/// Translated System V AMD64 ABI register snapshot (`RDI, RSI, RDX, RCX, R8, R9`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SysvCallFrame {
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub r8: u64,
    pub r9: u64,
    pub stack_aligned_16: bool,
}

/// Translates up to 6 integer/pointer arguments from Microsoft x64 calling convention
/// (`RCX, RDX, R8, R9, [RSP+0x28], [RSP+0x30]`) to System V AMD64 (`RDI, RSI, RDX, RCX, R8, R9`).
#[allow(dead_code)]
pub fn marshal_msx64_to_sysv(ms: &Msx64CallFrame) -> Result<SysvCallFrame, &'static str> {
    if ms.shadow_space_bytes < MSX64_SHADOW_SPACE_BYTES {
        return Err("MS-x64 call frame requires at least 32 bytes of shadow space");
    }
    Ok(SysvCallFrame {
        rdi: ms.rcx,
        rsi: ms.rdx,
        rdx: ms.r8,
        rcx: ms.r9,
        r8: ms.stack_arg5,
        r9: ms.stack_arg6,
        stack_aligned_16: true,
    })
}

/// Emits x86_64 machine-code thunk bytes translating a Microsoft x64 call
/// (`RCX, RDX, R8, R9` + 32-byte shadow space + stack args 5/6) into a System V AMD64
/// call (`RDI, RSI, RDX, RCX, R8, R9`) targeting `target_sysv_addr`.
///
/// Preserves MS-x64 callee-saved `RDI` and `RSI`, keeps `RSP` 16-byte aligned at
/// `call rax` (`entry RSP = 16n-8`, minus `push rdi`/`push rsi`/`sub rsp, 8` = `16n-32`),
/// and returns the SysV `RAX` return value directly to the caller.
#[allow(dead_code)]
pub fn emit_msx64_to_sysv_trampoline(target_sysv_addr: u64, arg_count: usize) -> Vec<u8> {
    let mut code = Vec::with_capacity(48);

    // Prologue: save MS-x64 non-volatile RDI/RSI and align RSP to 16 bytes.
    code.push(0x57); // push rdi
    code.push(0x56); // push rsi
    code.extend_from_slice(&[0x48, 0x83, 0xEC, 0x08]); // sub rsp, 0x08

    // Total displacement below entry RSP is 0x18 (24 bytes), so:
    //   MS-x64 arg5 [entry_rsp + 0x28] -> [rsp + 0x40]
    //   MS-x64 arg6 [entry_rsp + 0x30] -> [rsp + 0x48]
    if arg_count >= 1 {
        code.extend_from_slice(&[0x48, 0x89, 0xCF]); // mov rdi, rcx
    }
    if arg_count >= 2 {
        code.extend_from_slice(&[0x48, 0x89, 0xD6]); // mov rsi, rdx
    }
    if arg_count >= 3 {
        code.extend_from_slice(&[0x4C, 0x89, 0xC2]); // mov rdx, r8
    }
    if arg_count >= 4 {
        code.extend_from_slice(&[0x4C, 0x89, 0xC9]); // mov rcx, r9
    }
    if arg_count >= 5 {
        code.extend_from_slice(&[0x4C, 0x8B, 0x44, 0x24, 0x40]); // mov r8, [rsp + 0x40]
    }
    if arg_count >= 6 {
        code.extend_from_slice(&[0x4C, 0x8B, 0x4C, 0x24, 0x48]); // mov r9, [rsp + 0x48]
    }

    // mov rax, imm64; call rax
    code.extend_from_slice(&[0x48, 0xB8]);
    code.extend_from_slice(&target_sysv_addr.to_le_bytes());
    code.extend_from_slice(&[0xFF, 0xD0]); // call rax

    // Epilogue: restore stack alignment and callee-saved RSI/RDI.
    code.extend_from_slice(&[0x48, 0x83, 0xC4, 0x08]); // add rsp, 0x08
    code.push(0x5E); // pop rsi
    code.push(0x5F); // pop rdi
    code.push(0xC3); // ret

    code
}

/// Decoded PE32+ `.xdata` `UNWIND_CODE` slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeUnwindCode {
    pub code_offset: u8,
    pub unwind_op: u8,
    pub op_info: u8,
    pub raw: u16,
}

/// Decoded PE32+ `.xdata` `UNWIND_INFO` structure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeUnwindInfo {
    pub version: u8,
    pub flags: u8,
    pub size_of_prolog: u8,
    pub count_of_codes: u8,
    pub frame_register: u8,
    pub frame_offset: u8,
    pub codes: Vec<PeUnwindCode>,
}

/// Decoded PE32+ `.pdata` `RUNTIME_FUNCTION` entry paired with its resolved `.xdata` `UNWIND_INFO`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeRuntimeFunction {
    pub begin_address: u32,
    pub end_address: u32,
    pub unwind_data_rva: u32,
    pub unwind_info: PeUnwindInfo,
}

/// Parses PE32+ DataDirectory `[3]` (`.pdata` `RUNTIME_FUNCTION` array) and resolves each
/// entry's `.xdata` `UNWIND_INFO` header and `UNWIND_CODE` slots with strict bounds checks.
#[allow(dead_code)]
pub fn parse_pe_pdata_xdata(pe_bytes: &[u8]) -> Result<Vec<PeRuntimeFunction>, &'static str> {
    let pe = Pe32PlusImage::parse(pe_bytes).map_err(PeError::as_str)?;

    let lfanew = read_u32_le(pe_bytes, 0x3C).ok_or("Truncated PE e_lfanew")? as usize;
    let coff_off = lfanew
        .checked_add(4)
        .ok_or("PE COFF header offset overflow")?;
    let opt_hdr_size = read_u16_le(pe_bytes, coff_off + 16)
        .ok_or("Truncated PE SizeOfOptionalHeader")? as usize;
    let opt_off = coff_off
        .checked_add(COFF_HEADER_SIZE)
        .ok_or("PE OptionalHeader offset overflow")?;
    let num_rva_and_sizes = read_u32_le(pe_bytes, opt_off + 108)
        .ok_or("Truncated PE NumberOfRvaAndSizes")? as usize;
    let max_dirs = (opt_hdr_size.saturating_sub(OPT_HEADER64_FIXED_SIZE)) / DATA_DIR_ENTRY_SIZE;
    let effective_dirs = num_rva_and_sizes.min(max_dirs).min(16);

    if effective_dirs <= DATA_DIR_EXCEPTION_INDEX {
        return Ok(Vec::new());
    }

    let dir_off = opt_off + OPT_HEADER64_FIXED_SIZE + DATA_DIR_EXCEPTION_INDEX * DATA_DIR_ENTRY_SIZE;
    let pdata_rva = read_u32_le(pe_bytes, dir_off).ok_or("Truncated PE exception directory RVA")?;
    let pdata_size =
        read_u32_le(pe_bytes, dir_off + 4).ok_or("Truncated PE exception directory size")?;
    if pdata_rva == 0 || pdata_size == 0 {
        return Ok(Vec::new());
    }
    let pdata_size_usize = pdata_size as usize;
    if (pdata_size_usize % RUNTIME_FUNCTION_SIZE) != 0 {
        return Err("PE .pdata size is not a multiple of 12-byte RUNTIME_FUNCTION");
    }
    let entry_count = pdata_size_usize / RUNTIME_FUNCTION_SIZE;
    if entry_count > MAX_PDATA_ENTRIES {
        return Err("PE .pdata entry count exceeds parser limit");
    }

    let pdata_off = pe
        .rva_to_file_offset(pdata_rva, pe_bytes.len())
        .ok_or("PE .pdata RVA does not map to any section")?;
    let pdata_end = pdata_off
        .checked_add(pdata_size_usize)
        .ok_or("PE .pdata file offset overflow")?;
    if pdata_end > pe_bytes.len() {
        return Err("PE .pdata section truncated");
    }

    let mut functions = Vec::with_capacity(entry_count);
    for idx in 0..entry_count {
        let entry_off = pdata_off + idx * RUNTIME_FUNCTION_SIZE;
        let begin_address =
            read_u32_le(pe_bytes, entry_off).ok_or("Truncated .pdata BeginAddress")?;
        let end_address =
            read_u32_le(pe_bytes, entry_off + 4).ok_or("Truncated .pdata EndAddress")?;
        let unwind_data_rva =
            read_u32_le(pe_bytes, entry_off + 8).ok_or("Truncated .pdata UnwindData")?;

        if begin_address == 0 && end_address == 0 && unwind_data_rva == 0 {
            continue;
        }
        if begin_address >= end_address {
            return Err("PE .pdata RUNTIME_FUNCTION BeginAddress >= EndAddress");
        }
        let target_rva = unwind_data_rva & !1u32;
        if target_rva == 0 {
            return Err("PE .pdata RUNTIME_FUNCTION missing UnwindData RVA");
        }

        let xdata_off = pe
            .rva_to_file_offset(target_rva, pe_bytes.len())
            .ok_or("PE .xdata UNWIND_INFO RVA does not map to any section")?;
        let hdr_end = xdata_off
            .checked_add(4)
            .ok_or("PE .xdata UNWIND_INFO offset overflow")?;
        if hdr_end > pe_bytes.len() {
            return Err("PE .xdata UNWIND_INFO header truncated");
        }

        let ver_flags = pe_bytes[xdata_off];
        let version = ver_flags & 0x07;
        let flags = (ver_flags >> 3) & 0x1F;
        let size_of_prolog = pe_bytes[xdata_off + 1];
        let count_of_codes = pe_bytes[xdata_off + 2];
        let frame_byte = pe_bytes[xdata_off + 3];
        let frame_register = frame_byte & 0x0F;
        let frame_offset = (frame_byte >> 4) & 0x0F;

        if version != 1 && version != 2 {
            return Err("PE .xdata unsupported UNWIND_INFO version");
        }

        let codes_bytes = (count_of_codes as usize)
            .checked_mul(2)
            .ok_or("PE .xdata UNWIND_CODE size overflow")?;
        let codes_end = hdr_end
            .checked_add(codes_bytes)
            .ok_or("PE .xdata UNWIND_CODE offset overflow")?;
        if codes_end > pe_bytes.len() {
            return Err("PE .xdata UNWIND_CODE array truncated");
        }

        let mut codes = Vec::with_capacity(count_of_codes as usize);
        for c_idx in 0..(count_of_codes as usize) {
            let c_off = hdr_end + c_idx * 2;
            let code_offset = pe_bytes[c_off];
            let op_byte = pe_bytes[c_off + 1];
            let raw = u16::from_le_bytes([code_offset, op_byte]);
            codes.push(PeUnwindCode {
                code_offset,
                unwind_op: op_byte & 0x0F,
                op_info: (op_byte >> 4) & 0x0F,
                raw,
            });
        }

        functions.push(PeRuntimeFunction {
            begin_address,
            end_address,
            unwind_data_rva,
            unwind_info: PeUnwindInfo {
                version,
                flags,
                size_of_prolog,
                count_of_codes,
                frame_register,
                frame_offset,
                codes,
            },
        });
    }

    Ok(functions)
}
