//! Extended Linux x86_64 ABI Subsystems for Real Open-Source Software (`user/linux_ext.rs`).
//!
//! Implements production `#![no_std]` Linux x86_64 kernel ABI primitives required by real
//! upstream open-source workloads (Lua 5.4, SQLite, BusyBox, Python, Git, Curl):
//! - `getdents64` (`SYS_GETDENTS64 = 217`) exact 8-byte aligned wire encoder and decoder,
//! - Kernel `epoll` instance table (`SYS_EPOLL_CREATE1 = 291`, `SYS_EPOLL_CTL = 233`,
//!   `SYS_EPOLL_WAIT = 232`, `SYS_EPOLL_PWAIT = 281`) with exact 12-byte packed `LinuxEpollEvent`,
//! - `statx` (`SYS_STATX = 332`) exact 256-byte `struct statx` binary encoder and decoder,
//! - `eventfd2` (`SYS_EVENTFD2 = 290`) 64-bit atomic counter and semaphore semantics,
//! - `getrandom` (`SYS_GETRANDOM = 318`) validated CSPRNG fill wrapper.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};

// Linux x86_64 extended syscall numbers (matching Linux UAPI asm/unistd_64.h).
#[allow(dead_code)]
pub const SYS_GETDENTS64: u64 = 217;
#[allow(dead_code)]
pub const SYS_EPOLL_WAIT: u64 = 232;
#[allow(dead_code)]
pub const SYS_EPOLL_CTL: u64 = 233;
#[allow(dead_code)]
pub const SYS_EPOLL_PWAIT: u64 = 281;
#[allow(dead_code)]
pub const SYS_EVENTFD2: u64 = 290;
#[allow(dead_code)]
pub const SYS_EPOLL_CREATE1: u64 = 291;
#[allow(dead_code)]
pub const SYS_GETRANDOM: u64 = 318;
#[allow(dead_code)]
pub const SYS_STATX: u64 = 332;

// Linux negative errno values.
#[allow(dead_code)]
pub const ENOENT: i64 = -2;
#[allow(dead_code)]
pub const EBADF: i64 = -9;
#[allow(dead_code)]
pub const EAGAIN: i64 = -11;
#[allow(dead_code)]
pub const ENOMEM: i64 = -12;
#[allow(dead_code)]
pub const EEXIST: i64 = -17;
#[allow(dead_code)]
pub const EINVAL: i64 = -22;
#[allow(dead_code)]
pub const EMFILE: i64 = -24;
#[allow(dead_code)]
pub const ENOSPC: i64 = -28;

// ============================================================================
// 1. getdents64 (SYS_GETDENTS64 = 217) exact Linux ABI wire encoder & decoder
// ============================================================================

/// Directory entry type constants (`d_type` in `struct linux_dirent64`).
#[allow(dead_code)]
pub const DT_UNKNOWN: u8 = 0;
#[allow(dead_code)]
pub const DT_FIFO: u8 = 1;
#[allow(dead_code)]
pub const DT_CHR: u8 = 2;
#[allow(dead_code)]
pub const DT_DIR: u8 = 4;
#[allow(dead_code)]
pub const DT_BLK: u8 = 6;
#[allow(dead_code)]
pub const DT_REG: u8 = 8;
#[allow(dead_code)]
pub const DT_LNK: u8 = 10;
#[allow(dead_code)]
pub const DT_SOCK: u8 = 12;

/// Fixed header length before `d_name` in `struct linux_dirent64`:
/// `u64 d_ino (8) + i64 d_off (8) + u16 d_reclen (2) + u8 d_type (1) = 19`.
#[allow(dead_code)]
pub const DIRENT64_HEADER_LEN: usize = 19;

/// Minimum valid 8-byte aligned `linux_dirent64` record length (`align8(19 + 1) = 24`).
const DIRENT64_MIN_RECLEN: usize = 24;

/// Logical directory entry serialized into Linux `struct linux_dirent64` records.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct LinuxDirent64Entry {
    pub d_ino: u64,
    pub d_type: u8,
    pub name: String,
}

impl LinuxDirent64Entry {
    /// Creates a new directory entry record.
    #[allow(dead_code)]
    pub fn new(d_ino: u64, d_type: u8, name: &str) -> Self {
        Self {
            d_ino,
            d_type,
            name: String::from(name),
        }
    }
}

/// Computes the exact 8-byte aligned `d_reclen` for a filename of `name_len` bytes.
#[inline]
#[allow(dead_code)]
pub const fn dirent64_record_len(name_len: usize) -> usize {
    let raw = DIRENT64_HEADER_LEN + name_len + 1;
    (raw + 7) & !7
}

/// Encodes `entries[start_idx..]` into Linux x86_64 `struct linux_dirent64` wire records.
///
/// Each record has exact layout:
/// `u64 d_ino` (offset 0), `i64 d_off` (offset 8, 1-based next-entry cookie),
/// `u16 d_reclen` (offset 16, 8-byte aligned), `u8 d_type` (offset 18),
/// `char d_name[]` (offset 19, NUL-terminated and zero-padded to `d_reclen`).
///
/// Returns `(bytes_written, next_entry_idx)` without ever writing a partial record.
#[allow(dead_code)]
pub fn encode_linux_dirent64(
    entries: &[LinuxDirent64Entry],
    start_idx: usize,
    buf: &mut [u8],
) -> (usize, usize) {
    if start_idx >= entries.len() {
        return (0, entries.len());
    }

    let mut offset = 0usize;
    let mut next_idx = start_idx;

    for (idx, entry) in entries.iter().enumerate().skip(start_idx) {
        let raw_name = entry.name.as_bytes();
        let name_len = raw_name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(raw_name.len());
        let name_slice = &raw_name[..name_len];

        let reclen = dirent64_record_len(name_len);
        if reclen > u16::MAX as usize {
            break;
        }
        if offset.saturating_add(reclen) > buf.len() {
            break;
        }

        let d_off = (idx + 1) as i64;
        buf[offset..offset + 8].copy_from_slice(&entry.d_ino.to_le_bytes());
        buf[offset + 8..offset + 16].copy_from_slice(&d_off.to_le_bytes());
        buf[offset + 16..offset + 18].copy_from_slice(&(reclen as u16).to_le_bytes());
        buf[offset + 18] = entry.d_type;

        let name_start = offset + DIRENT64_HEADER_LEN;
        let name_end = name_start + name_len;
        buf[name_start..name_end].copy_from_slice(name_slice);
        for pad in &mut buf[name_end..offset + reclen] {
            *pad = 0;
        }

        offset += reclen;
        next_idx = idx + 1;
    }

    (offset, next_idx)
}

/// Decodes a `getdents64` wire buffer back into `LinuxDirent64Entry` records.
///
/// Stops cleanly if any trailing record violates 8-byte alignment, bounds, or NUL termination.
#[allow(dead_code)]
pub fn decode_linux_dirent64(buf: &[u8]) -> Vec<LinuxDirent64Entry> {
    let mut out = Vec::new();
    let mut pos = 0usize;

    while pos + DIRENT64_HEADER_LEN <= buf.len() {
        let mut ino_bytes = [0u8; 8];
        ino_bytes.copy_from_slice(&buf[pos..pos + 8]);
        let d_ino = u64::from_le_bytes(ino_bytes);

        let mut reclen_bytes = [0u8; 2];
        reclen_bytes.copy_from_slice(&buf[pos + 16..pos + 18]);
        let d_reclen = u16::from_le_bytes(reclen_bytes) as usize;

        if d_reclen < DIRENT64_MIN_RECLEN || (d_reclen & 7) != 0 || pos + d_reclen > buf.len() {
            break;
        }

        let d_type = buf[pos + 18];
        let name_region = &buf[pos + DIRENT64_HEADER_LEN..pos + d_reclen];
        let Some(nul_pos) = name_region.iter().position(|&b| b == 0) else {
            break;
        };
        let name = String::from(String::from_utf8_lossy(&name_region[..nul_pos]).as_ref());

        out.push(LinuxDirent64Entry {
            d_ino,
            d_type,
            name,
        });
        pos += d_reclen;
    }

    out
}

// ============================================================================
// 2. Kernel epoll instance table (epoll_create1 / epoll_ctl / epoll_wait / pwait)
// ============================================================================

/// Epoll readiness and mode bitmask flags (Linux UAPI `eventpoll.h`).
#[allow(dead_code)]
pub const EPOLLIN: u32 = 0x0000_0001;
#[allow(dead_code)]
pub const EPOLLPRI: u32 = 0x0000_0002;
#[allow(dead_code)]
pub const EPOLLOUT: u32 = 0x0000_0004;
#[allow(dead_code)]
pub const EPOLLERR: u32 = 0x0000_0008;
#[allow(dead_code)]
pub const EPOLLHUP: u32 = 0x0000_0010;
#[allow(dead_code)]
pub const EPOLLRDHUP: u32 = 0x0000_2000;
#[allow(dead_code)]
pub const EPOLLONESHOT: u32 = 1u32 << 30;
#[allow(dead_code)]
pub const EPOLLET: u32 = 1u32 << 31;

/// Epoll control operations (`epoll_ctl`).
#[allow(dead_code)]
pub const EPOLL_CTL_ADD: u32 = 1;
#[allow(dead_code)]
pub const EPOLL_CTL_DEL: u32 = 2;
#[allow(dead_code)]
pub const EPOLL_CTL_MOD: u32 = 3;

/// `epoll_create1` close-on-exec flag (`O_CLOEXEC = 02000000`).
#[allow(dead_code)]
pub const EPOLL_CLOEXEC: u32 = 0x0008_0000;

const MAX_EPOLL_INSTANCES: usize = 64;
const MAX_WATCHES_PER_INSTANCE: usize = 256;

/// Exact 12-byte x86_64 Linux ABI `struct epoll_event`.
///
/// On x86_64, `struct epoll_event` is explicitly `__attribute__((__packed__))`, giving
/// `events` at offset 0 (4 bytes) and `data` at offset 4 (8 bytes), total size 12 bytes.
#[repr(C, packed)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct LinuxEpollEvent {
    pub events: u32,
    pub data: u64,
}

const _: [(); 12] = [(); size_of::<LinuxEpollEvent>()];

impl LinuxEpollEvent {
    /// Constructs a packed x86_64 `LinuxEpollEvent`.
    #[inline]
    #[allow(dead_code)]
    pub const fn new(events: u32, data: u64) -> Self {
        Self { events, data }
    }

    /// Serializes the 12-byte Linux ABI wire representation in little-endian order.
    #[inline]
    #[allow(dead_code)]
    pub const fn to_le_bytes(self) -> [u8; 12] {
        let ev = self.events.to_le_bytes();
        let da = self.data.to_le_bytes();
        [
            ev[0], ev[1], ev[2], ev[3], da[0], da[1], da[2], da[3], da[4], da[5], da[6], da[7],
        ]
    }

    /// Parses a 12-byte Linux ABI `struct epoll_event` from little-endian wire bytes.
    #[inline]
    #[allow(dead_code)]
    pub const fn from_le_bytes(bytes: [u8; 12]) -> Self {
        let events = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let data = u64::from_le_bytes([
            bytes[4], bytes[5], bytes[6], bytes[7], bytes[8], bytes[9], bytes[10], bytes[11],
        ]);
        Self { events, data }
    }
}

impl Default for LinuxEpollEvent {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

impl PartialEq for LinuxEpollEvent {
    fn eq(&self, other: &Self) -> bool {
        let a_ev = self.events;
        let a_data = self.data;
        let b_ev = other.events;
        let b_data = other.data;
        a_ev == b_ev && a_data == b_data
    }
}

impl Eq for LinuxEpollEvent {}

impl fmt::Debug for LinuxEpollEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let events = self.events;
        let data = self.data;
        f.debug_struct("LinuxEpollEvent")
            .field("events", &events)
            .field("data", &data)
            .finish()
    }
}

#[derive(Clone, Copy, Debug)]
struct EpollWatch {
    fd: i32,
    events: u32,
    data: u64,
    last_reported: u32,
    oneshot_armed: bool,
}

#[derive(Clone, Debug)]
struct EpollInstance {
    epfd: i32,
    cloexec: bool,
    watches: Vec<EpollWatch>,
}

/// Kernel `epoll` instance registry supporting `epoll_create1`, `epoll_ctl`, `epoll_wait`,
/// `epoll_pwait`, level-triggered, edge-triggered (`EPOLLET`), and `EPOLLONESHOT` semantics.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct EpollTable {
    next_epfd: i32,
    instances: Vec<EpollInstance>,
}

impl EpollTable {
    /// Creates an empty kernel `epoll` table.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            next_epfd: 1,
            instances: Vec::new(),
        }
    }

    /// Allocates a new `epoll` instance with validated `epoll_create1` flags.
    ///
    /// Returns a positive `epfd` handle on success or a negative Linux errno (`-EINVAL`, `-EMFILE`).
    #[allow(dead_code)]
    pub fn create_instance_with_flags(&mut self, flags: u32) -> i32 {
        if (flags & !EPOLL_CLOEXEC) != 0 {
            return EINVAL as i32;
        }
        if self.instances.len() >= MAX_EPOLL_INSTANCES {
            return EMFILE as i32;
        }
        let epfd = self.next_epfd;
        self.next_epfd = self.next_epfd.saturating_add(1);
        self.instances.push(EpollInstance {
            epfd,
            cloexec: (flags & EPOLL_CLOEXEC) != 0,
            watches: Vec::new(),
        });
        epfd
    }

    /// Allocates a new `epoll` instance with default flags (`0`).
    #[allow(dead_code)]
    pub fn create_instance(&mut self) -> i32 {
        self.create_instance_with_flags(0)
    }

    /// Applies `EPOLL_CTL_ADD`, `EPOLL_CTL_MOD`, or `EPOLL_CTL_DEL` to `epfd`.
    ///
    /// Returns `0` on success or a negative Linux errno (`-EBADF`, `-EINVAL`, `-EEXIST`, `-ENOENT`, `-ENOSPC`).
    #[allow(dead_code)]
    pub fn ctl(&mut self, epfd: i32, op: u32, fd: i32, events: u32, data: u64) -> i64 {
        if fd < 0 {
            return EBADF;
        }
        if fd == epfd {
            return EINVAL;
        }
        let Some(inst) = self.instances.iter_mut().find(|i| i.epfd == epfd) else {
            return EBADF;
        };

        match op {
            EPOLL_CTL_ADD => {
                if inst.watches.iter().any(|w| w.fd == fd) {
                    return EEXIST;
                }
                if inst.watches.len() >= MAX_WATCHES_PER_INSTANCE {
                    return ENOSPC;
                }
                inst.watches.push(EpollWatch {
                    fd,
                    events,
                    data,
                    last_reported: 0,
                    oneshot_armed: true,
                });
                0
            }
            EPOLL_CTL_MOD => {
                let Some(watch) = inst.watches.iter_mut().find(|w| w.fd == fd) else {
                    return ENOENT;
                };
                watch.events = events;
                watch.data = data;
                watch.last_reported = 0;
                watch.oneshot_armed = true;
                0
            }
            EPOLL_CTL_DEL => {
                let Some(pos) = inst.watches.iter().position(|w| w.fd == fd) else {
                    return ENOENT;
                };
                inst.watches.remove(pos);
                0
            }
            _ => EINVAL,
        }
    }

    /// Polls `epfd` using `ready_mask_fn(fd) -> u32` and returns up to `max_events` ready `(events, data)` pairs.
    ///
    /// Always surfaces `EPOLLERR | EPOLLHUP` on watched descriptors and enforces `EPOLLET`
    /// rising-edge latching and `EPOLLONESHOT` disarming.
    #[allow(dead_code)]
    pub fn wait<F>(&mut self, epfd: i32, mut ready_mask_fn: F, max_events: usize) -> Vec<(u32, u64)>
    where
        F: FnMut(i32) -> u32,
    {
        if max_events == 0 {
            return Vec::new();
        }
        let Some(inst) = self.instances.iter_mut().find(|i| i.epfd == epfd) else {
            return Vec::new();
        };

        let mut ready = Vec::new();
        for watch in &mut inst.watches {
            if ready.len() >= max_events {
                break;
            }
            if !watch.oneshot_armed {
                continue;
            }

            let raw_mask = ready_mask_fn(watch.fd);
            let interest = (watch.events & !(EPOLLET | EPOLLONESHOT)) | EPOLLERR | EPOLLHUP;
            let matched = raw_mask & interest;

            if (watch.events & EPOLLET) != 0 {
                let newly_risen = matched & !watch.last_reported;
                watch.last_reported = matched;
                if newly_risen == 0 {
                    continue;
                }
            } else {
                watch.last_reported = matched;
                if matched == 0 {
                    continue;
                }
            }

            if (watch.events & EPOLLONESHOT) != 0 {
                watch.oneshot_armed = false;
            }
            ready.push((matched, watch.data));
        }

        ready
    }

    /// Syscall-grade `epoll_wait` / `epoll_pwait` returning packed `LinuxEpollEvent` records or negative errno.
    #[allow(dead_code)]
    pub fn wait_events<F>(
        &mut self,
        epfd: i32,
        ready_mask_fn: F,
        max_events: usize,
    ) -> Result<Vec<LinuxEpollEvent>, i64>
    where
        F: FnMut(i32) -> u32,
    {
        if max_events == 0 {
            return Err(EINVAL);
        }
        if !self.instances.iter().any(|i| i.epfd == epfd) {
            return Err(EBADF);
        }
        let pairs = self.wait(epfd, ready_mask_fn, max_events);
        Ok(pairs
            .into_iter()
            .map(|(ev, data)| LinuxEpollEvent::new(ev, data))
            .collect())
    }

    /// Closes and removes an `epoll` instance, returning `0` or `-EBADF`.
    #[allow(dead_code)]
    pub fn close_instance(&mut self, epfd: i32) -> i64 {
        let Some(pos) = self.instances.iter().position(|i| i.epfd == epfd) else {
            return EBADF;
        };
        self.instances.remove(pos);
        0
    }

    /// Returns the number of live `epoll` instances.
    #[allow(dead_code)]
    pub fn instance_count(&self) -> usize {
        self.instances.len()
    }

    /// Returns the number of watched fds inside `epfd`, or `None` if closed.
    #[allow(dead_code)]
    pub fn watch_count(&self, epfd: i32) -> Option<usize> {
        self.instances
            .iter()
            .find(|i| i.epfd == epfd)
            .map(|i| i.watches.len())
    }

    /// Returns whether `epfd` was created with `EPOLL_CLOEXEC`.
    #[allow(dead_code)]
    pub fn is_cloexec(&self, epfd: i32) -> Option<bool> {
        self.instances
            .iter()
            .find(|i| i.epfd == epfd)
            .map(|i| i.cloexec)
    }
}

impl Default for EpollTable {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 3. Linux statx (SYS_STATX = 332) exact 256-byte binary encoder & decoder
// ============================================================================

/// Exact size of Linux UAPI `struct statx` in bytes (`0x100`).
#[allow(dead_code)]
pub const STATX_SIZE_BYTES: usize = 256;

/// `stx_mask` field validity bitmask constants (Linux UAPI `linux/stat.h`).
#[allow(dead_code)]
pub const STATX_TYPE: u32 = 0x0000_0001;
#[allow(dead_code)]
pub const STATX_MODE: u32 = 0x0000_0002;
#[allow(dead_code)]
pub const STATX_NLINK: u32 = 0x0000_0004;
#[allow(dead_code)]
pub const STATX_UID: u32 = 0x0000_0008;
#[allow(dead_code)]
pub const STATX_GID: u32 = 0x0000_0010;
#[allow(dead_code)]
pub const STATX_ATIME: u32 = 0x0000_0020;
#[allow(dead_code)]
pub const STATX_MTIME: u32 = 0x0000_0040;
#[allow(dead_code)]
pub const STATX_CTIME: u32 = 0x0000_0080;
#[allow(dead_code)]
pub const STATX_INO: u32 = 0x0000_0100;
#[allow(dead_code)]
pub const STATX_SIZE: u32 = 0x0000_0200;
#[allow(dead_code)]
pub const STATX_BLOCKS: u32 = 0x0000_0400;
#[allow(dead_code)]
pub const STATX_BASIC_STATS: u32 = 0x0000_07FF;
#[allow(dead_code)]
pub const STATX_BTIME: u32 = 0x0000_0800;
#[allow(dead_code)]
pub const STATX_MNT_ID: u32 = 0x0000_1000;

/// Linux UAPI `struct statx_timestamp` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct StatxTimestamp {
    pub tv_sec: i64,
    pub tv_nsec: u32,
    pub reserved: i32,
}

const _: [(); 16] = [(); size_of::<StatxTimestamp>()];

impl StatxTimestamp {
    /// Creates a normalized `StatxTimestamp` (`reserved = 0`).
    #[inline]
    #[allow(dead_code)]
    pub const fn new(tv_sec: i64, tv_nsec: u32) -> Self {
        Self {
            tv_sec,
            tv_nsec,
            reserved: 0,
        }
    }
}

/// Exact 256-byte Linux x86_64 UAPI `struct statx`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct LinuxStatx {
    pub stx_mask: u32,
    pub stx_blksize: u32,
    pub stx_attributes: u64,
    pub stx_nlink: u32,
    pub stx_uid: u32,
    pub stx_gid: u32,
    pub stx_mode: u16,
    pub spare0: u16,
    pub stx_ino: u64,
    pub stx_size: u64,
    pub stx_blocks: u64,
    pub stx_attributes_mask: u64,
    pub stx_atime: StatxTimestamp,
    pub stx_btime: StatxTimestamp,
    pub stx_ctime: StatxTimestamp,
    pub stx_mtime: StatxTimestamp,
    pub stx_rdev_major: u32,
    pub stx_rdev_minor: u32,
    pub stx_dev_major: u32,
    pub stx_dev_minor: u32,
    pub stx_mnt_id: u64,
    pub stx_dio_mem_align: u32,
    pub stx_dio_offset_align: u32,
    pub spare3: [u64; 12],
}

const _: [(); STATX_SIZE_BYTES] = [(); size_of::<LinuxStatx>()];

impl Default for LinuxStatx {
    fn default() -> Self {
        Self {
            stx_mask: 0,
            stx_blksize: 4096,
            stx_attributes: 0,
            stx_nlink: 1,
            stx_uid: 0,
            stx_gid: 0,
            stx_mode: 0,
            spare0: 0,
            stx_ino: 0,
            stx_size: 0,
            stx_blocks: 0,
            stx_attributes_mask: 0,
            stx_atime: StatxTimestamp::default(),
            stx_btime: StatxTimestamp::default(),
            stx_ctime: StatxTimestamp::default(),
            stx_mtime: StatxTimestamp::default(),
            stx_rdev_major: 0,
            stx_rdev_minor: 0,
            stx_dev_major: 0,
            stx_dev_minor: 0,
            stx_mnt_id: 0,
            stx_dio_mem_align: 0,
            stx_dio_offset_align: 0,
            spare3: [0u64; 12],
        }
    }
}

/// Builds a populated `LinuxStatx` descriptor for a VFS node.
#[allow(dead_code)]
pub fn statx_for_file(
    ino: u64,
    mode: u16,
    size: u64,
    uid: u32,
    gid: u32,
    mtime_sec: i64,
) -> LinuxStatx {
    let ts = StatxTimestamp::new(mtime_sec, 0);
    LinuxStatx {
        stx_mask: STATX_BASIC_STATS | STATX_BTIME,
        stx_blksize: 4096,
        stx_attributes: 0,
        stx_nlink: 1,
        stx_uid: uid,
        stx_gid: gid,
        stx_mode: mode,
        spare0: 0,
        stx_ino: ino,
        stx_size: size,
        stx_blocks: size.saturating_add(511) / 512,
        stx_attributes_mask: 0,
        stx_atime: ts,
        stx_btime: ts,
        stx_ctime: ts,
        stx_mtime: ts,
        stx_rdev_major: 0,
        stx_rdev_minor: 0,
        stx_dev_major: 0,
        stx_dev_minor: 1,
        stx_mnt_id: 1,
        stx_dio_mem_align: 0,
        stx_dio_offset_align: 0,
        spare3: [0u64; 12],
    }
}

#[inline]
fn write_ts(buf: &mut [u8], off: usize, ts: StatxTimestamp) {
    buf[off..off + 8].copy_from_slice(&ts.tv_sec.to_le_bytes());
    buf[off + 8..off + 12].copy_from_slice(&ts.tv_nsec.to_le_bytes());
    buf[off + 12..off + 16].copy_from_slice(&ts.reserved.to_le_bytes());
}

#[inline]
fn read_ts(buf: &[u8], off: usize) -> StatxTimestamp {
    let mut sec = [0u8; 8];
    sec.copy_from_slice(&buf[off..off + 8]);
    let mut nsec = [0u8; 4];
    nsec.copy_from_slice(&buf[off + 8..off + 12]);
    let mut res = [0u8; 4];
    res.copy_from_slice(&buf[off + 12..off + 16]);
    StatxTimestamp {
        tv_sec: i64::from_le_bytes(sec),
        tv_nsec: u32::from_le_bytes(nsec),
        reserved: i32::from_le_bytes(res),
    }
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}

/// Encodes `LinuxStatx` into its exact 256-byte little-endian Linux x86_64 UAPI wire buffer.
#[allow(dead_code)]
pub fn encode_statx(stx: &LinuxStatx) -> [u8; STATX_SIZE_BYTES] {
    let mut buf = [0u8; STATX_SIZE_BYTES];
    buf[0x00..0x04].copy_from_slice(&stx.stx_mask.to_le_bytes());
    buf[0x04..0x08].copy_from_slice(&stx.stx_blksize.to_le_bytes());
    buf[0x08..0x10].copy_from_slice(&stx.stx_attributes.to_le_bytes());
    buf[0x10..0x14].copy_from_slice(&stx.stx_nlink.to_le_bytes());
    buf[0x14..0x18].copy_from_slice(&stx.stx_uid.to_le_bytes());
    buf[0x18..0x1C].copy_from_slice(&stx.stx_gid.to_le_bytes());
    buf[0x1C..0x1E].copy_from_slice(&stx.stx_mode.to_le_bytes());
    buf[0x1E..0x20].copy_from_slice(&stx.spare0.to_le_bytes());
    buf[0x20..0x28].copy_from_slice(&stx.stx_ino.to_le_bytes());
    buf[0x28..0x30].copy_from_slice(&stx.stx_size.to_le_bytes());
    buf[0x30..0x38].copy_from_slice(&stx.stx_blocks.to_le_bytes());
    buf[0x38..0x40].copy_from_slice(&stx.stx_attributes_mask.to_le_bytes());
    write_ts(&mut buf, 0x40, stx.stx_atime);
    write_ts(&mut buf, 0x50, stx.stx_btime);
    write_ts(&mut buf, 0x60, stx.stx_ctime);
    write_ts(&mut buf, 0x70, stx.stx_mtime);
    buf[0x80..0x84].copy_from_slice(&stx.stx_rdev_major.to_le_bytes());
    buf[0x84..0x88].copy_from_slice(&stx.stx_rdev_minor.to_le_bytes());
    buf[0x88..0x8C].copy_from_slice(&stx.stx_dev_major.to_le_bytes());
    buf[0x8C..0x90].copy_from_slice(&stx.stx_dev_minor.to_le_bytes());
    buf[0x90..0x98].copy_from_slice(&stx.stx_mnt_id.to_le_bytes());
    buf[0x98..0x9C].copy_from_slice(&stx.stx_dio_mem_align.to_le_bytes());
    buf[0x9C..0xA0].copy_from_slice(&stx.stx_dio_offset_align.to_le_bytes());
    for (i, &val) in stx.spare3.iter().enumerate() {
        let off = 0xA0 + i * 8;
        buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
    }
    buf
}

/// Decodes a 256-byte Linux x86_64 `struct statx` wire buffer into `LinuxStatx`.
#[allow(dead_code)]
pub fn decode_statx(buf: &[u8; STATX_SIZE_BYTES]) -> LinuxStatx {
    let mut spare3 = [0u64; 12];
    for (i, slot) in spare3.iter_mut().enumerate() {
        *slot = read_u64_le(buf, 0xA0 + i * 8);
    }
    LinuxStatx {
        stx_mask: read_u32_le(buf, 0x00),
        stx_blksize: read_u32_le(buf, 0x04),
        stx_attributes: read_u64_le(buf, 0x08),
        stx_nlink: read_u32_le(buf, 0x10),
        stx_uid: read_u32_le(buf, 0x14),
        stx_gid: read_u32_le(buf, 0x18),
        stx_mode: read_u16_le(buf, 0x1C),
        spare0: read_u16_le(buf, 0x1E),
        stx_ino: read_u64_le(buf, 0x20),
        stx_size: read_u64_le(buf, 0x28),
        stx_blocks: read_u64_le(buf, 0x30),
        stx_attributes_mask: read_u64_le(buf, 0x38),
        stx_atime: read_ts(buf, 0x40),
        stx_btime: read_ts(buf, 0x50),
        stx_ctime: read_ts(buf, 0x60),
        stx_mtime: read_ts(buf, 0x70),
        stx_rdev_major: read_u32_le(buf, 0x80),
        stx_rdev_minor: read_u32_le(buf, 0x84),
        stx_dev_major: read_u32_le(buf, 0x88),
        stx_dev_minor: read_u32_le(buf, 0x8C),
        stx_mnt_id: read_u64_le(buf, 0x90),
        stx_dio_mem_align: read_u32_le(buf, 0x98),
        stx_dio_offset_align: read_u32_le(buf, 0x9C),
        spare3,
    }
}

// ============================================================================
// 4. eventfd2 (SYS_EVENTFD2 = 290) 64-bit atomic counter & semaphore semantics
// ============================================================================

/// Linux `eventfd2` flags (`sys/eventfd.h`).
#[allow(dead_code)]
pub const EFD_SEMAPHORE: u32 = 0x0000_0001;
#[allow(dead_code)]
pub const EFD_NONBLOCK: u32 = 0x0000_0800;
#[allow(dead_code)]
pub const EFD_CLOEXEC: u32 = 0x0008_0000;

/// Maximum legal Linux `eventfd` counter value (`UINT64_MAX - 1`).
#[allow(dead_code)]
pub const EFD_COUNTER_MAX: u64 = u64::MAX - 1;

const EFD_VALID_FLAGS: u32 = EFD_SEMAPHORE | EFD_NONBLOCK | EFD_CLOEXEC;
const MAX_EVENTFD_INSTANCES: usize = 64;

/// Lock-free 64-bit Linux `eventfd2` counter supporting standard and `EFD_SEMAPHORE` modes.
#[derive(Debug)]
#[allow(dead_code)]
pub struct EventFd {
    counter: AtomicU64,
    semaphore: bool,
    nonblock: bool,
    cloexec: bool,
}

impl EventFd {
    /// Creates an `EventFd` initialized to `initval` after validating `flags`.
    #[allow(dead_code)]
    pub fn new(initval: u32, flags: u32) -> Result<Self, i64> {
        if (flags & !EFD_VALID_FLAGS) != 0 {
            return Err(EINVAL);
        }
        Ok(Self {
            counter: AtomicU64::new(initval as u64),
            semaphore: (flags & EFD_SEMAPHORE) != 0,
            nonblock: (flags & EFD_NONBLOCK) != 0,
            cloexec: (flags & EFD_CLOEXEC) != 0,
        })
    }

    /// Atomically adds `addend` to the counter.
    ///
    /// Returns `-EINVAL` if `addend == u64::MAX`, and `-EAGAIN` if the sum would exceed `EFD_COUNTER_MAX`.
    #[allow(dead_code)]
    pub fn write(&self, addend: u64) -> Result<(), i64> {
        if addend == u64::MAX {
            return Err(EINVAL);
        }
        if addend == 0 {
            return Ok(());
        }

        let mut cur = self.counter.load(Ordering::Acquire);
        loop {
            if cur > EFD_COUNTER_MAX - addend {
                return Err(EAGAIN);
            }
            let next = cur + addend;
            match self.counter.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(()),
                Err(observed) => cur = observed,
            }
        }
    }

    /// Atomically reads from the `EventFd`.
    ///
    /// Returns `-EAGAIN` when the counter is `0`.
    /// In `EFD_SEMAPHORE` mode, decrements the counter by `1` and returns `Ok(1)`.
    /// In default counter mode, drains the counter to `0` and returns `Ok(previous_value)`.
    #[allow(dead_code)]
    pub fn read(&self) -> Result<u64, i64> {
        let mut cur = self.counter.load(Ordering::Acquire);
        loop {
            if cur == 0 {
                return Err(EAGAIN);
            }
            let (next, ret) = if self.semaphore {
                (cur - 1, 1)
            } else {
                (0, cur)
            };
            match self.counter.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(ret),
                Err(observed) => cur = observed,
            }
        }
    }

    /// Writes an 8-byte little-endian `u64` buffer per `write(2)` on an `eventfd`.
    #[allow(dead_code)]
    pub fn write_bytes(&self, buf: &[u8]) -> Result<usize, i64> {
        if buf.len() < 8 {
            return Err(EINVAL);
        }
        let val = u64::from_le_bytes([
            buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7],
        ]);
        self.write(val)?;
        Ok(8)
    }

    /// Reads into an 8-byte little-endian `u64` buffer per `read(2)` on an `eventfd`.
    #[allow(dead_code)]
    pub fn read_bytes(&self, buf: &mut [u8]) -> Result<usize, i64> {
        if buf.len() < 8 {
            return Err(EINVAL);
        }
        let val = self.read()?;
        buf[..8].copy_from_slice(&val.to_le_bytes());
        Ok(8)
    }

    /// Returns the Linux `epoll`/`poll` readiness mask (`EPOLLIN`, `EPOLLOUT`) for this `EventFd`.
    #[allow(dead_code)]
    pub fn poll_mask(&self) -> u32 {
        let cur = self.counter.load(Ordering::Acquire);
        let mut mask = 0u32;
        if cur > 0 {
            mask |= EPOLLIN;
        }
        if cur < EFD_COUNTER_MAX {
            mask |= EPOLLOUT;
        }
        mask
    }

    /// Returns the current atomic counter snapshot.
    #[inline]
    #[allow(dead_code)]
    pub fn value(&self) -> u64 {
        self.counter.load(Ordering::Acquire)
    }

    /// Returns `true` if `EFD_SEMAPHORE` mode is enabled.
    #[inline]
    #[allow(dead_code)]
    pub const fn is_semaphore(&self) -> bool {
        self.semaphore
    }

    /// Returns `true` if `EFD_NONBLOCK` was set.
    #[inline]
    #[allow(dead_code)]
    pub const fn is_nonblock(&self) -> bool {
        self.nonblock
    }

    /// Returns `true` if `EFD_CLOEXEC` was set.
    #[inline]
    #[allow(dead_code)]
    pub const fn is_cloexec(&self) -> bool {
        self.cloexec
    }
}

#[derive(Debug)]
struct EventFdSlot {
    fd: i32,
    efd: EventFd,
}

/// Kernel table managing active `eventfd2` descriptors.
#[derive(Debug)]
#[allow(dead_code)]
pub struct EventFdTable {
    next_fd: i32,
    slots: Vec<EventFdSlot>,
}

impl EventFdTable {
    /// Creates an empty `EventFdTable`.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            next_fd: 1,
            slots: Vec::new(),
        }
    }

    /// Creates a new `eventfd2` entry and returns its positive descriptor handle.
    #[allow(dead_code)]
    pub fn create(&mut self, initval: u32, flags: u32) -> Result<i32, i64> {
        if self.slots.len() >= MAX_EVENTFD_INSTANCES {
            return Err(EMFILE);
        }
        let efd = EventFd::new(initval, flags)?;
        let fd = self.next_fd;
        self.next_fd = self.next_fd.saturating_add(1);
        self.slots.push(EventFdSlot { fd, efd });
        Ok(fd)
    }

    /// Reads from an `eventfd2` handle in the table.
    #[allow(dead_code)]
    pub fn read(&self, fd: i32) -> Result<u64, i64> {
        let Some(slot) = self.slots.iter().find(|s| s.fd == fd) else {
            return Err(EBADF);
        };
        slot.efd.read()
    }

    /// Writes `addend` to an `eventfd2` handle in the table.
    #[allow(dead_code)]
    pub fn write(&self, fd: i32, addend: u64) -> Result<(), i64> {
        let Some(slot) = self.slots.iter().find(|s| s.fd == fd) else {
            return Err(EBADF);
        };
        slot.efd.write(addend)
    }

    /// Queries the `epoll`/`poll` readiness mask of an `eventfd2` handle.
    #[allow(dead_code)]
    pub fn poll_mask(&self, fd: i32) -> Option<u32> {
        self.slots
            .iter()
            .find(|s| s.fd == fd)
            .map(|s| s.efd.poll_mask())
    }

    /// Closes an `eventfd2` handle, returning `0` or `-EBADF`.
    #[allow(dead_code)]
    pub fn close(&mut self, fd: i32) -> i64 {
        let Some(pos) = self.slots.iter().position(|s| s.fd == fd) else {
            return EBADF;
        };
        self.slots.remove(pos);
        0
    }
}

impl Default for EventFdTable {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 5. getrandom (SYS_GETRANDOM = 318) CSPRNG fill wrapper
// ============================================================================

/// Linux `getrandom(2)` flags (`linux/random.h`).
#[allow(dead_code)]
pub const GRND_NONBLOCK: u32 = 0x0001;
#[allow(dead_code)]
pub const GRND_RANDOM: u32 = 0x0002;
#[allow(dead_code)]
pub const GRND_INSECURE: u32 = 0x0004;

const GRND_VALID_FLAGS: u32 = GRND_NONBLOCK | GRND_RANDOM | GRND_INSECURE;

/// Validates `getrandom(2)` flags and fills `dst` via the kernel SHA-256 CTR DRBG CSPRNG.
///
/// Rejects unknown flag bits and the mutually exclusive `GRND_RANDOM | GRND_INSECURE` pair
/// with `-EINVAL`, returning `Ok(dst.len())` on success.
#[allow(dead_code)]
pub fn getrandom_fill(dst: &mut [u8], flags: u32) -> Result<usize, i64> {
    if (flags & !GRND_VALID_FLAGS) != 0 {
        return Err(EINVAL);
    }
    if (flags & (GRND_RANDOM | GRND_INSECURE)) == (GRND_RANDOM | GRND_INSECURE) {
        return Err(EINVAL);
    }
    if !dst.is_empty() {
        crate::crypto::csprng_fill(dst);
    }
    Ok(dst.len())
}

// ============================================================================
// 6. Comprehensive boot / host selftest
// ============================================================================

fn test_dirent64() -> bool {
    let entries = alloc::vec![
        LinuxDirent64Entry::new(2, DT_DIR, "."),
        LinuxDirent64Entry::new(2, DT_DIR, ".."),
        LinuxDirent64Entry::new(101, DT_REG, "oss_lua_test.lua"),
        LinuxDirent64Entry::new(102, DT_CHR, "tty0"),
        LinuxDirent64Entry::new(103, DT_LNK, "sh"),
    ];

    // Full-buffer encode and raw wire verification.
    let mut full_buf = [0xAAu8; 256];
    let (written, next_idx) = encode_linux_dirent64(&entries, 0, &mut full_buf);
    if next_idx != entries.len() || written == 0 || (written & 7) != 0 {
        return false;
    }

    // Check every record's 8-byte alignment, monotonic d_off, and zeroed tail padding.
    let mut pos = 0usize;
    let mut rec_num = 0usize;
    while pos < written {
        let d_off = i64::from_le_bytes([
            full_buf[pos + 8],
            full_buf[pos + 9],
            full_buf[pos + 10],
            full_buf[pos + 11],
            full_buf[pos + 12],
            full_buf[pos + 13],
            full_buf[pos + 14],
            full_buf[pos + 15],
        ]);
        let reclen = read_u16_le(&full_buf, pos + 16) as usize;
        if reclen < DIRENT64_MIN_RECLEN || (reclen & 7) != 0 || d_off != (rec_num + 1) as i64 {
            return false;
        }
        let name_len = entries[rec_num].name.len();
        let pad_start = pos + DIRENT64_HEADER_LEN + name_len;
        if !full_buf[pad_start..pos + reclen].iter().all(|&b| b == 0) {
            return false;
        }
        pos += reclen;
        rec_num += 1;
    }
    if rec_num != entries.len() {
        return false;
    }

    let decoded_full = decode_linux_dirent64(&full_buf[..written]);
    if decoded_full != entries {
        return false;
    }

    // Partial-buffer pagination: 56-byte buffer fits "." (24B) + ".." (24B) = 48B per first page.
    let mut small_buf = [0u8; 56];
    let mut idx = 0usize;
    let mut pages = 0usize;
    let mut collected = Vec::new();
    while idx < entries.len() {
        let (n, next) = encode_linux_dirent64(&entries, idx, &mut small_buf);
        if n == 0 || next <= idx || (n & 7) != 0 {
            return false;
        }
        let mut page_entries = decode_linux_dirent64(&small_buf[..n]);
        collected.append(&mut page_entries);
        idx = next;
        pages += 1;
    }
    if pages < 2 || collected != entries {
        return false;
    }

    // Too-small buffer must write 0 bytes and keep start_idx unchanged.
    let mut tiny = [0u8; 16];
    let (tiny_n, tiny_next) = encode_linux_dirent64(&entries, 0, &mut tiny);
    tiny_n == 0 && tiny_next == 0
}

fn test_epoll() -> bool {
    if size_of::<LinuxEpollEvent>() != 12 {
        return false;
    }
    let sample_ev = LinuxEpollEvent::new(EPOLLIN | EPOLLOUT, 0x1122_3344_5566_7788);
    if LinuxEpollEvent::from_le_bytes(sample_ev.to_le_bytes()) != sample_ev {
        return false;
    }

    let mut table = EpollTable::new();
    let epfd = table.create_instance_with_flags(EPOLL_CLOEXEC);
    if epfd <= 0 || table.is_cloexec(epfd) != Some(true) {
        return false;
    }
    if table.create_instance_with_flags(0xDEAD) != EINVAL as i32 {
        return false;
    }

    // Self-watch must fail with EINVAL; ADD succeeds; duplicate ADD fails with EEXIST.
    if table.ctl(epfd, EPOLL_CTL_ADD, epfd, EPOLLIN, 0) != EINVAL {
        return false;
    }
    if table.ctl(epfd, EPOLL_CTL_ADD, 10, EPOLLIN, 0xAAAA) != 0 {
        return false;
    }
    if table.ctl(epfd, EPOLL_CTL_ADD, 10, EPOLLIN, 0xAAAA) != EEXIST {
        return false;
    }
    if table.ctl(epfd, EPOLL_CTL_ADD, 11, EPOLLOUT | EPOLLET, 0xBBBB) != 0 {
        return false;
    }
    if table.watch_count(epfd) != Some(2) {
        return false;
    }

    // First wait: both fd 10 (LT) and fd 11 (ET) fire.
    let r1 = table.wait(
        epfd,
        |fd| match fd {
            10 => EPOLLIN,
            11 => EPOLLOUT,
            _ => 0,
        },
        8,
    );
    if r1.len() != 2 || r1[0] != (EPOLLIN, 0xAAAA) || r1[1] != (EPOLLOUT, 0xBBBB) {
        return false;
    }

    // Second wait with unchanged readiness: LT fd 10 fires again, ET fd 11 is suppressed.
    let r2 = table.wait(
        epfd,
        |fd| match fd {
            10 => EPOLLIN,
            11 => EPOLLOUT,
            _ => 0,
        },
        8,
    );
    if r2.len() != 1 || r2[0] != (EPOLLIN, 0xAAAA) {
        return false;
    }

    // Drop readiness on ET fd 11, then raise again -> must re-trigger.
    let _ = table.wait(epfd, |_| 0, 8);
    let r3 = table.wait(epfd, |fd| if fd == 11 { EPOLLOUT } else { 0 }, 8);
    if r3.len() != 1 || r3[0] != (EPOLLOUT, 0xBBBB) {
        return false;
    }

    // MOD fd 10 to EPOLLOUT with new user data; verify wait reflects change.
    if table.ctl(epfd, EPOLL_CTL_MOD, 10, EPOLLOUT, 0xCCCC) != 0 {
        return false;
    }
    let r4 = table.wait(epfd, |fd| if fd == 10 { EPOLLIN } else { 0 }, 8);
    if !r4.is_empty() {
        return false;
    }
    let r5 = table.wait(epfd, |fd| if fd == 10 { EPOLLOUT } else { 0 }, 8);
    if r5.len() != 1 || r5[0] != (EPOLLOUT, 0xCCCC) {
        return false;
    }

    // DEL both fds and verify duplicate DEL returns ENOENT.
    if table.ctl(epfd, EPOLL_CTL_DEL, 10, 0, 0) != 0 {
        return false;
    }
    if table.ctl(epfd, EPOLL_CTL_DEL, 10, 0, 0) != ENOENT {
        return false;
    }
    if table.ctl(epfd, EPOLL_CTL_DEL, 11, 0, 0) != 0 {
        return false;
    }
    if table.watch_count(epfd) != Some(0) {
        return false;
    }

    // Close instance and confirm subsequent ctl returns EBADF.
    table.close_instance(epfd) == 0
        && table.instance_count() == 0
        && table.ctl(epfd, EPOLL_CTL_ADD, 10, EPOLLIN, 0) == EBADF
}

fn test_statx() -> bool {
    if size_of::<LinuxStatx>() != STATX_SIZE_BYTES || size_of::<StatxTimestamp>() != 16 {
        return false;
    }

    let mut stx = statx_for_file(
        0x1234_5678_9ABC_DEF0,
        0o100644,
        0x0000_0001_0004_0200,
        1000,
        1001,
        1_735_689_600,
    );
    stx.stx_mtime = StatxTimestamp::new(1_735_689_600, 123_456_789);
    stx.stx_nlink = 3;

    let raw = encode_statx(&stx);
    if raw.len() != 256 {
        return false;
    }

    // Verify exact Linux x86_64 UAPI field byte offsets directly in wire bytes.
    let mask = read_u32_le(&raw, 0x00);
    let blksize = read_u32_le(&raw, 0x04);
    let nlink = read_u32_le(&raw, 0x10);
    let uid = read_u32_le(&raw, 0x14);
    let gid = read_u32_le(&raw, 0x18);
    let mode = read_u16_le(&raw, 0x1C);
    let ino = read_u64_le(&raw, 0x20);
    let size = read_u64_le(&raw, 0x28);
    let mtime_sec = read_u64_le(&raw, 0x70) as i64;
    let mtime_nsec = read_u32_le(&raw, 0x78);

    if mask != (STATX_BASIC_STATS | STATX_BTIME)
        || blksize != 4096
        || nlink != 3
        || uid != 1000
        || gid != 1001
        || mode != 0o100644
        || ino != 0x1234_5678_9ABC_DEF0
        || size != 0x0000_0001_0004_0200
        || mtime_sec != 1_735_689_600
        || mtime_nsec != 123_456_789
    {
        return false;
    }

    decode_statx(&raw) == stx
}

fn test_eventfd_and_getrandom() -> bool {
    // Standard counter mode.
    let Ok(efd) = EventFd::new(5, EFD_NONBLOCK | EFD_CLOEXEC) else {
        return false;
    };
    if !efd.is_nonblock() || !efd.is_cloexec() || efd.is_semaphore() {
        return false;
    }
    if efd.write(7).is_err() || efd.value() != 12 {
        return false;
    }
    if efd.poll_mask() != (EPOLLIN | EPOLLOUT) {
        return false;
    }
    if efd.read() != Ok(12) || efd.value() != 0 {
        return false;
    }
    if efd.read() != Err(EAGAIN) || efd.poll_mask() != EPOLLOUT {
        return false;
    }
    if efd.write(u64::MAX) != Err(EINVAL) {
        return false;
    }
    if efd.write(EFD_COUNTER_MAX).is_err() || efd.write(1) != Err(EAGAIN) {
        return false;
    }
    if efd.poll_mask() != EPOLLIN || efd.read() != Ok(EFD_COUNTER_MAX) {
        return false;
    }

    // Semaphore mode: each read decrements by 1 and yields 1.
    let Ok(sem) = EventFd::new(2, EFD_SEMAPHORE | EFD_NONBLOCK) else {
        return false;
    };
    let mut wire = [0u8; 8];
    if sem.write_bytes(&1u64.to_le_bytes()) != Ok(8) || sem.value() != 3 {
        return false;
    }
    for remaining in [2u64, 1, 0] {
        if sem.read_bytes(&mut wire) != Ok(8) {
            return false;
        }
        if u64::from_le_bytes(wire) != 1 || sem.value() != remaining {
            return false;
        }
    }
    if sem.read() != Err(EAGAIN) {
        return false;
    }

    // Invalid flags rejected.
    if EventFd::new(0, 0x4000).is_ok() {
        return false;
    }

    // EventFdTable lifecycle.
    let mut efd_table = EventFdTable::new();
    let Ok(fd) = efd_table.create(4, EFD_NONBLOCK) else {
        return false;
    };
    if efd_table.write(fd, 6).is_err()
        || efd_table.poll_mask(fd) != Some(EPOLLIN | EPOLLOUT)
        || efd_table.read(fd) != Ok(10)
        || efd_table.close(fd) != 0
        || efd_table.read(fd) != Err(EBADF)
    {
        return false;
    }

    // getrandom validation and CSPRNG fill.
    let mut rnd = [0u8; 32];
    if getrandom_fill(&mut rnd, GRND_RANDOM | GRND_INSECURE) != Err(EINVAL) {
        return false;
    }
    if getrandom_fill(&mut rnd, 0x8000) != Err(EINVAL) {
        return false;
    }
    if getrandom_fill(&mut rnd, GRND_NONBLOCK) != Ok(32) {
        return false;
    }
    rnd.iter().any(|&b| b != 0)
}

/// Runs deterministic verification for `getdents64`, `epoll`, `statx`, `eventfd2`, and `getrandom`.
#[allow(dead_code)]
pub fn linux_ext_selftest() -> bool {
    if !test_dirent64() {
        return false;
    }
    if !test_epoll() {
        return false;
    }
    if !test_statx() {
        return false;
    }
    if !test_eventfd_and_getrandom() {
        return false;
    }
    crate::serial_println!(
        "[wmos] linux_ext selftest ok dirent64=ok epoll=ok statx=ok eventfd=ok"
    );
    true
}
