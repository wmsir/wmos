//! RFC 8200 IPv6, RFC 4291/5952 addressing, RFC 4443 ICMPv6, and RFC 4861 NDP/SLAAC.

use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};

/// Ethernet EtherType for IPv6 frames.
#[allow(dead_code)]
pub const ETH_TYPE_IPV6: u16 = 0x86DD;
/// Fixed IPv6 base header length in bytes.
#[allow(dead_code)]
pub const IPV6_HEADER_LEN: usize = 40;
/// IPv6 Next Header value for TCP.
#[allow(dead_code)]
pub const NEXT_HDR_TCP: u8 = 6;
/// IPv6 Next Header value for UDP.
#[allow(dead_code)]
pub const NEXT_HDR_UDP: u8 = 17;
/// IPv6 Next Header value for ICMPv6.
#[allow(dead_code)]
pub const NEXT_HDR_ICMPV6: u8 = 58;

/// ICMPv6 Echo Request type.
#[allow(dead_code)]
pub const ICMPV6_ECHO_REQUEST: u8 = 128;
/// ICMPv6 Echo Reply type.
#[allow(dead_code)]
pub const ICMPV6_ECHO_REPLY: u8 = 129;
/// NDP Router Solicitation type (RFC 4861 §4.1).
#[allow(dead_code)]
pub const ICMPV6_ROUTER_SOLICITATION: u8 = 133;
/// NDP Router Advertisement type (RFC 4861 §4.2).
#[allow(dead_code)]
pub const ICMPV6_ROUTER_ADVERTISEMENT: u8 = 134;
/// NDP Neighbor Solicitation type (RFC 4861 §4.3).
#[allow(dead_code)]
pub const ICMPV6_NEIGHBOR_SOLICITATION: u8 = 135;
/// NDP Neighbor Advertisement type (RFC 4861 §4.4).
#[allow(dead_code)]
pub const ICMPV6_NEIGHBOR_ADVERTISEMENT: u8 = 136;

/// NDP option: Source Link-Layer Address (8 bytes).
#[allow(dead_code)]
pub const NDP_OPT_SRC_LINK_ADDR: u8 = 1;
/// NDP option: Target Link-Layer Address (8 bytes).
#[allow(dead_code)]
pub const NDP_OPT_TGT_LINK_ADDR: u8 = 2;
/// NDP option: Prefix Information (32 bytes).
#[allow(dead_code)]
pub const NDP_OPT_PREFIX_INFO: u8 = 3;
/// NDP option: MTU (8 bytes).
#[allow(dead_code)]
pub const NDP_OPT_MTU: u8 = 5;

const NDP_CACHE_SIZE: usize = 32;

/// 128-bit IPv6 address (network byte order).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Ipv6Addr(pub [u8; 16]);

#[allow(dead_code)]
impl Ipv6Addr {
    /// Unspecified address (`::`).
    pub const UNSPECIFIED: Self = Self([0; 16]);
    /// Loopback address (`::1`).
    pub const LOOPBACK: Self = Self([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    /// Link-local all-nodes multicast (`ff02::1`).
    pub const ALL_NODES_LINK_LOCAL: Self =
        Self([0xFF, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    /// Link-local all-routers multicast (`ff02::2`).
    pub const ALL_ROUTERS_LINK_LOCAL: Self =
        Self([0xFF, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);

    /// Constructs an IPv6 address from 16 big-endian octets.
    pub const fn from_octets(octets: [u8; 16]) -> Self {
        Self(octets)
    }

    /// Returns the 16 big-endian octets of this address.
    pub const fn octets(&self) -> [u8; 16] {
        self.0
    }

    /// Constructs an IPv6 address from eight 16-bit segments.
    pub const fn from_segments(segs: [u16; 8]) -> Self {
        Self([
            (segs[0] >> 8) as u8,
            segs[0] as u8,
            (segs[1] >> 8) as u8,
            segs[1] as u8,
            (segs[2] >> 8) as u8,
            segs[2] as u8,
            (segs[3] >> 8) as u8,
            segs[3] as u8,
            (segs[4] >> 8) as u8,
            segs[4] as u8,
            (segs[5] >> 8) as u8,
            segs[5] as u8,
            (segs[6] >> 8) as u8,
            segs[6] as u8,
            (segs[7] >> 8) as u8,
            segs[7] as u8,
        ])
    }

    /// Returns the eight 16-bit big-endian segments of this address.
    pub const fn segments(&self) -> [u16; 8] {
        let b = self.0;
        [
            u16::from_be_bytes([b[0], b[1]]),
            u16::from_be_bytes([b[2], b[3]]),
            u16::from_be_bytes([b[4], b[5]]),
            u16::from_be_bytes([b[6], b[7]]),
            u16::from_be_bytes([b[8], b[9]]),
            u16::from_be_bytes([b[10], b[11]]),
            u16::from_be_bytes([b[12], b[13]]),
            u16::from_be_bytes([b[14], b[15]]),
        ]
    }

    /// Returns `true` if this address is `::`.
    pub const fn is_unspecified(&self) -> bool {
        let b = self.0;
        (b[0] | b[1] | b[2] | b[3] | b[4] | b[5] | b[6] | b[7] | b[8] | b[9] | b[10] | b[11]
            | b[12] | b[13] | b[14] | b[15])
            == 0
    }

    /// Returns `true` if this address is in `fe80::/10`.
    pub const fn is_link_local(&self) -> bool {
        self.0[0] == 0xFE && (self.0[1] & 0xC0) == 0x80
    }

    /// Returns `true` if this address is multicast (`ff00::/8`).
    pub const fn is_multicast(&self) -> bool {
        self.0[0] == 0xFF
    }

    /// Derives the 64-bit modified EUI-64 interface identifier from a 48-bit MAC address
    /// (flips the Universal/Local bit `mac[0] ^ 0x02` and inserts `ff:fe` in the middle).
    pub const fn eui64_interface_id(mac: [u8; 6]) -> [u8; 8] {
        [
            mac[0] ^ 0x02,
            mac[1],
            mac[2],
            0xFF,
            0xFE,
            mac[3],
            mac[4],
            mac[5],
        ]
    }

    /// Derives a link-local IPv6 address (`fe80::/64` + modified EUI-64) from a 48-bit MAC.
    pub const fn from_mac_eui64_link_local(mac: [u8; 6]) -> Self {
        let iid = Self::eui64_interface_id(mac);
        Self([
            0xFE, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, iid[0], iid[1], iid[2], iid[3], iid[4],
            iid[5], iid[6], iid[7],
        ])
    }

    /// Combines a 64-bit SLAAC network prefix with the modified EUI-64 identifier from `mac`.
    pub const fn from_slaac_prefix(prefix64: [u8; 8], mac: [u8; 6]) -> Self {
        let iid = Self::eui64_interface_id(mac);
        Self([
            prefix64[0],
            prefix64[1],
            prefix64[2],
            prefix64[3],
            prefix64[4],
            prefix64[5],
            prefix64[6],
            prefix64[7],
            iid[0],
            iid[1],
            iid[2],
            iid[3],
            iid[4],
            iid[5],
            iid[6],
            iid[7],
        ])
    }

    /// Computes the solicited-node multicast address (`ff02::1:ffXX:XXXX`, RFC 4291 §2.7.1).
    pub const fn solicited_node_multicast(&self) -> Self {
        Self([
            0xFF, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x01, 0xFF, self.0[13], self.0[14], self.0[15],
        ])
    }

    /// Maps an IPv6 multicast address to its Ethernet multicast MAC (`33:33:XX:XX:XX:XX`, RFC 2464).
    pub const fn multicast_mac(&self) -> [u8; 6] {
        [0x33, 0x33, self.0[12], self.0[13], self.0[14], self.0[15]]
    }

    /// Parses an IPv6 textual address per RFC 4291 / RFC 5952, including `::` zero-compression.
    pub fn parse(s: &str) -> Option<Self> {
        if s.is_empty() || s.len() > 39 {
            return None;
        }

        if let Some(pos) = s.find("::") {
            let left_str = &s[..pos];
            let right_str = &s[pos + 2..];
            if right_str.contains("::") {
                return None;
            }
            if left_str.ends_with(':') || right_str.starts_with(':') {
                return None;
            }

            let left = parse_hextet_list(left_str)?;
            let right = parse_hextet_list(right_str)?;
            if left.len() + right.len() >= 8 {
                return None;
            }

            let mut segs = [0u16; 8];
            for (i, &v) in left.iter().enumerate() {
                segs[i] = v;
            }
            let right_start = 8 - right.len();
            for (i, &v) in right.iter().enumerate() {
                segs[right_start + i] = v;
            }
            Some(Self::from_segments(segs))
        } else {
            let list = parse_hextet_list(s)?;
            if list.len() != 8 {
                return None;
            }
            let mut segs = [0u16; 8];
            segs.copy_from_slice(&list);
            Some(Self::from_segments(segs))
        }
    }

    /// Formats the IPv6 address using RFC 5952 canonical lowercase zero-compressed notation.
    pub fn format(&self) -> String {
        let segs = self.segments();

        let mut best_start = 0usize;
        let mut best_len = 0usize;
        let mut cur_start = 0usize;
        let mut cur_len = 0usize;

        for (i, &seg) in segs.iter().enumerate() {
            if seg == 0 {
                if cur_len == 0 {
                    cur_start = i;
                }
                cur_len += 1;
                if cur_len > best_len {
                    best_start = cur_start;
                    best_len = cur_len;
                }
            } else {
                cur_len = 0;
            }
        }

        let mut out = String::with_capacity(39);
        if best_len >= 2 {
            for (i, &seg) in segs[..best_start].iter().enumerate() {
                if i > 0 {
                    out.push(':');
                }
                push_lower_hex_u16(&mut out, seg);
            }
            out.push_str("::");
            let tail_start = best_start + best_len;
            for (i, &seg) in segs[tail_start..].iter().enumerate() {
                if i > 0 {
                    out.push(':');
                }
                push_lower_hex_u16(&mut out, seg);
            }
        } else {
            for (i, &seg) in segs.iter().enumerate() {
                if i > 0 {
                    out.push(':');
                }
                push_lower_hex_u16(&mut out, seg);
            }
        }
        out
    }
}

impl fmt::Display for Ipv6Addr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.format())
    }
}

fn parse_hextet_list(part: &str) -> Option<Vec<u16>> {
    if part.is_empty() {
        return Some(Vec::new());
    }
    let mut out = Vec::with_capacity(8);
    for seg_str in part.split(':') {
        if seg_str.is_empty() || seg_str.len() > 4 {
            return None;
        }
        if !seg_str.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let val = u16::from_str_radix(seg_str, 16).ok()?;
        out.push(val);
        if out.len() > 8 {
            return None;
        }
    }
    Some(out)
}

fn push_lower_hex_u16(out: &mut String, val: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    if val == 0 {
        out.push('0');
        return;
    }
    let mut started = false;
    for shift in [12u32, 8, 4, 0] {
        let nib = ((val >> shift) & 0xF) as usize;
        if nib != 0 || started {
            out.push(HEX[nib] as char);
            started = true;
        }
    }
}

/// 40-byte RFC 8200 IPv6 fixed header.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ipv6Header {
    pub traffic_class: u8,
    pub flow_label: u32,
    pub payload_len: u16,
    pub next_header: u8,
    pub hop_limit: u8,
    pub src: Ipv6Addr,
    pub dst: Ipv6Addr,
}

#[allow(dead_code)]
impl Ipv6Header {
    /// Constructs a standard IPv6 header with version 6 and zero traffic class / flow label.
    pub const fn new(
        src: Ipv6Addr,
        dst: Ipv6Addr,
        next_header: u8,
        payload_len: u16,
        hop_limit: u8,
    ) -> Self {
        Self {
            traffic_class: 0,
            flow_label: 0,
            payload_len,
            next_header,
            hop_limit,
            src,
            dst,
        }
    }

    /// Serializes the 40-byte IPv6 header in network byte order.
    pub fn to_bytes(&self) -> [u8; IPV6_HEADER_LEN] {
        let mut buf = [0u8; IPV6_HEADER_LEN];
        let vtcfl: u32 =
            (6u32 << 28) | ((self.traffic_class as u32) << 20) | (self.flow_label & 0x000F_FFFF);
        buf[0..4].copy_from_slice(&vtcfl.to_be_bytes());
        buf[4..6].copy_from_slice(&self.payload_len.to_be_bytes());
        buf[6] = self.next_header;
        buf[7] = self.hop_limit;
        buf[8..24].copy_from_slice(&self.src.0);
        buf[24..40].copy_from_slice(&self.dst.0);
        buf
    }

    /// Parses a 40-byte IPv6 header, verifying version field `== 6`.
    pub fn parse(buf: &[u8]) -> Option<Self> {
        if buf.len() < IPV6_HEADER_LEN {
            return None;
        }
        let vtcfl = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
        if (vtcfl >> 28) != 6 {
            return None;
        }
        let mut src = [0u8; 16];
        let mut dst = [0u8; 16];
        src.copy_from_slice(&buf[8..24]);
        dst.copy_from_slice(&buf[24..40]);
        Some(Self {
            traffic_class: ((vtcfl >> 20) & 0xFF) as u8,
            flow_label: vtcfl & 0x000F_FFFF,
            payload_len: u16::from_be_bytes([buf[4], buf[5]]),
            next_header: buf[6],
            hop_limit: buf[7],
            src: Ipv6Addr(src),
            dst: Ipv6Addr(dst),
        })
    }
}

/// Builds a complete IPv6 packet (`40-byte header || payload`), updating `payload_len`.
#[allow(dead_code)]
pub fn build_ipv6_packet(mut header: Ipv6Header, payload: &[u8]) -> Option<Vec<u8>> {
    let payload_len = u16::try_from(payload.len()).ok()?;
    header.payload_len = payload_len;
    let mut pkt = Vec::with_capacity(IPV6_HEADER_LEN + payload.len());
    pkt.extend_from_slice(&header.to_bytes());
    pkt.extend_from_slice(payload);
    Some(pkt)
}

/// Parses an IPv6 packet into `(Ipv6Header, payload_slice)`.
#[allow(dead_code)]
pub fn parse_ipv6_packet(buf: &[u8]) -> Option<(Ipv6Header, &[u8])> {
    let hdr = Ipv6Header::parse(buf)?;
    let end = IPV6_HEADER_LEN.checked_add(hdr.payload_len as usize)?;
    if buf.len() < end {
        return None;
    }
    Some((hdr, &buf[IPV6_HEADER_LEN..end]))
}

/// Computes the RFC 8200 §8.1 ones-complement checksum over the IPv6 pseudo-header and payload.
#[allow(dead_code)]
pub fn upper_layer_checksum(src: Ipv6Addr, dst: Ipv6Addr, next_header: u8, payload: &[u8]) -> u16 {
    let mut sum: u32 = 0;

    for i in (0..16).step_by(2) {
        sum += u16::from_be_bytes([src.0[i], src.0[i + 1]]) as u32;
        sum += u16::from_be_bytes([dst.0[i], dst.0[i + 1]]) as u32;
    }

    let len32 = payload.len() as u32;
    sum += len32 >> 16;
    sum += len32 & 0xFFFF;
    sum += next_header as u32;

    let mut i = 0usize;
    while i + 1 < payload.len() {
        sum += u16::from_be_bytes([payload[i], payload[i + 1]]) as u32;
        i += 2;
    }
    if i < payload.len() {
        sum += (payload[i] as u32) << 8;
    }

    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Computes the RFC 4443 §2.3 ICMPv6 checksum over the IPv6 pseudo-header and ICMPv6 payload.
#[allow(dead_code)]
pub fn icmpv6_checksum(src: Ipv6Addr, dst: Ipv6Addr, payload: &[u8]) -> u16 {
    upper_layer_checksum(src, dst, NEXT_HDR_ICMPV6, payload)
}

/// Verifies an ICMPv6 packet checksum (valid packets fold to `0`).
#[allow(dead_code)]
pub fn verify_icmpv6_checksum(src: Ipv6Addr, dst: Ipv6Addr, payload: &[u8]) -> bool {
    payload.len() >= 4 && icmpv6_checksum(src, dst, payload) == 0
}

/// Parsed NDP Router Solicitation (ICMPv6 type 133).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RouterSolicitation {
    pub src_link_addr: Option<[u8; 6]>,
}

/// Parsed NDP Prefix Information Option (option type 3, 32 bytes).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PrefixInfoOption {
    pub prefix_len: u8,
    pub on_link: bool,
    pub autonomous: bool,
    pub valid_lifetime: u32,
    pub preferred_lifetime: u32,
    pub prefix: Ipv6Addr,
}

#[allow(dead_code)]
impl PrefixInfoOption {
    /// Extracts the upper 64-bit network prefix when `prefix_len == 64`.
    pub const fn prefix64(&self) -> Option<[u8; 8]> {
        if self.prefix_len != 64 {
            return None;
        }
        let b = self.prefix.0;
        Some([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
    }
}

/// Parsed NDP Router Advertisement (ICMPv6 type 134).
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RouterAdvertisement {
    pub cur_hop_limit: u8,
    pub managed_flag: bool,
    pub other_flag: bool,
    pub router_lifetime: u16,
    pub reachable_time: u32,
    pub retrans_timer: u32,
    pub src_link_addr: Option<[u8; 6]>,
    pub mtu: Option<u32>,
    pub prefixes: Vec<PrefixInfoOption>,
}

/// Parsed NDP Neighbor Solicitation (ICMPv6 type 135).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NeighborSolicitation {
    pub target: Ipv6Addr,
    pub src_link_addr: Option<[u8; 6]>,
}

/// Parsed NDP Neighbor Advertisement (ICMPv6 type 136).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NeighborAdvertisement {
    pub router: bool,
    pub solicited: bool,
    pub override_flag: bool,
    pub target: Ipv6Addr,
    pub target_link_addr: Option<[u8; 6]>,
}

/// Builds an NDP Router Solicitation (ICMPv6 type 133) with computed ICMPv6 checksum.
#[allow(dead_code)]
pub fn build_router_solicitation(
    src: Ipv6Addr,
    dst: Ipv6Addr,
    src_mac: Option<[u8; 6]>,
) -> Vec<u8> {
    let include_slla = src_mac.is_some() && !src.is_unspecified();
    let mut pkt = Vec::with_capacity(if include_slla { 16 } else { 8 });
    pkt.extend_from_slice(&[ICMPV6_ROUTER_SOLICITATION, 0, 0, 0, 0, 0, 0, 0]);
    if let (true, Some(mac)) = (include_slla, src_mac) {
        pkt.push(NDP_OPT_SRC_LINK_ADDR);
        pkt.push(1);
        pkt.extend_from_slice(&mac);
    }
    let csum = icmpv6_checksum(src, dst, &pkt);
    pkt[2..4].copy_from_slice(&csum.to_be_bytes());
    pkt
}

/// Parses an NDP Router Solicitation (ICMPv6 type 133).
#[allow(dead_code)]
pub fn parse_router_solicitation(payload: &[u8]) -> Option<RouterSolicitation> {
    if payload.len() < 8 || payload[0] != ICMPV6_ROUTER_SOLICITATION || payload[1] != 0 {
        return None;
    }
    let mut src_link_addr = None;
    let mut off = 8usize;
    while off < payload.len() {
        if off + 2 > payload.len() {
            return None;
        }
        let opt_type = payload[off];
        let opt_units = payload[off + 1] as usize;
        if opt_units == 0 {
            return None;
        }
        let opt_len = opt_units * 8;
        if off + opt_len > payload.len() {
            return None;
        }
        if opt_type == NDP_OPT_SRC_LINK_ADDR && opt_len >= 8 {
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&payload[off + 2..off + 8]);
            src_link_addr = Some(mac);
        }
        off += opt_len;
    }
    Some(RouterSolicitation { src_link_addr })
}

/// Builds an NDP Router Advertisement (ICMPv6 type 134) carrying a SLAAC Prefix Information Option.
#[allow(dead_code)]
pub fn build_router_advertisement(
    src: Ipv6Addr,
    dst: Ipv6Addr,
    router_lifetime: u16,
    prefix: Option<PrefixInfoOption>,
    src_mac: Option<[u8; 6]>,
    mtu: Option<u32>,
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(64);
    pkt.push(ICMPV6_ROUTER_ADVERTISEMENT);
    pkt.push(0); // code
    pkt.extend_from_slice(&[0, 0]); // checksum placeholder
    pkt.push(64); // cur hop limit
    pkt.push(0); // flags (M=0, O=0)
    pkt.extend_from_slice(&router_lifetime.to_be_bytes());
    pkt.extend_from_slice(&0u32.to_be_bytes()); // reachable time
    pkt.extend_from_slice(&0u32.to_be_bytes()); // retrans timer

    if let Some(mac) = src_mac {
        pkt.push(NDP_OPT_SRC_LINK_ADDR);
        pkt.push(1);
        pkt.extend_from_slice(&mac);
    }
    if let Some(m) = mtu {
        pkt.push(NDP_OPT_MTU);
        pkt.push(1);
        pkt.extend_from_slice(&[0, 0]);
        pkt.extend_from_slice(&m.to_be_bytes());
    }
    if let Some(p) = prefix {
        let mut flags = 0u8;
        if p.on_link {
            flags |= 0x80;
        }
        if p.autonomous {
            flags |= 0x40;
        }
        pkt.push(NDP_OPT_PREFIX_INFO);
        pkt.push(4); // 4 * 8 = 32 bytes
        pkt.push(p.prefix_len);
        pkt.push(flags);
        pkt.extend_from_slice(&p.valid_lifetime.to_be_bytes());
        pkt.extend_from_slice(&p.preferred_lifetime.to_be_bytes());
        pkt.extend_from_slice(&0u32.to_be_bytes()); // reserved2
        pkt.extend_from_slice(&p.prefix.0);
    }

    let csum = icmpv6_checksum(src, dst, &pkt);
    pkt[2..4].copy_from_slice(&csum.to_be_bytes());
    pkt
}

/// Parses an NDP Router Advertisement (ICMPv6 type 134), extracting Prefix Information Options.
#[allow(dead_code)]
pub fn parse_router_advertisement(payload: &[u8]) -> Option<RouterAdvertisement> {
    if payload.len() < 16 || payload[0] != ICMPV6_ROUTER_ADVERTISEMENT || payload[1] != 0 {
        return None;
    }

    let cur_hop_limit = payload[4];
    let flags = payload[5];
    let router_lifetime = u16::from_be_bytes([payload[6], payload[7]]);
    let reachable_time = u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
    let retrans_timer = u32::from_be_bytes([payload[12], payload[13], payload[14], payload[15]]);

    let mut src_link_addr = None;
    let mut mtu = None;
    let mut prefixes = Vec::new();

    let mut off = 16usize;
    while off < payload.len() {
        if off + 2 > payload.len() {
            return None;
        }
        let opt_type = payload[off];
        let opt_units = payload[off + 1] as usize;
        if opt_units == 0 {
            return None;
        }
        let opt_len = opt_units * 8;
        if off + opt_len > payload.len() {
            return None;
        }
        let opt = &payload[off..off + opt_len];
        match opt_type {
            NDP_OPT_SRC_LINK_ADDR if opt_len >= 8 => {
                let mut mac = [0u8; 6];
                mac.copy_from_slice(&opt[2..8]);
                src_link_addr = Some(mac);
            }
            NDP_OPT_MTU if opt_len >= 8 => {
                mtu = Some(u32::from_be_bytes([opt[4], opt[5], opt[6], opt[7]]));
            }
            NDP_OPT_PREFIX_INFO if opt_len == 32 => {
                let mut p_bytes = [0u8; 16];
                p_bytes.copy_from_slice(&opt[16..32]);
                prefixes.push(PrefixInfoOption {
                    prefix_len: opt[2],
                    on_link: (opt[3] & 0x80) != 0,
                    autonomous: (opt[3] & 0x40) != 0,
                    valid_lifetime: u32::from_be_bytes([opt[4], opt[5], opt[6], opt[7]]),
                    preferred_lifetime: u32::from_be_bytes([opt[8], opt[9], opt[10], opt[11]]),
                    prefix: Ipv6Addr(p_bytes),
                });
            }
            _ => {}
        }
        off += opt_len;
    }

    Some(RouterAdvertisement {
        cur_hop_limit,
        managed_flag: (flags & 0x80) != 0,
        other_flag: (flags & 0x40) != 0,
        router_lifetime,
        reachable_time,
        retrans_timer,
        src_link_addr,
        mtu,
        prefixes,
    })
}

/// Builds an NDP Neighbor Solicitation (ICMPv6 type 135) with computed ICMPv6 checksum.
#[allow(dead_code)]
pub fn build_neighbor_solicitation(
    src: Ipv6Addr,
    dst: Ipv6Addr,
    target: Ipv6Addr,
    src_mac: Option<[u8; 6]>,
) -> Vec<u8> {
    let include_slla = src_mac.is_some() && !src.is_unspecified();
    let mut pkt = Vec::with_capacity(if include_slla { 32 } else { 24 });
    pkt.extend_from_slice(&[ICMPV6_NEIGHBOR_SOLICITATION, 0, 0, 0, 0, 0, 0, 0]);
    pkt.extend_from_slice(&target.0);
    if let (true, Some(mac)) = (include_slla, src_mac) {
        pkt.push(NDP_OPT_SRC_LINK_ADDR);
        pkt.push(1);
        pkt.extend_from_slice(&mac);
    }
    let csum = icmpv6_checksum(src, dst, &pkt);
    pkt[2..4].copy_from_slice(&csum.to_be_bytes());
    pkt
}

/// Parses an NDP Neighbor Solicitation (ICMPv6 type 135).
#[allow(dead_code)]
pub fn parse_neighbor_solicitation(payload: &[u8]) -> Option<NeighborSolicitation> {
    if payload.len() < 24 || payload[0] != ICMPV6_NEIGHBOR_SOLICITATION || payload[1] != 0 {
        return None;
    }
    let mut target_bytes = [0u8; 16];
    target_bytes.copy_from_slice(&payload[8..24]);
    let target = Ipv6Addr(target_bytes);
    if target.is_multicast() {
        return None;
    }

    let mut src_link_addr = None;
    let mut off = 24usize;
    while off < payload.len() {
        if off + 2 > payload.len() {
            return None;
        }
        let opt_type = payload[off];
        let opt_units = payload[off + 1] as usize;
        if opt_units == 0 {
            return None;
        }
        let opt_len = opt_units * 8;
        if off + opt_len > payload.len() {
            return None;
        }
        if opt_type == NDP_OPT_SRC_LINK_ADDR && opt_len >= 8 {
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&payload[off + 2..off + 8]);
            src_link_addr = Some(mac);
        }
        off += opt_len;
    }

    Some(NeighborSolicitation {
        target,
        src_link_addr,
    })
}

/// Builds an NDP Neighbor Advertisement (ICMPv6 type 136) with computed ICMPv6 checksum.
#[allow(dead_code)]
pub fn build_neighbor_advertisement(
    src: Ipv6Addr,
    dst: Ipv6Addr,
    target: Ipv6Addr,
    target_mac: Option<[u8; 6]>,
    router: bool,
    solicited: bool,
    override_flag: bool,
) -> Vec<u8> {
    let mut flags = 0u8;
    if router {
        flags |= 0x80;
    }
    if solicited {
        flags |= 0x40;
    }
    if override_flag {
        flags |= 0x20;
    }

    let mut pkt = Vec::with_capacity(if target_mac.is_some() { 32 } else { 24 });
    pkt.extend_from_slice(&[ICMPV6_NEIGHBOR_ADVERTISEMENT, 0, 0, 0, flags, 0, 0, 0]);
    pkt.extend_from_slice(&target.0);
    if let Some(mac) = target_mac {
        pkt.push(NDP_OPT_TGT_LINK_ADDR);
        pkt.push(1);
        pkt.extend_from_slice(&mac);
    }
    let csum = icmpv6_checksum(src, dst, &pkt);
    pkt[2..4].copy_from_slice(&csum.to_be_bytes());
    pkt
}

/// Parses an NDP Neighbor Advertisement (ICMPv6 type 136), extracting Target Link-Layer Address.
#[allow(dead_code)]
pub fn parse_neighbor_advertisement(payload: &[u8]) -> Option<NeighborAdvertisement> {
    if payload.len() < 24 || payload[0] != ICMPV6_NEIGHBOR_ADVERTISEMENT || payload[1] != 0 {
        return None;
    }
    let flags = payload[4];
    let mut target_bytes = [0u8; 16];
    target_bytes.copy_from_slice(&payload[8..24]);
    let target = Ipv6Addr(target_bytes);
    if target.is_multicast() {
        return None;
    }

    let mut target_link_addr = None;
    let mut off = 24usize;
    while off < payload.len() {
        if off + 2 > payload.len() {
            return None;
        }
        let opt_type = payload[off];
        let opt_units = payload[off + 1] as usize;
        if opt_units == 0 {
            return None;
        }
        let opt_len = opt_units * 8;
        if off + opt_len > payload.len() {
            return None;
        }
        if opt_type == NDP_OPT_TGT_LINK_ADDR && opt_len >= 8 {
            let mut mac = [0u8; 6];
            mac.copy_from_slice(&payload[off + 2..off + 8]);
            target_link_addr = Some(mac);
        }
        off += opt_len;
    }

    Some(NeighborAdvertisement {
        router: (flags & 0x80) != 0,
        solicited: (flags & 0x40) != 0,
        override_flag: (flags & 0x20) != 0,
        target,
        target_link_addr,
    })
}

/// Snapshot of kernel IPv6 stack status and SLAAC/NDP counters.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ipv6Status {
    pub link_local: Ipv6Addr,
    pub global_addr: Option<Ipv6Addr>,
    pub router_addr: Option<Ipv6Addr>,
    pub neighbors_count: usize,
    pub slaac_configured: bool,
    pub tx_packets: u64,
    pub rx_packets: u64,
}

#[derive(Clone, Copy)]
struct NeighborEntry {
    valid: bool,
    ip: Ipv6Addr,
    mac: [u8; 6],
    is_router: bool,
}

impl NeighborEntry {
    const fn empty() -> Self {
        Self {
            valid: false,
            ip: Ipv6Addr::UNSPECIFIED,
            mac: [0; 6],
            is_router: false,
        }
    }
}

#[derive(Clone, Copy)]
struct Ipv6State {
    local_mac: [u8; 6],
    link_local: Ipv6Addr,
    global_addr: Option<Ipv6Addr>,
    router_addr: Option<Ipv6Addr>,
    slaac_configured: bool,
    tx_packets: u64,
    rx_packets: u64,
    neighbors: [NeighborEntry; NDP_CACHE_SIZE],
    next_slot: usize,
}

impl Ipv6State {
    const fn new() -> Self {
        Self {
            local_mac: [0; 6],
            link_local: Ipv6Addr::UNSPECIFIED,
            global_addr: None,
            router_addr: None,
            slaac_configured: false,
            tx_packets: 0,
            rx_packets: 0,
            neighbors: [NeighborEntry::empty(); NDP_CACHE_SIZE],
            next_slot: 0,
        }
    }

    fn insert_neighbor(&mut self, ip: Ipv6Addr, mac: [u8; 6], is_router: bool) {
        if ip.is_unspecified() || ip.is_multicast() {
            return;
        }
        for entry in &mut self.neighbors {
            if entry.valid && entry.ip == ip {
                entry.mac = mac;
                entry.is_router = is_router;
                return;
            }
        }
        let slot = self.next_slot;
        self.neighbors[slot] = NeighborEntry {
            valid: true,
            ip,
            mac,
            is_router,
        };
        self.next_slot = (slot + 1) % NDP_CACHE_SIZE;
    }

    fn lookup_neighbor(&self, ip: Ipv6Addr) -> Option<[u8; 6]> {
        self.neighbors
            .iter()
            .find(|e| e.valid && e.ip == ip)
            .map(|e| e.mac)
    }

    fn neighbors_count(&self) -> usize {
        self.neighbors.iter().filter(|e| e.valid).count()
    }
}

static IPV6_STATE: TicketSpinLock<Ipv6State> =
    TicketSpinLock::with_level(Ipv6State::new(), LOCK_LEVEL_SUBSYSTEM, "ipv6_state");

/// Initializes IPv6 link-local state from the NIC's 48-bit MAC address using modified EUI-64.
#[allow(dead_code)]
pub fn init_from_mac(mac: [u8; 6]) -> Ipv6Addr {
    let ll = Ipv6Addr::from_mac_eui64_link_local(mac);
    let mut st = IPV6_STATE.lock();
    st.local_mac = mac;
    st.link_local = ll;
    st.global_addr = None;
    st.router_addr = None;
    st.slaac_configured = false;
    st.neighbors = [NeighborEntry::empty(); NDP_CACHE_SIZE];
    st.next_slot = 0;
    ll
}

/// Processes an incoming NDP Router Advertisement, updating router info and configuring a
/// global SLAAC address when a valid `/64` autonomous Prefix Information Option is present.
#[allow(dead_code)]
pub fn handle_ra(ra_payload: &[u8], src: Ipv6Addr) -> Option<Ipv6Addr> {
    let ra = parse_router_advertisement(ra_payload)?;
    let mut st = IPV6_STATE.lock();
    st.rx_packets = st.rx_packets.wrapping_add(1);
    if ra.router_lifetime > 0 {
        st.router_addr = Some(src);
    }
    if let Some(rmac) = ra.src_link_addr {
        st.insert_neighbor(src, rmac, true);
    }

    for p in &ra.prefixes {
        if !p.autonomous || p.valid_lifetime == 0 || p.preferred_lifetime > p.valid_lifetime {
            continue;
        }
        if let Some(prefix64) = p.prefix64() {
            let global = Ipv6Addr::from_slaac_prefix(prefix64, st.local_mac);
            st.global_addr = Some(global);
            st.slaac_configured = true;
            return Some(global);
        }
    }
    None
}

/// Processes an incoming NDP Neighbor Solicitation, caches the sender's MAC, and builds a
/// Neighbor Advertisement reply if the target matches our link-local or global address.
#[allow(dead_code)]
pub fn handle_ns(ns_payload: &[u8], src: Ipv6Addr) -> Option<Vec<u8>> {
    let ns = parse_neighbor_solicitation(ns_payload)?;
    let mut st = IPV6_STATE.lock();
    st.rx_packets = st.rx_packets.wrapping_add(1);
    if let Some(mac) = ns.src_link_addr {
        st.insert_neighbor(src, mac, false);
    }

    let matches_local = ns.target == st.link_local || st.global_addr == Some(ns.target);
    if !matches_local {
        return None;
    }

    let reply_dst = if src.is_unspecified() {
        Ipv6Addr::ALL_NODES_LINK_LOCAL
    } else {
        src
    };
    let solicited = !src.is_unspecified();
    let local_mac = st.local_mac;
    st.tx_packets = st.tx_packets.wrapping_add(1);
    drop(st);

    Some(build_neighbor_advertisement(
        ns.target,
        reply_dst,
        ns.target,
        Some(local_mac),
        false,
        solicited,
        true,
    ))
}

/// Processes an incoming NDP Neighbor Advertisement and inserts the resolved MAC into the cache.
#[allow(dead_code)]
pub fn handle_na(na_payload: &[u8]) -> Option<(Ipv6Addr, [u8; 6])> {
    let na = parse_neighbor_advertisement(na_payload)?;
    let mut st = IPV6_STATE.lock();
    st.rx_packets = st.rx_packets.wrapping_add(1);
    if let Some(mac) = na.target_link_addr {
        st.insert_neighbor(na.target, mac, na.router);
        return Some((na.target, mac));
    }
    None
}

/// Inserts or updates an entry in the IPv6 neighbor discovery cache.
#[allow(dead_code)]
pub fn neighbor_insert(ip: Ipv6Addr, mac: [u8; 6], is_router: bool) {
    IPV6_STATE.lock().insert_neighbor(ip, mac, is_router);
}

/// Looks up a resolved 48-bit MAC address in the IPv6 neighbor discovery cache.
#[allow(dead_code)]
pub fn neighbor_lookup(ip: Ipv6Addr) -> Option<[u8; 6]> {
    IPV6_STATE.lock().lookup_neighbor(ip)
}

/// Returns a snapshot of the current IPv6/SLAAC/NDP subsystem status.
#[allow(dead_code)]
pub fn status() -> Ipv6Status {
    let st = IPV6_STATE.lock();
    Ipv6Status {
        link_local: st.link_local,
        global_addr: st.global_addr,
        router_addr: st.router_addr,
        neighbors_count: st.neighbors_count(),
        slaac_configured: st.slaac_configured,
        tx_packets: st.tx_packets,
        rx_packets: st.rx_packets,
    }
}

/// Self-test covering EUI-64 link-local derivation, RFC 5952 parse/format, IPv6 40-byte header
/// codec, ICMPv6 checksum verification, NDP RA SLAAC configuration, and NS/NA neighbor cache.
#[allow(dead_code)]
pub fn self_test() -> bool {
    let saved = *IPV6_STATE.lock();
    let ok = run_self_test();
    *IPV6_STATE.lock() = saved;
    ok
}

fn run_self_test() -> bool {
    // 1. EUI-64 link-local derivation (52:54:00:12:34:56 -> fe80::5054:ff:fe12:3456).
    let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
    let ll = init_from_mac(mac);
    let expected_ll = Ipv6Addr::from_octets([
        0xFE, 0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x50, 0x54, 0x00, 0xFF, 0xFE, 0x12, 0x34,
        0x56,
    ]);
    if ll != expected_ll || !ll.is_link_local() || ll.format() != "fe80::5054:ff:fe12:3456" {
        return false;
    }

    // 2. RFC 5952 parse & canonical zero-compressed formatting edge cases.
    let cases: [(&str, &str); 6] = [
        ("0:0:0:0:0:0:0:0", "::"),
        ("0000:0000:0000:0000:0000:0000:0000:0001", "::1"),
        ("FE80:0000:0000:0000:5054:00FF:FE12:3456", "fe80::5054:ff:fe12:3456"),
        ("2001:0db8:0000:0001:0001:0001:0001:0001", "2001:db8:0:1:1:1:1:1"),
        ("2001:0:0:1:0:0:0:1", "2001:0:0:1::1"),
        ("2001:db8:0:0:1:0:0:1", "2001:db8::1:0:0:1"),
    ];
    for &(input, canonical) in &cases {
        let Some(parsed) = Ipv6Addr::parse(input) else {
            return false;
        };
        if parsed.format() != canonical {
            return false;
        }
        if Ipv6Addr::parse(canonical) != Some(parsed) {
            return false;
        }
    }
    if Ipv6Addr::parse("2001::db8::1").is_some()
        || Ipv6Addr::parse("1:2:3:4:5:6:7:8::").is_some()
        || Ipv6Addr::parse("gggg::1").is_some()
    {
        return false;
    }

    // 3. IPv6 40-byte header build/parse & Router Solicitation + ICMPv6 checksum verification.
    let rs = build_router_solicitation(ll, Ipv6Addr::ALL_ROUTERS_LINK_LOCAL, Some(mac));
    if !verify_icmpv6_checksum(ll, Ipv6Addr::ALL_ROUTERS_LINK_LOCAL, &rs) {
        return false;
    }
    let Some(parsed_rs) = parse_router_solicitation(&rs) else {
        return false;
    };
    if parsed_rs.src_link_addr != Some(mac) {
        return false;
    }

    let hdr = Ipv6Header::new(ll, Ipv6Addr::ALL_ROUTERS_LINK_LOCAL, NEXT_HDR_ICMPV6, 0, 255);
    let Some(pkt) = build_ipv6_packet(hdr, &rs) else {
        return false;
    };
    let Some((parsed_hdr, parsed_payload)) = parse_ipv6_packet(&pkt) else {
        return false;
    };
    if parsed_hdr.src != ll
        || parsed_hdr.dst != Ipv6Addr::ALL_ROUTERS_LINK_LOCAL
        || parsed_hdr.next_header != NEXT_HDR_ICMPV6
        || parsed_hdr.hop_limit != 255
        || parsed_payload != rs.as_slice()
    {
        return false;
    }

    // 4. NDP Router Advertisement -> 64-bit prefix extraction -> SLAAC global address config.
    let Some(router_ll) = Ipv6Addr::parse("fe80::1") else {
        return false;
    };
    let Some(slaac_prefix) = Ipv6Addr::parse("2001:db8:42:1::") else {
        return false;
    };
    let router_mac = [0xAA, 0xBB, 0xCC, 0x00, 0x00, 0x01];
    let pio = PrefixInfoOption {
        prefix_len: 64,
        on_link: true,
        autonomous: true,
        valid_lifetime: 86_400,
        preferred_lifetime: 14_400,
        prefix: slaac_prefix,
    };
    let ra_pkt = build_router_advertisement(
        router_ll,
        Ipv6Addr::ALL_NODES_LINK_LOCAL,
        1800,
        Some(pio),
        Some(router_mac),
        Some(1500),
    );
    if !verify_icmpv6_checksum(router_ll, Ipv6Addr::ALL_NODES_LINK_LOCAL, &ra_pkt) {
        return false;
    }
    let Some(global_ip) = handle_ra(&ra_pkt, router_ll) else {
        return false;
    };
    if global_ip.format() != "2001:db8:42:1:5054:ff:fe12:3456" {
        return false;
    }
    if neighbor_lookup(router_ll) != Some(router_mac) {
        return false;
    }

    // 5. NDP Neighbor Solicitation -> Neighbor Advertisement reply & neighbor cache insert.
    let Some(peer_ip) = Ipv6Addr::parse("2001:db8:42:1::99") else {
        return false;
    };
    let peer_mac = [0xDE, 0xAD, 0xBE, 0xEF, 0x00, 0x99];
    let ns_pkt = build_neighbor_solicitation(
        peer_ip,
        global_ip.solicited_node_multicast(),
        global_ip,
        Some(peer_mac),
    );
    if !verify_icmpv6_checksum(peer_ip, global_ip.solicited_node_multicast(), &ns_pkt) {
        return false;
    }
    let Some(na_reply) = handle_ns(&ns_pkt, peer_ip) else {
        return false;
    };
    if !verify_icmpv6_checksum(global_ip, peer_ip, &na_reply) {
        return false;
    }
    let Some(parsed_na) = parse_neighbor_advertisement(&na_reply) else {
        return false;
    };
    if !parsed_na.solicited
        || !parsed_na.override_flag
        || parsed_na.target != global_ip
        || parsed_na.target_link_addr != Some(mac)
    {
        return false;
    }
    if neighbor_lookup(peer_ip) != Some(peer_mac) {
        return false;
    }

    // 6. Incoming NA from a third neighbor updates the cache cleanly.
    let Some(peer2_ip) = Ipv6Addr::parse("fe80::2") else {
        return false;
    };
    let peer2_mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let na_in = build_neighbor_advertisement(
        peer2_ip,
        ll,
        peer2_ip,
        Some(peer2_mac),
        false,
        true,
        true,
    );
    if !verify_icmpv6_checksum(peer2_ip, ll, &na_in) {
        return false;
    }
    if handle_na(&na_in) != Some((peer2_ip, peer2_mac)) {
        return false;
    }

    let st = status();
    st.link_local == ll
        && st.global_addr == Some(global_ip)
        && st.router_addr == Some(router_ll)
        && st.slaac_configured
        && st.neighbors_count == 3
        && st.rx_packets >= 3
        && st.tx_packets >= 1
}
