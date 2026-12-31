//! Kernel Futex Wait-Queue Table (`user/futex.rs`).
//!
//! Provides `#![no_std]` fast userspace mutex (`FUTEX_WAIT` / `FUTEX_WAKE`) wait buckets
//! keyed by `(cr3_phys, uaddr)` so shared-address-space Ring-3 threads (`CLONE_VM`)
//! synchronize on identical physical pages while isolated processes never collide.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::cpu;
use crate::task;

/// Linux-compatible `futex(2)` wait operation (`*uaddr == expected` -> sleep/yield).
#[allow(dead_code)]
pub const FUTEX_WAIT: u64 = 0;

/// Linux-compatible `futex(2)` wake operation (wake up to `max_wake` waiters).
#[allow(dead_code)]
pub const FUTEX_WAKE: u64 = 1;

/// Linux-compatible `futex(2)` requeue operation (wake `val`, requeue up to `val2` to `uaddr2`).
#[allow(dead_code)]
pub const FUTEX_REQUEUE: u64 = 3;

/// Linux-compatible `futex(2)` compare-and-requeue operation (`*uaddr == val3` -> wake/requeue).
#[allow(dead_code)]
pub const FUTEX_CMP_REQUEUE: u64 = 4;

/// Linux-compatible `futex(2)` bitset wait operation.
#[allow(dead_code)]
pub const FUTEX_WAIT_BITSET: u64 = 9;

/// Linux-compatible `futex(2)` bitset wake operation.
#[allow(dead_code)]
pub const FUTEX_WAKE_BITSET: u64 = 10;

/// Linux-compatible `FUTEX_PRIVATE_FLAG` bit masked off when decoding the command.
#[allow(dead_code)]
pub const FUTEX_PRIVATE_FLAG: u64 = 128;

/// Linux-compatible `FUTEX_CLOCK_REALTIME` flag bit masked off when decoding the command.
#[allow(dead_code)]
pub const FUTEX_CLOCK_REALTIME: u64 = 256;

/// Command mask isolating the base futex opcode (`op & 0x7F`).
#[allow(dead_code)]
pub const FUTEX_CMD_MASK: u64 = 0x7F;

const EAGAIN: i64 = -11;
const ENOMEM: i64 = -12;
const EINVAL: i64 = -22;
const ENOSYS: i64 = -38;

const MAX_FUTEX_BUCKETS: usize = 64;

/// Cumulative kernel futex telemetry counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct FutexStats {
    pub waits: u64,
    pub wakes: u64,
    pub contentions: u64,
}

#[derive(Clone, Copy)]
struct FutexBucket {
    in_use: bool,
    cr3: u64,
    uaddr: u64,
    waiters: u32,
    wake_seq: u64,
}

impl FutexBucket {
    const fn empty() -> Self {
        Self {
            in_use: false,
            cr3: 0,
            uaddr: 0,
            waiters: 0,
            wake_seq: 0,
        }
    }
}

struct FutexTableLock {
    locked: AtomicBool,
    buckets: UnsafeCell<[FutexBucket; MAX_FUTEX_BUCKETS]>,
}

unsafe impl Sync for FutexTableLock {}

static FUTEX_TABLE: FutexTableLock = FutexTableLock {
    locked: AtomicBool::new(false),
    buckets: UnsafeCell::new([FutexBucket::empty(); MAX_FUTEX_BUCKETS]),
};

static TOTAL_WAITS: AtomicU64 = AtomicU64::new(0);
static TOTAL_WAKES: AtomicU64 = AtomicU64::new(0);
static TOTAL_CONTENTIONS: AtomicU64 = AtomicU64::new(0);

struct TableGuard<'a> {
    lock: &'a FutexTableLock,
    saved_if: bool,
}

impl<'a> TableGuard<'a> {
    fn acquire(lock: &'a FutexTableLock) -> Self {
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

    fn buckets(&self) -> &[FutexBucket; MAX_FUTEX_BUCKETS] {
        unsafe { &*self.lock.buckets.get() }
    }

    fn buckets_mut(&mut self) -> &mut [FutexBucket; MAX_FUTEX_BUCKETS] {
        unsafe { &mut *self.lock.buckets.get() }
    }
}

impl Drop for TableGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[inline]
const fn is_valid_uaddr(uaddr: u64) -> bool {
    uaddr != 0 && (uaddr & 3) == 0
}

/// Registers a waiter on `(cr3, uaddr)` when `cur_val == expected`, or returns `-EAGAIN` (`-11`).
///
/// Validates 4-byte alignment on `uaddr` (returning `-EINVAL` otherwise), records wait and
/// contention telemetry, releases the table lock, and yields the CPU so sibling threads run.
#[allow(dead_code)]
pub fn futex_wait(cr3: u64, uaddr: u64, expected: u32, cur_val: u32) -> i64 {
    if !is_valid_uaddr(uaddr) {
        return EINVAL;
    }
    if cur_val != expected {
        TOTAL_CONTENTIONS.fetch_add(1, Ordering::Relaxed);
        return EAGAIN;
    }

    let enqueue_rc = {
        let mut guard = TableGuard::acquire(&FUTEX_TABLE);
        let buckets = guard.buckets_mut();

        let mut target_idx = None;
        let mut free_idx = None;
        for (i, b) in buckets.iter().enumerate() {
            if b.in_use && b.cr3 == cr3 && b.uaddr == uaddr {
                target_idx = Some(i);
                break;
            }
            if !b.in_use && free_idx.is_none() {
                free_idx = Some(i);
            }
        }

        if let Some(idx) = target_idx {
            let b = &mut buckets[idx];
            if b.waiters > 0 {
                TOTAL_CONTENTIONS.fetch_add(1, Ordering::Relaxed);
            }
            b.waiters = b.waiters.saturating_add(1);
            TOTAL_WAITS.fetch_add(1, Ordering::Relaxed);
            0
        } else if let Some(idx) = free_idx {
            buckets[idx] = FutexBucket {
                in_use: true,
                cr3,
                uaddr,
                waiters: 1,
                wake_seq: 0,
            };
            TOTAL_WAITS.fetch_add(1, Ordering::Relaxed);
            0
        } else {
            ENOMEM
        }
    };

    if enqueue_rc != 0 {
        return enqueue_rc;
    }

    task::yield_now();
    0
}

/// Wakes up to `max_wake` waiters blocked on `(cr3, uaddr)` and returns the count woken.
#[allow(dead_code)]
pub fn futex_wake(cr3: u64, uaddr: u64, max_wake: u32) -> i64 {
    if !is_valid_uaddr(uaddr) {
        return EINVAL;
    }
    if max_wake == 0 {
        return 0;
    }

    let mut guard = TableGuard::acquire(&FUTEX_TABLE);
    let buckets = guard.buckets_mut();
    for b in buckets.iter_mut() {
        if b.in_use && b.cr3 == cr3 && b.uaddr == uaddr {
            let woken = b.waiters.min(max_wake);
            b.waiters -= woken;
            b.wake_seq = b.wake_seq.saturating_add(1);
            if b.waiters == 0 {
                *b = FutexBucket::empty();
            }
            if woken > 0 {
                TOTAL_WAKES.fetch_add(woken as u64, Ordering::Relaxed);
            }
            return woken as i64;
        }
    }
    0
}

/// Dispatches a raw Linux `SYS_FUTEX` command (`FUTEX_WAIT` / `FUTEX_WAKE`) for `(cr3, uaddr)`.
#[allow(dead_code)]
pub fn futex_dispatch(cr3: u64, uaddr: u64, op: u64, val: u32, cur_val: u32) -> i64 {
    match op & FUTEX_CMD_MASK {
        FUTEX_WAIT => futex_wait(cr3, uaddr, val, cur_val),
        FUTEX_WAKE => futex_wake(cr3, uaddr, val),
        _ => ENOSYS,
    }
}

/// Returns the number of queued waiters on `(cr3, uaddr)`.
#[allow(dead_code)]
pub fn waiter_count(cr3: u64, uaddr: u64) -> u32 {
    if !is_valid_uaddr(uaddr) {
        return 0;
    }
    let guard = TableGuard::acquire(&FUTEX_TABLE);
    for b in guard.buckets().iter() {
        if b.in_use && b.cr3 == cr3 && b.uaddr == uaddr {
            return b.waiters;
        }
    }
    0
}

/// Returns `true` if at least one waiter is currently queued on `(cr3, uaddr)`.
#[allow(dead_code)]
pub fn has_waiters(cr3: u64, uaddr: u64) -> bool {
    waiter_count(cr3, uaddr) > 0
}

/// Removes all futex buckets belonging to an exiting address space `cr3`, returning slots freed.
#[allow(dead_code)]
pub fn clear_address_space(cr3: u64) -> usize {
    let mut guard = TableGuard::acquire(&FUTEX_TABLE);
    let mut cleared = 0usize;
    for b in guard.buckets_mut().iter_mut() {
        if b.in_use && b.cr3 == cr3 {
            *b = FutexBucket::empty();
            cleared += 1;
        }
    }
    cleared
}

/// Records an intra-process Ring-3 thread futex wait event in global telemetry counters.
#[allow(dead_code)]
pub fn record_wait(contended: bool) {
    TOTAL_WAITS.fetch_add(1, Ordering::Relaxed);
    if contended {
        TOTAL_CONTENTIONS.fetch_add(1, Ordering::Relaxed);
    }
}

/// Records an intra-process Ring-3 thread futex wakeup count in global telemetry counters.
#[allow(dead_code)]
pub fn record_wake(woken: u64) {
    if woken > 0 {
        TOTAL_WAKES.fetch_add(woken, Ordering::Relaxed);
    }
}

/// Records an intra-process Ring-3 thread futex value-mismatch contention in global telemetry counters.
#[allow(dead_code)]
pub fn record_contention() {
    TOTAL_CONTENTIONS.fetch_add(1, Ordering::Relaxed);
}

/// Returns a snapshot of cumulative kernel futex wait, wake, and contention statistics.
#[allow(dead_code)]
pub fn stats() -> FutexStats {
    FutexStats {
        waits: TOTAL_WAITS.load(Ordering::Acquire),
        wakes: TOTAL_WAKES.load(Ordering::Acquire),
        contentions: TOTAL_CONTENTIONS.load(Ordering::Acquire),
    }
}

/// Runs a deterministic kernel-space verification of `(cr3, uaddr)` isolation, `EAGAIN`, and wake counts.
#[allow(dead_code)]
pub fn futex_selftest() -> bool {
    const TEST_CR3_A: u64 = 0xFFFF_0000_000A_0000;
    const TEST_CR3_B: u64 = 0xFFFF_0000_000B_0000;
    const TEST_ADDR: u64 = 0x0000_0000_2000_0100;

    if futex_wait(TEST_CR3_A, TEST_ADDR + 1, 0, 0) != EINVAL {
        return false;
    }
    if futex_wait(TEST_CR3_A, TEST_ADDR, 1, 2) != EAGAIN {
        return false;
    }
    if has_waiters(TEST_CR3_A, TEST_ADDR) {
        return false;
    }
    if futex_wait(TEST_CR3_A, TEST_ADDR, 1, 1) != 0 {
        return false;
    }
    if futex_wait(TEST_CR3_A, TEST_ADDR, 1, 1) != 0 {
        clear_address_space(TEST_CR3_A);
        return false;
    }
    if !has_waiters(TEST_CR3_A, TEST_ADDR) || has_waiters(TEST_CR3_B, TEST_ADDR) {
        clear_address_space(TEST_CR3_A);
        return false;
    }
    let w1 = futex_wake(TEST_CR3_A, TEST_ADDR, 1);
    let still_waiting = has_waiters(TEST_CR3_A, TEST_ADDR);
    let w2 = futex_wake(TEST_CR3_A, TEST_ADDR, 4);
    let cleared = !has_waiters(TEST_CR3_A, TEST_ADDR);
    clear_address_space(TEST_CR3_A);
    clear_address_space(TEST_CR3_B);
    w1 == 1 && still_waiting && w2 == 1 && cleared
}
