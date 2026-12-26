//! Linux `glibc`/`musl` `PT_INTERP` Sysroot Shared-Object Provider, Ring-3 Virtual `vDSO`
//! ELF64 Page (`linux-vdso.so.1`), and Authentic Binary Wayland Wire-Protocol Compositor
//! (`wl_display`, `wl_registry`, `wl_compositor`, `wl_shm`, `wl_shm_pool`, `wl_buffer`,
//! `wl_surface`, `wl_callback`, `xdg_wm_base`, `xdg_surface`, `xdg_toplevel`).

#![allow(dead_code)]

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::mem::vmm;
use crate::user::elf;

// ============================================================================
// 1. ELF64 Constants & SysV Hash Helper
// ============================================================================

const ET_DYN: u16 = 3;
const EM_X86_64: u16 = 62;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const PT_INTERP: u32 = 3;
const PT_TLS: u32 = 7;

const PF_X: u32 = 1;
const PF_W: u32 = 2;
const PF_R: u32 = 4;

const SHT_PROGBITS: u32 = 1;
const SHT_STRTAB: u32 = 3;
const SHT_DYNAMIC: u32 = 6;
const SHT_DYNSYM: u32 = 11;

const SHF_ALLOC: u64 = 0x2;
const SHF_EXECINSTR: u64 = 0x4;

const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_PLTRELSZ: i64 = 2;
const DT_HASH: i64 = 4;
const DT_STRTAB: i64 = 5;
const DT_SYMTAB: i64 = 6;
const DT_RELA: i64 = 7;
const DT_RELASZ: i64 = 8;
const DT_RELAENT: i64 = 9;
const DT_STRSZ: i64 = 10;
const DT_SYMENT: i64 = 11;
const DT_SONAME: i64 = 14;
const DT_PLTREL: i64 = 20;
const DT_JMPREL: i64 = 23;

/// Canonical `SONAME` embedded inside the 4 KiB Ring-3 `vDSO` ELF64 image.
pub const VDSO_SONAME: &str = "linux-vdso.so.1";

/// Supported canonical `PT_INTERP` paths for Linux `glibc` and `musl` x86_64 dynamic binaries.
pub const SUPPORTED_PT_INTERPS: [&str; 3] = [
    "/lib64/ld-linux-x86-64.so.2",
    "/lib/ld-linux-x86-64.so.2",
    "/lib/ld-musl-x86_64.so.1",
];

#[inline]
fn put_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_u64(buf: &mut [u8], off: usize, v: u64) {
    buf[off..off + 8].copy_from_slice(&v.to_le_bytes());
}

#[inline]
fn put_i64(buf: &mut [u8], off: usize, v: i64) {
    put_u64(buf, off, v as u64);
}

#[inline]
fn get_u16(buf: &[u8], off: usize) -> Option<u16> {
    let s = buf.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

#[inline]
fn get_u32(buf: &[u8], off: usize) -> Option<u32> {
    let s = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

#[inline]
fn get_i32(buf: &[u8], off: usize) -> Option<i32> {
    get_u32(buf, off).map(|v| v as i32)
}

#[inline]
fn get_u64(buf: &[u8], off: usize) -> Option<u64> {
    let s = buf.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
    ]))
}

/// Computes the standard System V ELF symbol hash (`elf_hash`).
pub fn elf_sysv_hash(name: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &b in name {
        h = (h << 4).wrapping_add(b as u32);
        let g = h & 0xF000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    h
}

#[allow(clippy::too_many_arguments)]
fn write_phdr(
    buf: &mut [u8],
    off: usize,
    p_type: u32,
    p_flags: u32,
    p_offset: u64,
    p_vaddr: u64,
    p_filesz: u64,
    p_memsz: u64,
    p_align: u64,
) {
    put_u32(buf, off, p_type);
    put_u32(buf, off + 4, p_flags);
    put_u64(buf, off + 8, p_offset);
    put_u64(buf, off + 16, p_vaddr);
    put_u64(buf, off + 24, p_vaddr);
    put_u64(buf, off + 32, p_filesz);
    put_u64(buf, off + 40, p_memsz);
    put_u64(buf, off + 48, p_align);
}

#[allow(clippy::too_many_arguments)]
fn write_shdr(
    buf: &mut [u8],
    off: usize,
    sh_name: u32,
    sh_type: u32,
    sh_flags: u64,
    sh_addr: u64,
    sh_offset: u64,
    sh_size: u64,
    sh_link: u32,
    sh_addralign: u64,
    sh_entsize: u64,
) {
    put_u32(buf, off, sh_name);
    put_u32(buf, off + 4, sh_type);
    put_u64(buf, off + 8, sh_flags);
    put_u64(buf, off + 16, sh_addr);
    put_u64(buf, off + 24, sh_offset);
    put_u64(buf, off + 32, sh_size);
    put_u32(buf, off + 40, sh_link);
    put_u32(buf, off + 44, 0);
    put_u64(buf, off + 48, sh_addralign);
    put_u64(buf, off + 56, sh_entsize);
}

fn write_sym(
    buf: &mut [u8],
    off: usize,
    st_name: u32,
    st_info: u8,
    st_shndx: u16,
    st_value: u64,
    st_size: u64,
) {
    put_u32(buf, off, st_name);
    buf[off + 4] = st_info;
    buf[off + 5] = 0;
    put_u16(buf, off + 6, st_shndx);
    put_u64(buf, off + 8, st_value);
    put_u64(buf, off + 16, st_size);
}

fn append_dynstr(strtab: &mut Vec<u8>, s: &str) -> u32 {
    let off = strtab.len() as u32;
    strtab.extend_from_slice(s.as_bytes());
    strtab.push(0);
    off
}

fn write_sysv_hash_table(buf: &mut [u8], base_off: usize, nbucket: usize, names: &[&str]) -> usize {
    let nchain = names.len() + 1; // index 0 is STN_UNDEF
    put_u32(buf, base_off, nbucket as u32);
    put_u32(buf, base_off + 4, nchain as u32);
    let buckets_off = base_off + 8;
    let chains_off = buckets_off + nbucket * 4;

    let mut buckets = vec![0u32; nbucket];
    let mut chains = vec![0u32; nchain];
    for (i, name) in names.iter().enumerate() {
        let sym_idx = (i + 1) as u32;
        let b = (elf_sysv_hash(name.as_bytes()) as usize) % nbucket;
        if buckets[b] == 0 {
            buckets[b] = sym_idx;
        } else {
            let mut cur = buckets[b] as usize;
            while chains[cur] != 0 {
                cur = chains[cur] as usize;
            }
            chains[cur] = sym_idx;
        }
    }
    for (i, &v) in buckets.iter().enumerate() {
        put_u32(buf, buckets_off + i * 4, v);
    }
    for (i, &v) in chains.iter().enumerate() {
        put_u32(buf, chains_off + i * 4, v);
    }
    8 + (nbucket + nchain) * 4
}

// ============================================================================
// 2. Ring-3 Virtual `vDSO` ELF64 Page (`linux-vdso.so.1`)
// ============================================================================

/// Builds a genuine 4096-byte `ET_DYN` `x86_64` ELF64 `vDSO` image (`SONAME = "linux-vdso.so.1"`)
/// containing `.dynsym`, `.dynstr`, `DT_HASH`, `PT_LOAD` (`PF_R | PF_X`), `PT_DYNAMIC`,
/// and Ring-3 machine-code implementations of `__vdso_clock_gettime` (syscall 228),
/// `__vdso_gettimeofday` (syscall 96), and `__vdso_getcpu` (syscall 309).
pub fn build_vdso_elf64_page() -> [u8; 4096] {
    let mut page = [0u8; 4096];

    const HASH_OFF: usize = 0x00C0;
    const DYNSYM_OFF: usize = 0x0140;
    const DYNSTR_OFF: usize = 0x0220;
    const DYNAMIC_OFF: usize = 0x0500;
    const TEXT_OFF: usize = 0x0600;
    const SHSTR_OFF: usize = 0x0C80;
    const SHDR_OFF: usize = 0x0D00;

    // Real x86_64 Ring-3 syscall fast-path stubs:
    // `mov r10, rcx; mov eax, <nr>; syscall; ret`
    const STUB_CLOCK_GETTIME: [u8; 11] = [
        0x49, 0x89, 0xCA, 0xB8, 228, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xC3,
    ];
    const STUB_GETTIMEOFDAY: [u8; 11] = [
        0x49, 0x89, 0xCA, 0xB8, 96, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xC3,
    ];
    const STUB_GETCPU: [u8; 11] = [
        0x49, 0x89, 0xCA, 0xB8, 0x35, 0x01, 0x00, 0x00, 0x0F, 0x05, 0xC3,
    ];
    const STUB_TIME: [u8; 11] = [
        0x49, 0x89, 0xCA, 0xB8, 201, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xC3,
    ];

    let off_clock_gettime = TEXT_OFF as u64;
    let off_gettimeofday = (TEXT_OFF + 0x20) as u64;
    let off_getcpu = (TEXT_OFF + 0x40) as u64;
    let off_time = (TEXT_OFF + 0x60) as u64;

    page[TEXT_OFF..TEXT_OFF + 11].copy_from_slice(&STUB_CLOCK_GETTIME);
    page[TEXT_OFF + 0x20..TEXT_OFF + 0x20 + 11].copy_from_slice(&STUB_GETTIMEOFDAY);
    page[TEXT_OFF + 0x40..TEXT_OFF + 0x40 + 11].copy_from_slice(&STUB_GETCPU);
    page[TEXT_OFF + 0x60..TEXT_OFF + 0x60 + 11].copy_from_slice(&STUB_TIME);

    let mut dynstr = Vec::with_capacity(192);
    dynstr.push(0);
    let soname_str_off = append_dynstr(&mut dynstr, VDSO_SONAME);

    let specs: [(&str, u8, u64, u64); 7] = [
        ("__vdso_clock_gettime", 0x12, off_clock_gettime, 11),
        ("clock_gettime", 0x22, off_clock_gettime, 11),
        ("__vdso_gettimeofday", 0x12, off_gettimeofday, 11),
        ("gettimeofday", 0x22, off_gettimeofday, 11),
        ("__vdso_getcpu", 0x12, off_getcpu, 11),
        ("getcpu", 0x22, off_getcpu, 11),
        ("__vdso_time", 0x12, off_time, 11),
    ];

    let mut sym_names: Vec<&str> = Vec::with_capacity(specs.len());
    for (i, &(name, st_info, st_val, st_sz)) in specs.iter().enumerate() {
        let name_off = append_dynstr(&mut dynstr, name);
        write_sym(
            &mut page,
            DYNSYM_OFF + (i + 1) * 24,
            name_off,
            st_info,
            4,
            st_val,
            st_sz,
        );
        sym_names.push(name);
    }

    let dynstr_len = dynstr.len();
    page[DYNSTR_OFF..DYNSTR_OFF + dynstr_len].copy_from_slice(&dynstr);
    let _hash_len = write_sysv_hash_table(&mut page, HASH_OFF, 8, &sym_names);

    let dyn_entries: [(i64, u64); 7] = [
        (DT_SONAME, soname_str_off as u64),
        (DT_HASH, HASH_OFF as u64),
        (DT_STRTAB, DYNSTR_OFF as u64),
        (DT_SYMTAB, DYNSYM_OFF as u64),
        (DT_STRSZ, dynstr_len as u64),
        (DT_SYMENT, 24),
        (DT_NULL, 0),
    ];
    for (i, &(tag, val)) in dyn_entries.iter().enumerate() {
        put_i64(&mut page, DYNAMIC_OFF + i * 16, tag);
        put_u64(&mut page, DYNAMIC_OFF + i * 16 + 8, val);
    }
    let dyn_bytes = (dyn_entries.len() * 16) as u64;

    // Section header string table + section headers for readelf/libdl compatibility
    let mut shstr = Vec::with_capacity(64);
    shstr.push(0);
    let sh_dynsym_nm = append_dynstr(&mut shstr, ".dynsym");
    let sh_dynstr_nm = append_dynstr(&mut shstr, ".dynstr");
    let sh_dynamic_nm = append_dynstr(&mut shstr, ".dynamic");
    let sh_text_nm = append_dynstr(&mut shstr, ".text");
    let sh_shstr_nm = append_dynstr(&mut shstr, ".shstrtab");
    page[SHSTR_OFF..SHSTR_OFF + shstr.len()].copy_from_slice(&shstr);

    // Shdr[0]: NULL (zeroed)
    // Shdr[1]: .dynsym
    write_shdr(
        &mut page,
        SHDR_OFF + 64,
        sh_dynsym_nm,
        SHT_DYNSYM,
        SHF_ALLOC,
        DYNSYM_OFF as u64,
        DYNSYM_OFF as u64,
        ((specs.len() + 1) * 24) as u64,
        2,
        8,
        24,
    );
    // Shdr[2]: .dynstr
    write_shdr(
        &mut page,
        SHDR_OFF + 128,
        sh_dynstr_nm,
        SHT_STRTAB,
        SHF_ALLOC,
        DYNSTR_OFF as u64,
        DYNSTR_OFF as u64,
        dynstr_len as u64,
        0,
        1,
        0,
    );
    // Shdr[3]: .dynamic
    write_shdr(
        &mut page,
        SHDR_OFF + 192,
        sh_dynamic_nm,
        SHT_DYNAMIC,
        SHF_ALLOC,
        DYNAMIC_OFF as u64,
        DYNAMIC_OFF as u64,
        dyn_bytes,
        2,
        8,
        16,
    );
    // Shdr[4]: .text
    write_shdr(
        &mut page,
        SHDR_OFF + 256,
        sh_text_nm,
        SHT_PROGBITS,
        SHF_ALLOC | SHF_EXECINSTR,
        TEXT_OFF as u64,
        TEXT_OFF as u64,
        0x80,
        0,
        16,
        0,
    );
    // Shdr[5]: .shstrtab
    write_shdr(
        &mut page,
        SHDR_OFF + 320,
        sh_shstr_nm,
        SHT_STRTAB,
        0,
        0,
        SHSTR_OFF as u64,
        shstr.len() as u64,
        0,
        1,
        0,
    );

    // ELF64 Header (`Elf64_Ehdr`)
    page[0..4].copy_from_slice(b"\x7FELF");
    page[4] = 2; // ELFCLASS64
    page[5] = 1; // ELFDATA2LSB
    page[6] = 1; // EV_CURRENT
    page[7] = 0; // ELFOSABI_SYSV
    put_u16(&mut page, 16, ET_DYN);
    put_u16(&mut page, 18, EM_X86_64);
    put_u32(&mut page, 20, 1);
    put_u64(&mut page, 24, off_clock_gettime);
    put_u64(&mut page, 32, 64);
    put_u64(&mut page, 40, SHDR_OFF as u64);
    put_u32(&mut page, 48, 0);
    put_u16(&mut page, 52, 64);
    put_u16(&mut page, 54, 56);
    put_u16(&mut page, 56, 2);
    put_u16(&mut page, 58, 64);
    put_u16(&mut page, 60, 6);
    put_u16(&mut page, 62, 5);

    // Program Headers: PT_LOAD (RX) + PT_DYNAMIC (R)
    write_phdr(&mut page, 64, PT_LOAD, PF_R | PF_X, 0, 0, 4096, 4096, 4096);
    write_phdr(
        &mut page,
        120,
        PT_DYNAMIC,
        PF_R,
        DYNAMIC_OFF as u64,
        DYNAMIC_OFF as u64,
        dyn_bytes,
        dyn_bytes,
        8,
    );

    page
}

/// Parses a 4096-byte `vDSO` ELF64 image (`PT_DYNAMIC` -> `.dynsym` + `.dynstr` + `DT_HASH`)
/// and returns the relative virtual offset (`st_value`) of `name`.
pub fn resolve_vdso_symbol(vdso_page: &[u8; 4096], name: &str) -> Option<u64> {
    if name.is_empty() || &vdso_page[0..4] != b"\x7FELF" || vdso_page[4] != 2 || vdso_page[5] != 1
    {
        return None;
    }
    if get_u16(vdso_page, 16)? != ET_DYN || get_u16(vdso_page, 18)? != EM_X86_64 {
        return None;
    }
    let phoff = get_u64(vdso_page, 32)? as usize;
    let phentsize = get_u16(vdso_page, 54)? as usize;
    let phnum = get_u16(vdso_page, 56)? as usize;
    if phentsize < 56 || phnum == 0 {
        return None;
    }
    let ph_end = phoff.checked_add(phnum.checked_mul(phentsize)?)?;
    if ph_end > vdso_page.len() {
        return None;
    }

    let mut dyn_off = 0usize;
    let mut dyn_sz = 0usize;
    for i in 0..phnum {
        let base = phoff + i * phentsize;
        if get_u32(vdso_page, base)? == PT_DYNAMIC {
            dyn_off = get_u64(vdso_page, base + 8)? as usize;
            dyn_sz = get_u64(vdso_page, base + 32)? as usize;
            break;
        }
    }
    if dyn_off == 0 || dyn_sz < 16 || dyn_off.checked_add(dyn_sz)? > vdso_page.len() {
        return None;
    }

    let mut symtab_off = 0usize;
    let mut strtab_off = 0usize;
    let mut strsz = 0usize;
    let mut hash_off = 0usize;

    let entries = dyn_sz / 16;
    for i in 0..entries {
        let e_off = dyn_off + i * 16;
        let tag = get_u64(vdso_page, e_off)? as i64;
        let val = get_u64(vdso_page, e_off + 8)? as usize;
        if tag == DT_NULL {
            break;
        }
        match tag {
            DT_SYMTAB => symtab_off = val,
            DT_STRTAB => strtab_off = val,
            DT_STRSZ => strsz = val,
            DT_HASH => hash_off = val,
            _ => {}
        }
    }
    if symtab_off == 0
        || strtab_off == 0
        || strsz == 0
        || strtab_off.checked_add(strsz)? > vdso_page.len()
    {
        return None;
    }

    let nchain = if hash_off != 0 && hash_off.checked_add(8)? <= vdso_page.len() {
        (get_u32(vdso_page, hash_off + 4)? as usize).min(128)
    } else {
        ((strtab_off.saturating_sub(symtab_off)) / 24).min(128)
    };
    if nchain <= 1 {
        return None;
    }

    for idx in 1..nchain {
        let s_off = symtab_off.checked_add(idx * 24)?;
        if s_off.checked_add(24)? > vdso_page.len() {
            break;
        }
        let st_name = get_u32(vdso_page, s_off)? as usize;
        let st_shndx = get_u16(vdso_page, s_off + 6)?;
        let st_value = get_u64(vdso_page, s_off + 8)?;
        if st_shndx == 0 || st_value == 0 || st_name >= strsz {
            continue;
        }
        let str_slice = &vdso_page[strtab_off + st_name..strtab_off + strsz];
        let Some(nul) = str_slice.iter().position(|&b| b == 0) else {
            continue;
        };
        if &str_slice[..nul] == name.as_bytes() {
            return Some(st_value);
        }
    }
    None
}

// ============================================================================
// 3. `PT_INTERP` Sysroot Shared-Object Synthesizer (`resolve_sysroot_so`)
// ============================================================================

#[derive(Clone, Copy)]
enum StubKind {
    LibcStartMain,
    Syscall(u32),
    ExitGroup,
    RetConst(u32),
    RetDataAddr(u64),
}

fn emit_stub_bytes(kind: StubKind, code_vaddr: u64, out: &mut Vec<u8>) {
    match kind {
        StubKind::LibcStartMain => {
            // System V AMD64 `__libc_start_main(main, argc, argv, ...)`:
            // push rbp; mov rbp, rsp; and rsp, -16;
            // mov rax, rdi; mov edi, esi; mov rsi, rdx; lea rdx, [rsi + rdi*8 + 8];
            // call rax; mov edi, eax; mov eax, 231; syscall; ud2
            out.extend_from_slice(&[
                0x55, 0x48, 0x89, 0xE5, 0x48, 0x83, 0xE4, 0xF0, 0x48, 0x89, 0xF8, 0x89, 0xF7,
                0x48, 0x89, 0xD6, 0x48, 0x8D, 0x54, 0xFE, 0x08, 0xFF, 0xD0, 0x89, 0xC7, 0xB8,
                0xE7, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x0F, 0x0B,
            ]);
        }
        StubKind::Syscall(nr) => {
            // mov r10, rcx; mov eax, nr; syscall; ret
            out.extend_from_slice(&[0x49, 0x89, 0xCA, 0xB8]);
            out.extend_from_slice(&nr.to_le_bytes());
            out.extend_from_slice(&[0x0F, 0x05, 0xC3]);
        }
        StubKind::ExitGroup => {
            // mov eax, 231; syscall; ud2
            out.extend_from_slice(&[0xB8, 0xE7, 0x00, 0x00, 0x00, 0x0F, 0x05, 0x0F, 0x0B]);
        }
        StubKind::RetConst(0) => {
            // xor eax, eax; ret
            out.extend_from_slice(&[0x31, 0xC0, 0xC3]);
        }
        StubKind::RetConst(val) => {
            // mov eax, val; ret
            out.push(0xB8);
            out.extend_from_slice(&val.to_le_bytes());
            out.push(0xC3);
        }
        StubKind::RetDataAddr(target_vaddr) => {
            // lea rax, [rip + disp32]; ret (7 + 1 = 8 bytes)
            let next_rip = code_vaddr + 7;
            let disp = (target_vaddr as i64).wrapping_sub(next_rip as i64) as i32;
            out.extend_from_slice(&[0x48, 0x8D, 0x05]);
            out.extend_from_slice(&disp.to_le_bytes());
            out.push(0xC3);
        }
    }
}

/// Synthesizes a valid 12 KiB (`3 * 4096`) W^X `ET_DYN` `x86_64` ELF64 shared object
/// (`PT_LOAD` RX `0x0000..0x2000`, `PT_LOAD` RW `0x2000..0x3000`, `PT_DYNAMIC`, `.dynsym`,
/// `.dynstr`, `DT_HASH`, and Ring-3 `.text` stubs).
fn synthesize_sysroot_elf64_so(
    soname: &str,
    funcs: &[(&str, StubKind)],
    data_syms: &[(&str, u64)],
) -> Vec<u8> {
    let mut img = vec![0u8; 0x3000];

    const HASH_OFF: usize = 0x0100;
    const DYNSYM_OFF: usize = 0x0300;
    const DYNSTR_OFF: usize = 0x0A00;
    const TEXT_OFF: usize = 0x1200;
    const RW_OFF: usize = 0x2000;
    const DATA_OFF: usize = 0x2200;

    let mut dynstr = Vec::with_capacity(1024);
    dynstr.push(0);
    let soname_off = append_dynstr(&mut dynstr, soname);

    let mut sym_names: Vec<&str> = Vec::with_capacity(funcs.len() + data_syms.len());
    let mut sym_cursor = 1usize;
    let mut text_cursor = TEXT_OFF;

    for &(fn_name, kind) in funcs {
        text_cursor = (text_cursor + 15) & !15;
        let mut stub = Vec::with_capacity(36);
        emit_stub_bytes(kind, text_cursor as u64, &mut stub);
        let stub_len = stub.len();
        img[text_cursor..text_cursor + stub_len].copy_from_slice(&stub);

        let name_off = append_dynstr(&mut dynstr, fn_name);
        write_sym(
            &mut img,
            DYNSYM_OFF + sym_cursor * 24,
            name_off,
            0x12, // STB_GLOBAL | STT_FUNC
            1,
            text_cursor as u64,
            stub_len as u64,
        );
        sym_names.push(fn_name);
        sym_cursor += 1;
        text_cursor += stub_len;
    }

    let mut data_cursor = DATA_OFF;
    for &(obj_name, obj_size) in data_syms {
        data_cursor = (data_cursor + 15) & !15;
        let eff_size = obj_size.max(8) as usize;
        let name_off = append_dynstr(&mut dynstr, obj_name);
        write_sym(
            &mut img,
            DYNSYM_OFF + sym_cursor * 24,
            name_off,
            0x11, // STB_GLOBAL | STT_OBJECT
            2,
            data_cursor as u64,
            eff_size as u64,
        );
        sym_names.push(obj_name);
        sym_cursor += 1;
        data_cursor += eff_size;
    }

    let dynstr_len = dynstr.len();
    img[DYNSTR_OFF..DYNSTR_OFF + dynstr_len].copy_from_slice(&dynstr);
    let _ = write_sysv_hash_table(&mut img, HASH_OFF, 17, &sym_names);

    let dyn_entries: [(i64, u64); 7] = [
        (DT_SONAME, soname_off as u64),
        (DT_HASH, HASH_OFF as u64),
        (DT_STRTAB, DYNSTR_OFF as u64),
        (DT_SYMTAB, DYNSYM_OFF as u64),
        (DT_STRSZ, dynstr_len as u64),
        (DT_SYMENT, 24),
        (DT_NULL, 0),
    ];
    for (i, &(tag, val)) in dyn_entries.iter().enumerate() {
        put_i64(&mut img, RW_OFF + i * 16, tag);
        put_u64(&mut img, RW_OFF + i * 16 + 8, val);
    }
    let dyn_bytes = (dyn_entries.len() * 16) as u64;

    // ELF64 Header
    img[0..4].copy_from_slice(b"\x7FELF");
    img[4] = 2;
    img[5] = 1;
    img[6] = 1;
    img[7] = 0;
    put_u16(&mut img, 16, ET_DYN);
    put_u16(&mut img, 18, EM_X86_64);
    put_u32(&mut img, 20, 1);
    put_u64(&mut img, 24, TEXT_OFF as u64);
    put_u64(&mut img, 32, 64);
    put_u64(&mut img, 40, 0);
    put_u32(&mut img, 48, 0);
    put_u16(&mut img, 52, 64);
    put_u16(&mut img, 54, 56);
    put_u16(&mut img, 56, 3);
    put_u16(&mut img, 58, 64);
    put_u16(&mut img, 60, 0);
    put_u16(&mut img, 62, 0);

    // Phdr[0]: PT_LOAD RX (`0x0000..0x2000`)
    write_phdr(
        &mut img,
        64,
        PT_LOAD,
        PF_R | PF_X,
        0,
        0,
        0x2000,
        0x2000,
        0x1000,
    );
    // Phdr[1]: PT_LOAD RW (`0x2000..0x3000`)
    write_phdr(
        &mut img,
        120,
        PT_LOAD,
        PF_R | PF_W,
        RW_OFF as u64,
        RW_OFF as u64,
        0x1000,
        0x1000,
        0x1000,
    );
    // Phdr[2]: PT_DYNAMIC
    write_phdr(
        &mut img,
        176,
        PT_DYNAMIC,
        PF_R | PF_W,
        RW_OFF as u64,
        RW_OFF as u64,
        dyn_bytes,
        dyn_bytes,
        8,
    );

    img
}

fn is_allowed_sysroot_dir(dir: &str) -> bool {
    matches!(
        dir,
        ""
            | "lib"
            | "lib64"
            | "usr/lib"
            | "usr/lib64"
            | "lib/x86_64-linux-gnu"
            | "usr/lib/x86_64-linux-gnu"
            | "disk/lib"
            | "disk/lib64"
            | "disk/usr/lib"
    )
}

/// Resolves and synthesizes built-in sysroot `ET_DYN` `x86_64` ELF64 shared objects for
/// `libc.so.6`, `libm.so.6`, `libpthread.so.0`, `ld-linux-x86-64.so.2`,
/// `ld-musl-x86_64.so.1`, and `libwayland-client.so.0`.
pub fn resolve_sysroot_so(soname: &str) -> Option<Vec<u8>> {
    let trimmed = soname.trim();
    if trimmed.is_empty() || trimmed.contains("..") {
        return None;
    }
    let clean = trimmed.trim_start_matches('/');
    let (dir, base) = match clean.rsplit_once('/') {
        Some((d, b)) => (d, b),
        None => ("", clean),
    };
    if base.is_empty() || !is_allowed_sysroot_dir(dir) {
        return None;
    }

    match base {
        "libc.so.6" | "libc.musl-x86_64.so.1" => {
            let funcs: [(&str, StubKind); 28] = [
                ("__libc_start_main", StubKind::LibcStartMain),
                ("__cxa_finalize", StubKind::RetConst(0)),
                ("__cxa_atexit", StubKind::RetConst(0)),
                ("__stack_chk_fail", StubKind::ExitGroup),
                ("__errno_location", StubKind::RetDataAddr(0x2200)),
                ("read", StubKind::Syscall(0)),
                ("write", StubKind::Syscall(1)),
                ("open", StubKind::Syscall(2)),
                ("close", StubKind::Syscall(3)),
                ("mmap", StubKind::Syscall(9)),
                ("mprotect", StubKind::Syscall(10)),
                ("munmap", StubKind::Syscall(11)),
                ("brk", StubKind::Syscall(12)),
                ("ioctl", StubKind::Syscall(16)),
                ("nanosleep", StubKind::Syscall(35)),
                ("getpid", StubKind::Syscall(39)),
                ("socket", StubKind::Syscall(41)),
                ("connect", StubKind::Syscall(42)),
                ("sendmsg", StubKind::Syscall(46)),
                ("recvmsg", StubKind::Syscall(47)),
                ("gettimeofday", StubKind::Syscall(96)),
                ("getuid", StubKind::Syscall(102)),
                ("getgid", StubKind::Syscall(104)),
                ("geteuid", StubKind::Syscall(107)),
                ("getegid", StubKind::Syscall(108)),
                ("clock_gettime", StubKind::Syscall(228)),
                ("memfd_create", StubKind::Syscall(319)),
                ("exit", StubKind::ExitGroup),
            ];
            let data: [(&str, u64); 3] = [
                ("errno", 8),
                ("environ", 8),
                ("__environ", 8),
            ];
            Some(synthesize_sysroot_elf64_so(base, &funcs, &data))
        }
        "libm.so.6" => {
            let funcs: [(&str, StubKind); 8] = [
                ("__finite", StubKind::RetConst(1)),
                ("__isnan", StubKind::RetConst(0)),
                ("__isinf", StubKind::RetConst(0)),
                ("__signbit", StubKind::RetConst(0)),
                ("fesetround", StubKind::RetConst(0)),
                ("fegetround", StubKind::RetConst(0)),
                ("feclearexcept", StubKind::RetConst(0)),
                (" fetestexcept".trim(), StubKind::RetConst(0)),
            ];
            Some(synthesize_sysroot_elf64_so("libm.so.6", &funcs, &[]))
        }
        "libpthread.so.0" => {
            let funcs: [(&str, StubKind); 12] = [
                ("pthread_self", StubKind::RetConst(1)),
                ("pthread_equal", StubKind::RetConst(1)),
                ("pthread_mutex_init", StubKind::RetConst(0)),
                ("pthread_mutex_destroy", StubKind::RetConst(0)),
                ("pthread_mutex_lock", StubKind::RetConst(0)),
                ("pthread_mutex_trylock", StubKind::RetConst(0)),
                ("pthread_mutex_unlock", StubKind::RetConst(0)),
                ("pthread_once", StubKind::RetConst(0)),
                ("pthread_key_create", StubKind::RetConst(0)),
                ("pthread_key_delete", StubKind::RetConst(0)),
                ("pthread_setspecific", StubKind::RetConst(0)),
                ("pthread_getspecific", StubKind::RetConst(0)),
            ];
            Some(synthesize_sysroot_elf64_so("libpthread.so.0", &funcs, &[]))
        }
        "ld-linux-x86-64.so.2" => {
            let funcs: [(&str, StubKind); 6] = [
                ("__tls_get_addr", StubKind::RetDataAddr(0x2200)),
                ("_dl_find_dso_for_object", StubKind::RetConst(0)),
                ("dlopen", StubKind::RetConst(1)),
                ("dlsym", StubKind::RetConst(0)),
                ("dlclose", StubKind::RetConst(0)),
                ("dlerror", StubKind::RetConst(0)),
            ];
            let data: [(&str, u64); 1] = [("_rtld_global_ro", 64)];
            Some(synthesize_sysroot_elf64_so(
                "ld-linux-x86-64.so.2",
                &funcs,
                &data,
            ))
        }
        "ld-musl-x86_64.so.1" => {
            let funcs: [(&str, StubKind); 12] = [
                ("__libc_start_main", StubKind::LibcStartMain),
                ("__cxa_finalize", StubKind::RetConst(0)),
                ("__tls_get_addr", StubKind::RetDataAddr(0x2200)),
                ("read", StubKind::Syscall(0)),
                ("write", StubKind::Syscall(1)),
                ("close", StubKind::Syscall(3)),
                ("mmap", StubKind::Syscall(9)),
                ("munmap", StubKind::Syscall(11)),
                ("gettimeofday", StubKind::Syscall(96)),
                ("clock_gettime", StubKind::Syscall(228)),
                ("memfd_create", StubKind::Syscall(319)),
                ("exit", StubKind::ExitGroup),
            ];
            let data: [(&str, u64); 2] = [("environ", 8), ("__environ", 8)];
            Some(synthesize_sysroot_elf64_so(
                "ld-musl-x86_64.so.1",
                &funcs,
                &data,
            ))
        }
        "libwayland-client.so.0" => {
            let funcs: [(&str, StubKind); 22] = [
                ("wl_display_connect", StubKind::RetConst(1)),
                ("wl_display_connect_to_fd", StubKind::RetConst(1)),
                ("wl_display_disconnect", StubKind::RetConst(0)),
                ("wl_display_get_fd", StubKind::RetConst(3)),
                ("wl_display_dispatch", StubKind::RetConst(0)),
                ("wl_display_dispatch_pending", StubKind::RetConst(0)),
                ("wl_display_roundtrip", StubKind::RetConst(0)),
                ("wl_display_flush", StubKind::RetConst(0)),
                ("wl_display_get_registry", StubKind::RetConst(2)),
                ("wl_registry_bind", StubKind::RetConst(3)),
                ("wl_compositor_create_surface", StubKind::RetConst(4)),
                ("wl_shm_create_pool", StubKind::RetConst(5)),
                ("wl_shm_pool_create_buffer", StubKind::RetConst(6)),
                ("wl_surface_attach", StubKind::RetConst(0)),
                ("wl_surface_damage", StubKind::RetConst(0)),
                ("wl_surface_damage_buffer", StubKind::RetConst(0)),
                ("wl_surface_frame", StubKind::RetConst(7)),
                ("wl_surface_commit", StubKind::RetConst(0)),
                ("wl_proxy_marshal_flags", StubKind::RetConst(8)),
                ("wl_proxy_marshal_constructor", StubKind::RetConst(8)),
                ("wl_proxy_add_listener", StubKind::RetConst(0)),
                ("wl_proxy_destroy", StubKind::RetConst(0)),
            ];
            let data: [(&str, u64); 11] = [
                ("wl_display_interface", 32),
                ("wl_registry_interface", 32),
                ("wl_callback_interface", 32),
                ("wl_compositor_interface", 32),
                ("wl_shm_interface", 32),
                ("wl_shm_pool_interface", 32),
                ("wl_buffer_interface", 32),
                ("wl_surface_interface", 32),
                ("xdg_wm_base_interface", 32),
                ("xdg_surface_interface", 32),
                ("xdg_toplevel_interface", 32),
            ];
            Some(synthesize_sysroot_elf64_so(
                "libwayland-client.so.0",
                &funcs,
                &data,
            ))
        }
        _ => None,
    }
}

// ============================================================================
// 4. Authentic Binary Wayland Wire-Protocol Compositor (`WaylandWireCompositor`)
// ============================================================================

/// Fixed Object ID of `wl_display` per the Wayland Wire Protocol specification.
pub const WL_DISPLAY_OBJECT_ID: u32 = 1;

/// Wayland shared-memory pixel format `ARGB8888` (`0`).
pub const WL_SHM_FORMAT_ARGB8888: u32 = 0;
/// Wayland shared-memory pixel format `XRGB8888` (`1`).
pub const WL_SHM_FORMAT_XRGB8888: u32 = 1;

/// `xdg_toplevel` state constant indicating the window is active/focused.
pub const XDG_TOPLEVEL_STATE_ACTIVATED: u32 = 4;

const MAX_SHM_POOL_BYTES: usize = 16 * 1024 * 1024;
const MAX_WIRE_STRING_BYTES: usize = 1024;

/// Errors returned by the binary Wayland wire-protocol encoder, decoder, and compositor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaylandWireError {
    TruncatedHeader,
    InvalidFrameSize,
    UnalignedFrameSize,
    TruncatedPayload,
    InvalidString,
    UnknownObject,
    DuplicateObjectId,
    InvalidObjectId,
    InterfaceMismatch,
    UnsupportedGlobal,
    UnsupportedVersion,
    UnsupportedOpcode,
    MissingAncillaryFd,
    InvalidMemfd,
    InvalidPoolSize,
    InvalidBufferBounds,
    UnsupportedPixelFormat,
    InvalidConfigureSerial,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WlInterfaceKind {
    Display,
    Registry,
    Callback,
    Compositor,
    Region,
    Shm,
    ShmPool,
    Buffer,
    Surface,
    XdgWmBase,
    XdgSurface,
    XdgToplevel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DamageRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug, Default)]
struct SurfaceDoubleBufferState {
    buffer_id: Option<u32>,
    attach_x: i32,
    attach_y: i32,
    damage: Vec<DamageRect>,
    damage_buffer: Vec<DamageRect>,
    frame_callbacks: Vec<u32>,
    buffer_scale: i32,
}

#[derive(Clone, Debug)]
struct WlSurfaceData {
    pending: SurfaceDoubleBufferState,
    committed: SurfaceDoubleBufferState,
    win_x: usize,
    win_y: usize,
    commit_count: u64,
    xdg_surface_id: Option<u32>,
}

#[derive(Clone, Debug)]
struct WlShmPoolData {
    memfd: i32,
    size: usize,
}

#[derive(Clone, Copy, Debug)]
struct WlBufferData {
    memfd: i32,
    offset: usize,
    width: usize,
    height: usize,
    stride: usize,
    format: u32,
}

#[derive(Clone, Debug)]
struct XdgSurfaceData {
    surface_id: u32,
    toplevel_id: Option<u32>,
    last_configure_serial: u32,
    acked_configure_serial: u32,
}

#[derive(Clone, Debug)]
struct XdgToplevelData {
    xdg_surface_id: u32,
    surface_id: u32,
    title: String,
    app_id: String,
}

#[derive(Clone, Debug)]
enum WlObject {
    Display,
    Registry,
    Callback,
    Compositor { version: u32 },
    Region,
    Shm { version: u32 },
    ShmPool(WlShmPoolData),
    Buffer(WlBufferData),
    Surface(WlSurfaceData),
    XdgWmBase { version: u32, last_pong: u32 },
    XdgSurface(XdgSurfaceData),
    XdgToplevel(XdgToplevelData),
}

impl WlObject {
    fn kind(&self) -> WlInterfaceKind {
        match self {
            Self::Display => WlInterfaceKind::Display,
            Self::Registry => WlInterfaceKind::Registry,
            Self::Callback => WlInterfaceKind::Callback,
            Self::Compositor { .. } => WlInterfaceKind::Compositor,
            Self::Region => WlInterfaceKind::Region,
            Self::Shm { .. } => WlInterfaceKind::Shm,
            Self::ShmPool(_) => WlInterfaceKind::ShmPool,
            Self::Buffer(_) => WlInterfaceKind::Buffer,
            Self::Surface(_) => WlInterfaceKind::Surface,
            Self::XdgWmBase { .. } => WlInterfaceKind::XdgWmBase,
            Self::XdgSurface(_) => WlInterfaceKind::XdgSurface,
            Self::XdgToplevel(_) => WlInterfaceKind::XdgToplevel,
        }
    }
}

/// Decoded binary server-to-client Wayland wire event used to verify exact wire emissions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodedWaylandEvent {
    DisplayError {
        object_id: u32,
        code: u32,
        message: String,
    },
    DisplayDeleteId {
        deleted_id: u32,
    },
    RegistryGlobal {
        registry_id: u32,
        name: u32,
        interface: String,
        version: u32,
    },
    CallbackDone {
        callback_id: u32,
        callback_data: u32,
    },
    ShmFormat {
        shm_id: u32,
        format: u32,
    },
    BufferRelease {
        buffer_id: u32,
    },
    XdgWmBasePing {
        wm_base_id: u32,
        serial: u32,
    },
    XdgToplevelConfigure {
        toplevel_id: u32,
        width: i32,
        height: i32,
        states: Vec<u32>,
    },
    XdgSurfaceConfigure {
        xdg_surface_id: u32,
        serial: u32,
    },
}

fn push_wire_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_wire_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn push_wire_string(out: &mut Vec<u8>, s: &str) {
    let len_with_nul = s.len() + 1;
    push_wire_u32(out, len_with_nul as u32);
    out.extend_from_slice(s.as_bytes());
    out.push(0);
    let pad = (4 - (len_with_nul & 3)) & 3;
    for _ in 0..pad {
        out.push(0);
    }
}

fn push_wire_u32_array(out: &mut Vec<u8>, items: &[u32]) {
    let byte_len = items.len() * 4;
    push_wire_u32(out, byte_len as u32);
    for &item in items {
        push_wire_u32(out, item);
    }
}

fn emit_wire_message(out: &mut Vec<u8>, object_id: u32, opcode: u16, payload: &[u8]) {
    let total_size = (8 + payload.len()) as u32;
    let size_opcode = (total_size << 16) | (opcode as u32);
    push_wire_u32(out, object_id);
    push_wire_u32(out, size_opcode);
    out.extend_from_slice(payload);
}

fn parse_wire_string(payload: &[u8], cursor: &mut usize) -> Result<String, WaylandWireError> {
    let raw_len = get_u32(payload, *cursor).ok_or(WaylandWireError::TruncatedPayload)? as usize;
    *cursor += 4;
    if raw_len == 0 {
        return Ok(String::new());
    }
    if raw_len > MAX_WIRE_STRING_BYTES {
        return Err(WaylandWireError::InvalidString);
    }
    let padded = (raw_len + 3) & !3;
    let end = cursor
        .checked_add(padded)
        .ok_or(WaylandWireError::TruncatedPayload)?;
    let bytes = payload
        .get(*cursor..end)
        .ok_or(WaylandWireError::TruncatedPayload)?;
    if bytes[raw_len - 1] != 0 {
        return Err(WaylandWireError::InvalidString);
    }
    let text = core::str::from_utf8(&bytes[..raw_len - 1])
        .map_err(|_| WaylandWireError::InvalidString)?;
    *cursor = end;
    Ok(String::from(text))
}

fn parse_wire_u32_array(payload: &[u8], cursor: &mut usize) -> Result<Vec<u32>, WaylandWireError> {
    let byte_len = get_u32(payload, *cursor).ok_or(WaylandWireError::TruncatedPayload)? as usize;
    *cursor += 4;
    if byte_len > MAX_WIRE_STRING_BYTES || (byte_len & 3) != 0 {
        return Err(WaylandWireError::InvalidFrameSize);
    }
    let padded = (byte_len + 3) & !3;
    let end = cursor
        .checked_add(padded)
        .ok_or(WaylandWireError::TruncatedPayload)?;
    if end > payload.len() {
        return Err(WaylandWireError::TruncatedPayload);
    }
    let mut vals = Vec::with_capacity(byte_len / 4);
    for i in 0..(byte_len / 4) {
        let v = get_u32(payload, *cursor + i * 4).ok_or(WaylandWireError::TruncatedPayload)?;
        vals.push(v);
    }
    *cursor = end;
    Ok(vals)
}

/// Binary client-to-compositor Wayland wire frame encoder with `SCM_RIGHTS` FD staging.
#[derive(Clone, Debug, Default)]
pub struct WaylandWireEncoder {
    bytes: Vec<u8>,
    scm_rights_fds: Vec<i32>,
}

impl WaylandWireEncoder {
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            scm_rights_fds: Vec::new(),
        }
    }

    pub fn take(&mut self) -> (Vec<u8>, Vec<i32>) {
        let b = core::mem::take(&mut self.bytes);
        let f = core::mem::take(&mut self.scm_rights_fds);
        (b, f)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn fds(&self) -> &[i32] {
        &self.scm_rights_fds
    }

    /// `wl_display::sync(new_id callback)` (opcode 0 on object 1).
    pub fn wl_display_sync(&mut self, callback_id: u32) {
        let mut p = Vec::with_capacity(4);
        push_wire_u32(&mut p, callback_id);
        emit_wire_message(&mut self.bytes, WL_DISPLAY_OBJECT_ID, 0, &p);
    }

    /// `wl_display::get_registry(new_id registry)` (opcode 1 on object 1).
    pub fn wl_display_get_registry(&mut self, registry_id: u32) {
        let mut p = Vec::with_capacity(4);
        push_wire_u32(&mut p, registry_id);
        emit_wire_message(&mut self.bytes, WL_DISPLAY_OBJECT_ID, 1, &p);
    }

    /// `wl_registry::bind(uint name, string interface, uint version, new_id id)` (opcode 0).
    pub fn wl_registry_bind(
        &mut self,
        registry_id: u32,
        global_name: u32,
        interface: &str,
        version: u32,
        new_id: u32,
    ) {
        let mut p = Vec::with_capacity(32);
        push_wire_u32(&mut p, global_name);
        push_wire_string(&mut p, interface);
        push_wire_u32(&mut p, version);
        push_wire_u32(&mut p, new_id);
        emit_wire_message(&mut self.bytes, registry_id, 0, &p);
    }

    /// `wl_compositor::create_surface(new_id id)` (opcode 0).
    pub fn wl_compositor_create_surface(&mut self, compositor_id: u32, surface_id: u32) {
        let mut p = Vec::with_capacity(4);
        push_wire_u32(&mut p, surface_id);
        emit_wire_message(&mut self.bytes, compositor_id, 0, &p);
    }

    /// `wl_shm::create_pool(new_id id, fd fd [SCM_RIGHTS], int size)` (opcode 0).
    pub fn wl_shm_create_pool(&mut self, shm_id: u32, pool_id: u32, memfd: i32, size: i32) {
        let mut p = Vec::with_capacity(8);
        push_wire_u32(&mut p, pool_id);
        push_wire_i32(&mut p, size);
        self.scm_rights_fds.push(memfd);
        emit_wire_message(&mut self.bytes, shm_id, 0, &p);
    }

    /// `wl_shm_pool::create_buffer(new_id id, int offset, int width, int height, int stride, uint format)` (opcode 0).
    #[allow(clippy::too_many_arguments)]
    pub fn wl_shm_pool_create_buffer(
        &mut self,
        pool_id: u32,
        buffer_id: u32,
        offset: i32,
        width: i32,
        height: i32,
        stride: i32,
        format: u32,
    ) {
        let mut p = Vec::with_capacity(24);
        push_wire_u32(&mut p, buffer_id);
        push_wire_i32(&mut p, offset);
        push_wire_i32(&mut p, width);
        push_wire_i32(&mut p, height);
        push_wire_i32(&mut p, stride);
        push_wire_u32(&mut p, format);
        emit_wire_message(&mut self.bytes, pool_id, 0, &p);
    }

    /// `wl_surface::attach(object buffer, int x, int y)` (opcode 1).
    pub fn wl_surface_attach(&mut self, surface_id: u32, buffer_id: u32, x: i32, y: i32) {
        let mut p = Vec::with_capacity(12);
        push_wire_u32(&mut p, buffer_id);
        push_wire_i32(&mut p, x);
        push_wire_i32(&mut p, y);
        emit_wire_message(&mut self.bytes, surface_id, 1, &p);
    }

    /// `wl_surface::damage(int x, int y, int width, int height)` (opcode 2).
    pub fn wl_surface_damage(&mut self, surface_id: u32, x: i32, y: i32, width: i32, height: i32) {
        let mut p = Vec::with_capacity(16);
        push_wire_i32(&mut p, x);
        push_wire_i32(&mut p, y);
        push_wire_i32(&mut p, width);
        push_wire_i32(&mut p, height);
        emit_wire_message(&mut self.bytes, surface_id, 2, &p);
    }

    /// `wl_surface::frame(new_id callback)` (opcode 3).
    pub fn wl_surface_frame(&mut self, surface_id: u32, callback_id: u32) {
        let mut p = Vec::with_capacity(4);
        push_wire_u32(&mut p, callback_id);
        emit_wire_message(&mut self.bytes, surface_id, 3, &p);
    }

    /// `wl_surface::commit()` (opcode 6).
    pub fn wl_surface_commit(&mut self, surface_id: u32) {
        emit_wire_message(&mut self.bytes, surface_id, 6, &[]);
    }

    /// `wl_surface::damage_buffer(int x, int y, int width, int height)` (opcode 9).
    pub fn wl_surface_damage_buffer(
        &mut self,
        surface_id: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) {
        let mut p = Vec::with_capacity(16);
        push_wire_i32(&mut p, x);
        push_wire_i32(&mut p, y);
        push_wire_i32(&mut p, width);
        push_wire_i32(&mut p, height);
        emit_wire_message(&mut self.bytes, surface_id, 9, &p);
    }

    /// `xdg_wm_base::get_xdg_surface(new_id id, object surface)` (opcode 2).
    pub fn xdg_wm_base_get_xdg_surface(
        &mut self,
        wm_base_id: u32,
        xdg_surface_id: u32,
        surface_id: u32,
    ) {
        let mut p = Vec::with_capacity(8);
        push_wire_u32(&mut p, xdg_surface_id);
        push_wire_u32(&mut p, surface_id);
        emit_wire_message(&mut self.bytes, wm_base_id, 2, &p);
    }

    /// `xdg_wm_base::pong(uint serial)` (opcode 3).
    pub fn xdg_wm_base_pong(&mut self, wm_base_id: u32, serial: u32) {
        let mut p = Vec::with_capacity(4);
        push_wire_u32(&mut p, serial);
        emit_wire_message(&mut self.bytes, wm_base_id, 3, &p);
    }

    /// `xdg_surface::get_toplevel(new_id id)` (opcode 1).
    pub fn xdg_surface_get_toplevel(&mut self, xdg_surface_id: u32, toplevel_id: u32) {
        let mut p = Vec::with_capacity(4);
        push_wire_u32(&mut p, toplevel_id);
        emit_wire_message(&mut self.bytes, xdg_surface_id, 1, &p);
    }

    /// `xdg_surface::ack_configure(uint serial)` (opcode 4).
    pub fn xdg_surface_ack_configure(&mut self, xdg_surface_id: u32, serial: u32) {
        let mut p = Vec::with_capacity(4);
        push_wire_u32(&mut p, serial);
        emit_wire_message(&mut self.bytes, xdg_surface_id, 4, &p);
    }

    /// `xdg_toplevel::set_title(string title)` (opcode 2).
    pub fn xdg_toplevel_set_title(&mut self, toplevel_id: u32, title: &str) {
        let mut p = Vec::with_capacity(16 + title.len());
        push_wire_string(&mut p, title);
        emit_wire_message(&mut self.bytes, toplevel_id, 2, &p);
    }

    /// `xdg_toplevel::set_app_id(string app_id)` (opcode 3).
    pub fn xdg_toplevel_set_app_id(&mut self, toplevel_id: u32, app_id: &str) {
        let mut p = Vec::with_capacity(16 + app_id.len());
        push_wire_string(&mut p, app_id);
        emit_wire_message(&mut self.bytes, toplevel_id, 3, &p);
    }
}

struct MemfdBacking {
    _name: String,
    bytes: Vec<u8>,
}

/// Binary Wayland Wire-Protocol Compositor supporting `wl_display`, `wl_registry`,
/// `wl_compositor` (v5), `wl_shm` (v1) + `SCM_RIGHTS` `memfd` backing pool, and
/// `xdg_wm_base` (v3) double-buffered surface compositing.
pub struct WaylandWireCompositor {
    objects: BTreeMap<u32, WlObject>,
    object_history: BTreeMap<u32, WlInterfaceKind>,
    memfds: BTreeMap<i32, MemfdBacking>,
    next_memfd: i32,
    next_serial: u32,
    frame_clock_ms: u32,
    fb_width: usize,
    fb_height: usize,
    bg_argb: u32,
    fb_pixels: Vec<u32>,
}

impl WaylandWireCompositor {
    /// Creates a new binary Wayland wire-protocol compositor with an `fb_width x fb_height`
    /// `ARGB8888` output framebuffer filled with `bg_argb`.
    pub fn new(fb_width: usize, fb_height: usize, bg_argb: u32) -> Self {
        let w = fb_width.max(1);
        let h = fb_height.max(1);
        let mut objects = BTreeMap::new();
        let mut object_history = BTreeMap::new();
        objects.insert(WL_DISPLAY_OBJECT_ID, WlObject::Display);
        object_history.insert(WL_DISPLAY_OBJECT_ID, WlInterfaceKind::Display);
        Self {
            objects,
            object_history,
            memfds: BTreeMap::new(),
            next_memfd: 100,
            next_serial: 1,
            frame_clock_ms: 16,
            fb_width: w,
            fb_height: h,
            bg_argb,
            fb_pixels: vec![bg_argb; w * h],
        }
    }

    /// Allocates a shared-memory `memfd` buffer in the ancillary `SCM_RIGHTS` backing pool.
    pub fn create_shm_memfd(&mut self, name: &str, byte_len: usize) -> Result<i32, WaylandWireError> {
        if byte_len == 0 || byte_len > MAX_SHM_POOL_BYTES {
            return Err(WaylandWireError::InvalidPoolSize);
        }
        let fd = self.next_memfd;
        self.next_memfd += 1;
        self.memfds.insert(
            fd,
            MemfdBacking {
                _name: String::from(name),
                bytes: vec![0u8; byte_len],
            },
        );
        Ok(fd)
    }

    /// Writes raw bytes into a shared-memory `memfd` backing buffer at `offset`.
    pub fn write_shm_memfd(
        &mut self,
        fd: i32,
        offset: usize,
        data: &[u8],
    ) -> Result<(), WaylandWireError> {
        let backing = self
            .memfds
            .get_mut(&fd)
            .ok_or(WaylandWireError::InvalidMemfd)?;
        let end = offset
            .checked_add(data.len())
            .ok_or(WaylandWireError::InvalidBufferBounds)?;
        if end > backing.bytes.len() {
            return Err(WaylandWireError::InvalidBufferBounds);
        }
        backing.bytes[offset..end].copy_from_slice(data);
        Ok(())
    }

    /// Writes a 32-bit little-endian `ARGB8888`/`XRGB8888` pixel into a `memfd` backing buffer.
    pub fn write_shm_pixel_u32(
        &mut self,
        fd: i32,
        byte_offset: usize,
        pixel: u32,
    ) -> Result<(), WaylandWireError> {
        self.write_shm_memfd(fd, byte_offset, &pixel.to_le_bytes())
    }

    /// Returns the compositor's output framebuffer dimensions `(width, height)`.
    pub fn framebuffer_size(&self) -> (usize, usize) {
        (self.fb_width, self.fb_height)
    }

    /// Returns the composited `ARGB8888` pixel at `(x, y)` on the output framebuffer.
    pub fn framebuffer_pixel(&self, x: usize, y: usize) -> Option<u32> {
        if x >= self.fb_width || y >= self.fb_height {
            return None;
        }
        self.fb_pixels.get(y * self.fb_width + x).copied()
    }

    /// Returns the full output framebuffer slice.
    pub fn framebuffer(&self) -> &[u32] {
        &self.fb_pixels
    }

    /// Returns the committed title of an `xdg_toplevel` object.
    pub fn toplevel_title(&self, toplevel_id: u32) -> Option<&str> {
        match self.objects.get(&toplevel_id)? {
            WlObject::XdgToplevel(t) => Some(t.title.as_str()),
            _ => None,
        }
    }

    /// Returns the committed `app_id` of an `xdg_toplevel` object.
    pub fn toplevel_app_id(&self, toplevel_id: u32) -> Option<&str> {
        match self.objects.get(&toplevel_id)? {
            WlObject::XdgToplevel(t) => Some(t.app_id.as_str()),
            _ => None,
        }
    }

    fn alloc_serial(&mut self) -> u32 {
        let s = self.next_serial;
        self.next_serial = self.next_serial.wrapping_add(1).max(1);
        s
    }

    fn register_new_object(
        &mut self,
        new_id: u32,
        obj: WlObject,
    ) -> Result<(), WaylandWireError> {
        if new_id == 0 {
            return Err(WaylandWireError::InvalidObjectId);
        }
        if self.objects.contains_key(&new_id) {
            return Err(WaylandWireError::DuplicateObjectId);
        }
        self.object_history.insert(new_id, obj.kind());
        self.objects.insert(new_id, obj);
        Ok(())
    }

    fn destroy_object(&mut self, id: u32, events_out: &mut Vec<u8>) {
        if id != WL_DISPLAY_OBJECT_ID && self.objects.remove(&id).is_some() {
            let mut p = Vec::with_capacity(4);
            push_wire_u32(&mut p, id);
            emit_wire_message(events_out, WL_DISPLAY_OBJECT_ID, 1, &p);
        }
    }

    /// Processes a stream of binary little-endian 32-bit-aligned Wayland client messages
    /// along with `SCM_RIGHTS` ancillary `memfd` descriptors, returning the binary wire
    /// event stream emitted by the compositor.
    pub fn process_client_stream(
        &mut self,
        wire: &[u8],
        scm_rights_fds: &[i32],
    ) -> Result<Vec<u8>, WaylandWireError> {
        let mut cursor = 0usize;
        let mut fd_cursor = 0usize;
        let mut out_events = Vec::new();

        while cursor < wire.len() {
            if wire.len() - cursor < 8 {
                return Err(WaylandWireError::TruncatedHeader);
            }
            let object_id = get_u32(wire, cursor).ok_or(WaylandWireError::TruncatedHeader)?;
            let size_opcode = get_u32(wire, cursor + 4).ok_or(WaylandWireError::TruncatedHeader)?;
            let msg_size = ((size_opcode >> 16) & 0xFFFF) as usize;
            let opcode = (size_opcode & 0xFFFF) as u16;

            if msg_size < 8 {
                return Err(WaylandWireError::InvalidFrameSize);
            }
            if (msg_size & 3) != 0 {
                return Err(WaylandWireError::UnalignedFrameSize);
            }
            let msg_end = cursor
                .checked_add(msg_size)
                .ok_or(WaylandWireError::TruncatedPayload)?;
            if msg_end > wire.len() {
                return Err(WaylandWireError::TruncatedPayload);
            }

            let payload = &wire[cursor + 8..msg_end];
            self.dispatch_message(
                object_id,
                opcode,
                payload,
                scm_rights_fds,
                &mut fd_cursor,
                &mut out_events,
            )?;
            cursor = msg_end;
        }

        Ok(out_events)
    }

    fn dispatch_message(
        &mut self,
        object_id: u32,
        opcode: u16,
        payload: &[u8],
        fds: &[i32],
        fd_cursor: &mut usize,
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        let kind = self
            .objects
            .get(&object_id)
            .ok_or(WaylandWireError::UnknownObject)?
            .kind();

        match kind {
            WlInterfaceKind::Display => self.handle_display(opcode, payload, out_events),
            WlInterfaceKind::Registry => self.handle_registry(opcode, payload, out_events),
            WlInterfaceKind::Compositor => self.handle_compositor(opcode, payload),
            WlInterfaceKind::Shm => self.handle_shm(opcode, payload, fds, fd_cursor),
            WlInterfaceKind::ShmPool => {
                self.handle_shm_pool(object_id, opcode, payload, out_events)
            }
            WlInterfaceKind::Buffer => self.handle_buffer(object_id, opcode, out_events),
            WlInterfaceKind::Surface => {
                self.handle_surface(object_id, opcode, payload, out_events)
            }
            WlInterfaceKind::XdgWmBase => self.handle_xdg_wm_base(object_id, opcode, payload),
            WlInterfaceKind::XdgSurface => {
                self.handle_xdg_surface(object_id, opcode, payload, out_events)
            }
            WlInterfaceKind::XdgToplevel => {
                self.handle_xdg_toplevel(object_id, opcode, payload, out_events)
            }
            WlInterfaceKind::Region => {
                if opcode == 0 {
                    self.destroy_object(object_id, out_events);
                    Ok(())
                } else {
                    Ok(())
                }
            }
            WlInterfaceKind::Callback => Err(WaylandWireError::UnsupportedOpcode),
        }
    }

    fn handle_display(
        &mut self,
        opcode: u16,
        payload: &[u8],
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        match opcode {
            // wl_display::sync(new_id callback)
            0 => {
                let cb_id = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                self.register_new_object(cb_id, WlObject::Callback)?;
                let serial = self.alloc_serial();
                let mut p = Vec::with_capacity(4);
                push_wire_u32(&mut p, serial);
                emit_wire_message(out_events, cb_id, 0, &p);
                self.destroy_object(cb_id, out_events);
                Ok(())
            }
            // wl_display::get_registry(new_id registry)
            1 => {
                let reg_id = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                self.register_new_object(reg_id, WlObject::Registry)?;
                let globals: [(u32, &str, u32); 3] = [
                    (1, "wl_compositor", 5),
                    (2, "wl_shm", 1),
                    (3, "xdg_wm_base", 3),
                ];
                for (name, iface, ver) in globals {
                    let mut p = Vec::with_capacity(32);
                    push_wire_u32(&mut p, name);
                    push_wire_string(&mut p, iface);
                    push_wire_u32(&mut p, ver);
                    emit_wire_message(out_events, reg_id, 0, &p);
                }
                Ok(())
            }
            _ => Err(WaylandWireError::UnsupportedOpcode),
        }
    }

    fn handle_registry(
        &mut self,
        opcode: u16,
        payload: &[u8],
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        if opcode != 0 {
            return Err(WaylandWireError::UnsupportedOpcode);
        }
        let mut c = 0usize;
        let name = get_u32(payload, c).ok_or(WaylandWireError::TruncatedPayload)?;
        c += 4;
        let iface = parse_wire_string(payload, &mut c)?;
        let version = get_u32(payload, c).ok_or(WaylandWireError::TruncatedPayload)?;
        c += 4;
        let new_id = get_u32(payload, c).ok_or(WaylandWireError::TruncatedPayload)?;
        if version == 0 {
            return Err(WaylandWireError::UnsupportedVersion);
        }

        match (name, iface.as_str()) {
            (1, "wl_compositor") => {
                if version > 5 {
                    return Err(WaylandWireError::UnsupportedVersion);
                }
                self.register_new_object(new_id, WlObject::Compositor { version })?;
            }
            (2, "wl_shm") => {
                if version > 1 {
                    return Err(WaylandWireError::UnsupportedVersion);
                }
                self.register_new_object(new_id, WlObject::Shm { version })?;
                for fmt in [WL_SHM_FORMAT_ARGB8888, WL_SHM_FORMAT_XRGB8888] {
                    let mut p = Vec::with_capacity(4);
                    push_wire_u32(&mut p, fmt);
                    emit_wire_message(out_events, new_id, 0, &p);
                }
            }
            (3, "xdg_wm_base") => {
                if version > 3 {
                    return Err(WaylandWireError::UnsupportedVersion);
                }
                self.register_new_object(
                    new_id,
                    WlObject::XdgWmBase {
                        version,
                        last_pong: 0,
                    },
                )?;
            }
            _ => return Err(WaylandWireError::UnsupportedGlobal),
        }
        Ok(())
    }

    fn handle_compositor(&mut self, opcode: u16, payload: &[u8]) -> Result<(), WaylandWireError> {
        let new_id = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
        match opcode {
            // create_surface(new_id)
            0 => {
                let mut pend = SurfaceDoubleBufferState::default();
                pend.buffer_scale = 1;
                let mut comm = SurfaceDoubleBufferState::default();
                comm.buffer_scale = 1;
                self.register_new_object(
                    new_id,
                    WlObject::Surface(WlSurfaceData {
                        pending: pend,
                        committed: comm,
                        win_x: 16.min(self.fb_width.saturating_sub(1)),
                        win_y: 12.min(self.fb_height.saturating_sub(1)),
                        commit_count: 0,
                        xdg_surface_id: None,
                    }),
                )
            }
            // create_region(new_id)
            1 => self.register_new_object(new_id, WlObject::Region),
            _ => Err(WaylandWireError::UnsupportedOpcode),
        }
    }

    fn handle_shm(
        &mut self,
        opcode: u16,
        payload: &[u8],
        fds: &[i32],
        fd_cursor: &mut usize,
    ) -> Result<(), WaylandWireError> {
        if opcode != 0 {
            return Err(WaylandWireError::UnsupportedOpcode);
        }
        let pool_id = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
        let size_i32 = get_i32(payload, 4).ok_or(WaylandWireError::TruncatedPayload)?;
        if size_i32 <= 0 {
            return Err(WaylandWireError::InvalidPoolSize);
        }
        let size = size_i32 as usize;
        if size > MAX_SHM_POOL_BYTES {
            return Err(WaylandWireError::InvalidPoolSize);
        }
        let &memfd = fds
            .get(*fd_cursor)
            .ok_or(WaylandWireError::MissingAncillaryFd)?;
        *fd_cursor += 1;

        let backing = self.memfds.get(&memfd).ok_or(WaylandWireError::InvalidMemfd)?;
        if size > backing.bytes.len() {
            return Err(WaylandWireError::InvalidPoolSize);
        }

        self.register_new_object(pool_id, WlObject::ShmPool(WlShmPoolData { memfd, size }))
    }

    fn handle_shm_pool(
        &mut self,
        pool_id: u32,
        opcode: u16,
        payload: &[u8],
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        match opcode {
            // create_buffer(new_id, offset, width, height, stride, format)
            0 => {
                let buf_id = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                let offset = get_i32(payload, 4).ok_or(WaylandWireError::TruncatedPayload)?;
                let width = get_i32(payload, 8).ok_or(WaylandWireError::TruncatedPayload)?;
                let height = get_i32(payload, 12).ok_or(WaylandWireError::TruncatedPayload)?;
                let stride = get_i32(payload, 16).ok_or(WaylandWireError::TruncatedPayload)?;
                let format = get_u32(payload, 20).ok_or(WaylandWireError::TruncatedPayload)?;

                if offset < 0 || width <= 0 || height <= 0 || stride <= 0 {
                    return Err(WaylandWireError::InvalidBufferBounds);
                }
                if format != WL_SHM_FORMAT_ARGB8888 && format != WL_SHM_FORMAT_XRGB8888 {
                    return Err(WaylandWireError::UnsupportedPixelFormat);
                }

                let (memfd, pool_size) = match self.objects.get(&pool_id) {
                    Some(WlObject::ShmPool(p)) => (p.memfd, p.size),
                    _ => return Err(WaylandWireError::InterfaceMismatch),
                };

                let w = width as usize;
                let h = height as usize;
                let st = stride as usize;
                let off = offset as usize;

                let row_bytes = w
                    .checked_mul(4)
                    .ok_or(WaylandWireError::InvalidBufferBounds)?;
                if st < row_bytes {
                    return Err(WaylandWireError::InvalidBufferBounds);
                }
                let prev_rows = (h - 1)
                    .checked_mul(st)
                    .ok_or(WaylandWireError::InvalidBufferBounds)?;
                let needed = prev_rows
                    .checked_add(row_bytes)
                    .ok_or(WaylandWireError::InvalidBufferBounds)?;
                let total_end = off
                    .checked_add(needed)
                    .ok_or(WaylandWireError::InvalidBufferBounds)?;
                let backing = self.memfds.get(&memfd).ok_or(WaylandWireError::InvalidMemfd)?;
                if total_end > pool_size || total_end > backing.bytes.len() {
                    return Err(WaylandWireError::InvalidBufferBounds);
                }

                self.register_new_object(
                    buf_id,
                    WlObject::Buffer(WlBufferData {
                        memfd,
                        offset: off,
                        width: w,
                        height: h,
                        stride: st,
                        format,
                    }),
                )
            }
            // destroy()
            1 => {
                self.destroy_object(pool_id, out_events);
                Ok(())
            }
            // resize(int size)
            2 => {
                let new_size_i32 =
                    get_i32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                if new_size_i32 <= 0 {
                    return Err(WaylandWireError::InvalidPoolSize);
                }
                let new_size = new_size_i32 as usize;
                let memfd = match self.objects.get(&pool_id) {
                    Some(WlObject::ShmPool(p)) => {
                        if new_size < p.size {
                            return Err(WaylandWireError::InvalidPoolSize);
                        }
                        p.memfd
                    }
                    _ => return Err(WaylandWireError::InterfaceMismatch),
                };
                let backing = self.memfds.get(&memfd).ok_or(WaylandWireError::InvalidMemfd)?;
                if new_size > backing.bytes.len() {
                    return Err(WaylandWireError::InvalidPoolSize);
                }
                if let Some(WlObject::ShmPool(p)) = self.objects.get_mut(&pool_id) {
                    p.size = new_size;
                }
                Ok(())
            }
            _ => Err(WaylandWireError::UnsupportedOpcode),
        }
    }

    fn handle_buffer(
        &mut self,
        buffer_id: u32,
        opcode: u16,
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        if opcode != 0 {
            return Err(WaylandWireError::UnsupportedOpcode);
        }
        self.destroy_object(buffer_id, out_events);
        Ok(())
    }

    fn handle_surface(
        &mut self,
        surface_id: u32,
        opcode: u16,
        payload: &[u8],
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        match opcode {
            // destroy
            0 => {
                self.destroy_object(surface_id, out_events);
                Ok(())
            }
            // attach(buffer, x, y)
            1 => {
                let buf_id = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                let x = get_i32(payload, 4).ok_or(WaylandWireError::TruncatedPayload)?;
                let y = get_i32(payload, 8).ok_or(WaylandWireError::TruncatedPayload)?;
                if buf_id != 0 {
                    match self.objects.get(&buf_id) {
                        Some(WlObject::Buffer(_)) => {}
                        _ => return Err(WaylandWireError::InterfaceMismatch),
                    }
                }
                let Some(WlObject::Surface(surf)) = self.objects.get_mut(&surface_id) else {
                    return Err(WaylandWireError::InterfaceMismatch);
                };
                surf.pending.buffer_id = if buf_id == 0 { None } else { Some(buf_id) };
                surf.pending.attach_x = x;
                surf.pending.attach_y = y;
                Ok(())
            }
            // damage(x, y, width, height)
            2 => {
                let x = get_i32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                let y = get_i32(payload, 4).ok_or(WaylandWireError::TruncatedPayload)?;
                let w = get_i32(payload, 8).ok_or(WaylandWireError::TruncatedPayload)?;
                let h = get_i32(payload, 12).ok_or(WaylandWireError::TruncatedPayload)?;
                let Some(WlObject::Surface(surf)) = self.objects.get_mut(&surface_id) else {
                    return Err(WaylandWireError::InterfaceMismatch);
                };
                surf.pending.damage.push(DamageRect {
                    x,
                    y,
                    width: w,
                    height: h,
                });
                Ok(())
            }
            // frame(new_id callback)
            3 => {
                let cb_id = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                self.register_new_object(cb_id, WlObject::Callback)?;
                let Some(WlObject::Surface(surf)) = self.objects.get_mut(&surface_id) else {
                    return Err(WaylandWireError::InterfaceMismatch);
                };
                surf.pending.frame_callbacks.push(cb_id);
                Ok(())
            }
            // set_opaque_region | set_input_region | set_buffer_transform
            4 | 5 | 7 => Ok(()),
            // set_buffer_scale(scale)
            8 => {
                let scale = get_i32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                let Some(WlObject::Surface(surf)) = self.objects.get_mut(&surface_id) else {
                    return Err(WaylandWireError::InterfaceMismatch);
                };
                surf.pending.buffer_scale = scale.max(1);
                Ok(())
            }
            // damage_buffer(x, y, width, height)
            9 => {
                let x = get_i32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                let y = get_i32(payload, 4).ok_or(WaylandWireError::TruncatedPayload)?;
                let w = get_i32(payload, 8).ok_or(WaylandWireError::TruncatedPayload)?;
                let h = get_i32(payload, 12).ok_or(WaylandWireError::TruncatedPayload)?;
                let Some(WlObject::Surface(surf)) = self.objects.get_mut(&surface_id) else {
                    return Err(WaylandWireError::InterfaceMismatch);
                };
                surf.pending.damage_buffer.push(DamageRect {
                    x,
                    y,
                    width: w,
                    height: h,
                });
                Ok(())
            }
            // offset(x, y)
            10 => Ok(()),
            // commit()
            6 => self.commit_surface(surface_id, out_events),
            _ => Err(WaylandWireError::UnsupportedOpcode),
        }
    }

    fn commit_surface(
        &mut self,
        surface_id: u32,
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        let (committed_buf, frame_cbs, win_x, win_y, xdg_surf_opt) = {
            let Some(WlObject::Surface(surf)) = self.objects.get_mut(&surface_id) else {
                return Err(WaylandWireError::InterfaceMismatch);
            };
            surf.committed.buffer_id = surf.pending.buffer_id;
            surf.committed.attach_x = surf.pending.attach_x;
            surf.committed.attach_y = surf.pending.attach_y;
            surf.committed.buffer_scale = surf.pending.buffer_scale;
            surf.committed.damage = core::mem::take(&mut surf.pending.damage);
            surf.committed.damage_buffer = core::mem::take(&mut surf.pending.damage_buffer);
            let cbs = core::mem::take(&mut surf.pending.frame_callbacks);
            surf.commit_count += 1;
            (
                surf.committed.buffer_id,
                cbs,
                surf.win_x,
                surf.win_y,
                surf.xdg_surface_id,
            )
        };

        // If this is an unconfigured initial xdg_surface commit, emit configure events
        if let Some(xdg_surf_id) = xdg_surf_opt {
            let need_cfg = match self.objects.get(&xdg_surf_id) {
                Some(WlObject::XdgSurface(xs)) => xs.last_configure_serial == 0,
                _ => false,
            };
            if need_cfg {
                self.emit_xdg_configure(xdg_surf_id, out_events)?;
            }
        }

        // Composite committed shared-memory buffer onto compositor output framebuffer
        if let Some(buf_id) = committed_buf {
            let buf_desc = match self.objects.get(&buf_id) {
                Some(WlObject::Buffer(b)) => *b,
                _ => return Err(WaylandWireError::InterfaceMismatch),
            };
            let backing = self
                .memfds
                .get(&buf_desc.memfd)
                .ok_or(WaylandWireError::InvalidMemfd)?;

            for row in 0..buf_desc.height {
                let dst_y = win_y + row;
                if dst_y >= self.fb_height {
                    break;
                }
                let row_start = buf_desc.offset + row * buf_desc.stride;
                for col in 0..buf_desc.width {
                    let dst_x = win_x + col;
                    if dst_x >= self.fb_width {
                        break;
                    }
                    let px_off = row_start + col * 4;
                    let Some(raw_px) = get_u32(&backing.bytes, px_off) else {
                        break;
                    };
                    let fb_idx = dst_y * self.fb_width + dst_x;
                    self.fb_pixels[fb_idx] = blend_wayland_pixel(
                        self.fb_pixels[fb_idx],
                        raw_px,
                        buf_desc.format,
                    );
                }
            }

            // Emit wl_buffer::release() (event opcode 0 on buffer_id)
            emit_wire_message(out_events, buf_id, 0, &[]);
        }

        // Fire staged wl_surface::frame callbacks
        self.frame_clock_ms = self.frame_clock_ms.wrapping_add(16);
        let ts = self.frame_clock_ms;
        for cb_id in frame_cbs {
            let mut p = Vec::with_capacity(4);
            push_wire_u32(&mut p, ts);
            emit_wire_message(out_events, cb_id, 0, &p);
            self.destroy_object(cb_id, out_events);
        }

        Ok(())
    }

    fn handle_xdg_wm_base(
        &mut self,
        wm_base_id: u32,
        opcode: u16,
        payload: &[u8],
    ) -> Result<(), WaylandWireError> {
        match opcode {
            // destroy
            0 => {
                self.objects.remove(&wm_base_id);
                Ok(())
            }
            // get_xdg_surface(new_id, surface)
            2 => {
                let xdg_surf_id =
                    get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                let surface_id =
                    get_u32(payload, 4).ok_or(WaylandWireError::TruncatedPayload)?;
                match self.objects.get_mut(&surface_id) {
                    Some(WlObject::Surface(s)) => {
                        s.xdg_surface_id = Some(xdg_surf_id);
                    }
                    _ => return Err(WaylandWireError::InterfaceMismatch),
                }
                self.register_new_object(
                    xdg_surf_id,
                    WlObject::XdgSurface(XdgSurfaceData {
                        surface_id,
                        toplevel_id: None,
                        last_configure_serial: 0,
                        acked_configure_serial: 0,
                    }),
                )
            }
            // pong(serial)
            3 => {
                let serial = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                if let Some(WlObject::XdgWmBase { last_pong, .. }) =
                    self.objects.get_mut(&wm_base_id)
                {
                    *last_pong = serial;
                }
                Ok(())
            }
            _ => Err(WaylandWireError::UnsupportedOpcode),
        }
    }

    fn emit_xdg_configure(
        &mut self,
        xdg_surface_id: u32,
        out_events: &mut Vec<u8>,
    ) -> Result<u32, WaylandWireError> {
        let serial = self.alloc_serial();
        let toplevel_opt = match self.objects.get_mut(&xdg_surface_id) {
            Some(WlObject::XdgSurface(xs)) => {
                xs.last_configure_serial = serial;
                xs.toplevel_id
            }
            _ => return Err(WaylandWireError::InterfaceMismatch),
        };

        if let Some(top_id) = toplevel_opt {
            let mut p = Vec::with_capacity(20);
            push_wire_i32(&mut p, 0);
            push_wire_i32(&mut p, 0);
            push_wire_u32_array(&mut p, &[XDG_TOPLEVEL_STATE_ACTIVATED]);
            emit_wire_message(out_events, top_id, 0, &p);
        }

        let mut sp = Vec::with_capacity(4);
        push_wire_u32(&mut sp, serial);
        emit_wire_message(out_events, xdg_surface_id, 0, &sp);
        Ok(serial)
    }

    fn handle_xdg_surface(
        &mut self,
        xdg_surface_id: u32,
        opcode: u16,
        payload: &[u8],
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        match opcode {
            // destroy
            0 => {
                self.destroy_object(xdg_surface_id, out_events);
                Ok(())
            }
            // get_toplevel(new_id)
            1 => {
                let top_id = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                let surface_id = match self.objects.get(&xdg_surface_id) {
                    Some(WlObject::XdgSurface(xs)) => xs.surface_id,
                    _ => return Err(WaylandWireError::InterfaceMismatch),
                };
                self.register_new_object(
                    top_id,
                    WlObject::XdgToplevel(XdgToplevelData {
                        xdg_surface_id,
                        surface_id,
                        title: String::new(),
                        app_id: String::new(),
                    }),
                )?;
                if let Some(WlObject::XdgSurface(xs)) = self.objects.get_mut(&xdg_surface_id) {
                    xs.toplevel_id = Some(top_id);
                }
                let _ = self.emit_xdg_configure(xdg_surface_id, out_events)?;
                Ok(())
            }
            // set_window_geometry(x, y, w, h)
            3 => Ok(()),
            // ack_configure(serial)
            4 => {
                let serial = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                let Some(WlObject::XdgSurface(xs)) = self.objects.get_mut(&xdg_surface_id) else {
                    return Err(WaylandWireError::InterfaceMismatch);
                };
                if serial == 0 || serial > xs.last_configure_serial {
                    return Err(WaylandWireError::InvalidConfigureSerial);
                }
                xs.acked_configure_serial = serial;
                Ok(())
            }
            _ => Err(WaylandWireError::UnsupportedOpcode),
        }
    }

    fn handle_xdg_toplevel(
        &mut self,
        toplevel_id: u32,
        opcode: u16,
        payload: &[u8],
        out_events: &mut Vec<u8>,
    ) -> Result<(), WaylandWireError> {
        match opcode {
            // destroy
            0 => {
                self.destroy_object(toplevel_id, out_events);
                Ok(())
            }
            // set_parent
            1 => Ok(()),
            // set_title(string)
            2 => {
                let mut c = 0usize;
                let title = parse_wire_string(payload, &mut c)?;
                let Some(WlObject::XdgToplevel(top)) = self.objects.get_mut(&toplevel_id) else {
                    return Err(WaylandWireError::InterfaceMismatch);
                };
                top.title = title;
                Ok(())
            }
            // set_app_id(string)
            3 => {
                let mut c = 0usize;
                let app_id = parse_wire_string(payload, &mut c)?;
                let Some(WlObject::XdgToplevel(top)) = self.objects.get_mut(&toplevel_id) else {
                    return Err(WaylandWireError::InterfaceMismatch);
                };
                top.app_id = app_id;
                Ok(())
            }
            _ => Err(WaylandWireError::UnsupportedOpcode),
        }
    }

    /// Decodes a binary server-to-client Wayland wire stream back into typed protocol events.
    pub fn decode_server_events(
        &self,
        event_bytes: &[u8],
    ) -> Result<Vec<DecodedWaylandEvent>, WaylandWireError> {
        let mut cursor = 0usize;
        let mut events = Vec::new();

        while cursor < event_bytes.len() {
            if event_bytes.len() - cursor < 8 {
                return Err(WaylandWireError::TruncatedHeader);
            }
            let sender_id =
                get_u32(event_bytes, cursor).ok_or(WaylandWireError::TruncatedHeader)?;
            let size_opcode =
                get_u32(event_bytes, cursor + 4).ok_or(WaylandWireError::TruncatedHeader)?;
            let msg_size = ((size_opcode >> 16) & 0xFFFF) as usize;
            let opcode = (size_opcode & 0xFFFF) as u16;
            if msg_size < 8 || (msg_size & 3) != 0 {
                return Err(WaylandWireError::InvalidFrameSize);
            }
            let end = cursor
                .checked_add(msg_size)
                .ok_or(WaylandWireError::TruncatedPayload)?;
            if end > event_bytes.len() {
                return Err(WaylandWireError::TruncatedPayload);
            }
            let payload = &event_bytes[cursor + 8..end];
            let kind = self
                .object_history
                .get(&sender_id)
                .copied()
                .ok_or(WaylandWireError::UnknownObject)?;

            match (kind, opcode) {
                (WlInterfaceKind::Display, 0) => {
                    let obj = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                    let code = get_u32(payload, 4).ok_or(WaylandWireError::TruncatedPayload)?;
                    let mut c = 8usize;
                    let message = parse_wire_string(payload, &mut c)?;
                    events.push(DecodedWaylandEvent::DisplayError {
                        object_id: obj,
                        code,
                        message,
                    });
                }
                (WlInterfaceKind::Display, 1) => {
                    let deleted_id =
                        get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                    events.push(DecodedWaylandEvent::DisplayDeleteId { deleted_id });
                }
                (WlInterfaceKind::Registry, 0) => {
                    let mut c = 0usize;
                    let name = get_u32(payload, c).ok_or(WaylandWireError::TruncatedPayload)?;
                    c += 4;
                    let interface = parse_wire_string(payload, &mut c)?;
                    let version = get_u32(payload, c).ok_or(WaylandWireError::TruncatedPayload)?;
                    events.push(DecodedWaylandEvent::RegistryGlobal {
                        registry_id: sender_id,
                        name,
                        interface,
                        version,
                    });
                }
                (WlInterfaceKind::Callback, 0) => {
                    let callback_data =
                        get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                    events.push(DecodedWaylandEvent::CallbackDone {
                        callback_id: sender_id,
                        callback_data,
                    });
                }
                (WlInterfaceKind::Shm, 0) => {
                    let format = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                    events.push(DecodedWaylandEvent::ShmFormat {
                        shm_id: sender_id,
                        format,
                    });
                }
                (WlInterfaceKind::Buffer, 0) => {
                    events.push(DecodedWaylandEvent::BufferRelease {
                        buffer_id: sender_id,
                    });
                }
                (WlInterfaceKind::XdgWmBase, 0) => {
                    let serial = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                    events.push(DecodedWaylandEvent::XdgWmBasePing {
                        wm_base_id: sender_id,
                        serial,
                    });
                }
                (WlInterfaceKind::XdgToplevel, 0) => {
                    let width = get_i32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                    let height = get_i32(payload, 4).ok_or(WaylandWireError::TruncatedPayload)?;
                    let mut c = 8usize;
                    let states = parse_wire_u32_array(payload, &mut c)?;
                    events.push(DecodedWaylandEvent::XdgToplevelConfigure {
                        toplevel_id: sender_id,
                        width,
                        height,
                        states,
                    });
                }
                (WlInterfaceKind::XdgSurface, 0) => {
                    let serial = get_u32(payload, 0).ok_or(WaylandWireError::TruncatedPayload)?;
                    events.push(DecodedWaylandEvent::XdgSurfaceConfigure {
                        xdg_surface_id: sender_id,
                        serial,
                    });
                }
                _ => return Err(WaylandWireError::UnsupportedOpcode),
            }

            cursor = end;
        }
        Ok(events)
    }
}

#[inline]
fn blend_wayland_pixel(dst: u32, src: u32, format: u32) -> u32 {
    if format == WL_SHM_FORMAT_XRGB8888 {
        return 0xFF00_0000 | (src & 0x00FF_FFFF);
    }
    let alpha = (src >> 24) & 0xFF;
    if alpha == 0xFF {
        return src;
    }
    if alpha == 0 {
        return dst;
    }
    let inv = 255 - alpha;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (sr * alpha + dr * inv) / 255;
    let g = (sg * alpha + dg * inv) / 255;
    let b = (sb * alpha + db * inv) / 255;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

// ============================================================================
// 5. Boot Self-Test (`glibc_vdso_wayland_v83_selftest`)
// ============================================================================

/// Builds a synthetic dynamic `ET_DYN` ELF64 executable with `PT_INTERP`, `DT_NEEDED`,
/// `PT_TLS`, and x86_64 dynamic relocations (`RELATIVE`, `GLOB_DAT`, `JUMP_SLOT`, `64`,
/// `DTPMOD64`, `TPOFF64`) for boot verification.
fn build_test_glibc_wayland_pie() -> Vec<u8> {
    let mut bin = vec![0u8; 0x3000];

    const INTERP_OFF: usize = 0x0180;
    const HASH_OFF: usize = 0x01C0;
    const DYNSYM_OFF: usize = 0x0240;
    const DYNSTR_OFF: usize = 0x0380;
    const RELA_OFF: usize = 0x0500;
    const JMPREL_OFF: usize = 0x0600;
    const TEXT_OFF: usize = 0x1000;
    const RW_OFF: usize = 0x2000;
    const GOT_OFF: usize = 0x2100;
    const TLS_OFF: usize = 0x2200;

    let interp_bytes = b"/lib64/ld-linux-x86-64.so.2\0";
    bin[INTERP_OFF..INTERP_OFF + interp_bytes.len()].copy_from_slice(interp_bytes);

    // Entry point code (`xor edi, edi; mov eax, 231; syscall; ret`)
    bin[TEXT_OFF..TEXT_OFF + 10].copy_from_slice(&[
        0x31, 0xFF, 0xB8, 0xE7, 0x00, 0x00, 0x00, 0x0F, 0x05, 0xC3,
    ]);

    let mut dynstr = Vec::with_capacity(256);
    dynstr.push(0);
    let need_libc = append_dynstr(&mut dynstr, "libc.so.6");
    let need_wl = append_dynstr(&mut dynstr, "libwayland-client.so.0");
    let nm_start_main = append_dynstr(&mut dynstr, "__libc_start_main");
    let nm_write = append_dynstr(&mut dynstr, "write");
    let nm_wl_connect = append_dynstr(&mut dynstr, "wl_display_connect");
    let nm_wl_commit = append_dynstr(&mut dynstr, "wl_surface_commit");
    let nm_tls_var = append_dynstr(&mut dynstr, "app_tls_counter");

    // Symbols: 1..=4 undefined imports (`st_shndx = 0`), 5 defined local TLS symbol (`STT_TLS = 6`)
    write_sym(&mut bin, DYNSYM_OFF + 24, nm_start_main, 0x12, 0, 0, 0);
    write_sym(&mut bin, DYNSYM_OFF + 48, nm_write, 0x12, 0, 0, 0);
    write_sym(&mut bin, DYNSYM_OFF + 72, nm_wl_connect, 0x12, 0, 0, 0);
    write_sym(&mut bin, DYNSYM_OFF + 96, nm_wl_commit, 0x12, 0, 0, 0);
    write_sym(&mut bin, DYNSYM_OFF + 120, nm_tls_var, 0x16, 1, 8, 8);

    let sym_names = [
        "__libc_start_main",
        "write",
        "wl_display_connect",
        "wl_surface_commit",
        "app_tls_counter",
    ];
    bin[DYNSTR_OFF..DYNSTR_OFF + dynstr.len()].copy_from_slice(&dynstr);
    let _ = write_sysv_hash_table(&mut bin, HASH_OFF, 8, &sym_names);

    // DT_RELA entries (24 bytes each):
    // [0] R_X86_64_RELATIVE (8) at GOT+0x00, addend = TEXT_OFF
    // [1] R_X86_64_GLOB_DAT (6) at GOT+0x08 -> sym 1 (__libc_start_main)
    // [2] R_X86_64_64 (1)       at GOT+0x10 -> sym 2 (write), addend = 0
    // [3] R_X86_64_DTPMOD64 (16) at GOT+0x18 -> sym 5 (app_tls_counter)
    // [4] R_X86_64_TPOFF64 (18)  at GOT+0x20 -> sym 5 (app_tls_counter), addend = 0
    let rela_specs: [(u64, u32, u32, i64); 5] = [
        (GOT_OFF as u64, 0, 8, TEXT_OFF as i64),
        ((GOT_OFF + 8) as u64, 1, 6, 0),
        ((GOT_OFF + 16) as u64, 2, 1, 0),
        ((GOT_OFF + 24) as u64, 5, 16, 0),
        ((GOT_OFF + 32) as u64, 5, 18, 0),
    ];
    for (i, &(r_off, sym, r_type, addend)) in rela_specs.iter().enumerate() {
        let base = RELA_OFF + i * 24;
        put_u64(&mut bin, base, r_off);
        put_u64(&mut bin, base + 8, ((sym as u64) << 32) | (r_type as u64));
        put_i64(&mut bin, base + 16, addend);
    }

    // DT_JMPREL entries (24 bytes each):
    // [0] R_X86_64_JUMP_SLOT (7) at GOT+0x28 -> sym 3 (wl_display_connect)
    // [1] R_X86_64_JUMP_SLOT (7) at GOT+0x30 -> sym 4 (wl_surface_commit)
    let jmprel_specs: [(u64, u32); 2] = [
        ((GOT_OFF + 40) as u64, 3),
        ((GOT_OFF + 48) as u64, 4),
    ];
    for (i, &(r_off, sym)) in jmprel_specs.iter().enumerate() {
        let base = JMPREL_OFF + i * 24;
        put_u64(&mut bin, base, r_off);
        put_u64(&mut bin, base + 8, ((sym as u64) << 32) | 7u64);
        put_i64(&mut bin, base + 16, 0);
    }

    // Initial TLS template value at TLS_OFF
    put_u64(&mut bin, TLS_OFF, 0x1122_3344_5566_7788);

    let dyn_entries: [(i64, u64); 13] = [
        (DT_NEEDED, need_libc as u64),
        (DT_NEEDED, need_wl as u64),
        (DT_HASH, HASH_OFF as u64),
        (DT_STRTAB, DYNSTR_OFF as u64),
        (DT_SYMTAB, DYNSYM_OFF as u64),
        (DT_STRSZ, dynstr.len() as u64),
        (DT_SYMENT, 24),
        (DT_RELA, RELA_OFF as u64),
        (DT_RELASZ, (rela_specs.len() * 24) as u64),
        (DT_RELAENT, 24),
        (DT_PLTREL, 7),
        (DT_JMPREL, JMPREL_OFF as u64),
        (DT_PLTRELSZ, (jmprel_specs.len() * 24) as u64),
    ];
    for (i, &(tag, val)) in dyn_entries.iter().enumerate() {
        put_i64(&mut bin, RW_OFF + i * 16, tag);
        put_u64(&mut bin, RW_OFF + i * 16 + 8, val);
    }
    put_i64(&mut bin, RW_OFF + dyn_entries.len() * 16, DT_NULL);
    put_u64(&mut bin, RW_OFF + dyn_entries.len() * 16 + 8, 0);
    let dyn_bytes = ((dyn_entries.len() + 1) * 16) as u64;

    // ELF64 Header (5 program headers: PT_INTERP, PT_LOAD RX, PT_LOAD RW, PT_DYNAMIC, PT_TLS)
    bin[0..4].copy_from_slice(b"\x7FELF");
    bin[4] = 2;
    bin[5] = 1;
    bin[6] = 1;
    bin[7] = 0;
    put_u16(&mut bin, 16, ET_DYN);
    put_u16(&mut bin, 18, EM_X86_64);
    put_u32(&mut bin, 20, 1);
    put_u64(&mut bin, 24, TEXT_OFF as u64);
    put_u64(&mut bin, 32, 64);
    put_u16(&mut bin, 52, 64);
    put_u16(&mut bin, 54, 56);
    put_u16(&mut bin, 56, 5);

    write_phdr(
        &mut bin,
        64,
        PT_INTERP,
        PF_R,
        INTERP_OFF as u64,
        INTERP_OFF as u64,
        interp_bytes.len() as u64,
        interp_bytes.len() as u64,
        1,
    );
    write_phdr(
        &mut bin,
        120,
        PT_LOAD,
        PF_R | PF_X,
        0,
        0,
        0x2000,
        0x2000,
        0x1000,
    );
    write_phdr(
        &mut bin,
        176,
        PT_LOAD,
        PF_R | PF_W,
        RW_OFF as u64,
        RW_OFF as u64,
        0x1000,
        0x1000,
        0x1000,
    );
    write_phdr(
        &mut bin,
        232,
        PT_DYNAMIC,
        PF_R | PF_W,
        RW_OFF as u64,
        RW_OFF as u64,
        dyn_bytes,
        dyn_bytes,
        8,
    );
    write_phdr(
        &mut bin,
        288,
        PT_TLS,
        PF_R,
        TLS_OFF as u64,
        TLS_OFF as u64,
        8,
        32,
        16,
    );

    bin
}

fn find_auxv_on_user_stack(
    user_space: &vmm::UserAddressSpace,
    user_rsp: u64,
) -> Option<BTreeMap<u64, u64>> {
    let read_word = |va: u64| -> Option<u64> {
        let mut raw = [0u8; 8];
        if elf::read_user_mapped_bytes(user_space, va, &mut raw) {
            Some(u64::from_le_bytes(raw))
        } else {
            None
        }
    };

    let mut cur = user_rsp;
    let argc = read_word(cur)?;
    if argc > 64 {
        return None;
    }
    cur += 8 + argc * 8;
    // NULL terminator after argv
    if read_word(cur)? != 0 {
        return None;
    }
    cur += 8;
    // Skip envp pointers until NULL
    let mut env_seen = 0usize;
    loop {
        let w = read_word(cur)?;
        cur += 8;
        if w == 0 {
            break;
        }
        env_seen += 1;
        if env_seen > 64 {
            return None;
        }
    }

    let mut aux = BTreeMap::new();
    for _ in 0..32 {
        let tag = read_word(cur)?;
        let val = read_word(cur + 8)?;
        cur += 16;
        if tag == 0 {
            break;
        }
        aux.insert(tag, val);
    }
    Some(aux)
}

fn verify_pt_interp_and_vdso() -> bool {
    // 1. Direct vDSO image & symbol resolution verification
    let vdso_raw = build_vdso_elf64_page();
    let Some(off_clk) = resolve_vdso_symbol(&vdso_raw, "__vdso_clock_gettime") else {
        return false;
    };
    let Some(off_gtod) = resolve_vdso_symbol(&vdso_raw, "__vdso_gettimeofday") else {
        return false;
    };
    let Some(off_cpu) = resolve_vdso_symbol(&vdso_raw, "__vdso_getcpu") else {
        return false;
    };
    if off_clk == off_gtod || off_gtod == off_cpu {
        return false;
    }
    // Verify syscall opcode (0x0F, 0x05) inside each vDSO machine-code function
    for off in [off_clk as usize, off_gtod as usize, off_cpu as usize] {
        if off + 11 > vdso_raw.len() || vdso_raw[off + 8] != 0x0F || vdso_raw[off + 9] != 0x05 {
            return false;
        }
    }

    // 2. Negative PT_INTERP bounds check (missing NUL terminator must be rejected)
    let mut bad_elf = build_test_glibc_wayland_pie();
    for b in &mut bad_elf[0x0180..0x0180 + 28] {
        *b = b'x';
    }
    if elf::prepare_elf(&bad_elf, &["bad"]).is_ok() {
        return false;
    }

    // 3. Full dynamic ET_DYN ELF64 prepare_elf with PT_INTERP + DT_NEEDED + TLS + vDSO
    let test_pie = build_test_glibc_wayland_pie();
    let Ok(summary) = elf::inspect_dynamic_elf(&test_pie) else {
        return false;
    };
    if !summary.is_dyn
        || summary.interp.as_deref() != Some("/lib64/ld-linux-x86-64.so.2")
        || summary.needed.len() < 2
    {
        return false;
    }

    let Ok(prepared) = elf::prepare_elf(&test_pie, &["gtk4-demo", "--wayland"]) else {
        return false;
    };
    if prepared.needed_libs.len() < 2
        || prepared.interp.as_deref() != Some("/lib64/ld-linux-x86-64.so.2")
        || prepared.vdso_base == 0
        || prepared.reloc_count < 7
    {
        return false;
    }

    // 4. Verify initial Ring-3 stack auxiliary vector (`AT_SYSINFO_EHDR == 33`, `AT_PHDR`, `AT_BASE`, `AT_RANDOM`)
    let Some(auxv) = find_auxv_on_user_stack(&prepared.user_space, prepared.user_rsp) else {
        return false;
    };
    let Some(&sysinfo_ehdr) = auxv.get(&elf::AT_SYSINFO_EHDR) else {
        return false;
    };
    if sysinfo_ehdr != prepared.vdso_base {
        return false;
    }
    for req_tag in [3u64, 4, 5, 6, 7, 9, 25, 33] {
        if auxv.get(&req_tag).copied().unwrap_or(0) == 0 {
            return false;
        }
    }

    // 5. Verify strict W^X PTE flags on the mapped vDSO page (`PRESENT | USER`, NOT `WRITABLE`, NOT `NO_EXECUTE`)
    let Some(pte_flags) = elf::query_user_pte_flags(&prepared.user_space, sysinfo_ehdr) else {
        return false;
    };
    if (pte_flags & vmm::PRESENT) == 0
        || (pte_flags & vmm::USER_ACCESSIBLE) == 0
        || (pte_flags & vmm::WRITABLE) != 0
        || (pte_flags & vmm::NO_EXECUTE) != 0
    {
        return false;
    }

    // 6. Read mapped vDSO page back out of `UserAddressSpace` and resolve symbols on the live mapped page
    let mut mapped_vdso = [0u8; 4096];
    if !elf::read_user_mapped_bytes(&prepared.user_space, sysinfo_ehdr, &mut mapped_vdso) {
        return false;
    }
    if resolve_vdso_symbol(&mapped_vdso, "__vdso_clock_gettime") != Some(off_clk)
        || resolve_vdso_symbol(&mapped_vdso, "__vdso_gettimeofday") != Some(off_gtod)
        || resolve_vdso_symbol(&mapped_vdso, "__vdso_getcpu") != Some(off_cpu)
    {
        return false;
    }

    // 7. Verify relocated GOT entries in `UserAddressSpace` (GLOB_DAT, JUMP_SLOT, DTPMOD64, TPOFF64)
    let load_bias = prepared.entry.saturating_sub(0x1000);
    let mut got_bytes = [0u8; 56];
    if !elf::read_user_mapped_bytes(&prepared.user_space, load_bias + 0x2100, &mut got_bytes) {
        return false;
    }
    let rel_entry = get_u64(&got_bytes, 0).unwrap_or(0);
    let glob_start_main = get_u64(&got_bytes, 8).unwrap_or(0);
    let abs_write = get_u64(&got_bytes, 16).unwrap_or(0);
    let tls_dtpmod = get_u64(&got_bytes, 24).unwrap_or(0);
    let tls_tpoff = get_u64(&got_bytes, 32).unwrap_or(0) as i64;
    let plt_wl_connect = get_u64(&got_bytes, 40).unwrap_or(0);
    let plt_wl_commit = get_u64(&got_bytes, 48).unwrap_or(0);

    rel_entry == prepared.entry
        && glob_start_main != 0
        && abs_write != 0
        && tls_dtpmod == 1
        && tls_tpoff == -24
        && plt_wl_connect != 0
        && plt_wl_commit != 0
}

fn verify_wayland_wire_session() -> bool {
    const BG_COLOR: u32 = 0xFF10_141C;
    const BORDER_COLOR: u32 = 0xFFFF_AA00;
    const FILL_COLOR: u32 = 0xFF22_88EE;

    let mut comp = WaylandWireCompositor::new(128, 96, BG_COLOR);
    let mut enc = WaylandWireEncoder::new();

    // Step 1: get_registry(id=2) + sync(id=3)
    enc.wl_display_get_registry(2);
    enc.wl_display_sync(3);
    let (w1, f1) = enc.take();
    let Ok(ev1_raw) = comp.process_client_stream(&w1, &f1) else {
        return false;
    };
    let Ok(ev1) = comp.decode_server_events(&ev1_raw) else {
        return false;
    };

    let has_comp_global = ev1.iter().any(|e| {
        matches!(
            e,
            DecodedWaylandEvent::RegistryGlobal {
                name: 1,
                interface,
                version: 5,
                ..
            } if interface == "wl_compositor"
        )
    });
    let has_shm_global = ev1.iter().any(|e| {
        matches!(
            e,
            DecodedWaylandEvent::RegistryGlobal {
                name: 2,
                interface,
                version: 1,
                ..
            } if interface == "wl_shm"
        )
    });
    let has_xdg_global = ev1.iter().any(|e| {
        matches!(
            e,
            DecodedWaylandEvent::RegistryGlobal {
                name: 3,
                interface,
                version: 3,
                ..
            } if interface == "xdg_wm_base"
        )
    });
    let has_sync_done = ev1.iter().any(|e| {
        matches!(
            e,
            DecodedWaylandEvent::CallbackDone {
                callback_id: 3,
                ..
            }
        )
    });
    if !has_comp_global || !has_shm_global || !has_xdg_global || !has_sync_done {
        return false;
    }

    // Step 2: bind wl_compositor(4), wl_shm(5), xdg_wm_base(6) -> create_surface(7) -> xdg_surface(8) -> xdg_toplevel(9)
    enc.wl_registry_bind(2, 1, "wl_compositor", 5, 4);
    enc.wl_registry_bind(2, 2, "wl_shm", 1, 5);
    enc.wl_registry_bind(2, 3, "xdg_wm_base", 3, 6);
    enc.wl_compositor_create_surface(4, 7);
    enc.xdg_wm_base_get_xdg_surface(6, 8, 7);
    enc.xdg_surface_get_toplevel(8, 9);
    enc.xdg_toplevel_set_title(9, "WMOS Wayland GTK4 Demo");
    enc.xdg_toplevel_set_app_id(9, "org.wmos.gtk4.demo");
    let (w2, f2) = enc.take();
    let Ok(ev2_raw) = comp.process_client_stream(&w2, &f2) else {
        return false;
    };
    let Ok(ev2) = comp.decode_server_events(&ev2_raw) else {
        return false;
    };

    let has_argb_fmt = ev2.iter().any(|e| {
        matches!(
            e,
            DecodedWaylandEvent::ShmFormat {
                shm_id: 5,
                format: WL_SHM_FORMAT_ARGB8888
            }
        )
    });
    let has_xrgb_fmt = ev2.iter().any(|e| {
        matches!(
            e,
            DecodedWaylandEvent::ShmFormat {
                shm_id: 5,
                format: WL_SHM_FORMAT_XRGB8888
            }
        )
    });
    let has_top_cfg = ev2
        .iter()
        .any(|e| matches!(e, DecodedWaylandEvent::XdgToplevelConfigure { toplevel_id: 9, .. }));
    let cfg_serial = ev2.iter().find_map(|e| match e {
        DecodedWaylandEvent::XdgSurfaceConfigure {
            xdg_surface_id: 8,
            serial,
        } => Some(*serial),
        _ => None,
    });
    let Some(serial) = cfg_serial else {
        return false;
    };
    if !has_argb_fmt || !has_xrgb_fmt || !has_top_cfg || serial == 0 {
        return false;
    }

    // Step 3: Allocate SCM_RIGHTS memfd pool, paint 64x48 ARGB8888 surface, ack_configure, attach + damage + frame + commit
    let buf_w = 64usize;
    let buf_h = 48usize;
    let stride = buf_w * 4;
    let pool_bytes = stride * buf_h;
    let Ok(shm_fd) = comp.create_shm_memfd("wmos-wayland-shm", pool_bytes) else {
        return false;
    };

    for y in 0..buf_h {
        for x in 0..buf_w {
            let is_border = x == 0 || y == 0 || x + 1 == buf_w || y + 1 == buf_h;
            let px = if is_border { BORDER_COLOR } else { FILL_COLOR };
            if comp.write_shm_pixel_u32(shm_fd, y * stride + x * 4, px).is_err() {
                return false;
            }
        }
    }

    enc.wl_shm_create_pool(5, 10, shm_fd, pool_bytes as i32);
    enc.wl_shm_pool_create_buffer(
        10,
        11,
        0,
        buf_w as i32,
        buf_h as i32,
        stride as i32,
        WL_SHM_FORMAT_ARGB8888,
    );
    enc.xdg_surface_ack_configure(8, serial);
    enc.wl_surface_attach(7, 11, 0, 0);
    enc.wl_surface_damage(7, 0, 0, buf_w as i32, buf_h as i32);
    enc.wl_surface_frame(7, 12);
    enc.wl_surface_commit(7);

    let (w3, f3) = enc.take();
    let Ok(ev3_raw) = comp.process_client_stream(&w3, &f3) else {
        return false;
    };
    let Ok(ev3) = comp.decode_server_events(&ev3_raw) else {
        return false;
    };

    let has_buf_release = ev3
        .iter()
        .any(|e| matches!(e, DecodedWaylandEvent::BufferRelease { buffer_id: 11 }));
    let has_frame_done = ev3
        .iter()
        .any(|e| matches!(e, DecodedWaylandEvent::CallbackDone { callback_id: 12, .. }));
    if !has_buf_release || !has_frame_done {
        return false;
    }

    if comp.toplevel_title(9) != Some("WMOS Wayland GTK4 Demo")
        || comp.toplevel_app_id(9) != Some("org.wmos.gtk4.demo")
    {
        return false;
    }

    // Verify composited framebuffer pixels (surface placed at default win_x=16, win_y=12)
    if comp.framebuffer_pixel(0, 0) != Some(BG_COLOR)
        || comp.framebuffer_pixel(16, 12) != Some(BORDER_COLOR)
        || comp.framebuffer_pixel(16 + 63, 12 + 47) != Some(BORDER_COLOR)
        || comp.framebuffer_pixel(16 + 20, 12 + 20) != Some(FILL_COLOR)
        || comp.framebuffer_pixel(16 + 64, 12 + 48) != Some(BG_COLOR)
    {
        return false;
    }

    // Step 4: Negative stride/overflow bounds check on wl_shm_pool::create_buffer
    enc.wl_shm_pool_create_buffer(10, 99, 0, 64, 48, 128, WL_SHM_FORMAT_ARGB8888);
    let (w_bad, f_bad) = enc.take();
    if comp.process_client_stream(&w_bad, &f_bad).is_ok() {
        return false;
    }

    true
}

/// Runs the `v84.0.0` Pillar 5A boot self-test verifying `PT_INTERP` sysroot dynamic linking,
/// strict W^X Ring-3 `vDSO` ELF64 mapping at `AT_SYSINFO_EHDR`, and binary Wayland `wl_shm` +
/// `xdg_wm_base` wire-protocol compositing.
pub fn glibc_vdso_wayland_v83_selftest() -> bool {
    if !verify_pt_interp_and_vdso() {
        return false;
    }
    if !verify_wayland_wire_session() {
        return false;
    }
    crate::serial_println!(
        "[wmos] glibc_wayland_v83 selftest ok pt_interp_vdso=ok wayland_shm_xdg=ok"
    );
    true
}
