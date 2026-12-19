#![allow(dead_code)]

//! Industrial Edge & Commercial Digital Signage Kiosk OS subsystem (`iot/edge_kiosk.rs`).
//!
//! Provides three deterministic, `#![no_std]` integer-only building blocks for unattended
//! commercial kiosks and industrial edge gateways:
//! 1. [`PowerSafeStore`]: Dual-slot A/B atomic record journal (`WMOSAB01`) protected by
//!    IEEE 802.3 CRC-32 and an inverted commit trailer so sudden power loss tearing one
//!    slot mid-write always recovers the intact sibling slot cleanly.
//! 2. [`SignageScheduler`]: Offline-resilient playlist scheduler supporting emergency
//!    overrides, 24-hour/wrap-around time windows, and automatic fallback to locally
//!    cached media assets when connectivity drops.
//! 3. [`EdgeRuleEngine`] & [`WatchdogHealth`]: Deterministic integer threshold rule
//!    evaluation with per-rule cooldown suppression and kiosk heartbeat supervision.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::serial_println;

/// 8-byte binary magic header identifying a WMOS dual-slot A/B atomic record.
pub const AB_RECORD_MAGIC: [u8; 8] = *b"WMOSAB01";

/// Fixed binary header size in bytes: magic (8) + generation (8) + payload_len (4) + crc32 (4).
pub const AB_HEADER_LEN: usize = 24;

/// Fixed commit trailer size in bytes: bitwise-inverted CRC-32 (`!crc32`) written last.
pub const AB_TRAILER_LEN: usize = 4;

/// Computes the standard IEEE 802.3 CRC-32 (polynomial `0xEDB8_8320`, matches `zlib.crc32`).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, data)
}

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

fn compute_record_crc32(generation: u64, payload_len: u32, payload: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32_update(crc, &AB_RECORD_MAGIC);
    crc = crc32_update(crc, &generation.to_le_bytes());
    crc = crc32_update(crc, &payload_len.to_le_bytes());
    crc = crc32_update(crc, payload);
    !crc
}

/// Identifies which physical journal slot currently holds the latest committed generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveSlot {
    SlotA,
    SlotB,
}

/// Decoded and CRC-32-verified payload recovered from an A/B atomic slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AtomicSlotRecord {
    pub generation: u64,
    pub crc32: u32,
    pub payload: Vec<u8>,
}

/// Power-loss-safe dual-slot A/B atomic key-value/state store (`WMOSAB01`).
///
/// Each [`PowerSafeStore::commit`] alternates between Slot A and Slot B, leaving the
/// previous committed generation intact while writing the new generation. On recovery,
/// [`PowerSafeStore::recover_from_slots`] selects the highest-generation slot whose
/// magic, length, IEEE CRC-32, and trailing commit marker are all valid.
#[derive(Clone, Debug)]
pub struct PowerSafeStore {
    slot_a: Vec<u8>,
    slot_b: Vec<u8>,
    generation: u64,
    active_slot: ActiveSlot,
}

impl Default for PowerSafeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PowerSafeStore {
    /// Creates an empty dual-slot A/B store starting at generation `0`.
    pub fn new() -> Self {
        Self {
            slot_a: Vec::new(),
            slot_b: Vec::new(),
            generation: 0,
            active_slot: ActiveSlot::SlotB,
        }
    }

    /// Reconstructs a store from persisted raw Slot A and Slot B buffers.
    pub fn from_slots(slot_a: Vec<u8>, slot_b: Vec<u8>) -> Self {
        let rec_a = Self::decode_slot(&slot_a);
        let rec_b = Self::decode_slot(&slot_b);
        let (generation, active_slot) = match (rec_a, rec_b) {
            (Some(a), Some(b)) => {
                if b.generation > a.generation {
                    (b.generation, ActiveSlot::SlotB)
                } else {
                    (a.generation, ActiveSlot::SlotA)
                }
            }
            (Some(a), None) => (a.generation, ActiveSlot::SlotA),
            (None, Some(b)) => (b.generation, ActiveSlot::SlotB),
            (None, None) => (0, ActiveSlot::SlotB),
        };
        Self {
            slot_a,
            slot_b,
            generation,
            active_slot,
        }
    }

    /// Encodes a generation number and payload into the `WMOSAB01` wire format:
    /// `magic[8] || generation_le[8] || payload_len_le[4] || crc32_le[4] || payload || (!crc32)_le[4]`.
    pub fn encode_slot(generation: u64, payload: &[u8]) -> Vec<u8> {
        let payload_len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let bounded = &payload[..payload_len as usize];
        let crc = compute_record_crc32(generation, payload_len, bounded);
        let trailer = !crc;

        let mut out = Vec::with_capacity(AB_HEADER_LEN + bounded.len() + AB_TRAILER_LEN);
        out.extend_from_slice(&AB_RECORD_MAGIC);
        out.extend_from_slice(&generation.to_le_bytes());
        out.extend_from_slice(&payload_len.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(bounded);
        out.extend_from_slice(&trailer.to_le_bytes());
        out
    }

    /// Validates and decodes a raw `WMOSAB01` slot buffer, returning `None` on any
    /// truncation, magic mismatch, payload corruption, or torn commit trailer.
    pub fn decode_slot(raw: &[u8]) -> Option<AtomicSlotRecord> {
        if raw.len() < AB_HEADER_LEN + AB_TRAILER_LEN {
            return None;
        }
        if raw[0..8] != AB_RECORD_MAGIC {
            return None;
        }

        let mut gen_bytes = [0u8; 8];
        gen_bytes.copy_from_slice(&raw[8..16]);
        let generation = u64::from_le_bytes(gen_bytes);

        let mut len_bytes = [0u8; 4];
        len_bytes.copy_from_slice(&raw[16..20]);
        let payload_len_u32 = u32::from_le_bytes(len_bytes);
        let payload_len = payload_len_u32 as usize;

        let mut crc_bytes = [0u8; 4];
        crc_bytes.copy_from_slice(&raw[20..24]);
        let stored_crc = u32::from_le_bytes(crc_bytes);

        let payload_end = AB_HEADER_LEN.checked_add(payload_len)?;
        let trailer_end = payload_end.checked_add(AB_TRAILER_LEN)?;
        if raw.len() < trailer_end {
            return None;
        }

        let payload_slice = &raw[AB_HEADER_LEN..payload_end];
        let mut trailer_bytes = [0u8; 4];
        trailer_bytes.copy_from_slice(&raw[payload_end..trailer_end]);
        let stored_trailer = u32::from_le_bytes(trailer_bytes);

        if stored_trailer != !stored_crc {
            return None;
        }

        let computed_crc = compute_record_crc32(generation, payload_len_u32, payload_slice);
        if computed_crc != stored_crc {
            return None;
        }

        Some(AtomicSlotRecord {
            generation,
            crc32: stored_crc,
            payload: payload_slice.to_vec(),
        })
    }

    /// Atomically commits `payload` to the currently inactive slot and advances generation.
    ///
    /// The previously active slot remains untouched as a power-loss rollback copy.
    pub fn commit(&mut self, payload: &[u8]) -> u64 {
        let next_gen = self.generation.saturating_add(1);
        let encoded = Self::encode_slot(next_gen, payload);
        match self.active_slot {
            ActiveSlot::SlotB => {
                self.slot_a = encoded;
                self.active_slot = ActiveSlot::SlotA;
            }
            ActiveSlot::SlotA => {
                self.slot_b = encoded;
                self.active_slot = ActiveSlot::SlotB;
            }
        }
        self.generation = next_gen;
        next_gen
    }

    /// Selects the highest-generation CRC-32-valid record across `slot_a` and `slot_b`.
    pub fn recover_from_slots(slot_a: &[u8], slot_b: &[u8]) -> Option<AtomicSlotRecord> {
        let rec_a = Self::decode_slot(slot_a);
        let rec_b = Self::decode_slot(slot_b);
        match (rec_a, rec_b) {
            (Some(a), Some(b)) => {
                if b.generation > a.generation {
                    Some(b)
                } else {
                    Some(a)
                }
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    /// Recovers the latest valid record from this store's in-memory A/B slot buffers.
    pub fn recover(&self) -> Option<AtomicSlotRecord> {
        Self::recover_from_slots(&self.slot_a, &self.slot_b)
    }

    /// Returns the raw encoded bytes of Slot A.
    pub fn slot_a(&self) -> &[u8] {
        &self.slot_a
    }

    /// Returns the raw encoded bytes of Slot B.
    pub fn slot_b(&self) -> &[u8] {
        &self.slot_b
    }

    /// Returns mutable access to raw Slot A bytes (for storage I/O or fault injection).
    pub fn slot_a_mut(&mut self) -> &mut Vec<u8> {
        &mut self.slot_a
    }

    /// Returns mutable access to raw Slot B bytes (for storage I/O or fault injection).
    pub fn slot_b_mut(&mut self) -> &mut Vec<u8> {
        &mut self.slot_b
    }

    /// Returns the current committed generation counter.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Returns the slot that received the most recent commit.
    pub fn active_slot(&self) -> ActiveSlot {
        self.active_slot
    }
}

/// Media asset type supported by the commercial digital signage scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignageMediaKind {
    Image,
    Video,
    HtmlCard,
    EmergencyAlert,
}

/// A scheduled signage item with content hash, playback duration, hour window, and cache status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignageItem {
    pub id: String,
    pub uri: String,
    pub kind: SignageMediaKind,
    pub duration_sec: u32,
    pub start_hour: u8,
    pub end_hour: u8,
    pub sha256: [u8; 32],
    pub cached_locally: bool,
}

/// Offline-resilient commercial digital signage playlist scheduler.
#[derive(Clone, Debug)]
pub struct SignageScheduler {
    playlist: Vec<SignageItem>,
    emergency_override: Option<SignageItem>,
}

impl Default for SignageScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl SignageScheduler {
    /// Creates an empty signage scheduler with no active emergency override.
    pub fn new() -> Self {
        Self {
            playlist: Vec::new(),
            emergency_override: None,
        }
    }

    /// Replaces the scheduled playlist with `items`.
    pub fn load_playlist(&mut self, items: Vec<SignageItem>) {
        self.playlist = items;
    }

    /// Sets or clears a high-priority emergency alert that supersedes all scheduled media.
    pub fn set_emergency_override(&mut self, alert: Option<SignageItem>) {
        self.emergency_override = alert;
    }

    /// Returns the currently loaded playlist slice.
    pub fn playlist(&self) -> &[SignageItem] {
        &self.playlist
    }

    /// Returns the active emergency override if set.
    pub fn emergency_override(&self) -> Option<&SignageItem> {
        self.emergency_override.as_ref()
    }

    /// Evaluates whether `hour` (`0..=23`) falls inside `[start_hour, end_hour)`.
    ///
    /// Supports full-day windows (`start_hour == end_hour` or `0..24`) and overnight
    /// wrap-around windows (`start_hour > end_hour`, e.g. `22..6`).
    pub fn is_in_hour_window(hour: u8, start_hour: u8, end_hour: u8) -> bool {
        if hour >= 24 {
            return false;
        }
        if start_hour == end_hour {
            return true;
        }
        if start_hour < end_hour {
            hour >= start_hour && hour < end_hour
        } else {
            hour >= start_hour || hour < end_hour
        }
    }

    /// Selects the active signage item for the given wall-clock `hour`, `elapsed_sec`,
    /// and `network_online` state.
    ///
    /// Precedence:
    /// 1. Emergency override (unconditional).
    /// 2. Items matching the active hour window with `duration_sec > 0`; when
    ///    `network_online` is `false`, restricts selection to `cached_locally == true`.
    pub fn active_item(
        &self,
        hour: u8,
        elapsed_sec: u64,
        network_online: bool,
    ) -> Option<&SignageItem> {
        if let Some(ref alert) = self.emergency_override {
            return Some(alert);
        }

        let mut total_cycle: u64 = 0;
        let mut eligible_count: usize = 0;
        for item in &self.playlist {
            if item.duration_sec == 0 {
                continue;
            }
            if !Self::is_in_hour_window(hour, item.start_hour, item.end_hour) {
                continue;
            }
            if !network_online && !item.cached_locally {
                continue;
            }
            total_cycle = total_cycle.saturating_add(item.duration_sec as u64);
            eligible_count += 1;
        }

        if eligible_count == 0 || total_cycle == 0 {
            return None;
        }

        let slot_pos = elapsed_sec % total_cycle;
        let mut cursor: u64 = 0;
        for item in &self.playlist {
            if item.duration_sec == 0 {
                continue;
            }
            if !Self::is_in_hour_window(hour, item.start_hour, item.end_hour) {
                continue;
            }
            if !network_online && !item.cached_locally {
                continue;
            }
            cursor = cursor.saturating_add(item.duration_sec as u64);
            if slot_pos < cursor {
                return Some(item);
            }
        }

        None
    }
}

/// Integer comparison operator for industrial edge automation rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    Gt,
    Lt,
    Eq,
    Ge,
    Le,
}

impl CompareOp {
    /// Evaluates `value <op> threshold`.
    pub const fn matches(self, value: i32, threshold: i32) -> bool {
        match self {
            Self::Gt => value > threshold,
            Self::Lt => value < threshold,
            Self::Eq => value == threshold,
            Self::Ge => value >= threshold,
            Self::Le => value <= threshold,
        }
    }
}

/// Declarative sensor threshold rule with cooldown rate-limiting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeRule {
    pub id: u32,
    pub sensor_key: String,
    pub op: CompareOp,
    pub threshold: i32,
    pub action_cmd: String,
    pub cooldown_sec: u32,
    pub last_fired_sec: u64,
}

#[derive(Clone, Debug)]
struct ManagedRule {
    rule: EdgeRule,
    has_fired: bool,
}

/// Deterministic industrial edge automation rule engine.
#[derive(Clone, Debug)]
pub struct EdgeRuleEngine {
    entries: Vec<ManagedRule>,
}

impl Default for EdgeRuleEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl EdgeRuleEngine {
    /// Creates an empty rule engine.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Registers a new automation rule.
    pub fn add_rule(&mut self, rule: EdgeRule) {
        let has_fired = rule.last_fired_sec > 0;
        self.entries.push(ManagedRule { rule, has_fired });
    }

    /// Returns the number of registered rules.
    pub fn rule_count(&self) -> usize {
        self.entries.len()
    }

    /// Evaluates all rules matching `sensor_key` against `value` at timestamp `now_sec`.
    ///
    /// Returns the `action_cmd` list of every rule whose predicate matched and whose
    /// cooldown window has elapsed, updating `last_fired_sec` on each triggered rule.
    pub fn evaluate(&mut self, sensor_key: &str, value: i32, now_sec: u64) -> Vec<String> {
        let mut actions = Vec::new();
        for entry in &mut self.entries {
            if entry.rule.sensor_key != sensor_key {
                continue;
            }
            if !entry.rule.op.matches(value, entry.rule.threshold) {
                continue;
            }

            let cooldown_ready = if !entry.has_fired {
                true
            } else {
                match now_sec.checked_sub(entry.rule.last_fired_sec) {
                    Some(elapsed) => elapsed >= entry.rule.cooldown_sec as u64,
                    None => false,
                }
            };

            if cooldown_ready {
                entry.rule.last_fired_sec = now_sec;
                entry.has_fired = true;
                actions.push(entry.rule.action_cmd.clone());
            }
        }
        actions
    }
}

/// Watchdog liveness and fault supervisor for unattended kiosk/edge deployments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchdogHealth {
    timeout_sec: u64,
    last_heartbeat_sec: u64,
    heartbeat_seen: bool,
    fault_count: u32,
}

impl WatchdogHealth {
    /// Creates a watchdog supervisor that flags a fault if `timeout_sec` elapses without a heartbeat.
    pub const fn new(timeout_sec: u64) -> Self {
        Self {
            timeout_sec,
            last_heartbeat_sec: 0,
            heartbeat_seen: false,
            fault_count: 0,
        }
    }

    /// Records a healthy kiosk heartbeat at `now_sec`.
    pub fn heartbeat(&mut self, now_sec: u64) {
        self.last_heartbeat_sec = now_sec;
        self.heartbeat_seen = true;
    }

    /// Returns `true` when at least one heartbeat has been recorded within `timeout_sec`.
    pub fn is_healthy(&self, now_sec: u64) -> bool {
        if !self.heartbeat_seen {
            return false;
        }
        match now_sec.checked_sub(self.last_heartbeat_sec) {
            Some(elapsed) => elapsed <= self.timeout_sec,
            None => false,
        }
    }

    /// Increments the cumulative hardware/software watchdog fault counter.
    pub fn record_fault(&mut self) {
        self.fault_count = self.fault_count.saturating_add(1);
    }

    /// Returns the total recorded fault count.
    pub const fn fault_count(&self) -> u32 {
        self.fault_count
    }

    /// Returns the configured watchdog timeout in seconds.
    pub const fn timeout_sec(&self) -> u64 {
        self.timeout_sec
    }
}

/// Runs end-to-end self-tests for A/B power-loss recovery, offline signage scheduling,
/// and edge automation rules + watchdog supervision.
pub fn edge_kiosk_selftest() -> bool {
    // 0. Verify IEEE 802.3 CRC-32 standard check vector ("123456789" -> 0xCBF43926).
    if crc32_ieee(b"123456789") != 0xCBF4_3926 {
        return false;
    }

    // 1. Power-Loss-Safe Dual-Slot A/B Store tests.
    let mut store = PowerSafeStore::new();
    let payload_v1 = b"playlist=v1;brightness=80;kiosk=lobby-01";
    let payload_v2 = b"playlist=v2;brightness=95;kiosk=lobby-01";
    let payload_v3 = b"playlist=v3;brightness=60;kiosk=lobby-01";

    let gen1 = store.commit(payload_v1);
    if gen1 != 1 || store.active_slot() != ActiveSlot::SlotA {
        return false;
    }
    let gen2 = store.commit(payload_v2);
    if gen2 != 2 || store.active_slot() != ActiveSlot::SlotB {
        return false;
    }

    // Clean recovery chooses highest valid generation (Slot B, gen=2).
    let Some(clean_rec) = store.recover() else {
        return false;
    };
    if clean_rec.generation != 2 || clean_rec.payload != payload_v2 {
        return false;
    }

    // Simulate sudden power cut mid-write tearing Slot B (truncated half-way through payload).
    let slot_a_intact = store.slot_a().to_vec();
    let mut slot_b_torn = store.slot_b().to_vec();
    slot_b_torn.truncate(AB_HEADER_LEN + 6);

    if PowerSafeStore::decode_slot(&slot_b_torn).is_some() {
        return false;
    }
    let Some(rec_after_trunc) = PowerSafeStore::recover_from_slots(&slot_a_intact, &slot_b_torn)
    else {
        return false;
    };
    if rec_after_trunc.generation != 1 || rec_after_trunc.payload != payload_v1 {
        return false;
    }

    // Simulate bit-flip corruption on Slot B without truncation -> must still recover Slot A.
    let mut slot_b_corrupt = store.slot_b().to_vec();
    let flip_idx = AB_HEADER_LEN + 2;
    slot_b_corrupt[flip_idx] ^= 0xFF;
    if PowerSafeStore::decode_slot(&slot_b_corrupt).is_some() {
        return false;
    }
    let Some(rec_after_flip) = PowerSafeStore::recover_from_slots(&slot_a_intact, &slot_b_corrupt)
    else {
        return false;
    };
    if rec_after_flip.generation != 1 || rec_after_flip.payload != payload_v1 {
        return false;
    }

    // Commit gen=3 into Slot A, then tear Slot A -> must recover intact Slot B (gen=2).
    let gen3 = store.commit(payload_v3);
    if gen3 != 3 || store.active_slot() != ActiveSlot::SlotA {
        return false;
    }
    let mut slot_a_torn = store.slot_a().to_vec();
    let trailer_pos = slot_a_torn.len() - 1;
    slot_a_torn[trailer_pos] ^= 0x01;
    let Some(rec_gen2) = PowerSafeStore::recover_from_slots(&slot_a_torn, store.slot_b()) else {
        return false;
    };
    if rec_gen2.generation != 2 || rec_gen2.payload != payload_v2 {
        return false;
    }

    // 2. Offline-Resilient Digital Signage Scheduler tests.
    let mut sched = SignageScheduler::new();
    sched.load_playlist(vec![
        SignageItem {
            id: String::from("morning-cloud-video"),
            uri: String::from("https://cdn.example.com/morning.mp4"),
            kind: SignageMediaKind::Video,
            duration_sec: 15,
            start_hour: 8,
            end_hour: 18,
            sha256: [0x11; 32],
            cached_locally: false,
        },
        SignageItem {
            id: String::from("day-local-banner"),
            uri: String::from("file:///cache/day-banner.png"),
            kind: SignageMediaKind::Image,
            duration_sec: 10,
            start_hour: 8,
            end_hour: 18,
            sha256: [0x22; 32],
            cached_locally: true,
        },
        SignageItem {
            id: String::from("night-html-card"),
            uri: String::from("file:///cache/night.html"),
            kind: SignageMediaKind::HtmlCard,
            duration_sec: 20,
            start_hour: 22,
            end_hour: 6,
            sha256: [0x33; 32],
            cached_locally: true,
        },
    ]);

    // Online during daytime (hour 10): cycle is 15s cloud video + 10s local banner = 25s.
    let Some(item_t5) = sched.active_item(10, 5, true) else {
        return false;
    };
    if item_t5.id != "morning-cloud-video" {
        return false;
    }
    let Some(item_t18) = sched.active_item(10, 18, true) else {
        return false;
    };
    if item_t18.id != "day-local-banner" {
        return false;
    }

    // Offline during daytime (hour 10): cloud video excluded -> falls back to locally cached banner.
    let Some(item_offline) = sched.active_item(10, 5, false) else {
        return false;
    };
    if item_offline.id != "day-local-banner" {
        return false;
    }

    // Overnight wrap-around window (22..6): active at 23 and 2, inactive at 19.
    let Some(item_night_23) = sched.active_item(23, 0, false) else {
        return false;
    };
    if item_night_23.id != "night-html-card" {
        return false;
    }
    let Some(item_night_2) = sched.active_item(2, 7, false) else {
        return false;
    };
    if item_night_2.id != "night-html-card" {
        return false;
    }
    if sched.active_item(19, 0, true).is_some() {
        return false;
    }

    // Emergency override takes absolute priority even offline and outside normal hours.
    sched.set_emergency_override(Some(SignageItem {
        id: String::from("evac-alert-01"),
        uri: String::from("file:///cache/evac.png"),
        kind: SignageMediaKind::EmergencyAlert,
        duration_sec: 60,
        start_hour: 0,
        end_hour: 24,
        sha256: [0xEE; 32],
        cached_locally: true,
    }));
    let Some(alert_item) = sched.active_item(19, 0, false) else {
        return false;
    };
    if alert_item.id != "evac-alert-01" || alert_item.kind != SignageMediaKind::EmergencyAlert {
        return false;
    }
    sched.set_emergency_override(None);
    if sched.active_item(19, 0, false).is_some() {
        return false;
    }

    // 3. Industrial Edge Automation Rule Engine & Watchdog Health tests.
    let mut engine = EdgeRuleEngine::new();
    engine.add_rule(EdgeRule {
        id: 1,
        sensor_key: String::from("cabinet_temp_c"),
        op: CompareOp::Ge,
        threshold: 65,
        action_cmd: String::from("FAN_MAX"),
        cooldown_sec: 60,
        last_fired_sec: 0,
    });
    engine.add_rule(EdgeRule {
        id: 2,
        sensor_key: String::from("door_open"),
        op: CompareOp::Eq,
        threshold: 1,
        action_cmd: String::from("ALERT_SECURITY"),
        cooldown_sec: 30,
        last_fired_sec: 0,
    });
    engine.add_rule(EdgeRule {
        id: 3,
        sensor_key: String::from("voltage_mv"),
        op: CompareOp::Lt,
        threshold: 11200,
        action_cmd: String::from("UPS_SAFE_FLUSH"),
        cooldown_sec: 120,
        last_fired_sec: 0,
    });

    // Below threshold -> no trigger.
    if !engine.evaluate("cabinet_temp_c", 64, 10).is_empty() {
        return false;
    }
    // Threshold met at t=10 -> triggers even when t < cooldown_sec (first firing).
    let fired1 = engine.evaluate("cabinet_temp_c", 65, 10);
    if fired1.len() != 1 || fired1[0] != "FAN_MAX" {
        return false;
    }
    // Within 60s cooldown (t=45) -> suppressed.
    if !engine.evaluate("cabinet_temp_c", 72, 45).is_empty() {
        return false;
    }
    // Cooldown elapsed (t=70 == 10 + 60) -> fires again.
    let fired2 = engine.evaluate("cabinet_temp_c", 70, 70);
    if fired2.len() != 1 || fired2[0] != "FAN_MAX" {
        return false;
    }
    // Independent sensor triggers cleanly.
    let fired_ups = engine.evaluate("voltage_mv", 10800, 75);
    if fired_ups.len() != 1 || fired_ups[0] != "UPS_SAFE_FLUSH" {
        return false;
    }

    // Watchdog liveness verification.
    let mut wdt = WatchdogHealth::new(30);
    if wdt.is_healthy(0) {
        return false;
    }
    wdt.heartbeat(100);
    if !wdt.is_healthy(130) || wdt.is_healthy(131) {
        return false;
    }
    wdt.record_fault();
    if wdt.fault_count() != 1 {
        return false;
    }

    serial_println!("[wmos] edge_kiosk selftest ok ab_powerloss=ok signage=ok rules=ok");
    true
}
