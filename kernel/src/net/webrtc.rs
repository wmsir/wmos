//! WebRTC Real-Time Communications Stack (`net/webrtc.rs`).
//!
//! Pure-Rust `#![no_std]` (plus `alloc`) implementation of:
//! 1. STUN (RFC 5389 / RFC 8489): 20-byte header codec, `XOR-MAPPED-ADDRESS`, and
//!    constant-time HMAC-SHA256 `MESSAGE-INTEGRITY-SHA256` verification.
//! 2. ICE (RFC 8445): Host/PeerReflexive/ServerReflexive/Relay candidate priority,
//!    pair priority sorting, and `Frozen -> Waiting -> InProgress -> Succeeded` checks.
//! 3. DataChannel (RFC 8832 DCEP `OPEN`/`ACK`) and SRTP (RFC 3550 RTP header +
//!    ChaCha20-Poly1305 AEAD protection with 64-packet sliding anti-replay window).

use alloc::string::String;
use alloc::vec::Vec;
use core::str;

use crate::crypto::chacha20;
use crate::crypto::hmac::{ct_eq, hmac_sha256};

// ============================================================================
// Constants
// ============================================================================

/// Fixed STUN header length in bytes (RFC 5389 §6).
#[allow(dead_code)]
pub const STUN_HEADER_LEN: usize = 20;
/// RFC 5389 STUN magic cookie (`0x2112_A442`).
#[allow(dead_code)]
pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
/// Top 16 bits of `STUN_MAGIC_COOKIE` used to XOR STUN ports (`0x2112`).
#[allow(dead_code)]
pub const STUN_PORT_XOR_MASK: u16 = 0x2112;

/// STUN Binding Request message type (RFC 5389 §15).
#[allow(dead_code)]
pub const STUN_BINDING_REQUEST: u16 = 0x0001;
/// STUN Binding Success Response message type.
#[allow(dead_code)]
pub const STUN_BINDING_SUCCESS: u16 = 0x0101;
/// STUN Binding Error Response message type.
#[allow(dead_code)]
pub const STUN_BINDING_ERROR: u16 = 0x0111;

/// STUN attribute `USERNAME`.
#[allow(dead_code)]
pub const STUN_ATTR_USERNAME: u16 = 0x0006;
/// STUN attribute `MESSAGE-INTEGRITY` (RFC 5389).
#[allow(dead_code)]
pub const STUN_ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
/// STUN attribute `MESSAGE-INTEGRITY-SHA256` (RFC 8489 §14.6, 32-byte HMAC-SHA256).
#[allow(dead_code)]
pub const STUN_ATTR_MESSAGE_INTEGRITY_SHA256: u16 = 0x001C;
/// STUN attribute `XOR-MAPPED-ADDRESS` (RFC 5389 §15.2).
#[allow(dead_code)]
pub const STUN_ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// RFC 8832 DCEP `DATA_CHANNEL_ACK` message type.
#[allow(dead_code)]
pub const DCEP_MSG_ACK: u8 = 0x02;
/// RFC 8832 DCEP `DATA_CHANNEL_OPEN` message type.
#[allow(dead_code)]
pub const DCEP_MSG_OPEN: u8 = 0x03;

/// RFC 3550 fixed RTP header length (without CSRCs).
#[allow(dead_code)]
pub const RTP_FIXED_HEADER_LEN: usize = 12;
/// Poly1305 AEAD authentication tag length appended to SRTP packets.
#[allow(dead_code)]
pub const SRTP_TAG_LEN: usize = 16;

/// Errors returned by STUN, ICE, DCEP, RTP, and SRTP operations.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebRtcError {
    BufferTooShort,
    InvalidStunHeader,
    InvalidMagicCookie,
    InvalidStunLength,
    InvalidAttribute,
    InvalidAddressFamily,
    MissingIntegrity,
    IntegrityMismatch,
    UnsupportedIntegrityLength,
    InvalidIceCandidate,
    InvalidIceTransition {
        from: IcePairState,
        to: IcePairState,
    },
    InvalidDcepMessage,
    InvalidUtf8,
    InvalidRtpHeader,
    SrtpAuthFailed,
    ReplayDetected,
    ReplayTooOld,
}

// ============================================================================
// 1. STUN (RFC 5389 / RFC 8489)
// ============================================================================

/// IPv4 or IPv6 socket endpoint encoded inside `XOR-MAPPED-ADDRESS`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XorMappedAddr {
    V4 { ip: [u8; 4], port: u16 },
    V6 { ip: [u8; 16], port: u16 },
}

#[allow(dead_code)]
impl XorMappedAddr {
    fn encode_value(self, transaction_id: &[u8; 12]) -> Vec<u8> {
        let xport = self.port() ^ STUN_PORT_XOR_MASK;
        let cookie_bytes = STUN_MAGIC_COOKIE.to_be_bytes();
        match self {
            Self::V4 { ip, .. } => {
                let mut out = Vec::with_capacity(8);
                out.push(0x00);
                out.push(0x01);
                out.extend_from_slice(&xport.to_be_bytes());
                for i in 0..4 {
                    out.push(ip[i] ^ cookie_bytes[i]);
                }
                out
            }
            Self::V6 { ip, .. } => {
                let mut out = Vec::with_capacity(20);
                out.push(0x00);
                out.push(0x02);
                out.extend_from_slice(&xport.to_be_bytes());
                for i in 0..4 {
                    out.push(ip[i] ^ cookie_bytes[i]);
                }
                for i in 0..12 {
                    out.push(ip[4 + i] ^ transaction_id[i]);
                }
                out
            }
        }
    }

    fn decode_value(value: &[u8], transaction_id: &[u8; 12]) -> Result<Self, WebRtcError> {
        if value.len() < 4 {
            return Err(WebRtcError::InvalidAttribute);
        }
        let xport = u16::from_be_bytes([value[2], value[3]]);
        let port = xport ^ STUN_PORT_XOR_MASK;
        let cookie_bytes = STUN_MAGIC_COOKIE.to_be_bytes();
        match value[1] {
            0x01 => {
                if value.len() != 8 {
                    return Err(WebRtcError::InvalidAttribute);
                }
                let mut ip = [0u8; 4];
                for i in 0..4 {
                    ip[i] = value[4 + i] ^ cookie_bytes[i];
                }
                Ok(Self::V4 { ip, port })
            }
            0x02 => {
                if value.len() != 20 {
                    return Err(WebRtcError::InvalidAttribute);
                }
                let mut ip = [0u8; 16];
                for i in 0..4 {
                    ip[i] = value[4 + i] ^ cookie_bytes[i];
                }
                for i in 0..12 {
                    ip[4 + i] = value[8 + i] ^ transaction_id[i];
                }
                Ok(Self::V6 { ip, port })
            }
            _ => Err(WebRtcError::InvalidAddressFamily),
        }
    }

    pub const fn port(self) -> u16 {
        match self {
            Self::V4 { port, .. } | Self::V6 { port, .. } => port,
        }
    }

    pub const fn is_v4(self) -> bool {
        matches!(self, Self::V4 { .. })
    }
}

/// Raw TLV attribute inside a STUN message.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StunAttribute {
    pub attr_type: u16,
    pub value: Vec<u8>,
}

/// Parsed or outgoing RFC 5389 STUN message.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StunMessage {
    pub msg_type: u16,
    pub transaction_id: [u8; 12],
    pub attributes: Vec<StunAttribute>,
}

#[allow(dead_code)]
impl StunMessage {
    pub fn new(msg_type: u16, transaction_id: [u8; 12]) -> Result<Self, WebRtcError> {
        if (msg_type & 0xC000) != 0 {
            return Err(WebRtcError::InvalidStunHeader);
        }
        Ok(Self {
            msg_type,
            transaction_id,
            attributes: Vec::new(),
        })
    }

    pub fn binding_request(transaction_id: [u8; 12]) -> Self {
        Self {
            msg_type: STUN_BINDING_REQUEST,
            transaction_id,
            attributes: Vec::new(),
        }
    }

    pub fn binding_success(transaction_id: [u8; 12]) -> Self {
        Self {
            msg_type: STUN_BINDING_SUCCESS,
            transaction_id,
            attributes: Vec::new(),
        }
    }

    pub fn add_attr(&mut self, attr_type: u16, value: &[u8]) {
        self.attributes.push(StunAttribute {
            attr_type,
            value: value.to_vec(),
        });
    }

    pub fn add_xor_mapped_address(&mut self, addr: XorMappedAddr) {
        let val = addr.encode_value(&self.transaction_id);
        self.attributes.push(StunAttribute {
            attr_type: STUN_ATTR_XOR_MAPPED_ADDRESS,
            value: val,
        });
    }

    /// Extracts and decodes the first `XOR-MAPPED-ADDRESS` attribute if present.
    pub fn xor_mapped_address(&self) -> Result<Option<XorMappedAddr>, WebRtcError> {
        for attr in &self.attributes {
            if attr.attr_type == STUN_ATTR_XOR_MAPPED_ADDRESS {
                return XorMappedAddr::decode_value(&attr.value, &self.transaction_id).map(Some);
            }
        }
        Ok(None)
    }

    /// Encodes the STUN header and all current attributes without integrity trailer.
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        if (self.msg_type & 0xC000) != 0 {
            return Err(WebRtcError::InvalidStunHeader);
        }
        let attr_len = padded_attrs_len(&self.attributes)?;
        let attr_len_u16 = u16::try_from(attr_len).map_err(|_| WebRtcError::InvalidStunLength)?;
        let mut out = Vec::with_capacity(STUN_HEADER_LEN + attr_len);
        write_stun_header(&mut out, self.msg_type, attr_len_u16, &self.transaction_id);
        for attr in &self.attributes {
            write_stun_attr(&mut out, attr.attr_type, &attr.value);
        }
        Ok(out)
    }

    /// Encodes the STUN message and appends a 32-byte HMAC-SHA256 `MESSAGE-INTEGRITY-SHA256` (`0x001C`).
    pub fn encode_with_integrity(&self, key: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        if (self.msg_type & 0xC000) != 0 {
            return Err(WebRtcError::InvalidStunHeader);
        }
        let base_attr_len = padded_attrs_len(&self.attributes)?;
        let total_attr_len = base_attr_len
            .checked_add(4 + 32)
            .ok_or(WebRtcError::InvalidStunLength)?;
        let total_attr_u16 =
            u16::try_from(total_attr_len).map_err(|_| WebRtcError::InvalidStunLength)?;
        let mut out = Vec::with_capacity(STUN_HEADER_LEN + total_attr_len);
        write_stun_header(&mut out, self.msg_type, total_attr_u16, &self.transaction_id);
        for attr in &self.attributes {
            write_stun_attr(&mut out, attr.attr_type, &attr.value);
        }
        let mac = hmac_sha256(key, &out);
        write_stun_attr(&mut out, STUN_ATTR_MESSAGE_INTEGRITY_SHA256, &mac);
        Ok(out)
    }

    /// Decodes a wire STUN packet, validating header bits, magic cookie, length, and TLV padding.
    pub fn decode(bytes: &[u8]) -> Result<Self, WebRtcError> {
        if bytes.len() < STUN_HEADER_LEN {
            return Err(WebRtcError::BufferTooShort);
        }
        let msg_type = u16::from_be_bytes([bytes[0], bytes[1]]);
        if (msg_type & 0xC000) != 0 {
            return Err(WebRtcError::InvalidStunHeader);
        }
        let msg_len = u16::from_be_bytes([bytes[2], bytes[3]]) as usize;
        if (msg_len & 3) != 0 || STUN_HEADER_LEN + msg_len != bytes.len() {
            return Err(WebRtcError::InvalidStunLength);
        }
        let cookie = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if cookie != STUN_MAGIC_COOKIE {
            return Err(WebRtcError::InvalidMagicCookie);
        }
        let mut transaction_id = [0u8; 12];
        transaction_id.copy_from_slice(&bytes[8..20]);

        let mut attributes = Vec::new();
        let mut off = STUN_HEADER_LEN;
        while off < bytes.len() {
            if off + 4 > bytes.len() {
                return Err(WebRtcError::InvalidAttribute);
            }
            let attr_type = u16::from_be_bytes([bytes[off], bytes[off + 1]]);
            let val_len = u16::from_be_bytes([bytes[off + 2], bytes[off + 3]]) as usize;
            let padded = align_up_4(val_len)?;
            off += 4;
            if off + padded > bytes.len() {
                return Err(WebRtcError::InvalidAttribute);
            }
            attributes.push(StunAttribute {
                attr_type,
                value: bytes[off..off + val_len].to_vec(),
            });
            off += padded;
        }
        Ok(Self {
            msg_type,
            transaction_id,
            attributes,
        })
    }

    /// Verifies the HMAC-SHA256 `MESSAGE-INTEGRITY-SHA256` (`0x001C`) or 32-byte `0x0008` trailer
    /// against `raw_packet` in constant time.
    pub fn verify_message_integrity(raw_packet: &[u8], key: &[u8]) -> Result<(), WebRtcError> {
        if raw_packet.len() < STUN_HEADER_LEN {
            return Err(WebRtcError::BufferTooShort);
        }
        let msg_type = u16::from_be_bytes([raw_packet[0], raw_packet[1]]);
        let msg_len = u16::from_be_bytes([raw_packet[2], raw_packet[3]]) as usize;
        if (msg_type & 0xC000) != 0 {
            return Err(WebRtcError::InvalidStunHeader);
        }
        if (msg_len & 3) != 0 || STUN_HEADER_LEN + msg_len != raw_packet.len() {
            return Err(WebRtcError::InvalidStunLength);
        }
        if u32::from_be_bytes([raw_packet[4], raw_packet[5], raw_packet[6], raw_packet[7]])
            != STUN_MAGIC_COOKIE
        {
            return Err(WebRtcError::InvalidMagicCookie);
        }

        let mut off = STUN_HEADER_LEN;
        while off < raw_packet.len() {
            if off + 4 > raw_packet.len() {
                return Err(WebRtcError::InvalidAttribute);
            }
            let attr_type = u16::from_be_bytes([raw_packet[off], raw_packet[off + 1]]);
            let val_len = u16::from_be_bytes([raw_packet[off + 2], raw_packet[off + 3]]) as usize;
            let padded = align_up_4(val_len)?;
            if off + 4 + padded > raw_packet.len() {
                return Err(WebRtcError::InvalidAttribute);
            }
            if attr_type == STUN_ATTR_MESSAGE_INTEGRITY_SHA256
                || attr_type == STUN_ATTR_MESSAGE_INTEGRITY
            {
                if val_len != 32 {
                    return Err(WebRtcError::UnsupportedIntegrityLength);
                }
                let adjusted_len = (off - STUN_HEADER_LEN) + 4 + 32;
                let adjusted_u16 =
                    u16::try_from(adjusted_len).map_err(|_| WebRtcError::InvalidStunLength)?;
                let mut prefix = raw_packet[..off].to_vec();
                prefix[2..4].copy_from_slice(&adjusted_u16.to_be_bytes());
                let expected = hmac_sha256(key, &prefix);
                let provided = &raw_packet[off + 4..off + 4 + 32];
                return if ct_eq(&expected, provided) {
                    Ok(())
                } else {
                    Err(WebRtcError::IntegrityMismatch)
                };
            }
            off += 4 + padded;
        }
        Err(WebRtcError::MissingIntegrity)
    }
}

fn align_up_4(n: usize) -> Result<usize, WebRtcError> {
    let rem = n & 3;
    if rem == 0 {
        Ok(n)
    } else {
        n.checked_add(4 - rem).ok_or(WebRtcError::InvalidStunLength)
    }
}

fn padded_attrs_len(attrs: &[StunAttribute]) -> Result<usize, WebRtcError> {
    let mut total = 0usize;
    for attr in attrs {
        let padded = align_up_4(attr.value.len())?;
        total = total
            .checked_add(4)
            .and_then(|v| v.checked_add(padded))
            .ok_or(WebRtcError::InvalidStunLength)?;
    }
    Ok(total)
}

fn write_stun_header(dst: &mut Vec<u8>, msg_type: u16, msg_len: u16, tx_id: &[u8; 12]) {
    dst.extend_from_slice(&msg_type.to_be_bytes());
    dst.extend_from_slice(&msg_len.to_be_bytes());
    dst.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    dst.extend_from_slice(tx_id);
}

fn write_stun_attr(dst: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    dst.extend_from_slice(&attr_type.to_be_bytes());
    dst.extend_from_slice(&(value.len() as u16).to_be_bytes());
    dst.extend_from_slice(value);
    let rem = value.len() & 3;
    if rem != 0 {
        dst.resize(dst.len() + (4 - rem), 0);
    }
}

// ============================================================================
// 2. ICE (RFC 8445)
// ============================================================================

/// ICE candidate category and RFC 8445 recommended type preferences.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IceCandidateType {
    Host,
    PeerReflexive,
    ServerReflexive,
    Relay,
}

#[allow(dead_code)]
impl IceCandidateType {
    pub const fn default_type_pref(self) -> u8 {
        match self {
            Self::Host => 126,
            Self::PeerReflexive => 110,
            Self::ServerReflexive => 100,
            Self::Relay => 0,
        }
    }
}

/// Transport candidate described by ICE (RFC 8445 §5.1).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IceCandidate {
    pub candidate_type: IceCandidateType,
    pub component_id: u8,
    pub addr: XorMappedAddr,
    pub priority: u32,
}

#[allow(dead_code)]
impl IceCandidate {
    /// Computes RFC 8445 §5.1.2.1 priority:
    /// `((1 << 24) * type_pref) + ((1 << 8) * local_pref) + (256 - component_id)`.
    pub fn compute_priority(
        type_pref: u8,
        local_pref: u16,
        component_id: u8,
    ) -> Result<u32, WebRtcError> {
        if type_pref > 126 || component_id == 0 {
            return Err(WebRtcError::InvalidIceCandidate);
        }
        Ok(((1u32 << 24) * (type_pref as u32))
            + ((1u32 << 8) * (local_pref as u32))
            + (256u32 - (component_id as u32)))
    }

    pub fn new(
        candidate_type: IceCandidateType,
        local_pref: u16,
        component_id: u8,
        addr: XorMappedAddr,
    ) -> Result<Self, WebRtcError> {
        let priority = Self::compute_priority(
            candidate_type.default_type_pref(),
            local_pref,
            component_id,
        )?;
        Ok(Self {
            candidate_type,
            component_id,
            addr,
            priority,
        })
    }
}

/// Connectivity check state machine for an ICE candidate pair (RFC 8445 §6.1.2.6).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IcePairState {
    Frozen,
    Waiting,
    InProgress,
    Succeeded,
    Failed,
}

/// Paired local and remote ICE candidates ordered by RFC 8445 pair priority.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IceCandidatePair {
    pub local: IceCandidate,
    pub remote: IceCandidate,
    pub pair_priority: u64,
    pub state: IcePairState,
}

#[allow(dead_code)]
impl IceCandidatePair {
    /// Computes RFC 8445 §6.1.2.3 pair priority from controlling (`g`) and controlled (`d`).
    pub const fn compute_pair_priority(controlling_prio: u32, controlled_prio: u32) -> u64 {
        let (min_p, max_p) = if controlling_prio < controlled_prio {
            (controlling_prio as u64, controlled_prio as u64)
        } else {
            (controlled_prio as u64, controlling_prio as u64)
        };
        let tie = if controlling_prio > controlled_prio {
            1u64
        } else {
            0u64
        };
        (min_p << 32) + (max_p << 1) + tie
    }

    pub fn new(local: IceCandidate, remote: IceCandidate, local_is_controlling: bool) -> Self {
        let (g, d) = if local_is_controlling {
            (local.priority, remote.priority)
        } else {
            (remote.priority, local.priority)
        };
        Self {
            local,
            remote,
            pair_priority: Self::compute_pair_priority(g, d),
            state: IcePairState::Frozen,
        }
    }

    /// Transitions `Frozen -> Waiting`.
    pub fn unfreeze(&mut self) -> Result<(), WebRtcError> {
        if self.state != IcePairState::Frozen {
            return Err(WebRtcError::InvalidIceTransition {
                from: self.state,
                to: IcePairState::Waiting,
            });
        }
        self.state = IcePairState::Waiting;
        Ok(())
    }

    /// Transitions `Waiting -> InProgress`.
    pub fn start_check(&mut self) -> Result<(), WebRtcError> {
        if self.state != IcePairState::Waiting {
            return Err(WebRtcError::InvalidIceTransition {
                from: self.state,
                to: IcePairState::InProgress,
            });
        }
        self.state = IcePairState::InProgress;
        Ok(())
    }

    /// Transitions `InProgress -> Succeeded`.
    pub fn mark_succeeded(&mut self) -> Result<(), WebRtcError> {
        if self.state != IcePairState::InProgress {
            return Err(WebRtcError::InvalidIceTransition {
                from: self.state,
                to: IcePairState::Succeeded,
            });
        }
        self.state = IcePairState::Succeeded;
        Ok(())
    }

    /// Transitions `InProgress -> Failed`.
    pub fn mark_failed(&mut self) -> Result<(), WebRtcError> {
        if self.state != IcePairState::InProgress {
            return Err(WebRtcError::InvalidIceTransition {
                from: self.state,
                to: IcePairState::Failed,
            });
        }
        self.state = IcePairState::Failed;
        Ok(())
    }
}

/// Priority-sorted ICE checklist managing candidate pair connectivity checks.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct IceChecklist {
    pairs: Vec<IceCandidatePair>,
}

#[allow(dead_code)]
impl IceChecklist {
    /// Pairs matching local/remote candidates (same component ID and address family),
    /// sorted descending by RFC 8445 pair priority.
    pub fn build(
        local: &[IceCandidate],
        remote: &[IceCandidate],
        local_is_controlling: bool,
    ) -> Self {
        let mut pairs = Vec::new();
        for &l in local {
            for &r in remote {
                if l.component_id == r.component_id && l.addr.is_v4() == r.addr.is_v4() {
                    pairs.push(IceCandidatePair::new(l, r, local_is_controlling));
                }
            }
        }
        pairs.sort_by(|a, b| {
            b.pair_priority
                .cmp(&a.pair_priority)
                .then_with(|| b.local.priority.cmp(&a.local.priority))
                .then_with(|| b.remote.priority.cmp(&a.remote.priority))
        });
        Self { pairs }
    }

    pub fn pairs(&self) -> &[IceCandidatePair] {
        &self.pairs
    }

    pub fn pairs_mut(&mut self) -> &mut [IceCandidatePair] {
        &mut self.pairs
    }

    /// Unfreezes the highest-priority frozen pair and returns its index.
    pub fn unfreeze_next(&mut self) -> Option<usize> {
        let pos = self
            .pairs
            .iter()
            .position(|p| p.state == IcePairState::Frozen)?;
        let _ = self.pairs[pos].unfreeze();
        Some(pos)
    }

    /// Returns the highest-priority succeeded pair, if any.
    pub fn selected_pair(&self) -> Option<&IceCandidatePair> {
        self.pairs
            .iter()
            .find(|p| p.state == IcePairState::Succeeded)
    }
}

// ============================================================================
// 3. DataChannel DCEP (RFC 8832)
// ============================================================================

/// RFC 8832 DataChannel reliability and ordering mode.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataChannelType {
    ReliableOrdered,
    ReliableUnordered,
    PartialReliableRexmitOrdered,
    PartialReliableRexmitUnordered,
    PartialReliableTimedOrdered,
    PartialReliableTimedUnordered,
}

impl DataChannelType {
    const fn to_wire(self) -> u8 {
        match self {
            Self::ReliableOrdered => 0x00,
            Self::ReliableUnordered => 0x80,
            Self::PartialReliableRexmitOrdered => 0x01,
            Self::PartialReliableRexmitUnordered => 0x81,
            Self::PartialReliableTimedOrdered => 0x02,
            Self::PartialReliableTimedUnordered => 0x82,
        }
    }

    const fn from_wire(b: u8) -> Result<Self, WebRtcError> {
        match b {
            0x00 => Ok(Self::ReliableOrdered),
            0x80 => Ok(Self::ReliableUnordered),
            0x01 => Ok(Self::PartialReliableRexmitOrdered),
            0x81 => Ok(Self::PartialReliableRexmitUnordered),
            0x02 => Ok(Self::PartialReliableTimedOrdered),
            0x82 => Ok(Self::PartialReliableTimedUnordered),
            _ => Err(WebRtcError::InvalidDcepMessage),
        }
    }
}

/// RFC 8832 `DATA_CHANNEL_OPEN` control payload.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataChannelOpen {
    pub channel_type: DataChannelType,
    pub priority: u16,
    pub reliability_param: u32,
    pub label: String,
    pub protocol: String,
}

/// RFC 8832 DataChannel Establishment Protocol message.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DcepMessage {
    Open(DataChannelOpen),
    Ack,
}

#[allow(dead_code)]
impl DcepMessage {
    /// Encodes a DCEP `OPEN` or `ACK` message to wire bytes.
    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        match self {
            Self::Ack => Ok(alloc::vec![DCEP_MSG_ACK]),
            Self::Open(open) => {
                let label_len = u16::try_from(open.label.len())
                    .map_err(|_| WebRtcError::InvalidDcepMessage)?;
                let proto_len = u16::try_from(open.protocol.len())
                    .map_err(|_| WebRtcError::InvalidDcepMessage)?;
                let mut out =
                    Vec::with_capacity(12 + open.label.len() + open.protocol.len());
                out.push(DCEP_MSG_OPEN);
                out.push(open.channel_type.to_wire());
                out.extend_from_slice(&open.priority.to_be_bytes());
                out.extend_from_slice(&open.reliability_param.to_be_bytes());
                out.extend_from_slice(&label_len.to_be_bytes());
                out.extend_from_slice(&proto_len.to_be_bytes());
                out.extend_from_slice(open.label.as_bytes());
                out.extend_from_slice(open.protocol.as_bytes());
                Ok(out)
            }
        }
    }

    /// Decodes a DCEP `OPEN` or `ACK` message from wire bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, WebRtcError> {
        if bytes.is_empty() {
            return Err(WebRtcError::BufferTooShort);
        }
        match bytes[0] {
            DCEP_MSG_ACK => {
                if bytes.len() != 1 {
                    return Err(WebRtcError::InvalidDcepMessage);
                }
                Ok(Self::Ack)
            }
            DCEP_MSG_OPEN => {
                if bytes.len() < 12 {
                    return Err(WebRtcError::BufferTooShort);
                }
                let channel_type = DataChannelType::from_wire(bytes[1])?;
                let priority = u16::from_be_bytes([bytes[2], bytes[3]]);
                let reliability_param =
                    u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                let label_len = u16::from_be_bytes([bytes[8], bytes[9]]) as usize;
                let proto_len = u16::from_be_bytes([bytes[10], bytes[11]]) as usize;
                let expected = 12usize
                    .checked_add(label_len)
                    .and_then(|v| v.checked_add(proto_len))
                    .ok_or(WebRtcError::InvalidDcepMessage)?;
                if bytes.len() != expected {
                    return Err(WebRtcError::InvalidDcepMessage);
                }
                let label = str::from_utf8(&bytes[12..12 + label_len])
                    .map_err(|_| WebRtcError::InvalidUtf8)?;
                let protocol = str::from_utf8(&bytes[12 + label_len..expected])
                    .map_err(|_| WebRtcError::InvalidUtf8)?;
                Ok(Self::Open(DataChannelOpen {
                    channel_type,
                    priority,
                    reliability_param,
                    label: String::from(label),
                    protocol: String::from(protocol),
                }))
            }
            _ => Err(WebRtcError::InvalidDcepMessage),
        }
    }
}

// ============================================================================
// 4. RTP Header (RFC 3550) & SRTP ChaCha20-Poly1305 with Replay Window
// ============================================================================

/// Fixed + CSRC RTP header (RFC 3550 §5.1).
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtpHeader {
    pub version: u8,
    pub padding: bool,
    pub extension: bool,
    pub marker: bool,
    pub payload_type: u8,
    pub sequence_number: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub csrcs: Vec<u32>,
}

#[allow(dead_code)]
impl RtpHeader {
    /// Creates an RTPv2 header with no CSRCs, padding, or extension.
    pub fn new(payload_type: u8, sequence_number: u16, timestamp: u32, ssrc: u32) -> Self {
        Self {
            version: 2,
            padding: false,
            extension: false,
            marker: false,
            payload_type: payload_type & 0x7F,
            sequence_number,
            timestamp,
            ssrc,
            csrcs: Vec::new(),
        }
    }

    pub fn encode(&self) -> Result<Vec<u8>, WebRtcError> {
        if self.version != 2 || self.csrcs.len() > 15 || self.payload_type > 0x7F {
            return Err(WebRtcError::InvalidRtpHeader);
        }
        let mut out = Vec::with_capacity(RTP_FIXED_HEADER_LEN + self.csrcs.len() * 4);
        let b0 = (self.version << 6)
            | ((self.padding as u8) << 5)
            | ((self.extension as u8) << 4)
            | (self.csrcs.len() as u8);
        let b1 = ((self.marker as u8) << 7) | (self.payload_type & 0x7F);
        out.push(b0);
        out.push(b1);
        out.extend_from_slice(&self.sequence_number.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.ssrc.to_be_bytes());
        for &csrc in &self.csrcs {
            out.extend_from_slice(&csrc.to_be_bytes());
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<(Self, usize), WebRtcError> {
        if bytes.len() < RTP_FIXED_HEADER_LEN {
            return Err(WebRtcError::BufferTooShort);
        }
        let version = bytes[0] >> 6;
        if version != 2 {
            return Err(WebRtcError::InvalidRtpHeader);
        }
        let padding = (bytes[0] & 0x20) != 0;
        let extension = (bytes[0] & 0x10) != 0;
        let csrc_count = (bytes[0] & 0x0F) as usize;
        let hdr_len = RTP_FIXED_HEADER_LEN + csrc_count * 4;
        if bytes.len() < hdr_len {
            return Err(WebRtcError::BufferTooShort);
        }
        let marker = (bytes[1] & 0x80) != 0;
        let payload_type = bytes[1] & 0x7F;
        let sequence_number = u16::from_be_bytes([bytes[2], bytes[3]]);
        let timestamp = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let ssrc = u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let mut csrcs = Vec::with_capacity(csrc_count);
        for i in 0..csrc_count {
            let off = RTP_FIXED_HEADER_LEN + i * 4;
            csrcs.push(u32::from_be_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
            ]));
        }
        Ok((
            Self {
                version,
                padding,
                extension,
                marker,
                payload_type,
                sequence_number,
                timestamp,
                ssrc,
                csrcs,
            },
            hdr_len,
        ))
    }
}

#[derive(Clone, Copy, Debug)]
struct ReplayWindow {
    initialized: bool,
    highest: u64,
    bitmap: u64,
}

impl ReplayWindow {
    const fn new() -> Self {
        Self {
            initialized: false,
            highest: 0,
            bitmap: 0,
        }
    }

    fn check(&self, index: u64) -> Result<(), WebRtcError> {
        if !self.initialized || index > self.highest {
            return Ok(());
        }
        let diff = self.highest - index;
        if diff >= 64 {
            return Err(WebRtcError::ReplayTooOld);
        }
        if (self.bitmap & (1u64 << diff)) != 0 {
            return Err(WebRtcError::ReplayDetected);
        }
        Ok(())
    }

    fn commit(&mut self, index: u64) {
        if !self.initialized {
            self.initialized = true;
            self.highest = index;
            self.bitmap = 1;
        } else if index > self.highest {
            let shift = index - self.highest;
            self.bitmap = if shift >= 64 {
                1
            } else {
                (self.bitmap << shift) | 1
            };
            self.highest = index;
        } else {
            let diff = self.highest - index;
            self.bitmap |= 1u64 << diff;
        }
    }

    fn estimate_roc(&self, seq: u16) -> u32 {
        if !self.initialized {
            return 0;
        }
        let roc_l = (self.highest >> 16) as u32;
        let seq_l = (self.highest & 0xFFFF) as u16;
        if seq_l < 32768 {
            if seq > seq_l && (seq - seq_l) > 32768 {
                roc_l.saturating_sub(1)
            } else {
                roc_l
            }
        } else if (seq_l - 32768) > seq {
            roc_l.wrapping_add(1)
        } else {
            roc_l
        }
    }
}

/// SRTP AEAD ChaCha20-Poly1305 session context with RFC 7714-style 96-bit nonces
/// and a 64-packet sliding anti-replay window.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct SrtpContext {
    key: [u8; 32],
    salt: [u8; 12],
    tx_roc: u32,
    last_tx_seq: Option<u16>,
    replay: ReplayWindow,
}

#[allow(dead_code)]
impl SrtpContext {
    pub const fn new(key: [u8; 32], salt: [u8; 12]) -> Self {
        Self {
            key,
            salt,
            tx_roc: 0,
            last_tx_seq: None,
            replay: ReplayWindow::new(),
        }
    }

    /// Derives the 12-byte RFC 7714-style nonce: `salt XOR (0x0000 || ssrc || roc || seq)`.
    fn build_nonce(&self, ssrc: u32, roc: u32, seq: u16) -> [u8; 12] {
        let mut nonce = [0u8; 12];
        nonce[2..6].copy_from_slice(&ssrc.to_be_bytes());
        nonce[6..10].copy_from_slice(&roc.to_be_bytes());
        nonce[10..12].copy_from_slice(&seq.to_be_bytes());
        for i in 0..12 {
            nonce[i] ^= self.salt[i];
        }
        nonce
    }

    /// Encrypts and authenticates an RTP packet (`header` in cleartext as AAD).
    pub fn protect(&mut self, header: &RtpHeader, payload: &[u8]) -> Result<Vec<u8>, WebRtcError> {
        if let Some(prev) = self.last_tx_seq {
            if prev > 49_152 && header.sequence_number < 16_384 {
                self.tx_roc = self.tx_roc.wrapping_add(1);
            }
        }
        self.last_tx_seq = Some(header.sequence_number);

        let aad = header.encode()?;
        let nonce = self.build_nonce(header.ssrc, self.tx_roc, header.sequence_number);
        let sealed = chacha20::seal(&self.key, &nonce, &aad, payload);
        let mut pkt = Vec::with_capacity(aad.len() + sealed.len());
        pkt.extend_from_slice(&aad);
        pkt.extend_from_slice(&sealed);
        Ok(pkt)
    }

    /// Verifies anti-replay state and AEAD tag before decrypting an SRTP packet.
    ///
    /// Invalid or tampered packets never advance the replay window.
    pub fn unprotect(&mut self, packet: &[u8]) -> Result<(RtpHeader, Vec<u8>), WebRtcError> {
        let (header, hdr_len) = RtpHeader::decode(packet)?;
        if packet.len() < hdr_len + SRTP_TAG_LEN {
            return Err(WebRtcError::BufferTooShort);
        }
        let est_roc = self.replay.estimate_roc(header.sequence_number);
        let index = ((est_roc as u64) << 16) | (header.sequence_number as u64);
        self.replay.check(index)?;

        let aad = &packet[..hdr_len];
        let ct_and_tag = &packet[hdr_len..];
        let nonce = self.build_nonce(header.ssrc, est_roc, header.sequence_number);
        let plaintext = chacha20::open(&self.key, &nonce, aad, ct_and_tag)
            .map_err(|_| WebRtcError::SrtpAuthFailed)?;

        self.replay.commit(index);
        Ok((header, plaintext))
    }
}

// ============================================================================
// Self-Test
// ============================================================================

/// Verifies STUN RFC 5389/8489 codecs + HMAC-SHA256 integrity, ICE priority & state
/// transitions, DCEP `OPEN`/`ACK`, and SRTP ChaCha20-Poly1305 + anti-replay checks.
#[allow(dead_code)]
pub fn webrtc_selftest() -> bool {
    // 1. STUN Binding Request/Success, XOR-MAPPED-ADDRESS, and HMAC-SHA256 integrity.
    let tx_id: [u8; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
    let key = b"wmos-stun-secret-ice-pwd";
    let mapped_v4 = XorMappedAddr::V4 {
        ip: [203, 0, 113, 42],
        port: 54321,
    };

    let mut req = StunMessage::binding_request(tx_id);
    req.add_attr(STUN_ATTR_USERNAME, b"alice:bob");
    let req_bytes = match req.encode_with_integrity(key) {
        Ok(b) => b,
        Err(_) => return false,
    };
    if req_bytes.len() < STUN_HEADER_LEN {
        return false;
    }
    if u32::from_be_bytes([req_bytes[4], req_bytes[5], req_bytes[6], req_bytes[7]])
        != STUN_MAGIC_COOKIE
    {
        return false;
    }
    if StunMessage::verify_message_integrity(&req_bytes, key).is_err() {
        return false;
    }
    if StunMessage::verify_message_integrity(&req_bytes, b"wrong-key")
        != Err(WebRtcError::IntegrityMismatch)
    {
        return false;
    }
    let mut tampered_req = req_bytes.clone();
    tampered_req[STUN_HEADER_LEN + 4] ^= 0x01;
    if StunMessage::verify_message_integrity(&tampered_req, key)
        != Err(WebRtcError::IntegrityMismatch)
    {
        return false;
    }

    let mut resp = StunMessage::binding_success(tx_id);
    resp.add_xor_mapped_address(mapped_v4);
    let resp_bytes = match resp.encode_with_integrity(key) {
        Ok(b) => b,
        Err(_) => return false,
    };
    // Verify wire XOR of port (0x2112) and IPv4 (0x2112_A442).
    let raw_xport = u16::from_be_bytes([resp_bytes[26], resp_bytes[27]]);
    if raw_xport != (54321 ^ STUN_PORT_XOR_MASK) {
        return false;
    }
    let cookie_b = STUN_MAGIC_COOKIE.to_be_bytes();
    if resp_bytes[28..32]
        != [
            203 ^ cookie_b[0],
            0 ^ cookie_b[1],
            113 ^ cookie_b[2],
            42 ^ cookie_b[3],
        ]
    {
        return false;
    }
    let decoded_resp = match StunMessage::decode(&resp_bytes) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if decoded_resp.msg_type != STUN_BINDING_SUCCESS
        || decoded_resp.transaction_id != tx_id
        || decoded_resp.xor_mapped_address() != Ok(Some(mapped_v4))
        || StunMessage::verify_message_integrity(&resp_bytes, key).is_err()
    {
        return false;
    }

    // 2. ICE RFC 8445 priority formula, sorting, and connectivity state machine.
    let host_prio = match IceCandidate::compute_priority(126, 65535, 1) {
        Ok(p) => p,
        Err(_) => return false,
    };
    if host_prio != ((1u32 << 24) * 126 + (1u32 << 8) * 65535 + 255) {
        return false;
    }
    let srflx_prio = match IceCandidate::compute_priority(100, 65535, 1) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let relay_prio = match IceCandidate::compute_priority(0, 65535, 1) {
        Ok(p) => p,
        Err(_) => return false,
    };
    if !(host_prio > srflx_prio && srflx_prio > relay_prio) {
        return false;
    }
    if IceCandidate::compute_priority(126, 65535, 0) != Err(WebRtcError::InvalidIceCandidate) {
        return false;
    }

    let Ok(l_relay) = IceCandidate::new(
        IceCandidateType::Relay,
        65535,
        1,
        XorMappedAddr::V4 {
            ip: [198, 51, 100, 5],
            port: 3478,
        },
    ) else {
        return false;
    };
    let Ok(l_host) = IceCandidate::new(
        IceCandidateType::Host,
        65535,
        1,
        XorMappedAddr::V4 {
            ip: [10, 0, 2, 15],
            port: 50000,
        },
    ) else {
        return false;
    };
    let Ok(r_srflx) = IceCandidate::new(IceCandidateType::ServerReflexive, 65535, 1, mapped_v4)
    else {
        return false;
    };

    let mut checklist = IceChecklist::build(&[l_relay, l_host], &[r_srflx], true);
    if checklist.pairs().len() != 2 {
        return false;
    }
    if checklist.pairs()[0].local.candidate_type != IceCandidateType::Host {
        return false;
    }
    if checklist.pairs()[0].pair_priority <= checklist.pairs()[1].pair_priority {
        return false;
    }
    // Reject skipping states from Frozen.
    if checklist.pairs_mut()[0].start_check().is_ok()
        || checklist.pairs_mut()[0].mark_succeeded().is_ok()
    {
        return false;
    }
    if checklist.unfreeze_next() != Some(0) || checklist.pairs()[0].state != IcePairState::Waiting {
        return false;
    }
    if checklist.pairs_mut()[0].start_check().is_err()
        || checklist.pairs()[0].state != IcePairState::InProgress
    {
        return false;
    }
    if checklist.pairs_mut()[0].mark_succeeded().is_err()
        || checklist.selected_pair().map(|p| p.state) != Some(IcePairState::Succeeded)
    {
        return false;
    }

    // 3. DCEP OPEN / ACK codec.
    let open = DcepMessage::Open(DataChannelOpen {
        channel_type: DataChannelType::ReliableOrdered,
        priority: 256,
        reliability_param: 0,
        label: String::from("wmos-data"),
        protocol: String::from("sctp-json"),
    });
    let open_wire = match open.encode() {
        Ok(b) => b,
        Err(_) => return false,
    };
    if DcepMessage::decode(&open_wire) != Ok(open) {
        return false;
    }
    let ack_wire = match DcepMessage::Ack.encode() {
        Ok(b) => b,
        Err(_) => return false,
    };
    if DcepMessage::decode(&ack_wire) != Ok(DcepMessage::Ack) {
        return false;
    }

    // 4. SRTP ChaCha20-Poly1305 protect/unprotect, tamper rejection, and anti-replay.
    let srtp_key = [0x5Au8; 32];
    let srtp_salt = [0xC3u8; 12];
    let mut tx = SrtpContext::new(srtp_key, srtp_salt);
    let mut rx = SrtpContext::new(srtp_key, srtp_salt);

    let rtp_1 = RtpHeader::new(96, 100, 90_000, 0x1122_3344);
    let payload_1 = b"WMOS WebRTC SRTP frame #100";
    let pkt_1 = match tx.protect(&rtp_1, payload_1) {
        Ok(p) => p,
        Err(_) => return false,
    };

    // Tampered payload fails authentication and must not poison the replay window.
    let mut bad_pkt = pkt_1.clone();
    bad_pkt[RTP_FIXED_HEADER_LEN] ^= 0xFF;
    if rx.unprotect(&bad_pkt) != Err(WebRtcError::SrtpAuthFailed) {
        return false;
    }

    // Tampered AAD (header timestamp) also fails authentication.
    let mut bad_hdr = pkt_1.clone();
    bad_hdr[7] ^= 0x01;
    if rx.unprotect(&bad_hdr) != Err(WebRtcError::SrtpAuthFailed) {
        return false;
    }

    // Original packet still decrypts cleanly after rejected tamper attempts.
    match rx.unprotect(&pkt_1) {
        Ok((hdr, pt)) if hdr == rtp_1 && pt.as_slice() == payload_1 => {}
        _ => return false,
    }

    // Replaying packet #100 must be rejected.
    if rx.unprotect(&pkt_1) != Err(WebRtcError::ReplayDetected) {
        return false;
    }

    // Out-of-order packet #99 inside window succeeds once, then replay fails.
    let rtp_99 = RtpHeader::new(96, 99, 89_000, 0x1122_3344);
    let pkt_99 = match tx.protect(&rtp_99, b"ooo-99") {
        Ok(p) => p,
        Err(_) => return false,
    };
    match rx.unprotect(&pkt_99) {
        Ok((hdr, pt)) if hdr == rtp_99 && pt.as_slice() == b"ooo-99" => {}
        _ => return false,
    }
    if rx.unprotect(&pkt_99) != Err(WebRtcError::ReplayDetected) {
        return false;
    }

    // Packet older than 64-packet window (#35 behind #100) must be rejected.
    let rtp_old = RtpHeader::new(96, 35, 30_000, 0x1122_3344);
    let pkt_old = match tx.protect(&rtp_old, b"stale") {
        Ok(p) => p,
        Err(_) => return false,
    };
    if rx.unprotect(&pkt_old) != Err(WebRtcError::ReplayTooOld) {
        return false;
    }

    // Sequence wrap-around across 0xFFFF -> 0x0001 succeeds with ROC increment.
    let mut wrap_tx = SrtpContext::new(srtp_key, srtp_salt);
    let mut wrap_rx = SrtpContext::new(srtp_key, srtp_salt);
    let p_pre = match wrap_tx.protect(&RtpHeader::new(96, 65_535, 1000, 0xDEAD_BEEF), b"pre") {
        Ok(p) => p,
        Err(_) => return false,
    };
    let p_post = match wrap_tx.protect(&RtpHeader::new(96, 1, 2000, 0xDEAD_BEEF), b"post") {
        Ok(p) => p,
        Err(_) => return false,
    };
    if !matches!(wrap_rx.unprotect(&p_pre), Ok((_, pt)) if pt.as_slice() == b"pre") {
        return false;
    }
    matches!(wrap_rx.unprotect(&p_post), Ok((_, pt)) if pt.as_slice() == b"post")
}
