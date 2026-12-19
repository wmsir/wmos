#!/usr/bin/env python3
"""
WMOS v44.0.0 Commercial App Store Server & Two-Tier Ed25519 PKI Client (stdlib-only).

Implements:
  - Pure-Python RFC 8032 Ed25519 digital signatures (byte-compatible with kernel `crypto/ed25519.rs`).
  - Two-tier PKI (`WMOS-DEV-CERT1`) Root CA -> Developer Certificate issuance, verification, and revocation.
  - Binary `WMOS-WAPP1` `.wapp` package builder, parser, SHA-256 & Ed25519 chain verifier.
  - HTTP App Store server (`--serve --port 18090 --catalog <dir>`):
      GET /v1/catalog.json      Root CA-signed catalog of `.wapp` packages & developer certificates
      GET /v1/apps/<id>.wapp    Signed binary `.wapp` application package
      GET /v1/revocations.json  Root CA-signed developer revocation list
      GET /v1/health            Service health & catalog telemetry
  - End-to-end self-test (`--self-test`) on an ephemeral localhost port (`0`).

Usage:
    python3 tools/wmos_appstore.py --serve --port 18090 --catalog ./wmos-appstore-catalog
    python3 tools/wmos_appstore.py --self-test
"""

from __future__ import annotations

import argparse
import datetime
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import pathlib
import re
import secrets
import struct
import sys
import tempfile
import threading
from typing import Any, Dict, List, Optional, Set, Tuple
import urllib.error
import urllib.parse
import urllib.request


# ---------------------------------------------------------------------------
# Constants (byte-for-byte compatible with kernel/src/pkg/wapp.rs)
# ---------------------------------------------------------------------------

WAPP_MAGIC = b"WMOSWAPP"
WAPP_HDR_LEN = 80
WAPP_DIGEST_DOMAIN = b"WMOS-WAPP1:"
DEV_CERT_DOMAIN = b"WMOS-DEV-CERT1:"
CATALOG_SIGN_DOMAIN = b"WMOS-CATALOG1:"
REVOCATIONS_SIGN_DOMAIN = b"WMOS-REVOCATIONS1:"

# Default WMOS Store Root CA Ed25519 seed (matches kernel/src/pkg/wapp.rs WMOS_STORE_ROOT_CA_SEED).
WMOS_STORE_ROOT_CA_SEED = bytes([
    0x57, 0x4D, 0x4F, 0x53, 0x52, 0x4F, 0x4F, 0x54,
    0x43, 0x41, 0x56, 0x31, 0x20, 0x26, 0xA7, 0xB8,
    0xC9, 0xDA, 0xEB, 0xFC, 0x0D, 0x1E, 0x2F, 0x3A,
    0x4B, 0x5C, 0x6D, 0x7E, 0x8F, 0x90, 0xA1, 0xB2,
])

SAFE_APP_ID = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")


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
# Two-Tier Developer PKI & WMOS-WAPP1 Binary Format
# ---------------------------------------------------------------------------

def canonical_json_bytes(obj: Any) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def dev_cert_signing_message(
    dev_id: str, dev_pub: bytes, issued_year: int, expires_year: int
) -> bytes:
    if len(dev_pub) != 32:
        raise ValueError("dev_pub must be 32 bytes")
    return (
        DEV_CERT_DOMAIN
        + dev_id.encode("utf-8")
        + dev_pub
        + struct.pack("<HH", issued_year, expires_year)
    )


def issue_dev_cert(
    root_seed: bytes,
    dev_id: str,
    dev_pub: bytes,
    issued_year: int,
    expires_year: int,
) -> Dict[str, Any]:
    clean_id = dev_id.strip()
    if not clean_id:
        raise ValueError("dev_id must be non-empty")
    if issued_year <= 0 or expires_year < issued_year:
        raise ValueError("invalid certificate validity years")
    msg = dev_cert_signing_message(clean_id, dev_pub, issued_year, expires_year)
    root_sig = ed25519_sign(root_seed, msg)
    return {
        "dev_id": clean_id,
        "dev_pub_hex": dev_pub.hex(),
        "issued_year": issued_year,
        "expires_year": expires_year,
        "root_sig_hex": root_sig.hex(),
    }


def verify_dev_cert(root_pub: bytes, cert: Dict[str, Any]) -> bool:
    try:
        dev_id = str(cert["dev_id"])
        if not dev_id or dev_id != dev_id.strip():
            return False
        dev_pub = bytes.fromhex(str(cert["dev_pub_hex"]))
        issued_year = int(cert["issued_year"])
        expires_year = int(cert["expires_year"])
        root_sig = bytes.fromhex(str(cert["root_sig_hex"]))
    except (KeyError, TypeError, ValueError):
        return False

    if len(dev_pub) != 32 or len(root_sig) != 64:
        return False
    if issued_year <= 0 or expires_year < issued_year or expires_year > 0xFFFF:
        return False
    msg = dev_cert_signing_message(dev_id, dev_pub, issued_year, expires_year)
    return ed25519_verify(root_pub, msg, root_sig)


def wapp_digest(manifest_bytes: bytes, payload_bytes: bytes) -> bytes:
    h = hashlib.sha256()
    h.update(WAPP_DIGEST_DOMAIN)
    h.update(struct.pack("<II", len(manifest_bytes), len(payload_bytes)))
    h.update(manifest_bytes)
    h.update(payload_bytes)
    return h.digest()


def build_wapp_bundle(
    app_id: str,
    name: str,
    version: str,
    runtime: str,
    permissions: List[str],
    payload: bytes,
    dev_seed: bytes,
    dev_id: str,
) -> bytes:
    clean_id = app_id.strip().lower()
    if not SAFE_APP_ID.match(clean_id):
        raise ValueError(f"Invalid app id: {app_id!r}")
    if runtime not in ("elf", "wasm"):
        raise ValueError(f"Unsupported runtime: {runtime!r}")
    perms_csv = ",".join(p.strip().lower() for p in permissions if p.strip())
    manifest_text = (
        f"id={clean_id}\n"
        f"name={name.strip()}\n"
        f"version={version.strip()}\n"
        f"runtime={runtime}\n"
        f"permissions={perms_csv}\n"
        f"dev_id={dev_id.strip()}\n"
    )
    manifest_bytes = manifest_text.encode("utf-8")
    digest = wapp_digest(manifest_bytes, payload)
    sig = ed25519_sign(dev_seed, digest)
    header = WAPP_MAGIC + struct.pack("<II", len(manifest_bytes), len(payload)) + sig
    return header + manifest_bytes + payload


def parse_wapp_manifest(manifest_text: str) -> Dict[str, Any]:
    meta: Dict[str, Any] = {
        "id": "",
        "name": "",
        "version": "1.0.0",
        "runtime": "elf",
        "permissions": [],
        "dev_id": "",
    }
    for line in manifest_text.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        key, val = stripped.split("=", 1)
        k = key.strip()
        v = val.strip()
        if k in ("id", "name", "version", "runtime", "dev_id"):
            meta[k] = v
        elif k == "permissions":
            meta["permissions"] = [p.strip().lower() for p in v.split(",") if p.strip()]
    if not meta["id"]:
        raise ValueError("Invalid .wapp manifest (missing id)")
    if not meta["name"]:
        meta["name"] = meta["id"]
    return meta


def unpack_wapp_bundle(raw: bytes) -> Tuple[Dict[str, Any], bytes, bytes, bytes]:
    """Unpacks a `WMOS-WAPP1` binary into `(meta, manifest_bytes, payload_bytes, sig)`."""
    if len(raw) < WAPP_HDR_LEN or raw[:8] != WAPP_MAGIC:
        raise ValueError("Invalid .wapp magic header")
    m_len, p_len = struct.unpack_from("<II", raw, 8)
    if WAPP_HDR_LEN + m_len + p_len != len(raw):
        raise ValueError("Corrupted .wapp bundle lengths")
    sig = raw[16:80]
    manifest_bytes = raw[80 : 80 + m_len]
    payload_bytes = raw[80 + m_len :]
    manifest_text = manifest_bytes.decode("utf-8")
    meta = parse_wapp_manifest(manifest_text)
    return meta, manifest_bytes, payload_bytes, sig


def verify_wapp_chain(
    root_pub: bytes,
    cert: Dict[str, Any],
    raw_wapp: bytes,
    revoked_dev_ids: Optional[Set[str]] = None,
) -> Tuple[bool, str, Optional[Dict[str, Any]]]:
    """Verifies Root CA -> Developer Cert -> revocation check -> `.wapp` Ed25519 signature."""
    if not verify_dev_cert(root_pub, cert):
        return False, "Developer certificate Root CA signature invalid", None

    dev_id_norm = str(cert["dev_id"]).strip().lower()
    if revoked_dev_ids is not None and dev_id_norm in {d.strip().lower() for d in revoked_dev_ids}:
        return False, f"Developer certificate revoked: {dev_id_norm}", None

    try:
        meta, manifest_bytes, payload_bytes, sig = unpack_wapp_bundle(raw_wapp)
    except Exception as exc:
        return False, f"Invalid .wapp package: {exc}", None

    if meta.get("dev_id") and str(meta["dev_id"]).strip().lower() != dev_id_norm:
        return False, "Package manifest dev_id does not match certificate dev_id", None

    dev_pub = bytes.fromhex(str(cert["dev_pub_hex"]))
    digest = wapp_digest(manifest_bytes, payload_bytes)
    if not ed25519_verify(dev_pub, digest, sig):
        return False, "Developer Ed25519 signature verification failed", None

    return True, "OK", meta


# ---------------------------------------------------------------------------
# Signed Catalog & Revocation Store + HTTP Server
# ---------------------------------------------------------------------------

class CatalogStore:
    """Loads `.wapp` bundles, developer certs, and revocations from a directory and signs API responses."""

    def __init__(self, catalog_dir: pathlib.Path, root_seed: Optional[bytes] = None) -> None:
        self.catalog_dir = catalog_dir
        self.catalog_dir.mkdir(parents=True, exist_ok=True)
        seed_path = self.catalog_dir / "root_ca.seed"
        if root_seed is not None:
            self.root_seed = root_seed
        elif seed_path.exists():
            raw = seed_path.read_bytes().strip()
            self.root_seed = bytes.fromhex(raw.decode("ascii")) if len(raw) == 64 else raw[:32]
        else:
            self.root_seed = WMOS_STORE_ROOT_CA_SEED
        if len(self.root_seed) != 32:
            raise ValueError("Root CA seed must be 32 bytes")
        self.root_pub = ed25519_public_key(self.root_seed)

    def _load_dev_certs(self) -> Dict[str, Dict[str, Any]]:
        certs: Dict[str, Dict[str, Any]] = {}
        certs_dir = self.catalog_dir / "certs"
        if certs_dir.is_dir():
            for p in sorted(certs_dir.glob("*.json")):
                try:
                    cert = json.loads(p.read_text(encoding="utf-8"))
                    if verify_dev_cert(self.root_pub, cert):
                        certs[str(cert["dev_id"])] = cert
                except Exception:
                    continue
        return certs

    def _load_revoked_dev_ids(self) -> List[str]:
        rev_path = self.catalog_dir / "revocations.json"
        if not rev_path.exists():
            return []
        try:
            data = json.loads(rev_path.read_text(encoding="utf-8"))
            raw_list = data.get("revoked_dev_ids", []) if isinstance(data, dict) else data
            return sorted({str(x).strip().lower() for x in raw_list if str(x).strip()})
        except Exception:
            return []

    def build_revocations_payload(self) -> Dict[str, Any]:
        unsigned = {
            "schema": "wmos-appstore-revocations-v1",
            "root_pubkey_hex": self.root_pub.hex(),
            "updated_at_utc": datetime.datetime.now(datetime.timezone.utc).strftime(
                "%Y-%m-%dT%H:%M:%SZ"
            ),
            "revoked_dev_ids": self._load_revoked_dev_ids(),
        }
        sig = ed25519_sign(self.root_seed, REVOCATIONS_SIGN_DOMAIN + canonical_json_bytes(unsigned))
        return {**unsigned, "signature_hex": sig.hex()}

    def build_catalog_payload(self) -> Dict[str, Any]:
        certs = self._load_dev_certs()
        apps: List[Dict[str, Any]] = []
        for wapp_file in sorted(self.catalog_dir.glob("*.wapp")):
            raw = wapp_file.read_bytes()
            try:
                meta, _, _, _ = unpack_wapp_bundle(raw)
            except Exception:
                continue
            app_id = str(meta["id"]).strip().lower()
            if not SAFE_APP_ID.match(app_id):
                continue
            sha256_hex = hashlib.sha256(raw).hexdigest()
            dev_id = str(meta.get("dev_id") or "dev.wmos.official")
            apps.append({
                "id": app_id,
                "name": str(meta["name"]),
                "version": str(meta["version"]),
                "runtime": str(meta["runtime"]),
                "permissions": list(meta["permissions"]),
                "sha256": sha256_hex,
                "size_bytes": len(raw),
                "dev_id": dev_id,
                "download_url": f"/v1/apps/{app_id}.wapp",
            })

        unsigned = {
            "schema": "wmos-appstore-catalog-v1",
            "root_pubkey_hex": self.root_pub.hex(),
            "issued_at_utc": datetime.datetime.now(datetime.timezone.utc).strftime(
                "%Y-%m-%dT%H:%M:%SZ"
            ),
            "dev_certs": certs,
            "apps": apps,
        }
        sig = ed25519_sign(self.root_seed, CATALOG_SIGN_DOMAIN + canonical_json_bytes(unsigned))
        return {**unsigned, "catalog_sig_hex": sig.hex()}

    def read_app_bytes(self, app_id: str) -> Optional[bytes]:
        if not SAFE_APP_ID.match(app_id):
            return None
        path = (self.catalog_dir / f"{app_id}.wapp").resolve()
        if path.parent != self.catalog_dir.resolve() or not path.is_file():
            return None
        return path.read_bytes()


def verify_catalog_response(root_pub: bytes, catalog: Dict[str, Any]) -> Tuple[bool, str]:
    if catalog.get("schema") != "wmos-appstore-catalog-v1":
        return False, "Unsupported catalog schema"
    if catalog.get("root_pubkey_hex") != root_pub.hex():
        return False, "Catalog root_pubkey_hex mismatch"
    try:
        sig = bytes.fromhex(str(catalog["catalog_sig_hex"]))
    except (KeyError, ValueError):
        return False, "Malformed catalog_sig_hex"
    unsigned = {k: v for k, v in catalog.items() if k != "catalog_sig_hex"}
    if not ed25519_verify(root_pub, CATALOG_SIGN_DOMAIN + canonical_json_bytes(unsigned), sig):
        return False, "Catalog Root CA Ed25519 signature invalid"
    return True, "OK"


def verify_revocations_response(root_pub: bytes, revocations: Dict[str, Any]) -> Tuple[bool, str]:
    if revocations.get("schema") != "wmos-appstore-revocations-v1":
        return False, "Unsupported revocations schema"
    if revocations.get("root_pubkey_hex") != root_pub.hex():
        return False, "Revocations root_pubkey_hex mismatch"
    try:
        sig = bytes.fromhex(str(revocations["signature_hex"]))
    except (KeyError, ValueError):
        return False, "Malformed revocations signature_hex"
    unsigned = {k: v for k, v in revocations.items() if k != "signature_hex"}
    if not ed25519_verify(root_pub, REVOCATIONS_SIGN_DOMAIN + canonical_json_bytes(unsigned), sig):
        return False, "Revocations Root CA Ed25519 signature invalid"
    return True, "OK"


def make_handler(store: CatalogStore, quiet: bool = False):
    class AppStoreHandler(BaseHTTPRequestHandler):
        def _send_bytes(self, status: int, content_type: str, body: bytes) -> None:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def _send_json(self, status: int, payload: Dict[str, Any]) -> None:
            body = (json.dumps(payload, indent=2, sort_keys=True) + "\n").encode("utf-8")
            self._send_bytes(status, "application/json; charset=utf-8", body)

        def do_GET(self) -> None:
            parsed = urllib.parse.urlsplit(self.path)
            path = parsed.path

            if path == "/v1/health":
                cat = store.build_catalog_payload()
                rev = store.build_revocations_payload()
                self._send_json(200, {
                    "ok": True,
                    "service": "wmos-appstore",
                    "api_version": "v1",
                    "root_pubkey_hex": store.root_pub.hex(),
                    "apps_count": len(cat["apps"]),
                    "revoked_count": len(rev["revoked_dev_ids"]),
                })
                return

            if path == "/v1/catalog.json":
                self._send_json(200, store.build_catalog_payload())
                return

            if path == "/v1/revocations.json":
                self._send_json(200, store.build_revocations_payload())
                return

            if path.startswith("/v1/apps/") and path.endswith(".wapp"):
                raw_id = path[len("/v1/apps/") : -len(".wapp")]
                if not SAFE_APP_ID.match(raw_id):
                    self._send_json(400, {"error": "Invalid app id"})
                    return
                data = store.read_app_bytes(raw_id)
                if data is None:
                    self._send_json(404, {"error": "App package not found"})
                    return
                self._send_bytes(200, "application/octet-stream", data)
                return

            self._send_json(404, {"error": "Endpoint not found"})

        def log_message(self, fmt: str, *args: Any) -> None:
            if not quiet:
                print(f"[wmos-appstore] {self.address_string()} - {fmt % args}", flush=True)

    return AppStoreHandler


# ---------------------------------------------------------------------------
# HTTP Client Helpers (Proxy-bypass for reliable localhost & LAN operation)
# ---------------------------------------------------------------------------

def _http_get(url: str, timeout: float = 10.0) -> Tuple[int, bytes]:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    req = urllib.request.Request(url, method="GET")
    try:
        with opener.open(req, timeout=timeout) as resp:
            return int(resp.status), resp.read()
    except urllib.error.HTTPError as err:
        return int(err.code), err.read()


def fetch_json(base_url: str, path: str) -> Tuple[int, Dict[str, Any]]:
    status, body = _http_get(base_url.rstrip("/") + path)
    return status, json.loads(body.decode("utf-8"))


def fetch_bytes(base_url: str, path: str) -> Tuple[int, bytes]:
    return _http_get(base_url.rstrip("/") + path)


def download_and_verify_app(
    base_url: str, app_id: str, root_pub: bytes
) -> Tuple[bool, str, Optional[bytes]]:
    status_cat, catalog = fetch_json(base_url, "/v1/catalog.json")
    if status_cat != 200:
        return False, f"Failed to fetch catalog (HTTP {status_cat})", None
    ok_cat, msg_cat = verify_catalog_response(root_pub, catalog)
    if not ok_cat:
        return False, msg_cat, None

    status_rev, revocations = fetch_json(base_url, "/v1/revocations.json")
    if status_rev != 200:
        return False, f"Failed to fetch revocations (HTTP {status_rev})", None
    ok_rev, msg_rev = verify_revocations_response(root_pub, revocations)
    if not ok_rev:
        return False, msg_rev, None
    revoked_set = set(revocations.get("revoked_dev_ids", []))

    entry = next((a for a in catalog.get("apps", []) if a.get("id") == app_id), None)
    if entry is None:
        return False, f"App '{app_id}' not found in catalog", None

    dev_id = str(entry["dev_id"])
    dev_cert = catalog.get("dev_certs", {}).get(dev_id)
    if not isinstance(dev_cert, dict):
        return False, f"Missing developer certificate for {dev_id}", None

    status_app, raw_wapp = fetch_bytes(base_url, str(entry["download_url"]))
    if status_app != 200:
        return False, f"Failed to download package (HTTP {status_app})", None

    actual_sha = hashlib.sha256(raw_wapp).hexdigest()
    if actual_sha != entry["sha256"]:
        return False, "Downloaded .wapp SHA-256 mismatch", None

    ok_chain, msg_chain, _ = verify_wapp_chain(root_pub, dev_cert, raw_wapp, revoked_set)
    if not ok_chain:
        return False, msg_chain, None

    return True, f"Verified {app_id} v{entry['version']} (sha256={actual_sha[:16]}...)", raw_wapp


# ---------------------------------------------------------------------------
# End-to-End Self-Test
# ---------------------------------------------------------------------------

def run_self_test() -> bool:
    # 1. Verify RFC 8032 §7.1 Ed25519 Test Vector 1
    sk1 = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pk1_exp = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    sig1_exp = bytes.fromhex(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    )
    assert ed25519_public_key(sk1) == pk1_exp, "RFC 8032 TV1 public key mismatch"
    assert ed25519_sign(sk1, b"") == sig1_exp, "RFC 8032 TV1 signature mismatch"
    assert ed25519_verify(pk1_exp, b"", sig1_exp), "RFC 8032 TV1 verify failed"

    root_seed = WMOS_STORE_ROOT_CA_SEED
    root_pub = ed25519_public_key(root_seed)

    with tempfile.TemporaryDirectory() as td:
        cat_dir = pathlib.Path(td)
        certs_dir = cat_dir / "certs"
        certs_dir.mkdir(parents=True, exist_ok=True)

        # 2. Issue Root CA -> Developer Certs (one active, one revoked)
        dev_seed = secrets.token_bytes(32)
        dev_pub = ed25519_public_key(dev_seed)
        dev_cert = issue_dev_cert(root_seed, "dev.wmos.demo", dev_pub, 2026, 2030)
        assert verify_dev_cert(root_pub, dev_cert), "Active developer cert failed verification"
        (certs_dir / "dev.wmos.demo.json").write_text(json.dumps(dev_cert, indent=2), encoding="utf-8")

        rev_dev_seed = secrets.token_bytes(32)
        rev_dev_pub = ed25519_public_key(rev_dev_seed)
        rev_dev_cert = issue_dev_cert(root_seed, "dev.wmos.revoked", rev_dev_pub, 2026, 2030)
        (certs_dir / "dev.wmos.revoked.json").write_text(
            json.dumps(rev_dev_cert, indent=2), encoding="utf-8"
        )
        (cat_dir / "revocations.json").write_text(
            json.dumps({"revoked_dev_ids": ["dev.wmos.revoked"]}, indent=2), encoding="utf-8"
        )

        # 3. Build signed `.wapp` package (minimal valid WebAssembly header payload)
        wasm_payload = b"\x00asm\x01\x00\x00\x00" + b"\x00" * 24
        wapp_bytes = build_wapp_bundle(
            app_id="wmos-calc",
            name="WMOS Calculator Pro",
            version="2.1.0",
            runtime="wasm",
            permissions=["gui", "clipboard"],
            payload=wasm_payload,
            dev_seed=dev_seed,
            dev_id="dev.wmos.demo",
        )
        (cat_dir / "wmos-calc.wapp").write_bytes(wapp_bytes)
        expected_sha256 = hashlib.sha256(wapp_bytes).hexdigest()

        # 4. Spin up ephemeral localhost HTTP App Store server (port 0)
        store = CatalogStore(cat_dir, root_seed=root_seed)
        server = ThreadingHTTPServer(("127.0.0.1", 0), make_handler(store, quiet=True))
        port = server.server_address[1]
        base_url = f"http://127.0.0.1:{port}"
        srv_thread = threading.Thread(target=server.serve_forever, daemon=True)
        srv_thread.start()

        try:
            # 4a. GET /v1/health
            st_h, health = fetch_json(base_url, "/v1/health")
            assert st_h == 200 and health["ok"] is True, f"Health check failed: {st_h} {health}"
            assert health["apps_count"] == 1 and health["revoked_count"] == 1

            # 4b. GET /v1/catalog.json & Root CA signature verification
            st_c, catalog = fetch_json(base_url, "/v1/catalog.json")
            assert st_c == 200, f"Catalog HTTP status {st_c}"
            ok_cat, detail_cat = verify_catalog_response(root_pub, catalog)
            assert ok_cat, f"Catalog verification failed: {detail_cat}"
            assert len(catalog["apps"]) == 1
            app_entry = catalog["apps"][0]
            for field in (
                "id",
                "name",
                "version",
                "runtime",
                "permissions",
                "sha256",
                "dev_id",
                "download_url",
            ):
                assert field in app_entry, f"Missing catalog field: {field}"
            assert app_entry["id"] == "wmos-calc"
            assert app_entry["sha256"] == expected_sha256
            assert app_entry["dev_id"] == "dev.wmos.demo"
            assert app_entry["download_url"] == "/v1/apps/wmos-calc.wapp"

            # 4c. GET /v1/revocations.json & Root CA signature verification
            st_r, revocations = fetch_json(base_url, "/v1/revocations.json")
            assert st_r == 200, f"Revocations HTTP status {st_r}"
            ok_rev, detail_rev = verify_revocations_response(root_pub, revocations)
            assert ok_rev, f"Revocations verification failed: {detail_rev}"
            revoked_set = set(revocations["revoked_dev_ids"])
            assert "dev.wmos.revoked" in revoked_set
            assert "dev.wmos.demo" not in revoked_set

            # 4d. GET /v1/apps/wmos-calc.wapp -> SHA-256 + Root CA -> Dev Cert -> .wapp chain PASS
            st_a, fetched_wapp = fetch_bytes(base_url, app_entry["download_url"])
            assert st_a == 200, f"Download failed with HTTP {st_a}"
            assert hashlib.sha256(fetched_wapp).hexdigest() == expected_sha256
            fetched_cert = catalog["dev_certs"]["dev.wmos.demo"]
            ok_chain, detail_chain, meta = verify_wapp_chain(
                root_pub, fetched_cert, fetched_wapp, revoked_set
            )
            assert ok_chain and meta is not None, f"Chain verify failed: {detail_chain}"
            assert meta["id"] == "wmos-calc" and meta["runtime"] == "wasm"

            # End-to-end client helper check
            ok_dl, msg_dl, dl_bytes = download_and_verify_app(base_url, "wmos-calc", root_pub)
            assert ok_dl and dl_bytes == wapp_bytes, f"download_and_verify_app failed: {msg_dl}"

            # 4e. Negative security tests: tampered package, tampered cert, revoked dev, path traversal
            tampered_wapp = bytearray(fetched_wapp)
            tampered_wapp[-1] ^= 0xFF
            ok_t, _, _ = verify_wapp_chain(root_pub, fetched_cert, bytes(tampered_wapp), revoked_set)
            assert not ok_t, "Tampered .wapp package was accepted"

            tampered_cert = dict(fetched_cert)
            tampered_cert["expires_year"] = 2099
            ok_tc, _, _ = verify_wapp_chain(root_pub, tampered_cert, fetched_wapp, revoked_set)
            assert not ok_tc, "Tampered developer certificate was accepted"

            revoked_wapp = build_wapp_bundle(
                app_id="bad-app",
                name="Revoked App",
                version="1.0.0",
                runtime="wasm",
                permissions=[],
                payload=wasm_payload,
                dev_seed=rev_dev_seed,
                dev_id="dev.wmos.revoked",
            )
            ok_rv, _, _ = verify_wapp_chain(root_pub, rev_dev_cert, revoked_wapp, revoked_set)
            assert not ok_rv, "Revoked developer package was accepted"

            st_bad, _ = fetch_bytes(base_url, "/v1/apps/../catalog.json")
            assert st_bad in (400, 404), f"Expected 400/404 for traversal, got {st_bad}"
            st_miss, _ = fetch_bytes(base_url, "/v1/apps/nonexistent-app.wapp")
            assert st_miss == 404, f"Expected 404 for missing app, got {st_miss}"
        finally:
            server.shutdown()
            server.server_close()
            srv_thread.join(timeout=5.0)

    print(
        f"[wmos_appstore] self-test PASS "
        f"(port={port}, root_pub={root_pub.hex()[:16]}..., sha256={expected_sha256[:16]}...)",
        flush=True,
    )
    return True


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="WMOS v44.0.0 Commercial App Store HTTP Server & Ed25519 PKI Client"
    )
    parser.add_argument(
        "--serve",
        action="store_true",
        help="Start the WMOS App Store HTTP server",
    )
    parser.add_argument("--host", default="0.0.0.0", help="Bind host address (default: 0.0.0.0)")
    parser.add_argument("--port", type=int, default=18090, help="Listen port (default: 18090)")
    parser.add_argument(
        "--catalog",
        default="./wmos-appstore-catalog",
        help="Catalog directory containing .wapp bundles, certs/, and revocations.json",
    )
    parser.add_argument(
        "--fetch",
        metavar="BASE_URL",
        help="Client mode: fetch and verify an app from a WMOS App Store server URL",
    )
    parser.add_argument("--app", metavar="APP_ID", help="App ID to fetch in --fetch mode")
    parser.add_argument("--out", metavar="PATH", help="Output file path for verified .wapp in --fetch mode")
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run end-to-end localhost HTTP server + Root CA/Dev Cert/.wapp PKI self-test",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.fetch:
        if not args.app:
            print("Error: --app <id> is required with --fetch", file=sys.stderr)
            return 2
        root_pub = ed25519_public_key(WMOS_STORE_ROOT_CA_SEED)
        ok, detail, data = download_and_verify_app(args.fetch, args.app, root_pub)
        print(detail)
        if not ok or data is None:
            return 1
        if args.out:
            out_path = pathlib.Path(args.out)
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_bytes(data)
            print(f"Saved verified package to {out_path} ({len(data)} bytes)")
        return 0

    if args.serve:
        store = CatalogStore(pathlib.Path(args.catalog))
        srv = ThreadingHTTPServer((args.host, args.port), make_handler(store))
        print(
            f"WMOS v44.0.0 App Store listening on http://{args.host}:{args.port} "
            f"(catalog={args.catalog}, root_pub={store.root_pub.hex()[:16]}...)",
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
