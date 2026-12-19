//! Commercial Hardware-Software Integrated DevKit Protocol (`WMOSDK1`),
//! Pure-Integer Q8 Closed-Loop PID Controller, and Multi-Node DevKit Registry (`iot/devkit.rs`).
//!
//! 100% Rust Stable `#![no_std]` (`core` + `alloc` only), zero floating-point arithmetic,
//! zero `unsafe` blocks. Byte-for-byte wire compatible with `tools/wmos_devkit_sim.py`.
//!
//! ## `WMOSDK1` Binary Wire Format (Little-Endian)
//! ```text
//! Offset  Size  Field
//! ------  ----  -----------------------------------------------------
//! 0       4     magic        = b"WMDK" (`DEVKIT_MAGIC`)
//! 4       1     version      = 1       (`DEVKIT_VERSION`)
//! 5       1     frame_type   = 0x01 (Telemetry) | 0x02 (ActuatorCmd)
//! 6       2     payload_len  = u16 LE
//! 8       N     payload      = N bytes (format depends on frame_type)
//! 8+N     2     crc16        = u16 LE CRC-16/CCITT-FALSE over [0..8+N]
//! ```

use alloc::string::String;
use alloc::vec::Vec;

/// 4-byte framing magic for `WMOSDK1` hardware bus frames (COM2 UART & LAN UDP).
#[allow(dead_code)]
pub const DEVKIT_MAGIC: [u8; 4] = *b"WMDK";

/// `WMOSDK1` protocol version byte.
#[allow(dead_code)]
pub const DEVKIT_VERSION: u8 = 1;

/// Frame type tag for [`SensorTelemetry`] frames.
#[allow(dead_code)]
pub const FRAME_TELEMETRY: u8 = 0x01;

/// Frame type tag for [`ActuatorCmd`] frames.
#[allow(dead_code)]
pub const FRAME_ACTUATOR_CMD: u8 = 0x02;

/// Actuator command opcode: set digital GPIO pin level.
#[allow(dead_code)]
pub const ACT_SET_GPIO: u8 = 0x01;
/// Actuator command opcode: set hardware PWM channel duty cycle (`0..=100`).
#[allow(dead_code)]
pub const ACT_SET_PWM: u8 = 0x02;
/// Actuator command opcode: energize or release relay contact.
#[allow(dead_code)]
pub const ACT_SET_RELAY: u8 = 0x03;
/// Actuator command opcode: write UTF-8 status line to SSD1306 OLED display.
#[allow(dead_code)]
pub const ACT_OLED_TEXT: u8 = 0x04;
/// Actuator command opcode: liveness ping.
#[allow(dead_code)]
pub const ACT_PING: u8 = 0x05;

/// Wire header size in bytes: `magic(4) + version(1) + frame_type(1) + payload_len(2)`.
#[allow(dead_code)]
pub const DEVKIT_HEADER_LEN: usize = 8;

/// Wire trailer size in bytes: `crc16(2)`.
#[allow(dead_code)]
pub const DEVKIT_CRC_LEN: usize = 2;

/// Fixed payload size in bytes for [`SensorTelemetry`].
#[allow(dead_code)]
pub const TELEMETRY_PAYLOAD_LEN: usize = 17;

/// Maximum UTF-8 byte length permitted for [`ActuatorCmd::OledText`].
#[allow(dead_code)]
pub const MAX_OLED_TEXT_LEN: usize = 64;

/// Default LAN UDP port used by `tools/wmos_devkit_sim.py` and networked DevKit nodes.
#[allow(dead_code)]
pub const DEVKIT_DEFAULT_UDP_PORT: u16 = 18890;

/// COM2 I/O port base address for UART-attached DevKit boards (`115200 8N1`).
#[allow(dead_code)]
pub const DEVKIT_COM2_PORT: u16 = 0x2F8;

/// Fault bitmask: healthy node with zero active faults.
#[allow(dead_code)]
pub const FAULT_NONE: u16 = 0;
/// Fault bitmask: one or more CRC-16 frame verification failures detected.
#[allow(dead_code)]
pub const FAULT_CRC_ERR: u16 = 1 << 0;
/// Fault bitmask: node missed its heartbeat window.
#[allow(dead_code)]
pub const FAULT_HEARTBEAT_TIMEOUT: u16 = 1 << 1;
/// Fault bitmask: node temperature exceeded safe threshold (`> 85.0 C` / `850`).
#[allow(dead_code)]
pub const FAULT_OVER_TEMP: u16 = 1 << 2;
/// Fault bitmask: node rail voltage dropped below `3000 mV`.
#[allow(dead_code)]
pub const FAULT_UNDER_VOLTAGE: u16 = 1 << 3;
/// Fault bitmask: node load current exceeded `2000 mA`.
#[allow(dead_code)]
pub const FAULT_OVER_CURRENT: u16 = 1 << 4;

/// Lab checkpoint bit 0: COM2 UART or LAN UDP handshake verified.
#[allow(dead_code)]
pub const LAB_CP_UART_HANDSHAKE: u32 = 1 << 0;
/// Lab checkpoint bit 1: CRC-16 verified `SensorTelemetry` frame received.
#[allow(dead_code)]
pub const LAB_CP_TELEMETRY_CRC: u32 = 1 << 1;
/// Lab checkpoint bit 2: GPIO and relay actuator commands verified.
#[allow(dead_code)]
pub const LAB_CP_GPIO_RELAY: u32 = 1 << 2;
/// Lab checkpoint bit 3: closed-loop Q8 PID thermal/PWM control verified.
#[allow(dead_code)]
pub const LAB_CP_PWM_PID: u32 = 1 << 3;
/// Lab checkpoint bit 4: SSD1306 OLED status text command verified.
#[allow(dead_code)]
pub const LAB_CP_OLED_UI: u32 = 1 << 4;
/// Bitmask of all 5 DevKit course lab checkpoints.
#[allow(dead_code)]
pub const LAB_CP_ALL: u32 =
    LAB_CP_UART_HANDSHAKE | LAB_CP_TELEMETRY_CRC | LAB_CP_GPIO_RELAY | LAB_CP_PWM_PID | LAB_CP_OLED_UI;

/// Thermal safety threshold in tenths of a degree Celsius (`85.0 C`).
const OVER_TEMP_THRESHOLD_C_X10: i16 = 850;
/// Under-voltage safety threshold in millivolts (`3.00 V`).
const UNDER_VOLTAGE_THRESHOLD_MV: u16 = 3000;
/// Over-current safety threshold in milliamps (`2.00 A`).
const OVER_CURRENT_THRESHOLD_MA: u16 = 2000;

#[cfg(target_os = "none")]
macro_rules! devkit_serial_log {
    ($($arg:tt)*) => {
        crate::serial_println!($($arg)*);
    };
}

#[cfg(not(target_os = "none"))]
macro_rules! devkit_serial_log {
    ($($arg:tt)*) => {
        let _ = core::format_args!($($arg)*);
    };
}

/// Computes CRC-16/CCITT-FALSE (`poly = 0x1021`, `init = 0xFFFF`, `xorout = 0x0000`, MSB-first).
///
/// Standard check vector: `crc16_ccitt(b"123456789") == 0x29B1`.
#[allow(dead_code)]
pub fn crc16_ccitt(data: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &byte in data {
        crc ^= (byte as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x1021;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
    }
    crc
}

/// Periodic hardware sensor telemetry emitted by a DevKit MCU node.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SensorTelemetry {
    pub node_id: u16,
    pub temp_c_x10: i16,
    pub humidity_pct_x10: u16,
    pub voltage_mv: u16,
    pub current_ma: u16,
    pub gpio_mask: u16,
    pub pwm_duty_pct: u8,
    pub seq: u32,
}

/// Actuator command sent from WMOS to a DevKit MCU node over COM2 UART or LAN UDP.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActuatorCmd {
    SetGpio { pin: u8, high: bool },
    SetPwm { channel: u8, duty_pct: u8 },
    SetRelay { index: u8, closed: bool },
    OledText { line: u8, text: String },
    Ping,
}

fn finish_frame(frame_type: u8, payload: &[u8]) -> Vec<u8> {
    let payload_len = payload.len().min(u16::MAX as usize);
    let mut out = Vec::with_capacity(DEVKIT_HEADER_LEN + payload_len + DEVKIT_CRC_LEN);
    out.extend_from_slice(&DEVKIT_MAGIC);
    out.push(DEVKIT_VERSION);
    out.push(frame_type);
    out.extend_from_slice(&(payload_len as u16).to_le_bytes());
    out.extend_from_slice(&payload[..payload_len]);
    let crc = crc16_ccitt(&out);
    out.extend_from_slice(&crc.to_le_bytes());
    out
}

fn unwrap_and_verify_frame(frame: &[u8], expected_type: u8) -> Option<&[u8]> {
    if frame.len() < DEVKIT_HEADER_LEN + DEVKIT_CRC_LEN {
        return None;
    }
    if frame[0..4] != DEVKIT_MAGIC {
        return None;
    }
    if frame[4] != DEVKIT_VERSION || frame[5] != expected_type {
        return None;
    }
    let payload_len = u16::from_le_bytes([frame[6], frame[7]]) as usize;
    let body_end = DEVKIT_HEADER_LEN.checked_add(payload_len)?;
    let expected_total = body_end.checked_add(DEVKIT_CRC_LEN)?;
    if frame.len() != expected_total {
        return None;
    }
    let expected_crc = u16::from_le_bytes([frame[body_end], frame[body_end + 1]]);
    if crc16_ccitt(&frame[..body_end]) != expected_crc {
        return None;
    }
    Some(&frame[DEVKIT_HEADER_LEN..body_end])
}

/// Encodes a [`SensorTelemetry`] sample into a CRC-16 protected `WMOSDK1` binary frame (27 bytes).
#[allow(dead_code)]
pub fn encode_telemetry(t: &SensorTelemetry) -> Vec<u8> {
    let mut payload = [0u8; TELEMETRY_PAYLOAD_LEN];
    payload[0..2].copy_from_slice(&t.node_id.to_le_bytes());
    payload[2..4].copy_from_slice(&t.temp_c_x10.to_le_bytes());
    payload[4..6].copy_from_slice(&t.humidity_pct_x10.to_le_bytes());
    payload[6..8].copy_from_slice(&t.voltage_mv.to_le_bytes());
    payload[8..10].copy_from_slice(&t.current_ma.to_le_bytes());
    payload[10..12].copy_from_slice(&t.gpio_mask.to_le_bytes());
    payload[12] = t.pwm_duty_pct;
    payload[13..17].copy_from_slice(&t.seq.to_le_bytes());
    finish_frame(FRAME_TELEMETRY, &payload)
}

/// Decodes and validates a `WMOSDK1` telemetry frame, checking magic, version, length, and CRC-16.
#[allow(dead_code)]
pub fn decode_telemetry(frame: &[u8]) -> Option<SensorTelemetry> {
    let payload = unwrap_and_verify_frame(frame, FRAME_TELEMETRY)?;
    if payload.len() != TELEMETRY_PAYLOAD_LEN {
        return None;
    }
    Some(SensorTelemetry {
        node_id: u16::from_le_bytes([payload[0], payload[1]]),
        temp_c_x10: i16::from_le_bytes([payload[2], payload[3]]),
        humidity_pct_x10: u16::from_le_bytes([payload[4], payload[5]]),
        voltage_mv: u16::from_le_bytes([payload[6], payload[7]]),
        current_ma: u16::from_le_bytes([payload[8], payload[9]]),
        gpio_mask: u16::from_le_bytes([payload[10], payload[11]]),
        pwm_duty_pct: payload[12],
        seq: u32::from_le_bytes([payload[13], payload[14], payload[15], payload[16]]),
    })
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Encodes a target `node_id` and [`ActuatorCmd`] into a CRC-16 protected `WMOSDK1` binary frame.
#[allow(dead_code)]
pub fn encode_actuator_cmd(node_id: u16, cmd: &ActuatorCmd) -> Vec<u8> {
    let mut payload = Vec::with_capacity(8);
    payload.extend_from_slice(&node_id.to_le_bytes());
    match cmd {
        ActuatorCmd::SetGpio { pin, high } => {
            payload.push(ACT_SET_GPIO);
            payload.push(*pin);
            payload.push(u8::from(*high));
        }
        ActuatorCmd::SetPwm { channel, duty_pct } => {
            payload.push(ACT_SET_PWM);
            payload.push(*channel);
            payload.push(*duty_pct);
        }
        ActuatorCmd::SetRelay { index, closed } => {
            payload.push(ACT_SET_RELAY);
            payload.push(*index);
            payload.push(u8::from(*closed));
        }
        ActuatorCmd::OledText { line, text } => {
            let clipped = truncate_utf8(text, MAX_OLED_TEXT_LEN);
            let bytes = clipped.as_bytes();
            payload.push(ACT_OLED_TEXT);
            payload.push(*line);
            payload.push(bytes.len() as u8);
            payload.extend_from_slice(bytes);
        }
        ActuatorCmd::Ping => {
            payload.push(ACT_PING);
        }
    }
    finish_frame(FRAME_ACTUATOR_CMD, &payload)
}

/// Decodes and validates a `WMOSDK1` actuator frame, returning `(node_id, ActuatorCmd)`.
#[allow(dead_code)]
pub fn decode_actuator_cmd(frame: &[u8]) -> Option<(u16, ActuatorCmd)> {
    let payload = unwrap_and_verify_frame(frame, FRAME_ACTUATOR_CMD)?;
    if payload.len() < 3 {
        return None;
    }
    let node_id = u16::from_le_bytes([payload[0], payload[1]]);
    let opcode = payload[2];
    let cmd = match opcode {
        ACT_SET_GPIO => {
            if payload.len() != 5 || payload[4] > 1 {
                return None;
            }
            ActuatorCmd::SetGpio {
                pin: payload[3],
                high: payload[4] == 1,
            }
        }
        ACT_SET_PWM => {
            if payload.len() != 5 {
                return None;
            }
            ActuatorCmd::SetPwm {
                channel: payload[3],
                duty_pct: payload[4],
            }
        }
        ACT_SET_RELAY => {
            if payload.len() != 5 || payload[4] > 1 {
                return None;
            }
            ActuatorCmd::SetRelay {
                index: payload[3],
                closed: payload[4] == 1,
            }
        }
        ACT_OLED_TEXT => {
            if payload.len() < 5 {
                return None;
            }
            let line = payload[3];
            let text_len = payload[4] as usize;
            if text_len > MAX_OLED_TEXT_LEN || payload.len() != 5 + text_len {
                return None;
            }
            let text_str = core::str::from_utf8(&payload[5..5 + text_len]).ok()?;
            ActuatorCmd::OledText {
                line,
                text: String::from(text_str),
            }
        }
        ACT_PING => {
            if payload.len() != 3 {
                return None;
            }
            ActuatorCmd::Ping
        }
        _ => return None,
    };
    Some((node_id, cmd))
}

/// Pure-integer fixed-point (Q8, scale = 256) closed-loop PID controller with anti-windup clamping.
///
/// Works for both direct-acting (`kp_q8 > 0`, e.g., heater or bipolar drive) and reverse-acting
/// (`kp_q8 < 0`, e.g., cooling fan PWM `0..=100`) plants using zero floating-point instructions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntegerPidController {
    pub kp_q8: i32,
    pub ki_q8: i32,
    pub kd_q8: i32,
    pub setpoint: i32,
    pub integral: i32,
    pub prev_error: i32,
    pub out_min: i32,
    pub out_max: i32,
}

#[allow(dead_code)]
impl IntegerPidController {
    /// Creates a zero-initialized Q8 PID controller with the given gains, setpoint, and output rails.
    pub const fn new(
        kp_q8: i32,
        ki_q8: i32,
        kd_q8: i32,
        setpoint: i32,
        out_min: i32,
        out_max: i32,
    ) -> Self {
        Self {
            kp_q8,
            ki_q8,
            kd_q8,
            setpoint,
            integral: 0,
            prev_error: 0,
            out_min,
            out_max,
        }
    }

    /// Resets accumulated integral and previous-error state.
    pub fn reset(&mut self) {
        self.integral = 0;
        self.prev_error = 0;
    }

    /// Executes one control step for `measured`, returning the clamped integer actuator command.
    pub fn step(&mut self, measured: i32) -> i32 {
        let lo = (self.out_min as i64).min(self.out_max as i64);
        let hi = (self.out_min as i64).max(self.out_max as i64);

        let err = (self.setpoint as i64).saturating_sub(measured as i64);
        let deriv = err.saturating_sub(self.prev_error as i64);

        let p_term = (self.kp_q8 as i64).saturating_mul(err);
        let d_term = (self.kd_q8 as i64).saturating_mul(deriv);

        let next_integral_clamped = if self.ki_q8 != 0 {
            let max_abs_out = lo.abs().max(hi.abs()).max(1);
            let ki_abs = (self.ki_q8 as i64).abs();
            let max_i = ((max_abs_out.saturating_mul(256)) / ki_abs)
                .clamp(1, i32::MAX as i64);
            (self.integral as i64)
                .saturating_add(err)
                .clamp(-max_i, max_i)
        } else {
            0
        };

        let i_term_candidate = (self.ki_q8 as i64).saturating_mul(next_integral_clamped);
        let raw_candidate = p_term
            .saturating_add(i_term_candidate)
            .saturating_add(d_term)
            / 256;

        let i_push = (self.ki_q8 as i64).saturating_mul(err);
        let saturated_windup =
            (raw_candidate > hi && i_push > 0) || (raw_candidate < lo && i_push < 0);

        let raw_out = if saturated_windup {
            let i_term_frozen = (self.ki_q8 as i64).saturating_mul(self.integral as i64);
            p_term
                .saturating_add(i_term_frozen)
                .saturating_add(d_term)
                / 256
        } else {
            self.integral = next_integral_clamped as i32;
            raw_candidate
        };

        self.prev_error = err.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        raw_out.clamp(lo, hi) as i32
    }
}

/// Supported microcontroller targets in the WMOS Hardware-Software DevKit ecosystem.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum McuKind {
    Esp32S3,
    Rp2040,
    Stm32,
}

#[allow(dead_code)]
impl McuKind {
    /// Returns the canonical uppercase board label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Esp32S3 => "ESP32-S3",
            Self::Rp2040 => "RP2040",
            Self::Stm32 => "STM32",
        }
    }
}

/// Physical or network transport binding for a registered DevKit node.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevKitTransport {
    Com2Uart,
    LanUdp([u8; 4], u16),
}

/// Live state record for a single registered DevKit hardware node.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevKitNode {
    pub node_id: u16,
    pub label: String,
    pub mcu: McuKind,
    pub transport: DevKitTransport,
    pub online: bool,
    pub last_heartbeat_tick: u64,
    pub rx_frames: u64,
    pub crc_errors: u64,
    pub fault_bits: u16,
    pub lab_checkpoints: u32,
    pub last_telemetry: Option<SensorTelemetry>,
}

#[allow(dead_code)]
impl DevKitNode {
    /// Returns how many of the 5 standard lab checkpoints are complete on this node.
    pub const fn completed_checkpoints(&self) -> u32 {
        (self.lab_checkpoints & LAB_CP_ALL).count_ones()
    }
}

/// Multi-node DevKit registry tracking ESP32-S3 / RP2040 / STM32 boards, heartbeats, faults, and lab progress.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct DevKitFleet {
    nodes: Vec<DevKitNode>,
    heartbeat_timeout_ticks: u64,
}

#[allow(dead_code)]
impl DevKitFleet {
    /// Creates an empty registry with the given heartbeat timeout window in PIT ticks.
    pub fn new(heartbeat_timeout_ticks: u64) -> Self {
        Self {
            nodes: Vec::new(),
            heartbeat_timeout_ticks: heartbeat_timeout_ticks.max(1),
        }
    }

    /// Registers a new node or updates the metadata of an existing `node_id`.
    /// Returns `true` if a new entry was created, `false` if an existing node was updated.
    pub fn register_node(
        &mut self,
        node_id: u16,
        label: &str,
        mcu: McuKind,
        transport: DevKitTransport,
    ) -> bool {
        if let Some(existing) = self.nodes.iter_mut().find(|n| n.node_id == node_id) {
            existing.label = String::from(label);
            existing.mcu = mcu;
            existing.transport = transport;
            return false;
        }
        self.nodes.push(DevKitNode {
            node_id,
            label: String::from(label),
            mcu,
            transport,
            online: false,
            last_heartbeat_tick: 0,
            rx_frames: 0,
            crc_errors: 0,
            fault_bits: FAULT_NONE,
            lab_checkpoints: 0,
            last_telemetry: None,
        });
        true
    }

    /// Returns the total number of registered DevKit nodes.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// Returns the number of nodes currently marked online.
    pub fn online_count(&self) -> usize {
        self.nodes.iter().filter(|n| n.online).count()
    }

    /// Returns a slice of all registered nodes.
    pub fn nodes(&self) -> &[DevKitNode] {
        &self.nodes
    }

    /// Looks up an immutable reference to a node by `node_id`.
    pub fn get(&self, node_id: u16) -> Option<&DevKitNode> {
        self.nodes.iter().find(|n| n.node_id == node_id)
    }

    /// Looks up a mutable reference to a node by `node_id`.
    pub fn get_mut(&mut self, node_id: u16) -> Option<&mut DevKitNode> {
        self.nodes.iter_mut().find(|n| n.node_id == node_id)
    }

    /// Decodes a `WMOSDK1` telemetry frame, updates node heartbeat/faults/checkpoints, and returns it.
    pub fn ingest_telemetry_frame(&mut self, frame: &[u8], now_tick: u64) -> Option<SensorTelemetry> {
        let telemetry = decode_telemetry(frame)?;
        if let Some(node) = self.get_mut(telemetry.node_id) {
            node.online = true;
            node.last_heartbeat_tick = now_tick;
            node.rx_frames = node.rx_frames.saturating_add(1);
            node.fault_bits &= !FAULT_HEARTBEAT_TIMEOUT;

            if telemetry.temp_c_x10 > OVER_TEMP_THRESHOLD_C_X10 {
                node.fault_bits |= FAULT_OVER_TEMP;
            } else {
                node.fault_bits &= !FAULT_OVER_TEMP;
            }
            if telemetry.voltage_mv < UNDER_VOLTAGE_THRESHOLD_MV {
                node.fault_bits |= FAULT_UNDER_VOLTAGE;
            } else {
                node.fault_bits &= !FAULT_UNDER_VOLTAGE;
            }
            if telemetry.current_ma > OVER_CURRENT_THRESHOLD_MA {
                node.fault_bits |= FAULT_OVER_CURRENT;
            } else {
                node.fault_bits &= !FAULT_OVER_CURRENT;
            }

            node.lab_checkpoints |= LAB_CP_TELEMETRY_CRC;
            node.last_telemetry = Some(telemetry);
        }
        Some(telemetry)
    }

    /// Records a CRC-16 framing error against `node_id`.
    pub fn record_crc_error(&mut self, node_id: u16) {
        if let Some(node) = self.get_mut(node_id) {
            node.crc_errors = node.crc_errors.saturating_add(1);
            node.fault_bits |= FAULT_CRC_ERR;
        }
    }

    /// Sets fault bits on `node_id`.
    pub fn set_fault(&mut self, node_id: u16, fault_mask: u16) {
        if let Some(node) = self.get_mut(node_id) {
            node.fault_bits |= fault_mask;
        }
    }

    /// Clears fault bits on `node_id`.
    pub fn clear_fault(&mut self, node_id: u16, fault_mask: u16) {
        if let Some(node) = self.get_mut(node_id) {
            node.fault_bits &= !fault_mask;
        }
    }

    /// Marks one or more lab checkpoint bits (`LAB_CP_*`) complete for `node_id`.
    pub fn mark_checkpoint(&mut self, node_id: u16, checkpoint_mask: u32) -> bool {
        let Some(node) = self.get_mut(node_id) else {
            return false;
        };
        node.lab_checkpoints |= checkpoint_mask & LAB_CP_ALL;
        true
    }

    /// Returns `(completed_count, total_count)` of lab checkpoints for `node_id`.
    pub fn checkpoint_progress(&self, node_id: u16) -> (u32, u32) {
        let total = LAB_CP_ALL.count_ones();
        let done = self
            .get(node_id)
            .map_or(0, |node| node.completed_checkpoints());
        (done, total)
    }

    /// Scans all online nodes and marks timed-out nodes offline with [`FAULT_HEARTBEAT_TIMEOUT`].
    pub fn sweep_timeouts(&mut self, now_tick: u64) -> usize {
        let mut timed_out = 0usize;
        for node in &mut self.nodes {
            if node.online
                && now_tick.saturating_sub(node.last_heartbeat_tick) > self.heartbeat_timeout_ticks
            {
                node.online = false;
                node.fault_bits |= FAULT_HEARTBEAT_TIMEOUT;
                timed_out += 1;
            }
        }
        timed_out
    }
}

/// Runs end-to-end self-verification for `WMOSDK1` framing, CRC-16 corruption rejection,
/// closed-loop Q8 PID thermal convergence, and [`DevKitFleet`] multi-node tracking.
#[allow(dead_code)]
pub fn devkit_selftest() -> bool {
    // 1. Standard CRC-16/CCITT-FALSE check vector ("123456789" -> 0x29B1).
    if crc16_ccitt(b"123456789") != 0x29B1 {
        return false;
    }

    // 2. Telemetry encode <-> decode exact round-trip (positive + sub-zero temperature).
    let sample = SensorTelemetry {
        node_id: 1,
        temp_c_x10: 650,
        humidity_pct_x10: 485,
        voltage_mv: 3305,
        current_ma: 410,
        gpio_mask: 0x00A5,
        pwm_duty_pct: 60,
        seq: 42,
    };
    let wire = encode_telemetry(&sample);
    if wire.len() != DEVKIT_HEADER_LEN + TELEMETRY_PAYLOAD_LEN + DEVKIT_CRC_LEN {
        return false;
    }
    if decode_telemetry(&wire) != Some(sample) {
        return false;
    }

    let cold = SensorTelemetry {
        node_id: 2,
        temp_c_x10: -55,
        humidity_pct_x10: 812,
        voltage_mv: 3290,
        current_ma: 195,
        gpio_mask: 0x0003,
        pwm_duty_pct: 0,
        seq: 7,
    };
    if decode_telemetry(&encode_telemetry(&cold)) != Some(cold) {
        return false;
    }

    // 3. 1-bit CRC-16 corruption rejection across every byte + truncated frame rejection.
    for idx in 0..wire.len() {
        let mut bad = wire.clone();
        bad[idx] ^= 0x01;
        if decode_telemetry(&bad).is_some() {
            return false;
        }
    }
    if decode_telemetry(&wire[..wire.len() - 1]).is_some() {
        return false;
    }

    // 4. ActuatorCmd round-trip across all 5 variants + 1-bit corruption rejection.
    let cmds = [
        ActuatorCmd::SetGpio {
            pin: 2,
            high: true,
        },
        ActuatorCmd::SetPwm {
            channel: 0,
            duty_pct: 75,
        },
        ActuatorCmd::SetRelay {
            index: 1,
            closed: true,
        },
        ActuatorCmd::OledText {
            line: 0,
            text: String::from("WMOS PID 35.0C"),
        },
        ActuatorCmd::Ping,
    ];
    for (idx, cmd) in cmds.iter().enumerate() {
        let target_node = (idx as u16) + 1;
        let frame = encode_actuator_cmd(target_node, cmd);
        let Some((decoded_node, decoded_cmd)) = decode_actuator_cmd(&frame) else {
            return false;
        };
        if decoded_node != target_node || &decoded_cmd != cmd {
            return false;
        }
        let mut tampered = frame.clone();
        let mid = tampered.len() / 2;
        tampered[mid] ^= 0x80;
        if decode_actuator_cmd(&tampered).is_some() {
            return false;
        }
    }

    // 5. Closed-loop IntegerPidController thermal plant convergence:
    //    Starts at 650 (65.0 C), converges toward setpoint 350 (35.0 C) within 25 steps.
    //    Plant model: +10 (+1.0 C/step) heat load, cooling fan removes (duty * 40) / 100 per step.
    let mut pid = IntegerPidController::new(-160, -8, -128, 350, 0, 100);
    let mut temp_c_x10: i32 = 650;
    let mut converged = false;
    for _step in 0..25 {
        let duty = pid.step(temp_c_x10);
        if !(0..=100).contains(&duty) {
            return false;
        }
        let cooling = (duty * 40) / 100;
        temp_c_x10 = temp_c_x10 + 10 - cooling;
        if (temp_c_x10 - 350).abs() <= 5 {
            converged = true;
        }
    }
    if !converged || (temp_c_x10 - 350).abs() > 5 {
        return false;
    }

    // 6. Multi-node DevKitFleet tracking (ESP32-S3 on COM2 + RP2040 on LAN UDP, plus STM32 check).
    if McuKind::Stm32.as_str() != "STM32" {
        return false;
    }
    let mut fleet = DevKitFleet::new(500);
    if !fleet.register_node(1, "esp32-thermal-lab", McuKind::Esp32S3, DevKitTransport::Com2Uart) {
        return false;
    }
    if !fleet.register_node(
        2,
        "rp2040-motor-rig",
        McuKind::Rp2040,
        DevKitTransport::LanUdp([10, 0, 2, 2], DEVKIT_DEFAULT_UDP_PORT),
    ) {
        return false;
    }

    let final_sample_n1 = SensorTelemetry {
        node_id: 1,
        temp_c_x10: temp_c_x10 as i16,
        humidity_pct_x10: 470,
        voltage_mv: 3310,
        current_ma: 320,
        gpio_mask: 0x0004,
        pwm_duty_pct: 25,
        seq: 25,
    };
    let sample_n2 = SensorTelemetry {
        node_id: 2,
        temp_c_x10: 315,
        humidity_pct_x10: 510,
        voltage_mv: 3300,
        current_ma: 280,
        gpio_mask: 0x0001,
        pwm_duty_pct: 40,
        seq: 1,
    };
    if fleet
        .ingest_telemetry_frame(&encode_telemetry(&final_sample_n1), 100)
        .is_none()
    {
        return false;
    }
    if fleet
        .ingest_telemetry_frame(&encode_telemetry(&sample_n2), 105)
        .is_none()
    {
        return false;
    }
    if fleet.node_count() != 2 || fleet.online_count() != 2 {
        return false;
    }

    // Verify fault tracking & lab checkpoint completion.
    fleet.record_crc_error(1);
    if fleet.get(1).map(|n| n.fault_bits) != Some(FAULT_CRC_ERR) {
        return false;
    }
    fleet.clear_fault(1, FAULT_CRC_ERR);
    if fleet.get(1).map(|n| n.fault_bits) != Some(FAULT_NONE) {
        return false;
    }
    if !fleet.mark_checkpoint(
        1,
        LAB_CP_UART_HANDSHAKE | LAB_CP_GPIO_RELAY | LAB_CP_PWM_PID | LAB_CP_OLED_UI,
    ) {
        return false;
    }
    if fleet.checkpoint_progress(1) != (5, 5) {
        return false;
    }

    // Verify heartbeat timeout detection and recovery.
    if fleet.sweep_timeouts(700) != 2 || fleet.online_count() != 0 {
        return false;
    }
    if fleet
        .ingest_telemetry_frame(&encode_telemetry(&final_sample_n1), 710)
        .is_none()
        || fleet
            .ingest_telemetry_frame(&encode_telemetry(&sample_n2), 712)
            .is_none()
    {
        return false;
    }
    if fleet.online_count() != 2 {
        return false;
    }

    devkit_serial_log!(
        "[wmos] devkit selftest ok crc16=ok pid_converged=true nodes={}",
        fleet.node_count()
    );
    true
}
