#!/usr/bin/env python3
"""
WMOS Virtual Hardware-in-the-Loop (HIL) DevKit Bench (`tools/wmos_devkit_sim.py`).

Pure Python 3 standard-library emulator for ESP32-S3 / RP2040 / STM32 DevKit nodes.
Implements the `WMOSDK1` (`WMDK`) binary wire framing, CRC-16/CCITT-FALSE (`0x1021`,
init `0xFFFF`), and Q8 integer PID thermal/PWM control loop byte-for-byte compatible
with `kernel/src/iot/devkit.rs`.

Usage:
    python3 tools/wmos_devkit_sim.py --self-test
    python3 tools/wmos_devkit_sim.py --dump-vectors
    python3 tools/wmos_devkit_sim.py --udp-port 18890 --bind 127.0.0.1
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field
import socket
import struct
import sys
import threading
from typing import Dict, List, Optional, Tuple, Union


DEVKIT_MAGIC = b"WMDK"
DEVKIT_VERSION = 1

FRAME_TELEMETRY = 0x01
FRAME_ACTUATOR_CMD = 0x02

ACT_SET_GPIO = 0x01
ACT_SET_PWM = 0x02
ACT_SET_RELAY = 0x03
ACT_OLED_TEXT = 0x04
ACT_PING = 0x05

DEVKIT_HEADER_LEN = 8
DEVKIT_CRC_LEN = 2
TELEMETRY_PAYLOAD_LEN = 17
MAX_OLED_TEXT_LEN = 64
DEVKIT_DEFAULT_UDP_PORT = 18890

_HEADER_FMT = "<4sBBH"
_TELEMETRY_FMT = "<HhHHHHBI"


def crc16_ccitt(data: bytes) -> int:
    """Computes CRC-16/CCITT-FALSE (poly 0x1021, init 0xFFFF, xorout 0x0000, MSB-first)."""
    crc = 0xFFFF
    for byte in data:
        crc ^= byte << 8
        for _ in range(8):
            if crc & 0x8000:
                crc = ((crc << 1) ^ 0x1021) & 0xFFFF
            else:
                crc = (crc << 1) & 0xFFFF
    return crc


def _trunc_div_256(value: int) -> int:
    """Signed integer division by 256 truncating toward zero (matches Rust `i64 / 256`)."""
    if value >= 0:
        return value // 256
    return -((-value) // 256)


def _clamp_i32(value: int) -> int:
    if value < -2147483648:
        return -2147483648
    if value > 2147483647:
        return 2147483647
    return value


def _truncate_utf8(text: str, max_bytes: int) -> bytes:
    raw = text.encode("utf-8")
    if len(raw) <= max_bytes:
        return raw
    end = max_bytes
    while end > 0 and (raw[end] & 0xC0) == 0x80:
        end -= 1
    return raw[:end]


@dataclass(frozen=True)
class SensorTelemetry:
    node_id: int
    temp_c_x10: int
    humidity_pct_x10: int
    voltage_mv: int
    current_ma: int
    gpio_mask: int
    pwm_duty_pct: int
    seq: int


@dataclass(frozen=True)
class SetGpioCmd:
    pin: int
    high: bool


@dataclass(frozen=True)
class SetPwmCmd:
    channel: int
    duty_pct: int


@dataclass(frozen=True)
class SetRelayCmd:
    index: int
    closed: bool


@dataclass(frozen=True)
class OledTextCmd:
    line: int
    text: str


@dataclass(frozen=True)
class PingCmd:
    pass


ActuatorCmd = Union[SetGpioCmd, SetPwmCmd, SetRelayCmd, OledTextCmd, PingCmd]


def _finish_frame(frame_type: int, payload: bytes) -> bytes:
    header = struct.pack(_HEADER_FMT, DEVKIT_MAGIC, DEVKIT_VERSION, frame_type, len(payload))
    body = header + payload
    crc = crc16_ccitt(body)
    return body + struct.pack("<H", crc)


def _unwrap_and_verify_frame(frame: bytes, expected_type: int) -> Optional[bytes]:
    if len(frame) < DEVKIT_HEADER_LEN + DEVKIT_CRC_LEN:
        return None
    magic, version, frame_type, payload_len = struct.unpack_from(_HEADER_FMT, frame, 0)
    if magic != DEVKIT_MAGIC or version != DEVKIT_VERSION or frame_type != expected_type:
        return None
    body_end = DEVKIT_HEADER_LEN + payload_len
    if len(frame) != body_end + DEVKIT_CRC_LEN:
        return None
    expected_crc = struct.unpack_from("<H", frame, body_end)[0]
    if crc16_ccitt(frame[:body_end]) != expected_crc:
        return None
    return frame[DEVKIT_HEADER_LEN:body_end]


def encode_telemetry(t: SensorTelemetry) -> bytes:
    payload = struct.pack(
        _TELEMETRY_FMT,
        t.node_id & 0xFFFF,
        t.temp_c_x10,
        t.humidity_pct_x10 & 0xFFFF,
        t.voltage_mv & 0xFFFF,
        t.current_ma & 0xFFFF,
        t.gpio_mask & 0xFFFF,
        t.pwm_duty_pct & 0xFF,
        t.seq & 0xFFFFFFFF,
    )
    return _finish_frame(FRAME_TELEMETRY, payload)


def decode_telemetry(frame: bytes) -> Optional[SensorTelemetry]:
    payload = _unwrap_and_verify_frame(frame, FRAME_TELEMETRY)
    if payload is None or len(payload) != TELEMETRY_PAYLOAD_LEN:
        return None
    fields = struct.unpack(_TELEMETRY_FMT, payload)
    return SensorTelemetry(*fields)


def encode_actuator_cmd(node_id: int, cmd: ActuatorCmd) -> bytes:
    prefix = struct.pack("<H", node_id & 0xFFFF)
    if isinstance(cmd, SetGpioCmd):
        payload = prefix + struct.pack("<BBB", ACT_SET_GPIO, cmd.pin & 0xFF, 1 if cmd.high else 0)
    elif isinstance(cmd, SetPwmCmd):
        payload = prefix + struct.pack("<BBB", ACT_SET_PWM, cmd.channel & 0xFF, cmd.duty_pct & 0xFF)
    elif isinstance(cmd, SetRelayCmd):
        payload = prefix + struct.pack(
            "<BBB", ACT_SET_RELAY, cmd.index & 0xFF, 1 if cmd.closed else 0
        )
    elif isinstance(cmd, OledTextCmd):
        raw_text = _truncate_utf8(cmd.text, MAX_OLED_TEXT_LEN)
        payload = (
            prefix
            + struct.pack("<BBB", ACT_OLED_TEXT, cmd.line & 0xFF, len(raw_text))
            + raw_text
        )
    elif isinstance(cmd, PingCmd):
        payload = prefix + struct.pack("<B", ACT_PING)
    else:
        raise TypeError(f"Unsupported actuator command: {cmd!r}")
    return _finish_frame(FRAME_ACTUATOR_CMD, payload)


def decode_actuator_cmd(frame: bytes) -> Optional[Tuple[int, ActuatorCmd]]:
    payload = _unwrap_and_verify_frame(frame, FRAME_ACTUATOR_CMD)
    if payload is None or len(payload) < 3:
        return None
    node_id = struct.unpack_from("<H", payload, 0)[0]
    opcode = payload[2]
    if opcode == ACT_SET_GPIO:
        if len(payload) != 5 or payload[4] > 1:
            return None
        return node_id, SetGpioCmd(pin=payload[3], high=(payload[4] == 1))
    if opcode == ACT_SET_PWM:
        if len(payload) != 5:
            return None
        return node_id, SetPwmCmd(channel=payload[3], duty_pct=payload[4])
    if opcode == ACT_SET_RELAY:
        if len(payload) != 5 or payload[4] > 1:
            return None
        return node_id, SetRelayCmd(index=payload[3], closed=(payload[4] == 1))
    if opcode == ACT_OLED_TEXT:
        if len(payload) < 5:
            return None
        line = payload[3]
        text_len = payload[4]
        if text_len > MAX_OLED_TEXT_LEN or len(payload) != 5 + text_len:
            return None
        try:
            text = payload[5 : 5 + text_len].decode("utf-8")
        except UnicodeDecodeError:
            return None
        return node_id, OledTextCmd(line=line, text=text)
    if opcode == ACT_PING:
        if len(payload) != 3:
            return None
        return node_id, PingCmd()
    return None


@dataclass
class IntegerPidController:
    """Pure-integer Q8 PID controller matching `kernel/src/iot/devkit.rs::IntegerPidController`."""

    kp_q8: int
    ki_q8: int
    kd_q8: int
    setpoint: int
    out_min: int
    out_max: int
    integral: int = 0
    prev_error: int = 0

    def reset(self) -> None:
        self.integral = 0
        self.prev_error = 0

    def step(self, measured: int) -> int:
        lo = min(self.out_min, self.out_max)
        hi = max(self.out_min, self.out_max)

        err = self.setpoint - measured
        deriv = err - self.prev_error

        p_term = self.kp_q8 * err
        d_term = self.kd_q8 * deriv

        if self.ki_q8 != 0:
            max_abs_out = max(abs(lo), abs(hi), 1)
            ki_abs = abs(self.ki_q8)
            max_i = max(1, min((max_abs_out * 256) // ki_abs, 2147483647))
            next_i = max(-max_i, min(self.integral + err, max_i))
        else:
            next_i = 0

        raw_candidate = _trunc_div_256(p_term + self.ki_q8 * next_i + d_term)
        i_push = self.ki_q8 * err
        saturated_windup = (raw_candidate > hi and i_push > 0) or (
            raw_candidate < lo and i_push < 0
        )

        if saturated_windup:
            raw_out = _trunc_div_256(p_term + self.ki_q8 * self.integral + d_term)
        else:
            self.integral = _clamp_i32(next_i)
            raw_out = raw_candidate

        self.prev_error = _clamp_i32(err)
        return max(lo, min(raw_out, hi))


@dataclass
class VirtualDevKitNode:
    """Simulated ESP32-S3 / RP2040 / STM32 board with GPIO, PWM, relays, OLED, and thermal plant."""

    node_id: int
    mcu: str
    temp_c_x10: int = 650
    humidity_pct_x10: int = 480
    voltage_mv: int = 3305
    current_ma: int = 350
    gpio_mask: int = 0
    pwm_channels: Dict[int, int] = field(default_factory=lambda: {0: 0})
    relays: Dict[int, bool] = field(default_factory=lambda: {0: False, 1: False})
    oled_lines: List[str] = field(default_factory=lambda: ["", "", "", ""])
    seq: int = 0
    heat_load_x10: int = 10
    max_cooling_x10: int = 40

    def sample_telemetry(self) -> SensorTelemetry:
        self.seq += 1
        duty = self.pwm_channels.get(0, 0)
        return SensorTelemetry(
            node_id=self.node_id,
            temp_c_x10=self.temp_c_x10,
            humidity_pct_x10=self.humidity_pct_x10,
            voltage_mv=self.voltage_mv,
            current_ma=self.current_ma + duty * 2,
            gpio_mask=self.gpio_mask,
            pwm_duty_pct=duty,
            seq=self.seq,
        )

    def apply_actuator(self, cmd: ActuatorCmd) -> None:
        if isinstance(cmd, SetGpioCmd):
            if cmd.pin < 16:
                if cmd.high:
                    self.gpio_mask |= 1 << cmd.pin
                else:
                    self.gpio_mask &= ~(1 << cmd.pin)
        elif isinstance(cmd, SetPwmCmd):
            self.pwm_channels[cmd.channel] = max(0, min(100, cmd.duty_pct))
        elif isinstance(cmd, SetRelayCmd):
            self.relays[cmd.index] = cmd.closed
        elif isinstance(cmd, OledTextCmd):
            if 0 <= cmd.line < len(self.oled_lines):
                self.oled_lines[cmd.line] = cmd.text
        elif isinstance(cmd, PingCmd):
            pass

    def step_thermal_plant(self) -> None:
        duty = self.pwm_channels.get(0, 0)
        cooling = (duty * self.max_cooling_x10) // 100
        self.temp_c_x10 = self.temp_c_x10 + self.heat_load_x10 - cooling


class DevKitBench:
    """Multi-node virtual DevKit bench serving `WMDK` actuator/telemetry exchanges over UDP."""

    def __init__(self) -> None:
        self.nodes: Dict[int, VirtualDevKitNode] = {
            1: VirtualDevKitNode(node_id=1, mcu="ESP32-S3", temp_c_x10=650),
            2: VirtualDevKitNode(node_id=2, mcu="RP2040", temp_c_x10=320),
        }

    def handle_frame(self, raw: bytes) -> Optional[bytes]:
        decoded = decode_actuator_cmd(raw)
        if decoded is None:
            return None
        node_id, cmd = decoded
        node = self.nodes.get(node_id)
        if node is None:
            return None
        node.apply_actuator(cmd)
        if isinstance(cmd, SetPwmCmd):
            node.step_thermal_plant()
        return encode_telemetry(node.sample_telemetry())

    def serve_udp(self, host: str, port: int) -> None:
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        sock.bind((host, port))
        print(f"[wmos-devkit-sim] listening UDP {host}:{port} nodes={len(self.nodes)}", flush=True)
        try:
            while True:
                data, addr = sock.recvfrom(512)
                reply = self.handle_frame(data)
                if reply is not None:
                    sock.sendto(reply, addr)
        except KeyboardInterrupt:
            pass
        finally:
            sock.close()


def dump_canonical_vectors() -> None:
    """Prints hex frames used to cross-check byte-for-byte parity with Rust `devkit.rs`."""
    t = SensorTelemetry(
        node_id=1,
        temp_c_x10=650,
        humidity_pct_x10=485,
        voltage_mv=3305,
        current_ma=410,
        gpio_mask=0x00A5,
        pwm_duty_pct=60,
        seq=42,
    )
    a_pwm = encode_actuator_cmd(1, SetPwmCmd(channel=0, duty_pct=75))
    a_oled = encode_actuator_cmd(1, OledTextCmd(line=0, text="WMOS PID 35.0C"))
    print(f"CRC16_123456789={crc16_ccitt(b'123456789'):04x}")
    print(f"TELEMETRY_HEX={encode_telemetry(t).hex()}")
    print(f"ACT_PWM_HEX={a_pwm.hex()}")
    print(f"ACT_OLED_HEX={a_oled.hex()}")


def run_self_test() -> int:
    # 1. CRC-16/CCITT-FALSE standard test vector.
    assert crc16_ccitt(b"123456789") == 0x29B1, "CRC-16/CCITT-FALSE mismatch"

    # 2. Telemetry encode/decode exact round-trip + negative temperature check.
    sample = SensorTelemetry(
        node_id=1,
        temp_c_x10=650,
        humidity_pct_x10=485,
        voltage_mv=3305,
        current_ma=410,
        gpio_mask=0x00A5,
        pwm_duty_pct=60,
        seq=42,
    )
    wire = encode_telemetry(sample)
    assert len(wire) == DEVKIT_HEADER_LEN + TELEMETRY_PAYLOAD_LEN + DEVKIT_CRC_LEN
    assert decode_telemetry(wire) == sample

    cold = SensorTelemetry(2, -55, 812, 3290, 195, 0x0003, 0, 7)
    assert decode_telemetry(encode_telemetry(cold)) == cold

    # 3. 1-bit CRC-16 tamper rejection across every byte + truncated frame rejection.
    for idx in range(len(wire)):
        tampered = bytearray(wire)
        tampered[idx] ^= 0x01
        assert decode_telemetry(bytes(tampered)) is None, f"Tamper at byte {idx} not rejected"
    assert decode_telemetry(wire[:-1]) is None

    # 4. Actuator command round-trip across all 5 variants + tamper rejection.
    cmds: List[ActuatorCmd] = [
        SetGpioCmd(pin=2, high=True),
        SetPwmCmd(channel=0, duty_pct=75),
        SetRelayCmd(index=1, closed=True),
        OledTextCmd(line=0, text="WMOS PID 35.0C"),
        PingCmd(),
    ]
    for idx, cmd in enumerate(cmds, start=1):
        frame = encode_actuator_cmd(idx, cmd)
        decoded = decode_actuator_cmd(frame)
        assert decoded == (idx, cmd), f"Actuator round-trip failed for {cmd!r}"
        tampered = bytearray(frame)
        tampered[len(tampered) // 2] ^= 0x80
        assert decode_actuator_cmd(bytes(tampered)) is None

    # 5. Closed-loop WMDK HIL thermal convergence using IntegerPidController (650 -> 350 in <= 25 steps).
    bench = DevKitBench()
    pid = IntegerPidController(kp_q8=-160, ki_q8=-8, kd_q8=-128, setpoint=350, out_min=0, out_max=100)
    tele_frame = encode_telemetry(bench.nodes[1].sample_telemetry())
    tele = decode_telemetry(tele_frame)
    assert tele is not None and tele.temp_c_x10 == 650

    for _step in range(25):
        duty = pid.step(tele.temp_c_x10)
        assert 0 <= duty <= 100
        cmd_frame = encode_actuator_cmd(1, SetPwmCmd(channel=0, duty_pct=duty))
        reply_frame = bench.handle_frame(cmd_frame)
        assert reply_frame is not None
        tele = decode_telemetry(reply_frame)
        assert tele is not None

    assert abs(tele.temp_c_x10 - 350) <= 5, f"PID did not converge: final temp_c_x10={tele.temp_c_x10}"

    # 6. Ephemeral local UDP socket HIL round-trip verification.
    srv = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    srv.bind(("127.0.0.1", 0))
    srv.settimeout(2.0)
    _, ephem_port = srv.getsockname()

    def _serve_once() -> None:
        try:
            data, peer = srv.recvfrom(512)
            resp = bench.handle_frame(data)
            if resp is not None:
                srv.sendto(resp, peer)
        finally:
            srv.close()

    t_srv = threading.Thread(target=_serve_once, daemon=True)
    t_srv.start()

    cli = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    cli.settimeout(2.0)
    try:
        oled_frame = encode_actuator_cmd(1, OledTextCmd(line=1, text="HIL UDP OK"))
        cli.sendto(oled_frame, ("127.0.0.1", ephem_port))
        resp_raw, _ = cli.recvfrom(512)
        resp_tele = decode_telemetry(resp_raw)
        assert resp_tele is not None and resp_tele.node_id == 1
        assert bench.nodes[1].oled_lines[1] == "HIL UDP OK"
    finally:
        cli.close()
        t_srv.join(timeout=2.0)

    print(
        f"WMOS_DEVKIT_SIM_SELFTEST_PASS crc16=0x29b1 final_temp_c_x10={tele.temp_c_x10} nodes={len(bench.nodes)}"
    )
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="WMOS Virtual Hardware-in-the-Loop DevKit Bench")
    parser.add_argument("--self-test", action="store_true", help="Run protocol, CRC-16, and PID self-tests")
    parser.add_argument("--dump-vectors", action="store_true", help="Print canonical WMDK wire hex vectors")
    parser.add_argument("--bind", default="127.0.0.1", help="UDP listen address (default: 127.0.0.1)")
    parser.add_argument(
        "--udp-port",
        type=int,
        default=DEVKIT_DEFAULT_UDP_PORT,
        help=f"UDP listen port (default: {DEVKIT_DEFAULT_UDP_PORT})",
    )
    args = parser.parse_args()

    if args.self_test:
        return run_self_test()
    if args.dump_vectors:
        dump_canonical_vectors()
        return 0

    DevKitBench().serve_udp(args.bind, args.udp_port)
    return 0


if __name__ == "__main__":
    sys.exit(main())
