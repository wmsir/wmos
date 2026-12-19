//! RFC 9000/9001 QUIC v1 framing, variable-length integers, Initial key derivation,
//! and RFC 9114 HTTP/3 frame codec (`#![no_std]`).

use alloc::vec::Vec;

use crate::crypto::hmac;

/// RFC 9000 §15 QUIC version 1 identifier.
#[allow(dead_code)]
pub const QUIC_VERSION_1: u32 = 0x0000_0001;

/// RFC 9001 §5.2 QUIC v1 Initial Salt (20 bytes).
#[allow(dead_code)]
pub const QUIC_V1_INITIAL_SALT: [u8; 20] = [
    0x38, 0x76, 0x2c, 0xf7, 0xf5, 0x59, 0x34, 0xb3, 0x4d, 0x17,
    0x9a, 0xe6, 0xa4, 0xc8, 0x0c, 0xad, 0xcc, 0xbb, 0x7f, 0x0a,
];

/// Maximum value representable by an RFC 9000 §16 variable-length integer (`2^62 - 1`).
#[allow(dead_code)]
pub const QUIC_VARINT_MAX: u64 = (1u64 << 62) - 1;

/// Maximum Connection ID length in QUIC v1 (RFC 9000 §17.2).
#[allow(dead_code)]
pub const QUIC_MAX_CID_LEN: usize = 20;

/// QUIC frame type: PADDING (`0x00`).
#[allow(dead_code)]
pub const QUIC_FRAME_PADDING: u64 = 0x00;
/// QUIC frame type: PING (`0x01`).
#[allow(dead_code)]
pub const QUIC_FRAME_PING: u64 = 0x01;
/// QUIC frame type: ACK without ECN counts (`0x02`).
#[allow(dead_code)]
pub const QUIC_FRAME_ACK: u64 = 0x02;
/// QUIC frame type: ACK with ECN counts (`0x03`).
#[allow(dead_code)]
pub const QUIC_FRAME_ACK_ECN: u64 = 0x03;
/// QUIC frame type: CRYPTO (`0x06`).
#[allow(dead_code)]
pub const QUIC_FRAME_CRYPTO: u64 = 0x06;
/// QUIC frame type: STREAM base (`0x08..=0x0F`).
#[allow(dead_code)]
pub const QUIC_FRAME_STREAM_BASE: u64 = 0x08;
/// QUIC frame type: CONNECTION_CLOSE transport error (`0x1C`).
#[allow(dead_code)]
pub const QUIC_FRAME_CONNECTION_CLOSE_TRANSPORT: u64 = 0x1C;
/// QUIC frame type: CONNECTION_CLOSE application error (`0x1D`).
#[allow(dead_code)]
pub const QUIC_FRAME_CONNECTION_CLOSE_APP: u64 = 0x1D;

/// RFC 9114 §7.2.1 HTTP/3 DATA frame type (`0x00`).
#[allow(dead_code)]
pub const H3_FRAME_DATA: u64 = 0x00;
/// RFC 9114 §7.2.2 HTTP/3 HEADERS frame type (`0x01`).
#[allow(dead_code)]
pub const H3_FRAME_HEADERS: u64 = 0x01;
/// RFC 9114 §7.2.4 HTTP/3 SETTINGS frame type (`0x04`).
#[allow(dead_code)]
pub const H3_FRAME_SETTINGS: u64 = 0x04;

/// RFC 9204 §5 QPACK dynamic table capacity setting (`0x01`).
#[allow(dead_code)]
pub const H3_SETTING_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
/// RFC 9114 §7.2.4.1 HTTP/3 max field section size setting (`0x06`).
#[allow(dead_code)]
pub const H3_SETTING_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
/// RFC 9204 §5 QPACK blocked streams setting (`0x07`).
#[allow(dead_code)]
pub const H3_SETTING_QPACK_BLOCKED_STREAMS: u64 = 0x07;

const MAX_ACK_RANGES: usize = 256;
const MAX_H3_SETTINGS: usize = 64;

/// Returns the minimal RFC 9000 §16 wire byte length (`1`, `2`, `4`, or `8`) for `val`,
/// or `None` if `val > QUIC_VARINT_MAX`.
#[allow(dead_code)]
pub fn varint_encoded_len(val: u64) -> Option<usize> {
    if val <= 0x3F {
        Some(1)
    } else if val <= 0x3FFF {
        Some(2)
    } else if val <= 0x3FFF_FFFF {
        Some(4)
    } else if val <= QUIC_VARINT_MAX {
        Some(8)
    } else {
        None
    }
}

/// Encodes `val` as an RFC 9000 §16 variable-length integer into `out`.
///
/// Supports all four encodings (1B/6-bit, 2B/14-bit, 4B/30-bit, 8B/62-bit).
/// Returns `false` without mutating `out` if `val > QUIC_VARINT_MAX`.
#[allow(dead_code)]
pub fn encode_varint(val: u64, out: &mut Vec<u8>) -> bool {
    if val <= 0x3F {
        out.push(val as u8);
        true
    } else if val <= 0x3FFF {
        let encoded = (val as u16) | 0x4000;
        out.extend_from_slice(&encoded.to_be_bytes());
        true
    } else if val <= 0x3FFF_FFFF {
        let encoded = (val as u32) | 0x8000_0000;
        out.extend_from_slice(&encoded.to_be_bytes());
        true
    } else if val <= QUIC_VARINT_MAX {
        let encoded = val | 0xC000_0000_0000_0000;
        out.extend_from_slice(&encoded.to_be_bytes());
        true
    } else {
        false
    }
}

/// Decodes an RFC 9000 §16 variable-length integer from the start of `buf`,
/// returning `(value, bytes_consumed)`.
#[allow(dead_code)]
pub fn decode_varint(buf: &[u8]) -> Option<(u64, usize)> {
    let first = *buf.first()?;
    let prefix = first >> 6;
    let len = 1usize << prefix;
    if buf.len() < len {
        return None;
    }

    let mut val = (first & 0x3F) as u64;
    for &byte in &buf[1..len] {
        val = (val << 8) | (byte as u64);
    }
    Some((val, len))
}

/// RFC 9001 §5.2 derived Initial packet protection and header protection keys (AES-128-GCM).
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct QuicInitialKeys {
    pub client_key: [u8; 16],
    pub client_iv: [u8; 12],
    pub client_hp: [u8; 16],
    pub server_key: [u8; 16],
    pub server_iv: [u8; 12],
    pub server_hp: [u8; 16],
}

fn expand_label_fixed<const N: usize>(secret: &[u8; 32], label: &[u8]) -> [u8; N] {
    let expanded = hmac::hkdf_expand_label(secret, label, b"", N);
    let mut out = [0u8; N];
    out.copy_from_slice(&expanded[..N]);
    out
}

/// Derives RFC 9001 §5.2 QUIC v1 Initial client and server AEAD keys, IVs, and header-protection
/// keys from the client's Destination Connection ID (`dcid`) using RFC 5869 HKDF-SHA256.
#[allow(dead_code)]
pub fn derive_initial_secrets(dcid: &[u8]) -> QuicInitialKeys {
    let initial_secret = hmac::hkdf_extract(&QUIC_V1_INITIAL_SALT, dcid);
    let client_initial_secret: [u8; 32] = expand_label_fixed(&initial_secret, b"client in");
    let server_initial_secret: [u8; 32] = expand_label_fixed(&initial_secret, b"server in");

    QuicInitialKeys {
        client_key: expand_label_fixed(&client_initial_secret, b"quic key"),
        client_iv: expand_label_fixed(&client_initial_secret, b"quic iv"),
        client_hp: expand_label_fixed(&client_initial_secret, b"quic hp"),
        server_key: expand_label_fixed(&server_initial_secret, b"quic key"),
        server_iv: expand_label_fixed(&server_initial_secret, b"quic iv"),
        server_hp: expand_label_fixed(&server_initial_secret, b"quic hp"),
    }
}

/// RFC 9000 §17.2 length-framed QUIC v1 Long Header packet types.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum QuicLongPacketType {
    Initial = 0,
    ZeroRtt = 1,
    Handshake = 2,
}

impl QuicLongPacketType {
    fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::Initial),
            1 => Some(Self::ZeroRtt),
            2 => Some(Self::Handshake),
            _ => None,
        }
    }
}

/// RFC 9000 §17.2 unprotected QUIC v1 Long Header (`Initial`, `0-RTT`, or `Handshake`).
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct QuicLongHeader {
    pub packet_type: QuicLongPacketType,
    pub version: u32,
    pub dcid: Vec<u8>,
    pub scid: Vec<u8>,
    /// Initial packet token (must be empty for `ZeroRtt` and `Handshake`).
    pub token: Vec<u8>,
    /// Payload byte length following the Packet Number (`wire Length = pn_len + payload_len`).
    pub payload_len: u64,
    /// Unprotected truncated Packet Number.
    pub packet_number: u32,
    /// Packet Number width on the wire (`1..=4` bytes).
    pub packet_number_len: u8,
}

fn packet_number_fits(pn: u32, pn_len: u8) -> bool {
    match pn_len {
        1 => pn <= 0xFF,
        2 => pn <= 0xFFFF,
        3 => pn <= 0xFF_FFFF,
        4 => true,
        _ => false,
    }
}

fn push_packet_number(out: &mut Vec<u8>, pn: u32, pn_len: u8) {
    let bytes = pn.to_be_bytes();
    let start = 4usize - (pn_len as usize);
    out.extend_from_slice(&bytes[start..]);
}

fn read_packet_number(buf: &[u8], pn_len: usize) -> Option<u32> {
    if pn_len == 0 || pn_len > 4 || buf.len() < pn_len {
        return None;
    }
    let mut pn = 0u32;
    for &b in &buf[..pn_len] {
        pn = (pn << 8) | (b as u32);
    }
    Some(pn)
}

impl QuicLongHeader {
    /// Encodes this QUIC v1 Long Header into `out`.
    ///
    /// Returns `false` without leaving partial bytes in `out` if any field violates QUIC v1 bounds.
    #[allow(dead_code)]
    pub fn encode(&self, out: &mut Vec<u8>) -> bool {
        if self.version == 0
            || self.dcid.len() > QUIC_MAX_CID_LEN
            || self.scid.len() > QUIC_MAX_CID_LEN
            || !packet_number_fits(self.packet_number, self.packet_number_len)
        {
            return false;
        }
        if self.packet_type != QuicLongPacketType::Initial && !self.token.is_empty() {
            return false;
        }
        let Some(wire_len) = self.payload_len.checked_add(self.packet_number_len as u64) else {
            return false;
        };
        if wire_len > QUIC_VARINT_MAX {
            return false;
        }

        let start_len = out.len();
        let first_byte =
            0xC0 | ((self.packet_type as u8) << 4) | ((self.packet_number_len - 1) & 0x03);
        out.push(first_byte);
        out.extend_from_slice(&self.version.to_be_bytes());
        out.push(self.dcid.len() as u8);
        out.extend_from_slice(&self.dcid);
        out.push(self.scid.len() as u8);
        out.extend_from_slice(&self.scid);

        if self.packet_type == QuicLongPacketType::Initial {
            if !encode_varint(self.token.len() as u64, out) {
                out.truncate(start_len);
                return false;
            }
            out.extend_from_slice(&self.token);
        }

        if !encode_varint(wire_len, out) {
            out.truncate(start_len);
            return false;
        }
        push_packet_number(out, self.packet_number, self.packet_number_len);
        true
    }

    /// Decodes an unprotected QUIC v1 Long Header from `buf`, returning `(header, bytes_consumed)`.
    #[allow(dead_code)]
    pub fn decode(buf: &[u8]) -> Option<(Self, usize)> {
        if buf.len() < 7 {
            return None;
        }
        let first = buf[0];
        if (first & 0xC0) != 0xC0 {
            return None;
        }
        if (first & 0x0C) != 0 {
            return None;
        }
        let packet_type = QuicLongPacketType::from_bits((first >> 4) & 0x03)?;
        let pn_len = ((first & 0x03) + 1) as usize;
        let version = u32::from_be_bytes([buf[1], buf[2], buf[3], buf[4]]);
        if version == 0 {
            return None;
        }

        let mut pos = 5usize;
        let dcid_len = *buf.get(pos)? as usize;
        pos += 1;
        if dcid_len > QUIC_MAX_CID_LEN || pos.checked_add(dcid_len)? > buf.len() {
            return None;
        }
        let dcid = buf[pos..pos + dcid_len].to_vec();
        pos += dcid_len;

        let scid_len = *buf.get(pos)? as usize;
        pos += 1;
        if scid_len > QUIC_MAX_CID_LEN || pos.checked_add(scid_len)? > buf.len() {
            return None;
        }
        let scid = buf[pos..pos + scid_len].to_vec();
        pos += scid_len;

        let token = if packet_type == QuicLongPacketType::Initial {
            let (tok_len_u64, used) = decode_varint(&buf[pos..])?;
            pos += used;
            let tok_len = usize::try_from(tok_len_u64).ok()?;
            let tok_end = pos.checked_add(tok_len)?;
            if tok_end > buf.len() {
                return None;
            }
            let tok = buf[pos..tok_end].to_vec();
            pos = tok_end;
            tok
        } else {
            Vec::new()
        };

        let (wire_len, used) = decode_varint(&buf[pos..])?;
        pos += used;
        let payload_len = wire_len.checked_sub(pn_len as u64)?;
        let pn_end = pos.checked_add(pn_len)?;
        if pn_end > buf.len() {
            return None;
        }
        let packet_number = read_packet_number(&buf[pos..pn_end], pn_len)?;
        pos = pn_end;

        Some((
            Self {
                packet_type,
                version,
                dcid,
                scid,
                token,
                payload_len,
                packet_number,
                packet_number_len: pn_len as u8,
            },
            pos,
        ))
    }
}

/// RFC 9000 §17.3.1 unprotected QUIC v1 Short Header (1-RTT packet).
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct QuicShortHeader {
    pub spin_bit: bool,
    pub key_phase: bool,
    pub dcid: Vec<u8>,
    pub packet_number: u32,
    pub packet_number_len: u8,
}

impl QuicShortHeader {
    /// Encodes this 1-RTT Short Header into `out`.
    #[allow(dead_code)]
    pub fn encode(&self, out: &mut Vec<u8>) -> bool {
        if self.dcid.len() > QUIC_MAX_CID_LEN
            || !packet_number_fits(self.packet_number, self.packet_number_len)
        {
            return false;
        }
        let mut first = 0x40u8 | ((self.packet_number_len - 1) & 0x03);
        if self.spin_bit {
            first |= 0x20;
        }
        if self.key_phase {
            first |= 0x04;
        }
        out.push(first);
        out.extend_from_slice(&self.dcid);
        push_packet_number(out, self.packet_number, self.packet_number_len);
        true
    }

    /// Decodes an unprotected 1-RTT Short Header from `buf` given the connection's `dcid_len`,
    /// returning `(header, bytes_consumed)`.
    #[allow(dead_code)]
    pub fn decode(buf: &[u8], dcid_len: usize) -> Option<(Self, usize)> {
        if dcid_len > QUIC_MAX_CID_LEN || buf.is_empty() {
            return None;
        }
        let first = buf[0];
        if (first & 0xC0) != 0x40 || (first & 0x18) != 0 {
            return None;
        }
        let spin_bit = (first & 0x20) != 0;
        let key_phase = (first & 0x04) != 0;
        let pn_len = ((first & 0x03) + 1) as usize;
        let total_len = 1usize.checked_add(dcid_len)?.checked_add(pn_len)?;
        if buf.len() < total_len {
            return None;
        }
        let dcid = buf[1..1 + dcid_len].to_vec();
        let packet_number = read_packet_number(&buf[1 + dcid_len..total_len], pn_len)?;
        Some((
            Self {
                spin_bit,
                key_phase,
                dcid,
                packet_number,
                packet_number_len: pn_len as u8,
            },
            total_len,
        ))
    }
}

/// RFC 9000 §19 QUIC v1 transport frames.
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum QuicFrame {
    /// PADDING (`0x00`).
    Padding,
    /// PING (`0x01`).
    Ping,
    /// ACK (`0x02`, and `0x03` ACK_ECN accepted on decode).
    /// Each item in `ack_ranges` is `(gap, ack_range_length)`.
    Ack {
        largest_acknowledged: u64,
        ack_delay: u64,
        first_ack_range: u64,
        ack_ranges: Vec<(u64, u64)>,
    },
    /// CRYPTO (`0x06`).
    Crypto { offset: u64, data: Vec<u8> },
    /// STREAM (`0x08..=0x0F`).
    Stream {
        stream_id: u64,
        offset: u64,
        fin: bool,
        data: Vec<u8>,
    },
    /// CONNECTION_CLOSE (`0x1C` transport error, `0x1D` application error).
    ConnectionClose {
        is_application: bool,
        error_code: u64,
        frame_type: u64,
        reason: Vec<u8>,
    },
}

impl QuicFrame {
    /// Encodes this QUIC frame into `out`.
    #[allow(dead_code)]
    pub fn encode(&self, out: &mut Vec<u8>) -> bool {
        let start_len = out.len();
        let ok = match self {
            QuicFrame::Padding => {
                out.push(0x00);
                true
            }
            QuicFrame::Ping => {
                out.push(0x01);
                true
            }
            QuicFrame::Ack {
                largest_acknowledged,
                ack_delay,
                first_ack_range,
                ack_ranges,
            } => {
                let mut ok = encode_varint(QUIC_FRAME_ACK, out)
                    && encode_varint(*largest_acknowledged, out)
                    && encode_varint(*ack_delay, out)
                    && encode_varint(ack_ranges.len() as u64, out)
                    && encode_varint(*first_ack_range, out);
                if ok {
                    for &(gap, range_len) in ack_ranges {
                        if !encode_varint(gap, out) || !encode_varint(range_len, out) {
                            ok = false;
                            break;
                        }
                    }
                }
                ok
            }
            QuicFrame::Crypto { offset, data } => {
                let ok = encode_varint(QUIC_FRAME_CRYPTO, out)
                    && encode_varint(*offset, out)
                    && encode_varint(data.len() as u64, out);
                if ok {
                    out.extend_from_slice(data);
                }
                ok
            }
            QuicFrame::Stream {
                stream_id,
                offset,
                fin,
                data,
            } => {
                let mut frame_type = QUIC_FRAME_STREAM_BASE | 0x02; // Always include LEN for framing.
                if *offset > 0 {
                    frame_type |= 0x04;
                }
                if *fin {
                    frame_type |= 0x01;
                }
                let mut ok = encode_varint(frame_type, out) && encode_varint(*stream_id, out);
                if ok && *offset > 0 {
                    ok = encode_varint(*offset, out);
                }
                if ok {
                    ok = encode_varint(data.len() as u64, out);
                }
                if ok {
                    out.extend_from_slice(data);
                }
                ok
            }
            QuicFrame::ConnectionClose {
                is_application,
                error_code,
                frame_type,
                reason,
            } => {
                let wire_type = if *is_application {
                    QUIC_FRAME_CONNECTION_CLOSE_APP
                } else {
                    QUIC_FRAME_CONNECTION_CLOSE_TRANSPORT
                };
                let mut ok = encode_varint(wire_type, out) && encode_varint(*error_code, out);
                if ok && !*is_application {
                    ok = encode_varint(*frame_type, out);
                }
                if ok {
                    ok = encode_varint(reason.len() as u64, out);
                }
                if ok {
                    out.extend_from_slice(reason);
                }
                ok
            }
        };

        if !ok {
            out.truncate(start_len);
        }
        ok
    }

    /// Decodes one QUIC frame from the start of `buf`, returning `(frame, bytes_consumed)`.
    #[allow(dead_code)]
    pub fn decode(buf: &[u8]) -> Option<(Self, usize)> {
        let (frame_type, mut pos) = decode_varint(buf)?;
        match frame_type {
            QUIC_FRAME_PADDING => Some((QuicFrame::Padding, pos)),
            QUIC_FRAME_PING => Some((QuicFrame::Ping, pos)),
            QUIC_FRAME_ACK | QUIC_FRAME_ACK_ECN => {
                let (largest_acknowledged, u1) = decode_varint(&buf[pos..])?;
                pos += u1;
                let (ack_delay, u2) = decode_varint(&buf[pos..])?;
                pos += u2;
                let (range_count_u64, u3) = decode_varint(&buf[pos..])?;
                pos += u3;
                let range_count = usize::try_from(range_count_u64).ok()?;
                if range_count > MAX_ACK_RANGES || range_count.checked_mul(2)? > buf.len() - pos {
                    return None;
                }
                let (first_ack_range, u4) = decode_varint(&buf[pos..])?;
                pos += u4;

                let mut ack_ranges = Vec::with_capacity(range_count);
                for _ in 0..range_count {
                    let (gap, ug) = decode_varint(&buf[pos..])?;
                    pos += ug;
                    let (range_len, ur) = decode_varint(&buf[pos..])?;
                    pos += ur;
                    ack_ranges.push((gap, range_len));
                }
                if frame_type == QUIC_FRAME_ACK_ECN {
                    for _ in 0..3 {
                        let (_, ue) = decode_varint(&buf[pos..])?;
                        pos += ue;
                    }
                }
                Some((
                    QuicFrame::Ack {
                        largest_acknowledged,
                        ack_delay,
                        first_ack_range,
                        ack_ranges,
                    },
                    pos,
                ))
            }
            QUIC_FRAME_CRYPTO => {
                let (offset, u1) = decode_varint(&buf[pos..])?;
                pos += u1;
                let (len_u64, u2) = decode_varint(&buf[pos..])?;
                pos += u2;
                let len = usize::try_from(len_u64).ok()?;
                let end = pos.checked_add(len)?;
                if end > buf.len() {
                    return None;
                }
                let data = buf[pos..end].to_vec();
                Some((QuicFrame::Crypto { offset, data }, end))
            }
            0x08..=0x0F => {
                let has_off = (frame_type & 0x04) != 0;
                let has_len = (frame_type & 0x02) != 0;
                let fin = (frame_type & 0x01) != 0;

                let (stream_id, u1) = decode_varint(&buf[pos..])?;
                pos += u1;
                let offset = if has_off {
                    let (off, uo) = decode_varint(&buf[pos..])?;
                    pos += uo;
                    off
                } else {
                    0
                };
                let data_len = if has_len {
                    let (len_u64, ul) = decode_varint(&buf[pos..])?;
                    pos += ul;
                    usize::try_from(len_u64).ok()?
                } else {
                    buf.len() - pos
                };
                let end = pos.checked_add(data_len)?;
                if end > buf.len() {
                    return None;
                }
                let data = buf[pos..end].to_vec();
                Some((
                    QuicFrame::Stream {
                        stream_id,
                        offset,
                        fin,
                        data,
                    },
                    end,
                ))
            }
            QUIC_FRAME_CONNECTION_CLOSE_TRANSPORT | QUIC_FRAME_CONNECTION_CLOSE_APP => {
                let is_application = frame_type == QUIC_FRAME_CONNECTION_CLOSE_APP;
                let (error_code, u1) = decode_varint(&buf[pos..])?;
                pos += u1;
                let trigger_frame_type = if is_application {
                    0
                } else {
                    let (ft, uft) = decode_varint(&buf[pos..])?;
                    pos += uft;
                    ft
                };
                let (reason_len_u64, ur) = decode_varint(&buf[pos..])?;
                pos += ur;
                let reason_len = usize::try_from(reason_len_u64).ok()?;
                let end = pos.checked_add(reason_len)?;
                if end > buf.len() {
                    return None;
                }
                let reason = buf[pos..end].to_vec();
                Some((
                    QuicFrame::ConnectionClose {
                        is_application,
                        error_code,
                        frame_type: trigger_frame_type,
                        reason,
                    },
                    end,
                ))
            }
            _ => None,
        }
    }
}

/// Encodes a [`QuicFrame`] into `out`.
#[allow(dead_code)]
pub fn encode_quic_frame(frame: &QuicFrame, out: &mut Vec<u8>) -> bool {
    frame.encode(out)
}

/// Decodes a single [`QuicFrame`] from the start of `buf`.
#[allow(dead_code)]
pub fn decode_quic_frame(buf: &[u8]) -> Option<(QuicFrame, usize)> {
    QuicFrame::decode(buf)
}

/// Decodes all consecutive QUIC frames packed in a decrypted packet payload.
#[allow(dead_code)]
pub fn decode_quic_frames(buf: &[u8]) -> Option<Vec<QuicFrame>> {
    let mut frames = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let (frame, used) = QuicFrame::decode(&buf[pos..])?;
        if used == 0 {
            return None;
        }
        frames.push(frame);
        pos += used;
    }
    Some(frames)
}

/// RFC 9114 §7 HTTP/3 wire frames (`DATA`, `HEADERS`, `SETTINGS`, and extension frames).
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum H3Frame {
    /// `DATA` frame (`0x00`): HTTP message payload bytes.
    Data(Vec<u8>),
    /// `HEADERS` frame (`0x01`): QPACK-encoded HTTP header field section.
    Headers(Vec<u8>),
    /// `SETTINGS` frame (`0x04`): sequence of `(identifier, value)` varint pairs.
    Settings(Vec<(u64, u64)>),
    /// Unrecognized extension or GREASE HTTP/3 frame preserved intact.
    Unknown { frame_type: u64, payload: Vec<u8> },
}

fn is_forbidden_h2_setting(id: u64) -> bool {
    matches!(id, 0x00 | 0x02 | 0x03 | 0x04 | 0x05)
}

impl H3Frame {
    /// Encodes this RFC 9114 HTTP/3 frame (`Type || Length || Payload`) into `out`.
    #[allow(dead_code)]
    pub fn encode(&self, out: &mut Vec<u8>) -> bool {
        let start_len = out.len();
        let ok = match self {
            H3Frame::Data(payload) => {
                let ok = encode_varint(H3_FRAME_DATA, out)
                    && encode_varint(payload.len() as u64, out);
                if ok {
                    out.extend_from_slice(payload);
                }
                ok
            }
            H3Frame::Headers(field_section) => {
                let ok = encode_varint(H3_FRAME_HEADERS, out)
                    && encode_varint(field_section.len() as u64, out);
                if ok {
                    out.extend_from_slice(field_section);
                }
                ok
            }
            H3Frame::Settings(pairs) => {
                if pairs.len() > MAX_H3_SETTINGS {
                    return false;
                }
                for (idx, &(id, _)) in pairs.iter().enumerate() {
                    if is_forbidden_h2_setting(id)
                        || pairs[..idx].iter().any(|&(prev_id, _)| prev_id == id)
                    {
                        return false;
                    }
                }
                let mut payload = Vec::new();
                for &(id, val) in pairs {
                    if !encode_varint(id, &mut payload) || !encode_varint(val, &mut payload) {
                        return false;
                    }
                }
                let ok = encode_varint(H3_FRAME_SETTINGS, out)
                    && encode_varint(payload.len() as u64, out);
                if ok {
                    out.extend_from_slice(&payload);
                }
                ok
            }
            H3Frame::Unknown {
                frame_type,
                payload,
            } => {
                let ok = encode_varint(*frame_type, out)
                    && encode_varint(payload.len() as u64, out);
                if ok {
                    out.extend_from_slice(payload);
                }
                ok
            }
        };

        if !ok {
            out.truncate(start_len);
        }
        ok
    }

    /// Decodes a single RFC 9114 HTTP/3 frame from `buf`, returning `(frame, bytes_consumed)`.
    #[allow(dead_code)]
    pub fn decode(buf: &[u8]) -> Option<(Self, usize)> {
        let (frame_type, u1) = decode_varint(buf)?;
        let (len_u64, u2) = decode_varint(&buf[u1..])?;
        let payload_start = u1.checked_add(u2)?;
        let payload_len = usize::try_from(len_u64).ok()?;
        let payload_end = payload_start.checked_add(payload_len)?;
        if payload_end > buf.len() {
            return None;
        }
        let payload = &buf[payload_start..payload_end];

        let frame = match frame_type {
            H3_FRAME_DATA => H3Frame::Data(payload.to_vec()),
            H3_FRAME_HEADERS => H3Frame::Headers(payload.to_vec()),
            H3_FRAME_SETTINGS => {
                let mut pairs: Vec<(u64, u64)> = Vec::new();
                let mut pos = 0usize;
                while pos < payload.len() {
                    if pairs.len() >= MAX_H3_SETTINGS {
                        return None;
                    }
                    let (id, ui) = decode_varint(&payload[pos..])?;
                    pos += ui;
                    let (val, uv) = decode_varint(&payload[pos..])?;
                    pos += uv;
                    if is_forbidden_h2_setting(id)
                        || pairs.iter().any(|&(prev_id, _)| prev_id == id)
                    {
                        return None;
                    }
                    pairs.push((id, val));
                }
                H3Frame::Settings(pairs)
            }
            other => H3Frame::Unknown {
                frame_type: other,
                payload: payload.to_vec(),
            },
        };

        Some((frame, payload_end))
    }
}

/// Encodes an [`H3Frame`] into `out`.
#[allow(dead_code)]
pub fn encode_h3_frame(frame: &H3Frame, out: &mut Vec<u8>) -> bool {
    frame.encode(out)
}

/// Decodes a single [`H3Frame`] from `buf`.
#[allow(dead_code)]
pub fn decode_h3_frame(buf: &[u8]) -> Option<(H3Frame, usize)> {
    H3Frame::decode(buf)
}

/// Decodes all consecutive HTTP/3 frames from a QUIC stream payload.
#[allow(dead_code)]
pub fn decode_h3_frames(buf: &[u8]) -> Option<Vec<H3Frame>> {
    let mut frames = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let (frame, used) = H3Frame::decode(&buf[pos..])?;
        if used == 0 {
            return None;
        }
        frames.push(frame);
        pos += used;
    }
    Some(frames)
}

/// Self-test verifying exact RFC 9000 Appendix A.1 varint vectors, exact RFC 9001 Appendix A.1
/// QUIC v1 Initial key derivation, Long/Short header codecs, QUIC transport frames, and
/// RFC 9114 HTTP/3 `SETTINGS` + `HEADERS` + `DATA` framing.
#[allow(dead_code)]
pub fn quic_selftest() -> bool {
    // 1. RFC 9000 Appendix A.1 exact variable-length integer vectors.
    let vectors: [(u64, &[u8]); 4] = [
        (37, &[0x25]),
        (15_293, &[0x7b, 0xbd]),
        (494_878_333, &[0x9d, 0x7f, 0x3e, 0x7d]),
        (
            151_288_809_941_952_652,
            &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c],
        ),
    ];
    for &(val, expected_wire) in &vectors {
        let mut wire = Vec::new();
        if !encode_varint(val, &mut wire) || wire.as_slice() != expected_wire {
            return false;
        }
        if decode_varint(&wire) != Some((val, expected_wire.len())) {
            return false;
        }
        if varint_encoded_len(val) != Some(expected_wire.len()) {
            return false;
        }
    }
    // Non-minimal 2-byte encoding of 37 (RFC 9000 Appendix A.1) and boundary checks.
    if decode_varint(&[0x40, 0x25]) != Some((37, 2)) {
        return false;
    }
    for &boundary in &[0u64, 63, 64, 16_383, 16_384, 1_073_741_823, 1_073_741_824, QUIC_VARINT_MAX] {
        let mut buf = Vec::new();
        if !encode_varint(boundary, &mut buf) || decode_varint(&buf) != Some((boundary, buf.len())) {
            return false;
        }
    }
    let mut overflow_buf = Vec::new();
    if encode_varint(QUIC_VARINT_MAX + 1, &mut overflow_buf)
        || !overflow_buf.is_empty()
        || decode_varint(&[]).is_some()
        || decode_varint(&[0x80, 0x01]).is_some()
    {
        return false;
    }

    // 2. RFC 9001 Appendix A.1 exact QUIC v1 Initial secret & key derivation test vector.
    let dcid = [0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08];
    let keys = derive_initial_secrets(&dcid);
    let exp_client_key: [u8; 16] = [
        0x1f, 0x36, 0x96, 0x13, 0xdd, 0x76, 0xd5, 0x46,
        0x77, 0x30, 0xef, 0xcb, 0xe3, 0xb1, 0xa2, 0x2d,
    ];
    let exp_client_iv: [u8; 12] = [
        0xfa, 0x04, 0x4b, 0x2f, 0x42, 0xa3, 0xfd, 0x3b,
        0x46, 0xfb, 0x25, 0x5c,
    ];
    let exp_client_hp: [u8; 16] = [
        0x9f, 0x50, 0x44, 0x9e, 0x04, 0xa0, 0xe8, 0x10,
        0x28, 0x3a, 0x1e, 0x99, 0x33, 0xad, 0xed, 0xd2,
    ];
    let exp_server_key: [u8; 16] = [
        0xcf, 0x3a, 0x53, 0x31, 0x65, 0x3c, 0x36, 0x4c,
        0x88, 0xf0, 0xf3, 0x79, 0xb6, 0x06, 0x7e, 0x37,
    ];
    let exp_server_iv: [u8; 12] = [
        0x0a, 0xc1, 0x49, 0x3c, 0xa1, 0x90, 0x58, 0x53,
        0xb0, 0xbb, 0xa0, 0x3e,
    ];
    let exp_server_hp: [u8; 16] = [
        0xc2, 0x06, 0xb8, 0xd9, 0xb9, 0xf0, 0xf3, 0x76,
        0x44, 0x43, 0x0b, 0x49, 0x0e, 0xea, 0xa3, 0x14,
    ];
    if !hmac::ct_eq(&keys.client_key, &exp_client_key)
        || !hmac::ct_eq(&keys.client_iv, &exp_client_iv)
        || !hmac::ct_eq(&keys.client_hp, &exp_client_hp)
        || !hmac::ct_eq(&keys.server_key, &exp_server_key)
        || !hmac::ct_eq(&keys.server_iv, &exp_server_iv)
        || !hmac::ct_eq(&keys.server_hp, &exp_server_hp)
    {
        return false;
    }

    // 3. QUIC v1 Long Header (Initial + Handshake) and Short Header (1-RTT) round-trips.
    let frames = alloc::vec![
        QuicFrame::Ping,
        QuicFrame::Ack {
            largest_acknowledged: 42,
            ack_delay: 15,
            first_ack_range: 4,
            ack_ranges: alloc::vec![(1, 3), (0, 2)],
        },
        QuicFrame::Crypto {
            offset: 0,
            data: b"WMOS-ClientHello-TLS13".to_vec(),
        },
        QuicFrame::Stream {
            stream_id: 4,
            offset: 128,
            fin: true,
            data: b"quic-v1-stream-payload".to_vec(),
        },
        QuicFrame::ConnectionClose {
            is_application: false,
            error_code: 0x00,
            frame_type: QUIC_FRAME_PING,
            reason: b"normal shutdown".to_vec(),
        },
    ];
    let mut frame_payload = Vec::new();
    for frame in &frames {
        if !encode_quic_frame(frame, &mut frame_payload) {
            return false;
        }
    }
    let Some(decoded_frames) = decode_quic_frames(&frame_payload) else {
        return false;
    };
    if decoded_frames != frames {
        return false;
    }

    let initial_hdr = QuicLongHeader {
        packet_type: QuicLongPacketType::Initial,
        version: QUIC_VERSION_1,
        dcid: dcid.to_vec(),
        scid: alloc::vec![0x11, 0x22, 0x33, 0x44],
        token: alloc::vec![0xaa, 0xbb, 0xcc],
        payload_len: frame_payload.len() as u64,
        packet_number: 2,
        packet_number_len: 2,
    };
    let mut pkt_wire = Vec::new();
    if !initial_hdr.encode(&mut pkt_wire) {
        return false;
    }
    pkt_wire.extend_from_slice(&frame_payload);
    let Some((dec_initial, hdr_used)) = QuicLongHeader::decode(&pkt_wire) else {
        return false;
    };
    if dec_initial != initial_hdr
        || pkt_wire.len() - hdr_used != frame_payload.len()
        || decode_quic_frames(&pkt_wire[hdr_used..]) != Some(frames)
    {
        return false;
    }

    let hs_hdr = QuicLongHeader {
        packet_type: QuicLongPacketType::Handshake,
        version: QUIC_VERSION_1,
        dcid: alloc::vec![0x01, 0x02, 0x03, 0x04],
        scid: alloc::vec![0x05, 0x06],
        token: Vec::new(),
        payload_len: 32,
        packet_number: 0x01_0203,
        packet_number_len: 3,
    };
    let mut hs_wire = Vec::new();
    if !hs_hdr.encode(&mut hs_wire) || QuicLongHeader::decode(&hs_wire) != Some((hs_hdr, hs_wire.len())) {
        return false;
    }

    let short_hdr = QuicShortHeader {
        spin_bit: true,
        key_phase: true,
        dcid: dcid.to_vec(),
        packet_number: 0x1234_5678,
        packet_number_len: 4,
    };
    let mut short_wire = Vec::new();
    if !short_hdr.encode(&mut short_wire)
        || QuicShortHeader::decode(&short_wire, dcid.len()) != Some((short_hdr, short_wire.len()))
    {
        return false;
    }

    // 4. RFC 9114 HTTP/3 SETTINGS + HEADERS + DATA frames carried inside a QUIC STREAM frame.
    let h3_seq = alloc::vec![
        H3Frame::Settings(alloc::vec![
            (H3_SETTING_QPACK_MAX_TABLE_CAPACITY, 0),
            (H3_SETTING_MAX_FIELD_SECTION_SIZE, 16_384),
            (H3_SETTING_QPACK_BLOCKED_STREAMS, 0),
        ]),
        H3Frame::Headers(alloc::vec![0x00, 0x00, 0xd1, 0xd7, 0x50, 0x09, b'w', b'm', b'o', b's', b'.', b't', b'e', b's', b't']),
        H3Frame::Data(b"hello http/3 over quic v1".to_vec()),
    ];
    let mut h3_stream_bytes = Vec::new();
    for f in &h3_seq {
        if !encode_h3_frame(f, &mut h3_stream_bytes) {
            return false;
        }
    }
    let stream_frame = QuicFrame::Stream {
        stream_id: 0,
        offset: 0,
        fin: true,
        data: h3_stream_bytes,
    };
    let mut stream_wire = Vec::new();
    if !encode_quic_frame(&stream_frame, &mut stream_wire) {
        return false;
    }
    let Some((QuicFrame::Stream { stream_id: 0, offset: 0, fin: true, data: decoded_h3_bytes }, used)) =
        decode_quic_frame(&stream_wire)
    else {
        return false;
    };
    if used != stream_wire.len() || decode_h3_frames(&decoded_h3_bytes) != Some(h3_seq) {
        return false;
    }

    // Reject HTTP/2 reserved setting identifiers in HTTP/3 SETTINGS frames (RFC 9114 §7.2.4.1).
    let mut bad_settings = Vec::new();
    if encode_h3_frame(&H3Frame::Settings(alloc::vec![(0x02, 1)]), &mut bad_settings) {
        return false;
    }

    true
}
