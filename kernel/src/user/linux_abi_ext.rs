//! Extended Linux ABI Subsystems (`user/linux_abi_ext.rs`).
//!
//! Pure `#![no_std]` (plus `alloc`) implementations of four modern Linux userspace
//! subsystems required by Wayland compositors, file watchers, and sandboxed runtimes:
//! 1. `AF_UNIX` `SCM_RIGHTS` ancillary file-descriptor passing (`UnixSocketBus`)
//! 2. `memfd_create` (`SYS_MEMFD_CREATE = 319`) anonymous shared buffers with file sealing (`MemfdStore`)
//! 3. `inotify` (`SYS_INOTIFY_INIT1 = 294`, `ADD_WATCH = 254`, `RM_WATCH = 255`) directory event monitor (`InotifyTable`)
//! 4. Classic BPF `seccomp-bpf` (`SYS_SECCOMP = 317`) syscall filter verifier & evaluator (`validate_bpf_program`, `eval_seccomp_bpf`)

use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec::Vec;

// ============================================================================
// Common Linux x86_64 Errno & Syscall Numbers
// ============================================================================

/// Negated Linux errno values returned across syscall boundaries.
#[allow(dead_code)]
pub const EPERM: i64 = -1;
#[allow(dead_code)]
pub const ENOENT: i64 = -2;
#[allow(dead_code)]
pub const EBADF: i64 = -9;
#[allow(dead_code)]
pub const EAGAIN: i64 = -11;
#[allow(dead_code)]
pub const ENOMEM: i64 = -12;
#[allow(dead_code)]
pub const EINVAL: i64 = -22;
#[allow(dead_code)]
pub const EPIPE: i64 = -32;

/// Linux x86_64 extended ABI syscall numbers.
#[allow(dead_code)]
pub const SYS_SENDMSG: u64 = 46;
#[allow(dead_code)]
pub const SYS_RECVMSG: u64 = 47;
#[allow(dead_code)]
pub const SYS_INOTIFY_ADD_WATCH: u64 = 254;
#[allow(dead_code)]
pub const SYS_INOTIFY_RM_WATCH: u64 = 255;
#[allow(dead_code)]
pub const SYS_INOTIFY_INIT1: u64 = 294;
#[allow(dead_code)]
pub const SYS_SECCOMP: u64 = 317;
#[allow(dead_code)]
pub const SYS_MEMFD_CREATE: u64 = 319;

// ============================================================================
// 1. AF_UNIX SCM_RIGHTS Ancillary FD Passing
// ============================================================================

/// Socket-level control message domain (`SOL_SOCKET`).
#[allow(dead_code)]
pub const SOL_SOCKET: i32 = 1;

/// Ancillary control message type carrying open file descriptors (`SCM_RIGHTS`).
#[allow(dead_code)]
pub const SCM_RIGHTS: i32 = 1;

/// Linux `SCM_MAX_FD` per-message file descriptor limit.
#[allow(dead_code)]
pub const MAX_SCM_RIGHTS_FDS: usize = 253;

const MAX_UNIX_QUEUE_LEN: usize = 256;

/// Atomic `AF_UNIX` datagram/stream message carrying payload bytes and transferred FDs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct UnixMsg {
    pub data: Vec<u8>,
    pub rights_fds: Vec<i32>,
}

struct UnixEndpoint {
    peer: u32,
    rx_queue: VecDeque<UnixMsg>,
}

/// In-kernel `AF_UNIX` message bus supporting atomic payload + `SCM_RIGHTS` FD transfer.
#[allow(dead_code)]
pub struct UnixSocketBus {
    next_id: u32,
    endpoints: BTreeMap<u32, UnixEndpoint>,
}

#[allow(dead_code)]
impl UnixSocketBus {
    /// Creates an empty `AF_UNIX` socket bus.
    pub fn new() -> Self {
        Self {
            next_id: 1,
            endpoints: BTreeMap::new(),
        }
    }

    fn alloc_id(&mut self) -> u32 {
        loop {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1);
            if self.next_id == 0 {
                self.next_id = 1;
            }
            if id != 0 && !self.endpoints.contains_key(&id) {
                return id;
            }
        }
    }

    /// Creates a connected bidirectional `AF_UNIX` socket pair `(end_a, end_b)`.
    pub fn create_pair(&mut self) -> (u32, u32) {
        let a = self.alloc_id();
        self.endpoints.insert(
            a,
            UnixEndpoint {
                peer: 0,
                rx_queue: VecDeque::new(),
            },
        );
        let b = self.alloc_id();
        if let Some(ep_a) = self.endpoints.get_mut(&a) {
            ep_a.peer = b;
        }
        self.endpoints.insert(
            b,
            UnixEndpoint {
                peer: a,
                rx_queue: VecDeque::new(),
            },
        );
        (a, b)
    }

    /// Atomically enqueues `data` and `SCM_RIGHTS` descriptors `fds` onto `sock_id`'s peer.
    pub fn sendmsg(&mut self, sock_id: u32, data: &[u8], fds: &[i32]) -> Result<usize, i64> {
        if fds.len() > MAX_SCM_RIGHTS_FDS {
            return Err(EINVAL);
        }
        if fds.iter().any(|&fd| fd < 0) {
            return Err(EBADF);
        }
        let peer_id = match self.endpoints.get(&sock_id) {
            Some(ep) => ep.peer,
            None => return Err(EBADF),
        };
        let peer = match self.endpoints.get_mut(&peer_id) {
            Some(ep) => ep,
            None => return Err(EPIPE),
        };
        if peer.rx_queue.len() >= MAX_UNIX_QUEUE_LEN {
            return Err(EAGAIN);
        }
        peer.rx_queue.push_back(UnixMsg {
            data: data.to_vec(),
            rights_fds: fds.to_vec(),
        });
        Ok(data.len())
    }

    /// Dequeues the next pending `UnixMsg` (payload + `SCM_RIGHTS` FDs) for `sock_id`.
    pub fn recvmsg(&mut self, sock_id: u32) -> Option<UnixMsg> {
        self.endpoints
            .get_mut(&sock_id)
            .and_then(|ep| ep.rx_queue.pop_front())
    }

    /// Closes endpoint `sock_id`; future sends from its peer return `-EPIPE`,
    /// while messages already queued on the peer remain readable until drained.
    pub fn close(&mut self, sock_id: u32) {
        self.endpoints.remove(&sock_id);
    }

    /// Returns whether endpoint `sock_id` is currently open.
    pub fn is_open(&self, sock_id: u32) -> bool {
        self.endpoints.contains_key(&sock_id)
    }

    /// Returns the number of queued unread messages waiting on `sock_id`.
    pub fn pending_count(&self, sock_id: u32) -> usize {
        self.endpoints
            .get(&sock_id)
            .map(|ep| ep.rx_queue.len())
            .unwrap_or(0)
    }
}

impl Default for UnixSocketBus {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 2. memfd_create (SYS_MEMFD_CREATE = 319) + File Sealing
// ============================================================================

/// Set close-on-exec (`FD_CLOEXEC`) on the new memfd descriptor.
#[allow(dead_code)]
pub const MFD_CLOEXEC: u32 = 0x0001;

/// Allow future `F_ADD_SEALS` operations on the new memfd descriptor.
#[allow(dead_code)]
pub const MFD_ALLOW_SEALING: u32 = 0x0002;

/// Prevent adding any further seals to this memfd.
#[allow(dead_code)]
pub const F_SEAL_SEAL: u32 = 0x0001;

/// Prevent reducing the size of this memfd via `truncate`.
#[allow(dead_code)]
pub const F_SEAL_SHRINK: u32 = 0x0002;

/// Prevent increasing the size of this memfd via `write` or `truncate`.
#[allow(dead_code)]
pub const F_SEAL_GROW: u32 = 0x0004;

/// Prevent modifying the contents of this memfd via `write`.
#[allow(dead_code)]
pub const F_SEAL_WRITE: u32 = 0x0008;

/// Linux `fcntl(2)` command to add seals to a memfd.
#[allow(dead_code)]
pub const F_ADD_SEALS: u32 = 1033;

/// Linux `fcntl(2)` command to query active seals on a memfd.
#[allow(dead_code)]
pub const F_GET_SEALS: u32 = 1034;

const ALL_VALID_SEALS: u32 = F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_WRITE;
const MAX_MEMFD_BYTES: usize = 16 * 1024 * 1024;

struct MemfdEntry {
    name: String,
    flags: u32,
    seals: u32,
    data: Vec<u8>,
}

/// Kernel store for anonymous `memfd_create` buffers with Linux file-sealing enforcement.
#[allow(dead_code)]
pub struct MemfdStore {
    next_id: u32,
    entries: BTreeMap<u32, MemfdEntry>,
}

#[allow(dead_code)]
impl MemfdStore {
    /// Creates an empty `MemfdStore`.
    pub fn new() -> Self {
        Self {
            next_id: 1,
            entries: BTreeMap::new(),
        }
    }

    fn alloc_id(&mut self) -> u32 {
        loop {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1);
            if self.next_id == 0 {
                self.next_id = 1;
            }
            if id != 0 && !self.entries.contains_key(&id) {
                return id;
            }
        }
    }

    /// Creates an anonymous memory-backed file.
    ///
    /// Matches Linux `memfd_create(2)`: unless `MFD_ALLOW_SEALING` is set in `flags`,
    /// the descriptor starts with `F_SEAL_SEAL` active so later `add_seals` calls fail with `-EPERM`.
    pub fn create(&mut self, name: &str, flags: u32) -> u32 {
        let id = self.alloc_id();
        let initial_seals = if (flags & MFD_ALLOW_SEALING) != 0 {
            0
        } else {
            F_SEAL_SEAL
        };
        self.entries.insert(
            id,
            MemfdEntry {
                name: String::from(name),
                flags,
                seals: initial_seals,
                data: Vec::new(),
            },
        );
        id
    }

    /// Writes `data` at byte `offset`, enforcing `F_SEAL_WRITE` and `F_SEAL_GROW`.
    pub fn write(&mut self, id: u32, offset: usize, data: &[u8]) -> Result<usize, i64> {
        let entry = match self.entries.get_mut(&id) {
            Some(e) => e,
            None => return Err(EBADF),
        };
        if (entry.seals & F_SEAL_WRITE) != 0 {
            return Err(EPERM);
        }
        let end = match offset.checked_add(data.len()) {
            Some(v) => v,
            None => return Err(EINVAL),
        };
        if end > MAX_MEMFD_BYTES {
            return Err(ENOMEM);
        }
        if end > entry.data.len() {
            if (entry.seals & F_SEAL_GROW) != 0 {
                return Err(EPERM);
            }
            entry.data.resize(end, 0);
        }
        if !data.is_empty() {
            entry.data[offset..end].copy_from_slice(data);
        }
        Ok(data.len())
    }

    /// Reads bytes starting at `offset` into `out`, returning the number of bytes copied.
    pub fn read(&self, id: u32, offset: usize, out: &mut [u8]) -> Result<usize, i64> {
        let entry = match self.entries.get(&id) {
            Some(e) => e,
            None => return Err(EBADF),
        };
        if offset >= entry.data.len() || out.is_empty() {
            return Ok(0);
        }
        let avail = entry.data.len() - offset;
        let count = avail.min(out.len());
        out[..count].copy_from_slice(&entry.data[offset..offset + count]);
        Ok(count)
    }

    /// Resizes memfd `id` to `new_len`, enforcing `F_SEAL_SHRINK` and `F_SEAL_GROW`.
    pub fn truncate(&mut self, id: u32, new_len: usize) -> Result<(), i64> {
        let entry = match self.entries.get_mut(&id) {
            Some(e) => e,
            None => return Err(EBADF),
        };
        if new_len > MAX_MEMFD_BYTES {
            return Err(ENOMEM);
        }
        let cur_len = entry.data.len();
        if new_len < cur_len && (entry.seals & F_SEAL_SHRINK) != 0 {
            return Err(EPERM);
        }
        if new_len > cur_len && (entry.seals & F_SEAL_GROW) != 0 {
            return Err(EPERM);
        }
        entry.data.resize(new_len, 0);
        Ok(())
    }

    /// Adds `seals` to memfd `id`, returning the resulting seal bitmask or `-EPERM` if `F_SEAL_SEAL` is set.
    pub fn add_seals(&mut self, id: u32, seals: u32) -> Result<u32, i64> {
        if (seals & !ALL_VALID_SEALS) != 0 {
            return Err(EINVAL);
        }
        let entry = match self.entries.get_mut(&id) {
            Some(e) => e,
            None => return Err(EBADF),
        };
        if (entry.seals & F_SEAL_SEAL) != 0 {
            return Err(EPERM);
        }
        entry.seals |= seals;
        Ok(entry.seals)
    }

    /// Queries the active seal bitmask for memfd `id`.
    pub fn get_seals(&self, id: u32) -> Option<u32> {
        self.entries.get(&id).map(|e| e.seals)
    }

    /// Returns the current byte length of memfd `id`.
    pub fn size(&self, id: u32) -> Option<usize> {
        self.entries.get(&id).map(|e| e.data.len())
    }

    /// Returns the creation flags of memfd `id`.
    pub fn flags(&self, id: u32) -> Option<u32> {
        self.entries.get(&id).map(|e| e.flags)
    }

    /// Returns the debug name assigned to memfd `id`.
    pub fn name(&self, id: u32) -> Option<&str> {
        self.entries.get(&id).map(|e| e.name.as_str())
    }

    /// Closes and releases memfd `id`.
    pub fn close(&mut self, id: u32) -> bool {
        self.entries.remove(&id).is_some()
    }
}

impl Default for MemfdStore {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 3. inotify File Event Monitor (INIT1 = 294, ADD_WATCH = 254, RM_WATCH = 255)
// ============================================================================

/// File was modified (`IN_MODIFY`).
#[allow(dead_code)]
pub const IN_MODIFY: u32 = 0x0002;

/// File was moved into watched directory (`IN_MOVED_TO`).
#[allow(dead_code)]
pub const IN_MOVED_TO: u32 = 0x0080;

/// File or directory was created in watched directory (`IN_CREATE`).
#[allow(dead_code)]
pub const IN_CREATE: u32 = 0x0100;

/// File or directory was deleted from watched directory (`IN_DELETE`).
#[allow(dead_code)]
pub const IN_DELETE: u32 = 0x0200;

/// Subject of event is a directory (`IN_ISDIR`).
#[allow(dead_code)]
pub const IN_ISDIR: u32 = 0x4000_0000;

/// Event queue overflowed (`IN_Q_OVERFLOW`).
#[allow(dead_code)]
pub const IN_Q_OVERFLOW: u32 = 0x4000;

/// `inotify_init1` non-blocking flag (`IN_NONBLOCK`).
#[allow(dead_code)]
pub const IN_NONBLOCK: u32 = 0x0000_0800;

/// `inotify_init1` close-on-exec flag (`IN_CLOEXEC`).
#[allow(dead_code)]
pub const IN_CLOEXEC: u32 = 0x0008_0000;

/// Fixed 16-byte Linux `struct inotify_event` header size.
#[allow(dead_code)]
pub const INOTIFY_EVENT_HDR_LEN: usize = 16;

const MAX_INOTIFY_QUEUE_LEN: usize = 1024;

/// Decoded Linux `inotify` filesystem event.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct InotifyEvent {
    pub wd: i32,
    pub mask: u32,
    pub cookie: u32,
    pub name: String,
}

/// Encodes `ev` into the authentic Linux wire format:
/// 16-byte little-endian `struct inotify_event` header (`wd`, `mask`, `cookie`, `len`)
/// followed by a NUL-terminated, 4-byte-aligned `name` payload (or 0 payload bytes if `name` is empty).
#[allow(dead_code)]
pub fn encode_inotify_event(ev: &InotifyEvent) -> Vec<u8> {
    let name_bytes = ev.name.as_bytes();
    let padded_name_len = if name_bytes.is_empty() {
        0usize
    } else {
        (name_bytes.len() + 1 + 3) & !3
    };

    let mut out = Vec::with_capacity(INOTIFY_EVENT_HDR_LEN + padded_name_len);
    out.extend_from_slice(&ev.wd.to_le_bytes());
    out.extend_from_slice(&ev.mask.to_le_bytes());
    out.extend_from_slice(&ev.cookie.to_le_bytes());
    out.extend_from_slice(&(padded_name_len as u32).to_le_bytes());

    if padded_name_len > 0 {
        out.extend_from_slice(name_bytes);
        let pad = padded_name_len - name_bytes.len();
        out.resize(out.len() + pad, 0u8);
    }
    out
}

/// Decodes a single Linux `struct inotify_event` from the front of `buf`, returning `(event, bytes_consumed)`.
#[allow(dead_code)]
pub fn decode_inotify_event(buf: &[u8]) -> Option<(InotifyEvent, usize)> {
    if buf.len() < INOTIFY_EVENT_HDR_LEN {
        return None;
    }
    let wd = i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let mask = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let cookie = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let name_len = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]) as usize;
    let total = INOTIFY_EVENT_HDR_LEN.checked_add(name_len)?;
    if total > buf.len() {
        return None;
    }
    let raw_name = &buf[INOTIFY_EVENT_HDR_LEN..total];
    let nul_pos = raw_name
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(raw_name.len());
    let name = String::from(String::from_utf8_lossy(&raw_name[..nul_pos]));
    Some((
        InotifyEvent {
            wd,
            mask,
            cookie,
            name,
        },
        total,
    ))
}

fn normalize_watch_path(path: &str) -> &str {
    if path == "/" {
        return "/";
    }
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/"
    } else {
        trimmed
    }
}

struct InotifyWatch {
    wd: i32,
    path: String,
    mask: u32,
}

struct InotifyInstance {
    next_wd: i32,
    watches: Vec<InotifyWatch>,
    queue: VecDeque<InotifyEvent>,
}

/// Kernel table managing `inotify` instances, directory watches, and pending event queues.
#[allow(dead_code)]
pub struct InotifyTable {
    next_inst: u32,
    instances: BTreeMap<u32, InotifyInstance>,
}

#[allow(dead_code)]
impl InotifyTable {
    /// Creates an empty `InotifyTable`.
    pub fn new() -> Self {
        Self {
            next_inst: 1,
            instances: BTreeMap::new(),
        }
    }

    fn alloc_inst(&mut self) -> u32 {
        loop {
            let id = self.next_inst;
            self.next_inst = self.next_inst.wrapping_add(1);
            if self.next_inst == 0 {
                self.next_inst = 1;
            }
            if id != 0 && !self.instances.contains_key(&id) {
                return id;
            }
        }
    }

    /// Initializes a new `inotify` instance and returns its handle ID.
    pub fn init(&mut self) -> u32 {
        let id = self.alloc_inst();
        self.instances.insert(
            id,
            InotifyInstance {
                next_wd: 1,
                watches: Vec::new(),
                queue: VecDeque::new(),
            },
        );
        id
    }

    /// Adds or updates a watch on `path` for event bitmask `mask`, returning its watch descriptor (`wd`).
    pub fn add_watch(&mut self, inst: u32, path: &str, mask: u32) -> Result<i32, i64> {
        if path.is_empty() || mask == 0 {
            return Err(EINVAL);
        }
        let instance = match self.instances.get_mut(&inst) {
            Some(i) => i,
            None => return Err(EBADF),
        };
        let norm = normalize_watch_path(path);
        if let Some(existing) = instance.watches.iter_mut().find(|w| w.path == norm) {
            existing.mask = mask;
            return Ok(existing.wd);
        }
        let wd = instance.next_wd;
        if wd == i32::MAX {
            return Err(ENOMEM);
        }
        instance.next_wd += 1;
        instance.watches.push(InotifyWatch {
            wd,
            path: String::from(norm),
            mask,
        });
        Ok(wd)
    }

    /// Removes watch descriptor `wd` from `inotify` instance `inst`.
    pub fn rm_watch(&mut self, inst: u32, wd: i32) -> Result<(), i64> {
        let instance = match self.instances.get_mut(&inst) {
            Some(i) => i,
            None => return Err(EBADF),
        };
        let Some(pos) = instance.watches.iter().position(|w| w.wd == wd) else {
            return Err(EINVAL);
        };
        instance.watches.remove(pos);
        Ok(())
    }

    /// Broadcasts a filesystem event on `dir_path` for entry `name` to all matching watches.
    pub fn notify_fs_event(&mut self, dir_path: &str, name: &str, mask: u32) {
        self.notify_fs_event_with_cookie(dir_path, name, mask, 0);
    }

    /// Broadcasts a filesystem event with an explicit rename correlation `cookie`.
    pub fn notify_fs_event_with_cookie(
        &mut self,
        dir_path: &str,
        name: &str,
        mask: u32,
        cookie: u32,
    ) {
        if dir_path.is_empty() || mask == 0 {
            return;
        }
        let norm = normalize_watch_path(dir_path);
        for instance in self.instances.values_mut() {
            for watch in &instance.watches {
                if watch.path == norm && (watch.mask & mask) != 0 {
                    if instance.queue.len() < MAX_INOTIFY_QUEUE_LEN {
                        instance.queue.push_back(InotifyEvent {
                            wd: watch.wd,
                            mask,
                            cookie,
                            name: String::from(name),
                        });
                    } else if instance
                        .queue
                        .back()
                        .map(|ev| ev.mask != IN_Q_OVERFLOW)
                        .unwrap_or(true)
                    {
                        instance.queue.pop_back();
                        instance.queue.push_back(InotifyEvent {
                            wd: -1,
                            mask: IN_Q_OVERFLOW,
                            cookie: 0,
                            name: String::new(),
                        });
                    }
                }
            }
        }
    }

    /// Drains and returns all queued events for `inotify` instance `inst` in FIFO order.
    pub fn read_events(&mut self, inst: u32) -> Vec<InotifyEvent> {
        let Some(instance) = self.instances.get_mut(&inst) else {
            return Vec::new();
        };
        instance.queue.drain(..).collect()
    }

    /// Closes `inotify` instance `inst` and drops all its watches and queued events.
    pub fn close(&mut self, inst: u32) -> bool {
        self.instances.remove(&inst).is_some()
    }
}

impl Default for InotifyTable {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================================================
// 4. Classic BPF seccomp-bpf Syscall Filter VM (SYS_SECCOMP = 317)
// ============================================================================

/// Linux `AUDIT_ARCH_X86_64` (`EM_X86_64 | __AUDIT_ARCH_64BIT | __AUDIT_ARCH_LE`).
#[allow(dead_code)]
pub const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;

/// `seccomp(2)` operation codes.
#[allow(dead_code)]
pub const SECCOMP_SET_MODE_STRICT: u32 = 0;
#[allow(dead_code)]
pub const SECCOMP_SET_MODE_FILTER: u32 = 1;

/// Seccomp filter verdict actions (`<linux/seccomp.h>`).
#[allow(dead_code)]
pub const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
#[allow(dead_code)]
pub const SECCOMP_RET_KILL_THREAD: u32 = 0x0000_0000;
#[allow(dead_code)]
pub const SECCOMP_RET_TRAP: u32 = 0x0003_0000;
#[allow(dead_code)]
pub const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
#[allow(dead_code)]
pub const SECCOMP_RET_TRACE: u32 = 0x7FF0_0000;
#[allow(dead_code)]
pub const SECCOMP_RET_LOG: u32 = 0x7FFC_0000;
#[allow(dead_code)]
pub const SECCOMP_RET_ALLOW: u32 = 0x7FFF_0000;
#[allow(dead_code)]
pub const SECCOMP_RET_ACTION_FULL: u32 = 0xFFFF_0000;
#[allow(dead_code)]
pub const SECCOMP_RET_DATA: u32 = 0x0000_FFFF;

/// Classic BPF instruction classes (`code & 0x07`).
#[allow(dead_code)]
pub const BPF_LD: u16 = 0x00;
#[allow(dead_code)]
pub const BPF_LDX: u16 = 0x01;
#[allow(dead_code)]
pub const BPF_ST: u16 = 0x02;
#[allow(dead_code)]
pub const BPF_STX: u16 = 0x03;
#[allow(dead_code)]
pub const BPF_ALU: u16 = 0x04;
#[allow(dead_code)]
pub const BPF_JMP: u16 = 0x05;
#[allow(dead_code)]
pub const BPF_RET: u16 = 0x06;
#[allow(dead_code)]
pub const BPF_MISC: u16 = 0x07;

/// Classic BPF load/store size & addressing modes.
#[allow(dead_code)]
pub const BPF_W: u16 = 0x00;
#[allow(dead_code)]
pub const BPF_H: u16 = 0x08;
#[allow(dead_code)]
pub const BPF_B: u16 = 0x10;
#[allow(dead_code)]
pub const BPF_IMM: u16 = 0x00;
#[allow(dead_code)]
pub const BPF_ABS: u16 = 0x20;
#[allow(dead_code)]
pub const BPF_MEM: u16 = 0x60;
#[allow(dead_code)]
pub const BPF_LEN: u16 = 0x80;

/// Classic BPF ALU/JMP/RET operand sources.
#[allow(dead_code)]
pub const BPF_K: u16 = 0x00;
#[allow(dead_code)]
pub const BPF_X: u16 = 0x08;
#[allow(dead_code)]
pub const BPF_A: u16 = 0x10;

/// Classic BPF ALU operations (`code & 0xF0`).
#[allow(dead_code)]
pub const BPF_ADD: u16 = 0x00;
#[allow(dead_code)]
pub const BPF_SUB: u16 = 0x10;
#[allow(dead_code)]
pub const BPF_MUL: u16 = 0x20;
#[allow(dead_code)]
pub const BPF_DIV: u16 = 0x30;
#[allow(dead_code)]
pub const BPF_OR: u16 = 0x40;
#[allow(dead_code)]
pub const BPF_AND: u16 = 0x50;
#[allow(dead_code)]
pub const BPF_LSH: u16 = 0x60;
#[allow(dead_code)]
pub const BPF_RSH: u16 = 0x70;
#[allow(dead_code)]
pub const BPF_NEG: u16 = 0x80;
#[allow(dead_code)]
pub const BPF_MOD: u16 = 0x90;
#[allow(dead_code)]
pub const BPF_XOR: u16 = 0xA0;

/// Classic BPF jump operations (`code & 0xF0`).
#[allow(dead_code)]
pub const BPF_JA: u16 = 0x00;
#[allow(dead_code)]
pub const BPF_JEQ: u16 = 0x10;
#[allow(dead_code)]
pub const BPF_JGT: u16 = 0x20;
#[allow(dead_code)]
pub const BPF_JGE: u16 = 0x30;
#[allow(dead_code)]
pub const BPF_JSET: u16 = 0x40;

/// Classic BPF register transfer operations (`BPF_MISC`).
#[allow(dead_code)]
pub const BPF_TAX: u16 = 0x00;
#[allow(dead_code)]
pub const BPF_TXA: u16 = 0x80;

/// Classic BPF program & scratchpad limits matching Linux `<linux/filter.h>`.
#[allow(dead_code)]
pub const BPF_MAXINSNS: usize = 4096;
#[allow(dead_code)]
pub const BPF_MEMWORDS: usize = 16;

/// Byte offsets inside the 64-byte Linux `struct seccomp_data` ABI layout.
#[allow(dead_code)]
pub const SECCOMP_DATA_NR_OFF: u32 = 0;
#[allow(dead_code)]
pub const SECCOMP_DATA_ARCH_OFF: u32 = 4;
#[allow(dead_code)]
pub const SECCOMP_DATA_IP_LO_OFF: u32 = 8;
#[allow(dead_code)]
pub const SECCOMP_DATA_IP_HI_OFF: u32 = 12;
#[allow(dead_code)]
pub const SECCOMP_DATA_ARGS_OFF: u32 = 16;
#[allow(dead_code)]
pub const SECCOMP_DATA_SIZE: u32 = 64;

/// Authentic 8-byte Linux `struct sock_filter` classic BPF instruction.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct SockFilter {
    pub code: u16,
    pub jt: u8,
    pub jf: u8,
    pub k: u32,
}

#[allow(dead_code)]
impl SockFilter {
    /// Constructs a non-branching classic BPF instruction (`BPF_STMT`).
    pub const fn stmt(code: u16, k: u32) -> Self {
        Self {
            code,
            jt: 0,
            jf: 0,
            k,
        }
    }

    /// Constructs a conditional/branching classic BPF instruction (`BPF_JUMP`).
    pub const fn jump(code: u16, k: u32, jt: u8, jf: u8) -> Self {
        Self { code, jt, jf, k }
    }
}

/// Authentic 64-byte Linux `struct seccomp_data` passed as input to a seccomp-bpf filter.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct SeccompData {
    pub nr: u32,
    pub arch: u32,
    pub instruction_pointer: u64,
    pub args: [u64; 6],
}

impl SeccompData {
    fn to_le_bytes(self) -> [u8; 64] {
        let mut buf = [0u8; 64];
        buf[0..4].copy_from_slice(&self.nr.to_le_bytes());
        buf[4..8].copy_from_slice(&self.arch.to_le_bytes());
        buf[8..16].copy_from_slice(&self.instruction_pointer.to_le_bytes());
        for (i, arg) in self.args.iter().enumerate() {
            let off = 16 + i * 8;
            buf[off..off + 8].copy_from_slice(&arg.to_le_bytes());
        }
        buf
    }
}

fn is_valid_ret(code: u16) -> bool {
    code == (BPF_RET | BPF_K) || code == (BPF_RET | BPF_A)
}

/// Validates a classic BPF seccomp filter program:
/// - Non-empty and within `BPF_MAXINSNS`
/// - Every opcode is supported by the seccomp-bpf subset
/// - All `BPF_LD | BPF_W | BPF_ABS` offsets are 4-byte aligned and within `struct seccomp_data` (64 bytes)
/// - All jump targets are strictly forward (forbids backward jumps and loops) and in bounds
/// - Final instruction is a valid `BPF_RET`, guaranteeing termination on every path
#[allow(dead_code)]
pub fn validate_bpf_program(prog: &[SockFilter]) -> Result<(), &'static str> {
    if prog.is_empty() {
        return Err("seccomp-bpf: empty program");
    }
    if prog.len() > BPF_MAXINSNS {
        return Err("seccomp-bpf: program exceeds BPF_MAXINSNS");
    }

    let last = prog[prog.len() - 1];
    if !is_valid_ret(last.code) {
        return Err("seccomp-bpf: program must terminate with BPF_RET");
    }

    for (pc, insn) in prog.iter().enumerate() {
        let class = insn.code & 0x07;
        match class {
            BPF_LD => match insn.code {
                c if c == (BPF_LD | BPF_W | BPF_ABS) => {
                    if insn.k >= SECCOMP_DATA_SIZE || (insn.k & 3) != 0 {
                        return Err("seccomp-bpf: invalid seccomp_data load offset");
                    }
                }
                c if c == (BPF_LD | BPF_IMM) || c == (BPF_LD | BPF_W | BPF_LEN) => {}
                c if c == (BPF_LD | BPF_MEM) => {
                    if (insn.k as usize) >= BPF_MEMWORDS {
                        return Err("seccomp-bpf: scratch memory index out of bounds");
                    }
                }
                _ => return Err("seccomp-bpf: unsupported BPF_LD opcode"),
            },
            BPF_LDX => match insn.code {
                c if c == (BPF_LDX | BPF_IMM) || c == (BPF_LDX | BPF_W | BPF_LEN) => {}
                c if c == (BPF_LDX | BPF_MEM) => {
                    if (insn.k as usize) >= BPF_MEMWORDS {
                        return Err("seccomp-bpf: scratch memory index out of bounds");
                    }
                }
                _ => return Err("seccomp-bpf: unsupported BPF_LDX opcode"),
            },
            BPF_ST | BPF_STX => {
                if insn.code != class {
                    return Err("seccomp-bpf: unsupported store opcode");
                }
                if (insn.k as usize) >= BPF_MEMWORDS {
                    return Err("seccomp-bpf: scratch memory index out of bounds");
                }
            }
            BPF_ALU => {
                let op = insn.code & 0xF0;
                let src = insn.code & 0x08;
                let extra = insn.code & !0xFF;
                if extra != 0 {
                    return Err("seccomp-bpf: invalid BPF_ALU high bits");
                }
                match op {
                    BPF_ADD | BPF_SUB | BPF_MUL | BPF_OR | BPF_AND | BPF_LSH | BPF_RSH
                    | BPF_XOR => {}
                    BPF_DIV | BPF_MOD => {
                        if src == BPF_K && insn.k == 0 {
                            return Err("seccomp-bpf: division by zero");
                        }
                    }
                    BPF_NEG => {
                        if src != BPF_K {
                            return Err("seccomp-bpf: invalid BPF_NEG source");
                        }
                    }
                    _ => return Err("seccomp-bpf: unsupported BPF_ALU operation"),
                }
            }
            BPF_JMP => {
                let extra = insn.code & !0xFF;
                if extra != 0 {
                    return Err("seccomp-bpf: invalid BPF_JMP high bits");
                }
                let op = insn.code & 0xF0;
                if op == BPF_JA {
                    if (insn.code & 0x08) != 0 {
                        return Err("seccomp-bpf: invalid BPF_JA source");
                    }
                    if (insn.k as i32) < 0 {
                        return Err("seccomp-bpf: backward jump forbidden");
                    }
                    let target = match (pc + 1).checked_add(insn.k as usize) {
                        Some(t) => t,
                        None => return Err("seccomp-bpf: jump target overflow"),
                    };
                    if target >= prog.len() {
                        return Err("seccomp-bpf: jump target out of bounds");
                    }
                } else {
                    match op {
                        BPF_JEQ | BPF_JGT | BPF_JGE | BPF_JSET => {
                            let t_target = pc + 1 + insn.jt as usize;
                            let f_target = pc + 1 + insn.jf as usize;
                            if t_target >= prog.len() || f_target >= prog.len() {
                                return Err("seccomp-bpf: conditional jump target out of bounds");
                            }
                        }
                        _ => return Err("seccomp-bpf: unsupported BPF_JMP operation"),
                    }
                }
            }
            BPF_RET => {
                if !is_valid_ret(insn.code) {
                    return Err("seccomp-bpf: unsupported BPF_RET mode");
                }
            }
            BPF_MISC => {
                if insn.code != (BPF_MISC | BPF_TAX) && insn.code != (BPF_MISC | BPF_TXA) {
                    return Err("seccomp-bpf: unsupported BPF_MISC operation");
                }
            }
            _ => return Err("seccomp-bpf: unsupported instruction class"),
        }
    }

    Ok(())
}

/// Evaluates a classic BPF seccomp filter against `data`, returning a `SECCOMP_RET_*` action.
///
/// Fails closed (`SECCOMP_RET_KILL_PROCESS`) if `prog` fails verification or attempts
/// a runtime divide/modulo by zero.
#[allow(dead_code)]
pub fn eval_seccomp_bpf(prog: &[SockFilter], data: &SeccompData) -> u32 {
    if validate_bpf_program(prog).is_err() {
        return SECCOMP_RET_KILL_PROCESS;
    }

    let raw = data.to_le_bytes();
    let mut a: u32 = 0;
    let mut x: u32 = 0;
    let mut mem = [0u32; BPF_MEMWORDS];
    let mut pc: usize = 0;

    while pc < prog.len() {
        let insn = prog[pc];
        let class = insn.code & 0x07;
        match class {
            BPF_LD => match insn.code {
                c if c == (BPF_LD | BPF_W | BPF_ABS) => {
                    let off = insn.k as usize;
                    a = u32::from_le_bytes([
                        raw[off],
                        raw[off + 1],
                        raw[off + 2],
                        raw[off + 3],
                    ]);
                }
                c if c == (BPF_LD | BPF_IMM) => a = insn.k,
                c if c == (BPF_LD | BPF_W | BPF_LEN) => a = SECCOMP_DATA_SIZE,
                c if c == (BPF_LD | BPF_MEM) => a = mem[insn.k as usize],
                _ => return SECCOMP_RET_KILL_PROCESS,
            },
            BPF_LDX => match insn.code {
                c if c == (BPF_LDX | BPF_IMM) => x = insn.k,
                c if c == (BPF_LDX | BPF_W | BPF_LEN) => x = SECCOMP_DATA_SIZE,
                c if c == (BPF_LDX | BPF_MEM) => x = mem[insn.k as usize],
                _ => return SECCOMP_RET_KILL_PROCESS,
            },
            BPF_ST => {
                mem[insn.k as usize] = a;
            }
            BPF_STX => {
                mem[insn.k as usize] = x;
            }
            BPF_ALU => {
                let op = insn.code & 0xF0;
                let rhs = if (insn.code & 0x08) == BPF_X {
                    x
                } else {
                    insn.k
                };
                match op {
                    BPF_ADD => a = a.wrapping_add(rhs),
                    BPF_SUB => a = a.wrapping_sub(rhs),
                    BPF_MUL => a = a.wrapping_mul(rhs),
                    BPF_DIV => {
                        if rhs == 0 {
                            return SECCOMP_RET_KILL_PROCESS;
                        }
                        a /= rhs;
                    }
                    BPF_MOD => {
                        if rhs == 0 {
                            return SECCOMP_RET_KILL_PROCESS;
                        }
                        a %= rhs;
                    }
                    BPF_OR => a |= rhs,
                    BPF_AND => a &= rhs,
                    BPF_XOR => a ^= rhs,
                    BPF_LSH => a = a.checked_shl(rhs).unwrap_or(0),
                    BPF_RSH => a = a.checked_shr(rhs).unwrap_or(0),
                    BPF_NEG => a = a.wrapping_neg(),
                    _ => return SECCOMP_RET_KILL_PROCESS,
                }
            }
            BPF_JMP => {
                let op = insn.code & 0xF0;
                if op == BPF_JA {
                    pc = pc + 1 + insn.k as usize;
                    continue;
                }
                let rhs = if (insn.code & 0x08) == BPF_X {
                    x
                } else {
                    insn.k
                };
                let cond = match op {
                    BPF_JEQ => a == rhs,
                    BPF_JGT => a > rhs,
                    BPF_JGE => a >= rhs,
                    BPF_JSET => (a & rhs) != 0,
                    _ => return SECCOMP_RET_KILL_PROCESS,
                };
                pc = pc + 1 + if cond { insn.jt } else { insn.jf } as usize;
                continue;
            }
            BPF_RET => {
                return if insn.code == (BPF_RET | BPF_A) {
                    a
                } else {
                    insn.k
                };
            }
            BPF_MISC => {
                if insn.code == (BPF_MISC | BPF_TAX) {
                    x = a;
                } else if insn.code == (BPF_MISC | BPF_TXA) {
                    a = x;
                } else {
                    return SECCOMP_RET_KILL_PROCESS;
                }
            }
            _ => return SECCOMP_RET_KILL_PROCESS,
        }
        pc += 1;
    }

    SECCOMP_RET_KILL_PROCESS
}

// ============================================================================
// 5. Integrated Extended Linux ABI Selftest
// ============================================================================

/// Runs deterministic verification across `AF_UNIX` `SCM_RIGHTS`, `memfd_create` + sealing,
/// `inotify` wire encoding/delivery, and `seccomp-bpf` validation/evaluation.
#[allow(dead_code)]
pub fn linux_abi_ext_selftest() -> bool {
    // 1. memfd_create + sealing enforcement
    let mut memfds = MemfdStore::new();
    let shm_fd = memfds.create("wl_shm_pool", MFD_CLOEXEC | MFD_ALLOW_SEALING);
    if memfds.get_seals(shm_fd) != Some(0) {
        return false;
    }
    let shm_payload = b"WMOS-WAYLAND-SHM-BUFFER";
    if memfds.write(shm_fd, 0, shm_payload) != Ok(shm_payload.len()) {
        return false;
    }
    if memfds.truncate(shm_fd, 32) != Ok(()) || memfds.truncate(shm_fd, shm_payload.len()) != Ok(())
    {
        return false;
    }
    if memfds.add_seals(shm_fd, F_SEAL_WRITE | F_SEAL_SHRINK)
        != Ok(F_SEAL_WRITE | F_SEAL_SHRINK)
    {
        return false;
    }
    if memfds.get_seals(shm_fd) != Some(F_SEAL_WRITE | F_SEAL_SHRINK) {
        return false;
    }
    // Sealed buffer must reject writes and shrinking with -EPERM.
    if memfds.write(shm_fd, 0, b"X") != Err(EPERM) {
        return false;
    }
    if memfds.truncate(shm_fd, 4) != Err(EPERM) {
        return false;
    }
    // Seal grow + seal future seal modifications, then verify both are enforced.
    let full_seals = F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL;
    if memfds.add_seals(shm_fd, F_SEAL_GROW | F_SEAL_SEAL) != Ok(full_seals) {
        return false;
    }
    if memfds.truncate(shm_fd, 64) != Err(EPERM) {
        return false;
    }
    if memfds.add_seals(shm_fd, F_SEAL_WRITE) != Err(EPERM) {
        return false;
    }
    // Descriptor created without MFD_ALLOW_SEALING must start with F_SEAL_SEAL set.
    let unsealable = memfds.create("no_sealing", MFD_CLOEXEC);
    if memfds.get_seals(unsealable) != Some(F_SEAL_SEAL)
        || memfds.add_seals(unsealable, F_SEAL_WRITE) != Err(EPERM)
    {
        return false;
    }

    // 2. AF_UNIX SCM_RIGHTS FD passing transferring the sealed memfd + Wayland request payload
    let mut bus = UnixSocketBus::new();
    let (client_sock, compositor_sock) = bus.create_pair();
    let wl_req = b"wl_shm::create_pool";
    if bus.sendmsg(client_sock, wl_req, &[shm_fd as i32]) != Ok(wl_req.len()) {
        return false;
    }
    let Some(msg) = bus.recvmsg(compositor_sock) else {
        return false;
    };
    if msg.data != wl_req || msg.rights_fds.len() != 1 || msg.rights_fds[0] != shm_fd as i32 {
        return false;
    }
    let transferred_fd = msg.rights_fds[0] as u32;
    let mut read_back = [0u8; 32];
    let Ok(n_read) = memfds.read(transferred_fd, 0, &mut read_back) else {
        return false;
    };
    if n_read != shm_payload.len() || &read_back[..n_read] != shm_payload {
        return false;
    }
    if bus.recvmsg(compositor_sock).is_some() {
        return false;
    }
    bus.close(compositor_sock);
    if bus.sendmsg(client_sock, b"eof", &[]) != Err(EPIPE) {
        return false;
    }
    bus.close(client_sock);
    if bus.sendmsg(client_sock, b"closed", &[]) != Err(EBADF) {
        return false;
    }

    // 3. inotify watch delivery + authentic 16-byte header + 4-byte-aligned NUL-padded name encoding
    let mut inotify = InotifyTable::new();
    let inst = inotify.init();
    let Ok(wd) = inotify.add_watch(
        inst,
        "/run/wayland/",
        IN_CREATE | IN_MODIFY | IN_DELETE | IN_MOVED_TO,
    ) else {
        return false;
    };
    if wd <= 0 {
        return false;
    }
    inotify.notify_fs_event("/run/wayland", "wl-0", IN_CREATE);
    inotify.notify_fs_event("/run/wayland", "wl-0", IN_MODIFY);
    inotify.notify_fs_event("/tmp/unwatched", "ignored", IN_CREATE);
    let events = inotify.read_events(inst);
    if events.len() != 2
        || events[0].wd != wd
        || events[0].mask != IN_CREATE
        || events[0].name != "wl-0"
        || events[1].mask != IN_MODIFY
    {
        return false;
    }
    let wire = encode_inotify_event(&events[0]);
    // "wl-0" (4 bytes) + mandatory NUL (1) = 5 -> aligned to 8 bytes -> total 16 + 8 = 24 bytes.
    if wire.len() != 24
        || wire[0..4] != wd.to_le_bytes()
        || wire[4..8] != IN_CREATE.to_le_bytes()
        || wire[8..12] != 0u32.to_le_bytes()
        || wire[12..16] != 8u32.to_le_bytes()
        || &wire[16..24] != b"wl-0\0\0\0\0"
    {
        return false;
    }
    let Some((decoded, consumed)) = decode_inotify_event(&wire) else {
        return false;
    };
    if consumed != 24 || decoded != events[0] {
        return false;
    }
    let empty_name_wire = encode_inotify_event(&InotifyEvent {
        wd,
        mask: IN_DELETE,
        cookie: 7,
        name: String::new(),
    });
    if empty_name_wire.len() != INOTIFY_EVENT_HDR_LEN
        || empty_name_wire[12..16] != 0u32.to_le_bytes()
    {
        return false;
    }
    if inotify.rm_watch(inst, wd) != Ok(()) {
        return false;
    }
    inotify.notify_fs_event("/run/wayland", "after-rm", IN_DELETE);
    if !inotify.read_events(inst).is_empty() {
        return false;
    }

    // 4. seccomp-bpf validation, multi-instruction syscall filter evaluation, & backward-jump rejection
    const SYS_READ_NR: u32 = 0;
    const SYS_WRITE_NR: u32 = 1;
    const SYS_EXECVE_NR: u32 = 59;
    const SYS_PTRACE_NR: u32 = 101;
    const EPERM_U32: u32 = 1;

    let filter = [
        // 0: load arch
        SockFilter::stmt(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_ARCH_OFF),
        // 1: if arch == AUDIT_ARCH_X86_64 -> 3 else 2
        SockFilter::jump(BPF_JMP | BPF_JEQ | BPF_K, AUDIT_ARCH_X86_64, 1, 0),
        // 2: wrong arch -> kill
        SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
        // 3: load syscall nr
        SockFilter::stmt(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_NR_OFF),
        // 4: if nr == SYS_READ -> 9 (allow)
        SockFilter::jump(BPF_JMP | BPF_JEQ | BPF_K, SYS_READ_NR, 4, 0),
        // 5: if nr == SYS_WRITE -> 9 (allow)
        SockFilter::jump(BPF_JMP | BPF_JEQ | BPF_K, SYS_WRITE_NR, 3, 0),
        // 6: if nr == SYS_EXECVE -> 8 (EPERM) else 7 (kill)
        SockFilter::jump(BPF_JMP | BPF_JEQ | BPF_K, SYS_EXECVE_NR, 1, 0),
        // 7: default deny -> kill
        SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
        // 8: EPERM
        SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM_U32),
        // 9: allow
        SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    ];

    if validate_bpf_program(&filter).is_err() {
        return false;
    }
    let mk_data = |nr: u32, arch: u32, arg0: u64| SeccompData {
        nr,
        arch,
        instruction_pointer: 0x0040_1000,
        args: [arg0, 0, 0, 0, 0, 0],
    };
    if eval_seccomp_bpf(&filter, &mk_data(SYS_READ_NR, AUDIT_ARCH_X86_64, 0)) != SECCOMP_RET_ALLOW
    {
        return false;
    }
    if eval_seccomp_bpf(&filter, &mk_data(SYS_WRITE_NR, AUDIT_ARCH_X86_64, 1)) != SECCOMP_RET_ALLOW
    {
        return false;
    }
    if eval_seccomp_bpf(&filter, &mk_data(SYS_EXECVE_NR, AUDIT_ARCH_X86_64, 0))
        != (SECCOMP_RET_ERRNO | EPERM_U32)
    {
        return false;
    }
    if eval_seccomp_bpf(&filter, &mk_data(SYS_PTRACE_NR, AUDIT_ARCH_X86_64, 0))
        != SECCOMP_RET_KILL_PROCESS
    {
        return false;
    }
    if eval_seccomp_bpf(&filter, &mk_data(SYS_READ_NR, 0x4000_0003, 0)) != SECCOMP_RET_KILL_PROCESS
    {
        return false;
    }

    // Exercise BPF_ALU (ADD/SUB/AND/OR/XOR) + BPF_JGT/JGE/JSET/JA + BPF_RET|BPF_A.
    let alu_filter = [
        SockFilter::stmt(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_ARGS_OFF),
        SockFilter::stmt(BPF_ALU | BPF_ADD | BPF_K, 10),
        SockFilter::stmt(BPF_ALU | BPF_SUB | BPF_K, 2),
        SockFilter::stmt(BPF_ALU | BPF_XOR | BPF_K, 0x0F),
        SockFilter::stmt(BPF_ALU | BPF_AND | BPF_K, 0xFF),
        SockFilter::jump(BPF_JMP | BPF_JSET | BPF_K, 0x01, 0, 3),
        SockFilter::jump(BPF_JMP | BPF_JGE | BPF_K, 1, 0, 2),
        SockFilter::stmt(BPF_ALU | BPF_OR | BPF_K, SECCOMP_RET_ERRNO),
        SockFilter::stmt(BPF_JMP | BPF_JA, 1),
        SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
        SockFilter::stmt(BPF_RET | BPF_A, 0),
    ];
    if validate_bpf_program(&alu_filter).is_err() {
        return false;
    }
    // arg0 = 4 -> +10=14 -> -2=12 -> ^0x0F=3 -> &0xFF=3 -> bit0 set & >=1 -> ERRNO|3
    if eval_seccomp_bpf(&alu_filter, &mk_data(0, AUDIT_ARCH_X86_64, 4)) != (SECCOMP_RET_ERRNO | 3) {
        return false;
    }
    // arg0 = 5 -> +10=15 -> -2=13 -> ^0x0F=2 -> &0xFF=2 -> bit0 clear -> ALLOW
    if eval_seccomp_bpf(&alu_filter, &mk_data(0, AUDIT_ARCH_X86_64, 5)) != SECCOMP_RET_ALLOW {
        return false;
    }

    // Reject backward jump (infinite loop via BPF_JA with k = -1i32 as u32) and fail closed.
    let backward_jump_prog = [
        SockFilter::stmt(BPF_LD | BPF_W | BPF_ABS, SECCOMP_DATA_NR_OFF),
        SockFilter::stmt(BPF_JMP | BPF_JA, u32::MAX),
        SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    ];
    if validate_bpf_program(&backward_jump_prog).is_ok() {
        return false;
    }
    if eval_seccomp_bpf(&backward_jump_prog, &mk_data(SYS_READ_NR, AUDIT_ARCH_X86_64, 0))
        != SECCOMP_RET_KILL_PROCESS
    {
        return false;
    }

    // Reject out-of-bounds conditional jump and non-RET program termination.
    let oob_jump_prog = [
        SockFilter::jump(BPF_JMP | BPF_JEQ | BPF_K, 0, 5, 0),
        SockFilter::stmt(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    ];
    if validate_bpf_program(&oob_jump_prog).is_ok() {
        return false;
    }
    let no_ret_prog = [SockFilter::stmt(
        BPF_LD | BPF_W | BPF_ABS,
        SECCOMP_DATA_NR_OFF,
    )];
    if validate_bpf_program(&no_ret_prog).is_ok() {
        return false;
    }

    crate::serial_println!(
        "[wmos] linux_abi_ext selftest ok scm_rights=ok memfd=ok inotify=ok seccomp_bpf=ok"
    );
    true
}
