//! ELF64 Dynamic Linker Hardening & Variant-II Thread-Local Storage (`user/elf_dyn_tls.rs`).
//!
//! Pure `#![no_std]` (plus `alloc`) implementation of x86_64 ELF64 dynamic-linking
//! runtime primitives:
//! 1. Variant-II Thread-Local Storage (`PT_TLS`) layout & TCB allocator (`TlsBlockLayout`, `TlsBlock`)
//!    with exact `R_X86_64_TPOFF64`, `R_X86_64_DTPMOD64`, and `R_X86_64_DTPOFF64` relocation math.
//! 2. `PT_GNU_RELRO` page-aligned read-only protection enforcement (`RelroRegion`).
//! 3. `DT_INIT` / `DT_INIT_ARRAY` (forward) and `DT_FINI_ARRAY` (reverse) / `DT_FINI` runner (`InitFiniRunner`).
//! 4. Lazy PLT `R_X86_64_JUMP_SLOT` resolver with first-call caching & RELRO interaction (`LazyPltResolver`).

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Architectural page size (4 KiB) used for `PT_GNU_RELRO` protection boundaries.
pub const PAGE_SIZE: u64 = 4096;

/// ELF64 program header type for thread-local storage templates (`PT_TLS`).
pub const PT_TLS: u32 = 7;

/// ELF64 program header type for post-relocation read-only regions (`PT_GNU_RELRO`).
pub const PT_GNU_RELRO: u32 = 0x6474_E552;

/// ELF64 dynamic table tags for constructors, destructors, and eager binding.
pub const DT_INIT: i64 = 12;
pub const DT_FINI: i64 = 13;
pub const DT_INIT_ARRAY: i64 = 25;
pub const DT_FINI_ARRAY: i64 = 26;
pub const DT_INIT_ARRAYSZ: i64 = 27;
pub const DT_FINI_ARRAYSZ: i64 = 28;
pub const DT_FLAGS: i64 = 30;
pub const DT_FLAGS_1: i64 = 0x6FFF_FFFB;

/// `DT_FLAGS` bit requesting eager relocation resolution (`DF_BIND_NOW`).
pub const DF_BIND_NOW: u64 = 0x8;
/// `DT_FLAGS_1` bit requesting eager relocation resolution (`DF_1_NOW`).
pub const DF_1_NOW: u64 = 0x1;

/// x86_64 dynamic relocation types for PLT and Variant-II TLS.
pub const R_X86_64_JUMP_SLOT: u32 = 7;
pub const R_X86_64_DTPMOD64: u32 = 16;
pub const R_X86_64_DTPOFF64: u32 = 17;
pub const R_X86_64_TPOFF64: u32 = 18;

/// POSIX-compatible page protection bits.
pub const PROT_NONE: u32 = 0;
pub const PROT_READ: u32 = 1;
pub const PROT_WRITE: u32 = 2;
pub const PROT_EXEC: u32 = 4;

/// Size in bytes of the Variant-II TCB header starting at `%fs:0`.
/// Offset `0` stores `tcb_self_ptr` (`%fs:0 == tp`), offset `8` stores `dtv_ptr`.
pub const TCB_HEADER_SIZE: usize = 64;

/// Minimum required alignment for the x86_64 thread pointer (`%fs:0`).
pub const MIN_TCB_ALIGN: u64 = 16;

const MAX_RELRO_BACKING_BYTES: u64 = 16 * 1024 * 1024;
const MAX_INIT_FINI_ENTRIES: usize = 1024;
const MAX_TLS_BLOCK_BYTES: u64 = 16 * 1024 * 1024;
const DTV_ENTRY_BYTES: usize = 16;
const SENTINEL_SKIP_NEG1: u64 = u64::MAX;

/// Errors returned by ELF64 TLS, RELRO, init/fini, and lazy PLT operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElfDynError {
    InvalidSegment,
    InvalidAlignment,
    MisalignedAddress,
    Overflow,
    TlsOutOfBounds,
    UnknownModule,
    DuplicateModule,
    RelroWriteProtected,
    OutOfBounds,
    InvalidTableSize,
    InvalidState,
    DuplicateSlot,
    InvalidSlot,
    UnresolvedSymbol,
    EmptySymbol,
    SizeLimitExceeded,
}

#[inline]
fn align_up(value: u64, align: u64) -> Result<u64, ElfDynError> {
    if align == 0 || !align.is_power_of_two() {
        return Err(ElfDynError::InvalidAlignment);
    }
    let mask = align - 1;
    value
        .checked_add(mask)
        .map(|v| v & !mask)
        .ok_or(ElfDynError::Overflow)
}

#[inline]
fn align_down(value: u64, align: u64) -> Result<u64, ElfDynError> {
    if align == 0 || !align.is_power_of_two() {
        return Err(ElfDynError::InvalidAlignment);
    }
    Ok(value & !(align - 1))
}

// ============================================================================
// 1. Variant-II x86_64 Thread-Local Storage (`PT_TLS`)
// ============================================================================

/// Descriptor of a single ELF module's `PT_TLS` segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlsModuleDesc {
    pub module_id: u64,
    pub filesz: u64,
    pub memsz: u64,
    pub align: u64,
}

/// Computed Variant-II offset entry for one module inside a static TLS block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TlsModuleLayout {
    pub module_id: u64,
    /// Positive byte distance below the thread pointer (`module_start = tp - tp_offset`).
    pub tp_offset: u64,
    pub memsz: u64,
    pub filesz: u64,
    pub align: u64,
}

/// Variant-II x86_64 TLS + TCB layout (`static TLS [tp - tp_offset, tp)` followed by `TCB [tp, tp + tcb_size)`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TlsBlockLayout {
    /// Total distance from the start of the static TLS block to `%fs:0` (thread pointer).
    pub tp_offset: u64,
    /// Linear address of the TCB itself, stored verbatim at `%fs:0`.
    pub tcb_self_ptr: u64,
    /// Combined or primary module `p_memsz`.
    pub memsz: u64,
    /// Combined or primary module `p_filesz`.
    pub filesz: u64,
    /// Effective alignment of the static TLS block and TCB (`>= MIN_TCB_ALIGN`).
    pub align: u64,
    /// Bytes reserved for the TCB header starting at `%fs:0`.
    pub tcb_size: usize,
    modules: Vec<TlsModuleLayout>,
}

impl TlsBlockLayout {
    /// Builds a Variant-II TLS layout for the main executable (module ID `1`).
    pub fn new_single(
        tcb_self_ptr: u64,
        filesz: u64,
        memsz: u64,
        align: u64,
    ) -> Result<Self, ElfDynError> {
        let desc = TlsModuleDesc {
            module_id: 1,
            filesz,
            memsz,
            align,
        };
        Self::from_modules(tcb_self_ptr, &[desc])
    }

    /// Computes a Variant-II TLS layout for one or more modules relative to `tcb_self_ptr`.
    pub fn from_modules(
        tcb_self_ptr: u64,
        modules: &[TlsModuleDesc],
    ) -> Result<Self, ElfDynError> {
        if modules.is_empty() {
            return Err(ElfDynError::InvalidSegment);
        }

        let mut cursor = 0u64;
        let mut max_align = MIN_TCB_ALIGN;
        let mut total_memsz = 0u64;
        let mut total_filesz = 0u64;
        let mut layouts = Vec::with_capacity(modules.len());

        for (i, m) in modules.iter().enumerate() {
            if m.module_id == 0 {
                return Err(ElfDynError::InvalidSegment);
            }
            if m.filesz > m.memsz {
                return Err(ElfDynError::InvalidSegment);
            }
            if m.align == 0 || !m.align.is_power_of_two() {
                return Err(ElfDynError::InvalidAlignment);
            }
            if modules[..i].iter().any(|prev| prev.module_id == m.module_id) {
                return Err(ElfDynError::DuplicateModule);
            }

            let next_raw = cursor.checked_add(m.memsz).ok_or(ElfDynError::Overflow)?;
            let mod_tp_offset = align_up(next_raw, m.align)?;
            if mod_tp_offset > MAX_TLS_BLOCK_BYTES {
                return Err(ElfDynError::SizeLimitExceeded);
            }
            cursor = mod_tp_offset;
            if m.align > max_align {
                max_align = m.align;
            }
            total_memsz = total_memsz
                .checked_add(m.memsz)
                .ok_or(ElfDynError::Overflow)?;
            total_filesz = total_filesz
                .checked_add(m.filesz)
                .ok_or(ElfDynError::Overflow)?;
            layouts.push(TlsModuleLayout {
                module_id: m.module_id,
                tp_offset: mod_tp_offset,
                memsz: m.memsz,
                filesz: m.filesz,
                align: m.align,
            });
        }

        let tp_offset = align_up(cursor, max_align)?;
        if tp_offset > MAX_TLS_BLOCK_BYTES {
            return Err(ElfDynError::SizeLimitExceeded);
        }
        if tcb_self_ptr == 0 || (tcb_self_ptr & (max_align - 1)) != 0 {
            return Err(ElfDynError::MisalignedAddress);
        }
        if tcb_self_ptr < tp_offset {
            return Err(ElfDynError::TlsOutOfBounds);
        }
        let dtv_entries = modules.len().checked_add(1).ok_or(ElfDynError::Overflow)?;
        let dtv_bytes = dtv_entries
            .checked_mul(DTV_ENTRY_BYTES)
            .ok_or(ElfDynError::Overflow)?;
        let tail_bytes = (TCB_HEADER_SIZE as u64)
            .checked_add(dtv_bytes as u64)
            .ok_or(ElfDynError::Overflow)?;
        tcb_self_ptr
            .checked_add(tail_bytes)
            .ok_or(ElfDynError::Overflow)?;

        Ok(Self {
            tp_offset,
            tcb_self_ptr,
            memsz: total_memsz,
            filesz: total_filesz,
            align: max_align,
            tcb_size: TCB_HEADER_SIZE,
            modules: layouts,
        })
    }

    /// Allocates a Variant-II layout anchored at `block_base` (the start of the static TLS area).
    pub fn allocate_from_base(
        block_base: u64,
        modules: &[TlsModuleDesc],
    ) -> Result<Self, ElfDynError> {
        if modules.is_empty() {
            return Err(ElfDynError::InvalidSegment);
        }
        let mut cursor = 0u64;
        let mut max_align = MIN_TCB_ALIGN;
        for m in modules {
            if m.align == 0 || !m.align.is_power_of_two() {
                return Err(ElfDynError::InvalidAlignment);
            }
            if m.filesz > m.memsz {
                return Err(ElfDynError::InvalidSegment);
            }
            let next_raw = cursor.checked_add(m.memsz).ok_or(ElfDynError::Overflow)?;
            cursor = align_up(next_raw, m.align)?;
            if m.align > max_align {
                max_align = m.align;
            }
        }
        let tp_offset = align_up(cursor, max_align)?;
        if block_base == 0 || (block_base & (max_align - 1)) != 0 {
            return Err(ElfDynError::MisalignedAddress);
        }
        let tp = block_base
            .checked_add(tp_offset)
            .ok_or(ElfDynError::Overflow)?;
        Self::from_modules(tp, modules)
    }

    /// Returns the computed Variant-II layout entry for `module_id`.
    pub fn module(&self, module_id: u64) -> Result<&TlsModuleLayout, ElfDynError> {
        self.modules
            .iter()
            .find(|m| m.module_id == module_id)
            .ok_or(ElfDynError::UnknownModule)
    }

    /// Returns all module layout entries in registration order.
    pub fn modules(&self) -> &[TlsModuleLayout] {
        &self.modules
    }

    /// Returns the linear address of the start of the static TLS block (`tp - tp_offset`).
    pub fn block_base(&self) -> u64 {
        self.tcb_self_ptr - self.tp_offset
    }

    /// Returns the linear address of `module_id`'s TLS block (`tp - mod.tp_offset`).
    pub fn module_base(&self, module_id: u64) -> Result<u64, ElfDynError> {
        let m = self.module(module_id)?;
        Ok(self.tcb_self_ptr - m.tp_offset)
    }

    /// Computes `R_X86_64_DTPMOD64` (module index stored in the GOT TLS descriptor).
    pub fn reloc_dtpmod64(&self, module_id: u64) -> Result<u64, ElfDynError> {
        let m = self.module(module_id)?;
        Ok(m.module_id)
    }

    /// Computes `R_X86_64_DTPOFF64` (`S + A`, offset relative to the module's TLS block start).
    pub fn reloc_dtpoff64(
        &self,
        module_id: u64,
        sym_offset: u64,
        addend: i64,
    ) -> Result<i64, ElfDynError> {
        let m = self.module(module_id)?;
        if m.memsz == 0 || sym_offset >= m.memsz {
            return Err(ElfDynError::TlsOutOfBounds);
        }
        let eff = (sym_offset as i128)
            .checked_add(addend as i128)
            .ok_or(ElfDynError::Overflow)?;
        if eff < 0 || eff >= (m.memsz as i128) {
            return Err(ElfDynError::TlsOutOfBounds);
        }
        i64::try_from(eff).map_err(|_| ElfDynError::Overflow)
    }

    /// Computes `R_X86_64_TPOFF64` for x86_64 Variant II (`S + A - mod.tp_offset`).
    pub fn reloc_tpoff64(
        &self,
        module_id: u64,
        sym_offset: u64,
        addend: i64,
    ) -> Result<i64, ElfDynError> {
        let m = self.module(module_id)?;
        let dtpoff = self.reloc_dtpoff64(module_id, sym_offset, addend)? as i128;
        let tpoff = dtpoff
            .checked_sub(m.tp_offset as i128)
            .ok_or(ElfDynError::Overflow)?;
        i64::try_from(tpoff).map_err(|_| ElfDynError::Overflow)
    }

    /// Materializes an initialized Variant-II static TLS block, TCB header, and DTV table.
    pub fn instantiate(&self, init_images: &[(u64, &[u8])]) -> Result<TlsBlock, ElfDynError> {
        let dtv_entries = self
            .modules
            .len()
            .checked_add(1)
            .ok_or(ElfDynError::Overflow)?;
        let dtv_bytes = dtv_entries
            .checked_mul(DTV_ENTRY_BYTES)
            .ok_or(ElfDynError::Overflow)?;
        let total_len = (self.tp_offset as usize)
            .checked_add(self.tcb_size)
            .and_then(|v| v.checked_add(dtv_bytes))
            .ok_or(ElfDynError::Overflow)?;
        if (total_len as u64) > MAX_TLS_BLOCK_BYTES + (TCB_HEADER_SIZE as u64) + (dtv_bytes as u64)
        {
            return Err(ElfDynError::SizeLimitExceeded);
        }

        let mut bytes = vec![0u8; total_len];
        let tp_idx = self.tp_offset as usize;

        for &(module_id, data) in init_images {
            let m = self.module(module_id)?;
            if (data.len() as u64) > m.filesz {
                return Err(ElfDynError::TlsOutOfBounds);
            }
            let start = tp_idx - (m.tp_offset as usize);
            let end = start + data.len();
            bytes[start..end].copy_from_slice(data);
        }

        // Write Variant-II TCB header at `%fs:0`: self pointer and DTV pointer.
        let dtv_offset = tp_idx + self.tcb_size;
        let dtv_va = self
            .tcb_self_ptr
            .checked_add(self.tcb_size as u64)
            .ok_or(ElfDynError::Overflow)?;
        bytes[tp_idx..tp_idx + 8].copy_from_slice(&self.tcb_self_ptr.to_le_bytes());
        bytes[tp_idx + 8..tp_idx + 16].copy_from_slice(&dtv_va.to_le_bytes());

        // Populate DTV[0] = generation counter (1), DTV[i] = (module_id, module_tls_va).
        bytes[dtv_offset..dtv_offset + 8].copy_from_slice(&1u64.to_le_bytes());
        for (i, m) in self.modules.iter().enumerate() {
            let entry_off = dtv_offset + (i + 1) * DTV_ENTRY_BYTES;
            let mod_va = self.tcb_self_ptr - m.tp_offset;
            bytes[entry_off..entry_off + 8].copy_from_slice(&m.module_id.to_le_bytes());
            bytes[entry_off + 8..entry_off + 16].copy_from_slice(&mod_va.to_le_bytes());
        }

        Ok(TlsBlock {
            layout: self.clone(),
            bytes,
            dtv_offset,
            dtv_va,
        })
    }
}

/// Allocated runtime Variant-II TLS + TCB buffer addressable via signed `%fs:` offsets.
pub struct TlsBlock {
    pub layout: TlsBlockLayout,
    bytes: Vec<u8>,
    dtv_offset: usize,
    dtv_va: u64,
}

impl TlsBlock {
    fn resolve_slice_range(&self, fs_offset: i64, len: usize) -> Result<(usize, usize), ElfDynError> {
        let tp_idx = self.layout.tp_offset as i128;
        let start = tp_idx
            .checked_add(fs_offset as i128)
            .ok_or(ElfDynError::Overflow)?;
        let end = start
            .checked_add(len as i128)
            .ok_or(ElfDynError::Overflow)?;
        if start < 0 || end > (self.bytes.len() as i128) {
            return Err(ElfDynError::TlsOutOfBounds);
        }
        Ok((start as usize, end as usize))
    }

    /// Reads bytes from `[%fs + fs_offset, %fs + fs_offset + dst.len())`.
    pub fn fs_read_bytes(&self, fs_offset: i64, dst: &mut [u8]) -> Result<(), ElfDynError> {
        let (start, end) = self.resolve_slice_range(fs_offset, dst.len())?;
        dst.copy_from_slice(&self.bytes[start..end]);
        Ok(())
    }

    /// Reads a little-endian `u64` at `%fs:fs_offset`.
    pub fn fs_read_u64(&self, fs_offset: i64) -> Result<u64, ElfDynError> {
        let mut raw = [0u8; 8];
        self.fs_read_bytes(fs_offset, &mut raw)?;
        Ok(u64::from_le_bytes(raw))
    }

    /// Writes a little-endian `u64` at `%fs:fs_offset` (refusing writes into the immutable `%fs:0` self-ptr).
    pub fn fs_write_u64(&mut self, fs_offset: i64, val: u64) -> Result<(), ElfDynError> {
        let (start, end) = self.resolve_slice_range(fs_offset, 8)?;
        let tp_idx = self.layout.tp_offset as usize;
        if start < tp_idx + 16 && end > tp_idx {
            return Err(ElfDynError::RelroWriteProtected);
        }
        self.bytes[start..end].copy_from_slice(&val.to_le_bytes());
        Ok(())
    }

    /// Returns the linear address of the DTV stored at `%fs:8`.
    pub fn dtv_va(&self) -> u64 {
        self.dtv_va
    }

    /// Looks up the linear module TLS address recorded in the DTV for `module_id`.
    pub fn dtv_lookup(&self, module_id: u64) -> Result<u64, ElfDynError> {
        for i in 0..self.layout.modules.len() {
            let entry_off = self.dtv_offset + (i + 1) * DTV_ENTRY_BYTES;
            let id = u64::from_le_bytes([
                self.bytes[entry_off],
                self.bytes[entry_off + 1],
                self.bytes[entry_off + 2],
                self.bytes[entry_off + 3],
                self.bytes[entry_off + 4],
                self.bytes[entry_off + 5],
                self.bytes[entry_off + 6],
                self.bytes[entry_off + 7],
            ]);
            if id == module_id {
                return Ok(u64::from_le_bytes([
                    self.bytes[entry_off + 8],
                    self.bytes[entry_off + 9],
                    self.bytes[entry_off + 10],
                    self.bytes[entry_off + 11],
                    self.bytes[entry_off + 12],
                    self.bytes[entry_off + 13],
                    self.bytes[entry_off + 14],
                    self.bytes[entry_off + 15],
                ]));
            }
        }
        Err(ElfDynError::UnknownModule)
    }

    /// Verifies that `%fs:0` equals `layout.tcb_self_ptr` and `%fs:8` equals `dtv_va`.
    pub fn verify_tcb_header(&self) -> bool {
        self.fs_read_u64(0) == Ok(self.layout.tcb_self_ptr)
            && self.fs_read_u64(8) == Ok(self.dtv_va)
    }
}

// ============================================================================
// 2. `PT_GNU_RELRO` Read-Only Post-Relocation Protection
// ============================================================================

/// Tracks a page-aligned `PT_GNU_RELRO` segment transitioning irreversibly from
/// `PROT_READ | PROT_WRITE` (early loader phase) to `PROT_READ` only (sealed).
#[derive(Debug, PartialEq, Eq)]
pub struct RelroRegion {
    raw_start: u64,
    raw_end: u64,
    page_start: u64,
    page_end: u64,
    prot: u32,
    sealed: bool,
    backing: Option<Vec<u8>>,
}

impl RelroRegion {
    /// Creates a metadata-only RELRO region covering `[vaddr, vaddr + memsz)` rounded to pages.
    pub fn new(vaddr: u64, memsz: u64) -> Result<Self, ElfDynError> {
        if memsz == 0 {
            return Err(ElfDynError::InvalidSegment);
        }
        let raw_end = vaddr.checked_add(memsz).ok_or(ElfDynError::Overflow)?;
        let page_start = align_down(vaddr, PAGE_SIZE)?;
        let page_end = align_up(raw_end, PAGE_SIZE)?;
        Ok(Self {
            raw_start: vaddr,
            raw_end,
            page_start,
            page_end,
            prot: PROT_READ | PROT_WRITE,
            sealed: false,
            backing: None,
        })
    }

    /// Creates a RELRO region backed by zero-initialized memory matching its page-aligned span.
    pub fn with_backing(vaddr: u64, memsz: u64) -> Result<Self, ElfDynError> {
        let mut region = Self::new(vaddr, memsz)?;
        let span = region.page_end - region.page_start;
        if span > MAX_RELRO_BACKING_BYTES {
            return Err(ElfDynError::SizeLimitExceeded);
        }
        region.backing = Some(vec![0u8; span as usize]);
        Ok(region)
    }

    /// Raw segment start virtual address (`p_vaddr`).
    pub fn raw_start(&self) -> u64 {
        self.raw_start
    }

    /// Raw segment end virtual address (`p_vaddr + p_memsz`).
    pub fn raw_end(&self) -> u64 {
        self.raw_end
    }

    /// Page-aligned protection start virtual address.
    pub fn page_start(&self) -> u64 {
        self.page_start
    }

    /// Page-aligned protection end virtual address (exclusive).
    pub fn page_end(&self) -> u64 {
        self.page_end
    }

    /// Active protection flags (`PROT_READ | PROT_WRITE` before sealing, `PROT_READ` after).
    pub fn prot(&self) -> u32 {
        self.prot
    }

    /// Returns `true` once read-only protection has been enforced.
    pub fn is_sealed(&self) -> bool {
        self.sealed
    }

    /// Irreversibly drops `PROT_WRITE`, enforcing `PROT_READ` only (idempotent).
    pub fn protect_readonly(&mut self) -> Result<(), ElfDynError> {
        self.prot = PROT_READ;
        self.sealed = true;
        Ok(())
    }

    /// Returns `true` if `[va, va + len)` overlaps the page-aligned RELRO range.
    pub fn overlaps(&self, va: u64, len: u64) -> Result<bool, ElfDynError> {
        let end = va.checked_add(len).ok_or(ElfDynError::Overflow)?;
        if len == 0 {
            return Ok(va >= self.page_start && va < self.page_end);
        }
        Ok(va < self.page_end && end > self.page_start)
    }

    /// Validates whether a write to `[va, va + len)` is permitted under current protection bits.
    pub fn check_write(&self, va: u64, len: u64) -> Result<(), ElfDynError> {
        if self.overlaps(va, len)? && (self.prot & PROT_WRITE) == 0 {
            return Err(ElfDynError::RelroWriteProtected);
        }
        Ok(())
    }

    fn backing_range(&self, va: u64, len: usize) -> Result<(usize, usize), ElfDynError> {
        let end = va.checked_add(len as u64).ok_or(ElfDynError::Overflow)?;
        if va < self.page_start || end > self.page_end {
            return Err(ElfDynError::OutOfBounds);
        }
        let start_off = (va - self.page_start) as usize;
        Ok((start_off, start_off + len))
    }

    /// Writes `data` into the backed RELRO buffer; fails with `RelroWriteProtected` once sealed.
    pub fn write_bytes(&mut self, va: u64, data: &[u8]) -> Result<(), ElfDynError> {
        self.check_write(va, data.len() as u64)?;
        let (start, end) = self.backing_range(va, data.len())?;
        let buf = self.backing.as_mut().ok_or(ElfDynError::InvalidState)?;
        buf[start..end].copy_from_slice(data);
        Ok(())
    }

    /// Reads bytes from the backed RELRO buffer (allowed both before and after sealing).
    pub fn read_bytes(&self, va: u64, dst: &mut [u8]) -> Result<(), ElfDynError> {
        if (self.prot & PROT_READ) == 0 {
            return Err(ElfDynError::InvalidState);
        }
        let (start, end) = self.backing_range(va, dst.len())?;
        let buf = self.backing.as_ref().ok_or(ElfDynError::InvalidState)?;
        dst.copy_from_slice(&buf[start..end]);
        Ok(())
    }

    /// Writes a little-endian `u64` GOT slot inside the backed RELRO region.
    pub fn write_u64(&mut self, va: u64, val: u64) -> Result<(), ElfDynError> {
        self.write_bytes(va, &val.to_le_bytes())
    }

    /// Reads a little-endian `u64` GOT slot from the backed RELRO region.
    pub fn read_u64(&self, va: u64) -> Result<u64, ElfDynError> {
        let mut raw = [0u8; 8];
        self.read_bytes(va, &mut raw)?;
        Ok(u64::from_le_bytes(raw))
    }
}

// ============================================================================
// 3. `DT_INIT` / `DT_INIT_ARRAY` & `DT_FINI_ARRAY` / `DT_FINI` Runner
// ============================================================================

/// Executes ELF64 constructors forward (`DT_INIT` then `DT_INIT_ARRAY[0..n]`)
/// and destructors in reverse (`DT_FINI_ARRAY[n-1..0]` then `DT_FINI`).
pub struct InitFiniRunner {
    init_fn: Option<u64>,
    init_array: Vec<u64>,
    fini_array: Vec<u64>,
    fini_fn: Option<u64>,
    init_ran: bool,
    fini_ran: bool,
}

impl InitFiniRunner {
    /// Parses a raw little-endian `DT_INIT_ARRAY` or `DT_FINI_ARRAY` byte slice.
    pub fn parse_table(bytes: &[u8]) -> Result<Vec<u64>, ElfDynError> {
        if bytes.len() % 8 != 0 {
            return Err(ElfDynError::InvalidTableSize);
        }
        let count = bytes.len() / 8;
        if count > MAX_INIT_FINI_ENTRIES {
            return Err(ElfDynError::SizeLimitExceeded);
        }
        let mut out = Vec::with_capacity(count);
        for chunk in bytes.chunks_exact(8) {
            out.push(u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]));
        }
        Ok(out)
    }

    /// Constructs a runner from parsed constructor/destructor function pointer arrays.
    pub fn new(
        init_fn: Option<u64>,
        init_array: Vec<u64>,
        fini_array: Vec<u64>,
        fini_fn: Option<u64>,
    ) -> Result<Self, ElfDynError> {
        if init_array.len() > MAX_INIT_FINI_ENTRIES || fini_array.len() > MAX_INIT_FINI_ENTRIES {
            return Err(ElfDynError::SizeLimitExceeded);
        }
        Ok(Self {
            init_fn: init_fn.filter(|&a| a != 0 && a != SENTINEL_SKIP_NEG1),
            init_array,
            fini_array,
            fini_fn: fini_fn.filter(|&a| a != 0 && a != SENTINEL_SKIP_NEG1),
            init_ran: false,
            fini_ran: false,
        })
    }

    /// Constructs a runner directly from raw little-endian table bytes.
    pub fn from_raw_tables(
        init_fn: Option<u64>,
        init_bytes: &[u8],
        fini_bytes: &[u8],
        fini_fn: Option<u64>,
    ) -> Result<Self, ElfDynError> {
        let init_array = Self::parse_table(init_bytes)?;
        let fini_array = Self::parse_table(fini_bytes)?;
        Self::new(init_fn, init_array, fini_array, fini_fn)
    }

    /// Invokes `DT_INIT` and non-sentinel `DT_INIT_ARRAY` entries in forward order.
    pub fn run_init<F: FnMut(u64)>(&mut self, mut call: F) -> Result<usize, ElfDynError> {
        if self.init_ran {
            return Err(ElfDynError::InvalidState);
        }
        let mut called = 0usize;
        if let Some(addr) = self.init_fn {
            call(addr);
            called += 1;
        }
        for &addr in &self.init_array {
            if addr != 0 && addr != SENTINEL_SKIP_NEG1 {
                call(addr);
                called += 1;
            }
        }
        self.init_ran = true;
        Ok(called)
    }

    /// Invokes non-sentinel `DT_FINI_ARRAY` entries in reverse order, then `DT_FINI`.
    pub fn run_fini<F: FnMut(u64)>(&mut self, mut call: F) -> Result<usize, ElfDynError> {
        if !self.init_ran || self.fini_ran {
            return Err(ElfDynError::InvalidState);
        }
        let mut called = 0usize;
        for &addr in self.fini_array.iter().rev() {
            if addr != 0 && addr != SENTINEL_SKIP_NEG1 {
                call(addr);
                called += 1;
            }
        }
        if let Some(addr) = self.fini_fn {
            call(addr);
            called += 1;
        }
        self.fini_ran = true;
        Ok(called)
    }

    pub fn init_ran(&self) -> bool {
        self.init_ran
    }

    pub fn fini_ran(&self) -> bool {
        self.fini_ran
    }
}

// ============================================================================
// 4. Lazy PLT `R_X86_64_JUMP_SLOT` Resolver & Cache
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PltSlotState {
    Unresolved { stub_addr: u64 },
    Resolved { target_addr: u64 },
}

struct PltSlot {
    got_offset: u64,
    symbol: String,
    state: PltSlotState,
    resolve_count: u64,
    call_count: u64,
}

/// Resolves `R_X86_64_JUMP_SLOT` PLT entries lazily on first invocation and caches resolved
/// target addresses inside each slot's GOT entry.
pub struct LazyPltResolver {
    slots: Vec<PltSlot>,
    global_resolver_invocations: u64,
    cache_hits: u64,
}

impl Default for LazyPltResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl LazyPltResolver {
    /// Creates an empty lazy PLT resolver table.
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            global_resolver_invocations: 0,
            cache_hits: 0,
        }
    }

    /// Registers a `R_X86_64_JUMP_SLOT` entry pointing initially to the PLT lazy stub.
    pub fn register_jump_slot(
        &mut self,
        got_offset: u64,
        symbol: &str,
        stub_addr: u64,
    ) -> Result<usize, ElfDynError> {
        if (got_offset & 7) != 0 {
            return Err(ElfDynError::MisalignedAddress);
        }
        if symbol.is_empty() {
            return Err(ElfDynError::EmptySymbol);
        }
        if stub_addr == 0 {
            return Err(ElfDynError::InvalidSlot);
        }
        if self.slots.iter().any(|s| s.got_offset == got_offset) {
            return Err(ElfDynError::DuplicateSlot);
        }
        let idx = self.slots.len();
        self.slots.push(PltSlot {
            got_offset,
            symbol: String::from(symbol),
            state: PltSlotState::Unresolved { stub_addr },
            resolve_count: 0,
            call_count: 0,
        });
        Ok(idx)
    }

    /// Resolves `slot_idx` via `lookup` on first call and serves subsequent calls from cache.
    pub fn resolve_or_get<F: FnMut(&str) -> Option<u64>>(
        &mut self,
        slot_idx: usize,
        mut lookup: F,
    ) -> Result<u64, ElfDynError> {
        let slot = self.slots.get_mut(slot_idx).ok_or(ElfDynError::InvalidSlot)?;
        match slot.state {
            PltSlotState::Resolved { target_addr } => {
                slot.call_count = slot.call_count.saturating_add(1);
                self.cache_hits = self.cache_hits.saturating_add(1);
                Ok(target_addr)
            }
            PltSlotState::Unresolved { .. } => {
                let target = lookup(&slot.symbol)
                    .filter(|&addr| addr != 0)
                    .ok_or(ElfDynError::UnresolvedSymbol)?;
                slot.state = PltSlotState::Resolved { target_addr: target };
                slot.resolve_count = slot.resolve_count.saturating_add(1);
                slot.call_count = slot.call_count.saturating_add(1);
                self.global_resolver_invocations =
                    self.global_resolver_invocations.saturating_add(1);
                Ok(target)
            }
        }
    }

    /// Resolves a PLT slot while enforcing `RelroRegion` write protection on the target GOT slot.
    pub fn resolve_with_relro<F: FnMut(&str) -> Option<u64>>(
        &mut self,
        slot_idx: usize,
        got_base_va: u64,
        relro: &mut RelroRegion,
        mut lookup: F,
    ) -> Result<u64, ElfDynError> {
        let (is_resolved, got_offset) = {
            let slot = self.slots.get(slot_idx).ok_or(ElfDynError::InvalidSlot)?;
            (
                matches!(slot.state, PltSlotState::Resolved { .. }),
                slot.got_offset,
            )
        };
        if is_resolved {
            return self.resolve_or_get(slot_idx, lookup);
        }
        let got_va = got_base_va
            .checked_add(got_offset)
            .ok_or(ElfDynError::Overflow)?;
        relro.check_write(got_va, 8)?;
        let symbol_name = self.slots[slot_idx].symbol.clone();
        let target = lookup(&symbol_name)
            .filter(|&addr| addr != 0)
            .ok_or(ElfDynError::UnresolvedSymbol)?;
        relro.write_u64(got_va, target)?;

        let slot = &mut self.slots[slot_idx];
        slot.state = PltSlotState::Resolved { target_addr: target };
        slot.resolve_count = slot.resolve_count.saturating_add(1);
        slot.call_count = slot.call_count.saturating_add(1);
        self.global_resolver_invocations = self.global_resolver_invocations.saturating_add(1);
        Ok(target)
    }

    /// Eagerly binds all unresolved `JUMP_SLOT` entries (for `DF_BIND_NOW` / Full RELRO).
    pub fn apply_bind_now<F: FnMut(&str) -> Option<u64>>(
        &mut self,
        mut lookup: F,
    ) -> Result<usize, ElfDynError> {
        let mut bound = 0usize;
        for slot in &mut self.slots {
            if matches!(slot.state, PltSlotState::Unresolved { .. }) {
                let target = lookup(&slot.symbol)
                    .filter(|&addr| addr != 0)
                    .ok_or(ElfDynError::UnresolvedSymbol)?;
                slot.state = PltSlotState::Resolved { target_addr: target };
                slot.resolve_count = slot.resolve_count.saturating_add(1);
                self.global_resolver_invocations =
                    self.global_resolver_invocations.saturating_add(1);
                bound += 1;
            }
        }
        Ok(bound)
    }

    /// Returns the current GOT slot value (`stub_addr` before first call, `target_addr` after).
    pub fn got_value(&self, slot_idx: usize) -> Result<u64, ElfDynError> {
        let slot = self.slots.get(slot_idx).ok_or(ElfDynError::InvalidSlot)?;
        Ok(match slot.state {
            PltSlotState::Unresolved { stub_addr } => stub_addr,
            PltSlotState::Resolved { target_addr } => target_addr,
        })
    }

    /// Returns `(resolve_count, call_count)` for `slot_idx`.
    pub fn slot_stats(&self, slot_idx: usize) -> Result<(u64, u64), ElfDynError> {
        let slot = self.slots.get(slot_idx).ok_or(ElfDynError::InvalidSlot)?;
        Ok((slot.resolve_count, slot.call_count))
    }

    pub fn global_resolver_invocations(&self) -> u64 {
        self.global_resolver_invocations
    }

    pub fn cache_hits(&self) -> u64 {
        self.cache_hits
    }
}

// ============================================================================
// Self-Test
// ============================================================================

/// Verifies Variant-II TLS layout & negative bounds/alignment rejection, RELRO write
/// protection, `DT_INIT_ARRAY`/`DT_FINI_ARRAY` ordering, and lazy PLT resolution caching.
pub fn elf_dyn_tls_selftest() -> bool {
    // 1. Variant-II TLS TCB block layout, relocations, instantiation, and negative rejection.
    let main_mod = TlsModuleDesc {
        module_id: 1,
        filesz: 16,
        memsz: 24,
        align: 16,
    };
    let dso_mod = TlsModuleDesc {
        module_id: 2,
        filesz: 8,
        memsz: 16,
        align: 32,
    };
    let layout = match TlsBlockLayout::allocate_from_base(0x0000_7000_0001_0000, &[main_mod, dso_mod]) {
        Ok(l) => l,
        Err(_) => return false,
    };
    // mod1: align_up(24, 16) = 32; mod2: align_up(32 + 16, 32) = 64; max_align = 32.
    if layout.tp_offset != 64
        || layout.tcb_self_ptr != 0x0000_7000_0001_0040
        || layout.memsz != 40
        || layout.filesz != 24
        || layout.align != 32
    {
        return false;
    }
    if layout.module_base(1) != Ok(layout.tcb_self_ptr - 32)
        || layout.module_base(2) != Ok(layout.tcb_self_ptr - 64)
    {
        return false;
    }
    // Exact relocation math checks: DTPMOD64, DTPOFF64, TPOFF64.
    if layout.reloc_dtpmod64(1) != Ok(1) || layout.reloc_dtpmod64(2) != Ok(2) {
        return false;
    }
    if layout.reloc_dtpoff64(1, 8, 4) != Ok(12) || layout.reloc_dtpoff64(2, 0, 8) != Ok(8) {
        return false;
    }
    if layout.reloc_tpoff64(1, 0, 0) != Ok(-32)
        || layout.reloc_tpoff64(1, 16, 0) != Ok(-16)
        || layout.reloc_tpoff64(2, 0, 8) != Ok(-56)
    {
        return false;
    }

    let tdata1: [u8; 16] = 0x1122_3344_5566_7788_u64
        .to_le_bytes()
        .into_iter()
        .chain(0xAABB_CCDD_EEFF_0099_u64.to_le_bytes())
        .collect::<Vec<u8>>()
        .try_into()
        .unwrap_or([0u8; 16]);
    let tdata2: [u8; 8] = 0xDEAD_BEEF_CAFE_BABE_u64.to_le_bytes();
    let mut tcb = match layout.instantiate(&[(1, &tdata1), (2, &tdata2)]) {
        Ok(b) => b,
        Err(_) => return false,
    };
    if !tcb.verify_tcb_header() {
        return false;
    }
    if tcb.dtv_lookup(1) != layout.module_base(1) || tcb.dtv_lookup(2) != layout.module_base(2) {
        return false;
    }
    let tp1_0 = match layout.reloc_tpoff64(1, 0, 0) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let tp1_tbss = match layout.reloc_tpoff64(1, 16, 0) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let tp2_0 = match layout.reloc_tpoff64(2, 0, 0) {
        Ok(v) => v,
        Err(_) => return false,
    };
    if tcb.fs_read_u64(tp1_0) != Ok(0x1122_3344_5566_7788)
        || tcb.fs_read_u64(tp1_tbss) != Ok(0)
        || tcb.fs_read_u64(tp2_0) != Ok(0xDEAD_BEEF_CAFE_BABE)
    {
        return false;
    }
    if tcb.fs_write_u64(tp1_tbss, 0x1357_2468_ABCD_EF01).is_err()
        || tcb.fs_read_u64(tp1_tbss) != Ok(0x1357_2468_ABCD_EF01)
    {
        return false;
    }
    // Reject writes to immutable TCB self/dtv header fields.
    if tcb.fs_write_u64(0, 0x9999).is_ok() || tcb.fs_write_u64(8, 0x8888).is_ok() {
        return false;
    }
    // Negative TLS validation: invalid/non-pow2 align, misaligned addr, filesz > memsz, OOB relocs.
    if TlsBlockLayout::new_single(0x7000_0000_1000, 8, 16, 0) != Err(ElfDynError::InvalidAlignment)
        || TlsBlockLayout::new_single(0x7000_0000_1000, 8, 16, 12) != Err(ElfDynError::InvalidAlignment)
        || TlsBlockLayout::new_single(0x7000_0000_1008, 8, 16, 16) != Err(ElfDynError::MisalignedAddress)
        || TlsBlockLayout::allocate_from_base(0x7000_0000_1010, &[main_mod, dso_mod])
            != Err(ElfDynError::MisalignedAddress)
        || TlsBlockLayout::new_single(0x7000_0000_1000, 24, 16, 16) != Err(ElfDynError::InvalidSegment)
    {
        return false;
    }
    if layout.instantiate(&[(1, &[1u8; 17])]).is_ok() {
        return false;
    }
    if layout.reloc_tpoff64(1, 24, 0) != Err(ElfDynError::TlsOutOfBounds)
        || layout.reloc_tpoff64(1, 0, -1) != Err(ElfDynError::TlsOutOfBounds)
        || layout.reloc_dtpoff64(2, 12, 4) != Err(ElfDynError::TlsOutOfBounds)
        || layout.reloc_dtpmod64(99) != Err(ElfDynError::UnknownModule)
        || tcb.fs_read_u64(-1024) != Err(ElfDynError::TlsOutOfBounds)
    {
        return false;
    }

    // 2. PT_GNU_RELRO page alignment & irreversible post-relocation read-only protection.
    let mut relro = match RelroRegion::with_backing(0x5555_0E00, 0x380) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if relro.page_start() != 0x5555_0000
        || relro.page_end() != 0x5555_2000
        || relro.prot() != (PROT_READ | PROT_WRITE)
        || relro.is_sealed()
    {
        return false;
    }
    if relro.write_u64(0x5555_0F00, 0x0040_2200).is_err()
        || relro.read_u64(0x5555_0F00) != Ok(0x0040_2200)
    {
        return false;
    }
    if relro.protect_readonly().is_err() || relro.protect_readonly().is_err() {
        return false;
    }
    if relro.prot() != PROT_READ || !relro.is_sealed() {
        return false;
    }
    if relro.write_u64(0x5555_0F00, 0xBAD0_BAD0) != Err(ElfDynError::RelroWriteProtected)
        || relro.check_write(0x5555_1FF8, 16) != Err(ElfDynError::RelroWriteProtected)
        || relro.check_write(0x5555_2000, 8).is_err()
        || relro.read_u64(0x5555_0F00) != Ok(0x0040_2200)
    {
        return false;
    }
    if RelroRegion::new(0x5555_0000, 0) != Err(ElfDynError::InvalidSegment)
        || RelroRegion::new(u64::MAX - 16, 64) != Err(ElfDynError::Overflow)
    {
        return false;
    }

    // 3. DT_INIT / DT_INIT_ARRAY forward order & DT_FINI_ARRAY reverse / DT_FINI order.
    let mut init_bytes = Vec::new();
    for addr in [0u64, 0x401010, u64::MAX, 0x401020, 0x401030] {
        init_bytes.extend_from_slice(&addr.to_le_bytes());
    }
    let mut fini_bytes = Vec::new();
    for addr in [0x402010u64, 0, 0x402020, u64::MAX, 0x402030] {
        fini_bytes.extend_from_slice(&addr.to_le_bytes());
    }
    if InitFiniRunner::parse_table(&[1, 2, 3]) != Err(ElfDynError::InvalidTableSize) {
        return false;
    }
    let mut runner = match InitFiniRunner::from_raw_tables(
        Some(0x401000),
        &init_bytes,
        &fini_bytes,
        Some(0x402000),
    ) {
        Ok(r) => r,
        Err(_) => return false,
    };
    let mut trace = Vec::new();
    if runner.run_fini(|a| trace.push(a)) != Err(ElfDynError::InvalidState) {
        return false;
    }
    if runner.run_init(|a| trace.push(a)) != Ok(4) {
        return false;
    }
    if runner.run_init(|a| trace.push(a)) != Err(ElfDynError::InvalidState) {
        return false;
    }
    if runner.run_fini(|a| trace.push(a)) != Ok(4) {
        return false;
    }
    let expected_trace = [
        0x401000u64,
        0x401010,
        0x401020,
        0x401030,
        0x402030,
        0x402020,
        0x402010,
        0x402000,
    ];
    if trace.as_slice() != expected_trace {
        return false;
    }

    // 4. Lazy PLT JUMP_SLOT resolution caching & RELRO interaction.
    let mut plt = LazyPltResolver::new();
    if plt.register_jump_slot(3, "bad_align", 0x403000) != Err(ElfDynError::MisalignedAddress) {
        return false;
    }
    let slot_printf = match plt.register_jump_slot(0x00, "printf", 0x403010) {
        Ok(i) => i,
        Err(_) => return false,
    };
    let slot_malloc = match plt.register_jump_slot(0x08, "malloc", 0x403020) {
        Ok(i) => i,
        Err(_) => return false,
    };
    let slot_missing = match plt.register_jump_slot(0x10, "no_such_sym", 0x403030) {
        Ok(i) => i,
        Err(_) => return false,
    };
    if plt.register_jump_slot(0x00, "dup", 0x403040) != Err(ElfDynError::DuplicateSlot) {
        return false;
    }
    if plt.got_value(slot_printf) != Ok(0x403010) {
        return false;
    }

    let lookup_calls = core::cell::Cell::new(0u64);
    let mut sym_table = |name: &str| -> Option<u64> {
        lookup_calls.set(lookup_calls.get() + 1);
        match name {
            "printf" => Some(0x6000_1200),
            "malloc" => Some(0x6000_2400),
            _ => None,
        }
    };
    if plt.resolve_or_get(slot_printf, &mut sym_table) != Ok(0x6000_1200)
        || plt.resolve_or_get(slot_printf, &mut sym_table) != Ok(0x6000_1200)
        || plt.resolve_or_get(slot_printf, &mut sym_table) != Ok(0x6000_1200)
    {
        return false;
    }
    if lookup_calls.get() != 1
        || plt.got_value(slot_printf) != Ok(0x6000_1200)
        || plt.slot_stats(slot_printf) != Ok((1, 3))
        || plt.cache_hits() != 2
    {
        return false;
    }
    if plt.resolve_or_get(slot_missing, &mut sym_table) != Err(ElfDynError::UnresolvedSymbol)
        || plt.got_value(slot_missing) != Ok(0x403030)
    {
        return false;
    }
    // Sealed RELRO must refuse lazy patching of an unresolved GOT slot.
    if plt.resolve_with_relro(slot_malloc, 0x5555_0F00, &mut relro, &mut sym_table)
        != Err(ElfDynError::RelroWriteProtected)
    {
        return false;
    }
    // Writable RELRO permits binding and records the resolved target in the GOT page.
    let mut writable_relro = match RelroRegion::with_backing(0x5555_0F00, 0x100) {
        Ok(r) => r,
        Err(_) => return false,
    };
    if plt.resolve_with_relro(slot_malloc, 0x5555_0F00, &mut writable_relro, &mut sym_table)
        != Ok(0x6000_2400)
        || writable_relro.read_u64(0x5555_0F08) != Ok(0x6000_2400)
        || writable_relro.protect_readonly().is_err()
    {
        return false;
    }
    if plt.resolve_with_relro(slot_malloc, 0x5555_0F00, &mut writable_relro, &mut sym_table)
        != Ok(0x6000_2400)
        || plt.slot_stats(slot_malloc) != Ok((1, 2))
    {
        return false;
    }
    // Full RELRO bind-now check on a fresh resolver.
    let mut eager_plt = LazyPltResolver::new();
    let e0 = match eager_plt.register_jump_slot(0x00, "printf", 0x404000) {
        Ok(i) => i,
        Err(_) => return false,
    };
    let e1 = match eager_plt.register_jump_slot(0x08, "malloc", 0x404010) {
        Ok(i) => i,
        Err(_) => return false,
    };
    if eager_plt.apply_bind_now(&mut sym_table) != Ok(2)
        || eager_plt.got_value(e0) != Ok(0x6000_1200)
        || eager_plt.got_value(e1) != Ok(0x6000_2400)
        || eager_plt.global_resolver_invocations() != 2
    {
        return false;
    }

    #[cfg(target_os = "none")]
    crate::serial_println!(
        "[wmos] elf_dyn_tls selftest ok tls=ok relro=ok init_fini=ok lazy_plt=ok"
    );
    true
}
