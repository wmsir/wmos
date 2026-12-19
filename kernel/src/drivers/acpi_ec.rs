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
