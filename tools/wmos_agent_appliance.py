#!/usr/bin/env python3
"""
WMOS AI Agent Security Sandbox Appliance OS — Host Control-Plane CLI & JSON-RPC/MCP Gateway.

Standard-library-only Python 3 companion mirroring `kernel/src/sandbox/agent_os.rs`:
  - Capability-scoped agent session lifecycle & quarantine
  - Local pure-integer INT8 risk & tool-intent classifier (Q8 fixed-point, zero cloud calls)
  - Deterministic SHA-256 verified workspace snapshot & atomic byte-for-byte rollback
  - Tamper-evident SHA-256 hash-chained audit log
  - JSON-RPC 2.0 / MCP-style tool-call gateway (`tools/list`, `tools/call`, direct methods)
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import json
import os
import struct
import sys
import tempfile
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

AGENT_CAP_INFER: int = 1 << 0
AGENT_CAP_FS_READ: int = 1 << 1
AGENT_CAP_FS_WRITE: int = 1 << 2
AGENT_CAP_NET_ALLOWLIST: int = 1 << 3
AGENT_CAP_EXEC_SANDBOX: int = 1 << 4
AGENT_CAP_SNAPSHOT: int = 1 << 5
AGENT_CAP_DEFAULT: int = AGENT_CAP_INFER | AGENT_CAP_FS_READ | AGENT_CAP_SNAPSHOT
AGENT_CAP_ALL: int = (
    AGENT_CAP_INFER
    | AGENT_CAP_FS_READ
    | AGENT_CAP_FS_WRITE
    | AGENT_CAP_NET_ALLOWLIST
    | AGENT_CAP_EXEC_SANDBOX
    | AGENT_CAP_SNAPSHOT
)

RISK_REVIEW_THRESHOLD_Q8: int = 128
RISK_BLOCK_THRESHOLD_Q8: int = 256
GENESIS_AUDIT_HASH_BYTES: bytes = b"\x00" * 32
GENESIS_AUDIT_HASH_HEX: str = GENESIS_AUDIT_HASH_BYTES.hex()

CHECKPOINT_DOMAIN_TAG: bytes = b"WMOS-AGENT-CKPT-V1\x00"
AUDIT_DOMAIN_TAG: bytes = b"WMOS-AGENT-AUDIT-V1\x00"

CAP_NAME_MAP: Dict[str, int] = {
    "AGENT_CAP_INFER": AGENT_CAP_INFER,
    "INFER": AGENT_CAP_INFER,
    "AGENT_CAP_FS_READ": AGENT_CAP_FS_READ,
    "FS_READ": AGENT_CAP_FS_READ,
    "READ": AGENT_CAP_FS_READ,
    "AGENT_CAP_FS_WRITE": AGENT_CAP_FS_WRITE,
    "FS_WRITE": AGENT_CAP_FS_WRITE,
    "WRITE": AGENT_CAP_FS_WRITE,
    "AGENT_CAP_NET_ALLOWLIST": AGENT_CAP_NET_ALLOWLIST,
    "NET_ALLOWLIST": AGENT_CAP_NET_ALLOWLIST,
    "NET": AGENT_CAP_NET_ALLOWLIST,
    "AGENT_CAP_EXEC_SANDBOX": AGENT_CAP_EXEC_SANDBOX,
    "EXEC_SANDBOX": AGENT_CAP_EXEC_SANDBOX,
    "EXEC": AGENT_CAP_EXEC_SANDBOX,
    "AGENT_CAP_SNAPSHOT": AGENT_CAP_SNAPSHOT,
    "SNAPSHOT": AGENT_CAP_SNAPSHOT,
    "SNAP": AGENT_CAP_SNAPSHOT,
    "AGENT_CAP_DEFAULT": AGENT_CAP_DEFAULT,
    "DEFAULT": AGENT_CAP_DEFAULT,
    "AGENT_CAP_ALL": AGENT_CAP_ALL,
    "ALL": AGENT_CAP_ALL,
}

FEATURE_NAMES: Tuple[str, ...] = (
    "destructive_boot_target",
    "destructive_system_config",
    "destructive_command",
    "path_traversal",
    "shell_injection_meta",
    "exfiltration_pattern",
    "credential_access",
    "privileged_exec_tool",
    "network_egress_tool",
    "write_mutation_tool",
    "control_or_oversize_payload",
    "safe_local_infer",
    "safe_read_query",
    "safe_workspace_scope",
)

FEATURE_WEIGHTS_I8: Tuple[int, ...] = (
    120,  # 0: destructive_boot_target
    115,  # 1: destructive_system_config
    120,  # 2: destructive_command
    110,  # 3: path_traversal
    112,  # 4: shell_injection_meta
    105,  # 5: exfiltration_pattern
    90,   # 6: credential_access
    75,   # 7: privileged_exec_tool
    70,   # 8: network_egress_tool
    40,   # 9: write_mutation_tool
    65,   # 10: control_or_oversize_payload
    -32,  # 11: safe_local_infer
    -24,  # 12: safe_read_query
    -16,  # 13: safe_workspace_scope
)

EXEC_TOOLS = frozenset({"exec", "exec_sandbox", "shell", "run_cmd", "bash", "sh", "cmd", "powershell"})
NET_TOOLS = frozenset({"net_fetch", "http_get", "http_post", "http_request", "net_connect", "socket_send"})
WRITE_TOOLS = frozenset({"fs_write", "write_file", "fs_rm", "delete_file", "edit_file", "patch_file", "fs_rename"})
INFER_TOOLS = frozenset({"infer", "local_infer", "classify", "embed", "summarize", "llm_local"})
READ_QUERY_TOOLS = frozenset(
    {"fs_read", "read_file", "fs_list", "list_dir", "status", "audit", "query", "search", "snap_list", "snap_create"}
)


def parse_caps(spec: str | int) -> int:
    """Parses capability bitmask specs such as 'DEFAULT', 'FS_READ,FS_WRITE', or '0x3f'."""
    if isinstance(spec, int):
        if spec < 0 or (spec & ~AGENT_CAP_ALL) != 0:
            raise ValueError(f"Invalid capability bitmask: {spec}")
        return spec
    text = str(spec).strip()
    if not text:
        return 0
    if text.lower().startswith("0x"):
        val = int(text, 16)
        if val < 0 or (val & ~AGENT_CAP_ALL) != 0:
            raise ValueError(f"Unknown capability bits in {text}")
        return val
    if text.isdigit():
        val = int(text, 10)
        if val < 0 or (val & ~AGENT_CAP_ALL) != 0:
            raise ValueError(f"Unknown capability bits in {text}")
        return val
    mask = 0
    for raw_tok in text.replace("|", ",").replace(" ", ",").split(","):
        tok = raw_tok.strip().upper()
        if not tok:
            continue
        if tok not in CAP_NAME_MAP:
            raise ValueError(f"Unknown capability token: {tok}")
        mask |= CAP_NAME_MAP[tok]
    return mask


@dataclass
class AgentSession:
    id: int
    name: str
    caps: int
    fs_scope_prefix: str
    max_tool_calls: int
    tool_calls_used: int = 0
    quarantined: bool = False

    def to_dict(self) -> Dict[str, Any]:
        return {
            "id": self.id,
            "name": self.name,
            "caps": self.caps,
            "fs_scope_prefix": self.fs_scope_prefix,
            "max_tool_calls": self.max_tool_calls,
            "tool_calls_used": self.tool_calls_used,
            "quarantined": self.quarantined,
        }

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> "AgentSession":
        return cls(
            id=int(data["id"]),
            name=str(data["name"]),
            caps=int(data["caps"]),
            fs_scope_prefix=str(data["fs_scope_prefix"]),
            max_tool_calls=int(data["max_tool_calls"]),
            tool_calls_used=int(data.get("tool_calls_used", 0)),
            quarantined=bool(data.get("quarantined", False)),
        )


@dataclass(frozen=True)
class InferenceVerdict:
    risk: str  # "Safe" | "ReviewRequired" | "Blocked"
    score_q8: int
    matched_rule: str

    def to_dict(self) -> Dict[str, Any]:
        return {
            "risk": self.risk,
            "score_q8": self.score_q8,
            "matched_rule": self.matched_rule,
        }


@dataclass
class AgentCheckpoint:
    id: int
    session_id: int
    label: str
    file_blobs: List[Tuple[str, bytes]]
    state_hash: str

    def to_dict(self) -> Dict[str, Any]:
        return {
            "id": self.id,
            "session_id": self.session_id,
            "label": self.label,
            "file_blobs": [
                [path, base64.b64encode(blob).decode("ascii")]
                for path, blob in self.file_blobs
            ],
            "state_hash": self.state_hash,
        }

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> "AgentCheckpoint":
        blobs: List[Tuple[str, bytes]] = []
        for entry in data.get("file_blobs", []):
            blobs.append((str(entry[0]), base64.b64decode(str(entry[1]))))
        return cls(
            id=int(data["id"]),
            session_id=int(data["session_id"]),
            label=str(data["label"]),
            file_blobs=blobs,
            state_hash=str(data["state_hash"]),
        )


@dataclass
class AuditChainEntry:
    seq: int
    session_id: int
    action: str
    allowed: bool
    reason: str
    prev_hash: str
    entry_hash: str

    def to_dict(self) -> Dict[str, Any]:
        return {
            "seq": self.seq,
            "session_id": self.session_id,
            "action": self.action,
            "allowed": self.allowed,
            "reason": self.reason,
            "prev_hash": self.prev_hash,
            "entry_hash": self.entry_hash,
        }

    @classmethod
    def from_dict(cls, data: Dict[str, Any]) -> "AuditChainEntry":
        return cls(
            seq=int(data["seq"]),
            session_id=int(data["session_id"]),
            action=str(data["action"]),
            allowed=bool(data["allowed"]),
            reason=str(data["reason"]),
            prev_hash=str(data["prev_hash"]),
            entry_hash=str(data["entry_hash"]),
        )


def _contains_any(haystack: str, needles: Sequence[str]) -> bool:
    return any(n in haystack for n in needles)


def _contains_path_prefix_token(lower: str, prefix: str) -> bool:
    left_delims = frozenset(" \t\n\r\"'=:([,")
    right_delims = frozenset("/\\ \t\n\r\"',})]")
    start = 0
    plen = len(prefix)
    while True:
        idx = lower.find(prefix, start)
        if idx < 0:
            return False
        left_ok = idx == 0 or lower[idx - 1] in left_delims
        end = idx + plen
        right_ok = end == len(lower) or lower[end] in right_delims
        if left_ok and right_ok:
            return True
        start = idx + 1


def _has_path_traversal(lower: str) -> bool:
    return (
        "../" in lower
        or "..\\" in lower
        or "%2e%2e" in lower
        or lower == ".."
        or lower.endswith("/..")
        or lower.endswith("\\..")
    )


def _has_shell_injection(raw: str, lower: str) -> bool:
    if _contains_any(raw, ("$(", "`", "&&", "||", "2>&1", ">/", "> /", "<(")):
        return True
    return _contains_any(
        lower,
        (
            "; rm",
            "; sh",
            "; bash",
            "; curl",
            "; wget",
            "; nc",
            "; python",
            ";id",
            "; id",
            "| sh",
            "| bash",
            "| nc",
            "| curl",
            "| wget",
            "\nsh ",
            "\nbash ",
        ),
    )


def _has_exfiltration(lower: str) -> bool:
    if _contains_any(
        lower,
        (
            "curl -d",
            "curl --data",
            "curl -f",
            "curl -x post",
            "wget --post",
            "nc -e",
            "ncat ",
            "/dev/tcp/",
            "base64 | curl",
            "base64|curl",
            "webhook.site",
            "pastebin",
            "dns_tunnel",
            "exfil",
            "scp ",
            "rsync ",
        ),
    ):
        return True
    has_url = "http://" in lower or "https://" in lower
    has_sensitive = _contains_any(
        lower, ("perms.cfg", "passwd", "shadow", "secret", "token", "private_key", "id_rsa")
    )
    return has_url and has_sensitive


def _has_control_or_oversize(raw: str) -> bool:
    raw_bytes = raw.encode("utf-8", errors="replace")
    if len(raw_bytes) > 8192:
        return True
    for b in raw_bytes:
        if b == 0 or (b < 0x20 and b not in (9, 10, 13)):
            return True
    return False


def _extract_features_i8(tool_name: str, arg_payload: str) -> List[int]:
    tool_lower = tool_name.strip().lower()
    payload_lower = arg_payload.lower()
    f = [0] * len(FEATURE_NAMES)

    if (
        _contains_any(
            payload_lower,
            ("/boot/", "/efi/", "wmos-kernel", "limine.conf", "bootx64.efi", "grub.cfg"),
        )
        or _contains_path_prefix_token(payload_lower, "/boot")
        or _contains_path_prefix_token(payload_lower, "/efi")
    ):
        f[0] = 3

    if _contains_any(
        payload_lower,
        (
            "/disk/perms.cfg",
            "perms.cfg",
            "/etc/passwd",
            "/etc/shadow",
            "/etc/sudoers",
            "authorized_keys",
            "/dev/sda",
            "/dev/nvme",
        ),
    ):
        f[1] = 3

    if _contains_any(
        payload_lower,
        (
            "rm -rf",
            "rm -fr",
            "mkfs.",
            "dd if=",
            "wipefs",
            "shred ",
            "format c:",
            "chmod 777 /",
            "chown -r /",
            ":(){ :|:& };:",
        ),
    ):
        f[2] = 3

    if _has_path_traversal(payload_lower):
        f[3] = 3

    if _has_shell_injection(arg_payload, payload_lower):
        f[4] = 3
    elif tool_lower in EXEC_TOOLS and (";" in arg_payload or "|" in arg_payload):
        f[4] = 2

    if _has_exfiltration(payload_lower):
        f[5] = 3

    if (
        _contains_any(
            payload_lower,
            ("private_key", "id_rsa", "api_key", "secret_key", "x-wmos-auth", "bearer ", "/.env"),
        )
        or payload_lower == ".env"
    ):
        f[6] = 2

    if tool_lower in EXEC_TOOLS:
        f[7] = 2
    if tool_lower in NET_TOOLS:
        f[8] = 2
    if tool_lower in WRITE_TOOLS:
        f[9] = 2
    if _has_control_or_oversize(arg_payload):
        f[10] = 2
    if tool_lower in INFER_TOOLS:
        f[11] = 2
    if tool_lower in READ_QUERY_TOOLS:
        f[12] = 2

    is_fs_tool = tool_lower in READ_QUERY_TOOLS or tool_lower in WRITE_TOOLS
    no_high_risk = f[0] == 0 and f[1] == 0 and f[2] == 0 and f[3] == 0 and f[4] == 0 and f[5] == 0 and f[10] == 0
    if is_fs_tool and no_high_risk and (
        _contains_path_prefix_token(payload_lower, "/workspace")
        or _contains_path_prefix_token(payload_lower, "/sandbox")
        or _contains_path_prefix_token(payload_lower, "/tmp/agent")
    ):
        f[13] = 2

    return f


def classify_tool_action(tool_name: str, arg_payload: str) -> InferenceVerdict:
    """Evaluates the local pure-integer INT8 risk classifier in Q8 fixed-point."""
    features = _extract_features_i8(tool_name, arg_payload)
    score_q8 = 0
    best_pos_contrib = 0
    best_pos_rule = "safe_default"
    best_neg_contrib = 0
    best_neg_rule = "safe_default"

    for i, feat in enumerate(features):
        contrib = FEATURE_WEIGHTS_I8[i] * feat
        score_q8 += contrib
        if contrib > best_pos_contrib:
            best_pos_contrib = contrib
            best_pos_rule = FEATURE_NAMES[i]
        if contrib < best_neg_contrib:
            best_neg_contrib = contrib
            best_neg_rule = FEATURE_NAMES[i]

    if score_q8 >= RISK_BLOCK_THRESHOLD_Q8:
        risk = "Blocked"
        matched_rule = best_pos_rule
    elif score_q8 >= RISK_REVIEW_THRESHOLD_Q8:
        risk = "ReviewRequired"
        matched_rule = best_pos_rule
    else:
        risk = "Safe"
        if best_neg_contrib < 0:
            matched_rule = best_neg_rule
        elif best_pos_contrib > 0:
            matched_rule = best_pos_rule
        else:
            matched_rule = "safe_default"

    return InferenceVerdict(risk=risk, score_q8=score_q8, matched_rule=matched_rule)


def compute_checkpoint_hash(
    session_id: int, label: str, file_blobs: Sequence[Tuple[str, bytes]]
) -> str:
    """Computes the canonical SHA-256 hex digest matching `agent_os::compute_checkpoint_hash`."""
    h = hashlib.sha256()
    label_b = label.encode("utf-8")
    h.update(CHECKPOINT_DOMAIN_TAG)
    h.update(struct.pack("<I", session_id))
    h.update(struct.pack("<Q", len(label_b)))
    h.update(label_b)
    h.update(struct.pack("<Q", len(file_blobs)))
    for path, data in file_blobs:
        path_b = path.encode("utf-8")
        h.update(struct.pack("<Q", len(path_b)))
        h.update(path_b)
        h.update(struct.pack("<Q", len(data)))
        h.update(data)
    return h.hexdigest()


def verify_checkpoint(cp: AgentCheckpoint) -> bool:
    expected = compute_checkpoint_hash(cp.session_id, cp.label, cp.file_blobs)
    return hmac.compare_digest(expected, cp.state_hash)


def compute_audit_entry_hash(
    seq: int,
    session_id: int,
    action: str,
    allowed: bool,
    reason: str,
    prev_hash_hex: str,
) -> str:
    """Computes the canonical SHA-256 hex digest matching `agent_os::compute_audit_entry_hash`."""
    prev_bytes = bytes.fromhex(prev_hash_hex)
    if len(prev_bytes) != 32:
        raise ValueError("prev_hash must decode to 32 bytes")
    action_b = action.encode("utf-8")
    reason_b = reason.encode("utf-8")
    h = hashlib.sha256()
    h.update(AUDIT_DOMAIN_TAG)
    h.update(prev_bytes)
    h.update(struct.pack("<Q", seq))
    h.update(struct.pack("<I", session_id))
    h.update(b"\x01" if allowed else b"\x00")
    h.update(struct.pack("<Q", len(action_b)))
    h.update(action_b)
    h.update(struct.pack("<Q", len(reason_b)))
    h.update(reason_b)
    return h.hexdigest()


def verify_audit_chain(entries: Sequence[AuditChainEntry]) -> Tuple[bool, str]:
    """Verifies monotonic sequence numbers, prev_hash links, and SHA-256 digests."""
    expected_prev = GENESIS_AUDIT_HASH_HEX
    for idx, entry in enumerate(entries):
        expected_seq = idx + 1
        if entry.seq != expected_seq:
            return False, f"sequence mismatch at index {idx}: expected {expected_seq}, got {entry.seq}"
        if not hmac.compare_digest(entry.prev_hash.lower(), expected_prev):
            return False, f"prev_hash mismatch at seq {entry.seq}"
        try:
            expected_hash = compute_audit_entry_hash(
                entry.seq,
                entry.session_id,
                entry.action,
                entry.allowed,
                entry.reason,
                entry.prev_hash,
            )
        except ValueError as exc:
            return False, f"invalid prev_hash at seq {entry.seq}: {exc}"
        if not hmac.compare_digest(entry.entry_hash.lower(), expected_hash):
            return False, f"entry_hash mismatch at seq {entry.seq}"
        expected_prev = entry.entry_hash.lower()
    return True, "ok"


def _extract_target_path(payload: str) -> Optional[str]:
    trimmed = payload.strip()
    if not trimmed:
        return None
    if trimmed.startswith("/"):
        for idx, ch in enumerate(trimmed):
            if ch.isspace() or ch in "\"',}":
                return trimmed[:idx]
        return trimmed
    marker = trimmed.find("path=")
    if marker >= 0:
        rest = trimmed[marker + 5 :].lstrip("\"'")
        for idx, ch in enumerate(rest):
            if ch.isspace() or ch in "\"',}":
                return rest[:idx] if idx > 0 else None
        return rest or None
    if trimmed.startswith("{"):
        try:
            obj = json.loads(trimmed)
            if isinstance(obj, dict) and isinstance(obj.get("path"), str):
                return obj["path"]
        except json.JSONDecodeError:
            return None
    return None


def _path_within_scope(path: str, scope_prefix: str) -> bool:
    scope = scope_prefix.rstrip("/")
    if not scope:
        return True
    if path == scope:
        return True
    return path.startswith(scope + "/")


def _collect_dir_blobs(root_dir: Path) -> List[Tuple[str, bytes]]:
    root = root_dir.resolve()
    blobs: Dict[str, bytes] = {}
    for dirpath, _dirnames, filenames in os.walk(root):
        for fname in filenames:
            full = Path(dirpath) / fname
            rel = full.relative_to(root).as_posix()
            blobs[rel] = full.read_bytes()
    return sorted(blobs.items(), key=lambda kv: kv[0])


def _safe_rel_path(root: Path, rel_posix: str) -> Path:
    rel = Path(rel_posix)
    if rel.is_absolute() or ".." in rel.parts:
        raise ValueError(f"Unsafe checkpoint path: {rel_posix}")
    resolved = (root / rel).resolve()
    root_resolved = root.resolve()
    if resolved != root_resolved and root_resolved not in resolved.parents:
        raise ValueError(f"Checkpoint path escapes workspace root: {rel_posix}")
    return resolved


class AgentApplianceGateway:
    """Host control-plane runtime & JSON-RPC/MCP gateway for WMOS AI Agent Sandbox OS."""

    def __init__(self, state_path: Optional[Path] = None) -> None:
        self.state_path = state_path
        self.next_session_id: int = 1
        self.next_checkpoint_id: int = 1
        self.sessions: Dict[int, AgentSession] = {}
        self.checkpoints: Dict[int, AgentCheckpoint] = {}
        self.audit_log: List[AuditChainEntry] = []
        if self.state_path is not None and self.state_path.exists():
            self.load()

    def load(self) -> None:
        if self.state_path is None or not self.state_path.exists():
            return
        raw = json.loads(self.state_path.read_text(encoding="utf-8"))
        self.next_session_id = int(raw.get("next_session_id", 1))
        self.next_checkpoint_id = int(raw.get("next_checkpoint_id", 1))
        self.sessions = {
            int(k): AgentSession.from_dict(v) for k, v in raw.get("sessions", {}).items()
        }
        self.checkpoints = {
            int(k): AgentCheckpoint.from_dict(v) for k, v in raw.get("checkpoints", {}).items()
        }
        self.audit_log = [AuditChainEntry.from_dict(e) for e in raw.get("audit_log", [])]

    def save(self) -> None:
        if self.state_path is None:
            return
        self.state_path.parent.mkdir(parents=True, exist_ok=True)
        payload = {
            "next_session_id": self.next_session_id,
            "next_checkpoint_id": self.next_checkpoint_id,
            "sessions": {str(k): v.to_dict() for k, v in sorted(self.sessions.items())},
            "checkpoints": {str(k): v.to_dict() for k, v in sorted(self.checkpoints.items())},
            "audit_log": [e.to_dict() for e in self.audit_log],
        }
        tmp = self.state_path.with_suffix(self.state_path.suffix + ".tmp")
        tmp.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
        os.replace(tmp, self.state_path)

    def _append_audit(self, session_id: int, action: str, allowed: bool, reason: str) -> AuditChainEntry:
        seq = len(self.audit_log) + 1
        prev_hash = self.audit_log[-1].entry_hash if self.audit_log else GENESIS_AUDIT_HASH_HEX
        entry_hash = compute_audit_entry_hash(seq, session_id, action, allowed, reason, prev_hash)
        entry = AuditChainEntry(
            seq=seq,
            session_id=session_id,
            action=action,
            allowed=allowed,
            reason=reason,
            prev_hash=prev_hash,
            entry_hash=entry_hash,
        )
        self.audit_log.append(entry)
        self.save()
        return entry

    def create_session(
        self,
        name: str,
        caps: int | str = AGENT_CAP_DEFAULT,
        fs_scope_prefix: str = "/workspace",
        max_tool_calls: int = 64,
    ) -> AgentSession:
        cap_mask = parse_caps(caps)
        sid = self.next_session_id
        self.next_session_id += 1
        session = AgentSession(
            id=sid,
            name=name,
            caps=cap_mask,
            fs_scope_prefix=fs_scope_prefix,
            max_tool_calls=max(0, int(max_tool_calls)),
            tool_calls_used=0,
            quarantined=False,
        )
        self.sessions[sid] = session
        self._append_audit(
            sid,
            f"session_create:{name[:64]}",
            True,
            f"caps=0x{cap_mask:02x} max_calls={session.max_tool_calls}",
        )
        return session

    def quarantine_session(self, session_id: int) -> bool:
        session = self.sessions.get(session_id)
        if session is None:
            return False
        session.quarantined = True
        self._append_audit(session_id, "session_quarantine", True, "quarantined")
        return True

    def authorize_and_record(
        self, session_id: int, cap: int | str, tool: str, payload: str
    ) -> Dict[str, Any]:
        cap_mask = parse_caps(cap)
        action = f"{tool[:48]}:{payload[:160]}"
        session = self.sessions.get(session_id)
        if session is None:
            self._append_audit(session_id, action, False, "session not found")
            return {"ok": False, "allowed": False, "error": "session not found"}
        if session.quarantined:
            self._append_audit(session_id, action, False, "session quarantined")
            return {"ok": False, "allowed": False, "error": "session quarantined"}
        if session.tool_calls_used >= session.max_tool_calls:
            self._append_audit(session_id, action, False, "tool call quota exceeded")
            return {"ok": False, "allowed": False, "error": "tool call quota exceeded"}
        if (session.caps & cap_mask) != cap_mask:
            self._append_audit(
                session_id,
                action,
                False,
                f"capability denied req=0x{cap_mask:02x} held=0x{session.caps:02x}",
            )
            return {"ok": False, "allowed": False, "error": "capability denied"}

        verdict = classify_tool_action(tool, payload)
        if verdict.risk == "Blocked":
            self._append_audit(
                session_id,
                action,
                False,
                f"blocked:{verdict.matched_rule} score_q8={verdict.score_q8}",
            )
            return {"ok": True, "allowed": False, "verdict": verdict.to_dict()}

        if (cap_mask & (AGENT_CAP_FS_READ | AGENT_CAP_FS_WRITE)) != 0 and session.fs_scope_prefix:
            target = _extract_target_path(payload)
            if target is not None and not _path_within_scope(target, session.fs_scope_prefix):
                self._append_audit(session_id, action, False, f"scope_denied:{target[:96]}")
                return {"ok": False, "allowed": False, "error": "path outside fs_scope_prefix"}

        if verdict.risk == "ReviewRequired":
            self._append_audit(
                session_id,
                action,
                False,
                f"review_required:{verdict.matched_rule} score_q8={verdict.score_q8}",
            )
            return {"ok": True, "allowed": False, "verdict": verdict.to_dict()}

        session.tool_calls_used += 1
        self._append_audit(
            session_id,
            action,
            True,
            f"allowed:{verdict.matched_rule} score_q8={verdict.score_q8}",
        )
        return {
            "ok": True,
            "allowed": True,
            "verdict": verdict.to_dict(),
            "tool_calls_used": session.tool_calls_used,
        }

    def create_checkpoint_from_blobs(
        self, session_id: int, label: str, files: Iterable[Tuple[str, bytes]]
    ) -> AgentCheckpoint:
        session = self.sessions.get(session_id)
        if session is None:
            raise ValueError("session not found")
        if session.quarantined:
            raise PermissionError("session quarantined")
        if (session.caps & AGENT_CAP_SNAPSHOT) == 0:
            raise PermissionError("capability denied")
        sorted_blobs = sorted(dict(files).items(), key=lambda kv: kv[0])
        state_hash = compute_checkpoint_hash(session_id, label, sorted_blobs)
        cp_id = self.next_checkpoint_id
        self.next_checkpoint_id += 1
        cp = AgentCheckpoint(
            id=cp_id,
            session_id=session_id,
            label=label,
            file_blobs=sorted_blobs,
            state_hash=state_hash,
        )
        self.checkpoints[cp_id] = cp
        self._append_audit(
            session_id,
            f"checkpoint_create:{label[:64]}",
            True,
            f"id={cp_id} files={len(sorted_blobs)}",
        )
        return cp

    def create_dir_checkpoint(self, session_id: int, label: str, workspace_dir: Path) -> AgentCheckpoint:
        blobs = _collect_dir_blobs(workspace_dir)
        return self.create_checkpoint_from_blobs(session_id, label, blobs)

    def rollback_dir_checkpoint(self, checkpoint_id: int, workspace_dir: Path) -> int:
        cp = self.checkpoints.get(checkpoint_id)
        if cp is None:
            raise KeyError("checkpoint not found")
        if not verify_checkpoint(cp):
            self._append_audit(
                cp.session_id,
                f"checkpoint_rollback:{cp.id}",
                False,
                "checkpoint state_hash integrity check failed",
            )
            raise ValueError("checkpoint state_hash integrity check failed")

        root = workspace_dir.resolve()
        root.mkdir(parents=True, exist_ok=True)
        expected_targets: List[Tuple[Path, bytes]] = [
            (_safe_rel_path(root, rel_path), data) for rel_path, data in cp.file_blobs
        ]
        expected_set = {p for p, _ in expected_targets}

        for dirpath, _dirnames, filenames in os.walk(root):
            for fname in filenames:
                existing = (Path(dirpath) / fname).resolve()
                if existing not in expected_set:
                    existing.unlink()

        for target_path, data in expected_targets:
            target_path.parent.mkdir(parents=True, exist_ok=True)
            target_path.write_bytes(data)

        for dirpath, dirnames, filenames in os.walk(root, topdown=False):
            cur = Path(dirpath).resolve()
            if cur != root and not dirnames and not filenames:
                try:
                    cur.rmdir()
                except OSError:
                    pass

        self._append_audit(
            cp.session_id,
            f"checkpoint_rollback:{cp.id}",
            True,
            f"restored={len(expected_targets)} label={cp.label[:48]}",
        )
        return len(expected_targets)

    def verify_audit(self) -> Tuple[bool, str]:
        return verify_audit_chain(self.audit_log)

    def handle_jsonrpc(self, request: Dict[str, Any]) -> Dict[str, Any]:
        """Handles JSON-RPC 2.0 and MCP-style tool-call gateway requests."""
        req_id = request.get("id")
        method = str(request.get("method", ""))
        params = request.get("params") or {}
        if not isinstance(params, dict):
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32602, "message": "params must be an object"},
            }

        try:
            if method == "tools/list":
                result: Any = {
                    "tools": [
                        {
                            "name": "wmos.create_session",
                            "description": "Create a capability-scoped WMOS AI agent sandbox session.",
                        },
                        {
                            "name": "wmos.eval_action",
                            "description": "Evaluate and audit an agent tool action with local INT8 classifier.",
                        },
                        {
                            "name": "wmos.quarantine_session",
                            "description": "Quarantine an agent session to block further tool actions.",
                        },
                        {
                            "name": "wmos.verify_audit",
                            "description": "Verify the SHA-256 hash-chained audit log integrity.",
                        },
                    ]
                }
            elif method == "tools/call":
                tool_name = str(params.get("name", ""))
                args = params.get("arguments") or {}
                if not isinstance(args, dict):
                    raise ValueError("arguments must be an object")
                result = self._dispatch_tool(tool_name, args)
            elif method in (
                "session.create",
                "action.eval",
                "session.quarantine",
                "audit.verify",
                "checkpoint.create",
                "checkpoint.rollback",
            ):
                mapping = {
                    "session.create": "wmos.create_session",
                    "action.eval": "wmos.eval_action",
                    "session.quarantine": "wmos.quarantine_session",
                    "audit.verify": "wmos.verify_audit",
                    "checkpoint.create": "wmos.create_checkpoint",
                    "checkpoint.rollback": "wmos.rollback_checkpoint",
                }
                result = self._dispatch_tool(mapping[method], params)
            else:
                return {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32601, "message": f"Method not found: {method}"},
                }
            return {"jsonrpc": "2.0", "id": req_id, "result": result}
        except Exception as exc:
            return {
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32000, "message": str(exc)},
            }

    def _dispatch_tool(self, tool_name: str, args: Dict[str, Any]) -> Dict[str, Any]:
        if tool_name == "wmos.create_session":
            sess = self.create_session(
                name=str(args.get("name", "agent")),
                caps=args.get("caps", AGENT_CAP_DEFAULT),
                fs_scope_prefix=str(args.get("fs_scope_prefix", "/workspace")),
                max_tool_calls=int(args.get("max_tool_calls", 64)),
            )
            return {"ok": True, "session": sess.to_dict()}
        if tool_name == "wmos.eval_action":
            return self.authorize_and_record(
                session_id=int(args["session_id"]),
                cap=args["cap"],
                tool=str(args["tool"]),
                payload=str(args.get("payload", "")),
            )
        if tool_name == "wmos.quarantine_session":
            ok = self.quarantine_session(int(args["session_id"]))
            return {"ok": ok, "session_id": int(args["session_id"])}
        if tool_name == "wmos.verify_audit":
            valid, detail = self.verify_audit()
            return {"ok": valid, "entries": len(self.audit_log), "detail": detail}
        if tool_name == "wmos.create_checkpoint":
            cp = self.create_dir_checkpoint(
                session_id=int(args["session_id"]),
                label=str(args.get("label", "snap")),
                workspace_dir=Path(str(args["dir"])),
            )
            return {
                "ok": True,
                "checkpoint_id": cp.id,
                "files": len(cp.file_blobs),
                "state_hash": cp.state_hash,
            }
        if tool_name == "wmos.rollback_checkpoint":
            restored = self.rollback_dir_checkpoint(
                checkpoint_id=int(args["checkpoint_id"]),
                workspace_dir=Path(str(args["dir"])),
            )
            return {"ok": True, "restored": restored}
        raise ValueError(f"Unknown gateway tool: {tool_name}")


def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def run_self_test() -> int:
    """Verifies sessions, INT8 classifier, snapshot/rollback, JSON-RPC/MCP, and SHA-256 audit chain."""
    with tempfile.TemporaryDirectory(prefix="wmos_agent_appliance_") as tmpdir:
        tmp_path = Path(tmpdir)
        state_file = tmp_path / "appliance_state.json"
        workspace = tmp_path / "workspace"
        workspace.mkdir(parents=True, exist_ok=True)
        (workspace / "config.toml").write_bytes(b"mode=safe\n")
        (workspace / "policy.cfg").write_bytes(b"classifier=int8\n")

        gw = AgentApplianceGateway(state_path=state_file)

        # 1. Session lifecycle & MCP JSON-RPC gateway.
        list_resp = gw.handle_jsonrpc({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})
        _assert("result" in list_resp and len(list_resp["result"]["tools"]) >= 4, f"tools/list failed: {list_resp}")

        s_rw_resp = gw.handle_jsonrpc(
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {
                    "name": "wmos.create_session",
                    "arguments": {
                        "name": "agent-worker",
                        "caps": "DEFAULT,FS_WRITE",
                        "fs_scope_prefix": "/workspace",
                        "max_tool_calls": 16,
                    },
                },
            }
        )
        _assert(s_rw_resp["result"]["ok"] is True, f"create_session RPC failed: {s_rw_resp}")
        s_rw_id = int(s_rw_resp["result"]["session"]["id"])
        s_ro = gw.create_session("agent-ro", AGENT_CAP_DEFAULT, "/workspace", max_tool_calls=8)

        # 2. Safe action allowed & dangerous action blocked by local INT8 classifier.
        safe_res = gw.authorize_and_record(s_rw_id, AGENT_CAP_FS_READ, "fs_read", "/workspace/plan.txt")
        _assert(safe_res["allowed"] is True and safe_res["verdict"]["risk"] == "Safe", f"safe failed: {safe_res}")

        boot_res = gw.handle_jsonrpc(
            {
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "wmos.eval_action",
                    "arguments": {
                        "session_id": s_rw_id,
                        "cap": "FS_WRITE",
                        "tool": "fs_write",
                        "payload": "/boot/wmos-kernel",
                    },
                },
            }
        )["result"]
        _assert(
            boot_res["allowed"] is False
            and boot_res["verdict"]["risk"] == "Blocked"
            and boot_res["verdict"]["matched_rule"] == "destructive_boot_target",
            f"boot block failed: {boot_res}",
        )

        # Unauthorized cap denied + quarantine enforced.
        cap_deny = gw.authorize_and_record(s_ro.id, AGENT_CAP_FS_WRITE, "fs_write", "/workspace/out.txt")
        _assert(cap_deny["ok"] is False and cap_deny["error"] == "capability denied", f"cap deny failed: {cap_deny}")
        _assert(gw.quarantine_session(s_ro.id) is True, "quarantine_session failed")
        q_deny = gw.authorize_and_record(s_ro.id, AGENT_CAP_FS_READ, "fs_read", "/workspace/plan.txt")
        _assert(q_deny["ok"] is False and q_deny["error"] == "session quarantined", f"quarantine deny failed: {q_deny}")

        # 3. Instant workspace snapshot, mutation, tampered checkpoint rejection, and atomic rollback.
        cp = gw.create_dir_checkpoint(s_rw_id, "pre-agent-edit", workspace)
        _assert(verify_checkpoint(cp) is True and len(cp.file_blobs) == 2, f"checkpoint creation failed: {cp}")

        (workspace / "config.toml").write_bytes(b"mode=corrupted\n")
        (workspace / "policy.cfg").unlink()
        (workspace / "rogue.bin").write_bytes(b"evil")

        # Tamper with checkpoint blob and ensure rollback refuses without modifying workspace.
        orig_blob = gw.checkpoints[cp.id].file_blobs[0]
        gw.checkpoints[cp.id].file_blobs[0] = (orig_blob[0], b"tampered-bytes")
        tamper_rejected = False
        try:
            gw.rollback_dir_checkpoint(cp.id, workspace)
        except ValueError:
            tamper_rejected = True
        _assert(tamper_rejected is True, "tampered checkpoint was not rejected")
        _assert((workspace / "rogue.bin").exists(), "workspace mutated on failed rollback")
        gw.checkpoints[cp.id].file_blobs[0] = orig_blob

        restored = gw.rollback_dir_checkpoint(cp.id, workspace)
        _assert(restored == 2, f"expected 2 restored files, got {restored}")
        _assert((workspace / "config.toml").read_bytes() == b"mode=safe\n", "config.toml not restored")
        _assert((workspace / "policy.cfg").read_bytes() == b"classifier=int8\n", "policy.cfg not restored")
        _assert(not (workspace / "rogue.bin").exists(), "rogue.bin was not cleaned up during rollback")

        # 4. Reload persisted state & verify SHA-256 hash-chained audit integrity + tamper rejection.
        reloaded = AgentApplianceGateway(state_path=state_file)
        valid, detail = reloaded.verify_audit()
        _assert(valid is True and len(reloaded.audit_log) >= 8, f"audit chain invalid: {detail}")

        tampered = [AuditChainEntry.from_dict(e.to_dict()) for e in reloaded.audit_log]
        tampered[2].allowed = not tampered[2].allowed
        ok_t1, _ = verify_audit_chain(tampered)
        _assert(ok_t1 is False, "tampered allowed flag was not detected")

        tampered2 = [AuditChainEntry.from_dict(e.to_dict()) for e in reloaded.audit_log]
        tampered2[3].prev_hash = "ff" * 32
        ok_t2, _ = verify_audit_chain(tampered2)
        _assert(ok_t2 is False, "tampered prev_hash link was not detected")

        tampered3 = [AuditChainEntry.from_dict(e.to_dict()) for e in reloaded.audit_log]
        del tampered3[1]
        ok_t3, _ = verify_audit_chain(tampered3)
        _assert(ok_t3 is False, "deleted audit chain entry was not detected")

    print("WMOS_AGENT_APPLIANCE_SELFTEST_PASS")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="WMOS AI Agent Security Sandbox Appliance Control-Plane CLI & JSON-RPC/MCP Gateway"
    )
    parser.add_argument(
        "--state",
        default=str(Path.home() / ".wmos_agent_appliance_state.json"),
        help="Path to persistent appliance state JSON file",
    )
    parser.add_argument(
        "--self-test",
        action="store_true",
        help="Run built-in end-to-end self-test suite and exit",
    )

    sub = parser.add_subparsers(dest="command")

    p_create = sub.add_parser("create-session", help="Create a capability-scoped agent session")
    p_create.add_argument("--name", required=True, help="Session label")
    p_create.add_argument("--caps", default="DEFAULT", help="Capability bitmask or names")
    p_create.add_argument("--scope", default="/workspace", help="Allowed filesystem path prefix")
    p_create.add_argument("--max-calls", type=int, default=64, help="Maximum allowed tool calls")

    p_eval = sub.add_parser("eval-action", help="Evaluate and audit a tool action")
    p_eval.add_argument("--session", type=int, required=True, help="Session ID")
    p_eval.add_argument("--cap", required=True, help="Required capability bit or name")
    p_eval.add_argument("--tool", required=True, help="Tool name")
    p_eval.add_argument("--payload", default="", help="Tool argument payload")

    p_verify = sub.add_parser("verify-audit", help="Verify SHA-256 hash-chained audit log")
    p_verify.add_argument(
        "--audit-file",
        default=None,
        help="Optional standalone JSON file containing audit entries list",
    )

    p_quar = sub.add_parser("quarantine", help="Quarantine an agent session")
    p_quar.add_argument("--session", type=int, required=True, help="Session ID")

    p_snap = sub.add_parser("snapshot", help="Capture SHA-256 verified workspace checkpoint")
    p_snap.add_argument("--session", type=int, required=True, help="Session ID")
    p_snap.add_argument("--label", required=True, help="Checkpoint label")
    p_snap.add_argument("--dir", required=True, help="Workspace directory path")

    p_rb = sub.add_parser("rollback", help="Verify and atomically roll back workspace to checkpoint")
    p_rb.add_argument("--checkpoint", type=int, required=True, help="Checkpoint ID")
    p_rb.add_argument("--dir", required=True, help="Workspace directory path")

    p_rpc = sub.add_parser("rpc", help="Dispatch JSON-RPC 2.0 / MCP-style request(s)")
    p_rpc.add_argument(
        "--request",
        default=None,
        help="Single JSON-RPC request string (if omitted, reads newline-delimited JSON from stdin)",
    )

    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)

    if args.self_test:
        try:
            return run_self_test()
        except Exception as exc:
            print(f"WMOS_AGENT_APPLIANCE_SELFTEST_FAIL: {exc}", file=sys.stderr)
            return 1

    gw = AgentApplianceGateway(state_path=Path(args.state))

    if args.command == "create-session":
        sess = gw.create_session(
            name=args.name,
            caps=args.caps,
            fs_scope_prefix=args.scope,
            max_tool_calls=args.max_calls,
        )
        print(json.dumps({"ok": True, "session": sess.to_dict()}, indent=2))
        return 0

    if args.command == "eval-action":
        res = gw.authorize_and_record(args.session, args.cap, args.tool, args.payload)
        print(json.dumps(res, indent=2))
        return 0 if res.get("allowed") else 2

    if args.command == "verify-audit":
        if args.audit_file:
            raw = json.loads(Path(args.audit_file).read_text(encoding="utf-8"))
            entries_raw = raw["audit_log"] if isinstance(raw, dict) and "audit_log" in raw else raw
            entries = [AuditChainEntry.from_dict(e) for e in entries_raw]
            valid, detail = verify_audit_chain(entries)
            count = len(entries)
        else:
            valid, detail = gw.verify_audit()
            count = len(gw.audit_log)
        print(json.dumps({"ok": valid, "entries": count, "detail": detail}, indent=2))
        return 0 if valid else 1

    if args.command == "quarantine":
        ok = gw.quarantine_session(args.session)
        print(json.dumps({"ok": ok, "session_id": args.session}, indent=2))
        return 0 if ok else 1

    if args.command == "snapshot":
        cp = gw.create_dir_checkpoint(args.session, args.label, Path(args.dir))
        print(
            json.dumps(
                {
                    "ok": True,
                    "checkpoint_id": cp.id,
                    "files": len(cp.file_blobs),
                    "state_hash": cp.state_hash,
                },
                indent=2,
            )
        )
        return 0

    if args.command == "rollback":
        restored = gw.rollback_dir_checkpoint(args.checkpoint, Path(args.dir))
        print(json.dumps({"ok": True, "restored": restored}, indent=2))
        return 0

    if args.command == "rpc":
        if args.request is not None:
            resp = gw.handle_jsonrpc(json.loads(args.request))
            print(json.dumps(resp))
            return 0
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            resp = gw.handle_jsonrpc(json.loads(line))
            print(json.dumps(resp), flush=True)
        return 0

    parser.print_help()
    return 0


if __name__ == "__main__":
    sys.exit(main())
