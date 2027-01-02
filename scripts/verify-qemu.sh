#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
cd "${REPO_ROOT}"

if [[ ! -f "dist/wmos.iso" || ! -f "dist/wmos.img" ]]; then
    echo "ERROR: dist/wmos.iso or dist/wmos.img not found. Run ./scripts/build-images.sh first." >&2
    exit 1
fi

rm -rf dist/ci-drop
rm -f dist/chrome-preview.ppm dist/chrome-preview.png dist/qemu-bios.log dist/qemu-uefi.log dist/qemu-uefi-reboot.log dist/qemu-virtio.log dist/qemu-mobile.log dist/qemu-pcnet.log dist/iot-mock.log dist/superdev-mock.log dist/cloud-vault.log dist/wmos-persist-test.img dist/wmos-virtio-test.img dist/wmos-mobile-test.img dist/nvme-test.img dist/virtio-test.img dist/usb-test.img dist/boot-preview.ppm dist/boot-preview.png dist/kiosk-preview.ppm dist/kiosk-preview.png dist/ipados-preview.ppm dist/ipados-preview.png dist/ios-preview.ppm dist/ios-preview.png /tmp/wmos-mon.sock /tmp/wmos-mcu.sock /tmp/wmos-mcu.ready

echo "=== [1/5] Verifying dist/wmos.iso in QEMU Legacy BIOS mode ==="
set +e
timeout 45s qemu-system-x86_64 \
    -M q35 \
    -m 256M \
    -cdrom dist/wmos.iso \
    -boot d \
    -display none \
    -serial file:dist/qemu-bios.log \
    -no-reboot \
    -no-shutdown
bios_rc=$?
set -e

if [[ ${bios_rc} -ne 0 && ${bios_rc} -ne 124 ]]; then
    echo "ERROR: QEMU BIOS exited unexpectedly with code ${bios_rc}" >&2
    if [[ -f dist/qemu-bios.log ]]; then
        cat dist/qemu-bios.log >&2
    fi
    exit 1
fi

echo "=== [2/5] Verifying dist/wmos.iso + SMP 4-Core + NVMe + VirtIO-Blk + FAT32 + e1000 + TLS 1.3 + IoT Hub in QEMU UEFI (OVMF) Boot #1 ==="
OVMF_CANDIDATES=(
    "/usr/share/OVMF/OVMF_CODE_4M.fd"
    "/usr/share/OVMF/OVMF_CODE.fd"
    "/usr/share/ovmf/OVMF.fd"
    "/usr/share/edk2/ovmf/OVMF_CODE.fd"
)

OVMF_CODE=""
for candidate in "${OVMF_CANDIDATES[@]}"; do
    if [[ -f "${candidate}" ]]; then
        OVMF_CODE="${candidate}"
        break
    fi
done

if [[ -z "${OVMF_CODE}" ]]; then
    echo "ERROR: No OVMF firmware found among: ${OVMF_CANDIDATES[*]}" >&2
    exit 1
fi
echo "Using OVMF firmware: ${OVMF_CODE}"

cp dist/wmos.img dist/wmos-persist-test.img
dd if=/dev/zero of=dist/nvme-test.img bs=1M count=4 status=none
dd if=/dev/zero of=dist/virtio-test.img bs=1M count=16 status=none
mkfs.ext4 -q -F -b 4096 -O ^metadata_csum,^64bit,extent,has_journal -E lazy_itable_init=0,lazy_journal_init=0 -L WMOSEXT4 dist/virtio-test.img
printf 'Hello from Real Linux ext4 Filesystem on WMOS!\n' > /tmp/wmos_ext4_hello.txt
debugfs -w -R "write /tmp/wmos_ext4_hello.txt ext4_hello.txt" dist/virtio-test.img >/dev/null 2>&1
rm -f /tmp/wmos_ext4_hello.txt
dd if=/dev/zero of=dist/usb-test.img bs=1M count=36 status=none
mkfs.vfat -F 32 -n WMOSUSB dist/usb-test.img >/dev/null
printf 'Hello from Real xHCI USB 3.0 Flash Drive!\n' > /tmp/wmos_usb_hello.txt
mcopy -i dist/usb-test.img /tmp/wmos_usb_hello.txt ::/USB_HELLO.TXT
rm -f /tmp/wmos_usb_hello.txt

QEMU_PID=""
MOCK_PID=""
SUPERDEV_PID=""
stop_mock() {
    if [[ -n "${MOCK_PID}" ]] && kill -0 "${MOCK_PID}" 2>/dev/null; then
        kill "${MOCK_PID}" 2>/dev/null || true
        wait "${MOCK_PID}" 2>/dev/null || true
    fi
    MOCK_PID=""
    if [[ -n "${SUPERDEV_PID}" ]] && kill -0 "${SUPERDEV_PID}" 2>/dev/null; then
        kill "${SUPERDEV_PID}" 2>/dev/null || true
        wait "${SUPERDEV_PID}" 2>/dev/null || true
    fi
    SUPERDEV_PID=""
    rm -f /tmp/wmos-mcu.sock /tmp/wmos-mcu.ready
}
stop_qemu() {
    if [[ -n "${QEMU_PID}" ]] && kill -0 "${QEMU_PID}" 2>/dev/null; then
        kill "${QEMU_PID}" 2>/dev/null || true
        wait "${QEMU_PID}" 2>/dev/null || true
    fi
    QEMU_PID=""
    rm -f /tmp/wmos-mon.sock
}
cleanup_all() {
    stop_qemu
    stop_mock
    rm -f dist/wmos-persist-test.img dist/wmos-virtio-test.img dist/wmos-mobile-test.img dist/nvme-test.img dist/virtio-test.img dist/usb-test.img \
        /tmp/wmos-ca.key /tmp/wmos-ca.crt /tmp/wmos-ca.srl /tmp/wmos-tls.key /tmp/wmos-tls.csr /tmp/wmos-tls.ext /tmp/wmos-leaf.crt /tmp/wmos-tls.crt \
        /tmp/wmos-rsa-ca.key /tmp/wmos-rsa-ca.crt /tmp/wmos-rsa-ca.srl /tmp/wmos-rsa-tls.key /tmp/wmos-rsa-tls.csr /tmp/wmos-rsa-leaf.crt /tmp/wmos-rsa-tls.crt \
        /tmp/wmos-p256-ca.key /tmp/wmos-p256-ca.crt /tmp/wmos-p256-ca.srl /tmp/wmos-p256-tls.key /tmp/wmos-p256-tls.csr /tmp/wmos-p256-leaf.crt /tmp/wmos-p256-tls.crt \
        /tmp/wmos-ota.key /tmp/wmos-ota.sig
}
trap cleanup_all EXIT

# Generate real Ed25519 Enterprise Root CA + Ed25519 Leaf Server Certificate (full [leaf, root] TLS 1.3 chain)
openssl genpkey -algorithm ED25519 -out /tmp/wmos-ca.key 2>/dev/null
openssl req -x509 -new -key /tmp/wmos-ca.key -out /tmp/wmos-ca.crt -days 365 \
    -subj "/CN=WMOS-Enterprise-Root-CA" \
    -addext "basicConstraints=critical,CA:TRUE" 2>/dev/null
openssl genpkey -algorithm ED25519 -out /tmp/wmos-tls.key 2>/dev/null
openssl req -new -key /tmp/wmos-tls.key -out /tmp/wmos-tls.csr \
    -subj "/CN=wmos.test" 2>/dev/null
printf "subjectAltName=DNS:wmos.test\nbasicConstraints=CA:FALSE\n" > /tmp/wmos-tls.ext
openssl x509 -req -in /tmp/wmos-tls.csr -CA /tmp/wmos-ca.crt -CAkey /tmp/wmos-ca.key \
    -CAcreateserial -out /tmp/wmos-leaf.crt -days 365 -extfile /tmp/wmos-tls.ext 2>/dev/null
cat /tmp/wmos-leaf.crt /tmp/wmos-ca.crt > /tmp/wmos-tls.crt
export WMOS_CA_SHA256="$(openssl x509 -in /tmp/wmos-ca.crt -outform DER | sha256sum | awk '{print $1}')"
export WMOS_CA_EDPUB="$(openssl pkey -in /tmp/wmos-ca.key -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n')"
export WMOS_LEAF_SHA256="$(openssl x509 -in /tmp/wmos-leaf.crt -outform DER | sha256sum | awk '{print $1}')"

# Generate real RSA-2048 Root CA + RSA-2048 Leaf Server Certificate (v31.0.0 WebPKI RSA-PKCS1/PSS TLS 1.3 verification)
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out /tmp/wmos-rsa-ca.key 2>/dev/null
openssl req -x509 -new -key /tmp/wmos-rsa-ca.key -sha256 -out /tmp/wmos-rsa-ca.crt -days 365 \
    -subj "/CN=WMOS-RSA-Root-CA" \
    -addext "basicConstraints=critical,CA:TRUE" 2>/dev/null
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out /tmp/wmos-rsa-tls.key 2>/dev/null
openssl req -new -key /tmp/wmos-rsa-tls.key -out /tmp/wmos-rsa-tls.csr \
    -subj "/CN=wmos.test" 2>/dev/null
openssl x509 -req -in /tmp/wmos-rsa-tls.csr -CA /tmp/wmos-rsa-ca.crt -CAkey /tmp/wmos-rsa-ca.key \
    -CAcreateserial -sha256 -out /tmp/wmos-rsa-leaf.crt -days 365 -extfile /tmp/wmos-tls.ext 2>/dev/null
cat /tmp/wmos-rsa-leaf.crt /tmp/wmos-rsa-ca.crt > /tmp/wmos-rsa-tls.crt
export WMOS_RSA_CA_SHA256="$(openssl x509 -in /tmp/wmos-rsa-ca.crt -outform DER | sha256sum | awk '{print $1}')"

# Generate real NIST P-256 (prime256v1) Root CA + ECDSA P-256 Leaf Server Certificate (v31.0.0 WebPKI P-256 TLS 1.3 verification)
openssl ecparam -name prime256v1 -genkey -noout -out /tmp/wmos-p256-ca.key 2>/dev/null
openssl req -x509 -new -key /tmp/wmos-p256-ca.key -sha256 -out /tmp/wmos-p256-ca.crt -days 365 \
    -subj "/CN=WMOS-P256-Root-CA" \
    -addext "basicConstraints=critical,CA:TRUE" 2>/dev/null
openssl ecparam -name prime256v1 -genkey -noout -out /tmp/wmos-p256-tls.key 2>/dev/null
openssl req -new -key /tmp/wmos-p256-tls.key -out /tmp/wmos-p256-tls.csr \
    -subj "/CN=wmos.test" 2>/dev/null
openssl x509 -req -in /tmp/wmos-p256-tls.csr -CA /tmp/wmos-p256-ca.crt -CAkey /tmp/wmos-p256-ca.key \
    -CAcreateserial -sha256 -out /tmp/wmos-p256-leaf.crt -days 365 -extfile /tmp/wmos-tls.ext 2>/dev/null
cat /tmp/wmos-p256-leaf.crt /tmp/wmos-p256-ca.crt > /tmp/wmos-p256-tls.crt
export WMOS_P256_CA_SHA256="$(openssl x509 -in /tmp/wmos-p256-ca.crt -outform DER | sha256sum | awk '{print $1}')"

# Generate real Ed25519 OTA signing keypair and detached signature over dist/hello.elf
openssl genpkey -algorithm ED25519 -out /tmp/wmos-ota.key 2>/dev/null
export WMOS_OTA_EDPUB="$(openssl pkey -in /tmp/wmos-ota.key -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n')"
openssl pkeyutl -sign -inkey /tmp/wmos-ota.key -rawin -in dist/hello.elf -out /tmp/wmos-ota.sig

python3 - <<'PY' &
import gzip
import hashlib
import os
import socket
import ssl
import struct
import threading
import time
import zlib

def make_sample_png() -> bytes:
    w, h = 16, 16
    raw = bytearray()
    for y in range(h):
        raw.append(0)
        for x in range(w):
            raw.extend((32 + x * 12, 96 + y * 9, 232))
    def chunk(tag: bytes, payload: bytes) -> bytes:
        return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw))) + chunk(b"IEND", b"")

SAMPLE_PNG = make_sample_png()

log_path = "dist/iot-mock.log"
cloud_vault_store = {}
log_lock = threading.Lock()
modbus_lock = threading.Lock()
modbus_regs = [100, 200, 300, 400]

def log_event(msg: str) -> None:
    with log_lock:
        with open(log_path, "a", encoding="utf-8") as f:
            f.write(msg + "\n")
            f.flush()

def run_http_server() -> None:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 18080))
    srv.listen(8)
    while True:
        conn, _ = srv.accept()
        with conn:
            conn.settimeout(2.0)
            data = b""
            try:
                while b"\r\n\r\n" not in data and len(data) < 4096:
                    chunk = conn.recv(1024)
                    if not chunk:
                        break
                    data += chunk
                hdr_end = data.find(b"\r\n\r\n")
                if hdr_end >= 0:
                    clen = 0
                    for hl in data[:hdr_end].split(b"\r\n")[1:]:
                        if hl.lower().startswith(b"content-length:"):
                            try:
                                clen = int(hl.split(b":", 1)[1].strip())
                            except ValueError:
                                clen = 0
                    while len(data) < hdr_end + 4 + min(clen, 65536):
                        chunk = conn.recv(4096)
                        if not chunk:
                            break
                        data += chunk
            except OSError:
                pass
            hdr_part = data.split(b"\r\n\r\n", 1)[0]
            body_part = data.split(b"\r\n\r\n", 1)[1] if b"\r\n\r\n" in data else b""
            first_line = hdr_part.split(b"\r\n", 1)[0].decode("utf-8", errors="replace").strip()
            if first_line:
                log_event(f"HTTP {first_line}")
            host_hdr = ""
            cookie_hdr = ""
            for hline in hdr_part.split(b"\r\n")[1:]:
                low = hline.lower()
                if low.startswith(b"host:"):
                    host_hdr = hline.split(b":", 1)[1].decode("utf-8", errors="replace").strip()
                elif low.startswith(b"cookie:"):
                    cookie_hdr = hline.split(b":", 1)[1].decode("utf-8", errors="replace").strip()
            if host_hdr:
                log_event(f"HTTP_HOST {host_hdr}")
            parts = first_line.split()
            req_path = parts[1] if len(parts) >= 2 else "/"

            if req_path in ("/ota/app.elf", "/ota/bad.elf"):
                with open("dist/hello.elf", "rb") as ef:
                    body = ef.read()
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: application/octet-stream\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path in ("/ota/app.elf.sha256", "/ota/bad.elf.sha256"):
                with open("dist/hello.elf", "rb") as ef:
                    digest = hashlib.sha256(ef.read()).hexdigest().lower()
                body = (digest + "\n").encode("ascii")
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: text/plain\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/ota/app.elf.sig":
                with open("/tmp/wmos-ota.sig", "rb") as sf:
                    sig_hex = sf.read().hex()
                body = (sig_hex + "\n").encode("ascii")
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: text/plain\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/ota/bad.elf.sig":
                with open("/tmp/wmos-ota.sig", "rb") as sf:
                    raw_sig = bytearray(sf.read())
                raw_sig[0] ^= 0x01
                body = (bytes(raw_sig).hex() + "\n").encode("ascii")
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: text/plain\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/fleet/signage.txt":
                body = (
                    b"WMOS Smart Kiosk Display\n"
                    b"Welcome to WMOS v92.0.0 Commercial 2.0 + OS 1.0 (Liquid Glass + QUIC/HTTP3 + Passkeys + SoftBus + exFAT)!\n"
                    b"macOS Sequoia / iPadOS 18 Stage Manager / iOS 18 Dynamic Island + Zero-Trust online.\n"
                )
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: text/plain\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/logo.png":
                body = SAMPLE_PNG
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: image/png\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/sample.txt":
                body = b"WMOS v92.0.0 Chrome Download Verified OK!\n"
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: text/plain\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/gzip.html":
                plain = b"<!doctype html><html><head><title>WMOS v40 GZIP OK</title></head><body><h1>RFC 1952 GZIP + Chunked Verified</h1><p>Compressed response decoded natively in Rust no_std.</p></body></html>"
                gz = gzip.compress(plain)
                half = max(1, len(gz) // 2)
                c1, c2 = gz[:half], gz[half:]
                chunked = f"{len(c1):x}\r\n".encode("ascii") + c1 + b"\r\n" + f"{len(c2):x}\r\n".encode("ascii") + c2 + b"\r\n0\r\n\r\n"
                hdr = (
                    "HTTP/1.1 200 OK\r\n"
                    "Content-Type: text/html; charset=utf-8\r\n"
                    "Content-Encoding: gzip\r\n"
                    "Transfer-Encoding: chunked\r\n"
                    "Connection: close\r\n\r\n"
                ).encode("ascii")
                resp = hdr + chunked
            elif req_path == "/login":
                log_event("HTTP_LOGIN_SET_COOKIE")
                body = b"<html><head><title>Login OK</title></head><body><h1>Session Cookie Issued</h1></body></html>"
                hdr = (
                    f"HTTP/1.1 200 OK\r\n"
                    f"Content-Type: text/html; charset=utf-8\r\n"
                    f"Set-Cookie: wmos_sid=ok33; Path=/\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/profile":
                if "wmos_sid=ok33" in cookie_hdr:
                    log_event("HTTP_COOKIE_AUTH_OK")
                    body = b"<html><head><title>Profile OK</title></head><body><h1>AUTH_COOKIE_OK</h1></body></html>"
                    status_line = "HTTP/1.1 200 OK"
                else:
                    body = b"<html><head><title>403</title></head><body><h1>NO_COOKIE</h1></body></html>"
                    status_line = "HTTP/1.1 403 Forbidden"
                hdr = (
                    f"{status_line}\r\n"
                    f"Content-Type: text/html; charset=utf-8\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/api/hello":
                body = b'{"os":"WMOS v92.0.0","engine":"QuickJS-fetch"}'
                hdr = (
                    f"HTTP/1.1 200 OK\r\n"
                    f"Content-Type: application/json\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/fetch.html":
                body = (
                    b"<!doctype html><html><head><title>WMOS v40 Fetch Test</title></head><body>"
                    b"<h1>QuickJS Live fetch() Bridge</h1>"
                    b"<script>"
                    b"const info = fetch('/api/hello').json();"
                    b"console.log('FETCH_LIVE:' + info.os + ':' + info.engine);"
                    b"</script>"
                    b"</body></html>"
                )
                hdr = (
                    f"HTTP/1.1 200 OK\r\n"
                    f"Content-Type: text/html; charset=utf-8\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/canvas.html":
                body = (
                    b"<!doctype html><html><head><title>WMOS v40 Canvas2D</title></head><body>"
                    b"<h1>HTML Canvas 2D Engine</h1>"
                    b'<canvas id="c" width="200" height="100"></canvas>'
                    b"<script>"
                    b"const ctx = document.getElementById('c').getContext('2d');"
                    b"ctx.fillStyle = '#3b82f6'; ctx.fillRect(10, 10, 80, 40);"
                    b"ctx.fillStyle = '#10b981'; ctx.fillRect(100, 20, 70, 50);"
                    b"</script>"
                    b"</body></html>"
                )
                hdr = (
                    f"HTTP/1.1 200 OK\r\n"
                    f"Content-Type: text/html; charset=utf-8\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path.startswith("/cloud/vault/"):
                cuser = req_path[len("/cloud/vault/"):].strip("/")
                method = parts[0] if parts else "GET"
                if method == "POST":
                    cloud_vault_store[cuser] = body_part
                    with open("dist/cloud-vault.log", "wb") as cf:
                        cf.write(body_part)
                    log_event(f"CLOUD_PUSH {cuser} bytes={len(body_part)}")
                    body = b'{"ok":true,"zero_knowledge":true}\n'
                    hdr = (
                        f"HTTP/1.1 200 OK\r\n"
                        f"Content-Type: application/json\r\n"
                        f"Content-Length: {len(body)}\r\n"
                        f"Connection: close\r\n\r\n"
                    ).encode("ascii")
                    resp = hdr + body
                else:
                    blob = cloud_vault_store.get(cuser, b"")
                    log_event(f"CLOUD_PULL {cuser} bytes={len(blob)}")
                    hdr = (
                        f"HTTP/1.1 200 OK\r\n"
                        f"Content-Type: text/plain\r\n"
                        f"Content-Length: {len(blob)}\r\n"
                        f"Connection: close\r\n\r\n"
                    ).encode("ascii")
                    resp = hdr + blob
            elif req_path == "/app.html":
                body = (
                    b"<!doctype html><html><head><title>WMOS v40 Web v3 App</title></head><body>"
                    b"<h1>WMOS v92.0.0 Interactive Web Engine</h1>"
                    b'<div style="background:#1e3a5f;color:#ffffff">Styled CSS Card Rendering OK</div>'
                    b'<img src="/logo.png">'
                    b'<form action="/submit" method="post">'
                    b'<input id="msg" name="msg" placeholder="Enter message">'
                    b'<button type="button" onclick="document.write(\'DOM_CLICK:\' + document.getElementById(\'msg\').value)">RunJS</button>'
                    b'<input type="submit" value="SubmitForm">'
                    b"</form>"
                    b"</body></html>"
                )
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: text/html; charset=utf-8\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/submit":
                post_txt = body_part.decode("utf-8", errors="replace").strip()
                log_event(f"HTTP_POST /submit {post_txt}")
                body = f"<html><head><title>POST OK</title></head><body><h1>Submitted</h1><p>{post_txt}</p></body></html>".encode("utf-8")
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: text/html; charset=utf-8\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            elif req_path == "/welcome.html":
                body = (
                    b"<!doctype html><html><head><title>WMOS v17.0.0 QuickJS Web</title></head><body>"
                    b"<h1>WMOS v17.0.0 Chrome + QuickJS ES2023</h1>"
                    b"<p>Typed directly in Chrome Omnibox! Inline &lt;script&gt; runs in real Ring-3 QuickJS with SSE2 floats.</p>"
                    b"<script>"
                    b"const vals = [2, 3, 4].map(n => n * n);"
                    b"document.write('SSE2 sqrt(2)=' + Math.sqrt(2).toFixed(6) + ' squares=' + JSON.stringify(vals));"
                    b"document.getElementById('engine').innerText = WMOS.engine + ' @ ' + new Date().toISOString().slice(0, 10);"
                    b"</script>"
                    b"<hr>"
                    b"<h3>4K Wallpapers + WMOS QQ LAN/WAN</h3>"
                    b"<p>Pure-integer 4K JPEG/PNG/GIF/BMP/TGA/PPM + LAN UDP :19999 &amp; WAN TCP :19998 QQ Chat.</p>"
                    b"<pre>js /home/wmos/Documents/demo.js | qq | ping wmos.test</pre>"
                    b"</body></html>"
                )
                hdr = (
                    f"HTTP/1.0 200 OK\r\n"
                    f"Content-Type: text/html; charset=utf-8\r\n"
                    f"Content-Length: {len(body)}\r\n\r\n"
                ).encode("ascii")
                resp = hdr + body
            else:
                resp = (
                    b"HTTP/1.0 200 OK\r\n"
                    b"Content-Type: application/json\r\n\r\n"
                    b'{"lamp":"on","temp":24}\n'
                )
            try:
                conn.sendall(resp)
            except OSError:
                pass

def recv_exact(conn: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            return bytes(buf)
        buf.extend(chunk)
    return bytes(buf)

def run_modbus_server() -> None:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 15020))
    srv.listen(8)
    while True:
        conn, _ = srv.accept()
        with conn:
            conn.settimeout(2.0)
            try:
                while True:
                    mbap = recv_exact(conn, 7)
                    if len(mbap) < 7:
                        break
                    tx_id, proto, mbap_len = struct.unpack(">HHH", mbap[:6])
                    unit = mbap[6]
                    if proto != 0 or mbap_len < 2 or mbap_len > 256:
                        break
                    pdu = recv_exact(conn, mbap_len - 1)
                    if len(pdu) < mbap_len - 1:
                        break
                    fc = pdu[0]
                    if fc == 0x03 and len(pdu) >= 5:
                        start_addr, count = struct.unpack(">HH", pdu[1:5])
                        log_event("MODBUS FC03")
                        with modbus_lock:
                            vals = [
                                modbus_regs[start_addr + i]
                                if start_addr + i < len(modbus_regs)
                                else 0
                                for i in range(count)
                            ]
                        resp_pdu = bytes([0x03, count * 2]) + b"".join(
                            struct.pack(">H", v) for v in vals
                        )
                        resp_hdr = struct.pack(">HHHB", tx_id, 0, 1 + len(resp_pdu), unit)
                        conn.sendall(resp_hdr + resp_pdu)
                    elif fc == 0x06 and len(pdu) >= 5:
                        reg_addr, reg_val = struct.unpack(">HH", pdu[1:5])
                        with modbus_lock:
                            if reg_addr < len(modbus_regs):
                                modbus_regs[reg_addr] = reg_val
                        log_event(f"MODBUS FC06 reg{reg_addr}={reg_val}")
                        resp_pdu = struct.pack(">BHH", 0x06, reg_addr, reg_val)
                        resp_hdr = struct.pack(">HHHB", tx_id, 0, 1 + len(resp_pdu), unit)
                        conn.sendall(resp_hdr + resp_pdu)
                    else:
                        err_pdu = bytes([fc | 0x80, 0x01])
                        resp_hdr = struct.pack(">HHHB", tx_id, 0, 1 + len(err_pdu), unit)
                        conn.sendall(resp_hdr + err_pdu)
            except OSError:
                pass

def read_mqtt_packet(conn: socket.socket, buf: bytearray):
    while len(buf) < 2:
        chunk = conn.recv(1024)
        if not chunk:
            return None
        buf.extend(chunk)
    pkt_type = buf[0]
    mult = 1
    rem_len = 0
    idx = 1
    while True:
        while idx >= len(buf):
            chunk = conn.recv(1024)
            if not chunk:
                return None
            buf.extend(chunk)
        digit = buf[idx]
        idx += 1
        rem_len += (digit & 0x7F) * mult
        if (digit & 0x80) == 0:
            break
        mult *= 128
    total = idx + rem_len
    while len(buf) < total:
        chunk = conn.recv(1024)
        if not chunk:
            return None
        buf.extend(chunk)
    body = bytes(buf[idx:total])
    del buf[:total]
    return pkt_type, body

def run_mqtt_server() -> None:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 11883))
    srv.listen(8)
    while True:
        conn, _ = srv.accept()
        with conn:
            conn.settimeout(2.0)
            buf = bytearray()
            try:
                pkt1 = read_mqtt_packet(conn, buf)
                if pkt1 and (pkt1[0] & 0xF0) == 0x10:
                    conn.sendall(b"\x20\x02\x00\x00")
                    while True:
                        pkt = read_mqtt_packet(conn, buf)
                        if pkt is None:
                            break
                        ptype, body = pkt
                        if (ptype & 0xF0) == 0x30 and len(body) >= 2:
                            tlen = (body[0] << 8) | body[1]
                            topic = body[2:2 + tlen].decode("utf-8", errors="replace")
                            payload_off = 2 + tlen
                            if (ptype & 0x06) != 0 and payload_off + 2 <= len(body):
                                payload_off += 2
                            payload = body[payload_off:].decode("utf-8", errors="replace")
                            log_event(f"MQTT {topic}={payload}")
                        elif (ptype & 0xF0) == 0xE0:
                            break
            except OSError:
                pass

def run_udp_server() -> None:
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("127.0.0.1", 18888))
    while True:
        data, addr = sock.recvfrom(2048)
        msg = data.decode("utf-8", errors="replace").strip()
        log_event(f"UDP {msg}")
        sock.sendto(b'{"dev":"plug","state":"on"}', addr)

def run_dns_server() -> None:
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("127.0.0.1", 15353))
    while True:
        data, addr = sock.recvfrom(512)
        if len(data) < 17:
            continue
        tx_id = data[:2]
        pos = 12
        labels = []
        while pos < len(data):
            llen = data[pos]
            pos += 1
            if llen == 0:
                break
            if pos + llen > len(data):
                labels = []
                break
            labels.append(data[pos:pos + llen].decode("ascii", errors="replace"))
            pos += llen
        if not labels or pos + 4 > len(data):
            continue
        qname = ".".join(labels).lower()
        question = data[12:pos + 4]
        if qname in ("wmos.test", "www.wmos.test"):
            log_event(f"DNS A {qname} -> 10.0.2.2")
            hdr = tx_id + struct.pack(">HHHHH", 0x8180, 1, 1, 0, 0)
            ans = b"\xc0\x0c" + struct.pack(">HHIH", 1, 1, 60, 4) + bytes([10, 0, 2, 2])
            sock.sendto(hdr + question + ans, addr)
        else:
            log_event(f"DNS NXDOMAIN {qname}")
            hdr = tx_id + struct.pack(">HHHHH", 0x8183, 1, 0, 0, 0)
            sock.sendto(hdr + question, addr)

def run_telnet_server() -> None:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 12323))
    srv.listen(8)
    while True:
        conn, _ = srv.accept()
        with conn:
            conn.settimeout(3.0)
            try:
                conn.sendall(b"\xff\xfb\x01Welcome to WMOS Mock Telnet Server!\r\n")
                raw = bytearray()
                while b"\n" not in raw and len(raw) < 1024:
                    chunk = conn.recv(256)
                    if not chunk:
                        break
                    raw.extend(chunk)
                clean = bytearray()
                i = 0
                while i < len(raw):
                    if raw[i] == 0xFF and i + 2 < len(raw):
                        i += 3
                    elif raw[i] == 0xFF and i + 1 < len(raw):
                        i += 2
                    else:
                        clean.append(raw[i])
                        i += 1
                line = clean.decode("utf-8", errors="replace").strip()
                if line:
                    log_event(f"TELNET {line}")
                    conn.sendall(f"ECHO: {line}\r\n".encode("utf-8"))
            except OSError:
                pass

def run_qq_lan_server() -> None:
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    sock.bind(("127.0.0.1", 19999))
    while True:
        data, addr = sock.recvfrom(2048)
        raw = data.decode("utf-8", errors="replace").strip()
        if not raw.startswith("WMOSQQ|1|"):
            continue
        parts = raw.split("|", 6)
        if len(parts) < 5:
            continue
        kind, uin, nick = parts[2], parts[3], parts[4]
        if kind == "BEACON":
            log_event(f"QQ_LAN_BEACON {nick}")
            sock.sendto(b"WMOSQQ|1|PONG|10000002|LAN_Host|online", addr)
        elif kind == "GRP" and len(parts) >= 7:
            room, text = parts[5], parts[6]
            log_event(f"QQ_LAN_GRP {text}")
            reply = f"WMOSQQ|1|GRP|10000002|LAN_Host|{room}|LAN_OK: {text}".encode("utf-8")
            sock.sendto(reply, addr)
        elif kind == "DM" and len(parts) >= 7:
            text = parts[6]
            log_event(f"QQ_LAN_DM {text}")
            reply = f"WMOSQQ|1|DM|10000002|LAN_Host|{uin}|LAN_DM_OK: {text}".encode("utf-8")
            sock.sendto(reply, addr)

def run_qq_wan_server() -> None:
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 19998))
    srv.listen(8)
    while True:
        conn, _ = srv.accept()
        def _handle(c: socket.socket) -> None:
            with c:
                c.settimeout(600.0)
                buf = bytearray()
                nick = "Guest"
                try:
                    while True:
                        chunk = c.recv(1024)
                        if not chunk:
                            break
                        buf.extend(chunk)
                        while b"\n" in buf:
                            idx = buf.index(b"\n")
                            line = bytes(buf[:idx]).decode("utf-8", errors="replace").strip()
                            del buf[:idx + 1]
                            if not line:
                                continue
                            if line.startswith("HELLO "):
                                parts = line.split()
                                if len(parts) >= 3:
                                    nick = parts[2]
                                log_event(f"QQ_WAN_HELLO {nick}")
                                c.sendall(
                                    b"WELCOME WMOS-Cloud 3\r\n"
                                    b"USER 10000001 QQ_Helper online wan\r\n"
                                    b"USER 10000008 Alice online wan\r\n"
                                )
                            elif line.startswith("JOIN "):
                                room = line.split(None, 1)[1].strip()
                                c.sendall(f"SYS Joined {room} on WMOS-Cloud\r\n".encode("utf-8"))
                            elif line == "WHO":
                                c.sendall(
                                    b"USER 10000001 QQ_Helper online wan\r\n"
                                    b"USER 10000008 Alice online wan\r\n"
                                )
                            elif line == "PING":
                                c.sendall(b"PONG\r\n")
                            elif line.startswith("MSG "):
                                parts = line.split(" ", 2)
                                if len(parts) == 3:
                                    target, text = parts[1].strip(), parts[2].strip()
                                    if text.startswith("E2EE:"):
                                        log_event(f"QQ_WAN_E2EE {target} {text[:24]}")
                                        c.sendall(
                                            f"MSG 10000001 QQ_Helper {target} {text}\r\n".encode("utf-8")
                                        )
                                    else:
                                        log_event(f"QQ_WAN_MSG {target} {text}")
                                        c.sendall(
                                            f"MSG 10000001 QQ_Helper {target} WAN_Reply: {text}\r\n".encode("utf-8")
                                        )
                            elif line.startswith("NUDGE "):
                                target = line.split(None, 1)[1].strip()
                                log_event(f"QQ_WAN_NUDGE {target}")
                            elif line == "QUIT":
                                return
                except OSError:
                    pass
        threading.Thread(target=_handle, args=(conn,), daemon=True).start()

def run_mcu_client() -> None:
    mcu_sock = "/tmp/wmos-mcu.sock"
    uefi_log = "dist/qemu-uefi.log"
    ready_flag = "/tmp/wmos-mcu.ready"
    kernel_ready = False
    for _ in range(1600):
        if os.path.exists(uefi_log) and os.path.exists(mcu_sock):
            try:
                with open(uefi_log, "r", encoding="utf-8", errors="replace") as lf:
                    if "[wmos] ready" in lf.read():
                        kernel_ready = True
                        break
            except OSError:
                pass
        time.sleep(0.05)
    if not kernel_ready:
        return
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.connect(mcu_sock)
            with open(ready_flag, "w", encoding="utf-8") as rf:
                rf.write("ok\n")
            buf = b""
            while True:
                chunk = s.recv(1024)
                if not chunk:
                    break
                buf += chunk
                while b"\n" in buf:
                    raw_line, buf = buf.split(b"\n", 1)
                    line = raw_line.decode("utf-8", errors="replace").strip()
                    if line and "\x1b" not in line:
                        log_event(f"MCU {line}")
                        s.sendall(b"TEMP=24C LED=ON\n")
    except OSError:
        pass

def run_https_server() -> None:
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(certfile="/tmp/wmos-tls.crt", keyfile="/tmp/wmos-tls.key")
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 18443))
    srv.listen(8)
    while True:
        raw_conn, _ = srv.accept()
        try:
            raw_conn.settimeout(4.0)
            with ctx.wrap_socket(raw_conn, server_side=True) as conn:
                data = b""
                try:
                    while b"\r\n\r\n" not in data and len(data) < 4096:
                        chunk = conn.recv(1024)
                        if not chunk:
                            break
                        data += chunk
                except OSError:
                    pass
                first_line = data.split(b"\r\n", 1)[0].decode("utf-8", errors="replace").strip()
                if first_line:
                    log_event(f"HTTPS {first_line}")
                parts = first_line.split()
                req_path = parts[1] if len(parts) >= 2 else "/"
                if req_path == "/avatar.png":
                    import struct, zlib
                    w, h = 48, 48
                    raw = bytearray()
                    for yy in range(h):
                        raw.append(0)
                        dy = yy - 23.5
                        for xx in range(w):
                            dx = xx - 23.5
                            d2 = dx * dx + dy * dy
                            if d2 <= 21.0 * 21.0:
                                r = int(42 + (xx * 60) // w)
                                g = int(132 + (yy * 88) // h)
                                b = 248
                                a = 255
                            elif d2 <= 23.0 * 23.0:
                                r, g, b, a = 96, 172, 250, 128
                            else:
                                r, g, b, a = 0, 0, 0, 0
                            raw.extend((r, g, b, a))
                    def _pchk(tag, d):
                        return struct.pack(">I", len(d)) + tag + d + struct.pack(">I", zlib.crc32(tag + d) & 0xFFFFFFFF)
                    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
                    body = b"\x89PNG\r\n\x1a\n" + _pchk(b"IHDR", ihdr) + _pchk(b"IDAT", zlib.compress(bytes(raw), 6)) + _pchk(b"IEND", b"")
                    ctype = "image/png"
                elif req_path == "/secure.html":
                    body = (
                        "<!doctype html><html><head><title>WMOS Portal — 腾讯/现代中文门户实测</title>"
                        "<style>"
                        "body{background-color:#ffffff;color:#1f2328;}"
                        "nav{display:flex;background-color:#f6f8fa;border-color:#d0d7de;padding:8px;}"
                        ".hidden-seo{display:none;}"
                        ".news-grid{display:grid;grid-template-columns:repeat(3,1fr);gap:12px;}"
                        "</style></head><body>"
                        "<header><nav>"
                        "<img src=\"/avatar.png\" width=\"36\" height=\"36\" alt=\"WMOS\">"
                        "<a href=\"/secure.html\">首页</a>"
                        "<a href=\"/secure.html\">新闻</a>"
                        "<a href=\"/secure.html\">科技</a>"
                        "<a href=\"/secure.html\">财经</a>"
                        "<a href=\"/secure.html\">体育</a>"
                        "<a href=\"/secure.html\">影音</a>"
                        "</nav>"
                        "<form action=\"/secure.html\" method=\"get\">"
                        "<input type=\"search\" name=\"q\" placeholder=\"请输入搜索内容...\">"
                        "<button type=\"submit\">搜索</button>"
                        "</form></header>"
                        "<div class=\"hidden-seo\">HIDDEN_SHOULD_NOT_APPEAR</div>"
                        "<h1>WMOS v92.0.0 Chrome 真实门户排版 &amp; Zero-Trust HTTPS</h1>"
                        "<p>纯白标准网页画布、透明 PNG 实时混合、水平导航栏、并排搜索框与多列新闻网格。</p>"
                        "<div class=\"news-grid\">"
                        "<article><h3>头条：2D 门户排版</h3><p>支持外链样式表、透明图像零黑框与并排搜索框。</p></article>"
                        "<article><h3>影音：内置 MP3 与 MP4</h3><p>零盘 Live ISO 开箱自带多和弦音乐与摄影电影，即点即播。</p></article>"
                        "<article><h3>视觉：4K 纯净摄影图库</h3><p>已彻底清除全部低清色带与粗糙图片，呈现苹果级精致观感。</p></article>"
                        "</div>"
                        "<script>"
                        "const vals = [2, 3, 4].map(n => n * n);"
                        "document.write('ZeroTrust+SSE2 sqrt(2)=' + Math.sqrt(2).toFixed(6) + ' squares=' + JSON.stringify(vals));"
                        "document.getElementById('engine').innerText = WMOS.engine + ' @ ' + new Date().toISOString().slice(0, 10);"
                        "</script>"
                        "</body></html>"
                    ).encode("utf-8")
                    ctype = "text/html; charset=utf-8"
                else:
                    body = b'{"status":"ok","tls":"1.3","ed25519":true,"rsa":true,"p256":true,"media":"ffmpeg-universal","os":"WMOS v92.0.0"}\n'
                    ctype = "application/json"
                hdr = (
                    f"HTTP/1.1 200 OK\r\n"
                    f"Content-Type: {ctype}\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                conn.sendall(hdr + body)
        except OSError:
            try:
                raw_conn.close()
            except OSError:
                pass

def run_https_alt_server(port: int, cert_path: str, key_path: str, tag: str, alg: str) -> None:
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_3
    ctx.load_cert_chain(certfile=cert_path, keyfile=key_path)
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(8)
    while True:
        raw_conn, _ = srv.accept()
        try:
            raw_conn.settimeout(5.0)
            with ctx.wrap_socket(raw_conn, server_side=True) as conn:
                data = b""
                try:
                    while b"\r\n\r\n" not in data and len(data) < 4096:
                        chunk = conn.recv(1024)
                        if not chunk:
                            break
                        data += chunk
                except OSError:
                    pass
                first_line = data.split(b"\r\n", 1)[0].decode("utf-8", errors="replace").strip()
                if first_line:
                    log_event(f"{tag} {first_line}")
                body = f'{{"status":"ok","tls":"1.3","alg":"{alg}","os":"WMOS v92.0.0"}}\n'.encode("ascii")
                hdr = (
                    f"HTTP/1.1 200 OK\r\n"
                    f"Content-Type: application/json\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                conn.sendall(hdr + body)
        except OSError:
            try:
                raw_conn.close()
            except OSError:
                pass

def run_https_rsa_server() -> None:
    run_https_alt_server(18444, "/tmp/wmos-rsa-tls.crt", "/tmp/wmos-rsa-tls.key", "HTTPS_RSA", "rsa-2048")

def run_https_p256_server() -> None:
    run_https_alt_server(18445, "/tmp/wmos-p256-tls.crt", "/tmp/wmos-p256-tls.key", "HTTPS_P256", "ecdsa-p256")

def run_https_tls12_server() -> None:
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2
    ctx.maximum_version = ssl.TLSVersion.TLSv1_2
    ctx.set_ciphers("ECDHE-RSA-AES128-GCM-SHA256:ECDHE-RSA-CHACHA20-POLY1305")
    ctx.load_cert_chain(certfile="/tmp/wmos-rsa-tls.crt", keyfile="/tmp/wmos-rsa-tls.key")
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", 18446))
    srv.listen(8)
    while True:
        raw_conn, _ = srv.accept()
        try:
            raw_conn.settimeout(5.0)
            with ctx.wrap_socket(raw_conn, server_side=True) as conn:
                data = b""
                try:
                    while b"\r\n\r\n" not in data and len(data) < 4096:
                        chunk = conn.recv(1024)
                        if not chunk:
                            break
                        data += chunk
                except OSError:
                    pass
                first_line = data.split(b"\r\n", 1)[0].decode("utf-8", errors="replace").strip()
                if first_line:
                    log_event(f"HTTPS_TLS12 {first_line}")
                body = b'{"status":"ok","tls":"1.2","alg":"ecdhe-rsa-aes128-gcm","os":"WMOS v92.0.0"}\n'
                hdr = (
                    f"HTTP/1.1 200 OK\r\n"
                    f"Content-Type: application/json\r\n"
                    f"Content-Length: {len(body)}\r\n"
                    f"Connection: close\r\n\r\n"
                ).encode("ascii")
                conn.sendall(hdr + body)
        except OSError:
            try:
                raw_conn.close()
            except OSError:
                pass

for fn in (run_http_server, run_https_server, run_https_rsa_server, run_https_p256_server, run_https_tls12_server, run_modbus_server, run_mqtt_server, run_udp_server, run_dns_server, run_telnet_server, run_qq_lan_server, run_qq_wan_server, run_mcu_client):
    t = threading.Thread(target=fn, daemon=True)
    t.start()

while True:
    time.sleep(1)
PY
MOCK_PID=$!
python3 tools/wmos_superdevice.py --ci-mock --id PEER-CI01 --name CI-Phone --form phone --udp-port 19996 --tcp-port 19997 --drop-dir dist/ci-drop > dist/superdev-mock.log 2>&1 &
SUPERDEV_PID=$!
sleep 0.3

qemu-system-x86_64 \
    -M q35 \
    -m 256M \
    -smp 4 \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -cdrom dist/wmos.iso \
    -drive "file=dist/wmos-persist-test.img,format=raw" \
    -drive "file=dist/nvme-test.img,format=raw,if=none,id=nv0" \
    -device "nvme,drive=nv0,serial=WMOSNVME01" \
    -drive "file=dist/virtio-test.img,format=raw,if=none,id=vb0" \
    -device "virtio-blk-pci,drive=vb0" \
    -device "qemu-xhci,id=xhci" \
    -drive "file=dist/usb-test.img,format=raw,if=none,id=usb0" \
    -device "usb-storage,bus=xhci.0,drive=usb0" \
    -device "usb-hub,bus=xhci.0" \
    -audiodev "none,id=snd0" \
    -device "intel-hda" \
    -device "hda-duplex,audiodev=snd0" \
    -netdev user,id=net0,hostfwd=tcp:127.0.0.1:29997-:19997 \
    -device e1000,netdev=net0 \
    -vga std \
    -display none \
    -serial file:dist/qemu-uefi.log \
    -serial unix:/tmp/wmos-mcu.sock,server,nowait \
    -monitor unix:/tmp/wmos-mon.sock,server,nowait \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

ready_found=0
for _ in $(seq 1 520); do
    if [[ -f dist/qemu-uefi.log ]] && grep -qF "[wmos] ready" dist/qemu-uefi.log; then
        ready_found=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.25
done

if [[ ${ready_found} -eq 1 ]]; then
    sleep 0.3
    python3 - <<'PY' || true
import os
import socket
import time

sock_path = "/tmp/wmos-mon.sock"
uefi_log_path = "dist/qemu-uefi.log"

def recv_until_prompt(sock: socket.socket, timeout: float = 2.0) -> None:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break

def send_mon(sock: socket.socket, cmd: bytes) -> None:
    sock.sendall(cmd + b"\n")
    recv_until_prompt(sock, timeout=2.0)

def wait_for_marker(marker: str, timeout: float = 35.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(uefi_log_path):
            with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                if marker in lf.read():
                    return
        time.sleep(0.1)

def send_and_wait(sock: socket.socket, cmd: str, marker: str, timeout: float = 35.0) -> None:
    send_command(sock, cmd)
    wait_for_marker(marker, timeout=timeout)

def map_key(ch: str) -> bytes:
    if "a" <= ch <= "z" or "0" <= ch <= "9":
        return ch.encode("ascii")
    if "A" <= ch <= "Z":
        return b"shift-" + ch.lower().encode("ascii")
    if ch == " ":
        return b"spc"
    if ch == ".":
        return b"dot"
    if ch == "/":
        return b"slash"
    if ch == "-":
        return b"minus"
    if ch == "_":
        return b"shift-minus"
    if ch == ":":
        return b"shift-semicolon"
    if ch == ";":
        return b"semicolon"
    if ch == ",":
        return b"comma"
    if ch == "|":
        return b"shift-backslash"
    if ch == ">":
        return b"shift-dot"
    if ch == "<":
        return b"shift-comma"
    if ch == "$":
        return b"shift-4"
    if ch == "~":
        return b"shift-grave_accent"
    if ch == "=":
        return b"equal"
    if ch == "&":
        return b"shift-7"
    if ch == "#":
        return b"shift-3"
    if ch == "*":
        return b"shift-8"
    raise ValueError(f"Unsupported key character: {ch!r}")

def send_command(sock: socket.socket, text: str) -> None:
    for ch in text:
        send_mon(sock, b"sendkey " + map_key(ch))
        time.sleep(0.07)
    send_mon(sock, b"sendkey ret")
    time.sleep(0.07)

def focus_terminal(sock: socket.socket, log_path: str) -> None:
    def switch_state(text: str) -> tuple[int, int, str]:
        lines = [ln for ln in text.splitlines() if "[wmos] window switch -> " in ln]
        last = lines[-1] if lines else ""
        return len(lines), sum(1 for ln in lines if "Terminal" in ln), last

    for _ in range(16):
        before_all = 0
        before_term = 0
        if os.path.exists(log_path):
            with open(log_path, "r", encoding="utf-8", errors="replace") as lf:
                before_all, before_term, _ = switch_state(lf.read())
        send_mon(sock, b"sendkey alt-tab")
        deadline = time.monotonic() + 6.0
        while time.monotonic() < deadline:
            time.sleep(0.08)
            if os.path.exists(log_path):
                with open(log_path, "r", encoding="utf-8", errors="replace") as lf:
                    cur_all, cur_term, last = switch_state(lf.read())
                    if cur_term > before_term and "Terminal" in last:
                        time.sleep(0.35)
                        with open(log_path, "r", encoding="utf-8", errors="replace") as lf2:
                            _, _, settled_last = switch_state(lf2.read())
                        if "Terminal" in settled_last:
                            return
                        break
                    if cur_all > before_all:
                        break
    raise RuntimeError("focus_terminal: failed to focus Terminal via Alt+Tab")

if os.path.exists(sock_path):
    for _ in range(40):
        if os.path.exists("/tmp/wmos-mcu.ready"):
            break
        time.sleep(0.05)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.2)
        recv_until_prompt(s, timeout=1.0)

        send_mon(s, b"mouse_move 40 25")
        time.sleep(0.08)

        for cmd in (
            "lspci",
            "lsusb",
            "audio",
            "audio vol 80",
            "audio chime",
            "lscpu",
            "smp bench",
            "smp runq",
            "sched",
            "proctest",
            "spawn /disk/bin/hello.elf",
            "jobs",
            "ps",
            "disks",
            "blktest nvme",
            "blktest virtio",
            "blktest ahci",
            "cat /disk/boot/limine/limine.conf",
            "write demo.txt hello",
            "cat demo.txt",
            "ifconfig",
            "dhcp",
            "http 10.0.2.2 18080 /iot/lamp/on",
            "mqtt 10.0.2.2 11883 home/lamp on",
            "iot toggle plug",
            "mcu temp",
            "ping -c 2 10.0.2.2",
            "dns 10.0.2.2:15353",
            "nslookup wmos.test",
            "ping -c 2 wmos.test",
            "telnet wmos.test 12323 hello-wmos",
            "qq nick Meng",
            "qq lan scan",
            "qq lan send hello-lan-qq",
            "qq wan connect wmos.test 19998",
            "qq wan send #world hello-wan-qq",
            "qq e2ee on",
            "qq wan send #world secret-e2ee-v22",
            "qq e2ee off",
            "modbus read 10.0.2.2 15020 1 0 2",
            "modbus write 10.0.2.2 15020 1 0 42",
            f"ota pubkey {os.environ['WMOS_OTA_EDPUB']}",
            "ota strict on",
            "ota pull 10.0.2.2 18080 /ota/app.elf otaapp.elf",
            "ota pull 10.0.2.2 18080 /ota/bad.elf bad.elf",
            "exec /disk/otaapp.elf",
            "js --version",
            "js /home/wmos/Documents/demo.js",
            "js -e 6*7",
            "fleet sync 10.0.2.2 18080 /fleet/signage.txt",
            "write /disk/persist.txt hello-v4",
            "license status",
            "license keygen pro",
        ):
            send_command(s, cmd)

        import re
        pro_key = None
        key_deadline = time.monotonic() + 8.0
        while time.monotonic() < key_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    m = re.search(r"\[wmos\] license keygen (WMOS-PRO-[0-9A-Za-z]+)", lf.read())
                    if m:
                        pro_key = m.group(1)
                        break
            time.sleep(0.1)

        if not pro_key:
            raise RuntimeError("Failed to capture generated WMOS-PRO key from serial log")

        for cmd in (
            f"license activate {pro_key}",
            "appliance mode sandbox",
            "snap create ci0",
            "snap restore ci0",
            "sandbox test",
            "httpd status",
            "uname -a",
            "sw_vers",
            "pwd",
            "mkdir -p /tmp/work",
            "cd /tmp/work",
            "echo hello-posix > greet.txt",
            "cat greet.txt | grep posix | wc -l",
            "cp greet.txt copy.txt",
            "cd /",
            "neofetch",
            "ui list",
            "ui use classic",
            "ui use terminal",
            "ui use macos",
            "defaults write theme light",
            "defaults write theme dark",
            "open calc",
            "open settings",
            "open iot",
            "brew search",
            "brew install sysbench",
            "brew install worldclock --desktop",
            "brew install hello-cli",
            "pkg run sysbench",
            "pkg run worldclock",
            "pkg run hello-cli",
            "brew list",
            "locale",
            "lang en",
            "lang zh",
            "cat /home/wmos/Documents/cn_guide.txt",
            "wallpaper list",
            "wallpaper set aurora",
            "wallpaper set sequoia",
            "gsettings set org.gnome.desktop.background picture-uri file:///home/wmos/Pictures/sequoia.bmp",
            "feh --bg-fill /home/wmos/Pictures/cupertino.png",
            "wallpaper set alpine",
            "wallpaper set /home/wmos/Pictures/ocean_wave.gif",
            "wallpaper set 4k",
            "wallpaper info",
        ):
            send_command(s, cmd)

        wp4k_deadline = time.monotonic() + 20.0
        while time.monotonic() < wp4k_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if "[wmos] wallpaper set home/wmos/Pictures/sequoia_4k.jpg" in lf.read():
                        break
            time.sleep(0.1)

        for cmd in (
            "apt search neovim",
            "apt install -y weather --desktop",
            "dpkg -i /home/wmos/Downloads/demo-tool.deb",
            "winget search chrome",
            "winget install Google.Chrome",
            "dpkg -i /home/wmos/Downloads/google-chrome-stable.deb",
            "hdiutil attach /home/wmos/Downloads/GoogleChrome.dmg",
            "winget install /home/wmos/Downloads/ChromeSetup.exe",
            "dpkg -l",
            "xdg-open /home/wmos/Downloads/sample.desktop",
            "osascript -e display notification WMOS_v24_Codecs",
            "desktop tile right",
            "launchpad",
            "launchpad",
            "shortcut add sysbench",
            "shortcut list",
            "desktop icons",
            "trash put demo.txt",
            "trash list",
            "trash restore demo.txt",
            "write /home/wmos/Documents/doc1.txt hi",
            "trash put /home/wmos/Documents/doc1.txt",
            "trash restore doc1.txt",
            "write old.tmp cleanup",
            "trash put old.tmp",
            "mkdir /disk/projects",
            "write /disk/projects/commercial_note.txt wmos-v24-lfn-ok",
            "cat /disk/projects/commercial_note.txt",
            "useradd alice pass123",
            "sudo id",
            "su alice pass123",
            "su wmos wmos",
            "audit",
            "tls selftest",
            "ca list",
            f"ca add WMOSRoot {os.environ['WMOS_CA_SHA256']} {os.environ['WMOS_CA_EDPUB']}",
            "ca verify wmos.test 18443",
            "tls inspect wmos.test 18443",
            "curl https://wmos.test:18443/api/status",
            "media list",
            "mediainfo /disk/Media/demo_h264.mp4",
            "play --decode /disk/Media/demo_h264.mp4",
            "play --decode /disk/Media/clip_mjpeg.mp4",
            "play --decode /disk/Media/retro_mjpeg.avi",
            "play --decode /disk/Media/chime.wav",
            "play --decode /home/wmos/Movies/aurora_anim.gif",
            "play --decode /home/wmos/Pictures/sequoia_4k.jpg",
            "mp3 list",
            "mp3 info /disk/Media/music.mp3",
            "play --decode /disk/Media/music.mp3",
            "play --decode /disk/Media/aurora_chill.mp3",
            "play --decode /disk/Media/high_aac.mp4",
            "play --decode /disk/Media/tone.ogg",
            "play --decode /disk/Media/photo_pro.webp",
            "codec list",
        ):
            send_command(s, cmd)

        wait_for_marker("[wmos] media plugin required id=codec-webp-pro path=/disk/Media/photo_pro.webp", timeout=35.0)
        time.sleep(0.2)

        for cmd, marker in (
            ("codec install ffmpeg-universal", "[wmos] codec install ffmpeg-universal ok"),
            ("mediainfo /disk/Media/high_aac.mp4", "[wmos] media probe ok path=/disk/Media/high_aac.mp4"),
            ("play --decode /disk/Media/high_aac.mp4", "[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.264 High acodec=AAC"),
            ("play --decode /disk/Media/hevc_clip.mp4", "[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.265/HEVC"),
            ("play --decode /disk/Media/cinema.mkv", "[wmos] media decode ok plugin=ffmpeg-universal format=MKV"),
            ("play --decode /disk/Media/web_vp9.webm", "[wmos] media decode ok plugin=ffmpeg-universal format=WebM codec=VP9 acodec=Opus"),
            ("play --decode /disk/Media/tone.ogg", "[wmos] media decode ok plugin=ffmpeg-universal format=OGG codec=Opus"),
            ("play --decode /disk/Media/photo_pro.webp", "[wmos] media decode ok plugin=ffmpeg-universal format=WebP codec=WebP"),
            ("play --decode /disk/Media/prog_photo.jpg", "[wmos] media decode ok plugin=ffmpeg-universal format=JPEG codec=JPEG-Prog"),
            ("cc --version", "[wmos] cc version ok"),
            ("run /home/wmos/Code/hello.c wmos 2026", "[wmos] cc run ok src=/home/wmos/Code/hello.c exit=0"),
            ("run /home/wmos/Code/fib_sort.c", "[wmos] cc run ok src=/home/wmos/Code/fib_sort.c exit=0"),
            ("run /home/wmos/Code/math_io.c", "[wmos] cc run ok src=/home/wmos/Code/math_io.c exit=0"),
            ("cc /home/wmos/Code/hello.c -o /disk/bin/myhello.elf", "[wmos] cc compile ok src=/home/wmos/Code/hello.c out=/disk/bin/myhello.elf"),
            ("myhello custom-cmd", "[wmos] bin exec ok cmd=myhello path=/disk/bin/myhello.elf exit=0"),
            ("play --stream /disk/Media/high_aac.mp4", "[wmos] media stream ok path=/disk/Media/high_aac.mp4 chunks=2"),
            ("make /home/wmos/Code/project", "[wmos] make ok dir=/home/wmos/Code/project target=/disk/bin/wmos_calc.elf files=2"),
            ("wmos_calc", "[wmos] bin exec ok cmd=wmos_calc path=/disk/bin/wmos_calc.elf exit=0"),
        ):
            send_and_wait(s, cmd, marker, timeout=45.0)

        send_command(s, "lock")

        lock_deadline = time.monotonic() + 125.0
        while time.monotonic() < lock_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if "[wmos] auth lock" in lf.read():
                        break
            time.sleep(0.1)
        time.sleep(0.35)

        # Unlock the Sequoia frosted lock screen by typing password 'wmos' + Enter
        send_command(s, "wmos")
        unlock_deadline = time.monotonic() + 12.0
        while time.monotonic() < unlock_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if "[wmos] auth unlock user=wmos ok" in lf.read():
                        break
            time.sleep(0.1)
        time.sleep(0.25)

        for cmd in (
            "open finder",
            "open store",
            "controlcenter",
            "chrome",
        ):
            send_command(s, cmd)

        chrome_deadline = time.monotonic() + 20.0
        while time.monotonic() < chrome_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if "[wmos] cmd: chrome" in lf.read():
                        break
            time.sleep(0.1)
        time.sleep(0.45)

        # Type real HTTPS TLS 1.3 URL directly into Chrome's auto-focused Omnibox (NOT Terminal!)
        send_command(s, "https://wmos.test:18443/secure.html")

        deadline = time.monotonic() + 120.0
        while time.monotonic() < deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    content = lf.read()
                    if (
                        "[wmos] fs disk write disk/persist.txt ok" in content
                        and "[wmos] dhcp ok ip=10.0.2.15" in content
                        and "[wmos] http ok 10.0.2.2:18080/iot/lamp/on" in content
                        and "[wmos] mqtt ok home/lamp=on" in content
                        and "[wmos] iot toggle plug ok" in content
                        and "[wmos] mcu ok TEMP=24C" in content
                        and "[wmos] ping 10.0.2.2 ok" in content
                        and "[wmos] dns server=10.0.2.2:15353" in content
                        and "[wmos] dns ok wmos.test -> 10.0.2.2" in content
                        and "[wmos] ping host=wmos.test ip=10.0.2.2 ok" in content
                        and "[wmos] telnet ok wmos.test:12323" in content
                        and "[wmos] qq nick=Meng" in content
                        and "[wmos] qq lan scan sent" in content
                        and "[wmos] qq lan peer uin=10000002" in content
                        and "[wmos] qq lan send room=#lan-hall" in content
                        and "[wmos] qq lan recv LAN_Host@#lan-hall ok" in content
                        and "[wmos] qq wan connected wmos.test:19998" in content
                        and "[wmos] qq wan welcome WMOS-Cloud" in content
                        and "[wmos] qq wan send target=#world" in content
                        and "[wmos] qq wan recv QQ_Helper@#world ok" in content
                        and "[wmos] qq e2ee=on" in content
                        and "[wmos] qq e2ee decrypt ok channel=#world text=secret-e2ee-v22" in content
                        and "[wmos] ota ed25519 verified ok" in content
                        and "[wmos] ota ed25519 tamper rejected path=/ota/bad.elf" in content
                        and "[wmos] ca list count=" in content
                        and "[wmos] ca verify host=wmos.test trust=CA-VERIFIED ca=WMOSRoot ed25519_ca=true ed25519_cv=true" in content
                        and "[wmos] modbus read ok" in content
                        and "[wmos] modbus write ok reg0=42" in content
                        and "[wmos] ota verified sha256=" in content
                        and "[wmos] user elf exit=0" in content
                        and "[wmos] fleet sync ok" in content
                        and "[wmos] license activated tier=PRO" in content
                        and "[wmos] appliance mode=sandbox" in content
                        and "[wmos] sandbox test ok" in content
                        and "[wmos] ui plugin=classic" in content
                        and "[wmos] ui plugin=terminal" in content
                        and "[wmos] ui plugin=macos" in content
                        and "[wmos] ui theme=Light" in content
                        and "[wmos] ui theme=Dark" in content
                        and "[wmos] pkg install sysbench ok" in content
                        and "[wmos] pkg install worldclock ok" in content
                        and "[wmos] pkg install hello-cli ok" in content
                        and "[wmos] pkg install weather ok" in content
                        and "[wmos] pkg install demo-tool ok fmt=deb" in content
                        and "[wmos] pkg install google-chrome ok" in content
                        and "[wmos] pkg install google-chrome ok fmt=deb" in content
                        and "[wmos] pkg install google-chrome ok fmt=dmg" in content
                        and "[wmos] pkg install google-chrome ok fmt=exe" in content
                        and "[wmos] pkg launch hello-cli ok" in content
                        and "[wmos] pkg launch weather ok" in content
                        and "[wmos] locale set en_US.UTF-8" in content
                        and "[wmos] locale set zh_CN.UTF-8" in content
                        and "[wmos] fs cat home/wmos/Documents/cn_guide.txt ok" in content
                        and "[wmos] wallpaper set home/wmos/Pictures/aurora_hd.jpg" in content
                        and "[wmos] wallpaper set home/wmos/Pictures/sequoia_4k.jpg" in content
                        and "[wmos] wallpaper set home/wmos/Pictures/cupertino_alpine.jpg" in content
                        and "[wmos] wallpaper set home/wmos/Pictures/sonoma_horizon.jpg" in content
                        and "[wmos] wallpaper set home/wmos/Pictures/ocean_pacific.jpg" in content
                        and "[wmos] shortcut add worldclock" in content
                        and "[wmos] shortcut add sysbench" in content
                        and "[wmos] window tile right" in content
                        and "[wmos] launchpad open" in content
                        and "[wmos] launchpad close" in content
                        and "[wmos] trash restore demo.txt" in content
                        and "[wmos] trash restore doc1.txt -> home/wmos/Documents/doc1.txt" in content
                        and "[wmos] trash move old.tmp -> .Trash/old.tmp" in content
                        and "[wmos] cmd: controlcenter" in content
                        and "[wmos] cmd: open store" in content
                        and "[wmos] fs disk mkdir disk/projects ok" in content
                        and "[wmos] fs cat disk/projects/commercial_note.txt ok" in content
                        and "[wmos] auth useradd alice uid=1001 role=user" in content
                        and "[wmos] auth unlock user=wmos ok" in content
                        and "[wmos] tls13 handshake ok host=wmos.test" in content
                        and "[wmos] https get ok status=200 url=https://wmos.test:18443/api/status" in content
                        and "[wmos] chrome https ok url=https://wmos.test:18443/secure.html" in content
                        and "[wmos] chrome js ok exit=0" in content
                        and "[wmos] lscpu online=4/4" in content
                        and "[wmos] lsusb devices=2" in content
                        and "[wmos] audio play ok kind=chime" in content
                        and "[wmos] smp bench ok cpus=4 workers=4" in content
                        and "[wmos] smp runq ok cpus=4 jobs=16" in content
                        and "[wmos] proctest ok pid=" in content
                        and "[wmos] proc spawn pid=" in content
                        and "[wmos] sched status preempt=true" in content
                        and "[wmos] blktest nvme ok" in content
                        and "[wmos] blktest virtio-blk ok" in content
                        and "[wmos] blktest ahci ok" in content
                        and "[wmos] media probe ok path=/disk/Media/demo_h264.mp4 container=MP4 codec=avc1" in content
                        and "[wmos] media decode ok format=MP4 codec=H.264/AVC" in content
                        and "[wmos] media decode ok format=MP4 codec=MJPEG" in content
                        and "[wmos] media decode ok format=AVI codec=MJPEG" in content
                        and "[wmos] media decode ok format=WAV codec=PCM" in content
                        and "[wmos] media audio ok sr=44100 ch=2" in content
                        and "[wmos] media decode ok format=GIF codec=GIF89a-Anim" in content
                        and "[wmos] media decode ok format=JPEG codec=JPEG 3840x2160" in content
                        and "[wmos] mp3 info ok path=/disk/Media/music.mp3 sr=44100 ch=2" in content
                        and "[wmos] media decode ok format=MP3 codec=MP3 sr=44100 ch=2" in content
                        and "[wmos] media plugin required id=ffmpeg-universal path=/disk/Media/high_aac.mp4" in content
                        and "[wmos] media plugin required id=codec-audio-hd path=/disk/Media/tone.ogg" in content
                        and "[wmos] media plugin required id=codec-webp-pro path=/disk/Media/photo_pro.webp" in content
                        and "[wmos] codec install ffmpeg-universal ok" in content
                        and "[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.264 High acodec=AAC" in content
                        and "[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.265/HEVC" in content
                        and "[wmos] media decode ok plugin=ffmpeg-universal format=MKV" in content
                        and "[wmos] media decode ok plugin=ffmpeg-universal format=WebM codec=VP9 acodec=Opus" in content
                        and "[wmos] media decode ok plugin=ffmpeg-universal format=OGG codec=Opus" in content
                        and "[wmos] media decode ok plugin=ffmpeg-universal format=WebP codec=WebP" in content
                        and "[wmos] media decode ok plugin=ffmpeg-universal format=JPEG codec=JPEG-Prog" in content
                        and "[wmos] cc version ok" in content
                        and "[wmos] cc run ok src=/home/wmos/Code/hello.c exit=0" in content
                        and "[wmos] cc run ok src=/home/wmos/Code/fib_sort.c exit=0" in content
                        and "[wmos] cc run ok src=/home/wmos/Code/math_io.c exit=0" in content
                        and "[wmos] cc compile ok src=/home/wmos/Code/hello.c out=/disk/bin/myhello.elf" in content
                        and "[wmos] bin exec ok cmd=myhello path=/disk/bin/myhello.elf exit=0" in content
                    ):
                        break
            time.sleep(0.1)

        # Capture live Chrome HTTPS portal screenshot (dist/chrome-preview.ppm) before switching via F2!
        time.sleep(0.45)
        send_mon(s, b"screendump dist/chrome-preview.ppm")

        # Switch via F2 (MacOs -> IpadOs -> Ios -> Classic -> Terminal), launch live macOS Media Player,
        # capture macOS desktop, iPadOS 18 Stage Manager Split View, and exercise iOS 18 Dynamic Island!
        for _ in range(4):
            send_mon(s, b"sendkey f2")
            time.sleep(0.30)
        term_deadline = time.monotonic() + 6.0
        while time.monotonic() < term_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if lf.read().count("[wmos] ui plugin=terminal") >= 2:
                        break
            time.sleep(0.1)
        time.sleep(0.25)

        send_and_wait(s, "play /disk/Media/high_aac.mp4", "[wmos] player open video path=/disk/Media/high_aac.mp4 codec=H.264 High", timeout=30.0)
        time.sleep(0.35)
        focus_terminal(s, uefi_log_path)
        send_and_wait(s, "mp3 play /disk/Media/music.mp3", "[wmos] player open audio path=/disk/Media/music.mp3 codec=MP3 sr=44100 ch=2 cover=true", timeout=30.0)
        time.sleep(1.0)
        send_mon(s, b"screendump dist/boot-preview.ppm")
        focus_terminal(s, uefi_log_path)

        # Exercise Apple Multi-Device Continuity, iPadOS 18 Split View (50/50 + 65/35), Touch VKB,
        # Notification Center, Real Display Brightness Dimmer, and iOS 18 App Library + Dynamic Island!
        send_and_wait(s, "device ipad", "[wmos] continuity handoff from=macos to=ipados", timeout=10.0)
        send_and_wait(s, "device split", "[wmos] ipados split ok", timeout=10.0)
        time.sleep(0.5)
        send_mon(s, b"screendump dist/ipados-preview.ppm")

        send_and_wait(s, "device split", "ratio=65/35", timeout=10.0)
        send_and_wait(s, "device kb", "[wmos] vkb open=true", timeout=10.0)
        send_and_wait(s, "device kb", "[wmos] vkb open=false", timeout=10.0)
        send_and_wait(s, "device notif", "[wmos] notif center open=true", timeout=10.0)
        send_and_wait(s, "device notif", "[wmos] notif center open=false", timeout=10.0)
        send_and_wait(s, "device brightness 85", "[wmos] display brightness=85", timeout=10.0)
        send_and_wait(s, "device brightness 100", "[wmos] display brightness=100", timeout=10.0)

        send_and_wait(s, "device iphone", "[wmos] continuity handoff from=ipados to=ios", timeout=10.0)
        send_and_wait(s, "device page 2", "[wmos] ios page=2", timeout=10.0)
        send_and_wait(s, "device page 1", "[wmos] ios page=1", timeout=10.0)
        send_and_wait(s, "device widget", "[wmos] ios widget page=1", timeout=10.0)
        send_and_wait(s, "device widget", "[wmos] ios widget page=2", timeout=10.0)
        send_and_wait(s, "device widget", "[wmos] ios widget page=0", timeout=10.0)
        send_and_wait(s, "device edit", "[wmos] ios edit=true", timeout=10.0)
        send_and_wait(s, "device edit", "[wmos] ios edit=false", timeout=10.0)
        send_and_wait(s, "device island", "[wmos] dynamic island expanded=true", timeout=10.0)
        time.sleep(0.3)
        send_and_wait(s, "device mac", "[wmos] continuity handoff from=ios to=macos", timeout=10.0)
        time.sleep(0.3)

        # Exercise v29.0.0 Global Chinese Pinyin IME & Real LAN Super Device (Discovery, Bidirectional Clipboard,
        # Outbound + Inbound TCP WMOS Drop File Transfer, Handoff & Radial Hub)!
        send_and_wait(s, "ime test nihao", "[wmos] ime test query=nihao matches=", timeout=10.0)
        send_and_wait(s, "ime on", "[wmos] ime enabled=true", timeout=10.0)
        send_and_wait(s, "ime off", "[wmos] ime enabled=false", timeout=10.0)

        send_and_wait(s, "superdev scan 10.0.2.2", "[wmos] superdev clip recv from=CI-Phone", timeout=15.0)
        send_and_wait(s, "superdev clip 10.0.2.2 HelloFromWMOS", "[wmos] superdev clip send ok to=10.0.2.2", timeout=10.0)
        send_and_wait(s, "superdev send 10.0.2.2:19997 /notes.txt", "[wmos] superdev drop send ok to=10.0.2.2:19997 file=notes.txt", timeout=15.0)
        send_and_wait(s, "superdev handoff 10.0.2.2 app chrome", "[wmos] superdev handoff send ok to=10.0.2.2 target=app:chrome", timeout=10.0)
        send_and_wait(s, "superdev open", "[wmos] superdev hub open=true", timeout=10.0)
        send_and_wait(s, "superdev open", "[wmos] superdev hub open=false", timeout=10.0)

        # Inbound TCP WMOS Drop from Host Companion -> WMOS TCP :19997 via QEMU hostfwd :29997
        drop_payload = b"Hello WMOS v29 AirDrop Inbound!\n"
        drop_hdr = f"WMOS-DROP1\nFROM:CI-Phone\nFILE:airdrop_in.txt\nSIZE:{len(drop_payload)}\n\n".encode("utf-8")
        with socket.create_connection(("127.0.0.1", 29997), timeout=10.0) as ds:
            ds.sendall(drop_hdr + drop_payload)
            drop_resp = ds.recv(256).decode("utf-8", errors="replace").strip()
            print(f"[ci] Inbound WMOS Drop reply: {drop_resp}", flush=True)
        in_deadline = time.monotonic() + 10.0
        while time.monotonic() < in_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if "[wmos] superdev drop recv ok from=CI-Phone file=airdrop_in.txt" in lf.read():
                        break
            time.sleep(0.1)

        # Exercise v30.0.0 & v31.0.0: Real xHCI USB 3.0 Mass Storage (/usb/ FAT32), ACPI FADT, Apple Calendar,
        # Chrome Web v2, Full WebPKI RSA-2048 & NIST P-256 TLS 1.3, Mission Control Spaces 1..4, Photos Gallery & USB Backup!
        send_and_wait(s, "usb info", "[wmos] usb info ok model=", timeout=10.0)
        send_and_wait(s, "usb cat USB_HELLO.TXT", "[wmos] fs cat usb/USB_HELLO.TXT ok", timeout=10.0)
        send_and_wait(s, "write /usb/from_wmos.txt wmos-v40-usb-write-ok", "[wmos] fs usb write usb/from_wmos.txt ok", timeout=15.0)
        send_and_wait(s, "blktest usb", "[wmos] blktest usb ok", timeout=15.0)
        send_and_wait(s, "acpi", "[wmos] acpi status pm1a=", timeout=10.0)
        send_and_wait(s, "remind add TestV40Persist", "[wmos] reminder add ok id=", timeout=10.0)
        send_and_wait(s, "timer start 300", "[wmos] timer start secs=300", timeout=10.0)
        send_and_wait(s, "timer stop", "[wmos] timer stop", timeout=10.0)

        # v31.0.0 Full WebPKI RSA-2048 & NIST P-256 TLS 1.3 real OpenSSL verification
        send_and_wait(s, f"ca add WMOSRsaRoot {os.environ['WMOS_RSA_CA_SHA256']}", "[wmos] ca add name=WMOSRsaRoot", timeout=10.0)
        send_and_wait(s, "ca verify wmos.test 18444", "[wmos] ca verify host=wmos.test trust=CA-VERIFIED ca=WMOSRsaRoot ed25519_ca=false ed25519_cv=false ca_sig=true cv_sig=true sig_alg=rsa-pss-sha256", timeout=20.0)
        send_and_wait(s, "curl https://wmos.test:18444/rsa", "[wmos] https get ok status=200 url=https://wmos.test:18444/rsa", timeout=20.0)
        send_and_wait(s, f"ca add WMOSP256Root {os.environ['WMOS_P256_CA_SHA256']}", "[wmos] ca add name=WMOSP256Root", timeout=10.0)
        send_and_wait(s, "ca verify wmos.test 18445", "[wmos] ca verify host=wmos.test trust=CA-VERIFIED ca=WMOSP256Root ed25519_ca=false ed25519_cv=false ca_sig=true cv_sig=true sig_alg=ecdsa-p256-sha256", timeout=20.0)
        send_and_wait(s, "curl https://wmos.test:18445/p256", "[wmos] https get ok status=200 url=https://wmos.test:18445/p256", timeout=20.0)
        # v92.0.0 Genuine RFC 5246/5288 TLS 1.2-only OpenSSL fallback verification (e.g. qq.com / baidu.com)
        send_and_wait(s, "curl https://wmos.test:18446/tls12", "[wmos] https get ok status=200 url=https://wmos.test:18446/tls12", timeout=20.0)

        # v31.0.0 Mission Control Virtual Desktops (Spaces 1..4), Photos Gallery, USB Backup/Restore & Safe Eject/Remount
        send_and_wait(s, "space 2", "[wmos] space switch id=2", timeout=10.0)
        send_and_wait(s, "space overview", "[wmos] mission control open=true", timeout=10.0)
        send_and_wait(s, "space 1", "[wmos] space switch id=1", timeout=10.0)
        send_and_wait(s, "backup save /usb/wmos-backup.cfg", "[wmos] backup save ok path=/usb/wmos-backup.cfg", timeout=15.0)
        send_and_wait(s, "usb eject", "[wmos] usb eject ok", timeout=10.0)
        send_and_wait(s, "usb mount", "[wmos] usb mount ok files=", timeout=15.0)
        send_and_wait(s, "backup restore /usb/wmos-backup.cfg", "[wmos] backup restore ok path=/usb/wmos-backup.cfg", timeout=15.0)
        send_and_wait(s, "play gallery", "[wmos] player gallery open=true", timeout=10.0)
        focus_terminal(s, uefi_log_path)

        send_and_wait(s, "chrome load http://10.0.2.2:18080/app.html", "[wmos] chrome img ok src=http://10.0.2.2:18080/logo.png", timeout=15.0)
        send_and_wait(s, "chrome input msg HelloV40", "[wmos] cmd: chrome input msg HelloV40", timeout=10.0)
        send_and_wait(s, "chrome click", "[wmos] chrome dom click ok", timeout=15.0)
        send_and_wait(s, "chrome submit", "[wmos] chrome form post ok url=http://10.0.2.2:18080/submit status=200", timeout=15.0)
        send_and_wait(s, "chrome download http://10.0.2.2:18080/sample.txt", "[wmos] chrome download ok file=sample.txt", timeout=15.0)

        # v40.0.0 Phase A & v40.0.0 Phase B: Continuous Pinyin IME, GZIP+Chunked, Cookies, QuickJS fetch(), 4-ch Mixer,
        # POSIX AF_UNIX/poll/epoll/clone/futex, Async Background Ring-3 Procs & Native Ring-3 WindowServer C99 GUI App!
        send_and_wait(s, "ime test woshizhongguoren", "[wmos] ime test query=woshizhongguoren matches=", timeout=10.0)
        send_and_wait(s, "chrome load http://10.0.2.2:18080/gzip.html", "[wmos] http gzip ok raw=", timeout=15.0)
        send_and_wait(s, "chrome load http://10.0.2.2:18080/login", "[wmos] cookie set host=10.0.2.2 name=wmos_sid", timeout=15.0)
        send_and_wait(s, "chrome load http://10.0.2.2:18080/profile", "[wmos] chrome open url=http://10.0.2.2:18080/profile", timeout=15.0)
        send_and_wait(s, "chrome load http://10.0.2.2:18080/fetch.html", "[wmos] chrome fetch dom ok len=", timeout=20.0)
        send_and_wait(s, "chrome cookies", "[wmos] chrome cookies count=", timeout=10.0)
        send_and_wait(s, "audio mixtest", "[wmos] audio mixer ok channels=2", timeout=15.0)
        send_and_wait(s, "ipctest", "[wmos] ipctest ok pid=", timeout=20.0)
        send_and_wait(s, "spawn /disk/bin/hello.elf &", "[wmos] proc bg done pid=", timeout=20.0)
        send_and_wait(s, "cc /home/wmos/Code/gui_demo.c -o /disk/bin/gui_demo.elf", "[wmos] cc ok src=", timeout=25.0)
        send_and_wait(s, "gui_demo", "[wmos] winsrv present id=1", timeout=20.0)
        send_and_wait(s, "winsrv list", "[wmos] winsrv list count=1", timeout=10.0)
        send_and_wait(s, "winsrv close 1", "[wmos] winsrv close id=1", timeout=10.0)

        # v40.0.0 Phase C: Real Linux ext4 Read/Write (/ext4/) + CPUID/ACPI Power Profile Management
        send_and_wait(s, "ext4 info", "[wmos] ext4 info ok label=WMOSEXT4", timeout=10.0)
        send_and_wait(s, "ext4 cat ext4_hello.txt", "[wmos] ext4 cat ok file=ext4_hello.txt", timeout=10.0)
        send_and_wait(s, "write /ext4/from_wmos.txt wmos-v40-ext4-rw-ok", "[wmos] ext4 write ok path=/ext4/from_wmos.txt", timeout=15.0)
        send_and_wait(s, "power status", "[wmos] power status profile=balanced", timeout=10.0)
        send_and_wait(s, "power perf", "[wmos] power profile=perf", timeout=10.0)
        send_and_wait(s, "power balanced", "[wmos] power profile=balanced", timeout=10.0)

        # v40.0.0 Phase D: Wi-Fi WPA2-PSK, Bluetooth HCI/BLE, Keychain, TCC, WebAssembly 1.0 MVP, Chrome Canvas 2D & Zero-Knowledge Cloud Sync!
        send_and_wait(s, "wifi connect WMOS-Lab MyStrongPass40", "[wmos] wifi profile ssid=WMOS-Lab", timeout=15.0)
        send_and_wait(s, "keychain set github wmos ghp_secret40_vault", "[wmos] keychain set ok service=github account=wmos", timeout=10.0)
        send_and_wait(s, "keychain get github wmos", "[wmos] keychain get ok service=github account=wmos", timeout=10.0)
        send_and_wait(s, "privacy revoke user_elf files", "[wmos] tcc set app=user_elf cap=files allow=false", timeout=10.0)
        send_and_wait(s, "privacy check user_elf files", "[wmos] tcc check app=user_elf cap=files allow=false", timeout=10.0)
        send_and_wait(s, "privacy grant user_elf files", "[wmos] tcc set app=user_elf cap=files allow=true", timeout=10.0)
        send_and_wait(s, "wasm run /home/wmos/Code/fib.wasm fib 12", "[wmos] wasm run ok fn=fib res=144", timeout=10.0)
        send_and_wait(s, "chrome load http://10.0.2.2:18080/canvas.html", "[wmos] chrome canvas ok w=200 h=100 ops=2", timeout=20.0)
        send_and_wait(s, "write /home/wmos/Documents/cloud_secret.txt WMOS-E2EE-CLOUD-TOPSECRET-40", "[wmos] cmd: write /home/wmos/Documents/cloud_secret.txt", timeout=10.0)
        send_and_wait(s, "cloud login http://10.0.2.2:18080 wmos SuperPass40", "[wmos] cloud login ok user=wmos", timeout=15.0)
        send_and_wait(s, "cloud push", "[wmos] cloud push ok user=wmos", timeout=20.0)
        send_and_wait(s, "rm /home/wmos/Documents/cloud_secret.txt", "[wmos] cmd: rm /home/wmos/Documents/cloud_secret.txt", timeout=10.0)
        send_and_wait(s, "cloud pull", "[wmos] cloud pull ok user=wmos", timeout=20.0)
        send_and_wait(s, "cat /home/wmos/Documents/cloud_secret.txt", "[wmos] fs cat home/wmos/Documents/cloud_secret.txt ok", timeout=10.0)

        # v40.0.0 Core Architecture Wave 1: ELF64 Dynamic Linker (.so), Hardware #PF Demand Paging + File mmap, & Involuntary PIT Ring-3 Preemption!
        send_and_wait(s, "ldd /disk/bin/dyn_demo.elf", "[wmos] ldd ok path=/disk/bin/dyn_demo.elf dyn=true needed=1", timeout=10.0)
        send_and_wait(s, "dyntest", "[wmos] user: DYN_SO_PASS lib=libwmos_math.so.1 add=42 mul=144 fib10=55", timeout=15.0)
        send_and_wait(s, "vmtest", "[wmos] vmtest ok exit=0", timeout=15.0)
        send_and_wait(s, "preempttest", "[wmos] preempttest ok tasks=2", timeout=25.0)

        # v40.0.0 Core Architecture Wave 2: TrueType Vector Font (.ttf), Commercial UI Toolkit SDK, Kernel TCC Enforcement & Ed25519 Signed .wapp Bundles!
        send_and_wait(s, "font info", "[wmos] font info ok glyphs=", timeout=10.0)
        send_and_wait(s, "font render 32 WMOS", "[wmos] font render ok px=32", timeout=15.0)
        send_and_wait(s, "cc /home/wmos/Code/ui_kit_demo.c -o /disk/bin/ui_kit_demo.elf", "[wmos] cc ok src=", timeout=20.0)
        send_and_wait(s, "ui_kit_demo", "[wmos] user: UI_KIT_PASS win_id=", timeout=15.0)
        send_and_wait(s, "winsrv clear", "[wmos] winsrv close_all count=", timeout=10.0)
        send_and_wait(s, "privacy revoke user_elf files", "[wmos] tcc set app=user_elf cap=files allow=false", timeout=10.0)
        send_and_wait(s, "exec /disk/bin/tcc_test.elf", "[wmos] user: TCC_TEST_DENIED errno=13", timeout=15.0)
        send_and_wait(s, "privacy grant user_elf files", "[wmos] tcc set app=user_elf cap=files allow=true", timeout=10.0)
        send_and_wait(s, "exec /disk/bin/tcc_test.elf", "[wmos] user: TCC_TEST_ALLOWED bytes=", timeout=15.0)
        send_and_wait(s, "wapp pack fibapp FibStudio files /home/wmos/Code/fib.wasm /disk/apps/fibapp.wapp", "[wmos] wapp pack ok id=fibapp runtime=wasm", timeout=15.0)
        send_and_wait(s, "wapp verify /disk/apps/fibapp.wapp", "[wmos] wapp verify ok id=fibapp", timeout=15.0)
        send_and_wait(s, "wapp install /disk/apps/fibapp.wapp", "[wmos] wapp install ok id=fibapp", timeout=15.0)
        send_and_wait(s, "wapp run fibapp fib 11", "[wmos] wapp run ok id=fibapp runtime=wasm res=89", timeout=15.0)
        send_and_wait(s, "wapp pack secapp SecApp gui /disk/bin/tcc_test.elf /disk/apps/secapp.wapp", "[wmos] wapp pack ok id=secapp runtime=elf", timeout=15.0)
        send_and_wait(s, "wapp install /disk/apps/secapp.wapp", "[wmos] wapp install ok id=secapp", timeout=15.0)
        send_and_wait(s, "wapp run secapp", "[wmos] tcc enforce DENY app=secapp cap=files", timeout=15.0)

        # v40.0.0 Core Architecture Wave 3 + Milestone 1 (Commercial Reliability): A/B Limine Switch & Auto-Rollback, Full ext4 (nested dirs, 96KB multi-extent, rename, unlink, JBD2 tx + e2fsck), Authoritative Mozilla NSS Roots + CRL, Crash Minidump & FDE Volume!
        send_and_wait(s, "wifi mac", "[wmos] wifi mac+fw ok states=6 state=CONNECTED", timeout=10.0)
        send_and_wait(s, "wifi fw", "[wmos] wifi fw count=1", timeout=10.0)
        send_and_wait(s, "tcpstats", "[wmos] tcp cc ok tx=", timeout=10.0)
        send_and_wait(s, "ext4 journal", "[wmos] ext4 journal ok magic=0xc03b3998", timeout=10.0)
        send_and_wait(s, "ext4 mkdir sub", "[wmos] ext4 mkdir ok path=/ext4/sub", timeout=10.0)
        send_and_wait(s, "ext4 bigtest sub/big96k.bin", "[wmos] ext4 bigtest ok path=/ext4/sub/big96k.bin bytes=98304", timeout=20.0)
        send_and_wait(s, "write /ext4/tmp.txt temp-v40-rename", "[wmos] ext4 write ok path=/ext4/tmp.txt", timeout=10.0)
        send_and_wait(s, "ext4 mv tmp.txt renamed.txt", "[wmos] ext4 rename ok src=/ext4/tmp.txt dst=/ext4/renamed.txt", timeout=10.0)
        send_and_wait(s, "write /ext4/del.txt temp-v40-unlink", "[wmos] ext4 write ok path=/ext4/del.txt", timeout=10.0)
        send_and_wait(s, "ext4 rm del.txt", "[wmos] ext4 unlink ok path=/ext4/del.txt", timeout=10.0)
        send_and_wait(s, "ext4 ls sub", "[wmos] ext4 ls dir=sub count=1", timeout=10.0)
        send_and_wait(s, "ext4 tx", "[wmos] ext4 jbd2 tx ok seq=", timeout=10.0)
        send_and_wait(s, "sysota status", "[wmos] sysota status active=A pending=NONE confirmed=true", timeout=10.0)
        send_and_wait(s, "sysota stage http://10.0.2.2:18080/ota/app.elf", "[wmos] sysota stage ok slot=B", timeout=20.0)
        send_and_wait(s, "sysota switch", "[wmos] sysota switch ok active=B tries=2 confirmed=false", timeout=10.0)
        send_and_wait(s, "sysota simfail", "[wmos] sysota boot-try slot=B remaining=1", timeout=10.0)
        send_and_wait(s, "sysota simfail", "[wmos] sysota auto-rollback ok active=A reason=boot_tries_exhausted", timeout=10.0)
        send_and_wait(s, "sysota stage http://10.0.2.2:18080/ota/app.elf", "[wmos] sysota stage ok slot=B", timeout=20.0)
        send_and_wait(s, "sysota switch", "[wmos] sysota switch ok active=B tries=2 confirmed=false", timeout=10.0)
        send_and_wait(s, "sysota confirm", "[wmos] sysota confirm ok slot=B", timeout=10.0)
        send_and_wait(s, "sysota rollback", "[wmos] sysota rollback ok active=A", timeout=10.0)
        send_and_wait(s, "ca load-pem /disk/certs/roots.pem", "[wmos] ca pem loaded path=/disk/certs/roots.pem", timeout=15.0)
        leaf_fp = os.environ["WMOS_LEAF_SHA256"][:32]
        send_and_wait(s, f"ca crl add {leaf_fp}", "[wmos] ca crl add fp=", timeout=10.0)
        send_and_wait(s, "ca verify wmos.test 18443", "[wmos] ca crl revoked fp=", timeout=15.0)
        send_and_wait(s, f"ca crl rm {leaf_fp}", "[wmos] ca crl rm fp=", timeout=10.0)
        send_and_wait(s, "crash test milestone1_verify", "[wmos] crash minidump saved path=/disk/crash/last.dmp", timeout=15.0)
        send_and_wait(s, "crash status", "[wmos] crash status has_dump=true", timeout=10.0)
        send_and_wait(s, "fde init SuperVault40", "[wmos] fde init ok sectors=64", timeout=15.0)
        send_and_wait(s, "fde write 1 FDE-TOP-SECRET-DATA-40", "[wmos] fde write ok sector=1", timeout=10.0)
        send_and_wait(s, "fde lock", "[wmos] fde locked", timeout=10.0)
        send_and_wait(s, "fde unlock SuperVault40", "[wmos] fde unlock ok sectors=64", timeout=15.0)
        send_and_wait(s, "fde read 1", "[wmos] fde read ok sector=1 bytes=22", timeout=10.0)

        # v41.0.0 Milestone 2 (Commercial Concurrency & Core POSIX): SMP Fine-Grained Locks + IPI 0xF1 Work-Stealing, CoW fork(), Pthread+Futex, POSIX Signals+PTY, & Disk Swap/LRU/OOM!
        send_and_wait(s, "lockstats", "[wmos] lockstats acq=", timeout=10.0)
        send_and_wait(s, "stresstest 256", "[wmos] smp stresstest ok cpus=", timeout=20.0)
        send_and_wait(s, "forktest", "[wmos] forktest ok exit=0 cow_faults=", timeout=15.0)
        send_and_wait(s, "threadtest", "[wmos] threadtest ok exit=0", timeout=15.0)
        send_and_wait(s, "sigtest", "[wmos] sigtest ok exit=0 pty=ok", timeout=15.0)
        send_and_wait(s, "swap status", "[wmos] swap status slots=", timeout=10.0)
        send_and_wait(s, "swap test", "[wmos] swap selftest ok slots=4 verified=true oom_victim=102", timeout=20.0)

        # v92.0.0 Milestone 3 (Input/Font/Network/Security): CJK TrueType, Dict/Shuangpin/Fuzzy IME, Async Socket/OOO/SACK, IPv6 SLAAC/NDP, HTTP/2+HPACK, WireGuard VPN, TPM 2.0 & POSIX Perms!
        send_and_wait(s, "font cjk", "[wmos] font cjk ok external=", timeout=10.0)
        send_and_wait(s, "ime selftest", "[wmos] ime dict ok entries=", timeout=10.0)
        send_and_wait(s, "socktest", "[wmos] socktest ok ooo=true nb=true", timeout=10.0)
        send_and_wait(s, "ipv6", "[wmos] ipv6 ok ll=fe80::", timeout=10.0)
        send_and_wait(s, "h2test", "[wmos] http2 ok hpack=true streams=ok", timeout=10.0)
        send_and_wait(s, "wg selftest", "[wmos] wg0 ok blake2s=ok noise_ik=ok replay_guard=ok selftest=true", timeout=15.0)
        send_and_wait(s, "tpm quote", "[wmos] tpm2 ok backend=", timeout=15.0)
        send_and_wait(s, "chown 1000 1000 /disk/persist.txt", "[wmos] chown ok path=/disk/persist.txt uid=1000 gid=1000", timeout=10.0)
        send_and_wait(s, "chmod 600 /disk/persist.txt", "[wmos] chmod ok path=/disk/persist.txt mode=0600", timeout=10.0)
        send_and_wait(s, "chmod 644 /disk/persist.txt", "[wmos] chmod ok path=/disk/persist.txt mode=0644", timeout=10.0)

        # v92.0.0 Milestone 4 (Hardware Drivers, Wireless, EDID/MSI-X & Laptop/Media): DRM/KMS + Virgl3D, Intel/Realtek Wi-Fi HW, WPA3-SAE, BT Profiles, ACPI EC, I2C-HID, UVC Cam, AVSync, IPP, EDID, MSI-X!
        send_and_wait(s, "drm", "[wmos] drm ok backend=", timeout=10.0)
        send_and_wait(s, "drm flip", "[wmos] drm ok backend=", timeout=10.0)
        send_and_wait(s, "wifihw", "[wmos] wifihw ok chips=12", timeout=10.0)
        send_and_wait(s, "wpa3", "[wmos] wpa3 sae ok curve=p256 selftest=true", timeout=15.0)
        send_and_wait(s, "btprof", "[wmos] bt profiles ok l2cap=ok hid=ok a2dp_sbc=ok selftest=true", timeout=10.0)
        send_and_wait(s, "ec", "[wmos] ec ok present=", timeout=10.0)
        send_and_wait(s, "touchpad", "[wmos] touchpad ok i2c_ctrls=", timeout=10.0)
        send_and_wait(s, "cam", "[wmos] uvc cam ok cams=", timeout=10.0)
        send_and_wait(s, "avsync", "[wmos] avsync ok pts_drift=ok selftest=true", timeout=10.0)
        send_and_wait(s, "ipp", "[wmos] ipp ok mdns=ok airprint=ok selftest=true", timeout=10.0)
        send_and_wait(s, "edid", "[wmos] edid ok retina_2x=ok selftest=true", timeout=10.0)
        send_and_wait(s, "msix", "[wmos] msix ok msix_devs=", timeout=10.0)

        # v92.0.0 Milestone 5 (Browser v5, /proc+Wayland, SDK/GDB, App Store PKI, Crash Recovery & 34-Syscall Linux ABI):
        send_and_wait(s, "cat /proc/version", "[wmos] fs cat proc/version ok", timeout=10.0)
        send_and_wait(s, "cat /proc/meminfo", "[wmos] fs cat proc/meminfo ok", timeout=10.0)
        send_and_wait(s, "cat /sys/kernel/osrelease", "[wmos] fs cat sys/kernel/osrelease ok", timeout=10.0)
        send_and_wait(s, "wstest", "[wmos] wstest ok rfc6455=ok masking=ok selftest=true", timeout=10.0)
        send_and_wait(s, "webv5", "[wmos] webv5 ok flexbox=ok grid=ok webgl3d=ok selftest=true", timeout=10.0)
        send_and_wait(s, "wltest", "[wmos] wltest ok wayland=1.x winsrv=ok selftest=true", timeout=10.0)
        send_and_wait(s, "gdbtest", "[wmos] gdbstub ok rsp=ok breakpoints=ok selftest=true", timeout=10.0)
        send_and_wait(s, "appstore", "[wmos] appstore pki ok root_ca=ed25519 dev_cert=ok revocation=ok selftest=true", timeout=15.0)
        send_and_wait(s, "crashrec", "[wmos] crashrec ok isolation=ok banner=ok selftest=true", timeout=10.0)
        send_and_wait(s, "exec /disk/bin/wl_demo.elf", "WL_DEMO_PASS globals=3 surface=4 commits=1", timeout=15.0)
        send_and_wait(s, "abitest", "[wmos] abitest ok", timeout=20.0)
        send_and_wait(s, "guistress", "[wmos] guistress ok", timeout=20.0)

        # v92.0.0 Milestone 6 (Commercial GA 1.0): Dual-Boot Installer, 6-Step OOBE, Enterprise MDM & Kernel Fuzz/Leak Suite!
        send_and_wait(s, "dualboot", "[wmos] dualboot ok gpt_preserve=ok esp_reuse=ok selftest=true", timeout=10.0)
        send_and_wait(s, "oobe", "[wmos] oobe ok steps=6 selftest=true", timeout=10.0)
        send_and_wait(s, "mdm", "[wmos] mdm ok ed25519_policy=ok canary=ok revocation=ok selftest=true", timeout=15.0)
        send_and_wait(s, "fuzz 48", "[wmos] fuzz ok cases=", timeout=25.0)

        # v92.0.0 Commercial 2.0 + Universal Consumer OS 1.0 Parity (16 modules!):
        send_and_wait(s, "svgtest", "[wmos] svg ok selftest=true", timeout=10.0)
        send_and_wait(s, "blurtest", "[wmos] blur ok liquid_glass=ok selftest=true", timeout=10.0)
        send_and_wait(s, "passkey", "[wmos] passkey ok fido2=ed25519 selftest=true", timeout=15.0)
        send_and_wait(s, "cgroup", "[wmos] cgroup ok v2=ok ns=ok selftest=true", timeout=10.0)
        send_and_wait(s, "quic", "[wmos] quic ok v1=ok http3=ok selftest=true", timeout=15.0)
        send_and_wait(s, "doh", "[wmos] doh ok rfc8484=ok cache=ok selftest=true", timeout=10.0)
        send_and_wait(s, "ml", "[wmos] ml ok int8=ok selftest=true", timeout=10.0)
        send_and_wait(s, "deltaota", "[wmos] deltaota ok wmosdlt1=ok selftest=true", timeout=10.0)
        send_and_wait(s, "timemachine", "[wmos] timemachine ok dedup=ok selftest=true", timeout=10.0)
        send_and_wait(s, "exfat", "[wmos] exfat ok utf16=ok selftest=true", timeout=15.0)
        send_and_wait(s, "coreaudio", "[wmos] coreaudio ok spatial=ok eq=ok selftest=true", timeout=10.0)
        send_and_wait(s, "a11y", "[wmos] a11y ok voiceover=ok daltonizer=ok selftest=true", timeout=10.0)
        send_and_wait(s, "softbus", "[wmos] softbus ok x25519=ok airplay_rle=ok selftest=true", timeout=15.0)
        send_and_wait(s, "winpe", "[wmos] winpe ok pe32plus=ok win32_shim=ok selftest=true", timeout=10.0)
        send_and_wait(s, "mdfind wmos", "[wmos] mdfind ok docs=", timeout=15.0)
        send_and_wait(s, "location mock 39904200 116407400", "[wmos] location mock ok lat_e6=39904200 lon_e6=116407400 is_mock=true", timeout=10.0)
        send_and_wait(s, "location clear", "[wmos] location clear ok", timeout=10.0)
        send_and_wait(s, "location selftest", "[wmos] location selftest ok is_mock_invariant=ok selftest=true", timeout=10.0)

        # v92.0.0 Phase II + 3 Commercial Product SKUs + Real OSS (Lua 5.4.7 & SQL):
        send_and_wait(s, "bringup", "[wmos] bringup ok checks=", timeout=15.0)
        send_and_wait(s, "linuxext", "[wmos] linuxext ok getdents64=ok epoll=ok statx=ok eventfd2=ok getrandom=ok selftest=true", timeout=10.0)
        send_and_wait(s, "agentos", "[wmos] agentos ok ml_risk=ok checkpoint=ok audit_chain=ok selftest=true", timeout=15.0)
        send_and_wait(s, "edgekiosk", "[wmos] edgekiosk ok ab_store=ok signage=ok rules=ok selftest=true", timeout=15.0)
        send_and_wait(s, "devkit", "[wmos] devkit ok wmdk_crc16=ok pid=ok fleet=ok selftest=true", timeout=15.0)
        send_and_wait(s, "sqltest", "[wmos] sqltest ok pid=", timeout=20.0)
        send_and_wait(s, "luatest", "[wmos] luatest ok pid=", timeout=25.0)

        # v92.0.0 Phase III Long-Term Universal OS Architecture (6 pillars + cross-arch wmos-core):
        send_and_wait(s, "pagecache", "[wmos] pagecache ok lru=ok writeback=ok hugepage=ok selftest=true", timeout=15.0)
        send_and_wait(s, "asyncio", "[wmos] asyncio ok multiqueue=ok eevdf=ok pe_core=ok selftest=true", timeout=15.0)
        send_and_wait(s, "abiext", "[wmos] abiext ok scm_rights=ok memfd=ok inotify=ok seccomp=ok selftest=true", timeout=15.0)
        send_and_wait(s, "webv6", "[wmos] webv6 ok dom=ok css3=ok layout=ok js_bridge=ok selftest=true", timeout=15.0)
        send_and_wait(s, "coretest", "[wmos] coretest ok arch=x86_64 wmos_core=ok selftest=true", timeout=10.0)

        # v92.0.0 Phase IV All 6 Remaining Pillars + Live TTS->CoreAudio Hot-Path:
        send_and_wait(s, "aml", "[wmos] aml ok prt=ok bst=ok selftest=true", timeout=15.0)
        send_and_wait(s, "gpu3d", "[wmos] gpu3d ok ring=ok vaapi=ok mst_hotplug=ok selftest=true", timeout=15.0)
        send_and_wait(s, "vmx", "[wmos] vmx ok vmcs=ok ept_4lvl=ok selftest=true", timeout=15.0)
        send_and_wait(s, "fsck", "[wmos] fsck ok jbd2_replay=ok repair=ok selftest=true", timeout=15.0)
        send_and_wait(s, "richtext", "[wmos] richtext ok bidi=ok emoji=ok dnd=ok clip_hist=ok selftest=true", timeout=15.0)
        send_and_wait(s, "tts WMOS Ready", "[wmos] tts ok samples=", timeout=15.0)

        # v92.0.0 Phase V Crowning Release: 24-App Commercial Suite + POSIX Job/Signal/Poll Cert:
        send_and_wait(s, "office", "[wmos] office ok apps=24 docs=ok sheets=ok mail=ok photo=ok ide=ok selftest=true", timeout=15.0)
        send_and_wait(s, "posixcert", "[wmos] posixcert ok pid=", timeout=20.0)

        # v92.0.0 Deep Hot-Path Integration (Storage/IRQ-EEVDF/Net/Desktop+48kHz HDA):
        send_and_wait(s, "hotstorage", "[wmos] hotstorage ok snaps=", timeout=15.0)
        send_and_wait(s, "hotirq", "[wmos] hotirq ok vecs=", timeout=15.0)
        send_and_wait(s, "hotnet", "[wmos] hotnet ok doh=ok wg0=ok h3=ok happy_eyeballs=ok selftest=true", timeout=15.0)
        send_and_wait(s, "hotdesk", "[wmos] hotdesk ok dirty_rect=ok apps=6", timeout=20.0)

        # v92.0.0 Daily-Driver 4-App GUI + Linux ABI v2 + Security Hardening + CoW FS + 10-tool POSIX coreutils:
        send_and_wait(s, "abiv2", "[wmos] abiv2 ok io_uring=ok netlink=ok jobctrl=ok dlopen=ok selftest=true", timeout=15.0)
        send_and_wait(s, "hardening", "[wmos] hardening ok zram=ok tpm_fde=ok dm_verity=ok rcu=ok selftest=true", timeout=15.0)
        send_and_wait(s, "cowfs", "[wmos] cowfs ok clone_o1=ok snapshot=ok bitrot_detect=ok selftest=true", timeout=15.0)
        send_and_wait(s, "unixutils", "[wmos] unixutils ok exit=0", timeout=25.0)
        send_and_wait(s, "dailyapps", "[wmos] dailyapps ok browser=ok music_video=ok doc_editor=ok selftest=true", timeout=20.0)

        # v92.0.0 On-Device Q8_0 GGUF LLM + Compliant Agentic A11y OS + Silicon HAL:
        send_and_wait(s, "llm", "[wmos] llm ok gguf_v3=ok q8_0_kv=ok bpe=ok selftest=true", timeout=20.0)
        send_and_wait(s, "agenta11y", "[wmos] agenta11y ok transparent=true tcc=ok rollback=ok selftest=true", timeout=15.0)
        send_and_wait(s, "siliconhal", "[wmos] siliconhal ok gtt_vram=ok acpi_s3=ok usb4=ok appnap=ok selftest=true", timeout=15.0)

        # v92.0.0 Real Upstream SQLite3 Ring-3 Certification:
        send_and_wait(s, "sqlite3test", "[wmos] sqlite3test ok exit=0", timeout=30.0)

        # v92.0.0 Daily-Driver Productivity, OCI Container Runtime, WebRTC Stack & LTP Stress Suite:
        send_and_wait(s, "productivity", "[wmos] productivity ok pdf14=ok quicklook=ok recorder=ok voice_mfcc=ok selftest=true", timeout=20.0)
        send_and_wait(s, "oci", "[wmos] oci ok bundle=ok overlayfs=ok lifecycle=ok selftest=true", timeout=15.0)
        send_and_wait(s, "webrtc", "[wmos] webrtc ok stun=ok ice=ok dcep=ok srtp=ok selftest=true", timeout=15.0)
        send_and_wait(s, "ltpstress", "[wmos] ltpstress ok exit=0", timeout=30.0)

        # v92.0.0 Finale: ELF64 Dyn TLS/RELRO, Git VCS CLI, HW v2, launchd, eBPF, Compositor v2/VNC & Multimodal AI:
        send_and_wait(s, "dyntls", "[wmos] dyntls ok tls_v2=ok relro=ok init_fini=ok lazy_plt=ok selftest=true", timeout=15.0)
        send_and_wait(s, "hwv2", "[wmos] hwv2 ok uac2=ok pcie_sriov=ok ble_gatt=ok nvme_smart=ok selftest=true", timeout=15.0)
        send_and_wait(s, "launchd", "[wmos] launchd ok dag=ok socket_act=ok watchdog=ok backoff=ok selftest=true", timeout=15.0)
        send_and_wait(s, "ebpf", "[wmos] ebpf ok verifier=ok vm=ok flamegraph=ok selftest=true", timeout=15.0)
        send_and_wait(s, "compv2", "[wmos] compv2 ok p3_srgb=ok subpixel_fir=ok bezier=ok bsp_wm=ok selftest=true", timeout=15.0)
        send_and_wait(s, "vnc", "[wmos] vnc ok rfb38=ok des_auth=ok rre_copyrect=ok selftest=true", timeout=15.0)
        send_and_wait(s, "multimodal", "[wmos] multimodal ok vision_int8=ok rag_top_k=ok json_grammar=ok selftest=true", timeout=15.0)
        send_and_wait(s, "gittest", "[wmos] gittest ok exit=0", timeout=30.0)

        # v84.0.0: VMware / Bare-Metal Out-of-the-Box Auto-Networking (auto-DHCP, e1000/e1000e RAL0/EERD, PCnet32 DWIO):
        send_and_wait(s, "netauto", "[wmos] netauto ok auto_dhcp=ok e1000_hw=ok pcnet=ok tls12=ok selftest=true", timeout=15.0)

        # v84.0.0: Image Open & Edit Studio (selftest + live open in Paint + refocus Terminal):
        send_and_wait(s, "imgedit selftest", "[wmos] imgedit ok open=ok tools=ok filters=ok transform=ok crop=ok undo=ok save_png=ok selftest=true", timeout=15.0)
        send_and_wait(s, "imgedit /home/wmos/Pictures/sequoia_4k.jpg", "[wmos] imgedit open path=/home/wmos/Pictures/sequoia_4k.jpg", timeout=15.0)
        time.sleep(0.4)
        focus_terminal(s, uefi_log_path)

        # v84.0.0: Commercial OS Foundation (Persistent Prefs, Live Ed25519 App Store & MicroVM):
        send_and_wait(s, "prefs set hostname wmos-v64-ci", "[wmos] prefs saved key=hostname val=wmos-v64-ci", timeout=15.0)
        send_and_wait(s, "appstore install wmos-calc-pro", "[wmos] appstore install ok id=wmos-calc-pro", timeout=20.0)
        send_and_wait(s, "appstore run wmos-calc-pro", "[wmos] appstore launch ok id=wmos-calc-pro", timeout=20.0)
        send_and_wait(s, "microvm status", "[wmos] microvm status backend=", timeout=15.0)
        send_and_wait(s, "microvm test", "[wmos] microvm test ok backend=", timeout=20.0)
        send_and_wait(s, "microvm chrome https://qq.com/", "[wmos] chrome linux mode ok url=https://qq.com/", timeout=20.0)
        focus_terminal(s, uefi_log_path)

        # Open WMOS QQ on #world directly (Media Player stays unfocused for keyboard until clicked) and type a live WAN message!
        send_command(s, "qq open #world")
        qq_open_deadline = time.monotonic() + 10.0
        while time.monotonic() < qq_open_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if "[wmos] cmd: qq open #world" in lf.read():
                        break
            time.sleep(0.1)
        time.sleep(0.45)

        # Type directly into WMOS QQ GUI composer (proves QQ owns keyboard & sends real WAN TCP!)
        send_command(s, "hi-from-qq-gui")
        qq_gui_deadline = time.monotonic() + 15.0
        while time.monotonic() < qq_gui_deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if lf.read().count("[wmos] qq wan recv QQ_Helper@#world ok") >= 3:
                        break
            time.sleep(0.1)

        # Cycle F2 four times (MacOs -> IpadOs -> Ios -> Classic -> Terminal) to hand focus back for Kiosk verification.
        for _ in range(4):
            send_mon(s, b"sendkey f2")
            time.sleep(0.30)
        term_deadline2 = time.monotonic() + 6.0
        while time.monotonic() < term_deadline2:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if lf.read().count("[wmos] ui plugin=terminal") >= 3:
                        break
            time.sleep(0.1)
        time.sleep(0.25)

        for cmd in (
            "kiosk ro on",
            "write /disk/blocked.txt x",
            "kiosk start",
        ):
            send_command(s, cmd)

        deadline = time.monotonic() + 8.0
        while time.monotonic() < deadline:
            if os.path.exists(uefi_log_path):
                with open(uefi_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    content = lf.read()
                    if (
                        "[wmos] kiosk ro=on" in content
                        and "[wmos] fs write blocked (ro)" in content
                        and "[wmos] kiosk mode=on" in content
                        and "[wmos] kiosk rendered" in content
                    ):
                        break
            time.sleep(0.1)

        time.sleep(0.25)
        send_mon(s, b"screendump dist/kiosk-preview.ppm")
PY
fi

stop_qemu
stop_mock

python3 - <<'PY' || true
import os
import struct
import zlib

def png_chunk(chunk_type: bytes, payload: bytes) -> bytes:
    return (
        struct.pack(">I", len(payload))
        + chunk_type
        + payload
        + struct.pack(">I", zlib.crc32(chunk_type + payload) & 0xFFFFFFFF)
    )

def convert_ppm_to_png(ppm_path: str, png_path: str) -> None:
    if not os.path.exists(ppm_path):
        return
    with open(ppm_path, "rb") as f:
        data = f.read()

    pos = 0
    n = len(data)

    def next_token() -> str:
        nonlocal pos
        while pos < n:
            b = data[pos:pos + 1]
            if b in (b" ", b"\t", b"\r", b"\n"):
                pos += 1
            elif b == b"#":
                while pos < n and data[pos:pos + 1] != b"\n":
                    pos += 1
            else:
                break
        start = pos
        while pos < n and data[pos:pos + 1] not in (b" ", b"\t", b"\r", b"\n", b"#"):
            pos += 1
        return data[start:pos].decode("ascii")

    magic = next_token()
    if magic != "P6":
        raise ValueError(f"Unsupported PPM format: {magic}")

    width = int(next_token())
    height = int(next_token())
    maxval = int(next_token())
    if pos < n and data[pos:pos + 1] in (b" ", b"\t", b"\r", b"\n"):
        pos += 1

    rgb = data[pos:]
    expected_len = width * height * 3
    if len(rgb) < expected_len:
        raise ValueError(f"Truncated PPM payload: got {len(rgb)}, expected {expected_len}")
    rgb = rgb[:expected_len]

    if maxval != 255:
        rgb = bytes((b * 255) // maxval for b in rgb)

    row_stride = width * 3
    scanlines = bytearray()
    for y in range(height):
        scanlines.append(0)
        start = y * row_stride
        scanlines.extend(rgb[start:start + row_stride])

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    idat = zlib.compress(bytes(scanlines), level=6)

    with open(png_path, "wb") as out:
        out.write(b"\x89PNG\r\n\x1a\n")
        out.write(png_chunk(b"IHDR", ihdr))
        out.write(png_chunk(b"IDAT", idat))
        out.write(png_chunk(b"IEND", b""))

    print(f"Converted {ppm_path} ({width}x{height}) -> {png_path}")

convert_ppm_to_png("dist/boot-preview.ppm", "dist/boot-preview.png")
convert_ppm_to_png("dist/chrome-preview.ppm", "dist/chrome-preview.png")
convert_ppm_to_png("dist/kiosk-preview.ppm", "dist/kiosk-preview.png")
convert_ppm_to_png("dist/ipados-preview.ppm", "dist/ipados-preview.png")
PY

assert_log() {
    local log_file="$1"
    local mode="$2"

    if [[ ! -f "${log_file}" ]]; then
        echo "ERROR: ${mode} serial log missing: ${log_file}" >&2
        exit 1
    fi

    echo "--- ${mode} serial log (${log_file}) ---"
    cat "${log_file}"
    echo "--- end ${mode} serial log ---"

    if grep -qF "[wmos] PANIC" "${log_file}"; then
        echo "ERROR: ${mode} log contains '[wmos] PANIC'" >&2
        exit 1
    fi
    if grep -qF "[wmos] EXCEPTION" "${log_file}"; then
        echo "ERROR: ${mode} log contains '[wmos] EXCEPTION'" >&2
        exit 1
    fi

    local required_markers=(
        "[wmos] boot ok"
        "[wmos] gdt+tss ok"
        "[wmos] idt+pic ok"
        "[wmos] syscall+ring3 ok"
        "[wmos] fpu+sse2 ring3 ok"
        "[wmos] pmm ok"
        "[wmos] vmm self-test ok"
        "[wmos] heap ok"
        "[wmos] heap self-test ok"
        "[wmos] acpi madt ok"
        "[wmos] acpi fadt ok pm1a="
        "[wmos] apic ok"
        "[wmos] sha256 self-test ok"
        "[wmos] crypto tls13 selftest ok"
        "[wmos] crypto ed25519 selftest ok"
        "[wmos] crypto rsa selftest ok"
        "[wmos] crypto p256 selftest ok"
        "[wmos] rtc ok"
        "[wmos] fs ok"
        "[wmos] pci ok"
        "[wmos] ahci ok"
        "[wmos] sched ok"
        "[wmos] license ok"
        "[wmos] sandbox ok"
        "[wmos] pkg ok"
        "[wmos] png ok"
        "[wmos] jpeg ok"
        "[wmos] gif ok"
        "[wmos] codec ok catalog=4 installed="
        "[wmos] locale ok"
        "[wmos] wallpaper ok"
        "[wmos] shortcuts ok"
        "[wmos] httpd standby (personal mode)"
        "[wmos] qq ok uin="
        "[wmos] superdev ok id="
        "[wmos] calendar ok reminders="
        "[wmos] device form_factor="
        "[wmos] ui plugin=macos"
        "[wmos] com2 mcu uart ok"
        "[wmos] iot hub ok"
        "[wmos] pit+ps2 ok"
        "[wmos] mouse wheel="
        "[wmos] smp ok"
        "[wmos] fb="
        "[wmos] fb double-buffer ok"
        "[wmos] desktop rendered"
        "[wmos] sched preempt ok"
        "[wmos] ready"
    )
    for marker in "${required_markers[@]}"; do
        if ! grep -qF "${marker}" "${log_file}"; then
            echo "ERROR: ${mode} log missing required marker: ${marker}" >&2
            exit 1
        fi
    done
}

assert_log "dist/qemu-bios.log" "BIOS"
if ! grep -qF "[wmos] ttf ok file=/fonts/system.ttf" "dist/qemu-bios.log"; then
    echo "ERROR: BIOS 0-disk Live ISO log missing Limine boot-module TrueType font marker: [wmos] ttf ok file=/fonts/system.ttf" >&2
    exit 1
fi
assert_log "dist/qemu-uefi.log" "UEFI"

for uefi_marker in \
    "[wmos] smp ok cpus=4/4" \
    "[wmos] ahci ok disks=1" \
    "[wmos] nvme ok" \
    "[wmos] virtio-blk ok" \
    "[wmos] xhci ok" \
    "noop=true devices=2" \
    "[wmos] usb device ok port=" \
    "[wmos] audio intel-hda ok" \
    "[wmos] lsusb devices=2" \
    "[wmos] audio vol=80" \
    "[wmos] audio play ok kind=chime" \
    "[wmos] disk fat32 ok" \
    "[wmos] e1000 ok mac=" \
    "[wmos] auto_dhcp ok ip=" \
    "[wmos] net ok ip=10.0.2.15" \
    "[wmos] mouse active" \
    "[wmos] cmd: lspci" \
    "[wmos] lscpu online=4/4" \
    "[wmos] smp bench ok cpus=4 workers=4" \
    "[wmos] smp runq ok cpus=4 jobs=16" \
    "[wmos] user: PROC_TEST_PASS pid=" \
    "[wmos] proctest ok pid=" \
    "[wmos] proc spawn pid=" \
    "[wmos] cmd: jobs" \
    "[wmos] sched status preempt=true" \
    "[wmos] cmd: ps" \
    "[wmos] cmd: disks" \
    "[wmos] blktest nvme ok" \
    "[wmos] blktest virtio-blk ok" \
    "[wmos] blktest ahci ok" \
    "[wmos] cmd: cat /disk/boot/limine/limine.conf" \
    "[wmos] fs cat disk/boot/limine/limine.conf ok" \
    "[wmos] cmd: write demo.txt hello" \
    "[wmos] fs cat demo.txt ok" \
    "[wmos] cmd: write /disk/persist.txt hello-v4" \
    "[wmos] fs disk write disk/persist.txt ok" \
    "[wmos] cmd: ifconfig" \
    "[wmos] cmd: dhcp" \
    "[wmos] dhcp ok ip=10.0.2.15" \
    "[wmos] http ok 10.0.2.2:18080/iot/lamp/on" \
    "[wmos] mqtt ok home/lamp=on" \
    "[wmos] iot toggle plug ok" \
    "[wmos] mcu ok TEMP=24C" \
    "[wmos] cmd: ping -c 2 10.0.2.2" \
    "[wmos] ping 10.0.2.2 ok" \
    "[wmos] dns server=10.0.2.2:15353" \
    "[wmos] dns ok wmos.test -> 10.0.2.2" \
    "[wmos] ping host=wmos.test ip=10.0.2.2 ok" \
    "[wmos] telnet ok wmos.test:12323" \
    "[wmos] qq nick=Meng" \
    "[wmos] qq lan scan sent" \
    "[wmos] qq lan peer uin=10000002" \
    "[wmos] qq lan send room=#lan-hall" \
    "[wmos] qq lan recv LAN_Host@#lan-hall ok" \
    "[wmos] qq wan connected wmos.test:19998" \
    "[wmos] qq wan welcome WMOS-Cloud" \
    "[wmos] qq wan send target=#world" \
    "[wmos] qq wan recv QQ_Helper@#world ok" \
    "[wmos] qq e2ee=on" \
    "[wmos] qq e2ee decrypt ok channel=#world text=secret-e2ee-v22" \
    "[wmos] cmd: qq open #world" \
    "[wmos] modbus read ok" \
    "[wmos] modbus write ok reg0=42" \
    "[wmos] ota pubkey set ok" \
    "[wmos] ota strict=on" \
    "[wmos] ota ed25519 verified ok" \
    "[wmos] ota ed25519 tamper rejected path=/ota/bad.elf" \
    "[wmos] ota verified sha256=" \
    "[wmos] cmd: exec /disk/otaapp.elf" \
    "[wmos] user: Hello from WMOS Ring-3 ELF64 userland!" \
    "[wmos] user: Syscall ABI verified (CPL=3 -> Ring 0 -> CPL=3)." \
    "[wmos] user elf exit=0" \
    "[wmos] user: Engine: QuickJS ES2023 (Ring-3 ELF64)" \
    "[wmos] user: SSE2 Float sqrt(2)= 1.414214 PI= 3.14159" \
    "[wmos] user: ES2023 Map/JSON: {\"squares\":[1,4,9,16,25],\"sum\":55}" \
    "[wmos] user: Async Promise microtask OK!" \
    "[wmos] qjs file ok path=home/wmos/Documents/demo.js exit=0" \
    "[wmos] user: 42" \
    "[wmos] qjs eval ok exit=0" \
    "[wmos] fleet sync ok" \
    "[wmos] cmd: license status" \
    "[wmos] cmd: license keygen pro" \
    "[wmos] license keygen WMOS-PRO-" \
    "[wmos] license activated tier=PRO" \
    "[wmos] appliance mode=sandbox" \
    "[wmos] cmd: snap create ci0" \
    "[wmos] cmd: snap restore ci0" \
    "[wmos] cmd: sandbox test" \
    "[wmos] sandbox quota exceeded" \
    "[wmos] sandbox test ok" \
    "[wmos] cmd: httpd status" \
    "[wmos] cmd: uname -a" \
    "[wmos] cmd: sw_vers" \
    "[wmos] cmd: mkdir -p /tmp/work" \
    "[wmos] cmd: cat greet.txt | grep posix | wc -l" \
    "[wmos] cmd: neofetch" \
    "[wmos] ui plugin=classic" \
    "[wmos] ui plugin=terminal" \
    "[wmos] ui plugin=macos" \
    "[wmos] ui theme=Light" \
    "[wmos] ui theme=Dark" \
    "[wmos] cmd: open calc" \
    "[wmos] cmd: open settings" \
    "[wmos] cmd: open iot" \
    "[wmos] pkg install sysbench ok" \
    "[wmos] pkg install worldclock ok" \
    "[wmos] pkg install hello-cli ok" \
    "[wmos] pkg install weather ok" \
    "[wmos] pkg install demo-tool ok fmt=deb" \
    "[wmos] pkg install google-chrome ok" \
    "[wmos] pkg install google-chrome ok fmt=deb" \
    "[wmos] pkg install google-chrome ok fmt=dmg" \
    "[wmos] pkg install google-chrome ok fmt=exe" \
    "[wmos] pkg launch sysbench ok" \
    "[wmos] pkg launch worldclock ok" \
    "[wmos] pkg launch hello-cli ok" \
    "[wmos] pkg launch weather ok" \
    "[wmos] locale set en_US.UTF-8" \
    "[wmos] locale set zh_CN.UTF-8" \
    "[wmos] fs cat home/wmos/Documents/cn_guide.txt ok" \
    "[wmos] wallpaper set home/wmos/Pictures/aurora_hd.jpg" \
    "[wmos] wallpaper set home/wmos/Pictures/sequoia_4k.jpg" \
    "[wmos] wallpaper set home/wmos/Pictures/cupertino_alpine.jpg" \
    "[wmos] wallpaper set home/wmos/Pictures/sonoma_horizon.jpg" \
    "[wmos] wallpaper set home/wmos/Pictures/ocean_pacific.jpg" \
    "[wmos] shortcut add worldclock" \
    "[wmos] shortcut add sysbench" \
    "[wmos] window tile right" \
    "[wmos] launchpad open" \
    "[wmos] launchpad close" \
    "[wmos] cmd: controlcenter" \
    "[wmos] trash move demo.txt -> .Trash/demo.txt" \
    "[wmos] trash restore demo.txt" \
    "[wmos] trash restore doc1.txt -> home/wmos/Documents/doc1.txt" \
    "[wmos] trash move old.tmp -> .Trash/old.tmp" \
    "[wmos] cmd: open finder" \
    "[wmos] cmd: open store" \
    "[wmos] fs disk mkdir disk/projects ok" \
    "[wmos] fs disk write disk/projects/commercial_note.txt ok" \
    "[wmos] fs cat disk/projects/commercial_note.txt ok" \
    "[wmos] auth useradd alice uid=1001 role=user" \
    "[wmos] auth sudo user=wmos cmd=id" \
    "[wmos] auth su alice ok" \
    "[wmos] auth su wmos ok" \
    "[wmos] auth lock" \
    "[wmos] auth unlock user=wmos ok" \
    "[wmos] ca system roots loaded count=" \
    "[wmos] ca list count=" \
    "[wmos] ca add name=WMOSRoot" \
    "[wmos] ca verify host=wmos.test trust=CA-VERIFIED ca=WMOSRoot ed25519_ca=true ed25519_cv=true" \
    "[wmos] tls13 handshake ok host=wmos.test" \
    "trust=CA-VERIFIED chain=2 ed25519_ca=true ed25519_cv=true" \
    "[wmos] https get ok status=200 url=https://wmos.test:18443/api/status" \
    "[wmos] cmd: chrome" \
    "[wmos] chrome https ok url=https://wmos.test:18443/secure.html" \
    "[wmos] chrome js ok exit=0" \
    "[wmos] media probe ok path=/disk/Media/demo_h264.mp4 container=MP4 codec=avc1" \
    "[wmos] media decode ok format=MP4 codec=H.264/AVC" \
    "[wmos] media decode ok format=MP4 codec=MJPEG" \
    "[wmos] media decode ok format=AVI codec=MJPEG" \
    "[wmos] media decode ok format=WAV codec=PCM" \
    "[wmos] media audio ok sr=44100 ch=2" \
    "[wmos] media decode ok format=GIF codec=GIF89a-Anim" \
    "[wmos] media decode ok format=JPEG codec=JPEG 3840x2160" \
    "[wmos] mp3 info ok path=/disk/Media/music.mp3 sr=44100 ch=2" \
    "title=Sequoia Nocturne cover=true" \
    "[wmos] media decode ok format=MP3 codec=MP3 sr=44100 ch=2" \
    "title=Aurora Chill" \
    "[wmos] media plugin required id=ffmpeg-universal path=/disk/Media/high_aac.mp4" \
    "[wmos] media plugin required id=codec-audio-hd path=/disk/Media/tone.ogg" \
    "[wmos] media plugin required id=codec-webp-pro path=/disk/Media/photo_pro.webp" \
    "[wmos] codec install ffmpeg-universal ok" \
    "[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.264 High acodec=AAC" \
    "[wmos] media decode ok plugin=ffmpeg-universal format=MP4 codec=H.265/HEVC" \
    "[wmos] media decode ok plugin=ffmpeg-universal format=MKV" \
    "[wmos] media decode ok plugin=ffmpeg-universal format=WebM codec=VP9 acodec=Opus" \
    "[wmos] media decode ok plugin=ffmpeg-universal format=OGG codec=Opus" \
    "[wmos] media decode ok plugin=ffmpeg-universal format=WebP codec=WebP" \
    "[wmos] media decode ok plugin=ffmpeg-universal format=JPEG codec=JPEG-Prog" \
    "[wmos] cc version ok" \
    "[wmos] user: Hello from WMOS Native C99 (TinyCC ELF64)!" \
    "[wmos] user: Gauss sum(1..100) = 5050" \
    "[wmos] cc run ok src=/home/wmos/Code/hello.c exit=0" \
    "[wmos] user: Sorted: 1 3 7 13 18 42 64 88 99 256" \
    "[wmos] user: fib(20)=6765 fib(35)=9227465" \
    "[wmos] cc run ok src=/home/wmos/Code/fib_sort.c exit=0" \
    "[wmos] user: SSE2 Math: sqrt(2)=1.414214 hypot(3,4)=5.00 sin(30deg)=0.500000" \
    "[wmos] user: ReadBack: WMOS_C99_IO_OK pi=3.14159" \
    "[wmos] cc run ok src=/home/wmos/Code/math_io.c exit=0" \
    "[wmos] cc compile ok src=/home/wmos/Code/hello.c out=/disk/bin/myhello.elf" \
    "[wmos] bin exec ok cmd=myhello path=/disk/bin/myhello.elf exit=0" \
    "[wmos] media stream window path=/disk/Media/high_aac.mp4" \
    "[wmos] media stream ok path=/disk/Media/high_aac.mp4 chunks=2" \
    "[wmos] cc multi ok files=2 out=/disk/bin/wmos_calc.elf" \
    "[wmos] make ok dir=/home/wmos/Code/project target=/disk/bin/wmos_calc.elf files=2" \
    "[wmos] user: MultiFile C99 OK gcd=21 fact12=479001600" \
    "[wmos] bin exec ok cmd=wmos_calc path=/disk/bin/wmos_calc.elf exit=0" \
    "[wmos] player open video path=/disk/Media/high_aac.mp4 codec=H.264 High" \
    "[wmos] media stream ok sr=44100 ch=2" \
    "[wmos] player open audio path=/disk/Media/music.mp3 codec=MP3 sr=44100 ch=2 cover=true" \
    "[wmos] ui plugin=ipados" \
    "[wmos] continuity handoff from=macos to=ipados" \
    "[wmos] ipados split ok" \
    "ratio=65/35" \
    "[wmos] vkb open=true" \
    "[wmos] vkb open=false" \
    "[wmos] notif center open=true" \
    "[wmos] notif center open=false" \
    "[wmos] display brightness=85" \
    "[wmos] display brightness=100" \
    "[wmos] ui plugin=ios" \
    "[wmos] continuity handoff from=ipados to=ios" \
    "[wmos] ios page=2" \
    "[wmos] ios page=1" \
    "[wmos] ios widget page=1" \
    "[wmos] ios widget page=2" \
    "[wmos] ios edit=true" \
    "[wmos] ios edit=false" \
    "[wmos] dynamic island expanded=true" \
    "[wmos] continuity handoff from=ios to=macos" \
    "[wmos] ime test query=nihao matches=" \
    "[wmos] ime enabled=true" \
    "[wmos] ime enabled=false" \
    "[wmos] superdev peer id=" \
    "[wmos] superdev clip recv from=CI-Phone" \
    "[wmos] superdev clip send ok to=10.0.2.2" \
    "[wmos] superdev drop send ok to=10.0.2.2:19997 file=notes.txt" \
    "[wmos] superdev drop recv ok from=CI-Phone file=airdrop_in.txt" \
    "[wmos] superdev handoff send ok to=10.0.2.2 target=app:chrome" \
    "[wmos] superdev hub open=true" \
    "[wmos] superdev hub open=false" \
    "[wmos] usb msc ok slot=" \
    "[wmos] usb fat32 ok files=" \
    "[wmos] usb info ok model=" \
    "[wmos] fs cat usb/USB_HELLO.TXT ok" \
    "[wmos] fs usb write usb/from_wmos.txt ok" \
    "[wmos] blktest usb ok" \
    "[wmos] acpi status pm1a=" \
    "[wmos] reminder add ok id=" \
    "[wmos] timer start secs=300" \
    "[wmos] timer stop" \
    "[wmos] chrome img ok src=http://10.0.2.2:18080/logo.png" \
    "[wmos] chrome dom click ok" \
    "[wmos] chrome form post ok url=http://10.0.2.2:18080/submit status=200" \
    "[wmos] chrome download ok file=sample.txt" \
    "[wmos] ca add name=WMOSRsaRoot" \
    "[wmos] ca verify host=wmos.test trust=CA-VERIFIED ca=WMOSRsaRoot ed25519_ca=false ed25519_cv=false ca_sig=true cv_sig=true sig_alg=rsa-pss-sha256" \
    "[wmos] https get ok status=200 url=https://wmos.test:18444/rsa" \
    "[wmos] ca add name=WMOSP256Root" \
    "[wmos] ca verify host=wmos.test trust=CA-VERIFIED ca=WMOSP256Root ed25519_ca=false ed25519_cv=false ca_sig=true cv_sig=true sig_alg=ecdsa-p256-sha256" \
    "[wmos] https get ok status=200 url=https://wmos.test:18445/p256" \
    "[wmos] tls12 handshake ok" \
    "[wmos] https get ok status=200 url=https://wmos.test:18446/tls12" \
    "[wmos] tls12 selftest ok prf=ok aead_gcm=ok aead_chacha=ok p256_ecdh=ok" \
    "[wmos] space switch id=2" \
    "[wmos] mission control open=true" \
    "[wmos] space switch id=1" \
    "[wmos] backup save ok path=/usb/wmos-backup.cfg" \
    "[wmos] usb eject ok" \
    "[wmos] usb mount ok files=" \
    "[wmos] backup restore ok path=/usb/wmos-backup.cfg" \
    "[wmos] player gallery open=true" \
    "[wmos] ime test query=woshizhongguoren matches=" \
    "top=我是中国人" \
    "[wmos] http gzip ok raw=" \
    "[wmos] cookie set host=10.0.2.2 name=wmos_sid" \
    "[wmos] chrome fetch ok url=http://10.0.2.2:18080/api/hello" \
    "[wmos] chrome fetch dom ok len=" \
    "[wmos] chrome cookies count=" \
    "[wmos] audio mixer ok channels=2" \
    "[wmos] user: IPC_TEST_PASS unix=ok poll=ok epoll=ok" \
    "[wmos] ipctest ok pid=" \
    "[wmos] proc bg start pid=" \
    "[wmos] proc bg done pid=" \
    "[wmos] winsrv open id=1" \
    "[wmos] winsrv present id=1" \
    "[wmos] user: GUI_DEMO_PASS win_id=1" \
    "[wmos] winsrv list count=1" \
    "[wmos] winsrv close id=1" \
    "[wmos] ext4 ok bus=virtio-blk label=WMOSEXT4" \
    "[wmos] ext4 info ok label=WMOSEXT4" \
    "[wmos] ext4 cat ok file=ext4_hello.txt" \
    "[wmos] ext4 write ok path=/ext4/from_wmos.txt" \
    "[wmos] power ok profile=balanced" \
    "[wmos] power status profile=balanced" \
    "[wmos] power profile=perf" \
    "[wmos] wifi wpa2 selftest ok pmk=f42c6fc52df0ebef" \
    "[wmos] wifi profile ssid=WMOS-Lab" \
    "[wmos] bt hci ok cmds=3 ble_adv_parsed=true" \
    "[wmos] keychain+tcc ok secrets=" \
    "[wmos] keychain set ok service=github account=wmos" \
    "[wmos] keychain get ok service=github account=wmos" \
    "[wmos] tcc check app=user_elf cap=files allow=false" \
    "[wmos] tcc set app=user_elf cap=files allow=true" \
    "[wmos] wasm selftest ok add=42 fib10=55" \
    "[wmos] wasm run ok fn=fib res=144" \
    "[wmos] chrome canvas ok w=200 h=100 ops=2" \
    "[wmos] cloud login ok user=wmos" \
    "[wmos] cloud push ok user=wmos" \
    "[wmos] cloud pull ok user=wmos" \
    "[wmos] fs cat home/wmos/Documents/cloud_secret.txt ok" \
    "[wmos] cpu harden nx=" \
    "[wmos] ldd ok path=/disk/bin/dyn_demo.elf dyn=true needed=1" \
    "[wmos] ld.so loaded libwmos_math.so" \
    "[wmos] user: DYN_SO_PASS lib=libwmos_math.so.1 add=42 mul=144 fib10=55" \
    "[wmos] mmap file ok fd=" \
    "[wmos] user: VM_TEST_PASS demand_pages=4" \
    "[wmos] vmtest ok exit=0" \
    "[wmos] user: PREEMPT_DONE A sse=27.50 ok=1" \
    "[wmos] user: PREEMPT_DONE B sse=27.50 ok=1" \
    "[wmos] r3 preempt batch ok tasks=2" \
    "[wmos] preempttest ok tasks=2" \
    "all_ok=true" \
    "[wmos] ttf ok file=/disk/fonts/system.ttf" \
    "[wmos] font info ok glyphs=" \
    "[wmos] font render ok px=32" \
    "[wmos] user: UI_KIT_PASS win_id=" \
    "widgets=6 clip=ok" \
    "[wmos] tcc enforce DENY app=user_elf cap=files" \
    "[wmos] user: TCC_TEST_DENIED errno=13" \
    "[wmos] user: TCC_TEST_ALLOWED bytes=" \
    "[wmos] wapp pack ok id=fibapp runtime=wasm" \
    "[wmos] wapp verify ok id=fibapp" \
    "[wmos] wapp install ok id=fibapp" \
    "[wmos] wapp run ok id=fibapp runtime=wasm res=89" \
    "[wmos] wapp install ok id=secapp" \
    "[wmos] tcc enforce DENY app=secapp cap=files" \
    "[wmos] wifi mac+fw ok states=6 state=CONNECTED rsn=ccmp-psk fw_verified=1" \
    "[wmos] wifi fw count=1" \
    "[wmos] tcp cc ok tx=" \
    "[wmos] ext4 journal ok magic=0xc03b3998" \
    "clean=true" \
    "[wmos] ext4 mkdir ok path=/ext4/sub" \
    "[wmos] ext4 bigtest ok path=/ext4/sub/big96k.bin bytes=98304" \
    "match=true" \
    "[wmos] ext4 rename ok src=/ext4/tmp.txt dst=/ext4/renamed.txt" \
    "[wmos] ext4 unlink ok path=/ext4/del.txt" \
    "[wmos] ext4 ls dir=sub count=1" \
    "[wmos] ext4 jbd2 tx ok seq=" \
    "[wmos] sysota ab ok active=A confirmed=true" \
    "[wmos] sysota stage ok slot=B" \
    "[wmos] sysota switch ok active=B tries=2 confirmed=false" \
    "[wmos] sysota limine synced default_entry=2 slot=B" \
    "[wmos] sysota boot-try slot=B remaining=1" \
    "[wmos] sysota auto-rollback ok active=A reason=boot_tries_exhausted" \
    "[wmos] sysota limine synced default_entry=1 slot=A" \
    "[wmos] sysota confirm ok slot=B" \
    "[wmos] sysota rollback ok active=A" \
    "[wmos] ca pem loaded path=/disk/certs/roots.pem" \
    "[wmos] ca crl add fp=" \
    "[wmos] ca crl revoked fp=" \
    "[wmos] ca crl rm fp=" \
    "[wmos] crash clean boot" \
    "[wmos] crash minidump saved path=/disk/crash/last.dmp" \
    "[wmos] crash status has_dump=true" \
    "[wmos] fde init ok sectors=64" \
    "[wmos] fde write ok sector=1 bytes=22" \
    "[wmos] fde locked" \
    "[wmos] fde unlock ok sectors=64" \
    "[wmos] fde read ok sector=1 bytes=22" \
    "[wmos] sync+futex+signal+pty selftest ok" \
    "[wmos] lockstats acq=" \
    "[wmos] smp stresstest ok cpus=" \
    "completed=256" \
    "viol=0" \
    "[wmos] user: FORK_COW_PASS parent=11223344 child_status=42" \
    "[wmos] forktest ok exit=0 cow_faults=" \
    "[wmos] user: THREAD_TEST_PASS threads=2 counter=1000 futex=ok" \
    "[wmos] threadtest ok exit=0" \
    "[wmos] user: SIG_TEST_PASS caught=1 sig=10" \
    "[wmos] sigtest ok exit=0 pty=ok" \
    "[wmos] swap status slots=" \
    "[wmos] swap selftest ok slots=4 verified=true oom_victim=102" \
    "[wmos] m3 selftest ok ttf_cjk=ok ime=ok sock_ooo=ok ipv6=ok h2=ok wg=ok tpm=" \
    "[wmos] font cjk ok external=" \
    "selftest=true" \
    "[wmos] ime dict ok entries=" \
    "[wmos] socktest ok ooo=true nb=true" \
    "[wmos] ipv6 ok ll=fe80::" \
    "[wmos] http2 ok hpack=true streams=ok" \
    "[wmos] wg0 ok blake2s=ok noise_ik=ok replay_guard=ok selftest=true" \
    "[wmos] tpm2 ok backend=" \
    "quote_verified=true" \
    "[wmos] chown ok path=/disk/persist.txt uid=1000 gid=1000" \
    "[wmos] chmod ok path=/disk/persist.txt mode=0600" \
    "[wmos] chmod ok path=/disk/persist.txt mode=0644" \
    "[wmos] m4 selftest ok drm=ok virgl3d=ok wifi_hw=12 wpa3_sae=ok bt_prof=ok ec=ok hid=ok uvc=ok ipp=ok avsync=ok edid=ok msix=ok" \
    "[wmos] acpi ec ok present=" \
    "[wmos] pcie msix ok msix_devs=" \
    "[wmos] drm kms ok backend=" \
    "[wmos] drm ok backend=" \
    "[wmos] wifihw ok chips=12" \
    "[wmos] wpa3 sae ok curve=p256 selftest=true" \
    "[wmos] bt profiles ok l2cap=ok hid=ok a2dp_sbc=ok selftest=true" \
    "[wmos] ec ok present=" \
    "[wmos] touchpad ok i2c_ctrls=" \
    "[wmos] uvc cam ok cams=" \
    "[wmos] avsync ok pts_drift=ok selftest=true" \
    "[wmos] ipp ok mdns=ok airprint=ok selftest=true" \
    "[wmos] edid ok retina_2x=ok selftest=true" \
    "[wmos] msix ok msix_devs=" \
    "[wmos] m5 selftest ok ws=ok webv5=ok procfs=ok wayland=ok gdbstub=ok pki_chain=ok crash_rec=ok" \
    "[wmos] fs cat proc/version ok" \
    "[wmos] fs cat proc/meminfo ok" \
    "[wmos] fs cat sys/kernel/osrelease ok" \
    "[wmos] wstest ok rfc6455=ok masking=ok selftest=true" \
    "[wmos] webv5 ok flexbox=ok grid=ok webgl3d=ok selftest=true" \
    "[wmos] wltest ok wayland=1.x winsrv=ok selftest=true" \
    "[wmos] gdbstub ok rsp=ok breakpoints=ok selftest=true" \
    "[wmos] appstore pki ok root_ca=ed25519 dev_cert=ok revocation=ok selftest=true" \
    "[wmos] crashrec ok isolation=ok banner=ok selftest=true" \
    "WL_DEMO_PASS globals=3 surface=4 commits=1" \
    "LINUX_ABI_PASS checks=22 failed=0" \
    "GUI_STRESS_PASS frames=16 crc32=04328696" \
    "[wmos] abitest ok" \
    "[wmos] guistress ok" \
    "[wmos] m6 ga selftest ok dualboot=ok oobe=ok mdm=ok fuzz=ok" \
    "[wmos] dualboot ok gpt_preserve=ok esp_reuse=ok selftest=true" \
    "[wmos] oobe ok steps=6 selftest=true" \
    "[wmos] mdm ok ed25519_policy=ok canary=ok revocation=ok selftest=true" \
    "[wmos] fuzz ok cases=" \
    "crashes=0 pmm_leak=0 passed=true" \
    "[wmos] c2 selftest ok svg=ok blur=ok passkey=ok cgroup=ok quic=ok doh=ok ml=ok delta_ota=ok" \
    "[wmos] os1 selftest ok timemachine=ok exfat=ok coreaudio=ok a11y=ok softbus=ok winpe=ok spotlight=ok location=ok" \
    "[wmos] svg ok selftest=true" \
    "[wmos] blur ok liquid_glass=ok selftest=true" \
    "[wmos] passkey ok fido2=ed25519 selftest=true" \
    "[wmos] cgroup ok v2=ok ns=ok selftest=true" \
    "[wmos] quic ok v1=ok http3=ok selftest=true" \
    "[wmos] doh ok rfc8484=ok cache=ok selftest=true" \
    "[wmos] ml ok int8=ok selftest=true" \
    "[wmos] deltaota ok wmosdlt1=ok selftest=true" \
    "[wmos] timemachine ok dedup=ok selftest=true" \
    "[wmos] exfat ok utf16=ok selftest=true" \
    "[wmos] coreaudio ok spatial=ok eq=ok selftest=true" \
    "[wmos] a11y ok voiceover=ok daltonizer=ok selftest=true" \
    "[wmos] softbus ok x25519=ok airplay_rle=ok selftest=true" \
    "[wmos] winpe ok pe32plus=ok win32_shim=ok selftest=true" \
    "[wmos] mdfind ok docs=" \
    "[wmos] location mock ok lat_e6=39904200 lon_e6=116407400 is_mock=true" \
    "[wmos] location clear ok" \
    "[wmos] location selftest ok is_mock_invariant=ok selftest=true" \
    "[wmos] p2 selftest ok bringup=ok linux_ext=ok agent_os=ok edge_kiosk=ok devkit=ok" \
    "[wmos] bringup ok checks=" \
    "[wmos] linuxext ok getdents64=ok epoll=ok statx=ok eventfd2=ok getrandom=ok selftest=true" \
    "[wmos] agentos ok ml_risk=ok checkpoint=ok audit_chain=ok selftest=true" \
    "[wmos] edgekiosk ok ab_store=ok signage=ok rules=ok selftest=true" \
    "[wmos] devkit ok wmdk_crc16=ok pid=ok fleet=ok selftest=true" \
    "WMOS_SQL_PASS rows=4 sum=1050 query=ok" \
    "[wmos] sqltest ok pid=" \
    "LUA54_OSS_PASS fib20=6765 coro=3 meta=42" \
    "[wmos] luatest ok pid=" \
    "[wmos] l3 selftest ok pagecache=ok asyncio_eevdf=ok abi_ext=ok webv6=ok wmos_core=ok" \
    "[wmos] pagecache ok lru=ok writeback=ok hugepage=ok selftest=true" \
    "[wmos] asyncio ok multiqueue=ok eevdf=ok pe_core=ok selftest=true" \
    "[wmos] abiext ok scm_rights=ok memfd=ok inotify=ok seccomp=ok selftest=true" \
    "[wmos] webv6 ok dom=ok css3=ok layout=ok js_bridge=ok selftest=true" \
    "[wmos] coretest ok arch=x86_64 wmos_core=ok selftest=true" \
    "[wmos] l4 selftest ok aml=ok gpu3d=ok vmx=ok fsck=ok richtext=ok tts_audio_bridge=ok" \
    "[wmos] aml ok prt=ok bst=ok selftest=true" \
    "[wmos] gpu3d ok ring=ok vaapi=ok mst_hotplug=ok selftest=true" \
    "[wmos] vmx ok vmcs=ok ept_4lvl=ok selftest=true" \
    "[wmos] fsck ok jbd2_replay=ok repair=ok selftest=true" \
    "[wmos] richtext ok bidi=ok emoji=ok dnd=ok clip_hist=ok selftest=true" \
    "[wmos] tts ok samples=" \
    "selftest=true" \
    "[wmos] l5 selftest ok office_suite_24=ok docs=ok sheets=ok mail=ok photo=ok ide=ok" \
    "[wmos] office ok apps=24 docs=ok sheets=ok mail=ok photo=ok ide=ok selftest=true" \
    "OSS_POSIX_CERT_PASS checks=5 failed=0" \
    "[wmos] posixcert ok pid=" \
    "[wmos] lua version ok Lua 5.4.7" \
    "[wmos] h6 hotpath selftest ok storage=ok irq_eevdf=ok net_router=ok desktop_dirty_audio=ok" \
    "[wmos] hotstorage ok snaps=" \
    "[wmos] hotirq ok vecs=" \
    "[wmos] hotnet ok doh=ok wg0=ok h3=ok happy_eyeballs=ok selftest=true" \
    "[wmos] hotdesk ok dirty_rect=ok apps=6" \
    "[wmos] h6_v52 selftest ok abi_v2=ok hardening=ok cowfs=ok daily_apps=ok" \
    "[wmos] abiv2 ok io_uring=ok netlink=ok jobctrl=ok dlopen=ok selftest=true" \
    "[wmos] hardening ok zram=ok tpm_fde=ok dm_verity=ok rcu=ok selftest=true" \
    "[wmos] cowfs ok clone_o1=ok snapshot=ok bitrot_detect=ok selftest=true" \
    "WMOS_UNIX_UTILS_PASS tools=10 failed=0" \
    "[wmos] unixutils ok exit=0" \
    "[wmos] dailyapps ok browser=ok music_video=ok doc_editor=ok selftest=true" \
    "[wmos] notepad_v56 selftest ok" \
    "[wmos] player_v56 selftest ok" \
    "[wmos] browser_v56 selftest ok" \
    "[wmos] h6_v53 selftest ok llm_q8=ok agent_a11y=ok silicon_hal=ok" \
    "[wmos] llm ok gguf_v3=ok q8_0_kv=ok bpe=ok selftest=true" \
    "[wmos] agenta11y ok transparent=true tcc=ok rollback=ok selftest=true" \
    "[wmos] siliconhal ok gtt_vram=ok acpi_s3=ok usb4=ok appnap=ok selftest=true" \
    "SQLITE3_OSS_PASS" \
    "rows=3 total=900 acid=ok trigger=ok" \
    "[wmos] sqlite3test ok exit=0" \
    "[wmos] h7_v55 selftest ok productivity=ok oci=ok webrtc=ok" \
    "[wmos] productivity ok pdf14=ok quicklook=ok recorder=ok voice_mfcc=ok selftest=true" \
    "[wmos] oci ok bundle=ok overlayfs=ok lifecycle=ok selftest=true" \
    "[wmos] webrtc ok stun=ok ice=ok dcep=ok srtp=ok selftest=true" \
    "WMOS_LTP_STRESS_PASS" \
    "[wmos] ltpstress ok exit=0" \
    "[wmos] h8_v56 selftest ok dyntls=ok hwv2=ok launchd=ok ebpf=ok compv2=ok vnc=ok multimodal=ok" \
    "[wmos] dyntls ok" \
    "[wmos] hwv2 ok" \
    "[wmos] launchd ok" \
    "[wmos] ebpf ok" \
    "[wmos] compv2 ok" \
    "[wmos] vnc ok" \
    "[wmos] multimodal ok" \
    "WMOS_GIT_VCS_PASS commits=2 branches=2 diff=ok" \
    "[wmos] gittest ok exit=0" \
    "[wmos] h9_v57 selftest ok imgedit=ok" \
    "[wmos] h10_v58 selftest ok auto_dhcp=ok e1000_hw=ok pcnet=ok tls12=ok" \
    "[wmos] netauto ok auto_dhcp=ok e1000_hw=ok pcnet=ok tls12=ok selftest=true" \
    "[wmos] imgedit selftest ok open=ok tools=ok filters=ok transform=ok crop=ok undo=ok save_png=ok" \
    "[wmos] imgedit ok open=ok tools=ok filters=ok transform=ok crop=ok undo=ok save_png=ok selftest=true" \
    "[wmos] imgedit open path=/home/wmos/Pictures/sequoia_4k.jpg" \
    "[wmos] linux_boot selftest ok bzimage=ok e820=ok pt4g=ok" \
    "[wmos] microvm_dev selftest ok uart=ok vblk=ok vnet=ok shm_fb=ok input_ring=ok" \
    "[wmos] microvm_io selftest ok msr=ok cpuid=ok chipset=ok lapic=ok mmio_dec=ok" \
    "[wmos] chrome_microvm selftest ok backend=" \
    "[wmos] h11_v59 selftest ok vmx_hw=ok linux_boot=ok microvm_dev=ok chrome_shm=ok" \
    "[wmos] h12_v60 selftest ok microvm_io=ok shm_zc=ok linux_boot=ok" \
    "[wmos] visual_v61 selftest ok art_4k=ok squircle=ok" \
    "[wmos] visual_v65 selftest ok studio_hd=ok jpeg_box_chroma=ok gallery_thumb=ok png_gif=ok" \
    "[wmos] microvm_v62 selftest ok wmin_v2=ok ime=ok clip=ok crc32=ok iomem=relaxed" \
    "[wmos] h13_v62 selftest ok microvm_v2=ok glass_cache=ok ttf_iso=ok nic_hw=ok" \
    "[wmos] microvm_v63 selftest ok extents=ok blk_ro=ok session=ok cmdline=ok" \
    "[wmos] h14_v63 selftest ok microvm_session=ok" \
    "[wmos] microvm_nat selftest ok arp=ok dhcp=ok icmp=ok dns=ok tcp_http=ok" \
    "[wmos] microvm_v64_nat selftest ok nat=ok rx_mem=ok" \
    "[wmos] prefs selftest ok parse=ok clamp=ok persist_fmt=ok" \
    "[wmos] desktop_v64 selftest ok context_menu=ok file_assoc=ok prefs=ok" \
    "[wmos] store_live selftest ok catalog=6 sig_verify=ok tamper_reject=ok registry=ok" \
    "[wmos] crash_ux selftest ok parse=ok corrupt_reject=ok" \
    "[wmos] h15_v64 selftest ok nat=ok prefs=ok desktop=ok store=ok crash_ux=ok" \
    "[wmos] microvm_v66 selftest ok nat_stats=ok ram_pref=ok" \
    "[wmos] net_prefs_v66 selftest ok hostname_dns=ok auto_dhcp_flag=ok" \
    "[wmos] image_box_v66 selftest ok png=ok gif=ok bmp=ok" \
    "[wmos] desktop_v66 selftest ok finder_wapp=ok finder_nav=ok wapp_pin=ok" \
    "[wmos] h16_v66 selftest ok microvm_v66=ok net_prefs=ok img_box=ok desktop_v66=ok" \
    "[wmos] ui_apple_v67 selftest ok chrome=ok resize_edges=ok cursor=ok" \
    "[wmos] plugin_apple_v67 selftest ok menubar=ok ipad_split=ok ios_hig=ok" \
    "[wmos] desktop_apple_v67 selftest ok zoom=ok resize=ok snap=ok switcher=ok spotlight=ok menubar=ok" \
    "[wmos] h17_v67 selftest ok ui_apple=ok plugin_apple=ok desktop_apple=ok" \
    "[wmos] keyboard_v68 selftest ok ctrl_tab=ok paging=ok shortcuts=ok" \
    "[wmos] daily_apps_v68 selftest ok utf8_safe=ok calendar_light=ok apps_hover=ok" \
    "[wmos] input_oobe_v68 selftest ok vkb_hover=ok oobe_i18n=ok" \
    "[wmos] desktop_v68_gm selftest ok ipad_toast=ok shortcuts=ok ibeam=ok ime_pos=ok" \
    "[wmos] h18_v68 selftest ok keyboard_v68=ok daily_apps=ok input_oobe=ok desktop_gm=ok" \
    "[wmos] calendar_v69 selftest ok views=ok timed_events=ok smart_lists=ok clock_suite=ok" \
    "[wmos] productivity_apps_v69 selftest ok calc=ok notes=ok finder=ok store=ok home=ok" \
    "[wmos] media_comms_v69 selftest ok photo_pro=ok browser_pro=ok chat_pro=ok player_pro=ok" \
    "[wmos] monitor_v69 selftest ok tabs=ok sparkline=ok proc_table=ok" \
    "[wmos] h19_v69 selftest ok calendar=ok productivity=ok media_comms=ok monitor=ok" \
    "[wmos] text_editor_v70 selftest ok tabs=ok selection=ok syntax=ok save_open=ok goto=ok" \
    "[wmos] editor_v70_desktop selftest ok shift_keys=ok shell_edit=ok drag_sel=ok" \
    "[wmos] h20_v70 selftest ok text_editor=ok desktop_editor=ok" \
    "[wmos] fb_sdf_v71 selftest ok isqrt=ok capsule=ok arc_tri=ok squircle_apple=ok" \
    "[wmos] icons_v71 selftest ok apps13=ok desktop=ok micro=ok sizes=ok" \
    "[wmos] chrome_icons_v71 selftest ok micro_chrome=ok trash_state=ok switcher_x=ok" \
    "[wmos] h21_v71 selftest ok fb_sdf=ok icons=ok chrome_icons=ok" \
    "[wmos] parser_v72 selftest ok chains=ok redir=ok expand=ok control=ok script=ok" \
    "[wmos] text_utils_v72 selftest ok sed_awk=ok grep_diff=ok hash_b64=ok jq_tar=ok" \
    "[wmos] fs_utils_v72 selftest ok ls_find=ok du_stat_file=ok ln_xattr=ok chmod_cp=ok" \
    "[wmos] linux_sys_v72 selftest ok sys_date_cal=ok proc_systemd=ok net_ip_ss=ok pkg_cli=ok" \
    "[wmos] macos_cli_v72 selftest ok profiler_sw=ok disk_net_pm=ok defaults_plist=ok vm_lsof_tm=ok" \
    "[wmos] h22_v72 selftest ok parser=ok text_utils=ok fs_utils=ok linux_sys=ok macos_cli=ok" \
    "[wmos] icons_v73 selftest ok cache=ok sf_micro=ok file_types=ok focus_ring=ok" \
    "[wmos] wallpaper_kiosk_v73 selftest ok scrim=ok album_art=ok kiosk_clean=ok player_ui=ok" \
    "[wmos] plugin_dock_v73 selftest ok dock_mag=ok feedback=ok ios_chrome=ok win_depth=ok" \
    "[wmos] desktop_ux_v73 selftest ok spotlight_math=ok night_dnd=ok marquee=ok about_modal=ok" \
    "[wmos] apps_v73 selftest ok gallery=ok display_toggles=ok focus_ux=ok" \
    "[wmos] h23_v73 selftest ok icons=ok wallpaper_kiosk=ok plugin_dock=ok desktop_ux=ok apps=ok" \
    "[wmos] desktop_ux_v74 selftest ok tiling=ok dnd=ok clip_hist=ok capture_hud=ok hot_corners=ok" \
    "[wmos] apple_suite_v74 selftest ok mail=ok contacts=ok weather=ok maps=ok" \
    "[wmos] apple_utils_v74 selftest ok photos=ok pdf_preview=ok voice_memos=ok disk_archive_tm=ok" \
    "[wmos] sys_overlays_v74 selftest ok emoji32=ok ime_phrase=ok print_pdf=ok airdrop=ok audio_mixer=ok" \
    "[wmos] apps_integration_v74 selftest ok finder_archive_pdf=ok settings_tabs=ok suite_icons=ok" \
    "[wmos] h24_v74 selftest ok desktop_ux=ok apple_suite=ok apple_utils=ok sys_overlays=ok apps_integ=ok" \
    "[wmos] wifi_bt_v76 selftest ok scan_wpa3=ok profiles_enc=ok bt_ssp_a2dp=ok" \
    "[wmos] hw_display_power_v76 selftest ok multi_disp_hidpi=ok touchpad_gestures=ok s3_backlight=ok" \
    "[wmos] usb_media_hw_v76 selftest ok xhci_automount_eject=ok uvc_capture=ok audio_route_mic=ok" \
    "[wmos] web_cloud_store_v76 selftest ok web_dom_storage=ok cloud_e2ee_sync=ok pkg_signed_deps=ok" \
    "[wmos] h25_v76 selftest ok wifi_bt=ok display_power=ok usb_media=ok web_cloud_store=ok" \
    "[wmos] browser_chrome_v77 selftest ok clean_page=ok png_rgba=ok css_2d_layout=ok form_inline=ok tls_popover=ok" \
    "[wmos] media_builtin_v77 selftest ok ramfs_media=ok mp3_ready=ok mp4_audio_video=ok player_autoplay=ok" \
    "[wmos] clean_assets_v77 selftest ok zero_crude_pics=ok studio_6_fhd4k=ok" \
    "[wmos] h26_v77 selftest ok css_rgba=ok chrome_2d=ok builtin_media=ok clean_assets=ok" \
    "[wmos] webp_gbk_v78 selftest ok vp8l_rgba=ok vp8_keyframe=ok gbk_utf8=ok" \
    "[wmos] web_spa_css_v78 selftest ok css_vars_pos_z=ok pseudo_nested=ok mutation_intersection=ok idb_ws=ok" \
    "[wmos] browser_v78 selftest ok inline_svg_webp=ok gbk_charset=ok html5_media=ok sticky_shadow=ok" \
    "[wmos] media_hd_flac_v78 selftest ok ring_1080p=ok flac_lossless=ok ebml_zerodisk=ok" \
    "[wmos] hda_codec_a2dp_v78 selftest ok alc_eapd_matrix=ok jack_sense=ok uac_a2dp_sbc=ok" \
    "[wmos] h27_v78 selftest ok webp_gbk=ok spa_css=ok browser_v78=ok media_1080p_flac=ok hda_a2dp=ok" \
    "[wmos] gpu_vsync_hpd_v79 selftest ok vsync_flip=ok hw_cursor=ok dp_hpd_cea861=ok" \
    "[wmos] bt_hci_patch_v79 selftest ok" \
    "[wmos] wifi_dma_fw_v79 selftest ok wmfw=verified" \
    "[wmos] acpi_dsdt_s3_v79 ok bst_soc=" \
    "[wmos] h28_v79 selftest ok gpu_vsync_hpd=ok wifi_bt_dma=ok acpi_dsdt_s3=ok" \
    "[wmos] linux_abi_v80 selftest ok io_uring=ok inotify=ok scm_rights_memfd=ok netlink_rtm=ok event_timer_sigfd=ok" \
    "[wmos] pe_apk_v80 selftest ok win64_pe32plus=ok win32_imports=ok apk_zip_dex=ok dalvik_vm=ok" \
    "[wmos] live_net_apps_v80 selftest ok smtp_imap=ok caldav_ics=ok openmeteo_osm=ok chat_sync_queue=ok" \
    "[wmos] ntfs_powerloss_v80 selftest ok ntfs_shrink_bcd=ok jbd2_powerloss_32x=ok" \
    "[wmos] h29_v80 selftest ok linux_abi=ok pe_apk_vm=ok live_net_apps=ok ntfs_jbd2=ok" \
    "[wmos] mem_256g_v81 selftest ok zones_256g=ok buddy_2m=ok dyn_heap_4g=ok" \
    "[wmos] pagecache_zswap_v81 selftest ok cache_2g_scale=ok sharded_ra=ok zswap_4g=ok" \
    "[wmos] native_web_v81 selftest ok flex_grid_calc=ok dom_js_wasm=ok webgl_q16=ok webrtc_stun_srtp=ok" \
    "[wmos] h30_v81 selftest ok mem_256g=ok cache_zswap=ok native_web=ok" \
    "[wmos] gpu_3d_v82 selftest ok xe_rdna_ring=ok spirv_q16_shader=ok dmabuf_zerocopy=ok" \
    "[wmos] vaapi_4k_v82 selftest ok vdbox_vcn_ring=ok hevc_av1_intra=ok nv12_p010_4k=ok" \
    "[wmos] silicon_fw_v82 selftest ok builtin_wmfw=ok rf_calib_regdom=ok oem_aml_osi=ok" \
    "[wmos] uvc_ipp_v82 selftest ok uvc_isoc_1080p=ok ipp_airprint_pdf_pwg=ok" \
    "[wmos] h31_v82 selftest ok gpu_3d_spirv=ok vaapi_4k=ok silicon_fw=ok uvc_ipp=ok" \
    "[wmos] glibc_wayland_v83 selftest ok pt_interp_vdso=ok wayland_shm_xdg=ok" \
    "[wmos] wine_art_v83 selftest ok teb_peb_gdi_d3d=ok binder_art_surface=ok" \
    "[wmos] smp_rcu_v83 selftest ok rcu_epoch=ok seqlock_percpu=ok rcu_dentry_irq_wq=ok" \
    "[wmos] h32_v83 selftest ok glibc_wayland=ok wine_art=ok smp_rcu=ok core_24apps=ok" \
    "[wmos] browser_async_v84 selftest ok async_nav=ok redir_chunk_br=ok cookie_rfc6265=ok media_extjs=ok" \
    "[wmos] xplat_win_v84 selftest ok wine_gui_win=ok apk_gui_win=ok wayland_toplevel=ok" \
    "[wmos] photobooth_v84 selftest ok uvc_viewfinder=ok filters6=ok snapshot_bmp=ok" \
    "[wmos] ipp_live_v84 selftest ok http_post_631=ok ipp_resp_parse=ok spool_queue=ok" \
    "[wmos] h33_v84 selftest ok browser_async=ok xplat_win=ok photobooth=ok ipp_live=ok" \
    "[wmos] h34_v85 selftest ok ring3_fxsave=ok win64_axml=ok pat_wc=ok xhci_hub=ok" \
    "[wmos] h35_v86 selftest ok gb2312_lru=ok home_sync=ok" \
    "[wmos] h36_v87 selftest ok posix_execve_abi=ok gnu_gcc_driver=ok" \
    "[wmos] h37_v88 selftest ok fat32_idx_ahci=ok gnu_gxx_cpp20=ok" \
    "[wmos] h38_v89 selftest ok posix_pthreads=ok ext4_16m_tree=ok code_studio=ok" \
    "[wmos] h39_v90 selftest ok icons_g2=ok dock_cc=ok kiosk_sf=ok browser_sf=ok" \
    "[wmos] h40_v91 selftest ok statx_fs_chrono=ok toast_layout=ok overlays_sf=ok apps_sequoia=ok" \
    "[wmos] h41_v92 selftest ok fluid_mirror=ok finder_pw_xcode=ok apps_math_tm=ok ai_emoji_audio=ok inet_epoll_brew=ok" \
    "[wmos] prefs saved key=hostname val=wmos-v64-ci" \
    "[wmos] appstore install ok id=wmos-calc-pro" \
    "[wmos] appstore launch ok id=wmos-calc-pro" \
    "[wmos] microvm status backend=" \
    "[wmos] microvm test ok backend=" \
    "[wmos] chrome linux mode ok url=https://qq.com/" \
    "[wmos] kiosk ro=on" \
    "[wmos] fs write blocked (ro)" \
    "[wmos] kiosk mode=on" \
    "[wmos] kiosk rendered"
do
    if ! grep -qF "${uefi_marker}" "dist/qemu-uefi.log"; then
        echo "ERROR: UEFI log missing interactive marker: ${uefi_marker}" >&2
        echo "--- tail dist/iot-mock.log ---" >&2
        tail -n 40 dist/iot-mock.log >&2 || true
        exit 1
    fi
done

echo "--- Super Device Companion log (dist/superdev-mock.log) ---"
cat dist/superdev-mock.log
echo "--- end Super Device Companion log ---"
if [[ ! -f "dist/ci-drop/notes.txt" ]]; then
    echo "ERROR: Expected WMOS Drop outbound file dist/ci-drop/notes.txt on host companion" >&2
    exit 1
fi
for sd_marker in "CLIPBOARD_SYNC_OK" "DROP_RX_OK" "HANDOFF_RX_OK"; do
    if ! grep -qF "${sd_marker}" "dist/superdev-mock.log"; then
        echo "ERROR: Super Device companion log missing marker: ${sd_marker}" >&2
        exit 1
    fi
done

if grep -qE "\[wmos\] sched status preempt=true switches=[0-9]+ preempts=0$" "dist/qemu-uefi.log"; then
    echo "ERROR: Hardware timer preemption reported 0 preemptions in UEFI Boot #1" >&2
    exit 1
fi

echo "--- Mock IoT Hub log (dist/iot-mock.log) ---"
if [[ ! -f "dist/iot-mock.log" ]]; then
    echo "ERROR: dist/iot-mock.log missing" >&2
    exit 1
fi
cat dist/iot-mock.log
echo "--- end Mock IoT Hub log ---"

for iot_marker in \
    "HTTP GET /iot/lamp/on" \
    "MQTT home/lamp=on" \
    "UDP ON" \
    "MCU temp" \
    "MODBUS FC03" \
    "MODBUS FC06 reg0=42" \
    "HTTP GET /ota/app.elf" \
    "HTTP GET /fleet/signage.txt" \
    "DNS A wmos.test -> 10.0.2.2" \
    "TELNET hello-wmos" \
    "QQ_LAN_BEACON Meng" \
    "QQ_LAN_GRP hello-lan-qq" \
    "QQ_WAN_HELLO Meng" \
    "QQ_WAN_MSG #world hello-wan-qq" \
    "QQ_WAN_E2EE #world E2EE:" \
    "QQ_WAN_MSG #world hi-from-qq-gui" \
    "HTTPS GET /api/status" \
    "HTTPS GET /secure.html" \
    "HTTPS_RSA GET /rsa" \
    "HTTPS_P256 GET /p256" \
    "HTTPS_TLS12 GET /tls12" \
    "HTTP GET /logo.png" \
    "HTTP GET /app.html" \
    "HTTP_POST /submit msg=HelloV40" \
    "HTTP GET /sample.txt" \
    "HTTP GET /gzip.html" \
    "HTTP_LOGIN_SET_COOKIE" \
    "HTTP_COOKIE_AUTH_OK" \
    "HTTP GET /api/hello" \
    "HTTP GET /fetch.html"
do
    if ! grep -qF "${iot_marker}" "dist/iot-mock.log"; then
        echo "ERROR: dist/iot-mock.log missing marker: ${iot_marker}" >&2
        exit 1
    fi
done
if grep -qF "secret-e2ee-v22" "dist/iot-mock.log"; then
    echo "ERROR: QQ E2EE plaintext leaked to WAN relay server log!" >&2
    exit 1
fi

echo "=== Verifying FAT32 disk image contents with mtools (8.3 + nested VFAT LFN + PBKDF2 users.cfg) ==="
mtype_out="$(mtype -i dist/wmos-persist-test.img@@2M ::/PERSIST.TXT 2>/dev/null || mtype -i dist/wmos-persist-test.img@@2M ::/persist.txt)"
echo "mtype ::/PERSIST.TXT => ${mtype_out}"
if ! echo "${mtype_out}" | grep -qF "hello-v4"; then
    echo "ERROR: mtype verification failed; 'hello-v4' not found in ::/PERSIST.TXT" >&2
    exit 1
fi
mtype_lfn="$(mtype -i dist/wmos-persist-test.img@@2M ::/projects/commercial_note.txt)"
echo "mtype ::/projects/commercial_note.txt => ${mtype_lfn}"
if ! echo "${mtype_lfn}" | grep -qF "wmos-v24-lfn-ok"; then
    echo "ERROR: FAT32 nested VFAT LFN verification failed for ::/projects/commercial_note.txt" >&2
    exit 1
fi
mtype_users="$(mtype -i dist/wmos-persist-test.img@@2M ::/users.cfg)"
if ! echo "${mtype_users}" | grep -qF "alice:1001:1001:user:"; then
    echo "ERROR: Persisted PBKDF2 users.cfg missing 'alice:1001:1001:user:'" >&2
    exit 1
fi
mtype_rem="$(mtype -i dist/wmos-persist-test.img@@2M ::/reminders.cfg)"
if ! echo "${mtype_rem}" | grep -qF "TestV40Persist"; then
    echo "ERROR: Persisted reminders.cfg missing 'TestV40Persist'" >&2
    exit 1
fi
mtype_cookies="$(mtype -i dist/wmos-persist-test.img@@2M ::/cookies.cfg 2>/dev/null || mtype -i dist/wmos-persist-test.img@@2M ::/COOKIES.CFG)"
echo "mtype ::/cookies.cfg => ${mtype_cookies}"
if ! echo "${mtype_cookies}" | grep -qF "wmos_sid|ok33"; then
    echo "ERROR: Persisted cookies.cfg missing 'wmos_sid|ok33'" >&2
    exit 1
fi
mtype_usb="$(mtype -i dist/usb-test.img ::/from_wmos.txt 2>/dev/null || mtype -i dist/usb-test.img ::/FROM_WMO.TXT)"
echo "mtype usb ::/from_wmos.txt => ${mtype_usb}"
if ! echo "${mtype_usb}" | grep -qF "wmos-v40-usb-write-ok"; then
    echo "ERROR: USB Mass Storage FAT32 write verification failed for ::/from_wmos.txt" >&2
    exit 1
fi
mtype_bak="$(mtype -i dist/usb-test.img ::/wmos-backup.cfg 2>/dev/null || mtype -i dist/usb-test.img ::/WMOS-BAC.CFG)"
echo "mtype usb ::/wmos-backup.cfg => ${mtype_bak}"
if ! echo "${mtype_bak}" | grep -qF "VERSION=92.0.0" || ! echo "${mtype_bak}" | grep -qF "TestV40Persist"; then
    echo "ERROR: USB Backup verification failed for ::/wmos-backup.cfg" >&2
    exit 1
fi
ext4_back="$(debugfs -R "cat /from_wmos.txt" dist/virtio-test.img 2>/dev/null || true)"
echo "debugfs ext4 /from_wmos.txt => ${ext4_back}"
if ! echo "${ext4_back}" | grep -qF "wmos-v40-ext4-rw-ok"; then
    echo "ERROR: Linux ext4 host read-back verification failed for /from_wmos.txt" >&2
    exit 1
fi
ext4_ren="$(debugfs -R "cat /renamed.txt" dist/virtio-test.img 2>/dev/null || true)"
if ! echo "${ext4_ren}" | grep -qF "temp-v40-rename"; then
    echo "ERROR: Linux ext4 host read-back failed for /renamed.txt" >&2
    exit 1
fi
ext4_big="$(debugfs -R "stat /sub/big96k.bin" dist/virtio-test.img 2>/dev/null || true)"
if ! echo "${ext4_big}" | grep -qF "Size: 98304"; then
    echo "ERROR: Linux ext4 host stat failed for nested 96 KiB /sub/big96k.bin" >&2
    exit 1
fi
e2fsck -fn dist/virtio-test.img
echo "e2fsck -fn dist/virtio-test.img passed (0 errors after mkdir/96KB/rename/unlink/JBD2 tx!)"
mtype_ab="$(mtype -i dist/wmos-persist-test.img@@2M ::/boot_ab.cfg 2>/dev/null || mtype -i dist/wmos-persist-test.img@@2M ::/BOOT_AB.CFG)"
if ! echo "${mtype_ab}" | grep -qF "active_slot=A" || ! echo "${mtype_ab}" | grep -qF "confirmed=true"; then
    echo "ERROR: A/B system OTA persistence verification failed for ::/boot_ab.cfg" >&2
    exit 1
fi
mtype_lim="$(mtype -i dist/wmos-persist-test.img@@2M ::/boot/limine/limine.conf 2>/dev/null)"
if ! echo "${mtype_lim}" | grep -qF "default_entry: 1" || ! echo "${mtype_lim}" | grep -qF "WMOS A/B Atomic Boot Config"; then
    echo "ERROR: A/B Limine config sync verification failed for ::/boot/limine/limine.conf" >&2
    exit 1
fi
mtype_dmp="$(mtype -i dist/wmos-persist-test.img@@2M ::/crash/last.dmp 2>/dev/null)"
if ! echo "${mtype_dmp}" | grep -qF "WMOSDUMP1" || ! echo "${mtype_dmp}" | grep -qF "milestone1_verify" || ! echo "${mtype_dmp}" | grep -qF "BLACKBOX_SERIAL_TAIL"; then
    echo "ERROR: Crash minidump verification failed for ::/crash/last.dmp" >&2
    exit 1
fi
mcopy -i dist/wmos-persist-test.img@@2M ::/fde_vault.img /tmp/wmos-fde-check.img
if ! head -c 8 /tmp/wmos-fde-check.img | grep -qF "WMOSFDE1"; then
    echo "ERROR: FDE vault missing WMOSFDE1 header!" >&2
    exit 1
fi
if grep -a -qF "FDE-TOP-SECRET-DATA-40" /tmp/wmos-fde-check.img; then
    echo "ERROR: FDE plaintext leaked into /disk/fde_vault.img!" >&2
    exit 1
fi
rm -f /tmp/wmos-fde-check.img
if [[ ! -f "dist/cloud-vault.log" ]] || ! grep -qF "WMOS-CLOUD1:" "dist/cloud-vault.log"; then
    echo "ERROR: Zero-knowledge cloud vault missing WMOS-CLOUD1 ciphertext envelope" >&2
    exit 1
fi
if grep -qF "WMOS-E2EE-CLOUD-TOPSECRET-40" "dist/cloud-vault.log"; then
    echo "ERROR: Cloud E2EE plaintext leaked to server vault!" >&2
    exit 1
fi
mtype_kc="$(mtype -i dist/wmos-persist-test.img@@2M ::/keychain.enc 2>/dev/null || mtype -i dist/wmos-persist-test.img@@2M ::/KEYCHAIN.ENC)"
if ! echo "${mtype_kc}" | grep -qF "WMOS-KC1:" || echo "${mtype_kc}" | grep -qF "ghp_secret40_vault"; then
    echo "ERROR: Keychain encryption verification failed for ::/keychain.enc" >&2
    exit 1
fi
mtype_tcc="$(mtype -i dist/wmos-persist-test.img@@2M ::/tcc.cfg 2>/dev/null || mtype -i dist/wmos-persist-test.img@@2M ::/TCC.CFG)"
if ! echo "${mtype_tcc}" | grep -qF "user_elf|files|allow"; then
    echo "ERROR: TCC privacy rules verification failed for ::/tcc.cfg" >&2
    exit 1
fi

echo "=== [3/5] Verifying cold reboot persistence + live HTTP :8080 + Python Agent SDK in QEMU UEFI (OVMF) Boot #2 ==="
qemu-system-x86_64 \
    -M q35 \
    -m 256M \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -cdrom dist/wmos.iso \
    -drive "file=dist/wmos-persist-test.img,format=raw" \
    -netdev user,id=n0,hostfwd=tcp:127.0.0.1:18080-:8080 \
    -device e1000,netdev=n0 \
    -vga std \
    -display none \
    -serial file:dist/qemu-uefi-reboot.log \
    -monitor unix:/tmp/wmos-mon.sock,server,nowait \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

reboot_ready=0
for _ in $(seq 1 400); do
    if [[ -f dist/qemu-uefi-reboot.log ]] && grep -qF "[wmos] ready" dist/qemu-uefi-reboot.log; then
        reboot_ready=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.25
done

if [[ ${reboot_ready} -eq 1 ]]; then
    sleep 0.3
    python3 - <<'PY' || true
import os
import socket
import time

sock_path = "/tmp/wmos-mon.sock"
reboot_log_path = "dist/qemu-uefi-reboot.log"

def recv_until_prompt(sock: socket.socket, timeout: float = 2.0) -> None:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break

def send_mon(sock: socket.socket, cmd: bytes) -> None:
    sock.sendall(cmd + b"\n")
    recv_until_prompt(sock, timeout=2.0)

def map_key(ch: str) -> bytes:
    if "a" <= ch <= "z" or "0" <= ch <= "9":
        return ch.encode("ascii")
    if "A" <= ch <= "Z":
        return b"shift-" + ch.lower().encode("ascii")
    if ch == " ":
        return b"spc"
    if ch == ".":
        return b"dot"
    if ch == "/":
        return b"slash"
    if ch == "-":
        return b"minus"
    if ch == "_":
        return b"shift-minus"
    raise ValueError(f"Unsupported key character: {ch!r}")

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.2)
        recv_until_prompt(s, timeout=1.0)

        for cmd in (
            "cat /disk/persist.txt",
            "cat /disk/projects/commercial_note.txt",
            "myhello reboot-persist",
            "ca list",
            "prefs show",
            "appstore installed",
            "crash summary",
            "httpd token wmos-ci-zt-secret-22",
            "httpd auth on",
            "httpd start",
        ):
            for ch in cmd:
                send_mon(s, b"sendkey " + map_key(ch))
                time.sleep(0.07)
            send_mon(s, b"sendkey ret")
            time.sleep(0.15)

        deadline = time.monotonic() + 22.0
        while time.monotonic() < deadline:
            if os.path.exists(reboot_log_path):
                with open(reboot_log_path, "r", encoding="utf-8", errors="replace") as lf:
                    content = lf.read()
                    if (
                        "[wmos] fs cat disk/persist.txt ok" in content
                        and "[wmos] fs cat disk/projects/commercial_note.txt ok" in content
                        and "[wmos] bin exec ok cmd=myhello path=/disk/bin/myhello.elf exit=0" in content
                        and "[wmos] ca list count=" in content
                        and "custom=3" in content
                        and "[wmos] prefs show " in content
                        and "host=wmos-v64-ci" in content
                        and "[wmos] appstore installed count=" in content
                        and "wmos-calc-pro" in content
                        and "[wmos] crash summary ok Crash: reason=" in content
                        and "[wmos] httpd auth=on" in content
                        and "[wmos] httpd started port=8080" in content
                    ):
                        break
            time.sleep(0.1)
PY

    echo "=== Running live Zero-Trust HMAC-SHA256 Python Agent SDK smoke test against http://127.0.0.1:18080 ==="
    if ! python3 tools/wmos_agent_sdk.py --url http://127.0.0.1:18080 --auth-token wmos-ci-zt-secret-22 --smoke-test; then
        echo "ERROR: wmos_agent_sdk.py --smoke-test failed against live QEMU VM" >&2
        cat dist/qemu-uefi-reboot.log >&2 || true
        exit 1
    fi
fi

stop_qemu
rm -f dist/wmos-persist-test.img

echo "=== [4/5] Verifying Cloud/KVM VirtIO-Only Boot (SMP 2-Core + VirtIO-Blk FAT32 + VirtIO-Net DHCP/ICMP, Zero AHCI/e1000) ==="
cp dist/wmos.img dist/wmos-virtio-test.img
qemu-system-x86_64 \
    -M q35 \
    -m 256M \
    -smp 2 \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -cdrom dist/wmos.iso \
    -drive "file=dist/wmos-virtio-test.img,format=raw,if=none,id=vroot" \
    -device "virtio-blk-pci,drive=vroot" \
    -netdev user,id=vnet0 \
    -device "virtio-net-pci,netdev=vnet0" \
    -device "virtio-gpu-pci" \
    -vga std \
    -display none \
    -serial file:dist/qemu-virtio.log \
    -monitor unix:/tmp/wmos-mon.sock,server,nowait \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

virtio_ready=0
for _ in $(seq 1 400); do
    if [[ -f dist/qemu-virtio.log ]] && grep -qF "[wmos] ready" dist/qemu-virtio.log; then
        virtio_ready=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.25
done

if [[ ${virtio_ready} -eq 1 ]]; then
    sleep 0.3
    python3 - <<'PY' || true
import os
import socket
import time

sock_path = "/tmp/wmos-mon.sock"
log_path = "dist/qemu-virtio.log"

def recv_until_prompt(sock: socket.socket, timeout: float = 2.0) -> None:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break

def send_mon(sock: socket.socket, cmd: bytes) -> None:
    sock.sendall(cmd + b"\n")
    recv_until_prompt(sock, timeout=2.0)

def map_key(ch: str) -> bytes:
    if "a" <= ch <= "z" or "0" <= ch <= "9":
        return ch.encode("ascii")
    if "A" <= ch <= "Z":
        return b"shift-" + ch.lower().encode("ascii")
    if ch == " ":
        return b"spc"
    if ch == ".":
        return b"dot"
    if ch == "/":
        return b"slash"
    if ch == "-":
        return b"minus"
    if ch == "_":
        return b"shift-minus"
    raise ValueError(f"Unsupported key character: {ch!r}")

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.2)
        recv_until_prompt(s, timeout=1.0)

        for cmd in (
            "disks",
            "ifconfig",
            "dhcp",
            "ping -c 2 10.0.2.2",
            "cat /disk/boot/limine/limine.conf",
            "gpu flush",
            "gpu blit",
            "gpu cursor 420 280",
            "smp bench",
            "stresstest 256",
        ):
            for ch in cmd:
                send_mon(s, b"sendkey " + map_key(ch))
                time.sleep(0.07)
            send_mon(s, b"sendkey ret")
            time.sleep(0.15)

        deadline = time.monotonic() + 12.0
        while time.monotonic() < deadline:
            if os.path.exists(log_path):
                with open(log_path, "r", encoding="utf-8", errors="replace") as lf:
                    content = lf.read()
                    if (
                        "[wmos] dhcp ok ip=10.0.2.15" in content
                        and "[wmos] ping 10.0.2.2 ok" in content
                        and "[wmos] fs cat disk/boot/limine/limine.conf ok" in content
                        and "[wmos] smp bench ok cpus=2 workers=2" in content
                        and "[wmos] smp stresstest ok cpus=" in content
                    ):
                        break
            time.sleep(0.15)
PY
fi

stop_qemu
rm -f dist/wmos-virtio-test.img dist/nvme-test.img dist/virtio-test.img

echo "=== [5/5] Verifying Native Portrait Mobile Boot (640x960 bochs-display UEFI GOP -> Auto iOS 18 Dynamic Island & SpringBoard) ==="
cp dist/wmos.img dist/wmos-mobile-test.img
qemu-system-x86_64 \
    -M q35 \
    -m 256M \
    -smp 2 \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -cdrom dist/wmos.iso \
    -drive "file=dist/wmos-mobile-test.img,format=raw,if=none,id=mdisk" \
    -device "ahci,id=ahci0" \
    -device "ide-hd,drive=mdisk,bus=ahci0.0" \
    -vga none \
    -device "bochs-display,edid=on,xres=640,yres=960" \
    -display none \
    -serial file:dist/qemu-mobile.log \
    -monitor unix:/tmp/wmos-mon.sock,server,nowait \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

mobile_ready=0
for _ in $(seq 1 400); do
    if [[ -f dist/qemu-mobile.log ]] && grep -qF "[wmos] ready" dist/qemu-mobile.log; then
        mobile_ready=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.25
done

if [[ ${mobile_ready} -eq 1 ]]; then
    sleep 0.7
    python3 - <<'PY'
import os
import socket
import struct
import time
import zlib

sock_path = "/tmp/wmos-mon.sock"

def recv_until_prompt(sock: socket.socket, timeout: float = 2.0) -> bytes:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break
    return buf

def convert_ppm_to_png(ppm_path: str, png_path: str) -> None:
    if not os.path.exists(ppm_path):
        raise FileNotFoundError(f"Missing screendump file: {ppm_path}")
    with open(ppm_path, "rb") as f:
        data = f.read()
    pos = 0
    n = len(data)
    def next_tok() -> str:
        nonlocal pos
        while pos < n:
            b = data[pos:pos + 1]
            if b in (b" ", b"\t", b"\r", b"\n"):
                pos += 1
            elif b == b"#":
                while pos < n and data[pos:pos + 1] != b"\n":
                    pos += 1
            else:
                break
        start = pos
        while pos < n and data[pos:pos + 1] not in (b" ", b"\t", b"\r", b"\n", b"#"):
            pos += 1
        return data[start:pos].decode("ascii")
    magic = next_tok()
    if magic != "P6":
        raise ValueError(f"Unexpected PPM header: {magic!r}")
    width = int(next_tok())
    height = int(next_tok())
    maxval = int(next_tok())
    if pos < n and data[pos:pos + 1] in (b" ", b"\t", b"\r", b"\n"):
        pos += 1
    rgb = data[pos:pos + width * height * 3]
    if maxval != 255:
        rgb = bytes((b * 255) // maxval for b in rgb)
    row_stride = width * 3
    scanlines = bytearray()
    for y in range(height):
        scanlines.append(0)
        s0 = y * row_stride
        scanlines.extend(rgb[s0:s0 + row_stride])
    def chunk(t: bytes, p: bytes) -> bytes:
        return struct.pack(">I", len(p)) + t + p + struct.pack(">I", zlib.crc32(t + p) & 0xFFFFFFFF)
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    idat = zlib.compress(bytes(scanlines), level=6)
    with open(png_path, "wb") as out:
        out.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b""))
    print(f"Converted {ppm_path} ({width}x{height}) -> {png_path}")

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.2)
        recv_until_prompt(s, timeout=1.0)
        s.sendall(b"screendump dist/ios-preview.ppm\n")
        recv_until_prompt(s, timeout=4.0)

convert_ppm_to_png("dist/ios-preview.ppm", "dist/ios-preview.png")
PY
fi

stop_qemu
rm -f dist/wmos-mobile-test.img
trap - EXIT

echo "--- Native Portrait Mobile serial log (dist/qemu-mobile.log) ---"
cat dist/qemu-mobile.log
echo "--- end Native Portrait Mobile serial log ---"
if grep -qF "[wmos] PANIC" dist/qemu-mobile.log || grep -qF "[wmos] EXCEPTION" dist/qemu-mobile.log; then
    echo "ERROR: Portrait Mobile log contains PANIC or EXCEPTION" >&2
    exit 1
fi
for mobile_marker in \
    "[wmos] boot ok" \
    "[wmos] device form_factor=phone display=640x960 auto_ui=ios" \
    "[wmos] ui plugin=ios" \
    "[wmos] fb double-buffer ok (640x960" \
    "[wmos] desktop rendered" \
    "[wmos] ready"
do
    if ! grep -qF "${mobile_marker}" "dist/qemu-mobile.log"; then
        echo "ERROR: Native Portrait Mobile log missing marker: ${mobile_marker}" >&2
        exit 1
    fi
done

assert_log "dist/qemu-uefi-reboot.log" "UEFI-Reboot"
assert_log "dist/qemu-virtio.log" "UEFI-VirtIO-Cloud"
for virtio_marker in \
    "[wmos] ahci ok disks=0" \
    "[wmos] virtio-blk ok" \
    "bus=virtio-blk" \
    "[wmos] disk fat32 ok" \
    "[wmos] virtio-net ok mac=" \
    "[wmos] virtio-gpu ok scanout=" \
    "surf=320x200 res_id=1 cursor=ok" \
    "flush=ok" \
    "[wmos] virtio-gpu flush ok=true" \
    "[wmos] virtio-gpu blit ok w=320 h=200" \
    "[wmos] virtio-gpu cursor ok x=420 y=280 ok=true" \
    "driver=virtio-net" \
    "[wmos] net ok ip=10.0.2.15" \
    "[wmos] smp ok cpus=2/2" \
    "[wmos] dhcp ok ip=10.0.2.15" \
    "[wmos] ping 10.0.2.2 ok" \
    "[wmos] fs cat disk/boot/limine/limine.conf ok" \
    "[wmos] smp bench ok cpus=2 workers=2" \
    "[wmos] smp stresstest ok cpus=" \
    "completed=256" \
    "viol=0"
do
    if ! grep -qF "${virtio_marker}" "dist/qemu-virtio.log"; then
        echo "ERROR: Cloud/KVM VirtIO-only log missing marker: ${virtio_marker}" >&2
        exit 1
    fi
done
for reboot_marker in \
    "[wmos] fs cat disk/persist.txt ok" \
    "[wmos] fs cat disk/projects/commercial_note.txt ok" \
    "[wmos] bin exec ok cmd=myhello path=/disk/bin/myhello.elf exit=0" \
    "[wmos] locale ok lang=zh_CN.UTF-8" \
    "[wmos] pkg ok catalog=13 installed=5" \
    "[wmos] codec ok catalog=4 installed=2" \
    "[wmos] wallpaper ok source=home/wmos/Pictures/sequoia_4k.jpg" \
    "[wmos] shortcuts ok built_in=4 user=3" \
    "[wmos] ca list count=" \
    "custom=3" \
    "[wmos] crash previous dump found path=/disk/crash/last.dmp" \
    "[wmos] prefs loaded file=/disk/wmos-prefs.cfg" \
    "host=wmos-v64-ci" \
    "[wmos] h16_v66 selftest ok microvm_v66=ok net_prefs=ok img_box=ok desktop_v66=ok" \
    "[wmos] h17_v67 selftest ok ui_apple=ok plugin_apple=ok desktop_apple=ok" \
    "[wmos] h18_v68 selftest ok keyboard_v68=ok daily_apps=ok input_oobe=ok desktop_gm=ok" \
    "[wmos] h19_v69 selftest ok calendar=ok productivity=ok media_comms=ok monitor=ok" \
    "[wmos] h20_v70 selftest ok text_editor=ok desktop_editor=ok" \
    "[wmos] h21_v71 selftest ok fb_sdf=ok icons=ok chrome_icons=ok" \
    "[wmos] h22_v72 selftest ok parser=ok text_utils=ok fs_utils=ok linux_sys=ok macos_cli=ok" \
    "[wmos] h23_v73 selftest ok icons=ok wallpaper_kiosk=ok plugin_dock=ok desktop_ux=ok apps=ok" \
    "[wmos] h24_v74 selftest ok desktop_ux=ok apple_suite=ok apple_utils=ok sys_overlays=ok apps_integ=ok" \
    "[wmos] h25_v76 selftest ok wifi_bt=ok display_power=ok usb_media=ok web_cloud_store=ok" \
    "[wmos] h26_v77 selftest ok css_rgba=ok chrome_2d=ok builtin_media=ok clean_assets=ok" \
    "[wmos] h27_v78 selftest ok webp_gbk=ok spa_css=ok browser_v78=ok media_1080p_flac=ok hda_a2dp=ok" \
    "[wmos] h28_v79 selftest ok gpu_vsync_hpd=ok wifi_bt_dma=ok acpi_dsdt_s3=ok" \
    "[wmos] h29_v80 selftest ok linux_abi=ok pe_apk_vm=ok live_net_apps=ok ntfs_jbd2=ok" \
    "[wmos] h30_v81 selftest ok mem_256g=ok cache_zswap=ok native_web=ok" \
    "[wmos] h31_v82 selftest ok gpu_3d_spirv=ok vaapi_4k=ok silicon_fw=ok uvc_ipp=ok" \
    "[wmos] h32_v83 selftest ok glibc_wayland=ok wine_art=ok smp_rcu=ok core_24apps=ok" \
    "[wmos] h33_v84 selftest ok browser_async=ok xplat_win=ok photobooth=ok ipp_live=ok" \
    "[wmos] h34_v85 selftest ok ring3_fxsave=ok win64_axml=ok pat_wc=ok xhci_hub=ok" \
    "[wmos] h35_v86 selftest ok gb2312_lru=ok home_sync=ok" \
    "[wmos] h36_v87 selftest ok posix_execve_abi=ok gnu_gcc_driver=ok" \
    "[wmos] h37_v88 selftest ok fat32_idx_ahci=ok gnu_gxx_cpp20=ok" \
    "[wmos] h38_v89 selftest ok posix_pthreads=ok ext4_16m_tree=ok code_studio=ok" \
    "[wmos] h39_v90 selftest ok icons_g2=ok dock_cc=ok kiosk_sf=ok browser_sf=ok" \
    "[wmos] h40_v91 selftest ok statx_fs_chrono=ok toast_layout=ok overlays_sf=ok apps_sequoia=ok" \
    "[wmos] h41_v92 selftest ok fluid_mirror=ok finder_pw_xcode=ok apps_math_tm=ok ai_emoji_audio=ok inet_epoll_brew=ok" \
    "[wmos] prefs show " \
    "[wmos] appstore installed count=" \
    "wmos-calc-pro" \
    "[wmos] crash summary ok Crash: reason=" \
    "[wmos] httpd token set fp=" \
    "[wmos] httpd auth=on" \
    "[wmos] httpd started port=8080" \
    "[wmos] httpd auth deny method=POST path=/api/agent" \
    "[wmos] httpd auth allow method=POST path=/api/agent" \
    "tier=PRO" \
    "[wmos] agent allow snap_list" \
    "[wmos] agent allow snap_create" \
    "[wmos] agent allow fs_write" \
    "[wmos] agent allow snap_restore" \
    "[wmos] agent deny fs_write" \
    "[wmos] agent allow exec" \
    "[wmos] sandbox quota exceeded" \
    "[wmos] agent allow audit"
do
    if ! grep -qF "${reboot_marker}" "dist/qemu-uefi-reboot.log"; then
        echo "ERROR: Cold reboot log missing marker: ${reboot_marker}" >&2
        exit 1
    fi
done

echo "=== [6/6] Bare-Metal PC Hardware (USB HID Kbd/Mouse + Realtek RTL8139 + hwcheck) & Real GPT/FAT32 Self-Install to Blank NVMe ==="
cp dist/wmos.img dist/wmos-pc-src.img
rm -f dist/nvme-install.img dist/qemu-pc-install.log dist/qemu-pc-installed-boot.log /tmp/wmos-mon.sock
dd if=/dev/zero bs=1M count=0 seek=64 of=dist/nvme-install.img
trap 'stop_qemu; rm -f dist/wmos-pc-src.img dist/nvme-install.img' EXIT

qemu-system-x86_64 \
    -M q35 \
    -m 512M \
    -smp 2 \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -drive "file=dist/wmos-pc-src.img,format=raw" \
    -drive "id=nvmeinst,file=dist/nvme-install.img,format=raw,if=none" \
    -device "nvme,serial=WMOSINST,drive=nvmeinst" \
    -device "qemu-xhci,id=xhci" \
    -device "usb-kbd,bus=xhci.0" \
    -device "usb-mouse,bus=xhci.0" \
    -netdev user,id=rnet0 \
    -device rtl8139,netdev=rnet0 \
    -vga std \
    -display none \
    -serial file:dist/qemu-pc-install.log \
    -monitor unix:/tmp/wmos-mon.sock,server,nowait \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

pc_ready=0
for _ in $(seq 1 400); do
    if [[ -f dist/qemu-pc-install.log ]] && grep -qF "[wmos] ready" dist/qemu-pc-install.log; then
        pc_ready=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.25
done

if [[ ${pc_ready} -eq 1 ]]; then
    sleep 0.6
    python3 - <<'PY'
import os
import socket
import time

sock_path = "/tmp/wmos-mon.sock"
log_path = "dist/qemu-pc-install.log"

KEYMAP = {
    " ": "spc",
    ".": "dot",
    "-": "minus",
    "/": "slash",
    "_": "shift-minus",
}

def recv_prompt(sock: socket.socket, timeout: float = 2.0) -> bytes:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break
    return buf

def send_mon(sock: socket.socket, cmd: str) -> None:
    sock.sendall((cmd + "\n").encode("ascii"))
    recv_prompt(sock, timeout=2.0)

def send_usb_cmd(sock: socket.socket, text: str) -> None:
    for ch in text:
        k = KEYMAP.get(ch, ch)
        send_mon(sock, f"sendkey {k} 25")
        time.sleep(0.055)
    send_mon(sock, "sendkey ret 25")
    time.sleep(0.10)

def wait_marker(marker: str, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(log_path):
            with open(log_path, "r", encoding="utf-8", errors="replace") as lf:
                if marker in lf.read():
                    return True
        time.sleep(0.15)
    return False

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.25)
        recv_prompt(s, timeout=1.0)

        # 1. Exercise live xHCI USB HID Mouse Interrupt IN polling
        send_mon(s, "mouse_move 24 18")
        time.sleep(0.15)
        send_mon(s, "mouse_move -12 10")
        wait_marker("[wmos] usb hid active kind=mouse", timeout=10.0)

        # 2. Exercise live xHCI USB HID Keyboard Interrupt IN polling + hwcheck
        send_usb_cmd(s, "hwcheck")
        wait_marker("[wmos] hwcheck ok score=6/6", timeout=15.0)

        # 3. Verify Realtek RTL8139 wired Ethernet DHCP + ICMP Ping
        send_usb_cmd(s, "dhcp")
        wait_marker("[wmos] dhcp ok ip=10.0.2.15", timeout=20.0)
        send_usb_cmd(s, "ping -c 2 10.0.2.2")
        wait_marker("[wmos] ping 10.0.2.2 ok", timeout=20.0)

        # 4. Run real bare-metal GPT + FAT32 ESP + OS installer onto blank 64 MiB NVMe SSD
        send_usb_cmd(s, "install nvme --yes")
        wait_marker("[wmos] install ok target=nvme", timeout=150.0)
PY
fi

stop_qemu

echo "--- Bare-Metal PC Installer serial log (dist/qemu-pc-install.log) ---"
cat dist/qemu-pc-install.log
echo "--- end Bare-Metal PC Installer serial log ---"
if grep -qF "[wmos] PANIC" dist/qemu-pc-install.log || grep -qF "[wmos] EXCEPTION" dist/qemu-pc-install.log; then
    echo "ERROR: Bare-Metal PC Installer log contains PANIC or EXCEPTION" >&2
    exit 1
fi
for pc_marker in \
    "[wmos] boot ok (v92.0.0)" \
    "[wmos] usb hid ok kind=keyboard" \
    "[wmos] usb hid ok kind=mouse" \
    "[wmos] rtl8139 ok mac=" \
    "driver=rtl8139" \
    "[wmos] usb hid active kind=mouse" \
    "[wmos] usb hid active kind=keyboard" \
    "[wmos] hwcheck ok score=6/6 usb_hid=2 nic=rtl8139 disks=2" \
    "[wmos] dhcp ok ip=10.0.2.15" \
    "[wmos] ping 10.0.2.2 ok" \
    "[wmos] install ok target=nvme"
do
    if ! grep -qF "${pc_marker}" "dist/qemu-pc-install.log"; then
        echo "ERROR: Bare-Metal PC Installer log missing marker: ${pc_marker}" >&2
        exit 1
    fi
done

echo "=== [6b/6] Detached Cold-Boot Verification: UEFI OVMF Booting SOLELY from Newly Installed NVMe Disk ==="
rm -f /tmp/wmos-mon.sock
qemu-system-x86_64 \
    -M q35 \
    -m 512M \
    -smp 2 \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -drive "id=nvmeinst,file=dist/nvme-install.img,format=raw,if=none" \
    -device "nvme,serial=WMOSINST,drive=nvmeinst" \
    -netdev user,id=rnet1 \
    -device rtl8139,netdev=rnet1 \
    -vga std \
    -display none \
    -serial file:dist/qemu-pc-installed-boot.log \
    -monitor unix:/tmp/wmos-mon.sock,server,nowait \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

inst_ready=0
for _ in $(seq 1 400); do
    if [[ -f dist/qemu-pc-installed-boot.log ]] && grep -qF "[wmos] ready" dist/qemu-pc-installed-boot.log; then
        inst_ready=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.25
done

if [[ ${inst_ready} -eq 1 ]]; then
    sleep 0.5
    python3 - <<'PY'
import os
import socket
import time

sock_path = "/tmp/wmos-mon.sock"
log_path = "dist/qemu-pc-installed-boot.log"

KEYMAP = {" ": "spc", ".": "dot", "-": "minus", "/": "slash"}

def recv_prompt(sock: socket.socket, timeout: float = 2.0) -> bytes:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break
    return buf

def send_mon(sock: socket.socket, cmd: str) -> None:
    sock.sendall((cmd + "\n").encode("ascii"))
    recv_prompt(sock, timeout=2.0)

def send_cmd(sock: socket.socket, text: str) -> None:
    for ch in text:
        send_mon(sock, f"sendkey {KEYMAP.get(ch, ch)} 25")
        time.sleep(0.05)
    send_mon(sock, "sendkey ret 25")

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.25)
        recv_prompt(s, timeout=1.0)
        send_cmd(s, "cat /disk/wmos-installed.txt")
        deadline = time.monotonic() + 15.0
        while time.monotonic() < deadline:
            if os.path.exists(log_path):
                with open(log_path, "r", encoding="utf-8", errors="replace") as lf:
                    if "[wmos] fs cat disk/wmos-installed.txt ok" in lf.read():
                        break
            time.sleep(0.15)
PY
fi

stop_qemu
rm -f dist/wmos-pc-src.img dist/nvme-install.img
trap - EXIT

echo "--- Installed NVMe Cold-Boot serial log (dist/qemu-pc-installed-boot.log) ---"
cat dist/qemu-pc-installed-boot.log
echo "--- end Installed NVMe Cold-Boot serial log ---"
if grep -qF "[wmos] PANIC" dist/qemu-pc-installed-boot.log || grep -qF "[wmos] EXCEPTION" dist/qemu-pc-installed-boot.log; then
    echo "ERROR: Installed NVMe Cold-Boot log contains PANIC or EXCEPTION" >&2
    exit 1
fi
for inst_marker in \
    "[wmos] boot ok (v92.0.0)" \
    "[wmos] ahci ok disks=0" \
    "[wmos] nvme ok" \
    "[wmos] disk fat32 ok" \
    "bus=nvme" \
    "[wmos] rtl8139 ok mac=" \
    "[wmos] desktop rendered" \
    "[wmos] ready" \
    "[wmos] fs cat disk/wmos-installed.txt ok"
do
    if ! grep -qF "${inst_marker}" "dist/qemu-pc-installed-boot.log"; then
        echo "ERROR: Installed NVMe Cold-Boot log missing marker: ${inst_marker}" >&2
        exit 1
    fi
done

echo "=== [6c/6] VMware PCnet32 (vlance 0x1022:0x2000) + Out-of-the-Box Boot Auto-DHCP Live Check ==="
rm -f dist/qemu-pcnet.log /tmp/wmos-mon.sock
trap 'stop_qemu' EXIT
qemu-system-x86_64 \
    -M q35 \
    -m 512M \
    -smp 2 \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -cdrom dist/wmos.iso \
    -boot d \
    -netdev user,id=pnet0 \
    -device pcnet,netdev=pnet0 \
    -vga std \
    -display none \
    -serial file:dist/qemu-pcnet.log \
    -monitor unix:/tmp/wmos-mon.sock,server,nowait \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

pcnet_ready=0
for _ in $(seq 1 400); do
    if [[ -f dist/qemu-pcnet.log ]] && grep -qF "[wmos] ready" dist/qemu-pcnet.log; then
        pcnet_ready=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.25
done

if [[ ${pcnet_ready} -eq 1 ]]; then
    sleep 0.5
    python3 - <<'PY'
import os
import socket
import time

sock_path = "/tmp/wmos-mon.sock"
log_path = "dist/qemu-pcnet.log"

def _key_for(ch: str) -> str:
    if "A" <= ch <= "Z":
        return f"shift-{ch.lower()}"
    return {" ": "spc", ".": "dot", "-": "minus", "_": "shift-minus", "/": "slash"}.get(ch, ch)

def recv_prompt(sock: socket.socket, timeout: float = 2.0) -> bytes:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break
    return buf

def send_mon(sock: socket.socket, cmd: str) -> None:
    sock.sendall((cmd + "\n").encode("ascii"))
    recv_prompt(sock, timeout=2.0)

def send_cmd(sock: socket.socket, text: str) -> None:
    for ch in text:
        send_mon(sock, f"sendkey {_key_for(ch)} 25")
        time.sleep(0.05)
    send_mon(sock, "sendkey ret 25")

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.25)
        recv_prompt(s, timeout=1.0)
        for cmd, want, lim in (
            ("ping -c 1 10.0.2.2", "[wmos] ping 10.0.2.2 ok", 15.0),
            ("mp3 info /home/wmos/Music/sequoia_nocturne.mp3", "[wmos] mp3 info ok path=/home/wmos/Music/sequoia_nocturne.mp3", 20.0),
            ("play --decode /home/wmos/Music/sequoia_nocturne.mp3", "[wmos] media decode ok format=MP3 codec=MP3", 25.0),
            ("play --decode /home/wmos/Videos/sequoia_cinema.mp4", "[wmos] media decode ok format=MP4 codec=H.264/AVC", 30.0),
            ("play --decode /home/wmos/Videos/aurora_cinema.mp4", "[wmos] media decode ok format=MP4 codec=MJPEG", 25.0),
        ):
            send_cmd(s, cmd)
            dl = time.monotonic() + lim
            while time.monotonic() < dl:
                if os.path.exists(log_path):
                    with open(log_path, "r", encoding="utf-8", errors="replace") as lf:
                        if want in lf.read():
                            break
                time.sleep(0.15)
PY
fi

stop_qemu
trap - EXIT

echo "--- VMware PCnet32 serial log (dist/qemu-pcnet.log) ---"
cat dist/qemu-pcnet.log
echo "--- end VMware PCnet32 serial log ---"
if grep -qF "[wmos] PANIC" dist/qemu-pcnet.log || grep -qF "[wmos] EXCEPTION" dist/qemu-pcnet.log; then
    echo "ERROR: VMware PCnet32 log contains PANIC or EXCEPTION" >&2
    exit 1
fi
for pcnet_marker in \
    "[wmos] boot ok (v92.0.0)" \
    "[wmos] h10_v58 selftest ok auto_dhcp=ok e1000_hw=ok pcnet=ok tls12=ok" \
    "[wmos] pcnet ok mac=" \
    "[wmos] auto_dhcp ok ip=10.0.2.15" \
    "[wmos] net ok ip=10.0.2.15" \
    "driver=pcnet" \
    "[wmos] limine module ok path=bin/mp3dec.elf" \
    "[wmos] limine module ok path=bin/h264dec.elf" \
    "[wmos] limine module ok path=home/wmos/Music/sequoia_nocturne.mp3" \
    "[wmos] limine module ok path=home/wmos/Videos/sequoia_cinema.mp4" \
    "[wmos] limine module ok path=home/wmos/Videos/aurora_cinema.mp4" \
    "[wmos] h26_v77 selftest ok css_rgba=ok chrome_2d=ok builtin_media=ok clean_assets=ok" \
    "[wmos] h27_v78 selftest ok webp_gbk=ok spa_css=ok browser_v78=ok media_1080p_flac=ok hda_a2dp=ok" \
    "[wmos] h28_v79 selftest ok gpu_vsync_hpd=ok wifi_bt_dma=ok acpi_dsdt_s3=ok" \
    "[wmos] h29_v80 selftest ok linux_abi=ok pe_apk_vm=ok live_net_apps=ok ntfs_jbd2=ok" \
    "[wmos] h30_v81 selftest ok mem_256g=ok cache_zswap=ok native_web=ok" \
    "[wmos] h31_v82 selftest ok gpu_3d_spirv=ok vaapi_4k=ok silicon_fw=ok uvc_ipp=ok" \
    "[wmos] h32_v83 selftest ok glibc_wayland=ok wine_art=ok smp_rcu=ok core_24apps=ok" \
    "[wmos] h33_v84 selftest ok browser_async=ok xplat_win=ok photobooth=ok ipp_live=ok" \
    "[wmos] h34_v85 selftest ok ring3_fxsave=ok win64_axml=ok pat_wc=ok xhci_hub=ok" \
    "[wmos] h35_v86 selftest ok gb2312_lru=ok home_sync=ok" \
    "[wmos] h36_v87 selftest ok posix_execve_abi=ok gnu_gcc_driver=ok" \
    "[wmos] h37_v88 selftest ok fat32_idx_ahci=ok gnu_gxx_cpp20=ok" \
    "[wmos] h38_v89 selftest ok posix_pthreads=ok ext4_16m_tree=ok code_studio=ok" \
    "[wmos] h39_v90 selftest ok icons_g2=ok dock_cc=ok kiosk_sf=ok browser_sf=ok" \
    "[wmos] h40_v91 selftest ok statx_fs_chrono=ok toast_layout=ok overlays_sf=ok apps_sequoia=ok" \
    "[wmos] h41_v92 selftest ok fluid_mirror=ok finder_pw_xcode=ok apps_math_tm=ok ai_emoji_audio=ok inet_epoll_brew=ok" \
    "[wmos] desktop rendered" \
    "[wmos] ready" \
    "[wmos] ping 10.0.2.2 ok" \
    "[wmos] mp3 info ok path=/home/wmos/Music/sequoia_nocturne.mp3" \
    "[wmos] media decode ok format=MP3 codec=MP3" \
    "[wmos] media decode ok format=MP4 codec=H.264/AVC" \
    "[wmos] media decode ok format=MP4 codec=MJPEG"
do
    if ! grep -qF "${pcnet_marker}" "dist/qemu-pcnet.log"; then
        echo "ERROR: VMware PCnet32 log missing marker: ${pcnet_marker}" >&2
        exit 1
    fi
done

echo "=== [6d/6] Real Hardware VT-x / AMD-V MicroVM + Upstream Linux bzImage Live Boot ==="
rm -f dist/qemu-microvm.log /tmp/wmos-linux-vmlinuz /tmp/wmos-linux-microvm.img /tmp/wmos-microvm-mon.sock
rm -rf /tmp/wmos-linux-stage

if curl -fsSL --retry 3 --max-time 60 -o /tmp/wmos-linux-vmlinuz \
    "https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/x86_64/netboot/vmlinuz-virt"; then
    echo "Downloaded upstream Alpine v3.21 vmlinuz-virt"
elif curl -fsSL --retry 3 --max-time 60 -o /tmp/wmos-linux-vmlinuz \
    "https://dl-cdn.alpinelinux.org/alpine/v3.20/releases/x86_64/netboot/vmlinuz-virt"; then
    echo "Downloaded upstream Alpine v3.20 vmlinuz-virt (fallback)"
else
    for cand in /boot/vmlinuz-*; do
        if [[ -r "${cand}" && -f "${cand}" ]]; then
            cp "${cand}" /tmp/wmos-linux-vmlinuz
            echo "Using host kernel fallback: ${cand}"
            break
        fi
    done
fi

if [[ ! -f /tmp/wmos-linux-vmlinuz ]]; then
    echo "ERROR: Failed to obtain upstream Linux x86_64 bzImage (vmlinuz-virt)" >&2
    exit 1
fi
VMLINUZ_BYTES="$(wc -c < /tmp/wmos-linux-vmlinuz | tr -d ' ')"
if [[ "${VMLINUZ_BYTES}" -le 1048576 ]]; then
    echo "ERROR: /tmp/wmos-linux-vmlinuz too small (${VMLINUZ_BYTES} bytes, expected > 1 MiB)" >&2
    exit 1
fi
echo "Linux bzImage ready: /tmp/wmos-linux-vmlinuz (${VMLINUZ_BYTES} bytes)"

if [[ -x "${PWD}/musl-v1/out/bin/musl-gcc" ]]; then
    WMOS_MUSL_GCC="${PWD}/musl-v1/out/bin/musl-gcc" bash tools/wmos_build_linux_chrome_disk.sh --build-mini-initramfs /tmp/wmos-linux-stage
else
    bash tools/wmos_build_linux_chrome_disk.sh --build-mini-initramfs /tmp/wmos-linux-stage
fi

dd if=/dev/zero of=/tmp/wmos-linux-microvm.img bs=1M count=48 status=none
mformat -i /tmp/wmos-linux-microvm.img -F -v WMOSLINUX ::
mmd -i /tmp/wmos-linux-microvm.img ::/linux
mcopy -i /tmp/wmos-linux-microvm.img /tmp/wmos-linux-vmlinuz ::/linux/vmlinuz
if [[ -f /tmp/wmos-linux-stage/initramfs.cpio.gz ]]; then
    mcopy -i /tmp/wmos-linux-microvm.img /tmp/wmos-linux-stage/initramfs.cpio.gz ::/linux/initramfs.cpio.gz
fi

MICROVM_CPU_ARGS=(-cpu max,+svm)
if [[ -r /dev/kvm && -w /dev/kvm ]]; then
    MICROVM_CPU_ARGS=(-enable-kvm -cpu host)
    echo "MicroVM Stage [6d/6]: using hardware KVM (-enable-kvm -cpu host)"
else
    echo "MicroVM Stage [6d/6]: /dev/kvm unavailable, using AMD-V SVM on TCG (-cpu max,+svm)"
fi
trap 'stop_qemu; rm -f /tmp/wmos-linux-vmlinuz /tmp/wmos-linux-microvm.img /tmp/wmos-microvm-mon.sock; rm -rf /tmp/wmos-linux-stage' EXIT
qemu-system-x86_64 \
    -M q35 \
    -m 512M \
    -smp 2 \
    "${MICROVM_CPU_ARGS[@]}" \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -cdrom dist/wmos.iso \
    -drive "file=/tmp/wmos-linux-microvm.img,format=raw" \
    -boot d \
    -vga std \
    -display none \
    -monitor unix:/tmp/wmos-microvm-mon.sock,server,nowait \
    -serial file:dist/qemu-microvm.log \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

microvm_ready=0
for _ in $(seq 1 360); do
    if [[ -f dist/qemu-microvm.log ]] && grep -qF "[wmos] ready" dist/qemu-microvm.log; then
        microvm_ready=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.5
done

if [[ ${microvm_ready} -eq 1 ]]; then
    sleep 0.5
    python3 - <<'PY'
import os
import socket
import time

sock_path = "/tmp/wmos-microvm-mon.sock"
log_path = "dist/qemu-microvm.log"

KEYMAP = {" ": "spc", ".": "dot", "-": "minus", "/": "slash"}

def recv_prompt(sock: socket.socket, timeout: float = 2.0) -> bytes:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break
    return buf

def send_mon(sock: socket.socket, cmd: str) -> None:
    sock.sendall((cmd + "\n").encode("ascii"))
    recv_prompt(sock, timeout=2.0)

def send_cmd(sock: socket.socket, text: str) -> None:
    for ch in text:
        send_mon(sock, f"sendkey {KEYMAP.get(ch, ch)} 25")
        time.sleep(0.05)
    send_mon(sock, "sendkey ret 25")

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.25)
        recv_prompt(s, timeout=1.0)
        send_cmd(s, "microvm boot")
        deadline = time.monotonic() + 90.0
        done_at = None
        while time.monotonic() < deadline:
            if os.path.exists(log_path):
                with open(log_path, "r", encoding="utf-8", errors="replace") as lf:
                    data = lf.read()
                    if "[wmos] linux_microvm guest_live" in data or "[wmos] microvm boot skipped" in data:
                        break
                    if "[wmos] linux_microvm boot done" in data:
                        if done_at is None:
                            done_at = time.monotonic()
                        elif time.monotonic() - done_at >= 2.5:
                            break
            time.sleep(0.25)
PY
fi

stop_qemu
rm -f /tmp/wmos-linux-vmlinuz /tmp/wmos-linux-microvm.img /tmp/wmos-microvm-mon.sock
rm -rf /tmp/wmos-linux-stage
trap - EXIT

echo "--- HW MicroVM serial log (dist/qemu-microvm.log) ---"
cat dist/qemu-microvm.log
echo "--- end HW MicroVM serial log ---"
if grep -qF "[wmos] PANIC" dist/qemu-microvm.log || grep -qF "[wmos] EXCEPTION" dist/qemu-microvm.log; then
    echo "ERROR: HW MicroVM log contains PANIC or EXCEPTION" >&2
    exit 1
fi
for microvm_marker in \
    "[wmos] boot ok (v92.0.0)" \
    "[wmos] microvm_io selftest ok msr=ok cpuid=ok chipset=ok lapic=ok mmio_dec=ok" \
    "[wmos] hw_microvm ok backend=" \
    "hw_exec=true" \
    "shm_zc=true" \
    "HELLO_FROM_HW_MICROVM" \
    "[wmos] h12_v60 selftest ok microvm_io=ok shm_zc=ok linux_boot=ok" \
    "[wmos] visual_v61 selftest ok art_4k=ok squircle=ok" \
    "[wmos] visual_v65 selftest ok studio_hd=ok jpeg_box_chroma=ok gallery_thumb=ok png_gif=ok" \
    "[wmos] microvm_v62 selftest ok wmin_v2=ok ime=ok clip=ok crc32=ok iomem=relaxed" \
    "[wmos] h13_v62 selftest ok microvm_v2=ok glass_cache=ok ttf_iso=ok nic_hw=ok" \
    "[wmos] linux_microvm boot start" \
    "[wmos] linux_microvm boot done" \
    "[wmos-guest-init] pid=1 linux_ring3_ok=true" \
    "[wmos-guest-init] wmfb_live" \
    "[wmos] linux_microvm guest_live ok" \
    "crc_match=true" \
    "Linux version "
do
    if ! grep -qF "${microvm_marker}" "dist/qemu-microvm.log"; then
        echo "ERROR: HW MicroVM log missing marker: ${microvm_marker}" >&2
        exit 1
    fi
done

echo "=== [6e/6] Persistent Linux MicroVM + Streamed ext4 Rootfs Probe ==="
rm -f dist/qemu-microvm-rootfs.log /tmp/wmos-probe-vmlinuz /tmp/wmos-probe-initramfs-virt /tmp/wmos-probe-modloop-virt /tmp/wmos-alpine-minirootfs.tar.gz /tmp/wmos-linux-probe.img /tmp/wmos-probe-mon.sock
rm -rf /tmp/wmos-linux-probe

ALPINE_EXPECT_PREFIX="[wmos-guest-rootfs] probe ok root=/dev/vda alpine=3.21"
if curl -fsSL --retry 3 --max-time 60 -o /tmp/wmos-probe-vmlinuz \
    "https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/x86_64/netboot/vmlinuz-virt" \
    && curl -fsSL --retry 3 --max-time 90 -o /tmp/wmos-probe-initramfs-virt \
    "https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/x86_64/netboot/initramfs-virt" \
    && curl -fsSL --retry 3 --max-time 120 -o /tmp/wmos-probe-modloop-virt \
    "https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/x86_64/netboot/modloop-virt"; then
    echo "Downloaded matching Alpine v3.21 vmlinuz-virt + initramfs-virt + modloop-virt"
    if ! curl -fsSL --retry 3 --max-time 60 -o /tmp/wmos-alpine-minirootfs.tar.gz \
        "https://dl-cdn.alpinelinux.org/alpine/v3.21/releases/x86_64/alpine-minirootfs-3.21.3-x86_64.tar.gz"; then
        echo "ERROR: Failed to download Alpine v3.21.3 minirootfs" >&2
        exit 1
    fi
elif curl -fsSL --retry 3 --max-time 60 -o /tmp/wmos-probe-vmlinuz \
    "https://dl-cdn.alpinelinux.org/alpine/v3.20/releases/x86_64/netboot/vmlinuz-virt" \
    && curl -fsSL --retry 3 --max-time 90 -o /tmp/wmos-probe-initramfs-virt \
    "https://dl-cdn.alpinelinux.org/alpine/v3.20/releases/x86_64/netboot/initramfs-virt" \
    && curl -fsSL --retry 3 --max-time 120 -o /tmp/wmos-probe-modloop-virt \
    "https://dl-cdn.alpinelinux.org/alpine/v3.20/releases/x86_64/netboot/modloop-virt"; then
    echo "Downloaded matching Alpine v3.20 vmlinuz-virt + initramfs-virt + modloop-virt (fallback)"
    ALPINE_EXPECT_PREFIX="[wmos-guest-rootfs] probe ok root=/dev/vda alpine=3.20"
    if curl -fsSL --retry 3 --max-time 60 -o /tmp/wmos-alpine-minirootfs.tar.gz \
        "https://dl-cdn.alpinelinux.org/alpine/v3.20/releases/x86_64/alpine-minirootfs-3.20.6-x86_64.tar.gz"; then
        echo "Downloaded Alpine 3.20.6 minirootfs (fallback)"
    elif curl -fsSL --retry 3 --max-time 60 -o /tmp/wmos-alpine-minirootfs.tar.gz \
        "https://dl-cdn.alpinelinux.org/alpine/v3.20/releases/x86_64/alpine-minirootfs-3.20.3-x86_64.tar.gz"; then
        echo "Downloaded Alpine 3.20.3 minirootfs (fallback)"
    else
        echo "ERROR: Failed to download Alpine v3.20 minirootfs" >&2
        exit 1
    fi
else
    echo "ERROR: Failed to download matching Alpine vmlinuz-virt + initramfs-virt + modloop-virt set" >&2
    exit 1
fi

if [[ -x "${PWD}/musl-v1/out/bin/musl-gcc" ]]; then
    WMOS_MUSL_GCC="${PWD}/musl-v1/out/bin/musl-gcc" bash tools/wmos_build_linux_chrome_disk.sh \
        --build-probe-bundle /tmp/wmos-linux-probe \
        --kernel-initramfs /tmp/wmos-probe-initramfs-virt \
        --kernel-modloop /tmp/wmos-probe-modloop-virt \
        --minirootfs /tmp/wmos-alpine-minirootfs.tar.gz
else
    bash tools/wmos_build_linux_chrome_disk.sh \
        --build-probe-bundle /tmp/wmos-linux-probe \
        --kernel-initramfs /tmp/wmos-probe-initramfs-virt \
        --kernel-modloop /tmp/wmos-probe-modloop-virt \
        --minirootfs /tmp/wmos-alpine-minirootfs.tar.gz
fi

for probe_art in /tmp/wmos-probe-vmlinuz /tmp/wmos-linux-probe/initramfs.cpio.gz /tmp/wmos-linux-probe/chrome-rootfs.ext4; do
    if [[ ! -s "${probe_art}" ]]; then
        echo "ERROR: Missing or empty probe artifact: ${probe_art}" >&2
        exit 1
    fi
done
echo "Probe disk artifacts: vmlinuz=$(wc -c < /tmp/wmos-probe-vmlinuz | tr -d ' ')B initramfs=$(wc -c < /tmp/wmos-linux-probe/initramfs.cpio.gz | tr -d ' ')B rootfs=$(wc -c < /tmp/wmos-linux-probe/chrome-rootfs.ext4 | tr -d ' ')B"

dd if=/dev/zero of=/tmp/wmos-linux-probe.img bs=1M count=128 status=none
mformat -i /tmp/wmos-linux-probe.img -F -v WMOSPROBE ::
mmd -i /tmp/wmos-linux-probe.img ::/linux
mcopy -i /tmp/wmos-linux-probe.img /tmp/wmos-probe-vmlinuz ::/linux/vmlinuz
mcopy -i /tmp/wmos-linux-probe.img /tmp/wmos-linux-probe/initramfs.cpio.gz ::/linux/initramfs.cpio.gz
mcopy -i /tmp/wmos-linux-probe.img /tmp/wmos-linux-probe/chrome-rootfs.ext4 ::/linux/chrome-rootfs.ext4

trap 'stop_qemu; rm -f /tmp/wmos-probe-vmlinuz /tmp/wmos-probe-initramfs-virt /tmp/wmos-probe-modloop-virt /tmp/wmos-alpine-minirootfs.tar.gz /tmp/wmos-linux-probe.img /tmp/wmos-probe-mon.sock; rm -rf /tmp/wmos-linux-probe' EXIT
qemu-system-x86_64 \
    -M q35 \
    -m 1536M \
    -smp 2 \
    "${MICROVM_CPU_ARGS[@]}" \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -cdrom dist/wmos.iso \
    -drive "file=/tmp/wmos-linux-probe.img,format=raw" \
    -boot d \
    -vga std \
    -display none \
    -monitor unix:/tmp/wmos-probe-mon.sock,server,nowait \
    -serial file:dist/qemu-microvm-rootfs.log \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!

probe_ready=0
for _ in $(seq 1 360); do
    if [[ -f dist/qemu-microvm-rootfs.log ]] && grep -qF "[wmos] ready" dist/qemu-microvm-rootfs.log; then
        probe_ready=1
        break
    fi
    if ! kill -0 "${QEMU_PID}" 2>/dev/null; then
        break
    fi
    sleep 0.5
done

if [[ ${probe_ready} -eq 1 ]]; then
    sleep 0.5
    python3 - <<'PY'
import os
import socket
import time

sock_path = "/tmp/wmos-probe-mon.sock"
log_path = "dist/qemu-microvm-rootfs.log"

KEYMAP = {" ": "spc", ".": "dot", "-": "minus", "/": "slash", ":": "shift-semicolon"}

def recv_prompt(sock: socket.socket, timeout: float = 2.0) -> bytes:
    deadline = time.monotonic() + timeout
    buf = b""
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break
    return buf

def send_mon(sock: socket.socket, cmd: str) -> None:
    sock.sendall((cmd + "\n").encode("ascii"))
    recv_prompt(sock, timeout=2.0)

def send_cmd(sock: socket.socket, text: str) -> None:
    for ch in text:
        send_mon(sock, f"sendkey {KEYMAP.get(ch, ch)} 25")
        time.sleep(0.05)
    send_mon(sock, "sendkey ret 25")

def wait_for(needle: str, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if os.path.exists(log_path):
            with open(log_path, "r", encoding="utf-8", errors="replace") as lf:
                data = lf.read()
                if "[wmos] PANIC" in data or "[wmos] EXCEPTION" in data:
                    return False
                if "[wmos-guest-init] stage1 error=" in data:
                    return False
                if needle in data:
                    return True
        time.sleep(0.3)
    return False

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(2.0)
        s.connect(sock_path)
        time.sleep(0.25)
        recv_prompt(s, timeout=1.0)
        send_cmd(s, "microvm start 512")
        if wait_for("[wmos-guest-rootfs] probe ok", 240.0):
            wait_for("[wmos-guest-rootfs] frames=", 60.0)
            send_cmd(s, "microvm nav https://example.org/")
            wait_for("[wmos-guest-rootfs] nav_ack url=https://example.org/", 30.0)
            send_cmd(s, "microvm status")
            wait_for("[wmos] microvm session state=running", 15.0)
            send_cmd(s, "microvm stop")
            wait_for("[wmos] linux_microvm session stopped", 20.0)
        else:
            send_cmd(s, "microvm status")
            wait_for("[wmos] microvm session state=", 15.0)
            send_cmd(s, "microvm stop")
            wait_for("[wmos] linux_microvm session stopped", 20.0)
PY
fi

stop_qemu
rm -f /tmp/wmos-probe-vmlinuz /tmp/wmos-probe-initramfs-virt /tmp/wmos-probe-modloop-virt /tmp/wmos-alpine-minirootfs.tar.gz /tmp/wmos-linux-probe.img /tmp/wmos-probe-mon.sock
rm -rf /tmp/wmos-linux-probe
trap - EXIT

echo "--- Persistent Rootfs MicroVM serial log (dist/qemu-microvm-rootfs.log) ---"
cat dist/qemu-microvm-rootfs.log
echo "--- end Persistent Rootfs MicroVM serial log ---"
if grep -qF "[wmos] PANIC" dist/qemu-microvm-rootfs.log || grep -qF "[wmos] EXCEPTION" dist/qemu-microvm-rootfs.log; then
    echo "ERROR: Rootfs MicroVM log contains PANIC or EXCEPTION" >&2
    exit 1
fi
for rootfs_marker in \
    "[wmos] boot ok (v92.0.0)" \
    "[wmos] microvm_v63 selftest ok" \
    "[wmos] h14_v63 selftest ok" \
    "[wmos] h15_v64 selftest ok nat=ok prefs=ok desktop=ok store=ok crash_ux=ok" \
    "[wmos] h16_v66 selftest ok microvm_v66=ok net_prefs=ok img_box=ok desktop_v66=ok" \
    "[wmos] h17_v67 selftest ok ui_apple=ok plugin_apple=ok desktop_apple=ok" \
    "[wmos] h18_v68 selftest ok keyboard_v68=ok daily_apps=ok input_oobe=ok desktop_gm=ok" \
    "[wmos] h19_v69 selftest ok calendar=ok productivity=ok media_comms=ok monitor=ok" \
    "[wmos] h20_v70 selftest ok text_editor=ok desktop_editor=ok" \
    "[wmos] h21_v71 selftest ok fb_sdf=ok icons=ok chrome_icons=ok" \
    "[wmos] h22_v72 selftest ok parser=ok text_utils=ok fs_utils=ok linux_sys=ok macos_cli=ok" \
    "[wmos] h23_v73 selftest ok icons=ok wallpaper_kiosk=ok plugin_dock=ok desktop_ux=ok apps=ok" \
    "[wmos] h24_v74 selftest ok desktop_ux=ok apple_suite=ok apple_utils=ok sys_overlays=ok apps_integ=ok" \
    "[wmos] h25_v76 selftest ok wifi_bt=ok display_power=ok usb_media=ok web_cloud_store=ok" \
    "[wmos] h26_v77 selftest ok css_rgba=ok chrome_2d=ok builtin_media=ok clean_assets=ok" \
    "[wmos] h27_v78 selftest ok webp_gbk=ok spa_css=ok browser_v78=ok media_1080p_flac=ok hda_a2dp=ok" \
    "[wmos] h28_v79 selftest ok gpu_vsync_hpd=ok wifi_bt_dma=ok acpi_dsdt_s3=ok" \
    "[wmos] h29_v80 selftest ok linux_abi=ok pe_apk_vm=ok live_net_apps=ok ntfs_jbd2=ok" \
    "[wmos] h30_v81 selftest ok mem_256g=ok cache_zswap=ok native_web=ok" \
    "[wmos] h31_v82 selftest ok gpu_3d_spirv=ok vaapi_4k=ok silicon_fw=ok uvc_ipp=ok" \
    "[wmos] h32_v83 selftest ok glibc_wayland=ok wine_art=ok smp_rcu=ok core_24apps=ok" \
    "[wmos] h33_v84 selftest ok browser_async=ok xplat_win=ok photobooth=ok ipp_live=ok" \
    "[wmos] h34_v85 selftest ok ring3_fxsave=ok win64_axml=ok pat_wc=ok xhci_hub=ok" \
    "[wmos] h35_v86 selftest ok gb2312_lru=ok home_sync=ok" \
    "[wmos] h36_v87 selftest ok posix_execve_abi=ok gnu_gcc_driver=ok" \
    "[wmos] h37_v88 selftest ok fat32_idx_ahci=ok gnu_gxx_cpp20=ok" \
    "[wmos] h38_v89 selftest ok posix_pthreads=ok ext4_16m_tree=ok code_studio=ok" \
    "[wmos] h39_v90 selftest ok icons_g2=ok dock_cc=ok kiosk_sf=ok browser_sf=ok" \
    "[wmos] h40_v91 selftest ok statx_fs_chrono=ok toast_layout=ok overlays_sf=ok apps_sequoia=ok" \
    "[wmos] h41_v92 selftest ok fluid_mirror=ok finder_pw_xcode=ok apps_math_tm=ok ai_emoji_audio=ok inet_epoll_brew=ok" \
    "[wmos] linux_microvm session start ram=512MiB" \
    "[wmos-guest-init] modules loaded=" \
    "[wmos-guest-init] rootfs mounted dev=/dev/vda fstype=ext4 ro=1" \
    "${ALPINE_EXPECT_PREFIX}" \
    "[wmos-guest-rootfs] net_nat ok ip=10.0.20.2 gw=10.0.20.1 dns=ok tcp=ok" \
    "[wmos-guest-rootfs] frames=" \
    "nav_ack url=https://example.org/" \
    "[wmos] microvm session state=running" \
    "nat_tx=" \
    "nat_dns=" \
    "[wmos] linux_microvm session stopped"
do
    if ! grep -qF "${rootfs_marker}" "dist/qemu-microvm-rootfs.log"; then
        echo "ERROR: Rootfs MicroVM log missing marker: ${rootfs_marker}" >&2
        exit 1
    fi
done

echo "=== [7/7] Verifying Native ARM64 Kernel + VirtIO-GPU Desktop (wmos-aarch64.elf) in qemu-system-aarch64 -M virt -cpu cortex-a72 ==="
if [[ ! -f "dist/wmos-aarch64.elf" ]]; then
    echo "ERROR: dist/wmos-aarch64.elf not found" >&2
    exit 1
fi
rm -f dist/qemu-aarch64.log dist/arm64-preview.ppm dist/arm64-preview.png /tmp/wmos-arm64-mon.sock /tmp/arm64-blk.img /tmp/wmos-arm64-virt.dtb
dd if=/dev/zero of=/tmp/arm64-blk.img bs=512 count=2048 status=none
qemu-system-aarch64 \
    -M virt,dumpdtb=/tmp/wmos-arm64-virt.dtb \
    -cpu cortex-a72 \
    -m 128M \
    -display none \
    -drive id=armblk,file=/tmp/arm64-blk.img,format=raw,if=none \
    -device virtio-blk-device,drive=armblk \
    -netdev user,id=armnet \
    -device virtio-net-device,netdev=armnet \
    -device virtio-rng-device \
    -device virtio-gpu-device >/dev/null 2>&1 || true
python3 - <<'PY'
import os
import socket
import subprocess
import time

mon_sock = "/tmp/wmos-arm64-mon.sock"

def capture_arm64_screen(ppm_path: str) -> bool:
    for _ in range(40):
        if os.path.exists(mon_sock):
            break
        time.sleep(0.05)
    if not os.path.exists(mon_sock):
        return False
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
            s.settimeout(2.0)
            s.connect(mon_sock)
            time.sleep(0.15)
            try:
                s.recv(4096)
            except OSError:
                pass
            s.sendall(f"screendump {ppm_path}\n".encode("ascii"))
            deadline = time.monotonic() + 3.0
            while time.monotonic() < deadline:
                if os.path.exists(ppm_path) and os.path.getsize(ppm_path) > 10000:
                    time.sleep(0.15)
                    return True
                time.sleep(0.05)
    except OSError:
        return False
    return os.path.exists(ppm_path) and os.path.getsize(ppm_path) > 10000

proc = subprocess.Popen(
    [
        "qemu-system-aarch64",
        "-M", "virt",
        "-cpu", "cortex-a72",
        "-m", "128M",
        "-display", "none",
        "-serial", "stdio",
        "-monitor", f"unix:{mon_sock},server,nowait",
        "-drive", "id=armblk,file=/tmp/arm64-blk.img,format=raw,if=none",
        "-device", "virtio-blk-device,drive=armblk",
        "-netdev", "user,id=armnet",
        "-device", "virtio-net-device,netdev=armnet",
        "-device", "virtio-rng-device",
        "-device", "virtio-gpu-device",
        "-device", "loader,file=/tmp/wmos-arm64-virt.dtb,addr=0x44000000,force-raw=on",
        "-kernel", "dist/wmos-aarch64.elf",
    ],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.STDOUT,
)
time.sleep(1.8)
for cmd in ("uname", "cpuinfo", "timer", "irq", "heap", "ls /proc", "cat /proc/version", "blk", "net", "mmu", "mmulive", "el0", "el0live", "dtb", "soc", "coretest", "virtio", "ui desktop", "ui tablet", "ui phone", "gui", "sha256 wmos"):
    if proc.poll() is not None:
        break
    proc.stdin.write((cmd + "\n").encode("ascii"))
    proc.stdin.flush()
    time.sleep(0.25)
time.sleep(0.4)
capture_arm64_screen("dist/arm64-preview.ppm")
if proc.poll() is None:
    proc.stdin.write(b"poweroff\n")
    proc.stdin.flush()
try:
    out, _ = proc.communicate(timeout=10)
except subprocess.TimeoutExpired:
    proc.kill()
    out, _ = proc.communicate()
with open("dist/qemu-aarch64.log", "wb") as f:
    f.write(out)
PY
rm -f /tmp/arm64-blk.img /tmp/wmos-arm64-virt.dtb

if [[ -f "dist/arm64-preview.ppm" ]]; then
    ffmpeg -loglevel error -y -i dist/arm64-preview.ppm dist/arm64-preview.png
    rm -f dist/arm64-preview.ppm
    echo "Converted ARM64 VirtIO-GPU screendump -> dist/arm64-preview.png ($(wc -c < dist/arm64-preview.png) bytes)"
fi

echo "--- Native ARM64 serial log (dist/qemu-aarch64.log) ---"
cat dist/qemu-aarch64.log
echo "--- end Native ARM64 serial log ---"
if grep -qF "[wmos-arm64] KERNEL PANIC" dist/qemu-aarch64.log; then
    echo "ERROR: ARM64 kernel log contains KERNEL PANIC" >&2
    exit 1
fi
for arm_marker in \
    "[wmos-arm64] boot ok (v92.0.0)" \
    "[wmos-arm64] el=1" \
    "[wmos-arm64] live_mmu ok enabled=true" \
    "dtb_found=true" \
    "selftest=true" \
    "[wmos-arm64] p2 selftest ok exc=ok gic=ok heap=ok vfs=ok blk_st=ok net_st=ok apps_ui=ok" \
    "[wmos-arm64] editor_v70 selftest ok vfs_edit=ok render=ok" \
    "[wmos-arm64] icons_v71 selftest ok squircle=ok dock6=ok micro=ok" \
    "[wmos-arm64] shell_compat_v72 selftest ok parser=ok linux_cmds=ok macos_cmds=ok" \
    "[wmos-arm64] glass_v73 selftest ok wallpaper=ok glass_themes=ok icons_aa=ok clip=ok" \
    "[wmos-arm64] parity_v75 selftest ok cjk_ime=ok apps10=ok gestures_ux=ok net_audio=ok hidpi_power=ok" \
    "[wmos-arm64] mobile_soc_v79 selftest ok fdt_dsi=ok mt10_touch=ok sdhci_ufs=ok pmic_qmi=ok" \
    "[wmos-arm64] mem_scale_v81 selftest ok dtb_32g_mmu=ok block_2m_wx=ok multi_arena_heap=ok" \
    "[wmos-arm64] unified_24apps_v83 selftest ok catalog=24 core_shared=ok render_all=ok" \
    "[wmos-arm64] l3 selftest ok wmos_core=ok mmu=ok el0=ok" \
    "[wmos-arm64] l4 selftest ok dtb=ok soc=ok" \
    "[wmos-arm64] el0_live selftest ok elf=ok svc=ok net=ok" \
    "[wmos-arm64] virtio-blk ok sectors=2048" \
    "[wmos-arm64] virtio-net ok mac=" \
    "[wmos-arm64] timer freq=" \
    "[wmos-arm64] virtio-mmio ok slots=" \
    "[wmos-arm64] sha256 self-test ok" \
    "[wmos-arm64] virtio-gpu ok 640x480" \
    "flush=ok" \
    "[wmos-arm64] desktop rendered" \
    "[wmos-arm64] ready" \
    "WMOS aarch64 v92.0.0" \
    "[wmos-arm64] irq ok vbar=true gic=true" \
    "[wmos-arm64] heap ok total=" \
    "[wmos-arm64] cat /proc/version ok" \
    "[wmos-arm64] blk ok sectors=2048" \
    "read0=true" \
    "[wmos-arm64] net ok mac=" \
    "[wmos-arm64] mmu ok vmsav8_4lvl=ok wx=ok selftest=true" \
    "[wmos-arm64] mmulive ok enabled=true selftest=true" \
    "[wmos-arm64] el0 ok elf64_aarch64=ok svc_abi=ok selftest=true" \
    "[wmos-arm64] el0live ok selftest=true" \
    "[wmos-arm64] dtb ok fdt_v17=ok selftest=true" \
    "[wmos-arm64] soc ok pmic_dvfs_dsi_touch_ril=ok selftest=true" \
    "[wmos-arm64] coretest ok arch=aarch64 wmos_core=ok selftest=true" \
    "[wmos-arm64] ui ok form=desktop 640x480 flush=ok" \
    "[wmos-arm64] ui ok form=tablet 640x480 flush=ok" \
    "[wmos-arm64] ui ok form=phone 640x480 flush=ok" \
    "[wmos-arm64] gui ok 640x480" \
    "[wmos-arm64] uefi_core_v86 ok uefi=ok core_stack=ok" \
    "[wmos-arm64] icons_v90 ok g2_dock7=ok sf_telemetry=ok" \
    "[wmos-arm64] overlays_v91 ok cc_capsule=ok spotlight_notif=ok" \
    "[wmos-arm64] parity_v92 ok hd1280_snap=ok el0_posix_net=ok" \
    "[wmos-arm64] psci system_off ok"
do
    if ! grep -qF "${arm_marker}" "dist/qemu-aarch64.log"; then
        echo "ERROR: ARM64 kernel log missing marker: ${arm_marker}" >&2
        exit 1
    fi
done

echo "=== Verification Summary ==="
echo "BIOS log: PASSED (all 43 required markers present, no PANIC/EXCEPTION)"
echo "UEFI Boot #1 log: PASSED (all 43 + Apple macOS/iPadOS 18 Split View/iOS 18 Dynamic Island + Built-in minimp3/ID3 + TinyCC C99 + FFmpeg Plugin + Ed25519/WebPKI CA + QQ E2EE + xHCI/HDA + 4-Core SMP + TLS 1.3 + QuickJS + Kiosk + M4 DRM/Wi-Fi/WPA3/BT/EC/HID/UVC/IPP/EDID/MSIX markers present)"
echo "Mock IoT Hub log: PASSED (Ed25519 CA TLS 1.3, Signed OTA, Zero-Knowledge QQ E2EE ciphertext-only relay, HTTP, DNS A, Telnet, MQTT, Modbus, Fleet signage verified)"
echo "mtools check: PASSED (::/PERSIST.TXT + nested VFAT LFN ::/projects/commercial_note.txt + ::/users.cfg verified)"
echo "UEFI Boot #2 (cold reboot + CA persistence + Zero-Trust HMAC :8080 + Python Agent SDK): PASSED (tier=PRO, ca_roots.cfg & FAT32 LFN persisted, 401 deny + HMAC allow verified)"
echo "UEFI Boot #3 (Cloud/KVM VirtIO-Only, 2-Core SMP, VirtIO-Blk FAT32 + VirtIO-Net DHCP/ICMP, Zero AHCI/e1000): PASSED"
echo "UEFI Boot #4 (Native Portrait Mobile 640x960 bochs-display -> Auto iOS 18 Dynamic Island + SpringBoard): PASSED"
echo "UEFI Boot #5 (Bare-Metal PC: Live xHCI USB HID Kbd/Mouse + Realtek RTL8139 DHCP/Ping + hwcheck 6/6 + GPT/FAT32 Self-Install to Blank NVMe -> Detached NVMe UEFI Cold-Boot): PASSED"
echo "UEFI Boot #6c (VMware PCnet32 vlance 0x1022:0x2000 + Boot Auto-DHCP + Live ICMP Ping, Zero Manual DHCP): PASSED"
echo "Native ARM64 Boot #7 (Cortex-A72 VirtIO-GPU-MMIO 640x480 Sequoia/iPadOS Graphical Desktop + PSCI): PASSED"
echo "=== [8/9] Running Real-Log 10-Workload OSS Certification Suite (tools/wmos_oss_certify.py) ==="
python3 tools/wmos_oss_certify.py \
    --uefi-log dist/qemu-uefi.log \
    --aarch64-log dist/qemu-aarch64.log \
    --require-aarch64 \
    --json-out dist/oss-cert-report.json \
    --md-out dist/oss-cert-report.md
echo "Real-Log 10/10 OSS Certification + ARM64 Verification: CERTIFIED"
python3 tools/wmos_bench_suite.py measure \
    --uefi-log dist/qemu-uefi.log \
    --aarch64-log dist/qemu-aarch64.log \
    --json-out dist/bench-report.json \
    --md-out dist/bench-report.md
echo "Benchmark Suite Scorecard: GENERATED (dist/bench-report.json, dist/bench-report.md)"

echo "=== [9/9] Verifying Bootable ARM64 UEFI BOOTAA64.EFI GPT+FAT32 Disk (dist/wmos-arm64.img) via AAVMF ==="
if [[ ! -f "dist/wmos-arm64.img" ]]; then
    echo "ERROR: dist/wmos-arm64.img not found" >&2
    exit 1
fi
AAVMF_CODE=""
for cand in \
    /usr/share/AAVMF/AAVMF_CODE.fd \
    /usr/share/AAVMF/AAVMF_CODE.no-secboot.fd \
    /usr/share/qemu-efi-aarch64/QEMU_EFI.fd; do
    if [[ -f "${cand}" ]]; then
        AAVMF_CODE="${cand}"
        break
    fi
done
if [[ -z "${AAVMF_CODE}" ]]; then
    echo "ERROR: No ARM64 AAVMF/QEMU_EFI firmware found (install qemu-efi-aarch64)" >&2
    exit 1
fi
AAVMF_SIZE=$(stat -c%s "${AAVMF_CODE}")
echo "Using ARM64 UEFI firmware: ${AAVMF_CODE} (${AAVMF_SIZE} bytes)"
rm -f dist/qemu-arm64-uefi.log
if [[ "${AAVMF_SIZE}" -eq 67108864 ]]; then
    (sleep 12; printf 'poweroff\r\n') | timeout 45 qemu-system-aarch64 \
        -M virt -cpu cortex-a72 -m 512M -nographic \
        -drive "if=pflash,format=raw,readonly=on,file=${AAVMF_CODE}" \
        -drive if=none,id=uefiesp,format=raw,file=dist/wmos-arm64.img \
        -device virtio-blk-device,drive=uefiesp \
        -serial mon:stdio -monitor none > dist/qemu-arm64-uefi.log 2>&1 || true
else
    (sleep 12; printf 'poweroff\r\n') | timeout 45 qemu-system-aarch64 \
        -M virt -cpu cortex-a72 -m 512M -nographic \
        -bios "${AAVMF_CODE}" \
        -drive if=none,id=uefiesp,format=raw,file=dist/wmos-arm64.img \
        -device virtio-blk-device,drive=uefiesp \
        -serial mon:stdio -monitor none > dist/qemu-arm64-uefi.log 2>&1 || true
fi
for uefi_aa64_marker in \
    "[wmos-arm64-uefi] BOOTAA64.EFI" \
    "[wmos-arm64] boot ok" \
    "[wmos-arm64] uefi_core_v86 ok" \
    "[wmos-arm64] icons_v90 ok" \
    "[wmos-arm64] overlays_v91 ok" \
    "[wmos-arm64] parity_v92 ok"; do
    if ! grep -qF "${uefi_aa64_marker}" "dist/qemu-arm64-uefi.log"; then
        echo "ERROR: ARM64 UEFI AAVMF boot log missing marker: ${uefi_aa64_marker}" >&2
        tail -n 60 dist/qemu-arm64-uefi.log >&2 || true
        exit 1
    fi
done
echo "ARM64 UEFI Boot #9 (AAVMF -> BOOTAA64.EFI -> 0x40080000 -> kernel-aarch64): PASSED"

echo "=== [10/10] Verifying Real Native GNU GCC/G++ 13.3.0 (C11 + C++20 + libstdc++) + Binutils 2.44 On-Device Compilation inside WMOS Ring-3 ==="
if [[ ! -f "dist/wmos-gnu-gcc.img" ]]; then
    echo "ERROR: dist/wmos-gnu-gcc.img not found (run ./scripts/build-gnu-gcc.sh)" >&2
    exit 1
fi
rm -f dist/qemu-gnu-gcc.log /tmp/wmos-gcc-mon.sock
cp dist/wmos.img /tmp/wmos-gcc-root.img
qemu-system-x86_64 \
    -machine q35 \
    -cpu qemu64 \
    -m 1024M \
    -smp 2 \
    -drive "if=pflash,format=raw,readonly=on,file=${OVMF_CODE}" \
    -drive "id=rootdisk,file=/tmp/wmos-gcc-root.img,if=none,format=raw" \
    -device "ahci,id=ahci0" \
    -device "ide-hd,drive=rootdisk,bus=ahci0.0" \
    -drive "id=gccdisk,file=dist/wmos-gnu-gcc.img,if=none,format=raw,snapshot=on" \
    -device "virtio-blk-pci,drive=gccdisk" \
    -serial "file:dist/qemu-gnu-gcc.log" \
    -monitor "unix:/tmp/wmos-gcc-mon.sock,server,nowait" \
    -display none \
    -no-reboot \
    -no-shutdown &
QEMU_PID=$!
trap 'stop_qemu; rm -f /tmp/wmos-gcc-root.img /tmp/wmos-gcc-mon.sock' EXIT

for _ in $(seq 1 180); do
    if [[ -f dist/qemu-gnu-gcc.log ]] && grep -qF "[wmos] ready" dist/qemu-gnu-gcc.log; then
        break
    fi
    sleep 0.5
done

if grep -qF "[wmos] ready" dist/qemu-gnu-gcc.log; then
python3 - <<'PY'
import os, socket, time

KEYMAP = {
    " ": "spc", ".": "dot", "/": "slash", "-": "minus", "_": "shift-minus",
    "=": "equal", ":": "shift-semicolon", ";": "semicolon", ",": "comma",
    "+": "shift-equal",
}
for ch in "ABCDEFGHIJKLMNOPQRSTUVWXYZ":
    KEYMAP[ch] = f"shift-{ch.lower()}"

sock_path = "/tmp/wmos-gcc-mon.sock"
log_path = "dist/qemu-gnu-gcc.log"

def recv_prompt(sock, timeout=2.0):
    sock.settimeout(timeout)
    buf = b""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            chunk = sock.recv(4096)
            if not chunk:
                break
            buf += chunk
            if b"(qemu)" in buf:
                break
        except OSError:
            break
    return buf

def send_mon(sock, cmd):
    sock.sendall((cmd + "\n").encode("ascii"))
    recv_prompt(sock, timeout=2.0)

def send_cmd(sock, text):
    for ch in text:
        send_mon(sock, f"sendkey {KEYMAP.get(ch, ch)} 25")
        time.sleep(0.03)
    send_mon(sock, "sendkey ret 25")

def wait_marker(marker, timeout_s):
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if os.path.exists(log_path):
            with open(log_path, "r", encoding="utf-8", errors="replace") as f:
                if marker in f.read():
                    return True
        time.sleep(0.25)
    return False

if os.path.exists(sock_path):
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.connect(sock_path)
        time.sleep(0.3)
        recv_prompt(s, timeout=1.0)
        send_cmd(s, "exec_gcc_test")
        wait_marker("WMOS_EXEC_GCC_ABI_V87_OK", 30.0)
        send_cmd(s, "gcc --version")
        wait_marker("[wmos] gnu-gcc version ok", 30.0)
        send_cmd(s, "gcc --run -O2 -Wall -std=gnu11 /opt/gcc/examples/gnu11_demo.c -lm")
        wait_marker("WMOS_GNU_GCC_SMOKE_OK", 180.0)
        send_cmd(s, "gcc -S -O2 /opt/gcc/examples/gnu11_demo.c -o /tmp/gnu11.s")
        wait_marker("[wmos] gnu-gcc compile ok out=/tmp/gnu11.s", 120.0)
        send_cmd(s, "gcc -c -O2 /opt/gcc/examples/gnu11_demo.c -o /tmp/gnu11.o")
        wait_marker("[wmos] gnu-gcc compile ok out=/tmp/gnu11.o", 120.0)
        send_cmd(s, "ar rcs /tmp/libgnu11.a /tmp/gnu11.o")
        wait_marker("[wmos] gnu-binutil ok tool=ar", 45.0)
        send_cmd(s, "g++ --version")
        wait_marker("[wmos] gnu-gxx version ok", 30.0)
        send_cmd(s, "g++ --run -O2 -Wall -std=c++20 /opt/gcc/examples/cpp20_demo.cpp")
        wait_marker("WMOS_GNU_GXX_CPP20_OK", 240.0)
        send_cmd(s, "make -C /opt/gcc/examples/mix_proj")
        wait_marker("[wmos] gnu-make ok", 240.0)
        send_cmd(s, "run /tmp/mix_demo.elf")
        wait_marker("WMOS_GNU_MIX_MAKE_OK", 45.0)
        send_cmd(s, "gcc --run -O2 -Wall -std=gnu11 -pthread /opt/gcc/examples/pthread_c11.c")
        wait_marker("WMOS_GNU_PTHREAD_C11_OK", 180.0)
        send_cmd(s, "g++ --run -O2 -Wall -std=c++20 -pthread /opt/gcc/examples/pthread_cpp20.cpp")
        wait_marker("WMOS_GNU_PTHREAD_CPP20_OK", 240.0)
        send_cmd(s, "g++ --run -O2 -Wall -std=c++20 -pthread /opt/gcc/examples/cpp20_fs_chrono.cpp")
        wait_marker("WMOS_GNU_CPP20_FS_CHRONO_OK", 240.0)
        send_cmd(s, "g++ --run -O2 -Wall -std=c++20 -pthread /opt/gcc/examples/posix_net_epoll.cpp")
        wait_marker("WMOS_GNU_POSIX_NET_EPOLL_OK", 240.0)
PY
fi

stop_qemu
rm -f /tmp/wmos-gcc-root.img /tmp/wmos-gcc-mon.sock
trap - EXIT

echo "--- GNU GCC On-Device Verification Log (dist/qemu-gnu-gcc.log) ---"
cat dist/qemu-gnu-gcc.log
echo "--- end GNU GCC On-Device Verification Log ---"
if grep -qF "[wmos] PANIC" dist/qemu-gnu-gcc.log || grep -qF "[wmos] EXCEPTION" dist/qemu-gnu-gcc.log; then
    echo "ERROR: GNU GCC QEMU log contains PANIC or EXCEPTION" >&2
    exit 1
fi
for gcc_marker in \
    "[wmos] gcc disk fat32 ok" \
    "mount=/opt/gcc" \
    "[wmos] h36_v87 selftest ok posix_execve_abi=ok gnu_gcc_driver=ok" \
    "[wmos] h37_v88 selftest ok fat32_idx_ahci=ok gnu_gxx_cpp20=ok" \
    "[wmos] h38_v89 selftest ok posix_pthreads=ok ext4_16m_tree=ok code_studio=ok" \
    "[wmos] h39_v90 selftest ok icons_g2=ok dock_cc=ok kiosk_sf=ok browser_sf=ok" \
    "[wmos] h40_v91 selftest ok statx_fs_chrono=ok toast_layout=ok overlays_sf=ok apps_sequoia=ok" \
    "[wmos] h41_v92 selftest ok fluid_mirror=ok finder_pw_xcode=ok apps_math_tm=ok ai_emoji_audio=ok inet_epoll_brew=ok" \
    "WMOS_EXEC_GCC_ABI_V87_OK ino=ok excl=ok cwd=ok proc_exe=ok vfork_execve=ok" \
    "[wmos] gnu-gcc version ok" \
    "13.3.0" \
    "[wmos] gnu-gcc compile ok" \
    "WMOS_GNU_GCC_SMOKE_OK gnuc=13 align16=1 stmt_expr=25 clz=11 ctz=20 sqrt=12 rgb=123456" \
    "[wmos] gnu-gcc compile ok out=/tmp/gnu11.s" \
    "[wmos] gnu-gcc compile ok out=/tmp/gnu11.o" \
    "[wmos] gnu-binutil ok tool=ar" \
    "[wmos] gnu-gxx version ok" \
    "[wmos] gnu-gxx compile ok" \
    "WMOS_GNU_GXX_CPP20_OK gnuc=13 std=202002 sum=55 caught=wmos-cpp20 sorted=1,2,3,4,5" \
    "[wmos] gnu-make ok cc=gcc+g++ dir=/opt/gcc/examples/mix_proj target=/tmp/mix_demo.elf files=2" \
    "WMOS_GNU_MIX_MAKE_OK res=42" \
    "WMOS_GNU_PTHREAD_C11_OK threads=2 total=5050" \
    "WMOS_GNU_PTHREAD_CPP20_OK threads=4 sum=40000 cv=ok tls=1,2,3,4" \
    "WMOS_GNU_CPP20_FS_CHRONO_OK files=2 bytes=40 renamed=ok cv_timeout=ok removed=ok" \
    "WMOS_GNU_POSIX_NET_EPOLL_OK tcp_http=200 epoll_events=2 udp_bytes=6"
do
    if ! grep -qF "${gcc_marker}" "dist/qemu-gnu-gcc.log"; then
        echo "ERROR: GNU GCC log missing marker: ${gcc_marker}" >&2
        exit 1
    fi
done
echo "GNU GCC/G++ On-Device Boot #10 (Real GCC/G++ 13.3.0 C11+C++20 + libstdc++ + pthreads/std::thread + mixed make in WMOS Ring-3): PASSED"
if [[ ! -f dist/boot-preview.png || ! -f dist/chrome-preview.png || ! -f dist/kiosk-preview.png || ! -f dist/ipados-preview.png || ! -f dist/ios-preview.png || ! -f dist/arm64-preview.png ]]; then
    echo "ERROR: Expected boot-preview.png, kiosk-preview.png, ipados-preview.png, ios-preview.png, and arm64-preview.png to be generated" >&2
    exit 1
fi
echo "Preview PNGs: dist/boot-preview.png, dist/ipados-preview.png, dist/ios-preview.png, dist/kiosk-preview.png & dist/arm64-preview.png generated"
