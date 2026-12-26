#!/usr/bin/env python3
"""
WMOS Legal `linux-firmware` Bundle Packager & Verifier (`tools/wmos_pack_linux_fw.py`).

Python 3 standard library ONLY. Verifies `WHENCE` redistributable license stanzas,
validates Intel `.ucode` TLV (`IWL\\n` / `0x0A004C57`), Realtek `rtw88`/`rtw89`
32/64-byte firmware headers, and Intel `.sfi` / Realtek `rtl_bt` Bluetooth HCI
patches, and packs them into WMOS's `WMFWBND1` SHA-256 verified binary bundle.

Usage:
    python3 tools/wmos_pack_linux_fw.py --self-test
    python3 tools/wmos_pack_linux_fw.py --pack --input-dir <dir> --output <bundle.wmfw>
    python3 tools/wmos_pack_linux_fw.py --inspect <bundle.wmfw>
"""

from __future__ import annotations

import argparse
import dataclasses
import hashlib
import json
import lzma
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from typing import Any, Dict, List, Optional, Sequence, Tuple


# ---------------------------------------------------------------------------
# WMFWBND1 Binary Container Constants (synced with kernel/src/drivers/wifi_hw.rs)
# ---------------------------------------------------------------------------

WMFWBND1_MAGIC = b"WMFWBND1"
WMFWBND1_VERSION = 1
WMFWBND1_HEADER_STRUCT = struct.Struct("<8sII")
WMFWBND1_ENTRY_STRUCT = struct.Struct("<BHB48sII32s")
WMFWBND1_TRAILER_LEN = 32

assert WMFWBND1_HEADER_STRUCT.size == 16
assert WMFWBND1_ENTRY_STRUCT.size == 92

CHIP_FAMILY_IWLWIFI = 1
CHIP_FAMILY_RTW88 = 2
CHIP_FAMILY_RTW89 = 3
CHIP_FAMILY_BT_INTEL = 4
CHIP_FAMILY_BT_REALTEK = 5
CHIP_FAMILY_BT_BROADCOM = 6

CHIP_FAMILY_NAMES: Dict[int, str] = {
    CHIP_FAMILY_IWLWIFI: "iwlwifi",
    CHIP_FAMILY_RTW88: "rtw88",
    CHIP_FAMILY_RTW89: "rtw89",
    CHIP_FAMILY_BT_INTEL: "bt-intel",
    CHIP_FAMILY_BT_REALTEK: "bt-realtek",
    CHIP_FAMILY_BT_BROADCOM: "bt-broadcom",
}

WMFW_FLAG_WHENCE_VERIFIED = 0x01
WMFW_FLAG_HEADER_VALIDATED = 0x02
WMFW_FLAG_WIFI_80211AX = 0x04
WMFW_FLAG_BT_HCI_PATCH = 0x08

# Intel iwlwifi .ucode TLV constants
IWL_TLV_MAGIC_BYTES = b"IWL\n"
IWL_TLV_ALT_MAGIC_U32 = 0x0A004C57
IWL_TLV_HEADER_LEN = 88

IWL_TLV_INST = 1
IWL_TLV_DATA = 2
IWL_TLV_INIT = 3
IWL_TLV_INIT_DATA = 4
IWL_TLV_SEC_RT = 19
IWL_TLV_SEC_INIT = 20
IWL_TLV_PAGING = 32
IWL_TLV_FW_VERSION = 43

IWL_TLV_TYPE_NAMES: Dict[int, str] = {
    IWL_TLV_INST: "INST",
    IWL_TLV_DATA: "DATA",
    IWL_TLV_INIT: "INIT",
    IWL_TLV_INIT_DATA: "INIT_DATA",
    IWL_TLV_SEC_RT: "SEC_RT",
    IWL_TLV_SEC_INIT: "SEC_INIT",
    IWL_TLV_PAGING: "PAGING",
    IWL_TLV_FW_VERSION: "FW_VERSION",
}

# Realtek rtw88 (32-byte) & rtw89 (64-byte) header constants
RTW88_HEADER_LEN = 32
RTW89_HEADER_LEN = 64
RTW88_SIGNATURES = (0x8821, 0x8822)
RTW89_SIGNATURES = (0x8852, 0x8952)

RTW89_SEC_CPU_IMEM = 1
RTW89_SEC_CPU_DMEM = 2
RTW89_SEC_DLE = 3

# Intel BT .sfi CSS header & Realtek BT EPatch constants
INTEL_SFI_RSA_CSS_LEN = 644
INTEL_SFI_ECDSA_CSS_LEN = 320
INTEL_CSS_MODULE_TYPE = 6
INTEL_CSS_VENDOR_ID = 0x8086
RTL_BT_EPATCH_MAGIC = b"Realtech"

DEFAULT_TARGET_BLOBS: Tuple[str, ...] = (
    "iwlwifi-cc-a0-77.ucode",
    "iwlwifi-ty-a0-gf-a0-89.ucode",
    "rtw88/rtw8822c_fw.bin",
    "rtw89/rtw8952a_fw.bin",
    "intel/ibt-20-1-3.sfi",
    "rtl_bt/rtl8822cu_fw.bin",
)


# ---------------------------------------------------------------------------
# WHENCE Redistributable License Stanza Parser
# ---------------------------------------------------------------------------

@dataclasses.dataclass(frozen=True)
class WhenceStanza:
    driver: str
    files: Tuple[str, ...]
    license_text: str
    is_redistributable: bool


def _normalize_relpath(raw_path: str) -> str:
    cleaned = raw_path.strip().strip('"').strip("'").replace("\\", "/")
    while cleaned.startswith("./"):
        cleaned = cleaned[2:]
    return cleaned


def _is_redistributable_notice(license_text: str) -> bool:
    low = " ".join(license_text.lower().split())
    if not low:
        return False
    if "non-redistributable" in low or "not redistributable" in low or "no redistribution" in low:
        return False
    return "redistributable" in low


def parse_whence(whence_text: str) -> Dict[str, WhenceStanza]:
    """Parses a linux-firmware `WHENCE` file into a map of relative file path -> stanza."""
    raw_blocks: List[List[str]] = []
    current: List[str] = []
    for line in whence_text.splitlines():
        if line.strip().startswith("----"):
            if current:
                raw_blocks.append(current)
                current = []
        else:
            current.append(line)
    if current:
        raw_blocks.append(current)

    file_map: Dict[str, WhenceStanza] = {}
    for block in raw_blocks:
        driver = ""
        files: List[str] = []
        license_lines: List[str] = []
        in_license = False

        for line in block:
            stripped = line.strip()
            if not stripped:
                continue
            low = stripped.lower()
            if low.startswith("driver:"):
                in_license = False
                driver = stripped.split(":", 1)[1].strip()
            elif low.startswith("file:") or low.startswith("rawfile:"):
                in_license = False
                val = stripped.split(":", 1)[1].strip()
                norm = _normalize_relpath(val)
                if norm:
                    files.append(norm)
            elif low.startswith("licence:") or low.startswith("license:"):
                in_license = True
                val = stripped.split(":", 1)[1].strip()
                if val:
                    license_lines.append(val)
            elif low.startswith(("info:", "version:", "origin:", "link:")):
                in_license = False
            elif in_license:
                license_lines.append(stripped)

        if not files:
            continue
        license_text = " ".join(license_lines).strip()
        stanza = WhenceStanza(
            driver=driver or "unknown",
            files=tuple(files),
            license_text=license_text,
            is_redistributable=_is_redistributable_notice(license_text),
        )
        for rel in files:
            file_map[rel] = stanza

    return file_map


def verify_whence_for_file(whence_map: Dict[str, WhenceStanza], rel_path: str) -> WhenceStanza:
    norm = _normalize_relpath(rel_path)
    stanza = whence_map.get(norm)
    if stanza is None:
        raise ValueError(f"Firmware '{norm}' is missing from WHENCE license manifest")
    if not stanza.is_redistributable:
        raise ValueError(
            f"Firmware '{norm}' lacks an explicit redistributable license notice in WHENCE: "
            f"{stanza.license_text!r}"
        )
    return stanza


# ---------------------------------------------------------------------------
# Vendor Firmware Binary Parsers (Intel TLV, Realtek rtw88/rtw89, BT HCI)
# ---------------------------------------------------------------------------

@dataclasses.dataclass(frozen=True)
class IwlTlvSectionInfo:
    tlv_type: int
    type_name: str
    offset: int
    length: int


@dataclasses.dataclass(frozen=True)
class IwlTlvInfo:
    description: str
    api_version: int
    build: int
    magic_tag: str
    sections: Tuple[IwlTlvSectionInfo, ...]


def parse_iwl_ucode_tlv(blob: bytes) -> IwlTlvInfo:
    if len(blob) < IWL_TLV_HEADER_LEN:
        raise ValueError(f"Intel .ucode too small ({len(blob)} < {IWL_TLV_HEADER_LEN})")

    word0, word1 = struct.unpack_from("<II", blob, 0)
    if word0 == 0 and blob[4:8] == IWL_TLV_MAGIC_BYTES:
        magic_tag = "IWL\\n"
    elif word0 == 0 and word1 == IWL_TLV_ALT_MAGIC_U32:
        magic_tag = "0x0A004C57"
    elif word0 == IWL_TLV_ALT_MAGIC_U32:
        magic_tag = "0x0A004C57-direct"
    else:
        raise ValueError("Invalid Intel .ucode TLV magic header")

    raw_desc = blob[8:72].split(b"\x00", 1)[0]
    description = raw_desc.decode("utf-8", errors="replace")
    ver_raw, build = struct.unpack_from("<II", blob, 72)
    api_ver = ver_raw & 0xFFFF

    pos = IWL_TLV_HEADER_LEN
    sections: List[IwlTlvSectionInfo] = []
    while pos < len(blob):
        if pos + 8 > len(blob):
            raise ValueError("Truncated Intel .ucode TLV entry header")
        tlv_type, tlv_len = struct.unpack_from("<II", blob, pos)
        data_off = pos + 8
        data_end = data_off + tlv_len
        if data_end > len(blob):
            raise ValueError(
                f"Truncated Intel .ucode TLV type={tlv_type} len={tlv_len} exceeds blob"
            )
        sections.append(
            IwlTlvSectionInfo(
                tlv_type=tlv_type,
                type_name=IWL_TLV_TYPE_NAMES.get(tlv_type, f"TLV_{tlv_type}"),
                offset=data_off,
                length=tlv_len,
            )
        )
        padded = (tlv_len + 3) & ~3
        next_pos = data_off + padded
        if next_pos > len(blob):
            raise ValueError("Intel .ucode TLV 4-byte alignment padding truncated")
        pos = next_pos

    if not sections:
        raise ValueError("Intel .ucode TLV contains zero sections")
    has_exec = any(s.tlv_type in (IWL_TLV_INST, IWL_TLV_SEC_RT) and s.length > 0 for s in sections)
    if not has_exec:
        raise ValueError("Intel .ucode TLV missing executable INST/SEC_RT section")

    return IwlTlvInfo(
        description=description,
        api_version=api_ver,
        build=build,
        magic_tag=magic_tag,
        sections=tuple(sections),
    )


@dataclasses.dataclass(frozen=True)
class RtwSectionInfo:
    sec_type: int
    length: int


@dataclasses.dataclass(frozen=True)
class RtwFwHeaderInfo:
    family: str
    signature: int
    version: int
    subversion: int
    header_len: int
    sections: Tuple[RtwSectionInfo, ...]


def parse_rtw_firmware(blob: bytes) -> RtwFwHeaderInfo:
    if len(blob) < RTW88_HEADER_LEN:
        raise ValueError(f"Realtek firmware too small ({len(blob)} < {RTW88_HEADER_LEN})")

    sig, _cat, _func, version, subver, _subidx = struct.unpack_from("<HBBHBB", blob, 0)
    dmem_sz, imem_sz, emem_sz, hdr_meta = struct.unpack_from("<IIII", blob, 16)

    if sig in RTW88_SIGNATURES:
        expected_len = RTW88_HEADER_LEN + dmem_sz + imem_sz + emem_sz
        if expected_len != len(blob) or (dmem_sz + imem_sz + emem_sz) == 0:
            raise ValueError(
                f"rtw88 section size mismatch: hdr(32)+{dmem_sz}+{imem_sz}+{emem_sz} != {len(blob)}"
            )
        secs = tuple(
            RtwSectionInfo(sec_type=idx + 1, length=sz)
            for idx, sz in enumerate((dmem_sz, imem_sz, emem_sz))
            if sz > 0
        )
        return RtwFwHeaderInfo(
            family="rtw88",
            signature=sig,
            version=version,
            subversion=subver,
            header_len=RTW88_HEADER_LEN,
            sections=secs,
        )

    if sig in RTW89_SIGNATURES:
        if len(blob) < RTW89_HEADER_LEN:
            raise ValueError(f"rtw89 firmware smaller than 64-byte header ({len(blob)})")
        hdr_ver, sec_count, _dle_quota = struct.unpack_from("<BBH", blob, 32)
        if hdr_ver == 0 or sec_count == 0 or sec_count > 3:
            raise ValueError(f"Invalid rtw89 dynamic header (ver={hdr_ver}, count={sec_count})")
        dyn_secs: List[RtwSectionInfo] = []
        total_dyn = 0
        for i in range(sec_count):
            sec_type, _flags, _rsvd, sec_len = struct.unpack_from("<BBHI", blob, 36 + i * 8)
            if sec_len == 0:
                raise ValueError(f"rtw89 dynamic section {i} has zero length")
            dyn_secs.append(RtwSectionInfo(sec_type=sec_type, length=sec_len))
            total_dyn += sec_len
        if RTW89_HEADER_LEN + total_dyn != len(blob):
            raise ValueError(
                f"rtw89 dynamic payload mismatch: 64 + {total_dyn} != {len(blob)}"
            )
        return RtwFwHeaderInfo(
            family="rtw89",
            signature=sig,
            version=version,
            subversion=subver,
            header_len=RTW89_HEADER_LEN,
            sections=tuple(dyn_secs),
        )

    raise ValueError(f"Unsupported Realtek firmware signature: {sig:#06x}")


def parse_intel_bt_sfi(blob: bytes) -> Tuple[int, int]:
    """Validates Intel Bluetooth `.sfi` CSS header + packed HCI command stream."""
    if len(blob) < INTEL_SFI_ECDSA_CSS_LEN + 3:
        raise ValueError("Intel .sfi image too small for CSS header + HCI commands")
    mod_type, hdr_dwords, hdr_ver, _mod_id, vendor_id = struct.unpack_from("<IIIII", blob, 0)
    css_bytes = hdr_dwords * 4
    if mod_type != INTEL_CSS_MODULE_TYPE or vendor_id != INTEL_CSS_VENDOR_ID:
        raise ValueError(
            f"Invalid Intel .sfi CSS header (type={mod_type}, vendor={vendor_id:#06x})"
        )
    if css_bytes not in (INTEL_SFI_RSA_CSS_LEN, INTEL_SFI_ECDSA_CSS_LEN) or css_bytes >= len(blob):
        raise ValueError(f"Invalid Intel .sfi CSS byte length: {css_bytes}")

    pos = css_bytes
    cmd_count = 0
    while pos < len(blob):
        if pos + 3 > len(blob):
            raise ValueError("Truncated HCI command header inside Intel .sfi")
        _opcode, plen = struct.unpack_from("<HB", blob, pos)
        pos += 3
        if pos + plen > len(blob):
            raise ValueError("Truncated HCI command parameters inside Intel .sfi")
        pos += plen
        cmd_count += 1
    if cmd_count == 0:
        raise ValueError("Intel .sfi contains zero HCI patch commands")
    api_ver = (hdr_ver >> 16) & 0xFFFF
    return api_ver if api_ver != 0 else 1, cmd_count


def parse_realtek_bt_fw(blob: bytes) -> Tuple[int, int]:
    """Validates Realtek Bluetooth `Realtech` EPatch firmware image."""
    if len(blob) < 22 or blob[:8] != RTL_BT_EPATCH_MAGIC:
        raise ValueError("Invalid Realtek BT EPatch magic (expected b'Realtech')")
    fw_ver, num_patches = struct.unpack_from("<IH", blob, 8)
    if num_patches == 0 or 14 + num_patches * 8 > len(blob):
        raise ValueError(f"Invalid Realtek BT EPatch count: {num_patches}")
    table_off = 14
    for i in range(num_patches):
        _chip_id = struct.unpack_from("<H", blob, table_off + i * 2)[0]
        patch_len = struct.unpack_from("<H", blob, table_off + num_patches * 2 + i * 2)[0]
        patch_off = struct.unpack_from("<I", blob, table_off + num_patches * 4 + i * 4)[0]
        if patch_len == 0 or patch_off + patch_len > len(blob):
            raise ValueError(f"Realtek BT EPatch {i} out of bounds")
    return fw_ver & 0xFFFF, num_patches


# ---------------------------------------------------------------------------
# WMFWBND1 Packager & Inspector
# ---------------------------------------------------------------------------

@dataclasses.dataclass(frozen=True)
class WmfwEntryRecord:
    chip_family: int
    fw_api_ver: int
    flags: int
    name: str
    offset: int
    size: int
    sha256_hex: str
    detail: Dict[str, Any]


def classify_and_validate_firmware(rel_name: str, payload: bytes) -> Tuple[int, int, int, Dict[str, Any]]:
    norm = _normalize_relpath(rel_name)
    if len(norm.encode("utf-8")) > 48:
        raise ValueError(f"Firmware relative name exceeds 48-byte WMFWBND1 field: '{norm}'")

    if norm.startswith("iwlwifi-") and norm.endswith(".ucode"):
        info = parse_iwl_ucode_tlv(payload)
        api_ver = info.api_version
        m = re.search(r"-(\d+)\.ucode$", norm)
        if m and api_ver == 0:
            api_ver = int(m.group(1))
        is_ax = any(tag in norm for tag in ("-cc-", "-Qu", "-ty-", "-so-", "-ma-"))
        flags = WMFW_FLAG_WHENCE_VERIFIED | WMFW_FLAG_HEADER_VALIDATED
        if is_ax:
            flags |= WMFW_FLAG_WIFI_80211AX
        return (
            CHIP_FAMILY_IWLWIFI,
            api_ver & 0xFFFF,
            flags,
            {
                "magic": info.magic_tag,
                "description": info.description,
                "build": info.build,
                "tlv_sections": [
                    {"type": s.tlv_type, "name": s.type_name, "len": s.length}
                    for s in info.sections
                ],
            },
        )

    if norm.startswith("rtw88/") and norm.endswith(".bin"):
        rtw = parse_rtw_firmware(payload)
        if rtw.family != "rtw88":
            raise ValueError(f"Expected rtw88 header in '{norm}', got {rtw.family}")
        flags = WMFW_FLAG_WHENCE_VERIFIED | WMFW_FLAG_HEADER_VALIDATED
        return (
            CHIP_FAMILY_RTW88,
            rtw.version & 0xFFFF,
            flags,
            {
                "signature": f"{rtw.signature:#06x}",
                "header_len": rtw.header_len,
                "sections": [s.length for s in rtw.sections],
            },
        )

    if norm.startswith("rtw89/") and norm.endswith(".bin"):
        rtw = parse_rtw_firmware(payload)
        if rtw.family != "rtw89":
            raise ValueError(f"Expected rtw89 header in '{norm}', got {rtw.family}")
        flags = WMFW_FLAG_WHENCE_VERIFIED | WMFW_FLAG_HEADER_VALIDATED | WMFW_FLAG_WIFI_80211AX
        return (
            CHIP_FAMILY_RTW89,
            rtw.version & 0xFFFF,
            flags,
            {
                "signature": f"{rtw.signature:#06x}",
                "header_len": rtw.header_len,
                "dynamic_sections": [
                    {"type": s.sec_type, "len": s.length} for s in rtw.sections
                ],
            },
        )

    if norm.startswith("intel/ibt-") and norm.endswith(".sfi"):
        api_ver, cmd_count = parse_intel_bt_sfi(payload)
        flags = WMFW_FLAG_WHENCE_VERIFIED | WMFW_FLAG_HEADER_VALIDATED | WMFW_FLAG_BT_HCI_PATCH
        return (
            CHIP_FAMILY_BT_INTEL,
            api_ver & 0xFFFF,
            flags,
            {"hci_cmd_records": cmd_count},
        )

    if norm.startswith("rtl_bt/") and norm.endswith("_fw.bin"):
        api_ver, patch_count = parse_realtek_bt_fw(payload)
        flags = WMFW_FLAG_WHENCE_VERIFIED | WMFW_FLAG_HEADER_VALIDATED | WMFW_FLAG_BT_HCI_PATCH
        return (
            CHIP_FAMILY_BT_REALTEK,
            api_ver & 0xFFFF,
            flags,
            {"epatch_count": patch_count},
        )

    raise ValueError(f"Unrecognized firmware path '{norm}'")


def discover_firmware_files(input_dir: pathlib.Path) -> List[str]:
    found: List[str] = []
    for rel in DEFAULT_TARGET_BLOBS:
        if (input_dir / rel).is_file():
            found.append(rel)

    for p in sorted(input_dir.rglob("*")):
        if not p.is_file():
            continue
        rel = p.relative_to(input_dir).as_posix()
        if rel == "WHENCE" or rel.startswith(("LICENCE", "LICENSE")) or rel in found:
            continue
        if (
            (rel.startswith("iwlwifi-") and rel.endswith(".ucode"))
            or (rel.startswith("rtw88/") and rel.endswith(".bin"))
            or (rel.startswith("rtw89/") and rel.endswith(".bin"))
            or (rel.startswith("intel/ibt-") and rel.endswith(".sfi"))
            or (rel.startswith("rtl_bt/") and rel.endswith("_fw.bin"))
        ):
            found.append(rel)
    return found


def pack_wmfw_bundle(input_dir: pathlib.Path, output_file: pathlib.Path) -> Dict[str, Any]:
    whence_path = input_dir / "WHENCE"
    if not whence_path.is_file():
        raise FileNotFoundError(f"Missing required WHENCE file in {input_dir}")
    whence_map = parse_whence(whence_path.read_text(encoding="utf-8"))

    rel_files = discover_firmware_files(input_dir)
    if not rel_files:
        raise ValueError(f"No supported Wi-Fi/BT firmware blobs found in {input_dir}")

    staged: List[Tuple[int, int, int, str, bytes, bytes]] = []
    for rel in rel_files:
        verify_whence_for_file(whence_map, rel)
        raw_blob = (input_dir / rel).read_bytes()
        family, api_ver, flags, _detail = classify_and_validate_firmware(rel, raw_blob)
        digest = hashlib.sha256(raw_blob).digest()
        staged.append((family, api_ver, flags, rel, raw_blob, digest))

    entry_count = len(staged)
    cur_offset = WMFWBND1_HEADER_STRUCT.size + entry_count * WMFWBND1_ENTRY_STRUCT.size

    table_buf = bytearray()
    payload_buf = bytearray()

    for family, api_ver, flags, rel, raw_blob, digest in staged:
        name_bytes = rel.encode("utf-8")
        padded_name = name_bytes + b"\x00" * (48 - len(name_bytes))
        blob_offset = cur_offset + len(payload_buf)
        blob_size = len(raw_blob)
        table_buf.extend(
            WMFWBND1_ENTRY_STRUCT.pack(
                family,
                api_ver,
                flags,
                padded_name,
                blob_offset,
                blob_size,
                digest,
            )
        )
        payload_buf.extend(raw_blob)
        pad_len = (4 - (blob_size % 4)) % 4
        if pad_len:
            payload_buf.extend(b"\x00" * pad_len)

    header_bytes = WMFWBND1_HEADER_STRUCT.pack(WMFWBND1_MAGIC, WMFWBND1_VERSION, entry_count)
    body = bytes(header_bytes) + bytes(table_buf) + bytes(payload_buf)
    bundle_sha256 = hashlib.sha256(body).digest()
    full_bundle = body + bundle_sha256

    output_file.parent.mkdir(parents=True, exist_ok=True)
    output_file.write_bytes(full_bundle)
    return inspect_wmfw_bundle(output_file)


def inspect_wmfw_bundle_bytes(raw: bytes) -> Dict[str, Any]:
    min_size = WMFWBND1_HEADER_STRUCT.size + WMFWBND1_TRAILER_LEN
    if len(raw) < min_size:
        raise ValueError(f"Bundle too small ({len(raw)} < {min_size})")

    magic, version, entry_count = WMFWBND1_HEADER_STRUCT.unpack_from(raw, 0)
    if magic != WMFWBND1_MAGIC:
        raise ValueError(f"Invalid bundle magic: {magic!r}")
    if version != WMFWBND1_VERSION:
        raise ValueError(f"Unsupported WMFWBND1 version: {version}")

    table_end = WMFWBND1_HEADER_STRUCT.size + entry_count * WMFWBND1_ENTRY_STRUCT.size
    payload_limit = len(raw) - WMFWBND1_TRAILER_LEN
    if table_end > payload_limit:
        raise ValueError("WMFWBND1 entry table overflows bundle payload boundary")

    trailer_sha = raw[payload_limit:]
    computed_bundle_sha = hashlib.sha256(raw[:payload_limit]).digest()
    if trailer_sha != computed_bundle_sha:
        raise ValueError("WMFWBND1 overall bundle SHA-256 trailer verification failed")

    entries: List[WmfwEntryRecord] = []
    prev_end = table_end
    for idx in range(entry_count):
        e_off = WMFWBND1_HEADER_STRUCT.size + idx * WMFWBND1_ENTRY_STRUCT.size
        family, api_ver, flags, raw_name, offset, size, entry_sha = (
            WMFWBND1_ENTRY_STRUCT.unpack_from(raw, e_off)
        )
        name = raw_name.split(b"\x00", 1)[0].decode("utf-8")
        if offset < prev_end or offset + size > payload_limit:
            raise ValueError(f"Entry '{name}' payload range [{offset}, {offset + size}) invalid")
        blob = raw[offset : offset + size]
        actual_sha = hashlib.sha256(blob).digest()
        if actual_sha != entry_sha:
            raise ValueError(f"Entry '{name}' SHA-256 mismatch")

        parsed_family, _parsed_ver, _parsed_flags, detail = classify_and_validate_firmware(
            name, blob
        )
        if parsed_family != family:
            raise ValueError(
                f"Entry '{name}' family code mismatch ({family} != {parsed_family})"
            )

        entries.append(
            WmfwEntryRecord(
                chip_family=family,
                fw_api_ver=api_ver,
                flags=flags,
                name=name,
                offset=offset,
                size=size,
                sha256_hex=actual_sha.hex(),
                detail=detail,
            )
        )
        prev_end = offset + size

    return {
        "magic": WMFWBND1_MAGIC.decode("ascii"),
        "version": version,
        "entry_count": entry_count,
        "total_bytes": len(raw),
        "bundle_sha256": computed_bundle_sha.hex(),
        "entries": [
            {
                "name": e.name,
                "chip_family": e.chip_family,
                "chip_family_name": CHIP_FAMILY_NAMES.get(e.chip_family, "unknown"),
                "fw_api_ver": e.fw_api_ver,
                "flags": e.flags,
                "offset": e.offset,
                "size": e.size,
                "sha256": e.sha256_hex,
                "detail": e.detail,
            }
            for e in entries
        ],
    }


def inspect_wmfw_bundle(bundle_path: pathlib.Path) -> Dict[str, Any]:
    return inspect_wmfw_bundle_bytes(bundle_path.read_bytes())


# ---------------------------------------------------------------------------
# Upstream Official linux-firmware Harvester (.ucode/.bin/.sfi + .xz/.zst)
# ---------------------------------------------------------------------------

DEVICE_COVERAGE_MATRIX: Tuple[Dict[str, Any], ...] = (
    {
        "model": "Intel AX200",
        "bus": "PCIe",
        "vendor_device_ids": ["8086:2723"],
        "family": "iwlwifi",
        "patterns": [r"^iwlwifi-cc-a0-\d+\.ucode$"],
    },
    {
        "model": "Intel AX201",
        "bus": "PCIe",
        "vendor_device_ids": ["8086:02f0", "8086:a0f0", "8086:51f0", "8086:51f1"],
        "family": "iwlwifi",
        "patterns": [r"^iwlwifi-Qu[A-Za-z0-9_-]*\.ucode$", r"^iwlwifi-so-a0-hr-[A-Za-z0-9_-]*\.ucode$"],
    },
    {
        "model": "Intel AX210",
        "bus": "PCIe",
        "vendor_device_ids": ["8086:2725"],
        "family": "iwlwifi",
        "patterns": [r"^iwlwifi-ty-a0-gf-a0-\d+\.ucode$"],
    },
    {
        "model": "Intel AX211",
        "bus": "PCIe",
        "vendor_device_ids": ["8086:51f0", "8086:51f1", "8086:7a70", "8086:7e40"],
        "family": "iwlwifi",
        "patterns": [r"^iwlwifi-so-a0-gf-a0-\d+\.ucode$", r"^iwlwifi-ma-b0-gf-a0-\d+\.ucode$"],
    },
    {
        "model": "Intel BE200",
        "bus": "PCIe",
        "vendor_device_ids": ["8086:272b"],
        "family": "iwlwifi",
        "patterns": [r"^iwlwifi-gl-c0-fm-c0-\d+\.ucode$"],
    },
    {
        "model": "Realtek RTL8821CE",
        "bus": "PCIe",
        "vendor_device_ids": ["10ec:c821"],
        "family": "rtw88",
        "patterns": [r"^rtw88/rtw8821c_fw\.bin$"],
    },
    {
        "model": "Realtek RTL8822CE",
        "bus": "PCIe",
        "vendor_device_ids": ["10ec:c822"],
        "family": "rtw88",
        "patterns": [r"^rtw88/rtw8822c_fw\.bin$"],
    },
    {
        "model": "Realtek RTL8852AE",
        "bus": "PCIe",
        "vendor_device_ids": ["10ec:8852"],
        "family": "rtw89",
        "patterns": [r"^rtw89/rtw8852a_fw\.bin$", r"^rtw89/rtw8952a_fw\.bin$"],
    },
    {
        "model": "Realtek RTL8852BE",
        "bus": "PCIe",
        "vendor_device_ids": ["10ec:b852"],
        "family": "rtw89",
        "patterns": [r"^rtw89/rtw8852b_fw\.bin$"],
    },
    {
        "model": "Intel USB BT",
        "bus": "USB",
        "vendor_device_ids": ["8087:0029", "8087:0032", "8087:0033", "8087:0036"],
        "family": "bt-intel",
        "patterns": [r"^intel/ibt-[A-Za-z0-9_.-]+\.sfi$"],
    },
    {
        "model": "Realtek USB BT",
        "bus": "USB",
        "vendor_device_ids": ["0bda:c821", "0bda:c822", "0bda:b852", "0bda:8852"],
        "family": "bt-realtek",
        "patterns": [r"^rtl_bt/rtl[A-Za-z0-9_]+_fw\.bin$"],
    },
)


def _strip_compression_suffix(rel_path: str) -> Tuple[str, str]:
    if rel_path.endswith(".xz"):
        return rel_path[:-3], "xz"
    if rel_path.endswith(".zst"):
        return rel_path[:-4], "zst"
    return rel_path, "raw"


def _is_supported_fw_relpath(canon_rel: str) -> bool:
    return (
        (canon_rel.startswith("iwlwifi-") and canon_rel.endswith(".ucode"))
        or (canon_rel.startswith("rtw88/") and canon_rel.endswith(".bin"))
        or (canon_rel.startswith("rtw89/") and canon_rel.endswith(".bin"))
        or (canon_rel.startswith("intel/ibt-") and canon_rel.endswith(".sfi"))
        or (canon_rel.startswith("rtl_bt/") and canon_rel.endswith("_fw.bin"))
    )


def _decompress_firmware_blob(src_path: pathlib.Path, encoding: str) -> Optional[bytes]:
    if encoding == "raw":
        return src_path.read_bytes()
    if encoding == "xz":
        return lzma.decompress(src_path.read_bytes())
    if encoding == "zst":
        zstd_bin = shutil.which("zstd")
        if not zstd_bin:
            return None
        proc = subprocess.run(
            [zstd_bin, "-dc", str(src_path)],
            check=True,
            capture_output=True,
        )
        return proc.stdout
    raise ValueError(f"Unsupported firmware compression encoding: {encoding}")


def discover_harvest_candidates(upstream_dir: pathlib.Path) -> Dict[str, Tuple[pathlib.Path, str]]:
    """Scans upstream linux-firmware for raw, .xz, and .zst Wi-Fi/BT firmware blobs."""
    priority = {"raw": 3, "xz": 2, "zst": 1}
    selected: Dict[str, Tuple[pathlib.Path, str]] = {}

    for p in sorted(upstream_dir.rglob("*")):
        if not p.is_file():
            continue
        rel = p.relative_to(upstream_dir).as_posix()
        if rel == "WHENCE" or rel.startswith(("LICENCE", "LICENSE")):
            continue
        canon_rel, encoding = _strip_compression_suffix(rel)
        if not _is_supported_fw_relpath(canon_rel):
            continue
        prev = selected.get(canon_rel)
        if prev is None or priority[encoding] > priority[prev[1]]:
            selected[canon_rel] = (p, encoding)

    return selected


def build_coverage_report(
    upstream_dir: pathlib.Path,
    output_file: pathlib.Path,
    bundle_report: Dict[str, Any],
    encoding_counts: Dict[str, int],
    rejected: List[Dict[str, str]],
    skipped: List[Dict[str, str]],
) -> Dict[str, Any]:
    packed_names = [e["name"] for e in bundle_report["entries"]]
    matrix_out: List[Dict[str, Any]] = []
    covered_count = 0

    for spec in DEVICE_COVERAGE_MATRIX:
        compiled = [re.compile(pat) for pat in spec["patterns"]]
        matched = [name for name in packed_names if any(rx.match(name) for rx in compiled)]
        is_covered = len(matched) > 0
        if is_covered:
            covered_count += 1
        matrix_out.append(
            {
                "model": spec["model"],
                "bus": spec["bus"],
                "vendor_device_ids": spec["vendor_device_ids"],
                "family": spec["family"],
                "patterns": spec["patterns"],
                "matched_blobs": matched,
                "covered": is_covered,
            }
        )

    return {
        "upstream_dir": str(upstream_dir),
        "bundle_path": str(output_file),
        "bundle_sha256": bundle_report["bundle_sha256"],
        "entry_count": bundle_report["entry_count"],
        "harvested_raw": encoding_counts.get("raw", 0),
        "harvested_from_xz": encoding_counts.get("xz", 0),
        "harvested_from_zst": encoding_counts.get("zst", 0),
        "rejected": rejected,
        "skipped": skipped,
        "covered_devices": covered_count,
        "total_devices": len(matrix_out),
        "coverage_matrix": matrix_out,
    }


def harvest_upstream_firmware(
    upstream_dir: pathlib.Path,
    output_file: pathlib.Path,
    coverage_report_path: Optional[pathlib.Path] = None,
) -> Dict[str, Any]:
    """Harvests WHENCE-verified upstream linux-firmware blobs (raw/.xz/.zst) into WMFWBND1."""
    whence_path = upstream_dir / "WHENCE"
    if not whence_path.is_file():
        raise FileNotFoundError(f"Missing required WHENCE file in {upstream_dir}")
    whence_map = parse_whence(whence_path.read_text(encoding="utf-8", errors="replace"))

    candidates = discover_harvest_candidates(upstream_dir)
    if not candidates:
        raise ValueError(f"No supported Wi-Fi/BT firmware candidates found in {upstream_dir}")

    staged: List[Tuple[int, int, int, str, bytes, bytes]] = []
    encoding_counts: Dict[str, int] = {"raw": 0, "xz": 0, "zst": 0}
    rejected: List[Dict[str, str]] = []
    skipped: List[Dict[str, str]] = []

    for canon_rel in sorted(candidates.keys()):
        src_path, encoding = candidates[canon_rel]
        try:
            verify_whence_for_file(whence_map, canon_rel)
        except ValueError as exc:
            rejected.append({"path": canon_rel, "reason": str(exc)})
            continue

        try:
            raw_blob = _decompress_firmware_blob(src_path, encoding)
        except (OSError, lzma.LZMAError, subprocess.CalledProcessError) as exc:
            skipped.append({"path": canon_rel, "reason": f"decompress_failed:{encoding}:{exc}"})
            continue

        if raw_blob is None:
            skipped.append({"path": canon_rel, "reason": "skipped_no_zstd"})
            continue

        try:
            family, api_ver, flags, _detail = classify_and_validate_firmware(canon_rel, raw_blob)
        except ValueError as exc:
            rejected.append({"path": canon_rel, "reason": str(exc)})
            continue

        digest = hashlib.sha256(raw_blob).digest()
        staged.append((family, api_ver, flags, canon_rel, raw_blob, digest))
        encoding_counts[encoding] = encoding_counts.get(encoding, 0) + 1

    if not staged:
        raise ValueError(
            f"Zero redistributable firmware blobs harvested from {upstream_dir} "
            f"(rejected={len(rejected)}, skipped={len(skipped)})"
        )

    entry_count = len(staged)
    cur_offset = WMFWBND1_HEADER_STRUCT.size + entry_count * WMFWBND1_ENTRY_STRUCT.size
    table_buf = bytearray()
    payload_buf = bytearray()

    for family, api_ver, flags, rel, raw_blob, digest in staged:
        name_bytes = rel.encode("utf-8")
        padded_name = name_bytes + b"\x00" * (48 - len(name_bytes))
        blob_offset = cur_offset + len(payload_buf)
        blob_size = len(raw_blob)
        table_buf.extend(
            WMFWBND1_ENTRY_STRUCT.pack(
                family,
                api_ver,
                flags,
                padded_name,
                blob_offset,
                blob_size,
                digest,
            )
        )
        payload_buf.extend(raw_blob)
        pad_len = (4 - (blob_size % 4)) % 4
        if pad_len:
            payload_buf.extend(b"\x00" * pad_len)

    header_bytes = WMFWBND1_HEADER_STRUCT.pack(WMFWBND1_MAGIC, WMFWBND1_VERSION, entry_count)
    body = bytes(header_bytes) + bytes(table_buf) + bytes(payload_buf)
    bundle_sha256 = hashlib.sha256(body).digest()
    output_file.parent.mkdir(parents=True, exist_ok=True)
    output_file.write_bytes(body + bundle_sha256)

    bundle_report = inspect_wmfw_bundle(output_file)
    coverage = build_coverage_report(
        upstream_dir,
        output_file,
        bundle_report,
        encoding_counts,
        rejected,
        skipped,
    )
    if coverage_report_path is not None:
        coverage_report_path.parent.mkdir(parents=True, exist_ok=True)
        coverage_report_path.write_text(
            json.dumps(coverage, indent=2, sort_keys=False) + "\n",
            encoding="utf-8",
            newline="\n",
        )
    return coverage


# ---------------------------------------------------------------------------
# Synthetic Fixtures & Self-Test Suite
# ---------------------------------------------------------------------------

def _pack_iwl_tlv(tlv_type: int, payload: bytes) -> bytes:
    pad = (4 - (len(payload) % 4)) % 4
    return struct.pack("<II", tlv_type, len(payload)) + payload + (b"\x00" * pad)


def build_synthetic_iwl_ucode(label: str, api_ver: int, alt_magic: bool = False) -> bytes:
    desc = label.encode("ascii")[:63]
    desc_padded = desc + b"\x00" * (64 - len(desc))
    magic_field = struct.pack("<I", IWL_TLV_ALT_MAGIC_U32) if alt_magic else IWL_TLV_MAGIC_BYTES
    hdr = (
        struct.pack("<I", 0)
        + magic_field
        + desc_padded
        + struct.pack("<II8s", api_ver, 2026079, b"\x00" * 8)
    )
    assert len(hdr) == IWL_TLV_HEADER_LEN

    sec_rt = bytes(((i * 29) ^ 0x5A) & 0xFF for i in range(4608))
    tlvs = b"".join(
        [
            _pack_iwl_tlv(IWL_TLV_FW_VERSION, struct.pack("<IIII", api_ver, 79, 0, 1)),
            _pack_iwl_tlv(IWL_TLV_INST, bytes(0xA1 ^ (i & 0xFF) for i in range(128))),
            _pack_iwl_tlv(IWL_TLV_DATA, bytes(0xB2 ^ (i & 0xFF) for i in range(96))),
            _pack_iwl_tlv(IWL_TLV_INIT, bytes(0xC3 ^ (i & 0xFF) for i in range(128))),
            _pack_iwl_tlv(IWL_TLV_INIT_DATA, bytes(0xD4 ^ (i & 0xFF) for i in range(64))),
            _pack_iwl_tlv(IWL_TLV_SEC_RT, sec_rt),
            _pack_iwl_tlv(IWL_TLV_PAGING, bytes(0xE5 ^ (i & 0xFF) for i in range(256))),
        ]
    )
    return hdr + tlvs


def build_synthetic_rtw88_fw() -> bytes:
    dmem = bytes((i * 7 + 0x11) & 0xFF for i in range(512))
    imem = bytes((i * 13 + 0x22) & 0xFF for i in range(1024))
    emem = bytes((i * 19 + 0x33) & 0xFF for i in range(512))
    hdr = struct.pack(
        "<HBBHBBBBBBHHIIII",
        0x8822,  # signature (RTL8822C)
        0x01,    # category
        0x00,    # function
        0x090C,  # version
        9,       # subversion
        0,       # subindex
        12, 25, 19, 30,  # month, day, hour, minute
        2026,    # year
        0,       # rsvd
        len(dmem),
        len(imem),
        len(emem),
        RTW88_HEADER_LEN,
    )
    assert len(hdr) == RTW88_HEADER_LEN
    return hdr + dmem + imem + emem


def build_synthetic_rtw89_fw() -> bytes:
    cpu_imem = bytes((i * 17 + 0x41) & 0xFF for i in range(1024))
    cpu_dmem = bytes((i * 23 + 0x52) & 0xFF for i in range(512))
    dle_sec = bytes((i * 31 + 0x63) & 0xFF for i in range(768))
    base_hdr = struct.pack(
        "<HBBHBBBBBBHHIIII",
        0x8952,  # signature (RTL8852A / rtw8952a)
        0x02,
        0x01,
        0x0018,  # version
        4,
        0,
        12, 25, 19, 30,
        2026,
        0,
        len(cpu_dmem),
        len(cpu_imem),
        len(dle_sec),
        RTW89_HEADER_LEN,
    )
    ext_hdr = (
        struct.pack("<BBH", 1, 3, 64)
        + struct.pack("<BBHI", RTW89_SEC_CPU_IMEM, 0x01, 0, len(cpu_imem))
        + struct.pack("<BBHI", RTW89_SEC_CPU_DMEM, 0x01, 0, len(cpu_dmem))
        + struct.pack("<BBHI", RTW89_SEC_DLE, 0x02, 0, len(dle_sec))
        + (b"\x00" * 4)
    )
    hdr = base_hdr + ext_hdr
    assert len(hdr) == RTW89_HEADER_LEN
    return hdr + cpu_imem + cpu_dmem + dle_sec


def build_synthetic_intel_bt_sfi() -> bytes:
    hci_cmds = (
        struct.pack("<HB", 0xFC01, 4) + b"\x01\x02\x03\x04"
        + struct.pack("<HB", 0xFC8E, 8) + b"\x10\x20\x30\x40\x50\x60\x70\x80"
        + struct.pack("<HB", 0xFC05, 4) + b"\xAA\x55\x00\x01"
    )
    total_dwords = (INTEL_SFI_RSA_CSS_LEN + len(hci_cmds)) // 4
    css_prefix = struct.pack(
        "<IIIIIIIIII",
        INTEL_CSS_MODULE_TYPE,
        INTEL_SFI_RSA_CSS_LEN // 4,
        0x00010000,
        0x00000000,
        INTEL_CSS_VENDOR_ID,
        0x20261225,
        total_dwords,
        64,
        64,
        1,
    )
    css_pad = bytes((i * 11 + 0x77) & 0xFF for i in range(INTEL_SFI_RSA_CSS_LEN - len(css_prefix)))
    return css_prefix + css_pad + hci_cmds


def build_synthetic_realtek_bt_fw() -> bytes:
    patch0 = bytes((i * 13 + 0x99) & 0xFF for i in range(620))
    num_patches = 1
    patch_off = 14 + num_patches * 8
    hdr = (
        RTL_BT_EPATCH_MAGIC
        + struct.pack("<IH", 0x8822, num_patches)
        + struct.pack("<H", 2)  # chip_id
        + struct.pack("<H", len(patch0))
        + struct.pack("<I", patch_off)
    )
    return hdr + patch0


def build_synthetic_whence() -> str:
    return (
        "--------------------------------------------------------------------------\n"
        "Driver: iwlwifi - Intel Wireless Wi-Fi Link, Wireless-N, -AC, -AX adapters\n\n"
        "File: iwlwifi-cc-a0-77.ucode\n"
        "File: iwlwifi-ty-a0-gf-a0-89.ucode\n"
        "File: intel/ibt-20-1-3.sfi\n\n"
        "Licence: Redistributable. See LICENCE.iwlwifi_firmware for details\n"
        "--------------------------------------------------------------------------\n"
        "Driver: rtw88 - Realtek 802.11ac wireless driver\n\n"
        "File: rtw88/rtw8822c_fw.bin\n"
        "File: rtl_bt/rtl8822cu_fw.bin\n\n"
        "Licence: Redistributable. See LICENCE.rtlwifi_firmware.txt for details\n"
        "--------------------------------------------------------------------------\n"
        "Driver: rtw89 - Realtek 802.11ax wireless driver\n\n"
        "File: rtw89/rtw8952a_fw.bin\n\n"
        "Licence: Redistributable. See LICENCE.rtlwifi_firmware.txt for details\n"
        "--------------------------------------------------------------------------\n"
    )


def run_self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="wmos_linux_fw_") as tmp:
        root = pathlib.Path(tmp)
        src = root / "linux-firmware"
        (src / "rtw88").mkdir(parents=True)
        (src / "rtw89").mkdir(parents=True)
        (src / "intel").mkdir(parents=True)
        (src / "rtl_bt").mkdir(parents=True)

        fixtures: Dict[str, bytes] = {
            "iwlwifi-cc-a0-77.ucode": build_synthetic_iwl_ucode("WMOS-AX200-CC-77", 77, False),
            "iwlwifi-ty-a0-gf-a0-89.ucode": build_synthetic_iwl_ucode("WMOS-AX210-TY-89", 89, True),
            "rtw88/rtw8822c_fw.bin": build_synthetic_rtw88_fw(),
            "rtw89/rtw8952a_fw.bin": build_synthetic_rtw89_fw(),
            "intel/ibt-20-1-3.sfi": build_synthetic_intel_bt_sfi(),
            "rtl_bt/rtl8822cu_fw.bin": build_synthetic_realtek_bt_fw(),
        }
        for rel, data in fixtures.items():
            (src / rel).write_bytes(data)

        # 1. Verify WHENCE non-redistributable rejection before writing valid WHENCE
        bad_whence = (
            "Driver: rtw89\n"
            "File: iwlwifi-cc-a0-77.ucode\n"
            "Licence: Non-redistributable proprietary test blob\n"
        )
        (src / "WHENCE").write_text(bad_whence, encoding="utf-8", newline="\n")
        rejected_bad_whence = False
        try:
            pack_wmfw_bundle(src, root / "should_fail.wmfw")
        except ValueError:
            rejected_bad_whence = True
        if not rejected_bad_whence:
            raise AssertionError("Expected non-redistributable WHENCE stanza to be rejected")

        # 2. Write valid redistributable WHENCE and pack WMFWBND1
        (src / "WHENCE").write_text(build_synthetic_whence(), encoding="utf-8", newline="\n")
        out_bundle = root / "wmos-linux-fw.wmfw"
        report = pack_wmfw_bundle(src, out_bundle)

        if report["magic"] != "WMFWBND1" or report["version"] != 1 or report["entry_count"] != 6:
            raise AssertionError(f"Unexpected bundle header report: {report}")

        raw_bundle = out_bundle.read_bytes()
        by_name = {e["name"]: e for e in report["entries"]}
        for rel, expected_blob in fixtures.items():
            if rel not in by_name:
                raise AssertionError(f"Missing packed entry '{rel}'")
            ent = by_name[rel]
            extracted = raw_bundle[ent["offset"] : ent["offset"] + ent["size"]]
            if extracted != expected_blob:
                raise AssertionError(f"Round-trip payload mismatch for '{rel}'")
            if ent["sha256"] != hashlib.sha256(expected_blob).hexdigest():
                raise AssertionError(f"SHA-256 mismatch for '{rel}'")

        # Verify TLV sections (INST=1, DATA=2, INIT=3, INIT_DATA=4, SEC_RT=19, PAGING=32)
        ax210_tlvs = {
            s["type"] for s in by_name["iwlwifi-ty-a0-gf-a0-89.ucode"]["detail"]["tlv_sections"]
        }
        required_tlvs = {
            IWL_TLV_INST,
            IWL_TLV_DATA,
            IWL_TLV_INIT,
            IWL_TLV_INIT_DATA,
            IWL_TLV_SEC_RT,
            IWL_TLV_PAGING,
        }
        if not required_tlvs.issubset(ax210_tlvs):
            raise AssertionError(f"Missing expected Intel TLV sections: {ax210_tlvs}")

        # 3. Verify 1-bit payload tamper & 1-bit trailer tamper detection
        for flip_pos in (len(raw_bundle) // 2, len(raw_bundle) - 1):
            tampered = bytearray(raw_bundle)
            tampered[flip_pos] ^= 0x01
            rejected = False
            try:
                inspect_wmfw_bundle_bytes(bytes(tampered))
            except ValueError:
                rejected = True
            if not rejected:
                raise AssertionError(f"Tampered bundle byte at {flip_pos} was not rejected")

        # 4. Verify --harvest-upstream with .xz decompression, strict WHENCE rejection,
        #    and PCI/USB device-coverage matrix JSON emission.
        upstream = root / "upstream-linux-fw"
        (upstream / "rtw88").mkdir(parents=True)
        (upstream / "rtw89").mkdir(parents=True)
        (upstream / "intel").mkdir(parents=True)
        (upstream / "rtl_bt").mkdir(parents=True)

        for rel, data in fixtures.items():
            dst = upstream / f"{rel}.xz"
            dst.write_bytes(lzma.compress(data))

        # Include one non-redistributable .xz blob that must be strictly excluded.
        denied_rel = "rtw88/rtw8821c_fw.bin"
        (upstream / f"{denied_rel}.xz").write_bytes(lzma.compress(build_synthetic_rtw88_fw()))
        upstream_whence = (
            build_synthetic_whence()
            + "Driver: rtw88-restricted\n"
            + f"File: {denied_rel}\n"
            + "Licence: Non-redistributable restricted blob\n"
            + "--------------------------------------------------------------------------\n"
        )
        (upstream / "WHENCE").write_text(upstream_whence, encoding="utf-8", newline="\n")

        harvest_out = root / "harvested.wmfw"
        cov_out = root / "coverage.json"
        coverage = harvest_upstream_firmware(upstream, harvest_out, cov_out)

        if coverage["entry_count"] != 6 or coverage["harvested_from_xz"] != 6:
            raise AssertionError(f"Unexpected .xz harvest counts: {coverage}")
        if not any(r["path"] == denied_rel for r in coverage["rejected"]):
            raise AssertionError(f"Expected non-redistributable '{denied_rel}' in rejected list")

        harvest_inspected = inspect_wmfw_bundle(harvest_out)
        harvest_raw = harvest_out.read_bytes()
        harvest_by_name = {e["name"]: e for e in harvest_inspected["entries"]}
        if denied_rel in harvest_by_name:
            raise AssertionError(f"Non-redistributable '{denied_rel}' leaked into bundle")
        for rel, expected_blob in fixtures.items():
            ent = harvest_by_name[rel]
            extracted = harvest_raw[ent["offset"] : ent["offset"] + ent["size"]]
            if extracted != expected_blob:
                raise AssertionError(f"Harvested .xz round-trip mismatch for '{rel}'")

        cov_disk = json.loads(cov_out.read_text(encoding="utf-8"))
        cov_map = {item["model"]: item["covered"] for item in cov_disk["coverage_matrix"]}
        for expected_model in (
            "Intel AX200",
            "Intel AX210",
            "Realtek RTL8822CE",
            "Realtek RTL8852AE",
            "Intel USB BT",
            "Realtek USB BT",
        ):
            if not cov_map.get(expected_model):
                raise AssertionError(f"Expected coverage matrix hit for {expected_model}")
        if cov_map.get("Realtek RTL8821CE"):
            raise AssertionError("Restricted RTL8821CE blob must not be marked covered")

    print("WMOS_LINUX_FW_PACK_SELFTEST_PASS")
    return 0


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WMOS Legal linux-firmware WMFWBND1 Bundle Packager & Verifier"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run synthetic fixture pack, WHENCE license check, and SHA-256 round-trip self-test",
    )
    parser.add_argument(
        "--pack",
        action="store_true",
        help="Pack WHENCE-verified linux-firmware blobs into a WMFWBND1 bundle",
    )
    parser.add_argument(
        "--input-dir",
        type=pathlib.Path,
        help="Source linux-firmware directory containing WHENCE and vendor blobs",
    )
    parser.add_argument(
        "--output",
        type=pathlib.Path,
        help="Destination .wmfw bundle file path",
    )
    parser.add_argument(
        "--inspect",
        type=pathlib.Path,
        metavar="BUNDLE",
        help="Inspect and verify an existing .wmfw bundle",
    )
    parser.add_argument(
        "--harvest-upstream",
        type=pathlib.Path,
        metavar="DIR",
        help="Harvest official upstream linux-firmware tree (raw/.xz/.zst) with strict WHENCE checks",
    )
    parser.add_argument(
        "--coverage-report",
        type=pathlib.Path,
        metavar="JSON",
        help="Optional output path for PCI/USB device-coverage matrix JSON",
    )
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    if args.inspect is not None:
        report = inspect_wmfw_bundle(args.inspect)
        print(json.dumps(report, indent=2, sort_keys=False))
        return 0

    if args.harvest_upstream is not None:
        if args.output is None:
            parser.error("--harvest-upstream requires --output <bundle.wmfw>")
        coverage = harvest_upstream_firmware(
            args.harvest_upstream,
            args.output,
            args.coverage_report,
        )
        print(
            f"[wmos-fw] harvested {coverage['entry_count']} blobs -> {args.output} "
            f"(raw={coverage['harvested_raw']}, xz={coverage['harvested_from_xz']}, "
            f"zst={coverage['harvested_from_zst']}, rejected={len(coverage['rejected'])}, "
            f"covered={coverage['covered_devices']}/{coverage['total_devices']})"
        )
        return 0

    if args.pack:
        if args.input_dir is None or args.output is None:
            parser.error("--pack requires both --input-dir <dir> and --output <bundle.wmfw>")
        report = pack_wmfw_bundle(args.input_dir, args.output)
        print(
            f"[wmos-fw] packed {report['entry_count']} blobs -> {args.output} "
            f"({report['total_bytes']} bytes, sha256={report['bundle_sha256'][:16]}...)"
        )
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
