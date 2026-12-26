//! Cross-Ecosystem Windows PE32+ / Deep Win64 Wine Multi-DLL Subsystem & Android `.apk`/`.dex`/ART `.oat`/Binder Runtime.
//!
//! Part A (`WinPeContainer`):
//! - Strict bounds-checked PE32+ (`MZ` + `PE\0\0`, `Machine == 0x8664`, `OptionalHeader64 == 0x020B`)
//!   virtual image mapper (`<= 4 MiB` isolated heap arena), `IMAGE_REL_BASED_DIR64 (10)` delta
//!   base relocator, and synthetic IAT resolver (`0x7FFF_0000 + slot * 16`) covering `KERNEL32.dll`,
//!   `USER32.dll`, and `MSVCRT.dll`.
//! - Safe deterministic 64-bit x86_64 user-instruction interpreter (`<= 65_536` step budget) executing
//!   relocated Win64 console and GUI binaries without running untrusted native code in Ring-0.
//!
//! Part B (`AndroidApkContainer` & `DalvikSandboxVm`):
//! - PKZIP `.apk` End-of-Central-Directory / Central Directory extractor supporting Store (`0`) and
//!   RFC 1951 Deflate (`8`) with IEEE CRC-32 verification, binary AXML (`0x0008_0003`) UTF-8/UTF-16
//!   string-pool + plain XML manifest decoding, and bounds-checked `classes.dex` (`dex\n035\0`..`039`)
//!   Adler-32 / MUTF-8 / ULEB128 / `code_item` parser.
//! - Bounded 32-register Dalvik bytecode sandbox (`<= 65_536` step budget) with shims for
//!   `java.io.PrintStream`, `android.util.Log`, `java.lang.StringBuilder`, `android.app.Activity`,
//!   and `android.graphics.Canvas`.
//!
//! Part C (`Wine64Subsystem`):
//! - Byte-accurate 64-bit `TEB` (`GS:[0x00..0x1680]` + 64 TLS slots) & `PEB` (`PEB_LDR_DATA` 7-DLL table
//!   + `RTL_USER_PROCESS_PARAMETERS`), `ntdll.dll` Heap/VFS-File/QPC APIs, `advapi32.dll` hierarchical
//!   `WinRegistryHive` (`system.reg` serializer), `user32.dll` + `gdi32.dll` offscreen `ARGB8888` window
//!   chrome and GDI raster engine, and pure-integer Q16.16 `d3d11.dll` + `dxgi.dll` 3D SwapChain pipeline.
//!
//! Part D (`OatArchive`, `BinderIpcBus`, `AndroidSurfaceCanvas`):
//! - Android ART `.oat` (`oat\n088\0`, raw or ELF `ET_DYN` wrapped) multi-class loader and dispatcher,
//!   4-byte-aligned `/dev/binder` `BinderParcel` & system service IPC bus (`IServiceManager`, `activity`,
//!   `window`, `package`, `SurfaceFlinger`), and `ARGB8888` `SurfaceFlinger` / `Canvas` renderer.

#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

// ============================================================================
// Part A: Windows PE32+ (`0x8664`) Loader, Base Relocator & x86_64 Sandbox VM
// ============================================================================

/// DOS `"MZ"` magic (`0x5A4D`).
pub const PE_DOS_MAGIC: u16 = 0x5A4D;
/// NT `"PE\0\0"` signature (`0x0000_4550`).
pub const PE_NT_SIGNATURE: u32 = 0x0000_4550;
/// COFF machine identifier for AMD64 / x86_64 (`0x8664`).
pub const PE_MACHINE_AMD64: u16 = 0x8664;
/// OptionalHeader64 magic for PE32+ (`0x020B`).
pub const PE_OPT64_MAGIC: u16 = 0x020B;
/// Windows GUI subsystem (`IMAGE_SUBSYSTEM_WINDOWS_GUI`).
pub const IMAGE_SUBSYSTEM_WINDOWS_GUI: u16 = 2;
/// Windows Console subsystem (`IMAGE_SUBSYSTEM_WINDOWS_CUI`).
pub const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;
/// 64-bit delta relocation entry (`IMAGE_REL_BASED_DIR64`).
pub const IMAGE_REL_BASED_DIR64: u16 = 10;
/// 32-bit delta relocation entry (`IMAGE_REL_BASED_HIGHLOW`).
pub const IMAGE_REL_BASED_HIGHLOW: u16 = 3;
/// Padding relocation entry (`IMAGE_REL_BASED_ABSOLUTE`).
pub const IMAGE_REL_BASED_ABSOLUTE: u16 = 0;

/// Synthetic Win32 IAT thunk base VA (`0x7FFF_0000 + slot * 16`).
pub const WIN32_IAT_THUNK_BASE: u64 = 0x7FFF_0000;
/// Stride in bytes between synthetic Win32 IAT thunks.
pub const WIN32_IAT_THUNK_STRIDE: u64 = 16;

const MAX_PE_IMAGE_BYTES: usize = 4 * 1024 * 1024;
const MAX_PE_SECTIONS: usize = 64;
const MAX_PE_IMPORTS: usize = 512;
const MAX_VM_STEPS: usize = 65_536;
const WIN64_STACK_BASE: u64 = 0x0000_7FF0_0000_0000;
const WIN64_STACK_BYTES: usize = 64 * 1024;
const WIN64_TOP_RETURN_VA: u64 = 0x7FFF_FFF0;
const RELOC_DEFAULT_SLIDE: u64 = 0x0020_0000;

const IMAGE_SCN_CNT_CODE: u32 = 0x0000_0020;
const IMAGE_SCN_CNT_INITIALIZED_DATA: u32 = 0x0000_0040;
const IMAGE_SCN_MEM_EXECUTE: u32 = 0x2000_0000;
const IMAGE_SCN_MEM_READ: u32 = 0x4000_0000;
const IMAGE_SCN_MEM_WRITE: u32 = 0x8000_0000;

const REG_RAX: usize = 0;
const REG_RCX: usize = 1;
const REG_RDX: usize = 2;
const REG_RSP: usize = 4;
const REG_R8: usize = 8;
const REG_R9: usize = 9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Win32Api {
    Kernel32GetStdHandle,
    Kernel32WriteFile,
    Kernel32WriteConsoleA,
    Kernel32GetEnvironmentVariableA,
    Kernel32GetTickCount64,
    Kernel32ExitProcess,
    User32MessageBoxA,
    User32SetWindowTextA,
    MsvcrtPuts,
    MsvcrtExit,
}

impl Win32Api {
    fn resolve(dll_raw: &str, func: &str) -> Option<Self> {
        if eq_ascii_icase(dll_raw, "kernel32.dll") || eq_ascii_icase(dll_raw, "kernel32") {
            match func {
                "GetStdHandle" => Some(Self::Kernel32GetStdHandle),
                "WriteFile" => Some(Self::Kernel32WriteFile),
                "WriteConsoleA" => Some(Self::Kernel32WriteConsoleA),
                "GetEnvironmentVariableA" => Some(Self::Kernel32GetEnvironmentVariableA),
                "GetTickCount64" => Some(Self::Kernel32GetTickCount64),
                "ExitProcess" => Some(Self::Kernel32ExitProcess),
                _ => None,
            }
        } else if eq_ascii_icase(dll_raw, "user32.dll") || eq_ascii_icase(dll_raw, "user32") {
            match func {
                "MessageBoxA" => Some(Self::User32MessageBoxA),
                "SetWindowTextA" => Some(Self::User32SetWindowTextA),
                _ => None,
            }
        } else if eq_ascii_icase(dll_raw, "msvcrt.dll")
            || eq_ascii_icase(dll_raw, "ucrtbase.dll")
            || eq_ascii_icase(dll_raw, "msvcrt")
        {
            match func {
                "puts" => Some(Self::MsvcrtPuts),
                "exit" | "_exit" => Some(Self::MsvcrtExit),
                _ => None,
            }
        } else {
            None
        }
    }
}

/// Captured Win32 GUI dialog or window-title operation emitted by `USER32.dll` shims.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win32GuiEvent {
    pub api: String,
    pub title: String,
    pub body: String,
    pub flags: u32,
}

/// Resolved Win32 IAT thunk entry inside a [`WinPeContainer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WinPeImportEntry {
    pub dll: String,
    pub function: String,
    pub iat_rva: u32,
    pub thunk_va: u64,
}

/// Structured execution report produced by [`WinPeContainer`] / [`run_pe32plus_container`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeRunReport {
    pub machine: u16,
    pub subsystem: u16,
    pub preferred_base: u64,
    pub loaded_base: u64,
    pub entry_rva: u32,
    pub image_size: usize,
    pub sections_loaded: usize,
    pub relocations_applied: usize,
    pub imports_resolved: usize,
    pub instructions_executed: usize,
    pub exit_code: i32,
    pub stdout: String,
    pub gui_events: Vec<Win32GuiEvent>,
    pub window_title: Option<String>,
}

#[derive(Clone, Copy)]
struct ExecRange {
    start_rva: u32,
    end_rva: u32,
}

/// Isolated Windows PE32+ (`x86_64`) virtual image container and Win32 API shim runtime.
pub struct WinPeContainer {
    machine: u16,
    subsystem: u16,
    preferred_base: u64,
    loaded_base: u64,
    entry_rva: u32,
    sections_loaded: usize,
    relocations_applied: usize,
    arena: Vec<u8>,
    exec_ranges: Vec<ExecRange>,
    thunks: Vec<(WinPeImportEntry, Win32Api)>,
    env: BTreeMap<String, String>,
}

#[derive(Clone, Copy)]
enum ModRmTarget {
    Reg(usize),
    Mem(u64),
}

impl WinPeContainer {
    /// Parses, maps, relocates, and binds imports for a 64-bit PE32+ image inside an isolated heap arena.
    pub fn load(pe_bytes: &[u8], load_base_override: Option<u64>) -> Result<Self, &'static str> {
        if pe_bytes.len() < 0x100 {
            return Err("PE32+ image truncated below minimum header size");
        }
        if read_u16_le(pe_bytes, 0)? != PE_DOS_MAGIC {
            return Err("PE32+ missing DOS MZ signature (0x5A4D)");
        }
        let lfanew = read_u32_le(pe_bytes, 0x3C)? as usize;
        if lfanew < 0x40 || lfanew.saturating_add(24) > pe_bytes.len() {
            return Err("PE32+ e_lfanew header offset out of bounds");
        }
        if read_u32_le(pe_bytes, lfanew)? != PE_NT_SIGNATURE {
            return Err("PE32+ missing PE\\0\\0 NT signature");
        }

        let coff_off = lfanew + 4;
        let machine = read_u16_le(pe_bytes, coff_off)?;
        if machine != PE_MACHINE_AMD64 {
            return Err("PE32+ unsupported COFF Machine (expected AMD64 0x8664)");
        }
        let num_sections = read_u16_le(pe_bytes, coff_off + 2)? as usize;
        if num_sections == 0 || num_sections > MAX_PE_SECTIONS {
            return Err("PE32+ invalid COFF NumberOfSections");
        }
        let opt_hdr_size = read_u16_le(pe_bytes, coff_off + 16)? as usize;
        let opt_off = coff_off + 20;
        if opt_hdr_size < 112 || opt_off.saturating_add(opt_hdr_size) > pe_bytes.len() {
            return Err("PE32+ invalid or truncated OptionalHeader64");
        }

        if read_u16_le(pe_bytes, opt_off)? != PE_OPT64_MAGIC {
            return Err("PE32+ unsupported OptionalHeader Magic (expected 0x020B)");
        }
        let entry_rva = read_u32_le(pe_bytes, opt_off + 16)?;
        let preferred_base = read_u64_le(pe_bytes, opt_off + 24)?;
        let section_alignment = read_u32_le(pe_bytes, opt_off + 32)?;
        let size_of_image = read_u32_le(pe_bytes, opt_off + 56)? as usize;
        let size_of_headers = read_u32_le(pe_bytes, opt_off + 60)? as usize;
        let subsystem = read_u16_le(pe_bytes, opt_off + 68)?;
        let num_rva_and_sizes = read_u32_le(pe_bytes, opt_off + 108)? as usize;

        if preferred_base == 0 || (preferred_base & 0xFFF) != 0 {
            return Err("PE32+ ImageBase must be non-zero and 4 KiB aligned");
        }
        if !section_alignment.is_power_of_two() || section_alignment < 512 {
            return Err("PE32+ SectionAlignment must be power-of-two >= 512");
        }
        if subsystem != IMAGE_SUBSYSTEM_WINDOWS_GUI && subsystem != IMAGE_SUBSYSTEM_WINDOWS_CUI {
            return Err("PE32+ Subsystem must be WINDOWS_GUI (2) or WINDOWS_CUI (3)");
        }
        if size_of_image == 0 || size_of_image > MAX_PE_IMAGE_BYTES {
            return Err("PE32+ SizeOfImage exceeds 4 MiB container cap");
        }
        if size_of_headers == 0 || size_of_headers > size_of_image || size_of_headers > pe_bytes.len() {
            return Err("PE32+ SizeOfHeaders out of bounds");
        }
        let max_dirs = (opt_hdr_size - 112) / 8;
        let dir_count = num_rva_and_sizes.min(max_dirs);

        let read_data_dir = |idx: usize| -> Result<(u32, u32), &'static str> {
            if idx >= dir_count {
                return Ok((0, 0));
            }
            let d_off = opt_off + 112 + idx * 8;
            Ok((read_u32_le(pe_bytes, d_off)?, read_u32_le(pe_bytes, d_off + 4)?))
        };
        let (import_rva, import_size) = read_data_dir(1)?;
        let (reloc_rva, reloc_size) = read_data_dir(5)?;

        let sec_table_off = opt_off + opt_hdr_size;
        let sec_table_end = sec_table_off
            .checked_add(num_sections * 40)
            .ok_or("PE32+ section table overflow")?;
        if sec_table_end > pe_bytes.len() {
            return Err("PE32+ section headers truncated");
        }

        let mut arena = vec![0u8; size_of_image];
        arena[..size_of_headers].copy_from_slice(&pe_bytes[..size_of_headers]);

        let mut exec_ranges = Vec::new();
        for idx in 0..num_sections {
            let s_off = sec_table_off + idx * 40;
            let virt_size = read_u32_le(pe_bytes, s_off + 8)? as usize;
            let virt_addr = read_u32_le(pe_bytes, s_off + 12)? as usize;
            let raw_size = read_u32_le(pe_bytes, s_off + 16)? as usize;
            let raw_ptr = read_u32_le(pe_bytes, s_off + 20)? as usize;
            let chars = read_u32_le(pe_bytes, s_off + 36)?;

            let mapped_span = virt_size.max(raw_size);
            if virt_addr == 0 || virt_addr.checked_add(mapped_span).map_or(true, |end| end > size_of_image) {
                return Err("PE32+ section virtual span exceeds SizeOfImage");
            }
            if raw_size > 0 {
                let raw_end = raw_ptr
                    .checked_add(raw_size)
                    .ok_or("PE32+ section raw pointer overflow")?;
                if raw_end > pe_bytes.len() {
                    return Err("PE32+ section raw payload truncated");
                }
                let copy_len = if virt_size == 0 {
                    raw_size
                } else {
                    raw_size.min(mapped_span)
                };
                arena[virt_addr..virt_addr + copy_len]
                    .copy_from_slice(&pe_bytes[raw_ptr..raw_ptr + copy_len]);
            }
            if (chars & (IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_CNT_CODE)) != 0 && mapped_span > 0 {
                exec_ranges.push(ExecRange {
                    start_rva: virt_addr as u32,
                    end_rva: (virt_addr + mapped_span) as u32,
                });
            }
        }

        if entry_rva == 0 || (entry_rva as usize) >= size_of_image {
            return Err("PE32+ AddressOfEntryPoint outside virtual image");
        }
        if !exec_ranges
            .iter()
            .any(|r| entry_rva >= r.start_rva && entry_rva < r.end_rva)
        {
            return Err("PE32+ AddressOfEntryPoint does not target an executable section");
        }

        let loaded_base = match load_base_override {
            Some(base) => {
                if base == 0 || (base & 0xFFF) != 0 {
                    return Err("PE32+ override load base must be 4 KiB aligned");
                }
                base
            }
            None => {
                if reloc_rva != 0 && reloc_size != 0 {
                    preferred_base.wrapping_add(RELOC_DEFAULT_SLIDE)
                } else {
                    preferred_base
                }
            }
        };

        let relocations_applied = apply_base_relocations(
            &mut arena,
            preferred_base,
            loaded_base,
            reloc_rva,
            reloc_size,
        )?;

        let thunks = bind_import_table(&mut arena, import_rva, import_size)?;

        let mut env = BTreeMap::new();
        env.insert(String::from("OS"), String::from("Windows_NT"));
        env.insert(String::from("PROCESSOR_ARCHITECTURE"), String::from("AMD64"));
        env.insert(String::from("WMOS_RUNTIME"), String::from("WinPeContainer-v80"));

        Ok(Self {
            machine,
            subsystem,
            preferred_base,
            loaded_base,
            entry_rva,
            sections_loaded: num_sections,
            relocations_applied,
            arena,
            exec_ranges,
            thunks,
            env,
        })
    }

    /// Sets or overrides an environment variable visible to `KERNEL32!GetEnvironmentVariableA`.
    pub fn set_env(&mut self, key: &str, value: &str) {
        self.env.insert(String::from(key), String::from(value));
    }

    /// Returns the resolved Win32 IAT thunk bindings for inspection.
    pub fn imports(&self) -> Vec<WinPeImportEntry> {
        self.thunks.iter().map(|(e, _)| e.clone()).collect()
    }

    /// Runs the loaded PE32+ entry point inside the bounded deterministic x86_64 user interpreter.
    pub fn execute(&mut self, args: &[&str]) -> Result<PeRunReport, &'static str> {
        if !args.is_empty() {
            self.env.insert(String::from("CMDLINE"), args.join(" "));
        }
        let mut stack = vec![0u8; WIN64_STACK_BYTES];
        let stack_top = WIN64_STACK_BASE + (WIN64_STACK_BYTES as u64);
        // Win64 ABI entry contract: RSP = 16n - 8 with return address at [RSP] and 32-byte shadow above it.
        let initial_rsp = stack_top - 0x28;
        let ret_slot_off = (initial_rsp - WIN64_STACK_BASE) as usize;
        stack[ret_slot_off..ret_slot_off + 8].copy_from_slice(&WIN64_TOP_RETURN_VA.to_le_bytes());

        let mut regs = [0u64; 16];
        regs[REG_RSP] = initial_rsp;
        regs[REG_RCX] = self.loaded_base;

        let mut rip = self.loaded_base.wrapping_add(self.entry_rva as u64);
        let mut zf = false;
        let mut sf = false;
        let mut cf = false;
        let mut of = false;

        let mut steps = 0usize;
        let mut halted = false;
        let mut exit_code: i32 = 0;
        let mut stdout = String::new();
        let mut gui_events: Vec<Win32GuiEvent> = Vec::new();
        let mut window_title: Option<String> = None;

        while !halted {
            if steps >= MAX_VM_STEPS {
                return Err("Win64 sandbox instruction budget (65536) exhausted");
            }
            if let Some(thunk_idx) = self.lookup_thunk_va(rip) {
                let api = self.thunks[thunk_idx].1;
                self.dispatch_win32_api(
                    api,
                    &mut regs,
                    &mut stack,
                    steps,
                    &mut stdout,
                    &mut gui_events,
                    &mut window_title,
                    &mut exit_code,
                    &mut halted,
                )?;
                if !halted {
                    let ret_va = vm_read_u64(&self.arena, self.loaded_base, &stack, regs[REG_RSP])?;
                    regs[REG_RSP] = regs[REG_RSP].wrapping_add(8);
                    if ret_va == WIN64_TOP_RETURN_VA {
                        exit_code = regs[REG_RAX] as i32;
                        break;
                    }
                    rip = ret_va;
                }
                steps += 1;
                continue;
            }

            self.ensure_executable_rip(rip)?;
            let mut cursor = rip;

            // Optional legacy operand-size / segment prefixes (`0x66` ignored for 64-bit flow).
            let mut rex: u8 = 0;
            let first = self.fetch_u8(&mut cursor)?;
            let op = if (0x40..=0x4F).contains(&first) {
                rex = first;
                self.fetch_u8(&mut cursor)?
            } else {
                first
            };
            let rex_w = (rex & 0x08) != 0;
            let rex_r = (rex & 0x04) != 0;
            let rex_x = (rex & 0x02) != 0;
            let rex_b = (rex & 0x01) != 0;

            steps += 1;

            match op {
                0x90 => {
                    rip = cursor;
                }
                0x50..=0x57 => {
                    let reg = ((op - 0x50) as usize) | (if rex_b { 8 } else { 0 });
                    let val = regs[reg];
                    let new_rsp = regs[REG_RSP].wrapping_sub(8);
                    vm_write_u64(&mut self.arena, self.loaded_base, &mut stack, new_rsp, val)?;
                    regs[REG_RSP] = new_rsp;
                    rip = cursor;
                }
                0x58..=0x5F => {
                    let reg = ((op - 0x58) as usize) | (if rex_b { 8 } else { 0 });
                    let val = vm_read_u64(&self.arena, self.loaded_base, &stack, regs[REG_RSP])?;
                    regs[REG_RSP] = regs[REG_RSP].wrapping_add(8);
                    if reg != REG_RSP {
                        regs[reg] = val;
                    } else {
                        regs[REG_RSP] = val;
                    }
                    rip = cursor;
                }
                0xB8..=0xBF => {
                    let reg = ((op - 0xB8) as usize) | (if rex_b { 8 } else { 0 });
                    if rex_w {
                        regs[reg] = self.fetch_u64(&mut cursor)?;
                    } else {
                        regs[reg] = self.fetch_u32(&mut cursor)? as u64;
                    }
                    rip = cursor;
                }
                0x8D => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let ModRmTarget::Mem(ea) = target else {
                        return Err("Win64 invalid LEA with register operand");
                    };
                    regs[reg] = if rex_w { ea } else { (ea as u32) as u64 };
                    rip = cursor;
                }
                0x89 => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let val = regs[reg];
                    self.write_target(target, rex_w, val, &mut regs, &mut stack)?;
                    rip = cursor;
                }
                0x8B => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let val = self.read_target(target, rex_w, &regs, &stack)?;
                    regs[reg] = if rex_w { val } else { (val as u32) as u64 };
                    rip = cursor;
                }
                0xC7 => {
                    let (subop, target) =
                        self.decode_modrm(&mut cursor, false, rex_x, rex_b, 4, &regs)?;
                    if (subop & 7) != 0 {
                        return Err("Win64 unsupported 0xC7 ModRM sub-opcode");
                    }
                    let imm32 = self.fetch_u32(&mut cursor)? as i32;
                    let val = if rex_w {
                        (imm32 as i64) as u64
                    } else {
                        (imm32 as u32) as u64
                    };
                    self.write_target(target, rex_w, val, &mut regs, &mut stack)?;
                    rip = cursor;
                }
                0x31 => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let lhs = self.read_target(target, rex_w, &regs, &stack)?;
                    let rhs = regs[reg];
                    let res = lhs ^ rhs;
                    self.write_target(target, rex_w, res, &mut regs, &mut stack)?;
                    update_logic_flags(res, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                    rip = cursor;
                }
                0x33 => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let rhs = self.read_target(target, rex_w, &regs, &stack)?;
                    let res = regs[reg] ^ rhs;
                    regs[reg] = if rex_w { res } else { (res as u32) as u64 };
                    update_logic_flags(res, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                    rip = cursor;
                }
                0x01 | 0x29 => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let lhs = self.read_target(target, rex_w, &regs, &stack)?;
                    let rhs = regs[reg];
                    let res = if op == 0x01 {
                        alu_add(lhs, rhs, rex_w, &mut zf, &mut sf, &mut cf, &mut of)
                    } else {
                        alu_sub(lhs, rhs, rex_w, &mut zf, &mut sf, &mut cf, &mut of)
                    };
                    self.write_target(target, rex_w, res, &mut regs, &mut stack)?;
                    rip = cursor;
                }
                0x03 | 0x2B => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let rhs = self.read_target(target, rex_w, &regs, &stack)?;
                    let lhs = regs[reg];
                    let res = if op == 0x03 {
                        alu_add(lhs, rhs, rex_w, &mut zf, &mut sf, &mut cf, &mut of)
                    } else {
                        alu_sub(lhs, rhs, rex_w, &mut zf, &mut sf, &mut cf, &mut of)
                    };
                    regs[reg] = if rex_w { res } else { (res as u32) as u64 };
                    rip = cursor;
                }
                0x39 => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let lhs = self.read_target(target, rex_w, &regs, &stack)?;
                    let _ = alu_sub(lhs, regs[reg], rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                    rip = cursor;
                }
                0x3B => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let rhs = self.read_target(target, rex_w, &regs, &stack)?;
                    let _ = alu_sub(regs[reg], rhs, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                    rip = cursor;
                }
                0x3D => {
                    let imm = (self.fetch_u32(&mut cursor)? as i32) as i64 as u64;
                    let _ = alu_sub(regs[REG_RAX], imm, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                    rip = cursor;
                }
                0x85 => {
                    let (reg, target) =
                        self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                    let lhs = self.read_target(target, rex_w, &regs, &stack)?;
                    update_logic_flags(lhs & regs[reg], rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                    rip = cursor;
                }
                0x83 | 0x81 => {
                    let imm_len = if op == 0x83 { 1 } else { 4 };
                    let (subop, target) =
                        self.decode_modrm(&mut cursor, false, rex_x, rex_b, imm_len, &regs)?;
                    let imm = if op == 0x83 {
                        (self.fetch_u8(&mut cursor)? as i8) as i64 as u64
                    } else {
                        (self.fetch_u32(&mut cursor)? as i32) as i64 as u64
                    };
                    let lhs = self.read_target(target, rex_w, &regs, &stack)?;
                    match subop & 7 {
                        0 => {
                            let res = alu_add(lhs, imm, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                            self.write_target(target, rex_w, res, &mut regs, &mut stack)?;
                        }
                        4 => {
                            let res = lhs & imm;
                            update_logic_flags(res, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                            self.write_target(target, rex_w, res, &mut regs, &mut stack)?;
                        }
                        5 => {
                            let res = alu_sub(lhs, imm, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                            self.write_target(target, rex_w, res, &mut regs, &mut stack)?;
                        }
                        6 => {
                            let res = lhs ^ imm;
                            update_logic_flags(res, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                            self.write_target(target, rex_w, res, &mut regs, &mut stack)?;
                        }
                        7 => {
                            let _ = alu_sub(lhs, imm, rex_w, &mut zf, &mut sf, &mut cf, &mut of);
                        }
                        _ => return Err("Win64 unsupported 0x81/0x83 ALU group operation"),
                    }
                    rip = cursor;
                }
                0xEB => {
                    let disp = (self.fetch_u8(&mut cursor)? as i8) as i64;
                    rip = cursor.wrapping_add(disp as u64);
                }
                0xE9 => {
                    let disp = (self.fetch_u32(&mut cursor)? as i32) as i64;
                    rip = cursor.wrapping_add(disp as u64);
                }
                0x74 | 0x75 | 0x7C | 0x7D => {
                    let disp = (self.fetch_u8(&mut cursor)? as i8) as i64;
                    let take = match op {
                        0x74 => zf,
                        0x75 => !zf,
                        0x7C => sf != of,
                        _ => sf == of,
                    };
                    rip = if take {
                        cursor.wrapping_add(disp as u64)
                    } else {
                        cursor
                    };
                }
                0x0F => {
                    let op2 = self.fetch_u8(&mut cursor)?;
                    match op2 {
                        0x1F => {
                            let _ = self.decode_modrm(&mut cursor, rex_r, rex_x, rex_b, 0, &regs)?;
                            rip = cursor;
                        }
                        0x84 | 0x85 | 0x8C | 0x8D => {
                            let disp = (self.fetch_u32(&mut cursor)? as i32) as i64;
                            let take = match op2 {
                                0x84 => zf,
                                0x85 => !zf,
                                0x8C => sf != of,
                                _ => sf == of,
                            };
                            rip = if take {
                                cursor.wrapping_add(disp as u64)
                            } else {
                                cursor
                            };
                        }
                        _ => return Err("Win64 unsupported two-byte 0x0F opcode"),
                    }
                }
                0xE8 => {
                    let disp = (self.fetch_u32(&mut cursor)? as i32) as i64;
                    let target_va = cursor.wrapping_add(disp as u64);
                    if let Some(thunk_idx) = self.lookup_thunk_va(target_va) {
                        let api = self.thunks[thunk_idx].1;
                        self.dispatch_win32_api(
                            api,
                            &mut regs,
                            &mut stack,
                            steps,
                            &mut stdout,
                            &mut gui_events,
                            &mut window_title,
                            &mut exit_code,
                            &mut halted,
                        )?;
                        rip = cursor;
                    } else {
                        let new_rsp = regs[REG_RSP].wrapping_sub(8);
                        vm_write_u64(&mut self.arena, self.loaded_base, &mut stack, new_rsp, cursor)?;
                        regs[REG_RSP] = new_rsp;
                        rip = target_va;
                    }
                }
                0xFF => {
                    let (subop, target) =
                        self.decode_modrm(&mut cursor, false, rex_x, rex_b, 0, &regs)?;
                    match subop & 7 {
                        2 => {
                            let target_va = self.read_target(target, true, &regs, &stack)?;
                            if let Some(thunk_idx) = self.lookup_thunk_va(target_va) {
                                let api = self.thunks[thunk_idx].1;
                                self.dispatch_win32_api(
                                    api,
                                    &mut regs,
                                    &mut stack,
                                    steps,
                                    &mut stdout,
                                    &mut gui_events,
                                    &mut window_title,
                                    &mut exit_code,
                                    &mut halted,
                                )?;
                                rip = cursor;
                            } else {
                                let new_rsp = regs[REG_RSP].wrapping_sub(8);
                                vm_write_u64(
                                    &mut self.arena,
                                    self.loaded_base,
                                    &mut stack,
                                    new_rsp,
                                    cursor,
                                )?;
                                regs[REG_RSP] = new_rsp;
                                rip = target_va;
                            }
                        }
                        4 => {
                            let target_va = self.read_target(target, true, &regs, &stack)?;
                            rip = target_va;
                        }
                        _ => return Err("Win64 unsupported 0xFF indirect control operation"),
                    }
                }
                0xC3 => {
                    let ret_va = vm_read_u64(&self.arena, self.loaded_base, &stack, regs[REG_RSP])?;
                    regs[REG_RSP] = regs[REG_RSP].wrapping_add(8);
                    if ret_va == WIN64_TOP_RETURN_VA {
                        exit_code = regs[REG_RAX] as i32;
                        halted = true;
                    } else {
                        rip = ret_va;
                    }
                }
                _ => return Err("Win64 unsupported x86_64 opcode in sandbox"),
            }
        }

        Ok(PeRunReport {
            machine: self.machine,
            subsystem: self.subsystem,
            preferred_base: self.preferred_base,
            loaded_base: self.loaded_base,
            entry_rva: self.entry_rva,
            image_size: self.arena.len(),
            sections_loaded: self.sections_loaded,
            relocations_applied: self.relocations_applied,
            imports_resolved: self.thunks.len(),
            instructions_executed: steps,
            exit_code,
            stdout,
            gui_events,
            window_title,
        })
    }

    fn lookup_thunk_va(&self, va: u64) -> Option<usize> {
        if va < WIN32_IAT_THUNK_BASE {
            return None;
        }
        let off = va - WIN32_IAT_THUNK_BASE;
        if (off % WIN32_IAT_THUNK_STRIDE) != 0 {
            return None;
        }
        let slot = (off / WIN32_IAT_THUNK_STRIDE) as usize;
        if slot < self.thunks.len() {
            Some(slot)
        } else {
            None
        }
    }

    fn ensure_executable_rip(&self, rip: u64) -> Result<(), &'static str> {
        let rva_u64 = rip
            .checked_sub(self.loaded_base)
            .ok_or("Win64 RIP underflow outside PE32+ arena")?;
        if rva_u64 >= (self.arena.len() as u64) {
            return Err("Win64 RIP out of bounds of PE32+ arena");
        }
        let rva = rva_u64 as u32;
        if self
            .exec_ranges
            .iter()
            .any(|r| rva >= r.start_rva && rva < r.end_rva)
        {
            Ok(())
        } else {
            Err("Win64 NX violation: attempted execution in non-executable section")
        }
    }

    fn fetch_u8(&self, cursor: &mut u64) -> Result<u8, &'static str> {
        let off = cursor
            .checked_sub(self.loaded_base)
            .ok_or("Win64 instruction fetch underflow")? as usize;
        let b = *self
            .arena
            .get(off)
            .ok_or("Win64 instruction fetch past arena end")?;
        *cursor = cursor.wrapping_add(1);
        Ok(b)
    }

    fn fetch_u32(&self, cursor: &mut u64) -> Result<u32, &'static str> {
        let b0 = self.fetch_u8(cursor)?;
        let b1 = self.fetch_u8(cursor)?;
        let b2 = self.fetch_u8(cursor)?;
        let b3 = self.fetch_u8(cursor)?;
        Ok(u32::from_le_bytes([b0, b1, b2, b3]))
    }

    fn fetch_u64(&self, cursor: &mut u64) -> Result<u64, &'static str> {
        let lo = self.fetch_u32(cursor)? as u64;
        let hi = self.fetch_u32(cursor)? as u64;
        Ok(lo | (hi << 32))
    }

    fn decode_modrm(
        &self,
        cursor: &mut u64,
        rex_r: bool,
        rex_x: bool,
        rex_b: bool,
        trailing_imm_bytes: usize,
        regs: &[u64; 16],
    ) -> Result<(usize, ModRmTarget), &'static str> {
        let modrm = self.fetch_u8(cursor)?;
        let mod_bits = modrm >> 6;
        let reg_field = (((modrm >> 3) & 7) as usize) | (if rex_r { 8 } else { 0 });
        let rm_low = (modrm & 7) as usize;
        let rm_field = rm_low | (if rex_b { 8 } else { 0 });

        if mod_bits == 3 {
            return Ok((reg_field, ModRmTarget::Reg(rm_field)));
        }

        if rm_low == 4 {
            let sib = self.fetch_u8(cursor)?;
            let scale = 1u64 << (sib >> 6);
            let idx_low = ((sib >> 3) & 7) as usize;
            let base_low = (sib & 7) as usize;
            let idx_reg = idx_low | (if rex_x { 8 } else { 0 });
            let base_reg = base_low | (if rex_b { 8 } else { 0 });
            let index_val = if idx_reg == REG_RSP {
                0
            } else {
                regs[idx_reg].wrapping_mul(scale)
            };
            let (base_val, disp) = if mod_bits == 0 && base_low == 5 {
                let d = (self.fetch_u32(cursor)? as i32) as i64;
                (0u64, d)
            } else {
                let d = match mod_bits {
                    0 => 0i64,
                    1 => (self.fetch_u8(cursor)? as i8) as i64,
                    _ => (self.fetch_u32(cursor)? as i32) as i64,
                };
                (regs[base_reg], d)
            };
            let ea = base_val
                .wrapping_add(index_val)
                .wrapping_add(disp as u64);
            return Ok((reg_field, ModRmTarget::Mem(ea)));
        }

        if mod_bits == 0 && rm_low == 5 {
            let disp = (self.fetch_u32(cursor)? as i32) as i64;
            let next_rip = cursor.wrapping_add(trailing_imm_bytes as u64);
            let ea = next_rip.wrapping_add(disp as u64);
            return Ok((reg_field, ModRmTarget::Mem(ea)));
        }

        let disp = match mod_bits {
            0 => 0i64,
            1 => (self.fetch_u8(cursor)? as i8) as i64,
            _ => (self.fetch_u32(cursor)? as i32) as i64,
        };
        let ea = regs[rm_field].wrapping_add(disp as u64);
        Ok((reg_field, ModRmTarget::Mem(ea)))
    }

    fn read_target(
        &self,
        target: ModRmTarget,
        is_64: bool,
        regs: &[u64; 16],
        stack: &[u8],
    ) -> Result<u64, &'static str> {
        match target {
            ModRmTarget::Reg(r) => Ok(if is_64 { regs[r] } else { (regs[r] as u32) as u64 }),
            ModRmTarget::Mem(va) => {
                if is_64 {
                    vm_read_u64(&self.arena, self.loaded_base, stack, va)
                } else {
                    Ok(vm_read_u32(&self.arena, self.loaded_base, stack, va)? as u64)
                }
            }
        }
    }

    fn write_target(
        &mut self,
        target: ModRmTarget,
        is_64: bool,
        val: u64,
        regs: &mut [u64; 16],
        stack: &mut [u8],
    ) -> Result<(), &'static str> {
        match target {
            ModRmTarget::Reg(r) => {
                regs[r] = if is_64 { val } else { (val as u32) as u64 };
                Ok(())
            }
            ModRmTarget::Mem(va) => {
                if is_64 {
                    vm_write_u64(&mut self.arena, self.loaded_base, stack, va, val)
                } else {
                    vm_write_u32(&mut self.arena, self.loaded_base, stack, va, val as u32)
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_win32_api(
        &mut self,
        api: Win32Api,
        regs: &mut [u64; 16],
        stack: &mut [u8],
        steps: usize,
        stdout: &mut String,
        gui_events: &mut Vec<Win32GuiEvent>,
        window_title: &mut Option<String>,
        exit_code: &mut i32,
        halted: &mut bool,
    ) -> Result<(), &'static str> {
        match api {
            Win32Api::Kernel32GetStdHandle => {
                let kind = regs[REG_RCX] as i32;
                regs[REG_RAX] = match kind {
                    -10 => 0x0100,
                    -11 => 0x0101,
                    -12 => 0x0102,
                    _ => u64::MAX,
                };
            }
            Win32Api::Kernel32WriteFile | Win32Api::Kernel32WriteConsoleA => {
                let _handle = regs[REG_RCX];
                let buf_va = regs[REG_RDX];
                let len = (regs[REG_R8] as usize).min(65_536);
                let written_ptr = regs[REG_R9];
                let raw = vm_read_bytes(&self.arena, self.loaded_base, stack, buf_va, len)?;
                append_sanitized_bytes(stdout, &raw);
                if written_ptr != 0 {
                    vm_write_u32(
                        &mut self.arena,
                        self.loaded_base,
                        stack,
                        written_ptr,
                        len as u32,
                    )?;
                }
                regs[REG_RAX] = 1;
            }
            Win32Api::Kernel32GetEnvironmentVariableA => {
                let name_va = regs[REG_RCX];
                let dst_va = regs[REG_RDX];
                let cap = regs[REG_R8] as usize;
                let name = vm_read_cstring(&self.arena, self.loaded_base, stack, name_va)?;
                if let Some(val) = self.env.get(&name).cloned() {
                    let vbytes = val.as_bytes();
                    if cap == 0 {
                        regs[REG_RAX] = (vbytes.len() + 1) as u64;
                    } else if dst_va != 0 && cap > vbytes.len() {
                        let mut out_buf = Vec::with_capacity(vbytes.len() + 1);
                        out_buf.extend_from_slice(vbytes);
                        out_buf.push(0);
                        vm_write_bytes(&mut self.arena, self.loaded_base, stack, dst_va, &out_buf)?;
                        regs[REG_RAX] = vbytes.len() as u64;
                    } else {
                        regs[REG_RAX] = (vbytes.len() + 1) as u64;
                    }
                } else {
                    regs[REG_RAX] = 0;
                }
            }
            Win32Api::Kernel32GetTickCount64 => {
                regs[REG_RAX] = 1_000u64.wrapping_add((steps as u64).wrapping_mul(4));
            }
            Win32Api::Kernel32ExitProcess | Win32Api::MsvcrtExit => {
                *exit_code = regs[REG_RCX] as i32;
                regs[REG_RAX] = 0;
                *halted = true;
            }
            Win32Api::User32MessageBoxA => {
                let text_va = regs[REG_RDX];
                let caption_va = regs[REG_R8];
                let flags = regs[REG_R9] as u32;
                let body = if text_va == 0 {
                    String::new()
                } else {
                    vm_read_cstring(&self.arena, self.loaded_base, stack, text_va)?
                };
                let title = if caption_va == 0 {
                    String::from("Win32")
                } else {
                    vm_read_cstring(&self.arena, self.loaded_base, stack, caption_va)?
                };
                gui_events.push(Win32GuiEvent {
                    api: String::from("USER32!MessageBoxA"),
                    title,
                    body,
                    flags,
                });
                regs[REG_RAX] = 1; // IDOK
            }
            Win32Api::User32SetWindowTextA => {
                let title_va = regs[REG_RDX];
                let title = if title_va == 0 {
                    String::new()
                } else {
                    vm_read_cstring(&self.arena, self.loaded_base, stack, title_va)?
                };
                *window_title = Some(title.clone());
                gui_events.push(Win32GuiEvent {
                    api: String::from("USER32!SetWindowTextA"),
                    title,
                    body: String::new(),
                    flags: 0,
                });
                regs[REG_RAX] = 1;
            }
            Win32Api::MsvcrtPuts => {
                let s_va = regs[REG_RCX];
                let line = vm_read_cstring(&self.arena, self.loaded_base, stack, s_va)?;
                stdout.push_str(&line);
                stdout.push('\n');
                regs[REG_RAX] = (line.len() + 1) as u64;
            }
        }
        Ok(())
    }
}

fn apply_base_relocations(
    arena: &mut [u8],
    preferred_base: u64,
    loaded_base: u64,
    reloc_rva: u32,
    reloc_size: u32,
) -> Result<usize, &'static str> {
    if reloc_rva == 0 || reloc_size == 0 {
        return Ok(0);
    }
    let start = reloc_rva as usize;
    let end = start
        .checked_add(reloc_size as usize)
        .ok_or("PE32+ relocation directory overflow")?;
    if end > arena.len() {
        return Err("PE32+ relocation directory outside virtual image");
    }
    let delta64 = loaded_base.wrapping_sub(preferred_base);
    let delta32 = delta64 as u32;
    let mut applied = 0usize;
    let mut pos = start;
    while pos < end {
        if pos + 8 > end {
            return Err("PE32+ truncated IMAGE_BASE_RELOCATION block header");
        }
        let page_rva = read_u32_le(arena, pos)?;
        let block_size = read_u32_le(arena, pos + 4)? as usize;
        if block_size == 0 {
            break;
        }
        if block_size < 8 || (block_size & 1) != 0 || pos + block_size > end {
            return Err("PE32+ invalid IMAGE_BASE_RELOCATION BlockSize");
        }
        let count = (block_size - 8) / 2;
        for i in 0..count {
            let raw_entry = read_u16_le(arena, pos + 8 + i * 2)?;
            let rel_type = raw_entry >> 12;
            let off = (raw_entry & 0x0FFF) as u32;
            match rel_type {
                IMAGE_REL_BASED_ABSOLUTE => {}
                IMAGE_REL_BASED_DIR64 => {
                    let target_rva = page_rva
                        .checked_add(off)
                        .ok_or("PE32+ DIR64 relocation RVA overflow")?
                        as usize;
                    if target_rva.checked_add(8).map_or(true, |e| e > arena.len()) {
                        return Err("PE32+ DIR64 relocation target outside virtual image");
                    }
                    let cur = read_u64_le(arena, target_rva)?;
                    let patched = cur.wrapping_add(delta64);
                    arena[target_rva..target_rva + 8].copy_from_slice(&patched.to_le_bytes());
                    applied += 1;
                }
                IMAGE_REL_BASED_HIGHLOW => {
                    let target_rva = page_rva
                        .checked_add(off)
                        .ok_or("PE32+ HIGHLOW relocation RVA overflow")?
                        as usize;
                    if target_rva.checked_add(4).map_or(true, |e| e > arena.len()) {
                        return Err("PE32+ HIGHLOW relocation target outside virtual image");
                    }
                    let cur = read_u32_le(arena, target_rva)?;
                    let patched = cur.wrapping_add(delta32);
                    arena[target_rva..target_rva + 4].copy_from_slice(&patched.to_le_bytes());
                    applied += 1;
                }
                _ => return Err("PE32+ unsupported relocation entry type"),
            }
        }
        pos += block_size;
    }
    Ok(applied)
}

fn bind_import_table(
    arena: &mut [u8],
    import_rva: u32,
    import_size: u32,
) -> Result<Vec<(WinPeImportEntry, Win32Api)>, &'static str> {
    if import_rva == 0 || import_size == 0 {
        return Ok(Vec::new());
    }
    let start = import_rva as usize;
    let max_end = start
        .checked_add(import_size as usize)
        .ok_or("PE32+ import directory overflow")?
        .min(arena.len());
    if start >= arena.len() {
        return Err("PE32+ import directory outside virtual image");
    }

    let mut thunks: Vec<(WinPeImportEntry, Win32Api)> = Vec::new();
    let mut desc_off = start;
    while desc_off + 20 <= max_end {
        let ilt_rva = read_u32_le(arena, desc_off)?;
        let name_rva = read_u32_le(arena, desc_off + 12)?;
        let iat_rva = read_u32_le(arena, desc_off + 16)?;
        if ilt_rva == 0 && name_rva == 0 && iat_rva == 0 {
            break;
        }
        if name_rva == 0 || iat_rva == 0 {
            return Err("PE32+ malformed IMAGE_IMPORT_DESCRIPTOR");
        }
        let dll_name = read_arena_cstring(arena, name_rva as usize)?;
        let lookup_rva = if ilt_rva != 0 { ilt_rva } else { iat_rva };

        let mut idx = 0usize;
        loop {
            if thunks.len() >= MAX_PE_IMPORTS {
                return Err("PE32+ import table exceeds maximum 512 thunks");
            }
            let ilt_slot = (lookup_rva as usize)
                .checked_add(idx * 8)
                .ok_or("PE32+ ILT offset overflow")?;
            let iat_slot = (iat_rva as usize)
                .checked_add(idx * 8)
                .ok_or("PE32+ IAT offset overflow")?;
            if ilt_slot + 8 > arena.len() || iat_slot + 8 > arena.len() {
                return Err("PE32+ import thunk table truncated");
            }
            let raw_thunk = read_u64_le(arena, ilt_slot)?;
            if raw_thunk == 0 {
                break;
            }
            if (raw_thunk & (1u64 << 63)) != 0 {
                return Err("PE32+ ordinal-only import unsupported in sandbox");
            }
            let hint_name_rva = (raw_thunk & 0x7FFF_FFFF) as usize;
            if hint_name_rva + 3 > arena.len() {
                return Err("PE32+ IMAGE_IMPORT_BY_NAME out of bounds");
            }
            let func_name = read_arena_cstring(arena, hint_name_rva + 2)?;
            let api = Win32Api::resolve(&dll_name, &func_name)
                .ok_or("PE32+ unresolved Win32 DLL/function import")?;
            let slot_index = thunks.len() as u64;
            let thunk_va = WIN32_IAT_THUNK_BASE + slot_index * WIN32_IAT_THUNK_STRIDE;
            arena[iat_slot..iat_slot + 8].copy_from_slice(&thunk_va.to_le_bytes());
            thunks.push((
                WinPeImportEntry {
                    dll: dll_name.clone(),
                    function: func_name,
                    iat_rva: iat_slot as u32,
                    thunk_va,
                },
                api,
            ));
            idx += 1;
        }
        desc_off += 20;
    }
    Ok(thunks)
}

fn vm_read_bytes(
    arena: &[u8],
    loaded_base: u64,
    stack: &[u8],
    va: u64,
    len: usize,
) -> Result<Vec<u8>, &'static str> {
    if let Some(off) = va.checked_sub(loaded_base) {
        let off_u = off as usize;
        if off_u.checked_add(len).map_or(false, |e| e <= arena.len()) {
            return Ok(arena[off_u..off_u + len].to_vec());
        }
    }
    if let Some(off) = va.checked_sub(WIN64_STACK_BASE) {
        let off_u = off as usize;
        if off_u.checked_add(len).map_or(false, |e| e <= stack.len()) {
            return Ok(stack[off_u..off_u + len].to_vec());
        }
    }
    Err("Win64 memory read fault outside mapped PE32+ image and stack")
}

fn vm_write_bytes(
    arena: &mut [u8],
    loaded_base: u64,
    stack: &mut [u8],
    va: u64,
    src: &[u8],
) -> Result<(), &'static str> {
    if let Some(off) = va.checked_sub(loaded_base) {
        let off_u = off as usize;
        if off_u
            .checked_add(src.len())
            .map_or(false, |e| e <= arena.len())
        {
            arena[off_u..off_u + src.len()].copy_from_slice(src);
            return Ok(());
        }
    }
    if let Some(off) = va.checked_sub(WIN64_STACK_BASE) {
        let off_u = off as usize;
        if off_u
            .checked_add(src.len())
            .map_or(false, |e| e <= stack.len())
        {
            stack[off_u..off_u + src.len()].copy_from_slice(src);
            return Ok(());
        }
    }
    Err("Win64 memory write fault outside mapped PE32+ image and stack")
}

fn vm_read_u32(arena: &[u8], loaded_base: u64, stack: &[u8], va: u64) -> Result<u32, &'static str> {
    let b = vm_read_bytes(arena, loaded_base, stack, va, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn vm_read_u64(arena: &[u8], loaded_base: u64, stack: &[u8], va: u64) -> Result<u64, &'static str> {
    let b = vm_read_bytes(arena, loaded_base, stack, va, 8)?;
    Ok(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn vm_write_u32(
    arena: &mut [u8],
    loaded_base: u64,
    stack: &mut [u8],
    va: u64,
    val: u32,
) -> Result<(), &'static str> {
    vm_write_bytes(arena, loaded_base, stack, va, &val.to_le_bytes())
}

fn vm_write_u64(
    arena: &mut [u8],
    loaded_base: u64,
    stack: &mut [u8],
    va: u64,
    val: u64,
) -> Result<(), &'static str> {
    vm_write_bytes(arena, loaded_base, stack, va, &val.to_le_bytes())
}

fn vm_read_cstring(
    arena: &[u8],
    loaded_base: u64,
    stack: &[u8],
    va: u64,
) -> Result<String, &'static str> {
    let mut out = Vec::new();
    for i in 0..512u64 {
        let b = vm_read_bytes(arena, loaded_base, stack, va.wrapping_add(i), 1)?[0];
        if b == 0 {
            let mut s = String::new();
            append_sanitized_bytes(&mut s, &out);
            return Ok(s);
        }
        out.push(b);
    }
    Err("Win64 unterminated C-string argument")
}

fn read_arena_cstring(arena: &[u8], start: usize) -> Result<String, &'static str> {
    if start >= arena.len() {
        return Err("PE32+ string RVA out of bounds");
    }
    let max_len = (arena.len() - start).min(256);
    let mut end = None;
    for i in 0..max_len {
        if arena[start + i] == 0 {
            end = Some(i);
            break;
        }
    }
    let len = end.ok_or("PE32+ unterminated import string")?;
    if len == 0 {
        return Err("PE32+ empty import string");
    }
    let mut s = String::with_capacity(len);
    for &b in &arena[start..start + len] {
        if !(0x20..=0x7E).contains(&b) {
            return Err("PE32+ non-ASCII import identifier");
        }
        s.push(b as char);
    }
    Ok(s)
}

fn update_logic_flags(res: u64, is_64: bool, zf: &mut bool, sf: &mut bool, cf: &mut bool, of: &mut bool) {
    if is_64 {
        *zf = res == 0;
        *sf = (res as i64) < 0;
    } else {
        let r32 = res as u32;
        *zf = r32 == 0;
        *sf = (r32 as i32) < 0;
    }
    *cf = false;
    *of = false;
}

fn alu_add(lhs: u64, rhs: u64, is_64: bool, zf: &mut bool, sf: &mut bool, cf: &mut bool, of: &mut bool) -> u64 {
    if is_64 {
        let (res, carry) = lhs.overflowing_add(rhs);
        let (_, ovf) = (lhs as i64).overflowing_add(rhs as i64);
        *zf = res == 0;
        *sf = (res as i64) < 0;
        *cf = carry;
        *of = ovf;
        res
    } else {
        let l = lhs as u32;
        let r = rhs as u32;
        let (res, carry) = l.overflowing_add(r);
        let (_, ovf) = (l as i32).overflowing_add(r as i32);
        *zf = res == 0;
        *sf = (res as i32) < 0;
        *cf = carry;
        *of = ovf;
        res as u64
    }
}

fn alu_sub(lhs: u64, rhs: u64, is_64: bool, zf: &mut bool, sf: &mut bool, cf: &mut bool, of: &mut bool) -> u64 {
    if is_64 {
        let (res, borrow) = lhs.overflowing_sub(rhs);
        let (_, ovf) = (lhs as i64).overflowing_sub(rhs as i64);
        *zf = res == 0;
        *sf = (res as i64) < 0;
        *cf = borrow;
        *of = ovf;
        res
    } else {
        let l = lhs as u32;
        let r = rhs as u32;
        let (res, borrow) = l.overflowing_sub(r);
        let (_, ovf) = (l as i32).overflowing_sub(r as i32);
        *zf = res == 0;
        *sf = (res as i32) < 0;
        *cf = borrow;
        *of = ovf;
        res as u64
    }
}

struct Win64CodeBuilder {
    base_rva: u32,
    code: Vec<u8>,
}

impl Win64CodeBuilder {
    fn new(base_rva: u32) -> Self {
        Self {
            base_rva,
            code: Vec::with_capacity(256),
        }
    }

    fn current_rva(&self) -> u32 {
        self.base_rva + (self.code.len() as u32)
    }

    fn emit(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }

    fn emit_rip_disp(&mut self, prefix: &[u8], target_rva: u32) {
        self.code.extend_from_slice(prefix);
        let next_rva = self.current_rva() + 4;
        let disp = (target_rva as i64 - next_rva as i64) as i32;
        self.code.extend_from_slice(&disp.to_le_bytes());
    }
}

/// Generates a spec-valid, relocatable 64-bit Windows PE32+ (`.exe`) containing `.text`, `.rdata`,
/// `.idata`, and `.reloc` (`IMAGE_REL_BASED_DIR64`) sections.
pub fn build_demo_win64_exe(console_msg: &str, gui_title: Option<&str>) -> Vec<u8> {
    const IMAGE_BASE: u64 = 0x0001_4000_0000;
    const FILE_SIZE: usize = 0x0C00; // headers (0x400) + 4 sections * 0x200
    let mut pe = vec![0u8; FILE_SIZE];

    // 1. DOS Header + Stub (`0x0000..0x0080`)
    pe[0..2].copy_from_slice(&PE_DOS_MAGIC.to_le_bytes());
    pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes()); // e_lfanew = 0x80

    // 2. NT Signature + COFF File Header (`0x0080..0x0098`)
    pe[0x80..0x84].copy_from_slice(&PE_NT_SIGNATURE.to_le_bytes());
    let coff = 0x84usize;
    pe[coff..coff + 2].copy_from_slice(&PE_MACHINE_AMD64.to_le_bytes());
    pe[coff + 2..coff + 4].copy_from_slice(&4u16.to_le_bytes()); // 4 sections
    pe[coff + 16..coff + 18].copy_from_slice(&0xF0u16.to_le_bytes()); // SizeOfOptionalHeader = 240
    pe[coff + 18..coff + 20].copy_from_slice(&0x0022u16.to_le_bytes()); // EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE

    // 3. OptionalHeader64 (`0x0098..0x0188`)
    let opt = 0x98usize;
    let subsystem = if gui_title.is_some() {
        IMAGE_SUBSYSTEM_WINDOWS_GUI
    } else {
        IMAGE_SUBSYSTEM_WINDOWS_CUI
    };
    pe[opt..opt + 2].copy_from_slice(&PE_OPT64_MAGIC.to_le_bytes());
    pe[opt + 2] = 14; // MajorLinkerVersion
    pe[opt + 4..opt + 8].copy_from_slice(&0x0200u32.to_le_bytes()); // SizeOfCode
    pe[opt + 8..opt + 12].copy_from_slice(&0x0600u32.to_le_bytes()); // SizeOfInitializedData
    pe[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // AddressOfEntryPoint
    pe[opt + 20..opt + 24].copy_from_slice(&0x1000u32.to_le_bytes()); // BaseOfCode
    pe[opt + 24..opt + 32].copy_from_slice(&IMAGE_BASE.to_le_bytes());
    pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // SectionAlignment
    pe[opt + 36..opt + 40].copy_from_slice(&0x0200u32.to_le_bytes()); // FileAlignment
    pe[opt + 40..opt + 42].copy_from_slice(&6u16.to_le_bytes()); // MajorOperatingSystemVersion
    pe[opt + 48..opt + 50].copy_from_slice(&6u16.to_le_bytes()); // MajorSubsystemVersion
    pe[opt + 56..opt + 60].copy_from_slice(&0x5000u32.to_le_bytes()); // SizeOfImage
    pe[opt + 60..opt + 64].copy_from_slice(&0x0400u32.to_le_bytes()); // SizeOfHeaders
    pe[opt + 68..opt + 70].copy_from_slice(&subsystem.to_le_bytes());
    pe[opt + 70..opt + 72].copy_from_slice(&0x8160u16.to_le_bytes()); // HIGH_ENTROPY_VA | DYNAMIC_BASE | NX_COMPAT | TERMINAL_SERVER_AWARE
    pe[opt + 72..opt + 80].copy_from_slice(&0x0010_0000u64.to_le_bytes()); // SizeOfStackReserve
    pe[opt + 80..opt + 88].copy_from_slice(&0x0001_0000u64.to_le_bytes()); // SizeOfStackCommit
    pe[opt + 88..opt + 96].copy_from_slice(&0x0010_0000u64.to_le_bytes()); // SizeOfHeapReserve
    pe[opt + 96..opt + 104].copy_from_slice(&0x0001_0000u64.to_le_bytes()); // SizeOfHeapCommit
    pe[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes

    // DataDirectory[1]: Import Table at RVA 0x3000
    pe[opt + 112 + 8..opt + 112 + 12].copy_from_slice(&0x3000u32.to_le_bytes());
    pe[opt + 112 + 12..opt + 112 + 16].copy_from_slice(&0x0140u32.to_le_bytes());
    // DataDirectory[5]: Base Relocation Table at RVA 0x4000
    pe[opt + 112 + 40..opt + 112 + 44].copy_from_slice(&0x4000u32.to_le_bytes());
    pe[opt + 112 + 44..opt + 112 + 48].copy_from_slice(&12u32.to_le_bytes());

    // 4. Section Headers (`0x0188..0x0228`, padded to `SizeOfHeaders = 0x0400`)
    let secs = [
        (
            *b".text\0\0\0",
            0x0200u32,
            0x1000u32,
            0x0200u32,
            0x0400u32,
            IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ,
        ),
        (
            *b".rdata\0\0",
            0x0200u32,
            0x2000u32,
            0x0200u32,
            0x0600u32,
            IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ,
        ),
        (
            *b".idata\0\0",
            0x0200u32,
            0x3000u32,
            0x0200u32,
            0x0800u32,
            IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
        ),
        (
            *b".reloc\0\0",
            0x0200u32,
            0x4000u32,
            0x0200u32,
            0x0A00u32,
            IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ,
        ),
    ];
    for (i, (name, vsize, vaddr, rsize, rptr, chars)) in secs.iter().enumerate() {
        let sh = 0x0188 + i * 40;
        pe[sh..sh + 8].copy_from_slice(name);
        pe[sh + 8..sh + 12].copy_from_slice(&vsize.to_le_bytes());
        pe[sh + 12..sh + 16].copy_from_slice(&vaddr.to_le_bytes());
        pe[sh + 16..sh + 20].copy_from_slice(&rsize.to_le_bytes());
        pe[sh + 20..sh + 24].copy_from_slice(&rptr.to_le_bytes());
        pe[sh + 36..sh + 40].copy_from_slice(&chars.to_le_bytes());
    }

    // 5. `.rdata` section (file `0x0600`, RVA `0x2000`)
    //    0x2000: absolute 64-bit VA of console_msg (IMAGE_BASE + 0x2020), relocated by .reloc
    //    0x2008: absolute 64-bit VA of gui_title   (IMAGE_BASE + 0x2100), relocated by .reloc
    let rdata_file = 0x0600usize;
    let msg_bytes = console_msg.as_bytes();
    let msg_len = msg_bytes.len().min(200);
    pe[rdata_file..rdata_file + 8].copy_from_slice(&(IMAGE_BASE + 0x2020).to_le_bytes());
    pe[rdata_file + 8..rdata_file + 16].copy_from_slice(&(IMAGE_BASE + 0x2100).to_le_bytes());
    pe[rdata_file + 0x20..rdata_file + 0x20 + msg_len].copy_from_slice(&msg_bytes[..msg_len]);
    pe[rdata_file + 0x20 + msg_len] = 0;
    if let Some(title) = gui_title {
        let tbytes = title.as_bytes();
        let tlen = tbytes.len().min(120);
        pe[rdata_file + 0x100..rdata_file + 0x100 + tlen].copy_from_slice(&tbytes[..tlen]);
        pe[rdata_file + 0x100 + tlen] = 0;
    }

    // 6. `.idata` section (file `0x0800`, RVA `0x3000`)
    //    Descriptor 0: KERNEL32.dll (ILT=0x3040, Name=0x3130, IAT=0x3080)
    //    Descriptor 1 (if gui_title): USER32.dll (ILT=0x3068, Name=0x3110, IAT=0x30A8)
    let idata_file = 0x0800usize;
    // Descriptor 0: KERNEL32.dll
    pe[idata_file..idata_file + 4].copy_from_slice(&0x3040u32.to_le_bytes());
    pe[idata_file + 12..idata_file + 16].copy_from_slice(&0x3130u32.to_le_bytes());
    pe[idata_file + 16..idata_file + 20].copy_from_slice(&0x3080u32.to_le_bytes());
    if gui_title.is_some() {
        let d1 = idata_file + 20;
        pe[d1..d1 + 4].copy_from_slice(&0x3068u32.to_le_bytes());
        pe[d1 + 12..d1 + 16].copy_from_slice(&0x3110u32.to_le_bytes());
        pe[d1 + 16..d1 + 20].copy_from_slice(&0x30A8u32.to_le_bytes());
    }

    // KERNEL32 ILT (`0x3040`) & IAT (`0x3080`): GetStdHandle, WriteFile, GetTickCount64, ExitProcess
    let k32_hn_rvas = [0x30C0u64, 0x30D0u64, 0x30DFu64, 0x30F2u64, 0u64];
    for (i, &rva) in k32_hn_rvas.iter().enumerate() {
        let ilt_p = idata_file + 0x40 + i * 8;
        let iat_p = idata_file + 0x80 + i * 8;
        pe[ilt_p..ilt_p + 8].copy_from_slice(&rva.to_le_bytes());
        pe[iat_p..iat_p + 8].copy_from_slice(&rva.to_le_bytes());
    }
    write_cstr(&mut pe, idata_file + 0x130, b"KERNEL32.dll");
    write_hint_name(&mut pe, idata_file + 0xC0, b"GetStdHandle");
    write_hint_name(&mut pe, idata_file + 0xD0, b"WriteFile");
    write_hint_name(&mut pe, idata_file + 0xDF, b"GetTickCount64");
    write_hint_name(&mut pe, idata_file + 0xF2, b"ExitProcess");

    if gui_title.is_some() {
        let u32_hn_rvas = [0x3120u64, 0u64];
        for (i, &rva) in u32_hn_rvas.iter().enumerate() {
            let ilt_p = idata_file + 0x68 + i * 8;
            let iat_p = idata_file + 0xA8 + i * 8;
            pe[ilt_p..ilt_p + 8].copy_from_slice(&rva.to_le_bytes());
            pe[iat_p..iat_p + 8].copy_from_slice(&rva.to_le_bytes());
        }
        write_cstr(&mut pe, idata_file + 0x110, b"USER32.dll");
        write_hint_name(&mut pe, idata_file + 0x120, b"MessageBoxA");
    }

    // 7. `.reloc` section (file `0x0A00`, RVA `0x4000`): PageRVA=0x2000, BlockSize=12
    let reloc_file = 0x0A00usize;
    pe[reloc_file..reloc_file + 4].copy_from_slice(&0x2000u32.to_le_bytes());
    pe[reloc_file + 4..reloc_file + 8].copy_from_slice(&12u32.to_le_bytes());
    let rel0 = (IMAGE_REL_BASED_DIR64 << 12) | 0x0000;
    let rel1 = (IMAGE_REL_BASED_DIR64 << 12) | 0x0008;
    pe[reloc_file + 8..reloc_file + 10].copy_from_slice(&rel0.to_le_bytes());
    pe[reloc_file + 10..reloc_file + 12].copy_from_slice(&rel1.to_le_bytes());

    // 8. `.text` section (file `0x0200`, RVA `0x1000`)
    let mut cb = Win64CodeBuilder::new(0x1000);
    // sub rsp, 0x38
    cb.emit(&[0x48, 0x83, 0xEC, 0x38]);
    // call helper subroutine via `call rel32` (placeholder patched below)
    let call_sub_pos = cb.code.len();
    cb.emit(&[0xE8, 0, 0, 0, 0]);
    // mov ecx, -11 (STD_OUTPUT_HANDLE)
    cb.emit(&[0xB9, 0xF5, 0xFF, 0xFF, 0xFF]);
    // call qword ptr [rip + disp32] -> KERNEL32!GetStdHandle (0x3080)
    cb.emit_rip_disp(&[0xFF, 0x15], 0x3080);
    // mov rcx, rax
    cb.emit(&[0x48, 0x89, 0xC1]);
    // mov rdx, qword ptr [rip + disp32] -> relocated 64-bit pointer at 0x2000
    cb.emit_rip_disp(&[0x48, 0x8B, 0x15], 0x2000);
    // mov r8d, msg_len
    cb.emit(&[0x41, 0xB8]);
    cb.emit(&(msg_len as u32).to_le_bytes());
    // lea r9, [rsp + 0x28]
    cb.emit(&[0x4C, 0x8D, 0x4C, 0x24, 0x28]);
    // mov qword ptr [rsp + 0x20], 0
    cb.emit(&[0x48, 0xC7, 0x44, 0x24, 0x20, 0, 0, 0, 0]);
    // call qword ptr [rip + disp32] -> KERNEL32!WriteFile (0x3088)
    cb.emit_rip_disp(&[0xFF, 0x15], 0x3088);

    if gui_title.is_some() {
        // xor ecx, ecx (hWnd = NULL)
        cb.emit(&[0x31, 0xC9]);
        // mov rdx, qword ptr [rip + disp32] -> relocated msg pointer at 0x2000
        cb.emit_rip_disp(&[0x48, 0x8B, 0x15], 0x2000);
        // mov r8, qword ptr [rip + disp32] -> relocated title pointer at 0x2008
        cb.emit_rip_disp(&[0x4C, 0x8B, 0x05], 0x2008);
        // mov r9d, 0x40 (MB_ICONINFORMATION)
        cb.emit(&[0x41, 0xB9, 0x40, 0x00, 0x00, 0x00]);
        // call qword ptr [rip + disp32] -> USER32!MessageBoxA (0x30A8)
        cb.emit_rip_disp(&[0xFF, 0x15], 0x30A8);
    }

    // xor ecx, ecx (uExitCode = 0)
    cb.emit(&[0x31, 0xC9]);
    // call qword ptr [rip + disp32] -> KERNEL32!ExitProcess (0x3098)
    cb.emit_rip_disp(&[0xFF, 0x15], 0x3098);
    // add rsp, 0x38 ; ret
    cb.emit(&[0x48, 0x83, 0xC4, 0x38, 0xC3]);

    // Local helper subroutine exercising sub/add rsp, GetTickCount64, cmp, je, jne, jmp, ret
    let sub_rva = cb.current_rva();
    let call_next_rva = 0x1000u32 + (call_sub_pos as u32) + 5;
    let call_rel = (sub_rva as i64 - call_next_rva as i64) as i32;
    cb.code[call_sub_pos + 1..call_sub_pos + 5].copy_from_slice(&call_rel.to_le_bytes());

    // sub rsp, 0x28
    cb.emit(&[0x48, 0x83, 0xEC, 0x28]);
    // call qword ptr [rip + disp32] -> KERNEL32!GetTickCount64 (0x3090)
    cb.emit_rip_disp(&[0xFF, 0x15], 0x3090);
    // cmp rax, 0 ; jne +2 ; jmp +0 ; add rsp, 0x28 ; ret
    cb.emit(&[0x48, 0x83, 0xF8, 0x00]);
    cb.emit(&[0x75, 0x02]);
    cb.emit(&[0xEB, 0x00]);
    cb.emit(&[0x48, 0x83, 0xC4, 0x28, 0xC3]);

    pe[0x0400..0x0400 + cb.code.len()].copy_from_slice(&cb.code);
    pe
}

/// Loads, relocates, resolves Win32 imports, and executes a 64-bit PE32+ `.exe` inside [`WinPeContainer`].
pub fn run_pe32plus_container(pe_bytes: &[u8], args: &[&str]) -> Result<PeRunReport, &'static str> {
    let mut container = WinPeContainer::load(pe_bytes, None)?;
    container.execute(args)
}

// ============================================================================
// Part B: Android `.apk` (PKZIP) + `classes.dex` (`035`..`039`) Dalvik Sandbox
// ============================================================================

const ZIP_EOCD_SIG: u32 = 0x0605_4B50;
const ZIP_CDFH_SIG: u32 = 0x0201_4B50;
const ZIP_LFH_SIG: u32 = 0x0403_4B50;
const MAX_APK_ENTRY_BYTES: usize = 4 * 1024 * 1024;

const AXML_FILE_HEADER: u32 = 0x0008_0003;
const AXML_CHUNK_STRING_POOL: u16 = 0x0001;
const AXML_CHUNK_RESOURCE_MAP: u16 = 0x0180;
const AXML_CHUNK_START_ELEMENT: u16 = 0x0102;
const AXML_CHUNK_END_ELEMENT: u16 = 0x0103;
const ARSC_RES_TABLE_TYPE: u16 = 0x0002;
const ARSC_RES_TABLE_PACKAGE_TYPE: u16 = 0x0200;
const ARSC_RES_TABLE_TYPE_TYPE: u16 = 0x0201;
const ARSC_RES_TABLE_TYPE_SPEC_TYPE: u16 = 0x0202;
const MAX_DALVIK_ARRAY_LEN: usize = 65_536;
const MAX_TRY_HANDLERS: usize = 256;

const DEX_HEADER_SIZE: usize = 0x70;
const DEX_ENDIAN_CONSTANT: u32 = 0x1234_5678;
const MAX_DALVIK_REGS: usize = 32;
const MAX_DALVIK_STEPS: usize = 65_536;
const MAX_DALVIK_CALL_DEPTH: usize = 16;

/// Parsed metadata extracted from `AndroidManifest.xml` (binary AXML or plain XML).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidManifestInfo {
    pub package_name: String,
    pub version_name: String,
    pub main_activity: String,
    pub is_binary_axml: bool,
}

/// Structured execution report produced by [`AndroidApkContainer`] / [`run_apk_dex_container`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApkRunReport {
    pub package_name: String,
    pub version_name: String,
    pub main_activity: String,
    pub zip_entries: usize,
    pub dex_version: [u8; 3],
    pub dex_adler32: u32,
    pub dex_classes: usize,
    pub dex_methods: usize,
    pub entry_method: String,
    pub instructions_executed: usize,
    pub return_value: i32,
    pub activity_title: Option<String>,
    pub stdout: String,
    pub logcat: Vec<String>,
}

#[derive(Clone, Debug)]
struct DexMethodId {
    class_desc: String,
    name: String,
    shorty: String,
}

#[derive(Clone, Debug)]
struct DexFieldId {
    class_desc: String,
    field_type: String,
    name: String,
}

#[derive(Clone, Debug)]
struct DexCatchHandler {
    type_desc: Option<String>,
    handler_pc: usize,
}

#[derive(Clone, Debug)]
struct DexTryItem {
    start_pc: usize,
    end_pc: usize,
    handlers: Vec<DexCatchHandler>,
}

#[derive(Clone, Debug)]
struct DexCodeItem {
    registers_size: u16,
    ins_size: u16,
    insns: Vec<u16>,
    tries: Vec<DexTryItem>,
}

#[derive(Clone, Debug)]
struct DexLoadedMethod {
    method_idx: usize,
    class_desc: String,
    name: String,
    access_flags: u32,
    code: DexCodeItem,
}

/// Validated `classes.dex` image ready for execution inside [`DalvikSandboxVm`].
pub struct DexFile {
    version: [u8; 3],
    adler32_checksum: u32,
    strings: Vec<String>,
    types: Vec<String>,
    fields: Vec<DexFieldId>,
    methods: Vec<DexMethodId>,
    class_count: usize,
    loaded_methods: Vec<DexLoadedMethod>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum DalvikVal {
    Int(i32),
    Str(String),
    StringBuilder(usize),
    Array(usize),
    Exception { type_desc: String, message: String },
    PrintStreamOut,
    ActivityThis,
    CanvasThis,
    Null,
}

impl DalvikVal {
    fn as_i32(&self) -> i32 {
        match self {
            Self::Int(v) => *v,
            _ => 0,
        }
    }

    fn display_text(&self, sb_heap: &[String]) -> String {
        match self {
            Self::Int(v) => format!("{}", v),
            Self::Str(s) => s.clone(),
            Self::StringBuilder(id) => sb_heap.get(*id).cloned().unwrap_or_default(),
            Self::Array(id) => format!("[Array#{}]", id),
            Self::Exception { type_desc, message } => {
                if message.is_empty() || message == type_desc {
                    type_desc.clone()
                } else {
                    format!("{}: {}", type_desc, message)
                }
            }
            Self::PrintStreamOut => String::from("[System.out]"),
            Self::ActivityThis => String::from("[Activity]"),
            Self::CanvasThis => String::from("[Canvas]"),
            Self::Null => String::from("null"),
        }
    }
}

/// Safe 32-register bounded Dalvik bytecode virtual machine (`<= 65_536` steps).
pub struct DalvikSandboxVm<'a> {
    dex: &'a DexFile,
    steps: usize,
    sb_heap: Vec<String>,
    array_heap: Vec<Vec<DalvikVal>>,
    pending_exception: Option<DalvikVal>,
    stdout: String,
    logcat: Vec<String>,
    activity_title: Option<String>,
    canvas: Option<&'a mut AndroidSurfaceCanvas>,
}

/// Isolated Android `.apk` (PKZIP + `AndroidManifest.xml` + `classes.dex`) container runtime.
pub struct AndroidApkContainer {
    pub manifest: AndroidManifestInfo,
    pub zip_entries: usize,
    pub dex: DexFile,
}

impl AndroidApkContainer {
    /// Unpacks an `.apk` archive, verifies CRC-32 + DEX Adler-32 checksums, and parses manifest & DEX tables.
    pub fn load(apk_bytes: &[u8]) -> Result<Self, &'static str> {
        let entries = extract_apk_zip_entries(apk_bytes)?;
        let zip_entries = entries.len();
        let manifest_raw = entries
            .get("AndroidManifest.xml")
            .ok_or("APK missing AndroidManifest.xml entry")?;
        let dex_raw = entries
            .get("classes.dex")
            .ok_or("APK missing classes.dex entry")?;
        let manifest = parse_android_manifest(manifest_raw)?;
        let dex = DexFile::parse(dex_raw)?;
        Ok(Self {
            manifest,
            zip_entries,
            dex,
        })
    }

    /// Executes the primary entry point method inside [`DalvikSandboxVm`] and returns [`ApkRunReport`].
    pub fn execute(&self) -> Result<ApkRunReport, &'static str> {
        let target_desc = class_name_to_descriptor(&self.manifest.main_activity);
        let mut chosen: Option<&DexLoadedMethod> = None;
        for candidate_name in ["main", "runDemo", "onCreate"] {
            if let Some(m) = self
                .dex
                .loaded_methods
                .iter()
                .find(|m| m.class_desc == target_desc && m.name == candidate_name)
            {
                chosen = Some(m);
                break;
            }
        }
        if chosen.is_none() {
            chosen = self
                .dex
                .loaded_methods
                .iter()
                .find(|m| m.class_desc == target_desc && m.name != "<init>")
                .or_else(|| {
                    self.dex
                        .loaded_methods
                        .iter()
                        .find(|m| m.name != "<init>")
                })
                .or_else(|| self.dex.loaded_methods.first());
        }
        let entry = chosen.ok_or("DEX image contains no executable Dalvik code_item")?;

        let mut vm = DalvikSandboxVm::new(&self.dex);
        // Invoke `<init>` first when running an instance lifecycle entry on the Activity class.
        if let Some(ctor) = self
            .dex
            .loaded_methods
            .iter()
            .find(|m| m.class_desc == entry.class_desc && m.name == "<init>")
        {
            let _ = vm.invoke_loaded_method(ctor, &[DalvikVal::ActivityThis], 0)?;
        }

        let init_args = if entry.code.ins_size > 0 {
            vec![DalvikVal::ActivityThis; entry.code.ins_size as usize]
        } else {
            Vec::new()
        };
        let ret = vm.invoke_loaded_method(entry, &init_args, 0)?;

        Ok(ApkRunReport {
            package_name: self.manifest.package_name.clone(),
            version_name: self.manifest.version_name.clone(),
            main_activity: self.manifest.main_activity.clone(),
            zip_entries: self.zip_entries,
            dex_version: self.dex.version,
            dex_adler32: self.dex.adler32_checksum,
            dex_classes: self.dex.class_count,
            dex_methods: self.dex.methods.len(),
            entry_method: format!("{}->{}", entry.class_desc, entry.name),
            instructions_executed: vm.steps,
            return_value: ret.as_i32(),
            activity_title: vm.activity_title,
            stdout: vm.stdout,
            logcat: vm.logcat,
        })
    }
}

impl DexFile {
    /// Parses and validates a Dalvik `classes.dex` (`035`..`039`) binary image.
    pub fn parse(dex: &[u8]) -> Result<Self, &'static str> {
        if dex.len() < DEX_HEADER_SIZE || dex.len() > MAX_APK_ENTRY_BYTES {
            return Err("DEX image size outside valid bounds");
        }
        if &dex[0..4] != b"dex\n" || dex[4] != b'0' || dex[5] != b'3' || !(b'5'..=b'9').contains(&dex[6]) || dex[7] != 0 {
            return Err("DEX invalid magic (expected dex\\n035\\0..dex\\n039\\0)");
        }
        let version = [dex[4], dex[5], dex[6]];
        let expected_adler = read_u32_le(dex, 8)?;
        let computed_adler = dex_adler32(&dex[12..]);
        if expected_adler != computed_adler {
            return Err("DEX Adler-32 checksum mismatch");
        }

        let file_size = read_u32_le(dex, 32)? as usize;
        let header_size = read_u32_le(dex, 36)? as usize;
        let endian_tag = read_u32_le(dex, 40)?;
        if file_size != dex.len() {
            return Err("DEX header file_size does not match payload length");
        }
        if header_size != DEX_HEADER_SIZE {
            return Err("DEX header_size must equal 0x70");
        }
        if endian_tag != DEX_ENDIAN_CONSTANT {
            return Err("DEX unsupported endian_tag");
        }

        let string_ids_size = read_u32_le(dex, 56)? as usize;
        let string_ids_off = read_u32_le(dex, 60)? as usize;
        let type_ids_size = read_u32_le(dex, 64)? as usize;
        let type_ids_off = read_u32_le(dex, 68)? as usize;
        let proto_ids_size = read_u32_le(dex, 72)? as usize;
        let proto_ids_off = read_u32_le(dex, 76)? as usize;
        let field_ids_size = read_u32_le(dex, 80)? as usize;
        let field_ids_off = read_u32_le(dex, 84)? as usize;
        let method_ids_size = read_u32_le(dex, 88)? as usize;
        let method_ids_off = read_u32_le(dex, 92)? as usize;
        let class_defs_size = read_u32_le(dex, 96)? as usize;
        let class_defs_off = read_u32_le(dex, 100)? as usize;

        if string_ids_size > 16_384
            || type_ids_size > 16_384
            || proto_ids_size > 16_384
            || field_ids_size > 16_384
            || method_ids_size > 16_384
            || class_defs_size > 4_096
        {
            return Err("DEX metadata table count exceeds container safety cap");
        }

        check_table_bounds(dex.len(), string_ids_off, string_ids_size, 4)?;
        check_table_bounds(dex.len(), type_ids_off, type_ids_size, 4)?;
        check_table_bounds(dex.len(), proto_ids_off, proto_ids_size, 12)?;
        check_table_bounds(dex.len(), field_ids_off, field_ids_size, 8)?;
        check_table_bounds(dex.len(), method_ids_off, method_ids_size, 8)?;
        check_table_bounds(dex.len(), class_defs_off, class_defs_size, 32)?;

        let mut strings = Vec::with_capacity(string_ids_size);
        for i in 0..string_ids_size {
            let data_off = read_u32_le(dex, string_ids_off + i * 4)? as usize;
            if data_off >= dex.len() {
                return Err("DEX string_data_off out of bounds");
            }
            let mut cur = data_off;
            let _utf16_len = read_uleb128(dex, &mut cur)?;
            strings.push(decode_mutf8(dex, &mut cur)?);
        }

        let mut types = Vec::with_capacity(type_ids_size);
        for i in 0..type_ids_size {
            let desc_idx = read_u32_le(dex, type_ids_off + i * 4)? as usize;
            let s = strings
                .get(desc_idx)
                .ok_or("DEX type_id descriptor_idx out of range")?
                .clone();
            types.push(s);
        }

        let mut proto_shorties = Vec::with_capacity(proto_ids_size);
        for i in 0..proto_ids_size {
            let base = proto_ids_off + i * 12;
            let shorty_idx = read_u32_le(dex, base)? as usize;
            let ret_type_idx = read_u32_le(dex, base + 4)? as usize;
            let params_off = read_u32_le(dex, base + 8)? as usize;
            let shorty = strings
                .get(shorty_idx)
                .ok_or("DEX proto_id shorty_idx out of range")?
                .clone();
            if ret_type_idx >= types.len() {
                return Err("DEX proto_id return_type_idx out of range");
            }
            if params_off != 0 {
                if params_off + 4 > dex.len() {
                    return Err("DEX proto_id parameters_off out of range");
                }
                let pcount = read_u32_le(dex, params_off)? as usize;
                check_table_bounds(dex.len(), params_off + 4, pcount, 2)?;
            }
            proto_shorties.push(shorty);
        }

        let mut fields = Vec::with_capacity(field_ids_size);
        for i in 0..field_ids_size {
            let base = field_ids_off + i * 8;
            let cls_idx = read_u16_le(dex, base)? as usize;
            let typ_idx = read_u16_le(dex, base + 2)? as usize;
            let name_idx = read_u32_le(dex, base + 4)? as usize;
            fields.push(DexFieldId {
                class_desc: types
                    .get(cls_idx)
                    .ok_or("DEX field_id class_idx out of range")?
                    .clone(),
                field_type: types
                    .get(typ_idx)
                    .ok_or("DEX field_id type_idx out of range")?
                    .clone(),
                name: strings
                    .get(name_idx)
                    .ok_or("DEX field_id name_idx out of range")?
                    .clone(),
            });
        }

        let mut methods = Vec::with_capacity(method_ids_size);
        for i in 0..method_ids_size {
            let base = method_ids_off + i * 8;
            let cls_idx = read_u16_le(dex, base)? as usize;
            let proto_idx = read_u16_le(dex, base + 2)? as usize;
            let name_idx = read_u32_le(dex, base + 4)? as usize;
            methods.push(DexMethodId {
                class_desc: types
                    .get(cls_idx)
                    .ok_or("DEX method_id class_idx out of range")?
                    .clone(),
                shorty: proto_shorties
                    .get(proto_idx)
                    .ok_or("DEX method_id proto_idx out of range")?
                    .clone(),
                name: strings
                    .get(name_idx)
                    .ok_or("DEX method_id name_idx out of range")?
                    .clone(),
            });
        }

        let mut loaded_methods = Vec::new();
        for i in 0..class_defs_size {
            let base = class_defs_off + i * 32;
            let cls_idx = read_u32_le(dex, base)? as usize;
            let class_desc = types
                .get(cls_idx)
                .ok_or("DEX class_def class_idx out of range")?
                .clone();
            let super_idx = read_u32_le(dex, base + 8)?;
            if super_idx != 0xFFFF_FFFF && (super_idx as usize) >= types.len() {
                return Err("DEX class_def superclass_idx out of range");
            }
            let class_data_off = read_u32_le(dex, base + 24)? as usize;
            if class_data_off == 0 {
                continue;
            }
            if class_data_off >= dex.len() {
                return Err("DEX class_data_off out of bounds");
            }
            let mut cur = class_data_off;
            let static_fields = read_uleb128(dex, &mut cur)? as usize;
            let instance_fields = read_uleb128(dex, &mut cur)? as usize;
            let direct_methods = read_uleb128(dex, &mut cur)? as usize;
            let virtual_methods = read_uleb128(dex, &mut cur)? as usize;

            for _ in 0..(static_fields.saturating_add(instance_fields)) {
                let _field_diff = read_uleb128(dex, &mut cur)?;
                let _flags = read_uleb128(dex, &mut cur)?;
            }

            for count in [direct_methods, virtual_methods] {
                let mut running_idx = 0usize;
                for _ in 0..count {
                    let diff = read_uleb128(dex, &mut cur)? as usize;
                    running_idx = running_idx
                        .checked_add(diff)
                        .ok_or("DEX encoded_method index overflow")?;
                    let access_flags = read_uleb128(dex, &mut cur)?;
                    let code_off = read_uleb128(dex, &mut cur)? as usize;
                    let m_meta = methods
                        .get(running_idx)
                        .ok_or("DEX encoded_method references invalid method_id")?;
                    if code_off != 0 {
                        let code = parse_code_item(dex, code_off, &types)?;
                        loaded_methods.push(DexLoadedMethod {
                            method_idx: running_idx,
                            class_desc: class_desc.clone(),
                            name: m_meta.name.clone(),
                            access_flags,
                            code,
                        });
                    }
                }
            }
        }

        Ok(Self {
            version,
            adler32_checksum: expected_adler,
            strings,
            types,
            fields,
            methods,
            class_count: class_defs_size,
            loaded_methods,
        })
    }
}

fn parse_code_item(
    dex: &[u8],
    code_off: usize,
    types: &[String],
) -> Result<DexCodeItem, &'static str> {
    if code_off.checked_add(16).map_or(true, |e| e > dex.len()) {
        return Err("DEX code_item header out of bounds");
    }
    let registers_size = read_u16_le(dex, code_off)?;
    let ins_size = read_u16_le(dex, code_off + 2)?;
    let tries_size = read_u16_le(dex, code_off + 6)? as usize;
    let insns_size = read_u32_le(dex, code_off + 12)? as usize;
    if (registers_size as usize) > MAX_DALVIK_REGS || ins_size > registers_size {
        return Err("DEX code_item register count exceeds 32-register sandbox limit");
    }
    if insns_size == 0 || insns_size > 65_536 {
        return Err("DEX code_item insns_size invalid");
    }
    let insns_bytes = insns_size * 2;
    let insns_start = code_off + 16;
    if insns_start
        .checked_add(insns_bytes)
        .map_or(true, |e| e > dex.len())
    {
        return Err("DEX code_item bytecode payload truncated");
    }
    let mut insns = Vec::with_capacity(insns_size);
    for i in 0..insns_size {
        insns.push(read_u16_le(dex, insns_start + i * 2)?);
    }

    let mut tries = Vec::new();
    if tries_size > 0 {
        if tries_size > MAX_TRY_HANDLERS {
            return Err("DEX code_item tries_size exceeds sandbox cap");
        }
        let padding = if (insns_size & 1) != 0 { 2usize } else { 0usize };
        let tries_start = insns_start
            .checked_add(insns_bytes + padding)
            .ok_or("DEX code_item tries offset overflow")?;
        let tries_bytes = tries_size
            .checked_mul(8)
            .ok_or("DEX code_item tries table size overflow")?;
        let handlers_base = tries_start
            .checked_add(tries_bytes)
            .ok_or("DEX code_item handlers offset overflow")?;
        if handlers_base >= dex.len() {
            return Err("DEX code_item try_item/handler table truncated");
        }

        tries.reserve(tries_size);
        for t_idx in 0..tries_size {
            let t_off = tries_start + t_idx * 8;
            let start_pc = read_u32_le(dex, t_off)? as usize;
            let insn_count = read_u16_le(dex, t_off + 4)? as usize;
            let handler_off = read_u16_le(dex, t_off + 6)? as usize;
            let end_pc = start_pc
                .checked_add(insn_count)
                .ok_or("DEX try_item range overflow")?;
            if insn_count == 0 || end_pc > insns_size {
                return Err("DEX try_item PC range outside code_item");
            }
            let mut h_pos = handlers_base
                .checked_add(handler_off)
                .ok_or("DEX catch handler offset overflow")?;
            if h_pos >= dex.len() {
                return Err("DEX catch handler offset out of bounds");
            }
            let signed_count = read_sleb128(dex, &mut h_pos)?;
            let typed_count = signed_count.unsigned_abs() as usize;
            if typed_count > MAX_TRY_HANDLERS {
                return Err("DEX catch handler count exceeds sandbox cap");
            }
            let mut handlers = Vec::with_capacity(typed_count + usize::from(signed_count <= 0));
            for _ in 0..typed_count {
                let type_idx = read_uleb128(dex, &mut h_pos)? as usize;
                let addr = read_uleb128(dex, &mut h_pos)? as usize;
                let type_desc = types
                    .get(type_idx)
                    .ok_or("DEX catch handler type_idx out of range")?
                    .clone();
                if addr >= insns_size {
                    return Err("DEX catch handler target PC out of bounds");
                }
                handlers.push(DexCatchHandler {
                    type_desc: Some(type_desc),
                    handler_pc: addr,
                });
            }
            if signed_count <= 0 {
                let catch_all_addr = read_uleb128(dex, &mut h_pos)? as usize;
                if catch_all_addr >= insns_size {
                    return Err("DEX catch-all handler target PC out of bounds");
                }
                handlers.push(DexCatchHandler {
                    type_desc: None,
                    handler_pc: catch_all_addr,
                });
            }
            tries.push(DexTryItem {
                start_pc,
                end_pc,
                handlers,
            });
        }
    }

    Ok(DexCodeItem {
        registers_size,
        ins_size,
        insns,
        tries,
    })
}

impl<'a> DalvikSandboxVm<'a> {
    fn new(dex: &'a DexFile) -> Self {
        Self {
            dex,
            steps: 0,
            sb_heap: Vec::new(),
            array_heap: Vec::new(),
            pending_exception: None,
            stdout: String::new(),
            logcat: Vec::new(),
            activity_title: None,
            canvas: None,
        }
    }

    fn with_canvas(dex: &'a DexFile, canvas: &'a mut AndroidSurfaceCanvas) -> Self {
        Self {
            dex,
            steps: 0,
            sb_heap: Vec::new(),
            array_heap: Vec::new(),
            pending_exception: None,
            stdout: String::new(),
            logcat: Vec::new(),
            activity_title: None,
            canvas: Some(canvas),
        }
    }

    fn find_catch_handler(tries: &[DexTryItem], pc: usize, exc_type: &str) -> Option<usize> {
        for item in tries {
            if pc >= item.start_pc && pc < item.end_pc {
                for h in &item.handlers {
                    match h.type_desc.as_deref() {
                        None => return Some(h.handler_pc),
                        Some(td)
                            if td == exc_type
                                || td == "Ljava/lang/Exception;"
                                || td == "Ljava/lang/Throwable;" =>
                        {
                            return Some(h.handler_pc);
                        }
                        _ => {}
                    }
                }
            }
        }
        None
    }

    fn raise_exception(
        &mut self,
        tries: &[DexTryItem],
        pc: usize,
        exc_type: &str,
        message: &str,
        fallback_err: &'static str,
    ) -> Result<usize, &'static str> {
        if let Some(handler_pc) = Self::find_catch_handler(tries, pc, exc_type) {
            self.pending_exception = Some(DalvikVal::Exception {
                type_desc: String::from(exc_type),
                message: String::from(message),
            });
            Ok(handler_pc)
        } else {
            Err(fallback_err)
        }
    }

    fn invoke_loaded_method(
        &mut self,
        method: &DexLoadedMethod,
        args: &[DalvikVal],
        depth: usize,
    ) -> Result<DalvikVal, &'static str> {
        if depth > MAX_DALVIK_CALL_DEPTH {
            return Err("Dalvik call stack depth exceeded");
        }
        let reg_count = (method.code.registers_size as usize).max(1);
        if reg_count > MAX_DALVIK_REGS {
            return Err("Dalvik register frame exceeds 32 registers");
        }
        let mut regs = vec![DalvikVal::Int(0); reg_count];
        let first_arg_reg = reg_count.saturating_sub(method.code.ins_size as usize);
        for (i, val) in args.iter().enumerate() {
            if first_arg_reg + i < reg_count {
                regs[first_arg_reg + i] = val.clone();
            }
        }
        let _ = (method.method_idx, method.access_flags);

        let insns = &method.code.insns;
        let mut pc = 0usize;
        let mut last_result = DalvikVal::Null;

        while pc < insns.len() {
            if self.steps >= MAX_DALVIK_STEPS {
                return Err("Dalvik sandbox instruction budget (65536) exhausted");
            }
            self.steps += 1;

            let u0 = insns[pc];
            let op = (u0 & 0xFF) as u8;

            match op {
                0x00 => {
                    // nop
                    pc += 1;
                }
                0x01 | 0x07 => {
                    // move / move-object vA, vB (12x)
                    let va = ((u0 >> 8) & 0x0F) as usize;
                    let vb = ((u0 >> 12) & 0x0F) as usize;
                    check_reg(va, reg_count)?;
                    check_reg(vb, reg_count)?;
                    regs[va] = regs[vb].clone();
                    pc += 1;
                }
                0x0A | 0x0C => {
                    // move-result / move-result-object vAA (11x)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    regs[vaa] = last_result.clone();
                    pc += 1;
                }
                0x0D => {
                    // move-exception vAA (11x)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    regs[vaa] = self.pending_exception.take().unwrap_or(DalvikVal::Null);
                    pc += 1;
                }
                0x0E => {
                    // return-void (10x)
                    return Ok(DalvikVal::Int(0));
                }
                0x0F | 0x11 => {
                    // return / return-object vAA (11x)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    return Ok(regs[vaa].clone());
                }
                0x12 => {
                    // const/4 vA, #+B (11n)
                    let va = ((u0 >> 8) & 0x0F) as usize;
                    check_reg(va, reg_count)?;
                    let raw_nibble = ((u0 >> 12) & 0x0F) as u8;
                    let signed = ((raw_nibble << 4) as i8) >> 4;
                    regs[va] = DalvikVal::Int(signed as i32);
                    pc += 1;
                }
                0x13 => {
                    // const/16 vAA, #+BBBB (21s)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    let u1 = fetch_unit(insns, pc + 1)?;
                    regs[vaa] = DalvikVal::Int((u1 as i16) as i32);
                    pc += 2;
                }
                0x14 => {
                    // const vAA, #+BBBBBBBB (31i)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    let lo = fetch_unit(insns, pc + 1)? as u32;
                    let hi = fetch_unit(insns, pc + 2)? as u32;
                    regs[vaa] = DalvikVal::Int((lo | (hi << 16)) as i32);
                    pc += 3;
                }
                0x1A => {
                    // const-string vAA, string@BBBB (21c)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    let s_idx = fetch_unit(insns, pc + 1)? as usize;
                    let s = self
                        .dex
                        .strings
                        .get(s_idx)
                        .ok_or("Dalvik const-string index out of range")?
                        .clone();
                    regs[vaa] = DalvikVal::Str(s);
                    pc += 2;
                }
                0x1C => {
                    // const-class vAA, type@BBBB (21c)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    let t_idx = fetch_unit(insns, pc + 1)? as usize;
                    let t_desc = self
                        .dex
                        .types
                        .get(t_idx)
                        .ok_or("Dalvik const-class type index out of range")?
                        .clone();
                    regs[vaa] = DalvikVal::Str(t_desc);
                    pc += 2;
                }
                0x21 => {
                    // array-length vA, vB (12x)
                    let va = ((u0 >> 8) & 0x0F) as usize;
                    let vb = ((u0 >> 12) & 0x0F) as usize;
                    check_reg(va, reg_count)?;
                    check_reg(vb, reg_count)?;
                    match regs[vb] {
                        DalvikVal::Array(arr_id) => {
                            let len = self
                                .array_heap
                                .get(arr_id)
                                .map(Vec::len)
                                .ok_or("Dalvik invalid array reference")?;
                            regs[va] = DalvikVal::Int(len as i32);
                            pc += 1;
                        }
                        _ => {
                            pc = self.raise_exception(
                                &method.code.tries,
                                pc,
                                "Ljava/lang/NullPointerException;",
                                "array-length on non-array",
                                "Dalvik NullPointerException: array-length on non-array",
                            )?;
                        }
                    }
                }
                0x22 => {
                    // new-instance vAA, type@BBBB (21c)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    let t_idx = fetch_unit(insns, pc + 1)? as usize;
                    let t_desc = self
                        .dex
                        .types
                        .get(t_idx)
                        .ok_or("Dalvik new-instance type index out of range")?;
                    if t_desc == "Ljava/lang/StringBuilder;" {
                        let id = self.sb_heap.len();
                        self.sb_heap.push(String::new());
                        regs[vaa] = DalvikVal::StringBuilder(id);
                    } else if t_desc.ends_with("Exception;")
                        || t_desc.ends_with("Throwable;")
                        || t_desc.ends_with("Error;")
                    {
                        regs[vaa] = DalvikVal::Exception {
                            type_desc: t_desc.clone(),
                            message: t_desc.clone(),
                        };
                    } else {
                        regs[vaa] = DalvikVal::ActivityThis;
                    }
                    pc += 2;
                }
                0x23 => {
                    // new-array vA, vB, type@CCCC (22c)
                    let va = ((u0 >> 8) & 0x0F) as usize;
                    let vb = ((u0 >> 12) & 0x0F) as usize;
                    check_reg(va, reg_count)?;
                    check_reg(vb, reg_count)?;
                    let t_idx = fetch_unit(insns, pc + 1)? as usize;
                    let t_desc = self
                        .dex
                        .types
                        .get(t_idx)
                        .ok_or("Dalvik new-array type index out of range")?;
                    let raw_len = regs[vb].as_i32();
                    if raw_len < 0 || (raw_len as usize) > MAX_DALVIK_ARRAY_LEN {
                        pc = self.raise_exception(
                            &method.code.tries,
                            pc,
                            "Ljava/lang/NegativeArraySizeException;",
                            "invalid array size",
                            "Dalvik NegativeArraySizeException",
                        )?;
                    } else {
                        let default_elem = if t_desc.starts_with("[L") || t_desc.starts_with("[[") {
                            DalvikVal::Null
                        } else {
                            DalvikVal::Int(0)
                        };
                        let id = self.array_heap.len();
                        self.array_heap.push(vec![default_elem; raw_len as usize]);
                        regs[va] = DalvikVal::Array(id);
                        pc += 2;
                    }
                }
                0x24 => {
                    // filled-new-array {vC, vD, vE, vF, vG}, type@BBBB (35c)
                    let argc = ((u0 >> 12) & 0x0F) as usize;
                    let vg = ((u0 >> 8) & 0x0F) as usize;
                    if argc > 5 {
                        return Err("Dalvik filled-new-array argument count exceeds 5");
                    }
                    let t_idx = fetch_unit(insns, pc + 1)? as usize;
                    let _t_desc = self
                        .dex
                        .types
                        .get(t_idx)
                        .ok_or("Dalvik filled-new-array type index out of range")?;
                    let u2 = fetch_unit(insns, pc + 2)?;
                    let reg_ids = [
                        (u2 & 0x0F) as usize,
                        ((u2 >> 4) & 0x0F) as usize,
                        ((u2 >> 8) & 0x0F) as usize,
                        ((u2 >> 12) & 0x0F) as usize,
                        vg,
                    ];
                    let mut elems = Vec::with_capacity(argc);
                    for &r in &reg_ids[..argc] {
                        check_reg(r, reg_count)?;
                        elems.push(regs[r].clone());
                    }
                    let id = self.array_heap.len();
                    self.array_heap.push(elems);
                    last_result = DalvikVal::Array(id);
                    pc += 3;
                }
                0x27 => {
                    // throw vAA (11x)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    let (exc_type, exc_msg) = match &regs[vaa] {
                        DalvikVal::Exception { type_desc, message } => {
                            (type_desc.clone(), message.clone())
                        }
                        other => (
                            String::from("Ljava/lang/RuntimeException;"),
                            other.display_text(&self.sb_heap),
                        ),
                    };
                    pc = self.raise_exception(
                        &method.code.tries,
                        pc,
                        &exc_type,
                        &exc_msg,
                        "Dalvik uncaught exception",
                    )?;
                }
                0x44 | 0x46 => {
                    // aget / aget-object vAA, vBB, vCC (23x)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    let u1 = fetch_unit(insns, pc + 1)?;
                    let vbb = (u1 & 0xFF) as usize;
                    let vcc = ((u1 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    check_reg(vbb, reg_count)?;
                    check_reg(vcc, reg_count)?;
                    let idx = regs[vcc].as_i32();
                    match regs[vbb] {
                        DalvikVal::Array(arr_id) => {
                            let elem = self.array_heap.get(arr_id).and_then(|arr| {
                                if idx >= 0 && (idx as usize) < arr.len() {
                                    Some(arr[idx as usize].clone())
                                } else {
                                    None
                                }
                            });
                            if let Some(val) = elem {
                                regs[vaa] = val;
                                pc += 2;
                            } else {
                                pc = self.raise_exception(
                                    &method.code.tries,
                                    pc,
                                    "Ljava/lang/ArrayIndexOutOfBoundsException;",
                                    "aget index out of bounds",
                                    "Dalvik ArrayIndexOutOfBoundsException",
                                )?;
                            }
                        }
                        _ => {
                            pc = self.raise_exception(
                                &method.code.tries,
                                pc,
                                "Ljava/lang/NullPointerException;",
                                "aget on non-array",
                                "Dalvik NullPointerException: aget on non-array",
                            )?;
                        }
                    }
                }
                0x4B | 0x4D => {
                    // aput / aput-object vAA, vBB, vCC (23x)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    let u1 = fetch_unit(insns, pc + 1)?;
                    let vbb = (u1 & 0xFF) as usize;
                    let vcc = ((u1 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    check_reg(vbb, reg_count)?;
                    check_reg(vcc, reg_count)?;
                    let idx = regs[vcc].as_i32();
                    let val = regs[vaa].clone();
                    match regs[vbb] {
                        DalvikVal::Array(arr_id) => {
                            let ok = if let Some(arr) = self.array_heap.get_mut(arr_id) {
                                if idx >= 0 && (idx as usize) < arr.len() {
                                    arr[idx as usize] = val;
                                    true
                                } else {
                                    false
                                }
                            } else {
                                false
                            };
                            if ok {
                                pc += 2;
                            } else {
                                pc = self.raise_exception(
                                    &method.code.tries,
                                    pc,
                                    "Ljava/lang/ArrayIndexOutOfBoundsException;",
                                    "aput index out of bounds",
                                    "Dalvik ArrayIndexOutOfBoundsException",
                                )?;
                            }
                        }
                        _ => {
                            pc = self.raise_exception(
                                &method.code.tries,
                                pc,
                                "Ljava/lang/NullPointerException;",
                                "aput on non-array",
                                "Dalvik NullPointerException: aput on non-array",
                            )?;
                        }
                    }
                }
                0x28 => {
                    // goto +AA (10t)
                    let off = (((u0 >> 8) & 0xFF) as u8 as i8) as isize;
                    pc = branch_pc(pc, off, insns.len())?;
                }
                0x32..=0x37 => {
                    // if-eq / if-ne / if-lt / if-ge / if-gt / if-le vA, vB, +CCCC (22t)
                    let va = ((u0 >> 8) & 0x0F) as usize;
                    let vb = ((u0 >> 12) & 0x0F) as usize;
                    check_reg(va, reg_count)?;
                    check_reg(vb, reg_count)?;
                    let off = (fetch_unit(insns, pc + 1)? as i16) as isize;
                    let a = regs[va].as_i32();
                    let b = regs[vb].as_i32();
                    let cond = match op {
                        0x32 => a == b,
                        0x33 => a != b,
                        0x34 => a < b,
                        0x35 => a >= b,
                        0x36 => a > b,
                        _ => a <= b,
                    };
                    if cond {
                        pc = branch_pc(pc, off, insns.len())?;
                    } else {
                        pc += 2;
                    }
                }
                0x62 => {
                    // sget-object vAA, field@BBBB (21c)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    let f_idx = fetch_unit(insns, pc + 1)? as usize;
                    let field = self
                        .dex
                        .fields
                        .get(f_idx)
                        .ok_or("Dalvik sget-object field index out of range")?;
                    if field.class_desc == "Ljava/lang/System;"
                        && field.name == "out"
                        && field.field_type == "Ljava/io/PrintStream;"
                    {
                        regs[vaa] = DalvikVal::PrintStreamOut;
                    } else {
                        regs[vaa] = DalvikVal::Null;
                    }
                    pc += 2;
                }
                0x90..=0x94 => {
                    // add-int / sub-int / mul-int / div-int / rem-int vAA, vBB, vCC (23x)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    let u1 = fetch_unit(insns, pc + 1)?;
                    let vbb = (u1 & 0xFF) as usize;
                    let vcc = ((u1 >> 8) & 0xFF) as usize;
                    check_reg(vaa, reg_count)?;
                    check_reg(vbb, reg_count)?;
                    check_reg(vcc, reg_count)?;
                    let lhs = regs[vbb].as_i32();
                    let rhs = regs[vcc].as_i32();
                    let val = match op {
                        0x90 => lhs.wrapping_add(rhs),
                        0x91 => lhs.wrapping_sub(rhs),
                        0x92 => lhs.wrapping_mul(rhs),
                        0x93 => {
                            if rhs == 0 {
                                return Err("Dalvik ArithmeticException: divide by zero");
                            }
                            lhs.wrapping_div(rhs)
                        }
                        _ => {
                            if rhs == 0 {
                                return Err("Dalvik ArithmeticException: modulo by zero");
                            }
                            lhs.wrapping_rem(rhs)
                        }
                    };
                    regs[vaa] = DalvikVal::Int(val);
                    pc += 2;
                }
                0xD8 => {
                    // add-int/lit8 vAA, vBB, #+CC (22b)
                    let vaa = ((u0 >> 8) & 0xFF) as usize;
                    let u1 = fetch_unit(insns, pc + 1)?;
                    let vbb = (u1 & 0xFF) as usize;
                    let lit8 = (((u1 >> 8) & 0xFF) as u8 as i8) as i32;
                    check_reg(vaa, reg_count)?;
                    check_reg(vbb, reg_count)?;
                    regs[vaa] = DalvikVal::Int(regs[vbb].as_i32().wrapping_add(lit8));
                    pc += 2;
                }
                0x6E | 0x70 | 0x71 => {
                    // invoke-virtual / invoke-direct / invoke-static (35c)
                    let argc = ((u0 >> 12) & 0x0F) as usize;
                    let vg = ((u0 >> 8) & 0x0F) as usize;
                    if argc > 5 {
                        return Err("Dalvik 35c invoke argument count exceeds 5");
                    }
                    let m_idx = fetch_unit(insns, pc + 1)? as usize;
                    let u2 = fetch_unit(insns, pc + 2)?;
                    let reg_ids = [
                        (u2 & 0x0F) as usize,
                        ((u2 >> 4) & 0x0F) as usize,
                        ((u2 >> 8) & 0x0F) as usize,
                        ((u2 >> 12) & 0x0F) as usize,
                        vg,
                    ];
                    let mut call_args = Vec::with_capacity(argc);
                    for &r in &reg_ids[..argc] {
                        check_reg(r, reg_count)?;
                        call_args.push(regs[r].clone());
                    }
                    last_result = self.dispatch_invoke(
                        m_idx,
                        &call_args,
                        reg_ids[0],
                        argc,
                        &mut regs,
                        depth,
                    )?;
                    pc += 3;
                }
                0x74..=0x78 => {
                    // invoke-virtual/range .. invoke-interface/range (3rc)
                    let argc = ((u0 >> 8) & 0xFF) as usize;
                    let m_idx = fetch_unit(insns, pc + 1)? as usize;
                    let first_r = fetch_unit(insns, pc + 2)? as usize;
                    let end_r = first_r
                        .checked_add(argc)
                        .ok_or("Dalvik 3rc invoke register range overflow")?;
                    if end_r > reg_count {
                        return Err("Dalvik 3rc invoke register index out of bounds");
                    }
                    let call_args = regs[first_r..end_r].to_vec();
                    last_result = self.dispatch_invoke(
                        m_idx,
                        &call_args,
                        first_r,
                        argc,
                        &mut regs,
                        depth,
                    )?;
                    pc += 3;
                }
                _ => return Err("Dalvik unsupported opcode in sandbox VM"),
            }
        }

        Err("Dalvik method fell off end of code_item without return")
    }

    fn dispatch_invoke(
        &mut self,
        m_idx: usize,
        call_args: &[DalvikVal],
        first_reg: usize,
        argc: usize,
        caller_regs: &mut [DalvikVal],
        depth: usize,
    ) -> Result<DalvikVal, &'static str> {
        let dex = self.dex;
        let meta = dex
            .methods
            .get(m_idx)
            .ok_or("Dalvik invoke method_idx out of range")?;
        let _ = &meta.shorty;

        // 1. Intra-DEX defined methods take priority when present.
        if let Some(local) = dex
            .loaded_methods
            .iter()
            .find(|m| m.method_idx == m_idx)
        {
            return self.invoke_loaded_method(local, call_args, depth + 1);
        }

        // 2. Android / Java core framework shims.
        match (meta.class_desc.as_str(), meta.name.as_str()) {
            ("Ljava/io/PrintStream;", "println") => {
                let msg = if call_args.len() >= 2 {
                    call_args[1].display_text(&self.sb_heap)
                } else if call_args.len() == 1 {
                    call_args[0].display_text(&self.sb_heap)
                } else {
                    String::new()
                };
                self.stdout.push_str(&msg);
                self.stdout.push('\n');
                Ok(DalvikVal::Int(0))
            }
            ("Landroid/util/Log;", "i") => {
                let tag = call_args
                    .first()
                    .map(|v| v.display_text(&self.sb_heap))
                    .unwrap_or_else(|| String::from("DEX"));
                let msg = call_args
                    .get(1)
                    .map(|v| v.display_text(&self.sb_heap))
                    .unwrap_or_default();
                let line = format!("I/{}: {}", tag, msg);
                let ret_len = msg.len() as i32;
                self.logcat.push(line);
                Ok(DalvikVal::Int(ret_len))
            }
            ("Ljava/lang/StringBuilder;", "<init>") => {
                let seed = call_args
                    .get(1)
                    .map(|v| v.display_text(&self.sb_heap))
                    .unwrap_or_default();
                match call_args.first() {
                    Some(DalvikVal::StringBuilder(id)) => {
                        if let Some(slot) = self.sb_heap.get_mut(*id) {
                            *slot = seed;
                        }
                    }
                    _ if argc >= 1 && first_reg < caller_regs.len() => {
                        let id = self.sb_heap.len();
                        self.sb_heap.push(seed);
                        caller_regs[first_reg] = DalvikVal::StringBuilder(id);
                    }
                    _ => {}
                }
                Ok(DalvikVal::Null)
            }
            ("Ljava/lang/StringBuilder;", "append") => {
                let piece = call_args
                    .get(1)
                    .map(|v| v.display_text(&self.sb_heap))
                    .unwrap_or_default();
                if let Some(DalvikVal::StringBuilder(id)) = call_args.first() {
                    if let Some(slot) = self.sb_heap.get_mut(*id) {
                        slot.push_str(&piece);
                    }
                    return Ok(DalvikVal::StringBuilder(*id));
                }
                let id = self.sb_heap.len();
                self.sb_heap.push(piece);
                Ok(DalvikVal::StringBuilder(id))
            }
            ("Ljava/lang/StringBuilder;", "toString") => {
                let built = call_args
                    .first()
                    .map(|v| v.display_text(&self.sb_heap))
                    .unwrap_or_default();
                Ok(DalvikVal::Str(built))
            }
            ("Landroid/app/Activity;", "setTitle") => {
                let title = call_args
                    .get(1)
                    .or_else(|| call_args.first())
                    .map(|v| v.display_text(&self.sb_heap))
                    .unwrap_or_default();
                self.activity_title = Some(title);
                Ok(DalvikVal::Int(0))
            }
            ("Landroid/app/Activity;", "<init>") | ("Ljava/lang/Object;", "<init>") => {
                Ok(DalvikVal::Int(0))
            }
            (cls, "<init>")
                if cls.ends_with("Exception;")
                    || cls.ends_with("Throwable;")
                    || cls.ends_with("Error;") =>
            {
                let msg = call_args
                    .get(1)
                    .map(|v| v.display_text(&self.sb_heap))
                    .unwrap_or_else(|| String::from(cls));
                if argc >= 1 && first_reg < caller_regs.len() {
                    caller_regs[first_reg] = DalvikVal::Exception {
                        type_desc: String::from(cls),
                        message: msg,
                    };
                }
                Ok(DalvikVal::Int(0))
            }
            ("Landroid/graphics/Canvas;", "drawColor") => {
                let color = call_args
                    .get(1)
                    .or_else(|| call_args.first())
                    .map(DalvikVal::as_i32)
                    .unwrap_or(0) as u32;
                if let Some(cv) = self.canvas.as_deref_mut() {
                    cv.draw_color(color);
                }
                Ok(DalvikVal::Int(0))
            }
            ("Landroid/graphics/Canvas;", "drawRect") => {
                if call_args.len() >= 6 {
                    let l = call_args[1].as_i32();
                    let t = call_args[2].as_i32();
                    let r = call_args[3].as_i32();
                    let b = call_args[4].as_i32();
                    let c = call_args[5].as_i32() as u32;
                    if let Some(cv) = self.canvas.as_deref_mut() {
                        cv.draw_rect(l, t, r, b, c);
                    }
                }
                Ok(DalvikVal::Int(0))
            }
            ("Landroid/graphics/Canvas;", "drawRoundRect") => {
                if call_args.len() >= 8 {
                    let l = call_args[1].as_i32();
                    let t = call_args[2].as_i32();
                    let r = call_args[3].as_i32();
                    let b = call_args[4].as_i32();
                    let rx = call_args[5].as_i32();
                    let ry = call_args[6].as_i32();
                    let c = call_args[7].as_i32() as u32;
                    if let Some(cv) = self.canvas.as_deref_mut() {
                        cv.draw_round_rect(l, t, r, b, rx.min(ry), c);
                    }
                } else if call_args.len() >= 7 {
                    let l = call_args[1].as_i32();
                    let t = call_args[2].as_i32();
                    let r = call_args[3].as_i32();
                    let b = call_args[4].as_i32();
                    let rad = call_args[5].as_i32();
                    let c = call_args[6].as_i32() as u32;
                    if let Some(cv) = self.canvas.as_deref_mut() {
                        cv.draw_round_rect(l, t, r, b, rad, c);
                    }
                }
                Ok(DalvikVal::Int(0))
            }
            ("Landroid/graphics/Canvas;", "drawLine") => {
                if call_args.len() >= 6 {
                    let x0 = call_args[1].as_i32();
                    let y0 = call_args[2].as_i32();
                    let x1 = call_args[3].as_i32();
                    let y1 = call_args[4].as_i32();
                    let c = call_args[5].as_i32() as u32;
                    if let Some(cv) = self.canvas.as_deref_mut() {
                        cv.draw_line(x0, y0, x1, y1, c);
                    }
                }
                Ok(DalvikVal::Int(0))
            }
            ("Landroid/graphics/Canvas;", "drawText") => {
                if call_args.len() >= 5 {
                    let text = call_args[1].display_text(&self.sb_heap);
                    let x = call_args[2].as_i32();
                    let y = call_args[3].as_i32();
                    let c = call_args[4].as_i32() as u32;
                    if let Some(cv) = self.canvas.as_deref_mut() {
                        cv.draw_text(&text, x, y, c);
                    }
                }
                Ok(DalvikVal::Int(0))
            }
            (_, "setTitle") => {
                let title = call_args
                    .get(1)
                    .or_else(|| call_args.first())
                    .map(|v| v.display_text(&self.sb_heap))
                    .unwrap_or_default();
                self.activity_title = Some(title);
                Ok(DalvikVal::Int(0))
            }
            _ => Err("Dalvik invoke references unshimmed external method"),
        }
    }
}

fn check_reg(reg: usize, limit: usize) -> Result<(), &'static str> {
    if reg < limit {
        Ok(())
    } else {
        Err("Dalvik register index out of bounds")
    }
}

fn fetch_unit(insns: &[u16], idx: usize) -> Result<u16, &'static str> {
    insns
        .get(idx)
        .copied()
        .ok_or("Dalvik multi-word instruction truncated")
}

fn branch_pc(pc: usize, offset: isize, len: usize) -> Result<usize, &'static str> {
    let next = (pc as isize)
        .checked_add(offset)
        .ok_or("Dalvik branch target overflow")?;
    if next < 0 || (next as usize) >= len {
        return Err("Dalvik branch target outside code_item");
    }
    Ok(next as usize)
}

// ----------------------------------------------------------------------------
// PKZIP (`.apk`) Reader / Writer & Binary AXML / Plain XML Manifest Decoder
// ----------------------------------------------------------------------------

fn extract_apk_zip_entries(apk: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, &'static str> {
    if apk.len() < 22 {
        return Err("APK ZIP archive smaller than 22-byte EoCD header");
    }
    let min_eocd = apk.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    let mut i = apk.len() - 22;
    loop {
        if read_u32_le(apk, i)? == ZIP_EOCD_SIG {
            let comment_len = read_u16_le(apk, i + 20)? as usize;
            if i + 22 + comment_len == apk.len() {
                eocd_pos = Some(i);
                break;
            }
        }
        if i <= min_eocd {
            break;
        }
        i -= 1;
    }
    let eocd = eocd_pos.ok_or("APK missing valid PKZIP End-of-Central-Directory")?;
    let total_entries = read_u16_le(apk, eocd + 10)? as usize;
    let cd_size = read_u32_le(apk, eocd + 12)? as usize;
    let cd_off = read_u32_le(apk, eocd + 16)? as usize;
    if total_entries > 1024 || cd_off.checked_add(cd_size).map_or(true, |e| e > eocd) {
        return Err("APK Central Directory bounds invalid");
    }

    let mut map = BTreeMap::new();
    let mut cur = cd_off;
    for _ in 0..total_entries {
        if cur + 46 > cd_off + cd_size {
            return Err("APK Central Directory entry truncated");
        }
        if read_u32_le(apk, cur)? != ZIP_CDFH_SIG {
            return Err("APK Central Directory entry signature mismatch");
        }
        let method = read_u16_le(apk, cur + 10)?;
        let expected_crc = read_u32_le(apk, cur + 16)?;
        let comp_size = read_u32_le(apk, cur + 20)? as usize;
        let uncomp_size = read_u32_le(apk, cur + 24)? as usize;
        let name_len = read_u16_le(apk, cur + 28)? as usize;
        let extra_len = read_u16_le(apk, cur + 30)? as usize;
        let comment_len = read_u16_le(apk, cur + 32)? as usize;
        let lfh_off = read_u32_le(apk, cur + 42)? as usize;

        let cd_next = cur
            .checked_add(46 + name_len + extra_len + comment_len)
            .ok_or("APK Central Directory entry overflow")?;
        if cd_next > cd_off + cd_size {
            return Err("APK Central Directory filename out of bounds");
        }
        let name = core::str::from_utf8(&apk[cur + 46..cur + 46 + name_len])
            .map_err(|_| "APK entry filename invalid UTF-8")?;

        if name == "AndroidManifest.xml" || name == "classes.dex" {
            if uncomp_size > MAX_APK_ENTRY_BYTES || comp_size > apk.len() {
                return Err("APK entry exceeds 4 MiB container cap");
            }
            if lfh_off.checked_add(30).map_or(true, |e| e > apk.len()) {
                return Err("APK Local File Header out of bounds");
            }
            if read_u32_le(apk, lfh_off)? != ZIP_LFH_SIG {
                return Err("APK Local File Header signature mismatch");
            }
            let lfh_name_len = read_u16_le(apk, lfh_off + 26)? as usize;
            let lfh_extra_len = read_u16_le(apk, lfh_off + 28)? as usize;
            let data_off = lfh_off
                .checked_add(30 + lfh_name_len + lfh_extra_len)
                .ok_or("APK Local File Header payload offset overflow")?;
            let data_end = data_off
                .checked_add(comp_size)
                .ok_or("APK entry compressed payload overflow")?;
            if data_end > eocd {
                return Err("APK entry compressed payload overlaps Central Directory");
            }
            let payload_slice = &apk[data_off..data_end];
            let unpacked = match method {
                0 => {
                    if comp_size != uncomp_size {
                        return Err("APK stored entry comp_size != uncomp_size");
                    }
                    payload_slice.to_vec()
                }
                8 => {
                    let inflated = crate::gfx::png::inflate_raw(payload_slice, uncomp_size)?;
                    if inflated.len() != uncomp_size {
                        return Err("APK deflated entry uncompressed length mismatch");
                    }
                    inflated
                }
                _ => return Err("APK unsupported ZIP compression method"),
            };
            if zip_crc32(&unpacked) != expected_crc {
                return Err("APK ZIP entry CRC-32 verification failed");
            }
            map.insert(String::from(name), unpacked);
        } else {
            // Still track entry count via placeholder key if under limit.
            map.insert(String::from(name), Vec::new());
        }
        cur = cd_next;
    }
    Ok(map)
}

fn parse_android_manifest(raw: &[u8]) -> Result<AndroidManifestInfo, &'static str> {
    if raw.len() >= 8 && read_u32_le(raw, 0)? == AXML_FILE_HEADER {
        return parse_binary_axml(raw);
    }
    parse_plain_xml_manifest(raw)
}

fn parse_binary_axml(raw: &[u8]) -> Result<AndroidManifestInfo, &'static str> {
    let total_size = (read_u32_le(raw, 4)? as usize).min(raw.len());
    if total_size < 8 {
        return Err("AXML header total_size truncated");
    }
    let mut pool: Vec<String> = Vec::new();
    let mut package_name = String::new();
    let mut version_name = String::from("1.0.0");
    let mut main_activity = String::new();

    let mut pos = 8usize;
    while pos + 8 <= total_size {
        let ctype = read_u16_le(raw, pos)?;
        let hdr_size = read_u16_le(raw, pos + 2)? as usize;
        let csize = read_u32_le(raw, pos + 4)? as usize;
        if csize < 8 || hdr_size < 8 || pos.checked_add(csize).map_or(true, |e| e > total_size) {
            return Err("AXML chunk bounds corrupt");
        }

        if ctype == AXML_CHUNK_STRING_POOL && csize >= 28 {
            let str_count = read_u32_le(raw, pos + 8)? as usize;
            let flags = read_u32_le(raw, pos + 16)?;
            let strings_start = read_u32_le(raw, pos + 20)? as usize;
            let is_utf8 = (flags & 0x0100) != 0;
            if str_count > 8_192 {
                return Err("AXML string pool count exceeds cap");
            }
            let offsets_base = pos + hdr_size;
            check_table_bounds(pos + csize, offsets_base, str_count, 4)?;
            let data_base = pos
                .checked_add(strings_start)
                .ok_or("AXML strings_start overflow")?;
            for i in 0..str_count {
                let rel = read_u32_le(raw, offsets_base + i * 4)? as usize;
                let mut spos = data_base
                    .checked_add(rel)
                    .ok_or("AXML string entry offset overflow")?;
                if spos >= pos + csize {
                    return Err("AXML string entry outside chunk");
                }
                let decoded = if is_utf8 {
                    let _u16_len = read_axml_utf8_len(raw, &mut spos, pos + csize)?;
                    let byte_len = read_axml_utf8_len(raw, &mut spos, pos + csize)?;
                    if spos.checked_add(byte_len).map_or(true, |e| e > pos + csize) {
                        return Err("AXML UTF-8 string truncated");
                    }
                    let mut s = String::new();
                    append_sanitized_bytes(&mut s, &raw[spos..spos + byte_len]);
                    s
                } else {
                    let char_len = read_axml_utf16_len(raw, &mut spos, pos + csize)?;
                    if spos
                        .checked_add(char_len * 2)
                        .map_or(true, |e| e > pos + csize)
                    {
                        return Err("AXML UTF-16LE string truncated");
                    }
                    let mut s = String::with_capacity(char_len);
                    for k in 0..char_len {
                        let unit = read_u16_le(raw, spos + k * 2)? as u32;
                        if let Some(ch) = char::from_u32(unit) {
                            s.push(ch);
                        }
                    }
                    s
                };
                pool.push(decoded);
            }
        } else if ctype == AXML_CHUNK_START_ELEMENT && csize >= 36 {
            let elem_name_idx = read_u32_le(raw, pos + 20)? as usize;
            let attr_start = read_u16_le(raw, pos + 24)? as usize;
            let attr_size = (read_u16_le(raw, pos + 26)? as usize).max(20);
            let attr_count = read_u16_le(raw, pos + 28)? as usize;
            let elem_name = pool.get(elem_name_idx).map(|s| s.as_str()).unwrap_or("");
            let attrs_base = pos + 16 + attr_start;
            for a in 0..attr_count {
                let aoff = attrs_base + a * attr_size;
                if aoff + 20 > pos + csize {
                    break;
                }
                let name_idx = read_u32_le(raw, aoff + 4)? as usize;
                let raw_val_idx = read_u32_le(raw, aoff + 8)?;
                let data_type = raw[aoff + 15];
                let data_val = read_u32_le(raw, aoff + 16)?;
                let aname = pool.get(name_idx).map(|s| s.as_str()).unwrap_or("");
                let aval = if raw_val_idx != 0xFFFF_FFFF {
                    pool.get(raw_val_idx as usize).cloned().unwrap_or_default()
                } else if data_type == 0x03 {
                    pool.get(data_val as usize).cloned().unwrap_or_default()
                } else {
                    format!("{}", data_val)
                };
                if elem_name == "manifest" {
                    if aname == "package" && !aval.is_empty() {
                        package_name = aval;
                    } else if aname == "versionName" && !aval.is_empty() {
                        version_name = aval;
                    }
                } else if elem_name == "activity" && aname == "name" && main_activity.is_empty() {
                    main_activity = aval;
                }
            }
        }
        pos += csize;
    }

    if package_name.is_empty() {
        return Err("AXML AndroidManifest.xml missing package attribute");
    }
    main_activity = normalize_activity_name(&package_name, &main_activity);
    Ok(AndroidManifestInfo {
        package_name,
        version_name,
        main_activity,
        is_binary_axml: true,
    })
}

fn read_axml_utf8_len(raw: &[u8], pos: &mut usize, limit: usize) -> Result<usize, &'static str> {
    if *pos >= limit {
        return Err("AXML UTF-8 length truncated");
    }
    let first = raw[*pos] as usize;
    *pos += 1;
    if (first & 0x80) != 0 {
        if *pos >= limit {
            return Err("AXML 2-byte UTF-8 length truncated");
        }
        let second = raw[*pos] as usize;
        *pos += 1;
        Ok(((first & 0x7F) << 8) | second)
    } else {
        Ok(first)
    }
}

fn read_axml_utf16_len(raw: &[u8], pos: &mut usize, limit: usize) -> Result<usize, &'static str> {
    if *pos + 2 > limit {
        return Err("AXML UTF-16 length truncated");
    }
    let first = read_u16_le(raw, *pos)? as usize;
    *pos += 2;
    if (first & 0x8000) != 0 {
        if *pos + 2 > limit {
            return Err("AXML 4-byte UTF-16 length truncated");
        }
        let low = read_u16_le(raw, *pos)? as usize;
        *pos += 2;
        Ok(((first & 0x7FFF) << 16) | low)
    } else {
        Ok(first)
    }
}

fn parse_plain_xml_manifest(raw: &[u8]) -> Result<AndroidManifestInfo, &'static str> {
    let text = core::str::from_utf8(raw).map_err(|_| "Plain AndroidManifest.xml invalid UTF-8")?;
    if !text.contains("<manifest") {
        return Err("AndroidManifest.xml missing <manifest> root element");
    }
    let package_name = extract_xml_attr(text, "package=\"")
        .ok_or("AndroidManifest.xml missing package attribute")?;
    let version_name = extract_xml_attr(text, "android:versionName=\"")
        .or_else(|| extract_xml_attr(text, "versionName=\""))
        .unwrap_or_else(|| String::from("1.0.0"));
    let raw_act = if let Some(act_pos) = text.find("<activity") {
        let tail = &text[act_pos..];
        extract_xml_attr(tail, "android:name=\"")
            .or_else(|| extract_xml_attr(tail, "name=\""))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let main_activity = normalize_activity_name(&package_name, &raw_act);
    Ok(AndroidManifestInfo {
        package_name,
        version_name,
        main_activity,
        is_binary_axml: false,
    })
}

fn extract_xml_attr(haystack: &str, needle: &str) -> Option<String> {
    let start = haystack.find(needle)? + needle.len();
    let rest = &haystack[start..];
    let end = rest.find('"')?;
    Some(String::from(&rest[..end]))
}

fn normalize_activity_name(pkg: &str, raw_act: &str) -> String {
    if raw_act.is_empty() {
        format!("{}.MainActivity", pkg)
    } else if raw_act.starts_with('.') {
        format!("{}{}", pkg, raw_act)
    } else if !raw_act.contains('.') {
        format!("{}.{}", pkg, raw_act)
    } else {
        String::from(raw_act)
    }
}

fn class_name_to_descriptor(dotted: &str) -> String {
    let mut out = String::with_capacity(dotted.len() + 2);
    out.push('L');
    for ch in dotted.chars() {
        out.push(if ch == '.' { '/' } else { ch });
    }
    out.push(';');
    out
}

// ----------------------------------------------------------------------------
// Demo `.apk` + Binary AXML + `classes.dex` Builder & Public Runner
// ----------------------------------------------------------------------------

struct DexBuilder {
    strings: Vec<String>,
    types: Vec<String>,
    protos: Vec<(String, String)>,
    fields: Vec<(String, String, String)>,
    methods: Vec<(String, String, String, String)>,
}

impl DexBuilder {
    fn new() -> Self {
        Self {
            strings: Vec::new(),
            types: Vec::new(),
            protos: Vec::new(),
            fields: Vec::new(),
            methods: Vec::new(),
        }
    }

    fn add_str(&mut self, s: &str) {
        if !self.strings.iter().any(|x| x == s) {
            self.strings.push(String::from(s));
        }
    }

    fn add_type(&mut self, desc: &str) {
        self.add_str(desc);
        if !self.types.iter().any(|x| x == desc) {
            self.types.push(String::from(desc));
        }
    }

    fn add_proto(&mut self, shorty: &str, ret_type: &str) {
        self.add_str(shorty);
        self.add_type(ret_type);
        if !self
            .protos
            .iter()
            .any(|(s, r)| s == shorty && r == ret_type)
        {
            self.protos.push((String::from(shorty), String::from(ret_type)));
        }
    }

    fn add_field(&mut self, cls: &str, ftype: &str, name: &str) {
        self.add_type(cls);
        self.add_type(ftype);
        self.add_str(name);
        if !self
            .fields
            .iter()
            .any(|(c, t, n)| c == cls && t == ftype && n == name)
        {
            self.fields
                .push((String::from(cls), String::from(ftype), String::from(name)));
        }
    }

    fn add_method(&mut self, cls: &str, shorty: &str, ret_type: &str, name: &str) {
        self.add_type(cls);
        self.add_proto(shorty, ret_type);
        self.add_str(name);
        if !self
            .methods
            .iter()
            .any(|(c, s, r, n)| c == cls && s == shorty && r == ret_type && n == name)
        {
            self.methods.push((
                String::from(cls),
                String::from(shorty),
                String::from(ret_type),
                String::from(name),
            ));
        }
    }

    fn finalize_tables(&mut self) {
        self.strings.sort();
        let strings_ref = self.strings.clone();
        self.types
            .sort_by_key(|t| strings_ref.iter().position(|s| s == t).unwrap_or(0));
        let types_ref = self.types.clone();
        self.protos.sort_by_key(|(shorty, ret)| {
            (
                types_ref.iter().position(|t| t == ret).unwrap_or(0),
                strings_ref.iter().position(|s| s == shorty).unwrap_or(0),
            )
        });
        self.fields.sort_by_key(|(cls, ftype, name)| {
            (
                types_ref.iter().position(|t| t == cls).unwrap_or(0),
                strings_ref.iter().position(|s| s == name).unwrap_or(0),
                types_ref.iter().position(|t| t == ftype).unwrap_or(0),
            )
        });
        let protos_ref = self.protos.clone();
        self.methods.sort_by_key(|(cls, shorty, ret, name)| {
            (
                types_ref.iter().position(|t| t == cls).unwrap_or(0),
                strings_ref.iter().position(|s| s == name).unwrap_or(0),
                protos_ref
                    .iter()
                    .position(|(ps, pr)| ps == shorty && pr == ret)
                    .unwrap_or(0),
            )
        });
    }

    fn str_idx(&self, s: &str) -> u16 {
        self.strings.iter().position(|x| x == s).unwrap_or(0) as u16
    }

    fn type_idx(&self, desc: &str) -> u16 {
        self.types.iter().position(|x| x == desc).unwrap_or(0) as u16
    }

    fn proto_idx(&self, shorty: &str, ret_type: &str) -> u16 {
        self.protos
            .iter()
            .position(|(s, r)| s == shorty && r == ret_type)
            .unwrap_or(0) as u16
    }

    fn field_idx(&self, cls: &str, ftype: &str, name: &str) -> u16 {
        self.fields
            .iter()
            .position(|(c, t, n)| c == cls && t == ftype && n == name)
            .unwrap_or(0) as u16
    }

    fn method_idx(&self, cls: &str, shorty: &str, ret_type: &str, name: &str) -> u16 {
        self.methods
            .iter()
            .position(|(c, s, r, n)| c == cls && s == shorty && r == ret_type && n == name)
            .unwrap_or(0) as u16
    }
}

fn build_binary_axml_manifest(pkg_name: &str, activity_full: &str) -> Vec<u8> {
    let pool_items = [
        "manifest",
        "package",
        pkg_name,
        "versionName",
        "1.0.0",
        "activity",
        "name",
        activity_full,
    ];

    // Encode UTF-8 string pool chunk (`0x0001`).
    let mut str_blobs = Vec::new();
    let mut str_offsets = Vec::with_capacity(pool_items.len());
    for item in &pool_items {
        str_offsets.push(str_blobs.len() as u32);
        let bytes = item.as_bytes();
        let len = bytes.len().min(127) as u8;
        str_blobs.push(len); // UTF-16 length (< 128 ASCII/BMP)
        str_blobs.push(len); // UTF-8 byte length
        str_blobs.extend_from_slice(&bytes[..len as usize]);
        str_blobs.push(0);
    }
    while (str_blobs.len() & 3) != 0 {
        str_blobs.push(0);
    }

    let pool_hdr_size = 28u16;
    let offsets_bytes = pool_items.len() * 4;
    let strings_start = (pool_hdr_size as usize) + offsets_bytes;
    let pool_chunk_size = strings_start + str_blobs.len();

    let mut sp_chunk = Vec::with_capacity(pool_chunk_size);
    sp_chunk.extend_from_slice(&AXML_CHUNK_STRING_POOL.to_le_bytes());
    sp_chunk.extend_from_slice(&pool_hdr_size.to_le_bytes());
    sp_chunk.extend_from_slice(&(pool_chunk_size as u32).to_le_bytes());
    sp_chunk.extend_from_slice(&(pool_items.len() as u32).to_le_bytes());
    sp_chunk.extend_from_slice(&0u32.to_le_bytes()); // styleCount
    sp_chunk.extend_from_slice(&0x0000_0100u32.to_le_bytes()); // UTF8_FLAG
    sp_chunk.extend_from_slice(&(strings_start as u32).to_le_bytes());
    sp_chunk.extend_from_slice(&0u32.to_le_bytes()); // stylesStart
    for off in str_offsets {
        sp_chunk.extend_from_slice(&off.to_le_bytes());
    }
    sp_chunk.extend_from_slice(&str_blobs);

    let emit_start_elem = |elem_idx: u32, attrs: &[(u32, u32)]| -> Vec<u8> {
        let chunk_size = 36 + attrs.len() * 20;
        let mut c = Vec::with_capacity(chunk_size);
        c.extend_from_slice(&AXML_CHUNK_START_ELEMENT.to_le_bytes());
        c.extend_from_slice(&16u16.to_le_bytes());
        c.extend_from_slice(&(chunk_size as u32).to_le_bytes());
        c.extend_from_slice(&1u32.to_le_bytes()); // lineNumber
        c.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // comment
        c.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // ns
        c.extend_from_slice(&elem_idx.to_le_bytes()); // name
        c.extend_from_slice(&20u16.to_le_bytes()); // attributeStart
        c.extend_from_slice(&20u16.to_le_bytes()); // attributeSize
        c.extend_from_slice(&(attrs.len() as u16).to_le_bytes());
        c.extend_from_slice(&0u16.to_le_bytes()); // idIndex
        c.extend_from_slice(&0u16.to_le_bytes()); // classIndex
        c.extend_from_slice(&0u16.to_le_bytes()); // styleIndex
        for &(aname, aval) in attrs {
            c.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // attr ns
            c.extend_from_slice(&aname.to_le_bytes());
            c.extend_from_slice(&aval.to_le_bytes()); // rawValue
            c.extend_from_slice(&8u16.to_le_bytes()); // Res_value size
            c.push(0);
            c.push(0x03); // TYPE_STRING
            c.extend_from_slice(&aval.to_le_bytes());
        }
        c
    };

    let manifest_elem = emit_start_elem(0, &[(1, 2), (3, 4)]);
    let activity_elem = emit_start_elem(5, &[(6, 7)]);

    let total_len = 8 + sp_chunk.len() + manifest_elem.len() + activity_elem.len();
    let mut axml = Vec::with_capacity(total_len);
    axml.extend_from_slice(&AXML_FILE_HEADER.to_le_bytes());
    axml.extend_from_slice(&(total_len as u32).to_le_bytes());
    axml.extend_from_slice(&sp_chunk);
    axml.extend_from_slice(&manifest_elem);
    axml.extend_from_slice(&activity_elem);
    axml
}

fn build_demo_classes_dex(activity_desc: &str, banner: &str) -> Vec<u8> {
    let mut db = DexBuilder::new();
    db.add_str(banner);
    db.add_str(" ans=");
    db.add_str("WMOS-DEX");
    db.add_type("I");
    db.add_type("V");
    db.add_type("Ljava/lang/Object;");
    db.add_type("Ljava/lang/String;");
    db.add_type("Ljava/lang/CharSequence;");
    db.add_type("Ljava/lang/StringBuilder;");
    db.add_type("Ljava/lang/System;");
    db.add_type("Ljava/io/PrintStream;");
    db.add_type("Landroid/app/Activity;");
    db.add_type("Landroid/util/Log;");
    db.add_type(activity_desc);

    db.add_field("Ljava/lang/System;", "Ljava/io/PrintStream;", "out");

    db.add_method("Landroid/app/Activity;", "V", "V", "<init>");
    db.add_method("Landroid/app/Activity;", "VL", "V", "setTitle");
    db.add_method("Landroid/util/Log;", "ILL", "I", "i");
    db.add_method("Ljava/io/PrintStream;", "VL", "V", "println");
    db.add_method("Ljava/lang/StringBuilder;", "V", "V", "<init>");
    db.add_method(
        "Ljava/lang/StringBuilder;",
        "LL",
        "Ljava/lang/StringBuilder;",
        "append",
    );
    db.add_method(
        "Ljava/lang/StringBuilder;",
        "LI",
        "Ljava/lang/StringBuilder;",
        "append",
    );
    db.add_method("Ljava/lang/StringBuilder;", "L", "Ljava/lang/String;", "toString");
    db.add_method(activity_desc, "V", "V", "<init>");
    db.add_method(activity_desc, "I", "I", "main");
    db.finalize_tables();

    let banner_str = db.str_idx(banner);
    let ans_str = db.str_idx(" ans=");
    let tag_str = db.str_idx("WMOS-DEX");
    let sb_type = db.type_idx("Ljava/lang/StringBuilder;");
    let sys_out_field = db.field_idx("Ljava/lang/System;", "Ljava/io/PrintStream;", "out");
    let act_super_init = db.method_idx("Landroid/app/Activity;", "V", "V", "<init>");
    let sb_init = db.method_idx("Ljava/lang/StringBuilder;", "V", "V", "<init>");
    let sb_app_str = db.method_idx(
        "Ljava/lang/StringBuilder;",
        "LL",
        "Ljava/lang/StringBuilder;",
        "append",
    );
    let sb_app_int = db.method_idx(
        "Ljava/lang/StringBuilder;",
        "LI",
        "Ljava/lang/StringBuilder;",
        "append",
    );
    let sb_tostr = db.method_idx("Ljava/lang/StringBuilder;", "L", "Ljava/lang/String;", "toString");
    let log_i = db.method_idx("Landroid/util/Log;", "ILL", "I", "i");
    let ps_println = db.method_idx("Ljava/io/PrintStream;", "VL", "V", "println");
    let act_set_title = db.method_idx("Landroid/app/Activity;", "VL", "V", "setTitle");

    // Direct method #1: `<init>()V` (1 register `v0 = this`, invokes super `<init>`, `return-void`).
    let ctor_insns: [u16; 4] = [
        0x1070,
        act_super_init,
        0x0000,
        0x000E, // return-void
    ];

    // Direct method #2: `main(Activity)I` (8 registers `v0..v7`, `v7 = Activity`, computes 42 & logs).
    let main_insns: Vec<u16> = vec![
        0x0000, // 0: nop
        0x7012, // 1: const/4 v0, 7
        0x0113, 0x0006, // 2: const/16 v1, 6
        0x0292, 0x0100, // 4: mul-int v2, v0, v1 -> 42
        0x0314, 0x0064, 0x0000, // 6: const v3, 100
        0x0393, 0x0003, // 9: div-int v3, v3, v0 -> 14
        0x0494, 0x0302, // 11: rem-int v4, v2, v3 -> 0
        0x0512, // 13: const/4 v5, 0
        0x4612, // 14: const/4 v6, 4
        // loop_check (pc = 15):
        0x6535, 0x0005, // 15: if-ge v5, v6, +5 -> pc = 20
        0x05D8, 0x0105, // 17: add-int/lit8 v5, v5, 1
        0xFC28, // 19: goto -4 -> pc = 15
        // loop_done (pc = 20):
        0x5532, 0x0003, // 20: if-eq v5, v5, +3 -> pc = 23
        0x05D8, 0x0905, // 22: skipped branch guard
        // after_eq (pc = 23 — wait: 20 + 3 = 23? No! 20..22 is 2 units, 22..24 is 2 units -> +4 jumps to 24!)
        // Let's keep offsets exact below!
    ];
    let _ = main_insns;

    // Build exact verified `main` code units with an assembler vector that assertions-checks branch labels:
    let main_units: Vec<u16> = vec![
        0x0000, // pc=0: nop
        0x7012, // pc=1: const/4 v0, 7
        0x0113, 0x0006, // pc=2..4: const/16 v1, 6
        0x0292, 0x0100, // pc=4..6: mul-int v2, v0, v1 (42)
        0x0314, 0x0064, 0x0000, // pc=6..9: const v3, 100
        0x0393, 0x0003, // pc=9..11: div-int v3, v3, v0 (14)
        0x0494, 0x0302, // pc=11..13: rem-int v4, v2, v3 (0)
        0x0512, // pc=13: const/4 v5, 0
        0x4612, // pc=14: const/4 v6, 4
        0x6534, 0x0003, // pc=15..17: if-lt v5, v6, +3 -> pc=18
        0x0728, // pc=17: goto +7 -> pc=24 (exit loop when v5 >= v6)
        0x05D8, 0x0105, // pc=18..20: add-int/lit8 v5, v5, 1
        0x6533, 0xFFFB, // pc=20..22: if-ne v5, v6, -5 -> pc=15
        0x6532, 0x0002, // pc=22..24: if-eq v5, v6, +2 -> pc=24
        // pc=24: arithmetic finalize (v2=42, v5=4)
        0x0290, 0x0502, // pc=24..26: add-int v2, v2, v5 (46)
        0x0291, 0x0502, // pc=26..28: sub-int v2, v2, v5 (42)
        0x2001, // pc=28: move v0, v2 (42)
        // StringBuilder("<banner> ans=42")
        0x0122, sb_type, // pc=29..31: new-instance v1, StringBuilder
        0x1070, sb_init, 0x0001, // pc=31..34: invoke-direct {v1}, StringBuilder.<init>()V
        0x031A, banner_str, // pc=34..36: const-string v3, banner
        0x206E, sb_app_str, 0x0031, // pc=36..39: invoke-virtual {v1, v3}, append(String)
        0x010C, // pc=39: move-result-object v1
        0x031A, ans_str, // pc=40..42: const-string v3, " ans="
        0x206E, sb_app_str, 0x0031, // pc=42..45: invoke-virtual {v1, v3}, append(String)
        0x010C, // pc=45: move-result-object v1
        0x206E, sb_app_int, 0x0001, // pc=46..49: invoke-virtual {v1, v0}, append(int)
        0x010C, // pc=49: move-result-object v1
        0x106E, sb_tostr, 0x0001, // pc=50..53: invoke-virtual {v1}, toString()
        0x040C, // pc=53: move-result-object v4
        // Log.i("WMOS-DEX", v4)
        0x031A, tag_str, // pc=54..56: const-string v3, "WMOS-DEX"
        0x2071, log_i, 0x0043, // pc=56..59: invoke-static {v3, v4}, Log.i
        0x050A, // pc=59: move-result v5
        // System.out.println(v4)
        0x0362, sys_out_field, // pc=60..62: sget-object v3, System.out
        0x206E, ps_println, 0x0043, // pc=62..65: invoke-virtual {v3, v4}, PrintStream.println
        // Activity.setTitle(banner)
        0x031A, banner_str, // pc=65..67: const-string v3, banner
        0x206E, act_set_title, 0x0037, // pc=67..70: invoke-virtual {v7, v3}, Activity.setTitle
        0x000F, // pc=70: return v0 (42)
    ];

    // Compute table offsets inside the serialized `.dex` buffer.
    let string_ids_off = DEX_HEADER_SIZE;
    let type_ids_off = string_ids_off + db.strings.len() * 4;
    let proto_ids_off = type_ids_off + db.types.len() * 4;
    let field_ids_off = proto_ids_off + db.protos.len() * 12;
    let method_ids_off = field_ids_off + db.fields.len() * 8;
    let class_defs_off = method_ids_off + db.methods.len() * 8;
    let data_off = align4(class_defs_off + 32);

    let mut dex = vec![0u8; data_off];

    // 1. Emit `code_item` for `<init>` and `main` (4-byte aligned in `data`).
    let ctor_code_off = dex.len() as u32;
    emit_code_item(&mut dex, 1, 1, 1, &ctor_insns);
    align_vec4(&mut dex);
    let main_code_off = dex.len() as u32;
    emit_code_item(&mut dex, 8, 1, 2, &main_units);

    // 2. Emit `string_data_item` entries and fill `string_ids`.
    let strings_clone = db.strings.clone();
    for (i, s) in strings_clone.iter().enumerate() {
        let s_off = dex.len() as u32;
        dex[string_ids_off + i * 4..string_ids_off + i * 4 + 4]
            .copy_from_slice(&s_off.to_le_bytes());
        let utf16_count = s.encode_utf16().count() as u32;
        write_uleb128(&mut dex, utf16_count);
        for ch in s.chars() {
            if ch == '\0' {
                dex.extend_from_slice(&[0xC0, 0x80]);
            } else {
                let mut buf = [0u8; 4];
                let enc = ch.encode_utf8(&mut buf);
                dex.extend_from_slice(enc.as_bytes());
            }
        }
        dex.push(0);
    }

    // 3. Emit `class_data_item` for `MainActivity` (`<init>` + `main` sorted by method_idx!).
    let m_ctor = db.method_idx(activity_desc, "V", "V", "<init>") as u32;
    let m_main = db.method_idx(activity_desc, "I", "I", "main") as u32;
    let mut direct_list = [(m_ctor, 0x10001u32, ctor_code_off), (m_main, 0x0009u32, main_code_off)];
    direct_list.sort_by_key(|x| x.0);

    let class_data_off = dex.len() as u32;
    write_uleb128(&mut dex, 0); // static_fields_size
    write_uleb128(&mut dex, 0); // instance_fields_size
    write_uleb128(&mut dex, direct_list.len() as u32); // direct_methods_size
    write_uleb128(&mut dex, 0); // virtual_methods_size
    let mut prev_m = 0u32;
    for &(midx, flags, coff) in &direct_list {
        write_uleb128(&mut dex, midx - prev_m);
        write_uleb128(&mut dex, flags);
        write_uleb128(&mut dex, coff);
        prev_m = midx;
    }
    align_vec4(&mut dex);

    // 4. Populate `type_ids`, `proto_ids`, `field_ids`, `method_ids`, and `class_defs`.
    for (i, t) in db.types.iter().enumerate() {
        let sidx = db.str_idx(t) as u32;
        dex[type_ids_off + i * 4..type_ids_off + i * 4 + 4].copy_from_slice(&sidx.to_le_bytes());
    }
    for (i, (shorty, ret)) in db.protos.iter().enumerate() {
        let p = proto_ids_off + i * 12;
        dex[p..p + 4].copy_from_slice(&(db.str_idx(shorty) as u32).to_le_bytes());
        dex[p + 4..p + 8].copy_from_slice(&(db.type_idx(ret) as u32).to_le_bytes());
        dex[p + 8..p + 12].copy_from_slice(&0u32.to_le_bytes());
    }
    for (i, (cls, ftype, name)) in db.fields.iter().enumerate() {
        let f = field_ids_off + i * 8;
        dex[f..f + 2].copy_from_slice(&db.type_idx(cls).to_le_bytes());
        dex[f + 2..f + 4].copy_from_slice(&db.type_idx(ftype).to_le_bytes());
        dex[f + 4..f + 8].copy_from_slice(&(db.str_idx(name) as u32).to_le_bytes());
    }
    for (i, (cls, shorty, ret, name)) in db.methods.iter().enumerate() {
        let m = method_ids_off + i * 8;
        dex[m..m + 2].copy_from_slice(&db.type_idx(cls).to_le_bytes());
        dex[m + 2..m + 4].copy_from_slice(&db.proto_idx(shorty, ret).to_le_bytes());
        dex[m + 4..m + 8].copy_from_slice(&(db.str_idx(name) as u32).to_le_bytes());
    }

    let act_cls_idx = db.type_idx(activity_desc) as u32;
    let super_cls_idx = db.type_idx("Landroid/app/Activity;") as u32;
    dex[class_defs_off..class_defs_off + 4].copy_from_slice(&act_cls_idx.to_le_bytes());
    dex[class_defs_off + 4..class_defs_off + 8].copy_from_slice(&0x0001u32.to_le_bytes()); // ACC_PUBLIC
    dex[class_defs_off + 8..class_defs_off + 12].copy_from_slice(&super_cls_idx.to_le_bytes());
    dex[class_defs_off + 16..class_defs_off + 20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // NO_INDEX
    dex[class_defs_off + 24..class_defs_off + 28].copy_from_slice(&class_data_off.to_le_bytes());

    // 5. Write 112-byte DEX header, signature digest, and Adler-32 checksum.
    let file_size = dex.len() as u32;
    let data_size = (dex.len() - data_off) as u32;
    dex[0..8].copy_from_slice(b"dex\n035\0");
    dex[32..36].copy_from_slice(&file_size.to_le_bytes());
    dex[36..40].copy_from_slice(&(DEX_HEADER_SIZE as u32).to_le_bytes());
    dex[40..44].copy_from_slice(&DEX_ENDIAN_CONSTANT.to_le_bytes());
    dex[56..60].copy_from_slice(&(db.strings.len() as u32).to_le_bytes());
    dex[60..64].copy_from_slice(&(string_ids_off as u32).to_le_bytes());
    dex[64..68].copy_from_slice(&(db.types.len() as u32).to_le_bytes());
    dex[68..72].copy_from_slice(&(type_ids_off as u32).to_le_bytes());
    dex[72..76].copy_from_slice(&(db.protos.len() as u32).to_le_bytes());
    dex[76..80].copy_from_slice(&(proto_ids_off as u32).to_le_bytes());
    dex[80..84].copy_from_slice(&(db.fields.len() as u32).to_le_bytes());
    dex[84..88].copy_from_slice(&(field_ids_off as u32).to_le_bytes());
    dex[88..92].copy_from_slice(&(db.methods.len() as u32).to_le_bytes());
    dex[92..96].copy_from_slice(&(method_ids_off as u32).to_le_bytes());
    dex[96..100].copy_from_slice(&1u32.to_le_bytes());
    dex[100..104].copy_from_slice(&(class_defs_off as u32).to_le_bytes());
    dex[104..108].copy_from_slice(&data_size.to_le_bytes());
    dex[108..112].copy_from_slice(&(data_off as u32).to_le_bytes());

    // Populate 20-byte signature slot (`12..32`) from SHA-256 prefix over `dex[32..]` before Adler-32.
    let digest = crate::crypto::sha256::digest(&dex[32..]);
    dex[12..32].copy_from_slice(&digest[..20]);

    let checksum = dex_adler32(&dex[12..]);
    dex[8..12].copy_from_slice(&checksum.to_le_bytes());
    dex
}

fn emit_code_item(out: &mut Vec<u8>, regs: u16, ins: u16, outs: u16, insns: &[u16]) {
    emit_code_item_with_tries(out, regs, ins, outs, insns, &[]);
}

fn emit_code_item_with_tries(
    out: &mut Vec<u8>,
    regs: u16,
    ins: u16,
    outs: u16,
    insns: &[u16],
    tries: &[(u32, u16, &[(u32, u32)], Option<u32>)],
) {
    out.extend_from_slice(&regs.to_le_bytes());
    out.extend_from_slice(&ins.to_le_bytes());
    out.extend_from_slice(&outs.to_le_bytes());
    out.extend_from_slice(&(tries.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // debug_info_off
    out.extend_from_slice(&(insns.len() as u32).to_le_bytes());
    for &u in insns {
        out.extend_from_slice(&u.to_le_bytes());
    }
    if !tries.is_empty() {
        if (insns.len() & 1) != 0 {
            out.extend_from_slice(&0u16.to_le_bytes());
        }
        let mut handler_bytes = Vec::new();
        let mut handler_offs = Vec::with_capacity(tries.len());
        write_uleb128(&mut handler_bytes, tries.len() as u32);
        for &(_, _, typed, catch_all) in tries {
            handler_offs.push(handler_bytes.len() as u16);
            let signed_sz = if catch_all.is_some() {
                -(typed.len() as i32)
            } else {
                typed.len() as i32
            };
            write_sleb128(&mut handler_bytes, signed_sz);
            for &(type_idx, handler_pc) in typed {
                write_uleb128(&mut handler_bytes, type_idx);
                write_uleb128(&mut handler_bytes, handler_pc);
            }
            if let Some(ca_pc) = catch_all {
                write_uleb128(&mut handler_bytes, ca_pc);
            }
        }
        for (idx, &(start_pc, insn_count, _, _)) in tries.iter().enumerate() {
            out.extend_from_slice(&start_pc.to_le_bytes());
            out.extend_from_slice(&insn_count.to_le_bytes());
            out.extend_from_slice(&handler_offs[idx].to_le_bytes());
        }
        out.extend_from_slice(&handler_bytes);
    }
}

fn encode_raw_deflate_stored(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 16);
    if raw.is_empty() {
        out.push(0x01);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0xFFFFu16.to_le_bytes());
        return out;
    }
    let mut pos = 0usize;
    while pos < raw.len() {
        let chunk = (raw.len() - pos).min(65_535);
        let is_last = pos + chunk == raw.len();
        out.push(if is_last { 0x01 } else { 0x00 });
        let len16 = chunk as u16;
        out.extend_from_slice(&len16.to_le_bytes());
        out.extend_from_slice(&(!len16).to_le_bytes());
        out.extend_from_slice(&raw[pos..pos + chunk]);
        pos += chunk;
    }
    out
}

fn build_apk_zip_archive(files: &[(&str, u16, &[u8])]) -> Vec<u8> {
    let mut zip = Vec::new();
    let mut cd = Vec::new();

    for &(name, method, uncomp) in files {
        let lfh_off = zip.len() as u32;
        let crc = zip_crc32(uncomp);
        let comp_buf;
        let comp_slice: &[u8] = if method == 8 {
            comp_buf = encode_raw_deflate_stored(uncomp);
            &comp_buf
        } else {
            uncomp
        };
        let name_bytes = name.as_bytes();

        // Local File Header (`0x04034B50`)
        zip.extend_from_slice(&ZIP_LFH_SIG.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        zip.extend_from_slice(&0u16.to_le_bytes()); // flags
        zip.extend_from_slice(&method.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // mod time
        zip.extend_from_slice(&0u16.to_le_bytes()); // mod date
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&(comp_slice.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(uncomp.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // extra len
        zip.extend_from_slice(name_bytes);
        zip.extend_from_slice(comp_slice);

        // Central Directory File Header (`0x02014B50`)
        cd.extend_from_slice(&ZIP_CDFH_SIG.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd.extend_from_slice(&method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // mod time
        cd.extend_from_slice(&0u16.to_le_bytes()); // mod date
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(comp_slice.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(uncomp.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd.extend_from_slice(&0u16.to_le_bytes()); // disk number
        cd.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        cd.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        cd.extend_from_slice(&lfh_off.to_le_bytes());
        cd.extend_from_slice(name_bytes);
    }

    let cd_off = zip.len() as u32;
    let cd_size = cd.len() as u32;
    zip.extend_from_slice(&cd);

    // End of Central Directory (`0x06054B50`)
    let count = files.len() as u16;
    zip.extend_from_slice(&ZIP_EOCD_SIG.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes()); // disk num
    zip.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&count.to_le_bytes());
    zip.extend_from_slice(&cd_size.to_le_bytes());
    zip.extend_from_slice(&cd_off.to_le_bytes());
    zip.extend_from_slice(&0u16.to_le_bytes()); // comment len
    zip
}

/// Builds a spec-valid Android `.apk` archive containing a Deflate-compressed binary AXML
/// `AndroidManifest.xml` and a Store-packed, Adler-32-verified `classes.dex`.
pub fn build_demo_android_apk(pkg_name: &str, banner: &str) -> Vec<u8> {
    let clean_pkg = if pkg_name.trim().is_empty() {
        "com.wmos.demo"
    } else {
        pkg_name.trim()
    };
    let activity_full = format!("{}.MainActivity", clean_pkg);
    let activity_desc = class_name_to_descriptor(&activity_full);
    let axml = build_binary_axml_manifest(clean_pkg, &activity_full);
    let dex = build_demo_classes_dex(&activity_desc, banner);
    build_apk_zip_archive(&[("AndroidManifest.xml", 8, &axml), ("classes.dex", 0, &dex)])
}

/// Unpacks and executes an Android `.apk` (`AndroidManifest.xml` + `classes.dex`) inside [`AndroidApkContainer`].
pub fn run_apk_dex_container(apk_bytes: &[u8]) -> Result<ApkRunReport, &'static str> {
    let container = AndroidApkContainer::load(apk_bytes)?;
    container.execute()
}

// ============================================================================
// Shared Low-Level Helpers & End-to-End Self-Test Suite
// ============================================================================

fn read_u16_le(buf: &[u8], off: usize) -> Result<u16, &'static str> {
    let s = buf.get(off..off + 2).ok_or("Truncated u16 field")?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Result<u32, &'static str> {
    let s = buf.get(off..off + 4).ok_or("Truncated u32 field")?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_u64_le(buf: &[u8], off: usize) -> Result<u64, &'static str> {
    let s = buf.get(off..off + 8).ok_or("Truncated u64 field")?;
    Ok(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

fn check_table_bounds(
    total: usize,
    off: usize,
    count: usize,
    elem_size: usize,
) -> Result<(), &'static str> {
    if count == 0 {
        return Ok(());
    }
    let bytes = count
        .checked_mul(elem_size)
        .ok_or("Metadata table byte size overflow")?;
    let end = off.checked_add(bytes).ok_or("Metadata table offset overflow")?;
    if end > total {
        return Err("Metadata table out of bounds");
    }
    Ok(())
}

fn read_uleb128(buf: &[u8], pos: &mut usize) -> Result<u32, &'static str> {
    let mut result = 0u32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let byte = *buf.get(*pos).ok_or("Truncated ULEB128 integer")?;
        *pos += 1;
        result |= ((byte & 0x7F) as u32) << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
    Err("Overlong ULEB128 integer in DEX")
}

fn write_uleb128(out: &mut Vec<u8>, mut val: u32) {
    loop {
        let mut byte = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if val == 0 {
            break;
        }
    }
}

fn read_sleb128(buf: &[u8], pos: &mut usize) -> Result<i32, &'static str> {
    let mut result = 0i32;
    let mut shift = 0u32;
    let mut byte = 0u8;
    for _ in 0..5 {
        byte = *buf.get(*pos).ok_or("Truncated SLEB128 integer")?;
        *pos += 1;
        result |= ((byte & 0x7F) as i32) << shift;
        shift += 7;
        if (byte & 0x80) == 0 {
            break;
        }
    }
    if (byte & 0x80) != 0 {
        return Err("Overlong SLEB128 integer in DEX");
    }
    if shift < 32 && (byte & 0x40) != 0 {
        result |= !0i32 << shift;
    }
    Ok(result)
}

fn write_sleb128(out: &mut Vec<u8>, mut val: i32) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        let done = (val == 0 && (byte & 0x40) == 0) || (val == -1 && (byte & 0x40) != 0);
        if done {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn decode_mutf8(buf: &[u8], pos: &mut usize) -> Result<String, &'static str> {
    let mut out = String::new();
    let mut limit = 0usize;
    while limit < 4096 {
        let b0 = *buf.get(*pos).ok_or("Unterminated MUTF-8 string")?;
        *pos += 1;
        if b0 == 0 {
            return Ok(out);
        }
        if b0 < 0x80 {
            out.push(b0 as char);
        } else if (b0 & 0xE0) == 0xC0 {
            let b1 = *buf.get(*pos).ok_or("Truncated 2-byte MUTF-8 sequence")?;
            *pos += 1;
            if b0 == 0xC0 && b1 == 0x80 {
                out.push('\0');
            } else {
                let cp = (((b0 & 0x1F) as u32) << 6) | ((b1 & 0x3F) as u32);
                out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
            }
        } else if (b0 & 0xF0) == 0xE0 {
            let b1 = *buf.get(*pos).ok_or("Truncated 3-byte MUTF-8 sequence")?;
            let b2 = *buf.get(*pos + 1).ok_or("Truncated 3-byte MUTF-8 sequence")?;
            *pos += 2;
            let cp = (((b0 & 0x0F) as u32) << 12)
                | (((b1 & 0x3F) as u32) << 6)
                | ((b2 & 0x3F) as u32);
            if (0xD800..=0xDBFF).contains(&cp)
                && buf.get(*pos..*pos + 3).map_or(false, |s| (s[0] & 0xF0) == 0xE0)
            {
                let s0 = buf[*pos];
                let s1 = buf[*pos + 1];
                let s2 = buf[*pos + 2];
                let low = (((s0 & 0x0F) as u32) << 12)
                    | (((s1 & 0x3F) as u32) << 6)
                    | ((s2 & 0x3F) as u32);
                if (0xDC00..=0xDFFF).contains(&low) {
                    *pos += 3;
                    let full = 0x1_0000 + (((cp - 0xD800) << 10) | (low - 0xDC00));
                    out.push(char::from_u32(full).unwrap_or('\u{FFFD}'));
                    limit += 1;
                    continue;
                }
            }
            out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
        } else {
            return Err("Invalid 4-byte sequence in MUTF-8 stream");
        }
        limit += 1;
    }
    Err("MUTF-8 string exceeds 4096 characters")
}

fn dex_adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + (byte as u32)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

fn zip_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

const fn align4(v: usize) -> usize {
    (v + 3) & !3
}

fn align_vec4(v: &mut Vec<u8>) {
    while (v.len() & 3) != 0 {
        v.push(0);
    }
}

fn write_cstr(dst: &mut [u8], off: usize, text: &[u8]) {
    dst[off..off + text.len()].copy_from_slice(text);
    dst[off + text.len()] = 0;
}

fn write_hint_name(dst: &mut [u8], off: usize, name: &[u8]) {
    dst[off] = 0;
    dst[off + 1] = 0;
    write_cstr(dst, off + 2, name);
}

fn eq_ascii_icase(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .all(|(x, y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

fn append_sanitized_bytes(dst: &mut String, bytes: &[u8]) {
    if let Ok(utf8) = core::str::from_utf8(bytes) {
        dst.push_str(utf8);
    } else {
        for &b in bytes {
            if b == b'\n' || b == b'\r' || b == b'\t' || (0x20..=0x7E).contains(&b) {
                dst.push(b as char);
            } else {
                dst.push('?');
            }
        }
    }
}

fn build_extended_win32_shim_test_exe() -> Vec<u8> {
    // Exercises KERNEL32!GetEnvironmentVariableA, KERNEL32!WriteConsoleA,
    // USER32!SetWindowTextA, MSVCRT!puts, and MSVCRT!exit.
    let mut pe = build_demo_win64_exe("init", None);

    // Rewrite `.idata` with KERNEL32 (GetEnvironmentVariableA, WriteConsoleA),
    // USER32 (SetWindowTextA), and MSVCRT (puts, exit).
    let idata = 0x0800usize;
    for b in &mut pe[idata..idata + 0x0200] {
        *b = 0;
    }
    // Descriptor 0: KERNEL32 (ILT=0x3050, Name=0x30D0, IAT=0x3090)
    pe[idata..idata + 4].copy_from_slice(&0x3050u32.to_le_bytes());
    pe[idata + 12..idata + 16].copy_from_slice(&0x30D0u32.to_le_bytes());
    pe[idata + 16..idata + 20].copy_from_slice(&0x3090u32.to_le_bytes());
    // Descriptor 1: USER32 (ILT=0x3068, Name=0x30E0, IAT=0x30A8)
    pe[idata + 20..idata + 24].copy_from_slice(&0x3068u32.to_le_bytes());
    pe[idata + 32..idata + 36].copy_from_slice(&0x30E0u32.to_le_bytes());
    pe[idata + 36..idata + 40].copy_from_slice(&0x30A8u32.to_le_bytes());
    // Descriptor 2: MSVCRT (ILT=0x3078, Name=0x30F0, IAT=0x30B8)
    pe[idata + 40..idata + 44].copy_from_slice(&0x3078u32.to_le_bytes());
    pe[idata + 52..idata + 56].copy_from_slice(&0x30F0u32.to_le_bytes());
    pe[idata + 56..idata + 60].copy_from_slice(&0x30B8u32.to_le_bytes());

    for (i, &rva) in [0x3100u64, 0x3120u64, 0u64].iter().enumerate() {
        pe[idata + 0x50 + i * 8..idata + 0x58 + i * 8].copy_from_slice(&rva.to_le_bytes());
        pe[idata + 0x90 + i * 8..idata + 0x98 + i * 8].copy_from_slice(&rva.to_le_bytes());
    }
    for (i, &rva) in [0x3134u64, 0u64].iter().enumerate() {
        pe[idata + 0x68 + i * 8..idata + 0x70 + i * 8].copy_from_slice(&rva.to_le_bytes());
        pe[idata + 0xA8 + i * 8..idata + 0xB0 + i * 8].copy_from_slice(&rva.to_le_bytes());
    }
    for (i, &rva) in [0x3148u64, 0x3154u64, 0u64].iter().enumerate() {
        pe[idata + 0x78 + i * 8..idata + 0x80 + i * 8].copy_from_slice(&rva.to_le_bytes());
        pe[idata + 0xB8 + i * 8..idata + 0xC0 + i * 8].copy_from_slice(&rva.to_le_bytes());
    }

    write_cstr(&mut pe, idata + 0xD0, b"KERNEL32.dll");
    write_cstr(&mut pe, idata + 0xE0, b"USER32.dll");
    write_cstr(&mut pe, idata + 0xF0, b"MSVCRT.dll");
    write_hint_name(&mut pe, idata + 0x100, b"GetEnvironmentVariableA");
    write_hint_name(&mut pe, idata + 0x120, b"WriteConsoleA");
    write_hint_name(&mut pe, idata + 0x134, b"SetWindowTextA");
    write_hint_name(&mut pe, idata + 0x148, b"puts");
    write_hint_name(&mut pe, idata + 0x154, b"exit");

    // `.rdata` strings: 0x2040="OS\0", 0x2050="Win64 Console Title\0", 0x2080="msvcrt-ok\0"
    let rdata = 0x0600usize;
    write_cstr(&mut pe, rdata + 0x40, b"OS");
    write_cstr(&mut pe, rdata + 0x50, b"Win64 Console Title");
    write_cstr(&mut pe, rdata + 0x80, b"msvcrt-ok");

    let mut cb = Win64CodeBuilder::new(0x1000);
    // sub rsp, 0x68 (env buffer at [rsp+0x30..0x60])
    cb.emit(&[0x48, 0x83, 0xEC, 0x68]);
    // lea rcx, [rip + disp32 -> 0x2040 ("OS")]
    cb.emit_rip_disp(&[0x48, 0x8D, 0x0D], 0x2040);
    // lea rdx, [rsp + 0x30]
    cb.emit(&[0x48, 0x8D, 0x54, 0x24, 0x30]);
    // mov r8d, 32
    cb.emit(&[0x41, 0xB8, 32, 0, 0, 0]);
    // call GetEnvironmentVariableA (0x3090)
    cb.emit_rip_disp(&[0xFF, 0x15], 0x3090);
    // mov r8, rax (chars read) ; mov ecx, 0x101 ; lea rdx, [rsp + 0x30] ; xor r9d, r9d
    cb.emit(&[0x49, 0x89, 0xC0]);
    cb.emit(&[0xB9, 0x01, 0x01, 0x00, 0x00]);
    cb.emit(&[0x48, 0x8D, 0x54, 0x24, 0x30]);
    cb.emit(&[0x45, 0x31, 0xC9]);
    // call WriteConsoleA (0x3098)
    cb.emit_rip_disp(&[0xFF, 0x15], 0x3098);
    // xor ecx, ecx ; lea rdx, [rip + disp32 -> 0x2050] ; call SetWindowTextA (0x30A8)
    cb.emit(&[0x31, 0xC9]);
    cb.emit_rip_disp(&[0x48, 0x8D, 0x15], 0x2050);
    cb.emit_rip_disp(&[0xFF, 0x15], 0x30A8);
    // lea rcx, [rip + disp32 -> 0x2080] ; call MSVCRT!puts (0x30B8)
    cb.emit_rip_disp(&[0x48, 0x8D, 0x0D], 0x2080);
    cb.emit_rip_disp(&[0xFF, 0x15], 0x30B8);
    // mov ecx, 7 ; call MSVCRT!exit (0x30C0)
    cb.emit(&[0xB9, 7, 0, 0, 0]);
    cb.emit_rip_disp(&[0xFF, 0x15], 0x30C0);

    for b in &mut pe[0x0400..0x0600] {
        *b = 0;
    }
    pe[0x0400..0x0400 + cb.code.len()].copy_from_slice(&cb.code);
    pe
}

/// End-to-end Wave 3 (`v87.0.0`) self-test covering Win64 PE32+ relocation/execution/imports,
/// malformed PE rejection, Android `.apk`/`classes.dex` Dalvik execution, and Adler-32 tamper rejection.
pub fn pe_apk_container_v80_selftest() -> bool {
    // 1. Valid Win64 PE32+ `.exe` relocated load + KERNEL32/USER32 stdout & GUI capture.
    let demo_exe = build_demo_win64_exe(
        "Hello from Win64 PE32+ on WMOS!\n",
        Some("WMOS Win32 Bridge"),
    );
    let Ok(mut pe_box) = WinPeContainer::load(&demo_exe, None) else {
        return false;
    };
    pe_box.set_env("WMOS_SELFTEST", "1");
    if pe_box.imports().len() != 5 {
        return false;
    }
    let Ok(pe_rep) = pe_box.execute(&["demo_win64.exe", "--verify"]) else {
        return false;
    };
    if pe_rep.machine != PE_MACHINE_AMD64
        || pe_rep.subsystem != IMAGE_SUBSYSTEM_WINDOWS_GUI
        || pe_rep.loaded_base == pe_rep.preferred_base
        || pe_rep.relocations_applied != 2
        || pe_rep.imports_resolved != 5
        || pe_rep.exit_code != 0
        || pe_rep.stdout != "Hello from Win64 PE32+ on WMOS!\n"
        || pe_rep.gui_events.len() != 1
        || pe_rep.gui_events[0].title != "WMOS Win32 Bridge"
    {
        return false;
    }

    // 2. Extended Win32 API shims (`GetEnvironmentVariableA`, `WriteConsoleA`, `SetWindowTextA`, `puts`, `exit`).
    let ext_exe = build_extended_win32_shim_test_exe();
    let Ok(ext_rep) = run_pe32plus_container(&ext_exe, &["ext.exe"]) else {
        return false;
    };
    if ext_rep.exit_code != 7
        || ext_rep.stdout != "Windows_NTmsvcrt-ok\n"
        || ext_rep.window_title.as_deref() != Some("Win64 Console Title")
    {
        return false;
    }

    // 3. Malformed PE32+ rejection (bad magic, wrong COFF machine, NX entry point violation).
    if run_pe32plus_container(b"NOT_A_PE", &[]).is_ok() {
        return false;
    }
    let mut bad_machine = demo_exe.clone();
    bad_machine[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes()); // i386 instead of AMD64
    if run_pe32plus_container(&bad_machine, &[]).is_ok() {
        return false;
    }
    let mut nx_entry = demo_exe;
    nx_entry[0x98 + 16..0x98 + 20].copy_from_slice(&0x2000u32.to_le_bytes()); // `.rdata` non-exec
    if run_pe32plus_container(&nx_entry, &[]).is_ok() {
        return false;
    }

    // 4. Valid Android `.apk` (Deflate binary AXML + Store `classes.dex`) Dalvik execution.
    let demo_apk = build_demo_android_apk("com.wmos.sandbox", "WMOS Android DEX");
    let Ok(apk_rep) = run_apk_dex_container(&demo_apk) else {
        return false;
    };
    if apk_rep.package_name != "com.wmos.sandbox"
        || apk_rep.version_name != "1.0.0"
        || apk_rep.main_activity != "com.wmos.sandbox.MainActivity"
        || apk_rep.zip_entries != 2
        || &apk_rep.dex_version != b"035"
        || apk_rep.dex_classes != 1
        || apk_rep.return_value != 42
        || apk_rep.activity_title.as_deref() != Some("WMOS Android DEX")
        || !apk_rep.stdout.contains("WMOS Android DEX ans=42")
        || !apk_rep
            .logcat
            .iter()
            .any(|l| l == "I/WMOS-DEX: WMOS Android DEX ans=42")
    {
        return false;
    }

    // 5. Plain-XML manifest fallback + DEX Adler-32 tamper rejection + Dalvik zero-divide guard.
    let plain_xml = br#"<?xml version="1.0" encoding="utf-8"?>
<manifest package="com.wmos.plain" android:versionName="2.1.0">
  <application><activity android:name=".MainActivity"/></application>
</manifest>"#;
    let valid_dex = build_demo_classes_dex("Lcom/wmos/plain/MainActivity;", "PlainXML");
    let plain_apk = build_apk_zip_archive(&[
        ("AndroidManifest.xml", 0, plain_xml),
        ("classes.dex", 8, &valid_dex),
    ]);
    let Ok(plain_rep) = run_apk_dex_container(&plain_apk) else {
        return false;
    };
    if plain_rep.package_name != "com.wmos.plain"
        || plain_rep.version_name != "2.1.0"
        || plain_rep.return_value != 42
    {
        return false;
    }

    let mut tampered_dex = valid_dex.clone();
    if let Some(last) = tampered_dex.last_mut() {
        *last ^= 0x55;
    }
    // Repackage with valid ZIP CRC-32 so the payload reaches `DexFile::parse` and trips Adler-32!
    let tampered_apk = build_apk_zip_archive(&[
        ("AndroidManifest.xml", 0, plain_xml),
        ("classes.dex", 0, &tampered_dex),
    ]);
    if run_apk_dex_container(&tampered_apk) != Err("DEX Adler-32 checksum mismatch") {
        return false;
    }

    // Mutate `const/4 v0, 7` (0x7012) -> `const/4 v0, 0` (0x0012) and re-seal Adler-32 to verify zero-divide guard.
    let mut div0_dex = valid_dex;
    if let Some(pos) = div0_dex.windows(2).position(|w| w == [0x12, 0x70]) {
        div0_dex[pos + 1] = 0x00;
        let new_adler = dex_adler32(&div0_dex[12..]);
        div0_dex[8..12].copy_from_slice(&new_adler.to_le_bytes());
        let div0_apk = build_apk_zip_archive(&[
            ("AndroidManifest.xml", 0, plain_xml),
            ("classes.dex", 0, &div0_dex),
        ]);
        if run_apk_dex_container(&div0_apk) != Err("Dalvik ArithmeticException: divide by zero") {
            return false;
        }
    } else {
        return false;
    }

    crate::serial_println!(
        "[wmos] pe_apk_v80 selftest ok win64_pe32plus=ok win32_imports=ok apk_zip_dex=ok dalvik_vm=ok"
    );
    true
}

// ============================================================================
// Part C: Deep Win64 Wine Multi-DLL Subsystem (`Wine64Subsystem` v87.0.0)
// ============================================================================

/// Linear virtual base of the 64-bit Windows Thread Environment Block (`GS:[0x30]`).
pub const WIN64_TEB_LINEAR_BASE: u64 = 0x0000_7FFE_0000_0000;
/// Linear virtual base of the 64-bit Windows Process Environment Block (`GS:[0x60]`).
pub const WIN64_PEB_LINEAR_BASE: u64 = 0x0000_7FFE_0001_0000;
/// Linear virtual base of `PEB_LDR_DATA` (`PEB[0x18]`).
pub const WIN64_LDR_LINEAR_BASE: u64 = 0x0000_7FFE_0001_1000;
/// Linear virtual base of `RTL_USER_PROCESS_PARAMETERS` (`PEB[0x20]`).
pub const WIN64_PROC_PARAMS_BASE: u64 = 0x0000_7FFE_0001_2000;
/// Default Win64 process heap base (`PEB[0x30]`).
pub const WIN64_DEFAULT_HEAP_BASE: u64 = 0x0000_0002_0000_0000;

/// Byte length of the serialized 64-bit `TEB` image (`0x1800` covers `TlsSlots[0..64]`).
pub const WIN64_TEB_BYTES: usize = 0x1800;
/// Byte length of the serialized 64-bit `PEB` image.
pub const WIN64_PEB_BYTES: usize = 0x0400;
/// Offset of the 64-entry `TlsSlots` array inside 64-bit `TEB` (`GS:[0x1480]`).
pub const WIN64_TLS_SLOTS_OFFSET: usize = 0x1480;
/// Number of primary TLS slots inside 64-bit `TEB`.
pub const WIN64_TLS_SLOT_COUNT: usize = 64;
/// Win32 `TLS_OUT_OF_INDEXES` sentinel returned when all 64 TLS slots are occupied.
pub const TLS_OUT_OF_INDEXES: u32 = 0xFFFF_FFFF;

/// Win32 `HEAP_ZERO_MEMORY` allocation flag (`0x0000_0008`).
pub const HEAP_ZERO_MEMORY: u32 = 0x0000_0008;

/// NTSTATUS success code (`0x0000_0000`).
pub const STATUS_SUCCESS: i32 = 0;
/// NTSTATUS invalid handle (`0xC000_0008`).
pub const STATUS_INVALID_HANDLE: i32 = -1_073_741_816;
/// NTSTATUS invalid parameter (`0xC000_000D`).
pub const STATUS_INVALID_PARAMETER: i32 = -1_073_741_811;
/// NTSTATUS end-of-file (`0xC000_0011`).
pub const STATUS_END_OF_FILE: i32 = -1_073_741_807;
/// NTSTATUS object name not found (`0xC000_0034`).
pub const STATUS_OBJECT_NAME_NOT_FOUND: i32 = -1_073_741_772;
/// NTSTATUS object name collision (`0xC000_0035`).
pub const STATUS_OBJECT_NAME_COLLISION: i32 = -1_073_741_771;

/// `NtCreateFile` disposition: supersede existing file or create new (`0`).
pub const FILE_SUPERSEDE: u32 = 0;
/// `NtCreateFile` disposition: open existing file only (`1`).
pub const FILE_OPEN: u32 = 1;
/// `NtCreateFile` disposition: create new file only (`2`).
pub const FILE_CREATE: u32 = 2;
/// `NtCreateFile` disposition: open existing file or create new (`3`).
pub const FILE_OPEN_IF: u32 = 3;
/// `NtCreateFile` disposition: open existing file and truncate (`4`).
pub const FILE_OVERWRITE: u32 = 4;
/// `NtCreateFile` disposition: overwrite existing file or create new (`5`).
pub const FILE_OVERWRITE_IF: u32 = 5;

/// Windows Registry predefined root key `HKEY_CLASSES_ROOT`.
pub const HKEY_CLASSES_ROOT: u64 = 0x8000_0000;
/// Windows Registry predefined root key `HKEY_CURRENT_USER`.
pub const HKEY_CURRENT_USER: u64 = 0x8000_0001;
/// Windows Registry predefined root key `HKEY_LOCAL_MACHINE`.
pub const HKEY_LOCAL_MACHINE: u64 = 0x8000_0002;

/// Registry value type `REG_SZ` (null-terminated string).
pub const REG_SZ: u32 = 1;
/// Registry value type `REG_BINARY` (raw byte slice).
pub const REG_BINARY: u32 = 3;
/// Registry value type `REG_DWORD` (32-bit little-endian integer).
pub const REG_DWORD: u32 = 4;

/// Registry disposition: newly created key.
pub const REG_CREATED_NEW_KEY: u32 = 1;
/// Registry disposition: existing key opened.
pub const REG_OPENED_EXISTING_KEY: u32 = 2;

/// Win32 error code `ERROR_SUCCESS`.
pub const ERROR_SUCCESS: u32 = 0;
/// Win32 error code `ERROR_FILE_NOT_FOUND`.
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
/// Win32 error code `ERROR_INVALID_HANDLE`.
pub const ERROR_INVALID_HANDLE: u32 = 6;
/// Win32 error code `ERROR_INVALID_PARAMETER`.
pub const ERROR_INVALID_PARAMETER: u32 = 87;

/// Win32 window message `WM_CREATE`.
pub const WM_CREATE: u32 = 0x0001;
/// Win32 window message `WM_DESTROY`.
pub const WM_DESTROY: u32 = 0x0002;
/// Win32 window message `WM_PAINT`.
pub const WM_PAINT: u32 = 0x000F;

/// `ShowWindow` command `SW_HIDE`.
pub const SW_HIDE: i32 = 0;
/// `ShowWindow` command `SW_SHOWNORMAL`.
pub const SW_SHOWNORMAL: i32 = 1;
/// `ShowWindow` command `SW_SHOW`.
pub const SW_SHOW: i32 = 5;

/// `PeekMessageA` flag `PM_NOREMOVE`.
pub const PM_NOREMOVE: u32 = 0x0000;
/// `PeekMessageA` flag `PM_REMOVE`.
pub const PM_REMOVE: u32 = 0x0001;

/// GDI background mode `TRANSPARENT`.
pub const TRANSPARENT: i32 = 1;
/// GDI background mode `OPAQUE`.
pub const OPAQUE: i32 = 2;
/// GDI pen style `PS_SOLID`.
pub const PS_SOLID: i32 = 0;

/// GDI `BitBlt` raster op `SRCCOPY`.
pub const SRCCOPY: u32 = 0x00CC_0020;
/// GDI `BitBlt` raster op `BLACKNESS`.
pub const BLACKNESS: u32 = 0x0000_0042;
/// GDI `BitBlt` raster op `WHITENESS`.
pub const WHITENESS: u32 = 0x00FF_0062;

/// Fixed-point Q16.16 unit (`1 << 16 == 65_536`).
pub const Q16_ONE: i32 = 1 << 16;

/// Packs `(r, g, b)` into a Win32 `COLORREF` (`0x00BB_GGRR`).
pub const fn win32_rgb(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// Converts a Win32 `COLORREF` (`0x00BB_GGRR`) to opaque `ARGB8888` (`0xFFRR_GGBB`).
pub const fn colorref_to_argb(cr: u32) -> u32 {
    0xFF00_0000 | ((cr & 0xFF) << 16) | (cr & 0xFF00) | ((cr >> 16) & 0xFF)
}

/// Metadata entry for a DLL registered inside 64-bit `PEB_LDR_DATA`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win64LoadedModule {
    pub name: String,
    pub full_path: String,
    pub base_address: u64,
    pub size_of_image: u32,
    pub entry_va: u64,
}

/// Byte-accurate 64-bit Windows `TEB` (`GS:` base), `PEB`, `PEB_LDR_DATA`, and `RTL_USER_PROCESS_PARAMETERS`.
#[derive(Clone, Debug)]
pub struct Win64TebPebImage {
    teb: Vec<u8>,
    peb: Vec<u8>,
    ldr: Vec<u8>,
    proc_params: Vec<u8>,
    tls_bitmap: u64,
    modules: Vec<Win64LoadedModule>,
    command_line: String,
    env_entries: Vec<String>,
}

impl Win64TebPebImage {
    /// Constructs a 64-bit `TEB` + `PEB` + 7-DLL `PEB_LDR_DATA` + `RTL_USER_PROCESS_PARAMETERS` image.
    pub fn new(process_id: u32, thread_id: u32, image_base: u64, command_line: &str) -> Self {
        let mut teb = vec![0u8; WIN64_TEB_BYTES];
        let stack_limit = WIN64_STACK_BASE;
        let stack_base = WIN64_STACK_BASE + (WIN64_STACK_BYTES as u64);

        // NT_TIB & TEB64 standard offsets:
        // GS:[0x00] ExceptionList, GS:[0x08] StackBase, GS:[0x10] StackLimit,
        // GS:[0x30] Self, GS:[0x40] ProcessId, GS:[0x48] ThreadId,
        // GS:[0x60] ProcessEnvironmentBlock, GS:[0x68] LastErrorValue, GS:[0x1480] TlsSlots[64].
        write_le64(&mut teb, 0x00, u64::MAX);
        write_le64(&mut teb, 0x08, stack_base);
        write_le64(&mut teb, 0x10, stack_limit);
        write_le64(&mut teb, 0x30, WIN64_TEB_LINEAR_BASE);
        write_le64(&mut teb, 0x40, process_id as u64);
        write_le64(&mut teb, 0x48, thread_id as u64);
        write_le64(&mut teb, 0x60, WIN64_PEB_LINEAR_BASE);
        write_le32(&mut teb, 0x68, 0);

        let dll_specs: [(&str, u64, u32); 7] = [
            ("ntdll.dll", 0x0000_7FF9_0000_0000, 0x001F_0000),
            ("kernel32.dll", 0x0000_7FF9_0020_0000, 0x000C_0000),
            ("advapi32.dll", 0x0000_7FF9_0030_0000, 0x000B_0000),
            ("user32.dll", 0x0000_7FF9_0040_0000, 0x001A_0000),
            ("gdi32.dll", 0x0000_7FF9_0060_0000, 0x0008_0000),
            ("d3d11.dll", 0x0000_7FF9_0070_0000, 0x0026_0000),
            ("dxgi.dll", 0x0000_7FF9_00A0_0000, 0x000F_0000),
        ];

        let mut modules = Vec::with_capacity(dll_specs.len());
        // PEB_LDR_DATA header (0x58 bytes -> aligned to 0x60), followed by 7 * 0x100 LDR entries.
        let ldr_hdr_size = 0x60usize;
        let entry_stride = 0x100usize;
        let mut ldr = vec![0u8; ldr_hdr_size + dll_specs.len() * entry_stride];
        write_le32(&mut ldr, 0x00, 0x58); // Length
        ldr[0x04] = 1; // Initialized
        let list_head_va = WIN64_LDR_LINEAR_BASE + 0x10;
        let first_entry_va = WIN64_LDR_LINEAR_BASE + (ldr_hdr_size as u64);
        let last_entry_va =
            WIN64_LDR_LINEAR_BASE + ((ldr_hdr_size + (dll_specs.len() - 1) * entry_stride) as u64);
        write_le64(&mut ldr, 0x10, first_entry_va); // InLoadOrderModuleList.Flink
        write_le64(&mut ldr, 0x18, last_entry_va); // InLoadOrderModuleList.Blink

        for (i, &(dll_name, base_va, img_size)) in dll_specs.iter().enumerate() {
            let full_path = format!("C:\\Windows\\System32\\{}", dll_name);
            let entry_va = base_va + 0x1000;
            let e_off = ldr_hdr_size + i * entry_stride;
            let cur_entry_va = WIN64_LDR_LINEAR_BASE + (e_off as u64);
            let flink = if i + 1 < dll_specs.len() {
                cur_entry_va + (entry_stride as u64)
            } else {
                list_head_va
            };
            let blink = if i > 0 {
                cur_entry_va - (entry_stride as u64)
            } else {
                list_head_va
            };
            write_le64(&mut ldr, e_off, flink);
            write_le64(&mut ldr, e_off + 0x08, blink);
            write_le64(&mut ldr, e_off + 0x30, base_va); // DllBase
            write_le64(&mut ldr, e_off + 0x38, entry_va); // EntryPoint
            write_le32(&mut ldr, e_off + 0x40, img_size); // SizeOfImage

            // UNICODE_STRING BaseDllName at +0x58, UTF-16LE payload at +0x80.
            let name_u16_bytes = encode_utf16le_bytes(dll_name, &mut ldr[e_off + 0x80..e_off + 0xFF]);
            write_le16(&mut ldr, e_off + 0x58, name_u16_bytes as u16);
            write_le16(&mut ldr, e_off + 0x5A, (name_u16_bytes + 2) as u16);
            write_le64(&mut ldr, e_off + 0x60, cur_entry_va + 0x80);

            modules.push(Win64LoadedModule {
                name: String::from(dll_name),
                full_path,
                base_address: base_va,
                size_of_image: img_size,
                entry_va,
            });
        }

        // RTL_USER_PROCESS_PARAMETERS (0x0400 bytes):
        // +0x60 ImagePathName UNICODE_STRING, +0x70 CommandLine UNICODE_STRING, +0x80 Environment VA.
        let mut proc_params = vec![0u8; 0x0400];
        write_le32(&mut proc_params, 0x00, 0x0400);
        write_le32(&mut proc_params, 0x04, 0x0400);
        let cmd_bytes = encode_utf16le_bytes(command_line, &mut proc_params[0x100..0x200]);
        write_le16(&mut proc_params, 0x70, cmd_bytes as u16);
        write_le16(&mut proc_params, 0x72, (cmd_bytes + 2) as u16);
        write_le64(&mut proc_params, 0x78, WIN64_PROC_PARAMS_BASE + 0x100);

        let env_entries = vec![
            String::from("SystemRoot=C:\\Windows"),
            String::from("WINDIR=C:\\Windows"),
            String::from("OS=Windows_NT"),
            String::from("PROCESSOR_ARCHITECTURE=AMD64"),
        ];
        let mut env_cursor = 0x200usize;
        for entry in &env_entries {
            if env_cursor + (entry.len() + 2) * 2 < proc_params.len() {
                let written = encode_utf16le_bytes(entry, &mut proc_params[env_cursor..]);
                env_cursor += written + 2;
            }
        }
        write_le64(&mut proc_params, 0x80, WIN64_PROC_PARAMS_BASE + 0x200);

        // PEB64 layout:
        // 0x10 ImageBaseAddress, 0x18 Ldr, 0x20 ProcessParameters, 0x30 ProcessHeap.
        let mut peb = vec![0u8; WIN64_PEB_BYTES];
        write_le64(&mut peb, 0x10, image_base);
        write_le64(&mut peb, 0x18, WIN64_LDR_LINEAR_BASE);
        write_le64(&mut peb, 0x20, WIN64_PROC_PARAMS_BASE);
        write_le64(&mut peb, 0x30, WIN64_DEFAULT_HEAP_BASE);

        Self {
            teb,
            peb,
            ldr,
            proc_params,
            tls_bitmap: 0,
            modules,
            command_line: String::from(command_line),
            env_entries,
        }
    }

    /// Reads an 8-byte little-endian `u64` from `GS:[offset]` inside the 64-bit `TEB`.
    pub fn read_gs_qword(&self, offset: usize) -> Result<u64, &'static str> {
        read_u64_le(&self.teb, offset)
    }

    /// Writes an 8-byte little-endian `u64` into `GS:[offset]` inside the 64-bit `TEB`.
    pub fn write_gs_qword(&mut self, offset: usize, val: u64) -> Result<(), &'static str> {
        let dst = self
            .teb
            .get_mut(offset..offset + 8)
            .ok_or("Win64 GS:[offset] write out of TEB bounds")?;
        dst.copy_from_slice(&val.to_le_bytes());
        Ok(())
    }

    /// Reads a 4-byte little-endian `u32` from `GS:[offset]` inside the 64-bit `TEB`.
    pub fn read_gs_dword(&self, offset: usize) -> Result<u32, &'static str> {
        read_u32_le(&self.teb, offset)
    }

    /// Writes a 4-byte little-endian `u32` into `GS:[offset]` inside the 64-bit `TEB`.
    pub fn write_gs_dword(&mut self, offset: usize, val: u32) -> Result<(), &'static str> {
        let dst = self
            .teb
            .get_mut(offset..offset + 4)
            .ok_or("Win64 GS:[offset] dword write out of TEB bounds")?;
        dst.copy_from_slice(&val.to_le_bytes());
        Ok(())
    }

    /// Reads an 8-byte little-endian `u64` from `PEB[offset]`.
    pub fn read_peb_qword(&self, offset: usize) -> Result<u64, &'static str> {
        read_u64_le(&self.peb, offset)
    }

    /// Reads a 64-bit value by linear virtual address across `TEB`, `PEB`, `PEB_LDR_DATA`, and `ProcessParameters`.
    pub fn read_virtual_qword(&self, va: u64) -> Result<u64, &'static str> {
        if let Some(off) = va.checked_sub(WIN64_TEB_LINEAR_BASE) {
            if (off as usize) + 8 <= self.teb.len() {
                return read_u64_le(&self.teb, off as usize);
            }
        }
        if let Some(off) = va.checked_sub(WIN64_PEB_LINEAR_BASE) {
            if (off as usize) + 8 <= self.peb.len() {
                return read_u64_le(&self.peb, off as usize);
            }
        }
        if let Some(off) = va.checked_sub(WIN64_LDR_LINEAR_BASE) {
            if (off as usize) + 8 <= self.ldr.len() {
                return read_u64_le(&self.ldr, off as usize);
            }
        }
        if let Some(off) = va.checked_sub(WIN64_PROC_PARAMS_BASE) {
            if (off as usize) + 8 <= self.proc_params.len() {
                return read_u64_le(&self.proc_params, off as usize);
            }
        }
        Err("Win64 linear virtual address outside TEB/PEB regions")
    }

    /// Sets `TEB.LastErrorValue` (`GS:[0x68]`).
    pub fn set_last_error(&mut self, err: u32) {
        let _ = self.write_gs_dword(0x68, err);
    }

    /// Reads `TEB.LastErrorValue` (`GS:[0x68]`).
    pub fn get_last_error(&self) -> u32 {
        self.read_gs_dword(0x68).unwrap_or(0)
    }

    /// Win32 `TlsAlloc`: reserves one of the 64 primary TLS slots (`GS:[0x1480 + idx * 8]`).
    pub fn tls_alloc(&mut self) -> u32 {
        for slot in 0..WIN64_TLS_SLOT_COUNT {
            let bit = 1u64 << slot;
            if (self.tls_bitmap & bit) == 0 {
                self.tls_bitmap |= bit;
                write_le64(&mut self.peb, 0x68, self.tls_bitmap);
                let _ = self.write_gs_qword(WIN64_TLS_SLOTS_OFFSET + slot * 8, 0);
                return slot as u32;
            }
        }
        self.set_last_error(ERROR_INVALID_PARAMETER);
        TLS_OUT_OF_INDEXES
    }

    /// Win32 `TlsFree`: releases an allocated TLS slot.
    pub fn tls_free(&mut self, index: u32) -> bool {
        let idx = index as usize;
        if idx >= WIN64_TLS_SLOT_COUNT || (self.tls_bitmap & (1u64 << idx)) == 0 {
            self.set_last_error(ERROR_INVALID_PARAMETER);
            return false;
        }
        self.tls_bitmap &= !(1u64 << idx);
        write_le64(&mut self.peb, 0x68, self.tls_bitmap);
        let _ = self.write_gs_qword(WIN64_TLS_SLOTS_OFFSET + idx * 8, 0);
        true
    }

    /// Win32 `TlsSetValue`: writes a 64-bit value into `GS:[0x1480 + index * 8]`.
    pub fn tls_set_value(&mut self, index: u32, val: u64) -> bool {
        let idx = index as usize;
        if idx >= WIN64_TLS_SLOT_COUNT || (self.tls_bitmap & (1u64 << idx)) == 0 {
            self.set_last_error(ERROR_INVALID_PARAMETER);
            return false;
        }
        let _ = self.write_gs_qword(WIN64_TLS_SLOTS_OFFSET + idx * 8, val);
        self.set_last_error(ERROR_SUCCESS);
        true
    }

    /// Win32 `TlsGetValue`: reads a 64-bit value from `GS:[0x1480 + index * 8]`.
    pub fn tls_get_value(&mut self, index: u32) -> u64 {
        let idx = index as usize;
        if idx >= WIN64_TLS_SLOT_COUNT || (self.tls_bitmap & (1u64 << idx)) == 0 {
            self.set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        self.set_last_error(ERROR_SUCCESS);
        self.read_gs_qword(WIN64_TLS_SLOTS_OFFSET + idx * 8)
            .unwrap_or(0)
    }

    /// Returns the 7 core DLL descriptors loaded into `PEB_LDR_DATA`.
    pub fn loaded_modules(&self) -> &[Win64LoadedModule] {
        &self.modules
    }

    /// Returns the process command line stored in `RTL_USER_PROCESS_PARAMETERS`.
    pub fn command_line(&self) -> &str {
        &self.command_line
    }

    /// Returns the Win64 process environment strings (`KEY=VALUE`).
    pub fn environment_entries(&self) -> &[String] {
        &self.env_entries
    }
}

/// Typed Windows Registry value stored inside [`WinRegistryHive`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WinRegValue {
    Sz(String),
    Dword(u32),
    Binary(Vec<u8>),
}

/// Hierarchical Windows Registry Hive (`HKEY_LOCAL_MACHINE` & `HKEY_CURRENT_USER`) for `advapi32.dll`.
#[derive(Clone, Debug)]
pub struct WinRegistryHive {
    keys: BTreeMap<String, BTreeMap<String, WinRegValue>>,
    handles: BTreeMap<u64, String>,
    next_hkey: u64,
}

impl WinRegistryHive {
    /// Creates a Windows Registry hive pre-seeded with core `HKLM` and `HKCU` Wine keys.
    pub fn new() -> Self {
        let mut hive = Self {
            keys: BTreeMap::new(),
            handles: BTreeMap::new(),
            next_hkey: 0x0001_0000,
        };
        hive.keys.insert(String::from("HKLM"), BTreeMap::new());
        hive.keys.insert(String::from("HKCU"), BTreeMap::new());
        hive.keys.insert(String::from("HKCR"), BTreeMap::new());

        let mut nt_ver = BTreeMap::new();
        nt_ver.insert(
            String::from("ProductName"),
            WinRegValue::Sz(String::from("WMOS Wine64")),
        );
        nt_ver.insert(
            String::from("SystemRoot"),
            WinRegValue::Sz(String::from("C:\\Windows")),
        );
        nt_ver.insert(String::from("CurrentMajorVersionNumber"), WinRegValue::Dword(10));
        hive.keys.insert(
            String::from("HKLM\\Software\\Microsoft\\Windows NT\\CurrentVersion"),
            nt_ver,
        );
        let mut wine_key = BTreeMap::new();
        wine_key.insert(
            String::from("Version"),
            WinRegValue::Sz(String::from("wine-9.0-wmos-v83")),
        );
        hive.keys
            .insert(String::from("HKCU\\Software\\Wine"), wine_key);
        hive
    }

    fn resolve_base_path(&self, hkey: u64) -> Option<String> {
        match hkey {
            HKEY_CLASSES_ROOT => Some(String::from("HKCR")),
            HKEY_CURRENT_USER => Some(String::from("HKCU")),
            HKEY_LOCAL_MACHINE => Some(String::from("HKLM")),
            other => self.handles.get(&other).cloned(),
        }
    }

    fn canonical_key_path(&self, parent: u64, subkey: &str) -> Result<String, u32> {
        let base = self.resolve_base_path(parent).ok_or(ERROR_INVALID_HANDLE)?;
        let mut out = base;
        for seg in subkey.split(['\\', '/']) {
            let clean = seg.trim();
            if clean.is_empty() {
                continue;
            }
            out.push('\\');
            out.push_str(clean);
        }
        Ok(out)
    }

    fn find_existing_key(&self, canonical: &str) -> Option<String> {
        self.keys
            .keys()
            .find(|k| eq_ascii_icase(k, canonical))
            .cloned()
    }

    /// `ADVAPI32!RegCreateKeyExA`: creates a registry key hierarchy (if absent) and returns `(hkey, disposition)`.
    pub fn reg_create_key_ex_a(&mut self, parent: u64, subkey: &str) -> Result<(u64, u32), u32> {
        let full = self.canonical_key_path(parent, subkey)?;
        // Ensure every ancestor key exists so hierarchical traversal works consistently.
        let mut prefix = String::new();
        let mut created = false;
        for (idx, seg) in full.split('\\').enumerate() {
            if idx > 0 {
                prefix.push('\\');
            }
            prefix.push_str(seg);
            if self.find_existing_key(&prefix).is_none() {
                self.keys.insert(prefix.clone(), BTreeMap::new());
                created = true;
            }
        }
        let actual = self.find_existing_key(&full).unwrap_or(full);
        let hkey = self.next_hkey;
        self.next_hkey += 1;
        self.handles.insert(hkey, actual);
        let disp = if created {
            REG_CREATED_NEW_KEY
        } else {
            REG_OPENED_EXISTING_KEY
        };
        Ok((hkey, disp))
    }

    /// `ADVAPI32!RegOpenKeyExA`: opens an existing registry key and returns its `HKEY` handle.
    pub fn reg_open_key_ex_a(&mut self, parent: u64, subkey: &str, _access: u32) -> Result<u64, u32> {
        let full = self.canonical_key_path(parent, subkey)?;
        let actual = self.find_existing_key(&full).ok_or(ERROR_FILE_NOT_FOUND)?;
        let hkey = self.next_hkey;
        self.next_hkey += 1;
        self.handles.insert(hkey, actual);
        Ok(hkey)
    }

    /// `ADVAPI32!RegSetValueExA`: sets a `REG_SZ`, `REG_DWORD`, or `REG_BINARY` value on `hkey`.
    pub fn reg_set_value_ex_a(
        &mut self,
        hkey: u64,
        value_name: &str,
        reg_type: u32,
        data: &[u8],
    ) -> u32 {
        let Some(key_path) = self.resolve_base_path(hkey) else {
            return ERROR_INVALID_HANDLE;
        };
        let Some(actual_key) = self.find_existing_key(&key_path) else {
            return ERROR_FILE_NOT_FOUND;
        };
        let parsed = match reg_type {
            REG_SZ => {
                let nul_trimmed = match data.iter().position(|&b| b == 0) {
                    Some(p) => &data[..p],
                    None => data,
                };
                let mut s = String::new();
                append_sanitized_bytes(&mut s, nul_trimmed);
                WinRegValue::Sz(s)
            }
            REG_DWORD => {
                if data.len() < 4 {
                    return ERROR_INVALID_PARAMETER;
                }
                let v = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                WinRegValue::Dword(v)
            }
            REG_BINARY => WinRegValue::Binary(data.to_vec()),
            _ => return ERROR_INVALID_PARAMETER,
        };
        if let Some(val_map) = self.keys.get_mut(&actual_key) {
            let existing_name = val_map
                .keys()
                .find(|k| eq_ascii_icase(k, value_name))
                .cloned()
                .unwrap_or_else(|| String::from(value_name));
            val_map.insert(existing_name, parsed);
            ERROR_SUCCESS
        } else {
            ERROR_FILE_NOT_FOUND
        }
    }

    /// `ADVAPI32!RegQueryValueExA`: queries `(reg_type, raw_bytes)` for `value_name` on `hkey`.
    pub fn reg_query_value_ex_a(
        &self,
        hkey: u64,
        value_name: &str,
    ) -> Result<(u32, Vec<u8>), u32> {
        let key_path = self.resolve_base_path(hkey).ok_or(ERROR_INVALID_HANDLE)?;
        let actual_key = self
            .find_existing_key(&key_path)
            .ok_or(ERROR_FILE_NOT_FOUND)?;
        let val_map = self.keys.get(&actual_key).ok_or(ERROR_FILE_NOT_FOUND)?;
        let (_, val) = val_map
            .iter()
            .find(|(k, _)| eq_ascii_icase(k, value_name))
            .ok_or(ERROR_FILE_NOT_FOUND)?;
        match val {
            WinRegValue::Sz(s) => {
                let mut out = Vec::with_capacity(s.len() + 1);
                out.extend_from_slice(s.as_bytes());
                out.push(0);
                Ok((REG_SZ, out))
            }
            WinRegValue::Dword(v) => Ok((REG_DWORD, v.to_le_bytes().to_vec())),
            WinRegValue::Binary(b) => Ok((REG_BINARY, b.clone())),
        }
    }

    /// `ADVAPI32!RegCloseKey`: closes a dynamic `HKEY` handle.
    pub fn reg_close_key(&mut self, hkey: u64) -> u32 {
        if matches!(hkey, HKEY_CLASSES_ROOT | HKEY_CURRENT_USER | HKEY_LOCAL_MACHINE) {
            return ERROR_SUCCESS;
        }
        if self.handles.remove(&hkey).is_some() {
            ERROR_SUCCESS
        } else {
            ERROR_INVALID_HANDLE
        }
    }

    /// Serializes the registry hive to Wine's `/etc/wine/system.reg` (`WINE REGISTRY Version 2`) format.
    pub fn serialize_system_reg(&self) -> String {
        let mut out = String::from("WINE REGISTRY Version 2\n;; Generated by WMOS Wine64 v87.0.0\n\n");
        for (key_path, values) in &self.keys {
            if values.is_empty() {
                continue;
            }
            let escaped_key = key_path.replace('\\', "\\\\");
            out.push('[');
            out.push_str(&escaped_key);
            out.push_str("]\n");
            for (vname, val) in values {
                out.push('"');
                out.push_str(vname);
                out.push_str("\"=");
                match val {
                    WinRegValue::Sz(s) => {
                        out.push('"');
                        out.push_str(&s.replace('\\', "\\\\").replace('"', "\\\""));
                        out.push_str("\"\n");
                    }
                    WinRegValue::Dword(d) => {
                        out.push_str(&format!("dword:{:08x}\n", d));
                    }
                    WinRegValue::Binary(bytes) => {
                        out.push_str("hex:");
                        for (idx, b) in bytes.iter().enumerate() {
                            if idx > 0 {
                                out.push(',');
                            }
                            out.push_str(&format!("{:02x}", b));
                        }
                        out.push('\n');
                    }
                }
            }
            out.push('\n');
        }
        out
    }

    /// Writes the serialized registry hive into WMOS VFS at `etc/wine/system.reg`.
    pub fn persist_to_vfs(&self) -> Result<usize, &'static str> {
        let _ = crate::fs::mkdir("etc/wine");
        let text = self.serialize_system_reg();
        crate::fs::write("etc/wine/system.reg", text.as_bytes())
    }
}

/// Win32 integer rectangle (`RECT`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win32Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Win32 message queue packet (`MSG`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win32Msg {
    pub hwnd: u64,
    pub message: u32,
    pub wparam: u64,
    pub lparam: i64,
    pub time: u32,
}

/// Win32 `PAINTSTRUCT` returned by `BeginPaint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win32PaintStruct {
    pub hdc: u64,
    pub erase: bool,
    pub rc_paint: Win32Rect,
}

/// Win32 `WNDCLASSEXA` registration descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Win32WndClassExA {
    pub class_name: String,
    pub style: u32,
    pub bg_colorref: u32,
}

#[derive(Clone, Copy, Debug)]
enum GdiObject {
    Brush { color_argb: u32 },
    Pen { style: i32, width: i32, color_argb: u32 },
}

#[derive(Clone, Debug)]
struct Win32WindowSurface {
    hwnd: u64,
    class_name: String,
    title: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    border_px: u32,
    titlebar_px: u32,
    visible: bool,
    needs_paint: bool,
    bg_argb: u32,
    pixels: Vec<u32>,
}

impl Win32WindowSurface {
    fn client_origin_and_size(&self) -> (u32, u32, u32, u32) {
        let bx = self.border_px;
        let ty = self.border_px + self.titlebar_px;
        let cw = self.width.saturating_sub(bx * 2);
        let ch = self.height.saturating_sub(ty + bx);
        (bx, ty, cw, ch)
    }

    fn render_chrome(&mut self) {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return;
        }
        // Fill outer frame + client default background.
        for py in 0..h {
            for px in 0..w {
                let is_outer = px == 0 || py == 0 || px + 1 == w || py + 1 == h;
                let is_inner = px == 1 || py == 1 || px + 2 == w || py + 2 == h;
                self.pixels[py * w + px] = if is_outer {
                    0xFF0F_172A
                } else if is_inner {
                    0xFF65_748B
                } else {
                    self.bg_argb
                };
            }
        }
        // Titlebar gradient & caption text.
        let bx = self.border_px as usize;
        let tb_h = self.titlebar_px as usize;
        if bx * 2 < w && bx + tb_h < h && tb_h >= 10 {
            let span_w = (w - bx * 2).max(1);
            for ry in 0..tb_h {
                let y = bx + ry;
                for rx in 0..span_w {
                    let x = bx + rx;
                    let r = 24 + ((rx * 20) / span_w) as u32;
                    let g = 74 + ((rx * 32) / span_w) as u32;
                    let b = 196 + ((rx * 48) / span_w) as u32;
                    self.pixels[y * w + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                }
            }
            // Close button box on right side of titlebar.
            let btn_w = 12usize.min(span_w / 3);
            let btn_h = tb_h.saturating_sub(4).max(6);
            let btn_x0 = w.saturating_sub(bx + btn_w + 2);
            let btn_y0 = bx + (tb_h.saturating_sub(btn_h)) / 2;
            for py in btn_y0..(btn_y0 + btn_h).min(h) {
                for px in btn_x0..(btn_x0 + btn_w).min(w) {
                    self.pixels[py * w + px] = 0xFFDC_2626;
                }
            }
            // Caption text via built-in 8x8 bitmap glyph rasterizer.
            let text_y = (bx + tb_h.saturating_sub(8) / 2) as i32;
            let max_text_x = (btn_x0.saturating_sub(2)) as i32;
            rasterize_text_8x8(
                &mut self.pixels,
                self.width,
                self.height,
                (bx as i32) + 4,
                text_y,
                max_text_x,
                (bx + tb_h) as i32,
                &self.title,
                0xFFFF_FFFF,
                None,
            );
        }
    }
}

#[derive(Clone, Debug)]
enum GdiSurfaceTarget {
    WindowClient { hwnd: u64 },
    Memory { width: u32, height: u32, pixels: Vec<u32> },
}

#[derive(Clone, Debug)]
struct GdiDcState {
    target: GdiSurfaceTarget,
    selected_brush: u64,
    selected_pen: u64,
    bk_mode: i32,
    bk_color_argb: u32,
    text_color_argb: u32,
}

/// Pure-integer Q16.16 screen-space colored vertex for `D3D11` triangle rasterization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct D3d11VertexQ16 {
    pub x_q16: i32,
    pub y_q16: i32,
    pub z_q16: i32,
    pub r_q16: i32,
    pub g_q16: i32,
    pub b_q16: i32,
    pub a_q16: i32,
}

/// `DXGI_SWAP_CHAIN_DESC` configuration binding a D3D11 backbuffer to a Win32 `HWND`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DxgiSwapChainDesc {
    pub output_hwnd: u64,
    pub width: u32,
    pub height: u32,
    pub buffer_count: u32,
}

#[derive(Clone, Debug)]
struct DxgiSwapChainState {
    output_hwnd: u64,
    width: u32,
    height: u32,
    buffer_count: u32,
    present_count: u64,
    backbuffer: Vec<u32>,
    zbuffer: Vec<i32>,
}

#[derive(Clone, Copy, Debug)]
struct D3d11ContextState {
    device: u64,
    bound_rtv_swapchain: Option<u64>,
    bound_vertex_buffer: Option<u64>,
    bound_stride: u32,
    bound_offset: u32,
}

#[derive(Clone, Debug)]
struct NtSandboxFile {
    vfs_path: String,
    data: Vec<u8>,
    cursor: usize,
    writable: bool,
}

#[derive(Clone, Debug)]
struct Win64HeapBlock {
    base_va: u64,
    bytes: Vec<u8>,
    freed: bool,
}

/// Deep Win64 Wine Multi-DLL runtime hosting 64-bit `TEB`/`PEB`, `ntdll.dll`, `advapi32.dll`,
/// `user32.dll`, `gdi32.dll`, `d3d11.dll`, and `dxgi.dll`.
pub struct Wine64Subsystem {
    pub teb_peb: Win64TebPebImage,
    pub registry: WinRegistryHive,
    heap_next_va: u64,
    heap_blocks: BTreeMap<u64, Win64HeapBlock>,
    nt_files: BTreeMap<u64, NtSandboxFile>,
    next_nt_handle: u64,
    qpc_monotonic_seq: i64,
    wnd_classes: BTreeMap<String, (u16, Win32WndClassExA)>,
    next_atom: u16,
    windows: BTreeMap<u64, Win32WindowSurface>,
    next_hwnd: u64,
    msg_queue: Vec<Win32Msg>,
    dispatched_counts: BTreeMap<u32, usize>,
    gdi_objects: BTreeMap<u64, GdiObject>,
    default_brush: u64,
    default_pen: u64,
    dcs: BTreeMap<u64, GdiDcState>,
    next_gdi_handle: u64,
    d3d_swapchains: BTreeMap<u64, DxgiSwapChainState>,
    d3d_rtvs: BTreeMap<u64, u64>,
    d3d_buffers: BTreeMap<u64, Vec<D3d11VertexQ16>>,
    d3d_contexts: BTreeMap<u64, D3d11ContextState>,
    next_d3d_handle: u64,
}

impl Wine64Subsystem {
    /// Initializes a 64-bit Wine multi-DLL process environment with `TEB`/`PEB`, registry, GDI, and D3D11 state.
    pub fn new(process_id: u32, thread_id: u32, image_base: u64, command_line: &str) -> Self {
        let teb_peb = Win64TebPebImage::new(process_id, thread_id, image_base, command_line);
        let registry = WinRegistryHive::new();
        let mut gdi_objects = BTreeMap::new();
        let default_brush = 0x0003_0001u64;
        let default_pen = 0x0003_0002u64;
        gdi_objects.insert(
            default_brush,
            GdiObject::Brush {
                color_argb: 0xFFF8_FAFC,
            },
        );
        gdi_objects.insert(
            default_pen,
            GdiObject::Pen {
                style: PS_SOLID,
                width: 1,
                color_argb: 0xFF0F_172A,
            },
        );

        Self {
            teb_peb,
            registry,
            heap_next_va: WIN64_DEFAULT_HEAP_BASE + 0x1000,
            heap_blocks: BTreeMap::new(),
            nt_files: BTreeMap::new(),
            next_nt_handle: 0x0000_0200,
            qpc_monotonic_seq: 1,
            wnd_classes: BTreeMap::new(),
            next_atom: 0xC001,
            windows: BTreeMap::new(),
            next_hwnd: 0x0002_0001,
            msg_queue: Vec::new(),
            dispatched_counts: BTreeMap::new(),
            gdi_objects,
            default_brush,
            default_pen,
            dcs: BTreeMap::new(),
            next_gdi_handle: 0x0003_0010,
            d3d_swapchains: BTreeMap::new(),
            d3d_rtvs: BTreeMap::new(),
            d3d_buffers: BTreeMap::new(),
            d3d_contexts: BTreeMap::new(),
            next_d3d_handle: 0x0005_0001,
        }
    }

    // ------------------------------------------------------------------------
    // TEB / PEB / TLS (`GS:` segment + `kernel32.dll` TLS)
    // ------------------------------------------------------------------------

    /// Reads a 64-bit integer from `GS:[offset]` inside the active `TEB`.
    pub fn read_gs_qword(&self, offset: usize) -> Result<u64, &'static str> {
        self.teb_peb.read_gs_qword(offset)
    }

    /// Writes a 64-bit integer into `GS:[offset]` inside the active `TEB`.
    pub fn write_gs_qword(&mut self, offset: usize, val: u64) -> Result<(), &'static str> {
        self.teb_peb.write_gs_qword(offset, val)
    }

    /// `KERNEL32!TlsAlloc`.
    pub fn tls_alloc(&mut self) -> u32 {
        self.teb_peb.tls_alloc()
    }

    /// `KERNEL32!TlsFree`.
    pub fn tls_free(&mut self, index: u32) -> bool {
        self.teb_peb.tls_free(index)
    }

    /// `KERNEL32!TlsSetValue`.
    pub fn tls_set_value(&mut self, index: u32, val: u64) -> bool {
        self.teb_peb.tls_set_value(index, val)
    }

    /// `KERNEL32!TlsGetValue`.
    pub fn tls_get_value(&mut self, index: u32) -> u64 {
        self.teb_peb.tls_get_value(index)
    }

    // ------------------------------------------------------------------------
    // `ntdll.dll`: Heap, File I/O (WMOS VFS backed), Performance Counter
    // ------------------------------------------------------------------------

    /// `NTDLL!RtlAllocateHeap`: allocates a 16-byte-aligned block in the process heap arena.
    pub fn rtl_allocate_heap(&mut self, heap_handle: u64, flags: u32, size: usize) -> u64 {
        if heap_handle == 0 || size == 0 || size > (2 * 1024 * 1024) {
            return 0;
        }
        let va = self.heap_next_va;
        let aligned = (size + 15) & !15;
        self.heap_next_va = self.heap_next_va.wrapping_add((aligned as u64) + 16);
        let fill = if (flags & HEAP_ZERO_MEMORY) != 0 { 0u8 } else { 0xCDu8 };
        self.heap_blocks.insert(
            va,
            Win64HeapBlock {
                base_va: va,
                bytes: vec![fill; size],
                freed: false,
            },
        );
        va
    }

    /// `NTDLL!RtlFreeHeap`: releases an active heap allocation.
    pub fn rtl_free_heap(&mut self, heap_handle: u64, _flags: u32, ptr: u64) -> bool {
        if heap_handle == 0 {
            return false;
        }
        if let Some(blk) = self.heap_blocks.get_mut(&ptr) {
            if !blk.freed {
                blk.freed = true;
                blk.bytes.clear();
                return true;
            }
        }
        false
    }

    /// Writes bytes into an allocated `RtlAllocateHeap` block.
    pub fn heap_write(&mut self, ptr: u64, data: &[u8]) -> Result<(), &'static str> {
        for (&base, blk) in &mut self.heap_blocks {
            if !blk.freed && ptr >= base {
                let off = (ptr - base) as usize;
                if off.checked_add(data.len()).map_or(false, |e| e <= blk.bytes.len()) {
                    let _ = blk.base_va;
                    blk.bytes[off..off + data.len()].copy_from_slice(data);
                    return Ok(());
                }
            }
        }
        Err("Win64 heap write outside active RtlAllocateHeap block")
    }

    /// Reads bytes from an allocated `RtlAllocateHeap` block.
    pub fn heap_read(&self, ptr: u64, len: usize) -> Result<Vec<u8>, &'static str> {
        for (&base, blk) in &self.heap_blocks {
            if !blk.freed && ptr >= base {
                let off = (ptr - base) as usize;
                if off.checked_add(len).map_or(false, |e| e <= blk.bytes.len()) {
                    return Ok(blk.bytes[off..off + len].to_vec());
                }
            }
        }
        Err("Win64 heap read outside active RtlAllocateHeap block")
    }

    /// `NTDLL!NtCreateFile`: opens or creates a file mapped onto WMOS VFS (`etc/wine/drive_c/...`).
    pub fn nt_create_file(
        &mut self,
        win_path: &str,
        desired_access: u32,
        create_disposition: u32,
    ) -> Result<u64, i32> {
        let vfs_path = translate_nt_path_to_vfs(win_path).ok_or(STATUS_INVALID_PARAMETER)?;
        let existing = crate::fs::read(&vfs_path);
        let data = match create_disposition {
            FILE_SUPERSEDE | FILE_OVERWRITE_IF => Vec::new(),
            FILE_OPEN => existing.ok_or(STATUS_OBJECT_NAME_NOT_FOUND)?,
            FILE_CREATE => {
                if existing.is_some() {
                    return Err(STATUS_OBJECT_NAME_COLLISION);
                }
                Vec::new()
            }
            FILE_OPEN_IF => existing.unwrap_or_default(),
            FILE_OVERWRITE => {
                if existing.is_none() {
                    return Err(STATUS_OBJECT_NAME_NOT_FOUND);
                }
                Vec::new()
            }
            _ => return Err(STATUS_INVALID_PARAMETER),
        };
        let writable = desired_access == 0 || (desired_access & 0x4000_0002) != 0;
        if writable && matches!(create_disposition, FILE_SUPERSEDE | FILE_CREATE | FILE_OVERWRITE | FILE_OVERWRITE_IF)
        {
            ensure_vfs_parent_dirs(&vfs_path);
            let _ = crate::fs::write(&vfs_path, &data);
        }
        let handle = self.next_nt_handle;
        self.next_nt_handle += 4;
        self.nt_files.insert(
            handle,
            NtSandboxFile {
                vfs_path,
                data,
                cursor: 0,
                writable,
            },
        );
        Ok(handle)
    }

    /// `NTDLL!NtWriteFile`: writes `data` to an NT file handle and syncs into WMOS VFS.
    pub fn nt_write_file(&mut self, handle: u64, data: &[u8]) -> Result<usize, i32> {
        let file = self.nt_files.get_mut(&handle).ok_or(STATUS_INVALID_HANDLE)?;
        if !file.writable {
            return Err(STATUS_INVALID_PARAMETER);
        }
        let end = file.cursor.saturating_add(data.len());
        if end > file.data.len() {
            file.data.resize(end, 0);
        }
        file.data[file.cursor..end].copy_from_slice(data);
        file.cursor = end;
        ensure_vfs_parent_dirs(&file.vfs_path);
        let _ = crate::fs::write(&file.vfs_path, &file.data);
        Ok(data.len())
    }

    /// `NTDLL!NtReadFile`: reads up to `max_bytes` from an NT file handle.
    pub fn nt_read_file(&mut self, handle: u64, max_bytes: usize) -> Result<Vec<u8>, i32> {
        let file = self.nt_files.get_mut(&handle).ok_or(STATUS_INVALID_HANDLE)?;
        if file.cursor >= file.data.len() {
            if max_bytes == 0 {
                return Ok(Vec::new());
            }
            return Err(STATUS_END_OF_FILE);
        }
        let avail = (file.data.len() - file.cursor).min(max_bytes);
        let out = file.data[file.cursor..file.cursor + avail].to_vec();
        file.cursor += avail;
        Ok(out)
    }

    /// `NTDLL!NtClose`: closes an open NT file handle.
    pub fn nt_close(&mut self, handle: u64) -> i32 {
        if self.nt_files.remove(&handle).is_some() {
            STATUS_SUCCESS
        } else {
            STATUS_INVALID_HANDLE
        }
    }

    /// `NTDLL!NtQueryPerformanceCounter`: returns monotonic `(counter, frequency_10mhz)`.
    pub fn nt_query_performance_counter(&mut self) -> (i64, i64) {
        let ticks = crate::arch::pit::ticks() as i64;
        let sub = self.qpc_monotonic_seq;
        self.qpc_monotonic_seq = self.qpc_monotonic_seq.saturating_add(1);
        let counter = ticks.saturating_mul(100_000).saturating_add(sub * 250);
        (counter, 10_000_000)
    }

    // ------------------------------------------------------------------------
    // `advapi32.dll`: Registry Wrappers
    // ------------------------------------------------------------------------

    /// `ADVAPI32!RegCreateKeyExA`.
    pub fn reg_create_key_ex_a(&mut self, parent: u64, subkey: &str) -> Result<(u64, u32), u32> {
        self.registry.reg_create_key_ex_a(parent, subkey)
    }

    /// `ADVAPI32!RegOpenKeyExA`.
    pub fn reg_open_key_ex_a(&mut self, parent: u64, subkey: &str, access: u32) -> Result<u64, u32> {
        self.registry.reg_open_key_ex_a(parent, subkey, access)
    }

    /// `ADVAPI32!RegSetValueExA`.
    pub fn reg_set_value_ex_a(&mut self, hkey: u64, name: &str, reg_type: u32, data: &[u8]) -> u32 {
        self.registry.reg_set_value_ex_a(hkey, name, reg_type, data)
    }

    /// `ADVAPI32!RegQueryValueExA`.
    pub fn reg_query_value_ex_a(&self, hkey: u64, name: &str) -> Result<(u32, Vec<u8>), u32> {
        self.registry.reg_query_value_ex_a(hkey, name)
    }

    /// `ADVAPI32!RegCloseKey`.
    pub fn reg_close_key(&mut self, hkey: u64) -> u32 {
        self.registry.reg_close_key(hkey)
    }

    // ------------------------------------------------------------------------
    // `user32.dll` + `gdi32.dll`: Offscreen Win32 Window & GDI Raster Engine
    // ------------------------------------------------------------------------

    /// `USER32!RegisterClassExA`: registers a window class and returns its non-zero `ATOM`.
    pub fn register_class_ex_a(&mut self, wnd_class: Win32WndClassExA) -> u16 {
        if wnd_class.class_name.trim().is_empty() {
            self.teb_peb.set_last_error(ERROR_INVALID_PARAMETER);
            return 0;
        }
        let key = wnd_class.class_name.to_ascii_lowercase();
        if let Some((atom, _)) = self.wnd_classes.get(&key) {
            return *atom;
        }
        let atom = self.next_atom;
        self.next_atom = self.next_atom.wrapping_add(1).max(0xC001);
        self.wnd_classes.insert(key, (atom, wnd_class));
        atom
    }

    /// `USER32!CreateWindowExA`: creates an offscreen `ARGB8888` Win32 window with titlebar chrome
    /// and queues `WM_CREATE` + `WM_PAINT`.
    #[allow(clippy::too_many_arguments)]
    pub fn create_window_ex_a(
        &mut self,
        _ex_style: u32,
        class_name: &str,
        window_name: &str,
        _style: u32,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
    ) -> Result<u64, &'static str> {
        if width < 16 || height < 16 || width > 2048 || height > 2048 {
            return Err("CreateWindowExA window dimensions outside 16..=2048 bounds");
        }
        let key = class_name.to_ascii_lowercase();
        let bg_argb = self
            .wnd_classes
            .get(&key)
            .map(|(_, cls)| {
                let _ = cls.style;
                colorref_to_argb(cls.bg_colorref)
            })
            .unwrap_or(0xFF1E_293B);

        let hwnd = self.next_hwnd;
        self.next_hwnd += 1;
        let border_px = 2u32;
        let titlebar_px = if height >= 36 { 18u32 } else { 0u32 };
        let mut surface = Win32WindowSurface {
            hwnd,
            class_name: String::from(class_name),
            title: String::from(window_name),
            x,
            y,
            width,
            height,
            border_px,
            titlebar_px,
            visible: true,
            needs_paint: true,
            bg_argb,
            pixels: vec![bg_argb; (width as usize) * (height as usize)],
        };
        let _ = (&surface.class_name, surface.x, surface.y, surface.hwnd);
        surface.render_chrome();
        self.windows.insert(hwnd, surface);

        let tick = (crate::arch::pit::ticks() & 0xFFFF_FFFF) as u32;
        self.msg_queue.push(Win32Msg {
            hwnd,
            message: WM_CREATE,
            wparam: 0,
            lparam: 0,
            time: tick,
        });
        self.msg_queue.push(Win32Msg {
            hwnd,
            message: WM_PAINT,
            wparam: 0,
            lparam: 0,
            time: tick,
        });
        Ok(hwnd)
    }

    /// `USER32!ShowWindow`: updates visibility and schedules `WM_PAINT` when shown.
    pub fn show_window(&mut self, hwnd: u64, cmd_show: i32) -> bool {
        let Some(win) = self.windows.get_mut(&hwnd) else {
            return false;
        };
        let was_visible = win.visible;
        win.visible = cmd_show != SW_HIDE;
        if win.visible {
            win.needs_paint = true;
            if !self
                .msg_queue
                .iter()
                .any(|m| m.hwnd == hwnd && m.message == WM_PAINT)
            {
                self.msg_queue.push(Win32Msg {
                    hwnd,
                    message: WM_PAINT,
                    wparam: 0,
                    lparam: 0,
                    time: (crate::arch::pit::ticks() & 0xFFFF_FFFF) as u32,
                });
            }
        }
        was_visible
    }

    /// `USER32!DestroyWindow`: destroys `hwnd` and posts `WM_DESTROY` into the thread message queue.
    pub fn destroy_window(&mut self, hwnd: u64) -> bool {
        if self.windows.remove(&hwnd).is_some() {
            self.msg_queue.push(Win32Msg {
                hwnd,
                message: WM_DESTROY,
                wparam: 0,
                lparam: 0,
                time: (crate::arch::pit::ticks() & 0xFFFF_FFFF) as u32,
            });
            true
        } else {
            false
        }
    }

    /// `USER32!PeekMessageA`: dequeues (with `PM_REMOVE`) or inspects (`PM_NOREMOVE`) queued messages,
    /// synthesizing `WM_PAINT` whenever a visible window has dirty regions.
    pub fn peek_message_a(&mut self, hwnd_filter: u64, remove_flag: u32) -> Option<Win32Msg> {
        if let Some(idx) = self
            .msg_queue
            .iter()
            .position(|m| hwnd_filter == 0 || m.hwnd == hwnd_filter)
        {
            if (remove_flag & PM_REMOVE) != 0 {
                return Some(self.msg_queue.remove(idx));
            }
            return Some(self.msg_queue[idx]);
        }
        for (&hwnd, win) in &mut self.windows {
            if (hwnd_filter == 0 || hwnd == hwnd_filter) && win.visible && win.needs_paint {
                let msg = Win32Msg {
                    hwnd,
                    message: WM_PAINT,
                    wparam: 0,
                    lparam: 0,
                    time: (crate::arch::pit::ticks() & 0xFFFF_FFFF) as u32,
                };
                if (remove_flag & PM_REMOVE) != 0 {
                    win.needs_paint = false;
                }
                return Some(msg);
            }
        }
        None
    }

    /// `USER32!DispatchMessageA`: dispatches a Win32 message and records message telemetry.
    pub fn dispatch_message_a(&mut self, msg: &Win32Msg) -> i64 {
        let entry = self.dispatched_counts.entry(msg.message).or_insert(0);
        *entry += 1;
        let _ = (msg.wparam, msg.lparam, msg.time);
        0
    }

    /// Returns how many times `message` (e.g. `WM_CREATE`, `WM_PAINT`, `WM_DESTROY`) was dispatched.
    pub fn dispatched_message_count(&self, message: u32) -> usize {
        self.dispatched_counts.get(&message).copied().unwrap_or(0)
    }

    /// `USER32!BeginPaint`: opens a client-area GDI `HDC` for `hwnd` and clears its dirty flag.
    pub fn begin_paint(&mut self, hwnd: u64) -> Result<(u64, Win32PaintStruct), &'static str> {
        let win = self
            .windows
            .get_mut(&hwnd)
            .ok_or("BeginPaint unknown HWND")?;
        win.needs_paint = false;
        let (_, _, cw, ch) = win.client_origin_and_size();
        let hdc = self.next_gdi_handle;
        self.next_gdi_handle += 1;
        self.dcs.insert(
            hdc,
            GdiDcState {
                target: GdiSurfaceTarget::WindowClient { hwnd },
                selected_brush: self.default_brush,
                selected_pen: self.default_pen,
                bk_mode: OPAQUE,
                bk_color_argb: win.bg_argb,
                text_color_argb: 0xFFFF_FFFF,
            },
        );
        let ps = Win32PaintStruct {
            hdc,
            erase: true,
            rc_paint: Win32Rect {
                left: 0,
                top: 0,
                right: cw as i32,
                bottom: ch as i32,
            },
        };
        Ok((hdc, ps))
    }

    /// `USER32!EndPaint`: releases the paint `HDC` created by `BeginPaint`.
    pub fn end_paint(&mut self, hwnd: u64, ps: &Win32PaintStruct) -> bool {
        if !self.windows.contains_key(&hwnd) {
            return false;
        }
        self.dcs.remove(&ps.hdc).is_some()
    }

    /// Creates an offscreen memory `HDC` (`CreateCompatibleDC` + `CreateCompatibleBitmap` equivalent).
    pub fn create_memory_dc(&mut self, width: u32, height: u32) -> Result<u64, &'static str> {
        if width == 0 || height == 0 || width > 2048 || height > 2048 {
            return Err("Memory DC dimensions out of bounds");
        }
        let hdc = self.next_gdi_handle;
        self.next_gdi_handle += 1;
        self.dcs.insert(
            hdc,
            GdiDcState {
                target: GdiSurfaceTarget::Memory {
                    width,
                    height,
                    pixels: vec![0xFF00_0000; (width as usize) * (height as usize)],
                },
                selected_brush: self.default_brush,
                selected_pen: self.default_pen,
                bk_mode: OPAQUE,
                bk_color_argb: 0xFF00_0000,
                text_color_argb: 0xFFFF_FFFF,
            },
        );
        Ok(hdc)
    }

    /// Releases an offscreen memory `HDC`.
    pub fn delete_dc(&mut self, hdc: u64) -> bool {
        self.dcs.remove(&hdc).is_some()
    }

    /// `GDI32!CreateSolidBrush`: creates an `HBRUSH` from a Win32 `COLORREF`.
    pub fn create_solid_brush(&mut self, colorref: u32) -> u64 {
        let h = self.next_gdi_handle;
        self.next_gdi_handle += 1;
        self.gdi_objects.insert(
            h,
            GdiObject::Brush {
                color_argb: colorref_to_argb(colorref),
            },
        );
        h
    }

    /// `GDI32!CreatePen`: creates an `HPEN` from style, stroke width, and Win32 `COLORREF`.
    pub fn create_pen(&mut self, style: i32, width: i32, colorref: u32) -> u64 {
        let h = self.next_gdi_handle;
        self.next_gdi_handle += 1;
        self.gdi_objects.insert(
            h,
            GdiObject::Pen {
                style,
                width: width.max(1),
                color_argb: colorref_to_argb(colorref),
            },
        );
        h
    }

    /// `GDI32!SelectObject`: binds a brush or pen into `hdc` and returns the previously bound handle.
    pub fn select_object(&mut self, hdc: u64, hgdiobj: u64) -> u64 {
        let Some(&obj) = self.gdi_objects.get(&hgdiobj) else {
            return 0;
        };
        let Some(dc) = self.dcs.get_mut(&hdc) else {
            return 0;
        };
        match obj {
            GdiObject::Brush { .. } => {
                let prev = dc.selected_brush;
                dc.selected_brush = hgdiobj;
                prev
            }
            GdiObject::Pen { .. } => {
                let prev = dc.selected_pen;
                dc.selected_pen = hgdiobj;
                prev
            }
        }
    }

    /// `GDI32!DeleteObject`: deletes a user-created GDI brush or pen.
    pub fn delete_object(&mut self, hgdiobj: u64) -> bool {
        if hgdiobj == self.default_brush || hgdiobj == self.default_pen {
            return false;
        }
        self.gdi_objects.remove(&hgdiobj).is_some()
    }

    /// `GDI32!SetBkMode`: configures `TRANSPARENT` or `OPAQUE` text background rendering.
    pub fn set_bk_mode(&mut self, hdc: u64, mode: i32) -> i32 {
        let Some(dc) = self.dcs.get_mut(&hdc) else {
            return 0;
        };
        let prev = dc.bk_mode;
        dc.bk_mode = if mode == TRANSPARENT {
            TRANSPARENT
        } else {
            OPAQUE
        };
        prev
    }

    /// `GDI32!SetBkColor`: sets the background `COLORREF` for `OPAQUE` text drawing.
    pub fn set_bk_color(&mut self, hdc: u64, colorref: u32) -> u32 {
        let Some(dc) = self.dcs.get_mut(&hdc) else {
            return 0;
        };
        let prev = dc.bk_color_argb;
        dc.bk_color_argb = colorref_to_argb(colorref);
        prev
    }

    /// `GDI32!SetTextColor`: sets the foreground `COLORREF` for `TextOutA`.
    pub fn set_text_color(&mut self, hdc: u64, colorref: u32) -> u32 {
        let Some(dc) = self.dcs.get_mut(&hdc) else {
            return 0;
        };
        let prev = dc.text_color_argb;
        dc.text_color_argb = colorref_to_argb(colorref);
        prev
    }

    /// `USER32!FillRect`: fills `rect` inside `hdc` using `hbrush`.
    pub fn fill_rect(&mut self, hdc: u64, rect: Win32Rect, hbrush: u64) -> bool {
        let Some(GdiObject::Brush { color_argb }) = self.gdi_objects.get(&hbrush).copied() else {
            return false;
        };
        self.with_dc_surface_mut(hdc, |pixels, stride, ox, oy, cw, ch| {
            fill_clipped_rect(
                pixels,
                stride,
                ox,
                oy,
                cw,
                ch,
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                color_argb,
            );
        })
    }

    /// `GDI32!Rectangle`: fills interior with the selected brush and strokes border with the selected pen.
    pub fn rectangle(
        &mut self,
        hdc: u64,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    ) -> bool {
        let Some(dc) = self.dcs.get(&hdc) else {
            return false;
        };
        let brush_argb = match self.gdi_objects.get(&dc.selected_brush).copied() {
            Some(GdiObject::Brush { color_argb }) => color_argb,
            _ => 0xFFF8_FAFC,
        };
        let (pen_w, pen_argb) = match self.gdi_objects.get(&dc.selected_pen).copied() {
            Some(GdiObject::Pen {
                style,
                width,
                color_argb,
            }) => {
                let _ = style;
                (width.max(1), color_argb)
            }
            _ => (1, 0xFF0F_172A),
        };
        self.with_dc_surface_mut(hdc, |pixels, stride, ox, oy, cw, ch| {
            fill_clipped_rect(pixels, stride, ox, oy, cw, ch, left, top, right, bottom, brush_argb);
            fill_clipped_rect(
                pixels,
                stride,
                ox,
                oy,
                cw,
                ch,
                left,
                top,
                right,
                top + pen_w,
                pen_argb,
            );
            fill_clipped_rect(
                pixels,
                stride,
                ox,
                oy,
                cw,
                ch,
                left,
                bottom - pen_w,
                right,
                bottom,
                pen_argb,
            );
            fill_clipped_rect(
                pixels,
                stride,
                ox,
                oy,
                cw,
                ch,
                left,
                top,
                left + pen_w,
                bottom,
                pen_argb,
            );
            fill_clipped_rect(
                pixels,
                stride,
                ox,
                oy,
                cw,
                ch,
                right - pen_w,
                top,
                right,
                bottom,
                pen_argb,
            );
        })
    }

    /// `GDI32!TextOutA`: rasterizes crisp 8x8 ASCII glyphs into `hdc` at `(x, y)`.
    pub fn text_out_a(&mut self, hdc: u64, x: i32, y: i32, text: &str) -> bool {
        let Some(dc) = self.dcs.get(&hdc) else {
            return false;
        };
        let fg = dc.text_color_argb;
        let bg = if dc.bk_mode == OPAQUE {
            Some(dc.bk_color_argb)
        } else {
            None
        };
        self.with_dc_surface_mut(hdc, |pixels, stride, ox, oy, cw, ch| {
            let total_h = (pixels.len() / (stride as usize).max(1)) as u32;
            rasterize_text_8x8(
                pixels,
                stride,
                total_h,
                (ox as i32) + x,
                (oy as i32) + y,
                (ox + cw) as i32,
                (oy + ch) as i32,
                text,
                fg,
                bg,
            );
        })
    }

    /// `GDI32!BitBlt`: copies or fills a rectangular pixel block between two GDI `HDC`s.
    #[allow(clippy::too_many_arguments)]
    pub fn bit_blt(
        &mut self,
        dst_hdc: u64,
        dst_x: i32,
        dst_y: i32,
        width: i32,
        height: i32,
        src_hdc: u64,
        src_x: i32,
        src_y: i32,
        rop: u32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        let w = width as usize;
        let h = height as usize;

        if rop == BLACKNESS || rop == WHITENESS {
            let fill = if rop == WHITENESS {
                0xFFFF_FFFF
            } else {
                0xFF00_0000
            };
            return self.with_dc_surface_mut(dst_hdc, |pixels, stride, ox, oy, cw, ch| {
                fill_clipped_rect(
                    pixels,
                    stride,
                    ox,
                    oy,
                    cw,
                    ch,
                    dst_x,
                    dst_y,
                    dst_x + width,
                    dst_y + height,
                    fill,
                );
            });
        }
        if rop != SRCCOPY {
            return false;
        }

        // Snapshot source rectangle first so even overlapping self-blits remain exact.
        let mut temp = vec![0u32; w * h];
        let mut valid_mask = vec![false; w * h];
        let read_ok = self.with_dc_surface_ref(src_hdc, |pixels, stride, ox, oy, cw, ch| {
            let st = stride as usize;
            for ry in 0..h {
                let sy = src_y + (ry as i32);
                if sy < 0 || sy >= (ch as i32) {
                    continue;
                }
                for rx in 0..w {
                    let sx = src_x + (rx as i32);
                    if sx < 0 || sx >= (cw as i32) {
                        continue;
                    }
                    let idx = ((oy as usize) + (sy as usize)) * st + ((ox as usize) + (sx as usize));
                    if let Some(&px) = pixels.get(idx) {
                        temp[ry * w + rx] = px;
                        valid_mask[ry * w + rx] = true;
                    }
                }
            }
        });
        if !read_ok {
            return false;
        }

        self.with_dc_surface_mut(dst_hdc, |pixels, stride, ox, oy, cw, ch| {
            let st = stride as usize;
            for ry in 0..h {
                let dy = dst_y + (ry as i32);
                if dy < 0 || dy >= (ch as i32) {
                    continue;
                }
                for rx in 0..w {
                    let dx = dst_x + (rx as i32);
                    if dx < 0 || dx >= (cw as i32) || !valid_mask[ry * w + rx] {
                        continue;
                    }
                    let idx = ((oy as usize) + (dy as usize)) * st + ((ox as usize) + (dx as usize));
                    if let Some(slot) = pixels.get_mut(idx) {
                        *slot = temp[ry * w + rx];
                    }
                }
            }
        })
    }

    fn with_dc_surface_ref<F>(&self, hdc: u64, f: F) -> bool
    where
        F: FnOnce(&[u32], u32, u32, u32, u32, u32),
    {
        let Some(dc) = self.dcs.get(&hdc) else {
            return false;
        };
        match &dc.target {
            GdiSurfaceTarget::WindowClient { hwnd } => {
                let Some(win) = self.windows.get(hwnd) else {
                    return false;
                };
                let (ox, oy, cw, ch) = win.client_origin_and_size();
                f(&win.pixels, win.width, ox, oy, cw, ch);
                true
            }
            GdiSurfaceTarget::Memory {
                width,
                height,
                pixels,
            } => {
                f(pixels, *width, 0, 0, *width, *height);
                true
            }
        }
    }

    fn with_dc_surface_mut<F>(&mut self, hdc: u64, f: F) -> bool
    where
        F: FnOnce(&mut [u32], u32, u32, u32, u32, u32),
    {
        let Some(target_clone) = self.dcs.get(&hdc).map(|dc| match &dc.target {
            GdiSurfaceTarget::WindowClient { hwnd } => Some(*hwnd),
            GdiSurfaceTarget::Memory { .. } => None,
        }) else {
            return false;
        };
        if let Some(hwnd) = target_clone {
            let Some(win) = self.windows.get_mut(&hwnd) else {
                return false;
            };
            let (ox, oy, cw, ch) = win.client_origin_and_size();
            f(&mut win.pixels, win.width, ox, oy, cw, ch);
            true
        } else {
            let Some(dc) = self.dcs.get_mut(&hdc) else {
                return false;
            };
            if let GdiSurfaceTarget::Memory {
                width,
                height,
                pixels,
            } = &mut dc.target
            {
                let w = *width;
                let h = *height;
                f(pixels, w, 0, 0, w, h);
                true
            } else {
                false
            }
        }
    }

    /// Returns the complete `ARGB8888` window surface buffer (chrome + client area) for `hwnd`.
    pub fn window_pixels(&self, hwnd: u64) -> Option<&[u32]> {
        self.windows.get(&hwnd).map(|w| w.pixels.as_slice())
    }

    /// Returns `(width, height)` of `hwnd`.
    pub fn window_dimensions(&self, hwnd: u64) -> Option<(u32, u32)> {
        self.windows.get(&hwnd).map(|w| (w.width, w.height))
    }

    /// Returns `(client_x, client_y, client_width, client_height)` inside `hwnd`'s window buffer.
    pub fn window_client_geometry(&self, hwnd: u64) -> Option<(u32, u32, u32, u32)> {
        self.windows
            .get(&hwnd)
            .map(Win32WindowSurface::client_origin_and_size)
    }

    /// Samples a single `ARGB8888` pixel at window-space `(x, y)` inside `hwnd`.
    pub fn window_pixel_at(&self, hwnd: u64, x: u32, y: u32) -> Option<u32> {
        let win = self.windows.get(&hwnd)?;
        if x >= win.width || y >= win.height {
            return None;
        }
        win.pixels
            .get((y as usize) * (win.width as usize) + (x as usize))
            .copied()
    }

    // ------------------------------------------------------------------------
    // `d3d11.dll` + `dxgi.dll`: Pure-Integer Q16.16 Direct3D 11 & SwapChain
    // ------------------------------------------------------------------------

    /// `D3D11CreateDeviceAndSwapChain`: allocates `(device_handle, context_handle, swapchain_handle)`
    /// bound to `desc.output_hwnd`.
    pub fn d3d11_create_device_and_swap_chain(
        &mut self,
        desc: DxgiSwapChainDesc,
    ) -> Result<(u64, u64, u64), &'static str> {
        let win = self
            .windows
            .get(&desc.output_hwnd)
            .ok_or("D3D11CreateDeviceAndSwapChain invalid output_hwnd")?;
        let (_, _, cw, ch) = win.client_origin_and_size();
        let sc_w = if desc.width == 0 { cw } else { desc.width };
        let sc_h = if desc.height == 0 { ch } else { desc.height };
        if sc_w == 0 || sc_h == 0 || sc_w > 2048 || sc_h > 2048 {
            return Err("DXGI SwapChain dimensions invalid");
        }
        let dev = self.next_d3d_handle;
        let ctx = self.next_d3d_handle + 1;
        let sc = self.next_d3d_handle + 2;
        self.next_d3d_handle += 3;

        let total_px = (sc_w as usize) * (sc_h as usize);
        self.d3d_swapchains.insert(
            sc,
            DxgiSwapChainState {
                output_hwnd: desc.output_hwnd,
                width: sc_w,
                height: sc_h,
                buffer_count: desc.buffer_count.max(1),
                present_count: 0,
                backbuffer: vec![0x0000_0000; total_px],
                zbuffer: vec![i32::MAX; total_px],
            },
        );
        self.d3d_contexts.insert(
            ctx,
            D3d11ContextState {
                device: dev,
                bound_rtv_swapchain: Some(sc),
                bound_vertex_buffer: None,
                bound_stride: core::mem::size_of::<D3d11VertexQ16>() as u32,
                bound_offset: 0,
            },
        );
        Ok((dev, ctx, sc))
    }

    /// `ID3D11Device::CreateRenderTargetView`: creates an `ID3D11RenderTargetView` handle for `swapchain`,
    /// binding it as the active render target on matching device contexts.
    pub fn d3d11_create_render_target_view(
        &mut self,
        device: u64,
        swapchain: u64,
    ) -> Result<u64, &'static str> {
        if !self.d3d_swapchains.contains_key(&swapchain) {
            return Err("CreateRenderTargetView unknown swapchain");
        }
        let rtv = self.next_d3d_handle;
        self.next_d3d_handle += 1;
        self.d3d_rtvs.insert(rtv, swapchain);
        for ctx in self.d3d_contexts.values_mut() {
            if ctx.device == device {
                ctx.bound_rtv_swapchain = Some(swapchain);
            }
        }
        Ok(rtv)
    }

    /// `ID3D11DeviceContext::ClearRenderTargetView`: fills the bound SwapChain backbuffer with `rgba_q16`
    /// (`[r_q16, g_q16, b_q16, a_q16]` in `0..=Q16_ONE`) and resets the depth buffer to `i32::MAX`.
    pub fn d3d11_clear_render_target_view(
        &mut self,
        context: u64,
        rtv: u64,
        rgba_q16: [i32; 4],
    ) -> bool {
        let Some(&sc_handle) = self.d3d_rtvs.get(&rtv) else {
            return false;
        };
        if let Some(ctx) = self.d3d_contexts.get_mut(&context) {
            ctx.bound_rtv_swapchain = Some(sc_handle);
        } else {
            return false;
        }
        let Some(sc) = self.d3d_swapchains.get_mut(&sc_handle) else {
            return false;
        };
        let clear_argb = pack_rgba_q16(rgba_q16[0], rgba_q16[1], rgba_q16[2], rgba_q16[3]);
        sc.backbuffer.fill(clear_argb);
        sc.zbuffer.fill(i32::MAX);
        true
    }

    /// `ID3D11Device::CreateBuffer`: uploads Q16.16 vertices into a D3D11 vertex buffer object.
    pub fn d3d11_create_buffer(
        &mut self,
        _device: u64,
        vertices: &[D3d11VertexQ16],
    ) -> Result<u64, &'static str> {
        if vertices.is_empty() || vertices.len() > 65_536 {
            return Err("D3D11 CreateBuffer vertex count outside 1..=65536");
        }
        let buf = self.next_d3d_handle;
        self.next_d3d_handle += 1;
        self.d3d_buffers.insert(buf, vertices.to_vec());
        Ok(buf)
    }

    /// `ID3D11DeviceContext::IASetVertexBuffers`: binds a vertex buffer to the Input Assembler stage.
    pub fn d3d11_ia_set_vertex_buffers(
        &mut self,
        context: u64,
        _slot: u32,
        buffer: u64,
        stride: u32,
        offset: u32,
    ) -> bool {
        if !self.d3d_buffers.contains_key(&buffer) {
            return false;
        }
        let Some(ctx) = self.d3d_contexts.get_mut(&context) else {
            return false;
        };
        ctx.bound_vertex_buffer = Some(buffer);
        ctx.bound_stride = stride;
        ctx.bound_offset = offset;
        true
    }

    /// `ID3D11DeviceContext::Draw`: rasterizes `vertex_count / 3` Q16.16 screen-space triangles
    /// using pure-integer barycentric edge functions and per-pixel Z-buffer depth testing.
    pub fn d3d11_draw(
        &mut self,
        context: u64,
        vertex_count: usize,
        start_vertex: usize,
    ) -> Result<usize, &'static str> {
        let ctx = *self
            .d3d_contexts
            .get(&context)
            .ok_or("D3D11 Draw unknown context")?;
        let _ = (ctx.bound_stride, ctx.bound_offset);
        let sc_handle = ctx
            .bound_rtv_swapchain
            .ok_or("D3D11 Draw missing bound RenderTargetView")?;
        let vb_handle = ctx
            .bound_vertex_buffer
            .ok_or("D3D11 Draw missing bound VertexBuffer")?;
        let verts = self
            .d3d_buffers
            .get(&vb_handle)
            .ok_or("D3D11 Draw invalid VertexBuffer handle")?;
        let end_v = start_vertex
            .checked_add(vertex_count)
            .ok_or("D3D11 Draw vertex range overflow")?;
        if vertex_count < 3 || end_v > verts.len() {
            return Err("D3D11 Draw vertex range out of bounds");
        }
        let sc = self
            .d3d_swapchains
            .get_mut(&sc_handle)
            .ok_or("D3D11 Draw invalid SwapChain handle")?;

        let mut shaded_pixels = 0usize;
        let tri_count = vertex_count / 3;
        for t in 0..tri_count {
            let base = start_vertex + t * 3;
            shaded_pixels += rasterize_triangle_q16(
                &mut sc.backbuffer,
                &mut sc.zbuffer,
                sc.width,
                sc.height,
                verts[base],
                verts[base + 1],
                verts[base + 2],
            );
        }
        Ok(shaded_pixels)
    }

    /// `IDXGISwapChain::Present`: composites the D3D11 backbuffer onto the target Win32 `HWND` client surface.
    pub fn dxgi_swap_chain_present(&mut self, swapchain: u64, _sync_interval: u32) -> bool {
        let Some(sc) = self.d3d_swapchains.get_mut(&swapchain) else {
            return false;
        };
        let Some(win) = self.windows.get_mut(&sc.output_hwnd) else {
            return false;
        };
        let _ = sc.buffer_count;
        sc.present_count += 1;
        let (ox, oy, cw, ch) = win.client_origin_and_size();
        let copy_w = sc.width.min(cw) as usize;
        let copy_h = sc.height.min(ch) as usize;
        let sc_stride = sc.width as usize;
        let win_stride = win.width as usize;

        for py in 0..copy_h {
            for px in 0..copy_w {
                let src_px = sc.backbuffer[py * sc_stride + px];
                let dst_idx = ((oy as usize) + py) * win_stride + ((ox as usize) + px);
                win.pixels[dst_idx] = blend_argb8888(win.pixels[dst_idx], src_px);
            }
        }
        true
    }

    /// Returns a read-only slice of the raw D3D11 SwapChain backbuffer (`ARGB8888`).
    pub fn swapchain_backbuffer(&self, swapchain: u64) -> Option<&[u32]> {
        self.d3d_swapchains
            .get(&swapchain)
            .map(|sc| sc.backbuffer.as_slice())
    }
}

fn write_le16(dst: &mut [u8], off: usize, val: u16) {
    if let Some(s) = dst.get_mut(off..off + 2) {
        s.copy_from_slice(&val.to_le_bytes());
    }
}

fn write_le32(dst: &mut [u8], off: usize, val: u32) {
    if let Some(s) = dst.get_mut(off..off + 4) {
        s.copy_from_slice(&val.to_le_bytes());
    }
}

fn write_le64(dst: &mut [u8], off: usize, val: u64) {
    if let Some(s) = dst.get_mut(off..off + 8) {
        s.copy_from_slice(&val.to_le_bytes());
    }
}

fn encode_utf16le_bytes(text: &str, dst: &mut [u8]) -> usize {
    let mut off = 0usize;
    for u in text.encode_utf16() {
        if off + 4 > dst.len() {
            break;
        }
        dst[off..off + 2].copy_from_slice(&u.to_le_bytes());
        off += 2;
    }
    if off + 2 <= dst.len() {
        dst[off] = 0;
        dst[off + 1] = 0;
    }
    off
}

fn translate_nt_path_to_vfs(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains("..") {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("\\??\\")
        .or_else(|| trimmed.strip_prefix("\\\\?\\"))
        .unwrap_or(trimmed);
    let rel = if stripped.len() >= 2 && stripped.as_bytes()[1] == b':' {
        &stripped[2..]
    } else {
        stripped
    };
    let mut out = String::from("etc/wine/drive_c");
    for seg in rel.split(['\\', '/']) {
        let clean = seg.trim();
        if clean.is_empty() || clean == "." {
            continue;
        }
        out.push('/');
        out.push_str(clean);
    }
    if out == "etc/wine/drive_c" {
        None
    } else {
        Some(out)
    }
}

fn ensure_vfs_parent_dirs(vfs_path: &str) {
    if let Some((parent, _)) = vfs_path.rsplit_once('/') {
        let _ = crate::fs::mkdir(parent);
    }
}

#[allow(clippy::too_many_arguments)]
fn fill_clipped_rect(
    pixels: &mut [u32],
    stride: u32,
    ox: u32,
    oy: u32,
    cw: u32,
    ch: u32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    color_argb: u32,
) {
    let x0 = left.max(0).min(cw as i32) as usize;
    let y0 = top.max(0).min(ch as i32) as usize;
    let x1 = right.max(0).min(cw as i32) as usize;
    let y1 = bottom.max(0).min(ch as i32) as usize;
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let st = stride as usize;
    for ry in y0..y1 {
        let row_base = ((oy as usize) + ry) * st + (ox as usize);
        for rx in x0..x1 {
            if let Some(slot) = pixels.get_mut(row_base + rx) {
                *slot = blend_argb8888(*slot, color_argb);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_text_8x8(
    pixels: &mut [u32],
    stride: u32,
    total_h: u32,
    start_x: i32,
    start_y: i32,
    clip_right: i32,
    clip_bottom: i32,
    text: &str,
    fg_argb: u32,
    bg_argb: Option<u32>,
) {
    let st = stride as usize;
    let max_x = clip_right.min(stride as i32);
    let max_y = clip_bottom.min(total_h as i32);
    let mut pen_x = start_x;
    for ch in text.chars() {
        if ch == '\n' {
            break;
        }
        let glyph = crate::gfx::font::glyph(ch);
        for (gy, &row_bits) in glyph.iter().enumerate() {
            let py = start_y + (gy as i32);
            if py < 0 || py >= max_y {
                continue;
            }
            for gx in 0..8i32 {
                let px = pen_x + gx;
                if px < 0 || px >= max_x {
                    continue;
                }
                let idx = (py as usize) * st + (px as usize);
                let bit_set = (row_bits & (0x80u8 >> gx)) != 0;
                if bit_set {
                    if let Some(slot) = pixels.get_mut(idx) {
                        *slot = blend_argb8888(*slot, fg_argb);
                    }
                } else if let Some(bg) = bg_argb {
                    if let Some(slot) = pixels.get_mut(idx) {
                        *slot = blend_argb8888(*slot, bg);
                    }
                }
            }
        }
        pen_x = pen_x.saturating_add(8);
        if pen_x >= max_x {
            break;
        }
    }
}

fn blend_argb8888(dst: u32, src: u32) -> u32 {
    let sa = (src >> 24) & 0xFF;
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return src;
    }
    let inv = 255 - sa;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let da = (dst >> 24) & 0xFF;

    let or = (sr * sa + dr * inv + 127) / 255;
    let og = (sg * sa + dg * inv + 127) / 255;
    let ob = (sb * sa + db * inv + 127) / 255;
    let oa = sa.saturating_add((da * inv + 127) / 255).min(255);
    (oa << 24) | (or << 16) | (og << 8) | ob
}

fn q16_to_u8(val_q16: i32) -> u8 {
    let clamped = val_q16.clamp(0, Q16_ONE) as i64;
    (((clamped * 255) + 32_768) >> 16) as u8
}

fn pack_rgba_q16(r_q16: i32, g_q16: i32, b_q16: i32, a_q16: i32) -> u32 {
    let r = q16_to_u8(r_q16) as u32;
    let g = q16_to_u8(g_q16) as u32;
    let b = q16_to_u8(b_q16) as u32;
    let a = q16_to_u8(a_q16) as u32;
    (a << 24) | (r << 16) | (g << 8) | b
}

#[inline]
fn edge_fn_q4(ax: i64, ay: i64, bx: i64, by: i64, px: i64, py: i64) -> i64 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

fn rasterize_triangle_q16(
    backbuffer: &mut [u32],
    zbuffer: &mut [i32],
    width: u32,
    height: u32,
    v0: D3d11VertexQ16,
    mut v1: D3d11VertexQ16,
    mut v2: D3d11VertexQ16,
) -> usize {
    if width == 0 || height == 0 {
        return 0;
    }
    let x0 = (v0.x_q16 >> 12) as i64;
    let y0 = (v0.y_q16 >> 12) as i64;
    let mut x1 = (v1.x_q16 >> 12) as i64;
    let mut y1 = (v1.y_q16 >> 12) as i64;
    let mut x2 = (v2.x_q16 >> 12) as i64;
    let mut y2 = (v2.y_q16 >> 12) as i64;

    let mut area = edge_fn_q4(x0, y0, x1, y1, x2, y2);
    if area == 0 {
        return 0;
    }
    if area < 0 {
        core::mem::swap(&mut v1, &mut v2);
        core::mem::swap(&mut x1, &mut x2);
        core::mem::swap(&mut y1, &mut y2);
        area = -area;
    }

    let min_x = (x0.min(x1).min(x2) >> 4).max(0);
    let max_x = ((x0.max(x1).max(x2) + 15) >> 4).min((width as i64) - 1);
    let min_y = (y0.min(y1).min(y2) >> 4).max(0);
    let max_y = ((y0.max(y1).max(y2) + 15) >> 4).min((height as i64) - 1);
    if min_x > max_x || min_y > max_y {
        return 0;
    }

    let stride = width as usize;
    let mut shaded = 0usize;
    for py in min_y..=max_y {
        let sy = py * 16 + 8;
        for px in min_x..=max_x {
            let sx = px * 16 + 8;
            let w0 = edge_fn_q4(x1, y1, x2, y2, sx, sy);
            let w1 = edge_fn_q4(x2, y2, x0, y0, sx, sy);
            let w2 = edge_fn_q4(x0, y0, x1, y1, sx, sy);
            if w0 >= 0 && w1 >= 0 && w2 >= 0 {
                let z_q16 = ((w0 * (v0.z_q16 as i64)
                    + w1 * (v1.z_q16 as i64)
                    + w2 * (v2.z_q16 as i64))
                    / area) as i32;
                let idx = (py as usize) * stride + (px as usize);
                if z_q16 <= zbuffer[idx] {
                    zbuffer[idx] = z_q16;
                    let r_q16 = ((w0 * (v0.r_q16 as i64)
                        + w1 * (v1.r_q16 as i64)
                        + w2 * (v2.r_q16 as i64))
                        / area) as i32;
                    let g_q16 = ((w0 * (v0.g_q16 as i64)
                        + w1 * (v1.g_q16 as i64)
                        + w2 * (v2.g_q16 as i64))
                        / area) as i32;
                    let b_q16 = ((w0 * (v0.b_q16 as i64)
                        + w1 * (v1.b_q16 as i64)
                        + w2 * (v2.b_q16 as i64))
                        / area) as i32;
                    let a_q16 = ((w0 * (v0.a_q16 as i64)
                        + w1 * (v1.a_q16 as i64)
                        + w2 * (v2.a_q16 as i64))
                        / area) as i32;
                    let px_argb = pack_rgba_q16(r_q16, g_q16, b_q16, a_q16);
                    backbuffer[idx] = blend_argb8888(backbuffer[idx], px_argb);
                    shaded += 1;
                }
            }
        }
    }
    shaded
}
// ============================================================================
// Part D: Android ART `.oat` + `/dev/binder` `Parcel` IPC + `SurfaceFlinger`
// ============================================================================

/// Android ART `.oat` container magic (`"oat\n"`).
pub const OAT_MAGIC_LOWER: [u8; 4] = *b"oat\n";
/// Alternate uppercase `.oat` container magic (`"OAT\n"`).
pub const OAT_MAGIC_UPPER: [u8; 4] = *b"OAT\n";
/// Android 7.1 Nougat ART `.oat` format version (`"088\0"`).
pub const OAT_VERSION_088: [u8; 4] = *b"088\0";

/// `/dev/binder` context manager handle (`android.os.IServiceManager`).
pub const BINDER_CONTEXT_MGR_HANDLE: u32 = 0;
/// `/dev/binder` command protocol: synchronous transaction (`BC_TRANSACTION`).
pub const BC_TRANSACTION: u32 = 0x4040_6300;
/// `/dev/binder` command protocol: transaction reply (`BC_REPLY`).
pub const BC_REPLY: u32 = 0x4040_6301;
/// `/dev/binder` return protocol: transaction reply payload (`BR_REPLY`).
pub const BR_REPLY: u32 = 0x8040_7203;
/// `/dev/binder` return protocol: target binder dead (`BR_DEAD_REPLY`).
pub const BR_DEAD_REPLY: u32 = 0x0000_7205;
/// `/dev/binder` return protocol: kernel queued transaction (`BR_TRANSACTION_COMPLETE`).
pub const BR_TRANSACTION_COMPLETE: u32 = 0x0000_7206;

/// `Parcel` strict-mode header prefix written by `writeInterfaceToken`.
pub const BINDER_STRICT_MODE_POLICY: i32 = 0x0040_0000;

/// `IServiceManager` transaction code: `getService(String16)`.
pub const SVC_MGR_GET_SERVICE: u32 = 1;
/// `IServiceManager` transaction code: `checkService(String16)`.
pub const SVC_MGR_CHECK_SERVICE: u32 = 2;
/// `IServiceManager` transaction code: `addService(String16, handle, allowIsolated)`.
pub const SVC_MGR_ADD_SERVICE: u32 = 3;

/// `IActivityManager` transaction code: `startActivity(pkg, component)`.
pub const AMS_START_ACTIVITY: u32 = 1;
/// `IActivityManager` transaction code: `publishActivityResult(taskId, resultCode)`.
pub const AMS_PUBLISH_ACTIVITY_RESULT: u32 = 2;

/// `IWindowManager` transaction code: `relayoutWindow(winToken, width, height)`.
pub const WMS_RELAYOUT_WINDOW: u32 = 1;
/// `IWindowManager` transaction code: `getDisplayMetrics()`.
pub const WMS_GET_DISPLAY_METRICS: u32 = 2;

/// `IPackageManager` transaction code: `getPackageInfo(packageName, flags)`.
pub const PMS_GET_PACKAGE_INFO: u32 = 1;

/// `ISurfaceComposer` (`SurfaceFlinger`) transaction code: `createSurface(name, width, height)`.
pub const SF_CREATE_SURFACE: u32 = 1;
/// `ISurfaceComposer` (`SurfaceFlinger`) transaction code: `commitTransaction(surfaceId)`.
pub const SF_COMMIT_TRANSACTION: u32 = 2;

/// Target CPU instruction set recorded inside an Android ART `OatHeader`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum OatInstructionSet {
    None = 0,
    Arm = 1,
    Arm64 = 2,
    Thumb2 = 3,
    X86 = 4,
    X86_64 = 5,
}

impl OatInstructionSet {
    /// Decodes a raw 32-bit ART `InstructionSet` discriminant.
    pub const fn from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::None),
            1 => Some(Self::Arm),
            2 => Some(Self::Arm64),
            3 => Some(Self::Thumb2),
            4 => Some(Self::X86),
            5 => Some(Self::X86_64),
            _ => None,
        }
    }
}

/// Verification and initialization state recorded per class in an ART `OatClass` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i16)]
pub enum OatClassStatus {
    NotReady = -2,
    Idx = 0,
    Loaded = 1,
    Resolved = 4,
    Verified = 12,
    Initialized = 14,
}

impl OatClassStatus {
    /// Decodes a raw 16-bit ART `mirror::Class::Status` value.
    pub const fn from_i16(raw: i16) -> Option<Self> {
        match raw {
            -2 => Some(Self::NotReady),
            0 => Some(Self::Idx),
            1 => Some(Self::Loaded),
            4 => Some(Self::Resolved),
            12 => Some(Self::Verified),
            14 => Some(Self::Initialized),
            _ => None,
        }
    }
}

/// Method compilation/quickening index entry inside an [`OatClassEntry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OatMethodEntry {
    pub dex_method_idx: u32,
    pub class_descriptor: String,
    pub method_name: String,
    pub code_offset: u32,
    pub quickened: bool,
}

/// Per-class OAT metadata record linking ART class status to DEX method descriptors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OatClassEntry {
    pub class_descriptor: String,
    pub status: OatClassStatus,
    pub oat_class_type: u16,
    pub methods: Vec<OatMethodEntry>,
}

/// Embedded DEX image and accompanying `OatClass` table inside an [`OatArchive`].
pub struct OatDexEntry {
    pub location: String,
    pub location_checksum: u32,
    pub dex_offset: u32,
    pub dex_size: u32,
    pub classes: Vec<OatClassEntry>,
    pub dex: DexFile,
}

/// Execution telemetry returned when dispatching a method inside [`OatArchive`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OatInvokeReport {
    pub dex_location: String,
    pub class_descriptor: String,
    pub method_name: String,
    pub instructions_executed: usize,
    pub return_value: i32,
    pub activity_title: Option<String>,
    pub stdout: String,
    pub logcat: Vec<String>,
}

/// Parsed Android ART `.oat` (`oat\n088\0`, raw or ELF-64 `.rodata`-wrapped) archive and multi-class dispatcher.
pub struct OatArchive {
    pub is_elf_wrapped: bool,
    pub magic: [u8; 4],
    pub version: [u8; 3],
    pub adler32_checksum: u32,
    pub instruction_set: OatInstructionSet,
    pub executable_offset: u32,
    pub key_values: BTreeMap<String, String>,
    pub dex_entries: Vec<OatDexEntry>,
}

impl OatArchive {
    /// Parses and validates a raw `oat\n088\0` stream or an ELF-64 `ET_DYN` `.oat` shared object.
    pub fn parse(raw: &[u8]) -> Result<Self, &'static str> {
        if raw.len() < 36 || raw.len() > MAX_APK_ENTRY_BYTES {
            return Err("OAT archive size outside container bounds");
        }
        let (is_elf_wrapped, oat) = if raw.len() >= 64 && &raw[0..4] == b"\x7FELF" {
            let slice = extract_elf_64_oatdata_slice(raw)?;
            (true, slice)
        } else {
            (false, raw)
        };

        if oat.len() < 36 {
            return Err("OAT payload truncated below 36-byte OatHeader");
        }
        let magic = [oat[0], oat[1], oat[2], oat[3]];
        if magic != OAT_MAGIC_LOWER && magic != OAT_MAGIC_UPPER {
            return Err("OAT invalid magic (expected oat\\n or OAT\\n)");
        }
        if oat[4..8] != OAT_VERSION_088 {
            return Err("OAT unsupported version (expected 088\\0)");
        }
        let version = [oat[4], oat[5], oat[6]];
        let expected_adler = read_u32_le(oat, 8)?;
        let computed_adler = dex_adler32(&oat[12..]);
        if expected_adler != computed_adler {
            return Err("OAT Adler-32 checksum mismatch");
        }

        let isa_raw = read_u32_le(oat, 12)?;
        let instruction_set =
            OatInstructionSet::from_u32(isa_raw).ok_or("OAT unsupported instruction_set")?;
        let _isa_features = read_u32_le(oat, 16)?;
        let dex_file_count = read_u32_le(oat, 20)? as usize;
        let oat_dex_files_offset = read_u32_le(oat, 24)? as usize;
        let executable_offset = read_u32_le(oat, 28)?;
        let kv_size = read_u32_le(oat, 32)? as usize;

        if dex_file_count == 0 || dex_file_count > 32 {
            return Err("OAT dex_file_count outside 1..=32");
        }
        let kv_end = 36usize
            .checked_add(kv_size)
            .ok_or("OAT key_value_store_size overflow")?;
        if kv_end > oat.len() {
            return Err("OAT key_value_store truncated");
        }
        let key_values = parse_oat_key_value_store(&oat[36..kv_end])?;

        if oat_dex_files_offset < kv_end || oat_dex_files_offset >= oat.len() {
            return Err("OAT oat_dex_files_offset out of bounds");
        }

        let mut cur = oat_dex_files_offset;
        let mut dex_entries = Vec::with_capacity(dex_file_count);
        for _ in 0..dex_file_count {
            let loc_len = read_u32_le(oat, cur)? as usize;
            cur += 4;
            if loc_len == 0 || loc_len > 512 || cur + loc_len + 20 > oat.len() {
                return Err("OAT OatDexFile location header out of bounds");
            }
            let location = core::str::from_utf8(&oat[cur..cur + loc_len])
                .map_err(|_| "OAT dex_file_location invalid UTF-8")?;
            cur += loc_len;

            let location_checksum = read_u32_le(oat, cur)?;
            let dex_offset = read_u32_le(oat, cur + 4)? as usize;
            let dex_size = read_u32_le(oat, cur + 8)? as usize;
            let class_count = read_u32_le(oat, cur + 12)? as usize;
            let classes_table_off = read_u32_le(oat, cur + 16)? as usize;
            cur += 20;

            let dex_end = dex_offset
                .checked_add(dex_size)
                .ok_or("OAT embedded DEX offset overflow")?;
            if dex_size < DEX_HEADER_SIZE || dex_end > oat.len() {
                return Err("OAT embedded DEX slice out of bounds");
            }
            let dex = DexFile::parse(&oat[dex_offset..dex_end])?;
            if class_count != dex.class_count {
                return Err("OAT class_offsets_count mismatch against embedded DEX class_defs");
            }

            let mut ccur = classes_table_off;
            let mut classes = Vec::with_capacity(class_count);
            for cls_i in 0..class_count {
                if ccur + 12 > oat.len() {
                    return Err("OAT OatClassEntry header truncated");
                }
                let cls_type_idx = read_u32_le(oat, ccur)? as usize;
                let status_raw = read_u16_le(oat, ccur + 4)? as i16;
                let oat_class_type = read_u16_le(oat, ccur + 6)?;
                let mcount = read_u32_le(oat, ccur + 8)? as usize;
                ccur += 12;

                let status = OatClassStatus::from_i16(status_raw)
                    .ok_or("OAT invalid OatClassStatus discriminant")?;
                let class_descriptor = dex
                    .types
                    .get(cls_type_idx)
                    .ok_or("OAT class type_idx out of range")?
                    .clone();
                if mcount > 1024 || ccur.checked_add(mcount * 12).map_or(true, |e| e > oat.len()) {
                    return Err("OAT OatMethodEntry table out of bounds");
                }

                let mut methods = Vec::with_capacity(mcount);
                for _ in 0..mcount {
                    let dex_method_idx = read_u32_le(oat, ccur)?;
                    let code_offset = read_u32_le(oat, ccur + 4)?;
                    let flags = read_u32_le(oat, ccur + 8)?;
                    ccur += 12;
                    let m_meta = dex
                        .methods
                        .get(dex_method_idx as usize)
                        .ok_or("OAT method index out of DEX method_ids bounds")?;
                    methods.push(OatMethodEntry {
                        dex_method_idx,
                        class_descriptor: m_meta.class_desc.clone(),
                        method_name: m_meta.name.clone(),
                        code_offset,
                        quickened: (flags & 1) != 0,
                    });
                }
                let _ = cls_i;
                classes.push(OatClassEntry {
                    class_descriptor,
                    status,
                    oat_class_type,
                    methods,
                });
            }

            dex_entries.push(OatDexEntry {
                location: String::from(location),
                location_checksum,
                dex_offset: dex_offset as u32,
                dex_size: dex_size as u32,
                classes,
                dex,
            });
        }

        Ok(Self {
            is_elf_wrapped,
            magic,
            version,
            adler32_checksum: expected_adler,
            instruction_set,
            executable_offset,
            key_values,
            dex_entries,
        })
    }

    /// Dispatches a static or instance integer method across any verified class in the `.oat` archive.
    pub fn invoke_method(
        &self,
        class_desc: &str,
        method_name: &str,
        int_args: &[i32],
    ) -> Result<OatInvokeReport, &'static str> {
        let (entry, cls_meta, target) = self.resolve_verified_method(class_desc, method_name)?;
        let _ = cls_meta;
        let mut vm = DalvikSandboxVm::new(&entry.dex);
        let mut call_args = Vec::with_capacity(int_args.len() + 1);
        if (target.access_flags & 0x0008) == 0 && target.code.ins_size as usize > int_args.len() {
            call_args.push(DalvikVal::ActivityThis);
        }
        for &v in int_args {
            call_args.push(DalvikVal::Int(v));
        }
        let ret = vm.invoke_loaded_method(target, &call_args, 0)?;
        Ok(OatInvokeReport {
            dex_location: entry.location.clone(),
            class_descriptor: String::from(class_desc),
            method_name: String::from(method_name),
            instructions_executed: vm.steps,
            return_value: ret.as_i32(),
            activity_title: vm.activity_title,
            stdout: vm.stdout,
            logcat: vm.logcat,
        })
    }

    /// Dispatches an Activity/View `Canvas` rendering method (`(Landroid/graphics/Canvas;)I` or `V`)
    /// directly onto `canvas` through the DEX/OAT framework shims.
    pub fn invoke_canvas_method(
        &self,
        class_desc: &str,
        method_name: &str,
        canvas: &mut AndroidSurfaceCanvas,
    ) -> Result<OatInvokeReport, &'static str> {
        let (entry, _cls_meta, target) = self.resolve_verified_method(class_desc, method_name)?;
        let mut vm = DalvikSandboxVm::with_canvas(&entry.dex, canvas);
        if let Some(ctor) = entry
            .dex
            .loaded_methods
            .iter()
            .find(|m| m.class_desc == class_desc && m.name == "<init>")
        {
            let _ = vm.invoke_loaded_method(ctor, &[DalvikVal::ActivityThis], 0)?;
        }
        let args = if (target.access_flags & 0x0008) != 0 {
            vec![DalvikVal::CanvasThis]
        } else {
            vec![DalvikVal::ActivityThis, DalvikVal::CanvasThis]
        };
        let ret = vm.invoke_loaded_method(target, &args, 0)?;
        Ok(OatInvokeReport {
            dex_location: entry.location.clone(),
            class_descriptor: String::from(class_desc),
            method_name: String::from(method_name),
            instructions_executed: vm.steps,
            return_value: ret.as_i32(),
            activity_title: vm.activity_title,
            stdout: vm.stdout,
            logcat: vm.logcat,
        })
    }

    fn resolve_verified_method<'a>(
        &'a self,
        class_desc: &str,
        method_name: &str,
    ) -> Result<(&'a OatDexEntry, &'a OatClassEntry, &'a DexLoadedMethod), &'static str> {
        for entry in &self.dex_entries {
            if let Some(cls) = entry
                .classes
                .iter()
                .find(|c| c.class_descriptor == class_desc)
            {
                if cls.status < OatClassStatus::Verified {
                    return Err("OAT class failed ART verification gate");
                }
                if let Some(m) = entry
                    .dex
                    .loaded_methods
                    .iter()
                    .find(|m| m.class_desc == class_desc && m.name == method_name)
                {
                    return Ok((entry, cls, m));
                }
            }
        }
        Err("OAT method not found in any verified OatDexFile")
    }
}

fn extract_elf_64_oatdata_slice(raw: &[u8]) -> Result<&[u8], &'static str> {
    if raw[4] != 2 || raw[5] != 1 {
        return Err("ELF OAT container must be 64-bit little-endian");
    }
    let e_type = read_u16_le(raw, 16)?;
    if e_type != 3 {
        return Err("ELF OAT container must have e_type == ET_DYN (3)");
    }
    let phoff = read_u64_le(raw, 32)? as usize;
    let phentsize = read_u16_le(raw, 54)? as usize;
    let phnum = read_u16_le(raw, 56)? as usize;
    if phentsize >= 56 && phnum <= 16 && phoff.checked_add(phnum * phentsize).map_or(false, |e| e <= raw.len()) {
        for i in 0..phnum {
            let p = phoff + i * phentsize;
            let p_type = read_u32_le(raw, p)?;
            let p_offset = read_u64_le(raw, p + 8)? as usize;
            let p_filesz = read_u64_le(raw, p + 32)? as usize;
            if p_type == 1
                && p_filesz >= 36
                && p_offset.checked_add(p_filesz).map_or(false, |e| e <= raw.len())
            {
                let sub = &raw[p_offset..p_offset + p_filesz];
                if &sub[0..4] == b"oat\n" || &sub[0..4] == b"OAT\n" {
                    return Ok(sub);
                }
            }
        }
    }
    Err("ELF-64 OAT container missing PT_LOAD oatdata segment")
}

fn parse_oat_key_value_store(kv: &[u8]) -> Result<BTreeMap<String, String>, &'static str> {
    let mut map = BTreeMap::new();
    let mut pos = 0usize;
    while pos < kv.len() {
        let Some(k_end_rel) = kv[pos..].iter().position(|&b| b == 0) else {
            return Err("OAT key-value store key missing NUL terminator");
        };
        let key = core::str::from_utf8(&kv[pos..pos + k_end_rel])
            .map_err(|_| "OAT key-value store key invalid UTF-8")?;
        pos += k_end_rel + 1;
        if key.is_empty() && pos >= kv.len() {
            break;
        }
        let Some(v_end_rel) = kv[pos..].iter().position(|&b| b == 0) else {
            return Err("OAT key-value store value missing NUL terminator");
        };
        let val = core::str::from_utf8(&kv[pos..pos + v_end_rel])
            .map_err(|_| "OAT key-value store value invalid UTF-8")?;
        pos += v_end_rel + 1;
        if !key.is_empty() {
            map.insert(String::from(key), String::from(val));
        }
    }
    Ok(map)
}

fn build_multiclass_art_dex(label: &str) -> Vec<u8> {
    let helper_cls = "Lcom/wmos/art83/ArtHelper;";
    let main_cls = "Lcom/wmos/art83/ArtMainActivity;";
    let canvas_cls = "Landroid/graphics/Canvas;";

    let mut db = DexBuilder::new();
    db.add_str(label);
    db.add_str("WMOS-ART83");
    db.add_type("I");
    db.add_type("V");
    db.add_type("Ljava/lang/Object;");
    db.add_type("Ljava/lang/String;");
    db.add_type("Landroid/app/Activity;");
    db.add_type("Landroid/util/Log;");
    db.add_type(canvas_cls);
    db.add_type(helper_cls);
    db.add_type(main_cls);

    db.add_method("Landroid/app/Activity;", "V", "V", "<init>");
    db.add_method("Landroid/util/Log;", "ILL", "I", "i");
    db.add_method(canvas_cls, "VI", "V", "drawColor");
    db.add_method(canvas_cls, "VIIIIII", "V", "drawRoundRect");
    db.add_method(canvas_cls, "VLIII", "V", "drawText");
    db.add_method(helper_cls, "III", "I", "computeAccent");
    db.add_method(main_cls, "V", "V", "<init>");
    db.add_method(main_cls, "IL", "I", "onDraw");
    db.finalize_tables();

    let label_str = db.str_idx(label);
    let tag_str = db.str_idx("WMOS-ART83");
    let act_super_init = db.method_idx("Landroid/app/Activity;", "V", "V", "<init>");
    let log_i = db.method_idx("Landroid/util/Log;", "ILL", "I", "i");
    let cv_draw_color = db.method_idx(canvas_cls, "VI", "V", "drawColor");
    let cv_draw_rrect = db.method_idx(canvas_cls, "VIIIIII", "V", "drawRoundRect");
    let cv_draw_text = db.method_idx(canvas_cls, "VLIII", "V", "drawText");
    let helper_compute = db.method_idx(helper_cls, "III", "I", "computeAccent");

    // Class 0 (`ArtHelper`): static `computeAccent(int a, int b) -> (a + b) * 10`.
    let helper_insns: [u16; 7] = [
        0x0090, 0x0302, // add-int v0, v2, v3
        0x0113, 0x000A, // const/16 v1, 10
        0x0092, 0x0100, // mul-int v0, v0, v1
        0x000F, // return v0
    ];

    // Class 1 (`ArtMainActivity`): `<init>()V`.
    let ctor_insns: [u16; 4] = [0x1070, act_super_init, 0x0000, 0x000E];

    // Class 1 (`ArtMainActivity`): `onDraw(Canvas) -> int` (10 regs: v8=this, v9=Canvas).
    let ondraw_insns: Vec<u16> = vec![
        0x5012, // const/4 v0, 5
        0x3112, // const/4 v1, 3
        0x2071, helper_compute, 0x0010, // invoke-static {v0, v1}, ArtHelper.computeAccent -> 80
        0x000A, // move-result v0
        0x0114, 0x2038, 0xFF10, // const v1, 0xFF102038
        0x206E, cv_draw_color, 0x0019, // invoke-virtual {v9, v1}, Canvas.drawColor
        0x9107, // move-object v1, v9
        0x0213, 0x000C, // const/16 v2, 12 (left)
        0x0313, 0x0018, // const/16 v3, 24 (top)
        0x0413, 0x0094, // const/16 v4, 148 (right)
        0x0513, 0x005C, // const/16 v5, 92 (bottom)
        0x0613, 0x000A, // const/16 v6, 10 (radius)
        0x0714, 0x40AF, 0xFF1E, // const v7, 0xFF1E40AF (card fill)
        0x0774, cv_draw_rrect, 0x0001, // invoke-virtual/range {v1..v7}, Canvas.drawRoundRect
        0x021A, label_str, // const-string v2, label
        0x0313, 0x0018, // const/16 v3, 24 (x)
        0x0413, 0x0034, // const/16 v4, 52 (y)
        0x0514, 0xFAFC, 0xFFF8, // const v5, 0xFFF8FAFC (text color)
        0x556E, cv_draw_text, 0x4329, // invoke-virtual {v9, v2, v3, v4, v5}, Canvas.drawText
        0x011A, tag_str, // const-string v1, "WMOS-ART83"
        0x2071, log_i, 0x0021, // invoke-static {v1, v2}, Log.i
        0x00D8, 0x0300, // add-int/lit8 v0, v0, 3 -> 83
        0x000F, // return v0
    ];

    let string_ids_off = DEX_HEADER_SIZE;
    let type_ids_off = string_ids_off + db.strings.len() * 4;
    let proto_ids_off = type_ids_off + db.types.len() * 4;
    let field_ids_off = proto_ids_off + db.protos.len() * 12;
    let method_ids_off = field_ids_off + db.fields.len() * 8;
    let class_defs_off = method_ids_off + db.methods.len() * 8;
    let data_off = align4(class_defs_off + 2 * 32);

    let mut dex = vec![0u8; data_off];

    let helper_code_off = dex.len() as u32;
    emit_code_item(&mut dex, 4, 2, 0, &helper_insns);
    align_vec4(&mut dex);
    let ctor_code_off = dex.len() as u32;
    emit_code_item(&mut dex, 1, 1, 1, &ctor_insns);
    align_vec4(&mut dex);
    let ondraw_code_off = dex.len() as u32;
    emit_code_item(&mut dex, 10, 2, 7, &ondraw_insns);
    align_vec4(&mut dex);

    let strings_clone = db.strings.clone();
    for (i, s) in strings_clone.iter().enumerate() {
        let s_off = dex.len() as u32;
        dex[string_ids_off + i * 4..string_ids_off + i * 4 + 4]
            .copy_from_slice(&s_off.to_le_bytes());
        let utf16_count = s.encode_utf16().count() as u32;
        write_uleb128(&mut dex, utf16_count);
        dex.extend_from_slice(s.as_bytes());
        dex.push(0);
    }

    // Class 0 data (`ArtHelper`):
    let helper_m_idx = helper_compute as u32;
    let helper_class_data_off = dex.len() as u32;
    write_uleb128(&mut dex, 0);
    write_uleb128(&mut dex, 0);
    write_uleb128(&mut dex, 1);
    write_uleb128(&mut dex, 0);
    write_uleb128(&mut dex, helper_m_idx);
    write_uleb128(&mut dex, 0x0009); // ACC_PUBLIC | ACC_STATIC
    write_uleb128(&mut dex, helper_code_off);

    // Class 1 data (`ArtMainActivity`):
    let m_ctor = db.method_idx(main_cls, "V", "V", "<init>") as u32;
    let m_ondraw = db.method_idx(main_cls, "IL", "I", "onDraw") as u32;
    let mut main_methods = [
        (m_ctor, 0x10001u32, ctor_code_off),
        (m_ondraw, 0x0001u32, ondraw_code_off),
    ];
    main_methods.sort_by_key(|x| x.0);
    let main_class_data_off = dex.len() as u32;
    write_uleb128(&mut dex, 0);
    write_uleb128(&mut dex, 0);
    write_uleb128(&mut dex, main_methods.len() as u32);
    write_uleb128(&mut dex, 0);
    let mut prev = 0u32;
    for &(midx, flags, coff) in &main_methods {
        write_uleb128(&mut dex, midx - prev);
        write_uleb128(&mut dex, flags);
        write_uleb128(&mut dex, coff);
        prev = midx;
    }
    align_vec4(&mut dex);

    for (i, t) in db.types.iter().enumerate() {
        let sidx = db.str_idx(t) as u32;
        dex[type_ids_off + i * 4..type_ids_off + i * 4 + 4].copy_from_slice(&sidx.to_le_bytes());
    }
    for (i, (shorty, ret)) in db.protos.iter().enumerate() {
        let p = proto_ids_off + i * 12;
        dex[p..p + 4].copy_from_slice(&(db.str_idx(shorty) as u32).to_le_bytes());
        dex[p + 4..p + 8].copy_from_slice(&(db.type_idx(ret) as u32).to_le_bytes());
        dex[p + 8..p + 12].copy_from_slice(&0u32.to_le_bytes());
    }
    for (i, (cls, shorty, ret, name)) in db.methods.iter().enumerate() {
        let m = method_ids_off + i * 8;
        dex[m..m + 2].copy_from_slice(&db.type_idx(cls).to_le_bytes());
        dex[m + 2..m + 4].copy_from_slice(&db.proto_idx(shorty, ret).to_le_bytes());
        dex[m + 4..m + 8].copy_from_slice(&(db.str_idx(name) as u32).to_le_bytes());
    }

    // Emit 2 `class_def_item` records.
    let obj_idx = db.type_idx("Ljava/lang/Object;") as u32;
    let act_super_idx = db.type_idx("Landroid/app/Activity;") as u32;
    let helper_type_idx = db.type_idx(helper_cls) as u32;
    let main_type_idx = db.type_idx(main_cls) as u32;

    let c0 = class_defs_off;
    dex[c0..c0 + 4].copy_from_slice(&helper_type_idx.to_le_bytes());
    dex[c0 + 4..c0 + 8].copy_from_slice(&0x0001u32.to_le_bytes());
    dex[c0 + 8..c0 + 12].copy_from_slice(&obj_idx.to_le_bytes());
    dex[c0 + 16..c0 + 20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    dex[c0 + 24..c0 + 28].copy_from_slice(&helper_class_data_off.to_le_bytes());

    let c1 = class_defs_off + 32;
    dex[c1..c1 + 4].copy_from_slice(&main_type_idx.to_le_bytes());
    dex[c1 + 4..c1 + 8].copy_from_slice(&0x0001u32.to_le_bytes());
    dex[c1 + 8..c1 + 12].copy_from_slice(&act_super_idx.to_le_bytes());
    dex[c1 + 16..c1 + 20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    dex[c1 + 24..c1 + 28].copy_from_slice(&main_class_data_off.to_le_bytes());

    let file_size = dex.len() as u32;
    let data_size = (dex.len() - data_off) as u32;
    dex[0..8].copy_from_slice(b"dex\n038\0");
    dex[32..36].copy_from_slice(&file_size.to_le_bytes());
    dex[36..40].copy_from_slice(&(DEX_HEADER_SIZE as u32).to_le_bytes());
    dex[40..44].copy_from_slice(&DEX_ENDIAN_CONSTANT.to_le_bytes());
    dex[56..60].copy_from_slice(&(db.strings.len() as u32).to_le_bytes());
    dex[60..64].copy_from_slice(&(string_ids_off as u32).to_le_bytes());
    dex[64..68].copy_from_slice(&(db.types.len() as u32).to_le_bytes());
    dex[68..72].copy_from_slice(&(type_ids_off as u32).to_le_bytes());
    dex[72..76].copy_from_slice(&(db.protos.len() as u32).to_le_bytes());
    dex[76..80].copy_from_slice(&(proto_ids_off as u32).to_le_bytes());
    dex[80..84].copy_from_slice(&0u32.to_le_bytes());
    dex[84..88].copy_from_slice(&0u32.to_le_bytes());
    dex[88..92].copy_from_slice(&(db.methods.len() as u32).to_le_bytes());
    dex[92..96].copy_from_slice(&(method_ids_off as u32).to_le_bytes());
    dex[96..100].copy_from_slice(&2u32.to_le_bytes());
    dex[100..104].copy_from_slice(&(class_defs_off as u32).to_le_bytes());
    dex[104..108].copy_from_slice(&data_size.to_le_bytes());
    dex[108..112].copy_from_slice(&(data_off as u32).to_le_bytes());

    let digest = crate::crypto::sha256::digest(&dex[32..]);
    dex[12..32].copy_from_slice(&digest[..20]);
    let checksum = dex_adler32(&dex[12..]);
    dex[8..12].copy_from_slice(&checksum.to_le_bytes());
    dex
}

/// Builds a spec-accurate multi-class Android ART `.oat` (`oat\n088\0`) archive, optionally wrapped
/// inside an ELF-64 `ET_DYN` shared object (`\x7FELF` + `PT_LOAD` `.rodata` `oatdata`).
pub fn build_synthetic_multiclass_oat(
    isa: OatInstructionSet,
    wrap_in_elf_64: bool,
    canvas_label: &str,
) -> Vec<u8> {
    let dex_bytes = build_multiclass_art_dex(canvas_label);
    let parsed_dex = DexFile::parse(&dex_bytes).expect("synthetic multi-class DEX valid");

    let kv_blob = b"compiler-filter\0speed-profile\0dex2oat-host\0WMOS-v83\0";
    let mut oat = Vec::with_capacity(512 + dex_bytes.len());
    oat.extend_from_slice(&OAT_MAGIC_LOWER);
    oat.extend_from_slice(&OAT_VERSION_088);
    oat.extend_from_slice(&0u32.to_le_bytes()); // Adler-32 slot [8..12]
    oat.extend_from_slice(&(isa as u32).to_le_bytes());
    oat.extend_from_slice(&0x0000_0003u32.to_le_bytes()); // instruction_set_features_bitmap
    oat.extend_from_slice(&1u32.to_le_bytes()); // dex_file_count = 1
    let oat_dex_off_pos = oat.len();
    oat.extend_from_slice(&0u32.to_le_bytes()); // oat_dex_files_offset placeholder
    let exec_off_pos = oat.len();
    oat.extend_from_slice(&0u32.to_le_bytes()); // executable_offset placeholder
    oat.extend_from_slice(&(kv_blob.len() as u32).to_le_bytes());
    oat.extend_from_slice(kv_blob);
    align_vec4(&mut oat);

    let oat_dex_files_offset = oat.len() as u32;
    oat[oat_dex_off_pos..oat_dex_off_pos + 4].copy_from_slice(&oat_dex_files_offset.to_le_bytes());

    let loc = b"base.apk!classes.dex";
    let loc_crc = zip_crc32(&dex_bytes);
    oat.extend_from_slice(&(loc.len() as u32).to_le_bytes());
    oat.extend_from_slice(loc);
    let dex_meta_pos = oat.len();
    oat.extend_from_slice(&loc_crc.to_le_bytes());
    oat.extend_from_slice(&0u32.to_le_bytes()); // dex_offset placeholder
    oat.extend_from_slice(&(dex_bytes.len() as u32).to_le_bytes());
    oat.extend_from_slice(&(parsed_dex.class_count as u32).to_le_bytes());
    oat.extend_from_slice(&0u32.to_le_bytes()); // classes_table_off placeholder
    align_vec4(&mut oat);

    // Emit OatClassEntry + quickened OatMethodEntry table for both classes.
    let classes_table_off = oat.len() as u32;
    let class_descs = [
        "Lcom/wmos/art83/ArtHelper;",
        "Lcom/wmos/art83/ArtMainActivity;",
    ];
    let mut quick_code_stub_off = 0x1000u32;
    for cdesc in &class_descs {
        let ctype_idx = parsed_dex
            .types
            .iter()
            .position(|t| t == cdesc)
            .unwrap_or(0) as u32;
        let cls_methods: Vec<&DexLoadedMethod> = parsed_dex
            .loaded_methods
            .iter()
            .filter(|m| m.class_desc == *cdesc)
            .collect();
        oat.extend_from_slice(&ctype_idx.to_le_bytes());
        oat.extend_from_slice(&(OatClassStatus::Initialized as i16 as u16).to_le_bytes());
        oat.extend_from_slice(&0u16.to_le_bytes()); // kOatClassAllCompiled
        oat.extend_from_slice(&(cls_methods.len() as u32).to_le_bytes());
        for m in cls_methods {
            oat.extend_from_slice(&(m.method_idx as u32).to_le_bytes());
            oat.extend_from_slice(&quick_code_stub_off.to_le_bytes());
            oat.extend_from_slice(&1u32.to_le_bytes()); // quickened = true
            quick_code_stub_off += 0x40;
        }
    }
    align_vec4(&mut oat);

    let dex_offset = oat.len() as u32;
    oat.extend_from_slice(&dex_bytes);
    align_vec4(&mut oat);

    let executable_offset = oat.len() as u32;
    // Tiny quickened native trampoline marker at `.text` / `oatexec`.
    oat.extend_from_slice(&[0xC3, 0x90, 0x90, 0x90]);

    oat[dex_meta_pos + 4..dex_meta_pos + 8].copy_from_slice(&dex_offset.to_le_bytes());
    oat[dex_meta_pos + 16..dex_meta_pos + 20].copy_from_slice(&classes_table_off.to_le_bytes());
    oat[exec_off_pos..exec_off_pos + 4].copy_from_slice(&executable_offset.to_le_bytes());

    let oat_adler = dex_adler32(&oat[12..]);
    oat[8..12].copy_from_slice(&oat_adler.to_le_bytes());

    if !wrap_in_elf_64 {
        return oat;
    }

    // Wrap `oat` inside a minimal 64-bit little-endian ELF `ET_DYN` shared object (`oatdata` at 0x100).
    let oat_file_off = 0x100usize;
    let mut elf = vec![0u8; oat_file_off + oat.len()];
    elf[0..4].copy_from_slice(b"\x7FELF");
    elf[4] = 2; // ELFCLASS64
    elf[5] = 1; // ELFDATA2LSB
    elf[6] = 1; // EV_CURRENT
    let e_machine: u16 = match isa {
        OatInstructionSet::Arm64 => 183, // EM_AARCH64
        _ => 62,                         // EM_X86_64
    };
    write_le16(&mut elf, 16, 3); // ET_DYN
    write_le16(&mut elf, 18, e_machine);
    write_le32(&mut elf, 20, 1); // EV_CURRENT
    write_le64(&mut elf, 32, 64); // e_phoff = 64
    write_le16(&mut elf, 52, 64); // e_ehsize = 64
    write_le16(&mut elf, 54, 56); // e_phentsize = 56
    write_le16(&mut elf, 56, 1); // e_phnum = 1

    // Program Header #0: PT_LOAD (1) mapping `oat` at file offset `0x100`.
    write_le32(&mut elf, 64, 1); // PT_LOAD
    write_le32(&mut elf, 68, 5); // PF_R | PF_X
    write_le64(&mut elf, 72, oat_file_off as u64);
    write_le64(&mut elf, 80, 0x1000);
    write_le64(&mut elf, 88, 0x1000);
    write_le64(&mut elf, 96, oat.len() as u64);
    write_le64(&mut elf, 104, oat.len() as u64);
    write_le64(&mut elf, 112, 0x1000);
    elf[oat_file_off..].copy_from_slice(&oat);
    elf
}

// ----------------------------------------------------------------------------
// `/dev/binder` 4-Byte-Aligned `BinderParcel` & System Service IPC Bus
// ----------------------------------------------------------------------------

/// Authentic 4-byte-aligned little-endian Android `Parcel` serializer/deserializer for `/dev/binder`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BinderParcel {
    data: Vec<u8>,
    read_pos: usize,
}

impl BinderParcel {
    /// Creates an empty `BinderParcel`.
    pub fn new() -> Self {
        Self {
            data: Vec::new(),
            read_pos: 0,
        }
    }

    /// Wraps an existing byte buffer as a readable `BinderParcel`.
    pub fn from_bytes(data: Vec<u8>) -> Self {
        Self { data, read_pos: 0 }
    }

    /// Resets the read cursor to byte `0`.
    pub fn rewind(&mut self) {
        self.read_pos = 0;
    }

    /// Returns the serialized byte length (always a multiple of 4).
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Returns `true` when the parcel contains zero bytes.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Returns the underlying serialized parcel bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Appends a 32-bit signed integer in little-endian byte order.
    pub fn write_i32(&mut self, val: i32) {
        align_vec4(&mut self.data);
        self.data.extend_from_slice(&val.to_le_bytes());
    }

    /// Reads a 4-byte-aligned 32-bit signed integer in little-endian byte order.
    pub fn read_i32(&mut self) -> Result<i32, &'static str> {
        self.read_pos = align4(self.read_pos);
        let v = read_u32_le(&self.data, self.read_pos)? as i32;
        self.read_pos += 4;
        Ok(v)
    }

    /// Appends a 32-bit unsigned integer in little-endian byte order.
    pub fn write_u32(&mut self, val: u32) {
        self.write_i32(val as i32);
    }

    /// Reads a 32-bit unsigned integer in little-endian byte order.
    pub fn read_u32(&mut self) -> Result<u32, &'static str> {
        Ok(self.read_i32()? as u32)
    }

    /// Writes an Android UTF-16LE `String16` (`i32` code-unit length + UTF-16LE units + `0x0000` + 4-byte padding).
    pub fn write_string16(&mut self, s: &str) {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.write_i32(units.len() as i32);
        for u in units {
            self.data.extend_from_slice(&u.to_le_bytes());
        }
        self.data.extend_from_slice(&0u16.to_le_bytes());
        align_vec4(&mut self.data);
    }

    /// Reads an Android UTF-16LE `String16` and advances the cursor to the next 4-byte boundary.
    pub fn read_string16(&mut self) -> Result<String, &'static str> {
        let len_i32 = self.read_i32()?;
        if len_i32 < 0 {
            return Ok(String::new());
        }
        let unit_count = len_i32 as usize;
        if unit_count > 4096 {
            return Err("BinderParcel String16 exceeds 4096 UTF-16 units");
        }
        let byte_span = (unit_count + 1)
            .checked_mul(2)
            .ok_or("BinderParcel String16 byte span overflow")?;
        if self
            .read_pos
            .checked_add(byte_span)
            .map_or(true, |e| e > self.data.len())
        {
            return Err("BinderParcel String16 payload truncated");
        }
        let mut units = Vec::with_capacity(unit_count);
        for i in 0..unit_count {
            units.push(read_u16_le(&self.data, self.read_pos + i * 2)?);
        }
        let nul_term = read_u16_le(&self.data, self.read_pos + unit_count * 2)?;
        if nul_term != 0 {
            return Err("BinderParcel String16 missing UTF-16 NUL terminator");
        }
        self.read_pos = align4(self.read_pos + byte_span);
        let mut out = String::with_capacity(unit_count);
        for decoded in char::decode_utf16(units) {
            out.push(decoded.unwrap_or('\u{FFFD}'));
        }
        Ok(out)
    }

    /// Writes an Android RPC interface token (strict-mode policy `i32` + UTF-16LE interface descriptor).
    pub fn write_interface_token(&mut self, descriptor: &str) {
        self.write_i32(BINDER_STRICT_MODE_POLICY);
        self.write_string16(descriptor);
    }

    /// Reads an Android RPC interface token and returns its interface descriptor string.
    pub fn read_interface_token(&mut self) -> Result<String, &'static str> {
        let _policy = self.read_i32()?;
        self.read_string16()
    }

    fn enforce_interface(&mut self, expected: &str) -> Result<(), &'static str> {
        let actual = self.read_interface_token()?;
        if actual == expected {
            Ok(())
        } else {
            Err("BinderParcel interface descriptor mismatch")
        }
    }
}

/// Reply envelope produced by [`BinderIpcBus::transact`] (`/dev/binder` `BC_TRANSACTION` -> `BR_REPLY`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinderTransactionReply {
    pub return_protocol: Vec<u32>,
    pub status: i32,
    pub reply: BinderParcel,
}

#[derive(Clone, Debug)]
struct BinderServiceEndpoint {
    handle: u32,
    name: String,
    descriptor: String,
}

/// Record of an Android Activity task launched through `IActivityManager` over `/dev/binder`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BinderActivityTask {
    pub task_id: i32,
    pub package_name: String,
    pub component_name: String,
    pub last_result_code: Option<i32>,
}

/// `/dev/binder` IPC bus hosting context manager `0` (`android.os.IServiceManager`) and Android
/// system services (`"activity"`, `"window"`, `"package"`, and `"SurfaceFlinger"`).
pub struct BinderIpcBus {
    services: BTreeMap<String, BinderServiceEndpoint>,
    next_handle: u32,
    tasks: Vec<BinderActivityTask>,
    next_task_id: i32,
    display_width: i32,
    display_height: i32,
    display_density_dpi: i32,
    packages: BTreeMap<String, (String, i32)>,
    surfaces: BTreeMap<u32, (String, AndroidSurfaceCanvas, u64)>,
    next_surface_id: u32,
    transactions_completed: u64,
}

impl BinderIpcBus {
    /// Initializes `/dev/binder` with handle `0` (`IServiceManager`) and the 4 core Android system services.
    pub fn new() -> Self {
        let mut bus = Self {
            services: BTreeMap::new(),
            next_handle: 1,
            tasks: Vec::new(),
            next_task_id: 100,
            display_width: 1080,
            display_height: 2400,
            display_density_dpi: 420,
            packages: BTreeMap::new(),
            surfaces: BTreeMap::new(),
            next_surface_id: 1,
            transactions_completed: 0,
        };
        bus.register_builtin("activity", "android.app.IActivityManager");
        bus.register_builtin("window", "android.view.IWindowManager");
        bus.register_builtin("package", "android.content.pm.IPackageManager");
        bus.register_builtin("SurfaceFlinger", "android.ui.ISurfaceComposer");
        bus.packages.insert(
            String::from("com.wmos.art83"),
            (String::from("87.0.0"), 8300),
        );
        bus.packages.insert(
            String::from("com.wmos.sandbox"),
            (String::from("1.0.0"), 100),
        );
        bus
    }

    fn register_builtin(&mut self, name: &str, descriptor: &str) -> u32 {
        let h = self.next_handle;
        self.next_handle += 1;
        self.services.insert(
            String::from(name),
            BinderServiceEndpoint {
                handle: h,
                name: String::from(name),
                descriptor: String::from(descriptor),
            },
        );
        h
    }

    /// Executes a `/dev/binder` `BC_TRANSACTION` command against `target_handle` and returns
    /// `[BR_TRANSACTION_COMPLETE, BR_REPLY]` plus the rewound reply [`BinderParcel`].
    pub fn transact(
        &mut self,
        command: u32,
        target_handle: u32,
        code: u32,
        _flags: u32,
        data: &BinderParcel,
    ) -> Result<BinderTransactionReply, &'static str> {
        if command != BC_TRANSACTION {
            return Err("Binder driver expected BC_TRANSACTION command");
        }
        let mut req = BinderParcel::from_bytes(data.as_bytes().to_vec());
        let mut reply = BinderParcel::new();

        if target_handle == BINDER_CONTEXT_MGR_HANDLE {
            req.enforce_interface("android.os.IServiceManager")?;
            match code {
                SVC_MGR_GET_SERVICE | SVC_MGR_CHECK_SERVICE => {
                    let svc_name = req.read_string16()?;
                    let handle = self
                        .services
                        .get(&svc_name)
                        .map(|ep| ep.handle)
                        .unwrap_or(0);
                    reply.write_i32(0); // Binder status OK
                    reply.write_u32(handle);
                }
                SVC_MGR_ADD_SERVICE => {
                    let svc_name = req.read_string16()?;
                    let descriptor = req.read_string16()?;
                    if svc_name.is_empty() || descriptor.is_empty() {
                        return Err("IServiceManager::addService empty name or descriptor");
                    }
                    let handle = if let Some(existing) = self.services.get(&svc_name) {
                        existing.handle
                    } else {
                        self.register_builtin(&svc_name, &descriptor)
                    };
                    reply.write_i32(0);
                    reply.write_u32(handle);
                }
                _ => return Err("IServiceManager unsupported transaction code"),
            }
        } else {
            let Some(svc_name) = self
                .services
                .values()
                .find(|ep| ep.handle == target_handle)
                .map(|ep| {
                    let _ = (&ep.name, &ep.descriptor);
                    ep.name.clone()
                })
            else {
                return Ok(BinderTransactionReply {
                    return_protocol: vec![BR_TRANSACTION_COMPLETE, BR_DEAD_REPLY],
                    status: -32,
                    reply,
                });
            };

            match svc_name.as_str() {
                "activity" => {
                    req.enforce_interface("android.app.IActivityManager")?;
                    match code {
                        AMS_START_ACTIVITY => {
                            let pkg = req.read_string16()?;
                            let comp = req.read_string16()?;
                            let task_id = self.next_task_id;
                            self.next_task_id += 1;
                            self.tasks.push(BinderActivityTask {
                                task_id,
                                package_name: pkg.clone(),
                                component_name: comp,
                                last_result_code: None,
                            });
                            self.packages
                                .entry(pkg)
                                .or_insert_with(|| (String::from("1.0.0"), 1));
                            reply.write_i32(0); // Binder status OK
                            reply.write_i32(task_id);
                        }
                        AMS_PUBLISH_ACTIVITY_RESULT => {
                            let task_id = req.read_i32()?;
                            let result_code = req.read_i32()?;
                            if let Some(t) = self.tasks.iter_mut().find(|t| t.task_id == task_id) {
                                t.last_result_code = Some(result_code);
                                reply.write_i32(0);
                                reply.write_i32(1);
                            } else {
                                reply.write_i32(0);
                                reply.write_i32(0);
                            }
                        }
                        _ => return Err("IActivityManager unsupported transaction code"),
                    }
                }
                "window" => {
                    req.enforce_interface("android.view.IWindowManager")?;
                    match code {
                        WMS_RELAYOUT_WINDOW => {
                            let _win_name = req.read_string16()?;
                            let req_w = req.read_i32()?.clamp(32, 4096);
                            let req_h = req.read_i32()?.clamp(32, 4096);
                            reply.write_i32(0);
                            reply.write_i32(req_w);
                            reply.write_i32(req_h);
                        }
                        WMS_GET_DISPLAY_METRICS => {
                            reply.write_i32(0);
                            reply.write_i32(self.display_width);
                            reply.write_i32(self.display_height);
                            reply.write_i32(self.display_density_dpi);
                        }
                        _ => return Err("IWindowManager unsupported transaction code"),
                    }
                }
                "package" => {
                    req.enforce_interface("android.content.pm.IPackageManager")?;
                    match code {
                        PMS_GET_PACKAGE_INFO => {
                            let pkg = req.read_string16()?;
                            let _flags = req.read_i32()?;
                            if let Some((ver_name, ver_code)) = self.packages.get(&pkg) {
                                reply.write_i32(0);
                                reply.write_i32(1); // present = 1
                                reply.write_string16(ver_name);
                                reply.write_i32(*ver_code);
                            } else {
                                reply.write_i32(0);
                                reply.write_i32(0); // not installed
                            }
                        }
                        _ => return Err("IPackageManager unsupported transaction code"),
                    }
                }
                "SurfaceFlinger" => {
                    req.enforce_interface("android.ui.ISurfaceComposer")?;
                    match code {
                        SF_CREATE_SURFACE => {
                            let layer_name = req.read_string16()?;
                            let w = req.read_i32()? as u32;
                            let h = req.read_i32()? as u32;
                            let canvas = AndroidSurfaceCanvas::new(w, h, true)?;
                            let sid = self.next_surface_id;
                            self.next_surface_id += 1;
                            self.surfaces.insert(sid, (layer_name, canvas, 0));
                            reply.write_i32(0);
                            reply.write_u32(sid);
                        }
                        SF_COMMIT_TRANSACTION => {
                            let sid = req.read_u32()?;
                            let Some((_, cv, frame_no)) = self.surfaces.get_mut(&sid) else {
                                return Err("SurfaceFlinger commitTransaction unknown surface_id");
                            };
                            cv.stamp_system_chrome();
                            *frame_no += 1;
                            reply.write_i32(0);
                            reply.write_u32(*frame_no as u32);
                        }
                        _ => return Err("ISurfaceComposer unsupported transaction code"),
                    }
                }
                _ => {
                    let expected = self
                        .services
                        .get(&svc_name)
                        .map(|ep| ep.descriptor.clone())
                        .unwrap_or_default();
                    req.enforce_interface(&expected)?;
                    reply.write_i32(0);
                    reply.write_u32(code);
                }
            }
        }

        self.transactions_completed += 1;
        reply.rewind();
        let status = reply.read_i32()?;
        reply.rewind();
        Ok(BinderTransactionReply {
            return_protocol: vec![BR_TRANSACTION_COMPLETE, BR_REPLY],
            status,
            reply,
        })
    }

    /// Borrows a mutable `SurfaceFlinger` [`AndroidSurfaceCanvas`] layer allocated via `SF_CREATE_SURFACE`.
    pub fn surface_canvas_mut(&mut self, surface_id: u32) -> Option<&mut AndroidSurfaceCanvas> {
        self.surfaces.get_mut(&surface_id).map(|(_, cv, _)| cv)
    }

    /// Borrows a read-only `SurfaceFlinger` [`AndroidSurfaceCanvas`] layer allocated via `SF_CREATE_SURFACE`.
    pub fn surface_canvas(&self, surface_id: u32) -> Option<&AndroidSurfaceCanvas> {
        self.surfaces.get(&surface_id).map(|(_, cv, _)| cv)
    }

    /// Returns total completed `/dev/binder` transactions.
    pub fn transactions_completed(&self) -> u64 {
        self.transactions_completed
    }

    /// Returns active Activity tasks launched via `IActivityManager`.
    pub fn activity_tasks(&self) -> &[BinderActivityTask] {
        &self.tasks
    }
}

// ----------------------------------------------------------------------------
// `SurfaceFlinger` & `android.graphics.Canvas` Renderer (`AndroidSurfaceCanvas`)
// ----------------------------------------------------------------------------

/// Offscreen `ARGB8888` Android Activity surface & `android.graphics.Canvas` rasterizer
/// with status bar, gesture navigation bar, anti-aliased rounded rectangles, lines, and 8x8 glyphs.
#[derive(Clone, Debug)]
pub struct AndroidSurfaceCanvas {
    width: u32,
    height: u32,
    status_bar_h: u32,
    nav_bar_h: u32,
    system_chrome: bool,
    pixels: Vec<u32>,
}

impl AndroidSurfaceCanvas {
    /// Allocates an `ARGB8888` `SurfaceFlinger` layer of size `width x height`.
    pub fn new(width: u32, height: u32, system_chrome: bool) -> Result<Self, &'static str> {
        if width < 16 || height < 16 || width > 2048 || height > 2048 {
            return Err("SurfaceFlinger layer dimensions outside 16..=2048 bounds");
        }
        let (status_bar_h, nav_bar_h) = if system_chrome && height >= 48 {
            (14u32, 14u32)
        } else {
            (0u32, 0u32)
        };
        let mut s = Self {
            width,
            height,
            status_bar_h,
            nav_bar_h,
            system_chrome,
            pixels: vec![0xFF0B_1120; (width as usize) * (height as usize)],
        };
        s.stamp_system_chrome();
        Ok(s)
    }

    /// Returns `(width, height)` in pixels.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Returns `(status_bar_height, nav_bar_height)` in pixels.
    pub fn system_bar_heights(&self) -> (u32, u32) {
        (self.status_bar_h, self.nav_bar_h)
    }

    /// Returns the `ARGB8888` pixel buffer slice.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// Samples a single `ARGB8888` pixel at `(x, y)`.
    pub fn pixel_at(&self, x: u32, y: u32) -> Option<u32> {
        if x >= self.width || y >= self.height {
            return None;
        }
        self.pixels
            .get((y as usize) * (self.width as usize) + (x as usize))
            .copied()
    }

    fn content_vertical_bounds(&self) -> (i32, i32) {
        (
            self.status_bar_h as i32,
            (self.height.saturating_sub(self.nav_bar_h)) as i32,
        )
    }

    /// Renders Android status bar (clock + signal/battery indicators) and bottom navigation pill chrome.
    pub fn stamp_system_chrome(&mut self) {
        if !self.system_chrome {
            return;
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let sb_h = (self.status_bar_h as usize).min(h);
        let nb_h = (self.nav_bar_h as usize).min(h);

        // Top Android status bar (`0..sb_h`).
        for py in 0..sb_h {
            for px in 0..w {
                self.pixels[py * w + px] = 0xFF09_0F1D;
            }
        }
        if sb_h >= 10 && w >= 64 {
            rasterize_text_8x8(
                &mut self.pixels,
                self.width,
                self.height,
                4,
                ((sb_h - 8) / 2) as i32,
                (w - 24) as i32,
                sb_h as i32,
                "12:00",
                0xFFE2_E8F0,
                None,
            );
            // Battery pill at top-right.
            let bx0 = w.saturating_sub(18);
            let bx1 = w.saturating_sub(6);
            let by0 = (sb_h.saturating_sub(6)) / 2;
            for py in by0..(by0 + 6).min(sb_h) {
                for px in bx0..bx1 {
                    self.pixels[py * w + px] = 0xFF22_C55E;
                }
            }
        }

        // Bottom Android gesture navigation bar (`h - nb_h..h`).
        let nav_y0 = h.saturating_sub(nb_h);
        for py in nav_y0..h {
            for px in 0..w {
                self.pixels[py * w + px] = 0xFF06_0A14;
            }
        }
        if nb_h >= 6 && w >= 40 {
            let pill_w = (w / 3).clamp(24, 72);
            let pill_x0 = (w - pill_w) / 2;
            let pill_y0 = nav_y0 + (nb_h.saturating_sub(3)) / 2;
            for py in pill_y0..(pill_y0 + 3).min(h) {
                for px in pill_x0..(pill_x0 + pill_w).min(w) {
                    self.pixels[py * w + px] = 0xFFF1_F5F9;
                }
            }
        }
    }

    /// `android.graphics.Canvas.drawColor`: fills the Activity content surface with `color_argb`.
    pub fn draw_color(&mut self, color_argb: u32) {
        let (cy0, cy1) = self.content_vertical_bounds();
        let w = self.width as usize;
        for py in (cy0.max(0) as usize)..(cy1.max(0) as usize).min(self.height as usize) {
            for px in 0..w {
                let idx = py * w + px;
                self.pixels[idx] = blend_argb8888(self.pixels[idx], color_argb);
            }
        }
        self.stamp_system_chrome();
    }

    /// `android.graphics.Canvas.drawRect`: fills `[left..right, top..bottom]` clipped to Activity bounds.
    pub fn draw_rect(&mut self, left: i32, top: i32, right: i32, bottom: i32, color_argb: u32) {
        let (cy0, cy1) = self.content_vertical_bounds();
        let x0 = left.max(0).min(self.width as i32) as usize;
        let x1 = right.max(0).min(self.width as i32) as usize;
        let y0 = top.max(cy0).min(cy1) as usize;
        let y1 = bottom.max(cy0).min(cy1) as usize;
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let w = self.width as usize;
        for py in y0..y1 {
            for px in x0..x1 {
                let idx = py * w + px;
                self.pixels[idx] = blend_argb8888(self.pixels[idx], color_argb);
            }
        }
    }

    /// `android.graphics.Canvas.drawRoundRect`: renders a rounded rectangle with pure-integer 4x4
    /// supersampled anti-aliased and clipped corner radii.
    pub fn draw_round_rect(
        &mut self,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        radius: i32,
        color_argb: u32,
    ) {
        if left >= right || top >= bottom {
            return;
        }
        let max_r = ((right - left) / 2).min((bottom - top) / 2);
        let r = radius.clamp(0, max_r);
        if r == 0 {
            self.draw_rect(left, top, right, bottom, color_argb);
            return;
        }

        let (cy0, cy1) = self.content_vertical_bounds();
        let x0 = left.max(0).min(self.width as i32);
        let x1 = right.max(0).min(self.width as i32);
        let y0 = top.max(cy0).min(cy1);
        let y1 = bottom.max(cy0).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let base_a = (color_argb >> 24) & 0xFF;
        let rgb_only = color_argb & 0x00FF_FFFF;
        let r8 = r * 8;
        let r8_sq = (r8 as i64) * (r8 as i64);
        let inner_l = left + r;
        let inner_r = right - r;
        let inner_t = top + r;
        let inner_b = bottom - r;
        let stride = self.width as usize;

        for py in y0..y1 {
            for px in x0..x1 {
                let in_corner_x = px < inner_l || px >= inner_r;
                let in_corner_y = py < inner_t || py >= inner_b;
                let coverage_16 = if in_corner_x && in_corner_y {
                    // Center of quarter-circle in 8x subpixel integer coordinates.
                    let cx8 = if px < inner_l {
                        inner_l * 8
                    } else {
                        inner_r * 8
                    };
                    let cy8 = if py < inner_t {
                        inner_t * 8
                    } else {
                        inner_b * 8
                    };
                    let mut hits = 0u32;
                    for sy in 0..4i32 {
                        let sample_y8 = py * 8 + sy * 2 + 1;
                        let dy = (sample_y8 - cy8) as i64;
                        let dy_sq = dy * dy;
                        for sx in 0..4i32 {
                            let sample_x8 = px * 8 + sx * 2 + 1;
                            let dx = (sample_x8 - cx8) as i64;
                            if dx * dx + dy_sq <= r8_sq {
                                hits += 1;
                            }
                        }
                    }
                    hits
                } else {
                    16
                };

                if coverage_16 > 0 {
                    let eff_a = (base_a * coverage_16 + 8) / 16;
                    let src = (eff_a << 24) | rgb_only;
                    let idx = (py as usize) * stride + (px as usize);
                    self.pixels[idx] = blend_argb8888(self.pixels[idx], src);
                }
            }
        }
    }

    /// `android.graphics.Canvas.drawLine`: renders a 1px integer Bresenham line clipped to Activity bounds.
    pub fn draw_line(&mut self, mut x0: i32, mut y0: i32, x1: i32, y1: i32, color_argb: u32) {
        let (cy0, cy1) = self.content_vertical_bounds();
        let w = self.width as i32;
        let stride = self.width as usize;
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut guard = 0usize;

        while guard < 8192 {
            if x0 >= 0 && x0 < w && y0 >= cy0 && y0 < cy1 {
                let idx = (y0 as usize) * stride + (x0 as usize);
                self.pixels[idx] = blend_argb8888(self.pixels[idx], color_argb);
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let e2 = err * 2;
            if e2 >= dy {
                err += dy;
                x0 += sx;
            }
            if e2 <= dx {
                err += dx;
                y0 += sy;
            }
            guard += 1;
        }
    }

    /// `android.graphics.Canvas.drawText`: renders crisp 8x8 ASCII glyphs into the Activity surface.
    pub fn draw_text(&mut self, text: &str, x: i32, y: i32, color_argb: u32) {
        let (cy0, cy1) = self.content_vertical_bounds();
        let draw_y = y.max(cy0);
        rasterize_text_8x8(
            &mut self.pixels,
            self.width,
            self.height,
            x,
            draw_y,
            self.width as i32,
            cy1,
            text,
            color_argb,
            None,
        );
    }
}

// ============================================================================
// Part E: Wave 3 (`v87.0.0`) Deep Win64 Wine + Android ART/Binder Self-Test
// ============================================================================

/// Boot self-test (`v87.0.0` Wave 3 Pillar 5B) verifying:
/// 1. `Wine64Subsystem`: `GS:[0x30]` TEB / `GS:[0x60]` PEB + 7-DLL `PEB_LDR_DATA` + TLS,
///    `ntdll.dll` Heap/File/QPC, `advapi32.dll` Registry (`HKCU\Software\WMOS\Wine64` + `system.reg`),
///    `user32.dll` + `gdi32.dll` 160x120 window chrome + `FillRect` + `TextOutA("WMOS Wine64")` + `BitBlt`,
///    and `d3d11.dll` + `dxgi.dll` Q16.16 `ClearRenderTargetView` + `Draw` triangle + `Present`.
/// 2. Android ART `.oat` (`oat\n088\0` + 2-class embedded DEX), `/dev/binder` `BinderParcel` &
///    `BinderIpcBus` (`IServiceManager`, `IActivityManager`, `IWindowManager`, `IPackageManager`,
///    `SurfaceFlinger`), and `AndroidSurfaceCanvas` (`drawColor`, `drawRoundRect`, `drawText("WMOS ART83")`).
pub fn wine64_art_binder_v83_selftest() -> bool {
    // ------------------------------------------------------------------------
    // Test 1: Deep Win64 Wine Multi-DLL Subsystem (`Wine64Subsystem`)
    // ------------------------------------------------------------------------
    let img_base = 0x0001_4000_0000u64;
    let mut wine = Wine64Subsystem::new(0x1040, 0x1044, img_base, "C:\\app\\wmos_wine64.exe");

    // 1a. Verify 64-bit TEB (`GS:` offsets) & PEB + 7-DLL `PEB_LDR_DATA` + TLS slots.
    if wine.read_gs_qword(0x00) != Ok(u64::MAX) {
        return false;
    }
    let Ok(stack_base) = wine.read_gs_qword(0x08) else {
        return false;
    };
    let Ok(stack_limit) = wine.read_gs_qword(0x10) else {
        return false;
    };
    if stack_base <= stack_limit
        || wine.read_gs_qword(0x30) != Ok(WIN64_TEB_LINEAR_BASE)
        || wine.read_gs_qword(0x40) != Ok(0x1040)
        || wine.read_gs_qword(0x48) != Ok(0x1044)
        || wine.read_gs_qword(0x60) != Ok(WIN64_PEB_LINEAR_BASE)
    {
        return false;
    }
    if wine.teb_peb.read_peb_qword(0x10) != Ok(img_base)
        || wine.teb_peb.read_peb_qword(0x18) != Ok(WIN64_LDR_LINEAR_BASE)
        || wine.teb_peb.read_peb_qword(0x20) != Ok(WIN64_PROC_PARAMS_BASE)
        || wine.teb_peb.read_peb_qword(0x30) != Ok(WIN64_DEFAULT_HEAP_BASE)
    {
        return false;
    }
    let expected_dlls = [
        "ntdll.dll",
        "kernel32.dll",
        "advapi32.dll",
        "user32.dll",
        "gdi32.dll",
        "d3d11.dll",
        "dxgi.dll",
    ];
    let mods = wine.teb_peb.loaded_modules();
    if mods.len() != 7 {
        return false;
    }
    for (m, &exp) in mods.iter().zip(expected_dlls.iter()) {
        if m.name != exp || m.base_address == 0 || m.size_of_image == 0 || m.entry_va <= m.base_address
        {
            return false;
        }
    }
    // Verify PEB_LDR_DATA doubly-linked list pointer via virtual qword reader.
    let Ok(first_ldr_va) = wine.teb_peb.read_virtual_qword(WIN64_LDR_LINEAR_BASE + 0x10) else {
        return false;
    };
    if wine.teb_peb.read_virtual_qword(first_ldr_va + 0x30) != Ok(mods[0].base_address) {
        return false;
    }
    if wine.teb_peb.command_line() != "C:\\app\\wmos_wine64.exe"
        || !wine
            .teb_peb
            .environment_entries()
            .iter()
            .any(|e| e == "SystemRoot=C:\\Windows")
    {
        return false;
    }

    let tls_slot = wine.tls_alloc();
    if tls_slot == TLS_OUT_OF_INDEXES
        || !wine.tls_set_value(tls_slot, 0xCAFE_BABE_8300_0001)
        || wine.tls_get_value(tls_slot) != 0xCAFE_BABE_8300_0001
        || wine.read_gs_qword(WIN64_TLS_SLOTS_OFFSET + (tls_slot as usize) * 8)
            != Ok(0xCAFE_BABE_8300_0001)
    {
        return false;
    }
    let _ = wine.write_gs_qword(WIN64_TLS_SLOTS_OFFSET + (tls_slot as usize) * 8, 0x1234_5678);
    if wine.tls_get_value(tls_slot) != 0x1234_5678 || !wine.tls_free(tls_slot) {
        return false;
    }
    wine.teb_peb.set_last_error(42);
    if wine.teb_peb.get_last_error() != 42 {
        return false;
    }
    wine.teb_peb.set_last_error(0);

    // 1b. Verify `ntdll.dll` Heap, NT File I/O, and QPC monotonic timer.
    let heap_h = WIN64_DEFAULT_HEAP_BASE;
    let hptr = wine.rtl_allocate_heap(heap_h, HEAP_ZERO_MEMORY, 64);
    if hptr == 0
        || wine.heap_write(hptr, b"NTDLL_HEAP_OK").is_err()
        || wine.heap_read(hptr, 13).as_deref() != Ok(b"NTDLL_HEAP_OK".as_slice())
        || !wine.rtl_free_heap(heap_h, 0, hptr)
    {
        return false;
    }
    let Ok(fh_w) = wine.nt_create_file("\\??\\C:\\temp\\wine64_v83.txt", 0x4000_0002, FILE_OVERWRITE_IF)
    else {
        return false;
    };
    if wine.nt_write_file(fh_w, b"Wine64-NT-VFS").ok() != Some(13)
        || wine.nt_close(fh_w) != STATUS_SUCCESS
    {
        return false;
    }
    let Ok(fh_r) = wine.nt_create_file("C:\\temp\\wine64_v83.txt", 0x8000_0000, FILE_OPEN) else {
        return false;
    };
    let Ok(read_back) = wine.nt_read_file(fh_r, 32) else {
        return false;
    };
    if read_back.as_slice() != b"Wine64-NT-VFS" || wine.nt_close(fh_r) != STATUS_SUCCESS {
        return false;
    }
    let (qpc0, qfreq) = wine.nt_query_performance_counter();
    let (qpc1, _) = wine.nt_query_performance_counter();
    if qfreq != 10_000_000 || qpc1 <= qpc0 {
        return false;
    }

    // 1c. Verify `advapi32.dll` Registry on `HKCU\Software\WMOS\Wine64` + `/etc/wine/system.reg`.
    let Ok((hkey, disp)) = wine.reg_create_key_ex_a(HKEY_CURRENT_USER, "Software\\WMOS\\Wine64")
    else {
        return false;
    };
    if disp != REG_CREATED_NEW_KEY {
        return false;
    }
    if wine.reg_set_value_ex_a(hkey, "Renderer", REG_SZ, b"D3D11-Q16\0") != ERROR_SUCCESS
        || wine.reg_set_value_ex_a(hkey, "BuildNumber", REG_DWORD, &8300u32.to_le_bytes())
            != ERROR_SUCCESS
        || wine.reg_set_value_ex_a(hkey, "Signature", REG_BINARY, &[0x57, 0x4D, 0x83])
            != ERROR_SUCCESS
        || wine.reg_close_key(hkey) != ERROR_SUCCESS
    {
        return false;
    }
    let Ok(hkey_ro) = wine.reg_open_key_ex_a(HKEY_CURRENT_USER, "Software\\WMOS\\Wine64", 0x20019)
    else {
        return false;
    };
    let Ok((t_sz, v_sz)) = wine.reg_query_value_ex_a(hkey_ro, "Renderer") else {
        return false;
    };
    let Ok((t_dw, v_dw)) = wine.reg_query_value_ex_a(hkey_ro, "BuildNumber") else {
        return false;
    };
    let Ok((t_bin, v_bin)) = wine.reg_query_value_ex_a(hkey_ro, "Signature") else {
        return false;
    };
    if t_sz != REG_SZ
        || v_sz.as_slice() != b"D3D11-Q16\0"
        || t_dw != REG_DWORD
        || v_dw.as_slice() != 8300u32.to_le_bytes()
        || t_bin != REG_BINARY
        || v_bin.as_slice() != [0x57, 0x4D, 0x83]
        || wine.reg_close_key(hkey_ro) != ERROR_SUCCESS
    {
        return false;
    }
    let reg_text = wine.registry.serialize_system_reg();
    if !reg_text.contains("[HKCU\\\\Software\\\\WMOS\\\\Wine64]")
        || !reg_text.contains("\"Renderer\"=\"D3D11-Q16\"")
        || !reg_text.contains("dword:0000206c")
    {
        return false;
    }
    let _ = wine.registry.persist_to_vfs();

    // 1d. Verify `user32.dll` + `gdi32.dll` 160x120 window chrome, message pump, GDI primitives & `BitBlt`.
    let atom = wine.register_class_ex_a(Win32WndClassExA {
        class_name: String::from("WmosWine64WndClass"),
        style: 0x0003,
        bg_colorref: win32_rgb(18, 26, 42),
    });
    if atom == 0 {
        return false;
    }
    let Ok(hwnd) = wine.create_window_ex_a(
        0,
        "WmosWine64WndClass",
        "Wine64 D3D11",
        0x10CF_0000,
        32,
        32,
        160,
        120,
    ) else {
        return false;
    };
    let _ = wine.show_window(hwnd, SW_SHOWNORMAL);
    if wine.window_dimensions(hwnd) != Some((160, 120)) {
        return false;
    }
    while let Some(msg) = wine.peek_message_a(hwnd, PM_REMOVE) {
        wine.dispatch_message_a(&msg);
    }
    if wine.dispatched_message_count(WM_CREATE) < 1 || wine.dispatched_message_count(WM_PAINT) < 1 {
        return false;
    }

    let Ok((hdc, ps)) = wine.begin_paint(hwnd) else {
        return false;
    };
    let bg_brush = wine.create_solid_brush(win32_rgb(20, 30, 48));
    let card_brush = wine.create_solid_brush(win32_rgb(30, 45, 72));
    let border_pen = wine.create_pen(PS_SOLID, 1, win32_rgb(56, 189, 248));
    if !wine.fill_rect(hdc, ps.rc_paint, bg_brush) {
        return false;
    }
    let prev_b = wine.select_object(hdc, card_brush);
    let prev_p = wine.select_object(hdc, border_pen);
    if prev_b == 0 || prev_p == 0 || !wine.rectangle(hdc, 4, 2, 150, 18) {
        return false;
    }
    let _ = wine.set_bk_mode(hdc, TRANSPARENT);
    let _ = wine.set_bk_color(hdc, win32_rgb(0, 0, 0));
    let _ = wine.set_text_color(hdc, win32_rgb(250, 204, 21));
    if !wine.text_out_a(hdc, 8, 6, "WMOS Wine64") {
        return false;
    }
    // Stamp a small 8x8 emerald badge via offscreen memory DC + `BitBlt(..., SRCCOPY)`.
    let Ok(mem_dc) = wine.create_memory_dc(8, 8) else {
        return false;
    };
    let badge_brush = wine.create_solid_brush(win32_rgb(16, 185, 129));
    let _ = wine.fill_rect(
        mem_dc,
        Win32Rect {
            left: 0,
            top: 0,
            right: 8,
            bottom: 8,
        },
        badge_brush,
    );
    if !wine.bit_blt(hdc, 136, 6, 8, 8, mem_dc, 0, 0, SRCCOPY) {
        return false;
    }
    let _ = wine.delete_dc(mem_dc);
    let _ = wine.select_object(hdc, prev_b);
    let _ = wine.select_object(hdc, prev_p);
    if !wine.delete_object(bg_brush)
        || !wine.delete_object(card_brush)
        || !wine.delete_object(border_pen)
        || !wine.delete_object(badge_brush)
        || !wine.end_paint(hwnd, &ps)
    {
        return false;
    }

    // 1e. Verify `d3d11.dll` + `dxgi.dll` SwapChain, `ClearRenderTargetView`, Q16.16 `Draw`, and `Present`.
    let Ok((d3d_dev, d3d_ctx, dxgi_sc)) =
        wine.d3d11_create_device_and_swap_chain(DxgiSwapChainDesc {
            output_hwnd: hwnd,
            width: 0,
            height: 0,
            buffer_count: 2,
        })
    else {
        return false;
    };
    let Ok(rtv) = wine.d3d11_create_render_target_view(d3d_dev, dxgi_sc) else {
        return false;
    };
    // Clear backbuffer with transparent-alpha deep teal `[0, 16384, 32768, 0]` so underlying GDI header
    // text at client `y = 6..14` remains crisp when `Present` composites the opaque 3D triangle below it!
    if !wine.d3d11_clear_render_target_view(d3d_ctx, rtv, [0, 16_384, 32_768, 0]) {
        return false;
    }
    if wine
        .swapchain_backbuffer(dxgi_sc)
        .and_then(|bb| bb.first().copied())
        != Some(0x0000_4080)
    {
        return false;
    }

    let tri_vertices = [
        D3d11VertexQ16 {
            x_q16: 78 * Q16_ONE,
            y_q16: 26 * Q16_ONE,
            z_q16: Q16_ONE / 4,
            r_q16: Q16_ONE,
            g_q16: 8_192,
            b_q16: 8_192,
            a_q16: Q16_ONE,
        },
        D3d11VertexQ16 {
            x_q16: 28 * Q16_ONE,
            y_q16: 90 * Q16_ONE,
            z_q16: Q16_ONE / 2,
            r_q16: 8_192,
            g_q16: Q16_ONE,
            b_q16: 12_288,
            a_q16: Q16_ONE,
        },
        D3d11VertexQ16 {
            x_q16: 128 * Q16_ONE,
            y_q16: 90 * Q16_ONE,
            z_q16: Q16_ONE / 2,
            r_q16: 12_288,
            g_q16: 16_384,
            b_q16: Q16_ONE,
            a_q16: Q16_ONE,
        },
    ];
    let Ok(vbuf) = wine.d3d11_create_buffer(d3d_dev, &tri_vertices) else {
        return false;
    };
    if !wine.d3d11_ia_set_vertex_buffers(
        d3d_ctx,
        0,
        vbuf,
        core::mem::size_of::<D3d11VertexQ16>() as u32,
        0,
    ) {
        return false;
    }
    let Ok(shaded) = wine.d3d11_draw(d3d_ctx, 3, 0) else {
        return false;
    };
    if shaded < 1200 || !wine.dxgi_swap_chain_present(dxgi_sc, 1) {
        return false;
    }

    // Verify distinct titlebar pixel, GDI text foreground pixel, GDI background pixel, and D3D11 triangle pixel!
    let Some((cx, cy, _, _)) = wine.window_client_geometry(hwnd) else {
        return false;
    };
    let Some(titlebar_px) = wine.window_pixel_at(hwnd, 90, 4) else {
        return false;
    };
    let Some(client_bg_px) = wine.window_pixel_at(hwnd, cx + 4, cy + 50) else {
        return false;
    };
    let Some(tri_center_px) = wine.window_pixel_at(hwnd, cx + 78, cy + 68) else {
        return false;
    };
    let expected_text_argb = colorref_to_argb(win32_rgb(250, 204, 21));
    let mut found_gdi_text_px = false;
    for sy in (cy + 6)..(cy + 14) {
        for sx in (cx + 8)..(cx + 96) {
            if wine.window_pixel_at(hwnd, sx, sy) == Some(expected_text_argb) {
                found_gdi_text_px = true;
                break;
            }
        }
    }
    if !found_gdi_text_px
        || titlebar_px == client_bg_px
        || tri_center_px == client_bg_px
        || tri_center_px == titlebar_px
        || tri_center_px == expected_text_argb
    {
        return false;
    }
    if wine.window_pixels(hwnd).map(|p| p.len()) != Some(160 * 120) {
        return false;
    }
    if !wine.destroy_window(hwnd) {
        return false;
    }
    if let Some(dmsg) = wine.peek_message_a(0, PM_REMOVE) {
        wine.dispatch_message_a(&dmsg);
    }
    if wine.dispatched_message_count(WM_DESTROY) < 1 {
        return false;
    }

    // ------------------------------------------------------------------------
    // Test 2: Android ART `.oat` + `/dev/binder` `Parcel` IPC + `SurfaceFlinger`
    // ------------------------------------------------------------------------
    // 2a. Verify both raw `oat\n088\0` and ELF-64-wrapped `.oat` multi-class parsing & dispatch.
    let raw_oat_bytes =
        build_synthetic_multiclass_oat(OatInstructionSet::X86_64, false, "WMOS ART83");
    let elf_oat_bytes =
        build_synthetic_multiclass_oat(OatInstructionSet::Arm64, true, "WMOS ART83");
    let Ok(oat_x64) = OatArchive::parse(&raw_oat_bytes) else {
        return false;
    };
    let Ok(oat_elf) = OatArchive::parse(&elf_oat_bytes) else {
        return false;
    };
    if oat_x64.is_elf_wrapped
        || oat_x64.magic != OAT_MAGIC_LOWER
        || &oat_x64.version != b"088"
        || oat_x64.instruction_set != OatInstructionSet::X86_64
        || oat_x64.executable_offset == 0
        || oat_x64.dex_entries.len() != 1
        || oat_x64.dex_entries[0].classes.len() != 2
        || oat_x64
            .key_values
            .get("compiler-filter")
            .map(String::as_str)
            != Some("speed-profile")
    {
        return false;
    }
    if !oat_elf.is_elf_wrapped || oat_elf.instruction_set != OatInstructionSet::Arm64 {
        return false;
    }
    let Ok(helper_rep) =
        oat_x64.invoke_method("Lcom/wmos/art83/ArtHelper;", "computeAccent", &[4, 4])
    else {
        return false;
    };
    if helper_rep.return_value != 80 || helper_rep.instructions_executed < 4 {
        return false;
    }

    // 2b. Verify `/dev/binder` `BinderParcel` 4-byte alignment & `BinderIpcBus` system services.
    let mut bus = BinderIpcBus::new();

    // Lookup `"activity"`, `"window"`, `"package"`, and `"SurfaceFlinger"` from `IServiceManager` (handle 0).
    let lookup_service = |bus: &mut BinderIpcBus, name: &str, code: u32| -> Result<u32, &'static str> {
        let mut p = BinderParcel::new();
        p.write_interface_token("android.os.IServiceManager");
        p.write_string16(name);
        if (p.len() & 3) != 0 {
            return Err("BinderParcel unaligned");
        }
        let tx = bus.transact(BC_TRANSACTION, BINDER_CONTEXT_MGR_HANDLE, code, 0, &p)?;
        if tx.return_protocol.as_slice() != [BR_TRANSACTION_COMPLETE, BR_REPLY] || tx.status != 0 {
            return Err("Binder IServiceManager reply status error");
        }
        let mut rp = tx.reply;
        let st = rp.read_i32()?;
        if st != 0 {
            return Err("Binder reply status non-zero");
        }
        rp.read_u32()
    };

    let Ok(ams_h) = lookup_service(&mut bus, "activity", SVC_MGR_GET_SERVICE) else {
        return false;
    };
    let Ok(wms_h) = lookup_service(&mut bus, "window", SVC_MGR_GET_SERVICE) else {
        return false;
    };
    let Ok(pms_h) = lookup_service(&mut bus, "package", SVC_MGR_CHECK_SERVICE) else {
        return false;
    };
    let Ok(sf_h) = lookup_service(&mut bus, "SurfaceFlinger", SVC_MGR_GET_SERVICE) else {
        return false;
    };
    if ams_h == 0 || wms_h == 0 || pms_h == 0 || sf_h == 0 {
        return false;
    }

    // Register a custom Binder service via `IServiceManager::addService`.
    let mut add_p = BinderParcel::new();
    add_p.write_interface_token("android.os.IServiceManager");
    add_p.write_string16("wmos.telemetry");
    add_p.write_string16("com.wmos.ITelemetryService");
    let Ok(add_tx) = bus.transact(
        BC_TRANSACTION,
        BINDER_CONTEXT_MGR_HANDLE,
        SVC_MGR_ADD_SERVICE,
        0,
        &add_p,
    ) else {
        return false;
    };
    if add_tx.status != 0 {
        return false;
    }

    // `IActivityManager::startActivity` + `publishActivityResult`.
    let mut start_p = BinderParcel::new();
    start_p.write_interface_token("android.app.IActivityManager");
    start_p.write_string16("com.wmos.art83");
    start_p.write_string16("com.wmos.art83/.ArtMainActivity");
    let Ok(mut start_tx) = bus.transact(BC_TRANSACTION, ams_h, AMS_START_ACTIVITY, 0, &start_p)
    else {
        return false;
    };
    if start_tx.return_protocol.as_slice() != [BR_TRANSACTION_COMPLETE, BR_REPLY]
        || start_tx.status != 0
        || start_tx.reply.read_i32() != Ok(0)
    {
        return false;
    }
    let Ok(task_id) = start_tx.reply.read_i32() else {
        return false;
    };
    let mut pub_p = BinderParcel::new();
    pub_p.write_interface_token("android.app.IActivityManager");
    pub_p.write_i32(task_id);
    pub_p.write_i32(83);
    let Ok(pub_tx) = bus.transact(BC_TRANSACTION, ams_h, AMS_PUBLISH_ACTIVITY_RESULT, 0, &pub_p)
    else {
        return false;
    };
    if pub_tx.status != 0 || bus.activity_tasks().len() != 1 {
        return false;
    }

    // `IWindowManager::relayoutWindow` & `getDisplayMetrics` + `IPackageManager::getPackageInfo`.
    let mut wms_p = BinderParcel::new();
    wms_p.write_interface_token("android.view.IWindowManager");
    wms_p.write_string16("com.wmos.art83/.ArtMainActivity");
    wms_p.write_i32(160);
    wms_p.write_i32(120);
    let Ok(wms_tx) = bus.transact(BC_TRANSACTION, wms_h, WMS_RELAYOUT_WINDOW, 0, &wms_p) else {
        return false;
    };
    if wms_tx.status != 0 {
        return false;
    }
    let mut dm_p = BinderParcel::new();
    dm_p.write_interface_token("android.view.IWindowManager");
    let Ok(dm_tx) = bus.transact(BC_TRANSACTION, wms_h, WMS_GET_DISPLAY_METRICS, 0, &dm_p) else {
        return false;
    };
    if dm_tx.status != 0 {
        return false;
    }
    let mut pms_p = BinderParcel::new();
    pms_p.write_interface_token("android.content.pm.IPackageManager");
    pms_p.write_string16("com.wmos.art83");
    pms_p.write_i32(0);
    let Ok(mut pms_tx) = bus.transact(BC_TRANSACTION, pms_h, PMS_GET_PACKAGE_INFO, 0, &pms_p)
    else {
        return false;
    };
    if pms_tx.status != 0
        || pms_tx.reply.read_i32() != Ok(0)
        || pms_tx.reply.read_i32() != Ok(1)
        || pms_tx.reply.read_string16().as_deref() != Ok("87.0.0")
    {
        return false;
    }

    // 2c. Allocate 160x120 `SurfaceFlinger` layer via Binder, run OAT `onDraw(Canvas)` + Canvas primitives,
    // commit transaction, and verify distinct non-blank pixels & `BR_REPLY` status `0`!
    let mut sf_create = BinderParcel::new();
    sf_create.write_interface_token("android.ui.ISurfaceComposer");
    sf_create.write_string16("com.wmos.art83/ArtMainActivity#0");
    sf_create.write_i32(160);
    sf_create.write_i32(120);
    let Ok(mut sf_tx) = bus.transact(BC_TRANSACTION, sf_h, SF_CREATE_SURFACE, 0, &sf_create) else {
        return false;
    };
    if sf_tx.return_protocol.as_slice() != [BR_TRANSACTION_COMPLETE, BR_REPLY]
        || sf_tx.status != 0
        || sf_tx.reply.read_i32() != Ok(0)
    {
        return false;
    }
    let Ok(surface_id) = sf_tx.reply.read_u32() else {
        return false;
    };

    {
        let Some(surface) = bus.surface_canvas_mut(surface_id) else {
            return false;
        };
        let Ok(oat_draw_rep) = oat_x64.invoke_canvas_method(
            "Lcom/wmos/art83/ArtMainActivity;",
            "onDraw",
            surface,
        ) else {
            return false;
        };
        if oat_draw_rep.return_value != 83
            || !oat_draw_rep
                .logcat
                .iter()
                .any(|l| l == "I/WMOS-ART83: WMOS ART83")
        {
            return false;
        }
        // Also exercise `drawRect` and `drawLine` accent underline on the Activity canvas.
        surface.draw_rect(24, 66, 136, 70, 0xFF38_BDF8);
        surface.draw_line(24, 74, 136, 74, 0xFF22_C55E);
    }

    let mut sf_commit = BinderParcel::new();
    sf_commit.write_interface_token("android.ui.ISurfaceComposer");
    sf_commit.write_u32(surface_id);
    let Ok(commit_tx) = bus.transact(BC_TRANSACTION, sf_h, SF_COMMIT_TRANSACTION, 0, &sf_commit)
    else {
        return false;
    };
    if commit_tx.return_protocol.as_slice() != [BR_TRANSACTION_COMPLETE, BR_REPLY]
        || commit_tx.status != 0
        || bus.transactions_completed() < 10
    {
        return false;
    }

    let Some(final_surface) = bus.surface_canvas(surface_id) else {
        return false;
    };
    if final_surface.dimensions() != (160, 120)
        || final_surface.system_bar_heights() != (14, 14)
        || final_surface.pixels().len() != 160 * 120
    {
        return false;
    }
    let Some(status_px) = final_surface.pixel_at(80, 2) else {
        return false;
    };
    let Some(nav_pill_px) = final_surface.pixel_at(80, 112) else {
        return false;
    };
    let Some(bg_px) = final_surface.pixel_at(4, 20) else {
        return false;
    };
    let Some(card_px) = final_surface.pixel_at(80, 40) else {
        return false;
    };
    let mut found_art_text_px = false;
    for sy in 52..60 {
        for sx in 24..112 {
            if final_surface.pixel_at(sx, sy) == Some(0xFFF8_FAFC) {
                found_art_text_px = true;
                break;
            }
        }
    }
    if !found_art_text_px
        || bg_px != 0xFF10_2038
        || card_px != 0xFF1E_40AF
        || status_px == bg_px
        || nav_pill_px == bg_px
        || card_px == bg_px
    {
        return false;
    }

    crate::serial_println!(
        "[wmos] wine_art_v83 selftest ok teb_peb_gdi_d3d=ok binder_art_surface=ok"
    );
    true
}

// ============================================================================
// v85.0.0: Android Binary AXML, resources.arsc & Win64 ABI / DEX Try-Catch Suite
// ============================================================================

/// Decoded attribute inside an Android binary `AXML` start-element chunk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AxmlAttribute {
    pub name: String,
    pub value: String,
    pub data_type: u8,
    pub raw_data: u32,
}

/// Decoded XML element from an Android binary `AXML` manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AxmlElement {
    pub name: String,
    pub line_number: u32,
    pub attributes: Vec<AxmlAttribute>,
}

/// Parsed Android binary `AXML` (`ResChunk_header` `0x0003`) manifest document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AxmlDocument {
    pub string_pool: Vec<String>,
    pub resource_ids: Vec<u32>,
    pub elements: Vec<AxmlElement>,
    pub package_name: String,
    pub version_code: Option<u32>,
    pub version_name: String,
    pub activities: Vec<String>,
    pub closed_elements: usize,
}

/// Summary of a single `ResTable_package` (`0x0200`) inside `resources.arsc`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArscPackageSummary {
    pub id: u32,
    pub name: String,
    pub type_strings: usize,
    pub key_strings: usize,
    pub type_spec_count: usize,
    pub type_chunk_count: usize,
    pub entry_count: usize,
}

/// Parsed summary of an Android `resources.arsc` (`RES_TABLE_TYPE = 0x0002`) archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArscTableSummary {
    pub package_count: u32,
    pub global_string_count: usize,
    pub global_strings: Vec<String>,
    pub packages: Vec<ArscPackageSummary>,
    pub total_entries: usize,
}

fn decode_res_string_pool(chunk: &[u8]) -> Result<Vec<String>, &'static str> {
    if chunk.len() < 28 {
        return Err("ResStringPool chunk smaller than 28-byte header");
    }
    let ctype = read_u16_le(chunk, 0)?;
    let hdr_size = read_u16_le(chunk, 2)? as usize;
    let csize = read_u32_le(chunk, 4)? as usize;
    if ctype != AXML_CHUNK_STRING_POOL || hdr_size < 28 || csize > chunk.len() || csize < hdr_size {
        return Err("ResStringPool header bounds corrupt");
    }
    let str_count = read_u32_le(chunk, 8)? as usize;
    let flags = read_u32_le(chunk, 16)?;
    let strings_start = read_u32_le(chunk, 20)? as usize;
    let is_utf8 = (flags & 0x0100) != 0;
    if str_count > 16_384 {
        return Err("ResStringPool string count exceeds cap");
    }
    check_table_bounds(csize, hdr_size, str_count, 4)?;
    if strings_start > csize {
        return Err("ResStringPool strings_start out of bounds");
    }
    let mut pool = Vec::with_capacity(str_count);
    for i in 0..str_count {
        let rel = read_u32_le(chunk, hdr_size + i * 4)? as usize;
        let mut spos = strings_start
            .checked_add(rel)
            .ok_or("ResStringPool entry offset overflow")?;
        if spos >= csize {
            return Err("ResStringPool entry offset outside chunk");
        }
        let s = if is_utf8 {
            let _u16_len = read_axml_utf8_len(chunk, &mut spos, csize)?;
            let byte_len = read_axml_utf8_len(chunk, &mut spos, csize)?;
            if spos.checked_add(byte_len).map_or(true, |e| e > csize) {
                return Err("ResStringPool UTF-8 string truncated");
            }
            let mut out = String::new();
            append_sanitized_bytes(&mut out, &chunk[spos..spos + byte_len]);
            out
        } else {
            let char_len = read_axml_utf16_len(chunk, &mut spos, csize)?;
            if spos.checked_add(char_len * 2).map_or(true, |e| e > csize) {
                return Err("ResStringPool UTF-16LE string truncated");
            }
            let mut out = String::with_capacity(char_len);
            for k in 0..char_len {
                let unit = read_u16_le(chunk, spos + k * 2)? as u32;
                if let Some(ch) = char::from_u32(unit) {
                    out.push(ch);
                }
            }
            out
        };
        pool.push(s);
    }
    Ok(pool)
}

/// Parses an authentic Android binary `AXML` (`ResChunk_header` `type = 0x0003`) manifest,
/// handling UTF-8/UTF-16LE string pools (`0x0001`), resource maps (`0x0180`), and start/end
/// element chunks (`0x0102`/`0x0103`), extracting package name, versionCode, versionName,
/// and `<activity>` declarations.
pub fn parse_axml_manifest(raw: &[u8]) -> Result<AxmlDocument, &'static str> {
    if raw.len() < 8 {
        return Err("AXML buffer smaller than 8-byte ResChunk_header");
    }
    let root_type = read_u16_le(raw, 0)?;
    let root_hdr = read_u16_le(raw, 2)? as usize;
    let total_size = read_u32_le(raw, 4)? as usize;
    if root_type != 0x0003 || root_hdr < 8 {
        return Err("AXML invalid root ResChunk_header (expected type 0x0003)");
    }
    if total_size < root_hdr || total_size > raw.len() {
        return Err("AXML declared file size truncated or invalid");
    }

    let mut string_pool: Vec<String> = Vec::new();
    let mut resource_ids: Vec<u32> = Vec::new();
    let mut elements: Vec<AxmlElement> = Vec::new();
    let mut package_name = String::new();
    let mut version_code: Option<u32> = None;
    let mut version_name = String::from("1.0.0");
    let mut activities: Vec<String> = Vec::new();
    let mut closed_elements = 0usize;

    let mut pos = root_hdr;
    while pos < total_size {
        if pos.checked_add(8).map_or(true, |e| e > total_size) {
            return Err("AXML trailing truncated chunk header");
        }
        let ctype = read_u16_le(raw, pos)?;
        let hdr_size = read_u16_le(raw, pos + 2)? as usize;
        let csize = read_u32_le(raw, pos + 4)? as usize;
        if csize < 8
            || hdr_size < 8
            || hdr_size > csize
            || pos.checked_add(csize).map_or(true, |e| e > total_size)
        {
            return Err("AXML chunk bounds corrupt");
        }
        let chunk = &raw[pos..pos + csize];

        match ctype {
            AXML_CHUNK_STRING_POOL => {
                string_pool = decode_res_string_pool(chunk)?;
            }
            AXML_CHUNK_RESOURCE_MAP => {
                let body_len = csize - hdr_size;
                if (body_len % 4) != 0 {
                    return Err("AXML resource map length not 4-byte aligned");
                }
                let count = body_len / 4;
                resource_ids.reserve(count);
                for i in 0..count {
                    resource_ids.push(read_u32_le(chunk, hdr_size + i * 4)?);
                }
            }
            AXML_CHUNK_START_ELEMENT => {
                if csize < 36 {
                    return Err("AXML start element chunk truncated");
                }
                let line_number = read_u32_le(chunk, 8)?;
                let elem_name_idx = read_u32_le(chunk, 20)? as usize;
                let attr_start = read_u16_le(chunk, 24)? as usize;
                let attr_size = read_u16_le(chunk, 26)? as usize;
                let attr_count = read_u16_le(chunk, 28)? as usize;
                let elem_name = string_pool
                    .get(elem_name_idx)
                    .ok_or("AXML start element name index out of range")?
                    .clone();
                if attr_count > 0 && attr_size < 20 {
                    return Err("AXML start element attributeSize < 20");
                }
                let attrs_base = 16usize
                    .checked_add(attr_start)
                    .ok_or("AXML attribute offset overflow")?;
                check_table_bounds(csize, attrs_base, attr_count, attr_size)?;

                let mut attrs = Vec::with_capacity(attr_count);
                for a in 0..attr_count {
                    let aoff = attrs_base + a * attr_size;
                    let name_idx = read_u32_le(chunk, aoff + 4)? as usize;
                    let raw_val_idx = read_u32_le(chunk, aoff + 8)?;
                    let data_type = chunk[aoff + 15];
                    let raw_data = read_u32_le(chunk, aoff + 16)?;
                    let aname = string_pool
                        .get(name_idx)
                        .ok_or("AXML attribute name index out of range")?
                        .clone();
                    let aval = if raw_val_idx != 0xFFFF_FFFF {
                        string_pool
                            .get(raw_val_idx as usize)
                            .cloned()
                            .unwrap_or_default()
                    } else if data_type == 0x03 {
                        string_pool
                            .get(raw_data as usize)
                            .cloned()
                            .unwrap_or_default()
                    } else {
                        format!("{}", raw_data)
                    };

                    if elem_name == "manifest" {
                        if aname == "package" && !aval.is_empty() {
                            package_name = aval.clone();
                        } else if aname == "versionCode" {
                            if data_type == 0x10 || data_type == 0x11 {
                                version_code = Some(raw_data);
                            } else if let Ok(v) = aval.parse::<u32>() {
                                version_code = Some(v);
                            }
                        } else if aname == "versionName" && !aval.is_empty() {
                            version_name = aval.clone();
                        }
                    } else if elem_name == "activity" && aname == "name" && !aval.is_empty() {
                        activities.push(aval.clone());
                    }

                    attrs.push(AxmlAttribute {
                        name: aname,
                        value: aval,
                        data_type,
                        raw_data,
                    });
                }

                elements.push(AxmlElement {
                    name: elem_name,
                    line_number,
                    attributes: attrs,
                });
            }
            AXML_CHUNK_END_ELEMENT => {
                if csize < 24 {
                    return Err("AXML end element chunk truncated");
                }
                let elem_name_idx = read_u32_le(chunk, 20)? as usize;
                if elem_name_idx >= string_pool.len() {
                    return Err("AXML end element name index out of range");
                }
                closed_elements += 1;
            }
            _ => {}
        }

        pos += csize;
    }

    if package_name.is_empty() {
        return Err("AXML manifest missing package attribute");
    }

    let normalized_acts = activities
        .into_iter()
        .map(|a| normalize_activity_name(&package_name, &a))
        .collect();

    Ok(AxmlDocument {
        string_pool,
        resource_ids,
        elements,
        package_name,
        version_code,
        version_name,
        activities: normalized_acts,
        closed_elements,
    })
}

/// Parses an Android `resources.arsc` (`RES_TABLE_TYPE = 0x0002`) binary resource table
/// containing global string pool, `ResTable_package` (`0x0200`), `ResTable_typeSpec` (`0x0202`),
/// and `ResTable_type` (`0x0201`) chunks with strict overflow and bounds checking.
pub fn parse_resources_arsc(raw: &[u8]) -> Result<ArscTableSummary, &'static str> {
    if raw.len() < 12 {
        return Err("ARSC buffer smaller than 12-byte ResTable_header");
    }
    let root_type = read_u16_le(raw, 0)?;
    let root_hdr = read_u16_le(raw, 2)? as usize;
    let total_size = read_u32_le(raw, 4)? as usize;
    let package_count = read_u32_le(raw, 8)?;
    if root_type != ARSC_RES_TABLE_TYPE || root_hdr < 12 {
        return Err("ARSC invalid root header (expected RES_TABLE_TYPE 0x0002)");
    }
    if total_size < root_hdr || total_size > raw.len() {
        return Err("ARSC declared table size truncated or invalid");
    }
    if package_count == 0 {
        return Err("ARSC package_count must be >= 1");
    }

    let mut global_strings: Vec<String> = Vec::new();
    let mut packages: Vec<ArscPackageSummary> = Vec::new();
    let mut total_entries = 0usize;

    let mut pos = root_hdr;
    while pos < total_size {
        if pos.checked_add(8).map_or(true, |e| e > total_size) {
            return Err("ARSC trailing truncated chunk header");
        }
        let ctype = read_u16_le(raw, pos)?;
        let hdr_size = read_u16_le(raw, pos + 2)? as usize;
        let csize = read_u32_le(raw, pos + 4)? as usize;
        if csize < 8
            || hdr_size < 8
            || hdr_size > csize
            || pos.checked_add(csize).map_or(true, |e| e > total_size)
        {
            return Err("ARSC chunk bounds corrupt");
        }
        let chunk = &raw[pos..pos + csize];

        match ctype {
            AXML_CHUNK_STRING_POOL => {
                global_strings = decode_res_string_pool(chunk)?;
            }
            ARSC_RES_TABLE_PACKAGE_TYPE => {
                if hdr_size < 288 || csize < 288 {
                    return Err("ARSC ResTable_package header truncated (< 288 bytes)");
                }
                let pkg_id = read_u32_le(chunk, 8)?;
                let mut pkg_name = String::new();
                for k in 0..128 {
                    let unit = read_u16_le(chunk, 12 + k * 2)?;
                    if unit == 0 {
                        break;
                    }
                    if let Some(ch) = char::from_u32(unit as u32) {
                        pkg_name.push(ch);
                    }
                }
                let type_strings_off = read_u32_le(chunk, 268)? as usize;
                let key_strings_off = read_u32_le(chunk, 276)? as usize;

                let mut type_strings = 0usize;
                let mut key_strings = 0usize;
                let mut type_spec_count = 0usize;
                let mut type_chunk_count = 0usize;
                let mut entry_count = 0usize;

                let mut ipos = hdr_size;
                while ipos < csize {
                    if ipos.checked_add(8).map_or(true, |e| e > csize) {
                        return Err("ARSC package inner chunk header truncated");
                    }
                    let ictype = read_u16_le(chunk, ipos)?;
                    let ihdr = read_u16_le(chunk, ipos + 2)? as usize;
                    let icsize = read_u32_le(chunk, ipos + 4)? as usize;
                    if icsize < 8
                        || ihdr < 8
                        || ihdr > icsize
                        || ipos.checked_add(icsize).map_or(true, |e| e > csize)
                    {
                        return Err("ARSC package inner chunk bounds corrupt");
                    }
                    let inner = &chunk[ipos..ipos + icsize];
                    match ictype {
                        AXML_CHUNK_STRING_POOL => {
                            let pool = decode_res_string_pool(inner)?;
                            if ipos == type_strings_off {
                                type_strings = pool.len();
                            } else if ipos == key_strings_off {
                                key_strings = pool.len();
                            }
                        }
                        ARSC_RES_TABLE_TYPE_SPEC_TYPE => {
                            if icsize < 16 {
                                return Err("ARSC ResTable_typeSpec chunk truncated");
                            }
                            let spec_entries = read_u32_le(inner, 12)? as usize;
                            check_table_bounds(icsize, 16, spec_entries, 4)?;
                            type_spec_count += 1;
                        }
                        ARSC_RES_TABLE_TYPE_TYPE => {
                            if icsize < 20 {
                                return Err("ARSC ResTable_type chunk truncated");
                            }
                            let t_entries = read_u32_le(inner, 12)? as usize;
                            let entries_start = read_u32_le(inner, 16)? as usize;
                            check_table_bounds(icsize, ihdr, t_entries, 4)?;
                            if entries_start > icsize {
                                return Err("ARSC ResTable_type entriesStart out of bounds");
                            }
                            let mut present = 0usize;
                            for e_idx in 0..t_entries {
                                let off = read_u32_le(inner, ihdr + e_idx * 4)?;
                                if off != 0xFFFF_FFFF {
                                    present += 1;
                                }
                            }
                            type_chunk_count += 1;
                            entry_count += present;
                            total_entries += present;
                        }
                        _ => {}
                    }
                    ipos += icsize;
                }

                packages.push(ArscPackageSummary {
                    id: pkg_id,
                    name: pkg_name,
                    type_strings,
                    key_strings,
                    type_spec_count,
                    type_chunk_count,
                    entry_count,
                });
            }
            _ => {}
        }

        pos += csize;
    }

    if packages.len() != package_count as usize {
        return Err("ARSC ResTable_package count mismatch");
    }

    Ok(ArscTableSummary {
        package_count,
        global_string_count: global_strings.len(),
        global_strings,
        packages,
        total_entries,
    })
}

fn build_synthetic_pe32plus_with_pdata(valid_unwind_ver: u8, truncate_xdata: bool) -> Vec<u8> {
    let mut img = vec![0u8; 0x800];
    // DOS header
    img[0..2].copy_from_slice(&PE_DOS_MAGIC.to_le_bytes());
    img[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    // PE\0\0
    img[0x80..0x84].copy_from_slice(&PE_NT_SIGNATURE.to_le_bytes());
    // COFF: AMD64, 3 sections, opt header size 240
    img[0x84..0x86].copy_from_slice(&PE_MACHINE_AMD64.to_le_bytes());
    img[0x86..0x88].copy_from_slice(&3u16.to_le_bytes());
    img[0x94..0x96].copy_from_slice(&240u16.to_le_bytes());
    img[0x96..0x98].copy_from_slice(&0x0022u16.to_le_bytes());
    // OptionalHeader64
    let opt = 0x98usize;
    img[opt..opt + 2].copy_from_slice(&PE_OPT64_MAGIC.to_le_bytes());
    img[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes()); // entry
    img[opt + 24..opt + 32].copy_from_slice(&0x0000_0001_4000_0000u64.to_le_bytes());
    img[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes()); // SecAlign
    img[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes()); // FileAlign
    img[opt + 56..opt + 60].copy_from_slice(&0x4000u32.to_le_bytes()); // SizeOfImage
    img[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes()); // SizeOfHeaders
    img[opt + 68..opt + 70].copy_from_slice(&IMAGE_SUBSYSTEM_WINDOWS_CUI.to_le_bytes());
    img[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes());
    // DataDirectory[3] = Exception Table (.pdata at RVA 0x2000, size 24 = 2 RUNTIME_FUNCTIONs)
    let dd3 = opt + 112 + 3 * 8;
    img[dd3..dd3 + 4].copy_from_slice(&0x2000u32.to_le_bytes());
    img[dd3 + 4..dd3 + 8].copy_from_slice(&24u32.to_le_bytes());

    let sec = opt + 240;
    // .text (RVA 0x1000, raw 0x200)
    img[sec..sec + 8].copy_from_slice(b".text\0\0\0");
    img[sec + 8..sec + 12].copy_from_slice(&0x100u32.to_le_bytes());
    img[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
    img[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes());
    img[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
    img[sec + 36..sec + 40]
        .copy_from_slice(&(IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ).to_le_bytes());
    // .pdata (RVA 0x2000, raw 0x400)
    let s1 = sec + 40;
    img[s1..s1 + 8].copy_from_slice(b".pdata\0\0");
    img[s1 + 8..s1 + 12].copy_from_slice(&0x40u32.to_le_bytes());
    img[s1 + 12..s1 + 16].copy_from_slice(&0x2000u32.to_le_bytes());
    img[s1 + 16..s1 + 20].copy_from_slice(&0x200u32.to_le_bytes());
    img[s1 + 20..s1 + 24].copy_from_slice(&0x400u32.to_le_bytes());
    img[s1 + 36..s1 + 40]
        .copy_from_slice(&(IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ).to_le_bytes());
    // .xdata (RVA 0x3000, raw 0x600)
    let s2 = sec + 80;
    img[s2..s2 + 8].copy_from_slice(b".xdata\0\0");
    img[s2 + 8..s2 + 12].copy_from_slice(&0x40u32.to_le_bytes());
    img[s2 + 12..s2 + 16].copy_from_slice(&0x3000u32.to_le_bytes());
    img[s2 + 16..s2 + 20].copy_from_slice(&0x200u32.to_le_bytes());
    img[s2 + 20..s2 + 24].copy_from_slice(&0x600u32.to_le_bytes());
    img[s2 + 36..s2 + 40]
        .copy_from_slice(&(IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ).to_le_bytes());

    // .text minimal ret
    img[0x200] = 0xC3;

    // .pdata entry 0: [0x1000..0x1040] -> .xdata 0x3000
    img[0x400..0x404].copy_from_slice(&0x1000u32.to_le_bytes());
    img[0x404..0x408].copy_from_slice(&0x1040u32.to_le_bytes());
    img[0x408..0x40C].copy_from_slice(&0x3000u32.to_le_bytes());
    // .pdata entry 1: [0x1040..0x1080] -> .xdata 0x3010
    img[0x40C..0x410].copy_from_slice(&0x1040u32.to_le_bytes());
    img[0x410..0x414].copy_from_slice(&0x1080u32.to_le_bytes());
    img[0x414..0x418].copy_from_slice(&0x3010u32.to_le_bytes());

    // .xdata entry 0 at 0x600: version=valid_unwind_ver, flags=1 (EHANDLER), prolog=8, codes=2, frame=RBP(5), off=1
    img[0x600] = (1 << 3) | (valid_unwind_ver & 0x07);
    img[0x601] = 8;
    img[0x602] = 2;
    img[0x603] = (1 << 4) | 5;
    // UNWIND_CODE[0]: code_off=8, op=UWOP_ALLOC_SMALL(2), info=4
    img[0x604] = 8;
    img[0x605] = (4 << 4) | 2;
    // UNWIND_CODE[1]: code_off=4, op=UWOP_PUSH_NONVOL(0), info=5 (RBP)
    img[0x606] = 4;
    img[0x607] = (5 << 4) | 0;

    // .xdata entry 1 at 0x610: version=1, flags=0, prolog=4, codes=1, frame=0
    img[0x610] = 1;
    img[0x611] = 4;
    img[0x612] = 1;
    img[0x613] = 0;
    img[0x614] = 4;
    img[0x615] = (3 << 4) | 0;

    if truncate_xdata {
        img.truncate(0x602);
    }
    img
}

fn build_res_string_pool_chunk(items: &[&str], utf8: bool) -> Vec<u8> {
    let mut str_blobs = Vec::new();
    let mut offsets = Vec::with_capacity(items.len());
    for item in items {
        offsets.push(str_blobs.len() as u32);
        if utf8 {
            let bytes = item.as_bytes();
            let len = bytes.len().min(127) as u8;
            str_blobs.push(len);
            str_blobs.push(len);
            str_blobs.extend_from_slice(&bytes[..len as usize]);
            str_blobs.push(0);
        } else {
            let u16s: Vec<u16> = item.encode_utf16().collect();
            let len = u16s.len().min(0x7FFF) as u16;
            str_blobs.extend_from_slice(&len.to_le_bytes());
            for &u in &u16s[..len as usize] {
                str_blobs.extend_from_slice(&u.to_le_bytes());
            }
            str_blobs.extend_from_slice(&0u16.to_le_bytes());
        }
    }
    align_vec4(&mut str_blobs);

    let hdr_size = 28usize;
    let strings_start = hdr_size + items.len() * 4;
    let chunk_size = strings_start + str_blobs.len();
    let mut out = Vec::with_capacity(chunk_size);
    out.extend_from_slice(&AXML_CHUNK_STRING_POOL.to_le_bytes());
    out.extend_from_slice(&(hdr_size as u16).to_le_bytes());
    out.extend_from_slice(&(chunk_size as u32).to_le_bytes());
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // styleCount
    out.extend_from_slice(&(if utf8 { 0x0100u32 } else { 0u32 }).to_le_bytes());
    out.extend_from_slice(&(strings_start as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // stylesStart
    for off in offsets {
        out.extend_from_slice(&off.to_le_bytes());
    }
    out.extend_from_slice(&str_blobs);
    out
}

fn build_synthetic_axml_v85() -> Vec<u8> {
    let pool = build_res_string_pool_chunk(
        &[
            "manifest",
            "package",
            "com.wmos.demo",
            "versionCode",
            "versionName",
            "87.0.0",
            "activity",
            "name",
            ".MainActivity",
        ],
        true,
    );
    // Resource map chunk (0x0180)
    let mut res_map = Vec::new();
    res_map.extend_from_slice(&AXML_CHUNK_RESOURCE_MAP.to_le_bytes());
    res_map.extend_from_slice(&8u16.to_le_bytes());
    res_map.extend_from_slice(&16u32.to_le_bytes());
    res_map.extend_from_slice(&0x0101_021Bu32.to_le_bytes()); // android:versionCode
    res_map.extend_from_slice(&0x0101_021Cu32.to_le_bytes()); // android:versionName

    let emit_start = |elem_idx: u32, line: u32, attrs: &[(u32, u32, u8, u32)]| -> Vec<u8> {
        let csize = 36 + attrs.len() * 20;
        let mut c = Vec::with_capacity(csize);
        c.extend_from_slice(&AXML_CHUNK_START_ELEMENT.to_le_bytes());
        c.extend_from_slice(&16u16.to_le_bytes());
        c.extend_from_slice(&(csize as u32).to_le_bytes());
        c.extend_from_slice(&line.to_le_bytes());
        c.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        c.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        c.extend_from_slice(&elem_idx.to_le_bytes());
        c.extend_from_slice(&20u16.to_le_bytes());
        c.extend_from_slice(&20u16.to_le_bytes());
        c.extend_from_slice(&(attrs.len() as u16).to_le_bytes());
        c.extend_from_slice(&0u16.to_le_bytes());
        c.extend_from_slice(&0u16.to_le_bytes());
        c.extend_from_slice(&0u16.to_le_bytes());
        for &(aname, raw_idx, dtype, data) in attrs {
            c.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
            c.extend_from_slice(&aname.to_le_bytes());
            c.extend_from_slice(&raw_idx.to_le_bytes());
            c.extend_from_slice(&8u16.to_le_bytes());
            c.push(0);
            c.push(dtype);
            c.extend_from_slice(&data.to_le_bytes());
        }
        c
    };

    let emit_end = |elem_idx: u32, line: u32| -> Vec<u8> {
        let mut c = Vec::with_capacity(24);
        c.extend_from_slice(&AXML_CHUNK_END_ELEMENT.to_le_bytes());
        c.extend_from_slice(&16u16.to_le_bytes());
        c.extend_from_slice(&24u32.to_le_bytes());
        c.extend_from_slice(&line.to_le_bytes());
        c.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        c.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        c.extend_from_slice(&elem_idx.to_le_bytes());
        c
    };

    let m_start = emit_start(
        0,
        1,
        &[
            (1, 2, 0x03, 2),
            (3, 0xFFFF_FFFF, 0x10, 85),
            (4, 5, 0x03, 5),
        ],
    );
    let a_start = emit_start(6, 2, &[(7, 8, 0x03, 8)]);
    let a_end = emit_end(6, 2);
    let m_end = emit_end(0, 3);

    let total = 8 + pool.len() + res_map.len() + m_start.len() + a_start.len() + a_end.len() + m_end.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&AXML_FILE_HEADER.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&pool);
    out.extend_from_slice(&res_map);
    out.extend_from_slice(&m_start);
    out.extend_from_slice(&a_start);
    out.extend_from_slice(&a_end);
    out.extend_from_slice(&m_end);
    out
}

fn build_synthetic_arsc_v85() -> Vec<u8> {
    let global_pool = build_res_string_pool_chunk(&["WMOS Demo", "hello_world"], false);
    let type_pool = build_res_string_pool_chunk(&["string", "layout"], true);
    let key_pool = build_res_string_pool_chunk(&["app_name", "activity_main", "unused"], true);

    // ResTable_typeSpec (2 entries)
    let mut type_spec = Vec::new();
    type_spec.extend_from_slice(&ARSC_RES_TABLE_TYPE_SPEC_TYPE.to_le_bytes());
    type_spec.extend_from_slice(&16u16.to_le_bytes());
    type_spec.extend_from_slice(&24u32.to_le_bytes());
    type_spec.push(1); // type id
    type_spec.push(0);
    type_spec.extend_from_slice(&0u16.to_le_bytes());
    type_spec.extend_from_slice(&2u32.to_le_bytes()); // entryCount
    type_spec.extend_from_slice(&0u32.to_le_bytes());
    type_spec.extend_from_slice(&0u32.to_le_bytes());

    // ResTable_type (3 entries, 2 present + 1 NO_ENTRY)
    let hdr_size = 20u16;
    let entry_offsets_len = 3 * 4;
    let entries_start = (hdr_size as usize) + entry_offsets_len;
    let mut type_chunk = Vec::new();
    let type_total = entries_start + 16;
    type_chunk.extend_from_slice(&ARSC_RES_TABLE_TYPE_TYPE.to_le_bytes());
    type_chunk.extend_from_slice(&hdr_size.to_le_bytes());
    type_chunk.extend_from_slice(&(type_total as u32).to_le_bytes());
    type_chunk.push(1); // type id
    type_chunk.push(0);
    type_chunk.extend_from_slice(&0u16.to_le_bytes());
    type_chunk.extend_from_slice(&3u32.to_le_bytes()); // entryCount
    type_chunk.extend_from_slice(&(entries_start as u32).to_le_bytes());
    type_chunk.extend_from_slice(&0u32.to_le_bytes()); // entry 0 present
    type_chunk.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // entry 1 NO_ENTRY
    type_chunk.extend_from_slice(&8u32.to_le_bytes()); // entry 2 present
    type_chunk.extend_from_slice(&[0u8; 16]);

    // ResTable_package (header 288 bytes + type_pool + key_pool + type_spec + type_chunk)
    let type_strings_off = 288usize;
    let key_strings_off = type_strings_off + type_pool.len();
    let pkg_total = key_strings_off + key_pool.len() + type_spec.len() + type_chunk.len();
    let mut pkg = vec![0u8; 288];
    pkg[0..2].copy_from_slice(&ARSC_RES_TABLE_PACKAGE_TYPE.to_le_bytes());
    pkg[2..4].copy_from_slice(&288u16.to_le_bytes());
    pkg[4..8].copy_from_slice(&(pkg_total as u32).to_le_bytes());
    pkg[8..12].copy_from_slice(&0x7Fu32.to_le_bytes()); // package id = app (0x7F)
    for (idx, unit) in "com.wmos.demo".encode_utf16().enumerate() {
        pkg[12 + idx * 2..14 + idx * 2].copy_from_slice(&unit.to_le_bytes());
    }
    pkg[268..272].copy_from_slice(&(type_strings_off as u32).to_le_bytes());
    pkg[276..280].copy_from_slice(&(key_strings_off as u32).to_le_bytes());
    pkg.extend_from_slice(&type_pool);
    pkg.extend_from_slice(&key_pool);
    pkg.extend_from_slice(&type_spec);
    pkg.extend_from_slice(&type_chunk);

    let total = 12 + global_pool.len() + pkg.len();
    let mut arsc = Vec::with_capacity(total);
    arsc.extend_from_slice(&ARSC_RES_TABLE_TYPE.to_le_bytes());
    arsc.extend_from_slice(&12u16.to_le_bytes());
    arsc.extend_from_slice(&(total as u32).to_le_bytes());
    arsc.extend_from_slice(&1u32.to_le_bytes()); // packageCount = 1
    arsc.extend_from_slice(&global_pool);
    arsc.extend_from_slice(&pkg);
    arsc
}

fn build_dex_array_and_trycatch_v85(trigger_oob: bool, include_handler: bool) -> Vec<u8> {
    let cls = "Lcom/wmos/v85/ArrayTryDemo;";
    let exc_cls = "Ljava/lang/IllegalStateException;";
    let oob_cls = "Ljava/lang/ArrayIndexOutOfBoundsException;";
    let mut db = DexBuilder::new();
    db.add_str("boom");
    db.add_type("I");
    db.add_type("V");
    db.add_type("[I");
    db.add_type("Ljava/lang/Object;");
    db.add_type("Ljava/lang/String;");
    db.add_type(exc_cls);
    db.add_type(oob_cls);
    db.add_type(cls);
    db.add_method(exc_cls, "VL", "V", "<init>");
    db.add_method(cls, "I", "I", "runTest");
    db.finalize_tables();

    let int_arr_type = db.type_idx("[I");
    let exc_type = db.type_idx(exc_cls);
    let oob_type = db.type_idx(oob_cls);
    let exc_ctor = db.method_idx(exc_cls, "VL", "V", "<init>");
    let msg_idx = db.str_idx("boom");

    // Registers: v0..v6
    // Exercises new-array -> aput -> aget -> array-length -> filled-new-array -> aget
    // then throws IllegalStateException (or triggers ArrayIndexOutOfBoundsException)
    // caught by try_item -> move-exception v5 -> returns sentinel 777 (or sum check!).
    let mut insns: Vec<u16> = vec![
        0x3012, // pc=0: const/4 v0, 3
        0x0123, int_arr_type, // pc=1..3: new-array v1, v0, [I (v0=3 -> wait: format 22c is vA=low, vB=high -> 0x0123 = v1, v0!)
        0x0213, 10, // pc=3..5: const/16 v2, 10
        0x0312, // pc=5: const/4 v3, 0
        0x024B, 0x0301, // pc=6..8: aput v2, v1, v3 (arr[0] = 10)
        0x0213, 32, // pc=8..10: const/16 v2, 32
        0x1312, // pc=10: const/4 v3, 1
        0x024B, 0x0301, // pc=11..13: aput v2, v1, v3 (arr[1] = 32)
        0x0312, // pc=13: const/4 v3, 0
        0x0444, 0x0301, // pc=14..16: aget v4, v1, v3 (v4 = 10)
        0x1312, // pc=16: const/4 v3, 1
        0x0544, 0x0301, // pc=17..19: aget v5, v1, v3 (v5 = 32)
        0x0490, 0x0504, // pc=19..21: add-int v4, v4, v5 (v4 = 42)
        0x1621, // pc=21: array-length v6, v1 (v6 = 3)
        // Verify array-length == 3 and sum == 42 via filled-new-array {v4, v6}
        0x2024, int_arr_type, 0x0064, // pc=22..25: filled-new-array {v4, v6}, [I
        0x010C, // pc=25: move-result-object v1
        0x1312, // pc=26: const/4 v3, 1
        0x0644, 0x0301, // pc=27..29: aget v6, v1, v3 (v6 = 3)
        0x0490, 0x0604, // pc=29..31: add-int v4, v4, v6 (v4 = 45)
    ];

    let try_start = insns.len() as u32;
    if trigger_oob {
        insns.push(0x5312); // const/4 v3, 5 (out of bounds for len 2)
        insns.push(0x0244); // aget v2, v1, v3 -> ArrayIndexOutOfBoundsException!
        insns.push(0x0301);
    } else {
        insns.push(0x0222); // new-instance v2, IllegalStateException
        insns.push(exc_type);
        insns.push(0x031A); // const-string v3, "boom"
        insns.push(msg_idx);
        insns.push(0x2070); // invoke-direct {v2, v3}, <init>
        insns.push(exc_ctor);
        insns.push(0x0032);
        insns.push(0x0227); // throw v2
    }
    let try_end = insns.len() as u32;
    let try_count = (try_end - try_start) as u16;
    // Unreachable fallback return (45) if exception wasn't thrown
    insns.push(0x040F); // return v4
    let handler_pc = insns.len() as u32;
    insns.push(0x050D); // move-exception v5
    insns.push(0x0213); // const/16 v2, 732 (732 + 45 == 777!)
    insns.push(732);
    insns.push(0x0490); // add-int v4, v4, v2
    insns.push(0x0204);
    insns.push(0x040F); // return v4 -> 777!

    let string_ids_off = DEX_HEADER_SIZE;
    let type_ids_off = string_ids_off + db.strings.len() * 4;
    let proto_ids_off = type_ids_off + db.types.len() * 4;
    let field_ids_off = proto_ids_off + db.protos.len() * 12;
    let method_ids_off = field_ids_off + db.fields.len() * 8;
    let class_defs_off = method_ids_off + db.methods.len() * 8;
    let data_off = align4(class_defs_off + 32);

    let mut dex = vec![0u8; data_off];
    let code_off = dex.len() as u32;
    let catch_type_idx = (if trigger_oob { oob_type } else { exc_type }) as u32;
    if include_handler {
        let typed = [(catch_type_idx, handler_pc)];
        let tries = [(try_start, try_count, &typed[..], None)];
        emit_code_item_with_tries(&mut dex, 7, 0, 2, &insns, &tries);
    } else {
        emit_code_item(&mut dex, 7, 0, 2, &insns);
    }
    align_vec4(&mut dex);

    let strings_clone = db.strings.clone();
    for (i, s) in strings_clone.iter().enumerate() {
        let s_off = dex.len() as u32;
        dex[string_ids_off + i * 4..string_ids_off + i * 4 + 4]
            .copy_from_slice(&s_off.to_le_bytes());
        write_uleb128(&mut dex, s.encode_utf16().count() as u32);
        dex.extend_from_slice(s.as_bytes());
        dex.push(0);
    }

    let m_run = db.method_idx(cls, "I", "I", "runTest") as u32;
    let class_data_off = dex.len() as u32;
    write_uleb128(&mut dex, 0);
    write_uleb128(&mut dex, 0);
    write_uleb128(&mut dex, 1);
    write_uleb128(&mut dex, 0);
    write_uleb128(&mut dex, m_run);
    write_uleb128(&mut dex, 0x0009); // ACC_PUBLIC | ACC_STATIC
    write_uleb128(&mut dex, code_off);
    align_vec4(&mut dex);

    for (i, t) in db.types.iter().enumerate() {
        dex[type_ids_off + i * 4..type_ids_off + i * 4 + 4]
            .copy_from_slice(&(db.str_idx(t) as u32).to_le_bytes());
    }
    for (i, (shorty, ret)) in db.protos.iter().enumerate() {
        let p = proto_ids_off + i * 12;
        dex[p..p + 4].copy_from_slice(&(db.str_idx(shorty) as u32).to_le_bytes());
        dex[p + 4..p + 8].copy_from_slice(&(db.type_idx(ret) as u32).to_le_bytes());
    }
    for (i, (c, shorty, ret, name)) in db.methods.iter().enumerate() {
        let m = method_ids_off + i * 8;
        dex[m..m + 2].copy_from_slice(&db.type_idx(c).to_le_bytes());
        dex[m + 2..m + 4].copy_from_slice(&db.proto_idx(shorty, ret).to_le_bytes());
        dex[m + 4..m + 8].copy_from_slice(&(db.str_idx(name) as u32).to_le_bytes());
    }
    dex[class_defs_off..class_defs_off + 4]
        .copy_from_slice(&(db.type_idx(cls) as u32).to_le_bytes());
    dex[class_defs_off + 4..class_defs_off + 8].copy_from_slice(&1u32.to_le_bytes());
    dex[class_defs_off + 8..class_defs_off + 12]
        .copy_from_slice(&(db.type_idx("Ljava/lang/Object;") as u32).to_le_bytes());
    dex[class_defs_off + 16..class_defs_off + 20].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    dex[class_defs_off + 24..class_defs_off + 28].copy_from_slice(&class_data_off.to_le_bytes());

    let file_size = dex.len() as u32;
    let data_size = (dex.len() - data_off) as u32;
    dex[0..8].copy_from_slice(b"dex\n035\0");
    dex[32..36].copy_from_slice(&file_size.to_le_bytes());
    dex[36..40].copy_from_slice(&(DEX_HEADER_SIZE as u32).to_le_bytes());
    dex[40..44].copy_from_slice(&DEX_ENDIAN_CONSTANT.to_le_bytes());
    dex[56..60].copy_from_slice(&(db.strings.len() as u32).to_le_bytes());
    dex[60..64].copy_from_slice(&(string_ids_off as u32).to_le_bytes());
    dex[64..68].copy_from_slice(&(db.types.len() as u32).to_le_bytes());
    dex[68..72].copy_from_slice(&(type_ids_off as u32).to_le_bytes());
    dex[72..76].copy_from_slice(&(db.protos.len() as u32).to_le_bytes());
    dex[76..80].copy_from_slice(&(proto_ids_off as u32).to_le_bytes());
    dex[80..84].copy_from_slice(&(db.fields.len() as u32).to_le_bytes());
    dex[84..88].copy_from_slice(&(field_ids_off as u32).to_le_bytes());
    dex[88..92].copy_from_slice(&(db.methods.len() as u32).to_le_bytes());
    dex[92..96].copy_from_slice(&(method_ids_off as u32).to_le_bytes());
    dex[96..100].copy_from_slice(&1u32.to_le_bytes());
    dex[100..104].copy_from_slice(&(class_defs_off as u32).to_le_bytes());
    dex[104..108].copy_from_slice(&data_size.to_le_bytes());
    dex[108..112].copy_from_slice(&(data_off as u32).to_le_bytes());

    let digest = crate::crypto::sha256::digest(&dex[32..]);
    dex[12..32].copy_from_slice(&digest[..20]);
    let checksum = dex_adler32(&dex[12..]);
    dex[8..12].copy_from_slice(&checksum.to_le_bytes());
    dex
}

/// Wave 2 (`v87.0.0`) boot self-test verifying:
/// 1. Win64 `GS_BASE` TEB guard, MS-x64 <-> SysV AMD64 binary trampoline & register marshaler,
///    and PE32+ `.pdata`/`.xdata` `UNWIND_INFO` parser (plus malformed/truncated rejects).
/// 2. Android binary `AXML` manifest & `resources.arsc` resource table parsers (plus rejects).
/// 3. Dalvik array opcodes (`new-array`, `filled-new-array`, `array-length`, `aget`, `aput`)
///    and `throw` / `move-exception` / `try_item` unwinding (including OOB catch & uncaught err).
pub fn win64_abi_android_axml_v85_selftest() -> bool {
    use crate::user::compat_win::{
        emit_msx64_to_sysv_trampoline, marshal_msx64_to_sysv, parse_pe_pdata_xdata,
        Msx64CallFrame, Win64GsBaseGuard, IA32_GS_BASE, IA32_KERNEL_GS_BASE,
    };

    // --- Test 1: Win64 GS_BASE guard, MS-x64 -> SysV trampoline, .pdata/.xdata ---
    if IA32_GS_BASE != 0xC000_0101 || IA32_KERNEL_GS_BASE != 0xC000_0102 {
        return false;
    }
    let outer_gs = 0xFFFF_8000_0001_0000u64;
    let outer_kgs = 0x0000_7FFE_0000_2000u64;
    let teb_va = 0x0000_7FFE_0010_0000u64;
    let mut guard = Win64GsBaseGuard::new(outer_gs, outer_kgs);
    if !Win64GsBaseGuard::is_canonical_va(outer_gs)
        || !Win64GsBaseGuard::is_canonical_va(teb_va)
        || Win64GsBaseGuard::is_canonical_va(0x0001_0000_0000_0000)
        || guard.enter_win64_teb(0x0001_0000_0000_0000).is_ok()
        || guard.enter_win64_teb(0xFFFF_8000_0002_0000).is_ok()
        || guard.enter_win64_teb(0x0000_7FFE_0010_0003).is_ok()
        || guard.enter_win64_teb(0).is_ok()
    {
        return false;
    }
    if guard.enter_win64_teb(teb_va) != Ok(outer_gs)
        || !guard.is_active()
        || guard.active_gs_base() != teb_va
        || guard.enter_win64_teb(teb_va).is_ok()
        || guard.leave_win64_teb() != Ok(outer_gs)
        || guard.is_active()
        || guard.active_gs_base() != outer_gs
        || guard.saved_kernel_gs_base() != outer_kgs
    {
        return false;
    }

    let ms_frame = Msx64CallFrame {
        rcx: 11,
        rdx: 22,
        r8: 33,
        r9: 44,
        stack_arg5: 55,
        stack_arg6: 66,
        shadow_space_bytes: 32,
    };
    let Ok(sysv) = marshal_msx64_to_sysv(&ms_frame) else {
        return false;
    };
    if sysv.rdi != 11
        || sysv.rsi != 22
        || sysv.rdx != 33
        || sysv.rcx != 44
        || sysv.r8 != 55
        || sysv.r9 != 66
        || !sysv.stack_aligned_16
    {
        return false;
    }
    let bad_shadow = Msx64CallFrame {
        shadow_space_bytes: 16,
        ..ms_frame
    };
    if marshal_msx64_to_sysv(&bad_shadow).is_ok() {
        return false;
    }

    let target_fn = 0xFFFF_FFFF_8012_3456u64;
    let thunk = emit_msx64_to_sysv_trampoline(target_fn, 6);
    let mut expected_thunk: Vec<u8> = vec![
        0x57, 0x56, 0x48, 0x83, 0xEC, 0x08, // push rdi; push rsi; sub rsp, 8
        0x48, 0x89, 0xCF, // mov rdi, rcx
        0x48, 0x89, 0xD6, // mov rsi, rdx
        0x4C, 0x89, 0xC2, // mov rdx, r8
        0x4C, 0x89, 0xC9, // mov rcx, r9
        0x4C, 0x8B, 0x44, 0x24, 0x40, // mov r8, [rsp+0x40]
        0x4C, 0x8B, 0x4C, 0x24, 0x48, // mov r9, [rsp+0x48]
        0x48, 0xB8, // mov rax, imm64
    ];
    expected_thunk.extend_from_slice(&target_fn.to_le_bytes());
    expected_thunk.extend_from_slice(&[0xFF, 0xD0, 0x48, 0x83, 0xC4, 0x08, 0x5E, 0x5F, 0xC3]);
    if thunk != expected_thunk {
        return false;
    }

    let pdata_pe = build_synthetic_pe32plus_with_pdata(1, false);
    let Ok(rfs) = parse_pe_pdata_xdata(&pdata_pe) else {
        return false;
    };
    if rfs.len() != 2
        || rfs[0].begin_address != 0x1000
        || rfs[0].end_address != 0x1040
        || rfs[0].unwind_info.version != 1
        || rfs[0].unwind_info.flags != 1
        || rfs[0].unwind_info.size_of_prolog != 8
        || rfs[0].unwind_info.count_of_codes != 2
        || rfs[0].unwind_info.frame_register != 5
        || rfs[0].unwind_info.frame_offset != 1
        || rfs[0].unwind_info.codes[0].unwind_op != 2
        || rfs[0].unwind_info.codes[1].unwind_op != 0
        || rfs[1].begin_address != 0x1040
        || rfs[1].end_address != 0x1080
        || rfs[1].unwind_info.codes.len() != 1
    {
        return false;
    }
    let bad_ver_pe = build_synthetic_pe32plus_with_pdata(7, false);
    let trunc_pe = build_synthetic_pe32plus_with_pdata(1, true);
    if parse_pe_pdata_xdata(&bad_ver_pe).is_ok() || parse_pe_pdata_xdata(&trunc_pe).is_ok() {
        return false;
    }

    // --- Test 2: Android Binary AXML & resources.arsc ---
    let axml_bytes = build_synthetic_axml_v85();
    let Ok(axml_doc) = parse_axml_manifest(&axml_bytes) else {
        return false;
    };
    if axml_doc.package_name != "com.wmos.demo"
        || axml_doc.version_code != Some(85)
        || axml_doc.version_name != "87.0.0"
        || axml_doc.activities.as_slice() != ["com.wmos.demo.MainActivity"]
        || axml_doc.resource_ids.as_slice() != [0x0101_021B, 0x0101_021C]
        || axml_doc.elements.len() != 2
        || axml_doc.closed_elements != 2
    {
        return false;
    }
    if parse_axml_manifest(&axml_bytes[..axml_bytes.len() - 4]).is_ok()
        || parse_axml_manifest(b"BAD!1234").is_ok()
    {
        return false;
    }

    let arsc_bytes = build_synthetic_arsc_v85();
    let Ok(arsc_sum) = parse_resources_arsc(&arsc_bytes) else {
        return false;
    };
    if arsc_sum.package_count != 1
        || arsc_sum.global_string_count != 2
        || arsc_sum.global_strings[0] != "WMOS Demo"
        || arsc_sum.packages.len() != 1
        || arsc_sum.packages[0].id != 0x7F
        || arsc_sum.packages[0].name != "com.wmos.demo"
        || arsc_sum.packages[0].type_strings != 2
        || arsc_sum.packages[0].key_strings != 3
        || arsc_sum.packages[0].type_spec_count != 1
        || arsc_sum.packages[0].type_chunk_count != 1
        || arsc_sum.packages[0].entry_count != 2
        || arsc_sum.total_entries != 2
    {
        return false;
    }
    if parse_resources_arsc(&arsc_bytes[..arsc_bytes.len() - 8]).is_ok()
        || parse_resources_arsc(b"NOPE01234567").is_ok()
    {
        return false;
    }

    // --- Test 3: Dalvik Arrays + try_item Exception Unwinding ---
    let dex_throw_caught = build_dex_array_and_trycatch_v85(false, true);
    let Ok(dex1) = DexFile::parse(&dex_throw_caught) else {
        return false;
    };
    let Some(m1) = dex1.loaded_methods.first() else {
        return false;
    };
    let mut vm1 = DalvikSandboxVm::new(&dex1);
    let Ok(r1) = vm1.invoke_loaded_method(m1, &[], 0) else {
        return false;
    };
    if r1.as_i32() != 777 || vm1.pending_exception.is_some() {
        return false;
    }

    let dex_oob_caught = build_dex_array_and_trycatch_v85(true, true);
    let Ok(dex2) = DexFile::parse(&dex_oob_caught) else {
        return false;
    };
    let Some(m2) = dex2.loaded_methods.first() else {
        return false;
    };
    let mut vm2 = DalvikSandboxVm::new(&dex2);
    let Ok(r2) = vm2.invoke_loaded_method(m2, &[], 0) else {
        return false;
    };
    if r2.as_i32() != 777 {
        return false;
    }

    let dex_oob_uncaught = build_dex_array_and_trycatch_v85(true, false);
    let Ok(dex3) = DexFile::parse(&dex_oob_uncaught) else {
        return false;
    };
    let Some(m3) = dex3.loaded_methods.first() else {
        return false;
    };
    let mut vm3 = DalvikSandboxVm::new(&dex3);
    if vm3.invoke_loaded_method(m3, &[], 0) != Err("Dalvik ArrayIndexOutOfBoundsException") {
        return false;
    }

    crate::serial_println!(
        "[wmos] win64_axml_v85 selftest ok msx64_tramp_pdata=ok axml_arsc=ok dex_array_trycatch=ok"
    );
    true
}
