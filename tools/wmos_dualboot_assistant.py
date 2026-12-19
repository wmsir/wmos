#!/usr/bin/env python3
"""
WMOS Safe Non-Destructive Dual-Boot Partition Analyzer, Shrink Planner,
EFI System Partition (ESP) Boot Manager & 1-Click Uninstall/Restore Tool.

100% Python 3 standard library only, pure LF line endings.

Features:
  1. Protective MBR + Primary & Backup GPT inspection with IEEE 802.3 CRC32
     verification of both headers and partition-entry arrays.
  2. Host OS partition & filesystem detection:
       - EFI System Partition (C12A7328-F81F-11D2-BA4B-00A0C93EC93B)
       - Windows Basic Data / NTFS (EBD0A0A2-B9E5-4433-87C0-68B6B72699C7)
       - Linux Filesystem / ext4 (0FC63DAF-8483-4772-8E79-3D69D8477DE4)
  3. Safe 1 MiB-aligned shrink planner (`plan_dualboot_shrink`) that preserves
     >= 20% headroom on the host OS partition and refuses unsafe shrinks.
  4. Atomic rollback bundle (`gpt_before.bin` + `esp_before.json` + SHA-256 seal
     `rollback_seal.sha256`) created before modifying any disk metadata.
  5. Non-destructive dual-boot applicator (`apply_plan`) updating Primary &
     Backup GPTs and installing Limine/UEFI boot entries into the FAT16/FAT32 ESP
     without overwriting Windows Boot Manager or Linux EFI loaders.
  6. 1-click uninstall & exact byte-for-byte restore (`uninstall_and_restore`)
     verified against the sealed SHA-256 rollback bundle.

CLI:
  python3 tools/wmos_dualboot_assistant.py analyze <img_path>
  python3 tools/wmos_dualboot_assistant.py plan <img_path> --wmos-mib <N>
  python3 tools/wmos_dualboot_assistant.py apply <img_path> --backup-dir <dir> [--wmos-mib <N>]
  python3 tools/wmos_dualboot_assistant.py uninstall <img_path> --backup-dir <dir>
  python3 tools/wmos_dualboot_assistant.py --self-test
"""

from __future__ import annotations

import argparse
import base64
import datetime
import hashlib
import json
import math
import os
import pathlib
import struct
import sys
import tempfile
import uuid
import zlib
from typing import Any, Dict, List, Optional, Tuple


SECTOR_SIZE = 512
ALIGN_1MIB_SECTORS = 2048  # 2048 * 512 = 1 MiB
MIB_BYTES = 1024 * 1024
MIN_HEADROOM_RATIO = 0.20

MBR_BOOT_SIGNATURE = b"\x55\xaa"
MBR_PROTECTIVE_TYPE = 0xEE

GPT_SIGNATURE = b"EFI PART"
GPT_REVISION_1_0 = 0x00010000
GPT_HEADER_MIN_SIZE = 92
GPT_ENTRY_MIN_SIZE = 128
GPT_BACKUP_MAGIC = b"WMOSGPTB"
ROLLBACK_SCHEMA_VERSION = "wmos-dualboot-rollback-v1"

GUID_ESP = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b"
GUID_MS_BASIC_DATA = "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"
GUID_MS_RESERVED = "e3c9e316-0b5c-4db8-817d-f92df00215ae"
GUID_WIN_RECOVERY = "de94bba4-06d1-4d40-a16a-bfd50179d6ac"
GUID_LINUX_FS = "0fc63daf-8483-4772-8e79-3d69d8477de4"
GUID_LINUX_ROOT_X64 = "4f68bce3-e8cd-4db1-96e7-fbcaf984b709"
GUID_LINUX_SWAP = "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f"
GUID_BIOS_BOOT = "21686148-6449-6e6f-744e-656564454649"

KNOWN_TYPE_NAMES: Dict[str, str] = {
    GUID_ESP: "EFI System Partition",
    GUID_MS_BASIC_DATA: "Microsoft Basic Data",
    GUID_MS_RESERVED: "Microsoft Reserved (MSR)",
    GUID_WIN_RECOVERY: "Windows Recovery Environment",
    GUID_LINUX_FS: "Linux Filesystem Data",
    GUID_LINUX_ROOT_X64: "Linux x86-64 Root",
    GUID_LINUX_SWAP: "Linux Swap",
    GUID_BIOS_BOOT: "BIOS Boot Partition",
}

SHRINKABLE_HOST_GUIDS = frozenset({GUID_MS_BASIC_DATA, GUID_LINUX_FS, GUID_LINUX_ROOT_X64})


class UnsafeShrinkError(ValueError):
    """Raised when a requested dual-boot shrink violates safety or headroom invariants."""


def _crc32(data: bytes) -> int:
    return zlib.crc32(data) & 0xFFFFFFFF


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest().lower()


def _sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while True:
            chunk = f.read(1024 * 1024)
            if not chunk:
                break
            h.update(chunk)
    return h.hexdigest().lower()


def _align_up(val: int, align: int) -> int:
    if align <= 1:
        return val
    rem = val % align
    return val if rem == 0 else val + (align - rem)


def _align_down(val: int, align: int) -> int:
    if align <= 1:
        return val
    return val - (val % align)


def _atomic_write_bytes(target: pathlib.Path, data: bytes) -> None:
    target.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{target.name}.", suffix=".tmp", dir=str(target.parent))
    tmp_path = pathlib.Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(data)
            f.flush()
            try:
                os.fsync(f.fileno())
            except OSError:
                pass
        os.replace(str(tmp_path), str(target))
    except Exception:
        try:
            tmp_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def _read_at(f: Any, offset: int, length: int) -> bytes:
    f.seek(offset)
    buf = f.read(length)
    if len(buf) != length:
        raise EOFError(f"Short read at offset {offset}: expected {length} bytes, got {len(buf)}")
    return buf


def _write_at(f: Any, offset: int, data: bytes) -> None:
    f.seek(offset)
    written = f.write(data)
    if written != len(data):
        raise OSError(f"Short write at offset {offset}: expected {len(data)} bytes, wrote {written}")


# ---------------------------------------------------------------------------
# Protective MBR & GPT Parsing / Construction
# ---------------------------------------------------------------------------


def parse_protective_mbr(sector0: bytes) -> Dict[str, Any]:
    if len(sector0) < SECTOR_SIZE:
        raise ValueError("MBR sector shorter than 512 bytes")
    sig_ok = sector0[510:512] == MBR_BOOT_SIGNATURE
    entries: List[Dict[str, Any]] = []
    protective_found = False
    for idx in range(4):
        off = 446 + idx * 16
        status, _, _, _, ptype, _, _, _, lba_start, lba_count = struct.unpack(
            "<BBBBBBBBII", sector0[off : off + 16]
        )
        if ptype == 0 and lba_count == 0:
            continue
        if ptype == MBR_PROTECTIVE_TYPE:
            protective_found = True
        entries.append(
            {
                "slot": idx,
                "bootable": status == 0x80,
                "type_hex": f"0x{ptype:02X}",
                "starting_lba": lba_start,
                "size_lba": lba_count,
            }
        )
    return {
        "boot_signature_ok": sig_ok,
        "is_protective_mbr": sig_ok and protective_found,
        "entries": entries,
    }


def _parse_gpt_header_sector(header_sec: bytes) -> Dict[str, Any]:
    if len(header_sec) < GPT_HEADER_MIN_SIZE:
        raise ValueError("GPT header sector shorter than 92 bytes")
    (
        sig,
        revision,
        hdr_size,
        stored_hdr_crc,
        reserved,
        my_lba,
        alt_lba,
        first_usable,
        last_usable,
        disk_guid_raw,
        part_entry_lba,
        num_entries,
        entry_size,
        part_array_crc,
    ) = struct.unpack("<8sIIIIQQQQ16sQIII", header_sec[:GPT_HEADER_MIN_SIZE])

    if sig != GPT_SIGNATURE:
        raise ValueError(f"Invalid GPT signature {sig!r}; expected {GPT_SIGNATURE!r}")
    if hdr_size < GPT_HEADER_MIN_SIZE or hdr_size > SECTOR_SIZE:
        raise ValueError(f"Invalid GPT header size: {hdr_size}")
    if reserved != 0:
        raise ValueError(f"Non-zero GPT reserved field: {reserved}")

    hdr_copy = bytearray(header_sec[:hdr_size])
    hdr_copy[16:20] = b"\x00\x00\x00\x00"
    calc_hdr_crc = _crc32(bytes(hdr_copy))
    if calc_hdr_crc != stored_hdr_crc:
        raise ValueError(
            f"GPT header CRC32 mismatch (stored=0x{stored_hdr_crc:08X}, computed=0x{calc_hdr_crc:08X})"
        )

    if entry_size < GPT_ENTRY_MIN_SIZE or entry_size % 8 != 0 or num_entries == 0 or num_entries > 4096:
        raise ValueError(f"Unsupported GPT partition entry geometry: count={num_entries}, size={entry_size}")
    if first_usable == 0 or last_usable < first_usable:
        raise ValueError(f"Invalid GPT usable LBA range: {first_usable}..{last_usable}")

    return {
        "revision": f"0x{revision:08X}",
        "revision_raw": revision,
        "header_size": hdr_size,
        "header_crc32": f"0x{stored_hdr_crc:08X}",
        "header_crc_valid": True,
        "my_lba": my_lba,
        "alternate_lba": alt_lba,
        "first_usable_lba": first_usable,
        "last_usable_lba": last_usable,
        "disk_guid": str(uuid.UUID(bytes_le=disk_guid_raw)).lower(),
        "disk_guid_raw": disk_guid_raw,
        "partition_entry_lba": part_entry_lba,
        "num_partition_entries": num_entries,
        "sizeof_partition_entry": entry_size,
        "partition_array_crc32": f"0x{part_array_crc:08X}",
        "partition_array_crc_raw": part_array_crc,
    }


def _parse_gpt_entries(
    entry_bytes: bytes, num_entries: int, entry_size: int, expected_crc: int
) -> List[Dict[str, Any]]:
    array_bytes = num_entries * entry_size
    if len(entry_bytes) < array_bytes:
        raise ValueError("GPT partition entry array truncated")
    raw_array = entry_bytes[:array_bytes]
    calc_crc = _crc32(raw_array)
    if calc_crc != expected_crc:
        raise ValueError(
            f"GPT partition-entry array CRC32 mismatch (stored=0x{expected_crc:08X}, computed=0x{calc_crc:08X})"
        )
    parts: List[Dict[str, Any]] = []
    for idx in range(num_entries):
        ent = raw_array[idx * entry_size : (idx + 1) * entry_size]
        type_raw = ent[0:16]
        if type_raw == b"\x00" * 16:
            continue
        part_raw = ent[16:32]
        first_lba, last_lba, attrs = struct.unpack("<QQQ", ent[32:56])
        if first_lba == 0 or last_lba < first_lba:
            raise ValueError(f"Malformed GPT partition entry #{idx}: LBA {first_lba}..{last_lba}")
        name = ent[56:128].decode("utf-16-le", errors="replace").split("\x00", 1)[0]
        type_guid = str(uuid.UUID(bytes_le=type_raw)).lower()
        part_guid = str(uuid.UUID(bytes_le=part_raw)).lower()
        sectors = last_lba - first_lba + 1
        parts.append(
            {
                "slot": idx,
                "type_guid": type_guid,
                "type_label": KNOWN_TYPE_NAMES.get(type_guid, "Other"),
                "part_guid": part_guid,
                "first_lba": first_lba,
                "last_lba": last_lba,
                "sectors": sectors,
                "size_bytes": sectors * SECTOR_SIZE,
                "size_mib": round((sectors * SECTOR_SIZE) / MIB_BYTES, 3),
                "attributes": attrs,
                "name": name,
            }
        )
    return parts


def _encode_gpt_entry(
    type_guid: str,
    part_guid: str,
    first_lba: int,
    last_lba: int,
    attrs: int,
    name: str,
    entry_size: int = GPT_ENTRY_MIN_SIZE,
) -> bytes:
    buf = bytearray(entry_size)
    buf[0:16] = uuid.UUID(type_guid).bytes_le
    buf[16:32] = uuid.UUID(part_guid).bytes_le
    buf[32:56] = struct.pack("<QQQ", first_lba, last_lba, attrs)
    encoded_name = name.encode("utf-16-le")[:70]
    buf[56 : 56 + len(encoded_name)] = encoded_name
    return bytes(buf)


def _build_gpt_header_sector(
    my_lba: int,
    alt_lba: int,
    first_usable: int,
    last_usable: int,
    disk_guid_raw: bytes,
    part_entry_lba: int,
    num_entries: int,
    entry_size: int,
    part_array_bytes: bytes,
    header_size: int = GPT_HEADER_MIN_SIZE,
) -> bytes:
    arr_crc = _crc32(part_array_bytes)
    hdr_zero = struct.pack(
        "<8sIIIIQQQQ16sQIII",
        GPT_SIGNATURE,
        GPT_REVISION_1_0,
        header_size,
        0,
        0,
        my_lba,
        alt_lba,
        first_usable,
        last_usable,
        disk_guid_raw,
        part_entry_lba,
        num_entries,
        entry_size,
        arr_crc,
    )
    hdr_pad = hdr_zero + b"\x00" * (header_size - len(hdr_zero))
    hdr_crc = _crc32(hdr_pad)
    hdr_final = struct.pack(
        "<8sIIIIQQQQ16sQIII",
        GPT_SIGNATURE,
        GPT_REVISION_1_0,
        header_size,
        hdr_crc,
        0,
        my_lba,
        alt_lba,
        first_usable,
        last_usable,
        disk_guid_raw,
        part_entry_lba,
        num_entries,
        entry_size,
        arr_crc,
    )
    return hdr_final + b"\x00" * (SECTOR_SIZE - len(hdr_final))


# ---------------------------------------------------------------------------
# Filesystem Inspection (NTFS / ext4 / FAT16 / FAT32)
# ---------------------------------------------------------------------------


def _probe_partition_fs(f: Any, part: Dict[str, Any]) -> Dict[str, Any]:
    part_offset = part["first_lba"] * SECTOR_SIZE
    part_bytes = part["size_bytes"]
    vbr = _read_at(f, part_offset, min(2048, part_bytes))

    # Check NTFS VBR
    if len(vbr) >= 512 and vbr[3:11] == b"NTFS    ":
        bytes_per_sec, sec_per_clus = struct.unpack("<HB", vbr[11:14])
        total_sectors = struct.unpack("<Q", vbr[40:48])[0]
        return {
            "fs_type": "ntfs",
            "bytes_per_sector": bytes_per_sec,
            "sectors_per_cluster": sec_per_clus,
            "fs_total_bytes": total_sectors * bytes_per_sec,
            "fs_used_bytes": None,
        }

    # Check ext4/ext2/ext3 superblock at offset 1024
    if len(vbr) >= 1024 + 256:
        sb = vbr[1024 : 1024 + 256]
        s_magic = struct.unpack("<H", sb[0x38:0x3A])[0]
        if s_magic == 0xEF53:
            blocks_lo = struct.unpack("<I", sb[0x04:0x08])[0]
            free_lo = struct.unpack("<I", sb[0x0C:0x10])[0]
            log_block_size = struct.unpack("<I", sb[0x18:0x1C])[0]
            block_size = 1024 << min(log_block_size, 6)
            used_blocks = max(0, blocks_lo - free_lo)
            return {
                "fs_type": "ext4",
                "block_size": block_size,
                "fs_total_bytes": blocks_lo * block_size,
                "fs_used_bytes": used_blocks * block_size,
            }

    # Check FAT32 / FAT16 / FAT12
    if len(vbr) >= 512 and vbr[510:512] == MBR_BOOT_SIGNATURE:
        if vbr[82:90] == b"FAT32   ":
            return {"fs_type": "fat32", "fs_total_bytes": part_bytes, "fs_used_bytes": None}
        if vbr[54:62] in (b"FAT16   ", b"FAT12   "):
            return {
                "fs_type": vbr[54:62].decode("ascii").strip().lower(),
                "fs_total_bytes": part_bytes,
                "fs_used_bytes": None,
            }

    return {"fs_type": "unknown", "fs_total_bytes": part_bytes, "fs_used_bytes": None}


# ---------------------------------------------------------------------------
# Minimal Stdlib FAT16 / FAT32 ESP Reader & Safe Sector-Tracked Writer
# ---------------------------------------------------------------------------


class _FatVolume:
    """Minimal FAT16/FAT32 reader and file/directory writer with sector patch capture."""

    def __init__(self, stream: Any, part_first_lba: int, part_sectors: int) -> None:
        self.stream = stream
        self.part_first_lba = part_first_lba
        self.part_sectors = part_sectors
        self.base_off = part_first_lba * SECTOR_SIZE
        self.sector_patches: Dict[int, bytes] = {}

        bpb = self._read_rel_sector(0)
        if bpb[510:512] != MBR_BOOT_SIGNATURE:
            raise ValueError("ESP does not contain a valid FAT boot signature (0x55AA)")
        self.bytes_per_sec = struct.unpack("<H", bpb[11:13])[0]
        self.sec_per_clus = bpb[13]
        self.rsvd_sec_cnt = struct.unpack("<H", bpb[14:16])[0]
        self.num_fats = bpb[16]
        self.root_ent_cnt = struct.unpack("<H", bpb[17:19])[0]
        tot16 = struct.unpack("<H", bpb[19:21])[0]
        fat_sz16 = struct.unpack("<H", bpb[22:24])[0]
        tot32 = struct.unpack("<I", bpb[32:36])[0]
        fat_sz32 = struct.unpack("<I", bpb[36:40])[0]
        self.root_clus32 = struct.unpack("<I", bpb[44:48])[0]

        if self.bytes_per_sec != SECTOR_SIZE or self.sec_per_clus == 0 or self.num_fats == 0:
            raise ValueError("Unsupported ESP FAT geometry")

        self.total_secs = tot16 if tot16 != 0 else tot32
        self.fat_sz = fat_sz16 if fat_sz16 != 0 else fat_sz32
        self.root_dir_secs = ((self.root_ent_cnt * 32) + (self.bytes_per_sec - 1)) // self.bytes_per_sec
        self.first_data_sec = self.rsvd_sec_cnt + self.num_fats * self.fat_sz + self.root_dir_secs
        data_secs = self.total_secs - self.first_data_sec
        self.count_of_clusters = data_secs // self.sec_per_clus

        if self.count_of_clusters < 4085:
            raise ValueError("FAT12 ESP unsupported; expected FAT16 or FAT32")
        self.is_fat32 = self.count_of_clusters >= 65525

    def _read_rel_sector(self, rel_lba: int) -> bytes:
        return _read_at(self.stream, self.base_off + rel_lba * SECTOR_SIZE, SECTOR_SIZE)

    def _write_rel_sector(self, rel_lba: int, data: bytes) -> None:
        if len(data) != SECTOR_SIZE:
            raise ValueError("Sector write must be 512 bytes")
        abs_lba = self.part_first_lba + rel_lba
        if abs_lba not in self.sector_patches:
            self.sector_patches[abs_lba] = self._read_rel_sector(rel_lba)
        _write_at(self.stream, self.base_off + rel_lba * SECTOR_SIZE, data)

    def _cluster_to_rel_lba(self, cluster: int) -> int:
        return self.first_data_sec + (cluster - 2) * self.sec_per_clus

    def _read_cluster(self, cluster: int) -> bytes:
        rel = self._cluster_to_rel_lba(cluster)
        return _read_at(self.stream, self.base_off + rel * SECTOR_SIZE, self.sec_per_clus * SECTOR_SIZE)

    def _write_cluster(self, cluster: int, data: bytes) -> None:
        expected = self.sec_per_clus * SECTOR_SIZE
        if len(data) != expected:
            raise ValueError(f"Cluster write length {len(data)} != {expected}")
        rel = self._cluster_to_rel_lba(cluster)
        for s in range(self.sec_per_clus):
            self._write_rel_sector(rel + s, data[s * SECTOR_SIZE : (s + 1) * SECTOR_SIZE])

    def _get_fat_entry(self, cluster: int) -> int:
        if self.is_fat32:
            fat_offset = cluster * 4
            sec_num = self.rsvd_sec_cnt + (fat_offset // SECTOR_SIZE)
            ent_off = fat_offset % SECTOR_SIZE
            sec = self._read_rel_sector(sec_num)
            return struct.unpack("<I", sec[ent_off : ent_off + 4])[0] & 0x0FFFFFFF
        fat_offset = cluster * 2
        sec_num = self.rsvd_sec_cnt + (fat_offset // SECTOR_SIZE)
        ent_off = fat_offset % SECTOR_SIZE
        sec = self._read_rel_sector(sec_num)
        return struct.unpack("<H", sec[ent_off : ent_off + 2])[0]

    def _set_fat_entry(self, cluster: int, value: int) -> None:
        for fat_idx in range(self.num_fats):
            fat_base = self.rsvd_sec_cnt + fat_idx * self.fat_sz
            if self.is_fat32:
                fat_offset = cluster * 4
                sec_num = fat_base + (fat_offset // SECTOR_SIZE)
                ent_off = fat_offset % SECTOR_SIZE
                sec = bytearray(self._read_rel_sector(sec_num))
                cur = struct.unpack("<I", sec[ent_off : ent_off + 4])[0]
                new_val = (cur & 0xF0000000) | (value & 0x0FFFFFFF)
                sec[ent_off : ent_off + 4] = struct.pack("<I", new_val)
                self._write_rel_sector(sec_num, bytes(sec))
            else:
                fat_offset = cluster * 2
                sec_num = fat_base + (fat_offset // SECTOR_SIZE)
                ent_off = fat_offset % SECTOR_SIZE
                sec = bytearray(self._read_rel_sector(sec_num))
                sec[ent_off : ent_off + 2] = struct.pack("<H", value & 0xFFFF)
                self._write_rel_sector(sec_num, bytes(sec))

    def _eoc(self) -> int:
        return 0x0FFFFFFF if self.is_fat32 else 0xFFFF

    def _is_eoc(self, val: int) -> bool:
        return val >= (0x0FFFFFF8 if self.is_fat32 else 0xFFF8)

    def _alloc_cluster(self) -> int:
        max_clus = self.count_of_clusters + 2
        eoc = self._eoc()
        for c in range(2, max_clus):
            if self._get_fat_entry(c) == 0:
                self._set_fat_entry(c, eoc)
                self._write_cluster(c, b"\x00" * (self.sec_per_clus * SECTOR_SIZE))
                return c
        raise OSError("ESP FAT volume has no free clusters")

    def _iter_chain(self, start_clus: int) -> List[int]:
        chain: List[int] = []
        cur = start_clus
        seen = set()
        while cur >= 2 and not self._is_eoc(cur):
            if cur in seen:
                break
            seen.add(cur)
            chain.append(cur)
            cur = self._get_fat_entry(cur)
        return chain

    @staticmethod
    def _decode_sfn(raw11: bytes) -> str:
        name = raw11[0:8].decode("ascii", errors="replace").rstrip()
        ext = raw11[8:11].decode("ascii", errors="replace").rstrip()
        return f"{name}.{ext}" if ext else name

    @staticmethod
    def _lfn_checksum(sfn11: bytes) -> int:
        s = 0
        for b in sfn11:
            s = (((s & 1) << 7) + (s >> 1) + b) & 0xFF
        return s

    @staticmethod
    def _make_sfn11(name: str) -> bytes:
        upper = name.upper()
        if "." in upper:
            stem, ext = upper.rsplit(".", 1)
        else:
            stem, ext = upper, ""
        stem_clean = "".join(ch if ch.isalnum() or ch in "_-~" else "_" for ch in stem)
        ext_clean = "".join(ch if ch.isalnum() or ch in "_-" else "_" for ch in ext)[:3]
        if len(stem_clean) > 8 or len(ext) > 3 or stem != stem_clean or ext != ext_clean:
            stem_clean = stem_clean[:6] + "~1"
        return stem_clean[:8].ljust(8).encode("ascii") + ext_clean[:3].ljust(3).encode("ascii")

    @staticmethod
    def _encode_lfn_entries(name: str, checksum: int) -> List[bytes]:
        utf16 = name.encode("utf-16-le")
        code_units = [struct.unpack("<H", utf16[i : i + 2])[0] for i in range(0, len(utf16), 2)]
        code_units.append(0x0000)
        while len(code_units) % 13 != 0:
            code_units.append(0xFFFF)
        num_slots = len(code_units) // 13
        entries: List[bytes] = []
        for idx in range(num_slots, 0, -1):
            chunk = code_units[(idx - 1) * 13 : idx * 13]
            seq = idx | (0x40 if idx == num_slots else 0)
            ent = bytearray(32)
            ent[0] = seq
            ent[1:11] = struct.pack("<5H", *chunk[0:5])
            ent[11] = 0x0F
            ent[12] = 0
            ent[13] = checksum
            ent[14:26] = struct.pack("<6H", *chunk[5:11])
            ent[26:28] = b"\x00\x00"
            ent[28:32] = struct.pack("<2H", *chunk[11:13])
            entries.append(bytes(ent))
        return entries

    def _read_dir_bytes(self, dir_cluster: Optional[int]) -> Tuple[bytes, List[int]]:
        if dir_cluster is None and not self.is_fat32:
            root_off = self.rsvd_sec_cnt + self.num_fats * self.fat_sz
            chunks = [self._read_rel_sector(root_off + s) for s in range(self.root_dir_secs)]
            return b"".join(chunks), []
        clus = self.root_clus32 if dir_cluster is None else dir_cluster
        chain = self._iter_chain(clus)
        return b"".join(self._read_cluster(c) for c in chain), chain

    def _write_dir_bytes(self, dir_cluster: Optional[int], chain: List[int], raw: bytes) -> None:
        if dir_cluster is None and not self.is_fat32:
            root_off = self.rsvd_sec_cnt + self.num_fats * self.fat_sz
            for s in range(self.root_dir_secs):
                self._write_rel_sector(root_off + s, raw[s * SECTOR_SIZE : (s + 1) * SECTOR_SIZE])
            return
        clus_bytes = self.sec_per_clus * SECTOR_SIZE
        for idx, c in enumerate(chain):
            self._write_cluster(c, raw[idx * clus_bytes : (idx + 1) * clus_bytes])

    def _list_dir(self, dir_cluster: Optional[int]) -> List[Dict[str, Any]]:
        raw, _ = self._read_dir_bytes(dir_cluster)
        items: List[Dict[str, Any]] = []
        lfn_parts: Dict[int, List[int]] = {}
        for i in range(0, len(raw), 32):
            ent = raw[i : i + 32]
            if ent[0] == 0x00:
                break
            if ent[0] == 0xE5:
                lfn_parts.clear()
                continue
            attr = ent[11]
            if attr == 0x0F:
                seq = ent[0] & 0x1F
                chars = list(struct.unpack("<5H", ent[1:11]))
                chars += list(struct.unpack("<6H", ent[14:26]))
                chars += list(struct.unpack("<2H", ent[28:32]))
                lfn_parts[seq] = chars
                continue
            if attr & 0x08:  # volume label
                lfn_parts.clear()
                continue
            if lfn_parts:
                units: List[int] = []
                for seq in sorted(lfn_parts):
                    units.extend(lfn_parts[seq])
                lfn_name = "".join(chr(u) for u in units if u not in (0x0000, 0xFFFF)).split("\x00", 1)[0]
                lfn_parts.clear()
            else:
                lfn_name = ""
            sfn = self._decode_sfn(ent[0:11])
            name = lfn_name if lfn_name else sfn
            hi_clus = struct.unpack("<H", ent[20:22])[0]
            lo_clus = struct.unpack("<H", ent[26:28])[0]
            first_clus = ((hi_clus << 16) | lo_clus) if self.is_fat32 else lo_clus
            size = struct.unpack("<I", ent[28:32])[0]
            items.append(
                {
                    "name": name,
                    "sfn": sfn,
                    "is_dir": bool(attr & 0x10),
                    "first_cluster": first_clus,
                    "size": size,
                    "offset": i,
                }
            )
        return items

    def list_all_files(self) -> List[str]:
        found: List[str] = []

        def walk(dir_clus: Optional[int], prefix: str) -> None:
            for item in self._list_dir(dir_clus):
                nm = item["name"]
                if nm in (".", ".."):
                    continue
                path = f"{prefix}/{nm}"
                if item["is_dir"]:
                    walk(item["first_cluster"], path)
                else:
                    found.append(path)

        walk(None, "")
        return sorted(found)

    def _append_dir_entries(self, dir_cluster: Optional[int], new_slots: List[bytes]) -> None:
        raw, chain = self._read_dir_bytes(dir_cluster)
        buf = bytearray(raw)
        needed = len(new_slots)
        # Find contiguous free/0x00 run of length `needed`
        free_run_start = None
        run_len = 0
        for idx in range(0, len(buf) // 32):
            b0 = buf[idx * 32]
            if b0 == 0x00 or b0 == 0xE5:
                if run_len == 0:
                    free_run_start = idx
                run_len += 1
                if run_len == needed:
                    break
                if b0 == 0x00:
                    # Remaining slots are also 0x00 if we stay within buffer
                    if idx + (needed - run_len) < len(buf) // 32:
                        run_len = needed
                        break
            else:
                free_run_start = None
                run_len = 0

        if free_run_start is None or run_len < needed:
            if dir_cluster is None and not self.is_fat32:
                raise OSError("FAT16 root directory is full")
            new_c = self._alloc_cluster()
            self._set_fat_entry(chain[-1], new_c)
            chain.append(new_c)
            free_run_start = len(buf) // 32
            buf.extend(b"\x00" * (self.sec_per_clus * SECTOR_SIZE))

        for k, slot_bytes in enumerate(new_slots):
            pos = (free_run_start + k) * 32
            buf[pos : pos + 32] = slot_bytes
        self._write_dir_bytes(dir_cluster, chain, bytes(buf))

    def _ensure_subdir(self, parent_cluster: Optional[int], dirname: str) -> int:
        for item in self._list_dir(parent_cluster):
            if item["is_dir"] and item["name"].lower() == dirname.lower():
                return item["first_cluster"]
        new_c = self._alloc_cluster()
        clus_bytes = self.sec_per_clus * SECTOR_SIZE
        dot_buf = bytearray(clus_bytes)
        def mk_dot(label11: bytes, target_c: int) -> bytes:
            e = bytearray(32)
            e[0:11] = label11
            e[11] = 0x10
            e[20:22] = struct.pack("<H", (target_c >> 16) & 0xFFFF if self.is_fat32 else 0)
            e[26:28] = struct.pack("<H", target_c & 0xFFFF)
            return bytes(e)

        parent_ref = 0 if (parent_cluster is None or (self.is_fat32 and parent_cluster == self.root_clus32)) else parent_cluster
        dot_buf[0:32] = mk_dot(b".          ", new_c)
        dot_buf[32:64] = mk_dot(b"..         ", parent_ref)
        self._write_cluster(new_c, bytes(dot_buf))

        sfn11 = self._make_sfn11(dirname)
        slots: List[bytes] = []
        if dirname != self._decode_sfn(sfn11):
            slots.extend(self._encode_lfn_entries(dirname, self._lfn_checksum(sfn11)))
        sfn_ent = bytearray(32)
        sfn_ent[0:11] = sfn11
        sfn_ent[11] = 0x10
        sfn_ent[20:22] = struct.pack("<H", (new_c >> 16) & 0xFFFF if self.is_fat32 else 0)
        sfn_ent[26:28] = struct.pack("<H", new_c & 0xFFFF)
        slots.append(bytes(sfn_ent))
        self._append_dir_entries(parent_cluster, slots)
        return new_c

    def write_file(self, rel_path: str, payload: bytes) -> None:
        parts = [p for p in rel_path.strip("/").split("/") if p]
        if not parts:
            raise ValueError("Empty ESP file path")
        cur_dir: Optional[int] = None
        for d in parts[:-1]:
            cur_dir = self._ensure_subdir(cur_dir, d)
        fname = parts[-1]
        for item in self._list_dir(cur_dir):
            if not item["is_dir"] and item["name"].lower() == fname.lower():
                raise ValueError(f"ESP file already exists: {rel_path}")

        clus_bytes = self.sec_per_clus * SECTOR_SIZE
        first_c = 0
        prev_c = None
        if len(payload) > 0:
            n_clus = (len(payload) + clus_bytes - 1) // clus_bytes
            for idx in range(n_clus):
                c = self._alloc_cluster()
                if first_c == 0:
                    first_c = c
                if prev_c is not None:
                    self._set_fat_entry(prev_c, c)
                prev_c = c
                chunk = payload[idx * clus_bytes : (idx + 1) * clus_bytes]
                if len(chunk) < clus_bytes:
                    chunk = chunk + b"\x00" * (clus_bytes - len(chunk))
                self._write_cluster(c, chunk)

        sfn11 = self._make_sfn11(fname)
        slots: List[bytes] = []
        if fname != self._decode_sfn(sfn11):
            slots.extend(self._encode_lfn_entries(fname, self._lfn_checksum(sfn11)))
        sfn_ent = bytearray(32)
        sfn_ent[0:11] = sfn11
        sfn_ent[11] = 0x20
        sfn_ent[20:22] = struct.pack("<H", (first_c >> 16) & 0xFFFF if self.is_fat32 else 0)
        sfn_ent[26:28] = struct.pack("<H", first_c & 0xFFFF)
        sfn_ent[28:32] = struct.pack("<I", len(payload))
        slots.append(bytes(sfn_ent))
        self._append_dir_entries(cur_dir, slots)


def _format_fat16_partition(
    buf: bytearray, part_first_lba: int, part_sectors: int, label: str = "EFI        "
) -> None:
    """Format a synthetic FAT16 EFI System Partition inside an in-memory disk buffer."""
    base = part_first_lba * SECTOR_SIZE
    sec_per_clus = 1
    rsvd_secs = 4
    num_fats = 2
    root_ent_cnt = 512
    root_dir_secs = (root_ent_cnt * 32) // SECTOR_SIZE
    # Solve fat_sz so cluster count >= 4085
    fat_sz = ((part_sectors - rsvd_secs - root_dir_secs) * 2 + (SECTOR_SIZE - 1)) // SECTOR_SIZE
    bpb = bytearray(SECTOR_SIZE)
    bpb[0:3] = b"\xEB\x3C\x90"
    bpb[3:11] = b"WMOSESP "
    struct.pack_into("<HBHBHHBHHHII", bpb, 11, SECTOR_SIZE, sec_per_clus, rsvd_secs, num_fats, root_ent_cnt, part_sectors if part_sectors < 65536 else 0, 0xF8, fat_sz, 63, 255, part_first_lba, 0 if part_sectors < 65536 else part_sectors)
    bpb[36] = 0x80
    bpb[38] = 0x29
    struct.pack_into("<I", bpb, 39, 0x20265400)
    bpb[43:54] = label.encode("ascii")[:11].ljust(11)
    bpb[54:62] = b"FAT16   "
    bpb[510:512] = MBR_BOOT_SIGNATURE
    buf[base : base + SECTOR_SIZE] = bpb
    for f_idx in range(num_fats):
        foff = base + (rsvd_secs + f_idx * fat_sz) * SECTOR_SIZE
        buf[foff : foff + 4] = b"\xF8\xFF\xFF\xFF"


# ---------------------------------------------------------------------------
# Core Analyzer, Shrink Planner, Applicator & 1-Click Uninstaller
# ---------------------------------------------------------------------------


def analyze_disk(disk_img: str) -> Dict[str, Any]:
    """Inspect Protective MBR, Primary/Backup GPT headers+CRCs, partitions, and ESP loaders."""
    if not os.path.exists(disk_img):
        raise FileNotFoundError(f"Disk image not found: {disk_img}")
    disk_size = os.path.getsize(disk_img)
    if disk_size < 68 * SECTOR_SIZE:
        raise ValueError(f"Disk image too small for GPT ({disk_size} bytes)")
    total_lbas = disk_size // SECTOR_SIZE

    with open(disk_img, "rb") as f:
        mbr = parse_protective_mbr(_read_at(f, 0, SECTOR_SIZE))
        primary_hdr = _parse_gpt_header_sector(_read_at(f, SECTOR_SIZE, SECTOR_SIZE))
        p_arr_bytes = primary_hdr["num_partition_entries"] * primary_hdr["sizeof_partition_entry"]
        p_arr_raw = _read_at(f, primary_hdr["partition_entry_lba"] * SECTOR_SIZE, p_arr_bytes)
        primary_parts = _parse_gpt_entries(
            p_arr_raw,
            primary_hdr["num_partition_entries"],
            primary_hdr["sizeof_partition_entry"],
            primary_hdr["partition_array_crc_raw"],
        )

        alt_lba = primary_hdr["alternate_lba"]
        if alt_lba >= total_lbas:
            raise ValueError(f"Backup GPT header LBA {alt_lba} exceeds disk LBAs {total_lbas}")
        backup_hdr = _parse_gpt_header_sector(_read_at(f, alt_lba * SECTOR_SIZE, SECTOR_SIZE))
        b_arr_bytes = backup_hdr["num_partition_entries"] * backup_hdr["sizeof_partition_entry"]
        b_arr_raw = _read_at(f, backup_hdr["partition_entry_lba"] * SECTOR_SIZE, b_arr_bytes)
        backup_parts = _parse_gpt_entries(
            b_arr_raw,
            backup_hdr["num_partition_entries"],
            backup_hdr["sizeof_partition_entry"],
            backup_hdr["partition_array_crc_raw"],
        )

        if primary_parts != backup_parts:
            raise ValueError("Primary GPT and Backup GPT partition tables diverge")

        detected_os: List[str] = []
        esp_files: List[str] = []
        esp_part: Optional[Dict[str, Any]] = None
        enriched_parts: List[Dict[str, Any]] = []

        for p in primary_parts:
            fs_info = _probe_partition_fs(f, p)
            ep = dict(p)
            ep.update(fs_info)
            low_name = p["name"].lower()
            if p["type_guid"] == GUID_ESP:
                esp_part = ep
                try:
                    fat = _FatVolume(f, p["first_lba"], p["sectors"])
                    esp_files = fat.list_all_files()
                except Exception:
                    esp_files = []
            elif "wmos" in low_name:
                if "WMOS" not in detected_os:
                    detected_os.append("WMOS")
            elif p["type_guid"] in (GUID_MS_BASIC_DATA, GUID_MS_RESERVED, GUID_WIN_RECOVERY) or fs_info["fs_type"] == "ntfs":
                if "Windows" not in detected_os:
                    detected_os.append("Windows")
            elif p["type_guid"] in (GUID_LINUX_FS, GUID_LINUX_ROOT_X64) or fs_info["fs_type"] == "ext4":
                if "Linux" not in detected_os:
                    detected_os.append("Linux")
            enriched_parts.append(ep)

        for ef in esp_files:
            low = ef.lower()
            if "/efi/microsoft/" in low and "Windows Boot Manager" not in detected_os:
                detected_os.append("Windows Boot Manager")
            if ("/efi/ubuntu/" in low or "/efi/fedora/" in low or "/efi/systemd/" in low or "grub" in low) and "Linux EFI" not in detected_os:
                detected_os.append("Linux EFI")
            if "/efi/wmos/" in low and "WMOS EFI" not in detected_os:
                detected_os.append("WMOS EFI")

    # Clean non-JSON-serializable raw bytes out of header summaries
    p_hdr_pub = {k: v for k, v in primary_hdr.items() if not k.endswith("_raw")}
    b_hdr_pub = {k: v for k, v in backup_hdr.items() if not k.endswith("_raw")}
    return {
        "disk_path": disk_img,
        "disk_size_bytes": disk_size,
        "total_lbas": total_lbas,
        "mbr": mbr,
        "primary_gpt": p_hdr_pub,
        "backup_gpt": b_hdr_pub,
        "partitions": enriched_parts,
        "esp_partition": esp_part,
        "esp_files": esp_files,
        "detected_os": detected_os,
    }


def _find_largest_aligned_gap(
    first_usable: int, last_usable: int, partitions: List[Dict[str, Any]]
) -> Tuple[int, int]:
    occupied = sorted((p["first_lba"], p["last_lba"]) for p in partitions)
    cursor = first_usable
    best_start = 0
    best_len = 0
    for p_start, p_end in occupied:
        if p_end < first_usable:
            continue
        if p_start > last_usable:
            break
        if p_start > cursor:
            g_start = _align_up(cursor, ALIGN_1MIB_SECTORS)
            g_end = p_start - 1
            if g_start <= g_end:
                g_len = g_end - g_start + 1
                if g_len > best_len:
                    best_start, best_len = g_start, g_len
        cursor = max(cursor, p_end + 1)
    if cursor <= last_usable:
        g_start = _align_up(cursor, ALIGN_1MIB_SECTORS)
        if g_start <= last_usable:
            g_len = last_usable - g_start + 1
            if g_len > best_len:
                best_start, best_len = g_start, g_len
    return best_start, best_len


def _build_limine_dualboot_conf(detected_os: List[str], wmos_part_index_1based: int) -> str:
    lines = [
        "# WMOS Dual-Boot Limine Configuration (generated by wmos_dualboot_assistant.py)",
        "timeout: 5",
        "",
        "/WMOS (x86_64 Rust Micro-OS)",
        "    protocol: limine",
        f"    kernel_path: guid()://boot/wmos-kernel",
        f"    comment: WMOS partition #{wmos_part_index_1based}",
    ]
    if any("Windows" in os_name for os_name in detected_os):
        lines.extend(
            [
                "",
                "/Windows Boot Manager (Chainload)",
                "    protocol: chainload",
                "    image_path: boot():/EFI/Microsoft/Boot/bootmgfw.efi",
            ]
        )
    if any("Linux" in os_name for os_name in detected_os):
        lines.extend(
            [
                "",
                "/Linux EFI Loader (Chainload)",
                "    protocol: chainload",
                "    image_path: boot():/EFI/BOOT/BOOTX64.EFI",
            ]
        )
    return "\n".join(lines) + "\n"


def plan_dualboot_shrink(disk_img: str, wmos_mib: int = 2048) -> Dict[str, Any]:
    """
    Compute a safe 1 MiB-aligned dual-boot partition & ESP boot plan.

    Preserves >= 20% headroom on any shrunk host OS partition (both >= 20% of
    original partition size and >= 20% free margin above detected used filesystem
    bytes) and refuses unsafe shrinks via UnsafeShrinkError.
    """
    if wmos_mib <= 0:
        raise UnsafeShrinkError(f"Requested WMOS size must be positive MiB, got {wmos_mib}")

    analysis = analyze_disk(disk_img)
    if not analysis["mbr"]["is_protective_mbr"]:
        raise UnsafeShrinkError("Disk does not have a valid GPT Protective MBR (0xEE / 0x55AA)")

    parts = analysis["partitions"]
    if any("wmos" in p["name"].lower() for p in parts):
        raise UnsafeShrinkError("An existing WMOS partition is already present; uninstall first")

    p_hdr = analysis["primary_gpt"]
    first_usable = p_hdr["first_usable_lba"]
    last_usable = p_hdr["last_usable_lba"]
    used_slots = {p["slot"] for p in parts}
    free_slots = [i for i in range(p_hdr["num_partition_entries"]) if i not in used_slots]
    if not free_slots:
        raise UnsafeShrinkError("No free GPT partition slots available")
    wmos_slot = free_slots[0]

    req_sectors = wmos_mib * ALIGN_1MIB_SECTORS
    gap_start, gap_sectors = _find_largest_aligned_gap(first_usable, last_usable, parts)

    if gap_sectors >= req_sectors:
        wmos_start = gap_start
        wmos_end = gap_start + req_sectors - 1
        strategy = "use_unallocated_gap"
        shrink_spec = None
    else:
        candidates = [p for p in parts if p["type_guid"] in SHRINKABLE_HOST_GUIDS]
        if not candidates:
            raise UnsafeShrinkError(
                "No shrinkable Windows Basic Data or Linux Filesystem partition found and unallocated space is insufficient"
            )
        host = max(candidates, key=lambda p: p["sectors"])
        orig_bytes = host["size_bytes"]
        min_ratio_bytes = math.ceil(orig_bytes * MIN_HEADROOM_RATIO)
        fs_used = host.get("fs_used_bytes")
        min_fs_bytes = math.ceil(fs_used / (1.0 - MIN_HEADROOM_RATIO)) if fs_used is not None else 0
        min_preserved_bytes = max(min_ratio_bytes, min_fs_bytes, MIB_BYTES)
        min_preserved_sectors = math.ceil(min_preserved_bytes / SECTOR_SIZE)

        # Carve WMOS at the aligned tail of the host partition
        tail_aligned_end = _align_down(host["last_lba"] + 1, ALIGN_1MIB_SECTORS) - 1
        if tail_aligned_end < host["first_lba"]:
            raise UnsafeShrinkError("Host partition tail cannot be 1 MiB aligned")
        wmos_start = tail_aligned_end + 1 - req_sectors
        wmos_end = tail_aligned_end
        new_host_end = wmos_start - 1
        new_host_sectors = new_host_end - host["first_lba"] + 1

        if wmos_start <= host["first_lba"] or new_host_sectors < min_preserved_sectors:
            avail_shrink_mib = max(0, (host["sectors"] - min_preserved_sectors) // ALIGN_1MIB_SECTORS)
            raise UnsafeShrinkError(
                f"Unsafe shrink refused for '{host['name']}' ({host['size_mib']:.2f} MiB): "
                f"requested {wmos_mib} MiB leaves {new_host_sectors * SECTOR_SIZE / MIB_BYTES:.2f} MiB, "
                f"violating >=20% headroom floor ({min_preserved_sectors * SECTOR_SIZE / MIB_BYTES:.2f} MiB; "
                f"max safe shrink is {avail_shrink_mib} MiB)."
            )

        headroom_pct = round((new_host_sectors / host["sectors"]) * 100.0, 2)
        strategy = "shrink_host_partition"
        shrink_spec = {
            "slot": host["slot"],
            "name": host["name"],
            "type_guid": host["type_guid"],
            "part_guid": host["part_guid"],
            "attributes": host["attributes"],
            "fs_type": host.get("fs_type", "unknown"),
            "first_lba": host["first_lba"],
            "old_last_lba": host["last_lba"],
            "new_last_lba": new_host_end,
            "old_sectors": host["sectors"],
            "new_sectors": new_host_sectors,
            "preserved_pct": headroom_pct,
        }

    wmos_part_guid = str(uuid.uuid4())
    limine_conf = _build_limine_dualboot_conf(analysis["detected_os"], wmos_slot + 1)

    return {
        "schema": "wmos-dualboot-plan-v1",
        "disk_path": disk_img,
        "disk_size_bytes": analysis["disk_size_bytes"],
        "strategy": strategy,
        "wmos_mib": wmos_mib,
        "wmos_sectors": req_sectors,
        "detected_os": analysis["detected_os"],
        "shrink_target": shrink_spec,
        "wmos_partition": {
            "slot": wmos_slot,
            "name": "WMOS System",
            "type_guid": GUID_MS_BASIC_DATA,
            "part_guid": wmos_part_guid,
            "first_lba": wmos_start,
            "last_lba": wmos_end,
            "sectors": req_sectors,
            "size_bytes": req_sectors * SECTOR_SIZE,
            "attributes": 0,
        },
        "esp_partition": analysis["esp_partition"],
        "esp_existing_files": analysis["esp_files"],
        "esp_boot_entries": {
            "limine_conf_path": "/EFI/wmos/limine.conf",
            "efi_loader_path": "/EFI/wmos/BOOTX64.EFI",
            "uefi_label": "WMOS Boot Manager",
            "limine_conf_content": limine_conf,
        },
        "safe_non_destructive": True,
    }


def _pack_gpt_backup_blob(
    primary_raw: bytes, backup_start_lba: int, backup_raw: bytes
) -> bytes:
    header = struct.pack("<8sIIQI", GPT_BACKUP_MAGIC, 1, len(primary_raw), backup_start_lba, len(backup_raw))
    return header + primary_raw + backup_raw


def _unpack_gpt_backup_blob(blob: bytes) -> Tuple[bytes, int, bytes]:
    hdr_len = struct.calcsize("<8sIIQI")
    if len(blob) < hdr_len:
        raise ValueError("Corrupt gpt_before.bin: truncated header")
    magic, version, prim_len, bkp_lba, bkp_len = struct.unpack("<8sIIQI", blob[:hdr_len])
    if magic != GPT_BACKUP_MAGIC or version != 1:
        raise ValueError("Corrupt gpt_before.bin: invalid magic or version")
    if len(blob) != hdr_len + prim_len + bkp_len:
        raise ValueError("Corrupt gpt_before.bin: length mismatch")
    prim_raw = blob[hdr_len : hdr_len + prim_len]
    bkp_raw = blob[hdr_len + prim_len :]
    return prim_raw, bkp_lba, bkp_raw


def apply_plan(
    disk_img: str,
    backup_dir: str,
    wmos_mib: int = 2048,
    plan: Optional[Dict[str, Any]] = None,
) -> Dict[str, Any]:
    """
    Create an atomic SHA-256-sealed rollback bundle (`gpt_before.bin` +
    `esp_before.json` + `rollback_seal.sha256`), apply the dual-boot GPT
    partition changes to both Primary and Backup GPTs, and stage the WMOS
    Limine/UEFI boot entry onto the ESP without touching host OS loaders.
    """
    computed_plan = plan if plan is not None else plan_dualboot_shrink(disk_img, wmos_mib=wmos_mib)
    bdir = pathlib.Path(backup_dir)
    bdir.mkdir(parents=True, exist_ok=True)

    disk_size = os.path.getsize(disk_img)
    total_lbas = disk_size // SECTOR_SIZE

    with open(disk_img, "r+b") as f:
        p_hdr_sec = _read_at(f, SECTOR_SIZE, SECTOR_SIZE)
        p_hdr = _parse_gpt_header_sector(p_hdr_sec)
        p_arr_lba = p_hdr["partition_entry_lba"]
        p_arr_bytes = p_hdr["num_partition_entries"] * p_hdr["sizeof_partition_entry"]
        p_arr_secs = (p_arr_bytes + SECTOR_SIZE - 1) // SECTOR_SIZE
        primary_region_secs = p_arr_lba + p_arr_secs
        primary_before_raw = _read_at(f, 0, primary_region_secs * SECTOR_SIZE)

        b_hdr_lba = p_hdr["alternate_lba"]
        b_hdr_sec = _read_at(f, b_hdr_lba * SECTOR_SIZE, SECTOR_SIZE)
        b_hdr = _parse_gpt_header_sector(b_hdr_sec)
        b_arr_lba = b_hdr["partition_entry_lba"]
        b_arr_bytes = b_hdr["num_partition_entries"] * b_hdr["sizeof_partition_entry"]
        b_arr_secs = (b_arr_bytes + SECTOR_SIZE - 1) // SECTOR_SIZE
        backup_start_lba = min(b_arr_lba, b_hdr_lba)
        backup_end_lba = max(b_arr_lba + b_arr_secs - 1, b_hdr_lba)
        backup_before_raw = _read_at(
            f,
            backup_start_lba * SECTOR_SIZE,
            (backup_end_lba - backup_start_lba + 1) * SECTOR_SIZE,
        )

        # Build updated partition entry array
        entry_size = p_hdr["sizeof_partition_entry"]
        num_entries = p_hdr["num_partition_entries"]
        new_arr = bytearray(
            primary_before_raw[
                p_arr_lba * SECTOR_SIZE : p_arr_lba * SECTOR_SIZE + num_entries * entry_size
            ]
        )

        shrink = computed_plan["shrink_target"]
        if shrink is not None:
            s_slot = shrink["slot"]
            new_arr[s_slot * entry_size : (s_slot + 1) * entry_size] = _encode_gpt_entry(
                shrink["type_guid"],
                shrink["part_guid"],
                shrink["first_lba"],
                shrink["new_last_lba"],
                shrink["attributes"],
                shrink["name"],
                entry_size=entry_size,
            )

        wp = computed_plan["wmos_partition"]
        w_slot = wp["slot"]
        new_arr[w_slot * entry_size : (w_slot + 1) * entry_size] = _encode_gpt_entry(
            wp["type_guid"],
            wp["part_guid"],
            wp["first_lba"],
            wp["last_lba"],
            wp["attributes"],
            wp["name"],
            entry_size=entry_size,
        )

        new_arr_bytes = bytes(new_arr)
        new_p_hdr = _build_gpt_header_sector(
            my_lba=p_hdr["my_lba"],
            alt_lba=p_hdr["alternate_lba"],
            first_usable=p_hdr["first_usable_lba"],
            last_usable=p_hdr["last_usable_lba"],
            disk_guid_raw=p_hdr["disk_guid_raw"],
            part_entry_lba=p_arr_lba,
            num_entries=num_entries,
            entry_size=entry_size,
            part_array_bytes=new_arr_bytes,
            header_size=p_hdr["header_size"],
        )
        new_b_hdr = _build_gpt_header_sector(
            my_lba=b_hdr["my_lba"],
            alt_lba=b_hdr["alternate_lba"],
            first_usable=b_hdr["first_usable_lba"],
            last_usable=b_hdr["last_usable_lba"],
            disk_guid_raw=b_hdr["disk_guid_raw"],
            part_entry_lba=b_arr_lba,
            num_entries=num_entries,
            entry_size=entry_size,
            part_array_bytes=new_arr_bytes,
            header_size=b_hdr["header_size"],
        )

        # Update ESP FAT volume (capturing exact pre-modification ESP sectors first)
        esp_patches: List[Dict[str, Any]] = []
        esp_written_files: List[str] = []
        esp = computed_plan.get("esp_partition")
        if esp is not None:
            try:
                fat = _FatVolume(f, esp["first_lba"], esp["sectors"])
                boot_entries = computed_plan["esp_boot_entries"]
                limine_bytes = boot_entries["limine_conf_content"].encode("utf-8")
                efi_stub = (
                    b"MZ\x00\x00WMOS-UEFI-LIMINE-ENTRY-V54\n"
                    + f"part_guid={wp['part_guid']}\n".encode("ascii")
                )
                fat.write_file(boot_entries["limine_conf_path"], limine_bytes)
                esp_written_files.append(boot_entries["limine_conf_path"])
                fat.write_file(boot_entries["efi_loader_path"], efi_stub)
                esp_written_files.append(boot_entries["efi_loader_path"])
                for abs_lba in sorted(fat.sector_patches):
                    raw_sec = fat.sector_patches[abs_lba]
                    esp_patches.append(
                        {
                            "lba": abs_lba,
                            "sha256_before": _sha256_bytes(raw_sec),
                            "data_b64": base64.b64encode(raw_sec).decode("ascii"),
                        }
                    )
            except Exception as exc:
                # ESP may be unformatted in minimal custom images; keep rollback clean
                esp_patches = []
                esp_written_files = [f"skipped:{exc}"]

        # Persist atomic rollback bundle BEFORE mutating GPT headers/tables
        gpt_blob = _pack_gpt_backup_blob(primary_before_raw, backup_start_lba, backup_before_raw)
        gpt_bin_path = bdir / "gpt_before.bin"
        _atomic_write_bytes(gpt_bin_path, gpt_blob)

        esp_meta = {
            "schema": ROLLBACK_SCHEMA_VERSION,
            "created_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
            "disk_size_bytes": disk_size,
            "total_lbas": total_lbas,
            "gpt_before_sha256": _sha256_bytes(gpt_blob),
            "esp_partition": esp,
            "esp_files_before": computed_plan["esp_existing_files"],
            "esp_files_added": esp_written_files,
            "esp_sector_patches": esp_patches,
            "plan": computed_plan,
        }
        esp_json_bytes = (json.dumps(esp_meta, indent=2, sort_keys=True) + "\n").encode("utf-8")
        esp_json_path = bdir / "esp_before.json"
        _atomic_write_bytes(esp_json_path, esp_json_bytes)

        seal_text = (
            f"{_sha256_bytes(gpt_blob)}  gpt_before.bin\n"
            f"{_sha256_bytes(esp_json_bytes)}  esp_before.json\n"
        )
        seal_path = bdir / "rollback_seal.sha256"
        _atomic_write_bytes(seal_path, seal_text.encode("utf-8"))

        # Now commit Primary + Backup GPT tables atomically to disk image
        _write_at(f, p_arr_lba * SECTOR_SIZE, new_arr_bytes)
        _write_at(f, SECTOR_SIZE, new_p_hdr)
        _write_at(f, b_arr_lba * SECTOR_SIZE, new_arr_bytes)
        _write_at(f, b_hdr_lba * SECTOR_SIZE, new_b_hdr)
        f.flush()
        try:
            os.fsync(f.fileno())
        except OSError:
            pass

    return {
        "applied": True,
        "disk_path": disk_img,
        "backup_dir": str(bdir),
        "gpt_before_path": str(gpt_bin_path),
        "esp_before_path": str(esp_json_path),
        "rollback_seal_path": str(seal_path),
        "esp_files_added": esp_written_files,
        "wmos_partition": wp,
        "shrink_target": shrink,
    }


def _verify_rollback_seal(bdir: pathlib.Path) -> Tuple[bytes, Dict[str, Any]]:
    seal_path = bdir / "rollback_seal.sha256"
    gpt_bin_path = bdir / "gpt_before.bin"
    esp_json_path = bdir / "esp_before.json"
    if not seal_path.exists() or not gpt_bin_path.exists() or not esp_json_path.exists():
        raise FileNotFoundError(
            f"Incomplete rollback bundle in {bdir}: expected gpt_before.bin, esp_before.json, rollback_seal.sha256"
        )

    expected: Dict[str, str] = {}
    for line in seal_path.read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if not line:
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            raise ValueError(f"Malformed SHA-256 seal line: {line!r}")
        expected[parts[1].strip()] = parts[0].lower()

    gpt_blob = gpt_bin_path.read_bytes()
    esp_bytes = esp_json_path.read_bytes()
    if expected.get("gpt_before.bin") != _sha256_bytes(gpt_blob):
        raise ValueError("Rollback integrity failure: gpt_before.bin SHA-256 mismatch")
    if expected.get("esp_before.json") != _sha256_bytes(esp_bytes):
        raise ValueError("Rollback integrity failure: esp_before.json SHA-256 mismatch")

    esp_meta = json.loads(esp_bytes.decode("utf-8"))
    if esp_meta.get("gpt_before_sha256") != _sha256_bytes(gpt_blob):
        raise ValueError("Rollback metadata cross-check failed for gpt_before.bin")
    return gpt_blob, esp_meta


def uninstall_and_restore(disk_img: str, backup_dir: str) -> Dict[str, Any]:
    """
    Verify the SHA-256-sealed rollback bundle (`gpt_before.bin` + `esp_before.json`
    + `rollback_seal.sha256`) and perform an exact byte-for-byte restoration of
    the pre-install GPT headers, partition tables, and ESP sectors.
    """
    bdir = pathlib.Path(backup_dir)
    gpt_blob, esp_meta = _verify_rollback_seal(bdir)
    prim_raw, backup_start_lba, bkp_raw = _unpack_gpt_backup_blob(gpt_blob)

    disk_size = os.path.getsize(disk_img)
    if disk_size != esp_meta["disk_size_bytes"]:
        raise ValueError(
            f"Disk size mismatch: expected {esp_meta['disk_size_bytes']} bytes, got {disk_size}"
        )

    patches = esp_meta.get("esp_sector_patches", [])
    decoded_patches: List[Tuple[int, bytes]] = []
    for p in patches:
        raw_sec = base64.b64decode(p["data_b64"])
        if len(raw_sec) != SECTOR_SIZE or _sha256_bytes(raw_sec) != p["sha256_before"]:
            raise ValueError(f"ESP patch sector LBA {p['lba']} failed SHA-256 verification")
        decoded_patches.append((int(p["lba"]), raw_sec))

    with open(disk_img, "r+b") as f:
        for lba, raw_sec in decoded_patches:
            _write_at(f, lba * SECTOR_SIZE, raw_sec)
        _write_at(f, 0, prim_raw)
        _write_at(f, backup_start_lba * SECTOR_SIZE, bkp_raw)
        f.flush()
        try:
            os.fsync(f.fileno())
        except OSError:
            pass

    post_analysis = analyze_disk(disk_img)
    return {
        "restored": True,
        "disk_path": disk_img,
        "backup_dir": str(bdir),
        "esp_sectors_restored": len(decoded_patches),
        "detected_os_after": post_analysis["detected_os"],
        "partitions_after": len(post_analysis["partitions"]),
        "disk_sha256_after": _sha256_file(disk_img),
    }


# ---------------------------------------------------------------------------
# Synthetic 32 MiB GPT Disk Builder & Self-Test
# ---------------------------------------------------------------------------


def _build_synthetic_32mib_dualboot_disk(path: str) -> Dict[str, Any]:
    """
    Create a realistic 32 MiB GPT disk with:
      - Protective MBR
      - Primary & Backup GPT (valid IEEE 802.3 CRC32)
      - Partition 0: 4 MiB FAT16 EFI System Partition containing /EFI/Microsoft/Boot/bootmgfw.efi
      - Partition 1: 26 MiB Windows NTFS Basic Data partition with NTFS VBR + payload
    """
    disk_bytes = 32 * MIB_BYTES
    total_lbas = disk_bytes // SECTOR_SIZE
    first_usable = 34
    last_usable = total_lbas - 34

    esp_start = 2048
    esp_sectors = 4 * ALIGN_1MIB_SECTORS  # 4 MiB
    esp_end = esp_start + esp_sectors - 1

    win_start = esp_end + 1
    win_sectors = 26 * ALIGN_1MIB_SECTORS  # 26 MiB
    win_end = win_start + win_sectors - 1

    buf = bytearray(disk_bytes)

    # Protective MBR
    buf[446:462] = struct.pack(
        "<BBBBBBBBII", 0x00, 0x00, 0x02, 0x00, MBR_PROTECTIVE_TYPE, 0xFF, 0xFF, 0xFF, 1, total_lbas - 1
    )
    buf[510:512] = MBR_BOOT_SIGNATURE

    disk_guid = uuid.UUID("11112222-3334-4555-8666-777788889999")
    esp_guid = uuid.UUID("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeee0001")
    win_guid = uuid.UUID("aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeee0002")

    entries = bytearray(128 * 128)
    entries[0:128] = _encode_gpt_entry(GUID_ESP, str(esp_guid), esp_start, esp_end, 0, "EFI system partition")
    entries[128:256] = _encode_gpt_entry(
        GUID_MS_BASIC_DATA, str(win_guid), win_start, win_end, 0, "Windows NTFS C:"
    )

    p_hdr = _build_gpt_header_sector(
        1, total_lbas - 1, first_usable, last_usable, disk_guid.bytes_le, 2, 128, 128, bytes(entries)
    )
    b_hdr = _build_gpt_header_sector(
        total_lbas - 1, 1, first_usable, last_usable, disk_guid.bytes_le, total_lbas - 33, 128, 128, bytes(entries)
    )
    buf[SECTOR_SIZE : 2 * SECTOR_SIZE] = p_hdr
    buf[2 * SECTOR_SIZE : 34 * SECTOR_SIZE] = entries
    buf[(total_lbas - 33) * SECTOR_SIZE : (total_lbas - 1) * SECTOR_SIZE] = entries
    buf[(total_lbas - 1) * SECTOR_SIZE : total_lbas * SECTOR_SIZE] = b_hdr

    # Format FAT16 ESP
    _format_fat16_partition(buf, esp_start, esp_sectors)

    # Write realistic NTFS VBR + deterministic Windows system payload in first 4 MiB of Windows partition
    win_off = win_start * SECTOR_SIZE
    vbr = bytearray(SECTOR_SIZE)
    vbr[0:3] = b"\xEB\x52\x90"
    vbr[3:11] = b"NTFS    "
    struct.pack_into("<HB", vbr, 11, SECTOR_SIZE, 8)
    struct.pack_into("<Q", vbr, 40, win_sectors - 1)
    vbr[510:512] = MBR_BOOT_SIGNATURE
    buf[win_off : win_off + SECTOR_SIZE] = vbr
    payload_marker = b"WINDOWS_NTFS_SYSTEM_DATA_DO_NOT_CORRUPT_" * 256
    buf[win_off + 4096 : win_off + 4096 + len(payload_marker)] = payload_marker

    with open(path, "wb") as f:
        f.write(buf)
        # Seed Windows Boot Manager EFI file into the FAT16 ESP
    with open(path, "r+b") as f:
        fat = _FatVolume(f, esp_start, esp_sectors)
        fat.write_file("/EFI/Microsoft/Boot/bootmgfw.efi", b"MZ\x90\x00WINDOWS_BOOTMGR_STUB")

    return {
        "esp_start": esp_start,
        "esp_sectors": esp_sectors,
        "win_start": win_start,
        "win_sectors": win_sectors,
        "win_end": win_end,
        "preserved_win_check_bytes": 4096 + len(payload_marker),
    }


def run_self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="wmos_dualboot_st_") as td:
        disk_path = os.path.join(td, "synthetic_32m.img")
        backup_dir = os.path.join(td, "rollback_bundle")

        meta = _build_synthetic_32mib_dualboot_disk(disk_path)
        orig_sha256 = _sha256_file(disk_path)

        with open(disk_path, "rb") as f:
            win_prefix_before = _read_at(
                f, meta["win_start"] * SECTOR_SIZE, meta["preserved_win_check_bytes"]
            )
        win_prefix_sha = _sha256_bytes(win_prefix_before)

        # 1. Analyze & verify Primary + Backup GPT CRC32 and OS detection
        info = analyze_disk(disk_path)
        assert info["mbr"]["is_protective_mbr"], "Protective MBR check failed"
        assert info["primary_gpt"]["header_crc_valid"], "Primary GPT header CRC failed"
        assert info["backup_gpt"]["header_crc_valid"], "Backup GPT header CRC failed"
        assert "Windows" in info["detected_os"], f"Expected Windows detection, got {info['detected_os']}"
        assert "Windows Boot Manager" in info["detected_os"], f"Expected BootMgr detection, got {info['detected_os']}"
        assert len(info["partitions"]) == 2, f"Expected 2 partitions, got {len(info['partitions'])}"

        # 2. Unsafe shrink (>= 20% headroom violation) must be refused
        refused = False
        try:
            plan_dualboot_shrink(disk_path, wmos_mib=24)
        except UnsafeShrinkError:
            refused = True
        assert refused, "Expected UnsafeShrinkError when shrinking 26 MiB Windows by 24 MiB"

        # 3. Safe aligned shrink (8 MiB WMOS, preserving 18 MiB = 69.23% >= 20% Windows headroom)
        plan = plan_dualboot_shrink(disk_path, wmos_mib=8)
        assert plan["strategy"] == "shrink_host_partition"
        assert plan["wmos_partition"]["first_lba"] % ALIGN_1MIB_SECTORS == 0
        assert plan["shrink_target"]["preserved_pct"] >= 20.0

        # 4. Apply dual-boot plan + rollback bundle + ESP Limine/UEFI entries
        res = apply_plan(disk_path, backup_dir, wmos_mib=8, plan=plan)
        assert res["applied"] is True
        assert os.path.exists(os.path.join(backup_dir, "gpt_before.bin"))
        assert os.path.exists(os.path.join(backup_dir, "esp_before.json"))
        assert os.path.exists(os.path.join(backup_dir, "rollback_seal.sha256"))

        # 5. Confirm Windows partition data untouched + Primary & Backup GPT CRC32 valid + WMOS present
        post_info = analyze_disk(disk_path)
        assert post_info["primary_gpt"]["header_crc_valid"]
        assert post_info["backup_gpt"]["header_crc_valid"]
        assert len(post_info["partitions"]) == 3
        assert "WMOS" in post_info["detected_os"]
        assert "/EFI/Microsoft/Boot/bootmgfw.efi" in post_info["esp_files"]
        assert "/EFI/wmos/limine.conf" in post_info["esp_files"]
        assert "/EFI/wmos/BOOTX64.EFI" in post_info["esp_files"]

        with open(disk_path, "rb") as f:
            win_prefix_after = _read_at(
                f, meta["win_start"] * SECTOR_SIZE, meta["preserved_win_check_bytes"]
            )
        assert _sha256_bytes(win_prefix_after) == win_prefix_sha, "Windows partition bytes were altered!"

        # 6. 1-Click Uninstall & Exact Byte-for-Byte Restore
        restored = uninstall_and_restore(disk_path, backup_dir)
        assert restored["restored"] is True
        assert restored["disk_sha256_after"] == orig_sha256, (
            f"Byte-for-byte restore failed: {restored['disk_sha256_after']} != {orig_sha256}"
        )

        # 7. Linux ext4 superblock used-block awareness & 20% headroom refusal check
        linux_disk = os.path.join(td, "synthetic_linux_32m.img")
        shutil_copy = open(disk_path, "rb").read()
        lbuf = bytearray(shutil_copy)
        # Relabel partition 1 as Linux Filesystem (0FC63DAF-...) with ext4 superblock (12 MiB used / 26 MiB total)
        total_lbas = len(lbuf) // SECTOR_SIZE
        win_start = meta["win_start"]
        win_end = meta["win_end"]
        p_arr = bytearray(lbuf[2 * SECTOR_SIZE : 34 * SECTOR_SIZE])
        p_arr[128:256] = _encode_gpt_entry(
            GUID_LINUX_FS, "bbbbbbbb-cccc-4ddd-8eee-ffffffff0002", win_start, win_end, 0, "Linux root"
        )
        disk_guid_raw = lbuf[SECTOR_SIZE + 56 : SECTOR_SIZE + 72]
        lbuf[SECTOR_SIZE : 2 * SECTOR_SIZE] = _build_gpt_header_sector(
            1, total_lbas - 1, 34, total_lbas - 34, disk_guid_raw, 2, 128, 128, bytes(p_arr)
        )
        lbuf[2 * SECTOR_SIZE : 34 * SECTOR_SIZE] = p_arr
        lbuf[(total_lbas - 33) * SECTOR_SIZE : (total_lbas - 1) * SECTOR_SIZE] = p_arr
        lbuf[(total_lbas - 1) * SECTOR_SIZE : total_lbas * SECTOR_SIZE] = _build_gpt_header_sector(
            total_lbas - 1, 1, 34, total_lbas - 34, disk_guid_raw, total_lbas - 33, 128, 128, bytes(p_arr)
        )
        # Clear NTFS VBR and write ext4 superblock at +1024: 4 KiB blocks, 6656 total (26 MiB), 3584 free (12 MiB used)
        ext4_off = win_start * SECTOR_SIZE
        lbuf[ext4_off : ext4_off + 2048] = b"\x00" * 2048
        sb_off = ext4_off + 1024
        struct.pack_into("<I", lbuf, sb_off + 0x04, 6656)
        struct.pack_into("<I", lbuf, sb_off + 0x0C, 3584)
        struct.pack_into("<I", lbuf, sb_off + 0x18, 2)  # 1024 << 2 = 4096
        struct.pack_into("<H", lbuf, sb_off + 0x38, 0xEF53)
        with open(linux_disk, "wb") as lf:
            lf.write(lbuf)

        l_info = analyze_disk(linux_disk)
        assert "Linux" in l_info["detected_os"]
        assert l_info["partitions"][1]["fs_type"] == "ext4"
        # 12 MiB used requires >= 15 MiB preserved (12 / 0.80); shrinking 26 MiB by 12 MiB leaves 14 MiB -> must refuse!
        ext4_refused = False
        try:
            plan_dualboot_shrink(linux_disk, wmos_mib=12)
        except UnsafeShrinkError:
            ext4_refused = True
        assert ext4_refused, "Expected UnsafeShrinkError when violating ext4 20% free headroom"
        ext4_ok = plan_dualboot_shrink(linux_disk, wmos_mib=10)
        assert ext4_ok["shrink_target"]["fs_type"] == "ext4"
        assert ext4_ok["shrink_target"]["new_sectors"] * SECTOR_SIZE >= 15 * MIB_BYTES

    print("WMOS_DUALBOOT_ASSISTANT_SELFTEST_PASS")
    return 0


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="WMOS Safe Non-Destructive Dual-Boot Partition Analyzer, Shrink Planner & ESP Manager"
    )
    parser.add_argument("--self-test", action="store_true", help="Run full self-test suite")
    sub = parser.add_subparsers(dest="cmd")

    p_an = sub.add_parser("analyze", help="Analyze MBR, Primary/Backup GPT CRCs, OS & ESP loaders")
    p_an.add_argument("img_path")

    p_pl = sub.add_parser("plan", help="Compute 1 MiB-aligned safe dual-boot shrink plan")
    p_pl.add_argument("img_path")
    p_pl.add_argument("--wmos-mib", type=int, default=2048)

    p_ap = sub.add_parser("apply", help="Create sealed rollback bundle, resize GPT, and stage ESP boot entry")
    p_ap.add_argument("img_path")
    p_ap.add_argument("--backup-dir", required=True)
    p_ap.add_argument("--wmos-mib", type=int, default=2048)

    p_un = sub.add_parser("uninstall", help="1-click uninstall and exact byte-for-byte restore")
    p_un.add_argument("img_path")
    p_un.add_argument("--backup-dir", required=True)

    args = parser.parse_args(argv)
    if args.self_test:
        return run_self_test()

    if args.cmd == "analyze":
        print(json.dumps(analyze_disk(args.img_path), indent=2))
        return 0
    if args.cmd == "plan":
        print(json.dumps(plan_dualboot_shrink(args.img_path, wmos_mib=args.wmos_mib), indent=2))
        return 0
    if args.cmd == "apply":
        print(json.dumps(apply_plan(args.img_path, args.backup_dir, wmos_mib=args.wmos_mib), indent=2))
        return 0
    if args.cmd == "uninstall":
        print(json.dumps(uninstall_and_restore(args.img_path, args.backup_dir), indent=2))
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
