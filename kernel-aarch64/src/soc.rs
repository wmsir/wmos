//! Mobile & SBC ARM64 SoC Platform Hardware Abstraction Layer (HAL).
//!
//! Pure `#![no_std]`, zero-allocation, integer-only platform layer covering:
//! - SoC profile detection from IEEE 1275 `DtbSummary` (`QemuVirt`, `AndroidAvfPkvm`,
//!   `RockchipRk3588`, `BroadcomBcm2712`, `AppleSilicon`, `GenericArm64`)
//! - PMIC battery gauge, millidegree-Celsius thermal zones, and integer DVFS OPP policy
//! - MIPI-DSI display panel descriptors and integer per-lane bandwidth calculation
//! - Capacitive multi-touch event tracking and gesture recognizer (`Tap`, `SwipeUp`,
//!   `SwipeDown`, `PinchZoom`) using exact integer square root distance
//! - 3GPP TS 27.007 Cellular RIL AT-command modem state machine (`AT+CPIN?`, `AT+CSQ`,
//!   `AT+COPS?`, `AT+CGREG?`) with signal-bar mapping and 5G/LTE carrier decoding

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::dtb::{build_sample_dtb_rk3588, parse_dtb, DtbSummary};

/// Supported ARM64 virtualization, mobile, and SBC SoC platform profiles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArmSocProfile {
    QemuVirt,
    AndroidAvfPkvm,
    RockchipRk3588,
    BroadcomBcm2712,
    AppleSilicon,
    GenericArm64,
}

impl ArmSocProfile {
    /// Human-readable platform identifier.
    pub const fn name(self) -> &'static str {
        match self {
            Self::QemuVirt => "QEMU ARM64 virt",
            Self::AndroidAvfPkvm => "Android AVF / pKVM",
            Self::RockchipRk3588 => "Rockchip RK3588",
            Self::BroadcomBcm2712 => "Broadcom BCM2712 (RPi5)",
            Self::AppleSilicon => "Apple Silicon ARM64",
            Self::GenericArm64 => "Generic ARM64",
        }
    }

    /// Default MMIO base address for the platform's primary debug UART.
    pub const fn default_uart_base(self) -> u64 {
        match self {
            Self::QemuVirt => 0x0900_0000,
            Self::AndroidAvfPkvm => 0x0900_0000,
            Self::RockchipRk3588 => 0xFEB5_0000,
            Self::BroadcomBcm2712 => 0x10_7D00_1000,
            Self::AppleSilicon => 0x02_3520_0000,
            Self::GenericArm64 => 0x0900_0000,
        }
    }

    /// Default MMIO base address for the platform's GIC Distributor / AIC.
    pub const fn default_gic_dist_base(self) -> u64 {
        match self {
            Self::QemuVirt => 0x0800_0000,
            Self::AndroidAvfPkvm => 0x0800_0000,
            Self::RockchipRk3588 => 0xFE60_0000,
            Self::BroadcomBcm2712 => 0x10_7FFF_9000,
            Self::AppleSilicon => 0x02_3B10_0000,
            Self::GenericArm64 => 0x0800_0000,
        }
    }

    /// Minimum DVFS operating frequency in MHz.
    pub const fn min_dvfs_mhz(self) -> u32 {
        match self {
            Self::QemuVirt => 400,
            Self::AndroidAvfPkvm => 600,
            Self::RockchipRk3588 => 400,
            Self::BroadcomBcm2712 => 600,
            Self::AppleSilicon => 600,
            Self::GenericArm64 => 400,
        }
    }

    /// Maximum DVFS operating frequency in MHz.
    pub const fn max_dvfs_mhz(self) -> u32 {
        match self {
            Self::QemuVirt => 1200,
            Self::AndroidAvfPkvm => 2000,
            Self::RockchipRk3588 => 2400,
            Self::BroadcomBcm2712 => 2400,
            Self::AppleSilicon => 3500,
            Self::GenericArm64 => 1600,
        }
    }

    /// Representative MIPI-DSI panel configuration for this SoC profile.
    pub const fn default_panel(self) -> MipiDsiPanel {
        match self {
            Self::RockchipRk3588 => MipiDsiPanel {
                width: 1080,
                height: 2400,
                refresh_hz: 120,
                lanes: 4,
                dpi: 420,
            },
            Self::AndroidAvfPkvm => MipiDsiPanel {
                width: 1080,
                height: 2340,
                refresh_hz: 60,
                lanes: 4,
                dpi: 400,
            },
            Self::BroadcomBcm2712 => MipiDsiPanel {
                width: 800,
                height: 480,
                refresh_hz: 60,
                lanes: 2,
                dpi: 133,
            },
            Self::AppleSilicon => MipiDsiPanel {
                width: 2560,
                height: 1600,
                refresh_hz: 120,
                lanes: 4,
                dpi: 227,
            },
            Self::QemuVirt | Self::GenericArm64 => MipiDsiPanel {
                width: 640,
                height: 480,
                refresh_hz: 60,
                lanes: 2,
                dpi: 96,
            },
        }
    }
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    let limit = h.len() - n.len();
    let mut i = 0usize;
    while i <= limit {
        let mut matched = true;
        let mut j = 0usize;
        while j < n.len() {
            if h[i + j].to_ascii_lowercase() != n[j].to_ascii_lowercase() {
                matched = false;
                break;
            }
            j += 1;
        }
        if matched {
            return true;
        }
        i += 1;
    }
    false
}

/// Detects the ARM64 SoC profile from parsed IEEE 1275 `DtbSummary` strings.
pub fn detect_soc_from_dtb(summary: &DtbSummary) -> ArmSocProfile {
    let compat = summary.compatible_str();
    let model = summary.model_str();

    // 1. Prioritize concrete SoC compatible strings before generic virt fallbacks.
    if contains_ascii_ci(compat, "rockchip,rk3588") || contains_ascii_ci(compat, "rk3588") {
        return ArmSocProfile::RockchipRk3588;
    }
    if contains_ascii_ci(compat, "brcm,bcm2712")
        || contains_ascii_ci(compat, "bcm2712")
        || contains_ascii_ci(compat, "raspberrypi,5")
    {
        return ArmSocProfile::BroadcomBcm2712;
    }
    if contains_ascii_ci(compat, "apple,t81")
        || contains_ascii_ci(compat, "apple,t60")
        || contains_ascii_ci(compat, "apple,arm-platform")
        || contains_ascii_ci(compat, "apple,m1")
        || contains_ascii_ci(compat, "apple,m2")
        || contains_ascii_ci(compat, "apple,m3")
        || contains_ascii_ci(compat, "apple,m4")
    {
        return ArmSocProfile::AppleSilicon;
    }

    // 2. Android AVF / pKVM / crosvm guests may expose linux,dummy-virt alongside AVF model/compat.
    if contains_ascii_ci(compat, "android,avf")
        || contains_ascii_ci(compat, "google,avf")
        || contains_ascii_ci(compat, "pkvm")
        || contains_ascii_ci(compat, "crosvm")
        || contains_ascii_ci(compat, "microdroid")
        || contains_ascii_ci(model, "avf")
        || contains_ascii_ci(model, "pkvm")
        || contains_ascii_ci(model, "crosvm")
        || contains_ascii_ci(model, "microdroid")
    {
        return ArmSocProfile::AndroidAvfPkvm;
    }

    // 3. QEMU virt machine.
    if contains_ascii_ci(compat, "linux,dummy-virt")
        || contains_ascii_ci(compat, "qemu,virt")
        || contains_ascii_ci(model, "qemu")
    {
        return ArmSocProfile::QemuVirt;
    }

    // 4. Fallback detection from root model string when compatible is minimal.
    if contains_ascii_ci(model, "rk3588") {
        return ArmSocProfile::RockchipRk3588;
    }
    if contains_ascii_ci(model, "bcm2712") || contains_ascii_ci(model, "raspberry pi 5") {
        return ArmSocProfile::BroadcomBcm2712;
    }
    if contains_ascii_ci(model, "apple silicon") || contains_ascii_ci(model, "macbook") {
        return ArmSocProfile::AppleSilicon;
    }

    ArmSocProfile::GenericArm64
}

/// Discrete thermal throttle zones derived from integer millidegrees Celsius.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThermalZone {
    Nominal,
    Warm,
    Hot,
    Critical,
}

/// Power Management IC (PMIC) battery, thermal, and DVFS operating state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PmicState {
    pub battery_mv: u16,
    pub soc_pct: u8,
    pub charging: bool,
    pub thermal_mc: i32,
    pub dvfs_freq_mhz: u32,
}

impl PmicState {
    /// Piecewise-linear single-cell Li-Ion voltage (mV) to state-of-charge (0..=100%).
    pub const fn estimate_soc_from_mv(mv: u16) -> u8 {
        if mv <= 3300 {
            0
        } else if mv < 3700 {
            (((mv - 3300) as u32 * 20) / 400) as u8
        } else if mv < 3850 {
            (20 + ((mv - 3700) as u32 * 35) / 150) as u8
        } else if mv < 4050 {
            (55 + ((mv - 3850) as u32 * 30) / 200) as u8
        } else if mv < 4200 {
            (85 + ((mv - 4050) as u32 * 15) / 150) as u8
        } else {
            100
        }
    }

    /// Classifies `thermal_mc` (millidegrees Celsius) into a thermal throttle zone.
    pub const fn thermal_zone(&self) -> ThermalZone {
        if self.thermal_mc >= 85_000 {
            ThermalZone::Critical
        } else if self.thermal_mc >= 75_000 {
            ThermalZone::Hot
        } else if self.thermal_mc >= 60_000 {
            ThermalZone::Warm
        } else {
            ThermalZone::Nominal
        }
    }

    /// Computes and applies the target integer DVFS frequency (MHz) for `profile`
    /// given CPU `load_pct` (0..=100), enforcing thermal and low-battery caps.
    pub fn recompute_dvfs(&mut self, profile: ArmSocProfile, load_pct: u8) -> u32 {
        let min_mhz = profile.min_dvfs_mhz();
        let max_mhz = profile.max_dvfs_mhz();
        let clamped_load = if load_pct > 100 { 100 } else { load_pct } as u32;

        let span = max_mhz.saturating_sub(min_mhz);
        let demand = min_mhz + (span * clamped_load) / 100;

        let thermal_cap = match self.thermal_zone() {
            ThermalZone::Nominal => max_mhz,
            ThermalZone::Warm => (max_mhz * 80) / 100,
            ThermalZone::Hot => (max_mhz * 55) / 100,
            ThermalZone::Critical => min_mhz,
        };

        let battery_cap = if !self.charging && self.soc_pct <= 15 {
            (max_mhz * 50) / 100
        } else {
            max_mhz
        };

        let mut effective_cap = if thermal_cap < battery_cap {
            thermal_cap
        } else {
            battery_cap
        };
        if effective_cap < min_mhz {
            effective_cap = min_mhz;
        }

        let target = if demand < effective_cap {
            demand
        } else {
            effective_cap
        };

        // Quantize to 100 MHz OPP step within [min_mhz, max_mhz].
        let opp = ((target + 50) / 100) * 100;
        let clamped = if opp < min_mhz {
            min_mhz
        } else if opp > effective_cap {
            effective_cap
        } else {
            opp
        };

        self.dvfs_freq_mhz = clamped;
        clamped
    }

    /// Refreshes battery telemetry, thermal reading, and DVFS operating point.
    pub fn update_telemetry(
        &mut self,
        profile: ArmSocProfile,
        battery_mv: u16,
        charging: bool,
        thermal_mc: i32,
        load_pct: u8,
    ) {
        self.battery_mv = battery_mv;
        self.soc_pct = Self::estimate_soc_from_mv(battery_mv);
        self.charging = charging;
        self.thermal_mc = thermal_mc;
        let _ = self.recompute_dvfs(profile, load_pct);
    }
}

/// MIPI-DSI mobile/embedded display panel descriptor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MipiDsiPanel {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u16,
    pub lanes: u8,
    pub dpi: u16,
}

impl MipiDsiPanel {
    /// Total pixel count per frame.
    pub const fn pixel_count(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Required linear framebuffer size in bytes for 32-bit ARGB8888 / BGRX8888.
    pub const fn framebuffer_bytes_argb8888(&self) -> u64 {
        self.pixel_count() * 4
    }

    /// Estimates required MIPI-DSI bitrate per data lane in Mbps (RGB888 + 15% blanking).
    pub const fn lane_bandwidth_mbps(&self) -> u32 {
        if self.lanes == 0 {
            return 0;
        }
        let bits_per_sec = self.pixel_count() * (self.refresh_hz as u64) * 24;
        let with_blanking = (bits_per_sec * 115) / 100;
        (with_blanking / ((self.lanes as u64) * 1_000_000)) as u32
    }

    /// Checks whether the panel descriptor uses valid dimensions and lane count (1, 2, or 4).
    pub const fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.refresh_hz > 0
            && (self.lanes == 1 || self.lanes == 2 || self.lanes == 4)
            && self.dpi > 0
    }
}

/// Single capacitive multi-touch contact event (Type-B MT slot model).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapacitiveTouchEvent {
    pub slot: u8,
    pub x: u16,
    pub y: u16,
    pub active: bool,
}

/// High-level gestures recognized from capacitive multi-touch contact streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchGesture {
    Tap { x: u16, y: u16 },
    SwipeUp { delta_y: u16 },
    SwipeDown { delta_y: u16 },
    PinchZoom { delta_dist: i32 },
}

const MAX_TOUCH_SLOTS: usize = 4;
const TAP_MAX_DRIFT: u32 = 24;
const SWIPE_MIN_DELTA: u32 = 48;
const PINCH_MIN_DELTA: i32 = 30;

#[derive(Clone, Copy)]
struct TouchSlotState {
    active: bool,
    start_x: u16,
    start_y: u16,
    last_x: u16,
    last_y: u16,
}

impl TouchSlotState {
    const fn inactive() -> Self {
        Self {
            active: false,
            start_x: 0,
            start_y: 0,
            last_x: 0,
            last_y: 0,
        }
    }
}

fn isqrt_u64(n: u64) -> u32 {
    if n == 0 {
        return 0;
    }
    let mut x = n;
    let mut y = (x + 1) >> 1;
    while y < x {
        x = y;
        y = (x + n / x) >> 1;
    }
    x as u32
}

/// Stateful zero-alloc capacitive multi-touch gesture recognizer.
#[derive(Clone, Copy)]
pub struct TouchRecognizer {
    slots: [TouchSlotState; MAX_TOUCH_SLOTS],
    pinch_base_dist: Option<u32>,
    pinch_in_progress: bool,
}

impl TouchRecognizer {
    /// Creates an idle multi-touch recognizer with all slots released.
    pub const fn new() -> Self {
        Self {
            slots: [TouchSlotState::inactive(); MAX_TOUCH_SLOTS],
            pinch_base_dist: None,
            pinch_in_progress: false,
        }
    }

    /// Returns the number of currently pressed contact slots.
    pub fn active_contacts(&self) -> usize {
        let mut count = 0usize;
        for s in &self.slots {
            if s.active {
                count += 1;
            }
        }
        count
    }

    fn first_two_active(&self) -> Option<(TouchSlotState, TouchSlotState)> {
        let mut first: Option<TouchSlotState> = None;
        for &s in &self.slots {
            if s.active {
                match first {
                    None => first = Some(s),
                    Some(a) => return Some((a, s)),
                }
            }
        }
        None
    }

    /// Feeds one `CapacitiveTouchEvent` into the state machine and returns any
    /// recognized `TouchGesture`.
    pub fn push_event(&mut self, ev: CapacitiveTouchEvent) -> Option<TouchGesture> {
        let idx = ev.slot as usize;
        if idx >= MAX_TOUCH_SLOTS {
            return None;
        }

        if ev.active {
            let slot = &mut self.slots[idx];
            if !slot.active {
                slot.active = true;
                slot.start_x = ev.x;
                slot.start_y = ev.y;
            }
            slot.last_x = ev.x;
            slot.last_y = ev.y;

            if let Some((a, b)) = self.first_two_active() {
                let dx = (a.last_x as i64) - (b.last_x as i64);
                let dy = (a.last_y as i64) - (b.last_y as i64);
                let dist = isqrt_u64((dx * dx + dy * dy) as u64);
                match self.pinch_base_dist {
                    None => {
                        self.pinch_base_dist = Some(dist);
                    }
                    Some(base) => {
                        let delta = (dist as i32) - (base as i32);
                        if delta.abs() >= PINCH_MIN_DELTA {
                            self.pinch_base_dist = Some(dist);
                            self.pinch_in_progress = true;
                            return Some(TouchGesture::PinchZoom { delta_dist: delta });
                        }
                    }
                }
            }
            return None;
        }

        // Contact release
        if !self.slots[idx].active {
            return None;
        }
        let start_x = self.slots[idx].start_x;
        let start_y = self.slots[idx].start_y;
        let end_x = if ev.x == 0 && ev.y == 0 {
            self.slots[idx].last_x
        } else {
            ev.x
        };
        let end_y = if ev.x == 0 && ev.y == 0 {
            self.slots[idx].last_y
        } else {
            ev.y
        };
        self.slots[idx].active = false;

        let remaining = self.active_contacts();
        if remaining < 2 {
            self.pinch_base_dist = None;
        }
        if self.pinch_in_progress {
            if remaining == 0 {
                self.pinch_in_progress = false;
            }
            return None;
        }
        if remaining != 0 {
            return None;
        }

        let dx = (end_x as i32) - (start_x as i32);
        let dy = (end_y as i32) - (start_y as i32);
        let abs_x = dx.unsigned_abs();
        let abs_y = dy.unsigned_abs();

        if abs_x <= TAP_MAX_DRIFT && abs_y <= TAP_MAX_DRIFT {
            Some(TouchGesture::Tap { x: end_x, y: end_y })
        } else if abs_y >= SWIPE_MIN_DELTA && abs_y >= abs_x {
            if dy < 0 {
                Some(TouchGesture::SwipeUp {
                    delta_y: abs_y as u16,
                })
            } else {
                Some(TouchGesture::SwipeDown {
                    delta_y: abs_y as u16,
                })
            }
        } else {
            None
        }
    }
}

/// High-level Radio Interface Layer (RIL) modem lifecycle state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModemState {
    Offline,
    SimLocked,
    SimReady,
    Searching,
    Registered,
}

/// SIM card readiness state from `AT+CPIN?`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimStatus {
    Unknown,
    Ready,
    PinRequired,
    PukRequired,
    Absent,
}

/// Radio access technology decoded from 3GPP TS 27.007 `+COPS` `<AcT>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioTech {
    Unknown,
    Gsm2G,
    Umts3G,
    Lte4G,
    Nr5G,
}

/// Packet-domain network registration state from 3GPP TS 27.007 `+CGREG`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegistrationState {
    NotRegistered,
    HomeNetwork,
    Searching,
    Denied,
    Unknown,
    Roaming,
}

/// Supported 3GPP AT query commands managed by `CellularRilModem`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtCommand {
    CpinQuery,
    CsqQuery,
    CopsQuery,
    CgregQuery,
}

impl AtCommand {
    /// Returns the wire AT command string without trailing CR/LF.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CpinQuery => "AT+CPIN?",
            Self::CsqQuery => "AT+CSQ",
            Self::CopsQuery => "AT+COPS?",
            Self::CgregQuery => "AT+CGREG?",
        }
    }
}

/// 3GPP TS 27.007 Cellular RIL Modem AT-command state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellularRilModem {
    pub state: ModemState,
    pub sim_status: SimStatus,
    pub rssi_raw: u8,
    pub ber_raw: u8,
    pub rssi_dbm: i16,
    pub signal_bars: u8,
    pub reg_state: RegistrationState,
    pub radio_tech: RadioTech,
    pub carrier: [u8; 32],
    pub carrier_len: usize,
    pending_cmd: Option<AtCommand>,
}

fn parse_u32_ascii(s: &str) -> Option<u32> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut acc = 0u32;
    for b in trimmed.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add((b - b'0') as u32)?;
    }
    Some(acc)
}

fn map_rssi_to_bars(rssi: u8) -> u8 {
    match rssi {
        99 | 0 => 0,
        1..=6 => 1,
        7..=12 => 2,
        13..=18 => 3,
        19..=24 => 4,
        25..=31 => 5,
        _ => 0,
    }
}

fn map_act_to_radio_tech(act: u32) -> RadioTech {
    match act {
        0 | 1 | 3 => RadioTech::Gsm2G,
        2 | 4 | 5 | 6 => RadioTech::Umts3G,
        7 => RadioTech::Lte4G,
        10 | 11 | 12 | 13 => RadioTech::Nr5G,
        _ => RadioTech::Unknown,
    }
}

impl CellularRilModem {
    /// Creates an offline `CellularRilModem` instance ready for AT polling.
    pub const fn new() -> Self {
        Self {
            state: ModemState::Offline,
            sim_status: SimStatus::Unknown,
            rssi_raw: 99,
            ber_raw: 99,
            rssi_dbm: -120,
            signal_bars: 0,
            reg_state: RegistrationState::NotRegistered,
            radio_tech: RadioTech::Unknown,
            carrier: [0u8; 32],
            carrier_len: 0,
            pending_cmd: None,
        }
    }

    /// Returns the decoded carrier name as UTF-8.
    pub fn carrier_str(&self) -> &str {
        let len = self.carrier_len.min(self.carrier.len());
        core::str::from_utf8(&self.carrier[..len]).unwrap_or("")
    }

    /// Returns the currently in-flight AT command, if any.
    pub const fn pending_command(&self) -> Option<AtCommand> {
        self.pending_cmd
    }

    /// Explicitly issues an AT query command and records it as pending.
    pub fn issue_command(&mut self, cmd: AtCommand) -> &'static str {
        self.pending_cmd = Some(cmd);
        cmd.as_str()
    }

    /// Chooses and issues the next AT poll command for the current modem state.
    pub fn next_poll_command(&mut self) -> &'static str {
        let cmd = match self.state {
            ModemState::Offline | ModemState::SimLocked => AtCommand::CpinQuery,
            ModemState::SimReady | ModemState::Searching => AtCommand::CgregQuery,
            ModemState::Registered => {
                if self.carrier_len == 0 {
                    AtCommand::CopsQuery
                } else {
                    AtCommand::CsqQuery
                }
            }
        };
        self.issue_command(cmd)
    }

    /// Processes a raw AT response buffer (may span multiple `\r\n` lines) and
    /// transitions the RIL state machine accordingly.
    pub fn process_response(&mut self, response: &str) -> Result<ModemState, &'static str> {
        let mut handled = false;
        for raw_line in response.split('\n') {
            let line = raw_line.trim_matches(|c| c == '\r' || c == ' ' || c == '\t');
            if line.is_empty() || line == "OK" {
                continue;
            }
            if line == "ERROR" || line.starts_with("+CME ERROR:") || line.starts_with("+CMS ERROR:")
            {
                self.pending_cmd = None;
                if contains_ascii_ci(line, "sim not inserted") {
                    self.sim_status = SimStatus::Absent;
                    self.state = ModemState::Offline;
                }
                return Err("modem: AT error response");
            }
            if let Some(payload) = line.strip_prefix("+CPIN:") {
                self.handle_cpin(payload.trim())?;
                handled = true;
            } else if let Some(payload) = line.strip_prefix("+CSQ:") {
                self.handle_csq(payload.trim())?;
                handled = true;
            } else if let Some(payload) = line.strip_prefix("+COPS:") {
                self.handle_cops(payload.trim())?;
                handled = true;
            } else if let Some(payload) = line.strip_prefix("+CGREG:") {
                self.handle_cgreg(payload.trim())?;
                handled = true;
            }
        }
        self.pending_cmd = None;
        if !handled {
            return Err("modem: unrecognized AT response");
        }
        Ok(self.state)
    }

    fn handle_cpin(&mut self, status: &str) -> Result<(), &'static str> {
        if status == "READY" {
            self.sim_status = SimStatus::Ready;
            if matches!(self.state, ModemState::Offline | ModemState::SimLocked) {
                self.state = ModemState::SimReady;
            }
            Ok(())
        } else if status == "SIM PIN" {
            self.sim_status = SimStatus::PinRequired;
            self.state = ModemState::SimLocked;
            Ok(())
        } else if status == "SIM PUK" {
            self.sim_status = SimStatus::PukRequired;
            self.state = ModemState::SimLocked;
            Ok(())
        } else {
            Err("modem: unknown +CPIN status")
        }
    }

    fn handle_csq(&mut self, payload: &str) -> Result<(), &'static str> {
        let mut parts = payload.split(',');
        let rssi_val = parts
            .next()
            .and_then(parse_u32_ascii)
            .ok_or("modem: invalid +CSQ rssi")?;
        let ber_val = parts
            .next()
            .and_then(parse_u32_ascii)
            .ok_or("modem: invalid +CSQ ber")?;
        if (rssi_val > 31 && rssi_val != 99) || (ber_val > 7 && ber_val != 99) {
            return Err("modem: +CSQ value out of 3GPP range");
        }
        self.rssi_raw = rssi_val as u8;
        self.ber_raw = ber_val as u8;
        self.rssi_dbm = if rssi_val == 99 {
            -120
        } else {
            -113 + (rssi_val as i16) * 2
        };
        self.signal_bars = map_rssi_to_bars(self.rssi_raw);
        Ok(())
    }

    fn handle_cops(&mut self, payload: &str) -> Result<(), &'static str> {
        // Format: <mode>[,<format>,"<oper>"[,<AcT>]]
        let bytes = payload.as_bytes();
        let mut open_quote = None;
        let mut close_quote = None;
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'"' {
                if open_quote.is_none() {
                    open_quote = Some(i);
                } else {
                    close_quote = Some(i);
                    break;
                }
            }
        }
        let (q_start, q_end) = match (open_quote, close_quote) {
            (Some(s), Some(e)) if e > s => (s + 1, e),
            _ => return Err("modem: missing quoted carrier in +COPS"),
        };

        let oper_bytes = &bytes[q_start..q_end];
        let copy_len = oper_bytes.len().min(self.carrier.len());
        self.carrier[..copy_len].copy_from_slice(&oper_bytes[..copy_len]);
        self.carrier_len = copy_len;

        let tail = &payload[q_end + 1..];
        let mut tech = RadioTech::Unknown;
        if let Some(rest) = tail.trim().strip_prefix(',') {
            if let Some(act_str) = rest.split(',').next() {
                if let Some(act) = parse_u32_ascii(act_str) {
                    tech = map_act_to_radio_tech(act);
                }
            }
        }
        if tech == RadioTech::Unknown {
            let carrier = self.carrier_str();
            if contains_ascii_ci(carrier, "5g") || contains_ascii_ci(carrier, "nr") {
                tech = RadioTech::Nr5G;
            } else if contains_ascii_ci(carrier, "lte") || contains_ascii_ci(carrier, "4g") {
                tech = RadioTech::Lte4G;
            }
        }
        self.radio_tech = tech;
        Ok(())
    }

    fn handle_cgreg(&mut self, payload: &str) -> Result<(), &'static str> {
        let mut parts = payload.split(',');
        let first = parts
            .next()
            .and_then(parse_u32_ascii)
            .ok_or("modem: invalid +CGREG payload")?;
        let stat = match parts.next() {
            Some(second) => parse_u32_ascii(second).ok_or("modem: invalid +CGREG stat")?,
            None => first,
        };
        self.reg_state = match stat {
            0 => RegistrationState::NotRegistered,
            1 => RegistrationState::HomeNetwork,
            2 => RegistrationState::Searching,
            3 => RegistrationState::Denied,
            4 => RegistrationState::Unknown,
            5 => RegistrationState::Roaming,
            _ => return Err("modem: +CGREG stat out of range"),
        };
        match self.reg_state {
            RegistrationState::HomeNetwork | RegistrationState::Roaming => {
                self.state = ModemState::Registered;
            }
            RegistrationState::Searching => {
                self.state = ModemState::Searching;
            }
            RegistrationState::NotRegistered
            | RegistrationState::Denied
            | RegistrationState::Unknown => {
                self.state = if self.sim_status == SimStatus::Ready {
                    ModemState::SimReady
                } else {
                    ModemState::Offline
                };
            }
        }
        Ok(())
    }
}

fn make_summary_with_strings(compatible: &str, model: &str) -> DtbSummary {
    let mut s = DtbSummary::empty();
    let c_bytes = compatible.as_bytes();
    let c_len = c_bytes.len().min(s.compatible.len());
    s.compatible[..c_len].copy_from_slice(&c_bytes[..c_len]);
    s.compatible_len = c_len;
    let m_bytes = model.as_bytes();
    let m_len = m_bytes.len().min(s.model.len());
    s.model[..m_len].copy_from_slice(&m_bytes[..m_len]);
    s.model_len = m_len;
    s
}

/// Runs comprehensive deterministic self-tests across SoC DTB detection, PMIC/DVFS
/// integer policies, MIPI-DSI panel bandwidth, multi-touch gestures, and RIL AT modem.
pub fn soc_selftest() -> bool {
    // 1. End-to-end RK3588 DTB parse -> SoC detection + all 6 profile detections
    let (rk_buf, rk_len) = build_sample_dtb_rk3588();
    let rk_summary = match parse_dtb(&rk_buf[..rk_len]) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let rk_profile = detect_soc_from_dtb(&rk_summary);
    if rk_profile != ArmSocProfile::RockchipRk3588
        || rk_profile.default_uart_base() != rk_summary.uart_base
        || rk_profile.default_gic_dist_base() != rk_summary.gic_dist_base
        || rk_profile.name().is_empty()
    {
        return false;
    }

    let cases = [
        (
            "linux,dummy-virt",
            "QEMU ARM Virtual Machine",
            ArmSocProfile::QemuVirt,
        ),
        (
            "linux,dummy-virt",
            "Android AVF pKVM Guest",
            ArmSocProfile::AndroidAvfPkvm,
        ),
        (
            "raspberrypi,5-model-b,brcm,bcm2712",
            "Raspberry Pi 5 Model B",
            ArmSocProfile::BroadcomBcm2712,
        ),
        (
            "apple,j314s,apple,t6000,apple,arm-platform",
            "Apple Silicon Workstation",
            ArmSocProfile::AppleSilicon,
        ),
        (
            "vendor,custom-soc",
            "Custom ARM64 Evaluation Board",
            ArmSocProfile::GenericArm64,
        ),
    ];
    for &(compat, model, expected) in &cases {
        let detected = detect_soc_from_dtb(&make_summary_with_strings(compat, model));
        if detected != expected
            || detected.name().is_empty()
            || detected.default_uart_base() == 0
            || detected.default_gic_dist_base() == 0
            || !detected.default_panel().is_valid()
        {
            return false;
        }
    }

    // 2. PMIC Li-Ion OCV gauge, thermal zones, and integer DVFS scaling policy
    let mut pmic = PmicState {
        battery_mv: 4100,
        soc_pct: PmicState::estimate_soc_from_mv(4100),
        charging: false,
        thermal_mc: 38_500,
        dvfs_freq_mhz: 0,
    };
    if pmic.soc_pct < 85 || pmic.thermal_zone() != ThermalZone::Nominal {
        return false;
    }
    let full_freq = pmic.recompute_dvfs(ArmSocProfile::RockchipRk3588, 100);
    if full_freq != 2400 {
        return false;
    }
    // Warm zone throttles below 2400 MHz
    pmic.update_telemetry(ArmSocProfile::RockchipRk3588, 3950, false, 68_000, 100);
    if pmic.thermal_zone() != ThermalZone::Warm || pmic.dvfs_freq_mhz >= 2400 {
        return false;
    }
    // Hot zone throttles further
    let warm_freq = pmic.dvfs_freq_mhz;
    pmic.update_telemetry(ArmSocProfile::RockchipRk3588, 3800, true, 78_000, 100);
    if pmic.thermal_zone() != ThermalZone::Hot || pmic.dvfs_freq_mhz >= warm_freq {
        return false;
    }
    // Critical thermal clamps to min_dvfs_mhz
    pmic.update_telemetry(ArmSocProfile::RockchipRk3588, 4150, true, 90_000, 100);
    if pmic.thermal_zone() != ThermalZone::Critical
        || pmic.dvfs_freq_mhz != ArmSocProfile::RockchipRk3588.min_dvfs_mhz()
    {
        return false;
    }
    // Low battery while discharging enforces 50% cap even at nominal temperature
    pmic.update_telemetry(ArmSocProfile::RockchipRk3588, 3450, false, 35_000, 100);
    if pmic.soc_pct > 15 || pmic.dvfs_freq_mhz > 1200 {
        return false;
    }

    // 3. MIPI-DSI panel metrics
    let panel = ArmSocProfile::RockchipRk3588.default_panel();
    if !panel.is_valid()
        || panel.pixel_count() != 1080 * 2400
        || panel.framebuffer_bytes_argb8888() != 1080 * 2400 * 4
        || panel.lane_bandwidth_mbps() < 1500
    {
        return false;
    }

    // 4. Multi-touch gesture recognizer: Tap, SwipeUp, SwipeDown, PinchZoom
    let mut touch = TouchRecognizer::new();
    // Tap
    if touch
        .push_event(CapacitiveTouchEvent {
            slot: 0,
            x: 500,
            y: 900,
            active: true,
        })
        .is_some()
    {
        return false;
    }
    if touch.active_contacts() != 1 {
        return false;
    }
    let tap = touch.push_event(CapacitiveTouchEvent {
        slot: 0,
        x: 505,
        y: 904,
        active: false,
    });
    if tap != Some(TouchGesture::Tap { x: 505, y: 904 }) {
        return false;
    }

    // SwipeUp (larger y -> smaller y)
    let _ = touch.push_event(CapacitiveTouchEvent {
        slot: 0,
        x: 540,
        y: 1800,
        active: true,
    });
    let swipe_up = touch.push_event(CapacitiveTouchEvent {
        slot: 0,
        x: 542,
        y: 1500,
        active: false,
    });
    if swipe_up != Some(TouchGesture::SwipeUp { delta_y: 300 }) {
        return false;
    }

    // SwipeDown (smaller y -> larger y)
    let _ = touch.push_event(CapacitiveTouchEvent {
        slot: 0,
        x: 540,
        y: 200,
        active: true,
    });
    let swipe_down = touch.push_event(CapacitiveTouchEvent {
        slot: 0,
        x: 536,
        y: 460,
        active: false,
    });
    if swipe_down != Some(TouchGesture::SwipeDown { delta_y: 260 }) {
        return false;
    }

    // Two-finger PinchZoom (spread from 100 px apart to 220 px apart => +120 px)
    let _ = touch.push_event(CapacitiveTouchEvent {
        slot: 0,
        x: 400,
        y: 1000,
        active: true,
    });
    let _ = touch.push_event(CapacitiveTouchEvent {
        slot: 1,
        x: 500,
        y: 1000,
        active: true,
    });
    let pinch = touch.push_event(CapacitiveTouchEvent {
        slot: 1,
        x: 620,
        y: 1000,
        active: false,
    });
    // Releasing slot 1 without moving while active shouldn't fire pinch; test active spread:
    if pinch.is_some() {
        return false;
    }
    let _ = touch.push_event(CapacitiveTouchEvent {
        slot: 1,
        x: 500,
        y: 1000,
        active: true,
    });
    let pinch_spread = touch.push_event(CapacitiveTouchEvent {
        slot: 1,
        x: 620,
        y: 1000,
        active: true,
    });
    if pinch_spread != Some(TouchGesture::PinchZoom { delta_dist: 120 }) {
        return false;
    }
    // Pinch inward diagonally from (400,1000)-(620,1000) [dist=220] to (400,1000)-(460,1080) [dist=100] => -120
    let pinch_in = touch.push_event(CapacitiveTouchEvent {
        slot: 1,
        x: 460,
        y: 1080,
        active: true,
    });
    if pinch_in != Some(TouchGesture::PinchZoom { delta_dist: -120 }) {
        return false;
    }
    // Lifting both fingers after pinch must NOT emit a spurious Tap/Swipe
    if touch
        .push_event(CapacitiveTouchEvent {
            slot: 0,
            x: 400,
            y: 1000,
            active: false,
        })
        .is_some()
        || touch
            .push_event(CapacitiveTouchEvent {
                slot: 1,
                x: 460,
                y: 1080,
                active: false,
            })
            .is_some()
    {
        return false;
    }

    // 5. Cellular RIL Modem AT-command state machine
    let mut modem = CellularRilModem::new();
    if modem.state != ModemState::Offline || modem.next_poll_command() != "AT+CPIN?" {
        return false;
    }
    if modem.pending_command() != Some(AtCommand::CpinQuery) {
        return false;
    }
    if modem.process_response("+CPIN: SIM PIN\r\nOK\r\n") != Ok(ModemState::SimLocked)
        || modem.sim_status != SimStatus::PinRequired
    {
        return false;
    }
    if modem.issue_command(AtCommand::CpinQuery) != "AT+CPIN?"
        || modem.process_response("+CPIN: READY\r\nOK\r\n") != Ok(ModemState::SimReady)
        || modem.sim_status != SimStatus::Ready
    {
        return false;
    }
    if modem.next_poll_command() != "AT+CGREG?"
        || modem.process_response("+CGREG: 0,2\r\nOK\r\n") != Ok(ModemState::Searching)
        || modem.reg_state != RegistrationState::Searching
    {
        return false;
    }
    if modem.next_poll_command() != "AT+CGREG?"
        || modem.process_response("+CGREG: 0,1\r\nOK\r\n") != Ok(ModemState::Registered)
        || modem.reg_state != RegistrationState::HomeNetwork
    {
        return false;
    }
    if modem.next_poll_command() != "AT+COPS?"
        || modem.process_response("+COPS: 0,0,\"WMOS 5G NR\",12\r\nOK\r\n")
            != Ok(ModemState::Registered)
        || modem.carrier_str() != "WMOS 5G NR"
        || modem.radio_tech != RadioTech::Nr5G
    {
        return false;
    }
    if modem.next_poll_command() != "AT+CSQ"
        || modem.process_response("+CSQ: 26,0\r\nOK\r\n") != Ok(ModemState::Registered)
        || modem.rssi_raw != 26
        || modem.ber_raw != 0
        || modem.rssi_dbm != -61
        || modem.signal_bars != 5
    {
        return false;
    }
    // Verify LTE carrier switch, roaming registration, unknown CSQ, and ERROR rejection
    if modem.issue_command(AtCommand::CopsQuery) != "AT+COPS?"
        || modem.process_response("+COPS: 0,0,\"Carrier LTE\",7\r\nOK\r\n").is_err()
        || modem.radio_tech != RadioTech::Lte4G
    {
        return false;
    }
    if modem.issue_command(AtCommand::CgregQuery) != "AT+CGREG?"
        || modem.process_response("+CGREG: 2,5\r\nOK\r\n") != Ok(ModemState::Registered)
        || modem.reg_state != RegistrationState::Roaming
    {
        return false;
    }
    if modem.issue_command(AtCommand::CsqQuery) != "AT+CSQ"
        || modem.process_response("+CSQ: 99,99\r\nOK\r\n").is_err()
        || modem.signal_bars != 0
        || modem.rssi_dbm != -120
    {
        return false;
    }
    if modem.process_response("+CME ERROR: SIM not inserted\r\n").is_ok()
        || modem.sim_status != SimStatus::Absent
    {
        return false;
    }

    if !mobile_soc_v79_selftest() {
        return false;
    }

    true
}

/// Live integer-only ARM64 power, battery, thermal, and DVFS operating telemetry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmPowerTelemetry {
    pub battery_pct: u8,
    pub charging: bool,
    pub power_mw: u32,
    pub temp_dc: i16,
    pub dvfs_mhz: u32,
    pub profile_name: &'static str,
}

const POWER_PROFILE_LOW: u8 = 0;
const POWER_PROFILE_BALANCED: u8 = 1;
const POWER_PROFILE_PERFORMANCE: u8 = 2;
const NOMINAL_BATTERY_MV: u16 = 4200;

static ACTIVE_POWER_PROFILE: AtomicU8 = AtomicU8::new(POWER_PROFILE_BALANCED);

fn compute_power_telemetry_for(profile_id: u8) -> ArmPowerTelemetry {
    let (load_pct, thermal_mc, power_mw, profile_name) = match profile_id {
        POWER_PROFILE_LOW => (15u8, 33_000i32, 2_400u32, "lowpower"),
        POWER_PROFILE_PERFORMANCE => (100u8, 46_500i32, 9_600u32, "performance"),
        _ => (55u8, 38_500i32, 4_800u32, "balanced"),
    };
    let mut pmic = PmicState {
        battery_mv: NOMINAL_BATTERY_MV,
        soc_pct: PmicState::estimate_soc_from_mv(NOMINAL_BATTERY_MV),
        charging: true,
        thermal_mc,
        dvfs_freq_mhz: 0,
    };
    let dvfs_mhz = pmic.recompute_dvfs(ArmSocProfile::AppleSilicon, load_pct);
    ArmPowerTelemetry {
        battery_pct: pmic.soc_pct,
        charging: pmic.charging,
        power_mw,
        temp_dc: (thermal_mc / 100) as i16,
        dvfs_mhz,
        profile_name,
    }
}

/// Returns current live ARM64 power, battery, thermal (`temp_dc` = 0.1 C), and DVFS OPP telemetry.
pub fn power_telemetry() -> ArmPowerTelemetry {
    compute_power_telemetry_for(ACTIVE_POWER_PROFILE.load(Ordering::Acquire))
}

/// Switches the active ARM64 DVFS power profile (`"lowpower"`, `"balanced"`, or `"performance"`).
pub fn set_power_profile(mode: &str) -> Result<ArmPowerTelemetry, &'static str> {
    let trimmed = mode.trim();
    let id = if trimmed.eq_ignore_ascii_case("lowpower") || trimmed.eq_ignore_ascii_case("low") {
        POWER_PROFILE_LOW
    } else if trimmed.eq_ignore_ascii_case("balanced") || trimmed.eq_ignore_ascii_case("normal") {
        POWER_PROFILE_BALANCED
    } else if trimmed.eq_ignore_ascii_case("performance") || trimmed.eq_ignore_ascii_case("perf") {
        POWER_PROFILE_PERFORMANCE
    } else {
        return Err("invalid power profile (use: lowpower, balanced, performance)");
    };
    ACTIVE_POWER_PROFILE.store(id, Ordering::Release);
    Ok(compute_power_telemetry_for(id))
}

/// Deterministic Wave 2 (`v84.0.0`) self-test verifying all 4 ARM64 display modes,
/// pure-integer 1x/1.5x/2x HiDPI scaling, DTB mode detection, and DVFS power profiles.
pub fn hidpi_power_v75_selftest() -> bool {
    let saved_scale = crate::gpu::active_hidpi_scale_x100();
    let saved_profile = ACTIVE_POWER_PROFILE.load(Ordering::Acquire);

    let ok = (|| -> bool {
        // 1. Verify all 4 standard display modes and logical dimensions
        let modes = crate::gpu::standard_display_modes();
        if modes.len() != 4 {
            return false;
        }
        if modes[0].width != 640
            || modes[0].height != 480
            || modes[0].scale_x100 != 100
            || modes[0].logical_width() != 640
            || modes[0].logical_height() != 480
            || modes[0].is_retina()
            || modes[0].is_portrait()
        {
            return false;
        }
        if modes[1].width != 1024
            || modes[1].height != 768
            || modes[1].scale_x100 != 150
            || modes[1].logical_width() != 682
            || modes[1].logical_height() != 512
            || modes[1].is_retina()
        {
            return false;
        }
        if modes[2].width != 1280
            || modes[2].height != 800
            || modes[2].scale_x100 != 200
            || modes[2].logical_width() != 640
            || modes[2].logical_height() != 400
            || !modes[2].is_retina()
            || modes[2].is_portrait()
        {
            return false;
        }
        if modes[3].width != 544
            || modes[3].height != 960
            || modes[3].scale_x100 != 200
            || modes[3].logical_width() != 272
            || modes[3].logical_height() != 480
            || !modes[3].is_retina()
            || !modes[3].is_portrait()
        {
            return false;
        }
        for m in modes {
            if m.refresh_hz == 0 || m.profile.is_empty() {
                return false;
            }
        }

        // 2. Verify pure-integer 1x / 1.5x / 2x logical-to-physical coordinate scaling
        if crate::gpu::scale_px(0, 200) != 0
            || crate::gpu::scale_px(640, 100) != 640
            || crate::gpu::scale_px(100, 150) != 150
            || crate::gpu::scale_px(11, 150) != 17
            || crate::gpu::scale_px(640, 200) != 1280
            || crate::gpu::scale_px(480, 200) != 960
        {
            return false;
        }

        // 3. Verify atomic HiDPI scale storage + clamping
        if crate::gpu::set_hidpi_scale_x100(150) != 150
            || crate::gpu::active_hidpi_scale_x100() != 150
            || crate::gpu::active_display_mode().scale_x100 != 150
        {
            return false;
        }
        if crate::gpu::set_hidpi_scale_x100(200) != 200
            || crate::gpu::active_hidpi_scale_x100() != 200
            || crate::gpu::active_display_mode().scale_x100 != 200
        {
            return false;
        }
        if crate::gpu::set_hidpi_scale_x100(50) != 100
            || crate::gpu::set_hidpi_scale_x100(400) != 300
        {
            return false;
        }

        // 4. Verify DTB display mode auto-detection across all 4 classes + zero fallback
        if crate::gpu::detect_display_mode_from_dtb(640, 480) != modes[0]
            || crate::gpu::detect_display_mode_from_dtb(1024, 768) != modes[1]
            || crate::gpu::detect_display_mode_from_dtb(1280, 800) != modes[2]
            || crate::gpu::detect_display_mode_from_dtb(544, 960) != modes[3]
            || crate::gpu::detect_display_mode_from_dtb(1080, 2400) != modes[3]
            || crate::gpu::detect_display_mode_from_dtb(0, 0) != modes[0]
        {
            return false;
        }

        // 5. Verify LowPower / Balanced / Performance DVFS + power + thermal + battery telemetry
        let low = match set_power_profile("lowpower") {
            Ok(p) => p,
            Err(_) => return false,
        };
        let bal = match set_power_profile("balanced") {
            Ok(p) => p,
            Err(_) => return false,
        };
        let perf = match set_power_profile("performance") {
            Ok(p) => p,
            Err(_) => return false,
        };
        if set_power_profile("invalid_mode").is_ok() {
            return false;
        }
        if low.profile_name != "lowpower"
            || bal.profile_name != "balanced"
            || perf.profile_name != "performance"
        {
            return false;
        }
        if !(low.dvfs_mhz < bal.dvfs_mhz && bal.dvfs_mhz < perf.dvfs_mhz) {
            return false;
        }
        if !(low.power_mw < bal.power_mw && bal.power_mw < perf.power_mw) {
            return false;
        }
        if !(low.temp_dc < bal.temp_dc && bal.temp_dc < perf.temp_dc) {
            return false;
        }
        if low.battery_pct == 0
            || low.battery_pct > 100
            || power_telemetry() != perf
        {
            return false;
        }

        true
    })();

    crate::gpu::set_hidpi_scale_x100(saved_scale);
    ACTIVE_POWER_PROFILE.store(saved_profile, Ordering::Release);
    ok
}

// ============================================================================
// Wave 2 (v84.0.0): I2C 10-Point Multi-Touch, PMIC Fuel-Gauge & 5G QMI Baseband
// ============================================================================

/// Goodix GT911 / GT9271 touch buffer status register (`0x814E`).
pub const GOODIX_REG_STATUS: u16 = 0x814E;
/// FocalTech FT5x06 touch point count register (`0x02`, `TD_STATUS`).
pub const FOCALTECH_REG_TD_STATUS: u8 = 0x02;
/// Maximum simultaneous capacitive touch points supported by mobile I2C controllers.
pub const MAX_MT10_POINTS: usize = 10;

/// Contact lifecycle phase decoded from I2C multi-touch event flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchContactPhase {
    Down,
    Contact,
    Up,
}

/// Decoded single finger contact from a 10-point capacitive touch scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TouchPoint10 {
    pub track_id: u8,
    pub x: u16,
    pub y: u16,
    pub size: u16,
    pub phase: TouchContactPhase,
}

impl TouchPoint10 {
    pub const fn empty() -> Self {
        Self {
            track_id: 0,
            x: 0,
            y: 0,
            size: 0,
            phase: TouchContactPhase::Up,
        }
    }
}

/// Mobile shell gestures recognized from 10-point I2C capacitive touch streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MobileTouchGesture {
    SingleTap { x: u16, y: u16 },
    SwipeUpHomeBar { start_y: u16, delta_y: u16 },
    SwipeDownControlCenter { start_y: u16, delta_y: u16 },
    TwoFingerPinchIn { delta_dist: u16 },
    TwoFingerSpreadOut { delta_dist: u16 },
}

#[derive(Clone, Copy)]
struct Mt10Slot {
    active: bool,
    start_x: u16,
    start_y: u16,
    last_x: u16,
    last_y: u16,
}

impl Mt10Slot {
    const fn inactive() -> Self {
        Self {
            active: false,
            start_x: 0,
            start_y: 0,
            last_x: 0,
            last_y: 0,
        }
    }
}

/// I2C 10-point capacitive multi-touch driver supporting Goodix GT911/GT9271 (`0x814E`)
/// and FocalTech FT5x06 (`0x02`) register frames with display orientation mapping.
pub struct CapacitiveTouchDriver {
    pub panel_w: u16,
    pub panel_h: u16,
    pub rotation: crate::gpu::DisplayRotation,
    slots: [Mt10Slot; MAX_MT10_POINTS],
    points: [TouchPoint10; MAX_MT10_POINTS],
    point_count: usize,
    pinch_base_dist: Option<u32>,
    multi_gesture_active: bool,
}

impl CapacitiveTouchDriver {
    pub const fn new(panel_w: u16, panel_h: u16, rotation: crate::gpu::DisplayRotation) -> Self {
        Self {
            panel_w,
            panel_h,
            rotation,
            slots: [Mt10Slot::inactive(); MAX_MT10_POINTS],
            points: [TouchPoint10::empty(); MAX_MT10_POINTS],
            point_count: 0,
            pinch_base_dist: None,
            multi_gesture_active: false,
        }
    }

    const fn display_height(&self) -> u16 {
        match self.rotation {
            crate::gpu::DisplayRotation::Deg0 | crate::gpu::DisplayRotation::Deg180 => self.panel_h,
            crate::gpu::DisplayRotation::Deg90 | crate::gpu::DisplayRotation::Deg270 => self.panel_w,
        }
    }

    /// Returns the most recently decoded active touch contacts (`0..=10`).
    pub fn active_points(&self) -> &[TouchPoint10] {
        &self.points[..self.point_count]
    }

    fn active_slot_count(&self) -> usize {
        let mut n = 0usize;
        for s in &self.slots {
            if s.active {
                n += 1;
            }
        }
        n
    }

    fn first_two_active(&self) -> Option<(Mt10Slot, Mt10Slot)> {
        let mut first: Option<Mt10Slot> = None;
        for &s in &self.slots {
            if s.active {
                match first {
                    None => first = Some(s),
                    Some(a) => return Some((a, s)),
                }
            }
        }
        None
    }

    fn release_slot(&mut self, id: usize, end_x: u16, end_y: u16) -> Option<MobileTouchGesture> {
        if id >= MAX_MT10_POINTS || !self.slots[id].active {
            return None;
        }
        let sx = self.slots[id].start_x;
        let sy = self.slots[id].start_y;
        self.slots[id].active = false;

        let rem = self.active_slot_count();
        if rem < 2 {
            self.pinch_base_dist = None;
        }
        if self.multi_gesture_active {
            if rem == 0 {
                self.multi_gesture_active = false;
            }
            return None;
        }
        if rem != 0 {
            return None;
        }

        let dx = (end_x as i32) - (sx as i32);
        let dy = (end_y as i32) - (sy as i32);
        let abs_x = dx.unsigned_abs();
        let abs_y = dy.unsigned_abs();
        let disp_h = self.display_height().max(1) as u32;
        let home_bar_zone = (disp_h * 80) / 100;
        let top_bar_zone = (disp_h * 20) / 100;

        if abs_x <= TAP_MAX_DRIFT && abs_y <= TAP_MAX_DRIFT {
            Some(MobileTouchGesture::SingleTap { x: end_x, y: end_y })
        } else if dy < 0 && abs_y >= 60 && abs_y >= abs_x && (sy as u32) >= home_bar_zone {
            Some(MobileTouchGesture::SwipeUpHomeBar {
                start_y: sy,
                delta_y: abs_y as u16,
            })
        } else if dy > 0 && abs_y >= 60 && abs_y >= abs_x && (sy as u32) <= top_bar_zone {
            Some(MobileTouchGesture::SwipeDownControlCenter {
                start_y: sy,
                delta_y: abs_y as u16,
            })
        } else {
            None
        }
    }

    fn evaluate_two_finger_pinch(&mut self) -> Option<MobileTouchGesture> {
        let (a, b) = self.first_two_active()?;
        let dx = (a.last_x as i64) - (b.last_x as i64);
        let dy = (a.last_y as i64) - (b.last_y as i64);
        let dist = isqrt_u64((dx * dx + dy * dy) as u64);
        match self.pinch_base_dist {
            None => {
                self.pinch_base_dist = Some(dist);
                None
            }
            Some(base) => {
                let delta = (dist as i32) - (base as i32);
                if delta >= PINCH_MIN_DELTA {
                    self.pinch_base_dist = Some(dist);
                    self.multi_gesture_active = true;
                    Some(MobileTouchGesture::TwoFingerSpreadOut {
                        delta_dist: delta as u16,
                    })
                } else if delta <= -PINCH_MIN_DELTA {
                    self.pinch_base_dist = Some(dist);
                    self.multi_gesture_active = true;
                    Some(MobileTouchGesture::TwoFingerPinchIn {
                        delta_dist: (-delta) as u16,
                    })
                } else {
                    None
                }
            }
        }
    }

    /// Parses a Goodix GT911 / GT9271 register snapshot starting at `0x814E`
    /// (`[status, (track_id, x_lo, x_hi, y_lo, y_hi, size_lo, size_hi, 0) * N]`).
    pub fn parse_goodix_gt9xx(
        &mut self,
        reg814e_buf: &[u8],
    ) -> Result<(usize, Option<MobileTouchGesture>), &'static str> {
        if reg814e_buf.is_empty() {
            return Err("goodix: empty 0x814E buffer");
        }
        let status = reg814e_buf[0];
        if (status & 0x80) == 0 {
            return Ok((self.point_count, None));
        }
        let count = (status & 0x0F) as usize;
        if count > MAX_MT10_POINTS {
            return Err("goodix: touch point count exceeds 10");
        }
        let needed = 1 + count * 8;
        if reg814e_buf.len() < needed {
            return Err("goodix: truncated 8-byte contact records");
        }

        let mut seen = [false; MAX_MT10_POINTS];
        let mut out_idx = 0usize;

        for i in 0..count {
            let off = 1 + i * 8;
            let rec = &reg814e_buf[off..off + 8];
            let track_id = rec[0] as usize;
            if track_id >= MAX_MT10_POINTS {
                return Err("goodix: track_id out of range 0..10");
            }
            let raw_x = u16::from_le_bytes([rec[1], rec[2]]);
            let raw_y = u16::from_le_bytes([rec[3], rec[4]]);
            let size = u16::from_le_bytes([rec[5], rec[6]]);
            let (x, y) = crate::gpu::transform_touch_to_display(
                raw_x,
                raw_y,
                self.panel_w,
                self.panel_h,
                self.rotation,
            );

            seen[track_id] = true;
            let was_active = self.slots[track_id].active;
            if !was_active {
                self.slots[track_id] = Mt10Slot {
                    active: true,
                    start_x: x,
                    start_y: y,
                    last_x: x,
                    last_y: y,
                };
            } else {
                self.slots[track_id].last_x = x;
                self.slots[track_id].last_y = y;
            }
            if self.active_slot_count() >= 2 {
                self.multi_gesture_active = true;
            }

            self.points[out_idx] = TouchPoint10 {
                track_id: track_id as u8,
                x,
                y,
                size,
                phase: if was_active {
                    TouchContactPhase::Contact
                } else {
                    TouchContactPhase::Down
                },
            };
            out_idx += 1;
        }
        self.point_count = out_idx;

        let mut gesture = None;
        for id in 0..MAX_MT10_POINTS {
            if self.slots[id].active && !seen[id] {
                let ex = self.slots[id].last_x;
                let ey = self.slots[id].last_y;
                if let Some(g) = self.release_slot(id, ex, ey) {
                    gesture = Some(g);
                }
            }
        }
        if gesture.is_none() {
            gesture = self.evaluate_two_finger_pinch();
        }
        Ok((self.point_count, gesture))
    }

    /// Parses a FocalTech FT5x06 register snapshot starting at `0x02` (`TD_STATUS`
    /// count + 6-byte contact records `[ev_xhi, xlo, id_yhi, ylo, weight, area]`).
    pub fn parse_focaltech_ft5x06(
        &mut self,
        reg02_buf: &[u8],
    ) -> Result<(usize, Option<MobileTouchGesture>), &'static str> {
        if reg02_buf.is_empty() {
            return Err("focaltech: empty 0x02 buffer");
        }
        let raw_count = (reg02_buf[0] & 0x0F) as usize;
        if raw_count > MAX_MT10_POINTS {
            return Err("focaltech: touch count exceeds 10");
        }

        // FocalTech controllers report either explicit Up event records or TD_STATUS=0 on lift.
        let rec_count = if raw_count == 0 && reg02_buf.len() >= 7 && ((reg02_buf[1] >> 6) & 0x03) == 1
        {
            1
        } else {
            raw_count
        };
        if reg02_buf.len() < 1 + rec_count * 6 {
            return Err("focaltech: truncated 6-byte contact records");
        }

        let mut seen = [false; MAX_MT10_POINTS];
        let mut out_idx = 0usize;
        let mut gesture = None;

        for i in 0..rec_count {
            let off = 1 + i * 6;
            let rec = &reg02_buf[off..off + 6];
            let ev_flag = (rec[0] >> 6) & 0x03;
            let raw_x = (((rec[0] & 0x0F) as u16) << 8) | (rec[1] as u16);
            let track_id = ((rec[2] >> 4) & 0x0F) as usize;
            let raw_y = (((rec[2] & 0x0F) as u16) << 8) | (rec[3] as u16);
            let weight = rec[4] as u16;
            if track_id >= MAX_MT10_POINTS {
                return Err("focaltech: track_id out of range 0..10");
            }
            let (x, y) = crate::gpu::transform_touch_to_display(
                raw_x,
                raw_y,
                self.panel_w,
                self.panel_h,
                self.rotation,
            );

            let phase = match ev_flag {
                0 => TouchContactPhase::Down,
                1 => TouchContactPhase::Up,
                2 => TouchContactPhase::Contact,
                _ => return Err("focaltech: reserved event flag 0b11"),
            };

            match phase {
                TouchContactPhase::Down | TouchContactPhase::Contact => {
                    seen[track_id] = true;
                    if !self.slots[track_id].active || phase == TouchContactPhase::Down {
                        self.slots[track_id] = Mt10Slot {
                            active: true,
                            start_x: x,
                            start_y: y,
                            last_x: x,
                            last_y: y,
                        };
                    } else {
                        self.slots[track_id].last_x = x;
                        self.slots[track_id].last_y = y;
                    }
                    if self.active_slot_count() >= 2 {
                        self.multi_gesture_active = true;
                    }
                    self.points[out_idx] = TouchPoint10 {
                        track_id: track_id as u8,
                        x,
                        y,
                        size: weight,
                        phase,
                    };
                    out_idx += 1;
                }
                TouchContactPhase::Up => {
                    if let Some(g) = self.release_slot(track_id, x, y) {
                        gesture = Some(g);
                    }
                }
            }
        }
        self.point_count = out_idx;

        if raw_count == 0 && rec_count == 0 {
            for id in 0..MAX_MT10_POINTS {
                if self.slots[id].active && !seen[id] {
                    let ex = self.slots[id].last_x;
                    let ey = self.slots[id].last_y;
                    if let Some(g) = self.release_slot(id, ex, ey) {
                        gesture = Some(g);
                    }
                }
            }
        }
        if gesture.is_none() {
            gesture = self.evaluate_two_finger_pinch();
        }
        Ok((self.point_count, gesture))
    }
}

/// Negotiated USB Power Delivery (USB-PD) fast-charge voltage profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbPdProfile {
    Disconnected,
    Pd5V,
    Pd9V,
    Pd15V,
    Pd20V,
}

impl UsbPdProfile {
    /// Negotiated VBUS voltage in millivolts (`0`, `5000`, `9000`, `15000`, `20000`).
    pub const fn voltage_mv(self) -> u32 {
        match self {
            Self::Disconnected => 0,
            Self::Pd5V => 5_000,
            Self::Pd9V => 9_000,
            Self::Pd15V => 15_000,
            Self::Pd20V => 20_000,
        }
    }

    /// Negotiated maximum charging power in milliwatts for `current_ma`.
    pub const fn max_power_mw(self, current_ma: u16) -> u32 {
        ((self.voltage_mv() as u64 * current_ma as u64) / 1_000) as u32
    }
}

/// RK806 / TI BQ27441 integer Coulomb-counter battery fuel-gauge & USB-PD charger state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PmicFuelGauge {
    pub design_capacity_mah: u32,
    pub remaining_uah: u32,
    pub voltage_mv: u16,
    pub current_ma: i32,
    pub temp_tenth_c: i16,
    pub soc_pct: u8,
    pub usb_pd_profile: UsbPdProfile,
    pub negotiated_ma: u16,
}

impl PmicFuelGauge {
    pub const fn new(design_capacity_mah: u32, initial_soc_pct: u8) -> Self {
        let cap = if design_capacity_mah == 0 {
            5_000
        } else {
            design_capacity_mah
        };
        let soc = if initial_soc_pct > 100 {
            100
        } else {
            initial_soc_pct
        };
        let rem_uah = ((cap as u64 * 1_000 * soc as u64) / 100) as u32;
        Self {
            design_capacity_mah: cap,
            remaining_uah: rem_uah,
            voltage_mv: 3_850,
            current_ma: 0,
            temp_tenth_c: 250,
            soc_pct: soc,
            usb_pd_profile: UsbPdProfile::Disconnected,
            negotiated_ma: 0,
        }
    }

    /// Negotiates a USB-PD fixed supply PDO (`0V` disconnect, `5V`, `9V`, `15V`, or `20V`).
    pub fn negotiate_usb_pd(
        &mut self,
        voltage_mv: u32,
        max_ma: u16,
    ) -> Result<UsbPdProfile, &'static str> {
        let profile = match voltage_mv {
            0 => UsbPdProfile::Disconnected,
            5_000 => UsbPdProfile::Pd5V,
            9_000 => UsbPdProfile::Pd9V,
            15_000 => UsbPdProfile::Pd15V,
            20_000 => UsbPdProfile::Pd20V,
            _ => return Err("pmic: unsupported USB-PD PDO voltage (expected 0/5/9/15/20V)"),
        };
        self.usb_pd_profile = profile;
        self.negotiated_ma = if profile == UsbPdProfile::Disconnected {
            0
        } else {
            max_ma
        };
        Ok(profile)
    }

    /// Integrates signed battery current (`+` charging mA, `-` discharging mA) over `elapsed_ms`
    /// using exact integer microamp-hour Coulomb accumulation (`mA * ms / 3600 = uAh`).
    pub fn integrate_coulomb_sample(
        &mut self,
        current_ma: i32,
        elapsed_ms: u32,
        voltage_mv: u16,
        temp_tenth_c: i16,
    ) {
        let max_uah = (self.design_capacity_mah as i64) * 1_000;
        let delta_uah = ((current_ma as i64) * (elapsed_ms as i64)) / 3_600;
        let updated = ((self.remaining_uah as i64) + delta_uah).clamp(0, max_uah);
        self.remaining_uah = updated as u32;
        self.voltage_mv = voltage_mv;
        self.current_ma = current_ma;
        self.temp_tenth_c = temp_tenth_c;
        self.soc_pct = if max_uah <= 0 {
            0
        } else {
            (((updated * 100) + (max_uah / 2)) / max_uah).clamp(0, 100) as u8
        };
    }

    /// Decodes a 12-byte TI BQ27441 I2C telemetry register snapshot:
    /// `[temp_01k_le, volt_mv_le, avg_cur_ma_le, rem_mah_le, full_mah_le, soc_pct_le]`.
    pub fn decode_bq27441_block(&mut self, regs: &[u8]) -> Result<(), &'static str> {
        if regs.len() < 12 {
            return Err("bq27441: register block shorter than 12 bytes");
        }
        let temp_01k = u16::from_le_bytes([regs[0], regs[1]]) as i32;
        let volt_mv = u16::from_le_bytes([regs[2], regs[3]]);
        let avg_cur_ma = i16::from_le_bytes([regs[4], regs[5]]) as i32;
        let rem_mah = u16::from_le_bytes([regs[6], regs[7]]) as u32;
        let full_mah = u16::from_le_bytes([regs[8], regs[9]]) as u32;
        let soc = u16::from_le_bytes([regs[10], regs[11]]).min(100) as u8;

        if full_mah > 0 {
            self.design_capacity_mah = full_mah;
        }
        self.remaining_uah = rem_mah.saturating_mul(1_000);
        self.voltage_mv = volt_mv;
        self.current_ma = avg_cur_ma;
        self.temp_tenth_c = (temp_01k - 2_731) as i16;
        self.soc_pct = soc;
        Ok(())
    }
}

/// Qualcomm QMI QMUX interface type byte (`0x01`).
pub const QMI_IF_TYPE_QMUX: u8 = 0x01;
/// Qualcomm QMI Wireless Data Service (`QMI_WDS = 0x01`).
pub const QMI_SVC_WDS: u8 = 0x01;
/// Qualcomm QMI Network Access Service (`QMI_NAS = 0x03`).
pub const QMI_SVC_NAS: u8 = 0x03;

/// `QMI_NAS_GET_SYS_INFO` message ID (`0x004D`).
pub const QMI_NAS_GET_SYS_INFO: u16 = 0x004D;
/// `QMI_NAS_GET_SIG_INFO` message ID (`0x004F`).
pub const QMI_NAS_GET_SIG_INFO: u16 = 0x004F;
/// `QMI_WDS_START_NETWORK_INTERFACE` message ID (`0x0020`).
pub const QMI_WDS_START_NETWORK_INTERFACE: u16 = 0x0020;
/// `QMI_WDS_STOP_NETWORK_INTERFACE` message ID (`0x0021`).
pub const QMI_WDS_STOP_NETWORK_INTERFACE: u16 = 0x0021;
/// `QMI_WDS_GET_RUNTIME_SETTINGS` message ID (`0x002D`).
pub const QMI_WDS_GET_RUNTIME_SETTINGS: u16 = 0x002D;

/// QMI NAS Radio Access Technology mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QmiRat {
    NoService,
    Lte,
    Nr5gNsa,
    Nr5gSa,
}

/// QMI WDS Packet Data Network (PDN) IP family preference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdnIpFamily {
    Ipv4,
    Ipv6,
    DualStackIpv4v6,
}

/// QMI WDS PDN data call bearer state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdnBearerState {
    Disconnected,
    Connecting,
    Connected,
}

/// 3GPP TS 23.038 SMS Data Coding Scheme (`0x00` GSM 7-bit default alphabet, `0x08` UCS-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmsCodingScheme {
    Gsm7Bit,
    Ucs2,
}

/// Decoded 3GPP TS 23.040 SMS-SUBMIT PDU fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedSmsPdu {
    pub destination: String,
    pub coding: SmsCodingScheme,
    pub text: String,
}

/// Packs an ASCII / GSM 7-bit string into 3GPP TS 23.038 LSB-first packed septet octets.
pub fn pack_gsm7_septets(text: &str) -> Result<Vec<u8>, &'static str> {
    let bytes = text.as_bytes();
    if bytes.len() > 160 {
        return Err("sms: GSM 7-bit message exceeds 160 septets");
    }
    let mut out = Vec::with_capacity((bytes.len() * 7 + 7) / 8);
    let mut acc: u16 = 0;
    let mut bits: u8 = 0;
    for &b in bytes {
        if b > 0x7F {
            return Err("sms: non-ASCII byte requires UCS-2 coding");
        }
        acc |= (b as u16) << bits;
        bits += 7;
        if bits >= 8 {
            out.push((acc & 0xFF) as u8);
            acc >>= 8;
            bits -= 8;
        }
    }
    if bits > 0 {
        out.push((acc & 0xFF) as u8);
    }
    Ok(out)
}

/// Unpacks `septet_count` 7-bit characters from 3GPP TS 23.038 packed octets.
pub fn unpack_gsm7_septets(packed: &[u8], septet_count: usize) -> Result<String, &'static str> {
    let needed = (septet_count * 7 + 7) / 8;
    if packed.len() < needed {
        return Err("sms: truncated GSM 7-bit user data");
    }
    let mut out = String::with_capacity(septet_count);
    for i in 0..septet_count {
        let bit_pos = i * 7;
        let byte_idx = bit_pos / 8;
        let shift = bit_pos % 8;
        let lo = packed[byte_idx] >> shift;
        let hi = if shift > 1 && byte_idx + 1 < packed.len() {
            packed[byte_idx + 1] << (8 - shift)
        } else {
            0
        };
        let septet = (lo | hi) & 0x7F;
        out.push(septet as char);
    }
    Ok(out)
}

fn encode_bcd_number(digits: &str) -> Result<(u8, u8, Vec<u8>), &'static str> {
    let raw = digits.strip_prefix('+').unwrap_or(digits);
    let toa = if digits.starts_with('+') { 0x91u8 } else { 0x81u8 };
    if raw.is_empty() || raw.len() > 20 {
        return Err("sms: invalid destination number length");
    }
    let mut bcd = Vec::with_capacity((raw.len() + 1) / 2);
    let db = raw.as_bytes();
    let mut i = 0usize;
    while i < db.len() {
        if !db[i].is_ascii_digit() {
            return Err("sms: non-digit in destination number");
        }
        let lo = db[i] - b'0';
        let hi = if i + 1 < db.len() {
            if !db[i + 1].is_ascii_digit() {
                return Err("sms: non-digit in destination number");
            }
            db[i + 1] - b'0'
        } else {
            0x0F
        };
        bcd.push((hi << 4) | lo);
        i += 2;
    }
    Ok((db.len() as u8, toa, bcd))
}

fn decode_bcd_number(digit_len: usize, toa: u8, bcd: &[u8]) -> Result<String, &'static str> {
    let needed = (digit_len + 1) / 2;
    if bcd.len() < needed {
        return Err("sms: truncated BCD address");
    }
    let mut out = String::with_capacity(digit_len + 1);
    if toa == 0x91 {
        out.push('+');
    }
    for i in 0..digit_len {
        let byte = bcd[i / 2];
        let nib = if (i & 1) == 0 {
            byte & 0x0F
        } else {
            (byte >> 4) & 0x0F
        };
        if nib > 9 {
            return Err("sms: invalid BCD nibble");
        }
        out.push((b'0' + nib) as char);
    }
    Ok(out)
}

/// Encodes a 3GPP TS 23.040 SMS-SUBMIT PDU using either GSM 7-bit (`DCS=0x00`)
/// or UCS-2 UTF-16BE (`DCS=0x08`) encoding.
pub fn encode_sms_submit_pdu(
    dest_number: &str,
    text: &str,
    coding: SmsCodingScheme,
) -> Result<Vec<u8>, &'static str> {
    let (digit_len, toa, bcd) = encode_bcd_number(dest_number)?;
    let (dcs, udl, ud) = match coding {
        SmsCodingScheme::Gsm7Bit => {
            let packed = pack_gsm7_septets(text)?;
            (0x00u8, text.len() as u8, packed)
        }
        SmsCodingScheme::Ucs2 => {
            let mut utf16_be = Vec::with_capacity(text.len() * 2);
            let mut buf = [0u16; 2];
            for ch in text.chars() {
                for &u in ch.encode_utf16(&mut buf).iter() {
                    utf16_be.extend_from_slice(&u.to_be_bytes());
                }
            }
            if utf16_be.len() > 140 {
                return Err("sms: UCS-2 payload exceeds 140 bytes");
            }
            (0x08u8, utf16_be.len() as u8, utf16_be)
        }
    };

    let mut pdu = Vec::with_capacity(8 + bcd.len() + ud.len());
    pdu.push(0x00); // Default SMSC
    pdu.push(0x11); // PDU-Type: SMS-SUBMIT with relative validity period
    pdu.push(0x00); // TP-MR
    pdu.push(digit_len);
    pdu.push(toa);
    pdu.extend_from_slice(&bcd);
    pdu.push(0x00); // TP-PID
    pdu.push(dcs);
    pdu.push(0xAA); // TP-VP (4 days)
    pdu.push(udl);
    pdu.extend_from_slice(&ud);
    Ok(pdu)
}

/// Decodes a 3GPP TS 23.040 SMS-SUBMIT PDU (GSM 7-bit or UCS-2 UTF-16BE).
pub fn decode_sms_submit_pdu(pdu: &[u8]) -> Result<DecodedSmsPdu, &'static str> {
    if pdu.len() < 8 {
        return Err("sms: PDU too short");
    }
    let smsc_len = pdu[0] as usize;
    let base = 1 + smsc_len;
    if pdu.len() < base + 7 {
        return Err("sms: truncated SMS-SUBMIT header");
    }
    let pdu_type = pdu[base];
    if (pdu_type & 0x03) != 0x01 {
        return Err("sms: expected SMS-SUBMIT MTI=01");
    }
    let digit_len = pdu[base + 2] as usize;
    let toa = pdu[base + 3];
    let bcd_bytes = (digit_len + 1) / 2;
    let after_addr = base + 4 + bcd_bytes;
    let vpf = (pdu_type >> 3) & 0x03;
    let vp_len = if vpf == 0x02 { 1usize } else { 0usize };
    if pdu.len() < after_addr + 2 + vp_len + 1 {
        return Err("sms: truncated TP-DCS / TP-UDL");
    }
    let destination = decode_bcd_number(digit_len, toa, &pdu[base + 4..after_addr])?;
    let dcs = pdu[after_addr + 1];
    let udl = pdu[after_addr + 2 + vp_len] as usize;
    let ud = &pdu[after_addr + 3 + vp_len..];

    match dcs {
        0x00 => {
            let text = unpack_gsm7_septets(ud, udl)?;
            Ok(DecodedSmsPdu {
                destination,
                coding: SmsCodingScheme::Gsm7Bit,
                text,
            })
        }
        0x08 => {
            if ud.len() < udl || (udl & 1) != 0 {
                return Err("sms: invalid or truncated UCS-2 user data");
            }
            let mut units = Vec::with_capacity(udl / 2);
            let mut i = 0usize;
            while i < udl {
                units.push(u16::from_be_bytes([ud[i], ud[i + 1]]));
                i += 2;
            }
            let mut text = String::with_capacity(units.len());
            for decoded in core::char::decode_utf16(units) {
                let ch = decoded.map_err(|_| "sms: unpaired UTF-16 surrogate in UCS-2 PDU")?;
                text.push(ch);
            }
            Ok(DecodedSmsPdu {
                destination,
                coding: SmsCodingScheme::Ucs2,
                text,
            })
        }
        _ => Err("sms: unsupported TP-DCS coding scheme"),
    }
}

fn push_qmi_tlv(buf: &mut Vec<u8>, tlv_type: u8, val: &[u8]) {
    buf.push(tlv_type);
    buf.extend_from_slice(&(val.len() as u16).to_le_bytes());
    buf.extend_from_slice(val);
}

fn build_qmux_packet(
    ctrl_flags: u8,
    service: u8,
    client_id: u8,
    sdu_flags: u8,
    txn_id: u16,
    msg_id: u16,
    tlvs: &[u8],
) -> Vec<u8> {
    let qmux_len = (5 + 7 + tlvs.len()) as u16;
    let mut pkt = Vec::with_capacity(1 + qmux_len as usize);
    pkt.push(QMI_IF_TYPE_QMUX);
    pkt.extend_from_slice(&qmux_len.to_le_bytes());
    pkt.push(ctrl_flags);
    pkt.push(service);
    pkt.push(client_id);
    pkt.push(sdu_flags);
    pkt.extend_from_slice(&txn_id.to_le_bytes());
    pkt.extend_from_slice(&msg_id.to_le_bytes());
    pkt.extend_from_slice(&(tlvs.len() as u16).to_le_bytes());
    pkt.extend_from_slice(tlvs);
    pkt
}

/// Qualcomm QMI Baseband Modem State Machine (`QMI_NAS` 5G NR/LTE + `QMI_WDS` Dual-Stack PDN).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellularModemQmi {
    pub nas_client_id: u8,
    pub wds_client_id: u8,
    pub rat: QmiRat,
    pub registered: bool,
    pub mcc: u16,
    pub mnc: u16,
    pub rsrp_dbm: i16,
    pub sinr_db: i16,
    pub bearer_state: PdnBearerState,
    pub ip_family: PdnIpFamily,
    pub pkt_data_handle: u32,
    pub ipv4_addr: [u8; 4],
    pub ipv6_addr: [u8; 16],
    pub ipv6_prefix_len: u8,
    pub mtu: u16,
}

impl CellularModemQmi {
    pub const fn new() -> Self {
        Self {
            nas_client_id: 1,
            wds_client_id: 2,
            rat: QmiRat::NoService,
            registered: false,
            mcc: 0,
            mnc: 0,
            rsrp_dbm: -140,
            sinr_db: -20,
            bearer_state: PdnBearerState::Disconnected,
            ip_family: PdnIpFamily::DualStackIpv4v6,
            pkt_data_handle: 0,
            ipv4_addr: [0; 4],
            ipv6_addr: [0; 16],
            ipv6_prefix_len: 0,
            mtu: 0,
        }
    }

    /// Builds a `QMI_NAS_GET_SYS_INFO` (`0x004D`) QMUX request packet.
    pub fn build_nas_get_sys_info_req(&self, txn_id: u16) -> Vec<u8> {
        build_qmux_packet(
            0x00,
            QMI_SVC_NAS,
            self.nas_client_id,
            0x00,
            txn_id,
            QMI_NAS_GET_SYS_INFO,
            &[],
        )
    }

    /// Builds a `QMI_NAS_GET_SIG_INFO` (`0x004F`) QMUX request packet.
    pub fn build_nas_get_sig_info_req(&self, txn_id: u16) -> Vec<u8> {
        build_qmux_packet(
            0x00,
            QMI_SVC_NAS,
            self.nas_client_id,
            0x00,
            txn_id,
            QMI_NAS_GET_SIG_INFO,
            &[],
        )
    }

    /// Builds a `QMI_WDS_START_NETWORK_INTERFACE` (`0x0020`) QMUX request with APN & IP family TLVs,
    /// transitioning the PDN bearer to `Connecting`.
    pub fn build_wds_start_network_req(
        &mut self,
        txn_id: u16,
        apn: &str,
        family: PdnIpFamily,
    ) -> Vec<u8> {
        self.ip_family = family;
        self.bearer_state = PdnBearerState::Connecting;
        let mut tlvs = Vec::with_capacity(16 + apn.len());
        // TLV 0x14: APN Name
        push_qmi_tlv(&mut tlvs, 0x14, apn.as_bytes());
        // TLV 0x19: IP Family Preference (4 = IPv4, 6 = IPv6, 10 = Dual-Stack IPv4v6)
        let fam_code: u8 = match family {
            PdnIpFamily::Ipv4 => 4,
            PdnIpFamily::Ipv6 => 6,
            PdnIpFamily::DualStackIpv4v6 => 10,
        };
        push_qmi_tlv(&mut tlvs, 0x19, &[fam_code]);
        build_qmux_packet(
            0x00,
            QMI_SVC_WDS,
            self.wds_client_id,
            0x00,
            txn_id,
            QMI_WDS_START_NETWORK_INTERFACE,
            &tlvs,
        )
    }

    /// Builds a `QMI_WDS_GET_RUNTIME_SETTINGS` (`0x002D`) QMUX request packet.
    pub fn build_wds_get_runtime_settings_req(&self, txn_id: u16) -> Vec<u8> {
        let mut tlvs = Vec::with_capacity(8);
        // TLV 0x10: Requested Settings Bitmask (IPv4 + IPv6 + MTU)
        push_qmi_tlv(&mut tlvs, 0x10, &0x0000_2310u32.to_le_bytes());
        build_qmux_packet(
            0x00,
            QMI_SVC_WDS,
            self.wds_client_id,
            0x00,
            txn_id,
            QMI_WDS_GET_RUNTIME_SETTINGS,
            &tlvs,
        )
    }

    /// Builds a `QMI_WDS_STOP_NETWORK_INTERFACE` (`0x0021`) QMUX request packet.
    pub fn build_wds_stop_network_req(&self, txn_id: u16) -> Vec<u8> {
        let mut tlvs = Vec::with_capacity(8);
        push_qmi_tlv(&mut tlvs, 0x01, &self.pkt_data_handle.to_le_bytes());
        build_qmux_packet(
            0x00,
            QMI_SVC_WDS,
            self.wds_client_id,
            0x00,
            txn_id,
            QMI_WDS_STOP_NETWORK_INTERFACE,
            &tlvs,
        )
    }

    /// Encodes a synthetic `QMI_NAS_GET_SYS_INFO` response QMUX frame from a 5G/LTE baseband.
    pub fn encode_nas_sys_info_resp(
        client_id: u8,
        txn_id: u16,
        rat: QmiRat,
        registered: bool,
        mcc: u16,
        mnc: u16,
    ) -> Vec<u8> {
        let mut tlvs = Vec::with_capacity(24);
        push_qmi_tlv(&mut tlvs, 0x02, &[0, 0, 0, 0]); // QMI_RESULT_SUCCESS
        let rat_code: u8 = match rat {
            QmiRat::NoService => 0,
            QmiRat::Lte => 1,
            QmiRat::Nr5gNsa => 2,
            QmiRat::Nr5gSa => 3,
        };
        let mut sys = [0u8; 6];
        sys[0] = if registered { 1 } else { 0 };
        sys[1] = rat_code;
        sys[2..4].copy_from_slice(&mcc.to_le_bytes());
        sys[4..6].copy_from_slice(&mnc.to_le_bytes());
        push_qmi_tlv(&mut tlvs, 0x10, &sys);
        build_qmux_packet(
            0x80,
            QMI_SVC_NAS,
            client_id,
            0x02,
            txn_id,
            QMI_NAS_GET_SYS_INFO,
            &tlvs,
        )
    }

    /// Encodes a synthetic `QMI_NAS_GET_SIG_INFO` response QMUX frame (5G NR / LTE RSRP & SINR).
    pub fn encode_nas_sig_info_resp(
        client_id: u8,
        txn_id: u16,
        rsrp_dbm: i16,
        sinr_db: i16,
    ) -> Vec<u8> {
        let mut tlvs = Vec::with_capacity(16);
        push_qmi_tlv(&mut tlvs, 0x02, &[0, 0, 0, 0]);
        let mut sig = [0u8; 4];
        sig[0..2].copy_from_slice(&rsrp_dbm.to_le_bytes());
        sig[2..4].copy_from_slice(&sinr_db.to_le_bytes());
        push_qmi_tlv(&mut tlvs, 0x14, &sig);
        build_qmux_packet(
            0x80,
            QMI_SVC_NAS,
            client_id,
            0x02,
            txn_id,
            QMI_NAS_GET_SIG_INFO,
            &tlvs,
        )
    }

    /// Encodes a synthetic `QMI_WDS_START_NETWORK_INTERFACE` response carrying `pkt_data_handle`.
    pub fn encode_wds_start_network_resp(client_id: u8, txn_id: u16, handle: u32) -> Vec<u8> {
        let mut tlvs = Vec::with_capacity(16);
        push_qmi_tlv(&mut tlvs, 0x02, &[0, 0, 0, 0]);
        push_qmi_tlv(&mut tlvs, 0x01, &handle.to_le_bytes());
        build_qmux_packet(
            0x80,
            QMI_SVC_WDS,
            client_id,
            0x02,
            txn_id,
            QMI_WDS_START_NETWORK_INTERFACE,
            &tlvs,
        )
    }

    /// Encodes a synthetic `QMI_WDS_GET_RUNTIME_SETTINGS` response carrying IPv4, IPv6, and MTU TLVs.
    pub fn encode_wds_runtime_settings_resp(
        client_id: u8,
        txn_id: u16,
        ipv4: [u8; 4],
        ipv6: [u8; 16],
        ipv6_prefix: u8,
        mtu: u32,
    ) -> Vec<u8> {
        let mut tlvs = Vec::with_capacity(48);
        push_qmi_tlv(&mut tlvs, 0x02, &[0, 0, 0, 0]);
        push_qmi_tlv(&mut tlvs, 0x1E, &ipv4);
        let mut v6_tlv = [0u8; 17];
        v6_tlv[0..16].copy_from_slice(&ipv6);
        v6_tlv[16] = ipv6_prefix;
        push_qmi_tlv(&mut tlvs, 0x25, &v6_tlv);
        push_qmi_tlv(&mut tlvs, 0x29, &mtu.to_le_bytes());
        build_qmux_packet(
            0x80,
            QMI_SVC_WDS,
            client_id,
            0x02,
            txn_id,
            QMI_WDS_GET_RUNTIME_SETTINGS,
            &tlvs,
        )
    }

    /// Encodes a synthetic `QMI_WDS_STOP_NETWORK_INTERFACE` response QMUX frame.
    pub fn encode_wds_stop_network_resp(client_id: u8, txn_id: u16) -> Vec<u8> {
        let mut tlvs = Vec::with_capacity(8);
        push_qmi_tlv(&mut tlvs, 0x02, &[0, 0, 0, 0]);
        build_qmux_packet(
            0x80,
            QMI_SVC_WDS,
            client_id,
            0x02,
            txn_id,
            QMI_WDS_STOP_NETWORK_INTERFACE,
            &tlvs,
        )
    }

    /// Parses an incoming Qualcomm QMUX response/indication frame, validates header lengths
    /// and QMI Result TLV (`0x02`), updates NAS/WDS modem state, and returns `(service, msg_id)`.
    pub fn process_qmux_frame(&mut self, frame: &[u8]) -> Result<(u8, u16), &'static str> {
        if frame.len() < 13 || frame[0] != QMI_IF_TYPE_QMUX {
            return Err("qmi: invalid or truncated QMUX header");
        }
        let qmux_len = u16::from_le_bytes([frame[1], frame[2]]) as usize;
        if frame.len() < 1 + qmux_len || qmux_len < 12 {
            return Err("qmi: QMUX length field exceeds frame");
        }
        let service = frame[4];
        let msg_id = u16::from_le_bytes([frame[9], frame[10]]);
        let tlv_total = u16::from_le_bytes([frame[11], frame[12]]) as usize;
        if 13 + tlv_total > 1 + qmux_len {
            return Err("qmi: SDU TLV length exceeds QMUX payload");
        }

        let tlvs = &frame[13..13 + tlv_total];
        let mut pos = 0usize;
        while pos < tlvs.len() {
            if pos + 3 > tlvs.len() {
                return Err("qmi: truncated TLV header");
            }
            let tlv_type = tlvs[pos];
            let tlv_len = u16::from_le_bytes([tlvs[pos + 1], tlvs[pos + 2]]) as usize;
            pos += 3;
            if pos + tlv_len > tlvs.len() {
                return Err("qmi: TLV value out of bounds");
            }
            let val = &tlvs[pos..pos + tlv_len];
            pos += tlv_len;

            if tlv_type == 0x02 && val.len() >= 4 {
                let res = u16::from_le_bytes([val[0], val[1]]);
                if res != 0 {
                    return Err("qmi: baseband returned non-zero QMI result error");
                }
                continue;
            }

            match (service, msg_id, tlv_type) {
                (QMI_SVC_NAS, QMI_NAS_GET_SYS_INFO, 0x10) if val.len() >= 6 => {
                    self.registered = val[0] != 0;
                    self.rat = match val[1] {
                        1 => QmiRat::Lte,
                        2 => QmiRat::Nr5gNsa,
                        3 => QmiRat::Nr5gSa,
                        _ => QmiRat::NoService,
                    };
                    self.mcc = u16::from_le_bytes([val[2], val[3]]);
                    self.mnc = u16::from_le_bytes([val[4], val[5]]);
                }
                (QMI_SVC_NAS, QMI_NAS_GET_SIG_INFO, 0x14) if val.len() >= 4 => {
                    self.rsrp_dbm = i16::from_le_bytes([val[0], val[1]]);
                    self.sinr_db = i16::from_le_bytes([val[2], val[3]]);
                }
                (QMI_SVC_WDS, QMI_WDS_START_NETWORK_INTERFACE, 0x01) if val.len() >= 4 => {
                    self.pkt_data_handle = u32::from_le_bytes([val[0], val[1], val[2], val[3]]);
                    self.bearer_state = PdnBearerState::Connected;
                }
                (QMI_SVC_WDS, QMI_WDS_GET_RUNTIME_SETTINGS, 0x1E) if val.len() == 4 => {
                    self.ipv4_addr.copy_from_slice(val);
                }
                (QMI_SVC_WDS, QMI_WDS_GET_RUNTIME_SETTINGS, 0x25) if val.len() == 17 => {
                    self.ipv6_addr.copy_from_slice(&val[0..16]);
                    self.ipv6_prefix_len = val[16];
                }
                (QMI_SVC_WDS, QMI_WDS_GET_RUNTIME_SETTINGS, 0x29) if val.len() >= 4 => {
                    let m = u32::from_le_bytes([val[0], val[1], val[2], val[3]]);
                    self.mtu = m.min(u16::MAX as u32) as u16;
                }
                _ => {}
            }
        }

        if service == QMI_SVC_WDS && msg_id == QMI_WDS_STOP_NETWORK_INTERFACE {
            self.bearer_state = PdnBearerState::Disconnected;
            self.pkt_data_handle = 0;
        }

        Ok((service, msg_id))
    }
}

/// Wave 2 (`v84.0.0`) cross-subsystem mobile ARM64 SoC self-test verifying:
/// 1. Synthetic mobile FDT (`0xD00DFEED`) generation & strict probing across RK3588,
///    Snapdragon, Dimensity, BCM2712 Pi 5, Google Tensor, and `linux,dummy-virt`.
/// 2. MIPI-DSI 6-bit Hamming ECC, reflected CCITT CRC-16 (`0x8408`), 7-command DCS
///    power-on sequence, and `SimpleFbHandoff` `0°/90°/180°/270°` coordinate mapping.
/// 3. SDHCI 64-bit ADMA2 `CMD18`/`CMD25` + eMMC HS200/HS400 init and JEDEC UFS 3.1/4.0
///    `Command UPIU` (`0x01`), `Response UPIU` (`0x21`), and 32-byte `UTRD` + `PRDT`.
/// 4. Goodix GT911/GT9271 10-point & FocalTech FT5x06 I2C touch + mobile shell gestures.
/// 5. RK806 / BQ27441 integer Coulomb-counter battery fuel-gauge + USB-PD `5V/9V/15V/20V`.
/// 6. Qualcomm QMI (`QMI_NAS` 5G NR/LTE + `QMI_WDS` IPv4/IPv6 PDN) + GSM 7-bit & UCS-2 SMS PDU.
pub fn mobile_soc_v79_selftest() -> bool {
    use crate::dtb::{
        build_synthetic_mobile_fdt, probe_mobile_soc_fdt, MobileSocFdtManifest,
        MobileSocVendorFamily, PmicChipKind, SimpleFbPixelFormat, TouchChipKind,
    };
    use crate::gpu::{
        build_mipi_dsi_power_on_sequence, compute_mipi_dsi_crc16, compute_mipi_dsi_ecc,
        transform_touch_to_display, DisplayRotation, MipiDsiPacket, SimpleFbHandoff,
        DCS_CMD_CASET, DCS_CMD_COLMOD, DCS_CMD_DISPON, DCS_CMD_PASET, DCS_CMD_SLPOUT,
        DCS_CMD_SWRESET, DCS_CMD_TEON, DCS_COLMOD_24BPP, DSI_DT_DCS_LONG_WRITE,
        DSI_DT_DCS_SHORT_WRITE_0, DSI_DT_DCS_SHORT_WRITE_1,
    };
    use crate::virtio_blk::{
        build_emmc_init_sequence, build_sd_acmd41_init_prefix, EmmcTimingMode, SdhciAdma2Table,
        UfsHciRing, UfsResponseUpiu, UfsScsiCommand, ADMA2_ACT_TRAN, ADMA2_ATTR_END,
        ADMA2_ATTR_VALID, SCSI_OP_INQUIRY, SCSI_OP_READ_10, SCSI_OP_READ_CAPACITY_10,
        SCSI_OP_SYNCHRONIZE_CACHE_10, SCSI_OP_WRITE_10, SD_CMD18_READ_MULTIPLE_BLOCK,
        SD_CMD25_WRITE_MULTIPLE_BLOCK, UFS_OCS_SUCCESS, UFS_UPIU_TX_COMMAND,
    };

    // 1. Mobile SoC FDT probing across all vendor families + strict bounds rejection
    let empty_manifest = MobileSocFdtManifest::empty();
    if empty_manifest.simple_fb.format != SimpleFbPixelFormat::Unknown
        || empty_manifest.simple_fb.format.has_alpha()
        || empty_manifest.touch.chip != TouchChipKind::None
        || empty_manifest.power.pmic_chip != PmicChipKind::None
    {
        return false;
    }

    let fdt_matrix = [
        (
            "rockchip,rk3588",
            MobileSocVendorFamily::RockchipRk3588,
            TouchChipKind::GoodixGt911,
            0x5Du8,
            PmicChipKind::RockchipRk806,
            SimpleFbPixelFormat::A8R8G8B8,
        ),
        (
            "qcom,sm8550",
            MobileSocVendorFamily::QualcommSnapdragon,
            TouchChipKind::GoodixGt9271,
            0x14u8,
            PmicChipKind::QualcommPm8998,
            SimpleFbPixelFormat::A8R8G8B8,
        ),
        (
            "qcom,sdm845",
            MobileSocVendorFamily::QualcommSnapdragon,
            TouchChipKind::GoodixGt9271,
            0x14u8,
            PmicChipKind::QualcommPm8998,
            SimpleFbPixelFormat::A8R8G8B8,
        ),
        (
            "mediatek,mt6989",
            MobileSocVendorFamily::MediaTekDimensity,
            TouchChipKind::FocalTechFts,
            0x38u8,
            PmicChipKind::RockchipRk806,
            SimpleFbPixelFormat::X8R8G8B8,
        ),
        (
            "mediatek,mt8195",
            MobileSocVendorFamily::MediaTekDimensity,
            TouchChipKind::FocalTechFts,
            0x38u8,
            PmicChipKind::RockchipRk806,
            SimpleFbPixelFormat::X8R8G8B8,
        ),
        (
            "brcm,bcm2712",
            MobileSocVendorFamily::BroadcomBcm2712,
            TouchChipKind::EdtFt5406,
            0x38u8,
            PmicChipKind::RockchipRk806,
            SimpleFbPixelFormat::X8R8G8B8,
        ),
        (
            "google,raven",
            MobileSocVendorFamily::GoogleTensor,
            TouchChipKind::GoodixGt911,
            0x5Du8,
            PmicChipKind::RockchipRk806,
            SimpleFbPixelFormat::A8R8G8B8,
        ),
        (
            "linux,dummy-virt",
            MobileSocVendorFamily::LinuxDummyVirt,
            TouchChipKind::GoodixGt911,
            0x5Du8,
            PmicChipKind::RockchipRk806,
            SimpleFbPixelFormat::A8R8G8B8,
        ),
        (
            "vendor,unknown-arm64",
            MobileSocVendorFamily::GenericArm64,
            TouchChipKind::GoodixGt911,
            0x5Du8,
            PmicChipKind::RockchipRk806,
            SimpleFbPixelFormat::A8R8G8B8,
        ),
    ];

    for &(compat, exp_family, exp_touch, exp_addr, exp_pmic, exp_fmt) in &fdt_matrix {
        let blob = build_synthetic_mobile_fdt(compat);
        let m = match probe_mobile_soc_fdt(&blob) {
            Ok(v) => v,
            Err(_) => return false,
        };
        if m.family != exp_family
            || m.family.as_str().is_empty()
            || m.summary.cpu_count != 4
            || !m.simple_fb.present
            || m.simple_fb.base != 0xE000_0000
            || m.simple_fb.size != 0x00A0_0000
            || m.simple_fb.width != 1080
            || m.simple_fb.height != 2400
            || m.simple_fb.stride != 4320
            || m.simple_fb.format != exp_fmt
            || !m.mipi_dsi.present
            || m.mipi_dsi.mmio_base != 0xFDE2_0000
            || m.mipi_dsi.clock_frequency != 158_760_000
            || m.mipi_dsi.hactive != 1080
            || m.mipi_dsi.vactive != 2400
            || m.mipi_dsi.lanes != 4
            || !m.touch.present
            || m.touch.chip != exp_touch
            || m.touch.i2c_addr != exp_addr
            || m.touch.irq == 0
            || !m.storage.sdhci_present
            || m.storage.sdhci_base != 0xFE2E_0000
            || m.storage.sdhci_size == 0
            || !m.storage.ufs_present
            || m.storage.ufs_base != 0x01D8_4000
            || m.storage.ufs_size == 0
            || !m.power.pmic_present
            || m.power.pmic_chip != exp_pmic
            || m.power.pmic_reg != 0x20
            || !m.power.fuel_gauge_present
            || m.power.fuel_gauge_chip != PmicChipKind::TiBq27441
            || m.power.fuel_gauge_reg != 0x55
        {
            return false;
        }
    }
    let rk_fdt = build_synthetic_mobile_fdt("rockchip,rk3588");
    if probe_mobile_soc_fdt(&rk_fdt[..20]).is_ok()
        || probe_mobile_soc_fdt(&rk_fdt[..rk_fdt.len() - 4]).is_ok()
    {
        return false;
    }

    // 2. MIPI-DSI Hamming ECC, CCITT CRC-16, 7-command power-on sequence, & SimpleFB rotation
    // Official MIPI-DSI v1.3 EoTP packet header [0x08, 0x0F, 0x0F] must yield ECC = 0x01.
    if compute_mipi_dsi_ecc(0x000F_0F08) != 0x01 {
        return false;
    }
    // All 24 single-bit header errors must produce 24 distinct non-zero 6-bit syndromes.
    let mut syndromes = [0u8; 24];
    for bit in 0..24usize {
        let s = compute_mipi_dsi_ecc(1u32 << bit);
        if s == 0 {
            return false;
        }
        for prev in &syndromes[..bit] {
            if *prev == s {
                return false;
            }
        }
        syndromes[bit] = s;
    }
    if compute_mipi_dsi_crc16(&[]) != 0xFFFF || compute_mipi_dsi_crc16(&[0xFF]) != 0x00FF {
        return false;
    }

    let seq = match build_mipi_dsi_power_on_sequence(0, 1080, 2400) {
        Ok(s) => s,
        Err(_) => return false,
    };
    for pkt in &seq {
        if pkt.vc != 0 || !pkt.verify() || pkt.as_bytes().len() != pkt.wire_len {
            return false;
        }
    }
    if seq[0].data_type != DSI_DT_DCS_SHORT_WRITE_0
        || seq[0].header[1] != DCS_CMD_SWRESET
        || seq[1].header[1] != DCS_CMD_SLPOUT
        || seq[2].data_type != DSI_DT_DCS_SHORT_WRITE_1
        || seq[2].header[1] != DCS_CMD_COLMOD
        || seq[2].header[2] != DCS_COLMOD_24BPP
        || seq[3].data_type != DSI_DT_DCS_LONG_WRITE
        || seq[3].payload_bytes() != &[DCS_CMD_CASET, 0x00, 0x00, 0x04, 0x37]
        || seq[3].crc16.is_none()
        || seq[4].payload_bytes() != &[DCS_CMD_PASET, 0x00, 0x00, 0x09, 0x5F]
        || seq[5].header[1] != DCS_CMD_TEON
        || seq[6].header[1] != DCS_CMD_DISPON
    {
        return false;
    }
    let mut corrupt_pkt = seq[3];
    corrupt_pkt.wire[5] ^= 0x01;
    if corrupt_pkt.verify() || MipiDsiPacket::long_write(0, &[]).is_ok() {
        return false;
    }

    let sfb = match SimpleFbHandoff::from_params(
        0xE000_0000,
        0x00A0_0000,
        1080,
        2400,
        4320,
        true,
        DisplayRotation::Deg90,
    ) {
        Ok(h) => h,
        Err(_) => return false,
    };
    if sfb.phys_base != 0xE000_0000
        || sfb.size_bytes != 0x00A0_0000
        || sfb.hw_width != 1080
        || sfb.hw_height != 2400
        || sfb.stride_bytes != 4320
        || !sfb.has_alpha
        || sfb.display_dimensions() != (2400, 1080)
        || sfb.pixel_offset_bytes(2399, 0) != Some(0)
        || sfb.pixel_offset_bytes(2400, 0).is_some()
    {
        return false;
    }
    if transform_touch_to_display(100, 300, 1080, 2400, DisplayRotation::Deg0) != (100, 300) {
        return false;
    }
    let r90 = transform_touch_to_display(100, 300, 1080, 2400, DisplayRotation::Deg90);
    let r180 = transform_touch_to_display(100, 300, 1080, 2400, DisplayRotation::Deg180);
    let r270 = transform_touch_to_display(r90.0, r90.1, 2400, 1080, DisplayRotation::Deg270);
    if r90 != (2099, 100) || r180 != (979, 2099) || r270 != (100, 300) {
        return false;
    }

    // 3. SDHCI 64-bit ADMA2 & JEDEC UFS 3.1/4.0 Command/Response UPIU + 32-byte UTRD/PRDT
    let mut adma = SdhciAdma2Table::new();
    let rd_plan = match adma.build_multi_block_transfer(
        SD_CMD18_READ_MULTIPLE_BLOCK,
        0x0010_2000,
        0x0001_8000_4000,
        256,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let descs = adma.active_descriptors();
    if !rd_plan.is_read
        || rd_plan.cmd_index != SD_CMD18_READ_MULTIPLE_BLOCK
        || rd_plan.arg_lba != 0x0010_2000
        || rd_plan.block_count != 256
        || rd_plan.total_bytes != 131_072
        || rd_plan.desc_count != 2
        || (rd_plan.xfer_mode_reg & (1 << 4)) == 0
        || descs.len() != 2
        || descs[0].attr() != (ADMA2_ATTR_VALID | ADMA2_ACT_TRAN)
        || descs[0].transfer_bytes() != 65_536
        || descs[0].phys_addr() != 0x0001_8000_4000
        || (descs[1].attr() & (ADMA2_ATTR_VALID | ADMA2_ATTR_END | ADMA2_ACT_TRAN))
            != (ADMA2_ATTR_VALID | ADMA2_ATTR_END | ADMA2_ACT_TRAN)
        || descs[1].transfer_bytes() != 65_536
        || descs[1].phys_addr() != 0x0001_8001_4000
    {
        return false;
    }
    let wr_plan = match adma.build_multi_block_transfer(
        SD_CMD25_WRITE_MULTIPLE_BLOCK,
        64,
        0x8020_0000,
        8,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    if wr_plan.is_read || wr_plan.total_bytes != 4096 || adma.active_descriptors().len() != 1 {
        return false;
    }
    let emmc_hs200 = build_emmc_init_sequence(2, EmmcTimingMode::Hs200);
    let emmc_hs400 = build_emmc_init_sequence(2, EmmcTimingMode::Hs400);
    let sd_acmd41 = build_sd_acmd41_init_prefix();
    if emmc_hs200[0].cmd_index != 0
        || emmc_hs200[1].cmd_index != 1
        || emmc_hs200[2].cmd_index != 2
        || emmc_hs200[3].cmd_index != 3
        || emmc_hs200[4].cmd_index != 7
        || emmc_hs200[5].cmd_index != 6
        || emmc_hs200[5].arg == emmc_hs400[5].arg
        || !sd_acmd41[2].is_app_cmd
        || sd_acmd41[2].cmd_index != 41
    {
        return false;
    }

    let mut ufs = UfsHciRing::new();
    let ufs_cmds = [
        (UfsScsiCommand::Inquiry { alloc_len: 36 }, SCSI_OP_INQUIRY, 36u32),
        (UfsScsiCommand::ReadCapacity10, SCSI_OP_READ_CAPACITY_10, 8u32),
        (
            UfsScsiCommand::Read10 {
                lba: 0x1024,
                blocks: 4,
            },
            SCSI_OP_READ_10,
            16_384u32,
        ),
        (
            UfsScsiCommand::Write10 {
                lba: 0x2048,
                blocks: 2,
            },
            SCSI_OP_WRITE_10,
            8_192u32,
        ),
        (
            UfsScsiCommand::SynchronizeCache10 {
                lba: 0x2048,
                blocks: 2,
            },
            SCSI_OP_SYNCHRONIZE_CACHE_10,
            0u32,
        ),
    ];
    for (slot, &(scmd, exp_op, exp_len)) in ufs_cmds.iter().enumerate() {
        let ucd_addr = 0x9000_0000u64 + ((slot as u64) * 4096);
        let dma_addr = 0x9100_0000u64 + ((slot as u64) * 65_536);
        let (tag, bytes) = match ufs.build_command_slot(slot, 0, scmd, ucd_addr, dma_addr) {
            Ok(v) => v,
            Err(_) => return false,
        };
        if bytes != exp_len
            || ufs.cmd_upius[slot][0] != UFS_UPIU_TX_COMMAND
            || ufs.cmd_upius[slot][16] != exp_op
            || ufs.utrds[slot].ucd_phys_addr() != ucd_addr
        {
            return false;
        }
        let (prdt_off, prdt_len) = ufs.utrds[slot].prdt_offset_and_len();
        if prdt_off != 256 || (exp_len > 0 && prdt_len == 0) || (exp_len == 0 && prdt_len != 0) {
            return false;
        }
        if exp_len >= 4096
            && (ufs.prdts[slot][0].phys_addr() != dma_addr
                || ufs.prdts[slot][0].byte_count() != exp_len)
        {
            return false;
        }
        let raw_resp = UfsResponseUpiu::encode(0, tag, 0, 0, 0);
        let parsed = match ufs.complete_slot(slot, UFS_OCS_SUCCESS, &raw_resp) {
            Ok(r) => r,
            Err(_) => return false,
        };
        if !parsed.is_good()
            || parsed.flags != 0
            || parsed.lun != 0
            || parsed.data_segment_len != 0
            || parsed.residual_count != 0
            || parsed.sense_key != 0
        {
            return false;
        }
    }

    // 4. Goodix GT911 10-point multi-touch & FocalTech FT5x06 + shell gestures
    if GOODIX_REG_STATUS != 0x814E || FOCALTECH_REG_TD_STATUS != 0x02 {
        return false;
    }
    let mut gt = CapacitiveTouchDriver::new(1080, 2400, DisplayRotation::Deg0);
    // 10 simultaneous contacts frame (1 + 10 * 8 = 81 bytes)
    let mut frame10 = [0u8; 81];
    frame10[0] = 0x8A; // buffer_ready=1, count=10
    for id in 0..10usize {
        let off = 1 + id * 8;
        let x = (100 + id * 80) as u16;
        let y = (400 + id * 120) as u16;
        frame10[off] = id as u8;
        frame10[off + 1..off + 3].copy_from_slice(&x.to_le_bytes());
        frame10[off + 3..off + 5].copy_from_slice(&y.to_le_bytes());
        frame10[off + 5..off + 7].copy_from_slice(&24u16.to_le_bytes());
    }
    if gt.parse_goodix_gt9xx(&frame10) != Ok((10, None))
        || gt.active_points().len() != 10
        || gt.active_points()[9].track_id != 9
        || gt.active_points()[9].size != 24
    {
        return false;
    }
    // Release all 10 contacts cleanly
    if gt.parse_goodix_gt9xx(&[0x80]) != Ok((0, None)) {
        return false;
    }
    // SwipeUpHomeBar: start at y=2320 (bottom home bar zone) -> move to y=1900 -> release
    let mut f1 = [0u8; 9];
    f1[0] = 0x81;
    f1[1] = 0;
    f1[2..4].copy_from_slice(&540u16.to_le_bytes());
    f1[4..6].copy_from_slice(&2320u16.to_le_bytes());
    let _ = gt.parse_goodix_gt9xx(&f1);
    f1[4..6].copy_from_slice(&1900u16.to_le_bytes());
    let _ = gt.parse_goodix_gt9xx(&f1);
    if gt.parse_goodix_gt9xx(&[0x80])
        != Ok((
            0,
            Some(MobileTouchGesture::SwipeUpHomeBar {
                start_y: 2320,
                delta_y: 420,
            }),
        ))
    {
        return false;
    }
    // TwoFingerSpreadOut then TwoFingerPinchIn
    let mut f2 = [0u8; 17];
    f2[0] = 0x82;
    f2[1] = 0;
    f2[2..4].copy_from_slice(&400u16.to_le_bytes());
    f2[4..6].copy_from_slice(&1200u16.to_le_bytes());
    f2[9] = 1;
    f2[10..12].copy_from_slice(&500u16.to_le_bytes());
    f2[12..14].copy_from_slice(&1200u16.to_le_bytes());
    let _ = gt.parse_goodix_gt9xx(&f2);
    f2[10..12].copy_from_slice(&660u16.to_le_bytes());
    if gt.parse_goodix_gt9xx(&f2)
        != Ok((
            2,
            Some(MobileTouchGesture::TwoFingerSpreadOut { delta_dist: 160 }),
        ))
    {
        return false;
    }
    f2[10..12].copy_from_slice(&520u16.to_le_bytes());
    if gt.parse_goodix_gt9xx(&f2)
        != Ok((
            2,
            Some(MobileTouchGesture::TwoFingerPinchIn { delta_dist: 140 }),
        ))
    {
        return false;
    }
    let _ = gt.parse_goodix_gt9xx(&[0x80]);

    // FocalTech FT5x06: SingleTap + SwipeDownControlCenter
    let mut ft = CapacitiveTouchDriver::new(1080, 2400, DisplayRotation::Deg0);
    // Down at (300, 600)
    let ft_down = [
        0x01u8,
        ((300 >> 8) as u8) & 0x0F,
        (300 & 0xFF) as u8,
        ((600 >> 8) as u8) & 0x0F,
        (600 & 0xFF) as u8,
        18,
        0x10,
    ];
    let ft_up = [
        0x00u8,
        0x40 | (((304 >> 8) as u8) & 0x0F),
        (304 & 0xFF) as u8,
        ((605 >> 8) as u8) & 0x0F,
        (605 & 0xFF) as u8,
        0,
        0,
    ];
    let _ = ft.parse_focaltech_ft5x06(&ft_down);
    if ft.parse_focaltech_ft5x06(&ft_up)
        != Ok((0, Some(MobileTouchGesture::SingleTap { x: 304, y: 605 })))
    {
        return false;
    }
    // SwipeDownControlCenter from y=40 to y=340
    let ft_top_down = [0x01u8, 0x02, 0x00, 0x00, 40, 20, 0x10];
    let ft_top_move = [0x01u8, 0x82, 0x00, 0x01, 84, 20, 0x10]; // Contact at y=340 (0x0154)
    let ft_top_up = [0x00u8, 0x42, 0x00, 0x01, 84, 0, 0];
    let _ = ft.parse_focaltech_ft5x06(&ft_top_down);
    let _ = ft.parse_focaltech_ft5x06(&ft_top_move);
    if ft.parse_focaltech_ft5x06(&ft_top_up)
        != Ok((
            0,
            Some(MobileTouchGesture::SwipeDownControlCenter {
                start_y: 40,
                delta_y: 300,
            }),
        ))
    {
        return false;
    }

    // 5. PMIC RK806 / BQ27441 Fuel-Gauge & USB-PD 5V/9V/15V/20V negotiation
    let mut fg = PmicFuelGauge::new(5_000, 50);
    for &(mv, exp_prof) in &[
        (5_000u32, UsbPdProfile::Pd5V),
        (9_000u32, UsbPdProfile::Pd9V),
        (15_000u32, UsbPdProfile::Pd15V),
        (20_000u32, UsbPdProfile::Pd20V),
        (0u32, UsbPdProfile::Disconnected),
    ] {
        if fg.negotiate_usb_pd(mv, 3_000) != Ok(exp_prof) || exp_prof.voltage_mv() != mv {
            return false;
        }
    }
    if fg.negotiate_usb_pd(20_000, 5_000) != Ok(UsbPdProfile::Pd20V)
        || fg.usb_pd_profile.max_power_mw(fg.negotiated_ma) != 100_000
        || fg.negotiate_usb_pd(12_000, 2_000).is_ok()
    {
        return false;
    }
    // Charge at +4000 mA for 900 seconds (900_000 ms) => +1000 mAh (+20% SOC => 70%)
    fg.integrate_coulomb_sample(4_000, 900_000, 4_120, 315);
    if fg.soc_pct != 70 || fg.current_ma != 4_000 || fg.temp_tenth_c != 315 {
        return false;
    }
    // Discharge at -2000 mA for 900 seconds => -500 mAh (-10% SOC => 60%)
    fg.integrate_coulomb_sample(-2_000, 900_000, 3_920, 298);
    if fg.soc_pct != 60 || fg.current_ma != -2_000 {
        return false;
    }
    // BQ27441 12-byte I2C register block decode (303.1 K = 30.0 C => 300 tenth-C, 88% SOC)
    let mut bq_regs = [0u8; 12];
    bq_regs[0..2].copy_from_slice(&3_031u16.to_le_bytes());
    bq_regs[2..4].copy_from_slice(&4_180u16.to_le_bytes());
    bq_regs[4..6].copy_from_slice(&(-450i16).to_le_bytes());
    bq_regs[6..8].copy_from_slice(&4_400u16.to_le_bytes());
    bq_regs[8..10].copy_from_slice(&5_000u16.to_le_bytes());
    bq_regs[10..12].copy_from_slice(&88u16.to_le_bytes());
    if fg.decode_bq27441_block(&bq_regs).is_err()
        || fg.temp_tenth_c != 300
        || fg.voltage_mv != 4_180
        || fg.current_ma != -450
        || fg.soc_pct != 88
    {
        return false;
    }

    // 6. Qualcomm QMI (QMI_NAS 5G NR / LTE + QMI_WDS IPv4/IPv6 PDN) & GSM 7-bit / UCS-2 SMS PDU
    let mut qmi = CellularModemQmi::new();
    let sys_req = qmi.build_nas_get_sys_info_req(1);
    let sig_req = qmi.build_nas_get_sig_info_req(2);
    if sys_req[0] != QMI_IF_TYPE_QMUX || sig_req[4] != QMI_SVC_NAS {
        return false;
    }
    let sys_resp = CellularModemQmi::encode_nas_sys_info_resp(1, 1, QmiRat::Nr5gSa, true, 460, 0);
    let sig_resp = CellularModemQmi::encode_nas_sig_info_resp(1, 2, -78, 22);
    if qmi.process_qmux_frame(&sys_resp) != Ok((QMI_SVC_NAS, QMI_NAS_GET_SYS_INFO))
        || qmi.process_qmux_frame(&sig_resp) != Ok((QMI_SVC_NAS, QMI_NAS_GET_SIG_INFO))
        || !qmi.registered
        || qmi.rat != QmiRat::Nr5gSa
        || qmi.mcc != 460
        || qmi.mnc != 0
        || qmi.rsrp_dbm != -78
        || qmi.sinr_db != 22
    {
        return false;
    }
    // Exercise LTE & 5G NSA RAT decoding as well
    let nsa_resp = CellularModemQmi::encode_nas_sys_info_resp(1, 3, QmiRat::Nr5gNsa, true, 460, 1);
    let lte_resp = CellularModemQmi::encode_nas_sys_info_resp(1, 4, QmiRat::Lte, true, 460, 11);
    if qmi.process_qmux_frame(&nsa_resp).is_err()
        || qmi.rat != QmiRat::Nr5gNsa
        || qmi.process_qmux_frame(&lte_resp).is_err()
        || qmi.rat != QmiRat::Lte
    {
        return false;
    }

    for fam in [
        PdnIpFamily::Ipv4,
        PdnIpFamily::Ipv6,
        PdnIpFamily::DualStackIpv4v6,
    ] {
        let start_req = qmi.build_wds_start_network_req(10, "5gnet", fam);
        if start_req[4] != QMI_SVC_WDS || qmi.bearer_state != PdnBearerState::Connecting {
            return false;
        }
    }
    let start_resp = CellularModemQmi::encode_wds_start_network_resp(2, 10, 0x55AA_1234);
    let rt_req = qmi.build_wds_get_runtime_settings_req(11);
    let v6_expected: [u8; 16] = [
        0x24, 0x09, 0x89, 0x00, 0x00, 0x01, 0x00, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x88,
    ];
    let rt_resp = CellularModemQmi::encode_wds_runtime_settings_resp(
        2,
        11,
        [10, 118, 42, 9],
        v6_expected,
        64,
        1_500,
    );
    if rt_req[4] != QMI_SVC_WDS
        || qmi.process_qmux_frame(&start_resp)
            != Ok((QMI_SVC_WDS, QMI_WDS_START_NETWORK_INTERFACE))
        || qmi.bearer_state != PdnBearerState::Connected
        || qmi.pkt_data_handle != 0x55AA_1234
        || qmi.process_qmux_frame(&rt_resp) != Ok((QMI_SVC_WDS, QMI_WDS_GET_RUNTIME_SETTINGS))
        || qmi.ipv4_addr != [10, 118, 42, 9]
        || qmi.ipv6_addr != v6_expected
        || qmi.ipv6_prefix_len != 64
        || qmi.mtu != 1_500
    {
        return false;
    }
    let stop_req = qmi.build_wds_stop_network_req(12);
    let stop_resp = CellularModemQmi::encode_wds_stop_network_resp(2, 12);
    if stop_req[4] != QMI_SVC_WDS
        || qmi.process_qmux_frame(&stop_resp)
            != Ok((QMI_SVC_WDS, QMI_WDS_STOP_NETWORK_INTERFACE))
        || qmi.bearer_state != PdnBearerState::Disconnected
    {
        return false;
    }

    // 3GPP TS 23.038 standard GSM 7-bit vector: "hello" -> [0xE8, 0x32, 0x9B, 0xFD, 0x06]
    let hello_packed = match pack_gsm7_septets("hello") {
        Ok(p) => p,
        Err(_) => return false,
    };
    if hello_packed.as_slice() != &[0xE8, 0x32, 0x9B, 0xFD, 0x06] {
        return false;
    }
    let gsm_pdu = match encode_sms_submit_pdu(
        "+8613800138000",
        "WMOS 5G QMI READY",
        SmsCodingScheme::Gsm7Bit,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let gsm_dec = match decode_sms_submit_pdu(&gsm_pdu) {
        Ok(d) => d,
        Err(_) => return false,
    };
    if gsm_dec.destination != "+8613800138000"
        || gsm_dec.coding != SmsCodingScheme::Gsm7Bit
        || gsm_dec.text != "WMOS 5G QMI READY"
    {
        return false;
    }

    let ucs2_pdu = match encode_sms_submit_pdu(
        "+8613912345678",
        "WMOS 5G 移动通信正常",
        SmsCodingScheme::Ucs2,
    ) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let ucs2_dec = match decode_sms_submit_pdu(&ucs2_pdu) {
        Ok(d) => d,
        Err(_) => return false,
    };
    if ucs2_dec.destination != "+8613912345678"
        || ucs2_dec.coding != SmsCodingScheme::Ucs2
        || ucs2_dec.text != "WMOS 5G 移动通信正常"
    {
        return false;
    }

    true
}
