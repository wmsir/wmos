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

use alloc::vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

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
    if file_buf.len() > SWAP_FILE_BYTES {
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
