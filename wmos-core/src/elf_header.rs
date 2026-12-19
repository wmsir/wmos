//! Cross-architecture ELF64 binary parser and W^X / overlap validator.
//!
//! Supports both `EM_X86_64` (62) and `EM_AARCH64` (183) ELF64 executables (`ET_EXEC`)
//! and PIE / shared objects (`ET_DYN`) with strict integer-checked bounds validation.

use alloc::vec::Vec;

use crate::hal::{ArchKind, PagePerms};

/// ELF64 identification magic (`\x7FELF`).
pub const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
/// ELF class: 64-bit objects.
pub const ELFCLASS64: u8 = 2;
/// ELF data encoding: 2's complement, little-endian.
pub const ELFDATA2LSB: u8 = 1;
/// ELF file version: current.
pub const EV_CURRENT: u8 = 1;

/// ELF file type: static executable.
pub const ET_EXEC: u16 = 2;
/// ELF file type: position-independent executable or shared object.
pub const ET_DYN: u16 = 3;

/// ELF machine type: AMD x86-64.
pub const EM_X86_64: u16 = 62;
/// ELF machine type: ARM 64-bit (AArch64).
pub const EM_AARCH64: u16 = 183;

/// Program header type: loadable segment.
pub const PT_LOAD: u32 = 1;
/// Program header type: dynamic linking metadata.
pub const PT_DYNAMIC: u32 = 2;
/// Program header type: program interpreter path.
pub const PT_INTERP: u32 = 3;
/// Program header type: GNU stack permissions.
pub const PT_GNU_STACK: u32 = 0x6474_E551;

/// Segment permission bit: executable.
pub const PF_X: u32 = 1;
/// Segment permission bit: writable.
pub const PF_W: u32 = 2;
/// Segment permission bit: readable.
pub const PF_R: u32 = 4;

/// Minimum ELF64 file header size in bytes.
pub const ELF64_EHDR_SIZE: usize = 64;
/// Standard ELF64 program header entry size in bytes.
pub const ELF64_PHDR_SIZE: usize = 56;
/// Standard 4 KiB page granularity used for W^X and page-overlap verification.
pub const ELF_PAGE_SIZE: u64 = 4096;

/// Supported target architecture parsed from an ELF64 header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ElfArch {
    X86_64,
    Aarch64,
}

impl ElfArch {
    /// Converts a raw ELF `e_machine` value into an `ElfArch`.
    pub const fn from_machine(machine: u16) -> Option<Self> {
        match machine {
            EM_X86_64 => Some(Self::X86_64),
            EM_AARCH64 => Some(Self::Aarch64),
            _ => None,
        }
    }

    /// Returns the raw ELF `e_machine` constant (`62` or `183`).
    pub const fn to_machine(self) -> u16 {
        match self {
            Self::X86_64 => EM_X86_64,
            Self::Aarch64 => EM_AARCH64,
        }
    }

    /// Maps this ELF architecture to the unified HAL `ArchKind`.
    pub const fn to_arch_kind(self) -> ArchKind {
        match self {
            Self::X86_64 => ArchKind::X86_64,
            Self::Aarch64 => ArchKind::Aarch64,
        }
    }
}

/// Parsed ELF64 program header entry (`Elf64_Phdr`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ElfSegment {
    pub p_type: u32,
    pub p_flags: u32,
    pub offset: u64,
    pub vaddr: u64,
    pub paddr: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub align: u64,
}

impl ElfSegment {
    /// Returns `true` if this program header is `PT_LOAD`.
    pub const fn is_load(&self) -> bool {
        self.p_type == PT_LOAD
    }

    /// Returns `true` if the segment has `PF_R`.
    pub const fn is_readable(&self) -> bool {
        (self.p_flags & PF_R) != 0
    }

    /// Returns `true` if the segment has `PF_W`.
    pub const fn is_writable(&self) -> bool {
        (self.p_flags & PF_W) != 0
    }

    /// Returns `true` if the segment has `PF_X`.
    pub const fn is_executable(&self) -> bool {
        (self.p_flags & PF_X) != 0
    }

    /// Returns `true` if the segment is simultaneously writable and executable (`PF_W | PF_X`).
    pub const fn violates_wx(&self) -> bool {
        self.is_writable() && self.is_executable()
    }

    /// Converts ELF segment flags into cross-arch `PagePerms`.
    pub const fn page_perms(&self, user: bool) -> PagePerms {
        PagePerms::new(
            self.is_readable(),
            self.is_writable(),
            self.is_executable(),
            user,
        )
    }

    /// Returns the page-aligned half-open virtual address range `[page_start, page_end)`.
    pub fn vaddr_page_range(&self, page_size: u64) -> Option<(u64, u64)> {
        if page_size == 0 || !page_size.is_power_of_two() || self.memsz == 0 {
            return None;
        }
        let mask = page_size - 1;
        let start = self.vaddr & !mask;
        let end_raw = self.vaddr.checked_add(self.memsz)?;
        let end = end_raw.checked_add(mask)? & !mask;
        Some((start, end))
    }
}

/// Validated metadata summary for an ELF64 executable or shared object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfImageSummary {
    pub arch: ElfArch,
    pub elf_type: u16,
    pub entry: u64,
    pub phoff: u64,
    pub phentsize: u16,
    pub phnum: u16,
    pub load_segments: Vec<ElfSegment>,
    pub has_dynamic: bool,
    pub has_wx_violation: bool,
    pub lowest_vaddr: u64,
    pub highest_vaddr: u64,
}

impl ElfImageSummary {
    /// Returns `true` if the binary is position-independent (`ET_DYN`).
    pub const fn is_pie_or_dyn(&self) -> bool {
        self.elf_type == ET_DYN
    }

    /// Returns `true` if `entry` falls within an executable `PT_LOAD` segment.
    pub fn entry_in_executable_segment(&self) -> bool {
        self.load_segments.iter().any(|seg| {
            seg.is_executable()
                && self.entry >= seg.vaddr
                && seg
                    .vaddr
                    .checked_add(seg.memsz)
                    .map(|end| self.entry < end)
                    .unwrap_or(false)
        })
    }
}

#[inline]
fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

#[inline]
fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}

#[inline]
fn read_u64_le(bytes: &[u8], off: usize) -> u64 {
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

/// Parses and validates an ELF64 binary with strict W^X and page-overlap enforcement enabled.
///
/// Equivalent to `parse_elf64_with_policy(bytes, true)`.
pub fn parse_elf64(bytes: &[u8]) -> Result<ElfImageSummary, &'static str> {
    parse_elf64_with_policy(bytes, true)
}

/// Parses and validates an ELF64 binary for `x86_64` (`EM_X86_64 = 62`) or `aarch64` (`EM_AARCH64 = 183`).
///
/// When `strict_wx` is `true`, any writable+executable (`PF_W | PF_X`) `PT_LOAD` segment,
/// executable `PT_GNU_STACK`, or page-overlapping `PT_LOAD` segments are rejected.
/// Literal byte-range overlaps across `PT_LOAD` segments are always rejected.
pub fn parse_elf64_with_policy(
    bytes: &[u8],
    strict_wx: bool,
) -> Result<ElfImageSummary, &'static str> {
    if bytes.len() < ELF64_EHDR_SIZE {
        return Err("elf64: truncated header");
    }
    if bytes[0..4] != ELF_MAGIC {
        return Err("elf64: bad magic");
    }
    if bytes[4] != ELFCLASS64 {
        return Err("elf64: not 64-bit");
    }
    if bytes[5] != ELFDATA2LSB {
        return Err("elf64: not little-endian");
    }
    if bytes[6] != EV_CURRENT {
        return Err("elf64: unsupported ident version");
    }

    let elf_type = read_u16_le(bytes, 16);
    if elf_type != ET_EXEC && elf_type != ET_DYN {
        return Err("elf64: unsupported e_type");
    }

    let machine = read_u16_le(bytes, 18);
    let arch = ElfArch::from_machine(machine).ok_or("elf64: unsupported e_machine")?;

    let version = read_u32_le(bytes, 20);
    if version != EV_CURRENT as u32 {
        return Err("elf64: unsupported e_version");
    }

    let entry = read_u64_le(bytes, 24);
    let phoff = read_u64_le(bytes, 32);
    let ehsize = read_u16_le(bytes, 52);
    let phentsize = read_u16_le(bytes, 54);
    let phnum = read_u16_le(bytes, 56);

    if (ehsize as usize) < ELF64_EHDR_SIZE {
        return Err("elf64: invalid e_ehsize");
    }
    if phnum == 0 {
        return Err("elf64: no program headers");
    }
    if (phentsize as usize) < ELF64_PHDR_SIZE {
        return Err("elf64: invalid e_phentsize");
    }

    let ph_table_bytes = (phnum as u64)
        .checked_mul(phentsize as u64)
        .ok_or("elf64: program header table size overflow")?;
    let ph_table_end = phoff
        .checked_add(ph_table_bytes)
        .ok_or("elf64: program header table offset overflow")?;
    if ph_table_end > bytes.len() as u64 {
        return Err("elf64: truncated program header table");
    }

    let mut load_segments = Vec::new();
    let mut has_dynamic = false;
    let mut has_wx_violation = false;
    let mut lowest_vaddr = u64::MAX;
    let mut highest_vaddr = 0u64;

    for idx in 0..phnum {
        let ph_off_u64 = phoff + (idx as u64) * (phentsize as u64);
        let ph_off = usize::try_from(ph_off_u64).map_err(|_| "elf64: phdr offset overflow")?;

        let seg = ElfSegment {
            p_type: read_u32_le(bytes, ph_off),
            p_flags: read_u32_le(bytes, ph_off + 4),
            offset: read_u64_le(bytes, ph_off + 8),
            vaddr: read_u64_le(bytes, ph_off + 16),
            paddr: read_u64_le(bytes, ph_off + 24),
            filesz: read_u64_le(bytes, ph_off + 32),
            memsz: read_u64_le(bytes, ph_off + 40),
            align: read_u64_le(bytes, ph_off + 48),
        };

        if seg.p_type == PT_DYNAMIC {
            has_dynamic = true;
            continue;
        }
        if seg.p_type == PT_GNU_STACK {
            if seg.is_executable() {
                has_wx_violation = true;
                if strict_wx {
                    return Err("elf64: executable PT_GNU_STACK violates W^X");
                }
            }
            continue;
        }
        if seg.p_type != PT_LOAD {
            continue;
        }

        if seg.memsz == 0 {
            return Err("elf64: empty PT_LOAD segment");
        }
        if seg.filesz > seg.memsz {
            return Err("elf64: p_filesz exceeds p_memsz");
        }
        let file_end = seg
            .offset
            .checked_add(seg.filesz)
            .ok_or("elf64: segment file range overflow")?;
        if file_end > bytes.len() as u64 {
            return Err("elf64: segment extends past end of file");
        }
        let vaddr_end = seg
            .vaddr
            .checked_add(seg.memsz)
            .ok_or("elf64: segment virtual range overflow")?;

        if seg.align > 1 && !seg.align.is_power_of_two() {
            return Err("elf64: non-power-of-two p_align");
        }

        if seg.violates_wx() {
            has_wx_violation = true;
            if strict_wx {
                return Err("elf64: W^X violation (writable and executable segment)");
            }
        }

        if seg.vaddr < lowest_vaddr {
            lowest_vaddr = seg.vaddr;
        }
        if vaddr_end > highest_vaddr {
            highest_vaddr = vaddr_end;
        }

        load_segments.push(seg);
    }

    if load_segments.is_empty() {
        return Err("elf64: no PT_LOAD segments");
    }

    // Validate non-overlapping virtual address ranges (byte-level always, page-level under strict_wx).
    let mut byte_ranges: Vec<(u64, u64)> = Vec::with_capacity(load_segments.len());
    let mut page_ranges: Vec<(u64, u64)> = Vec::with_capacity(load_segments.len());
    for seg in &load_segments {
        let v_end = seg
            .vaddr
            .checked_add(seg.memsz)
            .ok_or("elf64: segment virtual range overflow")?;
        byte_ranges.push((seg.vaddr, v_end));

        let page_range = seg
            .vaddr_page_range(ELF_PAGE_SIZE)
            .ok_or("elf64: segment page range overflow")?;
        page_ranges.push(page_range);
    }

    byte_ranges.sort_unstable_by_key(|&(start, _)| start);
    for pair in byte_ranges.windows(2) {
        if pair[0].1 > pair[1].0 {
            return Err("elf64: overlapping PT_LOAD segments");
        }
    }

    if strict_wx {
        page_ranges.sort_unstable_by_key(|&(start, _)| start);
        for pair in page_ranges.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err("elf64: page-overlapping PT_LOAD segments");
            }
        }
    }

    Ok(ElfImageSummary {
        arch,
        elf_type,
        entry,
        phoff,
        phentsize,
        phnum,
        load_segments,
        has_dynamic,
        has_wx_violation,
        lowest_vaddr,
        highest_vaddr,
    })
}

/// Builds a synthetic minimal little-endian ELF64 image for self-tests and unit tests.
pub(crate) fn build_synthetic_elf64(
    arch: ElfArch,
    elf_type: u16,
    entry: u64,
    segments: &[(u32, u64, &[u8])],
) -> Vec<u8> {
    let phoff = ELF64_EHDR_SIZE as u64;
    let phnum = segments.len() as u16;
    let header_and_phdrs = ELF64_EHDR_SIZE + segments.len() * ELF64_PHDR_SIZE;

    let mut data_offset = (header_and_phdrs + 15) & !15;
    let mut seg_offsets = Vec::with_capacity(segments.len());
    for &(_, _, data) in segments {
        seg_offsets.push(data_offset);
        data_offset = (data_offset + data.len() + 15) & !15;
    }

    let mut out = Vec::new();
    out.resize(data_offset, 0u8);

    // ELF64 Header (64 bytes)
    out[0..4].copy_from_slice(&ELF_MAGIC);
    out[4] = ELFCLASS64;
    out[5] = ELFDATA2LSB;
    out[6] = EV_CURRENT;
    out[16..18].copy_from_slice(&elf_type.to_le_bytes());
    out[18..20].copy_from_slice(&arch.to_machine().to_le_bytes());
    out[20..24].copy_from_slice(&(EV_CURRENT as u32).to_le_bytes());
    out[24..32].copy_from_slice(&entry.to_le_bytes());
    out[32..40].copy_from_slice(&phoff.to_le_bytes());
    out[52..54].copy_from_slice(&(ELF64_EHDR_SIZE as u16).to_le_bytes());
    out[54..56].copy_from_slice(&(ELF64_PHDR_SIZE as u16).to_le_bytes());
    out[56..58].copy_from_slice(&phnum.to_le_bytes());

    // Program Headers & Payload
    for (idx, &(flags, vaddr, data)) in segments.iter().enumerate() {
        let ph = ELF64_EHDR_SIZE + idx * ELF64_PHDR_SIZE;
        let off = seg_offsets[idx] as u64;
        let len = data.len() as u64;
        out[ph..ph + 4].copy_from_slice(&PT_LOAD.to_le_bytes());
        out[ph + 4..ph + 8].copy_from_slice(&flags.to_le_bytes());
        out[ph + 8..ph + 16].copy_from_slice(&off.to_le_bytes());
        out[ph + 16..ph + 24].copy_from_slice(&vaddr.to_le_bytes());
        out[ph + 24..ph + 32].copy_from_slice(&vaddr.to_le_bytes());
        out[ph + 32..ph + 40].copy_from_slice(&len.to_le_bytes());
        out[ph + 40..ph + 48].copy_from_slice(&len.to_le_bytes());
        out[ph + 48..ph + 56].copy_from_slice(&ELF_PAGE_SIZE.to_le_bytes());

        let off_usize = seg_offsets[idx];
        out[off_usize..off_usize + data.len()].copy_from_slice(data);
    }

    out
}
