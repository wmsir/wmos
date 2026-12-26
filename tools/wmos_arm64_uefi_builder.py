#!/usr/bin/env python3
"""
WMOS v87.0.0 Native ARM64 UEFI Stub & Disk/ISO Builder.

Stdlib-only Python 3 tool producing:
  1. Standards-compliant PE32+ AArch64 EFI application (`EFI/BOOT/BOOTAA64.EFI`):
     - `Machine = 0xAA64` (ARM64), `Magic = 0x020B` (PE32+), `Subsystem = 10`
     - `SectionAlignment = 4096`, `NX_COMPAT = 0x0100`, strict W^X sections
     - Embedded `.sbat` section with valid UEFI Shim SBAT CSV metadata
     - Position-independent AArch64 machine-code stub (`efi_main`) that:
       * Prints UTF-16LE banner via `SystemTable->ConOut->OutputString`
       * Queries GOP framebuffer and FDT/DTB configuration table when present
       * Calls `BootServices->GetMemoryMap` + `ExitBootServices` (with retries)
       * Relocates embedded `kernel-aarch64` flat binary to `0x40080000`
       * Disables MMU/caches (`SCTLR_EL1.M/C/I=0`), flushes TLB & I-cache
       * Passes pointer to `WMUEFI64` handoff struct in `x0` and branches to `0x40080000`
  2. GPT + FAT32 EFI System Partition raw disk image (`wmos-arm64.img`) containing:
     - `EFI/BOOT/BOOTAA64.EFI`
     - `WMOS/KERNEL_AA64.ELF`
     - `WMOS/MANIFEST.JSON`
  3. El Torito UEFI (`Platform ID = 0xEF`, No Emulation) bootable ISO (`wmos-arm64.iso`)
     wrapping the exact FAT32 ESP partition image.

Usage:
  python3 tools/wmos_arm64_uefi_builder.py \\
    --kernel-bin target/aarch64-unknown-none/release/kernel.bin \\
    --kernel-elf target/aarch64-unknown-none/release/wmos-kernel-aarch64 \\
    --out-img dist/wmos-arm64.img \\
    --out-iso dist/wmos-arm64.iso
  python3 tools/wmos_arm64_uefi_builder.py --self-test
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import struct
import sys
import tempfile
import uuid
import zlib
from typing import Dict, List, Optional, Tuple


# ---------------------------------------------------------------------------
# Constants
# ---------------------------------------------------------------------------

WMOS_VERSION = "87.0.0"
KERNEL_LOAD_ADDR = 0x4008_0000
DEFAULT_BANNER = (
    "[wmos-arm64-uefi] BOOTAA64.EFI Stub OK -> Jumping 0x40080000\r\n"
)

# Handoff struct contract (must match kernel-aarch64/src/uefi_boot.rs)
WMUEFI64_MAGIC = b"WMUEFI64"
WMUEFI64_VERSION = 1
WMUEFI64_FLAG_HAS_GOP = 1 << 0
WMUEFI64_FLAG_HAS_DTB = 1 << 1
WMUEFI64_FLAG_HAS_MEMMAP = 1 << 2
WMUEFI64_STRUCT_SIZE = 80

# PE32+ / COFF constants
IMAGE_DOS_SIGNATURE = 0x5A4D
IMAGE_NT_SIGNATURE = b"PE\x00\x00"
IMAGE_FILE_MACHINE_ARM64 = 0xAA64
IMAGE_NT_OPTIONAL_HDR64_MAGIC = 0x020B
IMAGE_SUBSYSTEM_EFI_APPLICATION = 10
IMAGE_DLLCHARACTERISTICS_NX_COMPAT = 0x0100
IMAGE_FILE_EXECUTABLE_IMAGE = 0x0002
IMAGE_FILE_DEBUG_STRIPPED = 0x0200
IMAGE_SCN_CNT_CODE = 0x0000_0020
IMAGE_SCN_CNT_INITIALIZED_DATA = 0x0000_0040
IMAGE_SCN_MEM_EXECUTE = 0x2000_0000
IMAGE_SCN_MEM_READ = 0x4000_0000
IMAGE_SCN_MEM_WRITE = 0x8000_0000
SECTION_ALIGNMENT = 0x1000
FILE_ALIGNMENT = 0x0200
PE_HEADER_OFFSET = 0x80
TEXT_RVA = 0x1000

# Default SBAT metadata (UEFI Shim SBAT v1)
SBAT_CSV = (
    "sbat,1,SBAT Version,sbat,1,https://github.com/rhboot/shim/blob/main/SBAT.md\n"
    f"wmos.arm64,1,WMOS Project,wmos,{WMOS_VERSION},https://wmos.dev/security/sbat\n"
).encode("ascii") + b"\x00"

# UEFI protocol/table GUIDs (mixed-endian binary layout per UEFI Spec)
EFI_GOP_GUID = uuid.UUID("9042a9de-23dc-4a38-96fb-7aded080516a").bytes_le
EFI_DTB_TABLE_GUID = uuid.UUID("b1b621d5-f19c-41a5-830b-d9152c69aae0").bytes_le
GPT_ESP_TYPE_GUID = uuid.UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b").bytes_le
GPT_DISK_GUID = uuid.UUID("574d4f53-3836-4152-4d36-345545464901").bytes_le
GPT_ESP_PART_GUID = uuid.UUID("574d4f53-3836-4152-4d36-345545464902").bytes_le

# Minimal dummy AArch64 kernel (`wfi; b .-4`) used when no kernel bin is supplied
DUMMY_AARCH64_KERNEL = struct.pack("<II", 0xD503_207F, 0x17FF_FFFF)

# Memory map buffer reserved in .data of BOOTAA64.EFI
MEMMAP_BUF_SIZE = 16384

# GPT / FAT32 / ISO geometry
SECTOR_SIZE = 512
ISO_SECTOR_SIZE = 2048
ESP_START_LBA = 2048
MIN_DISK_MIB = 48
GPT_ENTRY_COUNT = 128
GPT_ENTRY_SIZE = 128
GPT_ARRAY_SECTORS = (GPT_ENTRY_COUNT * GPT_ENTRY_SIZE) // SECTOR_SIZE  # 32
FAT32_RESERVED_SECTORS = 32
FAT32_NUM_FATS = 2
FAT32_MIN_CLUSTERS = 65525


def _align_up(value: int, alignment: int) -> int:
    return (value + alignment - 1) & ~(alignment - 1)


def _pe_checksum(data: bytes, checksum_offset: int) -> int:
    """Computes standard PE/COFF 16-bit carry-folded checksum + file length."""
    buf = bytearray(data)
    if len(buf) % 2 == 1:
        buf.append(0)
    total = 0
    for off in range(0, len(buf), 2):
        if off == checksum_offset or off == checksum_offset + 2:
            continue
        word = buf[off] | (buf[off + 1] << 8)
        total += word
        total = (total & 0xFFFF) + (total >> 16)
    total = (total & 0xFFFF) + (total >> 16)
    return (total + len(data)) & 0xFFFF_FFFF


# ---------------------------------------------------------------------------
# 1. Minimal Position-Independent AArch64 Assembler
# ---------------------------------------------------------------------------


class AArch64Asm:
    """Encodes a verified subset of AArch64 instructions with label fixups."""

    COND_EQ = 0
    COND_NE = 1
    COND_HS = 2
    COND_LO = 3
    COND_HI = 8
    COND_LS = 9

    def __init__(self, base_rva: int = TEXT_RVA) -> None:
        self.base_rva = base_rva
        self.words: List[int] = []
        self.labels: Dict[str, int] = {}
        self.fixups: List[Tuple[int, str, str, int]] = []

    @property
    def pos(self) -> int:
        return self.base_rva + len(self.words) * 4

    def label(self, name: str) -> None:
        if name in self.labels:
            raise ValueError(f"Duplicate label: {name}")
        self.labels[name] = self.pos

    def emit(self, word: int) -> int:
        idx = len(self.words)
        self.words.append(word & 0xFFFF_FFFF)
        return idx

    def nop(self) -> None:
        self.emit(0xD503_201F)

    def ret(self) -> None:
        self.emit(0xD65F_03C0)

    def br(self, rn: int) -> None:
        self.emit(0xD61F_0000 | (rn << 5))

    def blr(self, rn: int) -> None:
        self.emit(0xD63F_0000 | (rn << 5))

    def mov_reg(self, rd: int, rm: int) -> None:
        # ORR Xd, XZR, Xm
        self.emit(0xAA00_03E0 | (rm << 16) | rd)

    def movz(self, rd: int, imm16: int, shift: int = 0) -> None:
        hw = shift // 16
        assert 0 <= hw <= 3 and 0 <= imm16 <= 0xFFFF
        self.emit(0xD280_0000 | (hw << 21) | (imm16 << 5) | rd)

    def movk(self, rd: int, imm16: int, shift: int = 0) -> None:
        hw = shift // 16
        assert 0 <= hw <= 3 and 0 <= imm16 <= 0xFFFF
        self.emit(0xF280_0000 | (hw << 21) | (imm16 << 5) | rd)

    def mov_imm64(self, rd: int, value: int) -> None:
        value &= 0xFFFF_FFFF_FFFF_FFFF
        chunks = [(value >> (i * 16)) & 0xFFFF for i in range(4)]
        first = next((i for i, c in enumerate(chunks) if c != 0), 0)
        self.movz(rd, chunks[first], first * 16)
        for i in range(first + 1, 4):
            if chunks[i] != 0:
                self.movk(rd, chunks[i], i * 16)

    def add_imm(self, rd: int, rn: int, imm12: int) -> None:
        assert 0 <= imm12 <= 0xFFF
        self.emit(0x9100_0000 | (imm12 << 10) | (rn << 5) | rd)

    def sub_imm(self, rd: int, rn: int, imm12: int) -> None:
        assert 0 <= imm12 <= 0xFFF
        self.emit(0xD100_0000 | (imm12 << 10) | (rn << 5) | rd)

    def subs_imm(self, rd: int, rn: int, imm12: int) -> None:
        assert 0 <= imm12 <= 0xFFF
        self.emit(0xF100_0000 | (imm12 << 10) | (rn << 5) | rd)

    def add_reg(self, rd: int, rn: int, rm: int) -> None:
        self.emit(0x8B00_0000 | (rm << 16) | (rn << 5) | rd)

    def cmp_reg(self, rn: int, rm: int) -> None:
        self.emit(0xEB00_001F | (rm << 16) | (rn << 5))

    def cmp_imm(self, rn: int, imm12: int) -> None:
        assert 0 <= imm12 <= 0xFFF
        self.emit(0xF100_001F | (imm12 << 10) | (rn << 5))

    def lsl_imm(self, rd: int, rn: int, shift: int) -> None:
        # UBFM Xd, Xn, #(-shift mod 64), #(63 - shift)
        assert 0 < shift < 64
        immr = (-shift) & 63
        imms = 63 - shift
        self.emit(0xD340_0000 | (1 << 22) | (immr << 16) | (imms << 10) | (rn << 5) | rd)

    def bic_reg(self, rd: int, rn: int, rm: int) -> None:
        self.emit(0x8A20_0000 | (rm << 16) | (rn << 5) | rd)

    def orr_reg(self, rd: int, rn: int, rm: int) -> None:
        self.emit(0xAA00_0000 | (rm << 16) | (rn << 5) | rd)

    def ldr64(self, rt: int, rn: int, offset: int = 0) -> None:
        assert offset >= 0 and offset % 8 == 0 and (offset // 8) <= 0xFFF
        self.emit(0xF940_0000 | ((offset // 8) << 10) | (rn << 5) | rt)

    def str64(self, rt: int, rn: int, offset: int = 0) -> None:
        assert offset >= 0 and offset % 8 == 0 and (offset // 8) <= 0xFFF
        self.emit(0xF900_0000 | ((offset // 8) << 10) | (rn << 5) | rt)

    def ldr32(self, rt: int, rn: int, offset: int = 0) -> None:
        assert offset >= 0 and offset % 4 == 0 and (offset // 4) <= 0xFFF
        self.emit(0xB940_0000 | ((offset // 4) << 10) | (rn << 5) | rt)

    def str32(self, rt: int, rn: int, offset: int = 0) -> None:
        assert offset >= 0 and offset % 4 == 0 and (offset // 4) <= 0xFFF
        self.emit(0xB900_0000 | ((offset // 4) << 10) | (rn << 5) | rt)

    def ldr64_post(self, rt: int, rn: int, imm9: int) -> None:
        assert -256 <= imm9 <= 255
        self.emit(0xF840_0400 | ((imm9 & 0x1FF) << 12) | (rn << 5) | rt)

    def str64_post(self, rt: int, rn: int, imm9: int) -> None:
        assert -256 <= imm9 <= 255
        self.emit(0xF800_0400 | ((imm9 & 0x1FF) << 12) | (rn << 5) | rt)

    def ldrb_pre(self, rt: int, rn: int, imm9: int) -> None:
        assert -256 <= imm9 <= 255
        self.emit(0x3840_0C00 | ((imm9 & 0x1FF) << 12) | (rn << 5) | rt)

    def strb_pre(self, rt: int, rn: int, imm9: int) -> None:
        assert -256 <= imm9 <= 255
        self.emit(0x3800_0C00 | ((imm9 & 0x1FF) << 12) | (rn << 5) | rt)

    def ldrb_post(self, rt: int, rn: int, imm9: int) -> None:
        assert -256 <= imm9 <= 255
        self.emit(0x3840_0400 | ((imm9 & 0x1FF) << 12) | (rn << 5) | rt)

    def strb_post(self, rt: int, rn: int, imm9: int) -> None:
        assert -256 <= imm9 <= 255
        self.emit(0x3800_0400 | ((imm9 & 0x1FF) << 12) | (rn << 5) | rt)

    def stp_pre(self, rt1: int, rt2: int, rn: int, offset: int) -> None:
        assert -512 <= offset <= 504 and offset % 8 == 0
        imm7 = (offset // 8) & 0x7F
        self.emit(0xA980_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt1)

    def ldp_post(self, rt1: int, rt2: int, rn: int, offset: int) -> None:
        assert -512 <= offset <= 504 and offset % 8 == 0
        imm7 = (offset // 8) & 0x7F
        self.emit(0xA8C0_0000 | (imm7 << 15) | (rt2 << 10) | (rn << 5) | rt1)

    def adrp_add_rva(self, rd: int, target_rva: int) -> None:
        """PIC address load for any 4 KiB-section-preserving RVA within +-4 GiB."""
        pc_page = self.pos & ~0xFFF
        target_page = target_rva & ~0xFFF
        imm_pages = (target_page - pc_page) >> 12
        if not (-(1 << 20) <= imm_pages < (1 << 20)):
            raise ValueError(f"adrp out of range: {imm_pages}")
        immlo = imm_pages & 0x3
        immhi = (imm_pages >> 2) & 0x7_FFFF
        self.emit(0x9000_0000 | (immlo << 29) | (immhi << 5) | rd)
        self.add_imm(rd, rd, target_rva & 0xFFF)

    def b(self, target_label: str) -> None:
        idx = self.emit(0x1400_0000)
        self.fixups.append((idx, "b", target_label, 0))

    def b_cond(self, cond: int, target_label: str) -> None:
        idx = self.emit(0x5400_0000 | (cond & 0xF))
        self.fixups.append((idx, "b_cond", target_label, cond & 0xF))

    def cbz(self, rt: int, target_label: str) -> None:
        idx = self.emit(0xB400_0000 | rt)
        self.fixups.append((idx, "cbz", target_label, rt))

    def cbnz(self, rt: int, target_label: str) -> None:
        idx = self.emit(0xB500_0000 | rt)
        self.fixups.append((idx, "cbz", target_label, rt))

    def mrs_sctlr_el1(self, rt: int) -> None:
        self.emit(0xD538_1000 | rt)

    def msr_sctlr_el1(self, rt: int) -> None:
        self.emit(0xD518_1000 | rt)

    def tlbi_vmalle1(self) -> None:
        self.emit(0xD508_871F)

    def ic_iallu(self) -> None:
        self.emit(0xD508_751F)

    def dsb_sy(self) -> None:
        self.emit(0xD503_3F9F)

    def isb(self) -> None:
        self.emit(0xD503_3FDF)

    def finalize(self) -> bytes:
        for idx, kind, target_label, _extra in self.fixups:
            if target_label not in self.labels:
                raise ValueError(f"Undefined label: {target_label}")
            pc = self.base_rva + idx * 4
            target = self.labels[target_label]
            diff = target - pc
            assert diff % 4 == 0
            imm_words = diff >> 2
            if kind == "b":
                assert -(1 << 25) <= imm_words < (1 << 25)
                self.words[idx] |= imm_words & 0x03FF_FFFF
            elif kind in ("b_cond", "cbz"):
                assert -(1 << 18) <= imm_words < (1 << 18)
                self.words[idx] |= (imm_words & 0x7_FFFF) << 5
            else:
                raise ValueError(f"Unknown fixup kind: {kind}")
        return struct.pack(f"<{len(self.words)}I", *self.words)


# ---------------------------------------------------------------------------
# 2. PE32+ BOOTAA64.EFI Stub Builder
# ---------------------------------------------------------------------------


def build_bootaa64_efi(
    kernel_payload: bytes,
    banner: str = DEFAULT_BANNER,
) -> bytes:
    """Builds a standards-compliant PE32+ AArch64 EFI stub (`BOOTAA64.EFI`)."""
    # Reserve 1 page for .text (code is ~420 bytes)
    text_vsize = 0x1000
    data_rva = TEXT_RVA + text_vsize

    # Construct .data layout (all offsets 8/16-byte aligned)
    data = bytearray()

    def alloc_data(raw: bytes, align: int = 8) -> int:
        pad = _align_up(len(data), align) - len(data)
        data.extend(b"\x00" * pad)
        rva = data_rva + len(data)
        data.extend(raw)
        return rva

    bootinfo_init = bytearray(WMUEFI64_STRUCT_SIZE)
    bootinfo_init[0:8] = WMUEFI64_MAGIC
    struct.pack_into("<II", bootinfo_init, 8, WMUEFI64_VERSION, 0)
    bootinfo_rva = alloc_data(bytes(bootinfo_init), 16)

    gop_guid_rva = alloc_data(EFI_GOP_GUID, 8)
    dtb_guid_rva = alloc_data(EFI_DTB_TABLE_GUID, 8)

    # Scratch slots for UEFI calls
    slots_rva = alloc_data(b"\x00" * 64, 8)
    slot_memmap_size = slots_rva + 0
    slot_map_key = slots_rva + 8
    slot_desc_size = slots_rva + 16
    slot_desc_ver = slots_rva + 24
    slot_gop_iface = slots_rva + 32

    payload_size_rva = alloc_data(struct.pack("<Q", len(kernel_payload)), 8)

    banner_u16 = (banner + "\x00").encode("utf-16le")
    banner_rva = alloc_data(banner_u16, 4)

    memmap_buf_rva = alloc_data(b"\x00" * MEMMAP_BUF_SIZE, 16)
    payload_rva = alloc_data(kernel_payload, 16)

    # Assemble AArch64 efi_main(x0=ImageHandle, x1=SystemTable)
    a = AArch64Asm(base_rva=TEXT_RVA)
    a.label("efi_main")
    a.stp_pre(29, 30, 31, -80)
    a.mov_reg(29, 31)
    a.stp_pre(19, 20, 31, -16)
    a.stp_pre(21, 22, 31, -16)
    a.stp_pre(23, 24, 31, -16)

    # Save ImageHandle (x19), SystemTable (x20), BootServices (x21)
    a.mov_reg(19, 0)
    a.mov_reg(20, 1)
    a.movz(21, 0)
    a.cbz(20, "after_uefi_calls")

    # ConOut->OutputString(ConOut, banner)
    a.ldr64(0, 20, 0x40)  # x0 = SystemTable->ConOut
    a.cbz(0, "skip_banner")
    a.ldr64(8, 0, 0x08)  # x8 = ConOut->OutputString
    a.cbz(8, "skip_banner")
    a.adrp_add_rva(1, banner_rva)
    a.blr(8)
    a.label("skip_banner")

    # Reset bootinfo header (magic, version=1, flags=0)
    a.adrp_add_rva(22, bootinfo_rva)
    a.ldr64(21, 20, 0x60)  # x21 = SystemTable->BootServices
    a.movz(23, 0)  # x23 = accumulated flags

    # Probe GOP via BootServices->LocateProtocol(&EFI_GOP_GUID, NULL, &slot_gop_iface)
    a.cbz(21, "skip_gop")
    a.ldr64(8, 21, 0x140)  # x8 = BootServices->LocateProtocol
    a.cbz(8, "skip_gop")
    a.adrp_add_rva(0, gop_guid_rva)
    a.movz(1, 0)
    a.adrp_add_rva(2, slot_gop_iface)
    a.str64(1, 2, 0)
    a.blr(8)
    a.cbnz(0, "skip_gop")
    a.adrp_add_rva(9, slot_gop_iface)
    a.ldr64(9, 9, 0)  # x9 = gop
    a.cbz(9, "skip_gop")
    a.ldr64(10, 9, 0x18)  # x10 = gop->Mode
    a.cbz(10, "skip_gop")
    a.ldr64(11, 10, 0x18)  # FrameBufferBase
    a.str64(11, 22, 0x38)  # bootinfo.fb_base
    a.ldr64(12, 10, 0x08)  # gop->Mode->Info
    a.cbz(12, "skip_gop")
    a.ldr32(13, 12, 0x04)  # HorizontalResolution
    a.str32(13, 22, 0x40)  # bootinfo.fb_width
    a.ldr32(13, 12, 0x08)  # VerticalResolution
    a.str32(13, 22, 0x44)  # bootinfo.fb_height
    a.ldr32(13, 12, 0x20)  # PixelsPerScanLine
    a.lsl_imm(13, 13, 2)  # pitch = pixels_per_scanline * 4
    a.str32(13, 22, 0x48)  # bootinfo.fb_pitch
    a.movz(14, WMUEFI64_FLAG_HAS_GOP)
    a.orr_reg(23, 23, 14)
    a.label("skip_gop")

    # Probe ConfigurationTable for EFI_DTB_TABLE_GUID
    a.ldr64(9, 20, 0x68)  # NumberOfTableEntries
    a.ldr64(10, 20, 0x70)  # ConfigurationTable ptr
    a.cbz(9, "dtb_done")
    a.cbz(10, "dtb_done")
    a.adrp_add_rva(11, dtb_guid_rva)
    a.ldr64(12, 11, 0)
    a.ldr64(13, 11, 8)
    a.label("dtb_loop")
    a.ldr64(14, 10, 0)
    a.cmp_reg(14, 12)
    a.b_cond(AArch64Asm.COND_NE, "dtb_next")
    a.ldr64(14, 10, 8)
    a.cmp_reg(14, 13)
    a.b_cond(AArch64Asm.COND_NE, "dtb_next")
    a.ldr64(15, 10, 16)  # VendorTable (DTB pointer)
    a.str64(15, 22, 0x30)  # bootinfo.dtb_ptr
    a.movz(14, WMUEFI64_FLAG_HAS_DTB)
    a.orr_reg(23, 23, 14)
    a.b("dtb_done")
    a.label("dtb_next")
    a.add_imm(10, 10, 24)
    a.subs_imm(9, 9, 1)
    a.b_cond(AArch64Asm.COND_NE, "dtb_loop")
    a.label("dtb_done")

    # GetMemoryMap + ExitBootServices retry loop (up to 4 attempts)
    a.cbz(21, "store_flags")
    a.movz(24, 4)  # retries
    a.label("exit_retry")
    a.adrp_add_rva(0, slot_memmap_size)
    a.movz(9, MEMMAP_BUF_SIZE)
    a.str64(9, 0, 0)
    a.adrp_add_rva(1, memmap_buf_rva)
    a.adrp_add_rva(2, slot_map_key)
    a.adrp_add_rva(3, slot_desc_size)
    a.adrp_add_rva(4, slot_desc_ver)
    a.ldr64(8, 21, 0x38)  # BootServices->GetMemoryMap
    a.cbz(8, "store_flags")
    a.blr(8)
    a.cbnz(0, "exit_retry_dec")

    # Record memory map metadata into bootinfo
    a.adrp_add_rva(9, memmap_buf_rva)
    a.str64(9, 22, 0x10)  # memmap_ptr
    a.adrp_add_rva(9, slot_memmap_size)
    a.ldr64(9, 9, 0)
    a.str64(9, 22, 0x18)  # memmap_size
    a.adrp_add_rva(9, slot_desc_size)
    a.ldr64(9, 9, 0)
    a.str64(9, 22, 0x20)  # memmap_desc_size
    a.adrp_add_rva(9, slot_desc_ver)
    a.ldr32(9, 9, 0)
    a.str32(9, 22, 0x28)  # memmap_desc_version
    a.movz(14, WMUEFI64_FLAG_HAS_MEMMAP)
    a.orr_reg(23, 23, 14)

    # Attempt ExitBootServices(ImageHandle, MapKey)
    a.mov_reg(0, 19)
    a.adrp_add_rva(1, slot_map_key)
    a.ldr64(1, 1, 0)
    a.ldr64(8, 21, 0xE8)  # BootServices->ExitBootServices
    a.cbz(8, "store_flags")
    a.blr(8)
    a.cbz(0, "store_flags")

    a.label("exit_retry_dec")
    a.subs_imm(24, 24, 1)
    a.b_cond(AArch64Asm.COND_NE, "exit_retry")

    a.label("store_flags")
    a.str32(23, 22, 0x0C)  # bootinfo.flags

    a.label("after_uefi_calls")
    # Relocate embedded kernel-aarch64 flat binary to 0x40080000
    a.adrp_add_rva(10, payload_rva)
    a.adrp_add_rva(11, payload_size_rva)
    a.ldr64(11, 11, 0)
    a.mov_imm64(12, KERNEL_LOAD_ADDR)
    a.cbz(11, "copy_done")
    a.cmp_reg(10, 12)
    a.b_cond(AArch64Asm.COND_EQ, "copy_done")
    a.b_cond(AArch64Asm.COND_HI, "copy_fwd")

    # Check overlap when src < dst: if src + size > dst, copy backwards
    a.add_reg(13, 10, 11)
    a.cmp_reg(13, 12)
    a.b_cond(AArch64Asm.COND_HI, "copy_bwd")

    # Forward byte copy (handles arbitrary size safely)
    a.label("copy_fwd")
    a.add_reg(13, 10, 11)
    a.label("copy_fwd_loop")
    a.cmp_reg(10, 13)
    a.b_cond(AArch64Asm.COND_HS, "copy_done")
    a.ldrb_post(14, 10, 1)
    a.strb_post(14, 12, 1)
    a.b("copy_fwd_loop")

    # Backward byte copy
    a.label("copy_bwd")
    a.add_reg(10, 10, 11)
    a.add_reg(12, 12, 11)
    a.label("copy_bwd_loop")
    a.cbz(11, "copy_done")
    a.ldrb_pre(14, 10, -1)
    a.strb_pre(14, 12, -1)
    a.subs_imm(11, 11, 1)
    a.b("copy_bwd_loop")

    a.label("copy_done")
    # Disable MMU and L1 caches (SCTLR_EL1.M=0, C=0, I=0), flush TLB & I-cache
    a.mrs_sctlr_el1(9)
    a.movz(10, 0x1005)  # bit 0 (M) | bit 2 (C) | bit 12 (I)
    a.bic_reg(9, 9, 10)
    a.dsb_sy()
    a.msr_sctlr_el1(9)
    a.isb()
    a.tlbi_vmalle1()
    a.ic_iallu()
    a.dsb_sy()
    a.isb()

    # Pass WMUEFI64 bootinfo pointer in x0 and jump to kernel at 0x40080000
    a.adrp_add_rva(0, bootinfo_rva)
    a.mov_imm64(16, KERNEL_LOAD_ADDR)
    a.br(16)

    text_code = a.finalize()
    assert len(text_code) <= text_vsize
    text_raw = text_code + b"\x00" * (_align_up(len(text_code), FILE_ALIGNMENT) - len(text_code))

    # Align .data and .sbat sections
    data_vsize = len(data)
    data_raw = bytes(data) + b"\x00" * (_align_up(len(data), FILE_ALIGNMENT) - len(data))

    sbat_rva = data_rva + _align_up(data_vsize, SECTION_ALIGNMENT)
    sbat_vsize = len(SBAT_CSV)
    sbat_raw = SBAT_CSV + b"\x00" * (_align_up(len(SBAT_CSV), FILE_ALIGNMENT) - len(SBAT_CSV))

    size_of_headers = FILE_ALIGNMENT  # 0x200
    text_file_off = size_of_headers
    data_file_off = text_file_off + len(text_raw)
    sbat_file_off = data_file_off + len(data_raw)
    size_of_image = sbat_rva + _align_up(sbat_vsize, SECTION_ALIGNMENT)

    # DOS header (128 bytes)
    dos = bytearray(PE_HEADER_OFFSET)
    struct.pack_into("<H", dos, 0, IMAGE_DOS_SIGNATURE)
    struct.pack_into("<I", dos, 0x3C, PE_HEADER_OFFSET)
    dos[0x40:0x4E] = b"WMOS ARM64 EFI"

    # COFF File Header (20 bytes)
    coff = struct.pack(
        "<HHIIIHH",
        IMAGE_FILE_MACHINE_ARM64,
        3,  # NumberOfSections
        0,  # TimeDateStamp (reproducible)
        0,  # PointerToSymbolTable
        0,  # NumberOfSymbols
        240,  # SizeOfOptionalHeader (PE32+)
        IMAGE_FILE_EXECUTABLE_IMAGE | IMAGE_FILE_DEBUG_STRIPPED,
    )

    # PE32+ Optional Header (240 bytes)
    opt = bytearray(240)
    struct.pack_into("<HBB", opt, 0, IMAGE_NT_OPTIONAL_HDR64_MAGIC, 14, 0)
    struct.pack_into("<III", opt, 4, len(text_raw), len(data_raw) + len(sbat_raw), 0)
    struct.pack_into("<II", opt, 16, TEXT_RVA, TEXT_RVA)
    struct.pack_into("<QII", opt, 24, 0, SECTION_ALIGNMENT, FILE_ALIGNMENT)
    struct.pack_into("<HHHHHH", opt, 40, 0, 0, 86, 0, 0, 0)
    struct.pack_into("<IIII", opt, 56, size_of_image, size_of_headers, 0, 0)
    struct.pack_into("<HH", opt, 68, IMAGE_SUBSYSTEM_EFI_APPLICATION, IMAGE_DLLCHARACTERISTICS_NX_COMPAT)
    struct.pack_into("<QQQQ", opt, 72, 0x10_0000, 0x1_0000, 0x10_0000, 0x1_0000)
    struct.pack_into("<II", opt, 104, 0, 16)  # LoaderFlags, NumberOfRvaAndSizes

    def sec_hdr(name: bytes, vsize: int, rva: int, raw_size: int, raw_off: int, chars: int) -> bytes:
        return struct.pack(
            "<8sIIIIIIHHI",
            name.ljust(8, b"\x00"),
            vsize,
            rva,
            raw_size,
            raw_off,
            0,
            0,
            0,
            0,
            chars,
        )

    sec_table = (
        sec_hdr(
            b".text",
            len(text_code),
            TEXT_RVA,
            len(text_raw),
            text_file_off,
            IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_EXECUTE | IMAGE_SCN_MEM_READ,
        )
        + sec_hdr(
            b".data",
            data_vsize,
            data_rva,
            len(data_raw),
            data_file_off,
            IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_WRITE,
        )
        + sec_hdr(
            b".sbat",
            sbat_vsize,
            sbat_rva,
            len(sbat_raw),
            sbat_file_off,
            IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ,
        )
    )

    headers = bytes(dos) + IMAGE_NT_SIGNATURE + coff + bytes(opt) + sec_table
    assert len(headers) == size_of_headers

    image = bytearray(headers + text_raw + data_raw + sbat_raw)
    checksum_offset = PE_HEADER_OFFSET + 4 + 20 + 64
    struct.pack_into("<I", image, checksum_offset, _pe_checksum(image, checksum_offset))
    return bytes(image)


# ---------------------------------------------------------------------------
# 3. FAT32 ESP Builder (with valid VFAT LFN entries)
# ---------------------------------------------------------------------------


def _sfn_checksum(sfn11: bytes) -> int:
    chk = 0
    for b in sfn11:
        chk = (((chk & 1) << 7) | (chk >> 1)) + b
        chk &= 0xFF
    return chk


def _make_sfn_bytes(name: str, existing: set[bytes]) -> bytes:
    """Builds an 11-byte FAT 8.3 short filename entry."""
    upper = name.upper()
    if "." in upper:
        stem, ext = upper.rsplit(".", 1)
    else:
        stem, ext = upper, ""
    stem_clean = "".join(c for c in stem if c.isalnum() or c in "_-")
    ext_clean = "".join(c for c in ext if c.isalnum() or c in "_-")[:3]
    if len(stem_clean) <= 8 and len(ext_clean) <= 3 and stem_clean == stem and ext_clean == ext:
        cand = stem_clean.ljust(8).encode("ascii") + ext_clean.ljust(3).encode("ascii")
        if cand not in existing:
            return cand
    for idx in range(1, 1000):
        suffix = f"~{idx}"
        base = (stem_clean[: 8 - len(suffix)] + suffix).ljust(8)
        cand = base.encode("ascii") + ext_clean.ljust(3).encode("ascii")
        if cand not in existing:
            return cand
    raise RuntimeError(f"Could not allocate SFN for {name}")


def _needs_lfn(name: str) -> bool:
    if "." in name:
        stem, ext = name.rsplit(".", 1)
    else:
        stem, ext = name, ""
    return (
        len(stem) > 8
        or len(ext) > 3
        or name != name.upper()
        or any(not (c.isalnum() or c in "_-") for c in stem + ext)
    )


def _lfn_entries(long_name: str, sfn11: bytes) -> bytes:
    chk = _sfn_checksum(sfn11)
    u16 = (long_name + "\x00").encode("utf-16le")
    chars_needed = len(u16) // 2
    entry_count = (chars_needed + 12) // 13
    padded = u16 + b"\xFF\xFF" * (entry_count * 13 - chars_needed)
    out = bytearray()
    for seq in range(entry_count, 0, -1):
        chunk = padded[(seq - 1) * 26 : seq * 26]
        ordinal = seq | (0x40 if seq == entry_count else 0)
        entry = bytearray(32)
        entry[0] = ordinal
        entry[1:11] = chunk[0:10]
        entry[11] = 0x0F  # ATTR_LONG_NAME
        entry[12] = 0
        entry[13] = chk
        entry[14:26] = chunk[10:22]
        entry[26:28] = b"\x00\x00"
        entry[28:32] = chunk[22:26]
        out.extend(entry)
    return bytes(out)


def _dir_entry(sfn11: bytes, attr: int, cluster: int, size: int) -> bytes:
    return struct.pack(
        "<11sBBBHHHHHHHI",
        sfn11,
        attr,
        0,  # nt_res
        0,  # crt_time_tenth
        0,  # crt_time
        0x5A21,  # crt_date (2025-01-01, reproducible)
        0x5A21,  # lst_acc_date
        (cluster >> 16) & 0xFFFF,
        0,  # wrt_time
        0x5A21,  # wrt_date
        cluster & 0xFFFF,
        size,
    )


def build_fat32_esp(files: Dict[str, bytes], esp_sectors: int) -> bytes:
    """Builds a FAT32 EFI System Partition image with 1 sector/cluster."""
    fat_size = (esp_sectors - FAT32_RESERVED_SECTORS + 127) // 128
    # Iteratively tighten fat_size for 1 sector/cluster
    while True:
        data_sectors = esp_sectors - FAT32_RESERVED_SECTORS - FAT32_NUM_FATS * fat_size
        needed_fat = _align_up((data_sectors + 2) * 4, SECTOR_SIZE) // SECTOR_SIZE
        if needed_fat == fat_size:
            break
        fat_size = needed_fat
    total_clusters = esp_sectors - FAT32_RESERVED_SECTORS - FAT32_NUM_FATS * fat_size
    if total_clusters < FAT32_MIN_CLUSTERS:
        raise ValueError(
            f"FAT32 ESP too small: {total_clusters} clusters < {FAT32_MIN_CLUSTERS}"
        )

    img = bytearray(esp_sectors * SECTOR_SIZE)
    fat = [0] * (fat_size * SECTOR_SIZE // 4)
    fat[0] = 0x0FFF_FFF8
    fat[1] = 0x0FFF_FFFF
    next_cluster = 2

    def alloc_cluster_chain(data: bytes) -> int:
        nonlocal next_cluster
        if len(data) == 0:
            return 0
        count = max(1, (len(data) + SECTOR_SIZE - 1) // SECTOR_SIZE)
        start = next_cluster
        for i in range(count):
            c = start + i
            fat[c] = (c + 1) if i + 1 < count else 0x0FFF_FFFF
            raw = data[i * SECTOR_SIZE : (i + 1) * SECTOR_SIZE]
            off = (FAT32_RESERVED_SECTORS + FAT32_NUM_FATS * fat_size + (c - 2)) * SECTOR_SIZE
            img[off : off + len(raw)] = raw
        next_cluster += count
        return start

    def write_cluster(cluster: int, data: bytes) -> None:
        assert len(data) <= SECTOR_SIZE
        off = (FAT32_RESERVED_SECTORS + FAT32_NUM_FATS * fat_size + (cluster - 2)) * SECTOR_SIZE
        img[off : off + len(data)] = data

    # Build directory tree
    root_cluster = next_cluster
    fat[root_cluster] = 0x0FFF_FFFF
    next_cluster += 1

    dir_clusters: Dict[str, int] = {"": root_cluster}
    dir_entries: Dict[str, bytearray] = {"": bytearray()}
    dir_sfns: Dict[str, set[bytes]] = {"": set()}

    def ensure_dir(path: str) -> int:
        nonlocal next_cluster
        if path in dir_clusters:
            return dir_clusters[path]
        parts = path.split("/")
        parent = "/".join(parts[:-1])
        parent_cluster = ensure_dir(parent)
        name = parts[-1]
        c = next_cluster
        fat[c] = 0x0FFF_FFFF
        next_cluster += 1
        dir_clusters[path] = c
        buf = bytearray()
        buf.extend(_dir_entry(b".          ", 0x10, c, 0))
        buf.extend(_dir_entry(b"..         ", 0x10, parent_cluster if parent else 0, 0))
        dir_entries[path] = buf
        dir_sfns[path] = {b".          ", b"..         "}

        sfn = _make_sfn_bytes(name, dir_sfns[parent])
        dir_sfns[parent].add(sfn)
        if _needs_lfn(name):
            dir_entries[parent].extend(_lfn_entries(name, sfn))
        dir_entries[parent].extend(_dir_entry(sfn, 0x10, c, 0))
        return c

    for rel_path in sorted(files.keys()):
        norm = rel_path.strip("/")
        parts = norm.split("/")
        parent = "/".join(parts[:-1])
        filename = parts[-1]
        ensure_dir(parent)
        start_c = alloc_cluster_chain(files[rel_path])
        sfn = _make_sfn_bytes(filename, dir_sfns[parent])
        dir_sfns[parent].add(sfn)
        if _needs_lfn(filename):
            dir_entries[parent].extend(_lfn_entries(filename, sfn))
        dir_entries[parent].extend(_dir_entry(sfn, 0x20, start_c, len(files[rel_path])))

    # Flush directory cluster contents
    for path, buf in dir_entries.items():
        if len(buf) > SECTOR_SIZE:
            # Chain additional clusters for large directory
            c = dir_clusters[path]
            chunks = [bytes(buf[i : i + SECTOR_SIZE]) for i in range(0, len(buf), SECTOR_SIZE)]
            write_cluster(c, chunks[0])
            prev = c
            for chunk in chunks[1:]:
                nc = next_cluster
                fat[nc] = 0x0FFF_FFFF
                next_cluster += 1
                fat[prev] = nc
                write_cluster(nc, chunk)
                prev = nc
        else:
            write_cluster(dir_clusters[path], bytes(buf))

    # Boot sector / BPB (sector 0)
    bpb = bytearray(SECTOR_SIZE)
    bpb[0:3] = b"\xEB\x58\x90"
    bpb[3:11] = b"WMOSFAT "
    struct.pack_into("<HBHBHHBHHHII", bpb, 11,
        SECTOR_SIZE,            # BytsPerSec
        1,                      # SecPerClus
        FAT32_RESERVED_SECTORS, # RsvdSecCnt
        FAT32_NUM_FATS,         # NumFATs
        0,                      # RootEntCnt (0 for FAT32)
        0,                      # TotSec16
        0xF8,                   # Media
        0,                      # FATSz16
        63,                     # SecPerTrk
        255,                    # NumHeads
        ESP_START_LBA,          # HiddSec
        esp_sectors,            # TotSec32
    )
    struct.pack_into("<IHHIHH", bpb, 36,
        fat_size,     # FATSz32
        0,            # ExtFlags
        0,            # FSVer
        root_cluster, # RootClus
        1,            # FSInfo
        6,            # BkBootSec
    )
    bpb[64] = 0x80
    bpb[66] = 0x29
    struct.pack_into("<I", bpb, 67, 0x574D_4F53)  # VolID "WMOS"
    bpb[71:82] = b"WMOS_ESP   "
    bpb[82:90] = b"FAT32   "
    bpb[510:512] = b"\x55\xAA"
    img[0:SECTOR_SIZE] = bpb
    img[6 * SECTOR_SIZE : 7 * SECTOR_SIZE] = bpb  # Backup boot sector

    # FSInfo (sector 1)
    free_clusters = max(0, total_clusters - (next_cluster - 2))
    fsinfo = bytearray(SECTOR_SIZE)
    struct.pack_into("<I", fsinfo, 0, 0x4161_5252)  # LeadSig
    struct.pack_into("<I", fsinfo, 484, 0x6141_7272)  # StrucSig
    struct.pack_into("<II", fsinfo, 488, free_clusters, next_cluster)
    struct.pack_into("<I", fsinfo, 508, 0xAA55_0000)  # TrailSig
    img[SECTOR_SIZE : 2 * SECTOR_SIZE] = fsinfo

    # Write FAT1 and FAT2
    fat_bytes = struct.pack(f"<{len(fat)}I", *fat)
    fat1_off = FAT32_RESERVED_SECTORS * SECTOR_SIZE
    fat2_off = (FAT32_RESERVED_SECTORS + fat_size) * SECTOR_SIZE
    img[fat1_off : fat1_off + len(fat_bytes)] = fat_bytes
    img[fat2_off : fat2_off + len(fat_bytes)] = fat_bytes

    return bytes(img)


# ---------------------------------------------------------------------------
# 4. GPT Disk Image Builder (`wmos-arm64.img`)
# ---------------------------------------------------------------------------


def _build_gpt_header(
    current_lba: int,
    backup_lba: int,
    first_usable_lba: int,
    last_usable_lba: int,
    entry_lba: int,
    entry_array_crc: int,
) -> bytes:
    hdr = bytearray(SECTOR_SIZE)
    struct.pack_into(
        "<8sIIIIQQQQ16sQIII",
        hdr,
        0,
        b"EFI PART",
        0x0001_0000,
        92,
        0,  # CRC32 placeholder
        0,  # Reserved
        current_lba,
        backup_lba,
        first_usable_lba,
        last_usable_lba,
        GPT_DISK_GUID,
        entry_lba,
        GPT_ENTRY_COUNT,
        GPT_ENTRY_SIZE,
        entry_array_crc,
    )
    crc = zlib.crc32(bytes(hdr[:92])) & 0xFFFF_FFFF
    struct.pack_into("<I", hdr, 16, crc)
    return bytes(hdr)


def build_gpt_disk_image(esp_bytes: bytes) -> Tuple[bytes, int, int]:
    """Wraps a FAT32 ESP image in a Protective MBR + Primary/Backup GPT disk."""
    assert len(esp_bytes) % SECTOR_SIZE == 0
    esp_sectors = len(esp_bytes) // SECTOR_SIZE
    esp_end_lba = ESP_START_LBA + esp_sectors - 1
    backup_entries_lba = esp_end_lba + 1
    total_sectors = backup_entries_lba + GPT_ARRAY_SECTORS + 1

    disk = bytearray(total_sectors * SECTOR_SIZE)

    # Protective MBR (LBA 0)
    mbr = bytearray(SECTOR_SIZE)
    part_sectors = min(total_sectors - 1, 0xFFFF_FFFF)
    struct.pack_into(
        "<BBBBBBBBII",
        mbr,
        446,
        0x00, 0x00, 0x02, 0x00,
        0xEE, 0xFF, 0xFF, 0xFF,
        1,
        part_sectors,
    )
    mbr[510:512] = b"\x55\xAA"
    disk[0:SECTOR_SIZE] = mbr

    # Partition entry array (128 * 128 bytes)
    entries = bytearray(GPT_ENTRY_COUNT * GPT_ENTRY_SIZE)
    name_u16 = "EFI System Partition".encode("utf-16le")
    struct.pack_into(
        "<16s16sQQQ",
        entries,
        0,
        GPT_ESP_TYPE_GUID,
        GPT_ESP_PART_GUID,
        ESP_START_LBA,
        esp_end_lba,
        0,
    )
    entries[56 : 56 + len(name_u16)] = name_u16
    entries_crc = zlib.crc32(bytes(entries)) & 0xFFFF_FFFF

    first_usable = 2 + GPT_ARRAY_SECTORS  # 34
    last_usable = backup_entries_lba - 1

    primary_hdr = _build_gpt_header(
        current_lba=1,
        backup_lba=total_sectors - 1,
        first_usable_lba=first_usable,
        last_usable_lba=last_usable,
        entry_lba=2,
        entry_array_crc=entries_crc,
    )
    backup_hdr = _build_gpt_header(
        current_lba=total_sectors - 1,
        backup_lba=1,
        first_usable_lba=first_usable,
        last_usable_lba=last_usable,
        entry_lba=backup_entries_lba,
        entry_array_crc=entries_crc,
    )

    disk[1 * SECTOR_SIZE : 2 * SECTOR_SIZE] = primary_hdr
    disk[2 * SECTOR_SIZE : (2 + GPT_ARRAY_SECTORS) * SECTOR_SIZE] = entries
    disk[ESP_START_LBA * SECTOR_SIZE : (ESP_START_LBA + esp_sectors) * SECTOR_SIZE] = esp_bytes
    disk[backup_entries_lba * SECTOR_SIZE : (backup_entries_lba + GPT_ARRAY_SECTORS) * SECTOR_SIZE] = entries
    disk[(total_sectors - 1) * SECTOR_SIZE : total_sectors * SECTOR_SIZE] = backup_hdr

    return bytes(disk), ESP_START_LBA, esp_end_lba


# ---------------------------------------------------------------------------
# 5. El Torito UEFI ISO 9660 Builder (`wmos-arm64.iso`)
# ---------------------------------------------------------------------------


def _iso_both16(val: int) -> bytes:
    return struct.pack("<H", val) + struct.pack(">H", val)


def _iso_both32(val: int) -> bytes:
    return struct.pack("<I", val) + struct.pack(">I", val)


def _iso_date17() -> bytes:
    return b"2026010100000000\x00"


def _iso_date7() -> bytes:
    return bytes([126, 1, 1, 0, 0, 0, 0])


def _iso_dir_record(extent_lba: int, data_len: int, flags: int, ident: bytes) -> bytes:
    rec_len = 33 + len(ident)
    if rec_len % 2 == 1:
        rec_len += 1
    rec = bytearray(rec_len)
    rec[0] = rec_len
    rec[1] = 0
    rec[2:10] = _iso_both32(extent_lba)
    rec[10:18] = _iso_both32(data_len)
    rec[18:25] = _iso_date7()
    rec[25] = flags
    rec[26] = 0
    rec[27] = 0
    rec[28:32] = _iso_both16(1)
    rec[32] = len(ident)
    rec[33 : 33 + len(ident)] = ident
    return bytes(rec)


def _build_el_torito_catalog(boot_image_lba: int, esp_sectors_512: int) -> bytes:
    cat = bytearray(ISO_SECTOR_SIZE)
    # Validation Entry (32 bytes): Platform ID = 0xEF (UEFI)
    val = bytearray(32)
    val[0] = 0x01  # Header ID
    val[1] = 0xEF  # Platform ID: UEFI
    val[4:28] = b"WMOS ARM64 UEFI".ljust(24, b"\x00")
    val[30] = 0x55
    val[31] = 0xAA
    # Compute 16-bit LE checksum so sum of all 16 words mod 65536 == 0
    words = list(struct.unpack("<16H", bytes(val)))
    chk = (-sum(words)) & 0xFFFF
    struct.pack_into("<H", val, 28, chk)
    cat[0:32] = val

    # Initial/Default Entry (32 bytes)
    sector_count = esp_sectors_512 if esp_sectors_512 <= 0xFFFF else 0
    entry = bytearray(32)
    entry[0] = 0x88  # Bootable
    entry[1] = 0x00  # No Emulation
    struct.pack_into("<H", entry, 2, 0x0000)  # Load Segment
    entry[4] = 0x00  # System Type
    struct.pack_into("<H", entry, 6, sector_count)
    struct.pack_into("<I", entry, 8, boot_image_lba)
    cat[32:64] = entry
    return bytes(cat)


def build_el_torito_uefi_iso(esp_bytes: bytes) -> bytes:
    """Builds an ISO 9660 + El Torito UEFI (`0xEF`) image wrapping the ESP."""
    esp_padded = esp_bytes + b"\x00" * (_align_up(len(esp_bytes), ISO_SECTOR_SIZE) - len(esp_bytes))
    esp_iso_sectors = len(esp_padded) // ISO_SECTOR_SIZE
    esp_sectors_512 = len(esp_bytes) // SECTOR_SIZE

    catalog_lba = 19
    path_table_l_lba = 20
    path_table_m_lba = 21
    root_dir_lba = 22
    boot_image_lba = 23
    total_iso_sectors = boot_image_lba + esp_iso_sectors

    # Root directory contents
    root_rec = _iso_dir_record(root_dir_lba, ISO_SECTOR_SIZE, 0x02, b"\x00")
    parent_rec = _iso_dir_record(root_dir_lba, ISO_SECTOR_SIZE, 0x02, b"\x01")
    img_rec = _iso_dir_record(boot_image_lba, len(esp_bytes), 0x00, b"EFIBOOT.IMG;1")
    root_dir = (root_rec + parent_rec + img_rec).ljust(ISO_SECTOR_SIZE, b"\x00")

    # Path tables (single root entry)
    pt_l = struct.pack("<BBIH", 1, 0, root_dir_lba, 1) + b"\x00\x00"
    pt_m = struct.pack(">BBIH", 1, 0, root_dir_lba, 1) + b"\x00\x00"
    pt_size = len(pt_l)

    # Primary Volume Descriptor (sector 16)
    pvd = bytearray(ISO_SECTOR_SIZE)
    pvd[0] = 1
    pvd[1:6] = b"CD001"
    pvd[6] = 1
    pvd[8:40] = b"WMOS".ljust(32)
    pvd[40:72] = b"WMOS_ARM64_UEFI".ljust(32)
    pvd[80:88] = _iso_both32(total_iso_sectors)
    pvd[120:124] = _iso_both16(1)
    pvd[124:128] = _iso_both16(1)
    pvd[128:132] = _iso_both16(ISO_SECTOR_SIZE)
    pvd[132:140] = _iso_both32(pt_size)
    struct.pack_into("<I", pvd, 140, path_table_l_lba)
    struct.pack_into(">I", pvd, 148, path_table_m_lba)
    pvd[156:190] = root_rec[:34]
    pvd[190:318] = b"WMOS_ARM64_UEFI".ljust(128)
    pvd[318:446] = b"WMOS_PROJECT".ljust(128)
    pvd[813:830] = _iso_date17()
    pvd[830:847] = _iso_date17()
    pvd[881] = 1

    # Boot Record Volume Descriptor (sector 17)
    brvd = bytearray(ISO_SECTOR_SIZE)
    brvd[0] = 0
    brvd[1:6] = b"CD001"
    brvd[6] = 1
    brvd[7:39] = b"EL TORITO SPECIFICATION".ljust(32, b"\x00")
    struct.pack_into("<I", brvd, 71, catalog_lba)

    # Volume Descriptor Set Terminator (sector 18)
    term = bytearray(ISO_SECTOR_SIZE)
    term[0] = 255
    term[1:6] = b"CD001"
    term[6] = 1

    iso = bytearray(16 * ISO_SECTOR_SIZE)
    iso.extend(pvd)
    iso.extend(brvd)
    iso.extend(term)
    iso.extend(_build_el_torito_catalog(boot_image_lba, esp_sectors_512))
    iso.extend(pt_l.ljust(ISO_SECTOR_SIZE, b"\x00"))
    iso.extend(pt_m.ljust(ISO_SECTOR_SIZE, b"\x00"))
    iso.extend(root_dir)
    iso.extend(esp_padded)
    assert len(iso) == total_iso_sectors * ISO_SECTOR_SIZE
    return bytes(iso)


# ---------------------------------------------------------------------------
# 6. Top-level Packaging & Self-Test Validators
# ---------------------------------------------------------------------------


def _compute_esp_sectors(files: Dict[str, bytes]) -> int:
    payload_bytes = sum(len(v) for v in files.values())
    min_bytes = MIN_DISK_MIB * 1024 * 1024
    # Leave >= 16 MiB headroom above payload so cluster count always >= 65525
    target_bytes = max(min_bytes, _align_up(payload_bytes + 16 * 1024 * 1024, 16 * 1024 * 1024))
    return target_bytes // SECTOR_SIZE


def build_artifacts(
    kernel_bin: bytes,
    kernel_elf: bytes,
) -> Tuple[bytes, bytes, bytes, Dict[str, object]]:
    efi_bytes = build_bootaa64_efi(kernel_bin)
    manifest = {
        "schema": "wmos.arm64.uefi.v1",
        "version": WMOS_VERSION,
        "arch": "aarch64",
        "kernel_load_addr": f"0x{KERNEL_LOAD_ADDR:08X}",
        "handoff_magic": WMUEFI64_MAGIC.decode("ascii"),
        "handoff_version": WMUEFI64_VERSION,
        "bootaa64_efi_bytes": len(efi_bytes),
        "bootaa64_efi_sha256": hashlib.sha256(efi_bytes).hexdigest(),
        "kernel_bin_bytes": len(kernel_bin),
        "kernel_bin_sha256": hashlib.sha256(kernel_bin).hexdigest(),
        "kernel_elf_bytes": len(kernel_elf),
        "kernel_elf_sha256": hashlib.sha256(kernel_elf).hexdigest(),
    }
    manifest_bytes = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode("utf-8")

    files = {
        "EFI/BOOT/BOOTAA64.EFI": efi_bytes,
        "WMOS/KERNEL_AA64.ELF": kernel_elf,
        "WMOS/MANIFEST.JSON": manifest_bytes,
    }
    esp_sectors = _compute_esp_sectors(files)
    esp_bytes = build_fat32_esp(files, esp_sectors)
    disk_bytes, _start, _end = build_gpt_disk_image(esp_bytes)
    iso_bytes = build_el_torito_uefi_iso(esp_bytes)
    return efi_bytes, disk_bytes, iso_bytes, manifest


def _read_fat32_file(esp: bytes, path: str) -> bytes:
    """Minimal independent FAT32 reader (supporting VFAT LFN) for self-test."""
    bps, spc, rsvd, num_fats = struct.unpack_from("<HBHB", esp, 11)
    assert bps == SECTOR_SIZE and spc == 1
    fat_sz, _ef, _fv, root_clus = struct.unpack_from("<IHHI", esp, 36)
    fat_off = rsvd * bps
    data_off = (rsvd + num_fats * fat_sz) * bps

    def next_clus(c: int) -> int:
        val = struct.unpack_from("<I", esp, fat_off + c * 4)[0] & 0x0FFF_FFFF
        return val

    def read_chain(start: int, size: Optional[int] = None) -> bytes:
        out = bytearray()
        c = start
        seen = set()
        while 2 <= c < 0x0FFF_FFF0 and c not in seen:
            seen.add(c)
            off = data_off + (c - 2) * bps
            out.extend(esp[off : off + bps])
            c = next_clus(c)
        return bytes(out[:size]) if size is not None else bytes(out)

    def list_dir(start: int) -> Dict[str, Tuple[int, int, int]]:
        raw = read_chain(start)
        entries: Dict[str, Tuple[int, int, int]] = {}
        lfn_parts: Dict[int, str] = {}
        for off in range(0, len(raw), 32):
            e = raw[off : off + 32]
            if e[0] == 0x00:
                break
            if e[0] == 0xE5:
                lfn_parts.clear()
                continue
            attr = e[11]
            if attr == 0x0F:
                seq = e[0] & 0x1F
                u16 = e[1:11] + e[14:26] + e[28:32]
                lfn_parts[seq] = u16.decode("utf-16le").split("\x00", 1)[0]
                continue
            if lfn_parts:
                name = "".join(lfn_parts[k] for k in sorted(lfn_parts))
                lfn_parts.clear()
            else:
                stem = e[0:8].decode("ascii").rstrip()
                ext = e[8:11].decode("ascii").rstrip()
                name = f"{stem}.{ext}" if ext else stem
            clus_hi = struct.unpack_from("<H", e, 20)[0]
            clus_lo = struct.unpack_from("<H", e, 26)[0]
            size = struct.unpack_from("<I", e, 28)[0]
            entries[name.upper()] = (attr, (clus_hi << 16) | clus_lo, size)
        return entries

    parts = [p.upper() for p in path.strip("/").split("/")]
    cur = root_clus
    for idx, part in enumerate(parts):
        d = list_dir(cur)
        assert part in d, f"FAT32 missing {part} (have {sorted(d.keys())})"
        attr, clus, size = d[part]
        if idx == len(parts) - 1:
            assert (attr & 0x10) == 0
            return read_chain(clus, size)
        assert (attr & 0x10) != 0
        cur = clus
    raise AssertionError("unreachable")


def _validate_pe32_plus_arm64(efi: bytes) -> None:
    assert struct.unpack_from("<H", efi, 0)[0] == IMAGE_DOS_SIGNATURE
    pe_off = struct.unpack_from("<I", efi, 0x3C)[0]
    assert efi[pe_off : pe_off + 4] == IMAGE_NT_SIGNATURE
    machine, nsec, _ts, _psym, _nsym, opt_sz, _chars = struct.unpack_from("<HHIIIHH", efi, pe_off + 4)
    assert machine == IMAGE_FILE_MACHINE_ARM64
    assert nsec == 3
    assert opt_sz == 240

    opt_off = pe_off + 24
    magic = struct.unpack_from("<H", efi, opt_off)[0]
    assert magic == IMAGE_NT_OPTIONAL_HDR64_MAGIC
    entry_rva = struct.unpack_from("<I", efi, opt_off + 16)[0]
    sec_align = struct.unpack_from("<I", efi, opt_off + 32)[0]
    subsystem, dll_chars = struct.unpack_from("<HH", efi, opt_off + 68)
    stored_chk = struct.unpack_from("<I", efi, opt_off + 64)[0]
    assert entry_rva == TEXT_RVA
    assert sec_align >= 4096
    assert subsystem == IMAGE_SUBSYSTEM_EFI_APPLICATION
    assert (dll_chars & IMAGE_DLLCHARACTERISTICS_NX_COMPAT) != 0
    assert stored_chk == _pe_checksum(efi, opt_off + 64)

    sec_off = opt_off + opt_sz
    sections: Dict[str, Tuple[int, int, int, int, int]] = {}
    for i in range(nsec):
        name_raw, vsize, rva, raw_sz, raw_off, _r, _l, _nr, _nl, chars = struct.unpack_from(
            "<8sIIIIIIHHI", efi, sec_off + i * 40
        )
        name = name_raw.rstrip(b"\x00").decode("ascii")
        # Strict W^X
        assert not ((chars & IMAGE_SCN_MEM_WRITE) and (chars & IMAGE_SCN_MEM_EXECUTE)), (
            f"W^X violation in {name}"
        )
        sections[name] = (vsize, rva, raw_sz, raw_off, chars)

    assert ".text" in sections and ".data" in sections and ".sbat" in sections
    sbat_vsize, _rva, _rsz, sbat_off, _ch = sections[".sbat"]
    sbat_txt = efi[sbat_off : sbat_off + sbat_vsize].rstrip(b"\x00").decode("ascii")
    assert sbat_txt.startswith("sbat,1,SBAT Version,sbat,1,")
    assert f"wmos.arm64,1,WMOS Project,wmos,{WMOS_VERSION}," in sbat_txt

    # Verify AArch64 instruction alignment & br x16 termination
    text_vsize, _trva, _trsz, text_off, _tch = sections[".text"]
    assert text_vsize > 0 and text_vsize % 4 == 0
    last_insn = struct.unpack_from("<I", efi, text_off + text_vsize - 4)[0]
    assert last_insn == 0xD61F_0200, f"expected br x16 terminator, got 0x{last_insn:08X}"

    # Verify key barrier/cache/sysreg opcodes exist in .text
    insns = set(struct.unpack(f"<{text_vsize // 4}I", efi[text_off : text_off + text_vsize]))
    assert 0xD538_1000 | 9 in insns, "missing mrs x9, sctlr_el1"
    assert 0xD518_1000 | 9 in insns, "missing msr sctlr_el1, x9"
    assert 0xD508_871F in insns, "missing tlbi vmalle1"
    assert 0xD508_751F in insns, "missing ic iallu"
    assert 0xD503_3F9F in insns, "missing dsb sy"
    assert 0xD503_3FDF in insns, "missing isb"


def _validate_gpt_and_fat32(disk: bytes, expected_efi: bytes) -> None:
    assert disk[510:512] == b"\x55\xAA"
    assert disk[450] == 0xEE  # Protective MBR type
    total_sectors = len(disk) // SECTOR_SIZE

    for lba in (1, total_sectors - 1):
        off = lba * SECTOR_SIZE
        sig, rev, hdr_sz, hdr_crc = struct.unpack_from("<8sIII", disk, off)
        assert sig == b"EFI PART" and rev == 0x0001_0000 and hdr_sz == 92
        zeroed = bytearray(disk[off : off + hdr_sz])
        struct.pack_into("<I", zeroed, 16, 0)
        assert (zlib.crc32(bytes(zeroed)) & 0xFFFF_FFFF) == hdr_crc
        entry_lba, nent, esz, ent_crc = struct.unpack_from("<QIII", disk, off + 72)
        entries = disk[entry_lba * SECTOR_SIZE : entry_lba * SECTOR_SIZE + nent * esz]
        assert (zlib.crc32(entries) & 0xFFFF_FFFF) == ent_crc

    # Read primary partition 0 (ESP)
    ptype, _puid, first_lba, last_lba = struct.unpack_from("<16s16sQQ", disk, 2 * SECTOR_SIZE)
    assert ptype == GPT_ESP_TYPE_GUID
    esp = disk[first_lba * SECTOR_SIZE : (last_lba + 1) * SECTOR_SIZE]

    read_efi = _read_fat32_file(esp, "EFI/BOOT/BOOTAA64.EFI")
    assert read_efi == expected_efi
    read_manifest = _read_fat32_file(esp, "WMOS/MANIFEST.JSON")
    parsed = json.loads(read_manifest.decode("utf-8"))
    assert parsed["handoff_magic"] == "WMUEFI64"
    assert parsed["kernel_load_addr"] == "0x40080000"
    read_elf = _read_fat32_file(esp, "WMOS/KERNEL_AA64.ELF")
    assert len(read_elf) > 0


def _validate_el_torito_iso(iso: bytes) -> None:
    assert iso[16 * ISO_SECTOR_SIZE] == 1 and iso[16 * ISO_SECTOR_SIZE + 1 : 16 * ISO_SECTOR_SIZE + 6] == b"CD001"
    brvd_off = 17 * ISO_SECTOR_SIZE
    assert iso[brvd_off] == 0 and iso[brvd_off + 1 : brvd_off + 6] == b"CD001"
    assert iso[brvd_off + 7 : brvd_off + 30] == b"EL TORITO SPECIFICATION"
    catalog_lba = struct.unpack_from("<I", iso, brvd_off + 71)[0]
    cat_off = catalog_lba * ISO_SECTOR_SIZE
    val = iso[cat_off : cat_off + 32]
    assert val[0] == 0x01 and val[1] == 0xEF and val[30:32] == b"\x55\xAA"
    assert sum(struct.unpack("<16H", val)) % 65536 == 0
    entry = iso[cat_off + 32 : cat_off + 64]
    assert entry[0] == 0x88 and entry[1] == 0x00
    boot_lba = struct.unpack_from("<I", entry, 8)[0]
    assert iso[boot_lba * ISO_SECTOR_SIZE + 510 : boot_lba * ISO_SECTOR_SIZE + 512] == b"\x55\xAA"
    assert iso[boot_lba * ISO_SECTOR_SIZE + 82 : boot_lba * ISO_SECTOR_SIZE + 90] == b"FAT32   "


def run_self_test() -> None:
    # Pure LF check on this script itself
    self_bytes = pathlib.Path(__file__).read_bytes()
    assert b"\r" not in self_bytes, "CR byte detected in wmos_arm64_uefi_builder.py"

    dummy_elf = b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 56
    efi, disk, iso, _manifest = build_artifacts(DUMMY_AARCH64_KERNEL, dummy_elf)
    _validate_pe32_plus_arm64(efi)
    _validate_gpt_and_fat32(disk, efi)
    _validate_el_torito_iso(iso)

    with tempfile.TemporaryDirectory() as td:
        p = pathlib.Path(td)
        img_p = p / "wmos-arm64.img"
        iso_p = p / "wmos-arm64.iso"
        img_p.write_bytes(disk)
        iso_p.write_bytes(iso)
        assert img_p.stat().st_size == len(disk)
        assert iso_p.stat().st_size == len(iso)

    print("WMOS_ARM64_UEFI_BUILDER_SELFTEST_PASS")


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(description="WMOS v87.0.0 ARM64 UEFI stub/GPT/ISO builder")
    parser.add_argument("--kernel-bin", type=pathlib.Path, help="Flat ARM64 kernel binary payload")
    parser.add_argument("--kernel-elf", type=pathlib.Path, help="ARM64 kernel ELF image")
    parser.add_argument("--out-img", type=pathlib.Path, help="Output GPT+FAT32 ESP image path")
    parser.add_argument("--out-iso", type=pathlib.Path, help="Output El Torito UEFI ISO path")
    parser.add_argument("--out-efi", type=pathlib.Path, help="Optional output BOOTAA64.EFI path")
    parser.add_argument("--self-test", action="store_true", help="Run built-in structural self-test")
    args = parser.parse_args(argv)

    if args.self_test:
        run_self_test()
        return 0

    if not args.out_img and not args.out_iso and not args.out_efi:
        parser.error("Provide at least one of --out-img, --out-iso, --out-efi, or --self-test")

    kernel_bin = args.kernel_bin.read_bytes() if args.kernel_bin else DUMMY_AARCH64_KERNEL
    kernel_elf = (
        args.kernel_elf.read_bytes()
        if args.kernel_elf
        else (b"\x7fELF\x02\x01\x01\x00" + b"\x00" * 56)
    )

    efi_bytes, disk_bytes, iso_bytes, manifest = build_artifacts(kernel_bin, kernel_elf)
    if args.out_efi:
        args.out_efi.parent.mkdir(parents=True, exist_ok=True)
        args.out_efi.write_bytes(efi_bytes)
    if args.out_img:
        args.out_img.parent.mkdir(parents=True, exist_ok=True)
        args.out_img.write_bytes(disk_bytes)
    if args.out_iso:
        args.out_iso.parent.mkdir(parents=True, exist_ok=True)
        args.out_iso.write_bytes(iso_bytes)

    print(json.dumps(manifest, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
