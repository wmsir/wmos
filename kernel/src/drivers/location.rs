//! WMOS CoreLocation & Transparent Developer Test Simulation Service (`drivers/location.rs`).
//!
//! Models macOS CoreLocation / Android LocationManager / Xcode GPX simulation semantics
//! in pure integer `#![no_std]` Rust with strict transparency:
//! - Pure-integer micro-degree coordinates (`lat_e6`, `lon_e6`), decimeter altitude (`alt_dm`),
//!   and integer meter accuracy (`accuracy_m`).
//! - Authentic NMEA-0183 `$GPGGA` / `$GNGGA` parser with XOR `*XX` checksum validation.
//! - Transparent Developer Test Simulation (`is_mock == true` invariant enforced on every
//!   simulated fix, plus monotonic audit counters and GPX-style route playback).
//! - Pure-integer equirectangular distance estimator (Q14 cosine LUT) and geofence
//!   enter/exit transition engine protected by `TicketSpinLock` at `LOCK_LEVEL_DRIVER`.

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::pit;
use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_DRIVER};
use crate::serial_println;

/// Minimum valid latitude in micro-degrees (`-90.000000` deg).
#[allow(dead_code)]
pub const LAT_MIN_E6: i32 = -90_000_000;
/// Maximum valid latitude in micro-degrees (`+90.000000` deg).
#[allow(dead_code)]
pub const LAT_MAX_E6: i32 = 90_000_000;
/// Minimum valid longitude in micro-degrees (`-180.000000` deg).
#[allow(dead_code)]
pub const LON_MIN_E6: i32 = -180_000_000;
/// Maximum valid longitude in micro-degrees (`+180.000000` deg).
#[allow(dead_code)]
pub const LON_MAX_E6: i32 = 180_000_000;

/// Default horizontal accuracy in meters for simulated route playback waypoints.
#[allow(dead_code)]
pub const DEFAULT_ROUTE_ACCURACY_M: u32 = 5;

/// Default horizontal accuracy in meters when an NMEA sentence omits HDOP.
const DEFAULT_NMEA_ACCURACY_M: u32 = 15;

/// Mean meridional arc length per degree in millimeters (`111,195 m/deg` for `R = 6,371 km`),
/// scaled so `1 micro-degree = 111.195 mm`.
const ARC_MICROMETERS_PER_E6_DEG: u128 = 111_195;

/// Q14 fixed-point scale (`1.0 == 16384`).
const Q14_ONE: u128 = 16_384;

/// Exact Q14 cosine lookup table `round(cos(deg) * 16384)` for integer degrees `0..=90`.
const COS_DEG_Q14: [u16; 91] = [
    16384, 16382, 16374, 16362, 16344, 16322, 16294, 16262, 16225, 16182, 16135, 16083, 16026,
    15964, 15897, 15826, 15749, 15668, 15582, 15491, 15396, 15296, 15191, 15082, 14968, 14849,
    14726, 14598, 14466, 14330, 14189, 14044, 13894, 13741, 13583, 13421, 13255, 13085, 12911,
    12733, 12551, 12365, 12176, 11982, 11786, 11585, 11381, 11174, 10963, 10749, 10531, 10311,
    10087, 9860, 9630, 9397, 9162, 8923, 8682, 8438, 8192, 7943, 7692, 7438, 7182, 6924, 6664,
    6402, 6138, 5872, 5604, 5334, 5063, 4790, 4516, 4240, 3964, 3686, 3406, 3126, 2845, 2563,
    2280, 1997, 1713, 1428, 1143, 857, 572, 286, 0,
];

/// Provenance of a [`LocationFix`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationSource {
    None,
    GnssHardware,
    NetworkWifi,
    DeveloperSimulation,
}

/// Pure-integer geospatial fix with mandatory mock-provenance transparency.
///
/// Invariant: whenever `source == LocationSource::DeveloperSimulation`, `is_mock` is `true`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocationFix {
    pub lat_e6: i32,
    pub lon_e6: i32,
    pub alt_dm: i32,
    pub accuracy_m: u32,
    pub source: LocationSource,
    pub is_mock: bool,
    pub timestamp_s: u64,
}

impl LocationFix {
    /// Constructs a bounds-checked [`LocationFix`], deriving `is_mock` from `source`.
    #[allow(dead_code)]
    pub fn new(
        lat_e6: i32,
        lon_e6: i32,
        alt_dm: i32,
        accuracy_m: u32,
        source: LocationSource,
        timestamp_s: u64,
    ) -> Result<Self, &'static str> {
        validate_coords(lat_e6, lon_e6)?;
        Ok(Self {
            lat_e6,
            lon_e6,
            alt_dm,
            accuracy_m,
            source,
            is_mock: matches!(source, LocationSource::DeveloperSimulation),
            timestamp_s,
        })
    }

    /// Constructs a developer-simulated fix with `source = DeveloperSimulation` and `is_mock = true`.
    #[allow(dead_code)]
    pub fn developer_mock(
        lat_e6: i32,
        lon_e6: i32,
        alt_dm: i32,
        accuracy_m: u32,
        timestamp_s: u64,
    ) -> Result<Self, &'static str> {
        Self::new(
            lat_e6,
            lon_e6,
            alt_dm,
            accuracy_m,
            LocationSource::DeveloperSimulation,
            timestamp_s,
        )
    }

    /// Constructs a non-simulated fix from hardware GNSS or Wi-Fi geolocation (`is_mock = false`).
    #[allow(dead_code)]
    pub fn from_real_source(
        lat_e6: i32,
        lon_e6: i32,
        alt_dm: i32,
        accuracy_m: u32,
        source: LocationSource,
        timestamp_s: u64,
    ) -> Result<Self, &'static str> {
        match source {
            LocationSource::GnssHardware | LocationSource::NetworkWifi => {
                Self::new(lat_e6, lon_e6, alt_dm, accuracy_m, source, timestamp_s)
            }
            LocationSource::DeveloperSimulation | LocationSource::None => {
                Err("invalid real location source")
            }
        }
    }

    /// Returns `true` iff coordinates are in range and the simulation transparency invariant holds.
    #[allow(dead_code)]
    pub const fn is_consistent(&self) -> bool {
        let coords_ok = self.lat_e6 >= LAT_MIN_E6
            && self.lat_e6 <= LAT_MAX_E6
            && self.lon_e6 >= LON_MIN_E6
            && self.lon_e6 <= LON_MAX_E6;
        let mock_ok = match self.source {
            LocationSource::DeveloperSimulation => self.is_mock,
            LocationSource::GnssHardware | LocationSource::NetworkWifi => !self.is_mock,
            LocationSource::None => !self.is_mock,
        };
        coords_ok && mock_ok
    }
}

/// Circular geofence region evaluated with pure-integer distance math.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Geofence {
    pub id: u32,
    pub name: String,
    pub center_lat_e6: i32,
    pub center_lon_e6: i32,
    pub radius_m: u32,
    pub inside: bool,
}

/// Transparent status and audit snapshot for [`LocationManager`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocationStatus {
    pub mock_enabled: bool,
    pub mock_audit_count: u64,
    pub nmea_ingested_count: u64,
    pub route_len: usize,
    pub route_cursor: usize,
    pub geofence_count: usize,
    pub active_source: LocationSource,
    pub is_mock: bool,
}

/// Validates micro-degree latitude (`[-90_000_000, 90_000_000]`) and longitude (`[-180_000_000, 180_000_000]`).
#[allow(dead_code)]
pub const fn validate_coords(lat_e6: i32, lon_e6: i32) -> Result<(), &'static str> {
    if lat_e6 < LAT_MIN_E6 || lat_e6 > LAT_MAX_E6 {
        return Err("latitude out of range [-90_000_000, 90_000_000]");
    }
    if lon_e6 < LON_MIN_E6 || lon_e6 > LON_MAX_E6 {
        return Err("longitude out of range [-180_000_000, 180_000_000]");
    }
    Ok(())
}

/// Computes the NMEA-0183 XOR checksum across the payload strictly between `$` and `*`.
#[allow(dead_code)]
pub fn nmea_checksum(body: &str) -> u8 {
    let mut acc = 0u8;
    for b in body.as_bytes() {
        acc ^= *b;
    }
    acc
}

fn parse_ascii_u64(s: &str) -> Option<u64> {
    if s.is_empty() {
        return None;
    }
    let mut val = 0u64;
    for &b in s.as_bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as u64)?;
    }
    Some(val)
}

fn parse_hex_u8(hex: &str) -> Option<u8> {
    let bytes = hex.as_bytes();
    if bytes.len() != 2 {
        return None;
    }
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'A'..=b'F' => Some(b - b'A' + 10),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        }
    };
    let hi = nibble(bytes[0])?;
    let lo = nibble(bytes[1])?;
    Some((hi << 4) | lo)
}

/// Parses an unsigned decimal fractional string into a fixed-scale integer with half-up rounding.
fn parse_frac_scaled(frac: &str, scale_digits: usize) -> Option<u64> {
    let bytes = frac.as_bytes();
    if bytes.iter().any(|b| !b.is_ascii_digit()) {
        return None;
    }
    let mut val = 0u64;
    let take = if bytes.len() < scale_digits {
        bytes.len()
    } else {
        scale_digits
    };
    for &b in &bytes[..take] {
        val = val * 10 + (b - b'0') as u64;
    }
    for _ in take..scale_digits {
        val *= 10;
    }
    if bytes.len() > scale_digits && bytes[scale_digits] >= b'5' {
        val += 1;
    }
    Some(val)
}

/// Parses NMEA-0183 UTC time (`HHMMSS` or `HHMMSS.sss`) into seconds since midnight.
fn parse_nmea_utc_seconds(raw: &str) -> Option<u64> {
    if raw.is_empty() {
        return Some(0);
    }
    let (hms, frac) = match raw.split_once('.') {
        Some((h, f)) => (h, Some(f)),
        None => (raw, None),
    };
    if let Some(f) = frac {
        if f.is_empty() || f.bytes().any(|b| !b.is_ascii_digit()) {
            return None;
        }
    }
    if hms.len() != 6 {
        return None;
    }
    let hh = parse_ascii_u64(&hms[0..2])?;
    let mm = parse_ascii_u64(&hms[2..4])?;
    let ss = parse_ascii_u64(&hms[4..6])?;
    if hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    Some(hh * 3_600 + mm * 60 + ss)
}

/// Parses NMEA `DDMM.MMMM` (latitude) or `DDDMM.MMMM` (longitude) into signed micro-degrees.
fn parse_nmea_coord(
    raw: &str,
    hemi: &str,
    max_deg: u64,
    max_deg_digits: usize,
    pos_hemi: &str,
    neg_hemi: &str,
) -> Option<i32> {
    let sign: i64 = if hemi == pos_hemi {
        1
    } else if hemi == neg_hemi {
        -1
    } else {
        return None;
    };

    let (int_part, frac_part) = match raw.split_once('.') {
        Some((i, f)) => (i, f),
        None => (raw, ""),
    };
    if int_part.len() < 3 || int_part.len() > max_deg_digits + 2 {
        return None;
    }
    let split_at = int_part.len() - 2;
    let deg = parse_ascii_u64(&int_part[..split_at])?;
    let min_whole = parse_ascii_u64(&int_part[split_at..])?;
    if deg > max_deg || min_whole >= 60 {
        return None;
    }

    let frac_e6 = parse_frac_scaled(frac_part, 6)?;
    let min_total_e6 = min_whole.checked_mul(1_000_000)?.checked_add(frac_e6)?;
    let deg_frac_e6 = (min_total_e6 + 30) / 60;
    let abs_e6 = deg.checked_mul(1_000_000)?.checked_add(deg_frac_e6)?;
    if abs_e6 > max_deg * 1_000_000 {
        return None;
    }

    let signed = sign * (abs_e6 as i64);
    i32::try_from(signed).ok()
}

/// Parses signed meters string (e.g. `545.4`, `-12.3`) into decimeters (`alt_dm`).
fn parse_meters_to_dm(raw: &str) -> Option<i32> {
    if raw.is_empty() {
        return Some(0);
    }
    let (neg, unsigned) = if let Some(rest) = raw.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = raw.strip_prefix('+') {
        (false, rest)
    } else {
        (false, raw)
    };
    if unsigned.is_empty() {
        return None;
    }
    let (whole_s, frac_s) = match unsigned.split_once('.') {
        Some((w, f)) => (w, f),
        None => (unsigned, ""),
    };
    let whole_m = if whole_s.is_empty() {
        0u64
    } else {
        parse_ascii_u64(whole_s)?
    };
    if whole_s.is_empty() && frac_s.is_empty() {
        return None;
    }
    let tenths = parse_frac_scaled(frac_s, 1)?;
    let mag_dm = whole_m.checked_mul(10)?.checked_add(tenths)?;
    let signed_dm = if neg {
        -(i64::try_from(mag_dm).ok()?)
    } else {
        i64::try_from(mag_dm).ok()?
    };
    i32::try_from(signed_dm).ok()
}

/// Parses HDOP (e.g. `0.9`, `1.5`) into estimated horizontal accuracy in meters.
fn parse_hdop_accuracy_m(raw: &str) -> Option<u32> {
    if raw.is_empty() {
        return Some(DEFAULT_NMEA_ACCURACY_M);
    }
    let (whole_s, frac_s) = match raw.split_once('.') {
        Some((w, f)) => (w, f),
        None => (raw, ""),
    };
    let whole = if whole_s.is_empty() {
        0u64
    } else {
        parse_ascii_u64(whole_s)?
    };
    if whole_s.is_empty() && frac_s.is_empty() {
        return None;
    }
    let hundredths = parse_frac_scaled(frac_s, 2)?;
    let hdop_e2 = whole.checked_mul(100)?.checked_add(hundredths)?;
    // Nominal GNSS UERE ~= 5 m -> accuracy_m = round(HDOP * 5), minimum 1 m.
    let est = (hdop_e2.saturating_mul(5).saturating_add(50) / 100).max(1);
    Some(if est > u32::MAX as u64 {
        u32::MAX
    } else {
        est as u32
    })
}

/// Parses an NMEA-0183 `$GPGGA` or `$GNGGA` sentence with strict XOR `*XX` checksum verification.
///
/// Returns a [`LocationFix`] with `source = LocationSource::GnssHardware` and `is_mock = false`,
/// or `None` if framing, checksum, fix quality, or coordinate bounds are invalid.
#[allow(dead_code)]
pub fn parse_nmea_gga(sentence: &str) -> Option<LocationFix> {
    let trimmed = sentence.trim();
    let after_dollar = trimmed.strip_prefix('$')?;
    let (body, csum_hex) = after_dollar.split_once('*')?;

    if body.is_empty()
        || body
            .bytes()
            .any(|b| b == b'$' || b == b'*' || b < 0x20 || b > 0x7E)
    {
        return None;
    }
    let expected_csum = parse_hex_u8(csum_hex)?;
    if nmea_checksum(body) != expected_csum {
        return None;
    }

    let mut fields = [""; 16];
    let mut count = 0usize;
    for part in body.split(',') {
        if count >= fields.len() {
            return None;
        }
        fields[count] = part;
        count += 1;
    }
    if count < 11 || count > 15 {
        return None;
    }
    if fields[0] != "GPGGA" && fields[0] != "GNGGA" {
        return None;
    }

    let timestamp_s = parse_nmea_utc_seconds(fields[1])?;
    let lat_e6 = parse_nmea_coord(fields[2], fields[3], 90, 2, "N", "S")?;
    let lon_e6 = parse_nmea_coord(fields[4], fields[5], 180, 3, "E", "W")?;

    // Fix quality: 1..=6 are real GNSS/DGPS/PPS/RTK/DR fixes; 0 is invalid, 7/8 are manual/sim.
    let fix_quality = parse_ascii_u64(fields[6])?;
    if fix_quality == 0 || fix_quality > 6 {
        return None;
    }

    if !fields[7].is_empty() {
        let _sats = parse_ascii_u64(fields[7])?;
    }

    let accuracy_m = parse_hdop_accuracy_m(fields[8])?;
    if !fields[10].is_empty() && fields[10] != "M" && fields[10] != "m" {
        return None;
    }
    let alt_dm = parse_meters_to_dm(fields[9])?;

    LocationFix::from_real_source(
        lat_e6,
        lon_e6,
        alt_dm,
        accuracy_m,
        LocationSource::GnssHardware,
        timestamp_s,
    )
    .ok()
}

/// Pure-integer floor square root for `u128` using monotonically convergent Newton steps.
const fn isqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let shift = (128 - n.leading_zeros() + 1) >> 1;
    let mut x = 1u128 << shift;
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Linearly interpolated `cos(abs_lat)` in Q14 (`16384 == 1.0`) from `COS_DEG_Q14`.
const fn cos_lat_q14(abs_lat_e6: u32) -> u32 {
    let clamped = if abs_lat_e6 > 90_000_000 {
        90_000_000
    } else {
        abs_lat_e6
    };
    let deg = (clamped / 1_000_000) as usize;
    if deg >= 90 {
        return 0;
    }
    let frac = (clamped % 1_000_000) as u64;
    let c0 = COS_DEG_Q14[deg] as u64;
    let c1 = COS_DEG_Q14[deg + 1] as u64;
    let diff = c0 - c1;
    (c0 - (diff * frac + 500_000) / 1_000_000) as u32
}

/// Pure-integer equirectangular surface distance approximation in meters.
///
/// Uses a Q14 cosine lookup table with linear sub-degree interpolation; accurate to
/// better than 1% across city and regional distances with zero floating-point operations.
#[allow(dead_code)]
pub fn distance_meters_approx(lat1_e6: i32, lon1_e6: i32, lat2_e6: i32, lon2_e6: i32) -> u64 {
    let dlat_e6 = (lat2_e6 as i64 - lat1_e6 as i64).unsigned_abs();
    let mut dlon_e6 = (lon2_e6 as i64 - lon1_e6 as i64).unsigned_abs();
    if dlon_e6 > 180_000_000 && dlon_e6 <= 360_000_000 {
        dlon_e6 = 360_000_000 - dlon_e6;
    }

    let mid_lat_e6 = ((lat1_e6 as i64 + lat2_e6 as i64) / 2).unsigned_abs() as u32;
    let cos_q14 = cos_lat_q14(mid_lat_e6) as u128;

    let dy_mm = (dlat_e6 as u128 * ARC_MICROMETERS_PER_E6_DEG + 500) / 1_000;
    let dx_mm =
        (dlon_e6 as u128 * ARC_MICROMETERS_PER_E6_DEG * cos_q14 + (Q14_ONE * 500))
            / (Q14_ONE * 1_000);

    let dist_mm = isqrt_u128(dx_mm * dx_mm + dy_mm * dy_mm);
    ((dist_mm + 500) / 1_000) as u64
}

struct LocationState {
    hardware_fix: Option<LocationFix>,
    mock_fix: Option<LocationFix>,
    mock_enabled: bool,
    mock_audit_count: u64,
    nmea_ingested_count: u64,
    route_waypoints: Vec<(i32, i32, i32)>,
    route_cursor: usize,
    geofences: Vec<Geofence>,
    next_geofence_id: u32,
    monotonic_seq: u64,
}

impl LocationState {
    const fn new() -> Self {
        Self {
            hardware_fix: None,
            mock_fix: None,
            mock_enabled: false,
            mock_audit_count: 0,
            nmea_ingested_count: 0,
            route_waypoints: Vec::new(),
            route_cursor: 0,
            geofences: Vec::new(),
            next_geofence_id: 1,
            monotonic_seq: 0,
        }
    }

    fn next_timestamp_s(&mut self) -> u64 {
        self.monotonic_seq = self.monotonic_seq.saturating_add(1);
        let uptime = pit::uptime_secs();
        if uptime > 0 {
            uptime
        } else {
            self.monotonic_seq
        }
    }
}

/// Thread-safe WMOS CoreLocation manager with transparent developer simulation and geofencing.
#[allow(dead_code)]
pub struct LocationManager {
    state: TicketSpinLock<LocationState>,
}

impl LocationManager {
    /// Creates an empty [`LocationManager`] locked at [`LOCK_LEVEL_DRIVER`].
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            state: TicketSpinLock::with_level(
                LocationState::new(),
                LOCK_LEVEL_DRIVER,
                "core_location",
            ),
        }
    }

    /// Activates transparent developer mock location playback at the requested coordinates.
    ///
    /// Always sets `source = LocationSource::DeveloperSimulation` and `is_mock = true`,
    /// and increments the mock audit counter.
    #[allow(dead_code)]
    pub fn set_mock_location(
        &self,
        lat_e6: i32,
        lon_e6: i32,
        alt_dm: i32,
        accuracy_m: u32,
    ) -> Result<LocationFix, &'static str> {
        validate_coords(lat_e6, lon_e6)?;
        let mut guard = self.state.lock();
        let ts = guard.next_timestamp_s();
        let fix = LocationFix::developer_mock(lat_e6, lon_e6, alt_dm, accuracy_m, ts)?;
        guard.mock_fix = Some(fix);
        guard.mock_enabled = true;
        guard.mock_audit_count = guard.mock_audit_count.saturating_add(1);
        Ok(fix)
    }

    /// Disables developer simulation and restores the latest hardware/network fix.
    #[allow(dead_code)]
    pub fn clear_mock_location(&self) {
        let mut guard = self.state.lock();
        guard.mock_enabled = false;
        guard.mock_fix = None;
    }

    /// Loads GPX-style developer route waypoints `(lat_e6, lon_e6, alt_dm)` for step playback.
    ///
    /// Out-of-bounds waypoints are silently discarded so route stepping never yields invalid coordinates.
    #[allow(dead_code)]
    pub fn load_test_route(&self, waypoints: &[(i32, i32, i32)]) {
        let mut guard = self.state.lock();
        guard.route_waypoints.clear();
        guard.route_waypoints.reserve(waypoints.len());
        for &(lat_e6, lon_e6, alt_dm) in waypoints {
            if validate_coords(lat_e6, lon_e6).is_ok() {
                guard.route_waypoints.push((lat_e6, lon_e6, alt_dm));
            }
        }
        guard.route_cursor = 0;
    }

    /// Advances GPX-style developer route playback by one waypoint and activates simulated output.
    ///
    /// Every emitted fix carries `source = LocationSource::DeveloperSimulation` and `is_mock = true`.
    #[allow(dead_code)]
    pub fn step_test_route(&self) -> Option<LocationFix> {
        let mut guard = self.state.lock();
        let (lat_e6, lon_e6, alt_dm) = *guard.route_waypoints.get(guard.route_cursor)?;
        guard.route_cursor += 1;
        let ts = guard.next_timestamp_s();
        let fix = LocationFix::developer_mock(
            lat_e6,
            lon_e6,
            alt_dm,
            DEFAULT_ROUTE_ACCURACY_M,
            ts,
        )
        .ok()?;
        guard.mock_fix = Some(fix);
        guard.mock_enabled = true;
        guard.mock_audit_count = guard.mock_audit_count.saturating_add(1);
        Some(fix)
    }

    /// Parses and ingests an NMEA-0183 `$GPGGA` / `$GNGGA` hardware sentence.
    ///
    /// Updates the stored hardware fix (`is_mock = false`) without hiding active developer simulation.
    #[allow(dead_code)]
    pub fn ingest_nmea(&self, sentence: &str) -> Result<LocationFix, &'static str> {
        let mut fix = parse_nmea_gga(sentence)
            .ok_or("invalid NMEA-0183 GGA sentence, checksum, or fix quality")?;
        let mut guard = self.state.lock();
        if fix.timestamp_s == 0 {
            fix.timestamp_s = guard.next_timestamp_s();
        }
        guard.hardware_fix = Some(fix);
        guard.nmea_ingested_count = guard.nmea_ingested_count.saturating_add(1);
        Ok(fix)
    }

    /// Records a real Wi-Fi network-assisted location fix (`is_mock = false`).
    #[allow(dead_code)]
    pub fn set_network_fix(
        &self,
        lat_e6: i32,
        lon_e6: i32,
        alt_dm: i32,
        accuracy_m: u32,
    ) -> Result<LocationFix, &'static str> {
        validate_coords(lat_e6, lon_e6)?;
        let mut guard = self.state.lock();
        let ts = guard.next_timestamp_s();
        let fix = LocationFix::from_real_source(
            lat_e6,
            lon_e6,
            alt_dm,
            accuracy_m,
            LocationSource::NetworkWifi,
            ts,
        )?;
        guard.hardware_fix = Some(fix);
        Ok(fix)
    }

    /// Returns the active fix: simulated fix (`is_mock == true`) when simulation is enabled,
    /// otherwise the latest real hardware/network fix (`is_mock == false`).
    #[allow(dead_code)]
    pub fn current_fix(&self) -> Option<LocationFix> {
        let guard = self.state.lock();
        if guard.mock_enabled {
            guard.mock_fix.map(|mut fix| {
                fix.source = LocationSource::DeveloperSimulation;
                fix.is_mock = true;
                fix
            })
        } else {
            guard.hardware_fix
        }
    }

    /// Registers a circular geofence and returns its assigned non-zero identifier.
    #[allow(dead_code)]
    pub fn add_geofence(
        &self,
        name: &str,
        center_lat_e6: i32,
        center_lon_e6: i32,
        radius_m: u32,
    ) -> u32 {
        let mut guard = self.state.lock();
        let id = guard.next_geofence_id;
        guard.next_geofence_id = guard.next_geofence_id.wrapping_add(1).max(1);
        guard.geofences.push(Geofence {
            id,
            name: String::from(name),
            center_lat_e6: center_lat_e6.clamp(LAT_MIN_E6, LAT_MAX_E6),
            center_lon_e6: center_lon_e6.clamp(LON_MIN_E6, LON_MAX_E6),
            radius_m,
            inside: false,
        });
        id
    }

    /// Removes a geofence by identifier, returning `true` if one was removed.
    #[allow(dead_code)]
    pub fn remove_geofence(&self, id: u32) -> bool {
        let mut guard = self.state.lock();
        let before = guard.geofences.len();
        guard.geofences.retain(|g| g.id != id);
        guard.geofences.len() != before
    }

    /// Removes all registered geofences.
    #[allow(dead_code)]
    pub fn clear_geofences(&self) {
        self.state.lock().geofences.clear();
    }

    /// Evaluates all registered geofences against `fix` and returns `(id, entered)` transition events.
    #[allow(dead_code)]
    pub fn evaluate_geofences(&self, fix: &LocationFix) -> Vec<(u32, bool)> {
        let mut guard = self.state.lock();
        let mut events = Vec::new();
        for fence in &mut guard.geofences {
            let dist_m = distance_meters_approx(
                fix.lat_e6,
                fix.lon_e6,
                fence.center_lat_e6,
                fence.center_lon_e6,
            );
            let now_inside = dist_m <= fence.radius_m as u64;
            if now_inside != fence.inside {
                fence.inside = now_inside;
                events.push((fence.id, now_inside));
            }
        }
        events
    }

    /// Returns a transparent snapshot of simulation state, audit counters, and active provenance.
    #[allow(dead_code)]
    pub fn status(&self) -> LocationStatus {
        let guard = self.state.lock();
        let active = if guard.mock_enabled {
            guard.mock_fix
        } else {
            guard.hardware_fix
        };
        let (active_source, is_mock) = match active {
            Some(fix) => (
                fix.source,
                guard.mock_enabled || matches!(fix.source, LocationSource::DeveloperSimulation),
            ),
            None => (LocationSource::None, guard.mock_enabled),
        };
        LocationStatus {
            mock_enabled: guard.mock_enabled,
            mock_audit_count: guard.mock_audit_count,
            nmea_ingested_count: guard.nmea_ingested_count,
            route_len: guard.route_waypoints.len(),
            route_cursor: guard.route_cursor,
            geofence_count: guard.geofences.len(),
            active_source,
            is_mock,
        }
    }

    /// Returns the total number of developer mock fix injections recorded for auditability.
    #[allow(dead_code)]
    pub fn mock_audit_count(&self) -> u64 {
        self.state.lock().mock_audit_count
    }

    /// Returns `true` when developer test simulation is actively overriding hardware fixes.
    #[allow(dead_code)]
    pub fn is_mock_active(&self) -> bool {
        self.state.lock().mock_enabled
    }
}

/// Global system CoreLocation manager instance.
#[allow(dead_code)]
pub static LOCATION_MANAGER: LocationManager = LocationManager::new();

static LOCATION_SELFTEST_OK: AtomicBool = AtomicBool::new(false);

/// Module-level helper delegating to [`LOCATION_MANAGER::set_mock_location`].
#[allow(dead_code)]
pub fn set_mock_location(
    lat_e6: i32,
    lon_e6: i32,
    alt_dm: i32,
    accuracy_m: u32,
) -> Result<LocationFix, &'static str> {
    LOCATION_MANAGER.set_mock_location(lat_e6, lon_e6, alt_dm, accuracy_m)
}

/// Module-level helper delegating to [`LOCATION_MANAGER::clear_mock_location`].
#[allow(dead_code)]
pub fn clear_mock_location() {
    LOCATION_MANAGER.clear_mock_location();
}

/// Module-level helper delegating to [`LOCATION_MANAGER::load_test_route`].
#[allow(dead_code)]
pub fn load_test_route(waypoints: &[(i32, i32, i32)]) {
    LOCATION_MANAGER.load_test_route(waypoints);
}

/// Module-level helper delegating to [`LOCATION_MANAGER::step_test_route`].
#[allow(dead_code)]
pub fn step_test_route() -> Option<LocationFix> {
    LOCATION_MANAGER.step_test_route()
}

/// Module-level helper delegating to [`LOCATION_MANAGER::ingest_nmea`].
#[allow(dead_code)]
pub fn ingest_nmea(sentence: &str) -> Result<LocationFix, &'static str> {
    LOCATION_MANAGER.ingest_nmea(sentence)
}

/// Module-level helper delegating to [`LOCATION_MANAGER::current_fix`].
#[allow(dead_code)]
pub fn current_fix() -> Option<LocationFix> {
    LOCATION_MANAGER.current_fix()
}

/// Module-level helper delegating to [`LOCATION_MANAGER::add_geofence`].
#[allow(dead_code)]
pub fn add_geofence(name: &str, center_lat_e6: i32, center_lon_e6: i32, radius_m: u32) -> u32 {
    LOCATION_MANAGER.add_geofence(name, center_lat_e6, center_lon_e6, radius_m)
}

/// Module-level helper delegating to [`LOCATION_MANAGER::evaluate_geofences`].
#[allow(dead_code)]
pub fn evaluate_geofences(fix: &LocationFix) -> Vec<(u32, bool)> {
    LOCATION_MANAGER.evaluate_geofences(fix)
}

/// Module-level helper delegating to [`LOCATION_MANAGER::status`].
#[allow(dead_code)]
pub fn status() -> LocationStatus {
    LOCATION_MANAGER.status()
}

/// Returns `true` if [`location_selftest`] has passed during this boot.
#[allow(dead_code)]
pub fn is_selftest_ok() -> bool {
    LOCATION_SELFTEST_OK.load(Ordering::Acquire)
}

/// Runs the CoreLocation self-test suite covering NMEA-0183 GGA parsing, checksum rejection,
/// transparent developer mock bounds/invariants, GPX route stepping, geofence ENTER/EXIT
/// transitions, and hardware fix restoration.
#[allow(dead_code)]
pub fn location_selftest() -> bool {
    // 1. Valid NMEA-0183 $GPGGA reference sentence + valid $GNGGA sentence + corrupted checksum rejection.
    let gpgga = "$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*47";
    let Some(hw_gpgga) = parse_nmea_gga(gpgga) else {
        return false;
    };
    if hw_gpgga.lat_e6 != 48_117_300
        || hw_gpgga.lon_e6 != 11_516_667
        || hw_gpgga.alt_dm != 5_454
        || hw_gpgga.accuracy_m != 5
        || hw_gpgga.timestamp_s != 45_319
        || hw_gpgga.source != LocationSource::GnssHardware
        || hw_gpgga.is_mock
        || !hw_gpgga.is_consistent()
    {
        return false;
    }

    let gngga = "$GNGGA,081530,3954.5220,N,11623.8500,E,1,12,0.8,43.5,M,-8.2,M,,*79";
    let Some(hw_gngga) = parse_nmea_gga(gngga) else {
        return false;
    };
    if hw_gngga.lat_e6 != 39_908_700
        || hw_gngga.lon_e6 != 116_397_500
        || hw_gngga.alt_dm != 435
        || hw_gngga.source != LocationSource::GnssHardware
        || hw_gngga.is_mock
    {
        return false;
    }

    // Corrupted checksum (*48 instead of *47) and zero fix quality must both be rejected.
    let bad_csum = "$GPGGA,123519,4807.038,N,01131.000,E,1,08,0.9,545.4,M,46.9,M,,*48";
    let no_fix = "$GPGGA,123519,4807.038,N,01131.000,E,0,00,99.9,0.0,M,0.0,M,,*45";
    if parse_nmea_gga(bad_csum).is_some() || parse_nmea_gga(no_fix).is_some() {
        return false;
    }

    // 2. LocationManager hardware ingest + mock bounds checking + is_mock transparency invariant.
    let mgr = LocationManager::new();
    let Ok(ingested) = mgr.ingest_nmea(gpgga) else {
        return false;
    };
    if ingested != hw_gpgga {
        return false;
    }
    let Some(cur_hw) = mgr.current_fix() else {
        return false;
    };
    if cur_hw.source != LocationSource::GnssHardware || cur_hw.is_mock {
        return false;
    }

    // Out-of-range latitude (91_000_000) and longitude (181_000_000) must be rejected.
    if mgr.set_mock_location(91_000_000, 0, 0, 5).is_ok() {
        return false;
    }
    if mgr.set_mock_location(0, 181_000_000, 0, 5).is_ok() {
        return false;
    }

    // Valid mock fix must enforce DeveloperSimulation + is_mock == true and increment audit count.
    let Ok(mock_fix) = mgr.set_mock_location(39_908_700, 116_397_500, 435, 3) else {
        return false;
    };
    if mock_fix.source != LocationSource::DeveloperSimulation
        || !mock_fix.is_mock
        || !mock_fix.is_consistent()
        || mgr.mock_audit_count() != 1
    {
        return false;
    }
    let Some(cur_mock) = mgr.current_fix() else {
        return false;
    };
    if !cur_mock.is_mock || cur_mock.source != LocationSource::DeveloperSimulation {
        return false;
    }

    // 3. Pure-integer equirectangular distance sanity check (~1 km north and ~1 km east in Beijing).
    let d_north_m = distance_meters_approx(39_908_700, 116_397_500, 39_917_700, 116_397_500);
    let d_east_m = distance_meters_approx(39_908_700, 116_397_500, 39_908_700, 116_409_220);
    if !(990..=1_010).contains(&d_north_m) || !(990..=1_010).contains(&d_east_m) {
        return false;
    }

    // 4. GPX-style route playback & geofence ENTER -> steady -> EXIT -> re-ENTER transitions.
    let fence_id = mgr.add_geofence("Beijing Tiananmen", 39_908_700, 116_397_500, 500);
    if fence_id == 0 {
        return false;
    }
    let route = [
        (39_908_700, 116_397_500, 435), // Step 1: inside center -> ENTER
        (39_909_500, 116_398_000, 440), // Step 2: ~100 m away, still inside -> no event
        (39_920_000, 116_397_500, 450), // Step 3: ~1256 m north, outside -> EXIT
        (39_908_900, 116_397_600, 436), // Step 4: ~24 m away, back inside -> ENTER
    ];
    mgr.load_test_route(&route);

    let Some(s1) = mgr.step_test_route() else {
        return false;
    };
    let Some(s2) = mgr.step_test_route() else {
        return false;
    };
    let Some(s3) = mgr.step_test_route() else {
        return false;
    };
    let Some(s4) = mgr.step_test_route() else {
        return false;
    };
    if mgr.step_test_route().is_some() {
        return false;
    }
    for step in [s1, s2, s3, s4] {
        if step.source != LocationSource::DeveloperSimulation || !step.is_mock {
            return false;
        }
    }

    let ev1 = mgr.evaluate_geofences(&s1);
    let ev2 = mgr.evaluate_geofences(&s2);
    let ev3 = mgr.evaluate_geofences(&s3);
    let ev4 = mgr.evaluate_geofences(&s4);
    if ev1 != [(fence_id, true)]
        || !ev2.is_empty()
        || ev3 != [(fence_id, false)]
        || ev4 != [(fence_id, true)]
    {
        return false;
    }

    // 5. clear_mock_location restores real hardware GNSS fix with is_mock == false.
    mgr.clear_mock_location();
    let Some(restored) = mgr.current_fix() else {
        return false;
    };
    if restored.is_mock
        || restored.source != LocationSource::GnssHardware
        || restored.lat_e6 != hw_gpgga.lat_e6
        || restored.lon_e6 != hw_gpgga.lon_e6
    {
        return false;
    }
    if mgr.is_mock_active() || mgr.mock_audit_count() != 5 {
        return false;
    }

    LOCATION_SELFTEST_OK.store(true, Ordering::Release);
    serial_println!(
        "[wmos] location ok nmea_lat={} nmea_lon={} dist_n={}m dist_e={}m mock_audit={} restored_mock={}",
        hw_gpgga.lat_e6,
        hw_gpgga.lon_e6,
        d_north_m,
        d_east_m,
        mgr.mock_audit_count(),
        restored.is_mock
    );
    true
}
