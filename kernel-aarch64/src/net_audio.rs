//! Wave 2 (`v87.0.0`) Native ARM64 Network Stack (`wmos_core::net_proto` over VirtIO-Net)
//! + HTTP/1.1 Fetch/Browser Client + Pure-Integer 48 kHz PCM Audio Synthesizer & Mixer.
//!
//! 100% Rust Stable `#![no_std]` (`alloc`), pure integer arithmetic throughout, zero `unsafe`
//! blocks, strictly bounded non-blocking VirtIO-Net RX polling, and full RFC 1071 / RFC 826 /
//! RFC 791 / RFC 792 / RFC 768 / RFC 1035 / RFC 793 / RFC 9112 wire codecs.
#![allow(dead_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicU16, AtomicU64, Ordering};

use wmos_core::net_proto::{
    checksum_accumulate, checksum_finish, rfc1071_checksum, verify_rfc1071_checksum, ArpPacket,
    EthHdr, IcmpEcho, Ipv4Hdr, UdpHdr, ARP_OP_REPLY, ARP_OP_REQUEST, ARP_PACKET_LEN, ETH_HDR_LEN,
    ETH_TYPE_ARP, ETH_TYPE_IPV4, ICMP_TYPE_ECHO_REPLY, ICMP_TYPE_ECHO_REQUEST, IPV4_MIN_HDR_LEN,
    IP_PROTO_ICMP, IP_PROTO_TCP, IP_PROTO_UDP, UDP_HDR_LEN,
};
use wmos_core::shared_stack::{
    BlockRead512, CoreFat32Volume, CoreHttpCodec, CoreMediaCodec, CorePngHeader, CoreWavHeader,
};

use crate::alloc_heap;
use crate::gic;
use crate::vfs;
use crate::virtio_blk;
use crate::virtio_net;

// ---------------------------------------------------------------------------
// 1. Public Contract Types & Constants
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArmHttpResponse {
    pub status_code: u16,
    pub title: String,
    pub content_type: String,
    pub body: String,
    pub elapsed_ms: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmAudioTrack {
    pub title: &'static str,
    pub artist: &'static str,
    pub duration_sec: u32,
    pub bpm: u16,
}

/// Parsed URL components produced by [`parse_url`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// Decoded TCP header fields (RFC 793, 20-byte minimum header).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TcpSegmentHdr {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq: u32,
    pub ack: u32,
    pub data_offset_words: u8,
    pub flags: u8,
    pub window: u16,
    pub checksum: u16,
    pub urgent_ptr: u16,
}

/// Live ARM64 network telemetry snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmNetStats {
    pub link_up: bool,
    pub mac: [u8; 6],
    pub local_ip: [u8; 4],
    pub gateway_ip: [u8; 4],
    pub dns_ip: [u8; 4],
    pub tx_packets: u64,
    pub rx_packets: u64,
}

pub const TCP_MIN_HDR_LEN: usize = 20;
pub const TCP_FLAG_FIN: u8 = 0x01;
pub const TCP_FLAG_SYN: u8 = 0x02;
pub const TCP_FLAG_RST: u8 = 0x04;
pub const TCP_FLAG_PSH: u8 = 0x08;
pub const TCP_FLAG_ACK: u8 = 0x10;

pub const DNS_PORT: u16 = 53;
pub const HTTP_DEFAULT_PORT: u16 = 80;
pub const HTTPS_DEFAULT_PORT: u16 = 443;

pub const DEFAULT_LOCAL_IP: [u8; 4] = [10, 0, 2, 15];
pub const DEFAULT_GATEWAY_IP: [u8; 4] = [10, 0, 2, 2];
pub const DEFAULT_DNS_IP: [u8; 4] = [10, 0, 2, 3];
const DEFAULT_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
const BROADCAST_MAC: [u8; 6] = [0xFF; 6];
const GATEWAY_FALLBACK_MAC: [u8; 6] = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x02];

// Strictly bounded VirtIO-Net poll limits (never spin infinitely when no gateway responds).
const MAX_ARP_POLL_ITERS: usize = 256;
const MAX_DNS_POLL_ITERS: usize = 512;
const MAX_ICMP_POLL_ITERS: usize = 1536;
const MAX_TCP_HANDSHAKE_POLL_ITERS: usize = 512;
const MAX_HTTP_RX_POLL_ITERS: usize = 1024;
const MAX_HTTP_RESPONSE_BYTES: usize = 16 * 1024;
const MAX_DNS_POINTER_HOPS: usize = 32;

const RX_SCRATCH_LEN: usize = 1600;

static NEXT_IP_ID: AtomicU16 = AtomicU16::new(0x4100);
static NEXT_ICMP_SEQ: AtomicU16 = AtomicU16::new(1);
static NEXT_EPHEMERAL_PORT: AtomicU16 = AtomicU16::new(49_152);
static NEXT_DNS_TX_ID: AtomicU16 = AtomicU16::new(0x574D);
static NET_TX_PACKETS: AtomicU64 = AtomicU64::new(0);
static NET_RX_PACKETS: AtomicU64 = AtomicU64::new(0);

#[inline]
fn alloc_ip_id() -> u16 {
    NEXT_IP_ID.fetch_add(1, Ordering::Relaxed)
}

#[inline]
fn alloc_icmp_seq() -> u16 {
    NEXT_ICMP_SEQ.fetch_add(1, Ordering::Relaxed)
}

#[inline]
fn alloc_ephemeral_port() -> u16 {
    let raw = NEXT_EPHEMERAL_PORT.fetch_add(1, Ordering::Relaxed);
    49_152u16.wrapping_add(raw % 16_384)
}

#[inline]
fn alloc_dns_tx_id() -> u16 {
    NEXT_DNS_TX_ID.fetch_add(1, Ordering::Relaxed)
}

/// Returns live ARM64 network interface configuration and packet counters.
pub fn net_stats() -> ArmNetStats {
    let nic = virtio_net::info();
    ArmNetStats {
        link_up: nic.is_some(),
        mac: nic.map(|n| n.mac).unwrap_or(DEFAULT_MAC),
        local_ip: DEFAULT_LOCAL_IP,
        gateway_ip: DEFAULT_GATEWAY_IP,
        dns_ip: DEFAULT_DNS_IP,
        tx_packets: NET_TX_PACKETS.load(Ordering::Relaxed),
        rx_packets: NET_RX_PACKETS.load(Ordering::Relaxed),
    }
}

fn send_eth_tracked(frame: &[u8]) -> bool {
    let ok = virtio_net::send_frame(frame);
    if ok {
        NET_TX_PACKETS.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

fn poll_rx_tracked(buf: &mut [u8]) -> Option<usize> {
    let n = virtio_net::poll_rx(buf)?;
    NET_RX_PACKETS.fetch_add(1, Ordering::Relaxed);
    Some(n)
}

// ---------------------------------------------------------------------------
// 2. Wire Codecs: Ethernet + ARP + IPv4 + ICMP + UDP + TCP
// ---------------------------------------------------------------------------

/// Builds a 42-byte Ethernet + ARP Who-Has request frame using `wmos_core::net_proto`.
pub fn build_arp_who_has_frame(
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    target_ip: [u8; 4],
) -> Vec<u8> {
    let eth = EthHdr::new(BROADCAST_MAC, src_mac, ETH_TYPE_ARP);
    let arp = ArpPacket::request(src_mac, src_ip, target_ip);
    let mut frame = vec![0u8; ETH_HDR_LEN + ARP_PACKET_LEN];
    let _ = eth.encode(&mut frame[..ETH_HDR_LEN]);
    let _ = arp.encode(&mut frame[ETH_HDR_LEN..]);
    frame
}

/// Builds a 42-byte Ethernet + ARP Reply frame using `wmos_core::net_proto`.
pub fn build_arp_reply_frame(
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_mac: [u8; 6],
    dst_ip: [u8; 4],
) -> Vec<u8> {
    let eth = EthHdr::new(dst_mac, src_mac, ETH_TYPE_ARP);
    let arp = ArpPacket::reply(src_mac, src_ip, dst_mac, dst_ip);
    let mut frame = vec![0u8; ETH_HDR_LEN + ARP_PACKET_LEN];
    let _ = eth.encode(&mut frame[..ETH_HDR_LEN]);
    let _ = arp.encode(&mut frame[ETH_HDR_LEN..]);
    frame
}

/// Parses an Ethernet + ARP Reply frame via `wmos_core::net_proto`.
pub fn parse_arp_reply_frame(frame: &[u8]) -> Option<ArpPacket> {
    let (eth, payload) = EthHdr::parse(frame).ok()?;
    if eth.ethertype != ETH_TYPE_ARP {
        return None;
    }
    let arp = ArpPacket::parse(payload).ok()?;
    if arp.oper != ARP_OP_REPLY {
        return None;
    }
    Some(arp)
}

/// Encapsulates an IPv4 transport payload inside Ethernet II + IPv4 headers with RFC 1071 checksum.
fn build_eth_ipv4_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    protocol: u8,
    ip_id: u16,
    l4_payload: &[u8],
) -> Option<Vec<u8>> {
    let payload_len = u16::try_from(l4_payload.len()).ok()?;
    let ip_hdr = Ipv4Hdr::new(src_ip, dst_ip, protocol, payload_len, ip_id, 64).ok()?;
    let eth_hdr = EthHdr::new(dst_mac, src_mac, ETH_TYPE_IPV4);
    let total_len = ETH_HDR_LEN
        .checked_add(IPV4_MIN_HDR_LEN)?
        .checked_add(l4_payload.len())?;
    let mut frame = vec![0u8; total_len];
    eth_hdr.encode(&mut frame[..ETH_HDR_LEN]).ok()?;
    ip_hdr
        .encode(&mut frame[ETH_HDR_LEN..ETH_HDR_LEN + IPV4_MIN_HDR_LEN])
        .ok()?;
    frame[ETH_HDR_LEN + IPV4_MIN_HDR_LEN..].copy_from_slice(l4_payload);
    Some(frame)
}

/// Builds a complete Ethernet + IPv4 + UDP datagram frame with RFC 1071 IPv4 and UDP checksums.
#[allow(clippy::too_many_arguments)]
pub fn build_udp_ipv4_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Option<Vec<u8>> {
    let udp_payload_len = u16::try_from(payload.len()).ok()?;
    let udp_hdr = UdpHdr::new(src_port, dst_port, udp_payload_len).ok()?;
    let udp_total = UDP_HDR_LEN.checked_add(payload.len())?;
    let mut udp_buf = vec![0u8; udp_total];
    udp_hdr
        .encode_ipv4(src_ip, dst_ip, payload, &mut udp_buf)
        .ok()?;
    build_eth_ipv4_frame(
        src_mac,
        dst_mac,
        src_ip,
        dst_ip,
        IP_PROTO_UDP,
        alloc_ip_id(),
        &udp_buf,
    )
}

/// Parses and checksum-verifies an Ethernet + IPv4 + UDP frame.
pub fn parse_udp_ipv4_frame(frame: &[u8]) -> Option<(Ipv4Hdr, UdpHdr, &[u8])> {
    let (eth, eth_payload) = EthHdr::parse(frame).ok()?;
    if eth.ethertype != ETH_TYPE_IPV4 {
        return None;
    }
    let (ip, ip_payload) = Ipv4Hdr::parse(eth_payload).ok()?;
    if ip.protocol != IP_PROTO_UDP {
        return None;
    }
    let (udp, udp_payload) = UdpHdr::parse_and_verify_ipv4(ip.src_ip, ip.dst_ip, ip_payload).ok()?;
    Some((ip, udp, udp_payload))
}

/// Computes the RFC 793 / RFC 1071 TCP checksum over the IPv4 pseudo-header and TCP segment bytes.
pub fn compute_tcp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], tcp_segment: &[u8]) -> Option<u16> {
    if tcp_segment.len() < TCP_MIN_HDR_LEN {
        return None;
    }
    let tcp_len = u16::try_from(tcp_segment.len()).ok()?;
    let mut pseudo = [0u8; 12];
    pseudo[0..4].copy_from_slice(&src_ip);
    pseudo[4..8].copy_from_slice(&dst_ip);
    pseudo[8] = 0;
    pseudo[9] = IP_PROTO_TCP;
    pseudo[10..12].copy_from_slice(&tcp_len.to_be_bytes());

    let sum = checksum_accumulate(0, &pseudo);
    // Accumulate header before checksum field (bytes 0..16), zeroed checksum (bytes 16..18),
    // and remainder starting at urgent pointer (bytes 18..). All prefix slices have even length.
    let sum = checksum_accumulate(sum, &tcp_segment[..16]);
    let sum = checksum_accumulate(sum, &[0u8, 0u8]);
    let sum = checksum_accumulate(sum, &tcp_segment[18..]);
    Some(checksum_finish(sum))
}

/// Encodes a TCP header + optional payload with a valid RFC 1071 IPv4 pseudo-header checksum.
#[allow(clippy::too_many_arguments)]
pub fn build_tcp_segment(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    payload: &[u8],
) -> Option<Vec<u8>> {
    let total_len = TCP_MIN_HDR_LEN.checked_add(payload.len())?;
    let _ = u16::try_from(total_len).ok()?;
    let mut seg = vec![0u8; total_len];
    seg[0..2].copy_from_slice(&src_port.to_be_bytes());
    seg[2..4].copy_from_slice(&dst_port.to_be_bytes());
    seg[4..8].copy_from_slice(&seq.to_be_bytes());
    seg[8..12].copy_from_slice(&ack.to_be_bytes());
    seg[12] = 5u8 << 4; // Data offset = 5 words (20 bytes)
    seg[13] = flags;
    seg[14..16].copy_from_slice(&window.to_be_bytes());
    seg[16..18].copy_from_slice(&0u16.to_be_bytes());
    seg[18..20].copy_from_slice(&0u16.to_be_bytes());
    seg[TCP_MIN_HDR_LEN..].copy_from_slice(payload);

    let csum = compute_tcp_checksum(src_ip, dst_ip, &seg)?;
    seg[16..18].copy_from_slice(&csum.to_be_bytes());
    Some(seg)
}

/// Parses and checksum-verifies a TCP segment against its IPv4 pseudo-header.
pub fn parse_tcp_segment<'a>(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    seg: &'a [u8],
) -> Option<(TcpSegmentHdr, &'a [u8])> {
    if seg.len() < TCP_MIN_HDR_LEN {
        return None;
    }
    let data_offset_words = seg[12] >> 4;
    let hdr_len = (data_offset_words as usize) * 4;
    if data_offset_words < 5 || hdr_len > seg.len() {
        return None;
    }
    let rx_csum = u16::from_be_bytes([seg[16], seg[17]]);
    let expected = compute_tcp_checksum(src_ip, dst_ip, seg)?;
    if rx_csum != expected {
        return None;
    }
    let hdr = TcpSegmentHdr {
        src_port: u16::from_be_bytes([seg[0], seg[1]]),
        dst_port: u16::from_be_bytes([seg[2], seg[3]]),
        seq: u32::from_be_bytes([seg[4], seg[5], seg[6], seg[7]]),
        ack: u32::from_be_bytes([seg[8], seg[9], seg[10], seg[11]]),
        data_offset_words,
        flags: seg[13],
        window: u16::from_be_bytes([seg[14], seg[15]]),
        checksum: rx_csum,
        urgent_ptr: u16::from_be_bytes([seg[18], seg[19]]),
    };
    Some((hdr, &seg[hdr_len..]))
}

/// Builds a complete Ethernet + IPv4 + TCP SYN frame.
#[allow(clippy::too_many_arguments)]
pub fn build_tcp_syn_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    isn: u32,
) -> Option<Vec<u8>> {
    let seg = build_tcp_segment(
        src_ip,
        dst_ip,
        src_port,
        dst_port,
        isn,
        0,
        TCP_FLAG_SYN,
        32_768,
        &[],
    )?;
    build_eth_ipv4_frame(
        src_mac,
        dst_mac,
        src_ip,
        dst_ip,
        IP_PROTO_TCP,
        alloc_ip_id(),
        &seg,
    )
}

/// Builds a complete Ethernet + IPv4 + TCP ACK (or PSH+ACK / FIN+ACK) frame.
#[allow(clippy::too_many_arguments)]
pub fn build_tcp_ack_frame(
    src_mac: [u8; 6],
    dst_mac: [u8; 6],
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq: u32,
    ack: u32,
    extra_flags: u8,
    payload: &[u8],
) -> Option<Vec<u8>> {
    let seg = build_tcp_segment(
        src_ip,
        dst_ip,
        src_port,
        dst_port,
        seq,
        ack,
        TCP_FLAG_ACK | extra_flags,
        32_768,
        payload,
    )?;
    build_eth_ipv4_frame(
        src_mac,
        dst_mac,
        src_ip,
        dst_ip,
        IP_PROTO_TCP,
        alloc_ip_id(),
        &seg,
    )
}

/// Parses and checksum-verifies an Ethernet + IPv4 + TCP frame.
pub fn parse_tcp_ipv4_frame(frame: &[u8]) -> Option<(Ipv4Hdr, TcpSegmentHdr, &[u8])> {
    let (eth, eth_payload) = EthHdr::parse(frame).ok()?;
    if eth.ethertype != ETH_TYPE_IPV4 {
        return None;
    }
    let (ip, ip_payload) = Ipv4Hdr::parse(eth_payload).ok()?;
    if ip.protocol != IP_PROTO_TCP {
        return None;
    }
    let (tcp, tcp_payload) = parse_tcp_segment(ip.src_ip, ip.dst_ip, ip_payload)?;
    Some((ip, tcp, tcp_payload))
}

/// Replies to an incoming ARP Who-Has packet targeting our guest IPv4 address.
fn maybe_reply_arp(rx_frame: &[u8], local_mac: [u8; 6], local_ip: [u8; 4]) {
    if let Some(arp) = virtio_net::parse_arp_frame(rx_frame) {
        if arp.opcode == ARP_OP_REQUEST && arp.target_ip == local_ip {
            let reply = build_arp_reply_frame(local_mac, local_ip, arp.sender_mac, arp.sender_ip);
            let _ = send_eth_tracked(&reply);
        }
    }
}

/// Resolves next-hop MAC address via a strictly bounded ARP exchange over VirtIO-Net.
fn resolve_next_hop_mac(local_mac: [u8; 6], local_ip: [u8; 4], dst_ip: [u8; 4]) -> [u8; 6] {
    let next_hop = if dst_ip[0] == local_ip[0] && dst_ip[1] == local_ip[1] && dst_ip[2] == local_ip[2] {
        dst_ip
    } else {
        DEFAULT_GATEWAY_IP
    };

    let mut arp_buf = [0u8; virtio_net::ARP_FRAME_LEN];
    if let Some(len) = virtio_net::build_arp_request(local_mac, local_ip, next_hop, &mut arp_buf) {
        let _ = send_eth_tracked(&arp_buf[..len]);
    }

    let mut rx_buf = [0u8; RX_SCRATCH_LEN];
    for _ in 0..MAX_ARP_POLL_ITERS {
        if let Some(n) = poll_rx_tracked(&mut rx_buf) {
            if let Some(rep) = parse_arp_reply_frame(&rx_buf[..n]) {
                if rep.spa == next_hop {
                    return rep.sha;
                }
            }
            maybe_reply_arp(&rx_buf[..n], local_mac, local_ip);
        } else {
            core::hint::spin_loop();
        }
    }

    GATEWAY_FALLBACK_MAC
}

// ---------------------------------------------------------------------------
// 3. RFC 1035 DNS Query Codec & A-Record Parser
// ---------------------------------------------------------------------------

/// Builds an RFC 1035 standard recursive DNS `A` (`IN`) query message for `domain`.
pub fn build_dns_query(domain: &str, tx_id: u16) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(64);

    // 12-byte RFC 1035 header
    pkt.extend_from_slice(&tx_id.to_be_bytes());
    pkt.extend_from_slice(&0x0100u16.to_be_bytes()); // Flags: standard query, RD=1
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT = 0

    // QNAME labels (each <= 63 octets, terminated by 0x00 root label)
    let trimmed = domain.trim().trim_matches('.');
    for label in trimmed.split('.') {
        if label.is_empty() {
            continue;
        }
        let bytes = label.as_bytes();
        let take = bytes.len().min(63);
        pkt.push(take as u8);
        pkt.extend_from_slice(&bytes[..take]);
    }
    pkt.push(0); // Root terminator

    pkt.extend_from_slice(&1u16.to_be_bytes()); // QTYPE = A (1)
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QCLASS = IN (1)
    pkt
}

/// Skips an RFC 1035 domain name (supporting uncompressed labels and `0xC0` compression pointers)
/// with a strict hop/step bound so malformed or cyclic packets never loop infinitely.
fn skip_dns_name(pkt: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    let mut steps = 0usize;
    while pos < pkt.len() && steps < MAX_DNS_POINTER_HOPS {
        steps += 1;
        let len_byte = pkt[pos];
        if len_byte == 0 {
            return Some(pos + 1);
        }
        if (len_byte & 0xC0) == 0xC0 {
            // 2-byte RFC 1035 compression pointer terminates the inline name
            if pos + 2 > pkt.len() {
                return None;
            }
            let ptr = (((len_byte & 0x3F) as usize) << 8) | (pkt[pos + 1] as usize);
            if ptr >= pkt.len() {
                return None;
            }
            return Some(pos + 2);
        }
        if (len_byte & 0xC0) != 0 {
            return None;
        }
        let label_len = len_byte as usize;
        pos = pos.checked_add(1)?.checked_add(label_len)?;
        if pos > pkt.len() {
            return None;
        }
    }
    None
}

/// Parses the first IPv4 `A` (`TYPE=1, CLASS=1, RDLENGTH=4`) answer record from an RFC 1035 DNS packet.
pub fn parse_dns_a_record(pkt: &[u8]) -> Option<[u8; 4]> {
    if pkt.len() < 12 {
        return None;
    }
    let flags = u16::from_be_bytes([pkt[2], pkt[3]]);
    let is_response = (flags & 0x8000) != 0;
    let rcode = flags & 0x000F;
    if !is_response || rcode != 0 {
        return None;
    }

    let qdcount = u16::from_be_bytes([pkt[4], pkt[5]]) as usize;
    let ancount = u16::from_be_bytes([pkt[6], pkt[7]]) as usize;
    if ancount == 0 {
        return None;
    }

    let mut pos = 12usize;
    for _ in 0..qdcount {
        pos = skip_dns_name(pkt, pos)?;
        pos = pos.checked_add(4)?; // QTYPE (2) + QCLASS (2)
        if pos > pkt.len() {
            return None;
        }
    }

    for _ in 0..ancount {
        pos = skip_dns_name(pkt, pos)?;
        if pos.checked_add(10)? > pkt.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let rclass = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]);
        let rdlength = u16::from_be_bytes([pkt[pos + 8], pkt[pos + 9]]) as usize;
        pos += 10;

        let rdata_end = pos.checked_add(rdlength)?;
        if rdata_end > pkt.len() {
            return None;
        }
        if rtype == 1 && rclass == 1 && rdlength == 4 {
            return Some([pkt[pos], pkt[pos + 1], pkt[pos + 2], pkt[pos + 3]]);
        }
        pos = rdata_end;
    }

    None
}

/// Parses a dotted-quad IPv4 literal such as `"10.0.2.2"` or `"127.0.0.1"`.
pub fn parse_ipv4_literal(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut count = 0usize;
    for part in s.trim().split('.') {
        if count >= 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        let mut val: u16 = 0;
        for b in part.bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            val = val * 10 + (b - b'0') as u16;
        }
        if val > 255 {
            return None;
        }
        out[count] = val as u8;
        count += 1;
    }
    if count == 4 {
        Some(out)
    } else {
        None
    }
}

/// Resolves a hostname or IPv4 literal using local table + strictly bounded UDP DNS over VirtIO-Net.
pub fn resolve_ipv4(host: &str) -> Option<[u8; 4]> {
    let lower = ascii_lowercase(host.trim());
    if let Some(ip) = parse_ipv4_literal(&lower) {
        return Some(ip);
    }
    match lower.as_str() {
        "localhost" | "wmos.local" | "wmos-arm64.local" => return Some([127, 0, 0, 1]),
        "gateway.local" => return Some(DEFAULT_GATEWAY_IP),
        _ => {}
    }

    let nic = virtio_net::info()?;
    let tx_id = alloc_dns_tx_id();
    let src_port = alloc_ephemeral_port();
    let dns_query = build_dns_query(&lower, tx_id);
    let gw_mac = resolve_next_hop_mac(nic.mac, DEFAULT_LOCAL_IP, DEFAULT_DNS_IP);
    let frame = build_udp_ipv4_frame(
        nic.mac,
        gw_mac,
        DEFAULT_LOCAL_IP,
        DEFAULT_DNS_IP,
        src_port,
        DNS_PORT,
        &dns_query,
    )?;

    if !send_eth_tracked(&frame) {
        return None;
    }

    let mut rx_buf = [0u8; RX_SCRATCH_LEN];
    for _ in 0..MAX_DNS_POLL_ITERS {
        if let Some(n) = poll_rx_tracked(&mut rx_buf) {
            if let Some((ip, udp, payload)) = parse_udp_ipv4_frame(&rx_buf[..n]) {
                if ip.src_ip == DEFAULT_DNS_IP
                    && udp.src_port == DNS_PORT
                    && udp.dst_port == src_port
                    && payload.len() >= 12
                    && u16::from_be_bytes([payload[0], payload[1]]) == tx_id
                {
                    if let Some(resolved) = parse_dns_a_record(payload) {
                        return Some(resolved);
                    }
                }
            } else {
                maybe_reply_arp(&rx_buf[..n], nic.mac, DEFAULT_LOCAL_IP);
            }
        } else {
            core::hint::spin_loop();
        }
    }

    None
}

// ---------------------------------------------------------------------------
// 4. ICMP Echo Ping (`ping_ipv4`)
// ---------------------------------------------------------------------------

/// Sends and verifies a real ICMP Echo Request via `virtio_net` + `wmos_core::net_proto`.
///
/// - Loopback (`127.x.x.x`) performs full Ethernet/IPv4/ICMP Echo Request -> Reply wire-frame
///   round-trip and RFC 1071 checksum verification in software, returning `(true, 1)`.
/// - Non-loopback targets (including QEMU slirp gateway `10.0.2.2`) transmit over VirtIO-Net
///   when initialized and poll RX with a strictly bounded non-blocking loop (`<= 2048` iterations).
pub fn ping_ipv4(dst: [u8; 4]) -> (bool, u32) {
    let nic = virtio_net::info();
    let src_mac = nic.map(|n| n.mac).unwrap_or(DEFAULT_MAC);
    let ident: u16 = 0x574D;
    let seq = alloc_icmp_seq();
    let payload = b"WMOS-ARM64-V75-PING";

    let is_loopback = dst[0] == 127;
    let src_ip = if is_loopback {
        [127, 0, 0, 1]
    } else {
        DEFAULT_LOCAL_IP
    };

    // Always construct & checksum-verify a real Ethernet + IPv4 + ICMP Echo Request frame.
    let initial_dst_mac = if is_loopback {
        src_mac
    } else if let Some(n) = nic {
        resolve_next_hop_mac(n.mac, DEFAULT_LOCAL_IP, dst)
    } else {
        GATEWAY_FALLBACK_MAC
    };

    let mut req_frame = [0u8; 128];
    let req_len = match virtio_net::build_icmp_echo(
        src_mac,
        initial_dst_mac,
        src_ip,
        dst,
        ident,
        seq,
        payload,
        &mut req_frame,
    ) {
        Some(len) => len,
        None => return (false, 0),
    };

    // Cross-verify the encoded wire frame with both virtio_net and wmos_core::net_proto codecs.
    let parsed_req = match virtio_net::parse_icmp_echo(&req_frame[..req_len]) {
        Some(p)
            if p.icmp_type == ICMP_TYPE_ECHO_REQUEST
                && p.ident == ident
                && p.seq == seq
                && p.dst_ip == dst =>
        {
            p
        }
        _ => return (false, 0),
    };
    if let Ok((eth, ip_slice)) = EthHdr::parse(&req_frame[..req_len]) {
        if eth.ethertype != ETH_TYPE_IPV4 {
            return (false, 0);
        }
        match Ipv4Hdr::parse(ip_slice) {
            Ok((ip_hdr, icmp_slice))
                if ip_hdr.protocol == IP_PROTO_ICMP
                    && IcmpEcho::parse(icmp_slice).is_ok()
                    && verify_rfc1071_checksum(icmp_slice) => {}
            _ => return (false, 0),
        }
    } else {
        return (false, 0);
    }

    // Loopback path: synthesize and verify matching ICMP Echo Reply frame cleanly.
    if is_loopback {
        let reply_icmp = IcmpEcho::reply(parsed_req.ident, parsed_req.seq);
        let mut icmp_bytes = [0u8; 64];
        let icmp_len = match reply_icmp.encode(payload, &mut icmp_bytes) {
            Ok(n) => n,
            Err(_) => return (false, 0),
        };
        let reply_frame = match build_eth_ipv4_frame(
            src_mac,
            src_mac,
            dst,
            src_ip,
            IP_PROTO_ICMP,
            alloc_ip_id(),
            &icmp_bytes[..icmp_len],
        ) {
            Some(f) => f,
            None => return (false, 0),
        };
        let ok = matches!(
            virtio_net::parse_icmp_echo(&reply_frame),
            Some(rep)
                if rep.icmp_type == ICMP_TYPE_ECHO_REPLY
                    && rep.ident == ident
                    && rep.seq == seq
                    && rep.src_ip == dst
        );
        return if ok { (true, 1) } else { (false, 0) };
    }

    // Hardware VirtIO-Net path (strictly bounded non-blocking poll).
    let nic = match nic {
        Some(n) => n,
        None => return (false, 0),
    };

    let t_start = gic::uptime_ms();
    if !send_eth_tracked(&req_frame[..req_len]) {
        return (false, 0);
    }

    let mut rx_buf = [0u8; RX_SCRATCH_LEN];
    for iter in 0..MAX_ICMP_POLL_ITERS {
        if let Some(n) = poll_rx_tracked(&mut rx_buf) {
            if let Some(rep) = virtio_net::parse_icmp_echo(&rx_buf[..n]) {
                if rep.icmp_type == virtio_net::ICMP_ECHO_REPLY
                    && rep.ident == ident
                    && rep.seq == seq
                    && rep.src_ip == dst
                {
                    let elapsed = gic::uptime_ms().saturating_sub(t_start);
                    let rtt_ms = if elapsed > 0 {
                        elapsed.min(u32::MAX as u64) as u32
                    } else {
                        ((iter / 64) + 1) as u32
                    };
                    return (true, rtt_ms);
                }
            } else {
                maybe_reply_arp(&rx_buf[..n], nic.mac, DEFAULT_LOCAL_IP);
            }
        } else {
            core::hint::spin_loop();
        }
    }

    (false, 0)
}

// ---------------------------------------------------------------------------
// 5. URL Parser & HTTP/1.1 Request/Response Codec + Browser Fetch Engine
// ---------------------------------------------------------------------------

fn ascii_lowercase(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_uppercase() {
            out.push((b + 32) as char);
        } else {
            out.push(b as char);
        }
    }
    out
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let last = haystack.len() - needle.len();
    for i in 0..=last {
        if &haystack[i..i + needle.len()] == needle {
            return Some(i);
        }
    }
    None
}

fn find_subslice_ascii_ci(haystack: &[u8], needle_lower: &[u8]) -> Option<usize> {
    if needle_lower.is_empty() || needle_lower.len() > haystack.len() {
        return None;
    }
    let last = haystack.len() - needle_lower.len();
    for i in 0..=last {
        let mut matched = true;
        for j in 0..needle_lower.len() {
            let hb = haystack[i + j].to_ascii_lowercase();
            if hb != needle_lower[j] {
                matched = false;
                break;
            }
        }
        if matched {
            return Some(i);
        }
    }
    None
}

fn parse_u16_ascii(s: &str) -> Option<u16> {
    let t = s.trim();
    if t.is_empty() || t.len() > 5 {
        return None;
    }
    let mut val: u32 = 0;
    for b in t.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val * 10 + (b - b'0') as u32;
    }
    u16::try_from(val).ok()
}

fn parse_usize_ascii(s: &str) -> Option<usize> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let mut val: usize = 0;
    for b in t.bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as usize)?;
    }
    Some(val)
}

fn parse_hex_usize(s: &str) -> Option<usize> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let mut val: usize = 0;
    for b in t.bytes() {
        let digit = match b {
            b'0'..=b'9' => (b - b'0') as usize,
            b'a'..=b'f' => (b - b'a' + 10) as usize,
            b'A'..=b'F' => (b - b'A' + 10) as usize,
            b';' => break, // HTTP chunk extension delimiter
            _ => return None,
        };
        val = val.checked_mul(16)?.checked_add(digit)?;
    }
    Some(val)
}

/// Parses an HTTP/HTTPS/`about:` URL into `(scheme, host, port, path)`.
pub fn parse_url(raw: &str) -> ParsedUrl {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return ParsedUrl {
            scheme: String::from("http"),
            host: String::from("wmos.local"),
            port: HTTP_DEFAULT_PORT,
            path: String::from("/"),
        };
    }

    let lower = ascii_lowercase(trimmed);
    if let Some(rest) = lower.strip_prefix("about:") {
        let target = rest.trim().trim_start_matches('/');
        let path = if target.is_empty() {
            String::from("/wmos")
        } else {
            format!("/{}", target)
        };
        return ParsedUrl {
            scheme: String::from("about"),
            host: String::from("wmos"),
            port: 0,
            path,
        };
    }

    let (scheme, after_scheme) = if let Some(idx) = trimmed.find("://") {
        (ascii_lowercase(&trimmed[..idx]), &trimmed[idx + 3..])
    } else {
        (String::from("http"), trimmed)
    };

    let (authority, path) = match after_scheme.find('/') {
        Some(idx) => (&after_scheme[..idx], String::from(&after_scheme[idx..])),
        None => (after_scheme, String::from("/")),
    };

    let default_port = if scheme == "https" {
        HTTPS_DEFAULT_PORT
    } else {
        HTTP_DEFAULT_PORT
    };

    let (host_raw, port) = match authority.rfind(':') {
        Some(idx) => {
            if let Some(p) = parse_u16_ascii(&authority[idx + 1..]) {
                (&authority[..idx], p)
            } else {
                (authority, default_port)
            }
        }
        None => (authority, default_port),
    };

    let host = if host_raw.trim().is_empty() {
        String::from("wmos.local")
    } else {
        ascii_lowercase(host_raw.trim())
    };

    ParsedUrl {
        scheme,
        host,
        port,
        path,
    }
}

fn sanitize_header_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch != '\r' && ch != '\n' && ch != '\0' {
            out.push(ch);
        }
    }
    out
}

/// Builds a standards-compliant HTTP/1.1 `GET` request frame for `(host, path)`.
pub fn build_http_get(host: &str, path: &str) -> Vec<u8> {
    CoreHttpCodec::build_get(host, path, "WMOS-ARM64/75.0 (AArch64; LiquidGlass)", &[])
}

/// Builds an HTTP/1.1 `GET` request frame with RFC 6265 `Cookie` pairs via `CoreHttpCodec`.
pub fn build_http_get_with_cookies(host: &str, path: &str, cookies: &[(&str, &str)]) -> Vec<u8> {
    CoreHttpCodec::build_get(host, path, "WMOS-ARM64/86.0 (AArch64; LiquidGlass)", cookies)
}

/// Builds an HTTP/1.1 `POST` request frame with `Content-Type`, body, and optional RFC 6265 cookies.
pub fn build_http_post_with_cookies(
    host: &str,
    path: &str,
    content_type: &str,
    body: &[u8],
    cookies: &[(&str, &str)],
) -> Vec<u8> {
    CoreHttpCodec::build_post(
        host,
        path,
        "WMOS-ARM64/86.0 (AArch64; LiquidGlass)",
        content_type,
        body,
        cookies,
    )
}

/// Validates and parses a PNG `IHDR` header via `wmos_core::shared_stack::CoreMediaCodec`.
pub fn parse_png_header(data: &[u8]) -> Option<CorePngHeader> {
    CoreMediaCodec::parse_png_header(data)
}

/// Decodes a stored-zlib 8-bit PNG into tightly packed RGB bytes via `CoreMediaCodec`.
pub fn decode_png_rgb_stored(data: &[u8], max_pixels: usize) -> Option<(CorePngHeader, Vec<u8>)> {
    CoreMediaCodec::decode_png_rgb_stored(data, max_pixels)
}

/// Parses a 16-bit PCM `RIFF`/`WAVE` buffer and extracts signed samples via `CoreMediaCodec`.
pub fn parse_wav_pcm16_samples(data: &[u8], max_samples: usize) -> Option<(CoreWavHeader, Vec<i16>)> {
    CoreMediaCodec::extract_wav_pcm16_samples(data, max_samples)
}

fn decode_chunked_body(raw: &[u8]) -> Option<Vec<u8>> {
    CoreHttpCodec::decode_chunked_body(raw, MAX_HTTP_RESPONSE_BYTES)
}

fn decode_html_entities_basic(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let rest = &s[i..];
            if rest.starts_with("&amp;") {
                out.push('&');
                i += 5;
                continue;
            }
            if rest.starts_with("&lt;") {
                out.push('<');
                i += 4;
                continue;
            }
            if rest.starts_with("&gt;") {
                out.push('>');
                i += 4;
                continue;
            }
            if rest.starts_with("&quot;") {
                out.push('"');
                i += 6;
                continue;
            }
            if rest.starts_with("&#39;") {
                out.push('\'');
                i += 5;
                continue;
            }
        }
        if let Some(ch) = s[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn extract_html_title(body: &str) -> Option<String> {
    let bytes = body.as_bytes();
    let open_start = find_subslice_ascii_ci(bytes, b"<title")?;
    let tag_end_rel = find_subslice(&bytes[open_start..], b">")?;
    let content_start = open_start + tag_end_rel + 1;
    let close_rel = find_subslice_ascii_ci(&bytes[content_start..], b"</title>")?;
    let raw_title = &body[content_start..content_start + close_rel];
    let trimmed = raw_title.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(decode_html_entities_basic(trimmed))
}

/// Parses an HTTP/1.x wire response into [`ArmHttpResponse`], extracting status code,
/// `Content-Type`, `<title>`, and body (including `Transfer-Encoding: chunked`).
pub fn parse_http_response(raw: &[u8]) -> Option<ArmHttpResponse> {
    if raw.len() < 12 {
        return None;
    }

    let (hdr_end, sep_len) = if let Some(idx) = find_subslice(raw, b"\r\n\r\n") {
        (idx, 4usize)
    } else if let Some(idx) = find_subslice(raw, b"\n\n") {
        (idx, 2usize)
    } else {
        return None;
    };

    let hdr_text = core::str::from_utf8(&raw[..hdr_end]).ok()?;
    let mut lines = hdr_text.split('\n');
    let status_line = lines.next()?.trim_end_matches('\r').trim();
    if !status_line.starts_with("HTTP/") {
        return None;
    }
    let mut parts = status_line.split_whitespace();
    let _version = parts.next()?;
    let code_str = parts.next()?;
    let status_code = parse_u16_ascii(code_str)?;
    if !(100..=599).contains(&status_code) {
        return None;
    }

    let mut content_type = String::new();
    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;

    for raw_line in lines {
        let line = raw_line.trim_end_matches('\r');
        if let Some(colon) = line.find(':') {
            let key = ascii_lowercase(line[..colon].trim());
            let val = line[colon + 1..].trim();
            match key.as_str() {
                "content-type" => {
                    content_type = String::from(val);
                }
                "transfer-encoding" => {
                    if ascii_lowercase(val).contains("chunked") {
                        is_chunked = true;
                    }
                }
                "content-length" => {
                    content_length = parse_usize_ascii(val);
                }
                _ => {}
            }
        }
    }

    let raw_body = &raw[hdr_end + sep_len..];
    let body_bytes: Vec<u8> = if is_chunked {
        decode_chunked_body(raw_body).unwrap_or_else(|| raw_body.to_vec())
    } else if let Some(cl) = content_length {
        let take = cl.min(raw_body.len());
        raw_body[..take].to_vec()
    } else {
        raw_body.to_vec()
    };

    let body = String::from_utf8_lossy(&body_bytes).into_owned();
    if content_type.is_empty() {
        if find_subslice_ascii_ci(body.as_bytes(), b"<html").is_some()
            || find_subslice_ascii_ci(body.as_bytes(), b"<title").is_some()
        {
            content_type = String::from("text/html; charset=utf-8");
        } else {
            content_type = String::from("text/plain; charset=utf-8");
        }
    }

    let title = extract_html_title(&body)
        .unwrap_or_else(|| format!("HTTP {}", status_code));

    Some(ArmHttpResponse {
        status_code,
        title,
        content_type,
        body,
        elapsed_ms: 1,
    })
}

fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}

fn read_vfs_text_trimmed(path: &str, fallback: &str) -> String {
    match vfs::read(path) {
        Some(bytes) => {
            let s = String::from_utf8_lossy(&bytes);
            let trimmed = s.trim();
            if trimmed.is_empty() {
                String::from(fallback)
            } else {
                String::from(trimmed)
            }
        }
        None => String::from(fallback),
    }
}

fn wrap_http_wire_response(status_code: u16, reason: &str, content_type: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {} {}\r\nServer: WMOS-ARM64-httpd/75.0\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        status_code,
        reason,
        content_type,
        body.len(),
        body
    )
    .into_bytes()
}

fn serve_local_system_page(parsed: &ParsedUrl) -> ArmHttpResponse {
    // Pull real live ARM64 VFS, Kernel Heap, GIC Timer, and VirtIO telemetry.
    let hostname = read_vfs_text_trimmed("/etc/hostname", "wmos-arm64");
    let proc_version = read_vfs_text_trimmed("/proc/version", "WMOS ARM64 v87.0.0");
    let proc_uptime = read_vfs_text_trimmed("/proc/uptime", "0.000 0.000 ticks=0");
    let proc_meminfo = read_vfs_text_trimmed("/proc/meminfo", "MemTotal: 4096 kB");
    let vfs_files = vfs::file_count();
    let heap = alloc_heap::stats();
    let heap_used_kib = heap.used_bytes / 1024;
    let heap_total_kib = heap.total_bytes / 1024;
    let heap_free_kib = heap.free_bytes / 1024;
    let nic = virtio_net::info();
    let blk = virtio_blk::info();
    let net = net_stats();
    let uptime_ms = gic::uptime_ms();

    let nic_summary = match nic {
        Some(n) => format!(
            "ONLINE (mmio={:#010x} v{} mac={})",
            n.mmio_base,
            n.mmio_version,
            format_mac(n.mac)
        ),
        None => format!("STANDBY (virtual mac={})", format_mac(net.mac)),
    };
    let blk_summary = match blk {
        Some(b) => format!(
            "ONLINE (mmio={:#010x} v{} sectors={} size={} KiB)",
            b.mmio_base,
            b.mmio_version,
            b.sectors,
            b.sectors.saturating_mul(512) / 1024
        ),
        None => String::from("NONE (in-memory BTreeMap VFS active)"),
    };

    let route = if parsed.scheme == "about" {
        if parsed.path == "/wmos" || parsed.path == "/" {
            "about:wmos"
        } else {
            parsed.path.as_str()
        }
    } else {
        parsed.path.split('?').next().unwrap_or("/")
    };

    let (status_code, reason, body) = match route {
        "/" | "/index.html" => {
            let mut html = String::with_capacity(1024);
            let _ = write!(
                html,
                "<!doctype html><html><head><title>WMOS ARM64 v87.0.0</title></head><body>\
                 <h1>WMOS ARM64 Liquid Glass OS</h1>\
                 <p>Host: <strong>{}</strong> | Arch: <code>aarch64-unknown-none</code> | Mode: 100% Stable Rust no_std</p>\
                 <ul>\
                 <li>Kernel Heap: {} KiB used / {} KiB total ({} KiB free, allocs={} frees={})</li>\
                 <li>Unified VFS: {} files mounted (including live /proc telemetry)</li>\
                 <li>VirtIO-Net: {} | tx={} rx={}</li>\
                 <li>VirtIO-Blk: {}</li>\
                 <li>Uptime: {} ms ({})</li>\
                 <li>Audio Engine: 48 kHz Pure-Integer Q14 Synth + 4-Channel Mixer ({} tracks)</li>\
                 </ul>\
                 <nav>Endpoints: <a href=\"http://wmos.local/\">/</a> | \
                 <a href=\"http://wmos.local/status\">/status</a> | \
                 <a href=\"http://wmos.local/docs\">/docs</a> | \
                 <a href=\"about:wmos\">about:wmos</a></nav>\
                 </body></html>",
                hostname,
                heap_used_kib,
                heap_total_kib,
                heap_free_kib,
                heap.alloc_count,
                heap.free_count,
                vfs_files,
                nic_summary,
                net.tx_packets,
                net.rx_packets,
                blk_summary,
                uptime_ms,
                proc_uptime,
                ARM64_PLAYLIST.len()
            );
            (200u16, "OK", html)
        }
        "/status" => {
            let mut html = String::with_capacity(1280);
            let _ = write!(
                html,
                "<!doctype html><html><head><title>WMOS ARM64 System Status</title></head><body>\
                 <h1>Live ARM64 Kernel Telemetry</h1>\
                 <h2>Kernel Version</h2><pre>{}</pre>\
                 <h2>Heap &amp; /proc/meminfo</h2><pre>{}</pre>\
                 <p>Heap Bytes: used={} free={} total={} allocs={} frees={}</p>\
                 <h2>VFS &amp; Storage</h2>\
                 <p>VFS File Count: {} | VirtIO-Blk: {}</p>\
                 <h2>Network Stack</h2>\
                 <p>VirtIO-Net: {} | IPv4: {}.{}.{}.{} | GW: {}.{}.{}.{} | DNS: {}.{}.{}.{} | TX={} RX={}</p>\
                 <h2>Uptime</h2><pre>{}</pre>\
                 </body></html>",
                proc_version,
                proc_meminfo,
                heap.used_bytes,
                heap.free_bytes,
                heap.total_bytes,
                heap.alloc_count,
                heap.free_count,
                vfs_files,
                blk_summary,
                nic_summary,
                net.local_ip[0],
                net.local_ip[1],
                net.local_ip[2],
                net.local_ip[3],
                net.gateway_ip[0],
                net.gateway_ip[1],
                net.gateway_ip[2],
                net.gateway_ip[3],
                net.dns_ip[0],
                net.dns_ip[1],
                net.dns_ip[2],
                net.dns_ip[3],
                net.tx_packets,
                net.rx_packets,
                proc_uptime
            );
            (200u16, "OK", html)
        }
        "/docs" => {
            let mut html = String::with_capacity(1280);
            let _ = write!(
                html,
                "<!doctype html><html><head><title>WMOS ARM64 Developer Docs</title></head><body>\
                 <h1>WMOS ARM64 Network &amp; Audio Architecture</h1>\
                 <h2>Network Stack (wmos_core::net_proto + VirtIO-Net)</h2>\
                 <ul>\
                 <li>L2/L3: Ethernet II, ARP (RFC 826), IPv4 (RFC 791), RFC 1071 Checksum</li>\
                 <li>L4: ICMP Echo (RFC 792), UDP (RFC 768), TCP SYN/ACK/PSH (RFC 793)</li>\
                 <li>L7: RFC 1035 DNS A-Record Query/Parser + HTTP/1.1 Fetch Client (RFC 9112)</li>\
                 </ul>\
                 <h2>Pure-Integer 48 kHz PCM Audio Engine</h2>\
                 <ul>\
                 <li>64-entry Quarter-Wave Q14 Sine LUT with Linear Phase Interpolation</li>\
                 <li>Chimes: 0=Apple Glass, 1=Pop, 2=Shutter, 3=AirDrop Ping</li>\
                 <li>4-Channel Soft-Limited PCM Mixer + RIFF/WAVE PCM16 Mono Encoder</li>\
                 <li>16-Band BPM-Driven Multi-Harmonic Spectrum Analyzer</li>\
                 </ul>\
                 <p>Mounted VFS files: {} | Active Heap: {} / {} KiB</p>\
                 </body></html>",
                vfs_files, heap_used_kib, heap_total_kib
            );
            (200u16, "OK", html)
        }
        "about:wmos" => {
            let mut html = String::with_capacity(1024);
            let _ = write!(
                html,
                "<!doctype html><html><head><title>About WMOS ARM64</title></head><body>\
                 <h1>About WMOS v87.0.0 (AArch64)</h1>\
                 <p>{}</p>\
                 <p>Hostname: {} | VFS Files: {} | Heap Used: {} KiB / {} KiB</p>\
                 <p>VirtIO-Net: {} | VirtIO-Blk: {}</p>\
                 <p>Playlist: {}, {}, {}, {}</p>\
                 </body></html>",
                proc_version,
                hostname,
                vfs_files,
                heap_used_kib,
                heap_total_kib,
                nic_summary,
                blk_summary,
                ARM64_PLAYLIST[0].title,
                ARM64_PLAYLIST[1].title,
                ARM64_PLAYLIST[2].title,
                ARM64_PLAYLIST[3].title
            );
            (200u16, "OK", html)
        }
        _ => {
            let html = format!(
                "<!doctype html><html><head><title>404 Not Found - WMOS ARM64</title></head><body>\
                 <h1>404 Not Found</h1>\
                 <p>Local resource <code>{}</code> was not found on {}.</p>\
                 <p>Available local pages: /, /status, /docs, about:wmos</p>\
                 </body></html>",
                route, hostname
            );
            (404u16, "Not Found", html)
        }
    };

    // Route through the real HTTP/1.1 wire serializer + parser to guarantee end-to-end framing.
    let wire = wrap_http_wire_response(status_code, reason, "text/html; charset=utf-8", &body);
    parse_http_response(&wire).unwrap_or(ArmHttpResponse {
        status_code,
        title: String::from("WMOS ARM64"),
        content_type: String::from("text/html; charset=utf-8"),
        body,
        elapsed_ms: 1,
    })
}

/// Attempts a strictly bounded non-blocking HTTP/1.1 GET over TCP/IPv4/VirtIO-Net.
fn try_remote_http_fetch(
    nic: virtio_net::ArmVirtioNetInfo,
    dst_ip: [u8; 4],
    dst_port: u16,
    http_req: &[u8],
) -> Option<ArmHttpResponse> {
    let gw_mac = resolve_next_hop_mac(nic.mac, DEFAULT_LOCAL_IP, dst_ip);
    let src_port = alloc_ephemeral_port();
    let isn: u32 = 0x574D_0001u32.wrapping_add((alloc_ip_id() as u32) << 8);

    let syn_frame = build_tcp_syn_frame(
        nic.mac,
        gw_mac,
        DEFAULT_LOCAL_IP,
        dst_ip,
        src_port,
        dst_port,
        isn,
    )?;
    if !send_eth_tracked(&syn_frame) {
        return None;
    }

    let mut rx_buf = [0u8; RX_SCRATCH_LEN];
    let mut peer_seq: Option<u32> = None;

    for _ in 0..MAX_TCP_HANDSHAKE_POLL_ITERS {
        if let Some(n) = poll_rx_tracked(&mut rx_buf) {
            if let Some((ip, tcp, _)) = parse_tcp_ipv4_frame(&rx_buf[..n]) {
                if ip.src_ip == dst_ip
                    && tcp.src_port == dst_port
                    && tcp.dst_port == src_port
                    && (tcp.flags & (TCP_FLAG_SYN | TCP_FLAG_ACK)) == (TCP_FLAG_SYN | TCP_FLAG_ACK)
                    && tcp.ack == isn.wrapping_add(1)
                {
                    peer_seq = Some(tcp.seq.wrapping_add(1));
                    break;
                }
            } else {
                maybe_reply_arp(&rx_buf[..n], nic.mac, DEFAULT_LOCAL_IP);
            }
        } else {
            core::hint::spin_loop();
        }
    }

    let mut expected_peer_seq = peer_seq?;
    let mut local_seq = isn.wrapping_add(1);

    // Send ACK + HTTP/1.1 GET payload
    let get_frame = build_tcp_ack_frame(
        nic.mac,
        gw_mac,
        DEFAULT_LOCAL_IP,
        dst_ip,
        src_port,
        dst_port,
        local_seq,
        expected_peer_seq,
        TCP_FLAG_PSH,
        http_req,
    )?;
    if !send_eth_tracked(&get_frame) {
        return None;
    }
    local_seq = local_seq.wrapping_add(http_req.len() as u32);

    let mut response_stream = Vec::new();
    for _ in 0..MAX_HTTP_RX_POLL_ITERS {
        if let Some(n) = poll_rx_tracked(&mut rx_buf) {
            if let Some((ip, tcp, payload)) = parse_tcp_ipv4_frame(&rx_buf[..n]) {
                if ip.src_ip == dst_ip && tcp.src_port == dst_port && tcp.dst_port == src_port {
                    if !payload.is_empty() && tcp.seq == expected_peer_seq {
                        let remaining = MAX_HTTP_RESPONSE_BYTES.saturating_sub(response_stream.len());
                        let take = payload.len().min(remaining);
                        response_stream.extend_from_slice(&payload[..take]);
                        expected_peer_seq = expected_peer_seq.wrapping_add(payload.len() as u32);

                        if let Some(ack_frame) = build_tcp_ack_frame(
                            nic.mac,
                            gw_mac,
                            DEFAULT_LOCAL_IP,
                            dst_ip,
                            src_port,
                            dst_port,
                            local_seq,
                            expected_peer_seq,
                            0,
                            &[],
                        ) {
                            let _ = send_eth_tracked(&ack_frame);
                        }
                    }
                    if (tcp.flags & (TCP_FLAG_FIN | TCP_FLAG_RST)) != 0 {
                        if (tcp.flags & TCP_FLAG_FIN) != 0 {
                            expected_peer_seq = expected_peer_seq.wrapping_add(1);
                            if let Some(fin_ack) = build_tcp_ack_frame(
                                nic.mac,
                                gw_mac,
                                DEFAULT_LOCAL_IP,
                                dst_ip,
                                src_port,
                                dst_port,
                                local_seq,
                                expected_peer_seq,
                                TCP_FLAG_FIN,
                                &[],
                            ) {
                                let _ = send_eth_tracked(&fin_ack);
                            }
                        }
                        break;
                    }
                }
            } else {
                maybe_reply_arp(&rx_buf[..n], nic.mac, DEFAULT_LOCAL_IP);
            }
        } else {
            core::hint::spin_loop();
        }
    }

    if response_stream.is_empty() {
        return None;
    }
    parse_http_response(&response_stream)
}

/// Fetches a URL via built-in live ARM64 system pages (`wmos.local`, `localhost`, `about:wmos`)
/// or real HTTP/1.1 over TCP/IPv4/VirtIO-Net with clean non-blocking offline fallback HTML.
pub fn http_fetch(url: &str) -> ArmHttpResponse {
    let t_start = gic::uptime_ms();
    let parsed = parse_url(url);

    let is_local = parsed.scheme == "about"
        || parsed.host == "wmos.local"
        || parsed.host == "wmos-arm64.local"
        || parsed.host == "localhost"
        || parsed.host == "127.0.0.1";

    if is_local {
        let mut resp = serve_local_system_page(&parsed);
        let elapsed = gic::uptime_ms().saturating_sub(t_start);
        resp.elapsed_ms = if elapsed > 0 {
            elapsed.min(u32::MAX as u64) as u32
        } else {
            1
        };
        return resp;
    }

    // Build real HTTP/1.1 GET request frame for the remote host.
    let host_header = if parsed.port == HTTP_DEFAULT_PORT || parsed.port == 0 {
        parsed.host.clone()
    } else {
        format!("{}:{}", parsed.host, parsed.port)
    };
    let req_bytes = build_http_get(&host_header, &parsed.path);

    let resolved_ip = resolve_ipv4(&parsed.host);
    if let (Some(nic), Some(dst_ip)) = (virtio_net::info(), resolved_ip) {
        if let Some(mut resp) = try_remote_http_fetch(nic, dst_ip, parsed.port, &req_bytes) {
            let elapsed = gic::uptime_ms().saturating_sub(t_start);
            resp.elapsed_ms = if elapsed > 0 {
                elapsed.min(u32::MAX as u64) as u32
            } else {
                1
            };
            return resp;
        }
    }

    // Clean offline fallback HTML when remote host is unreachable or no gateway responds.
    let net = net_stats();
    let ip_desc = match resolved_ip {
        Some(ip) => format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
        None => String::from("unresolved (no live DNS reply)"),
    };
    let body = format!(
        "<!doctype html><html><head><title>Offline - {}</title></head><body>\
         <h1>Remote Host Unreachable</h1>\
         <p>WMOS ARM64 could not establish a live TCP/HTTP session to <code>{}://{}:{}{}</code>.</p>\
         <ul>\
         <li>HTTP/1.1 GET Request Prepared: {} bytes</li>\
         <li>Resolved IPv4: {}</li>\
         <li>VirtIO-Net Link: {} (MAC {})</li>\
         </ul>\
         <p>Local live system pages remain available offline: \
         <code>http://wmos.local/</code>, <code>http://wmos.local/status</code>, \
         <code>http://wmos.local/docs</code>, <code>about:wmos</code>.</p>\
         </body></html>",
        parsed.host,
        parsed.scheme,
        parsed.host,
        parsed.port,
        parsed.path,
        req_bytes.len(),
        ip_desc,
        if net.link_up { "UP (no gateway reply)" } else { "DOWN" },
        format_mac(net.mac)
    );
    let elapsed = gic::uptime_ms().saturating_sub(t_start);
    ArmHttpResponse {
        status_code: 503,
        title: format!("Offline - {}", parsed.host),
        content_type: String::from("text/html; charset=utf-8"),
        body,
        elapsed_ms: if elapsed > 0 {
            elapsed.min(u32::MAX as u64) as u32
        } else {
            1
        },
    }
}

// ---------------------------------------------------------------------------
// 6. Pure-Integer 48 kHz PCM Audio Synthesizer, Spectrum Analyzer & Mixer
// ---------------------------------------------------------------------------

/// Native PCM output sample rate in Hz (48 kHz).
pub const PCM_SAMPLE_RATE: u32 = 48_000;
/// Number of simultaneous channels supported by [`ArmAudioMixer`].
pub const MIXER_CHANNELS: usize = 4;

/// Built-in 4-track ARM64 showcase playlist.
pub const ARM64_PLAYLIST: [ArmAudioTrack; 4] = [
    ArmAudioTrack {
        title: "Sequoia Nocturne",
        artist: "WMOS Silicon Studio",
        duration_sec: 214,
        bpm: 92,
    },
    ArmAudioTrack {
        title: "Silicon Horizon",
        artist: "Cupertino Synth Lab",
        duration_sec: 198,
        bpm: 118,
    },
    ArmAudioTrack {
        title: "Liquid Glass Prelude",
        artist: "ARM64 Acoustic Engine",
        duration_sec: 176,
        bpm: 84,
    },
    ArmAudioTrack {
        title: "Cupertino Rain",
        artist: "Pacific Ambient Collective",
        duration_sec: 242,
        bpm: 104,
    },
];

/// Returns the static built-in 4-track ARM64 playlist.
pub fn playlist() -> &'static [ArmAudioTrack] {
    &ARM64_PLAYLIST
}

/// Quarter-wave 64-entry sine lookup table in Q14 fixed-point (`peak = 16384` at 90 degrees).
const SINE_Q14_LUT: [i16; 64] = [
    0, 402, 804, 1205, 1606, 2006, 2404, 2801, 3196, 3590, 3981, 4370, 4756, 5139, 5520, 5897,
    6270, 6639, 7005, 7366, 7723, 8076, 8423, 8765, 9102, 9434, 9760, 10080, 10394, 10702, 11003,
    11297, 11585, 11866, 12140, 12406, 12665, 12916, 13160, 13395, 13623, 13842, 14053, 14256,
    14449, 14635, 14811, 14978, 15137, 15286, 15426, 15557, 15679, 15791, 15893, 15986, 16069,
    16143, 16207, 16261, 16305, 16340, 16364, 16379,
];

#[inline]
fn sin_lut_raw(idx_256: usize) -> i32 {
    let p = idx_256 & 255;
    if p < 64 {
        SINE_Q14_LUT[p] as i32
    } else if p == 64 {
        16_384
    } else if p < 128 {
        SINE_Q14_LUT[128 - p] as i32
    } else if p < 192 {
        -(SINE_Q14_LUT[p - 128] as i32)
    } else if p == 192 {
        -16_384
    } else {
        -(SINE_Q14_LUT[256 - p] as i32)
    }
}

/// Evaluates `sin(phase)` in Q14 (`-16384..=16384`) using linear interpolation over `SINE_Q14_LUT`.
///
/// `phase_q16` covers one full cycle across `0..65536` (wraps cleanly via `& 0xFFFF`).
#[inline]
fn sin_q14(phase_q16: u32) -> i32 {
    let wrapped = phase_q16 & 0xFFFF;
    let idx = (wrapped >> 8) as usize;
    let frac = (wrapped & 0xFF) as i32;
    let y0 = sin_lut_raw(idx);
    let y1 = sin_lut_raw((idx + 1) & 255);
    y0 + (((y1 - y0) * frac) >> 8)
}

#[inline]
fn phase_inc_q16(freq_hz: u32) -> u32 {
    (((freq_hz as u64) << 16) / (PCM_SAMPLE_RATE as u64)) as u32
}

/// Pure-integer quadratic attack / quadratic decay envelope returning Q14 (`0..=16384`).
#[inline]
fn quad_env_q14(sample_idx: usize, attack_samples: usize, total_samples: usize) -> i32 {
    if total_samples == 0 || sample_idx >= total_samples {
        return 0;
    }
    if attack_samples > 0 && sample_idx < attack_samples {
        let t = ((sample_idx as u64) * 16_384) / (attack_samples as u64);
        let inv = 16_384u64.saturating_sub(t);
        let curved = 16_384u64.saturating_sub((inv * inv) >> 14);
        return curved as i32;
    }
    let decay_len = total_samples.saturating_sub(attack_samples).max(1);
    let rem = total_samples.saturating_sub(sample_idx);
    let u = ((rem as u64) * 16_384) / (decay_len as u64);
    ((u * u) >> 14) as i32
}

/// Pure-integer soft-knee limiter mapping arbitrary `i32` sums smoothly into `[-32767, 32767]`.
///
/// Linear below `+/- 24576`; smoothly compresses peaks above the knee using an integer rational
/// curve with zero overflow and continuous unit slope at the knee.
#[inline]
pub fn soft_limit_i16(sample: i32) -> i16 {
    const KNEE: i64 = 24_576;
    const HEADROOM: i64 = 8_191;

    let s = sample as i64;
    let abs = s.abs();
    if abs <= KNEE {
        return sample as i16;
    }
    let excess = abs - KNEE;
    let compressed = KNEE + (excess * HEADROOM) / (excess + HEADROOM);
    let clamped = compressed.min(32_767);
    if s < 0 {
        -(clamped as i16)
    } else {
        clamped as i16
    }
}

/// Synthesizes a 48 kHz mono 16-bit PCM UI chime in pure integer arithmetic.
///
/// - `0`: Apple Glass (shimmering E6/B6/E7 crystalline bell chord)
/// - `1`: Pop (percussive downward pitch-sweep bubble pop)
/// - `2`: Shutter (dual-stage mechanical camera shutter click)
/// - `3`: AirDrop Ping (iconic rising two-note G5 -> D6 crystalline chime)
pub fn synth_pcm_chime(chime_id: u8) -> Vec<i16> {
    match chime_id % 4 {
        0 => synth_chime_apple_glass(),
        1 => synth_chime_pop(),
        2 => synth_chime_shutter(),
        _ => synth_chime_airdrop_ping(),
    }
}

fn synth_chime_apple_glass() -> Vec<i16> {
    let total = 12_000usize; // 250 ms @ 48 kHz
    let attack = 192usize; // 4 ms
    let mut out = Vec::with_capacity(total);

    let inc_e6 = phase_inc_q16(1319);
    let inc_gs6 = phase_inc_q16(1661);
    let inc_b6 = phase_inc_q16(1976);
    let inc_e7 = phase_inc_q16(2637);

    let (mut p1, mut p2, mut p3, mut p4) = (0u32, 0u32, 0u32, 0u32);
    for i in 0..total {
        let env_main = quad_env_q14(i, attack, total);
        let env_shimmer = quad_env_q14(i, attack, (total * 3) / 5);

        let fund = (sin_q14(p1) * 14_000) >> 14;
        let third = (sin_q14(p2) * 5_500) >> 14;
        let fifth = (sin_q14(p3) * 8_000) >> 14;
        let octave = (sin_q14(p4) * 4_800) >> 14;

        let body = ((fund + third + fifth) * env_main) >> 14;
        let top = (octave * env_shimmer) >> 14;
        out.push(soft_limit_i16(body + top));

        p1 = p1.wrapping_add(inc_e6);
        p2 = p2.wrapping_add(inc_gs6);
        p3 = p3.wrapping_add(inc_b6);
        p4 = p4.wrapping_add(inc_e7);
    }
    out
}

fn synth_chime_pop() -> Vec<i16> {
    let total = 4_800usize; // 100 ms @ 48 kHz
    let attack = 72usize; // 1.5 ms
    let mut out = Vec::with_capacity(total);

    let mut phase_main = 0u32;
    let mut phase_harm = 0u32;
    for i in 0..total {
        // Exponential-like quadratic pitch drop from 1120 Hz down to 310 Hz
        let rem = total - i;
        let rem_sq = ((rem as u64) * (rem as u64)) / ((total as u64) * (total as u64) / 1024).max(1);
        let freq_hz = 310u32 + ((810u64 * rem_sq) >> 10) as u32;
        let inc = phase_inc_q16(freq_hz);

        let env = quad_env_q14(i, attack, total);
        let s1 = (sin_q14(phase_main) * 18_500) >> 14;
        let s2 = (sin_q14(phase_harm) * 5_500) >> 14;
        let mixed = ((s1 + s2) * env) >> 14;
        out.push(soft_limit_i16(mixed));

        phase_main = phase_main.wrapping_add(inc);
        phase_harm = phase_harm.wrapping_add(inc.wrapping_mul(2));
    }
    out
}

fn synth_chime_shutter() -> Vec<i16> {
    let total = 7_200usize; // 150 ms @ 48 kHz (two crisp mechanical transients)
    let mut out = Vec::with_capacity(total);

    let inc_body1 = phase_inc_q16(2_180);
    let inc_body2 = phase_inc_q16(3_420);
    let mut p1 = 0u32;
    let mut p2 = 0u32;
    let mut lfsr: u32 = 0xACE1_574Du32;

    for i in 0..total {
        // Deterministic integer xorshift noise for mechanical click texture
        lfsr ^= lfsr << 13;
        lfsr ^= lfsr >> 17;
        lfsr ^= lfsr << 5;
        let noise = ((lfsr & 0xFFFF) as i32) - 32_768;

        let click_a = if i < 1_440 {
            quad_env_q14(i, 24, 1_440)
        } else {
            0
        };
        let click_b = if i >= 2_400 && i < 4_320 {
            (quad_env_q14(i - 2_400, 20, 1_920) * 13_500) >> 14
        } else {
            0
        };
        let env = click_a + click_b;

        let metallic = ((sin_q14(p1) * 11_000) >> 14) + ((sin_q14(p2) * 7_500) >> 14);
        let transient = (noise * 9_000) >> 15;
        let sample = ((metallic + transient) * env) >> 14;
        out.push(soft_limit_i16(sample));

        p1 = p1.wrapping_add(inc_body1);
        p2 = p2.wrapping_add(inc_body2);
    }
    out
}

fn synth_chime_airdrop_ping() -> Vec<i16> {
    let total = 13_440usize; // 280 ms @ 48 kHz
    let note2_start = 4_560usize; // 95 ms offset for rising fifth (G5 -> D6)
    let mut out = Vec::with_capacity(total);

    let inc_g5 = phase_inc_q16(784);
    let inc_g6 = phase_inc_q16(1568);
    let inc_d6 = phase_inc_q16(1175);
    let inc_d7 = phase_inc_q16(2349);

    let (mut pg1, mut pg2, mut pd1, mut pd2) = (0u32, 0u32, 0u32, 0u32);
    for i in 0..total {
        let env1 = if i < 7_680 {
            quad_env_q14(i, 144, 7_680)
        } else {
            0
        };
        let env2 = if i >= note2_start {
            quad_env_q14(i - note2_start, 144, total - note2_start)
        } else {
            0
        };

        let n1 = (((sin_q14(pg1) * 14_500) >> 14) + ((sin_q14(pg2) * 5_200) >> 14)) * env1 >> 14;
        let n2 = (((sin_q14(pd1) * 16_000) >> 14) + ((sin_q14(pd2) * 6_400) >> 14)) * env2 >> 14;
        out.push(soft_limit_i16(n1 + n2));

        pg1 = pg1.wrapping_add(inc_g5);
        pg2 = pg2.wrapping_add(inc_g6);
        pd1 = pd1.wrapping_add(inc_d6);
        pd2 = pd2.wrapping_add(inc_d7);
    }
    out
}

/// Pure-integer multi-harmonic 16-band spectrum analyzer (`0..=100`) driven by track BPM & tick.
pub fn sample_spectrum_bars(track_idx: usize, tick: u64) -> [u8; 16] {
    let idx = track_idx % ARM64_PLAYLIST.len();
    let track = ARM64_PLAYLIST[idx];
    let bpm = (track.bpm as u64).max(60);

    // Beat-synchronized phase in Q16 (assumes nominal 60 ticks/sec cadence).
    let beat_phase = ((tick.wrapping_mul(bpm).wrapping_mul(65_536)) / 3_600) & 0xFFFF;
    let beat_wave = sin_q14(beat_phase as u32);
    // Sharp positive beat kick envelope (0..=16384)
    let kick_env = if beat_wave > 0 {
        ((beat_wave as i64 * beat_wave as i64) >> 14) as i32
    } else {
        0
    };

    // Per-band natural musical spectral contour weights (warm bass, rich mids, air sparkle).
    const BAND_WEIGHT: [i32; 16] = [
        88, 96, 94, 86, 82, 85, 88, 84, 78, 74, 70, 66, 62, 56, 50, 44,
    ];

    let track_seed = ((idx as u32) + 1).wrapping_mul(4_099);
    let mut bars = [0u8; 16];

    for (b, slot) in bars.iter_mut().enumerate() {
        let band_u32 = b as u32;
        let p1 = ((tick.wrapping_mul(bpm * (band_u32 as u64 + 3) / 8)
            .wrapping_add((band_u32 as u64) * 3_793)
            .wrapping_add(track_seed as u64))
            & 0xFFFF) as u32;
        let p2 = ((tick.wrapping_mul(bpm * (19 - band_u32 as u64) / 10)
            .wrapping_add((band_u32 as u64) * 6_121)
            .wrapping_add((track_seed as u64) * 3))
            & 0xFFFF) as u32;
        let p3 = ((tick.wrapping_mul((band_u32 as u64 + 5) * 257)
            .wrapping_add((track_seed as u64) * 5))
            & 0xFFFF) as u32;

        // Convert bipolar Q14 sines into unipolar energy components (0..=16384).
        let h1 = (sin_q14(p1) + 16_384) >> 1;
        let h2 = (sin_q14(p2) + 16_384) >> 1;
        let h3 = (sin_q14(p3) + 16_384) >> 1;

        let bass_boost = if b < 4 {
            (kick_env * (4 - b as i32)) / 5
        } else if b < 8 {
            kick_env / 4
        } else {
            kick_env / 8
        };

        let raw_q14 = (h1 * 5 + h2 * 3 + h3 * 2) / 10 + bass_boost;
        let scaled = ((raw_q14 * BAND_WEIGHT[b]) >> 14) + 10;
        *slot = scaled.clamp(6, 100) as u8;
    }

    bars
}

#[derive(Clone, Debug)]
struct MixerChannel {
    samples: Vec<i16>,
    cursor: usize,
    gain_pct: u8,
    active: bool,
    looping: bool,
}

impl MixerChannel {
    const fn empty() -> Self {
        Self {
            samples: Vec::new(),
            cursor: 0,
            gain_pct: 100,
            active: false,
            looping: false,
        }
    }
}

/// 4-channel pure-integer PCM audio mixer with master volume (`0..=100`), mute toggle,
/// soft-knee output limiter, peak level meter, and RIFF/WAVE export.
#[derive(Clone, Debug)]
pub struct ArmAudioMixer {
    channels: [MixerChannel; MIXER_CHANNELS],
    master_volume_pct: u8,
    muted: bool,
    last_peak: i16,
}

impl Default for ArmAudioMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl ArmAudioMixer {
    /// Creates an empty 4-channel mixer at 80% master volume (unmuted).
    pub const fn new() -> Self {
        Self {
            channels: [
                MixerChannel::empty(),
                MixerChannel::empty(),
                MixerChannel::empty(),
                MixerChannel::empty(),
            ],
            master_volume_pct: 80,
            muted: false,
            last_peak: 0,
        }
    }

    /// Sets master output volume (`0..=100`, clamped).
    pub fn set_master_volume(&mut self, volume_pct: u8) {
        self.master_volume_pct = volume_pct.min(100);
    }

    /// Returns current master volume percentage (`0..=100`).
    pub fn master_volume(&self) -> u8 {
        self.master_volume_pct
    }

    /// Explicitly sets mute state.
    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    /// Toggles mute state and returns the new muted status.
    pub fn toggle_mute(&mut self) -> bool {
        self.muted = !self.muted;
        self.muted
    }

    /// Returns whether the mixer output is muted.
    pub fn is_muted(&self) -> bool {
        self.muted
    }

    /// Loads mono 16-bit PCM samples into channel slot `0..4`.
    pub fn load_channel(
        &mut self,
        ch: usize,
        samples: Vec<i16>,
        gain_pct: u8,
        looping: bool,
    ) -> bool {
        if ch >= MIXER_CHANNELS || samples.is_empty() {
            return false;
        }
        self.channels[ch] = MixerChannel {
            samples,
            cursor: 0,
            gain_pct: gain_pct.min(100),
            active: true,
            looping,
        };
        true
    }

    /// Clears and deactivates channel slot `0..4`.
    pub fn clear_channel(&mut self, ch: usize) {
        if ch < MIXER_CHANNELS {
            self.channels[ch] = MixerChannel::empty();
        }
    }

    /// Returns the number of currently active channels (`0..=4`).
    pub fn active_channels(&self) -> usize {
        self.channels.iter().filter(|c| c.active).count()
    }

    /// Returns the peak absolute sample level (`0..=32767`) observed in the last rendered block.
    pub fn peak_level(&self) -> i16 {
        self.last_peak
    }

    /// Returns the last peak meter reading normalized to `0..=100`.
    pub fn peak_percent(&self) -> u8 {
        (((self.last_peak as u32) * 100) / 32_767).min(100) as u8
    }

    /// Mixes `frames` mono PCM samples across all active channels with soft-knee limiting.
    pub fn render_block(&mut self, frames: usize) -> Vec<i16> {
        let mut out = Vec::with_capacity(frames);
        let mut peak: i32 = 0;
        let master = if self.muted {
            0i32
        } else {
            self.master_volume_pct as i32
        };

        for _ in 0..frames {
            let mut acc: i32 = 0;
            for ch in &mut self.channels {
                if !ch.active {
                    continue;
                }
                if ch.cursor >= ch.samples.len() {
                    if ch.looping && !ch.samples.is_empty() {
                        ch.cursor = 0;
                    } else {
                        ch.active = false;
                        continue;
                    }
                }
                let s = ch.samples[ch.cursor] as i32;
                ch.cursor += 1;
                if ch.cursor >= ch.samples.len() {
                    if ch.looping && !ch.samples.is_empty() {
                        ch.cursor = 0;
                    } else {
                        ch.active = false;
                    }
                }
                acc = acc.saturating_add((s * (ch.gain_pct as i32)) / 100);
            }

            let scaled = ((acc as i64) * (master as i64) / 100) as i32;
            let limited = soft_limit_i16(scaled);
            let abs = (limited as i32).abs();
            if abs > peak {
                peak = abs;
            }
            out.push(limited);
        }

        self.last_peak = peak.min(32_767) as i16;
        out
    }

    /// Renders `frames` mixed samples and encodes them as a mono 16-bit RIFF/WAVE file.
    pub fn render_wav_mono(&mut self, frames: usize, sample_rate: u32) -> Vec<u8> {
        let mixed = self.render_block(frames);
        encode_wav_pcm16_mono(&mixed, sample_rate)
    }
}

/// Encodes mono 16-bit signed PCM samples into a canonical 44-byte header RIFF/WAVE buffer.
pub fn encode_wav_pcm16_mono(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let eff_rate = if sample_rate == 0 {
        PCM_SAMPLE_RATE
    } else {
        sample_rate
    };
    let data_bytes_usize = samples.len().saturating_mul(2);
    let data_bytes = data_bytes_usize.min(u32::MAX as usize - 36) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = eff_rate.saturating_mul(2);
    let block_align: u16 = 2;
    let bits_per_sample: u16 = 16;

    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&riff_size.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk length
    wav.extend_from_slice(&1u16.to_le_bytes()); // Format = PCM (1)
    wav.extend_from_slice(&1u16.to_le_bytes()); // Channels = 1 (Mono)
    wav.extend_from_slice(&eff_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&block_align.to_le_bytes());
    wav.extend_from_slice(&bits_per_sample.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());

    let sample_limit = (data_bytes as usize) / 2;
    for &s in &samples[..sample_limit] {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

// ---------------------------------------------------------------------------
// 7. Wave 2 (`v87.0.0`) End-to-End Self-Test
// ---------------------------------------------------------------------------

/// Verifies RFC 1071 checksums, Ethernet/ARP/UDP/TCP wire codecs, RFC 1035 DNS query/parse
/// round-trip, HTTP/1.1 request/response codecs, local `http_fetch`, loopback `ping_ipv4`,
/// all 4 pure-integer PCM chimes, 16-band spectrum analyzer, and `ArmAudioMixer` + WAV export.
pub fn net_audio_v75_selftest() -> bool {
    // 1. RFC 1071 checksum verification (canonical RFC 1071 Section 3 vector + multi-slice fold)
    let rfc_vec = [0x00, 0x01, 0xF2, 0x03, 0xF4, 0xF5, 0xF6, 0xF7];
    if rfc1071_checksum(&rfc_vec) != 0x220D {
        return false;
    }
    let chained = checksum_finish(checksum_accumulate(
        checksum_accumulate(0, &rfc_vec[..4]),
        &rfc_vec[4..],
    ));
    if chained != 0x220D {
        return false;
    }

    // 2. Ethernet + ARP + UDP + TCP SYN/ACK wire codec round-trip + tamper detection
    let src_mac = DEFAULT_MAC;
    let dst_mac = GATEWAY_FALLBACK_MAC;
    let arp_rep = build_arp_reply_frame(dst_mac, DEFAULT_GATEWAY_IP, src_mac, DEFAULT_LOCAL_IP);
    match parse_arp_reply_frame(&arp_rep) {
        Some(p) if p.sha == dst_mac && p.spa == DEFAULT_GATEWAY_IP && p.tpa == DEFAULT_LOCAL_IP => {}
        _ => return false,
    }
    let udp_frame = match build_udp_ipv4_frame(
        src_mac,
        dst_mac,
        DEFAULT_LOCAL_IP,
        DEFAULT_DNS_IP,
        54_321,
        DNS_PORT,
        b"wmos-udp-ok",
    ) {
        Some(f) => f,
        None => return false,
    };
    match parse_udp_ipv4_frame(&udp_frame) {
        Some((ip, udp, payload))
            if ip.dst_ip == DEFAULT_DNS_IP
                && udp.src_port == 54_321
                && udp.dst_port == DNS_PORT
                && payload == b"wmos-udp-ok" => {}
        _ => return false,
    }
    let syn_frame = match build_tcp_syn_frame(
        src_mac,
        dst_mac,
        DEFAULT_LOCAL_IP,
        DEFAULT_GATEWAY_IP,
        55_001,
        HTTP_DEFAULT_PORT,
        0x1020_3040,
    ) {
        Some(f) => f,
        None => return false,
    };
    match parse_tcp_ipv4_frame(&syn_frame) {
        Some((ip, tcp, payload))
            if ip.protocol == IP_PROTO_TCP
                && tcp.src_port == 55_001
                && tcp.dst_port == HTTP_DEFAULT_PORT
                && tcp.seq == 0x1020_3040
                && tcp.flags == TCP_FLAG_SYN
                && payload.is_empty() => {}
        _ => return false,
    }
    let mut tampered_syn = syn_frame;
    let last_idx = tampered_syn.len() - 1;
    tampered_syn[last_idx] ^= 0xFF;
    if parse_tcp_ipv4_frame(&tampered_syn).is_some() {
        return false;
    }

    // 3. RFC 1035 DNS query build & A-record response parse round-trip (with compression pointer)
    let dns_q = build_dns_query("wmos.local", 0x574D);
    if dns_q.len() < 28
        || u16::from_be_bytes([dns_q[0], dns_q[1]]) != 0x574D
        || u16::from_be_bytes([dns_q[4], dns_q[5]]) != 1
        || dns_q[12] != 4
        || &dns_q[13..17] != b"wmos"
        || dns_q[17] != 5
        || &dns_q[18..23] != b"local"
        || dns_q[23] != 0
    {
        return false;
    }
    let mut dns_resp = dns_q.clone();
    dns_resp[2] = 0x81; // QR=1, RD=1
    dns_resp[3] = 0x80; // RA=1, RCODE=0
    dns_resp[6..8].copy_from_slice(&1u16.to_be_bytes()); // ANCOUNT = 1
    dns_resp.extend_from_slice(&[
        0xC0, 0x0C, // Pointer to QNAME at offset 12
        0x00, 0x01, // TYPE = A
        0x00, 0x01, // CLASS = IN
        0x00, 0x00, 0x00, 0x3C, // TTL = 60s
        0x00, 0x04, // RDLENGTH = 4
        10, 0, 2, 15,
    ]);
    if parse_dns_a_record(&dns_resp) != Some([10, 0, 2, 15]) {
        return false;
    }
    // Non-response query packet must be rejected by parse_dns_a_record
    if parse_dns_a_record(&dns_q).is_some() {
        return false;
    }

    // 4. HTTP/1.1 request build, TCP PSH+ACK encapsulation & response parse round-trip
    let http_get = build_http_get("wmos.local", "/status");
    let http_get_str = match core::str::from_utf8(&http_get) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if !http_get_str.starts_with("GET /status HTTP/1.1\r\n")
        || !http_get_str.contains("Host: wmos.local\r\n")
        || !http_get_str.ends_with("\r\n\r\n")
    {
        return false;
    }
    let psh_ack_frame = match build_tcp_ack_frame(
        src_mac,
        dst_mac,
        DEFAULT_LOCAL_IP,
        DEFAULT_GATEWAY_IP,
        55_001,
        HTTP_DEFAULT_PORT,
        0x1020_3041,
        0x2030_4051,
        TCP_FLAG_PSH,
        &http_get,
    ) {
        Some(f) => f,
        None => return false,
    };
    match parse_tcp_ipv4_frame(&psh_ack_frame) {
        Some((_, tcp, payload))
            if tcp.flags == (TCP_FLAG_ACK | TCP_FLAG_PSH)
                && tcp.ack == 0x2030_4051
                && payload == http_get.as_slice() => {}
        _ => return false,
    }
    let raw_body = "<html><head><title>WMOS Test</title></head><body>OK</body></html>";
    let raw_resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
        raw_body.len(),
        raw_body
    );
    match parse_http_response(raw_resp.as_bytes()) {
        Some(r)
            if r.status_code == 200
                && r.title == "WMOS Test"
                && r.content_type.contains("text/html")
                && r.body == raw_body => {}
        _ => return false,
    }
    let chunked_resp = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n19\r\n<title>Chunked OK</title>\r\n5\r\nHello\r\n0\r\n\r\n";
    match parse_http_response(chunked_resp) {
        Some(r) if r.status_code == 200 && r.title == "Chunked OK" && r.body.ends_with("Hello") => {}
        _ => return false,
    }
    if parse_http_response(b"NOT_HTTP").is_some() {
        return false;
    }

    // 5. Local live system pages via http_fetch + loopback ping_ipv4
    let home = http_fetch("http://wmos.local/");
    if home.status_code != 200
        || home.title.is_empty()
        || !home.content_type.contains("text/html")
        || !home.body.contains("WMOS ARM64")
        || !home.body.contains("Kernel Heap")
    {
        return false;
    }
    let status_page = http_fetch("http://wmos.local/status");
    let docs_page = http_fetch("http://wmos.local/docs");
    let about_page = http_fetch("about:wmos");
    if status_page.status_code != 200 || docs_page.status_code != 200 || about_page.status_code != 200
    {
        return false;
    }
    let (ping_ok, ping_rtt) = ping_ipv4([127, 0, 0, 1]);
    if !ping_ok || ping_rtt == 0 {
        return false;
    }

    // 6. All 4 pure-integer 48 kHz PCM chimes non-silent with bipolar AC excursion
    let mut chime0_buf = Vec::new();
    let mut chime1_buf = Vec::new();
    for id in 0..4u8 {
        let pcm = synth_pcm_chime(id);
        if pcm.len() < 4_000 {
            return false;
        }
        let mut min_s: i16 = 0;
        let mut max_s: i16 = 0;
        for &s in &pcm {
            if s < min_s {
                min_s = s;
            }
            if s > max_s {
                max_s = s;
            }
        }
        if max_s < 2_000 || min_s > -2_000 {
            return false;
        }
        if id == 0 {
            chime0_buf = pcm;
        } else if id == 1 {
            chime1_buf = pcm;
        }
    }

    // 7. Built-in 4-track playlist & 16-band spectrum analyzer non-zero and dynamic
    let tracks = playlist();
    if tracks.len() != 4 || tracks[0].title != "Sequoia Nocturne" || tracks[3].title != "Cupertino Rain"
    {
        return false;
    }
    for (ti, trk) in tracks.iter().enumerate() {
        if trk.title.is_empty() || trk.artist.is_empty() || trk.bpm == 0 || trk.duration_sec == 0 {
            return false;
        }
        let bars_a = sample_spectrum_bars(ti, 12);
        let bars_b = sample_spectrum_bars(ti, 47);
        let sum_a: u32 = bars_a.iter().map(|&v| v as u32).sum();
        if sum_a == 0 || bars_a.iter().any(|&v| v > 100) || bars_a == bars_b {
            return false;
        }
    }

    // 8. 4-channel ArmAudioMixer + mute toggle + peak meter + RIFF/WAVE header verification
    let mut mixer = ArmAudioMixer::new();
    mixer.set_master_volume(90);
    if mixer.master_volume() != 90
        || !mixer.load_channel(0, chime0_buf, 80, false)
        || !mixer.load_channel(1, chime1_buf, 70, false)
        || mixer.active_channels() != 2
    {
        return false;
    }
    let mixed = mixer.render_block(1_024);
    if mixed.len() != 1_024 || mixer.peak_level() < 1_000 || mixer.peak_percent() == 0 {
        return false;
    }

    // Mute toggle silences block and drops peak to zero
    if !mixer.toggle_mute() || !mixer.is_muted() {
        return false;
    }
    let muted_block = mixer.render_block(128);
    if muted_block.iter().any(|&s| s != 0) || mixer.peak_level() != 0 {
        return false;
    }
    mixer.set_muted(false);

    // RIFF/WAVE PCM16 mono header & payload verification
    let wav = encode_wav_pcm16_mono(&mixed, PCM_SAMPLE_RATE);
    let expected_data_bytes = (mixed.len() * 2) as u32;
    if wav.len() != 44 + (expected_data_bytes as usize)
        || &wav[0..4] != b"RIFF"
        || u32::from_le_bytes([wav[4], wav[5], wav[6], wav[7]]) != 36 + expected_data_bytes
        || &wav[8..12] != b"WAVE"
        || &wav[12..16] != b"fmt "
        || u16::from_le_bytes([wav[20], wav[21]]) != 1
        || u16::from_le_bytes([wav[22], wav[23]]) != 1
        || u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]) != PCM_SAMPLE_RATE
        || u16::from_le_bytes([wav[34], wav[35]]) != 16
        || &wav[36..40] != b"data"
        || u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]) != expected_data_bytes
    {
        return false;
    }

    true
}

// ---------------------------------------------------------------------------
// 8. Wave 3 (`v87.0.0`) Shared Core Stack Self-Test
// ---------------------------------------------------------------------------

struct MemBlockDevice {
    sectors: Vec<[u8; 512]>,
}

impl BlockRead512 for MemBlockDevice {
    fn read_sector(&self, lba: u64, out: &mut [u8; 512]) -> bool {
        let idx = match usize::try_from(lba) {
            Ok(i) => i,
            Err(_) => return false,
        };
        if idx >= self.sectors.len() {
            return false;
        }
        out.copy_from_slice(&self.sectors[idx]);
        true
    }
}

fn fat32_lfn_csum(short_name: &[u8; 11]) -> u8 {
    let mut sum: u8 = 0;
    for &b in short_name {
        sum = ((sum & 1) << 7).wrapping_add(sum >> 1).wrapping_add(b);
    }
    sum
}

fn write_fat32_entry(sec: &mut [u8; 512], slot: usize, entry: [u8; 32]) {
    let off = slot * 32;
    sec[off..off + 32].copy_from_slice(&entry);
}

fn make_fat32_lfn_entry(ord: u8, chars_u16: &[u16; 13], csum: u8) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0] = ord;
    e[11] = 0x0F;
    e[12] = 0;
    e[13] = csum;
    for i in 0..5 {
        let b = chars_u16[i].to_le_bytes();
        e[1 + i * 2] = b[0];
        e[2 + i * 2] = b[1];
    }
    for i in 0..6 {
        let b = chars_u16[5 + i].to_le_bytes();
        e[14 + i * 2] = b[0];
        e[15 + i * 2] = b[1];
    }
    for i in 0..2 {
        let b = chars_u16[11 + i].to_le_bytes();
        e[28 + i * 2] = b[0];
        e[29 + i * 2] = b[1];
    }
    e
}

fn make_fat32_short_entry(short: [u8; 11], attr: u8, cluster: u32, size: u32) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0..11].copy_from_slice(&short);
    e[11] = attr;
    let hi = ((cluster >> 16) as u16).to_le_bytes();
    let lo = (cluster as u16).to_le_bytes();
    e[20..22].copy_from_slice(&hi);
    e[26..28].copy_from_slice(&lo);
    e[28..32].copy_from_slice(&size.to_le_bytes());
    e
}

fn push_png_chunk(out: &mut Vec<u8>, tag: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(tag);
    out.extend_from_slice(body);
    let crc = CoreMediaCodec::crc32_ieee(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn paeth_ref(a: u8, b: u8, c: u8) -> u8 {
    let ai = a as i32;
    let bi = b as i32;
    let ci = c as i32;
    let p = ai + bi - ci;
    let pa = (p - ai).abs();
    let pb = (p - bi).abs();
    let pc = (p - ci).abs();
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Verifies `wmos_core::shared_stack` integration on ARM64:
/// 1. Synthetic FAT32 volume (BPB, multi-cluster FAT chain, loop guard, UTF-16LE LFN + 8.3 lookup) via `vfs::mount_and_read_fat32`.
/// 2. `CoreHttpCodec` GET/POST + RFC 6265 `Cookie:` formatting + case-insensitive headers + bounded chunked decode.
/// 3. `CoreMediaCodec` PNG `IHDR` + stored-zlib `IDAT` decode exercising all 5 filters (`None`/`Sub`/`Up`/`Average`/`Paeth`).
/// 4. `CoreMediaCodec` 16-bit PCM `RIFF`/`WAVE` header parse & sample extraction round-trip.
pub fn arm64_core_stack_v86_selftest() -> bool {
    // 1. Synthetic FAT32 image: 1 sector/cluster, 1 reserved sector, 1 FAT (1 sector), 10 total sectors.
    // Layout: LBA 0=BPB, LBA 1=FAT, LBA 2=cluster 2 (root dir), LBA 3..4=cluster 3..4 (chained LFN file),
    // LBA 5=cluster 5 (subdir), LBA 6=cluster 6 (file in subdir), LBA 7=cluster 7 (cycle loop test).
    let mut dev = MemBlockDevice {
        sectors: vec![[0u8; 512]; 10],
    };
    {
        let bpb = &mut dev.sectors[0];
        bpb[11..13].copy_from_slice(&512u16.to_le_bytes()); // bytes_per_sector
        bpb[13] = 1; // sectors_per_cluster
        bpb[14..16].copy_from_slice(&1u16.to_le_bytes()); // reserved_sectors
        bpb[16] = 1; // num_fats
        bpb[17..19].copy_from_slice(&0u16.to_le_bytes()); // root_entry_count (0 for FAT32)
        bpb[19..21].copy_from_slice(&0u16.to_le_bytes()); // total_sectors_16 (0 for FAT32)
        bpb[22..24].copy_from_slice(&0u16.to_le_bytes()); // fat_size_16 (0 for FAT32)
        bpb[32..36].copy_from_slice(&10u32.to_le_bytes()); // total_sectors_32
        bpb[36..40].copy_from_slice(&1u32.to_le_bytes()); // fat_size_32
        bpb[44..48].copy_from_slice(&2u32.to_le_bytes()); // root_cluster
        bpb[510] = 0x55;
        bpb[511] = 0xAA;
    }
    {
        let fat = &mut dev.sectors[1];
        let set_fat = |buf: &mut [u8; 512], cl: usize, val: u32| {
            let off = cl * 4;
            buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
        };
        set_fat(fat, 0, 0x0FFF_FFF8);
        set_fat(fat, 1, 0x0FFF_FFFF);
        set_fat(fat, 2, 0x0FFF_FFFF); // root dir EOC
        set_fat(fat, 3, 4); // LFN file continues at cluster 4
        set_fat(fat, 4, 0x0FFF_FFFF); // LFN file EOC
        set_fat(fat, 5, 0x0FFF_FFFF); // subdir EOC
        set_fat(fat, 6, 0x0FFF_FFFF); // subdir file EOC
        set_fat(fat, 7, 8); // intentional cycle 7 -> 8 -> 7
        set_fat(fat, 8, 7);
    }

    // Long file name across 2 LFN entries: "wmos_shared_stack_v86.txt" (25 chars)
    let long_name = "wmos_shared_stack_v86.txt";
    let mut name_units: Vec<u16> = long_name.encode_utf16().collect();
    name_units.push(0x0000);
    while name_units.len() < 26 {
        name_units.push(0xFFFF);
    }
    let mut lfn1 = [0xFFFFu16; 13];
    let mut lfn2 = [0xFFFFu16; 13];
    lfn1.copy_from_slice(&name_units[0..13]);
    lfn2.copy_from_slice(&name_units[13..26]);

    let short_lfn = *b"WMOSSH~1TXT";
    let csum = fat32_lfn_csum(&short_lfn);
    let mut file_payload = vec![b'A'; 512];
    file_payload.extend_from_slice(b"WMOS-V86-FAT32-CHAIN-OK!");
    let file_len = file_payload.len() as u32;

    write_fat32_entry(&mut dev.sectors[2], 0, make_fat32_lfn_entry(0x42, &lfn2, csum));
    write_fat32_entry(&mut dev.sectors[2], 1, make_fat32_lfn_entry(0x01, &lfn1, csum));
    write_fat32_entry(
        &mut dev.sectors[2],
        2,
        make_fat32_short_entry(short_lfn, 0x20, 3, file_len),
    );
    write_fat32_entry(
        &mut dev.sectors[2],
        3,
        make_fat32_short_entry(*b"DOCS       ", 0x10, 5, 0),
    );
    dev.sectors[3].copy_from_slice(&file_payload[..512]);
    let tail = &file_payload[512..];
    dev.sectors[4][..tail.len()].copy_from_slice(tail);

    let note_bytes = b"ARM64-CORE-FAT32";
    write_fat32_entry(
        &mut dev.sectors[5],
        0,
        make_fat32_short_entry(*b"NOTE    TXT", 0x20, 6, note_bytes.len() as u32),
    );
    dev.sectors[6][..note_bytes.len()].copy_from_slice(note_bytes);

    let vol = match CoreFat32Volume::mount(&dev, 0) {
        Some(v) => v,
        None => return false,
    };
    if vol.follow_chain(7, 16).is_some() {
        return false; // cycle must be rejected
    }
    if vfs::mount_and_read_fat32(&dev, 0, "/wmos_shared_stack_v86.txt", 4096).as_deref()
        != Some(file_payload.as_slice())
    {
        return false;
    }
    if vfs::mount_and_read_fat32(&dev, 0, "/docs/note.txt", 128).as_deref()
        != Some(note_bytes.as_slice())
    {
        return false;
    }
    if vfs::mount_and_read_fat32(&dev, 0, "/wmos_shared_stack_v86.txt/sub", 4096).is_some() {
        return false; // cannot traverse past regular file
    }
    // Reject bad BPB signature
    let mut bad_dev = MemBlockDevice {
        sectors: vec![[0u8; 512]; 4],
    };
    bad_dev.sectors[0][510] = 0x00;
    if CoreFat32Volume::mount(&bad_dev, 0).is_some() {
        return false;
    }

    // 2. HTTP/1.1 GET/POST + RFC 6265 Cookie + case-insensitive headers + chunked decode
    let get_req = build_http_get_with_cookies(
        "wmos.local",
        "/api/v86",
        &[("sid", "abc123"), ("theme", "glass")],
    );
    let get_str = match core::str::from_utf8(&get_req) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if !get_str.starts_with("GET /api/v86 HTTP/1.1\r\n")
        || !get_str.contains("Cookie: sid=abc123; theme=glass\r\n")
    {
        return false;
    }
    let post_req = build_http_post_with_cookies(
        "wmos.local",
        "/submit",
        "application/json",
        b"{\"ok\":true}",
        &[("csrf", "xyz")],
    );
    let post_str = match core::str::from_utf8(&post_req) {
        Ok(s) => s,
        Err(_) => return false,
    };
    if !post_str.starts_with("POST /submit HTTP/1.1\r\n")
        || !post_str.contains("Content-Type: application/json\r\n")
        || !post_str.contains("Content-Length: 11\r\n")
        || !post_str.contains("Cookie: csrf=xyz\r\n")
        || !post_str.ends_with("{\"ok\":true}")
    {
        return false;
    }
    let chunked_wire = b"HTTP/1.1 200 OK\r\ntRaNsFeR-eNcOdInG: Chunked\r\ncOnTeNt-TyPe: text/plain\r\nSet-Cookie: sid=next; Path=/\r\n\r\n5;ext=1\r\nWMOS-\r\n3\r\nv86\r\n0\r\n\r\n";
    let (head, body) = match CoreHttpCodec::parse_response(chunked_wire, 64) {
        Some(pair) => pair,
        None => return false,
    };
    if head.status_code != 200
        || !head.chunked
        || head.header("content-type") != Some("text/plain")
        || head.set_cookies.len() != 1
        || body != b"WMOS-v86"
    {
        return false;
    }
    if CoreHttpCodec::decode_chunked_body(b"5\r\nWMOS-\r\n0\r\n\r\n", 4).is_some() {
        return false; // max_bytes cap must reject
    }

    // 3. PNG IHDR + stored zlib IDAT decode covering all 5 filters (None, Sub, Up, Average, Paeth)
    let w = 4usize;
    let h = 5usize;
    let bpp = 3usize;
    let row_bytes = w * bpp;
    let expected_rgb: Vec<u8> = (0..(h * row_bytes))
        .map(|i| ((i * 37 + 13) & 0xFF) as u8)
        .collect();
    let mut raw_scanlines = Vec::with_capacity(h * (1 + row_bytes));
    for y in 0..h {
        let filter = y as u8; // 0=None, 1=Sub, 2=Up, 3=Average, 4=Paeth
        raw_scanlines.push(filter);
        let cur = &expected_rgb[y * row_bytes..(y + 1) * row_bytes];
        for x in 0..row_bytes {
            let left = if x >= bpp { cur[x - bpp] } else { 0 };
            let up = if y > 0 {
                expected_rgb[(y - 1) * row_bytes + x]
            } else {
                0
            };
            let up_left = if y > 0 && x >= bpp {
                expected_rgb[(y - 1) * row_bytes + x - bpp]
            } else {
                0
            };
            let pred = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => (((left as u16) + (up as u16)) / 2) as u8,
                _ => paeth_ref(left, up, up_left),
            };
            raw_scanlines.push(cur[x].wrapping_sub(pred));
        }
    }
    let mut zlib_stream = Vec::with_capacity(2 + 5 + raw_scanlines.len() + 4);
    zlib_stream.push(0x78); // CMF: CM=8, CINFO=7
    zlib_stream.push(0x01); // FLG: (0x7801 % 31 == 0)
    let raw_len = raw_scanlines.len() as u16;
    zlib_stream.push(0x01); // BFINAL=1, BTYPE=00 (stored)
    zlib_stream.extend_from_slice(&raw_len.to_le_bytes());
    zlib_stream.extend_from_slice(&(!raw_len).to_le_bytes());
    zlib_stream.extend_from_slice(&raw_scanlines);
    zlib_stream.extend_from_slice(&CoreMediaCodec::adler32(&raw_scanlines).to_be_bytes());

    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&(w as u32).to_be_bytes());
    ihdr[4..8].copy_from_slice(&(h as u32).to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // RGB
    push_png_chunk(&mut png, b"IHDR", &ihdr);
    push_png_chunk(&mut png, b"IDAT", &zlib_stream);
    push_png_chunk(&mut png, b"IEND", &[]);

    let (png_hdr, decoded_rgb) = match decode_png_rgb_stored(&png, 64) {
        Some(pair) => pair,
        None => return false,
    };
    if png_hdr.width != 4 || png_hdr.height != 5 || decoded_rgb != expected_rgb {
        return false;
    }
    let mut bad_png = png;
    bad_png[0] = 0x00;
    if parse_png_header(&bad_png).is_some() {
        return false;
    }

    // 4. WAV 16-bit PCM parse & sample extraction round-trip
    let pcm_in: [i16; 6] = [0, 1234, -5678, 16_384, -32_767, 32_767];
    let wav = encode_wav_pcm16_mono(&pcm_in, PCM_SAMPLE_RATE);
    let (wav_hdr, pcm_out) = match parse_wav_pcm16_samples(&wav, 16) {
        Some(pair) => pair,
        None => return false,
    };
    if wav_hdr.channels != 1
        || wav_hdr.sample_rate != PCM_SAMPLE_RATE
        || wav_hdr.bits_per_sample != 16
        || pcm_out.as_slice() != pcm_in.as_slice()
    {
        return false;
    }
    if parse_wav_pcm16_samples(&wav[..20], 16).is_some() {
        return false; // truncated WAV must fail
    }

    true
}
