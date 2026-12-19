//! IRQ-Driven Multi-Queue Async I/O Rings & EEVDF/Heterogeneous Fair Scheduler (`drivers/async_io.rs`).
//!
//! Provides two cooperative kernel subsystems built purely in Rust Stable `#![no_std]`
//! integer arithmetic:
//! 1. **Multi-Queue Async Submission/Completion Engine** (`blk-mq` / NVMe SQ+CQ / `io_uring` style):
//!    Per-CPU fixed-depth 64-entry Submission and Completion rings with monotonic in-flight tag
//!    tracking, out-of-order hardware IRQ completion matching, and O(1) MSI-X vector routing.
//! 2. **EEVDF Virtual-Runtime Fair Scheduler & Heterogeneous P-Core/E-Core Placement**:
//!    Authentic 40-level Linux `sched_prio_to_weight` table, exact `i128` zero-sum lag eligibility,
//!    pure-integer virtual runtime & virtual deadline accounting, and load-aware Performance vs
//!    Efficiency core selection.

use alloc::vec::Vec;

/// Fixed per-queue Submission/Completion ring depth (64 entries).
#[allow(dead_code)]
pub const ASYNC_QUEUE_DEPTH: usize = 64;

/// Baseline scheduling weight for `nice = 0` (`NICE_WEIGHTS[20]`).
#[allow(dead_code)]
pub const NICE_0_WEIGHT: u32 = 1024;

/// Default EEVDF request time slice (4 ms in nanoseconds) used when a zero slice is supplied.
#[allow(dead_code)]
pub const DEFAULT_SLICE_NS: u64 = 4_000_000;

/// Authentic Linux `sched_prio_to_weight` table mapping `nice` `-20..=+19` (indices `0..40`).
/// Index `20` corresponds to `nice = 0` with weight `1024`; each nice step scales weight by ~1.25x.
#[allow(dead_code)]
pub const NICE_WEIGHTS: [u32; 40] = [
    /* -20..=-16 */ 88761, 71755, 56483, 46273, 36291,
    /* -15..=-11 */ 29154, 23254, 18705, 14949, 11916,
    /* -10..= -6 */  9548,  7620,  6100,  4904,  3906,
    /*  -5..= -1 */  3121,  2501,  1991,  1586,  1277,
    /*   0..= +4 */  1024,   820,   655,   526,   423,
    /*  +5..= +9 */   335,   272,   215,   172,   137,
    /* +10..=+14 */   110,    87,    70,    56,    45,
    /* +15..=+19 */    36,    29,    23,    18,    15,
];

/// Maps a POSIX nice value (`-20..=+19`, clamped at boundaries) to its EEVDF weight.
#[allow(dead_code)]
#[inline]
pub const fn nice_to_weight(nice: i8) -> u32 {
    let clamped = if nice < -20 {
        -20
    } else if nice > 19 {
        19
    } else {
        nice
    };
    NICE_WEIGHTS[(clamped + 20) as usize]
}

// ============================================================================
// Part 1: Multi-Queue Async Submission / Completion Engine
// ============================================================================

/// Asynchronous block or network I/O operation code submitted into an [`AsyncIoQueue`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsyncIoOp {
    Read,
    Write,
    Flush,
    NetTx,
    NetRx,
}

/// Submission Queue Entry (SQE) enqueued by kernel producers and popped by device doorbells.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsyncSqe {
    pub tag: u32,
    pub op: AsyncIoOp,
    pub dev_id: u16,
    pub lba: u64,
    pub buf_phys: u64,
    pub len: u32,
    pub user_data: u64,
}

impl AsyncSqe {
    const fn empty() -> Self {
        Self {
            tag: 0,
            op: AsyncIoOp::Read,
            dev_id: 0,
            lba: 0,
            buf_phys: 0,
            len: 0,
            user_data: 0,
        }
    }
}

/// Completion Queue Entry (CQE) posted by an MSI-X interrupt handler and harvested by callers.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AsyncCqe {
    pub tag: u32,
    pub status: i32,
    pub bytes_done: u32,
    pub user_data: u64,
    pub completed_on_vector: u8,
}

impl AsyncCqe {
    const fn empty() -> Self {
        Self {
            tag: 0,
            status: 0,
            bytes_done: 0,
            user_data: 0,
            completed_on_vector: 0,
        }
    }
}

/// Lifecycle state of an in-flight I/O tag inside [`AsyncIoQueue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InflightState {
    Free,
    Queued,
    Dispatched,
}

#[derive(Clone, Copy, Debug)]
struct InflightSlot {
    state: InflightState,
    tag: u32,
    user_data: u64,
}

impl InflightSlot {
    const fn free() -> Self {
        Self {
            state: InflightState::Free,
            tag: 0,
            user_data: 0,
        }
    }
}

/// Fixed-depth (64-entry) per-CPU Submission/Completion queue pair bound to an MSI-X vector.
#[allow(dead_code)]
pub struct AsyncIoQueue {
    queue_id: u16,
    cpu_id: u32,
    irq_vector: u8,
    sq: [AsyncSqe; ASYNC_QUEUE_DEPTH],
    sq_head: usize,
    sq_tail: usize,
    sq_len: usize,
    cq: [AsyncCqe; ASYNC_QUEUE_DEPTH],
    cq_head: usize,
    cq_tail: usize,
    cq_len: usize,
    inflight: [InflightSlot; ASYNC_QUEUE_DEPTH],
    inflight_len: usize,
    next_tag: u32,
    irq_completions: u64,
    cq_harvested: u64,
}

impl AsyncIoQueue {
    /// Creates an empty 64-entry async I/O queue bound to `cpu_id` and MSI-X `irq_vector`.
    #[allow(dead_code)]
    pub fn new(queue_id: u16, cpu_id: u32, irq_vector: u8) -> Self {
        Self {
            queue_id,
            cpu_id,
            irq_vector,
            sq: [AsyncSqe::empty(); ASYNC_QUEUE_DEPTH],
            sq_head: 0,
            sq_tail: 0,
            sq_len: 0,
            cq: [AsyncCqe::empty(); ASYNC_QUEUE_DEPTH],
            cq_head: 0,
            cq_tail: 0,
            cq_len: 0,
            inflight: [InflightSlot::free(); ASYNC_QUEUE_DEPTH],
            inflight_len: 0,
            next_tag: 1,
            irq_completions: 0,
            cq_harvested: 0,
        }
    }

    /// Returns this queue's identifier.
    #[allow(dead_code)]
    #[inline]
    pub const fn queue_id(&self) -> u16 {
        self.queue_id
    }

    /// Returns the target CPU ID associated with this queue.
    #[allow(dead_code)]
    #[inline]
    pub const fn cpu_id(&self) -> u32 {
        self.cpu_id
    }

    /// Returns the MSI-X interrupt vector bound to this queue.
    #[allow(dead_code)]
    #[inline]
    pub const fn irq_vector(&self) -> u8 {
        self.irq_vector
    }

    /// Returns the number of submissions currently waiting in the SQ ring.
    #[allow(dead_code)]
    #[inline]
    pub const fn sq_pending(&self) -> usize {
        self.sq_len
    }

    /// Returns the number of unharvested completions currently waiting in the CQ ring.
    #[allow(dead_code)]
    #[inline]
    pub const fn cq_pending(&self) -> usize {
        self.cq_len
    }

    /// Returns the total number of CQEs harvested through [`Self::poll_completion`].
    #[allow(dead_code)]
    #[inline]
    pub const fn cq_harvested(&self) -> u64 {
        self.cq_harvested
    }

    /// Allocates a monotonic non-zero tag, records the request in-flight, and enqueues an SQE.
    #[allow(dead_code)]
    pub fn submit(
        &mut self,
        op: AsyncIoOp,
        dev_id: u16,
        lba: u64,
        buf_phys: u64,
        len: u32,
        user_data: u64,
    ) -> Result<u32, &'static str> {
        if self.sq_len >= ASYNC_QUEUE_DEPTH {
            return Err("async_io: submission ring full");
        }
        if self.inflight_len >= ASYNC_QUEUE_DEPTH {
            return Err("async_io: inflight tag table full");
        }

        let free_slot = self
            .inflight
            .iter()
            .position(|slot| slot.state == InflightState::Free)
            .ok_or("async_io: inflight tag table full")?;

        let tag = self.alloc_tag()?;

        self.inflight[free_slot] = InflightSlot {
            state: InflightState::Queued,
            tag,
            user_data,
        };
        self.inflight_len += 1;

        self.sq[self.sq_tail] = AsyncSqe {
            tag,
            op,
            dev_id,
            lba,
            buf_phys,
            len,
            user_data,
        };
        self.sq_tail = (self.sq_tail + 1) % ASYNC_QUEUE_DEPTH;
        self.sq_len += 1;

        Ok(tag)
    }

    /// Hardware doorbell consumer: pops the next pending [`AsyncSqe`] in FIFO order.
    #[allow(dead_code)]
    pub fn pop_submission(&mut self) -> Option<AsyncSqe> {
        while self.sq_len > 0 {
            let sqe = self.sq[self.sq_head];
            self.sq_head = (self.sq_head + 1) % ASYNC_QUEUE_DEPTH;
            self.sq_len -= 1;

            if let Some(slot) = self
                .inflight
                .iter_mut()
                .find(|s| s.state == InflightState::Queued && s.tag == sqe.tag)
            {
                slot.state = InflightState::Dispatched;
                return Some(sqe);
            }
        }
        None
    }

    /// Interrupt completion handler: matches an in-flight `tag` (in any order), posts an
    /// [`AsyncCqe`] tagged with this queue's `irq_vector`, and increments `irq_completions`.
    #[allow(dead_code)]
    pub fn on_irq_complete(&mut self, tag: u32, status: i32, bytes_done: u32) -> bool {
        if self.cq_len >= ASYNC_QUEUE_DEPTH {
            return false;
        }

        let Some(idx) = self
            .inflight
            .iter()
            .position(|s| s.state != InflightState::Free && s.tag == tag)
        else {
            return false;
        };

        let was_queued = self.inflight[idx].state == InflightState::Queued;
        let user_data = self.inflight[idx].user_data;
        self.inflight[idx] = InflightSlot::free();
        self.inflight_len -= 1;
        if was_queued {
            self.remove_sq_tag(tag);
        }

        self.cq[self.cq_tail] = AsyncCqe {
            tag,
            status,
            bytes_done,
            user_data,
            completed_on_vector: self.irq_vector,
        };
        self.cq_tail = (self.cq_tail + 1) % ASYNC_QUEUE_DEPTH;
        self.cq_len += 1;
        self.irq_completions = self.irq_completions.saturating_add(1);

        true
    }

    /// Harvests the next completed [`AsyncCqe`] from the completion ring in FIFO completion order.
    #[allow(dead_code)]
    pub fn poll_completion(&mut self) -> Option<AsyncCqe> {
        if self.cq_len == 0 {
            return None;
        }
        let cqe = self.cq[self.cq_head];
        self.cq_head = (self.cq_head + 1) % ASYNC_QUEUE_DEPTH;
        self.cq_len -= 1;
        self.cq_harvested = self.cq_harvested.saturating_add(1);
        Some(cqe)
    }

    /// Returns the number of requests currently in-flight (queued or dispatched, awaiting IRQ).
    #[allow(dead_code)]
    #[inline]
    pub fn inflight_count(&self) -> usize {
        self.inflight_len
    }

    /// Returns the total number of requests completed via IRQ on this queue.
    #[allow(dead_code)]
    #[inline]
    pub fn total_completed(&self) -> u64 {
        self.irq_completions
    }

    fn remove_sq_tag(&mut self, tag: u32) {
        if self.sq_len > 0 && self.sq[self.sq_head].tag == tag {
            self.sq_head = (self.sq_head + 1) % ASYNC_QUEUE_DEPTH;
            self.sq_len -= 1;
            return;
        }
        let mut write = 0usize;
        for read in 0..self.sq_len {
            let src_idx = (self.sq_head + read) % ASYNC_QUEUE_DEPTH;
            let sqe = self.sq[src_idx];
            if sqe.tag != tag {
                if write != read {
                    let dst_idx = (self.sq_head + write) % ASYNC_QUEUE_DEPTH;
                    self.sq[dst_idx] = sqe;
                }
                write += 1;
            }
        }
        self.sq_len = write;
        self.sq_tail = (self.sq_head + write) % ASYNC_QUEUE_DEPTH;
    }

    fn alloc_tag(&mut self) -> Result<u32, &'static str> {
        for _ in 0..=ASYNC_QUEUE_DEPTH {
            let candidate = self.next_tag;
            self.next_tag = self.next_tag.wrapping_add(1);
            if self.next_tag == 0 {
                self.next_tag = 1;
            }
            let in_use = self
                .inflight
                .iter()
                .any(|s| s.state != InflightState::Free && s.tag == candidate);
            if !in_use {
                return Ok(candidate);
            }
        }
        Err("async_io: exhausted tag space")
    }
}

/// Manages per-CPU [`AsyncIoQueue`] instances routed by MSI-X interrupt vector.
#[allow(dead_code)]
pub struct MultiQueueIoManager {
    queues: Vec<AsyncIoQueue>,
    vector_to_idx: [Option<usize>; 256],
    spurious_irqs: u64,
}

impl MultiQueueIoManager {
    /// Creates an empty multi-queue I/O manager.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            queues: Vec::new(),
            vector_to_idx: [None; 256],
            spurious_irqs: 0,
        }
    }

    /// Registers a new per-CPU [`AsyncIoQueue`] bound to `irq_vector`.
    /// Rejects duplicate `queue_id` values.
    #[allow(dead_code)]
    pub fn add_queue(
        &mut self,
        queue_id: u16,
        cpu_id: u32,
        irq_vector: u8,
    ) -> Result<usize, &'static str> {
        if self.queues.iter().any(|q| q.queue_id == queue_id) {
            return Err("async_io: duplicate queue_id");
        }
        let idx = self.queues.len();
        self.queues.push(AsyncIoQueue::new(queue_id, cpu_id, irq_vector));
        if self.vector_to_idx[irq_vector as usize].is_none() {
            self.vector_to_idx[irq_vector as usize] = Some(idx);
        }
        Ok(idx)
    }

    /// Returns an immutable reference to the queue with matching `queue_id`.
    #[allow(dead_code)]
    pub fn queue(&self, queue_id: u16) -> Option<&AsyncIoQueue> {
        self.queues.iter().find(|q| q.queue_id == queue_id)
    }

    /// Returns a mutable reference to the queue with matching `queue_id`.
    #[allow(dead_code)]
    pub fn queue_mut(&mut self, queue_id: u16) -> Option<&mut AsyncIoQueue> {
        self.queues.iter_mut().find(|q| q.queue_id == queue_id)
    }

    /// Returns an immutable reference to the first queue bound to `cpu_id`.
    #[allow(dead_code)]
    pub fn queue_for_cpu(&self, cpu_id: u32) -> Option<&AsyncIoQueue> {
        self.queues.iter().find(|q| q.cpu_id == cpu_id)
    }

    /// Returns a mutable reference to the first queue bound to `cpu_id`.
    #[allow(dead_code)]
    pub fn queue_for_cpu_mut(&mut self, cpu_id: u32) -> Option<&mut AsyncIoQueue> {
        self.queues.iter_mut().find(|q| q.cpu_id == cpu_id)
    }

    /// Returns an immutable reference to the primary queue bound to MSI-X `vector`.
    #[allow(dead_code)]
    pub fn queue_for_vector(&self, vector: u8) -> Option<&AsyncIoQueue> {
        self.vector_to_idx[vector as usize].and_then(|idx| self.queues.get(idx))
    }

    /// Submits an I/O request directly to the queue assigned to `cpu_id`.
    #[allow(dead_code)]
    pub fn submit_on_cpu(
        &mut self,
        cpu_id: u32,
        op: AsyncIoOp,
        dev_id: u16,
        lba: u64,
        buf_phys: u64,
        len: u32,
        user_data: u64,
    ) -> Result<u32, &'static str> {
        let q = self
            .queue_for_cpu_mut(cpu_id)
            .ok_or("async_io: no queue registered for cpu")?;
        q.submit(op, dev_id, lba, buf_phys, len, user_data)
    }

    /// Routes an MSI-X completion interrupt to the queue bound to `vector`.
    /// Checks the O(1) primary vector binding first, then falls back to any shared-vector
    /// queue if multiple queues share one MSI-X vector.
    #[allow(dead_code)]
    pub fn dispatch_irq(&mut self, vector: u8, tag: u32, status: i32, bytes: u32) -> bool {
        if let Some(primary_idx) = self.vector_to_idx[vector as usize] {
            if let Some(q) = self.queues.get_mut(primary_idx) {
                if q.on_irq_complete(tag, status, bytes) {
                    return true;
                }
            }
            for (idx, q) in self.queues.iter_mut().enumerate() {
                if idx != primary_idx && q.irq_vector == vector {
                    if q.on_irq_complete(tag, status, bytes) {
                        return true;
                    }
                }
            }
        }
        self.spurious_irqs = self.spurious_irqs.saturating_add(1);
        false
    }

    /// Polls one completion from the queue matching `queue_id`.
    #[allow(dead_code)]
    pub fn poll_queue(&mut self, queue_id: u16) -> Option<AsyncCqe> {
        self.queue_mut(queue_id)?.poll_completion()
    }

    /// Returns the total number of registered queues.
    #[allow(dead_code)]
    #[inline]
    pub fn queue_count(&self) -> usize {
        self.queues.len()
    }

    /// Returns total in-flight requests summed across all queues.
    #[allow(dead_code)]
    pub fn total_inflight(&self) -> usize {
        self.queues.iter().map(AsyncIoQueue::inflight_count).sum()
    }

    /// Returns total IRQ completions summed across all queues.
    #[allow(dead_code)]
    pub fn total_completed(&self) -> u64 {
        self.queues.iter().map(AsyncIoQueue::total_completed).sum()
    }

    /// Returns the number of unmatched or spurious IRQ dispatches observed.
    #[allow(dead_code)]
    #[inline]
    pub const fn spurious_irqs(&self) -> u64 {
        self.spurious_irqs
    }
}

impl Default for MultiQueueIoManager {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Part 2: EEVDF Virtual-Runtime Fair Scheduler & Heterogeneous P/E Placement
// ============================================================================

/// Heterogeneous processor core microarchitecture class (Intel/ARM big.LITTLE / Hybrid).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuCoreClass {
    Performance,
    Efficiency,
}

/// Per-task EEVDF scheduling entity tracked by [`EevdfScheduler`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SchedEntity {
    pub tid: u32,
    pub nice: i8,
    pub weight: u32,
    pub vruntime_ns: u64,
    pub slice_ns: u64,
    pub deadline_ns: u64,
    pub prefer_perf_core: bool,
    pub runnable: bool,
    pub total_exec_ns: u64,
}

/// Pure-integer virtual-time scaling: `(duration_ns * 1024) / weight`.
#[inline]
const fn calc_vdelta_ns(duration_ns: u64, weight: u32) -> u64 {
    let w = if weight == 0 { 1 } else { weight };
    (((duration_ns as u128) * (NICE_0_WEIGHT as u128)) / (w as u128)) as u64
}

/// Computes virtual deadline `vruntime_ns + (slice_ns * 1024) / weight`.
#[inline]
const fn calc_deadline_ns(vruntime_ns: u64, slice_ns: u64, weight: u32) -> u64 {
    vruntime_ns.saturating_add(calc_vdelta_ns(slice_ns, weight))
}

/// Classifies a task's preferred core tier based on nice priority and interactive hint.
#[inline]
const fn preferred_core_class(entity: &SchedEntity) -> CpuCoreClass {
    if entity.nice >= 5 && !entity.prefer_perf_core {
        CpuCoreClass::Efficiency
    } else if entity.prefer_perf_core || entity.nice <= 0 {
        CpuCoreClass::Performance
    } else {
        CpuCoreClass::Efficiency
    }
}

/// Earliest Eligible Virtual Deadline First (EEVDF) fair scheduler with heterogeneous
/// Performance/Efficiency core placement.
#[allow(dead_code)]
pub struct EevdfScheduler {
    tasks: Vec<SchedEntity>,
}

impl EevdfScheduler {
    /// Creates an empty EEVDF scheduler runqueue.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self { tasks: Vec::new() }
    }

    /// Computes the weighted average virtual runtime `V` across all runnable tasks.
    #[allow(dead_code)]
    pub fn avg_vruntime_ns(&self) -> u64 {
        let mut weighted_sum: u128 = 0;
        let mut total_weight: u128 = 0;
        for t in &self.tasks {
            if t.runnable {
                let w = t.weight as u128;
                weighted_sum = weighted_sum.saturating_add(w.saturating_mul(t.vruntime_ns as u128));
                total_weight = total_weight.saturating_add(w);
            }
        }
        if total_weight == 0 {
            0
        } else {
            (weighted_sum / total_weight) as u64
        }
    }

    /// Adds a runnable task (or updates an existing `tid` in place), initializing its
    /// virtual runtime at the current runqueue average `V` so late arrivals do not starve
    /// established tasks.
    #[allow(dead_code)]
    pub fn add_task(&mut self, tid: u32, nice: i8, slice_ns: u64, prefer_perf_core: bool) {
        let clamped_nice = if nice < -20 {
            -20
        } else if nice > 19 {
            19
        } else {
            nice
        };
        let weight = nice_to_weight(clamped_nice);
        let eff_slice = if slice_ns == 0 {
            DEFAULT_SLICE_NS
        } else {
            slice_ns
        };
        let base_vruntime = self.avg_vruntime_ns();

        if let Some(existing) = self.tasks.iter_mut().find(|t| t.tid == tid) {
            existing.nice = clamped_nice;
            existing.weight = weight;
            existing.slice_ns = eff_slice;
            existing.prefer_perf_core = prefer_perf_core;
            existing.runnable = true;
            existing.deadline_ns = calc_deadline_ns(existing.vruntime_ns, eff_slice, weight);
            return;
        }

        let deadline_ns = calc_deadline_ns(base_vruntime, eff_slice, weight);
        self.tasks.push(SchedEntity {
            tid,
            nice: clamped_nice,
            weight,
            vruntime_ns: base_vruntime,
            slice_ns: eff_slice,
            deadline_ns,
            prefer_perf_core,
            runnable: true,
            total_exec_ns: 0,
        });
    }

    /// Updates a task's runnable state (e.g. sleep/wake). On wakeup, clamps lagging
    /// `vruntime_ns` so long sleepers cannot monopolize the CPU.
    #[allow(dead_code)]
    pub fn set_runnable(&mut self, tid: u32, runnable: bool) -> bool {
        let avg_v = self.avg_vruntime_ns();
        let Some(task) = self.tasks.iter_mut().find(|t| t.tid == tid) else {
            return false;
        };
        if runnable && !task.runnable {
            let vslice = calc_vdelta_ns(task.slice_ns, task.weight);
            let floor_v = avg_v.saturating_sub(vslice);
            if task.vruntime_ns < floor_v {
                task.vruntime_ns = floor_v;
            }
            task.deadline_ns = calc_deadline_ns(task.vruntime_ns, task.slice_ns, task.weight);
        }
        task.runnable = runnable;
        true
    }

    /// Removes a task from the runqueue.
    #[allow(dead_code)]
    pub fn remove_task(&mut self, tid: u32) -> bool {
        if let Some(pos) = self.tasks.iter().position(|t| t.tid == tid) {
            self.tasks.swap_remove(pos);
            true
        } else {
            false
        }
    }

    /// Exact EEVDF eligibility predicate: returns `true` iff `vruntime_i <= V`, evaluated
    /// without division rounding error as `sum_{j in R} w_j * (v_j - v_i) >= 0`.
    #[inline]
    fn is_entity_eligible(&self, candidate: &SchedEntity) -> bool {
        let cand_v = candidate.vruntime_ns as i128;
        let mut weighted_lag: i128 = 0;
        for other in &self.tasks {
            if other.runnable {
                let diff = (other.vruntime_ns as i128) - cand_v;
                weighted_lag = weighted_lag.saturating_add((other.weight as i128).saturating_mul(diff));
            }
        }
        weighted_lag >= 0
    }

    /// Selects the eligible runnable task with the earliest virtual deadline (`deadline_ns`),
    /// breaking ties deterministically by lowest `vruntime_ns` then lowest `tid`.
    #[allow(dead_code)]
    pub fn pick_next(&self) -> Option<u32> {
        let mut best: Option<&SchedEntity> = None;
        for task in &self.tasks {
            if !task.runnable || !self.is_entity_eligible(task) {
                continue;
            }
            let replace = match best {
                None => true,
                Some(cur) => {
                    (task.deadline_ns, task.vruntime_ns, task.tid)
                        < (cur.deadline_ns, cur.vruntime_ns, cur.tid)
                }
            };
            if replace {
                best = Some(task);
            }
        }
        best.map(|t| t.tid)
    }

    /// Accounts `delta_ns` of physical CPU execution for `tid`:
    /// `vruntime_ns += (delta_ns * 1024) / weight`, updates `total_exec_ns`, and recomputes
    /// the task's virtual deadline.
    #[allow(dead_code)]
    pub fn account_tick(&mut self, tid: u32, delta_ns: u64) {
        let Some(task) = self.tasks.iter_mut().find(|t| t.tid == tid) else {
            return;
        };
        let vdelta = calc_vdelta_ns(delta_ns, task.weight);
        task.vruntime_ns = task.vruntime_ns.saturating_add(vdelta);
        task.total_exec_ns = task.total_exec_ns.saturating_add(delta_ns);
        task.deadline_ns = calc_deadline_ns(task.vruntime_ns, task.slice_ns, task.weight);
    }

    /// Recommends the best CPU core from `cores: &[(core_id, class, load)]` for `tid`:
    /// - Interactive (`prefer_perf_core`) and default/high-weight (`nice <= 0`) tasks are placed
    ///   on the least-loaded [`CpuCoreClass::Performance`] core.
    /// - Background tasks (`nice >= +5`, or deprioritized without perf hint) are placed on the
    ///   least-loaded [`CpuCoreClass::Efficiency`] core.
    /// - Falls back to the globally least-loaded core if the preferred core class is absent.
    #[allow(dead_code)]
    pub fn recommend_core(&self, tid: u32, cores: &[(u32, CpuCoreClass, u32)]) -> Option<u32> {
        if cores.is_empty() {
            return None;
        }
        let entity = self.tasks.iter().find(|t| t.tid == tid)?;
        let target_class = preferred_core_class(entity);

        let preferred = cores
            .iter()
            .filter(|&&(_, class, _)| class == target_class)
            .min_by_key(|&&(core_id, _, load)| (load, core_id))
            .map(|&(core_id, _, _)| core_id);

        if preferred.is_some() {
            return preferred;
        }

        cores
            .iter()
            .min_by_key(|&&(core_id, _, load)| (load, core_id))
            .map(|&(core_id, _, _)| core_id)
    }

    /// Returns a snapshot of `tid`'s scheduling entity statistics.
    #[allow(dead_code)]
    pub fn task_stats(&self, tid: u32) -> Option<SchedEntity> {
        self.tasks.iter().copied().find(|t| t.tid == tid)
    }

    /// Returns the total number of tasks registered in this scheduler.
    #[allow(dead_code)]
    #[inline]
    pub fn task_count(&self) -> usize {
        self.tasks.len()
    }
}

impl Default for EevdfScheduler {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// Part 3: Self-Test Suite
// ============================================================================

fn test_multi_queue_irqs() -> bool {
    let mut mgr = MultiQueueIoManager::new();
    if mgr.add_queue(0, 0, 0x50).is_err() || mgr.add_queue(1, 1, 0x51).is_err() {
        return false;
    }
    if mgr.add_queue(0, 2, 0x52).is_ok() || mgr.queue_count() != 2 {
        return false;
    }

    // Submit 3 mixed block ops on CPU 0 (vector 0x50)
    let Ok(t0_a) = mgr.submit_on_cpu(0, AsyncIoOp::Read, 1, 100, 0x10_0000, 4096, 0xA001) else {
        return false;
    };
    let Ok(t0_b) = mgr.submit_on_cpu(0, AsyncIoOp::Write, 1, 200, 0x10_1000, 8192, 0xA002) else {
        return false;
    };
    let Ok(t0_c) = mgr.submit_on_cpu(0, AsyncIoOp::Flush, 1, 0, 0, 0, 0xA003) else {
        return false;
    };
    if !(t0_a < t0_b && t0_b < t0_c) {
        return false;
    }

    // Submit 2 network ops on CPU 1 (vector 0x51)
    let Ok(t1_a) = mgr.submit_on_cpu(1, AsyncIoOp::NetTx, 2, 0, 0x20_0000, 1500, 0xB001) else {
        return false;
    };
    let Ok(t1_b) = mgr.submit_on_cpu(1, AsyncIoOp::NetRx, 2, 0, 0x20_1000, 1500, 0xB002) else {
        return false;
    };
    if !(t1_a < t1_b) || mgr.total_inflight() != 5 {
        return false;
    }

    // Drain hardware doorbells in FIFO order on both queues
    {
        let Some(q0) = mgr.queue_mut(0) else {
            return false;
        };
        let Some(s0) = q0.pop_submission() else {
            return false;
        };
        let Some(s1) = q0.pop_submission() else {
            return false;
        };
        let Some(s2) = q0.pop_submission() else {
            return false;
        };
        if s0.tag != t0_a
            || s0.op != AsyncIoOp::Read
            || s1.tag != t0_b
            || s1.op != AsyncIoOp::Write
            || s2.tag != t0_c
            || s2.op != AsyncIoOp::Flush
            || q0.pop_submission().is_some()
            || q0.inflight_count() != 3
        {
            return false;
        }
    }
    {
        let Some(q1) = mgr.queue_mut(1) else {
            return false;
        };
        let Some(n0) = q1.pop_submission() else {
            return false;
        };
        let Some(n1) = q1.pop_submission() else {
            return false;
        };
        if n0.tag != t1_a
            || n0.op != AsyncIoOp::NetTx
            || n1.tag != t1_b
            || n1.op != AsyncIoOp::NetRx
            || q1.pop_submission().is_some()
            || q1.inflight_count() != 2
        {
            return false;
        }
    }

    // Spurious vector and cross-vector mismatch must fail cleanly
    if mgr.dispatch_irq(0x52, t0_a, 0, 4096) {
        return false;
    }
    if mgr.dispatch_irq(0x51, t0_c, 0, 0) {
        return false;
    }
    if mgr.spurious_irqs() != 2 {
        return false;
    }

    // Out-of-order hardware IRQ completions across both MSI-X vectors
    if !mgr.dispatch_irq(0x50, t0_c, 0, 0) {
        return false;
    }
    if !mgr.dispatch_irq(0x51, t1_b, 0, 1480) {
        return false;
    }
    if !mgr.dispatch_irq(0x50, t0_a, 0, 4096) {
        return false;
    }
    if !mgr.dispatch_irq(0x51, t1_a, 0, 1500) {
        return false;
    }
    if !mgr.dispatch_irq(0x50, t0_b, 0, 8192) {
        return false;
    }

    // Replaying an already-completed tag must be rejected
    if mgr.dispatch_irq(0x50, t0_a, 0, 4096) {
        return false;
    }
    if mgr.total_inflight() != 0 || mgr.total_completed() != 5 {
        return false;
    }

    // Harvest all CQEs in out-of-order completion sequence and verify MSI-X vectors + user_data
    let expected_q0 = [
        (t0_c, 0i32, 0u32, 0xA003u64, 0x50u8),
        (t0_a, 0i32, 4096u32, 0xA001u64, 0x50u8),
        (t0_b, 0i32, 8192u32, 0xA002u64, 0x50u8),
    ];
    for &(tag, status, bytes, ud, vec) in &expected_q0 {
        let Some(cqe) = mgr.poll_queue(0) else {
            return false;
        };
        if cqe.tag != tag
            || cqe.status != status
            || cqe.bytes_done != bytes
            || cqe.user_data != ud
            || cqe.completed_on_vector != vec
        {
            return false;
        }
    }
    if mgr.poll_queue(0).is_some() {
        return false;
    }

    let expected_q1 = [
        (t1_b, 0i32, 1480u32, 0xB002u64, 0x51u8),
        (t1_a, 0i32, 1500u32, 0xB001u64, 0x51u8),
    ];
    for &(tag, status, bytes, ud, vec) in &expected_q1 {
        let Some(cqe) = mgr.poll_queue(1) else {
            return false;
        };
        if cqe.tag != tag
            || cqe.status != status
            || cqe.bytes_done != bytes
            || cqe.user_data != ud
            || cqe.completed_on_vector != vec
        {
            return false;
        }
    }
    if mgr.poll_queue(1).is_some() {
        return false;
    }

    // Verify full 64-entry ring capacity backpressure and recovery
    let mut ring_q = AsyncIoQueue::new(7, 3, 0x60);
    let mut first_tag = 0u32;
    for i in 0..ASYNC_QUEUE_DEPTH {
        let Ok(tag) = ring_q.submit(AsyncIoOp::Read, 0, i as u64, 0x30_0000, 512, i as u64) else {
            return false;
        };
        if i == 0 {
            first_tag = tag;
        }
    }
    if ring_q
        .submit(AsyncIoOp::Read, 0, 99, 0x30_0000, 512, 99)
        .is_ok()
    {
        return false;
    }
    if ring_q.pop_submission().is_none() || !ring_q.on_irq_complete(first_tag, 0, 512) {
        return false;
    }
    if ring_q.poll_completion().is_none() {
        return false;
    }
    ring_q
        .submit(AsyncIoOp::Read, 0, 100, 0x30_0000, 512, 100)
        .is_ok()
}

fn test_eevdf_fairness() -> bool {
    if NICE_WEIGHTS.len() != 40 || NICE_WEIGHTS[20] != 1024 || NICE_WEIGHTS[30] != 110 {
        return false;
    }
    for i in 0..(NICE_WEIGHTS.len() - 1) {
        if NICE_WEIGHTS[i] <= NICE_WEIGHTS[i + 1] {
            return false;
        }
    }

    // Proportional fairness: nice 0 (weight 1024) vs nice +10 (weight 110) over 100 slices
    const SLICE_NS: u64 = 1_000_000;
    const TOTAL_SLICES: u32 = 100;
    let mut sched = EevdfScheduler::new();
    sched.add_task(1, 0, SLICE_NS, true);
    sched.add_task(2, 10, SLICE_NS, false);

    let mut ticks_nice0: u32 = 0;
    let mut ticks_nice10: u32 = 0;
    for _ in 0..TOTAL_SLICES {
        let Some(next) = sched.pick_next() else {
            return false;
        };
        match next {
            1 => ticks_nice0 += 1,
            2 => ticks_nice10 += 1,
            _ => return false,
        }
        sched.account_tick(next, SLICE_NS);
    }

    if ticks_nice0 + ticks_nice10 != TOTAL_SLICES {
        return false;
    }
    // Theoretical ratio: 1024 / 110 = 9.31x -> ~90 ticks vs ~10 ticks over 100 slices
    if ticks_nice10 < 8 || ticks_nice10 > 12 {
        return false;
    }
    if ticks_nice0 < ticks_nice10 * 8 || ticks_nice0 > ticks_nice10 * 11 {
        return false;
    }

    let Some(s1) = sched.task_stats(1) else {
        return false;
    };
    let Some(s2) = sched.task_stats(2) else {
        return false;
    };
    if s1.weight != 1024
        || s2.weight != 110
        || s1.total_exec_ns != (ticks_nice0 as u64) * SLICE_NS
        || s2.total_exec_ns != (ticks_nice10 as u64) * SLICE_NS
    {
        return false;
    }

    // Latency-sensitive shorter-slice task wins earliest virtual deadline when equally eligible
    let mut latency_sched = EevdfScheduler::new();
    latency_sched.add_task(10, 0, 8_000_000, false);
    latency_sched.add_task(11, 0, 1_000_000, true);
    latency_sched.pick_next() == Some(11)
}

fn test_pe_core_placement() -> bool {
    let mut sched = EevdfScheduler::new();
    sched.add_task(1, 0, 2_000_000, true); // Interactive task
    sched.add_task(2, 10, 4_000_000, false); // Background nice +10
    sched.add_task(3, -5, 4_000_000, false); // High-weight compute
    sched.add_task(4, 5, 4_000_000, false); // Background boundary nice +5

    let cores = [
        (0u32, CpuCoreClass::Performance, 75u32),
        (1u32, CpuCoreClass::Performance, 20u32),
        (2u32, CpuCoreClass::Efficiency, 40u32),
        (3u32, CpuCoreClass::Efficiency, 10u32),
    ];

    if sched.recommend_core(1, &cores) != Some(1) {
        return false;
    }
    if sched.recommend_core(3, &cores) != Some(1) {
        return false;
    }
    if sched.recommend_core(2, &cores) != Some(3) {
        return false;
    }
    if sched.recommend_core(4, &cores) != Some(3) {
        return false;
    }

    // Fallback when no E-cores are present: pick least-loaded P-core
    if sched.recommend_core(2, &cores[0..2]) != Some(1) {
        return false;
    }
    // Missing tid or empty topology must return None
    if sched.recommend_core(999, &cores).is_some() || sched.recommend_core(1, &[]).is_some() {
        return false;
    }

    true
}

/// Executes the end-to-end Multi-Queue Async I/O, EEVDF fairness, and P/E core placement self-test.
#[allow(dead_code)]
pub fn async_io_selftest() -> bool {
    if !test_multi_queue_irqs() {
        return false;
    }
    if !test_eevdf_fairness() {
        return false;
    }
    if !test_pe_core_placement() {
        return false;
    }
    crate::serial_println!("[wmos] async_io selftest ok mq_irqs=ok eevdf=ok pe_cores=ok");
    true
}
