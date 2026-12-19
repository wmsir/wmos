//! POSIX Signal Action Table, Delivery Trampoline Frame & PTY Pair (`user/signal.rs`).
//!
//! Implements per-process POSIX signal disposition (`SigAction`, `SignalState`),
//! Linux x86_64 `rt_sigaction` / `rt_sigreturn` trampoline frame helpers, and a
//! fixed-capacity bidirectional `PtyPair` ring buffer (`master` <-> `slave`).

/// Interrupt from keyboard (`Ctrl-C`).
#[allow(dead_code)]
pub const SIGINT: u32 = 2;

/// Immediate non-catchable, non-ignorable termination signal.
#[allow(dead_code)]
pub const SIGKILL: u32 = 9;

/// User-defined signal 1.
#[allow(dead_code)]
pub const SIGUSR1: u32 = 10;

/// Invalid memory reference (segmentation fault).
#[allow(dead_code)]
pub const SIGSEGV: u32 = 11;

/// Graceful termination request.
#[allow(dead_code)]
pub const SIGTERM: u32 = 15;

/// Non-catchable process stop signal.
#[allow(dead_code)]
pub const SIGSTOP: u32 = 19;

/// Stop typed at terminal (`Ctrl-Z`).
#[allow(dead_code)]
pub const SIGTSTP: u32 = 20;

/// Default signal disposition (`SIG_DFL`).
#[allow(dead_code)]
pub const SIG_DFL: u64 = 0;

/// Ignore signal disposition (`SIG_IGN`).
#[allow(dead_code)]
pub const SIG_IGN: u64 = 1;

/// `sa_flags` bit indicating user provided an explicit `sa_restorer` (`SYS_RT_SIGRETURN`).
#[allow(dead_code)]
pub const SA_RESTORER: u64 = 0x0400_0000;

/// `sa_flags` bit requesting syscall restart after handler completion.
#[allow(dead_code)]
pub const SA_RESTART: u64 = 0x1000_0000;

/// `sa_flags` bit preventing automatic masking of the signal during its own handler.
#[allow(dead_code)]
pub const SA_NODEFER: u64 = 0x4000_0000;

/// `sa_flags` bit resetting the handler to `SIG_DFL` upon entry.
#[allow(dead_code)]
pub const SA_RESETHAND: u64 = 0x8000_0000;

/// `rt_sigprocmask` operations.
#[allow(dead_code)]
pub const SIG_BLOCK: u64 = 0;
#[allow(dead_code)]
pub const SIG_UNBLOCK: u64 = 1;
#[allow(dead_code)]
pub const SIG_SETMASK: u64 = 2;

/// Number of POSIX signal slots tracked per process (`1..32`).
pub const MAX_SIGNALS: usize = 32;

const EINVAL: i64 = -22;
const UNCATCHABLE_MASK: u64 = (1u64 << (SIGKILL - 1)) | (1u64 << (SIGSTOP - 1));

/// Converts a 1-based POSIX signal number (`1..=31`) into its Linux `sigset_t` bitmask.
#[inline]
#[allow(dead_code)]
pub const fn sig_bit(sig: u32) -> u64 {
    if sig == 0 || sig >= MAX_SIGNALS as u32 {
        0
    } else {
        1u64 << (sig - 1)
    }
}

/// Linux x86_64 `rt_sigaction` kernel ABI disposition record (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct SigAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

impl SigAction {
    /// Returns the default (`SIG_DFL`) empty signal action.
    #[allow(dead_code)]
    pub const fn default_action() -> Self {
        Self {
            handler: SIG_DFL,
            flags: 0,
            restorer: 0,
            mask: 0,
        }
    }

    /// Returns `true` if a user-space handler address is installed (neither `SIG_DFL` nor `SIG_IGN`).
    #[inline]
    #[allow(dead_code)]
    pub const fn has_user_handler(self) -> bool {
        self.handler != SIG_DFL && self.handler != SIG_IGN
    }
}

/// Saved Ring-3 execution context pushed onto the user stack for signal handler delivery
/// and restored by `SYS_RT_SIGRETURN (15)`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct SigTrampolineFrame {
    pub restorer_ret: u64,
    pub signum: u64,
    pub old_blocked_mask: u64,
    pub saved_rip: u64,
    pub saved_rsp: u64,
    pub saved_rflags: u64,
    pub saved_rax: u64,
    pub saved_rbx: u64,
    pub saved_rcx: u64,
    pub saved_rdx: u64,
    pub saved_rsi: u64,
    pub saved_rdi: u64,
    pub saved_rbp: u64,
    pub saved_r8: u64,
    pub saved_r9: u64,
    pub saved_r10: u64,
    pub saved_r11: u64,
    pub saved_r12: u64,
    pub saved_r13: u64,
    pub saved_r14: u64,
    pub saved_r15: u64,
}

/// Per-process POSIX signal disposition table, pending bitmask, and blocked mask.
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub struct SignalState {
    pub actions: [SigAction; MAX_SIGNALS],
    pub pending_mask: u64,
    pub blocked_mask: u64,
    pub delivered_count: u64,
}

impl SignalState {
    /// Creates a clean per-process signal state with all dispositions set to `SIG_DFL`.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            actions: [SigAction::default_action(); MAX_SIGNALS],
            pending_mask: 0,
            blocked_mask: 0,
            delivered_count: 0,
        }
    }

    /// Installs a new `SigAction` for `sig` and returns the previous action.
    ///
    /// Rejects invalid signal numbers (`0` or `>= 32`) and uncatchable signals (`SIGKILL`, `SIGSTOP`).
    #[allow(dead_code)]
    pub fn set_action(&mut self, sig: u32, mut action: SigAction) -> Result<SigAction, i64> {
        if sig == 0 || sig >= MAX_SIGNALS as u32 || sig == SIGKILL || sig == SIGSTOP {
            return Err(EINVAL);
        }
        action.mask &= !UNCATCHABLE_MASK;
        let idx = sig as usize;
        let old = self.actions[idx];
        self.actions[idx] = action;
        Ok(old)
    }

    /// Queries the currently installed `SigAction` for `sig`.
    #[allow(dead_code)]
    pub fn get_action(&self, sig: u32) -> Result<SigAction, i64> {
        if sig == 0 || sig >= MAX_SIGNALS as u32 {
            return Err(EINVAL);
        }
        Ok(self.actions[sig as usize])
    }

    /// Marks `sig` pending in `pending_mask`.
    #[allow(dead_code)]
    pub fn queue_signal(&mut self, sig: u32) -> Result<(), i64> {
        let bit = sig_bit(sig);
        if bit == 0 {
            return Err(EINVAL);
        }
        self.pending_mask |= bit;
        Ok(())
    }

    /// Updates `blocked_mask` per `SIG_BLOCK` / `SIG_UNBLOCK` / `SIG_SETMASK`, returning the old mask.
    #[allow(dead_code)]
    pub fn set_procmask(&mut self, how: u64, set: u64) -> Result<u64, i64> {
        let old = self.blocked_mask;
        let sanitized = set & !UNCATCHABLE_MASK;
        match how {
            SIG_BLOCK => self.blocked_mask = (self.blocked_mask | sanitized) & !UNCATCHABLE_MASK,
            SIG_UNBLOCK => self.blocked_mask &= !sanitized,
            SIG_SETMASK => self.blocked_mask = sanitized,
            _ => return Err(EINVAL),
        }
        Ok(old)
    }

    /// Returns `true` if at least one pending signal is unblocked and ready for delivery.
    #[inline]
    #[allow(dead_code)]
    pub const fn has_deliverable(&self) -> bool {
        (self.pending_mask & !(self.blocked_mask & !UNCATCHABLE_MASK)) != 0
    }

    /// Dequeues the lowest-numbered deliverable pending signal and returns `(sig, SigAction)`.
    ///
    /// Automatically honors `SA_RESETHAND`, increments `delivered_count`, and never blocks
    /// `SIGKILL` or `SIGSTOP`.
    #[allow(dead_code)]
    pub fn pop_pending(&mut self) -> Option<(u32, SigAction)> {
        let deliverable = self.pending_mask & !(self.blocked_mask & !UNCATCHABLE_MASK);
        if deliverable == 0 {
            return None;
        }
        let bit_idx = deliverable.trailing_zeros();
        let sig = bit_idx + 1;
        if sig >= MAX_SIGNALS as u32 {
            return None;
        }
        self.pending_mask &= !(1u64 << bit_idx);
        let action = self.actions[sig as usize];
        if (action.flags & SA_RESETHAND) != 0 && action.has_user_handler() {
            self.actions[sig as usize].handler = SIG_DFL;
        }
        self.delivered_count = self.delivered_count.saturating_add(1);
        Some((sig, action))
    }

    /// Computes the temporary signal mask active while executing `action` for `sig`.
    #[inline]
    #[allow(dead_code)]
    pub const fn handler_mask(&self, sig: u32, action: SigAction) -> u64 {
        let self_bit = if (action.flags & SA_NODEFER) != 0 {
            0
        } else {
            sig_bit(sig)
        };
        (self.blocked_mask | action.mask | self_bit) & !UNCATCHABLE_MASK
    }

    /// Returns `true` if `SIG_DFL` terminates the process for `sig`.
    #[inline]
    #[allow(dead_code)]
    pub const fn is_default_fatal(sig: u32) -> bool {
        matches!(sig, SIGINT | SIGKILL | SIGUSR1 | SIGSEGV | SIGTERM)
    }
}

impl Default for SignalState {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs a deterministic verification of `SignalState` action registration, masking, and delivery.
#[allow(dead_code)]
pub fn signal_selftest() -> bool {
    let mut st = SignalState::new();
    let act = SigAction {
        handler: 0x0000_0000_0040_1000,
        flags: SA_RESTORER,
        restorer: 0x0000_0000_0040_1200,
        mask: 0,
    };

    if st.set_action(SIGKILL, act).is_ok() {
        return false;
    }
    if st.set_action(SIGUSR1, act).is_err() {
        return false;
    }
    if st.set_procmask(SIG_BLOCK, sig_bit(SIGUSR1)).is_err() {
        return false;
    }
    if st.queue_signal(SIGUSR1).is_err() {
        return false;
    }
    // Blocked SIGUSR1 must stay queued until unblocked
    if st.pop_pending().is_some() {
        return false;
    }
    if st.set_procmask(SIG_UNBLOCK, sig_bit(SIGUSR1)).is_err() {
        return false;
    }
    match st.pop_pending() {
        Some((sig, got)) => {
            sig == SIGUSR1
                && got == act
                && st.delivered_count == 1
                && st.pending_mask == 0
        }
        None => false,
    }
}

/* =========================== POSIX PTY Pair Ring Buffer =========================== */

/// Per-direction capacity (bytes) of a `PtyPair` ring buffer.
pub const PTY_RING_CAP: usize = 1024;

#[derive(Clone)]
struct ByteRing<const N: usize> {
    buf: [u8; N],
    head: usize,
    tail: usize,
    len: usize,
}

impl<const N: usize> ByteRing<N> {
    const fn new() -> Self {
        Self {
            buf: [0; N],
            head: 0,
            tail: 0,
            len: 0,
        }
    }

    #[inline]
    const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    const fn free_space(&self) -> usize {
        N - self.len
    }

    fn write(&mut self, data: &[u8]) -> usize {
        let count = data.len().min(self.free_space());
        for &b in &data[..count] {
            self.buf[self.tail] = b;
            self.tail = (self.tail + 1) % N;
        }
        self.len += count;
        count
    }

    fn read(&mut self, out: &mut [u8]) -> usize {
        let count = out.len().min(self.len);
        for slot in &mut out[..count] {
            *slot = self.buf[self.head];
            self.head = (self.head + 1) % N;
        }
        self.len -= count;
        count
    }
}

/// Bidirectional pseudo-terminal (`master` <-> `slave`) fixed-capacity ring-buffer pair.
#[derive(Clone)]
#[allow(dead_code)]
pub struct PtyPair {
    m2s: ByteRing<PTY_RING_CAP>,
    s2m: ByteRing<PTY_RING_CAP>,
    echo: bool,
    cols: u16,
    rows: u16,
}

impl PtyPair {
    /// Creates an empty 80x25 raw-mode `PtyPair`.
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            m2s: ByteRing::new(),
            s2m: ByteRing::new(),
            echo: false,
            cols: 80,
            rows: 25,
        }
    }

    /// Writes bytes from the PTY master side into the master->slave ring (echoing back if enabled).
    #[allow(dead_code)]
    pub fn master_write(&mut self, data: &[u8]) -> usize {
        let written = self.m2s.write(data);
        if self.echo && written > 0 {
            let _ = self.s2m.write(&data[..written]);
        }
        written
    }

    /// Reads bytes written by the PTY master from the slave side.
    #[allow(dead_code)]
    pub fn slave_read(&mut self, out: &mut [u8]) -> usize {
        self.m2s.read(out)
    }

    /// Writes bytes from the PTY slave side into the slave->master ring.
    #[allow(dead_code)]
    pub fn slave_write(&mut self, data: &[u8]) -> usize {
        self.s2m.write(data)
    }

    /// Reads bytes written by the PTY slave from the master side.
    #[allow(dead_code)]
    pub fn master_read(&mut self, out: &mut [u8]) -> usize {
        self.s2m.read(out)
    }

    /// Returns the number of bytes buffered for `master_read`.
    #[inline]
    #[allow(dead_code)]
    pub const fn master_readable(&self) -> usize {
        self.s2m.len()
    }

    /// Returns the number of bytes buffered for `slave_read`.
    #[inline]
    #[allow(dead_code)]
    pub const fn slave_readable(&self) -> usize {
        self.m2s.len()
    }

    /// Enables or disables local echo from `master_write` back into the slave->master stream.
    #[allow(dead_code)]
    pub fn set_echo(&mut self, enabled: bool) {
        self.echo = enabled;
    }

    /// Updates the terminal window dimensions `(cols, rows)`.
    #[allow(dead_code)]
    pub fn set_winsize(&mut self, cols: u16, rows: u16) {
        if cols > 0 {
            self.cols = cols;
        }
        if rows > 0 {
            self.rows = rows;
        }
    }

    /// Returns the current terminal dimensions `(cols, rows)`.
    #[inline]
    #[allow(dead_code)]
    pub const fn winsize(&self) -> (u16, u16) {
        (self.cols, self.rows)
    }

    /// Convenience alias for [`pty_selftest`].
    #[allow(dead_code)]
    pub fn pty_selftest() -> bool {
        pty_selftest()
    }
}

impl Default for PtyPair {
    fn default() -> Self {
        Self::new()
    }
}

/// Runs a deterministic verification of `PtyPair` bidirectional transfer, wrap-around, and backpressure.
#[allow(dead_code)]
pub fn pty_selftest() -> bool {
    let mut pty = PtyPair::new();

    // 1. Bidirectional master <-> slave round-trip
    let m2s_msg = b"WMOS-PTY-MASTER-TO-SLAVE";
    let s2m_msg = b"WMOS-PTY-SLAVE-TO-MASTER";
    if pty.master_write(m2s_msg) != m2s_msg.len() {
        return false;
    }
    if pty.slave_write(s2m_msg) != s2m_msg.len() {
        return false;
    }

    let mut rbuf = [0u8; 64];
    let n_slave = pty.slave_read(&mut rbuf);
    if n_slave != m2s_msg.len() || &rbuf[..n_slave] != m2s_msg {
        return false;
    }
    let n_master = pty.master_read(&mut rbuf);
    if n_master != s2m_msg.len() || &rbuf[..n_master] != s2m_msg {
        return false;
    }

    // 2. Ring-buffer wrap-around past PTY_RING_CAP (1024 bytes)
    let mut chunk = [0u8; 256];
    let mut i = 0usize;
    while i < chunk.len() {
        chunk[i] = (i as u8).wrapping_mul(3).wrapping_add(7);
        i += 1;
    }
    let mut drain = [0u8; 256];
    for _ in 0..3 {
        if pty.master_write(&chunk) != chunk.len() {
            return false;
        }
        if pty.slave_read(&mut drain) != drain.len() || drain != chunk {
            return false;
        }
    }
    // Head/tail now sit near 768; writing 512 bytes wraps cleanly across the 1024-byte boundary.
    if pty.master_write(&chunk) != 256 || pty.master_write(&chunk) != 256 {
        return false;
    }
    if pty.slave_readable() != 512 {
        return false;
    }
    if pty.slave_read(&mut drain) != 256 || drain != chunk {
        return false;
    }
    if pty.slave_read(&mut drain) != 256 || drain != chunk {
        return false;
    }

    // 3. Full-capacity backpressure verification
    let mut total_written = 0usize;
    for _ in 0..4 {
        total_written += pty.slave_write(&chunk);
    }
    if total_written != PTY_RING_CAP || pty.slave_write(&chunk) != 0 {
        return false;
    }
    for _ in 0..4 {
        if pty.master_read(&mut drain) != 256 || drain != chunk {
            return false;
        }
    }

    pty.master_readable() == 0 && pty.slave_readable() == 0
}
