#!/usr/bin/env python3
"""
WMOS v31.0.0 Super Device & AirDrop Cross-Platform Companion (stdlib-only).

Connects Windows PCs, macOS Macs, Linux desktops, and Android phones (Termux)
directly to WMOS over LAN UDP :19996 + TCP :19997 for:
  - Automatic Super Device discovery (HELLO / HERE)
  - Real Cross-Device Universal Clipboard sync (CLIP)
  - Real Cross-Device Task Continuity Handoff (HANDOFF)
  - Real WMOS Drop / AirDrop binary file transfer (TCP :19997)

Usage:
  python3 tools/wmos_superdevice.py --name "My-Android" --form phone
  python3 tools/wmos_superdevice.py --name "Win11-PC" --form desktop --send 192.168.1.50 photo.jpg
  python3 tools/wmos_superdevice.py --ci-mock --udp-port 19996 --tcp-port 19997 --drop-dir dist/ci-drop
"""

import argparse
import os
import socket
import sys
import threading
import time

UDP_PORT = 19996
TCP_PORT = 19997


def send_drop_file(peer_ip: str, peer_port: int, sender_name: str, file_path: str) -> str:
    with open(file_path, "rb") as f:
        data = f.read()
    leaf = os.path.basename(file_path)
    hdr = f"WMOS-DROP1\nFROM:{sender_name}\nFILE:{leaf}\nSIZE:{len(data)}\n\n".encode("utf-8")
    with socket.create_connection((peer_ip, peer_port), timeout=10.0) as s:
        s.sendall(hdr)
        s.sendall(data)
        resp = s.recv(1024).decode("utf-8", errors="replace").strip()
    return resp


class SuperDeviceCompanion:
    def __init__(
        self,
        dev_id: str,
        name: str,
        form: str,
        udp_port: int,
        tcp_port: int,
        drop_dir: str,
        ci_mock: bool = False,
    ) -> None:
        self.dev_id = dev_id
        self.name = name
        self.form = form
        self.udp_port = udp_port
        self.tcp_port = tcp_port
        self.drop_dir = drop_dir
        self.ci_mock = ci_mock
        self.seq = 1
        self.peers: dict[str, tuple[str, str, str, int]] = {}
        self.stop_event = threading.Event()
        os.makedirs(self.drop_dir, exist_ok=True)

    def make_packet(self, kind: str, payload: str) -> bytes:
        seq = self.seq
        self.seq += 1
        return f"WMOS-SD1|{kind}|{self.dev_id}|{self.name}|{self.form}|{self.tcp_port}|{seq}|{payload}".encode("utf-8")

    def udp_loop(self) -> None:
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
        except OSError:
            pass
        sock.bind(("0.0.0.0", self.udp_port))
        sock.settimeout(0.5)
        self.udp_sock = sock
        print(f"[superdev] UDP :{self.udp_port} listening as {self.name} ({self.form})", flush=True)

        while not self.stop_event.is_set():
            try:
                raw, addr = sock.recvfrom(2048)
            except socket.timeout:
                continue
            except OSError:
                break
            text = raw.decode("utf-8", errors="replace")
            parts = text.split("|", 7)
            if len(parts) < 8 or parts[0] != "WMOS-SD1":
                continue
            _, kind, pid, pname, pform, ptcp_s, _pseq, body = parts
            if pid == self.dev_id:
                continue
            ptcp = int(ptcp_s) if ptcp_s.isdigit() else TCP_PORT
            self.peers[pid] = (pname, pform, addr[0], ptcp)
            print(f"[superdev] rx {kind} from {pname} ({addr[0]}:{addr[1]}): {body}", flush=True)

            if kind == "HELLO":
                sock.sendto(self.make_packet("HERE", "online"), addr)
                if self.ci_mock:
                    # Also proactively push a cross-device clipboard sync back to WMOS to prove bidirectional sync
                    time.sleep(0.15)
                    sock.sendto(self.make_packet("CLIP", "Hello from Companion SuperDevice!"), addr)
            elif kind == "CLIP":
                print(f"[superdev] CLIPBOARD_SYNC_OK from={pname} text={body}", flush=True)
            elif kind == "HANDOFF":
                print(f"[superdev] HANDOFF_RX_OK from={pname} target={body}", flush=True)
        sock.close()

    def tcp_loop(self) -> None:
        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind(("0.0.0.0", self.tcp_port))
        srv.listen(8)
        srv.settimeout(0.5)
        print(f"[superdev] TCP :{self.tcp_port} WMOS Drop receiver -> {self.drop_dir}", flush=True)

        while not self.stop_event.is_set():
            try:
                conn, addr = srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                conn.settimeout(5.0)
                buf = bytearray()
                hdr_end = -1
                expected_size = 0
                from_name = "WMOS"
                file_name = "drop.bin"
                while True:
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    buf.extend(chunk)
                    if hdr_end < 0:
                        idx = buf.find(b"\n\n")
                        if idx >= 0:
                            hdr_end = idx + 2
                            hdr_txt = buf[:idx].decode("utf-8", errors="replace")
                            for line in hdr_txt.splitlines():
                                if line.startswith("FROM:"):
                                    from_name = line[5:].strip()
                                elif line.startswith("FILE:"):
                                    file_name = os.path.basename(line[5:].strip()) or "drop.bin"
                                elif line.startswith("SIZE:"):
                                    expected_size = int(line[5:].strip())
                    if hdr_end >= 0 and len(buf) >= hdr_end + expected_size:
                        break
                if hdr_end >= 0 and len(buf) >= hdr_end + expected_size:
                    payload = bytes(buf[hdr_end : hdr_end + expected_size])
                    save_path = os.path.join(self.drop_dir, file_name)
                    with open(save_path, "wb") as out:
                        out.write(payload)
                    print(
                        f"[superdev] DROP_RX_OK from={from_name} ip={addr[0]} file={file_name} bytes={len(payload)}",
                        flush=True,
                    )
                    conn.sendall(f"WMOS-DROP1 OK {save_path}\n".encode("utf-8"))
                else:
                    conn.sendall(b"WMOS-DROP1 ERR incomplete\n")
        srv.close()

    def run_interactive(self) -> None:
        t_udp = threading.Thread(target=self.udp_loop, daemon=True)
        t_tcp = threading.Thread(target=self.tcp_loop, daemon=True)
        t_udp.start()
        t_tcp.start()
        time.sleep(0.2)

        if self.ci_mock:
            try:
                while not self.stop_event.is_set():
                    time.sleep(0.5)
            except KeyboardInterrupt:
                self.stop_event.set()
            return

        print("Commands: scan | peers | clip <ip> <text> | send <ip> <file> | handoff <ip> <url|app> <target> | quit")
        try:
            while True:
                line = input("superdev> ").strip()
                if not line:
                    continue
                if line in ("quit", "exit"):
                    break
                if line == "scan":
                    self.udp_sock.sendto(self.make_packet("HELLO", "discover"), ("255.255.255.255", self.udp_port))
                    print("Broadcast HELLO sent.")
                elif line == "peers":
                    for pid, (pname, pform, pip, ptcp) in self.peers.items():
                        print(f"  {pname} ({pform}) id={pid} {pip}:{ptcp}")
                elif line.startswith("clip "):
                    _, rest = line.split(" ", 1)
                    ip, text = rest.split(" ", 1)
                    self.udp_sock.sendto(self.make_packet("CLIP", text), (ip, self.udp_port))
                    print(f"Sent clipboard ({len(text)} B) to {ip}")
                elif line.startswith("send "):
                    _, rest = line.split(" ", 1)
                    ip, fpath = rest.split(" ", 1)
                    print(send_drop_file(ip, self.tcp_port, self.name, fpath))
                elif line.startswith("handoff "):
                    parts = line.split(" ", 3)
                    if len(parts) == 4:
                        self.udp_sock.sendto(
                            self.make_packet("HANDOFF", f"{parts[2]}:{parts[3]}"),
                            (parts[1], self.udp_port),
                        )
                        print(f"Sent handoff {parts[2]}:{parts[3]} -> {parts[1]}")
        except (KeyboardInterrupt, EOFError):
            pass
        finally:
            self.stop_event.set()


def main() -> int:
    parser = argparse.ArgumentParser(description="WMOS v31.0.0 Super Device & AirDrop LAN Companion")
    parser.add_argument("--id", default=f"PEER-{os.getpid() % 9999:04d}")
    parser.add_argument("--name", default="Companion-Phone")
    parser.add_argument("--form", choices=["phone", "tablet", "desktop"], default="phone")
    parser.add_argument("--udp-port", type=int, default=UDP_PORT)
    parser.add_argument("--tcp-port", type=int, default=TCP_PORT)
    parser.add_argument("--drop-dir", default="wmos_drops")
    parser.add_argument("--ci-mock", action="store_true")
    parser.add_argument("--send", nargs=2, metavar=("IP", "FILE"), help="One-shot Drop send to WMOS")
    args = parser.parse_args()

    if args.send:
        print(send_drop_file(args.send[0], args.tcp_port, args.name, args.send[1]))
        return 0

    comp = SuperDeviceCompanion(
        dev_id=args.id,
        name=args.name,
        form=args.form,
        udp_port=args.udp_port,
        tcp_port=args.tcp_port,
        drop_dir=args.drop_dir,
        ci_mock=args.ci_mock,
    )
    comp.run_interactive()
    return 0


if __name__ == "__main__":
    sys.exit(main())
