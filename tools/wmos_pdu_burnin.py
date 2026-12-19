#!/usr/bin/env python3
"""
WMOS Automated Real-Hardware & Virtual QEMU Hard-Power-Loss / 72-Hour Burn-in Harness
(`tools/wmos_pdu_burnin.py`).

Pure Python 3 standard-library CLI supporting:
  1. Pluggable power controllers:
     - `SimulatedPdu`: deterministic CI/host power controller with event tracing.
     - `HttpSmartPdu`: REST outlet control for Shelly (Gen2/Pro RPC & Gen1),
       Tasmota (`/cm?cmnd=Power...`), and APC Switched Rack PDU REST APIs.
     - `QemuHardKillController`: spawns QEMU (or any target VM command), monitors
       serial boot markers, and injects ungraceful mid-I/O hard power loss via
       POSIX `SIGKILL` (or Windows `TerminateProcess`).
  2. Dual-slot `WMOSAB01` atomic superblock + `WMOSJRN1` write-ahead journal disk image:
     - Deterministic mid-write crash injection across 6 hardware power-cut windows
       (mid-payload tear, mid-superblock tear, uncommitted journal tear, sector bitflip,
       superblock/payload reorder mismatch, and post-commit hard power cut).
     - Power-on idempotent recovery + `fsck`, IEEE 802.3 CRC32 & FIPS 180-4 SHA-256
       integrity checks, `boot_ab.cfg` sync validation, MTBF & reboot telemetry,
       and structured JSON + text summary reports.

CLI examples:
  python tools/wmos_pdu_burnin.py --self-test
  python tools/wmos_pdu_burnin.py run --cycles 50 --mode sim --report-json report.json
  python tools/wmos_pdu_burnin.py run --cycles 20 --mode qemu --image dist/wmos.img
  python tools/wmos_pdu_burnin.py run --cycles 1000 --mode http-pdu --pdu-vendor shelly \\
      --pdu-url http://192.168.50.10 --outlet 0 --duration-hours 72
  python tools/wmos_pdu_burnin.py inspect --image burnin_disk.img
"""

from __future__ import annotations

import abc
import argparse
import base64
import dataclasses
import enum
import hashlib
import http.server
import json
import os
import pathlib
import random
import shlex
import signal
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import zlib
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

# ---------------------------------------------------------------------------
# Dual-Slot WMOSAB01 & Write-Ahead Journal WMOSJRN1 Binary Constants
# ---------------------------------------------------------------------------

SECTOR_SIZE = 512
DEFAULT_IMAGE_SECTORS = 256  # 128 KiB deterministic burn-in disk image
DEFAULT_IMAGE_BYTES = SECTOR_SIZE * DEFAULT_IMAGE_SECTORS

WMOSAB_MAGIC = b"WMOSAB01"
WMOSAB_VERSION = 1
SUPERBLOCK_HEADER_BYTES = 128
# <8sIIQIIIIII32sQQ32s -> 8+4+4+8+4+4+4+4+4+4+32+8+8+32 = 128 bytes
SUPERBLOCK_STRUCT = struct.Struct("<8sIIQIIIIII32sQQ32s")
assert SUPERBLOCK_STRUCT.size == SUPERBLOCK_HEADER_BYTES

SLOT_A_SB_OFFSET = 0 * SECTOR_SIZE
SLOT_B_SB_OFFSET = 1 * SECTOR_SIZE

JOURNAL_MAGIC = b"WMOSJRN1"
JOURNAL_START_SECTOR = 2
JOURNAL_SECTOR_COUNT = 16  # 8 KiB ring buffer (16 x 512 B entries)
JOURNAL_OFFSET = JOURNAL_START_SECTOR * SECTOR_SIZE
# <8sQIIII32sQI -> 8+8+4+4+4+4+32+8+4 = 76 bytes
JOURNAL_ENTRY_STRUCT = struct.Struct("<8sQIIII32sQI")

JRN_STATE_FREE = 0
JRN_STATE_INTENT = 1
JRN_STATE_COMMITTED = 2
JRN_STATE_ABORTED = 3

SLOT_A_PAYLOAD_SECTOR = 18
SLOT_A_PAYLOAD_SECTORS = 119  # 60,928 bytes
SLOT_B_PAYLOAD_SECTOR = 137
SLOT_B_PAYLOAD_SECTORS = 119  # 60,928 bytes

SLOT_A_PAYLOAD_OFFSET = SLOT_A_PAYLOAD_SECTOR * SECTOR_SIZE
SLOT_B_PAYLOAD_OFFSET = SLOT_B_PAYLOAD_SECTOR * SECTOR_SIZE
MAX_SLOT_PAYLOAD_BYTES = SLOT_A_PAYLOAD_SECTORS * SECTOR_SIZE

FLAG_SLOT_VALID = 1 << 0
FLAG_SLOT_CONFIRMED = 1 << 1
FLAG_SLOT_WRITING = 1 << 2

DEFAULT_SEED = 0x574D4F5350445531  # "WMOSPDU1"
SELFTEST_CYCLES = 25


# ---------------------------------------------------------------------------
# Domain Models & Exceptions
# ---------------------------------------------------------------------------


class PduTransportError(RuntimeError):
    """Raised when an HTTP PDU or QEMU controller boundary operation fails."""


class PowerState(enum.Enum):
    ON = "on"
    OFF = "off"
    UNKNOWN = "unknown"


class CrashFaultMode(enum.Enum):
    """Deterministic hard-power-cut fault windows exercised during burn-in."""

    TEAR_MID_PAYLOAD = "tear_mid_payload"
    TEAR_MID_SUPERBLOCK = "tear_mid_superblock"
    TEAR_JOURNAL_UNCOMMITTED = "tear_journal_uncommitted"
    TEAR_SECTOR_BITFLIP = "tear_sector_bitflip"
    TEAR_REORDER_MISMATCH = "tear_reorder_mismatch"
    CLEAN_COMMIT_HARD_CUT = "clean_commit_hard_cut"


FAULT_ROTATION: Tuple[CrashFaultMode, ...] = (
    CrashFaultMode.TEAR_MID_PAYLOAD,
    CrashFaultMode.TEAR_MID_SUPERBLOCK,
    CrashFaultMode.TEAR_JOURNAL_UNCOMMITTED,
    CrashFaultMode.TEAR_SECTOR_BITFLIP,
    CrashFaultMode.TEAR_REORDER_MISMATCH,
    CrashFaultMode.CLEAN_COMMIT_HARD_CUT,
)


@dataclasses.dataclass(frozen=True)
class PowerActionResult:
    controller: str
    outlet: str
    action: str
    state: PowerState
    latency_ms: float
    ok: bool
    detail: str = ""


@dataclasses.dataclass(frozen=True)
class SlotSuperblock:
    magic: bytes
    version: int
    slot_id: int
    generation: int
    state_flags: int
    boot_tries: int
    payload_offset: int
    payload_len: int
    payload_crc32: int
    header_crc32: int
    payload_sha256: bytes
    commit_epoch_ms: int
    tx_id: int
    label: str

    @property
    def slot_name(self) -> str:
        return "A" if self.slot_id == 0 else "B"

    def header_crc_valid(self) -> bool:
        return self.header_crc32 == compute_superblock_header_crc32(self)


@dataclasses.dataclass(frozen=True)
class SlotVerification:
    slot_id: int
    valid: bool
    reason: str
    superblock: Optional[SlotSuperblock]
    crc32_ok: bool
    sha256_ok: bool
    payload_parse_ok: bool
    boot_ab_sync_ok: bool


@dataclasses.dataclass(frozen=True)
class FsckReport:
    clean: bool
    active_slot_id: Optional[int]
    active_generation: int
    active_crc32: str
    active_sha256: str
    slot_a: SlotVerification
    slot_b: SlotVerification
    journal_aborted_count: int
    repaired_slots: Tuple[int, ...]
    issues: Tuple[str, ...]


@dataclasses.dataclass(frozen=True)
class CycleRecord:
    cycle: int
    fault_mode: str
    target_slot: str
    expected_commit: bool
    active_slot_before: str
    active_slot_after: str
    generation_before: int
    generation_after: int
    active_crc32: str
    active_sha256_prefix: str
    fsck_clean: bool
    idempotent_fsck_clean: bool
    integrity_ok: bool
    data_loss: bool
    rollback_verified: bool
    power_off_ms: float
    power_on_ms: float
    duration_ms: float
    notes: str = ""


@dataclasses.dataclass(frozen=True)
class BurninSummary:
    passed: bool
    mode: str
    seed: str
    cycles_requested: int
    cycles_completed: int
    reboot_count: int
    power_cuts_injected: int
    mid_write_tears_injected: int
    clean_commits_persisted: int
    rollbacks_verified: int
    fsck_clean_passes: int
    fsck_failures: int
    crc32_checks_passed: int
    sha256_checks_passed: int
    integrity_passes: int
    data_loss_events: int
    failure_count: int
    elapsed_seconds: float
    mtbf_cycles: float
    mtbf_hours: float
    mtbf_censored_zero_failures: bool
    final_active_slot: str
    final_generation: int
    final_crc32: str
    final_sha256: str
    cycles: Tuple[CycleRecord, ...]


# ---------------------------------------------------------------------------
# Pure Binary Codec & Verification Functions (`WMOSAB01` / `WMOSJRN1`)
# ---------------------------------------------------------------------------


def crc32_ieee(data: bytes) -> int:
    return zlib.crc32(data) & 0xFFFFFFFF


def sha256_bytes(data: bytes) -> bytes:
    return hashlib.sha256(data).digest()


def _pack_superblock_with_crc(sb: SlotSuperblock, header_crc: int) -> bytes:
    label_raw = sb.label.encode("utf-8", errors="ignore")[:32].ljust(32, b"\x00")
    head = SUPERBLOCK_STRUCT.pack(
        sb.magic,
        sb.version,
        sb.slot_id,
        sb.generation,
        sb.state_flags,
        sb.boot_tries,
        sb.payload_offset,
        sb.payload_len,
        sb.payload_crc32,
        header_crc,
        sb.payload_sha256,
        sb.commit_epoch_ms,
        sb.tx_id,
        label_raw,
    )
    return head + (b"\x00" * (SECTOR_SIZE - SUPERBLOCK_HEADER_BYTES))


def compute_superblock_header_crc32(sb: SlotSuperblock) -> int:
    """Computes IEEE 802.3 CRC32 over the 128-byte superblock header with header_crc32 zeroed."""
    raw = _pack_superblock_with_crc(sb, 0)[:SUPERBLOCK_HEADER_BYTES]
    return crc32_ieee(raw)


def encode_superblock(sb: SlotSuperblock) -> bytes:
    computed_crc = compute_superblock_header_crc32(sb)
    return _pack_superblock_with_crc(sb, computed_crc)


def decode_superblock(sector: bytes) -> Tuple[Optional[SlotSuperblock], str]:
    if len(sector) < SUPERBLOCK_HEADER_BYTES:
        return None, "superblock sector truncated"
    (
        magic,
        version,
        slot_id,
        generation,
        state_flags,
        boot_tries,
        payload_offset,
        payload_len,
        payload_crc32,
        header_crc32,
        payload_sha256,
        commit_epoch_ms,
        tx_id,
        label_raw,
    ) = SUPERBLOCK_STRUCT.unpack_from(sector, 0)

    if magic != WMOSAB_MAGIC:
        return None, f"bad magic {magic!r}"
    if version != WMOSAB_VERSION:
        return None, f"unsupported version {version}"
    if slot_id not in (0, 1):
        return None, f"invalid slot_id {slot_id}"

    label = label_raw.split(b"\x00", 1)[0].decode("utf-8", errors="replace")
    sb = SlotSuperblock(
        magic=magic,
        version=version,
        slot_id=slot_id,
        generation=generation,
        state_flags=state_flags,
        boot_tries=boot_tries,
        payload_offset=payload_offset,
        payload_len=payload_len,
        payload_crc32=payload_crc32,
        header_crc32=header_crc32,
        payload_sha256=payload_sha256,
        commit_epoch_ms=commit_epoch_ms,
        tx_id=tx_id,
        label=label,
    )
    if not sb.header_crc_valid():
        return sb, "header CRC32 mismatch"
    return sb, "ok"


def encode_journal_entry(
    tx_id: int,
    target_slot: int,
    state: int,
    generation: int,
    payload_len: int,
    payload_sha256: bytes,
    timestamp_ms: int,
) -> bytes:
    unsigned = JOURNAL_ENTRY_STRUCT.pack(
        JOURNAL_MAGIC,
        tx_id,
        target_slot,
        state,
        generation,
        payload_len,
        payload_sha256[:32].ljust(32, b"\x00"),
        timestamp_ms,
        0,
    )
    entry_crc = crc32_ieee(unsigned)
    signed = JOURNAL_ENTRY_STRUCT.pack(
        JOURNAL_MAGIC,
        tx_id,
        target_slot,
        state,
        generation,
        payload_len,
        payload_sha256[:32].ljust(32, b"\x00"),
        timestamp_ms,
        entry_crc,
    )
    return signed + (b"\x00" * (SECTOR_SIZE - JOURNAL_ENTRY_STRUCT.size))


def decode_journal_entry(sector: bytes) -> Optional[Dict[str, Any]]:
    if len(sector) < JOURNAL_ENTRY_STRUCT.size:
        return None
    (
        magic,
        tx_id,
        target_slot,
        state,
        generation,
        payload_len,
        payload_sha256,
        timestamp_ms,
        stored_crc,
    ) = JOURNAL_ENTRY_STRUCT.unpack_from(sector, 0)
    if magic != JOURNAL_MAGIC:
        return None
    unsigned = JOURNAL_ENTRY_STRUCT.pack(
        magic,
        tx_id,
        target_slot,
        state,
        generation,
        payload_len,
        payload_sha256,
        timestamp_ms,
        0,
    )
    crc_ok = crc32_ieee(unsigned) == stored_crc
    return {
        "tx_id": tx_id,
        "target_slot": target_slot,
        "state": state,
        "generation": generation,
        "payload_len": payload_len,
        "payload_sha256": payload_sha256.hex(),
        "timestamp_ms": timestamp_ms,
        "crc_ok": crc_ok,
    }


def build_slot_payload(
    slot_id: int,
    generation: int,
    tx_id: int,
    records: Dict[str, str],
    kernel_version: str = "46.0.0",
) -> bytes:
    """
    Constructs a deterministic WMOS slot payload embedding `boot_ab.cfg` metadata
    (mirroring `kernel/src/ota/ab.rs`) plus verified application/filesystem state.
    """
    slot_name = "A" if slot_id == 0 else "B"
    body_obj = {
        "format": "wmos-slot-state-v1",
        "slot": slot_name,
        "generation": generation,
        "tx_id": tx_id,
        "kernel_version": kernel_version,
        "records": records,
    }
    body_canonical = json.dumps(body_obj, sort_keys=True, separators=(",", ":")).encode("utf-8")
    body_sha = hashlib.sha256(body_canonical).hexdigest()
    boot_ab_cfg = (
        "# WMOS A/B Atomic System OTA Metadata\n"
        f"active_slot={slot_name}\n"
        "pending_slot=NONE\n"
        "boot_tries=0\n"
        "confirmed=true\n"
        f"slot_a_ver={kernel_version}\n"
        f"slot_b_ver={kernel_version}\n"
        f"staged_sha256={body_sha}\n"
        f"staged_bytes={len(body_canonical)}\n"
    )
    envelope = {
        "boot_ab_cfg": boot_ab_cfg,
        "state": body_obj,
        "state_sha256": body_sha,
    }
    return json.dumps(envelope, sort_keys=True, separators=(",", ":")).encode("utf-8")


def verify_slot_from_image_bytes(image_bytes: bytes, expected_slot_id: int) -> SlotVerification:
    sb_offset = SLOT_A_SB_OFFSET if expected_slot_id == 0 else SLOT_B_SB_OFFSET
    expected_payload_offset = SLOT_A_PAYLOAD_OFFSET if expected_slot_id == 0 else SLOT_B_PAYLOAD_OFFSET

    sector = image_bytes[sb_offset : sb_offset + SECTOR_SIZE]
    sb, reason = decode_superblock(sector)
    if sb is None or reason != "ok":
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason=reason,
            superblock=sb,
            crc32_ok=False,
            sha256_ok=False,
            payload_parse_ok=False,
            boot_ab_sync_ok=False,
        )

    if sb.slot_id != expected_slot_id:
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason=f"slot_id mismatch: expected {expected_slot_id}, got {sb.slot_id}",
            superblock=sb,
            crc32_ok=False,
            sha256_ok=False,
            payload_parse_ok=False,
            boot_ab_sync_ok=False,
        )

    if (sb.state_flags & FLAG_SLOT_WRITING) != 0:
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason="slot interrupted mid-write (FLAG_SLOT_WRITING set)",
            superblock=sb,
            crc32_ok=False,
            sha256_ok=False,
            payload_parse_ok=False,
            boot_ab_sync_ok=False,
        )

    if (sb.state_flags & FLAG_SLOT_VALID) == 0:
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason="FLAG_SLOT_VALID not set",
            superblock=sb,
            crc32_ok=False,
            sha256_ok=False,
            payload_parse_ok=False,
            boot_ab_sync_ok=False,
        )

    if sb.payload_offset != expected_payload_offset:
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason=f"unexpected payload_offset {sb.payload_offset}",
            superblock=sb,
            crc32_ok=False,
            sha256_ok=False,
            payload_parse_ok=False,
            boot_ab_sync_ok=False,
        )

    if sb.payload_len == 0 or sb.payload_len > MAX_SLOT_PAYLOAD_BYTES:
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason=f"invalid payload_len {sb.payload_len}",
            superblock=sb,
            crc32_ok=False,
            sha256_ok=False,
            payload_parse_ok=False,
            boot_ab_sync_ok=False,
        )

    end_off = sb.payload_offset + sb.payload_len
    if end_off > len(image_bytes):
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason="payload extends past end of disk image",
            superblock=sb,
            crc32_ok=False,
            sha256_ok=False,
            payload_parse_ok=False,
            boot_ab_sync_ok=False,
        )

    payload = image_bytes[sb.payload_offset : end_off]
    actual_crc = crc32_ieee(payload)
    crc32_ok = actual_crc == sb.payload_crc32
    actual_sha = sha256_bytes(payload)
    sha256_ok = actual_sha == sb.payload_sha256

    if not crc32_ok or not sha256_ok:
        mismatch = []
        if not crc32_ok:
            mismatch.append(f"CRC32 expected=0x{sb.payload_crc32:08x} got=0x{actual_crc:08x}")
        if not sha256_ok:
            mismatch.append("SHA-256 mismatch")
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason="; ".join(mismatch),
            superblock=sb,
            crc32_ok=crc32_ok,
            sha256_ok=sha256_ok,
            payload_parse_ok=False,
            boot_ab_sync_ok=False,
        )

    payload_parse_ok = False
    boot_ab_sync_ok = False
    try:
        envelope = json.loads(payload.decode("utf-8"))
        state = envelope["state"]
        state_canonical = json.dumps(state, sort_keys=True, separators=(",", ":")).encode("utf-8")
        expected_state_sha = hashlib.sha256(state_canonical).hexdigest()
        payload_parse_ok = (
            envelope.get("state_sha256") == expected_state_sha
            and state.get("generation") == sb.generation
            and state.get("slot") == sb.slot_name
        )
        cfg_lines = dict(
            line.split("=", 1)
            for line in envelope.get("boot_ab_cfg", "").splitlines()
            if "=" in line and not line.strip().startswith("#")
        )
        boot_ab_sync_ok = (
            cfg_lines.get("active_slot") == sb.slot_name
            and cfg_lines.get("confirmed") == "true"
            and cfg_lines.get("staged_sha256") == expected_state_sha
        )
    except (UnicodeDecodeError, ValueError, KeyError, TypeError):
        payload_parse_ok = False
        boot_ab_sync_ok = False

    if not (payload_parse_ok and boot_ab_sync_ok):
        return SlotVerification(
            slot_id=expected_slot_id,
            valid=False,
            reason="payload state or boot_ab.cfg metadata inconsistency",
            superblock=sb,
            crc32_ok=crc32_ok,
            sha256_ok=sha256_ok,
            payload_parse_ok=payload_parse_ok,
            boot_ab_sync_ok=boot_ab_sync_ok,
        )

    return SlotVerification(
        slot_id=expected_slot_id,
        valid=True,
        reason="ok",
        superblock=sb,
        crc32_ok=True,
        sha256_ok=True,
        payload_parse_ok=True,
        boot_ab_sync_ok=True,
    )


# ---------------------------------------------------------------------------
# Dual-Slot Disk Image Store & Mid-Write Crash Injection Engine
# ---------------------------------------------------------------------------


def is_gpt_or_mbr_image(path: pathlib.Path) -> bool:
    """Returns True if an existing file starts with an MBR boot signature or GPT header rather than WMOSAB01."""
    if not path.exists() or path.stat().st_size < 1024:
        return False
    with open(path, "rb") as fh:
        head = fh.read(1024)
    if head[0:8] == WMOSAB_MAGIC:
        return False
    has_mbr_sig = head[510:512] == b"\x55\xaa"
    has_gpt_sig = head[512:520] == b"EFI PART"
    return has_mbr_sig or has_gpt_sig


class DualSlotDiskImage:
    """
    File-backed `WMOSAB01` dual-slot atomic disk image supporting deterministic
    mid-write crash injection and idempotent power-on recovery / `fsck`.
    """

    def __init__(self, path: pathlib.Path, size_bytes: int = DEFAULT_IMAGE_BYTES) -> None:
        self.path = path
        self.size_bytes = max(size_bytes, DEFAULT_IMAGE_BYTES)

    def _pwrite(self, offset: int, data: bytes, do_fsync: bool = True) -> None:
        with open(self.path, "r+b") as fh:
            fh.seek(offset)
            fh.write(data)
            fh.flush()
            if do_fsync:
                os.fsync(fh.fileno())

    def read_all(self) -> bytes:
        return self.path.read_bytes()

    def initialize(self, initial_records: Optional[Dict[str, str]] = None) -> FsckReport:
        """Creates a fresh `WMOSAB01` image with Slot A committed at generation 1."""
        if is_gpt_or_mbr_image(self.path):
            raise RuntimeError(
                f"Refusing to overwrite bootable MBR/GPT image {self.path} with raw WMOSAB01 layout; "
                "pass a separate --ab-image path for dual-slot crash injection"
            )
        self.path.parent.mkdir(parents=True, exist_ok=True)
        with open(self.path, "wb") as fh:
            fh.write(b"\x00" * self.size_bytes)
            fh.flush()
            os.fsync(fh.fileno())

        records = dict(initial_records or {"boot_profile": "wmos-burnin", "cycle": "0"})
        payload = build_slot_payload(slot_id=0, generation=1, tx_id=1, records=records)
        now_ms = int(time.time() * 1000)
        sb_a = SlotSuperblock(
            magic=WMOSAB_MAGIC,
            version=WMOSAB_VERSION,
            slot_id=0,
            generation=1,
            state_flags=FLAG_SLOT_VALID | FLAG_SLOT_CONFIRMED,
            boot_tries=0,
            payload_offset=SLOT_A_PAYLOAD_OFFSET,
            payload_len=len(payload),
            payload_crc32=crc32_ieee(payload),
            header_crc32=0,
            payload_sha256=sha256_bytes(payload),
            commit_epoch_ms=now_ms,
            tx_id=1,
            label="wmos-46.0.0-slotA-gen0001",
        )
        self._pwrite(SLOT_A_PAYLOAD_OFFSET, payload, do_fsync=True)
        self._pwrite(SLOT_A_SB_OFFSET, encode_superblock(sb_a), do_fsync=True)
        jrn = encode_journal_entry(
            tx_id=1,
            target_slot=0,
            state=JRN_STATE_COMMITTED,
            generation=1,
            payload_len=len(payload),
            payload_sha256=sb_a.payload_sha256,
            timestamp_ms=now_ms,
        )
        self._pwrite(JOURNAL_OFFSET, jrn, do_fsync=True)
        return self.recover_and_fsck(repair=False)

    def _journal_slot_offset(self, tx_id: int) -> int:
        idx = tx_id % JOURNAL_SECTOR_COUNT
        return JOURNAL_OFFSET + idx * SECTOR_SIZE

    def read_active_state(self) -> Tuple[SlotSuperblock, Dict[str, Any]]:
        """Reads and returns the highest valid committed slot superblock and decoded state."""
        report = self.recover_and_fsck(repair=False)
        if report.active_slot_id is None:
            raise RuntimeError(f"No valid WMOSAB01 slot available: {report.issues}")
        raw = self.read_all()
        ver = report.slot_a if report.active_slot_id == 0 else report.slot_b
        assert ver.superblock is not None
        sb = ver.superblock
        payload = raw[sb.payload_offset : sb.payload_offset + sb.payload_len]
        envelope = json.loads(payload.decode("utf-8"))
        return sb, envelope["state"]

    def execute_write_with_fault(
        self,
        new_records: Dict[str, str],
        fault_mode: CrashFaultMode,
        rng: random.Random,
        on_power_cut: Callable[[str], PowerActionResult],
    ) -> Tuple[int, int, bool, PowerActionResult]:
        """
        Stages a new generation into the INACTIVE slot and injects `fault_mode`
        synchronously with `on_power_cut`.

        Returns `(target_slot_id, next_generation, commit_expected, cut_result)`.
        """
        active_sb, _active_state = self.read_active_state()
        target_slot = 1 - active_sb.slot_id
        next_gen = active_sb.generation + 1
        next_tx = active_sb.tx_id + 1
        now_ms = int(time.time() * 1000)

        target_sb_offset = SLOT_A_SB_OFFSET if target_slot == 0 else SLOT_B_SB_OFFSET
        target_payload_offset = SLOT_A_PAYLOAD_OFFSET if target_slot == 0 else SLOT_B_PAYLOAD_OFFSET
        slot_tag = "A" if target_slot == 0 else "B"

        payload = build_slot_payload(
            slot_id=target_slot,
            generation=next_gen,
            tx_id=next_tx,
            records=new_records,
        )
        payload_crc = crc32_ieee(payload)
        payload_sha = sha256_bytes(payload)
        jrn_off = self._journal_slot_offset(next_tx)

        writing_sb = SlotSuperblock(
            magic=WMOSAB_MAGIC,
            version=WMOSAB_VERSION,
            slot_id=target_slot,
            generation=next_gen,
            state_flags=FLAG_SLOT_WRITING,
            boot_tries=2,
            payload_offset=target_payload_offset,
            payload_len=len(payload),
            payload_crc32=payload_crc,
            header_crc32=0,
            payload_sha256=payload_sha,
            commit_epoch_ms=now_ms,
            tx_id=next_tx,
            label=f"wmos-46.0.0-slot{slot_tag}-gen{next_gen:04d}",
        )
        committed_sb = dataclasses.replace(
            writing_sb,
            state_flags=FLAG_SLOT_VALID | FLAG_SLOT_CONFIRMED,
            boot_tries=0,
        )

        # Step 1: Write journal INTENT record.
        intent_jrn = encode_journal_entry(
            tx_id=next_tx,
            target_slot=target_slot,
            state=JRN_STATE_INTENT,
            generation=next_gen,
            payload_len=len(payload),
            payload_sha256=payload_sha,
            timestamp_ms=now_ms,
        )
        self._pwrite(jrn_off, intent_jrn, do_fsync=True)

        # Step 2: Mark inactive slot superblock as WRITING.
        self._pwrite(target_sb_offset, encode_superblock(writing_sb), do_fsync=True)

        if fault_mode == CrashFaultMode.TEAR_JOURNAL_UNCOMMITTED:
            # Cut power right after intent + WRITING header, with only a partial first chunk written.
            partial_len = max(1, min(len(payload) // 4, 96))
            self._pwrite(target_payload_offset, payload[:partial_len], do_fsync=False)
            cut_res = on_power_cut(f"mid-journal-uncommitted slot={slot_tag} gen={next_gen}")
            return target_slot, next_gen, False, cut_res

        if fault_mode == CrashFaultMode.TEAR_MID_PAYLOAD:
            # Write a partial prefix of payload followed by torn flash noise (0xFF / random bytes).
            cut_point = rng.randint(max(1, len(payload) // 6), max(2, (len(payload) * 5) // 6))
            torn_tail = bytes(rng.choice((0x00, 0xFF, rng.randrange(256))) for _ in range(min(64, len(payload) - cut_point)))
            self._pwrite(target_payload_offset, payload[:cut_point] + torn_tail, do_fsync=False)
            cut_res = on_power_cut(f"mid-payload-tear offset={cut_point}/{len(payload)} slot={slot_tag}")
            return target_slot, next_gen, False, cut_res

        if fault_mode == CrashFaultMode.TEAR_SECTOR_BITFLIP:
            # Payload finishes streaming, but power loss causes an incomplete flash program bitflip
            # even if the superblock sector manages to flush.
            corrupted = bytearray(payload)
            flip_idx = rng.randrange(len(corrupted))
            corrupted[flip_idx] ^= 1 << rng.randrange(8)
            self._pwrite(target_payload_offset, bytes(corrupted), do_fsync=True)
            self._pwrite(target_sb_offset, encode_superblock(committed_sb), do_fsync=False)
            cut_res = on_power_cut(f"sector-bitflip byte={flip_idx} slot={slot_tag}")
            return target_slot, next_gen, False, cut_res

        if fault_mode == CrashFaultMode.TEAR_REORDER_MISMATCH:
            # Simulates disk controller write-reordering: committed superblock lands on platter/flash
            # while the payload area still holds stale/partial bytes from an older generation.
            stale_len = max(1, len(payload) // 3)
            self._pwrite(target_payload_offset, b"\xA5" * stale_len, do_fsync=False)
            self._pwrite(target_sb_offset, encode_superblock(committed_sb), do_fsync=True)
            cut_res = on_power_cut(f"reordered-superblock-before-payload slot={slot_tag}")
            return target_slot, next_gen, False, cut_res

        # Stream full payload cleanly for remaining modes.
        self._pwrite(target_payload_offset, payload, do_fsync=True)

        if fault_mode == CrashFaultMode.TEAR_MID_SUPERBLOCK:
            # Power loss tears the inactive superblock mid-sector (corrupting header_crc32).
            encoded_commit = bytearray(encode_superblock(committed_sb))
            tear_pos = rng.randint(16, 96)
            for idx in range(tear_pos, min(SUPERBLOCK_HEADER_BYTES, tear_pos + 32)):
                encoded_commit[idx] = 0xFF
            self._pwrite(target_sb_offset, bytes(encoded_commit), do_fsync=False)
            cut_res = on_power_cut(f"mid-superblock-tear byte={tear_pos} slot={slot_tag}")
            return target_slot, next_gen, False, cut_res

        # CLEAN_COMMIT_HARD_CUT: finish atomic superblock + journal commit, then yank power!
        self._pwrite(target_sb_offset, encode_superblock(committed_sb), do_fsync=True)
        commit_jrn = encode_journal_entry(
            tx_id=next_tx,
            target_slot=target_slot,
            state=JRN_STATE_COMMITTED,
            generation=next_gen,
            payload_len=len(payload),
            payload_sha256=payload_sha,
            timestamp_ms=now_ms,
        )
        self._pwrite(jrn_off, commit_jrn, do_fsync=True)
        cut_res = on_power_cut(f"post-commit-hard-cut slot={slot_tag} gen={next_gen}")
        return target_slot, next_gen, True, cut_res

    def recover_and_fsck(self, repair: bool = True) -> FsckReport:
        """
        Idempotently verifies both `WMOSAB01` slots directly from raw disk bytes,
        selects the highest valid committed generation, and optionally cleans up
        uncommitted journal records and torn inactive superblocks.
        """
        raw = self.read_all()
        ver_a = verify_slot_from_image_bytes(raw, 0)
        ver_b = verify_slot_from_image_bytes(raw, 1)

        valid_slots: List[SlotVerification] = [v for v in (ver_a, ver_b) if v.valid]
        issues: List[str] = []
        repaired: List[int] = []
        aborted_jrn = 0

        if not valid_slots:
            issues.append(f"Slot A invalid: {ver_a.reason}")
            issues.append(f"Slot B invalid: {ver_b.reason}")
            return FsckReport(
                clean=False,
                active_slot_id=None,
                active_generation=0,
                active_crc32="00000000",
                active_sha256="",
                slot_a=ver_a,
                slot_b=ver_b,
                journal_aborted_count=0,
                repaired_slots=(),
                issues=tuple(issues),
            )

        best = max(valid_slots, key=lambda v: v.superblock.generation if v.superblock else -1)
        assert best.superblock is not None
        active_sb = best.superblock

        if repair:
            # 1. Reconcile any uncommitted INTENT journal entries by marking them ABORTED.
            for idx in range(JOURNAL_SECTOR_COUNT):
                off = JOURNAL_OFFSET + idx * SECTOR_SIZE
                entry = decode_journal_entry(raw[off : off + SECTOR_SIZE])
                if entry is not None and entry["crc_ok"] and entry["state"] == JRN_STATE_INTENT:
                    aborted = encode_journal_entry(
                        tx_id=entry["tx_id"],
                        target_slot=entry["target_slot"],
                        state=JRN_STATE_ABORTED,
                        generation=entry["generation"],
                        payload_len=entry["payload_len"],
                        payload_sha256=bytes.fromhex(entry["payload_sha256"]),
                        timestamp_ms=int(time.time() * 1000),
                    )
                    self._pwrite(off, aborted, do_fsync=True)
                    aborted_jrn += 1

            # 2. Quarantine any torn inactive slot so subsequent boot scans stay clean & deterministic.
            inactive_ver = ver_b if active_sb.slot_id == 0 else ver_a
            if not inactive_ver.valid:
                inactive_sb_off = SLOT_A_SB_OFFSET if inactive_ver.slot_id == 0 else SLOT_B_SB_OFFSET
                sector = raw[inactive_sb_off : inactive_sb_off + SECTOR_SIZE]
                if any(b != 0 for b in sector):
                    self._pwrite(inactive_sb_off, b"\x00" * SECTOR_SIZE, do_fsync=True)
                    repaired.append(inactive_ver.slot_id)

            # Re-read from disk to confirm post-repair consistency.
            raw = self.read_all()
            ver_a = verify_slot_from_image_bytes(raw, 0)
            ver_b = verify_slot_from_image_bytes(raw, 1)
            active_ver = ver_a if active_sb.slot_id == 0 else ver_b
            if not active_ver.valid or active_ver.superblock is None:
                issues.append("Active slot verification failed after repair")
                return FsckReport(
                    clean=False,
                    active_slot_id=None,
                    active_generation=0,
                    active_crc32="00000000",
                    active_sha256="",
                    slot_a=ver_a,
                    slot_b=ver_b,
                    journal_aborted_count=aborted_jrn,
                    repaired_slots=tuple(repaired),
                    issues=tuple(issues),
                )
            active_sb = active_ver.superblock

        return FsckReport(
            clean=len(issues) == 0,
            active_slot_id=active_sb.slot_id,
            active_generation=active_sb.generation,
            active_crc32=f"{active_sb.payload_crc32:08x}",
            active_sha256=active_sb.payload_sha256.hex(),
            slot_a=ver_a,
            slot_b=ver_b,
            journal_aborted_count=aborted_jrn,
            repaired_slots=tuple(repaired),
            issues=tuple(issues),
        )


# ---------------------------------------------------------------------------
# Pluggable Power Controllers
# ---------------------------------------------------------------------------


class PowerController(abc.ABC):
    """Abstract interface for physical and virtual power-cut controllers."""

    @abc.abstractmethod
    def power_off(self, reason: str = "") -> PowerActionResult:
        """Immediately removes power from the target DUT or VM."""

    @abc.abstractmethod
    def power_on(self, reason: str = "") -> PowerActionResult:
        """Restores power to the target DUT or VM."""

    @abc.abstractmethod
    def status(self) -> PowerState:
        """Queries the current outlet or VM power state."""

    def power_cycle(
        self, off_delay_sec: float = 0.0, reason: str = ""
    ) -> Tuple[PowerActionResult, PowerActionResult]:
        off_res = self.power_off(reason=reason)
        if off_delay_sec > 0.0:
            time.sleep(off_delay_sec)
        on_res = self.power_on(reason=reason)
        return off_res, on_res

    def close(self) -> None:
        return None


class SimulatedPdu(PowerController):
    """Deterministic in-process PDU controller for CI and host burn-in testing."""

    def __init__(self, outlet: str = "sim-0", off_delay_sec: float = 0.0) -> None:
        self.outlet = outlet
        self.off_delay_sec = max(0.0, off_delay_sec)
        self._state = PowerState.ON
        self.cut_count = 0
        self.on_count = 0
        self.events: List[PowerActionResult] = []

    def power_off(self, reason: str = "") -> PowerActionResult:
        t0 = time.monotonic()
        self._state = PowerState.OFF
        self.cut_count += 1
        latency_ms = (time.monotonic() - t0) * 1000.0
        res = PowerActionResult(
            controller="SimulatedPdu",
            outlet=self.outlet,
            action="power_off",
            state=self._state,
            latency_ms=round(latency_ms, 3),
            ok=True,
            detail=reason or "simulated relay open",
        )
        self.events.append(res)
        return res

    def power_on(self, reason: str = "") -> PowerActionResult:
        t0 = time.monotonic()
        if self.off_delay_sec > 0.0:
            time.sleep(self.off_delay_sec)
        self._state = PowerState.ON
        self.on_count += 1
        latency_ms = (time.monotonic() - t0) * 1000.0
        res = PowerActionResult(
            controller="SimulatedPdu",
            outlet=self.outlet,
            action="power_on",
            state=self._state,
            latency_ms=round(latency_ms, 3),
            ok=True,
            detail=reason or "simulated relay closed",
        )
        self.events.append(res)
        return res

    def status(self) -> PowerState:
        return self._state


class HttpSmartPdu(PowerController):
    """
    REST smart-PDU / outlet controller supporting Shelly (Gen2/Pro RPC and Gen1),
    Tasmota (`/cm`), and APC Switched Rack PDU REST APIs via Python stdlib `urllib`.
    """

    SUPPORTED_VENDORS = ("shelly", "shelly-gen1", "tasmota", "apc")

    def __init__(
        self,
        base_url: str,
        vendor: str = "shelly",
        outlet: int = 0,
        username: Optional[str] = None,
        password: Optional[str] = None,
        auth_token: Optional[str] = None,
        timeout_sec: float = 5.0,
        retries: int = 2,
        insecure_tls: bool = False,
        bypass_proxy: bool = True,
    ) -> None:
        normalized_vendor = vendor.strip().lower()
        if normalized_vendor not in self.SUPPORTED_VENDORS:
            raise ValueError(
                f"Unsupported PDU vendor {vendor!r}; expected one of {self.SUPPORTED_VENDORS}"
            )
        parsed = urllib.parse.urlparse(base_url.strip())
        if parsed.scheme not in ("http", "https") or not parsed.netloc:
            raise ValueError(f"Invalid PDU base_url {base_url!r} (expected http:// or https://)")
        if outlet < 0:
            raise ValueError(f"Outlet index must be >= 0, got {outlet}")

        self.base_url = base_url.strip().rstrip("/")
        self.vendor = normalized_vendor
        self.outlet = outlet
        self.username = username
        self.password = password
        self.auth_token = auth_token
        self.timeout_sec = max(0.5, timeout_sec)
        self.retries = max(0, retries)
        self.bypass_proxy = bypass_proxy
        self._ssl_ctx = ssl._create_unverified_context() if insecure_tls else None
        handlers: List[Any] = []
        if bypass_proxy:
            handlers.append(urllib.request.ProxyHandler({}))
        if self._ssl_ctx is not None:
            handlers.append(urllib.request.HTTPSHandler(context=self._ssl_ctx))
        self._opener = urllib.request.build_opener(*handlers)

    def _auth_headers(self) -> Dict[str, str]:
        headers = {"User-Agent": "WMOS-PDU-Burnin/1.0"}
        if self.auth_token:
            headers["Authorization"] = f"Bearer {self.auth_token}"
        elif self.username is not None:
            raw = f"{self.username}:{self.password or ''}".encode("utf-8")
            headers["Authorization"] = "Basic " + base64.b64encode(raw).decode("ascii")
        return headers

    def _request_json(
        self,
        method: str,
        path_and_query: str,
        body: Optional[Dict[str, Any]] = None,
    ) -> Tuple[int, Dict[str, Any], str]:
        url = f"{self.base_url}{path_and_query}"
        headers = self._auth_headers()
        payload_bytes: Optional[bytes] = None
        if body is not None:
            payload_bytes = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"

        last_err: Optional[Exception] = None
        for attempt in range(self.retries + 1):
            req = urllib.request.Request(url=url, data=payload_bytes, headers=headers, method=method)
            try:
                with self._opener.open(req, timeout=self.timeout_sec) as resp:
                    status_code = int(resp.getcode() or 200)
                    raw_text = resp.read().decode("utf-8", errors="replace")
                    parsed: Dict[str, Any] = {}
                    if raw_text.strip().startswith("{"):
                        try:
                            obj = json.loads(raw_text)
                            if isinstance(obj, dict):
                                parsed = obj
                        except ValueError:
                            parsed = {}
                    return status_code, parsed, raw_text
            except (urllib.error.URLError, TimeoutError, OSError) as exc:
                last_err = exc
                if attempt < self.retries:
                    time.sleep(0.2 * (attempt + 1))
        raise PduTransportError(f"{self.vendor} PDU request failed ({method} {url}): {last_err}")

    def _build_command(self, turn_on: bool) -> Tuple[str, str, Optional[Dict[str, Any]]]:
        if self.vendor == "shelly":
            val = "true" if turn_on else "false"
            return "GET", f"/rpc/Switch.Set?id={self.outlet}&on={val}", None
        if self.vendor == "shelly-gen1":
            val = "on" if turn_on else "off"
            return "GET", f"/relay/{self.outlet}?turn={val}", None
        if self.vendor == "tasmota":
            # Tasmota relays are 1-indexed (Power1, Power2, ...)
            idx = self.outlet + 1
            cmd = f"Power{idx}%20{'ON' if turn_on else 'OFF'}"
            qs = f"cmnd={cmd}"
            if self.username and self.password is not None:
                u = urllib.parse.quote(self.username, safe="")
                p = urllib.parse.quote(self.password, safe="")
                qs = f"user={u}&password={p}&{qs}"
            return "GET", f"/cm?{qs}", None
        # APC Switched Rack PDU REST API
        return (
            "POST",
            f"/api/v1/outlets/{self.outlet}/command",
            {"command": "on" if turn_on else "off"},
        )

    def _switch(self, turn_on: bool, reason: str) -> PowerActionResult:
        t0 = time.monotonic()
        method, path_q, body = self._build_command(turn_on)
        code, data, raw = self._request_json(method, path_q, body)
        latency_ms = (time.monotonic() - t0) * 1000.0
        ok = 200 <= code < 300
        if not ok:
            raise PduTransportError(f"HTTP {code} from {self.vendor} PDU: {raw[:200]}")
        state = PowerState.ON if turn_on else PowerState.OFF
        detail = f"vendor={self.vendor} http={code} reason={reason or 'cycle'}"
        if data:
            detail += f" keys={','.join(sorted(data.keys())[:4])}"
        return PowerActionResult(
            controller=f"HttpSmartPdu({self.vendor})",
            outlet=str(self.outlet),
            action="power_on" if turn_on else "power_off",
            state=state,
            latency_ms=round(latency_ms, 3),
            ok=True,
            detail=detail,
        )

    def power_off(self, reason: str = "") -> PowerActionResult:
        return self._switch(False, reason)

    def power_on(self, reason: str = "") -> PowerActionResult:
        return self._switch(True, reason)

    def status(self) -> PowerState:
        if self.vendor == "shelly":
            _, data, _ = self._request_json("GET", f"/rpc/Switch.GetStatus?id={self.outlet}")
            if "output" in data:
                return PowerState.ON if bool(data["output"]) else PowerState.OFF
            return PowerState.UNKNOWN
        if self.vendor == "shelly-gen1":
            _, data, _ = self._request_json("GET", f"/relay/{self.outlet}")
            if "ison" in data:
                return PowerState.ON if bool(data["ison"]) else PowerState.OFF
            return PowerState.UNKNOWN
        if self.vendor == "tasmota":
            idx = self.outlet + 1
            _, data, _ = self._request_json("GET", f"/cm?cmnd=Power{idx}")
            val = str(data.get(f"POWER{idx}", data.get("POWER", ""))).upper()
            if val == "ON":
                return PowerState.ON
            if val == "OFF":
                return PowerState.OFF
            return PowerState.UNKNOWN
        _, data, _ = self._request_json("GET", f"/api/v1/outlets/{self.outlet}")
        val = str(data.get("state", data.get("status", ""))).lower()
        if val in ("on", "powered_on", "1", "true"):
            return PowerState.ON
        if val in ("off", "powered_off", "0", "false"):
            return PowerState.OFF
        return PowerState.UNKNOWN


class QemuHardKillController(PowerController):
    """
    Virtual machine hard-power-loss controller.

    Launches a QEMU instance (or custom command), captures its serial stdout stream
    for boot-marker verification, and simulates an abrupt electrical power cut via
    POSIX `SIGKILL` (or Windows `TerminateProcess`) with zero graceful shutdown.
    """

    def __init__(
        self,
        command: Sequence[str],
        boot_marker: str = "[wmos]",
        boot_timeout_sec: float = 20.0,
        cwd: Optional[pathlib.Path] = None,
    ) -> None:
        if not command:
            raise ValueError("QemuHardKillController requires a non-empty command list")
        self.command = list(command)
        self.boot_marker = boot_marker
        self.boot_timeout_sec = max(0.5, boot_timeout_sec)
        self.cwd = str(cwd) if cwd is not None else None
        self._proc: Optional[subprocess.Popen[bytes]] = None
        self._output_lines: List[str] = []
        self._output_lock = threading.Lock()
        self._marker_event = threading.Event()
        self._reader_thread: Optional[threading.Thread] = None
        self.kill_count = 0
        self.boot_count = 0

    @classmethod
    def for_wmos_image(
        cls,
        image_path: pathlib.Path,
        qemu_bin: str = "qemu-system-x86_64",
        ovmf_path: Optional[pathlib.Path] = None,
        ram_mb: int = 256,
        cpus: int = 2,
        boot_marker: str = "[wmos]",
        boot_timeout_sec: float = 30.0,
    ) -> "QemuHardKillController":
        cmd: List[str] = [
            qemu_bin,
            "-M",
            "q35",
            "-m",
            f"{ram_mb}M",
            "-smp",
            str(cpus),
            "-display",
            "none",
            "-no-reboot",
            "-serial",
            "stdio",
            "-drive",
            f"file={image_path},format=raw,if=none,id=drv0,cache=none",
            "-device",
            "nvme,serial=WMOSBURNIN,drive=drv0",
        ]
        if ovmf_path is not None:
            cmd.extend(["-drive", f"if=pflash,format=raw,readonly=on,file={ovmf_path}"])
        return cls(
            command=cmd,
            boot_marker=boot_marker,
            boot_timeout_sec=boot_timeout_sec,
        )

    def _drain_stdout(self, proc: subprocess.Popen[bytes]) -> None:
        assert proc.stdout is not None
        try:
            for raw_line in iter(proc.stdout.readline, b""):
                text = raw_line.decode("utf-8", errors="replace").rstrip("\r\n")
                with self._output_lock:
                    self._output_lines.append(text)
                    if len(self._output_lines) > 2000:
                        self._output_lines = self._output_lines[-1000:]
                if self.boot_marker and self.boot_marker in text:
                    self._marker_event.set()
        except OSError:
            pass

    def recent_serial_lines(self, limit: int = 40) -> List[str]:
        with self._output_lock:
            return list(self._output_lines[-limit:])

    def power_on(self, reason: str = "") -> PowerActionResult:
        t0 = time.monotonic()
        if self._proc is not None and self._proc.poll() is None:
            self.power_off(reason="pre-restart cleanup")

        self._marker_event.clear()
        with self._output_lock:
            self._output_lines.clear()

        try:
            proc = subprocess.Popen(
                self.command,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                stdin=subprocess.DEVNULL,
                cwd=self.cwd,
            )
        except OSError as exc:
            raise PduTransportError(f"Failed to launch QEMU command {self.command[0]!r}: {exc}") from exc

        self._proc = proc
        self.boot_count += 1
        self._reader_thread = threading.Thread(
            target=self._drain_stdout, args=(proc,), name="qemu-serial-reader", daemon=True
        )
        self._reader_thread.start()

        marker_seen = True
        if self.boot_marker:
            deadline = time.monotonic() + self.boot_timeout_sec
            while time.monotonic() < deadline:
                if self._marker_event.wait(timeout=0.05):
                    break
                if proc.poll() is not None:
                    break
            marker_seen = self._marker_event.is_set()

        latency_ms = (time.monotonic() - t0) * 1000.0
        if not marker_seen:
            tail = " | ".join(self.recent_serial_lines(5))
            return PowerActionResult(
                controller="QemuHardKillController",
                outlet=f"pid:{proc.pid}",
                action="power_on",
                state=self.status(),
                latency_ms=round(latency_ms, 3),
                ok=False,
                detail=f"boot marker {self.boot_marker!r} not seen within {self.boot_timeout_sec}s; tail={tail}",
            )

        return PowerActionResult(
            controller="QemuHardKillController",
            outlet=f"pid:{proc.pid}",
            action="power_on",
            state=PowerState.ON,
            latency_ms=round(latency_ms, 3),
            ok=True,
            detail=f"booted pid={proc.pid} marker={self.boot_marker!r} reason={reason or 'start'}",
        )

    def power_off(self, reason: str = "") -> PowerActionResult:
        t0 = time.monotonic()
        proc = self._proc
        if proc is None:
            return PowerActionResult(
                controller="QemuHardKillController",
                outlet="pid:none",
                action="power_off",
                state=PowerState.OFF,
                latency_ms=0.0,
                ok=True,
                detail="no active VM process",
            )

        pid = proc.pid
        kill_method = "already-exited"
        if proc.poll() is None:
            if hasattr(signal, "SIGKILL") and os.name != "nt":
                os.kill(pid, signal.SIGKILL)
                kill_method = "SIGKILL"
            else:
                proc.kill()
                kill_method = "TerminateProcess"
            try:
                proc.wait(timeout=5.0)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5.0)
            self.kill_count += 1

        if self._reader_thread is not None:
            self._reader_thread.join(timeout=1.0)
            self._reader_thread = None
        if proc.stdout is not None:
            try:
                proc.stdout.close()
            except OSError:
                pass

        rc = proc.returncode
        self._proc = None
        latency_ms = (time.monotonic() - t0) * 1000.0
        return PowerActionResult(
            controller="QemuHardKillController",
            outlet=f"pid:{pid}",
            action="power_off",
            state=PowerState.OFF,
            latency_ms=round(latency_ms, 3),
            ok=True,
            detail=f"{kill_method} pid={pid} rc={rc} reason={reason or 'hard-cut'}",
        )

    def status(self) -> PowerState:
        if self._proc is None:
            return PowerState.OFF
        return PowerState.ON if self._proc.poll() is None else PowerState.OFF

    def close(self) -> None:
        if self._proc is not None:
            self.power_off(reason="controller close")


# ---------------------------------------------------------------------------
# Burn-in Runner Engine
# ---------------------------------------------------------------------------


def run_burnin_cycles(
    disk: DualSlotDiskImage,
    controller: PowerController,
    mode: str,
    cycles: int,
    seed: int = DEFAULT_SEED,
    off_delay_sec: float = 0.0,
    boot_wait_sec: float = 0.0,
    duration_hours: Optional[float] = None,
    kill_delay_sec: float = 0.0,
    external_fsck_cmd: Optional[Sequence[str]] = None,
) -> BurninSummary:
    """
    Executes `cycles` (or until `duration_hours` elapses) of deterministic
    hard-power-cut + mid-write tear + recovery cycles, verifying CRC32, SHA-256,
    idempotent fsck, and zero data loss on every single power-on.
    """
    if cycles < 1:
        raise ValueError(f"cycles must be >= 1, got {cycles}")

    rng = random.Random(seed)
    t_start = time.monotonic()
    deadline = (t_start + duration_hours * 3600.0) if (duration_hours and duration_hours > 0.0) else None

    if not disk.path.exists() or disk.path.stat().st_size < DEFAULT_IMAGE_BYTES:
        init_rep = disk.initialize()
        if not init_rep.clean:
            raise RuntimeError(f"Initial WMOSAB01 image failed verification: {init_rep.issues}")

    records_out: List[CycleRecord] = []
    reboot_count = 0
    power_cuts = 0
    mid_write_tears = 0
    clean_commits = 0
    rollbacks_verified = 0
    fsck_clean_passes = 0
    fsck_failures = 0
    crc32_checks_passed = 0
    sha256_checks_passed = 0
    integrity_passes = 0
    data_loss_events = 0

    for cycle_idx in range(1, cycles + 1):
        if deadline is not None and time.monotonic() >= deadline:
            break

        c_t0 = time.monotonic()
        before_sb, before_state = disk.read_active_state()
        before_crc = f"{before_sb.payload_crc32:08x}"
        before_sha = before_sb.payload_sha256.hex()

        fault_mode = FAULT_ROTATION[(cycle_idx - 1) % len(FAULT_ROTATION)]
        is_tear = fault_mode != CrashFaultMode.CLEAN_COMMIT_HARD_CUT

        new_records = dict(before_state.get("records", {}))
        new_records["last_cycle"] = str(cycle_idx)
        new_records["fault_mode"] = fault_mode.value
        new_records["nonce"] = f"{rng.getrandbits(64):016x}"

        # For QEMU mode, ensure guest is booted and running before injecting mid-I/O SIGKILL.
        if mode == "qemu" and controller.status() != PowerState.ON:
            boot_res = controller.power_on(reason=f"cycle-{cycle_idx}-preboot")
            if not boot_res.ok:
                fsck_failures += 1
                records_out.append(
                    CycleRecord(
                        cycle=cycle_idx,
                        fault_mode=fault_mode.value,
                        target_slot="B" if before_sb.slot_id == 0 else "A",
                        expected_commit=not is_tear,
                        active_slot_before=before_sb.slot_name,
                        active_slot_after=before_sb.slot_name,
                        generation_before=before_sb.generation,
                        generation_after=before_sb.generation,
                        active_crc32=before_crc,
                        active_sha256_prefix=before_sha[:16],
                        fsck_clean=False,
                        idempotent_fsck_clean=False,
                        integrity_ok=False,
                        data_loss=False,
                        rollback_verified=False,
                        power_off_ms=0.0,
                        power_on_ms=boot_res.latency_ms,
                        duration_ms=round((time.monotonic() - c_t0) * 1000.0, 3),
                        notes=boot_res.detail,
                    )
                )
                continue
            if kill_delay_sec > 0.0:
                time.sleep(kill_delay_sec)

        def _cut_callback(reason: str) -> PowerActionResult:
            return controller.power_off(reason=f"cycle={cycle_idx} {reason}")

        target_slot_id, next_gen, expect_commit, off_res = disk.execute_write_with_fault(
            new_records=new_records,
            fault_mode=fault_mode,
            rng=rng,
            on_power_cut=_cut_callback,
        )
        power_cuts += 1
        if is_tear:
            mid_write_tears += 1

        if off_delay_sec > 0.0:
            time.sleep(off_delay_sec)

        on_res = controller.power_on(reason=f"cycle={cycle_idx} recovery-boot")
        reboot_count += 1
        if boot_wait_sec > 0.0:
            time.sleep(boot_wait_sec)

        # Power-on recovery + fsck + idempotent second fsck pass.
        fsck_first = disk.recover_and_fsck(repair=True)
        fsck_second = disk.recover_and_fsck(repair=False)

        ext_fsck_ok = True
        ext_fsck_note = ""
        if external_fsck_cmd:
            proc = subprocess.run(
                list(external_fsck_cmd),
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                check=False,
            )
            ext_fsck_ok = proc.returncode == 0
            if not ext_fsck_ok:
                ext_fsck_note = f"external fsck rc={proc.returncode}"

        fsck_ok = fsck_first.clean and fsck_second.clean and ext_fsck_ok and on_res.ok
        idempotent_ok = (
            fsck_second.clean
            and fsck_second.active_slot_id == fsck_first.active_slot_id
            and fsck_second.active_generation == fsck_first.active_generation
            and fsck_second.active_sha256 == fsck_first.active_sha256
        )

        if fsck_ok and idempotent_ok:
            fsck_clean_passes += 1
        else:
            fsck_failures += 1

        active_after_ver = (
            fsck_second.slot_a if fsck_second.active_slot_id == 0 else fsck_second.slot_b
        )
        if active_after_ver.crc32_ok:
            crc32_checks_passed += 1
        if active_after_ver.sha256_ok:
            sha256_checks_passed += 1

        after_slot_name = "A" if fsck_second.active_slot_id == 0 else ("B" if fsck_second.active_slot_id == 1 else "NONE")
        target_slot_name = "A" if target_slot_id == 0 else "B"

        # Verify zero data loss & expected generation outcome.
        rollback_ok = False
        if expect_commit:
            expected_gen = next_gen
            expected_slot = target_slot_id
            state_matches = (
                fsck_second.active_slot_id == expected_slot
                and fsck_second.active_generation == expected_gen
                and active_after_ver.valid
            )
            if state_matches:
                clean_commits += 1
            data_loss = not state_matches
        else:
            # Mid-write tear MUST roll back with bit-identical CRC32 + SHA-256 to pre-write slot!
            rollback_ok = (
                fsck_second.active_slot_id == before_sb.slot_id
                and fsck_second.active_generation == before_sb.generation
                and fsck_second.active_crc32 == before_crc
                and fsck_second.active_sha256 == before_sha
                and active_after_ver.valid
            )
            if rollback_ok:
                rollbacks_verified += 1
            data_loss = not rollback_ok

        integrity_ok = fsck_ok and idempotent_ok and (not data_loss) and active_after_ver.crc32_ok and active_after_ver.sha256_ok
        if integrity_ok:
            integrity_passes += 1
        if data_loss:
            data_loss_events += 1

        notes_parts: List[str] = []
        if not on_res.ok:
            notes_parts.append(on_res.detail)
        if ext_fsck_note:
            notes_parts.append(ext_fsck_note)
        if fsck_first.issues:
            notes_parts.append("; ".join(fsck_first.issues))

        records_out.append(
            CycleRecord(
                cycle=cycle_idx,
                fault_mode=fault_mode.value,
                target_slot=target_slot_name,
                expected_commit=expect_commit,
                active_slot_before=before_sb.slot_name,
                active_slot_after=after_slot_name,
                generation_before=before_sb.generation,
                generation_after=fsck_second.active_generation,
                active_crc32=fsck_second.active_crc32,
                active_sha256_prefix=fsck_second.active_sha256[:16],
                fsck_clean=fsck_ok,
                idempotent_fsck_clean=idempotent_ok,
                integrity_ok=integrity_ok,
                data_loss=data_loss,
                rollback_verified=rollback_ok,
                power_off_ms=off_res.latency_ms,
                power_on_ms=on_res.latency_ms,
                duration_ms=round((time.monotonic() - c_t0) * 1000.0, 3),
                notes=" | ".join(notes_parts),
            )
        )

    elapsed_sec = max(1e-6, time.monotonic() - t_start)
    elapsed_hours = elapsed_sec / 3600.0
    completed = len(records_out)
    failure_count = (completed - integrity_passes) + data_loss_events + fsck_failures
    censored = failure_count == 0
    mtbf_cycles = float(completed) if censored else round(completed / failure_count, 3)
    mtbf_hours = round(elapsed_hours if censored else (elapsed_hours / failure_count), 6)

    final_fsck = disk.recover_and_fsck(repair=False)
    final_slot = "A" if final_fsck.active_slot_id == 0 else ("B" if final_fsck.active_slot_id == 1 else "NONE")
    passed = (
        completed == cycles or (deadline is not None and completed > 0)
    ) and failure_count == 0 and data_loss_events == 0 and integrity_passes == completed and fsck_clean_passes == completed

    return BurninSummary(
        passed=passed,
        mode=mode,
        seed=f"0x{seed:016x}",
        cycles_requested=cycles,
        cycles_completed=completed,
        reboot_count=reboot_count,
        power_cuts_injected=power_cuts,
        mid_write_tears_injected=mid_write_tears,
        clean_commits_persisted=clean_commits,
        rollbacks_verified=rollbacks_verified,
        fsck_clean_passes=fsck_clean_passes,
        fsck_failures=fsck_failures,
        crc32_checks_passed=crc32_checks_passed,
        sha256_checks_passed=sha256_checks_passed,
        integrity_passes=integrity_passes,
        data_loss_events=data_loss_events,
        failure_count=failure_count,
        elapsed_seconds=round(elapsed_sec, 4),
        mtbf_cycles=mtbf_cycles,
        mtbf_hours=mtbf_hours,
        mtbf_censored_zero_failures=censored,
        final_active_slot=final_slot,
        final_generation=final_fsck.active_generation,
        final_crc32=final_fsck.active_crc32,
        final_sha256=final_fsck.active_sha256,
        cycles=tuple(records_out),
    )


# ---------------------------------------------------------------------------
# Self-Test Loopback HTTP PDU Mock Server & Verification Suite
# ---------------------------------------------------------------------------


class _LoopbackPduState:
    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.outlets: Dict[str, bool] = {"0": True, "1": True}
        self.requests: List[Tuple[str, str]] = []


def _start_loopback_pdu_server() -> Tuple[http.server.ThreadingHTTPServer, _LoopbackPduState, str]:
    state = _LoopbackPduState()

    class _Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
            return None

        def _send_json(self, code: int, obj: Dict[str, Any]) -> None:
            raw = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self) -> None:  # noqa: N802
            parsed = urllib.parse.urlparse(self.path)
            qs = urllib.parse.parse_qs(parsed.query)
            with state.lock:
                state.requests.append(("GET", self.path))
                if parsed.path == "/rpc/Switch.Set":
                    oid = qs.get("id", ["0"])[0]
                    val = qs.get("on", ["false"])[0].lower() == "true"
                    prev = state.outlets.get(oid, True)
                    state.outlets[oid] = val
                    self._send_json(200, {"was_on": prev, "output": val})
                    return
                if parsed.path == "/rpc/Switch.GetStatus":
                    oid = qs.get("id", ["0"])[0]
                    self._send_json(200, {"id": int(oid), "output": state.outlets.get(oid, True)})
                    return
                if parsed.path.startswith("/relay/"):
                    oid = parsed.path.split("/")[-1]
                    if "turn" in qs:
                        state.outlets[oid] = qs["turn"][0].lower() == "on"
                    self._send_json(200, {"ison": state.outlets.get(oid, True)})
                    return
                if parsed.path == "/cm":
                    cmnd = qs.get("cmnd", [""])[0]
                    parts = cmnd.split()
                    key = parts[0].upper() if parts else "POWER1"
                    oid = str(max(0, int(key.replace("POWER", "") or "1") - 1))
                    if len(parts) >= 2:
                        state.outlets[oid] = parts[1].upper() == "ON"
                    self._send_json(200, {key: "ON" if state.outlets.get(oid, True) else "OFF"})
                    return
                if parsed.path.startswith("/api/v1/outlets/"):
                    oid = parsed.path.split("/")[-1]
                    self._send_json(200, {"outlet": oid, "state": "on" if state.outlets.get(oid, True) else "off"})
                    return
            self._send_json(404, {"error": "unknown endpoint"})

        def do_POST(self) -> None:  # noqa: N802
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length > 0 else b"{}"
            body = json.loads(raw.decode("utf-8"))
            with state.lock:
                state.requests.append(("POST", self.path))
                if self.path.startswith("/api/v1/outlets/") and self.path.endswith("/command"):
                    oid = self.path.split("/")[-2]
                    cmd = str(body.get("command", "")).lower()
                    if cmd in ("on", "off"):
                        state.outlets[oid] = cmd == "on"
                        self._send_json(200, {"outlet": oid, "state": cmd})
                        return
            self._send_json(400, {"error": "bad command"})

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, name="pdu-selftest-http", daemon=True)
    thread.start()
    return server, state, f"http://127.0.0.1:{port}"


def _verify_http_pdu_controllers() -> Tuple[bool, List[str]]:
    errors: List[str] = []
    server, _state, base_url = _start_loopback_pdu_server()
    try:
        for vendor in HttpSmartPdu.SUPPORTED_VENDORS:
            pdu = HttpSmartPdu(base_url=base_url, vendor=vendor, outlet=0, username="lab", password="secret")
            off_res = pdu.power_off(reason=f"selftest-{vendor}")
            st_off = pdu.status()
            on_res = pdu.power_on(reason=f"selftest-{vendor}")
            st_on = pdu.status()
            if not (off_res.ok and st_off == PowerState.OFF and on_res.ok and st_on == PowerState.ON):
                errors.append(
                    f"HttpSmartPdu({vendor}) state mismatch: off={st_off.value} on={st_on.value}"
                )
    finally:
        server.shutdown()
        server.server_close()
    return len(errors) == 0, errors


def _verify_qemu_hard_kill_controller() -> Tuple[bool, List[str]]:
    errors: List[str] = []
    mock_cmd = [
        sys.executable,
        "-u",
        "-c",
        "import time; print('[wmos] sysota ab ok active=A confirmed=true', flush=True); time.sleep(30)",
    ]
    ctrl = QemuHardKillController(
        command=mock_cmd,
        boot_marker="[wmos] sysota ab ok",
        boot_timeout_sec=10.0,
    )
    try:
        boot1 = ctrl.power_on(reason="selftest-boot-1")
        if not boot1.ok or ctrl.status() != PowerState.ON:
            errors.append(f"QemuHardKillController initial boot failed: {boot1.detail}")
        cut1 = ctrl.power_off(reason="selftest-mid-io-kill")
        if not cut1.ok or ctrl.status() != PowerState.OFF or ctrl.kill_count != 1:
            errors.append(f"QemuHardKillController hard kill failed: {cut1.detail}")
        boot2 = ctrl.power_on(reason="selftest-boot-2")
        if not boot2.ok or ctrl.status() != PowerState.ON:
            errors.append(f"QemuHardKillController restart failed: {boot2.detail}")
    finally:
        ctrl.close()
    if ctrl.status() != PowerState.OFF:
        errors.append("QemuHardKillController failed to clean up VM process on close")
    return len(errors) == 0, errors


def _verify_negative_corruption_detection(tmp_dir: pathlib.Path) -> Tuple[bool, List[str]]:
    """Proves CRC32/SHA-256 verification rejects a disk image where both slots are corrupted."""
    errors: List[str] = []
    disk = DualSlotDiskImage(tmp_dir / "negative_corrupt.img")
    disk.initialize()
    # Corrupt one byte inside the only valid slot (Slot A) payload.
    raw = bytearray(disk.read_all())
    raw[SLOT_A_PAYLOAD_OFFSET + 8] ^= 0x55
    disk.path.write_bytes(bytes(raw))
    rep = disk.recover_and_fsck(repair=False)
    if rep.clean or rep.active_slot_id is not None:
        errors.append("Verifier failed to reject corrupted sole slot payload")
    if rep.slot_a.crc32_ok or rep.slot_a.sha256_ok:
        errors.append("Corrupted payload erroneously passed CRC32 or SHA-256 check")
    return len(errors) == 0, errors


def run_self_test(seed: int = DEFAULT_SEED, report_json_path: Optional[pathlib.Path] = None, emit_json: bool = False) -> int:
    """
    Runs 25 simulated hard-power-cut + mid-write tear + recovery cycles plus
    negative tamper detection, loopback HttpSmartPdu (4 vendor profiles), and
    QemuHardKillController hard-kill verification.
    """
    with tempfile.TemporaryDirectory(prefix="wmos_pdu_burnin_") as tmp:
        tmp_dir = pathlib.Path(tmp)
        disk = DualSlotDiskImage(tmp_dir / "wmos_ab_selftest.img")
        pdu = SimulatedPdu(outlet="selftest-0", off_delay_sec=0.0)

        summary = run_burnin_cycles(
            disk=disk,
            controller=pdu,
            mode="sim",
            cycles=SELFTEST_CYCLES,
            seed=seed,
        )
        neg_ok, neg_errs = _verify_negative_corruption_detection(tmp_dir)
        http_ok, http_errs = _verify_http_pdu_controllers()
        qemu_ok, qemu_errs = _verify_qemu_hard_kill_controller()

    all_errors = neg_errs + http_errs + qemu_errs
    all_passed = (
        summary.passed
        and summary.cycles_completed == SELFTEST_CYCLES
        and summary.integrity_passes == SELFTEST_CYCLES
        and summary.fsck_clean_passes == SELFTEST_CYCLES
        and summary.data_loss_events == 0
        and neg_ok
        and http_ok
        and qemu_ok
    )

    payload = {
        "self_test_passed": all_passed,
        "marker": "WMOS_PDU_BURNIN_SELFTEST_PASS" if all_passed else "WMOS_PDU_BURNIN_SELFTEST_FAIL",
        "burnin": dataclasses.asdict(summary),
        "controller_checks": {
            "negative_tamper_rejected": neg_ok,
            "http_smart_pdu_vendors_ok": http_ok,
            "http_smart_pdu_vendors": list(HttpSmartPdu.SUPPORTED_VENDORS),
            "qemu_hard_kill_ok": qemu_ok,
            "errors": all_errors,
        },
    }

    if report_json_path is not None:
        report_json_path.parent.mkdir(parents=True, exist_ok=True)
        report_json_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")

    if emit_json:
        print(json.dumps(payload, indent=2))
    else:
        print_summary(summary)
        print(
            f"[wmos_pdu_burnin] controllers: negative_tamper_rejected={neg_ok} "
            f"http_pdu_vendors={len(HttpSmartPdu.SUPPORTED_VENDORS)}/{len(HttpSmartPdu.SUPPORTED_VENDORS) if http_ok else 0} "
            f"qemu_hard_kill={qemu_ok}"
        )
        for err in all_errors:
            print(f"  ERROR: {err}", file=sys.stderr)
        if all_passed:
            print("WMOS_PDU_BURNIN_SELFTEST_PASS")
        else:
            print("WMOS_PDU_BURNIN_SELFTEST_FAIL", file=sys.stderr)

    return 0 if all_passed else 1


# ---------------------------------------------------------------------------
# Report Formatting & CLI Entry Point
# ---------------------------------------------------------------------------


def print_summary(summary: BurninSummary) -> None:
    verdict = "PASS" if summary.passed else "FAIL"
    mtbf_label = (
        f">={summary.mtbf_cycles:.0f} cycles (>={summary.mtbf_hours:.4f}h, 0 failures)"
        if summary.mtbf_censored_zero_failures
        else f"{summary.mtbf_cycles:.2f} cycles ({summary.mtbf_hours:.4f}h)"
    )
    print(
        f"[wmos_pdu_burnin] {verdict} mode={summary.mode} seed={summary.seed} "
        f"cycles={summary.cycles_completed}/{summary.cycles_requested} "
        f"reboots={summary.reboot_count} cuts={summary.power_cuts_injected} "
        f"tears={summary.mid_write_tears_injected} rollbacks={summary.rollbacks_verified} "
        f"commits={summary.clean_commits_persisted}"
    )
    print(
        f"[wmos_pdu_burnin] integrity={summary.integrity_passes}/{summary.cycles_completed} "
        f"fsck_clean={summary.fsck_clean_passes}/{summary.cycles_completed} "
        f"crc32_ok={summary.crc32_checks_passed} sha256_ok={summary.sha256_checks_passed} "
        f"data_loss={summary.data_loss_events} mtbf={mtbf_label} "
        f"final_slot={summary.final_active_slot} gen={summary.final_generation} "
        f"crc32=0x{summary.final_crc32} sha256={summary.final_sha256[:16]} "
        f"elapsed={summary.elapsed_seconds:.3f}s"
    )


def _cmd_inspect(args: argparse.Namespace) -> int:
    img_path = pathlib.Path(args.image)
    if not img_path.exists():
        print(f"ERROR: image not found: {img_path}", file=sys.stderr)
        return 2
    disk = DualSlotDiskImage(img_path)
    report = disk.recover_and_fsck(repair=bool(args.repair))
    out = dataclasses.asdict(report)
    if report.slot_a.superblock is not None:
        out["slot_a"]["superblock"]["magic"] = report.slot_a.superblock.magic.decode("ascii", errors="replace")
        out["slot_a"]["superblock"]["payload_sha256"] = report.slot_a.superblock.payload_sha256.hex()
    if report.slot_b.superblock is not None:
        out["slot_b"]["superblock"]["magic"] = report.slot_b.superblock.magic.decode("ascii", errors="replace")
        out["slot_b"]["superblock"]["payload_sha256"] = report.slot_b.superblock.payload_sha256.hex()

    if args.json:
        print(json.dumps(out, indent=2))
    else:
        status = "CLEAN" if report.clean else "CORRUPT"
        slot_label = "A" if report.active_slot_id == 0 else ("B" if report.active_slot_id == 1 else "NONE")
        print(
            f"[wmos_pdu_burnin] inspect {status} image={img_path} active_slot={slot_label} "
            f"gen={report.active_generation} crc32=0x{report.active_crc32} "
            f"sha256={report.active_sha256[:16]} slotA={report.slot_a.valid}({report.slot_a.reason}) "
            f"slotB={report.slot_b.valid}({report.slot_b.reason})"
        )
    return 0 if report.clean else 1


def parse_command_line(cmd_text: str) -> List[str]:
    """Splits a custom VM command string across Linux and Windows without mangling Windows paths or -flags."""
    if os.name == "nt":
        raw_tokens = shlex.split(cmd_text, posix=False)
        cleaned: List[str] = []
        for tok in raw_tokens:
            if len(tok) >= 2 and tok[0] == tok[-1] and tok[0] in ('"', "'"):
                cleaned.append(tok[1:-1])
            else:
                cleaned.append(tok)
        return cleaned
    return shlex.split(cmd_text, posix=True)


def _cmd_run(args: argparse.Namespace) -> int:
    temp_ctx: Optional[tempfile.TemporaryDirectory[str]] = None
    controller: Optional[PowerController] = None
    try:
        mode = args.mode
        vm_boot_image: Optional[pathlib.Path] = pathlib.Path(args.vm_image) if args.vm_image else None
        ab_img_path: Optional[pathlib.Path] = pathlib.Path(args.ab_image) if args.ab_image else None

        if args.image:
            supplied = pathlib.Path(args.image)
            if mode == "qemu" and vm_boot_image is None and is_gpt_or_mbr_image(supplied):
                vm_boot_image = supplied
            elif ab_img_path is None:
                ab_img_path = supplied

        if ab_img_path is None:
            temp_ctx = tempfile.TemporaryDirectory(prefix="wmos_pdu_run_")
            ab_img_path = pathlib.Path(temp_ctx.name) / "wmos_ab_burnin.img"

        disk = DualSlotDiskImage(ab_img_path)

        if mode == "sim":
            controller = SimulatedPdu(outlet=f"sim-{args.outlet}", off_delay_sec=args.off_delay)
        elif mode == "http-pdu":
            if not args.pdu_url:
                print("ERROR: --pdu-url is required for --mode http-pdu", file=sys.stderr)
                return 2
            controller = HttpSmartPdu(
                base_url=args.pdu_url,
                vendor=args.pdu_vendor,
                outlet=args.outlet,
                username=args.pdu_user,
                password=args.pdu_pass,
                auth_token=args.pdu_token,
                timeout_sec=args.pdu_timeout,
                insecure_tls=bool(args.insecure_tls),
                bypass_proxy=not bool(args.use_system_proxy),
            )
        elif mode == "qemu":
            if args.qemu_cmd:
                controller = QemuHardKillController(
                    command=parse_command_line(args.qemu_cmd),
                    boot_marker=args.boot_marker,
                    boot_timeout_sec=args.boot_timeout,
                )
            else:
                ovmf = pathlib.Path(args.ovmf) if args.ovmf else None
                controller = QemuHardKillController.for_wmos_image(
                    image_path=vm_boot_image or ab_img_path,
                    qemu_bin=args.qemu_bin,
                    ovmf_path=ovmf,
                    ram_mb=args.ram_mb,
                    cpus=args.cpus,
                    boot_marker=args.boot_marker,
                    boot_timeout_sec=args.boot_timeout,
                )
        else:
            print(f"ERROR: unsupported mode {mode!r}", file=sys.stderr)
            return 2

        summary = run_burnin_cycles(
            disk=disk,
            controller=controller,
            mode=mode,
            cycles=args.cycles,
            seed=args.seed,
            off_delay_sec=args.off_delay if mode != "sim" else 0.0,
            boot_wait_sec=args.boot_wait,
            duration_hours=args.duration_hours,
            kill_delay_sec=args.kill_delay,
        )

        if args.report_json:
            rep_path = pathlib.Path(args.report_json)
            rep_path.parent.mkdir(parents=True, exist_ok=True)
            rep_path.write_text(json.dumps(dataclasses.asdict(summary), indent=2) + "\n", encoding="utf-8")

        if args.json:
            print(json.dumps(dataclasses.asdict(summary), indent=2))
        else:
            print_summary(summary)

        return 0 if summary.passed else 1
    except (ValueError, PduTransportError, RuntimeError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1
    finally:
        if controller is not None:
            controller.close()
        if temp_ctx is not None:
            temp_ctx.cleanup()


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="wmos_pdu_burnin.py",
        description="WMOS Automated Real-Hardware & QEMU Hard-Power-Loss / 72-Hour Burn-in Harness",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run 25 simulated hard-power-cut + mid-write tear + recovery cycles and controller self-tests",
    )
    parser.add_argument(
        "--seed",
        type=lambda s: int(s, 0),
        default=DEFAULT_SEED,
        help="Deterministic PRNG seed (decimal or 0x hex)",
    )
    parser.add_argument(
        "--report-json",
        type=str,
        default=None,
        help="Write structured JSON report to this file path",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit structured JSON report to stdout",
    )

    sub = parser.add_subparsers(dest="command")

    p_run = sub.add_parser("run", help="Execute hard-power-cut burn-in cycles")
    p_run.add_argument("--cycles", type=int, default=25, help="Number of power-cut cycles (default: 25)")
    p_run.add_argument(
        "--mode",
        choices=("sim", "qemu", "http-pdu"),
        default="sim",
        help="Power controller backend (sim | qemu | http-pdu)",
    )
    p_run.add_argument("--image", type=str, default=None, help="Path to WMOSAB01 image (or bootable VM image in qemu mode)")
    p_run.add_argument("--vm-image", type=str, default=None, help="Explicit bootable VM disk image for qemu mode")
    p_run.add_argument("--ab-image", type=str, default=None, help="Explicit WMOSAB01 dual-slot disk image path")
    p_run.add_argument("--seed", type=lambda s: int(s, 0), default=DEFAULT_SEED, help="Deterministic PRNG seed")
    p_run.add_argument("--outlet", type=int, default=0, help="PDU outlet index (0-based; Tasmota maps 0 -> Power1)")
    p_run.add_argument("--off-delay", type=float, default=0.0, help="Seconds to hold power OFF before restoring")
    p_run.add_argument("--boot-wait", type=float, default=0.0, help="Extra seconds to wait after power ON")
    p_run.add_argument(
        "--duration-hours",
        type=float,
        default=None,
        help="Optional wall-clock duration cap in hours (e.g. 72 for 72-hour soak)",
    )
    p_run.add_argument("--report-json", type=str, default=None, help="Write structured JSON report to file")
    p_run.add_argument("--json", action="store_true", help="Emit structured JSON report to stdout")

    # HTTP Smart PDU options
    p_run.add_argument(
        "--pdu-vendor",
        choices=HttpSmartPdu.SUPPORTED_VENDORS,
        default="shelly",
        help="HTTP Smart PDU protocol profile (default: shelly)",
    )
    p_run.add_argument("--pdu-url", type=str, default=None, help="Base URL of smart PDU (e.g. http://192.168.50.10)")
    p_run.add_argument("--pdu-user", type=str, default=None, help="HTTP PDU username")
    p_run.add_argument("--pdu-pass", type=str, default=None, help="HTTP PDU password")
    p_run.add_argument("--pdu-token", type=str, default=None, help="HTTP PDU bearer token")
    p_run.add_argument("--pdu-timeout", type=float, default=5.0, help="HTTP PDU request timeout in seconds")
    p_run.add_argument("--insecure-tls", action="store_true", help="Allow self-signed lab TLS certificates")
    p_run.add_argument("--use-system-proxy", action="store_true", help="Route PDU HTTP requests through OS proxy")

    # QEMU Hard-Kill options
    p_run.add_argument("--qemu-bin", type=str, default="qemu-system-x86_64", help="QEMU executable path")
    p_run.add_argument("--ovmf", type=str, default=None, help="Path to UEFI OVMF_CODE firmware file")
    p_run.add_argument("--ram-mb", type=int, default=256, help="QEMU guest RAM in MiB")
    p_run.add_argument("--cpus", type=int, default=2, help="QEMU SMP vCPU count")
    p_run.add_argument("--boot-marker", type=str, default="[wmos]", help="Serial marker indicating guest boot")
    p_run.add_argument("--boot-timeout", type=float, default=30.0, help="Seconds to wait for QEMU boot marker")
    p_run.add_argument("--kill-delay", type=float, default=0.5, help="Seconds after boot marker before SIGKILL")
    p_run.add_argument(
        "--qemu-cmd",
        type=str,
        default=None,
        help="Override full VM command string (advanced/custom QEMU invocations)",
    )

    p_inspect = sub.add_parser("inspect", help="Inspect and verify a WMOSAB01 dual-slot disk image")
    p_inspect.add_argument("--image", type=str, required=True, help="Path to WMOSAB01 disk image")
    p_inspect.add_argument("--repair", action="store_true", help="Clean up torn inactive slot and uncommitted journal")
    p_inspect.add_argument("--json", action="store_true", help="Emit JSON output")

    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        rep = pathlib.Path(args.report_json) if args.report_json else None
        return run_self_test(seed=args.seed, report_json_path=rep, emit_json=bool(args.json))

    if args.command == "run":
        return _cmd_run(args)

    if args.command == "inspect":
        return _cmd_inspect(args)

    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
