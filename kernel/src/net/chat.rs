//! Dual-mode LAN (UDP :19999 broadcast/P2P) + WAN (TCP :19998 persistent relay) QQ-style chat engine.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};

use crate::arch::{pit, rtc};
use crate::crypto::{chacha20, csprng_fill, ed25519, hmac, sha256, x25519};
use crate::fs;
use crate::license;
use crate::net;
use crate::serial_println;

/// UDP port used for zero-config LAN discovery, group hall broadcast, and direct P2P messages.
pub const LAN_UDP_PORT: u16 = 19999;
/// Default TCP port used by WAN relay servers (`tools/wmos_chat_relay.py`).
pub const DEFAULT_WAN_PORT: u16 = 19998;
/// Built-in LAN broadcast group channel name.
pub const ROOM_LAN_HALL: &str = "#lan-hall";
/// Built-in WAN global relay group channel name.
pub const ROOM_WAN_WORLD: &str = "#world";

const IP_PROTO_TCP: u8 = 6;
const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

const MAX_PEERS: usize = 32;
const MAX_MESSAGES: usize = 160;
const QQ_CFG_PATH: &str = "disk/qq.cfg";
const QQ_HISTORY_PATH: &str = "home/wmos/Documents/qq_history.log";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum UserStatus {
    Online,
    Busy,
    Away,
}

impl UserStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Busy => "busy",
            Self::Away => "away",
        }
    }

    pub const fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Online, true) => "在线",
            (Self::Online, false) => "Online",
            (Self::Busy, true) => "忙碌",
            (Self::Busy, false) => "Busy",
            (Self::Away, true) => "离开",
            (Self::Away, false) => "Away",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Online => Self::Busy,
            Self::Busy => Self::Away,
            Self::Away => Self::Online,
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim() {
            "busy" => Self::Busy,
            "away" => Self::Away,
            _ => Self::Online,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TransportScope {
    Lan,
    Wan,
    System,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WanState {
    Disconnected,
    Connecting,
    Connected,
}

#[derive(Clone)]
pub struct ChatPeer {
    pub uin: String,
    pub nick: String,
    pub status: UserStatus,
    pub scope: TransportScope,
    pub lan_ip: Option<[u8; 4]>,
    pub last_seen_secs: u64,
}

#[derive(Clone)]
pub struct ChatMessage {
    pub channel: String,
    pub from_nick: String,
    pub text: String,
    pub scope: TransportScope,
    pub is_self: bool,
    pub is_nudge: bool,
    pub encrypted: bool,
    pub hh: u8,
    pub mm: u8,
}

#[derive(Clone)]
pub struct ChatSnapshot {
    pub my_uin: String,
    pub my_nick: String,
    pub my_status: UserStatus,
    pub wan_state: WanState,
    pub wan_host: String,
    pub wan_port: u16,
    pub wan_server_name: String,
    pub wan_rtt_ms: u64,
    pub e2ee_enabled: bool,
    pub peers: Vec<ChatPeer>,
    pub messages: Vec<ChatMessage>,
    pub unread: Vec<(String, usize)>,
}

struct WanTcpConn {
    state: WanState,
    local_port: u16,
    peer_ip: [u8; 4],
    peer_mac: [u8; 6],
    peer_port: u16,
    snd_nxt: u32,
    rcv_nxt: u32,
    rx_line_buf: Vec<u8>,
    connect_tick: u64,
    rtt_ms: u64,
    last_ping_tick: u64,
}

impl WanTcpConn {
    const fn empty() -> Self {
        Self {
            state: WanState::Disconnected,
            local_port: 0,
            peer_ip: [0; 4],
            peer_mac: [0; 6],
            peer_port: 0,
            snd_nxt: 0,
            rcv_nxt: 0,
            rx_line_buf: Vec::new(),
            connect_tick: 0,
            rtt_ms: 0,
            last_ping_tick: 0,
        }
    }
}

struct ChatState {
    initialized: bool,
    my_uin: String,
    my_nick: String,
    my_status: UserStatus,
    wan_host: String,
    wan_port: u16,
    wan_server_name: String,
    wan: WanTcpConn,
    e2ee_enabled: bool,
    e2ee_passphrase: String,
    peers: Vec<ChatPeer>,
    messages: Vec<ChatMessage>,
    unread: Vec<(String, usize)>,
    pending_toast: Option<(String, String)>,
}

impl ChatState {
    const fn new() -> Self {
        Self {
            initialized: false,
            my_uin: String::new(),
            my_nick: String::new(),
            my_status: UserStatus::Online,
            wan_host: String::new(),
            wan_port: DEFAULT_WAN_PORT,
            wan_server_name: String::new(),
            wan: WanTcpConn::empty(),
            e2ee_enabled: false,
            e2ee_passphrase: String::new(),
            peers: Vec::new(),
            messages: Vec::new(),
            unread: Vec::new(),
            pending_toast: None,
        }
    }
}

struct ChatLock {
    locked: AtomicBool,
    state: UnsafeCell<ChatState>,
}

unsafe impl Sync for ChatLock {}

static CHAT: ChatLock = ChatLock {
    locked: AtomicBool::new(false),
    state: UnsafeCell::new(ChatState::new()),
};

static DIRTY: AtomicBool = AtomicBool::new(false);
static WAN_LOCAL_PORT: AtomicU16 = AtomicU16::new(0);
static NEXT_WAN_PORT: AtomicU16 = AtomicU16::new(42100);
static NEXT_ISN: AtomicU32 = AtomicU32::new(0x5151_2026);

struct LockGuard<'a> {
    lock: &'a ChatLock,
}

impl<'a> LockGuard<'a> {
    fn acquire(lock: &'a ChatLock) -> Self {
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock }
    }

    #[inline]
    fn get_mut(&mut self) -> &mut ChatState {
        unsafe { &mut *self.lock.state.get() }
    }
}

impl Drop for LockGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
    }
}

const DEFAULT_E2EE_PASSPHRASE: &str = "wmos-zero-trust-room";

fn derive_e2ee_key(passphrase: &str, channel: &str) -> [u8; 32] {
    let secret = if passphrase.is_empty() {
        DEFAULT_E2EE_PASSPHRASE
    } else {
        passphrase
    };
    let mut h_priv = sha256::Sha256::new();
    h_priv.update(b"WMOS-QQ-E2EE-PRIV:");
    h_priv.update(secret.as_bytes());
    h_priv.update(b":");
    h_priv.update(channel.as_bytes());
    let priv_a = h_priv.finalize();

    let mut h_peer = sha256::Sha256::new();
    h_peer.update(b"WMOS-QQ-E2EE-PEER:");
    h_peer.update(secret.as_bytes());
    h_peer.update(b":");
    h_peer.update(channel.as_bytes());
    let priv_b = h_peer.finalize();

    let pub_b = x25519::x25519_base(&priv_b);
    let shared = x25519::x25519(&priv_a, &pub_b);
    let prk = hmac::hkdf_extract(b"wmos-qq-e2ee-v22", &shared);
    let okm = hmac::hkdf_expand(&prk, channel.as_bytes(), 32);
    let mut key = [0u8; 32];
    key.copy_from_slice(&okm[..32]);
    key
}

fn parse_hex_vec(s: &str) -> Option<Vec<u8>> {
    let t = s.trim();
    if t.is_empty() || (t.len() & 1) != 0 {
        return None;
    }
    let bytes = t.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for i in (0..bytes.len()).step_by(2) {
        let hi = match bytes[i] {
            b'0'..=b'9' => bytes[i] - b'0',
            b'a'..=b'f' => bytes[i] - b'a' + 10,
            b'A'..=b'F' => bytes[i] - b'A' + 10,
            _ => return None,
        };
        let lo = match bytes[i + 1] {
            b'0'..=b'9' => bytes[i + 1] - b'0',
            b'a'..=b'f' => bytes[i + 1] - b'a' + 10,
            b'A'..=b'F' => bytes[i + 1] - b'A' + 10,
            _ => return None,
        };
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn e2ee_encrypt(passphrase: &str, channel: &str, plaintext: &str) -> String {
    let key = derive_e2ee_key(passphrase, channel);
    let mut nonce = [0u8; 12];
    csprng_fill(&mut nonce);
    let ct_with_tag = chacha20::seal(&key, &nonce, channel.as_bytes(), plaintext.as_bytes());
    format!(
        "E2EE:{}:{}",
        ed25519::hex_encode(&nonce),
        ed25519::hex_encode(&ct_with_tag)
    )
}

fn e2ee_try_decrypt(passphrase: &str, channel: &str, wire: &str) -> Option<Result<String, &'static str>> {
    let rest = wire.strip_prefix("E2EE:")?;
    let Some((nonce_hex, ct_hex)) = rest.split_once(':') else {
        return Some(Err("Malformed E2EE envelope"));
    };
    let Some(nonce) = ed25519::parse_hex::<12>(nonce_hex) else {
        return Some(Err("Malformed E2EE nonce"));
    };
    let Some(ct_with_tag) = parse_hex_vec(ct_hex) else {
        return Some(Err("Malformed E2EE ciphertext"));
    };
    let key = derive_e2ee_key(passphrase, channel);
    match chacha20::open(&key, &nonce, channel.as_bytes(), &ct_with_tag) {
        Ok(pt) => Some(Ok(String::from_utf8_lossy(&pt).into_owned())),
        Err(e) => Some(Err(e)),
    }
}

/// Enables or disables X25519 + ChaCha20-Poly1305 End-to-End Encryption for WMOS QQ.
pub fn set_e2ee(on: bool) {
    {
        let mut guard = LockGuard::acquire(&CHAT);
        guard.get_mut().e2ee_enabled = on;
    }
    DIRTY.store(true, Ordering::Release);
    serial_println!("[wmos] qq e2ee={}", if on { "on" } else { "off" });
}

/// Returns whether WMOS QQ End-to-End Encryption is currently active.
pub fn is_e2ee_enabled() -> bool {
    let mut guard = LockGuard::acquire(&CHAT);
    guard.get_mut().e2ee_enabled
}

/// Updates the shared X25519 E2EE room passphrase and returns a 16-hex key fingerprint.
pub fn set_e2ee_key(passphrase: &str) -> Result<String, &'static str> {
    let clean = passphrase.trim();
    if clean.len() < 4 || clean.len() > 64 {
        return Err("Passphrase length must be 4..64 characters");
    }
    {
        let mut guard = LockGuard::acquire(&CHAT);
        guard.get_mut().e2ee_passphrase = String::from(clean);
    }
    let key = derive_e2ee_key(clean, ROOM_WAN_WORLD);
    let fp = sha256::hex(&key);
    serial_println!("[wmos] qq e2ee key set fp={}", &fp[..16]);
    Ok(String::from(&fp[..16]))
}

/// Returns the 16-hex SHA-256 fingerprint of the current `#world` X25519 E2EE session key.
pub fn e2ee_key_fp() -> String {
    let pass = {
        let mut guard = LockGuard::acquire(&CHAT);
        guard.get_mut().e2ee_passphrase.clone()
    };
    let key = derive_e2ee_key(&pass, ROOM_WAN_WORLD);
    let fp = sha256::hex(&key);
    String::from(&fp[..16])
}

fn sanitize_field(s: &str, max_len: usize) -> String {
    let mut out = String::new();
    for ch in s.trim().chars() {
        if out.len() >= max_len {
            break;
        }
        if ch == '|' || ch == '\r' || ch == '\n' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn sanitize_nick(s: &str) -> String {
    let mut out = String::new();
    for ch in s.trim().chars() {
        if out.len() >= 20 {
            break;
        }
        if ch == '|' || ch == ' ' || ch == '\r' || ch == '\n' {
            out.push('_');
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() {
        String::from("WMOS_User")
    } else {
        out
    }
}

fn now_hms() -> (u8, u8, u8) {
    let dt = rtc::read();
    (dt.hour, dt.minute, dt.second)
}

fn push_msg_locked(st: &mut ChatState, msg: ChatMessage, mark_unread: bool) {
    if mark_unread && !msg.is_self {
        if let Some(slot) = st.unread.iter_mut().find(|(ch, _)| *ch == msg.channel) {
            slot.1 = slot.1.saturating_add(1);
        } else {
            st.unread.push((msg.channel.clone(), 1));
        }
    }
    if st.messages.len() >= MAX_MESSAGES {
        st.messages.remove(0);
    }
    st.messages.push(msg);
    DIRTY.store(true, Ordering::Release);
}

fn upsert_peer_locked(
    st: &mut ChatState,
    uin: &str,
    nick: &str,
    status: UserStatus,
    scope: TransportScope,
    lan_ip: Option<[u8; 4]>,
) -> bool {
    if uin.is_empty() || uin == st.my_uin {
        return false;
    }
    let now = pit::uptime_secs();
    if let Some(p) = st.peers.iter_mut().find(|p| p.uin == uin) {
        p.nick = sanitize_nick(nick);
        p.status = status;
        if scope == TransportScope::Lan || p.scope != TransportScope::Lan {
            p.scope = scope;
        }
        if lan_ip.is_some() {
            p.lan_ip = lan_ip;
        }
        p.last_seen_secs = now;
        DIRTY.store(true, Ordering::Release);
        return false;
    }
    if st.peers.len() >= MAX_PEERS {
        st.peers.remove(0);
    }
    st.peers.push(ChatPeer {
        uin: String::from(uin),
        nick: sanitize_nick(nick),
        status,
        scope,
        lan_ip,
        last_seen_secs: now,
    });
    DIRTY.store(true, Ordering::Release);
    true
}

fn send_tcp_seg_raw(
    local_port: u16,
    peer_ip: [u8; 4],
    peer_mac: [u8; 6],
    peer_port: u16,
    flags: u8,
    seq: u32,
    ack: u32,
    payload: &[u8],
) -> Result<(), &'static str> {
    let tcp_len = 20 + payload.len();
    if tcp_len > 1480 {
        return Err("TCP payload exceeds MTU");
    }
    let src_ip = net::config().ip;
    let mut buf = [0u8; 1480];
    buf[0..2].copy_from_slice(&local_port.to_be_bytes());
    buf[2..4].copy_from_slice(&peer_port.to_be_bytes());
    buf[4..8].copy_from_slice(&seq.to_be_bytes());
    buf[8..12].copy_from_slice(&ack.to_be_bytes());
    buf[12] = 0x50;
    buf[13] = flags;
    buf[14..16].copy_from_slice(&8192u16.to_be_bytes());
    buf[16..18].copy_from_slice(&[0, 0]);
    buf[18..20].copy_from_slice(&[0, 0]);
    if !payload.is_empty() {
        buf[20..tcp_len].copy_from_slice(payload);
    }
    let csum = net::pseudo_header_checksum(src_ip, peer_ip, IP_PROTO_TCP, &buf[..tcp_len]);
    buf[16..18].copy_from_slice(&csum.to_be_bytes());
    net::send_ipv4_packet(peer_mac, peer_ip, IP_PROTO_TCP, &buf[..tcp_len])
}

fn derive_default_uin() -> String {
    let hw = license::info().hw_id;
    let mut acc: u32 = 0;
    for b in hw.bytes().take(8) {
        let v = match b {
            b'0'..=b'9' => (b - b'0') as u32,
            b'A'..=b'F' => (b - b'A' + 10) as u32,
            b'a'..=b'f' => (b - b'a' + 10) as u32,
            _ => 0,
        };
        acc = (acc.wrapping_mul(16)).wrapping_add(v);
    }
    let tail = 10000 + (acc % 89999);
    format!("100{}", tail)
}

fn save_config_unlocked(nick: &str, wan_host: &str, wan_port: u16, status: UserStatus) {
    if !fs::is_disk_mounted() || fs::is_disk_readonly() {
        return;
    }
    let body = format!(
        "nick={}\nwan_host={}\nwan_port={}\nstatus={}\n",
        nick,
        wan_host,
        wan_port,
        status.as_str()
    );
    let _ = fs::write(QQ_CFG_PATH, body.as_bytes());
}

fn append_history_line(channel: &str, scope: TransportScope, nick: &str, text: &str) {
    let (hh, mm, ss) = now_hms();
    let tag = match scope {
        TransportScope::Lan => "LAN",
        TransportScope::Wan => "WAN",
        TransportScope::System => "SYS",
    };
    let line = format!("[{:02}:{:02}:{:02}] [{}] ({}) {}: {}\n", hh, mm, ss, tag, channel, nick, text);
    let mut existing = fs::read_to_string(QQ_HISTORY_PATH).unwrap_or_default();
    if existing.len() > 12288 {
        if let Some(pos) = existing[existing.len() - 8192..].find('\n') {
            existing = String::from(&existing[existing.len() - 8192 + pos + 1..]);
        } else {
            existing.clear();
        }
    }
    existing.push_str(&line);
    let _ = fs::write(QQ_HISTORY_PATH, existing.as_bytes());
}

/// Initializes the WMOS QQ chat subsystem and restores persisted profile from `/disk/qq.cfg`.
pub fn init() {
    let uin = derive_default_uin();
    let mut nick = String::from("WMOS_User");
    let mut wan_host = String::from("10.0.2.2");
    let mut wan_port = DEFAULT_WAN_PORT;
    let mut status = UserStatus::Online;

    if let Some(cfg_txt) = fs::read_to_string(QQ_CFG_PATH) {
        for line in cfg_txt.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "nick" if !v.trim().is_empty() => nick = sanitize_nick(v),
                    "wan_host" if !v.trim().is_empty() => wan_host = sanitize_field(v, 64),
                    "wan_port" => {
                        if let Ok(p) = v.trim().parse::<u16>() {
                            if p > 0 {
                                wan_port = p;
                            }
                        }
                    }
                    "status" => status = UserStatus::from_str(v),
                    _ => {}
                }
            }
        }
    }

    let (hh, mm, _) = now_hms();
    {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        st.initialized = true;
        st.my_uin = uin.clone();
        st.my_nick = nick;
        st.my_status = status;
        st.wan_host = wan_host;
        st.wan_port = wan_port;
        st.wan_server_name = String::new();
        st.wan = WanTcpConn::empty();
        st.e2ee_enabled = false;
        st.e2ee_passphrase = String::from(DEFAULT_E2EE_PASSPHRASE);
        st.peers.clear();
        st.messages.clear();
        st.unread.clear();
        push_msg_locked(
            st,
            ChatMessage {
                channel: String::from(ROOM_LAN_HALL),
                from_nick: String::from("System"),
                text: String::from("LAN UDP :19999 ready. Click Scan LAN or send to chat on local subnet."),
                scope: TransportScope::System,
                is_self: false,
                is_nudge: false,
                encrypted: false,
                hh,
                mm,
            },
            false,
        );
        push_msg_locked(
            st,
            ChatMessage {
                channel: String::from(ROOM_WAN_WORLD),
                from_nick: String::from("System"),
                text: String::from("WAN TCP :19998 standby. Use 'qq wan connect <host> [port]' or click Connect WAN."),
                scope: TransportScope::System,
                is_self: false,
                is_nudge: false,
                encrypted: false,
                hh,
                mm,
            },
            false,
        );
    }

    WAN_LOCAL_PORT.store(0, Ordering::Release);
    DIRTY.store(true, Ordering::Release);
    serial_println!("[wmos] qq ok uin={} lan_port={}", uin, LAN_UDP_PORT);
}

/// Returns `true` if `dst_port` belongs to the active WAN chat TCP socket.
#[inline]
pub fn wan_matches_port(dst_port: u16) -> bool {
    let p = WAN_LOCAL_PORT.load(Ordering::Acquire);
    p != 0 && p == dst_port
}

/// Consumes and returns whether new chat messages or peer changes require UI redraw.
#[inline]
pub fn take_dirty() -> bool {
    DIRTY.swap(false, Ordering::AcqRel)
}

/// Consumes any pending toast notification triggered by an incoming message or QQ nudge.
pub fn take_toast() -> Option<(String, String)> {
    let mut guard = LockGuard::acquire(&CHAT);
    guard.get_mut().pending_toast.take()
}

/// Returns a full snapshot of the QQ chat state for UI rendering or CLI inspection.
pub fn snapshot() -> ChatSnapshot {
    let mut guard = LockGuard::acquire(&CHAT);
    let st = guard.get_mut();
    ChatSnapshot {
        my_uin: st.my_uin.clone(),
        my_nick: st.my_nick.clone(),
        my_status: st.my_status,
        wan_state: st.wan.state,
        wan_host: st.wan_host.clone(),
        wan_port: st.wan_port,
        wan_server_name: st.wan_server_name.clone(),
        wan_rtt_ms: st.wan.rtt_ms,
        e2ee_enabled: st.e2ee_enabled,
        peers: st.peers.clone(),
        messages: st.messages.clone(),
        unread: st.unread.clone(),
    }
}

/// Clears unread counter for `channel` when opened in the GUI.
pub fn clear_unread(channel: &str) {
    let mut guard = LockGuard::acquire(&CHAT);
    let st = guard.get_mut();
    if let Some(slot) = st.unread.iter_mut().find(|(ch, _)| ch == channel) {
        if slot.1 > 0 {
            slot.1 = 0;
            DIRTY.store(true, Ordering::Release);
        }
    }
}

/// Updates the local user's nickname and syncs to WAN/disk.
pub fn set_nick(new_nick: &str) -> String {
    let clean = sanitize_nick(new_nick);
    let (wan_host, wan_port, status, uin, wan_connected) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        st.my_nick = clean.clone();
        DIRTY.store(true, Ordering::Release);
        (
            st.wan_host.clone(),
            st.wan_port,
            st.my_status,
            st.my_uin.clone(),
            st.wan.state == WanState::Connected,
        )
    };
    save_config_unlocked(&clean, &wan_host, wan_port, status);
    if wan_connected {
        let _ = wan_send_line(&format!("HELLO {} {} {}", uin, clean, status.as_str()));
    }
    serial_println!("[wmos] qq nick={}", clean);
    clean
}

/// Cycles online status (`Online -> Busy -> Away`) and notifies WAN/LAN peers.
pub fn cycle_status() -> UserStatus {
    let (next, nick, wan_host, wan_port, wan_connected) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        st.my_status = st.my_status.next();
        DIRTY.store(true, Ordering::Release);
        (
            st.my_status,
            st.my_nick.clone(),
            st.wan_host.clone(),
            st.wan_port,
            st.wan.state == WanState::Connected,
        )
    };
    save_config_unlocked(&nick, &wan_host, wan_port, next);
    if wan_connected {
        let _ = wan_send_line(&format!("STATUS {}", next.as_str()));
    }
    let _ = lan_scan();
    next
}

/// Updates saved WAN server target (`host:port`) without immediately connecting.
pub fn set_wan_target(host: &str, port: u16) {
    let clean_host = sanitize_field(host, 64);
    let p = if port == 0 { DEFAULT_WAN_PORT } else { port };
    let (nick, status) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        st.wan_host = clean_host.clone();
        st.wan_port = p;
        DIRTY.store(true, Ordering::Release);
        (st.my_nick.clone(), st.my_status)
    };
    save_config_unlocked(&nick, &clean_host, p, status);
}

fn send_lan_packet_fanout(payload: &[u8]) -> Result<(), &'static str> {
    if !net::is_up() {
        return Err("Network interface is down");
    }
    let cfg = net::config();
    // 1. Standard IPv4 LAN broadcast (real Ethernet / bridged VMs)
    let _ = net::send_udp([255, 255, 255, 255], LAN_UDP_PORT, LAN_UDP_PORT, payload);
    // 2. Also unicast to gateway (enables host <-> guest LAN chat under QEMU SLIRP user-mode net)
    if cfg.gateway != [0; 4] && cfg.gateway != cfg.ip {
        let _ = net::send_udp(cfg.gateway, LAN_UDP_PORT, LAN_UDP_PORT, payload);
    }
    // 3. Also deliver to any discovered LAN peer IPs
    let peer_ips: Vec<[u8; 4]> = {
        let mut guard = LockGuard::acquire(&CHAT);
        guard
            .get_mut()
            .peers
            .iter()
            .filter_map(|p| p.lan_ip)
            .filter(|&ip| ip != cfg.gateway && ip != cfg.ip)
            .collect()
    };
    for ip in peer_ips {
        let _ = net::send_udp(ip, LAN_UDP_PORT, LAN_UDP_PORT, payload);
    }
    Ok(())
}

/// Broadcasts a LAN UDP `:19999` presence beacon to discover peers on the local network.
pub fn lan_scan() -> Result<(), &'static str> {
    let (uin, nick, status) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        (st.my_uin.clone(), st.my_nick.clone(), st.my_status)
    };
    let pkt = format!("WMOSQQ|1|BEACON|{}|{}|{}", uin, nick, status.as_str());
    send_lan_packet_fanout(pkt.as_bytes())?;
    serial_println!("[wmos] qq lan scan sent uin={}", uin);
    Ok(())
}

/// Sends a LAN group chat message to `#lan-hall` over UDP `:19999`.
pub fn lan_send_group(text: &str) -> Result<(), &'static str> {
    let clean = sanitize_field(text, 240);
    if clean.is_empty() {
        return Err("Message is empty");
    }
    let (uin, nick, e2ee_on, e2ee_pass) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        (
            st.my_uin.clone(),
            st.my_nick.clone(),
            st.e2ee_enabled,
            st.e2ee_passphrase.clone(),
        )
    };
    let wire = if e2ee_on {
        e2ee_encrypt(&e2ee_pass, ROOM_LAN_HALL, &clean)
    } else {
        clean.clone()
    };
    let pkt = format!("WMOSQQ|1|GRP|{}|{}|{}|{}", uin, nick, ROOM_LAN_HALL, wire);
    send_lan_packet_fanout(pkt.as_bytes())?;

    let (hh, mm, _) = now_hms();
    {
        let mut guard = LockGuard::acquire(&CHAT);
        push_msg_locked(
            guard.get_mut(),
            ChatMessage {
                channel: String::from(ROOM_LAN_HALL),
                from_nick: nick.clone(),
                text: clean.clone(),
                scope: TransportScope::Lan,
                is_self: true,
                is_nudge: false,
                encrypted: e2ee_on,
                hh,
                mm,
            },
            false,
        );
    }
    append_history_line(ROOM_LAN_HALL, TransportScope::Lan, &nick, &clean);
    serial_println!(
        "[wmos] qq lan send room={} len={} e2ee={}",
        ROOM_LAN_HALL,
        clean.len(),
        e2ee_on
    );
    Ok(())
}

/// Sends a direct P2P LAN message to a specific IPv4 peer (`dst_ip:19999`).
pub fn lan_send_dm(dst_ip: [u8; 4], peer_uin: Option<&str>, text: &str) -> Result<(), &'static str> {
    if !net::is_up() {
        return Err("Network interface is down");
    }
    let clean = sanitize_field(text, 240);
    if clean.is_empty() {
        return Err("Message is empty");
    }
    let (uin, nick, channel, e2ee_on, e2ee_pass) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        let ch = if let Some(pu) = peer_uin {
            String::from(pu)
        } else if let Some(p) = st.peers.iter().find(|p| p.lan_ip == Some(dst_ip)) {
            p.uin.clone()
        } else {
            format!("{}.{}.{}.{}", dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3])
        };
        (
            st.my_uin.clone(),
            st.my_nick.clone(),
            ch,
            st.e2ee_enabled,
            st.e2ee_passphrase.clone(),
        )
    };
    let wire = if e2ee_on {
        e2ee_encrypt(&e2ee_pass, &channel, &clean)
    } else {
        clean.clone()
    };
    let pkt = format!("WMOSQQ|1|DM|{}|{}|{}|{}", uin, nick, channel, wire);
    net::send_udp(dst_ip, LAN_UDP_PORT, LAN_UDP_PORT, pkt.as_bytes())?;

    let (hh, mm, _) = now_hms();
    {
        let mut guard = LockGuard::acquire(&CHAT);
        push_msg_locked(
            guard.get_mut(),
            ChatMessage {
                channel: channel.clone(),
                from_nick: nick.clone(),
                text: clean.clone(),
                scope: TransportScope::Lan,
                is_self: true,
                is_nudge: false,
                encrypted: e2ee_on,
                hh,
                mm,
            },
            false,
        );
    }
    append_history_line(&channel, TransportScope::Lan, &nick, &clean);
    serial_println!(
        "[wmos] qq lan dm ip={}.{}.{}.{} len={}",
        dst_ip[0],
        dst_ip[1],
        dst_ip[2],
        dst_ip[3],
        clean.len()
    );
    Ok(())
}

/// Called from `net::handle_non_tcp_frame` whenever an inbound UDP packet hits port `19999`.
pub(crate) fn on_lan_udp_packet(src_ip: [u8; 4], _src_port: u16, payload: &[u8]) {
    let Ok(raw) = core::str::from_utf8(payload) else {
        return;
    };
    let trimmed = raw.trim();
    if !trimmed.starts_with("WMOSQQ|1|") {
        return;
    }
    let mut parts = trimmed.splitn(7, '|');
    let _magic = parts.next();
    let _ver = parts.next();
    let Some(kind) = parts.next() else { return };
    let Some(from_uin) = parts.next() else { return };
    let Some(from_nick) = parts.next() else { return };

    let local_ip = net::config().ip;
    let mut reply_pong: Option<String> = None;
    let mut log_line: Option<String> = None;
    let mut hist_entry: Option<(String, String, String)> = None;
    let (hh, mm, _) = now_hms();

    {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        if !st.initialized {
            return;
        }
        if from_uin == st.my_uin && src_ip == local_ip {
            return;
        }
        match kind {
            "BEACON" => {
                let status = parts.next().map(UserStatus::from_str).unwrap_or(UserStatus::Online);
                let is_new = upsert_peer_locked(
                    st,
                    from_uin,
                    from_nick,
                    status,
                    TransportScope::Lan,
                    Some(src_ip),
                );
                reply_pong = Some(format!(
                    "WMOSQQ|1|PONG|{}|{}|{}",
                    st.my_uin,
                    st.my_nick,
                    st.my_status.as_str()
                ));
                if is_new {
                    push_msg_locked(
                        st,
                        ChatMessage {
                            channel: String::from(ROOM_LAN_HALL),
                            from_nick: String::from("System"),
                            text: format!(
                                "LAN peer online: {} ({}.{}.{}.{})",
                                from_nick, src_ip[0], src_ip[1], src_ip[2], src_ip[3]
                            ),
                            scope: TransportScope::System,
                            is_self: false,
                            is_nudge: false,
                            encrypted: false,
                            hh,
                            mm,
                        },
                        false,
                    );
                }
                log_line = Some(format!(
                    "[wmos] qq lan peer uin={} nick={} ip={}.{}.{}.{}",
                    from_uin, from_nick, src_ip[0], src_ip[1], src_ip[2], src_ip[3]
                ));
            }
            "PONG" => {
                let status = parts.next().map(UserStatus::from_str).unwrap_or(UserStatus::Online);
                let is_new = upsert_peer_locked(
                    st,
                    from_uin,
                    from_nick,
                    status,
                    TransportScope::Lan,
                    Some(src_ip),
                );
                if is_new {
                    push_msg_locked(
                        st,
                        ChatMessage {
                            channel: String::from(ROOM_LAN_HALL),
                            from_nick: String::from("System"),
                            text: format!(
                                "Discovered LAN friend: {} ({}.{}.{}.{})",
                                from_nick, src_ip[0], src_ip[1], src_ip[2], src_ip[3]
                            ),
                            scope: TransportScope::System,
                            is_self: false,
                            is_nudge: false,
                            encrypted: false,
                            hh,
                            mm,
                        },
                        false,
                    );
                }
                log_line = Some(format!(
                    "[wmos] qq lan peer uin={} nick={} ip={}.{}.{}.{}",
                    from_uin, from_nick, src_ip[0], src_ip[1], src_ip[2], src_ip[3]
                ));
            }
            "GRP" => {
                let room = parts.next().unwrap_or(ROOM_LAN_HALL);
                let text = parts.next().unwrap_or("");
                upsert_peer_locked(
                    st,
                    from_uin,
                    from_nick,
                    UserStatus::Online,
                    TransportScope::Lan,
                    Some(src_ip),
                );
                if !text.is_empty() {
                    let (final_text, is_enc, dec_ok) =
                        match e2ee_try_decrypt(&st.e2ee_passphrase, room, text) {
                            Some(Ok(plain)) => (plain, true, true),
                            Some(Err(_)) => (String::from("[E2EE decrypt failed]"), false, false),
                            None => (String::from(text), false, false),
                        };
                    push_msg_locked(
                        st,
                        ChatMessage {
                            channel: String::from(room),
                            from_nick: String::from(from_nick),
                            text: final_text.clone(),
                            scope: TransportScope::Lan,
                            is_self: false,
                            is_nudge: false,
                            encrypted: is_enc,
                            hh,
                            mm,
                        },
                        true,
                    );
                    hist_entry = Some((String::from(room), String::from(from_nick), final_text));
                    log_line = Some(if dec_ok {
                        format!("[wmos] qq e2ee decrypt ok channel={} from={}", room, from_nick)
                    } else {
                        format!("[wmos] qq lan recv {}@{} ok", from_nick, room)
                    });
                }
            }
            "DM" => {
                let _target = parts.next().unwrap_or("");
                let text = parts.next().unwrap_or("");
                upsert_peer_locked(
                    st,
                    from_uin,
                    from_nick,
                    UserStatus::Online,
                    TransportScope::Lan,
                    Some(src_ip),
                );
                if !text.is_empty() {
                    let (final_text, is_enc, dec_ok) =
                        match e2ee_try_decrypt(&st.e2ee_passphrase, from_uin, text) {
                            Some(Ok(plain)) => (plain, true, true),
                            Some(Err(_)) => (String::from("[E2EE decrypt failed]"), false, false),
                            None => (String::from(text), false, false),
                        };
                    push_msg_locked(
                        st,
                        ChatMessage {
                            channel: String::from(from_uin),
                            from_nick: String::from(from_nick),
                            text: final_text.clone(),
                            scope: TransportScope::Lan,
                            is_self: false,
                            is_nudge: false,
                            encrypted: is_enc,
                            hh,
                            mm,
                        },
                        true,
                    );
                    st.pending_toast = Some((
                        format!("QQ LAN - {}", from_nick),
                        final_text.clone(),
                    ));
                    hist_entry = Some((String::from(from_uin), String::from(from_nick), final_text));
                    log_line = Some(if dec_ok {
                        format!("[wmos] qq e2ee decrypt ok channel={} from={}", from_uin, from_nick)
                    } else {
                        format!("[wmos] qq lan dm recv {} ok", from_nick)
                    });
                }
            }
            "NUDGE" => {
                let target = parts.next().unwrap_or(ROOM_LAN_HALL);
                let ch = if target.starts_with('#') { target } else { from_uin };
                push_msg_locked(
                    st,
                    ChatMessage {
                        channel: String::from(ch),
                        from_nick: String::from(from_nick),
                        text: format!("{} sent a QQ window nudge!", from_nick),
                        scope: TransportScope::Lan,
                        is_self: false,
                        is_nudge: true,
                        encrypted: false,
                        hh,
                        mm,
                    },
                    true,
                );
                st.pending_toast = Some((
                    String::from("QQ Nudge!"),
                    format!("{} nudged you", from_nick),
                ));
            }
            _ => {}
        }
    }

    if let Some(pong) = reply_pong {
        let _ = net::send_udp(src_ip, LAN_UDP_PORT, LAN_UDP_PORT, pong.as_bytes());
    }
    if let Some((ch, nick, txt)) = hist_entry {
        append_history_line(&ch, TransportScope::Lan, &nick, &txt);
    }
    if let Some(l) = log_line {
        serial_println!("{}", l);
    }
}

/// Connects to a WAN QQ relay server over persistent TCP (`host` may be a domain name or IPv4).
pub fn wan_connect(host_raw: &str, port: u16) -> Result<(String, [u8; 4], u64), &'static str> {
    if !net::is_up() {
        return Err("Network interface is down");
    }
    let dst_port = if port == 0 { DEFAULT_WAN_PORT } else { port };
    let (clean_host, dst_ip, _) = net::resolve_host(host_raw)?;
    let dst_mac = net::resolve_next_hop_mac(dst_ip)?;

    wan_disconnect();

    let local_port = 42000 + (NEXT_WAN_PORT.fetch_add(1, Ordering::Relaxed) % 6900);
    let isn = NEXT_ISN
        .fetch_add(0x0103_0007, Ordering::Relaxed)
        .wrapping_add((pit::ticks() as u32).wrapping_mul(131));
    let start_tick = pit::ticks();

    let (my_uin, my_nick, my_status) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        st.wan_host = clean_host.clone();
        st.wan_port = dst_port;
        st.wan_server_name.clear();
        st.wan = WanTcpConn {
            state: WanState::Connecting,
            local_port,
            peer_ip: dst_ip,
            peer_mac: dst_mac,
            peer_port: dst_port,
            snd_nxt: isn.wrapping_add(1),
            rcv_nxt: 0,
            rx_line_buf: Vec::new(),
            connect_tick: start_tick,
            rtt_ms: 0,
            last_ping_tick: start_tick,
        };
        (st.my_uin.clone(), st.my_nick.clone(), st.my_status)
    };

    WAN_LOCAL_PORT.store(local_port, Ordering::Release);
    send_tcp_seg_raw(local_port, dst_ip, dst_mac, dst_port, TCP_SYN, isn, 0, &[])?;

    let mut retried = false;
    loop {
        net::poll();
        let state = {
            let mut guard = LockGuard::acquire(&CHAT);
            guard.get_mut().wan.state
        };
        match state {
            WanState::Connected => break,
            WanState::Disconnected => {
                WAN_LOCAL_PORT.store(0, Ordering::Release);
                return Err("WAN chat server refused connection");
            }
            WanState::Connecting => {}
        }
        let elapsed = pit::ticks().wrapping_sub(start_tick);
        if elapsed >= 200 {
            WAN_LOCAL_PORT.store(0, Ordering::Release);
            let mut guard = LockGuard::acquire(&CHAT);
            guard.get_mut().wan.state = WanState::Disconnected;
            return Err("WAN chat TCP connect timed out");
        }
        if !retried && elapsed >= 100 {
            retried = true;
            let _ = send_tcp_seg_raw(local_port, dst_ip, dst_mac, dst_port, TCP_SYN, isn, 0, &[]);
        }
        net::wait_step();
    }

    let rtt_ms = {
        let mut guard = LockGuard::acquire(&CHAT);
        guard.get_mut().wan.rtt_ms
    };
    save_config_unlocked(&my_nick, &clean_host, dst_port, my_status);

    // Send initial login + join world hall + roster sync in one atomic TCP segment
    let handshake = format!(
        "HELLO {} {} {}\r\nJOIN {}\r\nWHO\r\n",
        my_uin,
        my_nick,
        my_status.as_str(),
        ROOM_WAN_WORLD
    );
    wan_send_raw(handshake.as_bytes())?;

    // Drain initial WELCOME/USER response briefly so CLI/UI immediately displays buddies
    let wait_start = pit::ticks();
    while pit::ticks().wrapping_sub(wait_start) < 25 {
        net::poll();
        let has_welcome = {
            let mut guard = LockGuard::acquire(&CHAT);
            !guard.get_mut().wan_server_name.is_empty()
        };
        if has_welcome {
            break;
        }
        net::wait_step();
    }

    serial_println!(
        "[wmos] qq wan connected {}:{} ip={}.{}.{}.{} rtt={}ms",
        clean_host,
        dst_port,
        dst_ip[0],
        dst_ip[1],
        dst_ip[2],
        dst_ip[3],
        rtt_ms
    );
    DIRTY.store(true, Ordering::Release);
    Ok((clean_host, dst_ip, rtt_ms))
}

fn wan_send_raw(data: &[u8]) -> Result<(), &'static str> {
    let mut offset = 0usize;
    while offset < data.len() {
        let chunk_len = (data.len() - offset).min(1024);
        let chunk = &data[offset..offset + chunk_len];
        let seg_params = {
            let mut guard = LockGuard::acquire(&CHAT);
            let st = guard.get_mut();
            if st.wan.state != WanState::Connected {
                return Err("WAN chat not connected");
            }
            let seq = st.wan.snd_nxt;
            st.wan.snd_nxt = st.wan.snd_nxt.wrapping_add(chunk_len as u32);
            (
                st.wan.local_port,
                st.wan.peer_ip,
                st.wan.peer_mac,
                st.wan.peer_port,
                seq,
                st.wan.rcv_nxt,
            )
        };
        send_tcp_seg_raw(
            seg_params.0,
            seg_params.1,
            seg_params.2,
            seg_params.3,
            TCP_PSH | TCP_ACK,
            seg_params.4,
            seg_params.5,
            chunk,
        )?;
        offset += chunk_len;
    }
    Ok(())
}

fn wan_send_line(line: &str) -> Result<(), &'static str> {
    let payload = format!("{}\r\n", line);
    wan_send_raw(payload.as_bytes())
}

/// Gracefully closes any active WAN TCP chat connection.
pub fn wan_disconnect() {
    let fin_params = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        if st.wan.state == WanState::Disconnected {
            None
        } else {
            let params = (
                st.wan.local_port,
                st.wan.peer_ip,
                st.wan.peer_mac,
                st.wan.peer_port,
                st.wan.snd_nxt,
                st.wan.rcv_nxt,
                st.wan.state == WanState::Connected,
            );
            st.wan.state = WanState::Disconnected;
            st.wan.rx_line_buf.clear();
            st.wan_server_name.clear();
            st.peers.retain(|p| p.scope == TransportScope::Lan);
            Some(params)
        }
    };
    WAN_LOCAL_PORT.store(0, Ordering::Release);
    if let Some((lp, pip, pmac, pp, seq, ack, was_conn)) = fin_params {
        if was_conn {
            let quit = b"QUIT\r\n";
            let _ = send_tcp_seg_raw(lp, pip, pmac, pp, TCP_PSH | TCP_ACK, seq, ack, quit);
            let _ = send_tcp_seg_raw(
                lp,
                pip,
                pmac,
                pp,
                TCP_FIN | TCP_ACK,
                seq.wrapping_add(quit.len() as u32),
                ack,
                &[],
            );
            serial_println!("[wmos] qq wan disconnected");
        }
        DIRTY.store(true, Ordering::Release);
    }
}

/// Sends a WAN message to a room (`#world`) or a WAN friend's UIN.
pub fn wan_send_message(target: &str, text: &str) -> Result<(), &'static str> {
    let clean_target = sanitize_field(target, 32);
    let clean_text = sanitize_field(text, 240);
    if clean_target.is_empty() || clean_text.is_empty() {
        return Err("Target or message is empty");
    }
    let (nick, e2ee_on, e2ee_pass) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        (st.my_nick.clone(), st.e2ee_enabled, st.e2ee_passphrase.clone())
    };
    let wire_text = if e2ee_on {
        e2ee_encrypt(&e2ee_pass, &clean_target, &clean_text)
    } else {
        clean_text.clone()
    };
    wan_send_line(&format!("MSG {} {}", clean_target, wire_text))?;

    let (hh, mm, _) = now_hms();
    {
        let mut guard = LockGuard::acquire(&CHAT);
        push_msg_locked(
            guard.get_mut(),
            ChatMessage {
                channel: clean_target.clone(),
                from_nick: nick.clone(),
                text: clean_text.clone(),
                scope: TransportScope::Wan,
                is_self: true,
                is_nudge: false,
                encrypted: e2ee_on,
                hh,
                mm,
            },
            false,
        );
    }
    append_history_line(&clean_target, TransportScope::Wan, &nick, &clean_text);
    serial_println!(
        "[wmos] qq wan send target={} len={} e2ee={}",
        clean_target,
        clean_text.len(),
        e2ee_on
    );
    Ok(())
}

/// Sends a message to whichever channel (`#lan-hall`, `#world`, or peer UIN) is currently selected.
pub fn send_to_channel(channel: &str, text: &str) -> Result<(), &'static str> {
    if channel == ROOM_LAN_HALL {
        return lan_send_group(text);
    }
    if channel.starts_with('#') {
        return wan_send_message(channel, text);
    }
    let peer_route = {
        let mut guard = LockGuard::acquire(&CHAT);
        guard
            .get_mut()
            .peers
            .iter()
            .find(|p| p.uin == channel)
            .map(|p| (p.scope, p.lan_ip))
    };
    match peer_route {
        Some((TransportScope::Lan, Some(ip))) => lan_send_dm(ip, Some(channel), text),
        _ => wan_send_message(channel, text),
    }
}

/// Sends a classic QQ window nudge (`震动`) to the active channel.
pub fn send_nudge(channel: &str) -> Result<(), &'static str> {
    let (uin, nick, peer_lan_ip) = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        let ip = st
            .peers
            .iter()
            .find(|p| p.uin == channel && p.scope == TransportScope::Lan)
            .and_then(|p| p.lan_ip);
        (st.my_uin.clone(), st.my_nick.clone(), ip)
    };
    let scope = if channel == ROOM_LAN_HALL {
        let pkt = format!("WMOSQQ|1|NUDGE|{}|{}|{}", uin, nick, ROOM_LAN_HALL);
        send_lan_packet_fanout(pkt.as_bytes())?;
        TransportScope::Lan
    } else if let Some(ip) = peer_lan_ip {
        let pkt = format!("WMOSQQ|1|NUDGE|{}|{}|{}", uin, nick, channel);
        net::send_udp(ip, LAN_UDP_PORT, LAN_UDP_PORT, pkt.as_bytes())?;
        TransportScope::Lan
    } else {
        wan_send_line(&format!("NUDGE {}", channel))?;
        TransportScope::Wan
    };
    let (hh, mm, _) = now_hms();
    {
        let mut guard = LockGuard::acquire(&CHAT);
        push_msg_locked(
            guard.get_mut(),
            ChatMessage {
                channel: String::from(channel),
                from_nick: nick,
                text: String::from("You sent a QQ window nudge!"),
                scope,
                is_self: true,
                is_nudge: true,
                encrypted: false,
                hh,
                mm,
            },
            false,
        );
    }
    Ok(())
}

/// Periodic keepalive invoked from `DesktopState::handle_tick` (~every 20 seconds when WAN is up).
pub fn tick_keepalive(ticks: u64) {
    let should_ping = {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        if st.wan.state == WanState::Connected && ticks.wrapping_sub(st.wan.last_ping_tick) >= 2000 {
            st.wan.last_ping_tick = ticks;
            true
        } else {
            false
        }
    };
    if should_ping {
        let _ = wan_send_line("PING");
    }
}

fn process_wan_line_locked(
    st: &mut ChatState,
    line: &str,
    logs: &mut Vec<String>,
    hist: &mut Vec<(String, String, String)>,
) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let (hh, mm, _) = now_hms();
    if let Some(rest) = trimmed.strip_prefix("WELCOME ") {
        let mut sp = rest.splitn(2, ' ');
        let srv_name = sp.next().unwrap_or("WMOS-Relay");
        let count_s = sp.next().unwrap_or("1");
        st.wan_server_name = String::from(srv_name);
        push_msg_locked(
            st,
            ChatMessage {
                channel: String::from(ROOM_WAN_WORLD),
                from_nick: String::from("System"),
                text: format!("Connected to WAN {} ({} online)", srv_name, count_s),
                scope: TransportScope::System,
                is_self: false,
                is_nudge: false,
                encrypted: false,
                hh,
                mm,
            },
            false,
        );
        logs.push(format!("[wmos] qq wan welcome {}", srv_name));
    } else if let Some(rest) = trimmed.strip_prefix("USER ") {
        let mut sp = rest.split_whitespace();
        if let (Some(uin), Some(nick)) = (sp.next(), sp.next()) {
            let status = sp.next().map(UserStatus::from_str).unwrap_or(UserStatus::Online);
            upsert_peer_locked(st, uin, nick, status, TransportScope::Wan, None);
        }
    } else if let Some(rest) = trimmed.strip_prefix("LEFT ") {
        let uin = rest.trim();
        st.peers.retain(|p| !(p.uin == uin && p.scope == TransportScope::Wan));
        DIRTY.store(true, Ordering::Release);
    } else if let Some(rest) = trimmed.strip_prefix("MSG ") {
        let mut sp = rest.splitn(4, ' ');
        if let (Some(from_uin), Some(from_nick), Some(target), Some(text)) =
            (sp.next(), sp.next(), sp.next(), sp.next())
        {
            if from_uin == st.my_uin {
                return;
            }
            upsert_peer_locked(st, from_uin, from_nick, UserStatus::Online, TransportScope::Wan, None);
            let channel = if target.starts_with('#') {
                String::from(target)
            } else {
                String::from(from_uin)
            };
            let (final_text, is_enc, dec_log) =
                match e2ee_try_decrypt(&st.e2ee_passphrase, &channel, text) {
                    Some(Ok(plain)) => (
                        plain.clone(),
                        true,
                        Some(format!("[wmos] qq e2ee decrypt ok channel={} text={}", channel, plain)),
                    ),
                    Some(Err(_)) => (
                        String::from("[E2EE decrypt failed]"),
                        false,
                        Some(format!("[wmos] qq e2ee decrypt failed channel={}", channel)),
                    ),
                    None => (String::from(text), false, None),
                };
            push_msg_locked(
                st,
                ChatMessage {
                    channel: channel.clone(),
                    from_nick: String::from(from_nick),
                    text: final_text.clone(),
                    scope: TransportScope::Wan,
                    is_self: false,
                    is_nudge: false,
                    encrypted: is_enc,
                    hh,
                    mm,
                },
                true,
            );
            hist.push((channel.clone(), String::from(from_nick), final_text));
            if let Some(dl) = dec_log {
                logs.push(dl);
            }
            logs.push(format!("[wmos] qq wan recv {}@{} ok", from_nick, channel));
        }
    } else if let Some(rest) = trimmed.strip_prefix("NUDGE ") {
        let mut sp = rest.splitn(3, ' ');
        if let (Some(from_uin), Some(from_nick), Some(target)) = (sp.next(), sp.next(), sp.next()) {
            if from_uin == st.my_uin {
                return;
            }
            let ch = if target.starts_with('#') { target } else { from_uin };
            push_msg_locked(
                st,
                ChatMessage {
                    channel: String::from(ch),
                    from_nick: String::from(from_nick),
                    text: format!("{} sent a QQ window nudge!", from_nick),
                    scope: TransportScope::Wan,
                    is_self: false,
                    is_nudge: true,
                    encrypted: false,
                    hh,
                    mm,
                },
                true,
            );
            st.pending_toast = Some((
                String::from("QQ WAN Nudge!"),
                format!("{} nudged you", from_nick),
            ));
        }
    } else if let Some(rest) = trimmed.strip_prefix("SYS ") {
        push_msg_locked(
            st,
            ChatMessage {
                channel: String::from(ROOM_WAN_WORLD),
                from_nick: String::from("System"),
                text: String::from(rest),
                scope: TransportScope::System,
                is_self: false,
                is_nudge: false,
                encrypted: false,
                hh,
                mm,
            },
            false,
        );
    }
}

/// Called from `net::handle_non_tcp_frame` whenever an inbound TCP segment targets our WAN socket.
pub(crate) fn on_wan_tcp_packet(src_ip: [u8; 4], src_mac: [u8; 6], tcp: &[u8]) {
    if tcp.len() < 20 {
        return;
    }
    let src_port = u16::from_be_bytes([tcp[0], tcp[1]]);
    let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
    let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
    let ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
    let data_off = ((tcp[12] >> 4) as usize) * 4;
    let flags = tcp[13];
    if data_off < 20 || data_off > tcp.len() {
        return;
    }
    let payload = &tcp[data_off..];

    let mut out_seg: Option<(u16, [u8; 4], [u8; 6], u16, u8, u32, u32)> = None;
    let mut logs: Vec<String> = Vec::new();
    let mut hist: Vec<(String, String, String)> = Vec::new();

    {
        let mut guard = LockGuard::acquire(&CHAT);
        let st = guard.get_mut();
        if st.wan.state == WanState::Disconnected
            || st.wan.local_port != dst_port
            || st.wan.peer_ip != src_ip
            || st.wan.peer_port != src_port
        {
            return;
        }
        st.wan.peer_mac = src_mac;

        if (flags & TCP_RST) != 0 {
            st.wan.state = WanState::Disconnected;
            WAN_LOCAL_PORT.store(0, Ordering::Release);
            DIRTY.store(true, Ordering::Release);
            return;
        }

        if st.wan.state == WanState::Connecting {
            if (flags & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK) && ack == st.wan.snd_nxt {
                st.wan.rcv_nxt = seq.wrapping_add(1);
                let elapsed = pit::ticks().wrapping_sub(st.wan.connect_tick);
                st.wan.rtt_ms = (elapsed.max(1) * 1000) / pit::HZ;
                st.wan.state = WanState::Connected;
                st.wan.last_ping_tick = pit::ticks();
                out_seg = Some((
                    st.wan.local_port,
                    st.wan.peer_ip,
                    st.wan.peer_mac,
                    st.wan.peer_port,
                    TCP_ACK,
                    st.wan.snd_nxt,
                    st.wan.rcv_nxt,
                ));
                DIRTY.store(true, Ordering::Release);
            }
            // Drop lock before sending ACK below
        } else if st.wan.state == WanState::Connected {
            let mut need_ack = false;
            if !payload.is_empty() && seq == st.wan.rcv_nxt {
                st.wan.rcv_nxt = st.wan.rcv_nxt.wrapping_add(payload.len() as u32);
                if st.wan.rx_line_buf.len() + payload.len() <= 8192 {
                    st.wan.rx_line_buf.extend_from_slice(payload);
                }
                need_ack = true;

                while let Some(pos) = st.wan.rx_line_buf.iter().position(|&b| b == b'\n') {
                    let raw_line: Vec<u8> = st.wan.rx_line_buf.drain(..=pos).collect();
                    if let Ok(text_line) = core::str::from_utf8(&raw_line) {
                        process_wan_line_locked(st, text_line, &mut logs, &mut hist);
                    }
                }
            }
            if (flags & TCP_FIN) != 0 {
                st.wan.rcv_nxt = st.wan.rcv_nxt.wrapping_add(1);
                let fin_seq = st.wan.snd_nxt;
                st.wan.snd_nxt = st.wan.snd_nxt.wrapping_add(1);
                st.wan.state = WanState::Disconnected;
                WAN_LOCAL_PORT.store(0, Ordering::Release);
                out_seg = Some((
                    st.wan.local_port,
                    st.wan.peer_ip,
                    st.wan.peer_mac,
                    st.wan.peer_port,
                    TCP_FIN | TCP_ACK,
                    fin_seq,
                    st.wan.rcv_nxt,
                ));
                DIRTY.store(true, Ordering::Release);
            } else if need_ack {
                out_seg = Some((
                    st.wan.local_port,
                    st.wan.peer_ip,
                    st.wan.peer_mac,
                    st.wan.peer_port,
                    TCP_ACK,
                    st.wan.snd_nxt,
                    st.wan.rcv_nxt,
                ));
            }
        }
    }

    if let Some((lp, pip, pmac, pp, fl, sq, ak)) = out_seg {
        let _ = send_tcp_seg_raw(lp, pip, pmac, pp, fl, sq, ak, &[]);
    }
    for (ch, nick, txt) in hist {
        append_history_line(&ch, TransportScope::Wan, &nick, &txt);
    }
    for l in logs {
        serial_println!("{}", l);
    }
}
