//! RFC 7540 HTTP/2 binary framing, RFC 7541 HPACK static codec, multiplexed stream state machine,
//! and system HTTP/HTTPS CONNECT proxy configuration.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::sync::{TicketSpinLock, LOCK_LEVEL_SUBSYSTEM};

/// RFC 7540 §3.5 HTTP/2 client connection preface (24 bytes).
#[allow(dead_code)]
pub const CLIENT_PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";
/// Fixed HTTP/2 frame header length in bytes.
#[allow(dead_code)]
pub const FRAME_HEADER_LEN: usize = 9;

/// HTTP/2 frame type: DATA (`0x0`).
#[allow(dead_code)]
pub const FRAME_DATA: u8 = 0x0;
/// HTTP/2 frame type: HEADERS (`0x1`).
#[allow(dead_code)]
pub const FRAME_HEADERS: u8 = 0x1;
/// HTTP/2 frame type: PRIORITY (`0x2`).
#[allow(dead_code)]
pub const FRAME_PRIORITY: u8 = 0x2;
/// HTTP/2 frame type: RST_STREAM (`0x3`).
#[allow(dead_code)]
pub const FRAME_RST_STREAM: u8 = 0x3;
/// HTTP/2 frame type: SETTINGS (`0x4`).
#[allow(dead_code)]
pub const FRAME_SETTINGS: u8 = 0x4;
/// HTTP/2 frame type: PUSH_PROMISE (`0x5`).
#[allow(dead_code)]
pub const FRAME_PUSH_PROMISE: u8 = 0x5;
/// HTTP/2 frame type: PING (`0x6`).
#[allow(dead_code)]
pub const FRAME_PING: u8 = 0x6;
/// HTTP/2 frame type: GOAWAY (`0x7`).
#[allow(dead_code)]
pub const FRAME_GOAWAY: u8 = 0x7;
/// HTTP/2 frame type: WINDOW_UPDATE (`0x8`).
#[allow(dead_code)]
pub const FRAME_WINDOW_UPDATE: u8 = 0x8;
/// HTTP/2 frame type: CONTINUATION (`0x9`).
#[allow(dead_code)]
pub const FRAME_CONTINUATION: u8 = 0x9;

/// HTTP/2 flag: END_STREAM (`0x1`) on DATA/HEADERS.
#[allow(dead_code)]
pub const FLAG_END_STREAM: u8 = 0x1;
/// HTTP/2 flag: ACK (`0x1`) on SETTINGS/PING.
#[allow(dead_code)]
pub const FLAG_ACK: u8 = 0x1;
/// HTTP/2 flag: END_HEADERS (`0x4`) on HEADERS/PUSH_PROMISE/CONTINUATION.
#[allow(dead_code)]
pub const FLAG_END_HEADERS: u8 = 0x4;
/// HTTP/2 flag: PADDED (`0x8`) on DATA/HEADERS.
#[allow(dead_code)]
pub const FLAG_PADDED: u8 = 0x8;
/// HTTP/2 flag: PRIORITY (`0x20`) on HEADERS.
#[allow(dead_code)]
pub const FLAG_PRIORITY: u8 = 0x20;

/// HTTP/2 SETTINGS identifier: HEADER_TABLE_SIZE.
#[allow(dead_code)]
pub const SETTINGS_HEADER_TABLE_SIZE: u16 = 0x1;
/// HTTP/2 SETTINGS identifier: ENABLE_PUSH.
#[allow(dead_code)]
pub const SETTINGS_ENABLE_PUSH: u16 = 0x2;
/// HTTP/2 SETTINGS identifier: MAX_CONCURRENT_STREAMS.
#[allow(dead_code)]
pub const SETTINGS_MAX_CONCURRENT_STREAMS: u16 = 0x3;
/// HTTP/2 SETTINGS identifier: INITIAL_WINDOW_SIZE.
#[allow(dead_code)]
pub const SETTINGS_INITIAL_WINDOW_SIZE: u16 = 0x4;
/// HTTP/2 SETTINGS identifier: MAX_FRAME_SIZE.
#[allow(dead_code)]
pub const SETTINGS_MAX_FRAME_SIZE: u16 = 0x5;
/// HTTP/2 SETTINGS identifier: MAX_HEADER_LIST_SIZE.
#[allow(dead_code)]
pub const SETTINGS_MAX_HEADER_LIST_SIZE: u16 = 0x6;

/// HTTP/2 error code: NO_ERROR.
#[allow(dead_code)]
pub const ERR_NO_ERROR: u32 = 0x0;
/// HTTP/2 error code: PROTOCOL_ERROR.
#[allow(dead_code)]
pub const ERR_PROTOCOL_ERROR: u32 = 0x1;
/// HTTP/2 error code: INTERNAL_ERROR.
#[allow(dead_code)]
pub const ERR_INTERNAL_ERROR: u32 = 0x2;
/// HTTP/2 error code: FLOW_CONTROL_ERROR.
#[allow(dead_code)]
pub const ERR_FLOW_CONTROL_ERROR: u32 = 0x3;

/// RFC 7541 Appendix A complete static header table (1-based indices `1..=61`).
const HPACK_STATIC_TABLE: [(&str, &str); 61] = [
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// Decoded RFC 7540 HTTP/2 binary frame.
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct H2Frame {
    pub frame_type: u8,
    pub flags: u8,
    pub stream_id: u32,
    pub payload: Vec<u8>,
}

/// Encodes an [`H2Frame`] into wire format (`9-byte header || payload`).
#[allow(dead_code)]
pub fn encode_frame(frame: &H2Frame) -> Vec<u8> {
    let len = frame.payload.len() & 0x00FF_FFFF;
    let sid = frame.stream_id & 0x7FFF_FFFF;
    let mut out = Vec::with_capacity(FRAME_HEADER_LEN + frame.payload.len());
    out.push(((len >> 16) & 0xFF) as u8);
    out.push(((len >> 8) & 0xFF) as u8);
    out.push((len & 0xFF) as u8);
    out.push(frame.frame_type);
    out.push(frame.flags);
    out.extend_from_slice(&sid.to_be_bytes());
    out.extend_from_slice(&frame.payload);
    out
}

/// Decodes a single [`H2Frame`] from the start of `buf`, returning `(frame, bytes_consumed)`.
#[allow(dead_code)]
pub fn decode_frame(buf: &[u8]) -> Option<(H2Frame, usize)> {
    if buf.len() < FRAME_HEADER_LEN {
        return None;
    }
    let payload_len = ((buf[0] as usize) << 16) | ((buf[1] as usize) << 8) | (buf[2] as usize);
    let total_len = FRAME_HEADER_LEN.checked_add(payload_len)?;
    if buf.len() < total_len {
        return None;
    }
    let frame_type = buf[3];
    let flags = buf[4];
    let stream_id = u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]) & 0x7FFF_FFFF;
    let payload = buf[FRAME_HEADER_LEN..total_len].to_vec();
    Some((
        H2Frame {
            frame_type,
            flags,
            stream_id,
            payload,
        },
        total_len,
    ))
}

/// Builds an HTTP/2 SETTINGS frame (stream 0).
#[allow(dead_code)]
pub fn build_settings_frame(settings: &[(u16, u32)], ack: bool) -> H2Frame {
    let mut payload = Vec::with_capacity(if ack { 0 } else { settings.len() * 6 });
    if !ack {
        for &(id, val) in settings {
            payload.extend_from_slice(&id.to_be_bytes());
            payload.extend_from_slice(&val.to_be_bytes());
        }
    }
    H2Frame {
        frame_type: FRAME_SETTINGS,
        flags: if ack { FLAG_ACK } else { 0 },
        stream_id: 0,
        payload,
    }
}

/// Builds an HTTP/2 PING frame (stream 0, 8-byte opaque payload).
#[allow(dead_code)]
pub fn build_ping_frame(opaque_data: [u8; 8], ack: bool) -> H2Frame {
    H2Frame {
        frame_type: FRAME_PING,
        flags: if ack { FLAG_ACK } else { 0 },
        stream_id: 0,
        payload: opaque_data.to_vec(),
    }
}

/// Builds an HTTP/2 WINDOW_UPDATE frame for connection (`stream_id == 0`) or a stream.
#[allow(dead_code)]
pub fn build_window_update_frame(stream_id: u32, increment: u32) -> H2Frame {
    let inc = increment & 0x7FFF_FFFF;
    H2Frame {
        frame_type: FRAME_WINDOW_UPDATE,
        flags: 0,
        stream_id: stream_id & 0x7FFF_FFFF,
        payload: inc.to_be_bytes().to_vec(),
    }
}

/// Builds an HTTP/2 RST_STREAM frame.
#[allow(dead_code)]
pub fn build_rst_stream_frame(stream_id: u32, error_code: u32) -> H2Frame {
    H2Frame {
        frame_type: FRAME_RST_STREAM,
        flags: 0,
        stream_id: stream_id & 0x7FFF_FFFF,
        payload: error_code.to_be_bytes().to_vec(),
    }
}

/// Builds an HTTP/2 GOAWAY frame (stream 0).
#[allow(dead_code)]
pub fn build_goaway_frame(last_stream_id: u32, error_code: u32, debug: &[u8]) -> H2Frame {
    let mut payload = Vec::with_capacity(8 + debug.len());
    payload.extend_from_slice(&(last_stream_id & 0x7FFF_FFFF).to_be_bytes());
    payload.extend_from_slice(&error_code.to_be_bytes());
    payload.extend_from_slice(debug);
    H2Frame {
        frame_type: FRAME_GOAWAY,
        flags: 0,
        stream_id: 0,
        payload,
    }
}

/// Looks up a 1-based entry (`1..=61`) in the RFC 7541 HPACK static table.
#[allow(dead_code)]
pub fn hpack_static_entry(index: usize) -> Option<(&'static str, &'static str)> {
    if index == 0 || index > HPACK_STATIC_TABLE.len() {
        return None;
    }
    Some(HPACK_STATIC_TABLE[index - 1])
}

/// Encodes an RFC 7541 §5.1 prefix integer into `out`.
#[allow(dead_code)]
pub fn hpack_encode_int(out: &mut Vec<u8>, prefix_bits: u8, prefix_flags: u8, value: usize) {
    let bits = prefix_bits.clamp(1, 8);
    let max_prefix = (1usize << bits) - 1;
    if value < max_prefix {
        out.push(prefix_flags | (value as u8));
        return;
    }
    out.push(prefix_flags | (max_prefix as u8));
    let mut rem = value - max_prefix;
    while rem >= 128 {
        out.push(((rem & 0x7F) as u8) | 0x80);
        rem >>= 7;
    }
    out.push(rem as u8);
}

/// Decodes an RFC 7541 §5.1 prefix integer from `buf`, returning `(value, bytes_consumed)`.
#[allow(dead_code)]
pub fn hpack_decode_int(buf: &[u8], prefix_bits: u8) -> Option<(usize, usize)> {
    if buf.is_empty() || prefix_bits == 0 || prefix_bits > 8 {
        return None;
    }
    let mask = ((1u16 << prefix_bits) - 1) as u8;
    let mut value = (buf[0] & mask) as usize;
    if value < (mask as usize) {
        return Some((value, 1));
    }

    let mut shift = 0u32;
    let mut idx = 1usize;
    loop {
        if idx >= buf.len() || shift > 28 {
            return None;
        }
        let b = buf[idx];
        idx += 1;
        let add = ((b & 0x7F) as usize).checked_shl(shift)?;
        value = value.checked_add(add)?;
        if (b & 0x80) == 0 {
            return Some((value, idx));
        }
        shift += 7;
    }
}

fn hpack_encode_string(out: &mut Vec<u8>, s: &str) {
    let bytes = s.as_bytes();
    hpack_encode_int(out, 7, 0x00, bytes.len());
    out.extend_from_slice(bytes);
}

fn hpack_decode_string(buf: &[u8]) -> Option<(String, usize)> {
    if buf.is_empty() {
        return None;
    }
    let huffman = (buf[0] & 0x80) != 0;
    let (len, hdr_len) = hpack_decode_int(buf, 7)?;
    let end = hdr_len.checked_add(len)?;
    if buf.len() < end || huffman {
        return None;
    }
    let s = core::str::from_utf8(&buf[hdr_len..end]).ok()?;
    Some((String::from(s), end))
}

fn hpack_find_static(name: &str, value: &str) -> (Option<usize>, Option<usize>) {
    let mut name_match = None;
    for (i, &(k, v)) in HPACK_STATIC_TABLE.iter().enumerate() {
        let idx = i + 1;
        if k == name {
            if v == value {
                return (Some(idx), Some(idx));
            }
            if name_match.is_none() {
                name_match = Some(idx);
            }
        }
    }
    (None, name_match)
}

/// Encodes a header list into an RFC 7541 HPACK header block using static-table indexed fields
/// and literal-without-indexing representations.
#[allow(dead_code)]
pub fn hpack_encode_headers(headers: &[(&str, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for &(name, value) in headers {
        let (exact_idx, name_idx) = hpack_find_static(name, value);
        if let Some(idx) = exact_idx {
            // RFC 7541 §6.1 Indexed Header Field (1xxxxxxx, 7-bit prefix)
            hpack_encode_int(&mut out, 7, 0x80, idx);
        } else if let Some(idx) = name_idx {
            // RFC 7541 §6.2.2 Literal without Indexing — Indexed Name (0000xxxx, 4-bit prefix)
            hpack_encode_int(&mut out, 4, 0x00, idx);
            hpack_encode_string(&mut out, value);
        } else {
            // RFC 7541 §6.2.2 Literal without Indexing — New Name (0x00)
            out.push(0x00);
            hpack_encode_string(&mut out, name);
            hpack_encode_string(&mut out, value);
        }
    }
    out
}

/// Decodes an RFC 7541 HPACK header block into `(name, value)` pairs.
#[allow(dead_code)]
pub fn hpack_decode_headers(block: &[u8]) -> Option<Vec<(String, String)>> {
    let mut out = Vec::new();
    let mut off = 0usize;

    while off < block.len() {
        let first = block[off];
        if (first & 0x80) != 0 {
            // Indexed Header Field (§6.1)
            let (idx, used) = hpack_decode_int(&block[off..], 7)?;
            off += used;
            let (k, v) = hpack_static_entry(idx)?;
            out.push((String::from(k), String::from(v)));
        } else if (first & 0x40) != 0 {
            // Literal Header Field with Incremental Indexing (§6.2.1, 6-bit prefix)
            let (idx, used) = hpack_decode_int(&block[off..], 6)?;
            off += used;
            let name = if idx == 0 {
                let (s, u) = hpack_decode_string(&block[off..])?;
                off += u;
                s
            } else {
                String::from(hpack_static_entry(idx)?.0)
            };
            let (val, u) = hpack_decode_string(&block[off..])?;
            off += u;
            out.push((name, val));
        } else if (first & 0x20) != 0 {
            // Dynamic Table Size Update (§6.3, 5-bit prefix)
            let (_new_size, used) = hpack_decode_int(&block[off..], 5)?;
            off += used;
        } else {
            // Literal without Indexing (§6.2.2) or Never Indexed (§6.2.3), 4-bit prefix
            let (idx, used) = hpack_decode_int(&block[off..], 4)?;
            off += used;
            let name = if idx == 0 {
                let (s, u) = hpack_decode_string(&block[off..])?;
                off += u;
                s
            } else {
                String::from(hpack_static_entry(idx)?.0)
            };
            let (val, u) = hpack_decode_string(&block[off..])?;
            off += u;
            out.push((name, val));
        }
    }

    Some(out)
}

/// Completed HTTP/2 response assembled from one or more HEADERS/DATA frames on a stream.
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct H2Response {
    pub stream_id: u32,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

struct PendingStream {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    headers_received: bool,
}

impl PendingStream {
    fn new() -> Self {
        Self {
            status: 0,
            headers: Vec::new(),
            body: Vec::new(),
            headers_received: false,
        }
    }
}

/// RFC 7540 HTTP/2 client connection and multiplexed stream state machine.
#[allow(dead_code)]
pub struct H2Connection {
    pub next_stream_id: u32,
    pub peer_max_frame_size: u32,
    pub peer_initial_window_size: u32,
    pub peer_max_concurrent_streams: u32,
    pub conn_send_window: i64,
    pub settings_received: u32,
    pub settings_acked: u32,
    pub goaway_last_stream_id: Option<u32>,
    pub goaway_error_code: Option<u32>,
    pub last_rst_stream: Option<(u32, u32)>,
    streams: BTreeMap<u32, PendingStream>,
}

#[allow(dead_code)]
impl H2Connection {
    /// Creates a new client-side HTTP/2 connection (`next_stream_id = 1`).
    pub fn new() -> Self {
        Self {
            next_stream_id: 1,
            peer_max_frame_size: 16_384,
            peer_initial_window_size: 65_535,
            peer_max_concurrent_streams: 100,
            conn_send_window: 65_535,
            settings_received: 0,
            settings_acked: 0,
            goaway_last_stream_id: None,
            goaway_error_code: None,
            last_rst_stream: None,
            streams: BTreeMap::new(),
        }
    }

    /// Builds the initial HTTP/2 client preface followed by a client SETTINGS frame.
    pub fn build_client_preface(&self) -> Vec<u8> {
        let settings = build_settings_frame(
            &[
                (SETTINGS_ENABLE_PUSH, 0),
                (SETTINGS_MAX_CONCURRENT_STREAMS, 64),
                (SETTINGS_INITIAL_WINDOW_SIZE, 65_535),
                (SETTINGS_MAX_FRAME_SIZE, 16_384),
            ],
            false,
        );
        let encoded = encode_frame(&settings);
        let mut out = Vec::with_capacity(CLIENT_PREFACE.len() + encoded.len());
        out.extend_from_slice(CLIENT_PREFACE);
        out.extend_from_slice(&encoded);
        out
    }

    /// Returns the number of currently open in-flight streams.
    pub fn active_streams(&self) -> usize {
        self.streams.len()
    }

    /// Opens a new odd-numbered client request stream and returns `(stream_id, encoded_headers_frame)`.
    pub fn open_request(
        &mut self,
        method: &str,
        scheme: &str,
        authority: &str,
        path: &str,
    ) -> (u32, Vec<u8>) {
        self.open_request_with_body(method, scheme, authority, path, &[], &[])
    }

    /// Opens a new client request stream with optional extra headers and request body.
    pub fn open_request_with_body(
        &mut self,
        method: &str,
        scheme: &str,
        authority: &str,
        path: &str,
        extra_headers: &[(&str, &str)],
        body: &[u8],
    ) -> (u32, Vec<u8>) {
        let stream_id = self.next_stream_id;
        self.next_stream_id = self.next_stream_id.saturating_add(2);
        self.streams.insert(stream_id, PendingStream::new());

        let mut hdrs = Vec::with_capacity(4 + extra_headers.len());
        hdrs.push((":method", method));
        hdrs.push((":scheme", scheme));
        hdrs.push((":authority", authority));
        hdrs.push((":path", path));
        hdrs.extend_from_slice(extra_headers);

        let header_block = hpack_encode_headers(&hdrs);
        let hdr_flags = if body.is_empty() {
            FLAG_END_STREAM | FLAG_END_HEADERS
        } else {
            FLAG_END_HEADERS
        };
        let hdr_frame = H2Frame {
            frame_type: FRAME_HEADERS,
            flags: hdr_flags,
            stream_id,
            payload: header_block,
        };

        let mut wire = encode_frame(&hdr_frame);
        if !body.is_empty() {
            let data_frame = H2Frame {
                frame_type: FRAME_DATA,
                flags: FLAG_END_STREAM,
                stream_id,
                payload: body.to_vec(),
            };
            wire.extend_from_slice(&encode_frame(&data_frame));
        }
        (stream_id, wire)
    }

    /// Feeds a decoded server frame into the state machine, returning `Some(H2Response)` once a
    /// stream terminates with `FLAG_END_STREAM`.
    pub fn feed_response_frame(&mut self, frame: &H2Frame) -> Option<H2Response> {
        match frame.frame_type {
            FRAME_SETTINGS => {
                if (frame.flags & FLAG_ACK) != 0 {
                    self.settings_acked = self.settings_acked.wrapping_add(1);
                } else {
                    self.settings_received = self.settings_received.wrapping_add(1);
                    let mut off = 0usize;
                    while off + 6 <= frame.payload.len() {
                        let id = u16::from_be_bytes([frame.payload[off], frame.payload[off + 1]]);
                        let val = u32::from_be_bytes([
                            frame.payload[off + 2],
                            frame.payload[off + 3],
                            frame.payload[off + 4],
                            frame.payload[off + 5],
                        ]);
                        match id {
                            SETTINGS_MAX_CONCURRENT_STREAMS => {
                                self.peer_max_concurrent_streams = val
                            }
                            SETTINGS_INITIAL_WINDOW_SIZE => self.peer_initial_window_size = val,
                            SETTINGS_MAX_FRAME_SIZE if (16_384..=16_777_215).contains(&val) => {
                                self.peer_max_frame_size = val;
                            }
                            _ => {}
                        }
                        off += 6;
                    }
                }
                None
            }
            FRAME_WINDOW_UPDATE => {
                if frame.payload.len() >= 4 {
                    let inc = u32::from_be_bytes([
                        frame.payload[0],
                        frame.payload[1],
                        frame.payload[2],
                        frame.payload[3],
                    ]) & 0x7FFF_FFFF;
                    if frame.stream_id == 0 {
                        self.conn_send_window = self.conn_send_window.saturating_add(inc as i64);
                    }
                }
                None
            }
            FRAME_GOAWAY => {
                if frame.payload.len() >= 8 {
                    let last_sid = u32::from_be_bytes([
                        frame.payload[0],
                        frame.payload[1],
                        frame.payload[2],
                        frame.payload[3],
                    ]) & 0x7FFF_FFFF;
                    let err = u32::from_be_bytes([
                        frame.payload[4],
                        frame.payload[5],
                        frame.payload[6],
                        frame.payload[7],
                    ]);
                    self.goaway_last_stream_id = Some(last_sid);
                    self.goaway_error_code = Some(err);
                }
                None
            }
            FRAME_RST_STREAM => {
                if frame.payload.len() >= 4 {
                    let err = u32::from_be_bytes([
                        frame.payload[0],
                        frame.payload[1],
                        frame.payload[2],
                        frame.payload[3],
                    ]);
                    self.last_rst_stream = Some((frame.stream_id, err));
                }
                self.streams.remove(&frame.stream_id);
                None
            }
            FRAME_HEADERS => {
                if frame.stream_id == 0 {
                    return None;
                }
                let block = strip_headers_framing(&frame.payload, frame.flags)?;
                let decoded = hpack_decode_headers(block)?;
                let entry = self
                    .streams
                    .entry(frame.stream_id)
                    .or_insert_with(PendingStream::new);
                for (k, v) in decoded {
                    if k == ":status" {
                        if let Ok(code) = v.parse::<u16>() {
                            entry.status = code;
                        }
                    }
                    entry.headers.push((k, v));
                }
                entry.headers_received = true;

                if (frame.flags & FLAG_END_STREAM) != 0 {
                    let done = self.streams.remove(&frame.stream_id)?;
                    return Some(H2Response {
                        stream_id: frame.stream_id,
                        status: done.status,
                        headers: done.headers,
                        body: done.body,
                    });
                }
                None
            }
            FRAME_DATA => {
                if frame.stream_id == 0 {
                    return None;
                }
                let data = strip_data_padding(&frame.payload, frame.flags)?;
                let entry = self.streams.get_mut(&frame.stream_id)?;
                entry.body.extend_from_slice(data);

                if (frame.flags & FLAG_END_STREAM) != 0 {
                    let done = self.streams.remove(&frame.stream_id)?;
                    return Some(H2Response {
                        stream_id: frame.stream_id,
                        status: done.status,
                        headers: done.headers,
                        body: done.body,
                    });
                }
                None
            }
            _ => None,
        }
    }
}

fn strip_data_padding(payload: &[u8], flags: u8) -> Option<&[u8]> {
    if (flags & FLAG_PADDED) == 0 {
        return Some(payload);
    }
    if payload.is_empty() {
        return None;
    }
    let pad_len = payload[0] as usize;
    if 1 + pad_len > payload.len() {
        return None;
    }
    Some(&payload[1..payload.len() - pad_len])
}

fn strip_headers_framing(payload: &[u8], flags: u8) -> Option<&[u8]> {
    let mut start = 0usize;
    let mut end = payload.len();
    if (flags & FLAG_PADDED) != 0 {
        if payload.is_empty() {
            return None;
        }
        let pad_len = payload[0] as usize;
        start = 1;
        end = end.checked_sub(pad_len)?;
    }
    if (flags & FLAG_PRIORITY) != 0 {
        start = start.checked_add(5)?;
    }
    if start > end {
        return None;
    }
    Some(&payload[start..end])
}

/// System-wide HTTP/HTTPS forward proxy configuration.
#[allow(dead_code)]
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ProxyConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
}

impl ProxyConfig {
    const fn disabled() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 0,
        }
    }
}

static SYSTEM_PROXY: TicketSpinLock<ProxyConfig> =
    TicketSpinLock::with_level(ProxyConfig::disabled(), LOCK_LEVEL_SUBSYSTEM, "http2_proxy");

/// Enables and configures the system HTTP/HTTPS proxy (`host:port`).
#[allow(dead_code)]
pub fn set_system_proxy(host: &str, port: u16) {
    let trimmed = host.trim();
    let mut cfg = SYSTEM_PROXY.lock();
    if trimmed.is_empty() || port == 0 {
        cfg.enabled = false;
        cfg.host.clear();
        cfg.port = 0;
    } else {
        cfg.enabled = true;
        cfg.host = String::from(trimmed);
        cfg.port = port;
    }
}

/// Disables and clears the system HTTP/HTTPS proxy configuration.
#[allow(dead_code)]
pub fn clear_system_proxy() {
    let mut cfg = SYSTEM_PROXY.lock();
    cfg.enabled = false;
    cfg.host.clear();
    cfg.port = 0;
}

/// Returns a snapshot of the active system HTTP/HTTPS proxy configuration.
#[allow(dead_code)]
pub fn system_proxy() -> ProxyConfig {
    SYSTEM_PROXY.lock().clone()
}

/// Formats an RFC 9110 §9.3.6 HTTP `CONNECT` proxy tunnel request for `target_host:target_port`.
#[allow(dead_code)]
pub fn format_connect_tunnel(target_host: &str, target_port: u16) -> String {
    let host = target_host.trim();
    let authority = if host.contains(':') && !host.starts_with('[') {
        format!("[{}]:{}", host, target_port)
    } else {
        format!("{}:{}", host, target_port)
    };
    format!(
        "CONNECT {} HTTP/1.1\r\nHost: {}\r\nProxy-Connection: Keep-Alive\r\nUser-Agent: WMOS-HTTP2/1.0\r\n\r\n",
        authority, authority
    )
}

/// Self-test verifying HTTP/2 SETTINGS + HEADERS + DATA multi-stream framing, HPACK static/literal
/// encoding & decoding, and HTTP CONNECT proxy tunnel formatting.
#[allow(dead_code)]
pub fn self_test() -> bool {
    let saved_proxy = SYSTEM_PROXY.lock().clone();
    let ok = run_self_test();
    *SYSTEM_PROXY.lock() = saved_proxy;
    ok
}

fn run_self_test() -> bool {
    // 1. Preface & RFC 7541 §C.1 prefix integer round-trips.
    if CLIENT_PREFACE.len() != 24 || !CLIENT_PREFACE.starts_with(b"PRI * HTTP/2.0\r\n\r\nSM") {
        return false;
    }
    for &(bits, val) in &[(5u8, 10usize), (5, 31), (5, 1337), (7, 0), (7, 127), (7, 65535)] {
        let mut buf = Vec::new();
        hpack_encode_int(&mut buf, bits, 0, val);
        let Some((decoded, used)) = hpack_decode_int(&buf, bits) else {
            return false;
        };
        if decoded != val || used != buf.len() {
            return false;
        }
    }

    // 2. HPACK round-trip with static indexed + indexed-name + custom literal headers.
    let req_hdrs = [
        (":method", "GET"),
        (":scheme", "https"),
        (":authority", "wmos.test"),
        (":path", "/api/v2"),
        ("user-agent", "WMOS/42.0"),
        ("accept", "application/json"),
        ("x-wmos-trace", "h2-selftest"),
    ];
    let encoded_req = hpack_encode_headers(&req_hdrs);
    // `:method GET` must encode as single indexed byte 0x82; `:scheme https` as 0x87.
    if encoded_req.len() < 2 || encoded_req[0] != 0x82 || encoded_req[1] != 0x87 {
        return false;
    }
    let Some(decoded_req) = hpack_decode_headers(&encoded_req) else {
        return false;
    };
    if decoded_req.len() != req_hdrs.len() {
        return false;
    }
    for (i, &(k, v)) in req_hdrs.iter().enumerate() {
        if decoded_req[i].0 != k || decoded_req[i].1 != v {
            return false;
        }
    }

    let resp_hdrs = [(":status", "200"), ("content-type", "application/json")];
    let encoded_resp = hpack_encode_headers(&resp_hdrs);
    if encoded_resp.first().copied() != Some(0x88) {
        return false;
    }
    let Some(decoded_resp) = hpack_decode_headers(&encoded_resp) else {
        return false;
    };
    if decoded_resp.len() != 2
        || decoded_resp[0].0 != ":status"
        || decoded_resp[0].1 != "200"
        || decoded_resp[1].0 != "content-type"
        || decoded_resp[1].1 != "application/json"
    {
        return false;
    }

    // 3. Multi-stream H2Connection + SETTINGS + interleaved HEADERS/DATA wire round-trip.
    let mut conn = H2Connection::new();
    let preface = conn.build_client_preface();
    if preface.len() <= CLIENT_PREFACE.len() || &preface[..24] != CLIENT_PREFACE {
        return false;
    }
    let Some((client_settings, used_s)) = decode_frame(&preface[24..]) else {
        return false;
    };
    if client_settings.frame_type != FRAME_SETTINGS
        || client_settings.stream_id != 0
        || used_s != preface.len() - 24
    {
        return false;
    }

    let (s1, s1_wire) = conn.open_request("GET", "https", "wmos.test", "/api/v2");
    let (s3, s3_wire) = conn.open_request("POST", "https", "wmos.test", "/api/v2/echo");
    if s1 != 1 || s3 != 3 || conn.active_streams() != 2 {
        return false;
    }
    let Some((s1_frame, s1_used)) = decode_frame(&s1_wire) else {
        return false;
    };
    let Some((s3_frame, s3_used)) = decode_frame(&s3_wire) else {
        return false;
    };
    if s1_used != s1_wire.len()
        || s3_used != s3_wire.len()
        || s1_frame.stream_id != 1
        || s3_frame.stream_id != 3
        || s1_frame.frame_type != FRAME_HEADERS
        || (s1_frame.flags & (FLAG_END_STREAM | FLAG_END_HEADERS))
            != (FLAG_END_STREAM | FLAG_END_HEADERS)
    {
        return false;
    }

    // Simulate server sending SETTINGS, then interleaved stream 3 & stream 1 responses.
    let srv_settings = build_settings_frame(
        &[
            (SETTINGS_MAX_CONCURRENT_STREAMS, 128),
            (SETTINGS_MAX_FRAME_SIZE, 32_768),
        ],
        false,
    );
    let srv_settings_wire = encode_frame(&srv_settings);
    let Some((srv_settings_dec, _)) = decode_frame(&srv_settings_wire) else {
        return false;
    };
    if conn.feed_response_frame(&srv_settings_dec).is_some()
        || conn.peer_max_concurrent_streams != 128
        || conn.peer_max_frame_size != 32_768
    {
        return false;
    }

    let f_h1 = H2Frame {
        frame_type: FRAME_HEADERS,
        flags: FLAG_END_HEADERS,
        stream_id: s1,
        payload: hpack_encode_headers(&[(":status", "200"), ("content-type", "text/plain")]),
    };
    let f_h3 = H2Frame {
        frame_type: FRAME_HEADERS,
        flags: FLAG_END_HEADERS,
        stream_id: s3,
        payload: hpack_encode_headers(&[(":status", "200"), ("content-type", "application/json")]),
    };
    let f_d1_a = H2Frame {
        frame_type: FRAME_DATA,
        flags: 0,
        stream_id: s1,
        payload: b"hello ".to_vec(),
    };
    let f_d3 = H2Frame {
        frame_type: FRAME_DATA,
        flags: FLAG_END_STREAM,
        stream_id: s3,
        payload: b"{\"ok\":true}".to_vec(),
    };
    let f_d1_b = H2Frame {
        frame_type: FRAME_DATA,
        flags: FLAG_END_STREAM,
        stream_id: s1,
        payload: b"http2!".to_vec(),
    };

    // Pack all five server frames into one contiguous wire buffer and decode sequentially.
    let mut wire_stream = Vec::new();
    for f in [&f_h1, &f_h3, &f_d1_a, &f_d3, &f_d1_b] {
        wire_stream.extend_from_slice(&encode_frame(f));
    }

    let mut completed = Vec::new();
    let mut pos = 0usize;
    while pos < wire_stream.len() {
        let Some((frame, used)) = decode_frame(&wire_stream[pos..]) else {
            return false;
        };
        pos += used;
        if let Some(resp) = conn.feed_response_frame(&frame) {
            completed.push(resp);
        }
    }
    if completed.len() != 2 || conn.active_streams() != 0 {
        return false;
    }
    if completed[0].stream_id != s3
        || completed[0].status != 200
        || completed[0].body.as_slice() != b"{\"ok\":true}"
    {
        return false;
    }
    if completed[1].stream_id != s1
        || completed[1].status != 200
        || completed[1].body.as_slice() != b"hello http2!"
    {
        return false;
    }

    // 4. System proxy manager & CONNECT tunnel formatting.
    set_system_proxy("proxy.corp.local", 8080);
    let pcfg = system_proxy();
    if !pcfg.enabled || pcfg.host != "proxy.corp.local" || pcfg.port != 8080 {
        return false;
    }
    let tunnel = format_connect_tunnel("wmos.test", 443);
    if !tunnel.starts_with("CONNECT wmos.test:443 HTTP/1.1\r\n")
        || !tunnel.contains("Host: wmos.test:443\r\n")
        || !tunnel.ends_with("\r\n\r\n")
    {
        return false;
    }
    let v6_tunnel = format_connect_tunnel("2001:db8::1", 443);
    if !v6_tunnel.starts_with("CONNECT [2001:db8::1]:443 HTTP/1.1\r\n") {
        return false;
    }
    clear_system_proxy();
    !system_proxy().enabled
}
