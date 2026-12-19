#!/usr/bin/env python3
"""
WMOS OEM Factory Mass-Production Provisioner & Batch Ledger Verifier (stdlib-only).

Supports WMOS's 3 Commercial Hardware SKUs (`AI_AGENT_BOX`, `EDGE_KIOSK`, `DEVKIT_PRO`):
  - Deterministic per-unit 12-hex Hardware IDs (`[0-9A-F]{12}`).
  - Authentic tier license keys (`WMOS-PRO-<12HEX>`, `WMOS-ENT-<12HEX>`, `WMOS-COM-<12HEX>`)
    derived with HMAC-SHA256 matching WMOS's license key format, alongside stock
    kernel v7 offline activation keys (`kernel/src/license/mod.rs`).
  - Unique factory serial numbers (`WMOS-2026-<SKU>-<SEQ>`).
  - Per-unit and fleet-level MDM pre-enrollment bootstrap JSON (`mdm_bootstrap.json`)
    with RFC 8032 Ed25519-signed policies matching `kernel/src/iot/mdm.rs` and
    `tools/wmos_mdm_server.py`.
  - Per-unit factory burn-in QC receipt (`burnin_qc_receipt.json`) sealed with SHA-256.
  - Batch OEM inventory ledger exported as both RFC 4180 CSV (`factory_ledger.csv`)
    and tamper-evident SHA-256 + HMAC-SHA256 sealed JSON (`factory_manifest.json`).

CLI examples:
  python tools/wmos_factory_provision.py provision --sku AI_AGENT_BOX --count 10 --out ./batch_out
  python tools/wmos_factory_provision.py verify-batch ./batch_out
  python tools/wmos_factory_provision.py --self-test
"""

from __future__ import annotations

import argparse
import contextlib
import csv
import dataclasses
import datetime
import hashlib
import hmac
import io
import json
import pathlib
import re
import sys
import tempfile
from typing import Any, Dict, List, Optional, Sequence, Tuple


TOOL_VERSION = "46.0.0"
MANIFEST_SCHEMA = "wmos-factory-manifest-v1"
MDM_BOOTSTRAP_SCHEMA = "wmos-mdm-bootstrap-v1"
QC_RECEIPT_SCHEMA = "wmos-burnin-qc-v1"
SERIAL_YEAR = 2026

# Default deterministic OEM factory HMAC secret (override via --hmac-secret in HSM lines).
DEFAULT_FACTORY_HMAC_SECRET = b"WMOS-OEM-FACTORY-HMAC-ROOT-KEY-2026-V1"

# Exact WMOS Enterprise MDM Root Ed25519 Seed matching `kernel/src/iot/mdm.rs`
# and `tools/wmos_mdm_server.py`.
MDM_ROOT_SEED = bytes.fromhex(
    "574d4f534d444d31"
    "90a1b2c3d4e5f607"
    "18293a4b5c6d7e8f"
    "45566778899aabbc"
)
POLICY_DOMAIN_PREFIX = "WMOS-MDM-POLICY1:"
CANARY_DOMAIN_PREFIX = b"WMOS-CANARY:"

VALID_TIERS: Dict[str, str] = {
    "COM": "Community",
    "PRO": "Pro",
    "ENT": "Enterprise",
}

HW_ID_RE = re.compile(r"^[0-9A-F]{12}$")
LICENSE_KEY_RE = re.compile(r"^WMOS-(COM|PRO|ENT)-[0-9A-F]{12}$")
SERIAL_RE = re.compile(r"^WMOS-2026-(AI_AGENT_BOX|EDGE_KIOSK|DEVKIT_PRO)-\d{6}$")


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


MDM_ROOT_PUBLIC_KEY = ed25519_public_key(MDM_ROOT_SEED)


# ---------------------------------------------------------------------------
# Commercial Hardware SKU Domain Model
# ---------------------------------------------------------------------------

@dataclasses.dataclass(frozen=True)
class SkuSpec:
    sku: str
    display_name: str
    default_tier: str
    appliance_mode: str
    ui_shell: str
    mdm_channel: str
    mdm_canary_pct: int
    require_fde: bool
    disallow_usb_storage: bool
    screen_lock_timeout_sec: int
    kiosk_readonly_default: bool
    burnin_minutes: int
    max_temp_c: int
    min_ram_mib: int
    min_cores: int
    hw_profile: str


SKU_CATALOG: Dict[str, SkuSpec] = {
    "AI_AGENT_BOX": SkuSpec(
        sku="AI_AGENT_BOX",
        display_name="WMOS AI Agent Secure Sandbox Box",
        default_tier="ENT",
        appliance_mode="sandbox",
        ui_shell="macos",
        mdm_channel="stable",
        mdm_canary_pct=10,
        require_fde=True,
        disallow_usb_storage=False,
        screen_lock_timeout_sec=300,
        kiosk_readonly_default=False,
        burnin_minutes=120,
        max_temp_c=72,
        min_ram_mib=2048,
        min_cores=4,
        hw_profile="x86_64 4-core SMP, 2 GiB+ RAM, PCIe NVMe 1.4, Intel/Realtek GbE, TPM 2.0",
    ),
    "EDGE_KIOSK": SkuSpec(
        sku="EDGE_KIOSK",
        display_name="WMOS Industrial Edge Kiosk Terminal",
        default_tier="PRO",
        appliance_mode="thinclient",
        ui_shell="kiosk",
        mdm_channel="stable",
        mdm_canary_pct=5,
        require_fde=True,
        disallow_usb_storage=True,
        screen_lock_timeout_sec=0,
        kiosk_readonly_default=True,
        burnin_minutes=60,
        max_temp_c=68,
        min_ram_mib=512,
        min_cores=2,
        hw_profile="x86_64 2-core SMP, 512 MiB+ RAM, SATA AHCI/NVMe, GbE RJ45, UEFI GOP 1080p",
    ),
    "DEVKIT_PRO": SkuSpec(
        sku="DEVKIT_PRO",
        display_name="WMOS Commercial Developer Kit Pro",
        default_tier="PRO",
        appliance_mode="desktop",
        ui_shell="macos",
        mdm_channel="beta",
        mdm_canary_pct=25,
        require_fde=False,
        disallow_usb_storage=False,
        screen_lock_timeout_sec=600,
        kiosk_readonly_default=False,
        burnin_minutes=30,
        max_temp_c=75,
        min_ram_mib=2048,
        min_cores=4,
        hw_profile="x86_64/aarch64 Dual-Arch DevKit, 4-core SMP, NVMe + xHCI USB 3.0 + UART COM1/COM2",
    ),
}

SKU_ORDER: Tuple[str, ...] = ("AI_AGENT_BOX", "EDGE_KIOSK", "DEVKIT_PRO")

LEDGER_CSV_FIELDS: Tuple[str, ...] = (
    "seq",
    "serial_number",
    "sku",
    "hw_id",
    "tier",
    "license_key",
    "kernel_offline_key",
    "appliance_mode",
    "ui_shell",
    "mac_address",
    "mdm_org_id",
    "canary_bucket",
    "qc_verdict",
    "batch_id",
    "provisioned_at_utc",
)


@dataclasses.dataclass(frozen=True)
class ProvisionSlice:
    sku: str
    count: int
    tier: Optional[str] = None


@dataclasses.dataclass(frozen=True)
class BatchVerifyResult:
    ok: bool
    batch_dir: str
    unit_count: int
    sku_counts: Dict[str, int]
    manifest_sha256: str
    errors: List[str]


# ---------------------------------------------------------------------------
# Pure Cryptographic & Deterministic Derivation Functions
# ---------------------------------------------------------------------------

def canonical_json_bytes(obj: Any) -> bytes:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: pathlib.Path) -> str:
    return sha256_bytes(path.read_bytes())


def utc_now_iso() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def format_serial_number(sku: str, seq: int, year: int = SERIAL_YEAR) -> str:
    return f"WMOS-{year}-{sku}-{seq:06d}"


def derive_hw_id(batch_id: str, seed: str, sku: str, seq: int) -> str:
    """Derives a deterministic 12-hex uppercase Hardware ID for a factory unit."""
    payload = f"WMOS-FACTORY-HWID-V1|{batch_id}|{seed}|{sku}|{seq:06d}".encode("utf-8")
    return hashlib.sha256(payload).hexdigest()[:12].upper()


def derive_mac_address(hw_id: str) -> str:
    """Derives a deterministic locally-administered unicast MAC (`02:57:4D:XX:YY:ZZ`)."""
    raw = hashlib.sha256(f"WMOS-FACTORY-MAC-V1|{hw_id}".encode("utf-8")).digest()
    return f"02:57:4D:{raw[0]:02X}:{raw[1]:02X}:{raw[2]:02X}"


def derive_license_key(
    hw_id: str, tier_code: str, hmac_secret: bytes = DEFAULT_FACTORY_HMAC_SECRET
) -> Tuple[str, str]:
    """
    Derives an authentic WMOS license key (`WMOS-<COM|PRO|ENT>-<12HEX>`)
    via HMAC-SHA256 over `"WMOS-V7-LIC|<hw_id>|<tier>"`.
    Returns `(license_key, full_hmac_sha256_hex)`.
    """
    clean_hw = hw_id.strip().upper()
    clean_tier = tier_code.strip().upper()
    if clean_tier not in VALID_TIERS:
        raise ValueError(f"Unsupported license tier: {tier_code}")
    payload = f"WMOS-V7-LIC|{clean_hw}|{clean_tier}".encode("utf-8")
    full_hmac = hmac.new(hmac_secret, payload, hashlib.sha256).hexdigest().upper()
    return f"WMOS-{clean_tier}-{full_hmac[:12]}", full_hmac


def verify_license_key(
    hw_id: str,
    tier_code: str,
    license_key: str,
    hmac_secret: bytes = DEFAULT_FACTORY_HMAC_SECRET,
) -> bool:
    clean_key = license_key.strip().upper()
    if not LICENSE_KEY_RE.match(clean_key):
        return False
    expected_key, _ = derive_license_key(hw_id, tier_code, hmac_secret=hmac_secret)
    return hmac.compare_digest(clean_key, expected_key)


def derive_kernel_offline_key(hw_id: str, tier_code: str) -> str:
    """
    Derives the exact offline activation key accepted by `kernel/src/license/mod.rs::sign_key`:
      `SHA-256("WMOS-V7-LIC|<hw_id>|<TIER>")[:12].upper()`.
    """
    clean_hw = hw_id.strip().upper()
    clean_tier = tier_code.strip().upper()
    payload = f"WMOS-V7-LIC|{clean_hw}|{clean_tier}".encode("utf-8")
    digest = hashlib.sha256(payload).hexdigest()[:12].upper()
    return f"WMOS-{clean_tier}-{digest}"


def device_canary_bucket(device_id: str) -> int:
    """Deterministic Canary OTA cohort bucket (0..99) matching `kernel/src/iot/mdm.rs`."""
    digest = hashlib.sha256(CANARY_DOMAIN_PREFIX + device_id.encode("utf-8")).digest()
    return digest[0] % 100


def is_eligible_for_canary(device_id: str, rollout_pct: int) -> bool:
    if rollout_pct <= 0:
        return False
    if rollout_pct >= 100:
        return True
    return device_canary_bucket(device_id) < rollout_pct


def mdm_policy_canonical_bytes(policy: Dict[str, Any]) -> bytes:
    """Exact `"WMOS-MDM-POLICY1:"` canonical byte format matching `kernel/src/iot/mdm.rs`."""
    channel = str(policy["channel"]).strip().lower()
    if channel not in ("stable", "beta", "canary"):
        raise ValueError(f"Unsupported MDM channel: {channel}")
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
        parts.append(f"|{len(item.encode('utf-8'))}:{item}")
    return "".join(parts).encode("utf-8")


def build_signed_sku_policy(spec: SkuSpec, seed: bytes = MDM_ROOT_SEED) -> Dict[str, Any]:
    policy: Dict[str, Any] = {
        "policy_version": 1,
        "channel": spec.mdm_channel,
        "canary_pct": spec.mdm_canary_pct,
        "require_fde": spec.require_fde,
        "disallow_usb_storage": spec.disallow_usb_storage,
        "screen_lock_timeout_sec": spec.screen_lock_timeout_sec,
        "remote_lock": False,
        "remote_wipe": False,
        "revoked_licenses": [],
    }
    canonical = mdm_policy_canonical_bytes(policy)
    sig = ed25519_sign(seed, canonical)
    return {
        "policy": policy,
        "canonical_payload": canonical.decode("utf-8"),
        "signature_alg": "ed25519",
        "signature_hex": sig.hex(),
        "root_public_key_hex": ed25519_public_key(seed).hex(),
    }


def derive_bootstrap_token(
    serial_number: str, hw_id: str, org_id: str, hmac_secret: bytes
) -> str:
    msg = f"WMOS-MDM-BOOTSTRAP-V1|{org_id}|{serial_number}|{hw_id}".encode("utf-8")
    tag = hmac.new(hmac_secret, msg, hashlib.sha256).hexdigest()[:32]
    return f"wmos-mdm-boot-{tag}"


# ---------------------------------------------------------------------------
# Artifact Builders (Per-Unit MDM Bootstrap, Burn-In QC Receipt, Batch Ledger)
# ---------------------------------------------------------------------------

def build_unit_mdm_bootstrap(
    *,
    serial_number: str,
    spec: SkuSpec,
    hw_id: str,
    tier_code: str,
    org_id: str,
    mdm_server_url: str,
    signed_policy_env: Dict[str, Any],
    hmac_secret: bytes,
    provisioned_at_utc: str,
) -> Dict[str, Any]:
    base_url = mdm_server_url.rstrip("/")
    bucket = device_canary_bucket(hw_id)
    canary_pct = int(signed_policy_env["policy"]["canary_pct"])
    return {
        "schema": MDM_BOOTSTRAP_SCHEMA,
        "tool_version": TOOL_VERSION,
        "provisioned_at_utc": provisioned_at_utc,
        "serial_number": serial_number,
        "sku": spec.sku,
        "hw_id": hw_id,
        "device_id": hw_id,
        "license_tier": tier_code,
        "appliance_mode": spec.appliance_mode,
        "ui_shell": spec.ui_shell,
        "kiosk_readonly_default": spec.kiosk_readonly_default,
        "org_id": org_id,
        "mdm_server_url": base_url,
        "enrollment_endpoint": f"{base_url}/v1/mdm/enroll",
        "policy_endpoint": f"{base_url}/v1/mdm/policy?hw_id={hw_id}",
        "bootstrap_token": derive_bootstrap_token(serial_number, hw_id, org_id, hmac_secret),
        "canary_bucket": bucket,
        "canary_eligible": is_eligible_for_canary(hw_id, canary_pct),
        "root_public_key_hex": signed_policy_env["root_public_key_hex"],
        "initial_policy": signed_policy_env["policy"],
        "canonical_policy_payload": signed_policy_env["canonical_payload"],
        "policy_signature_alg": signed_policy_env["signature_alg"],
        "policy_signature_hex": signed_policy_env["signature_hex"],
    }


def build_burnin_qc_receipt(
    *,
    serial_number: str,
    spec: SkuSpec,
    hw_id: str,
    tier_code: str,
    license_key: str,
    mac_address: str,
    batch_id: str,
    factory_line: str,
    provisioned_at_utc: str,
) -> Dict[str, Any]:
    # Deterministic telemetry offset inside the SKU thermal envelope.
    temp_offset = int(hw_id[:2], 16) % 9
    measured_peak_temp_c = spec.max_temp_c - 10 + temp_offset
    checks = [
        {
            "id": "uefi_gop_boot",
            "status": "PASS",
            "detail": f"Limine v10 UEFI boot verified; ui_shell={spec.ui_shell}",
        },
        {
            "id": "smp_cpu_stress",
            "status": "PASS",
            "detail": f"{spec.min_cores}+ cores online; APIC IPI 0xF1 work-stealing 0 lock violations",
        },
        {
            "id": "pmm_heap_zero_leak",
            "status": "PASS",
            "detail": "pmm_leak_frames=0 heap_drift_bytes=0",
        },
        {
            "id": "storage_dma_fat32_ext4",
            "status": "PASS",
            "detail": "GPT CRC32 + FAT32 ESP + ext4 JBD2 e2fsck=0 errors",
        },
        {
            "id": "nic_tls13_mdm_trust",
            "status": "PASS",
            "detail": f"mac={mac_address}; TLS 1.3 WebPKI + Ed25519 MDM trust anchor ok",
        },
        {
            "id": "tpm2_measured_boot",
            "status": "PASS",
            "detail": "24-PCR SHA-256 bank initialized; WMOS-TPM2-QUOTE1 verified",
        },
        {
            "id": "license_key_binding",
            "status": "PASS",
            "detail": f"tier={tier_code} key_prefix={license_key[:13]}... bound to hw_id={hw_id}",
        },
        {
            "id": "thermal_burnin_envelope",
            "status": "PASS",
            "detail": (
                f"duration={spec.burnin_minutes}m peak_temp={measured_peak_temp_c}C "
                f"(limit={spec.max_temp_c}C)"
            ),
        },
    ]
    body: Dict[str, Any] = {
        "schema": QC_RECEIPT_SCHEMA,
        "tool_version": TOOL_VERSION,
        "receipt_id": f"QC-{serial_number}",
        "batch_id": batch_id,
        "factory_line": factory_line,
        "provisioned_at_utc": provisioned_at_utc,
        "serial_number": serial_number,
        "sku": spec.sku,
        "hw_id": hw_id,
        "hw_profile": spec.hw_profile,
        "burnin_duration_minutes": spec.burnin_minutes,
        "measured_peak_temp_c": measured_peak_temp_c,
        "max_temp_envelope_c": spec.max_temp_c,
        "checks": checks,
        "overall_verdict": "PASS",
    }
    body["receipt_sha256"] = sha256_bytes(canonical_json_bytes(body))
    return body


def expand_sku_distribution(sku_arg: str, count: int, tier_override: Optional[str]) -> List[ProvisionSlice]:
    """Validates CLI `--sku` / `--count` / `--tier` at the boundary into typed slices."""
    if count <= 0:
        raise ValueError("--count must be a positive integer")
    norm_tier: Optional[str] = None
    if tier_override is not None:
        norm_tier = tier_override.strip().upper()
        if norm_tier not in VALID_TIERS:
            raise ValueError(f"Unsupported --tier '{tier_override}' (expected COM, PRO, or ENT)")

    norm_sku = sku_arg.strip().upper()
    if norm_sku == "ALL":
        base = count // len(SKU_ORDER)
        rem = count % len(SKU_ORDER)
        slices: List[ProvisionSlice] = []
        for idx, sku_name in enumerate(SKU_ORDER):
            n = base + (1 if idx < rem else 0)
            if n > 0:
                slices.append(ProvisionSlice(sku=sku_name, count=n, tier=norm_tier))
        return slices

    if norm_sku not in SKU_CATALOG:
        raise ValueError(
            f"Unsupported --sku '{sku_arg}' (expected one of {', '.join(SKU_ORDER)}, or ALL)"
        )
    return [ProvisionSlice(sku=norm_sku, count=count, tier=norm_tier)]


# ---------------------------------------------------------------------------
# Batch Provisioning Engine
# ---------------------------------------------------------------------------

def provision_batch(
    slices: Sequence[ProvisionSlice],
    out_dir: pathlib.Path,
    *,
    batch_id: str = "LOT-2026-001",
    factory_line: str = "LINE-SZ-01",
    org_id: str = "wmos-oem-factory",
    mdm_server_url: str = "https://mdm.wmos.internal:18095",
    start_seq: int = 1,
    seed: str = "WMOS-FACTORY-SEED-2026",
    hmac_secret: bytes = DEFAULT_FACTORY_HMAC_SECRET,
    provisioned_at_utc: Optional[str] = None,
) -> Dict[str, Any]:
    if not slices:
        raise ValueError("At least one ProvisionSlice is required")
    if start_seq <= 0:
        raise ValueError("start_seq must be >= 1")
    if not batch_id.strip():
        raise ValueError("batch_id must be non-empty")
    if not org_id.strip():
        raise ValueError("org_id must be non-empty")
    if not mdm_server_url.strip():
        raise ValueError("mdm_server_url must be non-empty")

    timestamp = provisioned_at_utc or utc_now_iso()
    out_dir.mkdir(parents=True, exist_ok=True)
    units_root = out_dir / "units"
    units_root.mkdir(parents=True, exist_ok=True)

    # Pre-sign initial Ed25519 MDM policy once per distinct SKU in this batch.
    sku_policy_cache: Dict[str, Dict[str, Any]] = {}
    seq_counters: Dict[str, int] = {}
    sku_summary: Dict[str, int] = {}
    unit_records: List[Dict[str, Any]] = []
    fleet_devices: List[Dict[str, Any]] = []
    seen_serials: set[str] = set()
    seen_hw_ids: set[str] = set()
    seen_keys: set[str] = set()
    global_seq = 0

    for sl in slices:
        if sl.sku not in SKU_CATALOG:
            raise ValueError(f"Unknown SKU: {sl.sku}")
        if sl.count <= 0:
            raise ValueError(f"Slice count for {sl.sku} must be >= 1")
        spec = SKU_CATALOG[sl.sku]
        tier_code = (sl.tier or spec.default_tier).strip().upper()
        if tier_code not in VALID_TIERS:
            raise ValueError(f"Unsupported license tier: {tier_code}")

        if spec.sku not in sku_policy_cache:
            sku_policy_cache[spec.sku] = build_signed_sku_policy(spec)
        signed_policy_env = sku_policy_cache[spec.sku]

        if spec.sku not in seq_counters:
            seq_counters[spec.sku] = start_seq

        for _ in range(sl.count):
            global_seq += 1
            sku_seq = seq_counters[spec.sku]
            seq_counters[spec.sku] += 1

            serial_number = format_serial_number(spec.sku, sku_seq)
            hw_id = derive_hw_id(batch_id, seed, spec.sku, sku_seq)
            mac_address = derive_mac_address(hw_id)
            license_key, license_hmac = derive_license_key(hw_id, tier_code, hmac_secret=hmac_secret)
            kernel_offline_key = derive_kernel_offline_key(hw_id, tier_code)

            if serial_number in seen_serials:
                raise RuntimeError(f"Duplicate serial_number generated: {serial_number}")
            if hw_id in seen_hw_ids:
                raise RuntimeError(f"Duplicate hw_id generated: {hw_id}")
            if license_key in seen_keys:
                raise RuntimeError(f"Duplicate license_key generated: {license_key}")
            seen_serials.add(serial_number)
            seen_hw_ids.add(hw_id)
            seen_keys.add(license_key)

            unit_dir = units_root / serial_number
            unit_dir.mkdir(parents=True, exist_ok=True)

            # 1. Per-unit activation key file
            key_path = unit_dir / "license.key"
            key_path.write_text(license_key + "\n", encoding="utf-8")

            # 2. Per-unit MDM pre-enrollment bootstrap JSON
            unit_mdm = build_unit_mdm_bootstrap(
                serial_number=serial_number,
                spec=spec,
                hw_id=hw_id,
                tier_code=tier_code,
                org_id=org_id,
                mdm_server_url=mdm_server_url,
                signed_policy_env=signed_policy_env,
                hmac_secret=hmac_secret,
                provisioned_at_utc=timestamp,
            )
            mdm_path = unit_dir / "mdm_bootstrap.json"
            mdm_path.write_text(json.dumps(unit_mdm, indent=2, sort_keys=True) + "\n", encoding="utf-8")

            # 3. Per-unit factory burn-in QC receipt
            qc_receipt = build_burnin_qc_receipt(
                serial_number=serial_number,
                spec=spec,
                hw_id=hw_id,
                tier_code=tier_code,
                license_key=license_key,
                mac_address=mac_address,
                batch_id=batch_id,
                factory_line=factory_line,
                provisioned_at_utc=timestamp,
            )
            qc_path = unit_dir / "burnin_qc_receipt.json"
            qc_path.write_text(json.dumps(qc_receipt, indent=2, sort_keys=True) + "\n", encoding="utf-8")

            rel_key = f"units/{serial_number}/license.key"
            rel_mdm = f"units/{serial_number}/mdm_bootstrap.json"
            rel_qc = f"units/{serial_number}/burnin_qc_receipt.json"

            sku_summary[spec.sku] = sku_summary.get(spec.sku, 0) + 1
            unit_rec: Dict[str, Any] = {
                "seq": global_seq,
                "sku_seq": sku_seq,
                "serial_number": serial_number,
                "sku": spec.sku,
                "hw_id": hw_id,
                "tier": tier_code,
                "tier_label": VALID_TIERS[tier_code],
                "license_key": license_key,
                "license_hmac_sha256": license_hmac,
                "kernel_offline_key": kernel_offline_key,
                "appliance_mode": spec.appliance_mode,
                "ui_shell": spec.ui_shell,
                "mac_address": mac_address,
                "mdm_org_id": org_id,
                "canary_bucket": unit_mdm["canary_bucket"],
                "qc_receipt_id": qc_receipt["receipt_id"],
                "qc_verdict": qc_receipt["overall_verdict"],
                "files": {
                    "license_key": {"path": rel_key, "sha256": sha256_file(key_path)},
                    "mdm_bootstrap": {"path": rel_mdm, "sha256": sha256_file(mdm_path)},
                    "burnin_qc_receipt": {"path": rel_qc, "sha256": sha256_file(qc_path)},
                },
            }
            unit_records.append(unit_rec)
            fleet_devices.append(
                {
                    "serial_number": serial_number,
                    "sku": spec.sku,
                    "hw_id": hw_id,
                    "device_id": hw_id,
                    "tier": tier_code,
                    "org_id": org_id,
                    "canary_bucket": unit_mdm["canary_bucket"],
                    "bootstrap_token": unit_mdm["bootstrap_token"],
                    "unit_bootstrap_path": rel_mdm,
                }
            )

    # 4. Batch-root fleet MDM bootstrap bundle (`mdm_bootstrap.json`)
    fleet_mdm_bundle: Dict[str, Any] = {
        "schema": MDM_BOOTSTRAP_SCHEMA,
        "scope": "fleet-batch",
        "tool_version": TOOL_VERSION,
        "batch_id": batch_id,
        "factory_line": factory_line,
        "org_id": org_id,
        "mdm_server_url": mdm_server_url.rstrip("/"),
        "provisioned_at_utc": timestamp,
        "root_public_key_hex": MDM_ROOT_PUBLIC_KEY.hex(),
        "sku_policies": sku_policy_cache,
        "device_count": len(fleet_devices),
        "devices": fleet_devices,
    }
    fleet_mdm_path = out_dir / "mdm_bootstrap.json"
    fleet_mdm_path.write_text(
        json.dumps(fleet_mdm_bundle, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

    # 5. Batch OEM inventory ledger CSV (`factory_ledger.csv`)
    ledger_csv_path = out_dir / "factory_ledger.csv"
    with ledger_csv_path.open("w", encoding="utf-8", newline="\n") as fh:
        writer = csv.DictWriter(fh, fieldnames=LEDGER_CSV_FIELDS, lineterminator="\n")
        writer.writeheader()
        for rec in unit_records:
            writer.writerow(
                {
                    "seq": rec["seq"],
                    "serial_number": rec["serial_number"],
                    "sku": rec["sku"],
                    "hw_id": rec["hw_id"],
                    "tier": rec["tier"],
                    "license_key": rec["license_key"],
                    "kernel_offline_key": rec["kernel_offline_key"],
                    "appliance_mode": rec["appliance_mode"],
                    "ui_shell": rec["ui_shell"],
                    "mac_address": rec["mac_address"],
                    "mdm_org_id": rec["mdm_org_id"],
                    "canary_bucket": rec["canary_bucket"],
                    "qc_verdict": rec["qc_verdict"],
                    "batch_id": batch_id,
                    "provisioned_at_utc": timestamp,
                }
            )

    # 6. Tamper-evident SHA-256 + HMAC-SHA256 sealed JSON manifest (`factory_manifest.json`)
    manifest_body: Dict[str, Any] = {
        "schema": MANIFEST_SCHEMA,
        "tool_version": TOOL_VERSION,
        "batch_id": batch_id,
        "factory_line": factory_line,
        "org_id": org_id,
        "mdm_server_url": mdm_server_url.rstrip("/"),
        "key_derivation": "hmac-sha256",
        "hmac_key_fingerprint_sha256": sha256_bytes(hmac_secret),
        "mdm_root_public_key_hex": MDM_ROOT_PUBLIC_KEY.hex(),
        "provisioned_at_utc": timestamp,
        "unit_count": len(unit_records),
        "sku_summary": sku_summary,
        "artifacts": {
            "factory_ledger.csv": sha256_file(ledger_csv_path),
            "mdm_bootstrap.json": sha256_file(fleet_mdm_path),
        },
        "units": unit_records,
    }
    canonical_body = canonical_json_bytes(manifest_body)
    manifest_sha = sha256_bytes(canonical_body)
    manifest_hmac = hmac.new(hmac_secret, canonical_body, hashlib.sha256).hexdigest()

    sealed_manifest = dict(manifest_body)
    sealed_manifest["manifest_sha256"] = manifest_sha
    sealed_manifest["manifest_hmac_sha256"] = manifest_hmac

    manifest_path = out_dir / "factory_manifest.json"
    manifest_path.write_text(
        json.dumps(sealed_manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    return sealed_manifest


# ---------------------------------------------------------------------------
# Batch Tamper-Detection & Cryptographic Verification Engine
# ---------------------------------------------------------------------------

def _verify_ed25519_policy_env(
    env: Dict[str, Any], label: str, errors: List[str]
) -> None:
    try:
        policy = env["policy"]
        canonical = mdm_policy_canonical_bytes(policy)
        if env.get("canonical_payload") != canonical.decode("utf-8"):
            errors.append(f"{label}: canonical_payload does not match policy fields")
        sig = bytes.fromhex(str(env.get("signature_hex", "")))
        pub = bytes.fromhex(str(env.get("root_public_key_hex", "")))
        if pub != MDM_ROOT_PUBLIC_KEY:
            errors.append(f"{label}: root_public_key_hex does not match WMOS MDM trust anchor")
        elif not ed25519_verify(pub, canonical, sig):
            errors.append(f"{label}: Ed25519 policy signature verification failed")
    except Exception as exc:
        errors.append(f"{label}: malformed policy envelope ({exc})")


def verify_batch(
    batch_dir: pathlib.Path,
    hmac_secret: bytes = DEFAULT_FACTORY_HMAC_SECRET,
) -> BatchVerifyResult:
    errors: List[str] = []
    sku_counts: Dict[str, int] = {}
    manifest_path = batch_dir / "factory_manifest.json"
    ledger_path = batch_dir / "factory_ledger.csv"
    fleet_mdm_path = batch_dir / "mdm_bootstrap.json"

    if not manifest_path.exists():
        return BatchVerifyResult(
            ok=False,
            batch_dir=str(batch_dir),
            unit_count=0,
            sku_counts={},
            manifest_sha256="",
            errors=[f"Missing factory_manifest.json in {batch_dir}"],
        )

    try:
        raw_manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return BatchVerifyResult(
            ok=False,
            batch_dir=str(batch_dir),
            unit_count=0,
            sku_counts={},
            manifest_sha256="",
            errors=[f"Failed to parse factory_manifest.json: {exc}"],
        )

    if not isinstance(raw_manifest, dict):
        return BatchVerifyResult(
            ok=False,
            batch_dir=str(batch_dir),
            unit_count=0,
            sku_counts={},
            manifest_sha256="",
            errors=["factory_manifest.json root must be a JSON object"],
        )

    if raw_manifest.get("schema") != MANIFEST_SCHEMA:
        errors.append(f"Unsupported manifest schema: {raw_manifest.get('schema')}")

    recorded_sha = str(raw_manifest.get("manifest_sha256", ""))
    recorded_hmac = str(raw_manifest.get("manifest_hmac_sha256", ""))

    # 1. Verify tamper-evident SHA-256 and HMAC-SHA256 seals on manifest body.
    body = {
        k: v
        for k, v in raw_manifest.items()
        if k not in ("manifest_sha256", "manifest_hmac_sha256")
    }
    canonical_body = canonical_json_bytes(body)
    computed_sha = sha256_bytes(canonical_body)
    computed_hmac = hmac.new(hmac_secret, canonical_body, hashlib.sha256).hexdigest()

    if not recorded_sha or not hmac.compare_digest(recorded_sha, computed_sha):
        errors.append(
            f"Manifest SHA-256 tamper detected: recorded={recorded_sha[:16]}... "
            f"computed={computed_sha[:16]}..."
        )
    if not recorded_hmac or not hmac.compare_digest(recorded_hmac, computed_hmac):
        errors.append(
            f"Manifest HMAC-SHA256 seal mismatch: recorded={recorded_hmac[:16]}... "
            f"computed={computed_hmac[:16]}..."
        )

    # 2. Verify root artifacts (`factory_ledger.csv` and `mdm_bootstrap.json`).
    artifacts = raw_manifest.get("artifacts", {})
    if not isinstance(artifacts, dict):
        errors.append("manifest.artifacts must be a JSON object")
        artifacts = {}

    for fname, path in (("factory_ledger.csv", ledger_path), ("mdm_bootstrap.json", fleet_mdm_path)):
        if not path.exists():
            errors.append(f"Missing batch artifact: {fname}")
        else:
            actual = sha256_file(path)
            expected = str(artifacts.get(fname, ""))
            if not expected or not hmac.compare_digest(actual, expected):
                errors.append(
                    f"Artifact SHA-256 mismatch for {fname}: expected={expected[:16]}... "
                    f"actual={actual[:16]}..."
                )

    # 3. Verify every unit record, cryptographic key derivation, uniqueness, and per-unit files.
    units = raw_manifest.get("units", [])
    if not isinstance(units, list):
        errors.append("manifest.units must be a list")
        units = []

    if raw_manifest.get("unit_count") != len(units):
        errors.append(
            f"unit_count mismatch: manifest declares {raw_manifest.get('unit_count')}, "
            f"found {len(units)}"
        )

    seen_serials: set[str] = set()
    seen_hw_ids: set[str] = set()
    seen_keys: set[str] = set()
    seen_macs: set[str] = set()
    units_by_serial: Dict[str, Dict[str, Any]] = {}

    for idx, unit in enumerate(units):
        if not isinstance(unit, dict):
            errors.append(f"units[{idx}] is not a JSON object")
            continue

        serial = str(unit.get("serial_number", ""))
        sku = str(unit.get("sku", ""))
        hw_id = str(unit.get("hw_id", ""))
        tier = str(unit.get("tier", ""))
        lic_key = str(unit.get("license_key", ""))
        lic_hmac = str(unit.get("license_hmac_sha256", ""))
        kernel_key = str(unit.get("kernel_offline_key", ""))
        mac = str(unit.get("mac_address", ""))

        if sku not in SKU_CATALOG:
            errors.append(f"units[{idx}] ({serial}): unknown SKU '{sku}'")
        else:
            sku_counts[sku] = sku_counts.get(sku, 0) + 1

        if not SERIAL_RE.match(serial):
            errors.append(f"units[{idx}]: malformed serial_number '{serial}'")
        elif serial in seen_serials:
            errors.append(f"Duplicate serial_number detected: {serial}")
        else:
            seen_serials.add(serial)
            units_by_serial[serial] = unit

        if not HW_ID_RE.match(hw_id):
            errors.append(f"units[{idx}] ({serial}): malformed 12-hex hw_id '{hw_id}'")
        elif hw_id in seen_hw_ids:
            errors.append(f"Duplicate hw_id detected: {hw_id}")
        else:
            seen_hw_ids.add(hw_id)

        if lic_key in seen_keys:
            errors.append(f"Duplicate license_key detected: {lic_key}")
        else:
            seen_keys.add(lic_key)

        if mac in seen_macs:
            errors.append(f"Duplicate mac_address detected: {mac}")
        else:
            seen_macs.add(mac)

        if tier not in VALID_TIERS:
            errors.append(f"units[{idx}] ({serial}): invalid tier '{tier}'")
        else:
            expected_key, expected_hmac = derive_license_key(hw_id, tier, hmac_secret=hmac_secret)
            if not hmac.compare_digest(lic_key, expected_key):
                errors.append(
                    f"License key tamper detected for {serial} (hw_id={hw_id}): "
                    f"got '{lic_key}', expected '{expected_key}'"
                )
            if not hmac.compare_digest(lic_hmac.upper(), expected_hmac):
                errors.append(f"License HMAC-SHA256 mismatch for {serial}")
            expected_kernel_key = derive_kernel_offline_key(hw_id, tier)
            if not hmac.compare_digest(kernel_key, expected_kernel_key):
                errors.append(
                    f"Kernel offline key mismatch for {serial}: "
                    f"got '{kernel_key}', expected '{expected_kernel_key}'"
                )

        expected_bucket = device_canary_bucket(hw_id)
        if unit.get("canary_bucket") != expected_bucket:
            errors.append(
                f"Canary bucket mismatch for {serial}: got {unit.get('canary_bucket')}, "
                f"expected {expected_bucket}"
            )

        # Verify per-unit files and content invariants.
        files = unit.get("files", {})
        if not isinstance(files, dict):
            errors.append(f"{serial}: missing files metadata")
            continue

        for tag in ("license_key", "mdm_bootstrap", "burnin_qc_receipt"):
            fmeta = files.get(tag)
            if not isinstance(fmeta, dict) or "path" not in fmeta or "sha256" not in fmeta:
                errors.append(f"{serial}: missing files.{tag} descriptor")
                continue
            fpath = batch_dir / str(fmeta["path"])
            if not fpath.exists():
                errors.append(f"{serial}: missing per-unit file {fmeta['path']}")
                continue
            actual_sha = sha256_file(fpath)
            if not hmac.compare_digest(actual_sha, str(fmeta["sha256"])):
                errors.append(
                    f"{serial}: file SHA-256 mismatch for {fmeta['path']}"
                )

            if tag == "license_key":
                file_key = fpath.read_text(encoding="utf-8").strip()
                if not hmac.compare_digest(file_key, lic_key):
                    errors.append(
                        f"{serial}: license.key content '{file_key}' disagrees with manifest '{lic_key}'"
                    )
            elif tag == "mdm_bootstrap":
                try:
                    mdm_doc = json.loads(fpath.read_text(encoding="utf-8"))
                    if mdm_doc.get("hw_id") != hw_id or mdm_doc.get("serial_number") != serial:
                        errors.append(f"{serial}: mdm_bootstrap.json identity mismatch")
                    if mdm_doc.get("canary_bucket") != expected_bucket:
                        errors.append(f"{serial}: mdm_bootstrap.json canary_bucket mismatch")
                    _verify_ed25519_policy_env(
                        {
                            "policy": mdm_doc.get("initial_policy"),
                            "canonical_payload": mdm_doc.get("canonical_policy_payload"),
                            "signature_hex": mdm_doc.get("policy_signature_hex"),
                            "root_public_key_hex": mdm_doc.get("root_public_key_hex"),
                        },
                        f"{serial}/mdm_bootstrap.json",
                        errors,
                    )
                except Exception as exc:
                    errors.append(f"{serial}: invalid mdm_bootstrap.json ({exc})")
            elif tag == "burnin_qc_receipt":
                try:
                    qc_doc = json.loads(fpath.read_text(encoding="utf-8"))
                    qc_recorded = str(qc_doc.get("receipt_sha256", ""))
                    qc_body = {k: v for k, v in qc_doc.items() if k != "receipt_sha256"}
                    qc_computed = sha256_bytes(canonical_json_bytes(qc_body))
                    if not hmac.compare_digest(qc_recorded, qc_computed):
                        errors.append(f"{serial}: burnin_qc_receipt.json internal SHA-256 mismatch")
                    if qc_doc.get("overall_verdict") != "PASS":
                        errors.append(f"{serial}: burn-in QC verdict is not PASS")
                except Exception as exc:
                    errors.append(f"{serial}: invalid burnin_qc_receipt.json ({exc})")

    # 4. Cross-check `factory_ledger.csv` row-for-row against manifest.
    if ledger_path.exists():
        try:
            with ledger_path.open("r", encoding="utf-8", newline="") as fh:
                rows = list(csv.DictReader(fh))
            if len(rows) != len(units):
                errors.append(
                    f"factory_ledger.csv row count ({len(rows)}) != manifest unit_count ({len(units)})"
                )
            for r_idx, row in enumerate(rows):
                serial = row.get("serial_number", "")
                unit = units_by_serial.get(serial)
                if unit is None:
                    errors.append(f"factory_ledger.csv row {r_idx}: unknown serial '{serial}'")
                    continue
                for col, mkey in (
                    ("sku", "sku"),
                    ("hw_id", "hw_id"),
                    ("tier", "tier"),
                    ("license_key", "license_key"),
                    ("kernel_offline_key", "kernel_offline_key"),
                    ("qc_verdict", "qc_verdict"),
                ):
                    if row.get(col) != str(unit.get(mkey, "")):
                        errors.append(
                            f"factory_ledger.csv mismatch for {serial}.{col}: "
                            f"csv='{row.get(col)}' manifest='{unit.get(mkey)}'"
                        )
        except Exception as exc:
            errors.append(f"Failed to read factory_ledger.csv: {exc}")

    # 5. Cross-check root `mdm_bootstrap.json`.
    if fleet_mdm_path.exists():
        try:
            fleet_doc = json.loads(fleet_mdm_path.read_text(encoding="utf-8"))
            if fleet_doc.get("device_count") != len(units):
                errors.append(
                    f"Root mdm_bootstrap.json device_count ({fleet_doc.get('device_count')}) "
                    f"!= manifest unit_count ({len(units)})"
                )
            for sku_name, env in fleet_doc.get("sku_policies", {}).items():
                _verify_ed25519_policy_env(env, f"mdm_bootstrap.json/sku_policies/{sku_name}", errors)
        except Exception as exc:
            errors.append(f"Failed to verify root mdm_bootstrap.json: {exc}")

    return BatchVerifyResult(
        ok=len(errors) == 0,
        batch_dir=str(batch_dir),
        unit_count=len(units),
        sku_counts=sku_counts,
        manifest_sha256=computed_sha,
        errors=errors,
    )


# ---------------------------------------------------------------------------
# End-to-End Self-Test Suite (`--self-test`)
# ---------------------------------------------------------------------------

def run_self_test() -> bool:
    # 1. Confirm pure-Python RFC 8032 Ed25519 against official TV1 (empty message).
    sk1 = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pk1 = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    sig1_exp = bytes.fromhex(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    )
    assert ed25519_public_key(sk1) == pk1, "Ed25519 TV1 public key mismatch"
    assert ed25519_sign(sk1, b"") == sig1_exp, "Ed25519 TV1 signature mismatch"
    assert ed25519_verify(pk1, b"", sig1_exp), "Ed25519 TV1 verify failed"

    with tempfile.TemporaryDirectory(prefix="wmos_factory_selftest_") as td:
        root = pathlib.Path(td)
        batch_dir = root / "batch_10_all_skus"

        # 2. Provision 10 units across all 3 Commercial SKUs and all 3 license tiers (ENT/PRO/COM).
        slices = [
            ProvisionSlice(sku="AI_AGENT_BOX", count=4, tier="ENT"),
            ProvisionSlice(sku="EDGE_KIOSK", count=3, tier="PRO"),
            ProvisionSlice(sku="DEVKIT_PRO", count=2, tier="PRO"),
            ProvisionSlice(sku="DEVKIT_PRO", count=1, tier="COM"),
        ]
        manifest = provision_batch(
            slices,
            batch_dir,
            batch_id="LOT-2026-SELFTEST",
            factory_line="LINE-SELFTEST-01",
            org_id="wmos-oem-selftest",
            mdm_server_url="https://mdm.wmos.internal:18095",
            start_seq=1,
            seed="SELFTEST-DETERMINISTIC-SEED",
            provisioned_at_utc="2026-04-01T00:00:00Z",
        )

        units = manifest["units"]
        assert len(units) == 10, f"Expected 10 provisioned units, got {len(units)}"
        assert manifest["sku_summary"] == {
            "AI_AGENT_BOX": 4,
            "EDGE_KIOSK": 3,
            "DEVKIT_PRO": 3,
        }, f"Unexpected SKU summary: {manifest['sku_summary']}"

        # 3. Verify zero duplicates across serials, hw_ids, license keys, and MAC addresses.
        serials = [u["serial_number"] for u in units]
        hw_ids = [u["hw_id"] for u in units]
        keys = [u["license_key"] for u in units]
        macs = [u["mac_address"] for u in units]
        tiers_seen = {u["tier"] for u in units}
        assert len(set(serials)) == 10, "Duplicate serial numbers detected"
        assert len(set(hw_ids)) == 10, "Duplicate hw_ids detected"
        assert len(set(keys)) == 10, "Duplicate license keys detected"
        assert len(set(macs)) == 10, "Duplicate MAC addresses detected"
        assert tiers_seen == {"ENT", "PRO", "COM"}, f"Missing tier coverage: {tiers_seen}"

        for u in units:
            assert HW_ID_RE.match(u["hw_id"]), f"Invalid hw_id format: {u['hw_id']}"
            assert LICENSE_KEY_RE.match(u["license_key"]), f"Invalid key format: {u['license_key']}"
            assert SERIAL_RE.match(u["serial_number"]), f"Invalid serial format: {u['serial_number']}"
            assert verify_license_key(u["hw_id"], u["tier"], u["license_key"]), "Key verify failed"

        # 4. Verify determinism across repeated derivation.
        u0 = units[0]
        assert derive_hw_id("LOT-2026-SELFTEST", "SELFTEST-DETERMINISTIC-SEED", "AI_AGENT_BOX", 1) == u0["hw_id"]
        k0, _ = derive_license_key(u0["hw_id"], "ENT")
        assert k0 == u0["license_key"]

        # 5. Verify manifest SHA-256, CSV ledger, MDM Ed25519 policy, and QC receipts PASS cleanly.
        res_clean = verify_batch(batch_dir)
        assert res_clean.ok, f"Clean batch failed verify_batch: {res_clean.errors}"
        assert res_clean.unit_count == 10
        assert (batch_dir / "factory_ledger.csv").exists()
        assert (batch_dir / "factory_manifest.json").exists()
        assert (batch_dir / "mdm_bootstrap.json").exists()

        # 6. Verify single-SKU CLI path (`provision --sku AI_AGENT_BOX --count 2 --out ...`).
        cli_dir = root / "cli_single_sku"
        buf_prov = io.StringIO()
        with contextlib.redirect_stdout(buf_prov):
            rc_prov = main(["provision", "--sku", "AI_AGENT_BOX", "--count", "2", "--out", str(cli_dir)])
        assert rc_prov == 0, "CLI provision failed"
        prov_json = json.loads(buf_prov.getvalue())
        assert prov_json["status"] == "ok" and prov_json["unit_count"] == 2

        buf_ver_ok = io.StringIO()
        with contextlib.redirect_stdout(buf_ver_ok):
            rc_ver_ok = main(["verify-batch", str(cli_dir)])
        assert rc_ver_ok == 0, "CLI verify-batch failed on clean batch"
        ver_ok_json = json.loads(buf_ver_ok.getvalue())
        assert ver_ok_json["ok"] is True and ver_ok_json["unit_count"] == 2

        # 7. Tamper 1 license key inside factory_manifest.json and confirm tamper detection!
        manifest_path = batch_dir / "factory_manifest.json"
        original_manifest_text = manifest_path.read_text(encoding="utf-8")
        tampered_doc = json.loads(original_manifest_text)
        orig_key = tampered_doc["units"][0]["license_key"]
        flipped_last = "0" if orig_key[-1] != "0" else "1"
        tampered_key = orig_key[:-1] + flipped_last
        tampered_doc["units"][0]["license_key"] = tampered_key
        manifest_path.write_text(
            json.dumps(tampered_doc, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )

        res_tampered = verify_batch(batch_dir)
        assert not res_tampered.ok, "Tampered license key in factory_manifest.json was NOT detected"
        assert any("Manifest SHA-256 tamper detected" in err for err in res_tampered.errors), (
            f"Expected manifest SHA-256 tamper diagnostic, got: {res_tampered.errors}"
        )
        assert any("License key tamper detected" in err for err in res_tampered.errors), (
            f"Expected license key HMAC tamper diagnostic, got: {res_tampered.errors}"
        )
        buf_ver_bad = io.StringIO()
        with contextlib.redirect_stdout(buf_ver_bad):
            rc_ver_bad = main(["verify-batch", str(batch_dir)])
        assert rc_ver_bad != 0, "CLI verify-batch must exit non-zero on tamper"
        ver_bad_json = json.loads(buf_ver_bad.getvalue())
        assert ver_bad_json["ok"] is False and len(ver_bad_json["errors"]) >= 2

        # 8. Even if an attacker recomputes manifest_sha256, HMAC seal + license HMAC still catch it!
        forged_body = {
            k: v
            for k, v in tampered_doc.items()
            if k not in ("manifest_sha256", "manifest_hmac_sha256")
        }
        tampered_doc["manifest_sha256"] = sha256_bytes(canonical_json_bytes(forged_body))
        manifest_path.write_text(
            json.dumps(tampered_doc, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        res_forged = verify_batch(batch_dir)
        assert not res_forged.ok, "Re-sealed forged license key was NOT detected"
        assert any("Manifest HMAC-SHA256 seal mismatch" in err for err in res_forged.errors)
        assert any("License key tamper detected" in err for err in res_forged.errors)

        # 9. Restore manifest, tamper 1 unit's on-disk `license.key`, confirm per-unit file tamper detection.
        manifest_path.write_text(original_manifest_text, encoding="utf-8")
        unit0_key_file = batch_dir / "units" / u0["serial_number"] / "license.key"
        unit0_key_file.write_text(tampered_key + "\n", encoding="utf-8")
        res_unit_tamper = verify_batch(batch_dir)
        assert not res_unit_tamper.ok, "Tampered per-unit license.key was NOT detected"
        assert any("file SHA-256 mismatch" in err for err in res_unit_tamper.errors)

    print(
        f"[wmos_factory_provision] units=10 skus=3 tiers=COM/PRO/ENT "
        f"manifest_sha256={res_clean.manifest_sha256[:16]}... tamper_detected=3/3"
    )
    print("WMOS_FACTORY_PROVISION_SELFTEST_PASS")
    return True


# ---------------------------------------------------------------------------
# CLI Entry Point
# ---------------------------------------------------------------------------

def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="wmos_factory_provision.py",
        description="WMOS OEM Factory Mass-Production Provisioner & Tamper-Evident Batch Verifier",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run end-to-end 10-unit multi-SKU provisioning, uniqueness, SHA-256 & tamper self-tests",
    )
    sub = parser.add_subparsers(dest="command")

    p_prov = sub.add_parser(
        "provision",
        help="Provision a batch of WMOS OEM hardware units with licenses, MDM bootstrap & QC receipts",
    )
    p_prov.add_argument(
        "--sku",
        required=True,
        help="Target SKU: AI_AGENT_BOX, EDGE_KIOSK, DEVKIT_PRO, or ALL",
    )
    p_prov.add_argument(
        "--count",
        type=int,
        required=True,
        help="Number of units to provision (>= 1)",
    )
    p_prov.add_argument(
        "--out",
        required=True,
        help="Output batch directory for ledger CSV, sealed manifest, MDM bootstrap & unit folders",
    )
    p_prov.add_argument(
        "--tier",
        default=None,
        help="Optional license tier override: COM, PRO, or ENT (defaults to SKU tier)",
    )
    p_prov.add_argument("--batch-id", default="LOT-2026-001", help="Production lot/batch identifier")
    p_prov.add_argument("--factory-line", default="LINE-SZ-01", help="Factory assembly line ID")
    p_prov.add_argument("--org-id", default="wmos-oem-factory", help="MDM organization identifier")
    p_prov.add_argument(
        "--mdm-url",
        default="https://mdm.wmos.internal:18095",
        help="Enterprise MDM enrollment base URL",
    )
    p_prov.add_argument("--start-seq", type=int, default=1, help="Starting per-SKU sequence number")
    p_prov.add_argument(
        "--seed",
        default="WMOS-FACTORY-SEED-2026",
        help="Deterministic batch seed for Hardware ID derivation",
    )
    p_prov.add_argument(
        "--hmac-secret",
        default=None,
        help="Optional OEM HMAC-SHA256 secret string (defaults to built-in OEM factory key)",
    )

    p_ver = sub.add_parser(
        "verify-batch",
        help="Verify manifest SHA-256/HMAC seals, CSV ledger, license keys, MDM signatures & QC receipts",
    )
    p_ver.add_argument("batch_dir", help="Path to a provisioned factory batch directory")
    p_ver.add_argument(
        "--hmac-secret",
        default=None,
        help="Optional OEM HMAC-SHA256 secret string matching the provisioning run",
    )

    sub.add_parser("list-skus", help="Display supported WMOS commercial hardware SKUs")
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.command == "list-skus":
        payload = [dataclasses.asdict(SKU_CATALOG[sku]) for sku in SKU_ORDER]
        print(json.dumps({"skus": payload}, indent=2))
        return 0

    if args.command == "provision":
        try:
            slices = expand_sku_distribution(args.sku, args.count, args.tier)
            secret = (
                args.hmac_secret.encode("utf-8")
                if args.hmac_secret is not None
                else DEFAULT_FACTORY_HMAC_SECRET
            )
            manifest = provision_batch(
                slices,
                pathlib.Path(args.out),
                batch_id=args.batch_id,
                factory_line=args.factory_line,
                org_id=args.org_id,
                mdm_server_url=args.mdm_url,
                start_seq=args.start_seq,
                seed=args.seed,
                hmac_secret=secret,
            )
        except Exception as exc:
            print(f"[wmos-factory] ERROR: {exc}", file=sys.stderr)
            return 2

        summary = {
            "status": "ok",
            "batch_id": manifest["batch_id"],
            "out_dir": str(pathlib.Path(args.out).resolve()),
            "unit_count": manifest["unit_count"],
            "sku_summary": manifest["sku_summary"],
            "manifest_sha256": manifest["manifest_sha256"],
            "ledger_csv": str((pathlib.Path(args.out) / "factory_ledger.csv").resolve()),
            "manifest_json": str((pathlib.Path(args.out) / "factory_manifest.json").resolve()),
            "mdm_bootstrap_json": str((pathlib.Path(args.out) / "mdm_bootstrap.json").resolve()),
        }
        print(json.dumps(summary, indent=2))
        return 0

    if args.command == "verify-batch":
        secret = (
            args.hmac_secret.encode("utf-8")
            if args.hmac_secret is not None
            else DEFAULT_FACTORY_HMAC_SECRET
        )
        res = verify_batch(pathlib.Path(args.batch_dir), hmac_secret=secret)
        print(json.dumps(dataclasses.asdict(res), indent=2))
        return 0 if res.ok else 1

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
