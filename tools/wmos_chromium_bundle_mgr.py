#!/usr/bin/env python3
"""WMOS Chromium MicroVM Extension Bundle Manager (`WMVMBND1`).

Pure Python 3 standard-library CLI that packs, inspects, verifies, and extracts
checksummed `.wmvm` extension bundles containing:
  - `vmlinuz` (required)
  - `initramfs.cpio.gz` (required)
  - `chrome-rootfs.ext4` (required)
  - `manifest.json` (optional)

Binary layout (`WMVMBND1`, little-endian):
  - Fixed header (32 bytes):
      magic[8]       = b"WMVMBND1"
      version u32    = 1
      entry_count u32
      payload_off u64
      total_bytes u64
  - Entry table (`entry_count` variable-length records):
      name_len u16
      name_utf8[name_len]
      role u8        (1=kernel, 2=initramfs, 3=rootfs, 4=manifest)
      flags u8       (0)
      reserved u16   (0)
      offset u64
      size u64
      sha256[32]
  - Concatenated payload bytes
  - Trailing overall SHA-256 digest (32 bytes over all preceding bytes)
"""

from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import struct
import sys
import tempfile
from typing import Any

BUNDLE_MAGIC = b"WMVMBND1"
BUNDLE_VERSION = 1
HEADER_FMT = "<8sIIQQ"
HEADER_SIZE = struct.calcsize(HEADER_FMT)
ENTRY_META_FMT = "<BBHQQ32s"
ENTRY_META_SIZE = struct.calcsize(ENTRY_META_FMT)
TRAILER_DIGEST_SIZE = 32
MAX_ENTRY_NAME_BYTES = 255
CHUNK_SIZE = 65536

ROLE_OTHER = 0
ROLE_KERNEL = 1
ROLE_INITRAMFS = 2
ROLE_ROOTFS = 3
ROLE_MANIFEST = 4

ROLE_NAMES: dict[int, str] = {
    ROLE_OTHER: "other",
    ROLE_KERNEL: "kernel",
    ROLE_INITRAMFS: "initramfs",
    ROLE_ROOTFS: "rootfs",
    ROLE_MANIFEST: "manifest",
}

REQUIRED_ENTRIES: tuple[tuple[str, int], ...] = (
    ("vmlinuz", ROLE_KERNEL),
    ("initramfs.cpio.gz", ROLE_INITRAMFS),
    ("chrome-rootfs.ext4", ROLE_ROOTFS),
)

OPTIONAL_ENTRIES: tuple[tuple[str, int], ...] = (
    ("manifest.json", ROLE_MANIFEST),
)


class BundleError(ValueError):
    """Raised when a `.wmvm` bundle fails format, bounds, or digest checks."""


def _validate_entry_name(name: str) -> bytes:
    if not name or "/" in name or "\\" in name or name in (".", ".."):
        raise BundleError(f"Invalid bundle entry name: {name!r}")
    if "\x00" in name:
        raise BundleError(f"NUL byte in bundle entry name: {name!r}")
    raw = name.encode("utf-8")
    if len(raw) > MAX_ENTRY_NAME_BYTES:
        raise BundleError(f"Bundle entry name exceeds {MAX_ENTRY_NAME_BYTES} bytes: {name!r}")
    return raw


def _sha256_file(path: Path) -> tuple[int, bytes]:
    digest = hashlib.sha256()
    size = 0
    with path.open("rb") as fh:
        while True:
            chunk = fh.read(CHUNK_SIZE)
            if not chunk:
                break
            size += len(chunk)
            digest.update(chunk)
    return size, digest.digest()


def _parse_bundle_index(path: Path) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    if not path.is_file():
        raise BundleError(f"Bundle file not found: {path}")
    file_size = path.stat().st_size
    if file_size < HEADER_SIZE + TRAILER_DIGEST_SIZE:
        raise BundleError(f"Bundle too small ({file_size} bytes): {path}")

    with path.open("rb") as fh:
        hdr_raw = fh.read(HEADER_SIZE)
        magic, version, entry_count, payload_off, total_bytes = struct.unpack(HEADER_FMT, hdr_raw)
        if magic != BUNDLE_MAGIC:
            raise BundleError(f"Invalid bundle magic: {magic!r} (expected {BUNDLE_MAGIC!r})")
        if version != BUNDLE_VERSION:
            raise BundleError(f"Unsupported bundle version: {version} (expected {BUNDLE_VERSION})")
        if total_bytes != file_size:
            raise BundleError(f"Bundle size mismatch: header says {total_bytes}, file is {file_size}")
        if entry_count == 0 or entry_count > 64:
            raise BundleError(f"Invalid entry count: {entry_count}")

        trailer_off = file_size - TRAILER_DIGEST_SIZE
        if payload_off < HEADER_SIZE or payload_off > trailer_off:
            raise BundleError(f"Invalid payload offset: {payload_off}")

        entries: list[dict[str, Any]] = []
        seen_names: set[str] = set()
        expected_next_off = payload_off
        for _ in range(entry_count):
            pos = fh.tell()
            if pos + 2 > payload_off:
                raise BundleError("Truncated entry name length in bundle table")
            (name_len,) = struct.unpack("<H", fh.read(2))
            if name_len == 0 or name_len > MAX_ENTRY_NAME_BYTES:
                raise BundleError(f"Invalid entry name length: {name_len}")
            if fh.tell() + name_len + ENTRY_META_SIZE > payload_off:
                raise BundleError("Truncated entry record in bundle table")
            name_raw = fh.read(name_len)
            try:
                name = name_raw.decode("utf-8")
            except UnicodeDecodeError as exc:
                raise BundleError("Entry name is not valid UTF-8") from exc
            _validate_entry_name(name)
            if name in seen_names:
                raise BundleError(f"Duplicate bundle entry name: {name!r}")
            seen_names.add(name)

            role, flags, reserved, offset, size, sha256_raw = struct.unpack(
                ENTRY_META_FMT, fh.read(ENTRY_META_SIZE)
            )
            if flags != 0 or reserved != 0:
                raise BundleError(f"Unsupported entry flags/reserved for {name!r}")
            if offset != expected_next_off:
                raise BundleError(
                    f"Non-contiguous payload offset for {name!r}: expected {expected_next_off}, got {offset}"
                )
            if offset + size > trailer_off:
                raise BundleError(f"Payload out of bounds for {name!r}")
            expected_next_off = offset + size
            entries.append(
                {
                    "name": name,
                    "role": role,
                    "role_name": ROLE_NAMES.get(role, "unknown"),
                    "offset": offset,
                    "size": size,
                    "sha256": sha256_raw,
                    "sha256_hex": sha256_raw.hex(),
                }
            )

        if fh.tell() != payload_off:
            raise BundleError(
                f"Entry table size mismatch: ended at {fh.tell()}, payload starts at {payload_off}"
            )
        if expected_next_off != trailer_off:
            raise BundleError(
                f"Payload end mismatch: ended at {expected_next_off}, trailer starts at {trailer_off}"
            )

        fh.seek(trailer_off)
        overall_sha256 = fh.read(TRAILER_DIGEST_SIZE)

    header_info = {
        "magic": magic.decode("ascii"),
        "version": version,
        "entry_count": entry_count,
        "payload_offset": payload_off,
        "total_bytes": total_bytes,
        "overall_sha256_hex": overall_sha256.hex(),
        "overall_sha256": overall_sha256,
    }
    return header_info, entries


def pack_bundle(input_dir: Path, output_path: Path) -> dict[str, Any]:
    if not input_dir.is_dir():
        raise BundleError(f"Input directory does not exist: {input_dir}")

    sources: list[tuple[str, int, Path]] = []
    for name, role in REQUIRED_ENTRIES:
        src = input_dir / name
        if not src.is_file():
            raise BundleError(f"Missing required bundle component: {src}")
        sources.append((name, role, src))
    for name, role in OPTIONAL_ENTRIES:
        src = input_dir / name
        if src.is_file():
            sources.append((name, role, src))

    table_size = 0
    prepared: list[tuple[str, bytes, int, int, bytes, Path]] = []
    for name, role, src in sources:
        name_raw = _validate_entry_name(name)
        size, digest = _sha256_file(src)
        table_size += 2 + len(name_raw) + ENTRY_META_SIZE
        prepared.append((name, name_raw, role, size, digest, src))

    payload_off = HEADER_SIZE + table_size
    payload_bytes = sum(item[3] for item in prepared)
    total_bytes = payload_off + payload_bytes + TRAILER_DIGEST_SIZE

    output_path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".wmvm_pack_", dir=str(output_path.parent))
    tmp_path = Path(tmp_name)
    try:
        overall = hashlib.sha256()
        with os.fdopen(fd, "wb") as out_fh:
            header = struct.pack(
                HEADER_FMT,
                BUNDLE_MAGIC,
                BUNDLE_VERSION,
                len(prepared),
                payload_off,
                total_bytes,
            )
            out_fh.write(header)
            overall.update(header)

            cur_off = payload_off
            for _name, name_raw, role, size, digest, _src in prepared:
                rec = (
                    struct.pack("<H", len(name_raw))
                    + name_raw
                    + struct.pack(ENTRY_META_FMT, role, 0, 0, cur_off, size, digest)
                )
                out_fh.write(rec)
                overall.update(rec)
                cur_off += size

            for _name, _name_raw, _role, _size, _digest, src in prepared:
                with src.open("rb") as in_fh:
                    while True:
                        chunk = in_fh.read(CHUNK_SIZE)
                        if not chunk:
                            break
                        out_fh.write(chunk)
                        overall.update(chunk)

            trailer = overall.digest()
            out_fh.write(trailer)
        os.replace(tmp_path, output_path)
    except Exception:
        if tmp_path.exists():
            tmp_path.unlink()
        raise

    return {
        "output": str(output_path),
        "entry_count": len(prepared),
        "total_bytes": total_bytes,
        "overall_sha256": trailer.hex(),
    }


def verify_bundle(bundle_path: Path) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    header, entries = _parse_bundle_index(bundle_path)
    trailer_off = header["total_bytes"] - TRAILER_DIGEST_SIZE

    overall = hashlib.sha256()
    with bundle_path.open("rb") as fh:
        remaining = trailer_off
        while remaining > 0:
            chunk = fh.read(min(CHUNK_SIZE, remaining))
            if not chunk:
                raise BundleError("Unexpected EOF while hashing bundle")
            overall.update(chunk)
            remaining -= len(chunk)

        if overall.digest() != header["overall_sha256"]:
            raise BundleError(
                f"Overall SHA-256 mismatch: expected {header['overall_sha256_hex']}, got {overall.hexdigest()}"
            )

        for entry in entries:
            fh.seek(entry["offset"])
            edigest = hashlib.sha256()
            rem = entry["size"]
            while rem > 0:
                chunk = fh.read(min(CHUNK_SIZE, rem))
                if not chunk:
                    raise BundleError(f"Unexpected EOF reading entry {entry['name']!r}")
                edigest.update(chunk)
                rem -= len(chunk)
            if edigest.digest() != entry["sha256"]:
                raise BundleError(
                    f"Entry SHA-256 mismatch for {entry['name']!r}: expected {entry['sha256_hex']}, got {edigest.hexdigest()}"
                )

    return header, entries


def extract_bundle(bundle_path: Path, out_dir: Path) -> list[dict[str, Any]]:
    _header, entries = verify_bundle(bundle_path)
    out_dir.mkdir(parents=True, exist_ok=True)

    with bundle_path.open("rb") as fh:
        for entry in entries:
            _validate_entry_name(entry["name"])
            dst = out_dir / entry["name"]
            fh.seek(entry["offset"])
            rem = entry["size"]
            with dst.open("wb") as out_fh:
                while rem > 0:
                    chunk = fh.read(min(CHUNK_SIZE, rem))
                    if not chunk:
                        raise BundleError(f"Unexpected EOF extracting {entry['name']!r}")
                    out_fh.write(chunk)
                    rem -= len(chunk)
    return entries


def _print_inspect(header: dict[str, Any], entries: list[dict[str, Any]]) -> None:
    print(f"Format:   {header['magic']} v{header['version']}")
    print(f"Entries:  {header['entry_count']}")
    print(f"Size:     {header['total_bytes']} bytes (payload @ {header['payload_offset']})")
    print(f"SHA-256:  {header['overall_sha256_hex']}")
    for e in entries:
        print(
            f"  - {e['name']} [{e['role_name']}] offset={e['offset']} "
            f"size={e['size']} sha256={e['sha256_hex']}"
        )


def run_self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="wmos_wmvm_selftest_") as td:
        root = Path(td)
        in_dir = root / "in"
        out_dir = root / "out"
        in_dir.mkdir()

        payloads = {
            "vmlinuz": b"WMOS_TEST_VMLINUZ_" * 128,
            "initramfs.cpio.gz": b"\x1f\x8b\x08\x00" + (b"INITRAMFS" * 96),
            "chrome-rootfs.ext4": b"EXT4_ROOTFS_SLICE_" * 256,
            "manifest.json": b'{"schema":"WMOS-CHROMIUM-VM-V1","bundle":"test"}\n',
        }
        for name, data in payloads.items():
            (in_dir / name).write_bytes(data)

        bundle = root / "chrome.wmvm"
        packed = pack_bundle(in_dir, bundle)
        assert packed["entry_count"] == 4
        assert bundle.is_file()

        hdr, idx_entries = _parse_bundle_index(bundle)
        assert hdr["magic"] == "WMVMBND1"
        assert hdr["version"] == 1
        assert len(idx_entries) == 4
        _print_inspect(hdr, idx_entries)

        vhdr, ventries = verify_bundle(bundle)
        assert vhdr["overall_sha256_hex"] == packed["overall_sha256"]
        assert len(ventries) == 4

        extract_bundle(bundle, out_dir)
        for name, expected in payloads.items():
            actual = (out_dir / name).read_bytes()
            assert actual == expected, f"Extracted mismatch for {name}"

        raw_bytes = bytearray(bundle.read_bytes())
        # Tamper 1-bit in payload, header, entry table, and trailing digest
        tamper_offsets = [
            0,  # magic header
            HEADER_SIZE + 4,  # entry table
            hdr["payload_offset"] + 17,  # payload
            len(raw_bytes) - 1,  # trailing overall SHA-256
        ]
        for off in tamper_offsets:
            tampered = bytearray(raw_bytes)
            tampered[off] ^= 0x01
            bad_path = root / f"bad_{off}.wmvm"
            bad_path.write_bytes(tampered)
            rejected = False
            try:
                verify_bundle(bad_path)
            except BundleError:
                rejected = True
            assert rejected, f"Tampered bundle at offset {off} was not rejected"

    print("WMOS_CHROMIUM_BUNDLE_MGR_SELFTEST_PASS")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Pack, inspect, verify, and extract WMOS `.wmvm` Chromium MicroVM bundles."
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run round-trip pack/inspect/verify/extract and 1-bit tamper rejection self-test.",
    )
    sub = parser.add_subparsers(dest="command")

    p_pack = sub.add_parser("pack", help="Pack kernel/initramfs/rootfs (+ optional manifest) into `.wmvm`.")
    p_pack.add_argument("--input-dir", required=True, type=Path)
    p_pack.add_argument("--output", required=True, type=Path)

    p_inspect = sub.add_parser("inspect", help="Display metadata and entry digests for a `.wmvm` bundle.")
    p_inspect.add_argument("bundle", type=Path)

    p_verify = sub.add_parser("verify", help="Verify structure, per-entry SHA-256, and overall SHA-256.")
    p_verify.add_argument("bundle", type=Path)

    p_extract = sub.add_parser("extract", help="Verify and extract all entries from a `.wmvm` bundle.")
    p_extract.add_argument("bundle", type=Path)
    p_extract.add_argument("--out-dir", required=True, type=Path)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    try:
        if args.self_test:
            return run_self_test()
        if args.command == "pack":
            res = pack_bundle(args.input_dir, args.output)
            print(
                f"Packed {res['entry_count']} entries -> {res['output']} "
                f"({res['total_bytes']} bytes, sha256={res['overall_sha256']})"
            )
            return 0
        if args.command == "inspect":
            hdr, entries = _parse_bundle_index(args.bundle)
            _print_inspect(hdr, entries)
            return 0
        if args.command == "verify":
            hdr, entries = verify_bundle(args.bundle)
            print(
                f"OK {args.bundle} ({hdr['magic']} v{hdr['version']}, "
                f"{len(entries)} entries, sha256={hdr['overall_sha256_hex']})"
            )
            return 0
        if args.command == "extract":
            entries = extract_bundle(args.bundle, args.out_dir)
            print(f"Extracted {len(entries)} verified entries -> {args.out_dir}")
            return 0
        parser.print_help()
        return 1
    except BundleError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
