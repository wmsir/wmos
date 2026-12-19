//! Fine-grained SMP synchronization primitives (`TicketSpinLock`, `RwSpinLock`),
//! per-CPU IRQ-safe lock nesting, lock-ordering deadlock detector, and lock telemetry.

use core::arch::asm;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};

use crate::arch::apic;

const MAX_CPUS: usize = 16;
const MAX_LOCK_DEPTH: usize = 16;
const WRITER_BIT: u64 = 1u64 << 63;

/// Opt-out level for locks excluded from strict hierarchy checks.
#[allow(dead_code)]
pub const LOCK_LEVEL_UNORDERED: u8 = 0;
/// Outer subsystem lock level (FS, VFS, Net, IPC).
#[allow(dead_code)]
pub const LOCK_LEVEL_SUBSYSTEM: u8 = 10;
/// Scheduler and per-CPU runqueue lock level.
#[allow(dead_code)]
pub const LOCK_LEVEL_SCHED: u8 = 20;
/// Virtual memory manager (page table) lock level.
#[allow(dead_code)]
pub const LOCK_LEVEL_VMM: u8 = 30;
/// Physical frame allocator and heap lock level.
#[allow(dead_code)]
pub const LOCK_LEVEL_PMM: u8 = 40;
/// Hardware device driver lock level.
#[allow(dead_code)]
pub const LOCK_LEVEL_DRIVER: u8 = 50;
/// Default lock hierarchy level for [`TicketSpinLock::new`] and [`RwSpinLock::new`].
#[allow(dead_code)]
pub const LOCK_LEVEL_DEFAULT: u8 = 60;
/// Innermost leaf lock level (telemetry, counters, serial).
#[allow(dead_code)]
pub const LOCK_LEVEL_LEAF: u8 = 100;

/// Global kernel lock telemetry snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LockStats {
    pub acquisitions: u64,
    pub contentions: u64,
    pub rw_reads: u64,
    pub rw_writes: u64,
    pub hierarchy_violations: u64,
}

static LOCK_ACQUISITIONS: AtomicU64 = AtomicU64::new(0);
static LOCK_CONTENTIONS: AtomicU64 = AtomicU64::new(0);
static RW_READS: AtomicU64 = AtomicU64::new(0);
static RW_WRITES: AtomicU64 = AtomicU64::new(0);
static HIERARCHY_VIOLATIONS: AtomicU64 = AtomicU64::new(0);
static STRICT_HIERARCHY_PANIC: AtomicBool = AtomicBool::new(false);

/// Cache-line-aligned per-CPU IRQ nesting and lock-ordering stack.
#[repr(C, align(64))]
struct PerCpuLockState {
    irq_depth: AtomicU32,
    saved_if: AtomicBool,
    level_depth: AtomicUsize,
    level_stack: [AtomicU8; MAX_LOCK_DEPTH],
}

impl PerCpuLockState {
    const fn new() -> Self {
        Self {
            irq_depth: AtomicU32::new(0),
            saved_if: AtomicBool::new(false),
            level_depth: AtomicUsize::new(0),
            level_stack: [const { AtomicU8::new(0) }; MAX_LOCK_DEPTH],
        }
    }
}

static PER_CPU_LOCKS: [PerCpuLockState; MAX_CPUS] = [const { PerCpuLockState::new() }; MAX_CPUS];

#[inline]
fn save_and_disable_irq() -> bool {
    let rflags: u64;
    unsafe {
        asm!(
            "pushfq",
            "pop {flags}",
            "cli",
            flags = out(reg) rflags,
        );
    }
    (rflags & (1u64 << 9)) != 0
}

#[inline]
fn restore_irq(was_enabled: bool) {
    if was_enabled {
        unsafe {
            asm!("sti", options(nomem, nostack));
        }
    }
}

#[inline]
fn current_cpu_index() -> usize {
    (apic::lapic_id() as usize) & (MAX_CPUS - 1)
}

#[inline]
fn irq_enter() -> usize {
    let was_enabled = save_and_disable_irq();
    let cpu_idx = current_cpu_index();
    let state = &PER_CPU_LOCKS[cpu_idx];
    let prev = state.irq_depth.load(Ordering::Relaxed);
    if prev == 0 {
        state.saved_if.store(was_enabled, Ordering::Relaxed);
    }
    state
        .irq_depth
        .store(prev.saturating_add(1), Ordering::Relaxed);
    cpu_idx
}

#[inline]
fn irq_exit(cpu_idx: usize) {
    let state = &PER_CPU_LOCKS[cpu_idx];
    let cur = state.irq_depth.load(Ordering::Relaxed);
    if cur <= 1 {
        let restore = state.saved_if.load(Ordering::Relaxed);
        state.irq_depth.store(0, Ordering::Relaxed);
        restore_irq(restore);
    } else {
        state.irq_depth.store(cur - 1, Ordering::Relaxed);
    }
}

/// Pure lock-ordering predicate: exclusive locks require strictly ascending levels (`next > held`),
/// while shared read locks allow same-level re-entry (`next >= held`).
#[inline]
pub fn check_hierarchy_order(max_held: Option<u8>, next_level: u8, exclusive: bool) -> bool {
    if next_level == LOCK_LEVEL_UNORDERED {
        return true;
    }
    match max_held {
        None => true,
        Some(held) => {
            if exclusive {
                next_level > held
            } else {
                next_level >= held
            }
        }
    }
}

#[inline]
fn push_lock_level(cpu_idx: usize, level: u8, exclusive: bool) {
    let state = &PER_CPU_LOCKS[cpu_idx];
    let depth = state.level_depth.load(Ordering::Relaxed);
    let tracked = depth.min(MAX_LOCK_DEPTH);

    let mut max_held: Option<u8> = None;
    for i in 0..tracked {
        let lv = state.level_stack[i].load(Ordering::Relaxed);
        if lv != LOCK_LEVEL_UNORDERED {
            max_held = Some(match max_held {
                Some(prev) if prev >= lv => prev,
                _ => lv,
            });
        }
    }

    if !check_hierarchy_order(max_held, level, exclusive) {
        HIERARCHY_VIOLATIONS.fetch_add(1, Ordering::Relaxed);
        if STRICT_HIERARCHY_PANIC.load(Ordering::Relaxed) {
            panic!(
                "lock hierarchy violation: held_max={} next={} exclusive={}",
                max_held.unwrap_or(0),
                level,
                exclusive
            );
        }
    }

    if depth < MAX_LOCK_DEPTH {
        state.level_stack[depth].store(level, Ordering::Relaxed);
    }
    state
        .level_depth
        .store(depth.saturating_add(1), Ordering::Relaxed);
}

#[inline]
fn pop_lock_level(cpu_idx: usize, level: u8) {
    let state = &PER_CPU_LOCKS[cpu_idx];
    let depth = state.level_depth.load(Ordering::Relaxed);
    if depth == 0 {
        return;
    }
    if depth > MAX_LOCK_DEPTH {
        state.level_depth.store(depth - 1, Ordering::Relaxed);
        return;
    }

    for i in (0..depth).rev() {
        if state.level_stack[i].load(Ordering::Relaxed) == level {
            for j in i..(depth - 1) {
                let next_val = state.level_stack[j + 1].load(Ordering::Relaxed);
                state.level_stack[j].store(next_val, Ordering::Relaxed);
            }
            state.level_depth.store(depth - 1, Ordering::Relaxed);
            return;
        }
    }

    state.level_depth.store(depth - 1, Ordering::Relaxed);
}

/// Controls whether a detected lock-ordering violation triggers an immediate kernel panic.
#[allow(dead_code)]
pub fn set_strict_hierarchy_panic(enabled: bool) {
    STRICT_HIERARCHY_PANIC.store(enabled, Ordering::Release);
}

/// Returns the current CPU's nested held lock depth.
#[allow(dead_code)]
pub fn current_lock_depth() -> usize {
    let cpu_idx = current_cpu_index();
    PER_CPU_LOCKS[cpu_idx].level_depth.load(Ordering::Relaxed)
}

/// Returns a snapshot of global kernel lock acquisition, contention, and hierarchy counters.
#[allow(dead_code)]
pub fn stats() -> LockStats {
    LockStats {
        acquisitions: LOCK_ACQUISITIONS.load(Ordering::Relaxed),
        contentions: LOCK_CONTENTIONS.load(Ordering::Relaxed),
        rw_reads: RW_READS.load(Ordering::Relaxed),
        rw_writes: RW_WRITES.load(Ordering::Relaxed),
        hierarchy_violations: HIERARCHY_VIOLATIONS.load(Ordering::Relaxed),
    }
}

/// Fair FIFO ticket spinlock with IRQ save/restore guard, lock-hierarchy validation, and telemetry.
#[repr(C)]
pub struct TicketSpinLock<T> {
    next_ticket: AtomicU64,
    now_serving: AtomicU64,
    level: u8,
    name: &'static str,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for TicketSpinLock<T> {}
unsafe impl<T: Send> Send for TicketSpinLock<T> {}

impl<T> TicketSpinLock<T> {
    /// Creates a new ticket spinlock with [`LOCK_LEVEL_DEFAULT`].
    #[allow(dead_code)]
    pub const fn new(data: T) -> Self {
        Self::with_level(data, LOCK_LEVEL_DEFAULT, "ticket_lock")
    }

    /// Creates a new ticket spinlock at an explicit lock-hierarchy `level` and diagnostic `name`.
    pub const fn with_level(data: T, level: u8, name: &'static str) -> Self {
        Self {
            next_ticket: AtomicU64::new(0),
            now_serving: AtomicU64::new(0),
            level,
            name,
            data: UnsafeCell::new(data),
        }
    }

    /// Acquires the lock in strict FIFO ticket order with local IRQs saved and disabled.
    pub fn lock(&self) -> TicketSpinLockGuard<'_, T> {
        let cpu_idx = irq_enter();
        push_lock_level(cpu_idx, self.level, true);
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed);
        let mut contended = false;
        while self.now_serving.load(Ordering::Acquire) != ticket {
            if !contended {
                contended = true;
                LOCK_CONTENTIONS.fetch_add(1, Ordering::Relaxed);
            }
            core::hint::spin_loop();
        }
        LOCK_ACQUISITIONS.fetch_add(1, Ordering::Relaxed);
        TicketSpinLockGuard {
            lock: self,
            cpu_idx,
            _not_send: PhantomData,
        }
    }

    /// Attempts to acquire the lock without spinning. Restores IRQs if already held.
    #[allow(dead_code)]
    pub fn try_lock(&self) -> Option<TicketSpinLockGuard<'_, T>> {
        let cpu_idx = irq_enter();
        let cur = self.now_serving.load(Ordering::Acquire);
        if self
            .next_ticket
            .compare_exchange(
                cur,
                cur.wrapping_add(1),
                Ordering::Acquire,
                Ordering::Relaxed,
            )
            .is_ok()
        {
            push_lock_level(cpu_idx, self.level, true);
            LOCK_ACQUISITIONS.fetch_add(1, Ordering::Relaxed);
            Some(TicketSpinLockGuard {
                lock: self,
                cpu_idx,
                _not_send: PhantomData,
            })
        } else {
            irq_exit(cpu_idx);
            None
        }
    }

    /// Returns `true` if a holder or waiter currently owns a ticket.
    #[allow(dead_code)]
    pub fn is_locked(&self) -> bool {
        self.next_ticket.load(Ordering::Acquire) != self.now_serving.load(Ordering::Acquire)
    }

    /// Returns the next ticket number to be issued.
    #[allow(dead_code)]
    pub fn next_ticket(&self) -> u64 {
        self.next_ticket.load(Ordering::Acquire)
    }

    /// Returns the currently served ticket number.
    #[allow(dead_code)]
    pub fn now_serving(&self) -> u64 {
        self.now_serving.load(Ordering::Acquire)
    }

    /// Returns the configured lock hierarchy level.
    #[allow(dead_code)]
    pub fn level(&self) -> u8 {
        self.level
    }

    /// Returns the diagnostic name of this lock.
    #[allow(dead_code)]
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Consumes the lock and returns the wrapped value.
    #[allow(dead_code)]
    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

/// RAII guard for [`TicketSpinLock`]; releases the next ticket and restores IRQ state on drop.
pub struct TicketSpinLockGuard<'a, T> {
    lock: &'a TicketSpinLock<T>,
    cpu_idx: usize,
    _not_send: PhantomData<*mut ()>,
}

impl<T> Deref for TicketSpinLockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for TicketSpinLockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for TicketSpinLockGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.now_serving.fetch_add(1, Ordering::Release);
        pop_lock_level(self.cpu_idx, self.lock.level);
        irq_exit(self.cpu_idx);
    }
}

/// Reader-writer spinlock supporting multiple concurrent readers and an exclusive IRQ-safe writer.
#[repr(C)]
pub struct RwSpinLock<T> {
    state: AtomicU64,
    level: u8,
    name: &'static str,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send + Sync> Sync for RwSpinLock<T> {}
unsafe impl<T: Send> Send for RwSpinLock<T> {}

impl<T> RwSpinLock<T> {
    /// Creates a new reader-writer spinlock with [`LOCK_LEVEL_DEFAULT`].
    #[allow(dead_code)]
    pub const fn new(data: T) -> Self {
        Self::with_level(data, LOCK_LEVEL_DEFAULT, "rw_lock")
    }

    /// Creates a new reader-writer spinlock at an explicit hierarchy `level` and diagnostic `name`.
    pub const fn with_level(data: T, level: u8, name: &'static str) -> Self {
        Self {
            state: AtomicU64::new(0),
            level,
            name,
            data: UnsafeCell::new(data),
        }
    }

    /// Acquires shared read access (multiple readers may hold concurrently; IRQ-safe).
    pub fn read(&self) -> RwSpinLockReadGuard<'_, T> {
        let cpu_idx = irq_enter();
        push_lock_level(cpu_idx, self.level, false);
        let mut contended = false;
        loop {
            let cur = self.state.load(Ordering::Relaxed);
            if (cur & WRITER_BIT) == 0 && cur < (WRITER_BIT - 1) {
                if self
                    .state
                    .compare_exchange_weak(cur, cur + 1, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    break;
                }
            } else {
                if !contended {
                    contended = true;
                    LOCK_CONTENTIONS.fetch_add(1, Ordering::Relaxed);
                }
                core::hint::spin_loop();
            }
        }
        RW_READS.fetch_add(1, Ordering::Relaxed);
        LOCK_ACQUISITIONS.fetch_add(1, Ordering::Relaxed);
        RwSpinLockReadGuard {
            lock: self,
            cpu_idx,
            _not_send: PhantomData,
        }
    }

    /// Attempts to acquire shared read access without spinning.
    #[allow(dead_code)]
    pub fn try_read(&self) -> Option<RwSpinLockReadGuard<'_, T>> {
        let cpu_idx = irq_enter();
        loop {
            let cur = self.state.load(Ordering::Relaxed);
            if (cur & WRITER_BIT) != 0 || cur >= (WRITER_BIT - 1) {
                irq_exit(cpu_idx);
                return None;
            }
            if self
                .state
                .compare_exchange_weak(cur, cur + 1, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                push_lock_level(cpu_idx, self.level, false);
                RW_READS.fetch_add(1, Ordering::Relaxed);
                LOCK_ACQUISITIONS.fetch_add(1, Ordering::Relaxed);
                return Some(RwSpinLockReadGuard {
                    lock: self,
                    cpu_idx,
                    _not_send: PhantomData,
                });
            }
        }
    }

    /// Acquires exclusive write access with local IRQs saved and disabled.
    pub fn write(&self) -> RwSpinLockWriteGuard<'_, T> {
        let cpu_idx = irq_enter();
        push_lock_level(cpu_idx, self.level, true);
        let mut contended = false;
        loop {
            if self
                .state
                .compare_exchange_weak(0, WRITER_BIT, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                break;
            }
            if !contended {
                contended = true;
                LOCK_CONTENTIONS.fetch_add(1, Ordering::Relaxed);
            }
            core::hint::spin_loop();
        }
        RW_WRITES.fetch_add(1, Ordering::Relaxed);
        LOCK_ACQUISITIONS.fetch_add(1, Ordering::Relaxed);
        RwSpinLockWriteGuard {
            lock: self,
            cpu_idx,
            _not_send: PhantomData,
        }
    }

    /// Attempts to acquire exclusive write access without spinning.
    #[allow(dead_code)]
    pub fn try_write(&self) -> Option<RwSpinLockWriteGuard<'_, T>> {
        let cpu_idx = irq_enter();
        if self
            .state
            .compare_exchange(0, WRITER_BIT, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            push_lock_level(cpu_idx, self.level, true);
            RW_WRITES.fetch_add(1, Ordering::Relaxed);
            LOCK_ACQUISITIONS.fetch_add(1, Ordering::Relaxed);
            Some(RwSpinLockWriteGuard {
                lock: self,
                cpu_idx,
                _not_send: PhantomData,
            })
        } else {
            irq_exit(cpu_idx);
            None
        }
    }

    /// Returns the number of currently active readers.
    #[allow(dead_code)]
    pub fn reader_count(&self) -> u64 {
        self.state.load(Ordering::Acquire) & !WRITER_BIT
    }

    /// Returns `true` if an exclusive writer holds the lock.
    #[allow(dead_code)]
    pub fn is_write_locked(&self) -> bool {
        (self.state.load(Ordering::Acquire) & WRITER_BIT) != 0
    }

    /// Returns the configured lock hierarchy level.
    #[allow(dead_code)]
    pub fn level(&self) -> u8 {
        self.level
    }

    /// Returns the diagnostic name of this lock.
    #[allow(dead_code)]
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Consumes the lock and returns the wrapped value.
    #[allow(dead_code)]
    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }
}

/// Shared read guard for [`RwSpinLock`].
pub struct RwSpinLockReadGuard<'a, T> {
    lock: &'a RwSpinLock<T>,
    cpu_idx: usize,
    _not_send: PhantomData<*mut ()>,
}

impl<T> Deref for RwSpinLockReadGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> Drop for RwSpinLockReadGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.state.fetch_sub(1, Ordering::Release);
        pop_lock_level(self.cpu_idx, self.lock.level);
        irq_exit(self.cpu_idx);
    }
}

/// Exclusive write guard for [`RwSpinLock`].
pub struct RwSpinLockWriteGuard<'a, T> {
    lock: &'a RwSpinLock<T>,
    cpu_idx: usize,
    _not_send: PhantomData<*mut ()>,
}

impl<T> Deref for RwSpinLockWriteGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for RwSpinLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for RwSpinLockWriteGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.state.fetch_and(!WRITER_BIT, Ordering::Release);
        pop_lock_level(self.cpu_idx, self.lock.level);
        irq_exit(self.cpu_idx);
    }
}

/// Self-test verifying FIFO `TicketSpinLock` fairness, `RwSpinLock` multi-reader + exclusive writer
/// semantics, out-of-order guard release safety, and lock-ordering hierarchy without violations.
#[allow(dead_code)]
pub fn self_test() -> bool {
    let before = stats();

    // 1. TicketSpinLock FIFO ticket progression, mutual exclusion, and try_lock behavior.
    let ticket_lock = TicketSpinLock::with_level(0u64, LOCK_LEVEL_SUBSYSTEM, "selftest_ticket");
    if ticket_lock.is_locked() || ticket_lock.next_ticket() != 0 || ticket_lock.now_serving() != 0 {
        return false;
    }
    for step in 0..8u64 {
        let mut g = ticket_lock.lock();
        if !ticket_lock.is_locked()
            || ticket_lock.now_serving() != step
            || ticket_lock.next_ticket() != step + 1
            || ticket_lock.try_lock().is_some()
        {
            return false;
        }
        *g = g.wrapping_add(step + 1);
    }
    if ticket_lock.is_locked() || ticket_lock.now_serving() != 8 || ticket_lock.next_ticket() != 8 {
        return false;
    }
    if let Some(mut g) = ticket_lock.try_lock() {
        *g = g.wrapping_add(100);
    } else {
        return false;
    }
    if ticket_lock.into_inner() != 136 {
        return false;
    }

    // 2. RwSpinLock multi-reader concurrency + exclusive writer exclusion.
    let rw = RwSpinLock::with_level(0x574D_4F53u64, LOCK_LEVEL_SCHED, "selftest_rw");
    {
        let r1 = rw.read();
        let r2 = rw.read();
        let r3 = match rw.try_read() {
            Some(guard) => guard,
            None => return false,
        };
        if rw.reader_count() != 3 || rw.is_write_locked() || rw.try_write().is_some() {
            return false;
        }
        if *r1 != 0x574D_4F53 || *r2 != 0x574D_4F53 || *r3 != 0x574D_4F53 {
            return false;
        }
        drop(r2);
        if rw.reader_count() != 2 || rw.try_write().is_some() {
            return false;
        }
    }
    if rw.reader_count() != 0 {
        return false;
    }
    {
        let mut w = rw.write();
        if !rw.is_write_locked() || rw.try_read().is_some() || rw.try_write().is_some() {
            return false;
        }
        *w = 0xA5A5_5A5A_0041_0000;
    }
    if rw.is_write_locked() {
        return false;
    }
    {
        let r = match rw.try_read() {
            Some(guard) => guard,
            None => return false,
        };
        if *r != 0xA5A5_5A5A_0041_0000 {
            return false;
        }
    }
    if rw.into_inner() != 0xA5A5_5A5A_0041_0000 {
        return false;
    }

    // 3. Lock-ordering hierarchy checks (both predicate validation and nested acquisition/drop).
    if !check_hierarchy_order(None, LOCK_LEVEL_SUBSYSTEM, true)
        || !check_hierarchy_order(Some(LOCK_LEVEL_SUBSYSTEM), LOCK_LEVEL_SCHED, true)
        || check_hierarchy_order(Some(LOCK_LEVEL_SCHED), LOCK_LEVEL_SUBSYSTEM, true)
        || check_hierarchy_order(Some(LOCK_LEVEL_SCHED), LOCK_LEVEL_SCHED, true)
        || !check_hierarchy_order(Some(LOCK_LEVEL_SCHED), LOCK_LEVEL_SCHED, false)
        || check_hierarchy_order(Some(LOCK_LEVEL_SCHED), LOCK_LEVEL_SUBSYSTEM, false)
    {
        return false;
    }

    let l_sub = TicketSpinLock::with_level(1u32, LOCK_LEVEL_SUBSYSTEM, "selftest_l1");
    let l_vmm = TicketSpinLock::with_level(2u32, LOCK_LEVEL_VMM, "selftest_l2");
    let l_leaf = TicketSpinLock::with_level(3u32, LOCK_LEVEL_LEAF, "selftest_l3");

    let base_depth = current_lock_depth();
    {
        let g1 = l_sub.lock();
        let g2 = l_vmm.lock();
        let g3 = l_leaf.lock();
        if current_lock_depth() != base_depth + 3 || *g1 + *g2 + *g3 != 6 {
            return false;
        }
        // Release middle guard out-of-order to verify per-CPU lock stack & IRQ depth integrity.
        drop(g2);
        if current_lock_depth() != base_depth + 2 {
            return false;
        }
        drop(g3);
        if current_lock_depth() != base_depth + 1 {
            return false;
        }
        drop(g1);
    }
    if current_lock_depth() != base_depth {
        return false;
    }

    let after = stats();
    after.hierarchy_violations == before.hierarchy_violations
        && after.acquisitions >= before.acquisitions + 17
        && after.rw_reads >= before.rw_reads + 4
        && after.rw_writes >= before.rw_writes + 1
}
