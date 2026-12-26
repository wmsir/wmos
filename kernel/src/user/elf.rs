//! ELF64 `ET_EXEC` + `ET_DYN` (PIE & Shared Object `.so`) Loader & Dynamic Linker
//! with CSPRNG ASLR, W^X (`PF_W`/`PF_X`) page protection, and Linux System V ABI stack.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::copy_nonoverlapping;

pub use crate::arch::syscall::SandboxPolicy;
use crate::arch::syscall;
use crate::crypto;
use crate::fs;
use crate::mem::vmm::{self, UserAddressSpace};
use crate::serial_println;

const ET_EXEC: u16 = 2;
const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
/// ELF64 program header type specifying the dynamic linker interpreter path (`PT_INTERP`).
#[allow(dead_code)]
pub const PT_INTERP: u32 = 3;
/// ELF64 program header type specifying the Thread-Local Storage template (`PT_TLS`).
#[allow(dead_code)]
pub const PT_TLS: u32 = 7;

const PF_X: u32 = 1;
const PF_W: u32 = 2;

// ELF64 Dynamic Tags
const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_PLTRELSZ: i64 = 2;
const DT_HASH: i64 = 4;
const DT_STRTAB: i64 = 5;
const DT_SYMTAB: i64 = 6;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;
const DT_JMPREL: i64 = 23;
const DT_GNU_HASH: i64 = 0x6FFF_FEF5;

// x86_64 Dynamic Relocation Types
const R_X86_64_NONE: u32 = 0;
const R_X86_64_64: u32 = 1;
const R_X86_64_COPY: u32 = 5;
const R_X86_64_GLOB_DAT: u32 = 6;
const R_X86_64_JUMP_SLOT: u32 = 7;
const R_X86_64_RELATIVE: u32 = 8;
const R_X86_64_DTPMOD64: u32 = 16;
const R_X86_64_DTPOFF64: u32 = 17;
const R_X86_64_TPOFF64: u32 = 18;

const USER_ADDR_CEIL: u64 = 0x0000_7000_0000_0000;
const PIE_ASLR_BASE: u64 = 0x0000_0000_5555_0000;
const DYN_LIB_BASE: u64 = 0x0000_0000_6000_0000;
/// Base user virtual address below `USER_STACK_BASE` for the 4 KiB W^X `linux-vdso.so.1` page.
#[allow(dead_code)]
pub const VDSO_USER_BASE: u64 = 0x0000_7FFF_EFE0_0000;
const USER_STACK_BASE: u64 = 0x0000_7FFF_F000_0000;
const USER_STACK_PAGES: u64 = 512; // 2 MiB stack for real GNU GCC cc1 -O2 / QuickJS / FFmpeg Ring-3 execution
const USER_STACK_TOP: u64 = USER_STACK_BASE + USER_STACK_PAGES * PAGE_SIZE;
const PAGE_SIZE: u64 = 4096;
const MAX_SHARED_LIBS: usize = 8;
const MAX_INTERP_PATH_LEN: usize = 256;

// Linux x86_64 Auxiliary Vector tags
const AT_NULL: u64 = 0;
const AT_PHDR: u64 = 3;
const AT_PHENT: u64 = 4;
const AT_PHNUM: u64 = 5;
const AT_PAGESZ: u64 = 6;
const AT_BASE: u64 = 7;
const AT_ENTRY: u64 = 9;
const AT_UID: u64 = 11;
const AT_EUID: u64 = 12;
const AT_GID: u64 = 13;
const AT_EGID: u64 = 14;
const AT_RANDOM: u64 = 25;
/// Linux x86_64 auxiliary vector tag pointing to the executable filename string (`31`).
pub const AT_EXECFN: u64 = 31;
/// Linux x86_64 auxiliary vector tag pointing to the Ring-3 `vDSO` ELF64 header (`33`).
pub const AT_SYSINFO_EHDR: u64 = 33;

const DEFAULT_ENVP: [&str; 4] = [
    "HOME=/home/wmos",
    "PATH=/opt/gcc/bin:/disk/bin:/bin:/usr/bin",
    "TMPDIR=/tmp",
    "LD_LIBRARY_PATH=/opt/gcc/lib:/disk/lib:/lib",
];

/// Output captured from a synchronous Ring-3 ELF64 execution.
pub struct ExecOutput {
    pub exit_code: i64,
    pub stdout: String,
}

/// Prepared Ring-3 process image ready for synchronous or hardware-preemptive execution.
pub struct PreparedElf {
    pub user_space: Box<UserAddressSpace>,
    pub entry: u64,
    pub user_rsp: u64,
    pub brk_base: u64,
    #[allow(dead_code)]
    pub interp: Option<String>,
    #[allow(dead_code)]
    pub needed_libs: Vec<String>,
    #[allow(dead_code)]
    pub vdso_base: u64,
    #[allow(dead_code)]
    pub reloc_count: usize,
}

/// Static inspection report for `ldd <elf>`.
pub struct ElfDynamicSummary {
    pub is_dyn: bool,
    #[allow(dead_code)]
    pub interp: Option<String>,
    pub needed: Vec<String>,
    pub exported_syms: Vec<String>,
    pub reloc_count: usize,
}

struct DynTableInfo {
    needed_offs: Vec<u64>,
    strtab: u64,
    symtab: u64,
    hash: u64,
    gnu_hash: u64,
    rela: u64,
    relasz: u64,
    relaent: u64,
    jmprel: u64,
    pltrelsz: u64,
}

struct LoadedObject {
    load_bias: u64,
    dyn_info: Option<DynTableInfo>,
    sym_count: usize,
    tls_tp_offset: u64,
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

#[inline]
fn read_i64(bytes: &[u8], off: usize) -> i64 {
    read_u64(bytes, off) as i64
}

fn aslr_page_jitter(max_pages: u64) -> u64 {
    if max_pages == 0 {
        return 0;
    }
    let mut raw = [0u8; 8];
    crypto::csprng_fill(&mut raw);
    let val = u64::from_le_bytes(raw);
    (val % max_pages) * PAGE_SIZE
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

/// Reads mapped bytes from `user_space` at `va` via HHDM.
#[allow(dead_code)]
pub fn read_user_mapped_bytes(user_space: &UserAddressSpace, va: u64, dst: &mut [u8]) -> bool {
    read_mapped_bytes(user_space, vmm::hhdm_offset(), va, dst)
}

/// Returns the hardware leaf 4 KiB PTE flags for `virt` in `user_space`, or `None` if unmapped.
#[allow(dead_code)]
pub fn query_user_pte_flags(user_space: &UserAddressSpace, virt: u64) -> Option<u64> {
    if virt >= 0x0000_8000_0000_0000 {
        return None;
    }
    let hhdm = vmm::hhdm_offset();
    let addr_mask: u64 = 0x000F_FFFF_FFFF_F000;
    let idxs = [
        ((virt >> 39) & 0x1FF) as usize,
        ((virt >> 30) & 0x1FF) as usize,
        ((virt >> 21) & 0x1FF) as usize,
        ((virt >> 12) & 0x1FF) as usize,
    ];
    let mut table_phys = user_space.pml4_phys() & addr_mask;
    if table_phys == 0 {
        return None;
    }
    unsafe {
        for &idx in &idxs[..3] {
            let table = &*((table_phys + hhdm) as *const [u64; 512]);
            let entry = table[idx];
            if (entry & vmm::PRESENT) == 0 || (entry & vmm::HUGE_PAGE) != 0 {
                return None;
            }
            table_phys = entry & addr_mask;
        }
        let pt = &*((table_phys + hhdm) as *const [u64; 512]);
        let leaf = pt[idxs[3]];
        if (leaf & vmm::PRESENT) == 0 {
            None
        } else {
            Some(leaf)
        }
    }
}

/// Extracts and validates an ELF64 `PT_INTERP` (`p_type == 3`) dynamic linker path.
pub fn extract_pt_interp(bytes: &[u8]) -> Result<Option<String>, &'static str> {
    if bytes.len() < 64 || &bytes[0..4] != b"\x7FELF" || bytes[4] != 2 || bytes[5] != 1 {
        return Err("Unsupported ELF format (expected ELF64 LSB)");
    }
    let e_phoff = read_u64(bytes, 32);
    let e_phentsize = read_u16(bytes, 54) as usize;
    let e_phnum = read_u16(bytes, 56) as usize;
    if e_phentsize < 56 || e_phnum == 0 {
        return Err("Invalid ELF program header table");
    }
    let ph_end = (e_phoff as usize)
        .checked_add(e_phnum.saturating_mul(e_phentsize))
        .ok_or("ELF program header overflow")?;
    if ph_end > bytes.len() {
        return Err("ELF program headers extend past file end");
    }

    for i in 0..e_phnum {
        let ph_off = (e_phoff as usize) + i * e_phentsize;
        let p_type = read_u32(bytes, ph_off);
        if p_type != PT_INTERP {
            continue;
        }
        let p_offset = read_u64(bytes, ph_off + 8);
        let p_filesz = read_u64(bytes, ph_off + 32);
        if p_filesz < 2 || p_filesz > MAX_INTERP_PATH_LEN as u64 {
            return Err("Invalid ELF PT_INTERP segment size");
        }
        let end = p_offset
            .checked_add(p_filesz)
            .ok_or("ELF PT_INTERP file offset overflow")?;
        if end > bytes.len() as u64 {
            return Err("ELF PT_INTERP segment truncated");
        }
        let raw = &bytes[p_offset as usize..end as usize];
        let Some(nul_pos) = raw.iter().position(|&b| b == 0) else {
            return Err("ELF PT_INTERP path missing NUL terminator");
        };
        if nul_pos == 0 || !raw[nul_pos..].iter().all(|&b| b == 0) {
            return Err("Invalid ELF PT_INTERP NUL padding");
        }
        let path_str = core::str::from_utf8(&raw[..nul_pos])
            .map_err(|_| "ELF PT_INTERP path is not valid UTF-8")?;
        if !path_str.starts_with('/') || path_str.contains("..") {
            return Err("ELF PT_INTERP path must be canonical absolute path");
        }
        return Ok(Some(String::from(path_str)));
    }
    Ok(None)
}

/// Reads bytes from an already-mapped user address space via HHDM (bypasses RO PTE traps in kernel).
fn read_mapped_bytes(user_space: &UserAddressSpace, hhdm: u64, va: u64, dst: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < dst.len() {
        let cur_va = va.wrapping_add(done as u64);
        let Some(phys) = user_space.translate_user(cur_va) else {
            return false;
        };
        let page_rem = (PAGE_SIZE - (cur_va & (PAGE_SIZE - 1))) as usize;
        let chunk = page_rem.min(dst.len() - done);
        unsafe {
            copy_nonoverlapping((phys + hhdm) as *const u8, dst.as_mut_ptr().add(done), chunk);
        }
        done += chunk;
    }
    true
}

/// Writes bytes into already-mapped user pages via HHDM (allows patching RELRO GOT/PLT during dynamic load).
fn write_mapped_bytes(user_space: &UserAddressSpace, hhdm: u64, va: u64, src: &[u8]) -> bool {
    let mut done = 0usize;
    while done < src.len() {
        let cur_va = va.wrapping_add(done as u64);
        let Some(phys) = user_space.translate_user(cur_va) else {
            return false;
        };
        let page_rem = (PAGE_SIZE - (cur_va & (PAGE_SIZE - 1))) as usize;
        let chunk = page_rem.min(src.len() - done);
        unsafe {
            copy_nonoverlapping(src.as_ptr().add(done), (phys + hhdm) as *mut u8, chunk);
        }
        done += chunk;
    }
    true
}

fn read_mapped_u32(user_space: &UserAddressSpace, hhdm: u64, va: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    if read_mapped_bytes(user_space, hhdm, va, &mut b) {
        Some(u32::from_le_bytes(b))
    } else {
        None
    }
}

fn read_mapped_u64(user_space: &UserAddressSpace, hhdm: u64, va: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    if read_mapped_bytes(user_space, hhdm, va, &mut b) {
        Some(u64::from_le_bytes(b))
    } else {
        None
    }
}

fn read_mapped_cstr(user_space: &UserAddressSpace, hhdm: u64, va: u64, max_len: usize) -> Option<String> {
    let mut out = Vec::new();
    for i in 0..max_len {
        let mut b = [0u8; 1];
        if !read_mapped_bytes(user_space, hhdm, va.wrapping_add(i as u64), &mut b) {
            return None;
        }
        if b[0] == 0 {
            return Some(String::from_utf8_lossy(&out).into_owned());
        }
        out.push(b[0]);
    }
    None
}

fn parse_dynamic_table(
    user_space: &UserAddressSpace,
    hhdm: u64,
    dyn_va: u64,
    dyn_memsz: u64,
) -> DynTableInfo {
    let mut info = DynTableInfo {
        needed_offs: Vec::new(),
        strtab: 0,
        symtab: 0,
        hash: 0,
        gnu_hash: 0,
        rela: 0,
        relasz: 0,
        relaent: 24,
        jmprel: 0,
        pltrelsz: 0,
    };
    let max_entries = (dyn_memsz / 16).min(512);
    for idx in 0..max_entries {
        let off = dyn_va.wrapping_add(idx * 16);
        let (Some(tag_u), Some(val)) = (
            read_mapped_u64(user_space, hhdm, off),
            read_mapped_u64(user_space, hhdm, off + 8),
        ) else {
            break;
        };
        let tag = tag_u as i64;
        if tag == DT_NULL {
            break;
        }
        match tag {
            DT_NEEDED => info.needed_offs.push(val),
            DT_STRTAB => info.strtab = val,
            DT_SYMTAB => info.symtab = val,
            DT_HASH => info.hash = val,
            DT_GNU_HASH => info.gnu_hash = val,
            DT_RELA => info.rela = val,
            DT_RELASZ => info.relasz = val,
            DT_RELAENT => {
                if val >= 24 {
                    info.relaent = val;
                }
            }
            DT_JMPREL => info.jmprel = val,
            DT_PLTRELSZ => info.pltrelsz = val,
            _ => {}
        }
    }
    info
}

fn infer_sym_count(user_space: &UserAddressSpace, hhdm: u64, bias: u64, dyn_info: &DynTableInfo) -> usize {
    if dyn_info.hash != 0 {
        let hash_va = bias.wrapping_add(dyn_info.hash);
        if let Some(nchain) = read_mapped_u32(user_space, hhdm, hash_va + 4) {
            return (nchain as usize).min(4096);
        }
    }
    if dyn_info.gnu_hash != 0 {
        let gh = bias.wrapping_add(dyn_info.gnu_hash);
        let (Some(nbuckets), Some(symoffset), Some(bloom_size)) = (
            read_mapped_u32(user_space, hhdm, gh),
            read_mapped_u32(user_space, hhdm, gh + 4),
            read_mapped_u32(user_space, hhdm, gh + 8),
        ) else {
            return 0;
        };
        let buckets_va = gh + 16 + (bloom_size as u64) * 8;
        let chains_va = buckets_va + (nbuckets as u64) * 4;
        let mut max_sym = symoffset;
        for b in 0..nbuckets.min(2048) {
            if let Some(s) = read_mapped_u32(user_space, hhdm, buckets_va + (b as u64) * 4) {
                if s > max_sym {
                    max_sym = s;
                }
            }
        }
        if max_sym >= symoffset {
            let mut cur = max_sym;
            for _ in 0..4096 {
                let chain_idx = cur.saturating_sub(symoffset);
                let Some(entry) = read_mapped_u32(user_space, hhdm, chains_va + (chain_idx as u64) * 4) else {
                    break;
                };
                if (entry & 1) != 0 {
                    return ((cur + 1) as usize).min(4096);
                }
                cur += 1;
            }
        }
        return (symoffset as usize).min(4096);
    }
    // Fallback heuristic if neither DT_HASH nor DT_GNU_HASH is present
    if dyn_info.symtab != 0 && dyn_info.strtab > dyn_info.symtab {
        return (((dyn_info.strtab - dyn_info.symtab) / 24) as usize).min(512);
    }
    0
}

fn load_elf_object_segments(
    bytes: &[u8],
    user_space: &mut UserAddressSpace,
    hhdm: u64,
    load_bias: u64,
) -> Result<(u64, u64, Option<(u64, u64)>, u64), &'static str> {
    if bytes.len() < 64 {
        return Err("ELF header truncated");
    }
    if &bytes[0..4] != b"\x7FELF" || bytes[4] != 2 || bytes[5] != 1 {
        return Err("Unsupported ELF format (expected ELF64 LSB)");
    }
    let e_type = read_u16(bytes, 16);
    let e_machine = read_u16(bytes, 18);
    if (e_type != ET_EXEC && e_type != ET_DYN) || e_machine != EM_X86_64 {
        return Err("Unsupported ELF type/arch (expected x86_64 ET_EXEC or ET_DYN)");
    }
    let e_phoff = read_u64(bytes, 32);
    let e_phentsize = read_u16(bytes, 54) as usize;
    let e_phnum = read_u16(bytes, 56) as usize;
    if e_phentsize < 56 || e_phnum == 0 {
        return Err("Invalid ELF program header table");
    }
    let ph_end = (e_phoff as usize)
        .checked_add(e_phnum.saturating_mul(e_phentsize))
        .ok_or("ELF program header overflow")?;
    if ph_end > bytes.len() {
        return Err("ELF program headers extend past file end");
    }

    let mut loaded_segments = 0usize;
    let mut max_end_va = load_bias;
    let mut phdr_va: u64 = 0;
    let mut dyn_seg: Option<(u64, u64)> = None;
    let mut tls_tp_offset: u64 = 0;

    for i in 0..e_phnum {
        let ph_off = (e_phoff as usize) + i * e_phentsize;
        let p_type = read_u32(bytes, ph_off);
        if p_type == PT_DYNAMIC {
            let p_vaddr = read_u64(bytes, ph_off + 16);
            let p_memsz = read_u64(bytes, ph_off + 40);
            dyn_seg = Some((load_bias.wrapping_add(p_vaddr), p_memsz));
            continue;
        }
        if p_type == PT_TLS {
            let tls_filesz = read_u64(bytes, ph_off + 32);
            let tls_memsz = read_u64(bytes, ph_off + 40);
            let raw_align = read_u64(bytes, ph_off + 48).max(16);
            if tls_memsz < tls_filesz || !raw_align.is_power_of_two() {
                return Err("Invalid ELF PT_TLS segment bounds");
            }
            if tls_memsz > 0 {
                let mask = raw_align - 1;
                tls_tp_offset = tls_memsz
                    .checked_add(mask)
                    .ok_or("ELF PT_TLS size overflow")?
                    & !mask;
            }
            continue;
        }
        if p_type != PT_LOAD {
            continue;
        }

        let p_flags = read_u32(bytes, ph_off + 4);
        let p_offset = read_u64(bytes, ph_off + 8);
        let raw_vaddr = read_u64(bytes, ph_off + 16);
        let p_filesz = read_u64(bytes, ph_off + 32);
        let p_memsz = read_u64(bytes, ph_off + 40);

        let p_vaddr = load_bias
            .checked_add(raw_vaddr)
            .ok_or("ELF PT_LOAD address overflow")?;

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

        if phdr_va == 0
            && e_phoff >= p_offset
            && e_phoff + (e_phnum * e_phentsize) as u64 <= file_end
        {
            phdr_va = p_vaddr + (e_phoff - p_offset);
        }

        loaded_segments += 1;
        let writable = (p_flags & PF_W) != 0;
        let executable = (p_flags & PF_X) != 0;
        let start_page = p_vaddr & !(PAGE_SIZE - 1);
        let end_page = (seg_end + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        if end_page > max_end_va {
            max_end_va = end_page;
        }

        let mut page_virt = start_page;
        while page_virt < end_page {
            let phys = user_space.ensure_user_page_perms(page_virt, writable, executable)?;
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
    Ok((max_end_va, phdr_va, dyn_seg, tls_tp_offset))
}

fn find_shared_library(soname: &str) -> Option<Vec<u8>> {
    let trimmed = soname.trim();
    let clean = trimmed.trim_start_matches('/');
    if clean.is_empty() || clean.contains("..") {
        return None;
    }
    let base = clean.rsplit('/').next().unwrap_or(clean);
    if clean.contains('/') {
        if let Some(data) = fs::read(clean) {
            return Some(data);
        }
        let disk_rel = format!("disk/{}", clean);
        if let Some(data) = fs::read(&disk_rel) {
            return Some(data);
        }
    }
    let candidates = [
        format!("lib64/{}", base),
        format!("disk/lib64/{}", base),
        format!("usr/lib/{}", base),
        format!("disk/usr/lib/{}", base),
        format!("disk/lib/{}", base),
        format!("lib/{}", base),
        format!("disk/bin/{}", base),
    ];
    for p in &candidates {
        if let Some(data) = fs::read(p) {
            return Some(data);
        }
    }
    crate::user::wayland_sysroot::resolve_sysroot_so(trimmed)
}

fn lookup_tls_symbol(
    user_space: &UserAddressSpace,
    hhdm: u64,
    objects: &[LoadedObject],
    name: &str,
) -> Option<(usize, u64)> {
    for idx in (0..objects.len()).rev() {
        let obj = &objects[idx];
        let Some(ref d) = obj.dyn_info else {
            continue;
        };
        if d.symtab == 0 || d.strtab == 0 || obj.sym_count == 0 {
            continue;
        }
        let symtab_va = obj.load_bias.wrapping_add(d.symtab);
        let strtab_va = obj.load_bias.wrapping_add(d.strtab);
        for s in 1..obj.sym_count {
            let mut raw = [0u8; 24];
            if !read_mapped_bytes(user_space, hhdm, symtab_va + (s as u64) * 24, &mut raw) {
                break;
            }
            let st_name = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            let st_shndx = u16::from_le_bytes([raw[6], raw[7]]);
            let st_value = read_u64(&raw, 8);
            if st_shndx == 0 {
                continue;
            }
            if let Some(sym_name) =
                read_mapped_cstr(user_space, hhdm, strtab_va + st_name as u64, 128)
            {
                if sym_name == name {
                    return Some((idx, st_value));
                }
            }
        }
    }
    None
}

fn lookup_dynamic_symbol(
    user_space: &UserAddressSpace,
    hhdm: u64,
    objects: &[LoadedObject],
    name: &str,
) -> Option<(u64, u64)> {
    // Search shared libraries first, then main object (standard global symbol resolution)
    for idx in (0..objects.len()).rev() {
        let obj = &objects[idx];
        let Some(ref d) = obj.dyn_info else {
            continue;
        };
        if d.symtab == 0 || d.strtab == 0 || obj.sym_count == 0 {
            continue;
        }
        let symtab_va = obj.load_bias.wrapping_add(d.symtab);
        let strtab_va = obj.load_bias.wrapping_add(d.strtab);
        for s in 1..obj.sym_count {
            let mut raw = [0u8; 24];
            if !read_mapped_bytes(user_space, hhdm, symtab_va + (s as u64) * 24, &mut raw) {
                break;
            }
            let st_name = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            let st_shndx = u16::from_le_bytes([raw[6], raw[7]]);
            let st_value = u64::from_le_bytes([
                raw[8], raw[9], raw[10], raw[11], raw[12], raw[13], raw[14], raw[15],
            ]);
            let st_size = u64::from_le_bytes([
                raw[16], raw[17], raw[18], raw[19], raw[20], raw[21], raw[22], raw[23],
            ]);
            if st_shndx == 0 || st_value == 0 {
                continue;
            }
            if let Some(sym_name) = read_mapped_cstr(user_space, hhdm, strtab_va + st_name as u64, 128) {
                if sym_name == name {
                    return Some((obj.load_bias.wrapping_add(st_value), st_size));
                }
            }
        }
    }
    None
}

fn apply_rela_table(
    user_space: &UserAddressSpace,
    hhdm: u64,
    objects: &[LoadedObject],
    obj_idx: usize,
    table_va: u64,
    table_bytes: u64,
    entry_size: u64,
) -> Result<usize, &'static str> {
    if table_va == 0 || table_bytes == 0 || entry_size < 24 {
        return Ok(0);
    }
    let obj = &objects[obj_idx];
    let Some(ref d) = obj.dyn_info else {
        return Ok(0);
    };
    let symtab_va = obj.load_bias.wrapping_add(d.symtab);
    let strtab_va = obj.load_bias.wrapping_add(d.strtab);
    let count = (table_bytes / entry_size).min(4096);
    let mut applied = 0usize;

    for i in 0..count {
        let mut raw = [0u8; 24];
        if !read_mapped_bytes(user_space, hhdm, table_va + i * entry_size, &mut raw) {
            return Err("Failed reading ELF RELA entry");
        }
        let r_offset = read_u64(&raw, 0);
        let r_info = read_u64(&raw, 8);
        let r_addend = read_i64(&raw, 16);
        let r_type = (r_info & 0xFFFF_FFFF) as u32;
        let r_sym = (r_info >> 32) as usize;
        let target_va = obj.load_bias.wrapping_add(r_offset);

        match r_type {
            R_X86_64_NONE => {}
            R_X86_64_RELATIVE => {
                let val = (obj.load_bias as i64).wrapping_add(r_addend) as u64;
                if !write_mapped_bytes(user_space, hhdm, target_va, &val.to_le_bytes()) {
                    return Err("Failed patching R_X86_64_RELATIVE");
                }
                applied += 1;
            }
            R_X86_64_GLOB_DAT | R_X86_64_JUMP_SLOT | R_X86_64_64 | R_X86_64_COPY => {
                let mut sym_raw = [0u8; 24];
                if d.symtab == 0
                    || !read_mapped_bytes(user_space, hhdm, symtab_va + (r_sym as u64) * 24, &mut sym_raw)
                {
                    return Err("Dynamic symbol index out of range");
                }
                let st_name = u32::from_le_bytes([sym_raw[0], sym_raw[1], sym_raw[2], sym_raw[3]]);
                let st_bind = sym_raw[4] >> 4;
                let sym_name = read_mapped_cstr(user_space, hhdm, strtab_va + st_name as u64, 128)
                    .ok_or("Invalid dynamic symbol name")?;
                let resolved = lookup_dynamic_symbol(user_space, hhdm, objects, &sym_name);
                let (sym_addr, sym_size) = match resolved {
                    Some(v) => v,
                    None => {
                        if st_bind == 2 {
                            // STB_WEAK unresolved -> 0
                            (0u64, 0u64)
                        } else {
                            serial_println!("[wmos] ld.so unresolved symbol: {}", sym_name);
                            return Err("Unresolved dynamic symbol in shared library");
                        }
                    }
                };

                if r_type == R_X86_64_COPY {
                    let sz = (sym_size as usize).min(4096);
                    if sz > 0 && sym_addr != 0 {
                        let mut tmp = alloc::vec![0u8; sz];
                        if read_mapped_bytes(user_space, hhdm, sym_addr, &mut tmp) {
                            let _ = write_mapped_bytes(user_space, hhdm, target_va, &tmp);
                        }
                    }
                } else {
                    let val = if r_type == R_X86_64_64 {
                        (sym_addr as i64).wrapping_add(r_addend) as u64
                    } else {
                        sym_addr
                    };
                    if !write_mapped_bytes(user_space, hhdm, target_va, &val.to_le_bytes()) {
                        return Err("Failed patching GOT/PLT relocation");
                    }
                }
                applied += 1;
            }
            R_X86_64_DTPMOD64 | R_X86_64_DTPOFF64 | R_X86_64_TPOFF64 => {
                let (def_idx, sym_tls_off) = if r_sym == 0 {
                    (obj_idx, 0u64)
                } else {
                    let mut sym_raw = [0u8; 24];
                    if d.symtab == 0
                        || !read_mapped_bytes(
                            user_space,
                            hhdm,
                            symtab_va + (r_sym as u64) * 24,
                            &mut sym_raw,
                        )
                    {
                        return Err("TLS dynamic symbol index out of range");
                    }
                    let st_name =
                        u32::from_le_bytes([sym_raw[0], sym_raw[1], sym_raw[2], sym_raw[3]]);
                    let st_bind = sym_raw[4] >> 4;
                    let st_shndx = u16::from_le_bytes([sym_raw[6], sym_raw[7]]);
                    let st_val = read_u64(&sym_raw, 8);
                    if st_name == 0 && st_shndx != 0 {
                        (obj_idx, st_val)
                    } else {
                        let sym_name =
                            read_mapped_cstr(user_space, hhdm, strtab_va + st_name as u64, 128)
                                .ok_or("Invalid TLS symbol name")?;
                        match lookup_tls_symbol(user_space, hhdm, objects, &sym_name) {
                            Some(found) => found,
                            None if st_shndx != 0 => (obj_idx, st_val),
                            None if st_bind == 2 => (obj_idx, 0),
                            None => return Err("Unresolved TLS dynamic symbol"),
                        }
                    }
                };

                let val = match r_type {
                    R_X86_64_DTPMOD64 => (def_idx + 1) as u64,
                    R_X86_64_DTPOFF64 => (sym_tls_off as i64).wrapping_add(r_addend) as u64,
                    _ => {
                        let mod_tp = objects[def_idx].tls_tp_offset.max(16) as i64;
                        (sym_tls_off as i64)
                            .wrapping_add(r_addend)
                            .wrapping_sub(mod_tp) as u64
                    }
                };
                if !write_mapped_bytes(user_space, hhdm, target_va, &val.to_le_bytes()) {
                    return Err("Failed patching TLS GOT relocation");
                }
                applied += 1;
            }
            _ => {
                // Skip unknown non-essential relocation types safely
            }
        }
    }
    Ok(applied)
}

/// Maps the 4 KiB Ring-3 `linux-vdso.so.1` ELF64 image strictly W^X (`PRESENT | USER`,
/// read+execute, non-writable) below the user stack and returns its virtual base address.
fn map_vdso_page(user_space: &mut UserAddressSpace, hhdm: u64) -> Result<u64, &'static str> {
    let vdso_va = VDSO_USER_BASE + aslr_page_jitter(64);
    let vdso_bytes = crate::user::wayland_sysroot::build_vdso_elf64_page();
    let phys = crate::mem::pmm::alloc_frame().ok_or("Out of physical frames for vDSO page")?;
    unsafe {
        copy_nonoverlapping(
            vdso_bytes.as_ptr(),
            (phys + hhdm) as *mut u8,
            PAGE_SIZE as usize,
        );
    }
    if let Err(e) = user_space.map_user_page_perms(vdso_va, phys, false, true) {
        crate::mem::pmm::free_frame(phys);
        return Err(e);
    }
    Ok(vdso_va)
}

/// Builds a System V AMD64 / Linux `glibc` & `musl` initial stack (`argc`, `argv`, `envp`, `auxv`)
/// with CSPRNG `AT_RANDOM`, `AT_EXECFN`, `AT_SYSINFO_EHDR` (`vDSO`), and ASLR jitter.
#[allow(clippy::too_many_arguments)]
fn build_initial_stack(
    user_space: &mut UserAddressSpace,
    hhdm: u64,
    args: &[&str],
    envp: &[&str],
    exe_path: Option<&str>,
    phdr_va: u64,
    phent: u64,
    phnum: u64,
    entry: u64,
    base_va: u64,
    vdso_va: u64,
) -> Result<u64, &'static str> {
    let stack_jitter = aslr_page_jitter(8); // 0..28 KiB random stack offset inside 2 MiB stack
    let mut sp = USER_STACK_TOP - 16 - stack_jitter;

    // 16 cryptographically random bytes for AT_RANDOM
    sp -= 16;
    let rand_va = sp;
    let mut rand_bytes = [0u8; 16];
    crypto::csprng_fill(&mut rand_bytes);
    write_user_bytes(user_space, hhdm, rand_va, &rand_bytes)?;

    let execfn_str = exe_path
        .or_else(|| args.first().copied())
        .unwrap_or("wmos-app");
    let execfn_len = execfn_str.len() + 1;
    if sp < USER_STACK_BASE + 4096 + execfn_len as u64 {
        return Err("Initial user stack overflow");
    }
    sp -= execfn_len as u64;
    let execfn_va = sp;
    write_user_bytes(user_space, hhdm, execfn_va, execfn_str.as_bytes())?;
    write_user_bytes(
        user_space,
        hhdm,
        execfn_va + execfn_str.len() as u64,
        &[0],
    )?;

    let env_strs: &[&str] = if envp.is_empty() {
        &DEFAULT_ENVP
    } else {
        envp
    };
    let mut env_ptrs = Vec::with_capacity(env_strs.len());
    for &env_s in env_strs {
        let len = env_s.len() + 1;
        if sp < USER_STACK_BASE + 4096 + len as u64 {
            return Err("Initial user stack overflow in envp");
        }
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
        if sp < USER_STACK_BASE + 4096 + len as u64 {
            return Err("Initial user stack overflow in argv");
        }
        sp -= len as u64;
        write_user_bytes(user_space, hhdm, sp, arg_s.as_bytes())?;
        write_user_bytes(user_space, hhdm, sp + arg_s.len() as u64, &[0])?;
        arg_ptrs.push(sp);
    }

    let mut words: Vec<u64> = Vec::with_capacity(40 + arg_ptrs.len() + env_ptrs.len());
    words.push(arg_ptrs.len() as u64);
    for p in arg_ptrs {
        words.push(p);
    }
    words.push(0);
    for p in env_ptrs {
        words.push(p);
    }
    words.push(0);

    let auxv: [(u64, u64); 14] = [
        (AT_PHDR, phdr_va),
        (AT_PHENT, phent),
        (AT_PHNUM, phnum),
        (AT_PAGESZ, PAGE_SIZE),
        (AT_BASE, base_va),
        (AT_ENTRY, entry),
        (AT_UID, 0),
        (AT_EUID, 0),
        (AT_GID, 0),
        (AT_EGID, 0),
        (AT_RANDOM, rand_va),
        (AT_EXECFN, execfn_va),
        (AT_SYSINFO_EHDR, vdso_va),
        (AT_NULL, 0),
    ];
    for (k, v) in auxv {
        words.push(k);
        words.push(v);
    }

    let total_bytes = (words.len() * 8) as u64;
    if sp < USER_STACK_BASE + 4096 + total_bytes {
        return Err("Initial user stack frame overflow");
    }
    sp = (sp - total_bytes) & !15;

    let mut frame = Vec::with_capacity(words.len() * 8);
    for w in words {
        frame.extend_from_slice(&w.to_le_bytes());
    }
    write_user_bytes(user_space, hhdm, sp, &frame)?;
    Ok(sp)
}

/// Inspects an ELF64 binary's dynamic section (`PT_INTERP`, `DT_NEEDED`, exported symbols, relocations) for `ldd`.
pub fn inspect_elf(bytes: &[u8]) -> Result<ElfDynamicSummary, &'static str> {
    if bytes.len() < 64 || &bytes[0..4] != b"\x7FELF" || bytes[4] != 2 || bytes[5] != 1 {
        return Err("Not a valid ELF64 LSB binary");
    }
    let interp = extract_pt_interp(bytes)?;
    let e_type = read_u16(bytes, 16);
    let is_dyn = e_type == ET_DYN;
    let mut user_space = UserAddressSpace::create_user_space()?;
    let hhdm = vmm::hhdm_offset();
    let bias = if is_dyn { PIE_ASLR_BASE } else { 0 };
    let (_, _, dyn_seg, _) = load_elf_object_segments(bytes, &mut user_space, hhdm, bias)?;

    let mut needed = Vec::new();
    let mut exported_syms = Vec::new();
    let mut reloc_count = 0usize;

    if let Some((dyn_va, dyn_sz)) = dyn_seg {
        let d = parse_dynamic_table(&user_space, hhdm, dyn_va, dyn_sz);
        if d.strtab != 0 {
            let strtab_va = bias.wrapping_add(d.strtab);
            for &off in &d.needed_offs {
                if let Some(s) = read_mapped_cstr(&user_space, hhdm, strtab_va + off, 128) {
                    needed.push(s);
                }
            }
            let sym_cnt = infer_sym_count(&user_space, hhdm, bias, &d);
            if d.symtab != 0 && sym_cnt > 1 {
                let symtab_va = bias.wrapping_add(d.symtab);
                for i in 1..sym_cnt.min(64) {
                    let mut raw = [0u8; 24];
                    if !read_mapped_bytes(&user_space, hhdm, symtab_va + (i as u64) * 24, &mut raw) {
                        break;
                    }
                    let st_name = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                    let st_shndx = u16::from_le_bytes([raw[6], raw[7]]);
                    let st_value = read_u64(&raw, 8);
                    if st_shndx != 0 && st_value != 0 {
                        if let Some(nm) = read_mapped_cstr(&user_space, hhdm, strtab_va + st_name as u64, 96) {
                            if !nm.is_empty() {
                                exported_syms.push(nm);
                            }
                        }
                    }
                }
            }
        }
        if d.rela != 0 && d.relaent >= 24 {
            reloc_count += (d.relasz / d.relaent) as usize;
        }
        if d.jmprel != 0 {
            reloc_count += (d.pltrelsz / 24) as usize;
        }
    }

    Ok(ElfDynamicSummary {
        is_dyn,
        interp,
        needed,
        exported_syms,
        reloc_count,
    })
}

/// Alias for [`inspect_elf`] returning the dynamic linker & `PT_INTERP` summary of an ELF64 image.
#[allow(dead_code)]
pub fn inspect_dynamic_elf(bytes: &[u8]) -> Result<ElfDynamicSummary, &'static str> {
    inspect_elf(bytes)
}

/// Loads, dynamically links (`.so`), applies W^X & ASLR, and builds the initial stack
/// with custom `envp` and explicit `AT_EXECFN` executable path.
pub(crate) fn prepare_elf_image_full(
    elf_bytes: &[u8],
    args: &[&str],
    envp: &[&str],
    exe_path: Option<&str>,
) -> Result<PreparedElf, &'static str> {
    let bytes = elf_bytes;
    if bytes.len() < 64 {
        return Err("ELF header truncated");
    }
    if &bytes[0..4] != b"\x7FELF" || bytes[4] != 2 || bytes[5] != 1 {
        return Err("Unsupported ELF format (expected ELF64 LSB)");
    }

    let e_type = read_u16(bytes, 16);
    let e_machine = read_u16(bytes, 18);
    if (e_type != ET_EXEC && e_type != ET_DYN) || e_machine != EM_X86_64 {
        return Err("Unsupported ELF type/arch (expected x86_64 ET_EXEC or ET_DYN)");
    }

    let raw_entry = read_u64(bytes, 24);
    let e_phentsize = read_u16(bytes, 54) as usize;
    let e_phnum = read_u16(bytes, 56) as usize;
    let interp = extract_pt_interp(bytes)?;

    let is_pie = e_type == ET_DYN;
    let load_bias = if is_pie {
        PIE_ASLR_BASE + aslr_page_jitter(256)
    } else {
        0
    };
    let e_entry = load_bias
        .checked_add(raw_entry)
        .ok_or("ELF entry overflow")?;
    if e_entry == 0 || e_entry >= USER_ADDR_CEIL {
        return Err("Invalid ELF user entry point");
    }

    let mut user_space = Box::new(UserAddressSpace::create_user_space()?);
    let hhdm = vmm::hhdm_offset();

    let (max_end_va, phdr_va, main_dyn_seg, main_tls_tp) =
        load_elf_object_segments(bytes, &mut user_space, hhdm, load_bias)?;

    let mut objects: Vec<LoadedObject> = Vec::new();
    let main_dyn = main_dyn_seg.map(|(va, sz)| parse_dynamic_table(&user_space, hhdm, va, sz));
    let main_syms = main_dyn
        .as_ref()
        .map_or(0, |d| infer_sym_count(&user_space, hhdm, load_bias, d));

    let mut pending_libs: Vec<String> = Vec::new();
    if let Some(ref d) = main_dyn {
        if d.strtab != 0 {
            let strtab_va = load_bias.wrapping_add(d.strtab);
            for &off in &d.needed_offs {
                if let Some(soname) = read_mapped_cstr(&user_space, hhdm, strtab_va + off, 128) {
                    if !pending_libs.iter().any(|x| x == &soname) {
                        pending_libs.push(soname);
                    }
                }
            }
        }
    }

    objects.push(LoadedObject {
        load_bias,
        dyn_info: main_dyn,
        sym_count: main_syms,
        tls_tp_offset: main_tls_tp,
    });

    let mut needed_libs: Vec<String> = Vec::new();
    let mut next_lib_va = DYN_LIB_BASE + aslr_page_jitter(256);
    let mut first_lib_base: u64 = 0;
    let mut interp_base: u64 = 0;

    if let Some(ref interp_path) = interp {
        let Some(interp_bytes) = find_shared_library(interp_path) else {
            serial_println!("[wmos] ld.so missing PT_INTERP: {}", interp_path);
            return Err("Required ELF PT_INTERP dynamic linker not found");
        };
        let ibias = next_lib_va;
        let (iend, _, idyn_seg, itls_tp) =
            load_elf_object_segments(&interp_bytes, &mut user_space, hhdm, ibias)?;
        let idyn = idyn_seg.map(|(va, sz)| parse_dynamic_table(&user_space, hhdm, va, sz));
        let isyms = idyn
            .as_ref()
            .map_or(0, |d| infer_sym_count(&user_space, hhdm, ibias, d));
        interp_base = ibias;
        objects.push(LoadedObject {
            load_bias: ibias,
            dyn_info: idyn,
            sym_count: isyms,
            tls_tp_offset: itls_tp,
        });
        next_lib_va = ((iend + 0x10_0000) & !0xFFF).max(ibias + 0x10_0000);
    }

    let mut cursor = 0usize;
    while cursor < pending_libs.len() && objects.len() <= MAX_SHARED_LIBS + 1 {
        let soname = pending_libs[cursor].clone();
        cursor += 1;

        let Some(so_bytes) = find_shared_library(&soname) else {
            serial_println!("[wmos] ld.so missing shared library: {}", soname);
            return Err("Required shared library (.so) not found in /disk/lib");
        };
        let lib_bias = next_lib_va;
        if first_lib_base == 0 {
            first_lib_base = lib_bias;
        }
        let (lib_end, _, lib_dyn_seg, lib_tls_tp) =
            load_elf_object_segments(&so_bytes, &mut user_space, hhdm, lib_bias)?;
        let lib_dyn = lib_dyn_seg.map(|(va, sz)| parse_dynamic_table(&user_space, hhdm, va, sz));
        let lib_syms = lib_dyn
            .as_ref()
            .map_or(0, |d| infer_sym_count(&user_space, hhdm, lib_bias, d));

        if let Some(ref d) = lib_dyn {
            if d.strtab != 0 {
                let strtab_va = lib_bias.wrapping_add(d.strtab);
                for &off in &d.needed_offs {
                    if let Some(dep) = read_mapped_cstr(&user_space, hhdm, strtab_va + off, 128) {
                        if !pending_libs.iter().any(|x| x == &dep) {
                            pending_libs.push(dep);
                        }
                    }
                }
            }
        }

        serial_println!(
            "[wmos] ld.so loaded {} at {:#x} syms={}",
            soname,
            lib_bias,
            lib_syms
        );
        needed_libs.push(soname);
        objects.push(LoadedObject {
            load_bias: lib_bias,
            dyn_info: lib_dyn,
            sym_count: lib_syms,
            tls_tp_offset: lib_tls_tp,
        });
        next_lib_va = ((lib_end + 0x10_0000) & !0xFFF).max(lib_bias + 0x10_0000);
    }

    // Apply all DT_RELA and DT_JMPREL relocations (dependencies first, then main executable)
    let mut reloc_count = 0usize;
    for idx in (0..objects.len()).rev() {
        let (rela_va, relasz, relaent, jmprel_va, pltrelsz) = match objects[idx].dyn_info {
            Some(ref d) => (
                if d.rela != 0 { objects[idx].load_bias.wrapping_add(d.rela) } else { 0 },
                d.relasz,
                d.relaent,
                if d.jmprel != 0 { objects[idx].load_bias.wrapping_add(d.jmprel) } else { 0 },
                d.pltrelsz,
            ),
            None => continue,
        };
        reloc_count += apply_rela_table(&user_space, hhdm, &objects, idx, rela_va, relasz, relaent)?;
        reloc_count += apply_rela_table(&user_space, hhdm, &objects, idx, jmprel_va, pltrelsz, 24)?;
    }

    // Map 4 KiB read+execute non-writable `linux-vdso.so.1` ELF64 page (strict W^X enforced)
    let vdso_base = map_vdso_page(&mut user_space, hhdm)?;

    // Allocate 2 MiB non-executable Ring-3 user stack (W^X enforced)
    for page_idx in 0..USER_STACK_PAGES {
        user_space.ensure_user_page_perms(USER_STACK_BASE + page_idx * PAGE_SIZE, true, false)?;
    }

    let aux_base = if interp_base != 0 {
        interp_base
    } else if first_lib_base != 0 {
        first_lib_base
    } else {
        load_bias
    };

    let user_rsp = build_initial_stack(
        &mut user_space,
        hhdm,
        args,
        envp,
        exe_path,
        phdr_va,
        e_phentsize as u64,
        e_phnum as u64,
        e_entry,
        aux_base,
        vdso_base,
    )?;

    if is_pie || !needed_libs.is_empty() {
        serial_println!(
            "[wmos] elf dyn ok pie={} base={:#x} stack={:#x} libs={} relocs={}",
            is_pie,
            load_bias,
            user_rsp,
            needed_libs.len(),
            reloc_count
        );
    }

    let brk_base = (max_end_va.max(0x0040_0000) + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    Ok(PreparedElf {
        user_space,
        entry: e_entry,
        user_rsp,
        brk_base,
        interp,
        needed_libs,
        vdso_base,
        reloc_count,
    })
}

/// Loads, dynamically links (`.so`), applies W^X & ASLR, and builds the initial stack with `envp`.
pub fn prepare_elf_image_with_env(
    elf_bytes: &[u8],
    args: &[&str],
    envp: &[&str],
) -> Result<PreparedElf, &'static str> {
    prepare_elf_image_full(elf_bytes, args, envp, None)
}

/// Loads, dynamically links (`.so`), applies W^X & ASLR, and builds the initial stack with default `envp`.
#[allow(dead_code)]
pub fn prepare_elf_image(bytes: &[u8], args: &[&str]) -> Result<PreparedElf, &'static str> {
    prepare_elf_image_with_env(bytes, args, &[])
}

/// Loads, dynamically links (`.so`), applies W^X & ASLR, and builds the initial stack for an ELF64 binary.
pub fn prepare_elf(bytes: &[u8], args: &[&str]) -> Result<PreparedElf, &'static str> {
    prepare_elf_image_with_env(bytes, args, &[])
}

/// Validates, dynamically links, and executes an ELF64 binary for `pid`/`ppid` under TCC `app_id`,
/// passing custom `envp` and explicit `exe_path` into Ring-3 `UserRuntime` and `AT_EXECFN`.
#[allow(clippy::too_many_arguments)]
pub fn run_elf_for_app_with_env(
    pid: u32,
    ppid: u32,
    app_id: &str,
    bytes: &[u8],
    args: &[&str],
    envp: &[&str],
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
    exe_path: Option<&str>,
) -> Result<ExecOutput, &'static str> {
    let eff_exe = exe_path
        .or_else(|| args.first().copied())
        .unwrap_or("wmos-app");
    let mut prepared = prepare_elf_image_full(bytes, args, envp, Some(eff_exe))?;
    let (exit_code, stdout) = syscall::enter_user_mode_with_io_app_exe(
        pid,
        ppid,
        app_id,
        eff_exe,
        prepared.entry,
        prepared.user_rsp,
        &mut prepared.user_space,
        prepared.brk_base,
        stdin,
        policy,
        log_stdout,
    );
    drop(prepared);
    crate::gfx::winsrv::unfocus_by_pid(pid);

    if log_stdout {
        serial_println!("[wmos] user elf exit={}", exit_code);
    }
    Ok(ExecOutput { exit_code, stdout })
}

/// Validates, dynamically links, and executes an ELF64 binary for `pid`/`ppid` under TCC `app_id`.
#[allow(clippy::too_many_arguments)]
pub fn run_elf_for_app(
    pid: u32,
    ppid: u32,
    app_id: &str,
    bytes: &[u8],
    args: &[&str],
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> Result<ExecOutput, &'static str> {
    run_elf_for_app_with_env(
        pid,
        ppid,
        app_id,
        bytes,
        args,
        &[],
        stdin,
        policy,
        log_stdout,
        None,
    )
}

/// Validates, dynamically links, and executes an x86_64 `ET_EXEC`/`ET_DYN` ELF64 binary for `pid`/`ppid`.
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
    run_elf_for_app(pid, ppid, "user_elf", bytes, args, stdin, policy, log_stdout)
}

/// Validates and executes an x86_64 ELF64 binary with `argv`, `envp`, `stdin`, `policy`, and optional `exe_path`.
#[allow(clippy::too_many_arguments)]
pub fn run_elf_with_io_and_env(
    elf_bytes: &[u8],
    args: &[&str],
    envp: &[&str],
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
    exe_path: Option<&str>,
) -> Result<ExecOutput, &'static str> {
    let prog = exe_path
        .or_else(|| args.first().copied())
        .unwrap_or("wmos-app");
    let pid = crate::user::proc::register_start(1, prog);
    match run_elf_for_app_with_env(
        pid,
        1,
        "user_elf",
        elf_bytes,
        args,
        envp,
        stdin,
        policy,
        log_stdout,
        Some(prog),
    ) {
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

/// Validates and executes an x86_64 ELF64 binary with `argv`, `stdin`, and `policy`.
pub fn run_elf_with_io(
    bytes: &[u8],
    args: &[&str],
    stdin: &[u8],
    policy: SandboxPolicy,
    log_stdout: bool,
) -> Result<ExecOutput, &'static str> {
    run_elf_with_io_and_env(bytes, args, &[], stdin, policy, log_stdout, None)
}

/// Validates and executes an x86_64 ELF64 binary under `policy` in Ring-3 user mode.
pub fn run_elf_sandboxed(bytes: &[u8], policy: SandboxPolicy) -> Result<ExecOutput, &'static str> {
    run_elf_with_io(bytes, &["wmos-app"], &[], policy, true)
}

/// Validates and executes an x86_64 ELF64 binary with unrestricted syscall policy.
pub fn run_elf(bytes: &[u8]) -> Result<ExecOutput, &'static str> {
    run_elf_sandboxed(bytes, SandboxPolicy::default_unrestricted())
}
