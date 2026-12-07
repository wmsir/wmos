//! Static x86_64 `ET_EXEC` ELF64 loader with Linux System V ABI stack (`argc`/`argv`/`envp`/`auxv`).

use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::copy_nonoverlapping;

pub use crate::arch::syscall::SandboxPolicy;
use crate::arch::syscall;
use crate::mem::vmm::{self, UserAddressSpace};
use crate::serial_println;

const PT_LOAD: u32 = 1;
const PF_W: u32 = 2;
const USER_ADDR_CEIL: u64 = 0x0000_7000_0000_0000;
const USER_STACK_BASE: u64 = 0x0000_7FFF_F000_0000;
const USER_STACK_PAGES: u64 = 128; // 512 KiB stack for real C/QuickJS/FFmpeg Ring-3 execution
const USER_STACK_TOP: u64 = USER_STACK_BASE + USER_STACK_PAGES * PAGE_SIZE;
const PAGE_SIZE: u64 = 4096;

// Linux x86_64 Auxiliary Vector tags
const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_RANDOM: u64 = 25;

/// Output captured from a synchronous Ring-3 ELF64 execution.
pub struct ExecOutput {
    pub exit_code: i64,
    pub stdout: String,
}

#[inline]
fn read_u16(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

#[inline]
fn read_u32(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

#[inline]
fn read_u64(bytes: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        bytes[off],
        bytes[off + 1],
        bytes[off + 2],
        bytes[off + 3],
        bytes[off + 4],
        bytes[off + 5],
        bytes[off + 6],
        bytes[off + 7],
    ])
}

fn write_user_bytes(
    user_space: &mut UserAddressSpace,
    hhdm: u64,
    mut va: u64,
    data: &[u8],
) -> Result<(), &'static str> {
    let mut off = 0usize;
    while off < data.len() {
        let page_va = va & !(PAGE_SIZE - 1);
        let page_off = (va - page_va) as usize;
        let chunk = (PAGE_SIZE as usize - page_off).min(data.len() - off);
        let phys = user_space.ensure_user_page(page_va, true)?;
        unsafe {
            copy_nonoverlapping(
                data.as_ptr().add(off),
                ((phys + hhdm) as *mut u8).add(page_off),
                chunk,
            );
        }
        va += chunk as u64;
        off += chunk;
    }
    Ok(())
}

/// Builds a System V AMD64 / Linux `musl` initial stack (`argc`, `argv`, `envp`, `auxv`).
fn build_initial_stack(
    user_space: &mut UserAddressSpace,
    hhdm: u64,
    args: &[&str],
    phdr_va: u64,
    phent: u64,
    phnum: u64,
    entry: u64,
) -> Result<u64, &'static str> {
    let mut sp = USER_STACK_TOP - 16;

    // 16 random bytes for AT_RANDOM
    sp -= 16;
    let rand_va = sp;
    let rand_bytes: [u8; 16] = [
        0x57, 0x4D, 0x4F, 0x53, 0x17, 0x00, 0xA5, 0x5A,
        0xC3, 0x3C, 0x91, 0x19, 0x7E, 0xE7, 0x42, 0x24,
    ];
    write_user_bytes(user_space, hhdm, rand_va, &rand_bytes)?;

    let env_strs: [&str; 2] = ["HOME=/home/wmos", "PATH=/bin:/usr/bin"];
    let mut env_ptrs = Vec::with_capacity(env_strs.len());
    for &env_s in &env_strs {
        let len = env_s.len() + 1;
        sp -= len as u64;
        write_user_bytes(user_space, hhdm, sp, env_s.as_bytes())?;
        write_user_bytes(user_space, hhdm, sp + env_s.len() as u64, &[0])?;
        env_ptrs.push(sp);
    }

    let eff_args: Vec<&str> = if args.is_empty() {
        alloc::vec!["wmos-app"]
    } else {
        args.to_vec()
    };
    let mut arg_ptrs = Vec::with_capacity(eff_args.len());
    for &arg_s in &eff_args {
        let len = arg_s.len() + 1;
        sp -= len as u64;
        write_user_bytes(user_space, hhdm, sp, arg_s.as_bytes())?;
        write_user_bytes(user_space, hhdm, sp + arg_s.len() as u64, &[0])?;
        arg_ptrs.push(sp);
    }

    let mut words: Vec<u64> = Vec::with_capacity(32 + arg_ptrs.len() + env_ptrs.len());
    words.push(arg_ptrs.len() as u64);
    for p in arg_ptrs {
        words.push(p);
    }
    words.push(0);
    for p in env_ptrs {
        words.push(p);
    }
    words.push(0);

    let auxv: [(u64, u64); 11] = [
        (AT_PHDR, phdr_va),
        (AT_PHENT, phent),
        (AT_PHNUM, phnum),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_ENTRY, entry),
        (AT_UID, 0),
        (AT_EUID, 0),
        (AT_GID, 0),
        (AT_EGID, 0),
        (AT_RANDOM, rand_va),
        (AT_NULL, 0),
    ];
    for (k, v) in auxv {
        words.push(k);
        words.push(v);
    }

    let total_bytes = (words.len() * 8) as u64;
    sp = (sp - total_bytes) & !15;

    let mut frame = Vec::with_capacity(words.len() * 8);
    for w in words {
        frame.extend_from_slice(&w.to_le_bytes());
    }
    write_user_bytes(user_space, hhdm, sp, &frame)?;
    Ok(sp)
}

/// Validates and executes a static x86_64 `ET_EXEC` ELF64 binary for an allocated POSIX `pid`/`ppid`.
#[allow(clippy::too_many_arguments)]
pub fn run_elf_for_pid(
    pid: u32,
    ppid: u32,
    bytes: &[u8],
    args: &[&str],
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> Result<ExecOutput, &'static str> {
    if bytes.len() < 64 {
        return Err("ELF header truncated");
    }
    if &bytes[0..4] != b"\x7FELF" || bytes[4] != 2 || bytes[5] != 1 {
        return Err("Unsupported ELF format (expected ELF64 LSB)");
    }

    let e_type = read_u16(bytes, 16);
    let e_machine = read_u16(bytes, 18);
    if e_type != 2 || e_machine != 62 {
        return Err("Unsupported ELF type/arch (expected x86_64 ET_EXEC)");
    }

    let e_entry = read_u64(bytes, 24);
    let e_phoff = read_u64(bytes, 32);
    let e_phentsize = read_u16(bytes, 54) as usize;
    let e_phnum = read_u16(bytes, 56) as usize;

    if e_entry == 0 || e_entry >= USER_ADDR_CEIL {
        return Err("Invalid ELF user entry point");
    }
    if e_phentsize < 56 || e_phnum == 0 {
        return Err("Invalid ELF program header table");
    }

    let ph_end = (e_phoff as usize)
        .checked_add(e_phnum.saturating_mul(e_phentsize))
        .ok_or("ELF program header overflow")?;
    if ph_end > bytes.len() {
        return Err("ELF program headers extend past file end");
    }

    let mut user_space = UserAddressSpace::create_user_space()?;
    let hhdm = vmm::hhdm_offset();
    let mut loaded_segments = 0usize;
    let mut max_end_va: u64 = 0x0040_0000;
    let mut phdr_va: u64 = 0;

    for i in 0..e_phnum {
        let ph_off = (e_phoff as usize) + i * e_phentsize;
        let p_type = read_u32(bytes, ph_off);
        if p_type != PT_LOAD {
            continue;
        }

        let p_flags = read_u32(bytes, ph_off + 4);
        let p_offset = read_u64(bytes, ph_off + 8);
        let p_vaddr = read_u64(bytes, ph_off + 16);
        let p_filesz = read_u64(bytes, ph_off + 32);
        let p_memsz = read_u64(bytes, ph_off + 40);

        if p_memsz < p_filesz || p_vaddr >= USER_ADDR_CEIL {
            return Err("Invalid ELF PT_LOAD segment bounds");
        }
        let seg_end = p_vaddr
            .checked_add(p_memsz)
            .ok_or("ELF PT_LOAD virtual address overflow")?;
        if seg_end >= USER_ADDR_CEIL {
            return Err("ELF PT_LOAD segment exceeds user space limit");
        }
        let file_end = p_offset
            .checked_add(p_filesz)
            .ok_or("ELF PT_LOAD file offset overflow")?;
        if file_end > bytes.len() as u64 {
            return Err("ELF PT_LOAD file data truncated");
        }

        if p_memsz == 0 {
            continue;
        }

        if phdr_va == 0 && e_phoff >= p_offset && e_phoff + (e_phnum * e_phentsize) as u64 <= file_end {
            phdr_va = p_vaddr + (e_phoff - p_offset);
        }

        loaded_segments += 1;
        let writable = (p_flags & PF_W) != 0;
        let start_page = p_vaddr & !(PAGE_SIZE - 1);
        let end_page = (seg_end + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        if end_page > max_end_va {
            max_end_va = end_page;
        }

        let mut page_virt = start_page;
        while page_virt < end_page {
            let phys = user_space.ensure_user_page(page_virt, writable)?;
            let page_end = page_virt + PAGE_SIZE;
            let file_vaddr_end = p_vaddr + p_filesz;

            let copy_start = page_virt.max(p_vaddr);
            let copy_end = page_end.min(file_vaddr_end);
            if copy_end > copy_start {
                let len = (copy_end - copy_start) as usize;
                let dst_off = (copy_start - page_virt) as usize;
                let src_off = (p_offset + (copy_start - p_vaddr)) as usize;
                unsafe {
                    copy_nonoverlapping(
                        bytes.as_ptr().add(src_off),
                        ((phys + hhdm) as *mut u8).add(dst_off),
                        len,
                    );
                }
            }

            page_virt += PAGE_SIZE;
        }
    }

    if loaded_segments == 0 {
        return Err("ELF image contains no PT_LOAD segments");
    }

    for page_idx in 0..USER_STACK_PAGES {
        user_space.ensure_user_page(USER_STACK_BASE + page_idx * PAGE_SIZE, true)?;
    }

    let user_rsp = build_initial_stack(
        &mut user_space,
        hhdm,
        args,
        phdr_va,
        e_phentsize as u64,
        e_phnum as u64,
        e_entry,
    )?;

    let brk_base = (max_end_va + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);

    let (exit_code, stdout) = syscall::enter_user_mode_with_io_pid(
        pid,
        ppid,
        e_entry,
        user_rsp,
        &mut user_space,
        brk_base,
        stdin,
        policy,
        log_stdout,
    );
    drop(user_space);

    if log_stdout {
        serial_println!("[wmos] user elf exit={}", exit_code);
    }
    Ok(ExecOutput { exit_code, stdout })
}

/// Validates and executes a static x86_64 `ET_EXEC` ELF64 binary with `argv`, `stdin`, and `policy`.
pub fn run_elf_with_io(
    bytes: &[u8],
    args: &[&str],
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> Result<ExecOutput, &'static str> {
    let prog = args.first().copied().unwrap_or("wmos-app");
    let pid = crate::user::proc::register_start(1, prog);
    match run_elf_for_pid(pid, 1, bytes, args, stdin, policy, log_stdout) {
        Ok(out) => {
            crate::user::proc::mark_exit(pid, out.exit_code, &out.stdout);
            Ok(out)
        }
        Err(e) => {
            crate::user::proc::mark_exit(pid, -1, e);
            Err(e)
        }
    }
}

/// Validates and executes a static x86_64 `ET_EXEC` ELF64 binary under `policy` in Ring-3 user mode.
pub fn run_elf_sandboxed(bytes: &[u8], policy: SandboxPolicy) -> Result<ExecOutput, &'static str> {
    run_elf_with_io(bytes, &["wmos-app"], &[], policy, true)
}

/// Validates and executes a static x86_64 `ET_EXEC` ELF64 binary with unrestricted syscall policy.
pub fn run_elf(bytes: &[u8]) -> Result<ExecOutput, &'static str> {
    run_elf_sandboxed(bytes, SandboxPolicy::default_unrestricted())
}
