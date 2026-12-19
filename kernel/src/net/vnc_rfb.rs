//! RFC 6143 VNC / RFB 3.8 Remote Desktop Server (`net/vnc_rfb.rs`).
//!
//! Pure-Rust `#![no_std]` state machine implementing:
//! - ProtocolVersion `"RFB 003.008\n"` handshake
//! - Security negotiation (`None = 1`, `VNC Authentication = 2` with FIPS 46-3 DES-ECB
//!   challenge/response using RFC 6143 §7.2.2 bit-reversed key bytes)
//! - `ClientInit` / `ServerInit` (`width`, `height`, 16-byte `PIXEL_FORMAT`, `"WMOS Desktop"`)
//! - Client-to-server decoder: `SetPixelFormat (0)`, `SetEncodings (2)`,
//!   `FramebufferUpdateRequest (3)`, `KeyEvent (4)`, `PointerEvent (5)`, `ClientCutText (6)`
//! - Server-to-client `FramebufferUpdate (0)` encoder & client-side decoder supporting
//!   `Raw (0)`, `CopyRect (1)`, and `RRE (2)` compressed subrectangle encoding.

use alloc::vec;
use alloc::vec::Vec;

/// RFC 6143 §7.1.1 ProtocolVersion string advertised by WMOS.
#[allow(dead_code)]
pub const RFB_VERSION_3_8: &[u8; 12] = b"RFB 003.008\n";
/// Default desktop name advertised in `ServerInit`.
#[allow(dead_code)]
pub const DEFAULT_DESKTOP_NAME: &str = "WMOS Desktop";

// Security types (RFC 6143 §7.1.2).
#[allow(dead_code)]
pub const SEC_INVALID: u8 = 0;
#[allow(dead_code)]
pub const SEC_NONE: u8 = 1;
#[allow(dead_code)]
pub const SEC_VNC_AUTH: u8 = 2;

// Client-to-server message types (RFC 6143 §7.5).
#[allow(dead_code)]
pub const MSG_SET_PIXEL_FORMAT: u8 = 0;
#[allow(dead_code)]
pub const MSG_SET_ENCODINGS: u8 = 2;
#[allow(dead_code)]
pub const MSG_FRAMEBUFFER_UPDATE_REQUEST: u8 = 3;
#[allow(dead_code)]
pub const MSG_KEY_EVENT: u8 = 4;
#[allow(dead_code)]
pub const MSG_POINTER_EVENT: u8 = 5;
#[allow(dead_code)]
pub const MSG_CLIENT_CUT_TEXT: u8 = 6;

// Server-to-client message types & encodings (RFC 6143 §7.6 - §7.7).
#[allow(dead_code)]
pub const SRV_FRAMEBUFFER_UPDATE: u8 = 0;
#[allow(dead_code)]
pub const ENC_RAW: i32 = 0;
#[allow(dead_code)]
pub const ENC_COPY_RECT: i32 = 1;
#[allow(dead_code)]
pub const ENC_RRE: i32 = 2;

const MAX_ENCODINGS: usize = 64;
const MAX_CUT_TEXT_LEN: usize = 65_536;
const MAX_RRE_SUBRECTS: usize = 65_535;
const FREQ_TABLE_BITS: usize = 10;
const FREQ_TABLE_SIZE: usize = 1 << FREQ_TABLE_BITS;

/// Standard RFC 6143 §7.4 16-byte `PIXEL_FORMAT` descriptor.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelFormat {
    pub bits_per_pixel: u8,
    pub depth: u8,
    pub big_endian: bool,
    pub true_color: bool,
    pub red_max: u16,
    pub green_max: u16,
    pub blue_max: u16,
    pub red_shift: u8,
    pub green_shift: u8,
    pub blue_shift: u8,
}

#[allow(dead_code)]
impl PixelFormat {
    /// Default WMOS 32-bit little-endian true-color `0x00RRGGBB` (BGRA byte order).
    pub const fn wmos_bgra32() -> Self {
        Self {
            bits_per_pixel: 32,
            depth: 24,
            big_endian: false,
            true_color: true,
            red_max: 255,
            green_max: 255,
            blue_max: 255,
            red_shift: 16,
            green_shift: 8,
            blue_shift: 0,
        }
    }

    pub const fn bytes_per_pixel(&self) -> usize {
        (self.bits_per_pixel as usize) / 8
    }

    pub fn encode(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0] = self.bits_per_pixel;
        b[1] = self.depth;
        b[2] = u8::from(self.big_endian);
        b[3] = u8::from(self.true_color);
        b[4..6].copy_from_slice(&self.red_max.to_be_bytes());
        b[6..8].copy_from_slice(&self.green_max.to_be_bytes());
        b[8..10].copy_from_slice(&self.blue_max.to_be_bytes());
        b[10] = self.red_shift;
        b[11] = self.green_shift;
        b[12] = self.blue_shift;
        b
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() < 16 {
            return Err("truncated PIXEL_FORMAT");
        }
        let bpp = bytes[0];
        if bpp != 8 && bpp != 16 && bpp != 32 {
            return Err("unsupported bits-per-pixel");
        }
        Ok(Self {
            bits_per_pixel: bpp,
            depth: bytes[1],
            big_endian: bytes[2] != 0,
            true_color: bytes[3] != 0,
            red_max: u16::from_be_bytes([bytes[4], bytes[5]]),
            green_max: u16::from_be_bytes([bytes[6], bytes[7]]),
            blue_max: u16::from_be_bytes([bytes[8], bytes[9]]),
            red_shift: bytes[10],
            green_shift: bytes[11],
            blue_shift: bytes[12],
        })
    }

    fn pack_pixel(&self, argb: u32, out: &mut Vec<u8>) {
        let r = (argb >> 16) & 0xFF;
        let g = (argb >> 8) & 0xFF;
        let b = argb & 0xFF;
        let sr = if self.red_max == 255 {
            r
        } else {
            (r * self.red_max as u32 + 127) / 255
        };
        let sg = if self.green_max == 255 {
            g
        } else {
            (g * self.green_max as u32 + 127) / 255
        };
        let sb = if self.blue_max == 255 {
            b
        } else {
            (b * self.blue_max as u32 + 127) / 255
        };
        let val = ((sr & self.red_max as u32) << (self.red_shift as u32 & 31))
            | ((sg & self.green_max as u32) << (self.green_shift as u32 & 31))
            | ((sb & self.blue_max as u32) << (self.blue_shift as u32 & 31));
        match self.bits_per_pixel {
            32 => {
                if self.big_endian {
                    out.extend_from_slice(&val.to_be_bytes());
                } else {
                    out.extend_from_slice(&val.to_le_bytes());
                }
            }
            16 => {
                let v16 = val as u16;
                if self.big_endian {
                    out.extend_from_slice(&v16.to_be_bytes());
                } else {
                    out.extend_from_slice(&v16.to_le_bytes());
                }
            }
            _ => out.push(val as u8),
        }
    }

    fn unpack_pixel(&self, bytes: &[u8]) -> Result<u32, &'static str> {
        let bpp = self.bytes_per_pixel();
        if bytes.len() < bpp {
            return Err("truncated pixel data");
        }
        let raw = match self.bits_per_pixel {
            32 => {
                if self.big_endian {
                    u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                } else {
                    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
                }
            }
            16 => {
                let v = if self.big_endian {
                    u16::from_be_bytes([bytes[0], bytes[1]])
                } else {
                    u16::from_le_bytes([bytes[0], bytes[1]])
                };
                v as u32
            }
            _ => bytes[0] as u32,
        };
        let scale_up = |shift: u8, max_v: u16| -> u32 {
            if max_v == 0 {
                return 0;
            }
            let c = (raw >> (shift as u32 & 31)) & max_v as u32;
            if max_v == 255 {
                c
            } else {
                (c * 255 + max_v as u32 / 2) / max_v as u32
            }
        };
        let r = scale_up(self.red_shift, self.red_max);
        let g = scale_up(self.green_shift, self.green_max);
        let b = scale_up(self.blue_shift, self.blue_max);
        Ok((r << 16) | (g << 8) | b)
    }
}

/// Decoded RFC 6143 §7.5 client-to-server message.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientMessage {
    SetPixelFormat(PixelFormat),
    SetEncodings(Vec<i32>),
    FramebufferUpdateRequest {
        incremental: bool,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
    },
    KeyEvent {
        down: bool,
        keysym: u32,
    },
    PointerEvent {
        button_mask: u8,
        x: u16,
        y: u16,
    },
    ClientCutText(Vec<u8>),
}

/// Decodes one complete client-to-server message from `buf`.
/// Returns `Ok(None)` when more bytes are required, or `Ok(Some((msg, consumed)))`.
#[allow(dead_code)]
pub fn decode_client_message(buf: &[u8]) -> Result<Option<(ClientMessage, usize)>, &'static str> {
    if buf.is_empty() {
        return Ok(None);
    }
    match buf[0] {
        MSG_SET_PIXEL_FORMAT => {
            if buf.len() < 20 {
                return Ok(None);
            }
            let pf = PixelFormat::decode(&buf[4..20])?;
            Ok(Some((ClientMessage::SetPixelFormat(pf), 20)))
        }
        MSG_SET_ENCODINGS => {
            if buf.len() < 4 {
                return Ok(None);
            }
            let count = u16::from_be_bytes([buf[2], buf[3]]) as usize;
            if count > MAX_ENCODINGS {
                return Err("SetEncodings exceeds cap");
            }
            let total = 4 + count * 4;
            if buf.len() < total {
                return Ok(None);
            }
            let mut encs = Vec::with_capacity(count);
            for i in 0..count {
                let off = 4 + i * 4;
                encs.push(i32::from_be_bytes([
                    buf[off],
                    buf[off + 1],
                    buf[off + 2],
                    buf[off + 3],
                ]));
            }
            Ok(Some((ClientMessage::SetEncodings(encs), total)))
        }
        MSG_FRAMEBUFFER_UPDATE_REQUEST => {
            if buf.len() < 10 {
                return Ok(None);
            }
            Ok(Some((
                ClientMessage::FramebufferUpdateRequest {
                    incremental: buf[1] != 0,
                    x: u16::from_be_bytes([buf[2], buf[3]]),
                    y: u16::from_be_bytes([buf[4], buf[5]]),
                    w: u16::from_be_bytes([buf[6], buf[7]]),
                    h: u16::from_be_bytes([buf[8], buf[9]]),
                },
                10,
            )))
        }
        MSG_KEY_EVENT => {
            if buf.len() < 8 {
                return Ok(None);
            }
            Ok(Some((
                ClientMessage::KeyEvent {
                    down: buf[1] != 0,
                    keysym: u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]),
                },
                8,
            )))
        }
        MSG_POINTER_EVENT => {
            if buf.len() < 6 {
                return Ok(None);
            }
            Ok(Some((
                ClientMessage::PointerEvent {
                    button_mask: buf[1],
                    x: u16::from_be_bytes([buf[2], buf[3]]),
                    y: u16::from_be_bytes([buf[4], buf[5]]),
                },
                6,
            )))
        }
        MSG_CLIENT_CUT_TEXT => {
            if buf.len() < 8 {
                return Ok(None);
            }
            let len = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
            if len > MAX_CUT_TEXT_LEN {
                return Err("ClientCutText exceeds cap");
            }
            let total = 8 + len;
            if buf.len() < total {
                return Ok(None);
            }
            Ok(Some((
                ClientMessage::ClientCutText(buf[8..total].to_vec()),
                total,
            )))
        }
        _ => Err("unknown RFB client message type"),
    }
}

/// Converts a variable-length password slice into an 8-byte zero-padded RFC 6143 §7.2.2 key.
#[allow(dead_code)]
pub fn vnc_password_bytes(pw: &[u8]) -> [u8; 8] {
    let mut key = [0u8; 8];
    let n = pw.len().min(8);
    key[..n].copy_from_slice(&pw[..n]);
    key
}

/// Computes the 16-byte RFC 6143 §7.2.2 VNC Auth DES-ECB response (with bit-reversed key bytes).
#[allow(dead_code)]
pub fn vnc_auth_encrypt(password: [u8; 8], challenge: [u8; 16]) -> [u8; 16] {
    let mut rev_key = [0u8; 8];
    for i in 0..8 {
        rev_key[i] = password[i].reverse_bits();
    }
    let key_u64 = u64::from_be_bytes(rev_key);
    let b0 = u64::from_be_bytes([
        challenge[0],
        challenge[1],
        challenge[2],
        challenge[3],
        challenge[4],
        challenge[5],
        challenge[6],
        challenge[7],
    ]);
    let b1 = u64::from_be_bytes([
        challenge[8],
        challenge[9],
        challenge[10],
        challenge[11],
        challenge[12],
        challenge[13],
        challenge[14],
        challenge[15],
    ]);
    let c0 = des_encrypt_block(b0, key_u64).to_be_bytes();
    let c1 = des_encrypt_block(b1, key_u64).to_be_bytes();
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&c0);
    out[8..].copy_from_slice(&c1);
    out
}

// --- FIPS 46-3 DES-56 single-block encryptor ---

const DES_IP: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4,
    62, 54, 46, 38, 30, 22, 14, 6, 64, 56, 48, 40, 32, 24, 16, 8,
    57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3,
    61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];

const DES_FP: [u8; 64] = [
    40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31,
    38, 6, 46, 14, 54, 22, 62, 30, 37, 5, 45, 13, 53, 21, 61, 29,
    36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27,
    34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
];

const DES_PC1: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18,
    10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60, 52, 44, 36,
    63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22,
    14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 28, 20, 12, 4,
];

const DES_PC2: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10,
    23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2,
    41, 52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48,
    44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];

const DES_E: [u8; 48] = [
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9,
    8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17,
    16, 17, 18, 19, 20, 21, 20, 21, 22, 23, 24, 25,
    24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
];

const DES_P: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10,
    2, 8, 24, 14, 32, 27, 3, 9, 19, 13, 30, 6, 22, 11, 4, 25,
];

const DES_SHIFTS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];

const DES_SBOX: [[[u8; 16]; 4]; 8] = [
    [
        [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7],
        [0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8],
        [4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0],
        [15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
    ],
    [
        [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10],
        [3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5],
        [0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15],
        [13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
    ],
    [
        [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8],
        [13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1],
        [13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7],
        [1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
    ],
    [
        [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15],
        [13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9],
        [10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4],
        [3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
    ],
    [
        [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9],
        [14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6],
        [4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14],
        [11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
    ],
    [
        [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11],
        [10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8],
        [9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6],
        [4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
    ],
    [
        [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1],
        [13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6],
        [1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2],
        [6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
    ],
    [
        [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7],
        [1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2],
        [7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8],
        [2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
    ],
];

#[inline]
fn permute(input: u64, in_bits: u32, table: &[u8]) -> u64 {
    let mut out = 0u64;
    for &pos in table {
        let bit = (input >> (in_bits - pos as u32)) & 1;
        out = (out << 1) | bit;
    }
    out
}

#[inline]
fn des_encrypt_block(block: u64, key: u64) -> u64 {
    let k56 = permute(key, 64, &DES_PC1);
    let mut c = (k56 >> 28) as u32 & 0x0FFF_FFFF;
    let mut d = k56 as u32 & 0x0FFF_FFFF;

    let ip = permute(block, 64, &DES_IP);
    let mut left = (ip >> 32) as u32;
    let mut right = ip as u32;

    for &shift in &DES_SHIFTS {
        c = ((c << shift) | (c >> (28 - shift))) & 0x0FFF_FFFF;
        d = ((d << shift) | (d >> (28 - shift))) & 0x0FFF_FFFF;
        let cd = ((c as u64) << 28) | (d as u64);
        let subkey = permute(cd, 56, &DES_PC2);

        let expanded = permute(right as u64, 32, &DES_E) ^ subkey;
        let mut s_out = 0u32;
        for s in 0..8 {
            let chunk = ((expanded >> ((7 - s) * 6)) & 0x3F) as usize;
            let row = ((chunk & 0x20) >> 4) | (chunk & 0x01);
            let col = (chunk >> 1) & 0x0F;
            s_out = (s_out << 4) | (DES_SBOX[s][row][col] as u32);
        }
        let f_out = permute(s_out as u64, 32, &DES_P) as u32;
        let next_right = left ^ f_out;
        left = right;
        right = next_right;
    }

    let combined = ((right as u64) << 32) | (left as u64);
    permute(combined, 64, &DES_FP)
}

// --- FramebufferUpdate (0) encoding & decoding ---

fn append_rect_header(out: &mut Vec<u8>, x: u16, y: u16, w: u16, h: u16, encoding: i32) {
    out.extend_from_slice(&x.to_be_bytes());
    out.extend_from_slice(&y.to_be_bytes());
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&encoding.to_be_bytes());
}

/// Encodes one rectangle using RFC 6143 §7.7.1 `Raw (0)` encoding.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn encode_raw_rect(
    fb: &[u32],
    fb_w: usize,
    fb_h: usize,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    fmt: &PixelFormat,
    out: &mut Vec<u8>,
) -> bool {
    let (ux, uy, uw, uh) = (x as usize, y as usize, w as usize, h as usize);
    if uw == 0 || uh == 0 || ux + uw > fb_w || uy + uh > fb_h || fb.len() < fb_w.saturating_mul(fb_h)
    {
        return false;
    }
    append_rect_header(out, x, y, w, h, ENC_RAW);
    for ry in uy..uy + uh {
        let row = ry * fb_w;
        for rx in ux..ux + uw {
            fmt.pack_pixel(fb[row + rx], out);
        }
    }
    true
}

/// Encodes one rectangle using RFC 6143 §7.7.2 `CopyRect (1)` encoding.
#[allow(dead_code)]
pub fn encode_copy_rect(
    dst_x: u16,
    dst_y: u16,
    w: u16,
    h: u16,
    src_x: u16,
    src_y: u16,
    out: &mut Vec<u8>,
) {
    append_rect_header(out, dst_x, dst_y, w, h, ENC_COPY_RECT);
    out.extend_from_slice(&src_x.to_be_bytes());
    out.extend_from_slice(&src_y.to_be_bytes());
}

fn dominant_color(fb: &[u32], fb_w: usize, ux: usize, uy: usize, uw: usize, uh: usize) -> u32 {
    let mut table = [(0u32, 0usize); FREQ_TABLE_SIZE];
    let mut best_color = fb[uy * fb_w + ux] & 0x00FF_FFFF;
    let mut best_count = 0usize;

    for ry in uy..uy + uh {
        let row = ry * fb_w;
        for rx in ux..ux + uw {
            let c = fb[row + rx] & 0x00FF_FFFF;
            let mut slot = ((c.wrapping_mul(0x9E37_79B1)) >> (32 - FREQ_TABLE_BITS)) as usize;
            let mut count = 0usize;
            for _ in 0..8 {
                let entry = &mut table[slot];
                if entry.1 == 0 {
                    *entry = (c, 1);
                    count = 1;
                    break;
                } else if entry.0 == c {
                    entry.1 += 1;
                    count = entry.1;
                    break;
                }
                slot = (slot + 1) & (FREQ_TABLE_SIZE - 1);
            }
            if count > best_count {
                best_count = count;
                best_color = c;
            }
        }
    }
    best_color
}

/// Encodes one rectangle using RFC 6143 §7.7.3 `RRE (2)` (Rise-and-Run-length Encoding).
/// Returns `None` if `max_bytes` is exceeded (allowing clean fallback to `Raw`).
#[allow(dead_code, clippy::too_many_arguments)]
pub fn encode_rre_rect(
    fb: &[u32],
    fb_w: usize,
    fb_h: usize,
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    fmt: &PixelFormat,
    max_bytes: Option<usize>,
) -> Option<Vec<u8>> {
    let (ux, uy, uw, uh) = (x as usize, y as usize, w as usize, h as usize);
    if uw == 0 || uh == 0 || ux + uw > fb_w || uy + uh > fb_h || fb.len() < fb_w.saturating_mul(fb_h)
    {
        return None;
    }

    let bg = dominant_color(fb, fb_w, ux, uy, uw, uh);
    let bpp = fmt.bytes_per_pixel();
    let subrect_wire_len = bpp + 8;

    let mut visited = vec![false; uw * uh];
    let mut subrects: Vec<(u32, u16, u16, u16, u16)> = Vec::new();
    let mut est_size = 12 + 4 + bpp;

    for ly in 0..uh {
        let fb_row = (uy + ly) * fb_w + ux;
        let vis_row = ly * uw;
        for lx in 0..uw {
            if visited[vis_row + lx] {
                continue;
            }
            let c = fb[fb_row + lx] & 0x00FF_FFFF;
            if c == bg {
                visited[vis_row + lx] = true;
                continue;
            }
            // Extend maximally right.
            let mut rw = 1usize;
            while lx + rw < uw
                && !visited[vis_row + lx + rw]
                && (fb[fb_row + lx + rw] & 0x00FF_FFFF) == c
            {
                rw += 1;
            }
            // Extend maximally down while the whole span matches.
            let mut rh = 1usize;
            'down: while ly + rh < uh {
                let next_fb_row = (uy + ly + rh) * fb_w + ux;
                let next_vis_row = (ly + rh) * uw;
                for dx in 0..rw {
                    if visited[next_vis_row + lx + dx]
                        || (fb[next_fb_row + lx + dx] & 0x00FF_FFFF) != c
                    {
                        break 'down;
                    }
                }
                rh += 1;
            }
            for dy in 0..rh {
                let vrow = (ly + dy) * uw + lx;
                for dx in 0..rw {
                    visited[vrow + dx] = true;
                }
            }
            if subrects.len() >= MAX_RRE_SUBRECTS {
                return None;
            }
            est_size += subrect_wire_len;
            if let Some(limit) = max_bytes {
                if est_size >= limit {
                    return None;
                }
            }
            subrects.push((c, lx as u16, ly as u16, rw as u16, rh as u16));
        }
    }

    let mut out = Vec::with_capacity(est_size);
    append_rect_header(&mut out, x, y, w, h, ENC_RRE);
    out.extend_from_slice(&(subrects.len() as u32).to_be_bytes());
    fmt.pack_pixel(bg, &mut out);
    for (c, sx, sy, sw, sh) in subrects {
        fmt.pack_pixel(c, &mut out);
        out.extend_from_slice(&sx.to_be_bytes());
        out.extend_from_slice(&sy.to_be_bytes());
        out.extend_from_slice(&sw.to_be_bytes());
        out.extend_from_slice(&sh.to_be_bytes());
    }
    Some(out)
}

/// Wraps encoded rectangle bytes inside a `FramebufferUpdate (0)` server message.
#[allow(dead_code)]
pub fn wrap_framebuffer_update(num_rects: u16, rect_payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + rect_payload.len());
    out.push(SRV_FRAMEBUFFER_UPDATE);
    out.push(0);
    out.extend_from_slice(&num_rects.to_be_bytes());
    out.extend_from_slice(rect_payload);
    out
}

/// Client-side decoder applying a `FramebufferUpdate (0)` message (`Raw`, `CopyRect`, `RRE`)
/// into `dst_fb`, returning the encoding ID of each decoded rectangle.
#[allow(dead_code)]
pub fn decode_framebuffer_update(
    msg: &[u8],
    fmt: &PixelFormat,
    dst_fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
) -> Result<Vec<i32>, &'static str> {
    if msg.len() < 4 || msg[0] != SRV_FRAMEBUFFER_UPDATE {
        return Err("invalid FramebufferUpdate header");
    }
    let num_rects = u16::from_be_bytes([msg[2], msg[3]]) as usize;
    let bpp = fmt.bytes_per_pixel();
    if bpp == 0 || dst_fb.len() < fb_w.saturating_mul(fb_h) {
        return Err("invalid framebuffer parameters");
    }

    let mut pos = 4usize;
    let mut used_encodings = Vec::with_capacity(num_rects);

    for _ in 0..num_rects {
        if pos + 12 > msg.len() {
            return Err("truncated rectangle header");
        }
        let x = u16::from_be_bytes([msg[pos], msg[pos + 1]]) as usize;
        let y = u16::from_be_bytes([msg[pos + 2], msg[pos + 3]]) as usize;
        let w = u16::from_be_bytes([msg[pos + 4], msg[pos + 5]]) as usize;
        let h = u16::from_be_bytes([msg[pos + 6], msg[pos + 7]]) as usize;
        let enc = i32::from_be_bytes([msg[pos + 8], msg[pos + 9], msg[pos + 10], msg[pos + 11]]);
        pos += 12;

        if x + w > fb_w || y + h > fb_h {
            return Err("rectangle outside framebuffer");
        }

        match enc {
            ENC_RAW => {
                let bytes_needed = w.checked_mul(h).and_then(|n| n.checked_mul(bpp)).ok_or("raw size overflow")?;
                if pos + bytes_needed > msg.len() {
                    return Err("truncated Raw rectangle");
                }
                for ry in y..y + h {
                    for rx in x..x + w {
                        let px = fmt.unpack_pixel(&msg[pos..pos + bpp])?;
                        dst_fb[ry * fb_w + rx] = px;
                        pos += bpp;
                    }
                }
            }
            ENC_COPY_RECT => {
                if pos + 4 > msg.len() {
                    return Err("truncated CopyRect payload");
                }
                let src_x = u16::from_be_bytes([msg[pos], msg[pos + 1]]) as usize;
                let src_y = u16::from_be_bytes([msg[pos + 2], msg[pos + 3]]) as usize;
                pos += 4;
                if src_x + w > fb_w || src_y + h > fb_h {
                    return Err("CopyRect source out of bounds");
                }
                let mut tmp = vec![0u32; w * h];
                for dy in 0..h {
                    let s0 = (src_y + dy) * fb_w + src_x;
                    tmp[dy * w..(dy + 1) * w].copy_from_slice(&dst_fb[s0..s0 + w]);
                }
                for dy in 0..h {
                    let d0 = (y + dy) * fb_w + x;
                    dst_fb[d0..d0 + w].copy_from_slice(&tmp[dy * w..(dy + 1) * w]);
                }
            }
            ENC_RRE => {
                if pos + 4 + bpp > msg.len() {
                    return Err("truncated RRE header");
                }
                let sub_count =
                    u32::from_be_bytes([msg[pos], msg[pos + 1], msg[pos + 2], msg[pos + 3]]) as usize;
                pos += 4;
                let bg = fmt.unpack_pixel(&msg[pos..pos + bpp])?;
                pos += bpp;
                for ry in y..y + h {
                    let row = ry * fb_w;
                    for rx in x..x + w {
                        dst_fb[row + rx] = bg;
                    }
                }
                for _ in 0..sub_count {
                    if pos + bpp + 8 > msg.len() {
                        return Err("truncated RRE subrectangle");
                    }
                    let c = fmt.unpack_pixel(&msg[pos..pos + bpp])?;
                    pos += bpp;
                    let sx = u16::from_be_bytes([msg[pos], msg[pos + 1]]) as usize;
                    let sy = u16::from_be_bytes([msg[pos + 2], msg[pos + 3]]) as usize;
                    let sw = u16::from_be_bytes([msg[pos + 4], msg[pos + 5]]) as usize;
                    let sh = u16::from_be_bytes([msg[pos + 6], msg[pos + 7]]) as usize;
                    pos += 8;
                    if sx + sw > w || sy + sh > h {
                        return Err("RRE subrectangle outside parent");
                    }
                    for dy in 0..sh {
                        let row = (y + sy + dy) * fb_w + x + sx;
                        for dx in 0..sw {
                            dst_fb[row + dx] = c;
                        }
                    }
                }
            }
            _ => return Err("unsupported encoding"),
        }
        used_encodings.push(enc);
    }

    Ok(used_encodings)
}

/// RFB 3.8 server connection phase.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VncState {
    AwaitingVersion,
    AwaitingSecurityChoice,
    AwaitingVncAuthResponse,
    AwaitingClientInit,
    Ready,
    Failed,
}

/// Stateful RFC 6143 VNC / RFB 3.8 server session (transport-agnostic byte stream codec).
#[allow(dead_code)]
pub struct VncServer {
    state: VncState,
    width: u16,
    height: u16,
    desktop_name: &'static str,
    allow_none: bool,
    password: Option<[u8; 8]>,
    challenge: [u8; 16],
    shared: bool,
    pixel_format: PixelFormat,
    encodings: Vec<i32>,
    rx_buf: Vec<u8>,
    key_events: Vec<(bool, u32)>,
    pointer_events: Vec<(u8, u16, u16)>,
    cut_text: Vec<u8>,
    pending_update: Option<(bool, u16, u16, u16, u16)>,
}

#[allow(dead_code)]
impl VncServer {
    /// Creates a new RFB 3.8 session. When `password` is `Some`, offers `VNC Auth (2)`;
    /// when `None`, offers `None (1)`.
    pub fn new(
        width: u16,
        height: u16,
        desktop_name: &'static str,
        password: Option<[u8; 8]>,
    ) -> Self {
        Self::new_with_security(width, height, desktop_name, password.is_none(), password)
    }

    /// Creates a new RFB 3.8 session with explicit control over allowed security types.
    pub fn new_with_security(
        width: u16,
        height: u16,
        desktop_name: &'static str,
        allow_none: bool,
        password: Option<[u8; 8]>,
    ) -> Self {
        Self {
            state: VncState::AwaitingVersion,
            width,
            height,
            desktop_name,
            allow_none,
            password,
            challenge: [
                0x57, 0x4D, 0x4F, 0x53, 0x36, 0x31, 0x34, 0x33,
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88,
            ],
            shared: false,
            pixel_format: PixelFormat::wmos_bgra32(),
            encodings: vec![ENC_RAW],
            rx_buf: Vec::new(),
            key_events: Vec::new(),
            pointer_events: Vec::new(),
            cut_text: Vec::new(),
            pending_update: None,
        }
    }

    /// Sets the 16-byte challenge emitted during `VNC Auth (2)` negotiation.
    pub fn set_challenge(&mut self, challenge: [u8; 16]) {
        self.challenge = challenge;
    }

    /// Returns the initial server greeting (`b"RFB 003.008\n"`).
    pub fn server_greeting(&self) -> [u8; 12] {
        *RFB_VERSION_3_8
    }

    pub fn state(&self) -> VncState {
        self.state
    }

    pub fn pixel_format(&self) -> PixelFormat {
        self.pixel_format
    }

    pub fn client_encodings(&self) -> &[i32] {
        &self.encodings
    }

    pub fn shared_session(&self) -> bool {
        self.shared
    }

    pub fn clipboard(&self) -> &[u8] {
        &self.cut_text
    }

    pub fn poll_key_event(&mut self) -> Option<(bool, u32)> {
        if self.key_events.is_empty() {
            None
        } else {
            Some(self.key_events.remove(0))
        }
    }

    pub fn poll_pointer_event(&mut self) -> Option<(u8, u16, u16)> {
        if self.pointer_events.is_empty() {
            None
        } else {
            Some(self.pointer_events.remove(0))
        }
    }

    pub fn take_update_request(&mut self) -> Option<(bool, u16, u16, u16, u16)> {
        self.pending_update.take()
    }

    fn build_security_failure(&mut self, reason: &str) -> Vec<u8> {
        self.state = VncState::Failed;
        let rb = reason.as_bytes();
        let mut out = Vec::with_capacity(8 + rb.len());
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&(rb.len() as u32).to_be_bytes());
        out.extend_from_slice(rb);
        out
    }

    fn build_server_init(&self) -> Vec<u8> {
        let name = self.desktop_name.as_bytes();
        let mut out = Vec::with_capacity(24 + name.len());
        out.extend_from_slice(&self.width.to_be_bytes());
        out.extend_from_slice(&self.height.to_be_bytes());
        out.extend_from_slice(&self.pixel_format.encode());
        out.extend_from_slice(&(name.len() as u32).to_be_bytes());
        out.extend_from_slice(name);
        out
    }

    /// Feeds incoming client bytes into the RFB state machine and returns any server reply bytes.
    pub fn process_bytes(&mut self, incoming: &[u8]) -> Result<Vec<u8>, &'static str> {
        self.rx_buf.extend_from_slice(incoming);
        let mut reply = Vec::new();

        loop {
            match self.state {
                VncState::AwaitingVersion => {
                    if self.rx_buf.len() < 12 {
                        break;
                    }
                    let ver: Vec<u8> = self.rx_buf.drain(..12).collect();
                    if !parse_rfb_version(&ver) {
                        self.state = VncState::Failed;
                        return Err("invalid or unsupported RFB version");
                    }
                    let mut types = Vec::new();
                    if self.allow_none {
                        types.push(SEC_NONE);
                    }
                    if self.password.is_some() {
                        types.push(SEC_VNC_AUTH);
                    }
                    if types.is_empty() {
                        reply.push(0);
                        let msg = b"no security types available";
                        reply.extend_from_slice(&(msg.len() as u32).to_be_bytes());
                        reply.extend_from_slice(msg);
                        self.state = VncState::Failed;
                        break;
                    }
                    reply.push(types.len() as u8);
                    reply.extend_from_slice(&types);
                    self.state = VncState::AwaitingSecurityChoice;
                }
                VncState::AwaitingSecurityChoice => {
                    if self.rx_buf.is_empty() {
                        break;
                    }
                    let choice = self.rx_buf.remove(0);
                    match choice {
                        SEC_NONE if self.allow_none => {
                            reply.extend_from_slice(&0u32.to_be_bytes());
                            self.state = VncState::AwaitingClientInit;
                        }
                        SEC_VNC_AUTH if self.password.is_some() => {
                            reply.extend_from_slice(&self.challenge);
                            self.state = VncState::AwaitingVncAuthResponse;
                        }
                        _ => {
                            reply.extend_from_slice(
                                &self.build_security_failure("unsupported security type"),
                            );
                            break;
                        }
                    }
                }
                VncState::AwaitingVncAuthResponse => {
                    if self.rx_buf.len() < 16 {
                        break;
                    }
                    let resp: [u8; 16] = self.rx_buf.drain(..16).collect::<Vec<u8>>().try_into().unwrap_or([0; 16]);
                    let expected = match self.password {
                        Some(pw) => vnc_auth_encrypt(pw, self.challenge),
                        None => {
                            reply.extend_from_slice(&self.build_security_failure("missing password"));
                            break;
                        }
                    };
                    // Constant-time comparison.
                    let mut diff = 0u8;
                    for i in 0..16 {
                        diff |= resp[i] ^ expected[i];
                    }
                    if diff == 0 {
                        reply.extend_from_slice(&0u32.to_be_bytes());
                        self.state = VncState::AwaitingClientInit;
                    } else {
                        reply.extend_from_slice(&self.build_security_failure("authentication failed"));
                        break;
                    }
                }
                VncState::AwaitingClientInit => {
                    if self.rx_buf.is_empty() {
                        break;
                    }
                    self.shared = self.rx_buf.remove(0) != 0;
                    reply.extend_from_slice(&self.build_server_init());
                    self.state = VncState::Ready;
                }
                VncState::Ready => {
                    let Some((msg, consumed)) = decode_client_message(&self.rx_buf)? else {
                        break;
                    };
                    self.rx_buf.drain(..consumed);
                    match msg {
                        ClientMessage::SetPixelFormat(pf) => self.pixel_format = pf,
                        ClientMessage::SetEncodings(encs) => self.encodings = encs,
                        ClientMessage::FramebufferUpdateRequest {
                            incremental,
                            x,
                            y,
                            w,
                            h,
                        } => {
                            self.pending_update = Some((incremental, x, y, w, h));
                        }
                        ClientMessage::KeyEvent { down, keysym } => {
                            self.key_events.push((down, keysym));
                        }
                        ClientMessage::PointerEvent { button_mask, x, y } => {
                            self.pointer_events.push((button_mask, x, y));
                        }
                        ClientMessage::ClientCutText(text) => self.cut_text = text,
                    }
                }
                VncState::Failed => {
                    break;
                }
            }
        }
        Ok(reply)
    }

    /// Encodes a framebuffer update rectangle using `RRE (2)` when advertised by the client
    /// and strictly smaller than `Raw (0)`, otherwise falling back to `Raw (0)`.
    #[allow(clippy::too_many_arguments)]
    pub fn build_update_rect(
        &self,
        fb: &[u32],
        fb_w: usize,
        fb_h: usize,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
    ) -> Vec<u8> {
        let raw_size = 12 + (w as usize) * (h as usize) * self.pixel_format.bytes_per_pixel();
        if self.encodings.contains(&ENC_RRE) {
            if let Some(rre) =
                encode_rre_rect(fb, fb_w, fb_h, x, y, w, h, &self.pixel_format, Some(raw_size))
            {
                return wrap_framebuffer_update(1, &rre);
            }
        }
        let mut rect = Vec::with_capacity(raw_size);
        encode_raw_rect(fb, fb_w, fb_h, x, y, w, h, &self.pixel_format, &mut rect);
        wrap_framebuffer_update(1, &rect)
    }

    /// Builds a single-rectangle `CopyRect (1)` `FramebufferUpdate (0)` message.
    pub fn build_copy_rect(
        &self,
        dst_x: u16,
        dst_y: u16,
        w: u16,
        h: u16,
        src_x: u16,
        src_y: u16,
    ) -> Vec<u8> {
        let mut rect = Vec::with_capacity(16);
        encode_copy_rect(dst_x, dst_y, w, h, src_x, src_y, &mut rect);
        wrap_framebuffer_update(1, &rect)
    }
}

fn parse_rfb_version(bytes: &[u8]) -> bool {
    if bytes.len() != 12 || &bytes[0..4] != b"RFB " || bytes[7] != b'.' || bytes[11] != b'\n' {
        return false;
    }
    let digits_ok = bytes[4..7].iter().all(|b| b.is_ascii_digit())
        && bytes[8..11].iter().all(|b| b.is_ascii_digit());
    if !digits_ok {
        return false;
    }
    let major = (bytes[4] - b'0') as u16 * 100
        + (bytes[5] - b'0') as u16 * 10
        + (bytes[6] - b'0') as u16;
    let minor = (bytes[8] - b'0') as u16 * 100
        + (bytes[9] - b'0') as u16 * 10
        + (bytes[10] - b'0') as u16;
    major == 3 && minor >= 3
}

/// Self-test verifying FIPS 46-3 DES, RFC 6143 handshake (None & VNC Auth), ServerInit,
/// all 6 client-to-server messages, Raw/CopyRect/RRE round-trip fidelity, and RRE compression ratio.
#[allow(dead_code)]
pub fn vnc_rfb_selftest() -> bool {
    // 1. Standard FIPS 46-3 DES vector: K=0x133457799BBCDFF1, PT=0x0123456789ABCDEF -> CT=0x85E813540F0AB405.
    if des_encrypt_block(0x0123_4567_89AB_CDEF, 0x1334_5779_9BBC_DFF1) != 0x85E8_1354_0F0A_B405 {
        return false;
    }

    // 2. Full RFB 3.8 handshake with VNC Auth (security type 2).
    let pw = vnc_password_bytes(b"wmos2026");
    let challenge = [
        0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80,
        0x90, 0xA0, 0xB0, 0xC0, 0xD0, 0xE0, 0xF0, 0x01,
    ];
    let mut srv = VncServer::new_with_security(64, 48, DEFAULT_DESKTOP_NAME, true, Some(pw));
    srv.set_challenge(challenge);
    if &srv.server_greeting() != RFB_VERSION_3_8 {
        return false;
    }
    let Ok(sec_offer) = srv.process_bytes(b"RFB 003.008\n") else {
        return false;
    };
    if sec_offer != [2, SEC_NONE, SEC_VNC_AUTH] || srv.state() != VncState::AwaitingSecurityChoice {
        return false;
    }
    let Ok(ch_reply) = srv.process_bytes(&[SEC_VNC_AUTH]) else {
        return false;
    };
    if ch_reply.as_slice() != challenge || srv.state() != VncState::AwaitingVncAuthResponse {
        return false;
    }
    let auth_resp = vnc_auth_encrypt(pw, challenge);
    let Ok(auth_res) = srv.process_bytes(&auth_resp) else {
        return false;
    };
    if auth_res != 0u32.to_be_bytes() || srv.state() != VncState::AwaitingClientInit {
        return false;
    }
    let Ok(srv_init) = srv.process_bytes(&[1u8]) else {
        return false;
    };
    if srv.state() != VncState::Ready
        || !srv.shared_session()
        || srv_init.len() != 24 + DEFAULT_DESKTOP_NAME.len()
        || u16::from_be_bytes([srv_init[0], srv_init[1]]) != 64
        || u16::from_be_bytes([srv_init[2], srv_init[3]]) != 48
        || &srv_init[4..20] != &PixelFormat::wmos_bgra32().encode()
        || &srv_init[24..] != DEFAULT_DESKTOP_NAME.as_bytes()
    {
        return false;
    }

    // Wrong password must fail security negotiation with SecurityResult = 1 + reason string.
    let mut bad_srv = VncServer::new(64, 48, DEFAULT_DESKTOP_NAME, Some(pw));
    bad_srv.set_challenge(challenge);
    if bad_srv.process_bytes(b"RFB 003.008\n").is_err()
        || bad_srv.process_bytes(&[SEC_VNC_AUTH]).is_err()
    {
        return false;
    }
    let bad_resp = vnc_auth_encrypt(vnc_password_bytes(b"wrongpw"), challenge);
    let Ok(bad_res) = bad_srv.process_bytes(&bad_resp) else {
        return false;
    };
    if bad_srv.state() != VncState::Failed || bad_res.len() < 8 || bad_res[3] != 1 {
        return false;
    }

    // 3. Client-to-server message decoding (all 6 messages).
    let pf_msg = {
        let mut v = vec![MSG_SET_PIXEL_FORMAT, 0, 0, 0];
        v.extend_from_slice(&PixelFormat::wmos_bgra32().encode());
        v
    };
    let enc_msg = {
        let mut v = vec![MSG_SET_ENCODINGS, 0, 0, 3];
        v.extend_from_slice(&ENC_RRE.to_be_bytes());
        v.extend_from_slice(&ENC_COPY_RECT.to_be_bytes());
        v.extend_from_slice(&ENC_RAW.to_be_bytes());
        v
    };
    let req_msg = [MSG_FRAMEBUFFER_UPDATE_REQUEST, 0, 0, 0, 0, 0, 0, 64, 0, 48];
    let key_msg = [MSG_KEY_EVENT, 1, 0, 0, 0, 0, 0x00, 0x41]; // 'A' down
    let ptr_msg = [MSG_POINTER_EVENT, 0x01, 0, 32, 0, 24]; // left button at (32,24)
    let cut_msg = {
        let mut v = vec![MSG_CLIENT_CUT_TEXT, 0, 0, 0];
        let txt = b"hello-vnc";
        v.extend_from_slice(&(txt.len() as u32).to_be_bytes());
        v.extend_from_slice(txt);
        v
    };

    let mut stream = Vec::new();
    stream.extend_from_slice(&pf_msg);
    stream.extend_from_slice(&enc_msg);
    stream.extend_from_slice(&req_msg);
    stream.extend_from_slice(&key_msg);
    stream.extend_from_slice(&ptr_msg);
    stream.extend_from_slice(&cut_msg);

    if srv.process_bytes(&stream).is_err() {
        return false;
    }
    if srv.client_encodings() != [ENC_RRE, ENC_COPY_RECT, ENC_RAW]
        || srv.take_update_request() != Some((false, 0, 0, 64, 48))
        || srv.poll_key_event() != Some((true, 0x0041))
        || srv.poll_pointer_event() != Some((0x01, 32, 24))
        || srv.clipboard() != b"hello-vnc"
    {
        return false;
    }

    // 4. RRE compression superiority over Raw & bit-exact decode fidelity + CopyRect test.
    let (w, h) = (64usize, 48usize);
    let mut src_fb = vec![0x001E_222Bu32; w * h];
    for y in 6..20 {
        for x in 8..44 {
            src_fb[y * w + x] = 0x000A_84FF;
        }
    }
    for y in 26..40 {
        for x in 20..56 {
            src_fb[y * w + x] = 0x00FF_5F57;
        }
    }

    let rre_pkt = srv.build_update_rect(&src_fb, w, h, 0, 0, w as u16, h as u16);
    let mut raw_body = Vec::new();
    if !encode_raw_rect(
        &src_fb,
        w,
        h,
        0,
        0,
        w as u16,
        h as u16,
        &PixelFormat::wmos_bgra32(),
        &mut raw_body,
    ) {
        return false;
    }
    let raw_pkt = wrap_framebuffer_update(1, &raw_body);
    // RRE must dramatically beat Raw on UI rectangles (here ~44 bytes vs 12,304 bytes).
    if rre_pkt.len() * 10 >= raw_pkt.len() {
        return false;
    }

    let mut dst_rre = vec![0u32; w * h];
    let Ok(encs_rre) =
        decode_framebuffer_update(&rre_pkt, &PixelFormat::wmos_bgra32(), &mut dst_rre, w, h)
    else {
        return false;
    };
    if encs_rre != [ENC_RRE] || dst_rre != src_fb {
        return false;
    }

    let mut dst_raw = vec![0u32; w * h];
    let Ok(encs_raw) =
        decode_framebuffer_update(&raw_pkt, &PixelFormat::wmos_bgra32(), &mut dst_raw, w, h)
    else {
        return false;
    };
    if encs_raw != [ENC_RAW] || dst_raw != src_fb {
        return false;
    }

    // CopyRect copies the blue window block from (8,6) down-right to (24,28).
    let copy_pkt = srv.build_copy_rect(24, 28, 12, 8, 8, 6);
    let Ok(encs_cp) =
        decode_framebuffer_update(&copy_pkt, &PixelFormat::wmos_bgra32(), &mut dst_rre, w, h)
    else {
        return false;
    };
    if encs_cp != [ENC_COPY_RECT] {
        return false;
    }
    for dy in 0..8 {
        for dx in 0..12 {
            if dst_rre[(28 + dy) * w + 24 + dx] != 0x000A_84FF {
                return false;
            }
        }
    }

    // Also test non-default security mode (None-only handshake).
    let mut none_srv = VncServer::new(32, 32, DEFAULT_DESKTOP_NAME, None);
    let Ok(none_offer) = none_srv.process_bytes(b"RFB 003.008\n") else {
        return false;
    };
    if none_offer != [1, SEC_NONE] {
        return false;
    }
    let Ok(none_res) = none_srv.process_bytes(&[SEC_NONE]) else {
        return false;
    };
    if none_res != 0u32.to_be_bytes() || none_srv.state() != VncState::AwaitingClientInit {
        return false;
    }

    true
}
