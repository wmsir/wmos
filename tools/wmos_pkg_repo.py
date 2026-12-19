#!/usr/bin/env python3
"""
WMOS Signed Online Package Repository Server & Unified Dependency Resolver
(`tools/wmos_pkg_repo.py`, pure Python 3 stdlib).

Unifies WMOS `wapp`, `brew`, and `apt` package backends behind a single
cryptographically signed repository format and deterministic dependency solver:
  - Pure-Python RFC 8032 Ed25519 signing and verification (matching
    `tools/wmos_appstore.py` and `kernel/src/crypto/ed25519.rs`).
  - `WMOS-WAPP1` binary `.wapp` bundle packaging, SHA-256 integrity digests,
    and Ed25519 payload verification.
  - Semantic version (`major.minor.patch`) comparator & range expressions
    (`*`, `=`, `==`, `!=`, `>`, `>=`, `<`, `<=`, `^`, `~`, comma-AND).
  - Backtracking dependency & conflict resolver (`resolve_install_plan`) with
    cycle detection (`CircularDependencyError`), constraint conflict rejection
    (`VersionConflictError`), explicit package conflict checks
    (`PackageConflictError`), and deterministic topological sort.
  - Incremental repository index delta sync (`compute_index_delta` /
    `apply_index_delta` / `sync_repo_index`).
  - Stdlib `ThreadingHTTPServer` serving:
      GET /v1/repo/index.json          (or ?since=<rev> for delta sync)
      GET /v1/repo/index.sig           (Ed25519 manifest signature envelope)
      GET /v1/repo/delta.json?since=R  (signed incremental delta payload)
      GET /v1/repo/pkg/<name>/<ver>.wapp
      GET /v1/repo/health
  - CLI subcommands: `init`, `publish`, `resolve <pkg>`, `serve --port <p>`,
    plus standalone `--self-test`.

Usage:
  python3 tools/wmos_pkg_repo.py init --repo ./wmos-pkg-repo
  python3 tools/wmos_pkg_repo.py publish --repo ./wmos-pkg-repo --name sqlite3 --version 3.47.2 --backend apt
  python3 tools/wmos_pkg_repo.py resolve sqlite3 --repo ./wmos-pkg-repo
  python3 tools/wmos_pkg_repo.py serve --repo ./wmos-pkg-repo --port 18098
  python3 tools/wmos_pkg_repo.py --self-test
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime
import functools
import hashlib
import heapq
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import pathlib
import re
import secrets
import struct
import sys
import tempfile
import threading
from typing import Any, Dict, Iterable, List, Optional, Sequence, Set, Tuple
import urllib.error
import urllib.parse
import urllib.request


# ---------------------------------------------------------------------------
# Constants & Domain Exceptions
# ---------------------------------------------------------------------------

INDEX_SCHEMA = "wmos-pkg-repo-index-v1"
SIG_SCHEMA = "wmos-pkg-repo-sig-v1"
DELTA_SCHEMA = "wmos-pkg-repo-delta-v1"

REPO_INDEX_SIGN_DOMAIN = b"WMOS-PKG-REPO-INDEX1:"
REPO_DELTA_SIGN_DOMAIN = b"WMOS-PKG-REPO-DELTA1:"

WAPP_MAGIC = b"WMOSWAPP"
WAPP_HDR_LEN = 80
WAPP_DIGEST_DOMAIN = b"WMOS-WAPP1:"

VALID_BACKENDS: Tuple[str, ...] = ("wapp", "brew", "apt")
VALID_ARCHES: Tuple[str, ...] = ("x86_64", "aarch64", "noarch")
SAFE_PKG_NAME = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
SEMVER_RE = re.compile(
    r"^v?(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)"
    r"(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?"
    r"(?:\+([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?$"
)
DEP_SPEC_RE = re.compile(r"^\s*([a-z0-9][a-z0-9._-]{0,63})(?:\s*(.*))?\s*$")

DEFAULT_REPO_SEED = bytes.fromhex(
    "574d4f5352455031"
    "1122334455667788"
    "99aabbccddeeff00"
    "0102030405060708"
)


class RepoError(Exception):
    """Base error for WMOS package repository operations."""


class SignatureError(RepoError):
    """Raised when an Ed25519 repository or package signature is invalid."""


class DigestMismatchError(RepoError):
    """Raised when a downloaded package SHA-256 digest does not match metadata."""


class PackageNotFoundError(RepoError):
    """Raised when a requested package does not exist in the repository index."""


class CircularDependencyError(RepoError):
    """Raised when a dependency cycle is encountered during resolution."""

    def __init__(self, message: str, cycle: Sequence[str]) -> None:
        super().__init__(message)
        self.cycle = list(cycle)


class VersionConflictError(RepoError):
    """Raised when no package version satisfies all active constraints."""

    def __init__(self, message: str, package: str, constraints: Sequence[str]) -> None:
        super().__init__(message)
        self.package = package
        self.constraints = list(constraints)


class PackageConflictError(RepoError):
    """Raised when selected or installed packages declare mutual conflicts."""

    def __init__(self, message: str, pkg_a: str, pkg_b: str) -> None:
        super().__init__(message)
        self.pkg_a = pkg_a
        self.pkg_b = pkg_b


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
# Canonical JSON, `.wapp` Packaging & Signature Verification
# ---------------------------------------------------------------------------

def _utc_now_iso() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def canonical_json_bytes(obj: Any) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def wapp_digest(manifest_bytes: bytes, payload_bytes: bytes) -> bytes:
    h = hashlib.sha256()
    h.update(WAPP_DIGEST_DOMAIN)
    h.update(struct.pack("<II", len(manifest_bytes), len(payload_bytes)))
    h.update(manifest_bytes)
    h.update(payload_bytes)
    return h.digest()


def build_wapp_package(
    name: str,
    version: str,
    backend: str,
    payload: bytes,
    signing_seed: bytes,
    dev_id: str = "repo.wmos.official",
    runtime: str = "elf",
    permissions: Sequence[str] = (),
) -> bytes:
    clean_name = validate_pkg_name(name)
    parsed_ver = SemVer.parse(version)
    clean_backend = validate_backend(backend)
    if runtime not in ("elf", "wasm"):
        raise ValueError(f"Unsupported runtime: {runtime!r}")
    perms_csv = ",".join(p.strip().lower() for p in permissions if p.strip())
    manifest_text = (
        f"id={clean_name}\n"
        f"name={clean_name}\n"
        f"version={parsed_ver}\n"
        f"backend={clean_backend}\n"
        f"runtime={runtime}\n"
        f"permissions={perms_csv}\n"
        f"dev_id={dev_id.strip()}\n"
    )
    manifest_bytes = manifest_text.encode("utf-8")
    digest = wapp_digest(manifest_bytes, payload)
    sig = ed25519_sign(signing_seed, digest)
    header = WAPP_MAGIC + struct.pack("<II", len(manifest_bytes), len(payload)) + sig
    return header + manifest_bytes + payload


def unpack_wapp_package(raw: bytes) -> Tuple[Dict[str, str], bytes, bytes, bytes]:
    if len(raw) < WAPP_HDR_LEN or raw[:8] != WAPP_MAGIC:
        raise ValueError("Invalid .wapp magic header")
    m_len, p_len = struct.unpack_from("<II", raw, 8)
    if WAPP_HDR_LEN + m_len + p_len != len(raw):
        raise ValueError("Corrupted .wapp bundle lengths")
    sig = raw[16:80]
    manifest_bytes = raw[80 : 80 + m_len]
    payload_bytes = raw[80 + m_len :]
    meta: Dict[str, str] = {}
    for line in manifest_bytes.decode("utf-8").splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        k, v = stripped.split("=", 1)
        meta[k.strip()] = v.strip()
    if not meta.get("id"):
        raise ValueError("Invalid .wapp manifest (missing id)")
    return meta, manifest_bytes, payload_bytes, sig


def verify_wapp_package(pubkey: bytes, raw: bytes) -> Tuple[bool, str, Optional[Dict[str, str]]]:
    try:
        meta, manifest_bytes, payload_bytes, sig = unpack_wapp_package(raw)
    except Exception as exc:
        return False, f"Malformed .wapp package: {exc}", None
    digest = wapp_digest(manifest_bytes, payload_bytes)
    if not ed25519_verify(pubkey, digest, sig):
        return False, "Ed25519 .wapp signature verification failed", None
    return True, "OK", meta


# ---------------------------------------------------------------------------
# Semantic Versioning & Dependency Constraints
# ---------------------------------------------------------------------------

def validate_pkg_name(name: str) -> str:
    clean = name.strip().lower()
    if not SAFE_PKG_NAME.match(clean):
        raise ValueError(f"Invalid package name: {name!r}")
    return clean


def validate_backend(backend: str) -> str:
    clean = backend.strip().lower()
    if clean not in VALID_BACKENDS:
        raise ValueError(f"Unsupported backend {backend!r}; expected one of {VALID_BACKENDS}")
    return clean


@functools.total_ordering
@dataclasses.dataclass(frozen=True)
class SemVer:
    major: int
    minor: int
    patch: int
    prerelease: Tuple[Tuple[int, Any], ...] = ()

    @classmethod
    def parse(cls, raw: str) -> "SemVer":
        text = raw.strip()
        m = SEMVER_RE.match(text)
        if not m:
            raise ValueError(f"Invalid semantic version: {raw!r}")
        major = int(m.group(1))
        minor = int(m.group(2))
        patch = int(m.group(3))
        pre_raw = m.group(4)
        pre_tuple: Tuple[Tuple[int, Any], ...] = ()
        if pre_raw:
            parts: List[Tuple[int, Any]] = []
            for ident in pre_raw.split("."):
                if ident.isdigit():
                    parts.append((0, int(ident)))
                else:
                    parts.append((1, ident))
            pre_tuple = tuple(parts)
        return cls(major=major, minor=minor, patch=patch, prerelease=pre_tuple)

    @property
    def core(self) -> Tuple[int, int, int]:
        return (self.major, self.minor, self.patch)

    def _sort_key(self) -> Tuple[int, int, int, int, Tuple[Tuple[int, Any], ...]]:
        # Stable release (no prerelease) sorts higher than prerelease.
        is_stable = 1 if not self.prerelease else 0
        return (self.major, self.minor, self.patch, is_stable, self.prerelease)

    def __eq__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self._sort_key() == other._sort_key()

    def __lt__(self, other: object) -> bool:
        if not isinstance(other, SemVer):
            return NotImplemented
        return self._sort_key() < other._sort_key()

    def __str__(self) -> str:
        base = f"{self.major}.{self.minor}.{self.patch}"
        if not self.prerelease:
            return base
        pre_str = ".".join(str(val) for _, val in self.prerelease)
        return f"{base}-{pre_str}"


@dataclasses.dataclass(frozen=True)
class VersionComparator:
    op: str
    target: SemVer

    def matches(self, candidate: SemVer) -> bool:
        if self.op == "==":
            return candidate == self.target
        if self.op == "!=":
            return candidate != self.target
        if self.op == ">=":
            return candidate >= self.target
        if self.op == "<=":
            return candidate <= self.target
        if self.op == ">":
            return candidate > self.target
        if self.op == "<":
            return candidate < self.target
        raise ValueError(f"Unsupported comparator operator: {self.op!r}")

    def __str__(self) -> str:
        return f"{self.op}{self.target}"


@dataclasses.dataclass(frozen=True)
class VersionRange:
    raw: str
    comparators: Tuple[VersionComparator, ...]

    @classmethod
    def parse(cls, raw: str) -> "VersionRange":
        text = raw.strip()
        if not text or text == "*":
            return cls(raw="*", comparators=())

        comparators: List[VersionComparator] = []
        for token in text.split(","):
            part = token.strip()
            if not part or part == "*":
                continue
            if part.startswith("^"):
                ver = SemVer.parse(part[1:])
                comparators.append(VersionComparator(">=", ver))
                if ver.major > 0:
                    upper = SemVer(ver.major + 1, 0, 0)
                elif ver.minor > 0:
                    upper = SemVer(0, ver.minor + 1, 0)
                else:
                    upper = SemVer(0, 0, ver.patch + 1)
                comparators.append(VersionComparator("<", upper))
            elif part.startswith("~"):
                ver = SemVer.parse(part[1:])
                comparators.append(VersionComparator(">=", ver))
                comparators.append(VersionComparator("<", SemVer(ver.major, ver.minor + 1, 0)))
            else:
                matched_op = None
                for op in (">=", "<=", "!=", "==", ">", "<", "="):
                    if part.startswith(op):
                        matched_op = op
                        ver = SemVer.parse(part[len(op) :])
                        norm_op = "==" if op == "=" else op
                        comparators.append(VersionComparator(norm_op, ver))
                        break
                if matched_op is None:
                    ver = SemVer.parse(part)
                    comparators.append(VersionComparator("==", ver))
        return cls(raw=text, comparators=tuple(comparators))

    def matches(self, candidate: SemVer) -> bool:
        return all(cmp.matches(candidate) for cmp in self.comparators)

    def __str__(self) -> str:
        return self.raw


def parse_dep_spec(spec: Any) -> Tuple[str, VersionRange]:
    """Parses `'pkg>=1.0.0,<2.0.0'` or `{'name': 'pkg', 'constraint': '>=1.0.0'}`."""
    if isinstance(spec, dict):
        name = validate_pkg_name(str(spec["name"]))
        constraint = str(spec.get("constraint", "*"))
        return name, VersionRange.parse(constraint)
    text = str(spec).strip()
    m = DEP_SPEC_RE.match(text)
    if not m:
        raise ValueError(f"Invalid dependency/target spec: {spec!r}")
    name = validate_pkg_name(m.group(1))
    constraint = (m.group(2) or "*").strip()
    return name, VersionRange.parse(constraint)


# ---------------------------------------------------------------------------
# Dependency & Conflict Resolver (`resolve_install_plan`)
# ---------------------------------------------------------------------------

@dataclasses.dataclass(frozen=True)
class PackageCandidate:
    name: str
    version: str
    semver: SemVer
    backend: str
    arch: str
    sha256: str
    size_bytes: int
    dev_id: str
    depends: Tuple[Tuple[str, VersionRange], ...]
    conflicts: Tuple[Tuple[str, VersionRange], ...]
    download_path: str
    description: str
    revision: int

    @classmethod
    def from_dict(cls, raw: Dict[str, Any]) -> "PackageCandidate":
        name = validate_pkg_name(str(raw["name"]))
        ver_str = str(raw["version"]).strip()
        semver = SemVer.parse(ver_str)
        backend = validate_backend(str(raw.get("backend", "wapp")))
        deps = tuple(parse_dep_spec(d) for d in raw.get("depends", []))
        conflicts = tuple(parse_dep_spec(c) for c in raw.get("conflicts", []))
        return cls(
            name=name,
            version=str(semver),
            semver=semver,
            backend=backend,
            arch=str(raw.get("arch", "x86_64")),
            sha256=str(raw["sha256"]),
            size_bytes=int(raw.get("size_bytes", 0)),
            dev_id=str(raw.get("dev_id", "repo.wmos.official")),
            depends=deps,
            conflicts=conflicts,
            download_path=str(raw.get("download_path", f"/v1/repo/pkg/{name}/{semver}.wapp")),
            description=str(raw.get("description", "")),
            revision=int(raw.get("revision", 0)),
        )

    def to_dict(self) -> Dict[str, Any]:
        return {
            "name": self.name,
            "version": self.version,
            "backend": self.backend,
            "arch": self.arch,
            "sha256": self.sha256,
            "size_bytes": self.size_bytes,
            "dev_id": self.dev_id,
            "depends": [{"name": n, "constraint": str(r)} for n, r in self.depends],
            "conflicts": [{"name": n, "constraint": str(r)} for n, r in self.conflicts],
            "download_path": self.download_path,
            "description": self.description,
            "revision": self.revision,
        }


@dataclasses.dataclass(frozen=True)
class InstallPlan:
    targets: Tuple[str, ...]
    ordered_packages: Tuple[PackageCandidate, ...]
    backends_used: Tuple[str, ...]
    total_bytes: int

    def to_dict(self) -> Dict[str, Any]:
        return {
            "targets": list(self.targets),
            "backends_used": list(self.backends_used),
            "total_bytes": self.total_bytes,
            "install_order": [
                {
                    "name": p.name,
                    "version": p.version,
                    "backend": p.backend,
                    "sha256": p.sha256,
                    "size_bytes": p.size_bytes,
                    "download_path": p.download_path,
                    "depends": [f"{n} {r}" for n, r in p.depends],
                }
                for p in self.ordered_packages
            ],
        }


def _build_catalog_map(index: Dict[str, Any]) -> Dict[str, List[PackageCandidate]]:
    catalog: Dict[str, List[PackageCandidate]] = {}
    packages = index.get("packages", {})
    if isinstance(packages, dict):
        for pkg_name, versions in packages.items():
            norm_name = validate_pkg_name(str(pkg_name))
            items: List[PackageCandidate] = []
            if isinstance(versions, dict):
                for ver_entry in versions.values():
                    items.append(PackageCandidate.from_dict(ver_entry))
            elif isinstance(versions, list):
                for ver_entry in versions:
                    items.append(PackageCandidate.from_dict(ver_entry))
            items.sort(key=lambda c: c.semver, reverse=True)
            catalog[norm_name] = items
    elif isinstance(packages, list):
        for raw in packages:
            cand = PackageCandidate.from_dict(raw)
            catalog.setdefault(cand.name, []).append(cand)
        for items in catalog.values():
            items.sort(key=lambda c: c.semver, reverse=True)
    return catalog


def _find_cycle_to_stack(
    start_pkg: str,
    stack: Tuple[str, ...],
    selected: Dict[str, PackageCandidate],
) -> Optional[List[str]]:
    stack_set = set(stack)
    visited: Set[str] = set()

    def dfs(curr: str, trail: List[str]) -> Optional[List[str]]:
        if curr in stack_set:
            idx = stack.index(curr)
            return list(stack[idx:]) + trail
        if curr in visited or curr not in selected:
            return None
        visited.add(curr)
        for dep_name, _ in selected[curr].depends:
            hit = dfs(dep_name, trail + [dep_name])
            if hit is not None:
                return hit
        return None

    return dfs(start_pkg, [start_pkg])


def _check_candidate_conflicts(
    cand: PackageCandidate,
    selected: Dict[str, PackageCandidate],
    installed_vers: Dict[str, SemVer],
) -> Optional[PackageConflictError]:
    for conflict_name, conflict_range in cand.conflicts:
        if conflict_name == cand.name:
            continue
        if conflict_name in selected and conflict_range.matches(selected[conflict_name].semver):
            other = selected[conflict_name]
            return PackageConflictError(
                f"Package {cand.name}=={cand.version} conflicts with "
                f"{other.name}=={other.version} ({conflict_name} {conflict_range})",
                pkg_a=cand.name,
                pkg_b=other.name,
            )
        if conflict_name in installed_vers and conflict_range.matches(installed_vers[conflict_name]):
            return PackageConflictError(
                f"Package {cand.name}=={cand.version} conflicts with installed "
                f"{conflict_name}=={installed_vers[conflict_name]}",
                pkg_a=cand.name,
                pkg_b=conflict_name,
            )

    for other in selected.values():
        if other.name == cand.name:
            continue
        for conflict_name, conflict_range in other.conflicts:
            if conflict_name == cand.name and conflict_range.matches(cand.semver):
                return PackageConflictError(
                    f"Package {other.name}=={other.version} conflicts with "
                    f"{cand.name}=={cand.version} ({conflict_name} {conflict_range})",
                    pkg_a=other.name,
                    pkg_b=cand.name,
                )
    return None


def _topological_sort(selected: Dict[str, PackageCandidate]) -> Tuple[PackageCandidate, ...]:
    in_degree: Dict[str, int] = {name: 0 for name in selected}
    dependents: Dict[str, List[str]] = {name: [] for name in selected}

    for name, cand in selected.items():
        seen_deps: Set[str] = set()
        for dep_name, _ in cand.depends:
            if dep_name in selected and dep_name not in seen_deps:
                seen_deps.add(dep_name)
                in_degree[name] += 1
                dependents[dep_name].append(name)

    heap: List[str] = [name for name, deg in in_degree.items() if deg == 0]
    heapq.heapify(heap)
    ordered: List[PackageCandidate] = []

    while heap:
        curr = heapq.heappop(heap)
        ordered.append(selected[curr])
        for nxt in dependents[curr]:
            in_degree[nxt] -= 1
            if in_degree[nxt] == 0:
                heapq.heappush(heap, nxt)

    if len(ordered) != len(selected):
        remaining = sorted(set(selected.keys()) - {p.name for p in ordered})
        raise CircularDependencyError(
            f"Circular dependency detected among packages: {', '.join(remaining)}",
            cycle=remaining,
        )
    return tuple(ordered)


def resolve_install_plan(
    index: Dict[str, Any],
    targets: Sequence[Any],
    installed: Optional[Dict[str, str]] = None,
    backend_preference: Optional[Sequence[str]] = None,
) -> InstallPlan:
    """
    Resolves `targets` against `index` using backtracking SemVer range matching,
    cycle detection, mutual conflict rejection, and topological ordering
    (dependencies appear before dependents).
    """
    if not targets:
        raise ValueError("At least one target package is required")

    catalog = _build_catalog_map(index)
    parsed_targets = [parse_dep_spec(t) for t in targets]
    installed_vers: Dict[str, SemVer] = {
        validate_pkg_name(k): SemVer.parse(str(v))
        for k, v in (installed or {}).items()
    }

    pref_order = {b: i for i, b in enumerate(backend_preference or VALID_BACKENDS)}

    def candidate_sort_key(c: PackageCandidate) -> Tuple[int, int, int, int, int, Tuple[Tuple[int, Any], ...]]:
        # Newest SemVer first; prefer preferred backend on identical SemVer.
        sv_key = c.semver._sort_key()
        return (-sv_key[0], -sv_key[1], -sv_key[2], -sv_key[3], pref_order.get(c.backend, 99), sv_key[4])

    for name, cands in catalog.items():
        cands.sort(key=candidate_sort_key)

    initial_queue: List[Tuple[str, str, VersionRange, Tuple[str, ...]]] = [
        (name, "<target>", vrange, ()) for name, vrange in parsed_targets
    ]

    def solve(
        queue: List[Tuple[str, str, VersionRange, Tuple[str, ...]]],
        selected: Dict[str, PackageCandidate],
        constraints: Dict[str, List[Tuple[str, VersionRange]]],
    ) -> Tuple[Optional[Dict[str, PackageCandidate]], Optional[RepoError]]:
        if not queue:
            return selected, None

        pkg_name, source, vrange, stack = queue[0]
        rest_queue = queue[1:]

        if pkg_name in stack:
            idx = stack.index(pkg_name)
            cycle = list(stack[idx:]) + [pkg_name]
            return None, CircularDependencyError(
                f"Circular dependency detected: {' -> '.join(cycle)}",
                cycle=cycle,
            )

        if pkg_name not in catalog or not catalog[pkg_name]:
            return None, PackageNotFoundError(f"Package {pkg_name!r} not found in repository index")

        new_constraints = {k: list(v) for k, v in constraints.items()}
        new_constraints.setdefault(pkg_name, []).append((source, vrange))

        if pkg_name in selected:
            chosen = selected[pkg_name]
            if not vrange.matches(chosen.semver):
                conds = [f"{src} requires {r}" for src, r in new_constraints[pkg_name]]
                return None, VersionConflictError(
                    f"Version conflict for {pkg_name}: chosen {chosen.version} fails ({'; '.join(conds)})",
                    package=pkg_name,
                    constraints=conds,
                )
            cycle = _find_cycle_to_stack(pkg_name, stack, selected)
            if cycle is not None:
                return None, CircularDependencyError(
                    f"Circular dependency detected: {' -> '.join(cycle)}",
                    cycle=cycle,
                )
            return solve(rest_queue, selected, new_constraints)

        active_ranges = [r for _, r in new_constraints[pkg_name]]
        matching = [
            c for c in catalog[pkg_name]
            if all(r.matches(c.semver) for r in active_ranges)
        ]
        if not matching:
            conds = [f"{src} requires {r}" for src, r in new_constraints[pkg_name]]
            return None, VersionConflictError(
                f"No version of {pkg_name} satisfies ({'; '.join(conds)})",
                package=pkg_name,
                constraints=conds,
            )

        last_err: Optional[RepoError] = None
        for cand in matching:
            conflict_err = _check_candidate_conflicts(cand, selected, installed_vers)
            if conflict_err is not None:
                last_err = conflict_err
                continue

            next_selected = dict(selected)
            next_selected[pkg_name] = cand
            next_stack = stack + (pkg_name,)
            dep_items = [
                (dep_name, f"{pkg_name}=={cand.version}", dep_range, next_stack)
                for dep_name, dep_range in cand.depends
            ]
            sol, err = solve(dep_items + rest_queue, next_selected, new_constraints)
            if sol is not None:
                return sol, None
            if err is not None:
                # Preserve cycle or conflict root cause over generic backtrack errors.
                if isinstance(err, CircularDependencyError) or last_err is None:
                    last_err = err

        if last_err is None:
            conds = [f"{src} requires {r}" for src, r in new_constraints[pkg_name]]
            last_err = VersionConflictError(
                f"Unable to satisfy constraints for {pkg_name}: {'; '.join(conds)}",
                package=pkg_name,
                constraints=conds,
            )
        return None, last_err

    resolved_map, err = solve(initial_queue, {}, {})
    if resolved_map is None:
        assert err is not None
        raise err

    ordered = _topological_sort(resolved_map)
    backends = tuple(sorted({p.backend for p in ordered}))
    total_bytes = sum(p.size_bytes for p in ordered)
    return InstallPlan(
        targets=tuple(f"{n} {r}".strip() for n, r in parsed_targets),
        ordered_packages=ordered,
        backends_used=backends,
        total_bytes=total_bytes,
    )


# ---------------------------------------------------------------------------
# Repository Signing, Incremental Delta Sync & Store Management
# ---------------------------------------------------------------------------

def sign_repo_index(signing_seed: bytes, index_obj: Dict[str, Any]) -> Dict[str, Any]:
    pub = ed25519_public_key(signing_seed)
    canonical = canonical_json_bytes(index_obj)
    idx_sha = hashlib.sha256(canonical).hexdigest()
    sig = ed25519_sign(signing_seed, REPO_INDEX_SIGN_DOMAIN + canonical)
    return {
        "schema": SIG_SCHEMA,
        "algorithm": "Ed25519",
        "pubkey_hex": pub.hex(),
        "revision": int(index_obj.get("revision", 0)),
        "index_sha256": idx_sha,
        "signed_at_utc": _utc_now_iso(),
        "signature_hex": sig.hex(),
    }


def verify_repo_index(
    trusted_pubkey: bytes,
    index_obj: Dict[str, Any],
    sig_obj: Dict[str, Any],
) -> Tuple[bool, str]:
    if index_obj.get("schema") != INDEX_SCHEMA:
        return False, f"Unsupported index schema: {index_obj.get('schema')!r}"
    if sig_obj.get("schema") != SIG_SCHEMA:
        return False, f"Unsupported signature schema: {sig_obj.get('schema')!r}"
    if sig_obj.get("pubkey_hex") != trusted_pubkey.hex():
        return False, "Signer public key mismatch"
    if int(sig_obj.get("revision", -1)) != int(index_obj.get("revision", -2)):
        return False, "Signature revision does not match index revision"
    try:
        sig_bytes = bytes.fromhex(str(sig_obj["signature_hex"]))
    except (KeyError, ValueError):
        return False, "Malformed signature_hex"

    canonical = canonical_json_bytes(index_obj)
    actual_sha = hashlib.sha256(canonical).hexdigest()
    if sig_obj.get("index_sha256") != actual_sha:
        return False, "Index SHA-256 digest mismatch against signature envelope"
    if not ed25519_verify(trusted_pubkey, REPO_INDEX_SIGN_DOMAIN + canonical, sig_bytes):
        return False, "Ed25519 index signature verification failed"
    return True, "OK"


def compute_index_delta(
    index_obj: Dict[str, Any],
    since_revision: int,
    signing_seed: Optional[bytes] = None,
) -> Dict[str, Any]:
    if since_revision < 0:
        raise ValueError("since_revision must be >= 0")
    current_rev = int(index_obj.get("revision", 0))
    packages = index_obj.get("packages", {})
    added: List[Dict[str, Any]] = []
    for pkg_name in sorted(packages.keys()):
        ver_map = packages[pkg_name]
        for ver_key in sorted(ver_map.keys()):
            entry = ver_map[ver_key]
            if int(entry.get("revision", 0)) > since_revision:
                added.append(entry)

    removed = [
        item for item in index_obj.get("yanked", [])
        if int(item.get("revision", 0)) > since_revision
    ]
    full_sha = hashlib.sha256(canonical_json_bytes(index_obj)).hexdigest()
    unsigned_delta: Dict[str, Any] = {
        "schema": DELTA_SCHEMA,
        "mode": "delta",
        "base_revision": since_revision,
        "target_revision": current_rev,
        "full_index_sha256": full_sha,
        "added": added,
        "removed": removed,
    }
    if signing_seed is None:
        return unsigned_delta
    pub = ed25519_public_key(signing_seed)
    sig = ed25519_sign(signing_seed, REPO_DELTA_SIGN_DOMAIN + canonical_json_bytes(unsigned_delta))
    return {
        **unsigned_delta,
        "pubkey_hex": pub.hex(),
        "signature_hex": sig.hex(),
    }


def verify_index_delta(trusted_pubkey: bytes, delta_obj: Dict[str, Any]) -> Tuple[bool, str]:
    if delta_obj.get("schema") != DELTA_SCHEMA:
        return False, "Unsupported delta schema"
    if delta_obj.get("pubkey_hex") != trusted_pubkey.hex():
        return False, "Delta pubkey mismatch"
    try:
        sig = bytes.fromhex(str(delta_obj["signature_hex"]))
    except (KeyError, ValueError):
        return False, "Malformed delta signature_hex"
    unsigned = {k: v for k, v in delta_obj.items() if k not in ("pubkey_hex", "signature_hex")}
    if not ed25519_verify(trusted_pubkey, REPO_DELTA_SIGN_DOMAIN + canonical_json_bytes(unsigned), sig):
        return False, "Delta Ed25519 signature verification failed"
    return True, "OK"


def apply_index_delta(local_index: Dict[str, Any], delta_obj: Dict[str, Any]) -> Dict[str, Any]:
    base_rev = int(delta_obj["base_revision"])
    local_rev = int(local_index.get("revision", 0))
    if local_rev != base_rev:
        raise RepoError(
            f"Delta base_revision {base_rev} does not match local revision {local_rev}"
        )
    updated = json.loads(json.dumps(local_index))
    packages = updated.setdefault("packages", {})
    for entry in delta_obj.get("added", []):
        name = validate_pkg_name(str(entry["name"]))
        ver = str(SemVer.parse(str(entry["version"])))
        packages.setdefault(name, {})[ver] = entry

    yanked = updated.setdefault("yanked", [])
    for item in delta_obj.get("removed", []):
        name = str(item.get("name", ""))
        ver = str(item.get("version", ""))
        if name in packages and ver in packages[name]:
            del packages[name][ver]
            if not packages[name]:
                del packages[name]
        yanked.append(item)

    updated["revision"] = int(delta_obj["target_revision"])
    actual_sha = hashlib.sha256(canonical_json_bytes(updated)).hexdigest()
    if actual_sha != delta_obj.get("full_index_sha256"):
        raise DigestMismatchError(
            f"Post-delta index SHA-256 mismatch: expected {delta_obj.get('full_index_sha256')}, got {actual_sha}"
        )
    return updated


class PackageRepoStore:
    """Manages on-disk signed package repository state, `.wapp` bundles, and deltas."""

    def __init__(self, repo_dir: pathlib.Path, seed: Optional[bytes] = None) -> None:
        self.repo_dir = repo_dir.resolve()
        self.keys_dir = self.repo_dir / "keys"
        self.packages_dir = self.repo_dir / "packages"
        self.index_path = self.repo_dir / "index.json"
        self.sig_path = self.repo_dir / "index.sig"
        self._lock = threading.RLock()
        self._seed_override = seed

    def _seed_file(self) -> pathlib.Path:
        return self.keys_dir / "repo_signing.seed"

    def _load_or_create_seed(self, seed_override: Optional[bytes] = None) -> bytes:
        if seed_override is not None:
            if len(seed_override) != 32:
                raise ValueError("Signing seed must be 32 bytes")
            return seed_override
        if self._seed_override is not None:
            return self._seed_override
        seed_path = self._seed_file()
        if seed_path.is_file():
            raw = seed_path.read_text(encoding="utf-8").strip()
            seed = bytes.fromhex(raw)
            if len(seed) != 32:
                raise ValueError("Corrupt repo_signing.seed length")
            return seed
        return secrets.token_bytes(32)

    @property
    def signing_seed(self) -> bytes:
        return self._load_or_create_seed()

    @property
    def public_key(self) -> bytes:
        return ed25519_public_key(self.signing_seed)

    def init_repo(self, seed: Optional[bytes] = None) -> Dict[str, Any]:
        with self._lock:
            self.repo_dir.mkdir(parents=True, exist_ok=True)
            self.keys_dir.mkdir(parents=True, exist_ok=True)
            self.packages_dir.mkdir(parents=True, exist_ok=True)

            chosen_seed = self._load_or_create_seed(seed)
            pub = ed25519_public_key(chosen_seed)
            self._seed_file().write_text(chosen_seed.hex() + "\n", encoding="utf-8", newline="\n")
            (self.keys_dir / "repo_signing.pub").write_text(pub.hex() + "\n", encoding="utf-8", newline="\n")

            if self.index_path.is_file() and self.sig_path.is_file():
                return self.load_index()

            index_obj: Dict[str, Any] = {
                "schema": INDEX_SCHEMA,
                "repo_name": self.repo_dir.name,
                "revision": 0,
                "backends": list(VALID_BACKENDS),
                "pubkey_hex": pub.hex(),
                "packages": {},
                "yanked": [],
            }
            self._write_signed_index(index_obj, chosen_seed)
            return index_obj

    def _write_signed_index(self, index_obj: Dict[str, Any], seed: bytes) -> None:
        sig_obj = sign_repo_index(seed, index_obj)
        self.index_path.write_text(
            json.dumps(index_obj, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
            newline="\n",
        )
        self.sig_path.write_text(
            json.dumps(sig_obj, indent=2, sort_keys=True) + "\n",
            encoding="utf-8",
            newline="\n",
        )

    def load_index(self) -> Dict[str, Any]:
        with self._lock:
            if not self.index_path.is_file():
                raise RepoError(f"Repository not initialized at {self.repo_dir}")
            return json.loads(self.index_path.read_text(encoding="utf-8"))

    def load_sig(self) -> Dict[str, Any]:
        with self._lock:
            if not self.sig_path.is_file():
                raise RepoError(f"Repository signature missing at {self.sig_path}")
            return json.loads(self.sig_path.read_text(encoding="utf-8"))

    def publish_package(
        self,
        name: str,
        version: str,
        backend: str = "wapp",
        payload: Optional[bytes] = None,
        wapp_bytes: Optional[bytes] = None,
        depends: Sequence[Any] = (),
        conflicts: Sequence[Any] = (),
        arch: str = "x86_64",
        dev_id: str = "repo.wmos.official",
        description: str = "",
        runtime: str = "elf",
    ) -> PackageCandidate:
        clean_name = validate_pkg_name(name)
        semver = SemVer.parse(version)
        clean_ver = str(semver)
        clean_backend = validate_backend(backend)
        if arch not in VALID_ARCHES:
            raise ValueError(f"Unsupported arch {arch!r}; expected one of {VALID_ARCHES}")

        parsed_deps = [parse_dep_spec(d) for d in depends]
        parsed_conflicts = [parse_dep_spec(c) for c in conflicts]

        with self._lock:
            if not self.index_path.is_file():
                self.init_repo()
            seed = self.signing_seed
            index_obj = self.load_index()

            if wapp_bytes is None:
                body = payload if payload is not None else (
                    f"WMOS-PKG name={clean_name} version={clean_ver} backend={clean_backend}\n".encode("utf-8")
                )
                wapp_bytes = build_wapp_package(
                    name=clean_name,
                    version=clean_ver,
                    backend=clean_backend,
                    payload=body,
                    signing_seed=seed,
                    dev_id=dev_id,
                    runtime=runtime,
                )

            pkg_dir = self.packages_dir / clean_name
            pkg_dir.mkdir(parents=True, exist_ok=True)
            pkg_file = pkg_dir / f"{clean_ver}.wapp"
            pkg_file.write_bytes(wapp_bytes)

            sha256_hex = hashlib.sha256(wapp_bytes).hexdigest()
            new_rev = int(index_obj.get("revision", 0)) + 1
            entry_dict: Dict[str, Any] = {
                "name": clean_name,
                "version": clean_ver,
                "backend": clean_backend,
                "arch": arch,
                "sha256": sha256_hex,
                "size_bytes": len(wapp_bytes),
                "dev_id": dev_id,
                "depends": [{"name": n, "constraint": str(r)} for n, r in parsed_deps],
                "conflicts": [{"name": n, "constraint": str(r)} for n, r in parsed_conflicts],
                "download_path": f"/v1/repo/pkg/{clean_name}/{clean_ver}.wapp",
                "description": description or f"{clean_backend} package {clean_name} {clean_ver}",
                "revision": new_rev,
                "published_at_utc": _utc_now_iso(),
            }
            index_obj.setdefault("packages", {}).setdefault(clean_name, {})[clean_ver] = entry_dict
            index_obj["revision"] = new_rev
            self._write_signed_index(index_obj, seed)
            return PackageCandidate.from_dict(entry_dict)

    def read_package_bytes(self, name: str, version: str) -> Optional[bytes]:
        if not SAFE_PKG_NAME.match(name):
            return None
        try:
            clean_ver = str(SemVer.parse(version))
        except ValueError:
            return None
        candidate = (self.packages_dir / name / f"{clean_ver}.wapp").resolve()
        expected_parent = (self.packages_dir / name).resolve()
        if candidate.parent != expected_parent or expected_parent.parent != self.packages_dir.resolve():
            return None
        if not candidate.is_file():
            return None
        return candidate.read_bytes()

    def build_delta_response(self, since_revision: int) -> Dict[str, Any]:
        with self._lock:
            index_obj = self.load_index()
            return compute_index_delta(index_obj, since_revision, self.signing_seed)


# ---------------------------------------------------------------------------
# HTTP Server & Client Sync Helpers
# ---------------------------------------------------------------------------

def make_repo_handler(store: PackageRepoStore, quiet: bool = False):
    class PkgRepoHandler(BaseHTTPRequestHandler):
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
            query = urllib.parse.parse_qs(parsed.query)

            if path == "/v1/repo/health":
                idx = store.load_index()
                pkg_count = sum(len(v) for v in idx.get("packages", {}).values())
                self._send_json(200, {
                    "ok": True,
                    "service": "wmos-pkg-repo",
                    "revision": idx.get("revision", 0),
                    "packages_count": pkg_count,
                    "backends": list(VALID_BACKENDS),
                    "pubkey_hex": store.public_key.hex(),
                })
                return

            if path == "/v1/repo/index.json":
                if "since" in query:
                    try:
                        since_rev = int(query["since"][0])
                        delta = store.build_delta_response(since_rev)
                    except (ValueError, IndexError) as exc:
                        self._send_json(400, {"error": f"Invalid since parameter: {exc}"})
                        return
                    self._send_json(200, delta)
                    return
                self._send_json(200, store.load_index())
                return

            if path == "/v1/repo/index.sig":
                self._send_json(200, store.load_sig())
                return

            if path == "/v1/repo/delta.json":
                try:
                    since_rev = int(query.get("since", ["0"])[0])
                    delta = store.build_delta_response(since_rev)
                except ValueError as exc:
                    self._send_json(400, {"error": f"Invalid since parameter: {exc}"})
                    return
                self._send_json(200, delta)
                return

            if path.startswith("/v1/repo/pkg/") and path.endswith(".wapp"):
                rel = path[len("/v1/repo/pkg/") : -len(".wapp")]
                parts = rel.split("/")
                if len(parts) != 2:
                    self._send_json(400, {"error": "Invalid package path"})
                    return
                pkg_name, pkg_ver = parts
                if not SAFE_PKG_NAME.match(pkg_name):
                    self._send_json(400, {"error": "Invalid package name"})
                    return
                data = store.read_package_bytes(pkg_name, pkg_ver)
                if data is None:
                    self._send_json(404, {"error": "Package artifact not found"})
                    return
                self._send_bytes(200, "application/octet-stream", data)
                return

            self._send_json(404, {"error": "Endpoint not found"})

        def log_message(self, fmt: str, *args: Any) -> None:
            if not quiet:
                print(f"[wmos-pkg-repo] {self.address_string()} - {fmt % args}", flush=True)

    return PkgRepoHandler


def _http_get(url: str, timeout: float = 10.0) -> Tuple[int, bytes]:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    req = urllib.request.Request(url, method="GET")
    try:
        with opener.open(req, timeout=timeout) as resp:
            return int(resp.status), resp.read()
    except urllib.error.HTTPError as err:
        return int(err.code), err.read()


def fetch_json(base_url: str, path: str) -> Tuple[int, Dict[str, Any]]:
    status, raw = _http_get(base_url.rstrip("/") + path)
    return status, json.loads(raw.decode("utf-8"))


def fetch_bytes(base_url: str, path: str) -> Tuple[int, bytes]:
    return _http_get(base_url.rstrip("/") + path)


def sync_repo_index(
    base_url: str,
    trusted_pubkey: bytes,
    local_index: Optional[Dict[str, Any]] = None,
) -> Dict[str, Any]:
    """
    Fetches and verifies the remote repository index. Uses incremental delta sync
    (`/v1/repo/index.json?since=<rev>`) when `local_index` is supplied.
    """
    if local_index is not None and "revision" in local_index:
        since_rev = int(local_index["revision"])
        st, delta = fetch_json(base_url, f"/v1/repo/index.json?since={since_rev}")
        if st != 200:
            raise RepoError(f"Delta sync HTTP error {st}")
        ok, msg = verify_index_delta(trusted_pubkey, delta)
        if not ok:
            raise SignatureError(msg)
        return apply_index_delta(local_index, delta)

    st_idx, index_obj = fetch_json(base_url, "/v1/repo/index.json")
    if st_idx != 200:
        raise RepoError(f"Failed to fetch index.json (HTTP {st_idx})")
    st_sig, sig_obj = fetch_json(base_url, "/v1/repo/index.sig")
    if st_sig != 200:
        raise RepoError(f"Failed to fetch index.sig (HTTP {st_sig})")
    ok, msg = verify_repo_index(trusted_pubkey, index_obj, sig_obj)
    if not ok:
        raise SignatureError(msg)
    return index_obj


def download_and_verify_package(
    base_url: str,
    pkg: PackageCandidate,
    trusted_pubkey: bytes,
) -> bytes:
    st, raw = fetch_bytes(base_url, pkg.download_path)
    if st != 200:
        raise PackageNotFoundError(f"Failed to download {pkg.name}=={pkg.version} (HTTP {st})")
    actual_sha = hashlib.sha256(raw).hexdigest()
    if actual_sha != pkg.sha256:
        raise DigestMismatchError(
            f"SHA-256 mismatch for {pkg.name}=={pkg.version}: expected {pkg.sha256}, got {actual_sha}"
        )
    ok, msg, meta = verify_wapp_package(trusted_pubkey, raw)
    if not ok or meta is None:
        raise SignatureError(f"Package signature verification failed: {msg}")
    if meta.get("id") != pkg.name or meta.get("version") != pkg.version:
        raise SignatureError("Signed .wapp manifest metadata does not match index entry")
    return raw


# ---------------------------------------------------------------------------
# End-to-End Self-Test
# ---------------------------------------------------------------------------

def run_self_test() -> bool:
    # 1. RFC 8032 §7.1 Ed25519 Test Vector 1
    sk1 = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pk1_exp = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    sig1_exp = bytes.fromhex(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    )
    assert ed25519_public_key(sk1) == pk1_exp, "RFC 8032 TV1 pubkey mismatch"
    assert ed25519_sign(sk1, b"") == sig1_exp, "RFC 8032 TV1 sign mismatch"
    assert ed25519_verify(pk1_exp, b"", sig1_exp), "RFC 8032 TV1 verify failed"

    with tempfile.TemporaryDirectory() as td:
        repo_dir = pathlib.Path(td) / "repo"
        store = PackageRepoStore(repo_dir, seed=DEFAULT_REPO_SEED)
        store.init_repo(seed=DEFAULT_REPO_SEED)
        pubkey = store.public_key

        # 2. Publish multi-backend diamond DAG with SemVer ranges requiring backtracking
        store.publish_package("libc-musl", "1.2.4", backend="apt", payload=b"MUSL-1.2.4")
        store.publish_package("libc-musl", "2.0.0", backend="apt", payload=b"MUSL-2.0.0")
        store.publish_package(
            "zlib", "1.3.1", backend="brew", depends=["libc-musl>=1.2.0,<2.0.0"], payload=b"ZLIB-1.3.1"
        )
        store.publish_package(
            "sqlite3",
            "3.47.2",
            backend="apt",
            depends=["libc-musl>=1.2.0,<2.0.0", "zlib^1.3.0"],
            payload=b"SQLITE3-3.47.2",
        )
        store.publish_package(
            "sqlite3",
            "3.48.0",
            backend="apt",
            depends=["libc-musl>=2.0.0"],
            payload=b"SQLITE3-3.48.0",
        )
        store.publish_package(
            "wmos-notes",
            "1.0.0",
            backend="wapp",
            depends=["sqlite3>=3.47.0", "zlib~1.3.0"],
            payload=b"WMOS-NOTES-1.0.0",
        )

        # 3. Verify Ed25519 index signature & tamper rejection
        idx = store.load_index()
        sig = store.load_sig()
        ok_idx, msg_idx = verify_repo_index(pubkey, idx, sig)
        assert ok_idx, f"Repo index verification failed: {msg_idx}"

        tampered_idx = json.loads(json.dumps(idx))
        tampered_idx["revision"] = 999
        ok_tamper_idx, _ = verify_repo_index(pubkey, tampered_idx, sig)
        assert not ok_tamper_idx, "Tampered index.json was accepted"

        tampered_sig = dict(sig)
        tampered_sig["signature_hex"] = "00" * 64
        ok_tamper_sig, _ = verify_repo_index(pubkey, idx, tampered_sig)
        assert not ok_tamper_sig, "Tampered index.sig was accepted"

        # 4. Transitive dependency topological sort + SemVer backtracking
        # sqlite3 3.48.0 requires libc-musl>=2.0.0, while zlib requires libc-musl<2.0.0.
        # Resolver must backtrack to sqlite3 3.47.2 + libc-musl 1.2.4!
        plan = resolve_install_plan(idx, ["wmos-notes^1.0.0"])
        names_order = [p.name for p in plan.ordered_packages]
        ver_map = {p.name: p.version for p in plan.ordered_packages}
        assert ver_map == {
            "libc-musl": "1.2.4",
            "zlib": "1.3.1",
            "sqlite3": "3.47.2",
            "wmos-notes": "1.0.0",
        }, f"Unexpected resolved versions: {ver_map}"
        assert set(plan.backends_used) == {"apt", "brew", "wapp"}
        assert names_order.index("libc-musl") < names_order.index("zlib")
        assert names_order.index("zlib") < names_order.index("sqlite3")
        assert names_order.index("sqlite3") < names_order.index("wmos-notes")

        # 5. Version conflict rejection
        conflict_idx = {
            "schema": INDEX_SCHEMA,
            "revision": 1,
            "packages": {
                "app-a": {"1.0.0": {"name": "app-a", "version": "1.0.0", "backend": "wapp", "sha256": "a" * 64, "depends": ["core>=2.0.0"]}},
                "app-b": {"1.0.0": {"name": "app-b", "version": "1.0.0", "backend": "brew", "sha256": "b" * 64, "depends": ["core<2.0.0"]}},
                "core": {
                    "1.5.0": {"name": "core", "version": "1.5.0", "backend": "apt", "sha256": "c" * 64, "depends": []},
                    "2.1.0": {"name": "core", "version": "2.1.0", "backend": "apt", "sha256": "d" * 64, "depends": []},
                },
            },
        }
        try:
            resolve_install_plan(conflict_idx, ["app-a", "app-b"])
            raise AssertionError("Expected VersionConflictError was not raised")
        except VersionConflictError:
            pass

        # Explicit mutual conflict rejection
        mutual_conflict_idx = {
            "schema": INDEX_SCHEMA,
            "revision": 1,
            "packages": {
                "foo": {"1.0.0": {"name": "foo", "version": "1.0.0", "backend": "apt", "sha256": "a" * 64, "conflicts": ["bar>=1.0.0"]}},
                "bar": {"1.2.0": {"name": "bar", "version": "1.2.0", "backend": "brew", "sha256": "b" * 64}},
            },
        }
        try:
            resolve_install_plan(mutual_conflict_idx, ["foo", "bar"])
            raise AssertionError("Expected PackageConflictError was not raised")
        except PackageConflictError:
            pass

        # 6. Circular dependency rejection (3-node cycle X -> Y -> Z -> X)
        cycle_idx = {
            "schema": INDEX_SCHEMA,
            "revision": 1,
            "packages": {
                "pkg-x": {"1.0.0": {"name": "pkg-x", "version": "1.0.0", "backend": "wapp", "sha256": "1" * 64, "depends": ["pkg-y"]}},
                "pkg-y": {"1.0.0": {"name": "pkg-y", "version": "1.0.0", "backend": "brew", "sha256": "2" * 64, "depends": ["pkg-z"]}},
                "pkg-z": {"1.0.0": {"name": "pkg-z", "version": "1.0.0", "backend": "apt", "sha256": "3" * 64, "depends": ["pkg-x"]}},
            },
        }
        try:
            resolve_install_plan(cycle_idx, ["pkg-x"])
            raise AssertionError("Expected CircularDependencyError was not raised")
        except CircularDependencyError as exc:
            assert len(exc.cycle) >= 3, f"Unexpected cycle detail: {exc.cycle}"

        # 7. Live loopback HTTP fetch + incremental delta sync + tamper checks
        server = ThreadingHTTPServer(("127.0.0.1", 0), make_repo_handler(store, quiet=True))
        port = server.server_address[1]
        base_url = f"http://127.0.0.1:{port}"
        srv_thread = threading.Thread(target=server.serve_forever, daemon=True)
        srv_thread.start()

        try:
            st_h, health = fetch_json(base_url, "/v1/repo/health")
            assert st_h == 200 and health["ok"] is True

            # Full initial sync
            synced_idx = sync_repo_index(base_url, pubkey)
            assert synced_idx["revision"] == idx["revision"]

            # Publish new package at rev+1 and verify incremental delta sync
            new_pkg = store.publish_package(
                "jq", "1.7.1", backend="brew", depends=["libc-musl>=1.2.0"], payload=b"JQ-1.7.1"
            )
            delta_synced = sync_repo_index(base_url, pubkey, local_index=synced_idx)
            assert delta_synced["revision"] == new_pkg.revision
            assert "jq" in delta_synced["packages"] and "1.7.1" in delta_synced["packages"]["jq"]

            # Verify /v1/repo/index.json + /v1/repo/index.sig + /v1/repo/pkg/<name>/<ver>.wapp
            plan_dl = resolve_install_plan(delta_synced, ["wmos-notes", "jq"])
            for cand in plan_dl.ordered_packages:
                raw_wapp = download_and_verify_package(base_url, cand, pubkey)
                assert hashlib.sha256(raw_wapp).hexdigest() == cand.sha256

            # Tamper detection on downloaded .wapp
            target_cand = plan_dl.ordered_packages[0]
            raw_good = download_and_verify_package(base_url, target_cand, pubkey)
            bad_wapp = bytearray(raw_good)
            bad_wapp[-1] ^= 0xFF
            ok_bad, _, _ = verify_wapp_package(pubkey, bytes(bad_wapp))
            assert not ok_bad, "Tampered .wapp package passed Ed25519 verification"

            # Wrong key rejection
            wrong_pub = ed25519_public_key(b"\x42" * 32)
            ok_wrong, _ = verify_repo_index(wrong_pub, delta_synced, store.load_sig())
            assert not ok_wrong, "Index verified under wrong public key"

            # Path traversal / 404 guards
            st_trav, _ = fetch_bytes(base_url, "/v1/repo/pkg/../index.json")
            assert st_trav in (400, 404), f"Unexpected status on traversal: {st_trav}"
            st_404, _ = fetch_bytes(base_url, "/v1/repo/pkg/missing-pkg/1.0.0.wapp")
            assert st_404 == 404, f"Expected 404, got {st_404}"
        finally:
            server.shutdown()
            server.server_close()
            srv_thread.join(timeout=5.0)

    print("WMOS_PKG_REPO_SELFTEST_PASS", flush=True)
    return True


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------

def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WMOS Signed Online Package Repository Server & Unified Dependency Resolver"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run Ed25519, dependency solver, delta sync, and loopback HTTP self-tests",
    )
    sub = parser.add_subparsers(dest="command")

    p_init = sub.add_parser("init", help="Initialize a signed WMOS package repository directory")
    p_init.add_argument("--repo", default="./wmos-pkg-repo", help="Repository directory")
    p_init.add_argument("--seed-hex", default=None, help="Optional 32-byte hex Ed25519 seed")

    p_pub = sub.add_parser("publish", help="Build, sign, and publish a package into the repository")
    p_pub.add_argument("--repo", default="./wmos-pkg-repo", help="Repository directory")
    p_pub.add_argument("--name", required=True, help="Package name")
    p_pub.add_argument("--version", required=True, help="Semantic version (e.g. 1.2.3)")
    p_pub.add_argument("--backend", choices=VALID_BACKENDS, default="wapp", help="Backend type")
    p_pub.add_argument("--arch", choices=VALID_ARCHES, default="x86_64", help="Target architecture")
    p_pub.add_argument("--payload", default=None, help="Optional binary payload file to pack into .wapp")
    p_pub.add_argument("--depends", action="append", default=[], help="Dependency spec (repeatable)")
    p_pub.add_argument("--conflicts", action="append", default=[], help="Conflict spec (repeatable)")
    p_pub.add_argument("--dev-id", default="repo.wmos.official", help="Developer/publisher ID")
    p_pub.add_argument("--description", default="", help="Package summary")

    p_res = sub.add_parser("resolve", help="Resolve transitive dependencies for target package(s)")
    p_res.add_argument("pkgs", nargs="+", metavar="pkg", help="Target package spec(s)")
    p_res.add_argument("--repo", default="./wmos-pkg-repo", help="Local repository directory")
    p_res.add_argument("--url", default=None, help="Remote repository base URL (overrides --repo)")
    p_res.add_argument("--pubkey-hex", default=None, help="Trusted Ed25519 pubkey hex for --url")
    p_res.add_argument("--installed", action="append", default=[], help="Installed pkg=ver (repeatable)")

    p_srv = sub.add_parser("serve", help="Start the signed online package repository HTTP server")
    p_srv.add_argument("--repo", default="./wmos-pkg-repo", help="Repository directory")
    p_srv.add_argument("--host", default="127.0.0.1", help="Bind address (default: 127.0.0.1)")
    p_srv.add_argument("--port", type=int, default=18098, help="Listen port (default: 18098)")

    return parser


def main(argv: Optional[List[str]] = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.command == "init":
        seed = bytes.fromhex(args.seed_hex) if args.seed_hex else None
        store = PackageRepoStore(pathlib.Path(args.repo))
        idx = store.init_repo(seed=seed)
        print(
            json.dumps(
                {
                    "ok": True,
                    "repo": str(store.repo_dir),
                    "revision": idx["revision"],
                    "pubkey_hex": idx["pubkey_hex"],
                },
                indent=2,
            )
        )
        return 0

    if args.command == "publish":
        store = PackageRepoStore(pathlib.Path(args.repo))
        payload_bytes = pathlib.Path(args.payload).read_bytes() if args.payload else None
        entry = store.publish_package(
            name=args.name,
            version=args.version,
            backend=args.backend,
            payload=payload_bytes,
            depends=args.depends,
            conflicts=args.conflicts,
            arch=args.arch,
            dev_id=args.dev_id,
            description=args.description,
        )
        print(json.dumps(entry.to_dict(), indent=2))
        return 0

    if args.command == "resolve":
        installed_map: Dict[str, str] = {}
        for item in args.installed:
            if "=" not in item:
                print(f"Error: --installed expects name=ver, got {item!r}", file=sys.stderr)
                return 2
            k, v = item.split("=", 1)
            installed_map[k.strip()] = v.strip()

        if args.url:
            if not args.pubkey_hex:
                print("Error: --pubkey-hex is required with --url", file=sys.stderr)
                return 2
            index_obj = sync_repo_index(args.url, bytes.fromhex(args.pubkey_hex))
        else:
            store = PackageRepoStore(pathlib.Path(args.repo))
            index_obj = store.load_index()
            sig_obj = store.load_sig()
            ok, msg = verify_repo_index(store.public_key, index_obj, sig_obj)
            if not ok:
                print(f"Error: {msg}", file=sys.stderr)
                return 1

        plan = resolve_install_plan(index_obj, args.pkgs, installed=installed_map)
        print(json.dumps(plan.to_dict(), indent=2))
        return 0

    if args.command == "serve":
        store = PackageRepoStore(pathlib.Path(args.repo))
        if not store.index_path.is_file():
            store.init_repo()
        srv = ThreadingHTTPServer((args.host, args.port), make_repo_handler(store))
        print(
            f"WMOS Package Repo serving http://{args.host}:{args.port} "
            f"(repo={store.repo_dir}, pubkey={store.public_key.hex()[:16]}...)",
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
