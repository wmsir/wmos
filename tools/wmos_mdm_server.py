#!/usr/bin/env python3
"""
WMOS v45.0.0 Enterprise MDM & Canary OTA Fleet Server (pure Python 3 stdlib).

Provides:
  - RFC 8032 Ed25519 policy signing matching `kernel/src/iot/mdm.rs`
    (`MDM_ROOT_SEED` and `"WMOS-MDM-POLICY1:"` canonical byte format).
  - Deterministic Canary OTA cohort bucketing (`SHA-256("WMOS-CANARY:" || device_id)[0] % 100`).
  - HTTP JSON endpoints:
      POST /v1/mdm/enroll   - Register device hw_id + org_id, return token & canary bucket (0..99)
      GET  /v1/mdm/policy   - Fetch Ed25519-signed MDM policy JSON
      POST /v1/mdm/revoke   - Revoke a license hw_id and bump policy_version
      POST /v1/mdm/command  - Queue remote lock / sync / canary_rollout action
      GET  /v1/mdm/devices  - Inspect enrolled devices & pending commands
      GET  /v1/mdm/health   - Server health & Ed25519 trust-anchor metadata
  - Self-contained end-to-end `--self-test` mode on localhost port 0.

Usage:
  python3 tools/wmos_mdm_server.py --serve --host 0.0.0.0 --port 18095
  python3 tools/wmos_mdm_server.py --self-test
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import secrets
import sys
import threading
import urllib.parse
from typing import Any, Dict, List, Optional, Tuple


# ---------------------------------------------------------------------------
# Pure-Python RFC 8032 Ed25519 (zero external dependencies)
# ---------------------------------------------------------------------------

_ED_P = (1 << 255) - 19
_ED_L = (1 << 252) + 27742317777372353535851937790883648493
_ED_D = (-121665 * pow(121666, _ED_P - 2, _ED_P)) % _ED_P
_ED_I = pow(2, (_ED_P - 1) // 4, _ED_P)


def _ed_recover_x(y: int, sign: int) -> Optional[int]:
    if y >= _ED_P:
        return None
    y2 = (y * y) % _ED_P
    u = (y2 - 1) % _ED_P
    v = (_ED_D * y2 + 1) % _ED_P
    x2 = (u * pow(v, _ED_P - 2, _ED_P)) % _ED_P
    if x2 == 0:
        return None if sign else 0
    x = pow(x2, (_ED_P + 3) // 8, _ED_P)
    if (x * x - x2) % _ED_P != 0:
        x = (x * _ED_I) % _ED_P
    if (x * x - x2) % _ED_P != 0:
        return None
    if (x & 1) != sign:
        x = _ED_P - x
    return x


_ED_BY = (4 * pow(5, _ED_P - 2, _ED_P)) % _ED_P
_ED_BX = _ed_recover_x(_ED_BY, 0)
assert _ED_BX is not None
_ED_BASE = (_ED_BX, _ED_BY, 1, (_ED_BX * _ED_BY) % _ED_P)
_ED_IDENT = (0, 1, 1, 0)


def _ed_add(
    p1: Tuple[int, int, int, int], p2: Tuple[int, int, int, int]
) -> Tuple[int, int, int, int]:
    x1, y1, z1, t1 = p1
    x2, y2, z2, t2 = p2
    a = ((y1 - x1) * (y2 - x2)) % _ED_P
    b = ((y1 + x1) * (y2 + x2)) % _ED_P
    c = (2 * _ED_D * t1 * t2) % _ED_P
    d = (2 * z1 * z2) % _ED_P
    e = (b - a) % _ED_P
    f = (d - c) % _ED_P
    g = (d + c) % _ED_P
    h = (b + a) % _ED_P
    return ((e * f) % _ED_P, (g * h) % _ED_P, (f * g) % _ED_P, (e * h) % _ED_P)


def _ed_scalarmult(
    pt: Tuple[int, int, int, int], scalar: int
) -> Tuple[int, int, int, int]:
    acc = _ED_IDENT
    addend = pt
    s = scalar
    while s > 0:
        if s & 1:
            acc = _ed_add(acc, addend)
        addend = _ed_add(addend, addend)
        s >>= 1
    return acc


def _ed_encode_point(pt: Tuple[int, int, int, int]) -> bytes:
    x, y, z, _ = pt
    z_inv = pow(z, _ED_P - 2, _ED_P)
    ax = (x * z_inv) % _ED_P
    ay = (y * z_inv) % _ED_P
    enc = ay | ((ax & 1) << 255)
    return enc.to_bytes(32, "little")


def _ed_decode_point(raw: bytes) -> Optional[Tuple[int, int, int, int]]:
    if len(raw) != 32:
        return None
    val = int.from_bytes(raw, "little")
    y = val & ((1 << 255) - 1)
    sign = (val >> 255) & 1
    x = _ed_recover_x(y, sign)
    if x is None:
        return None
    return (x, y, 1, (x * y) % _ED_P)


def _ed_clamp(raw32: bytes) -> int:
    b = bytearray(raw32)
    b[0] &= 248
    b[31] &= 127
    b[31] |= 64
    return int.from_bytes(b, "little")


def ed25519_public_key(seed: bytes) -> bytes:
    if len(seed) != 32:
        raise ValueError("Ed25519 seed must be 32 bytes")
    digest = hashlib.sha512(seed).digest()
    s = _ed_clamp(digest[:32])
    return _ed_encode_point(_ed_scalarmult(_ED_BASE, s))


def ed25519_sign(seed: bytes, msg: bytes) -> bytes:
    if len(seed) != 32:
        raise ValueError("Ed25519 seed must be 32 bytes")
    digest = hashlib.sha512(seed).digest()
    s = _ed_clamp(digest[:32])
    prefix = digest[32:]
    pk = _ed_encode_point(_ed_scalarmult(_ED_BASE, s))
    r = int.from_bytes(hashlib.sha512(prefix + msg).digest(), "little") % _ED_L
    r_enc = _ed_encode_point(_ed_scalarmult(_ED_BASE, r))
    k = int.from_bytes(hashlib.sha512(r_enc + pk + msg).digest(), "little") % _ED_L
    s_val = (r + k * s) % _ED_L
    return r_enc + s_val.to_bytes(32, "little")


def ed25519_verify(pubkey: bytes, msg: bytes, sig: bytes) -> bool:
    if len(pubkey) != 32 or len(sig) != 64:
        return False
    r_enc = sig[:32]
    s_val = int.from_bytes(sig[32:], "little")
    if s_val >= _ED_L:
        return False
    a_pt = _ed_decode_point(pubkey)
    r_pt = _ed_decode_point(r_enc)
    if a_pt is None or r_pt is None:
        return False
    k = int.from_bytes(hashlib.sha512(r_enc + pubkey + msg).digest(), "little") % _ED_L
    lhs = _ed_scalarmult(_ED_BASE, s_val)
    rhs = _ed_add(r_pt, _ed_scalarmult(a_pt, k))
    lx, ly, lz, _ = lhs
    rx, ry, rz, _ = rhs
    return ((lx * rz - rx * lz) % _ED_P == 0) and ((ly * rz - ry * lz) % _ED_P == 0)


# ---------------------------------------------------------------------------
# Shared WMOS MDM Trust Anchor, Canonical Policy Format & Canary Bucketing
# ---------------------------------------------------------------------------

# Matches `MDM_ROOT_SEED` in `kernel/src/iot/mdm.rs`.
MDM_ROOT_SEED = bytes.fromhex(
    "574d4f534d444d31"
    "90a1b2c3d4e5f607"
    "18293a4b5c6d7e8f"
    "45566778899aabbc"
)
MDM_ROOT_PUBLIC_KEY = ed25519_public_key(MDM_ROOT_SEED)

POLICY_DOMAIN_PREFIX = "WMOS-MDM-POLICY1:"
VALID_CHANNELS = ("stable", "beta", "canary")
VALID_ACTIONS = ("lock", "sync", "canary_rollout")


def _utc_now_iso() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def device_canary_bucket(device_id: str) -> int:
    """Deterministic Canary cohort bucket (0..99) matching `kernel/src/iot/mdm.rs`."""
    digest = hashlib.sha256(b"WMOS-CANARY:" + device_id.encode("utf-8")).digest()
    return digest[0] % 100


def is_eligible_for_canary(device_id: str, rollout_pct: int) -> bool:
    """Returns True when `device_id` falls in the active Canary rollout cohort."""
    if rollout_pct <= 0:
        return False
    if rollout_pct >= 100:
        return True
    return device_canary_bucket(device_id) < rollout_pct


def policy_canonical_bytes(policy: Dict[str, Any]) -> bytes:
    """
    Serializes an MDM policy dictionary into the exact `"WMOS-MDM-POLICY1:"`
    canonical byte stream verified by `kernel/src/iot/mdm.rs`.
    """
    channel = str(policy["channel"]).strip().lower()
    if channel not in VALID_CHANNELS:
        raise ValueError(f"Unsupported channel: {channel}")
    canary_pct = int(policy["canary_pct"])
    if not (0 <= canary_pct <= 100):
        raise ValueError("canary_pct must be between 0 and 100")

    revoked = sorted(str(item) for item in policy.get("revoked_licenses", []))
    parts = [
        f"{POLICY_DOMAIN_PREFIX}"
        f"v={int(policy['policy_version'])}"
        f"|ch={channel}"
        f"|canary={canary_pct}"
        f"|fde={1 if policy['require_fde'] else 0}"
        f"|nousb={1 if policy['disallow_usb_storage'] else 0}"
        f"|locksec={int(policy['screen_lock_timeout_sec'])}"
        f"|rlock={1 if policy['remote_lock'] else 0}"
        f"|rwipe={1 if policy['remote_wipe'] else 0}"
        f"|revoked={len(revoked)}"
    ]
    for item in revoked:
        item_len = len(item.encode("utf-8"))
        parts.append(f"|{item_len}:{item}")
    return "".join(parts).encode("utf-8")


def sign_policy(policy: Dict[str, Any], seed: bytes = MDM_ROOT_SEED) -> bytes:
    return ed25519_sign(seed, policy_canonical_bytes(policy))


def verify_policy(
    policy: Dict[str, Any], sig: bytes, pubkey: bytes = MDM_ROOT_PUBLIC_KEY
) -> bool:
    try:
        canonical = policy_canonical_bytes(policy)
    except (KeyError, TypeError, ValueError):
        return False
    return ed25519_verify(pubkey, canonical, sig)


# ---------------------------------------------------------------------------
# Thread-Safe Fleet State Store
# ---------------------------------------------------------------------------

class MdmFleetStore:
    def __init__(self, seed: bytes = MDM_ROOT_SEED) -> None:
        self._lock = threading.Lock()
        self._seed = seed
        self._pubkey = ed25519_public_key(seed)
        self._command_seq = 0
        self._devices: Dict[str, Dict[str, Any]] = {}
        self._policy: Dict[str, Any] = {
            "policy_version": 1,
            "channel": "stable",
            "canary_pct": 0,
            "require_fde": True,
            "disallow_usb_storage": False,
            "screen_lock_timeout_sec": 300,
            "remote_lock": False,
            "remote_wipe": False,
            "revoked_licenses": [],
        }

    @property
    def public_key_hex(self) -> str:
        return self._pubkey.hex()

    def _is_revoked_unlocked(self, hw_id: str) -> bool:
        needle = hw_id.strip().lower()
        return any(item.strip().lower() == needle for item in self._policy["revoked_licenses"])

    def _signed_policy_envelope_unlocked(self, hw_id: Optional[str] = None) -> Dict[str, Any]:
        policy_copy = dict(self._policy)
        policy_copy["revoked_licenses"] = sorted(self._policy["revoked_licenses"])
        canonical = policy_canonical_bytes(policy_copy)
        sig = ed25519_sign(self._seed, canonical)
        envelope: Dict[str, Any] = {
            "ok": True,
            "policy": policy_copy,
            "canonical_payload": canonical.decode("utf-8"),
            "signature_alg": "ed25519",
            "signature_hex": sig.hex(),
            "public_key_hex": self._pubkey.hex(),
        }
        if hw_id:
            clean_id = hw_id.strip()
            bucket = device_canary_bucket(clean_id)
            dev = self._devices.get(clean_id)
            envelope["device_context"] = {
                "hw_id": clean_id,
                "enrolled": dev is not None,
                "canary_bucket": bucket,
                "canary_eligible": is_eligible_for_canary(clean_id, int(policy_copy["canary_pct"])),
                "license_revoked": self._is_revoked_unlocked(clean_id),
                "remote_locked": bool(dev["remote_locked"]) if dev else bool(policy_copy["remote_lock"]),
                "pending_commands": list(dev["pending_commands"]) if dev else [],
            }
        return envelope

    def enroll_device(self, hw_id: str, org_id: str) -> Dict[str, Any]:
        clean_hw = hw_id.strip()
        clean_org = org_id.strip()
        if not clean_hw or not clean_org:
            raise ValueError("Both hw_id and org_id must be non-empty")

        now = _utc_now_iso()
        bucket = device_canary_bucket(clean_hw)
        with self._lock:
            existing = self._devices.get(clean_hw)
            token = existing["enrollment_token"] if existing else f"wmos-mdm-{secrets.token_hex(16)}"
            pending = existing["pending_commands"] if existing else []
            locked = existing["remote_locked"] if existing else bool(self._policy["remote_lock"])
            revoked = self._is_revoked_unlocked(clean_hw)
            rec = {
                "hw_id": clean_hw,
                "org_id": clean_org,
                "enrollment_token": token,
                "canary_bucket": bucket,
                "enrolled_at": existing["enrolled_at"] if existing else now,
                "last_seen": now,
                "remote_locked": locked,
                "license_revoked": revoked,
                "pending_commands": pending,
            }
            self._devices[clean_hw] = rec
            canary_pct = int(self._policy["canary_pct"])
            return {
                "ok": True,
                "enrolled": True,
                "hw_id": clean_hw,
                "device_id": clean_hw,
                "org_id": clean_org,
                "enrollment_token": token,
                "canary_bucket": bucket,
                "canary_eligible": is_eligible_for_canary(clean_hw, canary_pct),
                "policy_version": int(self._policy["policy_version"]),
                "channel": str(self._policy["channel"]),
                "root_public_key_hex": self._pubkey.hex(),
            }

    def get_signed_policy(self, hw_id: Optional[str] = None) -> Dict[str, Any]:
        with self._lock:
            return self._signed_policy_envelope_unlocked(hw_id=hw_id)

    def revoke_license(self, hw_id: str) -> Dict[str, Any]:
        clean_hw = hw_id.strip()
        if not clean_hw:
            raise ValueError("hw_id must be non-empty")
        with self._lock:
            if not self._is_revoked_unlocked(clean_hw):
                self._policy["revoked_licenses"].append(clean_hw)
                self._policy["revoked_licenses"].sort()
            self._policy["policy_version"] = int(self._policy["policy_version"]) + 1
            for dev_id, dev in self._devices.items():
                if dev_id.lower() == clean_hw.lower():
                    dev["license_revoked"] = True
            env = self._signed_policy_envelope_unlocked()
            return {
                "ok": True,
                "revoked_hw_id": clean_hw,
                "policy_version": env["policy"]["policy_version"],
                "revoked_licenses": env["policy"]["revoked_licenses"],
                "signature_hex": env["signature_hex"],
            }

    def queue_command(self, payload: Dict[str, Any]) -> Tuple[int, Dict[str, Any]]:
        action = str(payload.get("action", "")).strip().lower()
        if action not in VALID_ACTIONS:
            return 400, {
                "ok": False,
                "error": f"Unsupported action '{action}' (expected one of {', '.join(VALID_ACTIONS)})",
            }

        raw_hw = payload.get("hw_id") or payload.get("device_id") or ""
        hw_id = str(raw_hw).strip()

        with self._lock:
            self._command_seq += 1
            cmd_id = f"cmd-{self._command_seq:06d}"
            now = _utc_now_iso()

            if action in ("lock", "sync"):
                if not hw_id:
                    return 400, {"ok": False, "error": f"action '{action}' requires hw_id"}
                dev = self._devices.get(hw_id)
                if dev is None:
                    return 404, {"ok": False, "error": f"Device '{hw_id}' is not enrolled"}

                cmd: Dict[str, Any] = {
                    "id": cmd_id,
                    "action": action,
                    "hw_id": hw_id,
                    "queued_at": now,
                    "status": "queued",
                }
                dev["pending_commands"].append(cmd)
                dev["last_seen"] = now
                if action == "lock":
                    dev["remote_locked"] = True
                return 200, {
                    "ok": True,
                    "command": cmd,
                    "policy_version": int(self._policy["policy_version"]),
                    "device": {
                        "hw_id": dev["hw_id"],
                        "org_id": dev["org_id"],
                        "remote_locked": dev["remote_locked"],
                        "license_revoked": dev["license_revoked"],
                        "pending_commands": list(dev["pending_commands"]),
                    },
                }

            # action == "canary_rollout"
            raw_pct = payload.get("canary_pct", payload.get("rollout_pct"))
            if raw_pct is None:
                return 400, {"ok": False, "error": "canary_rollout requires canary_pct (0..100)"}
            try:
                canary_pct = int(raw_pct)
            except (TypeError, ValueError):
                return 400, {"ok": False, "error": "canary_pct must be an integer 0..100"}
            if not (0 <= canary_pct <= 100):
                return 400, {"ok": False, "error": "canary_pct must be between 0 and 100"}

            raw_channel = payload.get("channel")
            if raw_channel is not None:
                channel = str(raw_channel).strip().lower()
                if channel not in VALID_CHANNELS:
                    return 400, {"ok": False, "error": f"Invalid channel '{channel}'"}
            else:
                channel = "canary" if canary_pct > 0 else "stable"

            self._policy["canary_pct"] = canary_pct
            self._policy["channel"] = channel
            self._policy["policy_version"] = int(self._policy["policy_version"]) + 1

            cmd = {
                "id": cmd_id,
                "action": "canary_rollout",
                "canary_pct": canary_pct,
                "channel": channel,
                "queued_at": now,
                "status": "queued",
            }
            if hw_id:
                dev = self._devices.get(hw_id)
                if dev is None:
                    return 404, {"ok": False, "error": f"Device '{hw_id}' is not enrolled"}
                cmd["hw_id"] = hw_id
                dev["pending_commands"].append(cmd)

            eligible = [
                did
                for did in sorted(self._devices.keys())
                if is_eligible_for_canary(did, canary_pct)
            ]
            env = self._signed_policy_envelope_unlocked()
            return 200, {
                "ok": True,
                "command": cmd,
                "policy_version": env["policy"]["policy_version"],
                "channel": channel,
                "canary_pct": canary_pct,
                "eligible_devices": eligible,
                "signature_hex": env["signature_hex"],
            }

    def list_devices(self) -> Dict[str, Any]:
        with self._lock:
            canary_pct = int(self._policy["canary_pct"])
            items: List[Dict[str, Any]] = []
            for hw_id in sorted(self._devices.keys()):
                dev = self._devices[hw_id]
                items.append(
                    {
                        "hw_id": dev["hw_id"],
                        "org_id": dev["org_id"],
                        "canary_bucket": dev["canary_bucket"],
                        "canary_eligible": is_eligible_for_canary(hw_id, canary_pct),
                        "remote_locked": dev["remote_locked"],
                        "license_revoked": self._is_revoked_unlocked(hw_id),
                        "pending_commands": list(dev["pending_commands"]),
                        "enrolled_at": dev["enrolled_at"],
                        "last_seen": dev["last_seen"],
                    }
                )
            return {
                "ok": True,
                "count": len(items),
                "policy_version": int(self._policy["policy_version"]),
                "channel": str(self._policy["channel"]),
                "canary_pct": canary_pct,
                "devices": items,
            }

    def health(self) -> Dict[str, Any]:
        with self._lock:
            return {
                "ok": True,
                "status": "healthy",
                "service": "wmos-mdm-fleet-server",
                "policy_version": int(self._policy["policy_version"]),
                "channel": str(self._policy["channel"]),
                "canary_pct": int(self._policy["canary_pct"]),
                "enrolled_devices": len(self._devices),
                "revoked_licenses": len(self._policy["revoked_licenses"]),
                "public_key_hex": self._pubkey.hex(),
            }


# ---------------------------------------------------------------------------
# HTTP Server Handler Factory
# ---------------------------------------------------------------------------

def make_handler(store: MdmFleetStore, quiet: bool = False):
    class MdmHandler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def _send_json(self, status: int, body: Dict[str, Any]) -> None:
            raw = (json.dumps(body, sort_keys=True) + "\n").encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(raw)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(raw)

        def _read_json_body(self) -> Optional[Dict[str, Any]]:
            raw_len = self.headers.get("Content-Length", "0")
            try:
                clen = int(raw_len)
            except ValueError:
                return None
            if clen < 0 or clen > 256 * 1024:
                return None
            raw = self.rfile.read(clen) if clen > 0 else b"{}"
            try:
                parsed = json.loads(raw.decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError):
                return None
            return parsed if isinstance(parsed, dict) else None

        def do_GET(self) -> None:
            parsed = urllib.parse.urlsplit(self.path)
            route = parsed.path.rstrip("/") or "/"
            qs = urllib.parse.parse_qs(parsed.query)

            if route == "/v1/mdm/health":
                self._send_json(200, store.health())
                return

            if route == "/v1/mdm/policy":
                hw_id = (qs.get("hw_id") or qs.get("device_id") or [None])[0]
                self._send_json(200, store.get_signed_policy(hw_id=hw_id))
                return

            if route == "/v1/mdm/devices":
                self._send_json(200, store.list_devices())
                return

            self._send_json(404, {"ok": False, "error": f"Unknown route: {route}"})

        def do_POST(self) -> None:
            parsed = urllib.parse.urlsplit(self.path)
            route = parsed.path.rstrip("/") or "/"
            body = self._read_json_body()
            if body is None:
                self._send_json(400, {"ok": False, "error": "Invalid JSON request body"})
                return

            if route == "/v1/mdm/enroll":
                hw_id = str(body.get("hw_id") or body.get("device_id") or "").strip()
                org_id = str(body.get("org_id") or "").strip()
                if not hw_id or not org_id:
                    self._send_json(
                        400, {"ok": False, "error": "Missing required fields: hw_id and org_id"}
                    )
                    return
                self._send_json(200, store.enroll_device(hw_id=hw_id, org_id=org_id))
                return

            if route == "/v1/mdm/revoke":
                hw_id = str(
                    body.get("hw_id") or body.get("license_id") or body.get("device_id") or ""
                ).strip()
                if not hw_id:
                    self._send_json(400, {"ok": False, "error": "Missing required field: hw_id"})
                    return
                self._send_json(200, store.revoke_license(hw_id=hw_id))
                return

            if route == "/v1/mdm/command":
                code, resp = store.queue_command(body)
                self._send_json(code, resp)
                return

            self._send_json(404, {"ok": False, "error": f"Unknown route: {route}"})

        def log_message(self, fmt: str, *args: Any) -> None:
            if not quiet:
                print(f"[wmos-mdm] {self.address_string()} - {fmt % args}", flush=True)

    return MdmHandler


def create_server(
    host: str, port: int, store: Optional[MdmFleetStore] = None, quiet: bool = False
) -> ThreadingHTTPServer:
    fleet_store = store if store is not None else MdmFleetStore()
    srv = ThreadingHTTPServer((host, port), make_handler(fleet_store, quiet=quiet))
    srv.daemon_threads = True
    return srv


# ---------------------------------------------------------------------------
# End-to-End Self-Test Suite
# ---------------------------------------------------------------------------

def _http_json(
    host: str, port: int, method: str, path: str, body: Optional[Dict[str, Any]] = None
) -> Tuple[int, Dict[str, Any]]:
    conn = http.client.HTTPConnection(host, port, timeout=5.0)
    try:
        headers = {}
        payload: Optional[bytes] = None
        if body is not None:
            payload = json.dumps(body).encode("utf-8")
            headers["Content-Type"] = "application/json"
            headers["Content-Length"] = str(len(payload))
        conn.request(method, path, body=payload, headers=headers)
        resp = conn.getresponse()
        raw = resp.read().decode("utf-8")
        return resp.status, json.loads(raw)
    finally:
        conn.close()


def run_self_test() -> bool:
    # 1. Verify RFC 8032 Ed25519 Test Vector 1 (empty message)
    sk1 = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pk1 = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    sig1_exp = bytes.fromhex(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    )
    assert ed25519_public_key(sk1) == pk1, "RFC 8032 TV1 public key mismatch"
    assert ed25519_sign(sk1, b"") == sig1_exp, "RFC 8032 TV1 signature mismatch"
    assert ed25519_verify(pk1, b"", sig1_exp), "RFC 8032 TV1 verify failed"

    # 2. Boot live HTTP server on localhost port 0
    store = MdmFleetStore()
    srv = create_server("127.0.0.1", 0, store=store, quiet=True)
    port = int(srv.server_address[1])
    thread = threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.05}, daemon=True)
    thread.start()

    try:
        # 2a. Health check
        st, health = _http_json("127.0.0.1", port, "GET", "/v1/mdm/health")
        assert st == 200 and health["ok"] is True and health["status"] == "healthy"
        assert health["public_key_hex"] == MDM_ROOT_PUBLIC_KEY.hex()

        # 2b. Enroll test device and check deterministic canary bucket
        hw_id = "WMOS-HW-SELFTEST-01"
        org_id = "wmos-enterprise"
        st, enrolled = _http_json(
            "127.0.0.1", port, "POST", "/v1/mdm/enroll", {"hw_id": hw_id, "org_id": org_id}
        )
        assert st == 200 and enrolled["ok"] is True and enrolled["enrolled"] is True
        expected_bucket = device_canary_bucket(hw_id)
        assert 0 <= expected_bucket < 100
        assert enrolled["canary_bucket"] == expected_bucket
        assert str(enrolled["enrollment_token"]).startswith("wmos-mdm-")

        # 2c. Fetch and cryptographically verify Ed25519-signed policy
        st, pol_env = _http_json("127.0.0.1", port, "GET", f"/v1/mdm/policy?hw_id={hw_id}")
        assert st == 200 and pol_env["ok"] is True
        canonical = policy_canonical_bytes(pol_env["policy"])
        assert canonical.startswith(b"WMOS-MDM-POLICY1:")
        assert pol_env["canonical_payload"] == canonical.decode("utf-8")
        sig_bytes = bytes.fromhex(pol_env["signature_hex"])
        pub_bytes = bytes.fromhex(pol_env["public_key_hex"])
        assert pub_bytes == MDM_ROOT_PUBLIC_KEY
        assert ed25519_verify(pub_bytes, canonical, sig_bytes), "Valid policy signature rejected"

        # 1-bit tampered signature must fail verification
        bad_sig = bytearray(sig_bytes)
        bad_sig[0] ^= 0x01
        assert not ed25519_verify(pub_bytes, canonical, bytes(bad_sig)), "Tampered signature accepted"

        v1 = int(pol_env["policy"]["policy_version"])

        # 2d. Revoke test license and confirm policy_version bump + signed revocation list
        st, rev = _http_json("127.0.0.1", port, "POST", "/v1/mdm/revoke", {"hw_id": hw_id})
        assert st == 200 and rev["ok"] is True
        assert rev["policy_version"] == v1 + 1
        assert hw_id in rev["revoked_licenses"]

        st, pol_env2 = _http_json("127.0.0.1", port, "GET", f"/v1/mdm/policy?hw_id={hw_id}")
        assert st == 200 and pol_env2["policy"]["policy_version"] == v1 + 1
        assert hw_id in pol_env2["policy"]["revoked_licenses"]
        assert pol_env2["device_context"]["license_revoked"] is True
        assert verify_policy(pol_env2["policy"], bytes.fromhex(pol_env2["signature_hex"]))

        # 2e. Trigger Canary OTA rollout command and verify cohort eligibility & signature
        st, rollout = _http_json(
            "127.0.0.1",
            port,
            "POST",
            "/v1/mdm/command",
            {"action": "canary_rollout", "canary_pct": 25, "channel": "canary"},
        )
        assert st == 200 and rollout["ok"] is True
        assert rollout["policy_version"] == v1 + 2
        assert rollout["canary_pct"] == 25 and rollout["channel"] == "canary"

        # 2f. Queue remote lock + sync commands and verify device state transition
        st, lock_resp = _http_json(
            "127.0.0.1", port, "POST", "/v1/mdm/command", {"action": "lock", "hw_id": hw_id}
        )
        assert st == 200 and lock_resp["ok"] is True
        assert lock_resp["device"]["remote_locked"] is True

        st, sync_resp = _http_json(
            "127.0.0.1", port, "POST", "/v1/mdm/command", {"action": "sync", "hw_id": hw_id}
        )
        assert st == 200 and sync_resp["ok"] is True

        # 2g. Inspect /v1/mdm/devices end-to-end
        st, devs = _http_json("127.0.0.1", port, "GET", "/v1/mdm/devices")
        assert st == 200 and devs["ok"] is True and devs["count"] == 1
        dev0 = devs["devices"][0]
        assert dev0["hw_id"] == hw_id
        assert dev0["org_id"] == org_id
        assert dev0["canary_bucket"] == expected_bucket
        assert dev0["canary_eligible"] == is_eligible_for_canary(hw_id, 25)
        assert dev0["remote_locked"] is True
        assert dev0["license_revoked"] is True
        queued_actions = [c["action"] for c in dev0["pending_commands"]]
        assert queued_actions == ["lock", "sync"]

        # 2h. Re-verify final signed policy after all transitions
        st, pol_final = _http_json("127.0.0.1", port, "GET", "/v1/mdm/policy")
        assert st == 200 and pol_final["policy"]["policy_version"] == v1 + 2
        assert pol_final["policy"]["canary_pct"] == 25
        assert pol_final["policy"]["channel"] == "canary"
        assert verify_policy(pol_final["policy"], bytes.fromhex(pol_final["signature_hex"]))
    finally:
        srv.shutdown()
        srv.server_close()
        thread.join(timeout=5.0)

    print(
        f"[wmos_mdm_server] self-test PASS "
        f"(port={port}, bucket={expected_bucket}, policy_v={v1 + 2}, "
        f"pub={MDM_ROOT_PUBLIC_KEY.hex()[:16]}...)"
    )
    return True


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="WMOS v45.0.0 Enterprise MDM & Canary OTA Fleet Server (stdlib-only)"
    )
    parser.add_argument(
        "--serve",
        action="store_true",
        help="Start the HTTP Enterprise MDM & Canary OTA Fleet Server",
    )
    parser.add_argument("--host", default="0.0.0.0", help="Bind host address (default: 0.0.0.0)")
    parser.add_argument("--port", type=int, default=18095, help="Bind TCP port (default: 18095)")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run end-to-end HTTP + Ed25519 policy + Canary rollout self-test on localhost port 0",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.serve:
        store = MdmFleetStore()
        srv = create_server(args.host, args.port, store=store, quiet=False)
        print(
            f"[wmos-mdm] Enterprise MDM & Canary Fleet Server listening on "
            f"http://{args.host}:{args.port} (pub={store.public_key_hex[:16]}...)",
            flush=True,
        )
        try:
            srv.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            srv.server_close()
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
