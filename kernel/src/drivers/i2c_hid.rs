//! I2C-HID Precision Touchpad Descriptor Decoder & Multi-Touch Gesture Engine (`drivers/i2c_hid.rs`).
//!
//! Decodes Microsoft HID-over-I2C (`0x0001` / `bcdVersion = 0x0100`) 30-byte device descriptors,
//! tracks up to 5 simultaneous multi-touch [`TouchContact`] fingers, and recognizes Tap,
//! Two-Finger Scroll, Two-Finger Pinch-Zoom, and Three-Finger Mission Control Swipe gestures
//! using 100% pure integer math.

use crate::drivers::pci;
use crate::serial_println;

/// HID-over-I2C protocol identifier (`0x0001`).
#[allow(dead_code)]
pub const I2C_HID_PROTOCOL_ID: u16 = 0x0001;
/// Standard I2C-HID descriptor length in bytes (`30`).
#[allow(dead_code)]
pub const I2C_HID_DESC_LEN: usize = 30;
/// HID-over-I2C specification BCD version `1.00` (`0x0100`).
#[allow(dead_code)]
pub const I2C_HID_BCD_VERSION: u16 = 0x0100;
/// Maximum simultaneous multi-touch finger contacts tracked by the recognizer.
#[allow(dead_code)]
pub const MAX_TOUCH_CONTACTS: usize = 5;

/// Three-finger swipe direction: Up (Mission Control).
#[allow(dead_code)]
pub const SWIPE_DIR_UP: i8 = 1;
/// Three-finger swipe direction: Down (App Expose).
#[allow(dead_code)]
pub const SWIPE_DIR_DOWN: i8 = -1;
/// Three-finger swipe direction: Right (Next Space).
#[allow(dead_code)]
pub const SWIPE_DIR_RIGHT: i8 = 2;
/// Three-finger swipe direction: Left (Previous Space).
#[allow(dead_code)]
pub const SWIPE_DIR_LEFT: i8 = -2;

const TAP_MAX_MOVE: i32 = 24;
const TAP_MAX_DURATION_MS: u64 = 250;
const SCROLL_THRESHOLD: i32 = 4;
const PINCH_THRESHOLD: i32 = 12;
const SWIPE3_THRESHOLD: i32 = 40;

/// Parsed 30-byte Microsoft HID-over-I2C device descriptor (`HIDDesc`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct I2cHidDesc {
    pub hid_desc_length: u16,
    pub bcd_version: u16,
    pub report_desc_length: u16,
    pub report_desc_register: u16,
    pub input_register: u16,
    pub max_input_length: u16,
    pub output_register: u16,
    pub max_output_length: u16,
    pub command_register: u16,
    pub data_register: u16,
    pub vendor_id: u16,
    pub product_id: u16,
    pub version_id: u16,
}

impl I2cHidDesc {
    /// Parses a 30-byte little-endian I2C-HID descriptor from raw I2C read bytes.
    #[allow(dead_code)]
    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < I2C_HID_DESC_LEN {
            return None;
        }
        let le16 = |off: usize| u16::from_le_bytes([raw[off], raw[off + 1]]);
        let hid_desc_length = le16(0);
        let bcd_version = le16(2);
        let report_desc_length = le16(4);
        let max_input_length = le16(10);

        if hid_desc_length as usize != I2C_HID_DESC_LEN
            || bcd_version != I2C_HID_BCD_VERSION
            || report_desc_length == 0
            || max_input_length == 0
        {
            return None;
        }

        Some(Self {
            hid_desc_length,
            bcd_version,
            report_desc_length,
            report_desc_register: le16(6),
            input_register: le16(8),
            max_input_length,
            output_register: le16(12),
            max_output_length: le16(14),
            command_register: le16(16),
            data_register: le16(18),
            vendor_id: le16(20),
            product_id: le16(22),
            version_id: le16(24),
        })
    }

    /// Serializes this I2C-HID descriptor back into its canonical 30-byte little-endian wire layout.
    #[allow(dead_code)]
    pub fn encode(&self) -> [u8; I2C_HID_DESC_LEN] {
        let mut out = [0u8; I2C_HID_DESC_LEN];
        let fields = [
            self.hid_desc_length,
            self.bcd_version,
            self.report_desc_length,
            self.report_desc_register,
            self.input_register,
            self.max_input_length,
            self.output_register,
            self.max_output_length,
            self.command_register,
            self.data_register,
            self.vendor_id,
            self.product_id,
            self.version_id,
        ];
        for (idx, val) in fields.iter().enumerate() {
            out[idx * 2..idx * 2 + 2].copy_from_slice(&val.to_le_bytes());
        }
        out
    }
}

/// Single multi-touch finger contact reported by a Precision Touchpad.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TouchContact {
    pub id: u8,
    pub active: bool,
    pub x: u16,
    pub y: u16,
    pub pressure: u8,
    pub width: u8,
}

impl TouchContact {
    /// Creates an inactive empty contact slot.
    #[allow(dead_code)]
    pub const fn empty() -> Self {
        Self {
            id: 0,
            active: false,
            x: 0,
            y: 0,
            pressure: 0,
            width: 0,
        }
    }

    /// Creates an active fingertip contact at `(x, y)` with `pressure` and standard fingertip width (`8`).
    #[allow(dead_code)]
    pub const fn active(id: u8, x: u16, y: u16, pressure: u8) -> Self {
        Self {
            id,
            active: true,
            x,
            y,
            pressure,
            width: 8,
        }
    }

    /// Creates an active touch contact with an explicit contact `width` (used for palm rejection).
    #[allow(dead_code)]
    pub const fn active_with_width(id: u8, x: u16, y: u16, pressure: u8, width: u8) -> Self {
        Self {
            id,
            active: true,
            x,
            y,
            pressure,
            width,
        }
    }

    /// Returns a copy of this contact with an updated contact `width`.
    #[allow(dead_code)]
    pub const fn with_width(mut self, width: u8) -> Self {
        self.width = width;
        self
    }
}

/// High-level multi-touch touchpad gesture emitted by [`TouchpadGestureRecognizer`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TouchGesture {
    None,
    Tap,
    TwoFingerScroll { dx: i16, dy: i16 },
    PinchZoom { delta: i16 },
    ThreeFingerSwipe { dir: i8 },
}

/// Pure-integer multi-touch gesture recognizer supporting up to 5 simultaneous contacts.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct TouchpadGestureRecognizer {
    prev_active_count: u8,
    max_fingers_in_session: u8,
    tap_candidate: bool,
    tap_start_x: i32,
    tap_start_y: i32,
    tap_start_ms: u64,
    two_finger_tracking: bool,
    two_mid_x: i32,
    two_mid_y: i32,
    two_dist: i32,
    three_finger_tracking: bool,
    three_anchor_x: i32,
    three_anchor_y: i32,
    three_swipe_fired: bool,
}

impl Default for TouchpadGestureRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x0 = 1u64 << ((64 - n.leading_zeros()).div_ceil(2));
    loop {
        let x1 = (x0 + n / x0) >> 1;
        if x1 >= x0 {
            return x0;
        }
        x0 = x1;
    }
}

#[inline]
fn contact_distance(a: TouchContact, b: TouchContact) -> i32 {
    let dx = (a.x as i64) - (b.x as i64);
    let dy = (a.y as i64) - (b.y as i64);
    let sq = (dx * dx + dy * dy) as u64;
    isqrt_u64(sq) as i32
}

#[inline]
fn clamp_i16(v: i32) -> i16 {
    v.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

impl TouchpadGestureRecognizer {
    /// Creates a fresh idle gesture recognizer.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            prev_active_count: 0,
            max_fingers_in_session: 0,
            tap_candidate: false,
            tap_start_x: 0,
            tap_start_y: 0,
            tap_start_ms: 0,
            two_finger_tracking: false,
            two_mid_x: 0,
            two_mid_y: 0,
            two_dist: 0,
            three_finger_tracking: false,
            three_anchor_x: 0,
            three_anchor_y: 0,
            three_swipe_fired: false,
        }
    }

    /// Resets all gesture tracking anchors to idle state.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Feeds one multi-touch contact frame (up to 5 contacts) at `timestamp_ms` and returns any recognized gesture.
    #[allow(dead_code)]
    pub fn update(
        &mut self,
        contacts: &[TouchContact; MAX_TOUCH_CONTACTS],
        timestamp_ms: u64,
    ) -> TouchGesture {
        let mut active_buf = [TouchContact::empty(); MAX_TOUCH_CONTACTS];
        let mut count = 0usize;
        for &c in contacts.iter() {
            if c.active && count < MAX_TOUCH_CONTACTS {
                active_buf[count] = c;
                count += 1;
            }
        }

        let n = count as u8;
        if n > self.max_fingers_in_session {
            self.max_fingers_in_session = n;
        }

        let gesture = match n {
            0 => {
                let emitted = if self.prev_active_count == 1
                    && self.tap_candidate
                    && self.max_fingers_in_session == 1
                    && timestamp_ms.saturating_sub(self.tap_start_ms) <= TAP_MAX_DURATION_MS
                {
                    TouchGesture::Tap
                } else {
                    TouchGesture::None
                };
                self.max_fingers_in_session = 0;
                self.tap_candidate = false;
                self.two_finger_tracking = false;
                self.three_finger_tracking = false;
                self.three_swipe_fired = false;
                emitted
            }
            1 => {
                self.two_finger_tracking = false;
                self.three_finger_tracking = false;
                self.three_swipe_fired = false;
                let c = active_buf[0];
                if self.prev_active_count == 0 {
                    self.tap_candidate = true;
                    self.tap_start_x = c.x as i32;
                    self.tap_start_y = c.y as i32;
                    self.tap_start_ms = timestamp_ms;
                } else if self.tap_candidate {
                    let dx = (c.x as i32 - self.tap_start_x).abs();
                    let dy = (c.y as i32 - self.tap_start_y).abs();
                    if dx > TAP_MAX_MOVE || dy > TAP_MAX_MOVE {
                        self.tap_candidate = false;
                    }
                }
                TouchGesture::None
            }
            2 => {
                self.tap_candidate = false;
                self.three_finger_tracking = false;
                self.three_swipe_fired = false;
                let a = active_buf[0];
                let b = active_buf[1];
                let mid_x = ((a.x as i32) + (b.x as i32)) / 2;
                let mid_y = ((a.y as i32) + (b.y as i32)) / 2;
                let dist = contact_distance(a, b);

                if !self.two_finger_tracking {
                    self.two_finger_tracking = true;
                    self.two_mid_x = mid_x;
                    self.two_mid_y = mid_y;
                    self.two_dist = dist;
                    TouchGesture::None
                } else {
                    let dx = mid_x - self.two_mid_x;
                    let dy = mid_y - self.two_mid_y;
                    let delta_dist = dist - self.two_dist;
                    let move_mag = dx.abs().max(dy.abs());

                    if delta_dist.abs() >= PINCH_THRESHOLD && delta_dist.abs() > move_mag {
                        self.two_dist = dist;
                        self.two_mid_x = mid_x;
                        self.two_mid_y = mid_y;
                        TouchGesture::PinchZoom {
                            delta: clamp_i16(delta_dist),
                        }
                    } else if dx.abs() >= SCROLL_THRESHOLD || dy.abs() >= SCROLL_THRESHOLD {
                        self.two_mid_x = mid_x;
                        self.two_mid_y = mid_y;
                        self.two_dist = dist;
                        TouchGesture::TwoFingerScroll {
                            dx: clamp_i16(dx),
                            dy: clamp_i16(dy),
                        }
                    } else {
                        TouchGesture::None
                    }
                }
            }
            3 => {
                self.tap_candidate = false;
                self.two_finger_tracking = false;
                let cx = ((active_buf[0].x as i32)
                    + (active_buf[1].x as i32)
                    + (active_buf[2].x as i32))
                    / 3;
                let cy = ((active_buf[0].y as i32)
                    + (active_buf[1].y as i32)
                    + (active_buf[2].y as i32))
                    / 3;

                if !self.three_finger_tracking {
                    self.three_finger_tracking = true;
                    self.three_anchor_x = cx;
                    self.three_anchor_y = cy;
                    self.three_swipe_fired = false;
                    TouchGesture::None
                } else if !self.three_swipe_fired {
                    let dx = cx - self.three_anchor_x;
                    let dy = cy - self.three_anchor_y;
                    if dy.abs() >= SWIPE3_THRESHOLD && dy.abs() >= dx.abs() {
                        self.three_swipe_fired = true;
                        let dir = if dy < 0 { SWIPE_DIR_UP } else { SWIPE_DIR_DOWN };
                        TouchGesture::ThreeFingerSwipe { dir }
                    } else if dx.abs() >= SWIPE3_THRESHOLD && dx.abs() > dy.abs() {
                        self.three_swipe_fired = true;
                        let dir = if dx > 0 {
                            SWIPE_DIR_RIGHT
                        } else {
                            SWIPE_DIR_LEFT
                        };
                        TouchGesture::ThreeFingerSwipe { dir }
                    } else {
                        TouchGesture::None
                    }
                } else {
                    TouchGesture::None
                }
            }
            _ => {
                self.tap_candidate = false;
                self.two_finger_tracking = false;
                self.three_finger_tracking = false;
                TouchGesture::None
            }
        };

        self.prev_active_count = n;
        gesture
    }

    /// Convenience wrapper accepting a contact slice of arbitrary length (up to [`MAX_TOUCH_CONTACTS`]).
    #[allow(dead_code)]
    pub fn process_contacts(&mut self, contacts: &[TouchContact], timestamp_ms: u64) -> TouchGesture {
        let mut fixed = [TouchContact::empty(); MAX_TOUCH_CONTACTS];
        for (dst, &src) in fixed.iter_mut().zip(contacts.iter()) {
            *dst = src;
        }
        self.update(&fixed, timestamp_ms)
    }
}

/// Q8 exponential decay multiplier applied per 16ms tick (`224 / 256 = 7/8`).
#[allow(dead_code)]
pub const INERTIA_FRICTION_Q8: i32 = 224;
/// Nominal inertia integration tick period in milliseconds (`16` ms ~ 60 Hz).
#[allow(dead_code)]
pub const INERTIA_TICK_MS: u64 = 16;
/// Contact width threshold above which an outer-border contact is rejected as a palm (`> 18`).
#[allow(dead_code)]
pub const PALM_MAX_FINGER_WIDTH: u8 = 18;
/// Outer touchpad edge margin percentage (`12%`) monitored by palm rejection.
#[allow(dead_code)]
pub const PALM_EDGE_PERCENT: u32 = 12;

const FOUR_FINGER_SPREAD_THRESHOLD: i32 = 36;
const INERTIA_MAX_VEL_Q8: i32 = 65_536;

/// Returns `true` when `contact` is a wide palm rest (`width > 18`) within the outer 12%
/// border zone of a `pad_w x pad_h` touchpad surface.
#[allow(dead_code)]
pub fn is_palm_contact(contact: &TouchContact, pad_w: u16, pad_h: u16) -> bool {
    if !contact.active || contact.width <= PALM_MAX_FINGER_WIDTH || pad_w == 0 || pad_h == 0 {
        return false;
    }
    let pw = pad_w as u32;
    let ph = pad_h as u32;
    let x = contact.x as u32;
    let y = contact.y as u32;
    let edge_x = (pw * PALM_EDGE_PERCENT) / 100;
    let edge_y = (ph * PALM_EDGE_PERCENT) / 100;
    let near_x = x < edge_x || x >= pw.saturating_sub(edge_x);
    let near_y = y < edge_y || y >= ph.saturating_sub(edge_y);
    near_x || near_y
}

#[inline]
fn decay_q8_toward_zero(v: i32) -> i32 {
    if v > 0 {
        (((v as i64) * (INERTIA_FRICTION_Q8 as i64)) >> 8) as i32
    } else if v < 0 {
        -((((-(v as i64)) * (INERTIA_FRICTION_Q8 as i64)) >> 8) as i32)
    } else {
        0
    }
}

/// Pure-integer Q8 inertial scroll coasting state with exponential friction `v = (v * 224) >> 8`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InertialScrollState {
    pub vx_q8: i32,
    pub vy_q8: i32,
    pub active: bool,
}

impl InertialScrollState {
    /// Creates an idle inertial scroll state with zero velocity.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            vx_q8: 0,
            vy_q8: 0,
            active: false,
        }
    }

    /// Sets explicit Q8 velocity components (`pixels * 256` per 16ms tick) and activates coasting.
    #[allow(dead_code)]
    pub fn set_velocity_q8(&mut self, vx_q8: i32, vy_q8: i32) {
        self.vx_q8 = vx_q8.clamp(-INERTIA_MAX_VEL_Q8, INERTIA_MAX_VEL_Q8);
        self.vy_q8 = vy_q8.clamp(-INERTIA_MAX_VEL_Q8, INERTIA_MAX_VEL_Q8);
        self.active = self.vx_q8 != 0 || self.vy_q8 != 0;
    }

    /// Computes initial Q8 velocity per 16ms tick from the final scroll delta `(dx, dy)` over `dt_ms`.
    #[allow(dead_code)]
    pub fn seed_from_delta(&mut self, dx: i32, dy: i32, dt_ms: u64) {
        let clamped_dt = dt_ms.clamp(4, 64) as i64;
        let vx = ((((dx as i64) << 8) * (INERTIA_TICK_MS as i64)) / clamped_dt)
            .clamp(-INERTIA_MAX_VEL_Q8 as i64, INERTIA_MAX_VEL_Q8 as i64) as i32;
        let vy = ((((dy as i64) << 8) * (INERTIA_TICK_MS as i64)) / clamped_dt)
            .clamp(-INERTIA_MAX_VEL_Q8 as i64, INERTIA_MAX_VEL_Q8 as i64) as i32;
        self.set_velocity_q8(vx, vy);
    }

    /// Immediately halts inertial coasting.
    #[allow(dead_code)]
    pub fn stop(&mut self) {
        self.vx_q8 = 0;
        self.vy_q8 = 0;
        self.active = false;
    }

    /// Advances inertial coasting by one 16ms tick using `v = (v * 224) >> 8` until stopped.
    #[allow(dead_code)]
    pub fn tick(&mut self) -> Option<(i32, i32)> {
        if !self.active {
            return None;
        }
        self.vx_q8 = decay_q8_toward_zero(self.vx_q8);
        self.vy_q8 = decay_q8_toward_zero(self.vy_q8);
        let dx = self.vx_q8 / 256;
        let dy = self.vy_q8 / 256;
        if dx == 0 && dy == 0 {
            self.stop();
            return None;
        }
        Some((dx, dy))
    }
}

/// Precision multi-finger touchpad gesture event emitted by [`PrecisionTouchpadEngine`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrecisionGestureEvent {
    TwoFingerScroll { dx: i32, dy: i32, inertial: bool },
    PinchZoom { scale_delta_permille: i32 },
    ThreeFingerSwipeUp,
    ThreeFingerSwipeLeft,
    ThreeFingerSwipeRight,
    FourFingerSpread,
    TwoFingerTap,
}

#[inline]
fn four_finger_mean_radius(contacts: &[TouchContact; MAX_TOUCH_CONTACTS]) -> i32 {
    let cx = ((contacts[0].x as i64)
        + (contacts[1].x as i64)
        + (contacts[2].x as i64)
        + (contacts[3].x as i64))
        / 4;
    let cy = ((contacts[0].y as i64)
        + (contacts[1].y as i64)
        + (contacts[2].y as i64)
        + (contacts[3].y as i64))
        / 4;
    let mut sum_dist = 0u64;
    for c in contacts.iter().take(4) {
        let dx = (c.x as i64) - cx;
        let dy = (c.y as i64) - cy;
        sum_dist += isqrt_u64((dx * dx + dy * dy) as u64);
    }
    (sum_dist / 4) as i32
}

/// Precision I2C-HID multi-finger gesture engine with palm rejection and inertial scrolling.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct PrecisionTouchpadEngine {
    pad_width: u16,
    pad_height: u16,
    inertia: InertialScrollState,
    rejected_palm_count: u64,
    prev_count: u8,
    max_fingers_in_session: u8,
    two_tracking: bool,
    two_start_ms: u64,
    two_last_ms: u64,
    two_start_mid_x: i32,
    two_start_mid_y: i32,
    two_mid_x: i32,
    two_mid_y: i32,
    two_dist: i32,
    two_moved: bool,
    two_scroll_active: bool,
    two_last_dx: i32,
    two_last_dy: i32,
    two_last_dt_ms: u64,
    three_tracking: bool,
    three_anchor_x: i32,
    three_anchor_y: i32,
    three_fired: bool,
    four_tracking: bool,
    four_anchor_spread: i32,
    four_fired: bool,
}

impl Default for PrecisionTouchpadEngine {
    fn default() -> Self {
        Self::new(1000, 1000)
    }
}

impl PrecisionTouchpadEngine {
    /// Creates a new Precision Touchpad engine for a logical surface of `pad_width x pad_height`.
    #[allow(dead_code)]
    pub const fn new(pad_width: u16, pad_height: u16) -> Self {
        Self {
            pad_width: if pad_width == 0 { 1000 } else { pad_width },
            pad_height: if pad_height == 0 { 1000 } else { pad_height },
            inertia: InertialScrollState::new(),
            rejected_palm_count: 0,
            prev_count: 0,
            max_fingers_in_session: 0,
            two_tracking: false,
            two_start_ms: 0,
            two_last_ms: 0,
            two_start_mid_x: 0,
            two_start_mid_y: 0,
            two_mid_x: 0,
            two_mid_y: 0,
            two_dist: 0,
            two_moved: false,
            two_scroll_active: false,
            two_last_dx: 0,
            two_last_dy: 0,
            two_last_dt_ms: INERTIA_TICK_MS,
            three_tracking: false,
            three_anchor_x: 0,
            three_anchor_y: 0,
            three_fired: false,
            four_tracking: false,
            four_anchor_spread: 0,
            four_fired: false,
        }
    }

    /// Resets all active gesture tracking and inertial coasting state.
    #[allow(dead_code)]
    pub fn reset(&mut self) {
        let w = self.pad_width;
        let h = self.pad_height;
        *self = Self::new(w, h);
    }

    /// Evaluates palm rejection against this engine's configured touchpad dimensions.
    #[allow(dead_code)]
    pub fn is_palm_contact(&self, contact: &TouchContact) -> bool {
        is_palm_contact(contact, self.pad_width, self.pad_height)
    }

    /// Returns the total number of palm contacts rejected since engine creation/reset.
    #[allow(dead_code)]
    pub const fn rejected_palm_count(&self) -> u64 {
        self.rejected_palm_count
    }

    /// Returns a copy of the current [`InertialScrollState`].
    #[allow(dead_code)]
    pub const fn inertia_state(&self) -> InertialScrollState {
        self.inertia
    }

    /// Processes a multi-contact HID report frame at `ts_ms` (after palm rejection filtering)
    /// and returns any recognized [`PrecisionGestureEvent`].
    #[allow(dead_code)]
    pub fn process_frame(
        &mut self,
        contacts: &[TouchContact],
        ts_ms: u64,
    ) -> Option<PrecisionGestureEvent> {
        let mut valid = [TouchContact::empty(); MAX_TOUCH_CONTACTS];
        let mut count = 0usize;
        for &c in contacts {
            if !c.active {
                continue;
            }
            if is_palm_contact(&c, self.pad_width, self.pad_height) {
                self.rejected_palm_count = self.rejected_palm_count.saturating_add(1);
                continue;
            }
            if count < MAX_TOUCH_CONTACTS {
                valid[count] = c;
                count += 1;
            }
        }

        let n = count as u8;
        if n > 0 && self.prev_count == 0 {
            self.inertia.stop();
        }
        if n > self.max_fingers_in_session {
            self.max_fingers_in_session = n;
        }

        let event = match n {
            0 => {
                let emitted = if self.two_tracking
                    && !self.two_moved
                    && self.max_fingers_in_session == 2
                    && ts_ms.saturating_sub(self.two_start_ms) <= TAP_MAX_DURATION_MS
                {
                    Some(PrecisionGestureEvent::TwoFingerTap)
                } else {
                    if self.two_scroll_active && (self.two_last_dx != 0 || self.two_last_dy != 0) {
                        self.inertia.seed_from_delta(
                            self.two_last_dx,
                            self.two_last_dy,
                            self.two_last_dt_ms,
                        );
                    }
                    None
                };
                self.max_fingers_in_session = 0;
                self.two_tracking = false;
                self.two_moved = false;
                self.two_scroll_active = false;
                self.two_last_dx = 0;
                self.two_last_dy = 0;
                self.three_tracking = false;
                self.three_fired = false;
                self.four_tracking = false;
                self.four_fired = false;
                emitted
            }
            1 => {
                let keep_two_tap = self.two_tracking
                    && !self.two_moved
                    && self.max_fingers_in_session == 2
                    && ts_ms.saturating_sub(self.two_start_ms) <= TAP_MAX_DURATION_MS;
                if !keep_two_tap {
                    self.two_tracking = false;
                    self.two_scroll_active = false;
                }
                self.three_tracking = false;
                self.three_fired = false;
                self.four_tracking = false;
                self.four_fired = false;
                None
            }
            2 => {
                self.three_tracking = false;
                self.three_fired = false;
                self.four_tracking = false;
                self.four_fired = false;

                let a = valid[0];
                let b = valid[1];
                let mid_x = ((a.x as i32) + (b.x as i32)) / 2;
                let mid_y = ((a.y as i32) + (b.y as i32)) / 2;
                let dist = contact_distance(a, b);

                if !self.two_tracking {
                    self.two_tracking = true;
                    self.two_start_ms = ts_ms;
                    self.two_last_ms = ts_ms;
                    self.two_start_mid_x = mid_x;
                    self.two_start_mid_y = mid_y;
                    self.two_mid_x = mid_x;
                    self.two_mid_y = mid_y;
                    self.two_dist = dist;
                    self.two_moved = false;
                    self.two_scroll_active = false;
                    self.two_last_dx = 0;
                    self.two_last_dy = 0;
                    self.two_last_dt_ms = INERTIA_TICK_MS;
                    None
                } else {
                    let dx = mid_x - self.two_mid_x;
                    let dy = mid_y - self.two_mid_y;
                    let delta_dist = dist - self.two_dist;
                    let total_move = (mid_x - self.two_start_mid_x)
                        .abs()
                        .max((mid_y - self.two_start_mid_y).abs());
                    if total_move > TAP_MAX_MOVE {
                        self.two_moved = true;
                    }
                    let move_mag = dx.abs().max(dy.abs());
                    let dt_ms = ts_ms.saturating_sub(self.two_last_ms).max(1);

                    if delta_dist.abs() >= PINCH_THRESHOLD && delta_dist.abs() > move_mag {
                        let base = self.two_dist.max(1) as i64;
                        let scale_delta_permille = ((delta_dist as i64 * 1000) / base) as i32;
                        self.two_dist = dist;
                        self.two_mid_x = mid_x;
                        self.two_mid_y = mid_y;
                        self.two_last_ms = ts_ms;
                        self.two_moved = true;
                        self.two_scroll_active = false;
                        Some(PrecisionGestureEvent::PinchZoom {
                            scale_delta_permille,
                        })
                    } else if dx.abs() >= SCROLL_THRESHOLD || dy.abs() >= SCROLL_THRESHOLD {
                        self.two_mid_x = mid_x;
                        self.two_mid_y = mid_y;
                        self.two_dist = dist;
                        self.two_last_ms = ts_ms;
                        self.two_moved = true;
                        self.two_scroll_active = true;
                        self.two_last_dx = dx;
                        self.two_last_dy = dy;
                        self.two_last_dt_ms = dt_ms;
                        Some(PrecisionGestureEvent::TwoFingerScroll {
                            dx,
                            dy,
                            inertial: false,
                        })
                    } else {
                        None
                    }
                }
            }
            3 => {
                self.two_tracking = false;
                self.two_scroll_active = false;
                self.four_tracking = false;
                self.four_fired = false;

                let cx = ((valid[0].x as i32) + (valid[1].x as i32) + (valid[2].x as i32)) / 3;
                let cy = ((valid[0].y as i32) + (valid[1].y as i32) + (valid[2].y as i32)) / 3;

                if !self.three_tracking {
                    self.three_tracking = true;
                    self.three_anchor_x = cx;
                    self.three_anchor_y = cy;
                    self.three_fired = false;
                    None
                } else if !self.three_fired {
                    let dx = cx - self.three_anchor_x;
                    let dy = cy - self.three_anchor_y;
                    if dy <= -SWIPE3_THRESHOLD && dy.abs() >= dx.abs() {
                        self.three_fired = true;
                        Some(PrecisionGestureEvent::ThreeFingerSwipeUp)
                    } else if dx >= SWIPE3_THRESHOLD && dx.abs() > dy.abs() {
                        self.three_fired = true;
                        Some(PrecisionGestureEvent::ThreeFingerSwipeRight)
                    } else if dx <= -SWIPE3_THRESHOLD && dx.abs() > dy.abs() {
                        self.three_fired = true;
                        Some(PrecisionGestureEvent::ThreeFingerSwipeLeft)
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            _ => {
                self.two_tracking = false;
                self.two_scroll_active = false;
                self.three_tracking = false;
                self.three_fired = false;

                let spread = four_finger_mean_radius(&valid);
                if !self.four_tracking {
                    self.four_tracking = true;
                    self.four_anchor_spread = spread;
                    self.four_fired = false;
                    None
                } else if !self.four_fired
                    && spread.saturating_sub(self.four_anchor_spread)
                        >= FOUR_FINGER_SPREAD_THRESHOLD
                {
                    self.four_fired = true;
                    Some(PrecisionGestureEvent::FourFingerSpread)
                } else {
                    None
                }
            }
        };

        self.prev_count = n;
        event
    }

    /// Advances inertial two-finger scrolling by one 16ms tick and returns `(dx, dy)` until stopped.
    #[allow(dead_code)]
    pub fn tick_inertia(&mut self) -> Option<(i32, i32)> {
        self.inertia.tick()
    }

    /// Convenience wrapper returning inertial scroll ticks as [`PrecisionGestureEvent::TwoFingerScroll`].
    #[allow(dead_code)]
    pub fn tick_inertia_event(&mut self) -> Option<PrecisionGestureEvent> {
        self.tick_inertia()
            .map(|(dx, dy)| PrecisionGestureEvent::TwoFingerScroll {
                dx,
                dy,
                inertial: true,
            })
    }
}

/// Probes the PCI bus for Serial Bus I2C host controllers (`class=0x0C, subclass=0x80`).
#[allow(dead_code)]
pub fn probe_i2c_controllers() -> usize {
    pci::devices()
        .iter()
        .filter(|d| d.class_code == 0x0C && d.subclass == 0x80)
        .count()
}

/// Self-test covering I2C-HID descriptor decoding, tap, 2-finger vertical scroll, 2-finger pinch-zoom, and 3-finger Mission Control swipe.
#[allow(dead_code)]
pub fn i2c_hid_selftest() -> bool {
    // 1. I2C-HID 30-byte descriptor encode/decode & malformed rejection.
    let expected = I2cHidDesc {
        hid_desc_length: I2C_HID_DESC_LEN as u16,
        bcd_version: I2C_HID_BCD_VERSION,
        report_desc_length: 256,
        report_desc_register: 0x0002,
        input_register: 0x0003,
        max_input_length: 64,
        output_register: 0x0004,
        max_output_length: 32,
        command_register: 0x0005,
        data_register: 0x0006,
        vendor_id: 0x06CB,
        product_id: 0xCD41,
        version_id: 0x0001,
    };
    let wire = expected.encode();
    let Some(parsed) = I2cHidDesc::parse(&wire) else {
        return false;
    };
    if parsed != expected {
        return false;
    }
    if I2cHidDesc::parse(&wire[..16]).is_some() {
        return false;
    }
    let mut bad_ver = wire;
    bad_ver[2] = 0x00;
    bad_ver[3] = 0x02;
    if I2cHidDesc::parse(&bad_ver).is_some() {
        return false;
    }

    let mut rec = TouchpadGestureRecognizer::new();

    // 2. Single-finger tap detection.
    let g_down = rec.process_contacts(&[TouchContact::active(0, 500, 400, 60)], 100);
    let g_up = rec.process_contacts(&[], 160);
    if g_down != TouchGesture::None || g_up != TouchGesture::Tap {
        return false;
    }

    // 3. Two-finger vertical scroll detection.
    let s0 = rec.process_contacts(
        &[
            TouchContact::active(0, 400, 500, 70),
            TouchContact::active(1, 600, 500, 70),
        ],
        200,
    );
    let s1 = rec.process_contacts(
        &[
            TouchContact::active(0, 400, 540, 70),
            TouchContact::active(1, 600, 540, 70),
        ],
        220,
    );
    if s0 != TouchGesture::None || s1 != (TouchGesture::TwoFingerScroll { dx: 0, dy: 40 }) {
        return false;
    }
    let _ = rec.process_contacts(&[], 240);

    // 4. Two-finger pinch-zoom expansion detection (dist 100 -> 240, delta = +140).
    let p0 = rec.process_contacts(
        &[
            TouchContact::active(0, 450, 500, 75),
            TouchContact::active(1, 550, 500, 75),
        ],
        300,
    );
    let p1 = rec.process_contacts(
        &[
            TouchContact::active(0, 380, 500, 75),
            TouchContact::active(1, 620, 500, 75),
        ],
        330,
    );
    if p0 != TouchGesture::None {
        return false;
    }
    match p1 {
        TouchGesture::PinchZoom { delta } if delta == 140 => {}
        _ => return false,
    }
    let _ = rec.process_contacts(&[], 350);

    // 5. Three-finger upward Mission Control swipe detection (y: 600 -> 520, dy = -80).
    let m0 = rec.process_contacts(
        &[
            TouchContact::active(0, 350, 600, 80),
            TouchContact::active(1, 500, 600, 80),
            TouchContact::active(2, 650, 600, 80),
        ],
        400,
    );
    let m1 = rec.process_contacts(
        &[
            TouchContact::active(0, 350, 520, 80),
            TouchContact::active(1, 500, 520, 80),
            TouchContact::active(2, 650, 520, 80),
        ],
        440,
    );
    if m0 != TouchGesture::None || m1 != (TouchGesture::ThreeFingerSwipe { dir: SWIPE_DIR_UP }) {
        return false;
    }

    let i2c_buses = probe_i2c_controllers();
    serial_println!(
        "[wmos] i2c_hid ok desc_vid={:#06x} pid={:#06x} gestures=tap+scroll+pinch+swipe3 i2c_ctrl={}",
        parsed.vendor_id,
        parsed.product_id,
        i2c_buses
    );
    true
}
