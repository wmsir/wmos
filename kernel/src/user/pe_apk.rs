//! Cross-Ecosystem Windows PE32+ (`.exe`) Console/GUI Bridge & Android (`.apk`/`.dex`) Dalvik Sandbox.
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
//!   `java.io.PrintStream`, `android.util.Log`, `java.lang.StringBuilder`, and `android.app.Activity`.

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
const AXML_CHUNK_START_ELEMENT: u16 = 0x0102;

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
struct DexCodeItem {
    registers_size: u16,
    ins_size: u16,
    insns: Vec<u16>,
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
    PrintStreamOut,
    ActivityThis,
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
            Self::PrintStreamOut => String::from("[System.out]"),
            Self::ActivityThis => String::from("[Activity]"),
            Self::Null => String::from("null"),
        }
    }
}

/// Safe 32-register bounded Dalvik bytecode virtual machine (`<= 65_536` steps).
pub struct DalvikSandboxVm<'a> {
    dex: &'a DexFile,
    steps: usize,
    sb_heap: Vec<String>,
    stdout: String,
    logcat: Vec<String>,
    activity_title: Option<String>,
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
                        let code = parse_code_item(dex, code_off)?;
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

fn parse_code_item(dex: &[u8], code_off: usize) -> Result<DexCodeItem, &'static str> {
    if code_off.checked_add(16).map_or(true, |e| e > dex.len()) {
        return Err("DEX code_item header out of bounds");
    }
    let registers_size = read_u16_le(dex, code_off)?;
    let ins_size = read_u16_le(dex, code_off + 2)?;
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
    Ok(DexCodeItem {
        registers_size,
        ins_size,
        insns,
    })
}

impl<'a> DalvikSandboxVm<'a> {
    fn new(dex: &'a DexFile) -> Self {
        Self {
            dex,
            steps: 0,
            sb_heap: Vec::new(),
            stdout: String::new(),
            logcat: Vec::new(),
            activity_title: None,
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
                    } else {
                        regs[vaa] = DalvikVal::ActivityThis;
                    }
                    pc += 2;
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
        let meta = self
            .dex
            .methods
            .get(m_idx)
            .ok_or("Dalvik invoke method_idx out of range")?;
        let _ = &meta.shorty;

        // 1. Intra-DEX defined methods take priority when present.
        if let Some(local) = self
            .dex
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
    out.extend_from_slice(&regs.to_le_bytes());
    out.extend_from_slice(&ins.to_le_bytes());
    out.extend_from_slice(&outs.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // tries_size
    out.extend_from_slice(&0u32.to_le_bytes()); // debug_info_off
    out.extend_from_slice(&(insns.len() as u32).to_le_bytes());
    for &u in insns {
        out.extend_from_slice(&u.to_le_bytes());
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

/// End-to-end Wave 3 (`v80.0.0`) self-test covering Win64 PE32+ relocation/execution/imports,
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
