//! Pure-Rust `#![no_std]` Linux x86_64 Direct Kernel Boot Loader (`Documentation/arch/x86/boot.rst`).
//!
//! Provides:
//! - Authentic `bzImage` setup-header parser (`HdrS` magic, `0xAA55` boot flag, protocol >= `0x0206`).
//! - Zero-page (`struct boot_params`) builder with E820 memory map, kernel cmdline, and initramfs fields.
//! - Minimal 64-bit guest GDT (null, code64, data64, TSS64) and 4-level identity page tables mapping
//!   `0..4 GiB` with 2 MiB huge pages so Linux `startup_64` reaches guest RAM, VirtIO-MMIO (`0xD000_0000`),
//!   shared Chrome framebuffer (`0xE000_0000`), and input ring (`0xE100_0000`) immediately on entry.
//! - Default Chrome MicroVM kernel command-line builder and comprehensive self-test.

#![allow(dead_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Guest Physical Address of the 4 KiB Linux `struct boot_params` (zero page).
pub const BOOT_PARAMS_GPA: u64 = 0x0000_7000;
/// Guest Physical Address of the initial 64-bit guest GDT.
pub const GDT_GPA: u64 = 0x0000_6000;
/// Guest Physical Address of the minimal 64-bit guest TSS referenced by GDT selector `0x18`.
pub const GUEST_TSS_GPA: u64 = 0x0000_6100;
/// Guest Physical Address of the guest 4-level identity-mapping PML4 table (6 pages through `0xEFFF`).
pub const PML4_GPA: u64 = 0x0000_9000;
/// Guest Physical Address of the NUL-terminated kernel command line buffer.
pub const CMDLINE_GPA: u64 = 0x0002_0000;
/// Default Guest Physical Address where protected-mode Linux kernel payload is loaded.
pub const KERNEL_LOAD_GPA: u64 = 0x0010_0000;
/// Default Guest Physical Address for an initramfs image (64 MiB).
pub const DEFAULT_INITRD_GPA: u64 = 0x0400_0000;

/// Authentic Linux boot header signature `"HdrS"` (little-endian at offset `0x202`).
pub const LINUX_BOOT_MAGIC: u32 = 0x5372_6448;
/// Legacy x86 boot sector signature (`0xAA55` at offset `0x1FE`).
pub const LINUX_BOOT_SIG: u16 = 0xAA55;
/// Minimum boot protocol version supporting 64-bit `startup_64` direct boot.
pub const MIN_PROTOCOL_VERSION: u16 = 0x0206;
/// Offset of 64-bit `startup_64` entry relative to the loaded protected-mode kernel image.
pub const ENTRY_64_OFFSET: u64 = 0x200;

/// `boot_params.hdr.loadflags` bits.
pub const LOADFLAG_LOADED_HIGH: u8 = 0x01;
pub const LOADFLAG_CAN_USE_HEAP: u8 = 0x80;
/// `boot_params.hdr.xloadflags` bit 0: kernel supports 64-bit entry (`startup_64`).
pub const XLF_KERNEL_64: u16 = 1 << 0;
/// Undefined bootloader ID (`0xFF`) per `Documentation/arch/x86/boot.rst`.
pub const TYPE_OF_LOADER_UNDEFINED: u8 = 0xFF;
/// Safe `heap_end_ptr` offset relative to setup segment start when `CAN_USE_HEAP` is set.
pub const DEFAULT_HEAP_END_PTR: u16 = 0xFE00;

/// E820 memory map entry types.
pub const E820_RAM: u32 = 1;
pub const E820_RESERVED: u32 = 2;

/// Linux zero-page byte offsets (`arch/x86/include/uapi/asm/bootparam.h`).
const OFF_EXT_RAMDISK_IMAGE: usize = 0x0C0;
const OFF_EXT_RAMDISK_SIZE: usize = 0x0C4;
const OFF_EXT_CMD_LINE_PTR: usize = 0x0C8;
const OFF_E820_ENTRIES: usize = 0x1E8;
const OFF_SETUP_SECTS: usize = 0x1F1;
const OFF_VID_MODE: usize = 0x1FA;
const OFF_BOOT_FLAG: usize = 0x1FE;
const OFF_HEADER_MAGIC: usize = 0x202;
const OFF_VERSION: usize = 0x206;
const OFF_TYPE_OF_LOADER: usize = 0x210;
const OFF_LOADFLAGS: usize = 0x211;
const OFF_RAMDISK_IMAGE: usize = 0x218;
const OFF_RAMDISK_SIZE: usize = 0x21C;
const OFF_HEAP_END_PTR: usize = 0x224;
const OFF_CMD_LINE_PTR: usize = 0x228;
const OFF_KERNEL_ALIGNMENT: usize = 0x230;
const OFF_RELOCATABLE_KERNEL: usize = 0x234;
const OFF_XLOADFLAGS: usize = 0x236;
const OFF_CMDLINE_SIZE: usize = 0x238;
const OFF_PREF_ADDRESS: usize = 0x258;
const OFF_INIT_SIZE: usize = 0x260;
const OFF_SETUP_HDR_END: usize = 0x290;
const OFF_E820_TABLE: usize = 0x2D0;
const E820_ENTRY_SIZE: usize = 20;
const E820_MAX_ENTRIES: usize = 128;

const LOW_MEM_END: u64 = 0x0009_FC00;
const ISA_HOLE_END: u64 = 0x0010_0000;

/// 64-bit guest GDT descriptor encodings.
pub const GDT_DESC_NULL: u64 = 0x0000_0000_0000_0000;
pub const GDT_DESC_CODE64: u64 = 0x00AF_9A00_0000_FFFF;
pub const GDT_DESC_DATA64: u64 = 0x00CF_9200_0000_FFFF;
pub const GUEST_CS_SELECTOR: u16 = 0x08;
pub const GUEST_DS_SELECTOR: u16 = 0x10;
pub const GUEST_TSS_SELECTOR: u16 = 0x18;

/// x86-64 paging flags for 4-level identity page tables with 2 MiB huge pages.
const PTE_PRESENT: u64 = 1 << 0;
const PTE_WRITABLE: u64 = 1 << 1;
const PTE_PWT: u64 = 1 << 3;
const PTE_PCD: u64 = 1 << 4;
const PTE_HUGE: u64 = 1 << 7;
const PTE_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const HUGE_PAGE_2M: u64 = 0x0020_0000;
const HUGE_ADDR_MASK: u64 = 0x000F_FFFF_FFE0_0000;

const PT_PAGE_COUNT: usize = 6; // PML4 + PDPT + 4x PD (covers 0..4 GiB)
const PT_ENTRIES_PER_PAGE: usize = 512;
const VIRTIO_MMIO_START: u64 = 0xD000_0000;
const VIRTIO_MMIO_END: u64 = 0xD020_0000;

/// Parsed metadata extracted from a Linux x86_64 `bzImage` setup header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BzImageInfo {
    pub setup_sects: u8,
    pub protocol_version: u16,
    pub loadflags: u8,
    pub kernel_alignment: u32,
    pub relocatable_kernel: u8,
    pub cmdline_size: u32,
    pub xloadflags: u16,
    pub pref_address: u64,
    pub init_size: u32,
    pub payload_offset: usize,
    pub payload_len: usize,
    pub entry_64_offset: u64,
}

/// Decoded E820 physical memory map entry matching Linux `struct boot_e820_entry`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct E820Entry {
    pub addr: u64,
    pub size: u64,
    pub typ: u32,
}

/// Heap-backed 4-level x86-64 identity page tables covering `0..4 GiB` using 2 MiB huge pages.
///
/// Layout starting at [`PML4_GPA`] (`0x9000..0xF000`):
/// - Page 0 (`0x9000`): PML4 (entry 0 -> PDPT)
/// - Page 1 (`0xA000`): PDPT (entries 0..4 -> PD0..PD3)
/// - Page 2..=5 (`0xB000..=0xE000`): PD0..PD3 (2048 x 2 MiB pages covering `0..4 GiB`)
pub struct GuestIdentityPt4G {
    pml4_gpa: u64,
    entries: Vec<u64>,
}

impl GuestIdentityPt4G {
    /// Returns the guest physical address of the PML4 root table (value for guest `CR3`).
    pub fn pml4_gpa(&self) -> u64 {
        self.pml4_gpa
    }

    /// Returns the number of 4 KiB paging-structure pages (`6`).
    pub fn page_count(&self) -> usize {
        PT_PAGE_COUNT
    }

    /// Returns the guest physical address of paging-structure page `index`.
    pub fn page_gpa(&self, index: usize) -> Option<u64> {
        if index >= PT_PAGE_COUNT {
            return None;
        }
        Some(self.pml4_gpa + (index as u64) * 4096)
    }

    /// Returns the raw 64-bit entries slice for paging-structure page `index`.
    pub fn page_entries(&self, index: usize) -> Option<&[u64]> {
        if index >= PT_PAGE_COUNT {
            return None;
        }
        let start = index * PT_ENTRIES_PER_PAGE;
        Some(&self.entries[start..start + PT_ENTRIES_PER_PAGE])
    }

    /// Serializes paging-structure page `index` into a 4 KiB little-endian byte vector.
    pub fn page_bytes(&self, index: usize) -> Option<Vec<u8>> {
        let entries = self.page_entries(index)?;
        let mut out = Vec::with_capacity(4096);
        for &e in entries {
            out.extend_from_slice(&e.to_le_bytes());
        }
        Some(out)
    }

    /// Walks the 4-level page table software-side and returns the translated physical address.
    pub fn translate(&self, gva: u64) -> Option<u64> {
        if gva >= (1u64 << 48) {
            return None;
        }
        let pml4_idx = ((gva >> 39) & 0x1FF) as usize;
        let pdpt_idx = ((gva >> 30) & 0x1FF) as usize;
        let pd_idx = ((gva >> 21) & 0x1FF) as usize;

        let pml4e = self.entries[pml4_idx];
        if (pml4e & PTE_PRESENT) == 0 {
            return None;
        }
        let pdpt_page = self.gpa_to_page_index(pml4e & PTE_ADDR_MASK)?;

        let pdpte = self.entries[pdpt_page * PT_ENTRIES_PER_PAGE + pdpt_idx];
        if (pdpte & PTE_PRESENT) == 0 {
            return None;
        }
        if (pdpte & PTE_HUGE) != 0 {
            let base = pdpte & 0x000F_FFFF_C000_0000;
            return Some(base | (gva & 0x3FFF_FFFF));
        }
        let pd_page = self.gpa_to_page_index(pdpte & PTE_ADDR_MASK)?;

        let pde = self.entries[pd_page * PT_ENTRIES_PER_PAGE + pd_idx];
        if (pde & PTE_PRESENT) == 0 || (pde & PTE_HUGE) == 0 {
            return None;
        }
        let base = pde & HUGE_ADDR_MASK;
        Some(base | (gva & (HUGE_PAGE_2M - 1)))
    }

    fn gpa_to_page_index(&self, gpa: u64) -> Option<usize> {
        let rel = gpa.checked_sub(self.pml4_gpa)?;
        if (rel & 0xFFF) != 0 {
            return None;
        }
        let idx = (rel / 4096) as usize;
        if idx < PT_PAGE_COUNT {
            Some(idx)
        } else {
            None
        }
    }
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let end = off.checked_add(2)?;
    let slice = buf.get(off..end)?;
    Some(u16::from_le_bytes([slice[0], slice[1]]))
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    let slice = buf.get(off..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let end = off.checked_add(8)?;
    let slice = buf.get(off..end)?;
    Some(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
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

fn write_e820_entry(params: &mut [u8; 4096], idx: usize, entry: E820Entry) {
    debug_assert!(idx < E820_MAX_ENTRIES);
    let off = OFF_E820_TABLE + idx * E820_ENTRY_SIZE;
    write_u64_le(params, off, entry.addr);
    write_u64_le(params, off + 8, entry.size);
    write_u32_le(params, off + 16, entry.typ);
}

/// Reads an E820 memory map entry from a zero-page `boot_params` buffer.
pub fn read_e820_entry(params: &[u8; 4096], idx: usize) -> Option<E820Entry> {
    let count = params[OFF_E820_ENTRIES] as usize;
    if idx >= count || idx >= E820_MAX_ENTRIES {
        return None;
    }
    let off = OFF_E820_TABLE + idx * E820_ENTRY_SIZE;
    Some(E820Entry {
        addr: read_u64_le(params, off)?,
        size: read_u64_le(params, off + 8)?,
        typ: read_u32_le(params, off + 16)?,
    })
}

/// Validates and parses a Linux x86_64 `bzImage` setup header per `Documentation/arch/x86/boot.rst`.
pub fn parse_bzimage_header(image: &[u8]) -> Result<BzImageInfo, &'static str> {
    if image.len() < OFF_SETUP_HDR_END {
        return Err("bzImage truncated before setup header end (0x290)");
    }

    let boot_sig = read_u16_le(image, OFF_BOOT_FLAG).ok_or("missing boot signature")?;
    if boot_sig != LINUX_BOOT_SIG {
        return Err("invalid boot sector signature (expected 0xAA55 at 0x1FE)");
    }

    let magic = read_u32_le(image, OFF_HEADER_MAGIC).ok_or("missing HdrS magic")?;
    if magic != LINUX_BOOT_MAGIC {
        return Err("invalid Linux setup magic (expected 'HdrS' at 0x202)");
    }

    let protocol_version =
        read_u16_le(image, OFF_VERSION).ok_or("missing boot protocol version")?;
    if protocol_version < MIN_PROTOCOL_VERSION {
        return Err("boot protocol version older than 0x0206");
    }

    let raw_setup_sects = image[OFF_SETUP_SECTS];
    let setup_sects = if raw_setup_sects == 0 {
        4
    } else {
        raw_setup_sects
    };
    let payload_offset = ((setup_sects as usize) + 1)
        .checked_mul(512)
        .ok_or("setup_sects overflow")?;
    if payload_offset >= image.len() {
        return Err("bzImage payload offset exceeds image length");
    }

    let loadflags = image[OFF_LOADFLAGS];
    let kernel_alignment = read_u32_le(image, OFF_KERNEL_ALIGNMENT).unwrap_or(0);
    let relocatable_kernel = image[OFF_RELOCATABLE_KERNEL];
    let cmdline_size = read_u32_le(image, OFF_CMDLINE_SIZE).unwrap_or(0);
    let xloadflags = if protocol_version >= 0x020C {
        read_u16_le(image, OFF_XLOADFLAGS).unwrap_or(0)
    } else {
        0
    };
    let raw_pref = if protocol_version >= 0x020A {
        read_u64_le(image, OFF_PREF_ADDRESS).unwrap_or(0)
    } else {
        0
    };
    let pref_address = if raw_pref == 0 {
        KERNEL_LOAD_GPA
    } else {
        raw_pref
    };
    let init_size = if protocol_version >= 0x020A {
        read_u32_le(image, OFF_INIT_SIZE).unwrap_or(0)
    } else {
        0
    };

    Ok(BzImageInfo {
        setup_sects,
        protocol_version,
        loadflags,
        kernel_alignment,
        relocatable_kernel,
        cmdline_size,
        xloadflags,
        pref_address,
        init_size,
        payload_offset,
        payload_len: image.len() - payload_offset,
        entry_64_offset: ENTRY_64_OFFSET,
    })
}

/// Builds an authentic 4096-byte Linux `struct boot_params` (zero page).
///
/// `setup_hdr` may be either a full `bzImage` (`>= 0x290` bytes, copying `0x1F1..0x290`) or a
/// pre-sliced setup header starting at offset `0x1F1` (up to `0x9F` bytes).
pub fn build_boot_params(
    ram_size: u64,
    cmdline: &str,
    initrd_gpa: u64,
    initrd_size: u64,
    setup_hdr: &[u8],
) -> [u8; 4096] {
    let mut params = [0u8; 4096];
    let hdr_len = OFF_SETUP_HDR_END - OFF_SETUP_SECTS;

    if setup_hdr.len() >= OFF_SETUP_HDR_END {
        params[OFF_SETUP_SECTS..OFF_SETUP_HDR_END]
            .copy_from_slice(&setup_hdr[OFF_SETUP_SECTS..OFF_SETUP_HDR_END]);
    } else {
        let copy_len = setup_hdr.len().min(hdr_len);
        params[OFF_SETUP_SECTS..OFF_SETUP_SECTS + copy_len].copy_from_slice(&setup_hdr[..copy_len]);
    }

    params[OFF_TYPE_OF_LOADER] = TYPE_OF_LOADER_UNDEFINED;
    params[OFF_LOADFLAGS] |= LOADFLAG_LOADED_HIGH | LOADFLAG_CAN_USE_HEAP;
    write_u16_le(&mut params, OFF_VID_MODE, 0);
    write_u16_le(&mut params, OFF_HEAP_END_PTR, DEFAULT_HEAP_END_PTR);

    if !cmdline.is_empty() {
        write_u32_le(&mut params, OFF_CMD_LINE_PTR, CMDLINE_GPA as u32);
        write_u32_le(
            &mut params,
            OFF_EXT_CMD_LINE_PTR,
            (CMDLINE_GPA >> 32) as u32,
        );
        write_u32_le(&mut params, OFF_CMDLINE_SIZE, (cmdline.len() as u32).max(256));
    }

    write_u32_le(&mut params, OFF_RAMDISK_IMAGE, initrd_gpa as u32);
    write_u32_le(&mut params, OFF_EXT_RAMDISK_IMAGE, (initrd_gpa >> 32) as u32);
    write_u32_le(&mut params, OFF_RAMDISK_SIZE, initrd_size as u32);
    write_u32_le(&mut params, OFF_EXT_RAMDISK_SIZE, (initrd_size >> 32) as u32);

    write_e820_entry(
        &mut params,
        0,
        E820Entry {
            addr: 0x0000_0000,
            size: LOW_MEM_END,
            typ: E820_RAM,
        },
    );
    write_e820_entry(
        &mut params,
        1,
        E820Entry {
            addr: LOW_MEM_END,
            size: ISA_HOLE_END - LOW_MEM_END,
            typ: E820_RESERVED,
        },
    );
    let mut entries = 2u8;
    if ram_size > ISA_HOLE_END {
        write_e820_entry(
            &mut params,
            2,
            E820Entry {
                addr: ISA_HOLE_END,
                size: ram_size - ISA_HOLE_END,
                typ: E820_RAM,
            },
        );
        entries = 3;
    }
    params[OFF_E820_ENTRIES] = entries;

    params
}

/// Encodes a NUL-terminated command line buffer suitable for writing at [`CMDLINE_GPA`].
pub fn build_cmdline_bytes(cmdline: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(cmdline.len() + 1);
    bytes.extend_from_slice(cmdline.as_bytes());
    bytes.push(0);
    bytes
}

/// Builds a 5-entry 64-bit guest GDT: null, code64, data64, and 64-bit available TSS descriptor.
pub fn build_guest_gdt() -> [u64; 5] {
    let tss_base = GUEST_TSS_GPA;
    let tss_limit: u64 = 0x0067; // 104-byte architectural x86-64 TSS
    let tss_low = (tss_limit & 0xFFFF)
        | ((tss_base & 0x00FF_FFFF) << 16)
        | (0x89u64 << 40)
        | (((tss_limit >> 16) & 0x0F) << 48)
        | (((tss_base >> 24) & 0xFF) << 56);
    let tss_high = (tss_base >> 32) & 0xFFFF_FFFF;

    [
        GDT_DESC_NULL,
        GDT_DESC_CODE64,
        GDT_DESC_DATA64,
        tss_low,
        tss_high,
    ]
}

/// Serializes the 64-bit guest GDT into 40 little-endian bytes for writing at [`GDT_GPA`].
pub fn build_guest_gdt_bytes() -> [u8; 40] {
    let entries = build_guest_gdt();
    let mut out = [0u8; 40];
    for (i, &desc) in entries.iter().enumerate() {
        out[i * 8..(i + 1) * 8].copy_from_slice(&desc.to_le_bytes());
    }
    out
}

/// Builds heap-allocated 4-level identity page tables mapping `0..4 GiB` with 2 MiB huge pages.
pub fn build_guest_identity_pt_4gib() -> GuestIdentityPt4G {
    let mut entries = alloc::vec![0u64; PT_PAGE_COUNT * PT_ENTRIES_PER_PAGE];

    let pdpt_gpa = PML4_GPA + 4096;
    entries[0] = pdpt_gpa | PTE_PRESENT | PTE_WRITABLE;

    for pd_i in 0..4usize {
        let pd_gpa = PML4_GPA + ((2 + pd_i) as u64) * 4096;
        entries[PT_ENTRIES_PER_PAGE + pd_i] = pd_gpa | PTE_PRESENT | PTE_WRITABLE;

        let pd_base_idx = (2 + pd_i) * PT_ENTRIES_PER_PAGE;
        for entry_i in 0..PT_ENTRIES_PER_PAGE {
            let phys = ((pd_i * PT_ENTRIES_PER_PAGE + entry_i) as u64) * HUGE_PAGE_2M;
            let mut flags = PTE_PRESENT | PTE_WRITABLE | PTE_HUGE;
            if phys >= VIRTIO_MMIO_START && phys < VIRTIO_MMIO_END {
                flags |= PTE_PWT | PTE_PCD;
            }
            entries[pd_base_idx + entry_i] = phys | flags;
        }
    }

    GuestIdentityPt4G {
        pml4_gpa: PML4_GPA,
        entries,
    }
}

/// Computes the highest 4 KiB-aligned guest physical address for an initramfs image.
///
/// Places the image below `ram_bytes.min(0x3000_0000)` while ensuring it stays at or above
/// `0x0200_0000` (32 MiB) when `ram_bytes >= 48 MiB`, or at or above [`KERNEL_LOAD_GPA`] otherwise.
pub fn compute_initrd_gpa(ram_bytes: u64, initrd_len: u64) -> Option<u64> {
    if initrd_len == 0 {
        return None;
    }
    let aligned_len = initrd_len.checked_add(4095)? & !4095;
    let top = ram_bytes.min(0x3000_0000) & !4095;
    let gpa = top.checked_sub(aligned_len)? & !4095;
    if ram_bytes >= 0x0300_0000 {
        if gpa < 0x0200_0000 {
            return None;
        }
    } else if gpa < KERNEL_LOAD_GPA {
        return None;
    }
    Some(gpa)
}

/// Returns the default Linux kernel command line for booting WMOS's Chrome MicroVM.
pub fn build_default_chrome_cmdline(ram_mib: u64) -> String {
    let clamped_mib = ram_mib.max(64);
    format!(
        "console=ttyS0,115200n8 earlycon=uart,io,0x3f8,115200n8 nokaslr noapic nolapic acpi=off pci=off tsc=reliable lpj=1000000 reboot=k panic=-1 iomem=relaxed mem={}M root=/dev/vda rw init=/sbin/wmos-chrome-init virtio_mmio.device=4K@0xd0000000:5 virtio_mmio.device=4K@0xd0001000:6 wmos_fb=0xe0000000 wmos_in=0xe1000000",
        clamped_mib
    )
}

/// Builds the WMOS v63 persistent session kernel command line.
///
/// Always boots via initramfs (`rdinit=/init`), appending `wmos_root=/dev/vda`
/// only when a streamed ext4 rootfs image is attached.
pub fn build_session_cmdline(ram_mib: u64, has_rootfs: bool) -> String {
    let clamped_mib = ram_mib.clamp(64, 2048);
    let mut cmdline = format!(
        "console=ttyS0,115200n8 earlycon=uart,io,0x3f8,115200n8 nokaslr noapic nolapic acpi=off pci=off tsc=reliable lpj=1000000 reboot=k panic=-1 iomem=relaxed mem={}M rdinit=/init virtio_mmio.device=4K@0xd0000000:5 virtio_mmio.device=4K@0xd0001000:6 wmos_fb=0xe0000000 wmos_in=0xe1000000",
        clamped_mib
    );
    if has_rootfs {
        cmdline.push_str(" wmos_root=/dev/vda");
    }
    cmdline
}

/// Self-tests `bzImage` parsing, E820 `boot_params` assembly, guest GDT, and 4 GiB identity paging.
pub fn linux_boot_selftest() -> bool {
    let setup_sects = 4u8;
    let payload_off = ((setup_sects as usize) + 1) * 512;
    let payload_len = 256usize;
    let mut img = alloc::vec![0u8; payload_off + payload_len];
    img[OFF_SETUP_SECTS] = setup_sects;
    write_u16_le(&mut img, OFF_BOOT_FLAG, LINUX_BOOT_SIG);
    write_u32_le(&mut img, OFF_HEADER_MAGIC, LINUX_BOOT_MAGIC);
    write_u16_le(&mut img, OFF_VERSION, 0x020F);
    img[OFF_LOADFLAGS] = LOADFLAG_LOADED_HIGH;
    write_u16_le(&mut img, OFF_VID_MODE, 0xFFFF);
    write_u32_le(&mut img, OFF_KERNEL_ALIGNMENT, 0x0020_0000);
    img[OFF_RELOCATABLE_KERNEL] = 1;
    write_u16_le(&mut img, OFF_XLOADFLAGS, XLF_KERNEL_64);
    write_u32_le(&mut img, OFF_CMDLINE_SIZE, 2048);
    write_u64_le(&mut img, OFF_PREF_ADDRESS, KERNEL_LOAD_GPA);
    write_u32_le(&mut img, OFF_INIT_SIZE, 0x0100_0000);
    for (i, b) in img[payload_off..].iter_mut().enumerate() {
        *b = (i & 0xFF) as u8;
    }

    let Ok(info) = parse_bzimage_header(&img) else {
        return false;
    };
    if info.setup_sects != 4
        || info.protocol_version != 0x020F
        || info.kernel_alignment != 0x0020_0000
        || info.relocatable_kernel != 1
        || info.cmdline_size != 2048
        || info.pref_address != KERNEL_LOAD_GPA
        || info.init_size != 0x0100_0000
        || info.payload_offset != payload_off
        || info.payload_len != payload_len
        || info.entry_64_offset != 0x200
    {
        return false;
    }

    // `setup_sects == 0` must default to 4 per Linux boot specification.
    let mut zero_sects = img.clone();
    zero_sects[OFF_SETUP_SECTS] = 0;
    let Ok(zs_info) = parse_bzimage_header(&zero_sects) else {
        return false;
    };
    if zs_info.setup_sects != 4 || zs_info.payload_offset != 2560 {
        return false;
    }

    // Malformed / truncated images must be rejected cleanly.
    if parse_bzimage_header(&img[..0x28F]).is_ok() {
        return false;
    }
    let mut bad_sig = img.clone();
    write_u16_le(&mut bad_sig, OFF_BOOT_FLAG, 0x1234);
    if parse_bzimage_header(&bad_sig).is_ok() {
        return false;
    }
    let mut bad_magic = img.clone();
    write_u32_le(&mut bad_magic, OFF_HEADER_MAGIC, 0xDEAD_BEEF);
    if parse_bzimage_header(&bad_magic).is_ok() {
        return false;
    }
    let mut old_proto = img.clone();
    write_u16_le(&mut old_proto, OFF_VERSION, 0x0204);
    if parse_bzimage_header(&old_proto).is_ok() {
        return false;
    }
    if parse_bzimage_header(&img[..payload_off]).is_ok() {
        return false;
    }

    let ram_size = 256u64 * 1024 * 1024;
    let initrd_size = 8u64 * 1024 * 1024;
    let cmdline = build_default_chrome_cmdline(256);
    if !cmdline.contains("console=ttyS0,115200n8")
        || !cmdline.contains("nokaslr")
        || !cmdline.contains("nolapic")
        || !cmdline.contains("tsc=reliable")
        || !cmdline.contains("lpj=1000000")
        || !cmdline.contains("reboot=k")
        || !cmdline.contains("panic=-1")
        || !cmdline.contains("iomem=relaxed")
        || !cmdline.contains("root=/dev/vda rw")
        || !cmdline.contains("virtio_mmio.device=4K@0xd0000000:5")
        || !cmdline.contains("virtio_mmio.device=4K@0xd0001000:6")
        || !cmdline.contains("wmos_fb=0xe0000000")
        || !cmdline.contains("wmos_in=0xe1000000")
        || !cmdline.contains("init=/sbin/wmos-chrome-init")
    {
        return false;
    }

    if compute_initrd_gpa(ram_size, 0).is_some()
        || compute_initrd_gpa(ram_size, initrd_size) != Some(ram_size - initrd_size)
        || compute_initrd_gpa(0x4000_0000, 0x0010_0001) != Some(0x3000_0000 - 0x0010_1000)
        || compute_initrd_gpa(0x0300_0000, 0x0140_0000).is_some()
        || compute_initrd_gpa(0x0200_0000, 0x0040_0000) != Some(0x01C0_0000)
    {
        return false;
    }

    let params = build_boot_params(ram_size, &cmdline, DEFAULT_INITRD_GPA, initrd_size, &img);
    if params[OFF_TYPE_OF_LOADER] != TYPE_OF_LOADER_UNDEFINED
        || (params[OFF_LOADFLAGS] & 0x81) != 0x81
        || read_u16_le(&params, OFF_VID_MODE) != Some(0)
        || read_u32_le(&params, OFF_CMD_LINE_PTR) != Some(CMDLINE_GPA as u32)
        || read_u32_le(&params, OFF_CMDLINE_SIZE).unwrap_or(0) < cmdline.len() as u32
        || read_u32_le(&params, OFF_RAMDISK_IMAGE) != Some(DEFAULT_INITRD_GPA as u32)
        || read_u32_le(&params, OFF_RAMDISK_SIZE) != Some(initrd_size as u32)
        || params[OFF_E820_ENTRIES] != 3
    {
        return false;
    }
    if read_e820_entry(&params, 0)
        != Some(E820Entry {
            addr: 0,
            size: LOW_MEM_END,
            typ: E820_RAM,
        })
        || read_e820_entry(&params, 1)
            != Some(E820Entry {
                addr: LOW_MEM_END,
                size: ISA_HOLE_END - LOW_MEM_END,
                typ: E820_RESERVED,
            })
        || read_e820_entry(&params, 2)
            != Some(E820Entry {
                addr: ISA_HOLE_END,
                size: ram_size - ISA_HOLE_END,
                typ: E820_RAM,
            })
    {
        return false;
    }

    let gdt = build_guest_gdt();
    if gdt[0] != 0
        || gdt[1] != GDT_DESC_CODE64
        || gdt[2] != GDT_DESC_DATA64
        || ((gdt[3] >> 40) & 0xFF) != 0x89
    {
        return false;
    }

    let pt = build_guest_identity_pt_4gib();
    if pt.pml4_gpa() != PML4_GPA
        || pt.page_count() != PT_PAGE_COUNT
        || pt.translate(0x0010_0000) != Some(0x0010_0000)
        || pt.translate(0xD000_0000) != Some(0xD000_0000)
        || pt.translate(0xE000_0000) != Some(0xE000_0000)
        || pt.translate(0xE100_0FFF) != Some(0xE100_0FFF)
        || pt.translate(0xFFFF_FFFF) != Some(0xFFFF_FFFF)
        || pt.translate(0x1_0000_0000).is_some()
    {
        return false;
    }

    crate::serial_println!("[wmos] linux_boot selftest ok bzimage=ok e820=ok pt4g=ok");
    true
}
