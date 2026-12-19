//! Live MSI-X -> Multi-Queue Async I/O -> EEVDF heterogeneous scheduler hot-path controller.
//!
//! Connects PCIe MSI-X vectors (`0x50..=0x5F`) to [`MultiQueueIoManager`] queues (NVMe,
//! VirtIO-Blk, VirtIO-Net, NIC) and wakes sleeping [`EevdfScheduler`] worker tasks with
//! load-balanced P-Core / E-Core placement using pure-integer `#![no_std]` arithmetic.

use alloc::vec::Vec;
use core::mem;

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SCHED};
use crate::drivers::async_io::{
    AsyncIoOp, CpuCoreClass, EevdfScheduler, MultiQueueIoManager, ASYNC_QUEUE_DEPTH,
};
use crate::drivers::msix::{self, MsixTableEntry};

/// First MSI-X interrupt vector owned by the live hot-path controller (`0x50`).
#[allow(dead_code)]
pub const HOTPATH_VEC_BASE: u8 = 0x50;
/// Last MSI-X interrupt vector owned by the live hot-path controller (`0x5F`).
#[allow(dead_code)]
pub const HOTPATH_VEC_END: u8 = 0x5F;
/// Number of MSI-X vectors managed in the live hot-path matrix (`16`).
#[allow(dead_code)]
pub const HOTPATH_VEC_COUNT: usize = (HOTPATH_VEC_END - HOTPATH_VEC_BASE) as usize + 1;

const CORE_COUNT: usize = 4;
const SECTOR_BYTES: u32 = 512;
const DEFAULT_SCHED_QUANTUM_NS: u64 = 1_000_000;

const DEFAULT_QUEUE_SPECS: [(u16, u32, u8, i8, u64, bool); 4] = [
    // (queue_id, cpu_id, msix_vector, nice, slice_ns, prefer_perf_core)
    (0, 0, 0x50, 0, 1_000_000, true),  // NVMe -> P-Core
    (1, 1, 0x51, 0, 2_000_000, true),  // VirtIO-Blk -> P-Core
    (2, 2, 0x52, 5, 1_000_000, false), // VirtIO-Net -> E-Core
    (3, 3, 0x53, 5, 2_000_000, false), // NIC -> E-Core
];

/// Snapshot of live MSI-X IRQ, async I/O completion, and EEVDF scheduling telemetry.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IrqHotPathStats {
    pub vectors_bound: usize,
    pub irqs_dispatched: u64,
    pub async_ios_completed: u64,
    pub eevdf_switches: u64,
    pub p_core_dispatches: u64,
    pub e_core_dispatches: u64,
}

#[derive(Clone, Copy)]
struct PendingWaiter {
    queue_id: u16,
    tag: u32,
    tid: u32,
}

struct IrqHotPathState {
    mgr: MultiQueueIoManager,
    sched: EevdfScheduler,
    vector_bindings: [Option<u16>; HOTPATH_VEC_COUNT],
    msix_entries: [MsixTableEntry; HOTPATH_VEC_COUNT],
    pending_waiters: Vec<PendingWaiter>,
    core_loads: [u32; CORE_COUNT],
    next_req_id: u64,
    irqs_dispatched: u64,
    async_ios_completed: u64,
    eevdf_switches: u64,
    p_core_dispatches: u64,
    e_core_dispatches: u64,
}

#[inline]
const fn vec_slot(vector: u8) -> Option<usize> {
    if vector < HOTPATH_VEC_BASE || vector > HOTPATH_VEC_END {
        None
    } else {
        Some((vector - HOTPATH_VEC_BASE) as usize)
    }
}

#[inline]
const fn worker_tid_for_queue(queue_id: u16) -> u32 {
    100u32.saturating_add(queue_id as u32)
}

#[inline]
const fn empty_msix_entry() -> MsixTableEntry {
    MsixTableEntry {
        msg_addr_lo: 0,
        msg_addr_hi: 0,
        msg_data: 0,
        vector_ctrl: msix::MSIX_VECTOR_CTRL_MASK,
    }
}

impl IrqHotPathState {
    fn new(probed_msix_count: usize) -> Self {
        let mut state = Self {
            mgr: MultiQueueIoManager::new(),
            sched: EevdfScheduler::new(),
            vector_bindings: [None; HOTPATH_VEC_COUNT],
            msix_entries: [empty_msix_entry(); HOTPATH_VEC_COUNT],
            pending_waiters: Vec::new(),
            core_loads: [0; CORE_COUNT],
            next_req_id: 1,
            irqs_dispatched: 0,
            async_ios_completed: 0,
            eevdf_switches: 0,
            p_core_dispatches: 0,
            e_core_dispatches: 0,
        };

        for &(qid, cpu_id, vector, nice, slice_ns, prefer_perf) in &DEFAULT_QUEUE_SPECS {
            let _ = state.mgr.add_queue(qid, cpu_id, vector);
            state.sched.add_task(
                worker_tid_for_queue(qid),
                nice,
                slice_ns,
                prefer_perf,
            );
            state.bind_vector_internal(vector, qid, cpu_id);
        }

        // Bind additional discovered live PCIe MSI-X capabilities within 0x54..=0x5F.
        let extra = probed_msix_count.min(HOTPATH_VEC_COUNT - DEFAULT_QUEUE_SPECS.len());
        for i in 0..extra {
            let vector = HOTPATH_VEC_BASE + (DEFAULT_QUEUE_SPECS.len() as u8) + (i as u8);
            let qid = (DEFAULT_QUEUE_SPECS.len() + i) as u16;
            let _ = state.bind_msix_queue(vector, qid as usize);
        }

        state
    }

    fn bind_vector_internal(&mut self, vector: u8, qid: u16, cpu_id: u32) -> bool {
        let Some(slot) = vec_slot(vector) else {
            return false;
        };
        let msg = msix::encode_lapic_msi(cpu_id as u8, vector);
        self.msix_entries[slot] = MsixTableEntry::from_msg(msg, false);
        self.vector_bindings[slot] = Some(qid);
        true
    }

    fn bind_msix_queue(&mut self, vector: u8, queue_id: usize) -> bool {
        if vec_slot(vector).is_none() || queue_id > u16::MAX as usize {
            return false;
        }
        let qid = queue_id as u16;
        let cpu_id = if let Some(existing) = self.mgr.queue(qid) {
            existing.cpu_id()
        } else {
            let assigned_cpu = (queue_id % CORE_COUNT) as u32;
            if self.mgr.add_queue(qid, assigned_cpu, vector).is_err() {
                return false;
            }
            let prefer_perf = assigned_cpu < 2;
            let nice = if prefer_perf { 0 } else { 5 };
            self.sched.add_task(
                worker_tid_for_queue(qid),
                nice,
                if prefer_perf { 1_000_000 } else { 2_000_000 },
                prefer_perf,
            );
            assigned_cpu
        };

        self.bind_vector_internal(vector, qid, cpu_id)
    }

    fn drain_queue_cq(&mut self, qid: u16) -> usize {
        let mut drained = 0usize;
        let fallback_tid = worker_tid_for_queue(qid);
        let mut woke_fallback = false;

        while let Some(cqe) = self.mgr.poll_queue(qid) {
            drained = drained.saturating_add(1);
            if let Some(pos) = self
                .pending_waiters
                .iter()
                .position(|w| w.queue_id == qid && w.tag == cqe.tag)
            {
                let waiter = self.pending_waiters.swap_remove(pos);
                let _ = self.sched.set_runnable(waiter.tid, true);
                if waiter.tid == fallback_tid {
                    woke_fallback = true;
                }
            }
        }

        if drained > 0 && !woke_fallback {
            let _ = self.sched.set_runnable(fallback_tid, true);
        }
        drained
    }

    fn on_msix_irq(&mut self, vector: u8) -> usize {
        let Some(slot) = vec_slot(vector) else {
            return 0;
        };
        let Some(qid) = self.vector_bindings[slot] else {
            return 0;
        };
        if self.msix_entries[slot].is_masked() {
            return 0;
        }

        self.irqs_dispatched = self.irqs_dispatched.saturating_add(1);

        // First drain any completions already posted directly on this queue.
        let mut completed = self.drain_queue_cq(qid);

        for _ in 0..ASYNC_QUEUE_DEPTH {
            let (q_vec, cq_has_room) = match self.mgr.queue(qid) {
                Some(q) => (q.irq_vector(), q.cq_pending() < ASYNC_QUEUE_DEPTH),
                None => break,
            };
            if !cq_has_room {
                break;
            }
            let Some(sqe) = self.mgr.queue_mut(qid).and_then(|q| q.pop_submission()) else {
                break;
            };
            let ok = if q_vec == vector {
                self.mgr.dispatch_irq(vector, sqe.tag, 0, sqe.len)
            } else if let Some(q) = self.mgr.queue_mut(qid) {
                q.on_irq_complete(sqe.tag, 0, sqe.len)
            } else {
                false
            };
            if !ok {
                break;
            }
            completed = completed.saturating_add(self.drain_queue_cq(qid));
        }

        self.async_ios_completed = self.async_ios_completed.saturating_add(completed as u64);
        completed
    }

    fn submit_blk_async(
        &mut self,
        queue_id: usize,
        lba: u64,
        sectors: u16,
        is_write: bool,
    ) -> Result<u64, &'static str> {
        if queue_id > u16::MAX as usize {
            return Err("irq_hotpath: queue_id out of range");
        }
        if sectors == 0 {
            return Err("irq_hotpath: zero sectors");
        }
        let len = (sectors as u32)
            .checked_mul(SECTOR_BYTES)
            .ok_or("irq_hotpath: byte length overflow")?;
        let qid = queue_id as u16;
        let bound = self.vector_bindings.iter().any(|&b| b == Some(qid));
        if !bound {
            return Err("irq_hotpath: queue not bound to MSI-X vector");
        }

        let req_id = self.next_req_id;
        let op = if is_write {
            AsyncIoOp::Write
        } else {
            AsyncIoOp::Read
        };
        let dev_id = qid;
        let q = self
            .mgr
            .queue_mut(qid)
            .ok_or("irq_hotpath: queue not registered")?;
        let tag = q.submit(op, dev_id, lba, 0, len, req_id)?;

        self.next_req_id = self.next_req_id.wrapping_add(1).max(1);
        let tid = worker_tid_for_queue(qid);
        self.pending_waiters.push(PendingWaiter {
            queue_id: qid,
            tag,
            tid,
        });
        let _ = self.sched.set_runnable(tid, false);
        Ok(req_id)
    }

    fn pick_next_eevdf_task(&mut self) -> Option<(u32, bool)> {
        let tid = self.sched.pick_next()?;
        let cores = [
            (0u32, CpuCoreClass::Performance, self.core_loads[0]),
            (1u32, CpuCoreClass::Performance, self.core_loads[1]),
            (2u32, CpuCoreClass::Efficiency, self.core_loads[2]),
            (3u32, CpuCoreClass::Efficiency, self.core_loads[3]),
        ];
        let core_id = self.sched.recommend_core(tid, &cores)?;
        let is_perf_core = core_id < 2;

        self.sched.account_tick(tid, DEFAULT_SCHED_QUANTUM_NS);
        let idx = (core_id as usize).min(CORE_COUNT - 1);
        self.core_loads[idx] = self.core_loads[idx].saturating_add(1);
        let min_load = *self.core_loads.iter().min().unwrap_or(&0);
        if min_load > 0 {
            for load in &mut self.core_loads {
                *load -= min_load;
            }
        }

        self.eevdf_switches = self.eevdf_switches.saturating_add(1);
        if is_perf_core {
            self.p_core_dispatches = self.p_core_dispatches.saturating_add(1);
        } else {
            self.e_core_dispatches = self.e_core_dispatches.saturating_add(1);
        }
        Some((tid, is_perf_core))
    }

    fn stats(&self) -> IrqHotPathStats {
        let vectors_bound = self
            .vector_bindings
            .iter()
            .filter(|v| v.is_some())
            .count();
        IrqHotPathStats {
            vectors_bound,
            irqs_dispatched: self.irqs_dispatched,
            async_ios_completed: self.async_ios_completed,
            eevdf_switches: self.eevdf_switches,
            p_core_dispatches: self.p_core_dispatches,
            e_core_dispatches: self.e_core_dispatches,
        }
    }
}

static IRQ_HOTPATH: TicketSpinLock<Option<IrqHotPathState>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_SCHED, "irq_hotpath");

fn ensure_state(slot: &mut Option<IrqHotPathState>, probed_msix_count: usize) -> &mut IrqHotPathState {
    if slot.is_none() {
        *slot = Some(IrqHotPathState::new(probed_msix_count));
    }
    slot.as_mut().expect("irq_hotpath state initialized")
}

/// Initializes the global IRQ-safe MSI-X -> Async I/O -> EEVDF hot-path controller.
/// Idempotent when already initialized.
#[allow(dead_code)]
pub fn init() {
    let probed_msix_count = msix::probe_all_msix().len();
    let mut guard = IRQ_HOTPATH.lock();
    let _ = ensure_state(&mut guard, probed_msix_count);
}

/// Binds an MSI-X vector (`0x50..=0x5F`) to an async I/O queue ID.
#[allow(dead_code)]
pub fn bind_msix_queue(vector: u8, queue_id: usize) -> bool {
    let mut guard = IRQ_HOTPATH.lock();
    ensure_state(&mut guard, 0).bind_msix_queue(vector, queue_id)
}

/// Handles an incoming MSI-X interrupt for `vector`, draining completions and waking EEVDF tasks.
#[allow(dead_code)]
pub fn on_msix_irq(vector: u8) -> usize {
    let mut guard = IRQ_HOTPATH.lock();
    ensure_state(&mut guard, 0).on_msix_irq(vector)
}

/// Submits an asynchronous block read or write request on a bound queue and returns its request ID.
#[allow(dead_code)]
pub fn submit_blk_async(
    queue_id: usize,
    lba: u64,
    sectors: u16,
    is_write: bool,
) -> Result<u64, &'static str> {
    let mut guard = IRQ_HOTPATH.lock();
    ensure_state(&mut guard, 0).submit_blk_async(queue_id, lba, sectors, is_write)
}

/// Picks the next eligible EEVDF task and its assigned core tier (`true` = P-Core, `false` = E-Core).
#[allow(dead_code)]
pub fn pick_next_eevdf_task() -> Option<(u32, bool)> {
    let mut guard = IRQ_HOTPATH.lock();
    ensure_state(&mut guard, 0).pick_next_eevdf_task()
}

/// Returns a snapshot of global MSI-X hot-path, async I/O, and EEVDF scheduling telemetry.
#[allow(dead_code)]
pub fn stats() -> IrqHotPathStats {
    let guard = IRQ_HOTPATH.lock();
    match guard.as_ref() {
        Some(st) => st.stats(),
        None => IrqHotPathStats::default(),
    }
}

/// Self-test verifying MSI-X vector binding, async block submission & IRQ drain wakeups,
/// dynamic vector binding, invalid-input rejection, and heterogeneous P/E-Core EEVDF scheduling.
#[allow(dead_code)]
pub fn irq_hotpath_selftest() -> bool {
    let saved = {
        let mut guard = IRQ_HOTPATH.lock();
        mem::replace(&mut *guard, Some(IrqHotPathState::new(0)))
    };

    let ok = run_selftest();

    let mut guard = IRQ_HOTPATH.lock();
    *guard = saved;
    ok
}

fn run_selftest() -> bool {
    // 1. Default 4 queues bound on 0x50..=0x53; out-of-range vector rejected.
    if stats().vectors_bound != 4 {
        return false;
    }
    if bind_msix_queue(0x40, 9) || bind_msix_queue(0x60, 9) || on_msix_irq(0x4F) != 0 {
        return false;
    }
    if !bind_msix_queue(0x58, 8) || stats().vectors_bound != 5 {
        return false;
    }
    // Re-binding the same vector is idempotent and preserves vectors_bound.
    if !bind_msix_queue(0x58, 8) || stats().vectors_bound != 5 {
        return false;
    }

    // 2. Reject invalid async submissions.
    if submit_blk_async(0, 0, 0, false).is_ok() || submit_blk_async(99, 0, 8, false).is_ok() {
        return false;
    }

    // 3. Submit mixed reads/writes across NVMe (q0/0x50), VirtIO-Blk (q1/0x51), and dynamic q8/0x58.
    let Ok(r0) = submit_blk_async(0, 64, 8, false) else {
        return false;
    };
    let Ok(r1) = submit_blk_async(0, 128, 4, true) else {
        return false;
    };
    let Ok(r2) = submit_blk_async(1, 256, 16, false) else {
        return false;
    };
    let Ok(r3) = submit_blk_async(8, 512, 2, true) else {
        return false;
    };
    if !(r0 < r1 && r1 < r2 && r2 < r3) {
        return false;
    }

    // 4. Fire MSI-X interrupts, drain completions, and verify EEVDF task wakeups.
    if on_msix_irq(0x50) != 2 || on_msix_irq(0x51) != 1 || on_msix_irq(0x58) != 1 {
        return false;
    }
    if on_msix_irq(0x50) != 0 || on_msix_irq(0x5E) != 0 {
        return false;
    }

    // 5. Verify aliased vector binding drains an existing queue cleanly.
    if !bind_msix_queue(0x55, 0) {
        return false;
    }
    if submit_blk_async(0, 1024, 1, false).is_err() || on_msix_irq(0x55) != 1 {
        return false;
    }

    // 6. Exercise heterogeneous EEVDF scheduling across P-Cores and E-Cores.
    let mut seen_p = false;
    let mut seen_e = false;
    for _ in 0..16 {
        let Some((_tid, is_perf)) = pick_next_eevdf_task() else {
            return false;
        };
        if is_perf {
            seen_p = true;
        } else {
            seen_e = true;
        }
    }
    if !seen_p || !seen_e {
        return false;
    }

    let st = stats();
    st.vectors_bound == 6
        && st.irqs_dispatched == 5
        && st.async_ios_completed == 5
        && st.eevdf_switches == 16
        && st.p_core_dispatches > 0
        && st.e_core_dispatches > 0
        && st.p_core_dispatches + st.e_core_dispatches == 16
}
