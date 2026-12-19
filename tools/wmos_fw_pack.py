#!/usr/bin/env python3
"""
WMOS Bare-Metal Legal Firmware Packager & Verifier (`tools/wmos_fw_pack.py`).

Python 3 standard library ONLY. Packages locally obtained, redistributable hardware
firmware blobs (`iwlwifi-*.ucode`, `rtw88/*.bin`, `rtw89/*.bin`, `amdgpu/*.bin`) into
WMOS's `WMOSFW01` SHA-256 + CRC32 hashed container format alongside a tamper-evident
`manifest.json` mapping each blob to its PCI vendor/device IDs and chip family.

WMOS never bundles proprietary vendor firmware blobs in-tree; end users and OEMs run
this tool against their own locally licensed `linux-firmware` directory to prepare
`/disk/firmware` on bare-metal PCs.

Usage:
    python3 tools/wmos_fw_pack.py pack <src_dir> <out_dir>
    python3 tools/wmos_fw_pack.py verify <out_dir>
    python3 tools/wmos_fw_pack.py --self-test
"""

from __future__ import annotations

import argparse
import dataclasses
import fnmatch
import hashlib
import json
import pathlib
import struct
import sys
import tempfile
import zlib
from typing import Any, Dict, List, Optional, Sequence, Tuple


# ---------------------------------------------------------------------------
# WMOSFW01 Binary Container Specification (matches kernel/src/drivers/bringup.rs)
# ---------------------------------------------------------------------------

WMOSFW01_MAGIC = b"WMOSFW01"
WMOSFW01_VERSION = 1
WMOSFW01_HEADER_STRUCT = struct.Struct("<8sIIIHHII32s")
WMOSFW01_HEADER_LEN = WMOSFW01_HEADER_STRUCT.size
assert WMOSFW01_HEADER_LEN == 64

FLAG_LOCAL_REDISTRIBUTABLE = 1 << 8

FAMILY_CODES: Dict[str, int] = {
    "iwlwifi": 1,
    "rtw88": 2,
    "rtw89": 3,
    "amdgpu": 4,
}

LEGAL_NOTICE = (
    "Packaged locally from user-supplied redistributable firmware blobs. "
    "WMOS does not redistribute proprietary vendor firmware in its source repository."
)


# ---------------------------------------------------------------------------
# Authoritative PCI ID Chip Mapping Table
# (Synced with kernel/src/drivers/wifi_hw.rs and kernel/src/drivers/gpu/amd_kms.rs)
# ---------------------------------------------------------------------------

@dataclasses.dataclass(frozen=True)
class FirmwareChipRule:
    pattern: str
    family: str
    vendor: str
    chip_name: str
    pci_vendor_id: int
    pci_device_ids: Tuple[int, ...]


CHIP_RULES: Tuple[FirmwareChipRule, ...] = (
    # Intel iwlwifi PCIe Wi-Fi (0x8086)
    FirmwareChipRule(
        pattern="iwlwifi-cc-a0-*.ucode",
        family="iwlwifi",
        vendor="Intel",
        chip_name="Intel Wi-Fi 6 AX200",
        pci_vendor_id=0x8086,
        pci_device_ids=(0x2723,),
    ),
    FirmwareChipRule(
        pattern="iwlwifi-QuZ-a0-hr-b0-*.ucode",
        family="iwlwifi",
        vendor="Intel",
        chip_name="Intel Wi-Fi 6 AX201 (CNVi)",
        pci_vendor_id=0x8086,
        pci_device_ids=(0x02F0, 0xA0F0),
    ),
    FirmwareChipRule(
        pattern="iwlwifi-Qu-*-hr-*.ucode",
        family="iwlwifi",
        vendor="Intel",
        chip_name="Intel Wi-Fi 6 AX201 (CNVi)",
        pci_vendor_id=0x8086,
        pci_device_ids=(0x02F0, 0xA0F0),
    ),
    FirmwareChipRule(
        pattern="iwlwifi-ty-a0-gf-a0-*.ucode",
        family="iwlwifi",
        vendor="Intel",
        chip_name="Intel Wi-Fi 6E AX210",
        pci_vendor_id=0x8086,
        pci_device_ids=(0x2725,),
    ),
    FirmwareChipRule(
        pattern="iwlwifi-so-a0-gf-a0-*.ucode",
        family="iwlwifi",
        vendor="Intel",
        chip_name="Intel Wi-Fi 6E AX211 (CNVi)",
        pci_vendor_id=0x8086,
        pci_device_ids=(0x51F0, 0x54F0),
    ),
    FirmwareChipRule(
        pattern="iwlwifi-9260-*.ucode",
        family="iwlwifi",
        vendor="Intel",
        chip_name="Intel Wireless-AC 9260",
        pci_vendor_id=0x8086,
        pci_device_ids=(0x2526,),
    ),
    FirmwareChipRule(
        pattern="iwlwifi-8265-*.ucode",
        family="iwlwifi",
        vendor="Intel",
        chip_name="Intel Dual Band Wireless-AC 8265",
        pci_vendor_id=0x8086,
        pci_device_ids=(0x24FD,),
    ),
    FirmwareChipRule(
        pattern="iwlwifi-*.ucode",
        family="iwlwifi",
        vendor="Intel",
        chip_name="Intel iwlwifi PCIe Wi-Fi",
        pci_vendor_id=0x8086,
        pci_device_ids=(),
    ),
    # Realtek rtw88 PCIe Wi-Fi (0x10EC)
    FirmwareChipRule(
        pattern="rtw88/rtw8821c*.bin",
        family="rtw88",
        vendor="Realtek",
        chip_name="Realtek RTL8821CE 802.11ac",
        pci_vendor_id=0x10EC,
        pci_device_ids=(0xC821,),
    ),
    FirmwareChipRule(
        pattern="rtw88/rtw8822b*.bin",
        family="rtw88",
        vendor="Realtek",
        chip_name="Realtek RTL8822BE 802.11ac",
        pci_vendor_id=0x10EC,
        pci_device_ids=(0xB822,),
    ),
    FirmwareChipRule(
        pattern="rtw88/rtw8822c*.bin",
        family="rtw88",
        vendor="Realtek",
        chip_name="Realtek RTL8822CE 802.11ac",
        pci_vendor_id=0x10EC,
        pci_device_ids=(0xC822,),
    ),
    FirmwareChipRule(
        pattern="rtw88/*.bin",
        family="rtw88",
        vendor="Realtek",
        chip_name="Realtek rtw88 802.11ac",
        pci_vendor_id=0x10EC,
        pci_device_ids=(),
    ),
    # Realtek rtw89 PCIe Wi-Fi (0x10EC)
    FirmwareChipRule(
        pattern="rtw89/rtw8852a*.bin",
        family="rtw89",
        vendor="Realtek",
        chip_name="Realtek RTL8852AE Wi-Fi 6",
        pci_vendor_id=0x10EC,
        pci_device_ids=(0x8852,),
    ),
    FirmwareChipRule(
        pattern="rtw89/rtw8852b*.bin",
        family="rtw89",
        vendor="Realtek",
        chip_name="Realtek RTL8852BE Wi-Fi 6",
        pci_vendor_id=0x10EC,
        pci_device_ids=(0xB852,),
    ),
    FirmwareChipRule(
        pattern="rtw89/rtw8852c*.bin",
        family="rtw89",
        vendor="Realtek",
        chip_name="Realtek RTL8852CE Wi-Fi 6E",
        pci_vendor_id=0x10EC,
        pci_device_ids=(0xC852,),
    ),
    FirmwareChipRule(
        pattern="rtw89/*.bin",
        family="rtw89",
        vendor="Realtek",
        chip_name="Realtek rtw89 Wi-Fi 6",
        pci_vendor_id=0x10EC,
        pci_device_ids=(),
    ),
    # AMD Radeon amdgpu Display/Compute Firmware (0x1002)
    FirmwareChipRule(
        pattern="amdgpu/polaris10_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon GCN4 Polaris 10",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x67DF, 0x6FDF),
    ),
    FirmwareChipRule(
        pattern="amdgpu/polaris11_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon GCN4 Polaris 11",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x67EF, 0x67FF),
    ),
    FirmwareChipRule(
        pattern="amdgpu/polaris12_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon GCN4 Polaris 12",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x6987, 0x699F),
    ),
    FirmwareChipRule(
        pattern="amdgpu/navi10_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon RDNA1 Navi 10",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x7310, 0x731F),
    ),
    FirmwareChipRule(
        pattern="amdgpu/navi14_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon RDNA1 Navi 14",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x7340, 0x734F),
    ),
    FirmwareChipRule(
        pattern="amdgpu/sienna_cichlid_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon RDNA2 Sienna Cichlid",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x73A5, 0x73BF),
    ),
    FirmwareChipRule(
        pattern="amdgpu/navy_flounder_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon RDNA2 Navy Flounder",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x73DF,),
    ),
    FirmwareChipRule(
        pattern="amdgpu/dimgrey_cavefish_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon RDNA2 Dimgrey Cavefish",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x73FF,),
    ),
    FirmwareChipRule(
        pattern="amdgpu/gc_11_0_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon RDNA3 Phoenix/Navi3x",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x744C, 0x747E, 0x7480, 0x15BF, 0x15C8, 0x150E),
    ),
    FirmwareChipRule(
        pattern="amdgpu/dcn_3_2_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon RDNA3 Display Core 3.2",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x744C, 0x747E, 0x7480),
    ),
    FirmwareChipRule(
        pattern="amdgpu/dcn_3_1_4_*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon RDNA3 Phoenix APU",
        pci_vendor_id=0x1002,
        pci_device_ids=(0x15BF, 0x15C8, 0x150E),
    ),
    FirmwareChipRule(
        pattern="amdgpu/*.bin",
        family="amdgpu",
        vendor="AMD",
        chip_name="AMD Radeon amdgpu",
        pci_vendor_id=0x1002,
        pci_device_ids=(),
    ),
)


# ---------------------------------------------------------------------------
# Pure Helpers: Classification, Canonical JSON, Container Packing & Parsing
# ---------------------------------------------------------------------------

def canonical_json_bytes(obj: Any) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def format_pci_id(val: int) -> str:
    return f"0x{val:04x}"


def classify_firmware_relpath(rel_posix: str) -> Optional[FirmwareChipRule]:
    if not rel_posix or rel_posix.startswith("/") or ".." in rel_posix.split("/"):
        return None
    parts = rel_posix.split("/")
    if len(parts) == 1:
        if not fnmatch.fnmatchcase(parts[0], "iwlwifi-*.ucode"):
            return None
    elif len(parts) == 2:
        if parts[0] not in ("rtw88", "rtw89", "amdgpu") or not parts[1].endswith(".bin"):
            return None
    else:
        return None

    for rule in CHIP_RULES:
        if fnmatch.fnmatchcase(rel_posix, rule.pattern):
            return rule
    return None


def build_wmosfw01_container(
    rel_posix: str, rule: FirmwareChipRule, payload: bytes
) -> Tuple[bytes, Dict[str, Any]]:
    if not payload:
        raise ValueError(f"Empty firmware blob rejected: {rel_posix}")

    primary_dev_id = rule.pci_device_ids[0] if rule.pci_device_ids else 0
    flags = FLAG_LOCAL_REDISTRIBUTABLE | FAMILY_CODES[rule.family]
    payload_digest = hashlib.sha256(payload).digest()

    meta_obj = {
        "chip_name": rule.chip_name,
        "family": rule.family,
        "pci_device_ids": [format_pci_id(d) for d in rule.pci_device_ids],
        "pci_vendor_id": format_pci_id(rule.pci_vendor_id),
        "source_relpath": rel_posix,
        "vendor": rule.vendor,
    }
    meta_bytes = canonical_json_bytes(meta_obj)

    header_prefix = struct.pack(
        "<8sIIIHHI",
        WMOSFW01_MAGIC,
        WMOSFW01_VERSION,
        len(meta_bytes),
        len(payload),
        rule.pci_vendor_id,
        primary_dev_id,
        flags,
    )
    assert len(header_prefix) == 28
    crc = zlib.crc32(meta_bytes, zlib.crc32(header_prefix)) & 0xFFFFFFFF

    container = header_prefix + struct.pack("<I32s", crc, payload_digest) + meta_bytes + payload
    assert len(container) == WMOSFW01_HEADER_LEN + len(meta_bytes) + len(payload)

    container_relpath = f"blobs/{rel_posix}.wmosfw"
    entry = {
        "chip_name": rule.chip_name,
        "container_bytes": len(container),
        "container_relpath": container_relpath,
        "container_sha256": hashlib.sha256(container).hexdigest(),
        "family": rule.family,
        "id": rel_posix.replace("/", "__"),
        "payload_bytes": len(payload),
        "payload_sha256": payload_digest.hex(),
        "pci_device_ids": [format_pci_id(d) for d in rule.pci_device_ids],
        "pci_vendor_id": format_pci_id(rule.pci_vendor_id),
        "source_relpath": rel_posix,
        "vendor": rule.vendor,
    }
    return container, entry


def parse_and_verify_container(raw: bytes) -> Tuple[Dict[str, Any], bytes, str]:
    if len(raw) < WMOSFW01_HEADER_LEN:
        raise ValueError("Container shorter than 64-byte WMOSFW01 header")
    (
        magic,
        version,
        meta_len,
        payload_len,
        pci_vendor_id,
        pci_device_id,
        flags,
        expected_crc,
        expected_payload_sha,
    ) = WMOSFW01_HEADER_STRUCT.unpack_from(raw, 0)

    if magic != WMOSFW01_MAGIC:
        raise ValueError(f"Invalid container magic: {magic!r}")
    if version != WMOSFW01_VERSION:
        raise ValueError(f"Unsupported WMOSFW01 version: {version}")
    if payload_len == 0:
        raise ValueError("Container payload_len is zero")

    payload_off = WMOSFW01_HEADER_LEN + meta_len
    total_len = payload_off + payload_len
    if total_len != len(raw):
        raise ValueError(
            f"Container size mismatch: header expects {total_len} B, actual {len(raw)} B"
        )

    meta_bytes = raw[WMOSFW01_HEADER_LEN:payload_off]
    actual_crc = zlib.crc32(meta_bytes, zlib.crc32(raw[:28])) & 0xFFFFFFFF
    if actual_crc != expected_crc:
        raise ValueError(
            f"Header/metadata CRC32 mismatch: expected {expected_crc:#010x}, actual {actual_crc:#010x}"
        )

    try:
        meta = json.loads(meta_bytes.decode("utf-8"))
    except Exception as exc:
        raise ValueError(f"Invalid UTF-8 JSON metadata block: {exc}") from exc

    payload = raw[payload_off:]
    actual_payload_sha = hashlib.sha256(payload).digest()
    if actual_payload_sha != expected_payload_sha:
        raise ValueError(
            "Payload SHA-256 mismatch: "
            f"expected {expected_payload_sha.hex()}, actual {actual_payload_sha.hex()}"
        )

    header_info = {
        "flags": flags,
        "meta": meta,
        "pci_device_id": pci_device_id,
        "pci_vendor_id": pci_vendor_id,
    }
    return header_info, payload, actual_payload_sha.hex()


# ---------------------------------------------------------------------------
# Filesystem Pack & Verify Workflows
# ---------------------------------------------------------------------------

def _safe_resolve_under(base_dir: pathlib.Path, rel_posix: str) -> pathlib.Path:
    if not rel_posix or rel_posix.startswith("/") or "\\" in rel_posix:
        raise ValueError(f"Unsafe relative path: {rel_posix!r}")
    parts = rel_posix.split("/")
    if any(p in ("", ".", "..") for p in parts):
        raise ValueError(f"Path traversal segment rejected: {rel_posix!r}")
    base_resolved = base_dir.resolve()
    target = (base_resolved / pathlib.PurePosixPath(rel_posix)).resolve()
    try:
        target.relative_to(base_resolved)
    except ValueError as exc:
        raise ValueError(f"Resolved path escapes root: {rel_posix!r}") from exc
    return target


def discover_firmware_files(src_dir: pathlib.Path) -> List[Tuple[str, pathlib.Path, FirmwareChipRule]]:
    src_root = src_dir.resolve()
    if not src_root.is_dir():
        raise FileNotFoundError(f"Source firmware directory not found: {src_dir}")

    discovered: List[Tuple[str, pathlib.Path, FirmwareChipRule]] = []

    # 1. Top-level iwlwifi-*.ucode
    for child in sorted(src_root.iterdir(), key=lambda p: p.name):
        if not child.is_file():
            continue
        resolved = child.resolve()
        try:
            resolved.relative_to(src_root)
        except ValueError:
            continue
        rule = classify_firmware_relpath(child.name)
        if rule is not None:
            discovered.append((child.name, resolved, rule))

    # 2. Subdirectory families: rtw88/*.bin, rtw89/*.bin, amdgpu/*.bin
    for subdir_name in ("rtw88", "rtw89", "amdgpu"):
        sub = src_root / subdir_name
        if not sub.is_dir():
            continue
        for child in sorted(sub.iterdir(), key=lambda p: p.name):
            if not child.is_file():
                continue
            resolved = child.resolve()
            try:
                resolved.relative_to(src_root)
            except ValueError:
                continue
            rel_posix = f"{subdir_name}/{child.name}"
            rule = classify_firmware_relpath(rel_posix)
            if rule is not None:
                discovered.append((rel_posix, resolved, rule))

    discovered.sort(key=lambda item: item[0])
    return discovered


def compute_manifest_digest(manifest_body: Dict[str, Any]) -> str:
    body = {k: v for k, v in manifest_body.items() if k != "manifest_sha256"}
    return hashlib.sha256(canonical_json_bytes(body)).hexdigest()


def pack_firmware_dir(src_dir: pathlib.Path, out_dir: pathlib.Path) -> Dict[str, Any]:
    files = discover_firmware_files(src_dir)
    if not files:
        raise ValueError(
            "No supported firmware blobs found in source directory "
            "(expected iwlwifi-*.ucode, rtw88/*.bin, rtw89/*.bin, or amdgpu/*.bin)"
        )

    out_root = out_dir.resolve()
    out_root.mkdir(parents=True, exist_ok=True)

    entries: List[Dict[str, Any]] = []
    pci_index: Dict[str, List[str]] = {}

    for rel_posix, full_path, rule in files:
        payload = full_path.read_bytes()
        container, entry = build_wmosfw01_container(rel_posix, rule, payload)
        dest_path = _safe_resolve_under(out_root, entry["container_relpath"])
        dest_path.parent.mkdir(parents=True, exist_ok=True)
        dest_path.write_bytes(container)
        entries.append(entry)

        for dev_hex in entry["pci_device_ids"]:
            pci_key = f"{entry['pci_vendor_id']}:{dev_hex}"
            pci_index.setdefault(pci_key, []).append(entry["container_relpath"])

    for key in pci_index:
        pci_index[key] = sorted(set(pci_index[key]))

    manifest: Dict[str, Any] = {
        "entries": entries,
        "entry_count": len(entries),
        "format": "WMOSFW01",
        "generator": "wmos_fw_pack.py",
        "legal_notice": LEGAL_NOTICE,
        "pci_id_map": dict(sorted(pci_index.items())),
        "schema_version": 1,
    }
    manifest["manifest_sha256"] = compute_manifest_digest(manifest)

    manifest_path = out_root / "manifest.json"
    manifest_path.write_text(
        json.dumps(manifest, indent=2, sort_keys=True, ensure_ascii=True) + "\n",
        encoding="utf-8",
    )
    return manifest


def verify_firmware_dir(out_dir: pathlib.Path) -> Tuple[bool, List[str], int]:
    errors: List[str] = []
    out_root = out_dir.resolve()
    manifest_path = out_root / "manifest.json"
    if not manifest_path.is_file():
        return False, [f"Missing manifest.json in {out_dir}"], 0

    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return False, [f"Failed to parse manifest.json: {exc}"], 0

    if not isinstance(manifest, dict):
        return False, ["manifest.json top-level value must be an object"], 0
    if manifest.get("format") != "WMOSFW01" or manifest.get("schema_version") != 1:
        return False, ["manifest.json format/schema_version mismatch (expected WMOSFW01 v1)"], 0

    recorded_manifest_sha = manifest.get("manifest_sha256")
    actual_manifest_sha = compute_manifest_digest(manifest)
    if not isinstance(recorded_manifest_sha, str) or recorded_manifest_sha != actual_manifest_sha:
        errors.append(
            f"manifest_sha256 mismatch: expected {recorded_manifest_sha!r}, actual {actual_manifest_sha!r}"
        )

    entries = manifest.get("entries")
    if not isinstance(entries, list) or len(entries) == 0:
        errors.append("manifest.json contains no firmware entries")
        return False, errors, 0
    if manifest.get("entry_count") != len(entries):
        errors.append(
            f"manifest entry_count mismatch: {manifest.get('entry_count')} != {len(entries)}"
        )

    verified_count = 0
    for idx, entry in enumerate(entries):
        if not isinstance(entry, dict):
            errors.append(f"entry[{idx}] is not a JSON object")
            continue
        rel = entry.get("container_relpath")
        if not isinstance(rel, str):
            errors.append(f"entry[{idx}] missing container_relpath")
            continue
        try:
            blob_path = _safe_resolve_under(out_root, rel)
        except ValueError as exc:
            errors.append(f"entry[{idx}]: {exc}")
            continue
        if not blob_path.is_file():
            errors.append(f"entry[{idx}] missing container file: {rel}")
            continue

        raw = blob_path.read_bytes()
        if len(raw) != entry.get("container_bytes"):
            errors.append(
                f"{rel}: container_bytes mismatch ({len(raw)} != {entry.get('container_bytes')})"
            )

        actual_container_sha = hashlib.sha256(raw).hexdigest()
        if actual_container_sha != entry.get("container_sha256"):
            errors.append(
                f"{rel}: container_sha256 mismatch "
                f"(expected {entry.get('container_sha256')}, actual {actual_container_sha})"
            )

        try:
            hdr_info, payload, actual_payload_sha = parse_and_verify_container(raw)
        except ValueError as exc:
            errors.append(f"{rel}: {exc}")
            continue

        if len(payload) != entry.get("payload_bytes"):
            errors.append(
                f"{rel}: payload_bytes mismatch ({len(payload)} != {entry.get('payload_bytes')})"
            )
        if actual_payload_sha != entry.get("payload_sha256"):
            errors.append(
                f"{rel}: payload_sha256 mismatch "
                f"(expected {entry.get('payload_sha256')}, actual {actual_payload_sha})"
            )

        meta = hdr_info["meta"]
        if (
            meta.get("source_relpath") != entry.get("source_relpath")
            or meta.get("family") != entry.get("family")
            or meta.get("pci_vendor_id") != entry.get("pci_vendor_id")
            or meta.get("pci_device_ids") != entry.get("pci_device_ids")
        ):
            errors.append(f"{rel}: embedded WMOSFW01 metadata diverges from manifest.json")
            continue

        verified_count += 1

    return len(errors) == 0, errors, verified_count


# ---------------------------------------------------------------------------
# Built-In End-to-End Self-Test
# ---------------------------------------------------------------------------

def _make_mock_iwl_tlv_blob() -> bytes:
    desc = b"WMOS-MOCK-AX210-UCODE".ljust(64, b"\x00")
    header = struct.pack("<I4s64sII8s", 0, b"IWL\n", desc, 86, 2026, b"\x00" * 8)
    section_payload = b"\xA5" * 24
    section = struct.pack("<II", 19, len(section_payload)) + section_payload
    return header + section


def run_self_test() -> bool:
    with tempfile.TemporaryDirectory(prefix="wmos_fw_pack_selftest_") as tmp:
        root = pathlib.Path(tmp)
        src_dir = root / "src_firmware"
        out_dir = root / "packed_firmware"

        # Create mock blobs for all four supported families plus one ignored file.
        (src_dir / "rtw88").mkdir(parents=True, exist_ok=True)
        (src_dir / "rtw89").mkdir(parents=True, exist_ok=True)
        (src_dir / "amdgpu").mkdir(parents=True, exist_ok=True)

        (src_dir / "iwlwifi-ty-a0-gf-a0-86.ucode").write_bytes(_make_mock_iwl_tlv_blob())
        (src_dir / "rtw88" / "rtw8822c_fw.bin").write_bytes(b"RTW8822C-MOCK-FW-" + bytes(range(64)))
        (src_dir / "rtw89" / "rtw8852b_fw.bin").write_bytes(b"RTW8852B-MOCK-FW-" + bytes(range(80)))
        (src_dir / "amdgpu" / "gc_11_0_0_mec.bin").write_bytes(
            b"AMDGPU-RDNA3-MEC-MOCK-" + bytes(range(96))
        )
        (src_dir / "UNRELATED_README.txt").write_text("must be ignored\n", encoding="utf-8")

        # 1. Pack firmware directory and validate manifest structure & PCI IDs.
        manifest = pack_firmware_dir(src_dir, out_dir)
        if manifest["format"] != "WMOSFW01" or manifest["entry_count"] != 4:
            print("SELFTEST FAIL: unexpected manifest entry_count", file=sys.stderr)
            return False

        pci_map = manifest["pci_id_map"]
        expected_pci_keys = {
            "0x8086:0x2725",  # Intel AX210
            "0x10ec:0xc822",  # Realtek RTL8822CE
            "0x10ec:0xb852",  # Realtek RTL8852BE
            "0x1002:0x744c",  # AMD RDNA3 Navi31
        }
        if not expected_pci_keys.issubset(set(pci_map.keys())):
            print(f"SELFTEST FAIL: missing PCI mappings: {expected_pci_keys - set(pci_map.keys())}", file=sys.stderr)
            return False

        # 2. Clean verification must succeed.
        ok, errs, count = verify_firmware_dir(out_dir)
        if not ok or count != 4 or errs:
            print(f"SELFTEST FAIL: clean verify failed: ok={ok} count={count} errs={errs}", file=sys.stderr)
            return False

        # 3. Tamper 1 byte in a packaged WMOSFW01 payload and confirm strict rejection.
        target_blob = out_dir / "blobs" / "iwlwifi-ty-a0-gf-a0-86.ucode.wmosfw"
        original_bytes = target_blob.read_bytes()
        tampered_payload = bytearray(original_bytes)
        tampered_payload[-1] ^= 0x01
        target_blob.write_bytes(bytes(tampered_payload))

        ok_t1, errs_t1, _ = verify_firmware_dir(out_dir)
        if ok_t1 or not any("SHA-256" in e or "sha256" in e for e in errs_t1):
            print(f"SELFTEST FAIL: payload 1-byte tamper was not rejected: {errs_t1}", file=sys.stderr)
            return False

        # Restore and confirm pass again.
        target_blob.write_bytes(original_bytes)
        ok_restore, errs_restore, _ = verify_firmware_dir(out_dir)
        if not ok_restore or errs_restore:
            print(f"SELFTEST FAIL: verify after restore failed: {errs_restore}", file=sys.stderr)
            return False

        # 4. Tamper 1 byte in WMOSFW01 metadata region and confirm CRC32 + container hash rejection.
        tampered_meta = bytearray(original_bytes)
        tampered_meta[WMOSFW01_HEADER_LEN + 2] ^= 0x01
        target_blob.write_bytes(bytes(tampered_meta))
        ok_t2, errs_t2, _ = verify_firmware_dir(out_dir)
        if ok_t2 or not any("CRC32" in e for e in errs_t2):
            print(f"SELFTEST FAIL: metadata 1-byte tamper was not rejected: {errs_t2}", file=sys.stderr)
            return False
        target_blob.write_bytes(original_bytes)

        # 5. Tamper manifest.json and confirm manifest_sha256 rejection.
        manifest_path = out_dir / "manifest.json"
        orig_manifest_text = manifest_path.read_text(encoding="utf-8")
        manifest_path.write_text(
            orig_manifest_text.replace("Intel Wi-Fi 6E AX210", "Intel Wi-Fi 6E AX999"),
            encoding="utf-8",
        )
        ok_t3, errs_t3, _ = verify_firmware_dir(out_dir)
        if ok_t3 or not any("manifest_sha256" in e for e in errs_t3):
            print(f"SELFTEST FAIL: manifest tamper was not rejected: {errs_t3}", file=sys.stderr)
            return False

    print("WMOS_FW_PACK_SELFTEST_PASS")
    return True


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------

def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="wmos_fw_pack.py",
        description="Package and verify locally sourced redistributable firmware blobs in WMOSFW01 format.",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in pack, verify, and 1-byte tamper-rejection self-test in a temp directory.",
    )
    subparsers = parser.add_subparsers(dest="command")

    p_pack = subparsers.add_parser(
        "pack",
        help="Package supported firmware blobs from <src_dir> into <out_dir> (WMOSFW01 + manifest.json).",
    )
    p_pack.add_argument("src_dir", type=pathlib.Path, help="Local source firmware directory.")
    p_pack.add_argument("out_dir", type=pathlib.Path, help="Destination WMOS firmware pack directory.")

    p_verify = subparsers.add_parser(
        "verify",
        help="Cryptographically verify manifest.json and all WMOSFW01 containers in <out_dir>.",
    )
    p_verify.add_argument("out_dir", type=pathlib.Path, help="Packaged WMOS firmware directory to verify.")
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.command == "pack":
        try:
            manifest = pack_firmware_dir(args.src_dir, args.out_dir)
        except Exception as exc:
            print(f"ERROR: pack failed: {exc}", file=sys.stderr)
            return 1
        print(
            f"WMOSFW01 pack complete: entries={manifest['entry_count']} "
            f"pci_ids={len(manifest['pci_id_map'])} manifest_sha256={manifest['manifest_sha256'][:16]}..."
        )
        return 0

    if args.command == "verify":
        ok, errs, count = verify_firmware_dir(args.out_dir)
        if not ok:
            for err in errs:
                print(f"VERIFY ERROR: {err}", file=sys.stderr)
            return 1
        print(f"WMOSFW01 verify ok: entries={count}")
        return 0

    parser.print_help()
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
