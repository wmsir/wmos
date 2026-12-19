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
        }
    }

    /// Creates an active touch contact at `(x, y)` with `pressure`.
    #[allow(dead_code)]
    pub const fn active(id: u8, x: u16, y: u16, pressure: u8) -> Self {
        Self {
            id,
            active: true,
            x,
            y,
            pressure,
        }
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
