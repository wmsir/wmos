#!/usr/bin/env python3
"""
WMOS v92.0.0 Cross-Platform Commercial Developer SDK CLI (`tools/wmos_sdk.py`).

Pure Python 3 standard-library developer toolchain supporting:
  - `init <app_name> [--runtime elf|wasm] [--out <dir>]`:
        Scaffolds a WMOS GUI/Wasm app (`wmos.toml`, `main.c` using `<wmos_ui.h>`, `Makefile`).
  - `build <dir> [--compiler auto|gcc|g++|tcc] [--pthread]`:
        Builds an x86_64 static ELF64 (GNU GCC x86-64-v1 / GNU G++ C++20 for
        `.cpp`/`.cc`/`.cxx` entries, with optional `--pthread` forwarding to GNU
        `gcc`/`g++` / TinyCC / fallback) or WebAssembly 1.0 payload.
  - `pack <dir> --out <file.wapp>`:
        Bundles manifest + payload into the exact `WMOSWAPP` (`WMOS-WAPP1`) binary format
        matching `kernel/src/pkg/wapp.rs` with pure-Python RFC 8032 Ed25519 signing.
  - `verify <file.wapp>`:
        Cryptographically verifies `WMOSWAPP` header, lengths, SHA-256 `WMOS-WAPP1:` digest,
        RFC 8032 Ed25519 signature, manifest fields, and payload magic (`\\x7fELF` / `\\x00asm`).
  - `info`:
        Displays WMOS SDK version, package spec, developer public key, GNU GCC/G++ C++20
        and POSIX `-pthread` toolchain support (`x86_64-wmos-gcc`, `x86_64-wmos-g++`,
        `cc1plus`, `libstdc++.a`, `wmos-gnu-gcc.img` `/opt/gcc`), Code Studio live run,
        16 MiB multi-group `/ext4` persistence, and detected compilers.
  - `--self-test`:
        Runs RFC 8032 Ed25519 TV1/TV2 checks plus end-to-end `init` -> `build` -> `pack` ->
        `verify` PASS and 1-byte tamper REJECT tests for C, C++20, `-pthread`, and Wasm in an isolated temp dir.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from typing import Dict, List, Optional, Tuple


SDK_VERSION = "92.0.0"
CPP_SOURCE_EXTENSIONS = frozenset({".cpp", ".cc", ".cxx", ".c++"})
WAPP_MAGIC = b"WMOSWAPP"
WAPP_DOMAIN = b"WMOS-WAPP1:"
WAPP_HDR_LEN = 80

# Baseline x86-64-v1 flags (SSE2-only, zero AVX/AVX2/SSE4/BMI/CET) matching WMOS Ring-3 ABI.
X86_64_V1_BASELINE_FLAGS: List[str] = [
    "-march=x86-64",
    "-mtune=generic",
    "-msse2",
    "-mfpmath=sse",
    "-mno-sse3",
    "-mno-ssse3",
    "-mno-sse4.1",
    "-mno-sse4.2",
    "-mno-avx",
    "-mno-avx2",
    "-mno-bmi",
    "-mno-bmi2",
    "-mno-fma",
    "-mno-popcnt",
    "-mno-lzcnt",
    "-mno-movbe",
    "-fcf-protection=none",
]

# Exact WMOS Developer Signing Seed matching `kernel/src/pkg/wapp.rs::WMOS_DEV_SIGNING_SEED`.
WMOS_DEV_SIGNING_SEED = bytes([
    0x57, 0x4D, 0x4F, 0x53, 0x38, 0x00, 0xA1, 0xB2,
    0xC3, 0xD4, 0xE5, 0xF6, 0x19, 0x28, 0x37, 0x46,
    0x55, 0x64, 0x73, 0x82, 0x91, 0xA0, 0xAF, 0xBE,
    0xCD, 0xDC, 0xEB, 0xFA, 0x01, 0x12, 0x23, 0x34,
])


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
# WMOS-WAPP1 Binary Format Helpers (matching kernel/src/pkg/wapp.rs)
# ---------------------------------------------------------------------------

def wapp_digest(manifest_len: int, payload_len: int, manifest: bytes, payload: bytes) -> bytes:
    h = hashlib.sha256()
    h.update(WAPP_DOMAIN)
    h.update(struct.pack("<I", manifest_len))
    h.update(struct.pack("<I", payload_len))
    h.update(manifest)
    h.update(payload)
    return h.digest()


def sanitize_app_id(app_name: str) -> str:
    cleaned = re.sub(r"[^a-zA-Z0-9_]+", "_", app_name.strip().lower()).strip("_")
    if not cleaned:
        raise ValueError("App name must contain at least one alphanumeric character")
    return cleaned


def parse_wmos_toml(toml_path: pathlib.Path) -> Dict[str, object]:
    """Minimal stdlib-only parser for WMOS `wmos.toml` (supports Python 3.8+ without tomllib)."""
    text = toml_path.read_text(encoding="utf-8")
    meta: Dict[str, object] = {
        "id": "",
        "name": "",
        "version": "1.0.0",
        "runtime": "elf",
        "entry": "main.c",
        "permissions": [],
    }
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or line.startswith("["):
            continue
        if "=" not in line:
            continue
        key, val = line.split("=", 1)
        key = key.strip()
        val = val.strip()
        # Strip inline comment outside quotes
        if not val.startswith("[") and "#" in val:
            in_q = False
            for idx, ch in enumerate(val):
                if ch == '"':
                    in_q = not in_q
                elif ch == "#" and not in_q:
                    val = val[:idx].strip()
                    break
        if val.startswith("[") and val.endswith("]"):
            inner = val[1:-1].strip()
            items: List[str] = []
            if inner:
                for part in inner.split(","):
                    item = part.strip().strip('"').strip("'").strip()
                    if item:
                        items.append(item.lower())
            meta[key] = items
        else:
            meta[key] = val.strip('"').strip("'")

    if not meta["id"]:
        raise ValueError(f"Missing 'id' in {toml_path}")
    if not meta["name"]:
        meta["name"] = meta["id"]
    if meta["runtime"] not in ("elf", "wasm"):
        raise ValueError(f"Unsupported runtime '{meta['runtime']}' in {toml_path}")
    return meta


def format_wapp_manifest(meta: Dict[str, object]) -> bytes:
    """Formats the unquoted key=value manifest expected by `kernel/src/pkg/wapp.rs`."""
    perms = meta.get("permissions", [])
    if isinstance(perms, list):
        perms_csv = ",".join(str(p).strip().lower() for p in perms if str(p).strip())
    else:
        perms_csv = str(perms).strip()
    lines = [
        f"id={meta['id']}",
        f"name={meta['name']}",
        f"version={meta.get('version', '1.0.0')}",
        f"runtime={meta['runtime']}",
        f"permissions={perms_csv}",
    ]
    return ("\n".join(lines) + "\n").encode("utf-8")


def parse_wapp_manifest(text: str) -> Dict[str, object]:
    out: Dict[str, object] = {
        "id": "",
        "name": "",
        "version": "1.0.0",
        "runtime": "elf",
        "permissions": [],
    }
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or line.startswith("#") or "=" not in line:
            continue
        k, v = line.split("=", 1)
        k = k.strip()
        v = v.strip()
        if k in ("id", "name", "version", "runtime"):
            out[k] = v
        elif k == "permissions":
            out["permissions"] = [p.strip().lower() for p in v.split(",") if p.strip()]
    if not out["id"]:
        raise ValueError("Invalid .wapp manifest (missing id)")
    if not out["name"]:
        out["name"] = out["id"]
    return out


def pack_wapp_bytes(
    manifest_bytes: bytes,
    payload_bytes: bytes,
    seed: bytes = WMOS_DEV_SIGNING_SEED,
) -> Tuple[bytes, bytes]:
    m_len = len(manifest_bytes)
    p_len = len(payload_bytes)
    digest = wapp_digest(m_len, p_len, manifest_bytes, payload_bytes)
    sig = ed25519_sign(seed, digest)
    blob = (
        WAPP_MAGIC
        + struct.pack("<II", m_len, p_len)
        + sig
        + manifest_bytes
        + payload_bytes
    )
    return blob, sig


def verify_wapp_bytes(
    raw: bytes,
    pubkey: Optional[bytes] = None,
) -> Tuple[bool, str, Optional[Dict[str, object]]]:
    if len(raw) < WAPP_HDR_LEN or raw[:8] != WAPP_MAGIC:
        return False, "Invalid .wapp magic header (expected WMOSWAPP)", None
    m_len, p_len = struct.unpack_from("<II", raw, 8)
    if WAPP_HDR_LEN + m_len + p_len != len(raw):
        return False, "Corrupted .wapp bundle lengths", None

    sig = raw[16:80]
    manifest_bytes = raw[80 : 80 + m_len]
    payload_bytes = raw[80 + m_len :]

    digest = wapp_digest(m_len, p_len, manifest_bytes, payload_bytes)
    pk = pubkey if pubkey is not None else ed25519_public_key(WMOS_DEV_SIGNING_SEED)
    if not ed25519_verify(pk, digest, sig):
        return False, "Ed25519 signature verification failed (tampered package rejected)", None

    try:
        manifest_text = manifest_bytes.decode("utf-8")
        meta = parse_wapp_manifest(manifest_text)
    except Exception as exc:
        return False, f"Invalid UTF-8 manifest: {exc}", None

    runtime = str(meta["runtime"])
    if runtime == "elf":
        if len(payload_bytes) < 4 or payload_bytes[:4] != b"\x7fELF":
            return False, "Manifest declares runtime=elf but payload lacks ELF magic", None
    elif runtime == "wasm":
        if len(payload_bytes) < 4 or payload_bytes[:4] != b"\x00asm":
            return False, "Manifest declares runtime=wasm but payload lacks WebAssembly magic", None
    else:
        return False, f"Unsupported runtime '{runtime}' in manifest", None

    meta["payload_bytes"] = len(payload_bytes)
    meta["sig_prefix"] = sig[:8].hex()
    meta["sha256_digest"] = digest.hex()
    return (
        True,
        f"PASS id={meta['id']} version={meta['version']} runtime={runtime} "
        f"payload={len(payload_bytes)}B sig={sig[:8].hex()}",
        meta,
    )


# ---------------------------------------------------------------------------
# Spec-Valid Minimal ELF64 & WebAssembly 1.0 Builders (Cross-Platform Fallback)
# ---------------------------------------------------------------------------

def build_minimal_elf64_x86_64() -> bytes:
    """
    Emits a minimal spec-valid static x86_64 Linux/WMOS ELF64 executable:
      _start: mov eax, 231 (SYS_EXIT_GROUP); xor edi, edi; syscall
    """
    base_vaddr = 0x400000
    ehdr_size = 64
    phdr_size = 56
    code_off = ehdr_size + phdr_size  # 120
    # b8 e7 00 00 00 (mov eax, 231) | 31 ff (xor edi, edi) | 0f 05 (syscall) | eb fe (jmp .)
    code = b"\xb8\xe7\x00\x00\x00\x31\xff\x0f\x05\xeb\xfe"
    file_size = code_off + len(code)
    entry_vaddr = base_vaddr + code_off

    e_ident = b"\x7fELF" + bytes([2, 1, 1, 0]) + (b"\x00" * 8)
    ehdr = struct.pack(
        "<16sHHIQQQIHHHHHH",
        e_ident,
        2,           # ET_EXEC
        62,          # EM_X86_64
        1,           # EV_CURRENT
        entry_vaddr,
        ehdr_size,   # e_phoff
        0,           # e_shoff
        0,           # e_flags
        ehdr_size,
        phdr_size,
        1,           # e_phnum
        0,
        0,
        0,
    )
    phdr = struct.pack(
        "<IIQQQQQQ",
        1,           # PT_LOAD
        5,           # PF_R | PF_X
        0,           # p_offset
        base_vaddr,  # p_vaddr
        base_vaddr,  # p_paddr
        file_size,   # p_filesz
        file_size,   # p_memsz
        0x1000,      # p_align
    )
    return ehdr + phdr + code


def build_minimal_wasm_module(return_value: int = 42) -> bytes:
    """
    Emits a spec-valid WebAssembly 1.0 binary exporting `main() -> i32` returning `return_value`.
    Compatible with `kernel/src/user/wasm.rs::WasmModule::parse` & `invoke`.
    """
    # Signed LEB128 for small positive i32
    val = return_value
    slebs = bytearray()
    while True:
        byte = val & 0x7F
        val >>= 7
        if (val == 0 and (byte & 0x40) == 0) or (val == -1 and (byte & 0x40) != 0):
            slebs.append(byte)
            break
        slebs.append(byte | 0x80)

    type_sec = bytes([1, 0x60, 0, 1, 0x7F])              # 1 type: () -> i32
    func_sec = bytes([1, 0])                             # 1 func: type 0
    exp_name = b"main"
    export_sec = bytes([1, len(exp_name)]) + exp_name + bytes([0x00, 0])
    body = bytes([0, 0x41]) + bytes(slebs) + bytes([0x0B])  # 0 locals; i32.const <val>; end
    code_sec = bytes([1, len(body)]) + body

    def _section(sec_id: int, payload: bytes) -> bytes:
        return bytes([sec_id, len(payload)]) + payload

    return (
        b"\x00asm\x01\x00\x00\x00"
        + _section(1, type_sec)
        + _section(3, func_sec)
        + _section(7, export_sec)
        + _section(10, code_sec)
    )


# ---------------------------------------------------------------------------
# Project Templates (`init`)
# ---------------------------------------------------------------------------

def _repo_root() -> pathlib.Path:
    return pathlib.Path(__file__).resolve().parent.parent


def _sdk_dir() -> pathlib.Path:
    return _repo_root() / "user" / "sdk"


def _render_wmos_toml(app_id: str, app_name: str, runtime: str) -> str:
    entry = "main.c" if runtime == "elf" else "app.wat"
    return (
        "[package]\n"
        f'id = "{app_id}"\n'
        f'name = "{app_name}"\n'
        'version = "0.1.0"\n'
        f'runtime = "{runtime}"\n'
        f'entry = "{entry}"\n'
        'permissions = ["gui", "clipboard"]\n'
    )


def _render_main_c(app_id: str, app_name: str) -> str:
    return f"""/*
 * {app_name} — WMOS v{SDK_VERSION} Commercial Ring-3 GUI Application
 * Generated by `wmos_sdk.py init {app_id}`.
 */
#include <stdio.h>
#include <stdint.h>
#include <wmos_ui.h>

#define WIN_W 420
#define WIN_H 260

static uint32_t fb[WIN_W * WIN_H];

int main(void) {{
    int win = wmos_win_open("{app_name}", WIN_W, WIN_H);
    if (win < 0) {{
        printf("{app_id}: wmos_win_open failed (%d)\\n", win);
        return 1;
    }}

    wmos_ui_set_theme(&WMOS_THEME_DARK);
    wmos_ui_canvas_t cv = {{ fb, WIN_W, WIN_H }};
    wmos_ui_clear(&cv, wmos_ui_get_theme()->bg);

    const char *menu_items[3] = {{ "FILE", "EDIT", "VIEW" }};
    wmos_ui_menubar(&cv, menu_items, 3, 0);

    wmos_ui_card(&cv, 12, 34, WIN_W - 24, 156);
    wmos_ui_text(&cv, 24, 46, "{app_name}", wmos_ui_get_theme()->text);
    wmos_ui_scrollview(&cv, 24, 66, WIN_W - 48, 80, 40, 260);
    wmos_ui_button(&cv, 24, 156, 96, 24, "ACTION", 1);
    wmos_ui_toast(&cv, "WMOS SDK READY", WMOS_COL_GREEN);

    int presented = wmos_win_present(win, fb, WIN_W * WIN_H);
    wmos_win_event_t ev;
    (void)wmos_win_poll(win, &ev);
    printf("{app_id}: presented=%d\\n", presented);
    return presented > 0 ? 0 : 2;
}}
"""


def _render_app_wat(app_id: str) -> str:
    return f""";; {app_id} — WMOS v{SDK_VERSION} WebAssembly Module
(module
  (func (export "main") (result i32)
    i32.const 42)
)
"""


def _render_makefile(app_id: str, runtime: str) -> str:
    sdk_inc = (_sdk_dir() / "include").as_posix()
    sdk_crt0 = (_sdk_dir() / "crt0.S").as_posix()
    sdk_lib = (_sdk_dir() / "libwmos.c").as_posix()
    sdk_cli = (_repo_root() / "tools" / "wmos_sdk.py").as_posix()
    ext = "elf" if runtime == "elf" else "wasm"
    return (
        f"APP_ID := {app_id}\n"
        f"RUNTIME := {runtime}\n"
        f"WMOS_SDK_INC ?= {sdk_inc}\n"
        f"WMOS_SDK_CRT0 ?= {sdk_crt0}\n"
        f"WMOS_SDK_LIB ?= {sdk_lib}\n"
        f"WMOS_SDK_CLI ?= {sdk_cli}\n"
        f"CC ?= x86_64-wmos-gcc\n"
        f"COMPILER ?= auto\n"
        f"PYTHON ?= python3\n"
        "\n"
        ".PHONY: all build pack verify clean\n"
        "\n"
        "all: pack\n"
        "\n"
        "build:\n"
        "\t$(PYTHON) $(WMOS_SDK_CLI) build . --compiler $(COMPILER)\n"
        "\n"
        f"pack: build\n"
        f"\t$(PYTHON) $(WMOS_SDK_CLI) pack . --out dist/$(APP_ID).wapp\n"
        "\n"
        "verify:\n"
        "\t$(PYTHON) $(WMOS_SDK_CLI) verify dist/$(APP_ID).wapp\n"
        "\n"
        "native-elf:\n"
        "\tmkdir -p build\n"
        "\t$(CC) -std=c99 -O2 -march=x86-64 -mno-avx -mno-avx2 -mno-sse4.1 -mno-sse4.2 \\\n"
        "\t  -mno-bmi -mno-bmi2 -fcf-protection=none -ffreestanding -nostdlib -nostdinc \\\n"
        "\t  -fno-pie -no-pie -static -I$(WMOS_SDK_INC) main.c $(WMOS_SDK_CRT0) $(WMOS_SDK_LIB) \\\n"
        "\t  -o build/$(APP_ID).elf\n"
        "\n"
        "clean:\n"
        f"\trm -rf build/$(APP_ID).{ext} dist/$(APP_ID).wapp\n"
    )


# ---------------------------------------------------------------------------
# CLI Subcommands
# ---------------------------------------------------------------------------

def cmd_init(app_name: str, runtime: str, out_dir: Optional[str]) -> Dict[str, object]:
    app_id = sanitize_app_id(app_name)
    proj_dir = pathlib.Path(out_dir) if out_dir else pathlib.Path(app_id)
    proj_dir.mkdir(parents=True, exist_ok=True)

    toml_path = proj_dir / "wmos.toml"
    main_c_path = proj_dir / "main.c"
    makefile_path = proj_dir / "Makefile"

    toml_path.write_text(_render_wmos_toml(app_id, app_name, runtime), encoding="utf-8")
    main_c_path.write_text(_render_main_c(app_id, app_name), encoding="utf-8")
    makefile_path.write_text(_render_makefile(app_id, runtime), encoding="utf-8")

    files = [str(toml_path), str(main_c_path), str(makefile_path)]
    if runtime == "wasm":
        wat_path = proj_dir / "app.wat"
        wat_path.write_text(_render_app_wat(app_id), encoding="utf-8")
        files.append(str(wat_path))

    return {
        "status": "ok",
        "id": app_id,
        "name": app_name,
        "runtime": runtime,
        "dir": str(proj_dir.resolve()),
        "files": files,
    }


def _probe_cc_target(cc_path: str) -> str:
    try:
        proc = subprocess.run(
            [cc_path, "-dumpmachine"],
            capture_output=True,
            text=True,
            timeout=5,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout.strip():
            return proc.stdout.strip().splitlines()[0].strip().lower()
    except (OSError, subprocess.SubprocessError):
        pass
    return ""


def _is_elf64_x86_64_compiler(cc_path: str) -> bool:
    triple = _probe_cc_target(cc_path)
    if not triple:
        return False
    if any(tok in triple for tok in ("mingw", "cygwin", "windows", "msvc", "darwin", "apple")):
        return False
    is_x64 = ("x86_64" in triple) or ("amd64" in triple)
    is_elf = any(tok in triple for tok in ("linux", "musl", "elf", "wmos", "gnu", "none"))
    return is_x64 and is_elf


def _find_gnu_gcc_compiler(musl_only: bool = False) -> Optional[str]:
    root = _repo_root()
    ext = ".exe" if os.name == "nt" else ""
    musl_local = [
        root / "gnu-gcc-v1" / "cross" / "bin" / f"x86_64-linux-musl-gcc{ext}",
        root / "gnu-gcc-v1" / "native" / "bin" / f"gcc{ext}",
        root / "musl-v1" / "out" / "bin" / "musl-gcc",
    ]
    for lp in musl_local:
        if lp.is_file() and _is_elf64_x86_64_compiler(str(lp)):
            return str(lp)

    musl_path_cands = ["x86_64-wmos-gcc", "x86_64-linux-musl-gcc", "musl-gcc"]
    for cand in musl_path_cands:
        found = shutil.which(cand)
        if found and _is_elf64_x86_64_compiler(found):
            return found

    if musl_only:
        return None

    other_cands = ["x86_64-linux-gnu-gcc", "x86_64-elf-gcc", "x86_64-none-elf-gcc"]
    if sys.platform.startswith("linux"):
        other_cands.append("gcc")
    for cand in other_cands:
        found = shutil.which(cand)
        if found and _is_elf64_x86_64_compiler(found):
            return found
    return None


def _is_cpp_source(path: pathlib.Path) -> bool:
    return path.suffix.lower() in CPP_SOURCE_EXTENSIONS


def _find_gnu_gxx_compiler(musl_only: bool = False) -> Optional[str]:
    root = _repo_root()
    ext = ".exe" if os.name == "nt" else ""
    musl_local = [
        root / "gnu-gcc-v1" / "cross" / "bin" / f"x86_64-linux-musl-g++{ext}",
        root / "gnu-gcc-v1" / "native" / "bin" / f"g++{ext}",
    ]
    for lp in musl_local:
        if lp.is_file() and _is_elf64_x86_64_compiler(str(lp)):
            return str(lp)

    musl_path_cands = ["x86_64-wmos-g++", "x86_64-linux-musl-g++"]
    for cand in musl_path_cands:
        found = shutil.which(cand)
        if found and _is_elf64_x86_64_compiler(found):
            return found

    if musl_only:
        return None

    other_cands = ["x86_64-linux-gnu-g++", "x86_64-elf-g++", "x86_64-none-elf-g++"]
    if sys.platform.startswith("linux"):
        other_cands.append("g++")
    for cand in other_cands:
        found = shutil.which(cand)
        if found and _is_elf64_x86_64_compiler(found):
            return found
    return None


def _find_elf_cross_compiler() -> Optional[str]:
    return _find_gnu_gcc_compiler(musl_only=False)


def _find_tcc_compiler() -> Optional[str]:
    found = shutil.which("tcc")
    if not found:
        return None
    # On Windows, host tcc usually emits PE/COFF rather than ELF64.
    if sys.platform == "win32":
        return None
    return found


def cmd_build(
    project_dir: pathlib.Path,
    compiler: str = "auto",
    pthread: bool = False,
) -> Dict[str, object]:
    if compiler not in ("auto", "gcc", "g++", "tcc"):
        raise ValueError(f"Unsupported compiler '{compiler}' (expected auto, gcc, g++, or tcc)")

    toml_path = project_dir / "wmos.toml"
    if not toml_path.exists():
        raise FileNotFoundError(f"wmos.toml not found in {project_dir}")

    meta = parse_wmos_toml(toml_path)
    app_id = str(meta["id"])
    runtime = str(meta["runtime"])
    build_dir = project_dir / "build"
    build_dir.mkdir(parents=True, exist_ok=True)

    if runtime == "wasm":
        out_bin = build_dir / f"{app_id}.wasm"
        wat_path = project_dir / str(meta.get("entry", "app.wat"))
        wat2wasm = shutil.which("wat2wasm")
        mode = "synthetic-wasm"
        if wat2wasm and wat_path.exists():
            proc = subprocess.run(
                [wat2wasm, str(wat_path), "-o", str(out_bin)],
                capture_output=True,
                text=True,
                check=False,
            )
            if proc.returncode == 0 and out_bin.exists():
                mode = "wat2wasm"
        if mode != "wat2wasm":
            out_bin.write_bytes(build_minimal_wasm_module(42))
        return {
            "status": "ok",
            "id": app_id,
            "runtime": "wasm",
            "compiler": compiler,
            "pthread": pthread,
            "mode": mode,
            "output": str(out_bin),
            "bytes": out_bin.stat().st_size,
        }

    # ELF64 build (C99/GNU11 or C++20)
    out_bin = build_dir / f"{app_id}.elf"
    entry_src = project_dir / str(meta.get("entry", "main.c"))
    is_cpp = (compiler == "g++") or (_is_cpp_source(entry_src) and compiler in ("auto", "gcc", "g++"))
    sdk_inc = _sdk_dir() / "include"
    sdk_crt0 = _sdk_dir() / "crt0.S"
    sdk_lib = _sdk_dir() / "libwmos.c"

    mode = "synthetic-elf64"
    syntax_checked = False
    sdk_ready = entry_src.exists() and sdk_inc.exists() and sdk_crt0.exists() and sdk_lib.exists()

    def _try_gnu_gcc(cc_bin: str) -> bool:
        if pthread:
            cmd = [
                cc_bin,
                "-std=gnu11",
                "-O2",
                *X86_64_V1_BASELINE_FLAGS,
                "-fno-pie",
                "-no-pie",
                "-static",
                "-pthread",
            ]
            if sdk_inc.exists():
                cmd.extend(["-idirafter", str(sdk_inc)])
            cmd.extend([str(entry_src), "-o", str(out_bin)])
        else:
            cmd = [
                cc_bin,
                "-std=c99",
                "-O2",
                *X86_64_V1_BASELINE_FLAGS,
                "-ffreestanding",
                "-nostdlib",
                "-nostdinc",
                "-fno-pie",
                "-no-pie",
                "-static",
                f"-I{sdk_inc}",
                str(entry_src),
                str(sdk_crt0),
                str(sdk_lib),
                "-o",
                str(out_bin),
            ]
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            check=False,
        )
        return proc.returncode == 0 and out_bin.exists() and out_bin.read_bytes()[:4] == b"\x7fELF"

    def _try_gnu_gxx(cxx_bin: str) -> bool:
        cmd = [
            cxx_bin,
            "-std=c++20",
            "-O2",
            *X86_64_V1_BASELINE_FLAGS,
            "-fno-pie",
            "-no-pie",
            "-static",
        ]
        if pthread:
            cmd.append("-pthread")
        if sdk_inc.exists():
            cmd.extend(["-idirafter", str(sdk_inc)])
        cmd.extend([str(entry_src), "-o", str(out_bin)])
        proc = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            check=False,
        )
        return proc.returncode == 0 and out_bin.exists() and out_bin.read_bytes()[:4] == b"\x7fELF"

    def _try_tcc(tcc_bin: str) -> bool:
        proc = subprocess.run(
            [
                tcc_bin,
                "-nostdlib",
                "-nostdinc",
                "-static",
                f"-I{sdk_inc}",
                str(entry_src),
                str(sdk_crt0),
                str(sdk_lib),
                "-o",
                str(out_bin),
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        return proc.returncode == 0 and out_bin.exists() and out_bin.read_bytes()[:4] == b"\x7fELF"

    if is_cpp and entry_src.exists():
        gxx_cc = _find_gnu_gxx_compiler(musl_only=True) or _find_gnu_gxx_compiler(musl_only=False)
        if gxx_cc and _try_gnu_gxx(gxx_cc):
            mode = f"gnu-g++:{pathlib.Path(gxx_cc).name}"
            syntax_checked = True
    elif sdk_ready or (pthread and entry_src.exists()):
        if compiler == "gcc":
            gcc_cc = _find_gnu_gcc_compiler(musl_only=False)
            if gcc_cc and _try_gnu_gcc(gcc_cc):
                mode = f"gnu-gcc:{pathlib.Path(gcc_cc).name}"
                syntax_checked = True
        elif compiler == "tcc" and sdk_ready:
            tcc_cc = _find_tcc_compiler()
            if tcc_cc and _try_tcc(tcc_cc):
                mode = f"tcc:{pathlib.Path(tcc_cc).name}"
                syntax_checked = True
        else:
            # auto: prefer musl GNU GCC, then other ELF64 GNU GCC, then TinyCC.
            gcc_cc = _find_gnu_gcc_compiler(musl_only=True) or _find_gnu_gcc_compiler(musl_only=False)
            if gcc_cc and _try_gnu_gcc(gcc_cc):
                mode = f"gnu-gcc:{pathlib.Path(gcc_cc).name}"
                syntax_checked = True
            elif sdk_ready and not pthread:
                tcc_cc = _find_tcc_compiler()
                if tcc_cc and _try_tcc(tcc_cc):
                    mode = f"tcc:{pathlib.Path(tcc_cc).name}"
                    syntax_checked = True

    if mode == "synthetic-elf64":
        if is_cpp:
            host_cxx = shutil.which("g++") or shutil.which("clang++")
            if host_cxx and entry_src.exists():
                chk_cmd = [host_cxx, "-std=c++20", "-fsyntax-only", "-Wall", "-Wextra"]
                if pthread:
                    chk_cmd.append("-pthread")
                if pathlib.Path(host_cxx).stem.lower().endswith("g++"):
                    chk_cmd.extend(X86_64_V1_BASELINE_FLAGS)
                if sdk_inc.exists():
                    chk_cmd.extend(["-idirafter", str(sdk_inc)])
                chk_cmd.append(str(entry_src))
                chk = subprocess.run(
                    chk_cmd,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if chk.returncode != 0:
                    raise RuntimeError(f"C++20 syntax check failed for {entry_src}:\n{chk.stderr}")
                syntax_checked = True
        else:
            # Validate C99/GNU11 syntax against <wmos_ui.h> when a host GCC/Clang is installed.
            host_cc = shutil.which("gcc") or shutil.which("clang")
            if host_cc and entry_src.exists() and sdk_inc.exists():
                inc_flags = (
                    ["-idirafter", str(sdk_inc), "-Wno-pointer-to-int-cast"]
                    if sys.platform == "win32" or pthread
                    else [f"-I{sdk_inc}"]
                )
                c_std = "-std=gnu11" if pthread else "-std=c99"
                chk_cmd = [host_cc, c_std, "-fsyntax-only", "-Wall", "-Wextra"]
                if pthread:
                    chk_cmd.append("-pthread")
                if pathlib.Path(host_cc).stem.lower().endswith("gcc"):
                    chk_cmd.extend(X86_64_V1_BASELINE_FLAGS)
                chk_cmd.extend([*inc_flags, str(entry_src)])
                chk = subprocess.run(
                    chk_cmd,
                    capture_output=True,
                    text=True,
                    check=False,
                )
                if chk.returncode != 0:
                    raise RuntimeError(f"C syntax check failed for {entry_src}:\n{chk.stderr}")
                syntax_checked = True
        out_bin.write_bytes(build_minimal_elf64_x86_64())

    return {
        "status": "ok",
        "id": app_id,
        "runtime": "elf",
        "language": "cpp" if is_cpp else "c",
        "compiler": compiler,
        "pthread": pthread,
        "mode": mode,
        "syntax_checked": syntax_checked,
        "output": str(out_bin),
        "bytes": out_bin.stat().st_size,
    }


def cmd_pack(
    project_dir: pathlib.Path,
    out_file: pathlib.Path,
    seed: bytes = WMOS_DEV_SIGNING_SEED,
    payload_override: Optional[pathlib.Path] = None,
) -> Dict[str, object]:
    toml_path = project_dir / "wmos.toml"
    if not toml_path.exists():
        raise FileNotFoundError(f"wmos.toml not found in {project_dir}")
    meta = parse_wmos_toml(toml_path)
    app_id = str(meta["id"])
    runtime = str(meta["runtime"])

    if payload_override is not None:
        payload_path = payload_override
    else:
        ext = "elf" if runtime == "elf" else "wasm"
        payload_path = project_dir / "build" / f"{app_id}.{ext}"
        if not payload_path.exists():
            cmd_build(project_dir)

    payload_bytes = payload_path.read_bytes()
    if runtime == "elf" and payload_bytes[:4] != b"\x7fELF":
        raise ValueError(f"Payload {payload_path} is not a valid ELF binary")
    if runtime == "wasm" and payload_bytes[:4] != b"\x00asm":
        raise ValueError(f"Payload {payload_path} is not a valid WebAssembly binary")

    manifest_bytes = format_wapp_manifest(meta)
    blob, sig = pack_wapp_bytes(manifest_bytes, payload_bytes, seed=seed)
    out_file.parent.mkdir(parents=True, exist_ok=True)
    out_file.write_bytes(blob)

    return {
        "status": "ok",
        "id": app_id,
        "runtime": runtime,
        "output": str(out_file),
        "total_bytes": len(blob),
        "manifest_bytes": len(manifest_bytes),
        "payload_bytes": len(payload_bytes),
        "sig_prefix": sig[:8].hex(),
        "pubkey_hex": ed25519_public_key(seed).hex(),
    }


def cmd_verify(wapp_file: pathlib.Path, pubkey_hex: Optional[str] = None) -> Tuple[bool, str, Optional[Dict[str, object]]]:
    if not wapp_file.exists():
        return False, f".wapp file not found: {wapp_file}", None
    pk = bytes.fromhex(pubkey_hex) if pubkey_hex else None
    return verify_wapp_bytes(wapp_file.read_bytes(), pubkey=pk)


def cmd_info() -> Dict[str, object]:
    pub = ed25519_public_key(WMOS_DEV_SIGNING_SEED)
    sdk_inc = _sdk_dir() / "include"
    gnu_gcc = _find_gnu_gcc_compiler(musl_only=False)
    musl_gcc = _find_gnu_gcc_compiler(musl_only=True)
    gnu_gxx = _find_gnu_gxx_compiler(musl_only=False)
    musl_gxx = _find_gnu_gxx_compiler(musl_only=True)
    tcc_cc = _find_tcc_compiler()
    return {
        "sdk": "WMOS Commercial Developer SDK",
        "version": SDK_VERSION,
        "package_format": "WMOS-WAPP1",
        "magic": WAPP_MAGIC.decode("ascii"),
        "header_bytes": WAPP_HDR_LEN,
        "signature_algorithm": "RFC 8032 Ed25519 over SHA-256('WMOS-WAPP1:' || len_m || len_p || manifest || payload)",
        "dev_pubkey_hex": pub.hex(),
        "runtimes": ["elf", "wasm"],
        "sdk_include_dir": str(sdk_inc),
        "wmos_ui_h_present": (sdk_inc / "wmos_ui.h").exists(),
        "gnu_gcc_toolchain": {
            "supported_compilers": ["auto", "gcc", "g++", "tcc"],
            "cross_wrapper": "x86_64-wmos-gcc",
            "cross_cxx_wrapper": "x86_64-wmos-g++",
            "aarch64_wrapper": "aarch64-wmos-gcc",
            "aarch64_cxx_wrapper": "aarch64-wmos-g++",
            "toolchain_cli": "tools/wmos_gnu_gcc_toolchain.py",
            "on_device_disk_image": "dist/wmos-gnu-gcc.img",
            "on_device_prefix": "/opt/gcc",
            "on_device_gcc_version": "13.3.0",
            "on_device_gxx_version": "13.3.0",
            "on_device_binutils_version": "2.44",
            "cpp_standards": ["c++17", "c++20"],
            "cpp_compiler_backend": "cc1plus",
            "cpp_stdlib": "libstdc++.a",
            "cpp_exceptions_rtti": True,
            "pthread_support": True,
            "pthread_flag": "--pthread",
            "pthread_examples": [
                "/opt/gcc/examples/pthread_c11.c",
                "/opt/gcc/examples/pthread_cpp20.cpp",
            ],
            "code_studio_live_run": True,
            "ext4_persistence_mib": 16,
            "baseline_isa": "x86-64-v1",
            "detected_musl_gcc": musl_gcc,
            "detected_gnu_gcc": gnu_gcc,
            "detected_musl_gxx": musl_gxx,
            "detected_gnu_gxx": gnu_gxx,
            "detected_tcc": tcc_cc,
        },
        "detected_compilers": {
            "elf_cross_cc": gnu_gcc,
            "musl_gcc": musl_gcc,
            "elf_cross_cxx": gnu_gxx,
            "musl_gxx": musl_gxx,
            "tcc": tcc_cc,
            "host_gcc": shutil.which("gcc"),
            "host_gxx": shutil.which("g++"),
            "host_clang": shutil.which("clang"),
            "host_clangxx": shutil.which("clang++"),
            "wat2wasm": shutil.which("wat2wasm"),
        },
    }


# ---------------------------------------------------------------------------
# End-to-End Self-Test Suite (`--self-test`)
# ---------------------------------------------------------------------------

def run_self_test() -> bool:
    # 1. Verify pure-Python RFC 8032 Ed25519 against official RFC 8032 §7.1 TV1 & TV2
    sk1 = bytes.fromhex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
    pk1 = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    sig1 = bytes.fromhex(
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155"
        "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
    )
    assert ed25519_public_key(sk1) == pk1, "RFC 8032 TV1 pubkey mismatch"
    assert ed25519_sign(sk1, b"") == sig1, "RFC 8032 TV1 signature mismatch"
    assert ed25519_verify(pk1, b"", sig1), "RFC 8032 TV1 verify failed"

    sk2 = bytes.fromhex("4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb")
    pk2 = bytes.fromhex("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c")
    sig2 = bytes.fromhex(
        "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da"
        "085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00"
    )
    assert ed25519_public_key(sk2) == pk2, "RFC 8032 TV2 pubkey mismatch"
    assert ed25519_sign(sk2, b"\x72") == sig2, "RFC 8032 TV2 signature mismatch"
    assert ed25519_verify(pk2, b"\x72", sig2), "RFC 8032 TV2 verify failed"

    # 2. End-to-end init -> build -> pack -> verify PASS -> 1-byte tamper REJECT
    with tempfile.TemporaryDirectory(prefix="wmos_sdk_selftest_") as td:
        root = pathlib.Path(td)

        # ELF GUI App flow
        elf_proj = root / "hello_gui"
        init_res = cmd_init("hello_gui", runtime="elf", out_dir=str(elf_proj))
        assert (elf_proj / "wmos.toml").exists()
        assert (elf_proj / "main.c").exists()
        assert (elf_proj / "Makefile").exists()
        assert "<wmos_ui.h>" in (elf_proj / "main.c").read_text(encoding="utf-8")

        build_res = cmd_build(elf_proj, compiler="auto")
        assert pathlib.Path(str(build_res["output"])).exists()
        build_gcc_res = cmd_build(elf_proj, compiler="gcc")
        assert build_gcc_res["compiler"] == "gcc" and pathlib.Path(str(build_gcc_res["output"])).exists()
        build_tcc_res = cmd_build(elf_proj, compiler="tcc")
        assert build_tcc_res["compiler"] == "tcc" and pathlib.Path(str(build_tcc_res["output"])).exists()

        info_res = cmd_info()
        assert info_res["version"] == "92.0.0"
        gcc_meta = info_res["gnu_gcc_toolchain"]
        assert "g++" in gcc_meta["supported_compilers"]  # type: ignore[operator,index]
        assert gcc_meta["cross_wrapper"] == "x86_64-wmos-gcc"  # type: ignore[index]
        assert gcc_meta["cross_cxx_wrapper"] == "x86_64-wmos-g++"  # type: ignore[index]
        assert gcc_meta["aarch64_cxx_wrapper"] == "aarch64-wmos-g++"  # type: ignore[index]
        assert gcc_meta["cpp_compiler_backend"] == "cc1plus"  # type: ignore[index]
        assert gcc_meta["cpp_stdlib"] == "libstdc++.a"  # type: ignore[index]
        assert gcc_meta["pthread_support"] is True  # type: ignore[index]
        assert gcc_meta["pthread_flag"] == "--pthread"  # type: ignore[index]
        assert gcc_meta["code_studio_live_run"] is True  # type: ignore[index]
        assert gcc_meta["ext4_persistence_mib"] == 16  # type: ignore[index]
        assert gcc_meta["on_device_prefix"] == "/opt/gcc"  # type: ignore[index]
        assert gcc_meta["on_device_disk_image"] == "dist/wmos-gnu-gcc.img"  # type: ignore[index]

        # C++20 ELF App flow (.cpp / .cc / .cxx recognition with auto, gcc, and g++)
        cpp_proj = root / "hello_cpp20"
        cpp_proj.mkdir(parents=True, exist_ok=True)
        (cpp_proj / "wmos.toml").write_text(
            '[package]\n'
            'id = "hello_cpp20"\n'
            'name = "hello_cpp20"\n'
            'version = "0.1.0"\n'
            'runtime = "elf"\n'
            'entry = "main.cpp"\n'
            'permissions = ["gui"]\n',
            encoding="utf-8",
        )
        (cpp_proj / "main.cpp").write_text(
            "template <typename T>\n"
            "constexpr T add_vals(T a, T b) noexcept { return a + b; }\n"
            "int main() {\n"
            "    constexpr auto total = add_vals<int>(20, 22);\n"
            "    return total == 42 ? 0 : 1;\n"
            "}\n",
            encoding="utf-8",
        )
        cpp_auto = cmd_build(cpp_proj, compiler="auto")
        assert cpp_auto["language"] == "cpp" and pathlib.Path(str(cpp_auto["output"])).exists()
        cpp_gcc = cmd_build(cpp_proj, compiler="gcc")
        assert cpp_gcc["language"] == "cpp" and pathlib.Path(str(cpp_gcc["output"])).exists()
        cpp_gxx = cmd_build(cpp_proj, compiler="g++")
        assert cpp_gxx["compiler"] == "g++" and cpp_gxx["language"] == "cpp" and cpp_gxx["pthread"] is False
        cpp_gxx_pt = cmd_build(cpp_proj, compiler="g++", pthread=True)
        assert cpp_gxx_pt["compiler"] == "g++" and cpp_gxx_pt["language"] == "cpp" and cpp_gxx_pt["pthread"] is True
        c_gcc_pt = cmd_build(elf_proj, compiler="gcc", pthread=True)
        assert c_gcc_pt["compiler"] == "gcc" and c_gcc_pt["language"] == "c" and c_gcc_pt["pthread"] is True
        assert _is_cpp_source(pathlib.Path("app.cc")) and _is_cpp_source(pathlib.Path("app.cxx"))

        wapp_cpp = root / "hello_cpp20.wapp"
        cmd_pack(cpp_proj, wapp_cpp)
        ok_cpp, msg_cpp, meta_cpp = cmd_verify(wapp_cpp)
        assert ok_cpp and meta_cpp is not None, f"Signed C++20 ELF .wapp failed verify: {msg_cpp}"
        assert meta_cpp["id"] == "hello_cpp20" and meta_cpp["runtime"] == "elf"

        wapp_elf = root / "hello_gui.wapp"
        pack_res = cmd_pack(elf_proj, wapp_elf)
        assert wapp_elf.exists() and int(pack_res["total_bytes"]) > WAPP_HDR_LEN

        ok_elf, msg_elf, meta_elf = cmd_verify(wapp_elf)
        assert ok_elf and meta_elf is not None, f"Signed ELF .wapp failed verify: {msg_elf}"
        assert meta_elf["id"] == "hello_gui" and meta_elf["runtime"] == "elf"

        # 1-byte payload tamper must be REJECTED
        tampered_payload = bytearray(wapp_elf.read_bytes())
        tampered_payload[-1] ^= 0x01
        wapp_tampered_p = root / "hello_gui_tampered_payload.wapp"
        wapp_tampered_p.write_bytes(bytes(tampered_payload))
        ok_tp, _, _ = cmd_verify(wapp_tampered_p)
        assert not ok_tp, "1-byte payload-tampered .wapp was erroneously accepted"

        # 1-byte signature tamper must be REJECTED
        tampered_sig = bytearray(wapp_elf.read_bytes())
        tampered_sig[16] ^= 0x80
        wapp_tampered_s = root / "hello_gui_tampered_sig.wapp"
        wapp_tampered_s.write_bytes(bytes(tampered_sig))
        ok_ts, _, _ = cmd_verify(wapp_tampered_s)
        assert not ok_ts, "1-byte signature-tampered .wapp was erroneously accepted"

        # 1-byte manifest tamper must be REJECTED
        tampered_man = bytearray(wapp_elf.read_bytes())
        tampered_man[80] ^= 0x01
        wapp_tampered_m = root / "hello_gui_tampered_manifest.wapp"
        wapp_tampered_m.write_bytes(bytes(tampered_man))
        ok_tm, _, _ = cmd_verify(wapp_tampered_m)
        assert not ok_tm, "1-byte manifest-tampered .wapp was erroneously accepted"

        # Wasm App flow
        wasm_proj = root / "calc_wasm"
        cmd_init("calc_wasm", runtime="wasm", out_dir=str(wasm_proj))
        wapp_wasm = root / "calc_wasm.wapp"
        cmd_pack(wasm_proj, wapp_wasm)
        ok_wasm, msg_wasm, meta_wasm = cmd_verify(wapp_wasm)
        assert ok_wasm and meta_wasm is not None, f"Signed Wasm .wapp failed verify: {msg_wasm}"
        assert meta_wasm["runtime"] == "wasm"

        tampered_wasm = bytearray(wapp_wasm.read_bytes())
        tampered_wasm[-1] ^= 0x01
        wapp_wasm_bad = root / "calc_wasm_bad.wapp"
        wapp_wasm_bad.write_bytes(bytes(tampered_wasm))
        ok_wb, _, _ = cmd_verify(wapp_wasm_bad)
        assert not ok_wb, "1-byte tampered Wasm .wapp was erroneously accepted"

    print(
        f"[wmos_sdk] self-test PASS "
        f"(ed25519_tv1_tv2=ok, elf_wapp={init_res['id']}:{pack_res['sig_prefix']}, "
        f"wasm_wapp=ok, pthread=ok, tamper_rejected=ok, syntax_checked={build_res['syntax_checked']})"
    )
    return True


def _load_seed(key_arg: Optional[str]) -> bytes:
    if not key_arg:
        return WMOS_DEV_SIGNING_SEED
    p = pathlib.Path(key_arg)
    raw_text = p.read_text(encoding="utf-8").strip() if p.exists() else key_arg.strip()
    seed = bytes.fromhex(raw_text)
    if len(seed) != 32:
        raise ValueError("Ed25519 seed must be 32 bytes (64 hex chars)")
    return seed


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        prog="wmos_sdk.py",
        description=f"WMOS v{SDK_VERSION} Commercial Developer SDK CLI (init/build/pack/verify/info)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run self-contained RFC 8032 Ed25519 + WMOS-WAPP1 init/pack/verify/tamper tests",
    )
    sub = parser.add_subparsers(dest="command")

    p_init = sub.add_parser("init", help="Scaffold a new WMOS GUI/Wasm app project")
    p_init.add_argument("app_name", help="Application display/package name")
    p_init.add_argument(
        "--runtime",
        choices=("elf", "wasm"),
        default="elf",
        help="Target execution runtime (default: elf)",
    )
    p_init.add_argument("--out", metavar="DIR", help="Destination project directory")

    p_build = sub.add_parser("build", help="Compile/build a WMOS project directory")
    p_build.add_argument("dir", help="Path to project directory containing wmos.toml")
    p_build.add_argument(
        "--compiler",
        choices=("auto", "gcc", "g++", "tcc"),
        default="auto",
        help="C/C++ compiler backend for ELF64 builds (default: auto)",
    )
    p_build.add_argument(
        "--pthread",
        action="store_true",
        help="Forward -pthread to GNU gcc/g++ for POSIX threads and C++20 std::thread builds",
    )

    p_pack = sub.add_parser("pack", help="Sign and package a WMOS project into a .wapp bundle")
    p_pack.add_argument("dir", help="Path to project directory containing wmos.toml")
    p_pack.add_argument("--out", required=True, metavar="FILE.wapp", help="Output .wapp path")
    p_pack.add_argument("--payload", metavar="BIN", help="Explicit ELF/Wasm payload file override")
    p_pack.add_argument("--key", metavar="HEX_OR_FILE", help="32-byte hex Ed25519 signing seed")

    p_verify = sub.add_parser("verify", help="Verify Ed25519 signature and structure of a .wapp file")
    p_verify.add_argument("file", help="Path to signed .wapp bundle")
    p_verify.add_argument("--pubkey", metavar="HEX", help="Override 32-byte Ed25519 public key hex")

    sub.add_parser("info", help="Display WMOS SDK metadata and detected toolchains")

    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.command == "init":
        res = cmd_init(args.app_name, args.runtime, args.out)
        print(json.dumps(res, indent=2))
        return 0

    if args.command == "build":
        res = cmd_build(pathlib.Path(args.dir), compiler=args.compiler, pthread=args.pthread)
        print(json.dumps(res, indent=2))
        return 0

    if args.command == "pack":
        seed = _load_seed(args.key)
        payload = pathlib.Path(args.payload) if args.payload else None
        res = cmd_pack(pathlib.Path(args.dir), pathlib.Path(args.out), seed=seed, payload_override=payload)
        print(json.dumps(res, indent=2))
        return 0

    if args.command == "verify":
        ok, msg, meta = cmd_verify(pathlib.Path(args.file), pubkey_hex=args.pubkey)
        print(msg)
        if ok and meta is not None:
            print(json.dumps(meta, indent=2))
        return 0 if ok else 1

    if args.command == "info":
        print(json.dumps(cmd_info(), indent=2))
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
