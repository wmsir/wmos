#!/usr/bin/env python3
"""
WMOS Cross-Platform One-Click Graphical USB Flasher & Safe Dual-Boot Assistant.

100% Python 3 standard library (`tkinter` is imported lazily ONLY inside `launch_gui()`
so headless Linux CI environments run cleanly without X11 or Tk installed).

Capabilities:
  1. Safe Pre-Install Partition Table & Bootloader Backup/Restore Engine:
       - `backup_disk_metadata(disk_img_path, backup_dir) -> dict`
         Captures the first 1 MiB (MBR + primary GPT header + GPT partition entries +
         pre-partition bootloader gap) AND the last 32 KiB (backup GPT table & header),
         computes SHA-256 digests, and saves a timestamped `wmos_gpt_backup.json` + `.bin`
         bundle for 1-click undo.
       - `restore_disk_metadata(disk_img_path, backup_dir) -> bool`
         Verifies SHA-256 integrity of every saved `.bin` artifact BEFORE writing a single
         byte back to disk, then restores exact primary + backup metadata and performs
         read-back SHA-256 verification.
  2. SHA-256 Image Verifier & Safe 1 MiB Chunk Block Flasher:
       - `parse_sha256sums(sums_path) -> dict`
       - `verify_image_sha256(img_path, expected_hex) -> bool`
       - `flash_image_to_target(src_img, dst_path, dry_run=False, progress_cb=None) -> dict`
         Streams 1 MiB aligned chunks with progress callbacks and performs full read-back
         SHA-256 verification against the source image digest.
  3. Cross-Platform Apple-Inspired Dark-Mode GUI Wizard (`--gui`):
       Step 1: Select WMOS Image (`wmos.img` / `wmos.iso`)
       Step 2: Verify SHA-256 (`SHA256SUMS.txt` or manual hex digest)
       Step 3: Inspect & Backup Existing Disk GPT/MBR
       Step 4: Flash / Dual-Boot Write with live progress bar & One-Click Restore button
  4. Headless CLI:
       python3 tools/wmos_installer_gui.py verify <img_path> <SHA256SUMS.txt>
       python3 tools/wmos_installer_gui.py backup <disk> <dir>
       python3 tools/wmos_installer_gui.py restore <disk> <dir>
       python3 tools/wmos_installer_gui.py flash <src> <dst> [--dry-run]
       python3 tools/wmos_installer_gui.py inspect <disk>
       python3 tools/wmos_installer_gui.py list-disks
       python3 tools/wmos_installer_gui.py --gui
       python3 tools/wmos_installer_gui.py --self-test
"""

from __future__ import annotations

import argparse
import ctypes
import datetime
import hashlib
import hmac
import json
import os
import pathlib
import platform
import plistlib
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
import uuid
import zlib
from typing import Any, Callable, Dict, List, Optional, Tuple


WMOS_INSTALLER_VERSION = "47.0.0"
BACKUP_SCHEMA_VERSION = "wmos-gpt-backup-v1"
BACKUP_MANIFEST_NAME = "wmos_gpt_backup.json"

SECTOR_SIZE = 512
PRIMARY_METADATA_BYTES = 1024 * 1024  # 1 MiB: MBR + Primary GPT + Bootloader Gap
BACKUP_METADATA_BYTES = 32 * 1024     # 32 KiB: Backup GPT Entries + Backup GPT Header
FLASH_CHUNK_BYTES = 1024 * 1024       # 1 MiB aligned streaming chunks

GPT_SIGNATURE = b"EFI PART"
GPT_REVISION_1_0 = 0x00010000
GPT_HEADER_SIZE = 92
GPT_ENTRY_COUNT = 128
GPT_ENTRY_SIZE = 128
MBR_BOOT_SIGNATURE = b"\x55\xaa"

_HEX64_RE = re.compile(r"^[0-9a-fA-F]{64}$")
_GNU_SUM_RE = re.compile(r"^([0-9a-fA-F]{64})\s+[* ]?(.+)$")
_BSD_SUM_RE = re.compile(r"^SHA256\s*\((.+)\)\s*=\s*([0-9a-fA-F]{64})$")

KNOWN_PARTITION_TYPES: Dict[str, str] = {
    "c12a7328-f81f-11d2-ba4b-00a0c93ec93b": "EFI System Partition (ESP)",
    "e3c9e316-0b5c-4db8-817d-f92df00215ae": "Microsoft Reserved (MSR)",
    "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7": "Microsoft Basic Data",
    "de94bba4-06d1-4d40-a16a-bfd50179d6ac": "Windows Recovery Environment",
    "0fc63daf-8483-4772-8e79-3d69d8477de4": "Linux Filesystem",
    "0657fd6d-a4ab-43c4-84e5-0933c84b4f4f": "Linux Swap",
    "48465300-0000-11aa-aa11-00306543ecac": "Apple HFS+",
    "7c3457ef-0000-11aa-aa11-00306543ecac": "Apple APFS",
    "21686148-6449-6e6f-744e-656564454649": "BIOS Boot Partition",
}


# ---------------------------------------------------------------------------
# Low-level Cross-Platform Disk / File Helpers
# ---------------------------------------------------------------------------

def _is_raw_device_path(path: str) -> bool:
    """Return True when `path` refers to a raw block/character disk device."""
    norm = path.strip()
    if norm.startswith("\\\\.\\") or norm.startswith("//./"):
        return True
    try:
        st = os.stat(norm)
    except OSError:
        return False
    return stat.S_ISBLK(st.st_mode) or stat.S_ISCHR(st.st_mode)


def _win_get_physical_drive_size(path: str) -> Optional[int]:
    """Query exact byte length of a Windows raw disk via IOCTL_DISK_GET_LENGTH_INFO."""
    if os.name != "nt":
        return None
    GENERIC_READ = 0x80000000
    FILE_SHARE_READ = 0x00000001
    FILE_SHARE_WRITE = 0x00000002
    OPEN_EXISTING = 3
    IOCTL_DISK_GET_LENGTH_INFO = 0x0007405C
    INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value

    kernel32 = ctypes.windll.kernel32
    kernel32.CreateFileW.restype = ctypes.c_void_p
    handle = kernel32.CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ | FILE_SHARE_WRITE,
        None,
        OPEN_EXISTING,
        0,
        None,
    )
    if handle is None or handle == INVALID_HANDLE_VALUE:
        return None
    try:
        out_buf = ctypes.c_int64(0)
        bytes_ret = ctypes.c_uint32(0)
        ok = kernel32.DeviceIoControl(
            ctypes.c_void_p(handle),
            IOCTL_DISK_GET_LENGTH_INFO,
            None,
            0,
            ctypes.byref(out_buf),
            ctypes.sizeof(out_buf),
            ctypes.byref(bytes_ret),
            None,
        )
        if ok and out_buf.value > 0:
            return int(out_buf.value)
        return None
    finally:
        kernel32.CloseHandle(ctypes.c_void_p(handle))


def _posix_ioctl_disk_size(fd: int) -> Optional[int]:
    """Query block device byte size on Linux or macOS via fcntl.ioctl."""
    if os.name == "nt":
        return None
    try:
        import fcntl
    except ImportError:
        return None

    sys_name = platform.system().lower()
    if sys_name == "linux":
        BLKGETSIZE64 = 0x80081272
        buf = bytearray(8)
        try:
            fcntl.ioctl(fd, BLKGETSIZE64, buf)
            val = struct.unpack("<Q", buf)[0]
            return int(val) if val > 0 else None
        except OSError:
            return None
    if sys_name == "darwin":
        DKIOCGETBLOCKSIZE = 0x40046418
        DKIOCGETBLOCKCOUNT = 0x40086419
        bsize = bytearray(4)
        bcount = bytearray(8)
        try:
            fcntl.ioctl(fd, DKIOCGETBLOCKSIZE, bsize)
            fcntl.ioctl(fd, DKIOCGETBLOCKCOUNT, bcount)
            val = struct.unpack("<I", bsize)[0] * struct.unpack("<Q", bcount)[0]
            return int(val) if val > 0 else None
        except OSError:
            return None
    return None


def get_disk_or_file_size(path: str) -> int:
    """Return exact size in bytes of a regular disk image file or raw block device."""
    if not _is_raw_device_path(path):
        if not os.path.exists(path):
            raise FileNotFoundError(f"Disk or image path does not exist: {path}")
        return int(os.path.getsize(path))

    if os.name == "nt":
        win_sz = _win_get_physical_drive_size(path)
        if win_sz is not None:
            return win_sz

    with open(path, "rb", buffering=0) as f:
        try:
            end_pos = f.seek(0, os.SEEK_END)
            if end_pos > 0:
                return int(end_pos)
        except OSError:
            pass
        ioctl_sz = _posix_ioctl_disk_size(f.fileno())
        if ioctl_sz is not None:
            return ioctl_sz

    raise OSError(f"Unable to determine byte size of target disk: {path}")


def _fsync_stream(stream: Any) -> None:
    """Flush Python buffers and request OS-level persistence to backing media."""
    stream.flush()
    try:
        os.fsync(stream.fileno())
    except OSError:
        pass


def _read_exact(stream: Any, length: int) -> bytes:
    """Read exactly `length` bytes from `stream`, raising EOFError if truncated."""
    chunks: List[bytes] = []
    remaining = length
    while remaining > 0:
        piece = stream.read(remaining)
        if not piece:
            raise EOFError(
                f"Unexpected EOF while reading disk data "
                f"(expected {length} bytes, got {length - remaining})."
            )
        chunks.append(piece)
        remaining -= len(piece)
    return b"".join(chunks)


def _atomic_write_bytes(target_path: pathlib.Path, payload: bytes) -> None:
    """Write bytes atomically using a same-directory temp file + fsync + replace."""
    target_path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(
        prefix=f".{target_path.name}.",
        suffix=".tmp",
        dir=str(target_path.parent),
    )
    tmp_path = pathlib.Path(tmp_name)
    try:
        with os.fdopen(fd, "wb") as f:
            f.write(payload)
            _fsync_stream(f)
        os.replace(str(tmp_path), str(target_path))
    except Exception:
        try:
            tmp_path.unlink(missing_ok=True)
        except OSError:
            pass
        raise


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest().lower()


def compute_file_sha256(
    path: str,
    limit_bytes: Optional[int] = None,
    chunk_size: int = FLASH_CHUNK_BYTES,
    progress_cb: Optional[Callable[[int, int], None]] = None,
) -> Tuple[str, int]:
    """Stream-hash a file or raw disk prefix using SHA-256 in chunked reads."""
    total = limit_bytes if limit_bytes is not None else get_disk_or_file_size(path)
    hasher = hashlib.sha256()
    read_total = 0
    is_raw = _is_raw_device_path(path)
    open_kwargs: Dict[str, Any] = {"buffering": 0} if is_raw else {}

    with open(path, "rb", **open_kwargs) as f:
        while True:
            if limit_bytes is not None:
                remaining = limit_bytes - read_total
                if remaining <= 0:
                    break
                to_read = min(chunk_size, remaining)
            else:
                to_read = chunk_size
            chunk = f.read(to_read)
            if not chunk:
                break
            hasher.update(chunk)
            read_total += len(chunk)
            if progress_cb is not None:
                progress_cb(read_total, total)

    if limit_bytes is not None and read_total != limit_bytes:
        raise EOFError(
            f"Truncated read while hashing {path}: expected {limit_bytes} bytes, read {read_total}."
        )
    return hasher.hexdigest().lower(), read_total


def format_bytes(size: int) -> str:
    """Format byte counts in concise human-readable binary units."""
    val = float(size)
    for unit in ("B", "KiB", "MiB", "GiB", "TiB"):
        if val < 1024.0 or unit == "TiB":
            if unit == "B":
                return f"{int(val)} B"
            return f"{val:.2f} {unit}"
        val /= 1024.0
    return f"{size} B"


# ---------------------------------------------------------------------------
# GPT / MBR Structural Inspector & Synthetic GPT Builder
# ---------------------------------------------------------------------------

def _parse_mbr_sector(sector0: bytes) -> Dict[str, Any]:
    """Inspect LBA 0 MBR boot signature and 4 legacy/protective partition entries."""
    if len(sector0) < SECTOR_SIZE:
        return {"valid": False, "is_protective_mbr": False, "entries": []}

    sig_valid = sector0[510:512] == MBR_BOOT_SIGNATURE
    entries: List[Dict[str, Any]] = []
    protective = False

    for idx in range(4):
        off = 446 + idx * 16
        status, _, _, _, ptype, _, _, _, lba_start, lba_count = struct.unpack(
            "<BBBBBBBBII", sector0[off : off + 16]
        )
        if ptype == 0 and lba_count == 0:
            continue
        if ptype == 0xEE:
            protective = True
        entries.append(
            {
                "slot": idx + 1,
                "bootable": status == 0x80,
                "type_hex": f"0x{ptype:02X}",
                "lba_start": lba_start,
                "lba_count": lba_count,
            }
        )

    return {
        "valid": sig_valid,
        "boot_signature": sector0[510:512].hex().upper(),
        "is_protective_mbr": sig_valid and protective,
        "entries": entries,
    }


def _parse_gpt_header(
    header_sector: bytes,
    partition_array: Optional[bytes] = None,
) -> Dict[str, Any]:
    """Parse and CRC32-verify a 92-byte UEFI GPT header (and optional entry array)."""
    if len(header_sector) < GPT_HEADER_SIZE:
        return {"valid": False, "signature": "", "header_crc_valid": False}

    (
        sig,
        revision,
        hdr_size,
        hdr_crc,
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
    ) = struct.unpack("<8sIIIIQQQQ16sQIII", header_sector[:GPT_HEADER_SIZE])

    sig_ok = sig == GPT_SIGNATURE
    size_ok = GPT_HEADER_SIZE <= hdr_size <= SECTOR_SIZE
    header_crc_ok = False
    if sig_ok and size_ok:
        crc_buf = bytearray(header_sector[:hdr_size])
        crc_buf[16:20] = b"\x00\x00\x00\x00"
        calc_crc = zlib.crc32(crc_buf) & 0xFFFFFFFF
        header_crc_ok = calc_crc == hdr_crc and reserved == 0

    disk_guid = str(uuid.UUID(bytes_le=disk_guid_raw))
    result: Dict[str, Any] = {
        "valid": sig_ok and size_ok,
        "signature": sig.decode("ascii", errors="replace"),
        "revision": f"0x{revision:08X}",
        "header_size": hdr_size,
        "header_crc_valid": header_crc_ok,
        "my_lba": my_lba,
        "alternate_lba": alt_lba,
        "first_usable_lba": first_usable,
        "last_usable_lba": last_usable,
        "disk_guid": disk_guid,
        "partition_entry_lba": part_entry_lba,
        "num_partition_entries": num_entries,
        "partition_entry_size": entry_size,
        "partition_array_crc_valid": None,
        "partitions": [],
    }

    if (
        sig_ok
        and size_ok
        and partition_array is not None
        and entry_size >= GPT_ENTRY_SIZE
        and num_entries > 0
    ):
        array_len = num_entries * entry_size
        if len(partition_array) >= array_len:
            raw_array = partition_array[:array_len]
            calc_arr_crc = zlib.crc32(raw_array) & 0xFFFFFFFF
            result["partition_array_crc_valid"] = calc_arr_crc == part_array_crc
            partitions: List[Dict[str, Any]] = []
            for idx in range(num_entries):
                entry = raw_array[idx * entry_size : (idx + 1) * entry_size]
                type_raw = entry[0:16]
                if type_raw == b"\x00" * 16:
                    continue
                part_raw = entry[16:32]
                p_first, p_last, p_attrs = struct.unpack("<QQQ", entry[32:56])
                raw_name = entry[56:128]
                name = raw_name.decode("utf-16-le", errors="replace").split("\x00", 1)[0]
                type_guid = str(uuid.UUID(bytes_le=type_raw))
                partitions.append(
                    {
                        "index": idx + 1,
                        "name": name,
                        "type_guid": type_guid,
                        "type_label": KNOWN_PARTITION_TYPES.get(type_guid.lower(), "Custom / Other"),
                        "part_guid": str(uuid.UUID(bytes_le=part_raw)),
                        "first_lba": p_first,
                        "last_lba": p_last,
                        "size_bytes": (p_last - p_first + 1) * SECTOR_SIZE if p_last >= p_first else 0,
                        "attributes": f"0x{p_attrs:016X}",
                    }
                )
            result["partitions"] = partitions

    return result


def inspect_disk_gpt_mbr(disk_img_path: str) -> Dict[str, Any]:
    """Inspect MBR, Primary GPT, and Backup GPT structures on a disk or image file."""
    disk_size = get_disk_or_file_size(disk_img_path)
    if disk_size < SECTOR_SIZE * 4:
        raise ValueError(
            f"Disk/image too small ({disk_size} bytes) to hold MBR + GPT structures."
        )

    is_raw = _is_raw_device_path(disk_img_path)
    open_kwargs: Dict[str, Any] = {"buffering": 0} if is_raw else {}
    primary_read_len = min(disk_size, 64 * 1024)
    backup_read_len = min(disk_size, BACKUP_METADATA_BYTES)

    with open(disk_img_path, "rb", **open_kwargs) as f:
        f.seek(0)
        head = _read_exact(f, primary_read_len)
        f.seek(disk_size - backup_read_len)
        tail = _read_exact(f, backup_read_len)

    mbr = _parse_mbr_sector(head[:SECTOR_SIZE])
    primary_entries = head[2 * SECTOR_SIZE :] if len(head) >= 34 * SECTOR_SIZE else None
    primary_gpt = _parse_gpt_header(head[SECTOR_SIZE : 2 * SECTOR_SIZE], primary_entries)

    backup_hdr_sector = tail[-SECTOR_SIZE:]
    backup_entries = (
        tail[-(33 * SECTOR_SIZE) : -SECTOR_SIZE]
        if len(tail) >= 33 * SECTOR_SIZE
        else None
    )
    backup_gpt = _parse_gpt_header(backup_hdr_sector, backup_entries)

    return {
        "path": disk_img_path,
        "disk_size_bytes": disk_size,
        "sector_size_bytes": SECTOR_SIZE,
        "total_lbas": disk_size // SECTOR_SIZE,
        "mbr": mbr,
        "primary_gpt": primary_gpt,
        "backup_gpt": backup_gpt,
    }


def _build_gpt_header_bytes(
    my_lba: int,
    alt_lba: int,
    first_usable: int,
    last_usable: int,
    disk_guid: uuid.UUID,
    part_entry_lba: int,
    part_array_bytes: bytes,
    num_entries: int = GPT_ENTRY_COUNT,
    entry_size: int = GPT_ENTRY_SIZE,
) -> bytes:
    """Construct a spec-compliant 512-byte GPT header sector with valid CRC32 fields."""
    part_crc = zlib.crc32(part_array_bytes) & 0xFFFFFFFF
    hdr_no_crc = struct.pack(
        "<8sIIIIQQQQ16sQIII",
        GPT_SIGNATURE,
        GPT_REVISION_1_0,
        GPT_HEADER_SIZE,
        0,
        0,
        my_lba,
        alt_lba,
        first_usable,
        last_usable,
        disk_guid.bytes_le,
        part_entry_lba,
        num_entries,
        entry_size,
        part_crc,
    )
    hdr_crc = zlib.crc32(hdr_no_crc) & 0xFFFFFFFF
    hdr = struct.pack(
        "<8sIIIIQQQQ16sQIII",
        GPT_SIGNATURE,
        GPT_REVISION_1_0,
        GPT_HEADER_SIZE,
        hdr_crc,
        0,
        my_lba,
        alt_lba,
        first_usable,
        last_usable,
        disk_guid.bytes_le,
        part_entry_lba,
        num_entries,
        entry_size,
        part_crc,
    )
    return hdr + b"\x00" * (SECTOR_SIZE - len(hdr))


def _encode_gpt_partition_entry(
    type_guid: uuid.UUID,
    part_guid: uuid.UUID,
    first_lba: int,
    last_lba: int,
    name: str,
    attributes: int = 0,
) -> bytes:
    """Encode one 128-byte UEFI GPT partition table entry."""
    name_utf16 = name.encode("utf-16-le")[:72]
    name_padded = name_utf16 + b"\x00" * (72 - len(name_utf16))
    return (
        type_guid.bytes_le
        + part_guid.bytes_le
        + struct.pack("<QQQ", first_lba, last_lba, attributes)
        + name_padded
    )


def create_synthetic_gpt_disk(path: str, size_bytes: int = 4 * 1024 * 1024) -> Dict[str, Any]:
    """Create a UEFI-spec-valid synthetic GPT+MBR raw disk image (default 4 MiB)."""
    min_size = PRIMARY_METADATA_BYTES + BACKUP_METADATA_BYTES + SECTOR_SIZE * 64
    if size_bytes < min_size or size_bytes % SECTOR_SIZE != 0:
        raise ValueError(
            f"Synthetic disk size must be a multiple of 512 and >= {min_size} bytes."
        )

    total_lbas = size_bytes // SECTOR_SIZE
    last_lba = total_lbas - 1
    first_usable = 34
    last_usable = total_lbas - 34

    image = bytearray(size_bytes)

    # Fill payload area with deterministic non-zero pattern for strict byte integrity checks
    pattern = b"WMOS-DUALBOOT-SYNTHETIC-SECTOR-DATA-0123456789ABCDEF" * 10
    pattern = pattern[:SECTOR_SIZE]
    for lba in range(2048, min(total_lbas - 64, 2112)):
        off = lba * SECTOR_SIZE
        image[off : off + SECTOR_SIZE] = pattern

    # LBA 0: Protective MBR (partition type 0xEE + 0x55AA boot signature)
    mbr = bytearray(SECTOR_SIZE)
    mbr[0:16] = b"WMOS-PMBR-V47\x00\x00\x00"
    pmbr_sectors = min(total_lbas - 1, 0xFFFFFFFF)
    mbr[446:462] = struct.pack(
        "<BBBBBBBBII",
        0x00,  # inactive
        0x00,
        0x02,
        0x00,  # starting CHS
        0xEE,  # GPT Protective partition type
        0xFF,
        0xFF,
        0xFF,  # ending CHS
        1,     # starting LBA
        pmbr_sectors,
    )
    mbr[510:512] = MBR_BOOT_SIGNATURE
    image[0:SECTOR_SIZE] = mbr

    # Partition Entries (128 * 128 = 16 KiB = 32 sectors)
    disk_guid = uuid.UUID("776d6f73-4750-5431-8000-000000000001")
    esp_type = uuid.UUID("c12a7328-f81f-11d2-ba4b-00a0c93ec93b")
    win_type = uuid.UUID("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7")

    entries = bytearray(GPT_ENTRY_COUNT * GPT_ENTRY_SIZE)
    entries[0:128] = _encode_gpt_partition_entry(
        type_guid=esp_type,
        part_guid=uuid.UUID("776d6f73-4553-5031-8000-000000000002"),
        first_lba=2048,
        last_lba=4095,
        name="EFI System Partition",
    )
    entries[128:256] = _encode_gpt_partition_entry(
        type_guid=win_type,
        part_guid=uuid.UUID("776d6f73-4f53-5032-8000-000000000003"),
        first_lba=4096,
        last_lba=last_usable,
        name="Host OS Partition",
    )

    # LBA 1: Primary GPT Header & LBA 2..33: Primary Partition Entries
    primary_hdr = _build_gpt_header_bytes(
        my_lba=1,
        alt_lba=last_lba,
        first_usable=first_usable,
        last_usable=last_usable,
        disk_guid=disk_guid,
        part_entry_lba=2,
        part_array_bytes=bytes(entries),
    )
    image[SECTOR_SIZE : 2 * SECTOR_SIZE] = primary_hdr
    image[2 * SECTOR_SIZE : 2 * SECTOR_SIZE + len(entries)] = entries

    # Backup Partition Entries (last_lba - 32 .. last_lba - 1) & Backup GPT Header (last_lba)
    backup_entry_lba = last_lba - 32
    backup_hdr = _build_gpt_header_bytes(
        my_lba=last_lba,
        alt_lba=1,
        first_usable=first_usable,
        last_usable=last_usable,
        disk_guid=disk_guid,
        part_entry_lba=backup_entry_lba,
        part_array_bytes=bytes(entries),
    )
    b_entries_off = backup_entry_lba * SECTOR_SIZE
    image[b_entries_off : b_entries_off + len(entries)] = entries
    image[last_lba * SECTOR_SIZE : (last_lba + 1) * SECTOR_SIZE] = backup_hdr

    out_path = pathlib.Path(path)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(image)
        _fsync_stream(f)

    return {
        "path": str(out_path.resolve()),
        "size_bytes": size_bytes,
        "total_lbas": total_lbas,
        "disk_guid": str(disk_guid),
        "sha256": _sha256_bytes(bytes(image)),
    }


# ---------------------------------------------------------------------------
# 1. Safe Pre-Install Partition Table & Bootloader Backup/Restore Engine
# ---------------------------------------------------------------------------

def backup_disk_metadata(disk_img_path: str, backup_dir: str) -> Dict[str, Any]:
    """
    Read the first 1 MiB (MBR + primary GPT header + partition entries + bootloader gap)
    and last 32 KiB (backup GPT table & header) of `disk_img_path`, saving them with
    SHA-256 digests into a timestamped `wmos_gpt_backup.json` + `.bin` bundle in `backup_dir`.
    """
    disk_size = get_disk_or_file_size(disk_img_path)
    min_required = PRIMARY_METADATA_BYTES + BACKUP_METADATA_BYTES
    if disk_size < min_required:
        raise ValueError(
            f"Target disk/image ({disk_size} bytes) is smaller than required "
            f"1 MiB + 32 KiB ({min_required} bytes) non-overlapping metadata regions."
        )

    backup_offset = disk_size - BACKUP_METADATA_BYTES
    is_raw = _is_raw_device_path(disk_img_path)
    open_kwargs: Dict[str, Any] = {"buffering": 0} if is_raw else {}

    with open(disk_img_path, "rb", **open_kwargs) as f:
        f.seek(0)
        primary_bytes = _read_exact(f, PRIMARY_METADATA_BYTES)
        f.seek(backup_offset)
        backup_bytes = _read_exact(f, BACKUP_METADATA_BYTES)

    primary_sha256 = _sha256_bytes(primary_bytes)
    backup_sha256 = _sha256_bytes(backup_bytes)
    combined_sha256 = _sha256_bytes(primary_bytes + backup_bytes)

    mbr_info = _parse_mbr_sector(primary_bytes[:SECTOR_SIZE])
    primary_gpt = _parse_gpt_header(
        primary_bytes[SECTOR_SIZE : 2 * SECTOR_SIZE],
        primary_bytes[2 * SECTOR_SIZE : 34 * SECTOR_SIZE],
    )
    backup_gpt = _parse_gpt_header(
        backup_bytes[-SECTOR_SIZE:],
        backup_bytes[-(33 * SECTOR_SIZE) : -SECTOR_SIZE],
    )

    now_utc = datetime.datetime.now(datetime.timezone.utc)
    timestamp_utc = now_utc.strftime("%Y-%m-%dT%H:%M:%SZ")
    ts_slug = now_utc.strftime("%Y%m%dT%H%M%SZ")

    out_dir = pathlib.Path(backup_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    primary_name = f"wmos_gpt_primary_{ts_slug}.bin"
    backup_name = f"wmos_gpt_backup_{ts_slug}.bin"
    archive_manifest_name = f"wmos_gpt_backup_{ts_slug}.json"
    if (out_dir / primary_name).exists() or (out_dir / backup_name).exists():
        ts_slug = now_utc.strftime("%Y%m%dT%H%M%S_%fZ")
        primary_name = f"wmos_gpt_primary_{ts_slug}.bin"
        backup_name = f"wmos_gpt_backup_{ts_slug}.bin"
        archive_manifest_name = f"wmos_gpt_backup_{ts_slug}.json"

    primary_path = out_dir / primary_name
    backup_path = out_dir / backup_name
    manifest_path = out_dir / BACKUP_MANIFEST_NAME
    archive_manifest_path = out_dir / archive_manifest_name

    _atomic_write_bytes(primary_path, primary_bytes)
    _atomic_write_bytes(backup_path, backup_bytes)

    manifest: Dict[str, Any] = {
        "schema": BACKUP_SCHEMA_VERSION,
        "tool": "wmos_installer_gui.py",
        "version": WMOS_INSTALLER_VERSION,
        "timestamp_utc": timestamp_utc,
        "bundle_id": f"wmos-backup-{ts_slug}",
        "source_disk": (
            os.path.abspath(disk_img_path)
            if not is_raw
            else disk_img_path
        ),
        "disk_size_bytes": disk_size,
        "sector_size_bytes": SECTOR_SIZE,
        "inspection": {
            "mbr_signature_valid": mbr_info["valid"],
            "is_protective_mbr": mbr_info["is_protective_mbr"],
            "primary_gpt_valid": primary_gpt["valid"],
            "primary_gpt_signature": primary_gpt["signature"],
            "primary_gpt_crc_valid": primary_gpt["header_crc_valid"],
            "primary_disk_guid": primary_gpt.get("disk_guid"),
            "backup_gpt_valid": backup_gpt["valid"],
            "backup_gpt_crc_valid": backup_gpt["header_crc_valid"],
            "partition_count": len(primary_gpt.get("partitions", [])),
            "partitions": primary_gpt.get("partitions", []),
        },
        "primary": {
            "file": primary_name,
            "offset": 0,
            "size": PRIMARY_METADATA_BYTES,
            "sha256": primary_sha256,
        },
        "backup": {
            "file": backup_name,
            "offset": backup_offset,
            "size": BACKUP_METADATA_BYTES,
            "sha256": backup_sha256,
        },
        "combined_sha256": combined_sha256,
        "backup_dir": str(out_dir.resolve()),
        "manifest_path": str(manifest_path.resolve()),
        "archive_manifest_path": str(archive_manifest_path.resolve()),
    }

    manifest_bytes = (json.dumps(manifest, indent=2) + "\n").encode("utf-8")
    _atomic_write_bytes(archive_manifest_path, manifest_bytes)
    _atomic_write_bytes(manifest_path, manifest_bytes)
    return manifest


def _resolve_backup_manifest_path(backup_dir: str) -> Optional[pathlib.Path]:
    """Locate `wmos_gpt_backup.json` from a directory, manifest file, or timestamped subfolder."""
    base = pathlib.Path(backup_dir)
    if base.is_file() and base.suffix.lower() == ".json":
        return base
    if not base.is_dir():
        return None
    direct = base / BACKUP_MANIFEST_NAME
    if direct.is_file():
        return direct
    timestamped_manifests = sorted(base.glob("wmos_gpt_backup_*.json"), reverse=True)
    if timestamped_manifests:
        return timestamped_manifests[0]
    nested = sorted(base.glob(f"*/{BACKUP_MANIFEST_NAME}"), reverse=True)
    if nested:
        return nested[0]
    return None


def _safe_resolve_bundle_file(bundle_dir: pathlib.Path, filename: str) -> Optional[pathlib.Path]:
    """Resolve a `.bin` file inside `bundle_dir`, rejecting path traversal."""
    if not isinstance(filename, str) or not filename or os.path.basename(filename) != filename:
        return None
    candidate = (bundle_dir / filename).resolve()
    root = bundle_dir.resolve()
    try:
        candidate.relative_to(root)
    except ValueError:
        return None
    return candidate if candidate.is_file() else None


def restore_disk_metadata_detailed(disk_img_path: str, backup_dir: str) -> Tuple[bool, str]:
    """
    Verify SHA-256 integrity of saved GPT/MBR metadata BEFORE restoring exact
    primary (first 1 MiB) and backup (last 32 KiB) bytes, then read-back verify.
    Returns `(ok, detail_message)`.
    """
    manifest_path = _resolve_backup_manifest_path(backup_dir)
    if manifest_path is None:
        return False, f"Backup manifest ({BACKUP_MANIFEST_NAME}) not found in: {backup_dir}"

    try:
        manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        return False, f"Failed to parse backup manifest {manifest_path}: {exc}"

    if not isinstance(manifest, dict) or manifest.get("schema") != BACKUP_SCHEMA_VERSION:
        return False, f"Unsupported or malformed backup manifest schema in {manifest_path}"

    primary_meta = manifest.get("primary")
    backup_meta = manifest.get("backup")
    expected_disk_size = manifest.get("disk_size_bytes")
    if (
        not isinstance(primary_meta, dict)
        or not isinstance(backup_meta, dict)
        or not isinstance(expected_disk_size, int)
        or expected_disk_size <= 0
    ):
        return False, "Backup manifest is missing required primary/backup metadata fields."

    bundle_dir = manifest_path.parent
    primary_bin = _safe_resolve_bundle_file(bundle_dir, primary_meta.get("file", ""))
    backup_bin = _safe_resolve_bundle_file(bundle_dir, backup_meta.get("file", ""))
    if primary_bin is None or backup_bin is None:
        return False, "Missing or invalid primary/backup .bin artifact inside backup directory."

    try:
        p_offset = int(primary_meta["offset"])
        p_size = int(primary_meta["size"])
        p_expected_sha = str(primary_meta["sha256"]).strip().lower()
        b_offset = int(backup_meta["offset"])
        b_size = int(backup_meta["size"])
        b_expected_sha = str(backup_meta["sha256"]).strip().lower()
    except (KeyError, TypeError, ValueError) as exc:
        return False, f"Malformed offset/size/digest fields in backup manifest: {exc}"

    if not (_HEX64_RE.match(p_expected_sha) and _HEX64_RE.match(b_expected_sha)):
        return False, "Invalid SHA-256 digest format in backup manifest."
    if p_offset != 0 or p_size <= 0 or b_offset < p_size or b_size <= 0:
        return False, "Invalid primary/backup byte offsets or lengths in backup manifest."

    # Step 1: Load and verify ALL saved backup artifacts BEFORE touching target disk.
    try:
        primary_bytes = primary_bin.read_bytes()
        backup_bytes = backup_bin.read_bytes()
    except OSError as exc:
        return False, f"Failed to read backup artifacts: {exc}"

    if len(primary_bytes) != p_size:
        return (
            False,
            f"Primary backup size mismatch: expected {p_size} bytes, got {len(primary_bytes)}.",
        )
    if len(backup_bytes) != b_size:
        return (
            False,
            f"Backup GPT artifact size mismatch: expected {b_size} bytes, got {len(backup_bytes)}.",
        )

    actual_p_sha = _sha256_bytes(primary_bytes)
    if not hmac.compare_digest(actual_p_sha, p_expected_sha):
        return (
            False,
            f"Primary metadata SHA-256 mismatch (expected {p_expected_sha}, got {actual_p_sha}); "
            "aborted before touching target disk.",
        )

    actual_b_sha = _sha256_bytes(backup_bytes)
    if not hmac.compare_digest(actual_b_sha, b_expected_sha):
        return (
            False,
            f"Backup metadata SHA-256 mismatch (expected {b_expected_sha}, got {actual_b_sha}); "
            "aborted before touching target disk.",
        )

    expected_combined = manifest.get("combined_sha256")
    if isinstance(expected_combined, str) and expected_combined:
        actual_combined = _sha256_bytes(primary_bytes + backup_bytes)
        if not hmac.compare_digest(actual_combined, expected_combined.strip().lower()):
            return (
                False,
                "Combined bundle SHA-256 mismatch; aborted before touching target disk.",
            )

    # Step 2: Verify target disk exists and matches geometry required by backup GPT offset.
    try:
        target_size = get_disk_or_file_size(disk_img_path)
    except OSError as exc:
        return False, f"Target disk inaccessible ({disk_img_path}): {exc}"

    if target_size != expected_disk_size:
        return (
            False,
            f"Target disk size mismatch: backup was taken from {expected_disk_size} bytes, "
            f"but target is {target_size} bytes; refused to prevent mismatched backup GPT placement.",
        )
    if b_offset + b_size > target_size:
        return False, "Backup offset exceeds target disk capacity."

    # Step 3: Write exact primary + backup metadata bytes and sync.
    is_raw = _is_raw_device_path(disk_img_path)
    open_kwargs: Dict[str, Any] = {"buffering": 0} if is_raw else {}
    try:
        with open(disk_img_path, "r+b", **open_kwargs) as f:
            f.seek(p_offset)
            f.write(primary_bytes)
            f.seek(b_offset)
            f.write(backup_bytes)
            _fsync_stream(f)
    except OSError as exc:
        return False, f"Failed writing restored metadata to {disk_img_path}: {exc}"

    # Step 4: Read-back verify both restored regions from disk.
    try:
        with open(disk_img_path, "rb", **open_kwargs) as f:
            f.seek(p_offset)
            rb_primary = _read_exact(f, p_size)
            f.seek(b_offset)
            rb_backup = _read_exact(f, b_size)
    except OSError as exc:
        return False, f"Failed read-back verification after restore: {exc}"

    if not hmac.compare_digest(_sha256_bytes(rb_primary), p_expected_sha):
        return False, "Read-back SHA-256 mismatch on restored primary 1 MiB region."
    if not hmac.compare_digest(_sha256_bytes(rb_backup), b_expected_sha):
        return False, "Read-back SHA-256 mismatch on restored backup 32 KiB region."

    return (
        True,
        f"Restored and verified primary ({format_bytes(p_size)}) + backup ({format_bytes(b_size)}) "
        f"GPT/MBR metadata from {manifest.get('bundle_id', manifest_path.name)}.",
    )


def restore_disk_metadata(disk_img_path: str, backup_dir: str) -> bool:
    """
    Verify SHA-256 integrity of saved metadata BEFORE restoring exact MBR + primary/backup
    GPT bytes onto `disk_img_path`. Returns True on verified restoration, False otherwise.
    """
    ok, _ = restore_disk_metadata_detailed(disk_img_path, backup_dir)
    return ok


# ---------------------------------------------------------------------------
# 2. SHA-256 Image Verifier & Safe 1 MiB Chunk Block Flasher
# ---------------------------------------------------------------------------

def parse_sha256sums(sums_path: str) -> Dict[str, str]:
    """
    Parse a SHA256SUMS.txt file (GNU `<hex>  <file>`, binary `<hex> *<file>`,
    or BSD `SHA256 (<file>) = <hex>`) into a `{filename: sha256_hex_lower}` dict.
    """
    result: Dict[str, str] = {}
    with open(sums_path, "r", encoding="utf-8", errors="replace") as f:
        for raw_line in f:
            line = raw_line.strip()
            if not line or line.startswith("#"):
                continue

            m_bsd = _BSD_SUM_RE.match(line)
            if m_bsd:
                fname = m_bsd.group(1).strip()
                digest = m_bsd.group(2).lower()
                if fname.startswith("./"):
                    fname = fname[2:]
                result[fname] = digest
                continue

            m_gnu = _GNU_SUM_RE.match(line)
            if m_gnu:
                digest = m_gnu.group(1).lower()
                fname = m_gnu.group(2).strip()
                if fname.startswith("*"):
                    fname = fname[1:]
                if fname.startswith("./"):
                    fname = fname[2:]
                if fname:
                    result[fname] = digest
                continue

    return result


def find_expected_sha256(sums_map: Dict[str, str], img_path: str) -> Optional[str]:
    """Look up the expected SHA-256 hex digest for `img_path` in a parsed sums dict."""
    candidates = [
        img_path,
        img_path.replace("\\", "/"),
        os.path.basename(img_path),
    ]
    for key in candidates:
        if key in sums_map:
            return sums_map[key]
    base_lower = os.path.basename(img_path).lower()
    for key, digest in sums_map.items():
        if os.path.basename(key).lower() == base_lower:
            return digest
    return None


def verify_image_sha256(
    img_path: str,
    expected_hex: str,
    progress_cb: Optional[Callable[[int, int], None]] = None,
) -> bool:
    """
    Compute streaming SHA-256 of `img_path` and compare in constant time against
    `expected_hex` (64-char hex string). Returns True iff exact match.
    """
    if not isinstance(expected_hex, str):
        return False
    expected_norm = expected_hex.strip().lower()
    if not _HEX64_RE.match(expected_norm):
        return False
    if not os.path.isfile(img_path):
        return False

    try:
        actual_hex, _ = compute_file_sha256(img_path, progress_cb=progress_cb)
    except OSError:
        return False
    return hmac.compare_digest(actual_hex, expected_norm)


def flash_image_to_target(
    src_img: str,
    dst_path: str,
    dry_run: bool = False,
    progress_cb: Optional[Callable[[str, int, int], None]] = None,
    chunk_size: int = FLASH_CHUNK_BYTES,
) -> Dict[str, Any]:
    """
    Safely flash `src_img` to `dst_path` in 1 MiB aligned chunks with progress callbacks
    and full post-write read-back SHA-256 verification.

    When `dry_run=True`, streams and hashes `src_img` without opening or modifying `dst_path`.
    """
    if chunk_size <= 0:
        raise ValueError(f"chunk_size must be positive, got {chunk_size}")
    if not os.path.isfile(src_img):
        raise FileNotFoundError(f"Source image not found: {src_img}")

    src_abs = os.path.abspath(src_img)
    src_size = os.path.getsize(src_abs)
    if src_size <= 0:
        raise ValueError(f"Source image is empty: {src_abs}")

    dst_is_raw = _is_raw_device_path(dst_path)
    if not dst_is_raw and os.path.abspath(dst_path) == src_abs:
        raise ValueError("Refused to flash source image onto itself.")

    t0 = time.monotonic()

    if dry_run:
        def _dry_progress(done: int, total: int) -> None:
            if progress_cb is not None:
                progress_cb("dry_run", done, total)

        src_sha256, hashed_bytes = compute_file_sha256(
            src_abs,
            chunk_size=chunk_size,
            progress_cb=_dry_progress,
        )
        elapsed = max(time.monotonic() - t0, 1e-6)
        return {
            "ok": True,
            "dry_run": True,
            "src_img": src_abs,
            "dst_path": dst_path,
            "bytes_planned": hashed_bytes,
            "bytes_written": 0,
            "chunk_size": chunk_size,
            "src_sha256": src_sha256,
            "readback_sha256": None,
            "verified": False,
            "elapsed_seconds": round(elapsed, 4),
            "throughput_mib_s": round((hashed_bytes / (1024.0 * 1024.0)) / elapsed, 2),
        }

    # Check target capacity when flashing to a raw block device
    if dst_is_raw:
        dst_capacity = get_disk_or_file_size(dst_path)
        if dst_capacity < src_size:
            raise ValueError(
                f"Target device capacity ({format_bytes(dst_capacity)}) is smaller than "
                f"source image ({format_bytes(src_size)})."
            )

    if not dst_is_raw:
        dst_parent = pathlib.Path(dst_path).parent
        if str(dst_parent):
            dst_parent.mkdir(parents=True, exist_ok=True)

    # Phase 1: Stream 1 MiB chunks from source to target while computing source SHA-256
    src_hasher = hashlib.sha256()
    bytes_written = 0

    if dst_is_raw:
        out_mode = "r+b"
        out_kwargs: Dict[str, Any] = {"buffering": 0}
    else:
        out_mode = "r+b" if os.path.exists(dst_path) else "wb"
        out_kwargs = {}

    with open(src_abs, "rb") as fin, open(dst_path, out_mode, **out_kwargs) as fout:
        fout.seek(0)
        while True:
            chunk = fin.read(chunk_size)
            if not chunk:
                break
            src_hasher.update(chunk)
            write_buf = chunk
            if dst_is_raw and (len(write_buf) % SECTOR_SIZE != 0):
                pad_len = SECTOR_SIZE - (len(write_buf) % SECTOR_SIZE)
                write_buf = write_buf + (b"\x00" * pad_len)
            fout.write(write_buf)
            bytes_written += len(chunk)
            if progress_cb is not None:
                progress_cb("write", bytes_written, src_size)
        _fsync_stream(fout)

    src_sha256 = src_hasher.hexdigest().lower()

    # Phase 2: Fresh read-back of exact `src_size` bytes from target to verify SHA-256
    def _verify_progress(done: int, total: int) -> None:
        if progress_cb is not None:
            progress_cb("verify", done, total)

    readback_sha256, readback_bytes = compute_file_sha256(
        dst_path,
        limit_bytes=src_size,
        chunk_size=chunk_size,
        progress_cb=_verify_progress,
    )

    verified = (readback_bytes == src_size) and hmac.compare_digest(
        src_sha256, readback_sha256
    )
    elapsed = max(time.monotonic() - t0, 1e-6)

    return {
        "ok": verified,
        "dry_run": False,
        "src_img": src_abs,
        "dst_path": dst_path,
        "bytes_planned": src_size,
        "bytes_written": bytes_written,
        "chunk_size": chunk_size,
        "src_sha256": src_sha256,
        "readback_sha256": readback_sha256,
        "verified": verified,
        "elapsed_seconds": round(elapsed, 4),
        "throughput_mib_s": round((bytes_written / (1024.0 * 1024.0)) / elapsed, 2),
    }


# ---------------------------------------------------------------------------
# Cross-Platform Disk Enumeration (Removable USB & Target Discovery)
# ---------------------------------------------------------------------------

def list_target_disks() -> List[Dict[str, Any]]:
    """
    Enumerate physical disks across Windows, Linux, and macOS using stdlib tools only.
    Clearly tags `safe_usb` (removable USB & non-boot/non-system) vs internal disks.
    """
    sys_name = platform.system().lower()
    disks: List[Dict[str, Any]] = []

    if sys_name == "windows":
        ps_cmd = (
            "Get-Disk | Select-Object Number,FriendlyName,BusType,Size,PartitionStyle,"
            "IsBoot,IsSystem | ConvertTo-Json -Compress"
        )
        try:
            proc = subprocess.run(
                ["powershell", "-NoProfile", "-Command", ps_cmd],
                capture_output=True,
                text=True,
                timeout=8,
                check=False,
            )
            if proc.returncode == 0 and proc.stdout.strip():
                raw = json.loads(proc.stdout.strip())
                items = raw if isinstance(raw, list) else [raw]
                for item in items:
                    num = item.get("Number")
                    if num is None:
                        continue
                    bus = str(item.get("BusType") or "Unknown")
                    is_boot = bool(item.get("IsBoot"))
                    is_sys = bool(item.get("IsSystem"))
                    size = int(item.get("Size") or 0)
                    disks.append(
                        {
                            "device": f"\\\\.\\PhysicalDrive{num}",
                            "model": str(item.get("FriendlyName") or f"Disk {num}").strip(),
                            "bus_type": bus,
                            "size_bytes": size,
                            "size_human": format_bytes(size),
                            "partition_style": str(item.get("PartitionStyle") or "Unknown"),
                            "is_system_or_boot": is_boot or is_sys,
                            "safe_usb": (bus.upper() == "USB" and not is_boot and not is_sys),
                        }
                    )
        except (OSError, subprocess.SubprocessError, ValueError):
            pass
        return disks

    if sys_name == "linux":
        sys_block = pathlib.Path("/sys/block")
        root_dev = ""
        try:
            for line in pathlib.Path("/proc/mounts").read_text(encoding="utf-8", errors="replace").splitlines():
                parts = line.split()
                if len(parts) >= 2 and parts[1] == "/":
                    root_dev = parts[0]
                    break
        except OSError:
            pass

        if sys_block.is_dir():
            for entry in sorted(sys_block.iterdir()):
                name = entry.name
                if name.startswith(("loop", "ram", "dm-", "sr", "zram")):
                    continue
                try:
                    sectors = int((entry / "size").read_text(encoding="utf-8").strip())
                except (OSError, ValueError):
                    continue
                if sectors <= 0:
                    continue
                size = sectors * SECTOR_SIZE
                removable = False
                try:
                    removable = (entry / "removable").read_text(encoding="utf-8").strip() == "1"
                except OSError:
                    pass
                model = name
                try:
                    m_txt = (entry / "device" / "model").read_text(encoding="utf-8", errors="replace").strip()
                    if m_txt:
                        model = m_txt
                except OSError:
                    pass
                dev_path = f"/dev/{name}"
                is_root = bool(root_dev) and root_dev.startswith(dev_path)
                disks.append(
                    {
                        "device": dev_path,
                        "model": model,
                        "bus_type": "USB/Removable" if removable else "Internal",
                        "size_bytes": size,
                        "size_human": format_bytes(size),
                        "partition_style": "Inspectable",
                        "is_system_or_boot": is_root,
                        "safe_usb": removable and not is_root,
                    }
                )
        return disks

    if sys_name == "darwin":
        try:
            proc = subprocess.run(
                ["diskutil", "list", "-plist", "physical"],
                capture_output=True,
                timeout=8,
                check=False,
            )
            if proc.returncode == 0 and proc.stdout:
                plist_data = plistlib.loads(proc.stdout)
                for disk_obj in plist_data.get("AllDisksAndPartitions", []):
                    dev_id = disk_obj.get("DeviceIdentifier")
                    if not dev_id:
                        continue
                    size = int(disk_obj.get("Size") or 0)
                    info_proc = subprocess.run(
                        ["diskutil", "info", "-plist", dev_id],
                        capture_output=True,
                        timeout=5,
                        check=False,
                    )
                    bus = "Unknown"
                    model = dev_id
                    is_internal = True
                    if info_proc.returncode == 0 and info_proc.stdout:
                        info = plistlib.loads(info_proc.stdout)
                        bus = str(info.get("BusProtocol") or "Unknown")
                        model = str(info.get("MediaName") or dev_id)
                        is_internal = bool(info.get("Internal", True))
                    disks.append(
                        {
                            "device": f"/dev/r{dev_id}",
                            "model": model,
                            "bus_type": bus,
                            "size_bytes": size,
                            "size_human": format_bytes(size),
                            "partition_style": str(disk_obj.get("Content") or "Unknown"),
                            "is_system_or_boot": is_internal,
                            "safe_usb": (not is_internal) and ("USB" in bus.upper()),
                        }
                    )
        except (OSError, subprocess.SubprocessError, plistlib.InvalidFileException, ValueError):
            pass
        return disks

    return disks


# ---------------------------------------------------------------------------
# 3. Cross-Platform Apple-Inspired Dark-Mode Graphical Wizard (--gui)
#    `tkinter` is imported LAZILY inside `launch_gui()` only!
# ---------------------------------------------------------------------------

def launch_gui(
    initial_image: str = "",
    initial_sums: str = "",
    initial_target: str = "",
    initial_backup_dir: str = "",
) -> int:
    """Launch the Apple-inspired dark-mode 4-step tkinter USB Flasher & Dual-Boot Wizard."""
    try:
        import tkinter as tk
        from tkinter import filedialog, messagebox, ttk
    except ImportError as exc:
        print(
            f"[wmos-installer] GUI mode requires tkinter (not available in this environment): {exc}",
            file=sys.stderr,
        )
        return 1

    # Apple macOS Dark Mode HIG-inspired design tokens
    PALETTE = {
        "bg": "#1C1C1E",
        "card": "#2C2C2E",
        "surface": "#3A3A3C",
        "border": "#48484A",
        "text": "#F5F5F7",
        "text_sec": "#AEAEB2",
        "text_muted": "#8E8E93",
        "accent": "#0A84FF",
        "accent_hover": "#409CFF",
        "success": "#30D158",
        "warning": "#FF9F0A",
        "danger": "#FF453A",
        "console_bg": "#141416",
    }

    sys_name = platform.system()
    if sys_name == "Darwin":
        ui_font = "SF Pro Display"
        mono_font = "SF Mono"
    elif sys_name == "Windows":
        ui_font = "Segoe UI"
        mono_font = "Consolas"
    else:
        ui_font = "DejaVu Sans"
        mono_font = "DejaVu Sans Mono"

    class WMOSInstallerWizard:
        def __init__(self, root: Any) -> None:
            self.root = root
            self.root.title(f"WMOS v{WMOS_INSTALLER_VERSION} USB Flasher & Safe Dual-Boot Assistant")
            self.root.geometry("940x720")
            self.root.minsize(840, 640)
            self.root.configure(bg=PALETTE["bg"])

            self.current_step = 0
            self.busy = False
            self.verified_ok = False
            self.backup_done = False
            self.last_backup_manifest: Optional[Dict[str, Any]] = None
            self.detected_disks: List[Dict[str, Any]] = []

            self.image_path_var = tk.StringVar(value=initial_image)
            self.sums_path_var = tk.StringVar(value=initial_sums)
            self.expected_sha_var = tk.StringVar(value="")
            self.actual_sha_var = tk.StringVar(value="Not computed yet")
            self.verify_status_var = tk.StringVar(value="Pending verification")

            self.target_disk_var = tk.StringVar(value=initial_target)
            default_bdir = initial_backup_dir or os.path.join(
                os.path.expanduser("~"), "wmos_gpt_backups"
            )
            self.backup_dir_var = tk.StringVar(value=default_bdir)
            self.backup_status_var = tk.StringVar(value="No backup created in this session")
            self.dry_run_var = tk.BooleanVar(value=True)
            self.progress_var = tk.DoubleVar(value=0.0)
            self.progress_label_var = tk.StringVar(value="Idle — Ready to flash or restore")
            self.image_meta_var = tk.StringVar(value="Select a WMOS wmos.img or wmos.iso artifact.")

            self._configure_styles()
            self._build_layout()
            self._show_step(0)
            self._refresh_disks_async()

        def _configure_styles(self) -> None:
            style = ttk.Style(self.root)
            try:
                style.theme_use("clam")
            except tk.TclError:
                pass

            style.configure(
                "Dark.Horizontal.TProgressbar",
                troughcolor=PALETTE["surface"],
                background=PALETTE["accent"],
                bordercolor=PALETTE["border"],
                lightcolor=PALETTE["accent"],
                darkcolor=PALETTE["accent"],
                thickness=12,
            )
            style.configure(
                "Dark.TCombobox",
                fieldbackground=PALETTE["surface"],
                background=PALETTE["card"],
                foreground=PALETTE["text"],
                arrowcolor=PALETTE["text"],
                bordercolor=PALETTE["border"],
            )

        def _make_button(
            self,
            parent: Any,
            text: str,
            command: Callable[[], None],
            bg: str = PALETTE["surface"],
            fg: str = PALETTE["text"],
            active_bg: str = PALETTE["border"],
            padx: int = 16,
            pady: int = 8,
            bold: bool = False,
        ) -> Any:
            weight = "bold" if bold else "normal"
            return tk.Button(
                parent,
                text=text,
                command=command,
                bg=bg,
                fg=fg,
                activebackground=active_bg,
                activeforeground=fg,
                relief="flat",
                bd=0,
                cursor="hand2",
                padx=padx,
                pady=pady,
                font=(ui_font, 10, weight),
            )

        def _build_layout(self) -> None:
            # Header
            header = tk.Frame(self.root, bg=PALETTE["bg"], padx=24, pady=18)
            header.pack(fill="x")

            title_row = tk.Frame(header, bg=PALETTE["bg"])
            title_row.pack(fill="x")
            tk.Label(
                title_row,
                text="WMOS USB Flasher & Safe Dual-Boot Assistant",
                bg=PALETTE["bg"],
                fg=PALETTE["text"],
                font=(ui_font, 18, "bold"),
            ).pack(side="left")

            tk.Label(
                title_row,
                text=f"v{WMOS_INSTALLER_VERSION} • {platform.system()}",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                padx=10,
                pady=4,
                font=(ui_font, 9, "bold"),
            ).pack(side="right")

            tk.Label(
                header,
                text="1-Click SHA-256 verification, pre-install GPT/MBR backup, aligned 1 MiB flashing & instant undo restore.",
                bg=PALETTE["bg"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 10),
            ).pack(anchor="w", pady=(4, 0))

            # 4-Step Pill Stepper
            stepper = tk.Frame(self.root, bg=PALETTE["bg"], padx=24, pady=6)
            stepper.pack(fill="x")

            step_labels = [
                "1. Select WMOS Image",
                "2. Verify SHA-256",
                "3. Backup GPT/MBR",
                "4. Flash & Restore",
            ]
            self.step_buttons: List[Any] = []
            for idx, label in enumerate(step_labels):
                btn = tk.Button(
                    stepper,
                    text=label,
                    command=lambda i=idx: self._show_step(i),
                    bg=PALETTE["card"],
                    fg=PALETTE["text_sec"],
                    activebackground=PALETTE["surface"],
                    activeforeground=PALETTE["text"],
                    relief="flat",
                    bd=0,
                    cursor="hand2",
                    padx=14,
                    pady=9,
                    font=(ui_font, 10, "bold"),
                )
                btn.pack(side="left", expand=True, fill="x", padx=(0 if idx == 0 else 8, 0))
                self.step_buttons.append(btn)

            # Main Card Container
            self.card_container = tk.Frame(self.root, bg=PALETTE["bg"], padx=24, pady=10)
            self.card_container.pack(fill="both", expand=True)

            self.step_frames: List[Any] = [
                self._build_step1_select_image(),
                self._build_step2_verify_sha256(),
                self._build_step3_backup_gpt(),
                self._build_step4_flash_restore(),
            ]

            # Compact Activity Console
            console_frame = tk.Frame(self.root, bg=PALETTE["bg"], padx=24, pady=(0, 8))
            console_frame.pack(fill="x")
            tk.Label(
                console_frame,
                text="ACTIVITY LOG",
                bg=PALETTE["bg"],
                fg=PALETTE["text_muted"],
                font=(ui_font, 8, "bold"),
            ).pack(anchor="w", pady=(0, 4))

            self.log_text = tk.Text(
                console_frame,
                height=5,
                bg=PALETTE["console_bg"],
                fg=PALETTE["text_sec"],
                insertbackground=PALETTE["text"],
                relief="flat",
                bd=0,
                padx=10,
                pady=8,
                font=(mono_font, 9),
                state="disabled",
            )
            self.log_text.pack(fill="x")

            # Bottom Navigation Bar
            nav = tk.Frame(self.root, bg=PALETTE["card"], padx=24, pady=12)
            nav.pack(fill="x", side="bottom")

            self.btn_back = self._make_button(nav, "← Back", self._prev_step)
            self.btn_back.pack(side="left")

            self.step_hint_label = tk.Label(
                nav,
                text="Step 1 of 4",
                bg=PALETTE["card"],
                fg=PALETTE["text_muted"],
                font=(ui_font, 9),
            )
            self.step_hint_label.pack(side="left", padx=16)

            self.btn_next = self._make_button(
                nav,
                "Continue →",
                self._next_step,
                bg=PALETTE["accent"],
                active_bg=PALETTE["accent_hover"],
                bold=True,
            )
            self.btn_next.pack(side="right")

        def _make_card(self) -> Any:
            return tk.Frame(
                self.card_container,
                bg=PALETTE["card"],
                padx=24,
                pady=20,
                highlightthickness=1,
                highlightbackground=PALETTE["border"],
            )

        def _build_step1_select_image(self) -> Any:
            card = self._make_card()
            tk.Label(
                card,
                text="Step 1 — Select WMOS Bootable Image",
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                font=(ui_font, 14, "bold"),
            ).pack(anchor="w")
            tk.Label(
                card,
                text="Choose a WMOS raw GPT/UEFI disk image (wmos.img) or hybrid ISO (wmos.iso).",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 10),
            ).pack(anchor="w", pady=(4, 16))

            row = tk.Frame(card, bg=PALETTE["card"])
            row.pack(fill="x", pady=(0, 12))
            entry = tk.Entry(
                row,
                textvariable=self.image_path_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                font=(mono_font, 10),
            )
            entry.pack(side="left", fill="x", expand=True, ipady=8, padx=(0, 10))
            self._make_button(
                row,
                "Browse Image...",
                self._browse_image,
                bg=PALETTE["accent"],
                active_bg=PALETTE["accent_hover"],
                bold=True,
            ).pack(side="right")

            info_box = tk.Frame(card, bg=PALETTE["surface"], padx=16, pady=14)
            info_box.pack(fill="x", pady=(8, 0))
            tk.Label(
                info_box,
                text="IMAGE INSPECTION",
                bg=PALETTE["surface"],
                fg=PALETTE["text_muted"],
                font=(ui_font, 8, "bold"),
            ).pack(anchor="w")
            tk.Label(
                info_box,
                textvariable=self.image_meta_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                justify="left",
                font=(mono_font, 9),
            ).pack(anchor="w", pady=(6, 0))

            return card

        def _build_step2_verify_sha256(self) -> Any:
            card = self._make_card()
            tk.Label(
                card,
                text="Step 2 — Verify Image SHA-256 Integrity",
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                font=(ui_font, 14, "bold"),
            ).pack(anchor="w")
            tk.Label(
                card,
                text="Load SHA256SUMS.txt or paste an expected 64-character SHA-256 digest before writing.",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 10),
            ).pack(anchor="w", pady=(4, 14))

            tk.Label(
                card,
                text="SHA256SUMS.txt File (optional — auto-detected next to image):",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 9),
            ).pack(anchor="w")
            row1 = tk.Frame(card, bg=PALETTE["card"])
            row1.pack(fill="x", pady=(4, 12))
            tk.Entry(
                row1,
                textvariable=self.sums_path_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                font=(mono_font, 10),
            ).pack(side="left", fill="x", expand=True, ipady=7, padx=(0, 10))
            self._make_button(row1, "Browse SHA256SUMS...", self._browse_sums).pack(side="right")

            tk.Label(
                card,
                text="Expected SHA-256 Hex Digest:",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 9),
            ).pack(anchor="w")
            tk.Entry(
                card,
                textvariable=self.expected_sha_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                font=(mono_font, 10),
            ).pack(fill="x", ipady=7, pady=(4, 12))

            btn_row = tk.Frame(card, bg=PALETTE["card"])
            btn_row.pack(fill="x", pady=(0, 12))
            self._make_button(
                btn_row,
                "Verify SHA-256 Now",
                self._run_verify_sha256,
                bg=PALETTE["accent"],
                active_bg=PALETTE["accent_hover"],
                bold=True,
            ).pack(side="left")

            self.verify_badge = tk.Label(
                btn_row,
                textvariable=self.verify_status_var,
                bg=PALETTE["card"],
                fg=PALETTE["warning"],
                font=(ui_font, 10, "bold"),
            )
            self.verify_badge.pack(side="left", padx=16)

            res_box = tk.Frame(card, bg=PALETTE["surface"], padx=16, pady=12)
            res_box.pack(fill="x")
            tk.Label(
                res_box,
                text="COMPUTED SHA-256",
                bg=PALETTE["surface"],
                fg=PALETTE["text_muted"],
                font=(ui_font, 8, "bold"),
            ).pack(anchor="w")
            tk.Label(
                res_box,
                textvariable=self.actual_sha_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                font=(mono_font, 9),
            ).pack(anchor="w", pady=(4, 0))

            return card

        def _build_step3_backup_gpt(self) -> Any:
            card = self._make_card()
            tk.Label(
                card,
                text="Step 3 — Select Target Disk & Backup Existing GPT/MBR",
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                font=(ui_font, 14, "bold"),
            ).pack(anchor="w")
            tk.Label(
                card,
                text="Captures first 1 MiB (MBR + primary GPT) & last 32 KiB (backup GPT) with SHA-256 digests for 1-click undo.",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 10),
            ).pack(anchor="w", pady=(4, 12))

            tk.Label(
                card,
                text="Target Disk or Raw Image Path:",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 9),
            ).pack(anchor="w")
            disk_row = tk.Frame(card, bg=PALETTE["card"])
            disk_row.pack(fill="x", pady=(4, 10))
            self.disk_combo = ttk.Combobox(
                disk_row,
                textvariable=self.target_disk_var,
                style="Dark.TCombobox",
                font=(mono_font, 10),
            )
            self.disk_combo.pack(side="left", fill="x", expand=True, ipady=5, padx=(0, 8))
            self._make_button(disk_row, "Refresh Disks", self._refresh_disks_async, padx=10, pady=6).pack(
                side="left", padx=(0, 6)
            )
            self._make_button(disk_row, "Pick .img File", self._browse_target_file, padx=10, pady=6).pack(
                side="left"
            )

            tk.Label(
                card,
                text="Backup Bundle Directory (saves wmos_gpt_backup.json + .bin):",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 9),
            ).pack(anchor="w")
            b_row = tk.Frame(card, bg=PALETTE["card"])
            b_row.pack(fill="x", pady=(4, 12))
            tk.Entry(
                b_row,
                textvariable=self.backup_dir_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                font=(mono_font, 10),
            ).pack(side="left", fill="x", expand=True, ipady=7, padx=(0, 10))
            self._make_button(b_row, "Choose Folder...", self._browse_backup_dir).pack(side="right")

            act_row = tk.Frame(card, bg=PALETTE["card"])
            act_row.pack(fill="x", pady=(0, 10))
            self._make_button(
                act_row,
                "Backup Existing GPT/MBR Now",
                self._run_backup_gpt,
                bg=PALETTE["success"],
                fg="#0A0A0C",
                active_bg="#5CE07D",
                bold=True,
            ).pack(side="left")
            self._make_button(
                act_row,
                "Inspect Disk GPT/MBR",
                self._run_inspect_target,
            ).pack(side="left", padx=(10, 0))

            self.backup_badge = tk.Label(
                act_row,
                textvariable=self.backup_status_var,
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 9, "bold"),
            )
            self.backup_badge.pack(side="left", padx=14)

            self.disk_inspect_text = tk.Text(
                card,
                height=6,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                relief="flat",
                bd=0,
                padx=12,
                pady=8,
                font=(mono_font, 9),
                state="disabled",
            )
            self.disk_inspect_text.pack(fill="both", expand=True)

            return card

        def _build_step4_flash_restore(self) -> Any:
            card = self._make_card()
            tk.Label(
                card,
                text="Step 4 — Flash WMOS / Dual-Boot Write & One-Click Restore",
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                font=(ui_font, 14, "bold"),
            ).pack(anchor="w")
            tk.Label(
                card,
                text="Streams 1 MiB chunks with post-write SHA-256 read-back verification. Undo anytime with 1-Click Restore.",
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 10),
            ).pack(anchor="w", pady=(4, 14))

            summary = tk.Frame(card, bg=PALETTE["surface"], padx=16, pady=12)
            summary.pack(fill="x", pady=(0, 14))
            self.summary_label = tk.Label(
                summary,
                text="",
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                justify="left",
                font=(mono_font, 9),
            )
            self.summary_label.pack(anchor="w")

            opt_row = tk.Frame(card, bg=PALETTE["card"])
            opt_row.pack(fill="x", pady=(0, 14))
            tk.Checkbutton(
                opt_row,
                text="Dry-Run Rehearsal Mode (validates & hashes without modifying target disk)",
                variable=self.dry_run_var,
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                selectcolor=PALETTE["surface"],
                activebackground=PALETTE["card"],
                activeforeground=PALETTE["text"],
                font=(ui_font, 10),
            ).pack(side="left")

            btn_row = tk.Frame(card, bg=PALETTE["card"])
            btn_row.pack(fill="x", pady=(0, 16))
            self.btn_flash = self._make_button(
                btn_row,
                "Flash WMOS Image to Target",
                self._run_flash,
                bg=PALETTE["accent"],
                active_bg=PALETTE["accent_hover"],
                padx=20,
                pady=11,
                bold=True,
            )
            self.btn_flash.pack(side="left")

            self.btn_restore = self._make_button(
                btn_row,
                "1-Click Restore GPT/MBR Backup",
                self._run_restore_gpt,
                bg=PALETTE["danger"],
                active_bg="#FF6961",
                padx=18,
                pady=11,
                bold=True,
            )
            self.btn_restore.pack(side="right")

            self.progress_bar = ttk.Progressbar(
                card,
                orient="horizontal",
                mode="determinate",
                maximum=100.0,
                variable=self.progress_var,
                style="Dark.Horizontal.TProgressbar",
            )
            self.progress_bar.pack(fill="x", pady=(0, 8))

            tk.Label(
                card,
                textvariable=self.progress_label_var,
                bg=PALETTE["card"],
                fg=PALETTE["text_sec"],
                font=(mono_font, 9),
            ).pack(anchor="w")

            return card

        def _log(self, message: str) -> None:
            ts = datetime.datetime.now().strftime("%H:%M:%S")
            line = f"[{ts}] {message}\n"

            def _append() -> None:
                self.log_text.configure(state="normal")
                self.log_text.insert("end", line)
                self.log_text.see("end")
                self.log_text.configure(state="disabled")

            self.root.after(0, _append)

        def _set_inspect_box(self, text: str) -> None:
            def _update() -> None:
                self.disk_inspect_text.configure(state="normal")
                self.disk_inspect_text.delete("1.0", "end")
                self.disk_inspect_text.insert("1.0", text)
                self.disk_inspect_text.configure(state="disabled")

            self.root.after(0, _update)

        def _show_step(self, step_idx: int) -> None:
            self.current_step = max(0, min(3, step_idx))
            for idx, frame in enumerate(self.step_frames):
                if idx == self.current_step:
                    frame.pack(fill="both", expand=True)
                else:
                    frame.pack_forget()

            for idx, btn in enumerate(self.step_buttons):
                if idx == self.current_step:
                    btn.configure(bg=PALETTE["accent"], fg=PALETTE["text"])
                elif idx < self.current_step:
                    btn.configure(bg=PALETTE["surface"], fg=PALETTE["success"])
                else:
                    btn.configure(bg=PALETTE["card"], fg=PALETTE["text_sec"])

            self.step_hint_label.configure(text=f"Step {self.current_step + 1} of 4")
            self.btn_back.configure(state="normal" if self.current_step > 0 else "disabled")
            self.btn_next.configure(state="normal" if self.current_step < 3 else "disabled")
            if self.current_step == 3:
                self._refresh_summary()

        def _prev_step(self) -> None:
            if self.current_step > 0:
                self._show_step(self.current_step - 1)

        def _next_step(self) -> None:
            if self.current_step < 3:
                self._show_step(self.current_step + 1)

        def _refresh_summary(self) -> None:
            img = self.image_path_var.get().strip() or "(not selected)"
            tgt = self._selected_target_path() or "(not selected)"
            bdir = self.backup_dir_var.get().strip() or "(not set)"
            v_str = "PASS" if self.verified_ok else "NOT VERIFIED"
            b_str = "READY" if self.backup_done else "NOT YET BACKED UP"
            self.summary_label.configure(
                text=(
                    f"Source Image : {img}\n"
                    f"SHA-256 Check: {v_str}\n"
                    f"Target Disk  : {tgt}\n"
                    f"Backup Folder: {bdir} ({b_str})"
                )
            )

        def _selected_target_path(self) -> str:
            raw = self.target_disk_var.get().strip()
            if " | " in raw:
                return raw.split(" | ", 1)[0].strip()
            return raw

        def _browse_image(self) -> None:
            path = filedialog.askopenfilename(
                title="Select WMOS Image",
                filetypes=[
                    ("WMOS Disk Images", "*.img *.iso *.raw"),
                    ("All Files", "*.*"),
                ],
            )
            if not path:
                return
            self.image_path_var.set(path)
            self.verified_ok = False
            self.verify_status_var.set("Pending verification")
            self._log(f"Selected image: {path}")

            sibling_sums = os.path.join(os.path.dirname(path), "SHA256SUMS.txt")
            if os.path.isfile(sibling_sums):
                self.sums_path_var.set(sibling_sums)
                try:
                    sums_map = parse_sha256sums(sibling_sums)
                    exp = find_expected_sha256(sums_map, path)
                    if exp:
                        self.expected_sha_var.set(exp)
                        self._log(f"Auto-loaded expected SHA-256 from {sibling_sums}")
                except OSError:
                    pass

            try:
                sz = os.path.getsize(path)
                meta_lines = [f"File: {os.path.basename(path)}", f"Size: {format_bytes(sz)} ({sz:,} bytes)"]
                try:
                    insp = inspect_disk_gpt_mbr(path)
                    mbr_ok = insp["mbr"]["valid"]
                    gpt_ok = insp["primary_gpt"]["valid"]
                    crc_ok = insp["primary_gpt"]["header_crc_valid"]
                    meta_lines.append(
                        f"MBR Signature (0x55AA): {'VALID' if mbr_ok else 'ABSENT'} | "
                        f"Primary GPT ('EFI PART'): {'VALID' if gpt_ok else 'ABSENT'} "
                        f"(CRC32={'OK' if crc_ok else 'N/A'})"
                    )
                except (OSError, ValueError):
                    meta_lines.append("Note: Hybrid ISO / non-GPT container or small image.")
                self.image_meta_var.set("\n".join(meta_lines))
            except OSError as exc:
                self.image_meta_var.set(f"Error reading image: {exc}")

        def _browse_sums(self) -> None:
            path = filedialog.askopenfilename(
                title="Select SHA256SUMS.txt",
                filetypes=[("Checksum Files", "*.txt *.sha256"), ("All Files", "*.*")],
            )
            if not path:
                return
            self.sums_path_var.set(path)
            try:
                sums_map = parse_sha256sums(path)
                img = self.image_path_var.get().strip()
                exp = find_expected_sha256(sums_map, img) if img else None
                if exp:
                    self.expected_sha_var.set(exp)
                    self._log(f"Loaded expected digest for {os.path.basename(img)} from {path}")
                elif len(sums_map) == 1:
                    only_val = next(iter(sums_map.values()))
                    self.expected_sha_var.set(only_val)
                    self._log(f"Loaded single digest entry from {path}")
                else:
                    self._log(f"Parsed {len(sums_map)} entries from {path}; select image to match.")
            except OSError as exc:
                messagebox.showerror("Checksum Load Error", str(exc))

        def _browse_target_file(self) -> None:
            path = filedialog.askopenfilename(
                title="Select Target Raw Disk Image (.img)",
                filetypes=[("Raw Disk Image", "*.img *.raw"), ("All Files", "*.*")],
            )
            if path:
                self.target_disk_var.set(path)
                self._log(f"Selected target raw image: {path}")

        def _browse_backup_dir(self) -> None:
            d = filedialog.askdirectory(title="Select GPT/MBR Backup Directory")
            if d:
                self.backup_dir_var.set(d)

        def _refresh_disks_async(self) -> None:
            def _worker() -> None:
                found = list_target_disks()
                self.detected_disks = found
                options: List[str] = []
                for d in found:
                    tag = "[SAFE USB]" if d["safe_usb"] else ("[SYSTEM/BOOT]" if d["is_system_or_boot"] else "[INTERNAL]")
                    options.append(f"{d['device']} | {tag} {d['model']} ({d['size_human']})")

                def _apply() -> None:
                    self.disk_combo["values"] = options
                    if not self.target_disk_var.get().strip() and options:
                        usb_first = [o for o in options if "[SAFE USB]" in o]
                        self.target_disk_var.set(usb_first[0] if usb_first else options[0])
                    self._log(f"Detected {len(found)} physical disk(s).")

                self.root.after(0, _apply)

            threading.Thread(target=_worker, daemon=True).start()

        def _run_verify_sha256(self) -> None:
            if self.busy:
                return
            img = self.image_path_var.get().strip()
            expected = self.expected_sha_var.get().strip()
            if not img or not os.path.isfile(img):
                messagebox.showwarning("Missing Image", "Select a valid WMOS image in Step 1 first.")
                return
            if not expected and os.path.isfile(self.sums_path_var.get().strip()):
                sums_map = parse_sha256sums(self.sums_path_var.get().strip())
                expected = find_expected_sha256(sums_map, img) or ""
                self.expected_sha_var.set(expected)

            self.busy = True
            self.verify_status_var.set("Computing SHA-256...")
            self.verify_badge.configure(fg=PALETTE["accent"])
            self._log(f"Hashing {img} ...")

            def _worker() -> None:
                try:
                    actual, _ = compute_file_sha256(img)
                    if expected:
                        ok = verify_image_sha256(img, expected)
                    else:
                        ok = False

                    def _done() -> None:
                        self.busy = False
                        self.actual_sha_var.set(actual)
                        if not expected:
                            self.verified_ok = False
                            self.verify_status_var.set("Computed (provide expected digest to verify)")
                            self.verify_badge.configure(fg=PALETTE["warning"])
                            self._log(f"SHA-256 computed: {actual}")
                        elif ok:
                            self.verified_ok = True
                            self.verify_status_var.set("SHA-256 VERIFIED ✓")
                            self.verify_badge.configure(fg=PALETTE["success"])
                            self._log(f"SHA-256 VERIFIED MATCH: {actual}")
                        else:
                            self.verified_ok = False
                            self.verify_status_var.set("SHA-256 MISMATCH ✗")
                            self.verify_badge.configure(fg=PALETTE["danger"])
                            self._log(f"SHA-256 MISMATCH! expected={expected} actual={actual}")

                    self.root.after(0, _done)
                except OSError as exc:
                    def _err() -> None:
                        self.busy = False
                        self.verify_status_var.set("Error")
                        self.verify_badge.configure(fg=PALETTE["danger"])
                        self._log(f"SHA-256 error: {exc}")
                        messagebox.showerror("Verification Error", str(exc))

                    self.root.after(0, _err)

            threading.Thread(target=_worker, daemon=True).start()

        def _run_inspect_target(self) -> None:
            target = self._selected_target_path()
            if not target:
                messagebox.showwarning("No Target", "Select a target disk or raw image first.")
                return

            def _worker() -> None:
                try:
                    info = inspect_disk_gpt_mbr(target)
                    lines = [
                        f"Target: {target} ({format_bytes(info['disk_size_bytes'])}, {info['total_lbas']} LBAs)",
                        f"MBR: valid={info['mbr']['valid']} protective={info['mbr']['is_protective_mbr']} sig=0x{info['mbr']['boot_signature']}",
                        f"Primary GPT: valid={info['primary_gpt']['valid']} crc_ok={info['primary_gpt']['header_crc_valid']} guid={info['primary_gpt'].get('disk_guid')}",
                        f"Backup  GPT: valid={info['backup_gpt']['valid']} crc_ok={info['backup_gpt']['header_crc_valid']}",
                    ]
                    parts = info["primary_gpt"].get("partitions", [])
                    if parts:
                        lines.append(f"Partitions ({len(parts)}):")
                        for p in parts[:6]:
                            lines.append(
                                f"  #{p['index']} {p['name'] or '(unnamed)'} — {p['type_label']} ({format_bytes(p['size_bytes'])})"
                            )
                    self._set_inspect_box("\n".join(lines))
                    self._log(f"Inspected GPT/MBR on {target}")
                except Exception as exc:
                    self._set_inspect_box(f"Inspection error: {exc}")
                    self._log(f"Inspection failed on {target}: {exc}")

            threading.Thread(target=_worker, daemon=True).start()

        def _run_backup_gpt(self) -> None:
            if self.busy:
                return
            target = self._selected_target_path()
            bdir = self.backup_dir_var.get().strip()
            if not target or not bdir:
                messagebox.showwarning("Missing Fields", "Specify both a target disk/image and backup folder.")
                return

            self.busy = True
            self.backup_status_var.set("Backing up GPT/MBR...")
            self._log(f"Backing up 1 MiB primary + 32 KiB backup GPT/MBR from {target} -> {bdir}")

            def _worker() -> None:
                try:
                    manifest = backup_disk_metadata(target, bdir)

                    def _done() -> None:
                        self.busy = False
                        self.backup_done = True
                        self.last_backup_manifest = manifest
                        self.backup_status_var.set(f"Backup Saved ✓ ({manifest['bundle_id']})")
                        self.backup_badge.configure(fg=PALETTE["success"])
                        self._set_inspect_box(
                            f"Bundle ID : {manifest['bundle_id']}\n"
                            f"Manifest  : {manifest['manifest_path']}\n"
                            f"Primary   : {manifest['primary']['file']} (sha256={manifest['primary']['sha256'][:24]}...)\n"
                            f"Backup    : {manifest['backup']['file']} (sha256={manifest['backup']['sha256'][:24]}...)\n"
                            f"Partitions: {manifest['inspection']['partition_count']} | "
                            f"Primary GPT OK={manifest['inspection']['primary_gpt_valid']}"
                        )
                        self._log(f"GPT/MBR backup saved successfully: {manifest['manifest_path']}")

                    self.root.after(0, _done)
                except Exception as exc:
                    def _err() -> None:
                        self.busy = False
                        self.backup_status_var.set("Backup Failed ✗")
                        self.backup_badge.configure(fg=PALETTE["danger"])
                        self._log(f"Backup failed: {exc}")
                        messagebox.showerror("Backup Error", str(exc))

                    self.root.after(0, _err)

            threading.Thread(target=_worker, daemon=True).start()

        def _run_flash(self) -> None:
            if self.busy:
                return
            src = self.image_path_var.get().strip()
            dst = self._selected_target_path()
            dry = bool(self.dry_run_var.get())
            if not src or not os.path.isfile(src):
                messagebox.showwarning("Missing Source", "Select a WMOS image in Step 1 first.")
                return
            if not dst:
                messagebox.showwarning("Missing Target", "Select a target disk or raw image in Step 3 first.")
                return

            if not dry:
                confirmed = messagebox.askyesno(
                    "Confirm Destructive Disk Flash",
                    f"About to write:\n  {src}\n\nOnto target:\n  {dst}\n\n"
                    "All existing data on the target will be overwritten. Continue?",
                    icon="warning",
                )
                if not confirmed:
                    return

            self.busy = True
            self.progress_var.set(0.0)
            mode_tag = "DRY-RUN" if dry else "FLASH"
            self.progress_label_var.set(f"[{mode_tag}] Starting...")
            self._log(f"Starting {mode_tag}: {src} -> {dst}")

            def _progress(phase: str, done: int, total: int) -> None:
                pct = (done / total) * 100.0 if total > 0 else 0.0
                if phase == "write":
                    ui_pct = pct * 0.5
                    label = f"Writing 1 MiB chunks: {format_bytes(done)} / {format_bytes(total)} ({pct:.1f}%)"
                elif phase == "verify":
                    ui_pct = 50.0 + pct * 0.5
                    label = f"Verifying read-back SHA-256: {format_bytes(done)} / {format_bytes(total)} ({pct:.1f}%)"
                else:
                    ui_pct = pct
                    label = f"Dry-Run hashing source image: {format_bytes(done)} / {format_bytes(total)} ({pct:.1f}%)"

                def _upd() -> None:
                    self.progress_var.set(ui_pct)
                    self.progress_label_var.set(label)

                self.root.after(0, _upd)

            def _worker() -> None:
                try:
                    res = flash_image_to_target(src, dst, dry_run=dry, progress_cb=_progress)

                    def _done() -> None:
                        self.busy = False
                        self.progress_var.set(100.0)
                        if dry:
                            msg = (
                                f"Dry-Run complete ({res['throughput_mib_s']} MiB/s) — "
                                f"src_sha256={res['src_sha256'][:20]}..."
                            )
                        elif res["verified"]:
                            msg = (
                                f"Flash & Read-Back SHA-256 VERIFIED ✓ ({res['throughput_mib_s']} MiB/s) — "
                                f"{res['readback_sha256'][:20]}..."
                            )
                        else:
                            msg = "Flash read-back SHA-256 MISMATCH ✗ — Use 1-Click Restore!"
                        self.progress_label_var.set(msg)
                        self._log(msg)
                        if res["ok"]:
                            messagebox.showinfo("WMOS Flasher", msg)
                        else:
                            messagebox.showerror("Verification Failed", msg)

                    self.root.after(0, _done)
                except Exception as exc:
                    def _err() -> None:
                        self.busy = False
                        self.progress_label_var.set(f"Flash failed: {exc}")
                        self._log(f"Flash error: {exc}")
                        messagebox.showerror("Flash Error", str(exc))

                    self.root.after(0, _err)

            threading.Thread(target=_worker, daemon=True).start()

        def _run_restore_gpt(self) -> None:
            if self.busy:
                return
            dst = self._selected_target_path()
            bdir = self.backup_dir_var.get().strip()
            if not dst or not bdir:
                messagebox.showwarning(
                    "Missing Restore Parameters",
                    "Ensure Target Disk and Backup Directory are set in Step 3.",
                )
                return

            confirmed = messagebox.askyesno(
                "Confirm 1-Click GPT/MBR Restore",
                f"Verify SHA-256 integrity of backup in:\n  {bdir}\n\n"
                f"And restore exact primary 1 MiB + backup 32 KiB GPT/MBR onto:\n  {dst}?",
                icon="warning",
            )
            if not confirmed:
                return

            self.busy = True
            self.progress_var.set(25.0)
            self.progress_label_var.set("Verifying backup SHA-256 & restoring GPT/MBR...")
            self._log(f"1-Click Restore started: {bdir} -> {dst}")

            def _worker() -> None:
                ok, detail = restore_disk_metadata_detailed(dst, bdir)

                def _done() -> None:
                    self.busy = False
                    self.progress_var.set(100.0 if ok else 0.0)
                    self.progress_label_var.set(detail)
                    self._log(("RESTORE OK: " if ok else "RESTORE FAILED: ") + detail)
                    if ok:
                        messagebox.showinfo("Restore Complete", detail)
                    else:
                        messagebox.showerror("Restore Aborted / Failed", detail)

                self.root.after(0, _done)

            threading.Thread(target=_worker, daemon=True).start()

    root = tk.Tk()
    WMOSInstallerWizard(root)
    root.mainloop()
    return 0


# ---------------------------------------------------------------------------
# 4. End-to-End Headless Self-Test (--self-test)
# ---------------------------------------------------------------------------

def run_self_test() -> bool:
    """
    Headless CI self-test suite verifying:
      - Zero eager `tkinter` import (headless Linux CI safe)
      - Synthetic 4 MiB disk image creation with valid Protective MBR + Primary & Backup GPT
        (`EFI PART` + real CRC32)
      - `backup_disk_metadata` saves 1 MiB primary + 32 KiB backup with SHA-256 manifest
      - Intentional GPT/MBR corruption detected cleanly
      - Tampered backup artifact rejected by `restore_disk_metadata` before touching disk
      - Genuine `restore_disk_metadata` restores exact byte-for-byte original 4 MiB disk
      - `parse_sha256sums` + `verify_image_sha256` (pass & fail cases)
      - `flash_image_to_target` dry-run & real 1 MiB chunk write + read-back SHA-256 match
    """
    assert sys.modules.get("tkinter") is None, "tkinter must be imported lazily only for --gui"

    with tempfile.TemporaryDirectory(prefix="wmos_installer_gui_selftest_") as tmpdir:
        tmp = pathlib.Path(tmpdir)
        disk_path = str(tmp / "synthetic_4mib_disk.img")
        backup_dir = str(tmp / "gpt_backup_bundle")

        # 1. Create synthetic 4 MiB GPT+MBR disk image
        synth_info = create_synthetic_gpt_disk(disk_path, size_bytes=4 * 1024 * 1024)
        assert synth_info["size_bytes"] == 4 * 1024 * 1024
        original_bytes = pathlib.Path(disk_path).read_bytes()
        original_sha256 = _sha256_bytes(original_bytes)
        assert original_bytes[510:512] == MBR_BOOT_SIGNATURE
        assert original_bytes[512:520] == GPT_SIGNATURE
        assert original_bytes[-512:-504] == GPT_SIGNATURE

        insp_before = inspect_disk_gpt_mbr(disk_path)
        assert insp_before["mbr"]["valid"] is True
        assert insp_before["mbr"]["is_protective_mbr"] is True
        assert insp_before["primary_gpt"]["valid"] is True
        assert insp_before["primary_gpt"]["header_crc_valid"] is True
        assert insp_before["primary_gpt"]["partition_array_crc_valid"] is True
        assert insp_before["backup_gpt"]["valid"] is True
        assert insp_before["backup_gpt"]["header_crc_valid"] is True
        assert len(insp_before["primary_gpt"]["partitions"]) == 2

        # 2. Backup disk metadata (first 1 MiB + last 32 KiB)
        manifest = backup_disk_metadata(disk_path, backup_dir)
        assert pathlib.Path(manifest["manifest_path"]).is_file()
        assert manifest["primary"]["size"] == PRIMARY_METADATA_BYTES
        assert manifest["backup"]["size"] == BACKUP_METADATA_BYTES
        assert manifest["primary"]["sha256"] == _sha256_bytes(original_bytes[:PRIMARY_METADATA_BYTES])
        assert manifest["backup"]["sha256"] == _sha256_bytes(original_bytes[-BACKUP_METADATA_BYTES:])
        assert manifest["inspection"]["primary_gpt_valid"] is True
        assert manifest["inspection"]["backup_gpt_valid"] is True

        # 3. Intentionally corrupt MBR boot signature, primary GPT header, and backup GPT header
        with open(disk_path, "r+b") as f:
            f.seek(510)
            f.write(b"\x00\x00")
            f.seek(512)
            f.write(b"CORRUPT!" * 12)
            f.seek(len(original_bytes) - 512)
            f.write(b"BADGPT!!" * 12)
            _fsync_stream(f)

        corrupted_bytes = pathlib.Path(disk_path).read_bytes()
        assert corrupted_bytes != original_bytes
        insp_corrupt = inspect_disk_gpt_mbr(disk_path)
        assert insp_corrupt["mbr"]["valid"] is False
        assert insp_corrupt["primary_gpt"]["valid"] is False
        assert insp_corrupt["backup_gpt"]["valid"] is False

        # 4. Tamper test: corrupted backup artifact must be rejected without writing to disk
        tampered_dir = tmp / "tampered_backup_bundle"
        shutil.copytree(backup_dir, tampered_dir)
        tampered_primary = tampered_dir / manifest["primary"]["file"]
        t_data = bytearray(tampered_primary.read_bytes())
        t_data[512] ^= 0xFF
        tampered_primary.write_bytes(bytes(t_data))
        assert restore_disk_metadata(disk_path, str(tampered_dir)) is False
        assert pathlib.Path(disk_path).read_bytes() == corrupted_bytes

        # 5. Genuine restore + byte-for-byte & SHA-256 verification
        assert restore_disk_metadata(disk_path, backup_dir) is True
        restored_bytes = pathlib.Path(disk_path).read_bytes()
        assert restored_bytes == original_bytes, "Restored disk must match original byte-for-byte"
        assert _sha256_bytes(restored_bytes) == original_sha256

        insp_after = inspect_disk_gpt_mbr(disk_path)
        assert insp_after["mbr"]["valid"] is True
        assert insp_after["primary_gpt"]["valid"] is True
        assert insp_after["primary_gpt"]["header_crc_valid"] is True
        assert insp_after["backup_gpt"]["valid"] is True
        assert insp_after["backup_gpt"]["header_crc_valid"] is True

        # 6. SHA-256 parser & verifier test (GNU, binary *, BSD formats)
        src_img_path = str(tmp / "wmos_release_test.img")
        # 2.5 MiB payload exercises multiple 1 MiB chunks + final 512 KiB partial chunk
        src_payload = (b"WMOS-IMG-V47-BLOCK-" + bytes(range(237))) * (2560 * 4)
        src_payload = src_payload[: (2 * 1024 * 1024) + (512 * 1024)]
        pathlib.Path(src_img_path).write_bytes(src_payload)
        src_sha256 = _sha256_bytes(src_payload)

        sums_path = str(tmp / "SHA256SUMS.txt")
        pathlib.Path(sums_path).write_text(
            "# WMOS Test Checksums\n"
            f"{src_sha256}  wmos_release_test.img\n"
            f"{original_sha256} *./synthetic_4mib_disk.img\n"
            f"SHA256 (wmos.iso) = {'a' * 64}\n",
            encoding="utf-8",
        )
        parsed = parse_sha256sums(sums_path)
        assert parsed.get("wmos_release_test.img") == src_sha256
        assert parsed.get("synthetic_4mib_disk.img") == original_sha256
        assert parsed.get("wmos.iso") == "a" * 64
        assert verify_image_sha256(src_img_path, src_sha256) is True
        assert verify_image_sha256(src_img_path, "0" * 64) is False

        # 7. Safe block flasher: dry-run check (must NOT modify target)
        flash_target_path = str(tmp / "flash_target_usb.img")
        pathlib.Path(flash_target_path).write_bytes(b"\x5a" * (4 * 1024 * 1024))
        before_dry_sha = _sha256_bytes(pathlib.Path(flash_target_path).read_bytes())

        dry_res = flash_image_to_target(src_img_path, flash_target_path, dry_run=True)
        assert dry_res["ok"] is True
        assert dry_res["dry_run"] is True
        assert dry_res["bytes_written"] == 0
        assert dry_res["src_sha256"] == src_sha256
        assert _sha256_bytes(pathlib.Path(flash_target_path).read_bytes()) == before_dry_sha

        # 8. Safe block flasher: real 1 MiB chunk write + progress callbacks + read-back match
        progress_events: List[Tuple[str, int, int]] = []

        def _track_progress(phase: str, done: int, total: int) -> None:
            progress_events.append((phase, done, total))

        flash_res = flash_image_to_target(
            src_img_path,
            flash_target_path,
            dry_run=False,
            progress_cb=_track_progress,
        )
        assert flash_res["ok"] is True
        assert flash_res["dry_run"] is False
        assert flash_res["verified"] is True
        assert flash_res["bytes_written"] == len(src_payload)
        assert flash_res["src_sha256"] == src_sha256
        assert flash_res["readback_sha256"] == src_sha256
        assert any(p == "write" and d == len(src_payload) for p, d, _ in progress_events)
        assert any(p == "verify" and d == len(src_payload) for p, d, _ in progress_events)

        flashed_prefix = pathlib.Path(flash_target_path).read_bytes()[: len(src_payload)]
        assert flashed_prefix == src_payload

    assert sys.modules.get("tkinter") is None, "tkinter must remain unimported after headless self-test"
    print("WMOS_INSTALLER_GUI_SELFTEST_PASS")
    return True


# ---------------------------------------------------------------------------
# Headless CLI Entrypoint
# ---------------------------------------------------------------------------

def _cli_verify(img_path: str, sums_or_hex: str) -> int:
    if os.path.isfile(sums_or_hex):
        sums_map = parse_sha256sums(sums_or_hex)
        expected = find_expected_sha256(sums_map, img_path)
        if expected is None:
            print(
                f"[wmos-installer] ERROR: No entry matching '{os.path.basename(img_path)}' in {sums_or_hex}",
                file=sys.stderr,
            )
            return 1
    elif _HEX64_RE.match(sums_or_hex.strip()):
        expected = sums_or_hex.strip().lower()
    else:
        print(
            f"[wmos-installer] ERROR: '{sums_or_hex}' is neither an existing SHA256SUMS file nor a 64-char SHA-256 hex digest.",
            file=sys.stderr,
        )
        return 1

    ok = verify_image_sha256(img_path, expected)
    actual = compute_file_sha256(img_path)[0] if os.path.isfile(img_path) else None
    out = {
        "ok": ok,
        "image": os.path.abspath(img_path),
        "expected_sha256": expected,
        "actual_sha256": actual,
    }
    print(json.dumps(out, indent=2))
    return 0 if ok else 1


def _cli_backup(disk_path: str, backup_dir: str) -> int:
    try:
        manifest = backup_disk_metadata(disk_path, backup_dir)
    except Exception as exc:
        print(f"[wmos-installer] BACKUP ERROR: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(manifest, indent=2))
    return 0


def _cli_restore(disk_path: str, backup_dir: str) -> int:
    ok, detail = restore_disk_metadata_detailed(disk_path, backup_dir)
    out = {
        "ok": ok,
        "disk": disk_path,
        "backup_dir": os.path.abspath(backup_dir),
        "detail": detail,
    }
    print(json.dumps(out, indent=2))
    return 0 if ok else 1


def _cli_flash(src_img: str, dst_path: str, dry_run: bool) -> int:
    def _stderr_progress(phase: str, done: int, total: int) -> None:
        pct = (done / total) * 100.0 if total > 0 else 100.0
        print(
            f"[wmos-installer] {phase}: {format_bytes(done)} / {format_bytes(total)} ({pct:.1f}%)",
            file=sys.stderr,
        )

    try:
        res = flash_image_to_target(
            src_img,
            dst_path,
            dry_run=dry_run,
            progress_cb=_stderr_progress,
        )
    except Exception as exc:
        print(f"[wmos-installer] FLASH ERROR: {exc}", file=sys.stderr)
        return 1
    print(json.dumps(res, indent=2))
    return 0 if res.get("ok") else 1


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="wmos_installer_gui.py",
        description=(
            "WMOS Cross-Platform One-Click Graphical USB Flasher & Safe Dual-Boot "
            "GPT/MBR Backup-Restore Assistant (stdlib-only)."
        ),
    )
    parser.add_argument(
        "--gui",
        action="store_true",
        help="Launch the dark-mode 4-step tkinter graphical wizard (lazy tkinter import).",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run headless synthetic 4 MiB GPT/MBR backup/corrupt/restore + flasher self-test.",
    )

    subparsers = parser.add_subparsers(dest="command")

    p_verify = subparsers.add_parser(
        "verify",
        help="Verify image SHA-256 against SHA256SUMS.txt (or a 64-char hex digest).",
    )
    p_verify.add_argument("img_path", help="Path to WMOS image (e.g. wmos.img or wmos.iso)")
    p_verify.add_argument("sums_path", help="Path to SHA256SUMS.txt or expected 64-char hex digest")

    p_backup = subparsers.add_parser(
        "backup",
        help="Backup first 1 MiB (MBR + primary GPT) and last 32 KiB (backup GPT) with SHA-256.",
    )
    p_backup.add_argument("disk", help="Target disk device or raw disk image path")
    p_backup.add_argument("dir", help="Output directory for wmos_gpt_backup.json + .bin bundle")

    p_restore = subparsers.add_parser(
        "restore",
        help="Verify SHA-256 digests and restore saved GPT/MBR metadata onto target disk.",
    )
    p_restore.add_argument("disk", help="Target disk device or raw disk image path")
    p_restore.add_argument("dir", help="Backup directory (or path to wmos_gpt_backup.json)")

    p_flash = subparsers.add_parser(
        "flash",
        help="Stream image in 1 MiB chunks to target with read-back SHA-256 verification.",
    )
    p_flash.add_argument("src", help="Source WMOS image path")
    p_flash.add_argument("dst", help="Destination disk device or raw image path")
    p_flash.add_argument(
        "--dry-run",
        action="store_true",
        help="Hash and validate source without opening or modifying destination.",
    )

    p_inspect = subparsers.add_parser(
        "inspect",
        help="Inspect MBR, Primary GPT, and Backup GPT partition structures on a disk/image.",
    )
    p_inspect.add_argument("disk", help="Disk device or raw image path")

    subparsers.add_parser(
        "list-disks",
        help="List candidate target disks across Windows/Linux/macOS (tags safe USB devices).",
    )

    return parser


def main(argv: Optional[List[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.gui:
        return launch_gui()

    if args.command == "verify":
        return _cli_verify(args.img_path, args.sums_path)
    if args.command == "backup":
        return _cli_backup(args.disk, args.dir)
    if args.command == "restore":
        return _cli_restore(args.disk, args.dir)
    if args.command == "flash":
        return _cli_flash(args.src, args.dst, dry_run=bool(args.dry_run))
    if args.command == "inspect":
        try:
            print(json.dumps(inspect_disk_gpt_mbr(args.disk), indent=2))
            return 0
        except Exception as exc:
            print(f"[wmos-installer] INSPECT ERROR: {exc}", file=sys.stderr)
            return 1
    if args.command == "list-disks":
        print(json.dumps(list_target_disks(), indent=2))
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
