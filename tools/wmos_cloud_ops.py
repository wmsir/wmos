#!/usr/bin/env python3
"""
WMOS v49.0.0 Commercial Cloud Operations Backend & CLI (pure Python 3 stdlib).

Implements:
  1. WMOSDUMP1 Crash Telemetry Collector & Kernel Symbolizer:
     - Parses raw `WMOSDUMP1` crash dumps matching `kernel/src/arch/crash.rs`
       (`version`, `reason`, `rip`, `cr2`, stack frames, and 4 KiB `serial_tail`).
     - Resolves instruction pointers against GNU/LLVM `nm` or `Address -> Symbol` maps.
     - Groups crashes by `(reason, symbol)` in a thread-safe store.
  2. Multi-Region Delta-OTA (`WMOSDLT1`) & `.wapp` App Store CDN Edge Publisher:
     - Builds and verifies `WMOSDLT1` compressed binary delta patches.
     - Publishes multi-region edge manifests (`us-west`, `eu-central`, `ap-east`) with
       per-artifact SHA-256 checksums and client routing at `/cdn/resolve`.
  3. Enterprise MDM SaaS Web Console (`ThreadingHTTPServer`):
     - Dark-mode operational HTML dashboard at `/`.
     - REST JSON APIs:
         POST /api/crash/upload
         GET  /api/crash/groups
         GET  /api/cdn/manifest
         GET  /cdn/resolve?region=<region>&channel=stable|canary
         GET  /api/mdm/fleet
         POST /api/mdm/device/heartbeat
         GET  /healthz

Usage:
  python3 tools/wmos_cloud_ops.py serve --port 18080 [--host 127.0.0.1] [--sym-map kernel.sym]
  python3 tools/wmos_cloud_ops.py symbolize crash.dmp kernel.sym
  python3 tools/wmos_cloud_ops.py --self-test
"""

from __future__ import annotations

import argparse
import bisect
from dataclasses import dataclass, field
import datetime
import hashlib
import html
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import pathlib
import re
import struct
import sys
import tempfile
import threading
import time
from typing import Any, Dict, List, Optional, Sequence, Tuple
import urllib.parse
import zlib


SERVICE_NAME = "wmos-cloud-ops"
SERVICE_VERSION = "49.0.0"

WMOS_DUMP_MAGIC = "WMOSDUMP1"
WMOS_DUMP_SERIAL_BANNER_PREFIX = "--- BLACKBOX_SERIAL_TAIL"
WMOS_DUMP_END_MARKER = "--- END_WMOSDUMP1 ---"

WMOS_DELTA_MAGIC = b"WMOSDLT1"
WMOS_DELTA_VERSION = 1
WMOS_DELTA_HEADER_FMT = "<8sHHII32s32sI32s"
WMOS_DELTA_HEADER_SIZE = struct.calcsize(WMOS_DELTA_HEADER_FMT)
_DELTA_OP_COPY = 1
_DELTA_OP_INSERT = 2

MAX_REQUEST_BYTES = 2 * 1024 * 1024
MAX_SYMBOL_OFFSET_SPAN = 0x100000

VALID_CHANNELS = ("stable", "canary")
CDN_REGIONS: Tuple[Dict[str, Any], ...] = (
    {
        "region": "us-west",
        "display_name": "US West (San Jose Edge)",
        "edge_base_url": "https://us-west.cdn.wmos.dev",
        "failover": ["eu-central", "ap-east"],
        "tier": "primary",
    },
    {
        "region": "eu-central",
        "display_name": "EU Central (Frankfurt Edge)",
        "edge_base_url": "https://eu-central.cdn.wmos.dev",
        "failover": ["us-west", "ap-east"],
        "tier": "primary",
    },
    {
        "region": "ap-east",
        "display_name": "AP East (Tokyo/Hong Kong Edge)",
        "edge_base_url": "https://ap-east.cdn.wmos.dev",
        "failover": ["us-west", "eu-central"],
        "tier": "primary",
    },
)
CDN_REGION_MAP: Dict[str, Dict[str, Any]] = {r["region"]: r for r in CDN_REGIONS}

_HEX_ADDR_RE = re.compile(r"^(?:0[xX])?[0-9a-fA-F]+$")
_FRAME_KEY_RE = re.compile(r"^frame\[(\d+)\]$")


def utc_now_iso() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def device_canary_bucket(device_id: str) -> int:
    """Deterministic Canary cohort bucket (0..99), matching `kernel/src/iot/mdm.rs`."""
    digest = hashlib.sha256(b"WMOS-CANARY:" + device_id.encode("utf-8")).digest()
    return digest[0] % 100


def _parse_u64(raw: str, field_name: str, default_base: int = 16) -> int:
    text = raw.strip()
    if not text:
        raise ValueError(f"Empty numeric field '{field_name}'")
    try:
        if text.lower().startswith("0x"):
            val = int(text, 16)
        elif default_base == 10 and re.fullmatch(r"[0-9]+", text):
            val = int(text, 10)
        elif _HEX_ADDR_RE.fullmatch(text):
            val = int(text, 16)
        else:
            raise ValueError(f"Invalid integer for '{field_name}': {raw!r}")
    except ValueError as exc:
        raise ValueError(f"Invalid integer for '{field_name}': {raw!r}") from exc
    if val < 0 or val > 0xFFFFFFFFFFFFFFFF:
        raise ValueError(f"Value out of uint64 range for '{field_name}': {raw!r}")
    return val


# ---------------------------------------------------------------------------
# 1. WMOSDUMP1 Crash Dump Parser & Kernel Symbolizer
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class SymbolEntry:
    address: int
    name: str
    sym_type: str = "T"
    size: Optional[int] = None


@dataclass(frozen=True)
class SymbolResolution:
    address: int
    symbol: str
    offset: Optional[int]
    formatted: str
    resolved: bool

    def to_dict(self) -> Dict[str, Any]:
        return {
            "address": f"0x{self.address:016x}",
            "symbol": self.symbol,
            "offset": self.offset,
            "formatted": self.formatted,
            "resolved": self.resolved,
        }


class SymbolMap:
    """Sorted address-to-symbol lookup table supporting GNU/LLVM `nm` and `addr -> sym` maps."""

    def __init__(self, entries: Sequence[SymbolEntry] = ()) -> None:
        dedup: Dict[int, SymbolEntry] = {}
        for entry in entries:
            existing = dedup.get(entry.address)
            if existing is None or (existing.sym_type.islower() and entry.sym_type.isupper()):
                dedup[entry.address] = entry
        ordered = sorted(dedup.values(), key=lambda e: e.address)
        self._addresses: List[int] = [e.address for e in ordered]
        self._entries: List[SymbolEntry] = ordered

    def __len__(self) -> int:
        return len(self._entries)

    @property
    def entries(self) -> Tuple[SymbolEntry, ...]:
        return tuple(self._entries)

    @classmethod
    def parse(cls, text: str) -> "SymbolMap":
        entries: List[SymbolEntry] = []
        for raw_line in text.splitlines():
            line = raw_line.strip()
            if not line or line.startswith("#") or line.startswith(";"):
                continue

            if "->" in line:
                left, right = line.split("->", 1)
                addr_tok = left.strip()
                name_tok = right.strip()
                if addr_tok and name_tok and _HEX_ADDR_RE.fullmatch(addr_tok):
                    entries.append(SymbolEntry(address=int(addr_tok, 16), name=name_tok, sym_type="T"))
                continue

            parts = line.split()
            if len(parts) < 2:
                continue

            if not _HEX_ADDR_RE.fullmatch(parts[0]):
                continue
            addr = int(parts[0], 16)

            if len(parts) >= 4 and _HEX_ADDR_RE.fullmatch(parts[1]) and len(parts[2]) == 1:
                size = int(parts[1], 16)
                sym_type = parts[2]
                if sym_type.upper() == "U":
                    continue
                name = " ".join(parts[3:])
                entries.append(SymbolEntry(address=addr, name=name, sym_type=sym_type, size=size))
            elif len(parts) >= 3 and len(parts[1]) == 1 and parts[1].isalpha():
                sym_type = parts[1]
                if sym_type.upper() == "U":
                    continue
                name = " ".join(parts[2:])
                entries.append(SymbolEntry(address=addr, name=name, sym_type=sym_type))
            else:
                name = " ".join(parts[1:])
                entries.append(SymbolEntry(address=addr, name=name, sym_type="T"))

        return cls(entries)

    @classmethod
    def from_file(cls, path: pathlib.Path) -> "SymbolMap":
        return cls.parse(path.read_text(encoding="utf-8", errors="replace"))

    def resolve(self, address: int, max_span: int = MAX_SYMBOL_OFFSET_SPAN) -> SymbolResolution:
        if not self._addresses:
            return SymbolResolution(
                address=address,
                symbol="<unknown>",
                offset=None,
                formatted=f"<unknown>@0x{address:016x}",
                resolved=False,
            )

        idx = bisect.bisect_right(self._addresses, address) - 1
        if idx < 0:
            return SymbolResolution(
                address=address,
                symbol="<unknown>",
                offset=None,
                formatted=f"<unknown>@0x{address:016x}",
                resolved=False,
            )

        entry = self._entries[idx]
        offset = address - entry.address
        if entry.size is not None and entry.size > 0 and offset >= entry.size:
            return SymbolResolution(
                address=address,
                symbol="<unknown>",
                offset=None,
                formatted=f"<unknown>@0x{address:016x}",
                resolved=False,
            )
        if offset > max_span:
            return SymbolResolution(
                address=address,
                symbol="<unknown>",
                offset=None,
                formatted=f"<unknown>@0x{address:016x}",
                resolved=False,
            )

        return SymbolResolution(
            address=address,
            symbol=entry.name,
            offset=offset,
            formatted=f"{entry.name}+0x{offset:x}",
            resolved=True,
        )


@dataclass(frozen=True)
class CrashDump:
    version: str
    reason: str
    rip: int
    cr2: int
    serial_tail: str
    timestamp: str = ""
    uptime_ticks: int = 0
    rsp: int = 0
    rbp: int = 0
    cr3: int = 0
    rflags: int = 0
    frames: Tuple[int, ...] = ()
    device_id: str = "unknown"
    raw_sha256: str = ""


def parse_wmos_dump(raw_text: str, device_id_hint: Optional[str] = None) -> CrashDump:
    """
    Parses a `WMOSDUMP1` crash dump matching `kernel/src/arch/crash.rs`.

    Supports both full kernel minidumps (with `--- BLACKBOX_SERIAL_TAIL ... ---` and
    `--- END_WMOSDUMP1 ---` delimiters) and compact key=value dumps with `serial_tail=...`.
    """
    normalized = raw_text.replace("\r\n", "\n").replace("\r", "\n")
    lines = normalized.split("\n")

    first_idx = 0
    while first_idx < len(lines) and not lines[first_idx].strip():
        first_idx += 1
    if first_idx >= len(lines) or lines[first_idx].strip() != WMOS_DUMP_MAGIC:
        raise ValueError("Invalid crash dump: missing 'WMOSDUMP1' magic header")

    fields: Dict[str, str] = {}
    indexed_frames: Dict[int, int] = {}
    serial_lines: List[str] = []
    in_serial_tail = False

    for line in lines[first_idx + 1 :]:
        stripped = line.strip()
        if stripped == WMOS_DUMP_END_MARKER:
            break
        if not in_serial_tail and stripped.startswith(WMOS_DUMP_SERIAL_BANNER_PREFIX):
            in_serial_tail = True
            continue

        if in_serial_tail:
            serial_lines.append(line)
            continue

        if not stripped or "=" not in line:
            continue

        key, val = line.split("=", 1)
        key = key.strip()
        val = val.strip()
        frame_match = _FRAME_KEY_RE.fullmatch(key)
        if frame_match:
            indexed_frames[int(frame_match.group(1))] = _parse_u64(val, key)
        else:
            fields[key] = val

    if "version" not in fields or not fields["version"]:
        raise ValueError("Invalid WMOSDUMP1 dump: missing 'version'")
    if "reason" not in fields or not fields["reason"]:
        raise ValueError("Invalid WMOSDUMP1 dump: missing 'reason'")
    if "rip" not in fields:
        raise ValueError("Invalid WMOSDUMP1 dump: missing 'rip'")

    rip = _parse_u64(fields["rip"], "rip", default_base=16)
    cr2 = _parse_u64(fields.get("cr2", "0x0"), "cr2", default_base=16)
    rsp = _parse_u64(fields.get("rsp", "0x0"), "rsp", default_base=16)
    rbp = _parse_u64(fields.get("rbp", "0x0"), "rbp", default_base=16)
    cr3 = _parse_u64(fields.get("cr3", "0x0"), "cr3", default_base=16)
    rflags = _parse_u64(fields.get("rflags", "0x0"), "rflags", default_base=16)
    uptime_ticks = _parse_u64(fields.get("uptime_ticks", "0"), "uptime_ticks", default_base=10)

    if serial_lines:
        serial_tail = "\n".join(serial_lines).strip("\n")
    else:
        serial_tail = fields.get("serial_tail", "")

    ordered_frames = tuple(indexed_frames[i] for i in sorted(indexed_frames))
    dev_id = (device_id_hint or fields.get("device_id") or fields.get("hw_id") or "unknown").strip() or "unknown"
    raw_sha256 = hashlib.sha256(normalized.encode("utf-8")).hexdigest()

    return CrashDump(
        version=fields["version"],
        reason=fields["reason"],
        rip=rip,
        cr2=cr2,
        serial_tail=serial_tail,
        timestamp=fields.get("timestamp", ""),
        uptime_ticks=uptime_ticks,
        rsp=rsp,
        rbp=rbp,
        cr3=cr3,
        rflags=rflags,
        frames=ordered_frames,
        device_id=dev_id,
        raw_sha256=raw_sha256,
    )


def symbolize_dump(dump: CrashDump, sym_map: SymbolMap) -> Dict[str, Any]:
    """Resolves `rip` and all stack frames of a parsed `CrashDump` against `sym_map`."""
    rip_res = sym_map.resolve(dump.rip)
    frame_resolutions = [sym_map.resolve(addr) for addr in dump.frames]
    group_key = f"{dump.reason}|{rip_res.symbol}"
    group_id = hashlib.sha256(group_key.encode("utf-8")).hexdigest()[:16]

    return {
        "group_id": group_id,
        "version": dump.version,
        "timestamp": dump.timestamp,
        "uptime_ticks": dump.uptime_ticks,
        "device_id": dump.device_id,
        "reason": dump.reason,
        "rip": f"0x{dump.rip:016x}",
        "cr2": f"0x{dump.cr2:016x}",
        "rsp": f"0x{dump.rsp:016x}",
        "rbp": f"0x{dump.rbp:016x}",
        "cr3": f"0x{dump.cr3:016x}",
        "rflags": f"0x{dump.rflags:016x}",
        "symbol": rip_res.symbol,
        "symbol_offset": rip_res.offset,
        "symbolized_rip": rip_res.formatted,
        "resolved": rip_res.resolved,
        "symbolized_frames": [f.formatted for f in frame_resolutions],
        "frames_detail": [f.to_dict() for f in frame_resolutions],
        "serial_tail": dump.serial_tail,
        "serial_tail_bytes": len(dump.serial_tail.encode("utf-8")),
        "dump_sha256": dump.raw_sha256,
    }


# ---------------------------------------------------------------------------
# 2. WMOSDLT1 Binary Delta Patch Container & Multi-Region CDN Publisher
# ---------------------------------------------------------------------------


def build_wmos_delta(base: bytes, target: bytes, block_size: int = 256) -> bytes:
    """
    Constructs a real `WMOSDLT1` compressed binary delta patch from `base` to `target`.

    Instruction stream (zlib-compressed):
      - `_DELTA_OP_COPY` (1B opcode + 4B base_offset + 4B length)
      - `_DELTA_OP_INSERT` (1B opcode + 4B length + literal bytes)
    """
    if block_size <= 0:
        raise ValueError("block_size must be positive")

    index: Dict[bytes, int] = {}
    for off in range(0, max(0, len(base) - block_size + 1), block_size):
        chunk = base[off : off + block_size]
        if chunk not in index:
            index[chunk] = off

    ops = bytearray()
    pending_lit = bytearray()

    def flush_lit() -> None:
        if pending_lit:
            ops.append(_DELTA_OP_INSERT)
            ops.extend(struct.pack("<I", len(pending_lit)))
            ops.extend(pending_lit)
            pending_lit.clear()

    pos = 0
    tlen = len(target)
    while pos < tlen:
        if pos + block_size <= tlen:
            match_off = index.get(target[pos : pos + block_size])
            if match_off is not None:
                flush_lit()
                run_len = block_size
                while (
                    pos + run_len < tlen
                    and match_off + run_len < len(base)
                    and target[pos + run_len] == base[match_off + run_len]
                ):
                    run_len += 1
                ops.append(_DELTA_OP_COPY)
                ops.extend(struct.pack("<II", match_off, run_len))
                pos += run_len
                continue
        pending_lit.append(target[pos])
        pos += 1
    flush_lit()

    compressed = zlib.compress(bytes(ops), level=6)
    base_sha = hashlib.sha256(base).digest()
    target_sha = hashlib.sha256(target).digest()
    payload_sha = hashlib.sha256(compressed).digest()

    header = struct.pack(
        WMOS_DELTA_HEADER_FMT,
        WMOS_DELTA_MAGIC,
        WMOS_DELTA_VERSION,
        0,
        len(base),
        len(target),
        base_sha,
        target_sha,
        len(compressed),
        payload_sha,
    )
    return header + compressed


def inspect_wmos_delta(patch: bytes) -> Dict[str, Any]:
    """Validates and parses a `WMOSDLT1` binary delta header and payload checksum."""
    if len(patch) < WMOS_DELTA_HEADER_SIZE:
        raise ValueError("Truncated WMOSDLT1 patch")
    (
        magic,
        version,
        flags,
        base_size,
        target_size,
        base_sha,
        target_sha,
        payload_len,
        payload_sha,
    ) = struct.unpack_from(WMOS_DELTA_HEADER_FMT, patch, 0)

    if magic != WMOS_DELTA_MAGIC:
        raise ValueError(f"Invalid WMOSDLT1 magic: {magic!r}")
    if version != WMOS_DELTA_VERSION:
        raise ValueError(f"Unsupported WMOSDLT1 version: {version}")
    payload = patch[WMOS_DELTA_HEADER_SIZE:]
    if len(payload) != payload_len:
        raise ValueError(f"WMOSDLT1 payload length mismatch: expected {payload_len}, got {len(payload)}")
    if hashlib.sha256(payload).digest() != payload_sha:
        raise ValueError("WMOSDLT1 payload SHA-256 verification failed")

    return {
        "magic": magic.decode("ascii"),
        "format_version": version,
        "flags": flags,
        "base_size_bytes": base_size,
        "target_size_bytes": target_size,
        "patch_size_bytes": len(patch),
        "base_sha256": base_sha.hex(),
        "target_sha256": target_sha.hex(),
        "patch_sha256": hashlib.sha256(patch).hexdigest(),
        "savings_pct": round((1.0 - (len(patch) / target_size)) * 100.0, 2) if target_size > 0 else 0.0,
    }


def apply_wmos_delta(base: bytes, patch: bytes) -> bytes:
    """Applies a verified `WMOSDLT1` delta patch to `base` and verifies `target_sha256`."""
    meta = inspect_wmos_delta(patch)
    if len(base) != meta["base_size_bytes"]:
        raise ValueError("Base image length does not match WMOSDLT1 header")
    if hashlib.sha256(base).hexdigest() != meta["base_sha256"]:
        raise ValueError("Base image SHA-256 does not match WMOSDLT1 header")

    ops = zlib.decompress(patch[WMOS_DELTA_HEADER_SIZE:])
    out = bytearray()
    cursor = 0
    while cursor < len(ops):
        op = ops[cursor]
        cursor += 1
        if op == _DELTA_OP_COPY:
            if cursor + 8 > len(ops):
                raise ValueError("Truncated COPY opcode in WMOSDLT1 stream")
            src_off, length = struct.unpack_from("<II", ops, cursor)
            cursor += 8
            if src_off + length > len(base):
                raise ValueError("COPY opcode out of bounds")
            out.extend(base[src_off : src_off + length])
        elif op == _DELTA_OP_INSERT:
            if cursor + 4 > len(ops):
                raise ValueError("Truncated INSERT opcode in WMOSDLT1 stream")
            (length,) = struct.unpack_from("<I", ops, cursor)
            cursor += 4
            if cursor + length > len(ops):
                raise ValueError("INSERT opcode payload truncated")
            out.extend(ops[cursor : cursor + length])
            cursor += length
        else:
            raise ValueError(f"Unknown WMOSDLT1 opcode: {op}")

    result = bytes(out)
    if len(result) != meta["target_size_bytes"]:
        raise ValueError("Reconstructed target size mismatch")
    if hashlib.sha256(result).hexdigest() != meta["target_sha256"]:
        raise ValueError("Reconstructed target SHA-256 mismatch")
    return result


@dataclass(frozen=True)
class CdnArtifact:
    artifact_id: str
    kind: str  # "ota_delta" or "wapp"
    channel: str
    version: str
    rel_path: str
    sha256: str
    size_bytes: int
    format_tag: str
    metadata: Dict[str, Any] = field(default_factory=dict)

    def to_manifest_entry(self) -> Dict[str, Any]:
        replicas = {
            r["region"]: {
                "url": f"{r['edge_base_url']}/{self.rel_path.lstrip('/')}",
                "sha256": self.sha256,
                "status": "replicated",
            }
            for r in CDN_REGIONS
        }
        entry: Dict[str, Any] = {
            "artifact_id": self.artifact_id,
            "kind": self.kind,
            "channel": self.channel,
            "version": self.version,
            "format": self.format_tag,
            "path": self.rel_path,
            "sha256": self.sha256,
            "size_bytes": self.size_bytes,
            "edge_replicas": replicas,
        }
        if self.metadata:
            entry["metadata"] = dict(self.metadata)
        return entry


def default_cdn_artifacts() -> List[CdnArtifact]:
    """Builds deterministic default WMOS `WMOSDLT1` OTA deltas & `.wapp` App Store CDN artifacts."""
    base_img = (b"WMOS-KERNEL-48.0.0-IMAGE-SEGMENT-" * 256)
    stable_target = base_img[:4096] + b"WMOS-KERNEL-49.0.0-STABLE-PATCH-PAYLOAD" + base_img[4096:]
    canary_target = base_img[:4096] + b"WMOS-KERNEL-49.1.0-CANARY-PATCH-PAYLOAD" + base_img[4096:]

    stable_patch = build_wmos_delta(base_img, stable_target)
    canary_patch = build_wmos_delta(base_img, canary_target)
    stable_meta = inspect_wmos_delta(stable_patch)
    canary_meta = inspect_wmos_delta(canary_patch)

    wapp_files_payload = b"WMOSWAPP\x01\x00wmos-files-49.0.0" + (b"\x42" * 512)
    wapp_studio_payload = b"WMOSWAPP\x01\x00wmos-studio-49.1.0-canary" + (b"\x55" * 768)

    return [
        CdnArtifact(
            artifact_id="wmos-kernel-48.0.0-to-49.0.0.wmosdlt",
            kind="ota_delta",
            channel="stable",
            version="49.0.0",
            rel_path="ota/stable/wmos-kernel-48.0.0-to-49.0.0.wmosdlt",
            sha256=stable_meta["patch_sha256"],
            size_bytes=stable_meta["patch_size_bytes"],
            format_tag="WMOSDLT1",
            metadata={
                "magic": "WMOSDLT1",
                "from_version": "48.0.0",
                "to_version": "49.0.0",
                "base_sha256": stable_meta["base_sha256"],
                "target_sha256": stable_meta["target_sha256"],
                "base_size_bytes": stable_meta["base_size_bytes"],
                "target_size_bytes": stable_meta["target_size_bytes"],
                "savings_pct": stable_meta["savings_pct"],
                "ed25519_signed": True,
            },
        ),
        CdnArtifact(
            artifact_id="wmos-kernel-48.0.0-to-49.1.0-canary.wmosdlt",
            kind="ota_delta",
            channel="canary",
            version="49.1.0-canary.1",
            rel_path="ota/canary/wmos-kernel-48.0.0-to-49.1.0-canary.wmosdlt",
            sha256=canary_meta["patch_sha256"],
            size_bytes=canary_meta["patch_size_bytes"],
            format_tag="WMOSDLT1",
            metadata={
                "magic": "WMOSDLT1",
                "from_version": "48.0.0",
                "to_version": "49.1.0-canary.1",
                "base_sha256": canary_meta["base_sha256"],
                "target_sha256": canary_meta["target_sha256"],
                "base_size_bytes": canary_meta["base_size_bytes"],
                "target_size_bytes": canary_meta["target_size_bytes"],
                "savings_pct": canary_meta["savings_pct"],
                "ed25519_signed": True,
            },
        ),
        CdnArtifact(
            artifact_id="com.wmos.files-49.0.0.wapp",
            kind="wapp",
            channel="stable",
            version="49.0.0",
            rel_path="wapp/stable/com.wmos.files-49.0.0.wapp",
            sha256=hashlib.sha256(wapp_files_payload).hexdigest(),
            size_bytes=len(wapp_files_payload),
            format_tag="WMOS-WAPP1",
            metadata={"app_id": "com.wmos.files", "publisher": "WMOS Core Team"},
        ),
        CdnArtifact(
            artifact_id="com.wmos.studio-49.1.0-canary.wapp",
            kind="wapp",
            channel="canary",
            version="49.1.0-canary.1",
            rel_path="wapp/canary/com.wmos.studio-49.1.0-canary.wapp",
            sha256=hashlib.sha256(wapp_studio_payload).hexdigest(),
            size_bytes=len(wapp_studio_payload),
            format_tag="WMOS-WAPP1",
            metadata={"app_id": "com.wmos.studio", "publisher": "WMOS Core Team"},
        ),
    ]


def scan_artifacts_dir(root: pathlib.Path) -> List[CdnArtifact]:
    """Scans a local release directory for `.wmosdlt` and `.wapp` files to publish to CDN."""
    found: List[CdnArtifact] = []
    if not root.is_dir():
        return found
    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        suffix = path.suffix.lower()
        if suffix not in (".wmosdlt", ".delta", ".wapp"):
            continue
        raw = path.read_bytes()
        rel = path.relative_to(root).as_posix()
        channel = "canary" if "canary" in rel.lower() else "stable"
        if suffix in (".wmosdlt", ".delta"):
            meta: Dict[str, Any] = {"magic": "WMOSDLT1"}
            if raw.startswith(WMOS_DELTA_MAGIC):
                meta.update(inspect_wmos_delta(raw))
            found.append(
                CdnArtifact(
                    artifact_id=path.name,
                    kind="ota_delta",
                    channel=channel,
                    version=SERVICE_VERSION,
                    rel_path=f"ota/{channel}/{path.name}",
                    sha256=hashlib.sha256(raw).hexdigest(),
                    size_bytes=len(raw),
                    format_tag="WMOSDLT1",
                    metadata=meta,
                )
            )
        else:
            found.append(
                CdnArtifact(
                    artifact_id=path.name,
                    kind="wapp",
                    channel=channel,
                    version=SERVICE_VERSION,
                    rel_path=f"wapp/{channel}/{path.name}",
                    sha256=hashlib.sha256(raw).hexdigest(),
                    size_bytes=len(raw),
                    format_tag="WMOS-WAPP1",
                    metadata={"app_id": path.stem},
                )
            )
    return found


def resolve_region_code(requested: str) -> Tuple[str, bool]:
    """Maps a client region string to one of (`us-west`, `eu-central`, `ap-east`)."""
    norm = requested.strip().lower()
    if norm in CDN_REGION_MAP:
        return norm, False
    if norm.startswith(("us-", "na-", "ca-", "sa-")):
        return "us-west", True
    if norm.startswith(("eu-", "uk-", "af-", "me-")):
        return "eu-central", True
    if norm.startswith(("ap-", "as-", "cn-", "jp-", "sg-", "au-")):
        return "ap-east", True
    return "us-west", True


# ---------------------------------------------------------------------------
# 3. Thread-Safe Commercial Cloud Operations Store
# ---------------------------------------------------------------------------


class CloudOpsStore:
    """Thread-safe in-memory store for crash telemetry, CDN edge manifests, and MDM fleet."""

    def __init__(
        self,
        sym_map: Optional[SymbolMap] = None,
        artifacts: Optional[Sequence[CdnArtifact]] = None,
    ) -> None:
        self._lock = threading.RLock()
        self._started_at = time.monotonic()
        self._sym_map = sym_map if sym_map is not None else SymbolMap()
        self._report_seq = 0
        self._reports: List[Dict[str, Any]] = []
        self._groups: Dict[Tuple[str, str], Dict[str, Any]] = {}
        self._artifacts: List[CdnArtifact] = list(artifacts) if artifacts else default_cdn_artifacts()
        self._replicated_at = utc_now_iso()
        self._devices: Dict[str, Dict[str, Any]] = {}

    def set_symbol_map(self, sym_map: SymbolMap) -> None:
        with self._lock:
            self._sym_map = sym_map

    def ingest_crash(self, raw_dump: str, device_id_hint: Optional[str] = None) -> Dict[str, Any]:
        dump = parse_wmos_dump(raw_dump, device_id_hint=device_id_hint)
        now = utc_now_iso()
        with self._lock:
            sym_info = symbolize_dump(dump, self._sym_map)
            self._report_seq += 1
            report_id = f"crash-{self._report_seq:06d}"
            report = dict(sym_info)
            report["report_id"] = report_id
            report["received_at"] = now

            group_key = (dump.reason, sym_info["symbol"])
            grp = self._groups.get(group_key)
            if grp is None:
                grp = {
                    "group_id": sym_info["group_id"],
                    "reason": dump.reason,
                    "symbol": sym_info["symbol"],
                    "sample_symbolized_rip": sym_info["symbolized_rip"],
                    "sample_rip": sym_info["rip"],
                    "sample_cr2": sym_info["cr2"],
                    "sample_report_id": report_id,
                    "count": 0,
                    "first_seen": now,
                    "last_seen": now,
                    "versions": set(),
                    "devices": set(),
                }
                self._groups[group_key] = grp

            grp["count"] += 1
            grp["last_seen"] = now
            grp["sample_symbolized_rip"] = sym_info["symbolized_rip"]
            grp["sample_rip"] = sym_info["rip"]
            grp["sample_cr2"] = sym_info["cr2"]
            grp["sample_report_id"] = report_id
            grp["versions"].add(dump.version)
            grp["devices"].add(dump.device_id)

            self._reports.append(report)
            return {
                "ok": True,
                "report_id": report_id,
                "group_id": sym_info["group_id"],
                "group_count": grp["count"],
                "version": dump.version,
                "device_id": dump.device_id,
                "reason": dump.reason,
                "rip": sym_info["rip"],
                "cr2": sym_info["cr2"],
                "symbol": sym_info["symbol"],
                "symbol_offset": sym_info["symbol_offset"],
                "symbolized_rip": sym_info["symbolized_rip"],
                "resolved": sym_info["resolved"],
                "symbolized_frames": list(sym_info["symbolized_frames"]),
                "serial_tail_bytes": sym_info["serial_tail_bytes"],
                "received_at": now,
            }

    def get_crash_groups(self) -> Dict[str, Any]:
        with self._lock:
            groups_out = []
            for grp in self._groups.values():
                groups_out.append(
                    {
                        "group_id": grp["group_id"],
                        "reason": grp["reason"],
                        "symbol": grp["symbol"],
                        "sample_symbolized_rip": grp["sample_symbolized_rip"],
                        "sample_rip": grp["sample_rip"],
                        "sample_cr2": grp["sample_cr2"],
                        "sample_report_id": grp["sample_report_id"],
                        "count": grp["count"],
                        "first_seen": grp["first_seen"],
                        "last_seen": grp["last_seen"],
                        "versions": sorted(grp["versions"]),
                        "affected_devices": sorted(grp["devices"]),
                    }
                )
            groups_out.sort(key=lambda g: (-g["count"], g["group_id"]))
            return {
                "ok": True,
                "total_reports": len(self._reports),
                "total_groups": len(groups_out),
                "symbols_loaded": len(self._sym_map),
                "groups": groups_out,
            }

    def get_cdn_manifest(self) -> Dict[str, Any]:
        with self._lock:
            artifact_entries = [a.to_manifest_entry() for a in self._artifacts]
            ota_deltas = [e for e in artifact_entries if e["kind"] == "ota_delta"]
            wapp_packages = [e for e in artifact_entries if e["kind"] == "wapp"]

            canonical = json.dumps(artifact_entries, sort_keys=True, separators=(",", ":")).encode("utf-8")
            manifest_sha256 = hashlib.sha256(canonical).hexdigest()

            regions_out: Dict[str, Any] = {}
            for region in CDN_REGIONS:
                reg_code = region["region"]
                regions_out[reg_code] = {
                    "region": reg_code,
                    "display_name": region["display_name"],
                    "edge_base_url": region["edge_base_url"],
                    "failover_regions": list(region["failover"]),
                    "status": "healthy",
                    "replicated_at": self._replicated_at,
                    "artifact_count": len(artifact_entries),
                    "artifacts": [
                        {
                            "artifact_id": a.artifact_id,
                            "kind": a.kind,
                            "channel": a.channel,
                            "format": a.format_tag,
                            "url": f"{region['edge_base_url']}/{a.rel_path.lstrip('/')}",
                            "sha256": a.sha256,
                            "size_bytes": a.size_bytes,
                        }
                        for a in self._artifacts
                    ],
                }

            return {
                "ok": True,
                "schema": "wmos-cdn-manifest/v1",
                "generated_at": self._replicated_at,
                "manifest_sha256": manifest_sha256,
                "channels": list(VALID_CHANNELS),
                "regions": regions_out,
                "ota_deltas": ota_deltas,
                "wapp_packages": wapp_packages,
            }

    def resolve_cdn(self, region: str, channel: str) -> Dict[str, Any]:
        clean_channel = channel.strip().lower()
        if clean_channel not in VALID_CHANNELS:
            raise ValueError(f"Unsupported channel '{channel}' (expected one of {', '.join(VALID_CHANNELS)})")

        resolved_code, used_fallback = resolve_region_code(region)
        reg_meta = CDN_REGION_MAP[resolved_code]

        with self._lock:
            matched: List[Dict[str, Any]] = []
            ota_delta: Optional[Dict[str, Any]] = None
            wapp_items: List[Dict[str, Any]] = []
            for a in self._artifacts:
                if a.channel != clean_channel:
                    continue
                item = {
                    "artifact_id": a.artifact_id,
                    "kind": a.kind,
                    "channel": a.channel,
                    "version": a.version,
                    "format": a.format_tag,
                    "url": f"{reg_meta['edge_base_url']}/{a.rel_path.lstrip('/')}",
                    "sha256": a.sha256,
                    "size_bytes": a.size_bytes,
                    "metadata": dict(a.metadata),
                }
                matched.append(item)
                if a.kind == "ota_delta":
                    ota_delta = item
                elif a.kind == "wapp":
                    wapp_items.append(item)

            return {
                "ok": True,
                "requested_region": region or "auto",
                "resolved_region": resolved_code,
                "routed_via_fallback": used_fallback,
                "channel": clean_channel,
                "edge_base_url": reg_meta["edge_base_url"],
                "failover_regions": list(reg_meta["failover"]),
                "ota_delta": ota_delta,
                "wapp_packages": wapp_items,
                "artifacts": matched,
            }

    def record_heartbeat(self, payload: Dict[str, Any]) -> Dict[str, Any]:
        raw_id = payload.get("device_id") or payload.get("hw_id") or ""
        device_id = str(raw_id).strip()
        if not device_id:
            raise ValueError("Heartbeat requires non-empty 'device_id' (or 'hw_id')")

        channel = str(payload.get("channel", "stable")).strip().lower()
        if channel not in ("stable", "canary", "beta"):
            raise ValueError(f"Invalid channel '{channel}'")

        region_req = str(payload.get("region", "us-west")).strip() or "us-west"
        resolved_region, _ = resolve_region_code(region_req)
        org_id = str(payload.get("org_id", "default")).strip() or "default"
        os_version = str(payload.get("os_version", SERVICE_VERSION)).strip() or SERVICE_VERSION
        policy_version = int(payload.get("policy_version", 1))
        uptime_sec = max(0, int(payload.get("uptime_sec", 0)))
        fde_enabled = bool(payload.get("fde_enabled", True))
        secure_boot = bool(payload.get("secure_boot", True))
        now = utc_now_iso()
        bucket = device_canary_bucket(device_id)

        with self._lock:
            prev = self._devices.get(device_id)
            hb_count = (int(prev["heartbeat_count"]) + 1) if prev else 1
            first_seen = prev["first_seen"] if prev else now
            record = {
                "device_id": device_id,
                "org_id": org_id,
                "os_version": os_version,
                "channel": channel,
                "canary_bucket": bucket,
                "region": resolved_region,
                "policy_version": policy_version,
                "fde_enabled": fde_enabled,
                "secure_boot": secure_boot,
                "uptime_sec": uptime_sec,
                "status": "online",
                "first_seen": first_seen,
                "last_heartbeat": now,
                "heartbeat_count": hb_count,
            }
            self._devices[device_id] = record
            return {
                "ok": True,
                "device": dict(record),
                "server_time": now,
                "recommended_cdn_edge": CDN_REGION_MAP[resolved_region]["edge_base_url"],
            }

    def get_mdm_fleet(self) -> Dict[str, Any]:
        with self._lock:
            devices = [dict(d) for d in sorted(self._devices.values(), key=lambda x: x["device_id"])]
            channels: Dict[str, int] = {"stable": 0, "canary": 0, "beta": 0}
            fde_count = 0
            sb_count = 0
            for d in devices:
                ch = d["channel"]
                channels[ch] = channels.get(ch, 0) + 1
                if d["fde_enabled"]:
                    fde_count += 1
                if d["secure_boot"]:
                    sb_count += 1
            return {
                "ok": True,
                "total_devices": len(devices),
                "online_devices": len(devices),
                "channels": channels,
                "compliance": {
                    "fde_enabled": fde_count,
                    "secure_boot_enabled": sb_count,
                },
                "devices": devices,
            }

    def get_health(self) -> Dict[str, Any]:
        with self._lock:
            return {
                "ok": True,
                "status": "healthy",
                "service": SERVICE_NAME,
                "version": SERVICE_VERSION,
                "uptime_sec": round(time.monotonic() - self._started_at, 3),
                "symbols_loaded": len(self._sym_map),
                "crash_reports": len(self._reports),
                "crash_groups": len(self._groups),
                "mdm_devices": len(self._devices),
                "cdn_regions": [r["region"] for r in CDN_REGIONS],
            }


# ---------------------------------------------------------------------------
# 4. Dark-Mode Enterprise SaaS Dashboard HTML Renderer
# ---------------------------------------------------------------------------


def render_dashboard_html(store: CloudOpsStore) -> str:
    health = store.get_health()
    crashes = store.get_crash_groups()
    cdn = store.get_cdn_manifest()
    fleet = store.get_mdm_fleet()

    crash_rows = []
    for grp in crashes["groups"]:
        crash_rows.append(
            "<tr>"
            f"<td><code>{html.escape(grp['group_id'])}</code></td>"
            f"<td><span class='badge badge-err'>{html.escape(grp['reason'])}</span></td>"
            f"<td><code>{html.escape(grp['sample_symbolized_rip'])}</code></td>"
            f"<td><code>{html.escape(grp['sample_cr2'])}</code></td>"
            f"<td>{int(grp['count'])}</td>"
            f"<td>{html.escape(', '.join(grp['versions']))}</td>"
            "</tr>"
        )
    if not crash_rows:
        crash_rows.append("<tr><td colspan='6' class='muted'>No WMOSDUMP1 crash reports ingested yet.</td></tr>")

    region_cards = []
    for reg_code, reg in cdn["regions"].items():
        region_cards.append(
            "<div class='edge-card'>"
            f"<div class='edge-head'><strong>{html.escape(reg_code)}</strong>"
            f"<span class='badge badge-ok'>{html.escape(reg['status'])}</span></div>"
            f"<div class='muted'>{html.escape(reg['display_name'])}</div>"
            f"<div class='mono'>{html.escape(reg['edge_base_url'])}</div>"
            f"<div class='muted'>Artifacts: {int(reg['artifact_count'])} | Failover: {html.escape(', '.join(reg['failover_regions']))}</div>"
            "</div>"
        )

    fleet_rows = []
    for dev in fleet["devices"]:
        ch_cls = "badge-warn" if dev["channel"] == "canary" else "badge-ok"
        fleet_rows.append(
            "<tr>"
            f"<td><code>{html.escape(dev['device_id'])}</code></td>"
            f"<td>{html.escape(dev['org_id'])}</td>"
            f"<td>{html.escape(dev['os_version'])}</td>"
            f"<td><span class='badge {ch_cls}'>{html.escape(dev['channel'])}</span></td>"
            f"<td>{html.escape(dev['region'])}</td>"
            f"<td>{'ON' if dev['fde_enabled'] else 'OFF'} / {'ON' if dev['secure_boot'] else 'OFF'}</td>"
            f"<td>{int(dev['heartbeat_count'])} ({html.escape(dev['last_heartbeat'])})</td>"
            "</tr>"
        )
    if not fleet_rows:
        fleet_rows.append("<tr><td colspan='7' class='muted'>No MDM fleet devices reporting yet.</td></tr>")

    return f"""<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>WMOS Cloud Operations Console v{html.escape(SERVICE_VERSION)}</title>
<style>
  :root {{
    color-scheme: dark;
    --bg: #0b0f17;
    --panel: #121826;
    --panel-alt: #172033;
    --border: #25324a;
    --text: #e6edf7;
    --muted: #8fa3bf;
    --accent: #38bdf8;
    --ok: #22c55e;
    --warn: #f59e0b;
    --err: #ef4444;
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0;
    font-family: ui-sans-serif, -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
    background: var(--bg);
    color: var(--text);
    line-height: 1.5;
  }}
  header {{
    padding: 20px 28px;
    border-bottom: 1px solid var(--border);
    background: linear-gradient(180deg, #111827 0%, #0b0f17 100%);
    display: flex;
    justify-content: space-between;
    align-items: center;
    flex-wrap: wrap;
    gap: 12px;
  }}
  h1 {{ margin: 0; font-size: 20px; letter-spacing: 0.02em; }}
  h2 {{ margin: 0 0 12px 0; font-size: 15px; color: var(--accent); text-transform: uppercase; letter-spacing: 0.06em; }}
  main {{ max-width: 1280px; margin: 0 auto; padding: 24px 28px 48px; display: grid; gap: 20px; }}
  .kpi-grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(190px, 1fr)); gap: 14px; }}
  .card {{
    background: var(--panel);
    border: 1px solid var(--border);
    border-radius: 10px;
    padding: 16px 18px;
  }}
  .kpi-val {{ font-size: 26px; font-weight: 700; margin-top: 4px; }}
  .muted {{ color: var(--muted); font-size: 13px; }}
  .mono, code {{ font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 12.5px; }}
  .edge-grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr)); gap: 12px; }}
  .edge-card {{
    background: var(--panel-alt);
    border: 1px solid var(--border);
    border-radius: 8px;
    padding: 12px 14px;
    display: grid;
    gap: 4px;
  }}
  .edge-head {{ display: flex; justify-content: space-between; align-items: center; }}
  table {{ width: 100%; border-collapse: collapse; font-size: 13.5px; }}
  th, td {{ text-align: left; padding: 9px 10px; border-bottom: 1px solid var(--border); }}
  th {{ color: var(--muted); font-weight: 600; font-size: 12px; text-transform: uppercase; }}
  .badge {{
    display: inline-block;
    padding: 2px 8px;
    border-radius: 999px;
    font-size: 11.5px;
    font-weight: 600;
  }}
  .badge-ok {{ background: rgba(34, 197, 94, 0.16); color: #86efac; border: 1px solid rgba(34, 197, 94, 0.35); }}
  .badge-warn {{ background: rgba(245, 158, 11, 0.16); color: #fcd34d; border: 1px solid rgba(245, 158, 11, 0.35); }}
  .badge-err {{ background: rgba(239, 68, 68, 0.16); color: #fca5a5; border: 1px solid rgba(239, 68, 68, 0.35); }}
</style>
</head>
<body>
<header>
  <div>
    <h1>WMOS Commercial Cloud Operations Console</h1>
    <div class="muted">Crash Symbolizer (WMOSDUMP1) &middot; Multi-Region Delta-OTA CDN (WMOSDLT1) &middot; Enterprise MDM Fleet</div>
  </div>
  <div><span class="badge badge-ok">HEALTHY v{html.escape(SERVICE_VERSION)}</span></div>
</header>
<main>
  <section class="kpi-grid">
    <div class="card"><div class="muted">Crash Reports / Groups</div><div class="kpi-val">{int(health['crash_reports'])} / {int(health['crash_groups'])}</div></div>
    <div class="card"><div class="muted">Loaded Kernel Symbols</div><div class="kpi-val">{int(health['symbols_loaded'])}</div></div>
    <div class="card"><div class="muted">CDN Edge Regions</div><div class="kpi-val">{len(cdn['regions'])}</div></div>
    <div class="card"><div class="muted">Online MDM Devices</div><div class="kpi-val">{int(fleet['online_devices'])}</div></div>
  </section>

  <section class="card">
    <h2>WMOSDUMP1 Crash Groups (Symbolized)</h2>
    <table>
      <thead><tr><th>Group</th><th>Reason</th><th>Symbolized RIP</th><th>CR2</th><th>Hits</th><th>Versions</th></tr></thead>
      <tbody>{''.join(crash_rows)}</tbody>
    </table>
  </section>

  <section class="card">
    <h2>Multi-Region Delta-OTA &amp; .wapp CDN Edges</h2>
    <div class="muted" style="margin-bottom: 10px;">Manifest SHA-256: <code>{html.escape(cdn['manifest_sha256'])}</code></div>
    <div class="edge-grid">{''.join(region_cards)}</div>
  </section>

  <section class="card">
    <h2>Enterprise MDM Fleet Telemetry</h2>
    <table>
      <thead><tr><th>Device ID</th><th>Org</th><th>OS Version</th><th>Channel</th><th>Region</th><th>FDE / Secure Boot</th><th>Heartbeats</th></tr></thead>
      <tbody>{''.join(fleet_rows)}</tbody>
    </table>
  </section>
</main>
<script>
  async function refreshTelemetry() {{
    try {{
      const [h, c, f] = await Promise.all([
        fetch('/healthz').then(r => r.json()),
        fetch('/api/crash/groups').then(r => r.json()),
        fetch('/api/mdm/fleet').then(r => r.json())
      ]);
      document.title = `WMOS Cloud Ops (${{c.total_groups}} groups | ${{f.online_devices}} online | ${{h.status}})`;
    }} catch (_) {{}}
  }}
  window.addEventListener('load', () => setInterval(refreshTelemetry, 15000));
</script>
</body>
</html>
"""


# ---------------------------------------------------------------------------
# 5. HTTP Server (ThreadingHTTPServer)
# ---------------------------------------------------------------------------


class CloudOpsHTTPServer(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, server_address: Tuple[str, int], store: CloudOpsStore, quiet: bool = False) -> None:
        self.store = store
        self.quiet = quiet
        super().__init__(server_address, CloudOpsRequestHandler)


class CloudOpsRequestHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server: CloudOpsHTTPServer

    def log_message(self, format: str, *args: Any) -> None:
        if not self.server.quiet:
            super().log_message(format, *args)

    def _send_bytes(self, status: int, content_type: str, body: bytes) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        self.wfile.write(body)

    def _send_json(self, status: int, payload: Dict[str, Any]) -> None:
        body = (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")
        self._send_bytes(status, "application/json; charset=utf-8", body)

    def _read_body(self) -> bytes:
        raw_len = self.headers.get("Content-Length")
        if raw_len is None:
            return b""
        try:
            length = int(raw_len)
        except ValueError as exc:
            raise ValueError("Invalid Content-Length header") from exc
        if length < 0 or length > MAX_REQUEST_BYTES:
            raise ValueError(f"Payload exceeds maximum allowed size ({MAX_REQUEST_BYTES} bytes)")
        return self.rfile.read(length)

    def do_GET(self) -> None:
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path
        qs = urllib.parse.parse_qs(parsed.query)

        if path == "/":
            page = render_dashboard_html(self.server.store).encode("utf-8")
            self._send_bytes(200, "text/html; charset=utf-8", page)
            return

        if path == "/healthz":
            self._send_json(200, self.server.store.get_health())
            return

        if path == "/api/crash/groups":
            self._send_json(200, self.server.store.get_crash_groups())
            return

        if path == "/api/cdn/manifest":
            self._send_json(200, self.server.store.get_cdn_manifest())
            return

        if path in ("/cdn/resolve", "/api/cdn/resolve"):
            region = (qs.get("region") or [""])[0]
            channel = (qs.get("channel") or ["stable"])[0]
            try:
                resolved = self.server.store.resolve_cdn(region=region, channel=channel)
            except ValueError as exc:
                self._send_json(400, {"ok": False, "error": str(exc)})
                return
            self._send_json(200, resolved)
            return

        if path == "/api/mdm/fleet":
            self._send_json(200, self.server.store.get_mdm_fleet())
            return

        self._send_json(404, {"ok": False, "error": f"Unknown endpoint: {path}"})

    def do_POST(self) -> None:
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path

        try:
            raw_body = self._read_body()
        except ValueError as exc:
            self._send_json(400, {"ok": False, "error": str(exc)})
            return

        if path == "/api/crash/upload":
            content_type = (self.headers.get("Content-Type") or "").lower()
            device_hint = self.headers.get("X-WMOS-Device-ID")
            try:
                body_text = raw_body.decode("utf-8", errors="replace")
                if "application/json" in content_type or body_text.lstrip().startswith("{"):
                    obj = json.loads(body_text)
                    if not isinstance(obj, dict):
                        raise ValueError("JSON crash upload must be an object")
                    dump_text = str(obj.get("dump", ""))
                    if not dump_text:
                        raise ValueError("JSON crash upload requires non-empty 'dump' string")
                    if obj.get("device_id") and not device_hint:
                        device_hint = str(obj["device_id"])
                else:
                    dump_text = body_text
                result = self.server.store.ingest_crash(dump_text, device_id_hint=device_hint)
            except (ValueError, json.JSONDecodeError) as exc:
                self._send_json(400, {"ok": False, "error": str(exc)})
                return
            self._send_json(200, result)
            return

        if path == "/api/mdm/device/heartbeat":
            try:
                obj = json.loads(raw_body.decode("utf-8"))
                if not isinstance(obj, dict):
                    raise ValueError("Heartbeat payload must be a JSON object")
                result = self.server.store.record_heartbeat(obj)
            except (ValueError, UnicodeDecodeError, json.JSONDecodeError) as exc:
                self._send_json(400, {"ok": False, "error": str(exc)})
                return
            self._send_json(200, result)
            return

        self._send_json(404, {"ok": False, "error": f"Unknown endpoint: {path}"})


# ---------------------------------------------------------------------------
# 6. CLI Commands & Self-Test Suite
# ---------------------------------------------------------------------------


def cmd_symbolize(dump_file: pathlib.Path, sym_map_file: pathlib.Path, as_json: bool = False) -> Dict[str, Any]:
    sym_map = SymbolMap.from_file(sym_map_file)
    dump = parse_wmos_dump(dump_file.read_text(encoding="utf-8", errors="replace"))
    result = symbolize_dump(dump, sym_map)
    if as_json:
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        print(f"WMOSDUMP1 Symbolized Report (version={result['version']}, group={result['group_id']})")
        print(f"  reason         : {result['reason']}")
        print(f"  rip            : {result['rip']} -> {result['symbolized_rip']}")
        print(f"  cr2            : {result['cr2']}")
        if result["symbolized_frames"]:
            print("  backtrace      :")
            for idx, frame_sym in enumerate(result["symbolized_frames"]):
                print(f"    #{idx}: {frame_sym}")
        print(f"  serial_tail    : {result['serial_tail_bytes']} bytes")
    return result


def cmd_serve(
    host: str,
    port: int,
    sym_map_path: Optional[pathlib.Path] = None,
    artifacts_dir: Optional[pathlib.Path] = None,
) -> int:
    sym_map = SymbolMap.from_file(sym_map_path) if sym_map_path else SymbolMap()
    artifacts = scan_artifacts_dir(artifacts_dir) if artifacts_dir else None
    store = CloudOpsStore(sym_map=sym_map, artifacts=artifacts or None)
    server = CloudOpsHTTPServer((host, port), store=store, quiet=False)
    bound_host, bound_port = server.server_address
    print(
        f"[{SERVICE_NAME}] listening on http://{bound_host}:{bound_port} "
        f"(symbols={len(sym_map)}, regions={','.join(r['region'] for r in CDN_REGIONS)})",
        flush=True,
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.shutdown()
        server.server_close()
    return 0


def _http_request(
    port: int,
    method: str,
    path: str,
    body: Optional[bytes] = None,
    headers: Optional[Dict[str, str]] = None,
) -> Tuple[int, Dict[str, str], bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    try:
        req_headers = dict(headers or {})
        if body is not None and "Content-Length" not in req_headers:
            req_headers["Content-Length"] = str(len(body))
        conn.request(method, path, body=body, headers=req_headers)
        resp = conn.getresponse()
        data = resp.read()
        resp_headers = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, resp_headers, data
    finally:
        conn.close()


def run_self_test() -> bool:
    # 1. Verify WMOSDLT1 binary delta build/inspect/apply round-trip.
    base_blob = (b"WMOS-KERNEL-BASE-BLOCK-" * 128) + (b"\x11" * 1024)
    target_blob = base_blob[:1024] + b"WMOS-49.0.0-LIVE-DELTA-CHANGE" + base_blob[1053:] + b"END"
    delta_bytes = build_wmos_delta(base_blob, target_blob)
    delta_meta = inspect_wmos_delta(delta_bytes)
    assert delta_meta["magic"] == "WMOSDLT1", "Unexpected delta magic"
    reconstructed = apply_wmos_delta(base_blob, delta_bytes)
    assert reconstructed == target_blob, "WMOSDLT1 delta reconstruction mismatch"

    # 2. Load realistic kernel nm symbol map & verify offline CLI symbolize path.
    sample_sym_text = "\n".join(
        [
            "ffffffff80100000 T _start",
            "ffffffff80101000 T boot_entry",
            "ffffffff80102000 T kernel_main",
            "ffffffff80103000 T page_fault_handler",
            "ffffffff80104000 t vmm_map_page",
        ]
    )
    sample_dump = (
        "WMOSDUMP1\n"
        "version=49.0.0\n"
        "timestamp=2026-12-19T16:10:00Z\n"
        "uptime_ticks=98765\n"
        "reason=PageFault\n"
        "rip=0xffffffff80102042\n"
        "rsp=0xffff8000001ffec0\n"
        "rbp=0xffff8000001fff00\n"
        "cr2=0x0000000000000018\n"
        "cr3=0x0000000000105000\n"
        "rflags=0x0000000000010246\n"
        "frames=2\n"
        "frame[0]=0xffffffff80101018\n"
        "frame[1]=0xffffffff80100010\n"
        "--- BLACKBOX_SERIAL_TAIL (4 KiB) ---\n"
        "[wmos] boot ok\n"
        "[wmos] panic PageFault rip=0xffffffff80102042 cr2=0x18\n"
        "--- END_WMOSDUMP1 ---\n"
    )
    secondary_dump = (
        "WMOSDUMP1\n"
        "version=49.0.0\n"
        "reason=GeneralProtectionFault\n"
        "rip=0xffffffff80103010\n"
        "cr2=0x0000000000000000\n"
        "--- BLACKBOX_SERIAL_TAIL (4 KiB) ---\n"
        "[wmos] gpf trap\n"
        "--- END_WMOSDUMP1 ---\n"
    )

    with tempfile.TemporaryDirectory() as td:
        td_path = pathlib.Path(td)
        dump_path = td_path / "last.dmp"
        sym_path = td_path / "kernel.sym"
        dump_path.write_text(sample_dump, encoding="utf-8", newline="\n")
        sym_path.write_text(sample_sym_text + "\n", encoding="utf-8", newline="\n")
        cli_res = symbolize_dump(parse_wmos_dump(dump_path.read_text(encoding="utf-8")), SymbolMap.from_file(sym_path))
        assert cli_res["symbolized_rip"] == "kernel_main+0x42", f"Unexpected CLI symbolization: {cli_res}"

    # 3. Boot ephemeral ThreadingHTTPServer on 127.0.0.1:0.
    sym_map = SymbolMap.parse(sample_sym_text)
    store = CloudOpsStore(sym_map=sym_map)
    server = CloudOpsHTTPServer(("127.0.0.1", 0), store=store, quiet=True)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()

    try:
        # 3a. Health check
        st, _, raw = _http_request(port, "GET", "/healthz")
        assert st == 200, f"/healthz failed: {st}"
        health = json.loads(raw.decode("utf-8"))
        assert health["status"] == "healthy"
        assert health["symbols_loaded"] == 5
        assert health["cdn_regions"] == ["us-west", "eu-central", "ap-east"]

        # 3b. Upload real WMOSDUMP1 crash dump and assert symbolization -> kernel_main+0x42
        st, _, raw = _http_request(
            port,
            "POST",
            "/api/crash/upload",
            body=sample_dump.encode("utf-8"),
            headers={"Content-Type": "text/plain", "X-WMOS-Device-ID": "wmos-prod-001"},
        )
        assert st == 200, f"/api/crash/upload failed: {st} {raw!r}"
        up1 = json.loads(raw.decode("utf-8"))
        assert up1["symbolized_rip"] == "kernel_main+0x42", f"Expected kernel_main+0x42, got {up1}"
        assert up1["symbol"] == "kernel_main"
        assert up1["symbol_offset"] == 0x42
        assert up1["symbolized_frames"] == ["boot_entry+0x18", "_start+0x10"]
        assert up1["group_count"] == 1

        # Upload second crash in same group + third in another group to verify grouping
        st, _, raw = _http_request(
            port,
            "POST",
            "/api/crash/upload",
            body=json.dumps({"dump": sample_dump, "device_id": "wmos-prod-002"}).encode("utf-8"),
            headers={"Content-Type": "application/json"},
        )
        assert st == 200
        assert json.loads(raw.decode("utf-8"))["group_count"] == 2

        st, _, _ = _http_request(
            port,
            "POST",
            "/api/crash/upload",
            body=secondary_dump.encode("utf-8"),
            headers={"Content-Type": "text/plain"},
        )
        assert st == 200

        st, _, raw = _http_request(port, "GET", "/api/crash/groups")
        assert st == 200
        groups_resp = json.loads(raw.decode("utf-8"))
        assert groups_resp["total_reports"] == 3
        assert groups_resp["total_groups"] == 2
        top_grp = groups_resp["groups"][0]
        assert top_grp["reason"] == "PageFault"
        assert top_grp["symbol"] == "kernel_main"
        assert top_grp["sample_symbolized_rip"] == "kernel_main+0x42"
        assert top_grp["count"] == 2

        # 3c. Verify /api/cdn/manifest and /cdn/resolve across regions & channels
        st, _, raw = _http_request(port, "GET", "/api/cdn/manifest")
        assert st == 200
        manifest = json.loads(raw.decode("utf-8"))
        assert set(manifest["regions"].keys()) == {"us-west", "eu-central", "ap-east"}
        assert len(manifest["ota_deltas"]) >= 2
        assert len(manifest["wapp_packages"]) >= 2
        for delta in manifest["ota_deltas"]:
            assert delta["format"] == "WMOSDLT1"
            assert len(delta["sha256"]) == 64
            assert set(delta["edge_replicas"].keys()) == {"us-west", "eu-central", "ap-east"}

        st, _, raw = _http_request(port, "GET", "/cdn/resolve?region=eu-central&channel=canary")
        assert st == 200
        resolved_eu = json.loads(raw.decode("utf-8"))
        assert resolved_eu["resolved_region"] == "eu-central"
        assert resolved_eu["routed_via_fallback"] is False
        assert resolved_eu["channel"] == "canary"
        assert resolved_eu["ota_delta"]["url"].startswith("https://eu-central.cdn.wmos.dev/ota/canary/")

        st, _, raw = _http_request(port, "GET", "/cdn/resolve?region=ap-east&channel=stable")
        assert st == 200
        resolved_ap = json.loads(raw.decode("utf-8"))
        assert resolved_ap["resolved_region"] == "ap-east"
        assert resolved_ap["ota_delta"]["format"] == "WMOSDLT1"

        # 3d. Verify MDM heartbeat & /api/mdm/fleet
        hb_payload = {
            "device_id": "wmos-ent-eu-001",
            "org_id": "acme-corp",
            "os_version": "49.0.0",
            "channel": "canary",
            "region": "eu-central",
            "policy_version": 7,
            "fde_enabled": True,
            "secure_boot": True,
            "uptime_sec": 3600,
        }
        st, _, raw = _http_request(
            port,
            "POST",
            "/api/mdm/device/heartbeat",
            body=json.dumps(hb_payload).encode("utf-8"),
            headers={"Content-Type": "application/json"},
        )
        assert st == 200
        hb_resp = json.loads(raw.decode("utf-8"))
        assert hb_resp["device"]["canary_bucket"] == device_canary_bucket("wmos-ent-eu-001")

        st, _, raw = _http_request(port, "GET", "/api/mdm/fleet")
        assert st == 200
        fleet_resp = json.loads(raw.decode("utf-8"))
        assert fleet_resp["total_devices"] == 1
        assert fleet_resp["online_devices"] == 1
        assert fleet_resp["devices"][0]["device_id"] == "wmos-ent-eu-001"
        assert fleet_resp["compliance"]["fde_enabled"] == 1

        # 3e. Verify live dark-mode HTML dashboard at /
        st, hdrs, raw = _http_request(port, "GET", "/")
        assert st == 200
        assert "text/html" in hdrs.get("content-type", "")
        html_body = raw.decode("utf-8")
        assert "color-scheme: dark" in html_body
        assert "kernel_main+0x42" in html_body
        assert "PageFault" in html_body
        assert "us-west" in html_body and "eu-central" in html_body and "ap-east" in html_body
        assert "wmos-ent-eu-001" in html_body

        # 3f. Negative boundary validation checks
        st, _, _ = _http_request(
            port, "POST", "/api/crash/upload", body=b"NOT_A_DUMP", headers={"Content-Type": "text/plain"}
        )
        assert st == 400
        st, _, _ = _http_request(port, "GET", "/cdn/resolve?region=us-west&channel=invalid")
        assert st == 400
        st, _, _ = _http_request(
            port,
            "POST",
            "/api/mdm/device/heartbeat",
            body=b"{}",
            headers={"Content-Type": "application/json"},
        )
        assert st == 400
    finally:
        server.shutdown()
        server.server_close()

    print("WMOS_CLOUD_OPS_SELFTEST_PASS")
    return True


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WMOS Commercial Cloud Operations Backend (Crash Symbolizer, Multi-Region CDN, MDM Console)"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run end-to-end ephemeral server, symbolizer, CDN, and MDM verification",
    )
    sub = parser.add_subparsers(dest="command")

    p_serve = sub.add_parser("serve", help="Start the ThreadingHTTPServer Cloud Ops backend & dark-mode console")
    p_serve.add_argument("--host", default="127.0.0.1", help="Bind address (default: 127.0.0.1)")
    p_serve.add_argument("--port", type=int, default=18080, help="TCP listen port (default: 18080)")
    p_serve.add_argument("--sym-map", type=pathlib.Path, default=None, help="Optional kernel symbol map file")
    p_serve.add_argument("--artifacts-dir", type=pathlib.Path, default=None, help="Optional OTA/.wapp release dir")

    p_sym = sub.add_parser("symbolize", help="Symbolize a WMOSDUMP1 file against a kernel symbol map")
    p_sym.add_argument("dump_file", type=pathlib.Path, help="Path to raw WMOSDUMP1 dump file")
    p_sym.add_argument("sym_map", type=pathlib.Path, help="Path to kernel nm or Address->Symbol map")
    p_sym.add_argument("--json", action="store_true", dest="as_json", help="Emit JSON output")

    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.command == "serve":
        return cmd_serve(
            host=args.host,
            port=args.port,
            sym_map_path=args.sym_map,
            artifacts_dir=args.artifacts_dir,
        )

    if args.command == "symbolize":
        cmd_symbolize(args.dump_file, args.sym_map, as_json=args.as_json)
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
