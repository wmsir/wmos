//! WMOS v87.0.0 ARM64 UEFI Boot Handoff Contract & Memory Map Parser.
//!
//! Pure `#![no_std]` parser for the `WMUEFI64` handoff structure populated by
//! `tools/wmos_arm64_uefi_builder.py` (`EFI/BOOT/BOOTAA64.EFI`). Falls back
//! cleanly to IEEE 1275 DTB (`0xD00DFEED`) or direct `-kernel` boot when `x0`
//! does not reference a valid `WMUEFI64` block.

#![allow(dead_code)]

use core::mem::size_of;

/// Magic bytes identifying a WMOS ARM64 UEFI handoff structure.
pub const WMOS_UEFI64_MAGIC: [u8; 8] = *b"WMUEFI64";
/// Current `UefiArm64BootInfo` wire version.
pub const WMOS_UEFI64_VERSION: u32 = 1;

/// Flag indicating `fb_base`/`fb_width`/`fb_height`/`fb_pitch` were populated from UEFI GOP.
pub const WMOS_UEFI64_FLAG_HAS_GOP: u32 = 1 << 0;
/// Flag indicating `dtb_ptr` was discovered from the UEFI Configuration Table.
pub const WMOS_UEFI64_FLAG_HAS_DTB: u32 = 1 << 1;
/// Flag indicating `memmap_ptr`/`memmap_size`/`memmap_desc_size` are valid.
pub const WMOS_UEFI64_FLAG_HAS_MEMMAP: u32 = 1 << 2;

/// Big-endian Flattened Device Tree magic (`0xD00DFEED`) for fallback classification.
pub const FDT_MAGIC_BE: [u8; 4] = [0xD0, 0x0D, 0xFE, 0xED];

/// Standard UEFI 4 KiB page size in bytes.
pub const EFI_PAGE_SIZE: u64 = 4096;

/// Size in bytes of a standard UEFI `EFI_MEMORY_DESCRIPTOR`.
pub const EFI_MEMORY_DESCRIPTOR_SIZE: usize = 40;

// UEFI memory type values relevant to RAM reclamation after ExitBootServices.
pub const EFI_LOADER_CODE: u32 = 1;
pub const EFI_LOADER_DATA: u32 = 2;
pub const EFI_BOOT_SERVICES_CODE: u32 = 3;
pub const EFI_BOOT_SERVICES_DATA: u32 = 4;
pub const EFI_RUNTIME_SERVICES_CODE: u32 = 5;
pub const EFI_RUNTIME_SERVICES_DATA: u32 = 6;
pub const EFI_CONVENTIONAL_MEMORY: u32 = 7;
pub const EFI_UNUSABLE_MEMORY: u32 = 8;
pub const EFI_ACPI_RECLAIM_MEMORY: u32 = 9;
pub const EFI_ACPI_MEMORY_NVS: u32 = 10;
pub const EFI_MEMORY_MAPPED_IO: u32 = 11;

/// Fixed 80-byte handoff structure passed in `x0` from `BOOTAA64.EFI` to `_start`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UefiArm64BootInfo {
    pub magic: [u8; 8],
    pub version: u32,
    pub flags: u32,
    pub memmap_ptr: u64,
    pub memmap_size: u64,
    pub memmap_desc_size: u64,
    pub memmap_desc_version: u32,
    pub reserved: u32,
    pub dtb_ptr: u64,
    pub fb_base: u64,
    pub fb_width: u32,
    pub fb_height: u32,
    pub fb_pitch: u32,
    pub reserved2: u32,
}

impl UefiArm64BootInfo {
    /// Returns a zeroed `UefiArm64BootInfo` with no flags set.
    pub const fn empty() -> Self {
        Self {
            magic: [0u8; 8],
            version: 0,
            flags: 0,
            memmap_ptr: 0,
            memmap_size: 0,
            memmap_desc_size: 0,
            memmap_desc_version: 0,
            reserved: 0,
            dtb_ptr: 0,
            fb_base: 0,
            fb_width: 0,
            fb_height: 0,
            fb_pitch: 0,
            reserved2: 0,
        }
    }

    /// Returns `true` when UEFI GOP framebuffer metadata is present.
    pub const fn has_gop(&self) -> bool {
        (self.flags & WMOS_UEFI64_FLAG_HAS_GOP) != 0 && self.fb_base != 0
    }

    /// Returns `true` when a UEFI configuration-table DTB pointer is present.
    pub const fn has_dtb(&self) -> bool {
        (self.flags & WMOS_UEFI64_FLAG_HAS_DTB) != 0 && self.dtb_ptr != 0
    }

    /// Returns `true` when a UEFI memory map range is present.
    pub const fn has_memmap(&self) -> bool {
        (self.flags & WMOS_UEFI64_FLAG_HAS_MEMMAP) != 0
            && self.memmap_ptr != 0
            && self.memmap_size > 0
            && self.memmap_desc_size >= EFI_MEMORY_DESCRIPTOR_SIZE as u64
    }
}

/// Standard UEFI `EFI_MEMORY_DESCRIPTOR` layout (40 bytes minimum; firmware may pad stride).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EfiMemoryDescriptor {
    pub mem_type: u32,
    pub pad: u32,
    pub physical_start: u64,
    pub virtual_start: u64,
    pub number_of_pages: u64,
    pub attribute: u64,
}

impl EfiMemoryDescriptor {
    /// Returns `true` if this memory region is usable RAM after `ExitBootServices`.
    pub const fn is_usable_after_exit(&self) -> bool {
        matches!(
            self.mem_type,
            EFI_CONVENTIONAL_MEMORY
                | EFI_LOADER_CODE
                | EFI_LOADER_DATA
                | EFI_BOOT_SERVICES_CODE
                | EFI_BOOT_SERVICES_DATA
        )
    }

    /// Computes region byte length with overflow checking.
    pub const fn byte_len(&self) -> Option<u64> {
        self.number_of_pages.checked_mul(EFI_PAGE_SIZE)
    }
}

/// Summary extracted from a validated UEFI memory map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UefiMemorySummary {
    pub descriptor_count: usize,
    pub usable_regions: usize,
    pub usable_bytes: u64,
    pub total_mapped_bytes: u64,
    pub largest_usable_base: u64,
    pub largest_usable_bytes: u64,
}

impl UefiMemorySummary {
    pub const fn empty() -> Self {
        Self {
            descriptor_count: 0,
            usable_regions: 0,
            usable_bytes: 0,
            total_mapped_bytes: 0,
            largest_usable_base: 0,
            largest_usable_bytes: 0,
        }
    }
}

/// Classified boot argument passed to `_start` in register `x0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootArgKind {
    /// Direct QEMU `-kernel` / bare boot with no recognizable handoff block.
    DirectKernel,
    /// IEEE 1275 Flattened Device Tree blob (`0xD00DFEED` big-endian).
    Dtb,
    /// WMOS ARM64 UEFI stub handoff block (`WMUEFI64`).
    UefiBootInfo,
}

/// Validates `UefiArm64BootInfo` magic and version fields.
pub const fn is_valid_boot_info(info: &UefiArm64BootInfo) -> bool {
    info.magic[0] == WMOS_UEFI64_MAGIC[0]
        && info.magic[1] == WMOS_UEFI64_MAGIC[1]
        && info.magic[2] == WMOS_UEFI64_MAGIC[2]
        && info.magic[3] == WMOS_UEFI64_MAGIC[3]
        && info.magic[4] == WMOS_UEFI64_MAGIC[4]
        && info.magic[5] == WMOS_UEFI64_MAGIC[5]
        && info.magic[6] == WMOS_UEFI64_MAGIC[6]
        && info.magic[7] == WMOS_UEFI64_MAGIC[7]
        && info.version == WMOS_UEFI64_VERSION
}

/// Classifies a boot handoff buffer without unsafe pointer dereferences.
pub fn inspect_handoff_bytes(bytes: &[u8]) -> BootArgKind {
    if bytes.len() >= 8 && bytes[..8] == WMOS_UEFI64_MAGIC {
        if bytes.len() >= 12 {
            let ver = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
            if ver == WMOS_UEFI64_VERSION {
                return BootArgKind::UefiBootInfo;
            }
        }
        return BootArgKind::DirectKernel;
    }
    if bytes.len() >= 4 && bytes[..4] == FDT_MAGIC_BE {
        return BootArgKind::Dtb;
    }
    BootArgKind::DirectKernel
}

/// Decodes a single `EfiMemoryDescriptor` from `bytes` with strict bounds checks.
pub fn decode_descriptor(bytes: &[u8]) -> Option<EfiMemoryDescriptor> {
    if bytes.len() < EFI_MEMORY_DESCRIPTOR_SIZE {
        return None;
    }
    let mem_type = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let pad = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let physical_start = u64::from_le_bytes([
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    ]);
    let virtual_start = u64::from_le_bytes([
        bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
    ]);
    let number_of_pages = u64::from_le_bytes([
        bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
    ]);
    let attribute = u64::from_le_bytes([
        bytes[32], bytes[33], bytes[34], bytes[35], bytes[36], bytes[37], bytes[38], bytes[39],
    ]);
    Some(EfiMemoryDescriptor {
        mem_type,
        pad,
        physical_start,
        virtual_start,
        number_of_pages,
        attribute,
    })
}

/// Encodes an `EfiMemoryDescriptor` into `out[..desc_size]` (zero-filling any padding).
pub fn encode_descriptor(desc: &EfiMemoryDescriptor, out: &mut [u8], desc_size: usize) -> bool {
    if desc_size < EFI_MEMORY_DESCRIPTOR_SIZE || out.len() < desc_size {
        return false;
    }
    for b in &mut out[..desc_size] {
        *b = 0;
    }
    out[0..4].copy_from_slice(&desc.mem_type.to_le_bytes());
    out[4..8].copy_from_slice(&desc.pad.to_le_bytes());
    out[8..16].copy_from_slice(&desc.physical_start.to_le_bytes());
    out[16..24].copy_from_slice(&desc.virtual_start.to_le_bytes());
    out[24..32].copy_from_slice(&desc.number_of_pages.to_le_bytes());
    out[32..40].copy_from_slice(&desc.attribute.to_le_bytes());
    true
}

/// Parses a UEFI memory map slice with strict stride, truncation, and overflow checks.
pub fn parse_efi_memory_map(memmap: &[u8], desc_size: usize) -> Option<UefiMemorySummary> {
    if desc_size < EFI_MEMORY_DESCRIPTOR_SIZE || (desc_size % 8) != 0 {
        return None;
    }
    if memmap.is_empty() || (memmap.len() % desc_size) != 0 {
        return None;
    }

    let mut summary = UefiMemorySummary::empty();
    let mut off = 0usize;
    while off < memmap.len() {
        let desc = decode_descriptor(&memmap[off..off + desc_size])?;
        let region_bytes = desc.byte_len()?;
        let _end = desc.physical_start.checked_add(region_bytes)?;

        summary.descriptor_count += 1;
        summary.total_mapped_bytes = summary.total_mapped_bytes.checked_add(region_bytes)?;

        if desc.is_usable_after_exit() && region_bytes > 0 {
            summary.usable_regions += 1;
            summary.usable_bytes = summary.usable_bytes.checked_add(region_bytes)?;
            if region_bytes > summary.largest_usable_bytes {
                summary.largest_usable_bytes = region_bytes;
                summary.largest_usable_base = desc.physical_start;
            }
        }
        off += desc_size;
    }
    Some(summary)
}

/// Safely reads and validates a `UefiArm64BootInfo` passed via register `x0` at boot.
///
/// # Safety
/// The caller must only invoke this during early kernel startup with the actual
/// boot register `x0` value when mapped RAM covers `[x0, x0 + 80)`.
pub unsafe fn from_raw_boot_arg(x0: u64) -> Option<UefiArm64BootInfo> {
    if x0 == 0 || (x0 & 7) != 0 {
        return None;
    }
    let ptr = x0 as *const UefiArm64BootInfo;
    let info = core::ptr::read_volatile(ptr);
    if is_valid_boot_info(&info) {
        Some(info)
    } else {
        None
    }
}

/// Self-test verifying `WMUEFI64` magic/version validation, fallback detection,
/// descriptor bounds checks, and usable RAM calculation without any unsafe deref.
pub fn arm64_uefi_v86_selftest() -> bool {
    // 1. Struct ABI size contracts
    if size_of::<UefiArm64BootInfo>() != 80 {
        return false;
    }
    if size_of::<EfiMemoryDescriptor>() != EFI_MEMORY_DESCRIPTOR_SIZE {
        return false;
    }

    // 2. Valid vs invalid WMUEFI64 handoff info
    let mut info = UefiArm64BootInfo::empty();
    info.magic = WMOS_UEFI64_MAGIC;
    info.version = WMOS_UEFI64_VERSION;
    info.flags = WMOS_UEFI64_FLAG_HAS_GOP | WMOS_UEFI64_FLAG_HAS_DTB | WMOS_UEFI64_FLAG_HAS_MEMMAP;
    info.memmap_ptr = 0x4100_0000;
    info.memmap_size = 192;
    info.memmap_desc_size = 48;
    info.dtb_ptr = 0x4000_0000;
    info.fb_base = 0x5000_0000;
    info.fb_width = 1280;
    info.fb_height = 720;
    info.fb_pitch = 1280 * 4;

    if !is_valid_boot_info(&info) || !info.has_gop() || !info.has_dtb() || !info.has_memmap() {
        return false;
    }

    let mut bad_magic = info;
    bad_magic.magic = *b"BADMAGIC";
    if is_valid_boot_info(&bad_magic) {
        return false;
    }

    let mut bad_ver = info;
    bad_ver.version = 99;
    if is_valid_boot_info(&bad_ver) {
        return false;
    }

    // 3. Fallback classification (no unsafe deref)
    let mut uefi_hdr = [0u8; 16];
    uefi_hdr[0..8].copy_from_slice(&WMOS_UEFI64_MAGIC);
    uefi_hdr[8..12].copy_from_slice(&WMOS_UEFI64_VERSION.to_le_bytes());
    if inspect_handoff_bytes(&uefi_hdr) != BootArgKind::UefiBootInfo {
        return false;
    }
    if inspect_handoff_bytes(&FDT_MAGIC_BE) != BootArgKind::Dtb {
        return false;
    }
    if inspect_handoff_bytes(&[]) != BootArgKind::DirectKernel {
        return false;
    }
    if inspect_handoff_bytes(b"WMUEFI64\x02\x00\x00\x00") != BootArgKind::DirectKernel {
        return false;
    }

    // 4. Stack-allocated padded UEFI memory map (stride = 48 bytes, 4 descriptors)
    const STRIDE: usize = 48;
    let mut buf = [0u8; STRIDE * 4];
    let descs = [
        EfiMemoryDescriptor {
            mem_type: EFI_MEMORY_MAPPED_IO,
            pad: 0,
            physical_start: 0x0900_0000,
            virtual_start: 0,
            number_of_pages: 16,
            attribute: 0,
        },
        EfiMemoryDescriptor {
            mem_type: EFI_CONVENTIONAL_MEMORY,
            pad: 0,
            physical_start: 0x4000_0000,
            virtual_start: 0,
            number_of_pages: 16_384, // 64 MiB
            attribute: 0xF,
        },
        EfiMemoryDescriptor {
            mem_type: EFI_BOOT_SERVICES_DATA,
            pad: 0,
            physical_start: 0x4400_0000,
            virtual_start: 0,
            number_of_pages: 4_096, // 16 MiB (reclaimable)
            attribute: 0xF,
        },
        EfiMemoryDescriptor {
            mem_type: EFI_RUNTIME_SERVICES_DATA,
            pad: 0,
            physical_start: 0x4500_0000,
            virtual_start: 0,
            number_of_pages: 256, // 1 MiB (reserved)
            attribute: 0x8000_0000_0000_000F,
        },
    ];
    for (i, d) in descs.iter().enumerate() {
        if !encode_descriptor(d, &mut buf[i * STRIDE..(i + 1) * STRIDE], STRIDE) {
            return false;
        }
    }

    let summary = match parse_efi_memory_map(&buf, STRIDE) {
        Some(s) => s,
        None => return false,
    };
    let expected_usable = (16_384u64 + 4_096u64) * EFI_PAGE_SIZE;
    let expected_total = (16u64 + 16_384u64 + 4_096u64 + 256u64) * EFI_PAGE_SIZE;
    if summary.descriptor_count != 4
        || summary.usable_regions != 2
        || summary.usable_bytes != expected_usable
        || summary.total_mapped_bytes != expected_total
        || summary.largest_usable_base != 0x4000_0000
        || summary.largest_usable_bytes != 16_384u64 * EFI_PAGE_SIZE
    {
        return false;
    }

    // 5. Bounds & overflow rejection checks
    if parse_efi_memory_map(&buf, 32).is_some() {
        return false; // desc_size too small
    }
    if parse_efi_memory_map(&buf, 44).is_some() {
        return false; // misaligned stride
    }
    if parse_efi_memory_map(&buf[..STRIDE * 4 - 1], STRIDE).is_some() {
        return false; // truncated trailing bytes
    }
    if parse_efi_memory_map(&[], STRIDE).is_some() {
        return false; // empty map
    }

    let mut overflow_buf = [0u8; EFI_MEMORY_DESCRIPTOR_SIZE];
    let overflow_desc = EfiMemoryDescriptor {
        mem_type: EFI_CONVENTIONAL_MEMORY,
        pad: 0,
        physical_start: 0x4000_0000,
        virtual_start: 0,
        number_of_pages: u64::MAX,
        attribute: 0,
    };
    if !encode_descriptor(&overflow_desc, &mut overflow_buf, EFI_MEMORY_DESCRIPTOR_SIZE) {
        return false;
    }
    if parse_efi_memory_map(&overflow_buf, EFI_MEMORY_DESCRIPTOR_SIZE).is_some() {
        return false;
    }

    true
}
