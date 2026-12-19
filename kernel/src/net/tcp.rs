use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU16, AtomicU64, Ordering};

use crate::arch::pit;
use crate::drivers::nic;
use crate::net;

static TCP_TX_SEGMENTS: AtomicU64 = AtomicU64::new(0);
static TCP_FAST_RETX: AtomicU64 = AtomicU64::new(0);
static TCP_RTO_RETX: AtomicU64 = AtomicU64::new(0);
static TCP_LAST_CWND: AtomicU64 = AtomicU64::new(4 * 1440);
static TCP_SRTT_MS: AtomicU64 = AtomicU64::new(20);

/// RFC 5681 TCP congestion-control & SRTT/RTO telemetry snapshot.
#[derive(Clone, Copy)]
pub struct TcpCcStats {
    pub tx_segments: u64,
    pub fast_retransmits: u64,
    pub rto_retransmits: u64,
    pub last_cwnd_bytes: u64,
    pub srtt_ms: u64,
}

pub fn cc_stats() -> TcpCcStats {
    TcpCcStats {
        tx_segments: TCP_TX_SEGMENTS.load(Ordering::Acquire),
        fast_retransmits: TCP_FAST_RETX.load(Ordering::Acquire),
        rto_retransmits: TCP_RTO_RETX.load(Ordering::Acquire),
        last_cwnd_bytes: TCP_LAST_CWND.load(Ordering::Acquire),
        srtt_ms: TCP_SRTT_MS.load(Ordering::Acquire),
    }
}

const IP_PROTO_TCP: u8 = 6;
const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;
const MAX_HTTP_BYTES: usize = 512 * 1024;

static EPHEMERAL_TCP: AtomicU16 = AtomicU16::new(0);
static MODBUS_TX_ID: AtomicU16 = AtomicU16::new(1);

struct TcpSegment {
    flags: u8,
    seq: u32,
    ack: u32,
    payload_start: usize,
    payload_end: usize,
}

pub(crate) struct TcpStream {
    dst_ip: [u8; 4],
    dst_mac: [u8; 6],
    src_port: u16,
    dst_port: u16,
    snd_nxt: u32,
    rcv_nxt: u32,
    rx_buf: Vec<u8>,
    peer_closed: bool,
}

impl TcpStream {
    fn send_segment(&self, flags: u8, seq: u32, ack: u32, payload: &[u8]) -> Result<(), &'static str> {
        let tcp_len = 20 + payload.len();
        if tcp_len > 1480 {
            return Err("TCP segment exceeds IPv4 MTU");
        }

        let src_ip = net::config().ip;
        let mut buf = [0u8; 1480];
        buf[0..2].copy_from_slice(&self.src_port.to_be_bytes());
        buf[2..4].copy_from_slice(&self.dst_port.to_be_bytes());
        buf[4..8].copy_from_slice(&seq.to_be_bytes());
        buf[8..12].copy_from_slice(&ack.to_be_bytes());
        buf[12] = 0x50;
        buf[13] = flags;
        buf[14..16].copy_from_slice(&32768u16.to_be_bytes());
        buf[16..18].copy_from_slice(&[0, 0]);
        buf[18..20].copy_from_slice(&[0, 0]);
        if !payload.is_empty() {
            buf[20..tcp_len].copy_from_slice(payload);
        }

        let csum = net::pseudo_header_checksum(src_ip, self.dst_ip, IP_PROTO_TCP, &buf[..tcp_len]);
        buf[16..18].copy_from_slice(&csum.to_be_bytes());

        net::send_ipv4_packet(self.dst_mac, self.dst_ip, IP_PROTO_TCP, &buf[..tcp_len])
    }

    fn poll_rx_frame(&self, rx_buf: &mut [u8; 2048]) -> Option<TcpSegment> {
        for _ in 0..16 {
            let len = nic::poll_recv(rx_buf)?;
            let frame = &rx_buf[..len];
            if frame.len() < 34 || u16::from_be_bytes([frame[12], frame[13]]) != 0x0800 {
                net::handle_non_tcp_frame(frame);
                continue;
            }

            let ip = &frame[14..];
            let ihl = ((ip[0] & 0x0F) as usize) * 4;
            if (ip[0] >> 4) != 4 || ihl < 20 || ip.len() < ihl {
                continue;
            }
            if ip[9] != IP_PROTO_TCP {
                net::handle_non_tcp_frame(frame);
                continue;
            }

            let total_len = (u16::from_be_bytes([ip[2], ip[3]]) as usize).min(ip.len());
            if total_len < ihl + 20 {
                continue;
            }
            let src_ip = [ip[12], ip[13], ip[14], ip[15]];
            let dst_ip = [ip[16], ip[17], ip[18], ip[19]];
            if src_ip != self.dst_ip || dst_ip != net::config().ip {
                continue;
            }

            let tcp_off = 14 + ihl;
            let tcp_end = 14 + total_len;
            let tcp = &frame[tcp_off..tcp_end];
            let sp = u16::from_be_bytes([tcp[0], tcp[1]]);
            let dp = u16::from_be_bytes([tcp[2], tcp[3]]);
            if sp != self.dst_port || dp != self.src_port {
                continue;
            }

            let data_off = ((tcp[12] >> 4) as usize) * 4;
            if data_off < 20 || tcp.len() < data_off {
                continue;
            }

            return Some(TcpSegment {
                flags: tcp[13],
                seq: u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]),
                ack: u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]),
                payload_start: tcp_off + data_off,
                payload_end: tcp_end,
            });
        }

        None
    }

    fn ingest_segment(&mut self, seg: &TcpSegment, frame: &[u8]) {
        if (seg.flags & TCP_RST) != 0 {
            self.peer_closed = true;
            return;
        }

        let payload = &frame[seg.payload_start..seg.payload_end];
        let mut need_ack = false;

        if !payload.is_empty() && seg.seq == self.rcv_nxt {
            self.rx_buf.extend_from_slice(payload);
            self.rcv_nxt = self.rcv_nxt.wrapping_add(payload.len() as u32);
            need_ack = true;
        } else if !payload.is_empty() && (seg.seq < self.rcv_nxt) {
            need_ack = true;
        }

        if (seg.flags & TCP_FIN) != 0 {
            if seg.seq.wrapping_add(payload.len() as u32) == self.rcv_nxt {
                self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
            }
            self.peer_closed = true;
            need_ack = true;
        }

        if need_ack {
            let _ = self.send_segment(TCP_ACK, self.snd_nxt, self.rcv_nxt, &[]);
        }
    }

    pub(crate) fn connect(dst_ip: [u8; 4], dst_port: u16) -> Result<Self, &'static str> {
        if !net::is_up() {
            return Err("Network interface is down");
        }

        let dst_mac = net::resolve_next_hop_mac(dst_ip)?;
        let src_port = 50000 + (EPHEMERAL_TCP.fetch_add(1, Ordering::Relaxed) % 10000);
        let isn = ((pit::ticks() as u32).wrapping_mul(2_654_435_761)) ^ 0x574D_5635;

        let mut stream = Self {
            dst_ip,
            dst_mac,
            src_port,
            dst_port,
            snd_nxt: isn,
            rcv_nxt: 0,
            rx_buf: Vec::new(),
            peer_closed: false,
        };

        stream.send_segment(TCP_SYN, isn, 0, &[])?;
        stream.snd_nxt = isn.wrapping_add(1);

        let start = pit::ticks();
        let mut retried = false;
        let mut rx_frame = [0u8; 2048];

        loop {
            while let Some(seg) = stream.poll_rx_frame(&mut rx_frame) {
                if (seg.flags & TCP_RST) != 0 {
                    return Err("TCP connection refused");
                }
                if (seg.flags & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK)
                    && seg.ack == stream.snd_nxt
                {
                    stream.rcv_nxt = seg.seq.wrapping_add(1);
                    stream.send_segment(TCP_ACK, stream.snd_nxt, stream.rcv_nxt, &[])?;
                    return Ok(stream);
                }
            }

            let elapsed = pit::ticks().wrapping_sub(start);
            if elapsed >= 200 {
                return Err("TCP connect timed out");
            }
            if !retried && elapsed >= 100 {
                retried = true;
                let _ = stream.send_segment(TCP_SYN, isn, 0, &[]);
            }
            net::wait_step();
        }
    }

    pub(crate) fn send_all(&mut self, data: &[u8]) -> Result<(), &'static str> {
        const MSS: usize = 1440;
        const INIT_CWND: usize = 4 * MSS; // RFC 5681 IW=4
        const MAX_CWND: usize = 24 * MSS; // 34,560 B max in-flight window
        const MAX_RETRIES: u8 = 4;

        let mut cwnd: usize = INIT_CWND;
        let mut ssthresh: usize = 16 * MSS;
        let mut srtt_ticks: u64 = 2; // 20 ms initial SRTT
        let mut rttvar_ticks: u64 = 4;
        let mut dup_acks: u8 = 0;

        let mut base_off = 0usize;
        let mut next_off = 0usize;
        let base_seq0 = self.snd_nxt;
        let mut last_tx_tick = pit::ticks();
        let mut rtt_sample_tick = last_tx_tick;
        let mut retries = 0u8;
        let mut rx_frame = [0u8; 2048];

        while base_off < data.len() {
            // RFC 5681 dynamic congestion window pipelining
            while next_off < data.len() && (next_off - base_off) < cwnd {
                let seg_len = (data.len() - next_off).min(MSS);
                let seq = base_seq0.wrapping_add(next_off as u32);
                let is_last = next_off + seg_len >= data.len();
                let flags = if is_last { TCP_PSH | TCP_ACK } else { TCP_ACK };
                self.send_segment(flags, seq, self.rcv_nxt, &data[next_off..next_off + seg_len])?;
                TCP_TX_SEGMENTS.fetch_add(1, Ordering::Relaxed);
                if next_off == base_off {
                    rtt_sample_tick = pit::ticks();
                }
                next_off += seg_len;
                let end_seq = base_seq0.wrapping_add(next_off as u32);
                if end_seq.wrapping_sub(self.snd_nxt) < 0x8000_0000 {
                    self.snd_nxt = end_seq;
                }
                last_tx_tick = pit::ticks();
            }

            let mut progressed = false;
            while let Some(seg) = self.poll_rx_frame(&mut rx_frame) {
                if (seg.flags & TCP_ACK) != 0 {
                    let acked_rel = seg.ack.wrapping_sub(base_seq0) as usize;
                    if acked_rel > base_off && acked_rel <= next_off {
                        let newly_acked = acked_rel - base_off;
                        base_off = acked_rel;
                        retries = 0;
                        dup_acks = 0;
                        let now = pit::ticks();
                        last_tx_tick = now;
                        progressed = true;

                        // Jacobson/Karels pure-integer SRTT & RTTVAR estimation
                        let sample = now.saturating_sub(rtt_sample_tick).max(1);
                        let diff = if sample > srtt_ticks { sample - srtt_ticks } else { srtt_ticks - sample };
                        rttvar_ticks = ((3 * rttvar_ticks) + diff) / 4;
                        srtt_ticks = ((7 * srtt_ticks) + sample) / 8;
                        rtt_sample_tick = now;
                        TCP_SRTT_MS.store(srtt_ticks.max(1) * 10, Ordering::Relaxed);

                        // Slow Start vs Congestion Avoidance
                        if cwnd < ssthresh {
                            cwnd = (cwnd + newly_acked.min(MSS)).min(MAX_CWND);
                        } else {
                            let inc = ((MSS * MSS) / cwnd.max(MSS)).max(1);
                            cwnd = (cwnd + inc).min(MAX_CWND);
                        }
                        TCP_LAST_CWND.store(cwnd as u64, Ordering::Relaxed);
                    } else if acked_rel == base_off && base_off < next_off {
                        dup_acks = dup_acks.saturating_add(1);
                        if dup_acks == 3 {
                            // RFC 5681 Fast Retransmit & Fast Recovery
                            ssthresh = (cwnd / 2).max(2 * MSS);
                            cwnd = ssthresh;
                            TCP_FAST_RETX.fetch_add(1, Ordering::Relaxed);
                            TCP_LAST_CWND.store(cwnd as u64, Ordering::Relaxed);
                            let seg_len = (data.len() - base_off).min(MSS);
                            let seq = base_seq0.wrapping_add(base_off as u32);
                            self.send_segment(TCP_PSH | TCP_ACK, seq, self.rcv_nxt, &data[base_off..base_off + seg_len])?;
                            last_tx_tick = pit::ticks();
                        }
                    }
                }
                self.ingest_segment(&seg, &rx_frame);
                if self.peer_closed && base_off < data.len() {
                    return Err("TCP connection reset during send");
                }
            }
            if base_off >= data.len() {
                break;
            }
            if !progressed {
                let rto_ticks = (srtt_ticks + 4 * rttvar_ticks).clamp(25, 120);
                if pit::ticks().wrapping_sub(last_tx_tick) >= rto_ticks {
                    if retries >= MAX_RETRIES {
                        return Err("TCP send ACK timed out after retransmits");
                    }
                    retries += 1;
                    ssthresh = (cwnd / 2).max(2 * MSS);
                    cwnd = MSS;
                    TCP_RTO_RETX.fetch_add(1, Ordering::Relaxed);
                    TCP_LAST_CWND.store(cwnd as u64, Ordering::Relaxed);
                    let seg_len = (data.len() - base_off).min(MSS);
                    let seq = base_seq0.wrapping_add(base_off as u32);
                    self.send_segment(TCP_PSH | TCP_ACK, seq, self.rcv_nxt, &data[base_off..base_off + seg_len])?;
                    last_tx_tick = pit::ticks();
                }
                net::wait_step();
            }
        }

        Ok(())
    }

    pub(crate) fn recv_exact(&mut self, exact_len: usize, timeout_ticks: u64) -> Result<Vec<u8>, &'static str> {
        let start = pit::ticks();
        let mut rx_frame = [0u8; 2048];

        loop {
            while let Some(seg) = self.poll_rx_frame(&mut rx_frame) {
                self.ingest_segment(&seg, &rx_frame);
            }
            if self.rx_buf.len() >= exact_len {
                return Ok(self.rx_buf.drain(..exact_len).collect());
            }
            if self.peer_closed {
                return Err("TCP peer closed before expected bytes arrived");
            }
            if pit::ticks().wrapping_sub(start) >= timeout_ticks {
                return Err("TCP read timed out");
            }
            net::wait_step();
        }
    }

    pub(crate) fn recv_some(&mut self, min_bytes: usize, timeout_ticks: u64) -> Result<Vec<u8>, &'static str> {
        let start = pit::ticks();
        let mut rx_frame = [0u8; 2048];

        loop {
            while let Some(seg) = self.poll_rx_frame(&mut rx_frame) {
                self.ingest_segment(&seg, &rx_frame);
            }

            if self.rx_buf.len() >= min_bytes {
                let take = self.rx_buf.drain(..).collect();
                return Ok(take);
            }
            if self.peer_closed {
                if self.rx_buf.is_empty() {
                    return Err("TCP peer closed connection");
                }
                let take = self.rx_buf.drain(..).collect();
                return Ok(take);
            }
            if pit::ticks().wrapping_sub(start) >= timeout_ticks {
                return Err("TCP read timed out");
            }
            net::wait_step();
        }
    }

    fn recv_until_close(&mut self, timeout_ticks: u64) -> Vec<u8> {
        let start = pit::ticks();
        let mut last_rx = start;
        let mut rx_frame = [0u8; 2048];

        loop {
            let prev_len = self.rx_buf.len();
            while let Some(seg) = self.poll_rx_frame(&mut rx_frame) {
                self.ingest_segment(&seg, &rx_frame);
            }
            if self.rx_buf.len() > prev_len {
                last_rx = pit::ticks();
            }

            if self.peer_closed || self.rx_buf.len() >= MAX_HTTP_BYTES {
                break;
            }
            let now = pit::ticks();
            if now.wrapping_sub(start) >= timeout_ticks {
                break;
            }
            if !self.rx_buf.is_empty() && now.wrapping_sub(last_rx) >= 35 {
                break;
            }
            net::wait_step();
        }

        if self.rx_buf.len() > MAX_HTTP_BYTES {
            self.rx_buf.truncate(MAX_HTTP_BYTES);
        }
        self.rx_buf.drain(..).collect()
    }

    pub(crate) fn close(&mut self) {
        if !self.peer_closed {
            let _ = self.send_segment(TCP_FIN | TCP_ACK, self.snd_nxt, self.rcv_nxt, &[]);
            self.snd_nxt = self.snd_nxt.wrapping_add(1);
        }
    }
}

fn decode_chunked_body(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel_nl) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let sz_line = core::str::from_utf8(&raw[pos..pos + rel_nl]).unwrap_or("");
        let hex_part = sz_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        pos += rel_nl + 2;
        if chunk_len == 0 || pos + chunk_len > raw.len() {
            break;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
        if pos + 2 <= raw.len() && &raw[pos..pos + 2] == b"\r\n" {
            pos += 2;
        }
    }
    if out.is_empty() {
        raw.to_vec()
    } else {
        out
    }
}

fn decode_http_transfer(hdr: &str, raw_body: &[u8]) -> Vec<u8> {
    let mut is_chunked = false;
    let mut is_gzip = false;
    for line in hdr.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vl = v.trim().to_ascii_lowercase();
            if kl == "transfer-encoding" && vl.contains("chunked") {
                is_chunked = true;
            } else if kl == "content-encoding" && vl.contains("gzip") {
                is_gzip = true;
            }
        }
    }
    let stage1 = if is_chunked {
        decode_chunked_body(raw_body)
    } else {
        raw_body.to_vec()
    };
    if is_gzip {
        if let Ok(plain) = crate::gfx::png::decompress_gzip(&stage1, MAX_HTTP_BYTES) {
            crate::serial_println!("[wmos] http gzip ok raw={} plain={}", stage1.len(), plain.len());
            return plain;
        }
    }
    stage1
}

fn format_http_request(host_header: &str, path: &str) -> String {
    let clean_path = if path.starts_with('/') {
        String::from(path)
    } else {
        format!("/{}", path)
    };
    let cookie_line = match net::cookie::header_for_host(host_header) {
        Some(c) => format!("Cookie: {}\r\n", c),
        None => String::new(),
    };
    format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: WMOS-Chrome/33.0\r\nAccept-Encoding: gzip, identity\r\n{}Connection: close\r\n\r\n",
        clean_path, host_header, cookie_line
    )
}

/// Performs a synchronous HTTP/1.0 GET request with an explicit `Host` header and returns full response text.
pub fn http_get_host(
    dst_ip: [u8; 4],
    port: u16,
    host_header: &str,
    path: &str,
) -> Result<String, &'static str> {
    let req = format_http_request(host_header, path);
    let mut stream = TcpStream::connect(dst_ip, port)?;
    stream.send_all(req.as_bytes())?;
    let body = stream.recv_until_close(220);
    stream.close();

    if body.is_empty() {
        return Err("Empty HTTP response");
    }

    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Performs a synchronous HTTP/1.0 GET request over TCP and returns the full response text.
pub fn http_get(dst_ip: [u8; 4], port: u16, path: &str) -> Result<String, &'static str> {
    let host_ip = format!("{}.{}.{}.{}", dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3]);
    http_get_host(dst_ip, port, &host_ip, path)
}

/// Performs a synchronous HTTP/1.1 GET request with Cookies, GZIP, Chunked & 301/302 redirect support, returning body bytes.
pub fn http_get_body_host(
    dst_ip: [u8; 4],
    port: u16,
    host_header: &str,
    path: &str,
) -> Result<Vec<u8>, &'static str> {
    let mut cur_path = String::from(path);
    for _hop in 0..4 {
        let req = format_http_request(host_header, &cur_path);
        let mut stream = TcpStream::connect(dst_ip, port)?;
        stream.send_all(req.as_bytes())?;
        let raw = stream.recv_until_close(300);
        stream.close();

        let sep = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or("Malformed HTTP response headers")?;

        let hdr = String::from_utf8_lossy(&raw[..sep]);
        net::cookie::store_from_headers(host_header, &hdr);

        let status: u16 = hdr
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if let Some(loc) = hdr.lines().find_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("location") {
                    Some(v.trim())
                } else {
                    None
                }
            }) {
                if loc.starts_with('/') {
                    cur_path = String::from(loc);
                    continue;
                }
            }
        }
        if status != 200 {
            return Err("HTTP server returned non-200 status");
        }
        return Ok(decode_http_transfer(&hdr, &raw[sep + 4..]));
    }
    Err("Too many HTTP redirects")
}

/// Performs a synchronous HTTP/1.0 GET request, verifies HTTP 200 status, and returns raw body bytes.
pub fn http_get_body(dst_ip: [u8; 4], port: u16, path: &str) -> Result<Vec<u8>, &'static str> {
    let host_ip = format!("{}.{}.{}.{}", dst_ip[0], dst_ip[1], dst_ip[2], dst_ip[3]);
    http_get_body_host(dst_ip, port, &host_ip, path)
}

/// Performs a synchronous HTTP/1.0 POST request with explicit `Host` & `Content-Type`, returning `(status, body)`.
pub fn http_post_body_host(
    dst_ip: [u8; 4],
    port: u16,
    host_header: &str,
    path: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(u16, Vec<u8>), &'static str> {
    let clean_path = if path.starts_with('/') {
        String::from(path)
    } else {
        format!("/{}", path)
    };
    let cookie_line = match net::cookie::header_for_host(host_header) {
        Some(c) => format!("Cookie: {}\r\n", c),
        None => String::new(),
    };
    let hdr_req = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: WMOS-Chrome/33.0\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Encoding: gzip, identity\r\n{}Connection: close\r\n\r\n",
        clean_path,
        host_header,
        content_type,
        body.len(),
        cookie_line
    );
    let mut stream = TcpStream::connect(dst_ip, port)?;
    stream.send_all(hdr_req.as_bytes())?;
    if !body.is_empty() {
        stream.send_all(body)?;
    }
    let raw = stream.recv_until_close(300);
    stream.close();

    let sep = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or("Malformed HTTP POST response headers")?;
    let hdr = String::from_utf8_lossy(&raw[..sep]);
    net::cookie::store_from_headers(host_header, &hdr);
    let status: u16 = hdr
        .lines()
        .next()
        .unwrap_or("")
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Ok((status, decode_http_transfer(&hdr, &raw[sep + 4..])))
}

/// Active RFC-854 TCP Telnet client session supporting interactive line I/O and IAC negotiation.
pub struct TelnetSession {
    stream: TcpStream,
    host_label: String,
    dst_ip: [u8; 4],
    dst_port: u16,
    closed: bool,
}

impl TelnetSession {
    /// Connects to `dst_ip:dst_port` over TCP and returns `(session, connect_rtt_ms)`.
    pub fn connect(
        host_label: &str,
        dst_ip: [u8; 4],
        dst_port: u16,
    ) -> Result<(Self, u64), &'static str> {
        let t0 = pit::ticks();
        let stream = TcpStream::connect(dst_ip, dst_port)?;
        let elapsed_ticks = pit::ticks().wrapping_sub(t0);
        let rtt_ms = (elapsed_ticks.max(1) * 1000) / pit::HZ;
        Ok((
            Self {
                stream,
                host_label: String::from(host_label),
                dst_ip,
                dst_port,
                closed: false,
            },
            rtt_ms,
        ))
    }

    pub fn remote_str(&self) -> String {
        format!(
            "{} ({}.{}.{}.{}:{})",
            self.host_label,
            self.dst_ip[0],
            self.dst_ip[1],
            self.dst_ip[2],
            self.dst_ip[3],
            self.dst_port
        )
    }

    pub fn is_closed(&self) -> bool {
        self.closed || self.stream.peer_closed
    }

    /// Sends one CR-LF terminated command line over the Telnet TCP stream.
    pub fn send_line(&mut self, line: &str) -> Result<(), &'static str> {
        if self.is_closed() {
            return Err("Telnet connection closed");
        }
        let mut payload = Vec::with_capacity(line.len() + 2);
        payload.extend_from_slice(line.as_bytes());
        payload.extend_from_slice(b"\r\n");
        self.stream.send_all(&payload)
    }

    /// Polls incoming Telnet bytes for up to `wait_ticks`, replies to RFC-854 IAC options,
    /// and returns cleaned printable text.
    pub fn recv_text(&mut self, wait_ticks: u64) -> String {
        let start = pit::ticks();
        let mut last_rx = start;
        let mut rx_frame = [0u8; 2048];

        loop {
            let prev_len = self.stream.rx_buf.len();
            while let Some(seg) = self.stream.poll_rx_frame(&mut rx_frame) {
                self.stream.ingest_segment(&seg, &rx_frame);
            }
            if self.stream.rx_buf.len() > prev_len {
                last_rx = pit::ticks();
            }

            if self.stream.peer_closed {
                self.closed = true;
                break;
            }
            if wait_ticks == 0 {
                break;
            }
            let now = pit::ticks();
            if now.wrapping_sub(start) >= wait_ticks {
                break;
            }
            if !self.stream.rx_buf.is_empty() && now.wrapping_sub(last_rx) >= 12 {
                break;
            }
            net::wait_step();
        }

        if self.stream.rx_buf.is_empty() {
            return String::new();
        }

        let raw: Vec<u8> = self.stream.rx_buf.drain(..).collect();
        let (clean, iac_replies) = filter_telnet_iac(&raw);
        if !iac_replies.is_empty() && !self.stream.peer_closed {
            let _ = self.stream.send_all(&iac_replies);
        }
        clean
    }

    /// Gracefully closes the Telnet TCP stream with `FIN|ACK`.
    pub fn close(&mut self) {
        if !self.closed {
            self.stream.close();
            self.closed = true;
        }
    }
}

/// Strips RFC-854 Telnet IAC (`0xFF`) negotiations and synthesizes polite WONT/DONT replies.
fn filter_telnet_iac(raw: &[u8]) -> (String, Vec<u8>) {
    const IAC: u8 = 255;
    const DONT: u8 = 254;
    const DO: u8 = 253;
    const WONT: u8 = 252;
    const WILL: u8 = 251;
    const SB: u8 = 250;
    const SE: u8 = 240;

    let mut out = String::new();
    let mut replies = Vec::new();
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        if b == IAC {
            if i + 1 >= raw.len() {
                break;
            }
            let cmd = raw[i + 1];
            match cmd {
                IAC => {
                    out.push('?');
                    i += 2;
                }
                DO | DONT | WILL | WONT => {
                    if i + 2 >= raw.len() {
                        break;
                    }
                    let opt = raw[i + 2];
                    if cmd == DO {
                        replies.extend_from_slice(&[IAC, WONT, opt]);
                    } else if cmd == WILL {
                        replies.extend_from_slice(&[IAC, DONT, opt]);
                    }
                    i += 3;
                }
                SB => {
                    i += 2;
                    while i + 1 < raw.len() {
                        if raw[i] == IAC && raw[i + 1] == SE {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                _ => {
                    i += 2;
                }
            }
        } else if b == b'\r' {
            i += 1;
        } else if b == b'\n' || b == b'\t' || (0x20..=0x7E).contains(&b) {
            out.push(b as char);
            i += 1;
        } else {
            i += 1;
        }
    }
    (out, replies)
}

/// Performs a one-shot Telnet TCP connect, optional line send, banner/response read, and clean close.
pub fn telnet_exchange(
    host_label: &str,
    dst_ip: [u8; 4],
    dst_port: u16,
    send_cmd: Option<&str>,
) -> Result<(u64, String), &'static str> {
    let (mut sess, rtt_ms) = TelnetSession::connect(host_label, dst_ip, dst_port)?;
    let mut combined = sess.recv_text(35);
    if let Some(cmd) = send_cmd {
        if !sess.is_closed() {
            sess.send_line(cmd)?;
            let reply = sess.recv_text(80);
            if !reply.is_empty() {
                if !combined.is_empty() && !combined.ends_with('\n') {
                    combined.push('\n');
                }
                combined.push_str(&reply);
            }
        }
    }
    sess.close();
    Ok((rtt_ms, combined))
}

fn push_varint(buf: &mut Vec<u8>, mut len: usize) {
    loop {
        let mut byte = (len & 0x7F) as u8;
        len >>= 7;
        if len > 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if len == 0 {
            break;
        }
    }
}

/// Connects to an MQTT 3.1.1 broker over TCP, publishes a QoS-0 message, and disconnects cleanly.
pub fn mqtt_publish(
    broker_ip: [u8; 4],
    port: u16,
    topic: &str,
    payload: &str,
) -> Result<(), &'static str> {
    let mut stream = TcpStream::connect(broker_ip, port)?;

    let client_id = b"wmos-v6";
    let mut connect_body = Vec::with_capacity(12 + client_id.len());
    connect_body.extend_from_slice(&[0x00, 0x04, b'M', b'Q', b'T', b'T']);
    connect_body.push(4);
    connect_body.push(0x02);
    connect_body.extend_from_slice(&60u16.to_be_bytes());
    connect_body.extend_from_slice(&(client_id.len() as u16).to_be_bytes());
    connect_body.extend_from_slice(client_id);

    let mut connect_pkt = Vec::with_capacity(2 + connect_body.len());
    connect_pkt.push(0x10);
    push_varint(&mut connect_pkt, connect_body.len());
    connect_pkt.extend_from_slice(&connect_body);

    stream.send_all(&connect_pkt)?;
    let connack = stream.recv_some(4, 150)?;
    if connack.len() < 4 || connack[0] != 0x20 || connack[3] != 0x00 {
        stream.close();
        return Err("MQTT broker rejected CONNECT");
    }

    let topic_bytes = topic.as_bytes();
    let payload_bytes = payload.as_bytes();
    let rem_len = 2 + topic_bytes.len() + payload_bytes.len();

    let mut pub_pkt = Vec::with_capacity(5 + rem_len);
    pub_pkt.push(0x30);
    push_varint(&mut pub_pkt, rem_len);
    pub_pkt.extend_from_slice(&(topic_bytes.len() as u16).to_be_bytes());
    pub_pkt.extend_from_slice(topic_bytes);
    pub_pkt.extend_from_slice(payload_bytes);

    stream.send_all(&pub_pkt)?;
    let _ = stream.send_all(&[0xE0, 0x00]);
    stream.close();

    Ok(())
}

/// Reads `count` (`1..=32`) Modbus/TCP holding registers (FC `0x03`) from `dst_ip:port`.
pub fn modbus_read_holding(
    dst_ip: [u8; 4],
    port: u16,
    unit: u8,
    start_addr: u16,
    count: u16,
) -> Result<Vec<u16>, &'static str> {
    if !(1..=32).contains(&count) {
        return Err("Modbus read count must be 1..=32");
    }

    let tx_id = MODBUS_TX_ID.fetch_add(1, Ordering::Relaxed);
    let tx_bytes = tx_id.to_be_bytes();
    let addr_bytes = start_addr.to_be_bytes();
    let cnt_bytes = count.to_be_bytes();

    let req = [
        tx_bytes[0],
        tx_bytes[1],
        0x00,
        0x00,
        0x00,
        0x06,
        unit,
        0x03,
        addr_bytes[0],
        addr_bytes[1],
        cnt_bytes[0],
        cnt_bytes[1],
    ];

    let expected_data_bytes = (count as usize) * 2;
    let mut stream = TcpStream::connect(dst_ip, port)?;
    stream.send_all(&req)?;
    let resp = stream.recv_some(9 + expected_data_bytes, 150)?;
    stream.close();

    if resp.len() < 9 + expected_data_bytes {
        return Err("Modbus FC03 response truncated");
    }
    if resp[0..2] != tx_bytes || resp[2..4] != [0, 0] || resp[6] != unit || resp[7] != 0x03 {
        return Err("Invalid Modbus FC03 response header");
    }
    if resp[8] as usize != expected_data_bytes {
        return Err("Unexpected Modbus FC03 byte count");
    }

    let mut regs = Vec::with_capacity(count as usize);
    for i in 0..count as usize {
        let off = 9 + i * 2;
        regs.push(u16::from_be_bytes([resp[off], resp[off + 1]]));
    }
    Ok(regs)
}

/// Writes a single Modbus/TCP holding register (FC `0x06`) at `dst_ip:port`.
pub fn modbus_write_single(
    dst_ip: [u8; 4],
    port: u16,
    unit: u8,
    reg_addr: u16,
    value: u16,
) -> Result<(), &'static str> {
    let tx_id = MODBUS_TX_ID.fetch_add(1, Ordering::Relaxed);
    let tx_bytes = tx_id.to_be_bytes();
    let addr_bytes = reg_addr.to_be_bytes();
    let val_bytes = value.to_be_bytes();

    let req = [
        tx_bytes[0],
        tx_bytes[1],
        0x00,
        0x00,
        0x00,
        0x06,
        unit,
        0x06,
        addr_bytes[0],
        addr_bytes[1],
        val_bytes[0],
        val_bytes[1],
    ];

    let mut stream = TcpStream::connect(dst_ip, port)?;
    stream.send_all(&req)?;
    let resp = stream.recv_some(12, 150)?;
    stream.close();

    if resp.len() < 12 || resp[0..12] != req[0..12] {
        return Err("Modbus FC06 echo verification failed");
    }

    Ok(())
}
