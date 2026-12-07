#!/usr/bin/env python3
"""WMOS QQ LAN (UDP :19999) + WAN (TCP :19998) Relay Server & Interactive CLI Client.

Zero third-party dependencies (pure Python 3 standard library).

Examples:
  # 1. Start both LAN UDP :19999 discovery/peer + WAN TCP :19998 relay (deploy on PC or public VPS)
  python3 tools/wmos_chat_relay.py --server --tcp-host 0.0.0.0 --tcp-port 19998 --udp-port 19999

  # 2. Join from Linux/macOS/Windows terminal to chat live with WMOS QQ over LAN or Internet (WAN)
  python3 tools/wmos_chat_relay.py --client --host 127.0.0.1 --port 19998 --nick Alice
"""

import argparse
import socket
import sys
import threading
import time
from typing import Dict, Optional, Set, Tuple


class WanClient:
    def __init__(self, conn: socket.socket, addr: Tuple[str, int]) -> None:
        self.conn = conn
        self.addr = addr
        self.uin = f"900{addr[1] % 90000:05d}"
        self.nick = f"Guest_{addr[1] % 1000}"
        self.status = "online"
        self.rooms: Set[str] = {"#world"}
        self.send_lock = threading.Lock()

    def send_line(self, line: str) -> None:
        data = (line.rstrip("\r\n") + "\r\n").encode("utf-8", errors="replace")
        with self.send_lock:
            try:
                self.conn.sendall(data)
            except OSError:
                pass


class WmosChatRelay:
    def __init__(
        self,
        tcp_host: str,
        tcp_port: int,
        udp_host: str,
        udp_port: int,
        server_name: str = "WMOS-Cloud",
        enable_bot: bool = True,
    ) -> None:
        self.tcp_host = tcp_host
        self.tcp_port = tcp_port
        self.udp_host = udp_host
        self.udp_port = udp_port
        self.server_name = server_name
        self.enable_bot = enable_bot
        self.clients_lock = threading.Lock()
        self.clients: Dict[str, WanClient] = {}
        self.bot_uin = "10000001"
        self.bot_nick = "QQ_Helper"
        self.lan_uin = "10000002"
        self.lan_nick = "LAN_Host"

    def broadcast_wan(self, line: str, exclude_uin: Optional[str] = None) -> None:
        with self.clients_lock:
            targets = [c for u, c in self.clients.items() if u != exclude_uin]
        for c in targets:
            c.send_line(line)

    def send_roster_to(self, client: WanClient) -> None:
        if self.enable_bot:
            client.send_line(f"USER {self.bot_uin} {self.bot_nick} online wan")
        with self.clients_lock:
            peers = [c for c in self.clients.values() if c.uin != client.uin]
        for p in peers:
            client.send_line(f"USER {p.uin} {p.nick} {p.status} wan")

    def handle_wan_client(self, conn: socket.socket, addr: Tuple[str, int]) -> None:
        client = WanClient(conn, addr)
        buf = bytearray()
        registered = False
        try:
            conn.settimeout(120.0)
            while True:
                chunk = conn.recv(1024)
                if not chunk:
                    break
                buf.extend(chunk)
                while b"\n" in buf:
                    idx = buf.index(b"\n")
                    raw = bytes(buf[:idx])
                    del buf[: idx + 1]
                    line = raw.decode("utf-8", errors="replace").strip()
                    if not line:
                        continue
                    if line.startswith("HELLO "):
                        parts = line.split()
                        if len(parts) >= 3:
                            with self.clients_lock:
                                if registered and client.uin in self.clients:
                                    del self.clients[client.uin]
                                client.uin = parts[1][:20]
                                client.nick = parts[2][:20]
                                if len(parts) >= 4:
                                    client.status = parts[3][:12]
                                self.clients[client.uin] = client
                                registered = True
                                online_cnt = len(self.clients) + (1 if self.enable_bot else 0)
                            client.send_line(f"WELCOME {self.server_name} {online_cnt}")
                            self.send_roster_to(client)
                            self.broadcast_wan(
                                f"USER {client.uin} {client.nick} {client.status} wan",
                                exclude_uin=client.uin,
                            )
                            print(f"[WAN] + {client.nick} ({client.uin}) from {addr[0]}:{addr[1]}", flush=True)
                    elif line.startswith("JOIN "):
                        room = line.split(None, 1)[1].strip()
                        if room.startswith("#"):
                            client.rooms.add(room)
                            client.send_line(f"SYS Joined {room}")
                    elif line == "WHO":
                        self.send_roster_to(client)
                    elif line == "PING":
                        client.send_line("PONG")
                    elif line.startswith("STATUS "):
                        client.status = line.split(None, 1)[1].strip()[:12]
                        self.broadcast_wan(
                            f"USER {client.uin} {client.nick} {client.status} wan",
                            exclude_uin=client.uin,
                        )
                    elif line.startswith("MSG "):
                        parts = line.split(" ", 2)
                        if len(parts) == 3:
                            target, text = parts[1].strip(), parts[2].strip()
                            print(f"[WAN MSG] {client.nick} -> {target}: {text}", flush=True)
                            if target.startswith("#"):
                                self.broadcast_wan(
                                    f"MSG {client.uin} {client.nick} {target} {text}",
                                    exclude_uin=client.uin,
                                )
                                if self.enable_bot:
                                    if text.startswith("E2EE:"):
                                        client.send_line(
                                            f"MSG {self.bot_uin} {self.bot_nick} {target} {text}"
                                        )
                                    else:
                                        client.send_line(
                                            f"MSG {self.bot_uin} {self.bot_nick} {target} [Echo] {client.nick}: {text}"
                                        )
                            else:
                                with self.clients_lock:
                                    dst = self.clients.get(target)
                                if dst is not None:
                                    dst.send_line(f"MSG {client.uin} {client.nick} {target} {text}")
                                elif self.enable_bot and target == self.bot_uin:
                                    client.send_line(
                                        f"MSG {self.bot_uin} {self.bot_nick} {client.uin} Hi {client.nick}! Got: {text}"
                                    )
                                else:
                                    client.send_line(f"SYS User {target} is offline")
                    elif line.startswith("NUDGE "):
                        target = line.split(None, 1)[1].strip()
                        if target.startswith("#"):
                            self.broadcast_wan(
                                f"NUDGE {client.uin} {client.nick} {target}",
                                exclude_uin=client.uin,
                            )
                        else:
                            with self.clients_lock:
                                dst = self.clients.get(target)
                            if dst is not None:
                                dst.send_line(f"NUDGE {client.uin} {client.nick} {target}")
                    elif line == "QUIT":
                        break
        except OSError:
            pass
        finally:
            if registered:
                with self.clients_lock:
                    if self.clients.get(client.uin) is client:
                        del self.clients[client.uin]
                self.broadcast_wan(f"LEFT {client.uin}")
                print(f"[WAN] - {client.nick} ({client.uin}) disconnected", flush=True)
            try:
                conn.close()
            except OSError:
                pass

    def run_tcp_server(self) -> None:
        srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        srv.bind((self.tcp_host, self.tcp_port))
        srv.listen(32)
        print(f"[WMOS-QQ] WAN TCP Relay listening on {self.tcp_host}:{self.tcp_port}", flush=True)
        while True:
            conn, addr = srv.accept()
            t = threading.Thread(target=self.handle_wan_client, args=(conn, addr), daemon=True)
            t.start()

    def run_udp_lan_peer(self) -> None:
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_BROADCAST, 1)
        except OSError:
            pass
        sock.bind((self.udp_host, self.udp_port))
        print(f"[WMOS-QQ] LAN UDP Peer listening on {self.udp_host}:{self.udp_port}", flush=True)
        while True:
            data, addr = sock.recvfrom(2048)
            raw = data.decode("utf-8", errors="replace").strip()
            if not raw.startswith("WMOSQQ|1|"):
                continue
            parts = raw.split("|", 6)
            if len(parts) < 5:
                continue
            kind, uin, nick = parts[2], parts[3], parts[4]
            if uin == self.lan_uin:
                continue
            if kind == "BEACON":
                print(f"[LAN BEACON] {nick} ({uin}) @ {addr[0]}:{addr[1]}", flush=True)
                pong = f"WMOSQQ|1|PONG|{self.lan_uin}|{self.lan_nick}|online".encode("utf-8")
                sock.sendto(pong, addr)
            elif kind == "GRP" and len(parts) >= 7:
                room, text = parts[5], parts[6]
                print(f"[LAN GRP {room}] {nick}: {text}", flush=True)
                if self.enable_bot:
                    reply = f"WMOSQQ|1|GRP|{self.lan_uin}|{self.lan_nick}|{room}|[LAN OK] {nick}: {text}"
                    sock.sendto(reply.encode("utf-8"), addr)
            elif kind == "DM" and len(parts) >= 7:
                text = parts[6]
                print(f"[LAN DM] {nick} ({uin}): {text}", flush=True)
                if self.enable_bot:
                    reply = f"WMOSQQ|1|DM|{self.lan_uin}|{self.lan_nick}|{uin}|[LAN DM Reply] {text}"
                    sock.sendto(reply.encode("utf-8"), addr)
            elif kind == "NUDGE":
                print(f"[LAN NUDGE] {nick} ({uin}) nudged!", flush=True)

    def serve_forever(self) -> None:
        t_tcp = threading.Thread(target=self.run_tcp_server, daemon=True)
        t_udp = threading.Thread(target=self.run_udp_lan_peer, daemon=True)
        t_tcp.start()
        t_udp.start()
        try:
            while True:
                time.sleep(1.0)
        except KeyboardInterrupt:
            print("\n[WMOS-QQ] Shutting down relay.")


def run_cli_client(host: str, port: int, nick: str, uin: str) -> None:
    sock = socket.create_connection((host, port), timeout=10.0)
    sock.settimeout(None)
    sock.sendall(f"HELLO {uin} {nick} online\r\nJOIN #world\r\nWHO\r\n".encode("utf-8"))
    print(f"Connected to WMOS QQ WAN {host}:{port} as {nick} ({uin}). Type message or /quit.")

    def reader() -> None:
        buf = bytearray()
        try:
            while True:
                chunk = sock.recv(1024)
                if not chunk:
                    print("\n[Disconnected by server]")
                    break
                buf.extend(chunk)
                while b"\n" in buf:
                    idx = buf.index(b"\n")
                    line = bytes(buf[:idx]).decode("utf-8", errors="replace").strip()
                    del buf[: idx + 1]
                    if line:
                        print(f"\r<< {line}\n> ", end="", flush=True)
        except OSError:
            pass

    threading.Thread(target=reader, daemon=True).start()
    try:
        while True:
            text = input("> ").strip()
            if not text:
                continue
            if text in ("/quit", "/exit"):
                sock.sendall(b"QUIT\r\n")
                break
            if text.startswith("/dm "):
                parts = text.split(" ", 2)
                if len(parts) == 3:
                    sock.sendall(f"MSG {parts[1]} {parts[2]}\r\n".encode("utf-8"))
                continue
            sock.sendall(f"MSG #world {text}\r\n".encode("utf-8"))
    except (EOFError, KeyboardInterrupt):
        try:
            sock.sendall(b"QUIT\r\n")
        except OSError:
            pass
    finally:
        sock.close()


def main() -> int:
    parser = argparse.ArgumentParser(description="WMOS QQ LAN/WAN Chat Relay & CLI Client")
    parser.add_argument("--server", action="store_true", help="Run LAN UDP + WAN TCP relay server (default)")
    parser.add_argument("--client", action="store_true", help="Connect as interactive WAN CLI client")
    parser.add_argument("--tcp-host", default="0.0.0.0")
    parser.add_argument("--tcp-port", type=int, default=19998)
    parser.add_argument("--udp-host", default="0.0.0.0")
    parser.add_argument("--udp-port", type=int, default=19999)
    parser.add_argument("--host", default="127.0.0.1", help="WAN server host for --client mode")
    parser.add_argument("--port", type=int, default=19998, help="WAN server port for --client mode")
    parser.add_argument("--nick", default="Desktop_Peer")
    parser.add_argument("--uin", default="10088888")
    parser.add_argument("--no-bot", action="store_true", help="Disable auto-reply helper bot")
    args = parser.parse_args()

    if args.client:
        run_cli_client(args.host, args.port, args.nick, args.uin)
        return 0

    relay = WmosChatRelay(
        tcp_host=args.tcp_host,
        tcp_port=args.tcp_port,
        udp_host=args.udp_host,
        udp_port=args.udp_port,
        enable_bot=not args.no_bot,
    )
    relay.serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main())
