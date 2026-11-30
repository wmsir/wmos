use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::{cpu, pit};
use crate::net::tcp;
use crate::serial_println;

/// Remote commercial signage payload synced from an HTTP fleet server.
#[derive(Clone)]
pub struct FleetSignage {
    pub title: String,
    pub body: String,
    pub sync_count: u64,
    pub last_sync_secs: u64,
}

struct FleetLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<FleetSignage>>,
}

unsafe impl Sync for FleetLock {}

static FLEET: FleetLock = FleetLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct IrqGuard<'a> {
    lock: &'a FleetLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a FleetLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    #[inline]
    fn slot_mut(&mut self) -> &mut Option<FleetSignage> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

/// Initializes default fleet signage content for Kiosk mode.
pub fn init() {
    let mut guard = IrqGuard::acquire(&FLEET);
    *guard.slot_mut() = Some(FleetSignage {
        title: String::from("WMOS Smart Kiosk"),
        body: String::from("No remote signage synced yet. Run: fleet sync <ip> <port> <path>"),
        sync_count: 0,
        last_sync_secs: 0,
    });
}

/// Returns a snapshot of the active fleet signage message.
pub fn snapshot() -> FleetSignage {
    let mut guard = IrqGuard::acquire(&FLEET);
    guard
        .slot_mut()
        .clone()
        .unwrap_or(FleetSignage {
            title: String::from("WMOS Smart Kiosk"),
            body: String::from("Signage uninitialized"),
            sync_count: 0,
            last_sync_secs: 0,
        })
}

/// Fetches signage text over HTTP and updates the active [`FleetSignage`] state.
pub fn sync(ip: [u8; 4], port: u16, path: &str) -> Result<FleetSignage, &'static str> {
    let raw = tcp::http_get_body(ip, port, path)?;
    let text = String::from_utf8_lossy(&raw);

    let mut lines: Vec<&str> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            lines.push(trimmed);
        }
    }

    if lines.is_empty() {
        return Err("Empty fleet signage payload");
    }

    let title = String::from(lines[0]);
    let mut body = String::new();
    for (idx, line) in lines.iter().skip(1).enumerate() {
        if idx > 0 {
            body.push('\n');
        }
        body.push_str(line);
    }

    let now_secs = pit::uptime_secs();
    let updated = {
        let mut guard = IrqGuard::acquire(&FLEET);
        let prev_count = guard.slot_mut().as_ref().map_or(0, |s| s.sync_count);
        let next = FleetSignage {
            title,
            body,
            sync_count: prev_count + 1,
            last_sync_secs: now_secs,
        };
        *guard.slot_mut() = Some(next.clone());
        next
    };

    serial_println!("[wmos] fleet sync ok");
    Ok(updated)
}
