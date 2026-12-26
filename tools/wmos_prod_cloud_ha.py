#!/usr/bin/env python3
"""
WMOS v84.0.0 SQLite-WAL High-Availability Production Cloud Backend (stdlib-only).

Services:
  1. App Store & CDN Resumable Artifact Service:
     - POST /v1/store/publish
     - GET  /v1/store/index.json (deterministic ETag + If-None-Match 304)
     - GET  /v1/store/blob/<pkg_id> (HTTP 206 Partial Content Range resume + X-SHA256)
  2. Delta OTA Staged Rollout & Auto-Rollback Engine:
     - Binary block-diff delta patcher (WMDELTA2 with zlib op-stream + SHA-256 verification)
     - Canary ring percentage bucketing (SHA-256(device_id) % 100 < rollout_pct)
     - Automatic health circuit-breaker halting rollout when crash rate exceeds threshold
  3. Multi-Tenant WMOS-SYNC2: Zero-Knowledge E2EE Vault:
     - PBKDF2-HMAC-SHA256 bearer token authentication & strict tenant isolation
     - PUT /v1/sync/<domain> & GET /v1/sync/<domain>
     - Rejects non-WMOS-SYNC2: payloads with HTTP 400 PlaintextRejected
     - Enforces optimistic If-Match revision CAS with HTTP 409 Conflict on stale revision
  4. WMOSDUMP1 Crash Minidump Collector, Symbolicator & Observability:
     - POST /v1/crash/symbols & POST /v1/crash/report (addr -> function+0xoffset + stack bucketing)
     - GET  /healthz & GET /metrics (Prometheus text exposition format)
"""

from __future__ import annotations

import argparse
import base64
import contextlib
import hashlib
import hmac
import http.client
import http.server
import json
import os
import pathlib
import re
import sqlite3
import struct
import sys
import tempfile
import threading
import time
import urllib.parse
import zlib
from typing import Any, Dict, Iterator, List, Optional, Sequence, Tuple


WMDELTA2_MAGIC = b"WMDELTA2"
WMDELTA2_OP_COPY = 1
WMDELTA2_OP_LITERAL = 2
WMDELTA2_HEADER_STRUCT = struct.Struct("<8sIQQ32s32sII")

WMOSDUMP1_MAGIC = b"WMOSDUMP1"
WMOSDUMP1_FIXED_STRUCT = struct.Struct("<9sBHIQQQQQHHH")

SYNC2_PREFIX = b"WMOS-SYNC2:"
PBKDF2_ITERATIONS = 100_000
RANGE_HEADER_RE = re.compile(r"^bytes=(\d*)-(\d*)$")


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_bytes(data: bytes) -> bytes:
    return hashlib.sha256(data).digest()


def crc32_u32(data: bytes) -> int:
    return zlib.crc32(data) & 0xFFFFFFFF


def device_canary_bucket(device_id: str) -> int:
    """Deterministic canary bucket in [0, 99]: SHA-256(device_id) % 100."""
    digest = hashlib.sha256(device_id.encode("utf-8")).digest()
    return int.from_bytes(digest, "big") % 100


# ============================================================================
# WMDELTA2 Binary Block-Diff Delta Patcher
# ============================================================================


def create_wmdelta2_patch(
    base_bytes: bytes, target_bytes: bytes, block_size: int = 4096
) -> bytes:
    """Computes a compressed block-level binary delta patch (WMDELTA2)."""
    if block_size < 64 or (block_size & (block_size - 1)) != 0:
        raise ValueError("WMDELTA2 block_size must be a power of two >= 64")

    base_index: Dict[Tuple[int, bytes], int] = {}
    for off in range(0, len(base_bytes), block_size):
        chunk = base_bytes[off : off + block_size]
        if len(chunk) == block_size:
            key = (crc32_u32(chunk), sha256_bytes(chunk))
            base_index.setdefault(key, off)

    ops = bytearray()
    literal_buf = bytearray()

    def flush_literals() -> None:
        if not literal_buf:
            return
        ops.append(WMDELTA2_OP_LITERAL)
        ops.extend(struct.pack("<I", len(literal_buf)))
        ops.extend(literal_buf)
        literal_buf.clear()

    pos = 0
    target_len = len(target_bytes)
    while pos < target_len:
        rem = target_len - pos
        if rem >= block_size:
            candidate = target_bytes[pos : pos + block_size]
            key = (crc32_u32(candidate), sha256_bytes(candidate))
            src_off = base_index.get(key)
            if src_off is not None:
                flush_literals()
                copy_len = block_size
                while (
                    pos + copy_len < target_len
                    and src_off + copy_len < len(base_bytes)
                    and target_bytes[pos + copy_len] == base_bytes[src_off + copy_len]
                    and (copy_len < 16 * 1024 * 1024)
                ):
                    copy_len += 1
                ops.append(WMDELTA2_OP_COPY)
                ops.extend(struct.pack("<QI", src_off, copy_len))
                pos += copy_len
                continue
        take = min(block_size, rem)
        literal_buf.extend(target_bytes[pos : pos + take])
        pos += take

    flush_literals()
    raw_ops = bytes(ops)
    compressed_ops = zlib.compress(raw_ops, level=6)
    header = WMDELTA2_HEADER_STRUCT.pack(
        WMDELTA2_MAGIC,
        block_size,
        len(base_bytes),
        len(target_bytes),
        sha256_bytes(base_bytes),
        sha256_bytes(target_bytes),
        len(compressed_ops),
        crc32_u32(compressed_ops),
    )
    return header + compressed_ops


def apply_wmdelta2_patch(base_bytes: bytes, patch_bytes: bytes) -> bytes:
    """Verifies and applies a WMDELTA2 binary delta patch to base_bytes."""
    if len(patch_bytes) < WMDELTA2_HEADER_STRUCT.size:
        raise ValueError("Truncated WMDELTA2 header")

    (
        magic,
        _block_size,
        base_size,
        target_size,
        expected_base_sha,
        expected_target_sha,
        comp_len,
        expected_ops_crc,
    ) = WMDELTA2_HEADER_STRUCT.unpack_from(patch_bytes, 0)

    if magic != WMDELTA2_MAGIC:
        raise ValueError("Invalid WMDELTA2 magic")
    if len(base_bytes) != base_size or sha256_bytes(base_bytes) != expected_base_sha:
        raise ValueError("WMDELTA2 base image size or SHA-256 mismatch")

    comp_ops = patch_bytes[WMDELTA2_HEADER_STRUCT.size :]
    if len(comp_ops) != comp_len or crc32_u32(comp_ops) != expected_ops_crc:
        raise ValueError("WMDELTA2 compressed op stream length or CRC-32 mismatch")

    ops = zlib.decompress(comp_ops)
    out = bytearray()
    idx = 0
    ops_len = len(ops)
    while idx < ops_len:
        op = ops[idx]
        idx += 1
        if op == WMDELTA2_OP_COPY:
            if idx + 12 > ops_len:
                raise ValueError("Truncated WMDELTA2 COPY op")
            src_off, copy_len = struct.unpack_from("<QI", ops, idx)
            idx += 12
            if src_off + copy_len > len(base_bytes):
                raise ValueError("WMDELTA2 COPY source range out of bounds")
            out.extend(base_bytes[src_off : src_off + copy_len])
        elif op == WMDELTA2_OP_LITERAL:
            if idx + 4 > ops_len:
                raise ValueError("Truncated WMDELTA2 LITERAL header")
            lit_len = struct.unpack_from("<I", ops, idx)[0]
            idx += 4
            if idx + lit_len > ops_len:
                raise ValueError("Truncated WMDELTA2 LITERAL payload")
            out.extend(ops[idx : idx + lit_len])
            idx += lit_len
        else:
            raise ValueError(f"Unknown WMDELTA2 opcode {op:#x}")

    result = bytes(out)
    if len(result) != target_size or sha256_bytes(result) != expected_target_sha:
        raise ValueError("WMDELTA2 reconstructed target size or SHA-256 mismatch")
    return result


# ============================================================================
# WMOSDUMP1 Crash Minidump Codec
# ============================================================================


def build_wmosdump1(
    *,
    device_id: str,
    os_version: str,
    panic_code: int,
    rip: int,
    rsp: int,
    rbp: int,
    cr2: int,
    frames: Sequence[int],
    arch: int = 0x8664,
    timestamp: Optional[int] = None,
) -> bytes:
    """Encodes a binary WMOSDUMP1 kernel/user crash minidump with trailing IEEE CRC-32."""
    ts = int(time.time()) if timestamp is None else int(timestamp)
    dev_raw = device_id.encode("utf-8")
    ver_raw = os_version.encode("utf-8")
    if len(frames) > 256 or len(dev_raw) > 256 or len(ver_raw) > 128:
        raise ValueError("WMOSDUMP1 field bounds exceeded")

    body = bytearray()
    body.extend(
        WMOSDUMP1_FIXED_STRUCT.pack(
            WMOSDUMP1_MAGIC,
            1,
            arch & 0xFFFF,
            panic_code & 0xFFFFFFFF,
            ts & 0xFFFFFFFFFFFFFFFF,
            rip & 0xFFFFFFFFFFFFFFFF,
            rsp & 0xFFFFFFFFFFFFFFFF,
            rbp & 0xFFFFFFFFFFFFFFFF,
            cr2 & 0xFFFFFFFFFFFFFFFF,
            len(frames),
            len(dev_raw),
            len(ver_raw),
        )
    )
    body.extend(dev_raw)
    body.extend(ver_raw)
    for addr in frames:
        body.extend(struct.pack("<Q", addr & 0xFFFFFFFFFFFFFFFF))

    crc = crc32_u32(bytes(body))
    body.extend(struct.pack("<I", crc))
    return bytes(body)


def parse_wmosdump1(raw: bytes) -> Dict[str, Any]:
    """Parses and CRC-32-verifies a WMOSDUMP1 binary crash minidump."""
    min_len = WMOSDUMP1_FIXED_STRUCT.size + 4
    if len(raw) < min_len:
        raise ValueError("WMOSDUMP1 minidump shorter than header")

    payload = raw[:-4]
    expected_crc = struct.unpack_from("<I", raw, len(raw) - 4)[0]
    if crc32_u32(payload) != expected_crc:
        raise ValueError("WMOSDUMP1 CRC-32 mismatch")

    (
        magic,
        version,
        arch,
        panic_code,
        timestamp,
        rip,
        rsp,
        rbp,
        cr2,
        frame_count,
        dev_len,
        ver_len,
    ) = WMOSDUMP1_FIXED_STRUCT.unpack_from(payload, 0)

    if magic != WMOSDUMP1_MAGIC or version != 1:
        raise ValueError("Invalid WMOSDUMP1 magic or version")
    if frame_count > 256 or dev_len > 512 or ver_len > 256:
        raise ValueError("WMOSDUMP1 header counts exceed safety limits")

    off = WMOSDUMP1_FIXED_STRUCT.size
    expected_payload_len = off + dev_len + ver_len + (frame_count * 8)
    if len(payload) != expected_payload_len:
        raise ValueError("WMOSDUMP1 payload length mismatch")

    device_id = payload[off : off + dev_len].decode("utf-8")
    off += dev_len
    os_version = payload[off : off + ver_len].decode("utf-8")
    off += ver_len
    frames: List[int] = []
    for _ in range(frame_count):
        frames.append(struct.unpack_from("<Q", payload, off)[0])
        off += 8

    return {
        "version": version,
        "arch": arch,
        "panic_code": panic_code,
        "timestamp": timestamp,
        "rip": rip,
        "rsp": rsp,
        "rbp": rbp,
        "cr2": cr2,
        "device_id": device_id,
        "os_version": os_version,
        "frames": frames,
        "crc32": expected_crc,
    }


# ============================================================================
# SQLite-WAL High-Availability Persistence Engine
# ============================================================================


class CloudHaStorage:
    """Thread-safe SQLite-WAL persistence backing Store, OTA, Sync Vault, and Crash Symbolicator."""

    def __init__(
        self,
        db_path: pathlib.Path,
        blob_dir: pathlib.Path,
        admin_token: str,
        role: str = "primary",
    ) -> None:
        self.db_path = db_path
        self.blob_dir = blob_dir
        self.admin_token = admin_token
        self.role = role
        self.started_at = time.time()
        self._lock = threading.RLock()

        self.db_path.parent.mkdir(parents=True, exist_ok=True)
        self.blob_dir.mkdir(parents=True, exist_ok=True)

        self.metrics: Dict[str, int] = {
            "http_requests_total": 0,
            "store_range_206_total": 0,
            "sync_plaintext_rejected_total": 0,
            "sync_cas_conflicts_total": 0,
        }
        self._init_schema()

    @contextlib.contextmanager
    def _connect(self) -> Iterator[sqlite3.Connection]:
        conn = sqlite3.connect(str(self.db_path), timeout=15.0, isolation_level=None)
        try:
            conn.row_factory = sqlite3.Row
            conn.execute("PRAGMA journal_mode=WAL;")
            conn.execute("PRAGMA synchronous=FULL;")
            conn.execute("PRAGMA foreign_keys=ON;")
            conn.execute("PRAGMA busy_timeout=10000;")
            yield conn
        finally:
            conn.close()

    def _init_schema(self) -> None:
        with self._lock, self._connect() as conn:
            mode_row = conn.execute("PRAGMA journal_mode;").fetchone()
            if mode_row is None or str(mode_row[0]).lower() != "wal":
                raise RuntimeError("Failed to enable SQLite WAL mode")
            conn.executescript(
                """
                CREATE TABLE IF NOT EXISTS store_packages (
                    pkg_id TEXT PRIMARY KEY,
                    version TEXT NOT NULL,
                    channel TEXT NOT NULL,
                    size_bytes INTEGER NOT NULL,
                    sha256 TEXT NOT NULL,
                    signature_hex TEXT NOT NULL,
                    description TEXT NOT NULL,
                    blob_filename TEXT NOT NULL,
                    published_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS ota_releases (
                    release_id TEXT PRIMARY KEY,
                    base_version TEXT NOT NULL,
                    target_version TEXT NOT NULL,
                    channel TEXT NOT NULL,
                    rollout_pct INTEGER NOT NULL,
                    max_crash_rate_bps INTEGER NOT NULL,
                    min_samples INTEGER NOT NULL,
                    delta_blob BLOB NOT NULL,
                    delta_sha256 TEXT NOT NULL,
                    target_sha256 TEXT NOT NULL,
                    halted INTEGER NOT NULL DEFAULT 0,
                    halt_reason TEXT NOT NULL DEFAULT '',
                    check_count INTEGER NOT NULL DEFAULT 0,
                    boot_ok_count INTEGER NOT NULL DEFAULT 0,
                    crash_count INTEGER NOT NULL DEFAULT 0,
                    created_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS sync_tenants (
                    tenant_id TEXT PRIMARY KEY,
                    salt_hex TEXT NOT NULL,
                    verifier_hex TEXT NOT NULL,
                    created_at INTEGER NOT NULL
                );

                CREATE TABLE IF NOT EXISTS sync_vault (
                    tenant_id TEXT NOT NULL,
                    domain TEXT NOT NULL,
                    revision INTEGER NOT NULL,
                    etag TEXT NOT NULL,
                    ciphertext BLOB NOT NULL,
                    sha256 TEXT NOT NULL,
                    updated_at INTEGER NOT NULL,
                    PRIMARY KEY (tenant_id, domain),
                    FOREIGN KEY (tenant_id) REFERENCES sync_tenants(tenant_id)
                );

                CREATE TABLE IF NOT EXISTS crash_symbols (
                    module TEXT NOT NULL,
                    sym_addr_hex TEXT NOT NULL,
                    sym_size INTEGER NOT NULL,
                    sym_name TEXT NOT NULL,
                    PRIMARY KEY (module, sym_addr_hex)
                );

                CREATE TABLE IF NOT EXISTS crash_reports (
                    report_id TEXT PRIMARY KEY,
                    device_id TEXT NOT NULL,
                    os_version TEXT NOT NULL,
                    panic_code INTEGER NOT NULL,
                    rip_hex TEXT NOT NULL,
                    top_symbol TEXT NOT NULL,
                    stack_json TEXT NOT NULL,
                    bucket_id TEXT NOT NULL,
                    created_at INTEGER NOT NULL
                );
                """
            )

    def checkpoint_close(self) -> None:
        with self._lock, self._connect() as conn:
            conn.execute("PRAGMA wal_checkpoint(TRUNCATE);")

    def verify_admin(self, auth_header: Optional[str]) -> bool:
        if not auth_header or not auth_header.startswith("Bearer "):
            return False
        supplied = auth_header[len("Bearer ") :].strip()
        return bool(self.admin_token) and hmac.compare_digest(supplied, self.admin_token)

    def bump_metric(self, key: str, delta: int = 1) -> None:
        with self._lock:
            self.metrics[key] = self.metrics.get(key, 0) + delta

    # ---- Service 1: App Store & CDN Resumable Artifacts ----

    def publish_package(
        self,
        *,
        pkg_id: str,
        version: str,
        channel: str,
        description: str,
        signature_hex: str,
        expected_sha256: str,
        blob: bytes,
    ) -> Dict[str, Any]:
        if not re.fullmatch(r"[a-zA-Z0-9._-]{1,64}", pkg_id):
            raise ValueError("Invalid pkg_id format")
        actual_sha = sha256_hex(blob)
        if expected_sha256 and actual_sha.lower() != expected_sha256.lower():
            raise ValueError("Uploaded artifact SHA-256 mismatch")

        blob_filename = f"{pkg_id}-{version}-{actual_sha[:12]}.bin"
        final_path = self.blob_dir / blob_filename
        tmp_path = self.blob_dir / f".{blob_filename}.tmp.{os.getpid()}"
        tmp_path.write_bytes(blob)
        os.replace(tmp_path, final_path)

        now = int(time.time())
        with self._lock, self._connect() as conn:
            conn.execute("BEGIN IMMEDIATE;")
            conn.execute(
                """
                INSERT INTO store_packages (
                    pkg_id, version, channel, size_bytes, sha256,
                    signature_hex, description, blob_filename, published_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(pkg_id) DO UPDATE SET
                    version=excluded.version,
                    channel=excluded.channel,
                    size_bytes=excluded.size_bytes,
                    sha256=excluded.sha256,
                    signature_hex=excluded.signature_hex,
                    description=excluded.description,
                    blob_filename=excluded.blob_filename,
                    published_at=excluded.published_at;
                """,
                (
                    pkg_id,
                    version,
                    channel,
                    len(blob),
                    actual_sha,
                    signature_hex,
                    description,
                    blob_filename,
                    now,
                ),
            )
            conn.execute("COMMIT;")

        return {
            "pkg_id": pkg_id,
            "version": version,
            "channel": channel,
            "size_bytes": len(blob),
            "sha256": actual_sha,
            "blob_url": f"/v1/store/blob/{pkg_id}",
        }

    def get_store_index(self) -> Tuple[bytes, str]:
        with self._lock, self._connect() as conn:
            rows = conn.execute(
                """
                SELECT pkg_id, version, channel, size_bytes, sha256,
                       signature_hex, description, published_at
                FROM store_packages
                ORDER BY pkg_id ASC;
                """
            ).fetchall()

        packages = [
            {
                "pkg_id": r["pkg_id"],
                "version": r["version"],
                "channel": r["channel"],
                "size_bytes": r["size_bytes"],
                "sha256": r["sha256"],
                "signature_hex": r["signature_hex"],
                "description": r["description"],
                "published_at": r["published_at"],
                "blob_url": f"/v1/store/blob/{r['pkg_id']}",
            }
            for r in rows
        ]
        body = json.dumps(
            {"schema": "wmos.store.index.v1", "packages": packages},
            sort_keys=True,
            separators=(",", ":"),
        ).encode("utf-8")
        etag = f'"{sha256_hex(body)}"'
        return body, etag

    def get_package_blob_meta(self, pkg_id: str) -> Optional[Tuple[pathlib.Path, str, int]]:
        with self._lock, self._connect() as conn:
            row = conn.execute(
                "SELECT blob_filename, sha256, size_bytes FROM store_packages WHERE pkg_id = ?;",
                (pkg_id,),
            ).fetchone()
        if row is None:
            return None
        path = self.blob_dir / str(row["blob_filename"])
        if not path.is_file():
            return None
        return path, str(row["sha256"]), int(row["size_bytes"])

    # ---- Service 2: Delta OTA Staged Rollout & Auto-Rollback ----

    def publish_ota_release(self, spec: Dict[str, Any]) -> Dict[str, Any]:
        release_id = str(spec["release_id"])
        base_version = str(spec["base_version"])
        target_version = str(spec["target_version"])
        channel = str(spec.get("channel", "stable"))
        rollout_pct = int(spec.get("rollout_pct", 10))
        if not (0 <= rollout_pct <= 100):
            raise ValueError("rollout_pct must be between 0 and 100")

        max_crash_rate_bps = int(spec.get("max_crash_rate_bps", 500))
        min_samples = max(1, int(spec.get("min_samples", 4)))

        if "delta_b64" in spec:
            delta_blob = base64.b64decode(spec["delta_b64"])
            target_sha256 = str(spec["target_sha256"]).lower()
        else:
            base_raw = base64.b64decode(spec["base_b64"])
            target_raw = base64.b64decode(spec["target_b64"])
            delta_blob = create_wmdelta2_patch(base_raw, target_raw)
            target_sha256 = sha256_hex(target_raw)

        if delta_blob[:8] != WMDELTA2_MAGIC:
            raise ValueError("OTA delta payload lacks WMDELTA2 header")

        delta_sha256 = sha256_hex(delta_blob)
        now = int(time.time())
        with self._lock, self._connect() as conn:
            conn.execute("BEGIN IMMEDIATE;")
            conn.execute(
                """
                INSERT INTO ota_releases (
                    release_id, base_version, target_version, channel,
                    rollout_pct, max_crash_rate_bps, min_samples,
                    delta_blob, delta_sha256, target_sha256,
                    halted, halt_reason, check_count, boot_ok_count, crash_count, created_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, '', 0, 0, 0, ?)
                ON CONFLICT(release_id) DO UPDATE SET
                    rollout_pct=excluded.rollout_pct,
                    max_crash_rate_bps=excluded.max_crash_rate_bps,
                    min_samples=excluded.min_samples,
                    delta_blob=excluded.delta_blob,
                    delta_sha256=excluded.delta_sha256,
                    target_sha256=excluded.target_sha256;
                """,
                (
                    release_id,
                    base_version,
                    target_version,
                    channel,
                    rollout_pct,
                    max_crash_rate_bps,
                    min_samples,
                    delta_blob,
                    delta_sha256,
                    target_sha256,
                    now,
                ),
            )
            conn.execute("COMMIT;")

        return {
            "release_id": release_id,
            "base_version": base_version,
            "target_version": target_version,
            "rollout_pct": rollout_pct,
            "delta_bytes": len(delta_blob),
            "delta_sha256": delta_sha256,
            "target_sha256": target_sha256,
        }

    def check_ota_for_device(
        self, device_id: str, current_version: str, channel: str
    ) -> Dict[str, Any]:
        bucket = device_canary_bucket(device_id)
        with self._lock, self._connect() as conn:
            conn.execute("BEGIN IMMEDIATE;")
            row = conn.execute(
                """
                SELECT release_id, base_version, target_version, rollout_pct,
                       delta_sha256, target_sha256, halted, halt_reason
                FROM ota_releases
                WHERE base_version = ? AND channel = ?
                ORDER BY created_at DESC
                LIMIT 1;
                """,
                (current_version, channel),
            ).fetchone()
            if row is None:
                conn.execute("COMMIT;")
                return {
                    "update_available": False,
                    "status": "up_to_date",
                    "bucket": bucket,
                }

            conn.execute(
                "UPDATE ota_releases SET check_count = check_count + 1 WHERE release_id = ?;",
                (row["release_id"],),
            )
            conn.execute("COMMIT;")

        if int(row["halted"]) != 0:
            return {
                "update_available": False,
                "status": "circuit_breaker_halted",
                "release_id": row["release_id"],
                "auto_rollback_to": row["base_version"],
                "halt_reason": row["halt_reason"],
                "bucket": bucket,
            }

        rollout_pct = int(row["rollout_pct"])
        if bucket < rollout_pct:
            return {
                "update_available": True,
                "status": "eligible",
                "release_id": row["release_id"],
                "target_version": row["target_version"],
                "bucket": bucket,
                "rollout_pct": rollout_pct,
                "delta_sha256": row["delta_sha256"],
                "target_sha256": row["target_sha256"],
                "delta_url": f"/v1/ota/delta/{row['release_id']}",
            }

        return {
            "update_available": False,
            "status": "canary_deferred",
            "release_id": row["release_id"],
            "bucket": bucket,
            "rollout_pct": rollout_pct,
        }

    def get_ota_delta(self, release_id: str) -> Optional[Tuple[bytes, str]]:
        with self._lock, self._connect() as conn:
            row = conn.execute(
                "SELECT delta_blob, delta_sha256, halted FROM ota_releases WHERE release_id = ?;",
                (release_id,),
            ).fetchone()
        if row is None or int(row["halted"]) != 0:
            return None
        return bytes(row["delta_blob"]), str(row["delta_sha256"])

    def record_ota_telemetry(
        self, release_id: str, device_id: str, outcome: str
    ) -> Optional[Dict[str, Any]]:
        if outcome not in ("boot_ok", "crash"):
            raise ValueError("outcome must be 'boot_ok' or 'crash'")

        with self._lock, self._connect() as conn:
            conn.execute("BEGIN IMMEDIATE;")
            row = conn.execute(
                """
                SELECT base_version, target_version, rollout_pct,
                       max_crash_rate_bps, min_samples, halted, halt_reason,
                       boot_ok_count, crash_count
                FROM ota_releases
                WHERE release_id = ?;
                """,
                (release_id,),
            ).fetchone()
            if row is None:
                conn.execute("COMMIT;")
                return None

            boot_ok = int(row["boot_ok_count"]) + (1 if outcome == "boot_ok" else 0)
            crashes = int(row["crash_count"]) + (1 if outcome == "crash" else 0)
            total = boot_ok + crashes
            max_bps = int(row["max_crash_rate_bps"])
            min_samples = int(row["min_samples"])
            halted = int(row["halted"])
            halt_reason = str(row["halt_reason"])
            rollout_pct = int(row["rollout_pct"])

            crash_bps = (crashes * 10_000) // max(1, total)
            if halted == 0 and total >= min_samples and (crashes * 10_000) > (total * max_bps):
                halted = 1
                rollout_pct = 0
                halt_reason = (
                    f"Auto-rollback circuit breaker tripped by {device_id}: "
                    f"crash_rate_bps={crash_bps} > threshold_bps={max_bps} "
                    f"({crashes}/{total} samples)"
                )

            conn.execute(
                """
                UPDATE ota_releases
                SET boot_ok_count = ?, crash_count = ?, rollout_pct = ?,
                    halted = ?, halt_reason = ?
                WHERE release_id = ?;
                """,
                (boot_ok, crashes, rollout_pct, halted, halt_reason, release_id),
            )
            conn.execute("COMMIT;")

        return {
            "release_id": release_id,
            "boot_ok_count": boot_ok,
            "crash_count": crashes,
            "crash_rate_bps": crash_bps,
            "halted": bool(halted),
            "rollout_pct": rollout_pct,
            "auto_rollback_to": row["base_version"] if halted else None,
            "halt_reason": halt_reason,
        }

    # ---- Service 3: Multi-Tenant WMOS-SYNC2: Zero-Knowledge E2EE Vault ----

    def register_sync_tenant(self, tenant_id: str, bearer_secret: str) -> Dict[str, Any]:
        if not re.fullmatch(r"[a-zA-Z0-9_-]{2,64}", tenant_id):
            raise ValueError("Invalid tenant_id")
        if len(bearer_secret) < 12:
            raise ValueError("Tenant bearer token must be >= 12 characters")

        salt = os.urandom(16)
        verifier = hashlib.pbkdf2_hmac(
            "sha256", bearer_secret.encode("utf-8"), salt, PBKDF2_ITERATIONS
        )
        now = int(time.time())
        with self._lock, self._connect() as conn:
            conn.execute("BEGIN IMMEDIATE;")
            conn.execute(
                """
                INSERT INTO sync_tenants (tenant_id, salt_hex, verifier_hex, created_at)
                VALUES (?, ?, ?, ?)
                ON CONFLICT(tenant_id) DO UPDATE SET
                    salt_hex=excluded.salt_hex,
                    verifier_hex=excluded.verifier_hex;
                """,
                (tenant_id, salt.hex(), verifier.hex(), now),
            )
            conn.execute("COMMIT;")
        return {"tenant_id": tenant_id, "kdf": "PBKDF2-HMAC-SHA256", "rounds": PBKDF2_ITERATIONS}

    def authenticate_tenant(self, auth_header: Optional[str]) -> Optional[str]:
        if not auth_header or not auth_header.startswith("Bearer "):
            return None
        token = auth_header[len("Bearer ") :].strip()
        if "." not in token:
            return None
        tenant_id, secret = token.split(".", 1)
        with self._lock, self._connect() as conn:
            row = conn.execute(
                "SELECT salt_hex, verifier_hex FROM sync_tenants WHERE tenant_id = ?;",
                (tenant_id,),
            ).fetchone()
        if row is None:
            return None
        salt = bytes.fromhex(str(row["salt_hex"]))
        expected = bytes.fromhex(str(row["verifier_hex"]))
        derived = hashlib.pbkdf2_hmac(
            "sha256", secret.encode("utf-8"), salt, PBKDF2_ITERATIONS
        )
        if not hmac.compare_digest(derived, expected):
            return None
        return tenant_id

    def put_sync_blob(
        self,
        *,
        tenant_id: str,
        domain: str,
        payload: bytes,
        if_match: Optional[str],
    ) -> Tuple[int, Dict[str, Any]]:
        if not re.fullmatch(r"[a-zA-Z0-9._-]{1,64}", domain):
            return 400, {"error": "InvalidDomain", "detail": "Invalid sync domain"}

        # Strict Zero-Knowledge E2EE Envelope Enforcement: reject any non-WMOS-SYNC2: payload.
        if not payload.startswith(SYNC2_PREFIX) or len(payload) <= len(SYNC2_PREFIX) + 12:
            self.bump_metric("sync_plaintext_rejected_total")
            return 400, {
                "error": "PlaintextRejected",
                "detail": "Zero-knowledge vault accepts only WMOS-SYNC2: encrypted envelopes",
            }

        supplied_match = if_match.strip().strip('"') if if_match is not None else None
        digest = sha256_hex(payload)
        now = int(time.time())

        with self._lock, self._connect() as conn:
            conn.execute("BEGIN IMMEDIATE;")
            cur = conn.execute(
                "SELECT revision, etag FROM sync_vault WHERE tenant_id = ? AND domain = ?;",
                (tenant_id, domain),
            ).fetchone()

            if cur is None:
                if supplied_match not in (None, "", "0", "rev-0", "*"):
                    conn.execute("COMMIT;")
                    self.bump_metric("sync_cas_conflicts_total")
                    return 409, {
                        "error": "Conflict",
                        "detail": "Domain has revision 0; stale If-Match precondition failed",
                        "current_revision": 0,
                        "current_etag": '"0"',
                    }
                next_rev = 1
            else:
                cur_rev = int(cur["revision"])
                cur_etag_bare = str(cur["etag"]).strip('"')
                if supplied_match is None or supplied_match not in (
                    str(cur_rev),
                    cur_etag_bare,
                ):
                    conn.execute("COMMIT;")
                    self.bump_metric("sync_cas_conflicts_total")
                    return 409, {
                        "error": "Conflict",
                        "detail": "Optimistic If-Match CAS revision mismatch",
                        "current_revision": cur_rev,
                        "current_etag": str(cur["etag"]),
                    }
                next_rev = cur_rev + 1

            new_etag = f'"rev-{next_rev}-{digest[:16]}"'
            conn.execute(
                """
                INSERT INTO sync_vault (
                    tenant_id, domain, revision, etag, ciphertext, sha256, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(tenant_id, domain) DO UPDATE SET
                    revision=excluded.revision,
                    etag=excluded.etag,
                    ciphertext=excluded.ciphertext,
                    sha256=excluded.sha256,
                    updated_at=excluded.updated_at;
                """,
                (tenant_id, domain, next_rev, new_etag, payload, digest, now),
            )
            conn.execute("COMMIT;")

        return (201 if next_rev == 1 else 200), {
            "tenant_id": tenant_id,
            "domain": domain,
            "revision": next_rev,
            "etag": new_etag,
            "sha256": digest,
            "bytes": len(payload),
        }

    def get_sync_blob(
        self, tenant_id: str, domain: str
    ) -> Optional[Tuple[bytes, int, str, str]]:
        with self._lock, self._connect() as conn:
            row = conn.execute(
                """
                SELECT ciphertext, revision, etag, sha256
                FROM sync_vault
                WHERE tenant_id = ? AND domain = ?;
                """,
                (tenant_id, domain),
            ).fetchone()
        if row is None:
            return None
        return (
            bytes(row["ciphertext"]),
            int(row["revision"]),
            str(row["etag"]),
            str(row["sha256"]),
        )

    # ---- Service 4: WMOSDUMP1 Crash Symbolicator & Prometheus Metrics ----

    def register_symbols(self, entries: Sequence[Dict[str, Any]]) -> int:
        count = 0
        with self._lock, self._connect() as conn:
            conn.execute("BEGIN IMMEDIATE;")
            for item in entries:
                module = str(item.get("module", "wmos-kernel"))
                addr_val = item["addr"]
                sym_addr = (
                    int(addr_val, 16) if isinstance(addr_val, str) else int(addr_val)
                ) & 0xFFFFFFFFFFFFFFFF
                sym_addr_hex = f"{sym_addr:016x}"
                size_val = item.get("size", 256)
                sym_size = int(size_val, 16) if isinstance(size_val, str) else int(size_val)
                sym_name = str(item["name"])
                conn.execute(
                    """
                    INSERT INTO crash_symbols (module, sym_addr_hex, sym_size, sym_name)
                    VALUES (?, ?, ?, ?)
                    ON CONFLICT(module, sym_addr_hex) DO UPDATE SET
                        sym_size=excluded.sym_size,
                        sym_name=excluded.sym_name;
                    """,
                    (module, sym_addr_hex, max(1, sym_size), sym_name),
                )
                count += 1
            conn.execute("COMMIT;")
        return count

    def symbolicate_address(self, conn: sqlite3.Connection, addr: int) -> Tuple[str, str]:
        uaddr = addr & 0xFFFFFFFFFFFFFFFF
        addr_hex = f"{uaddr:016x}"
        row = conn.execute(
            """
            SELECT sym_addr_hex, sym_size, sym_name
            FROM crash_symbols
            WHERE sym_addr_hex <= ?
            ORDER BY sym_addr_hex DESC
            LIMIT 1;
            """,
            (addr_hex,),
        ).fetchone()
        if row is not None:
            sym_addr = int(str(row["sym_addr_hex"]), 16)
            sym_size = int(row["sym_size"])
            if uaddr < sym_addr + sym_size:
                offset = uaddr - sym_addr
                name = str(row["sym_name"])
                return f"{name}+0x{offset:x}", name
        return f"unknown@0x{uaddr:016x}", f"unknown@0x{uaddr:016x}"

    def ingest_crash_minidump(self, raw_dump: bytes) -> Dict[str, Any]:
        parsed = parse_wmosdump1(raw_dump)
        rip_u64 = int(parsed["rip"]) & 0xFFFFFFFFFFFFFFFF
        all_addrs = [rip_u64] + [int(a) & 0xFFFFFFFFFFFFFFFF for a in parsed["frames"]]
        report_id = sha256_hex(raw_dump)[:24]
        now = int(time.time())

        with self._lock, self._connect() as conn:
            conn.execute("BEGIN IMMEDIATE;")
            frames_sym: List[str] = []
            base_funcs: List[str] = []
            for addr in all_addrs:
                sym_with_off, base_fn = self.symbolicate_address(conn, addr)
                frames_sym.append(sym_with_off)
                base_funcs.append(base_fn)

            top_symbol = frames_sym[0] if frames_sym else "unknown"
            bucket_seed = f"panic={parsed['panic_code']}|" + "|".join(base_funcs[:3])
            bucket_id = "bkt-" + sha256_hex(bucket_seed.encode("utf-8"))[:16]

            conn.execute(
                """
                INSERT INTO crash_reports (
                    report_id, device_id, os_version, panic_code,
                    rip_hex, top_symbol, stack_json, bucket_id, created_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
                ON CONFLICT(report_id) DO NOTHING;
                """,
                (
                    report_id,
                    parsed["device_id"],
                    parsed["os_version"],
                    int(parsed["panic_code"]),
                    f"{rip_u64:016x}",
                    top_symbol,
                    json.dumps(frames_sym),
                    bucket_id,
                    now,
                ),
            )
            bkt_row = conn.execute(
                "SELECT COUNT(*) AS cnt FROM crash_reports WHERE bucket_id = ?;",
                (bucket_id,),
            ).fetchone()
            bucket_count = int(bkt_row["cnt"]) if bkt_row is not None else 1
            conn.execute("COMMIT;")

        return {
            "report_id": report_id,
            "device_id": parsed["device_id"],
            "os_version": parsed["os_version"],
            "panic_code": parsed["panic_code"],
            "top_symbol": top_symbol,
            "symbolicated_stack": frames_sym,
            "bucket_id": bucket_id,
            "bucket_count": bucket_count,
        }

    def health_status(self) -> Dict[str, Any]:
        with self._lock, self._connect() as conn:
            journal_mode = str(conn.execute("PRAGMA journal_mode;").fetchone()[0]).lower()
            probe = int(conn.execute("SELECT 1;").fetchone()[0])
        return {
            "status": "ok" if (probe == 1 and journal_mode == "wal") else "degraded",
            "role": self.role,
            "journal_mode": journal_mode,
            "uptime_sec": round(time.time() - self.started_at, 3),
        }

    def prometheus_metrics(self) -> str:
        with self._lock, self._connect() as conn:
            pkg_cnt = int(conn.execute("SELECT COUNT(*) FROM store_packages;").fetchone()[0])
            ota_cnt = int(conn.execute("SELECT COUNT(*) FROM ota_releases;").fetchone()[0])
            halted_cnt = int(
                conn.execute("SELECT COUNT(*) FROM ota_releases WHERE halted = 1;").fetchone()[0]
            )
            sync_cnt = int(conn.execute("SELECT COUNT(*) FROM sync_vault;").fetchone()[0])
            crash_cnt = int(conn.execute("SELECT COUNT(*) FROM crash_reports;").fetchone()[0])
            bucket_cnt = int(
                conn.execute("SELECT COUNT(DISTINCT bucket_id) FROM crash_reports;").fetchone()[0]
            )
            req_total = self.metrics.get("http_requests_total", 0)
            range_206 = self.metrics.get("store_range_206_total", 0)
            pt_rej = self.metrics.get("sync_plaintext_rejected_total", 0)
            cas_409 = self.metrics.get("sync_cas_conflicts_total", 0)

        lines = [
            "# HELP wmos_cloud_http_requests_total Total HTTP requests handled.",
            "# TYPE wmos_cloud_http_requests_total counter",
            f'wmos_cloud_http_requests_total{{role="{self.role}"}} {req_total}',
            "# HELP wmos_store_packages_total Published store packages.",
            "# TYPE wmos_store_packages_total gauge",
            f"wmos_store_packages_total {pkg_cnt}",
            "# HELP wmos_store_range_206_total Resumable HTTP 206 Partial Content responses.",
            "# TYPE wmos_store_range_206_total counter",
            f"wmos_store_range_206_total {range_206}",
            "# HELP wmos_ota_releases_total Registered Delta OTA releases.",
            "# TYPE wmos_ota_releases_total gauge",
            f"wmos_ota_releases_total {ota_cnt}",
            "# HELP wmos_ota_rollouts_halted_total Auto-rollback halted OTA releases.",
            "# TYPE wmos_ota_rollouts_halted_total gauge",
            f"wmos_ota_rollouts_halted_total {halted_cnt}",
            "# HELP wmos_sync_vault_objects_total Encrypted E2EE sync vault blobs.",
            "# TYPE wmos_sync_vault_objects_total gauge",
            f"wmos_sync_vault_objects_total {sync_cnt}",
            "# HELP wmos_sync_plaintext_rejected_total Rejected non-WMOS-SYNC2 plaintext puts.",
            "# TYPE wmos_sync_plaintext_rejected_total counter",
            f"wmos_sync_plaintext_rejected_total {pt_rej}",
            "# HELP wmos_sync_cas_conflicts_total Optimistic If-Match CAS 409 conflicts.",
            "# TYPE wmos_sync_cas_conflicts_total counter",
            f"wmos_sync_cas_conflicts_total {cas_409}",
            "# HELP wmos_crash_reports_total Collected WMOSDUMP1 crash minidumps.",
            "# TYPE wmos_crash_reports_total counter",
            f"wmos_crash_reports_total {crash_cnt}",
            "# HELP wmos_crash_buckets_total Unique symbolicated crash stack buckets.",
            "# TYPE wmos_crash_buckets_total gauge",
            f"wmos_crash_buckets_total {bucket_cnt}",
            "",
        ]
        return "\n".join(lines)


# ============================================================================
# HTTP Handler & Server
# ============================================================================


class CloudHaHttpServer(http.server.ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, server_address: Tuple[str, int], storage: CloudHaStorage) -> None:
        super().__init__(server_address, CloudHaRequestHandler)
        self.storage = storage


class CloudHaRequestHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt: str, *args: Any) -> None:
        # Quiet deterministic operation during automated tests and container probes.
        return

    @property
    def storage(self) -> CloudHaStorage:
        return self.server.storage  # type: ignore[attr-defined]

    def _read_body(self, max_bytes: int = 32 * 1024 * 1024) -> bytes:
        raw_len = self.headers.get("Content-Length")
        if raw_len is None:
            return b""
        length = int(raw_len)
        if length < 0 or length > max_bytes:
            raise ValueError("Payload exceeds allowed Content-Length limit")
        return self.rfile.read(length) if length > 0 else b""

    def _send_bytes(
        self,
        status: int,
        body: bytes,
        content_type: str = "application/json; charset=utf-8",
        extra_headers: Optional[Dict[str, str]] = None,
    ) -> None:
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        if extra_headers:
            for k, v in extra_headers.items():
                self.send_header(k, v)
        self.end_headers()
        if body:
            self.wfile.write(body)

    def _send_json(
        self,
        status: int,
        payload: Dict[str, Any],
        extra_headers: Optional[Dict[str, str]] = None,
    ) -> None:
        raw = json.dumps(payload, sort_keys=True).encode("utf-8")
        self._send_bytes(status, raw, "application/json; charset=utf-8", extra_headers)

    def do_GET(self) -> None:
        self.storage.bump_metric("http_requests_total")
        parsed = urllib.parse.urlsplit(self.path)
        path = parsed.path

        if path == "/healthz":
            health = self.storage.health_status()
            code = 200 if health["status"] == "ok" else 503
            self._send_json(code, health)
            return

        if path == "/metrics":
            text = self.storage.prometheus_metrics().encode("utf-8")
            self._send_bytes(
                200,
                text,
                content_type="text/plain; version=0.0.4; charset=utf-8",
            )
            return

        if path == "/v1/store/index.json":
            body, etag = self.storage.get_store_index()
            inm = self.headers.get("If-None-Match")
            if inm and inm.strip() == etag:
                self._send_bytes(304, b"", extra_headers={"ETag": etag})
                return
            self._send_bytes(200, body, extra_headers={"ETag": etag})
            return

        if path.startswith("/v1/store/blob/"):
            pkg_id = path[len("/v1/store/blob/") :]
            meta = self.storage.get_package_blob_meta(pkg_id)
            if meta is None:
                self._send_json(404, {"error": "NotFound", "pkg_id": pkg_id})
                return
            blob_path, full_sha256, total_size = meta
            base_headers = {
                "Accept-Ranges": "bytes",
                "X-SHA256": full_sha256,
                "ETag": f'"{full_sha256}"',
            }
            range_hdr = self.headers.get("Range")
            if not range_hdr:
                data = blob_path.read_bytes()
                self._send_bytes(
                    200,
                    data,
                    content_type="application/octet-stream",
                    extra_headers=base_headers,
                )
                return

            m = RANGE_HEADER_RE.match(range_hdr.strip())
            if not m or total_size == 0:
                base_headers["Content-Range"] = f"bytes */{total_size}"
                self._send_bytes(416, b"", "application/octet-stream", base_headers)
                return

            s_str, e_str = m.group(1), m.group(2)
            if s_str == "" and e_str == "":
                base_headers["Content-Range"] = f"bytes */{total_size}"
                self._send_bytes(416, b"", "application/octet-stream", base_headers)
                return
            if s_str == "":
                suffix = int(e_str)
                if suffix <= 0:
                    base_headers["Content-Range"] = f"bytes */{total_size}"
                    self._send_bytes(416, b"", "application/octet-stream", base_headers)
                    return
                start = max(0, total_size - suffix)
                end = total_size - 1
            else:
                start = int(s_str)
                end = (total_size - 1) if e_str == "" else min(int(e_str), total_size - 1)

            if start < 0 or start >= total_size or end < start:
                base_headers["Content-Range"] = f"bytes */{total_size}"
                self._send_bytes(416, b"", "application/octet-stream", base_headers)
                return

            with blob_path.open("rb") as fh:
                fh.seek(start)
                chunk = fh.read(end - start + 1)

            self.storage.bump_metric("store_range_206_total")
            base_headers["Content-Range"] = f"bytes {start}-{end}/{total_size}"
            base_headers["X-Chunk-SHA256"] = sha256_hex(chunk)
            self._send_bytes(
                206,
                chunk,
                content_type="application/octet-stream",
                extra_headers=base_headers,
            )
            return

        if path == "/v1/ota/check":
            qs = urllib.parse.parse_qs(parsed.query)
            device_id = qs.get("device_id", [""])[0]
            current_version = qs.get("current_version", [""])[0]
            channel = qs.get("channel", ["stable"])[0]
            if not device_id or not current_version:
                self._send_json(400, {"error": "MissingQueryParams"})
                return
            res = self.storage.check_ota_for_device(device_id, current_version, channel)
            self._send_json(200, res)
            return

        if path.startswith("/v1/ota/delta/"):
            release_id = path[len("/v1/ota/delta/") :]
            delta_res = self.storage.get_ota_delta(release_id)
            if delta_res is None:
                self._send_json(404, {"error": "DeltaUnavailable", "release_id": release_id})
                return
            delta_blob, delta_sha = delta_res
            self._send_bytes(
                200,
                delta_blob,
                content_type="application/octet-stream",
                extra_headers={"X-SHA256": delta_sha},
            )
            return

        if path.startswith("/v1/sync/"):
            tenant_id = self.storage.authenticate_tenant(self.headers.get("Authorization"))
            if tenant_id is None:
                self._send_json(401, {"error": "Unauthorized"})
                return
            domain = path[len("/v1/sync/") :]
            item = self.storage.get_sync_blob(tenant_id, domain)
            if item is None:
                self._send_json(404, {"error": "NotFound", "domain": domain})
                return
            ciphertext, rev, etag, digest = item
            self._send_bytes(
                200,
                ciphertext,
                content_type="application/octet-stream",
                extra_headers={
                    "ETag": etag,
                    "X-Sync-Revision": str(rev),
                    "X-SHA256": digest,
                },
            )
            return

        self._send_json(404, {"error": "RouteNotFound", "path": path})

    def do_POST(self) -> None:
        self.storage.bump_metric("http_requests_total")
        path = urllib.parse.urlsplit(self.path).path
        if self.storage.role == "replica":
            self._send_json(405, {"error": "ReadOnlyReplica"})
            return

        try:
            body = self._read_body()
        except ValueError as exc:
            self._send_json(413, {"error": "PayloadTooLarge", "detail": str(exc)})
            return

        if path == "/v1/store/publish":
            if not self.storage.verify_admin(self.headers.get("Authorization")):
                self._send_json(401, {"error": "UnauthorizedAdmin"})
                return
            try:
                ctype = self.headers.get("Content-Type", "")
                if "application/json" in ctype:
                    doc = json.loads(body.decode("utf-8"))
                    blob = base64.b64decode(doc["blob_b64"])
                    res = self.storage.publish_package(
                        pkg_id=str(doc["pkg_id"]),
                        version=str(doc["version"]),
                        channel=str(doc.get("channel", "stable")),
                        description=str(doc.get("description", "")),
                        signature_hex=str(doc.get("signature_hex", "")),
                        expected_sha256=str(doc.get("sha256", "")),
                        blob=blob,
                    )
                else:
                    res = self.storage.publish_package(
                        pkg_id=self.headers.get("X-Pkg-Id", ""),
                        version=self.headers.get("X-Pkg-Version", "1.0.0"),
                        channel=self.headers.get("X-Pkg-Channel", "stable"),
                        description=self.headers.get("X-Pkg-Description", ""),
                        signature_hex=self.headers.get("X-Signature", ""),
                        expected_sha256=self.headers.get("X-SHA256", ""),
                        blob=body,
                    )
                self._send_json(201, res)
            except (KeyError, ValueError, json.JSONDecodeError) as exc:
                self._send_json(400, {"error": "PublishRejected", "detail": str(exc)})
            return

        if path == "/v1/ota/release":
            if not self.storage.verify_admin(self.headers.get("Authorization")):
                self._send_json(401, {"error": "UnauthorizedAdmin"})
                return
            try:
                doc = json.loads(body.decode("utf-8"))
                res = self.storage.publish_ota_release(doc)
                self._send_json(201, res)
            except (KeyError, ValueError, json.JSONDecodeError) as exc:
                self._send_json(400, {"error": "InvalidOtaRelease", "detail": str(exc)})
            return

        if path == "/v1/ota/telemetry":
            try:
                doc = json.loads(body.decode("utf-8"))
                res = self.storage.record_ota_telemetry(
                    str(doc["release_id"]),
                    str(doc["device_id"]),
                    str(doc["outcome"]),
                )
                if res is None:
                    self._send_json(404, {"error": "UnknownRelease"})
                else:
                    self._send_json(200, res)
            except (KeyError, ValueError, json.JSONDecodeError) as exc:
                self._send_json(400, {"error": "InvalidTelemetry", "detail": str(exc)})
            return

        if path == "/v1/sync/register":
            if not self.storage.verify_admin(self.headers.get("Authorization")):
                self._send_json(401, {"error": "UnauthorizedAdmin"})
                return
            try:
                doc = json.loads(body.decode("utf-8"))
                res = self.storage.register_sync_tenant(
                    str(doc["tenant_id"]), str(doc["bearer_secret"])
                )
                self._send_json(201, res)
            except (KeyError, ValueError, json.JSONDecodeError) as exc:
                self._send_json(400, {"error": "InvalidTenantRegistration", "detail": str(exc)})
            return

        if path == "/v1/crash/symbols":
            if not self.storage.verify_admin(self.headers.get("Authorization")):
                self._send_json(401, {"error": "UnauthorizedAdmin"})
                return
            try:
                doc = json.loads(body.decode("utf-8"))
                loaded = self.storage.register_symbols(doc["symbols"])
                self._send_json(201, {"symbols_registered": loaded})
            except (KeyError, ValueError, json.JSONDecodeError) as exc:
                self._send_json(400, {"error": "InvalidSymbolTable", "detail": str(exc)})
            return

        if path == "/v1/crash/report":
            try:
                res = self.storage.ingest_crash_minidump(body)
                self._send_json(201, res)
            except ValueError as exc:
                self._send_json(400, {"error": "InvalidMinidump", "detail": str(exc)})
            return

        self._send_json(404, {"error": "RouteNotFound", "path": path})

    def do_PUT(self) -> None:
        self.storage.bump_metric("http_requests_total")
        path = urllib.parse.urlsplit(self.path).path
        if self.storage.role == "replica":
            self._send_json(405, {"error": "ReadOnlyReplica"})
            return

        if not path.startswith("/v1/sync/"):
            self._send_json(404, {"error": "RouteNotFound", "path": path})
            return

        tenant_id = self.storage.authenticate_tenant(self.headers.get("Authorization"))
        if tenant_id is None:
            self._send_json(401, {"error": "Unauthorized"})
            return

        try:
            body = self._read_body()
        except ValueError as exc:
            self._send_json(413, {"error": "PayloadTooLarge", "detail": str(exc)})
            return

        domain = path[len("/v1/sync/") :]
        status, res = self.storage.put_sync_blob(
            tenant_id=tenant_id,
            domain=domain,
            payload=body,
            if_match=self.headers.get("If-Match"),
        )
        headers = {"ETag": str(res["etag"])} if "etag" in res else None
        self._send_json(status, res, extra_headers=headers)


# ============================================================================
# Online SQLite-WAL Replicator & End-to-End Self-Test
# ============================================================================


def replicate_sqlite_online(
    primary_db: pathlib.Path,
    replica_db: pathlib.Path,
    heartbeat_file: Optional[pathlib.Path] = None,
) -> None:
    """Performs an atomic SQLite online backup snapshot from primary WAL DB to replica DB."""
    replica_db.parent.mkdir(parents=True, exist_ok=True)
    src = sqlite3.connect(f"file:{primary_db}?mode=ro", uri=True, timeout=10.0)
    dst = sqlite3.connect(str(replica_db), timeout=10.0)
    try:
        src.backup(dst)
        dst.execute("PRAGMA journal_mode=WAL;")
    finally:
        dst.close()
        src.close()
    if heartbeat_file is not None:
        heartbeat_file.parent.mkdir(parents=True, exist_ok=True)
        heartbeat_file.write_text(f"{time.time():.3f}\n", encoding="utf-8")


def _http_call(
    host: str,
    port: int,
    method: str,
    path: str,
    body: Optional[bytes] = None,
    headers: Optional[Dict[str, str]] = None,
) -> Tuple[int, Dict[str, str], bytes]:
    conn = http.client.HTTPConnection(host, port, timeout=10.0)
    try:
        conn.request(method, path, body=body, headers=headers or {})
        resp = conn.getresponse()
        raw = resp.read()
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, hdrs, raw
    finally:
        conn.close()


def run_self_test() -> int:
    ephemeral_admin = os.urandom(24).hex()
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp_str:
        tmp = pathlib.Path(tmp_str)
        db_path = tmp / "db" / "wmos_prod_ha.sqlite3"
        replica_path = tmp / "replica" / "wmos_prod_ha.sqlite3"
        blob_dir = tmp / "blobs"

        storage = CloudHaStorage(
            db_path=db_path,
            blob_dir=blob_dir,
            admin_token=ephemeral_admin,
            role="primary",
        )
        server = CloudHaHttpServer(("127.0.0.1", 0), storage)
        host, port = server.server_address[0], int(server.server_address[1])
        srv_thread = threading.Thread(target=server.serve_forever, daemon=True)
        srv_thread.start()

        admin_hdr = {"Authorization": f"Bearer {ephemeral_admin}"}
        try:
            # 0. Health check confirms SQLite WAL mode active.
            st, _, raw = _http_call(host, port, "GET", "/healthz")
            assert st == 200, f"healthz failed: {st}"
            hdoc = json.loads(raw.decode("utf-8"))
            assert hdoc["status"] == "ok" and hdoc["journal_mode"] == "wal"

            # 1. App Store publish + ETag catalog + resumable HTTP 206 Range download.
            artifact = b"".join(
                hashlib.sha256(f"wmos-pkg-block-{i}".encode("utf-8")).digest()
                for i in range(512)
            )  # 16,384 bytes
            artifact_sha = sha256_hex(artifact)
            pub_doc = {
                "pkg_id": "com.wmos.studio",
                "version": "84.0.0",
                "channel": "stable",
                "description": "WMOS Studio Production Bundle",
                "signature_hex": sha256_hex(b"sig:" + artifact),
                "sha256": artifact_sha,
                "blob_b64": base64.b64encode(artifact).decode("ascii"),
            }
            st, _, _ = _http_call(
                host,
                port,
                "POST",
                "/v1/store/publish",
                json.dumps(pub_doc).encode("utf-8"),
                {**admin_hdr, "Content-Type": "application/json"},
            )
            assert st == 201, f"publish failed: {st}"

            st, idx_hdrs, idx_raw = _http_call(host, port, "GET", "/v1/store/index.json")
            assert st == 200 and "etag" in idx_hdrs
            st_304, _, _ = _http_call(
                host,
                port,
                "GET",
                "/v1/store/index.json",
                headers={"If-None-Match": idx_hdrs["etag"]},
            )
            assert st_304 == 304

            # Download in two resumed Range chunks and verify X-SHA256 + byte-exact reassembly.
            st1, h1, part1 = _http_call(
                host,
                port,
                "GET",
                "/v1/store/blob/com.wmos.studio",
                headers={"Range": "bytes=0-4095"},
            )
            st2, h2, part2 = _http_call(
                host,
                port,
                "GET",
                "/v1/store/blob/com.wmos.studio",
                headers={"Range": "bytes=4096-"},
            )
            assert st1 == 206 and st2 == 206
            assert h1.get("x-sha256") == artifact_sha and h2.get("x-sha256") == artifact_sha
            assert h1.get("content-range") == f"bytes 0-4095/{len(artifact)}"
            assert h2.get("content-range") == f"bytes 4096-{len(artifact)-1}/{len(artifact)}"
            assert sha256_hex(part1 + part2) == artifact_sha

            # 2. Delta OTA WMDELTA2 patch + canary ring bucketing + auto-rollback circuit breaker.
            base_img = (b"WMOS_KERNEL_V79_SECTION_" * 600) + b"TAIL_V79"
            target_img = (
                (b"WMOS_KERNEL_V79_SECTION_" * 300)
                + b"WMOS_V80_HOTPATCH_PAYLOAD!"
                + (b"WMOS_KERNEL_V79_SECTION_" * 300)
                + b"TAIL_V80"
            )
            ota_spec = {
                "release_id": "rel-v84.0.0-rc1",
                "base_version": "84.0.0",
                "target_version": "84.0.0",
                "channel": "stable",
                "rollout_pct": 25,
                "max_crash_rate_bps": 2000,  # 20.00% threshold
                "min_samples": 4,
                "base_b64": base64.b64encode(base_img).decode("ascii"),
                "target_b64": base64.b64encode(target_img).decode("ascii"),
            }
            st, _, ota_raw = _http_call(
                host,
                port,
                "POST",
                "/v1/ota/release",
                json.dumps(ota_spec).encode("utf-8"),
                {**admin_hdr, "Content-Type": "application/json"},
            )
            assert st == 201
            ota_created = json.loads(ota_raw.decode("utf-8"))
            assert ota_created["delta_bytes"] < len(target_img) // 2

            # Find one deterministic canary-eligible device (<25) and one deferred device (>=25).
            canary_dev = next(f"dev-{i}" for i in range(500) if device_canary_bucket(f"dev-{i}") < 25)
            deferred_dev = next(f"dev-{i}" for i in range(500) if device_canary_bucket(f"dev-{i}") >= 25)

            st, _, raw_el = _http_call(
                host,
                port,
                "GET",
                f"/v1/ota/check?device_id={canary_dev}&current_version=84.0.0&channel=stable",
            )
            el_doc = json.loads(raw_el.decode("utf-8"))
            assert st == 200 and el_doc["update_available"] is True

            st, _, raw_def = _http_call(
                host,
                port,
                "GET",
                f"/v1/ota/check?device_id={deferred_dev}&current_version=84.0.0&channel=stable",
            )
            def_doc = json.loads(raw_def.decode("utf-8"))
            assert st == 200 and def_doc["update_available"] is False and def_doc["status"] == "canary_deferred"

            st, dh, delta_bytes = _http_call(host, port, "GET", el_doc["delta_url"])
            assert st == 200 and dh.get("x-sha256") == el_doc["delta_sha256"]
            reconstructed = apply_wmdelta2_patch(base_img, delta_bytes)
            assert reconstructed == target_img and sha256_hex(reconstructed) == el_doc["target_sha256"]

            # Feed 2 boot_ok + 2 crash samples (50% crash rate > 20% threshold) -> auto-rollback trips!
            for idx, outcome in enumerate(["boot_ok", "boot_ok", "crash", "crash"]):
                st, _, tel_raw = _http_call(
                    host,
                    port,
                    "POST",
                    "/v1/ota/telemetry",
                    json.dumps(
                        {
                            "release_id": "rel-v84.0.0-rc1",
                            "device_id": f"probe-{idx}",
                            "outcome": outcome,
                        }
                    ).encode("utf-8"),
                    {"Content-Type": "application/json"},
                )
                assert st == 200
                tel_doc = json.loads(tel_raw.decode("utf-8"))

            assert tel_doc["halted"] is True and tel_doc["auto_rollback_to"] == "84.0.0"

            # Confirm previously eligible canary device now receives circuit_breaker_halted + auto-rollback.
            st, _, raw_halt = _http_call(
                host,
                port,
                "GET",
                f"/v1/ota/check?device_id={canary_dev}&current_version=84.0.0&channel=stable",
            )
            halt_doc = json.loads(raw_halt.decode("utf-8"))
            assert (
                st == 200
                and halt_doc["update_available"] is False
                and halt_doc["status"] == "circuit_breaker_halted"
                and halt_doc["auto_rollback_to"] == "84.0.0"
            )

            # 3. Multi-Tenant WMOS-SYNC2: Zero-Knowledge E2EE Vault (PlaintextRejected 400 + CAS 409).
            tenant_secret = os.urandom(18).hex()
            st, _, _ = _http_call(
                host,
                port,
                "POST",
                "/v1/sync/register",
                json.dumps({"tenant_id": "tenant_alpha", "bearer_secret": tenant_secret}).encode("utf-8"),
                {**admin_hdr, "Content-Type": "application/json"},
            )
            assert st == 201
            sync_hdr = {"Authorization": f"Bearer tenant_alpha.{tenant_secret}"}

            # 3a. Plaintext payload without WMOS-SYNC2: header MUST return 400 PlaintextRejected.
            st, _, pt_raw = _http_call(
                host,
                port,
                "PUT",
                "/v1/sync/keychain",
                b'{"passwords": ["plaintext-not-allowed"]}',
                sync_hdr,
            )
            pt_doc = json.loads(pt_raw.decode("utf-8"))
            assert st == 400 and pt_doc["error"] == "PlaintextRejected"

            # 3b. Valid WMOS-SYNC2: ciphertext write #1 succeeds with revision 1.
            cipher_v1 = b"WMOS-SYNC2:nonce01:" + base64.b64encode(os.urandom(48)) + b":tag01"
            st, put1_hdrs, put1_raw = _http_call(
                host, port, "PUT", "/v1/sync/keychain", cipher_v1, sync_hdr
            )
            put1_doc = json.loads(put1_raw.decode("utf-8"))
            assert st == 201 and put1_doc["revision"] == 1
            etag_v1 = put1_hdrs["etag"]

            # 3c. Stale If-Match revision MUST return 409 Conflict without overwriting v1.
            cipher_stale = b"WMOS-SYNC2:nonce_stale:" + base64.b64encode(os.urandom(48)) + b":tagS"
            st_409, _, raw_409 = _http_call(
                host,
                port,
                "PUT",
                "/v1/sync/keychain",
                cipher_stale,
                {**sync_hdr, "If-Match": '"rev-0-stale"'},
            )
            assert st_409 == 409 and json.loads(raw_409.decode("utf-8"))["error"] == "Conflict"

            # 3d. Matching If-Match advances revision to 2; GET returns exact v2 ciphertext.
            cipher_v2 = b"WMOS-SYNC2:nonce02:" + base64.b64encode(os.urandom(64)) + b":tag02"
            st_v2, _, raw_v2 = _http_call(
                host,
                port,
                "PUT",
                "/v1/sync/keychain",
                cipher_v2,
                {**sync_hdr, "If-Match": etag_v1},
            )
            assert st_v2 == 200 and json.loads(raw_v2.decode("utf-8"))["revision"] == 2

            st_get, get_hdrs, got_cipher = _http_call(
                host, port, "GET", "/v1/sync/keychain", headers=sync_hdr
            )
            assert st_get == 200 and got_cipher == cipher_v2 and get_hdrs.get("x-sync-revision") == "2"

            # 4. WMOSDUMP1 Crash Minidump Collector + Symbolicator + /metrics + Online WAL replica backup.
            symbols = {
                "symbols": [
                    {
                        "module": "wmos-kernel",
                        "addr": "0xffffffff80104000",
                        "size": "0x200",
                        "name": "fs::fsck::replay_jbd2_journal",
                    },
                    {
                        "module": "wmos-kernel",
                        "addr": "0xffffffff80108000",
                        "size": "0x180",
                        "name": "installer::analyze_ntfs_safe_shrink",
                    },
                    {
                        "module": "wmos-kernel",
                        "addr": "0xffffffff80100100",
                        "size": "0x100",
                        "name": "kernel_main",
                    },
                ]
            }
            st, _, _ = _http_call(
                host,
                port,
                "POST",
                "/v1/crash/symbols",
                json.dumps(symbols).encode("utf-8"),
                {**admin_hdr, "Content-Type": "application/json"},
            )
            assert st == 201

            dump_blob = build_wmosdump1(
                device_id="wmos-workstation-01",
                os_version="84.0.0",
                panic_code=0xE4_0001,
                rip=0xFFFFFFFF8010404C,
                rsp=0xFFFF80000020FF00,
                rbp=0xFFFF80000020FF40,
                cr2=0x0,
                frames=[0xFFFFFFFF80108038, 0xFFFFFFFF80100124],
            )
            st, _, crash_raw = _http_call(
                host,
                port,
                "POST",
                "/v1/crash/report",
                dump_blob,
                {"Content-Type": "application/octet-stream"},
            )
            assert st == 201
            crash_doc = json.loads(crash_raw.decode("utf-8"))
            assert crash_doc["top_symbol"] == "fs::fsck::replay_jbd2_journal+0x4c"
            assert crash_doc["symbolicated_stack"] == [
                "fs::fsck::replay_jbd2_journal+0x4c",
                "installer::analyze_ntfs_safe_shrink+0x38",
                "kernel_main+0x24",
            ]
            assert crash_doc["bucket_id"].startswith("bkt-") and crash_doc["bucket_count"] == 1

            # Verify Prometheus /metrics exposition reflects all 4 services.
            st, m_hdrs, m_raw = _http_call(host, port, "GET", "/metrics")
            m_text = m_raw.decode("utf-8")
            assert st == 200 and "version=0.0.4" in m_hdrs.get("content-type", "")
            assert "wmos_store_range_206_total 2" in m_text
            assert "wmos_ota_rollouts_halted_total 1" in m_text
            assert "wmos_sync_plaintext_rejected_total 1" in m_text
            assert "wmos_sync_cas_conflicts_total 1" in m_text
            assert "wmos_crash_reports_total 1" in m_text

            # Verify online SQLite WAL snapshot replication to hot-standby replica DB.
            replicate_sqlite_online(db_path, replica_path)
            replica_store = CloudHaStorage(
                db_path=replica_path,
                blob_dir=blob_dir,
                admin_token=ephemeral_admin,
                role="replica",
            )
            rep_got = replica_store.get_sync_blob("tenant_alpha", "keychain")
            assert rep_got is not None and rep_got[0] == cipher_v2
            replica_store.checkpoint_close()
        finally:
            server.shutdown()
            server.server_close()
            srv_thread.join(timeout=5.0)
            storage.checkpoint_close()

    print("WMOS_PROD_CLOUD_HA_SELFTEST_PASS")
    return 0


def _load_admin_token() -> str:
    token_file = os.environ.get("WMOS_ADMIN_TOKEN_FILE")
    if token_file:
        return pathlib.Path(token_file).read_text(encoding="utf-8").strip()
    env_tok = os.environ.get("WMOS_ADMIN_TOKEN", "").strip()
    if env_tok:
        return env_tok
    return os.urandom(24).hex()


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="WMOS v84.0.0 SQLite-WAL High-Availability Production Cloud Backend"
    )
    parser.add_argument("--self-test", action="store_true", help="Run end-to-end HA cloud self-test")
    parser.add_argument("--role", choices=("primary", "replica"), default="primary")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=8440)
    parser.add_argument("--db", type=pathlib.Path, default=pathlib.Path("dist/cloud_ha.sqlite3"))
    parser.add_argument("--blob-dir", type=pathlib.Path, default=pathlib.Path("dist/cloud_blobs"))
    parser.add_argument("--replicate-loop", action="store_true", help="Run continuous WAL snapshot replicator")
    parser.add_argument("--replica-db", type=pathlib.Path, default=pathlib.Path("dist/cloud_replica.sqlite3"))
    parser.add_argument("--replicate-interval-ms", type=int, default=1500)
    parser.add_argument("--heartbeat-file", type=pathlib.Path, default=None)
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    if args.replicate_loop:
        interval = max(0.2, args.replicate_interval_ms / 1000.0)
        while True:
            if args.db.is_file():
                replicate_sqlite_online(args.db, args.replica_db, args.heartbeat_file)
            time.sleep(interval)

    storage = CloudHaStorage(
        db_path=args.db,
        blob_dir=args.blob_dir,
        admin_token=_load_admin_token(),
        role=args.role,
    )
    server = CloudHaHttpServer((args.host, args.port), storage)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        storage.checkpoint_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
