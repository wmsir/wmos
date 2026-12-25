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
import importlib.util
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


WMOS_INSTALLER_VERSION = "78.0.0"
BACKUP_SCHEMA_VERSION = "wmos-gpt-backup-v1"
BACKUP_MANIFEST_NAME = "wmos_gpt_backup.json"
SCRIPT_DIR = pathlib.Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent
DUALBOOT_ASSISTANT_PATH = SCRIPT_DIR / "wmos_dualboot_assistant.py"
USB_FLASH_PS1_PATH = SCRIPT_DIR / "wmos_flash_usb.ps1"
LINUX_CHROME_SCRIPT_PATH = SCRIPT_DIR / "wmos_build_linux_chrome_disk.sh"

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
# Cross-Platform Hardware Compatibility Probe & Wizard Command Builders
# ---------------------------------------------------------------------------

_WIFI_KEYWORDS = (
    "wi-fi",
    "wifi",
    "wireless",
    "wlan",
    "802.11",
    "bluetooth",
    "centrino",
    "ax200",
    "ax201",
    "ax210",
    "ax211",
    "be200",
)


def _split_nic_wifi(entries: List[str]) -> Tuple[List[str], List[str]]:
    wired: List[str] = []
    wifi: List[str] = []
    for raw in entries:
        low = raw.lower()
        if "bluetooth" in low:
            continue
        if any(k in low for k in _WIFI_KEYWORDS):
            wifi.append(raw)
        else:
            wired.append(raw)
    return wired, wifi


def probe_host_hardware(include_disks: bool = True) -> Dict[str, Any]:
    """
    Probe host PC hardware readiness (CPU, VT-x/AMD-V, RAM, UEFI/Secure Boot,
    GPUs, wired NICs, Wi-Fi adapters, and target disks) using stdlib only.
    Never raises on restricted/headless environments.
    """
    sys_name = platform.system()
    sys_low = sys_name.lower()
    arch = platform.machine() or "unknown"
    cpu_model = platform.processor() or "Unknown CPU"
    cpu_cores = os.cpu_count() or 1
    hw_virt = "Unknown"
    ram_bytes = 0
    uefi_boot: Any = "Unknown"
    secure_boot: Any = "Unknown"
    gpus: List[str] = []
    nics: List[str] = []
    wifi: List[str] = []
    notes: List[str] = []

    if sys_low == "windows":
        ps_script = (
            "$ErrorActionPreference='SilentlyContinue';"
            "$cpu = Get-CimInstance Win32_Processor | Select-Object -First 1 Name,NumberOfLogicalProcessors,VirtualizationFirmwareEnabled;"
            "$cs = Get-CimInstance Win32_ComputerSystem | Select-Object -First 1 TotalPhysicalMemory;"
            "$gpus = @(Get-CimInstance Win32_VideoController | ForEach-Object { \"$($_.Name) [$($_.PNPDeviceID)]\".Trim() });"
            "$nics = @(Get-CimInstance Win32_NetworkAdapter | Where-Object { $_.PhysicalAdapter -eq $true } | ForEach-Object { \"$($_.Name) [$($_.PNPDeviceID)]\".Trim() });"
            "$sb = 'unknown'; $uefi = 'unknown';"
            "try { $v = Confirm-SecureBootUEFI -ErrorAction Stop; $sb = [bool]$v; $uefi = $true } "
            "catch { if ($_.Exception.Message -match 'not supported on this platform') { $uefi = $false; $sb = $false } };"
            "if ($uefi -eq 'unknown' -and $env:firmware_type) { $uefi = ($env:firmware_type -eq 'UEFI') };"
            "[PSCustomObject]@{cpu_name=$cpu.Name;cpu_cores=$cpu.NumberOfLogicalProcessors;"
            "virt=$cpu.VirtualizationFirmwareEnabled;ram_bytes=$cs.TotalPhysicalMemory;"
            "gpus=$gpus;nics=$nics;secure_boot=$sb;uefi=$uefi} | ConvertTo-Json -Compress -Depth 3"
        )
        try:
            proc = subprocess.run(
                ["powershell", "-NoProfile", "-Command", ps_script],
                capture_output=True,
                text=True,
                timeout=8,
                check=False,
            )
            if proc.returncode == 0 and proc.stdout.strip():
                data = json.loads(proc.stdout.strip())
                if data.get("cpu_name"):
                    cpu_model = str(data["cpu_name"]).strip()
                if data.get("cpu_cores"):
                    cpu_cores = max(1, int(data["cpu_cores"]))
                virt_flag = data.get("virt")
                if virt_flag is True:
                    hw_virt = "VT-x/AMD-V Enabled"
                elif virt_flag is False:
                    hw_virt = "Disabled in BIOS/UEFI"
                if data.get("ram_bytes"):
                    ram_bytes = max(0, int(data["ram_bytes"]))
                if isinstance(data.get("uefi"), bool):
                    uefi_boot = data["uefi"]
                if isinstance(data.get("secure_boot"), bool):
                    secure_boot = data["secure_boot"]
                raw_gpus = data.get("gpus") or []
                if isinstance(raw_gpus, str):
                    raw_gpus = [raw_gpus]
                gpus = [str(g) for g in raw_gpus if str(g).strip()]
                raw_nics = data.get("nics") or []
                if isinstance(raw_nics, str):
                    raw_nics = [raw_nics]
                nics, wifi = _split_nic_wifi([str(n) for n in raw_nics if str(n).strip()])
        except (OSError, subprocess.SubprocessError, ValueError):
            notes.append("PowerShell WMI probe partially unavailable; using fallback CPU info.")

    elif sys_low == "linux":
        try:
            cpuinfo = pathlib.Path("/proc/cpuinfo").read_text(encoding="utf-8", errors="replace")
            flags_seen = ""
            for line in cpuinfo.splitlines():
                if ":" not in line:
                    continue
                k, v = [p.strip() for p in line.split(":", 1)]
                if k == "model name" and cpu_model in ("", "Unknown CPU", platform.processor()):
                    cpu_model = v
                elif k == "flags" and not flags_seen:
                    flags_seen = v
            flag_set = set(flags_seen.split())
            if "vmx" in flag_set:
                hw_virt = "Intel VT-x (vmx)"
            elif "svm" in flag_set:
                hw_virt = "AMD-V (svm)"
            elif "hypervisor" in flag_set:
                hw_virt = "Hypervisor Guest"
        except OSError:
            pass

        try:
            meminfo = pathlib.Path("/proc/meminfo").read_text(encoding="utf-8", errors="replace")
            for line in meminfo.splitlines():
                if line.startswith("MemTotal:"):
                    parts = line.split()
                    if len(parts) >= 2:
                        ram_bytes = int(parts[1]) * 1024
                    break
        except (OSError, ValueError):
            pass

        efi_dir = pathlib.Path("/sys/firmware/efi")
        uefi_boot = efi_dir.is_dir()
        if uefi_boot:
            efivars = efi_dir / "efivars"
            sb_files = list(efivars.glob("SecureBoot-*")) if efivars.is_dir() else []
            if sb_files:
                try:
                    raw = sb_files[0].read_bytes()
                    if len(raw) >= 5:
                        secure_boot = raw[4] == 1
                except OSError:
                    pass

        if shutil.which("lspci"):
            try:
                proc = subprocess.run(
                    ["lspci", "-nn"],
                    capture_output=True,
                    text=True,
                    timeout=5,
                    check=False,
                )
                if proc.returncode == 0:
                    raw_net: List[str] = []
                    for line in proc.stdout.splitlines():
                        low = line.lower()
                        if "vga compatible controller" in low or "3d controller" in low or "display controller" in low:
                            gpus.append(line.strip())
                        elif "ethernet controller" in low:
                            nics.append(line.strip())
                        elif "network controller" in low:
                            raw_net.append(line.strip())
                    w_extra, wifi = _split_nic_wifi(raw_net)
                    nics.extend(w_extra)
            except (OSError, subprocess.SubprocessError):
                pass

    elif sys_low == "darwin":
        try:
            proc = subprocess.run(
                ["sysctl", "-n", "machdep.cpu.brand_string", "hw.ncpu", "hw.memsize"],
                capture_output=True,
                text=True,
                timeout=5,
                check=False,
            )
            if proc.returncode == 0:
                lines = [ln.strip() for ln in proc.stdout.splitlines() if ln.strip()]
                if len(lines) >= 1:
                    cpu_model = lines[0]
                if len(lines) >= 2 and lines[1].isdigit():
                    cpu_cores = max(1, int(lines[1]))
                if len(lines) >= 3 and lines[2].isdigit():
                    ram_bytes = int(lines[2])
        except (OSError, subprocess.SubprocessError, ValueError):
            pass
        try:
            feat = subprocess.run(
                ["sysctl", "-n", "machdep.cpu.features"],
                capture_output=True,
                text=True,
                timeout=4,
                check=False,
            )
            if feat.returncode == 0 and "VMX" in feat.stdout.upper():
                hw_virt = "Intel VT-x (VMX)"
            elif "arm" in arch.lower():
                hw_virt = "Apple Hypervisor.framework (ARM64)"
        except (OSError, subprocess.SubprocessError):
            pass
        uefi_boot = "x86_64" in arch.lower()
        secure_boot = "Apple Secure Boot" if "arm" in arch.lower() else "Unknown"

    disks = list_target_disks() if include_disks else []

    if secure_boot is True:
        notes.append("Secure Boot is ENABLED; disable it in BIOS/UEFI or enroll WMOS MOK before booting.")
    if wifi:
        notes.append("Wi-Fi adapter detected; bare-metal WMOS recommends wired RJ45 Ethernet.")

    checks = [
        cpu_cores >= 2,
        ram_bytes == 0 or ram_bytes >= 512 * 1024 * 1024,
        uefi_boot is not False,
        secure_boot is not True,
        len(disks) > 0 if include_disks else True,
        len(nics) > 0 or not (shutil.which("lspci") or sys_low == "windows"),
    ]
    passed = sum(1 for c in checks if c)
    return {
        "platform": sys_name,
        "arch": arch,
        "cpu_model": cpu_model,
        "cpu_cores": cpu_cores,
        "hw_virt": hw_virt,
        "ram_total_bytes": ram_bytes,
        "ram_total_human": format_bytes(ram_bytes) if ram_bytes > 0 else "Unknown",
        "uefi_boot": uefi_boot,
        "secure_boot": secure_boot,
        "gpus": gpus,
        "nics": nics,
        "wifi": wifi,
        "disks": disks,
        "compatibility_score": f"{passed}/{len(checks)}",
        "notes": notes,
    }


def build_usb_flash_command(
    image_path: str,
    target_device: str,
    sums_path: str = "",
    system: Optional[str] = None,
) -> Dict[str, Any]:
    """Build a safe preview/launch command for flashing a WMOS image onto a removable USB drive."""
    sys_low = (system or platform.system()).lower()
    img = image_path.strip() or "wmos.img"
    dev = target_device.strip()

    if sys_low == "windows":
        m = re.search(r"PhysicalDrive(\d+)", dev, re.IGNORECASE)
        argv = [
            "powershell",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            str(USB_FLASH_PS1_PATH),
            "-ImagePath",
            img,
        ]
        if m:
            argv.extend(["-DiskNumber", m.group(1)])
        cmd = " ".join(f'"{a}"' if " " in a else a for a in argv)
        note = "Auto-verifies sibling SHA256SUMS.txt and GPT signature; requires Administrator UAC."
        if sums_path.strip():
            note += f" (SHA256SUMS: {sums_path.strip()})"
        return {
            "system": "Windows",
            "command": cmd,
            "argv": argv,
            "requires_elevation": True,
            "note": note,
        }

    if sys_low == "darwin":
        out_dev = dev or "/dev/rdiskN"
        base_disk = out_dev.replace("/dev/r", "/dev/")
        cmd = (
            f'diskutil unmountDisk "{base_disk}" && '
            f'sudo dd if="{img}" of="{out_dev}" bs=4m status=progress && sync'
        )
        return {
            "system": "macOS",
            "command": cmd,
            "argv": ["sh", "-c", cmd],
            "requires_elevation": True,
            "note": "Double-check disk identifier via `diskutil list external` before running dd.",
        }

    out_dev = dev or "/dev/sdX"
    cmd = f'sudo dd if="{img}" of="{out_dev}" bs=4M status=progress conv=fsync'
    return {
        "system": "Linux",
        "command": cmd,
        "argv": ["dd", f"if={img}", f"of={out_dev}", "bs=4M", "status=progress", "conv=fsync"],
        "requires_elevation": True,
        "note": "Unmount mounted partitions on target USB drive before writing.",
    }


def load_dualboot_assistant_status() -> Dict[str, Any]:
    """Verify integration bridge to `tools/wmos_dualboot_assistant.py` (stdlib-only import)."""
    if not DUALBOOT_ASSISTANT_PATH.is_file():
        return {
            "available": False,
            "path": str(DUALBOOT_ASSISTANT_PATH),
            "functions": [],
            "error": "wmos_dualboot_assistant.py not found",
        }
    required = ("analyze_disk", "plan_dualboot_shrink", "apply_plan", "uninstall_and_restore")
    try:
        spec = importlib.util.spec_from_file_location(
            "wmos_dualboot_assistant_bridge",
            str(DUALBOOT_ASSISTANT_PATH),
        )
        if spec is None or spec.loader is None:
            raise ImportError("Failed to create module spec")
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        present = [fn for fn in required if callable(getattr(mod, fn, None))]
        return {
            "available": len(present) == len(required),
            "path": str(DUALBOOT_ASSISTANT_PATH),
            "functions": present,
            "schema": getattr(mod, "ROLLBACK_SCHEMA_VERSION", ""),
            "error": None if len(present) == len(required) else "Missing expected functions",
        }
    except Exception as exc:
        return {
            "available": False,
            "path": str(DUALBOOT_ASSISTANT_PATH),
            "functions": [],
            "error": str(exc),
        }


def build_dualboot_command(
    action: str,
    disk_path: str,
    backup_dir: str = "",
    wmos_mib: int = 2048,
) -> str:
    """Build exact CLI invocation for `wmos_dualboot_assistant.py` or rollback restore."""
    py = "python3" if os.name != "nt" else "python"
    script = str(DUALBOOT_ASSISTANT_PATH)
    disk = disk_path.strip() or "<disk_or_img>"
    bdir = backup_dir.strip() or "<backup_dir>"
    size_mib = max(64, int(wmos_mib))

    if action == "analyze":
        return f'{py} "{script}" analyze "{disk}"'
    if action == "plan":
        return f'{py} "{script}" plan "{disk}" --wmos-mib {size_mib}'
    if action == "apply":
        return f'{py} "{script}" apply "{disk}" --backup-dir "{bdir}" --wmos-mib {size_mib}'
    if action == "uninstall":
        return f'{py} "{script}" uninstall "{disk}" --backup-dir "{bdir}"'
    if action == "restore-gpt":
        return f'{py} "{pathlib.Path(__file__).resolve()}" restore "{disk}" "{bdir}"'
    raise ValueError(f"Unsupported dual-boot action: {action}")


def build_linux_chrome_command(
    mode: str = "alpine-chromium",
    out_dir: str = "dist/wmos-linux-chrome",
    width: int = 1024,
    height: int = 768,
    rootfs_mb: Optional[int] = None,
    kernel_path: str = "",
) -> Dict[str, Any]:
    """Validate parameters and build a command invoking `tools/wmos_build_linux_chrome_disk.sh`."""
    if mode not in ("dry-run", "alpine-chromium", "debian-chrome"):
        raise ValueError(f"Unsupported mode: {mode}")
    w = max(320, int(width))
    h = max(240, int(height))
    out = out_dir.strip() or "dist/wmos-linux-chrome"

    argv = [
        "bash",
        str(LINUX_CHROME_SCRIPT_PATH),
        "--mode",
        mode,
        "--out-dir",
        out,
        "--width",
        str(w),
        "--height",
        str(h),
    ]
    if rootfs_mb is not None and int(rootfs_mb) > 0:
        argv.extend(["--rootfs-mb", str(int(rootfs_mb))])
    if kernel_path.strip():
        argv.extend(["--kernel", kernel_path.strip()])

    cmd = " ".join(f'"{a}"' if " " in a else a for a in argv)
    return {
        "script_exists": LINUX_CHROME_SCRIPT_PATH.is_file(),
        "script_path": str(LINUX_CHROME_SCRIPT_PATH),
        "mode": mode,
        "argv": argv,
        "command": cmd,
    }


# ---------------------------------------------------------------------------
# 3. Cross-Platform Apple-Inspired Dark-Mode 4-Tab Graphical Wizard (--gui)
#    `tkinter` is imported LAZILY inside `launch_gui()` only!
# ---------------------------------------------------------------------------

def launch_gui(
    initial_image: str = "",
    initial_sums: str = "",
    initial_target: str = "",
    initial_backup_dir: str = "",
) -> int:
    """Launch the dark macOS-inspired 4-tab tkinter WMOS v78.0.0 Installation Wizard."""
    try:
        import tkinter as tk
        from tkinter import filedialog, messagebox, ttk
    except ImportError as exc:
        print(
            f"[wmos-installer] GUI mode requires tkinter (not available in this environment): {exc}",
            file=sys.stderr,
        )
        return 1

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
            self.root.title(f"WMOS v{WMOS_INSTALLER_VERSION} Installation Wizard & Dual-Boot Studio")
            self.root.geometry("980x760")
            self.root.minsize(860, 660)
            self.root.configure(bg=PALETTE["bg"])

            self.busy = False
            self.verified_ok = False
            self.backup_done = False
            self.detected_disks: List[Dict[str, Any]] = []

            self.image_path_var = tk.StringVar(value=initial_image)
            self.sums_path_var = tk.StringVar(value=initial_sums)
            self.expected_sha_var = tk.StringVar(value="")
            self.actual_sha_var = tk.StringVar(value="Not computed yet")
            self.verify_status_var = tk.StringVar(value="Pending verification")
            self.image_meta_var = tk.StringVar(value="Select a WMOS wmos.img or wmos.iso artifact.")

            self.target_disk_var = tk.StringVar(value=initial_target)
            default_bdir = initial_backup_dir or os.path.join(
                os.path.expanduser("~"), "wmos_gpt_backups"
            )
            self.backup_dir_var = tk.StringVar(value=default_bdir)
            self.backup_status_var = tk.StringVar(value="No backup created in this session")
            self.wmos_mib_var = tk.StringVar(value="2048")
            self.dry_run_var = tk.BooleanVar(value=True)
            self.progress_var = tk.DoubleVar(value=0.0)
            self.progress_label_var = tk.StringVar(value="Idle — Ready")
            self.usb_cmd_var = tk.StringVar(value="")
            self.dualboot_cmd_var = tk.StringVar(value="")

            self.chrome_mode_var = tk.StringVar(value="dry-run")
            self.chrome_out_var = tk.StringVar(value=str(REPO_ROOT / "dist" / "wmos-linux-chrome"))
            self.chrome_width_var = tk.StringVar(value="1024")
            self.chrome_height_var = tk.StringVar(value="768")
            self.chrome_rootfs_mb_var = tk.StringVar(value="")
            self.chrome_kernel_var = tk.StringVar(value="")
            self.chrome_cmd_var = tk.StringVar(value="")

            self._configure_styles()
            self._build_layout()
            self._update_usb_cmd_preview()
            self._update_dualboot_cmd_preview("plan")
            self._update_chrome_cmd_preview()
            self._refresh_hw_probe_async()
            self._refresh_disks_async()

        def _configure_styles(self) -> None:
            style = ttk.Style(self.root)
            try:
                style.theme_use("clam")
            except tk.TclError:
                pass
            style.configure("Dark.TNotebook", background=PALETTE["bg"], borderwidth=0)
            style.configure(
                "Dark.TNotebook.Tab",
                background=PALETTE["card"],
                foreground=PALETTE["text_sec"],
                padding=(14, 9),
                font=(ui_font, 10, "bold"),
            )
            style.map(
                "Dark.TNotebook.Tab",
                background=[("selected", PALETTE["accent"])],
                foreground=[("selected", PALETTE["text"])],
            )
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
            padx: int = 14,
            pady: int = 7,
            bold: bool = False,
        ) -> Any:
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
                font=(ui_font, 10, "bold" if bold else "normal"),
            )

        def _make_card(self, parent: Any) -> Any:
            return tk.Frame(
                parent,
                bg=PALETTE["card"],
                padx=18,
                pady=16,
                highlightthickness=1,
                highlightbackground=PALETTE["border"],
            )

        def _make_textbox(self, parent: Any, height: int = 8) -> Any:
            return tk.Text(
                parent,
                height=height,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                bd=0,
                padx=12,
                pady=9,
                font=(mono_font, 9),
                state="disabled",
            )

        def _set_textbox(self, widget: Any, text: str) -> None:
            def _update() -> None:
                widget.configure(state="normal")
                widget.delete("1.0", "end")
                widget.insert("1.0", text)
                widget.configure(state="disabled")

            self.root.after(0, _update)

        def _build_layout(self) -> None:
            header = tk.Frame(self.root, bg=PALETTE["bg"], padx=22, pady=14)
            header.pack(fill="x")
            title_row = tk.Frame(header, bg=PALETTE["bg"])
            title_row.pack(fill="x")
            tk.Label(
                title_row,
                text="WMOS 一键安装向导 & 双系统工具箱",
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
                text="硬件体检 • U 盘安全写入与 SHA-256 校验 • 无损双系统 GPT/ESP 备份回滚 • 离线 Linux Chrome MicroVM 构建",
                bg=PALETTE["bg"],
                fg=PALETTE["text_sec"],
                font=(ui_font, 10),
            ).pack(anchor="w", pady=(4, 0))

            notebook_wrap = tk.Frame(self.root, bg=PALETTE["bg"], padx=22, pady=4)
            notebook_wrap.pack(fill="both", expand=True)
            self.notebook = ttk.Notebook(notebook_wrap, style="Dark.TNotebook")
            self.notebook.pack(fill="both", expand=True)

            tab1 = tk.Frame(self.notebook, bg=PALETTE["bg"], pady=10)
            tab2 = tk.Frame(self.notebook, bg=PALETTE["bg"], pady=10)
            tab3 = tk.Frame(self.notebook, bg=PALETTE["bg"], pady=10)
            tab4 = tk.Frame(self.notebook, bg=PALETTE["bg"], pady=10)
            self._build_tab1_hwprobe(tab1)
            self._build_tab2_usb_flash(tab2)
            self._build_tab3_dualboot(tab3)
            self._build_tab4_linux_chrome(tab4)

            self.notebook.add(tab1, text="1. 本机硬件兼容性体检")
            self.notebook.add(tab2, text="2. 一键制作启动 U 盘")
            self.notebook.add(tab3, text="3. 无损双系统安装 & 一键回滚")
            self.notebook.add(tab4, text="4. 离线 Linux Chrome MicroVM 镜像向导")

            console_frame = tk.Frame(self.root, bg=PALETTE["bg"], padx=22, pady=(4, 14))
            console_frame.pack(fill="x", side="bottom")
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

        def _build_tab1_hwprobe(self, parent: Any) -> None:
            card = self._make_card(parent)
            card.pack(fill="both", expand=True)
            top = tk.Frame(card, bg=PALETTE["card"])
            top.pack(fill="x", pady=(0, 10))
            tk.Label(
                top,
                text="本机硬件兼容性体检 (CPU / VT-x / AMD-V / RAM / UEFI / Disks / GPU / NIC)",
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                font=(ui_font, 13, "bold"),
            ).pack(side="left")
            self._make_button(
                top,
                "重新体检",
                self._refresh_hw_probe_async,
                bg=PALETTE["accent"],
                active_bg=PALETTE["accent_hover"],
                bold=True,
            ).pack(side="right")

            self.hw_report_text = self._make_textbox(card, height=18)
            self.hw_report_text.pack(fill="both", expand=True)

        def _build_tab2_usb_flash(self, parent: Any) -> None:
            card = self._make_card(parent)
            card.pack(fill="both", expand=True)

            tk.Label(
                card,
                text="镜像文件 (wmos.img / wmos.iso) 与 SHA256SUMS.txt 校验",
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                font=(ui_font, 12, "bold"),
            ).pack(anchor="w")
            row_img = tk.Frame(card, bg=PALETTE["card"])
            row_img.pack(fill="x", pady=(6, 6))
            tk.Entry(
                row_img,
                textvariable=self.image_path_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                font=(mono_font, 10),
            ).pack(side="left", fill="x", expand=True, ipady=6, padx=(0, 8))
            self._make_button(
                row_img,
                "选择镜像...",
                self._browse_image,
                bg=PALETTE["accent"],
                active_bg=PALETTE["accent_hover"],
                bold=True,
            ).pack(side="left")

            row_sha = tk.Frame(card, bg=PALETTE["card"])
            row_sha.pack(fill="x", pady=(0, 6))
            tk.Entry(
                row_sha,
                textvariable=self.sums_path_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                font=(mono_font, 9),
            ).pack(side="left", fill="x", expand=True, ipady=5, padx=(0, 8))
            self._make_button(row_sha, "SHA256SUMS...", self._browse_sums, padx=10, pady=5).pack(side="left", padx=(0, 6))
            self._make_button(row_sha, "校验 SHA-256", self._run_verify_sha256, padx=10, pady=5).pack(side="left")

            meta_row = tk.Frame(card, bg=PALETTE["card"])
            meta_row.pack(fill="x", pady=(2, 10))
            tk.Label(meta_row, textvariable=self.image_meta_var, bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(mono_font, 9)).pack(side="left")
            self.verify_badge = tk.Label(meta_row, textvariable=self.verify_status_var, bg=PALETTE["card"], fg=PALETTE["warning"], font=(ui_font, 9, "bold"))
            self.verify_badge.pack(side="right")

            tk.Label(
                card,
                text="目标可移动 USB U 盘 (已标记 [SAFE USB]):",
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                font=(ui_font, 11, "bold"),
            ).pack(anchor="w")
            row_disk = tk.Frame(card, bg=PALETTE["card"])
            row_disk.pack(fill="x", pady=(6, 8))
            self.disk_combo = ttk.Combobox(
                row_disk,
                textvariable=self.target_disk_var,
                style="Dark.TCombobox",
                font=(mono_font, 9),
            )
            self.disk_combo.pack(side="left", fill="x", expand=True, ipady=5, padx=(0, 8))
            self._make_button(row_disk, "刷新磁盘", self._refresh_disks_async, padx=10, pady=5).pack(side="left", padx=(0, 6))
            self._make_button(row_disk, "选择 .img", self._browse_target_file, padx=10, pady=5).pack(side="left")

            tk.Checkbutton(
                card,
                text="Dry-Run 演练模式（仅计算哈希并校验，不改动目标磁盘）",
                variable=self.dry_run_var,
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                selectcolor=PALETTE["surface"],
                activebackground=PALETTE["card"],
                activeforeground=PALETTE["text"],
                font=(ui_font, 9),
            ).pack(anchor="w", pady=(0, 6))

            tk.Label(card, text="系统原生写入命令预览 (wmos_flash_usb.ps1 / dd):", bg=PALETTE["card"], fg=PALETTE["text_muted"], font=(ui_font, 8, "bold")).pack(anchor="w")
            tk.Entry(
                card,
                textvariable=self.usb_cmd_var,
                bg=PALETTE["console_bg"],
                fg="#7DD3FC",
                relief="flat",
                font=(mono_font, 9),
            ).pack(fill="x", ipady=6, pady=(4, 10))

            act_row = tk.Frame(card, bg=PALETTE["card"])
            act_row.pack(fill="x", pady=(0, 10))
            self._make_button(
                act_row,
                "内置 1 MiB 对齐校验写入",
                self._run_flash,
                bg=PALETTE["accent"],
                active_bg=PALETTE["accent_hover"],
                bold=True,
            ).pack(side="left", padx=(0, 8))
            self._make_button(
                act_row,
                "启动外部刷盘脚本 (wmos_flash_usb.ps1 / dd)",
                self._launch_external_usb_flasher,
            ).pack(side="left")

            ttk.Progressbar(
                card,
                orient="horizontal",
                mode="determinate",
                maximum=100.0,
                variable=self.progress_var,
                style="Dark.Horizontal.TProgressbar",
            ).pack(fill="x", pady=(0, 6))
            tk.Label(card, textvariable=self.progress_label_var, bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(mono_font, 9)).pack(anchor="w")

        def _build_tab3_dualboot(self, parent: Any) -> None:
            card = self._make_card(parent)
            card.pack(fill="both", expand=True)
            bridge = load_dualboot_assistant_status()
            bridge_txt = f"已连接 ({bridge['path']})" if bridge["available"] else f"不可用 ({bridge.get('error')})"
            tk.Label(
                card,
                text=f"无损双系统安装 & 一键回滚 — wmos_dualboot_assistant.py: {bridge_txt}",
                bg=PALETTE["card"],
                fg=PALETTE["success"] if bridge["available"] else PALETTE["warning"],
                font=(ui_font, 10, "bold"),
            ).pack(anchor="w", pady=(0, 10))

            row_b = tk.Frame(card, bg=PALETTE["card"])
            row_b.pack(fill="x", pady=(0, 8))
            tk.Label(row_b, text="备份目录:", bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(ui_font, 9)).pack(side="left", padx=(0, 6))
            tk.Entry(
                row_b,
                textvariable=self.backup_dir_var,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                font=(mono_font, 9),
            ).pack(side="left", fill="x", expand=True, ipady=5, padx=(0, 8))
            self._make_button(row_b, "选择目录...", self._browse_backup_dir, padx=10, pady=5).pack(side="left", padx=(0, 10))
            tk.Label(row_b, text="WMOS MiB:", bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(ui_font, 9)).pack(side="left", padx=(0, 4))
            tk.Entry(
                row_b,
                textvariable=self.wmos_mib_var,
                width=7,
                bg=PALETTE["surface"],
                fg=PALETTE["text"],
                insertbackground=PALETTE["text"],
                relief="flat",
                font=(mono_font, 9),
            ).pack(side="left", ipady=5)

            btn_row = tk.Frame(card, bg=PALETTE["card"])
            btn_row.pack(fill="x", pady=(0, 8))
            self._make_button(btn_row, "预览 GPT/ESP 布局", self._run_inspect_target).pack(side="left", padx=(0, 6))
            self._make_button(
                btn_row,
                "备份 GPT/ESP/BCD",
                self._run_backup_gpt,
                bg=PALETTE["success"],
                fg="#0A0A0C",
                active_bg="#5CE07D",
                bold=True,
            ).pack(side="left", padx=(0, 6))
            self._make_button(btn_row, "生成安装命令", lambda: self._update_dualboot_cmd_preview("apply")).pack(side="left", padx=(0, 6))
            self._make_button(btn_row, "生成回滚命令", lambda: self._update_dualboot_cmd_preview("uninstall")).pack(side="left", padx=(0, 6))
            self._make_button(
                btn_row,
                "一键恢复 GPT/MBR",
                self._run_restore_gpt,
                bg=PALETTE["danger"],
                active_bg="#FF6961",
                bold=True,
            ).pack(side="right")

            self.backup_badge = tk.Label(card, textvariable=self.backup_status_var, bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(ui_font, 9, "bold"))
            self.backup_badge.pack(anchor="w", pady=(0, 4))

            tk.Entry(
                card,
                textvariable=self.dualboot_cmd_var,
                bg=PALETTE["console_bg"],
                fg="#7DD3FC",
                relief="flat",
                font=(mono_font, 9),
            ).pack(fill="x", ipady=6, pady=(0, 8))

            self.disk_inspect_text = self._make_textbox(card, height=11)
            self.disk_inspect_text.pack(fill="both", expand=True)

        def _build_tab4_linux_chrome(self, parent: Any) -> None:
            card = self._make_card(parent)
            card.pack(fill="both", expand=True)
            tk.Label(
                card,
                text="离线 Linux Chrome MicroVM 镜像构建向导 (wmos_build_linux_chrome_disk.sh)",
                bg=PALETTE["card"],
                fg=PALETTE["text"],
                font=(ui_font, 13, "bold"),
            ).pack(anchor="w", pady=(0, 10))

            form = tk.Frame(card, bg=PALETTE["card"])
            form.pack(fill="x", pady=(0, 8))
            tk.Label(form, text="构建模式:", bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(ui_font, 9)).grid(row=0, column=0, sticky="w", pady=4)
            mode_combo = ttk.Combobox(
                form,
                textvariable=self.chrome_mode_var,
                values=("dry-run", "alpine-chromium", "debian-chrome"),
                state="readonly",
                style="Dark.TCombobox",
                width=20,
            )
            mode_combo.grid(row=0, column=1, sticky="w", padx=8, pady=4)
            mode_combo.bind("<<ComboboxSelected>>", lambda _e: self._update_chrome_cmd_preview())

            tk.Label(form, text="输出目录:", bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(ui_font, 9)).grid(row=1, column=0, sticky="w", pady=4)
            tk.Entry(form, textvariable=self.chrome_out_var, bg=PALETTE["surface"], fg=PALETTE["text"], relief="flat", font=(mono_font, 9), width=54).grid(row=1, column=1, columnspan=3, sticky="we", padx=8, pady=4, ipady=4)

            tk.Label(form, text="分辨率 (W×H):", bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(ui_font, 9)).grid(row=2, column=0, sticky="w", pady=4)
            tk.Entry(form, textvariable=self.chrome_width_var, bg=PALETTE["surface"], fg=PALETTE["text"], relief="flat", font=(mono_font, 9), width=8).grid(row=2, column=1, sticky="w", padx=(8, 4), pady=4, ipady=4)
            tk.Entry(form, textvariable=self.chrome_height_var, bg=PALETTE["surface"], fg=PALETTE["text"], relief="flat", font=(mono_font, 9), width=8).grid(row=2, column=2, sticky="w", padx=4, pady=4, ipady=4)
            tk.Label(form, text="Rootfs MB (可选):", bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(ui_font, 9)).grid(row=2, column=3, sticky="e", padx=4)
            tk.Entry(form, textvariable=self.chrome_rootfs_mb_var, bg=PALETTE["surface"], fg=PALETTE["text"], relief="flat", font=(mono_font, 9), width=8).grid(row=2, column=4, sticky="w", padx=4, pady=4, ipady=4)

            tk.Label(form, text="本地 bzImage (可选):", bg=PALETTE["card"], fg=PALETTE["text_sec"], font=(ui_font, 9)).grid(row=3, column=0, sticky="w", pady=4)
            tk.Entry(form, textvariable=self.chrome_kernel_var, bg=PALETTE["surface"], fg=PALETTE["text"], relief="flat", font=(mono_font, 9), width=54).grid(row=3, column=1, columnspan=3, sticky="we", padx=8, pady=4, ipady=4)
            form.columnconfigure(1, weight=1)

            tk.Label(card, text="预览命令:", bg=PALETTE["card"], fg=PALETTE["text_muted"], font=(ui_font, 8, "bold")).pack(anchor="w", pady=(8, 2))
            tk.Entry(card, textvariable=self.chrome_cmd_var, bg=PALETTE["console_bg"], fg="#7DD3FC", relief="flat", font=(mono_font, 9)).pack(fill="x", ipady=6, pady=(0, 10))

            row_act = tk.Frame(card, bg=PALETTE["card"])
            row_act.pack(fill="x", pady=(0, 10))
            self._make_button(row_act, "刷新命令预览", self._update_chrome_cmd_preview).pack(side="left", padx=(0, 8))
            self._make_button(
                row_act,
                "执行构建 / Dry-Run",
                self._run_linux_chrome_build,
                bg=PALETTE["accent"],
                active_bg=PALETTE["accent_hover"],
                bold=True,
            ).pack(side="left")

            self.chrome_output_text = self._make_textbox(card, height=9)
            self.chrome_output_text.pack(fill="both", expand=True)

        def _log(self, message: str) -> None:
            ts = datetime.datetime.now().strftime("%H:%M:%S")
            line = f"[{ts}] {message}\n"

            def _append() -> None:
                self.log_text.configure(state="normal")
                self.log_text.insert("end", line)
                self.log_text.see("end")
                self.log_text.configure(state="disabled")

            self.root.after(0, _append)

        def _selected_target_path(self) -> str:
            raw = self.target_disk_var.get().strip()
            return raw.split(" | ", 1)[0].strip() if " | " in raw else raw

        def _update_usb_cmd_preview(self) -> None:
            info = build_usb_flash_command(
                self.image_path_var.get(),
                self._selected_target_path(),
                self.sums_path_var.get(),
            )
            self.usb_cmd_var.set(info["command"])

        def _update_dualboot_cmd_preview(self, action: str) -> None:
            try:
                mib = int(self.wmos_mib_var.get().strip() or "2048")
            except ValueError:
                mib = 2048
            cmd = build_dualboot_command(
                action,
                self._selected_target_path(),
                self.backup_dir_var.get(),
                wmos_mib=mib,
            )
            self.dualboot_cmd_var.set(cmd)
            self._log(f"Dual-boot command ({action}): {cmd}")

        def _update_chrome_cmd_preview(self) -> None:
            try:
                w = int(self.chrome_width_var.get().strip() or "1024")
                h = int(self.chrome_height_var.get().strip() or "768")
                rmb_raw = self.chrome_rootfs_mb_var.get().strip()
                rmb = int(rmb_raw) if rmb_raw else None
                info = build_linux_chrome_command(
                    mode=self.chrome_mode_var.get().strip() or "dry-run",
                    out_dir=self.chrome_out_var.get(),
                    width=w,
                    height=h,
                    rootfs_mb=rmb,
                    kernel_path=self.chrome_kernel_var.get(),
                )
                self.chrome_cmd_var.set(info["command"])
            except ValueError as exc:
                self.chrome_cmd_var.set(f"Invalid option: {exc}")

        def _refresh_hw_probe_async(self) -> None:
            self._set_textbox(self.hw_report_text, "正在扫描本机硬件配置...")

            def _worker() -> None:
                rep = probe_host_hardware(include_disks=True)
                lines = [
                    f"Compatibility Score : {rep['compatibility_score']}",
                    f"OS / Architecture   : {rep['platform']} ({rep['arch']})",
                    f"CPU                 : {rep['cpu_model']} ({rep['cpu_cores']} logical cores)",
                    f"Hardware Virt       : {rep['hw_virt']}",
                    f"Memory (RAM)        : {rep['ram_total_human']}",
                    f"UEFI Boot           : {rep['uefi_boot']}",
                    f"Secure Boot         : {rep['secure_boot']}",
                    "",
                    f"GPUs ({len(rep['gpus'])}):",
                ]
                lines.extend([f"  - {g}" for g in rep["gpus"]] or ["  - (none detected)"])
                lines.append(f"\nWired NICs ({len(rep['nics'])}):")
                lines.extend([f"  - {n}" for n in rep["nics"]] or ["  - (none detected)"])
                lines.append(f"\nWi-Fi Adapters ({len(rep['wifi'])}):")
                lines.extend([f"  - {w}" for w in rep["wifi"]] or ["  - (none detected)"])
                lines.append(f"\nDisks ({len(rep['disks'])}):")
                for d in rep["disks"]:
                    tag = "SAFE USB" if d["safe_usb"] else ("SYS/BOOT" if d["is_system_or_boot"] else "INTERNAL")
                    lines.append(f"  - [{tag}] {d['device']}  {d['model']} ({d['size_human']}, {d['bus_type']})")
                if rep["notes"]:
                    lines.append("\nRecommendations:")
                    lines.extend([f"  * {n}" for n in rep["notes"]])
                self._set_textbox(self.hw_report_text, "\n".join(lines))
                self._log(f"Hardware probe complete: score={rep['compatibility_score']} ({rep['hw_virt']})")

            threading.Thread(target=_worker, daemon=True).start()

        def _browse_image(self) -> None:
            path = filedialog.askopenfilename(
                title="Select WMOS Image",
                filetypes=[("WMOS Disk Images", "*.img *.iso *.raw"), ("All Files", "*.*")],
            )
            if not path:
                return
            self.image_path_var.set(path)
            self.verified_ok = False
            self.verify_status_var.set("Pending verification")
            sibling_sums = os.path.join(os.path.dirname(path), "SHA256SUMS.txt")
            if os.path.isfile(sibling_sums):
                self.sums_path_var.set(sibling_sums)
                try:
                    exp = find_expected_sha256(parse_sha256sums(sibling_sums), path)
                    if exp:
                        self.expected_sha_var.set(exp)
                except OSError:
                    pass
            try:
                sz = os.path.getsize(path)
                self.image_meta_var.set(f"{os.path.basename(path)} ({format_bytes(sz)})")
            except OSError as exc:
                self.image_meta_var.set(f"Error: {exc}")
            self._update_usb_cmd_preview()
            self._log(f"Selected image: {path}")

        def _browse_sums(self) -> None:
            path = filedialog.askopenfilename(
                title="Select SHA256SUMS.txt",
                filetypes=[("Checksum Files", "*.txt *.sha256"), ("All Files", "*.*")],
            )
            if not path:
                return
            self.sums_path_var.set(path)
            self._update_usb_cmd_preview()
            try:
                sums_map = parse_sha256sums(path)
                img = self.image_path_var.get().strip()
                exp = find_expected_sha256(sums_map, img) if img else None
                if exp:
                    self.expected_sha_var.set(exp)
                    self._log(f"Loaded expected SHA-256 from {path}")
            except OSError as exc:
                messagebox.showerror("Checksum Load Error", str(exc))

        def _browse_target_file(self) -> None:
            path = filedialog.askopenfilename(
                title="Select Target Raw Disk Image (.img)",
                filetypes=[("Raw Disk Image", "*.img *.raw"), ("All Files", "*.*")],
            )
            if path:
                self.target_disk_var.set(path)
                self._update_usb_cmd_preview()
                self._update_dualboot_cmd_preview("plan")
                self._log(f"Selected target: {path}")

        def _browse_backup_dir(self) -> None:
            d = filedialog.askdirectory(title="Select GPT/MBR Backup Directory")
            if d:
                self.backup_dir_var.set(d)
                self._update_dualboot_cmd_preview("uninstall")

        def _refresh_disks_async(self) -> None:
            def _worker() -> None:
                found = list_target_disks()
                self.detected_disks = found
                options = [
                    f"{d['device']} | {'[SAFE USB]' if d['safe_usb'] else ('[SYSTEM/BOOT]' if d['is_system_or_boot'] else '[INTERNAL]')} {d['model']} ({d['size_human']})"
                    for d in found
                ]

                def _apply() -> None:
                    self.disk_combo["values"] = options
                    if not self.target_disk_var.get().strip() and options:
                        usb_first = [o for o in options if "[SAFE USB]" in o]
                        self.target_disk_var.set(usb_first[0] if usb_first else options[0])
                    self._update_usb_cmd_preview()

                self.root.after(0, _apply)

            threading.Thread(target=_worker, daemon=True).start()

        def _run_verify_sha256(self) -> None:
            if self.busy:
                return
            img = self.image_path_var.get().strip()
            expected = self.expected_sha_var.get().strip()
            if not img or not os.path.isfile(img):
                messagebox.showwarning("Missing Image", "Select a valid WMOS image first.")
                return
            if not expected and os.path.isfile(self.sums_path_var.get().strip()):
                expected = find_expected_sha256(parse_sha256sums(self.sums_path_var.get().strip()), img) or ""
                self.expected_sha_var.set(expected)
            self.busy = True
            self.verify_status_var.set("Computing SHA-256...")

            def _worker() -> None:
                try:
                    actual, _ = compute_file_sha256(img)
                    ok = verify_image_sha256(img, expected) if expected else False

                    def _done() -> None:
                        self.busy = False
                        self.actual_sha_var.set(actual)
                        if not expected:
                            self.verify_status_var.set("Computed (no expected hash)")
                            self.verify_badge.configure(fg=PALETTE["warning"])
                        elif ok:
                            self.verified_ok = True
                            self.verify_status_var.set("SHA-256 VERIFIED ✓")
                            self.verify_badge.configure(fg=PALETTE["success"])
                        else:
                            self.verified_ok = False
                            self.verify_status_var.set("SHA-256 MISMATCH ✗")
                            self.verify_badge.configure(fg=PALETTE["danger"])
                        self._log(f"SHA-256: {actual} (match={ok})")

                    self.root.after(0, _done)
                except OSError as exc:
                    self.root.after(0, lambda: (setattr(self, "busy", False), messagebox.showerror("Error", str(exc))))

            threading.Thread(target=_worker, daemon=True).start()

        def _launch_external_usb_flasher(self) -> None:
            info = build_usb_flash_command(
                self.image_path_var.get(),
                self._selected_target_path(),
                self.sums_path_var.get(),
            )
            self.usb_cmd_var.set(info["command"])
            self._log(f"External flasher command ready: {info['command']}")
            if platform.system().lower() == "windows" and USB_FLASH_PS1_PATH.is_file():
                if messagebox.askyesno("Launch PowerShell USB Flasher", f"Launch external script?\n\n{info['command']}"):
                    subprocess.Popen(info["argv"])
            else:
                messagebox.showinfo("USB Flash Command", f"{info['command']}\n\n{info['note']}")

        def _run_inspect_target(self) -> None:
            target = self._selected_target_path()
            if not target:
                messagebox.showwarning("No Target", "Select a target disk or raw image in Tab 2 first.")
                return

            def _worker() -> None:
                try:
                    info = inspect_disk_gpt_mbr(target)
                    lines = [
                        f"Target     : {target} ({format_bytes(info['disk_size_bytes'])}, {info['total_lbas']} LBAs)",
                        f"MBR        : valid={info['mbr']['valid']} protective={info['mbr']['is_protective_mbr']}",
                        f"Primary GPT: valid={info['primary_gpt']['valid']} crc_ok={info['primary_gpt']['header_crc_valid']} guid={info['primary_gpt'].get('disk_guid')}",
                        f"Backup  GPT: valid={info['backup_gpt']['valid']} crc_ok={info['backup_gpt']['header_crc_valid']}",
                    ]
                    for p in info["primary_gpt"].get("partitions", []):
                        lines.append(f"  #{p['index']} {p['name'] or '(unnamed)'} — {p['type_label']} ({format_bytes(p['size_bytes'])})")
                    self._set_textbox(self.disk_inspect_text, "\n".join(lines))
                    self._log(f"Inspected GPT/MBR on {target}")
                except Exception as exc:
                    self._set_textbox(self.disk_inspect_text, f"Inspection error: {exc}")
                    self._log(f"Inspection failed on {target}: {exc}")

            threading.Thread(target=_worker, daemon=True).start()

        def _run_backup_gpt(self) -> None:
            if self.busy:
                return
            target = self._selected_target_path()
            bdir = self.backup_dir_var.get().strip()
            if not target or not bdir:
                messagebox.showwarning("Missing Fields", "Specify target disk/image and backup folder.")
                return
            self.busy = True
            self.backup_status_var.set("Backing up GPT/MBR...")

            def _worker() -> None:
                try:
                    manifest = backup_disk_metadata(target, bdir)

                    def _done() -> None:
                        self.busy = False
                        self.backup_done = True
                        self.backup_status_var.set(f"Backup Saved ✓ ({manifest['bundle_id']})")
                        self.backup_badge.configure(fg=PALETTE["success"])
                        self._set_textbox(
                            self.disk_inspect_text,
                            f"Bundle  : {manifest['bundle_id']}\n"
                            f"Manifest: {manifest['manifest_path']}\n"
                            f"Primary : {manifest['primary']['file']} ({manifest['primary']['sha256'][:20]}...)\n"
                            f"Backup  : {manifest['backup']['file']} ({manifest['backup']['sha256'][:20]}...)",
                        )
                        self._log(f"Backup saved: {manifest['manifest_path']}")

                    self.root.after(0, _done)
                except Exception as exc:
                    def _err() -> None:
                        self.busy = False
                        self.backup_status_var.set("Backup Failed ✗")
                        self.backup_badge.configure(fg=PALETTE["danger"])
                        messagebox.showerror("Backup Error", str(exc))

                    self.root.after(0, _err)

            threading.Thread(target=_worker, daemon=True).start()

        def _run_flash(self) -> None:
            if self.busy:
                return
            src = self.image_path_var.get().strip()
            dst = self._selected_target_path()
            dry = bool(self.dry_run_var.get())
            if not src or not os.path.isfile(src) or not dst:
                messagebox.showwarning("Missing Fields", "Select a valid image and target disk/file.")
                return
            if not dry and not messagebox.askyesno("Confirm Flash", f"Write {src} -> {dst}?\nExisting data will be overwritten.", icon="warning"):
                return
            self.busy = True
            self.progress_var.set(0.0)
            self._log(f"Starting {'DRY-RUN' if dry else 'FLASH'}: {src} -> {dst}")

            def _progress(phase: str, done: int, total: int) -> None:
                pct = (done / total) * 100.0 if total > 0 else 0.0
                ui_pct = pct * 0.5 if phase == "write" else (50.0 + pct * 0.5 if phase == "verify" else pct)
                lbl = f"[{phase}] {format_bytes(done)} / {format_bytes(total)} ({pct:.1f}%)"
                self.root.after(0, lambda: (self.progress_var.set(ui_pct), self.progress_label_var.set(lbl)))

            def _worker() -> None:
                try:
                    res = flash_image_to_target(src, dst, dry_run=dry, progress_cb=_progress)
                    msg = f"{'Dry-Run' if dry else 'Flash'} OK={res['ok']} ({res['throughput_mib_s']} MiB/s)"
                    self.root.after(0, lambda: (setattr(self, "busy", False), self.progress_var.set(100.0), self.progress_label_var.set(msg), self._log(msg)))
                except Exception as exc:
                    self.root.after(0, lambda: (setattr(self, "busy", False), messagebox.showerror("Flash Error", str(exc))))

            threading.Thread(target=_worker, daemon=True).start()

        def _run_restore_gpt(self) -> None:
            if self.busy:
                return
            dst = self._selected_target_path()
            bdir = self.backup_dir_var.get().strip()
            if not dst or not bdir:
                messagebox.showwarning("Missing Fields", "Set Target Disk and Backup Directory first.")
                return
            if not messagebox.askyesno("Confirm Restore", f"Restore GPT/MBR from {bdir} -> {dst}?", icon="warning"):
                return
            self.busy = True

            def _worker() -> None:
                ok, detail = restore_disk_metadata_detailed(dst, bdir)
                self.root.after(0, lambda: (setattr(self, "busy", False), self._log(detail), messagebox.showinfo("Restore" if ok else "Restore Failed", detail)))

            threading.Thread(target=_worker, daemon=True).start()

        def _run_linux_chrome_build(self) -> None:
            if self.busy:
                return
            try:
                info = build_linux_chrome_command(
                    mode=self.chrome_mode_var.get().strip() or "dry-run",
                    out_dir=self.chrome_out_var.get(),
                    width=int(self.chrome_width_var.get().strip() or "1024"),
                    height=int(self.chrome_height_var.get().strip() or "768"),
                    rootfs_mb=int(self.chrome_rootfs_mb_var.get().strip()) if self.chrome_rootfs_mb_var.get().strip() else None,
                    kernel_path=self.chrome_kernel_var.get(),
                )
            except ValueError as exc:
                messagebox.showerror("Invalid Parameters", str(exc))
                return
            self.chrome_cmd_var.set(info["command"])
            if not info["script_exists"] or not shutil.which("bash"):
                self._set_textbox(self.chrome_output_text, f"bash or script not available locally.\nRun in Linux/WSL:\n\n{info['command']}")
                return
            self.busy = True
            self._set_textbox(self.chrome_output_text, f"Running:\n{info['command']}\n")

            def _worker() -> None:
                try:
                    proc = subprocess.run(info["argv"], capture_output=True, text=True, timeout=600, check=False)
                    out = (proc.stdout or "") + ("\n" + proc.stderr if proc.stderr else "")
                    self._set_textbox(self.chrome_output_text, out.strip() or f"Exited with code {proc.returncode}")
                    self._log(f"Linux Chrome MicroVM builder exited rc={proc.returncode}")
                except Exception as exc:
                    self._set_textbox(self.chrome_output_text, f"Execution error: {exc}")
                finally:
                    self.root.after(0, lambda: setattr(self, "busy", False))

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

        # 9. Cross-platform hardware compatibility probe (headless, zero tkinter)
        hw = probe_host_hardware(include_disks=False)
        for key in (
            "platform",
            "arch",
            "cpu_model",
            "cpu_cores",
            "hw_virt",
            "ram_total_bytes",
            "uefi_boot",
            "secure_boot",
            "gpus",
            "nics",
            "wifi",
            "compatibility_score",
        ):
            assert key in hw, f"Missing hw probe field: {key}"
        assert int(hw["cpu_cores"]) >= 1
        assert isinstance(hw["gpus"], list) and isinstance(hw["nics"], list)

        # 10. USB flash command builders across Windows, Linux, and macOS
        win_cmd = build_usb_flash_command(src_img_path, r"\\.\PhysicalDrive3", system="Windows")
        assert "wmos_flash_usb.ps1" in win_cmd["command"] and "-DiskNumber 3" in win_cmd["command"]
        lin_cmd = build_usb_flash_command(src_img_path, "/dev/sdb", system="Linux")
        assert "dd " in lin_cmd["command"] and 'of="/dev/sdb"' in lin_cmd["command"]
        mac_cmd = build_usb_flash_command(src_img_path, "/dev/rdisk4", system="Darwin")
        assert "diskutil unmountDisk" in mac_cmd["command"] and 'of="/dev/rdisk4"' in mac_cmd["command"]

        # 11. Dual-boot assistant bridge & 1-click rollback command builder
        db_status = load_dualboot_assistant_status()
        assert db_status["available"] is True, f"Dual-boot bridge failed: {db_status}"
        rb_cmd = build_dualboot_command("uninstall", disk_path, backup_dir)
        assert "wmos_dualboot_assistant.py" in rb_cmd and "uninstall" in rb_cmd
        ap_cmd = build_dualboot_command("apply", disk_path, backup_dir, wmos_mib=1024)
        assert "apply" in ap_cmd and "--wmos-mib 1024" in ap_cmd

        # 12. Offline Linux Chrome MicroVM builder command generator
        chrome_cmd = build_linux_chrome_command(mode="dry-run", out_dir=str(tmp / "chrome_out"), width=1280, height=720)
        assert chrome_cmd["script_exists"] is True
        assert "wmos_build_linux_chrome_disk.sh" in chrome_cmd["command"]
        assert "--mode dry-run" in chrome_cmd["command"] and "--width 1280" in chrome_cmd["command"]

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
    subparsers.add_parser(
        "hwprobe",
        help="Probe host PC CPU/VT-x/AMD-V, RAM, UEFI/Secure Boot, GPU, NIC, Wi-Fi, and disks.",
    )
    p_chrome = subparsers.add_parser(
        "chrome-cmd",
        help="Preview command for tools/wmos_build_linux_chrome_disk.sh.",
    )
    p_chrome.add_argument("--mode", choices=("dry-run", "alpine-chromium", "debian-chrome"), default="dry-run")
    p_chrome.add_argument("--out-dir", default="dist/wmos-linux-chrome")
    p_chrome.add_argument("--width", type=int, default=1024)
    p_chrome.add_argument("--height", type=int, default=768)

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
    if args.command == "hwprobe":
        print(json.dumps(probe_host_hardware(include_disks=True), indent=2))
        return 0
    if args.command == "chrome-cmd":
        print(
            json.dumps(
                build_linux_chrome_command(
                    mode=args.mode,
                    out_dir=args.out_dir,
                    width=args.width,
                    height=args.height,
                ),
                indent=2,
            )
        )
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
