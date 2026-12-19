//! Native ARM64 EL0 Userspace ELF64 (`EM_AARCH64`) Loader & Linux AArch64 `SVC #0` ABI Dispatcher.
//!
//! Pure `#![no_std]`, zero-float, zero-heap implementation supporting:
//! - Authentic ELF64 (`ELFCLASS64`, little-endian, `EM_AARCH64 = 183`) `PT_LOAD` parsing with W^X checks
//! - EL0 exception trap frame (`x0..x30`, `SP_EL0`, `ELR_EL1`, `SPSR_EL1`) & `eret` transition
//! - Linux AArch64 UAPI `SVC #0` syscall dispatch (`x8` = syscall nr, `x0..x5` = args, `x0` = return)

use crate::mmu::{
    Arm64AddressSpace, MapFlags, AP_EL0_RO, AP_EL0_RW, AP_MASK, PAGE_MASK, PAGE_SIZE, PXN, UXN,
};

#[cfg(not(target_arch = "aarch64"))]
use core::sync::atomic::{AtomicU64, Ordering};

/// Linux AArch64 `write(fd, buf, count)` syscall number.
pub const SYS_WRITE: u64 = 64;
/// Linux AArch64 `exit(status)` syscall number.
pub const SYS_EXIT: u64 = 93;
/// Linux AArch64 `exit_group(status)` syscall number.
pub const SYS_EXIT_GROUP: u64 = 94;
/// Linux AArch64 `clock_gettime(clk_id, tp)` syscall number.
pub const SYS_CLOCK_GETTIME: u64 = 113;
/// Linux AArch64 `uname(buf)` syscall number.
pub const SYS_UNAME: u64 = 160;
/// Linux AArch64 `getpid()` syscall number.
pub const SYS_GETPID: u64 = 172;
/// Linux AArch64 `brk(addr)` syscall number.
pub const SYS_BRK: u64 = 214;
/// Linux AArch64 `mmap(addr, len, prot, flags, fd, off)` syscall number.
pub const SYS_MMAP: u64 = 222;

const EBADF: i64 = 9;
const ENOMEM: i64 = 12;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
const ENOSYS: i64 = 38;

const CLOCK_REALTIME: u64 = 0;
const CLOCK_MONOTONIC: u64 = 1;
const CLOCK_BOOTTIME: u64 = 7;

const PROT_WRITE: u64 = 0x2;
const PROT_EXEC: u64 = 0x4;
const MAP_ANONYMOUS: u64 = 0x20;

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT: u8 = 1;
const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
/// ELF `e_machine` constant for ARM 64-bit (`AArch64`).
pub const EM_AARCH64: u16 = 183;

const PT_LOAD: u32 = 1;
const PF_X: u32 = 1 << 0;
const PF_W: u32 = 1 << 1;
const PF_R: u32 = 1 << 2;

const ELF64_EHDR_SIZE: usize = 64;
const ELF64_PHDR_SIZE: usize = 56;
const NEW_UTS_FIELD_LEN: usize = 65;
const NEW_UTS_TOTAL_LEN: usize = NEW_UTS_FIELD_LEN * 6;
const USER_VA_LIMIT: u64 = 0x0001_0000_0000_0000;
const MAX_BRK_SPAN: u64 = 64 * 1024 * 1024;

/// `SPSR_EL1` value for EL0t (`M[3:0] = 0b0000`) with `DAIF` unmasked (`0x0`).
pub const SPSR_EL0T: u64 = 0x0;

#[cfg(not(target_arch = "aarch64"))]
static HOST_CLOCK_NS: AtomicU64 = AtomicU64::new(1_000_000_000);

/// Saved EL0 register context across `SVC #0` traps and `eret` user entries.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct El0TrapFrame {
    pub x: [u64; 31],
    pub sp_el0: u64,
    pub elr_el1: u64,
    pub spsr_el1: u64,
}

const _: () = assert!(core::mem::size_of::<El0TrapFrame>() == 272);

impl El0TrapFrame {
    /// Creates an initial EL0t trap frame with `elr_el1 = entry`, `sp_el0 = sp`,
    /// and `spsr_el1 = 0x0` (EL0t with IRQs unmasked).
    pub const fn new_user(entry: u64, sp: u64) -> Self {
        Self {
            x: [0u64; 31],
            sp_el0: sp,
            elr_el1: entry,
            spsr_el1: SPSR_EL0T,
        }
    }
}

/// Transfers control from EL1 to EL0t using `frame` (`SP_EL0`, `ELR_EL1`, `SPSR_EL1`, `x0..x30`)
/// and executes `eret` on `aarch64`.
///
/// # Safety
/// The caller must ensure `TTBR0_EL1` maps `frame.elr_el1` (EL0 RX) and `frame.sp_el0` (EL0 RW),
/// and that `VBAR_EL1` holds a valid EL1 exception vector table for returning `SVC #0` traps.
#[allow(dead_code)]
pub unsafe fn enter_el0(frame: &El0TrapFrame) -> ! {
    #[cfg(target_arch = "aarch64")]
    {
        let frame_ptr = frame as *const El0TrapFrame;
        core::arch::asm!(
            "ldr x0, [x16, #248]",
            "msr sp_el0, x0",
            "ldr x0, [x16, #256]",
            "msr elr_el1, x0",
            "ldr x0, [x16, #264]",
            "msr spsr_el1, x0",
            "ldp x0,  x1,  [x16, #0]",
            "ldp x2,  x3,  [x16, #16]",
            "ldp x4,  x5,  [x16, #32]",
            "ldp x6,  x7,  [x16, #48]",
            "ldp x8,  x9,  [x16, #64]",
            "ldp x10, x11, [x16, #80]",
            "ldp x12, x13, [x16, #96]",
            "ldp x14, x15, [x16, #112]",
            "ldp x18, x19, [x16, #144]",
            "ldp x20, x21, [x16, #160]",
            "ldp x22, x23, [x16, #176]",
            "ldp x24, x25, [x16, #192]",
            "ldp x26, x27, [x16, #208]",
            "ldp x28, x29, [x16, #224]",
            "ldr x30,      [x16, #240]",
            "ldp x16, x17, [x16, #128]",
            "eret",
            in("x16") frame_ptr,
            options(noreturn)
        );
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let _ = frame;
        panic!("enter_el0 requires aarch64 hardware target");
    }
}

/// Validated metadata for a parsed AArch64 ELF64 executable image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadedArm64Elf {
    pub entry: u64,
    pub load_base: u64,
    pub load_end: u64,
    pub segment_count: usize,
    pub wx_clean: bool,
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

/// Parses and validates a little-endian ELF64 `EM_AARCH64` binary, enforcing strict W^X
/// across all `PT_LOAD` program headers and verifying that `e_entry` resides inside an
/// executable `PT_LOAD` segment.
pub fn parse_aarch64_elf(bytes: &[u8]) -> Result<LoadedArm64Elf, &'static str> {
    if bytes.len() < ELF64_EHDR_SIZE {
        return Err("ELF image truncated before 64-byte ELF64 header");
    }
    if bytes[0..4] != ELF_MAGIC {
        return Err("invalid ELF magic");
    }
    if bytes[4] != ELFCLASS64 {
        return Err("ELF is not 64-bit (ELFCLASS64 required)");
    }
    if bytes[5] != ELFDATA2LSB {
        return Err("ELF is not little-endian (ELFDATA2LSB required)");
    }
    if bytes[6] != EV_CURRENT {
        return Err("unsupported ELF ident version");
    }

    let e_type = read_u16_le(bytes, 16).ok_or("truncated e_type")?;
    if e_type != ET_EXEC && e_type != ET_DYN {
        return Err("ELF is neither ET_EXEC nor ET_DYN");
    }
    let e_machine = read_u16_le(bytes, 18).ok_or("truncated e_machine")?;
    if e_machine != EM_AARCH64 {
        return Err("ELF machine is not EM_AARCH64 (183)");
    }
    let e_version = read_u32_le(bytes, 20).ok_or("truncated e_version")?;
    if e_version != 1 {
        return Err("unsupported ELF header version");
    }

    let e_entry = read_u64_le(bytes, 24).ok_or("truncated e_entry")?;
    let e_phoff = read_u64_le(bytes, 32).ok_or("truncated e_phoff")?;
    let e_ehsize = read_u16_le(bytes, 52).ok_or("truncated e_ehsize")? as usize;
    let e_phentsize = read_u16_le(bytes, 54).ok_or("truncated e_phentsize")? as usize;
    let e_phnum = read_u16_le(bytes, 56).ok_or("truncated e_phnum")? as usize;

    if e_ehsize < ELF64_EHDR_SIZE {
        return Err("invalid ELF64 header size");
    }
    if e_phentsize < ELF64_PHDR_SIZE || e_phnum == 0 {
        return Err("invalid or empty ELF64 program header table");
    }

    let ph_table_len = e_phnum
        .checked_mul(e_phentsize)
        .ok_or("program header table size overflow")?;
    let ph_off_usize = usize::try_from(e_phoff).map_err(|_| "e_phoff exceeds address space")?;
    let ph_table_end = ph_off_usize
        .checked_add(ph_table_len)
        .ok_or("program header table end overflow")?;
    if ph_table_end > bytes.len() {
        return Err("program header table extends past end of ELF image");
    }

    let mut load_base = u64::MAX;
    let mut load_end = 0u64;
    let mut segment_count = 0usize;
    let mut entry_in_exec_segment = false;

    for i in 0..e_phnum {
        let off = ph_off_usize + i * e_phentsize;
        let p_type = read_u32_le(bytes, off).ok_or("truncated p_type")?;
        if p_type != PT_LOAD {
            continue;
        }
        let p_flags = read_u32_le(bytes, off + 4).ok_or("truncated p_flags")?;
        let p_offset = read_u64_le(bytes, off + 8).ok_or("truncated p_offset")?;
        let p_vaddr = read_u64_le(bytes, off + 16).ok_or("truncated p_vaddr")?;
        let p_filesz = read_u64_le(bytes, off + 32).ok_or("truncated p_filesz")?;
        let p_memsz = read_u64_le(bytes, off + 40).ok_or("truncated p_memsz")?;

        if p_memsz == 0 {
            continue;
        }
        if p_filesz > p_memsz {
            return Err("PT_LOAD p_filesz exceeds p_memsz");
        }
        let file_end = p_offset
            .checked_add(p_filesz)
            .ok_or("PT_LOAD file range overflow")?;
        if file_end > bytes.len() as u64 {
            return Err("PT_LOAD segment extends past end of ELF image");
        }
        let seg_end = p_vaddr
            .checked_add(p_memsz)
            .ok_or("PT_LOAD virtual address range overflow")?;
        if seg_end > USER_VA_LIMIT {
            return Err("PT_LOAD segment exceeds 48-bit EL0 user VA range");
        }

        // Hardware W^X enforcement: reject writable + executable segments.
        if (p_flags & (PF_W | PF_X)) == (PF_W | PF_X) {
            return Err("W^X violation: PT_LOAD segment is both PF_W and PF_X");
        }

        if p_vaddr < load_base {
            load_base = p_vaddr;
        }
        if seg_end > load_end {
            load_end = seg_end;
        }
        if (p_flags & PF_X) != 0 && e_entry >= p_vaddr && e_entry < seg_end {
            entry_in_exec_segment = true;
        }
        segment_count += 1;
    }

    if segment_count == 0 {
        return Err("ELF contains no loadable PT_LOAD segments");
    }
    if (e_entry & 0x3) != 0 {
        return Err("AArch64 entry point is not 4-byte instruction aligned");
    }
    if !entry_in_exec_segment {
        return Err("ELF entry point does not lie in an executable PT_LOAD segment");
    }

    Ok(LoadedArm64Elf {
        entry: e_entry,
        load_base,
        load_end,
        segment_count,
        wx_clean: true,
    })
}

/// Per-process EL0 userspace execution state for Linux AArch64 `SVC #0` handling.
pub struct El0ProcessState {
    pub pid: u32,
    pub brk_base: u64,
    pub brk_curr: u64,
    pub exited: bool,
    pub exit_code: i64,
    pub stdout_buf: [u8; 512],
    pub stdout_len: usize,
}

impl El0ProcessState {
    /// Initializes a runnable EL0 process state with program break at `brk_base`.
    pub const fn new(pid: u32, brk_base: u64) -> Self {
        Self {
            pid,
            brk_base,
            brk_curr: brk_base,
            exited: false,
            exit_code: 0,
            stdout_buf: [0u8; 512],
            stdout_len: 0,
        }
    }

    /// Returns captured stdout/stderr bytes written via `SYS_WRITE`.
    pub fn stdout_bytes(&self) -> &[u8] {
        &self.stdout_buf[..self.stdout_len]
    }
}

#[inline]
fn user_slice(mem: &[u8], mem_base_va: u64, va: u64, len: usize) -> Option<&[u8]> {
    let off_u64 = va.checked_sub(mem_base_va)?;
    let off = usize::try_from(off_u64).ok()?;
    let end = off.checked_add(len)?;
    mem.get(off..end)
}

#[inline]
fn user_slice_mut(mem: &mut [u8], mem_base_va: u64, va: u64, len: usize) -> Option<&mut [u8]> {
    let off_u64 = va.checked_sub(mem_base_va)?;
    let off = usize::try_from(off_u64).ok()?;
    let end = off.checked_add(len)?;
    mem.get_mut(off..end)
}

fn write_uts_field(dst: &mut [u8], slot: usize, text: &[u8]) {
    let start = slot * NEW_UTS_FIELD_LEN;
    let copy_len = text.len().min(NEW_UTS_FIELD_LEN - 1);
    dst[start..start + copy_len].copy_from_slice(&text[..copy_len]);
    dst[start + copy_len] = 0;
}

fn read_monotonic_timespec() -> (i64, i64) {
    #[cfg(target_arch = "aarch64")]
    {
        let freq: u64;
        let ticks: u64;
        // SAFETY: `CNTFRQ_EL0` and `CNTVCT_EL0` are read-only ARMv8 Generic Timer registers.
        unsafe {
            core::arch::asm!(
                "mrs {freq}, cntfrq_el0",
                "mrs {ticks}, cntvct_el0",
                freq = out(reg) freq,
                ticks = out(reg) ticks,
                options(nomem, nostack, preserves_flags)
            );
        }
        if freq == 0 {
            return (0, 0);
        }
        let secs = ticks / freq;
        let rem = ticks % freq;
        let nsecs = ((rem as u128) * 1_000_000_000u128) / (freq as u128);
        (secs as i64, nsecs as i64)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let ns = HOST_CLOCK_NS.fetch_add(1_000_000, Ordering::Relaxed);
        ((ns / 1_000_000_000) as i64, (ns % 1_000_000_000) as i64)
    }
}

/// Dispatches a Linux AArch64 `SVC #0` syscall using `x8` (syscall number),
/// `x0..x5` (arguments), and writes the return value or negative errno to `x0`.
///
/// Returns `true` if the process remains runnable, or `false` once it exits via
/// `SYS_EXIT` / `SYS_EXIT_GROUP`.
pub fn dispatch_svc_syscall(
    proc: &mut El0ProcessState,
    frame: &mut El0TrapFrame,
    mem: &mut [u8],
    mem_base_va: u64,
) -> bool {
    if proc.exited {
        return false;
    }

    let nr = frame.x[8];
    match nr {
        SYS_WRITE => {
            let fd = frame.x[0];
            let buf_va = frame.x[1];
            let count_u64 = frame.x[2];
            if fd != 1 && fd != 2 {
                frame.x[0] = (-EBADF) as u64;
                return true;
            }
            let count = match usize::try_from(count_u64) {
                Ok(n) if n <= mem.len() => n,
                _ => {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
            };
            let src = match user_slice(mem, mem_base_va, buf_va, count) {
                Some(s) => s,
                None => {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
            };
            let avail = proc.stdout_buf.len() - proc.stdout_len;
            let to_copy = src.len().min(avail);
            proc.stdout_buf[proc.stdout_len..proc.stdout_len + to_copy]
                .copy_from_slice(&src[..to_copy]);
            proc.stdout_len += to_copy;
            frame.x[0] = to_copy as u64;
            true
        }
        SYS_GETPID => {
            frame.x[0] = proc.pid as u64;
            true
        }
        SYS_BRK => {
            let req = frame.x[0];
            if req == 0 {
                frame.x[0] = proc.brk_curr;
                return true;
            }
            let limit = proc
                .brk_base
                .saturating_add(MAX_BRK_SPAN)
                .min(USER_VA_LIMIT);
            if req < proc.brk_base || req > limit {
                // Linux brk(2) returns the unchanged current break on failure.
                frame.x[0] = proc.brk_curr;
                return true;
            }
            let old = proc.brk_curr;
            if req > old {
                if let Some(grow_len) = usize::try_from(req - old).ok() {
                    if let Some(region) = user_slice_mut(mem, mem_base_va, old, grow_len) {
                        region.fill(0);
                    }
                }
            }
            proc.brk_curr = req;
            frame.x[0] = proc.brk_curr;
            true
        }
        SYS_UNAME => {
            let uts_va = frame.x[0];
            let dst = match user_slice_mut(mem, mem_base_va, uts_va, NEW_UTS_TOTAL_LEN) {
                Some(d) => d,
                None => {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
            };
            dst.fill(0);
            write_uts_field(dst, 0, b"WMOS");
            write_uts_field(dst, 1, b"wmos-arm64");
            write_uts_field(dst, 2, b"45.0.0-aarch64");
            write_uts_field(dst, 3, b"#1 SMP PREEMPT WMOS Native ARM64");
            write_uts_field(dst, 4, b"aarch64");
            write_uts_field(dst, 5, b"(none)");
            frame.x[0] = 0;
            true
        }
        SYS_CLOCK_GETTIME => {
            let clk_id = frame.x[0];
            let tp_va = frame.x[1];
            if clk_id != CLOCK_REALTIME && clk_id != CLOCK_MONOTONIC && clk_id != CLOCK_BOOTTIME {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let dst = match user_slice_mut(mem, mem_base_va, tp_va, 16) {
                Some(d) => d,
                None => {
                    frame.x[0] = (-EFAULT) as u64;
                    return true;
                }
            };
            let (tv_sec, tv_nsec) = read_monotonic_timespec();
            dst[0..8].copy_from_slice(&tv_sec.to_le_bytes());
            dst[8..16].copy_from_slice(&tv_nsec.to_le_bytes());
            frame.x[0] = 0;
            true
        }
        SYS_MMAP => {
            let len = frame.x[1];
            let prot = frame.x[2];
            let flags = frame.x[3];
            if len == 0 || (flags & MAP_ANONYMOUS) == 0 {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            if (prot & (PROT_WRITE | PROT_EXEC)) == (PROT_WRITE | PROT_EXEC) {
                frame.x[0] = (-EINVAL) as u64;
                return true;
            }
            let aligned_len = match len.checked_add(PAGE_MASK) {
                Some(v) => v & !PAGE_MASK,
                None => {
                    frame.x[0] = (-ENOMEM) as u64;
                    return true;
                }
            };
            let base = match proc.brk_curr.checked_add(PAGE_MASK) {
                Some(v) => v & !PAGE_MASK,
                None => {
                    frame.x[0] = (-ENOMEM) as u64;
                    return true;
                }
            };
            let end = match base.checked_add(aligned_len) {
                Some(v) if v <= proc.brk_base.saturating_add(MAX_BRK_SPAN).min(USER_VA_LIMIT) => v,
                _ => {
                    frame.x[0] = (-ENOMEM) as u64;
                    return true;
                }
            };
            if let Ok(zero_len) = usize::try_from(aligned_len) {
                if let Some(region) = user_slice_mut(mem, mem_base_va, base, zero_len) {
                    region.fill(0);
                }
            }
            proc.brk_curr = end;
            frame.x[0] = base;
            true
        }
        SYS_EXIT | SYS_EXIT_GROUP => {
            proc.exited = true;
            proc.exit_code = frame.x[0] as i64;
            frame.x[0] = 0;
            false
        }
        _ => {
            frame.x[0] = (-ENOSYS) as u64;
            true
        }
    }
}

/// Encodes an AArch64 `MOVZ Xd, #imm16, LSL #0` instruction (`mov Xd, #imm16`).
#[inline]
const fn aarch64_movz(rd: u32, imm16: u16) -> u32 {
    0xD280_0000 | ((imm16 as u32) << 5) | (rd & 0x1F)
}

/// AArch64 `SVC #0` supervisor call instruction encoding (`0xD400_0001`).
const AARCH64_SVC_0: u32 = 0xD400_0001;

const SAMPLE_LOAD_BASE: u64 = 0x0040_0000;
const SAMPLE_ENTRY_OFF: usize = 0x80;
const SAMPLE_MSG_OFF: usize = 0xA0;
const SAMPLE_MSG: &[u8] = b"WMOS ARM64 EL0 OK\n";

fn put_u16_le(buf: &mut [u8], off: usize, val: u16) {
    buf[off..off + 2].copy_from_slice(&val.to_le_bytes());
}

fn put_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

fn put_u64_le(buf: &mut [u8], off: usize, val: u64) {
    buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
}

/// Constructs a byte-valid 256-byte `EM_AARCH64` ELF64 executable (`PT_LOAD`, `PF_R | PF_X`)
/// containing real AArch64 machine code at `0x0040_0080`:
/// `mov x8, #64; svc #0; mov x8, #93; mov x0, #0; svc #0`
/// plus the read-only payload `"WMOS ARM64 EL0 OK\n"` at `0x0040_00A0`.
pub fn build_sample_aarch64_elf() -> [u8; 256] {
    let mut img = [0u8; 256];

    // ELF64 Header (bytes 0..64)
    img[0..4].copy_from_slice(&ELF_MAGIC);
    img[4] = ELFCLASS64;
    img[5] = ELFDATA2LSB;
    img[6] = EV_CURRENT;
    put_u16_le(&mut img, 16, ET_EXEC);
    put_u16_le(&mut img, 18, EM_AARCH64);
    put_u32_le(&mut img, 20, 1); // e_version
    put_u64_le(&mut img, 24, SAMPLE_LOAD_BASE + SAMPLE_ENTRY_OFF as u64); // e_entry
    put_u64_le(&mut img, 32, ELF64_EHDR_SIZE as u64); // e_phoff
    put_u16_le(&mut img, 52, ELF64_EHDR_SIZE as u16); // e_ehsize
    put_u16_le(&mut img, 54, ELF64_PHDR_SIZE as u16); // e_phentsize
    put_u16_le(&mut img, 56, 1); // e_phnum

    // ELF64 Program Header 0 (bytes 64..120): PT_LOAD RX (strict W^X clean)
    let ph = ELF64_EHDR_SIZE;
    put_u32_le(&mut img, ph, PT_LOAD);
    put_u32_le(&mut img, ph + 4, PF_R | PF_X);
    put_u64_le(&mut img, ph + 8, 0); // p_offset
    put_u64_le(&mut img, ph + 16, SAMPLE_LOAD_BASE); // p_vaddr
    put_u64_le(&mut img, ph + 24, SAMPLE_LOAD_BASE); // p_paddr
    put_u64_le(&mut img, ph + 32, 256); // p_filesz
    put_u64_le(&mut img, ph + 40, 256); // p_memsz
    put_u64_le(&mut img, ph + 48, PAGE_SIZE as u64); // p_align

    // Real AArch64 machine code at offset 0x80 (VA 0x0040_0080):
    //   mov x8, #64  (0xD280_0808) -> SYS_WRITE
    //   svc #0       (0xD400_0001)
    //   mov x8, #93  (0xD280_0BA8) -> SYS_EXIT
    //   mov x0, #0   (0xD280_0000)
    //   svc #0       (0xD400_0001)
    let code: [u32; 5] = [
        aarch64_movz(8, SYS_WRITE as u16),
        AARCH64_SVC_0,
        aarch64_movz(8, SYS_EXIT as u16),
        aarch64_movz(0, 0),
        AARCH64_SVC_0,
    ];
    for (idx, insn) in code.iter().enumerate() {
        put_u32_le(&mut img, SAMPLE_ENTRY_OFF + idx * 4, *insn);
    }

    // Read-only payload string at offset 0xA0 (VA 0x0040_00A0)
    img[SAMPLE_MSG_OFF..SAMPLE_MSG_OFF + SAMPLE_MSG.len()].copy_from_slice(SAMPLE_MSG);

    img
}

/// Self-test verifying `EM_AARCH64` ELF64 parsing, W^X rejection, 4-level MMU user
/// RX/RW page mapping, decoded AArch64 instruction execution, and Linux AArch64 `SVC #0`
/// syscalls (`SYS_GETPID`, `SYS_BRK`, `SYS_UNAME`, `SYS_CLOCK_GETTIME`, `SYS_WRITE`, `SYS_EXIT`).
pub fn el0_user_selftest() -> bool {
    let elf = build_sample_aarch64_elf();
    let loaded = match parse_aarch64_elf(&elf) {
        Ok(l) => l,
        Err(_) => return false,
    };

    if loaded.entry != SAMPLE_LOAD_BASE + SAMPLE_ENTRY_OFF as u64
        || loaded.load_base != SAMPLE_LOAD_BASE
        || loaded.load_end != SAMPLE_LOAD_BASE + 256
        || loaded.segment_count != 1
        || !loaded.wx_clean
    {
        return false;
    }

    // Verify ELF W^X enforcement rejects a PF_W | PF_X segment.
    let mut bad_wx_elf = elf;
    put_u32_le(&mut bad_wx_elf, ELF64_EHDR_SIZE + 4, PF_R | PF_W | PF_X);
    if parse_aarch64_elf(&bad_wx_elf).is_ok() {
        return false;
    }

    // Verify non-AArch64 ELF rejection (e.g. EM_X86_64 = 62).
    let mut bad_arch_elf = elf;
    put_u16_le(&mut bad_arch_elf, 18, 62);
    if parse_aarch64_elf(&bad_arch_elf).is_ok() {
        return false;
    }

    // Map EL0 RX code + RW stack in a 4-level Arm64AddressSpace and verify W^X bits.
    let mut space = match Arm64AddressSpace::new() {
        Some(s) => s,
        None => return false,
    };
    let user_code_pa: u64 = 0x4200_0000;
    let user_stack_va: u64 = 0x007F_F000;
    let user_stack_pa: u64 = 0x4200_1000;
    if space
        .map_page(loaded.load_base, user_code_pa, MapFlags::user_rx())
        .is_err()
    {
        return false;
    }
    if space
        .map_page(user_stack_va, user_stack_pa, MapFlags::user_rw())
        .is_err()
    {
        return false;
    }
    let (pa_code, desc_code) = match space.translate(loaded.entry) {
        Some(v) => v,
        None => return false,
    };
    if pa_code != user_code_pa + SAMPLE_ENTRY_OFF as u64
        || (desc_code & AP_MASK) != AP_EL0_RO
        || (desc_code & PXN) == 0
        || (desc_code & UXN) != 0
    {
        return false;
    }
    let (pa_stack, desc_stack) = match space.translate(user_stack_va + 0xFF0) {
        Some(v) => v,
        None => return false,
    };
    if pa_stack != user_stack_pa + 0xFF0
        || (desc_stack & AP_MASK) != AP_EL0_RW
        || (desc_stack & PXN) == 0
        || (desc_stack & UXN) == 0
    {
        return false;
    }

    // Load ELF image into simulated EL0 user page at SAMPLE_LOAD_BASE.
    let mut user_mem = [0u8; PAGE_SIZE];
    user_mem[..elf.len()].copy_from_slice(&elf);

    let mut proc = El0ProcessState::new(42, SAMPLE_LOAD_BASE + 0x400);
    let mut frame = El0TrapFrame::new_user(loaded.entry, user_stack_va + 0xFF0);
    if frame.spsr_el1 != SPSR_EL0T || frame.elr_el1 != loaded.entry {
        return false;
    }

    // 1. SYS_GETPID
    frame.x[8] = SYS_GETPID;
    if !dispatch_svc_syscall(&mut proc, &mut frame, &mut user_mem, SAMPLE_LOAD_BASE)
        || frame.x[0] != 42
    {
        return false;
    }

    // 2. SYS_BRK query + expand
    frame.x[8] = SYS_BRK;
    frame.x[0] = 0;
    if !dispatch_svc_syscall(&mut proc, &mut frame, &mut user_mem, SAMPLE_LOAD_BASE)
        || frame.x[0] != SAMPLE_LOAD_BASE + 0x400
    {
        return false;
    }
    frame.x[8] = SYS_BRK;
    frame.x[0] = SAMPLE_LOAD_BASE + 0x800;
    if !dispatch_svc_syscall(&mut proc, &mut frame, &mut user_mem, SAMPLE_LOAD_BASE)
        || frame.x[0] != SAMPLE_LOAD_BASE + 0x800
        || proc.brk_curr != SAMPLE_LOAD_BASE + 0x800
    {
        return false;
    }

    // 3. SYS_UNAME into user_mem[0x400..0x400 + 390]
    let uts_va = SAMPLE_LOAD_BASE + 0x400;
    frame.x[8] = SYS_UNAME;
    frame.x[0] = uts_va;
    if !dispatch_svc_syscall(&mut proc, &mut frame, &mut user_mem, SAMPLE_LOAD_BASE)
        || frame.x[0] != 0
    {
        return false;
    }
    if &user_mem[0x400..0x405] != b"WMOS\0"
        || &user_mem[0x400 + NEW_UTS_FIELD_LEN * 4..0x400 + NEW_UTS_FIELD_LEN * 4 + 8]
            != b"aarch64\0"
    {
        return false;
    }

    // 4. SYS_CLOCK_GETTIME into user_mem[0x600..0x610]
    let ts_va = SAMPLE_LOAD_BASE + 0x600;
    frame.x[8] = SYS_CLOCK_GETTIME;
    frame.x[0] = CLOCK_MONOTONIC;
    frame.x[1] = ts_va;
    if !dispatch_svc_syscall(&mut proc, &mut frame, &mut user_mem, SAMPLE_LOAD_BASE)
        || frame.x[0] != 0
    {
        return false;
    }
    let tv_nsec = i64::from_le_bytes([
        user_mem[0x608],
        user_mem[0x609],
        user_mem[0x60A],
        user_mem[0x60B],
        user_mem[0x60C],
        user_mem[0x60D],
        user_mem[0x60E],
        user_mem[0x60F],
    ]);
    if !(0..1_000_000_000).contains(&tv_nsec) {
        return false;
    }

    // 5. SYS_MMAP anonymous RW succeeds and W+X is rejected.
    frame.x[8] = SYS_MMAP;
    frame.x[0] = 0;
    frame.x[1] = PAGE_SIZE as u64;
    frame.x[2] = PROT_WRITE | PROT_EXEC;
    frame.x[3] = MAP_ANONYMOUS;
    if !dispatch_svc_syscall(&mut proc, &mut frame, &mut user_mem, SAMPLE_LOAD_BASE)
        || frame.x[0] != (-EINVAL) as u64
    {
        return false;
    }
    frame.x[2] = PROT_WRITE;
    if !dispatch_svc_syscall(&mut proc, &mut frame, &mut user_mem, SAMPLE_LOAD_BASE)
        || frame.x[0] != SAMPLE_LOAD_BASE + 0x1000
    {
        return false;
    }

    // 6. Execute the embedded AArch64 machine code stream from the parsed ELF:
    //    mov x8, #64; svc #0; mov x8, #93; mov x0, #0; svc #0
    frame.elr_el1 = loaded.entry;
    frame.x[0] = 1; // stdout
    frame.x[1] = SAMPLE_LOAD_BASE + SAMPLE_MSG_OFF as u64;
    frame.x[2] = SAMPLE_MSG.len() as u64;

    let mut steps = 0usize;
    while !proc.exited && steps < 16 {
        let insn_bytes = match user_slice(&user_mem, SAMPLE_LOAD_BASE, frame.elr_el1, 4) {
            Some(b) => b,
            None => return false,
        };
        let insn = u32::from_le_bytes([insn_bytes[0], insn_bytes[1], insn_bytes[2], insn_bytes[3]]);
        frame.elr_el1 += 4;
        steps += 1;

        if insn == AARCH64_SVC_0 {
            let keep_running =
                dispatch_svc_syscall(&mut proc, &mut frame, &mut user_mem, SAMPLE_LOAD_BASE);
            if !keep_running {
                break;
            }
        } else if (insn & 0xFFE0_0000) == 0xD280_0000 {
            // MOVZ Xd, #imm16, LSL #0
            let imm16 = ((insn >> 5) & 0xFFFF) as u64;
            let rd = (insn & 0x1F) as usize;
            if rd < 31 {
                frame.x[rd] = imm16;
            }
        } else {
            return false;
        }
    }

    steps == 5
        && proc.exited
        && proc.exit_code == 0
        && proc.stdout_bytes() == SAMPLE_MSG
}
