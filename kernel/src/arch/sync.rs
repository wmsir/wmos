//! Fine-grained SMP synchronization primitives (`TicketSpinLock`, `RwSpinLock`),
//! lockless Epoch-RCU (`RcuDomain`, `RcuReadGuard`, `RcuSnapshotCell`), `SeqLock`,
//! per-CPU object magazines (`PerCpuMagazine`), MSI-X `IrqWaitQueue`,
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

/// Alias for [`stats`] returning global lock acquisition, contention, and hierarchy counters.
#[allow(dead_code)]
#[inline]
pub fn lock_stats() -> LockStats {
    stats()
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

const RCU_RECLAIM_CAP: usize = 64;
const RCU_SNAPSHOT_SLOTS: usize = 3;

/// Telemetry snapshot for an [`RcuDomain`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RcuStats {
    pub current_epoch: u64,
    pub completed_grace_epoch: u64,
    pub rcu_reads: u64,
    pub rcu_grace_periods: u64,
    pub rcu_reclaimed: u64,
    pub pending_reclaims: usize,
}

/// Cache-line-aligned per-CPU RCU reader nesting and epoch slot.
#[repr(C, align(64))]
struct PerCpuRcuState {
    nesting: AtomicU32,
    observed_epoch: AtomicU64,
    quiescent_passes: AtomicU64,
}

impl PerCpuRcuState {
    const fn new() -> Self {
        Self {
            nesting: AtomicU32::new(0),
            observed_epoch: AtomicU64::new(0),
            quiescent_passes: AtomicU64::new(0),
        }
    }
}

#[derive(Clone, Copy)]
struct RetiredTagEntry {
    active: bool,
    retire_epoch: u64,
    tag: u64,
}

impl RetiredTagEntry {
    const fn empty() -> Self {
        Self {
            active: false,
            retire_epoch: 0,
            tag: 0,
        }
    }
}

struct RcuReclaimQueue {
    entries: [RetiredTagEntry; RCU_RECLAIM_CAP],
    count: usize,
}

impl RcuReclaimQueue {
    const fn new() -> Self {
        Self {
            entries: [RetiredTagEntry::empty(); RCU_RECLAIM_CAP],
            count: 0,
        }
    }
}

/// Epoch-based Read-Copy-Update synchronization domain with zero-spinlock read critical sections.
pub struct RcuDomain {
    global_epoch: AtomicU64,
    completed_grace_epoch: AtomicU64,
    rcu_reads: AtomicU64,
    rcu_grace_periods: AtomicU64,
    rcu_reclaimed: AtomicU64,
    readers: [PerCpuRcuState; MAX_CPUS],
    reclaim_queue: TicketSpinLock<RcuReclaimQueue>,
}

impl Default for RcuDomain {
    fn default() -> Self {
        Self::new()
    }
}

impl RcuDomain {
    /// Creates an epoch-based RCU domain starting at epoch `1`.
    pub const fn new() -> Self {
        Self {
            global_epoch: AtomicU64::new(1),
            completed_grace_epoch: AtomicU64::new(0),
            rcu_reads: AtomicU64::new(0),
            rcu_grace_periods: AtomicU64::new(0),
            rcu_reclaimed: AtomicU64::new(0),
            readers: [const { PerCpuRcuState::new() }; MAX_CPUS],
            reclaim_queue: TicketSpinLock::with_level(
                RcuReclaimQueue::new(),
                LOCK_LEVEL_UNORDERED,
                "rcu_reclaim_q",
            ),
        }
    }

    /// Enters a lockless RCU read-side critical section on the current CPU (supports nesting).
    #[allow(dead_code)]
    #[inline]
    pub fn read_lock(&self) -> RcuReadGuard<'_> {
        let cpu_idx = current_cpu_index();
        let reader = &self.readers[cpu_idx];
        let prev = reader.nesting.fetch_add(1, Ordering::Acquire);
        core::sync::atomic::fence(Ordering::SeqCst);
        if prev == 0 {
            let epoch = self.global_epoch.load(Ordering::Acquire);
            reader.observed_epoch.store(epoch, Ordering::Release);
            core::sync::atomic::fence(Ordering::SeqCst);
        }
        self.rcu_reads.fetch_add(1, Ordering::Relaxed);
        RcuReadGuard {
            domain: self,
            cpu_idx,
            _not_send: PhantomData,
        }
    }

    /// Explicitly drops an [`RcuReadGuard`] to exit one RCU read-side nesting level.
    #[allow(dead_code)]
    #[inline]
    pub fn read_unlock(&self, guard: RcuReadGuard<'_>) {
        drop(guard);
    }

    /// Returns the calling CPU's current RCU read-side nesting depth.
    #[allow(dead_code)]
    #[inline]
    pub fn reader_nesting(&self) -> u32 {
        self.readers[current_cpu_index()]
            .nesting
            .load(Ordering::Acquire)
    }

    /// Returns the active 64-bit RCU epoch.
    #[allow(dead_code)]
    #[inline]
    pub fn current_epoch(&self) -> u64 {
        self.global_epoch.load(Ordering::Acquire)
    }

    /// Advances the global epoch and waits for all online CPUs to pass a quiescent state.
    #[allow(dead_code)]
    pub fn synchronize(&self) -> u64 {
        let caller_cpu = current_cpu_index();
        let old_epoch = self.global_epoch.fetch_add(1, Ordering::AcqRel);
        let new_epoch = old_epoch.wrapping_add(1);
        core::sync::atomic::fence(Ordering::SeqCst);

        for cpu in 0..MAX_CPUS {
            let reader = &self.readers[cpu];
            if cpu == caller_cpu && reader.nesting.load(Ordering::Acquire) > 0 {
                continue;
            }
            let mut spins = 0u32;
            loop {
                if reader.nesting.load(Ordering::Acquire) == 0 {
                    break;
                }
                if reader.observed_epoch.load(Ordering::Acquire) >= new_epoch {
                    break;
                }
                spins = spins.saturating_add(1);
                if spins >= 10_000_000 {
                    break;
                }
                core::hint::spin_loop();
            }
        }

        core::sync::atomic::fence(Ordering::SeqCst);
        let mut done = self.completed_grace_epoch.load(Ordering::Acquire);
        while done < old_epoch {
            match self.completed_grace_epoch.compare_exchange_weak(
                done,
                old_epoch,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => done = actual,
            }
        }
        self.rcu_grace_periods.fetch_add(1, Ordering::Relaxed);
        new_epoch
    }

    /// Queues a retired object/generation `tag` for reclamation once the current epoch expires.
    #[allow(dead_code)]
    pub fn defer_reclaim_tag(&self, tag: u64) -> Option<u64> {
        let retire_epoch = self.global_epoch.load(Ordering::Acquire);
        let mut q = self.reclaim_queue.lock();
        if q.count >= RCU_RECLAIM_CAP {
            let completed = self.completed_grace_epoch.load(Ordering::Acquire);
            let mut freed = 0usize;
            for slot in &mut q.entries {
                if slot.active && slot.retire_epoch <= completed {
                    *slot = RetiredTagEntry::empty();
                    freed += 1;
                }
            }
            if freed > 0 {
                q.count = q.count.saturating_sub(freed);
                self.rcu_reclaimed
                    .fetch_add(freed as u64, Ordering::Relaxed);
            }
        }
        if q.count >= RCU_RECLAIM_CAP {
            return None;
        }
        for slot in &mut q.entries {
            if !slot.active {
                *slot = RetiredTagEntry {
                    active: true,
                    retire_epoch,
                    tag,
                };
                q.count += 1;
                return Some(retire_epoch);
            }
        }
        None
    }

    /// Reclaims all deferred tags whose retirement epoch has completed a full RCU grace period.
    #[allow(dead_code)]
    pub fn reclaim_completed(&self) -> usize {
        let completed = self.completed_grace_epoch.load(Ordering::Acquire);
        let mut q = self.reclaim_queue.lock();
        if q.count == 0 {
            return 0;
        }
        let mut reclaimed = 0usize;
        for slot in &mut q.entries {
            if slot.active && slot.retire_epoch <= completed {
                let _retired_tag = slot.tag;
                *slot = RetiredTagEntry::empty();
                reclaimed += 1;
            }
        }
        if reclaimed > 0 {
            q.count = q.count.saturating_sub(reclaimed);
            self.rcu_reclaimed
                .fetch_add(reclaimed as u64, Ordering::Relaxed);
        }
        reclaimed
    }

    /// Captures live RCU epoch, reader, grace-period, and reclamation counters.
    #[allow(dead_code)]
    pub fn stats(&self) -> RcuStats {
        let pending = self.reclaim_queue.lock().count;
        RcuStats {
            current_epoch: self.global_epoch.load(Ordering::Acquire),
            completed_grace_epoch: self.completed_grace_epoch.load(Ordering::Acquire),
            rcu_reads: self.rcu_reads.load(Ordering::Relaxed),
            rcu_grace_periods: self.rcu_grace_periods.load(Ordering::Relaxed),
            rcu_reclaimed: self.rcu_reclaimed.load(Ordering::Relaxed),
            pending_reclaims: pending,
        }
    }
}

/// RAII guard for a lockless RCU read-side critical section.
pub struct RcuReadGuard<'a> {
    domain: &'a RcuDomain,
    cpu_idx: usize,
    _not_send: PhantomData<*mut ()>,
}

impl Drop for RcuReadGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        core::sync::atomic::fence(Ordering::Release);
        let reader = &self.domain.readers[self.cpu_idx];
        let prev = reader.nesting.fetch_sub(1, Ordering::Release);
        if prev == 1 {
            reader.quiescent_passes.fetch_add(1, Ordering::Relaxed);
        }
    }
}

static GLOBAL_RCU: RcuDomain = RcuDomain::new();

/// Returns a reference to the kernel-wide default [`RcuDomain`].
#[allow(dead_code)]
#[inline]
pub fn global_rcu() -> &'static RcuDomain {
    &GLOBAL_RCU
}

/// Enters a lockless RCU read-side critical section on the kernel-wide [`RcuDomain`].
#[allow(dead_code)]
#[inline]
pub fn rcu_read_lock() -> RcuReadGuard<'static> {
    GLOBAL_RCU.read_lock()
}

/// Explicitly exits an RCU read-side critical section by consuming its [`RcuReadGuard`].
#[allow(dead_code)]
#[inline]
pub fn rcu_read_unlock(guard: RcuReadGuard<'_>) {
    drop(guard);
}

/// Returns the calling CPU's current RCU read-side nesting depth on [`GLOBAL_RCU`].
#[allow(dead_code)]
#[inline]
pub fn rcu_reader_nesting() -> u32 {
    GLOBAL_RCU.reader_nesting()
}

/// Advances [`GLOBAL_RCU`] by one grace period and verifies quiescent state across all CPUs.
#[allow(dead_code)]
#[inline]
pub fn synchronize_rcu() -> u64 {
    GLOBAL_RCU.synchronize()
}

/// Enqueues a retired `tag` on [`GLOBAL_RCU`] for post-grace-period reclamation.
#[allow(dead_code)]
#[inline]
pub fn defer_reclaim_tag(tag: u64) -> Option<u64> {
    GLOBAL_RCU.defer_reclaim_tag(tag)
}

/// Reclaims all retired tags on [`GLOBAL_RCU`] whose grace period has completed.
#[allow(dead_code)]
#[inline]
pub fn reclaim_completed() -> usize {
    GLOBAL_RCU.reclaim_completed()
}

/// Returns a telemetry snapshot for [`GLOBAL_RCU`].
#[allow(dead_code)]
#[inline]
pub fn rcu_stats() -> RcuStats {
    GLOBAL_RCU.stats()
}

/// Triple-buffered wait-free RCU snapshot cell: readers read the active immutable slot with
/// zero locks and zero retries while writers publish into an inactive slot under RCU epoch safety.
#[repr(C, align(64))]
pub struct RcuSnapshotCell<T: Copy> {
    active_idx: AtomicUsize,
    publish_seq: AtomicU64,
    writer_lock: TicketSpinLock<()>,
    slots: [UnsafeCell<T>; RCU_SNAPSHOT_SLOTS],
}

unsafe impl<T: Copy + Send + Sync> Sync for RcuSnapshotCell<T> {}
unsafe impl<T: Copy + Send> Send for RcuSnapshotCell<T> {}

/// Type alias exposing [`RcuSnapshotCell`] as `RcuAtomicSnapshot`.
#[allow(dead_code)]
pub type RcuAtomicSnapshot<T> = RcuSnapshotCell<T>;

impl<T: Copy> RcuSnapshotCell<T> {
    /// Creates a triple-buffered RCU snapshot cell initialized with `initial`.
    #[allow(dead_code)]
    pub const fn new(initial: T) -> Self {
        Self {
            active_idx: AtomicUsize::new(0),
            publish_seq: AtomicU64::new(0),
            writer_lock: TicketSpinLock::with_level(
                (),
                LOCK_LEVEL_UNORDERED,
                "rcu_snapshot_writer",
            ),
            slots: [
                UnsafeCell::new(initial),
                UnsafeCell::new(initial),
                UnsafeCell::new(initial),
            ],
        }
    }

    /// Wait-free snapshot read under an existing [`RcuReadGuard`] (zero locks, zero retries).
    #[allow(dead_code)]
    #[inline]
    pub fn read_in(&self, _guard: &RcuReadGuard<'_>) -> T {
        let idx = self.active_idx.load(Ordering::Acquire) % RCU_SNAPSHOT_SLOTS;
        unsafe { core::ptr::read_volatile(self.slots[idx].get()) }
    }

    /// Wait-free snapshot read entering and exiting [`GLOBAL_RCU`] automatically.
    #[allow(dead_code)]
    #[inline]
    pub fn read(&self) -> T {
        let guard = GLOBAL_RCU.read_lock();
        self.read_in(&guard)
    }

    /// Publishes `next` into a fresh immutable slot and synchronizes `domain` before retiring the prior slot.
    #[allow(dead_code)]
    pub fn publish_in(&self, domain: &RcuDomain, next: T) -> u64 {
        let _wg = self.writer_lock.lock();
        let cur = self.active_idx.load(Ordering::Relaxed) % RCU_SNAPSHOT_SLOTS;
        let next_idx = (cur + 1) % RCU_SNAPSHOT_SLOTS;
        unsafe {
            core::ptr::write_volatile(self.slots[next_idx].get(), next);
        }
        core::sync::atomic::fence(Ordering::Release);
        self.active_idx.store(next_idx, Ordering::Release);
        let seq = self.publish_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = domain.synchronize();
        seq
    }

    /// Publishes `next` under [`GLOBAL_RCU`] epoch protection and returns the publication sequence.
    #[allow(dead_code)]
    pub fn publish(&self, next: T) -> u64 {
        self.publish_in(&GLOBAL_RCU, next)
    }

    /// Returns the total number of snapshots published so far.
    #[allow(dead_code)]
    #[inline]
    pub fn publish_count(&self) -> u64 {
        self.publish_seq.load(Ordering::Acquire)
    }
}

/// Lockless reader sequence lock (`SeqLock`): readers perform zero locks and zero cache-line writes.
#[repr(C, align(64))]
pub struct SeqLock<T: Copy> {
    seq: AtomicU64,
    writer_lock: TicketSpinLock<()>,
    data: UnsafeCell<T>,
}

unsafe impl<T: Copy + Send> Sync for SeqLock<T> {}
unsafe impl<T: Copy + Send> Send for SeqLock<T> {}

impl<T: Copy> SeqLock<T> {
    /// Creates a new [`SeqLock`] initialized with `initial` at even sequence `0`.
    #[allow(dead_code)]
    pub const fn new(initial: T) -> Self {
        Self {
            seq: AtomicU64::new(0),
            writer_lock: TicketSpinLock::with_level((), LOCK_LEVEL_UNORDERED, "seqlock_writer"),
            data: UnsafeCell::new(initial),
        }
    }

    /// Reads a consistent tear-free copy of `T` without acquiring any lock or dirtying cache lines.
    #[allow(dead_code)]
    #[inline]
    pub fn read(&self) -> T {
        self.read_with_seq().0
    }

    /// Reads a tear-free copy of `T` together with the observed even sequence number.
    #[allow(dead_code)]
    #[inline]
    pub fn read_with_seq(&self) -> (T, u64) {
        loop {
            let s1 = self.seq.load(Ordering::Acquire);
            if (s1 & 1) != 0 {
                core::hint::spin_loop();
                continue;
            }
            let val = unsafe { core::ptr::read_volatile(self.data.get()) };
            core::sync::atomic::fence(Ordering::Acquire);
            let s2 = self.seq.load(Ordering::Relaxed);
            if s1 == s2 {
                return (val, s1);
            }
            core::hint::spin_loop();
        }
    }

    /// Publishes `val` by stepping sequence `even -> odd -> even` with release fences.
    #[allow(dead_code)]
    pub fn write(&self, val: T) -> u64 {
        let _wg = self.writer_lock.lock();
        let s0 = self.seq.load(Ordering::Relaxed);
        let odd = s0.wrapping_add(1);
        self.seq.store(odd, Ordering::Release);
        core::sync::atomic::fence(Ordering::AcqRel);
        unsafe {
            core::ptr::write_volatile(self.data.get(), val);
        }
        core::sync::atomic::fence(Ordering::Release);
        let even = odd.wrapping_add(1);
        self.seq.store(even, Ordering::Release);
        even
    }

    /// Mutates a copy of `T` in place under writer serialization and publishes atomically.
    #[allow(dead_code)]
    pub fn update<F: FnOnce(&mut T)>(&self, f: F) -> u64 {
        let _wg = self.writer_lock.lock();
        let mut cur = unsafe { core::ptr::read_volatile(self.data.get()) };
        f(&mut cur);
        let s0 = self.seq.load(Ordering::Relaxed);
        let odd = s0.wrapping_add(1);
        self.seq.store(odd, Ordering::Release);
        core::sync::atomic::fence(Ordering::AcqRel);
        unsafe {
            core::ptr::write_volatile(self.data.get(), cur);
        }
        core::sync::atomic::fence(Ordering::Release);
        let even = odd.wrapping_add(1);
        self.seq.store(even, Ordering::Release);
        even
    }

    /// Returns the current sequence counter value (even when quiescent, odd during active write).
    #[allow(dead_code)]
    #[inline]
    pub fn sequence(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }
}

#[repr(C, align(64))]
struct MagazineCpuSlot<T: Copy, const CAP: usize> {
    busy: AtomicBool,
    len: AtomicUsize,
    gets: AtomicU64,
    puts: AtomicU64,
    items: UnsafeCell<[T; CAP]>,
}

impl<T: Copy, const CAP: usize> MagazineCpuSlot<T, CAP> {
    const fn new(fill: T) -> Self {
        Self {
            busy: AtomicBool::new(false),
            len: AtomicUsize::new(0),
            gets: AtomicU64::new(0),
            puts: AtomicU64::new(0),
            items: UnsafeCell::new([fill; CAP]),
        }
    }
}

/// 64-byte cache-line-aligned per-CPU lockless object magazine for recycling hot descriptors
/// with local IRQs briefly masked and zero cross-core atomic cache-line contention.
pub struct PerCpuMagazine<T: Copy, const CAP: usize> {
    per_cpu: [MagazineCpuSlot<T, CAP>; MAX_CPUS],
}

unsafe impl<T: Copy + Send, const CAP: usize> Sync for PerCpuMagazine<T, CAP> {}
unsafe impl<T: Copy + Send, const CAP: usize> Send for PerCpuMagazine<T, CAP> {}

impl<T: Copy, const CAP: usize> PerCpuMagazine<T, CAP> {
    /// Creates an empty per-CPU magazine across all `MAX_CPUS` slots using `empty_slot` storage filler.
    #[allow(dead_code)]
    pub const fn new(empty_slot: T) -> Self {
        Self {
            per_cpu: [
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
                MagazineCpuSlot::new(empty_slot),
            ],
        }
    }

    /// Pops one hot object from the executing CPU's local magazine with IRQs briefly disabled.
    #[allow(dead_code)]
    #[inline]
    pub fn try_get_local(&self) -> Option<T> {
        if CAP == 0 {
            return None;
        }
        let was_enabled = save_and_disable_irq();
        let slot = &self.per_cpu[current_cpu_index()];
        if slot
            .busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            restore_irq(was_enabled);
            return None;
        }
        let cur_len = slot.len.load(Ordering::Relaxed);
        let out = if cur_len > 0 {
            let idx = cur_len - 1;
            let val = unsafe { (*slot.items.get())[idx] };
            slot.len.store(idx, Ordering::Release);
            slot.gets.fetch_add(1, Ordering::Relaxed);
            Some(val)
        } else {
            None
        };
        slot.busy.store(false, Ordering::Release);
        restore_irq(was_enabled);
        out
    }

    /// Pushes one recycled object into the executing CPU's local magazine if below `CAP`.
    #[allow(dead_code)]
    #[inline]
    pub fn try_put_local(&self, item: T) -> bool {
        if CAP == 0 {
            return false;
        }
        let was_enabled = save_and_disable_irq();
        let slot = &self.per_cpu[current_cpu_index()];
        if slot
            .busy
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            restore_irq(was_enabled);
            return false;
        }
        let cur_len = slot.len.load(Ordering::Relaxed);
        let ok = if cur_len < CAP {
            unsafe {
                (*slot.items.get())[cur_len] = item;
            }
            slot.len.store(cur_len + 1, Ordering::Release);
            slot.puts.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            false
        };
        slot.busy.store(false, Ordering::Release);
        restore_irq(was_enabled);
        ok
    }

    /// Returns the number of cached objects currently resident in the calling CPU's local magazine.
    #[allow(dead_code)]
    #[inline]
    pub fn local_len(&self) -> usize {
        self.per_cpu[current_cpu_index()].len.load(Ordering::Acquire)
    }

    /// Returns the per-CPU magazine slot capacity `CAP`.
    #[allow(dead_code)]
    #[inline]
    pub const fn capacity(&self) -> usize {
        CAP
    }

    /// Returns `(gets, puts)` counters for the calling CPU's local magazine.
    #[allow(dead_code)]
    #[inline]
    pub fn local_stats(&self) -> (u64, u64) {
        let slot = &self.per_cpu[current_cpu_index()];
        (
            slot.gets.load(Ordering::Relaxed),
            slot.puts.load(Ordering::Relaxed),
        )
    }
}

/// Completion outcome returned by [`IrqWaitQueue::wait_for_seq`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IrqWaitOutcome {
    AlreadyComplete,
    WokenByIrq { observed_seq: u64 },
    BudgetExpired { observed_seq: u64 },
}

impl IrqWaitOutcome {
    /// Returns `true` if the target sequence was satisfied immediately or via IRQ wakeup.
    #[allow(dead_code)]
    #[inline]
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::AlreadyComplete | Self::WokenByIrq { .. })
    }
}

/// Lockless MSI-X / APIC interrupt-driven completion waitqueue.
#[repr(C, align(64))]
pub struct IrqWaitQueue {
    completed_seq: AtomicU64,
    irq_wakeups: AtomicU64,
    waiters: AtomicU32,
    irq_vector: AtomicU8,
}

impl Default for IrqWaitQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl IrqWaitQueue {
    /// Creates an unarmed [`IrqWaitQueue`] starting at sequence `0`.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self::with_vector(0)
    }

    /// Creates an [`IrqWaitQueue`] pre-armed with `vector`.
    #[allow(dead_code)]
    pub const fn with_vector(vector: u8) -> Self {
        Self {
            completed_seq: AtomicU64::new(0),
            irq_wakeups: AtomicU64::new(0),
            waiters: AtomicU32::new(0),
            irq_vector: AtomicU8::new(vector),
        }
    }

    /// Arms or updates the MSI-X / IDT vector routed to this waitqueue.
    #[allow(dead_code)]
    #[inline]
    pub fn arm_vector(&self, vector: u8) {
        self.irq_vector.store(vector, Ordering::Release);
    }

    /// Returns the currently armed interrupt vector (`0` if wildcard/unarmed).
    #[allow(dead_code)]
    #[inline]
    pub fn armed_vector(&self) -> u8 {
        self.irq_vector.load(Ordering::Acquire)
    }

    /// Returns the latest completed sequence number.
    #[allow(dead_code)]
    #[inline]
    pub fn current_seq(&self) -> u64 {
        self.completed_seq.load(Ordering::Acquire)
    }

    /// Returns the total number of IRQ wakeup notifications delivered.
    #[allow(dead_code)]
    #[inline]
    pub fn irq_wakeups(&self) -> u64 {
        self.irq_wakeups.load(Ordering::Relaxed)
    }

    /// Returns the current active waiter count.
    #[allow(dead_code)]
    #[inline]
    pub fn active_waiters(&self) -> u32 {
        self.waiters.load(Ordering::Acquire)
    }

    /// Lockless ISR completion producer callable directly from MSI-X/APIC interrupt handlers.
    #[allow(dead_code)]
    #[inline]
    pub fn notify_from_irq(&self, vector: u8, completions: u64) -> u64 {
        let armed = self.irq_vector.load(Ordering::Acquire);
        if armed != 0 && vector != 0 && vector != armed {
            return self.completed_seq.load(Ordering::Acquire);
        }
        if completions == 0 {
            return self.completed_seq.load(Ordering::Acquire);
        }
        let prev = self.completed_seq.fetch_add(completions, Ordering::Release);
        self.irq_wakeups.fetch_add(1, Ordering::Relaxed);
        prev.wrapping_add(completions)
    }

    /// Waits up to `spin_budget` `PAUSE` iterations for `completed_seq >= target_seq` with zero locks.
    #[allow(dead_code)]
    pub fn wait_for_seq(&self, target_seq: u64, spin_budget: u32) -> IrqWaitOutcome {
        let initial = self.completed_seq.load(Ordering::Acquire);
        if initial >= target_seq {
            return IrqWaitOutcome::AlreadyComplete;
        }
        if spin_budget == 0 {
            return IrqWaitOutcome::BudgetExpired {
                observed_seq: initial,
            };
        }

        self.waiters.fetch_add(1, Ordering::AcqRel);
        let mut observed = self.completed_seq.load(Ordering::Acquire);
        if observed >= target_seq {
            self.waiters.fetch_sub(1, Ordering::Release);
            return IrqWaitOutcome::WokenByIrq {
                observed_seq: observed,
            };
        }

        for _ in 0..spin_budget {
            core::hint::spin_loop();
            observed = self.completed_seq.load(Ordering::Acquire);
            if observed >= target_seq {
                self.waiters.fetch_sub(1, Ordering::Release);
                return IrqWaitOutcome::WokenByIrq {
                    observed_seq: observed,
                };
            }
        }

        self.waiters.fetch_sub(1, Ordering::Release);
        IrqWaitOutcome::BudgetExpired {
            observed_seq: observed,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SeqLockProbeRecord {
    tx_bytes: u64,
    rx_bytes: u64,
    packets: u64,
    digest: u64,
}

impl SeqLockProbeRecord {
    const fn new(tx_bytes: u64, rx_bytes: u64, packets: u64) -> Self {
        Self {
            tx_bytes,
            rx_bytes,
            packets,
            digest: tx_bytes ^ rx_bytes.rotate_left(13) ^ packets.rotate_left(29),
        }
    }

    const fn is_consistent(self) -> bool {
        self.digest == (self.tx_bytes ^ self.rx_bytes.rotate_left(13) ^ self.packets.rotate_left(29))
    }
}

static SELFTEST_MAGAZINE: PerCpuMagazine<u64, 8> = PerCpuMagazine::new(0);

/// Boot self-test for `v86.0.0` Pillar 6A: Epoch-RCU, `RcuSnapshotCell`, `SeqLock`,
/// `PerCpuMagazine`, Lock-Free RCU VFS Dentry Cache, and MSI-X `IrqWaitQueue`.
#[allow(dead_code)]
pub fn smp_rcu_async_io_v83_selftest() -> bool {
    let rcu_before = rcu_stats();
    let snap = RcuSnapshotCell::new((10u64, 20u64, 30u64));

    let nesting_idle = rcu_reader_nesting() == 0;
    let g1 = rcu_read_lock();
    let n1 = rcu_reader_nesting();
    let g2 = rcu_read_lock();
    let n2 = rcu_reader_nesting();
    let initial_view = snap.read_in(&g2);
    rcu_read_unlock(g2);
    let n_after_inner = rcu_reader_nesting();
    rcu_read_unlock(g1);
    let n_after_outer = rcu_reader_nesting();

    let pub1 = snap.publish((101, 202, 303));
    let view1 = snap.read();
    let pub2 = snap.publish((777, 888, 999));
    let view2 = snap.read();

    let tag1 = defer_reclaim_tag(0x8300_0001);
    let tag2 = defer_reclaim_tag(0x8300_0002);
    let premature_reclaim = reclaim_completed();
    let gp_epoch = synchronize_rcu();
    let reclaimed_now = reclaim_completed();
    let rcu_after = rcu_stats();

    let rcu_epoch_ok = nesting_idle
        && n1 == 1
        && n2 == 2
        && initial_view == (10, 20, 30)
        && n_after_inner == 1
        && n_after_outer == 0
        && pub1 == 1
        && view1 == (101, 202, 303)
        && pub2 == 2
        && view2 == (777, 888, 999)
        && tag1.is_some()
        && tag2.is_some()
        && premature_reclaim == 0
        && gp_epoch > rcu_before.current_epoch
        && reclaimed_now >= 2
        && rcu_after.rcu_reads >= rcu_before.rcu_reads + 4
        && rcu_after.rcu_grace_periods >= rcu_before.rcu_grace_periods + 3
        && rcu_after.rcu_reclaimed >= rcu_before.rcu_reclaimed + 2
        && rcu_after.pending_reclaims == 0;

    let seqlock = SeqLock::new(SeqLockProbeRecord::new(64, 128, 1));
    let s_init = seqlock.read();
    let seq_a = seqlock.write(SeqLockProbeRecord::new(4096, 8192, 32));
    let (s_a, obs_a) = seqlock.read_with_seq();
    let seq_b = seqlock.update(|rec| {
        *rec = SeqLockProbeRecord::new(rec.tx_bytes + 1024, rec.rx_bytes + 2048, rec.packets + 8);
    });
    let (s_b, obs_b) = seqlock.read_with_seq();
    let seqlock_ok = s_init.is_consistent()
        && seq_a == 2
        && obs_a == 2
        && s_a == SeqLockProbeRecord::new(4096, 8192, 32)
        && s_a.is_consistent()
        && seq_b == 4
        && obs_b == 4
        && s_b == SeqLockProbeRecord::new(5120, 10240, 40)
        && s_b.is_consistent();

    while SELFTEST_MAGAZINE.try_get_local().is_some() {}
    let mut push_all_ok = SELFTEST_MAGAZINE.local_len() == 0
        && SELFTEST_MAGAZINE.capacity() == 8
        && SELFTEST_MAGAZINE.try_get_local().is_none();
    for idx in 0..8u64 {
        if !SELFTEST_MAGAZINE.try_put_local(0x5000 + idx) {
            push_all_ok = false;
        }
    }
    let cap_reject_ok =
        SELFTEST_MAGAZINE.local_len() == 8 && !SELFTEST_MAGAZINE.try_put_local(0x9999);
    let mut lifo_ok = true;
    for idx in (0..8u64).rev() {
        if SELFTEST_MAGAZINE.try_get_local() != Some(0x5000 + idx) {
            lifo_ok = false;
        }
    }
    let empty_end_ok =
        SELFTEST_MAGAZINE.local_len() == 0 && SELFTEST_MAGAZINE.try_get_local().is_none();
    let seqlock_percpu_ok = seqlock_ok && push_all_ok && cap_reject_ok && lifo_ok && empty_end_ok;

    const PROBE_PATH: &str = "/tmp/.rcu_v83_probe";
    let _ = crate::fs::delete_file(PROBE_PATH);
    let write_ok = crate::fs::write_file(PROBE_PATH, b"rcu-ok") == Ok(6);
    let (hits0, _misses0, inv0) = crate::fs::rcu_dentry_cache_stats();
    let exists_populate = crate::fs::exists(PROBE_PATH);
    let direct_hit = crate::fs::rcu_dentry_lookup(PROBE_PATH) == Some((true, 6));
    let exists_cached = crate::fs::exists(PROBE_PATH);
    let size_cached = crate::fs::file_size(PROBE_PATH) == Some(6);
    let (hits1, _misses1, _inv1) = crate::fs::rcu_dentry_cache_stats();
    let del_ok = crate::fs::delete_file(PROBE_PATH).is_ok();
    let post_del_lookup_miss = crate::fs::rcu_dentry_lookup(PROBE_PATH).is_none();
    let post_del_exists_false = !crate::fs::exists(PROBE_PATH);
    let (_hits2, _misses2, inv2) = crate::fs::rcu_dentry_cache_stats();
    let dentry_ok = write_ok
        && exists_populate
        && direct_hit
        && exists_cached
        && size_cached
        && hits1 >= hits0 + 3
        && del_ok
        && post_del_lookup_miss
        && post_del_exists_false
        && inv2 > inv0;

    let contentions_before = lock_stats().contentions;
    let (rx0, tx0) = crate::net::net_irq_waitqueue_seqs();
    let expired_ok = crate::net::wait_net_rx_completion(rx0 + 3, 4)
        == IrqWaitOutcome::BudgetExpired { observed_seq: rx0 };
    let (rx1, tx1) = crate::net::notify_nic_msix_irq(0x61, 3, 2);
    let seqs_match = rx1 == rx0 + 3
        && tx1 == tx0 + 2
        && crate::net::net_irq_waitqueue_seqs() == (rx0 + 3, tx0 + 2);
    let immediate_ok =
        crate::net::wait_net_rx_completion(rx1, 16) == IrqWaitOutcome::AlreadyComplete;
    let local_wq = IrqWaitQueue::new();
    local_wq.arm_vector(0x65);
    let wrong_vec_ignored = local_wq.notify_from_irq(0x66, 5) == 0;
    let right_vec_ok = local_wq.notify_from_irq(0x65, 5) == 5
        && local_wq.wait_for_seq(5, 8) == IrqWaitOutcome::AlreadyComplete;
    let no_lock_contention = lock_stats().contentions == contentions_before;
    let zero_violations = lock_stats().hierarchy_violations == 0;

    let rcu_dentry_irq_wq_ok = dentry_ok
        && expired_ok
        && seqs_match
        && immediate_ok
        && wrong_vec_ignored
        && right_vec_ok
        && no_lock_contention
        && zero_violations;

    let ok = rcu_epoch_ok && seqlock_percpu_ok && rcu_dentry_irq_wq_ok && zero_violations;
    if ok {
        crate::serial_println!(
            "[wmos] smp_rcu_v83 selftest ok rcu_epoch=ok seqlock_percpu=ok rcu_dentry_irq_wq=ok"
        );
    } else {
        crate::serial_println!(
            "[wmos] smp_rcu_v83 selftest fail rcu_epoch={} seqlock_percpu={} rcu_dentry_irq_wq={} viol={}",
            rcu_epoch_ok,
            seqlock_percpu_ok,
            rcu_dentry_irq_wq_ok,
            lock_stats().hierarchy_violations
        );
    }
    ok
}
