#!/usr/bin/env python3
"""
WMOS v42.0.0 UEFI Secure Boot PE/COFF Authenticode Signing & Verification Tool.

Stdlib-only Python 3 CLI supporting:
  - Real Microsoft PE/COFF Authenticode SHA-256 image digest calculation on PE32/PE32+
    UEFI binaries (skipping OptionalHeader.CheckSum and IMAGE_DIRECTORY_ENTRY_SECURITY).
  - MOK/DB key generation (--keygen), signing (--sign), and verification (--verify).
  - Native wrapping of sbsign / sbverify / openssl when installed (e.g., Linux CI), plus
    self-contained RFC 8032 Ed25519 detached .sbsig.json MOK manifests everywhere.
  - Built-in end-to-end --self-test on a synthetic valid PE32+ EFI image.
"""

from __future__ import annotations

import argparse
import base64
import datetime
import hashlib
import json
import os
import pathlib
import secrets
import shutil
import struct
import subprocess
import sys
import tempfile
from typing import Dict, List, Optional, Tuple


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
# Microsoft PE/COFF Authenticode SHA-256 Digest Computation
# ---------------------------------------------------------------------------

def compute_pe_authenticode_sha256(data: bytes) -> Dict[str, object]:
    """
    Computes the real Microsoft PE/COFF Authenticode SHA-256 image digest.

    Per the Windows Authenticode PE Signature Format specification:
      1. Hash from offset 0 up to OptionalHeader.CheckSum (skipping 4 bytes).
      2. Hash from after CheckSum up to DataDirectory[4] Certificate Table entry (skipping 8 bytes).
      3. Hash from after Certificate Table entry through SizeOfHeaders.
      4. Sort sections with SizeOfRawData > 0 ascending by PointerToRawData and hash each.
      5. Hash any remaining trailing bytes excluding the Certificate Table blob at EOF.
    """
    file_len = len(data)
    if file_len < 64 or data[0:2] != b"MZ":
        raise ValueError("Not a valid PE/COFF image (missing MZ DOS header)")

    e_lfanew = struct.unpack_from("<I", data, 0x3C)[0]
    if e_lfanew + 24 > file_len or data[e_lfanew : e_lfanew + 4] != b"PE\x00\x00":
        raise ValueError("Not a valid PE/COFF image (missing PE\\0\\0 signature)")

    (
        machine,
        num_sections,
        _timestamp,
        _ptr_symtab,
        _num_syms,
        size_opt_hdr,
        _characteristics,
    ) = struct.unpack_from("<HHIIIHH", data, e_lfanew + 4)

    opt_off = e_lfanew + 24
    sec_table_off = opt_off + size_opt_hdr
    if sec_table_off + num_sections * 40 > file_len:
        raise ValueError("Truncated PE optional header or section table")
    if size_opt_hdr < 96:
        raise ValueError("PE optional header too small")

    magic = struct.unpack_from("<H", data, opt_off)[0]
    if magic == 0x10B:
        pe_format = "PE32"
        num_rva_off = opt_off + 92
        dd_off = opt_off + 96
    elif magic == 0x20B:
        pe_format = "PE32+"
        if size_opt_hdr < 112:
            raise ValueError("PE32+ optional header too small")
        num_rva_off = opt_off + 108
        dd_off = opt_off + 112
    else:
        raise ValueError(f"Unsupported PE optional header magic: 0x{magic:04x}")

    size_of_headers = struct.unpack_from("<I", data, opt_off + 60)[0]
    checksum_off = opt_off + 64
    if size_of_headers < sec_table_off + num_sections * 40 or size_of_headers > file_len:
        raise ValueError("Invalid PE SizeOfHeaders")

    num_rva_and_sizes = struct.unpack_from("<I", data, num_rva_off)[0]
    cert_dir_off = dd_off + 4 * 8
    has_cert_dir = num_rva_and_sizes > 4 and (cert_dir_off + 8) <= (opt_off + size_opt_hdr)

    if has_cert_dir:
        cert_table_file_off, cert_table_size = struct.unpack_from("<II", data, cert_dir_off)
    else:
        cert_table_file_off, cert_table_size = 0, 0

    if cert_table_size > 0:
        if cert_table_file_off + cert_table_size > file_len:
            raise ValueError("PE Certificate Table extends beyond end of file")

    h = hashlib.sha256()
    # Step 1-3: Headers excluding CheckSum (4B) and Certificate Table directory entry (8B).
    h.update(data[0:checksum_off])
    if has_cert_dir:
        h.update(data[checksum_off + 4 : cert_dir_off])
        h.update(data[cert_dir_off + 8 : size_of_headers])
    else:
        h.update(data[checksum_off + 4 : size_of_headers])

    sum_of_bytes_hashed = size_of_headers

    # Step 4: Hash all non-empty sections in ascending PointerToRawData order.
    sections: List[Tuple[int, int]] = []
    for idx in range(num_sections):
        sh_off = sec_table_off + idx * 40
        size_raw, ptr_raw = struct.unpack_from("<II", data, sh_off + 16)
        if size_raw > 0:
            if ptr_raw + size_raw > file_len:
                raise ValueError(f"PE section #{idx} raw data extends beyond EOF")
            sections.append((ptr_raw, size_raw))

    sections.sort(key=lambda s: s[0])
    for ptr_raw, size_raw in sections:
        h.update(data[ptr_raw : ptr_raw + size_raw])
        sum_of_bytes_hashed += size_raw

    # Step 5: Hash trailing extra data outside the Certificate Table.
    extra_len = file_len - cert_table_size - sum_of_bytes_hashed
    if extra_len > 0:
        h.update(data[sum_of_bytes_hashed : sum_of_bytes_hashed + extra_len])

    return {
        "pe_format": pe_format,
        "pe_machine": f"0x{machine:04x}",
        "num_sections": num_sections,
        "size_of_headers": size_of_headers,
        "cert_table_offset": cert_table_file_off,
        "cert_table_size": cert_table_size,
        "authenticode_sha256": h.hexdigest(),
        "file_sha256": hashlib.sha256(data).hexdigest(),
    }


# ---------------------------------------------------------------------------
# Key / Certificate Serialization & Signing Helpers
# ---------------------------------------------------------------------------

_WMOS_ED_PRIV_HDR = "-----BEGIN WMOS ED25519 PRIVATE KEY-----"
_WMOS_ED_PRIV_FTR = "-----END WMOS ED25519 PRIVATE KEY-----"
_WMOS_ED_PUB_HDR = "-----BEGIN WMOS ED25519 PUBLIC KEY-----"
_WMOS_ED_PUB_FTR = "-----END WMOS ED25519 PUBLIC KEY-----"


def _encode_wmos_pem(header: str, footer: str, payload: bytes) -> str:
    b64 = base64.b64encode(payload).decode("ascii")
    return f"{header}\n{b64}\n{footer}\n"


def _decode_wmos_pem(text: str, header: str, footer: str) -> Optional[bytes]:
    lines = [ln.strip() for ln in text.strip().splitlines() if ln.strip()]
    if len(lines) >= 3 and lines[0] == header and lines[-1] == footer:
        return base64.b64decode("".join(lines[1:-1]))
    return None


def _signing_payload(authenticode_hex: str) -> bytes:
    return b"WMOS-SB-V1:" + bytes.fromhex(authenticode_hex)


def _manifest_path(efi_path: pathlib.Path) -> pathlib.Path:
    return pathlib.Path(str(efi_path) + ".sbsig.json")


def _run_cmd(argv: List[str]) -> Tuple[int, str, str]:
    proc = subprocess.run(argv, capture_output=True, text=True, check=False)
    return proc.returncode, proc.stdout, proc.stderr


def cmd_keygen(out_dir: pathlib.Path, force_ed25519_only: bool = False) -> Dict[str, object]:
    out_dir.mkdir(parents=True, exist_ok=True)
    openssl_bin = None if force_ed25519_only else shutil.which("openssl")

    # Always generate a pure-Python Ed25519 MOK keypair.
    seed = secrets.token_bytes(32)
    pub = ed25519_public_key(seed)
    ed_key_path = out_dir / "MOK.ed25519.key"
    ed_crt_path = out_dir / "MOK.ed25519.crt"
    ed_key_path.write_text(_encode_wmos_pem(_WMOS_ED_PRIV_HDR, _WMOS_ED_PRIV_FTR, seed), encoding="utf-8")
    ed_crt_path.write_text(_encode_wmos_pem(_WMOS_ED_PUB_HDR, _WMOS_ED_PUB_FTR, pub), encoding="utf-8")

    primary_key = out_dir / "MOK.key"
    primary_crt = out_dir / "MOK.crt"
    der_crt = out_dir / "MOK.cer"

    mode = "ed25519"
    if openssl_bin:
        rc, _, _ = _run_cmd([
            openssl_bin,
            "req",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            str(primary_key),
            "-new",
            "-x509",
            "-sha256",
            "-days",
            "3650",
            "-subj",
            "/CN=WMOS UEFI Secure Boot MOK/",
            "-out",
            str(primary_crt),
        ])
        if rc == 0 and primary_key.exists() and primary_crt.exists():
            _run_cmd([
                openssl_bin,
                "x509",
                "-outform",
                "DER",
                "-in",
                str(primary_crt),
                "-out",
                str(der_crt),
            ])
            mode = "rsa-x509"

    if mode != "rsa-x509":
        primary_key.write_text(ed_key_path.read_text(encoding="utf-8"), encoding="utf-8")
        primary_crt.write_text(ed_crt_path.read_text(encoding="utf-8"), encoding="utf-8")

    cert_fp = hashlib.sha256(primary_crt.read_bytes()).hexdigest()
    return {
        "mode": mode,
        "key": str(primary_key),
        "cert": str(primary_crt),
        "ed25519_key": str(ed_key_path),
        "ed25519_cert": str(ed_crt_path),
        "cert_fingerprint_sha256": cert_fp,
        "ed25519_pubkey_hex": pub.hex(),
    }


def cmd_sign(
    efi_path: pathlib.Path,
    key_path: pathlib.Path,
    cert_path: pathlib.Path,
    out_path: pathlib.Path,
) -> Dict[str, object]:
    efi_bytes = efi_path.read_bytes()
    pe_info = compute_pe_authenticode_sha256(efi_bytes)
    auth_hex = str(pe_info["authenticode_sha256"])
    msg = _signing_payload(auth_hex)

    key_text = key_path.read_text(encoding="utf-8", errors="replace")
    cert_bytes = cert_path.read_bytes()
    cert_fp = hashlib.sha256(cert_bytes).hexdigest()

    out_path.parent.mkdir(parents=True, exist_ok=True)
    embedded_sbsign = False
    ed_seed = _decode_wmos_pem(key_text, _WMOS_ED_PRIV_HDR, _WMOS_ED_PRIV_FTR)

    if ed_seed is not None:
        if efi_path.resolve() != out_path.resolve():
            out_path.write_bytes(efi_bytes)
        pub = ed25519_public_key(ed_seed)
        sig_bytes = ed25519_sign(ed_seed, msg)
        algorithm = "ed25519"
        pub_hex: Optional[str] = pub.hex()
    else:
        sbsign_bin = shutil.which("sbsign")
        openssl_bin = shutil.which("openssl")
        if sbsign_bin:
            rc, _, stderr = _run_cmd([
                sbsign_bin,
                "--key",
                str(key_path),
                "--cert",
                str(cert_path),
                "--output",
                str(out_path),
                str(efi_path),
            ])
            if rc != 0:
                raise RuntimeError(f"sbsign failed: {stderr.strip()}")
            embedded_sbsign = True
            post_info = compute_pe_authenticode_sha256(out_path.read_bytes())
            if post_info["authenticode_sha256"] != auth_hex:
                raise RuntimeError("Post-sbsign Authenticode SHA-256 mismatch")
            pe_info = post_info
        else:
            if efi_path.resolve() != out_path.resolve():
                out_path.write_bytes(efi_bytes)

        if not openssl_bin:
            raise RuntimeError("openssl is required to sign with an RSA PEM key")

        with tempfile.TemporaryDirectory() as td:
            td_path = pathlib.Path(td)
            msg_file = td_path / "msg.bin"
            sig_file = td_path / "sig.bin"
            msg_file.write_bytes(msg)
            rc, _, stderr = _run_cmd([
                openssl_bin,
                "dgst",
                "-sha256",
                "-sign",
                str(key_path),
                "-out",
                str(sig_file),
                str(msg_file),
            ])
            if rc != 0:
                raise RuntimeError(f"openssl sign failed: {stderr.strip()}")
            sig_bytes = sig_file.read_bytes()

        algorithm = "rsa-sha256"
        pub_hex = None

    manifest: Dict[str, object] = {
        "schema": "wmos-sbsig-v1",
        "efi_name": out_path.name,
        "pe_machine": pe_info["pe_machine"],
        "pe_format": pe_info["pe_format"],
        "authenticode_sha256": auth_hex,
        "file_sha256": pe_info["file_sha256"],
        "algorithm": algorithm,
        "embedded_sbsign": embedded_sbsign,
        "cert_fingerprint_sha256": cert_fp,
        "signature_hex": sig_bytes.hex(),
        "signed_at_utc": datetime.datetime.now(datetime.timezone.utc).strftime(
            "%Y-%m-%dT%H:%M:%SZ"
        ),
    }
    if pub_hex is not None:
        manifest["public_key_hex"] = pub_hex

    mpath = _manifest_path(out_path)
    mpath.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
    return {"output": str(out_path), "manifest": str(mpath), **manifest}


def cmd_verify(efi_path: pathlib.Path, cert_path: pathlib.Path) -> Tuple[bool, str]:
    try:
        efi_bytes = efi_path.read_bytes()
        pe_info = compute_pe_authenticode_sha256(efi_bytes)
    except Exception as exc:
        return False, f"PE parse failed: {exc}"

    auth_hex = str(pe_info["authenticode_sha256"])
    cert_bytes = cert_path.read_bytes()
    cert_text = cert_bytes.decode("utf-8", errors="replace")
    cert_fp = hashlib.sha256(cert_bytes).hexdigest()

    # Check embedded PKCS#7 signature via sbverify when present & available.
    sbverify_bin = shutil.which("sbverify")
    has_embedded_cert = int(pe_info["cert_table_size"]) > 0
    is_x509 = "BEGIN CERTIFICATE" in cert_text
    if sbverify_bin and has_embedded_cert and is_x509:
        rc, _, stderr = _run_cmd([sbverify_bin, "--cert", str(cert_path), str(efi_path)])
        if rc != 0:
            return False, f"sbverify failed: {stderr.strip()}"

    mpath = _manifest_path(efi_path)
    if not mpath.exists():
        if sbverify_bin and has_embedded_cert and is_x509:
            return True, f"Verified embedded PKCS#7 signature (authenticode={auth_hex})"
        return False, f"Detached MOK manifest not found: {mpath}"

    try:
        manifest = json.loads(mpath.read_text(encoding="utf-8"))
    except Exception as exc:
        return False, f"Invalid .sbsig.json manifest: {exc}"

    if manifest.get("schema") != "wmos-sbsig-v1":
        return False, "Unsupported .sbsig.json schema"
    if manifest.get("authenticode_sha256") != auth_hex:
        return False, "PE Authenticode SHA-256 mismatch (binary modified or tampered)"
    if manifest.get("cert_fingerprint_sha256") != cert_fp:
        return False, "Certificate SHA-256 fingerprint mismatch"

    algo = manifest.get("algorithm")
    try:
        sig_bytes = bytes.fromhex(str(manifest.get("signature_hex", "")))
    except ValueError:
        return False, "Malformed signature_hex in manifest"

    msg = _signing_payload(auth_hex)

    if algo == "ed25519":
        ed_pub = _decode_wmos_pem(cert_text, _WMOS_ED_PUB_HDR, _WMOS_ED_PUB_FTR)
        if ed_pub is None:
            return False, "Expected WMOS Ed25519 public key certificate for ed25519 signature"
        if not ed25519_verify(ed_pub, msg, sig_bytes):
            return False, "Ed25519 signature verification failed"
        return True, f"OK (ed25519, authenticode_sha256={auth_hex})"

    if algo == "rsa-sha256":
        openssl_bin = shutil.which("openssl")
        if not openssl_bin:
            return False, "openssl not available to verify rsa-sha256 signature"
        with tempfile.TemporaryDirectory() as td:
            td_path = pathlib.Path(td)
            pub_file = td_path / "pub.pem"
            msg_file = td_path / "msg.bin"
            sig_file = td_path / "sig.bin"
            msg_file.write_bytes(msg)
            sig_file.write_bytes(sig_bytes)
            rc1, pub_out, err1 = _run_cmd([
                openssl_bin,
                "x509",
                "-in",
                str(cert_path),
                "-pubkey",
                "-noout",
            ])
            if rc1 != 0:
                return False, f"Failed to extract X.509 public key: {err1.strip()}"
            pub_file.write_text(pub_out, encoding="utf-8")
            rc2, _, err2 = _run_cmd([
                openssl_bin,
                "dgst",
                "-sha256",
                "-verify",
                str(pub_file),
                "-signature",
                str(sig_file),
                str(msg_file),
            ])
            if rc2 != 0:
                return False, f"RSA-SHA256 verification failed: {err2.strip()}"
        return True, f"OK (rsa-sha256, authenticode_sha256={auth_hex})"

    return False, f"Unsupported signature algorithm: {algo}"


# ---------------------------------------------------------------------------
# Synthetic Minimal Valid PE32+ EFI Image Builder & Self-Test Suite
# ---------------------------------------------------------------------------

def build_synthetic_pe32plus(
    text_code: bytes = b"\x48\x31\xc0\xc3" * 32,
    checksum: int = 0,
    cert_blob: bytes = b"",
) -> bytes:
    """Builds a minimal spec-valid x86_64 PE32+ EFI application image for testing."""
    e_lfanew = 0x80
    size_opt_hdr = 240  # PE32+ (112 bytes fixed + 16 * 8 DataDirectories)
    size_of_headers = 0x200  # 512-byte FileAlignment
    sec_raw_size = 0x200
    sec_raw_ptr = size_of_headers

    buf = bytearray(size_of_headers + sec_raw_size)
    # DOS header
    buf[0:2] = b"MZ"
    struct.pack_into("<I", buf, 0x3C, e_lfanew)
    # PE signature + COFF header (Machine = AMD64 0x8664, 1 section)
    buf[e_lfanew : e_lfanew + 4] = b"PE\x00\x00"
    struct.pack_into("<HHIIIHH", buf, e_lfanew + 4, 0x8664, 1, 0x67000000, 0, 0, size_opt_hdr, 0x0022)

    opt_off = e_lfanew + 24
    # PE32+ Optional Header
    struct.pack_into("<H", buf, opt_off, 0x020B)  # Magic = PE32+
    struct.pack_into("<I", buf, opt_off + 16, 0x1000)  # AddressOfEntryPoint
    struct.pack_into("<Q", buf, opt_off + 24, 0x0000000140000000)  # ImageBase
    struct.pack_into("<I", buf, opt_off + 32, 0x1000)  # SectionAlignment
    struct.pack_into("<I", buf, opt_off + 36, 0x0200)  # FileAlignment
    struct.pack_into("<I", buf, opt_off + 56, 0x2000)  # SizeOfImage
    struct.pack_into("<I", buf, opt_off + 60, size_of_headers)  # SizeOfHeaders
    struct.pack_into("<I", buf, opt_off + 64, checksum)  # CheckSum
    struct.pack_into("<H", buf, opt_off + 68, 10)  # Subsystem = EFI_APPLICATION
    struct.pack_into("<I", buf, opt_off + 108, 16)  # NumberOfRvaAndSizes

    cert_off = len(buf) if cert_blob else 0
    cert_size = len(cert_blob)
    if cert_blob:
        struct.pack_into("<II", buf, opt_off + 112 + 4 * 8, cert_off, cert_size)

    # Section Header #0: .text
    sh_off = opt_off + size_opt_hdr
    buf[sh_off : sh_off + 8] = b".text\x00\x00\x00"
    struct.pack_into(
        "<IIIIIIHHI",
        buf,
        sh_off + 8,
        len(text_code),
        0x1000,
        sec_raw_size,
        sec_raw_ptr,
        0,
        0,
        0,
        0,
        0x60000020,
    )

    buf[sec_raw_ptr : sec_raw_ptr + len(text_code)] = text_code
    if cert_blob:
        buf.extend(cert_blob)
    return bytes(buf)


def run_self_test() -> bool:
    # 1. RFC 8032 §7.1 Ed25519 Test Vector 1 (empty message)
    sk1 = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pk1_exp = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    sig1_exp = bytes.fromhex(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    )
    assert ed25519_public_key(sk1) == pk1_exp, "RFC 8032 TV1 public key mismatch"
    sig1 = ed25519_sign(sk1, b"")
    assert sig1 == sig1_exp, "RFC 8032 TV1 signature mismatch"
    assert ed25519_verify(pk1_exp, b"", sig1), "RFC 8032 TV1 verify failed"
    assert not ed25519_verify(pk1_exp, b"tampered", sig1), "RFC 8032 TV1 tamper not rejected"

    # 2. PE32+ Authenticode SHA-256 invariance (CheckSum + Certificate Table) & sensitivity (.text)
    pe_base = build_synthetic_pe32plus(checksum=0x00000000, cert_blob=b"")
    pe_with_sig = build_synthetic_pe32plus(
        checksum=0x12345678,
        cert_blob=struct.pack("<IHH", 32, 0x0200, 0x0002) + (b"\xAA" * 24),
    )
    pe_tampered = build_synthetic_pe32plus(
        text_code=b"\x48\x31\xc0\x90" + b"\x48\x31\xc0\xc3" * 31,
        checksum=0x00000000,
    )

    d_base = compute_pe_authenticode_sha256(pe_base)["authenticode_sha256"]
    d_sig = compute_pe_authenticode_sha256(pe_with_sig)["authenticode_sha256"]
    d_tampered = compute_pe_authenticode_sha256(pe_tampered)["authenticode_sha256"]
    assert d_base == d_sig, "Authenticode SHA-256 changed when CheckSum/CertTable changed"
    assert d_base != d_tampered, "Authenticode SHA-256 failed to detect .text modification"

    # 3. End-to-end Ed25519 keygen -> sign -> verify -> tamper/wrong-cert rejection
    with tempfile.TemporaryDirectory() as td:
        root = pathlib.Path(td)
        efi_in = root / "BOOTX64.EFI"
        efi_out = root / "BOOTX64.signed.EFI"
        efi_in.write_bytes(pe_base)

        keys1 = cmd_keygen(root / "mok_ed", force_ed25519_only=True)
        keys2 = cmd_keygen(root / "mok_ed_other", force_ed25519_only=True)

        signed = cmd_sign(
            efi_in,
            pathlib.Path(str(keys1["key"])),
            pathlib.Path(str(keys1["cert"])),
            efi_out,
        )
        assert signed["authenticode_sha256"] == d_base
        ok, detail = cmd_verify(efi_out, pathlib.Path(str(keys1["cert"])))
        assert ok, f"Ed25519 verify failed: {detail}"

        # Wrong certificate must fail.
        ok_wrong, _ = cmd_verify(efi_out, pathlib.Path(str(keys2["cert"])))
        assert not ok_wrong, "Wrong certificate was accepted"

        # Tampered .text byte must fail.
        tampered_bytes = bytearray(efi_out.read_bytes())
        tampered_bytes[0x200] ^= 0xFF
        efi_out.write_bytes(bytes(tampered_bytes))
        ok_tamper, _ = cmd_verify(efi_out, pathlib.Path(str(keys1["cert"])))
        assert not ok_tamper, "Tampered EFI binary was accepted"

        # 4. If OpenSSL is installed, also test RSA X.509 (+ sbsign/sbverify if installed)
        openssl_tested = False
        if shutil.which("openssl"):
            efi_rsa_out = root / "BOOTX64.rsa.EFI"
            keys_rsa = cmd_keygen(root / "mok_rsa", force_ed25519_only=False)
            if keys_rsa["mode"] == "rsa-x509":
                cmd_sign(
                    efi_in,
                    pathlib.Path(str(keys_rsa["key"])),
                    pathlib.Path(str(keys_rsa["cert"])),
                    efi_rsa_out,
                )
                ok_rsa, detail_rsa = cmd_verify(efi_rsa_out, pathlib.Path(str(keys_rsa["cert"])))
                assert ok_rsa, f"RSA-X509 verify failed: {detail_rsa}"
                openssl_tested = True

    print(
        f"[wmos_secureboot_sign] self-test PASS "
        f"(pe32+_authenticode={d_base[:16]}..., ed25519=ok, openssl_rsa={openssl_tested})"
    )
    return True


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="WMOS UEFI Secure Boot PE/COFF Authenticode signing & verification CLI"
    )
    parser.add_argument("--keygen", metavar="DIR", help="Generate UEFI MOK signing keypair in DIR")
    parser.add_argument(
        "--sign",
        nargs=4,
        metavar=("EFI", "KEY", "CERT", "OUT"),
        help="Sign PE/COFF EFI binary and write detached .sbsig.json MOK manifest",
    )
    parser.add_argument(
        "--verify",
        nargs=2,
        metavar=("EFI", "CERT"),
        help="Verify PE/COFF EFI Authenticode digest & signature against CERT",
    )
    parser.add_argument(
        "--digest",
        metavar="EFI",
        help="Compute and print PE/COFF Authenticode SHA-256 digest of EFI binary",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run self-contained RFC 8032 Ed25519 + PE32+ Authenticode signing self-tests",
    )
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.keygen:
        res = cmd_keygen(pathlib.Path(args.keygen))
        print(json.dumps(res, indent=2))
        return 0

    if args.digest:
        info = compute_pe_authenticode_sha256(pathlib.Path(args.digest).read_bytes())
        print(json.dumps(info, indent=2))
        return 0

    if args.sign:
        efi_p, key_p, cert_p, out_p = (pathlib.Path(x) for x in args.sign)
        res = cmd_sign(efi_p, key_p, cert_p, out_p)
        print(json.dumps(res, indent=2))
        return 0

    if args.verify:
        efi_p, cert_p = (pathlib.Path(x) for x in args.verify)
        ok, detail = cmd_verify(efi_p, cert_p)
        print(detail)
        return 0 if ok else 1

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
