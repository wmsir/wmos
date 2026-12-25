//! Pure-Rust `#![no_std]` Virtual NAT Gateway for the WMOS Linux MicroVM (`v75.0.0`).
//!
//! Bridges guest Linux VirtIO-Net (`eth0`, `10.0.20.2/24`) Ethernet frames to a deterministic
//! virtual gateway (`10.0.20.1/24`, MAC `52:54:00:60:00:FE`) and optionally proxies external
//! DNS, ICMP, and TCP traffic onto the WMOS host network stack (`crate::net`).
//!
//! Pure integer arithmetic only (no floating-point types, zero nightly features).

use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::pit;
use crate::net;
use crate::net::tcp::{poll_nat_rx, NatTcpSocket};
use crate::serial_println;

/// Virtual NAT gateway MAC address (`52:54:00:60:00:FE`).
pub const NAT_GATEWAY_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x60, 0x00, 0xFE];
/// Virtual NAT gateway IPv4 address (`10.0.20.1`).
pub const NAT_GATEWAY_IP: [u8; 4] = [10, 0, 20, 1];
/// Virtual NAT guest IPv4 address (`10.0.20.2`).
pub const NAT_GUEST_IP: [u8; 4] = [10, 0, 20, 2];
/// Virtual NAT subnet mask (`255.255.255.0`).
pub const NAT_SUBNET_MASK: [u8; 4] = [255, 255, 255, 0];
/// Maximum concurrent guest TCP NAT sessions.
pub const MAX_NAT_TCP: usize = 16;

const DEFAULT_GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x60, 0x00, 0x01];
const ETH_HDR_LEN: usize = 14;
const MIN_ETH_FRAME_LEN: usize = 60;
const ETH_TYPE_IPV4: u16 = 0x0800;
const ETH_TYPE_ARP: u16 = 0x0806;
const IP_PROTO_ICMP: u8 = 1;
const IP_PROTO_TCP: u8 = 6;
const IP_PROTO_UDP: u8 = 17;

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

const DHCP_MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];
const DHCP_LEASE_SECS: u32 = 86_400;
const GATEWAY_HTTP_PORT: u16 = 80;
const DNS_PORT: u16 = 53;
const NAT_TCP_MSS: usize = 1440;
const NAT_SESSION_IDLE_TICKS: u64 = 60 * pit::HZ;
const MAX_GATEWAY_HTTP_REQ: usize = 2048;

const GATEWAY_HTTP_RESPONSE: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<html><body><h1>WMOS MicroVM NAT Gateway Ready</h1><p>guest=10.0.20.2 gw=10.0.20.1</p></body></html>";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GuestTcpState {
    SynReceived,
    Established,
    FinWait,
    Closed,
}

enum NatTcpBackend {
    GatewayHttp {
        req_buf: Vec<u8>,
        responded: bool,
    },
    HostProxy {
        sock: NatTcpSocket,
        syn_ack_sent: bool,
    },
}

struct NatTcpSession {
    guest_ip: [u8; 4],
    guest_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    guest_mac: [u8; 6],
    guest_rcv_nxt: u32,
    nat_snd_nxt: u32,
    state: GuestTcpState,
    backend: NatTcpBackend,
    last_activity_tick: u64,
}

/// Live counters reported by [`MicroVmNat::stats`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NatStats {
    pub tx_frames: u64,
    pub rx_frames: u64,
    pub dns_queries: u64,
    pub tcp_opened: u64,
    pub tcp_active: usize,
    pub udp_proxied: u64,
}

/// Stateful Ethernet/IPv4/ARP/DHCP/ICMP/DNS/TCP/UDP virtual NAT gateway for the Linux MicroVM.
pub struct MicroVmNat {
    guest_mac: [u8; 6],
    ip_id: u16,
    isn_seq: u32,
    tcp_sessions: Vec<NatTcpSession>,
    tx_frames: u64,
    rx_frames: u64,
    dns_queries: u64,
    tcp_opened: u64,
    udp_proxied: u64,
}

impl Default for MicroVmNat {
    fn default() -> Self {
        Self::new()
    }
}

impl MicroVmNat {
    /// Creates a new MicroVM NAT gateway with the default guest MAC address.
    pub fn new() -> Self {
        Self::with_guest_mac(DEFAULT_GUEST_MAC)
    }

    /// Creates a new MicroVM NAT gateway pre-seeded with the guest VirtIO-Net MAC address.
    pub fn with_guest_mac(guest_mac: [u8; 6]) -> Self {
        Self {
            guest_mac,
            ip_id: 1,
            isn_seq: 0x1020_3040,
            tcp_sessions: Vec::new(),
            tx_frames: 0,
            rx_frames: 0,
            dns_queries: 0,
            tcp_opened: 0,
            udp_proxied: 0,
        }
    }

    /// Returns live frame, DNS, TCP, and UDP proxy counters for this NAT instance.
    pub fn stats(&self) -> NatStats {
        let tcp_active = self
            .tcp_sessions
            .iter()
            .filter(|s| s.state != GuestTcpState::Closed)
            .count();
        NatStats {
            tx_frames: self.tx_frames,
            rx_frames: self.rx_frames,
            dns_queries: self.dns_queries,
            tcp_opened: self.tcp_opened,
            tcp_active,
            udp_proxied: self.udp_proxied,
        }
    }

    /// Returns the most recently observed guest VirtIO-Net MAC address.
    pub fn guest_mac(&self) -> [u8; 6] {
        self.guest_mac
    }

    /// Returns `true` when at least one host-proxied external TCP connection is open.
    pub fn has_active_external(&self) -> bool {
        self.tcp_sessions
            .iter()
            .any(|s| matches!(s.backend, NatTcpBackend::HostProxy { .. }) && s.state != GuestTcpState::Closed)
    }

    fn next_ip_id(&mut self) -> u16 {
        let id = self.ip_id;
        self.ip_id = self.ip_id.wrapping_add(1);
        id
    }

    fn next_isn(&mut self) -> u32 {
        self.isn_seq = self.isn_seq.wrapping_add(0x0102_0304);
        self.isn_seq
    }

    /// Processes a single raw Ethernet frame transmitted by the Linux guest and returns 0..N reply frames.
    pub fn handle_guest_frame(&mut self, frame: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if frame.len() < ETH_HDR_LEN {
            return out;
        }
        self.tx_frames = self.tx_frames.saturating_add(1);

        let mut src_mac = [0u8; 6];
        src_mac.copy_from_slice(&frame[6..12]);
        if (src_mac[0] & 1) == 0 && src_mac != [0; 6] {
            self.guest_mac = src_mac;
        }

        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        match ethertype {
            ETH_TYPE_ARP => {
                if let Some(reply) = self.handle_arp(frame) {
                    out.push(reply);
                }
            }
            ETH_TYPE_IPV4 => {
                self.handle_ipv4(src_mac, &frame[ETH_HDR_LEN..], &mut out);
            }
            _ => {}
        }
        self.rx_frames = self.rx_frames.saturating_add(out.len() as u64);
        out
    }

    /// Polls active host-proxied connections and returns any Ethernet frames ready for the guest.
    pub fn poll_rx(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        if self.tcp_sessions.is_empty() {
            return out;
        }

        if self.has_active_external() {
            let sessions = &mut self.tcp_sessions;
            poll_nat_rx(16, |frame| {
                for sess in sessions.iter_mut() {
                    if let NatTcpBackend::HostProxy { sock, .. } = &mut sess.backend {
                        if sock.feed_host_frame(frame) {
                            return true;
                        }
                    }
                }
                false
            });
        }

        let now = pit::ticks();
        let mut idx = 0usize;
        while idx < self.tcp_sessions.len() {
            let mut frames_for_sess = Vec::new();
            let mut should_close = false;

            {
                let sess = &mut self.tcp_sessions[idx];
                match &mut sess.backend {
                    NatTcpBackend::HostProxy { sock, syn_ack_sent } => {
                        sock.tick_retransmit();
                        if sock.peer_rst() {
                            frames_for_sess.push((
                                TCP_RST | TCP_ACK,
                                sess.nat_snd_nxt,
                                sess.guest_rcv_nxt,
                                Vec::new(),
                            ));
                            sess.state = GuestTcpState::Closed;
                            should_close = true;
                        } else if !*syn_ack_sent && sock.is_established() {
                            let isn = sess.nat_snd_nxt;
                            sess.nat_snd_nxt = isn.wrapping_add(1);
                            *syn_ack_sent = true;
                            sess.last_activity_tick = now;
                            frames_for_sess.push((
                                TCP_SYN | TCP_ACK,
                                isn,
                                sess.guest_rcv_nxt,
                                Vec::new(),
                            ));
                        } else if sess.state == GuestTcpState::Established {
                            for _ in 0..4 {
                                let chunk = sock.take_rx(NAT_TCP_MSS);
                                if chunk.is_empty() {
                                    break;
                                }
                                let seq = sess.nat_snd_nxt;
                                sess.nat_snd_nxt = seq.wrapping_add(chunk.len() as u32);
                                sess.last_activity_tick = now;
                                frames_for_sess.push((
                                    TCP_PSH | TCP_ACK,
                                    seq,
                                    sess.guest_rcv_nxt,
                                    chunk,
                                ));
                            }
                            if sock.peer_fin() && sess.state == GuestTcpState::Established {
                                let seq = sess.nat_snd_nxt;
                                sess.nat_snd_nxt = seq.wrapping_add(1);
                                sess.state = GuestTcpState::FinWait;
                                sess.last_activity_tick = now;
                                frames_for_sess.push((
                                    TCP_FIN | TCP_ACK,
                                    seq,
                                    sess.guest_rcv_nxt,
                                    Vec::new(),
                                ));
                            }
                        }
                    }
                    NatTcpBackend::GatewayHttp { .. } => {}
                }

                if sess.state == GuestTcpState::Closed
                    || now.wrapping_sub(sess.last_activity_tick) > NAT_SESSION_IDLE_TICKS
                {
                    should_close = true;
                }
            }

            if !frames_for_sess.is_empty() {
                let (guest_mac, remote_ip, guest_ip, remote_port, guest_port) = {
                    let s = &self.tcp_sessions[idx];
                    (s.guest_mac, s.remote_ip, s.guest_ip, s.remote_port, s.guest_port)
                };
                for (flags, seq, ack, payload) in frames_for_sess {
                    out.push(self.build_tcp_frame(
                        guest_mac,
                        remote_ip,
                        guest_ip,
                        remote_port,
                        guest_port,
                        seq,
                        ack,
                        flags,
                        &payload,
                    ));
                }
            }

            if should_close {
                self.tcp_sessions.swap_remove(idx);
            } else {
                idx += 1;
            }
        }

        self.rx_frames = self.rx_frames.saturating_add(out.len() as u64);
        out
    }

    fn handle_arp(&self, frame: &[u8]) -> Option<Vec<u8>> {
        if frame.len() < ETH_HDR_LEN + 28 {
            return None;
        }
        let arp = &frame[ETH_HDR_LEN..ETH_HDR_LEN + 28];
        let htype = u16::from_be_bytes([arp[0], arp[1]]);
        let ptype = u16::from_be_bytes([arp[2], arp[3]]);
        let hlen = arp[4];
        let plen = arp[5];
        let oper = u16::from_be_bytes([arp[6], arp[7]]);
        if htype != 1 || ptype != ETH_TYPE_IPV4 || hlen != 6 || plen != 4 || oper != 1 {
            return None;
        }

        let mut sha = [0u8; 6];
        let mut spa = [0u8; 4];
        let mut tpa = [0u8; 4];
        sha.copy_from_slice(&arp[8..14]);
        spa.copy_from_slice(&arp[14..18]);
        tpa.copy_from_slice(&arp[24..28]);

        let is_gateway = tpa == NAT_GATEWAY_IP;
        let is_external_proxy = tpa != NAT_GUEST_IP
            && tpa != [0, 0, 0, 0]
            && tpa != [255, 255, 255, 255]
            && !same_nat_subnet(tpa);
        if !is_gateway && !is_external_proxy {
            return None;
        }

        let mut reply = alloc::vec![0u8; MIN_ETH_FRAME_LEN];
        reply[0..6].copy_from_slice(&sha);
        reply[6..12].copy_from_slice(&NAT_GATEWAY_MAC);
        reply[12..14].copy_from_slice(&ETH_TYPE_ARP.to_be_bytes());

        let r = &mut reply[ETH_HDR_LEN..ETH_HDR_LEN + 28];
        r[0..2].copy_from_slice(&1u16.to_be_bytes());
        r[2..4].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
        r[4] = 6;
        r[5] = 4;
        r[6..8].copy_from_slice(&2u16.to_be_bytes()); // ARP Reply
        r[8..14].copy_from_slice(&NAT_GATEWAY_MAC);
        r[14..18].copy_from_slice(&tpa);
        r[18..24].copy_from_slice(&sha);
        r[24..28].copy_from_slice(&spa);
        Some(reply)
    }

    fn handle_ipv4(&mut self, src_mac: [u8; 6], ip: &[u8], out: &mut Vec<Vec<u8>>) {
        if ip.len() < 20 {
            return;
        }
        let ver = ip[0] >> 4;
        let ihl = ((ip[0] & 0x0F) as usize) * 4;
        if ver != 4 || ihl < 20 || ip.len() < ihl {
            return;
        }
        let total_len = (u16::from_be_bytes([ip[2], ip[3]]) as usize).min(ip.len());
        if total_len < ihl {
            return;
        }
        let proto = ip[9];
        let src_ip = [ip[12], ip[13], ip[14], ip[15]];
        let dst_ip = [ip[16], ip[17], ip[18], ip[19]];
        let payload = &ip[ihl..total_len];

        match proto {
            IP_PROTO_ICMP => self.handle_icmp(src_mac, src_ip, dst_ip, payload, out),
            IP_PROTO_UDP => self.handle_udp(src_mac, src_ip, dst_ip, payload, out),
            IP_PROTO_TCP => self.handle_tcp(src_mac, src_ip, dst_ip, payload, out),
            _ => {}
        }
    }

    fn handle_icmp(
        &mut self,
        src_mac: [u8; 6],
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        icmp: &[u8],
        out: &mut Vec<Vec<u8>>,
    ) {
        if icmp.len() < 8 || icmp.len() > 1480 {
            return;
        }
        if icmp[0] != 8 || icmp[1] != 0 {
            return;
        }

        let seq = u16::from_be_bytes([icmp[6], icmp[7]]);
        let should_reply = if dst_ip == NAT_GATEWAY_IP {
            true
        } else if dst_ip != NAT_GUEST_IP
            && dst_ip[0] != 127
            && dst_ip != [255, 255, 255, 255]
            && net::is_up()
        {
            net::ping(dst_ip, seq).is_ok()
        } else {
            false
        };

        if !should_reply {
            return;
        }

        let mut reply_icmp = icmp.to_vec();
        reply_icmp[0] = 0; // Echo Reply
        reply_icmp[1] = 0;
        reply_icmp[2] = 0;
        reply_icmp[3] = 0;
        let csum = net::rfc1071_checksum(&reply_icmp);
        reply_icmp[2..4].copy_from_slice(&csum.to_be_bytes());
        out.push(self.build_ipv4_frame(src_mac, dst_ip, src_ip, IP_PROTO_ICMP, &reply_icmp));
    }

    fn handle_udp(
        &mut self,
        src_mac: [u8; 6],
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        udp: &[u8],
        out: &mut Vec<Vec<u8>>,
    ) {
        if udp.len() < 8 {
            return;
        }
        let src_port = u16::from_be_bytes([udp[0], udp[1]]);
        let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
        let udp_len = (u16::from_be_bytes([udp[4], udp[5]]) as usize).min(udp.len());
        if udp_len < 8 {
            return;
        }
        let payload = &udp[8..udp_len];

        if src_port == 68 && dst_port == 67 {
            if let Some(reply) = self.handle_dhcp(src_mac, payload) {
                out.push(reply);
            }
            return;
        }

        if dst_port == DNS_PORT {
            if let Some(dns_reply) = self.handle_dns(payload) {
                out.push(self.build_udp_frame(
                    src_mac,
                    dst_ip,
                    src_ip,
                    DNS_PORT,
                    src_port,
                    &dns_reply,
                ));
            }
            return;
        }

        if dst_port != 67
            && dst_port != DNS_PORT
            && dst_port != 0
            && dst_ip != NAT_GATEWAY_IP
            && dst_ip != NAT_GUEST_IP
            && dst_ip != [0, 0, 0, 0]
            && dst_ip != [255, 255, 255, 255]
            && dst_ip[0] != 127
            && payload.len() <= 1472
            && net::is_up()
        {
            if let Ok(reply_payload) = net::udp_exchange(dst_ip, dst_port, payload, 20) {
                if reply_payload.len() <= 1472 {
                    self.udp_proxied = self.udp_proxied.saturating_add(1);
                    out.push(self.build_udp_frame(
                        self.guest_mac,
                        dst_ip,
                        src_ip,
                        dst_port,
                        src_port,
                        &reply_payload,
                    ));
                }
            }
        }
    }

    fn handle_dhcp(&mut self, src_mac: [u8; 6], bootp: &[u8]) -> Option<Vec<u8>> {
        if bootp.len() < 244 || bootp[0] != 1 || bootp[1] != 1 || bootp[2] != 6 {
            return None;
        }
        if bootp[236..240] != DHCP_MAGIC_COOKIE {
            return None;
        }

        let mut msg_type = 0u8;
        let mut pos = 240usize;
        while pos < bootp.len() {
            let opt = bootp[pos];
            if opt == 255 {
                break;
            }
            if opt == 0 {
                pos += 1;
                continue;
            }
            if pos + 1 >= bootp.len() {
                break;
            }
            let len = bootp[pos + 1] as usize;
            if pos + 2 + len > bootp.len() {
                break;
            }
            if opt == 53 && len >= 1 {
                msg_type = bootp[pos + 2];
                break;
            }
            pos += 2 + len;
        }

        let reply_type = match msg_type {
            1 => 2u8, // DHCPDISCOVER -> DHCPOFFER
            3 => 5u8, // DHCPREQUEST  -> DHCPACK
            _ => return None,
        };

        let mut reply = alloc::vec![0u8; 300];
        reply[0] = 2; // BOOTREPLY
        reply[1] = 1; // Ethernet
        reply[2] = 6; // MAC len
        reply[4..8].copy_from_slice(&bootp[4..8]); // XID
        reply[10..12].copy_from_slice(&bootp[10..12]); // Flags
        reply[16..20].copy_from_slice(&NAT_GUEST_IP); // yiaddr
        reply[20..24].copy_from_slice(&NAT_GATEWAY_IP); // siaddr
        reply[28..34].copy_from_slice(&bootp[28..34]); // chaddr
        reply[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);

        let opts: &[u8] = &[
            53, 1, reply_type,
            54, 4, NAT_GATEWAY_IP[0], NAT_GATEWAY_IP[1], NAT_GATEWAY_IP[2], NAT_GATEWAY_IP[3],
            51, 4,
            (DHCP_LEASE_SECS >> 24) as u8,
            (DHCP_LEASE_SECS >> 16) as u8,
            (DHCP_LEASE_SECS >> 8) as u8,
            DHCP_LEASE_SECS as u8,
            1, 4, NAT_SUBNET_MASK[0], NAT_SUBNET_MASK[1], NAT_SUBNET_MASK[2], NAT_SUBNET_MASK[3],
            3, 4, NAT_GATEWAY_IP[0], NAT_GATEWAY_IP[1], NAT_GATEWAY_IP[2], NAT_GATEWAY_IP[3],
            6, 4, NAT_GATEWAY_IP[0], NAT_GATEWAY_IP[1], NAT_GATEWAY_IP[2], NAT_GATEWAY_IP[3],
            255,
        ];
        reply[240..240 + opts.len()].copy_from_slice(opts);

        let bcast = (u16::from_be_bytes([bootp[10], bootp[11]]) & 0x8000) != 0;
        let dst_mac = if bcast { [0xFF; 6] } else { src_mac };
        let dst_ip = if bcast {
            [255, 255, 255, 255]
        } else {
            NAT_GUEST_IP
        };

        Some(self.build_udp_frame(dst_mac, NAT_GATEWAY_IP, dst_ip, 67, 68, &reply))
    }

    fn handle_dns(&mut self, query: &[u8]) -> Option<Vec<u8>> {
        if query.len() < 12 {
            return None;
        }
        let flags = u16::from_be_bytes([query[2], query[3]]);
        if (flags & 0x8000) != 0 {
            return None;
        }
        let qdcount = u16::from_be_bytes([query[4], query[5]]);
        if qdcount == 0 {
            return None;
        }

        let (qname, name_end) = parse_dns_qname(query, 12)?;
        if name_end + 4 > query.len() {
            return None;
        }
        self.dns_queries = self.dns_queries.saturating_add(1);
        let qtype = u16::from_be_bytes([query[name_end], query[name_end + 1]]);
        let question_slice = &query[12..name_end + 4];
        let txid = [query[0], query[1]];
        let rd = flags & 0x0100;

        if qname.eq_ignore_ascii_case("wmos.local") || qname.eq_ignore_ascii_case("gateway.wmos") {
            if qtype == 1 || qtype == 255 {
                return Some(build_dns_a_response(txid, rd, question_slice, NAT_GATEWAY_IP));
            }
            return Some(build_dns_empty_response(txid, rd, question_slice, 0));
        }

        if net::is_up() {
            let cfg = net::config();
            let upstream_ip = if cfg.dns != [0; 4] {
                cfg.dns
            } else {
                [10, 0, 2, 3]
            };
            let upstream_port = if cfg.dns_port != 0 {
                cfg.dns_port
            } else {
                DNS_PORT
            };
            if let Ok(raw_resp) = net::udp_exchange(upstream_ip, upstream_port, query, 40) {
                if raw_resp.len() >= 12 {
                    return Some(raw_resp);
                }
            }
            if qtype == 1 {
                if let Ok(ip) = net::dns_resolve(&qname) {
                    return Some(build_dns_a_response(txid, rd, question_slice, ip));
                }
            }
        }

        Some(build_dns_empty_response(txid, rd, question_slice, 2))
    }

    fn handle_tcp(
        &mut self,
        src_mac: [u8; 6],
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        tcp: &[u8],
        out: &mut Vec<Vec<u8>>,
    ) {
        if tcp.len() < 20 {
            return;
        }
        let guest_port = u16::from_be_bytes([tcp[0], tcp[1]]);
        let remote_port = u16::from_be_bytes([tcp[2], tcp[3]]);
        let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
        let ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
        let data_off = ((tcp[12] >> 4) as usize) * 4;
        if data_off < 20 || tcp.len() < data_off {
            return;
        }
        let flags = tcp[13];
        let payload = &tcp[data_off..];
        let now = pit::ticks();

        let existing = self.tcp_sessions.iter().position(|s| {
            s.guest_ip == src_ip
                && s.guest_port == guest_port
                && s.remote_ip == dst_ip
                && s.remote_port == remote_port
        });

        if (flags & TCP_RST) != 0 {
            if let Some(idx) = existing {
                let mut s = self.tcp_sessions.swap_remove(idx);
                if let NatTcpBackend::HostProxy { sock, .. } = &mut s.backend {
                    sock.reset();
                }
            }
            return;
        }

        if (flags & TCP_SYN) != 0 && (flags & TCP_ACK) == 0 {
            if let Some(idx) = existing {
                let (state, snd_nxt, rcv_nxt, ready_syn_ack) = {
                    let s = &self.tcp_sessions[idx];
                    let ready = match &s.backend {
                        NatTcpBackend::GatewayHttp { .. } => true,
                        NatTcpBackend::HostProxy { syn_ack_sent, .. } => *syn_ack_sent,
                    };
                    (s.state, s.nat_snd_nxt, s.guest_rcv_nxt, ready)
                };
                if state == GuestTcpState::SynReceived && ready_syn_ack {
                    out.push(self.build_tcp_frame(
                        src_mac,
                        dst_ip,
                        src_ip,
                        remote_port,
                        guest_port,
                        snd_nxt.wrapping_sub(1),
                        rcv_nxt,
                        TCP_SYN | TCP_ACK,
                        &[],
                    ));
                }
                return;
            }

            if self.tcp_sessions.len() >= MAX_NAT_TCP {
                self.evict_tcp_session();
            }

            if dst_ip == NAT_GATEWAY_IP {
                if remote_port != GATEWAY_HTTP_PORT {
                    out.push(self.build_tcp_frame(
                        src_mac,
                        dst_ip,
                        src_ip,
                        remote_port,
                        guest_port,
                        0,
                        seq.wrapping_add(1),
                        TCP_RST | TCP_ACK,
                        &[],
                    ));
                    return;
                }
                let isn = self.next_isn();
                let guest_rcv_nxt = seq.wrapping_add(1);
                self.tcp_sessions.push(NatTcpSession {
                    guest_ip: src_ip,
                    guest_port,
                    remote_ip: dst_ip,
                    remote_port,
                    guest_mac: src_mac,
                    guest_rcv_nxt,
                    nat_snd_nxt: isn.wrapping_add(1),
                    state: GuestTcpState::SynReceived,
                    backend: NatTcpBackend::GatewayHttp {
                        req_buf: Vec::new(),
                        responded: false,
                    },
                    last_activity_tick: now,
                });
                self.tcp_opened = self.tcp_opened.saturating_add(1);
                out.push(self.build_tcp_frame(
                    src_mac,
                    dst_ip,
                    src_ip,
                    remote_port,
                    guest_port,
                    isn,
                    guest_rcv_nxt,
                    TCP_SYN | TCP_ACK,
                    &[],
                ));
                return;
            }

            if !net::is_up() {
                out.push(self.build_tcp_frame(
                    src_mac,
                    dst_ip,
                    src_ip,
                    remote_port,
                    guest_port,
                    0,
                    seq.wrapping_add(1),
                    TCP_RST | TCP_ACK,
                    &[],
                ));
                return;
            }

            match NatTcpSocket::open(dst_ip, remote_port) {
                Ok(sock) => {
                    let isn = self.next_isn();
                    self.tcp_sessions.push(NatTcpSession {
                        guest_ip: src_ip,
                        guest_port,
                        remote_ip: dst_ip,
                        remote_port,
                        guest_mac: src_mac,
                        guest_rcv_nxt: seq.wrapping_add(1),
                        nat_snd_nxt: isn,
                        state: GuestTcpState::SynReceived,
                        backend: NatTcpBackend::HostProxy {
                            sock,
                            syn_ack_sent: false,
                        },
                        last_activity_tick: now,
                    });
                    self.tcp_opened = self.tcp_opened.saturating_add(1);
                }
                Err(_) => {
                    out.push(self.build_tcp_frame(
                        src_mac,
                        dst_ip,
                        src_ip,
                        remote_port,
                        guest_port,
                        0,
                        seq.wrapping_add(1),
                        TCP_RST | TCP_ACK,
                        &[],
                    ));
                }
            }
            return;
        }

        let Some(idx) = existing else {
            if (flags & TCP_RST) == 0 && (flags & TCP_FIN) == 0 && !payload.is_empty() {
                out.push(self.build_tcp_frame(
                    src_mac,
                    dst_ip,
                    src_ip,
                    remote_port,
                    guest_port,
                    ack,
                    seq.wrapping_add(payload.len() as u32),
                    TCP_RST | TCP_ACK,
                    &[],
                ));
            }
            return;
        };

        let mut replies: Vec<(u8, u32, u32, &'static [u8])> = Vec::new();
        let mut remove_after = false;

        {
            let sess = &mut self.tcp_sessions[idx];
            sess.last_activity_tick = now;
            sess.guest_mac = src_mac;

            if sess.state == GuestTcpState::SynReceived
                && (flags & TCP_ACK) != 0
                && ack == sess.nat_snd_nxt
            {
                sess.state = GuestTcpState::Established;
            }

            if !payload.is_empty() {
                if seq == sess.guest_rcv_nxt {
                    sess.guest_rcv_nxt = sess.guest_rcv_nxt.wrapping_add(payload.len() as u32);
                    match &mut sess.backend {
                        NatTcpBackend::GatewayHttp { req_buf, responded } => {
                            let avail = MAX_GATEWAY_HTTP_REQ.saturating_sub(req_buf.len());
                            let take = payload.len().min(avail);
                            req_buf.extend_from_slice(&payload[..take]);
                            let header_done = contains_subslice(req_buf, b"\r\n\r\n")
                                || contains_subslice(req_buf, b"\n\n");
                            if !*responded && header_done {
                                *responded = true;
                                let data_seq = sess.nat_snd_nxt;
                                sess.nat_snd_nxt =
                                    data_seq.wrapping_add(GATEWAY_HTTP_RESPONSE.len() as u32);
                                replies.push((
                                    TCP_PSH | TCP_ACK,
                                    data_seq,
                                    sess.guest_rcv_nxt,
                                    GATEWAY_HTTP_RESPONSE,
                                ));
                                let fin_seq = sess.nat_snd_nxt;
                                sess.nat_snd_nxt = fin_seq.wrapping_add(1);
                                sess.state = GuestTcpState::FinWait;
                                replies.push((
                                    TCP_FIN | TCP_ACK,
                                    fin_seq,
                                    sess.guest_rcv_nxt,
                                    &[],
                                ));
                            } else {
                                replies.push((TCP_ACK, sess.nat_snd_nxt, sess.guest_rcv_nxt, &[]));
                            }
                        }
                        NatTcpBackend::HostProxy { sock, .. } => {
                            let _ = sock.send(payload);
                            replies.push((TCP_ACK, sess.nat_snd_nxt, sess.guest_rcv_nxt, &[]));
                        }
                    }
                } else {
                    replies.push((TCP_ACK, sess.nat_snd_nxt, sess.guest_rcv_nxt, &[]));
                }
            }

            if (flags & TCP_FIN) != 0 {
                if seq.wrapping_add(payload.len() as u32) == sess.guest_rcv_nxt {
                    sess.guest_rcv_nxt = sess.guest_rcv_nxt.wrapping_add(1);
                }
                if sess.state == GuestTcpState::FinWait {
                    replies.push((TCP_ACK, sess.nat_snd_nxt, sess.guest_rcv_nxt, &[]));
                    sess.state = GuestTcpState::Closed;
                    remove_after = true;
                } else {
                    if let NatTcpBackend::HostProxy { sock, .. } = &mut sess.backend {
                        sock.close();
                    }
                    let fin_seq = sess.nat_snd_nxt;
                    sess.nat_snd_nxt = fin_seq.wrapping_add(1);
                    replies.push((TCP_FIN | TCP_ACK, fin_seq, sess.guest_rcv_nxt, &[]));
                    sess.state = GuestTcpState::Closed;
                    remove_after = true;
                }
            }
        }

        for (rflags, rseq, rack, rpayload) in replies {
            out.push(self.build_tcp_frame(
                src_mac,
                dst_ip,
                src_ip,
                remote_port,
                guest_port,
                rseq,
                rack,
                rflags,
                rpayload,
            ));
        }

        if remove_after {
            self.tcp_sessions.swap_remove(idx);
        }
    }

    fn evict_tcp_session(&mut self) {
        if let Some(pos) = self
            .tcp_sessions
            .iter()
            .position(|s| s.state == GuestTcpState::Closed || s.state == GuestTcpState::FinWait)
        {
            let mut old = self.tcp_sessions.swap_remove(pos);
            if let NatTcpBackend::HostProxy { sock, .. } = &mut old.backend {
                sock.reset();
            }
            return;
        }
        if !self.tcp_sessions.is_empty() {
            let mut oldest_idx = 0usize;
            for i in 1..self.tcp_sessions.len() {
                if self.tcp_sessions[i].last_activity_tick
                    < self.tcp_sessions[oldest_idx].last_activity_tick
                {
                    oldest_idx = i;
                }
            }
            let mut old = self.tcp_sessions.swap_remove(oldest_idx);
            if let NatTcpBackend::HostProxy { sock, .. } = &mut old.backend {
                sock.reset();
            }
        }
    }

    fn build_ipv4_frame(
        &mut self,
        dst_mac: [u8; 6],
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        proto: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        let total_ip_len = 20 + payload.len();
        let raw_len = ETH_HDR_LEN + total_ip_len;
        let frame_len = raw_len.max(MIN_ETH_FRAME_LEN);
        let mut frame = alloc::vec![0u8; frame_len];

        frame[0..6].copy_from_slice(&dst_mac);
        frame[6..12].copy_from_slice(&NAT_GATEWAY_MAC);
        frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());

        let ip_id = self.next_ip_id();
        let ip = &mut frame[ETH_HDR_LEN..ETH_HDR_LEN + total_ip_len];
        ip[0] = 0x45;
        ip[1] = 0;
        ip[2..4].copy_from_slice(&(total_ip_len as u16).to_be_bytes());
        ip[4..6].copy_from_slice(&ip_id.to_be_bytes());
        ip[6..8].copy_from_slice(&0x4000u16.to_be_bytes());
        ip[8] = 64;
        ip[9] = proto;
        ip[10..12].copy_from_slice(&[0, 0]);
        ip[12..16].copy_from_slice(&src_ip);
        ip[16..20].copy_from_slice(&dst_ip);
        let hdr_csum = net::rfc1071_checksum(&ip[..20]);
        ip[10..12].copy_from_slice(&hdr_csum.to_be_bytes());
        ip[20..total_ip_len].copy_from_slice(payload);
        frame
    }

    fn build_udp_frame(
        &mut self,
        dst_mac: [u8; 6],
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        src_port: u16,
        dst_port: u16,
        payload: &[u8],
    ) -> Vec<u8> {
        let udp_len = 8 + payload.len();
        let mut udp = alloc::vec![0u8; udp_len];
        udp[0..2].copy_from_slice(&src_port.to_be_bytes());
        udp[2..4].copy_from_slice(&dst_port.to_be_bytes());
        udp[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
        udp[6..8].copy_from_slice(&[0, 0]);
        udp[8..udp_len].copy_from_slice(payload);
        let csum = net::pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_UDP, &udp);
        let csum_bytes = if csum == 0 {
            [0xFF, 0xFF]
        } else {
            csum.to_be_bytes()
        };
        udp[6..8].copy_from_slice(&csum_bytes);
        self.build_ipv4_frame(dst_mac, src_ip, dst_ip, IP_PROTO_UDP, &udp)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_tcp_frame(
        &mut self,
        dst_mac: [u8; 6],
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        src_port: u16,
        dst_port: u16,
        seq: u32,
        ack: u32,
        flags: u8,
        payload: &[u8],
    ) -> Vec<u8> {
        let tcp_len = 20 + payload.len();
        let mut tcp = alloc::vec![0u8; tcp_len];
        tcp[0..2].copy_from_slice(&src_port.to_be_bytes());
        tcp[2..4].copy_from_slice(&dst_port.to_be_bytes());
        tcp[4..8].copy_from_slice(&seq.to_be_bytes());
        tcp[8..12].copy_from_slice(&ack.to_be_bytes());
        tcp[12] = 0x50;
        tcp[13] = flags;
        tcp[14..16].copy_from_slice(&32768u16.to_be_bytes());
        tcp[16..18].copy_from_slice(&[0, 0]);
        tcp[18..20].copy_from_slice(&[0, 0]);
        if !payload.is_empty() {
            tcp[20..tcp_len].copy_from_slice(payload);
        }
        let csum = net::pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_TCP, &tcp);
        tcp[16..18].copy_from_slice(&csum.to_be_bytes());
        self.build_ipv4_frame(dst_mac, src_ip, dst_ip, IP_PROTO_TCP, &tcp)
    }
}

fn same_nat_subnet(ip: [u8; 4]) -> bool {
    ip[0] == NAT_GATEWAY_IP[0] && ip[1] == NAT_GATEWAY_IP[1] && ip[2] == NAT_GATEWAY_IP[2]
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn parse_dns_qname(buf: &[u8], start: usize) -> Option<(String, usize)> {
    let mut pos = start;
    let mut out = String::new();
    for _ in 0..64 {
        if pos >= buf.len() {
            return None;
        }
        let len = buf[pos] as usize;
        if len == 0 {
            return Some((out, pos + 1));
        }
        if (len & 0xC0) != 0 || pos + 1 + len > buf.len() {
            return None;
        }
        if !out.is_empty() {
            out.push('.');
        }
        for &b in &buf[pos + 1..pos + 1 + len] {
            if !b.is_ascii() {
                return None;
            }
            out.push((b as char).to_ascii_lowercase());
        }
        if out.len() > 253 {
            return None;
        }
        pos += 1 + len;
    }
    None
}

fn build_dns_a_response(txid: [u8; 2], rd: u16, question: &[u8], ip: [u8; 4]) -> Vec<u8> {
    let mut resp = Vec::with_capacity(12 + question.len() + 16);
    resp.extend_from_slice(&txid);
    resp.extend_from_slice(&(0x8080u16 | rd).to_be_bytes()); // QR=1, RA=1, RCODE=0
    resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    resp.extend_from_slice(&1u16.to_be_bytes()); // ANCOUNT=1
    resp.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    resp.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0
    resp.extend_from_slice(question);
    resp.extend_from_slice(&[0xC0, 0x0C]); // Name pointer -> offset 12
    resp.extend_from_slice(&1u16.to_be_bytes()); // TYPE=A
    resp.extend_from_slice(&1u16.to_be_bytes()); // CLASS=IN
    resp.extend_from_slice(&60u32.to_be_bytes()); // TTL=60s
    resp.extend_from_slice(&4u16.to_be_bytes()); // RDLENGTH=4
    resp.extend_from_slice(&ip);
    resp
}

fn build_dns_empty_response(txid: [u8; 2], rd: u16, question: &[u8], rcode: u16) -> Vec<u8> {
    let mut resp = Vec::with_capacity(12 + question.len());
    resp.extend_from_slice(&txid);
    resp.extend_from_slice(&(0x8080u16 | rd | (rcode & 0x0F)).to_be_bytes());
    resp.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT=1
    resp.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT=0
    resp.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT=0
    resp.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT=0
    resp.extend_from_slice(question);
    resp
}

fn build_test_ipv4_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    proto: u8,
    payload: &[u8],
) -> Vec<u8> {
    let total_ip_len = 20 + payload.len();
    let mut frame = alloc::vec![0u8; ETH_HDR_LEN + total_ip_len];
    frame[0..6].copy_from_slice(&dst_mac);
    frame[6..12].copy_from_slice(&src_mac);
    frame[12..14].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    let ip = &mut frame[ETH_HDR_LEN..];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&(total_ip_len as u16).to_be_bytes());
    ip[8] = 64;
    ip[9] = proto;
    ip[12..16].copy_from_slice(&src_ip);
    ip[16..20].copy_from_slice(&dst_ip);
    let csum = net::rfc1071_checksum(&ip[..20]);
    ip[10..12].copy_from_slice(&csum.to_be_bytes());
    ip[20..].copy_from_slice(payload);
    frame
}

fn build_test_udp_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Vec<u8> {
    let udp_len = 8 + payload.len();
    let mut udp = alloc::vec![0u8; udp_len];
    udp[0..2].copy_from_slice(&src_port.to_be_bytes());
    udp[2..4].copy_from_slice(&dst_port.to_be_bytes());
    udp[4..6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    udp[8..].copy_from_slice(payload);
    let csum = net::pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_UDP, &udp);
    let csum_bytes = if csum == 0 {
        [0xFF, 0xFF]
    } else {
        csum.to_be_bytes()
    };
    udp[6..8].copy_from_slice(&csum_bytes);
    build_test_ipv4_frame(src_mac, dst_mac, src_ip, dst_ip, IP_PROTO_UDP, &udp)
}

#[allow(clippy::too_many_arguments)]
fn build_test_tcp_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) -> Vec<u8> {
    let mut tcp = alloc::vec![0u8; 20 + payload.len()];
    tcp[0..2].copy_from_slice(&src_port.to_be_bytes());
    tcp[2..4].copy_from_slice(&dst_port.to_be_bytes());
    tcp[4..8].copy_from_slice(&seq.to_be_bytes());
    tcp[8..12].copy_from_slice(&ack.to_be_bytes());
    tcp[12] = 0x50;
    tcp[13] = flags;
    tcp[14..16].copy_from_slice(&32768u16.to_be_bytes());
    tcp[20..].copy_from_slice(payload);
    let csum = net::pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_TCP, &tcp);
    tcp[16..18].copy_from_slice(&csum.to_be_bytes());
    build_test_ipv4_frame(src_mac, dst_mac, src_ip, dst_ip, IP_PROTO_TCP, &tcp)
}

fn verify_ipv4_frame(frame: &[u8], expected_proto: u8) -> Option<([u8; 4], [u8; 4], &[u8])> {
    if frame.len() < ETH_HDR_LEN + 20 {
        return None;
    }
    if u16::from_be_bytes([frame[12], frame[13]]) != ETH_TYPE_IPV4 {
        return None;
    }
    let ip = &frame[ETH_HDR_LEN..];
    let ihl = ((ip[0] & 0x0F) as usize) * 4;
    if (ip[0] >> 4) != 4 || ihl < 20 || ip.len() < ihl || ip[9] != expected_proto {
        return None;
    }
    if net::rfc1071_checksum(&ip[..ihl]) != 0 {
        return None;
    }
    let total_len = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    if total_len < ihl || total_len > ip.len() {
        return None;
    }
    let src_ip = [ip[12], ip[13], ip[14], ip[15]];
    let dst_ip = [ip[16], ip[17], ip[18], ip[19]];
    Some((src_ip, dst_ip, &ip[ihl..total_len]))
}

/// Self-tests ARP, DHCP, ICMP Echo, UDP DNS (`wmos.local`), and local TCP+HTTP (`10.0.20.1:80`).
pub fn microvm_nat_selftest() -> bool {
    let guest_mac = DEFAULT_GUEST_MAC;
    let mut nat = MicroVmNat::with_guest_mac(guest_mac);

    // 1. ARP request for 10.0.20.1 -> ARP reply with NAT_GATEWAY_MAC.
    let mut arp_req = alloc::vec![0u8; 42];
    arp_req[0..6].fill(0xFF);
    arp_req[6..12].copy_from_slice(&guest_mac);
    arp_req[12..14].copy_from_slice(&ETH_TYPE_ARP.to_be_bytes());
    arp_req[14..16].copy_from_slice(&1u16.to_be_bytes());
    arp_req[16..18].copy_from_slice(&ETH_TYPE_IPV4.to_be_bytes());
    arp_req[18] = 6;
    arp_req[19] = 4;
    arp_req[20..22].copy_from_slice(&1u16.to_be_bytes());
    arp_req[22..28].copy_from_slice(&guest_mac);
    arp_req[28..32].copy_from_slice(&NAT_GUEST_IP);
    arp_req[38..42].copy_from_slice(&NAT_GATEWAY_IP);
    let arp_out = nat.handle_guest_frame(&arp_req);
    let arp_ok = arp_out.len() == 1
        && nat.guest_mac() == guest_mac
        && arp_out[0].len() >= 42
        && u16::from_be_bytes([arp_out[0][12], arp_out[0][13]]) == ETH_TYPE_ARP
        && u16::from_be_bytes([arp_out[0][20], arp_out[0][21]]) == 2
        && arp_out[0][22..28] == NAT_GATEWAY_MAC
        && arp_out[0][28..32] == NAT_GATEWAY_IP
        && arp_out[0][32..38] == guest_mac
        && arp_out[0][38..42] == NAT_GUEST_IP;

    // 2. DHCP DISCOVER -> OFFER & DHCP REQUEST -> ACK.
    let make_dhcp_req = |msg_type: u8| -> Vec<u8> {
        let mut bootp = alloc::vec![0u8; 256];
        bootp[0] = 1;
        bootp[1] = 1;
        bootp[2] = 6;
        bootp[4..8].copy_from_slice(&0x574D_6400u32.to_be_bytes());
        bootp[28..34].copy_from_slice(&guest_mac);
        bootp[236..240].copy_from_slice(&DHCP_MAGIC_COOKIE);
        bootp[240] = 53;
        bootp[241] = 1;
        bootp[242] = msg_type;
        bootp[243] = 255;
        build_test_udp_frame(
            guest_mac,
            [0xFF; 6],
            [0, 0, 0, 0],
            [255, 255, 255, 255],
            68,
            67,
            &bootp,
        )
    };
    let check_dhcp = |replies: &[Vec<u8>], want_type: u8| -> bool {
        if replies.len() != 1 {
            return false;
        }
        let Some((sip, dip, udp)) = verify_ipv4_frame(&replies[0], IP_PROTO_UDP) else {
            return false;
        };
        if sip != NAT_GATEWAY_IP
            || udp.len() < 8 + 244
            || net::pseudo_header_checksum(sip, dip, IP_PROTO_UDP, udp) != 0
            || u16::from_be_bytes([udp[0], udp[1]]) != 67
            || u16::from_be_bytes([udp[2], udp[3]]) != 68
        {
            return false;
        }
        let bp = &udp[8..];
        bp[0] == 2
            && bp[16..20] == NAT_GUEST_IP
            && bp[20..24] == NAT_GATEWAY_IP
            && bp[236..240] == DHCP_MAGIC_COOKIE
            && bp[240] == 53
            && bp[241] == 1
            && bp[242] == want_type
    };
    let dhcp_offer = nat.handle_guest_frame(&make_dhcp_req(1));
    let dhcp_ack = nat.handle_guest_frame(&make_dhcp_req(3));
    let dhcp_ok = check_dhcp(&dhcp_offer, 2) && check_dhcp(&dhcp_ack, 5);

    // 3. ICMP Echo Request to 10.0.20.1 -> Echo Reply with valid checksums.
    let mut icmp_req = alloc::vec![0u8; 16];
    icmp_req[0] = 8;
    icmp_req[4..6].copy_from_slice(&0x1234u16.to_be_bytes());
    icmp_req[6..8].copy_from_slice(&0x0007u16.to_be_bytes());
    icmp_req[8..16].copy_from_slice(b"WMOS-NAT");
    let icmp_csum = net::rfc1071_checksum(&icmp_req);
    icmp_req[2..4].copy_from_slice(&icmp_csum.to_be_bytes());
    let icmp_frame = build_test_ipv4_frame(
        guest_mac,
        NAT_GATEWAY_MAC,
        NAT_GUEST_IP,
        NAT_GATEWAY_IP,
        IP_PROTO_ICMP,
        &icmp_req,
    );
    let icmp_out = nat.handle_guest_frame(&icmp_frame);
    let icmp_ok = icmp_out.len() == 1
        && verify_ipv4_frame(&icmp_out[0], IP_PROTO_ICMP)
            .map(|(sip, dip, icmp)| {
                sip == NAT_GATEWAY_IP
                    && dip == NAT_GUEST_IP
                    && icmp.len() == 16
                    && icmp[0] == 0
                    && icmp[1] == 0
                    && net::rfc1071_checksum(icmp) == 0
                    && u16::from_be_bytes([icmp[4], icmp[5]]) == 0x1234
                    && u16::from_be_bytes([icmp[6], icmp[7]]) == 0x0007
                    && &icmp[8..16] == b"WMOS-NAT"
            })
            .unwrap_or(false);

    // 4. UDP DNS query for wmos.local -> A record 10.0.20.1.
    let dns_query: [u8; 28] = [
        0x57, 0x4D, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x04, b'w', b'm', b'o', b's', 0x05, b'l', b'o', b'c', b'a', b'l', 0x00,
        0x00, 0x01, 0x00, 0x01,
    ];
    let dns_frame = build_test_udp_frame(
        guest_mac,
        NAT_GATEWAY_MAC,
        NAT_GUEST_IP,
        NAT_GATEWAY_IP,
        54321,
        DNS_PORT,
        &dns_query,
    );
    let dns_out = nat.handle_guest_frame(&dns_frame);
    let dns_ok = dns_out.len() == 1
        && verify_ipv4_frame(&dns_out[0], IP_PROTO_UDP)
            .map(|(sip, dip, udp)| {
                if sip != NAT_GATEWAY_IP
                    || dip != NAT_GUEST_IP
                    || udp.len() < 8 + 28 + 16
                    || net::pseudo_header_checksum(sip, dip, IP_PROTO_UDP, udp) != 0
                    || u16::from_be_bytes([udp[0], udp[1]]) != DNS_PORT
                    || u16::from_be_bytes([udp[2], udp[3]]) != 54321
                {
                    return false;
                }
                let dns = &udp[8..];
                dns[0] == 0x57
                    && dns[1] == 0x4D
                    && (dns[2] & 0x80) != 0
                    && (dns[3] & 0x0F) == 0
                    && u16::from_be_bytes([dns[6], dns[7]]) == 1
                    && dns[dns.len() - 4..] == NAT_GATEWAY_IP
            })
            .unwrap_or(false);

    // 5. TCP 3-way handshake + HTTP GET / against 10.0.20.1:80 -> HTTP/1.1 200 OK + FIN.
    let gport = 41234u16;
    let gseq0 = 0x0100_0000u32;
    let syn = build_test_tcp_frame(
        guest_mac,
        NAT_GATEWAY_MAC,
        NAT_GUEST_IP,
        NAT_GATEWAY_IP,
        gport,
        GATEWAY_HTTP_PORT,
        gseq0,
        0,
        TCP_SYN,
        &[],
    );
    let syn_out = nat.handle_guest_frame(&syn);
    let mut tcp_http_ok = false;
    if syn_out.len() == 1 {
        if let Some((sip, dip, tcp)) = verify_ipv4_frame(&syn_out[0], IP_PROTO_TCP) {
            if sip == NAT_GATEWAY_IP
                && dip == NAT_GUEST_IP
                && tcp.len() >= 20
                && net::pseudo_header_checksum(sip, dip, IP_PROTO_TCP, tcp) == 0
                && (tcp[13] & (TCP_SYN | TCP_ACK)) == (TCP_SYN | TCP_ACK)
            {
                let srv_isn = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
                let srv_ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
                if srv_ack == gseq0.wrapping_add(1) {
                    let ack3 = build_test_tcp_frame(
                        guest_mac,
                        NAT_GATEWAY_MAC,
                        NAT_GUEST_IP,
                        NAT_GATEWAY_IP,
                        gport,
                        GATEWAY_HTTP_PORT,
                        gseq0.wrapping_add(1),
                        srv_isn.wrapping_add(1),
                        TCP_ACK,
                        &[],
                    );
                    let _ = nat.handle_guest_frame(&ack3);

                    let req = b"GET / HTTP/1.1\r\nHost: wmos.local\r\n\r\n";
                    let get_seg = build_test_tcp_frame(
                        guest_mac,
                        NAT_GATEWAY_MAC,
                        NAT_GUEST_IP,
                        NAT_GATEWAY_IP,
                        gport,
                        GATEWAY_HTTP_PORT,
                        gseq0.wrapping_add(1),
                        srv_isn.wrapping_add(1),
                        TCP_PSH | TCP_ACK,
                        req,
                    );
                    let resp_frames = nat.handle_guest_frame(&get_seg);
                    let mut http_bytes = Vec::new();
                    let mut got_fin = false;
                    let mut all_csum_ok = !resp_frames.is_empty();
                    let mut last_srv_end = srv_isn.wrapping_add(1);
                    for rf in &resp_frames {
                        if let Some((rsip, rdip, rtcp)) = verify_ipv4_frame(rf, IP_PROTO_TCP) {
                            if rsip != NAT_GATEWAY_IP
                                || rdip != NAT_GUEST_IP
                                || rtcp.len() < 20
                                || net::pseudo_header_checksum(rsip, rdip, IP_PROTO_TCP, rtcp) != 0
                            {
                                all_csum_ok = false;
                                break;
                            }
                            let doff = ((rtcp[12] >> 4) as usize) * 4;
                            let rseq = u32::from_be_bytes([rtcp[4], rtcp[5], rtcp[6], rtcp[7]]);
                            let rpayload = &rtcp[doff..];
                            http_bytes.extend_from_slice(rpayload);
                            last_srv_end = rseq.wrapping_add(rpayload.len() as u32);
                            if (rtcp[13] & TCP_FIN) != 0 {
                                got_fin = true;
                                last_srv_end = last_srv_end.wrapping_add(1);
                            }
                        } else {
                            all_csum_ok = false;
                            break;
                        }
                    }

                    let fin_seg = build_test_tcp_frame(
                        guest_mac,
                        NAT_GATEWAY_MAC,
                        NAT_GUEST_IP,
                        NAT_GATEWAY_IP,
                        gport,
                        GATEWAY_HTTP_PORT,
                        gseq0.wrapping_add(1 + req.len() as u32),
                        last_srv_end,
                        TCP_FIN | TCP_ACK,
                        &[],
                    );
                    let fin_ack = nat.handle_guest_frame(&fin_seg);
                    let close_ok = fin_ack.len() == 1
                        && verify_ipv4_frame(&fin_ack[0], IP_PROTO_TCP)
                            .map(|(_, _, t)| (t[13] & TCP_ACK) != 0)
                            .unwrap_or(false);

                    tcp_http_ok = all_csum_ok
                        && got_fin
                        && close_ok
                        && contains_subslice(&http_bytes, b"HTTP/1.1 200 OK")
                        && contains_subslice(&http_bytes, b"WMOS MicroVM NAT Gateway Ready");
                }
            }
        }
    }

    let stats = nat.stats();
    let stats_ok = stats.tx_frames >= 5
        && stats.rx_frames >= 5
        && stats.dns_queries >= 1
        && stats.tcp_opened >= 1;

    let ok = arp_ok && dhcp_ok && icmp_ok && dns_ok && tcp_http_ok && stats_ok;
    if ok {
        serial_println!(
            "[wmos] microvm_nat selftest ok arp=ok dhcp=ok icmp=ok dns=ok tcp_http=ok"
        );
    } else {
        serial_println!(
            "[wmos] microvm_nat selftest fail arp={} dhcp={} icmp={} dns={} tcp_http={} stats={}",
            arp_ok,
            dhcp_ok,
            icmp_ok,
            dns_ok,
            tcp_http_ok,
            stats_ok
        );
    }
    ok
}
