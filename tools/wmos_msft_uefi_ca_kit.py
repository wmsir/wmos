#!/usr/bin/env python3
"""
WMOS Microsoft Hardware Dev Center UEFI Third-Party CA Kit (stdlib-only).

Capabilities:
  1. `inject-sbat` & `verify-sbat`:
     - Parses 64-bit `PE32+` EFI executables (`MZ` + `PE\\0\\0`, machine `0x8664` or `0xAA64`,
       subsystem `10` `EFI_APPLICATION`).
     - Appends or updates a spec-compliant `.sbat` read-only section
       (`sbat,1,SBAT Version,sbat,1,https://github.com/rhboot/shim/blob/main/SBAT.md\\n`
       `wmos,1,WMOS Commercial Corp,wmos-bootloader,<ver>,https://github.com/wmsir/wmos\\n`),
       updating `NumberOfSections`, `SizeOfImage`, `SizeOfInitializedData`, and PE header
       `CheckSum` while preserving Authenticode hash boundaries.
  2. `pack-submission`:
     - Computes the exact Microsoft Authenticode `PE32+` SHA-256 image digest (excluding
       `CheckSum` and `DataDirectory[4]` `SECURITY`).
     - Verifies `.sbat` presence, `NX_COMPAT` (`0x0100`) `DllCharacteristics`, and strict
       section `W^X` (`IMAGE_SCN_MEM_WRITE` and `IMAGE_SCN_MEM_EXECUTE` never both set).
     - Emits `submission_manifest.json`, `uefi_ca_questionnaire.md`, and a genuine
       Microsoft Cabinet (`MSCF` v1.3 `.cab`, uncompressed `CFHEADER`/`CFFOLDER`/`CFFILE`/`CFDATA`
       with Microsoft `CSUMCompute` block checksums) submission archive + round-trip parser.
  3. `splice-pkcs7`:
     - Embeds an external detached DER PKCS#7 signature (`.p7b`/`.der` returned from Microsoft
       Hardware Dev Center or EV HSM) into an 8-byte-aligned `WIN_CERTIFICATE`
       (`dwLength`, `wRevision=0x0200`, `wCertificateType=0x0002`), updates `DataDirectory[4]`
       (`VirtualAddress`, `Size`), and updates the PE header `CheckSum` without altering the
       Authenticode SHA-256 image digest.
  4. `verify-tpm-pcrs`:
     - Deterministic SHA-256 TPM 2.0 `PCR0..PCR7` UEFI Secure Boot TCG PC Client EventLog
       simulator and policy verifier (`PCR0` CRTM, `PCR2` UEFI drivers, `PCR4`
       `EV_EFI_BOOT_SERVICES_APPLICATION` PE Authenticode digest of `BOOTX64.EFI` +
       `wmos-kernel.elf`, `PCR7` `SecureBoot=1` + `PK`/`KEK`/`db` Microsoft UEFI CA 2023 +
       `dbx` revocation check + `SbatLevel` generation floor).
  5. `--self-test`:
     - Synthesizes a clean `W^X` + `NX_COMPAT` `PE32+` `BOOTX64.EFI`, executes
       `inject-sbat` -> `verify-sbat` -> `pack-submission` (with `MSCF` `.cab` extraction
       verification) -> `splice-pkcs7` -> `verify-tpm-pcrs` (including negative tamper checks
       when `dbx` revokes or `.sbat` is stripped), and prints
       `WMOS_MSFT_UEFI_CA_KIT_SELFTEST_PASS`.
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import pathlib
import struct
import sys
import tempfile
from typing import Any, Dict, List, Optional, Sequence, Tuple


TOOL_VERSION = "87.0.0"

# PE32+ / COFF constants
MZ_MAGIC = b"MZ"
PE_SIGNATURE = b"PE\x00\x00"
PE32_PLUS_MAGIC = 0x020B
IMAGE_FILE_MACHINE_AMD64 = 0x8664
IMAGE_FILE_MACHINE_ARM64 = 0xAA64
SUPPORTED_EFI_MACHINES = (IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64)
IMAGE_SUBSYSTEM_EFI_APPLICATION = 10

IMAGE_FILE_EXECUTABLE_IMAGE = 0x0002
IMAGE_FILE_LARGE_ADDRESS_AWARE = 0x0020

IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA = 0x0020
IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE = 0x0040
IMAGE_DLLCHARACTERISTICS_NX_COMPAT = 0x0100

IMAGE_SCN_CNT_CODE = 0x00000020
IMAGE_SCN_CNT_INITIALIZED_DATA = 0x00000040
IMAGE_SCN_MEM_EXECUTE = 0x20000000
IMAGE_SCN_MEM_READ = 0x40000000
IMAGE_SCN_MEM_WRITE = 0x80000000

WIN_CERT_REVISION_2_0 = 0x0200
WIN_CERT_TYPE_PKCS_SIGNED_DATA = 0x0002

SBAT_HEADER_ROW = (
    "sbat,1,SBAT Version,sbat,1,https://github.com/rhboot/shim/blob/main/SBAT.md"
)
DEFAULT_VENDOR_NAME = "WMOS Commercial Corp"
DEFAULT_PACKAGE_NAME = "wmos-bootloader"
DEFAULT_VENDOR_URL = "https://github.com/wmsir/wmos"

# Microsoft Cabinet (MSCF v1.3) constants
CAB_SIGNATURE = b"MSCF"
CAB_VERSION_MINOR = 3
CAB_VERSION_MAJOR = 1
CAB_COMP_NONE = 0x0000
CAB_BLOCK_MAX = 0x8000
CAB_ATTR_ARCH = 0x0020

# TCG PC Client Event Types
EV_POST_CODE = 0x00000001
EV_SEPARATOR = 0x00000004
EV_S_CRTM_VERSION = 0x00000008
EV_CPU_MICROCODE = 0x00000009
EV_IPL = 0x0000000D
EV_EFI_VARIABLE_DRIVER_CONFIG = 0x80000001
EV_EFI_BOOT_SERVICES_APPLICATION = 0x80000003
EV_EFI_BOOT_SERVICES_DRIVER = 0x80000004
EV_EFI_GPT_EVENT = 0x80000006
EV_EFI_ACTION = 0x80000007
EV_EFI_HANDOFF_TABLES2 = 0x8000000B
EV_EFI_VARIABLE_AUTHORITY = 0x800000E0


class UefiKitError(ValueError):
    """Raised when a PE32+, SBAT, Cabinet, PKCS#7, or TPM2 policy check fails."""


@dataclasses.dataclass
class PeSection:
    index: int
    raw_name: bytes
    name: str
    virtual_size: int
    virtual_address: int
    size_of_raw_data: int
    pointer_to_raw_data: int
    characteristics: int

    @property
    def is_writable(self) -> bool:
        return (self.characteristics & IMAGE_SCN_MEM_WRITE) != 0

    @property
    def is_executable(self) -> bool:
        return (self.characteristics & IMAGE_SCN_MEM_EXECUTE) != 0

    @property
    def is_readable(self) -> bool:
        return (self.characteristics & IMAGE_SCN_MEM_READ) != 0

    @property
    def violates_wx(self) -> bool:
        return self.is_writable and self.is_executable


@dataclasses.dataclass
class Pe32PlusLayout:
    pe_offset: int
    coff_offset: int
    opt_offset: int
    machine: int
    num_sections: int
    opt_header_size: int
    characteristics: int
    section_alignment: int
    file_alignment: int
    size_of_image: int
    size_of_headers: int
    checksum_offset: int
    checksum: int
    subsystem: int
    dll_characteristics: int
    num_rva_and_sizes: int
    security_dir_offset: int
    cert_table_offset: int
    cert_table_size: int
    section_table_offset: int
    sections: List[PeSection]

    @property
    def machine_name(self) -> str:
        if self.machine == IMAGE_FILE_MACHINE_AMD64:
            return "x86_64"
        if self.machine == IMAGE_FILE_MACHINE_ARM64:
            return "aarch64"
        return f"0x{self.machine:04x}"

    @property
    def nx_compat(self) -> bool:
        return (self.dll_characteristics & IMAGE_DLLCHARACTERISTICS_NX_COMPAT) != 0

    @property
    def wx_clean(self) -> bool:
        return all(not s.violates_wx for s in self.sections)


def align_up(value: int, alignment: int) -> int:
    if alignment <= 1:
        return value
    rem = value % alignment
    return value if rem == 0 else value + (alignment - rem)


def parse_pe32_plus(data: bytes) -> Pe32PlusLayout:
    if len(data) < 0x40 or data[:2] != MZ_MAGIC:
        raise UefiKitError("invalid DOS MZ header")
    (pe_off,) = struct.unpack_from("<I", data, 0x3C)
    if pe_off < 0x40 or pe_off + 24 > len(data):
        raise UefiKitError("e_lfanew out of bounds")
    if data[pe_off : pe_off + 4] != PE_SIGNATURE:
        raise UefiKitError("missing PE\\0\\0 signature")

    coff_off = pe_off + 4
    (
        machine,
        num_sections,
        _timestamp,
        _sym_ptr,
        _num_syms,
        opt_size,
        characteristics,
    ) = struct.unpack_from("<HHIIIHH", data, coff_off)
    if machine not in SUPPORTED_EFI_MACHINES:
        raise UefiKitError(f"unsupported EFI machine 0x{machine:04X}")

    opt_off = coff_off + 20
    if opt_size < 152 or opt_off + opt_size > len(data):
        raise UefiKitError("PE32+ optional header truncated")
    (magic,) = struct.unpack_from("<H", data, opt_off)
    if magic != PE32_PLUS_MAGIC:
        raise UefiKitError(f"expected PE32+ magic 0x020B, got 0x{magic:04X}")

    (section_alignment, file_alignment) = struct.unpack_from("<II", data, opt_off + 32)
    if section_alignment == 0 or (section_alignment & (section_alignment - 1)) != 0:
        raise UefiKitError("invalid SectionAlignment")
    if file_alignment < 512 or (file_alignment & (file_alignment - 1)) != 0:
        raise UefiKitError("invalid FileAlignment")

    (size_of_image, size_of_headers, checksum, subsystem, dll_chars) = struct.unpack_from(
        "<IIIHH", data, opt_off + 56
    )
    if subsystem != IMAGE_SUBSYSTEM_EFI_APPLICATION:
        raise UefiKitError(
            f"expected EFI_APPLICATION subsystem 10, got {subsystem}"
        )
    if size_of_headers > len(data):
        raise UefiKitError("SizeOfHeaders exceeds file size")

    (num_rva_and_sizes,) = struct.unpack_from("<I", data, opt_off + 108)
    if num_rva_and_sizes < 5:
        raise UefiKitError("OptionalHeader DataDirectory lacks SECURITY slot [4]")

    checksum_off = opt_off + 64
    sec_dir_off = opt_off + 112 + 4 * 8
    (cert_off, cert_size) = struct.unpack_from("<II", data, sec_dir_off)
    if cert_off != 0 or cert_size != 0:
        if cert_off < size_of_headers or cert_off + cert_size > len(data):
            raise UefiKitError("WIN_CERTIFICATE DataDirectory[4] out of bounds")

    sec_table_off = opt_off + opt_size
    if sec_table_off + num_sections * 40 > size_of_headers:
        raise UefiKitError("section table exceeds SizeOfHeaders")

    sections: List[PeSection] = []
    for idx in range(num_sections):
        entry_off = sec_table_off + idx * 40
        (
            raw_name,
            vsize,
            vaddr,
            raw_size,
            raw_ptr,
            _reloc_ptr,
            _lineno_ptr,
            _num_reloc,
            _num_lineno,
            sec_chars,
        ) = struct.unpack_from("<8sIIIIIIHHI", data, entry_off)
        if raw_size > 0:
            if raw_ptr < size_of_headers or raw_ptr + raw_size > len(data):
                raise UefiKitError(f"section #{idx} raw data out of bounds")
            if cert_off > 0 and raw_ptr + raw_size > cert_off:
                raise UefiKitError(f"section #{idx} overlaps WIN_CERTIFICATE table")
        name = raw_name.split(b"\x00", 1)[0].decode("ascii", errors="replace")
        sections.append(
            PeSection(
                index=idx,
                raw_name=raw_name,
                name=name,
                virtual_size=vsize,
                virtual_address=vaddr,
                size_of_raw_data=raw_size,
                pointer_to_raw_data=raw_ptr,
                characteristics=sec_chars,
            )
        )

    return Pe32PlusLayout(
        pe_offset=pe_off,
        coff_offset=coff_off,
        opt_offset=opt_off,
        machine=machine,
        num_sections=num_sections,
        opt_header_size=opt_size,
        characteristics=characteristics,
        section_alignment=section_alignment,
        file_alignment=file_alignment,
        size_of_image=size_of_image,
        size_of_headers=size_of_headers,
        checksum_offset=checksum_off,
        checksum=checksum,
        subsystem=subsystem,
        dll_characteristics=dll_chars,
        num_rva_and_sizes=num_rva_and_sizes,
        security_dir_offset=sec_dir_off,
        cert_table_offset=cert_off,
        cert_table_size=cert_size,
        section_table_offset=sec_table_off,
        sections=sections,
    )


def compute_pe_checksum(data: bytes, checksum_offset: int) -> int:
    """Computes the standard Windows PE/COFF 16-bit folded image checksum."""
    buf = bytearray(data)
    buf[checksum_offset : checksum_offset + 4] = b"\x00\x00\x00\x00"
    total = 0
    even_len = len(buf) & ~1
    for (word,) in struct.iter_unpack("<H", memoryview(buf)[:even_len]):
        total += word
    if len(buf) & 1:
        total += buf[-1]
    while total > 0xFFFF:
        total = (total & 0xFFFF) + (total >> 16)
    return (total + len(buf)) & 0xFFFFFFFF


def compute_authenticode_sha256(data: bytes) -> str:
    """
    Computes the Microsoft Authenticode PE32+ SHA-256 digest:
    excludes CheckSum (4B), DataDirectory[4] SECURITY (8B), and WIN_CERTIFICATE bytes.
    """
    layout = parse_pe32_plus(data)
    h = hashlib.sha256()

    # 1. Headers excluding CheckSum and DataDirectory[4]
    h.update(data[: layout.checksum_offset])
    h.update(data[layout.checksum_offset + 4 : layout.security_dir_offset])
    h.update(data[layout.security_dir_offset + 8 : layout.size_of_headers])
    bytes_hashed = layout.size_of_headers

    # 2. Sections ordered by PointerToRawData ascending
    non_empty = [s for s in layout.sections if s.size_of_raw_data > 0]
    non_empty.sort(key=lambda s: s.pointer_to_raw_data)
    cursor = layout.size_of_headers
    for sec in non_empty:
        if sec.pointer_to_raw_data < cursor:
            raise UefiKitError(f"overlapping section raw data at {sec.name}")
        h.update(
            data[
                sec.pointer_to_raw_data : sec.pointer_to_raw_data
                + sec.size_of_raw_data
            ]
        )
        bytes_hashed += sec.size_of_raw_data
        cursor = sec.pointer_to_raw_data + sec.size_of_raw_data

    # 3. Trailing non-certificate payload (if any exists before WIN_CERTIFICATE)
    effective_end = (
        layout.cert_table_offset
        if (layout.cert_table_offset > 0 and layout.cert_table_size > 0)
        else len(data)
    )
    if cursor < effective_end:
        h.update(data[cursor:effective_end])

    return h.hexdigest()


# ---------------------------------------------------------------------------
# 1. SBAT Section Injection & Verification
# ---------------------------------------------------------------------------


def build_sbat_csv(
    version: str = TOOL_VERSION,
    generation: int = 1,
    vendor_name: str = DEFAULT_VENDOR_NAME,
    package_name: str = DEFAULT_PACKAGE_NAME,
    vendor_url: str = DEFAULT_VENDOR_URL,
) -> bytes:
    if generation < 1:
        raise UefiKitError("SBAT generation must be >= 1")
    for field in (version, vendor_name, package_name, vendor_url):
        if "," in field or "\n" in field or "\r" in field:
            raise UefiKitError("invalid character in SBAT CSV field")
    text = (
        f"{SBAT_HEADER_ROW}\n"
        f"wmos,{generation},{vendor_name},{package_name},{version},{vendor_url}\n"
    )
    return text.encode("utf-8")


def inject_sbat_bytes(
    pe_bytes: bytes,
    version: str = TOOL_VERSION,
    generation: int = 1,
    vendor_name: str = DEFAULT_VENDOR_NAME,
    package_name: str = DEFAULT_PACKAGE_NAME,
    vendor_url: str = DEFAULT_VENDOR_URL,
) -> bytes:
    layout = parse_pe32_plus(pe_bytes)
    sbat_payload = build_sbat_csv(
        version=version,
        generation=generation,
        vendor_name=vendor_name,
        package_name=package_name,
        vendor_url=vendor_url,
    )
    vsize = len(sbat_payload)
    raw_size = align_up(vsize, layout.file_alignment)
    padded_sbat = sbat_payload + b"\x00" * (raw_size - vsize)
    sbat_chars = IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ

    # Strip any prior detached WIN_CERTIFICATE before modifying sections; signing happens after SBAT
    base_end = (
        layout.cert_table_offset
        if (layout.cert_table_offset > 0 and layout.cert_table_size > 0)
        else len(pe_bytes)
    )
    buf = bytearray(pe_bytes[:base_end])
    struct.pack_into("<II", buf, layout.security_dir_offset, 0, 0)

    existing_sbat = next((s for s in layout.sections if s.name == ".sbat"), None)
    if existing_sbat is not None:
        if existing_sbat.index != layout.num_sections - 1:
            raise UefiKitError("existing .sbat is not the final section")
        raw_ptr = existing_sbat.pointer_to_raw_data
        vaddr = existing_sbat.virtual_address
        del buf[raw_ptr:]
        buf.extend(padded_sbat)
        entry_off = layout.section_table_offset + existing_sbat.index * 40
        struct.pack_into(
            "<8sIIIIIIHHI",
            buf,
            entry_off,
            b".sbat\x00\x00\x00",
            vsize,
            vaddr,
            raw_size,
            raw_ptr,
            0,
            0,
            0,
            0,
            sbat_chars,
        )
        new_num_sections = layout.num_sections
    else:
        new_entry_off = layout.section_table_offset + layout.num_sections * 40
        if new_entry_off + 40 > layout.size_of_headers:
            raise UefiKitError("insufficient room in PE headers for .sbat section entry")

        max_v_end = layout.size_of_headers
        max_r_end = layout.size_of_headers
        for sec in layout.sections:
            v_span = max(sec.virtual_size, sec.size_of_raw_data)
            max_v_end = max(max_v_end, sec.virtual_address + v_span)
            if sec.size_of_raw_data > 0:
                max_r_end = max(max_r_end, sec.pointer_to_raw_data + sec.size_of_raw_data)

        vaddr = align_up(max_v_end, layout.section_alignment)
        raw_ptr = align_up(max(len(buf), max_r_end), layout.file_alignment)
        if len(buf) < raw_ptr:
            buf.extend(b"\x00" * (raw_ptr - len(buf)))
        buf.extend(padded_sbat)

        struct.pack_into(
            "<8sIIIIIIHHI",
            buf,
            new_entry_off,
            b".sbat\x00\x00\x00",
            vsize,
            vaddr,
            raw_size,
            raw_ptr,
            0,
            0,
            0,
            0,
            sbat_chars,
        )
        new_num_sections = layout.num_sections + 1
        struct.pack_into("<H", buf, layout.coff_offset + 2, new_num_sections)

    # Recompute SizeOfImage and SizeOfInitializedData
    updated_layout = parse_pe32_plus(bytes(buf))
    highest_va = updated_layout.size_of_headers
    init_data_sum = 0
    for sec in updated_layout.sections:
        span = max(sec.virtual_size, sec.size_of_raw_data)
        highest_va = max(
            highest_va,
            align_up(sec.virtual_address + span, updated_layout.section_alignment),
        )
        if (sec.characteristics & IMAGE_SCN_CNT_INITIALIZED_DATA) != 0:
            init_data_sum += sec.size_of_raw_data

    struct.pack_into("<I", buf, layout.opt_offset + 8, init_data_sum)
    struct.pack_into("<I", buf, layout.opt_offset + 56, highest_va)

    csum = compute_pe_checksum(bytes(buf), layout.checksum_offset)
    struct.pack_into("<I", buf, layout.checksum_offset, csum)
    return bytes(buf)


def verify_sbat_bytes(
    pe_bytes: bytes, min_generation: int = 1
) -> Dict[str, Any]:
    layout = parse_pe32_plus(pe_bytes)
    expected_csum = compute_pe_checksum(pe_bytes, layout.checksum_offset)
    if layout.checksum != expected_csum:
        raise UefiKitError(
            f"PE header CheckSum mismatch: header=0x{layout.checksum:08X} expected=0x{expected_csum:08X}"
        )

    sbat_sec = next((s for s in layout.sections if s.name == ".sbat"), None)
    if sbat_sec is None:
        raise UefiKitError("missing .sbat section in PE32+ image")
    if sbat_sec.is_writable or sbat_sec.is_executable or not sbat_sec.is_readable:
        raise UefiKitError(".sbat section must be read-only (R, not W, not X)")
    if sbat_sec.virtual_size == 0 or sbat_sec.virtual_size > sbat_sec.size_of_raw_data:
        raise UefiKitError("invalid .sbat VirtualSize")

    raw_csv = pe_bytes[
        sbat_sec.pointer_to_raw_data : sbat_sec.pointer_to_raw_data + sbat_sec.virtual_size
    ].rstrip(b"\x00")
    try:
        csv_text = raw_csv.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise UefiKitError(".sbat payload is not valid UTF-8") from exc

    lines = [ln.strip() for ln in csv_text.splitlines() if ln.strip()]
    if len(lines) < 2:
        raise UefiKitError(".sbat must contain header row and vendor component row")
    if lines[0] != SBAT_HEADER_ROW:
        raise UefiKitError(f"unexpected .sbat header row: {lines[0]}")

    records: List[Dict[str, Any]] = []
    for ln in lines:
        cols = ln.split(",")
        if len(cols) != 6:
            raise UefiKitError(f"malformed 6-column SBAT row: {ln}")
        try:
            gen = int(cols[1], 10)
        except ValueError as exc:
            raise UefiKitError(f"invalid SBAT generation integer in row: {ln}") from exc
        records.append(
            {
                "component": cols[0],
                "generation": gen,
                "vendor": cols[2],
                "package": cols[3],
                "version": cols[4],
                "url": cols[5],
            }
        )

    wmos_rows = [r for r in records if r["component"] == "wmos"]
    if not wmos_rows:
        raise UefiKitError("missing wmos component entry in .sbat")
    for r in wmos_rows:
        if r["generation"] < min_generation:
            raise UefiKitError(
                f"wmos SBAT generation {r['generation']} < policy minimum {min_generation}"
            )

    return {
        "valid": True,
        "machine": layout.machine_name,
        "sbat_virtual_address": f"0x{sbat_sec.virtual_address:08X}",
        "sbat_virtual_size": sbat_sec.virtual_size,
        "sbat_raw_size": sbat_sec.size_of_raw_data,
        "records": records,
    }


# ---------------------------------------------------------------------------
# 2. Genuine Microsoft Cabinet (`MSCF` v1.3 `.cab`) Builder & Parser
# ---------------------------------------------------------------------------


def cab_csum_compute(data: bytes, seed: int = 0) -> int:
    """Microsoft Cabinet SDK `CSUMCompute` 32-bit XOR checksum."""
    csum = seed & 0xFFFFFFFF
    full_words = len(data) // 4
    for i in range(full_words):
        (ul,) = struct.unpack_from("<I", data, i * 4)
        csum ^= ul
    rem = len(data) % 4
    tail_off = full_words * 4
    ul_tail = 0
    if rem == 3:
        ul_tail = (data[tail_off] << 16) | (data[tail_off + 1] << 8) | data[tail_off + 2]
    elif rem == 2:
        ul_tail = (data[tail_off] << 8) | data[tail_off + 1]
    elif rem == 1:
        ul_tail = data[tail_off]
    return (csum ^ ul_tail) & 0xFFFFFFFF


def _cab_cfdata_checksum(cb_data: int, cb_uncomp: int, payload: bytes) -> int:
    data_csum = cab_csum_compute(payload, 0)
    hdr4 = struct.pack("<HH", cb_data, cb_uncomp)
    return cab_csum_compute(hdr4, data_csum)


def build_cab_archive(files: Sequence[Tuple[str, bytes]]) -> bytes:
    """
    Creates a spec-compliant uncompressed Microsoft Cabinet (`MSCF` v1.3) archive.
    `files` is an ordered sequence of `(arcname, content_bytes)`.
    """
    if not files:
        raise UefiKitError("cabinet archive requires at least one file")

    # Deterministic MS-DOS timestamp: 2026-05-15 12:00:00
    dos_date = ((2026 - 1980) << 9) | (5 << 5) | 15
    dos_time = (12 << 11) | (0 << 5) | 0

    cffile_blobs: List[bytes] = []
    folder_stream = bytearray()
    for arcname, payload in files:
        clean_name = arcname.replace("/", "\\").lstrip("\\")
        if not clean_name or "\x00" in clean_name:
            raise UefiKitError(f"invalid cabinet filename: {arcname!r}")
        name_bytes = clean_name.encode("ascii")
        uoff_start = len(folder_stream)
        folder_stream.extend(payload)
        cffile_hdr = struct.pack(
            "<IIHHHH",
            len(payload),
            uoff_start,
            0,  # iFolder = 0
            dos_date,
            dos_time,
            CAB_ATTR_ARCH,
        )
        cffile_blobs.append(cffile_hdr + name_bytes + b"\x00")

    cfdata_blobs: List[bytes] = []
    if len(folder_stream) == 0:
        csum = _cab_cfdata_checksum(0, 0, b"")
        cfdata_blobs.append(struct.pack("<IHH", csum, 0, 0))
    else:
        for pos in range(0, len(folder_stream), CAB_BLOCK_MAX):
            chunk = bytes(folder_stream[pos : pos + CAB_BLOCK_MAX])
            cb = len(chunk)
            csum = _cab_cfdata_checksum(cb, cb, chunk)
            cfdata_blobs.append(struct.pack("<IHH", csum, cb, cb) + chunk)

    coff_files = 36 + 8  # CFHEADER (36) + 1 CFFOLDER (8)
    cffiles_joined = b"".join(cffile_blobs)
    cfdata_joined = b"".join(cfdata_blobs)
    coff_cab_start = coff_files + len(cffiles_joined)
    cb_cabinet = coff_cab_start + len(cfdata_joined)

    cfheader = struct.pack(
        "<4sIIIIIBBHHHHH",
        CAB_SIGNATURE,
        0,  # reserved1
        cb_cabinet,
        0,  # reserved2
        coff_files,
        0,  # reserved3
        CAB_VERSION_MINOR,
        CAB_VERSION_MAJOR,
        1,  # cFolders
        len(files),  # cFiles
        0,  # flags
        0x574D,  # setID ("WM")
        0,  # iCabinet
    )
    cffolder = struct.pack(
        "<IHH",
        coff_cab_start,
        len(cfdata_blobs),
        CAB_COMP_NONE,
    )
    return cfheader + cffolder + cffiles_joined + cfdata_joined


def parse_cab_archive(cab_bytes: bytes) -> Dict[str, bytes]:
    """Parses and verifies an uncompressed Microsoft Cabinet (`MSCF`) archive."""
    if len(cab_bytes) < 44 or cab_bytes[:4] != CAB_SIGNATURE:
        raise UefiKitError("invalid MSCF cabinet signature")
    (
        _sig,
        _r1,
        cb_cabinet,
        _r2,
        coff_files,
        _r3,
        ver_minor,
        ver_major,
        c_folders,
        c_files,
        flags,
        _set_id,
        _i_cab,
    ) = struct.unpack_from("<4sIIIIIBBHHHHH", cab_bytes, 0)
    if cb_cabinet != len(cab_bytes):
        raise UefiKitError(
            f"CFHEADER.cbCabinet={cb_cabinet} != actual length {len(cab_bytes)}"
        )
    if (ver_major, ver_minor) != (CAB_VERSION_MAJOR, CAB_VERSION_MINOR):
        raise UefiKitError(f"unsupported CAB version {ver_major}.{ver_minor}")
    if flags != 0 or c_folders != 1:
        raise UefiKitError("expected single-folder unreserved CAB header")

    (coff_cab_start, c_cfdata, comp_type) = struct.unpack_from("<IHH", cab_bytes, 36)
    if comp_type != CAB_COMP_NONE:
        raise UefiKitError(f"unsupported CAB compression type 0x{comp_type:04X}")

    # Parse CFFILE entries
    file_entries: List[Tuple[str, int, int]] = []
    pos = coff_files
    for _ in range(c_files):
        if pos + 16 > len(cab_bytes):
            raise UefiKitError("truncated CFFILE entry")
        (cb_file, uoff_start, i_folder, _date, _time, _attr) = struct.unpack_from(
            "<IIHHHH", cab_bytes, pos
        )
        if i_folder != 0:
            raise UefiKitError(f"invalid CFFILE folder index {i_folder}")
        nul_pos = cab_bytes.find(b"\x00", pos + 16)
        if nul_pos == -1:
            raise UefiKitError("unterminated CFFILE filename")
        fname = cab_bytes[pos + 16 : nul_pos].decode("utf-8").replace("\\", "/")
        file_entries.append((fname, uoff_start, cb_file))
        pos = nul_pos + 1

    # Parse and checksum-verify CFDATA blocks
    dpos = coff_cab_start
    uncomp_stream = bytearray()
    for blk_idx in range(c_cfdata):
        if dpos + 8 > len(cab_bytes):
            raise UefiKitError(f"truncated CFDATA header #{blk_idx}")
        (csum, cb_data, cb_uncomp) = struct.unpack_from("<IHH", cab_bytes, dpos)
        if cb_data != cb_uncomp or dpos + 8 + cb_data > len(cab_bytes):
            raise UefiKitError(f"invalid uncompressed CFDATA lengths in block #{blk_idx}")
        chunk = cab_bytes[dpos + 8 : dpos + 8 + cb_data]
        if csum != 0:
            expected_csum = _cab_cfdata_checksum(cb_data, cb_uncomp, chunk)
            if csum != expected_csum:
                raise UefiKitError(
                    f"CFDATA #{blk_idx} checksum mismatch: got 0x{csum:08X}, expected 0x{expected_csum:08X}"
                )
        uncomp_stream.extend(chunk)
        dpos += 8 + cb_data

    extracted: Dict[str, bytes] = {}
    for fname, uoff, size in file_entries:
        if uoff + size > len(uncomp_stream):
            raise UefiKitError(f"CFFILE {fname} slice exceeds folder stream")
        extracted[fname] = bytes(uncomp_stream[uoff : uoff + size])
    return extracted


# ---------------------------------------------------------------------------
# 3. Microsoft Hardware Dev Center Submission Dossier Packager
# ---------------------------------------------------------------------------


def _render_questionnaire_md(manifest: Dict[str, Any]) -> str:
    sbat_rows = "\n".join(
        f"  - `{r['component']},{r['generation']},{r['vendor']},{r['package']},{r['version']},{r['url']}`"
        for r in manifest["sbat"]["records"]
    )
    return (
        "# Microsoft Hardware Dev Center - UEFI Third-Party CA Signing Dossier\n\n"
        "## 1. Submitter & Product Identification\n"
        f"- Vendor: {DEFAULT_VENDOR_NAME}\n"
        f"- Product: WMOS Dual-Architecture UEFI First-Stage Bootloader (`{manifest['efi_filename']}`)\n"
        f"- Target Architecture: `{manifest['architecture']}` (`PE32+`, Subsystem `10` `EFI_APPLICATION`)\n"
        f"- Release Version: `{manifest['version']}`\n\n"
        "## 2. Binary Cryptographic Digests\n"
        f"- PE32+ Authenticode SHA-256 Digest: `{manifest['authenticode_sha256']}`\n"
        f"- Full File SHA-256 Digest: `{manifest['file_sha256']}`\n"
        f"- PE Header CheckSum: `{manifest['pe_checksum']}`\n\n"
        "## 3. Memory Mitigation & Section W^X Audit\n"
        f"- `IMAGE_DLLCHARACTERISTICS_NX_COMPAT` (`0x0100`): `{manifest['nx_compat']}`\n"
        f"- Strict Section `W^X` Enforcement (zero writable+executable sections): `{manifest['wx_enforced']}`\n\n"
        "## 4. Shim SBAT Revocation Metadata (`.sbat`)\n"
        f"{sbat_rows}\n\n"
        "## 5. Chain-of-Trust & Key Management Attestation\n"
        "- EV Code Signing certificate keys reside exclusively on FIPS 140-3 Level 3 hardware tokens.\n"
        "- Second-stage kernel (`wmos-kernel.elf`) is verified via SHA-256 + X.509 authority measurement\n"
        "  into TPM 2.0 `PCR4` and `PCR7` prior to `ExitBootServices()`.\n"
    )


def pack_submission_dossier(
    efi_path: pathlib.Path,
    out_dir: pathlib.Path,
    cab_name: str = "wmos_uefi_submission.cab",
    version: str = TOOL_VERSION,
) -> Dict[str, Any]:
    pe_bytes = efi_path.read_bytes()
    layout = parse_pe32_plus(pe_bytes)
    sbat_info = verify_sbat_bytes(pe_bytes, min_generation=1)

    if not layout.nx_compat:
        raise UefiKitError("EFI binary lacks IMAGE_DLLCHARACTERISTICS_NX_COMPAT (0x0100)")
    violating = [s.name for s in layout.sections if s.violates_wx]
    if violating:
        raise UefiKitError(f"W^X violation in sections: {', '.join(violating)}")

    authenticode_sha256 = compute_authenticode_sha256(pe_bytes)
    file_sha256 = hashlib.sha256(pe_bytes).hexdigest()

    manifest: Dict[str, Any] = {
        "schema": "wmos.msft-uefi-ca.submission.v1",
        "version": version,
        "efi_filename": efi_path.name,
        "efi_size_bytes": len(pe_bytes),
        "architecture": layout.machine_name,
        "pe_checksum": f"0x{layout.checksum:08X}",
        "authenticode_sha256": authenticode_sha256,
        "file_sha256": file_sha256,
        "nx_compat": True,
        "wx_enforced": True,
        "sections": [
            {
                "name": s.name,
                "virtual_address": f"0x{s.virtual_address:08X}",
                "virtual_size": s.virtual_size,
                "raw_size": s.size_of_raw_data,
                "readable": s.is_readable,
                "writable": s.is_writable,
                "executable": s.is_executable,
            }
            for s in layout.sections
        ],
        "sbat": sbat_info,
    }

    manifest_bytes = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode(
        "utf-8"
    )
    questionnaire_bytes = _render_questionnaire_md(manifest).encode("utf-8")

    out_dir.mkdir(parents=True, exist_ok=True)
    staged_efi = out_dir / efi_path.name
    manifest_path = out_dir / "submission_manifest.json"
    quest_path = out_dir / "uefi_ca_questionnaire.md"
    cab_path = out_dir / cab_name

    staged_efi.write_bytes(pe_bytes)
    manifest_path.write_bytes(manifest_bytes)
    quest_path.write_bytes(questionnaire_bytes)

    cab_bytes = build_cab_archive(
        [
            (efi_path.name, pe_bytes),
            ("submission_manifest.json", manifest_bytes),
            ("uefi_ca_questionnaire.md", questionnaire_bytes),
        ]
    )
    cab_path.write_bytes(cab_bytes)

    return {
        "manifest": manifest,
        "cab_path": str(cab_path),
        "cab_size_bytes": len(cab_bytes),
        "cab_sha256": hashlib.sha256(cab_bytes).hexdigest(),
    }


# ---------------------------------------------------------------------------
# 4. Detached DER PKCS#7 `WIN_CERTIFICATE` Splicer
# ---------------------------------------------------------------------------


def _validate_der_sequence(der_bytes: bytes) -> None:
    if len(der_bytes) < 16 or der_bytes[0] != 0x30:
        raise UefiKitError("detached PKCS#7 blob must be an ASN.1 DER SEQUENCE (0x30)")
    lb = der_bytes[1]
    if lb < 0x80:
        total = 2 + lb
    else:
        num_octets = lb & 0x7F
        if num_octets == 0 or num_octets > 4 or 2 + num_octets > len(der_bytes):
            raise UefiKitError("invalid ASN.1 DER length encoding in PKCS#7 blob")
        body_len = int.from_bytes(der_bytes[2 : 2 + num_octets], "big")
        total = 2 + num_octets + body_len
    if total != len(der_bytes):
        raise UefiKitError(
            f"ASN.1 DER outer length {total} != PKCS#7 blob size {len(der_bytes)}"
        )


def splice_pkcs7_bytes(pe_bytes: bytes, pkcs7_der: bytes) -> bytes:
    """
    Embeds a detached DER PKCS#7 `SignedData` blob into `WIN_CERTIFICATE` (`DataDirectory[4]`)
    with 8-byte alignment and updates PE `CheckSum` while preserving Authenticode SHA-256.
    """
    _validate_der_sequence(pkcs7_der)
    layout = parse_pe32_plus(pe_bytes)
    pre_digest = compute_authenticode_sha256(pe_bytes)

    base_end = (
        layout.cert_table_offset
        if (layout.cert_table_offset > 0 and layout.cert_table_size > 0)
        else len(pe_bytes)
    )
    buf = bytearray(pe_bytes[:base_end])
    aligned_off = align_up(len(buf), 8)
    if aligned_off > len(buf):
        buf.extend(b"\x00" * (aligned_off - len(buf)))

    raw_cert_len = 8 + len(pkcs7_der)
    padded_cert_len = align_up(raw_cert_len, 8)
    win_cert = (
        struct.pack(
            "<IHH",
            padded_cert_len,
            WIN_CERT_REVISION_2_0,
            WIN_CERT_TYPE_PKCS_SIGNED_DATA,
        )
        + pkcs7_der
        + b"\x00" * (padded_cert_len - raw_cert_len)
    )

    cert_file_offset = len(buf)
    buf.extend(win_cert)
    struct.pack_into(
        "<II", buf, layout.security_dir_offset, cert_file_offset, padded_cert_len
    )
    csum = compute_pe_checksum(bytes(buf), layout.checksum_offset)
    struct.pack_into("<I", buf, layout.checksum_offset, csum)

    signed_bytes = bytes(buf)
    post_digest = compute_authenticode_sha256(signed_bytes)
    if pre_digest != post_digest:
        raise UefiKitError(
            "internal error: Authenticode SHA-256 changed across PKCS#7 splice"
        )
    return signed_bytes


def extract_win_certificate(pe_bytes: bytes) -> bytes:
    layout = parse_pe32_plus(pe_bytes)
    if layout.cert_table_offset == 0 or layout.cert_table_size < 16:
        raise UefiKitError("PE32+ image carries no WIN_CERTIFICATE signature")
    if layout.cert_table_offset % 8 != 0:
        raise UefiKitError("WIN_CERTIFICATE offset is not 8-byte aligned")
    blob = pe_bytes[
        layout.cert_table_offset : layout.cert_table_offset + layout.cert_table_size
    ]
    (dw_len, w_rev, w_type) = struct.unpack_from("<IHH", blob, 0)
    if w_rev != WIN_CERT_REVISION_2_0 or w_type != WIN_CERT_TYPE_PKCS_SIGNED_DATA:
        raise UefiKitError(
            f"unexpected WIN_CERTIFICATE rev=0x{w_rev:04X} type=0x{w_type:04X}"
        )
    if dw_len < 16 or dw_len > len(blob):
        raise UefiKitError("WIN_CERTIFICATE dwLength out of bounds")
    # Parse exact DER outer length to strip trailing 8-byte alignment padding
    der_region = blob[8:dw_len]
    if der_region[0] != 0x30:
        raise UefiKitError("WIN_CERTIFICATE payload is not ASN.1 DER")
    lb = der_region[1]
    if lb < 0x80:
        der_len = 2 + lb
    else:
        n = lb & 0x7F
        der_len = 2 + n + int.from_bytes(der_region[2 : 2 + n], "big")
    der = der_region[:der_len]
    _validate_der_sequence(der)
    return der


# ---------------------------------------------------------------------------
# 5. Deterministic TPM 2.0 `PCR0..PCR7` UEFI Secure Boot Simulator & Verifier
# ---------------------------------------------------------------------------


def _pcr_extend_sha256(current_pcr: bytes, event_digest: bytes) -> bytes:
    return hashlib.sha256(current_pcr + event_digest).digest()


def verify_tpm2_secure_boot_pcrs(
    efi_bytes: bytes,
    kernel_bytes: bytes = b"\x7fELF-wmos-v83-kernel-image",
    secure_boot_enabled: bool = True,
    db_authority_cn: str = "Microsoft Windows UEFI CA 2023",
    dbx_revoked_sha256: Sequence[str] = (),
    min_sbat_generation: int = 1,
) -> Dict[str, Any]:
    """
    Simulates TCG PC Client Platform Firmware Profile SHA-256 measurements into `PCR0..PCR7`
    and enforces Secure Boot, `WIN_CERTIFICATE`, `NX_COMPAT`, `W^X`, `dbx`, and `SbatLevel` policy.
    """
    reasons: List[str] = []
    layout = parse_pe32_plus(efi_bytes)

    expected_csum = compute_pe_checksum(efi_bytes, layout.checksum_offset)
    if layout.checksum != expected_csum:
        reasons.append("pe_checksum_mismatch")
    if not layout.nx_compat:
        reasons.append("missing_nx_compat")
    if not layout.wx_clean:
        reasons.append("wx_section_violation")
    if not secure_boot_enabled:
        reasons.append("secure_boot_disabled")

    auth_sha256 = compute_authenticode_sha256(efi_bytes)
    kernel_sha256 = hashlib.sha256(kernel_bytes).hexdigest()

    revoked_lower = {d.strip().lower() for d in dbx_revoked_sha256 if d.strip()}
    if auth_sha256.lower() in revoked_lower:
        reasons.append("efi_authenticode_revoked_by_dbx")
    if kernel_sha256.lower() in revoked_lower:
        reasons.append("kernel_digest_revoked_by_dbx")

    try:
        cert_der = extract_win_certificate(efi_bytes)
    except UefiKitError as exc:
        cert_der = b""
        reasons.append(f"missing_or_invalid_pkcs7:{exc}")

    try:
        sbat_report = verify_sbat_bytes(efi_bytes, min_generation=min_sbat_generation)
    except UefiKitError as exc:
        sbat_report = {"valid": False, "error": str(exc)}
        reasons.append(f"sbat_policy_failed:{exc}")

    pcrs: List[bytes] = [b"\x00" * 32 for _ in range(8)]
    event_log: List[Dict[str, Any]] = []

    def record_event(
        pcr_index: int, event_type: int, label: str, digest_bytes: bytes
    ) -> None:
        pcrs[pcr_index] = _pcr_extend_sha256(pcrs[pcr_index], digest_bytes)
        event_log.append(
            {
                "pcr": pcr_index,
                "event_type": f"0x{event_type:08X}",
                "label": label,
                "digest_sha256": digest_bytes.hex(),
                "pcr_after": pcrs[pcr_index].hex(),
            }
        )

    def record_data(pcr_index: int, event_type: int, label: str, payload: bytes) -> None:
        record_event(pcr_index, event_type, label, hashlib.sha256(payload).digest())

    # PCR0: Platform Firmware S-CRTM & DXE Firmware Volume
    record_data(0, EV_S_CRTM_VERSION, "S-CRTM UEFI PI 1.8", b"WMOS-OVMF-CRTM-2026")
    record_data(0, EV_POST_CODE, "DXE_FV_MAIN", b"UEFI-DXE-CORE-VOLUME-V83")
    record_data(0, EV_SEPARATOR, "EV_SEPARATOR", b"\x00\x00\x00\x00")

    # PCR1: Platform Configuration / SMBIOS / CPU Microcode
    record_data(1, EV_CPU_MICROCODE, "CPU_MICROCODE_PATCH", b"MICROCODE-REV-2026-05")
    record_data(1, EV_EFI_HANDOFF_TABLES2, "ACPI_RSDP_SMBIOS3", b"ACPI6.5+SMBIOS3.7")
    record_data(1, EV_SEPARATOR, "EV_SEPARATOR", b"\x00\x00\x00\x00")

    # PCR2: UEFI DXE / GOP / VirtIO Drivers
    record_data(
        2,
        EV_EFI_BOOT_SERVICES_DRIVER,
        "VirtioGpuDxe.efi",
        b"UEFI-DRIVER-VIRTIO-GPU-DXE",
    )
    record_data(2, EV_SEPARATOR, "EV_SEPARATOR", b"\x00\x00\x00\x00")

    # PCR3: Driver Config Separator
    record_data(3, EV_SEPARATOR, "EV_SEPARATOR", b"\x00\x00\x00\x00")

    # PCR4: Boot Manager Code & PE32+ Authenticode Digest + Chained Kernel ELF
    record_data(
        4,
        EV_EFI_ACTION,
        "Calling EFI Application from Boot Option",
        b"Calling EFI Application from Boot Option",
    )
    record_event(
        4,
        EV_EFI_BOOT_SERVICES_APPLICATION,
        "BOOT_EFI_PE32PLUS_AUTHENTICODE",
        bytes.fromhex(auth_sha256),
    )
    record_data(4, EV_SEPARATOR, "EV_SEPARATOR", b"\x00\x00\x00\x00")
    record_event(
        4,
        EV_IPL,
        "WMOS_KERNEL_ELF_MEASUREMENT",
        bytes.fromhex(kernel_sha256),
    )

    # PCR5: GPT Partition Table & ExitBootServices lifecycle
    record_data(5, EV_EFI_GPT_EVENT, "EFI_SYSTEM_PARTITION_GPT", b"ESP-FAT32-WMOS-GPT")
    record_data(
        5,
        EV_EFI_ACTION,
        "Exit Boot Services Returned with Success",
        b"Exit Boot Services Returned with Success",
    )

    # PCR6: Host Platform Manufacturer State
    record_data(6, EV_SEPARATOR, "EV_SEPARATOR", b"\x00\x00\x00\x00")

    # PCR7: UEFI Secure Boot Policy + Authority + dbx + SbatLevel
    record_data(
        7,
        EV_EFI_VARIABLE_DRIVER_CONFIG,
        "SecureBoot",
        b"\x01" if secure_boot_enabled else b"\x00",
    )
    record_data(
        7,
        EV_EFI_VARIABLE_DRIVER_CONFIG,
        "PK",
        b"PK:WMOS-Platform-Root-CA-2026",
    )
    record_data(
        7,
        EV_EFI_VARIABLE_DRIVER_CONFIG,
        "KEK",
        b"KEK:Microsoft Corporation KEK 2K CA 2023",
    )
    record_data(
        7,
        EV_EFI_VARIABLE_DRIVER_CONFIG,
        "db",
        f"db:{db_authority_cn}".encode("utf-8"),
    )
    dbx_blob = ",".join(sorted(revoked_lower)).encode("utf-8")
    record_data(7, EV_EFI_VARIABLE_DRIVER_CONFIG, "dbx", b"dbx:" + dbx_blob)
    sbat_policy_blob = f"sbat,1\nwmos,{min_sbat_generation}\n".encode("utf-8")
    record_data(7, EV_EFI_VARIABLE_DRIVER_CONFIG, "SbatLevel", sbat_policy_blob)
    record_data(7, EV_SEPARATOR, "EV_SEPARATOR", b"\x00\x00\x00\x00")
    record_data(
        7,
        EV_EFI_VARIABLE_AUTHORITY,
        db_authority_cn,
        db_authority_cn.encode("utf-8") + cert_der,
    )

    pcr_map = {f"PCR{i}": pcrs[i].hex() for i in range(8)}
    return {
        "passed": len(reasons) == 0,
        "reasons": reasons,
        "architecture": layout.machine_name,
        "authenticode_sha256": auth_sha256,
        "kernel_sha256": kernel_sha256,
        "sbat": sbat_report,
        "pcrs": pcr_map,
        "event_count": len(event_log),
        "events": event_log,
    }


# ---------------------------------------------------------------------------
# 6. Synthetic Clean PE32+ & DER PKCS#7 Builders for `--self-test`
# ---------------------------------------------------------------------------


def _der_tlv(tag: int, body: bytes) -> bytes:
    n = len(body)
    if n < 0x80:
        length = bytes([n])
    elif n <= 0xFF:
        length = bytes([0x81, n])
    else:
        length = bytes([0x82, (n >> 8) & 0xFF, n & 0xFF])
    return bytes([tag]) + length + body


def build_synthetic_pkcs7_der(authenticode_sha256_hex: str) -> bytes:
    """
    Constructs a valid ASN.1 DER PKCS#7 `ContentInfo` (`SignedData` OID `1.2.840.113549.1.7.2`)
    binding the Authenticode SHA-256 digest without embedding any PEM private key material.
    """
    # OID 1.2.840.113549.1.7.2 (pkcs7-signedData)
    oid_signed_data = bytes(
        [0x06, 0x09, 0x2A, 0x86, 0x48, 0x86, 0xF7, 0x0D, 0x01, 0x07, 0x02]
    )
    # OID 2.16.840.1.101.3.4.2.1 (id-sha256)
    oid_sha256 = bytes(
        [0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01]
    )
    version_int = bytes([0x02, 0x01, 0x01])
    alg_set = _der_tlv(0x31, _der_tlv(0x30, oid_sha256 + bytes([0x05, 0x00])))
    digest_octet = _der_tlv(0x04, bytes.fromhex(authenticode_sha256_hex))
    authority_utf8 = _der_tlv(0x0C, b"Microsoft Windows UEFI CA 2023 (Test Envelope)")
    spc_content = _der_tlv(0x30, authority_utf8 + digest_octet)
    signer_infos = _der_tlv(0x31, _der_tlv(0x30, version_int + digest_octet))
    signed_data_seq = _der_tlv(
        0x30, version_int + alg_set + spc_content + signer_infos
    )
    return _der_tlv(0x30, oid_signed_data + _der_tlv(0xA0, signed_data_seq))


def build_synthetic_efi_pe32_plus(
    machine: int = IMAGE_FILE_MACHINE_AMD64,
    nx_compat: bool = True,
    inject_wx_violation: bool = False,
) -> bytes:
    """Synthesizes a minimal spec-valid 64-bit `PE32+` `BOOTX64.EFI` (`W^X` + `NX_COMPAT`)."""
    pe_off = 0x80
    opt_size = 240  # Standard 112-byte PE32+ header + 16 * 8-byte DataDirectories
    size_of_headers = 0x400
    sec_align = 0x1000
    file_align = 0x200

    buf = bytearray(size_of_headers)
    buf[0:2] = MZ_MAGIC
    struct.pack_into("<I", buf, 0x3C, pe_off)
    buf[pe_off : pe_off + 4] = PE_SIGNATURE

    coff_off = pe_off + 4
    num_sections = 2
    chars = IMAGE_FILE_EXECUTABLE_IMAGE | IMAGE_FILE_LARGE_ADDRESS_AWARE
    struct.pack_into(
        "<HHIIIHH",
        buf,
        coff_off,
        machine,
        num_sections,
        0x6825_0000,
        0,
        0,
        opt_size,
        chars,
    )

    opt_off = coff_off + 20
    dll_chars = (
        IMAGE_DLLCHARACTERISTICS_HIGH_ENTROPY_VA | IMAGE_DLLCHARACTERISTICS_DYNAMIC_BASE
    )
    if nx_compat:
        dll_chars |= IMAGE_DLLCHARACTERISTICS_NX_COMPAT

    # Standard PE32+ fields (24 bytes)
    struct.pack_into(
        "<HBBIIIII",
        buf,
        opt_off,
        PE32_PLUS_MAGIC,
        14,
        0,
        0x200,  # SizeOfCode
        0x200,  # SizeOfInitializedData
        0,
        0x1000,  # AddressOfEntryPoint
        0x1000,  # BaseOfCode
    )
    # Windows-specific PE32+ fields
    struct.pack_into("<Q", buf, opt_off + 24, 0x0000_0001_4000_0000)  # ImageBase
    struct.pack_into("<II", buf, opt_off + 32, sec_align, file_align)
    struct.pack_into(
        "<IIIHH",
        buf,
        opt_off + 56,
        0x3000,  # SizeOfImage (headers + .text + .rdata)
        size_of_headers,
        0,  # CheckSum placeholder
        IMAGE_SUBSYSTEM_EFI_APPLICATION,
        dll_chars,
    )
    struct.pack_into("<I", buf, opt_off + 108, 16)  # NumberOfRvaAndSizes

    sec_table_off = opt_off + opt_size
    text_chars = IMAGE_SCN_CNT_CODE | IMAGE_SCN_MEM_READ | IMAGE_SCN_MEM_EXECUTE
    if inject_wx_violation:
        text_chars |= IMAGE_SCN_MEM_WRITE
    rdata_chars = IMAGE_SCN_CNT_INITIALIZED_DATA | IMAGE_SCN_MEM_READ

    # Section 0: .text @ VA 0x1000, Raw 0x400, Size 0x200
    struct.pack_into(
        "<8sIIIIIIHHI",
        buf,
        sec_table_off,
        b".text\x00\x00\x00",
        32,
        0x1000,
        0x200,
        0x400,
        0,
        0,
        0,
        0,
        text_chars,
    )
    # Section 1: .rdata @ VA 0x2000, Raw 0x600, Size 0x200
    struct.pack_into(
        "<8sIIIIIIHHI",
        buf,
        sec_table_off + 40,
        b".rdata\x00\x00",
        48,
        0x2000,
        0x200,
        0x600,
        0,
        0,
        0,
        0,
        rdata_chars,
    )

    # Append .text (0x200) and .rdata (0x200)
    text_section = (
        b"\x48\x31\xc0\xc3" if machine == IMAGE_FILE_MACHINE_AMD64 else b"\x00\x00\x80\xd2\xc0\x03\x5f\xd6"
    ).ljust(0x200, b"\x00")
    rdata_section = b"WMOS UEFI Bootloader v87.0.0\x00".ljust(0x200, b"\x00")
    buf.extend(text_section)
    buf.extend(rdata_section)

    csum = compute_pe_checksum(bytes(buf), opt_off + 64)
    struct.pack_into("<I", buf, opt_off + 64, csum)
    return bytes(buf)


def run_selftest() -> int:
    with tempfile.TemporaryDirectory(prefix="wmos_uefi_ca_") as tmp:
        tmp_dir = pathlib.Path(tmp)

        # 0. Verify negative W^X gate blocks writable+executable EFI binaries
        bad_wx = build_synthetic_efi_pe32_plus(inject_wx_violation=True)
        bad_wx_sbat = inject_sbat_bytes(bad_wx, version=TOOL_VERSION)
        bad_path = tmp_dir / "BAD_WX.EFI"
        bad_path.write_bytes(bad_wx_sbat)
        wx_rejected = False
        try:
            pack_submission_dossier(bad_path, tmp_dir / "bad_out")
        except UefiKitError:
            wx_rejected = True
        if not wx_rejected:
            raise AssertionError("pack-submission failed to reject W+X section")

        # 1. Synthesize clean W^X + NX_COMPAT PE32+ BOOTX64.EFI & BOOTAA64.EFI
        raw_x64 = build_synthetic_efi_pe32_plus(machine=IMAGE_FILE_MACHINE_AMD64)
        raw_arm64 = build_synthetic_efi_pe32_plus(machine=IMAGE_FILE_MACHINE_ARM64)
        arm64_sbat = inject_sbat_bytes(raw_arm64, version=TOOL_VERSION)
        if not verify_sbat_bytes(arm64_sbat)["valid"]:
            raise AssertionError("ARM64 BOOTAA64.EFI .sbat verification failed")

        # 2. inject-sbat -> verify-sbat on BOOTX64.EFI
        sbat_efi = inject_sbat_bytes(raw_x64, version=TOOL_VERSION, generation=1)
        sbat_info = verify_sbat_bytes(sbat_efi, min_generation=1)
        if not sbat_info["valid"] or len(sbat_info["records"]) != 2:
            raise AssertionError("BOOTX64.EFI .sbat verification failed")

        efi_path = tmp_dir / "BOOTX64.EFI"
        efi_path.write_bytes(sbat_efi)

        # 3. pack-submission -> MSCF .cab round-trip extraction & CFDATA checksum tamper test
        sub_dir = tmp_dir / "submission"
        packed = pack_submission_dossier(efi_path, sub_dir)
        cab_path = pathlib.Path(packed["cab_path"])
        cab_raw = cab_path.read_bytes()
        if cab_raw[:4] != CAB_SIGNATURE:
            raise AssertionError("generated submission archive lacks MSCF header")

        extracted = parse_cab_archive(cab_raw)
        if set(extracted.keys()) != {
            "BOOTX64.EFI",
            "submission_manifest.json",
            "uefi_ca_questionnaire.md",
        }:
            raise AssertionError(f"unexpected CAB entries: {sorted(extracted.keys())}")
        if extracted["BOOTX64.EFI"] != sbat_efi:
            raise AssertionError("CAB round-trip corrupted BOOTX64.EFI bytes")

        tampered_cab = bytearray(cab_raw)
        tampered_cab[-1] ^= 0xFF
        cab_tamper_caught = False
        try:
            parse_cab_archive(bytes(tampered_cab))
        except UefiKitError:
            cab_tamper_caught = True
        if not cab_tamper_caught:
            raise AssertionError("CAB parser failed to detect CFDATA payload corruption")

        # 4. splice-pkcs7 -> verify WIN_CERTIFICATE & Authenticode digest invariance
        pre_auth_digest = compute_authenticode_sha256(sbat_efi)
        pkcs7_der = build_synthetic_pkcs7_der(pre_auth_digest)
        signed_efi = splice_pkcs7_bytes(sbat_efi, pkcs7_der)
        post_auth_digest = compute_authenticode_sha256(signed_efi)
        if pre_auth_digest != post_auth_digest:
            raise AssertionError("Authenticode digest mutated after PKCS#7 splice")
        if extract_win_certificate(signed_efi) != pkcs7_der:
            raise AssertionError("extracted WIN_CERTIFICATE DER mismatch")

        # 5. verify-tpm-pcrs -> positive baseline + dbx revocation + stripped .sbat tamper checks
        kernel_elf = b"\x7fELF\x02\x01\x01\x00wmos-v87.0.0-dual-arch-kernel"
        tpm_ok = verify_tpm2_secure_boot_pcrs(
            signed_efi,
            kernel_bytes=kernel_elf,
            secure_boot_enabled=True,
            dbx_revoked_sha256=(),
            min_sbat_generation=1,
        )
        if not tpm_ok["passed"]:
            raise AssertionError(f"clean TPM2 PCR verification failed: {tpm_ok['reasons']}")
        for idx in range(8):
            if tpm_ok["pcrs"][f"PCR{idx}"] == "00" * 32:
                raise AssertionError(f"PCR{idx} remained unextended all-zero")

        # Tamper A: dbx revokes BOOTX64.EFI Authenticode SHA-256
        tpm_dbx = verify_tpm2_secure_boot_pcrs(
            signed_efi,
            kernel_bytes=kernel_elf,
            dbx_revoked_sha256=[post_auth_digest],
            min_sbat_generation=1,
        )
        if tpm_dbx["passed"] or "efi_authenticode_revoked_by_dbx" not in tpm_dbx["reasons"]:
            raise AssertionError("TPM2 verifier failed to block dbx-revoked EFI digest")

        # Tamper B: SbatLevel revokes generation 1 (requires generation >= 2)
        tpm_sbat_gen = verify_tpm2_secure_boot_pcrs(
            signed_efi,
            kernel_bytes=kernel_elf,
            min_sbat_generation=2,
        )
        if tpm_sbat_gen["passed"]:
            raise AssertionError("TPM2 verifier failed to enforce SbatLevel generation floor")

        # Tamper C: .sbat stripped from signed EFI binary
        no_sbat_signed = splice_pkcs7_bytes(
            raw_x64, build_synthetic_pkcs7_der(compute_authenticode_sha256(raw_x64))
        )
        tpm_no_sbat = verify_tpm2_secure_boot_pcrs(
            no_sbat_signed,
            kernel_bytes=kernel_elf,
            min_sbat_generation=1,
        )
        if tpm_no_sbat["passed"]:
            raise AssertionError("TPM2 verifier failed to reject stripped-.sbat EFI binary")

    print("WMOS_MSFT_UEFI_CA_KIT_SELFTEST_PASS")
    return 0


# ---------------------------------------------------------------------------
# 7. Command-Line Interface
# ---------------------------------------------------------------------------


def build_arg_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        description="WMOS Microsoft UEFI Third-Party CA Submission & TPM2 PCR Verifier Kit"
    )
    p.add_argument(
        "--self-test",
        action="store_true",
        help="Run end-to-end PE32+/SBAT/CAB/PKCS#7/TPM2 self-test",
    )
    sub = p.add_subparsers(dest="command")

    p_inj = sub.add_parser("inject-sbat", help="Inject or update .sbat section in PE32+ EFI")
    p_inj.add_argument("input_efi", type=pathlib.Path)
    p_inj.add_argument("-o", "--output", type=pathlib.Path, required=True)
    p_inj.add_argument("--version", default=TOOL_VERSION)
    p_inj.add_argument("--generation", type=int, default=1)
    p_inj.add_argument("--vendor", default=DEFAULT_VENDOR_NAME)
    p_inj.add_argument("--package", default=DEFAULT_PACKAGE_NAME)
    p_inj.add_argument("--url", default=DEFAULT_VENDOR_URL)

    p_ver = sub.add_parser("verify-sbat", help="Verify .sbat section and PE CheckSum")
    p_ver.add_argument("input_efi", type=pathlib.Path)
    p_ver.add_argument("--min-generation", type=int, default=1)

    p_pack = sub.add_parser(
        "pack-submission",
        help="Verify W^X/NX_COMPAT/SBAT and generate Microsoft UEFI CA .cab dossier",
    )
    p_pack.add_argument("input_efi", type=pathlib.Path)
    p_pack.add_argument("--out-dir", type=pathlib.Path, required=True)
    p_pack.add_argument("--cab-name", default="wmos_uefi_submission.cab")
    p_pack.add_argument("--version", default=TOOL_VERSION)

    p_spl = sub.add_parser(
        "splice-pkcs7",
        help="Splice detached DER PKCS#7 into PE32+ WIN_CERTIFICATE DataDirectory[4]",
    )
    p_spl.add_argument("input_efi", type=pathlib.Path)
    p_spl.add_argument("--pkcs7", type=pathlib.Path, required=True)
    p_spl.add_argument("-o", "--output", type=pathlib.Path, required=True)

    p_tpm = sub.add_parser(
        "verify-tpm-pcrs",
        help="Simulate & verify TPM 2.0 PCR0..PCR7 UEFI Secure Boot measurements",
    )
    p_tpm.add_argument("input_efi", type=pathlib.Path)
    p_tpm.add_argument("--kernel", type=pathlib.Path, default=None)
    p_tpm.add_argument("--dbx-sha256", action="append", default=[])
    p_tpm.add_argument("--min-sbat-gen", type=int, default=1)
    p_tpm.add_argument("--secure-boot", type=int, choices=(0, 1), default=1)

    return p


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return run_selftest()

    if args.command == "inject-sbat":
        updated = inject_sbat_bytes(
            args.input_efi.read_bytes(),
            version=args.version,
            generation=args.generation,
            vendor_name=args.vendor,
            package_name=args.package,
            vendor_url=args.url,
        )
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_bytes(updated)
        print(
            json.dumps(
                {
                    "output": str(args.output),
                    "authenticode_sha256": compute_authenticode_sha256(updated),
                },
                indent=2,
            )
        )
        return 0

    if args.command == "verify-sbat":
        rep = verify_sbat_bytes(
            args.input_efi.read_bytes(), min_generation=args.min_generation
        )
        print(json.dumps(rep, indent=2))
        return 0

    if args.command == "pack-submission":
        rep = pack_submission_dossier(
            args.input_efi,
            args.out_dir,
            cab_name=args.cab_name,
            version=args.version,
        )
        print(json.dumps(rep, indent=2))
        return 0

    if args.command == "splice-pkcs7":
        signed = splice_pkcs7_bytes(
            args.input_efi.read_bytes(),
            args.pkcs7.read_bytes(),
        )
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_bytes(signed)
        print(
            json.dumps(
                {
                    "output": str(args.output),
                    "authenticode_sha256": compute_authenticode_sha256(signed),
                    "size_bytes": len(signed),
                },
                indent=2,
            )
        )
        return 0

    if args.command == "verify-tpm-pcrs":
        kbytes = (
            args.kernel.read_bytes()
            if args.kernel is not None
            else b"\x7fELF-wmos-v83-kernel-image"
        )
        rep = verify_tpm2_secure_boot_pcrs(
            args.input_efi.read_bytes(),
            kernel_bytes=kbytes,
            secure_boot_enabled=(args.secure_boot == 1),
            dbx_revoked_sha256=args.dbx_sha256,
            min_sbat_generation=args.min_sbat_gen,
        )
        print(json.dumps(rep, indent=2))
        return 0 if rep["passed"] else 1

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
