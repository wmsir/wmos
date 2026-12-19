#!/usr/bin/env python3
"""
WMOS Real Third-Party OSS Software Certification Runner & Report Generator
(`tools/wmos_oss_certify.py`).

Pure Python 3 standard-library CLI that evaluates a structured 10-target Open-Source
Software & POSIX Runtime Certification Matrix against real WMOS QEMU CI serial logs
(`qemu-uefi.log` + `qemu-aarch64.log`), detects kernel panics/exceptions, and emits:
  - Structured JSON certification report (`--json-out`)
  - Publication-ready Markdown certification matrix & badges (`--md-out`)

Covered 10-target OSS & POSIX runtime certification matrix:
  1. QuickJS ES2023        (`bellard/quickjs`, MIT, `/disk/bin/qjs.elf`)
  2. TinyCC C99            (`TinyCC/tinycc`, LGPL-2.1-or-later, `/disk/bin/tcc.elf`)
  3. FFmpeg 7.1            (`FFmpeg/FFmpeg`, LGPL-2.1-or-later, `/disk/lib/codecs/wmos_ffdec.elf`)
  4. h264bsd H.264         (`oneam/h264bsd`, BSD-3-Clause/Apache-2.0, `/disk/bin/h264dec.elf`)
  5. minimp3               (`lieff/minimp3`, CC0-1.0, `/disk/bin/mp3dec.elf`)
  6. Lua 5.4               (`lua/lua`, MIT, `/disk/bin/lua.elf`)
  7. WMOS-SQL              (`wmos/sql`, SQL-92/B-tree embedded engine)
  8. Wayland 1.x Client    (`wayland-wire`, Ring-3 `/disk/bin/wl_demo.elf`)
  9. 34-Syscall Linux ABI  (`linux_abi_suite.c`, `/disk/bin/linux_abi_suite.elf`)
 10. POSIX Job/Signal/Poll (`oss_posix_cert.c` + `fork_test.c` + `sig_test.c`)

Plus native ARM64 (`wmos-aarch64.elf`) boot & VirtIO-GPU verification from `qemu-aarch64.log`.

Usage:
    python3 tools/wmos_oss_certify.py --uefi-log dist/qemu-uefi.log --aarch64-log dist/qemu-aarch64.log \\
        --json-out dist/oss-cert-report.json --md-out dist/oss-cert-report.md
    python3 tools/wmos_oss_certify.py --self-test
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime
import json
import pathlib
import sys
import tempfile
import urllib.parse
from typing import Any, Dict, List, Optional, Sequence, Tuple


SCHEMA_VERSION = "wmos-oss-cert-v1"

UEFI_FATAL_MARKERS: Tuple[str, ...] = (
    "[wmos] PANIC",
    "[wmos] EXCEPTION",
)

AARCH64_FATAL_MARKERS: Tuple[str, ...] = (
    "[wmos-arm64] KERNEL PANIC",
)


@dataclasses.dataclass(frozen=True)
class MarkerRequirement:
    """Single required invariant satisfied when any canonical marker string appears."""

    key: str
    description: str
    any_of: Tuple[str, ...]


@dataclasses.dataclass(frozen=True)
class OssWorkloadSpec:
    """Declarative specification for one certifiable OSS workload on WMOS."""

    workload_id: str
    name: str
    upstream: str
    version: str
    spdx_license: str
    category: str
    binary_path: str
    isolation: str
    requirements: Tuple[MarkerRequirement, ...]


@dataclasses.dataclass(frozen=True)
class RequirementResult:
    key: str
    description: str
    passed: bool
    matched_marker: Optional[str]
    evidence_line: Optional[str]


@dataclasses.dataclass(frozen=True)
class WorkloadResult:
    spec: OssWorkloadSpec
    passed: bool
    panic_tainted: bool
    requirement_results: Tuple[RequirementResult, ...]

    @property
    def status(self) -> str:
        return "PASS" if self.passed else "FAIL"

    @property
    def matched_count(self) -> int:
        return sum(1 for r in self.requirement_results if r.passed)

    @property
    def total_count(self) -> int:
        return len(self.requirement_results)

    @property
    def missing_keys(self) -> List[str]:
        return [r.key for r in self.requirement_results if not r.passed]


@dataclasses.dataclass(frozen=True)
class Aarch64PlatformResult:
    evaluated: bool
    log_path: Optional[str]
    passed: bool
    panic_free: bool
    fatal_hits: Tuple[str, ...]
    requirement_results: Tuple[RequirementResult, ...]

    @property
    def status(self) -> str:
        if not self.evaluated:
            return "SKIPPED"
        return "PASS" if self.passed else "FAIL"


@dataclasses.dataclass(frozen=True)
class CertificationReport:
    schema_version: str
    generated_utc: str
    uefi_log_path: str
    uefi_panic_free: bool
    uefi_fatal_hits: Tuple[str, ...]
    workloads: Tuple[WorkloadResult, ...]
    aarch64: Aarch64PlatformResult
    aarch64_required: bool

    @property
    def total_workloads(self) -> int:
        return len(self.workloads)

    @property
    def passed_workloads(self) -> int:
        return sum(1 for w in self.workloads if w.passed)

    @property
    def failed_workloads(self) -> int:
        return self.total_workloads - self.passed_workloads

    @property
    def certified(self) -> bool:
        uefi_ok = self.uefi_panic_free and self.failed_workloads == 0
        if self.aarch64_required:
            return uefi_ok and self.aarch64.evaluated and self.aarch64.passed
        if self.aarch64.evaluated:
            return uefi_ok and self.aarch64.passed
        return uefi_ok

    @property
    def overall_status(self) -> str:
        return "CERTIFIED" if self.certified else "FAILED"


# ---------------------------------------------------------------------------
# Authoritative 10-Target OSS Certification Matrix + Native ARM64 Checks
# ---------------------------------------------------------------------------

CERTIFICATION_MATRIX: Tuple[OssWorkloadSpec, ...] = (
    OssWorkloadSpec(
        workload_id="quickjs-es2023",
        name="QuickJS ES2023",
        upstream="https://github.com/bellard/quickjs",
        version="ES2023",
        spdx_license="MIT",
        category="scripting",
        binary_path="/disk/bin/qjs.elf",
        isolation="Ring-3 static musl ELF64",
        requirements=(
            MarkerRequirement(
                key="engine_banner",
                description="QuickJS ES2023 Ring-3 ELF64 runtime banner",
                any_of=("[wmos] user: Engine: QuickJS ES2023 (Ring-3 ELF64)",),
            ),
            MarkerRequirement(
                key="file_exec",
                description="Execute demo.js with ES2023 Map/JSON/Promise microtasks",
                any_of=("[wmos] qjs file ok path=home/wmos/Documents/demo.js exit=0",),
            ),
            MarkerRequirement(
                key="inline_eval",
                description="Inline expression evaluation via qjs -e",
                any_of=("[wmos] qjs eval ok exit=0",),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="tinycc-c99",
        name="TinyCC C99",
        upstream="https://github.com/TinyCC/tinycc",
        version="mob (C99)",
        spdx_license="LGPL-2.1-or-later",
        category="compiler",
        binary_path="/disk/bin/tcc.elf",
        isolation="Ring-3 static musl ELF64",
        requirements=(
            MarkerRequirement(
                key="cc_version",
                description="TinyCC version probe succeeds",
                any_of=("[wmos] cc version ok",),
            ),
            MarkerRequirement(
                key="cc_run_hello",
                description="Compile and execute hello.c on-device",
                any_of=("[wmos] cc run ok src=/home/wmos/Code/hello.c exit=0",),
            ),
            MarkerRequirement(
                key="cc_compile_elf",
                description="Emit standalone native ELF64 binary myhello.elf",
                any_of=("[wmos] cc compile ok src=/home/wmos/Code/hello.c out=/disk/bin/myhello.elf",),
            ),
            MarkerRequirement(
                key="cc_multi_make",
                description="Multi-file C99 project link via make",
                any_of=("[wmos] make ok dir=/home/wmos/Code/project target=/disk/bin/wmos_calc.elf files=2",),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="ffmpeg-7-1",
        name="FFmpeg 7.1",
        upstream="https://github.com/FFmpeg/FFmpeg",
        version="n7.1",
        spdx_license="LGPL-2.1-or-later",
        category="multimedia",
        binary_path="/disk/lib/codecs/wmos_ffdec.elf",
        isolation="Ring-3 isolated codec plugin ELF64",
        requirements=(
            MarkerRequirement(
                key="plugin_install",
                description="Install ffmpeg-universal Ring-3 codec plugin",
                any_of=("[wmos] codec install ffmpeg-universal ok",),
            ),
            MarkerRequirement(
                key="h264_high_aac",
                description="Decode H.264 High + AAC MP4 via FFmpeg 7.1",
                any_of=("[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.264 High acodec=AAC",),
            ),
            MarkerRequirement(
                key="hevc_mp4",
                description="Decode H.265/HEVC MP4 via FFmpeg 7.1",
                any_of=("[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.265/HEVC",),
            ),
            MarkerRequirement(
                key="vp9_opus_webm",
                description="Decode VP9 + Opus WebM via FFmpeg 7.1",
                any_of=("[wmos] media decode ok plugin=ffmpeg-universal format=WebM codec=VP9 acodec=Opus",),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="h264bsd-h264",
        name="h264bsd H.264",
        upstream="https://github.com/oneam/h264bsd",
        version="master",
        spdx_license="BSD-3-Clause",
        category="multimedia",
        binary_path="/disk/bin/h264dec.elf",
        isolation="Ring-3 static musl ELF64",
        requirements=(
            MarkerRequirement(
                key="mp4_probe",
                description="Probe Baseline H.264 MP4 container",
                any_of=("[wmos] media probe ok path=/disk/Media/demo_h264.mp4 container=MP4 codec=avc1",),
            ),
            MarkerRequirement(
                key="h264_decode",
                description="Decode H.264/AVC frames to RGB24 via h264bsd",
                any_of=("[wmos] media decode ok format=MP4 codec=H.264/AVC",),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="minimp3",
        name="minimp3",
        upstream="https://github.com/lieff/minimp3",
        version="master",
        spdx_license="CC0-1.0",
        category="multimedia",
        binary_path="/disk/bin/mp3dec.elf",
        isolation="Ring-3 static musl ELF64",
        requirements=(
            MarkerRequirement(
                key="mp3_id3_probe",
                description="Parse MP3 stream info and ID3 metadata",
                any_of=("[wmos] mp3 info ok path=/disk/Media/music.mp3 sr=44100 ch=2",),
            ),
            MarkerRequirement(
                key="mp3_pcm_decode",
                description="Decode stereo 44.1 kHz MP3 frames to PCM",
                any_of=("[wmos] media decode ok format=MP3 codec=MP3 sr=44100 ch=2",),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="lua-5-4",
        name="Lua 5.4",
        upstream="https://github.com/lua/lua",
        version="5.4",
        spdx_license="MIT",
        category="scripting",
        binary_path="/disk/bin/lua.elf",
        isolation="Ring-3 static musl ELF64",
        requirements=(
            MarkerRequirement(
                key="lua_runtime_banner",
                description="Lua 5.4 interpreter startup or version certification",
                any_of=(
                    "[wmos] user: Lua 5.4",
                    "[wmos] lua version ok",
                    "LUA54_CERT_PASS",
                ),
            ),
            MarkerRequirement(
                key="lua_script_exec",
                description="Lua 5.4 script evaluation and coroutine/table exit=0",
                any_of=(
                    "[wmos] lua ok exit=0",
                    "[wmos] lua eval ok exit=0",
                    "[wmos] luatest ok",
                ),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="wmos-sql",
        name="WMOS-SQL",
        upstream="https://github.com/wmsir/wmos (WMOS-SQL)",
        version="1.0",
        spdx_license="PolyForm-Noncommercial-1.0.0",
        category="database",
        binary_path="/disk/bin/wmos_sql.elf",
        isolation="Ring-3 / kernel SQL engine",
        requirements=(
            MarkerRequirement(
                key="sql_engine_ready",
                description="WMOS-SQL DDL/B-tree engine initialization & selftest",
                any_of=(
                    "[wmos] sql selftest ok",
                    "[wmos] wmossql ok",
                    "WMOS_SQL_PASS",
                ),
            ),
            MarkerRequirement(
                key="sql_crud_query",
                description="WMOS-SQL INSERT/SELECT/WHERE/JOIN query execution",
                any_of=(
                    "[wmos] sql query ok",
                    "[wmos] sql exec ok",
                    "[wmos] sqltest ok",
                ),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="wayland-1x-client",
        name="Wayland 1.x Wire Client",
        upstream="https://wayland.freedesktop.org/",
        version="1.x",
        spdx_license="MIT",
        category="graphics",
        binary_path="/disk/bin/wl_demo.elf",
        isolation="Ring-3 AF_UNIX wire client -> WMOS compositor",
        requirements=(
            MarkerRequirement(
                key="wayland_compositor",
                description="Wayland 1.x wire compositor & winsrv selftest",
                any_of=("[wmos] wltest ok wayland=1.x winsrv=ok selftest=true",),
            ),
            MarkerRequirement(
                key="wayland_client_commit",
                description="Ring-3 Wayland client registry bind, surface create & commit",
                any_of=("WL_DEMO_PASS globals=3 surface=4 commits=1",),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="linux-abi-34-syscalls",
        name="34-Syscall Linux ABI Suite",
        upstream="https://www.kernel.org/ (Linux x86_64 UAPI)",
        version="34 syscalls / 22 checks",
        spdx_license="MIT",
        category="posix-abi",
        binary_path="/disk/bin/linux_abi_suite.elf",
        isolation="Ring-3 direct syscall ELF64",
        requirements=(
            MarkerRequirement(
                key="abi_22_checks_pass",
                description="All 22 direct x86_64 Linux ABI checks pass with 0 failures",
                any_of=("LINUX_ABI_PASS checks=22 failed=0",),
            ),
            MarkerRequirement(
                key="abi_shell_exit",
                description="Shell abitest runner confirms exit=0",
                any_of=("[wmos] abitest ok",),
            ),
        ),
    ),
    OssWorkloadSpec(
        workload_id="posix-job-signal-poll",
        name="POSIX Job-Control / Signal / Poll Suite",
        upstream="IEEE Std 1003.1 (POSIX.1-2017)",
        version="5 invariants",
        spdx_license="MIT",
        category="posix-abi",
        binary_path="/disk/bin/oss_posix_cert.elf",
        isolation="Ring-3 CoW fork / rt_sigaction / poll ELF64",
        requirements=(
            MarkerRequirement(
                key="cow_fork_waitpid",
                description="CoW fork() memory isolation and waitpid() reaping",
                any_of=(
                    "[wmos] user: FORK_COW_PASS parent=11223344 child_status=42",
                    "[wmos] forktest ok exit=0 cow_faults=",
                ),
            ),
            MarkerRequirement(
                key="signal_trampoline",
                description="rt_sigaction trampoline delivery and clean rt_sigreturn",
                any_of=(
                    "[wmos] user: SIG_TEST_PASS caught=1 sig=10",
                    "[wmos] sigtest ok exit=0 pty=ok",
                ),
            ),
            MarkerRequirement(
                key="oss_posix_cert_5of5",
                description="5/5 POSIX runtime certification (fork/pipe+poll/sigaction/mprotect/dup+pread)",
                any_of=(
                    "OSS_POSIX_CERT_PASS checks=5 failed=0",
                    "[wmos] ossposix ok exit=0",
                ),
            ),
        ),
    ),
)

AARCH64_REQUIREMENTS: Tuple[MarkerRequirement, ...] = (
    MarkerRequirement(
        key="arm64_boot",
        description="Native ARM64 kernel boot banner",
        any_of=("[wmos-arm64] boot ok",),
    ),
    MarkerRequirement(
        key="arm64_el1",
        description="ARM64 EL1 exception level verified",
        any_of=("[wmos-arm64] el=1",),
    ),
    MarkerRequirement(
        key="arm64_virtio_mmio",
        description="VirtIO-MMIO device discovery",
        any_of=("[wmos-arm64] virtio-mmio ok slots=",),
    ),
    MarkerRequirement(
        key="arm64_sha256",
        description="ARM64 SHA-256 self-test",
        any_of=("[wmos-arm64] sha256 self-test ok",),
    ),
    MarkerRequirement(
        key="arm64_virtio_gpu",
        description="VirtIO-GPU 640x480 framebuffer & flush",
        any_of=("[wmos-arm64] virtio-gpu ok 640x480",),
    ),
    MarkerRequirement(
        key="arm64_desktop_gui",
        description="ARM64 graphical desktop rendered & interactive GUI ok",
        any_of=("[wmos-arm64] gui ok 640x480",),
    ),
    MarkerRequirement(
        key="arm64_psci_off",
        description="Clean PSCI SYSTEM_OFF shutdown",
        any_of=("[wmos-arm64] psci system_off ok",),
    ),
)


# ---------------------------------------------------------------------------
# Pure Log Evaluation & Badge Generation Engine
# ---------------------------------------------------------------------------

def _find_matching_line(lines: Sequence[str], needle: str) -> Optional[str]:
    for line in lines:
        if needle in line:
            return line.strip()
    return None


def _evaluate_requirement(lines: Sequence[str], req: MarkerRequirement) -> RequirementResult:
    for marker in req.any_of:
        hit = _find_matching_line(lines, marker)
        if hit is not None:
            return RequirementResult(
                key=req.key,
                description=req.description,
                passed=True,
                matched_marker=marker,
                evidence_line=hit,
            )
    return RequirementResult(
        key=req.key,
        description=req.description,
        passed=False,
        matched_marker=None,
        evidence_line=None,
    )


def _find_fatal_hits(lines: Sequence[str], fatal_markers: Sequence[str]) -> Tuple[str, ...]:
    hits: List[str] = []
    for line in lines:
        stripped = line.strip()
        for fatal in fatal_markers:
            if fatal in stripped:
                hits.append(stripped)
                break
    return tuple(hits)


def evaluate_logs(
    uefi_text: str,
    uefi_log_path: str = "dist/qemu-uefi.log",
    aarch64_text: Optional[str] = None,
    aarch64_log_path: Optional[str] = None,
    aarch64_required: bool = False,
    matrix: Sequence[OssWorkloadSpec] = CERTIFICATION_MATRIX,
    generated_utc: Optional[str] = None,
) -> CertificationReport:
    """Pure certification evaluator mapping raw serial logs to a CertificationReport."""
    uefi_lines = uefi_text.splitlines()
    uefi_fatals = _find_fatal_hits(uefi_lines, UEFI_FATAL_MARKERS)
    uefi_panic_free = len(uefi_fatals) == 0

    workload_results: List[WorkloadResult] = []
    for spec in matrix:
        req_results = tuple(_evaluate_requirement(uefi_lines, req) for req in spec.requirements)
        all_reqs_ok = all(r.passed for r in req_results)
        workload_results.append(
            WorkloadResult(
                spec=spec,
                passed=uefi_panic_free and all_reqs_ok,
                panic_tainted=not uefi_panic_free,
                requirement_results=req_results,
            )
        )

    if aarch64_text is not None:
        arm_lines = aarch64_text.splitlines()
        arm_fatals = _find_fatal_hits(arm_lines, AARCH64_FATAL_MARKERS)
        arm_panic_free = len(arm_fatals) == 0
        arm_reqs = tuple(_evaluate_requirement(arm_lines, req) for req in AARCH64_REQUIREMENTS)
        arm_result = Aarch64PlatformResult(
            evaluated=True,
            log_path=aarch64_log_path or "dist/qemu-aarch64.log",
            passed=arm_panic_free and all(r.passed for r in arm_reqs),
            panic_free=arm_panic_free,
            fatal_hits=arm_fatals,
            requirement_results=arm_reqs,
        )
    else:
        arm_result = Aarch64PlatformResult(
            evaluated=False,
            log_path=aarch64_log_path,
            passed=False,
            panic_free=True,
            fatal_hits=(),
            requirement_results=(),
        )

    ts = generated_utc or datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    return CertificationReport(
        schema_version=SCHEMA_VERSION,
        generated_utc=ts,
        uefi_log_path=uefi_log_path,
        uefi_panic_free=uefi_panic_free,
        uefi_fatal_hits=uefi_fatals,
        workloads=tuple(workload_results),
        aarch64=arm_result,
        aarch64_required=aarch64_required,
    )


def _shields_escape(text: str) -> str:
    escaped = text.replace("-", "--").replace("_", "__")
    return urllib.parse.quote(escaped, safe="")


def make_badge(label: str, message: str, color: str) -> Dict[str, str]:
    """Builds a shields.io-compatible badge payload plus Markdown image snippet."""
    url = f"https://img.shields.io/badge/{_shields_escape(label)}-{_shields_escape(message)}-{color}"
    return {
        "schemaVersion": "1",
        "label": label,
        "message": message,
        "color": color,
        "url": url,
        "markdown": f"![{label}: {message}]({url})",
    }


def render_json_report(report: CertificationReport) -> Dict[str, Any]:
    """Serializes a CertificationReport into a JSON-compatible dictionary."""
    overall_color = "brightgreen" if report.certified else "red"
    overall_badge = make_badge(
        "WMOS OSS Certification",
        f"{report.passed_workloads}/{report.total_workloads} {report.overall_status}",
        overall_color,
    )
    arm_color = (
        "brightgreen" if report.aarch64.status == "PASS"
        else ("lightgrey" if report.aarch64.status == "SKIPPED" else "red")
    )
    arm_badge = make_badge("WMOS ARM64", report.aarch64.status, arm_color)

    workloads_json: List[Dict[str, Any]] = []
    for w in report.workloads:
        w_badge = make_badge(
            w.spec.name,
            f"{w.status} ({w.matched_count}/{w.total_count})",
            "brightgreen" if w.passed else "red",
        )
        workloads_json.append(
            {
                "id": w.spec.workload_id,
                "name": w.spec.name,
                "upstream": w.spec.upstream,
                "version": w.spec.version,
                "license": w.spec.spdx_license,
                "category": w.spec.category,
                "binary_path": w.spec.binary_path,
                "isolation": w.spec.isolation,
                "status": w.status,
                "passed": w.passed,
                "panic_tainted": w.panic_tainted,
                "checks_passed": w.matched_count,
                "checks_total": w.total_count,
                "missing_checks": w.missing_keys,
                "badge": w_badge,
                "requirements": [
                    {
                        "key": r.key,
                        "description": r.description,
                        "passed": r.passed,
                        "matched_marker": r.matched_marker,
                        "evidence_line": r.evidence_line,
                    }
                    for r in w.requirement_results
                ],
            }
        )

    pass_rate_pct = (
        (report.passed_workloads * 100) // report.total_workloads
        if report.total_workloads > 0
        else 0
    )

    return {
        "schema_version": report.schema_version,
        "generated_utc": report.generated_utc,
        "summary": {
            "overall_status": report.overall_status,
            "certified": report.certified,
            "total_workloads": report.total_workloads,
            "passed_workloads": report.passed_workloads,
            "failed_workloads": report.failed_workloads,
            "pass_rate_pct": pass_rate_pct,
            "uefi_log_path": report.uefi_log_path,
            "uefi_panic_free": report.uefi_panic_free,
            "uefi_fatal_hits": list(report.uefi_fatal_hits),
            "aarch64_status": report.aarch64.status,
            "aarch64_required": report.aarch64_required,
        },
        "badges": {
            "overall": overall_badge,
            "aarch64": arm_badge,
        },
        "workloads": workloads_json,
        "aarch64_platform": {
            "evaluated": report.aarch64.evaluated,
            "log_path": report.aarch64.log_path,
            "status": report.aarch64.status,
            "passed": report.aarch64.passed,
            "panic_free": report.aarch64.panic_free,
            "fatal_hits": list(report.aarch64.fatal_hits),
            "requirements": [
                {
                    "key": r.key,
                    "description": r.description,
                    "passed": r.passed,
                    "matched_marker": r.matched_marker,
                    "evidence_line": r.evidence_line,
                }
                for r in report.aarch64.requirement_results
            ],
        },
    }


def render_markdown_report(report: CertificationReport) -> str:
    """Renders a Markdown certification report with shields.io badges and diagnostics."""
    payload = render_json_report(report)
    overall_badge_md = payload["badges"]["overall"]["markdown"]
    arm_badge_md = payload["badges"]["aarch64"]["markdown"]

    lines: List[str] = [
        "# WMOS Third-Party OSS & POSIX Runtime Certification Report",
        "",
        f"{overall_badge_md} {arm_badge_md}",
        "",
        f"- **Generated (UTC)**: `{report.generated_utc}`",
        f"- **Overall Verdict**: `{report.overall_status}` ({report.passed_workloads}/{report.total_workloads} OSS workloads certified)",
        f"- **x86_64 UEFI Serial Log**: `{report.uefi_log_path}` (panic-free: `{report.uefi_panic_free}`)",
        f"- **ARM64 Serial Log**: `{report.aarch64.log_path or 'not provided'}` (status: `{report.aarch64.status}`)",
        "",
        "## Certification Matrix",
        "",
        "| # | OSS Workload | Version | License | Isolation / Binary | Checks | Badge |",
        "| :-: | :--- | :--- | :--- | :--- | :-: | :--- |",
    ]

    for idx, w_entry in enumerate(payload["workloads"], start=1):
        badge_md = w_entry["badge"]["markdown"]
        checks_str = f"{w_entry['checks_passed']}/{w_entry['checks_total']}"
        lines.append(
            f"| {idx} | **{w_entry['name']}** | `{w_entry['version']}` | `{w_entry['license']}` "
            f"| `{w_entry['binary_path']}` ({w_entry['isolation']}) | {checks_str} | {badge_md} |"
        )

    if report.aarch64.evaluated:
        arm_passed = sum(1 for r in report.aarch64.requirement_results if r.passed)
        arm_total = len(report.aarch64.requirement_results)
        lines.extend(
            [
                "",
                "## Native ARM64 (`qemu-aarch64.log`) Verification",
                "",
                f"- **Status**: `{report.aarch64.status}` ({arm_passed}/{arm_total} markers, panic-free: `{report.aarch64.panic_free}`)",
            ]
        )

    failures: List[str] = []
    for hit in report.uefi_fatal_hits:
        failures.append(f"- UEFI fatal marker detected: `{hit}`")
    for hit in report.aarch64.fatal_hits:
        failures.append(f"- ARM64 fatal marker detected: `{hit}`")
    for w in report.workloads:
        if not w.passed:
            missing = ", ".join(w.missing_keys) if w.missing_keys else "panic_tainted"
            failures.append(f"- `{w.spec.workload_id}` ({w.spec.name}): missing `{missing}`")
    if report.aarch64.evaluated and not report.aarch64.passed:
        arm_missing = [r.key for r in report.aarch64.requirement_results if not r.passed]
        failures.append(f"- `aarch64_platform`: missing `{', '.join(arm_missing) or 'panic_tainted'}`")

    if failures:
        lines.extend(["", "## Failure Diagnostics", ""])
        lines.extend(failures)

    lines.append("")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Self-Test Fixture & Verification Suite
# ---------------------------------------------------------------------------

def build_selftest_fixtures() -> Tuple[str, str]:
    """Constructs realistic qemu-uefi.log and qemu-aarch64.log fixtures covering 10/10 OSS targets."""
    uefi_lines = [
        "[wmos] boot ok (v46.0.0)",
        "[wmos] smp ok cpus=4/4",
        "[wmos] ready",
        # 1. QuickJS ES2023
        "[wmos] user: Engine: QuickJS ES2023 (Ring-3 ELF64)",
        "[wmos] user: ES2023 Map/JSON: {\"squares\":[1,4,9,16,25],\"sum\":55}",
        "[wmos] qjs file ok path=home/wmos/Documents/demo.js exit=0",
        "[wmos] qjs eval ok exit=0",
        # 2. TinyCC C99
        "[wmos] cc version ok",
        "[wmos] user: Hello from WMOS Native C99 (TinyCC ELF64)!",
        "[wmos] cc run ok src=/home/wmos/Code/hello.c exit=0",
        "[wmos] cc compile ok src=/home/wmos/Code/hello.c out=/disk/bin/myhello.elf",
        "[wmos] make ok dir=/home/wmos/Code/project target=/disk/bin/wmos_calc.elf files=2",
        # 3. FFmpeg 7.1
        "[wmos] codec install ffmpeg-universal ok",
        "[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.264 High acodec=AAC",
        "[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.265/HEVC",
        "[wmos] media decode ok plugin=ffmpeg-universal format=WebM codec=VP9 acodec=Opus",
        # 4. h264bsd H.264
        "[wmos] media probe ok path=/disk/Media/demo_h264.mp4 container=MP4 codec=avc1",
        "[wmos] media decode ok format=MP4 codec=H.264/AVC",
        # 5. minimp3
        "[wmos] mp3 info ok path=/disk/Media/music.mp3 sr=44100 ch=2",
        "[wmos] media decode ok format=MP3 codec=MP3 sr=44100 ch=2",
        # 6. Lua 5.4
        "[wmos] user: Lua 5.4.7  Copyright (C) 1994-2024 Lua.org, PUC-Rio",
        "[wmos] lua ok exit=0",
        # 7. WMOS-SQL
        "[wmos] sql selftest ok tables=2 rows=6",
        "[wmos] sql query ok rows=3",
        # 8. Wayland 1.x wire client
        "[wmos] wltest ok wayland=1.x winsrv=ok selftest=true",
        "[wmos] user: WL_DEMO_PASS globals=3 surface=4 commits=1",
        # 9. 34-syscall Linux ABI suite
        "[wmos] user: LINUX_ABI_PASS checks=22 failed=0",
        "[wmos] abitest ok",
        # 10. POSIX job-control / signal / poll suite
        "[wmos] user: FORK_COW_PASS parent=11223344 child_status=42",
        "[wmos] forktest ok exit=0 cow_faults=2",
        "[wmos] user: SIG_TEST_PASS caught=1 sig=10",
        "[wmos] sigtest ok exit=0 pty=ok",
        "[wmos] user: OSS_POSIX_CERT_PASS checks=5 failed=0",
    ]
    aarch64_lines = [
        "[wmos-arm64] boot ok (v46.0.0)",
        "[wmos-arm64] el=1",
        "[wmos-arm64] timer freq=62500000",
        "[wmos-arm64] virtio-mmio ok slots=2",
        "[wmos-arm64] sha256 self-test ok",
        "[wmos-arm64] virtio-gpu ok 640x480 flush=ok",
        "[wmos-arm64] desktop rendered",
        "[wmos-arm64] ready",
        "[wmos-arm64] gui ok 640x480",
        "[wmos-arm64] psci system_off ok",
    ]
    return "\n".join(uefi_lines) + "\n", "\n".join(aarch64_lines) + "\n"


def _drop_lines_matching(log_text: str, markers: Sequence[str]) -> str:
    kept = [line for line in log_text.splitlines() if not any(m in line for m in markers)]
    return "\n".join(kept) + "\n"


def run_self_test() -> int:
    """Runs positive (10/10 + ARM64), per-workload negative, panic, and CLI I/O tests."""
    uefi_fixture, arm_fixture = build_selftest_fixtures()

    # 1. Positive certification test (10/10 OSS workloads + ARM64 native boot)
    report = evaluate_logs(
        uefi_text=uefi_fixture,
        uefi_log_path="fixture/qemu-uefi.log",
        aarch64_text=arm_fixture,
        aarch64_log_path="fixture/qemu-aarch64.log",
        aarch64_required=True,
    )
    if not report.certified or report.total_workloads != 10 or report.passed_workloads != 10:
        sys.stderr.write(
            f"SELFTEST FAIL: expected 10/10 CERTIFIED, got {report.passed_workloads}/"
            f"{report.total_workloads} {report.overall_status}\n"
        )
        return 1
    if not report.aarch64.passed or report.aarch64.status != "PASS":
        sys.stderr.write(f"SELFTEST FAIL: expected ARM64 PASS, got {report.aarch64.status}\n")
        return 1

    # Verify JSON and Markdown rendering
    json_payload = render_json_report(report)
    round_tripped = json.loads(json.dumps(json_payload))
    if round_tripped["summary"]["passed_workloads"] != 10 or len(round_tripped["workloads"]) != 10:
        sys.stderr.write("SELFTEST FAIL: JSON summary workload count mismatch\n")
        return 1
    md_text = render_markdown_report(report)
    if "img.shields.io/badge/" not in md_text or "10/10" not in md_text:
        sys.stderr.write("SELFTEST FAIL: Markdown badge output missing expected tokens\n")
        return 1
    for spec in CERTIFICATION_MATRIX:
        if spec.name not in md_text:
            sys.stderr.write(f"SELFTEST FAIL: Markdown output missing workload {spec.name}\n")
            return 1

    # 2. Exhaustive negative-case tests: drop one requirement from EACH of the 10 workloads
    for spec in CERTIFICATION_MATRIX:
        target_req = spec.requirements[-1]
        mutated_uefi = _drop_lines_matching(uefi_fixture, target_req.any_of)
        neg_report = evaluate_logs(
            uefi_text=mutated_uefi,
            uefi_log_path="fixture/qemu-uefi-mutated.log",
            aarch64_text=arm_fixture,
            aarch64_log_path="fixture/qemu-aarch64.log",
            aarch64_required=True,
        )
        failed_ids = [w.spec.workload_id for w in neg_report.workloads if not w.passed]
        if neg_report.certified or neg_report.passed_workloads != 9 or failed_ids != [spec.workload_id]:
            sys.stderr.write(
                f"SELFTEST FAIL: negative drop for {spec.workload_id} expected 9/10 failing "
                f"[{spec.workload_id}], got {neg_report.passed_workloads}/10 failing {failed_ids}\n"
            )
            return 1
        failed_w = next(w for w in neg_report.workloads if w.spec.workload_id == spec.workload_id)
        if target_req.key not in failed_w.missing_keys:
            sys.stderr.write(
                f"SELFTEST FAIL: missing key {target_req.key} not recorded for {spec.workload_id}\n"
            )
            return 1

    # 3. Negative ARM64 marker drop test
    mutated_arm = _drop_lines_matching(arm_fixture, ("[wmos-arm64] virtio-gpu ok 640x480",))
    arm_neg = evaluate_logs(
        uefi_text=uefi_fixture,
        aarch64_text=mutated_arm,
        aarch64_required=True,
    )
    if arm_neg.certified or arm_neg.aarch64.passed or arm_neg.aarch64.status != "FAIL":
        sys.stderr.write("SELFTEST FAIL: ARM64 dropped marker did not fail certification\n")
        return 1

    # 4. Negative fatal kernel panic injection test (must fail even with 10/10 markers)
    panic_uefi = uefi_fixture + "[wmos] PANIC: synthetic triple-fault injection\n"
    panic_report = evaluate_logs(
        uefi_text=panic_uefi,
        aarch64_text=arm_fixture,
        aarch64_required=True,
    )
    if panic_report.certified or panic_report.uefi_panic_free or panic_report.passed_workloads != 0:
        sys.stderr.write("SELFTEST FAIL: UEFI PANIC injection did not taint certification\n")
        return 1

    # 5. End-to-end CLI file boundary test (writes JSON + Markdown artifacts and checks exit codes)
    with tempfile.TemporaryDirectory(prefix="wmos_oss_cert_") as tmpdir:
        tmp = pathlib.Path(tmpdir)
        uefi_p = tmp / "qemu-uefi.log"
        arm_p = tmp / "qemu-aarch64.log"
        json_p = tmp / "oss-cert.json"
        md_p = tmp / "oss-cert.md"
        uefi_p.write_text(uefi_fixture, encoding="utf-8")
        arm_p.write_text(arm_fixture, encoding="utf-8")

        rc_ok = run_cli(
            [
                "--uefi-log", str(uefi_p),
                "--aarch64-log", str(arm_p),
                "--json-out", str(json_p),
                "--md-out", str(md_p),
                "--quiet",
            ]
        )
        if rc_ok != 0 or not json_p.is_file() or not md_p.is_file():
            sys.stderr.write(f"SELFTEST FAIL: CLI pass run returned {rc_ok}\n")
            return 1
        disk_json = json.loads(json_p.read_text(encoding="utf-8"))
        if disk_json["summary"]["overall_status"] != "CERTIFIED":
            sys.stderr.write("SELFTEST FAIL: written JSON artifact not CERTIFIED\n")
            return 1

        # Drop POSIX cert marker on disk and verify strict CLI returns exit code 1
        uefi_p.write_text(
            _drop_lines_matching(uefi_fixture, ("OSS_POSIX_CERT_PASS checks=5 failed=0",)),
            encoding="utf-8",
        )
        rc_fail = run_cli(
            [
                "--uefi-log", str(uefi_p),
                "--aarch64-log", str(arm_p),
                "--json-out", str(json_p),
                "--md-out", str(md_p),
                "--quiet",
            ]
        )
        if rc_fail != 1:
            sys.stderr.write(f"SELFTEST FAIL: CLI negative run expected exit 1, got {rc_fail}\n")
            return 1
        disk_md = md_p.read_text(encoding="utf-8")
        if "## Failure Diagnostics" not in disk_md or "posix-job-signal-poll" not in disk_md:
            sys.stderr.write("SELFTEST FAIL: negative Markdown diagnostics missing failed workload\n")
            return 1

    print(
        f"WMOS_OSS_CERTIFY_SELFTEST_PASS workloads={len(CERTIFICATION_MATRIX)} "
        f"negative_cases={len(CERTIFICATION_MATRIX) + 2} arm64=ok"
    )
    return 0


# ---------------------------------------------------------------------------
# Thin CLI Boundary
# ---------------------------------------------------------------------------

def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WMOS Real Third-Party OSS Software Certification Runner & Report Generator"
    )
    parser.add_argument(
        "--uefi-log",
        default="dist/qemu-uefi.log",
        help="Path to x86_64 UEFI QEMU serial log (default: dist/qemu-uefi.log)",
    )
    parser.add_argument(
        "--aarch64-log",
        default=None,
        help="Optional path to ARM64 QEMU serial log (e.g., dist/qemu-aarch64.log)",
    )
    parser.add_argument(
        "--require-aarch64",
        action="store_true",
        help="Fail overall certification if qemu-aarch64.log is missing or fails",
    )
    parser.add_argument(
        "--json-out",
        default=None,
        help="Write structured JSON certification report to this file path",
    )
    parser.add_argument(
        "--md-out",
        default=None,
        help="Write Markdown certification report & badges to this file path",
    )
    parser.add_argument(
        "--no-strict",
        action="store_true",
        help="Always exit 0 after generating reports even when certification fails",
    )
    parser.add_argument(
        "--quiet",
        action="store_true",
        help="Suppress stdout summary output",
    )
    parser.add_argument(
        "--list-matrix",
        action="store_true",
        help="Print the 10-target OSS certification matrix as JSON and exit 0",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in 10/10 positive, negative marker-drop, panic & CLI self-tests",
    )
    return parser


def run_cli(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()

    if args.list_matrix:
        items = [
            {
                "id": spec.workload_id,
                "name": spec.name,
                "version": spec.version,
                "license": spec.spdx_license,
                "category": spec.category,
                "binary_path": spec.binary_path,
                "requirements": [r.key for r in spec.requirements],
            }
            for spec in CERTIFICATION_MATRIX
        ]
        print(json.dumps(items, indent=2))
        return 0

    uefi_path = pathlib.Path(args.uefi_log)
    if not uefi_path.is_file():
        sys.stderr.write(f"ERROR: UEFI serial log not found: {uefi_path}\n")
        return 2
    uefi_text = uefi_path.read_text(encoding="utf-8", errors="replace")

    arm_text: Optional[str] = None
    arm_path_str: Optional[str] = args.aarch64_log
    require_arm = bool(args.require_aarch64 or args.aarch64_log is not None)
    if args.aarch64_log is not None:
        arm_path = pathlib.Path(args.aarch64_log)
        if arm_path.is_file():
            arm_text = arm_path.read_text(encoding="utf-8", errors="replace")
        else:
            sys.stderr.write(f"ERROR: ARM64 serial log not found: {arm_path}\n")
            return 2
    else:
        default_arm = pathlib.Path("dist/qemu-aarch64.log")
        if default_arm.is_file():
            arm_path_str = str(default_arm)
            arm_text = default_arm.read_text(encoding="utf-8", errors="replace")

    report = evaluate_logs(
        uefi_text=uefi_text,
        uefi_log_path=str(uefi_path),
        aarch64_text=arm_text,
        aarch64_log_path=arm_path_str,
        aarch64_required=require_arm,
    )

    if args.json_out:
        out_json = pathlib.Path(args.json_out)
        out_json.parent.mkdir(parents=True, exist_ok=True)
        out_json.write_text(
            json.dumps(render_json_report(report), indent=2) + "\n",
            encoding="utf-8",
        )

    if args.md_out:
        out_md = pathlib.Path(args.md_out)
        out_md.parent.mkdir(parents=True, exist_ok=True)
        out_md.write_text(render_markdown_report(report), encoding="utf-8")

    if not args.quiet:
        print(
            f"WMOS_OSS_CERTIFY status={report.overall_status} "
            f"passed={report.passed_workloads}/{report.total_workloads} "
            f"uefi_panic_free={str(report.uefi_panic_free).lower()} "
            f"aarch64={report.aarch64.status}"
        )

    if not args.no_strict and not report.certified:
        return 1
    return 0


def main() -> int:
    return run_cli()


if __name__ == "__main__":
    sys.exit(main())
