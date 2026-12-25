//! Pure-integer `#![no_std]` Baseline DCT JPEG decoder (up to 4K UHD `4096x4096`,
//! 1/3 components, 4:4:4 / 4:2:2 / 4:2:0, DRI/RST markers) & JFIF baseline encoder.

use alloc::vec::Vec;

use crate::gfx::color::Color;
use crate::gfx::wallpaper::{self, WallpaperImage};

const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// Orthogonal 1D DCT-II basis `c(u) * cos((2x+1)*u*pi/16) * 4096` (pure integer).
const DCT_BASIS: [[i32; 8]; 8] = [
    [1448, 1448, 1448, 1448, 1448, 1448, 1448, 1448],
    [2009, 1703, 1138, 400, -400, -1138, -1703, -2009],
    [1892, 784, -784, -1892, -1892, -784, 784, 1892],
    [1703, -400, -2009, -1138, 1138, 2009, 400, -1703],
    [1448, -1448, -1448, 1448, 1448, -1448, -1448, 1448],
    [1138, -2009, 400, 1703, -1703, -400, 2009, -1138],
    [784, -1892, 1892, -784, -784, 1892, -1892, 784],
    [400, -1138, 1703, -2009, 2009, -1703, 1138, -400],
];

// Standard ITU-T T.81 Annex K quantization tables (moderate-high visual quality)
const STD_QUANT_Y: [u8; 64] = [
    8, 6, 5, 8, 12, 20, 26, 31, 6, 6, 7, 10, 13, 29, 30, 28, 7, 7, 8, 12, 20, 29, 35, 28, 7, 9, 11,
    15, 26, 44, 40, 31, 9, 11, 19, 28, 34, 55, 52, 39, 12, 18, 28, 32, 41, 52, 57, 46, 25, 32, 39,
    44, 52, 61, 60, 51, 36, 46, 48, 49, 56, 50, 52, 50,
];
const STD_QUANT_C: [u8; 64] = [
    9, 9, 12, 24, 50, 50, 50, 50, 9, 11, 13, 33, 50, 50, 50, 50, 12, 13, 28, 50, 50, 50, 50, 50,
    24, 33, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50,
    50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50,
];

const STD_DC_Y_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const STD_DC_Y_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const STD_DC_C_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const STD_DC_C_VALS: [u8; 12] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];

const STD_AC_Y_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 125];
const STD_AC_Y_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

const STD_AC_C_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 119];
const STD_AC_C_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

#[derive(Clone)]
struct JpegHuff {
    valid: bool,
    counts: [u16; 16],
    vals: Vec<u8>,
}

impl JpegHuff {
    fn empty() -> Self {
        Self {
            valid: false,
            counts: [0u16; 16],
            vals: Vec::new(),
        }
    }

    fn from_std(bits: &[u8; 16], vals: &[u8]) -> Self {
        let mut counts = [0u16; 16];
        for i in 0..16 {
            counts[i] = bits[i] as u16;
        }
        Self {
            valid: true,
            counts,
            vals: vals.to_vec(),
        }
    }

    fn decode(&self, br: &mut JpegBitReader<'_>) -> Result<u8, &'static str> {
        if !self.valid {
            return Err("Missing JPEG Huffman table");
        }
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut idx: i32 = 0;
        for bits in 0..16usize {
            let b = br.read_bit()? as i32;
            code = (code << 1) | b;
            let cnt = self.counts[bits] as i32;
            if code - cnt < first {
                let slot = (idx + (code - first)) as usize;
                return self.vals.get(slot).copied().ok_or("Corrupt JPEG Huffman symbol");
            }
            idx += cnt;
            first = (first + cnt) << 1;
        }
        Err("Invalid JPEG Huffman code")
    }
}

struct JpegBitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u8,
}

impl<'a> JpegBitReader<'a> {
    fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    #[inline]
    fn fill_byte(&mut self) -> Result<(), &'static str> {
        if self.pos >= self.data.len() {
            // Pad zero bits cleanly at truncated scan end
            self.bit_buf <<= 8;
            self.bit_cnt += 8;
            return Ok(());
        }
        let b = self.data[self.pos];
        self.pos += 1;
        if b == 0xFF {
            if self.pos < self.data.len() && self.data[self.pos] == 0x00 {
                self.pos += 1; // byte stuffing 0xFF 0x00 -> literal 0xFF
            } else {
                // Reached marker; rewind and feed 0
                self.pos = self.pos.saturating_sub(1);
                self.bit_buf <<= 8;
                self.bit_cnt += 8;
                return Ok(());
            }
        }
        self.bit_buf = (self.bit_buf << 8) | (b as u32);
        self.bit_cnt += 8;
        Ok(())
    }

    #[inline]
    fn read_bit(&mut self) -> Result<u32, &'static str> {
        if self.bit_cnt == 0 {
            self.fill_byte()?;
        }
        self.bit_cnt -= 1;
        Ok((self.bit_buf >> self.bit_cnt) & 1)
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> Result<u32, &'static str> {
        let mut out = 0u32;
        for _ in 0..n {
            out = (out << 1) | self.read_bit()?;
        }
        Ok(out)
    }

    fn consume_restart(&mut self) {
        self.bit_buf = 0;
        self.bit_cnt = 0;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xFF {
                let m = self.data[self.pos + 1];
                if (0xD0..=0xD7).contains(&m) {
                    self.pos += 2;
                    return;
                }
                if m == 0xFF {
                    self.pos += 1;
                    continue;
                }
                return;
            }
            self.pos += 1;
        }
    }
}

#[inline]
fn extend_sign(val: u32, bits: u8) -> i32 {
    if bits == 0 {
        return 0;
    }
    let threshold = 1u32 << (bits - 1);
    if val < threshold {
        (val as i32) - ((1i32 << bits) - 1)
    } else {
        val as i32
    }
}

/// Pure-integer 8x8 separable Inverse DCT (`block` in spatial order, writes clamped `0..=255`).
fn idct_8x8(block: &[i32; 64], has_ac: bool, out: &mut [u8; 64]) {
    if !has_ac {
        let v = (((block[0] + 4) >> 3) + 128).clamp(0, 255) as u8;
        out.fill(v);
        return;
    }
    let mut tmp = [0i32; 64];
    // Horizontal pass (rows) — skip all-zero DCT rows and DC-only rows for 2-3x faster decode
    for y in 0..8usize {
        let row = y * 8;
        let c0 = block[row];
        let ac_or = block[row + 1]
            | block[row + 2]
            | block[row + 3]
            | block[row + 4]
            | block[row + 5]
            | block[row + 6]
            | block[row + 7];
        if ac_or == 0 {
            if c0 != 0 {
                let dc_val = (c0 * 1448 + 256) >> 9;
                tmp[row..row + 8].fill(dc_val);
            }
            continue;
        }
        for x in 0..8usize {
            let mut sum = c0 * 1448;
            for u in 1..8usize {
                let c = block[row + u];
                if c != 0 {
                    sum += c * DCT_BASIS[u][x];
                }
            }
            tmp[row + x] = (sum + 256) >> 9;
        }
    }
    // Vertical pass (columns)
    for x in 0..8usize {
        for y in 0..8usize {
            let mut sum = 0i32;
            for v in 0..8usize {
                let c = tmp[v * 8 + x];
                if c != 0 {
                    sum += c * DCT_BASIS[v][y];
                }
            }
            let val = ((sum + 16_384) >> 15) + 128;
            out[y * 8 + x] = val.clamp(0, 255) as u8;
        }
    }
}

#[inline]
fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> Color {
    let yi = y as i32;
    let cbi = cb as i32 - 128;
    let cri = cr as i32 - 128;
    let r = (yi + ((359 * cri + 128) >> 8)).clamp(0, 255) as u8;
    let g = (yi - ((88 * cbi + 183 * cri + 128) >> 8)).clamp(0, 255) as u8;
    let b = (yi + ((454 * cbi + 128) >> 8)).clamp(0, 255) as u8;
    Color::rgb(r, g, b)
}

#[derive(Clone, Copy)]
struct Component {
    id: u8,
    h_samp: usize,
    v_samp: usize,
    q_idx: usize,
    dc_tbl: usize,
    ac_tbl: usize,
    dc_pred: i32,
}

#[inline]
fn sample_chroma_bilinear(
    plane: &[u8; 256],
    c_h: usize,
    c_v: usize,
    max_h: usize,
    max_v: usize,
    lx: usize,
    ly: usize,
) -> u8 {
    let cw = c_h * 8;
    if c_h == max_h && c_v == max_v {
        return plane[ly * cw + lx];
    }
    let ch = c_v * 8;
    let cx_raw = (((lx * 2 + 1) * c_h * 128) / max_h) as isize - 128;
    let cy_raw = (((ly * 2 + 1) * c_v * 128) / max_v) as isize - 128;
    let max_cx = ((cw.saturating_sub(1)) << 8) as isize;
    let max_cy = ((ch.saturating_sub(1)) << 8) as isize;
    let cx = cx_raw.clamp(0, max_cx) as usize;
    let cy = cy_raw.clamp(0, max_cy) as usize;

    let x0 = cx >> 8;
    let x1 = (x0 + 1).min(cw - 1);
    let fx = (cx & 0xFF) as u32;
    let inv_x = 256 - fx;

    let y0 = cy >> 8;
    let y1 = (y0 + 1).min(ch - 1);
    let fy = (cy & 0xFF) as u32;
    let inv_y = 256 - fy;

    let p00 = plane[y0 * cw + x0] as u32;
    let p10 = plane[y0 * cw + x1] as u32;
    let p01 = plane[y1 * cw + x0] as u32;
    let p11 = plane[y1 * cw + x1] as u32;
    let num = p00 * (inv_x * inv_y)
        + p10 * (fx * inv_y)
        + p01 * (inv_x * fy)
        + p11 * (fx * fy)
        + 32_768;
    (num >> 16).min(255) as u8
}

/// Decodes a Baseline DCT JPEG (`.jpg` / `.jpeg`, up to 4K `4096x4096`) with area-averaged
/// streaming downsampling and bilinear 4:2:0/4:2:2 chroma upsampling.
pub fn decode_jpeg(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    decode_jpeg_inner(bytes, None)
}

/// Decodes a Baseline DCT JPEG into aspect-preserving box-filtered dimensions fitting within `(cap_w, cap_h)`.
pub fn decode_jpeg_to_dims(
    bytes: &[u8],
    cap_w: usize,
    cap_h: usize,
) -> Result<WallpaperImage, &'static str> {
    decode_jpeg_inner(bytes, Some((cap_w.max(1), cap_h.max(1))))
}

fn decode_jpeg_inner(
    bytes: &[u8],
    explicit_cap: Option<(usize, usize)>,
) -> Result<WallpaperImage, &'static str> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return Err("Invalid JPEG signature (expected SOI 0xFFD8)");
    }

    let mut quants = [[16u16; 64]; 4];
    // Pre-populate standard Annex-K Huffman tables so DHT-less AVI1/MP4 MJPEG frames decode natively.
    let mut dc_huffs = [
        JpegHuff::from_std(&STD_DC_Y_BITS, &STD_DC_Y_VALS),
        JpegHuff::from_std(&STD_DC_C_BITS, &STD_DC_C_VALS),
        JpegHuff::empty(),
        JpegHuff::empty(),
    ];
    let mut ac_huffs = [
        JpegHuff::from_std(&STD_AC_Y_BITS, &STD_AC_Y_VALS),
        JpegHuff::from_std(&STD_AC_C_BITS, &STD_AC_C_VALS),
        JpegHuff::empty(),
        JpegHuff::empty(),
    ];

    let mut width = 0usize;
    let mut height = 0usize;
    let mut comps: Vec<Component> = Vec::new();
    let mut restart_interval = 0usize;
    let mut pos = 2usize;
    let mut scan_start = None;

    while pos + 1 < bytes.len() {
        while pos < bytes.len() && bytes[pos] != 0xFF {
            pos += 1;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let marker = bytes[pos];
        pos += 1;

        if marker == 0xD9 {
            break; // EOI
        }
        if marker == 0x00 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            continue;
        }
        if pos + 2 > bytes.len() {
            return Err("Truncated JPEG marker length");
        }
        let seg_len = u16::from_be_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        if seg_len < 2 || pos + seg_len > bytes.len() {
            return Err("Invalid JPEG segment length");
        }
        let seg = &bytes[pos + 2..pos + seg_len];
        pos += seg_len;

        match marker {
            0xDB => {
                // DQT
                let mut p = 0usize;
                while p < seg.len() {
                    let pq_tq = seg[p];
                    p += 1;
                    let prec = pq_tq >> 4;
                    let tid = (pq_tq & 0x0F) as usize;
                    if tid >= 4 {
                        return Err("Invalid DQT table ID");
                    }
                    if prec == 0 {
                        if p + 64 > seg.len() {
                            return Err("Truncated 8-bit DQT");
                        }
                        for i in 0..64 {
                            quants[tid][ZIGZAG[i]] = seg[p + i].max(1) as u16;
                        }
                        p += 64;
                    } else if prec == 1 {
                        if p + 128 > seg.len() {
                            return Err("Truncated 16-bit DQT");
                        }
                        for i in 0..64 {
                            let v = u16::from_be_bytes([seg[p + i * 2], seg[p + i * 2 + 1]]);
                            quants[tid][ZIGZAG[i]] = v.max(1);
                        }
                        p += 128;
                    } else {
                        return Err("Unsupported DQT precision");
                    }
                }
            }
            0xC0 => {
                // SOF0 Baseline DCT
                if seg.len() < 6 {
                    return Err("Truncated SOF0");
                }
                let prec = seg[0];
                height = u16::from_be_bytes([seg[1], seg[2]]) as usize;
                width = u16::from_be_bytes([seg[3], seg[4]]) as usize;
                let nf = seg[5] as usize;
                if prec != 8 || width == 0 || height == 0 || width > 4096 || height > 4096 {
                    return Err("Unsupported JPEG dimensions or precision (max 4096x4096 8-bit)");
                }
                if (nf != 1 && nf != 3) || seg.len() < 6 + nf * 3 {
                    return Err("JPEG must be 1-channel grayscale or 3-channel YCbCr");
                }
                comps.clear();
                for i in 0..nf {
                    let off = 6 + i * 3;
                    let id = seg[off];
                    let hv = seg[off + 1];
                    let q_idx = (seg[off + 2] as usize).min(3);
                    let h_samp = ((hv >> 4) as usize).clamp(1, 2);
                    let v_samp = ((hv & 0x0F) as usize).clamp(1, 2);
                    comps.push(Component {
                        id,
                        h_samp,
                        v_samp,
                        q_idx,
                        dc_tbl: 0,
                        ac_tbl: 0,
                        dc_pred: 0,
                    });
                }
            }
            0xC2 => {
                return Err("Progressive JPEG (SOF2) not supported; use Baseline JPEG");
            }
            0xC4 => {
                // DHT
                let mut p = 0usize;
                while p < seg.len() {
                    if p + 17 > seg.len() {
                        return Err("Truncated DHT");
                    }
                    let tc_th = seg[p];
                    let tc = tc_th >> 4;
                    let th = (tc_th & 0x0F) as usize;
                    if th >= 4 || tc > 1 {
                        return Err("Invalid DHT class or ID");
                    }
                    let mut counts = [0u16; 16];
                    let mut total = 0usize;
                    for i in 0..16 {
                        counts[i] = seg[p + 1 + i] as u16;
                        total += counts[i] as usize;
                    }
                    p += 17;
                    if p + total > seg.len() {
                        return Err("Truncated DHT symbols");
                    }
                    let tbl = JpegHuff {
                        valid: true,
                        counts,
                        vals: seg[p..p + total].to_vec(),
                    };
                    p += total;
                    if tc == 0 {
                        dc_huffs[th] = tbl;
                    } else {
                        ac_huffs[th] = tbl;
                    }
                }
            }
            0xDD => {
                // DRI
                if seg.len() >= 2 {
                    restart_interval = u16::from_be_bytes([seg[0], seg[1]]) as usize;
                }
            }
            0xDA => {
                // SOS
                if seg.is_empty() || comps.is_empty() {
                    return Err("SOS before SOF0");
                }
                let ns = seg[0] as usize;
                if seg.len() < 1 + ns * 2 + 3 {
                    return Err("Truncated SOS");
                }
                for i in 0..ns {
                    let cid = seg[1 + i * 2];
                    let td_ta = seg[2 + i * 2];
                    if let Some(c) = comps.iter_mut().find(|c| c.id == cid) {
                        c.dc_tbl = ((td_ta >> 4) as usize).min(3);
                        c.ac_tbl = ((td_ta & 0x0F) as usize).min(3);
                    }
                }
                scan_start = Some(pos);
                break;
            }
            _ => {}
        }
    }

    let Some(scan_off) = scan_start else {
        return Err("Missing JPEG SOS scan data");
    };
    if width == 0 || height == 0 || comps.is_empty() {
        return Err("Missing JPEG SOF0 header");
    }

    let max_h = comps.iter().map(|c| c.h_samp).max().unwrap_or(1);
    let max_v = comps.iter().map(|c| c.v_samp).max().unwrap_or(1);
    let mcu_w = max_h * 8;
    let mcu_h = max_v * 8;
    let mcus_x = (width + mcu_w - 1) / mcu_w;
    let mcus_y = (height + mcu_h - 1) / mcu_h;

    let (out_w, out_h) = match explicit_cap {
        Some((cw, ch)) => {
            if width <= cw && height <= ch {
                (width, height)
            } else if (width as u64) * (ch as u64) >= (cw as u64) * (height as u64) {
                let ow = cw.max(1);
                let oh = (((height as u64) * (ow as u64)) / (width as u64).max(1)).max(1) as usize;
                (ow, oh.min(ch))
            } else {
                let oh = ch.max(1);
                let ow = (((width as u64) * (oh as u64)) / (height as u64).max(1)).max(1) as usize;
                (ow.min(cw), oh)
            }
        }
        None => wallpaper::target_dims_for(width, height),
    };
    let out_w = out_w.min(width).max(1);
    let out_h = out_h.min(height).max(1);
    let mut pixels = alloc::vec![Color::rgb(0, 0, 0); out_w.saturating_mul(out_h)];
    let is_downscale = out_w < width || out_h < height;

    let is_gray = comps.len() == 1;
    let (c0_h, c0_v) = (comps[0].h_samp, comps[0].v_samp);
    let (c1_h, c1_v) = if is_gray { (1, 1) } else { (comps[1].h_samp, comps[1].v_samp) };
    let (c2_h, c2_v) = if is_gray { (1, 1) } else { (comps[2].h_samp, comps[2].v_samp) };
    let y_stride = c0_h * 8;
    let is_444 = !is_gray && c0_h == max_h && c0_v == max_v && c1_h == max_h && c1_v == max_v && c2_h == max_h && c2_v == max_v;
    // Exact 2x2 box-filter fast path for 4K 4:2:0 -> FHD 1920x1080: averages each 2x2 luma quad directly with its 1x1 chroma sample
    let is_exact_2x_420 = !is_gray
        && c0_h == 2
        && c0_v == 2
        && c1_h == 1
        && c1_v == 1
        && c2_h == 1
        && c2_v == 1
        && width == out_w.saturating_mul(2)
        && height == out_h.saturating_mul(2);
    let use_strip_box = is_downscale && !is_exact_2x_420;

    // Area-averaged box-filter strip accumulators for general downscaling
    let mut src_to_ox: Vec<usize> = Vec::new();
    let mut src_to_oy: Vec<usize> = Vec::new();
    let mut strip_rows = 1usize;
    let mut acc_r: Vec<u32> = Vec::new();
    let mut acc_g: Vec<u32> = Vec::new();
    let mut acc_b: Vec<u32> = Vec::new();
    let mut acc_cnt: Vec<u32> = Vec::new();
    let mut flushed_oy = 0usize;

    if use_strip_box {
        src_to_ox.reserve(width);
        for sx in 0..width {
            let ox = (((sx as u64) * (out_w as u64)) / (width as u64)) as usize;
            src_to_ox.push(ox.min(out_w - 1));
        }
        src_to_oy.reserve(height);
        for sy in 0..height {
            let oy = (((sy as u64) * (out_h as u64)) / (height as u64)) as usize;
            src_to_oy.push(oy.min(out_h - 1));
        }
        strip_rows = (((mcu_h * out_h) / height.max(1)) + 4).max(4);
        let strip_len = strip_rows.saturating_mul(out_w);
        acc_r = alloc::vec![0u32; strip_len];
        acc_g = alloc::vec![0u32; strip_len];
        acc_b = alloc::vec![0u32; strip_len];
        acc_cnt = alloc::vec![0u32; strip_len];
    }

    let mut br = JpegBitReader::new(bytes, scan_off);
    let mut mcu_count = 0usize;
    // Per-MCU decoded component pixel planes (up to 16x16 per component)
    let mut comp_buf = [[128u8; 256]; 3];

    for my in 0..mcus_y {
        let y_base = my * mcu_h;
        let y_end = (y_base + mcu_h).min(height);

        for mx in 0..mcus_x {
            if restart_interval > 0 && mcu_count > 0 && (mcu_count % restart_interval) == 0 {
                br.consume_restart();
                for c in comps.iter_mut() {
                    c.dc_pred = 0;
                }
            }
            mcu_count += 1;

            for ci in 0..comps.len() {
                let h_s = comps[ci].h_samp;
                let v_s = comps[ci].v_samp;
                let q_idx = comps[ci].q_idx;
                let dc_t = comps[ci].dc_tbl;
                let ac_t = comps[ci].ac_tbl;
                let plane_w = h_s * 8;

                for bv in 0..v_s {
                    for bh in 0..h_s {
                        let mut coeff = [0i32; 64];
                        let dc_cat = dc_huffs[dc_t].decode(&mut br)?;
                        if dc_cat > 11 {
                            return Err("Invalid JPEG DC category");
                        }
                        let dc_diff = if dc_cat > 0 {
                            let bits = br.read_bits(dc_cat)?;
                            extend_sign(bits, dc_cat)
                        } else {
                            0
                        };
                        comps[ci].dc_pred += dc_diff;
                        coeff[0] = comps[ci].dc_pred * (quants[q_idx][0] as i32);

                        let mut k = 1usize;
                        let mut has_ac = false;
                        while k < 64 {
                            let sym = ac_huffs[ac_t].decode(&mut br)?;
                            if sym == 0x00 {
                                break; // EOB
                            }
                            let run = (sym >> 4) as usize;
                            let size = sym & 0x0F;
                            if sym == 0xF0 {
                                k += 16;
                                continue;
                            }
                            k += run;
                            if k >= 64 {
                                break;
                            }
                            let val = if size > 0 {
                                let bits = br.read_bits(size)?;
                                extend_sign(bits, size)
                            } else {
                                0
                            };
                            if val != 0 {
                                let zz = ZIGZAG[k];
                                coeff[zz] = val * (quants[q_idx][zz] as i32);
                                has_ac = true;
                            }
                            k += 1;
                        }

                        let mut block_px = [0u8; 64];
                        idct_8x8(&coeff, has_ac, &mut block_px);
                        for py in 0..8usize {
                            let dst_row = (bv * 8 + py) * plane_w + bh * 8;
                            let src_row = py * 8;
                            comp_buf[ci][dst_row..dst_row + 8]
                                .copy_from_slice(&block_px[src_row..src_row + 8]);
                        }
                    }
                }
            }

            let x_base = mx * mcu_w;
            let x_end = (x_base + mcu_w).min(width);
            let h_lim = y_end.saturating_sub(y_base);
            let w_lim = x_end.saturating_sub(x_base);

            if is_exact_2x_420 {
                let oy_base = my * 8;
                let ox_base = mx * 8;
                let cy_lim = (h_lim / 2).min(out_h.saturating_sub(oy_base));
                let cx_lim = (w_lim / 2).min(out_w.saturating_sub(ox_base));
                for cy in 0..cy_lim {
                    let yrow0 = (cy * 2) * 16;
                    let yrow1 = yrow0 + 16;
                    let crow = cy * 8;
                    let drow = (oy_base + cy) * out_w + ox_base;
                    for cx in 0..cx_lim {
                        let lx = cx * 2;
                        let y_avg = ((comp_buf[0][yrow0 + lx] as u32
                            + comp_buf[0][yrow0 + lx + 1] as u32
                            + comp_buf[0][yrow1 + lx] as u32
                            + comp_buf[0][yrow1 + lx + 1] as u32
                            + 2)
                            >> 2) as u8;
                        let cb = comp_buf[1][crow + cx];
                        let cr = comp_buf[2][crow + cx];
                        pixels[drow + cx] = ycbcr_to_rgb(y_avg, cb, cr);
                    }
                }
            } else if use_strip_box {
                for ly in 0..h_lim {
                    let sy = y_base + ly;
                    let oy = src_to_oy[sy];
                    let row_slot = (oy % strip_rows) * out_w;
                    let y_r0 = ((ly * c0_v) / max_v) * y_stride;
                    for lx in 0..w_lim {
                        let yv = comp_buf[0][y_r0 + (lx * c0_h) / max_h];
                        let col = if is_gray {
                            Color::rgb(yv, yv, yv)
                        } else if is_444 {
                            let idx = y_r0 + lx;
                            ycbcr_to_rgb(yv, comp_buf[1][idx], comp_buf[2][idx])
                        } else {
                            let cb = sample_chroma_bilinear(
                                &comp_buf[1], c1_h, c1_v, max_h, max_v, lx, ly,
                            );
                            let cr = sample_chroma_bilinear(
                                &comp_buf[2], c2_h, c2_v, max_h, max_v, lx, ly,
                            );
                            ycbcr_to_rgb(yv, cb, cr)
                        };
                        let slot = row_slot + src_to_ox[x_base + lx];
                        acc_r[slot] += col.r as u32;
                        acc_g[slot] += col.g as u32;
                        acc_b[slot] += col.b as u32;
                        acc_cnt[slot] += 1;
                    }
                }
            } else {
                for ly in 0..h_lim {
                    let dst_row = (y_base + ly) * out_w + x_base;
                    let y_r0 = ((ly * c0_v) / max_v) * y_stride;
                    for lx in 0..w_lim {
                        let yv = comp_buf[0][y_r0 + (lx * c0_h) / max_h];
                        let col = if is_gray {
                            Color::rgb(yv, yv, yv)
                        } else if is_444 {
                            let idx = y_r0 + lx;
                            ycbcr_to_rgb(yv, comp_buf[1][idx], comp_buf[2][idx])
                        } else {
                            let cb = sample_chroma_bilinear(
                                &comp_buf[1], c1_h, c1_v, max_h, max_v, lx, ly,
                            );
                            let cr = sample_chroma_bilinear(
                                &comp_buf[2], c2_h, c2_v, max_h, max_v, lx, ly,
                            );
                            ycbcr_to_rgb(yv, cb, cr)
                        };
                        pixels[dst_row + lx] = col;
                    }
                }
            }
        }

        if use_strip_box {
            let flush_until = if y_end >= height {
                out_h
            } else {
                src_to_oy[y_end]
            };
            while flushed_oy < flush_until {
                let row_slot = (flushed_oy % strip_rows) * out_w;
                let dst_row = flushed_oy * out_w;
                for ox in 0..out_w {
                    let slot = row_slot + ox;
                    let cnt = acc_cnt[slot];
                    if cnt > 0 {
                        let half = cnt >> 1;
                        let r = ((acc_r[slot] + half) / cnt).min(255) as u8;
                        let g = ((acc_g[slot] + half) / cnt).min(255) as u8;
                        let b = ((acc_b[slot] + half) / cnt).min(255) as u8;
                        pixels[dst_row + ox] = Color::rgb(r, g, b);
                        acc_r[slot] = 0;
                        acc_g[slot] = 0;
                        acc_b[slot] = 0;
                        acc_cnt[slot] = 0;
                    }
                }
                flushed_oy += 1;
            }
        }
    }

    Ok(WallpaperImage {
        width: out_w,
        height: out_h,
        src_width: width,
        src_height: height,
        format: "JPEG",
        pixels,
    })
}

// ============================================================================
// Pure-Integer Baseline JPEG Encoder (Standard Annex K JFIF)
// ============================================================================

struct EncHuff {
    codes: [u16; 256],
    lens: [u8; 256],
}

impl EncHuff {
    fn build(bits: &[u8; 16], vals: &[u8]) -> Self {
        let mut codes = [0u16; 256];
        let mut lens = [0u8; 256];
        let mut code = 0u16;
        let mut vi = 0usize;
        for (b_idx, &cnt) in bits.iter().enumerate() {
            let len = (b_idx + 1) as u8;
            for _ in 0..cnt {
                if vi < vals.len() {
                    let sym = vals[vi] as usize;
                    codes[sym] = code;
                    lens[sym] = len;
                    vi += 1;
                }
                code = code.wrapping_add(1);
            }
            code <<= 1;
        }
        Self { codes, lens }
    }
}

struct JpegBitWriter {
    out: Vec<u8>,
    bit_buf: u32,
    bit_cnt: u8,
}

impl JpegBitWriter {
    fn new(cap: usize) -> Self {
        Self {
            out: Vec::with_capacity(cap),
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    #[inline]
    fn write_bits(&mut self, val: u16, n: u8) {
        if n == 0 {
            return;
        }
        let mask = (1u32 << n) - 1;
        self.bit_buf = (self.bit_buf << n) | ((val as u32) & mask);
        self.bit_cnt += n;
        while self.bit_cnt >= 8 {
            self.bit_cnt -= 8;
            let byte = ((self.bit_buf >> self.bit_cnt) & 0xFF) as u8;
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0x00); // byte stuffing
            }
        }
    }

    fn flush(&mut self) {
        if self.bit_cnt > 0 {
            let pad = 8 - self.bit_cnt;
            self.write_bits((1u16 << pad) - 1, pad);
        }
    }
}

#[inline]
fn rgb_to_ycbcr(c: Color) -> (i32, i32, i32) {
    let r = c.r as i32;
    let g = c.g as i32;
    let b = c.b as i32;
    let y = ((77 * r + 150 * g + 29 * b + 128) >> 8) - 128;
    let cb = (-43 * r - 85 * g + 128 * b + 128) >> 8;
    let cr = (128 * r - 107 * g - 21 * b + 128) >> 8;
    (y.clamp(-128, 127), cb.clamp(-128, 127), cr.clamp(-128, 127))
}

#[inline]
fn category_and_bits(v: i32) -> (u8, u16) {
    if v == 0 {
        return (0, 0);
    }
    let abs_v = v.unsigned_abs();
    let cat = (32 - abs_v.leading_zeros()) as u8;
    let bits = if v > 0 {
        v as u16
    } else {
        (v + ((1i32 << cat) - 1)) as u16
    };
    (cat, bits)
}

fn fdct_8x8(spatial: &[i32; 64], out: &mut [i32; 64]) {
    let mut tmp = [0i32; 64];
    for y in 0..8usize {
        let row = y * 8;
        for u in 0..8usize {
            let mut sum = 0i32;
            for x in 0..8usize {
                sum += spatial[row + x] * DCT_BASIS[u][x];
            }
            tmp[row + u] = (sum + 256) >> 9;
        }
    }
    for u in 0..8usize {
        for v in 0..8usize {
            let mut sum = 0i32;
            for y in 0..8usize {
                sum += tmp[y * 8 + u] * DCT_BASIS[v][y];
            }
            out[v * 8 + u] = (sum + 16_384) >> 15;
        }
    }
}

fn write_jfif_headers(out: &mut Vec<u8>, w: usize, h: usize, subsampling_420: bool) {
    // SOI
    out.extend_from_slice(&[0xFF, 0xD8]);
    // APP0 JFIF
    out.extend_from_slice(&[
        0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0x01, 0x00, 0x00, 0x01, 0x00,
        0x01, 0x00, 0x00,
    ]);
    // DQT 0 (Y) & DQT 1 (C)
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x00]);
    for &zz in &ZIGZAG {
        out.push(STD_QUANT_Y[zz]);
    }
    out.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x01]);
    for &zz in &ZIGZAG {
        out.push(STD_QUANT_C[zz]);
    }
    // SOF0
    let y_hv = if subsampling_420 { 0x22u8 } else { 0x11u8 };
    out.extend_from_slice(&[0xFF, 0xC0, 0x00, 17, 8]);
    out.extend_from_slice(&(h as u16).to_be_bytes());
    out.extend_from_slice(&(w as u16).to_be_bytes());
    out.extend_from_slice(&[3, 1, y_hv, 0, 2, 0x11, 1, 3, 0x11, 1]);

    // DHT helper
    let push_dht = |dst: &mut Vec<u8>, info: u8, bits: &[u8; 16], vals: &[u8]| {
        let len = (2 + 1 + 16 + vals.len()) as u16;
        dst.extend_from_slice(&[0xFF, 0xC4]);
        dst.extend_from_slice(&len.to_be_bytes());
        dst.push(info);
        dst.extend_from_slice(bits);
        dst.extend_from_slice(vals);
    };
    push_dht(out, 0x00, &STD_DC_Y_BITS, &STD_DC_Y_VALS);
    push_dht(out, 0x10, &STD_AC_Y_BITS, &STD_AC_Y_VALS);
    push_dht(out, 0x01, &STD_DC_C_BITS, &STD_DC_C_VALS);
    push_dht(out, 0x11, &STD_AC_C_BITS, &STD_AC_C_VALS);

    // SOS
    out.extend_from_slice(&[0xFF, 0xDA, 0x00, 12, 3, 1, 0x00, 2, 0x11, 3, 0x11, 0x00, 0x3F, 0x00]);
}

#[allow(dead_code)]
#[inline]
fn encode_dc_only_block(
    bw: &mut JpegBitWriter,
    dc_q: i32,
    dc_pred: &mut i32,
    dc_h: &EncHuff,
    ac_h: &EncHuff,
) {
    let diff = dc_q - *dc_pred;
    *dc_pred = dc_q;
    let (cat, bits) = category_and_bits(diff);
    bw.write_bits(dc_h.codes[cat as usize], dc_h.lens[cat as usize]);
    bw.write_bits(bits, cat);
    // EOB (0x00)
    bw.write_bits(ac_h.codes[0], ac_h.lens[0]);
}

fn encode_full_block(
    bw: &mut JpegBitWriter,
    spatial: &[i32; 64],
    quant: &[u8; 64],
    dc_pred: &mut i32,
    dc_h: &EncHuff,
    ac_h: &EncHuff,
) {
    let mut dct = [0i32; 64];
    fdct_8x8(spatial, &mut dct);

    let q0 = quant[0] as i32;
    let dc_q = if dct[0] >= 0 {
        (dct[0] + q0 / 2) / q0
    } else {
        (dct[0] - q0 / 2) / q0
    };
    let diff = dc_q - *dc_pred;
    *dc_pred = dc_q;
    let (cat, bits) = category_and_bits(diff);
    bw.write_bits(dc_h.codes[cat as usize], dc_h.lens[cat as usize]);
    bw.write_bits(bits, cat);

    let mut zero_run = 0u8;
    for k in 1..64usize {
        let zz = ZIGZAG[k];
        let qk = quant[zz] as i32;
        let qv = if dct[zz] >= 0 {
            (dct[zz] + qk / 2) / qk
        } else {
            (dct[zz] - qk / 2) / qk
        };
        if qv == 0 {
            zero_run += 1;
        } else {
            while zero_run >= 16 {
                bw.write_bits(ac_h.codes[0xF0], ac_h.lens[0xF0]);
                zero_run -= 16;
            }
            let (c, b) = category_and_bits(qv);
            let sym = ((zero_run << 4) | c) as usize;
            bw.write_bits(ac_h.codes[sym], ac_h.lens[sym]);
            bw.write_bits(b, c);
            zero_run = 0;
        }
    }
    if zero_run > 0 {
        bw.write_bits(ac_h.codes[0x00], ac_h.lens[0x00]);
    }
}

/// Encodes RGB `pixels` (`w x h`) into a standard Baseline 4:4:4 JFIF `.jpg` byte stream.
pub fn encode_jpeg_baseline(w: usize, h: usize, pixels: &[Color]) -> Vec<u8> {
    let mut bw = JpegBitWriter::new((w * h) / 2 + 1024);
    write_jfif_headers(&mut bw.out, w, h, false);

    let dc_y = EncHuff::build(&STD_DC_Y_BITS, &STD_DC_Y_VALS);
    let ac_y = EncHuff::build(&STD_AC_Y_BITS, &STD_AC_Y_VALS);
    let dc_c = EncHuff::build(&STD_DC_C_BITS, &STD_DC_C_VALS);
    let ac_c = EncHuff::build(&STD_AC_C_BITS, &STD_AC_C_VALS);

    let mut pred_y = 0i32;
    let mut pred_cb = 0i32;
    let mut pred_cr = 0i32;

    let bx_cnt = (w + 7) / 8;
    let by_cnt = (h + 7) / 8;
    for by in 0..by_cnt {
        for bx in 0..bx_cnt {
            let mut blk_y = [0i32; 64];
            let mut blk_cb = [0i32; 64];
            let mut blk_cr = [0i32; 64];
            for py in 0..8usize {
                let sy = (by * 8 + py).min(h - 1);
                for px in 0..8usize {
                    let sx = (bx * 8 + px).min(w - 1);
                    let (y, cb, cr) = rgb_to_ycbcr(pixels[sy * w + sx]);
                    blk_y[py * 8 + px] = y;
                    blk_cb[py * 8 + px] = cb;
                    blk_cr[py * 8 + px] = cr;
                }
            }
            encode_full_block(&mut bw, &blk_y, &STD_QUANT_Y, &mut pred_y, &dc_y, &ac_y);
            encode_full_block(&mut bw, &blk_cb, &STD_QUANT_C, &mut pred_cb, &dc_c, &ac_c);
            encode_full_block(&mut bw, &blk_cr, &STD_QUANT_C, &mut pred_cr, &dc_c, &ac_c);
        }
    }
    bw.flush();
    bw.out.extend_from_slice(&[0xFF, 0xD9]);
    bw.out
}

/// Generates a standards-compliant **`3840x2160` (4K UHD)** Baseline 4:2:0 JFIF `.jpg` photo
/// from a `480x270` macroblock-grid painting (compact ~130 KiB file, decodes fast in 4K).
#[allow(dead_code)]
pub fn encode_jpeg_4k_from_grid(grid_480x270: &[Color]) -> Vec<u8> {
    let w = 3840usize;
    let h = 2160usize;
    let gw = 480usize;
    let gh = 270usize;
    let mut bw = JpegBitWriter::new(160 * 1024);
    write_jfif_headers(&mut bw.out, w, h, true);

    let dc_y = EncHuff::build(&STD_DC_Y_BITS, &STD_DC_Y_VALS);
    let ac_y = EncHuff::build(&STD_AC_Y_BITS, &STD_AC_Y_VALS);
    let dc_c = EncHuff::build(&STD_DC_C_BITS, &STD_DC_C_VALS);
    let ac_c = EncHuff::build(&STD_AC_C_BITS, &STD_AC_C_VALS);

    let mut pred_y = 0i32;
    let mut pred_cb = 0i32;
    let mut pred_cr = 0i32;
    let qy = STD_QUANT_Y[0] as i32;
    let qc = STD_QUANT_C[0] as i32;

    for my in 0..(gh / 2) {
        for mx in 0..(gw / 2) {
            let mut cb_sum = 0i32;
            let mut cr_sum = 0i32;
            for bv in 0..2usize {
                for bh in 0..2usize {
                    let c = grid_480x270[(my * 2 + bv) * gw + (mx * 2 + bh)];
                    let (y, cb, cr) = rgb_to_ycbcr(c);
                    // DC coefficient for constant 8x8 block is `y * 8`
                    let y_dc = (y * 8 + if y >= 0 { qy / 2 } else { -qy / 2 }) / qy;
                    encode_dc_only_block(&mut bw, y_dc, &mut pred_y, &dc_y, &ac_y);
                    cb_sum += cb;
                    cr_sum += cr;
                }
            }
            let cb_avg = cb_sum / 4;
            let cr_avg = cr_sum / 4;
            let cb_dc = (cb_avg * 8 + if cb_avg >= 0 { qc / 2 } else { -qc / 2 }) / qc;
            let cr_dc = (cr_avg * 8 + if cr_avg >= 0 { qc / 2 } else { -qc / 2 }) / qc;
            encode_dc_only_block(&mut bw, cb_dc, &mut pred_cb, &dc_c, &ac_c);
            encode_dc_only_block(&mut bw, cr_dc, &mut pred_cr, &dc_c, &ac_c);
        }
    }
    bw.flush();
    bw.out.extend_from_slice(&[0xFF, 0xD9]);
    bw.out
}

/// Runs a pure-integer JPEG encode -> decode self-test at boot.
pub fn self_test() -> bool {
    let mut src = Vec::with_capacity(16 * 16);
    for y in 0..16usize {
        for x in 0..16usize {
            src.push(Color::rgb(
                (x * 16) as u8,
                (y * 16) as u8,
                ((x + y) * 8) as u8,
            ));
        }
    }
    let jpg = encode_jpeg_baseline(16, 16, &src);
    let Ok(dec) = decode_jpeg(&jpg) else {
        return false;
    };
    if dec.width != 16 || dec.height != 16 || dec.src_width != 16 || dec.src_height != 16 {
        return false;
    }
    // Verify corner colors stayed closely faithful after DCT quantization
    let c0 = dec.pixels[0];
    let c1 = dec.pixels[15 * 16 + 15];
    c0.r < 32 && c0.g < 32 && c1.r > 200 && c1.g > 200
}

/// Verifies `v77.0.0` box-filter area downsampling (zero checkerboard aliasing) and
/// bilinear 4:2:0 chroma upsampling (smooth intermediate chroma values).
pub fn jpeg_v65_quality_selftest() -> bool {
    // 1. Box-filter anti-aliasing check: 16x16 high-contrast 2x2 striped blocks -> 8x8 averages to mid-gray
    let mut stripe = Vec::with_capacity(16 * 16);
    for y in 0..16usize {
        for x in 0..16usize {
            let v = if ((x + y) & 1) == 0 { 220u8 } else { 36u8 };
            stripe.push(Color::rgb(v, v, v));
        }
    }
    let jpg = encode_jpeg_baseline(16, 16, &stripe);
    let box_ok = match decode_jpeg_to_dims(&jpg, 8, 8) {
        Ok(img) if img.width == 8 && img.height == 8 => {
            let mid = img.pixels[4 * 8 + 4];
            (96..=160).contains(&mid.r)
                && (96..=160).contains(&mid.g)
                && (96..=160).contains(&mid.b)
        }
        _ => false,
    };

    // 2. Bilinear 4:2:0 chroma upsampling check: step from 40 to 200 across x=0..1 -> smooth 80 & 160 transitions
    let mut plane = [40u8; 256];
    for y in 0..8usize {
        for x in 1..8usize {
            plane[y * 8 + x] = 200;
        }
    }
    let s0 = sample_chroma_bilinear(&plane, 1, 1, 2, 2, 0, 0);
    let s1 = sample_chroma_bilinear(&plane, 1, 1, 2, 2, 1, 0);
    let s2 = sample_chroma_bilinear(&plane, 1, 1, 2, 2, 2, 0);
    let s3 = sample_chroma_bilinear(&plane, 1, 1, 2, 2, 3, 0);
    let chroma_ok = s0 == 40 && s1 == 80 && s2 == 160 && s3 == 200;

    box_ok && chroma_ok
}
