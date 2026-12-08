#!/usr/bin/env python3
"""
WMOS v27.0.0 Bare-Metal PC, Apple Unified Multi-Device, MP3 & Zero-Trust AI Agent Sandbox Python SDK (stdlib-only).

Communicates with the WMOS embedded HTTP/1.1 API server on port 8080
(or QEMU hostfwd port such as http://127.0.0.1:18080):
  - GET  /api/status
  - GET  /api/files
  - GET  /api/audit
  - POST /api/agent  (headers: X-Sandbox-Caps, optional X-WMOS-Auth HMAC-SHA256)
"""

from __future__ import annotations

import argparse
import contextlib
import hashlib
import hmac
import json
import sys
import time
import urllib.error
import urllib.request
from typing import Any, Dict, Iterator, Optional


DEFAULT_CAPS = "CAP_FS_READ,CAP_FS_WRITE,CAP_EXEC,CAP_SNAP"


class WmosSandboxError(RuntimeError):
    """Raised when an HTTP transport error or unexpected sandbox failure occurs."""


class WmosSandboxClient:
    """Client for the WMOS v27.0.0 Bare-Metal PC, Apple Unified Multi-Device & Zero-Trust AI Agent Sandbox HTTP/1.1 API."""

    def __init__(
        self,
        base_url: str = "http://127.0.0.1:8080",
        caps: str = DEFAULT_CAPS,
        timeout: float = 5.0,
        auth_token: Optional[str] = None,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.caps = caps
        self.timeout = timeout
        self.auth_token = auth_token

    def with_caps(self, caps: str) -> "WmosSandboxClient":
        """Returns a lightweight client clone bound to a different capability string."""
        return WmosSandboxClient(
            base_url=self.base_url,
            caps=caps,
            timeout=self.timeout,
            auth_token=self.auth_token,
        )

    def _request_json(
        self,
        method: str,
        path: str,
        payload: Optional[Dict[str, Any]] = None,
        caps_override: Optional[str] = None,
    ) -> Dict[str, Any]:
        url = f"{self.base_url}{path}"
        headers = {
            "Accept": "application/json",
            "Connection": "close",
        }
        data: Optional[bytes] = None
        body_text = ""
        if payload is not None:
            body_text = json.dumps(payload, separators=(",", ":"))
            raw = body_text.encode("utf-8")
            data = raw
            headers["Content-Type"] = "application/json"
            headers["Content-Length"] = str(len(raw))
        if method == "POST":
            headers["X-Sandbox-Caps"] = self.caps if caps_override is None else caps_override
        if self.auth_token:
            canonical = f"{method} {path}\n{body_text}".encode("utf-8")
            sig = hmac.new(self.auth_token.encode("utf-8"), canonical, hashlib.sha256).hexdigest()
            headers["X-WMOS-Auth"] = f"hmac-sha256={sig}"

        last_err: Optional[Exception] = None
        for attempt in range(3):
            req = urllib.request.Request(url, data=data, headers=headers, method=method)
            try:
                with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                    body = resp.read().decode("utf-8", errors="replace")
                return json.loads(body)
            except urllib.error.HTTPError as exc:
                err_body = exc.read().decode("utf-8", errors="replace")
                try:
                    return json.loads(err_body)
                except json.JSONDecodeError as dec_err:
                    raise WmosSandboxError(
                        f"HTTP {exc.code} from {url}: {err_body}"
                    ) from dec_err
            except (urllib.error.URLError, TimeoutError, ConnectionResetError, OSError) as exc:
                last_err = exc
                if attempt < 2:
                    time.sleep(0.25)
                    continue
                raise WmosSandboxError(f"Request to {url} failed: {exc}") from exc
            except json.JSONDecodeError as exc:
                raise WmosSandboxError(f"Invalid JSON response from {url}: {exc}") from exc

        raise WmosSandboxError(f"Request to {url} failed: {last_err}")

    def status(self) -> Dict[str, Any]:
        """Queries GET /api/status for license tier, appliance mode, WDT, and sandbox counts."""
        return self._request_json("GET", "/api/status")

    def files(self) -> Dict[str, Any]:
        """Queries GET /api/files for the current RAMFS file listing."""
        return self._request_json("GET", "/api/files")

    def agent_call(
        self,
        op: str,
        caps_override: Optional[str] = None,
        **params: Any,
    ) -> Dict[str, Any]:
        """Invokes POST /api/agent with the requested operation and parameters."""
        body: Dict[str, Any] = {"op": op}
        for key, value in params.items():
            if value is not None:
                body[key] = value
        return self._request_json("POST", "/api/agent", payload=body, caps_override=caps_override)

    def fs_list(self) -> Dict[str, Any]:
        return self.agent_call("fs_list")

    def fs_read(self, name: str) -> Dict[str, Any]:
        return self.agent_call("fs_read", name=name)

    def fs_write(self, name: str, content: str) -> Dict[str, Any]:
        return self.agent_call("fs_write", name=name, content=content)

    def fs_rm(self, name: str) -> Dict[str, Any]:
        return self.agent_call("fs_rm", name=name)

    def snap_create(self, name: str) -> Dict[str, Any]:
        return self.agent_call("snap_create", name=name)

    def snap_list(self) -> Dict[str, Any]:
        return self.agent_call("snap_list")

    def snap_restore(self, name: str) -> Dict[str, Any]:
        return self.agent_call("snap_restore", name=name)

    def exec(self, program: str, max_syscalls: Optional[int] = None) -> Dict[str, Any]:
        return self.agent_call("exec", program=program, max_syscalls=max_syscalls)

    def audit(self) -> Dict[str, Any]:
        return self.agent_call("audit")

    @contextlib.contextmanager
    def rollback_guard(self, snap_name: str) -> Iterator["WmosSandboxClient"]:
        """
        Captures a RAMFS snapshot before entering the block and restores it automatically
        if any exception is raised inside the `with` block.
        """
        created = self.snap_create(snap_name)
        if not created.get("ok"):
            raise WmosSandboxError(f"Failed to create guard snapshot '{snap_name}': {created}")
        try:
            yield self
        except BaseException:
            self.snap_restore(snap_name)
            raise


def _assert(cond: bool, msg: str) -> None:
    if not cond:
        raise AssertionError(msg)


def run_smoke_test(base_url: str, auth_token: Optional[str] = None) -> int:
    """Runs an end-to-end live verification suite against a running WMOS v27.0.0 instance."""
    if auth_token:
        unauth_client = WmosSandboxClient(base_url=base_url, auth_token=None)
        denied_auth = unauth_client.fs_list()
        _assert(
            denied_auth.get("ok") is False and "unauthorized" in str(denied_auth.get("error", "")).lower(),
            f"Expected 401 zero-trust denial without X-WMOS-Auth, got: {denied_auth}",
        )
        print(f"PASS zero_trust_deny: unauthenticated request blocked ({denied_auth.get('error')})")

    client = WmosSandboxClient(base_url=base_url, auth_token=auth_token)

    st = client.status()
    _assert(st.get("ok") is True, f"GET /api/status failed: {st}")
    _assert(str(st.get("version", "")).startswith("v"), f"Unexpected version: {st}")
    if auth_token:
        _assert(st.get("auth_required") is True, f"Expected auth_required=true: {st}")
    print(f"PASS status: version={st.get('version')} tier={st.get('tier')} mode={st.get('mode')} auth={st.get('auth_required')}")

    snap = client.snap_create("sdk_smoke")
    _assert(snap.get("ok") is True and snap.get("name") == "sdk_smoke", f"snap_create failed: {snap}")
    snaps = client.snap_list()
    _assert(snaps.get("ok") is True, f"snap_list failed: {snaps}")
    _assert(any(s.get("name") == "sdk_smoke" for s in snaps.get("snapshots", [])), f"sdk_smoke missing: {snaps}")
    print(f"PASS snap_create/snap_list: files={snap.get('files')} bytes={snap.get('bytes')}")

    wr = client.fs_write("sdk_tmp.txt", "wmos-v7-smoke")
    _assert(wr.get("ok") is True and wr.get("bytes") == 13, f"fs_write failed: {wr}")
    rd = client.fs_read("sdk_tmp.txt")
    _assert(rd.get("ok") is True and rd.get("content") == "wmos-v7-smoke", f"fs_read failed: {rd}")
    print("PASS fs_write/fs_read: sdk_tmp.txt verified (13 B)")

    restored = client.snap_restore("sdk_smoke")
    _assert(restored.get("ok") is True, f"snap_restore failed: {restored}")
    rd_after = client.fs_read("sdk_tmp.txt")
    _assert(rd_after.get("ok") is False, f"Rollback failed, sdk_tmp.txt still present: {rd_after}")
    listing = client.fs_list()
    _assert(listing.get("ok") is True, f"fs_list failed: {listing}")
    _assert(all(f.get("name") != "sdk_tmp.txt" for f in listing.get("files", [])), f"sdk_tmp.txt still in fs_list: {listing}")
    print("PASS snap_restore: RAMFS rolled back cleanly")

    guard_caught = False
    try:
        with client.rollback_guard("sdk_guard"):
            gwr = client.fs_write("guard_tmp.txt", "transient")
            _assert(gwr.get("ok") is True, f"guard fs_write failed: {gwr}")
            raise RuntimeError("simulated agent failure")
    except RuntimeError:
        guard_caught = True
    _assert(guard_caught, "rollback_guard did not propagate exception")
    guard_check = client.fs_read("guard_tmp.txt")
    _assert(guard_check.get("ok") is False, f"rollback_guard did not restore snapshot: {guard_check}")
    print("PASS rollback_guard: automatic snapshot restore on exception verified")

    ro_client = client.with_caps("CAP_FS_READ")
    denied = ro_client.fs_write("denied.txt", "blocked")
    _assert(denied.get("ok") is False, f"Expected capability denial, got: {denied}")
    _assert("denied" in str(denied.get("error", "")).lower(), f"Unexpected denial error: {denied}")
    print(f"PASS capability_deny: CAP_FS_READ blocked fs_write ({denied.get('error')})")

    ex_ok = client.exec("/disk/bin/hello.elf", max_syscalls=64)
    _assert(ex_ok.get("ok") is True and ex_ok.get("exit_code") == 0, f"exec ok run failed: {ex_ok}")
    _assert("Hello from WMOS" in str(ex_ok.get("stdout", "")), f"Unexpected exec stdout: {ex_ok}")
    ex_quota = client.exec("/disk/bin/hello.elf", max_syscalls=1)
    _assert(ex_quota.get("ok") is True and ex_quota.get("exit_code") == -2, f"Expected quota exit_code=-2, got: {ex_quota}")
    print("PASS sandbox_exec: Ring-3 ELF64 execution and syscall quota enforcement verified")

    aud = client.audit()
    _assert(aud.get("ok") is True and len(aud.get("entries", [])) >= 5, f"audit check failed: {aud}")
    print(f"PASS audit: recorded {len(aud.get('entries', []))} immutable audit entries")

    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="WMOS v27.0.0 Bare-Metal PC, Apple Unified & Zero-Trust AI Agent Sandbox Python SDK")
    parser.add_argument(
        "--url",
        default="http://127.0.0.1:8080",
        help="Base URL of WMOS HTTP/1.1 API server (default: http://127.0.0.1:8080)",
    )
    parser.add_argument(
        "--auth-token",
        default=None,
        help="Optional HMAC-SHA256 shared secret for X-WMOS-Auth zero-trust signing",
    )
    parser.add_argument(
        "--smoke-test",
        action="store_true",
        help="Run end-to-end live verification suite against the WMOS HTTP API",
    )
    args = parser.parse_args()

    if args.smoke_test:
        try:
            return run_smoke_test(args.url, auth_token=args.auth_token)
        except Exception as exc:
            print(f"FAIL: {exc}", file=sys.stderr)
            return 1

    client = WmosSandboxClient(base_url=args.url, auth_token=args.auth_token)
    print(json.dumps(client.status(), indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
