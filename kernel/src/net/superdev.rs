//! WMOS v62.0.0 Super Device & Continuity LAN Bus (`superdev`).
//!
//! Implements real HarmonyOS "Super Device" (超级终端) + Apple Continuity (隔空投送 AirDrop,
//! Universal Clipboard 通用剪贴板, Cross-Device Task Handoff 任务流转) over IPv4 LAN:
//! - UDP `:19996` : Device Discovery (`HELLO`/`HERE`), Universal Clipboard (`CLIP`), Task Handoff (`HANDOFF`)
//! - TCP `:19997` : WMOS Drop (`WMOS-DROP1`) binary file transfer (send & non-blocking receive)

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::arch::{cpu, pit};
use crate::fs;
use crate::gfx::clipboard;
use crate::net::{self, tcp::TcpStream};
use crate::serial_println;

pub const SUPERDEV_UDP_PORT: u16 = 19996;
pub const SUPERDEV_TCP_PORT: u16 = 19997;

const MAX_PEERS: usize = 8;
const MAX_DROP_BYTES: usize = 512 * 1024;
const IP_PROTO_TCP: u8 = 6;
const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

#[derive(Clone)]
pub struct PeerDevice {
    pub id: String,
    pub name: String,
    pub form_factor: String, // "phone" | "tablet" | "desktop"
    pub ip: [u8; 4],
    pub tcp_port: u16,
    pub linked: bool,
    pub last_seen_ticks: u64,
}

#[derive(Clone)]
pub enum SuperEvent {
    ClipboardSync {
        from: String,
        text: String,
    },
    Handoff {
        from: String,
        kind: String,
        target: String,
    },
    FileReceived {
        from: String,
        filename: String,
        bytes: usize,
    },
}

struct DropConn {
    active: bool,
    fin_sent: bool,
    responded: bool,
    peer_ip: [u8; 4],
    peer_mac: [u8; 6],
    peer_port: u16,
    snd_nxt: u32,
    rcv_nxt: u32,
    rx_buf: Vec<u8>,
}

impl DropConn {
    const fn empty() -> Self {
        Self {
            active: false,
            fin_sent: false,
            responded: false,
            peer_ip: [0; 4],
            peer_mac: [0; 6],
            peer_port: 0,
            snd_nxt: 0,
            rcv_nxt: 0,
            rx_buf: Vec::new(),
        }
    }
}

struct SuperState {
    inited: bool,
    self_id: String,
    self_name: String,
    self_form: String,
    peers: Vec<PeerDevice>,
    events: Vec<SuperEvent>,
    dirty: bool,
    drops_sent: u32,
    drops_recv: u32,
    clips_synced: u32,
    handoffs_done: u32,
    conns: [DropConn; 2],
}

struct SuperLock {
    locked: AtomicBool,
    inner: UnsafeCell<SuperState>,
}

unsafe impl Sync for SuperLock {}

static SUPER: SuperLock = SuperLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(SuperState {
        inited: false,
        self_id: String::new(),
        self_name: String::new(),
        self_form: String::new(),
        peers: Vec::new(),
        events: Vec::new(),
        dirty: false,
        drops_sent: 0,
        drops_recv: 0,
        clips_synced: 0,
        handoffs_done: 0,
        conns: [DropConn::empty(), DropConn::empty()],
    }),
};

static SD_SEQ: AtomicU32 = AtomicU32::new(1);

struct IrqGuard<'a> {
    lock: &'a SuperLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a SuperLock) -> Self {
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
    fn state_mut(&mut self) -> &mut SuperState {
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

#[derive(Clone)]
pub struct SuperSnapshot {
    pub self_id: String,
    pub self_name: String,
    pub self_form: String,
    pub peers: Vec<PeerDevice>,
    pub drops_sent: u32,
    pub drops_recv: u32,
    pub clips_synced: u32,
    pub handoffs_done: u32,
}

pub fn init(form_factor: &str) {
    let mac = net::local_mac();
    let id = format!("WMOS-{:02X}{:02X}{:02X}", mac[3], mac[4], mac[5]);
    let name = match form_factor {
        "phone" => String::from("WMOS-iPhone"),
        "tablet" => String::from("WMOS-iPad"),
        _ => String::from("WMOS-Mac"),
    };
    {
        let mut g = IrqGuard::acquire(&SUPER);
        let st = g.state_mut();
        st.inited = true;
        st.self_id = id.clone();
        st.self_name = name.clone();
        st.self_form = String::from(form_factor);
    }
    serial_println!(
        "[wmos] superdev ok id={} name={} udp={} tcp={}",
        id,
        name,
        SUPERDEV_UDP_PORT,
        SUPERDEV_TCP_PORT
    );
}

pub fn set_self_form(form_factor: &str) {
    let mut g = IrqGuard::acquire(&SUPER);
    let st = g.state_mut();
    st.self_form = String::from(form_factor);
    st.self_name = match form_factor {
        "phone" => String::from("WMOS-iPhone"),
        "tablet" => String::from("WMOS-iPad"),
        _ => String::from("WMOS-Mac"),
    };
}

pub fn snapshot() -> SuperSnapshot {
    let mut g = IrqGuard::acquire(&SUPER);
    let st = g.state_mut();
    SuperSnapshot {
        self_id: st.self_id.clone(),
        self_name: st.self_name.clone(),
        self_form: st.self_form.clone(),
        peers: st.peers.clone(),
        drops_sent: st.drops_sent,
        drops_recv: st.drops_recv,
        clips_synced: st.clips_synced,
        handoffs_done: st.handoffs_done,
    }
}

pub fn peer_count() -> usize {
    let mut g = IrqGuard::acquire(&SUPER);
    g.state_mut().peers.len()
}

pub fn take_dirty() -> bool {
    let mut g = IrqGuard::acquire(&SUPER);
    let st = g.state_mut();
    let d = st.dirty;
    st.dirty = false;
    d
}

pub fn take_event() -> Option<SuperEvent> {
    let mut g = IrqGuard::acquire(&SUPER);
    let st = g.state_mut();
    if st.events.is_empty() {
        None
    } else {
        Some(st.events.remove(0))
    }
}

pub fn toggle_link(idx: usize) -> Option<(String, bool)> {
    let mut g = IrqGuard::acquire(&SUPER);
    let st = g.state_mut();
    let p = st.peers.get_mut(idx)?;
    p.linked = !p.linked;
    st.dirty = true;
    let res = (p.name.clone(), p.linked);
    serial_println!("[wmos] superdev link peer={} linked={}", res.0, res.1);
    Some(res)
}

fn build_packet(kind: &str, payload: &str) -> Vec<u8> {
    let (id, name, form) = {
        let mut g = IrqGuard::acquire(&SUPER);
        let st = g.state_mut();
        (st.self_id.clone(), st.self_name.clone(), st.self_form.clone())
    };
    let seq = SD_SEQ.fetch_add(1, Ordering::Relaxed);
    let clean_payload: String = payload
        .chars()
        .take(480)
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect();
    format!(
        "WMOS-SD1|{}|{}|{}|{}|{}|{}|{}",
        kind, id, name, form, SUPERDEV_TCP_PORT, seq, clean_payload
    )
    .into_bytes()
}

fn fmt_ip(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// Broadcasts LAN discovery (`HELLO`) on UDP `:19996` and also probes gateway / optional peer IP.
pub fn scan(probe_ip: Option<[u8; 4]>) -> Result<(), &'static str> {
    if !net::is_up() {
        return Err("Network interface is down");
    }
    let pkt = build_packet("HELLO", "discover");
    let _ = net::send_udp([255, 255, 255, 255], SUPERDEV_UDP_PORT, SUPERDEV_UDP_PORT, &pkt);
    let gw = net::config().gateway;
    if gw != [0, 0, 0, 0] {
        let _ = net::send_udp(gw, SUPERDEV_UDP_PORT, SUPERDEV_UDP_PORT, &pkt);
    }
    if let Some(ip) = probe_ip {
        if ip != gw && ip != [255, 255, 255, 255] {
            let _ = net::send_udp(ip, SUPERDEV_UDP_PORT, SUPERDEV_UDP_PORT, &pkt);
        }
    }
    serial_println!("[wmos] superdev scan sent");
    Ok(())
}

/// Pushes text to a specific peer or all linked/known peers via Universal Clipboard (`CLIP`).
pub fn send_clipboard(target_ip: Option<[u8; 4]>, text: &str) -> Result<usize, &'static str> {
    if !net::is_up() {
        return Err("Network interface is down");
    }
    if text.is_empty() {
        return Err("Clipboard text is empty");
    }
    let pkt = build_packet("CLIP", text);
    let targets: Vec<[u8; 4]> = if let Some(ip) = target_ip {
        alloc::vec![ip]
    } else {
        let mut g = IrqGuard::acquire(&SUPER);
        let st = g.state_mut();
        let linked: Vec<[u8; 4]> = st.peers.iter().filter(|p| p.linked).map(|p| p.ip).collect();
        if !linked.is_empty() {
            linked
        } else if !st.peers.is_empty() {
            st.peers.iter().map(|p| p.ip).collect()
        } else {
            alloc::vec![[255, 255, 255, 255], net::config().gateway]
        }
    };
    let mut sent = 0usize;
    for ip in targets {
        if net::send_udp(ip, SUPERDEV_UDP_PORT, SUPERDEV_UDP_PORT, &pkt).is_ok() {
            sent += 1;
            serial_println!(
                "[wmos] superdev clip send ok to={} bytes={}",
                fmt_ip(ip),
                text.len()
            );
        }
    }
    if sent > 0 {
        let mut g = IrqGuard::acquire(&SUPER);
        g.state_mut().clips_synced = g.state_mut().clips_synced.saturating_add(1);
        Ok(sent)
    } else {
        Err("Failed to transmit clipboard packet")
    }
}

/// Sends a cross-device Continuity Handoff task (`url:...` | `media:...` | `app:...`) over UDP `:19996`.
pub fn send_handoff(target_ip: [u8; 4], kind: &str, target: &str) -> Result<(), &'static str> {
    if !net::is_up() {
        return Err("Network interface is down");
    }
    let payload = format!("{}:{}", kind.trim(), target.trim());
    let pkt = build_packet("HANDOFF", &payload);
    net::send_udp(target_ip, SUPERDEV_UDP_PORT, SUPERDEV_UDP_PORT, &pkt)?;
    {
        let mut g = IrqGuard::acquire(&SUPER);
        g.state_mut().handoffs_done = g.state_mut().handoffs_done.saturating_add(1);
    }
    serial_println!(
        "[wmos] superdev handoff send ok to={} target={}",
        fmt_ip(target_ip),
        payload
    );
    Ok(())
}

/// Transfers a local file to a peer's WMOS Drop TCP listener (`:19997`).
pub fn drop_send_file(
    target_ip: [u8; 4],
    port: u16,
    local_path: &str,
) -> Result<(String, usize), &'static str> {
    if !net::is_up() {
        return Err("Network interface is down");
    }
    let clean_path = local_path.trim().trim_start_matches('/');
    let data = fs::read(clean_path).ok_or("Local file not found")?;
    if data.len() > MAX_DROP_BYTES {
        return Err("File exceeds 512 KiB Drop limit");
    }
    let leaf = clean_path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("dropped.bin");
    let self_name = {
        let mut g = IrqGuard::acquire(&SUPER);
        g.state_mut().self_name.clone()
    };

    let header = format!(
        "WMOS-DROP1\nFROM:{}\nFILE:{}\nSIZE:{}\n\n",
        self_name,
        leaf,
        data.len()
    );
    let mut stream = TcpStream::connect(target_ip, port)?;
    stream.send_all(header.as_bytes())?;
    stream.send_all(&data)?;
    let resp = stream.recv_some(10, 400).unwrap_or_default();
    stream.close();

    let resp_str = core::str::from_utf8(&resp).unwrap_or("").trim();
    if !resp_str.starts_with("WMOS-DROP1 OK") {
        return Err("Peer did not acknowledge WMOS-DROP1");
    }
    {
        let mut g = IrqGuard::acquire(&SUPER);
        let st = g.state_mut();
        st.drops_sent = st.drops_sent.saturating_add(1);
        st.dirty = true;
    }
    serial_println!(
        "[wmos] superdev drop send ok to={}:{} file={} bytes={}",
        fmt_ip(target_ip),
        port,
        leaf,
        data.len()
    );
    Ok((String::from(leaf), data.len()))
}

fn upsert_peer(
    st: &mut SuperState,
    id: &str,
    name: &str,
    form: &str,
    ip: [u8; 4],
    tcp_port: u16,
) -> bool {
    let now = pit::ticks();
    if let Some(p) = st.peers.iter_mut().find(|p| p.id == id || p.ip == ip) {
        p.name = String::from(name);
        p.form_factor = String::from(form);
        p.ip = ip;
        p.tcp_port = tcp_port;
        p.last_seen_ticks = now;
        return false;
    }
    if st.peers.len() >= MAX_PEERS {
        st.peers.remove(0);
    }
    st.peers.push(PeerDevice {
        id: String::from(id),
        name: String::from(name),
        form_factor: String::from(form),
        ip,
        tcp_port,
        linked: true, // Auto-link newly discovered LAN companion devices for seamless continuity
        last_seen_ticks: now,
    });
    true
}

/// Called from `net::handle_non_tcp_frame` whenever a UDP packet hits port `19996`.
pub(crate) fn on_udp_packet(src_ip: [u8; 4], _src_port: u16, payload: &[u8]) {
    let Ok(text) = core::str::from_utf8(payload) else {
        return;
    };
    let mut parts = text.splitn(8, '|');
    let Some(magic) = parts.next() else { return };
    if magic != "WMOS-SD1" {
        return;
    }
    let Some(kind) = parts.next() else { return };
    let Some(peer_id) = parts.next() else { return };
    let Some(peer_name) = parts.next() else { return };
    let Some(peer_form) = parts.next() else { return };
    let tcp_port = parts
        .next()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(SUPERDEV_TCP_PORT);
    let _seq = parts.next();
    let body = parts.next().unwrap_or("");

    let mut reply_here = false;
    let new_peer: bool;
    {
        let mut g = IrqGuard::acquire(&SUPER);
        let st = g.state_mut();
        if !st.inited || peer_id == st.self_id {
            return;
        }
        new_peer = upsert_peer(st, peer_id, peer_name, peer_form, src_ip, tcp_port);
        st.dirty = true;

        match kind {
            "HELLO" => {
                reply_here = true;
            }
            "HERE" => {}
            "CLIP" => {
                if !body.is_empty() {
                    st.clips_synced = st.clips_synced.saturating_add(1);
                    st.events.push(SuperEvent::ClipboardSync {
                        from: String::from(peer_name),
                        text: String::from(body),
                    });
                }
            }
            "HANDOFF" => {
                if let Some((hk, ht)) = body.split_once(':') {
                    st.handoffs_done = st.handoffs_done.saturating_add(1);
                    st.events.push(SuperEvent::Handoff {
                        from: String::from(peer_name),
                        kind: String::from(hk),
                        target: String::from(ht),
                    });
                }
            }
            _ => {}
        }
    }

    if new_peer {
        serial_println!(
            "[wmos] superdev peer id={} name={} form={} ip={}",
            peer_id,
            peer_name,
            peer_form,
            fmt_ip(src_ip)
        );
    }

    match kind {
        "CLIP" if !body.is_empty() => {
            clipboard::set(body);
            serial_println!(
                "[wmos] superdev clip recv from={} bytes={}",
                peer_name,
                body.len()
            );
        }
        "HANDOFF" if body.contains(':') => {
            serial_println!(
                "[wmos] superdev handoff recv from={} target={}",
                peer_name,
                body
            );
        }
        _ => {}
    }

    if reply_here {
        let here = build_packet("HERE", "online");
        let _ = net::send_udp(src_ip, SUPERDEV_UDP_PORT, SUPERDEV_UDP_PORT, &here);
    }
}

fn send_drop_tcp_seg(
    dst_ip: [u8; 4],
    dst_mac: [u8; 6],
    dst_port: u16,
    flags: u8,
    seq: u32,
    ack: u32,
    payload: &[u8],
) {
    let tcp_len = 20 + payload.len();
    if tcp_len > 1480 {
        return;
    }
    let src_ip = net::config().ip;
    let mut buf = [0u8; 1480];
    buf[0..2].copy_from_slice(&SUPERDEV_TCP_PORT.to_be_bytes());
    buf[2..4].copy_from_slice(&dst_port.to_be_bytes());
    buf[4..8].copy_from_slice(&seq.to_be_bytes());
    buf[8..12].copy_from_slice(&ack.to_be_bytes());
    buf[12] = 5u8 << 4;
    buf[13] = flags;
    buf[14..16].copy_from_slice(&65535u16.to_be_bytes());
    buf[16..18].copy_from_slice(&[0, 0]);
    buf[18..20].copy_from_slice(&[0, 0]);
    buf[20..tcp_len].copy_from_slice(payload);

    let csum = net::pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_TCP, &buf[..tcp_len]);
    buf[16..18].copy_from_slice(&csum.to_be_bytes());
    let _ = net::send_ipv4_packet(dst_mac, dst_ip, IP_PROTO_TCP, &buf[..tcp_len]);
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    if buf.len() < 2 {
        return None;
    }
    for i in 0..=(buf.len() - 2) {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some(i + 2);
        }
    }
    None
}

fn parse_drop_header(hdr: &[u8]) -> Option<(String, String, usize)> {
    let text = core::str::from_utf8(hdr).ok()?;
    let mut lines = text.lines();
    if lines.next()?.trim() != "WMOS-DROP1" {
        return None;
    }
    let mut from = String::from("Peer");
    let mut file = String::from("drop.bin");
    let mut size = 0usize;
    for line in lines {
        if let Some(v) = line.strip_prefix("FROM:") {
            from = String::from(v.trim());
        } else if let Some(v) = line.strip_prefix("FILE:") {
            file = String::from(v.trim());
        } else if let Some(v) = line.strip_prefix("SIZE:") {
            size = v.trim().parse::<usize>().ok()?;
        }
    }
    if size > MAX_DROP_BYTES {
        return None;
    }
    Some((from, file, size))
}

fn sanitize_leaf(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch == '/' || ch == '\\' || ch == ':' || ch == '\0' {
            continue;
        }
        if out.len() + ch.len_utf8() <= 48 {
            out.push(ch);
        }
    }
    if out.is_empty() || out == "." || out == ".." {
        String::from("received_file.bin")
    } else {
        out
    }
}

struct CompletedDrop {
    slot: usize,
    peer_ip: [u8; 4],
    peer_mac: [u8; 6],
    peer_port: u16,
    snd_nxt: u32,
    rcv_nxt: u32,
    from: String,
    filename: String,
    data: Vec<u8>,
}

/// Non-blocking inbound WMOS Drop TCP `:19997` packet handler called from `net::handle_non_tcp_frame`.
pub(crate) fn on_tcp_packet(src_ip: [u8; 4], src_mac: [u8; 6], tcp_bytes: &[u8]) {
    if tcp_bytes.len() < 20 {
        return;
    }
    let peer_port = u16::from_be_bytes([tcp_bytes[0], tcp_bytes[1]]);
    let dst_port = u16::from_be_bytes([tcp_bytes[2], tcp_bytes[3]]);
    if dst_port != SUPERDEV_TCP_PORT {
        return;
    }
    let seg_seq = u32::from_be_bytes([tcp_bytes[4], tcp_bytes[5], tcp_bytes[6], tcp_bytes[7]]);
    let seg_ack = u32::from_be_bytes([tcp_bytes[8], tcp_bytes[9], tcp_bytes[10], tcp_bytes[11]]);
    let data_off = ((tcp_bytes[12] >> 4) as usize) * 4;
    if data_off < 20 || tcp_bytes.len() < data_off {
        return;
    }
    let flags = tcp_bytes[13];
    let payload = &tcp_bytes[data_off..];

    let completed: Option<CompletedDrop> = {
        let mut g = IrqGuard::acquire(&SUPER);
        let st = g.state_mut();
        if !st.inited {
            return;
        }
        let conns = &mut st.conns;

        if (flags & TCP_SYN) != 0 && (flags & TCP_ACK) == 0 {
            let slot = conns
                .iter()
                .position(|c| c.active && c.peer_ip == src_ip && c.peer_port == peer_port)
                .or_else(|| conns.iter().position(|c| !c.active))
                .or_else(|| conns.iter().position(|c| c.fin_sent))
                .unwrap_or(0);
            let isn = ((pit::ticks() as u32).wrapping_mul(1_664_525)) ^ 0x5D19_9970;
            let rcv_nxt = seg_seq.wrapping_add(1);
            conns[slot] = DropConn {
                active: true,
                fin_sent: false,
                responded: false,
                peer_ip: src_ip,
                peer_mac: src_mac,
                peer_port,
                snd_nxt: isn.wrapping_add(1),
                rcv_nxt,
                rx_buf: Vec::new(),
            };
            send_drop_tcp_seg(src_ip, src_mac, peer_port, TCP_SYN | TCP_ACK, isn, rcv_nxt, &[]);
            return;
        }

        let Some(slot) = conns
            .iter()
            .position(|c| c.active && c.peer_ip == src_ip && c.peer_port == peer_port)
        else {
            if (flags & TCP_RST) == 0 {
                let ack = seg_seq.wrapping_add(payload.len() as u32);
                send_drop_tcp_seg(src_ip, src_mac, peer_port, TCP_RST, seg_ack, ack, &[]);
            }
            return;
        };

        if (flags & TCP_RST) != 0 {
            conns[slot].active = false;
            conns[slot].rx_buf.clear();
            return;
        }

        let conn = &mut conns[slot];
        conn.peer_mac = src_mac;

        if !payload.is_empty() {
            if seg_seq == conn.rcv_nxt {
                if conn.rx_buf.len() + payload.len() <= MAX_DROP_BYTES + 512 {
                    conn.rx_buf.extend_from_slice(payload);
                }
                conn.rcv_nxt = conn.rcv_nxt.wrapping_add(payload.len() as u32);
            }
            send_drop_tcp_seg(
                conn.peer_ip,
                conn.peer_mac,
                conn.peer_port,
                TCP_ACK,
                conn.snd_nxt,
                conn.rcv_nxt,
                &[],
            );
        }

        if (flags & TCP_FIN) != 0 {
            conn.rcv_nxt = conn.rcv_nxt.wrapping_add(1);
            send_drop_tcp_seg(
                conn.peer_ip,
                conn.peer_mac,
                conn.peer_port,
                TCP_ACK,
                conn.snd_nxt,
                conn.rcv_nxt,
                &[],
            );
            if conn.fin_sent {
                conn.active = false;
                conn.rx_buf.clear();
                return;
            }
        }

        if !conn.responded {
            if let Some(hdr_end) = find_header_end(&conn.rx_buf) {
                if let Some((from, filename, expected_size)) = parse_drop_header(&conn.rx_buf[..hdr_end]) {
                    if conn.rx_buf.len() >= hdr_end + expected_size {
                        let data = conn.rx_buf[hdr_end..hdr_end + expected_size].to_vec();
                        conn.responded = true;
                        conn.rx_buf.clear();
                        Some(CompletedDrop {
                            slot,
                            peer_ip: conn.peer_ip,
                            peer_mac: conn.peer_mac,
                            peer_port: conn.peer_port,
                            snd_nxt: conn.snd_nxt,
                            rcv_nxt: conn.rcv_nxt,
                            from,
                            filename,
                            data,
                        })
                    } else {
                        None
                    }
                } else {
                    conn.responded = true;
                    conn.active = false;
                    conn.rx_buf.clear();
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(done) = completed {
        let leaf = sanitize_leaf(&done.filename);
        let save_rel = format!("home/wmos/Downloads/{}", leaf);
        let saved_ok = fs::write(&save_rel, &done.data).is_ok();
        let resp = if saved_ok {
            format!("WMOS-DROP1 OK /{}\n", save_rel)
        } else {
            String::from("WMOS-DROP1 ERR write_failed\n")
        };
        send_drop_tcp_seg(
            done.peer_ip,
            done.peer_mac,
            done.peer_port,
            TCP_PSH | TCP_ACK | TCP_FIN,
            done.snd_nxt,
            done.rcv_nxt,
            resp.as_bytes(),
        );
        {
            let mut g = IrqGuard::acquire(&SUPER);
            let st = g.state_mut();
            let c = &mut st.conns[done.slot];
            c.snd_nxt = c.snd_nxt.wrapping_add(resp.len() as u32 + 1);
            c.fin_sent = true;
            c.active = false;
            if saved_ok {
                st.drops_recv = st.drops_recv.saturating_add(1);
                st.dirty = true;
                st.events.push(SuperEvent::FileReceived {
                    from: done.from.clone(),
                    filename: leaf.clone(),
                    bytes: done.data.len(),
                });
            }
        }
        if saved_ok {
            serial_println!(
                "[wmos] superdev drop recv ok from={} file={} bytes={}",
                done.from,
                leaf,
                done.data.len()
            );
        }
    }
}
