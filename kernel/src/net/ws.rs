//! Pure-Rust `#![no_std]` RFC 6455 WebSocket handshake and binary/text frame codec (`net/ws.rs`).
//!
//! Implements:
//! - RFC 6455 §1.3 `Sec-WebSocket-Accept` computation (`Base64(SHA-1(key || GUID))`)
//! - HTTP/1.1 `101 Switching Protocols` client upgrade request builder and response validator
//! - Full binary/text/control frame encoder & decoder supporting 7-bit, 16-bit, and 64-bit
//!   payload lengths plus 4-byte XOR client masking/unmasking.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::drivers::wifi::sha1;

/// RFC 6455 §1.3 globally unique identifier concatenated to `Sec-WebSocket-Key`.
#[allow(dead_code)]
pub const WS_MAGIC_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// WebSocket opcode: Continuation frame (`0x0`).
#[allow(dead_code)]
pub const WS_OP_CONT: u8 = 0x0;
/// WebSocket opcode: UTF-8 text frame (`0x1`).
#[allow(dead_code)]
pub const WS_OP_TEXT: u8 = 0x1;
/// WebSocket opcode: Binary data frame (`0x2`).
#[allow(dead_code)]
pub const WS_OP_BIN: u8 = 0x2;
/// WebSocket opcode: Connection Close control frame (`0x8`).
#[allow(dead_code)]
pub const WS_OP_CLOSE: u8 = 0x8;
/// WebSocket opcode: Ping control frame (`0x9`).
#[allow(dead_code)]
pub const WS_OP_PING: u8 = 0x9;
/// WebSocket opcode: Pong control frame (`0xA`).
#[allow(dead_code)]
pub const WS_OP_PONG: u8 = 0xA;

const BASE64_TABLE: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Pure-Rust RFC 4648 standard Base64 encoder (`=` padded).
#[allow(dead_code)]
pub fn base64_encode(data: &[u8]) -> String {
    let out_len = ((data.len() + 2) / 3) * 4;
    let mut out = Vec::with_capacity(out_len);
    let mut i = 0usize;
    while i + 3 <= data.len() {
        let b0 = data[i];
        let b1 = data[i + 1];
        let b2 = data[i + 2];
        out.push(BASE64_TABLE[(b0 >> 2) as usize]);
        out.push(BASE64_TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize]);
        out.push(BASE64_TABLE[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize]);
        out.push(BASE64_TABLE[(b2 & 0x3F) as usize]);
        i += 3;
    }
    match data.len() - i {
        1 => {
            let b0 = data[i];
            out.push(BASE64_TABLE[(b0 >> 2) as usize]);
            out.push(BASE64_TABLE[((b0 & 0x03) << 4) as usize]);
            out.push(b'=');
            out.push(b'=');
        }
        2 => {
            let b0 = data[i];
            let b1 = data[i + 1];
            out.push(BASE64_TABLE[(b0 >> 2) as usize]);
            out.push(BASE64_TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize]);
            out.push(BASE64_TABLE[((b1 & 0x0F) << 2) as usize]);
            out.push(b'=');
        }
        _ => {}
    }
    // SAFETY: Every byte pushed is drawn from ASCII BASE64_TABLE or b'='.
    unsafe { String::from_utf8_unchecked(out) }
}

/// Computes RFC 6455 §1.3 `Sec-WebSocket-Accept = Base64(SHA-1(key || WS_MAGIC_GUID))`.
#[allow(dead_code)]
pub fn compute_accept_key(sec_websocket_key: &str) -> String {
    let trimmed = sec_websocket_key.trim();
    let mut material = Vec::with_capacity(trimmed.len() + WS_MAGIC_GUID.len());
    material.extend_from_slice(trimmed.as_bytes());
    material.extend_from_slice(WS_MAGIC_GUID.as_bytes());
    let digest = sha1(&material);
    base64_encode(&digest)
}

/// Builds an RFC 6455 §4.1 HTTP/1.1 WebSocket client opening handshake request.
#[allow(dead_code)]
pub fn build_upgrade_request(host: &str, path: &str, key_b64: &str) -> String {
    let norm_path = if path.is_empty() {
        String::from("/")
    } else if path.starts_with('/') {
        String::from(path)
    } else {
        format!("/{}", path)
    };
    format!(
        "GET {} HTTP/1.1\r\n\
         Host: {}\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: {}\r\n\
         Sec-WebSocket-Version: 13\r\n\
         \r\n",
        norm_path,
        host.trim(),
        key_b64.trim()
    )
}

/// Validates an RFC 6455 §4.1 server `101 Switching Protocols` upgrade response against `key_b64`.
#[allow(dead_code)]
pub fn verify_upgrade_response(resp: &str, key_b64: &str) -> bool {
    let header_block = if let Some(idx) = resp.find("\r\n\r\n") {
        &resp[..idx]
    } else if let Some(idx) = resp.find("\n\n") {
        &resp[..idx]
    } else {
        resp
    };

    let mut lines = header_block.split('\n');
    let Some(status_raw) = lines.next() else {
        return false;
    };
    let status_line = status_raw.trim_end_matches('\r').trim();
    let mut status_parts = status_line.split_ascii_whitespace();
    let Some(http_ver) = status_parts.next() else {
        return false;
    };
    let Some(status_code) = status_parts.next() else {
        return false;
    };
    if !http_ver.eq_ignore_ascii_case("HTTP/1.1") || status_code != "101" {
        return false;
    }

    let expected_accept = compute_accept_key(key_b64);
    let mut has_upgrade = false;
    let mut has_connection = false;
    let mut has_accept = false;

    for raw_line in lines {
        let line = raw_line.trim_end_matches('\r');
        let Some(colon) = line.find(':') else {
            continue;
        };
        let name = line[..colon].trim();
        let val = line[colon + 1..].trim();
        if name.eq_ignore_ascii_case("upgrade") {
            if val.eq_ignore_ascii_case("websocket") {
                has_upgrade = true;
            }
        } else if name.eq_ignore_ascii_case("connection") {
            for tok in val.split(',') {
                if tok.trim().eq_ignore_ascii_case("upgrade") {
                    has_connection = true;
                    break;
                }
            }
        } else if name.eq_ignore_ascii_case("sec-websocket-accept") {
            if val == expected_accept {
                has_accept = true;
            }
        }
    }

    has_upgrade && has_connection && has_accept
}

/// Decoded or outgoing RFC 6455 WebSocket frame.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WsFrame {
    pub fin: bool,
    pub opcode: u8,
    pub masked: bool,
    pub mask_key: [u8; 4],
    pub payload: Vec<u8>,
}

#[allow(dead_code)]
impl WsFrame {
    /// Builds a UTF-8 text frame (`WS_OP_TEXT`).
    pub fn text(msg: &str, masked: bool, mask_key: [u8; 4]) -> Self {
        Self {
            fin: true,
            opcode: WS_OP_TEXT,
            masked,
            mask_key,
            payload: msg.as_bytes().to_vec(),
        }
    }

    /// Builds a binary data frame (`WS_OP_BIN`).
    pub fn binary(data: &[u8], masked: bool, mask_key: [u8; 4]) -> Self {
        Self {
            fin: true,
            opcode: WS_OP_BIN,
            masked,
            mask_key,
            payload: data.to_vec(),
        }
    }

    /// Builds a PING control frame (`WS_OP_PING`).
    pub fn ping(data: &[u8], masked: bool, mask_key: [u8; 4]) -> Self {
        let capped = if data.len() > 125 { &data[..125] } else { data };
        Self {
            fin: true,
            opcode: WS_OP_PING,
            masked,
            mask_key,
            payload: capped.to_vec(),
        }
    }

    /// Builds a PONG control frame (`WS_OP_PONG`) echoing the payload of `ping_frame`.
    pub fn pong_for(ping_frame: &Self, masked: bool, mask_key: [u8; 4]) -> Self {
        let capped = if ping_frame.payload.len() > 125 {
            &ping_frame.payload[..125]
        } else {
            &ping_frame.payload
        };
        Self {
            fin: true,
            opcode: WS_OP_PONG,
            masked,
            mask_key,
            payload: capped.to_vec(),
        }
    }

    /// Builds a CLOSE control frame (`WS_OP_CLOSE`) with a big-endian status code.
    pub fn close(code: u16, reason: &str, masked: bool, mask_key: [u8; 4]) -> Self {
        let reason_bytes = reason.as_bytes();
        let max_reason = reason_bytes.len().min(123);
        let mut payload = Vec::with_capacity(2 + max_reason);
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(&reason_bytes[..max_reason]);
        Self {
            fin: true,
            opcode: WS_OP_CLOSE,
            masked,
            mask_key,
            payload,
        }
    }
}

/// Encodes a `WsFrame` into RFC 6455 wire bytes (7-bit, 16-bit, or 64-bit length + optional XOR mask).
#[allow(dead_code)]
pub fn encode_frame(frame: &WsFrame) -> Vec<u8> {
    let payload_len = frame.payload.len();
    let ext_len_bytes = if payload_len <= 125 {
        0
    } else if payload_len <= 65535 {
        2
    } else {
        8
    };
    let mask_bytes = if frame.masked { 4 } else { 0 };
    let mut out = Vec::with_capacity(2 + ext_len_bytes + mask_bytes + payload_len);

    let b0 = (if frame.fin { 0x80u8 } else { 0x00u8 }) | (frame.opcode & 0x0F);
    out.push(b0);

    let mask_bit = if frame.masked { 0x80u8 } else { 0x00u8 };
    if payload_len <= 125 {
        out.push(mask_bit | (payload_len as u8));
    } else if payload_len <= 65535 {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(payload_len as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(payload_len as u64).to_be_bytes());
    }

    if frame.masked {
        out.extend_from_slice(&frame.mask_key);
        for (i, &b) in frame.payload.iter().enumerate() {
            out.push(b ^ frame.mask_key[i & 3]);
        }
    } else {
        out.extend_from_slice(&frame.payload);
    }

    out
}

/// Decodes one RFC 6455 frame from `buf`, unmasking client payloads and returning `(frame, bytes_consumed)`.
#[allow(dead_code)]
pub fn decode_frame(buf: &[u8]) -> Option<(WsFrame, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let b0 = buf[0];
    let b1 = buf[1];
    if (b0 & 0x70) != 0 {
        return None;
    }
    let fin = (b0 & 0x80) != 0;
    let opcode = b0 & 0x0F;
    let masked = (b1 & 0x80) != 0;
    let len7 = b1 & 0x7F;

    let mut offset = 2usize;
    let payload_len = match len7 {
        0..=125 => len7 as usize,
        126 => {
            if buf.len() < offset + 2 {
                return None;
            }
            let len16 = u16::from_be_bytes([buf[offset], buf[offset + 1]]) as usize;
            offset += 2;
            len16
        }
        127 => {
            if buf.len() < offset + 8 {
                return None;
            }
            let len64 = u64::from_be_bytes([
                buf[offset],
                buf[offset + 1],
                buf[offset + 2],
                buf[offset + 3],
                buf[offset + 4],
                buf[offset + 5],
                buf[offset + 6],
                buf[offset + 7],
            ]);
            if (len64 & (1u64 << 63)) != 0 {
                return None;
            }
            offset += 8;
            usize::try_from(len64).ok()?
        }
        _ => return None,
    };

    if (opcode & 0x08) != 0 && (!fin || payload_len > 125) {
        return None;
    }

    let mask_key = if masked {
        if buf.len() < offset + 4 {
            return None;
        }
        let key = [
            buf[offset],
            buf[offset + 1],
            buf[offset + 2],
            buf[offset + 3],
        ];
        offset += 4;
        key
    } else {
        [0u8; 4]
    };

    let end = offset.checked_add(payload_len)?;
    if buf.len() < end {
        return None;
    }

    let mut payload = Vec::with_capacity(payload_len);
    if masked {
        for (i, &b) in buf[offset..end].iter().enumerate() {
            payload.push(b ^ mask_key[i & 3]);
        }
    } else {
        payload.extend_from_slice(&buf[offset..end]);
    }

    Some((
        WsFrame {
            fin,
            opcode,
            masked,
            mask_key,
            payload,
        },
        end,
    ))
}

/// Runs deterministic RFC 6455 WebSocket handshake and frame codec self-tests.
#[allow(dead_code)]
pub fn ws_selftest() -> bool {
    // 1. RFC 6455 §1.3 official Sec-WebSocket-Accept test vector.
    let rfc_key = "dGhlIHNhbXBsZSBub25jZQ==";
    let accept = compute_accept_key(rfc_key);
    if accept != "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=" {
        return false;
    }

    let req = build_upgrade_request("server.example.com", "/chat", rfc_key);
    if !req.starts_with("GET /chat HTTP/1.1\r\n")
        || !req.contains("Upgrade: websocket\r\n")
        || !req.contains("Connection: Upgrade\r\n")
        || !req.contains("Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n")
        || !req.contains("Sec-WebSocket-Version: 13\r\n")
    {
        return false;
    }

    let valid_resp = "HTTP/1.1 101 Switching Protocols\r\n\
                      Upgrade: websocket\r\n\
                      Connection: Upgrade\r\n\
                      Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\
                      \r\n";
    if !verify_upgrade_response(valid_resp, rfc_key) {
        return false;
    }
    let bad_resp = "HTTP/1.1 101 Switching Protocols\r\n\
                    Upgrade: websocket\r\n\
                    Connection: Upgrade\r\n\
                    Sec-WebSocket-Accept: AAAAAAAAAAAAAAAAAAAAAAAAAAA=\r\n\
                    \r\n";
    if verify_upgrade_response(bad_resp, rfc_key) {
        return false;
    }

    // 2. RFC 6455 §5.7 masked client TEXT frame ("Hello") exact wire bytes & decode round-trip.
    let hello_mask = [0x37, 0xFA, 0x21, 0x3D];
    let text_frame = WsFrame::text("Hello", true, hello_mask);
    let encoded_text = encode_frame(&text_frame);
    let rfc_wire: [u8; 11] = [
        0x81, 0x85, 0x37, 0xFA, 0x21, 0x3D, 0x7F, 0x9F, 0x4D, 0x51, 0x58,
    ];
    if encoded_text.as_slice() != rfc_wire {
        return false;
    }
    let Some((decoded_text, consumed_text)) = decode_frame(&encoded_text) else {
        return false;
    };
    if consumed_text != rfc_wire.len() || decoded_text != text_frame {
        return false;
    }

    // 3. 16-bit extended-length (300-byte) masked binary frame round-trip + truncation rejection.
    let mut bin_payload = Vec::with_capacity(300);
    for i in 0..300usize {
        bin_payload.push(((i * 37 + 13) & 0xFF) as u8);
    }
    let bin_frame = WsFrame::binary(&bin_payload, true, [0xA5, 0x5A, 0xC3, 0x3C]);
    let encoded_bin = encode_frame(&bin_frame);
    if encoded_bin.len() != 2 + 2 + 4 + 300 || encoded_bin[1] != (0x80 | 126) {
        return false;
    }
    if decode_frame(&encoded_bin[..encoded_bin.len() - 1]).is_some() {
        return false;
    }
    let Some((decoded_bin, consumed_bin)) = decode_frame(&encoded_bin) else {
        return false;
    };
    if consumed_bin != encoded_bin.len() || decoded_bin != bin_frame {
        return false;
    }

    // 4. 64-bit extended-length decoder path check (4-byte payload using 127 length indicator).
    let wire_64: [u8; 14] = [
        0x82, 127, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04, b'W', b'M', b'O', b'S',
    ];
    let Some((decoded_64, consumed_64)) = decode_frame(&wire_64) else {
        return false;
    };
    if consumed_64 != wire_64.len()
        || !decoded_64.fin
        || decoded_64.opcode != WS_OP_BIN
        || decoded_64.payload.as_slice() != b"WMOS"
    {
        return false;
    }

    // 5. PING -> PONG control frame construction and wire round-trip.
    let ping = WsFrame::ping(b"wmos-keepalive", true, [0x11, 0x22, 0x33, 0x44]);
    let ping_wire = encode_frame(&ping);
    let Some((decoded_ping, ping_len)) = decode_frame(&ping_wire) else {
        return false;
    };
    if ping_len != ping_wire.len()
        || decoded_ping.opcode != WS_OP_PING
        || decoded_ping.payload.as_slice() != b"wmos-keepalive"
    {
        return false;
    }
    let pong = WsFrame::pong_for(&decoded_ping, false, [0; 4]);
    let pong_wire = encode_frame(&pong);
    let Some((decoded_pong, pong_len)) = decode_frame(&pong_wire) else {
        return false;
    };
    pong_len == pong_wire.len()
        && decoded_pong.fin
        && decoded_pong.opcode == WS_OP_PONG
        && !decoded_pong.masked
        && decoded_pong.payload == decoded_ping.payload
}
