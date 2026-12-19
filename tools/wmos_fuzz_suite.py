#!/usr/bin/env python3
"""
WMOS v45.0.0 Host Automated Fuzzing & Regression Suite (`tools/wmos_fuzz_suite.py`).

Pure Python 3 stdlib CLI exercising randomized mutation and boundary fuzzing against:
  1. `tools/wmos_secureboot_sign.py` (PE/COFF Authenticode parser, Ed25519, PEM, .sbsig.json)
  2. `tools/wmos_agent_sdk.py` (Zero-Trust HMAC-SHA256 request signing, verification & error boundaries)
  3. Synthetic malformed ELF64 binary corpora (mirroring `kernel/src/user/elf.rs`)
  4. Synthetic malformed Ed25519-signed `.wapp` package corpora (mirroring `kernel/src/pkg/wapp.rs`)
  5. Synthetic malformed HTTP/2 frame & RFC 7541 HPACK header corpora (mirroring `kernel/src/net/http2.rs`)
  6. Synthetic malformed JSON / WMOS Agent API payload corpora

Verifies zero unhandled crashes (`ValueError`/`RuntimeError` boundary rejections only —
never unexpected `IndexError`, `struct.error`, `RecursionError`, or `UnicodeDecodeError` escapes).
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import hashlib
import hmac
import io
import json
import pathlib
import random
import struct
import sys
import tempfile
import time
import urllib.error
import urllib.request
from typing import Any, Callable, Dict, Iterator, List, Optional, Tuple

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import wmos_agent_sdk  # noqa: E402
import wmos_secureboot_sign  # noqa: E402

DEFAULT_SEED = 0x574D4F5346555A5A
USER_ADDR_CEIL = 0x0000_7000_0000_0000
WAPP_MAGIC = b"WMOSWAPP"
WAPP_HDR_LEN = 80
MAX_JSON_DEPTH = 64

# RFC 7541 Appendix A static table size (1..=61)
HPACK_STATIC_COUNT = 61


@dataclasses.dataclass
class TargetStats:
    name: str
    cases: int = 0
    accepted: int = 0
    rejected: int = 0
    crashes: int = 0
    crash_samples: List[str] = dataclasses.field(default_factory=list)

    def record_crash(self, detail: str) -> None:
        self.crashes += 1
        if len(self.crash_samples) < 5:
            self.crash_samples.append(detail)


# ---------------------------------------------------------------------------
# Deterministic Mutation Helpers
# ---------------------------------------------------------------------------

_INTERESTING_BYTES = (0x00, 0x01, 0x02, 0x1F, 0x20, 0x7E, 0x7F, 0x80, 0xFE, 0xFF)


def mutate_bytes(rng: random.Random, seed_data: bytes, protect_prefix: int = 0) -> bytes:
    buf = bytearray(seed_data)
    ops = rng.randint(1, 5)
    for _ in range(ops):
        if len(buf) <= protect_prefix:
            buf.extend(rng.randbytes(rng.randint(1, 16)))
            continue
        choice = rng.randrange(6)
        if choice == 0:
            # Flip 1 bit
            idx = rng.randrange(protect_prefix, len(buf))
            buf[idx] ^= 1 << rng.randrange(8)
        elif choice == 1:
            # Inject interesting boundary byte
            idx = rng.randrange(protect_prefix, len(buf))
            buf[idx] = rng.choice(_INTERESTING_BYTES)
        elif choice == 2:
            # Truncate
            new_len = rng.randrange(protect_prefix, len(buf))
            del buf[new_len:]
        elif choice == 3:
            # Overwrite 2-byte or 4-byte boundary integer
            idx = rng.randrange(protect_prefix, len(buf))
            val = rng.choice((0, 1, 0x7FFF, 0x8000, 0xFFFF, 0x7FFFFFFF, 0xFFFFFFFF))
            chunk = struct.pack("<I", val) if val > 0xFFFF else struct.pack("<H", val)
            end = min(len(buf), idx + len(chunk))
            buf[idx:end] = chunk[: end - idx]
        elif choice == 4:
            # Delete a slice
            start = rng.randrange(protect_prefix, len(buf))
            end = min(len(buf), start + rng.randint(1, 16))
            del buf[start:end]
        else:
            # Insert/append short random bytes
            if len(buf) < 4096:
                pos = rng.randrange(protect_prefix, len(buf) + 1)
                buf[pos:pos] = rng.randbytes(rng.randint(1, 16))
    return bytes(buf)


# ---------------------------------------------------------------------------
# Strict Boundary Parsers for Synthetic Corpora (ELF64 / WAPP / HTTP2 / JSON)
# ---------------------------------------------------------------------------

def build_valid_elf64(is_dyn: bool = False) -> bytes:
    """Builds a minimal spec-valid x86_64 ELF64 binary with one PT_LOAD segment."""
    buf = bytearray(256)
    buf[0:4] = b"\x7fELF"
    buf[4] = 2  # ELFCLASS64
    buf[5] = 1  # ELFDATA2LSB
    buf[6] = 1  # EV_CURRENT
    struct.pack_into("<HHIQQQIHHHHHH", buf, 16,
                     3 if is_dyn else 2,  # e_type: ET_DYN / ET_EXEC
                     62,                  # e_machine: EM_X86_64
                     1,                   # e_version
                     0x400080 if not is_dyn else 0x80,  # e_entry
                     64,                  # e_phoff
                     0,                   # e_shoff
                     0,                   # e_flags
                     64,                  # e_ehsize
                     56,                  # e_phentsize
                     1,                   # e_phnum
                     0, 0, 0)
    # Program header #0: PT_LOAD
    struct.pack_into("<IIQQQQQQ", buf, 64,
                     1,                   # PT_LOAD
                     5,                   # PF_R | PF_X
                     0,                   # p_offset
                     0 if is_dyn else 0x400000,  # p_vaddr
                     0 if is_dyn else 0x400000,  # p_paddr
                     256,                 # p_filesz
                     4096,                # p_memsz
                     4096)                # p_align
    buf[128:132] = b"\x48\x31\xc0\xc3"
    return bytes(buf)


def parse_elf64_boundary(data: bytes) -> Dict[str, Any]:
    """Strict ELF64 boundary validator mirroring `kernel/src/user/elf.rs`."""
    if len(data) < 64:
        raise ValueError("ELF header truncated")
    if data[0:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise ValueError("Unsupported ELF format (expected ELF64 LSB)")

    e_type, e_machine = struct.unpack_from("<HH", data, 16)
    if e_type not in (2, 3) or e_machine != 62:
        raise ValueError("Unsupported ELF type/arch (expected x86_64 ET_EXEC or ET_DYN)")

    e_phoff = struct.unpack_from("<Q", data, 32)[0]
    e_phentsize, e_phnum = struct.unpack_from("<HH", data, 54)
    if e_phentsize < 56 or e_phnum == 0 or e_phnum > 1024:
        raise ValueError("Invalid ELF program header table")
    ph_end = e_phoff + e_phnum * e_phentsize
    if ph_end > len(data):
        raise ValueError("ELF program headers extend past EOF")

    load_bias = 0x5555_0000 if e_type == 3 else 0
    loaded = 0
    for idx in range(e_phnum):
        ph_off = e_phoff + idx * e_phentsize
        p_type, _p_flags, p_offset, raw_vaddr, _p_paddr, p_filesz, p_memsz, _p_align = (
            struct.unpack_from("<IIQQQQQQ", data, ph_off)
        )
        if p_type != 1:  # PT_LOAD
            continue
        p_vaddr = load_bias + raw_vaddr
        if p_memsz < p_filesz or p_vaddr >= USER_ADDR_CEIL:
            raise ValueError("Invalid ELF PT_LOAD bounds")
        if p_vaddr + p_memsz >= USER_ADDR_CEIL:
            raise ValueError("ELF PT_LOAD exceeds user address ceiling")
        if p_offset + p_filesz > len(data):
            raise ValueError("ELF PT_LOAD file data truncated")
        if p_memsz > 0:
            loaded += 1

    if loaded == 0:
        raise ValueError("ELF contains no PT_LOAD segments")
    return {"is_dyn": e_type == 3, "pt_load_segments": loaded}


def build_valid_wapp(seed32: bytes, app_id: str = "fuzzapp") -> Tuple[bytes, bytes]:
    """Builds a real Ed25519-signed `.wapp` package mirroring `kernel/src/pkg/wapp.rs`."""
    manifest = f"id={app_id}\nname=Fuzz App\nversion=1.0.0\nruntime=elf\npermissions=files\n".encode("utf-8")
    payload = build_valid_elf64(is_dyn=False)
    digest = hashlib.sha256(
        b"WMOS-WAPP1:" + struct.pack("<II", len(manifest), len(payload)) + manifest + payload
    ).digest()
    pub = wmos_secureboot_sign.ed25519_public_key(seed32)
    sig = wmos_secureboot_sign.ed25519_sign(seed32, digest)
    raw = WAPP_MAGIC + struct.pack("<II", len(manifest), len(payload)) + sig + manifest + payload
    return raw, pub


def parse_wapp_boundary(raw: bytes, pubkey: bytes) -> Dict[str, Any]:
    """Strict `.wapp` parser and Ed25519 verifier mirroring `kernel/src/pkg/wapp.rs`."""
    if len(raw) < WAPP_HDR_LEN or raw[0:8] != WAPP_MAGIC:
        raise ValueError("Invalid .wapp magic header")
    m_len, p_len = struct.unpack_from("<II", raw, 8)
    if WAPP_HDR_LEN + m_len + p_len != len(raw):
        raise ValueError("Corrupted .wapp bundle lengths")
    sig = raw[16:80]
    manifest_bytes = raw[80 : 80 + m_len]
    payload_bytes = raw[80 + m_len :]

    digest = hashlib.sha256(
        b"WMOS-WAPP1:" + struct.pack("<II", m_len, p_len) + manifest_bytes + payload_bytes
    ).digest()
    if not wmos_secureboot_sign.ed25519_verify(pubkey, digest, sig):
        raise ValueError("Ed25519 signature verification failed")

    try:
        manifest_text = manifest_bytes.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError("Non-UTF8 .wapp manifest") from exc

    fields: Dict[str, str] = {}
    for line in manifest_text.splitlines():
        t = line.strip()
        if not t or t.startswith("#"):
            continue
        if "=" in t:
            k, v = t.split("=", 1)
            fields[k.strip()] = v.strip()
    if not fields.get("id"):
        raise ValueError("Missing .wapp manifest id")
    return {"id": fields["id"], "payload_bytes": len(payload_bytes)}


def encode_h2_frame(frame_type: int, flags: int, stream_id: int, payload: bytes) -> bytes:
    plen = len(payload)
    hdr = bytes([(plen >> 16) & 0xFF, (plen >> 8) & 0xFF, plen & 0xFF, frame_type & 0xFF, flags & 0xFF])
    return hdr + struct.pack(">I", stream_id & 0x7FFF_FFFF) + payload


def parse_h2_frame_boundary(buf: bytes) -> Dict[str, Any]:
    """Strict HTTP/2 frame decoder mirroring `kernel/src/net/http2.rs::decode_frame`."""
    if len(buf) < 9:
        raise ValueError("Truncated HTTP/2 frame header")
    plen = (buf[0] << 16) | (buf[1] << 8) | buf[2]
    if plen > 16_777_215 or 9 + plen > len(buf):
        raise ValueError("Truncated HTTP/2 frame payload")
    frame_type = buf[3]
    flags = buf[4]
    stream_id = struct.unpack_from(">I", buf, 5)[0] & 0x7FFF_FFFF
    return {
        "frame_type": frame_type,
        "flags": flags,
        "stream_id": stream_id,
        "payload_len": plen,
    }


def _hpack_decode_int(buf: bytes, off: int, prefix_bits: int) -> Tuple[int, int]:
    if off >= len(buf) or prefix_bits <= 0 or prefix_bits > 8:
        raise ValueError("Invalid HPACK integer prefix")
    mask = (1 << prefix_bits) - 1
    val = buf[off] & mask
    off += 1
    if val < mask:
        return val, off
    shift = 0
    while True:
        if off >= len(buf) or shift > 28:
            raise ValueError("Truncated or overflowing HPACK integer")
        b = buf[off]
        off += 1
        val += (b & 0x7F) << shift
        if (b & 0x80) == 0:
            return val, off
        shift += 7


def _hpack_decode_str(buf: bytes, off: int) -> Tuple[str, int]:
    if off >= len(buf):
        raise ValueError("Truncated HPACK string")
    if (buf[off] & 0x80) != 0:
        raise ValueError("Unsupported Huffman HPACK string")
    slen, off = _hpack_decode_int(buf, off, 7)
    if off + slen > len(buf):
        raise ValueError("Truncated HPACK string bytes")
    try:
        text = buf[off : off + slen].decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError("Invalid UTF-8 in HPACK string") from exc
    return text, off + slen


def decode_hpack_boundary(block: bytes) -> List[Tuple[str, str]]:
    """Strict RFC 7541 HPACK header decoder mirroring `kernel/src/net/http2.rs::hpack_decode_headers`."""
    out: List[Tuple[str, str]] = []
    off = 0
    while off < len(block):
        first = block[off]
        if (first & 0x80) != 0:
            idx, off = _hpack_decode_int(block, off, 7)
            if idx == 0 or idx > HPACK_STATIC_COUNT:
                raise ValueError("Out-of-range HPACK static index")
            out.append((f"static-{idx}", "val"))
        elif (first & 0x40) != 0:
            idx, off = _hpack_decode_int(block, off, 6)
            if idx == 0:
                name, off = _hpack_decode_str(block, off)
            elif idx <= HPACK_STATIC_COUNT:
                name = f"static-{idx}"
            else:
                raise ValueError("Out-of-range HPACK indexed name")
            val, off = _hpack_decode_str(block, off)
            out.append((name, val))
        elif (first & 0x20) != 0:
            _new_size, off = _hpack_decode_int(block, off, 5)
        else:
            idx, off = _hpack_decode_int(block, off, 4)
            if idx == 0:
                name, off = _hpack_decode_str(block, off)
            elif idx <= HPACK_STATIC_COUNT:
                name = f"static-{idx}"
            else:
                raise ValueError("Out-of-range HPACK indexed name")
            val, off = _hpack_decode_str(block, off)
            out.append((name, val))
    return out


def _check_json_depth(text: str, max_depth: int) -> None:
    depth = 0
    in_str = False
    esc = False
    for ch in text:
        if in_str:
            if esc:
                esc = False
            elif ch == "\\":
                esc = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
        elif ch in "{[":
            depth += 1
            if depth > max_depth:
                raise ValueError("JSON nesting depth exceeds limit")
        elif ch in "}]":
            depth = max(0, depth - 1)


def parse_json_boundary(raw: bytes) -> Dict[str, Any]:
    """Strict JSON boundary parser rejecting invalid UTF-8, deep nesting, NaN/Inf, and non-objects."""
    if b"\x00" in raw:
        raise ValueError("NUL byte rejected in JSON payload")
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError("Invalid UTF-8 in JSON payload") from exc
    _check_json_depth(text, MAX_JSON_DEPTH)

    def _reject_const(tok: str) -> Any:
        raise ValueError(f"Non-standard JSON constant rejected: {tok}")

    obj = json.loads(text, parse_constant=_reject_const)
    if not isinstance(obj, dict):
        raise ValueError("Expected JSON object at root")
    return obj


# ---------------------------------------------------------------------------
# In-Process urlopen Interceptor for `wmos_agent_sdk` Fuzzing
# ---------------------------------------------------------------------------

class _FakeHttpResponse:
    def __init__(self, body: bytes) -> None:
        self._body = body

    def read(self) -> bytes:
        return self._body

    def __enter__(self) -> "_FakeHttpResponse":
        return self

    def __exit__(self, *_exc: object) -> None:
        return None


@contextlib.contextmanager
def _patched_urlopen(
    handler: Callable[[urllib.request.Request, float], Any],
) -> Iterator[None]:
    orig = urllib.request.urlopen
    urllib.request.urlopen = handler  # type: ignore[assignment]
    try:
        yield
    finally:
        urllib.request.urlopen = orig  # type: ignore[assignment]


# ---------------------------------------------------------------------------
# Fuzz Target Drivers
# ---------------------------------------------------------------------------

def fuzz_secureboot_pe(rng: random.Random, rounds: int) -> TargetStats:
    stats = TargetStats("pe_authenticode")
    pe_seed = wmos_secureboot_sign.build_synthetic_pe32plus(
        checksum=0x11223344,
        cert_blob=struct.pack("<IHH", 24, 0x0200, 0x0002) + b"\xCC" * 16,
    )
    # Build a PE32 (0x010B) variant too
    pe32_seed = bytearray(pe_seed)
    struct.pack_into("<H", pe32_seed, 0x80 + 24, 0x010B)
    struct.pack_into("<I", pe32_seed, 0x80 + 24 + 92, 16)
    pe32_bytes = bytes(pe32_seed)

    # 1. PE/COFF Authenticode parser fuzzing
    for r in range(rounds):
        mode = r % 6
        if mode == 0:
            candidate = mutate_bytes(rng, pe_seed, protect_prefix=0)
        elif mode == 1:
            # Preserve MZ & PE\0\0, mutate OptionalHeader / SectionTable
            candidate = mutate_bytes(rng, pe_seed, protect_prefix=0x84)
        elif mode == 2:
            # Mutate PE32 variant
            candidate = mutate_bytes(rng, pe32_bytes, protect_prefix=0x80)
        elif mode == 3:
            # Crafted overflow / invalid e_lfanew / section counts
            bad = bytearray(pe_seed)
            sub = (r // 6) % 5
            if sub == 0:
                struct.pack_into("<I", bad, 0x3C, 0xFFFF_FFFC)
            elif sub == 1:
                struct.pack_into("<H", bad, 0x80 + 6, 0xFFFF)  # num_sections
            elif sub == 2:
                struct.pack_into("<H", bad, 0x80 + 20, 40)  # size_opt_hdr < 96
            elif sub == 3:
                struct.pack_into("<I", bad, 0x80 + 24 + 60, 0xFFFF_FFFF)  # SizeOfHeaders
            else:
                struct.pack_into("<II", bad, 0x80 + 24 + 112 + 32, 0xFFFF_0000, 0x20000)
            candidate = bytes(bad)
        elif mode == 4:
            # Truncated prefix
            candidate = pe_seed[: rng.randrange(0, len(pe_seed))]
        else:
            # Pure random bytes
            candidate = rng.randbytes(rng.randint(0, 512))

        stats.cases += 1
        try:
            res = wmos_secureboot_sign.compute_pe_authenticode_sha256(candidate)
            digest = str(res.get("authenticode_sha256", ""))
            if len(digest) != 64:
                stats.record_crash(f"round {r}: malformed digest length {len(digest)}")
            else:
                stats.accepted += 1
        except ValueError:
            stats.rejected += 1
        except Exception as exc:
            stats.record_crash(f"round {r}: unexpected {type(exc).__name__}: {exc}")

    # 2. Ed25519 verify & PEM boundary fuzzing
    seed_key = rng.randbytes(32)
    valid_pub = wmos_secureboot_sign.ed25519_public_key(seed_key)
    for r in range(max(16, rounds // 2)):
        stats.cases += 1
        try:
            bad_pub = rng.randbytes(rng.choice((0, 16, 31, 32, 33, 64)))
            bad_sig = rng.randbytes(rng.choice((0, 32, 63, 64, 65)))
            msg = rng.randbytes(rng.randint(0, 64))
            ok = wmos_secureboot_sign.ed25519_verify(bad_pub, msg, bad_sig)
            if ok:
                stats.record_crash(f"ed25519 round {r}: forged random signature accepted")
            else:
                stats.rejected += 1

            # Invalid seed lengths must raise ValueError
            bad_seed = rng.randbytes(rng.choice((0, 1, 16, 31, 33)))
            try:
                wmos_secureboot_sign.ed25519_public_key(bad_seed)
                stats.record_crash(f"ed25519 round {r}: invalid seed length accepted")
            except ValueError:
                pass

            # Malformed PEM decode boundary (None or ValueError/binascii.Error only)
            pem_raw = (
                f"{wmos_secureboot_sign._WMOS_ED_PUB_HDR}\n"
                f"{rng.randbytes(rng.randint(1, 40)).hex()}!!!\n"
                f"{wmos_secureboot_sign._WMOS_ED_PUB_FTR}\n"
            )
            try:
                _ = wmos_secureboot_sign._decode_wmos_pem(
                    pem_raw,
                    wmos_secureboot_sign._WMOS_ED_PUB_HDR,
                    wmos_secureboot_sign._WMOS_ED_PUB_FTR,
                )
            except ValueError:
                pass
        except Exception as exc:
            stats.record_crash(f"ed25519/pem round {r}: unexpected {type(exc).__name__}: {exc}")

    # 3. Detached .sbsig.json tamper boundary via cmd_verify
    with tempfile.TemporaryDirectory() as td:
        root = pathlib.Path(td)
        efi_p = root / "BOOTX64.EFI"
        out_p = root / "BOOTX64.signed.EFI"
        efi_p.write_bytes(pe_seed)
        keys = wmos_secureboot_sign.cmd_keygen(root / "mok", force_ed25519_only=True)
        wmos_secureboot_sign.cmd_sign(
            efi_p, pathlib.Path(str(keys["key"])), pathlib.Path(str(keys["cert"])), out_p
        )
        cert_p = pathlib.Path(str(keys["cert"]))
        mpath = pathlib.Path(str(out_p) + ".sbsig.json")
        orig_manifest = mpath.read_text(encoding="utf-8")

        tamper_payloads = [
            "{truncated",
            json.dumps({"schema": "wrong-v0"}),
            json.dumps({"schema": "wmos-sbsig-v1", "authenticode_sha256": "00" * 32}),
            orig_manifest.replace("ed25519", "unknown-alg"),
            orig_manifest.replace('"signature_hex": "', '"signature_hex": "zzzz'),
        ]
        for idx, body in enumerate(tamper_payloads):
            stats.cases += 1
            mpath.write_text(body, encoding="utf-8")
            try:
                ok, _detail = wmos_secureboot_sign.cmd_verify(out_p, cert_p)
                if ok:
                    stats.record_crash(f"cmd_verify tamper #{idx}: accepted corrupted manifest")
                else:
                    stats.rejected += 1
            except Exception as exc:
                stats.record_crash(f"cmd_verify tamper #{idx}: unexpected {type(exc).__name__}: {exc}")

    _ = valid_pub
    return stats


def fuzz_agent_sdk_hmac(rng: random.Random, rounds: int) -> TargetStats:
    stats = TargetStats("agent_sdk_hmac")
    alphabet = "abcdefghijklmnopqrstuvwxyz0123456789-_./:@"

    for r in range(rounds):
        stats.cases += 1
        token_len = rng.choice((0, 1, 8, 32, 64))
        token = "".join(rng.choice(alphabet) for _ in range(token_len))
        if r % 7 == 0 and token_len > 0:
            token = "密钥-" + token  # UTF-8 multibyte secret boundary

        method = "POST" if (r % 3) != 0 else "GET"
        path = "/api/agent" if method == "POST" else "/api/status"
        caps = rng.choice((
            wmos_agent_sdk.DEFAULT_CAPS,
            "CAP_FS_READ",
            "CAP_FS_READ,CAP_SNAP",
            "",
        ))
        payload: Optional[Dict[str, Any]] = (
            {"op": "fs_write", "name": f"f_{r}.txt", "content": f"v={rng.randrange(100000)}"}
            if method == "POST"
            else None
        )
        mode = r % 5
        captured: Dict[str, Any] = {}

        def _fake_urlopen(req: urllib.request.Request, timeout: float = 5.0) -> Any:
            _ = timeout
            raw_body = req.data if req.data is not None else b""
            captured["method"] = req.get_method()
            captured["full_url"] = req.full_url
            captured["auth"] = req.get_header("X-wmos-auth")
            captured["caps"] = req.get_header("X-sandbox-caps")
            captured["body"] = raw_body.decode("utf-8")

            if mode == 0:
                return _FakeHttpResponse(json.dumps({"ok": True, "round": r}).encode("utf-8"))
            if mode == 1:
                # Malformed truncated JSON body -> must raise WmosSandboxError (RuntimeError)
                return _FakeHttpResponse(b'{"ok":true,"broken":')
            if mode == 2:
                # HTTP 401 with JSON error payload -> must return parsed dict
                err_fp = io.BytesIO(json.dumps({"ok": False, "error": "unauthorized"}).encode("utf-8"))
                raise urllib.error.HTTPError(req.full_url, 401, "Unauthorized", {}, err_fp)  # type: ignore[arg-type]
            if mode == 3:
                # HTTP 500 with non-JSON binary garbage -> must raise WmosSandboxError (RuntimeError)
                err_fp = io.BytesIO(b"\xff\xfe<html>bad-gateway")
                raise urllib.error.HTTPError(req.full_url, 500, "Server Error", {}, err_fp)  # type: ignore[arg-type]
            # Mode 4: invalid UTF-8 bytes in 200 body -> must raise WmosSandboxError (RuntimeError)
            return _FakeHttpResponse(b"\x80\x81\xfe\xffnot-json")

        client = wmos_agent_sdk.WmosSandboxClient(
            base_url="http://127.0.0.1:18080",
            caps=caps,
            timeout=1.0,
            auth_token=token if token else None,
        )

        try:
            with _patched_urlopen(_fake_urlopen):
                resp = client._request_json(method, path, payload=payload)

            # Verify HMAC-SHA256 signature on every captured request
            if token:
                auth_hdr = captured.get("auth") or ""
                canonical = f"{method} {path}\n{captured['body']}".encode("utf-8")
                expected = "hmac-sha256=" + hmac.new(
                    token.encode("utf-8"), canonical, hashlib.sha256
                ).hexdigest()
                if not hmac.compare_digest(auth_hdr, expected):
                    stats.record_crash(f"round {r}: HMAC mismatch ({auth_hdr} != {expected})")
                    continue
                # Verify tampered digest is rejected
                tampered = expected[:-1] + ("0" if expected[-1] != "0" else "1")
                if hmac.compare_digest(auth_hdr, tampered):
                    stats.record_crash(f"round {r}: tampered HMAC matched")
                    continue
            else:
                if captured.get("auth") is not None:
                    stats.record_crash(f"round {r}: unexpected X-WMOS-Auth without auth_token")
                    continue

            if mode in (1, 3, 4):
                stats.record_crash(f"round {r}: malformed response mode={mode} unexpectedly succeeded: {resp}")
            else:
                stats.accepted += 1
        except wmos_agent_sdk.WmosSandboxError:
            if mode in (1, 3, 4):
                # Still check HMAC header was properly formed before response failure
                if token:
                    auth_hdr = captured.get("auth") or ""
                    canonical = f"{method} {path}\n{captured['body']}".encode("utf-8")
                    expected = "hmac-sha256=" + hmac.new(
                        token.encode("utf-8"), canonical, hashlib.sha256
                    ).hexdigest()
                    if not hmac.compare_digest(auth_hdr, expected):
                        stats.record_crash(f"round {r}: HMAC mismatch on error path")
                        continue
                stats.rejected += 1
            else:
                stats.record_crash(f"round {r}: unexpected WmosSandboxError on valid mode={mode}")
        except Exception as exc:
            stats.record_crash(f"round {r}: unhandled {type(exc).__name__}: {exc}")

    return stats


def fuzz_elf64_corpus(rng: random.Random, rounds: int) -> TargetStats:
    stats = TargetStats("elf64_corpus")
    seed_exec = build_valid_elf64(is_dyn=False)
    seed_dyn = build_valid_elf64(is_dyn=True)

    for r in range(rounds):
        stats.cases += 1
        base = seed_dyn if (r & 1) else seed_exec
        mode = r % 4
        if mode == 0:
            candidate = mutate_bytes(rng, base, protect_prefix=0)
        elif mode == 1:
            candidate = mutate_bytes(rng, base, protect_prefix=16)
        elif mode == 2:
            candidate = base[: rng.randrange(0, len(base))]
        else:
            candidate = rng.randbytes(rng.randint(0, 256))

        try:
            _ = parse_elf64_boundary(candidate)
            stats.accepted += 1
        except ValueError:
            stats.rejected += 1
        except Exception as exc:
            stats.record_crash(f"round {r}: unexpected {type(exc).__name__}: {exc}")
    return stats


def fuzz_wapp_corpus(rng: random.Random, rounds: int) -> TargetStats:
    stats = TargetStats("wapp_corpus")
    seed32 = rng.randbytes(32)
    valid_wapp, pubkey = build_valid_wapp(seed32, app_id="demo")

    for r in range(rounds):
        stats.cases += 1
        mode = r % 4
        if mode == 0:
            # Flip 1 bit anywhere in signed .wapp -> MUST fail Ed25519 or header check
            mut = bytearray(valid_wapp)
            idx = rng.randrange(len(mut))
            mut[idx] ^= 1 << rng.randrange(8)
            candidate = bytes(mut)
            must_reject = True
        elif mode == 1:
            candidate = mutate_bytes(rng, valid_wapp, protect_prefix=8)
            must_reject = candidate != valid_wapp
        elif mode == 2:
            candidate = valid_wapp[: rng.randrange(0, len(valid_wapp))]
            must_reject = True
        else:
            candidate = rng.randbytes(rng.randint(0, 256))
            must_reject = True

        try:
            _ = parse_wapp_boundary(candidate, pubkey)
            if must_reject:
                stats.record_crash(f"round {r}: tampered .wapp passed Ed25519 verification")
            else:
                stats.accepted += 1
        except ValueError:
            stats.rejected += 1
        except Exception as exc:
            stats.record_crash(f"round {r}: unexpected {type(exc).__name__}: {exc}")
    return stats


def fuzz_http2_hpack_corpus(rng: random.Random, rounds: int) -> TargetStats:
    stats = TargetStats("http2_hpack_corpus")
    seed_frame = encode_h2_frame(0x04, 0x00, 0, struct.pack(">HIHI", 1, 4096, 3, 100))
    # Valid HPACK: indexed :method GET (0x82), indexed :path / (0x84), literal new header x-a: ok
    seed_hpack = bytes([0x82, 0x84, 0x00, 0x03]) + b"x-a" + bytes([0x02]) + b"ok"

    for r in range(rounds):
        # HTTP/2 frame case
        stats.cases += 1
        f_cand = (
            mutate_bytes(rng, seed_frame, protect_prefix=0)
            if (r % 2) == 0
            else rng.randbytes(rng.randint(0, 64))
        )
        try:
            _ = parse_h2_frame_boundary(f_cand)
            stats.accepted += 1
        except ValueError:
            stats.rejected += 1
        except Exception as exc:
            stats.record_crash(f"h2 round {r}: unexpected {type(exc).__name__}: {exc}")

        # HPACK header block case
        stats.cases += 1
        if (r % 3) == 0:
            h_cand = mutate_bytes(rng, seed_hpack, protect_prefix=0)
        elif (r % 3) == 1:
            h_cand = bytes([0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F])
        else:
            h_cand = rng.randbytes(rng.randint(0, 64))
        try:
            _ = decode_hpack_boundary(h_cand)
            stats.accepted += 1
        except ValueError:
            stats.rejected += 1
        except Exception as exc:
            stats.record_crash(f"hpack round {r}: unexpected {type(exc).__name__}: {exc}")

    return stats


def fuzz_json_corpus(rng: random.Random, rounds: int) -> TargetStats:
    stats = TargetStats("json_corpus")
    seed_json = json.dumps({"op": "exec", "program": "/disk/bin/hello.elf", "max_syscalls": 64}).encode("utf-8")

    for r in range(rounds):
        stats.cases += 1
        mode = r % 5
        if mode == 0:
            candidate = mutate_bytes(rng, seed_json, protect_prefix=0)
        elif mode == 1:
            # Deep nesting bomb -> must raise ValueError cleanly (never RecursionError)
            depth = 70 + rng.randrange(300)
            candidate = (b"[" * depth) + (b"]" * depth)
        elif mode == 2:
            # Non-standard constants / NUL / non-object roots
            candidate = rng.choice((
                b'{"x": NaN}',
                b'{"x": Infinity}',
                b'{"x": -Infinity}',
                b'{"x": "a\x00b"}',
                b"[1,2,3]",
                b'"bare-string"',
            ))
        elif mode == 3:
            candidate = seed_json[: rng.randrange(0, len(seed_json))]
        else:
            candidate = rng.randbytes(rng.randint(0, 128))

        try:
            _ = parse_json_boundary(candidate)
            stats.accepted += 1
        except ValueError:
            stats.rejected += 1
        except Exception as exc:
            stats.record_crash(f"json round {r}: unexpected {type(exc).__name__}: {exc}")

    return stats


# ---------------------------------------------------------------------------
# Deterministic Self-Test Invariants
# ---------------------------------------------------------------------------

def run_self_tests() -> Tuple[bool, List[str]]:
    errors: List[str] = []

    def check(cond: bool, msg: str) -> None:
        if not cond:
            errors.append(msg)

    # 1. PE32+ valid digest & malformed rejection
    pe_valid = wmos_secureboot_sign.build_synthetic_pe32plus()
    info = wmos_secureboot_sign.compute_pe_authenticode_sha256(pe_valid)
    check(info["pe_format"] == "PE32+" and len(str(info["authenticode_sha256"])) == 64,
          "PE32+ valid authenticode digest check failed")
    for bad in (b"", b"NOTPE", b"MZ" + b"\x00" * 62):
        try:
            wmos_secureboot_sign.compute_pe_authenticode_sha256(bad)
            errors.append(f"Malformed PE accepted: {bad!r}")
        except ValueError:
            pass

    # 2. Agent SDK HMAC-SHA256 round-trip & with_caps / rollback_guard
    seen_ops: List[str] = []

    def _mock_guard(req: urllib.request.Request, timeout: float = 5.0) -> Any:
        _ = timeout
        body = (req.data or b"{}").decode("utf-8")
        obj = json.loads(body)
        seen_ops.append(str(obj.get("op", "")))
        auth_hdr = req.get_header("X-wmos-auth") or ""
        canonical = f"POST /api/agent\n{body}".encode("utf-8")
        exp = "hmac-sha256=" + hmac.new(b"test-secret", canonical, hashlib.sha256).hexdigest()
        check(hmac.compare_digest(auth_hdr, exp), "Agent SDK self-test HMAC mismatch")
        return _FakeHttpResponse(json.dumps({"ok": True, "op": obj.get("op")}).encode("utf-8"))

    cli = wmos_agent_sdk.WmosSandboxClient("http://127.0.0.1:18080", auth_token="test-secret")
    ro = cli.with_caps("CAP_FS_READ")
    check(ro.auth_token == "test-secret" and ro.caps == "CAP_FS_READ", "with_caps clone mismatch")
    with _patched_urlopen(_mock_guard):
        caught = False
        try:
            with cli.rollback_guard("st_snap"):
                cli.fs_write("tmp.txt", "abc")
                raise RuntimeError("boom")
        except RuntimeError:
            caught = True
        check(caught and seen_ops == ["snap_create", "fs_write", "snap_restore"],
              f"rollback_guard sequence mismatch: {seen_ops}")

    # 3. Valid ELF64, signed .wapp, HTTP/2, HPACK, JSON positive & negative checks
    elf_ok = parse_elf64_boundary(build_valid_elf64(is_dyn=True))
    check(elf_ok["is_dyn"] is True and elf_ok["pt_load_segments"] == 1, "Valid ELF64 parse failed")

    wapp_raw, wapp_pub = build_valid_wapp(bytes(range(32)), app_id="selftest")
    wapp_ok = parse_wapp_boundary(wapp_raw, wapp_pub)
    check(wapp_ok["id"] == "selftest", "Valid .wapp verify failed")

    h2_ok = parse_h2_frame_boundary(encode_h2_frame(0x06, 0x00, 0, b"12345678"))
    check(h2_ok["frame_type"] == 0x06 and h2_ok["payload_len"] == 8, "Valid HTTP/2 parse failed")

    hpack_ok = decode_hpack_boundary(bytes([0x82, 0x00, 0x01]) + b"k" + bytes([0x01]) + b"v")
    check(len(hpack_ok) == 2 and hpack_ok[1] == ("k", "v"), "Valid HPACK decode failed")

    json_ok = parse_json_boundary(b'{"op":"status"}')
    check(json_ok.get("op") == "status", "Valid JSON boundary parse failed")
    try:
        parse_json_boundary((b"[" * 128) + (b"]" * 128))
        errors.append("Deeply nested JSON bomb accepted")
    except ValueError:
        pass

    return (len(errors) == 0), errors


def main(argv: Optional[List[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="WMOS Host Automated Fuzzing & Boundary Regression Suite"
    )
    parser.add_argument(
        "--rounds",
        type=int,
        default=100,
        help="Mutation rounds per target parser (default: 100)",
    )
    parser.add_argument(
        "--seed",
        type=lambda s: int(s, 0),
        default=DEFAULT_SEED,
        help="Deterministic PRNG seed (decimal or 0x hex)",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run deterministic positive/negative self-test assertions alongside fuzzing",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Emit structured JSON summary",
    )
    args = parser.parse_args(argv)

    rounds = max(1, args.rounds)
    rng = random.Random(args.seed)
    t0 = time.monotonic()

    self_test_ok = True
    self_test_errors: List[str] = []
    if args.self_test:
        self_test_ok, self_test_errors = run_self_tests()

    suites = [
        fuzz_secureboot_pe(rng, rounds),
        fuzz_agent_sdk_hmac(rng, rounds),
        fuzz_elf64_corpus(rng, rounds),
        fuzz_wapp_corpus(rng, rounds),
        fuzz_http2_hpack_corpus(rng, rounds),
        fuzz_json_corpus(rng, rounds),
    ]

    elapsed_ms = int((time.monotonic() - t0) * 1000)
    total_cases = sum(s.cases for s in suites)
    total_accepted = sum(s.accepted for s in suites)
    total_rejected = sum(s.rejected for s in suites)
    total_crashes = sum(s.crashes for s in suites)
    passed = self_test_ok and total_crashes == 0

    summary = {
        "passed": passed,
        "seed": f"0x{args.seed:016x}",
        "rounds": rounds,
        "self_test_ran": bool(args.self_test),
        "self_test_ok": self_test_ok,
        "self_test_errors": self_test_errors,
        "total_cases": total_cases,
        "accepted": total_accepted,
        "rejected": total_rejected,
        "crashes": total_crashes,
        "elapsed_ms": elapsed_ms,
        "targets": [dataclasses.asdict(s) for s in suites],
    }

    if args.json:
        print(json.dumps(summary, indent=2))
    else:
        for s in suites:
            status = "PASS" if s.crashes == 0 else "FAIL"
            print(
                f"[wmos_fuzz_suite] {status} target={s.name} cases={s.cases} "
                f"accepted={s.accepted} rejected={s.rejected} crashes={s.crashes}"
            )
            for sample in s.crash_samples:
                print(f"  CRASH: {sample}", file=sys.stderr)
        for err in self_test_errors:
            print(f"  SELF-TEST FAIL: {err}", file=sys.stderr)
        verdict = "PASS" if passed else "FAIL"
        print(
            f"[wmos_fuzz_suite] {verdict} seed=0x{args.seed:016x} rounds={rounds} "
            f"total_cases={total_cases} accepted={total_accepted} rejected={total_rejected} "
            f"crashes={total_crashes} self_test={self_test_ok} elapsed_ms={elapsed_ms}"
        )

    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
