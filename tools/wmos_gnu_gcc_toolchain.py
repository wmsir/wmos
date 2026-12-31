#!/usr/bin/env python3
"""
WMOS v91.0.0 Official GNU GCC / G++ Cross-Compilation & Toolchain CLI
(`tools/wmos_gnu_gcc_toolchain.py`).

Pure Python 3 standard-library toolchain manager supporting `x86_64-wmos-musl`
and `aarch64-wmos-musl` targets for both C (GNU11) and C++ (C++17 / C++20),
including POSIX multithreading (`--pthread`):
  - `specs`:        Generate a GNU GCC/G++ `.specs` file enforcing baseline ISA,
                    static non-PIE Ring-3 layout, WMOS sysroot paths, and
                    `crt1.o`/`crti.o`/`libwmos.a`/`libc.a`/`libgcc.a`/`crtn.o`
                    link order.
  - `detect`:       Probe host and local repository paths for GNU GCC (`gcc`),
                    GNU G++ (`g++`), and GNU Binutils toolchains.
  - `compile`:      Compile and link C or C++ sources (`--lang auto|c|cpp`,
                    defaulting to `c++20` for C++ and `gnu11` for C, with
                    optional `--pthread`) using detected GNU GCC/G++ + WMOS
                    flags/specs, validate the output ELF64, and optionally run
                    `objdump` baseline x86-64-v1 ISA hygiene verification.
  - `verify-elf`:   Pure-Python ELF64 header, architecture, `PT_LOAD` W^X,
                    `PT_INTERP`, and optional `objdump` x86-64-v1 validator.
  - `emit-wrapper`: Emit standalone `x86_64-wmos-gcc` + `x86_64-wmos-g++` (and
                    `aarch64-wmos-gcc` + `aarch64-wmos-g++`) POSIX shell
                    wrappers (pure LF) alongside `wmos.specs`.
  - `--self-test`:  Run automated end-to-end verification in a temp directory.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import platform
import re
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
from typing import Dict, List, Optional, Sequence, Tuple


TOOLCHAIN_VERSION = "91.0.0"

CPP_SOURCE_EXTENSIONS = frozenset({".cpp", ".cc", ".cxx", ".c++"})

EM_X86_64 = 62
EM_AARCH64 = 183

ET_EXEC = 2
ET_DYN = 3

PT_LOAD = 1
PT_DYNAMIC = 2
PT_INTERP = 3
PT_GNU_STACK = 0x6474E551

PF_X = 0x1
PF_W = 0x2
PF_R = 0x4

ARCH_META: Dict[str, Dict[str, object]] = {
    "x86_64": {
        "triple": "x86_64-wmos-musl",
        "em_machine": EM_X86_64,
        "em_name": "EM_X86_64",
        "musl_interp": "/lib/ld-musl-x86_64.so.1",
        "wrapper_name": "x86_64-wmos-gcc",
        "cxx_wrapper_name": "x86_64-wmos-g++",
        "baseline_flags": [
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
        ],
    },
    "aarch64": {
        "triple": "aarch64-wmos-musl",
        "em_machine": EM_AARCH64,
        "em_name": "EM_AARCH64",
        "musl_interp": "/lib/ld-musl-aarch64.so.1",
        "wrapper_name": "aarch64-wmos-gcc",
        "cxx_wrapper_name": "aarch64-wmos-g++",
        "baseline_flags": [
            "-march=armv8-a",
            "-mtune=generic",
            "-mbranch-protection=none",
        ],
    },
}

# Exact x86-64-v1 forbidden instruction filter matching `scripts/build-images.sh`.
_ALLOWED_V_PREFIX_INSNS = frozenset({"verr", "verw"})
_FORBIDDEN_X86_64_V1_RE = re.compile(
    r"^(?:v[a-z0-9]+|shrx|shlx|sarx|rorx|mulx|andn|bzhi|bextr|blsi|blsmsk|"
    r"blsr|lzcnt|popcnt|movbe|pblend[a-z]+|round[sp][sd]|crc32|"
    r"pcmp[ei]str[im]|pcmpgtq|pinsr[bdq]|pextr[bdq]|pmov[sz]x[a-z]+|"
    r"pmulld|pmuldq|phadd[a-z]+|phsub[a-z]+|pshufb|palignr|pmaddubsw|"
    r"pabs[bdw]|psign[bdw])$"
)


def _repo_root() -> pathlib.Path:
    return pathlib.Path(__file__).resolve().parent.parent


def _write_lf_text(path: pathlib.Path, content: str, executable: bool = False) -> None:
    normalized = content.replace("\r\n", "\n").replace("\r", "\n")
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(normalized.encode("utf-8"))
    if executable and os.name != "nt":
        cur_mode = path.stat().st_mode
        path.chmod(cur_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


# ---------------------------------------------------------------------------
# GNU GCC `.specs` Generator (`specs`)
# ---------------------------------------------------------------------------

def render_gcc_specs(arch: str, sysroot: str) -> str:
    if arch not in ARCH_META:
        raise ValueError(f"Unsupported architecture '{arch}' (expected x86_64 or aarch64)")

    meta = ARCH_META[arch]
    triple = str(meta["triple"])
    interp = str(meta["musl_interp"])
    baseline_flags = " ".join(meta["baseline_flags"])  # type: ignore[arg-type]

    sr = pathlib.Path(sysroot).as_posix().rstrip("/")
    if not sr:
        sr = "/"
    inc_dir = f"{sr}/include"
    lib_dir = f"{sr}/lib"
    usr_lib_dir = f"{sr}/usr/lib"

    arch_cc1_extra = "-m64 " if arch == "x86_64" else ""

    lines = [
        f"# WMOS v{TOOLCHAIN_VERSION} Official GNU GCC/G++ Specs ({triple})",
        f"# Generated by tools/wmos_gnu_gcc_toolchain.py",
        f"# Sysroot: {sr}",
        f"# Baseline ISA: {baseline_flags}",
        "# Link order: crt1.o crti.o <objects> [libstdc++.a via g++] libwmos.a libc.a libgcc.a crtn.o",
        "",
        "%rename cpp_options old_cpp_options",
        "",
        "*cpp_options:",
        f"-nostdinc -isystem {inc_dir} -isystem include%s %(old_cpp_options)",
        "",
        "*cc1:",
        f"%(cc1_cpu) {arch_cc1_extra}{baseline_flags} -fno-pie -nostdinc -isystem {inc_dir} -isystem include%s",
        "",
        "*cc1plus:",
        f"{arch_cc1_extra}{baseline_flags} -fno-pie -nostdinc -isystem {inc_dir} -isystem include%s",
        "",
        "*link_libgcc:",
        f"-L{lib_dir} -L{usr_lib_dir} -L .%s",
        "",
        "*libgcc:",
        f"%{{!nostdlib:%{{!nodefaultlibs:{lib_dir}/libgcc.a}}}}",
        "",
        "*startfile:",
        f"%{{!nostdlib:%{{!nostartfiles:{lib_dir}/crt1.o {lib_dir}/crti.o}}}}",
        "",
        "*endfile:",
        f"%{{!nostdlib:%{{!nostartfiles:{lib_dir}/crtn.o}}}}",
        "",
        "*lib:",
        f"%{{!nostdlib:%{{!nodefaultlibs:--start-group {lib_dir}/libwmos.a {lib_dir}/libc.a {lib_dir}/libgcc.a --end-group}}}}",
        "",
        "*link:",
        f"%{{!shared:-static -no-pie}} -nostdlib -L{lib_dir} -L{usr_lib_dir} --build-id=none "
        f"%{{shared:-shared -dynamic-linker {interp}}} %{{rdynamic:-export-dynamic}}",
        "",
        "*esp_link:",
        "",
        "*esp_options:",
        "",
        "*esp_cpp_options:",
        "",
    ]
    return "\n".join(lines)


def cmd_specs(arch: str, sysroot: str, out_path: pathlib.Path) -> Dict[str, object]:
    text = render_gcc_specs(arch, sysroot)
    _write_lf_text(out_path, text, executable=False)
    meta = ARCH_META[arch]
    return {
        "status": "ok",
        "arch": arch,
        "triple": meta["triple"],
        "sysroot": pathlib.Path(sysroot).as_posix(),
        "out": str(out_path),
        "bytes": out_path.stat().st_size,
        "baseline_flags": list(meta["baseline_flags"]),  # type: ignore[arg-type]
    }


# ---------------------------------------------------------------------------
# Toolchain Detection (`detect`)
# ---------------------------------------------------------------------------

def _run_probe(cmd: Sequence[str], timeout_sec: float = 5.0) -> Tuple[int, str, str]:
    try:
        proc = subprocess.run(
            list(cmd),
            capture_output=True,
            text=True,
            timeout=timeout_sec,
            check=False,
        )
        return proc.returncode, proc.stdout.strip(), proc.stderr.strip()
    except (OSError, subprocess.SubprocessError) as exc:
        return -1, "", str(exc)


def _classify_target_triple(triple: str, name_hint: str) -> Dict[str, object]:
    t = triple.lower()
    h = name_hint.lower()

    if "aarch64" in t or "arm64" in t or "aarch64" in h:
        arch = "aarch64"
    elif "x86_64" in t or "amd64" in t or "x86_64" in h:
        arch = "x86_64"
    elif "i386" in t or "i686" in t:
        arch = "i386"
    else:
        arch = "unknown"

    if any(tok in t for tok in ("mingw", "cygwin", "windows", "msvc", "w64")):
        fmt = "pe-coff"
    elif any(tok in t for tok in ("darwin", "apple", "macos")):
        fmt = "mach-o"
    elif any(tok in t for tok in ("linux", "wmos", "elf", "none", "musl", "gnu")):
        fmt = "elf64" if arch in ("x86_64", "aarch64") else "elf"
    else:
        fmt = "unknown"

    is_musl = ("musl" in t) or ("musl" in h)
    return {
        "arch": arch,
        "output_format": fmt,
        "elf64_capable": fmt == "elf64",
        "is_musl": is_musl,
    }


def _classify_compiler_lang(label: str, path: str) -> str:
    tokens = (
        label.lower(),
        pathlib.Path(path).stem.lower(),
        pathlib.Path(path).name.lower(),
    )
    for tok in tokens:
        if tok.endswith("g++") or tok.endswith("c++") or "g++" in tok:
            return "cpp"
    return "c"


def _probe_compiler(
    label: str,
    path: str,
    source: str,
    lang: Optional[str] = None,
) -> Dict[str, object]:
    rc_m, machine, _ = _run_probe([path, "-dumpmachine"])
    rc_v, ver_out, ver_err = _run_probe([path, "--version"])
    ver_line = (ver_out or ver_err).splitlines()[0] if (ver_out or ver_err) else ""
    triple = machine.splitlines()[0].strip() if (rc_m == 0 and machine) else ""
    cls = _classify_target_triple(triple, label + " " + path)
    resolved_lang = lang if lang in ("c", "cpp") else _classify_compiler_lang(label, path)
    return {
        "name": label,
        "path": path,
        "source": source,
        "lang": resolved_lang,
        "target_triple": triple or "unknown",
        "version": ver_line or "unknown",
        "usable": rc_v == 0,
        **cls,
    }


def cmd_detect(repo_root: Optional[pathlib.Path] = None) -> Dict[str, object]:
    root = repo_root if repo_root is not None else _repo_root()
    ext = ".exe" if os.name == "nt" else ""

    local_specs = [
        ("local-cross-x86_64-linux-musl-gcc", root / "gnu-gcc-v1" / "cross" / "bin" / f"x86_64-linux-musl-gcc{ext}", "c"),
        ("local-native-gcc", root / "gnu-gcc-v1" / "native" / "bin" / f"gcc{ext}", "c"),
        ("local-musl-gcc", root / "musl-v1" / "out" / "bin" / "musl-gcc", "c"),
        ("local-musl-shared-gcc", root / "musl-v1" / "out-shared" / "bin" / "musl-gcc", "c"),
        ("local-cross-x86_64-linux-musl-g++", root / "gnu-gcc-v1" / "cross" / "bin" / f"x86_64-linux-musl-g++{ext}", "cpp"),
        ("local-native-g++", root / "gnu-gcc-v1" / "native" / "bin" / f"g++{ext}", "cpp"),
    ]
    path_candidates = [
        ("x86_64-wmos-gcc", "c"),
        ("x86_64-linux-musl-gcc", "c"),
        ("musl-gcc", "c"),
        ("x86_64-linux-gnu-gcc", "c"),
        ("x86_64-elf-gcc", "c"),
        ("gcc", "c"),
        ("aarch64-wmos-gcc", "c"),
        ("aarch64-linux-musl-gcc", "c"),
        ("aarch64-linux-gnu-gcc", "c"),
        ("x86_64-wmos-g++", "cpp"),
        ("x86_64-linux-musl-g++", "cpp"),
        ("x86_64-linux-gnu-g++", "cpp"),
        ("x86_64-elf-g++", "cpp"),
        ("g++", "cpp"),
        ("aarch64-wmos-g++", "cpp"),
        ("aarch64-linux-musl-g++", "cpp"),
        ("aarch64-linux-gnu-g++", "cpp"),
    ]

    found: List[Dict[str, object]] = []
    seen_entries = set()

    for label, local_path, lang in local_specs:
        if local_path.is_file():
            resolved = str(local_path.resolve())
            key = (lang, resolved)
            if key not in seen_entries:
                seen_entries.add(key)
                found.append(_probe_compiler(label, resolved, "repo-local", lang=lang))

    for cand, lang in path_candidates:
        resolved_str = shutil.which(cand)
        if resolved_str:
            norm = str(pathlib.Path(resolved_str).resolve())
            key = (lang, norm)
            if key not in seen_entries:
                seen_entries.add(key)
                found.append(_probe_compiler(cand, norm, "PATH", lang=lang))

    binutils_names = [
        "x86_64-linux-musl-objdump",
        "x86_64-linux-gnu-objdump",
        "aarch64-linux-gnu-objdump",
        "objdump",
        "readelf",
        "ld",
        "as",
        "ar",
        "strip",
    ]
    binutils: Dict[str, Optional[str]] = {}
    for tool in binutils_names:
        binutils[tool] = shutil.which(tool)

    def _pick_best(target_arch: str, lang: str = "c") -> Optional[Dict[str, object]]:
        eligible = [
            item for item in found
            if item.get("usable")
            and item.get("elf64_capable")
            and item.get("arch") == target_arch
            and item.get("lang") == lang
        ]
        if not eligible:
            return None
        # Prefer repo-local musl, then PATH musl, then other ELF64 GNU compiler.
        eligible.sort(
            key=lambda item: (
                0 if item.get("source") == "repo-local" else 1,
                0 if item.get("is_musl") else 1,
                0 if "wmos" in str(item.get("name")) else 1,
            )
        )
        return eligible[0]

    rec_x86_64 = _pick_best("x86_64", "c")
    rec_aarch64 = _pick_best("aarch64", "c")
    rec_x86_64_cxx = _pick_best("x86_64", "cpp")
    rec_aarch64_cxx = _pick_best("aarch64", "cpp")
    cxx_compilers = [item for item in found if item.get("lang") == "cpp"]

    return {
        "status": "ok",
        "toolchain_version": TOOLCHAIN_VERSION,
        "host_os": platform.system(),
        "host_arch": platform.machine(),
        "python_version": platform.python_version(),
        "repo_root": str(root),
        "compilers": found,
        "cxx_compilers": cxx_compilers,
        "binutils": binutils,
        "recommended": {
            "x86_64": rec_x86_64["path"] if rec_x86_64 else None,
            "aarch64": rec_aarch64["path"] if rec_aarch64 else None,
            "x86_64_cxx": rec_x86_64_cxx["path"] if rec_x86_64_cxx else None,
            "aarch64_cxx": rec_aarch64_cxx["path"] if rec_aarch64_cxx else None,
        },
        "recommended_cxx": {
            "x86_64": rec_x86_64_cxx["path"] if rec_x86_64_cxx else None,
            "aarch64": rec_aarch64_cxx["path"] if rec_aarch64_cxx else None,
        },
        "on_device_image": {
            "disk_image": "dist/wmos-gnu-gcc.img",
            "mount_point": "/opt/gcc",
            "gcc_version": "13.3.0",
            "gxx_version": "13.3.0",
            "cpp_standards": ["c++17", "c++20"],
            "cc1plus": True,
            "libstdcxx": "libstdc++.a",
            "pthread": True,
            "binutils_version": "2.44",
        },
    }


def format_detect_human(report: Dict[str, object]) -> str:
    lines = [
        f"WMOS GNU GCC / G++ Toolchain Detector v{report['toolchain_version']}",
        f"Host: {report['host_os']} ({report['host_arch']}) | Python {report['python_version']}",
        f"Repo: {report['repo_root']}",
        "",
        "Detected GNU GCC / G++ compilers:",
    ]
    compilers = report["compilers"]
    if not compilers:
        lines.append("  (none found on PATH or local gnu-gcc-v1/ / musl-v1/)")
    else:
        for item in compilers:  # type: ignore[union-attr]
            lines.append(
                f"  - {item['name']} [{item['source']}/{item.get('lang', 'c')}] -> {item['path']} "
                f"(triple={item['target_triple']}, arch={item['arch']}, "
                f"fmt={item['output_format']}, musl={item['is_musl']}, "
                f"elf64={item['elf64_capable']})"
            )
    rec = report["recommended"]
    rec_cxx = report.get("recommended_cxx", {})
    lines.extend([
        "",
        f"Recommended ELF64 x86_64 GCC : {rec['x86_64'] or 'none'}",  # type: ignore[index]
        f"Recommended ELF64 x86_64 G++ : {rec_cxx.get('x86_64') or 'none'}",  # type: ignore[union-attr]
        f"Recommended ELF64 aarch64 GCC: {rec['aarch64'] or 'none'}",  # type: ignore[index]
        f"Recommended ELF64 aarch64 G++: {rec_cxx.get('aarch64') or 'none'}",  # type: ignore[union-attr]
        f"On-device WMOS GCC/G++ image : {report['on_device_image']['disk_image']} -> /opt/gcc",  # type: ignore[index]
    ])
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Pure-Python ELF64 & x86-64-v1 ISA Hygiene Validator (`verify-elf`)
# ---------------------------------------------------------------------------

def scan_x86_64_v1_disassembly(disasm_text: str) -> Tuple[bool, Dict[str, int]]:
    """Scans `objdump -d --no-show-raw-insn` output for non-baseline x86-64-v1 mnemonics."""
    violations: Dict[str, int] = {}
    for raw_line in disasm_text.splitlines():
        if "\t" not in raw_line:
            continue
        parts = raw_line.split("\t")
        if len(parts) < 2:
            continue
        insn_field = parts[-1].strip()
        if not insn_field:
            continue
        tokens = insn_field.split()
        mnemonic = tokens[0].lower()
        # Strip common instruction prefixes (`lock`, `rep`, `repe`, `repne`, `data16`, `rex*`).
        idx = 0
        while idx < len(tokens) and tokens[idx].lower() in (
            "lock", "rep", "repe", "repz", "repne", "repnz", "data16", "addr32", "rex", "rex.w", "rex.b"
        ):
            idx += 1
        if idx >= len(tokens):
            continue
        mnemonic = tokens[idx].lower()
        if mnemonic in _ALLOWED_V_PREFIX_INSNS:
            continue
        if _FORBIDDEN_X86_64_V1_RE.match(mnemonic):
            violations[mnemonic] = violations.get(mnemonic, 0) + 1
    return len(violations) == 0, violations


def _find_objdump(arch: str, override: Optional[str] = None) -> Optional[str]:
    if override:
        return override if pathlib.Path(override).exists() or shutil.which(override) else None
    candidates = []
    if arch == "x86_64":
        candidates.extend(["x86_64-linux-musl-objdump", "x86_64-linux-gnu-objdump", "objdump"])
    elif arch == "aarch64":
        candidates.extend(["aarch64-linux-musl-objdump", "aarch64-linux-gnu-objdump", "objdump"])
    else:
        candidates.append("objdump")
    for cand in candidates:
        found = shutil.which(cand)
        if found:
            return found
    return None


def verify_elf_bytes(
    data: bytes,
    expected_arch: str = "any",
) -> Tuple[bool, Dict[str, object]]:
    errors: List[str] = []
    warnings: List[str] = []
    info: Dict[str, object] = {
        "valid": False,
        "size_bytes": len(data),
        "errors": errors,
        "warnings": warnings,
    }

    if len(data) < 64:
        errors.append(f"ELF64 truncated: got {len(data)} bytes, need at least 64-byte header")
        return False, info

    e_ident = data[:16]
    if e_ident[:4] != b"\x7fELF":
        errors.append(f"Invalid ELF magic: {e_ident[:4]!r} (expected b'\\x7fELF')")
        return False, info

    ei_class = e_ident[4]
    ei_data = e_ident[5]
    ei_version = e_ident[6]
    if ei_class != 2:
        errors.append(f"Not ELF64: EI_CLASS={ei_class} (expected 2)")
    if ei_data != 1:
        errors.append(f"Not little-endian: EI_DATA={ei_data} (expected 1)")
    if ei_version != 1:
        errors.append(f"Invalid ELF version: EI_VERSION={ei_version} (expected 1)")

    (
        e_type,
        e_machine,
        e_version,
        e_entry,
        e_phoff,
        e_shoff,
        e_flags,
        e_ehsize,
        e_phentsize,
        e_phnum,
        e_shentsize,
        e_shnum,
        e_shstrndx,
    ) = struct.unpack_from("<HHIQQQIHHHHHH", data, 16)

    type_map = {ET_EXEC: "ET_EXEC", ET_DYN: "ET_DYN"}
    mach_map = {EM_X86_64: "x86_64", EM_AARCH64: "aarch64"}

    detected_arch = mach_map.get(e_machine, f"unknown({e_machine})")
    info.update({
        "e_type": type_map.get(e_type, f"unknown({e_type})"),
        "e_machine": e_machine,
        "arch": detected_arch,
        "e_entry": hex(e_entry),
        "e_phoff": e_phoff,
        "e_phnum": e_phnum,
        "e_shnum": e_shnum,
    })

    if e_type not in (ET_EXEC, ET_DYN):
        errors.append(f"Unsupported ELF e_type={e_type} (expected ET_EXEC=2 or ET_DYN=3)")
    if e_version != 1:
        errors.append(f"Invalid e_version={e_version} (expected 1)")
    if e_machine not in (EM_X86_64, EM_AARCH64):
        errors.append(f"Unsupported e_machine={e_machine} (expected EM_X86_64=62 or EM_AARCH64=183)")
    if expected_arch != "any":
        if expected_arch not in ARCH_META:
            errors.append(f"Unknown expected_arch '{expected_arch}'")
        else:
            want_machine = int(ARCH_META[expected_arch]["em_machine"])  # type: ignore[arg-type]
            if e_machine != want_machine:
                errors.append(
                    f"Architecture mismatch: got e_machine={e_machine} ({detected_arch}), "
                    f"expected {want_machine} ({expected_arch})"
                )

    if e_ehsize < 64:
        errors.append(f"Invalid e_ehsize={e_ehsize} (expected >= 64)")

    if e_phnum == 0:
        errors.append("ELF has zero program headers (e_phnum=0)")
        return False, info

    if e_phentsize < 56:
        errors.append(f"Invalid e_phentsize={e_phentsize} (expected 56 for ELF64)")
        return False, info

    ph_end = e_phoff + e_phnum * e_phentsize
    if ph_end > len(data):
        errors.append(
            f"Program header table out of bounds: phoff={e_phoff} + {e_phnum}*{e_phentsize} = {ph_end} > {len(data)}"
        )
        return False, info

    pt_load_count = 0
    wx_violations: List[Dict[str, object]] = []
    interp_path: Optional[str] = None
    has_dynamic = False
    gnu_stack_exec = False
    segments: List[Dict[str, object]] = []

    for idx in range(e_phnum):
        off = e_phoff + idx * e_phentsize
        p_type, p_flags, p_offset, p_vaddr, p_paddr, p_filesz, p_memsz, p_align = struct.unpack_from(
            "<IIQQQQQQ", data, off
        )
        if p_type == PT_LOAD:
            pt_load_count += 1
            if p_offset + p_filesz > len(data):
                errors.append(
                    f"PT_LOAD[{idx}] truncated: offset={p_offset} + filesz={p_filesz} > file size {len(data)}"
                )
            if p_filesz > p_memsz:
                errors.append(f"PT_LOAD[{idx}] invalid: filesz={p_filesz} > memsz={p_memsz}")
            is_r = bool(p_flags & PF_R)
            is_w = bool(p_flags & PF_W)
            is_x = bool(p_flags & PF_X)
            perm_str = ("R" if is_r else "-") + ("W" if is_w else "-") + ("X" if is_x else "-")
            seg_rec = {
                "index": idx,
                "vaddr": hex(p_vaddr),
                "offset": p_offset,
                "filesz": p_filesz,
                "memsz": p_memsz,
                "perms": perm_str,
            }
            segments.append(seg_rec)
            if is_w and is_x:
                wx_violations.append(seg_rec)
                errors.append(f"PT_LOAD[{idx}] violates W^X hygiene: perms={perm_str} vaddr={hex(p_vaddr)}")
        elif p_type == PT_DYNAMIC:
            has_dynamic = True
        elif p_type == PT_INTERP:
            if p_offset + p_filesz > len(data):
                errors.append(
                    f"PT_INTERP[{idx}] truncated: offset={p_offset} + filesz={p_filesz} > file size {len(data)}"
                )
            else:
                raw_interp = data[p_offset : p_offset + p_filesz].split(b"\x00", 1)[0]
                interp_path = raw_interp.decode("ascii", errors="replace")
        elif p_type == PT_GNU_STACK:
            if p_flags & PF_X:
                gnu_stack_exec = True
                warnings.append("PT_GNU_STACK has PF_X set (executable stack)")

    if pt_load_count == 0:
        errors.append("ELF has no PT_LOAD segments")

    linking = "dynamic" if interp_path is not None else "static"
    musl_interp_ok: Optional[bool] = None
    if interp_path is not None and detected_arch in ARCH_META:
        want_interp = str(ARCH_META[detected_arch]["musl_interp"])
        musl_interp_ok = interp_path == want_interp
        if not musl_interp_ok:
            warnings.append(
                f"PT_INTERP is '{interp_path}' (WMOS musl dynamic loader is '{want_interp}')"
            )

    info.update({
        "linking": linking,
        "has_dynamic": has_dynamic,
        "pt_interp": interp_path,
        "musl_interp_ok": musl_interp_ok,
        "pt_load_count": pt_load_count,
        "wx_hygiene_ok": len(wx_violations) == 0,
        "gnu_stack_exec": gnu_stack_exec,
        "load_segments": segments,
    })

    info["valid"] = len(errors) == 0
    return bool(info["valid"]), info


def cmd_verify_elf(
    elf_path: pathlib.Path,
    expected_arch: str = "any",
    check_isa: bool = False,
    objdump_override: Optional[str] = None,
) -> Tuple[bool, Dict[str, object]]:
    if not elf_path.is_file():
        return False, {"valid": False, "path": str(elf_path), "errors": [f"File not found: {elf_path}"]}

    raw = elf_path.read_bytes()
    ok, report = verify_elf_bytes(raw, expected_arch=expected_arch)
    report["path"] = str(elf_path)

    isa_status = "not-requested"
    isa_violations: Dict[str, int] = {}
    if ok and check_isa and report.get("arch") == "x86_64":
        objdump_bin = _find_objdump("x86_64", override=objdump_override)
        if objdump_bin:
            rc, out, err = _run_probe([objdump_bin, "-d", "--no-show-raw-insn", str(elf_path)], timeout_sec=30.0)
            if rc == 0 and out:
                isa_ok, isa_violations = scan_x86_64_v1_disassembly(out)
                if isa_ok:
                    isa_status = f"pass ({pathlib.Path(objdump_bin).name})"
                else:
                    isa_status = "fail"
                    ok = False
                    report["valid"] = False
                    report["errors"].append(  # type: ignore[union-attr]
                        f"Non-baseline x86-64-v1 instructions detected: {isa_violations}"
                    )
            else:
                isa_status = f"skipped (objdump rc={rc}: {err[:120]})"
                report["warnings"].append(f"objdump disassembly skipped: {err[:120]}")  # type: ignore[union-attr]
        else:
            isa_status = "skipped (objdump not found)"
            report["warnings"].append("objdump not found on host; skipped x86-64-v1 ISA disassembly scan")  # type: ignore[union-attr]
    elif ok and check_isa and report.get("arch") == "aarch64":
        isa_status = "skipped (aarch64)"

    report["isa_check"] = isa_status
    report["isa_violations"] = isa_violations
    return ok, report


# ---------------------------------------------------------------------------
# Cross-Compile Command (`compile`)
# ---------------------------------------------------------------------------

def detect_source_language(sources: Sequence[str], lang: str = "auto") -> str:
    if lang not in ("auto", "c", "cpp"):
        raise ValueError(f"Unsupported language '{lang}' (expected auto, c, or cpp)")
    if lang != "auto":
        return lang
    for src in sources:
        if pathlib.Path(src).suffix.lower() in CPP_SOURCE_EXTENSIONS:
            return "cpp"
    return "c"


def default_std_for_lang(lang: str) -> str:
    return "c++20" if lang == "cpp" else "gnu11"


def plan_compile_command(
    arch: str,
    compiler_path: str,
    sources: Sequence[str],
    output: pathlib.Path,
    sysroot: Optional[str] = None,
    specs_file: Optional[str] = None,
    opt: str = "O2",
    std: Optional[str] = None,
    lang: str = "auto",
    extra_flags: Sequence[str] = (),
    pthread: bool = False,
) -> Tuple[List[str], str, str, bool]:
    if arch not in ARCH_META:
        raise ValueError(f"Unsupported arch '{arch}'")
    meta = ARCH_META[arch]
    resolved_lang = detect_source_language(sources, lang)
    resolved_std = std if std else default_std_for_lang(resolved_lang)

    opt_flag = opt if opt.startswith("-") else f"-{opt}"
    std_flag = resolved_std if resolved_std.startswith("-std=") else f"-std={resolved_std}"
    extras = list(extra_flags)
    is_compile_only = any(f in ("-c", "-S", "-E", "-fsyntax-only") for f in extras)
    is_shared = "-shared" in extras

    cmd: List[str] = [compiler_path, opt_flag, std_flag]
    cmd.extend(meta["baseline_flags"])  # type: ignore[arg-type]
    if pthread and "-pthread" not in extras:
        cmd.append("-pthread")

    used_specs = False
    if specs_file:
        cmd.append(f"-specs={specs_file}")
        used_specs = True
    elif sysroot:
        sr = pathlib.Path(sysroot)
        sr_specs = sr / "wmos.specs"
        if sr_specs.is_file():
            cmd.append(f"-specs={sr_specs.as_posix()}")
            used_specs = True
        else:
            cmd.append(f"--sysroot={sr.as_posix()}")
            inc_p = sr / "include"
            lib_p = sr / "lib"
            if inc_p.is_dir():
                cmd.extend(["-isystem", inc_p.as_posix()])
            if lib_p.is_dir():
                cmd.append(f"-L{lib_p.as_posix()}")

    if not is_compile_only and not is_shared:
        if resolved_lang == "cpp" or not used_specs:
            for link_flag in ("-static", "-no-pie", "-fno-pie"):
                if link_flag not in extras:
                    cmd.append(link_flag)

    cmd.extend(extras)
    cmd.extend(sources)
    cmd.extend(["-o", str(output)])
    return cmd, resolved_lang, resolved_std, is_compile_only


def cmd_compile(
    arch: str,
    sources: Sequence[str],
    output: pathlib.Path,
    sysroot: Optional[str] = None,
    specs_file: Optional[str] = None,
    opt: str = "O2",
    std: Optional[str] = None,
    lang: str = "auto",
    compiler_override: Optional[str] = None,
    extra_flags: Sequence[str] = (),
    check_isa: bool = False,
    verify: bool = True,
    pthread: bool = False,
) -> Tuple[bool, Dict[str, object]]:
    if arch not in ARCH_META:
        return False, {"status": "error", "error": f"Unsupported arch '{arch}'"}
    if lang not in ("auto", "c", "cpp"):
        return False, {"status": "error", "error": f"Unsupported lang '{lang}' (expected auto, c, or cpp)"}
    if not sources:
        return False, {"status": "error", "error": "No input source files provided"}

    resolved_lang = detect_source_language(sources, lang)
    cc_path: Optional[str] = None
    cc_info: Optional[Dict[str, object]] = None

    if compiler_override:
        resolved = shutil.which(compiler_override) or (
            compiler_override if pathlib.Path(compiler_override).is_file() else None
        )
        if not resolved:
            return False, {"status": "error", "error": f"Compiler not found: {compiler_override}"}
        cc_info = _probe_compiler(pathlib.Path(resolved).name, resolved, "explicit", lang=resolved_lang)
        if not cc_info.get("elf64_capable"):
            return False, {
                "status": "error",
                "error": (
                    f"Compiler '{resolved}' targets '{cc_info['target_triple']}' "
                    f"({cc_info['output_format']}), not ELF64 for WMOS ({arch})"
                ),
                "compiler": cc_info,
            }
        cc_path = resolved
    else:
        det = cmd_detect()
        if resolved_lang == "cpp":
            cc_path = det["recommended_cxx"].get(arch)  # type: ignore[union-attr]
            if not cc_path:
                return False, {
                    "status": "error",
                    "error": (
                        f"No ELF64-capable GNU G++ found for {arch}. "
                        f"Install x86_64-linux-musl-g++ (or aarch64-linux-gnu-g++) "
                        f"or build inside WMOS /opt/gcc with /opt/gcc/bin/g++."
                    ),
                    "detected_compilers": det["cxx_compilers"],
                }
        else:
            cc_path = det["recommended"].get(arch)  # type: ignore[union-attr]
            if not cc_path:
                return False, {
                    "status": "error",
                    "error": (
                        f"No ELF64-capable GNU GCC found for {arch}. "
                        f"Install x86_64-linux-musl-gcc / musl-gcc (or aarch64-linux-gnu-gcc) "
                        f"or build inside WMOS /opt/gcc."
                    ),
                    "detected_compilers": det["compilers"],
                }

    cmd, resolved_lang, resolved_std, is_compile_only = plan_compile_command(
        arch=arch,
        compiler_path=cc_path,
        sources=sources,
        output=output,
        sysroot=sysroot,
        specs_file=specs_file,
        opt=opt,
        std=std,
        lang=resolved_lang,
        extra_flags=extra_flags,
        pthread=pthread,
    )
    output.parent.mkdir(parents=True, exist_ok=True)

    proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
    result: Dict[str, object] = {
        "status": "ok" if proc.returncode == 0 else "error",
        "arch": arch,
        "lang": resolved_lang,
        "std": resolved_std,
        "pthread": pthread,
        "compiler": cc_path,
        "command": cmd,
        "returncode": proc.returncode,
        "output": str(output),
        "stdout": proc.stdout.strip(),
        "stderr": proc.stderr.strip(),
    }
    if proc.returncode != 0:
        return False, result

    if verify and not is_compile_only:
        elf_ok, elf_report = cmd_verify_elf(output, expected_arch=arch, check_isa=check_isa)
        result["elf_verify"] = elf_report
        if not elf_ok:
            result["status"] = "error"
            return False, result

    return True, result


# ---------------------------------------------------------------------------
# Standalone POSIX Wrapper Emitter (`emit-wrapper`)
# ---------------------------------------------------------------------------

def render_wrapper_script(
    arch: str,
    specs_filename: str,
    default_gcc: Optional[str] = None,
    lang: str = "c",
) -> str:
    if arch not in ARCH_META:
        raise ValueError(f"Unsupported architecture '{arch}'")
    if lang not in ("c", "cpp"):
        raise ValueError(f"Unsupported wrapper language '{lang}'")
    meta = ARCH_META[arch]
    triple = str(meta["triple"])
    baseline_flags = " ".join(meta["baseline_flags"])  # type: ignore[arg-type]

    is_cpp = lang == "cpp"
    env_var = "WMOS_REAL_GXX" if is_cpp else "WMOS_REAL_GCC"
    shell_var = "REAL_GXX" if is_cpp else "REAL_GCC"
    tool_label = "GNU G++" if is_cpp else "GNU GCC"

    if default_gcc:
        probe_block = f'{shell_var}="${{{env_var}:-{default_gcc}}}"'
    elif arch == "x86_64":
        cand_list = (
            "x86_64-linux-musl-g++ x86_64-linux-gnu-g++ g++"
            if is_cpp
            else "x86_64-linux-musl-gcc musl-gcc x86_64-linux-gnu-gcc gcc"
        )
        probe_block = (
            f'{shell_var}="${{{env_var}:-}}"\n'
            f'if [ -z "${shell_var}" ]; then\n'
            f"    for cand in {cand_list}; do\n"
            '        if command -v "$cand" >/dev/null 2>&1; then\n'
            f'            {shell_var}="$(command -v "$cand")"\n'
            "            break\n"
            "        fi\n"
            "    done\n"
            "fi"
        )
    else:
        cand_list = (
            "aarch64-linux-musl-g++ aarch64-linux-gnu-g++ g++"
            if is_cpp
            else "aarch64-linux-musl-gcc aarch64-linux-gnu-gcc gcc"
        )
        probe_block = (
            f'{shell_var}="${{{env_var}:-}}"\n'
            f'if [ -z "${shell_var}" ]; then\n'
            f"    for cand in {cand_list}; do\n"
            '        if command -v "$cand" >/dev/null 2>&1; then\n'
            f'            {shell_var}="$(command -v "$cand")"\n'
            "            break\n"
            "        fi\n"
            "    done\n"
            "fi"
        )

    return (
        "#!/usr/bin/env sh\n"
        f"# WMOS v{TOOLCHAIN_VERSION} Standalone {tool_label} Cross Wrapper ({triple})\n"
        "# Generated by tools/wmos_gnu_gcc_toolchain.py emit-wrapper\n"
        "set -eu\n"
        "\n"
        'SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"\n'
        f'SPECS_FILE="${{WMOS_GCC_SPECS:-${{SCRIPT_DIR}}/{specs_filename}}}"\n'
        'if [ ! -f "$SPECS_FILE" ] && [ -f "${SCRIPT_DIR}/wmos.specs" ]; then\n'
        '    SPECS_FILE="${SCRIPT_DIR}/wmos.specs"\n'
        "fi\n"
        "\n"
        f"{probe_block}\n"
        f'if [ -z "${shell_var}" ]; then\n'
        f'    echo "error: no {tool_label} found for {triple} (set {env_var})" >&2\n'
        "    exit 127\n"
        "fi\n"
        "\n"
        'PASS_THROUGH=0\n'
        'for arg in "$@"; do\n'
        '    case "$arg" in\n'
        '        -v|--version|-dumpmachine|-dumpversion|-print-search-dirs)\n'
        '            PASS_THROUGH=1\n'
        '            ;;\n'
        '    esac\n'
        'done\n'
        "\n"
        'if [ "$PASS_THROUGH" -eq 1 ]; then\n'
        f'    exec "${shell_var}" "$@"\n'
        "fi\n"
        "\n"
        'if [ -f "$SPECS_FILE" ]; then\n'
        f'    exec "${shell_var}" -specs="$SPECS_FILE" {baseline_flags} "$@"\n'
        "fi\n"
        f'exec "${shell_var}" {baseline_flags} -static -no-pie -fno-pie "$@"\n'
    )


def cmd_emit_wrapper(
    arch: str,
    out_dir: pathlib.Path,
    sysroot: Optional[str] = None,
    default_gcc: Optional[str] = None,
    default_gxx: Optional[str] = None,
) -> Dict[str, object]:
    if arch not in ARCH_META:
        raise ValueError(f"Unsupported architecture '{arch}'")
    meta = ARCH_META[arch]
    wrapper_name = str(meta["wrapper_name"])
    cxx_wrapper_name = str(meta["cxx_wrapper_name"])
    sr = sysroot if sysroot else "/opt/gcc/sysroot"

    out_dir.mkdir(parents=True, exist_ok=True)
    specs_text = render_gcc_specs(arch, sr)

    specs_common = out_dir / "wmos.specs"
    specs_arch = out_dir / f"wmos-{arch}.specs"
    _write_lf_text(specs_common, specs_text, executable=False)
    _write_lf_text(specs_arch, specs_text, executable=False)

    wrapper_path = out_dir / wrapper_name
    wrapper_text = render_wrapper_script(arch, specs_arch.name, default_gcc=default_gcc, lang="c")
    _write_lf_text(wrapper_path, wrapper_text, executable=True)

    cxx_wrapper_path = out_dir / cxx_wrapper_name
    cxx_wrapper_text = render_wrapper_script(arch, specs_arch.name, default_gcc=default_gxx, lang="cpp")
    _write_lf_text(cxx_wrapper_path, cxx_wrapper_text, executable=True)

    return {
        "status": "ok",
        "arch": arch,
        "triple": meta["triple"],
        "wrapper": str(wrapper_path),
        "cxx_wrapper": str(cxx_wrapper_path),
        "specs": str(specs_common),
        "arch_specs": str(specs_arch),
        "sysroot": pathlib.Path(sr).as_posix(),
    }


# ---------------------------------------------------------------------------
# Synthetic ELF64 Fixture Builder (for `--self-test`)
# ---------------------------------------------------------------------------

def _build_synthetic_elf64(
    machine: int = EM_X86_64,
    e_type: int = ET_EXEC,
    interp: Optional[str] = None,
    wx_violation: bool = False,
) -> bytes:
    ehdr_size = 64
    phdr_size = 56
    code = (
        b"\xb8\xe7\x00\x00\x00\x31\xff\x0f\x05\xeb\xfe"
        if machine == EM_X86_64
        else b"\x00\x00\x80\xd2\xc8\x0b\x80\xd2\x01\x00\x00\xd4"
    )
    rw_data = b"WMOS\x00\x00\x00\x00"
    interp_bytes = (interp.encode("ascii") + b"\x00") if interp is not None else b""

    phnum = 2 + (1 if interp is not None else 0)
    hdr_total = ehdr_size + phnum * phdr_size
    interp_off = hdr_total
    code_off = interp_off + len(interp_bytes)
    data_off = code_off + len(code)
    total_size = data_off + len(rw_data)

    base_vaddr = 0x400000 if e_type == ET_EXEC else 0x0
    e_ident = b"\x7fELF" + bytes([2, 1, 1, 0]) + (b"\x00" * 8)
    ehdr = struct.pack(
        "<16sHHIQQQIHHHHHH",
        e_ident,
        e_type,
        machine,
        1,
        base_vaddr + code_off,
        ehdr_size,
        0,
        0,
        ehdr_size,
        phdr_size,
        phnum,
        0,
        0,
        0,
    )

    phdrs = bytearray()
    if interp is not None:
        phdrs.extend(struct.pack(
            "<IIQQQQQQ",
            PT_INTERP,
            PF_R,
            interp_off,
            base_vaddr + interp_off,
            base_vaddr + interp_off,
            len(interp_bytes),
            len(interp_bytes),
            1,
        ))

    text_flags = (PF_R | PF_W | PF_X) if wx_violation else (PF_R | PF_X)
    phdrs.extend(struct.pack(
        "<IIQQQQQQ",
        PT_LOAD,
        text_flags,
        0,
        base_vaddr,
        base_vaddr,
        code_off + len(code),
        code_off + len(code),
        0x1000,
    ))
    phdrs.extend(struct.pack(
        "<IIQQQQQQ",
        PT_LOAD,
        PF_R | PF_W,
        data_off,
        base_vaddr + 0x2000 + data_off,
        base_vaddr + 0x2000 + data_off,
        len(rw_data),
        len(rw_data),
        0x1000,
    ))

    blob = ehdr + bytes(phdrs) + interp_bytes + code + rw_data
    assert len(blob) == total_size
    return blob


# ---------------------------------------------------------------------------
# Automated Self-Test (`--self-test`)
# ---------------------------------------------------------------------------

def run_self_test() -> bool:
    with tempfile.TemporaryDirectory(prefix="wmos_gnu_gcc_selftest_") as td:
        tmp = pathlib.Path(td)

        # 1. Specs generation for x86_64 and aarch64
        x64_specs_path = tmp / "x86_64" / "wmos.specs"
        res_x64 = cmd_specs("x86_64", "/opt/gcc/sysroot", x64_specs_path)
        assert res_x64["status"] == "ok"
        x64_raw = x64_specs_path.read_bytes()
        assert b"\r" not in x64_raw, "x86_64 wmos.specs must be pure LF"
        x64_text = x64_raw.decode("utf-8")
        for token in (
            "-march=x86-64",
            "-mno-avx",
            "-mno-avx2",
            "-mno-sse4.1",
            "-mno-sse4.2",
            "-mno-bmi",
            "-mno-bmi2",
            "-fcf-protection=none",
            "-static -no-pie",
            "/opt/gcc/sysroot/include",
            "/opt/gcc/sysroot/lib",
            "crt1.o",
            "crti.o",
            "libwmos.a",
            "libc.a",
            "libgcc.a",
            "crtn.o",
        ):
            assert token in x64_text, f"Missing '{token}' in x86_64 specs"
        assert x64_text.index("crt1.o") < x64_text.index("crti.o"), "crt1.o must precede crti.o"
        assert (
            x64_text.index("libwmos.a") < x64_text.index("libc.a") < x64_text.index("libgcc.a")
        ), "libwmos.a -> libc.a -> libgcc.a order violated"

        a64_specs_path = tmp / "aarch64" / "wmos.specs"
        res_a64 = cmd_specs("aarch64", "/opt/gcc/sysroot-aarch64", a64_specs_path)
        assert res_a64["status"] == "ok"
        a64_raw = a64_specs_path.read_bytes()
        assert b"\r" not in a64_raw, "aarch64 wmos.specs must be pure LF"
        a64_text = a64_raw.decode("utf-8")
        for token in (
            "-march=armv8-a",
            "-static -no-pie",
            "/opt/gcc/sysroot-aarch64/include",
            "crt1.o",
            "crti.o",
            "libwmos.a",
            "libc.a",
            "libgcc.a",
            "crtn.o",
        ):
            assert token in a64_text, f"Missing '{token}' in aarch64 specs"

        # 2. emit-wrapper for x86_64 and aarch64 (both gcc and g++ wrappers)
        wrap_dir = tmp / "wrappers"
        w_x64 = cmd_emit_wrapper("x86_64", wrap_dir, sysroot="/opt/gcc/sysroot")
        w_a64 = cmd_emit_wrapper("aarch64", wrap_dir, sysroot="/opt/gcc/sysroot-aarch64")
        x64_wrap_file = pathlib.Path(str(w_x64["wrapper"]))
        x64_cxx_wrap_file = pathlib.Path(str(w_x64["cxx_wrapper"]))
        a64_wrap_file = pathlib.Path(str(w_a64["wrapper"]))
        a64_cxx_wrap_file = pathlib.Path(str(w_a64["cxx_wrapper"]))
        assert x64_wrap_file.name == "x86_64-wmos-gcc" and x64_wrap_file.is_file()
        assert x64_cxx_wrap_file.name == "x86_64-wmos-g++" and x64_cxx_wrap_file.is_file()
        assert a64_wrap_file.name == "aarch64-wmos-gcc" and a64_wrap_file.is_file()
        assert a64_cxx_wrap_file.name == "aarch64-wmos-g++" and a64_cxx_wrap_file.is_file()
        assert (wrap_dir / "wmos.specs").is_file()
        for wf in (x64_wrap_file, a64_wrap_file):
            raw_w = wf.read_bytes()
            assert b"\r" not in raw_w, f"{wf.name} must be pure LF"
            txt_w = raw_w.decode("utf-8")
            assert txt_w.startswith("#!/usr/bin/env sh\n"), f"{wf.name} missing POSIX shebang"
            assert 'exec "$REAL_GCC"' in txt_w, f"{wf.name} missing exec dispatch"
        for wf in (x64_cxx_wrap_file, a64_cxx_wrap_file):
            raw_w = wf.read_bytes()
            assert b"\r" not in raw_w, f"{wf.name} must be pure LF"
            txt_w = raw_w.decode("utf-8")
            assert txt_w.startswith("#!/usr/bin/env sh\n"), f"{wf.name} missing POSIX shebang"
            assert 'exec "$REAL_GXX"' in txt_w, f"{wf.name} missing g++ exec dispatch"
            assert "-static -no-pie -fno-pie" in txt_w, f"{wf.name} missing static non-PIE fallback"
        assert "x86_64-linux-musl-g++" in x64_cxx_wrap_file.read_text(encoding="utf-8")
        assert "aarch64-linux-gnu-g++" in a64_cxx_wrap_file.read_text(encoding="utf-8")

        # 2b. C++20 / --lang auto|c|cpp flag planning validation
        assert detect_source_language(["demo.cpp"], "auto") == "cpp"
        assert detect_source_language(["demo.cc"], "auto") == "cpp"
        assert detect_source_language(["demo.cxx"], "auto") == "cpp"
        assert detect_source_language(["main.c"], "auto") == "c"
        assert detect_source_language(["main.c"], "cpp") == "cpp"
        assert detect_source_language(["demo.cpp"], "c") == "c"

        cpp_plan, cpp_lang, cpp_std, cpp_co = plan_compile_command(
            arch="x86_64",
            compiler_path="x86_64-linux-musl-g++",
            sources=["/opt/gcc/examples/cpp20_demo.cpp"],
            output=tmp / "cpp20_demo.elf",
            opt="O2",
            std=None,
            lang="cpp",
        )
        assert cpp_lang == "cpp" and cpp_std == "c++20" and not cpp_co
        assert cpp_plan[0] == "x86_64-linux-musl-g++"
        for flag in ("-O2", "-std=c++20", "-march=x86-64", "-mno-avx", "-static", "-no-pie", "-fno-pie"):
            assert flag in cpp_plan, f"Missing '{flag}' in C++20 compile plan: {cpp_plan}"

        auto_cpp_plan, auto_lang, auto_std, _ = plan_compile_command(
            arch="aarch64",
            compiler_path="aarch64-linux-gnu-g++",
            sources=["module.cxx"],
            output=tmp / "module.elf",
            lang="auto",
        )
        assert auto_lang == "cpp" and auto_std == "c++20"
        assert "-march=armv8-a" in auto_cpp_plan and "-static" in auto_cpp_plan and "-no-pie" in auto_cpp_plan

        c_plan, c_lang, c_std, _ = plan_compile_command(
            arch="x86_64",
            compiler_path="x86_64-linux-musl-gcc",
            sources=["main.c"],
            output=tmp / "main.elf",
            lang="auto",
        )
        assert c_lang == "c" and c_std == "gnu11" and "-std=gnu11" in c_plan

        # 2c. -pthread C++20 std::thread/std::mutex and C11 pthread compile plans
        assert TOOLCHAIN_VERSION == "91.0.0"
        sample_pthread_cpp = tmp / "wmos_pthread_cpp20.cpp"
        sample_pthread_cpp.write_text(
            "#include <mutex>\n"
            "#include <thread>\n"
            "int main() {\n"
            "    std::mutex mu;\n"
            "    int acc = 0;\n"
            "    std::thread t([&]() { std::lock_guard<std::mutex> lk(mu); acc += 42; });\n"
            "    t.join();\n"
            "    return acc == 42 ? 0 : 1;\n"
            "}\n",
            encoding="utf-8",
        )
        pthread_cpp_plan, pt_lang, pt_std, pt_co = plan_compile_command(
            arch="x86_64",
            compiler_path="x86_64-linux-musl-g++",
            sources=[str(sample_pthread_cpp)],
            output=tmp / "wmos_pthread_cpp20.elf",
            opt="O2",
            lang="cpp",
            pthread=True,
        )
        assert pt_lang == "cpp" and pt_std == "c++20" and not pt_co
        assert pthread_cpp_plan[0] == "x86_64-linux-musl-g++"
        for flag in ("-O2", "-std=c++20", "-pthread", "-march=x86-64", "-mno-avx", "-static", "-no-pie", "-fno-pie"):
            assert flag in pthread_cpp_plan, f"Missing '{flag}' in -pthread C++20 plan: {pthread_cpp_plan}"
        assert pthread_cpp_plan.count("-pthread") == 1, "Duplicate -pthread in C++20 plan"

        pthread_c_plan, ptc_lang, ptc_std, _ = plan_compile_command(
            arch="x86_64",
            compiler_path="x86_64-linux-musl-gcc",
            sources=["/opt/gcc/examples/pthread_c11.c"],
            output=tmp / "wmos_pthread_c11.elf",
            lang="c",
            pthread=True,
            extra_flags=["-pthread"],
        )
        assert ptc_lang == "c" and ptc_std == "gnu11"
        assert pthread_c_plan.count("-pthread") == 1, "Duplicate -pthread when also in extra_flags"

        # 3. verify-elf PASS & REJECT suite
        elf_x64_static = tmp / "static_x64.elf"
        elf_x64_static.write_bytes(_build_synthetic_elf64(EM_X86_64, ET_EXEC))
        ok, rep = cmd_verify_elf(elf_x64_static, expected_arch="x86_64")
        assert ok and rep["linking"] == "static" and rep["wx_hygiene_ok"], f"x64 static failed: {rep}"

        elf_a64_static = tmp / "static_a64.elf"
        elf_a64_static.write_bytes(_build_synthetic_elf64(EM_AARCH64, ET_EXEC))
        ok, rep = cmd_verify_elf(elf_a64_static, expected_arch="aarch64")
        assert ok and rep["arch"] == "aarch64" and rep["linking"] == "static", f"a64 static failed: {rep}"

        elf_x64_dyn = tmp / "dyn_x64.elf"
        elf_x64_dyn.write_bytes(_build_synthetic_elf64(EM_X86_64, ET_DYN, interp="/lib/ld-musl-x86_64.so.1"))
        ok, rep = cmd_verify_elf(elf_x64_dyn, expected_arch="x86_64")
        assert ok and rep["linking"] == "dynamic" and rep["musl_interp_ok"] is True, f"x64 dyn failed: {rep}"

        # Wrong arch must REJECT
        ok_wrong, _ = cmd_verify_elf(elf_a64_static, expected_arch="x86_64")
        assert not ok_wrong, "Wrong arch ELF64 erroneously accepted"

        # Truncated ELF must REJECT
        elf_trunc = tmp / "trunc.elf"
        elf_trunc.write_bytes(elf_x64_static.read_bytes()[:40])
        ok_trunc, _ = cmd_verify_elf(elf_trunc, expected_arch="x86_64")
        assert not ok_trunc, "Truncated ELF64 erroneously accepted"

        # Corrupt magic must REJECT
        elf_corrupt = tmp / "corrupt.elf"
        elf_corrupt.write_bytes(b"NOPE" + elf_x64_static.read_bytes()[4:])
        ok_corrupt, _ = cmd_verify_elf(elf_corrupt, expected_arch="x86_64")
        assert not ok_corrupt, "Corrupt-magic ELF64 erroneously accepted"

        # W^X violation must REJECT
        elf_wx = tmp / "wx_bad.elf"
        elf_wx.write_bytes(_build_synthetic_elf64(EM_X86_64, ET_EXEC, wx_violation=True))
        ok_wx, rep_wx = cmd_verify_elf(elf_wx, expected_arch="x86_64")
        assert not ok_wx and rep_wx["wx_hygiene_ok"] is False, "W^X violation erroneously accepted"

        # ISA hygiene scanner verification
        clean_disasm = (
            "  400100:\tmov    $0xe7,%eax\n"
            "  400105:\txor    %edi,%edi\n"
            "  400107:\tmovsd  (%rax),%xmm0\n"
            "  40010b:\tverr   %ax\n"
            "  40010e:\tsyscall\n"
        )
        isa_ok, isa_bad = scan_x86_64_v1_disassembly(clean_disasm)
        assert isa_ok and not isa_bad, f"Clean x86-64-v1 disasm failed: {isa_bad}"

        dirty_disasm = (
            "  400100:\tvmovdqu (%rsi),%ymm0\n"
            "  400105:\tshrx   %rcx,%rax,%rdx\n"
            "  40010a:\tpopcnt %rax,%rbx\n"
        )
        isa_ok_bad, isa_found = scan_x86_64_v1_disassembly(dirty_disasm)
        assert not isa_ok_bad and set(isa_found.keys()) == {"vmovdqu", "shrx", "popcnt"}

        # 4. detect cleanly succeeds on any host OS (including g++ probing)
        det = cmd_detect()
        assert det["status"] == "ok" and isinstance(det["compilers"], list)
        assert isinstance(det["cxx_compilers"], list)
        assert "x86_64_cxx" in det["recommended"] and "aarch64_cxx" in det["recommended"]  # type: ignore[operator]
        assert "x86_64" in det["recommended_cxx"] and "aarch64" in det["recommended_cxx"]  # type: ignore[operator]
        assert det["on_device_image"]["gxx_version"] == "13.3.0"  # type: ignore[index]

        # 5. Host GCC invocation test (ELF64 link when available; clean syntax/flag check on PE-COFF/Mach-O)
        sample_c = tmp / "hello_wmos.c"
        sample_c.write_text(
            "int wmos_add(int a, int b) { return a + b; }\n"
            "int main(void) { return wmos_add(20, 22) == 42 ? 0 : 1; }\n",
            encoding="utf-8",
        )
        host_probe_status = "no-host-gcc"
        rec_x64 = det["recommended"]["x86_64"]  # type: ignore[index]
        if rec_x64:
            out_elf = tmp / "host_built_x64.elf"
            comp_ok, comp_rep = cmd_compile(
                arch="x86_64",
                sources=[str(sample_c)],
                output=out_elf,
                opt="O2",
                std="gnu11",
                lang="c",
                compiler_override=str(rec_x64),
                check_isa=True,
                verify=True,
            )
            if comp_ok:
                host_probe_status = f"elf64-compiled({pathlib.Path(str(rec_x64)).name})"
            else:
                # Some Linux hosts lack static libc.a (libc6-dev static); retry syntax+object compile.
                obj_out = tmp / "host_built_x64.o"
                obj_ok, obj_rep = cmd_compile(
                    arch="x86_64",
                    sources=[str(sample_c)],
                    output=obj_out,
                    opt="O2",
                    std="gnu11",
                    lang="c",
                    compiler_override=str(rec_x64),
                    extra_flags=["-c"],
                    verify=False,
                )
                assert obj_ok, f"Host ELF64 gcc object compile failed: {obj_rep}"
                host_probe_status = f"elf64-obj-compiled({pathlib.Path(str(rec_x64)).name})"
        else:
            usable_gcc = [
                c for c in det["compilers"]  # type: ignore[union-attr]
                if c.get("usable") and c.get("lang") == "c"
            ]
            if usable_gcc:
                host_cc = str(usable_gcc[0]["path"])
                host_fmt = str(usable_gcc[0]["output_format"])
                rc, _, err = _run_probe(
                    [host_cc, "-O2", "-std=gnu11", *ARCH_META["x86_64"]["baseline_flags"], "-fsyntax-only", str(sample_c)]  # type: ignore[arg-type]
                )
                assert rc == 0, f"Host GCC syntax probe failed: {err}"
                # Also ensure cmd_compile cleanly refuses PE-COFF/Mach-O target instead of writing a bogus .elf
                bad_ok, bad_rep = cmd_compile(
                    arch="x86_64",
                    sources=[str(sample_c)],
                    output=tmp / "should_not_exist.elf",
                    compiler_override=host_cc,
                )
                assert not bad_ok and "not ELF64" in str(bad_rep.get("error", ""))
                host_probe_status = f"syntax-only-ok(skipped-elf-link:{host_fmt})"

        # 6. Host G++ C++20 invocation test (ELF64 link when available; clean C++20 syntax probe otherwise)
        sample_cpp = tmp / "hello_wmos_cpp20.cpp"
        sample_cpp.write_text(
            "template <typename T>\n"
            "constexpr T wmos_add(T a, T b) noexcept { return a + b; }\n"
            "int main() {\n"
            "    constexpr auto ans = wmos_add<int>(20, 22);\n"
            "    return ans == 42 ? 0 : 1;\n"
            "}\n",
            encoding="utf-8",
        )
        host_gxx_status = "no-host-g++"
        rec_x64_cxx = det["recommended_cxx"]["x86_64"]  # type: ignore[index]
        if rec_x64_cxx:
            out_cpp_elf = tmp / "host_built_x64_cpp20.elf"
            cpp_ok, cpp_rep = cmd_compile(
                arch="x86_64",
                sources=[str(sample_cpp)],
                output=out_cpp_elf,
                opt="O2",
                lang="cpp",
                compiler_override=str(rec_x64_cxx),
                check_isa=True,
                verify=True,
            )
            if cpp_ok:
                host_gxx_status = f"elf64-cpp20-compiled({pathlib.Path(str(rec_x64_cxx)).name})"
            else:
                obj_cpp = tmp / "host_built_x64_cpp20.o"
                obj_ok, obj_rep = cmd_compile(
                    arch="x86_64",
                    sources=[str(sample_cpp)],
                    output=obj_cpp,
                    opt="O2",
                    lang="cpp",
                    compiler_override=str(rec_x64_cxx),
                    extra_flags=["-c"],
                    verify=False,
                )
                assert obj_ok, f"Host ELF64 g++ object compile failed: {obj_rep}"
                host_gxx_status = f"elf64-cpp20-obj-compiled({pathlib.Path(str(rec_x64_cxx)).name})"
        else:
            usable_gxx = [c for c in det["cxx_compilers"] if c.get("usable")]  # type: ignore[union-attr]
            if usable_gxx:
                host_cxx = str(usable_gxx[0]["path"])
                host_fmt = str(usable_gxx[0]["output_format"])
                rc, _, err = _run_probe(
                    [host_cxx, "-O2", "-std=c++20", *ARCH_META["x86_64"]["baseline_flags"], "-fsyntax-only", str(sample_cpp)]  # type: ignore[arg-type]
                )
                assert rc == 0, f"Host G++ C++20 syntax probe failed: {err}"
                bad_cpp_ok, bad_cpp_rep = cmd_compile(
                    arch="x86_64",
                    sources=[str(sample_cpp)],
                    output=tmp / "should_not_exist_cpp.elf",
                    lang="cpp",
                    compiler_override=host_cxx,
                )
                assert not bad_cpp_ok and "not ELF64" in str(bad_cpp_rep.get("error", ""))
                host_gxx_status = f"cpp20-syntax-ok(skipped-elf-link:{host_fmt})"

    print(
        f"WMOS_GNU_GCC_TOOLCHAIN_SELFTEST_PASS "
        f"(specs=x86_64+aarch64, wrappers=gcc+g++, cpp20_plan=ok, pthread_cpp20_plan=ok, verify_elf=ok, "
        f"detect=ok, host_gcc={host_probe_status}, host_gxx={host_gxx_status})"
    )
    return True


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------

def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        prog="wmos_gnu_gcc_toolchain.py",
        description=f"WMOS v{TOOLCHAIN_VERSION} Official GNU GCC / G++ Cross-Compilation & Toolchain CLI",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run self-contained specs, gcc+g++ wrapper, C++20 plan, ELF64 verify, detect, and host compiler tests",
    )
    sub = parser.add_subparsers(dest="command")

    p_specs = sub.add_parser("specs", help="Generate a WMOS GNU GCC/G++ .specs file")
    p_specs.add_argument("--arch", choices=("x86_64", "aarch64"), required=True)
    p_specs.add_argument("--sysroot", required=True, help="WMOS sysroot directory")
    p_specs.add_argument("--out", required=True, metavar="WMOS.SPECS", help="Output .specs file path")
    p_specs.add_argument("--json", action="store_true", help="Emit JSON output")

    p_detect = sub.add_parser("detect", help="Detect installed host and local GNU GCC / G++ toolchains")
    p_detect.add_argument("--json", action="store_true", help="Emit JSON report")

    p_compile = sub.add_parser("compile", help="Cross-compile C or C++ sources to a validated WMOS ELF64 binary")
    p_compile.add_argument("--arch", choices=("x86_64", "aarch64"), required=True)
    p_compile.add_argument("--sysroot", help="Optional WMOS sysroot directory")
    p_compile.add_argument("--specs", dest="specs_file", help="Optional GNU GCC/G++ .specs file")
    p_compile.add_argument("--opt", default="O2", help="Optimization level (default: O2)")
    p_compile.add_argument(
        "--lang",
        choices=("auto", "c", "cpp"),
        default="auto",
        help="Source language mode: auto (detect .cpp/.cc/.cxx), c, or cpp (default: auto)",
    )
    p_compile.add_argument(
        "--std",
        default=None,
        help="Language standard (default: gnu11 for C, c++20 for C++)",
    )
    p_compile.add_argument("--compiler", help="Explicit GNU GCC or G++ binary path")
    p_compile.add_argument(
        "--extra-flag",
        action="append",
        default=[],
        help="Additional compiler/linker flag (repeatable)",
    )
    p_compile.add_argument(
        "--pthread",
        action="store_true",
        help="Enable POSIX threads (-pthread) for C11 pthread and C++20 std::thread/std::mutex",
    )
    p_compile.add_argument("--check-isa", action="store_true", help="Run objdump x86-64-v1 ISA hygiene check")
    p_compile.add_argument("--no-verify", action="store_true", help="Skip post-link ELF64 verification")
    p_compile.add_argument("-o", "--out", required=True, metavar="OUT.ELF", help="Output ELF64 path")
    p_compile.add_argument("sources", nargs="+", help="Input C or C++ source files")
    p_compile.add_argument("--json", action="store_true", help="Emit JSON report")

    p_verify = sub.add_parser("verify-elf", help="Validate an ELF64 binary for WMOS Ring-3 execution")
    p_verify.add_argument("file", help="Path to ELF64 binary")
    p_verify.add_argument("--arch", choices=("x86_64", "aarch64", "any"), default="any")
    p_verify.add_argument("--check-isa", action="store_true", help="Run objdump x86-64-v1 ISA check")
    p_verify.add_argument("--objdump", help="Explicit objdump binary path")
    p_verify.add_argument("--json", action="store_true", help="Emit JSON report")

    p_wrap = sub.add_parser(
        "emit-wrapper",
        help="Write standalone <arch>-wmos-gcc and <arch>-wmos-g++ wrappers alongside wmos.specs",
    )
    p_wrap.add_argument("--arch", choices=("x86_64", "aarch64"), required=True)
    p_wrap.add_argument("--out", required=True, metavar="DIR", help="Destination directory")
    p_wrap.add_argument("--sysroot", help="Sysroot path baked into wmos.specs (default: /opt/gcc/sysroot)")
    p_wrap.add_argument("--gcc", dest="default_gcc", help="Explicit default GNU GCC binary for C wrapper")
    p_wrap.add_argument("--gxx", dest="default_gxx", help="Explicit default GNU G++ binary for C++ wrapper")
    p_wrap.add_argument("--json", action="store_true", help="Emit JSON output")

    args = parser.parse_args(list(argv) if argv is not None else None)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.command == "specs":
        res = cmd_specs(args.arch, args.sysroot, pathlib.Path(args.out))
        if args.json:
            print(json.dumps(res, indent=2))
        else:
            print(f"Wrote {res['out']} ({res['bytes']} B) for {res['triple']} (sysroot={res['sysroot']})")
        return 0

    if args.command == "detect":
        rep = cmd_detect()
        if args.json:
            print(json.dumps(rep, indent=2))
        else:
            print(format_detect_human(rep))
        return 0

    if args.command == "compile":
        ok, rep = cmd_compile(
            arch=args.arch,
            sources=args.sources,
            output=pathlib.Path(args.out),
            sysroot=args.sysroot,
            specs_file=args.specs_file,
            opt=args.opt,
            std=args.std,
            lang=args.lang,
            compiler_override=args.compiler,
            extra_flags=args.extra_flag,
            check_isa=args.check_isa,
            verify=not args.no_verify,
            pthread=args.pthread,
        )
        if args.json:
            print(json.dumps(rep, indent=2))
        elif ok:
            print(
                f"Compiled {args.out} ({args.arch}, lang={rep['lang']}, std={rep['std']}, "
                f"pthread={rep['pthread']}, compiler={rep['compiler']})"
            )
        else:
            err_msg = rep.get("error") or rep.get("stderr") or "compilation failed"
            print(f"ERROR: {err_msg}", file=sys.stderr)
        return 0 if ok else 1

    if args.command == "verify-elf":
        ok, rep = cmd_verify_elf(
            pathlib.Path(args.file),
            expected_arch=args.arch,
            check_isa=args.check_isa,
            objdump_override=args.objdump,
        )
        if args.json:
            print(json.dumps(rep, indent=2))
        else:
            verdict = "PASS" if ok else "FAIL"
            print(
                f"{verdict} {rep['path']} arch={rep.get('arch')} type={rep.get('e_type')} "
                f"linking={rep.get('linking')} wx={rep.get('wx_hygiene_ok')} isa={rep.get('isa_check')}"
            )
            for e in rep.get("errors", []):  # type: ignore[union-attr]
                print(f"  ERROR: {e}", file=sys.stderr)
            for w in rep.get("warnings", []):  # type: ignore[union-attr]
                print(f"  WARN : {w}")
        return 0 if ok else 1

    if args.command == "emit-wrapper":
        res = cmd_emit_wrapper(
            arch=args.arch,
            out_dir=pathlib.Path(args.out),
            sysroot=args.sysroot,
            default_gcc=args.default_gcc,
            default_gxx=args.default_gxx,
        )
        if args.json:
            print(json.dumps(res, indent=2))
        else:
            print(f"Emitted {res['wrapper']} + {res['cxx_wrapper']} + {res['specs']} ({res['triple']})")
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
