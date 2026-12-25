use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::arch::io::inb;

/// Decoded keyboard input events consumed by the desktop and shell.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum KeyEvent {
    Char(u8),
    Backspace,
    Delete,
    Enter,
    Tab,
    Escape,
    Home,
    End,
    PageUp,
    PageDown,
    Up,
    Down,
    Left,
    Right,
    ShiftUp,
    ShiftDown,
    ShiftLeft,
    ShiftRight,
    ShiftHome,
    ShiftEnd,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    AltTab,
    CtrlTab,
    CtrlSpace,
    Ctrl(u8),
}

const QUEUE_CAP: usize = 512;

struct RingBuffer {
    head: AtomicUsize,
    tail: AtomicUsize,
    buf: [UnsafeCell<Option<KeyEvent>>; QUEUE_CAP],
}

unsafe impl Sync for RingBuffer {}

const EMPTY_SLOT: UnsafeCell<Option<KeyEvent>> = UnsafeCell::new(None);

static KEY_QUEUE: RingBuffer = RingBuffer {
    head: AtomicUsize::new(0),
    tail: AtomicUsize::new(0),
    buf: [EMPTY_SLOT; QUEUE_CAP],
};

static KEY_IRQ_COUNT: AtomicU64 = AtomicU64::new(0);
static LEFT_SHIFT: AtomicBool = AtomicBool::new(false);
static RIGHT_SHIFT: AtomicBool = AtomicBool::new(false);
static LEFT_CTRL: AtomicBool = AtomicBool::new(false);
static RIGHT_CTRL: AtomicBool = AtomicBool::new(false);
static LEFT_ALT: AtomicBool = AtomicBool::new(false);
static RIGHT_ALT: AtomicBool = AtomicBool::new(false);
static CAPS_LOCK: AtomicBool = AtomicBool::new(false);
static EXTENDED_E0: AtomicBool = AtomicBool::new(false);
static USB_PREV_KEYS: [core::sync::atomic::AtomicU8; 6] = [
    core::sync::atomic::AtomicU8::new(0),
    core::sync::atomic::AtomicU8::new(0),
    core::sync::atomic::AtomicU8::new(0),
    core::sync::atomic::AtomicU8::new(0),
    core::sync::atomic::AtomicU8::new(0),
    core::sync::atomic::AtomicU8::new(0),
];
static USB_KEY_REPORTS: AtomicU64 = AtomicU64::new(0);

/// Decodes a standard 8-byte USB HID Boot Protocol keyboard report (Usage Page 0x07) into [`KeyEvent`]s.
pub fn inject_usb_hid_report(report: &[u8; 8]) {
    USB_KEY_REPORTS.fetch_add(1, Ordering::Relaxed);
    let mods = report[0];
    let shift = (mods & 0x22) != 0; // Left Shift (0x02) or Right Shift (0x20)
    let ctrl = (mods & 0x11) != 0; // Left Ctrl (0x01) or Right Ctrl (0x10)
    let alt = (mods & 0x44) != 0; // Left Alt (0x04) or Right Alt (0x40)

    let mut prev = [0u8; 6];
    for i in 0..6 {
        prev[i] = USB_PREV_KEYS[i].load(Ordering::Relaxed);
    }

    for &usage in &report[2..8] {
        if usage == 0 || usage == 1 {
            continue;
        }
        if prev.contains(&usage) {
            continue;
        }
        if usage == 0x39 {
            let cur = CAPS_LOCK.load(Ordering::Relaxed);
            CAPS_LOCK.store(!cur, Ordering::Relaxed);
            continue;
        }
        if let Some(ev) = usb_usage_to_event(usage, shift, ctrl, alt, CAPS_LOCK.load(Ordering::Relaxed)) {
            push_event(ev);
        }
    }

    for i in 0..6 {
        USB_PREV_KEYS[i].store(report[2 + i], Ordering::Relaxed);
    }
}

/// Returns total USB HID keyboard reports decoded.
#[inline]
pub fn usb_report_count() -> u64 {
    USB_KEY_REPORTS.load(Ordering::Relaxed)
}

/// Promotes directional and line-boundary navigation keys to their Shift-selection
/// variants when `shift` is active; all other events pass through unchanged.
#[inline]
pub fn decode_nav_with_shift(base: KeyEvent, shift: bool) -> KeyEvent {
    if !shift {
        return base;
    }
    match base {
        KeyEvent::Up => KeyEvent::ShiftUp,
        KeyEvent::Down => KeyEvent::ShiftDown,
        KeyEvent::Left => KeyEvent::ShiftLeft,
        KeyEvent::Right => KeyEvent::ShiftRight,
        KeyEvent::Home => KeyEvent::ShiftHome,
        KeyEvent::End => KeyEvent::ShiftEnd,
        other => other,
    }
}

fn usb_usage_to_event(usage: u8, shift: bool, ctrl: bool, alt: bool, caps: bool) -> Option<KeyEvent> {
    match usage {
        0x04..=0x1D => {
            let base = b'a' + (usage - 0x04);
            if ctrl {
                Some(KeyEvent::Ctrl(base))
            } else if shift ^ caps {
                Some(KeyEvent::Char(base.to_ascii_uppercase()))
            } else {
                Some(KeyEvent::Char(base))
            }
        }
        0x1E..=0x27 => {
            const DIGITS: [u8; 10] = *b"1234567890";
            const SHIFTS: [u8; 10] = *b"!@#$%^&*()";
            let i = (usage - 0x1E) as usize;
            if ctrl && i < 4 {
                Some(KeyEvent::Ctrl(DIGITS[i]))
            } else {
                Some(KeyEvent::Char(if shift { SHIFTS[i] } else { DIGITS[i] }))
            }
        }
        0x28 => Some(KeyEvent::Enter),
        0x29 => Some(KeyEvent::Escape),
        0x2A => Some(KeyEvent::Backspace),
        0x2B => Some(if alt {
            KeyEvent::AltTab
        } else if ctrl {
            KeyEvent::CtrlTab
        } else {
            KeyEvent::Tab
        }),
        0x2C => Some(if ctrl { KeyEvent::CtrlSpace } else { KeyEvent::Char(b' ') }),
        0x2D => Some(KeyEvent::Char(if shift { b'_' } else { b'-' })),
        0x2E => Some(KeyEvent::Char(if shift { b'+' } else { b'=' })),
        0x2F => Some(KeyEvent::Char(if shift { b'{' } else { b'[' })),
        0x30 => Some(KeyEvent::Char(if shift { b'}' } else { b']' })),
        0x31 | 0x32 => Some(KeyEvent::Char(if shift { b'|' } else { b'\\' })),
        0x33 => Some(KeyEvent::Char(if shift { b':' } else { b';' })),
        0x34 => Some(KeyEvent::Char(if shift { b'"' } else { b'\'' })),
        0x35 => Some(KeyEvent::Char(if shift { b'~' } else { b'`' })),
        0x36 => Some(KeyEvent::Char(if shift { b'<' } else { b',' })),
        0x37 => Some(KeyEvent::Char(if shift { b'>' } else { b'.' })),
        0x38 => Some(KeyEvent::Char(if shift { b'?' } else { b'/' })),
        0x3A => Some(KeyEvent::F1),
        0x3B => Some(KeyEvent::F2),
        0x3C => Some(KeyEvent::F3),
        0x3D => Some(KeyEvent::F4),
        0x3E => Some(KeyEvent::F5),
        0x3F => Some(KeyEvent::F6),
        0x4A => Some(decode_nav_with_shift(KeyEvent::Home, shift)),
        0x4B => Some(KeyEvent::PageUp),
        0x4C => Some(KeyEvent::Delete),
        0x4D => Some(decode_nav_with_shift(KeyEvent::End, shift)),
        0x4E => Some(KeyEvent::PageDown),
        0x4F => Some(decode_nav_with_shift(KeyEvent::Right, shift)),
        0x50 => Some(decode_nav_with_shift(KeyEvent::Left, shift)),
        0x51 => Some(decode_nav_with_shift(KeyEvent::Down, shift)),
        0x52 => Some(decode_nav_with_shift(KeyEvent::Up, shift)),
        0x54 => Some(KeyEvent::Char(b'/')),
        0x55 => Some(KeyEvent::Char(b'*')),
        0x56 => Some(KeyEvent::Char(b'-')),
        0x57 => Some(KeyEvent::Char(b'+')),
        0x58 => Some(KeyEvent::Enter),
        0x59..=0x62 => {
            const KP: [u8; 10] = *b"1234567890";
            Some(KeyEvent::Char(KP[(usage - 0x59) as usize]))
        }
        0x63 => Some(KeyEvent::Char(b'.')),
        _ => None,
    }
}

const NORMAL_MAP: [u8; 89] = [
    0, 0, b'1', b'2', b'3', b'4', b'5', b'6', b'7', b'8', b'9', b'0', b'-', b'=', 0, 0,
    b'q', b'w', b'e', b'r', b't', b'y', b'u', b'i', b'o', b'p', b'[', b']', 0, 0,
    b'a', b's', b'd', b'f', b'g', b'h', b'j', b'k', b'l', b';', b'\'', b'`', 0, b'\\',
    b'z', b'x', b'c', b'v', b'b', b'n', b'm', b',', b'.', b'/', 0, b'*', 0, b' ',
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    b'7', b'8', b'9', b'-', b'4', b'5', b'6', b'+', b'1', b'2', b'3', b'0', b'.',
    0, 0, 0, 0, 0,
];

const SHIFT_MAP: [u8; 89] = [
    0, 0, b'!', b'@', b'#', b'$', b'%', b'^', b'&', b'*', b'(', b')', b'_', b'+', 0, 0,
    b'Q', b'W', b'E', b'R', b'T', b'Y', b'U', b'I', b'O', b'P', b'{', b'}', 0, 0,
    b'A', b'S', b'D', b'F', b'G', b'H', b'J', b'K', b'L', b':', b'"', b'~', 0, b'|',
    b'Z', b'X', b'C', b'V', b'B', b'N', b'M', b'<', b'>', b'?', 0, b'*', 0, b' ',
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    b'7', b'8', b'9', b'-', b'4', b'5', b'6', b'+', b'1', b'2', b'3', b'0', b'.',
    0, 0, 0, 0, 0,
];

#[inline]
fn push_event(ev: KeyEvent) {
    let head = KEY_QUEUE.head.load(Ordering::Relaxed);
    let next = (head + 1) & (QUEUE_CAP - 1);
    if next != KEY_QUEUE.tail.load(Ordering::Acquire) {
        unsafe {
            *KEY_QUEUE.buf[head].get() = Some(ev);
        }
        KEY_QUEUE.head.store(next, Ordering::Release);
    }
}

/// Handles PS/2 keyboard IRQ1 by decoding Set 1 scancodes into [`KeyEvent`]s.
pub fn on_irq() {
    let status = unsafe { inb(0x64) };
    if (status & 0x01) == 0 || (status & 0x20) != 0 {
        return;
    }

    let scancode = unsafe { inb(0x60) };
    KEY_IRQ_COUNT.fetch_add(1, Ordering::Relaxed);

    if scancode == 0xE0 {
        EXTENDED_E0.store(true, Ordering::Relaxed);
        return;
    }

    if EXTENDED_E0.swap(false, Ordering::Relaxed) {
        match scancode {
            0x1D => {
                RIGHT_CTRL.store(true, Ordering::Relaxed);
                return;
            }
            0x9D => {
                RIGHT_CTRL.store(false, Ordering::Relaxed);
                return;
            }
            0x38 => {
                RIGHT_ALT.store(true, Ordering::Relaxed);
                return;
            }
            0xB8 => {
                RIGHT_ALT.store(false, Ordering::Relaxed);
                return;
            }
            _ => {}
        }
        if (scancode & 0x80) != 0 {
            return;
        }
        let shift = LEFT_SHIFT.load(Ordering::Relaxed) || RIGHT_SHIFT.load(Ordering::Relaxed);
        match scancode {
            0x47 => push_event(decode_nav_with_shift(KeyEvent::Home, shift)),
            0x48 => push_event(decode_nav_with_shift(KeyEvent::Up, shift)),
            0x49 => push_event(KeyEvent::PageUp),
            0x4B => push_event(decode_nav_with_shift(KeyEvent::Left, shift)),
            0x4D => push_event(decode_nav_with_shift(KeyEvent::Right, shift)),
            0x4F => push_event(decode_nav_with_shift(KeyEvent::End, shift)),
            0x50 => push_event(decode_nav_with_shift(KeyEvent::Down, shift)),
            0x51 => push_event(KeyEvent::PageDown),
            0x53 => push_event(KeyEvent::Delete),
            _ => {}
        }
        return;
    }

    match scancode {
        0x1D => {
            LEFT_CTRL.store(true, Ordering::Relaxed);
            return;
        }
        0x9D => {
            LEFT_CTRL.store(false, Ordering::Relaxed);
            return;
        }
        0x2A => {
            LEFT_SHIFT.store(true, Ordering::Relaxed);
            return;
        }
        0xAA => {
            LEFT_SHIFT.store(false, Ordering::Relaxed);
            return;
        }
        0x36 => {
            RIGHT_SHIFT.store(true, Ordering::Relaxed);
            return;
        }
        0xB6 => {
            RIGHT_SHIFT.store(false, Ordering::Relaxed);
            return;
        }
        0x38 => {
            LEFT_ALT.store(true, Ordering::Relaxed);
            return;
        }
        0xB8 => {
            LEFT_ALT.store(false, Ordering::Relaxed);
            return;
        }
        0x3A => {
            let prev = CAPS_LOCK.load(Ordering::Relaxed);
            CAPS_LOCK.store(!prev, Ordering::Relaxed);
            return;
        }
        _ => {}
    }

    if (scancode & 0x80) != 0 {
        return;
    }

    match scancode {
        0x01 => push_event(KeyEvent::Escape),
        0x0E => push_event(KeyEvent::Backspace),
        0x0F => {
            if LEFT_ALT.load(Ordering::Relaxed) || RIGHT_ALT.load(Ordering::Relaxed) {
                push_event(KeyEvent::AltTab);
            } else if LEFT_CTRL.load(Ordering::Relaxed) || RIGHT_CTRL.load(Ordering::Relaxed) {
                push_event(KeyEvent::CtrlTab);
            } else {
                push_event(KeyEvent::Tab);
            }
        }
        0x1C => push_event(KeyEvent::Enter),
        0x3B => push_event(KeyEvent::F1),
        0x3C => push_event(KeyEvent::F2),
        0x3D => push_event(KeyEvent::F3),
        0x3E => push_event(KeyEvent::F4),
        0x3F => push_event(KeyEvent::F5),
        0x40 => push_event(KeyEvent::F6),
        0x39 if LEFT_CTRL.load(Ordering::Relaxed) || RIGHT_CTRL.load(Ordering::Relaxed) => {
            push_event(KeyEvent::CtrlSpace)
        }
        code => {
            let idx = code as usize;
            if idx < NORMAL_MAP.len() {
                let shift = LEFT_SHIFT.load(Ordering::Relaxed) || RIGHT_SHIFT.load(Ordering::Relaxed);
                let ctrl = LEFT_CTRL.load(Ordering::Relaxed) || RIGHT_CTRL.load(Ordering::Relaxed);
                let caps = CAPS_LOCK.load(Ordering::Relaxed);
                let base_ch = NORMAL_MAP[idx];
                if base_ch != 0 {
                    if ctrl && (base_ch.is_ascii_lowercase() || matches!(base_ch, b'1'..=b'4')) {
                        push_event(KeyEvent::Ctrl(base_ch));
                        return;
                    }
                    let ch = if base_ch.is_ascii_lowercase() {
                        if shift ^ caps {
                            SHIFT_MAP[idx]
                        } else {
                            base_ch
                        }
                    } else if shift {
                        SHIFT_MAP[idx]
                    } else {
                        base_ch
                    };
                    if ch != 0 {
                        push_event(KeyEvent::Char(ch));
                    }
                }
            }
        }
    }
}

/// Pops the oldest pending [`KeyEvent`] from the SPSC ring buffer.
pub fn pop_event() -> Option<KeyEvent> {
    let tail = KEY_QUEUE.tail.load(Ordering::Relaxed);
    if tail == KEY_QUEUE.head.load(Ordering::Acquire) {
        return None;
    }
    let ev = unsafe { (*KEY_QUEUE.buf[tail].get()).take() };
    KEY_QUEUE
        .tail
        .store((tail + 1) & (QUEUE_CAP - 1), Ordering::Release);
    ev
}

/// Returns `true` if there is at least one buffered keyboard event waiting.
#[inline]
pub fn has_pending() -> bool {
    KEY_QUEUE.tail.load(Ordering::Acquire) != KEY_QUEUE.head.load(Ordering::Acquire)
}

/// Returns total PS/2 keyboard IRQ1 interrupts handled.
#[inline]
pub fn irq_count() -> u64 {
    KEY_IRQ_COUNT.load(Ordering::Relaxed)
}

/// Verifies `v79.0.0` `CtrlTab`, `PageUp`, `PageDown`, and Apple global shortcut key decoding.
#[allow(dead_code)]
pub fn keyboard_v68_selftest() -> bool {
    let ok = usb_usage_to_event(0x2B, false, true, false, false) == Some(KeyEvent::CtrlTab)
        && usb_usage_to_event(0x2B, false, false, true, false) == Some(KeyEvent::AltTab)
        && usb_usage_to_event(0x2B, false, false, false, false) == Some(KeyEvent::Tab)
        && usb_usage_to_event(0x4B, false, false, false, false) == Some(KeyEvent::PageUp)
        && usb_usage_to_event(0x4E, false, false, false, false) == Some(KeyEvent::PageDown)
        && usb_usage_to_event(0x1A, false, true, false, false) == Some(KeyEvent::Ctrl(b'w'))
        && usb_usage_to_event(0x10, false, true, false, false) == Some(KeyEvent::Ctrl(b'm'))
        && usb_usage_to_event(0x0B, false, true, false, false) == Some(KeyEvent::Ctrl(b'h'))
        && usb_usage_to_event(0x11, false, true, false, false) == Some(KeyEvent::Ctrl(b'n'));
    if ok {
        crate::serial_println!(
            "[wmos] keyboard_v68 selftest ok ctrl_tab=ok paging=ok shortcuts=ok"
        );
    }
    ok
}
