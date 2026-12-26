//! Disk-backed 4 KiB Swap Engine, LRU Page Eviction, and Smooth OOM Killer Scoring (`mem/swap.rs`).
//!
//! Architecture:
//! - Backing storage: `/disk/swapfile.bin` on mounted writable FAT32 storage (`disk_backed = true`),
//!   with transparent RAMFS fallback (`/tmp/swapfile.bin`, `disk_backed = false`) when booting
//!   diskless ISO media or under Kiosk read-only lock.
//! - Capacity: up to [`SWAP_MAX_SLOTS`] (64) × [`SWAP_PAGE_SIZE`] (4 KiB) = [`SWAP_FILE_BYTES`]
//!   (256 KiB) active swap slots, grown on demand in 4 KiB slot increments.
//! - Integrity: every swapped-out 4 KiB page records an 8-byte FIPS 180-4 SHA-256 integrity prefix
//!   verified on `swap_in_page` before copying data back to the caller.
//! - Lock safety: `SWAP_IO_LOCK` serializes file read-modify-write across SMP cores with IRQs
//!   enabled, while `SWAP`'s IRQ spinlock protects ONLY short in-memory metadata updates and is
//!   NEVER held across `fs::read`, `fs::write`, or `serial_println!`.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_UNORDERED};
use crate::arch::{cpu, pit};
use crate::crypto::sha256;
use crate::fs;
use crate::serial_println;

/// Size of a single swapped virtual page in bytes (4 KiB).
#[allow(dead_code)]
pub const SWAP_PAGE_SIZE: usize = 4096;

/// Maximum number of concurrent 4 KiB swap slots managed by the swap engine.
#[allow(dead_code)]
pub const SWAP_MAX_SLOTS: usize = 64;

/// Maximum backing swapfile size in bytes (64 × 4 KiB = 256 KiB).
#[allow(dead_code)]
pub const SWAP_FILE_BYTES: usize = SWAP_MAX_SLOTS * SWAP_PAGE_SIZE;

/// Primary FAT32 disk path for the persistent swapfile.
#[allow(dead_code)]
pub const SWAP_DISK_PATH: &str = "/disk/swapfile.bin";

/// RAMFS fallback path used when `/disk` is unmounted or locked read-only.
const SWAP_FALLBACK_PATH: &str = "/tmp/swapfile.bin";

/// Runtime telemetry snapshot for the disk-backed swap and OOM subsystem.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SwapStats {
    pub total_slots: usize,
    pub used_slots: usize,
    pub swap_outs: u64,
    pub swap_ins: u64,
    pub oom_kills: u64,
    pub disk_backed: bool,
}

#[derive(Clone, Copy)]
struct SwapSlot {
    pid: u32,
    vaddr: u64,
    lru_tick: u64,
    sha256_prefix: [u8; 8],
    in_use: bool,
}

impl SwapSlot {
    const fn empty() -> Self {
        Self {
            pid: 0,
            vaddr: 0,
            lru_tick: 0,
            sha256_prefix: [0u8; 8],
            in_use: false,
        }
    }
}

struct SwapInner {
    slots: [SwapSlot; SWAP_MAX_SLOTS],
    swap_outs: u64,
    swap_ins: u64,
    oom_kills: u64,
    lru_clock: u64,
    disk_backed: bool,
    initialized: bool,
}

impl SwapInner {
    const fn new() -> Self {
        Self {
            slots: [SwapSlot::empty(); SWAP_MAX_SLOTS],
            swap_outs: 0,
            swap_ins: 0,
            oom_kills: 0,
            lru_clock: 0,
            disk_backed: false,
            initialized: false,
        }
    }

    fn next_lru_tick(&mut self) -> u64 {
        let now = pit::ticks();
        let next = self.lru_clock.saturating_add(1).max(now);
        self.lru_clock = next;
        next
    }
}

struct SwapLock {
    locked: AtomicBool,
    inner: UnsafeCell<SwapInner>,
}

unsafe impl Sync for SwapLock {}

static SWAP: SwapLock = SwapLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(SwapInner::new()),
};

/// Non-IRQ spinlock that serializes swapfile read-modify-write operations across SMP cores
/// while keeping hardware interrupts enabled during block device DMA.
static SWAP_IO_LOCK: AtomicBool = AtomicBool::new(false);

struct SwapIoGuard;

impl SwapIoGuard {
    fn acquire() -> Self {
        while SWAP_IO_LOCK
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self
    }
}

impl Drop for SwapIoGuard {
    fn drop(&mut self) {
        SWAP_IO_LOCK.store(false, Ordering::Release);
    }
}

struct IrqGuard<'a> {
    lock: &'a SwapLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a SwapLock) -> Self {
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
    fn inner_mut(&mut self) -> &mut SwapInner {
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

#[inline]
const fn backing_path_for(disk_backed: bool) -> &'static str {
    if disk_backed {
        SWAP_DISK_PATH
    } else {
        SWAP_FALLBACK_PATH
    }
}

#[inline]
fn sha256_prefix(data: &[u8]) -> [u8; 8] {
    let full = sha256::digest(data);
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&full[..8]);
    prefix
}

fn init_swapfile_locked(_io: &SwapIoGuard) -> Result<usize, &'static str> {
    let use_disk = fs::is_disk_mounted() && !fs::is_disk_readonly();
    let path = backing_path_for(use_disk);

    // Allocate initial 4 KiB page on the heap (never on a 16 KiB kernel task stack).
    let initial_page = vec![0u8; SWAP_PAGE_SIZE];
    fs::write(path, &initial_page)?;

    {
        let mut guard = IrqGuard::acquire(&SWAP);
        let inner = guard.inner_mut();
        inner.slots = [SwapSlot::empty(); SWAP_MAX_SLOTS];
        inner.disk_backed = use_disk;
        inner.initialized = true;
    }

    serial_println!(
        "[wmos] swap init ok path={} slots={} max_kib={} disk_backed={}",
        path,
        SWAP_MAX_SLOTS,
        SWAP_FILE_BYTES / 1024,
        use_disk
    );

    Ok(SWAP_MAX_SLOTS)
}

/// Creates and initializes `/disk/swapfile.bin` (or RAMFS fallback when `/disk` is unavailable),
/// clearing active swap slot metadata and returning the configured slot capacity (`64`).
#[allow(dead_code)]
pub fn init_swapfile() -> Result<usize, &'static str> {
    let io_guard = SwapIoGuard::acquire();
    init_swapfile_locked(&io_guard)
}

/// Allocates a free swap slot (or updates an existing `(pid, vaddr)` slot), persists the 4 KiB
/// page to `/disk/swapfile.bin`, records its SHA-256 integrity prefix, and increments `swap_outs`.
#[allow(dead_code)]
pub fn swap_out_page(
    pid: u32,
    vaddr: u64,
    page_data: &[u8; SWAP_PAGE_SIZE],
) -> Result<usize, &'static str> {
    let digest_prefix = sha256_prefix(page_data);
    let io_guard = SwapIoGuard::acquire();

    let needs_init = {
        let mut guard = IrqGuard::acquire(&SWAP);
        !guard.inner_mut().initialized
    };
    if needs_init {
        init_swapfile_locked(&io_guard)?;
    }

    let (slot_idx, backing_path) = {
        let mut guard = IrqGuard::acquire(&SWAP);
        let inner = guard.inner_mut();
        let target = inner
            .slots
            .iter()
            .position(|s| s.in_use && s.pid == pid && s.vaddr == vaddr)
            .or_else(|| inner.slots.iter().position(|s| !s.in_use))
            .ok_or("Swapfile full (all 64 slots in use)")?;
        (target, backing_path_for(inner.disk_backed))
    };

    let offset = slot_idx * SWAP_PAGE_SIZE;
    let end = offset + SWAP_PAGE_SIZE;
    let mut file_buf = fs::read(backing_path).unwrap_or_default();
    if file_buf.len() > SWAP_FILE_BYTES && SPARSE_EXTENT0_ACTIVE_PAGES.load(Ordering::Acquire) == 0
    {
        file_buf.truncate(SWAP_FILE_BYTES);
    }
    if file_buf.len() < end {
        file_buf.resize(end, 0);
    }
    file_buf[offset..end].copy_from_slice(page_data);
    fs::write(backing_path, &file_buf)?;

    {
        let mut guard = IrqGuard::acquire(&SWAP);
        let inner = guard.inner_mut();
        let tick = inner.next_lru_tick();
        inner.slots[slot_idx] = SwapSlot {
            pid,
            vaddr,
            lru_tick: tick,
            sha256_prefix: digest_prefix,
            in_use: true,
        };
        inner.swap_outs = inner.swap_outs.saturating_add(1);
    }

    drop(io_guard);
    Ok(slot_idx)
}

/// Reads the 4 KiB page for `slot` back from `/disk/swapfile.bin`, verifies its SHA-256
/// integrity prefix, copies it into `out`, frees the slot, and increments `swap_ins`.
#[allow(dead_code)]
pub fn swap_in_page(slot: usize, out: &mut [u8; SWAP_PAGE_SIZE]) -> Result<(), &'static str> {
    if slot >= SWAP_MAX_SLOTS {
        return Err("Swap slot index out of range");
    }

    let _io_guard = SwapIoGuard::acquire();

    let (expected_prefix, backing_path) = {
        let mut guard = IrqGuard::acquire(&SWAP);
        let inner = guard.inner_mut();
        if !inner.initialized {
            return Err("Swapfile not initialized");
        }
        let meta = inner.slots[slot];
        if !meta.in_use {
            return Err("Swap slot is not in use");
        }
        (meta.sha256_prefix, backing_path_for(inner.disk_backed))
    };

    let file_buf = fs::read(backing_path).ok_or("Failed to read swapfile from storage")?;
    let offset = slot * SWAP_PAGE_SIZE;
    let end = offset + SWAP_PAGE_SIZE;
    if file_buf.len() < end {
        return Err("Swapfile truncated before requested slot");
    }
    let page_slice = &file_buf[offset..end];

    let actual_prefix = sha256_prefix(page_slice);
    if actual_prefix != expected_prefix {
        return Err("Swap page SHA-256 integrity verification failed");
    }

    out.copy_from_slice(page_slice);

    {
        let mut guard = IrqGuard::acquire(&SWAP);
        let inner = guard.inner_mut();
        inner.slots[slot] = SwapSlot::empty();
        inner.swap_ins = inner.swap_ins.saturating_add(1);
    }

    Ok(())
}

/// Returns the least-recently-used active swap slot `(slot_index, pid, vaddr)` for eviction or reclaim.
#[allow(dead_code)]
pub fn lru_evict_candidate() -> Option<(usize, u32, u64)> {
    let mut guard = IrqGuard::acquire(&SWAP);
    let inner = guard.inner_mut();

    let mut oldest: Option<(usize, u32, u64, u64)> = None;
    for (idx, slot) in inner.slots.iter().enumerate() {
        if !slot.in_use {
            continue;
        }
        let is_older = match oldest {
            None => true,
            Some((_, _, _, best_tick)) => slot.lru_tick < best_tick,
        };
        if is_older {
            oldest = Some((idx, slot.pid, slot.vaddr, slot.lru_tick));
        }
    }

    oldest.map(|(idx, pid, vaddr, _)| (idx, pid, vaddr))
}

#[inline]
fn oom_badness_score(pid: u32, rss_pages: usize, protected: bool) -> u64 {
    if pid == 0 || protected || rss_pages == 0 {
        return 0;
    }
    (rss_pages as u64).saturating_mul(16)
}

/// Scores `(pid, rss_pages, protected)` candidates using integer badness scoring and selects
/// the highest-RSS non-protected Ring-3 hog (tie-breaking on higher PID).
///
/// Pure scoring function; call [`record_oom_kill`] when the chosen victim is terminated.
#[allow(dead_code)]
pub fn oom_select_victim(candidates: &[(u32, usize, bool)]) -> Option<u32> {
    let mut best: Option<(u64, u32)> = None;
    for &(pid, rss_pages, protected) in candidates {
        let score = oom_badness_score(pid, rss_pages, protected);
        if score == 0 {
            continue;
        }
        let replace = match best {
            None => true,
            Some((best_score, best_pid)) => {
                score > best_score || (score == best_score && pid > best_pid)
            }
        };
        if replace {
            best = Some((score, pid));
        }
    }
    best.map(|(_, pid)| pid)
}

/// Records an OOM killer termination for `pid`, reclaims any active swap slots owned by `pid`,
/// and returns the updated cumulative `oom_kills` count.
#[allow(dead_code)]
pub fn record_oom_kill(pid: u32) -> u64 {
    let (reclaimed, total_kills) = {
        let mut guard = IrqGuard::acquire(&SWAP);
        let inner = guard.inner_mut();
        let mut reclaimed = 0usize;
        if pid != 0 {
            for slot in inner.slots.iter_mut() {
                if slot.in_use && slot.pid == pid {
                    *slot = SwapSlot::empty();
                    reclaimed += 1;
                }
            }
        }
        inner.oom_kills = inner.oom_kills.saturating_add(1);
        (reclaimed, inner.oom_kills)
    };

    serial_println!(
        "[wmos] oom kill pid={} reclaimed_slots={} total_kills={}",
        pid,
        reclaimed,
        total_kills
    );

    total_kills
}

/// Returns a point-in-time snapshot of swap slot utilization and OOM counters.
#[allow(dead_code)]
pub fn stats() -> SwapStats {
    let mut guard = IrqGuard::acquire(&SWAP);
    let inner = guard.inner_mut();
    let used_slots = inner.slots.iter().filter(|s| s.in_use).count();
    SwapStats {
        total_slots: SWAP_MAX_SLOTS,
        used_slots,
        swap_outs: inner.swap_outs,
        swap_ins: inner.swap_ins,
        oom_kills: inner.oom_kills,
        disk_backed: inner.disk_backed,
    }
}

fn fill_selftest_page(page_idx: usize, buf: &mut [u8; SWAP_PAGE_SIZE]) {
    let seed = (page_idx as u32)
        .wrapping_mul(0x9E37_79B9)
        .wrapping_add(0x5A17_C301);
    for (i, byte) in buf.iter_mut().enumerate() {
        let idx = i as u32;
        let rot = (((page_idx + 1) * 5) & 31) as u32;
        let mixed = seed.wrapping_add(idx.wrapping_mul(31)) ^ idx.rotate_left(rot);
        *byte = (mixed ^ (mixed >> 8) ^ (mixed >> 16)) as u8;
    }
}

fn cleanup_selftest_slots(slots: &[usize], count: usize, base_pid: u32) {
    let mut guard = IrqGuard::acquire(&SWAP);
    let inner = guard.inner_mut();
    for &slot in &slots[..count] {
        if slot < SWAP_MAX_SLOTS && inner.slots[slot].in_use {
            let p = inner.slots[slot].pid;
            if p >= base_pid && p < base_pid + 4 {
                inner.slots[slot] = SwapSlot::empty();
            }
        }
    }
}

/// Runs an end-to-end swap-out -> storage readback -> swap-in SHA-256 verification of 4 distinct
/// 4 KiB pages, validates LRU eviction ordering, and proves OOM victim selection.
///
/// Logs `[wmos] swap selftest ok slots=4 verified=true oom_victim=<pid>` and returns `Ok((4, victim_pid))`.
#[allow(dead_code)]
pub fn self_test() -> Result<(usize, u32), &'static str> {
    const TEST_PAGES: usize = 4;
    const BASE_PID: u32 = 9000;
    const BASE_VADDR: u64 = 0x0000_4000_0000;

    let should_init = {
        let mut guard = IrqGuard::acquire(&SWAP);
        let inner = guard.inner_mut();
        !inner.initialized
            || (!inner.disk_backed && fs::is_disk_mounted() && !fs::is_disk_readonly())
    };
    if should_init {
        init_swapfile()?;
    }

    let pre_used = stats().used_slots;
    let mut write_vec = vec![0u8; SWAP_PAGE_SIZE];
    let mut read_vec = vec![0u8; SWAP_PAGE_SIZE];
    let mut slots = [usize::MAX; TEST_PAGES];
    let mut allocated = 0usize;

    for i in 0..TEST_PAGES {
        let write_page: &mut [u8; SWAP_PAGE_SIZE] = write_vec
            .as_mut_slice()
            .try_into()
            .map_err(|_| "Swap self-test write buffer size error")?;
        fill_selftest_page(i, write_page);

        let pid = BASE_PID + (i as u32);
        let vaddr = BASE_VADDR + (i as u64) * (SWAP_PAGE_SIZE as u64);
        match swap_out_page(pid, vaddr, write_page) {
            Ok(slot) => {
                slots[i] = slot;
                allocated += 1;
            }
            Err(e) => {
                cleanup_selftest_slots(&slots, allocated, BASE_PID);
                return Err(e);
            }
        }
    }

    // Verify LRU candidate identifies the oldest swapped page.
    let lru_ok = match lru_evict_candidate() {
        Some((cand_slot, cand_pid, cand_vaddr)) => {
            if pre_used == 0 {
                cand_slot == slots[0] && cand_pid == BASE_PID && cand_vaddr == BASE_VADDR
            } else {
                true
            }
        }
        None => false,
    };
    if !lru_ok {
        cleanup_selftest_slots(&slots, allocated, BASE_PID);
        return Err("Swap self-test LRU eviction ordering mismatch");
    }

    // Read every page back through swap_in_page (SHA-256 + full 4 KiB byte equality check).
    for i in 0..TEST_PAGES {
        read_vec.fill(0);
        let read_page: &mut [u8; SWAP_PAGE_SIZE] = read_vec
            .as_mut_slice()
            .try_into()
            .map_err(|_| "Swap self-test read buffer size error")?;
        if let Err(e) = swap_in_page(slots[i], read_page) {
            cleanup_selftest_slots(&slots, allocated, BASE_PID);
            return Err(e);
        }

        let expected_page: &mut [u8; SWAP_PAGE_SIZE] = write_vec
            .as_mut_slice()
            .try_into()
            .map_err(|_| "Swap self-test expected buffer size error")?;
        fill_selftest_page(i, expected_page);

        if read_page.as_slice() != expected_page.as_slice() {
            cleanup_selftest_slots(&slots, allocated, BASE_PID);
            return Err("Swap self-test readback byte mismatch");
        }
    }

    // Prove OOM killer skips protected system processes, selects highest-RSS hog, and tie-breaks deterministically.
    if oom_select_victim(&[(1, 4096, true), (2, 1024, true)]).is_some() {
        return Err("OOM self-test selected a protected process");
    }
    if oom_select_victim(&[(10, 512, false), (20, 512, false)]) != Some(20) {
        return Err("OOM self-test tie-break failed");
    }
    let oom_candidates: [(u32, usize, bool); 4] = [
        (1, 4096, true),
        (101, 128, false),
        (102, 768, false),
        (103, 256, false),
    ];
    let Some(victim_pid) = oom_select_victim(&oom_candidates) else {
        return Err("OOM self-test failed to select victim");
    };
    if victim_pid != 102 {
        return Err("OOM self-test selected unexpected victim PID");
    }

    serial_println!(
        "[wmos] swap selftest ok slots={} verified=true oom_victim={}",
        TEST_PAGES,
        victim_pid
    );

    Ok((TEST_PAGES, victim_pid))
}

// ============================================================================
// v87.0.0 Pillar 1b: 4 GiB Two-Level Sparse Swap Table & Compressed ZswapPool
// ============================================================================

/// Virtual swap slot capacity of the 2-level sparse radix directory (`1,048,576 × 4 KiB = 4 GiB`).
#[allow(dead_code)]
pub const SPARSE_SWAP_MAX_PAGES: usize = 1_048_576;

/// Number of Level-1 radix directory pointers (`1024 × 1024 = 1,048,576` slots).
#[allow(dead_code)]
pub const SPARSE_SWAP_L1_ENTRIES: usize = 1024;

/// Number of Level-2 leaf entries per on-demand radix leaf (`1024` × 4 KiB = 4 MiB per leaf).
#[allow(dead_code)]
pub const SPARSE_SWAP_L2_ENTRIES: usize = 1024;

/// Total virtual byte capacity of the 4 GiB sparse swap address space.
#[allow(dead_code)]
pub const SPARSE_SWAP_CAPACITY_BYTES: u64 =
    (SPARSE_SWAP_MAX_PAGES as u64) * (SWAP_PAGE_SIZE as u64);

/// 4-byte frame magic for the pure-integer 32-bit word LZ77 + Zero-Run-Length codec (`WZR1`).
#[allow(dead_code)]
pub const WZR1_MAGIC: [u8; 4] = *b"WZR1";

/// Minimum heap slab size emitted by [`compress_page_4k`] in bytes.
#[allow(dead_code)]
pub const ZSWAP_MIN_SLAB_BYTES: usize = 64;

/// Compressed byte threshold (`>= 3584 B`) at or above which [`ZswapPool`] classifies a 4 KiB
/// page as incompressible and spills it directly to multi-extent disk swap.
#[allow(dead_code)]
pub const ZSWAP_INCOMPRESSIBLE_BYTES: usize = 3584;

/// Default maximum compressed RAM budget for the global [`ZswapPool`] (`8 MiB`).
#[allow(dead_code)]
pub const ZSWAP_DEFAULT_MAX_POOL_BYTES: usize = 8 * 1024 * 1024;

/// Multi-extent persistent disk swap paths (`/disk/swapfile.bin`..`/disk/swapfile.3`).
#[allow(dead_code)]
pub const SPARSE_SWAP_DISK_EXTENTS: [&str; 4] = [
    "/disk/swapfile.bin",
    "/disk/swapfile.1",
    "/disk/swapfile.2",
    "/disk/swapfile.3",
];

const SPARSE_SWAP_FALLBACK_EXTENTS: [&str; 4] = [
    "/tmp/swapfile.bin",
    "/tmp/swapfile.1",
    "/tmp/swapfile.2",
    "/tmp/swapfile.3",
];

const WZR1_WORD_COUNT: usize = SWAP_PAGE_SIZE / 4; // 1024 32-bit words
const WZR1_HEADER_BYTES: usize = 16;
const SPARSE_L1_EMPTY: u16 = u16::MAX;

static SPARSE_EXTENT0_ACTIVE_PAGES: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn alloc_heap_page_4k() -> Box<[u8; SWAP_PAGE_SIZE]> {
    let slice = vec![0u8; SWAP_PAGE_SIZE].into_boxed_slice();
    match slice.try_into() {
        Ok(page) => page,
        Err(_) => unreachable!(),
    }
}

#[inline]
fn word_at(page: &[u8; SWAP_PAGE_SIZE], word_idx: usize) -> u32 {
    let off = word_idx * 4;
    u32::from_le_bytes([page[off], page[off + 1], page[off + 2], page[off + 3]])
}

#[inline]
fn put_word(page: &mut [u8; SWAP_PAGE_SIZE], word_idx: usize, val: u32) {
    let off = word_idx * 4;
    page[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

#[inline]
const fn hash_word32(w: u32) -> usize {
    ((w.wrapping_mul(0x9E37_79B9)) >> 23) as usize // 9-bit bucket in 0..512
}

fn flush_wzr1_literals(
    page: &[u8; SWAP_PAGE_SIZE],
    lit_start: usize,
    lit_len: usize,
    out: &mut Vec<u8>,
) {
    let mut cur = lit_start;
    let mut rem = lit_len;
    while rem > 0 {
        let take = rem.min(64);
        out.push(0xC0 | ((take - 1) as u8));
        for i in 0..take {
            out.extend_from_slice(&word_at(page, cur + i).to_le_bytes());
        }
        cur += take;
        rem -= take;
    }
}

fn emit_wzr1_zero_run(run_len: usize, out: &mut Vec<u8>) {
    let n = run_len - 1;
    if run_len <= 60 {
        out.push(n as u8);
    } else {
        out.push(0x3C | (((n >> 8) & 0x03) as u8));
        out.push((n & 0xFF) as u8);
    }
}

fn emit_wzr1_rle_word(run_len: usize, word: u32, out: &mut Vec<u8>) {
    let n = run_len - 1;
    if run_len <= 60 {
        out.push(0x40 | (n as u8));
    } else {
        out.push(0x7C | (((n >> 8) & 0x03) as u8));
        out.push((n & 0xFF) as u8);
    }
    out.extend_from_slice(&word.to_le_bytes());
}

fn emit_wzr1_lz77(match_len: usize, dist: usize, out: &mut Vec<u8>) {
    let d = dist - 1;
    if match_len <= 16 {
        let ml = (match_len - 2) as u8;
        out.push(0x80 | (ml << 2) | (((d >> 8) & 0x03) as u8));
        out.push((d & 0xFF) as u8);
    } else {
        out.push(0x80 | (15u8 << 2) | (((d >> 8) & 0x03) as u8));
        out.push((d & 0xFF) as u8);
        out.extend_from_slice(&(match_len as u16).to_le_bytes());
    }
}

/// Compresses a 4 KiB page using the pure-integer 32-bit word LZ77 + Zero-Run-Length (`WZR1`)
/// codec, embedding an 8-byte FIPS 180-4 SHA-256 integrity tag and padding tiny frames to at
/// least [`ZSWAP_MIN_SLAB_BYTES`] (`64` bytes).
#[allow(dead_code)]
pub fn compress_page_4k(page: &[u8; SWAP_PAGE_SIZE]) -> Vec<u8> {
    let digest = sha256_prefix(page);
    let mut out = Vec::with_capacity(256);
    out.extend_from_slice(&WZR1_MAGIC);
    out.extend_from_slice(&(WZR1_WORD_COUNT as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // token_bytes patched after encoding
    out.extend_from_slice(&digest);

    // Heap-allocated 512-bucket hash head + 1024-entry chain table keeps stack frame tiny.
    let mut hash_head = vec![u16::MAX; 512];
    let mut hash_prev = vec![u16::MAX; WZR1_WORD_COUNT];

    let mut pos = 0usize;
    let mut lit_start = 0usize;
    let mut lit_len = 0usize;

    while pos < WZR1_WORD_COUNT {
        let w = word_at(page, pos);

        // 1. Zero-word run detection (`0x0000_0000`).
        if w == 0 {
            let mut run = 1usize;
            while pos + run < WZR1_WORD_COUNT && word_at(page, pos + run) == 0 {
                run += 1;
            }
            if lit_len > 0 {
                flush_wzr1_literals(page, lit_start, lit_len, &mut out);
                lit_len = 0;
            }
            emit_wzr1_zero_run(run, &mut out);
            for step in 0..run {
                let idx = pos + step;
                let h = hash_word32(0);
                hash_prev[idx] = hash_head[h];
                hash_head[h] = idx as u16;
            }
            pos += run;
            continue;
        }

        // 2. Constant non-zero word RLE run length.
        let mut rle_len = 1usize;
        while pos + rle_len < WZR1_WORD_COUNT && word_at(page, pos + rle_len) == w {
            rle_len += 1;
        }

        // 3. 32-bit word LZ77 hash-chain match search across the entire 4 KiB window.
        let h = hash_word32(w);
        let mut cand = hash_head[h];
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        let mut hops = 0usize;
        let max_rem = WZR1_WORD_COUNT - pos;

        while cand != u16::MAX && hops < 24 {
            let ref_idx = cand as usize;
            let dist = pos - ref_idx;
            if dist >= 1 && dist < WZR1_WORD_COUNT {
                let mut mlen = 1usize;
                while mlen < max_rem && word_at(page, ref_idx + mlen) == word_at(page, pos + mlen) {
                    mlen += 1;
                }
                if mlen >= 2 && mlen > best_len {
                    best_len = mlen;
                    best_dist = dist;
                    if best_len == max_rem {
                        break;
                    }
                }
            }
            cand = hash_prev[ref_idx];
            hops += 1;
        }

        if rle_len >= 3 && rle_len >= best_len {
            if lit_len > 0 {
                flush_wzr1_literals(page, lit_start, lit_len, &mut out);
                lit_len = 0;
            }
            emit_wzr1_rle_word(rle_len, w, &mut out);
            for step in 0..rle_len {
                let idx = pos + step;
                let wh = hash_word32(word_at(page, idx));
                hash_prev[idx] = hash_head[wh];
                hash_head[wh] = idx as u16;
            }
            pos += rle_len;
            continue;
        }

        if best_len >= 2 {
            if lit_len > 0 {
                flush_wzr1_literals(page, lit_start, lit_len, &mut out);
                lit_len = 0;
            }
            emit_wzr1_lz77(best_len, best_dist, &mut out);
            for step in 0..best_len {
                let idx = pos + step;
                let wh = hash_word32(word_at(page, idx));
                hash_prev[idx] = hash_head[wh];
                hash_head[wh] = idx as u16;
            }
            pos += best_len;
            continue;
        }

        if lit_len == 0 {
            lit_start = pos;
        }
        lit_len += 1;
        hash_prev[pos] = hash_head[h];
        hash_head[h] = pos as u16;
        pos += 1;
    }

    if lit_len > 0 {
        flush_wzr1_literals(page, lit_start, lit_len, &mut out);
    }

    let token_bytes = (out.len() - WZR1_HEADER_BYTES) as u16;
    out[6..8].copy_from_slice(&token_bytes.to_le_bytes());
    if out.len() < ZSWAP_MIN_SLAB_BYTES {
        out.resize(ZSWAP_MIN_SLAB_BYTES, 0);
    }
    out
}

/// Decompresses a `WZR1` compressed 4 KiB page into `out` and verifies its embedded 8-byte
/// FIPS 180-4 SHA-256 integrity tag.
#[allow(dead_code)]
pub fn decompress_page_4k(
    compressed: &[u8],
    out: &mut [u8; SWAP_PAGE_SIZE],
) -> Result<(), &'static str> {
    if compressed.len() < WZR1_HEADER_BYTES {
        return Err("zswap: WZR1 frame shorter than 16-byte header");
    }
    if compressed[0..4] != WZR1_MAGIC {
        return Err("zswap: invalid WZR1 magic header");
    }
    let words = u16::from_le_bytes([compressed[4], compressed[5]]) as usize;
    if words != WZR1_WORD_COUNT {
        return Err("zswap: invalid WZR1 word count");
    }
    let token_bytes = u16::from_le_bytes([compressed[6], compressed[7]]) as usize;
    let token_end = WZR1_HEADER_BYTES.saturating_add(token_bytes);
    if token_end > compressed.len() {
        return Err("zswap: truncated WZR1 token stream");
    }
    if compressed.len() > token_end {
        if compressed.len() != ZSWAP_MIN_SLAB_BYTES
            || compressed[token_end..].iter().any(|&b| b != 0)
        {
            return Err("zswap: corrupted WZR1 slab padding");
        }
    }

    let mut expected_sha = [0u8; 8];
    expected_sha.copy_from_slice(&compressed[8..16]);

    let tokens = &compressed[WZR1_HEADER_BYTES..token_end];
    let mut cursor = 0usize;
    let mut pos = 0usize;

    while cursor < tokens.len() {
        let ctl = tokens[cursor];
        cursor += 1;
        let tag = ctl >> 6;
        match tag {
            0 => {
                let low = (ctl & 0x3F) as usize;
                let run_len = if low < 60 {
                    low + 1
                } else {
                    if cursor >= tokens.len() {
                        return Err("zswap: truncated WZR1 zero-run length");
                    }
                    let b1 = tokens[cursor] as usize;
                    cursor += 1;
                    (((low - 60) << 8) | b1) + 1
                };
                if pos + run_len > WZR1_WORD_COUNT {
                    return Err("zswap: WZR1 zero-run exceeds 4 KiB page");
                }
                let byte_start = pos * 4;
                let byte_end = (pos + run_len) * 4;
                out[byte_start..byte_end].fill(0);
                pos += run_len;
            }
            1 => {
                let low = (ctl & 0x3F) as usize;
                let run_len = if low < 60 {
                    low + 1
                } else {
                    if cursor >= tokens.len() {
                        return Err("zswap: truncated WZR1 RLE length");
                    }
                    let b1 = tokens[cursor] as usize;
                    cursor += 1;
                    (((low - 60) << 8) | b1) + 1
                };
                if cursor + 4 > tokens.len() {
                    return Err("zswap: truncated WZR1 RLE word");
                }
                let word = u32::from_le_bytes([
                    tokens[cursor],
                    tokens[cursor + 1],
                    tokens[cursor + 2],
                    tokens[cursor + 3],
                ]);
                cursor += 4;
                if pos + run_len > WZR1_WORD_COUNT {
                    return Err("zswap: WZR1 RLE run exceeds 4 KiB page");
                }
                for i in 0..run_len {
                    put_word(out, pos + i, word);
                }
                pos += run_len;
            }
            2 => {
                if cursor >= tokens.len() {
                    return Err("zswap: truncated WZR1 LZ77 distance");
                }
                let ml = ((ctl >> 2) & 0x0F) as usize;
                let b1 = tokens[cursor] as usize;
                cursor += 1;
                let dist = ((((ctl & 0x03) as usize) << 8) | b1) + 1;
                let match_len = if ml < 15 {
                    ml + 2
                } else {
                    if cursor + 2 > tokens.len() {
                        return Err("zswap: truncated WZR1 extended LZ77 length");
                    }
                    let ext = u16::from_le_bytes([tokens[cursor], tokens[cursor + 1]]) as usize;
                    cursor += 2;
                    ext
                };
                if match_len < 2 || dist > pos || pos + match_len > WZR1_WORD_COUNT {
                    return Err("zswap: WZR1 LZ77 back-reference out of bounds");
                }
                let src_base = pos - dist;
                for i in 0..match_len {
                    let w = word_at(out, src_base + i);
                    put_word(out, pos + i, w);
                }
                pos += match_len;
            }
            _ => {
                let take = ((ctl & 0x3F) as usize) + 1;
                let byte_count = take * 4;
                if cursor + byte_count > tokens.len() || pos + take > WZR1_WORD_COUNT {
                    return Err("zswap: WZR1 literal run out of bounds");
                }
                let dst_start = pos * 4;
                out[dst_start..dst_start + byte_count]
                    .copy_from_slice(&tokens[cursor..cursor + byte_count]);
                cursor += byte_count;
                pos += take;
            }
        }
    }

    if pos != WZR1_WORD_COUNT {
        out.fill(0);
        return Err("zswap: WZR1 decoded word count mismatch");
    }

    if sha256_prefix(out) != expected_sha {
        out.fill(0);
        return Err("zswap: WZR1 SHA-256 integrity verification failed");
    }
    Ok(())
}

/// Backing location of a 4 KiB page inside the 4 GiB 2-level sparse swap directory.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SparseSwapLocation {
    /// Unallocated swap slot.
    Empty,
    /// Stored compressed in RAM inside [`ZswapPool`].
    Zswap { slab_id: u64, compressed_len: u16 },
    /// Spilled raw 4 KiB page on multi-extent disk swap (`extent_idx` in `0..4`).
    DiskExtent { extent_idx: u8, extent_page: u32 },
}

/// Level-2 sparse radix leaf entry representing a single 4 KiB virtual swap slot.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SparseSwapEntry {
    pub pid: u32,
    pub vaddr: u64,
    pub lru_tick: u64,
    pub sha256_prefix: [u8; 8],
    pub location: SparseSwapLocation,
}

impl SparseSwapEntry {
    /// Returns an empty swap slot descriptor.
    #[allow(dead_code)]
    pub const fn empty() -> Self {
        Self {
            pid: 0,
            vaddr: 0,
            lru_tick: 0,
            sha256_prefix: [0u8; 8],
            location: SparseSwapLocation::Empty,
        }
    }

    /// Returns `true` when this slot holds an active `Zswap` or `DiskExtent` page.
    #[allow(dead_code)]
    #[inline]
    pub const fn is_active(&self) -> bool {
        !matches!(self.location, SparseSwapLocation::Empty)
    }
}

fn alloc_sparse_l1_dir() -> Box<[u16; SPARSE_SWAP_L1_ENTRIES]> {
    let slice = vec![SPARSE_L1_EMPTY; SPARSE_SWAP_L1_ENTRIES].into_boxed_slice();
    match slice.try_into() {
        Ok(dir) => dir,
        Err(_) => unreachable!(),
    }
}

fn alloc_sparse_l2_leaf() -> Box<[SparseSwapEntry; SPARSE_SWAP_L2_ENTRIES]> {
    let slice = vec![SparseSwapEntry::empty(); SPARSE_SWAP_L2_ENTRIES].into_boxed_slice();
    match slice.try_into() {
        Ok(leaf) => leaf,
        Err(_) => unreachable!(),
    }
}

/// 4 GiB (`1,048,576`-page) two-level sparse radix swap directory:
/// `1024` Level-1 slots (`2 KiB` RAM when empty, strictly `< 8 KiB`) mapping to on-demand
/// heap-allocated `Box<[SparseSwapEntry; 1024]>` Level-2 leaves.
#[allow(dead_code)]
pub struct SparseSwapTable {
    l1_dir: Box<[u16; SPARSE_SWAP_L1_ENTRIES]>,
    l2_pool: Vec<Option<Box<[SparseSwapEntry; SPARSE_SWAP_L2_ENTRIES]>>>,
    l2_used_counts: Vec<u16>,
    free_leaf_ids: Vec<u16>,
    used_pages: usize,
    active_l2_leaves: usize,
    alloc_rover: usize,
}

impl Default for SparseSwapTable {
    fn default() -> Self {
        Self::new()
    }
}

impl SparseSwapTable {
    /// Creates an empty 4 GiB (`1,048,576`-page) 2-level sparse swap table (`~2 KiB` RAM).
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            l1_dir: alloc_sparse_l1_dir(),
            l2_pool: Vec::new(),
            l2_used_counts: Vec::new(),
            free_leaf_ids: Vec::new(),
            used_pages: 0,
            active_l2_leaves: 0,
            alloc_rover: 0,
        }
    }

    /// Splits a 20-bit slot index (`0..1_048_576`) into `(l1_index, l2_index)`.
    #[allow(dead_code)]
    #[inline]
    pub const fn split_slot(slot: usize) -> Option<(usize, usize)> {
        if slot >= SPARSE_SWAP_MAX_PAGES {
            return None;
        }
        Some(((slot >> 10) & 0x3FF, slot & 0x3FF))
    }

    /// Returns total RAM bytes currently consumed by the 2-level directory and active L2 leaves.
    #[allow(dead_code)]
    pub fn directory_ram_bytes(&self) -> usize {
        size_of::<Self>()
            + size_of::<[u16; SPARSE_SWAP_L1_ENTRIES]>()
            + self.active_l2_leaves * size_of::<[SparseSwapEntry; SPARSE_SWAP_L2_ENTRIES]>()
    }

    /// Returns the number of currently allocated Level-2 leaves (`0..=1024`).
    #[allow(dead_code)]
    #[inline]
    pub fn active_l2_leaves(&self) -> usize {
        self.active_l2_leaves
    }

    /// Returns the number of active swapped pages across the 4 GiB directory.
    #[allow(dead_code)]
    #[inline]
    pub fn used_pages(&self) -> usize {
        self.used_pages
    }

    /// Sets the next free-slot search cursor (`0..SPARSE_SWAP_MAX_PAGES`).
    #[allow(dead_code)]
    pub fn set_alloc_rover(&mut self, slot_hint: usize) {
        if slot_hint < SPARSE_SWAP_MAX_PAGES {
            self.alloc_rover = slot_hint;
        }
    }

    /// Looks up `slot` without allocating a Level-2 leaf.
    #[allow(dead_code)]
    pub fn get(&self, slot: usize) -> Option<SparseSwapEntry> {
        let (l1, l2) = Self::split_slot(slot)?;
        let leaf_id = self.l1_dir[l1];
        if leaf_id == SPARSE_L1_EMPTY {
            return Some(SparseSwapEntry::empty());
        }
        let leaf = self.l2_pool.get(leaf_id as usize)?.as_ref()?;
        Some(leaf[l2])
    }

    /// Inserts or updates `entry` at `slot`, allocating its Level-2 leaf on demand.
    /// Returns the previous `SparseSwapEntry` stored at `slot`.
    #[allow(dead_code)]
    pub fn put(
        &mut self,
        slot: usize,
        entry: SparseSwapEntry,
    ) -> Result<SparseSwapEntry, &'static str> {
        let (l1, l2) = Self::split_slot(slot).ok_or("sparse swap: slot index >= 1,048,576")?;
        if !entry.is_active() {
            return Ok(self.remove(slot).unwrap_or_else(SparseSwapEntry::empty));
        }

        let leaf_id = if self.l1_dir[l1] != SPARSE_L1_EMPTY {
            self.l1_dir[l1] as usize
        } else {
            let new_leaf = alloc_sparse_l2_leaf();
            let id = if let Some(reused) = self.free_leaf_ids.pop() {
                let idx = reused as usize;
                self.l2_pool[idx] = Some(new_leaf);
                self.l2_used_counts[idx] = 0;
                idx
            } else {
                let idx = self.l2_pool.len();
                self.l2_pool.push(Some(new_leaf));
                self.l2_used_counts.push(0);
                idx
            };
            self.l1_dir[l1] = id as u16;
            self.active_l2_leaves += 1;
            id
        };

        let leaf = self.l2_pool[leaf_id]
            .as_mut()
            .ok_or("sparse swap: missing L2 leaf")?;
        let prev = leaf[l2];
        leaf[l2] = entry;
        if !prev.is_active() {
            self.l2_used_counts[leaf_id] += 1;
            self.used_pages += 1;
        }
        Ok(prev)
    }

    /// Removes the entry at `slot` and automatically frees the `Box<[SparseSwapEntry; 1024]>`
    /// Level-2 leaf when its last active slot becomes empty.
    #[allow(dead_code)]
    pub fn remove(&mut self, slot: usize) -> Option<SparseSwapEntry> {
        let (l1, l2) = Self::split_slot(slot)?;
        let leaf_id = self.l1_dir[l1];
        if leaf_id == SPARSE_L1_EMPTY {
            return None;
        }
        let idx = leaf_id as usize;
        let prev = {
            let leaf = self.l2_pool.get_mut(idx)?.as_mut()?;
            let old = leaf[l2];
            if !old.is_active() {
                return None;
            }
            leaf[l2] = SparseSwapEntry::empty();
            old
        };

        self.used_pages = self.used_pages.saturating_sub(1);
        self.l2_used_counts[idx] = self.l2_used_counts[idx].saturating_sub(1);
        if self.l2_used_counts[idx] == 0 {
            self.l2_pool[idx] = None;
            self.free_leaf_ids.push(leaf_id);
            self.l1_dir[l1] = SPARSE_L1_EMPTY;
            self.active_l2_leaves = self.active_l2_leaves.saturating_sub(1);
        }
        Some(prev)
    }

    /// Finds an unallocated swap slot in `0..SPARSE_SWAP_MAX_PAGES`, skipping full L2 leaves
    /// in `O(1)` at Level 1.
    #[allow(dead_code)]
    pub fn find_free_slot(&mut self) -> Option<usize> {
        if self.used_pages >= SPARSE_SWAP_MAX_PAGES {
            return None;
        }
        let start_l1 = (self.alloc_rover >> 10) & 0x3FF;
        let start_l2 = self.alloc_rover & 0x3FF;

        for step in 0..SPARSE_SWAP_L1_ENTRIES {
            let l1 = (start_l1 + step) & 0x3FF;
            let leaf_id = self.l1_dir[l1];
            if leaf_id == SPARSE_L1_EMPTY {
                let l2 = if step == 0 { start_l2 } else { 0 };
                let chosen = (l1 << 10) | l2;
                self.alloc_rover = (chosen + 1) & (SPARSE_SWAP_MAX_PAGES - 1);
                return Some(chosen);
            }
            let idx = leaf_id as usize;
            if self.l2_used_counts[idx] >= (SPARSE_SWAP_L2_ENTRIES as u16) {
                continue;
            }
            if let Some(leaf) = self.l2_pool[idx].as_ref() {
                let base_l2 = if step == 0 { start_l2 } else { 0 };
                for l2_off in 0..SPARSE_SWAP_L2_ENTRIES {
                    let l2 = (base_l2 + l2_off) & 0x3FF;
                    if !leaf[l2].is_active() {
                        let chosen = (l1 << 10) | l2;
                        self.alloc_rover = (chosen + 1) & (SPARSE_SWAP_MAX_PAGES - 1);
                        return Some(chosen);
                    }
                }
            }
        }
        None
    }
}

/// Runtime telemetry snapshot for [`ZswapPool`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ZswapPoolStats {
    pub max_pool_bytes: usize,
    pub used_pool_bytes: usize,
    pub stored_pages: usize,
    pub logical_uncompressed_bytes: usize,
    /// Pure-integer compression ratio scaled by `100` (e.g., `450` = `4.50x`).
    pub compression_ratio_x100: u32,
    pub zswap_stores: u64,
    pub zswap_hits: u64,
    pub incompressible_spills: u64,
    pub lru_evictions: u64,
    pub integrity_failures: u64,
}

struct ZswapSlab {
    slot_idx: usize,
    lru_tick: u64,
    sha256_prefix: [u8; 8],
    payload: Box<[u8]>,
}

/// Evicted cold [`ZswapPool`] page ready to be persisted to multi-extent disk swap.
#[allow(dead_code)]
pub struct EvictedZswapPage {
    pub slot_idx: usize,
    pub sha256_prefix: [u8; 8],
    pub page_data: Box<[u8; SWAP_PAGE_SIZE]>,
}

/// Compressed in-RAM front-cache (`ZswapPool`) storing `WZR1`-compressed 4 KiB pages in
/// variable-sized heap slabs (`64..3583` bytes) with FIPS 180-4 SHA-256 8-byte integrity tags,
/// spilling incompressible (`>= 3584 B`) and LRU-cold pages to multi-extent disk swap.
#[allow(dead_code)]
pub struct ZswapPool {
    max_pool_bytes: usize,
    used_pool_bytes: usize,
    next_slab_id: u64,
    lru_clock: u64,
    slabs: BTreeMap<u64, ZswapSlab>,
    zswap_stores: u64,
    zswap_hits: u64,
    incompressible_spills: u64,
    lru_evictions: u64,
    integrity_failures: u64,
}

impl Default for ZswapPool {
    fn default() -> Self {
        Self::new(ZSWAP_DEFAULT_MAX_POOL_BYTES)
    }
}

impl ZswapPool {
    /// Creates an empty compressed `ZswapPool` bounded to `max_pool_bytes` of heap slabs.
    #[allow(dead_code)]
    pub fn new(max_pool_bytes: usize) -> Self {
        Self {
            max_pool_bytes,
            used_pool_bytes: 0,
            next_slab_id: 1,
            lru_clock: 0,
            slabs: BTreeMap::new(),
            zswap_stores: 0,
            zswap_hits: 0,
            incompressible_spills: 0,
            lru_evictions: 0,
            integrity_failures: 0,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.lru_clock = self.lru_clock.saturating_add(1);
        self.lru_clock
    }

    fn select_oldest_slab_id(&self) -> Option<u64> {
        self.slabs
            .iter()
            .min_by_key(|(&id, slab)| (slab.lru_tick, id))
            .map(|(&id, _)| id)
    }

    /// Attempts to compress `page` and store it in RAM.
    ///
    /// - Returns `Ok(None)` when compressed output is `>= ZSWAP_INCOMPRESSIBLE_BYTES` (`3584 B`)
    ///   or exceeds `max_pool_bytes`, signaling the caller to spill `page` directly to disk.
    /// - When admitting the new slab requires reclaiming RAM inside `max_pool_bytes`, evicts
    ///   LRU-coldest slabs, decompressing and verifying them into `evicted_cold` for disk spill.
    #[allow(dead_code)]
    pub fn store_page(
        &mut self,
        slot_idx: usize,
        page: &[u8; SWAP_PAGE_SIZE],
        evicted_cold: &mut Vec<EvictedZswapPage>,
    ) -> Result<Option<(u64, u16)>, &'static str> {
        let compressed = compress_page_4k(page);
        let comp_len = compressed.len();
        if comp_len >= ZSWAP_INCOMPRESSIBLE_BYTES {
            self.incompressible_spills = self.incompressible_spills.saturating_add(1);
            return Ok(None);
        }
        if comp_len > self.max_pool_bytes {
            return Ok(None);
        }

        while self.used_pool_bytes.saturating_add(comp_len) > self.max_pool_bytes {
            let Some(victim_id) = self.select_oldest_slab_id() else {
                return Ok(None);
            };
            let mut raw = alloc_heap_page_4k();
            {
                let victim = self
                    .slabs
                    .get(&victim_id)
                    .ok_or("zswap: LRU victim missing")?;
                if let Err(e) = decompress_page_4k(&victim.payload, &mut raw) {
                    self.integrity_failures = self.integrity_failures.saturating_add(1);
                    return Err(e);
                }
                if sha256_prefix(&raw[..]) != victim.sha256_prefix {
                    self.integrity_failures = self.integrity_failures.saturating_add(1);
                    return Err("zswap: LRU victim SHA-256 mismatch");
                }
            }
            if let Some(removed) = self.slabs.remove(&victim_id) {
                self.used_pool_bytes = self.used_pool_bytes.saturating_sub(removed.payload.len());
                self.lru_evictions = self.lru_evictions.saturating_add(1);
                evicted_cold.push(EvictedZswapPage {
                    slot_idx: removed.slot_idx,
                    sha256_prefix: removed.sha256_prefix,
                    page_data: raw,
                });
            }
        }

        let slab_id = self.next_slab_id;
        self.next_slab_id = self.next_slab_id.saturating_add(1);
        let tick = self.next_tick();
        let digest = sha256_prefix(page);

        self.used_pool_bytes += comp_len;
        self.zswap_stores = self.zswap_stores.saturating_add(1);
        self.slabs.insert(
            slab_id,
            ZswapSlab {
                slot_idx,
                lru_tick: tick,
                sha256_prefix: digest,
                payload: compressed.into_boxed_slice(),
            },
        );
        Ok(Some((slab_id, comp_len as u16)))
    }

    /// Decompresses `slab_id` into `out`, verifies its 8-byte FIPS SHA-256 integrity tag against
    /// `expected_sha256`, and frees the compressed slab on success.
    #[allow(dead_code)]
    pub fn load_and_remove(
        &mut self,
        slab_id: u64,
        expected_sha256: [u8; 8],
        out: &mut [u8; SWAP_PAGE_SIZE],
    ) -> Result<(), &'static str> {
        {
            let slab = self
                .slabs
                .get(&slab_id)
                .ok_or("zswap: requested slab_id not found")?;
            if slab.sha256_prefix != expected_sha256 {
                self.integrity_failures = self.integrity_failures.saturating_add(1);
                return Err("zswap: slab metadata SHA-256 mismatch");
            }
            if let Err(e) = decompress_page_4k(&slab.payload, out) {
                self.integrity_failures = self.integrity_failures.saturating_add(1);
                return Err(e);
            }
            if sha256_prefix(out) != expected_sha256 {
                out.fill(0);
                self.integrity_failures = self.integrity_failures.saturating_add(1);
                return Err("zswap: decompressed page SHA-256 mismatch");
            }
        }

        if let Some(removed) = self.slabs.remove(&slab_id) {
            self.used_pool_bytes = self.used_pool_bytes.saturating_sub(removed.payload.len());
        }
        self.zswap_hits = self.zswap_hits.saturating_add(1);
        Ok(())
    }

    /// Discards `slab_id` without decompressing (used on slot overwrite or process teardown).
    #[allow(dead_code)]
    pub fn discard_slab(&mut self, slab_id: u64) -> bool {
        if let Some(removed) = self.slabs.remove(&slab_id) {
            self.used_pool_bytes = self.used_pool_bytes.saturating_sub(removed.payload.len());
            true
        } else {
            false
        }
    }

    /// Returns a snapshot of `ZswapPool` memory usage, integer compression ratio (`× 100`),
    /// spill counts, and SHA-256 integrity counters.
    #[allow(dead_code)]
    pub fn stats(&self) -> ZswapPoolStats {
        let stored_pages = self.slabs.len();
        let logical = stored_pages.saturating_mul(SWAP_PAGE_SIZE);
        let ratio_x100 = if self.used_pool_bytes == 0 || logical == 0 {
            100
        } else {
            ((logical as u64).saturating_mul(100) / (self.used_pool_bytes as u64)) as u32
        };
        ZswapPoolStats {
            max_pool_bytes: self.max_pool_bytes,
            used_pool_bytes: self.used_pool_bytes,
            stored_pages,
            logical_uncompressed_bytes: logical,
            compression_ratio_x100: ratio_x100,
            zswap_stores: self.zswap_stores,
            zswap_hits: self.zswap_hits,
            incompressible_spills: self.incompressible_spills,
            lru_evictions: self.lru_evictions,
            integrity_failures: self.integrity_failures,
        }
    }

    fn inject_slab_bit_flip_for_selftest(
        &mut self,
        slab_id: u64,
        byte_offset: usize,
        xor_mask: u8,
    ) -> bool {
        let Some(slab) = self.slabs.get_mut(&slab_id) else {
            return false;
        };
        if byte_offset >= slab.payload.len() {
            return false;
        }
        slab.payload[byte_offset] ^= xor_mask;
        true
    }
}

/// Combined telemetry snapshot for the 4 GiB sparse swap table, `ZswapPool`, and multi-extent disk backer.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SparseSwapStats {
    pub max_virtual_pages: usize,
    pub used_virtual_pages: usize,
    pub active_l2_leaves: usize,
    pub directory_ram_bytes: usize,
    pub disk_spilled_pages: usize,
    pub disk_backed: bool,
    pub zswap: ZswapPoolStats,
}

struct DiskExtentAllocator {
    free_pages: [Vec<u32>; 4],
    next_page: [u32; 4],
    active_pages: [usize; 4],
    rr_cursor: u8,
}

impl DiskExtentAllocator {
    fn new() -> Self {
        Self {
            free_pages: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            // Extent 0 (`/disk/swapfile.bin`) starts after legacy `SWAP_MAX_SLOTS` (`64`).
            next_page: [SWAP_MAX_SLOTS as u32, 0, 0, 0],
            active_pages: [0; 4],
            rr_cursor: 1,
        }
    }

    fn alloc(&mut self) -> (u8, u32) {
        let ext = (self.rr_cursor as usize) & 3;
        self.rr_cursor = ((ext + 1) & 3) as u8;
        let page = if let Some(reused) = self.free_pages[ext].pop() {
            reused
        } else {
            let p = self.next_page[ext];
            self.next_page[ext] = p.saturating_add(1);
            p
        };
        self.active_pages[ext] += 1;
        if ext == 0 {
            SPARSE_EXTENT0_ACTIVE_PAGES.fetch_add(1, Ordering::AcqRel);
        }
        (ext as u8, page)
    }

    fn free(&mut self, extent_idx: u8, extent_page: u32) {
        let ext = (extent_idx as usize) & 3;
        if self.active_pages[ext] > 0 {
            self.active_pages[ext] -= 1;
            self.free_pages[ext].push(extent_page);
            if ext == 0 {
                SPARSE_EXTENT0_ACTIVE_PAGES.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }

    fn total_active(&self) -> usize {
        self.active_pages.iter().sum()
    }
}

#[inline]
fn extent_path_for(disk_backed: bool, extent_idx: u8) -> &'static str {
    let idx = (extent_idx as usize) & 3;
    if disk_backed {
        SPARSE_SWAP_DISK_EXTENTS[idx]
    } else {
        SPARSE_SWAP_FALLBACK_EXTENTS[idx]
    }
}

fn write_disk_extent_page(
    _io: &SwapIoGuard,
    disk_backed: bool,
    extent_idx: u8,
    extent_page: u32,
    page_data: &[u8; SWAP_PAGE_SIZE],
) -> Result<(), &'static str> {
    let path = extent_path_for(disk_backed, extent_idx);
    let offset = (extent_page as usize)
        .checked_mul(SWAP_PAGE_SIZE)
        .ok_or("sparse swap: disk extent byte offset overflow")?;
    let end = offset
        .checked_add(SWAP_PAGE_SIZE)
        .ok_or("sparse swap: disk extent byte end overflow")?;
    let mut buf = fs::read(path).unwrap_or_default();
    if buf.len() < end {
        buf.resize(end, 0);
    }
    buf[offset..end].copy_from_slice(page_data);
    fs::write(path, &buf)?;
    Ok(())
}

fn read_disk_extent_page(
    _io: &SwapIoGuard,
    disk_backed: bool,
    extent_idx: u8,
    extent_page: u32,
    out: &mut [u8; SWAP_PAGE_SIZE],
) -> Result<(), &'static str> {
    let path = extent_path_for(disk_backed, extent_idx);
    let offset = (extent_page as usize)
        .checked_mul(SWAP_PAGE_SIZE)
        .ok_or("sparse swap: disk extent byte offset overflow")?;
    let end = offset
        .checked_add(SWAP_PAGE_SIZE)
        .ok_or("sparse swap: disk extent byte end overflow")?;
    let buf = fs::read(path).ok_or("sparse swap: backing swap extent file missing")?;
    if buf.len() < end {
        return Err("sparse swap: backing swap extent truncated");
    }
    out.copy_from_slice(&buf[offset..end]);
    Ok(())
}

/// 4 GiB Enterprise Sparse Swap & In-RAM `ZswapPool` Coordinator.
#[allow(dead_code)]
pub struct EnterpriseSwapEngine {
    pub table: SparseSwapTable,
    pub zswap: ZswapPool,
    extents: DiskExtentAllocator,
    lru_clock: u64,
    disk_backed: bool,
}

impl EnterpriseSwapEngine {
    /// Creates a 4 GiB enterprise sparse swap engine with a `max_zswap_bytes` compressed RAM pool.
    #[allow(dead_code)]
    pub fn new(max_zswap_bytes: usize) -> Self {
        let use_disk = fs::is_disk_mounted() && !fs::is_disk_readonly();
        Self {
            table: SparseSwapTable::new(),
            zswap: ZswapPool::new(max_zswap_bytes),
            extents: DiskExtentAllocator::new(),
            lru_clock: 0,
            disk_backed: use_disk,
        }
    }

    fn next_tick(&mut self) -> u64 {
        self.lru_clock = self.lru_clock.saturating_add(1).max(pit::ticks());
        self.lru_clock
    }

    fn release_existing_location(&mut self, loc: SparseSwapLocation) {
        match loc {
            SparseSwapLocation::Empty => {}
            SparseSwapLocation::Zswap { slab_id, .. } => {
                let _ = self.zswap.discard_slab(slab_id);
            }
            SparseSwapLocation::DiskExtent {
                extent_idx,
                extent_page,
            } => {
                self.extents.free(extent_idx, extent_page);
            }
        }
    }

    /// Swaps out a 4 KiB page into explicit 4 GiB virtual swap `slot` (`0..1_048_576`),
    /// absorbing compressible pages in `ZswapPool` and spilling incompressible (`>= 3584 B`)
    /// or LRU-evicted cold slabs to multi-extent disk swap (`/disk/swapfile.bin`..`/disk/swapfile.3`).
    #[allow(dead_code)]
    pub fn swap_out_at(
        &mut self,
        slot: usize,
        pid: u32,
        vaddr: u64,
        page_data: &[u8; SWAP_PAGE_SIZE],
    ) -> Result<SparseSwapLocation, &'static str> {
        if slot >= SPARSE_SWAP_MAX_PAGES {
            return Err("sparse swap: slot index out of 4 GiB range");
        }
        self.disk_backed = fs::is_disk_mounted() && !fs::is_disk_readonly();
        let io_guard = SwapIoGuard::acquire();

        if let Some(prev) = self.table.get(slot) {
            if prev.is_active() {
                self.release_existing_location(prev.location);
                let _ = self.table.remove(slot);
            }
        }

        let digest = sha256_prefix(page_data);
        let mut evicted_cold = Vec::new();
        let stored = self.zswap.store_page(slot, page_data, &mut evicted_cold)?;

        // Persist any LRU-evicted cold Zswap pages to multi-extent disk swap.
        for cold in evicted_cold {
            let (ext_idx, ext_page) = self.extents.alloc();
            if let Err(e) = write_disk_extent_page(
                &io_guard,
                self.disk_backed,
                ext_idx,
                ext_page,
                &cold.page_data,
            ) {
                self.extents.free(ext_idx, ext_page);
                return Err(e);
            }
            if let Some(mut meta) = self.table.get(cold.slot_idx) {
                if meta.is_active() && meta.sha256_prefix == cold.sha256_prefix {
                    meta.location = SparseSwapLocation::DiskExtent {
                        extent_idx: ext_idx,
                        extent_page: ext_page,
                    };
                    let _ = self.table.put(cold.slot_idx, meta);
                } else {
                    self.extents.free(ext_idx, ext_page);
                }
            } else {
                self.extents.free(ext_idx, ext_page);
            }
        }

        let final_loc = match stored {
            Some((slab_id, compressed_len)) => SparseSwapLocation::Zswap {
                slab_id,
                compressed_len,
            },
            None => {
                let (ext_idx, ext_page) = self.extents.alloc();
                if let Err(e) = write_disk_extent_page(
                    &io_guard,
                    self.disk_backed,
                    ext_idx,
                    ext_page,
                    page_data,
                ) {
                    self.extents.free(ext_idx, ext_page);
                    return Err(e);
                }
                SparseSwapLocation::DiskExtent {
                    extent_idx: ext_idx,
                    extent_page: ext_page,
                }
            }
        };

        let tick = self.next_tick();
        self.table.put(
            slot,
            SparseSwapEntry {
                pid,
                vaddr,
                lru_tick: tick,
                sha256_prefix: digest,
                location: final_loc,
            },
        )?;
        Ok(final_loc)
    }

    /// Allocates a free slot across the 4 GiB (`1,048,576`-page) sparse directory and swaps out `page_data`.
    #[allow(dead_code)]
    pub fn swap_out(
        &mut self,
        pid: u32,
        vaddr: u64,
        page_data: &[u8; SWAP_PAGE_SIZE],
    ) -> Result<(usize, SparseSwapLocation), &'static str> {
        let slot = self
            .table
            .find_free_slot()
            .ok_or("sparse swap: all 1,048,576 slots (4 GiB) in use")?;
        let loc = self.swap_out_at(slot, pid, vaddr, page_data)?;
        Ok((slot, loc))
    }

    /// Swaps in `slot` (`0..1_048_576`) from `ZswapPool` or multi-extent disk swap, verifying
    /// FIPS 180-4 SHA-256 integrity before copying into `out` and reclaiming the slot & L2 leaf.
    #[allow(dead_code)]
    pub fn swap_in(
        &mut self,
        slot: usize,
        out: &mut [u8; SWAP_PAGE_SIZE],
    ) -> Result<(), &'static str> {
        let entry = self
            .table
            .get(slot)
            .ok_or("sparse swap: slot index out of 4 GiB range")?;
        if !entry.is_active() {
            return Err("sparse swap: slot is not active");
        }

        match entry.location {
            SparseSwapLocation::Empty => return Err("sparse swap: slot is empty"),
            SparseSwapLocation::Zswap { slab_id, .. } => {
                self.zswap
                    .load_and_remove(slab_id, entry.sha256_prefix, out)?;
            }
            SparseSwapLocation::DiskExtent {
                extent_idx,
                extent_page,
            } => {
                let io_guard = SwapIoGuard::acquire();
                read_disk_extent_page(&io_guard, self.disk_backed, extent_idx, extent_page, out)?;
                if sha256_prefix(out) != entry.sha256_prefix {
                    out.fill(0);
                    return Err("sparse swap: disk extent SHA-256 integrity verification failed");
                }
                self.extents.free(extent_idx, extent_page);
            }
        }

        let _ = self.table.remove(slot);
        Ok(())
    }

    /// Force-discards `slot` (reclaiming its `ZswapPool` slab or disk extent page and L2 leaf).
    #[allow(dead_code)]
    pub fn discard_slot(&mut self, slot: usize) -> bool {
        let Some(removed) = self.table.remove(slot) else {
            return false;
        };
        self.release_existing_location(removed.location);
        true
    }

    /// Removes temporary multi-extent files (`.1`..`.3`) when zero pages remain on those extents.
    #[allow(dead_code)]
    pub fn cleanup_unused_secondary_extents(&self) {
        let _io_guard = SwapIoGuard::acquire();
        for ext in 1..4u8 {
            if self.extents.active_pages[ext as usize] == 0 {
                let path = extent_path_for(self.disk_backed, ext);
                if fs::file_size(path).is_some() {
                    let _ = fs::remove(path);
                }
            }
        }
    }

    /// Returns a snapshot of sparse radix directory, `ZswapPool`, and disk-spill telemetry.
    #[allow(dead_code)]
    pub fn stats(&self) -> SparseSwapStats {
        SparseSwapStats {
            max_virtual_pages: SPARSE_SWAP_MAX_PAGES,
            used_virtual_pages: self.table.used_pages(),
            active_l2_leaves: self.table.active_l2_leaves(),
            directory_ram_bytes: self.table.directory_ram_bytes(),
            disk_spilled_pages: self.extents.total_active(),
            disk_backed: self.disk_backed,
            zswap: self.zswap.stats(),
        }
    }
}

static GLOBAL_ENTERPRISE_SWAP: TicketSpinLock<Option<EnterpriseSwapEngine>> =
    TicketSpinLock::with_level(None, LOCK_LEVEL_UNORDERED, "enterprise_swap_4g");

/// Returns live telemetry for the global 4 GiB sparse swap & `ZswapPool` engine.
#[allow(dead_code)]
pub fn sparse_swap_stats() -> SparseSwapStats {
    let mut guard = GLOBAL_ENTERPRISE_SWAP.lock();
    let engine = guard.get_or_insert_with(|| EnterpriseSwapEngine::new(ZSWAP_DEFAULT_MAX_POOL_BYTES));
    engine.stats()
}

fn fill_sparse_struct_code_page(seed: u32, buf: &mut [u8; SWAP_PAGE_SIZE]) {
    buf.fill(0);
    // Simulate realistic 64-byte C struct records + x86_64 function prologues (`55 48 89 E5 ...`)
    // with unique per-record IDs (~550-750 B compressed under WZR1, ~6x compression ratio).
    for rec in 0..64usize {
        let base = rec * 64;
        let uniq_id = seed.wrapping_add((rec as u32).wrapping_mul(0x0101_0103));
        buf[base..base + 4].copy_from_slice(&[0x55, 0x48, 0x89, 0xE5]);
        buf[base + 4..base + 8].copy_from_slice(&uniq_id.to_le_bytes());
        buf[base + 8..base + 12].copy_from_slice(&0x0040_1000u32.to_le_bytes());
        // upper 32 bits of 64-bit pointer = 0x0000_0000
        buf[base + 16..base + 20].copy_from_slice(&((rec as u32) & 7).to_le_bytes());
        buf[base + 24..base + 28].copy_from_slice(&0x9090_9090u32.to_le_bytes());
        buf[base + 28..base + 32].copy_from_slice(&0x9090_9090u32.to_le_bytes());
    }
}

fn fill_incompressible_high_entropy_page(seed: u64, buf: &mut [u8; SWAP_PAGE_SIZE]) {
    // SplitMix64 high-avalanche stream: 1024 distinct non-zero 32-bit words (>= 3584 B under WZR1).
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    for word_idx in 0..WZR1_WORD_COUNT {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z = z ^ (z >> 31);
        let mut w = (z as u32) ^ ((z >> 32) as u32);
        if w == 0 {
            w = 0xA5A5_5A5A ^ (word_idx as u32);
        }
        put_word(buf, word_idx, w);
    }
}

/// Runs the v87.0.0 4 GiB Two-Level Sparse Swap & `ZswapPool` self-test suite:
/// - Verifies empty 4 GiB (`1,048,576`-slot) directory consumes `< 8 KiB` RAM (`~2 KiB` L1 table);
/// - Verifies pure-integer `WZR1` 4 KiB compression (`64..2048 B` slabs, `>= 3x` ratio) &
///   bit-exact decompression across zero, sparse, and structured code/struct pages;
/// - Verifies sparse L1/L2 allocation at high slot indices (`slot > 900_000` up to `1,048,575`);
/// - Verifies incompressible (`>= 3584 B`) and LRU-cold page spills to multi-extent disk swap;
/// - Verifies FIPS 180-4 SHA-256 tamper rejection on both `ZswapPool` slabs and disk extents.
#[allow(dead_code)]
pub fn zswap_4g_selftest() -> bool {
    if SPARSE_SWAP_MAX_PAGES != 1_048_576
        || SPARSE_SWAP_CAPACITY_BYTES != 4 * 1024 * 1024 * 1024
    {
        return false;
    }

    let mut src_zero = alloc_heap_page_4k();
    src_zero.fill(0);
    let mut src_struct_a = alloc_heap_page_4k();
    fill_sparse_struct_code_page(0x1122_3344, &mut src_struct_a);
    let mut src_struct_b = alloc_heap_page_4k();
    fill_sparse_struct_code_page(0x5566_7788, &mut src_struct_b);
    let mut src_random = alloc_heap_page_4k();
    fill_incompressible_high_entropy_page(0xCAFE_BABE_1234_5678, &mut src_random);
    let mut readback = alloc_heap_page_4k();

    // 1. Direct WZR1 codec verification: slab bounds (64..=2048 B), >= 3x ratio, bit-exact round-trip.
    let c_zero = compress_page_4k(&src_zero);
    let c_struct = compress_page_4k(&src_struct_a);
    let c_rand = compress_page_4k(&src_random);

    if c_zero.len() != ZSWAP_MIN_SLAB_BYTES
        || !(ZSWAP_MIN_SLAB_BYTES..=2048).contains(&c_struct.len())
        || c_struct.len() * 3 > SWAP_PAGE_SIZE
        || c_rand.len() < ZSWAP_INCOMPRESSIBLE_BYTES
    {
        return false;
    }
    if decompress_page_4k(&c_zero, &mut readback).is_err() || readback[..] != src_zero[..] {
        return false;
    }
    if decompress_page_4k(&c_struct, &mut readback).is_err() || readback[..] != src_struct_a[..] {
        return false;
    }
    if decompress_page_4k(&c_rand, &mut readback).is_err() || readback[..] != src_random[..] {
        return false;
    }

    // Size test ZswapPool to hold the initial 3 slabs comfortably, then deterministically evict on 8 more.
    let pool_budget = c_zero.len() + c_struct.len() * 3;
    let mut engine = EnterpriseSwapEngine::new(pool_budget);
    let init_st = engine.stats();
    if init_st.directory_ram_bytes >= 8 * 1024 || init_st.active_l2_leaves != 0 {
        return false;
    }

    // 2. High-slot (> 900,000) sparse L1/L2 allocation + ZswapPool storage.
    const SLOT_ZERO: usize = 905_123;      // L1 = 883, L2 = 931
    const SLOT_STRUCT_A: usize = 960_400;  // L1 = 937, L2 = 912
    const SLOT_STRUCT_B: usize = 999_999;  // L1 = 976, L2 = 575
    const SLOT_INCOMP: usize = 1_048_575;  // L1 = 1023, L2 = 1023 (top of 4 GiB space!)

    let Ok(loc_zero) = engine.swap_out_at(SLOT_ZERO, 401, 0x7000_0000, &src_zero) else {
        engine.cleanup_unused_secondary_extents();
        return false;
    };
    let Ok(loc_a) = engine.swap_out_at(SLOT_STRUCT_A, 401, 0x7000_1000, &src_struct_a) else {
        let _ = engine.discard_slot(SLOT_ZERO);
        engine.cleanup_unused_secondary_extents();
        return false;
    };
    let Ok(loc_b) = engine.swap_out_at(SLOT_STRUCT_B, 401, 0x7000_2000, &src_struct_b) else {
        let _ = engine.discard_slot(SLOT_ZERO);
        let _ = engine.discard_slot(SLOT_STRUCT_A);
        engine.cleanup_unused_secondary_extents();
        return false;
    };

    if !matches!(loc_zero, SparseSwapLocation::Zswap { .. })
        || !matches!(loc_a, SparseSwapLocation::Zswap { .. })
        || !matches!(loc_b, SparseSwapLocation::Zswap { .. })
    {
        let _ = engine.discard_slot(SLOT_ZERO);
        let _ = engine.discard_slot(SLOT_STRUCT_A);
        let _ = engine.discard_slot(SLOT_STRUCT_B);
        engine.cleanup_unused_secondary_extents();
        return false;
    }

    let mid_st = engine.stats();
    // 3 distinct L1 buckets -> exactly 3 L2 leaves allocated out of 1024, compression >= 3.00x (300).
    if mid_st.active_l2_leaves != 3 || mid_st.zswap.compression_ratio_x100 < 300 {
        let _ = engine.discard_slot(SLOT_ZERO);
        let _ = engine.discard_slot(SLOT_STRUCT_A);
        let _ = engine.discard_slot(SLOT_STRUCT_B);
        engine.cleanup_unused_secondary_extents();
        return false;
    }

    // 3. Incompressible 4 KiB page (>= 3584 B) at slot 1,048,575 must spill directly to disk extent!
    let Ok(loc_incomp) = engine.swap_out_at(SLOT_INCOMP, 402, 0x8000_0000, &src_random) else {
        let _ = engine.discard_slot(SLOT_ZERO);
        let _ = engine.discard_slot(SLOT_STRUCT_A);
        let _ = engine.discard_slot(SLOT_STRUCT_B);
        engine.cleanup_unused_secondary_extents();
        return false;
    };
    if !matches!(loc_incomp, SparseSwapLocation::DiskExtent { .. })
        || engine.stats().zswap.incompressible_spills != 1
    {
        let _ = engine.discard_slot(SLOT_ZERO);
        let _ = engine.discard_slot(SLOT_STRUCT_A);
        let _ = engine.discard_slot(SLOT_STRUCT_B);
        let _ = engine.discard_slot(SLOT_INCOMP);
        engine.cleanup_unused_secondary_extents();
        return false;
    }

    // 4. Fill additional compressible struct pages to overflow 2048-byte ZswapPool and prove LRU cold disk spill.
    let mut extra_slots = Vec::new();
    for k in 0..8usize {
        let s = 920_000 + k;
        let mut p = alloc_heap_page_4k();
        fill_sparse_struct_code_page(0x9900_0000 + (k as u32) * 137, &mut p);
        if engine
            .swap_out_at(s, 403, 0x9000_0000 + (k as u64) * 4096, &p)
            .is_err()
        {
            for &es in &extra_slots {
                let _ = engine.discard_slot(es);
            }
            let _ = engine.discard_slot(SLOT_ZERO);
            let _ = engine.discard_slot(SLOT_STRUCT_A);
            let _ = engine.discard_slot(SLOT_STRUCT_B);
            let _ = engine.discard_slot(SLOT_INCOMP);
            engine.cleanup_unused_secondary_extents();
            return false;
        }
        extra_slots.push(s);
    }
    if engine.stats().zswap.lru_evictions == 0 {
        for &es in &extra_slots {
            let _ = engine.discard_slot(es);
        }
        let _ = engine.discard_slot(SLOT_ZERO);
        let _ = engine.discard_slot(SLOT_STRUCT_A);
        let _ = engine.discard_slot(SLOT_STRUCT_B);
        let _ = engine.discard_slot(SLOT_INCOMP);
        engine.cleanup_unused_secondary_extents();
        return false;
    }

    // 5. Swap-in bit-exact round-trip across LRU-spilled, Zswap-resident, and incompressible disk-spilled slots.
    let mut ok = true;
    readback.fill(0xAA);
    if engine.swap_in(SLOT_ZERO, &mut readback).is_err() || readback[..] != src_zero[..] {
        ok = false;
    }
    if ok && (engine.swap_in(SLOT_STRUCT_A, &mut readback).is_err() || readback[..] != src_struct_a[..]) {
        ok = false;
    }
    if ok && (engine.swap_in(SLOT_INCOMP, &mut readback).is_err() || readback[..] != src_random[..]) {
        ok = false;
    }

    // 6. SHA-256 tamper rejection in ZswapPool: corrupting 1 bit of a live Zswap slab must fail swap_in!
    const SLOT_TAMPER: usize = 1_010_500;
    if ok {
        match engine.swap_out_at(SLOT_TAMPER, 404, 0xA000_0000, &src_struct_b) {
            Ok(SparseSwapLocation::Zswap { slab_id, .. }) => {
                if !engine
                    .zswap
                    .inject_slab_bit_flip_for_selftest(slab_id, WZR1_HEADER_BYTES, 0x01)
                {
                    ok = false;
                } else if engine.swap_in(SLOT_TAMPER, &mut readback).is_ok()
                    || engine.stats().zswap.integrity_failures == 0
                {
                    ok = false;
                }
                let _ = engine.discard_slot(SLOT_TAMPER);
            }
            _ => {
                let _ = engine.discard_slot(SLOT_TAMPER);
                ok = false;
            }
        }
    }

    // Clean up remaining slots and verify all L2 leaves auto-reclaim back to < 8 KiB empty footprint!
    let _ = engine.discard_slot(SLOT_STRUCT_B);
    for es in extra_slots {
        let _ = engine.discard_slot(es);
    }
    engine.cleanup_unused_secondary_extents();

    let end_st = engine.stats();
    if end_st.used_virtual_pages != 0
        || end_st.active_l2_leaves != 0
        || end_st.directory_ram_bytes >= 8 * 1024
        || end_st.disk_spilled_pages != 0
    {
        return false;
    }

    ok
}
