use alloc::string::String;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;

struct ClipLock {
    locked: AtomicBool,
    inner: UnsafeCell<String>,
}

unsafe impl Sync for ClipLock {}

static CLIP: ClipLock = ClipLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(String::new()),
};

struct IrqGuard<'a> {
    lock: &'a ClipLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a ClipLock) -> Self {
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
    fn text_mut(&mut self) -> &mut String {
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

/// Replaces the global OS clipboard contents with `text`.
pub fn set(text: &str) {
    let mut g = IrqGuard::acquire(&CLIP);
    let buf = g.text_mut();
    buf.clear();
    buf.push_str(text);
}

/// Returns a clone of the current global OS clipboard text.
pub fn get() -> String {
    let mut g = IrqGuard::acquire(&CLIP);
    g.text_mut().clone()
}
