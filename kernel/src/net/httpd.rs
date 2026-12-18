use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::arch::{cpu, pit};
use crate::crypto::{ed25519, hmac, sha256};
use crate::fs;
use crate::license;
use crate::net;
use crate::sandbox;
use crate::serial_println;
use crate::task;

/// TCP listening port for the embedded Appliance & AI Agent HTTP/1.1 API server.
pub const HTTP_PORT: u16 = 8080;

const IP_PROTO_TCP: u8 = 6;
const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;
const MAX_CONNS: usize = 8;

#[derive(Clone)]
struct HttpConn {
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

impl HttpConn {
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

struct HttpdLock {
    locked: AtomicBool,
    conns: UnsafeCell<Vec<HttpConn>>,
    auth_secret: UnsafeCell<Option<String>>,
}

unsafe impl Sync for HttpdLock {}

static HTTPD: HttpdLock = HttpdLock {
    locked: AtomicBool::new(false),
    conns: UnsafeCell::new(Vec::new()),
    auth_secret: UnsafeCell::new(None),
};

static REQUEST_COUNT: AtomicU64 = AtomicU64::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);
static AUTH_REQUIRED: AtomicBool = AtomicBool::new(false);
const DEFAULT_AUTH_SECRET: &str = "wmos-zero-trust-token";

struct IrqGuard<'a> {
    lock: &'a HttpdLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a HttpdLock) -> Self {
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
    fn conns_mut(&mut self) -> &mut Vec<HttpConn> {
        unsafe { &mut *self.lock.conns.get() }
    }

    #[inline]
    fn secret_mut(&mut self) -> &mut Option<String> {
        unsafe { &mut *self.lock.auth_secret.get() }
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

fn send_tcp_seg(
    peer_ip: [u8; 4],
    peer_mac: [u8; 6],
    peer_port: u16,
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
    buf[0..2].copy_from_slice(&HTTP_PORT.to_be_bytes());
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

    let _ = net::send_ipv4_packet(peer_mac, peer_ip, IP_PROTO_TCP, &buf[..tcp_len]);
}

/// Initializes the embedded HTTP/1.1 server connection table in standby (personal mode).
pub fn init() {
    let mut guard = IrqGuard::acquire(&HTTPD);
    let conns = guard.conns_mut();
    conns.clear();
    for _ in 0..MAX_CONNS {
        conns.push(HttpConn::empty());
    }
    REQUEST_COUNT.store(0, Ordering::Release);
    ENABLED.store(false, Ordering::Release);
}

/// Returns `true` when the optional HTTP/1.1 backend server on [`HTTP_PORT`] is enabled.
#[inline]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

/// Enables or disables the optional HTTP/1.1 server on [`HTTP_PORT`].
pub fn set_enabled(on: bool) {
    let prev = ENABLED.swap(on, Ordering::AcqRel);
    if !on {
        let mut guard = IrqGuard::acquire(&HTTPD);
        for conn in guard.conns_mut().iter_mut() {
            *conn = HttpConn::empty();
        }
        if prev {
            serial_println!("[wmos] httpd stopped");
        }
    } else if !prev {
        serial_println!("[wmos] httpd started port={}", HTTP_PORT);
    }
}

/// Returns total HTTP requests handled since initialization.
#[inline]
pub fn request_count() -> u64 {
    REQUEST_COUNT.load(Ordering::Acquire)
}

/// Enables or disables Zero-Trust HMAC-SHA256 `X-WMOS-Auth` enforcement on `:8080` API routes.
pub fn set_auth_required(on: bool) {
    AUTH_REQUIRED.store(on, Ordering::Release);
    serial_println!("[wmos] httpd auth={}", if on { "on" } else { "off" });
}

/// Returns `true` when Zero-Trust HMAC-SHA256 authentication is enforced on `:8080` APIs.
#[inline]
pub fn is_auth_required() -> bool {
    AUTH_REQUIRED.load(Ordering::Acquire)
}

/// Sets the shared HMAC-SHA256 secret token used to verify `X-WMOS-Auth` signatures.
pub fn set_auth_token(secret: &str) -> Result<String, &'static str> {
    let clean = secret.trim();
    if clean.len() < 8 || clean.len() > 128 {
        return Err("Token length must be 8..128 characters");
    }
    {
        let mut guard = IrqGuard::acquire(&HTTPD);
        *guard.secret_mut() = Some(String::from(clean));
    }
    let fp = sha256::hex(clean.as_bytes());
    serial_println!("[wmos] httpd token set fp={}", &fp[..16]);
    Ok(String::from(&fp[..16]))
}

/// Returns a short SHA-256 fingerprint of the active HMAC-SHA256 control-plane token.
pub fn auth_token_fp() -> String {
    let secret = current_auth_secret();
    let fp = sha256::hex(secret.as_bytes());
    String::from(&fp[..16])
}

fn current_auth_secret() -> String {
    let mut guard = IrqGuard::acquire(&HTTPD);
    if let Some(ref s) = *guard.secret_mut() {
        s.clone()
    } else {
        String::from(DEFAULT_AUTH_SECRET)
    }
}

fn verify_hmac_auth(method: &str, path: &str, body: &str, auth_header: &str) -> bool {
    let trimmed = auth_header.trim();
    let Some(hex_sig) = trimmed
        .strip_prefix("hmac-sha256=")
        .or_else(|| trimmed.strip_prefix("HMAC-SHA256="))
    else {
        return false;
    };
    let Some(provided) = ed25519::parse_hex::<32>(hex_sig) else {
        return false;
    };
    let secret = current_auth_secret();
    let canonical = format!("{} {}\n{}", method, path, body);
    let expected = hmac::hmac_sha256(secret.as_bytes(), canonical.as_bytes());
    hmac::ct_eq(&provided, &expected)
}

struct PendingRequest {
    slot_idx: usize,
    peer_ip: [u8; 4],
    peer_mac: [u8; 6],
    peer_port: u16,
    snd_nxt: u32,
    rcv_nxt: u32,
    method: String,
    path: String,
    caps_header: String,
    auth_header: String,
    body: String,
}

fn try_extract_request(buf: &[u8]) -> Option<(String, String, String, String, String)> {
    let hdr_end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let hdr_text = String::from_utf8_lossy(&buf[..hdr_end]);
    let mut lines = hdr_text.split("\r\n");
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = String::from(parts.next()?);
    let raw_path = parts.next()?;
    let path = String::from(raw_path.split('?').next().unwrap_or(raw_path));

    let mut content_len = 0usize;
    let mut caps_header = String::new();
    let mut auth_header = String::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            if key.eq_ignore_ascii_case("Content-Length") {
                if let Ok(n) = v.trim().parse::<usize>() {
                    content_len = n;
                }
            } else if key.eq_ignore_ascii_case("X-Sandbox-Caps") {
                caps_header = String::from(v.trim());
            } else if key.eq_ignore_ascii_case("X-WMOS-Auth") {
                auth_header = String::from(v.trim());
            }
        }
    }

    let body_start = hdr_end + 4;
    if buf.len() < body_start + content_len {
        return None;
    }

    let body = String::from_utf8_lossy(&buf[body_start..body_start + content_len]).into_owned();
    Some((method, path, caps_header, auth_header, body))
}

fn build_dashboard_html() -> String {
    let lic = license::info();
    let cfg = net::config();
    let wdt = task::wdt_stats();
    let snaps = sandbox::snap_list().len();
    let audits = sandbox::audit_log().len();

    format!(
        "<!DOCTYPE html><html><head><title>WMOS v28.0.0</title></head>\
        <body style=\"font-family:monospace;background:#0f172a;color:#e2e8f0;padding:24px\">\
        <h1>WMOS v28.0.0 Apple Unified Multi-Device, Bare-Metal PC &amp; Zero-Trust Appliance</h1>\
        <p>HW ID: {} | Tier: {} | Mode: {} | Zero-Trust Auth: {}</p>\
        <p>IP: {}.{}.{}.{} | WDT: {} ({} kicks)</p>\
        <p>Snapshots: {} | Audit Entries: {} | HTTP Requests: {}</p>\
        <ul><li>GET /api/status</li><li>GET /api/files</li><li>GET /api/audit</li><li>POST /api/agent (X-Sandbox-Caps + X-WMOS-Auth)</li></ul>\
        </body></html>\n",
        lic.hw_id,
        lic.tier.as_str(),
        lic.mode.as_str(),
        if is_auth_required() { "REQUIRED" } else { "OFF" },
        cfg.ip[0],
        cfg.ip[1],
        cfg.ip[2],
        cfg.ip[3],
        if wdt.healthy { "HEALTHY" } else { "STALE" },
        wdt.kicks,
        snaps,
        audits,
        request_count()
    )
}

fn build_http_response(
    method: &str,
    path: &str,
    caps_header: &str,
    auth_header: &str,
    body: &str,
) -> Vec<u8> {
    let protected = matches!(
        (method, path),
        ("POST", "/api/agent") | ("GET", "/api/files") | ("GET", "/api/audit")
    );
    if is_auth_required() && protected {
        if !verify_hmac_auth(method, path, body, auth_header) {
            serial_println!("[wmos] httpd auth deny method={} path={}", method, path);
            let resp_body =
                String::from("{\"ok\":false,\"error\":\"unauthorized: invalid X-WMOS-Auth HMAC-SHA256 signature\"}");
            let hdr = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                resp_body.len()
            );
            let mut out = Vec::with_capacity(hdr.len() + resp_body.len());
            out.extend_from_slice(hdr.as_bytes());
            out.extend_from_slice(resp_body.as_bytes());
            return out;
        }
        serial_println!("[wmos] httpd auth allow method={} path={}", method, path);
    }

    let (status, content_type, resp_body) = match (method, path) {
        ("GET", "/") => ("200 OK", "text/html; charset=utf-8", build_dashboard_html()),
        ("GET", "/api/status") => {
            let lic = license::info();
            let cfg = net::config();
            let wdt = task::wdt_stats();
            let snaps = sandbox::snap_list().len();
            let audits = sandbox::audit_log().len();
            let files = fs::list().len();
            let json = format!(
                "{{\"ok\":true,\"version\":\"v28.0.0\",\"hw_id\":\"{}\",\"tier\":\"{}\",\"mode\":\"{}\",\"auth_required\":{},\"ip\":\"{}.{}.{}.{}\",\"wdt_healthy\":{},\"wdt_kicks\":{},\"snaps\":{},\"audit\":{},\"ramfs_files\":{},\"http_requests\":{}}}",
                sandbox::json_escape(&lic.hw_id),
                lic.tier.as_str(),
                lic.mode.as_str(),
                is_auth_required(),
                cfg.ip[0],
                cfg.ip[1],
                cfg.ip[2],
                cfg.ip[3],
                wdt.healthy,
                wdt.kicks,
                snaps,
                audits,
                files,
                request_count()
            );
            ("200 OK", "application/json", json)
        }
        ("GET", "/api/files") => {
            let files = fs::list();
            let mut json = String::from("{\"ok\":true,\"files\":[");
            for (idx, f) in files.iter().enumerate() {
                if idx > 0 {
                    json.push(',');
                }
                json.push_str(&format!(
                    "{{\"name\":\"{}\",\"size\":{}}}",
                    sandbox::json_escape(&f.name),
                    f.size
                ));
            }
            json.push_str("]}");
            ("200 OK", "application/json", json)
        }
        ("GET", "/api/audit") => {
            let entries = sandbox::audit_log();
            let mut json = String::from("{\"ok\":true,\"entries\":[");
            for (idx, e) in entries.iter().enumerate() {
                if idx > 0 {
                    json.push(',');
                }
                json.push_str(&format!(
                    "{{\"seq\":{},\"uptime\":{},\"caps\":{},\"op\":\"{}\",\"allowed\":{},\"detail\":\"{}\"}}",
                    e.seq,
                    e.uptime_secs,
                    e.caps,
                    sandbox::json_escape(&e.op),
                    e.allowed,
                    sandbox::json_escape(&e.detail)
                ));
            }
            json.push_str("]}");
            ("200 OK", "application/json", json)
        }
        ("POST", "/api/agent") => {
            let caps = sandbox::parse_caps(caps_header);
            let json = sandbox::handle_agent_json(caps, body);
            ("200 OK", "application/json", json)
        }
        _ => (
            "404 Not Found",
            "application/json",
            String::from("{\"ok\":false,\"error\":\"not found\"}"),
        ),
    };

    let hdr = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        resp_body.len()
    );
    let mut out = Vec::with_capacity(hdr.len() + resp_body.len());
    out.extend_from_slice(hdr.as_bytes());
    out.extend_from_slice(resp_body.as_bytes());
    out
}

/// Processes an incoming TCP segment destined for [`HTTP_PORT`].
pub fn on_tcp_packet(src_ip: [u8; 4], src_mac: [u8; 6], tcp_bytes: &[u8]) {
    if !is_enabled() || tcp_bytes.len() < 20 {
        return;
    }

    let peer_port = u16::from_be_bytes([tcp_bytes[0], tcp_bytes[1]]);
    let dst_port = u16::from_be_bytes([tcp_bytes[2], tcp_bytes[3]]);
    if dst_port != HTTP_PORT {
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

    let pending: Option<PendingRequest> = {
        let mut guard = IrqGuard::acquire(&HTTPD);
        let conns = guard.conns_mut();
        if conns.is_empty() {
            return;
        }

        if (flags & TCP_SYN) != 0 && (flags & TCP_ACK) == 0 {
            let slot_idx = conns
                .iter()
                .position(|c| c.active && c.peer_ip == src_ip && c.peer_port == peer_port)
                .or_else(|| conns.iter().position(|c| !c.active))
                .or_else(|| conns.iter().position(|c| c.fin_sent))
                .unwrap_or(0);

            let isn = ((pit::ticks() as u32).wrapping_mul(1_103_515_245)) ^ 0x8080_1234;
            let rcv_nxt = seg_seq.wrapping_add(1);
            conns[slot_idx] = HttpConn {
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
            send_tcp_seg(
                src_ip,
                src_mac,
                peer_port,
                TCP_SYN | TCP_ACK,
                isn,
                rcv_nxt,
                &[],
            );
            return;
        }

        let Some(slot_idx) = conns
            .iter()
            .position(|c| c.active && c.peer_ip == src_ip && c.peer_port == peer_port)
        else {
            if (flags & TCP_RST) == 0 {
                let ack = seg_seq.wrapping_add(payload.len() as u32);
                send_tcp_seg(src_ip, src_mac, peer_port, TCP_RST, seg_ack, ack, &[]);
            }
            return;
        };

        if (flags & TCP_RST) != 0 {
            conns[slot_idx].active = false;
            return;
        }

        let conn = &mut conns[slot_idx];
        conn.peer_mac = src_mac;

        if !payload.is_empty() {
            if seg_seq == conn.rcv_nxt {
                if conn.rx_buf.len() + payload.len() <= 8192 {
                    conn.rx_buf.extend_from_slice(payload);
                }
                conn.rcv_nxt = conn.rcv_nxt.wrapping_add(payload.len() as u32);
            }
            send_tcp_seg(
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
            send_tcp_seg(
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
            }
        }

        if !conn.responded {
            if let Some((method, path, caps_header, auth_header, body)) =
                try_extract_request(&conn.rx_buf)
            {
                conn.responded = true;
                Some(PendingRequest {
                    slot_idx,
                    peer_ip: conn.peer_ip,
                    peer_mac: conn.peer_mac,
                    peer_port: conn.peer_port,
                    snd_nxt: conn.snd_nxt,
                    rcv_nxt: conn.rcv_nxt,
                    method,
                    path,
                    caps_header,
                    auth_header,
                    body,
                })
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(req) = pending {
        REQUEST_COUNT.fetch_add(1, Ordering::Relaxed);
        let resp_bytes = build_http_response(
            &req.method,
            &req.path,
            &req.caps_header,
            &req.auth_header,
            &req.body,
        );

        let mut seq = req.snd_nxt;
        for chunk in resp_bytes.chunks(1024) {
            send_tcp_seg(
                req.peer_ip,
                req.peer_mac,
                req.peer_port,
                TCP_PSH | TCP_ACK,
                seq,
                req.rcv_nxt,
                chunk,
            );
            seq = seq.wrapping_add(chunk.len() as u32);
        }

        send_tcp_seg(
            req.peer_ip,
            req.peer_mac,
            req.peer_port,
            TCP_FIN | TCP_ACK,
            seq,
            req.rcv_nxt,
            &[],
        );
        seq = seq.wrapping_add(1);

        let mut guard = IrqGuard::acquire(&HTTPD);
        let conns = guard.conns_mut();
        if let Some(c) = conns.get_mut(req.slot_idx) {
            if c.peer_ip == req.peer_ip && c.peer_port == req.peer_port {
                c.snd_nxt = seq;
                c.fin_sent = true;
            }
        }
    }
}
