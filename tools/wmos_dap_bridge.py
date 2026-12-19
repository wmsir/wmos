#!/usr/bin/env python3
"""
WMOS Cross-Platform Developer Toolchain — VS Code DAP <-> GDB RSP Bridge
(`tools/wmos_dap_bridge.py`).

Pure Python 3 standard-library Debug Adapter Protocol (DAP) bridge translating
Content-Length framed JSON-RPC DAP requests directly into authentic GDB Remote
Serial Protocol (RSP) packets matching `kernel/src/arch/gdbstub.rs` byte-for-byte:
  - `$?#3f`            Stop reason query (`S05` / SIGTRAP)
  - `$qSupported#37`   Feature negotiation (`PacketSize=4096;swbreak+;hwbreak+`)
  - `$qAttached#8f`    Attached status (`1`)
  - `$qC#b4`           Current thread query (`QC1`)
  - `$g#67` / `$G...`  x86_64 24-register file (164 bytes / 328 LE hex chars)
  - `$Z0,<addr>,1#..`  Insert software INT3 (`0xCC`) breakpoint
  - `$z0,<addr>,1#..`  Remove software INT3 (`0xCC`) breakpoint
  - `$m<addr>,<len>#..` Page-validated memory read (stack unwinding & memory view)
  - `$s#73`            Hardware single-step (`RFLAGS.TF` bit 8 -> `S05`)
  - `$c#63`            Continue execution (clears `RFLAGS.TF` -> `OK`)
  - `$D#44` / `$k#6b`  Detach / kill (restores all breakpoints -> `OK`)

CLI:
  python tools/wmos_dap_bridge.py serve --gdb-host 127.0.0.1 --gdb-port 1234
  python tools/wmos_dap_bridge.py --self-test
"""

from __future__ import annotations

import argparse
import base64
import dataclasses
import io
import json
import socket
import struct
import sys
import threading
from typing import Any, BinaryIO, Callable, Dict, List, Optional, Sequence, Tuple


# ---------------------------------------------------------------------------
# Constants Matching `kernel/src/arch/gdbstub.rs` Byte-for-Byte
# ---------------------------------------------------------------------------

MAX_SW_BREAKPOINTS = 16
INT3_OPCODE = 0xCC
EFLAGS_TF = 1 << 8
SIGTRAP = 5
MAX_MEM_READ_LEN = 2048
GDB_REGS_BYTE_LEN = 164
GDB_REGS_HEX_LEN = GDB_REGS_BYTE_LEN * 2  # 328 ASCII hex chars

KERNEL_CS_DEFAULT = 0x08
KERNEL_DS_DEFAULT = 0x10

# Authoritative x86_64 GDB `64bit-core.xml` register layout matching `GdbRegsX64`
# in `kernel/src/arch/gdbstub.rs`: (name, byte_width, scope_group).
X86_64_REG_SPEC: Tuple[Tuple[str, int, str], ...] = (
    ("rax", 8, "gpr"),
    ("rbx", 8, "gpr"),
    ("rcx", 8, "gpr"),
    ("rdx", 8, "gpr"),
    ("rsi", 8, "gpr"),
    ("rdi", 8, "gpr"),
    ("rbp", 8, "gpr"),
    ("rsp", 8, "gpr"),
    ("r8", 8, "gpr"),
    ("r9", 8, "gpr"),
    ("r10", 8, "gpr"),
    ("r11", 8, "gpr"),
    ("r12", 8, "gpr"),
    ("r13", 8, "gpr"),
    ("r14", 8, "gpr"),
    ("r15", 8, "gpr"),
    ("rip", 8, "gpr"),
    ("eflags", 4, "sys"),
    ("cs", 4, "sys"),
    ("ss", 4, "sys"),
    ("ds", 4, "sys"),
    ("es", 4, "sys"),
    ("fs", 4, "sys"),
    ("gs", 4, "sys"),
)

assert sum(width for _, width, _ in X86_64_REG_SPEC) == GDB_REGS_BYTE_LEN

EFLAGS_BITS: Tuple[Tuple[int, str], ...] = (
    (0, "CF"),
    (2, "PF"),
    (4, "AF"),
    (6, "ZF"),
    (7, "SF"),
    (8, "TF"),
    (9, "IF"),
    (10, "DF"),
    (11, "OF"),
)

SCOPE_REF_GPR = 1001
SCOPE_REF_SYS = 1002
SCOPE_REF_STACK = 1003

DEFAULT_BASE_ADDR = 0xFFFFFFFF80001000
DEFAULT_LINE_STRIDE = 4


# ---------------------------------------------------------------------------
# Pure GDB RSP Framing & x86_64 Register Codec
# ---------------------------------------------------------------------------

def rsp_checksum(data: bytes) -> int:
    """Computes standard GDB RSP modulo-256 checksum matching `gdbstub::rsp_checksum`."""
    return sum(data) & 0xFF


def encode_rsp_packet(payload: bytes) -> bytes:
    """Encodes payload into `$<payload>#<2-lowercase-hex-checksum>`."""
    csum = rsp_checksum(payload)
    return b"$" + payload + b"#" + f"{csum:02x}".encode("ascii")


def decode_rsp_packet(raw: bytes) -> Optional[Tuple[bytes, bool]]:
    """
    Decodes `[+...]$<payload>#<cc>` into `(payload, checksum_valid)`.
    Matches `kernel/src/arch/gdbstub.rs::decode_packet`.
    """
    idx = 0
    n = len(raw)
    while idx < n and raw[idx] == ord("+"):
        idx += 1
    if idx >= n or raw[idx] != ord("$"):
        return None
    body_start = idx + 1
    hash_idx = raw.find(b"#", body_start)
    if hash_idx < 0 or hash_idx + 2 >= n:
        return None
    csum_hex = raw[hash_idx + 1 : hash_idx + 3]
    try:
        expected = int(csum_hex.decode("ascii"), 16)
    except (UnicodeDecodeError, ValueError):
        return None
    payload = raw[body_start:hash_idx]
    return payload, (rsp_checksum(payload) == expected)


def format_hex_u64_minimal(val: int) -> str:
    """Formats unsigned 64-bit integer as lowercase minimal hex (no 0x prefix)."""
    if val < 0 or val > 0xFFFFFFFFFFFFFFFF:
        raise ValueError(f"Address out of u64 range: {val}")
    return f"{val:x}"


def parse_hex_addr(value: Any) -> int:
    """Parses a hex string (`0x...` or bare hex) or non-negative int into u64."""
    if isinstance(value, bool):
        raise ValueError("Boolean is not a valid address")
    if isinstance(value, int):
        addr = value
    elif isinstance(value, str):
        s = value.strip().lower()
        if not s:
            raise ValueError("Empty address string")
        addr = int(s, 16)
    else:
        raise ValueError(f"Unsupported address value: {value!r}")
    if addr < 0 or addr > 0xFFFFFFFFFFFFFFFF:
        raise ValueError(f"Address out of u64 range: {addr:#x}")
    return addr


def is_canonical_x64_addr(addr: int) -> bool:
    """Checks x86_64 48-bit canonical virtual address sign extension."""
    if addr < 0 or addr > 0xFFFFFFFFFFFFFFFF:
        return False
    top = addr >> 47
    return top == 0 or top == 0x1FFFF


def parse_stop_reply(payload: bytes) -> Tuple[str, int]:
    """Parses GDB stop reply (`S<xx>` or `T<xx>...`) into `(kind, signal_num)`."""
    if len(payload) >= 3 and payload[0:1] in (b"S", b"T"):
        try:
            sig = int(payload[1:3].decode("ascii"), 16)
            return chr(payload[0]), sig
        except (UnicodeDecodeError, ValueError):
            pass
    return "", 0


def format_eflags(eflags: int) -> str:
    """Formats eflags bitmask with active flag names."""
    active = [name for bit, name in EFLAGS_BITS if (eflags & (1 << bit)) != 0]
    suffix = " ".join(active) if active else "none"
    return f"0x{eflags:08x} [{suffix}]"


@dataclasses.dataclass
class GdbRegsX64:
    """Standard x86_64 GDB register file matching `kernel/src/arch/gdbstub.rs::GdbRegsX64`."""

    rax: int = 0
    rbx: int = 0
    rcx: int = 0
    rdx: int = 0
    rsi: int = 0
    rdi: int = 0
    rbp: int = 0
    rsp: int = 0
    r8: int = 0
    r9: int = 0
    r10: int = 0
    r11: int = 0
    r12: int = 0
    r13: int = 0
    r14: int = 0
    r15: int = 0
    rip: int = 0
    eflags: int = 0x00000002
    cs: int = KERNEL_CS_DEFAULT
    ss: int = KERNEL_DS_DEFAULT
    ds: int = KERNEL_DS_DEFAULT
    es: int = KERNEL_DS_DEFAULT
    fs: int = 0
    gs: int = 0

    def to_hex(self) -> bytes:
        """Serializes all 24 registers into 328 lowercase little-endian ASCII hex bytes."""
        buf = bytearray()
        for name, width, _ in X86_64_REG_SPEC:
            val = getattr(self, name)
            mask = (1 << (width * 8)) - 1
            buf.extend((val & mask).to_bytes(width, "little"))
        return buf.hex().encode("ascii")

    @classmethod
    def from_hex(cls, hex_bytes: bytes) -> "GdbRegsX64":
        """Parses 328 little-endian ASCII hex bytes into `GdbRegsX64`."""
        if len(hex_bytes) != GDB_REGS_HEX_LEN:
            raise ValueError(
                f"Expected {GDB_REGS_HEX_LEN} hex chars for x86_64 regs, got {len(hex_bytes)}"
            )
        raw = bytes.fromhex(hex_bytes.decode("ascii"))
        values: Dict[str, int] = {}
        offset = 0
        for name, width, _ in X86_64_REG_SPEC:
            values[name] = int.from_bytes(raw[offset : offset + width], "little")
            offset += width
        return cls(**values)


# ---------------------------------------------------------------------------
# GDB RSP TCP Client (Network Boundary)
# ---------------------------------------------------------------------------

class GdbRspError(RuntimeError):
    """Raised when a GDB RSP exchange fails at the transport or protocol layer."""


class GdbRspClient:
    """Synchronous TCP client speaking framed GDB RSP (`$<cmd>#<cc>` + `+`/`-` ACK)."""

    def __init__(self, host: str, port: int, timeout: float = 5.0) -> None:
        self.host = host
        self.port = port
        self.timeout = timeout
        self._sock: Optional[socket.socket] = None
        self._rx_buf = bytearray()

    @property
    def connected(self) -> bool:
        return self._sock is not None

    def connect(self) -> None:
        if self._sock is not None:
            return
        sock = socket.create_connection((self.host, self.port), timeout=self.timeout)
        sock.settimeout(self.timeout)
        try:
            sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        except OSError:
            pass
        self._sock = sock
        self._rx_buf.clear()

    def close(self) -> None:
        if self._sock is not None:
            try:
                self._sock.close()
            finally:
                self._sock = None
                self._rx_buf.clear()

    def _read_byte(self) -> int:
        if self._sock is None:
            raise GdbRspError("Not connected to GDB RSP target")
        while not self._rx_buf:
            chunk = self._sock.recv(4096)
            if not chunk:
                raise GdbRspError("GDB RSP target closed connection")
            self._rx_buf.extend(chunk)
        b = self._rx_buf[0]
        del self._rx_buf[0]
        return b

    def _read_framed_packet(self) -> Tuple[bytes, bool]:
        """Reads optional leading ACK bytes and one `$<payload>#<cc>` frame."""
        while True:
            b = self._read_byte()
            if b == ord("+"):
                continue
            if b == ord("-"):
                raise GdbRspError("Target returned NACK '-'")
            if b == ord("$"):
                break

        body = bytearray()
        while True:
            b = self._read_byte()
            if b == ord("#"):
                break
            body.append(b)
            if len(body) > 16384:
                raise GdbRspError("RSP packet exceeded safety limit")

        c1 = self._read_byte()
        c2 = self._read_byte()
        raw_frame = b"$" + bytes(body) + b"#" + bytes([c1, c2])
        decoded = decode_rsp_packet(raw_frame)
        if decoded is None:
            return bytes(body), False
        return decoded

    def exchange(self, payload: bytes, retries: int = 3) -> bytes:
        """Sends framed RSP packet, handles ACK/NACK retries, returns decoded payload."""
        if self._sock is None:
            raise GdbRspError("Not connected to GDB RSP target")
        wire = encode_rsp_packet(payload)
        last_err: Optional[Exception] = None
        for _ in range(retries):
            try:
                self._sock.sendall(wire)
                reply, csum_ok = self._read_framed_packet()
                if csum_ok:
                    self._sock.sendall(b"+")
                    return reply
                self._sock.sendall(b"-")
                last_err = GdbRspError("RSP reply checksum mismatch")
            except GdbRspError as exc:
                last_err = exc
        raise last_err or GdbRspError("RSP exchange failed")

    # High-level RSP command wrappers matching `kernel/src/arch/gdbstub.rs`

    def query_supported(self) -> str:
        return self.exchange(b"qSupported").decode("ascii", errors="replace")

    def query_attached(self) -> str:
        return self.exchange(b"qAttached").decode("ascii", errors="replace")

    def query_current_thread(self) -> int:
        resp = self.exchange(b"qC").decode("ascii", errors="replace")
        if resp.startswith("QC") and len(resp) > 2:
            try:
                return int(resp[2:], 16)
            except ValueError:
                pass
        return 1

    def query_stop_reason(self) -> bytes:
        return self.exchange(b"?")

    def read_registers(self) -> GdbRegsX64:
        resp = self.exchange(b"g")
        return GdbRegsX64.from_hex(resp)

    def write_registers(self, regs: GdbRegsX64) -> bool:
        return self.exchange(b"G" + regs.to_hex()) == b"OK"

    def read_memory(self, addr: int, length: int) -> Optional[bytes]:
        if length <= 0 or length > MAX_MEM_READ_LEN:
            raise ValueError(f"Invalid memory read length: {length}")
        cmd = f"m{format_hex_u64_minimal(addr)},{length:x}".encode("ascii")
        resp = self.exchange(cmd)
        if not resp or resp.startswith(b"E"):
            return None
        if len(resp) != length * 2:
            return None
        try:
            return bytes.fromhex(resp.decode("ascii"))
        except (UnicodeDecodeError, ValueError):
            return None

    def insert_sw_breakpoint(self, addr: int, kind: int = 1) -> Tuple[bool, str]:
        cmd = f"Z0,{format_hex_u64_minimal(addr)},{kind:x}".encode("ascii")
        resp = self.exchange(cmd).decode("ascii", errors="replace")
        return (resp == "OK"), resp

    def remove_sw_breakpoint(self, addr: int, kind: int = 1) -> Tuple[bool, str]:
        cmd = f"z0,{format_hex_u64_minimal(addr)},{kind:x}".encode("ascii")
        resp = self.exchange(cmd).decode("ascii", errors="replace")
        return (resp == "OK"), resp

    def single_step(self) -> bytes:
        return self.exchange(b"s")

    def continue_execution(self) -> bytes:
        return self.exchange(b"c")

    def detach(self, kill: bool = False) -> bool:
        resp = self.exchange(b"k" if kill else b"D")
        return resp == b"OK"


# ---------------------------------------------------------------------------
# Content-Length Framed JSON-RPC DAP Codec (Stream Boundary)
# ---------------------------------------------------------------------------

def read_dap_message(stream: BinaryIO) -> Optional[Dict[str, Any]]:
    """Reads one `Content-Length: N\\r\\n\\r\\n<json>` DAP message; returns None on EOF."""
    content_length: Optional[int] = None
    saw_header = False
    while True:
        line = stream.readline()
        if not line:
            if not saw_header:
                return None
            raise EOFError("Unexpected EOF while reading DAP headers")
        if line in (b"\r\n", b"\n"):
            if saw_header:
                break
            continue
        saw_header = True
        decoded = line.decode("ascii", errors="strict").strip()
        if ":" not in decoded:
            raise ValueError(f"Malformed DAP header line: {decoded!r}")
        key, val = decoded.split(":", 1)
        if key.strip().lower() == "content-length":
            content_length = int(val.strip())

    if content_length is None or content_length < 0:
        raise ValueError("Missing or invalid Content-Length header in DAP message")

    body = stream.read(content_length)
    if len(body) != content_length:
        raise EOFError(
            f"Truncated DAP body: expected {content_length} bytes, got {len(body)}"
        )
    obj = json.loads(body.decode("utf-8"))
    if not isinstance(obj, dict):
        raise ValueError("DAP message payload must be a JSON object")
    return obj


def encode_dap_message(msg: Dict[str, Any]) -> bytes:
    """Encodes a DAP JSON object with `Content-Length` framing."""
    body = json.dumps(msg, separators=(",", ":"), ensure_ascii=False).encode("utf-8")
    header = f"Content-Length: {len(body)}\r\n\r\n".encode("ascii")
    return header + body


def write_dap_message(stream: BinaryIO, msg: Dict[str, Any]) -> None:
    """Writes one framed DAP message and flushes."""
    stream.write(encode_dap_message(msg))
    stream.flush()


# ---------------------------------------------------------------------------
# DAP Session Engine (DAP <-> GDB RSP Translation)
# ---------------------------------------------------------------------------

@dataclasses.dataclass
class BreakpointRecord:
    bp_id: int
    addr: int
    line: int
    source_path: str
    verified: bool
    message: str = ""


class DapBridgeSession:
    """
    Stateful VS Code DAP session backed by a WMOS `gdbstub.rs` GDB RSP target.

    Dispatches DAP requests through an explicit handler registry and emits
    properly sequenced DAP responses and events over the configured output stream.
    """

    def __init__(
        self,
        in_stream: BinaryIO,
        out_stream: BinaryIO,
        default_gdb_host: str = "127.0.0.1",
        default_gdb_port: int = 1234,
        verbose: bool = False,
    ) -> None:
        self._in = in_stream
        self._out = out_stream
        self._default_host = default_gdb_host
        self._default_port = default_gdb_port
        self._verbose = verbose

        self._seq = 1
        self._running = True
        self._gdb: Optional[GdbRspClient] = None
        self._thread_id = 1
        self._supported_features = ""

        # Address/symbol resolution maps supplied by launch/attach arguments
        self._source_line_map: Dict[str, int] = {}
        self._addr_to_symbol: Dict[int, str] = {}
        self._addr_to_source: Dict[int, Tuple[str, int]] = {}
        self._base_address = DEFAULT_BASE_ADDR
        self._line_stride = DEFAULT_LINE_STRIDE

        # Breakpoint tracking: source_key -> {addr: BreakpointRecord}
        self._next_bp_id = 1
        self._source_breakpoints: Dict[str, Dict[int, BreakpointRecord]] = {}
        self._instr_breakpoints: Dict[int, BreakpointRecord] = {}
        self._last_frames: List[Dict[str, Any]] = []

        self._handlers: Dict[str, Callable[[Dict[str, Any]], Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]]] = {
            "initialize": self._on_initialize,
            "attach": self._on_attach_or_launch,
            "launch": self._on_attach_or_launch,
            "configurationDone": self._on_configuration_done,
            "setBreakpoints": self._on_set_breakpoints,
            "setInstructionBreakpoints": self._on_set_instruction_breakpoints,
            "threads": self._on_threads,
            "stackTrace": self._on_stack_trace,
            "scopes": self._on_scopes,
            "variables": self._on_variables,
            "readMemory": self._on_read_memory,
            "continue": self._on_continue,
            "next": self._on_step,
            "stepIn": self._on_step,
            "disconnect": self._on_disconnect,
        }

    def _next_seq(self) -> int:
        val = self._seq
        self._seq += 1
        return val

    def _send_response(
        self,
        request_seq: int,
        command: str,
        success: bool,
        body: Optional[Dict[str, Any]] = None,
        message: Optional[str] = None,
    ) -> None:
        resp: Dict[str, Any] = {
            "seq": self._next_seq(),
            "type": "response",
            "request_seq": request_seq,
            "success": success,
            "command": command,
        }
        if body is not None:
            resp["body"] = body
        if message is not None:
            resp["message"] = message
        write_dap_message(self._out, resp)

    def _send_event(self, event_name: str, body: Optional[Dict[str, Any]] = None) -> None:
        ev: Dict[str, Any] = {
            "seq": self._next_seq(),
            "type": "event",
            "event": event_name,
        }
        if body is not None:
            ev["body"] = body
        write_dap_message(self._out, ev)

    def _require_gdb(self) -> GdbRspClient:
        if self._gdb is None or not self._gdb.connected:
            raise GdbRspError("Target is not attached; call attach or launch first")
        return self._gdb

    def _load_debug_maps(self, args: Dict[str, Any]) -> None:
        if "baseAddress" in args:
            self._base_address = parse_hex_addr(args["baseAddress"])
        if "lineStride" in args and isinstance(args["lineStride"], int) and args["lineStride"] > 0:
            self._line_stride = args["lineStride"]

        line_map = args.get("sourceLineMap")
        if isinstance(line_map, dict):
            for key, raw_addr in line_map.items():
                addr = parse_hex_addr(raw_addr)
                norm_key = str(key)
                self._source_line_map[norm_key] = addr
                if ":" in norm_key:
                    src_part, line_part = norm_key.rsplit(":", 1)
                    if line_part.isdigit():
                        self._addr_to_source[addr] = (src_part, int(line_part))

        sym_map = args.get("symbolMap")
        if isinstance(sym_map, dict):
            for raw_addr, sym_name in sym_map.items():
                addr = parse_hex_addr(raw_addr)
                self._addr_to_symbol[addr] = str(sym_name)

    def _resolve_bp_address(self, source_path: str, source_name: str, bp: Dict[str, Any]) -> int:
        if "address" in bp and bp["address"] is not None:
            return parse_hex_addr(bp["address"])
        line = int(bp.get("line", 1))
        for candidate in (
            f"{source_path}:{line}",
            f"{source_name}:{line}",
            str(line),
        ):
            if candidate in self._source_line_map:
                return self._source_line_map[candidate]
        if line >= 0x1000:
            return line
        return self._base_address + max(0, line - 1) * self._line_stride

    # --- DAP Request Handlers ---

    def _on_initialize(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        _ = args
        capabilities = {
            "supportsConfigurationDoneRequest": True,
            "supportsInstructionBreakpoints": True,
            "supportsReadMemoryRequest": True,
            "supportsSteppingGranularity": False,
            "supportTerminateDebuggee": True,
            "supportsFunctionBreakpoints": False,
            "supportsEvaluateForHovers": False,
        }
        return capabilities, [("initialized", {})]

    def _on_attach_or_launch(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        host = str(args.get("gdbHost", args.get("host", self._default_host)))
        port = int(args.get("gdbPort", args.get("port", self._default_port)))
        timeout = float(args.get("timeout", 5.0))

        self._load_debug_maps(args)
        if self._gdb is not None:
            self._gdb.close()
        client = GdbRspClient(host, port, timeout=timeout)
        client.connect()
        self._gdb = client

        # Standard WMOS `gdbstub.rs` session handshake
        self._supported_features = client.query_supported()
        attached = client.query_attached()
        self._thread_id = client.query_current_thread()
        stop_raw = client.query_stop_reason()
        _, sig = parse_stop_reply(stop_raw)

        # Apply any breakpoints registered prior to attach
        for src_map in self._source_breakpoints.values():
            for rec in src_map.values():
                ok, reply = client.insert_sw_breakpoint(rec.addr, 1)
                rec.verified = ok
                rec.message = "" if ok else f"GDB Z0 rejected ({reply})"

        stop_reason = "entry" if sig == SIGTRAP else "pause"
        events: List[Tuple[str, Dict[str, Any]]] = [
            (
                "stopped",
                {
                    "reason": stop_reason,
                    "description": f"WMOS gdbstub halted (signal={sig}, attached={attached})",
                    "threadId": self._thread_id,
                    "allThreadsStopped": True,
                },
            )
        ]
        return {}, events

    def _on_configuration_done(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        _ = args
        return {}, []

    def _on_set_breakpoints(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        source = args.get("source") or {}
        source_path = str(source.get("path") or source.get("name") or "<unknown>")
        source_name = str(source.get("name") or source_path)

        raw_bps = args.get("breakpoints")
        if raw_bps is None and isinstance(args.get("lines"), list):
            raw_bps = [{"line": int(ln)} for ln in args["lines"]]
        if not isinstance(raw_bps, list):
            raw_bps = []

        desired: List[Tuple[int, int]] = []
        for entry in raw_bps:
            if not isinstance(entry, dict):
                continue
            line = int(entry.get("line", 0))
            addr = self._resolve_bp_address(source_path, source_name, entry)
            desired.append((line, addr))

        prev_map = self._source_breakpoints.get(source_path, {})
        desired_addrs = {addr for _, addr in desired}

        # Remove stale breakpoints for this source via `$z0,<addr>,1#..`
        for old_addr in list(prev_map.keys()):
            if old_addr not in desired_addrs:
                if self._gdb is not None and self._gdb.connected:
                    self._gdb.remove_sw_breakpoint(old_addr, 1)
                del prev_map[old_addr]

        new_map: Dict[int, BreakpointRecord] = {}
        dap_breakpoints: List[Dict[str, Any]] = []

        for line, addr in desired:
            if addr in prev_map:
                rec = prev_map[addr]
                rec.line = line
            else:
                bp_id = self._next_bp_id
                self._next_bp_id += 1
                if self._gdb is not None and self._gdb.connected:
                    ok, reply = self._gdb.insert_sw_breakpoint(addr, 1)
                    msg = "" if ok else f"GDB Z0 rejected ({reply})"
                else:
                    ok, msg = False, "Pending attach"
                rec = BreakpointRecord(
                    bp_id=bp_id,
                    addr=addr,
                    line=line,
                    source_path=source_path,
                    verified=ok,
                    message=msg,
                )
            new_map[addr] = rec
            item: Dict[str, Any] = {
                "id": rec.bp_id,
                "verified": rec.verified,
                "line": rec.line,
                "instructionReference": f"0x{rec.addr:016x}",
            }
            if rec.message:
                item["message"] = rec.message
            dap_breakpoints.append(item)

        self._source_breakpoints[source_path] = new_map
        return {"breakpoints": dap_breakpoints}, []

    def _on_set_instruction_breakpoints(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        gdb = self._require_gdb()
        raw_bps = args.get("breakpoints") or []
        desired_addrs: List[int] = []
        for entry in raw_bps:
            if isinstance(entry, dict) and "instructionReference" in entry:
                base = parse_hex_addr(entry["instructionReference"])
                off = int(entry.get("offset", 0))
                desired_addrs.append(base + off)

        desired_set = set(desired_addrs)
        for old_addr in list(self._instr_breakpoints.keys()):
            if old_addr not in desired_set:
                gdb.remove_sw_breakpoint(old_addr, 1)
                del self._instr_breakpoints[old_addr]

        result: List[Dict[str, Any]] = []
        for addr in desired_addrs:
            if addr not in self._instr_breakpoints:
                ok, reply = gdb.insert_sw_breakpoint(addr, 1)
                bp_id = self._next_bp_id
                self._next_bp_id += 1
                self._instr_breakpoints[addr] = BreakpointRecord(
                    bp_id=bp_id,
                    addr=addr,
                    line=0,
                    source_path="<instruction>",
                    verified=ok,
                    message="" if ok else f"GDB Z0 rejected ({reply})",
                )
            rec = self._instr_breakpoints[addr]
            item: Dict[str, Any] = {
                "id": rec.bp_id,
                "verified": rec.verified,
                "instructionReference": f"0x{rec.addr:016x}",
            }
            if rec.message:
                item["message"] = rec.message
            result.append(item)

        return {"breakpoints": result}, []

    def _on_threads(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        _ = args
        if self._gdb is not None and self._gdb.connected:
            self._thread_id = self._gdb.query_current_thread()
        return {
            "threads": [
                {
                    "id": self._thread_id,
                    "name": f"WMOS x86_64 CPU0 (tid={self._thread_id})",
                }
            ]
        }, []

    def _make_stack_frame(self, frame_id: int, pc: int) -> Dict[str, Any]:
        name = self._addr_to_symbol.get(pc, f"0x{pc:016x}")
        frame: Dict[str, Any] = {
            "id": frame_id,
            "name": name,
            "line": 0,
            "column": 1,
            "instructionPointerReference": f"0x{pc:016x}",
        }
        src_loc = self._addr_to_source.get(pc)
        if src_loc is not None:
            src_path, line = src_loc
            frame["source"] = {"name": src_path.rsplit("/", 1)[-1], "path": src_path}
            frame["line"] = line
        return frame

    def _on_stack_trace(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        gdb = self._require_gdb()
        start_frame = max(0, int(args.get("startFrame", 0)))
        levels = int(args.get("levels", 16))
        if levels <= 0:
            levels = 16

        regs = gdb.read_registers()
        frames: List[Dict[str, Any]] = [self._make_stack_frame(0, regs.rip)]

        # Unwind RBP frame pointer chain using GDB RSP `$m<rbp>,10#..`
        fp = regs.rbp
        seen_fps = {0}
        while (
            len(frames) < start_frame + levels
            and fp >= 0x1000
            and (fp & 0x7) == 0
            and is_canonical_x64_addr(fp)
            and fp not in seen_fps
        ):
            seen_fps.add(fp)
            raw = gdb.read_memory(fp, 16)
            if raw is None or len(raw) != 16:
                break
            saved_rbp, ret_rip = struct.unpack("<QQ", raw)
            if ret_rip < 0x1000 or not is_canonical_x64_addr(ret_rip):
                break
            frames.append(self._make_stack_frame(len(frames), ret_rip))
            fp = saved_rbp

        self._last_frames = frames
        sliced = frames[start_frame : start_frame + levels]
        return {"stackFrames": sliced, "totalFrames": len(frames)}, []

    def _on_scopes(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        _ = args.get("frameId", 0)
        return {
            "scopes": [
                {
                    "name": "Registers (x86_64 GPR)",
                    "presentationHint": "registers",
                    "variablesReference": SCOPE_REF_GPR,
                    "expensive": False,
                },
                {
                    "name": "Segments & Flags",
                    "presentationHint": "registers",
                    "variablesReference": SCOPE_REF_SYS,
                    "expensive": False,
                },
                {
                    "name": "Stack Memory (RSP)",
                    "variablesReference": SCOPE_REF_STACK,
                    "expensive": True,
                },
            ]
        }, []

    def _on_variables(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        gdb = self._require_gdb()
        var_ref = int(args.get("variablesReference", 0))
        regs = gdb.read_registers()
        variables: List[Dict[str, Any]] = []

        if var_ref == SCOPE_REF_GPR:
            for name, width, group in X86_64_REG_SPEC:
                if group != "gpr":
                    continue
                val = getattr(regs, name)
                entry: Dict[str, Any] = {
                    "name": name,
                    "value": f"0x{val:016x}",
                    "type": "uint64_t",
                    "variablesReference": 0,
                }
                if name in ("rip", "rsp", "rbp"):
                    entry["memoryReference"] = f"0x{val:016x}"
                variables.append(entry)
        elif var_ref == SCOPE_REF_SYS:
            for name, width, group in X86_64_REG_SPEC:
                if group != "sys":
                    continue
                val = getattr(regs, name)
                formatted = format_eflags(val) if name == "eflags" else f"0x{val:08x}"
                variables.append(
                    {
                        "name": name,
                        "value": formatted,
                        "type": "uint32_t",
                        "variablesReference": 0,
                    }
                )
        elif var_ref == SCOPE_REF_STACK:
            raw = gdb.read_memory(regs.rsp, 32) if regs.rsp >= 0x1000 else None
            if raw is not None and len(raw) == 32:
                for slot in range(4):
                    qword = struct.unpack_from("<Q", raw, slot * 8)[0]
                    slot_addr = regs.rsp + slot * 8
                    variables.append(
                        {
                            "name": f"[rsp+0x{slot * 8:02x}]",
                            "value": f"0x{qword:016x}",
                            "type": "uint64_t",
                            "memoryReference": f"0x{slot_addr:016x}",
                            "variablesReference": 0,
                        }
                    )

        return {"variables": variables}, []

    def _on_read_memory(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        gdb = self._require_gdb()
        base = parse_hex_addr(args["memoryReference"])
        offset = int(args.get("offset", 0))
        count = int(args.get("count", 0))
        addr = base + offset
        if count <= 0:
            return {"address": f"0x{addr:016x}", "data": ""}, []
        read_len = min(count, MAX_MEM_READ_LEN)
        data = gdb.read_memory(addr, read_len)
        if data is None:
            return {
                "address": f"0x{addr:016x}",
                "unreadableBytes": read_len,
                "data": "",
            }, []
        return {
            "address": f"0x{addr:016x}",
            "unreadableBytes": 0,
            "data": base64.b64encode(data).decode("ascii"),
        }, []

    def _on_continue(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        _ = args
        gdb = self._require_gdb()
        reply = gdb.continue_execution()
        events: List[Tuple[str, Dict[str, Any]]] = [
            (
                "continued",
                {"threadId": self._thread_id, "allThreadsContinued": True},
            )
        ]
        kind, sig = parse_stop_reply(reply)
        if kind in ("S", "T"):
            events.append(
                (
                    "stopped",
                    {
                        "reason": "breakpoint" if sig == SIGTRAP else "exception",
                        "threadId": self._thread_id,
                        "allThreadsStopped": True,
                    },
                )
            )
        elif reply != b"OK":
            raise GdbRspError(f"Unexpected reply to continue 'c': {reply!r}")
        return {"allThreadsContinued": True}, events

    def _on_step(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        _ = args
        gdb = self._require_gdb()
        reply = gdb.single_step()
        kind, sig = parse_stop_reply(reply)
        if kind not in ("S", "T"):
            raise GdbRspError(f"Unexpected reply to single-step 's': {reply!r}")
        return {}, [
            (
                "stopped",
                {
                    "reason": "step",
                    "description": f"Single-step completed (signal={sig})",
                    "threadId": self._thread_id,
                    "allThreadsStopped": True,
                },
            )
        ]

    def _on_disconnect(
        self, args: Dict[str, Any]
    ) -> Tuple[Dict[str, Any], List[Tuple[str, Dict[str, Any]]]]:
        terminate = bool(args.get("terminateDebuggee", False))
        if self._gdb is not None and self._gdb.connected:
            try:
                self._gdb.detach(kill=terminate)
            finally:
                self._gdb.close()
        self._source_breakpoints.clear()
        self._instr_breakpoints.clear()
        self._running = False
        return {}, [("terminated", {})]

    def handle_message(self, msg: Dict[str, Any]) -> None:
        if msg.get("type") != "request":
            return
        req_seq = int(msg.get("seq", 0))
        command = str(msg.get("command", ""))
        arguments = msg.get("arguments")
        if not isinstance(arguments, dict):
            arguments = {}

        if self._verbose:
            sys.stderr.write(f"[wmos-dap] <- seq={req_seq} cmd={command}\n")
            sys.stderr.flush()

        handler = self._handlers.get(command)
        if handler is None:
            self._send_response(
                req_seq,
                command,
                success=False,
                message=f"Unsupported DAP request: {command}",
            )
            return

        try:
            body, events = handler(arguments)
            self._send_response(req_seq, command, success=True, body=body)
            for ev_name, ev_body in events:
                self._send_event(ev_name, ev_body)
        except Exception as exc:
            self._send_response(req_seq, command, success=False, message=str(exc))

    def serve_forever(self) -> None:
        """Runs the blocking Content-Length DAP message loop until disconnect or EOF."""
        while self._running:
            msg = read_dap_message(self._in)
            if msg is None:
                break
            self.handle_message(msg)
        if self._gdb is not None:
            self._gdb.close()


# ---------------------------------------------------------------------------
# In-Process Mock WMOS `arch/gdbstub.rs` TCP Server (For Self-Test & CI)
# ---------------------------------------------------------------------------

class MockWmosGdbStub:
    """
    Faithful Python mirror of `kernel/src/arch/gdbstub.rs::GdbStub`.
    Implements exact packet responses, `INT3` (0xCC) memory patching, `RFLAGS.TF`
    single-step handling, and wire packet recording for deterministic verification.
    """

    def __init__(self) -> None:
        self.regs = GdbRegsX64()
        self.memory: Dict[int, int] = {}
        self.breakpoints: Dict[int, Tuple[int, int]] = {}  # addr -> (orig_byte, kind)
        self.stop_signal = SIGTRAP
        self.run_state = "Halted"
        self.received_packets: List[bytes] = []

    def map_bytes(self, base_addr: int, data: bytes) -> None:
        for i, byte in enumerate(data):
            self.memory[base_addr + i] = byte

    def read_byte(self, addr: int) -> Optional[int]:
        if addr < 0x1000 or not is_canonical_x64_addr(addr):
            return None
        return self.memory.get(addr)

    def write_byte(self, addr: int, val: int) -> bool:
        if addr < 0x1000 or not is_canonical_x64_addr(addr) or addr not in self.memory:
            return False
        self.memory[addr] = val & 0xFF
        return True

    def handle_packet(self, cmd: bytes) -> bytes:
        if not cmd:
            return b""
        if cmd == b"?":
            return f"S{self.stop_signal:02x}".encode("ascii")
        if cmd == b"qSupported" or cmd.startswith(b"qSupported:"):
            return b"PacketSize=4096;swbreak+;hwbreak+"
        if cmd == b"qAttached" or cmd.startswith(b"qAttached:"):
            return b"1"
        if cmd == b"qC":
            return b"QC1"
        if cmd == b"g":
            return self.regs.to_hex()
        if cmd.startswith(b"G"):
            try:
                self.regs = GdbRegsX64.from_hex(cmd[1:])
                return b"OK"
            except ValueError:
                return b"E22"
        if cmd.startswith(b"m"):
            return self._handle_mem_read(cmd[1:])
        if cmd.startswith(b"M"):
            return self._handle_mem_write(cmd[1:])
        if cmd.startswith(b"Z0,"):
            return self._handle_bp_insert(cmd[3:])
        if cmd.startswith(b"z0,"):
            return self._handle_bp_remove(cmd[3:])
        if cmd.startswith(b"c"):
            if len(cmd) > 1:
                try:
                    self.regs.rip = int(cmd[1:].decode("ascii"), 16)
                except ValueError:
                    return b"E22"
            self.regs.eflags &= ~EFLAGS_TF
            self.run_state = "Continue"
            return b"OK"
        if cmd.startswith(b"s"):
            if len(cmd) > 1:
                try:
                    self.regs.rip = int(cmd[1:].decode("ascii"), 16)
                except ValueError:
                    return b"E22"
            else:
                self.regs.rip = (self.regs.rip + 4) & 0xFFFFFFFFFFFFFFFF
            self.regs.eflags |= EFLAGS_TF
            self.stop_signal = SIGTRAP
            self.run_state = "SingleStep"
            return f"S{SIGTRAP:02x}".encode("ascii")
        if cmd in (b"k", b"D") or cmd.startswith(b"D;"):
            for addr, (orig, _) in list(self.breakpoints.items()):
                self.write_byte(addr, orig)
            self.breakpoints.clear()
            self.regs.eflags &= ~EFLAGS_TF
            self.run_state = "Detached"
            return b"OK"
        if cmd.startswith(b"H"):
            return b"OK"
        return b""

    def _parse_bp_args(self, raw: bytes) -> Optional[Tuple[int, int]]:
        try:
            text = raw.decode("ascii")
            addr_s, kind_s = text.split(",", 1)
            kind_s = kind_s.split(";", 1)[0]
            addr = int(addr_s, 16)
            kind = int(kind_s, 16)
            if kind < 0 or kind > 0xFF:
                return None
            return addr, kind
        except (UnicodeDecodeError, ValueError):
            return None

    def _handle_bp_insert(self, raw: bytes) -> bytes:
        parsed = self._parse_bp_args(raw)
        if parsed is None:
            return b"E22"
        addr, kind = parsed
        if addr in self.breakpoints:
            return b"OK"
        if len(self.breakpoints) >= MAX_SW_BREAKPOINTS:
            return b"E28"
        orig = self.read_byte(addr)
        if orig is None or not self.write_byte(addr, INT3_OPCODE):
            return b"E14"
        self.breakpoints[addr] = (orig, kind)
        return b"OK"

    def _handle_bp_remove(self, raw: bytes) -> bytes:
        parsed = self._parse_bp_args(raw)
        if parsed is None:
            return b"E22"
        addr, _ = parsed
        entry = self.breakpoints.get(addr)
        if entry is None:
            return b"E02"
        orig, _ = entry
        if not self.write_byte(addr, orig):
            return b"E14"
        del self.breakpoints[addr]
        return b"OK"

    def _handle_mem_read(self, raw: bytes) -> bytes:
        try:
            addr_s, len_s = raw.decode("ascii").split(",", 1)
            addr = int(addr_s, 16)
            length = int(len_s, 16)
        except (UnicodeDecodeError, ValueError):
            return b"E22"
        if length < 0 or length > MAX_MEM_READ_LEN:
            return b"E22"
        if length == 0:
            return b""
        out = bytearray()
        for off in range(length):
            val = self.read_byte(addr + off)
            if val is None:
                return b"E14"
            out.append(val)
        return out.hex().encode("ascii")

    def _handle_mem_write(self, raw: bytes) -> bytes:
        try:
            header, hex_data = raw.decode("ascii").split(":", 1)
            addr_s, len_s = header.split(",", 1)
            addr = int(addr_s, 16)
            length = int(len_s, 16)
        except (UnicodeDecodeError, ValueError):
            return b"E22"
        if length < 0 or length > MAX_MEM_READ_LEN or len(hex_data) != length * 2:
            return b"E22"
        try:
            data = bytes.fromhex(hex_data)
        except ValueError:
            return b"E22"
        for off in range(length):
            if self.read_byte(addr + off) is None:
                return b"E14"
        for off, b in enumerate(data):
            if not self.write_byte(addr + off, b):
                return b"E14"
        return b"OK"


class MockWmosGdbTcpServer:
    """In-process TCP server exposing `MockWmosGdbStub` on `127.0.0.1:<ephemeral>`."""

    def __init__(self, stub: MockWmosGdbStub) -> None:
        self.stub = stub
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        self._srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._srv.bind(("127.0.0.1", 0))
        self._srv.listen(2)
        self._srv.settimeout(0.1)
        self.host, self.port = self._srv.getsockname()
        self._thread = threading.Thread(target=self._serve_loop, daemon=True)

    def start(self) -> None:
        self._thread.start()

    def stop(self) -> None:
        self._stop.set()
        self._thread.join(timeout=2.0)
        self._srv.close()

    def _serve_loop(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                conn.settimeout(0.2)
                self._handle_connection(conn)

    def _handle_connection(self, conn: socket.socket) -> None:
        buf = bytearray()
        while not self._stop.is_set():
            try:
                chunk = conn.recv(4096)
            except socket.timeout:
                continue
            except OSError:
                break
            if not chunk:
                break
            buf.extend(chunk)
            while buf:
                if buf[0] == ord("+"):
                    del buf[0]
                    continue
                if buf[0] == 0x03:
                    del buf[0]
                    self.stub.stop_signal = SIGTRAP
                    self.stub.run_state = "Halted"
                    conn.sendall(encode_rsp_packet(f"S{SIGTRAP:02x}".encode("ascii")))
                    continue
                dollar = buf.find(b"$")
                if dollar < 0:
                    buf.clear()
                    break
                if dollar > 0:
                    del buf[:dollar]
                hash_idx = buf.find(b"#", 1)
                if hash_idx < 0 or hash_idx + 2 >= len(buf):
                    break
                frame = bytes(buf[: hash_idx + 3])
                del buf[: hash_idx + 3]
                decoded = decode_rsp_packet(frame)
                if decoded is not None and decoded[1]:
                    self.stub.received_packets.append(frame)
                    conn.sendall(b"+")
                    resp = self.stub.handle_packet(decoded[0])
                    conn.sendall(encode_rsp_packet(resp))
                else:
                    conn.sendall(b"-")


# ---------------------------------------------------------------------------
# End-to-End Self-Test Suite (`--self-test`)
# ---------------------------------------------------------------------------

def _send_and_collect(
    session: DapBridgeSession,
    out_buf: io.BytesIO,
    req_seq: int,
    command: str,
    arguments: Optional[Dict[str, Any]] = None,
) -> Tuple[Dict[str, Any], List[Dict[str, Any]]]:
    """Drives one framed DAP request through `session` and parses response + events."""
    req: Dict[str, Any] = {"seq": req_seq, "type": "request", "command": command}
    if arguments is not None:
        req["arguments"] = arguments
    framed_in = encode_dap_message(req)
    parsed_req = read_dap_message(io.BytesIO(framed_in))
    assert parsed_req is not None

    start_pos = out_buf.tell()
    session.handle_message(parsed_req)
    raw_out = out_buf.getvalue()[start_pos:]

    reader = io.BytesIO(raw_out)
    messages: List[Dict[str, Any]] = []
    while True:
        m = read_dap_message(reader)
        if m is None:
            break
        messages.append(m)

    responses = [m for m in messages if m.get("type") == "response"]
    events = [m for m in messages if m.get("type") == "event"]
    assert len(responses) == 1, f"Expected 1 DAP response for {command}, got {responses}"
    return responses[0], events


def run_self_test() -> bool:
    # 1. Exact RSP packet framing & checksum checks matching `gdbstub.rs:900-918`
    assert encode_rsp_packet(b"?") == b"$?#3f"
    assert encode_rsp_packet(b"g") == b"$g#67"
    assert encode_rsp_packet(b"s") == b"$s#73"
    assert encode_rsp_packet(b"c") == b"$c#63"
    assert encode_rsp_packet(b"D") == b"$D#44"
    assert decode_rsp_packet(b"+$qSupported#37") == (b"qSupported", True)
    assert decode_rsp_packet(b"$?#00") == (b"?", False)
    assert decode_rsp_packet(b"$?#zz") is None

    # 2. Populate in-process mock WMOS gdbstub matching `gdbstub.rs` registers & memory
    stub = MockWmosGdbStub()
    code_addr_1 = 0xFFFFFFFF80001234
    code_addr_2 = 0xFFFFFFFF80001240
    caller_rip = 0xFFFFFFFF80002010
    stack_rsp = 0xFFFFFFFF80010000
    frame_rbp = 0xFFFFFFFF80010020

    stub.regs = GdbRegsX64(
        rax=0x1122334455667788,
        rbx=0xAABBCCDDEEFF0011,
        rcx=0x0000000000000042,
        rdx=0x00000000DEADBEEF,
        rsi=0x0000000000000100,
        rdi=0x0000000000000200,
        rbp=frame_rbp,
        rsp=stack_rsp,
        r8=0x8888888888888888,
        r9=0x9999999999999999,
        r10=0x1010101010101010,
        r11=0x1111111111111111,
        r12=0x1212121212121212,
        r13=0x1313131313131313,
        r14=0x1414141414141414,
        r15=0x1515151515151515,
        rip=code_addr_1,
        eflags=0x00000202,
        cs=0x08,
        ss=0x10,
        ds=0x10,
        es=0x10,
        fs=0x00,
        gs=0x00,
    )
    assert stub.regs.to_hex()[:16] == b"8877665544332211"
    assert len(stub.regs.to_hex()) == GDB_REGS_HEX_LEN

    # Map executable code pages and a 2-frame x86_64 call stack
    stub.map_bytes(code_addr_1, bytes([0x90, 0x55, 0x48, 0x89, 0xE5, 0xC3]))
    stub.map_bytes(code_addr_2, bytes([0x48, 0x31, 0xC0, 0xC3]))
    stub.map_bytes(
        stack_rsp,
        struct.pack("<QQQQ", 0xCAFEBABE00000001, 0xCAFEBABE00000002, 0x1234, 0x5678),
    )
    # RBP frame points to (saved_rbp=0, return_rip=caller_rip)
    stub.map_bytes(frame_rbp, struct.pack("<QQ", 0, caller_rip))

    server = MockWmosGdbTcpServer(stub)
    server.start()
    try:
        out_buf = io.BytesIO()
        session = DapBridgeSession(
            in_stream=io.BytesIO(),
            out_stream=out_buf,
            default_gdb_host=server.host,
            default_gdb_port=server.port,
        )

        # (a) initialize
        resp, evs = _send_and_collect(session, out_buf, 1, "initialize", {"adapterID": "wmos"})
        assert resp["success"] is True
        assert resp["body"]["supportsConfigurationDoneRequest"] is True
        assert any(e["event"] == "initialized" for e in evs)

        # (b) attach
        resp, evs = _send_and_collect(
            session,
            out_buf,
            2,
            "attach",
            {
                "gdbHost": server.host,
                "gdbPort": server.port,
                "sourceLineMap": {
                    "kernel/src/main.rs:100": f"0x{code_addr_1:x}",
                    "kernel/src/main.rs:104": f"0x{code_addr_2:x}",
                },
                "symbolMap": {
                    f"0x{code_addr_1:x}": "kmain",
                    f"0x{caller_rip:x}": "_start",
                },
            },
        )
        assert resp["success"] is True
        assert any(e["event"] == "stopped" and e["body"]["threadId"] == 1 for e in evs)
        assert b"$?#3f" in stub.received_packets

        # (c) setBreakpoints -> Z0 patches real 0xCC bytes
        resp, _ = _send_and_collect(
            session,
            out_buf,
            3,
            "setBreakpoints",
            {
                "source": {"name": "main.rs", "path": "kernel/src/main.rs"},
                "breakpoints": [{"line": 100}, {"line": 104}],
            },
        )
        assert resp["success"] is True
        bps = resp["body"]["breakpoints"]
        assert len(bps) == 2 and all(bp["verified"] for bp in bps)
        assert stub.memory[code_addr_1] == INT3_OPCODE
        assert stub.memory[code_addr_2] == INT3_OPCODE
        expected_z0_1 = encode_rsp_packet(f"Z0,{code_addr_1:x},1".encode("ascii"))
        expected_z0_2 = encode_rsp_packet(f"Z0,{code_addr_2:x},1".encode("ascii"))
        assert expected_z0_1 in stub.received_packets
        assert expected_z0_2 in stub.received_packets

        # Update breakpoints to remove line 104 -> z0 restores original opcode 0x48
        resp, _ = _send_and_collect(
            session,
            out_buf,
            4,
            "setBreakpoints",
            {
                "source": {"name": "main.rs", "path": "kernel/src/main.rs"},
                "breakpoints": [{"line": 100}],
            },
        )
        assert resp["success"] is True
        assert len(resp["body"]["breakpoints"]) == 1
        assert stub.memory[code_addr_2] == 0x48
        assert stub.memory[code_addr_1] == INT3_OPCODE
        expected_z0_rem = encode_rsp_packet(f"z0,{code_addr_2:x},1".encode("ascii"))
        assert expected_z0_rem in stub.received_packets

        # (d) configurationDone + threads
        resp, _ = _send_and_collect(session, out_buf, 5, "configurationDone")
        assert resp["success"] is True
        resp, _ = _send_and_collect(session, out_buf, 6, "threads")
        assert resp["success"] is True
        assert resp["body"]["threads"][0]["id"] == 1

        # (e) stackTrace -> verifies `$g#67` + `$m<rbp>,10#..` frame unwinding
        resp, _ = _send_and_collect(session, out_buf, 7, "stackTrace", {"threadId": 1})
        assert resp["success"] is True
        frames = resp["body"]["stackFrames"]
        assert len(frames) == 2
        assert frames[0]["name"] == "kmain"
        assert frames[0]["instructionPointerReference"] == f"0x{code_addr_1:016x}"
        assert frames[1]["name"] == "_start"
        assert frames[1]["instructionPointerReference"] == f"0x{caller_rip:016x}"
        assert b"$g#67" in stub.received_packets
        expected_mem_fp = encode_rsp_packet(f"m{frame_rbp:x},10".encode("ascii"))
        assert expected_mem_fp in stub.received_packets

        # (f) scopes + variables -> verifies exact 24 x86_64 register values + stack read
        resp, _ = _send_and_collect(session, out_buf, 8, "scopes", {"frameId": 0})
        assert resp["success"] is True
        assert len(resp["body"]["scopes"]) == 3

        resp, _ = _send_and_collect(
            session, out_buf, 9, "variables", {"variablesReference": SCOPE_REF_GPR}
        )
        assert resp["success"] is True
        gpr_map = {v["name"]: v["value"] for v in resp["body"]["variables"]}
        assert len(gpr_map) == 17
        assert gpr_map["rax"] == "0x1122334455667788"
        assert gpr_map["rbx"] == "0xaabbccddeeff0011"
        assert gpr_map["rip"] == f"0x{code_addr_1:016x}"
        assert gpr_map["rsp"] == f"0x{stack_rsp:016x}"

        resp, _ = _send_and_collect(
            session, out_buf, 10, "variables", {"variablesReference": SCOPE_REF_SYS}
        )
        assert resp["success"] is True
        sys_map = {v["name"]: v["value"] for v in resp["body"]["variables"]}
        assert len(sys_map) == 7
        assert sys_map["eflags"].startswith("0x00000202")
        assert "IF" in sys_map["eflags"]
        assert sys_map["cs"] == "0x00000008"

        resp, _ = _send_and_collect(
            session, out_buf, 11, "variables", {"variablesReference": SCOPE_REF_STACK}
        )
        assert resp["success"] is True
        stack_vars = {v["name"]: v["value"] for v in resp["body"]["variables"]}
        assert stack_vars["[rsp+0x00]"] == "0xcafebabe00000001"
        assert stack_vars["[rsp+0x08]"] == "0xcafebabe00000002"

        # (g) next -> verifies `$s#73` sets RFLAGS.TF and emits stopped(reason="step")
        resp, evs = _send_and_collect(session, out_buf, 12, "next", {"threadId": 1})
        assert resp["success"] is True
        assert b"$s#73" in stub.received_packets
        assert (stub.regs.eflags & EFLAGS_TF) != 0
        assert stub.regs.rip == code_addr_1 + 4
        assert any(e["event"] == "stopped" and e["body"]["reason"] == "step" for e in evs)

        # (h) continue -> verifies `$c#63` clears RFLAGS.TF and emits continued
        resp, evs = _send_and_collect(session, out_buf, 13, "continue", {"threadId": 1})
        assert resp["success"] is True
        assert resp["body"]["allThreadsContinued"] is True
        assert b"$c#63" in stub.received_packets
        assert (stub.regs.eflags & EFLAGS_TF) == 0
        assert stub.run_state == "Continue"
        assert any(e["event"] == "continued" for e in evs)

        # (i) disconnect -> verifies `$D#44` detaches & restores remaining breakpoint byte 0x90
        resp, evs = _send_and_collect(session, out_buf, 14, "disconnect", {})
        assert resp["success"] is True
        assert b"$D#44" in stub.received_packets
        assert stub.run_state == "Detached"
        assert stub.memory[code_addr_1] == 0x90
        assert any(e["event"] == "terminated" for e in evs)
    finally:
        server.stop()

    print(
        f"WMOS_DAP_BRIDGE_SELFTEST_PASS "
        f"packets={len(stub.received_packets)} regs=24 frames=2 bp_restore=ok"
    )
    return True


# ---------------------------------------------------------------------------
# CLI Entrypoint
# ---------------------------------------------------------------------------

def build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="wmos_dap_bridge.py",
        description="VS Code DAP <-> WMOS kernel/src/arch/gdbstub.rs GDB RSP bridge",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run in-process mock WMOS gdbstub + full DAP session self-test",
    )
    sub = parser.add_subparsers(dest="subcommand")
    p_serve = sub.add_parser("serve", help="Run Content-Length framed DAP adapter on stdio")
    p_serve.add_argument("--gdb-host", default="127.0.0.1", help="GDB RSP target host")
    p_serve.add_argument("--gdb-port", type=int, default=1234, help="GDB RSP target TCP port")
    p_serve.add_argument("--verbose", action="store_true", help="Log DAP requests to stderr")
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_arg_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        return 0 if run_self_test() else 1

    if args.subcommand == "serve":
        session = DapBridgeSession(
            in_stream=sys.stdin.buffer,
            out_stream=sys.stdout.buffer,
            default_gdb_host=args.gdb_host,
            default_gdb_port=args.gdb_port,
            verbose=args.verbose,
        )
        session.serve_forever()
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
