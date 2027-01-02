//! Event-driven non-blocking kernel IPv4 socket table (`AF_INET` TCP/UDP) with
//! bounded out-of-order TCP reassembly and `epoll`/`poll` readiness bitmasks.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::net::tcp::OooReassembler;

/// Maximum concurrent non-blocking kernel network sockets.
#[allow(dead_code)]
pub const MAX_NET_SOCKETS: usize = 32;

/// IPv4 address family (`AF_INET`).
#[allow(dead_code)]
pub const AF_INET: u16 = 2;
/// Stream socket type (`SOCK_STREAM`, TCP).
#[allow(dead_code)]
pub const SOCK_STREAM: u16 = 1;
/// Datagram socket type (`SOCK_DGRAM`, UDP).
#[allow(dead_code)]
pub const SOCK_DGRAM: u16 = 2;
/// Non-blocking socket creation flag (`SOCK_NONBLOCK`).
#[allow(dead_code)]
pub const SOCK_NONBLOCK: u32 = 0x800;

/// Readiness bit: data or pending connection available to read/accept.
#[allow(dead_code)]
pub const POLLIN: u32 = 0x0001;
/// Readiness bit: transmit buffer space available for non-blocking write.
#[allow(dead_code)]
pub const POLLOUT: u32 = 0x0004;
/// Readiness bit: error condition on socket.
#[allow(dead_code)]
pub const POLLERR: u32 = 0x0008;
/// Readiness bit: peer hangup / closed stream.
#[allow(dead_code)]
pub const POLLHUP: u32 = 0x0010;

const EBADF: i64 = -9;
const EAGAIN: i64 = -11;
const EINVAL: i64 = -22;
const EMFILE: i64 = -24;
const EPIPE: i64 = -32;
const EOPNOTSUPP: i64 = -95;
const EADDRINUSE: i64 = -98;
const EISCONN: i64 = -106;
const ENOTCONN: i64 = -107;
const ECONNREFUSED: i64 = -111;
const EINPROGRESS: i64 = -115;

const SOCK_RX_CAP: usize = 64 * 1024;
const SOCK_TX_CAP: usize = 64 * 1024;
const MAX_BACKLOG: usize = 8;
const EPHEMERAL_PORT_MIN: u16 = 49152;

/// Lifecycle state machine for an `AF_INET` kernel socket.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetSockState {
    Init,
    Bound,
    Listening,
    Connecting,
    Established,
    Closed,
}

/// Telemetry snapshot for the non-blocking kernel socket table.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NetSockStats {
    pub active: usize,
    pub tcp_count: usize,
    pub udp_count: usize,
    pub ooo_reassembled: u64,
    pub poll_calls: u64,
    pub nb_eagain: u64,
}

struct NetSocket {
    sock_type: u16,
    nonblock: bool,
    state: NetSockState,
    local_ip: [u8; 4],
    local_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    peer_id: Option<usize>,
    backlog_cap: usize,
    pending_accept: VecDeque<usize>,
    rx_buf: VecDeque<u8>,
    tx_buf: VecDeque<u8>,
    udp_dgrams: VecDeque<(Vec<u8>, [u8; 4], u16)>,
    ooo: OooReassembler,
    shut_rd: bool,
    shut_wr: bool,
    peer_eof: bool,
    last_error: i64,
}

impl NetSocket {
    fn new(sock_type: u16, nonblock: bool) -> Self {
        Self {
            sock_type,
            nonblock,
            state: NetSockState::Init,
            local_ip: [0; 4],
            local_port: 0,
            remote_ip: [0; 4],
            remote_port: 0,
            peer_id: None,
            backlog_cap: 0,
            pending_accept: VecDeque::new(),
            rx_buf: VecDeque::new(),
            tx_buf: VecDeque::new(),
            udp_dgrams: VecDeque::new(),
            ooo: OooReassembler::new(0),
            shut_rd: false,
            shut_wr: false,
            peer_eof: false,
            last_error: 0,
        }
    }
}

struct SockTable {
    slots: [Option<NetSocket>; MAX_NET_SOCKETS],
    next_ephemeral: u16,
    ooo_reassembled: u64,
    poll_calls: u64,
    nb_eagain: u64,
}

const NONE_SOCK: Option<NetSocket> = None;

struct SockLock {
    locked: AtomicBool,
    inner: UnsafeCell<SockTable>,
}

unsafe impl Sync for SockLock {}

static SOCKS: SockLock = SockLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(SockTable {
        slots: [NONE_SOCK; MAX_NET_SOCKETS],
        next_ephemeral: EPHEMERAL_PORT_MIN,
        ooo_reassembled: 0,
        poll_calls: 0,
        nb_eagain: 0,
    }),
};

struct IrqGuard<'a> {
    lock: &'a SockLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a SockLock) -> Self {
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
    fn table_mut(&mut self) -> &mut SockTable {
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

fn ip_conflicts(a: [u8; 4], b: [u8; 4]) -> bool {
    a == b || a == [0; 4] || b == [0; 4]
}

fn port_in_use(table: &SockTable, sock_type: u16, ip: [u8; 4], port: u16) -> bool {
    for s in table.slots.iter().flatten() {
        if s.state != NetSockState::Closed
            && s.sock_type == sock_type
            && s.local_port == port
            && ip_conflicts(s.local_ip, ip)
        {
            return true;
        }
    }
    false
}

fn alloc_ephemeral_port(table: &mut SockTable, sock_type: u16, ip: [u8; 4]) -> Result<u16, i64> {
    let span = (u16::MAX - EPHEMERAL_PORT_MIN) as usize + 1;
    for _ in 0..span {
        let port = table.next_ephemeral;
        table.next_ephemeral = if port == u16::MAX {
            EPHEMERAL_PORT_MIN
        } else {
            port + 1
        };
        if !port_in_use(table, sock_type, ip, port) {
            return Ok(port);
        }
    }
    Err(EADDRINUSE)
}

fn find_free_slot(table: &SockTable) -> Option<usize> {
    table.slots.iter().position(|s| s.is_none())
}

fn find_tcp_listener(table: &SockTable, dst_ip: [u8; 4], dst_port: u16) -> Option<usize> {
    for (idx, slot) in table.slots.iter().enumerate() {
        if let Some(s) = slot {
            if s.sock_type == SOCK_STREAM
                && s.state == NetSockState::Listening
                && s.local_port == dst_port
                && (s.local_ip == dst_ip
                    || s.local_ip == [0; 4]
                    || (dst_ip == [0; 4] && s.local_ip[0] == 127))
            {
                return Some(idx);
            }
        }
    }
    None
}

fn find_local_udp_peer(
    table: &SockTable,
    sender_id: usize,
    dst_ip: [u8; 4],
    dst_port: u16,
) -> Option<usize> {
    for (idx, slot) in table.slots.iter().enumerate() {
        if idx == sender_id {
            continue;
        }
        if let Some(s) = slot {
            if s.sock_type == SOCK_DGRAM
                && s.state != NetSockState::Closed
                && s.local_port == dst_port
                && (s.local_ip == dst_ip
                    || s.local_ip == [0; 4]
                    || (dst_ip == [0; 4] && s.local_ip[0] == 127))
            {
                return Some(idx);
            }
        }
    }
    None
}

/// Allocates a new `AF_INET` kernel socket (`SOCK_STREAM` or `SOCK_DGRAM`).
#[allow(dead_code)]
pub fn create(sock_type: u16, nonblock: bool) -> Result<usize, i64> {
    if sock_type != SOCK_STREAM && sock_type != SOCK_DGRAM {
        return Err(EINVAL);
    }

    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    let Some(id) = find_free_slot(table) else {
        return Err(EMFILE);
    };
    table.slots[id] = Some(NetSocket::new(sock_type, nonblock));
    Ok(id)
}

/// Binds socket `id` to `(ip, port)`. Passing `port == 0` assigns an ephemeral port.
#[allow(dead_code)]
pub fn bind(id: usize, ip: [u8; 4], port: u16) -> Result<(), i64> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();

    let (sock_type, state) = match table.slots.get(id).and_then(|s| s.as_ref()) {
        Some(s) => (s.sock_type, s.state),
        None => return Err(EBADF),
    };
    if state != NetSockState::Init {
        return Err(EINVAL);
    }

    let assigned_port = if port == 0 {
        alloc_ephemeral_port(table, sock_type, ip)?
    } else {
        if port_in_use(table, sock_type, ip, port) {
            return Err(EADDRINUSE);
        }
        port
    };

    if let Some(sock) = table.slots[id].as_mut() {
        sock.local_ip = ip;
        sock.local_port = assigned_port;
        sock.state = NetSockState::Bound;
    }
    Ok(())
}

/// Marks a bound `SOCK_STREAM` socket as listening with bounded accept queue `backlog`.
#[allow(dead_code)]
pub fn listen(id: usize, backlog: usize) -> Result<(), i64> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    let Some(sock) = table.slots.get_mut(id).and_then(|s| s.as_mut()) else {
        return Err(EBADF);
    };
    if sock.sock_type != SOCK_STREAM {
        return Err(EOPNOTSUPP);
    }
    if sock.state != NetSockState::Bound && sock.state != NetSockState::Listening {
        return Err(EINVAL);
    }

    sock.backlog_cap = backlog.clamp(1, MAX_BACKLOG);
    sock.state = NetSockState::Listening;
    Ok(())
}

/// Accepts one pending local loopback TCP connection from listening socket `id`, or returns `-EAGAIN`.
#[allow(dead_code)]
pub fn accept_nb(id: usize) -> Result<usize, i64> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    let Some(sock) = table.slots.get_mut(id).and_then(|s| s.as_mut()) else {
        return Err(EBADF);
    };
    if sock.sock_type != SOCK_STREAM || sock.state != NetSockState::Listening {
        return Err(EINVAL);
    }
    if let Some(child_id) = sock.pending_accept.pop_front() {
        return Ok(child_id);
    }
    table.nb_eagain += 1;
    Err(EAGAIN)
}

/// Initiates a non-blocking connect on socket `id` to `(dst_ip, dst_port)`.
///
/// Connects immediately when a matching local loopback listener exists (TCP) or for UDP,
/// and returns `Err(-115)` (`-EINPROGRESS`) when initiating an asynchronous remote TCP connect.
#[allow(dead_code)]
pub fn connect_nb(id: usize, dst_ip: [u8; 4], dst_port: u16) -> Result<(), i64> {
    if dst_port == 0 {
        return Err(EINVAL);
    }

    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();

    let (sock_type, state, mut local_ip, mut local_port) =
        match table.slots.get(id).and_then(|s| s.as_ref()) {
            Some(s) => (s.sock_type, s.state, s.local_ip, s.local_port),
            None => return Err(EBADF),
        };

    if state == NetSockState::Closed {
        return Err(EBADF);
    }
    if state == NetSockState::Listening {
        return Err(EINVAL);
    }
    if sock_type == SOCK_STREAM && state == NetSockState::Connecting {
        return Err(EINPROGRESS);
    }
    if sock_type == SOCK_STREAM && state == NetSockState::Established {
        return Err(EISCONN);
    }

    if local_port == 0 {
        local_port = alloc_ephemeral_port(table, sock_type, local_ip)?;
    }

    if sock_type == SOCK_DGRAM {
        if let Some(sock) = table.slots[id].as_mut() {
            sock.local_port = local_port;
            sock.remote_ip = dst_ip;
            sock.remote_port = dst_port;
            sock.state = NetSockState::Established;
        }
        return Ok(());
    }

    // Local loopback TCP fast-path when a matching listener is active in the kernel table.
    if let Some(listener_id) = find_tcp_listener(table, dst_ip, dst_port) {
        let (backlog_full, listener_nonblock, listener_ip) = {
            let l = table.slots[listener_id].as_ref().unwrap();
            (
                l.pending_accept.len() >= l.backlog_cap,
                l.nonblock,
                l.local_ip,
            )
        };
        if backlog_full {
            return Err(ECONNREFUSED);
        }
        let Some(server_peer_id) = find_free_slot(table) else {
            return Err(EMFILE);
        };
        if local_ip == [0; 4] {
            local_ip = [127, 0, 0, 1];
        }
        let srv_ip = if listener_ip == [0; 4] {
            dst_ip
        } else {
            listener_ip
        };

        let mut peer = NetSocket::new(SOCK_STREAM, listener_nonblock);
        peer.state = NetSockState::Established;
        peer.local_ip = srv_ip;
        peer.local_port = dst_port;
        peer.remote_ip = local_ip;
        peer.remote_port = local_port;
        peer.peer_id = Some(id);
        table.slots[server_peer_id] = Some(peer);

        if let Some(listener) = table.slots[listener_id].as_mut() {
            listener.pending_accept.push_back(server_peer_id);
        }
        if let Some(client) = table.slots[id].as_mut() {
            client.local_ip = local_ip;
            client.local_port = local_port;
            client.remote_ip = dst_ip;
            client.remote_port = dst_port;
            client.peer_id = Some(server_peer_id);
            client.state = NetSockState::Established;
        }
        return Ok(());
    }

    // Asynchronous remote TCP connect: enter Connecting and report -EINPROGRESS.
    if let Some(sock) = table.slots[id].as_mut() {
        sock.local_port = local_port;
        sock.remote_ip = dst_ip;
        sock.remote_port = dst_port;
        sock.state = NetSockState::Connecting;
    }
    Err(EINPROGRESS)
}

/// Non-blocking transmit: delivers directly to a connected loopback peer or enqueues into TX ring.
/// Returns `Err(-11)` (`-EAGAIN`) when the target buffer is full.
#[allow(dead_code)]
pub fn send_nb(id: usize, data: &[u8]) -> Result<usize, i64> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();

    let (sock_type, state, peer_id, peer_eof, remote_ip, remote_port) =
        match table.slots.get(id).and_then(|s| s.as_ref()) {
            Some(s) => (
                s.sock_type,
                s.state,
                s.peer_id,
                s.peer_eof,
                s.remote_ip,
                s.remote_port,
            ),
            None => return Err(EBADF),
        };

    if state == NetSockState::Closed {
        return Err(EBADF);
    }
    if state == NetSockState::Listening {
        return Err(ENOTCONN);
    }
    if peer_eof {
        return Err(EPIPE);
    }
    if data.is_empty() {
        return Ok(0);
    }

    // Connected loopback TCP peer delivery.
    if let Some(peer_idx) = peer_id {
        let peer_alive = matches!(
            table.slots.get(peer_idx).and_then(|s| s.as_ref()),
            Some(p) if p.state != NetSockState::Closed
        );
        if !peer_alive {
            if let Some(sock) = table.slots[id].as_mut() {
                sock.peer_eof = true;
                sock.peer_id = None;
            }
            return Err(EPIPE);
        }
        let peer = table.slots[peer_idx].as_mut().unwrap();
        let avail = SOCK_RX_CAP.saturating_sub(peer.rx_buf.len());
        if avail == 0 {
            table.nb_eagain += 1;
            return Err(EAGAIN);
        }
        let n = data.len().min(avail);
        peer.rx_buf.extend(&data[..n]);
        return Ok(n);
    }

    // Loopback UDP peer delivery when bound locally.
    if sock_type == SOCK_DGRAM && remote_port != 0 && (remote_ip[0] == 127 || remote_ip == [0; 4]) {
        if let Some(peer_idx) = find_local_udp_peer(table, id, remote_ip, remote_port) {
            let peer = table.slots[peer_idx].as_mut().unwrap();
            let avail = SOCK_RX_CAP.saturating_sub(peer.rx_buf.len());
            if avail == 0 {
                table.nb_eagain += 1;
                return Err(EAGAIN);
            }
            let n = data.len().min(avail);
            peer.rx_buf.extend(&data[..n]);
            return Ok(n);
        }
    }

    // Non-blocking kernel TX ring enqueue.
    let avail = {
        let sock = table.slots[id].as_ref().unwrap();
        SOCK_TX_CAP.saturating_sub(sock.tx_buf.len())
    };
    if avail == 0 {
        table.nb_eagain += 1;
        return Err(EAGAIN);
    }
    let n = data.len().min(avail);
    if let Some(sock) = table.slots[id].as_mut() {
        sock.tx_buf.extend(&data[..n]);
    }
    Ok(n)
}

/// Non-blocking receive: drains available RX / OOO-reassembled bytes into `out`.
/// Returns `Ok(0)` on peer EOF, or `Err(-11)` (`-EAGAIN`) when open and empty.
#[allow(dead_code)]
pub fn recv_nb(id: usize, out: &mut [u8]) -> Result<usize, i64> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();

    let (state, rx_empty, peer_eof) = match table.slots.get(id).and_then(|s| s.as_ref()) {
        Some(s) => (s.state, s.rx_buf.is_empty(), s.peer_eof),
        None => return Err(EBADF),
    };

    if state == NetSockState::Closed {
        return Err(EBADF);
    }
    if state == NetSockState::Listening {
        return Err(EINVAL);
    }
    if out.is_empty() {
        return Ok(0);
    }

    if !rx_empty {
        let sock = table.slots[id].as_mut().unwrap();
        let n = out.len().min(sock.rx_buf.len());
        for dst in out.iter_mut().take(n) {
            if let Some(b) = sock.rx_buf.pop_front() {
                *dst = b;
            }
        }
        return Ok(n);
    }

    if peer_eof {
        return Ok(0);
    }

    table.nb_eagain += 1;
    Err(EAGAIN)
}

/// Feeds an incoming TCP segment `(seq, payload)` through socket `id`'s `OooReassembler`,
/// appending any newly contiguous bytes to its RX ring (flipping `POLLIN` on readiness).
#[allow(dead_code)]
pub fn inject_tcp_segment(id: usize, seq: u32, payload: &[u8]) -> Result<usize, i64> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();

    let (sock_type, state) = match table.slots.get(id).and_then(|s| s.as_ref()) {
        Some(s) => (s.sock_type, s.state),
        None => return Err(EBADF),
    };
    if state == NetSockState::Closed {
        return Err(EBADF);
    }
    if sock_type != SOCK_STREAM {
        return Err(EINVAL);
    }

    let (written, reassembled_ooo) = {
        let sock = table.slots[id].as_mut().unwrap();
        let prev_ooo_bytes = sock.ooo.buffered_bytes();
        let contiguous = sock.ooo.push_segment(seq, payload);
        let did_ooo = prev_ooo_bytes > 0 && sock.ooo.buffered_bytes() < prev_ooo_bytes;

        let avail = SOCK_RX_CAP.saturating_sub(sock.rx_buf.len());
        let n = contiguous.len().min(avail);
        if n > 0 {
            sock.rx_buf.extend(&contiguous[..n]);
            if sock.state == NetSockState::Connecting {
                sock.state = NetSockState::Established;
            }
        }
        (n, did_ooo)
    };

    if reassembled_ooo {
        table.ooo_reassembled += 1;
    }
    Ok(written)
}

/// Returns the live `POLLIN | POLLOUT | POLLHUP | POLLERR` bitmask for socket `id`.
#[allow(dead_code)]
pub fn poll_events(id: usize) -> u32 {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    table.poll_calls += 1;

    let Some(sock) = table.slots.get(id).and_then(|s| s.as_ref()) else {
        return POLLERR;
    };

    let mut ev = 0u32;
    if sock.last_error != 0 {
        ev |= POLLERR;
    }

    match sock.state {
        NetSockState::Closed => {
            ev |= POLLHUP;
        }
        NetSockState::Listening => {
            if !sock.pending_accept.is_empty() {
                ev |= POLLIN;
            }
        }
        NetSockState::Connecting => {
            if !sock.rx_buf.is_empty() {
                ev |= POLLIN;
            }
            if sock.peer_eof {
                ev |= POLLHUP;
            }
        }
        NetSockState::Init | NetSockState::Bound | NetSockState::Established => {
            if !sock.rx_buf.is_empty() {
                ev |= POLLIN;
            }
            if sock.peer_eof {
                ev |= POLLHUP;
            } else {
                let writable = if let Some(peer_idx) = sock.peer_id {
                    matches!(
                        table.slots.get(peer_idx).and_then(|s| s.as_ref()),
                        Some(p) if p.state != NetSockState::Closed && p.rx_buf.len() < SOCK_RX_CAP
                    )
                } else {
                    sock.tx_buf.len() < SOCK_TX_CAP
                };
                if writable {
                    ev |= POLLOUT;
                }
            }
        }
    }

    ev
}

/// Returns the current merged SACK blocks buffered in socket `id`'s OOO reassembler.
#[allow(dead_code)]
pub fn sack_blocks(id: usize) -> Vec<(u32, u32)> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    match table.slots.get(id).and_then(|s| s.as_ref()) {
        Some(s) if s.sock_type == SOCK_STREAM => s.ooo.sack_blocks(),
        _ => Vec::new(),
    }
}

/// Returns the current [`NetSockState`] of socket `id`, or `None` if unallocated.
#[allow(dead_code)]
pub fn state(id: usize) -> Option<NetSockState> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    table.slots.get(id).and_then(|s| s.as_ref()).map(|s| s.state)
}

/// Returns the locally bound port of socket `id` (or `None` if unallocated / unbound).
#[allow(dead_code)]
pub fn local_port(id: usize) -> Option<u16> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    table
        .slots
        .get(id)
        .and_then(|s| s.as_ref())
        .and_then(|s| if s.local_port != 0 { Some(s.local_port) } else { None })
}

/// Returns the locally bound `(ip, port)` of socket `id`, or `None` if unallocated.
#[allow(dead_code)]
pub fn local_addr(id: usize) -> Option<([u8; 4], u16)> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    table
        .slots
        .get(id)
        .and_then(|s| s.as_ref())
        .map(|s| (s.local_ip, s.local_port))
}

/// Returns the connected peer `(ip, port)` of socket `id`, or `None` if unallocated / unconnected.
#[allow(dead_code)]
pub fn remote_addr(id: usize) -> Option<([u8; 4], u16)> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    table.slots.get(id).and_then(|s| s.as_ref()).and_then(|s| {
        if s.remote_port != 0 {
            Some((s.remote_ip, s.remote_port))
        } else {
            None
        }
    })
}

/// Partially or fully shuts down socket `id` (`how`: `0=SHUT_RD`, `1=SHUT_WR`, `2=SHUT_RDWR`).
#[allow(dead_code)]
pub fn shutdown(id: usize, how: i32) -> Result<(), i64> {
    if !(0..=2).contains(&how) {
        return Err(EINVAL);
    }
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    let peer_id = {
        let Some(sock) = table.slots.get_mut(id).and_then(|s| s.as_mut()) else {
            return Err(EBADF);
        };
        if sock.state == NetSockState::Closed {
            return Err(EBADF);
        }
        if how == 0 || how == 2 {
            sock.shut_rd = true;
        }
        if how == 1 || how == 2 {
            sock.shut_wr = true;
        }
        sock.peer_id
    };
    if how == 1 || how == 2 {
        if let Some(peer_idx) = peer_id {
            if let Some(peer) = table.slots.get_mut(peer_idx).and_then(|s| s.as_mut()) {
                peer.peer_eof = true;
            }
        }
    }
    Ok(())
}

/// Non-blocking datagram/stream send to explicit destination `(dst_ip, dst_port)`.
#[allow(dead_code)]
pub fn sendto_nb(id: usize, data: &[u8], dst_ip: [u8; 4], dst_port: u16) -> Result<usize, i64> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();

    let (sock_type, state, shut_wr, peer_id, peer_eof, src_ip, mut src_port, remote_ip, remote_port) =
        match table.slots.get(id).and_then(|s| s.as_ref()) {
            Some(s) => (
                s.sock_type,
                s.state,
                s.shut_wr,
                s.peer_id,
                s.peer_eof,
                s.local_ip,
                s.local_port,
                s.remote_ip,
                s.remote_port,
            ),
            None => return Err(EBADF),
        };
    if state == NetSockState::Closed {
        return Err(EBADF);
    }
    if shut_wr || peer_eof {
        return Err(EPIPE);
    }
    if data.is_empty() {
        return Ok(0);
    }

    if sock_type == SOCK_DGRAM {
        let eff_ip = if dst_port != 0 { dst_ip } else { remote_ip };
        let eff_port = if dst_port != 0 { dst_port } else { remote_port };
        if eff_port == 0 {
            return Err(EINVAL);
        }
        if src_port == 0 {
            src_port = alloc_ephemeral_port(table, SOCK_DGRAM, src_ip)?;
            if let Some(sock) = table.slots[id].as_mut() {
                sock.local_port = src_port;
            }
        }
        let eff_src_ip = if src_ip == [0; 4] {
            [127, 0, 0, 1]
        } else {
            src_ip
        };
        if eff_ip[0] == 127 || eff_ip == [0; 4] {
            if let Some(peer_idx) = find_local_udp_peer(table, id, eff_ip, eff_port) {
                let peer = table.slots[peer_idx].as_mut().unwrap();
                if peer.udp_dgrams.len() >= 64 {
                    table.nb_eagain += 1;
                    return Err(EAGAIN);
                }
                peer.udp_dgrams
                    .push_back((data.to_vec(), eff_src_ip, src_port));
                return Ok(data.len());
            }
        }
        let avail = {
            let sock = table.slots[id].as_ref().unwrap();
            SOCK_TX_CAP.saturating_sub(sock.tx_buf.len())
        };
        if avail == 0 {
            table.nb_eagain += 1;
            return Err(EAGAIN);
        }
        let n = data.len().min(avail);
        if let Some(sock) = table.slots[id].as_mut() {
            sock.tx_buf.extend(&data[..n]);
        }
        return Ok(n);
    }

    if let Some(peer_idx) = peer_id {
        let peer_alive = matches!(
            table.slots.get(peer_idx).and_then(|s| s.as_ref()),
            Some(p) if p.state != NetSockState::Closed
        );
        if !peer_alive {
            if let Some(sock) = table.slots[id].as_mut() {
                sock.peer_eof = true;
                sock.peer_id = None;
            }
            return Err(EPIPE);
        }
        let peer = table.slots[peer_idx].as_mut().unwrap();
        let avail = SOCK_RX_CAP.saturating_sub(peer.rx_buf.len());
        if avail == 0 {
            table.nb_eagain += 1;
            return Err(EAGAIN);
        }
        let n = data.len().min(avail);
        peer.rx_buf.extend(&data[..n]);
        return Ok(n);
    }
    let avail = {
        let sock = table.slots[id].as_ref().unwrap();
        SOCK_TX_CAP.saturating_sub(sock.tx_buf.len())
    };
    if avail == 0 {
        table.nb_eagain += 1;
        return Err(EAGAIN);
    }
    let n = data.len().min(avail);
    if let Some(sock) = table.slots[id].as_mut() {
        sock.tx_buf.extend(&data[..n]);
    }
    Ok(n)
}

/// Non-blocking receive returning `(bytes_read, src_ip, src_port)`.
#[allow(dead_code)]
pub fn recvfrom_nb(id: usize, out: &mut [u8]) -> Result<(usize, [u8; 4], u16), i64> {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();

    let (state, shut_rd, rx_empty, dgram_empty, peer_eof, remote_ip, remote_port) =
        match table.slots.get(id).and_then(|s| s.as_ref()) {
            Some(s) => (
                s.state,
                s.shut_rd,
                s.rx_buf.is_empty(),
                s.udp_dgrams.is_empty(),
                s.peer_eof,
                s.remote_ip,
                s.remote_port,
            ),
            None => return Err(EBADF),
        };
    if state == NetSockState::Closed {
        return Err(EBADF);
    }
    if state == NetSockState::Listening {
        return Err(EINVAL);
    }
    if shut_rd {
        return Ok((0, [0; 4], 0));
    }
    if out.is_empty() {
        return Ok((0, remote_ip, remote_port));
    }
    if !dgram_empty {
        let sock = table.slots[id].as_mut().unwrap();
        if let Some((payload, src_ip, src_port)) = sock.udp_dgrams.pop_front() {
            let n = out.len().min(payload.len());
            out[..n].copy_from_slice(&payload[..n]);
            return Ok((n, src_ip, src_port));
        }
    }
    if !rx_empty {
        let sock = table.slots[id].as_mut().unwrap();
        let n = out.len().min(sock.rx_buf.len());
        for dst in out.iter_mut().take(n) {
            if let Some(b) = sock.rx_buf.pop_front() {
                *dst = b;
            }
        }
        return Ok((n, remote_ip, remote_port));
    }
    if peer_eof {
        return Ok((0, [0; 4], 0));
    }
    table.nb_eagain += 1;
    Err(EAGAIN)
}

/// Closes socket `id`, signals `POLLHUP`/EOF to any connected local peer, and frees its slot.
#[allow(dead_code)]
pub fn close(id: usize) -> bool {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    if id >= MAX_NET_SOCKETS {
        return false;
    }
    let Some(sock) = table.slots[id].take() else {
        return false;
    };

    for slot in table.slots.iter_mut().flatten() {
        if slot.state == NetSockState::Listening {
            slot.pending_accept.retain(|&child_id| child_id != id);
        }
    }

    if let Some(peer_idx) = sock.peer_id {
        if let Some(peer) = table.slots.get_mut(peer_idx).and_then(|s| s.as_mut()) {
            peer.peer_eof = true;
            peer.peer_id = None;
        }
    }

    if sock.state == NetSockState::Listening {
        for child_id in sock.pending_accept {
            if let Some(child) = table.slots.get_mut(child_id).and_then(|s| s.take()) {
                if let Some(client_idx) = child.peer_id {
                    if let Some(client) = table.slots.get_mut(client_idx).and_then(|s| s.as_mut()) {
                        client.peer_eof = true;
                        client.peer_id = None;
                    }
                }
            }
        }
    }

    true
}

/// Returns a point-in-time telemetry snapshot of the kernel network socket table.
#[allow(dead_code)]
pub fn stats() -> NetSockStats {
    let mut guard = IrqGuard::acquire(&SOCKS);
    let table = guard.table_mut();
    let mut active = 0usize;
    let mut tcp_count = 0usize;
    let mut udp_count = 0usize;
    for s in table.slots.iter().flatten() {
        if s.state != NetSockState::Closed {
            active += 1;
            if s.sock_type == SOCK_STREAM {
                tcp_count += 1;
            } else if s.sock_type == SOCK_DGRAM {
                udp_count += 1;
            }
        }
    }
    NetSockStats {
        active,
        tcp_count,
        udp_count,
        ooo_reassembled: table.ooo_reassembled,
        poll_calls: table.poll_calls,
        nb_eagain: table.nb_eagain,
    }
}

/// End-to-end non-blocking TCP/UDP socket table, OOO injection, `poll_events`, and loopback selftest.
#[allow(dead_code)]
pub fn selftest() -> bool {
    let mut opened = [None::<usize>; 6];
    let mut opened_len = 0usize;
    let track = |arr: &mut [Option<usize>; 6], len: &mut usize, id: usize| {
        if *len < arr.len() {
            arr[*len] = Some(id);
            *len += 1;
        }
    };

    let cleanup = |arr: &[Option<usize>; 6]| {
        for id in arr.iter().flatten() {
            let _ = close(*id);
        }
    };

    let before = stats();

    // 1. TCP + UDP non-blocking socket creation.
    let Ok(tcp_id) = create(SOCK_STREAM, true) else {
        return false;
    };
    track(&mut opened, &mut opened_len, tcp_id);

    let Ok(udp_id) = create(SOCK_DGRAM, true) else {
        cleanup(&opened);
        return false;
    };
    track(&mut opened, &mut opened_len, udp_id);

    let mid = stats();
    if mid.active != before.active + 2
        || mid.tcp_count != before.tcp_count + 1
        || mid.udp_count != before.udp_count + 1
    {
        cleanup(&opened);
        return false;
    }

    // 2. Non-blocking recv_nb returns -EAGAIN (-11) when empty, and poll_events returns POLLOUT only.
    let mut buf = [0u8; 32];
    if recv_nb(tcp_id, &mut buf) != Err(EAGAIN) {
        cleanup(&opened);
        return false;
    }
    if poll_events(tcp_id) != POLLOUT {
        cleanup(&opened);
        return false;
    }

    // 3. Inject out-of-order TCP segments: [+6 "WORLD!"] then [+0 "HELLO "].
    if inject_tcp_segment(tcp_id, 6, b"WORLD!") != Ok(0) {
        cleanup(&opened);
        return false;
    }
    if poll_events(tcp_id) != POLLOUT {
        cleanup(&opened);
        return false;
    }
    if sack_blocks(tcp_id).as_slice() != [(6, 12)] {
        cleanup(&opened);
        return false;
    }
    if inject_tcp_segment(tcp_id, 0, b"HELLO ") != Ok(12) {
        cleanup(&opened);
        return false;
    }

    // 4. poll_events must now include POLLIN, and recv_nb must return "HELLO WORLD!".
    let ev = poll_events(tcp_id);
    if (ev & POLLIN) == 0 || (ev & POLLOUT) == 0 || (ev & (POLLHUP | POLLERR)) != 0 {
        cleanup(&opened);
        return false;
    }
    let Ok(n) = recv_nb(tcp_id, &mut buf) else {
        cleanup(&opened);
        return false;
    };
    if n != 12 || &buf[..12] != b"HELLO WORLD!" {
        cleanup(&opened);
        return false;
    }
    if poll_events(tcp_id) != POLLOUT {
        cleanup(&opened);
        return false;
    }

    // 5. Remote non-blocking TCP connect returns -EINPROGRESS (-115).
    if connect_nb(tcp_id, [10, 0, 2, 2], 80) != Err(EINPROGRESS)
        || state(tcp_id) != Some(NetSockState::Connecting)
    {
        cleanup(&opened);
        return false;
    }

    // 6. Loopback TCP bind(ephemeral) -> listen -> connect_nb -> accept_nb -> send_nb -> recv_nb -> EOF.
    let Ok(srv_id) = create(SOCK_STREAM, true) else {
        cleanup(&opened);
        return false;
    };
    track(&mut opened, &mut opened_len, srv_id);
    if bind(srv_id, [127, 0, 0, 1], 0).is_err() || listen(srv_id, 4).is_err() {
        cleanup(&opened);
        return false;
    }
    let Some(srv_port) = local_port(srv_id) else {
        cleanup(&opened);
        return false;
    };
    if poll_events(srv_id) != 0 {
        cleanup(&opened);
        return false;
    }

    let Ok(cli_id) = create(SOCK_STREAM, true) else {
        cleanup(&opened);
        return false;
    };
    track(&mut opened, &mut opened_len, cli_id);
    if connect_nb(cli_id, [127, 0, 0, 1], srv_port).is_err() {
        cleanup(&opened);
        return false;
    }
    if poll_events(srv_id) != POLLIN {
        cleanup(&opened);
        return false;
    }
    let Ok(acc_id) = accept_nb(srv_id) else {
        cleanup(&opened);
        return false;
    };
    track(&mut opened, &mut opened_len, acc_id);

    if send_nb(cli_id, b"WMOS_NB") != Ok(7) {
        cleanup(&opened);
        return false;
    }
    if (poll_events(acc_id) & POLLIN) == 0 {
        cleanup(&opened);
        return false;
    }
    let Ok(rx_n) = recv_nb(acc_id, &mut buf) else {
        cleanup(&opened);
        return false;
    };
    if rx_n != 7 || &buf[..7] != b"WMOS_NB" {
        cleanup(&opened);
        return false;
    }

    // Closing client flips POLLHUP on peer and yields clean Ok(0) EOF.
    if !close(cli_id) {
        cleanup(&opened);
        return false;
    }
    if (poll_events(acc_id) & POLLHUP) == 0 || recv_nb(acc_id, &mut buf) != Ok(0) {
        cleanup(&opened);
        return false;
    }

    // 7. Clean close of all remaining sockets and verify stats counters advanced.
    if !close(acc_id) || !close(srv_id) || !close(tcp_id) || !close(udp_id) {
        cleanup(&opened);
        return false;
    }
    if close(tcp_id) {
        return false;
    }

    let after = stats();
    after.active == before.active
        && after.ooo_reassembled > before.ooo_reassembled
        && after.poll_calls > before.poll_calls
        && after.nb_eagain > before.nb_eagain
}
