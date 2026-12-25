//! ACPI Embedded Controller (EC) Battery, Backlight, and S3 Suspend/Resume Driver (`drivers/acpi_ec.rs`).
//!
//! Implements standard ACPI Embedded Controller port I/O (`EC_DATA = 0x62`, `EC_CMD_SC = 0x66`)
//! with strict bounded spin timeouts and floating-bus (`0xFF`) detection so virtual machines
//! without a hardware EC (such as default QEMU PC/Q35) never hang. Also provides laptop
//! battery telemetry, display backlight control, and S3 suspend/resume state preservation
//! (8259 PIC masks, CMOS RTC timestamp, PIT ticks, and backlight restoration).

use crate::arch::acpi;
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

    AcpiEcStatus {
        ec_present: st.ec_present,
        status_reg: st.status_reg,
        battery: st.battery,
        backlight: st.backlight,
        sleep: st.sleep,
    }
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
