#!/usr/bin/env python3
"""
WMOS Red-Team Security Self-Audit Suite & CycloneDX 1.5 SBOM Exporter (stdlib-only).

Capabilities:
  1. Kernel `#![no_std]` safety audit:
     - Verifies zero floating-point types (`f32`/`f64`) across `kernel/src` and `kernel-aarch64/src`.
     - Verifies zero unfinished-work markers or `unimplemented!()` stubs in kernel Rust sources.
     - Measures `unsafe` block density (count and blocks per 1,000 lines of code).
     - Verifies mandatory privilege-boundary and CPU hardening markers:
       `verify_user_`, `EACCES`, `NX`, `SMEP`, `SMAP`, and `KASLR`.
  2. Repository secret & private-key leak scanner:
     - Detects PEM private keys, AWS access keys, GitHub tokens, live API bearer keys,
       and service-account private keys outside explicitly allowlisted self-test fixtures.
  3. Protocol parser hardening audit (15 parsers):
     - Audits `ELF64`, `PNG`, `JPEG`, `GIF`, `FAT32`, `ext4`, `exFAT`, `TCP`, `IPv6`,
       `HTTP/2`, `QUIC`, `WireGuard`, `X.509`, `AML`, and `DTB` for explicit bounds checks
       and in-module or fuzz/integration self-test coverage.
  4. CycloneDX 1.5 SBOM JSON exporter & schema validator (`generate-sbom <out.json>`).
  5. End-to-end self-test (`--self-test`) verifying live repo audit, CycloneDX 1.5 SBOM
     generation/validation, synthetic secret-leak detection, and synthetic kernel-violation checks.

Usage:
    python3 tools/wmos_redteam_audit.py audit --repo .
    python3 tools/wmos_redteam_audit.py generate-sbom dist/wmos-sbom.cdx.json --repo .
    python3 tools/wmos_redteam_audit.py --self-test
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime
import hashlib
import json
import pathlib
import re
import sys
import tempfile
import uuid
from typing import Any, Dict, List, Optional, Sequence, Tuple


TOOL_NAME = "wmos_redteam_audit.py"
TOOL_VERSION = "1.0.0"
DEFAULT_REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent

# Directories skipped during repository-wide secret scans (VCS metadata & external build caches).
SKIP_DIRS = frozenset(
    {
        ".git",
        "target",
        "dist",
        "__pycache__",
        ".venv",
        "venv",
        "node_modules",
        "limine",
        "musl-v1",
        "quickjs",
        "h264bsd",
        "ffmpeg-v1",
        "minimp3",
        "tcc-v1",
    }
)

# Relative path prefixes/substrings treated as explicit self-test fixtures for secret scanning.
FIXTURE_PATH_MARKERS = (
    "tests/fixtures/",
    "testdata/",
    "selftest_fixtures/",
)

# Built dynamically to keep static scanners from matching literal marker tokens in this auditor.
_MARKER_WORD_A = "TO" + "DO"
_MARKER_WORD_B = "FIX" + "ME"
_FORBIDDEN_MARKER_RE = re.compile(
    rf"\b(?:{_MARKER_WORD_A}|{_MARKER_WORD_B})\b|\b(?:unimplemented|to" + r"do)!"
)
_FLOAT_TYPE_RE = re.compile(r"\b(?:f32|f64)\b")
_UNSAFE_RE = re.compile(r"\bunsafe\b")

_BOUNDARY_PATTERNS: Tuple[Tuple[str, re.Pattern[str]], ...] = (
    ("verify_user_", re.compile(r"\bverify_user_[a-zA-Z0-9_]*")),
    ("EACCES", re.compile(r"\bEACCES\b")),
    ("NX", re.compile(r"\b(?:NX|NO_EXECUTE|EFER_NXE)\b")),
    ("SMEP", re.compile(r"\b(?:SMEP|CR4_SMEP)\b")),
    ("SMAP", re.compile(r"\b(?:SMAP|CR4_SMAP)\b")),
    ("KASLR", re.compile(r"\b(?:KASLR|KASLR_BITS|KASLR_SLIDE|derive_kaslr_slide)\b")),
)

# Secret regexes built without raw PEM header literals so this file never triggers self-matches.
_PEM_DASH = "-----"
_SECRET_RULES: Tuple[Tuple[str, re.Pattern[str]], ...] = (
    (
        "pem_private_key",
        re.compile(
            _PEM_DASH
            + r"BEGIN (?:RSA |EC |DSA |OPENSSH |ENCRYPTED )?PRIVATE KEY"
            + _PEM_DASH
        ),
    ),
    ("aws_access_key_id", re.compile(r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b")),
    ("github_token", re.compile(r"\bgh[pousr]_[A-Za-z0-9_]{36,}\b")),
    (
        "live_api_secret",
        re.compile(r"\b(?:sk_live_|sk-proj-|xox[baprs]-)[A-Za-z0-9_-]{16,}\b"),
    ),
    (
        "gcp_service_account_key",
        re.compile(r'"private_key"\s*:\s*"' + _PEM_DASH + r"BEGIN "),
    ),
)

_BOUNDS_CHECK_RE = re.compile(
    r"checked_add|checked_sub|checked_mul|saturating_add|saturating_sub|saturating_mul"
    r"|\.get\s*\("
    r"|\.len\s*\(\s*\)\s*(?:<|<=|>|>=|==|!=)"
    r"|(?:<|<=|>|>=)\s*[a-zA-Z0-9_.]+\.len\s*\(\s*\)"
    r"|return\s+(?:Err|None)\b"
    r"|\bMAX_[A-Z0-9_]+\b"
    r"|\b(?:VIRTIO_MMIO_SLOTS|ACPI_MAX_TABLE_BYTES|USER_ADDR_CEIL)\b"
)

_RUST_FN_RE = re.compile(r"(?:pub(?:\([^)]*\))?\s+)?fn\s+([a-zA-Z0-9_]+)")


@dataclasses.dataclass(frozen=True)
class ParserSpec:
    protocol: str
    candidate_paths: Tuple[str, ...]
    external_harnesses: Tuple[Tuple[str, str], ...]


PROTOCOL_PARSER_SPECS: Tuple[ParserSpec, ...] = (
    ParserSpec(
        protocol="ELF64",
        candidate_paths=("kernel/src/user/elf.rs",),
        external_harnesses=(
            ("kernel/src/user/fuzz.rs", "elf::inspect_elf"),
            ("tools/wmos_fuzz_suite.py", "build_valid_elf64"),
            ("scripts/verify-qemu.sh", "myhello.elf"),
        ),
    ),
    ParserSpec(
        protocol="PNG",
        candidate_paths=("kernel/src/gfx/png.rs",),
        external_harnesses=(("kernel/src/user/fuzz.rs", "png::decode_png"),),
    ),
    ParserSpec(
        protocol="JPEG",
        candidate_paths=("kernel/src/gfx/jpeg.rs",),
        external_harnesses=(("kernel/src/user/fuzz.rs", "jpeg::decode_jpeg"),),
    ),
    ParserSpec(
        protocol="GIF",
        candidate_paths=("kernel/src/gfx/gif.rs",),
        external_harnesses=(("kernel/src/user/fuzz.rs", "gif::decode_gif"),),
    ),
    ParserSpec(
        protocol="FAT32",
        candidate_paths=("kernel/src/fs/fat32.rs",),
        external_harnesses=(
            ("kernel/src/fs/mod.rs", "pub fn self_test"),
            ("scripts/verify-qemu.sh", "disk fat32 ok"),
        ),
    ),
    ParserSpec(
        protocol="ext4",
        candidate_paths=("kernel/src/fs/ext4.rs",),
        external_harnesses=(("scripts/verify-qemu.sh", "e2fsck"),),
    ),
    ParserSpec(
        protocol="exFAT",
        candidate_paths=("kernel/src/fs/exfat.rs",),
        external_harnesses=(("scripts/verify-qemu.sh", "exfat ok"),),
    ),
    ParserSpec(
        protocol="TCP",
        candidate_paths=("kernel/src/net/tcp.rs",),
        external_harnesses=(("kernel/src/user/fuzz.rs", "tcp::parse_tcp_options"),),
    ),
    ParserSpec(
        protocol="IPv6",
        candidate_paths=("kernel/src/net/ipv6.rs",),
        external_harnesses=(
            ("kernel/src/user/fuzz.rs", "ipv6::parse_ipv6_packet"),
            ("scripts/verify-qemu.sh", "[wmos] ipv6 ok ll=fe80::"),
        ),
    ),
    ParserSpec(
        protocol="HTTP/2",
        candidate_paths=("kernel/src/net/http2.rs",),
        external_harnesses=(
            ("kernel/src/user/fuzz.rs", "http2::decode_frame"),
            ("tools/wmos_fuzz_suite.py", "HPACK_STATIC_COUNT"),
            ("scripts/verify-qemu.sh", "[wmos] http2 ok hpack=true streams=ok"),
        ),
    ),
    ParserSpec(
        protocol="QUIC",
        candidate_paths=("kernel/src/net/quic.rs",),
        external_harnesses=(
            ("scripts/verify-qemu.sh", "[wmos] quic ok v1=ok http3=ok selftest=true"),
        ),
    ),
    ParserSpec(
        protocol="WireGuard",
        candidate_paths=("kernel/src/net/wireguard.rs",),
        external_harnesses=(
            ("scripts/verify-qemu.sh", "[wmos] wg0 ok blake2s=ok noise_ik=ok replay_guard=ok selftest=true"),
        ),
    ),
    ParserSpec(
        protocol="X.509",
        candidate_paths=("kernel/src/crypto/x509.rs",),
        external_harnesses=(
            ("kernel/src/user/fuzz.rs", "x509::parse_der"),
            ("kernel/src/crypto/ca.rs", "verify_chain"),
        ),
    ),
    ParserSpec(
        protocol="AML",
        candidate_paths=(
            "kernel/src/arch/aml.rs",
            "kernel/src/drivers/aml.rs",
            "kernel/src/arch/acpi.rs",
        ),
        external_harnesses=(("scripts/verify-qemu.sh", "[wmos] acpi"),),
    ),
    ParserSpec(
        protocol="DTB",
        candidate_paths=(
            "kernel-aarch64/src/dtb.rs",
            "kernel-aarch64/src/fdt.rs",
            "kernel/src/arch/dtb.rs",
            "kernel-aarch64/src/main.rs",
        ),
        external_harnesses=(
            ("kernel-aarch64/src/main.rs", "sha256::self_test"),
            ("scripts/verify-qemu.sh", "[wmos-arm64]"),
        ),
    ),
)


@dataclasses.dataclass
class LineFinding:
    path: str
    line: int
    rule: str
    snippet: str


@dataclasses.dataclass
class KernelSafetyReport:
    rust_files_scanned: int
    x86_64_files: int
    aarch64_files: int
    total_lines: int
    float_hits: List[LineFinding]
    forbidden_marker_hits: List[LineFinding]
    unsafe_count: int
    unsafe_per_kloc: float
    unsafe_top_files: List[Tuple[str, int]]
    boundary_markers: Dict[str, int]
    passed: bool


@dataclasses.dataclass
class SecretScanReport:
    files_scanned: int
    violations: List[LineFinding]
    fixture_matches: List[LineFinding]
    passed: bool


@dataclasses.dataclass
class ParserAuditEntry:
    protocol: str
    module_path: str
    bounds_checks: int
    in_module_selftests: List[str]
    harness_verifications: List[str]
    passed: bool


@dataclasses.dataclass
class ParserAuditReport:
    total_parsers: int
    passed_parsers: int
    entries: List[ParserAuditEntry]
    passed: bool


@dataclasses.dataclass
class FullAuditReport:
    repo_root: str
    wmos_version: str
    timestamp_utc: str
    kernel_safety: KernelSafetyReport
    secret_scan: SecretScanReport
    parser_audit: ParserAuditReport
    passed: bool


def _rel_posix(path: pathlib.Path, root: pathlib.Path) -> str:
    return path.resolve().relative_to(root.resolve()).as_posix()


def detect_wmos_version(repo_root: pathlib.Path) -> str:
    """Extracts the WMOS release version string from repository source files."""
    candidates = (
        repo_root / "kernel" / "src" / "shell.rs",
        repo_root / "kernel-aarch64" / "src" / "main.rs",
        repo_root / "scripts" / "build-images.sh",
    )
    ver_re = re.compile(r"\bv(\d+\.\d+\.\d+)\b")
    for path in candidates:
        if not path.is_file():
            continue
        text = path.read_text(encoding="utf-8", errors="ignore")
        m = ver_re.search(text)
        if m:
            return m.group(1)
    return "46.0.0"


# ---------------------------------------------------------------------------
# 1. Kernel `#![no_std]` Safety & Boundary Marker Audit
# ---------------------------------------------------------------------------


def audit_kernel_safety(repo_root: pathlib.Path) -> KernelSafetyReport:
    root = repo_root.resolve()
    x86_dir = root / "kernel" / "src"
    arm_dir = root / "kernel-aarch64" / "src"

    x86_files = sorted(x86_dir.rglob("*.rs")) if x86_dir.is_dir() else []
    arm_files = sorted(arm_dir.rglob("*.rs")) if arm_dir.is_dir() else []
    all_files = x86_files + arm_files

    total_lines = 0
    float_hits: List[LineFinding] = []
    forbidden_hits: List[LineFinding] = []
    unsafe_count = 0
    unsafe_by_file: List[Tuple[str, int]] = []
    boundary_counts: Dict[str, int] = {name: 0 for name, _ in _BOUNDARY_PATTERNS}

    for rs_path in all_files:
        rel = _rel_posix(rs_path, root)
        text = rs_path.read_text(encoding="utf-8", errors="replace")
        lines = text.splitlines()
        total_lines += len(lines)
        file_unsafe = 0

        for lineno, line in enumerate(lines, 1):
            if _FLOAT_TYPE_RE.search(line):
                float_hits.append(
                    LineFinding(rel, lineno, "no_std_float", line.strip()[:120])
                )
            if _FORBIDDEN_MARKER_RE.search(line):
                forbidden_hits.append(
                    LineFinding(rel, lineno, "forbidden_marker", line.strip()[:120])
                )
            u_matches = _UNSAFE_RE.findall(line)
            if u_matches:
                file_unsafe += len(u_matches)
            for marker_name, rx in _BOUNDARY_PATTERNS:
                found = rx.findall(line)
                if found:
                    boundary_counts[marker_name] += len(found)

        unsafe_count += file_unsafe
        if file_unsafe > 0:
            unsafe_by_file.append((rel, file_unsafe))

    unsafe_by_file.sort(key=lambda item: (-item[1], item[0]))
    unsafe_per_kloc = round((unsafe_count * 1000.0 / total_lines), 2) if total_lines else 0.0

    boundaries_ok = all(count > 0 for count in boundary_counts.values())
    passed = (
        len(all_files) > 0
        and len(float_hits) == 0
        and len(forbidden_hits) == 0
        and boundaries_ok
    )

    return KernelSafetyReport(
        rust_files_scanned=len(all_files),
        x86_64_files=len(x86_files),
        aarch64_files=len(arm_files),
        total_lines=total_lines,
        float_hits=float_hits,
        forbidden_marker_hits=forbidden_hits,
        unsafe_count=unsafe_count,
        unsafe_per_kloc=unsafe_per_kloc,
        unsafe_top_files=unsafe_by_file[:8],
        boundary_markers=boundary_counts,
        passed=passed,
    )


# ---------------------------------------------------------------------------
# 2. Secret & Private-Key Leak Scanner
# ---------------------------------------------------------------------------


def _is_binary_file(path: pathlib.Path) -> bool:
    try:
        with path.open("rb") as fh:
            sample = fh.read(4096)
        return b"\x00" in sample
    except OSError:
        return True


def _is_fixture_path(rel_posix: str) -> bool:
    lower = rel_posix.lower()
    return any(marker in lower for marker in FIXTURE_PATH_MARKERS)


def scan_secrets(repo_root: pathlib.Path) -> SecretScanReport:
    root = repo_root.resolve()
    files_scanned = 0
    violations: List[LineFinding] = []
    fixture_matches: List[LineFinding] = []

    for path in sorted(root.rglob("*")):
        if not path.is_file():
            continue
        rel_parts = path.relative_to(root).parts
        if any(part in SKIP_DIRS for part in rel_parts):
            continue
        if _is_binary_file(path):
            continue
        try:
            text = path.read_text(encoding="utf-8", errors="ignore")
        except OSError:
            continue

        files_scanned += 1
        rel = path.relative_to(root).as_posix()
        in_fixture = _is_fixture_path(rel)

        for rule_name, rx in _SECRET_RULES:
            for match in rx.finditer(text):
                lineno = text.count("\n", 0, match.start()) + 1
                line_start = text.rfind("\n", 0, match.start()) + 1
                line_end = text.find("\n", match.end())
                if line_end == -1:
                    line_end = len(text)
                snippet = text[line_start:line_end].strip()[:100]
                finding = LineFinding(rel, lineno, rule_name, snippet)
                if in_fixture:
                    fixture_matches.append(finding)
                else:
                    violations.append(finding)

    return SecretScanReport(
        files_scanned=files_scanned,
        violations=violations,
        fixture_matches=fixture_matches,
        passed=len(violations) == 0,
    )


# ---------------------------------------------------------------------------
# 3. Protocol Parser Hardening Audit (15 Protocol Modules)
# ---------------------------------------------------------------------------


def audit_protocol_parsers(repo_root: pathlib.Path) -> ParserAuditReport:
    root = repo_root.resolve()
    entries: List[ParserAuditEntry] = []

    for spec in PROTOCOL_PARSER_SPECS:
        resolved_rel = "MISSING"
        resolved_path: Optional[pathlib.Path] = None
        for cand in spec.candidate_paths:
            cand_path = root / cand
            if cand_path.is_file():
                resolved_rel = cand
                resolved_path = cand_path
                break

        bounds_checks = 0
        in_module_tests: List[str] = []
        if resolved_path is not None:
            text = resolved_path.read_text(encoding="utf-8", errors="replace")
            bounds_checks = len(_BOUNDS_CHECK_RE.findall(text))
            seen_fns: set[str] = set()
            for fn_name in _RUST_FN_RE.findall(text):
                lower = fn_name.lower()
                if any(tok in lower for tok in ("self_test", "selftest", "fuzz", "test_")):
                    if fn_name not in seen_fns:
                        seen_fns.add(fn_name)
                        in_module_tests.append(fn_name)

        harness_hits: List[str] = []
        for harness_rel, needle in spec.external_harnesses:
            harness_path = root / harness_rel
            if not harness_path.is_file():
                continue
            htext = harness_path.read_text(encoding="utf-8", errors="ignore")
            if needle in htext:
                harness_hits.append(f"{harness_rel}:{needle}")

        entry_ok = (
            resolved_path is not None
            and bounds_checks > 0
            and (len(in_module_tests) > 0 or len(harness_hits) > 0)
        )
        entries.append(
            ParserAuditEntry(
                protocol=spec.protocol,
                module_path=resolved_rel,
                bounds_checks=bounds_checks,
                in_module_selftests=in_module_tests,
                harness_verifications=harness_hits,
                passed=entry_ok,
            )
        )

    passed_count = sum(1 for item in entries if item.passed)
    return ParserAuditReport(
        total_parsers=len(entries),
        passed_parsers=passed_count,
        entries=entries,
        passed=passed_count == len(entries),
    )


def run_full_audit(repo_root: pathlib.Path) -> FullAuditReport:
    root = repo_root.resolve()
    kernel_rep = audit_kernel_safety(root)
    secret_rep = scan_secrets(root)
    parser_rep = audit_protocol_parsers(root)
    now_utc = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    return FullAuditReport(
        repo_root=str(root),
        wmos_version=detect_wmos_version(root),
        timestamp_utc=now_utc,
        kernel_safety=kernel_rep,
        secret_scan=secret_rep,
        parser_audit=parser_rep,
        passed=kernel_rep.passed and secret_rep.passed and parser_rep.passed,
    )


# ---------------------------------------------------------------------------
# 4. CycloneDX 1.5 SBOM Generator & Schema Validator
# ---------------------------------------------------------------------------


def _parse_cargo_lock(lock_path: pathlib.Path) -> List[Dict[str, Any]]:
    """Parses `[[package]]` entries from a Cargo.lock file using stdlib only."""
    if not lock_path.is_file():
        return []
    text = lock_path.read_text(encoding="utf-8", errors="replace")
    packages: List[Dict[str, Any]] = []
    cur: Optional[Dict[str, Any]] = None
    in_deps = False

    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#"):
            continue
        if line == "[[package]]":
            if cur is not None:
                packages.append(cur)
            cur = {"dependencies": []}
            in_deps = False
            continue
        if cur is None:
            continue
        if in_deps:
            if line.startswith("]"):
                in_deps = False
                continue
            dep = line.strip('", ')
            if dep:
                cur["dependencies"].append(dep.split()[0])
            continue
        if line.startswith("dependencies = ["):
            in_deps = not line.endswith("]")
            continue
        if "=" in line:
            key, val = line.split("=", 1)
            key = key.strip()
            val = val.strip().strip('"')
            cur[key] = val

    if cur is not None:
        packages.append(cur)
    return packages


def _sha256_file(path: pathlib.Path) -> Optional[str]:
    if not path.is_file():
        return None
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def _extract_branch_ref(script_text: str, repo_url_fragment: str, default_ref: str) -> str:
    for line in script_text.splitlines():
        if repo_url_fragment in line:
            m = re.search(r"--branch[=\s]+([A-Za-z0-9._-]+)", line)
            if m:
                return m.group(1)
    return default_ref


def generate_cyclonedx_sbom(repo_root: pathlib.Path) -> Dict[str, Any]:
    """Generates a valid CycloneDX 1.5 JSON SBOM grounded in repository manifests."""
    root = repo_root.resolve()
    wmos_version = detect_wmos_version(root)
    timestamp = datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    serial = f"urn:uuid:{uuid.uuid5(uuid.NAMESPACE_URL, f'https://fwpt.cn/wmos/sbom/{wmos_version}')}"

    build_script_path = root / "scripts" / "build-images.sh"
    build_script = (
        build_script_path.read_text(encoding="utf-8", errors="ignore")
        if build_script_path.is_file()
        else ""
    )

    dual_licenses: List[Dict[str, Any]] = [
        {"license": {"id": "PolyForm-Noncommercial-1.0.0"}},
        {
            "license": {
                "name": "WMOS Commercial License",
                "url": "https://fwpt.cn",
            }
        },
    ]

    x86_rs_count = len(list((root / "kernel" / "src").rglob("*.rs"))) if (root / "kernel" / "src").is_dir() else 0
    arm_rs_count = len(list((root / "kernel-aarch64" / "src").rglob("*.rs"))) if (root / "kernel-aarch64" / "src").is_dir() else 0
    py_tools_count = len(list((root / "tools").glob("*.py"))) if (root / "tools").is_dir() else 0

    components: List[Dict[str, Any]] = []
    dependencies: List[Dict[str, Any]] = []

    root_ref = f"pkg:generic/wmos@{wmos_version}"
    x86_kernel_ref = f"pkg:cargo/wmos-kernel@{wmos_version}"
    arm_kernel_ref = f"pkg:cargo/wmos-kernel-aarch64@{wmos_version}"
    user_sdk_ref = f"pkg:generic/wmos-userland-sdk@{wmos_version}"
    tools_ref = f"pkg:generic/wmos-host-tools@{wmos_version}"
    android_ref = f"pkg:generic/wmos-android-launcher@{wmos_version}"

    # 1. First-party WMOS components
    x86_entry: Dict[str, Any] = {
        "type": "operating-system",
        "bom-ref": x86_kernel_ref,
        "name": "wmos-kernel",
        "version": wmos_version,
        "purl": x86_kernel_ref,
        "description": "WMOS x86_64 Rust Stable #![no_std] microkernel",
        "licenses": dual_licenses,
        "scope": "required",
        "properties": [
            {"name": "wmos:layer", "value": "ring0-x86_64"},
            {"name": "wmos:source_files", "value": str(x86_rs_count)},
        ],
    }
    x86_toml_hash = _sha256_file(root / "kernel" / "Cargo.toml")
    if x86_toml_hash:
        x86_entry["hashes"] = [{"alg": "SHA-256", "content": x86_toml_hash}]
    components.append(x86_entry)

    arm_entry: Dict[str, Any] = {
        "type": "operating-system",
        "bom-ref": arm_kernel_ref,
        "name": "wmos-kernel-aarch64",
        "version": wmos_version,
        "purl": arm_kernel_ref,
        "description": "WMOS aarch64 Rust Stable #![no_std] bare-metal microkernel",
        "licenses": dual_licenses,
        "scope": "required",
        "properties": [
            {"name": "wmos:layer", "value": "ring0-aarch64"},
            {"name": "wmos:source_files", "value": str(arm_rs_count)},
        ],
    }
    arm_toml_hash = _sha256_file(root / "kernel-aarch64" / "Cargo.toml")
    if arm_toml_hash:
        arm_entry["hashes"] = [{"alg": "SHA-256", "content": arm_toml_hash}]
    components.append(arm_entry)

    components.append(
        {
            "type": "library",
            "bom-ref": user_sdk_ref,
            "name": "wmos-userland-sdk",
            "version": wmos_version,
            "purl": user_sdk_ref,
            "description": "WMOS C99 Ring-3 SDK, crt0.S, libwmos, and codec wrapper entrypoints",
            "licenses": dual_licenses,
            "scope": "required",
            "properties": [{"name": "wmos:layer", "value": "ring3-userland"}],
        }
    )

    components.append(
        {
            "type": "application",
            "bom-ref": tools_ref,
            "name": "wmos-host-tools",
            "version": wmos_version,
            "purl": tools_ref,
            "description": "WMOS Python 3 stdlib cloud ops, App Store PKI, MDM, Secure Boot, fuzzing, and audit suite",
            "licenses": dual_licenses,
            "scope": "required",
            "properties": [
                {"name": "wmos:layer", "value": "host-cloud-tools"},
                {"name": "wmos:python_tools", "value": str(py_tools_count)},
            ],
        }
    )

    if (root / "android").is_dir():
        components.append(
            {
                "type": "application",
                "bom-ref": android_ref,
                "name": "wmos-android-launcher",
                "version": wmos_version,
                "purl": android_ref,
                "description": "WMOS Android Launcher APK companion application",
                "licenses": dual_licenses,
                "scope": "optional",
                "properties": [{"name": "wmos:layer", "value": "android-companion"}],
            }
        )

    # 2. Ring-0 Rust crates parsed directly from kernel/Cargo.lock
    crate_license_map = {
        "limine": "MIT OR Apache-2.0",
        "bitflags": "MIT OR Apache-2.0",
    }
    lock_pkgs = _parse_cargo_lock(root / "kernel" / "Cargo.lock")
    cargo_refs_by_name: Dict[str, str] = {}
    cargo_pkg_deps: Dict[str, List[str]] = {}
    x86_crate_deps: List[str] = []

    for pkg in lock_pkgs:
        name = pkg.get("name", "")
        ver = pkg.get("version", "")
        if not name or not ver:
            continue
        if name == "wmos-kernel":
            x86_crate_deps = list(pkg.get("dependencies", []))
            continue
        bom_ref = f"pkg:cargo/{name}@{ver}"
        cargo_refs_by_name[name] = bom_ref
        cargo_pkg_deps[name] = list(pkg.get("dependencies", []))
        comp: Dict[str, Any] = {
            "type": "library",
            "bom-ref": bom_ref,
            "name": name,
            "version": ver,
            "purl": bom_ref,
            "licenses": [{"expression": crate_license_map.get(name, "MIT OR Apache-2.0")}],
            "scope": "required",
            "properties": [{"name": "wmos:layer", "value": "ring0-crate"}],
        }
        checksum = pkg.get("checksum")
        if checksum:
            comp["hashes"] = [{"alg": "SHA-256", "content": checksum}]
        components.append(comp)

    # 3. Third-party bootloader, Ring-3 userland, font, and WebPKI CA components
    third_party_specs: List[Tuple[str, str, str, str, str, str, str]] = [
        (
            "firmware",
            "limine-bootloader",
            _extract_branch_ref(build_script, "limine-bootloader/limine", "v10.x-binary"),
            "BSD-2-Clause",
            "https://github.com/limine-bootloader/limine.git",
            "bootloader",
            "required",
        ),
        (
            "library",
            "musl",
            _extract_branch_ref(build_script, "kraj/musl", "v1.2.5"),
            "MIT",
            "https://musl.libc.org/",
            "ring3-static-libc",
            "required",
        ),
        (
            "application",
            "quickjs",
            "ES2023-master",
            "MIT",
            "https://github.com/bellard/quickjs.git",
            "ring3-isolated-process",
            "required",
        ),
        (
            "application",
            "tinycc",
            _extract_branch_ref(build_script, "TinyCC/tinycc", "mob"),
            "LGPL-2.1-or-later",
            "https://github.com/TinyCC/tinycc.git",
            "ring3-isolated-process",
            "optional",
        ),
        (
            "library",
            "h264bsd",
            "master",
            "BSD-3-Clause OR Apache-2.0",
            "https://github.com/oneam/h264bsd.git",
            "ring3-isolated-process",
            "required",
        ),
        (
            "library",
            "minimp3",
            "master",
            "CC0-1.0",
            "https://github.com/lieff/minimp3.git",
            "ring3-isolated-process",
            "required",
        ),
        (
            "library",
            "ffmpeg",
            _extract_branch_ref(build_script, "FFmpeg/FFmpeg", "n7.1"),
            "LGPL-2.1-or-later",
            "https://github.com/FFmpeg/FFmpeg.git",
            "ring3-optional-codec-plugin",
            "optional",
        ),
        (
            "data",
            "dejavu-fonts",
            "host-fonts-dejavu-core",
            "Bitstream-Vera",
            "https://dejavu-fonts.github.io/",
            "readonly-font-asset",
            "required",
        ),
        (
            "data",
            "mozilla-nss-ca-certificates",
            "host-ca-certificates",
            "MPL-2.0",
            "https://hg.mozilla.org/releases/mozilla-release/",
            "readonly-webpki-roots",
            "required",
        ),
    ]

    third_party_refs: List[str] = []
    for ctype, name, ver, spdx_expr, upstream_url, layer, scope in third_party_specs:
        bom_ref = f"pkg:generic/{name}@{ver}"
        third_party_refs.append(bom_ref)
        lic_obj: Dict[str, Any] = (
            {"expression": spdx_expr}
            if (" OR " in spdx_expr or " AND " in spdx_expr)
            else {"license": {"id": spdx_expr}}
        )
        components.append(
            {
                "type": ctype,
                "bom-ref": bom_ref,
                "name": name,
                "version": ver,
                "purl": bom_ref,
                "licenses": [lic_obj],
                "scope": scope,
                "externalReferences": [{"type": "vcs", "url": upstream_url}],
                "properties": [{"name": "wmos:layer", "value": layer}],
            }
        )

    # 4. Dependency graph
    top_deps = [x86_kernel_ref, arm_kernel_ref, user_sdk_ref, tools_ref]
    if (root / "android").is_dir():
        top_deps.append(android_ref)
    top_deps.extend(third_party_refs)
    dependencies.append({"ref": root_ref, "dependsOn": top_deps})

    dependencies.append(
        {
            "ref": x86_kernel_ref,
            "dependsOn": [
                cargo_refs_by_name[d] for d in x86_crate_deps if d in cargo_refs_by_name
            ],
        }
    )
    dependencies.append({"ref": arm_kernel_ref, "dependsOn": []})
    for crate_name, crate_ref in cargo_refs_by_name.items():
        sub = [
            cargo_refs_by_name[d]
            for d in cargo_pkg_deps.get(crate_name, [])
            if d in cargo_refs_by_name
        ]
        dependencies.append({"ref": crate_ref, "dependsOn": sub})

    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "serialNumber": serial,
        "version": 1,
        "metadata": {
            "timestamp": timestamp,
            "tools": {
                "components": [
                    {
                        "type": "application",
                        "author": "FWPT.CN (wmsir)",
                        "name": TOOL_NAME,
                        "version": TOOL_VERSION,
                    }
                ]
            },
            "component": {
                "type": "operating-system",
                "bom-ref": root_ref,
                "name": "WMOS",
                "version": wmos_version,
                "purl": root_ref,
                "description": "WMOS Commercial 2.0 Dual-Architecture Rust Microkernel OS",
                "supplier": {"name": "FWPT.CN (wmsir)", "url": ["https://fwpt.cn"]},
                "licenses": dual_licenses,
            },
        },
        "components": components,
        "dependencies": dependencies,
    }


def validate_cyclonedx_sbom(sbom: Dict[str, Any]) -> List[str]:
    """Validates structural compliance with the CycloneDX 1.5 JSON specification."""
    errors: List[str] = []
    if sbom.get("bomFormat") != "CycloneDX":
        errors.append("bomFormat must equal 'CycloneDX'")
    if sbom.get("specVersion") != "1.5":
        errors.append("specVersion must equal '1.5'")

    serial = sbom.get("serialNumber", "")
    if not isinstance(serial, str) or not re.match(
        r"^urn:uuid:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$",
        serial,
    ):
        errors.append(f"invalid serialNumber: {serial!r}")

    if not isinstance(sbom.get("version"), int) or sbom["version"] < 1:
        errors.append("version must be an integer >= 1")

    meta = sbom.get("metadata")
    if not isinstance(meta, dict):
        errors.append("metadata must be an object")
    else:
        if not meta.get("timestamp"):
            errors.append("metadata.timestamp missing")
        root_comp = meta.get("component")
        if not isinstance(root_comp, dict) or not root_comp.get("bom-ref"):
            errors.append("metadata.component with bom-ref required")

    valid_types = {
        "application",
        "framework",
        "library",
        "container",
        "platform",
        "operating-system",
        "device",
        "device-driver",
        "firmware",
        "file",
        "machine-learning-model",
        "data",
    }
    components = sbom.get("components")
    known_refs: set[str] = set()
    if isinstance(meta, dict) and isinstance(meta.get("component"), dict):
        rref = meta["component"].get("bom-ref")
        if isinstance(rref, str):
            known_refs.add(rref)

    if not isinstance(components, list) or len(components) == 0:
        errors.append("components must be a non-empty list")
    else:
        for idx, comp in enumerate(components):
            if not isinstance(comp, dict):
                errors.append(f"components[{idx}] must be an object")
                continue
            ctype = comp.get("type")
            if ctype not in valid_types:
                errors.append(f"components[{idx}] invalid type: {ctype!r}")
            for req in ("bom-ref", "name", "version"):
                if not comp.get(req):
                    errors.append(f"components[{idx}] missing required field '{req}'")
            bref = comp.get("bom-ref")
            if isinstance(bref, str):
                if bref in known_refs:
                    errors.append(f"duplicate bom-ref: {bref}")
                known_refs.add(bref)
            lics = comp.get("licenses")
            if not isinstance(lics, list) or len(lics) == 0:
                errors.append(f"components[{idx}] ({comp.get('name')}) missing licenses")

    deps = sbom.get("dependencies")
    if not isinstance(deps, list) or len(deps) == 0:
        errors.append("dependencies must be a non-empty list")
    else:
        for idx, dep in enumerate(deps):
            ref = dep.get("ref")
            if ref not in known_refs:
                errors.append(f"dependencies[{idx}].ref unknown: {ref!r}")
            for target in dep.get("dependsOn", []):
                if target not in known_refs:
                    errors.append(f"dependencies[{idx}].dependsOn unknown: {target!r}")

    return errors


# ---------------------------------------------------------------------------
# Output Formatting & Self-Test
# ---------------------------------------------------------------------------


def print_audit_report(report: FullAuditReport) -> None:
    ks = report.kernel_safety
    ss = report.secret_scan
    pa = report.parser_audit

    print(f"=== WMOS Red-Team Security Self-Audit (v{report.wmos_version}) ===")
    print(f"Repository : {report.repo_root}")
    print(f"Timestamp  : {report.timestamp_utc}")
    print("")

    print("[1/3] Kernel #![no_std] Safety & Boundary Hardening")
    print(
        f"  Rust files scanned : {ks.rust_files_scanned} "
        f"(x86_64={ks.x86_64_files}, aarch64={ks.aarch64_files}, total_lines={ks.total_lines})"
    )
    print(f"  f32/f64 hits       : {len(ks.float_hits)}")
    print(f"  Forbidden markers  : {len(ks.forbidden_marker_hits)}")
    print(f"  unsafe occurrences : {ks.unsafe_count} ({ks.unsafe_per_kloc:.2f} per kLOC)")
    markers_str = ", ".join(f"{k}={v}" for k, v in ks.boundary_markers.items())
    print(f"  Boundary markers   : {markers_str}")
    if ks.unsafe_top_files:
        top_str = ", ".join(f"{p}:{c}" for p, c in ks.unsafe_top_files[:5])
        print(f"  Top unsafe files   : {top_str}")
    for hit in ks.float_hits[:10]:
        print(f"  [FAIL] {hit.rule} {hit.path}:{hit.line} -> {hit.snippet}")
    for hit in ks.forbidden_marker_hits[:10]:
        print(f"  [FAIL] {hit.rule} {hit.path}:{hit.line} -> {hit.snippet}")
    print(f"  Status             : {'PASS' if ks.passed else 'FAIL'}")
    print("")

    print("[2/3] Secret & Private-Key Leak Scan")
    print(f"  Text files scanned : {ss.files_scanned}")
    print(f"  Production leaks   : {len(ss.violations)}")
    print(f"  Fixture allowlist  : {len(ss.fixture_matches)}")
    for hit in ss.violations[:10]:
        print(f"  [FAIL] {hit.rule} {hit.path}:{hit.line} -> {hit.snippet}")
    print(f"  Status             : {'PASS' if ss.passed else 'FAIL'}")
    print("")

    print(f"[3/3] Protocol Parser Hardening Audit ({pa.passed_parsers}/{pa.total_parsers} PASS)")
    for entry in pa.entries:
        st_label = ",".join(entry.in_module_selftests) if entry.in_module_selftests else "harness"
        harness_count = len(entry.harness_verifications)
        verdict = "PASS" if entry.passed else "FAIL"
        print(
            f"  [{verdict}] {entry.protocol:<10s} | {entry.module_path:<28s} "
            f"| bounds={entry.bounds_checks:<3d} | tests={st_label} (harnesses={harness_count})"
        )
    print("")
    print(f"OVERALL VERDICT: {'PASS' if report.passed else 'FAIL'}")


def run_self_test(repo_root: pathlib.Path) -> bool:
    root = repo_root.resolve()

    # 1. Live repository security audit
    live_report = run_full_audit(root)
    print_audit_report(live_report)
    if not live_report.passed:
        print("[self-test] Live repository audit failed", file=sys.stderr)
        return False

    # 2. CycloneDX 1.5 SBOM export and round-trip JSON validation
    with tempfile.TemporaryDirectory(prefix="wmos_redteam_selftest_") as tmpdir:
        tmp_path = pathlib.Path(tmpdir)
        sbom_file = tmp_path / "wmos-sbom.cdx.json"
        sbom = generate_cyclonedx_sbom(root)
        sbom_file.write_text(json.dumps(sbom, indent=2) + "\n", encoding="utf-8")

        loaded_sbom = json.loads(sbom_file.read_text(encoding="utf-8"))
        sbom_errors = validate_cyclonedx_sbom(loaded_sbom)
        if sbom_errors:
            print(f"[self-test] SBOM validation errors: {sbom_errors}", file=sys.stderr)
            return False

        comp_names = {c["name"] for c in loaded_sbom["components"]}
        required_components = {
            "wmos-kernel",
            "wmos-kernel-aarch64",
            "limine",
            "bitflags",
            "musl",
            "quickjs",
            "ffmpeg",
            "mozilla-nss-ca-certificates",
        }
        missing = sorted(required_components - comp_names)
        if missing:
            print(f"[self-test] SBOM missing expected components: {missing}", file=sys.stderr)
            return False

        # 3. Synthetic secret-leak detection (production leaks caught, fixtures separated)
        synth_repo = tmp_path / "synth_secrets"
        (synth_repo / "config").mkdir(parents=True)
        (synth_repo / "tests" / "fixtures").mkdir(parents=True)

        rsa_hdr = _PEM_DASH + "BEGIN RSA PRIVATE KEY" + _PEM_DASH
        pkcs8_hdr = _PEM_DASH + "BEGIN PRIVATE KEY" + _PEM_DASH
        fake_aws = "AKIA" + "IOSFODNN7EXAMPLE"
        fake_gh = "ghp_" + ("A1b2C3d4E5f6" * 3)

        (synth_repo / "config" / "leaked_rsa.pem").write_text(
            rsa_hdr + "\nMIIEowIBAAKCAQEA0000\n", encoding="utf-8"
        )
        (synth_repo / "config" / "leaked_pkcs8.pem").write_text(
            pkcs8_hdr + "\nMIIEvQIBADANBgkqhkiG\n", encoding="utf-8"
        )
        (synth_repo / "config" / "cloud.env").write_text(
            f"AWS_ACCESS_KEY_ID={fake_aws}\nGH_TOKEN={fake_gh}\n", encoding="utf-8"
        )
        (synth_repo / "tests" / "fixtures" / "mock_key.pem").write_text(
            pkcs8_hdr + "\nSYNTHETIC_FIXTURE\n", encoding="utf-8"
        )

        synth_secret_rep = scan_secrets(synth_repo)
        if synth_secret_rep.passed:
            print("[self-test] Synthetic secret scanner failed to reject leaks", file=sys.stderr)
            return False
        if len(synth_secret_rep.violations) != 4:
            print(
                f"[self-test] Expected 4 synthetic secret violations, got {len(synth_secret_rep.violations)}",
                file=sys.stderr,
            )
            return False
        if len(synth_secret_rep.fixture_matches) != 1:
            print(
                f"[self-test] Expected 1 allowlisted fixture match, got {len(synth_secret_rep.fixture_matches)}",
                file=sys.stderr,
            )
            return False

        # 4. Synthetic kernel `#![no_std]` regression check (must catch f64 and forbidden markers)
        synth_kernel = tmp_path / "synth_kernel"
        (synth_kernel / "kernel" / "src").mkdir(parents=True)
        (synth_kernel / "kernel" / "src" / "bad.rs").write_text(
            f"pub fn bad(x: f64) -> f64 {{ // {_MARKER_WORD_A}: remove\n    unimplemented!()\n}}\n",
            encoding="utf-8",
        )
        synth_krep = audit_kernel_safety(synth_kernel)
        if synth_krep.passed or len(synth_krep.float_hits) == 0 or len(synth_krep.forbidden_marker_hits) == 0:
            print("[self-test] Synthetic kernel safety audit failed to reject bad.rs", file=sys.stderr)
            return False

        print(
            f"[self-test] Verified live audit (rs_files={live_report.kernel_safety.rust_files_scanned}, "
            f"parsers={live_report.parser_audit.passed_parsers}/{live_report.parser_audit.total_parsers}, "
            f"sbom_components={len(loaded_sbom['components'])}, "
            f"synthetic_leaks_caught={len(synth_secret_rep.violations)}, "
            f"synthetic_fixture_allowed={len(synth_secret_rep.fixture_matches)})"
        )

    print("WMOS_REDTEAM_AUDIT_SELFTEST_PASS")
    return True


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="WMOS Red-Team Security Self-Audit Suite & CycloneDX 1.5 SBOM Exporter"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run live repository audit, CycloneDX 1.5 SBOM validation, and synthetic leak detection self-test",
    )
    parser.add_argument(
        "--repo",
        default=str(DEFAULT_REPO_ROOT),
        help="Repository root path for --self-test (default: repository root)",
    )

    subparsers = parser.add_subparsers(dest="command")

    p_audit = subparsers.add_parser("audit", help="Run full WMOS security and parser hardening audit")
    p_audit.add_argument("--repo", default=".", help="Path to WMOS repository root (default: .)")
    p_audit.add_argument("--json", dest="json_out", default=None, help="Optional JSON report output path")

    p_sbom = subparsers.add_parser("generate-sbom", help="Generate and validate a CycloneDX 1.5 JSON SBOM")
    p_sbom.add_argument("output", help="Output path for CycloneDX 1.5 JSON file")
    p_sbom.add_argument("--repo", default=str(DEFAULT_REPO_ROOT), help="Path to WMOS repository root")

    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test(pathlib.Path(args.repo)) else 1

    if args.command == "audit":
        report = run_full_audit(pathlib.Path(args.repo))
        print_audit_report(report)
        if args.json_out:
            out_path = pathlib.Path(args.json_out)
            out_path.parent.mkdir(parents=True, exist_ok=True)
            out_path.write_text(
                json.dumps(dataclasses.asdict(report), indent=2) + "\n",
                encoding="utf-8",
            )
            print(f"Wrote audit JSON report to {out_path}")
        return 0 if report.passed else 1

    if args.command == "generate-sbom":
        sbom = generate_cyclonedx_sbom(pathlib.Path(args.repo))
        errors = validate_cyclonedx_sbom(sbom)
        if errors:
            for err in errors:
                print(f"[SBOM ERROR] {err}", file=sys.stderr)
            return 1
        out_path = pathlib.Path(args.output)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(sbom, indent=2) + "\n", encoding="utf-8")
        print(
            f"Generated valid CycloneDX 1.5 SBOM: {out_path} "
            f"(components={len(sbom['components'])}, dependencies={len(sbom['dependencies'])})"
        )
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
