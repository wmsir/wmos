#!/usr/bin/env python3
"""
WMOS v49.0.0 UEFI Secure Boot Shim SBAT & Microsoft Third-Party CA / EV Signing Submission Packager.

Stdlib-only Python 3 tool implementing:
  1. Standards-compliant UEFI Shim SBAT (`.sbat` CSV) metadata generator & validator
     (`sbat,1,SBAT Version,sbat,1,...` + `wmos.limine,1,WMOS Project,wmos,49.0.0,...`).
  2. PE32+ `.efi` compliance auditor enforcing Microsoft UEFI CA 2023 policy:
     - `IMAGE_DOS_SIGNATURE` (`MZ` / `0x5A4D`) & `PE\0\0` header integrity
     - `PE32+` optional header magic (`0x020B`)
     - `IMAGE_FILE_MACHINE_AMD64` (`0x8664`) or `IMAGE_FILE_MACHINE_ARM64` (`0xAA64`)
     - `IMAGE_SUBSYSTEM_EFI_APPLICATION` (`10`)
     - `IMAGE_DLLCHARACTERISTICS_NX_COMPAT` (`0x0100`)
     - `SectionAlignment >= 4096` (4 KiB page-aligned sections for UEFI NX enforcement)
     - Strict W^X section permission separation (no section both writable and executable)
     - Real Microsoft PE/COFF Authenticode SHA-256 digest calculation
     - Embedded `.sbat` section extraction & CSV validation when present
  3. Reproducible EV Code Signing submission bundle generator:
     `sbat.csv`, `ev_submission_manifest.json`, and `SIGNING_CHECKLIST.md`.
  4. Built-in `--self-test` verifying a valid minimal PE32+ EFI image and rejecting an
     intentionally non-compliant 512B-aligned image.

Usage:
  python3 tools/wmos_uefi_submission.py generate-sbat --output sbat.csv
  python3 tools/wmos_uefi_submission.py audit BOOTX64.EFI
  python3 tools/wmos_uefi_submission.py package --efi BOOTX64.EFI --out-dir ./uefi-ev-bundle
  python3 tools/wmos_uefi_submission.py --self-test
"""

from __future__ import annotations

import argparse
import csv
from dataclasses import dataclass
import hashlib
import io
import json
import os
import pathlib
import re
import struct
import sys
import tempfile
from typing import Any, Dict, List, Optional, Sequence, Tuple


DEFAULT_WMOS_VERSION = "49.0.0"
DEFAULT_SBAT_GENERATION = 1
DEFAULT_SBAT_COMPONENT = "wmos.limine"
DEFAULT_VENDOR_NAME = "WMOS Project"
DEFAULT_VENDOR_PACKAGE = "wmos"
DEFAULT_VENDOR_URL = "https://wmos.dev/security/sbat"
SBAT_SPEC_URL = "https://github.com/rhboot/shim/blob/main/SBAT.md"
DEFAULT_REPRODUCIBLE_TIMESTAMP = "2026-01-01T00:00:00Z"

# PE/COFF constants
IMAGE_DOS_SIGNATURE = 0x5A4D  # b"MZ"
IMAGE_NT_SIGNATURE = b"PE\x00\x00"
IMAGE_NT_OPTIONAL_HDR64_MAGIC = 0x020B
IMAGE_FILE_MACHINE_AMD64 = 0x8664
IMAGE_FILE_MACHINE_ARM64 = 0xAA64
ALLOWED_UEFI_MACHINES: Dict[int, str] = {
    IMAGE_FILE_MACHINE_AMD64: "AMD64 (x86_64)",
    IMAGE_FILE_MACHINE_ARM64: "ARM64 (aarch64)",
}
IMAGE_SUBSYSTEM_EFI_APPLICATION = 10
IMAGE_DLLCHARACTERISTICS_NX_COMPAT = 0x0100
MIN_UEFI_CA_2023_SECTION_ALIGNMENT = 4096
IMAGE_SCN_MEM_EXECUTE = 0x20000000
IMAGE_SCN_MEM_READ = 0x40000000
IMAGE_SCN_MEM_WRITE = 0x80000000

_COMPONENT_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")


def _is_power_of_two(val: int) -> bool:
    return val > 0 and (val & (val - 1)) == 0


# ---------------------------------------------------------------------------
# 1. UEFI Shim SBAT (.sbat CSV) Metadata Generator & Validator
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class SbatEntry:
    component_name: str
    component_generation: int
    vendor_name: str
    vendor_package_name: str
    vendor_version: str
    vendor_url: str

    def to_row(self) -> List[str]:
        return [
            self.component_name,
            str(self.component_generation),
            self.vendor_name,
            self.vendor_package_name,
            self.vendor_version,
            self.vendor_url,
        ]

    def to_dict(self) -> Dict[str, Any]:
        return {
            "component_name": self.component_name,
            "component_generation": self.component_generation,
            "vendor_name": self.vendor_name,
            "vendor_package_name": self.vendor_package_name,
            "vendor_version": self.vendor_version,
            "vendor_url": self.vendor_url,
        }


def default_sbat_entries(
    version: str = DEFAULT_WMOS_VERSION,
    generation: int = DEFAULT_SBAT_GENERATION,
    component_name: str = DEFAULT_SBAT_COMPONENT,
    vendor_name: str = DEFAULT_VENDOR_NAME,
    vendor_package: str = DEFAULT_VENDOR_PACKAGE,
    vendor_url: str = DEFAULT_VENDOR_URL,
) -> List[SbatEntry]:
    if generation < 1:
        raise ValueError("SBAT component_generation must be >= 1")
    return [
        SbatEntry(
            component_name="sbat",
            component_generation=1,
            vendor_name="SBAT Version",
            vendor_package_name="sbat",
            vendor_version="1",
            vendor_url=SBAT_SPEC_URL,
        ),
        SbatEntry(
            component_name=component_name,
            component_generation=generation,
            vendor_name=vendor_name,
            vendor_package_name=vendor_package,
            vendor_version=version,
            vendor_url=vendor_url,
        ),
    ]


def render_sbat_csv(entries: Sequence[SbatEntry]) -> str:
    """Renders RFC 4180 LF-terminated UEFI Shim `.sbat` CSV metadata."""
    buf = io.StringIO()
    writer = csv.writer(buf, lineterminator="\n", quoting=csv.QUOTE_MINIMAL)
    for entry in entries:
        writer.writerow(entry.to_row())
    return buf.getvalue()


def validate_sbat_csv(csv_text: str) -> Dict[str, Any]:
    """Validates UEFI Shim SBAT v1 CSV syntax, header row, generations, and uniqueness."""
    errors: List[str] = []
    entries: List[SbatEntry] = []

    if "\r" in csv_text:
        errors.append("SBAT CSV must use LF line endings without CR bytes")

    raw_lines = [ln for ln in csv_text.split("\n") if ln != ""]
    if not raw_lines:
        return {"valid": False, "errors": ["SBAT CSV is empty"], "entries": []}

    reader = csv.reader(io.StringIO("\n".join(raw_lines)))
    seen_components = set()
    for idx, row in enumerate(reader, start=1):
        if len(row) != 6:
            errors.append(f"Row {idx}: expected 6 comma-separated SBAT fields, got {len(row)}")
            continue
        comp, gen_str, vendor, pkg, ver, url = row
        if not _COMPONENT_NAME_RE.fullmatch(comp):
            errors.append(f"Row {idx}: invalid component_name {comp!r}")
        if comp in seen_components:
            errors.append(f"Row {idx}: duplicate component_name {comp!r}")
        seen_components.add(comp)

        try:
            gen_val = int(gen_str)
            if gen_val < 1:
                raise ValueError("generation < 1")
        except ValueError:
            errors.append(f"Row {idx}: component_generation must be positive integer, got {gen_str!r}")
            gen_val = 0

        if not vendor.strip() or not pkg.strip() or not ver.strip():
            errors.append(f"Row {idx}: vendor_name, vendor_package_name, and vendor_version must be non-empty")
        if not url.startswith(("https://", "http://", "mailto:")):
            errors.append(f"Row {idx}: vendor_url must use https://, http://, or mailto:, got {url!r}")

        if idx == 1 and (comp != "sbat" or gen_val != 1):
            errors.append("Row 1 must declare SBAT metadata version ('sbat,1,...')")

        entries.append(
            SbatEntry(
                component_name=comp,
                component_generation=gen_val,
                vendor_name=vendor,
                vendor_package_name=pkg,
                vendor_version=ver,
                vendor_url=url,
            )
        )

    if len(entries) < 2 and not errors:
        errors.append("SBAT CSV should contain the sbat version row plus at least one bootloader component entry")

    return {
        "valid": len(errors) == 0,
        "errors": errors,
        "entries": [e.to_dict() for e in entries],
    }


# ---------------------------------------------------------------------------
# 2. PE32+ EFI Binary Auditor (Microsoft UEFI CA 2023 Policy)
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class AuditCheck:
    name: str
    passed: bool
    severity: str  # "error" or "info"
    expected: str
    actual: str
    detail: str

    def to_dict(self) -> Dict[str, Any]:
        return {
            "name": self.name,
            "passed": self.passed,
            "severity": self.severity,
            "expected": self.expected,
            "actual": self.actual,
            "detail": self.detail,
        }


def _compute_authenticode_sha256(
    data: bytes,
    checksum_off: int,
    cert_dir_off: int,
    has_cert_dir: bool,
    size_of_headers: int,
    cert_table_size: int,
    sections_raw: Sequence[Tuple[int, int]],
) -> str:
    """Computes the Microsoft PE/COFF Authenticode SHA-256 image digest."""
    h = hashlib.sha256()
    h.update(data[0:checksum_off])
    if has_cert_dir:
        h.update(data[checksum_off + 4 : cert_dir_off])
        h.update(data[cert_dir_off + 8 : size_of_headers])
    else:
        h.update(data[checksum_off + 4 : size_of_headers])

    hashed_bytes = size_of_headers
    for ptr_raw, size_raw in sorted(sections_raw, key=lambda pair: pair[0]):
        h.update(data[ptr_raw : ptr_raw + size_raw])
        hashed_bytes += size_raw

    extra_len = len(data) - cert_table_size - hashed_bytes
    if extra_len > 0:
        h.update(data[hashed_bytes : hashed_bytes + extra_len])
    return h.hexdigest()


def audit_pe32plus_efi(
    data: bytes,
    filename: str = "<memory>",
    require_embedded_sbat: bool = False,
) -> Dict[str, Any]:
    """
    Audits a PE32+ `.efi` binary against Microsoft UEFI CA 2023 & Shim SBAT submission policy.

    Checks:
      - IMAGE_DOS_SIGNATURE (`MZ` / 0x5A4D)
      - PE\\0\\0 signature
      - PE32+ optional header magic (0x020B)
      - Machine AMD64 (0x8664) or ARM64 (0xAA64)
      - Subsystem == IMAGE_SUBSYSTEM_EFI_APPLICATION (10)
      - DllCharacteristics has IMAGE_DLLCHARACTERISTICS_NX_COMPAT (0x0100)
      - SectionAlignment >= 4096 (4 KiB) and power of 2
      - Strict W^X section permission separation & bounds/VA alignment
      - Optional embedded `.sbat` section CSV validation
    """
    checks: List[AuditCheck] = []
    file_len = len(data)
    file_sha256 = hashlib.sha256(data).hexdigest()

    def finalize(extra: Dict[str, Any]) -> Dict[str, Any]:
        failed_errors = [c.name for c in checks if not c.passed and c.severity == "error"]
        result: Dict[str, Any] = {
            "filename": filename,
            "size_bytes": file_len,
            "file_sha256": file_sha256,
            "compliant": len(failed_errors) == 0,
            "failed_checks": failed_errors,
            "checks": [c.to_dict() for c in checks],
        }
        result.update(extra)
        return result

    # 1. DOS Header signature (IMAGE_DOS_SIGNATURE)
    if file_len < 64:
        checks.append(
            AuditCheck(
                "dos_signature",
                False,
                "error",
                "MZ (0x5A4D), file >= 64 bytes",
                f"{file_len} bytes",
                "File too small to contain DOS header",
            )
        )
        return finalize({})

    dos_sig = struct.unpack_from("<H", data, 0)[0]
    dos_ok = dos_sig == IMAGE_DOS_SIGNATURE
    checks.append(
        AuditCheck(
            "dos_signature",
            dos_ok,
            "error",
            f"0x{IMAGE_DOS_SIGNATURE:04x} (MZ)",
            f"0x{dos_sig:04x}",
            "IMAGE_DOS_SIGNATURE check",
        )
    )
    if not dos_ok:
        return finalize({})

    # 2. PE\0\0 Signature
    e_lfanew = struct.unpack_from("<I", data, 0x3C)[0]
    pe_ok = (e_lfanew + 24 <= file_len) and (data[e_lfanew : e_lfanew + 4] == IMAGE_NT_SIGNATURE)
    actual_pe = repr(data[e_lfanew : e_lfanew + 4]) if e_lfanew + 4 <= file_len else "out-of-bounds"
    checks.append(
        AuditCheck(
            "pe_signature",
            pe_ok,
            "error",
            "PE\\0\\0",
            actual_pe,
            f"PE NT header signature at e_lfanew=0x{e_lfanew:x}",
        )
    )
    if not pe_ok:
        return finalize({})

    (
        machine,
        num_sections,
        _timestamp,
        _ptr_symtab,
        _num_syms,
        size_opt_hdr,
        _characteristics,
    ) = struct.unpack_from("<HHIIIHH", data, e_lfanew + 4)

    # 3. Machine architecture (AMD64 / ARM64)
    machine_ok = machine in ALLOWED_UEFI_MACHINES
    checks.append(
        AuditCheck(
            "machine_arch",
            machine_ok,
            "error",
            "0x8664 (AMD64) or 0xaa64 (ARM64)",
            f"0x{machine:04x} ({ALLOWED_UEFI_MACHINES.get(machine, 'unsupported')})",
            "COFF FileHeader.Machine check",
        )
    )

    opt_off = e_lfanew + 24
    sec_table_off = opt_off + size_opt_hdr
    if size_opt_hdr < 112 or sec_table_off + num_sections * 40 > file_len:
        checks.append(
            AuditCheck(
                "pe32_plus_magic",
                False,
                "error",
                "OptionalHeader >= 112 bytes and valid section table",
                f"size_opt_hdr={size_opt_hdr}, num_sections={num_sections}",
                "PE32+ optional header or section table truncated",
            )
        )
        return finalize({"machine": f"0x{machine:04x}"})

    # 4. PE32+ Magic
    magic = struct.unpack_from("<H", data, opt_off)[0]
    magic_ok = magic == IMAGE_NT_OPTIONAL_HDR64_MAGIC
    checks.append(
        AuditCheck(
            "pe32_plus_magic",
            magic_ok,
            "error",
            f"0x{IMAGE_NT_OPTIONAL_HDR64_MAGIC:04x} (PE32+)",
            f"0x{magic:04x}",
            "OptionalHeader.Magic check",
        )
    )
    if not magic_ok:
        return finalize({"machine": f"0x{machine:04x}"})

    section_alignment, file_alignment = struct.unpack_from("<II", data, opt_off + 32)
    size_of_image, size_of_headers, checksum = struct.unpack_from("<III", data, opt_off + 56)
    subsystem, dll_characteristics = struct.unpack_from("<HH", data, opt_off + 68)
    num_rva_and_sizes = struct.unpack_from("<I", data, opt_off + 108)[0]

    # 5. Subsystem == IMAGE_SUBSYSTEM_EFI_APPLICATION (10)
    subsys_ok = subsystem == IMAGE_SUBSYSTEM_EFI_APPLICATION
    checks.append(
        AuditCheck(
            "efi_subsystem",
            subsys_ok,
            "error",
            f"{IMAGE_SUBSYSTEM_EFI_APPLICATION} (IMAGE_SUBSYSTEM_EFI_APPLICATION)",
            str(subsystem),
            "OptionalHeader.Subsystem check",
        )
    )

    # 6. NX-compat DllCharacteristics (0x0100)
    nx_ok = (dll_characteristics & IMAGE_DLLCHARACTERISTICS_NX_COMPAT) != 0
    checks.append(
        AuditCheck(
            "nx_compat",
            nx_ok,
            "error",
            f"bit 0x{IMAGE_DLLCHARACTERISTICS_NX_COMPAT:04x} set (IMAGE_DLLCHARACTERISTICS_NX_COMPAT)",
            f"0x{dll_characteristics:04x}",
            "Microsoft UEFI CA 2023 mandatory NX compatibility flag",
        )
    )

    # 7. SectionAlignment >= 4096 and power of 2
    align_ok = (
        section_alignment >= MIN_UEFI_CA_2023_SECTION_ALIGNMENT
        and _is_power_of_two(section_alignment)
        and (file_alignment == 0 or section_alignment >= file_alignment)
    )
    checks.append(
        AuditCheck(
            "section_alignment_4k",
            align_ok,
            "error",
            f">= {MIN_UEFI_CA_2023_SECTION_ALIGNMENT} (power of 2, >= FileAlignment)",
            f"{section_alignment} (0x{section_alignment:x}), FileAlignment={file_alignment}",
            "Microsoft UEFI CA 2023 4 KiB page-granularity section alignment",
        )
    )

    # 8. Inspect all sections for W^X separation, raw bounds, VA alignment, and `.sbat`
    sections_info: List[Dict[str, Any]] = []
    sections_raw: List[Tuple[int, int]] = []
    wx_violations: List[str] = []
    bounds_violations: List[str] = []
    va_alignment_violations: List[str] = []
    sbat_section_text: Optional[str] = None

    for idx in range(num_sections):
        sh_off = sec_table_off + idx * 40
        raw_name = data[sh_off : sh_off + 8]
        sec_name = raw_name.split(b"\x00", 1)[0].decode("ascii", errors="replace")
        virt_size, virt_addr, size_raw, ptr_raw = struct.unpack_from("<IIII", data, sh_off + 8)
        sec_chars = struct.unpack_from("<I", data, sh_off + 36)[0]

        is_exec = (sec_chars & IMAGE_SCN_MEM_EXECUTE) != 0
        is_write = (sec_chars & IMAGE_SCN_MEM_WRITE) != 0
        if is_exec and is_write:
            wx_violations.append(f"{sec_name} (0x{sec_chars:08x})")
        if size_raw > 0:
            if ptr_raw + size_raw > file_len:
                bounds_violations.append(f"{sec_name} raw range [0x{ptr_raw:x}..0x{ptr_raw + size_raw:x}] > EOF")
            else:
                sections_raw.append((ptr_raw, size_raw))
        if section_alignment > 0 and virt_addr % section_alignment != 0:
            va_alignment_violations.append(f"{sec_name} VA=0x{virt_addr:x} not aligned to 0x{section_alignment:x}")

        if sec_name == ".sbat" and size_raw > 0 and ptr_raw + size_raw <= file_len:
            effective_len = min(virt_size, size_raw) if virt_size > 0 else size_raw
            sbat_raw = data[ptr_raw : ptr_raw + effective_len].rstrip(b"\x00")
            sbat_section_text = sbat_raw.decode("utf-8", errors="replace")

        sections_info.append(
            {
                "name": sec_name,
                "virtual_address": f"0x{virt_addr:x}",
                "virtual_size": virt_size,
                "raw_pointer": f"0x{ptr_raw:x}",
                "raw_size": size_raw,
                "characteristics": f"0x{sec_chars:08x}",
                "wx_violation": is_exec and is_write,
            }
        )

    checks.append(
        AuditCheck(
            "section_wx_separation",
            len(wx_violations) == 0,
            "error",
            "No section both IMAGE_SCN_MEM_WRITE and IMAGE_SCN_MEM_EXECUTE",
            "none" if not wx_violations else ", ".join(wx_violations),
            "Microsoft UEFI CA 2023 strict W^X memory protection check",
        )
    )

    layout_issues = bounds_violations + va_alignment_violations
    if size_of_headers < sec_table_off + num_sections * 40 or size_of_headers > file_len:
        layout_issues.append(f"Invalid SizeOfHeaders={size_of_headers}")
    checks.append(
        AuditCheck(
            "section_layout_integrity",
            len(layout_issues) == 0,
            "error",
            "All sections within EOF and aligned to SectionAlignment",
            "ok" if not layout_issues else "; ".join(layout_issues),
            "PE section bounds and virtual alignment check",
        )
    )

    # 9. Embedded .sbat section inspection
    sbat_validation: Optional[Dict[str, Any]] = None
    if sbat_section_text is not None:
        sbat_validation = validate_sbat_csv(sbat_section_text)
        checks.append(
            AuditCheck(
                "embedded_sbat_section",
                bool(sbat_validation["valid"]),
                "error",
                "Valid UEFI Shim SBAT v1 CSV inside .sbat section",
                f"{len(sbat_validation['entries'])} entries"
                if sbat_validation["valid"]
                else "; ".join(sbat_validation["errors"]),
                "Embedded .sbat section validation",
            )
        )
    else:
        checks.append(
            AuditCheck(
                "embedded_sbat_section",
                not require_embedded_sbat,
                "error" if require_embedded_sbat else "info",
                "Embedded .sbat PE section",
                "absent (attach sbat.csv via objcopy --add-section .sbat=sbat.csv)",
                "Optional before shim/objcopy packaging; required if --require-embedded-sbat",
            )
        )

    # 10. Compute PE/COFF Authenticode SHA-256 digest
    checksum_off = opt_off + 64
    cert_dir_off = opt_off + 112 + 4 * 8
    has_cert_dir = num_rva_and_sizes > 4 and (cert_dir_off + 8) <= (opt_off + size_opt_hdr)
    cert_table_off, cert_table_size = (
        struct.unpack_from("<II", data, cert_dir_off) if has_cert_dir else (0, 0)
    )
    authenticode_sha256 = ""
    if not layout_issues and (cert_table_size == 0 or cert_table_off + cert_table_size <= file_len):
        authenticode_sha256 = _compute_authenticode_sha256(
            data=data,
            checksum_off=checksum_off,
            cert_dir_off=cert_dir_off,
            has_cert_dir=has_cert_dir,
            size_of_headers=size_of_headers,
            cert_table_size=cert_table_size,
            sections_raw=sections_raw,
        )

    return finalize(
        {
            "pe_format": "PE32+",
            "machine": f"0x{machine:04x}",
            "machine_name": ALLOWED_UEFI_MACHINES.get(machine, "unsupported"),
            "subsystem": subsystem,
            "dll_characteristics": f"0x{dll_characteristics:04x}",
            "nx_compat": nx_ok,
            "section_alignment": section_alignment,
            "file_alignment": file_alignment,
            "size_of_image": size_of_image,
            "checksum": f"0x{checksum:08x}",
            "cert_table_size": cert_table_size,
            "authenticode_sha256": authenticode_sha256,
            "sbat_embedded": sbat_section_text is not None,
            "sbat_validation": sbat_validation,
            "sections": sections_info,
        }
    )


# ---------------------------------------------------------------------------
# 3. Synthetic PE32+ EFI Image Builder (Compliant & Non-Compliant Test Fixtures)
# ---------------------------------------------------------------------------


def build_synthetic_efi(
    *,
    machine: int = IMAGE_FILE_MACHINE_AMD64,
    subsystem: int = IMAGE_SUBSYSTEM_EFI_APPLICATION,
    dll_characteristics: int = IMAGE_DLLCHARACTERISTICS_NX_COMPAT,
    section_alignment: int = 0x1000,
    file_alignment: int = 0x0200,
    text_characteristics: int = 0x60000020,  # CODE | EXECUTE | READ
    text_code: bytes = b"\x48\x31\xc0\xc3" * 32,
    sbat_bytes: Optional[bytes] = None,
) -> bytes:
    """Synthesizes a minimal PE32+ `.efi` image for policy audit verification."""
    e_lfanew = 0x80
    size_opt_hdr = 240  # PE32+ fixed 112B + 16 * 8B DataDirectories
    size_of_headers = max(file_alignment, 0x200)

    sections: List[Tuple[bytes, bytes, int]] = [(b".text\x00\x00\x00", text_code, text_characteristics)]
    if sbat_bytes is not None:
        sections.append((b".sbat\x00\x00\x00", sbat_bytes, 0x40000040))  # INITIALIZED_DATA | READ

    def align_up(val: int, align: int) -> int:
        if align <= 1:
            return val
        return (val + align - 1) & ~(align - 1)

    raw_cursor = size_of_headers
    va_cursor = max(section_alignment, 0x200)
    sec_layout: List[Tuple[bytes, int, int, int, int, int, bytes]] = []
    for name8, payload, chars in sections:
        raw_sz = align_up(max(len(payload), 1), file_alignment)
        virt_sz = len(payload)
        sec_layout.append((name8, virt_sz, va_cursor, raw_sz, raw_cursor, chars, payload))
        raw_cursor += raw_sz
        va_cursor = align_up(va_cursor + max(virt_sz, 1), section_alignment)

    size_of_image = va_cursor
    buf = bytearray(raw_cursor)

    # DOS header
    struct.pack_into("<H", buf, 0, IMAGE_DOS_SIGNATURE)
    struct.pack_into("<I", buf, 0x3C, e_lfanew)

    # PE signature + COFF header
    buf[e_lfanew : e_lfanew + 4] = IMAGE_NT_SIGNATURE
    struct.pack_into(
        "<HHIIIHH",
        buf,
        e_lfanew + 4,
        machine,
        len(sec_layout),
        0x69500000,
        0,
        0,
        size_opt_hdr,
        0x0022,  # EXECUTABLE_IMAGE | LARGE_ADDRESS_AWARE
    )

    # PE32+ Optional Header
    opt_off = e_lfanew + 24
    struct.pack_into("<H", buf, opt_off, IMAGE_NT_OPTIONAL_HDR64_MAGIC)
    struct.pack_into("<I", buf, opt_off + 16, sec_layout[0][2])  # AddressOfEntryPoint
    struct.pack_into("<Q", buf, opt_off + 24, 0x0000000140000000)  # ImageBase
    struct.pack_into("<I", buf, opt_off + 32, section_alignment)
    struct.pack_into("<I", buf, opt_off + 36, file_alignment)
    struct.pack_into("<I", buf, opt_off + 56, size_of_image)
    struct.pack_into("<I", buf, opt_off + 60, size_of_headers)
    struct.pack_into("<I", buf, opt_off + 64, 0)  # CheckSum
    struct.pack_into("<H", buf, opt_off + 68, subsystem)
    struct.pack_into("<H", buf, opt_off + 70, dll_characteristics)
    struct.pack_into("<I", buf, opt_off + 108, 16)  # NumberOfRvaAndSizes

    # Section headers + raw section payloads
    sh_base = opt_off + size_opt_hdr
    for idx, (name8, virt_sz, va, raw_sz, raw_ptr, chars, payload) in enumerate(sec_layout):
        sh_off = sh_base + idx * 40
        buf[sh_off : sh_off + 8] = name8
        struct.pack_into(
            "<IIIIIIHHI",
            buf,
            sh_off + 8,
            virt_sz,
            va,
            raw_sz,
            raw_ptr,
            0,
            0,
            0,
            0,
            chars,
        )
        buf[raw_ptr : raw_ptr + len(payload)] = payload

    return bytes(buf)


# ---------------------------------------------------------------------------
# 4. Reproducible EV Code Signing Submission Bundle Packager
# ---------------------------------------------------------------------------


def _resolve_reproducible_timestamp(override: Optional[str]) -> str:
    if override:
        return override
    epoch_env = os.environ.get("SOURCE_DATE_EPOCH")
    if epoch_env and epoch_env.isdigit():
        import datetime

        dt = datetime.datetime.fromtimestamp(int(epoch_env), tz=datetime.timezone.utc)
        return dt.strftime("%Y-%m-%dT%H:%M:%SZ")
    return DEFAULT_REPRODUCIBLE_TIMESTAMP


def render_signing_checklist(
    sbat_csv: str,
    sbat_sha256: str,
    audits: Sequence[Dict[str, Any]],
    version: str,
    generated_at: str,
) -> str:
    overall_ok = all(a["compliant"] for a in audits)
    status_word = "READY FOR EV SUBMISSION" if overall_ok else "BLOCKED (COMPLIANCE FAILURES)"
    lines = [
        f"# WMOS v{version} UEFI Secure Boot Third-Party CA / EV Submission Checklist",
        "",
        f"- **Submission Status**: `{status_word}`",
        "- **Policy Baseline**: Microsoft UEFI CA 2023 (PE32+, NX-Compat `0x0100`, 4 KiB Section Alignment, W^X, SBAT v1)",
        f"- **Bundle Timestamp**: `{generated_at}`",
        f"- **SBAT CSV SHA-256**: `{sbat_sha256}`",
        "",
        "## 1. UEFI Shim SBAT Metadata (`sbat.csv`)",
        "",
        "```csv",
        sbat_csv.rstrip("\n"),
        "```",
        "",
        "## 2. PE32+ Binary Compliance Audit Results",
        "",
        "| Binary | Arch | SectionAlignment | NX-Compat | Embedded `.sbat` | Authenticode SHA-256 | Result |",
        "| :--- | :--- | :--- | :--- | :--- | :--- | :--- |",
    ]
    for a in audits:
        auth_short = a.get("authenticode_sha256", "")[:16] or "n/a"
        res_badge = "PASS" if a["compliant"] else f"FAIL ({', '.join(a['failed_checks'])})"
        lines.append(
            f"| `{a['filename']}` | `{a.get('machine', 'n/a')}` | `{a.get('section_alignment', 'n/a')}` | "
            f"`{a.get('nx_compat', False)}` | `{a.get('sbat_embedded', False)}` | `{auth_short}...` | **{res_badge}** |"
        )

    lines.extend(
        [
            "",
            "## 3. Pre-Submission EV HSM & Microsoft Partner Center Steps",
            "",
            "1. **Embed `.sbat` section** (if not already linked into the shim/bootloader binary):",
            "   ```bash",
            "   objcopy --set-section-alignment .sbat=4096 --add-section .sbat=sbat.csv \\",
            "     --set-section-flags .sbat=contents,alloc,load,readonly,data BOOTX64.EFI BOOTX64.sbat.EFI",
            "   ```",
            "2. **Re-run compliance audit** with strict embedded SBAT check:",
            "   ```bash",
            "   python3 tools/wmos_uefi_submission.py audit BOOTX64.sbat.EFI --require-embedded-sbat",
            "   ```",
            "3. **Sign submission CAB with Organization EV Code Signing Certificate (FIPS 140-2 Level 2+ HSM)**:",
            "   - Verify EV certificate chain matches your Microsoft Partner Center Hardware Dashboard tenant.",
            "   - Package reproducible shim + Dockerfile + `sbat.csv` + `ev_submission_manifest.json` for `rhboot/shim-review`.",
            "4. **Submit signed CAB to Microsoft Hardware Dev Center** for Microsoft Corporation UEFI CA 2023 signing.",
            "5. **Verify returned signed `.efi`** under OVMF Secure Boot (Enforcing mode, dbx + SBAT active).",
            "",
        ]
    )
    return "\n".join(lines)


def generate_submission_bundle(
    efi_paths: Sequence[pathlib.Path],
    out_dir: pathlib.Path,
    *,
    version: str = DEFAULT_WMOS_VERSION,
    generation: int = DEFAULT_SBAT_GENERATION,
    vendor_name: str = DEFAULT_VENDOR_NAME,
    vendor_url: str = DEFAULT_VENDOR_URL,
    timestamp: Optional[str] = None,
    require_embedded_sbat: bool = False,
) -> Dict[str, Any]:
    """Generates a deterministic, reproducible UEFI EV signing submission bundle."""
    entries = default_sbat_entries(
        version=version,
        generation=generation,
        vendor_name=vendor_name,
        vendor_url=vendor_url,
    )
    sbat_csv = render_sbat_csv(entries)
    sbat_val = validate_sbat_csv(sbat_csv)
    if not sbat_val["valid"]:
        raise ValueError(f"Generated SBAT CSV failed validation: {sbat_val['errors']}")

    audits = [
        audit_pe32plus_efi(
            efi_path.read_bytes(),
            filename=efi_path.name,
            require_embedded_sbat=require_embedded_sbat,
        )
        for efi_path in sorted(efi_paths, key=lambda p: p.name)
    ]

    generated_at = _resolve_reproducible_timestamp(timestamp)
    sbat_bytes = sbat_csv.encode("utf-8")
    sbat_sha256 = hashlib.sha256(sbat_bytes).hexdigest()

    checklist_md = render_signing_checklist(
        sbat_csv=sbat_csv,
        sbat_sha256=sbat_sha256,
        audits=audits,
        version=version,
        generated_at=generated_at,
    )
    checklist_bytes = checklist_md.encode("utf-8")
    checklist_sha256 = hashlib.sha256(checklist_bytes).hexdigest()

    overall_compliant = all(a["compliant"] for a in audits) and bool(sbat_val["valid"])
    manifest: Dict[str, Any] = {
        "schema": "wmos-uefi-ev-submission/v1",
        "generated_at": generated_at,
        "reproducible": True,
        "policy_baseline": "Microsoft UEFI CA 2023 (PE32+, NX-Compat 0x0100, SectionAlignment >= 4096, W^X, SBAT v1)",
        "product": {
            "name": "WMOS",
            "component": DEFAULT_SBAT_COMPONENT,
            "version": version,
            "vendor": vendor_name,
            "sbat_generation": generation,
            "vendor_url": vendor_url,
        },
        "overall_compliant": overall_compliant,
        "sbat": {
            "filename": "sbat.csv",
            "sha256": sbat_sha256,
            "size_bytes": len(sbat_bytes),
            "entries": [e.to_dict() for e in entries],
        },
        "artifacts": audits,
        "signing_requirements": {
            "ev_certificate": "Extended Validation (EV) Code Signing Certificate on FIPS 140-2 Level 2+ HSM",
            "target_ca": "Microsoft Corporation UEFI CA 2023",
            "shim_review_repo": "https://github.com/rhboot/shim-review",
            "mandatory_pe_policies": [
                "IMAGE_DOS_SIGNATURE (0x5A4D) + PE\\0\\0",
                "PE32+ (0x020B) AMD64 (0x8664) or ARM64 (0xAA64)",
                "IMAGE_SUBSYSTEM_EFI_APPLICATION (10)",
                "IMAGE_DLLCHARACTERISTICS_NX_COMPAT (0x0100)",
                "SectionAlignment >= 4096 (4 KiB page granularity)",
                "Strict W^X section permission separation",
            ],
        },
        "bundle_checksums": {
            "sbat.csv": sbat_sha256,
            "SIGNING_CHECKLIST.md": checklist_sha256,
        },
    }
    manifest_text = json.dumps(manifest, indent=2, sort_keys=True) + "\n"

    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "sbat.csv").write_text(sbat_csv, encoding="utf-8", newline="\n")
    (out_dir / "ev_submission_manifest.json").write_text(manifest_text, encoding="utf-8", newline="\n")
    (out_dir / "SIGNING_CHECKLIST.md").write_text(checklist_md, encoding="utf-8", newline="\n")

    return manifest


# ---------------------------------------------------------------------------
# 5. Built-In End-to-End Self-Test Suite
# ---------------------------------------------------------------------------


def run_self_test() -> bool:
    # 1. Generate and validate standards-compliant UEFI Shim SBAT CSV.
    entries = default_sbat_entries(version=DEFAULT_WMOS_VERSION, generation=1)
    sbat_csv = render_sbat_csv(entries)
    sbat_lines = sbat_csv.strip().split("\n")
    assert sbat_lines[0].startswith("sbat,1,SBAT Version,sbat,1,"), f"Bad SBAT row 0: {sbat_lines[0]}"
    assert sbat_lines[1].startswith("wmos.limine,1,WMOS Project,wmos,49.0.0,"), f"Bad SBAT row 1: {sbat_lines[1]}"
    sbat_val = validate_sbat_csv(sbat_csv)
    assert sbat_val["valid"], f"SBAT validation failed: {sbat_val['errors']}"

    # 2. Synthesize a compliant minimal PE32+ EFI image (AMD64 + ARM64) and assert PASS.
    valid_amd64_efi = build_synthetic_efi(
        machine=IMAGE_FILE_MACHINE_AMD64,
        subsystem=IMAGE_SUBSYSTEM_EFI_APPLICATION,
        dll_characteristics=IMAGE_DLLCHARACTERISTICS_NX_COMPAT,
        section_alignment=0x1000,
        sbat_bytes=sbat_csv.encode("utf-8"),
    )
    audit_ok = audit_pe32plus_efi(valid_amd64_efi, filename="BOOTX64.EFI", require_embedded_sbat=True)
    assert audit_ok["compliant"], f"Expected compliant AMD64 EFI to pass: {audit_ok['failed_checks']}"
    assert audit_ok["nx_compat"] is True
    assert audit_ok["section_alignment"] == 4096
    assert audit_ok["sbat_embedded"] is True
    assert len(audit_ok["authenticode_sha256"]) == 64

    valid_arm64_efi = build_synthetic_efi(
        machine=IMAGE_FILE_MACHINE_ARM64,
        subsystem=IMAGE_SUBSYSTEM_EFI_APPLICATION,
        dll_characteristics=IMAGE_DLLCHARACTERISTICS_NX_COMPAT,
        section_alignment=0x1000,
        sbat_bytes=sbat_csv.encode("utf-8"),
    )
    audit_arm = audit_pe32plus_efi(valid_arm64_efi, filename="BOOTAA64.EFI", require_embedded_sbat=True)
    assert audit_arm["compliant"], f"Expected compliant ARM64 EFI to pass: {audit_arm['failed_checks']}"

    # 3. Synthesize intentionally non-compliant 512B-aligned EFI image and assert FAIL.
    bad_align_efi = build_synthetic_efi(
        machine=IMAGE_FILE_MACHINE_AMD64,
        subsystem=IMAGE_SUBSYSTEM_EFI_APPLICATION,
        dll_characteristics=IMAGE_DLLCHARACTERISTICS_NX_COMPAT,
        section_alignment=512,
        file_alignment=512,
    )
    audit_bad_align = audit_pe32plus_efi(bad_align_efi, filename="BOOTX64_512B.EFI")
    assert not audit_bad_align["compliant"], "512B-aligned EFI image must fail UEFI CA 2023 policy"
    assert audit_bad_align["failed_checks"] == ["section_alignment_4k"], (
        f"Expected only section_alignment_4k failure, got {audit_bad_align['failed_checks']}"
    )

    # 4. Also verify missing NX-compat & W^X violation are rejected cleanly.
    bad_nx_wx_efi = build_synthetic_efi(
        dll_characteristics=0x0000,
        section_alignment=4096,
        text_characteristics=0xE0000020,  # WRITE | EXECUTE | READ
    )
    audit_bad_nx = audit_pe32plus_efi(bad_nx_wx_efi, filename="BOOTX64_NO_NX.EFI")
    assert not audit_bad_nx["compliant"]
    assert "nx_compat" in audit_bad_nx["failed_checks"]
    assert "section_wx_separation" in audit_bad_nx["failed_checks"]

    # 5. Generate submission bundle twice and verify byte-for-byte reproducibility.
    with tempfile.TemporaryDirectory() as td:
        root = pathlib.Path(td)
        efi_file = root / "BOOTX64.EFI"
        efi_file.write_bytes(valid_amd64_efi)

        bundle_a = root / "bundle_a"
        bundle_b = root / "bundle_b"
        m_a = generate_submission_bundle([efi_file], bundle_a, require_embedded_sbat=True)
        m_b = generate_submission_bundle([efi_file], bundle_b, require_embedded_sbat=True)
        assert m_a["overall_compliant"] is True
        assert m_a == m_b

        for rel_name in ("sbat.csv", "ev_submission_manifest.json", "SIGNING_CHECKLIST.md"):
            bytes_a = (bundle_a / rel_name).read_bytes()
            bytes_b = (bundle_b / rel_name).read_bytes()
            assert bytes_a == bytes_b, f"Bundle file {rel_name} was not byte-reproducible"
            assert b"\r" not in bytes_a, f"Bundle file {rel_name} contained CR bytes"

    print("WMOS_UEFI_SUBMISSION_SELFTEST_PASS")
    return True


# ---------------------------------------------------------------------------
# 6. CLI Entrypoint
# ---------------------------------------------------------------------------


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WMOS UEFI Secure Boot Shim SBAT & Microsoft Third-Party CA / EV Submission Packager"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Synthesize valid & non-compliant PE32+ EFI images and verify audit, SBAT, and bundle generation",
    )
    sub = parser.add_subparsers(dest="command")

    p_sbat = sub.add_parser("generate-sbat", help="Generate standards-compliant UEFI Shim SBAT CSV")
    p_sbat.add_argument("--version", default=DEFAULT_WMOS_VERSION, help=f"WMOS version (default: {DEFAULT_WMOS_VERSION})")
    p_sbat.add_argument("--generation", type=int, default=DEFAULT_SBAT_GENERATION, help="SBAT generation >= 1")
    p_sbat.add_argument("--vendor", default=DEFAULT_VENDOR_NAME, help="Vendor display name")
    p_sbat.add_argument("--url", default=DEFAULT_VENDOR_URL, help="Vendor security URL")
    p_sbat.add_argument("--output", type=pathlib.Path, default=None, help="Write SBAT CSV to file instead of stdout")

    p_audit = sub.add_parser("audit", help="Audit a PE32+ .efi binary against Microsoft UEFI CA 2023 policy")
    p_audit.add_argument("efi", type=pathlib.Path, help="Path to .efi PE32+ binary")
    p_audit.add_argument(
        "--require-embedded-sbat",
        action="store_true",
        help="Fail audit if .sbat PE section is not yet embedded",
    )
    p_audit.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON audit report")

    p_pkg = sub.add_parser("package", help="Generate reproducible UEFI EV submission bundle")
    p_pkg.add_argument("--efi", type=pathlib.Path, action="append", required=True, help="EFI binary path (repeatable)")
    p_pkg.add_argument("--out-dir", type=pathlib.Path, required=True, help="Output bundle directory")
    p_pkg.add_argument("--version", default=DEFAULT_WMOS_VERSION, help=f"WMOS version (default: {DEFAULT_WMOS_VERSION})")
    p_pkg.add_argument("--generation", type=int, default=DEFAULT_SBAT_GENERATION, help="SBAT generation >= 1")
    p_pkg.add_argument("--vendor", default=DEFAULT_VENDOR_NAME, help="Vendor display name")
    p_pkg.add_argument("--url", default=DEFAULT_VENDOR_URL, help="Vendor security URL")
    p_pkg.add_argument("--timestamp", default=None, help="Explicit ISO-8601 timestamp for reproducible manifest")
    p_pkg.add_argument("--require-embedded-sbat", action="store_true", help="Require embedded .sbat section in EFI")
    p_pkg.add_argument("--allow-noncompliant", action="store_true", help="Exit 0 even if audit reports failures")

    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.command == "generate-sbat":
        csv_text = render_sbat_csv(
            default_sbat_entries(
                version=args.version,
                generation=args.generation,
                vendor_name=args.vendor,
                vendor_url=args.url,
            )
        )
        if args.output:
            args.output.parent.mkdir(parents=True, exist_ok=True)
            args.output.write_text(csv_text, encoding="utf-8", newline="\n")
        else:
            sys.stdout.write(csv_text)
        return 0

    if args.command == "audit":
        report = audit_pe32plus_efi(
            args.efi.read_bytes(),
            filename=args.efi.name,
            require_embedded_sbat=args.require_embedded_sbat,
        )
        if args.as_json:
            print(json.dumps(report, indent=2, sort_keys=True))
        else:
            status = "PASS" if report["compliant"] else "FAIL"
            print(f"UEFI CA 2023 Audit [{status}] {report['filename']} (authenticode={report.get('authenticode_sha256', '')})")
            for chk in report["checks"]:
                mark = "PASS" if chk["passed"] else ("FAIL" if chk["severity"] == "error" else "INFO")
                print(f"  [{mark}] {chk['name']}: actual={chk['actual']} (expected={chk['expected']})")
        return 0 if report["compliant"] else 1

    if args.command == "package":
        manifest = generate_submission_bundle(
            efi_paths=args.efi,
            out_dir=args.out_dir,
            version=args.version,
            generation=args.generation,
            vendor_name=args.vendor,
            vendor_url=args.url,
            timestamp=args.timestamp,
            require_embedded_sbat=args.require_embedded_sbat,
        )
        print(json.dumps({"out_dir": str(args.out_dir), "overall_compliant": manifest["overall_compliant"]}, indent=2))
        return 0 if (manifest["overall_compliant"] or args.allow_noncompliant) else 1

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
