#!/usr/bin/env python3
"""
WMOS v38.0.0 Zero-Knowledge End-to-End Encrypted Cloud Sync Server (stdlib-only).

Stores opaque RFC 8439 ChaCha20-Poly1305 ciphertext envelopes (`WMOS-CLOUD1:<hex>`)
uploaded by WMOS `cloud push` and serves them back to `cloud pull`. The server NEVER
receives the user's passphrase or master key and CANNOT read synced Notes/Reminders/Cookies.

Usage:
    python3 tools/wmos_cloud_sync.py --host 0.0.0.0 --port 18090 --data-dir ./wmos-cloud-vault
"""

import argparse
from http.server import BaseHTTPRequestHandler, HTTPServer
import pathlib
import re


SAFE_USER = re.compile(r"^[A-Za-z0-9_.-]{1,48}$")


def make_handler(vault_dir: pathlib.Path):
    vault_dir.mkdir(parents=True, exist_ok=True)

    class CloudHandler(BaseHTTPRequestHandler):
        def _parse_user(self):
            if not self.path.startswith("/cloud/vault/"):
                return None
            user = self.path[len("/cloud/vault/"):].strip("/")
            return user if SAFE_USER.match(user) else None

        def do_GET(self):
            user = self._parse_user()
            if not user:
                self.send_response(404)
                self.end_headers()
                return
            f = vault_dir / f"{user}.vault"
            if not f.exists():
                self.send_response(404)
                self.end_headers()
                return
            data = f.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", "text/plain")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_POST(self):
            user = self._parse_user()
            if not user:
                self.send_response(400)
                self.end_headers()
                return
            clen = int(self.headers.get("Content-Length", "0"))
            body = self.rfile.read(min(clen, 256 * 1024))
            if not body.startswith(b"WMOS-CLOUD1:"):
                self.send_response(400)
                self.end_headers()
                return
            f = vault_dir / f"{user}.vault"
            f.write_bytes(body)
            resp = b'{"ok":true,"zero_knowledge":true}\n'
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(resp)))
            self.end_headers()
            self.wfile.write(resp)

        def log_message(self, fmt, *args):
            print(f"[wmos-cloud] {self.address_string()} - {fmt % args}", flush=True)

    return CloudHandler


def main() -> None:
    parser = argparse.ArgumentParser(description="WMOS v38.0.0 Zero-Knowledge E2EE Cloud Sync Server")
    parser.add_argument("--host", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=18090)
    parser.add_argument("--data-dir", default="./wmos-cloud-vault")
    args = parser.parse_args()

    srv = HTTPServer((args.host, args.port), make_handler(pathlib.Path(args.data_dir)))
    print(f"WMOS v38.0.0 Zero-Knowledge Cloud Sync Server listening on http://{args.host}:{args.port} (vault={args.data_dir})", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
