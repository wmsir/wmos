#!/usr/bin/env python3
"""
WMOS Reproducible OS Benchmark & CI Regression Tracker (`tools/wmos_bench_suite.py`).

Pure Python 3 standard-library CLI that parses real QEMU serial logs
(`dist/qemu-uefi.log` + optional `dist/qemu-aarch64.log`) and image artifacts
(`dist/wmos.iso`, `dist/wmos-aarch64.bin`), extracts key engineering metrics,
compares them against baseline JSON thresholds, fails non-zero when any
regression exceeds its threshold, and emits Markdown + JSON scorecards.

Extracted engineering metrics:
  - x86_64 & ARM64 boot-to-ready completeness + panic-free status
  - SMP online cores
  - Ring-3 ELF exit=0 pass count (and non-zero exit failure count)
  - Dirty-Rect pixel savings %
  - PageCache hit ratio
  - zRAM compression ratio
  - Q8_0 LLM tokens/sec & KV-cache parity
  - Binary footprint of `dist/wmos.iso` & `dist/wmos-aarch64.bin`

Usage:
  python3 tools/wmos_bench_suite.py measure --uefi-log dist/qemu-uefi.log \\
      --aarch64-log dist/qemu-aarch64.log --baseline baseline.json \\
      --check-regressions --json-out dist/bench.json --md-out dist/bench.md
  python3 tools/wmos_bench_suite.py --self-test
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime
import json
import pathlib
import re
import sys
import tempfile
from typing import Any, Dict, List, Optional, Sequence, Tuple


SCHEMA_VERSION = "wmos-bench-suite-v1"
BASELINE_SCHEMA_VERSION = "wmos-bench-baseline-v1"

UEFI_BOOT_MILESTONES: Tuple[str, ...] = (
    "[wmos] boot ok",
    "[wmos] desktop rendered",
    "[wmos] ready",
)
UEFI_FATAL_MARKERS: Tuple[str, ...] = (
    "[wmos] PANIC",
    "[wmos] EXCEPTION",
)

AARCH64_BOOT_MILESTONES: Tuple[str, ...] = (
    "[wmos-arm64] boot ok",
    "[wmos-arm64] desktop rendered",
    "[wmos-arm64] ready",
)
AARCH64_FATAL_MARKERS: Tuple[str, ...] = (
    "[wmos-arm64] KERNEL PANIC",
)

DEFAULT_BASELINE_THRESHOLDS: Dict[str, Dict[str, Any]] = {
    "x86_64_boot_completeness_pct": {"min": 100.0},
    "x86_64_panic_free": {"eq": True},
    "aarch64_boot_completeness_pct": {"min": 100.0, "optional": True},
    "aarch64_panic_free": {"eq": True, "optional": True},
    "smp_online_cores": {"min": 2},
    "ring3_elf_exit0_count": {"min": 1},
    "ring3_elf_nonzero_count": {"max": 0},
    "dirty_rect_savings_pct": {"min": 25.0, "optional": True},
    "pagecache_hit_ratio": {"min": 0.50},
    "zram_compression_ratio": {"min": 1.25, "optional": True},
    "q8_0_tokens_per_sec": {"min": 1.0, "optional": True},
    "kv_cache_parity_ok": {"eq": True, "optional": True},
}


@dataclasses.dataclass(frozen=True)
class BenchmarkMetrics:
    x86_64_boot_completeness_pct: float
    x86_64_boot_ready: bool
    x86_64_panic_free: bool
    x86_64_fatal_hits: Tuple[str, ...]
    aarch64_evaluated: bool
    aarch64_boot_completeness_pct: Optional[float]
    aarch64_boot_ready: Optional[bool]
    aarch64_panic_free: Optional[bool]
    aarch64_fatal_hits: Tuple[str, ...]
    smp_online_cores: Optional[int]
    smp_total_cores: Optional[int]
    ring3_elf_exit0_count: int
    ring3_elf_nonzero_count: int
    dirty_rect_savings_pct: Optional[float]
    pagecache_hit_ratio: Optional[float]
    pagecache_hits: Optional[int]
    pagecache_misses: Optional[int]
    zram_compression_ratio: Optional[float]
    q8_0_tokens_per_sec: Optional[float]
    kv_cache_parity_ok: Optional[bool]
    wmos_iso_bytes: Optional[int]
    wmos_aarch64_bin_bytes: Optional[int]

    def to_dict(self) -> Dict[str, Any]:
        return dataclasses.asdict(self)


@dataclasses.dataclass(frozen=True)
class RegressionCheck:
    metric: str
    status: str
    measured: Any
    rule: Dict[str, Any]
    detail: str

    def to_dict(self) -> Dict[str, Any]:
        return dataclasses.asdict(self)


@dataclasses.dataclass(frozen=True)
class BenchmarkScorecard:
    schema_version: str
    generated_utc: str
    uefi_log_path: str
    aarch64_log_path: Optional[str]
    iso_path: str
    aarch64_bin_path: str
    metrics: BenchmarkMetrics
    baseline_path: Optional[str]
    regression_checks: Tuple[RegressionCheck, ...]
    regressions_found: int
    overall_status: str

    def to_dict(self) -> Dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "generated_utc": self.generated_utc,
            "sources": {
                "uefi_log": self.uefi_log_path,
                "aarch64_log": self.aarch64_log_path,
                "iso_path": self.iso_path,
                "aarch64_bin_path": self.aarch64_bin_path,
                "baseline_path": self.baseline_path,
            },
            "summary": {
                "overall_status": self.overall_status,
                "regressions_found": self.regressions_found,
                "checks_evaluated": len(self.regression_checks),
            },
            "metrics": self.metrics.to_dict(),
            "regression_checks": [c.to_dict() for c in self.regression_checks],
        }


def _find_fatal_hits(text: str, markers: Sequence[str]) -> Tuple[str, ...]:
    hits: List[str] = []
    for line in text.splitlines():
        if any(m in line for m in markers):
            hits.append(line.strip())
    return tuple(hits)


def _compute_boot_completeness(
    text: str,
    milestones: Sequence[str],
    fatal_markers: Sequence[str],
) -> Tuple[float, bool, bool, Tuple[str, ...]]:
    fatal_hits = _find_fatal_hits(text, fatal_markers)
    panic_free = len(fatal_hits) == 0
    if not panic_free:
        return 0.0, False, False, fatal_hits
    matched = sum(1 for m in milestones if m in text)
    pct = round((100.0 * matched) / float(len(milestones)), 2)
    ready = matched == len(milestones)
    return pct, ready, True, ()


def _parse_smp_cores(uefi_text: str) -> Tuple[Optional[int], Optional[int]]:
    online: Optional[int] = None
    total: Optional[int] = None
    pat_pair = re.compile(r"\[wmos\]\s+smp\s+ok\s+cpus=(\d+)/(\d+)")
    pat_bench = re.compile(r"\[wmos\]\s+smp\s+(?:bench|stresstest|runq)\s+ok\s+cpus=(\d+)")
    for line in uefi_text.splitlines():
        m_pair = pat_pair.search(line)
        if m_pair:
            online = int(m_pair.group(1))
            total = int(m_pair.group(2))
            continue
        m_bench = pat_bench.search(line)
        if m_bench and online is None:
            online = int(m_bench.group(1))
            total = online
    return online, total


def _parse_ring3_elf_counts(uefi_text: str) -> Tuple[int, int]:
    pass_count = 0
    fail_count = 0
    pat_zero = re.compile(r"\bexit=0\b")
    pat_nonzero = re.compile(r"\bexit=([1-9]\d*)\b")
    for line in uefi_text.splitlines():
        if "[wmos]" not in line:
            continue
        if pat_zero.search(line):
            pass_count += 1
        elif pat_nonzero.search(line):
            fail_count += 1
    return pass_count, fail_count


def _parse_dirty_rect_savings(uefi_text: str) -> Optional[float]:
    pat_pct = re.compile(
        r"(?:pixel_savings(?:_pct)?|savings_pct|savings|saved)\s*=\s*([0-9]+(?:\.[0-9]+)?)%?",
        re.IGNORECASE,
    )
    pat_px_a = re.compile(r"dirty_px\s*=\s*(\d+).*?total_px\s*=\s*(\d+)", re.IGNORECASE)
    pat_px_b = re.compile(r"total_px\s*=\s*(\d+).*?dirty_px\s*=\s*(\d+)", re.IGNORECASE)
    savings: Optional[float] = None
    for line in uefi_text.splitlines():
        low = line.lower()
        if "[wmos]" not in low or "dirty" not in low:
            continue
        m_pct = pat_pct.search(line)
        if m_pct:
            savings = round(float(m_pct.group(1)), 2)
            continue
        m_a = pat_px_a.search(line)
        if m_a:
            dirty_px = int(m_a.group(1))
            total_px = int(m_a.group(2))
            if total_px > 0:
                savings = round(100.0 * (1.0 - (dirty_px / float(total_px))), 2)
            continue
        m_b = pat_px_b.search(line)
        if m_b:
            total_px = int(m_b.group(1))
            dirty_px = int(m_b.group(2))
            if total_px > 0:
                savings = round(100.0 * (1.0 - (dirty_px / float(total_px))), 2)
    return savings


def _parse_pagecache_hit_ratio(uefi_text: str) -> Tuple[Optional[float], Optional[int], Optional[int]]:
    pat_ratio = re.compile(r"\bhit_ratio\s*=\s*([0-9]+(?:\.[0-9]+)?)(%?)", re.IGNORECASE)
    pat_hm = re.compile(r"\bhits\s*=\s*(\d+)\s+misses\s*=\s*(\d+)", re.IGNORECASE)
    ratio: Optional[float] = None
    hits: Optional[int] = None
    misses: Optional[int] = None
    for line in uefi_text.splitlines():
        low = line.lower()
        if "[wmos]" not in low or "pagecache" not in low:
            continue
        m_hm = pat_hm.search(line)
        if m_hm:
            hits = int(m_hm.group(1))
            misses = int(m_hm.group(2))
            total = hits + misses
            if total > 0:
                ratio = round(hits / float(total), 4)
        m_r = pat_ratio.search(line)
        if m_r:
            val = float(m_r.group(1))
            if m_r.group(2) == "%" or val > 1.0:
                val = val / 100.0
            ratio = round(val, 4)
    return ratio, hits, misses


def _parse_zram_ratio(uefi_text: str) -> Optional[float]:
    pat_ratio = re.compile(
        r"(?:compression_ratio|comp_ratio|ratio)\s*=\s*([0-9]+(?:\.[0-9]+)?)x?",
        re.IGNORECASE,
    )
    pat_bytes = re.compile(
        r"(?:orig_bytes|raw_bytes|uncompressed_bytes|orig)\s*=\s*(\d+).*?"
        r"(?:comp_bytes|compressed_bytes|compr)\s*=\s*(\d+)",
        re.IGNORECASE,
    )
    pat_sav = re.compile(r"(?:savings_pct|savings)\s*=\s*([0-9]+(?:\.[0-9]+)?)%?", re.IGNORECASE)
    ratio: Optional[float] = None
    for line in uefi_text.splitlines():
        low = line.lower()
        if "[wmos]" not in low or "zram" not in low:
            continue
        m_r = pat_ratio.search(line)
        if m_r:
            ratio = round(float(m_r.group(1)), 3)
            continue
        m_b = pat_bytes.search(line)
        if m_b:
            orig_b = int(m_b.group(1))
            comp_b = int(m_b.group(2))
            if comp_b > 0:
                ratio = round(orig_b / float(comp_b), 3)
            continue
        m_s = pat_sav.search(line)
        if m_s:
            sav = float(m_s.group(1))
            if 0.0 <= sav < 100.0:
                ratio = round(100.0 / (100.0 - sav), 3)
    return ratio


def _parse_q8_llm_metrics(uefi_text: str) -> Tuple[Optional[float], Optional[bool]]:
    pat_tps_kv = re.compile(
        r"(?:tokens_per_sec|tok_per_sec|tok_s|tps)\s*=\s*([0-9]+(?:\.[0-9]+)?)",
        re.IGNORECASE,
    )
    pat_tps_unit = re.compile(r"([0-9]+(?:\.[0-9]+)?)\s*tok/s", re.IGNORECASE)
    pat_parity = re.compile(
        r"(?:kv_cache_parity|kv_parity|kv_cache)\s*=\s*(ok|pass|true|1|exact|fail|false|0|mismatch)",
        re.IGNORECASE,
    )
    tok_s: Optional[float] = None
    parity_ok: Optional[bool] = None
    for line in uefi_text.splitlines():
        low = line.lower()
        if "[wmos]" not in low:
            continue
        if not any(tag in low for tag in ("q8_0", "llm", "kv_cache", "kv_parity", "tok/s", "tok_s")):
            continue
        m_tps = pat_tps_kv.search(line) or pat_tps_unit.search(line)
        if m_tps:
            tok_s = round(float(m_tps.group(1)), 3)
        m_par = pat_parity.search(line)
        if m_par:
            val = m_par.group(1).lower()
            parity_ok = val in ("ok", "pass", "true", "1", "exact")
    return tok_s, parity_ok


def _resolve_footprint(path_str: str, log_text: str, log_key: str) -> Optional[int]:
    p = pathlib.Path(path_str)
    if p.is_file():
        return int(p.stat().st_size)
    m = re.search(rf"\b{re.escape(log_key)}\s*=\s*(\d+)", log_text)
    if m:
        return int(m.group(1))
    return None


def extract_metrics(
    uefi_text: str,
    aarch64_text: Optional[str] = None,
    iso_path: str = "dist/wmos.iso",
    aarch64_bin_path: str = "dist/wmos-aarch64.bin",
) -> BenchmarkMetrics:
    x86_pct, x86_ready, x86_panic_free, x86_fatal = _compute_boot_completeness(
        uefi_text, UEFI_BOOT_MILESTONES, UEFI_FATAL_MARKERS
    )

    if aarch64_text is not None:
        arm_eval = True
        arm_pct, arm_ready, arm_panic_free, arm_fatal = _compute_boot_completeness(
            aarch64_text, AARCH64_BOOT_MILESTONES, AARCH64_FATAL_MARKERS
        )
    else:
        arm_eval = False
        arm_pct = None
        arm_ready = None
        arm_panic_free = None
        arm_fatal = ()

    smp_online, smp_total = _parse_smp_cores(uefi_text)
    elf_pass, elf_fail = _parse_ring3_elf_counts(uefi_text)
    dirty_pct = _parse_dirty_rect_savings(uefi_text)
    pc_ratio, pc_hits, pc_misses = _parse_pagecache_hit_ratio(uefi_text)
    zram_ratio = _parse_zram_ratio(uefi_text)
    q8_tps, kv_parity = _parse_q8_llm_metrics(uefi_text)

    combined_logs = uefi_text + ("\n" + aarch64_text if aarch64_text else "")
    iso_bytes = _resolve_footprint(iso_path, combined_logs, "iso_bytes")
    arm_bin_bytes = _resolve_footprint(aarch64_bin_path, combined_logs, "aarch64_bin_bytes")

    return BenchmarkMetrics(
        x86_64_boot_completeness_pct=x86_pct,
        x86_64_boot_ready=x86_ready,
        x86_64_panic_free=x86_panic_free,
        x86_64_fatal_hits=x86_fatal,
        aarch64_evaluated=arm_eval,
        aarch64_boot_completeness_pct=arm_pct,
        aarch64_boot_ready=arm_ready,
        aarch64_panic_free=arm_panic_free,
        aarch64_fatal_hits=arm_fatal,
        smp_online_cores=smp_online,
        smp_total_cores=smp_total,
        ring3_elf_exit0_count=elf_pass,
        ring3_elf_nonzero_count=elf_fail,
        dirty_rect_savings_pct=dirty_pct,
        pagecache_hit_ratio=pc_ratio,
        pagecache_hits=pc_hits,
        pagecache_misses=pc_misses,
        zram_compression_ratio=zram_ratio,
        q8_0_tokens_per_sec=q8_tps,
        kv_cache_parity_ok=kv_parity,
        wmos_iso_bytes=iso_bytes,
        wmos_aarch64_bin_bytes=arm_bin_bytes,
    )


def evaluate_regressions(
    metrics: BenchmarkMetrics,
    thresholds: Dict[str, Dict[str, Any]],
) -> Tuple[RegressionCheck, ...]:
    metrics_dict = metrics.to_dict()
    results: List[RegressionCheck] = []

    for metric_name, rule in thresholds.items():
        optional = bool(rule.get("optional", False))
        measured = metrics_dict.get(metric_name)

        if measured is None:
            if optional:
                results.append(
                    RegressionCheck(
                        metric=metric_name,
                        status="PASS",
                        measured=None,
                        rule=dict(rule),
                        detail="optional metric absent in logs",
                    )
                )
            else:
                results.append(
                    RegressionCheck(
                        metric=metric_name,
                        status="MISSING",
                        measured=None,
                        rule=dict(rule),
                        detail="required metric missing from logs/artifacts",
                    )
                )
            continue

        reasons: List[str] = []
        if "eq" in rule and measured != rule["eq"]:
            reasons.append(f"measured={measured!r} != expected={rule['eq']!r}")
        if "min" in rule and isinstance(measured, (int, float)) and not isinstance(measured, bool):
            if float(measured) < float(rule["min"]):
                reasons.append(f"measured={measured} < min={rule['min']}")
        if "max" in rule and isinstance(measured, (int, float)) and not isinstance(measured, bool):
            if float(measured) > float(rule["max"]):
                reasons.append(f"measured={measured} > max={rule['max']}")
        if (
            "baseline" in rule
            and "max_drop_pct" in rule
            and isinstance(measured, (int, float))
            and not isinstance(measured, bool)
        ):
            floor_val = float(rule["baseline"]) * (1.0 - float(rule["max_drop_pct"]) / 100.0)
            if float(measured) < floor_val:
                reasons.append(
                    f"measured={measured} < baseline_floor={round(floor_val, 4)} "
                    f"(baseline={rule['baseline']}, max_drop_pct={rule['max_drop_pct']}%)"
                )
        if (
            "baseline" in rule
            and "max_growth_pct" in rule
            and isinstance(measured, (int, float))
            and not isinstance(measured, bool)
        ):
            ceil_val = float(rule["baseline"]) * (1.0 + float(rule["max_growth_pct"]) / 100.0)
            if float(measured) > ceil_val:
                reasons.append(
                    f"measured={measured} > baseline_ceil={round(ceil_val, 4)} "
                    f"(baseline={rule['baseline']}, max_growth_pct={rule['max_growth_pct']}%)"
                )

        if reasons:
            results.append(
                RegressionCheck(
                    metric=metric_name,
                    status="REGRESSION",
                    measured=measured,
                    rule=dict(rule),
                    detail="; ".join(reasons),
                )
            )
        else:
            results.append(
                RegressionCheck(
                    metric=metric_name,
                    status="PASS",
                    measured=measured,
                    rule=dict(rule),
                    detail="within threshold",
                )
            )

    return tuple(results)


def build_scorecard(
    uefi_text: str,
    uefi_log_path: str,
    aarch64_text: Optional[str] = None,
    aarch64_log_path: Optional[str] = None,
    iso_path: str = "dist/wmos.iso",
    aarch64_bin_path: str = "dist/wmos-aarch64.bin",
    thresholds: Optional[Dict[str, Dict[str, Any]]] = None,
    baseline_path: Optional[str] = None,
) -> BenchmarkScorecard:
    metrics = extract_metrics(
        uefi_text=uefi_text,
        aarch64_text=aarch64_text,
        iso_path=iso_path,
        aarch64_bin_path=aarch64_bin_path,
    )
    checks: Tuple[RegressionCheck, ...] = ()
    if thresholds is not None:
        checks = evaluate_regressions(metrics, thresholds)

    regressions_found = sum(1 for c in checks if c.status != "PASS")
    overall_ok = (
        metrics.x86_64_panic_free
        and (metrics.aarch64_panic_free is not False)
        and regressions_found == 0
    )

    return BenchmarkScorecard(
        schema_version=SCHEMA_VERSION,
        generated_utc=datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        uefi_log_path=uefi_log_path,
        aarch64_log_path=aarch64_log_path,
        iso_path=iso_path,
        aarch64_bin_path=aarch64_bin_path,
        metrics=metrics,
        baseline_path=baseline_path,
        regression_checks=checks,
        regressions_found=regressions_found,
        overall_status="PASS" if overall_ok else "FAIL",
    )


def _fmt_num(val: Optional[Any], suffix: str = "") -> str:
    if val is None:
        return "N/A"
    return f"{val}{suffix}"


def _fmt_bytes(val: Optional[int]) -> str:
    if val is None:
        return "N/A"
    mib = val / (1024.0 * 1024.0)
    return f"{val} B ({mib:.2f} MiB)"


def render_markdown_scorecard(card: BenchmarkScorecard) -> str:
    m = card.metrics
    lines: List[str] = [
        f"# WMOS OS Benchmark & Regression Scorecard ({card.overall_status})",
        "",
        f"- **Generated (UTC)**: `{card.generated_utc}`",
        f"- **UEFI Log**: `{card.uefi_log_path}`",
        f"- **ARM64 Log**: `{card.aarch64_log_path or 'N/A'}`",
        f"- **Baseline**: `{card.baseline_path or 'none'}`",
        f"- **Regressions Detected**: `{card.regressions_found}`",
        "",
        "## Core Engineering Metrics",
        "",
        "| Metric | Value | Notes |",
        "| :--- | :--- | :--- |",
        f"| x86_64 Boot-to-Ready | `{m.x86_64_boot_completeness_pct}%` | `ready={m.x86_64_boot_ready}`, `panic_free={m.x86_64_panic_free}` |",
        f"| ARM64 Boot-to-Ready | `{_fmt_num(m.aarch64_boot_completeness_pct, '%')}` | `evaluated={m.aarch64_evaluated}`, `panic_free={m.aarch64_panic_free}` |",
        f"| SMP Online Cores | `{_fmt_num(m.smp_online_cores)}` | `total={_fmt_num(m.smp_total_cores)}` |",
        f"| Ring-3 ELF `exit=0` Count | `{m.ring3_elf_exit0_count}` | `nonzero_exits={m.ring3_elf_nonzero_count}` |",
        f"| Dirty-Rect Pixel Savings | `{_fmt_num(m.dirty_rect_savings_pct, '%')}` | VirtIO-GPU / Framebuffer delta |",
        f"| PageCache Hit Ratio | `{_fmt_num(m.pagecache_hit_ratio)}` | `hits={_fmt_num(m.pagecache_hits)}`, `misses={_fmt_num(m.pagecache_misses)}` |",
        f"| zRAM Compression Ratio | `{_fmt_num(m.zram_compression_ratio, 'x')}` | In-memory compressed swap pages |",
        f"| Q8_0 LLM Throughput | `{_fmt_num(m.q8_0_tokens_per_sec, ' tok/s')}` | `kv_cache_parity_ok={m.kv_cache_parity_ok}` |",
        f"| `dist/wmos.iso` Footprint | `{_fmt_bytes(m.wmos_iso_bytes)}` | `{card.iso_path}` |",
        f"| `dist/wmos-aarch64.bin` Footprint | `{_fmt_bytes(m.wmos_aarch64_bin_bytes)}` | `{card.aarch64_bin_path}` |",
    ]

    if card.regression_checks:
        lines.extend(
            [
                "",
                "## Baseline Regression Checks",
                "",
                "| Metric | Status | Measured | Rule | Detail |",
                "| :--- | :--- | :--- | :--- | :--- |",
            ]
        )
        for chk in card.regression_checks:
            lines.append(
                f"| `{chk.metric}` | `{chk.status}` | `{chk.measured}` | "
                f"`{json.dumps(chk.rule, sort_keys=True)}` | {chk.detail} |"
            )

    if m.x86_64_fatal_hits or m.aarch64_fatal_hits:
        lines.extend(["", "## Fatal Kernel Markers", ""])
        for hit in m.x86_64_fatal_hits + m.aarch64_fatal_hits:
            lines.append(f"- `{hit}`")

    return "\n".join(lines) + "\n"


def load_baseline_thresholds(path: pathlib.Path) -> Dict[str, Dict[str, Any]]:
    raw = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(raw, dict):
        raise ValueError(f"Baseline JSON must be an object: {path}")
    raw_thresholds = raw.get("thresholds", raw)
    if not isinstance(raw_thresholds, dict):
        raise ValueError(f"Baseline 'thresholds' must be an object: {path}")
    cleaned: Dict[str, Dict[str, Any]] = {}
    for k, v in raw_thresholds.items():
        if k == "schema_version":
            continue
        if not isinstance(v, dict):
            raise ValueError(f"Threshold rule for '{k}' must be a JSON object")
        cleaned[str(k)] = dict(v)
    return cleaned


def build_baseline_from_metrics(metrics: BenchmarkMetrics) -> Dict[str, Any]:
    thresholds: Dict[str, Dict[str, Any]] = {
        "x86_64_boot_completeness_pct": {"min": metrics.x86_64_boot_completeness_pct},
        "x86_64_panic_free": {"eq": True},
        "ring3_elf_exit0_count": {"min": metrics.ring3_elf_exit0_count},
        "ring3_elf_nonzero_count": {"max": 0},
    }
    if metrics.aarch64_boot_completeness_pct is not None:
        thresholds["aarch64_boot_completeness_pct"] = {"min": metrics.aarch64_boot_completeness_pct}
        thresholds["aarch64_panic_free"] = {"eq": True}
    if metrics.smp_online_cores is not None:
        thresholds["smp_online_cores"] = {"min": metrics.smp_online_cores}
    if metrics.dirty_rect_savings_pct is not None:
        thresholds["dirty_rect_savings_pct"] = {
            "min": round(metrics.dirty_rect_savings_pct * 0.9, 2),
            "baseline": metrics.dirty_rect_savings_pct,
            "max_drop_pct": 10.0,
        }
    if metrics.pagecache_hit_ratio is not None:
        thresholds["pagecache_hit_ratio"] = {
            "min": round(metrics.pagecache_hit_ratio * 0.9, 4),
            "baseline": metrics.pagecache_hit_ratio,
            "max_drop_pct": 10.0,
        }
    if metrics.zram_compression_ratio is not None:
        thresholds["zram_compression_ratio"] = {
            "min": round(metrics.zram_compression_ratio * 0.9, 3),
            "baseline": metrics.zram_compression_ratio,
            "max_drop_pct": 10.0,
        }
    if metrics.q8_0_tokens_per_sec is not None:
        thresholds["q8_0_tokens_per_sec"] = {
            "min": round(metrics.q8_0_tokens_per_sec * 0.85, 3),
            "baseline": metrics.q8_0_tokens_per_sec,
            "max_drop_pct": 15.0,
        }
    if metrics.kv_cache_parity_ok is not None:
        thresholds["kv_cache_parity_ok"] = {"eq": metrics.kv_cache_parity_ok}
    if metrics.wmos_iso_bytes is not None:
        thresholds["wmos_iso_bytes"] = {
            "baseline": metrics.wmos_iso_bytes,
            "max_growth_pct": 10.0,
        }
    if metrics.wmos_aarch64_bin_bytes is not None:
        thresholds["wmos_aarch64_bin_bytes"] = {
            "baseline": metrics.wmos_aarch64_bin_bytes,
            "max_growth_pct": 10.0,
        }
    return {
        "schema_version": BASELINE_SCHEMA_VERSION,
        "thresholds": thresholds,
    }


def _build_selftest_fixtures() -> Tuple[str, str, Dict[str, Any]]:
    uefi_lines = [
        "[wmos] boot ok (v50.0.0)",
        "[wmos] smp ok cpus=4/4",
        "[wmos] pagecache selftest ok hits=84 misses=16 writebacks=4 evictions=2 huge2m=ok",
        "[wmos] zram selftest ok orig_bytes=65536 comp_bytes=20480 ratio=3.20x",
        "[wmos] dirty-rect flush ok dirty_px=12288 total_px=98304 savings=87.5%",
        "[wmos] q8_0 bench ok tok_s=24.50 kv_cache_parity=ok",
        "[wmos] user elf exit=0",
        "[wmos] bin exec ok cmd=myhello path=/disk/bin/myhello.elf exit=0",
        "[wmos] vmtest ok exit=0",
        "[wmos] forktest ok exit=0 cow_faults=2",
        "[wmos] sigtest ok exit=0 pty=ok",
        "[wmos] bin exec ok cmd=oss_ltp_stress path=/disk/bin/oss_ltp_stress.elf exit=0",
        "[wmos] desktop rendered",
        "[wmos] ready",
    ]
    arm_lines = [
        "[wmos-arm64] boot ok (v50.0.0)",
        "[wmos-arm64] el=1",
        "[wmos-arm64] smp ok cpus=2/2",
        "[wmos-arm64] virtio-gpu ok 640x480",
        "[wmos-arm64] desktop rendered",
        "[wmos-arm64] ready",
    ]
    baseline = {
        "schema_version": BASELINE_SCHEMA_VERSION,
        "thresholds": {
            "x86_64_boot_completeness_pct": {"min": 100.0},
            "x86_64_panic_free": {"eq": True},
            "aarch64_boot_completeness_pct": {"min": 100.0},
            "aarch64_panic_free": {"eq": True},
            "smp_online_cores": {"min": 4},
            "ring3_elf_exit0_count": {"min": 6},
            "ring3_elf_nonzero_count": {"max": 0},
            "dirty_rect_savings_pct": {"min": 75.0, "baseline": 87.5, "max_drop_pct": 15.0},
            "pagecache_hit_ratio": {"min": 0.75, "baseline": 0.84, "max_drop_pct": 12.0},
            "zram_compression_ratio": {"min": 2.5, "baseline": 3.2, "max_drop_pct": 20.0},
            "q8_0_tokens_per_sec": {"min": 18.0, "baseline": 24.5, "max_drop_pct": 25.0},
            "kv_cache_parity_ok": {"eq": True},
            "wmos_iso_bytes": {"max": 1048576, "baseline": 524288, "max_growth_pct": 25.0},
            "wmos_aarch64_bin_bytes": {"max": 524288, "baseline": 262144, "max_growth_pct": 25.0},
        },
    }
    return "\n".join(uefi_lines) + "\n", "\n".join(arm_lines) + "\n", baseline


def run_self_test() -> int:
    uefi_text, arm_text, baseline_doc = _build_selftest_fixtures()

    with tempfile.TemporaryDirectory(prefix="wmos_bench_selftest_") as tmpdir:
        tmp = pathlib.Path(tmpdir)
        uefi_p = tmp / "qemu-uefi.log"
        arm_p = tmp / "qemu-aarch64.log"
        iso_p = tmp / "wmos.iso"
        arm_bin_p = tmp / "wmos-aarch64.bin"
        base_p = tmp / "baseline.json"
        json_out = tmp / "scorecard.json"
        md_out = tmp / "scorecard.md"

        uefi_p.write_text(uefi_text, encoding="utf-8")
        arm_p.write_text(arm_text, encoding="utf-8")
        iso_p.write_bytes(b"ISO" * (524288 // 3 + 1))
        iso_p.write_bytes(b"\x00" * 524288)
        arm_bin_p.write_bytes(b"\x00" * 262144)
        base_p.write_text(json.dumps(baseline_doc, indent=2) + "\n", encoding="utf-8")

        # 1. Positive pass run
        rc_ok = run_cli(
            [
                "measure",
                "--uefi-log", str(uefi_p),
                "--aarch64-log", str(arm_p),
                "--iso-path", str(iso_p),
                "--aarch64-bin", str(arm_bin_p),
                "--baseline", str(base_p),
                "--check-regressions",
                "--json-out", str(json_out),
                "--md-out", str(md_out),
                "--quiet",
            ]
        )
        if rc_ok != 0 or not json_out.is_file() or not md_out.is_file():
            sys.stderr.write(f"SELFTEST FAIL: positive run returned {rc_ok}\n")
            return 1

        parsed_json = json.loads(json_out.read_text(encoding="utf-8"))
        m = parsed_json["metrics"]
        if (
            parsed_json["summary"]["overall_status"] != "PASS"
            or parsed_json["summary"]["regressions_found"] != 0
            or m["x86_64_boot_completeness_pct"] != 100.0
            or m["aarch64_boot_completeness_pct"] != 100.0
            or m["smp_online_cores"] != 4
            or m["ring3_elf_exit0_count"] != 6
            or m["dirty_rect_savings_pct"] != 87.5
            or m["pagecache_hit_ratio"] != 0.84
            or m["zram_compression_ratio"] != 3.2
            or m["q8_0_tokens_per_sec"] != 24.5
            or m["kv_cache_parity_ok"] is not True
            or m["wmos_iso_bytes"] != 524288
            or m["wmos_aarch64_bin_bytes"] != 262144
        ):
            sys.stderr.write(f"SELFTEST FAIL: unexpected positive metrics: {parsed_json}\n")
            return 1

        md_text = md_out.read_text(encoding="utf-8")
        if "Q8_0 LLM Throughput" not in md_text or "24.5 tok/s" not in md_text:
            sys.stderr.write("SELFTEST FAIL: markdown scorecard missing expected Q8_0 row\n")
            return 1

        # 2. Negative regression: Q8_0 throughput drop + KV-cache parity fail
        reg1_p = tmp / "qemu-uefi-reg1.log"
        reg1_text = uefi_text.replace(
            "tok_s=24.50 kv_cache_parity=ok",
            "tok_s=9.25 kv_cache_parity=fail",
        )
        reg1_p.write_text(reg1_text, encoding="utf-8")
        rc_reg1 = run_cli(
            [
                "measure",
                "--uefi-log", str(reg1_p),
                "--aarch64-log", str(arm_p),
                "--iso-path", str(iso_p),
                "--aarch64-bin", str(arm_bin_p),
                "--baseline", str(base_p),
                "--check-regressions",
                "--json-out", str(json_out),
                "--quiet",
            ]
        )
        if rc_reg1 == 0:
            sys.stderr.write("SELFTEST FAIL: Q8_0 + KV-cache regression was not rejected\n")
            return 1
        reg1_json = json.loads(json_out.read_text(encoding="utf-8"))
        reg1_failed = {
            c["metric"] for c in reg1_json["regression_checks"] if c["status"] != "PASS"
        }
        if not {"q8_0_tokens_per_sec", "kv_cache_parity_ok"}.issubset(reg1_failed):
            sys.stderr.write(f"SELFTEST FAIL: expected Q8_0/KV failures, got {reg1_failed}\n")
            return 1

        # 3. Negative regression: PageCache hit ratio + zRAM + Dirty-Rect drop + ISO bloat
        reg2_p = tmp / "qemu-uefi-reg2.log"
        reg2_text = (
            uefi_text.replace("hits=84 misses=16", "hits=20 misses=80")
            .replace("ratio=3.20x", "ratio=1.10x")
            .replace("savings=87.5%", "savings=40.0%")
        )
        reg2_p.write_text(reg2_text, encoding="utf-8")
        iso_p.write_bytes(b"\x00" * 900000)
        rc_reg2 = run_cli(
            [
                "measure",
                "--uefi-log", str(reg2_p),
                "--aarch64-log", str(arm_p),
                "--iso-path", str(iso_p),
                "--aarch64-bin", str(arm_bin_p),
                "--baseline", str(base_p),
                "--check-regressions",
                "--json-out", str(json_out),
                "--quiet",
            ]
        )
        if rc_reg2 == 0:
            sys.stderr.write("SELFTEST FAIL: PageCache/zRAM/DirtyRect/ISO regressions not rejected\n")
            return 1
        reg2_json = json.loads(json_out.read_text(encoding="utf-8"))
        reg2_failed = {
            c["metric"] for c in reg2_json["regression_checks"] if c["status"] != "PASS"
        }
        expected_reg2 = {
            "pagecache_hit_ratio",
            "zram_compression_ratio",
            "dirty_rect_savings_pct",
            "wmos_iso_bytes",
        }
        if not expected_reg2.issubset(reg2_failed):
            sys.stderr.write(f"SELFTEST FAIL: missing expected regressions {expected_reg2 - reg2_failed}\n")
            return 1

        # 4. Negative regression: kernel panic injected
        iso_p.write_bytes(b"\x00" * 524288)
        panic_p = tmp / "qemu-uefi-panic.log"
        panic_p.write_text(uefi_text + "[wmos] PANIC: synthetic fault\n", encoding="utf-8")
        rc_panic = run_cli(
            [
                "measure",
                "--uefi-log", str(panic_p),
                "--aarch64-log", str(arm_p),
                "--iso-path", str(iso_p),
                "--aarch64-bin", str(arm_bin_p),
                "--baseline", str(base_p),
                "--check-regressions",
                "--quiet",
            ]
        )
        if rc_panic == 0:
            sys.stderr.write("SELFTEST FAIL: kernel PANIC did not trigger failure\n")
            return 1

    print(
        "WMOS_BENCH_SUITE_SELFTEST_PASS positive=ok negative_q8_kv=ok "
        "negative_mem_gfx_iso=ok negative_panic=ok"
    )
    return 0


def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WMOS Reproducible OS Benchmark & CI Regression Tracker"
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in positive and negative regression self-tests",
    )

    subparsers = parser.add_subparsers(dest="command")
    measure_p = subparsers.add_parser(
        "measure",
        help="Parse QEMU logs & artifacts and optionally check baseline regressions",
    )
    measure_p.add_argument(
        "--uefi-log",
        required=True,
        help="Path to x86_64 UEFI QEMU serial log",
    )
    measure_p.add_argument(
        "--aarch64-log",
        default=None,
        help="Optional path to ARM64 QEMU serial log",
    )
    measure_p.add_argument(
        "--iso-path",
        default="dist/wmos.iso",
        help="Path to dist/wmos.iso artifact (default: dist/wmos.iso)",
    )
    measure_p.add_argument(
        "--aarch64-bin",
        default="dist/wmos-aarch64.bin",
        help="Path to dist/wmos-aarch64.bin artifact (default: dist/wmos-aarch64.bin)",
    )
    measure_p.add_argument(
        "--baseline",
        default=None,
        help="Path to baseline JSON threshold file",
    )
    measure_p.add_argument(
        "--check-regressions",
        action="store_true",
        help="Evaluate regression thresholds and exit non-zero on regression",
    )
    measure_p.add_argument(
        "--write-baseline",
        default=None,
        help="Write a baseline threshold JSON generated from measured metrics",
    )
    measure_p.add_argument(
        "--json-out",
        default=None,
        help="Output JSON scorecard path",
    )
    measure_p.add_argument(
        "--md-out",
        default=None,
        help="Output Markdown scorecard path",
    )
    measure_p.add_argument(
        "--quiet",
        action="store_true",
        help="Suppress stdout summary output",
    )
    return parser


def _handle_measure(args: argparse.Namespace) -> int:
    uefi_path = pathlib.Path(args.uefi_log)
    if not uefi_path.is_file():
        sys.stderr.write(f"ERROR: UEFI serial log not found: {uefi_path}\n")
        return 2
    uefi_text = uefi_path.read_text(encoding="utf-8", errors="replace")

    arm_text: Optional[str] = None
    arm_path_str: Optional[str] = args.aarch64_log
    if args.aarch64_log is not None:
        arm_path = pathlib.Path(args.aarch64_log)
        if not arm_path.is_file():
            sys.stderr.write(f"ERROR: ARM64 serial log not found: {arm_path}\n")
            return 2
        arm_text = arm_path.read_text(encoding="utf-8", errors="replace")
    else:
        default_arm = pathlib.Path("dist/qemu-aarch64.log")
        if default_arm.is_file():
            arm_path_str = str(default_arm)
            arm_text = default_arm.read_text(encoding="utf-8", errors="replace")

    thresholds: Optional[Dict[str, Dict[str, Any]]] = None
    baseline_path_str: Optional[str] = args.baseline
    if args.baseline is not None:
        base_p = pathlib.Path(args.baseline)
        if not base_p.is_file():
            sys.stderr.write(f"ERROR: Baseline JSON not found: {base_p}\n")
            return 2
        try:
            thresholds = load_baseline_thresholds(base_p)
        except (ValueError, json.JSONDecodeError) as exc:
            sys.stderr.write(f"ERROR: Invalid baseline JSON ({base_p}): {exc}\n")
            return 2
    elif args.check_regressions:
        thresholds = dict(DEFAULT_BASELINE_THRESHOLDS)
        baseline_path_str = "<built-in-default>"

    scorecard = build_scorecard(
        uefi_text=uefi_text,
        uefi_log_path=str(uefi_path),
        aarch64_text=arm_text,
        aarch64_log_path=arm_path_str,
        iso_path=args.iso_path,
        aarch64_bin_path=args.aarch64_bin,
        thresholds=thresholds,
        baseline_path=baseline_path_str,
    )

    if args.write_baseline:
        wb_path = pathlib.Path(args.write_baseline)
        wb_path.parent.mkdir(parents=True, exist_ok=True)
        wb_path.write_text(
            json.dumps(build_baseline_from_metrics(scorecard.metrics), indent=2) + "\n",
            encoding="utf-8",
        )

    if args.json_out:
        out_json = pathlib.Path(args.json_out)
        out_json.parent.mkdir(parents=True, exist_ok=True)
        out_json.write_text(
            json.dumps(scorecard.to_dict(), indent=2) + "\n",
            encoding="utf-8",
        )

    if args.md_out:
        out_md = pathlib.Path(args.md_out)
        out_md.parent.mkdir(parents=True, exist_ok=True)
        out_md.write_text(render_markdown_scorecard(scorecard), encoding="utf-8")

    if not args.quiet:
        m = scorecard.metrics
        print(
            f"WMOS_BENCH_SUITE status={scorecard.overall_status} "
            f"boot_x86={m.x86_64_boot_completeness_pct}% "
            f"boot_arm64={m.aarch64_boot_completeness_pct} "
            f"smp={m.smp_online_cores} elf_pass={m.ring3_elf_exit0_count} "
            f"regressions={scorecard.regressions_found}"
        )

    if (args.check_regressions or args.baseline is not None) and scorecard.overall_status != "PASS":
        return 1
    if not scorecard.metrics.x86_64_panic_free or scorecard.metrics.aarch64_panic_free is False:
        return 1
    return 0


def run_cli(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return run_self_test()
    if args.command == "measure":
        return _handle_measure(args)

    parser.print_help()
    return 2


def main() -> int:
    return run_cli()


if __name__ == "__main__":
    sys.exit(main())
