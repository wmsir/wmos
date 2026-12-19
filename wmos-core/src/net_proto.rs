//! Pure-integer big-endian wire codecs and RFC 1071 checksums.
//!
//! Covers Ethernet II, ARP (IPv4 over Ethernet), IPv4, ICMP Echo, and UDP with
//! zero architecture dependencies and zero unsafe pointer casts.

/// Ethernet II header size in bytes.
pub const ETH_HDR_LEN: usize = 14;
/// EtherType for IPv4 packets.
pub const ETH_TYPE_IPV4: u16 = 0x0800;
/// EtherType for ARP packets.
pub const ETH_TYPE_ARP: u16 = 0x0806;
/// EtherType for IPv6 packets.
pub const ETH_TYPE_IPV6: u16 = 0x86DD;

/// ARP packet size in bytes for Ethernet (6-byte MAC) + IPv4 (4-byte IP).
pub const ARP_PACKET_LEN: usize = 28;
/// ARP hardware type for Ethernet.
pub const ARP_HTYPE_ETHERNET: u16 = 1;
/// ARP protocol type for IPv4.
pub const ARP_PTYPE_IPV4: u16 = 0x0800;
/// ARP operation: request.
pub const ARP_OP_REQUEST: u16 = 1;
/// ARP operation: reply.
pub const ARP_OP_REPLY: u16 = 2;

/// Minimum IPv4 header size in bytes (IHL = 5).
pub const IPV4_MIN_HDR_LEN: usize = 20;
/// IPv4 protocol number for ICMP.
pub const IP_PROTO_ICMP: u8 = 1;
/// IPv4 protocol number for TCP.
pub const IP_PROTO_TCP: u8 = 6;
/// IPv4 protocol number for UDP.
pub const IP_PROTO_UDP: u8 = 17;

/// ICMP Echo header size in bytes.
pub const ICMP_ECHO_HDR_LEN: usize = 8;
/// ICMP type for Echo Reply.
pub const ICMP_TYPE_ECHO_REPLY: u8 = 0;
/// ICMP type for Echo Request.
pub const ICMP_TYPE_ECHO_REQUEST: u8 = 8;

/// UDP header size in bytes.
pub const UDP_HDR_LEN: usize = 8;

/// Error returned when decoding or encoding network wire packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetProtoError {
    BufferTooShort,
    InvalidVersion,
    InvalidHeaderLength,
    InvalidTotalLength,
    InvalidChecksum,
    InvalidHardwareOrProtoType,
    InvalidIcmpType,
    PayloadTooLarge,
}

/// Accumulates 16-bit big-endian words into a running one's-complement sum per RFC 1071.
///
/// When chaining multiple slices (such as IPv4 pseudo-header + UDP header + payload),
/// all prefix slices before the final slice must have even length.
pub fn checksum_accumulate(mut sum: u32, data: &[u8]) -> u32 {
    let mut chunks = data.chunks_exact(2);
    for pair in &mut chunks {
        sum = sum.wrapping_add(u16::from_be_bytes([pair[0], pair[1]]) as u32);
        if (sum & 0x8000_0000) != 0 {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
    }
    if let Some(&last) = chunks.remainder().first() {
        sum = sum.wrapping_add((last as u32) << 8);
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    sum
}

/// Folds remaining carries and takes the one's complement to finalize an RFC 1071 checksum.
pub fn checksum_finish(mut sum: u32) -> u16 {
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Computes the 16-bit RFC 1071 Internet Checksum over `data`.
pub fn rfc1071_checksum(data: &[u8]) -> u16 {
    checksum_finish(checksum_accumulate(0, data))
}

/// Verifies an RFC 1071 checksum over a buffer that already embeds its checksum field.
pub fn verify_rfc1071_checksum(data: &[u8]) -> bool {
    rfc1071_checksum(data) == 0
}

/// Ethernet II frame header (14 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EthHdr {
    pub dst_mac: [u8; 6],
    pub src_mac: [u8; 6],
    pub ethertype: u16,
}

impl EthHdr {
    /// Constructs a new Ethernet II header.
    pub const fn new(dst_mac: [u8; 6], src_mac: [u8; 6], ethertype: u16) -> Self {
        Self {
            dst_mac,
            src_mac,
            ethertype,
        }
    }

    /// Parses an Ethernet II header and returns `(header, payload_slice)`.
    pub fn parse(buf: &[u8]) -> Result<(Self, &[u8]), NetProtoError> {
        if buf.len() < ETH_HDR_LEN {
            return Err(NetProtoError::BufferTooShort);
        }
        let mut dst_mac = [0u8; 6];
        let mut src_mac = [0u8; 6];
        dst_mac.copy_from_slice(&buf[0..6]);
        src_mac.copy_from_slice(&buf[6..12]);
        let ethertype = u16::from_be_bytes([buf[12], buf[13]]);
        Ok((
            Self {
                dst_mac,
                src_mac,
                ethertype,
            },
            &buf[ETH_HDR_LEN..],
        ))
    }

    /// Serializes the Ethernet II header into a 14-byte array.
    pub fn to_bytes(&self) -> [u8; ETH_HDR_LEN] {
        let mut out = [0u8; ETH_HDR_LEN];
        out[0..6].copy_from_slice(&self.dst_mac);
        out[6..12].copy_from_slice(&self.src_mac);
        out[12..14].copy_from_slice(&self.ethertype.to_be_bytes());
        out
    }

    /// Encodes the Ethernet II header into `out`, returning `ETH_HDR_LEN`.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, NetProtoError> {
        if out.len() < ETH_HDR_LEN {
            return Err(NetProtoError::BufferTooShort);
        }
        out[..ETH_HDR_LEN].copy_from_slice(&self.to_bytes());
        Ok(ETH_HDR_LEN)
    }
}

/// Ethernet + IPv4 ARP packet (28 bytes, RFC 826).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArpPacket {
    pub htype: u16,
    pub ptype: u16,
    pub hlen: u8,
    pub plen: u8,
    pub oper: u16,
    pub sha: [u8; 6],
    pub spa: [u8; 4],
    pub tha: [u8; 6],
    pub tpa: [u8; 4],
}

impl ArpPacket {
    /// Builds an Ethernet/IPv4 ARP request packet.
    pub const fn request(src_mac: [u8; 6], src_ip: [u8; 4], target_ip: [u8; 4]) -> Self {
        Self {
            htype: ARP_HTYPE_ETHERNET,
            ptype: ARP_PTYPE_IPV4,
            hlen: 6,
            plen: 4,
            oper: ARP_OP_REQUEST,
            sha: src_mac,
            spa: src_ip,
            tha: [0u8; 6],
            tpa: target_ip,
        }
    }

    /// Builds an Ethernet/IPv4 ARP reply packet.
    pub const fn reply(
        src_mac: [u8; 6],
        src_ip: [u8; 4],
        dst_mac: [u8; 6],
        dst_ip: [u8; 4],
    ) -> Self {
        Self {
            htype: ARP_HTYPE_ETHERNET,
            ptype: ARP_PTYPE_IPV4,
            hlen: 6,
            plen: 4,
            oper: ARP_OP_REPLY,
            sha: src_mac,
            spa: src_ip,
            tha: dst_mac,
            tpa: dst_ip,
        }
    }

    /// Parses and validates an Ethernet/IPv4 ARP packet from `buf`.
    pub fn parse(buf: &[u8]) -> Result<Self, NetProtoError> {
        if buf.len() < ARP_PACKET_LEN {
            return Err(NetProtoError::BufferTooShort);
        }
        let htype = u16::from_be_bytes([buf[0], buf[1]]);
        let ptype = u16::from_be_bytes([buf[2], buf[3]]);
        let hlen = buf[4];
        let plen = buf[5];
        if htype != ARP_HTYPE_ETHERNET || ptype != ARP_PTYPE_IPV4 || hlen != 6 || plen != 4 {
            return Err(NetProtoError::InvalidHardwareOrProtoType);
        }
        let oper = u16::from_be_bytes([buf[6], buf[7]]);
        let mut sha = [0u8; 6];
        let mut spa = [0u8; 4];
        let mut tha = [0u8; 6];
        let mut tpa = [0u8; 4];
        sha.copy_from_slice(&buf[8..14]);
        spa.copy_from_slice(&buf[14..18]);
        tha.copy_from_slice(&buf[18..24]);
        tpa.copy_from_slice(&buf[24..28]);
        Ok(Self {
            htype,
            ptype,
            hlen,
            plen,
            oper,
            sha,
            spa,
            tha,
            tpa,
        })
    }

    /// Serializes the ARP packet into a 28-byte array.
    pub fn to_bytes(&self) -> [u8; ARP_PACKET_LEN] {
        let mut out = [0u8; ARP_PACKET_LEN];
        out[0..2].copy_from_slice(&self.htype.to_be_bytes());
        out[2..4].copy_from_slice(&self.ptype.to_be_bytes());
        out[4] = self.hlen;
        out[5] = self.plen;
        out[6..8].copy_from_slice(&self.oper.to_be_bytes());
        out[8..14].copy_from_slice(&self.sha);
        out[14..18].copy_from_slice(&self.spa);
        out[18..24].copy_from_slice(&self.tha);
        out[24..28].copy_from_slice(&self.tpa);
        out
    }

    /// Encodes the ARP packet into `out`, returning `ARP_PACKET_LEN`.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, NetProtoError> {
        if out.len() < ARP_PACKET_LEN {
            return Err(NetProtoError::BufferTooShort);
        }
        out[..ARP_PACKET_LEN].copy_from_slice(&self.to_bytes());
        Ok(ARP_PACKET_LEN)
    }
}

/// IPv4 packet header (20 bytes minimum, RFC 791).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Hdr {
    pub version: u8,
    pub ihl: u8,
    pub dscp_ecn: u8,
    pub total_len: u16,
    pub identification: u16,
    pub flags_frag_offset: u16,
    pub ttl: u8,
    pub protocol: u8,
    pub header_checksum: u16,
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
}

impl Ipv4Hdr {
    /// Creates a standard 20-byte IPv4 header (IHL = 5) with a freshly computed RFC 1071 checksum.
    pub fn new(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        protocol: u8,
        payload_len: u16,
        identification: u16,
        ttl: u8,
    ) -> Result<Self, NetProtoError> {
        let total_len = (IPV4_MIN_HDR_LEN as u16)
            .checked_add(payload_len)
            .ok_or(NetProtoError::PayloadTooLarge)?;
        let mut hdr = Self {
            version: 4,
            ihl: 5,
            dscp_ecn: 0,
            total_len,
            identification,
            flags_frag_offset: 0x4000, // DF (Don't Fragment)
            ttl,
            protocol,
            header_checksum: 0,
            src_ip,
            dst_ip,
        };
        hdr.header_checksum = hdr.compute_checksum();
        Ok(hdr)
    }

    /// Returns the header length in bytes (`ihl * 4`).
    pub const fn header_len(&self) -> usize {
        (self.ihl as usize) * 4
    }

    /// Computes the RFC 1071 checksum for the 20-byte base IPv4 header.
    pub fn compute_checksum(&self) -> u16 {
        let mut raw = self.to_bytes_with_checksum(0);
        raw[10] = 0;
        raw[11] = 0;
        rfc1071_checksum(&raw)
    }

    /// Recomputes and updates `self.header_checksum`.
    pub fn recompute_checksum(&mut self) {
        self.header_checksum = self.compute_checksum();
    }

    /// Parses and validates an IPv4 packet (including options and header checksum).
    ///
    /// Returns `(header, payload_slice)` trimmed to `total_len`.
    pub fn parse(buf: &[u8]) -> Result<(Self, &[u8]), NetProtoError> {
        if buf.len() < IPV4_MIN_HDR_LEN {
            return Err(NetProtoError::BufferTooShort);
        }
        let version = buf[0] >> 4;
        let ihl = buf[0] & 0x0F;
        if version != 4 {
            return Err(NetProtoError::InvalidVersion);
        }
        if ihl < 5 {
            return Err(NetProtoError::InvalidHeaderLength);
        }
        let hdr_len = (ihl as usize) * 4;
        if buf.len() < hdr_len {
            return Err(NetProtoError::BufferTooShort);
        }
        let total_len = u16::from_be_bytes([buf[2], buf[3]]);
        if (total_len as usize) < hdr_len || (total_len as usize) > buf.len() {
            return Err(NetProtoError::InvalidTotalLength);
        }
        if !verify_rfc1071_checksum(&buf[..hdr_len]) {
            return Err(NetProtoError::InvalidChecksum);
        }
        let mut src_ip = [0u8; 4];
        let mut dst_ip = [0u8; 4];
        src_ip.copy_from_slice(&buf[12..16]);
        dst_ip.copy_from_slice(&buf[16..20]);
        let hdr = Self {
            version,
            ihl,
            dscp_ecn: buf[1],
            total_len,
            identification: u16::from_be_bytes([buf[4], buf[5]]),
            flags_frag_offset: u16::from_be_bytes([buf[6], buf[7]]),
            ttl: buf[8],
            protocol: buf[9],
            header_checksum: u16::from_be_bytes([buf[10], buf[11]]),
            src_ip,
            dst_ip,
        };
        Ok((hdr, &buf[hdr_len..total_len as usize]))
    }

    fn to_bytes_with_checksum(&self, checksum: u16) -> [u8; IPV4_MIN_HDR_LEN] {
        let mut out = [0u8; IPV4_MIN_HDR_LEN];
        out[0] = (self.version << 4) | (self.ihl & 0x0F);
        out[1] = self.dscp_ecn;
        out[2..4].copy_from_slice(&self.total_len.to_be_bytes());
        out[4..6].copy_from_slice(&self.identification.to_be_bytes());
        out[6..8].copy_from_slice(&self.flags_frag_offset.to_be_bytes());
        out[8] = self.ttl;
        out[9] = self.protocol;
        out[10..12].copy_from_slice(&checksum.to_be_bytes());
        out[12..16].copy_from_slice(&self.src_ip);
        out[16..20].copy_from_slice(&self.dst_ip);
        out
    }

    /// Serializes the 20-byte IPv4 header, computing the checksum if `header_checksum == 0`.
    pub fn to_bytes(&self) -> [u8; IPV4_MIN_HDR_LEN] {
        let csum = if self.header_checksum == 0 {
            self.compute_checksum()
        } else {
            self.header_checksum
        };
        self.to_bytes_with_checksum(csum)
    }

    /// Encodes the 20-byte IPv4 header into `out`, returning `IPV4_MIN_HDR_LEN`.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, NetProtoError> {
        if out.len() < IPV4_MIN_HDR_LEN {
            return Err(NetProtoError::BufferTooShort);
        }
        if self.version != 4 {
            return Err(NetProtoError::InvalidVersion);
        }
        if self.ihl != 5 {
            return Err(NetProtoError::InvalidHeaderLength);
        }
        out[..IPV4_MIN_HDR_LEN].copy_from_slice(&self.to_bytes());
        Ok(IPV4_MIN_HDR_LEN)
    }
}

/// ICMP Echo Request / Reply header (8 bytes, RFC 792).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IcmpEcho {
    pub icmp_type: u8,
    pub code: u8,
    pub checksum: u16,
    pub identifier: u16,
    pub sequence: u16,
}

impl IcmpEcho {
    /// Creates an ICMP Echo Request (type 8, code 0).
    pub const fn request(identifier: u16, sequence: u16) -> Self {
        Self {
            icmp_type: ICMP_TYPE_ECHO_REQUEST,
            code: 0,
            checksum: 0,
            identifier,
            sequence,
        }
    }

    /// Creates an ICMP Echo Reply (type 0, code 0).
    pub const fn reply(identifier: u16, sequence: u16) -> Self {
        Self {
            icmp_type: ICMP_TYPE_ECHO_REPLY,
            code: 0,
            checksum: 0,
            identifier,
            sequence,
        }
    }

    /// Parses and validates an ICMP Echo packet (including RFC 1071 checksum over payload).
    pub fn parse(buf: &[u8]) -> Result<(Self, &[u8]), NetProtoError> {
        if buf.len() < ICMP_ECHO_HDR_LEN {
            return Err(NetProtoError::BufferTooShort);
        }
        let icmp_type = buf[0];
        let code = buf[1];
        if (icmp_type != ICMP_TYPE_ECHO_REQUEST && icmp_type != ICMP_TYPE_ECHO_REPLY) || code != 0 {
            return Err(NetProtoError::InvalidIcmpType);
        }
        if !verify_rfc1071_checksum(buf) {
            return Err(NetProtoError::InvalidChecksum);
        }
        let hdr = Self {
            icmp_type,
            code,
            checksum: u16::from_be_bytes([buf[2], buf[3]]),
            identifier: u16::from_be_bytes([buf[4], buf[5]]),
            sequence: u16::from_be_bytes([buf[6], buf[7]]),
        };
        Ok((hdr, &buf[ICMP_ECHO_HDR_LEN..]))
    }

    /// Encodes the ICMP Echo header and `payload` into `out` with a freshly computed checksum.
    pub fn encode(&self, payload: &[u8], out: &mut [u8]) -> Result<usize, NetProtoError> {
        let total = ICMP_ECHO_HDR_LEN
            .checked_add(payload.len())
            .ok_or(NetProtoError::PayloadTooLarge)?;
        if out.len() < total {
            return Err(NetProtoError::BufferTooShort);
        }
        out[0] = self.icmp_type;
        out[1] = self.code;
        out[2] = 0;
        out[3] = 0;
        out[4..6].copy_from_slice(&self.identifier.to_be_bytes());
        out[6..8].copy_from_slice(&self.sequence.to_be_bytes());
        out[ICMP_ECHO_HDR_LEN..total].copy_from_slice(payload);
        let csum = rfc1071_checksum(&out[..total]);
        out[2..4].copy_from_slice(&csum.to_be_bytes());
        Ok(total)
    }
}

/// UDP datagram header (8 bytes, RFC 768).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpHdr {
    pub src_port: u16,
    pub dst_port: u16,
    pub length: u16,
    pub checksum: u16,
}

impl UdpHdr {
    /// Creates a UDP header for a given `payload_len`.
    pub const fn new(src_port: u16, dst_port: u16, payload_len: u16) -> Result<Self, NetProtoError> {
        match (UDP_HDR_LEN as u16).checked_add(payload_len) {
            Some(length) => Ok(Self {
                src_port,
                dst_port,
                length,
                checksum: 0,
            }),
            None => Err(NetProtoError::PayloadTooLarge),
        }
    }

    /// Computes the RFC 768 UDP checksum over the IPv4 pseudo-header, UDP header, and payload.
    ///
    /// A computed value of `0x0000` is transmitted as `0xFFFF` per RFC 768.
    pub fn compute_ipv4_checksum(
        &self,
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        payload: &[u8],
    ) -> Result<u16, NetProtoError> {
        let total_usize = UDP_HDR_LEN
            .checked_add(payload.len())
            .ok_or(NetProtoError::PayloadTooLarge)?;
        let udp_len = u16::try_from(total_usize).map_err(|_| NetProtoError::PayloadTooLarge)?;

        let mut pseudo = [0u8; 12];
        pseudo[0..4].copy_from_slice(&src_ip);
        pseudo[4..8].copy_from_slice(&dst_ip);
        pseudo[8] = 0;
        pseudo[9] = IP_PROTO_UDP;
        pseudo[10..12].copy_from_slice(&udp_len.to_be_bytes());

        let mut hdr_bytes = [0u8; UDP_HDR_LEN];
        hdr_bytes[0..2].copy_from_slice(&self.src_port.to_be_bytes());
        hdr_bytes[2..4].copy_from_slice(&self.dst_port.to_be_bytes());
        hdr_bytes[4..6].copy_from_slice(&udp_len.to_be_bytes());
        hdr_bytes[6..8].copy_from_slice(&0u16.to_be_bytes());

        let sum = checksum_accumulate(0, &pseudo);
        let sum = checksum_accumulate(sum, &hdr_bytes);
        let sum = checksum_accumulate(sum, payload);
        let csum = checksum_finish(sum);
        Ok(if csum == 0 { 0xFFFF } else { csum })
    }

    /// Parses a UDP datagram header and returns `(header, payload_slice)`.
    pub fn parse(buf: &[u8]) -> Result<(Self, &[u8]), NetProtoError> {
        if buf.len() < UDP_HDR_LEN {
            return Err(NetProtoError::BufferTooShort);
        }
        let src_port = u16::from_be_bytes([buf[0], buf[1]]);
        let dst_port = u16::from_be_bytes([buf[2], buf[3]]);
        let length = u16::from_be_bytes([buf[4], buf[5]]);
        let checksum = u16::from_be_bytes([buf[6], buf[7]]);
        if (length as usize) < UDP_HDR_LEN || (length as usize) > buf.len() {
            return Err(NetProtoError::InvalidTotalLength);
        }
        Ok((
            Self {
                src_port,
                dst_port,
                length,
                checksum,
            },
            &buf[UDP_HDR_LEN..length as usize],
        ))
    }

    /// Parses a UDP datagram and verifies its IPv4 pseudo-header checksum when nonzero.
    pub fn parse_and_verify_ipv4<'a>(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        buf: &'a [u8],
    ) -> Result<(Self, &'a [u8]), NetProtoError> {
        let (hdr, payload) = Self::parse(buf)?;
        if hdr.checksum != 0 {
            let expected = hdr.compute_ipv4_checksum(src_ip, dst_ip, payload)?;
            if hdr.checksum != expected {
                return Err(NetProtoError::InvalidChecksum);
            }
        }
        Ok((hdr, payload))
    }

    /// Encodes the UDP header and `payload` into `out` with an IPv4 pseudo-header checksum.
    pub fn encode_ipv4(
        &self,
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        payload: &[u8],
        out: &mut [u8],
    ) -> Result<usize, NetProtoError> {
        let total = UDP_HDR_LEN
            .checked_add(payload.len())
            .ok_or(NetProtoError::PayloadTooLarge)?;
        let udp_len = u16::try_from(total).map_err(|_| NetProtoError::PayloadTooLarge)?;
        if out.len() < total {
            return Err(NetProtoError::BufferTooShort);
        }
        let csum = self.compute_ipv4_checksum(src_ip, dst_ip, payload)?;
        out[0..2].copy_from_slice(&self.src_port.to_be_bytes());
        out[2..4].copy_from_slice(&self.dst_port.to_be_bytes());
        out[4..6].copy_from_slice(&udp_len.to_be_bytes());
        out[6..8].copy_from_slice(&csum.to_be_bytes());
        out[UDP_HDR_LEN..total].copy_from_slice(payload);
        Ok(total)
    }
}
