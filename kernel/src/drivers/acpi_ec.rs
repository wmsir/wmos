//! ACPI Embedded Controller (EC) Battery, Backlight, and S3 Suspend/Resume Driver (`drivers/acpi_ec.rs`).
//!
//! Implements standard ACPI Embedded Controller port I/O (`EC_DATA = 0x62`, `EC_CMD_SC = 0x66`)
//! with strict bounded spin timeouts and floating-bus (`0xFF`) detection so virtual machines
//! without a hardware EC (such as default QEMU PC/Q35) never hang. Also provides laptop
//! battery telemetry, display backlight control, and S3 suspend/resume state preservation
//! (8259 PIC masks, CMOS RTC timestamp, PIT ticks, and backlight restoration).

use alloc::vec;
use alloc::vec::Vec;

use crate::arch::acpi;
use crate::arch::aml::{
    self, AcpiThermalReading, AmlNamespace, REGION_EMBEDDED_CONTROL, aml_emit_device,
    aml_emit_dword, aml_emit_field, aml_emit_if_else, aml_emit_int, aml_emit_method,
    aml_emit_name, aml_emit_opregion, aml_emit_package, aml_emit_scope, aml_emit_thermal_zone,
    aml_emit_while, aml_wrap_dsdt, encode_eisa_id, parse_aml_table,
};
use crate::arch::io::{inb, io_wait, outb};
use crate::arch::pit;
use crate::arch::rtc;
use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_DRIVER};
use crate::serial_println;

/// ACPI Embedded Controller Data Port (`0x62`).
#[allow(dead_code)]
pub const EC_DATA: u16 = 0x62;
/// ACPI Embedded Controller Command / Status Port (`0x66`).
#[allow(dead_code)]
pub const EC_CMD_SC: u16 = 0x66;

/// EC Status Register bit 0: Output Buffer Full (data ready to read from `EC_DATA`).
#[allow(dead_code)]
pub const OBF: u8 = 0x01;
/// EC Status Register bit 1: Input Buffer Full (host must wait before writing).
#[allow(dead_code)]
pub const IBF: u8 = 0x02;
/// EC Status Register bit 4: Burst Mode Enabled.
#[allow(dead_code)]
pub const EC_BURST: u8 = 0x10;
/// EC Status Register bit 5: SCI Event Pending.
#[allow(dead_code)]
pub const EC_SCI_EVT: u8 = 0x20;

/// EC Command: Read Embedded Controller (`0x80`).
#[allow(dead_code)]
pub const RD_EC: u8 = 0x80;
/// EC Command: Write Embedded Controller (`0x81`).
#[allow(dead_code)]
pub const WR_EC: u8 = 0x81;
/// EC Command: Burst Enable (`0x82`).
#[allow(dead_code)]
pub const BE_EC: u8 = 0x82;
/// EC Command: Burst Disable (`0x83`).
#[allow(dead_code)]
pub const BD_EC: u8 = 0x83;
/// EC Command: Query Embedded Controller (`0x84`).
#[allow(dead_code)]
pub const QR_EC: u8 = 0x84;

const EC_SPIN_TIMEOUT: usize = 4096;
const PIC1_DATA: u16 = 0x21;
const PIC2_DATA: u16 = 0xA1;
const S3_TOKEN_MAGIC: u32 = 0x574D_5333; // "WMS3"

// Conventional laptop EC address space offsets for battery and backlight telemetry.
const EC_REG_POWER_FLAGS: u8 = 0x10;
const EC_REG_BAT_CAPACITY: u8 = 0x11;
const EC_REG_BAT_VOLT_LO: u8 = 0x12;
const EC_REG_BAT_VOLT_HI: u8 = 0x13;
const EC_REG_BAT_RATE_LO: u8 = 0x14;
const EC_REG_BAT_RATE_HI: u8 = 0x15;
const EC_REG_BACKLIGHT: u8 = 0x20;

/// Laptop battery and AC adapter telemetry snapshot.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryStatus {
    pub present: bool,
    pub ac_online: bool,
    pub capacity_pct: u8,
    pub voltage_mv: u32,
    pub rate_mw: u32,
    pub charging: bool,
}

impl BatteryStatus {
    const fn default_ac() -> Self {
        Self {
            present: false,
            ac_online: true,
            capacity_pct: 100,
            voltage_mv: 12_600,
            rate_mw: 0,
            charging: false,
        }
    }
}

/// Panel backlight brightness state.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BacklightState {
    pub level_pct: u8,
    pub max_level: u8,
}

impl BacklightState {
    const fn default_state() -> Self {
        Self {
            level_pct: 85,
            max_level: 100,
        }
    }
}

/// ACPI S3 suspend/resume capability and lifecycle telemetry.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SleepState {
    pub s3_supported: bool,
    pub suspend_count: u32,
    pub last_resume_ticks: u64,
}

impl SleepState {
    const fn default_state() -> Self {
        Self {
            s3_supported: false,
            suspend_count: 0,
            last_resume_ticks: 0,
        }
    }
}

/// Combined ACPI EC probe and subsystem state snapshot.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AcpiEcStatus {
    pub ec_present: bool,
    pub status_reg: u8,
    pub battery: BatteryStatus,
    pub backlight: BacklightState,
    pub sleep: SleepState,
}

/// Saved hardware interrupt mask, RTC, and backlight context returned by [`prepare_s3_suspend`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S3ResumeToken {
    pub magic: u32,
    pub seq: u32,
    pub pic1_mask: u8,
    pub pic2_mask: u8,
    pub saved_backlight_pct: u8,
    pub suspend_ticks: u64,
    pub suspend_rtc_unix: i64,
    pub pm1a_cnt_blk: u16,
    pub active: bool,
}

impl S3ResumeToken {
    /// Creates an inactive placeholder token prior to suspend entry.
    #[allow(dead_code)]
    pub const fn inactive() -> Self {
        Self {
            magic: 0,
            seq: 0,
            pic1_mask: 0,
            pic2_mask: 0,
            saved_backlight_pct: 0,
            suspend_ticks: 0,
            suspend_rtc_unix: 0,
            pm1a_cnt_blk: 0,
            active: false,
        }
    }
}

struct EcDriverState {
    initialized: bool,
    ec_present: bool,
    status_reg: u8,
    battery: BatteryStatus,
    backlight: BacklightState,
    sleep: SleepState,
    pending_s3_seq: Option<u32>,
    next_s3_seq: u32,
}

impl EcDriverState {
    const fn new() -> Self {
        Self {
            initialized: false,
            ec_present: false,
            status_reg: 0xFF,
            battery: BatteryStatus::default_ac(),
            backlight: BacklightState::default_state(),
            sleep: SleepState::default_state(),
            pending_s3_seq: None,
            next_s3_seq: 1,
        }
    }
}

static EC_STATE: TicketSpinLock<EcDriverState> =
    TicketSpinLock::with_level(EcDriverState::new(), LOCK_LEVEL_DRIVER, "acpi_ec");

#[inline]
fn ec_status_raw() -> u8 {
    unsafe { inb(EC_CMD_SC) }
}

fn ec_wait_ibf_clear() -> bool {
    for _ in 0..EC_SPIN_TIMEOUT {
        let st = ec_status_raw();
        if st == 0xFF {
            return false;
        }
        if (st & IBF) == 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

fn ec_wait_obf_set() -> bool {
    for _ in 0..EC_SPIN_TIMEOUT {
        let st = ec_status_raw();
        if st == 0xFF {
            return false;
        }
        if (st & OBF) != 0 {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Reads a single byte from ACPI EC address space with bounded timeout.
///
/// Returns `None` immediately when the EC port floats (`0xFF`) or when the spin timeout expires.
#[allow(dead_code)]
pub fn ec_read_byte(addr: u8) -> Option<u8> {
    let initial = ec_status_raw();
    if initial == 0xFF {
        return None;
    }
    // Drain any stale output byte before issuing a new read transaction.
    if (initial & OBF) != 0 {
        let _ = unsafe { inb(EC_DATA) };
    }
    if !ec_wait_ibf_clear() {
        return None;
    }
    unsafe {
        outb(EC_CMD_SC, RD_EC);
    }
    if !ec_wait_ibf_clear() {
        return None;
    }
    unsafe {
        outb(EC_DATA, addr);
    }
    if !ec_wait_obf_set() {
        return None;
    }
    Some(unsafe { inb(EC_DATA) })
}

/// Writes a single byte into ACPI EC address space with bounded timeout.
///
/// Returns `false` if no hardware EC responds or the spin timeout expires.
#[allow(dead_code)]
pub fn ec_write_byte(addr: u8, val: u8) -> bool {
    if ec_status_raw() == 0xFF {
        return false;
    }
    if !ec_wait_ibf_clear() {
        return false;
    }
    unsafe {
        outb(EC_CMD_SC, WR_EC);
    }
    if !ec_wait_ibf_clear() {
        return false;
    }
    unsafe {
        outb(EC_DATA, addr);
    }
    if !ec_wait_ibf_clear() {
        return false;
    }
    unsafe {
        outb(EC_DATA, val);
    }
    ec_wait_ibf_clear()
}

fn read_hw_battery() -> Option<BatteryStatus> {
    let flags = ec_read_byte(EC_REG_POWER_FLAGS)?;
    let cap_raw = ec_read_byte(EC_REG_BAT_CAPACITY)?;
    let volt_lo = ec_read_byte(EC_REG_BAT_VOLT_LO)?;
    let volt_hi = ec_read_byte(EC_REG_BAT_VOLT_HI)?;
    let rate_lo = ec_read_byte(EC_REG_BAT_RATE_LO)?;
    let rate_hi = ec_read_byte(EC_REG_BAT_RATE_HI)?;

    let ac_online = (flags & 0x01) != 0;
    let present = (flags & 0x02) != 0;
    let charging = (flags & 0x04) != 0;
    let capacity_pct = if cap_raw <= 100 { cap_raw } else { 100 };
    let voltage_mv = u16::from_le_bytes([volt_lo, volt_hi]) as u32;
    let rate_mw = u16::from_le_bytes([rate_lo, rate_hi]) as u32;

    Some(BatteryStatus {
        present,
        ac_online: ac_online || !present,
        capacity_pct,
        voltage_mv: if voltage_mv == 0 { 12_600 } else { voltage_mv },
        rate_mw,
        charging,
    })
}

/// Probes the ACPI Embedded Controller (`0x62`/`0x66`) and initializes battery, backlight, and S3 state.
#[allow(dead_code)]
pub fn init() -> AcpiEcStatus {
    let status_reg = ec_status_raw();
    let hw_battery = if status_reg != 0xFF && ec_wait_ibf_clear() {
        read_hw_battery()
    } else {
        None
    };
    let ec_present = hw_battery.is_some();
    let fadt = acpi::power_info();
    let s3_supported = fadt.map_or(true, |p| p.pm1a_cnt_blk != 0 || p.has_s5);

    let mut st = EC_STATE.lock();
    st.initialized = true;
    st.ec_present = ec_present;
    st.status_reg = status_reg;
    if let Some(bat) = hw_battery {
        st.battery = bat;
    } else {
        st.battery = BatteryStatus::default_ac();
    }
    if ec_present {
        if let Some(bl) = ec_read_byte(EC_REG_BACKLIGHT) {
            st.backlight.level_pct = bl.min(st.backlight.max_level);
        }
    }
    st.sleep.s3_supported = s3_supported;
    let init_bl = st.backlight.level_pct;
    let snapshot = AcpiEcStatus {
        ec_present: st.ec_present,
        status_reg: st.status_reg,
        battery: st.battery,
        backlight: st.backlight,
        sleep: st.sleep,
    };
    drop(st);

    {
        let mut bank = EC_REGISTER_SPACE.lock();
        bank.hw_ec_online = ec_present;
        bank.regs[EC_REG_BACKLIGHT as usize] = init_bl;
        if init_bl > 0 {
            bank.last_nonzero_bl = init_bl;
        }
    }
    connect_ec_aml_bridge();

    snapshot
}

/// Returns the cached ACPI EC, battery, backlight, and sleep status snapshot.
#[allow(dead_code)]
pub fn status() -> AcpiEcStatus {
    let st = EC_STATE.lock();
    AcpiEcStatus {
        ec_present: st.ec_present,
        status_reg: st.status_reg,
        battery: st.battery,
        backlight: st.backlight,
        sleep: st.sleep,
    }
}

/// Returns the current battery telemetry, refreshing from hardware EC when present.
#[allow(dead_code)]
pub fn battery_status() -> BatteryStatus {
    let ec_present = { EC_STATE.lock().ec_present };
    if ec_present {
        if let Some(live) = read_hw_battery() {
            let mut st = EC_STATE.lock();
            st.battery = live;
            return live;
        }
    }
    EC_STATE.lock().battery
}

/// Returns the current display backlight brightness state.
#[allow(dead_code)]
pub fn backlight_state() -> BacklightState {
    EC_STATE.lock().backlight
}

/// Sets the display backlight percentage (`0..=100`), writing to the EC when present, and returns the clamped value.
#[allow(dead_code)]
pub fn set_backlight(pct: u8) -> u8 {
    let (clamped, ec_present) = {
        let mut st = EC_STATE.lock();
        let clamped = pct.min(st.backlight.max_level);
        st.backlight.level_pct = clamped;
        (clamped, st.ec_present)
    };
    {
        let mut bank = EC_REGISTER_SPACE.lock();
        bank.regs[EC_REG_BACKLIGHT as usize] = clamped;
        if clamped > 0 {
            bank.last_nonzero_bl = clamped;
        }
    }
    if ec_present {
        let _ = ec_write_byte(EC_REG_BACKLIGHT, clamped);
    }
    clamped
}

/// Returns the current ACPI S3 sleep capability and resume statistics.
#[allow(dead_code)]
pub fn sleep_state() -> SleepState {
    EC_STATE.lock().sleep
}

/// Saves 8259 PIC interrupt masks, CMOS RTC timestamp, PIT ticks, and backlight state before entering S3 sleep.
///
/// Safe for both S3 dry-run self-tests and real ACPI S3 suspend transitions; pair with [`complete_s3_resume`].
#[allow(dead_code)]
pub fn prepare_s3_suspend() -> S3ResumeToken {
    let suspend_ticks = pit::ticks();
    let suspend_rtc_unix = rtc::unix_timestamp();
    let pm1a_cnt_blk = acpi::power_info().map_or(0, |p| p.pm1a_cnt_blk);

    let (pic1_mask, pic2_mask) = unsafe {
        let m1 = inb(PIC1_DATA);
        let m2 = inb(PIC2_DATA);
        // Mask legacy 8259 PIC IRQ lines cleanly for suspend entry.
        outb(PIC1_DATA, 0xFF);
        io_wait();
        outb(PIC2_DATA, 0xFF);
        io_wait();
        (m1, m2)
    };

    let (seq, saved_backlight_pct, ec_present) = {
        let mut st = EC_STATE.lock();
        let seq = st.next_s3_seq;
        st.next_s3_seq = st.next_s3_seq.wrapping_add(1).max(1);
        let saved_bl = st.backlight.level_pct;
        st.backlight.level_pct = 0;
        st.pending_s3_seq = Some(seq);
        (seq, saved_bl, st.ec_present)
    };

    if ec_present {
        let _ = ec_write_byte(EC_REG_BACKLIGHT, 0);
    }

    S3ResumeToken {
        magic: S3_TOKEN_MAGIC,
        seq,
        pic1_mask,
        pic2_mask,
        saved_backlight_pct,
        suspend_ticks,
        suspend_rtc_unix,
        pm1a_cnt_blk,
        active: true,
    }
}

/// Restores interrupt masks, backlight brightness, and RTC/PIT resume telemetry from an [`S3ResumeToken`].
///
/// Rejects invalid, inactive, or replayed tokens by returning `false`.
#[allow(dead_code)]
pub fn complete_s3_resume(token: S3ResumeToken) -> bool {
    if token.magic != S3_TOKEN_MAGIC || !token.active {
        return false;
    }

    let ec_present = {
        let mut st = EC_STATE.lock();
        if st.pending_s3_seq != Some(token.seq) {
            return false;
        }
        st.pending_s3_seq = None;
        let restored_bl = token.saved_backlight_pct.min(st.backlight.max_level);
        st.backlight.level_pct = restored_bl;
        st.sleep.suspend_count = st.sleep.suspend_count.saturating_add(1);
        st.sleep.last_resume_ticks = pit::ticks();
        st.ec_present
    };

    // Restore saved 8259 PIC interrupt masks immediately.
    unsafe {
        outb(PIC1_DATA, token.pic1_mask);
        io_wait();
        outb(PIC2_DATA, token.pic2_mask);
        io_wait();
    }

    if ec_present {
        let _ = ec_write_byte(EC_REG_BACKLIGHT, token.saved_backlight_pct);
    }

    // Verify RTC remains readable post-resume.
    let _resumed_rtc = rtc::unix_timestamp();
    true
}

/// Ring capacity for [`BatteryDischargeTracker`] telemetry samples.
#[allow(dead_code)]
pub const BATTERY_SAMPLE_RING_LEN: usize = 16;

/// Pure-integer ring buffer of `(ts_sec, mah_remaining)` samples that computes live battery
/// discharge power in `mW` and remaining runtime ETA in minutes without floating-point math.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatteryDischargeTracker {
    samples: [(u64, u32); BATTERY_SAMPLE_RING_LEN],
    head: usize,
    len: usize,
    voltage_mv: u32,
}

impl Default for BatteryDischargeTracker {
    fn default() -> Self {
        Self::new(11_400)
    }
}

impl BatteryDischargeTracker {
    /// Creates an empty battery discharge tracker with nominal pack voltage `voltage_mv`.
    #[allow(dead_code)]
    pub const fn new(voltage_mv: u32) -> Self {
        Self {
            samples: [(0, 0); BATTERY_SAMPLE_RING_LEN],
            head: 0,
            len: 0,
            voltage_mv: if voltage_mv == 0 { 11_400 } else { voltage_mv },
        }
    }

    /// Clears all recorded samples while keeping the configured nominal pack voltage.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        self.samples = [(0, 0); BATTERY_SAMPLE_RING_LEN];
        self.head = 0;
        self.len = 0;
    }

    /// Updates the pack voltage in millivolts used for `mW` power calculation.
    #[allow(dead_code)]
    pub fn set_voltage_mv(&mut self, voltage_mv: u32) {
        if voltage_mv > 0 {
            self.voltage_mv = voltage_mv;
        }
    }

    /// Records a new `(ts_sec, mah_remaining)` sample into the circular ring buffer.
    #[allow(dead_code)]
    pub fn record_sample(&mut self, ts_sec: u64, mah_remaining: u32) {
        self.samples[self.head] = (ts_sec, mah_remaining);
        self.head = (self.head + 1) % BATTERY_SAMPLE_RING_LEN;
        if self.len < BATTERY_SAMPLE_RING_LEN {
            self.len += 1;
        }
    }

    /// Returns the number of samples currently stored in the ring (`0..=16`).
    #[allow(dead_code)]
    pub const fn sample_count(&self) -> usize {
        self.len
    }

    fn window_endpoints(&self) -> Option<((u64, u32), (u64, u32))> {
        if self.len < 2 {
            return None;
        }
        let newest_idx = (self.head + BATTERY_SAMPLE_RING_LEN - 1) % BATTERY_SAMPLE_RING_LEN;
        let oldest_idx = if self.len < BATTERY_SAMPLE_RING_LEN {
            0
        } else {
            self.head
        };
        Some((self.samples[oldest_idx], self.samples[newest_idx]))
    }

    /// Computes average discharge power in milliwatts (`mW`) across the sample ring.
    /// Returns `0` when fewer than 2 samples exist, time did not advance, or the battery is not draining.
    #[allow(dead_code)]
    pub fn discharge_rate_mw(&self) -> u32 {
        let Some(((t0, mah0), (t1, mah1))) = self.window_endpoints() else {
            return 0;
        };
        let dt_sec = t1.saturating_sub(t0);
        if dt_sec == 0 || mah1 >= mah0 {
            return 0;
        }
        let delta_mah = (mah0 - mah1) as u128;
        let num = delta_mah * 18u128 * (self.voltage_mv as u128);
        let den = (dt_sec as u128) * 5u128;
        ((num + den / 2) / den).min(u32::MAX as u128) as u32
    }

    /// Estimates remaining battery runtime in minutes using pure-integer ratio math.
    /// Returns `None` if the battery is not actively discharging or insufficient samples exist.
    #[allow(dead_code)]
    pub fn eta_minutes(&self) -> Option<u32> {
        let ((t0, mah0), (t1, mah1)) = self.window_endpoints()?;
        let dt_sec = t1.saturating_sub(t0);
        if dt_sec == 0 || mah1 >= mah0 {
            return None;
        }
        if mah1 == 0 {
            return Some(0);
        }
        let delta_mah = (mah0 - mah1) as u128;
        let num = (mah1 as u128) * (dt_sec as u128);
        let den = delta_mah * 60u128;
        Some(((num + den / 2) / den).min(u32::MAX as u128) as u32)
    }
}

/// Laptop lid-close power management policy.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LidPolicy {
    SleepS3,
    SleepS0ix,
    LockOnly,
    Ignore,
}

/// Saved system device state carried across lid-close S3/S0ix suspend and resume transitions.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SuspendResumeContext {
    pub saved_backlight_pct: u8,
    pub saved_display_count: u8,
    pub saved_audio_muted: bool,
    pub saved_nic_up: bool,
    pub s3_token: S3ResumeToken,
    pub lid_closed: bool,
}

impl SuspendResumeContext {
    /// Creates an awake [`SuspendResumeContext`] capturing current backlight and device flags.
    #[allow(dead_code)]
    pub fn new(display_count: u8, audio_muted: bool, nic_up: bool) -> Self {
        Self {
            saved_backlight_pct: backlight_state().level_pct,
            saved_display_count: display_count,
            saved_audio_muted: audio_muted,
            saved_nic_up: nic_up,
            s3_token: S3ResumeToken::inactive(),
            lid_closed: false,
        }
    }
}

fn prepare_s0ix_suspend() -> S3ResumeToken {
    let suspend_ticks = pit::ticks();
    let suspend_rtc_unix = rtc::unix_timestamp();
    let pm1a_cnt_blk = acpi::power_info().map_or(0, |p| p.pm1a_cnt_blk);
    // S0ix Modern Standby keeps wake-capable IRQ lines intact while snapshotting PIC masks.
    let (pic1_mask, pic2_mask) = unsafe { (inb(PIC1_DATA), inb(PIC2_DATA)) };

    let (seq, saved_backlight_pct, ec_present) = {
        let mut st = EC_STATE.lock();
        let seq = st.next_s3_seq;
        st.next_s3_seq = st.next_s3_seq.wrapping_add(1).max(1);
        let saved_bl = st.backlight.level_pct;
        st.backlight.level_pct = 0;
        st.pending_s3_seq = Some(seq);
        (seq, saved_bl, st.ec_present)
    };

    if ec_present {
        let _ = ec_write_byte(EC_REG_BACKLIGHT, 0);
    }

    S3ResumeToken {
        magic: S3_TOKEN_MAGIC,
        seq,
        pic1_mask,
        pic2_mask,
        saved_backlight_pct,
        suspend_ticks,
        suspend_rtc_unix,
        pm1a_cnt_blk,
        active: true,
    }
}

fn complete_s0ix_resume(token: S3ResumeToken) -> bool {
    if token.magic != S3_TOKEN_MAGIC || !token.active {
        return false;
    }
    let ec_present = {
        let mut st = EC_STATE.lock();
        if st.pending_s3_seq != Some(token.seq) {
            return false;
        }
        st.pending_s3_seq = None;
        let restored_bl = token.saved_backlight_pct.min(st.backlight.max_level);
        st.backlight.level_pct = restored_bl;
        st.sleep.suspend_count = st.sleep.suspend_count.saturating_add(1);
        st.sleep.last_resume_ticks = pit::ticks();
        st.ec_present
    };
    if ec_present {
        let _ = ec_write_byte(EC_REG_BACKLIGHT, token.saved_backlight_pct);
    }
    let _resumed_rtc = rtc::unix_timestamp();
    true
}

/// Handles a laptop lid close/open ACPI event under `policy`, preserving and verifying S3/S0ix
/// suspend/resume state inside `ctx`.
#[allow(dead_code)]
pub fn handle_lid_event(
    closed: bool,
    policy: LidPolicy,
    ctx: &mut SuspendResumeContext,
) -> &'static str {
    match policy {
        LidPolicy::Ignore => {
            ctx.lid_closed = closed;
            if closed {
                "lid_ignored_closed"
            } else {
                "lid_ignored_open"
            }
        }
        LidPolicy::LockOnly => {
            ctx.lid_closed = closed;
            if closed {
                ctx.saved_backlight_pct = backlight_state().level_pct;
                let _ = set_backlight(0);
                "screen_locked_lid_closed"
            } else {
                let _ = set_backlight(ctx.saved_backlight_pct);
                "screen_unlocked_lid_open"
            }
        }
        LidPolicy::SleepS3 => {
            if closed {
                if ctx.lid_closed && ctx.s3_token.active {
                    return "s3_already_suspended";
                }
                ctx.saved_backlight_pct = backlight_state().level_pct;
                ctx.s3_token = prepare_s3_suspend();
                ctx.lid_closed = true;
                "s3_suspended"
            } else {
                if !ctx.s3_token.active {
                    ctx.lid_closed = false;
                    return "s3_not_suspended";
                }
                let ok = complete_s3_resume(ctx.s3_token);
                ctx.s3_token.active = false;
                ctx.lid_closed = false;
                if ok {
                    "s3_resumed"
                } else {
                    "s3_resume_failed"
                }
            }
        }
        LidPolicy::SleepS0ix => {
            if closed {
                if ctx.lid_closed && ctx.s3_token.active {
                    return "s0ix_already_suspended";
                }
                ctx.saved_backlight_pct = backlight_state().level_pct;
                ctx.s3_token = prepare_s0ix_suspend();
                ctx.lid_closed = true;
                "s0ix_suspended"
            } else {
                if !ctx.s3_token.active {
                    ctx.lid_closed = false;
                    return "s0ix_not_suspended";
                }
                let ok = complete_s0ix_resume(ctx.s3_token);
                ctx.s3_token.active = false;
                ctx.lid_closed = false;
                if ok {
                    "s0ix_resumed"
                } else {
                    "s0ix_resume_failed"
                }
            }
        }
    }
}

/// Computes a pure-integer perceptual quadratic gamma PWM duty cycle (`0..=max_pwm`) for
/// backlight brightness `pct` (`0..=100`).
///
/// Maps `0% -> 0`, `50% -> ~25%` of `max_pwm`, `100% -> max_pwm`, and is strictly monotonic
/// across `0..=100` for every PWM counter range `max_pwm >= 100`.
#[allow(dead_code)]
pub fn perceptual_backlight_pwm(pct: u8, max_pwm: u16) -> u16 {
    if pct == 0 || max_pwm == 0 {
        return 0;
    }
    let p = pct.min(100) as u64;
    let m = max_pwm as u64;
    if p == 100 {
        return max_pwm;
    }
    let quad = (p * p * m + 5_000) / 10_000;
    if m >= 100 {
        quad.max(p).min(m) as u16
    } else {
        quad.min(m) as u16
    }
}

/// Self-test verifying bounded EC probe, battery snapshot, backlight clamping, and S3 dry-run suspend/resume.
#[allow(dead_code)]
pub fn acpi_ec_selftest() -> bool {
    let ec_st = init();
    let bat = battery_status();
    if bat.capacity_pct > 100 || bat.voltage_mv == 0 {
        return false;
    }

    let orig_bl = backlight_state().level_pct;
    if set_backlight(65) != 65 {
        return false;
    }
    if set_backlight(180) != 100 {
        return false;
    }
    if set_backlight(72) != 72 || backlight_state().level_pct != 72 {
        return false;
    }

    let count_before = sleep_state().suspend_count;
    let token = prepare_s3_suspend();
    if !token.active || token.magic != S3_TOKEN_MAGIC || backlight_state().level_pct != 0 {
        let _ = complete_s3_resume(token);
        let _ = set_backlight(orig_bl);
        return false;
    }

    if !complete_s3_resume(token) {
        let _ = set_backlight(orig_bl);
        return false;
    }

    // Replaying the same resume token must be rejected.
    if complete_s3_resume(token) {
        let _ = set_backlight(orig_bl);
        return false;
    }

    let post_bl = backlight_state().level_pct;
    let post_sleep = sleep_state();
    let _ = set_backlight(orig_bl);

    if post_bl != 72 || post_sleep.suspend_count != count_before.saturating_add(1) {
        return false;
    }

    serial_println!(
        "[wmos] acpi_ec ok hw={} bat_pct={} ac={} bl={} s3_count={}",
        ec_st.ec_present,
        bat.capacity_pct,
        bat.ac_online,
        post_bl,
        post_sleep.suspend_count
    );
    true
}

// ============================================================================
// Wave 2 (v80.0.0): Live 256-Byte EC-AML Bridge, 5-Point Hysteresis PWM Fan
// Controller, `_Qxx` SCI Hotkey Dispatcher, and S3/S0ix VRAM Shadow Vault
// ============================================================================

const LOCK_LEVEL_EC_RAM: u8 = 80;
const LOCK_LEVEL_EC_HOTKEY: u8 = 90;

const EC_REG_FAN_PWM_RAW: u8 = 0x24;
const EC_REG_FAN_PWM_PCT: u8 = 0x25;
const EC_REG_MASTER_VOL: u8 = 0x26;
const EC_REG_AUDIO_FLAGS: u8 = 0x27;

const EC_SCI_FIFO_CAP: usize = 32;
/// Capacity of the lock-safe `_Qxx` SCI hotkey ring buffer.
#[allow(dead_code)]
pub const EC_HOTKEY_RING_CAP: usize = 32;

// Standard `_Qxx` ACPI EC SCI event query codes for laptop hotkeys.
/// EC SCI Query `_Q10`: Display Brightness Up.
#[allow(dead_code)]
pub const EC_QUERY_BRIGHTNESS_UP: u8 = 0x10;
/// EC SCI Query `_Q11`: Display Brightness Down.
#[allow(dead_code)]
pub const EC_QUERY_BRIGHTNESS_DOWN: u8 = 0x11;
/// EC SCI Query `_Q12`: Keyboard Backlight Cycle.
#[allow(dead_code)]
pub const EC_QUERY_KBD_BACKLIGHT: u8 = 0x12;
/// EC SCI Query `_Q13`: Display Project / External Output Mode Switch.
#[allow(dead_code)]
pub const EC_QUERY_DISPLAY_SWITCH: u8 = 0x13;
/// EC SCI Query `_Q14`: Master Volume Up.
#[allow(dead_code)]
pub const EC_QUERY_VOLUME_UP: u8 = 0x14;
/// EC SCI Query `_Q15`: Master Volume Down.
#[allow(dead_code)]
pub const EC_QUERY_VOLUME_DOWN: u8 = 0x15;
/// EC SCI Query `_Q16`: Master Speaker Mute Toggle.
#[allow(dead_code)]
pub const EC_QUERY_MUTE_TOGGLE: u8 = 0x16;
/// EC SCI Query `_Q17`: Microphone Mute Toggle.
#[allow(dead_code)]
pub const EC_QUERY_MIC_MUTE_TOGGLE: u8 = 0x17;
/// EC SCI Query `_Q18`: Wi-Fi RFKill Toggle.
#[allow(dead_code)]
pub const EC_QUERY_WIFI_RFKILL: u8 = 0x18;
/// EC SCI Query `_Q1A`: Laptop Lid Closed.
#[allow(dead_code)]
pub const EC_QUERY_LID_CLOSED: u8 = 0x1A;
/// EC SCI Query `_Q1B`: Laptop Lid Opened.
#[allow(dead_code)]
pub const EC_QUERY_LID_OPENED: u8 = 0x1B;

struct EcRegisterBank {
    regs: [u8; 256],
    sci_fifo: [u8; EC_SCI_FIFO_CAP],
    sci_head: usize,
    sci_len: usize,
    sim_mode: bool,
    hw_ec_online: bool,
    last_nonzero_bl: u8,
}

impl EcRegisterBank {
    const fn new() -> Self {
        let mut regs = [0u8; 256];
        regs[EC_REG_BACKLIGHT as usize] = 85;
        regs[EC_REG_MASTER_VOL as usize] = 70;
        Self {
            regs,
            sci_fifo: [0u8; EC_SCI_FIFO_CAP],
            sci_head: 0,
            sci_len: 0,
            sim_mode: false,
            hw_ec_online: false,
            last_nonzero_bl: 85,
        }
    }

    fn push_query(&mut self, code: u8) -> bool {
        if code == 0 || self.sci_len >= EC_SCI_FIFO_CAP {
            return false;
        }
        let tail = (self.sci_head + self.sci_len) % EC_SCI_FIFO_CAP;
        self.sci_fifo[tail] = code;
        self.sci_len += 1;
        true
    }

    fn pop_query(&mut self) -> Option<u8> {
        if self.sci_len == 0 {
            return None;
        }
        let code = self.sci_fifo[self.sci_head];
        self.sci_head = (self.sci_head + 1) % EC_SCI_FIFO_CAP;
        self.sci_len -= 1;
        Some(code)
    }
}

static EC_REGISTER_SPACE: TicketSpinLock<EcRegisterBank> =
    TicketSpinLock::with_level(EcRegisterBank::new(), LOCK_LEVEL_EC_RAM, "acpi_ec_ram");

/// Callback invoked by `arch::aml` when a DSDT `EmbeddedControl (0x03)` `Field` reads a byte.
#[allow(dead_code)]
pub fn ec_aml_bridge_read(addr: u8) -> u8 {
    let (use_hw, cached) = {
        let bank = EC_REGISTER_SPACE.lock();
        (!bank.sim_mode && bank.hw_ec_online, bank.regs[addr as usize])
    };
    if use_hw {
        if let Some(hw_val) = ec_read_byte(addr) {
            EC_REGISTER_SPACE.lock().regs[addr as usize] = hw_val;
            return hw_val;
        }
    }
    cached
}

/// Callback invoked by `arch::aml` when a DSDT `EmbeddedControl (0x03)` `Field` writes a byte.
#[allow(dead_code)]
pub fn ec_aml_bridge_write(addr: u8, val: u8) {
    let use_hw = {
        let mut bank = EC_REGISTER_SPACE.lock();
        bank.regs[addr as usize] = val;
        if addr == EC_REG_BACKLIGHT && val > 0 {
            bank.last_nonzero_bl = val.min(100);
        }
        !bank.sim_mode && bank.hw_ec_online
    };
    if use_hw {
        let _ = ec_write_byte(addr, val);
    }
}

/// Connects the 256-byte EC register space (`0x62`/`0x66` `RD_EC 0x80`, `WR_EC 0x81`) to `crate::arch::aml`.
#[allow(dead_code)]
pub fn connect_ec_aml_bridge() {
    aml::register_ec_handler(ec_aml_bridge_read, ec_aml_bridge_write);
}

/// Enables or disables simulated 256-byte EC register mode (bypassing physical port `0x62`/`0x66` probes).
#[allow(dead_code)]
pub fn ec_set_simulated_mode(enabled: bool) {
    EC_REGISTER_SPACE.lock().sim_mode = enabled;
}

/// Writes an 8-bit register in the 256-byte EC register space.
#[allow(dead_code)]
pub fn ec_space_write_u8(offset: u8, val: u8) {
    ec_aml_bridge_write(offset, val);
}

/// Reads an 8-bit register from the 256-byte EC register space.
#[allow(dead_code)]
pub fn ec_space_read_u8(offset: u8) -> u8 {
    ec_aml_bridge_read(offset)
}

/// Writes a little-endian 16-bit word into `offset` and `offset.wrapping_add(1)` of the 256-byte EC space.
#[allow(dead_code)]
pub fn ec_space_write_u16(offset: u8, val: u16) {
    let [lo, hi] = val.to_le_bytes();
    ec_aml_bridge_write(offset, lo);
    ec_aml_bridge_write(offset.wrapping_add(1), hi);
}

/// Reads a little-endian 16-bit word from `offset` and `offset.wrapping_add(1)` of the 256-byte EC space.
#[allow(dead_code)]
pub fn ec_space_read_u16(offset: u8) -> u16 {
    let lo = ec_aml_bridge_read(offset);
    let hi = ec_aml_bridge_read(offset.wrapping_add(1));
    u16::from_le_bytes([lo, hi])
}

/// Enqueues a simulated SCI `_Qxx` query event byte into the EC query FIFO.
#[allow(dead_code)]
pub fn ec_enqueue_sci_query(query_code: u8) -> bool {
    EC_REGISTER_SPACE.lock().push_query(query_code)
}

/// Queries the next pending EC SCI event code via hardware `QR_EC (0x84)` on `0x66`/`0x62`
/// when `EC_SCI_EVT` is asserted, or from the simulated EC SCI query FIFO.
#[allow(dead_code)]
pub fn ec_query_sci_event() -> Option<u8> {
    let try_hw = {
        let bank = EC_REGISTER_SPACE.lock();
        if let Some(sim_q) = if bank.sci_len > 0 {
            None
        } else {
            Some(())
        } {
            let _ = sim_q;
            !bank.sim_mode && bank.hw_ec_online
        } else {
            false
        }
    };
    if let Some(sim_code) = EC_REGISTER_SPACE.lock().pop_query() {
        return Some(sim_code);
    }
    if !try_hw {
        return None;
    }
    let st = ec_status_raw();
    if st == 0xFF || (st & EC_SCI_EVT) == 0 {
        return None;
    }
    if (st & OBF) != 0 {
        let _ = unsafe { inb(EC_DATA) };
    }
    if !ec_wait_ibf_clear() {
        return None;
    }
    unsafe {
        outb(EC_CMD_SC, QR_EC);
    }
    if !ec_wait_obf_set() {
        return None;
    }
    let code = unsafe { inb(EC_DATA) };
    if code == 0 {
        None
    } else {
        Some(code)
    }
}

// ----------------------------------------------------------------------------
// 5-Point Hysteresis PWM Fan Thermal Controller
// ----------------------------------------------------------------------------

const FAN_PWM_TABLE_PCT: [u8; 5] = [0, 35, 60, 85, 100];
// Upward trip thresholds in tenths of degrees Celsius: 55.0C, 70.0C, 82.0C, 92.0C.
const FAN_UP_THRESH_C_X10: [i32; 5] = [i32::MIN, 550, 700, 820, 920];
// Downward hysteresis release thresholds in tenths of degrees Celsius:
// quiet 0% < 45.0C (450), 35% < 66.0C (660), 60% < 78.0C (780), 85% < 88.0C (880).
const FAN_DOWN_THRESH_C_X10: [i32; 5] = [i32::MIN, 450, 660, 780, 880];

/// 5-point hysteresis PWM Fan Thermal Controller:
/// - Band 0: Quiet `0%` (`< 45°C`)
/// - Band 1: Whisper `35%` (`@ 55°C`, holds until cooled `< 45°C`)
/// - Band 2: Balanced `60%` (`@ 70°C`, `4°C` hysteresis down at `< 66°C`)
/// - Band 3: High `85%` (`@ 82°C`, `4°C` hysteresis down at `< 78°C`)
/// - Band 4: Emergency `100%` (`>= 92°C`, `4°C` hysteresis down at `< 88°C`)
/// - Raises `critical_shutdown_alert` and locks `100%` PWM whenever `_CRT` is reached.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EcFanThermalController {
    band: u8,
    pwm_pct: u8,
    pwm_raw: u8,
    last_temp_c_x10: i32,
    critical_alert: bool,
}

impl Default for EcFanThermalController {
    fn default() -> Self {
        Self::new()
    }
}

impl EcFanThermalController {
    /// Creates a new thermal fan controller starting in the quiet `0%` band.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            band: 0,
            pwm_pct: 0,
            pwm_raw: 0,
            last_temp_c_x10: 250,
            critical_alert: false,
        }
    }

    /// Updates fan PWM target from `temp_c_x10` (`0.1°C` units) and optional critical trip `crt_c_x10`.
    #[allow(dead_code)]
    pub fn update_celsius_x10(&mut self, temp_c_x10: i32, crt_c_x10: Option<i32>) -> u8 {
        self.last_temp_c_x10 = temp_c_x10;
        let is_crt = crt_c_x10.map_or(false, |crt| temp_c_x10 >= crt);
        self.critical_alert = is_crt;

        if is_crt {
            self.band = 4;
        } else {
            let mut lv = (self.band as usize).min(4);
            while lv < 4 && temp_c_x10 >= FAN_UP_THRESH_C_X10[lv + 1] {
                lv += 1;
            }
            while lv > 0 && temp_c_x10 < FAN_DOWN_THRESH_C_X10[lv] {
                lv -= 1;
            }
            self.band = lv as u8;
        }

        self.pwm_pct = FAN_PWM_TABLE_PCT[self.band as usize];
        self.pwm_raw = ((self.pwm_pct as u16 * 255 + 50) / 100).min(255) as u8;
        ec_space_write_u8(EC_REG_FAN_PWM_PCT, self.pwm_pct);
        ec_space_write_u8(EC_REG_FAN_PWM_RAW, self.pwm_raw);
        self.pwm_pct
    }

    /// Updates fan PWM target directly from an evaluated DSDT [`AcpiThermalReading`].
    #[allow(dead_code)]
    pub fn update_from_reading(&mut self, reading: &AcpiThermalReading) -> u8 {
        let crt_c_x10 = if reading.critical_trip_dk > 0 {
            Some((reading.critical_trip_dk as i32) - 2732)
        } else {
            None
        };
        let pct = self.update_celsius_x10(reading.temp_celsius_x10, crt_c_x10);
        if reading.critical_trip_dk > 0 && reading.temp_decikelvin >= reading.critical_trip_dk {
            self.critical_alert = true;
        }
        pct
    }

    /// Returns the active PWM fan duty percentage (`0..=100`).
    #[allow(dead_code)]
    pub const fn pwm_percent(&self) -> u8 {
        self.pwm_pct
    }

    /// Returns the 8-bit hardware EC PWM duty register value (`0..=255`).
    #[allow(dead_code)]
    pub const fn pwm_raw_duty(&self) -> u8 {
        self.pwm_raw
    }

    /// Returns the current 5-point hysteresis band (`0..=4`).
    #[allow(dead_code)]
    pub const fn band(&self) -> u8 {
        self.band
    }

    /// Returns `true` if the thermal zone reached or exceeded the ACPI `_CRT` critical shutdown trip point.
    #[allow(dead_code)]
    pub const fn critical_shutdown_alert(&self) -> bool {
        self.critical_alert
    }
}

// ----------------------------------------------------------------------------
// `_Qxx` SCI Query Hotkey Dispatcher & Lock-Safe Ring Buffer
// ----------------------------------------------------------------------------

/// Laptop ACPI Embedded Controller `_Qxx` SCI hotkey & lid events.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EcHotkeyEvent {
    BrightnessUp,
    BrightnessDown,
    VolumeUp,
    VolumeDown,
    MuteToggle,
    MicMuteToggle,
    WifiRfkillToggle,
    KeyboardBacklightCycle,
    DisplayProjectSwitch,
    LidClosed,
    LidOpened,
}

/// Hardware brightness, master audio volume/mute, RFKill, and keyboard backlight state managed by `_Qxx` hotkeys.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EcHotkeyHwState {
    pub brightness_pct: u8,
    pub master_volume_pct: u8,
    pub master_muted: bool,
    pub mic_muted: bool,
    pub wifi_rfkill: bool,
    pub kbd_backlight_level: u8,
    pub display_project_mode: u8,
    pub lid_open: bool,
}

impl EcHotkeyHwState {
    const fn default_state() -> Self {
        Self {
            brightness_pct: 80,
            master_volume_pct: 70,
            master_muted: false,
            mic_muted: false,
            wifi_rfkill: false,
            kbd_backlight_level: 0,
            display_project_mode: 0,
            lid_open: true,
        }
    }
}

struct EcHotkeyRing {
    buf: [EcHotkeyEvent; EC_HOTKEY_RING_CAP],
    head: usize,
    len: usize,
    hw: EcHotkeyHwState,
}

impl EcHotkeyRing {
    const fn new() -> Self {
        Self {
            buf: [EcHotkeyEvent::BrightnessUp; EC_HOTKEY_RING_CAP],
            head: 0,
            len: 0,
            hw: EcHotkeyHwState::default_state(),
        }
    }
}

static EC_HOTKEY_QUEUE: TicketSpinLock<EcHotkeyRing> =
    TicketSpinLock::with_level(EcHotkeyRing::new(), LOCK_LEVEL_EC_HOTKEY, "acpi_ec_hotkeys");

/// Pushes an [`EcHotkeyEvent`] into the lock-safe hotkey ring buffer, returning `false` if full.
#[allow(dead_code)]
pub fn push_ec_hotkey(event: EcHotkeyEvent) -> bool {
    let mut q = EC_HOTKEY_QUEUE.lock();
    if q.len >= EC_HOTKEY_RING_CAP {
        return false;
    }
    let tail = (q.head + q.len) % EC_HOTKEY_RING_CAP;
    q.buf[tail] = event;
    q.len += 1;
    true
}

/// Pops the oldest pending [`EcHotkeyEvent`] from the lock-safe hotkey ring buffer.
#[allow(dead_code)]
pub fn pop_ec_hotkey() -> Option<EcHotkeyEvent> {
    let mut q = EC_HOTKEY_QUEUE.lock();
    if q.len == 0 {
        return None;
    }
    let ev = q.buf[q.head];
    q.head = (q.head + 1) % EC_HOTKEY_RING_CAP;
    q.len -= 1;
    Some(ev)
}

/// Clears all queued [`EcHotkeyEvent`] items while preserving current hardware brightness/volume state.
#[allow(dead_code)]
pub fn clear_ec_hotkeys() {
    let mut q = EC_HOTKEY_QUEUE.lock();
    q.head = 0;
    q.len = 0;
}

/// Returns the current hardware brightness (`5..=100`), volume (`0..=100`), mute, and hotkey toggle state.
#[allow(dead_code)]
pub fn ec_hotkey_hw_state() -> EcHotkeyHwState {
    EC_HOTKEY_QUEUE.lock().hw
}

/// Resets or seeds the hotkey hardware brightness (`5..=100`) and master volume/mute state.
#[allow(dead_code)]
pub fn configure_ec_hotkey_state(brightness_pct: u8, volume_pct: u8, muted: bool) {
    let clamped_bl = brightness_pct.clamp(5, 100);
    let clamped_vol = volume_pct.min(100);
    let _ = set_backlight(clamped_bl);
    ec_space_write_u8(EC_REG_MASTER_VOL, clamped_vol);
    ec_space_write_u8(EC_REG_AUDIO_FLAGS, if muted { 0x01 } else { 0x00 });
    let mut q = EC_HOTKEY_QUEUE.lock();
    q.hw.brightness_pct = clamped_bl;
    q.hw.master_volume_pct = clamped_vol;
    q.hw.master_muted = muted;
}

/// Maps an ACPI EC `_Qxx` SCI query byte into its corresponding [`EcHotkeyEvent`].
#[allow(dead_code)]
pub const fn decode_ec_query_code(query_code: u8) -> Option<EcHotkeyEvent> {
    match query_code {
        EC_QUERY_BRIGHTNESS_UP => Some(EcHotkeyEvent::BrightnessUp),
        EC_QUERY_BRIGHTNESS_DOWN => Some(EcHotkeyEvent::BrightnessDown),
        EC_QUERY_KBD_BACKLIGHT => Some(EcHotkeyEvent::KeyboardBacklightCycle),
        EC_QUERY_DISPLAY_SWITCH => Some(EcHotkeyEvent::DisplayProjectSwitch),
        EC_QUERY_VOLUME_UP => Some(EcHotkeyEvent::VolumeUp),
        EC_QUERY_VOLUME_DOWN => Some(EcHotkeyEvent::VolumeDown),
        EC_QUERY_MUTE_TOGGLE => Some(EcHotkeyEvent::MuteToggle),
        EC_QUERY_MIC_MUTE_TOGGLE => Some(EcHotkeyEvent::MicMuteToggle),
        EC_QUERY_WIFI_RFKILL => Some(EcHotkeyEvent::WifiRfkillToggle),
        EC_QUERY_LID_CLOSED => Some(EcHotkeyEvent::LidClosed),
        EC_QUERY_LID_OPENED => Some(EcHotkeyEvent::LidOpened),
        _ => None,
    }
}

/// Applies a decoded [`EcHotkeyEvent`] to hardware brightness (`5..=100`), master mute/volume,
/// keyboard backlight, RFKill, and lid state, and enqueues the event into the hotkey ring buffer.
#[allow(dead_code)]
pub fn dispatch_ec_hotkey(event: EcHotkeyEvent) -> EcHotkeyHwState {
    let cur_bl = backlight_state().level_pct;
    let mut new_bl: Option<u8> = None;

    let (snapshot, vol, flags) = {
        let mut q = EC_HOTKEY_QUEUE.lock();
        if cur_bl >= 5 {
            q.hw.brightness_pct = cur_bl.min(100);
        }
        match event {
            EcHotkeyEvent::BrightnessUp => {
                let target = q.hw.brightness_pct.saturating_add(10).clamp(5, 100);
                q.hw.brightness_pct = target;
                new_bl = Some(target);
            }
            EcHotkeyEvent::BrightnessDown => {
                let target = q.hw.brightness_pct.saturating_sub(10).clamp(5, 100);
                q.hw.brightness_pct = target;
                new_bl = Some(target);
            }
            EcHotkeyEvent::VolumeUp => {
                q.hw.master_volume_pct = q.hw.master_volume_pct.saturating_add(5).min(100);
                q.hw.master_muted = false;
            }
            EcHotkeyEvent::VolumeDown => {
                q.hw.master_volume_pct = q.hw.master_volume_pct.saturating_sub(5).min(100);
            }
            EcHotkeyEvent::MuteToggle => {
                q.hw.master_muted = !q.hw.master_muted;
            }
            EcHotkeyEvent::MicMuteToggle => {
                q.hw.mic_muted = !q.hw.mic_muted;
            }
            EcHotkeyEvent::WifiRfkillToggle => {
                q.hw.wifi_rfkill = !q.hw.wifi_rfkill;
            }
            EcHotkeyEvent::KeyboardBacklightCycle => {
                q.hw.kbd_backlight_level = (q.hw.kbd_backlight_level + 1) % 3;
            }
            EcHotkeyEvent::DisplayProjectSwitch => {
                q.hw.display_project_mode = (q.hw.display_project_mode + 1) % 4;
            }
            EcHotkeyEvent::LidClosed => {
                q.hw.lid_open = false;
            }
            EcHotkeyEvent::LidOpened => {
                q.hw.lid_open = true;
            }
        }
        let flags = (if q.hw.master_muted { 0x01 } else { 0x00 })
            | (if q.hw.mic_muted { 0x02 } else { 0x00 })
            | (if q.hw.wifi_rfkill { 0x04 } else { 0x00 });

        if q.len < EC_HOTKEY_RING_CAP {
            let tail = (q.head + q.len) % EC_HOTKEY_RING_CAP;
            q.buf[tail] = event;
            q.len += 1;
        }
        (q.hw, q.hw.master_volume_pct, flags)
    };

    if let Some(bl) = new_bl {
        let _ = set_backlight(bl);
    }
    ec_space_write_u8(EC_REG_MASTER_VOL, vol);
    ec_space_write_u8(EC_REG_AUDIO_FLAGS, flags);
    snapshot
}

/// Queries one pending EC SCI event (`QR_EC 0x84`), evaluates the matching DSDT `_Qxx` method if `ns`
/// is supplied, updates hardware brightness/volume state, and enqueues the resulting [`EcHotkeyEvent`].
#[allow(dead_code)]
pub fn service_next_ec_sci_query(ns: Option<&mut AmlNamespace>) -> Option<EcHotkeyEvent> {
    let code = ec_query_sci_event()?;
    if let Some(aml_ns) = ns {
        let _ = aml_ns.eval_ec_query(code);
    }
    let event = decode_ec_query_code(code)?;
    let _ = dispatch_ec_hotkey(event);
    Some(event)
}

// ----------------------------------------------------------------------------
// S3 / S0ix Suspend-Resume VRAM & Device Anti-Corruption Engine
// ----------------------------------------------------------------------------

const fn build_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC32_TABLE: [u32; 256] = build_crc32_table();

/// Computes IEEE 802.3 CRC-32 over raw bytes.
#[allow(dead_code)]
pub fn crc32_digest_bytes(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        let idx = ((crc ^ (b as u32)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

/// Computes IEEE 802.3 CRC-32 over a 32-bit pixel slice in little-endian byte order.
#[allow(dead_code)]
pub fn crc32_digest_pixels(pixels: &[u32]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &px in pixels {
        let [b0, b1, b2, b3] = px.to_le_bytes();
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ (b0 as u32)) & 0xFF) as usize];
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ (b1 as u32)) & 0xFF) as usize];
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ (b2 as u32)) & 0xFF) as usize];
        crc = (crc >> 8) ^ CRC32_TABLE[((crc ^ (b3 as u32)) & 0xFF) as usize];
    }
    !crc
}

/// Single 32-bit pixel run in [`S3VramShadowVault`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VramRleRun {
    pub count: u32,
    pub pixel: u32,
}

/// EC, i8042 keyboard, timer, PIC, and non-zero backlight state captured alongside S3 VRAM compression.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct S3DeviceAntiCorruptionSnapshot {
    pub ec_regs: [u8; 256],
    pub ec_crc32: u32,
    pub i8042_status: u8,
    pub kbd_scancode_set: u8,
    pub kbd_led_mask: u8,
    pub pit_ticks: u64,
    pub rtc_unix_sec: i64,
    pub pic1_mask: u8,
    pub pic2_mask: u8,
    pub saved_backlight_pct: u8,
}

impl S3DeviceAntiCorruptionSnapshot {
    const fn empty() -> Self {
        Self {
            ec_regs: [0u8; 256],
            ec_crc32: 0,
            i8042_status: 0,
            kbd_scancode_set: 2,
            kbd_led_mask: 0,
            pit_ticks: 0,
            rtc_unix_sec: 0,
            pic1_mask: 0xFF,
            pic2_mask: 0xFF,
            saved_backlight_pct: 80,
        }
    }
}

/// S3 / S0ix Suspend-Resume VRAM & Device Anti-Corruption Engine.
///
/// Compresses linear 32-bit ARGB/XRGB framebuffer scanlines with fast Run-Length Encoding (`RLE`),
/// records an IEEE CRC-32 integrity digest plus EC/keyboard/timer/backlight state before sleep, and
/// restores bit-exact VRAM contents and a guaranteed non-zero backlight level upon `_WAK` resume.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct S3VramShadowVault {
    width: u32,
    height: u32,
    pitch_px: u32,
    saved_pixel_count: usize,
    saved_crc32: u32,
    last_restored_crc32: u32,
    runs: Vec<VramRleRun>,
    device_snapshot: S3DeviceAntiCorruptionSnapshot,
    valid: bool,
}

impl Default for S3VramShadowVault {
    fn default() -> Self {
        Self::new()
    }
}

impl S3VramShadowVault {
    /// Creates an empty [`S3VramShadowVault`].
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            pitch_px: 0,
            saved_pixel_count: 0,
            saved_crc32: 0,
            last_restored_crc32: 0,
            runs: Vec::new(),
            device_snapshot: S3DeviceAntiCorruptionSnapshot::empty(),
            valid: false,
        }
    }

    fn validated_span_len(
        buf_len: usize,
        width: u32,
        height: u32,
        pitch_px: u32,
    ) -> Option<usize> {
        if width == 0 || height == 0 || pitch_px < width {
            return None;
        }
        let w = width as usize;
        let h = height as usize;
        let p = pitch_px as usize;
        let min_span = (h - 1).checked_mul(p)?.checked_add(w)?;
        if buf_len < min_span {
            return None;
        }
        let full_pitch_span = h.checked_mul(p)?;
        if buf_len >= full_pitch_span {
            Some(full_pitch_span)
        } else {
            Some(min_span)
        }
    }

    /// Compresses framebuffer scanlines via 32-bit RLE, computes the pre-suspend CRC-32 digest,
    /// and snapshots EC, keyboard, timer, PIC, and non-zero backlight state.
    #[allow(dead_code)]
    pub fn rle_save_framebuffer(
        &mut self,
        pixels: &[u32],
        width: u32,
        height: u32,
        pitch_px: u32,
    ) -> bool {
        let Some(span_len) = Self::validated_span_len(pixels.len(), width, height, pitch_px) else {
            return false;
        };
        let active = &pixels[..span_len];

        self.runs.clear();
        let mut cur_px = active[0];
        let mut cur_count = 1u32;
        for &px in &active[1..] {
            if px == cur_px && cur_count < u32::MAX {
                cur_count += 1;
            } else {
                self.runs.push(VramRleRun {
                    count: cur_count,
                    pixel: cur_px,
                });
                cur_px = px;
                cur_count = 1;
            }
        }
        self.runs.push(VramRleRun {
            count: cur_count,
            pixel: cur_px,
        });

        let cur_bl = backlight_state().level_pct;
        let (ec_regs, fallback_nonzero_bl) = {
            let bank = EC_REGISTER_SPACE.lock();
            (bank.regs, bank.last_nonzero_bl)
        };
        let nonzero_bl = if cur_bl > 0 {
            cur_bl.clamp(5, 100)
        } else if fallback_nonzero_bl > 0 {
            fallback_nonzero_bl.clamp(5, 100)
        } else {
            80
        };

        let (pic1_mask, pic2_mask, i8042_status) =
            unsafe { (inb(PIC1_DATA), inb(PIC2_DATA), inb(0x64)) };

        self.width = width;
        self.height = height;
        self.pitch_px = pitch_px;
        self.saved_pixel_count = span_len;
        self.saved_crc32 = crc32_digest_pixels(active);
        self.last_restored_crc32 = 0;
        self.device_snapshot = S3DeviceAntiCorruptionSnapshot {
            ec_regs,
            ec_crc32: crc32_digest_bytes(&ec_regs),
            i8042_status,
            kbd_scancode_set: 2,
            kbd_led_mask: 0,
            pit_ticks: pit::ticks(),
            rtc_unix_sec: rtc::unix_timestamp(),
            pic1_mask,
            pic2_mask,
            saved_backlight_pct: nonzero_bl,
        };
        self.valid = true;
        true
    }

    /// Validates resolution and pitch on `_WAK` resume, decompresses the RLE shadow buffer bit-exactly
    /// back into `pixels`, restores a guaranteed non-zero backlight level, and verifies post-restore CRC-32.
    #[allow(dead_code)]
    pub fn restore_after_s3_wake(
        &mut self,
        pixels: &mut [u32],
        width: u32,
        height: u32,
        pitch_px: u32,
    ) -> bool {
        if !self.valid
            || width != self.width
            || height != self.height
            || pitch_px != self.pitch_px
        {
            return false;
        }
        let Some(span_len) = Self::validated_span_len(pixels.len(), width, height, pitch_px) else {
            return false;
        };
        if span_len != self.saved_pixel_count {
            return false;
        }

        // Pre-verify total RLE pixel count matches saved framebuffer span before writing.
        let mut total_decoded = 0usize;
        for run in &self.runs {
            let Some(next) = total_decoded.checked_add(run.count as usize) else {
                return false;
            };
            total_decoded = next;
        }
        if total_decoded != self.saved_pixel_count {
            return false;
        }

        let mut write_idx = 0usize;
        for run in &self.runs {
            let end_idx = write_idx + (run.count as usize);
            pixels[write_idx..end_idx].fill(run.pixel);
            write_idx = end_idx;
        }

        // Prevent laptop S3 resume black-screen bug (backlight stuck at 0% after _WAK).
        let restored_bl = if self.device_snapshot.saved_backlight_pct == 0 {
            80
        } else {
            self.device_snapshot.saved_backlight_pct.clamp(5, 100)
        };
        let _ = set_backlight(restored_bl);
        {
            let mut q = EC_HOTKEY_QUEUE.lock();
            q.hw.brightness_pct = restored_bl;
        }

        let post_crc = crc32_digest_pixels(&pixels[..self.saved_pixel_count]);
        self.last_restored_crc32 = post_crc;
        post_crc == self.saved_crc32
    }

    /// Returns `true` if a valid compressed VRAM shadow is currently stored.
    #[allow(dead_code)]
    pub const fn is_valid(&self) -> bool {
        self.valid
    }

    /// Returns the IEEE CRC-32 digest computed when [`Self::rle_save_framebuffer`] captured VRAM.
    #[allow(dead_code)]
    pub const fn saved_crc32(&self) -> u32 {
        self.saved_crc32
    }

    /// Returns the post-decompression IEEE CRC-32 digest computed by [`Self::restore_after_s3_wake`].
    #[allow(dead_code)]
    pub const fn last_restored_crc32(&self) -> u32 {
        self.last_restored_crc32
    }

    /// Returns the number of 32-bit RLE runs stored in the shadow buffer.
    #[allow(dead_code)]
    pub fn rle_run_count(&self) -> usize {
        self.runs.len()
    }

    /// Returns the compressed RLE payload size in bytes (`runs * 8`).
    #[allow(dead_code)]
    pub fn compressed_bytes(&self) -> usize {
        self.runs.len() * core::mem::size_of::<VramRleRun>()
    }

    /// Returns the saved device anti-corruption snapshot.
    #[allow(dead_code)]
    pub const fn device_snapshot(&self) -> &S3DeviceAntiCorruptionSnapshot {
        &self.device_snapshot
    }
}

// ----------------------------------------------------------------------------
// Realistic Multi-Method Laptop DSDT Builder & Wave 2 (`v80.0.0`) Self-Test
// ----------------------------------------------------------------------------

// EC register offsets used inside the synthetic laptop DSDT `OperationRegion(ECOR, EmbeddedControl, 0, 0xFF)`:
const DSDT_EC_BSTA: u8 = 0x00; // 8-bit battery state flags (1=discharging, 2=charging)
const DSDT_EC_BRAT: u8 = 0x01; // 16-bit LE present rate in 10 mW units
const DSDT_EC_BCAP: u8 = 0x03; // 16-bit LE remaining capacity in 10 mWh units
const DSDT_EC_BVOL: u8 = 0x05; // 16-bit LE present voltage in mV
const DSDT_EC_FLAGS: u8 = 0x07; // bit 0 = ACST (1-bit), bit 1 = LIDS (1-bit), bits 2..7 reserved
const DSDT_EC_TMP0: u8 = 0x08; // 16-bit LE thermal zone temperature in decikelvin
const DSDT_EC_SLPS: u8 = 0x0A; // 8-bit last _PTS sleep state
const DSDT_EC_WAKS: u8 = 0x0B; // 8-bit last _WAK wake state
const DSDT_EC_QCNT: u8 = 0x0C; // 8-bit _Qxx SCI query execution counter

/// Compiles an authentic multi-method laptop ACPI 6.4 DSDT AML table containing:
/// - `\_SB_.EC0_`: `OperationRegion(ECOR, EmbeddedControl, 0, 0xFF)` + `Field`s
///   `BSTA`, `BRAT`, `BCAP`, `BVOL`, `ACST`, `LIDS`, `TMP0`, `SLPS`, `WAKS`, `QCNT` + `_Q10`/`_Q11`/`_Q14`
/// - `\_SB_.BAT0` (`PNP0C0A`): `_BIF` (`60000 mWh`) + dynamic `_BST` reading `ECOR` fields
/// - `\_SB_.ADP1` (`ACPI0003`): dynamic `_PSR` reading 1-bit `ACST`
/// - `\_SB_.LID0` (`PNP0C0D`): dynamic `_LID` reading 1-bit `LIDS`
/// - `\_TZ_.TZ00`: dynamic `_TMP`, `_CRT` (`105.0°C` = `3782 dK`), and `_PSV` (`88.0°C` = `3612 dK`)
/// - Root `\_PTS(Arg0)` and `\_WAK(Arg0)` control methods updating `ECOR` sleep/wake registers.
#[allow(dead_code)]
pub fn build_laptop_dsdt_v79_aml() -> Vec<u8> {
    const OP_ZERO: u8 = 0x00;
    const OP_ONE: u8 = 0x01;
    const OP_BYTE: u8 = 0x0A;
    const OP_PACKAGE: u8 = 0x12;
    const OP_DUAL_PREFIX: u8 = 0x2E;
    const OP_MULTI_PREFIX: u8 = 0x2F;
    const OP_ROOT: u8 = 0x5C;
    const OP_LOCAL0: u8 = 0x60;
    const OP_LOCAL1: u8 = 0x61;
    const OP_LOCAL2: u8 = 0x62;
    const OP_ARG0: u8 = 0x68;
    const OP_STORE: u8 = 0x70;
    const OP_ADD: u8 = 0x72;
    const OP_MULTIPLY: u8 = 0x77;
    const OP_LAND: u8 = 0x90;
    const OP_LEQUAL: u8 = 0x93;
    const OP_LGREATER: u8 = 0x94;
    const OP_LLESS: u8 = 0x95;
    const OP_RETURN: u8 = 0xA4;

    let hid_ec = encode_eisa_id(b"PNP0C09").unwrap_or(0x090C_D041);
    let hid_bat = encode_eisa_id(b"PNP0C0A").unwrap_or(0x0A0C_D041);
    let hid_lid = encode_eisa_id(b"PNP0C0D").unwrap_or(0x0D0C_D041);

    // 1. Device (EC0_) under \_SB_
    let mut ec0_body = Vec::new();
    let mut tmp = Vec::new();
    aml_emit_dword(&mut tmp, hid_ec);
    aml_emit_name(&mut ec0_body, b"_HID", &tmp);

    aml_emit_opregion(&mut ec0_body, b"ECOR", REGION_EMBEDDED_CONTROL, 0x00, 0xFF);
    aml_emit_field(
        &mut ec0_body,
        b"ECOR",
        0x01, // ByteAcc | NoLock | Preserve
        &[
            (Some(*b"BSTA"), 8),
            (Some(*b"BRAT"), 16),
            (Some(*b"BCAP"), 16),
            (Some(*b"BVOL"), 16),
            (Some(*b"ACST"), 1),
            (Some(*b"LIDS"), 1),
            (None, 6),
            (Some(*b"TMP0"), 16),
            (Some(*b"SLPS"), 8),
            (Some(*b"WAKS"), 8),
            (Some(*b"QCNT"), 8),
        ],
    );

    // _Q10, _Q11, _Q14 each execute Add(QCNT, One, QCNT); Return(QCNT)
    let q_method_body = [
        OP_ADD, b'Q', b'C', b'N', b'T', OP_ONE, b'Q', b'C', b'N', b'T', OP_RETURN, b'Q', b'C',
        b'N', b'T',
    ];
    aml_emit_method(&mut ec0_body, b"_Q10", 0x00, &q_method_body);
    aml_emit_method(&mut ec0_body, b"_Q11", 0x00, &q_method_body);
    aml_emit_method(&mut ec0_body, b"_Q14", 0x00, &q_method_body);

    // 2. Device (BAT0) under \_SB_
    let mut bat0_body = Vec::new();
    tmp.clear();
    aml_emit_dword(&mut tmp, hid_bat);
    aml_emit_name(&mut bat0_body, b"_HID", &tmp);

    // Name (_BIF, Package (5) { 0 (mWh), 62000 (Design), 60000 (LastFull), 1, 12000 (mV) })
    let mut bif_elems = Vec::new();
    aml_emit_int(&mut bif_elems, 0);
    aml_emit_int(&mut bif_elems, 62_000);
    aml_emit_int(&mut bif_elems, 60_000);
    aml_emit_int(&mut bif_elems, 1);
    aml_emit_int(&mut bif_elems, 12_000);
    tmp.clear();
    aml_emit_package(&mut tmp, 5, &bif_elems);
    aml_emit_name(&mut bat0_body, b"_BIF", &tmp);

    let ec_bsta = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'B', b'S',
        b'T', b'A',
    ];
    let ec_brat = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'B', b'R',
        b'A', b'T',
    ];
    let ec_bcap = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'B', b'C',
        b'A', b'P',
    ];
    let ec_bvol = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'B', b'V',
        b'O', b'L',
    ];

    // Method (_BST, 0): Local1 = BRAT * 10; Local2 = BCAP * 10; Return(Package(4) { BSTA, Local1, Local2, BVOL })
    let mut bst_body = Vec::new();
    bst_body.push(OP_MULTIPLY);
    bst_body.extend_from_slice(&ec_brat);
    bst_body.extend_from_slice(&[OP_BYTE, 10, OP_LOCAL1]);
    bst_body.push(OP_MULTIPLY);
    bst_body.extend_from_slice(&ec_bcap);
    bst_body.extend_from_slice(&[OP_BYTE, 10, OP_LOCAL2]);

    let mut dyn_pkg_elems = Vec::new();
    dyn_pkg_elems.extend_from_slice(&ec_bsta);
    dyn_pkg_elems.push(OP_LOCAL1);
    dyn_pkg_elems.push(OP_LOCAL2);
    dyn_pkg_elems.extend_from_slice(&ec_bvol);

    let mut dyn_pkg = Vec::new();
    aml_emit_package(&mut dyn_pkg, 4, &dyn_pkg_elems);
    bst_body.push(OP_RETURN);
    bst_body.extend_from_slice(&dyn_pkg);
    let _ = OP_PACKAGE;
    aml_emit_method(&mut bat0_body, b"_BST", 0x00, &bst_body);

    // 3. Device (ADP1) under \_SB_ (_HID = "ACPI0003")
    let mut adp1_body = Vec::new();
    tmp.clear();
    tmp.push(0x0D); // StringPrefix
    tmp.extend_from_slice(b"ACPI0003\0");
    aml_emit_name(&mut adp1_body, b"_HID", &tmp);

    let ec_acst = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'A', b'C',
        b'S', b'T',
    ];
    let mut psr_pred = vec![OP_LEQUAL];
    psr_pred.extend_from_slice(&ec_acst);
    psr_pred.push(OP_ONE);
    let mut psr_body = Vec::new();
    aml_emit_if_else(
        &mut psr_body,
        &psr_pred,
        &[OP_RETURN, OP_ONE],
        Some(&[OP_RETURN, OP_ZERO]),
    );
    aml_emit_method(&mut adp1_body, b"_PSR", 0x00, &psr_body);

    // 4. Device (LID0) under \_SB_ (_HID = PNP0C0D)
    let mut lid0_body = Vec::new();
    tmp.clear();
    aml_emit_dword(&mut tmp, hid_lid);
    aml_emit_name(&mut lid0_body, b"_HID", &tmp);

    let ec_lids = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'L', b'I',
        b'D', b'S',
    ];
    let mut lid_body = vec![OP_RETURN];
    lid_body.extend_from_slice(&ec_lids);
    aml_emit_method(&mut lid0_body, b"_LID", 0x00, &lid_body);

    // Assemble Scope (\_SB_)
    let mut sb_body = Vec::new();
    aml_emit_device(&mut sb_body, b"EC0_", &ec0_body);
    aml_emit_device(&mut sb_body, b"BAT0", &bat0_body);
    aml_emit_device(&mut sb_body, b"ADP1", &adp1_body);
    aml_emit_device(&mut sb_body, b"LID0", &lid0_body);

    let mut root_aml = Vec::new();
    let root_sb = [OP_ROOT, b'_', b'S', b'B', b'_'];
    aml_emit_scope(&mut root_aml, &root_sb, &sb_body);

    // 5. ThermalZone (\_TZ_.TZ00) with _TMP, _CRT (3782 dK = 105.0C), _PSV (3612 dK = 88.0C)
    let ec_tmp0 = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'T', b'M',
        b'P', b'0',
    ];
    let mut tz00_body = Vec::new();
    let mut tmp_pred = vec![OP_LGREATER];
    tmp_pred.extend_from_slice(&ec_tmp0);
    tmp_pred.push(OP_ZERO);
    let mut ret_ec_tmp = vec![OP_RETURN];
    ret_ec_tmp.extend_from_slice(&ec_tmp0);
    let mut ret_fallback_tmp = vec![OP_RETURN];
    aml_emit_int(&mut ret_fallback_tmp, 3_000);
    let mut tmp_method_body = Vec::new();
    aml_emit_if_else(
        &mut tmp_method_body,
        &tmp_pred,
        &ret_ec_tmp,
        Some(&ret_fallback_tmp),
    );
    aml_emit_method(&mut tz00_body, b"_TMP", 0x00, &tmp_method_body);

    let mut crt_body = vec![OP_RETURN];
    aml_emit_int(&mut crt_body, 3_782);
    aml_emit_method(&mut tz00_body, b"_CRT", 0x00, &crt_body);

    let mut psv_body = vec![OP_RETURN];
    aml_emit_int(&mut psv_body, 3_612);
    aml_emit_method(&mut tz00_body, b"_PSV", 0x00, &psv_body);

    let tz_dual_name = [OP_ROOT, OP_DUAL_PREFIX, b'_', b'T', b'Z', b'_', b'T', b'Z', b'0', b'0'];
    aml_emit_thermal_zone(&mut root_aml, &tz_dual_name, &tz00_body);

    // 6. Root \_PTS(Arg0) and \_WAK(Arg0)
    let ec_slps = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'S', b'L',
        b'P', b'S',
    ];
    let ec_waks = [
        OP_ROOT, OP_MULTI_PREFIX, 3, b'_', b'S', b'B', b'_', b'E', b'C', b'0', b'_', b'W', b'A',
        b'K', b'S',
    ];

    let mut pts_body = Vec::new();
    pts_body.extend_from_slice(&[OP_STORE, OP_ZERO, OP_LOCAL0]);
    aml_emit_while(
        &mut pts_body,
        &[OP_LLESS, OP_LOCAL0, OP_BYTE, 3],
        &[OP_ADD, OP_LOCAL0, OP_ONE, OP_LOCAL0],
    );
    let pts_pred = [
        OP_LAND,
        OP_LGREATER,
        OP_ARG0,
        OP_ZERO,
        OP_LLESS,
        OP_ARG0,
        OP_BYTE,
        6,
    ];
    let mut pts_then = vec![OP_STORE, OP_ARG0];
    pts_then.extend_from_slice(&ec_slps);
    aml_emit_if_else(&mut pts_body, &pts_pred, &pts_then, None);
    pts_body.extend_from_slice(&[OP_RETURN, OP_ZERO]);
    aml_emit_method(&mut root_aml, &[OP_ROOT, b'_', b'P', b'T', b'S'], 0x01, &pts_body);

    let mut wak_body = vec![OP_STORE, OP_ARG0];
    wak_body.extend_from_slice(&ec_waks);
    let mut wak_pkg = Vec::new();
    aml_emit_package(&mut wak_pkg, 2, &[OP_ZERO, OP_ARG0]);
    wak_body.push(OP_RETURN);
    wak_body.extend_from_slice(&wak_pkg);
    aml_emit_method(&mut root_aml, &[OP_ROOT, b'_', b'W', b'A', b'K'], 0x01, &wak_body);

    aml_wrap_dsdt(&root_aml)
}

/// Wave 2 (`v80.0.0`) end-to-end self-test verifying:
/// 1. Live laptop DSDT AML `OperationRegion(ECOR, EmbeddedControl, 0, 0xFF)` + `Field` dynamic evaluation
/// 2. Live `_BST` (`mV`, `mWh`, `soc_percent`, `est_minutes_remaining`), `_PSR`, and `_LID` across EC register mutations
/// 3. `_TMP` / `_CRT` thermal evaluation + 5-point hysteresis PWM Fan Curve (`EcFanThermalController`)
/// 4. `_Q10` / `_Q11` / `_Q14` SCI Query Hotkey Dispatcher (`5..=100%` brightness clamp + volume/mute queue)
/// 5. S3 VRAM RLE compression -> simulated S3 VRAM corruption -> `_WAK` bit-exact CRC-32 restoration & non-zero backlight recovery.
#[allow(dead_code)]
pub fn acpi_dsdt_s3_v79_selftest() -> bool {
    let saved_bl = backlight_state().level_pct;
    let prev_sim = { EC_REGISTER_SPACE.lock().sim_mode };
    ec_set_simulated_mode(true);
    connect_ec_aml_bridge();

    let dsdt_bytes = build_laptop_dsdt_v79_aml();
    let Ok(mut ns) = parse_aml_table(&dsdt_bytes) else {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    };
    ns.set_use_ec_bridge(true);

    // 1. Seed simulated EC registers: Discharging on battery (15000 mW, 45000 mWh / 60000 mWh = 75%, 180 min, 11850 mV, AC=0, Lid=Open)
    ec_space_write_u8(DSDT_EC_BSTA, 0x01);
    ec_space_write_u16(DSDT_EC_BRAT, 1_500); // * 10 = 15,000 mW
    ec_space_write_u16(DSDT_EC_BCAP, 4_500); // * 10 = 45,000 mWh
    ec_space_write_u16(DSDT_EC_BVOL, 11_850); // 11,850 mV
    ec_space_write_u8(DSDT_EC_FLAGS, 0b0000_0010); // ACST=0, LIDS=1 (open)
    ec_space_write_u8(DSDT_EC_QCNT, 0);

    let Some(bst1) = ns.eval_bst() else {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    };
    if bst1.state_flags != 0x01
        || bst1.present_rate_mw != 15_000
        || bst1.remaining_cap_mwh != 45_000
        || bst1.present_voltage_mv != 11_850
        || bst1.soc_percent != 75
        || bst1.est_minutes_remaining != 180
        || ns.eval_psr() != Some(false)
        || ns.eval_lid() != Some(true)
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    // Mutate simulated EC registers live (AC plugged in, charging at 30000 mW, 54000 mWh = 90%, 12 min to full, Lid=Closed)
    ec_space_write_u8(DSDT_EC_BSTA, 0x02);
    ec_space_write_u16(DSDT_EC_BRAT, 3_000); // 30,000 mW
    ec_space_write_u16(DSDT_EC_BCAP, 5_400); // 54,000 mWh
    ec_space_write_u16(DSDT_EC_BVOL, 12_600); // 12,600 mV
    ec_space_write_u8(DSDT_EC_FLAGS, 0b0000_0001); // ACST=1, LIDS=0 (closed)

    let Some(bst2) = ns.eval_bst() else {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    };
    if bst2.state_flags != 0x02
        || bst2.present_rate_mw != 30_000
        || bst2.remaining_cap_mwh != 54_000
        || bst2.present_voltage_mv != 12_600
        || bst2.soc_percent != 90
        || bst2.est_minutes_remaining != 12
        || ns.eval_psr() != Some(true)
        || ns.eval_lid() != Some(false)
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    // 2. Thermal zone _TMP/_CRT evaluation + 5-point hysteresis PWM Fan Curve verification
    let mut fan = EcFanThermalController::new();
    let thermal_steps: &[(u16, i32, u8, bool)] = &[
        (3_132, 400, 0, false),    // 40.0C < 45C -> 0%
        (3_282, 550, 35, false),   // 55.0C -> 35%
        (3_232, 500, 35, false),   // 50.0C hysteresis hold -> stays 35%
        (3_432, 700, 60, false),   // 70.0C -> 60%
        (3_412, 680, 60, false),   // 68.0C hysteresis hold -> stays 60%
        (3_552, 820, 85, false),   // 82.0C -> 85%
        (3_652, 920, 100, false),  // 92.0C -> emergency 100%
        (3_792, 1_060, 100, true), // 106.0C >= _CRT (105.0C) -> 100% + critical alert
        (3_102, 370, 0, false),    // 37.0C < 45C -> cools back to quiet 0%
    ];
    for &(dk, expected_cx10, expected_pwm, expected_crt) in thermal_steps {
        ec_space_write_u16(DSDT_EC_TMP0, dk);
        let Some(th) = ns.eval_thermal_zone() else {
            ec_set_simulated_mode(prev_sim);
            let _ = set_backlight(saved_bl);
            return false;
        };
        let pwm = fan.update_from_reading(&th);
        if th.temp_decikelvin != dk as u32
            || th.temp_celsius_x10 != expected_cx10
            || th.critical_trip_dk != 3_782
            || pwm != expected_pwm
            || fan.critical_shutdown_alert() != expected_crt
        {
            ec_set_simulated_mode(prev_sim);
            let _ = set_backlight(saved_bl);
            return false;
        }
    }

    // 3. _Q10 / _Q11 / _Q14 SCI Query Hotkey Dispatcher & ring buffer verification
    clear_ec_hotkeys();
    configure_ec_hotkey_state(10, 65, true);
    if !ec_enqueue_sci_query(EC_QUERY_BRIGHTNESS_DOWN) // _Q11: 10% -> 5% (clamped floor >= 5%)
        || !ec_enqueue_sci_query(EC_QUERY_BRIGHTNESS_DOWN) // _Q11: stays at 5% floor, never 0%!
        || !ec_enqueue_sci_query(EC_QUERY_BRIGHTNESS_UP) // _Q10: 5% -> 15%
        || !ec_enqueue_sci_query(EC_QUERY_VOLUME_UP) // _Q14: 65% -> 70% & unmutes
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    let e0 = service_next_ec_sci_query(Some(&mut ns));
    let e1 = service_next_ec_sci_query(Some(&mut ns));
    let e2 = service_next_ec_sci_query(Some(&mut ns));
    let e3 = service_next_ec_sci_query(Some(&mut ns));
    if e0 != Some(EcHotkeyEvent::BrightnessDown)
        || e1 != Some(EcHotkeyEvent::BrightnessDown)
        || e2 != Some(EcHotkeyEvent::BrightnessUp)
        || e3 != Some(EcHotkeyEvent::VolumeUp)
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }
    if pop_ec_hotkey() != Some(EcHotkeyEvent::BrightnessDown)
        || pop_ec_hotkey() != Some(EcHotkeyEvent::BrightnessDown)
        || pop_ec_hotkey() != Some(EcHotkeyEvent::BrightnessUp)
        || pop_ec_hotkey() != Some(EcHotkeyEvent::VolumeUp)
        || pop_ec_hotkey().is_some()
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }
    let hk_hw = ec_hotkey_hw_state();
    if hk_hw.brightness_pct != 15
        || backlight_state().level_pct != 15
        || hk_hw.master_volume_pct != 70
        || hk_hw.master_muted
        || ec_space_read_u8(DSDT_EC_QCNT) != 4
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    // 4. S3 VRAM RLE Save -> _PTS(3) -> Simulated S3 VRAM Corruption & Backlight-Zero -> _WAK(3) -> Bit-Exact CRC-32 Restore
    let _ = set_backlight(78);
    let fb_w = 64u32;
    let fb_h = 32u32;
    let fb_pitch = 68u32;
    let fb_total = (fb_h * fb_pitch) as usize;
    let mut vram = Vec::with_capacity(fb_total);
    for y in 0..fb_h {
        for x in 0..fb_pitch {
            let px = if y < 4 {
                0xFF1E_293Bu32 // Window titlebar solid run
            } else if x < 48 {
                0xFF0F_172Au32 // Desktop workspace solid run
            } else {
                0xFF00_0000u32 | ((y & 0xFF) << 16) | ((x & 0xFF) << 8) | ((x ^ y) & 0xFF)
            };
            vram.push(px);
        }
    }
    let expected_vram = vram.clone();
    let expected_crc = crc32_digest_pixels(&expected_vram);

    let mut vault = S3VramShadowVault::new();
    if !ns.eval_pts_wak(3, false)
        || ec_space_read_u8(DSDT_EC_SLPS) != 3
        || !vault.rle_save_framebuffer(&vram, fb_w, fb_h, fb_pitch)
        || vault.saved_crc32() != expected_crc
        || vault.rle_run_count() >= fb_total
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    let s3_tok = prepare_s3_suspend();
    if backlight_state().level_pct != 0 {
        let _ = complete_s3_resume(s3_tok);
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    // Corrupt every pixel in VRAM during simulated S3 DRAM self-refresh glitch & leave backlight at 0.
    for (i, px) in vram.iter_mut().enumerate() {
        *px ^= 0xDEAD_BEEFu32.wrapping_add(i as u32);
    }
    if crc32_digest_pixels(&vram) == expected_crc {
        let _ = complete_s3_resume(s3_tok);
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    // Reject mismatched pitch before valid wake restore.
    if vault.restore_after_s3_wake(&mut vram, fb_w, fb_h, fb_w) {
        let _ = complete_s3_resume(s3_tok);
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    if !ns.eval_pts_wak(3, true)
        || ec_space_read_u8(DSDT_EC_WAKS) != 3
        || !complete_s3_resume(s3_tok)
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    // Simulate broken firmware _WAK leaving panel backlight at 0%, then verify vault restores 78% + exact VRAM!
    let _ = set_backlight(0);
    if !vault.restore_after_s3_wake(&mut vram, fb_w, fb_h, fb_pitch)
        || vault.last_restored_crc32() != expected_crc
        || vram != expected_vram
        || backlight_state().level_pct != 78
    {
        ec_set_simulated_mode(prev_sim);
        let _ = set_backlight(saved_bl);
        return false;
    }

    ec_set_simulated_mode(prev_sim);
    let _ = set_backlight(saved_bl);

    serial_println!(
        "[wmos] acpi_dsdt_s3_v79 ok bst_soc={}% eta={}m fan_bands=5 rle_runs={} crc32={:#010x}",
        bst1.soc_percent,
        bst1.est_minutes_remaining,
        vault.rle_run_count(),
        expected_crc
    );
    true
}
