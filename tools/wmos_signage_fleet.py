#!/usr/bin/env python3
"""
WMOS Industrial Edge & Commercial Digital Signage Fleet Utility (stdlib-only).

Provides commercial signage fleet playlist packaging/verification, bit-exact
`WMOSAB01` dual-slot A/B power-loss tearing simulation matching
`kernel/src/iot/edge_kiosk.rs`, and fleet telemetry aggregation.

Usage:
  python3 tools/wmos_signage_fleet.py --self-test
  python3 tools/wmos_signage_fleet.py pack-playlist --input items.json --output bundle.json
  python3 tools/wmos_signage_fleet.py verify-playlist --manifest bundle.json
  python3 tools/wmos_signage_fleet.py simulate-ab --payload-a "v1" --payload-b "v2"
  python3 tools/wmos_signage_fleet.py aggregate-telemetry --input telemetry.json
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import hmac
import json
import pathlib
import struct
import sys
import tempfile
import zlib
from typing import Any, Dict, List, Optional, Tuple


AB_RECORD_MAGIC = b"WMOSAB01"
AB_HEADER_FMT = "<8sQII"
AB_HEADER_LEN = struct.calcsize(AB_HEADER_FMT)  # 24 bytes
AB_TRAILER_FMT = "<I"
AB_TRAILER_LEN = struct.calcsize(AB_TRAILER_FMT)  # 4 bytes

PLAYLIST_FORMAT = "WMOS-SIGNAGE-PLAYLIST-V1"
VALID_MEDIA_KINDS = ("Image", "Video", "HtmlCard", "EmergencyAlert")


def crc32_ieee(data: bytes) -> int:
    """IEEE 802.3 CRC-32 matching `edge_kiosk::crc32_ieee`."""
    return zlib.crc32(data) & 0xFFFFFFFF


def compute_record_crc32(generation: int, payload: bytes) -> int:
    """Computes the `WMOSAB01` record CRC-32 over magic, generation, length, and payload."""
    prefix = AB_RECORD_MAGIC + struct.pack("<QI", generation, len(payload))
    return crc32_ieee(prefix + payload)


def encode_ab_slot(generation: int, payload: bytes) -> bytes:
    """Encodes a payload into the bit-exact `WMOSAB01` binary slot format."""
    if generation < 0 or generation > 0xFFFFFFFFFFFFFFFF:
        raise ValueError("generation out of u64 range")
    if len(payload) > 0xFFFFFFFF:
        raise ValueError("payload exceeds u32 length")
    crc = compute_record_crc32(generation, payload)
    trailer = (~crc) & 0xFFFFFFFF
    header = struct.pack(AB_HEADER_FMT, AB_RECORD_MAGIC, generation, len(payload), crc)
    return header + payload + struct.pack(AB_TRAILER_FMT, trailer)


def decode_ab_slot(raw: bytes) -> Optional[Dict[str, Any]]:
    """Validates and decodes a raw `WMOSAB01` slot buffer, returning None if torn or corrupt."""
    if len(raw) < AB_HEADER_LEN + AB_TRAILER_LEN:
        return None
    magic, generation, payload_len, stored_crc = struct.unpack_from(AB_HEADER_FMT, raw, 0)
    if magic != AB_RECORD_MAGIC:
        return None
    payload_end = AB_HEADER_LEN + payload_len
    trailer_end = payload_end + AB_TRAILER_LEN
    if len(raw) < trailer_end:
        return None
    payload = raw[AB_HEADER_LEN:payload_end]
    (stored_trailer,) = struct.unpack_from(AB_TRAILER_FMT, raw, payload_end)
    if stored_trailer != ((~stored_crc) & 0xFFFFFFFF):
        return None
    computed_crc = compute_record_crc32(generation, payload)
    if computed_crc != stored_crc:
        return None
    return {
        "generation": generation,
        "crc32": stored_crc,
        "payload": payload,
    }


def recover_from_slots(slot_a: bytes, slot_b: bytes) -> Optional[Dict[str, Any]]:
    """Selects the highest-generation CRC-32-valid record across Slot A and Slot B."""
    rec_a = decode_ab_slot(slot_a)
    rec_b = decode_ab_slot(slot_b)
    if rec_a is not None and rec_b is not None:
        return rec_b if rec_b["generation"] > rec_a["generation"] else rec_a
    return rec_a if rec_a is not None else rec_b


def canonical_json_bytes(obj: Any) -> bytes:
    """Produces deterministic compact UTF-8 JSON bytes for hashing and signing."""
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def _resolve_asset_path(uri: str, asset_dir: Optional[pathlib.Path]) -> Optional[pathlib.Path]:
    if asset_dir is None:
        return None
    if uri.startswith("file://"):
        rel = uri[len("file://"):].lstrip("/")
    else:
        rel = pathlib.PurePosixPath(uri).name
    if not rel:
        return None
    candidate = asset_dir / rel
    if candidate.is_file():
        return candidate
    fallback = asset_dir / pathlib.PurePosixPath(rel).name
    if fallback.is_file():
        return fallback
    return None


def _compute_item_sha256(item: Dict[str, Any], asset_dir: Optional[pathlib.Path]) -> str:
    asset_path = _resolve_asset_path(str(item["uri"]), asset_dir)
    if asset_path is not None:
        return hashlib.sha256(asset_path.read_bytes()).hexdigest()
    existing = item.get("sha256")
    if isinstance(existing, str) and len(existing) == 64:
        int(existing, 16)
        return existing.lower()
    seed = f"{item['id']}|{item['uri']}|{item['kind']}".encode("utf-8")
    return hashlib.sha256(seed).hexdigest()


def _normalize_item(raw: Dict[str, Any], asset_dir: Optional[pathlib.Path]) -> Dict[str, Any]:
    item_id = str(raw["id"]).strip()
    uri = str(raw["uri"]).strip()
    kind = str(raw["kind"]).strip()
    duration_sec = int(raw["duration_sec"])
    start_hour = int(raw["start_hour"])
    end_hour = int(raw["end_hour"])
    cached_locally = bool(raw.get("cached_locally", False))

    if not item_id or not uri:
        raise ValueError("signage item id and uri must be non-empty")
    if kind not in VALID_MEDIA_KINDS:
        raise ValueError(f"unsupported SignageMediaKind: {kind}")
    if duration_sec <= 0:
        raise ValueError(f"duration_sec must be positive for item {item_id}")
    if not (0 <= start_hour <= 24) or not (0 <= end_hour <= 24):
        raise ValueError(f"hour window out of range [0, 24] for item {item_id}")

    return {
        "id": item_id,
        "uri": uri,
        "kind": kind,
        "duration_sec": duration_sec,
        "start_hour": start_hour,
        "end_hour": end_hour,
        "sha256": _compute_item_sha256(raw, asset_dir),
        "cached_locally": cached_locally,
    }


def pack_playlist(
    raw_items: List[Dict[str, Any]],
    fleet_id: str = "default-fleet",
    generation: int = 1,
    asset_dir: Optional[pathlib.Path] = None,
    hmac_key: Optional[str] = None,
) -> Dict[str, Any]:
    """Builds a canonical SHA-256-verified (and optionally HMAC-signed) signage playlist manifest."""
    if not raw_items:
        raise ValueError("playlist must contain at least one item")
    if generation <= 0:
        raise ValueError("generation must be positive")

    items = [_normalize_item(entry, asset_dir) for entry in raw_items]
    manifest_body = {
        "format": PLAYLIST_FORMAT,
        "version": 1,
        "fleet_id": fleet_id,
        "generation": generation,
        "items": items,
    }
    manifest_sha256 = hashlib.sha256(canonical_json_bytes(manifest_body)).hexdigest()

    bundle: Dict[str, Any] = dict(manifest_body)
    bundle["created_utc"] = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    bundle["manifest_sha256"] = manifest_sha256
    if hmac_key is not None:
        sig = hmac.new(
            hmac_key.encode("utf-8"),
            manifest_sha256.encode("ascii"),
            hashlib.sha256,
        ).hexdigest()
        bundle["hmac_sha256"] = sig
    return bundle


def verify_playlist(
    bundle: Dict[str, Any],
    asset_dir: Optional[pathlib.Path] = None,
    hmac_key: Optional[str] = None,
) -> Tuple[bool, List[str]]:
    """Verifies manifest structure, SHA-256 integrity, optional HMAC, and local asset digests."""
    errors: List[str] = []
    if bundle.get("format") != PLAYLIST_FORMAT:
        errors.append(f"invalid format: {bundle.get('format')!r}")
    if bundle.get("version") != 1:
        errors.append(f"unsupported version: {bundle.get('version')!r}")

    items = bundle.get("items")
    if not isinstance(items, list) or not items:
        errors.append("manifest items must be a non-empty list")
        return False, errors

    for idx, item in enumerate(items):
        if not isinstance(item, dict):
            errors.append(f"item[{idx}] is not an object")
            continue
        if item.get("kind") not in VALID_MEDIA_KINDS:
            errors.append(f"item[{idx}] invalid kind: {item.get('kind')!r}")
        dur = item.get("duration_sec")
        if isinstance(dur, bool) or not isinstance(dur, int) or dur <= 0:
            errors.append(f"item[{idx}] invalid duration_sec: {dur!r}")
        sh = item.get("start_hour")
        eh = item.get("end_hour")
        if (
            isinstance(sh, bool)
            or isinstance(eh, bool)
            or not isinstance(sh, int)
            or not isinstance(eh, int)
            or not (0 <= sh <= 24)
            or not (0 <= eh <= 24)
        ):
            errors.append(f"item[{idx}] invalid hour window: {sh!r}..{eh!r}")
        digest = item.get("sha256")
        if not isinstance(digest, str) or len(digest) != 64:
            errors.append(f"item[{idx}] invalid sha256 field")
        else:
            try:
                int(digest, 16)
            except ValueError:
                errors.append(f"item[{idx}] non-hex sha256 field")
            if asset_dir is not None:
                asset_path = _resolve_asset_path(str(item.get("uri", "")), asset_dir)
                if asset_path is not None:
                    actual = hashlib.sha256(asset_path.read_bytes()).hexdigest()
                    if actual != digest.lower():
                        errors.append(
                            f"item[{idx}] asset digest mismatch for {item.get('id')}: "
                            f"expected {digest.lower()}, got {actual}"
                        )

    body = {
        "format": bundle.get("format"),
        "version": bundle.get("version"),
        "fleet_id": bundle.get("fleet_id"),
        "generation": bundle.get("generation"),
        "items": items,
    }
    expected_sha = hashlib.sha256(canonical_json_bytes(body)).hexdigest()
    recorded_sha = str(bundle.get("manifest_sha256", "")).lower()
    if recorded_sha != expected_sha:
        errors.append(f"manifest_sha256 mismatch: expected {expected_sha}, recorded {recorded_sha}")

    if hmac_key is not None:
        expected_sig = hmac.new(
            hmac_key.encode("utf-8"),
            expected_sha.encode("ascii"),
            hashlib.sha256,
        ).hexdigest()
        recorded_sig = str(bundle.get("hmac_sha256", "")).lower()
        if not hmac.compare_digest(recorded_sig, expected_sig):
            errors.append("hmac_sha256 signature verification failed")

    return len(errors) == 0, errors


def aggregate_fleet_telemetry(nodes: List[Dict[str, Any]]) -> Dict[str, Any]:
    """Aggregates integer kiosk fleet health, generation drift, watchdog faults, and rule hits."""
    total_nodes = len(nodes)
    online_nodes = 0
    offline_nodes = 0
    watchdog_healthy = 0
    total_watchdog_faults = 0
    total_rule_triggers = 0
    ab_generations: Dict[str, int] = {}
    max_temp_c: Optional[int] = None
    min_temp_c: Optional[int] = None
    temp_sum = 0
    temp_count = 0

    for node in nodes:
        if bool(node.get("online", False)):
            online_nodes += 1
        else:
            offline_nodes += 1
        if bool(node.get("watchdog_healthy", False)):
            watchdog_healthy += 1
        total_watchdog_faults += int(node.get("watchdog_faults", 0))
        total_rule_triggers += int(node.get("rule_triggers", 0))

        gen_key = str(int(node.get("ab_generation", 0)))
        ab_generations[gen_key] = ab_generations.get(gen_key, 0) + 1

        if "cabinet_temp_c" in node and node["cabinet_temp_c"] is not None:
            t = int(node["cabinet_temp_c"])
            temp_sum += t
            temp_count += 1
            max_temp_c = t if max_temp_c is None else max(max_temp_c, t)
            min_temp_c = t if min_temp_c is None else min(min_temp_c, t)

    avg_temp_c = (temp_sum // temp_count) if temp_count > 0 else None
    return {
        "total_nodes": total_nodes,
        "online_nodes": online_nodes,
        "offline_nodes": offline_nodes,
        "watchdog_healthy": watchdog_healthy,
        "watchdog_unhealthy": total_nodes - watchdog_healthy,
        "total_watchdog_faults": total_watchdog_faults,
        "total_rule_triggers": total_rule_triggers,
        "ab_generation_distribution": ab_generations,
        "cabinet_temp_c": {
            "min": min_temp_c,
            "avg_int": avg_temp_c,
            "max": max_temp_c,
        },
    }


def run_self_test() -> int:
    """Runs comprehensive self-tests for playlist signing, WMOSAB01 tear recovery, and telemetry."""
    # 1. Verify standard IEEE 802.3 CRC-32 test vector matching Rust kernel code.
    assert crc32_ieee(b"123456789") == 0xCBF43926, "IEEE CRC-32 mismatch"

    # 2. Playlist packaging, SHA-256 + HMAC signing, and tamper detection.
    with tempfile.TemporaryDirectory(prefix="wmos_signage_test_") as tmp:
        asset_dir = pathlib.Path(tmp)
        banner_file = asset_dir / "promo-banner.png"
        banner_file.write_bytes(b"\x89PNG\r\n\x1a\nWMOS-TEST-BANNER-PAYLOAD")
        night_file = asset_dir / "night-card.html"
        night_file.write_bytes(b"<html><body>WMOS Night Kiosk</body></html>")

        raw_items = [
            {
                "id": "day-promo",
                "uri": "file:///cache/promo-banner.png",
                "kind": "Image",
                "duration_sec": 12,
                "start_hour": 8,
                "end_hour": 20,
                "cached_locally": True,
            },
            {
                "id": "cloud-reel",
                "uri": "https://cdn.example.com/reel.mp4",
                "kind": "Video",
                "duration_sec": 20,
                "start_hour": 8,
                "end_hour": 20,
                "cached_locally": False,
            },
            {
                "id": "night-info",
                "uri": "file:///cache/night-card.html",
                "kind": "HtmlCard",
                "duration_sec": 30,
                "start_hour": 20,
                "end_hour": 8,
                "cached_locally": True,
            },
        ]

        hmac_secret = "wmos-fleet-test-key-2026"
        manifest_v1 = pack_playlist(
            raw_items,
            fleet_id="retail-east-01",
            generation=1,
            asset_dir=asset_dir,
            hmac_key=hmac_secret,
        )
        ok, errs = verify_playlist(manifest_v1, asset_dir=asset_dir, hmac_key=hmac_secret)
        assert ok and not errs, f"valid manifest failed verification: {errs}"

        # Tampered manifest must fail.
        tampered = json.loads(json.dumps(manifest_v1))
        tampered["items"][0]["duration_sec"] = 999
        ok_tampered, _ = verify_playlist(tampered, asset_dir=asset_dir, hmac_key=hmac_secret)
        assert not ok_tampered, "tampered manifest unexpectedly passed"

        # Tampered asset on disk must fail.
        banner_file.write_bytes(b"\x89PNG\r\n\x1a\nCORRUPTED-BANNER")
        ok_asset_bad, _ = verify_playlist(manifest_v1, asset_dir=asset_dir, hmac_key=hmac_secret)
        assert not ok_asset_bad, "corrupted local asset unexpectedly passed"

        # 3. WMOSAB01 A/B power-loss tear simulation matching kernel/src/iot/edge_kiosk.rs.
        payload_v1 = canonical_json_bytes(manifest_v1)
        manifest_v2 = pack_playlist(
            raw_items,
            fleet_id="retail-east-01",
            generation=2,
            hmac_key=hmac_secret,
        )
        payload_v2 = canonical_json_bytes(manifest_v2)

        slot_a = encode_ab_slot(1, payload_v1)
        slot_b = encode_ab_slot(2, payload_v2)

        # Clean dual-slot chooses highest valid generation (Slot B, gen=2).
        rec_clean = recover_from_slots(slot_a, slot_b)
        assert rec_clean is not None and rec_clean["generation"] == 2
        assert rec_clean["payload"] == payload_v2

        # Sudden power cut mid-write truncates Slot B -> recovers intact Slot A (gen=1).
        slot_b_truncated = slot_b[: AB_HEADER_LEN + (len(payload_v2) // 2)]
        assert decode_ab_slot(slot_b_truncated) is None
        rec_after_cut = recover_from_slots(slot_a, slot_b_truncated)
        assert rec_after_cut is not None
        assert rec_after_cut["generation"] == 1
        assert rec_after_cut["payload"] == payload_v1

        # Torn trailer byte on Slot B -> still recovers intact Slot A (gen=1).
        slot_b_bad_trailer = bytearray(slot_b)
        slot_b_bad_trailer[-1] ^= 0x80
        assert decode_ab_slot(bytes(slot_b_bad_trailer)) is None
        rec_after_trailer = recover_from_slots(slot_a, bytes(slot_b_bad_trailer))
        assert rec_after_trailer is not None
        assert rec_after_trailer["generation"] == 1
        assert rec_after_trailer["payload"] == payload_v1

        # Clean Slot B (gen=2) + torn Slot A (gen=3) -> recovers intact Slot B (gen=2).
        slot_a_gen3_torn = encode_ab_slot(3, b"partial-gen3-payload")[:-3]
        assert decode_ab_slot(slot_a_gen3_torn) is None
        rec_rollback = recover_from_slots(slot_a_gen3_torn, slot_b)
        assert rec_rollback is not None
        assert rec_rollback["generation"] == 2
        assert rec_rollback["payload"] == payload_v2

    # 4. Fleet telemetry aggregator check.
    summary = aggregate_fleet_telemetry(
        [
            {
                "node_id": "kiosk-01",
                "online": True,
                "watchdog_healthy": True,
                "watchdog_faults": 0,
                "rule_triggers": 3,
                "ab_generation": 2,
                "cabinet_temp_c": 42,
            },
            {
                "node_id": "kiosk-02",
                "online": False,
                "watchdog_healthy": True,
                "watchdog_faults": 1,
                "rule_triggers": 5,
                "ab_generation": 1,
                "cabinet_temp_c": 58,
            },
            {
                "node_id": "kiosk-03",
                "online": True,
                "watchdog_healthy": False,
                "watchdog_faults": 2,
                "rule_triggers": 1,
                "ab_generation": 2,
                "cabinet_temp_c": 65,
            },
        ]
    )
    assert summary["total_nodes"] == 3
    assert summary["online_nodes"] == 2
    assert summary["offline_nodes"] == 1
    assert summary["watchdog_healthy"] == 2
    assert summary["watchdog_unhealthy"] == 1
    assert summary["total_watchdog_faults"] == 3
    assert summary["total_rule_triggers"] == 9
    assert summary["ab_generation_distribution"] == {"2": 2, "1": 1}
    assert summary["cabinet_temp_c"] == {"min": 42, "avg_int": 55, "max": 65}

    print("WMOS_SIGNAGE_FLEET_SELFTEST_PASS", flush=True)
    return 0


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WMOS Commercial Signage Fleet Packager, A/B Power-Loss Simulator & Telemetry Aggregator"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in end-to-end self-test and exit 0 on pass",
    )

    sub = parser.add_subparsers(dest="command")

    p_pack = sub.add_parser("pack-playlist", help="Package and hash/sign a signage playlist JSON")
    p_pack.add_argument("--input", required=True, help="Input JSON array (or object with 'items') of signage items")
    p_pack.add_argument("--output", required=True, help="Output playlist manifest JSON path")
    p_pack.add_argument("--fleet-id", default="default-fleet", help="Target kiosk fleet identifier")
    p_pack.add_argument("--generation", type=int, default=1, help="Monotonic playlist generation counter")
    p_pack.add_argument("--asset-dir", default=None, help="Directory of local signage assets to hash")
    p_pack.add_argument("--hmac-key", default=None, help="Optional HMAC-SHA256 signing secret")
    p_pack.add_argument("--slot-out", default=None, help="Optional WMOSAB01 binary slot output path")

    p_verify = sub.add_parser("verify-playlist", help="Verify a packaged signage playlist manifest")
    p_verify.add_argument("--manifest", required=True, help="Manifest JSON file to verify")
    p_verify.add_argument("--asset-dir", default=None, help="Optional directory to re-hash local assets")
    p_verify.add_argument("--hmac-key", default=None, help="Optional HMAC-SHA256 verification secret")

    p_sim = sub.add_parser("simulate-ab", help="Simulate WMOSAB01 A/B commit and mid-write power-cut recovery")
    p_sim.add_argument("--payload-a", required=True, help="Slot A generation-1 UTF-8 payload")
    p_sim.add_argument("--payload-b", required=True, help="Slot B generation-2 UTF-8 payload")
    p_sim.add_argument(
        "--tear-bytes",
        type=int,
        default=16,
        help="Truncate Slot B to this many bytes to simulate power loss (0 = no tear)",
    )

    p_tel = sub.add_parser("aggregate-telemetry", help="Aggregate kiosk fleet telemetry JSON records")
    p_tel.add_argument("--input", required=True, help="Input JSON list (or object with 'nodes') of kiosk records")
    p_tel.add_argument("--output", default=None, help="Optional JSON output path (defaults to stdout)")

    return parser


def main(argv: Optional[List[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    if args.command == "pack-playlist":
        raw_doc = json.loads(pathlib.Path(args.input).read_text(encoding="utf-8-sig"))
        raw_items = raw_doc["items"] if isinstance(raw_doc, dict) else raw_doc
        asset_dir = pathlib.Path(args.asset_dir) if args.asset_dir else None
        bundle = pack_playlist(
            raw_items=raw_items,
            fleet_id=args.fleet_id,
            generation=args.generation,
            asset_dir=asset_dir,
            hmac_key=args.hmac_key,
        )
        out_path = pathlib.Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(bundle, indent=2, sort_keys=True) + "\n", encoding="utf-8")
        if args.slot_out:
            slot_bytes = encode_ab_slot(args.generation, canonical_json_bytes(bundle))
            slot_path = pathlib.Path(args.slot_out)
            slot_path.parent.mkdir(parents=True, exist_ok=True)
            slot_path.write_bytes(slot_bytes)
        print(
            f"packed fleet={bundle['fleet_id']} gen={bundle['generation']} "
            f"items={len(bundle['items'])} sha256={bundle['manifest_sha256']}",
            flush=True,
        )
        return 0

    if args.command == "verify-playlist":
        bundle = json.loads(pathlib.Path(args.manifest).read_text(encoding="utf-8-sig"))
        asset_dir = pathlib.Path(args.asset_dir) if args.asset_dir else None
        ok, errors = verify_playlist(bundle, asset_dir=asset_dir, hmac_key=args.hmac_key)
        if not ok:
            for err in errors:
                print(f"ERROR: {err}", file=sys.stderr, flush=True)
            return 1
        print(
            f"verified ok fleet={bundle.get('fleet_id')} gen={bundle.get('generation')} "
            f"sha256={bundle.get('manifest_sha256')}",
            flush=True,
        )
        return 0

    if args.command == "simulate-ab":
        slot_a = encode_ab_slot(1, args.payload_a.encode("utf-8"))
        slot_b = encode_ab_slot(2, args.payload_b.encode("utf-8"))
        if args.tear_bytes > 0:
            slot_b = slot_b[: args.tear_bytes]
        rec = recover_from_slots(slot_a, slot_b)
        if rec is None:
            print("ERROR: no valid slot recovered", file=sys.stderr, flush=True)
            return 1
        result = {
            "recovered_generation": rec["generation"],
            "crc32_hex": f"0x{rec['crc32']:08x}",
            "payload": rec["payload"].decode("utf-8", errors="replace"),
            "slot_b_torn": args.tear_bytes > 0,
        }
        print(json.dumps(result, indent=2, sort_keys=True), flush=True)
        return 0

    if args.command == "aggregate-telemetry":
        doc = json.loads(pathlib.Path(args.input).read_text(encoding="utf-8-sig"))
        nodes = doc["nodes"] if isinstance(doc, dict) else doc
        summary = aggregate_fleet_telemetry(nodes)
        rendered = json.dumps(summary, indent=2, sort_keys=True) + "\n"
        if args.output:
            out_path = pathlib.Path(args.output)
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(rendered, encoding="utf-8")
        else:
            print(rendered, end="", flush=True)
        return 0

    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
