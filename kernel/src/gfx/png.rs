use alloc::vec::Vec;

use crate::gfx::color::Color;
use crate::gfx::wallpaper::{self, WallpaperImage};

const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

fn crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

fn crc32(data: &[u8]) -> u32 {
    !crc32_update(0xFFFF_FFFF, data)
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn push_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(tag);
    out.extend_from_slice(data);
    let mut crc = crc32_update(0xFFFF_FFFF, tag);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

/// Encodes `w x h` RGB `Color` pixels into an uncompressed-DEFLATE standard PNG byte buffer.
pub fn encode_png_rgb(w: usize, h: usize, pixels: &[Color]) -> Vec<u8> {
    let row_bytes = 1 + w * 3;
    let raw_len = row_bytes * h;
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..h {
        raw.push(0); // filter None
        let row_off = y * w;
        for x in 0..w {
            let c = pixels.get(row_off + x).copied().unwrap_or(Color::rgb(0, 0, 0));
            raw.push(c.r);
            raw.push(c.g);
            raw.push(c.b);
        }
    }

    let mut zlib = Vec::with_capacity(raw.len() + 64);
    zlib.push(0x78); // CM=8 (DEFLATE), CINFO=7 (32K)
    zlib.push(0x01); // FCHECK passes: (0x7801 % 31 == 0)
    let mut pos = 0usize;
    if raw.is_empty() {
        zlib.push(0x01);
        zlib.extend_from_slice(&0u16.to_le_bytes());
        zlib.extend_from_slice(&0xFFFFu16.to_le_bytes());
    } else {
        while pos < raw.len() {
            let chunk_len = (raw.len() - pos).min(65535);
            let is_last = pos + chunk_len == raw.len();
            zlib.push(if is_last { 0x01 } else { 0x00 });
            let len16 = chunk_len as u16;
            zlib.extend_from_slice(&len16.to_le_bytes());
            zlib.extend_from_slice(&(!len16).to_le_bytes());
            zlib.extend_from_slice(&raw[pos..pos + chunk_len]);
            pos += chunk_len;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(2); // color type 2: Truecolor RGB
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace

    let mut out = Vec::with_capacity(8 + 25 + zlib.len() + 24);
    out.extend_from_slice(&PNG_SIG);
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &zlib);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_buf: u64,
    bit_cnt: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    #[inline]
    fn ensure(&mut self, n: u8) -> Result<(), &'static str> {
        while self.bit_cnt < n {
            if self.byte_pos >= self.data.len() {
                return Err("Unexpected EOF in DEFLATE stream");
            }
            self.bit_buf |= (self.data[self.byte_pos] as u64) << self.bit_cnt;
            self.byte_pos += 1;
            self.bit_cnt += 8;
        }
        Ok(())
    }

    #[inline]
    fn read_bits(&mut self, n: u8) -> Result<u32, &'static str> {
        if n == 0 {
            return Ok(0);
        }
        self.ensure(n)?;
        let mask = (1u64 << n) - 1;
        let val = (self.bit_buf & mask) as u32;
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let discard = self.bit_cnt & 7;
        self.bit_buf >>= discard;
        self.bit_cnt -= discard;
    }

    fn read_aligned_u16(&mut self) -> Result<u16, &'static str> {
        self.align_byte();
        let lo = self.read_bits(8)? as u16;
        let hi = self.read_bits(8)? as u16;
        Ok(lo | (hi << 8))
    }

    fn read_aligned_bytes(&mut self, len: usize, out: &mut Vec<u8>) -> Result<(), &'static str> {
        self.align_byte();
        let mut left = len;
        while left > 0 && self.bit_cnt >= 8 {
            out.push((self.bit_buf & 0xFF) as u8);
            self.bit_buf >>= 8;
            self.bit_cnt -= 8;
            left -= 1;
        }
        if self.byte_pos.saturating_add(left) > self.data.len() {
            return Err("Truncated stored DEFLATE block");
        }
        out.extend_from_slice(&self.data[self.byte_pos..self.byte_pos + left]);
        self.byte_pos += left;
        Ok(())
    }
}

struct HuffTable {
    counts: [u16; 16],
    syms: Vec<u16>,
}

impl HuffTable {
    fn from_lengths(lengths: &[u8]) -> Result<Self, &'static str> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if (l as usize) >= 16 {
                return Err("Invalid Huffman code length");
            }
            if l > 0 {
                counts[l as usize] += 1;
            }
        }
        let mut offs = [0u16; 16];
        let mut total = 0u16;
        for bits in 1..16 {
            offs[bits] = total;
            total = total.saturating_add(counts[bits]);
        }
        let mut syms = alloc::vec![0u16; total as usize];
        for (sym, &l) in lengths.iter().enumerate() {
            if l > 0 {
                let idx = offs[l as usize] as usize;
                if idx < syms.len() {
                    syms[idx] = sym as u16;
                }
                offs[l as usize] += 1;
            }
        }
        Ok(Self { counts, syms })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, &'static str> {
        let mut code: i32 = 0;
        let mut first: i32 = 0;
        let mut index: i32 = 0;
        for len in 1..16 {
            let bit = br.read_bits(1)? as i32;
            code |= bit;
            let count = self.counts[len] as i32;
            if code - count < first {
                let slot = (index + (code - first)) as usize;
                return self.syms.get(slot).copied().ok_or("Corrupt Huffman symbol");
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err("Invalid Huffman code")
    }
}

fn fixed_tables() -> Result<(HuffTable, HuffTable), &'static str> {
    let mut lit = alloc::vec![0u8; 288];
    for i in 0..=143 {
        lit[i] = 8;
    }
    for i in 144..=255 {
        lit[i] = 9;
    }
    for i in 256..=279 {
        lit[i] = 7;
    }
    for i in 280..=287 {
        lit[i] = 8;
    }
    let dist = alloc::vec![5u8; 32];
    Ok((HuffTable::from_lengths(&lit)?, HuffTable::from_lengths(&dist)?))
}

fn dynamic_tables(br: &mut BitReader<'_>) -> Result<(HuffTable, HuffTable), &'static str> {
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];
    let hlit = (br.read_bits(5)? as usize) + 257;
    let hdist = (br.read_bits(5)? as usize) + 1;
    let hclen = (br.read_bits(4)? as usize) + 4;
    if hlit > 286 || hdist > 30 {
        return Err("Invalid DEFLATE dynamic header counts");
    }
    let mut cl_lens = [0u8; 19];
    for i in 0..hclen {
        cl_lens[CL_ORDER[i]] = br.read_bits(3)? as u8;
    }
    let cl_tbl = HuffTable::from_lengths(&cl_lens)?;
    let total = hlit + hdist;
    let mut lens = Vec::with_capacity(total);
    while lens.len() < total {
        let sym = cl_tbl.decode(br)? as usize;
        if sym < 16 {
            lens.push(sym as u8);
        } else if sym == 16 {
            let prev = *lens.last().ok_or("DEFLATE repeat with empty previous")?;
            let rep = 3 + (br.read_bits(2)? as usize);
            for _ in 0..rep {
                if lens.len() < total {
                    lens.push(prev);
                }
            }
        } else if sym == 17 {
            let rep = 3 + (br.read_bits(3)? as usize);
            for _ in 0..rep {
                if lens.len() < total {
                    lens.push(0);
                }
            }
        } else {
            let rep = 11 + (br.read_bits(7)? as usize);
            for _ in 0..rep {
                if lens.len() < total {
                    lens.push(0);
                }
            }
        }
    }
    let lit = HuffTable::from_lengths(&lens[..hlit])?;
    let dist = HuffTable::from_lengths(&lens[hlit..])?;
    Ok((lit, dist))
}

fn inflate_huffman(
    br: &mut BitReader<'_>,
    lit_tbl: &HuffTable,
    dist_tbl: &HuffTable,
    out: &mut Vec<u8>,
    max_out: usize,
) -> Result<(), &'static str> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];

    loop {
        let sym = lit_tbl.decode(br)? as usize;
        if sym < 256 {
            if out.len() >= max_out {
                return Err("Inflated image exceeds limit");
            }
            out.push(sym as u8);
        } else if sym == 256 {
            break;
        } else {
            let lidx = sym.checked_sub(257).filter(|&i| i < 29).ok_or("Bad length sym")?;
            let length = (LEN_BASE[lidx] as usize) + (br.read_bits(LEN_EXTRA[lidx])? as usize);
            let dsym = dist_tbl.decode(br)? as usize;
            if dsym >= 30 {
                return Err("Bad distance sym");
            }
            let dist = (DIST_BASE[dsym] as usize) + (br.read_bits(DIST_EXTRA[dsym])? as usize);
            if dist == 0 || dist > out.len() {
                return Err("Invalid LZ77 back-reference distance");
            }
            if out.len().saturating_add(length) > max_out {
                return Err("Inflated image exceeds limit");
            }
            for _ in 0..length {
                let b = out[out.len() - dist];
                out.push(b);
            }
        }
    }
    Ok(())
}

/// Decompresses a zlib-framed RFC 1950 DEFLATE stream.
pub fn inflate_zlib(zlib: &[u8], expected_len: usize) -> Result<Vec<u8>, &'static str> {
    if zlib.len() < 6 {
        return Err("Truncated zlib stream");
    }
    let cmf = zlib[0];
    let flg = zlib[1];
    if (cmf & 0x0F) != 8 || (((cmf as u16) << 8 | flg as u16) % 31) != 0 {
        return Err("Unsupported zlib compression header");
    }
    let mut start = 2usize;
    if (flg & 0x20) != 0 {
        start += 4;
    }
    if start >= zlib.len() {
        return Err("Invalid zlib payload offset");
    }

    let mut br = BitReader::new(&zlib[start..]);
    let init_cap = zlib
        .len()
        .saturating_mul(4)
        .max(256)
        .min(expected_len)
        .min(262_144);
    let mut out = Vec::with_capacity(init_cap);
    let max_out = expected_len.saturating_add(4096);

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let len = br.read_aligned_u16()? as usize;
                let nlen = br.read_aligned_u16()?;
                if (len as u16) != !nlen {
                    return Err("Corrupt stored DEFLATE block length");
                }
                if out.len().saturating_add(len) > max_out {
                    return Err("Inflated image exceeds limit");
                }
                br.read_aligned_bytes(len, &mut out)?;
            }
            1 => {
                let (lit, dist) = fixed_tables()?;
                inflate_huffman(&mut br, &lit, &dist, &mut out, max_out)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut br)?;
                inflate_huffman(&mut br, &lit, &dist, &mut out, max_out)?;
            }
            _ => return Err("Reserved DEFLATE block type"),
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

/// Decompresses a raw RFC 1951 DEFLATE stream (without zlib/gzip framing).
pub fn inflate_raw(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    let mut br = BitReader::new(data);
    let mut out = Vec::new();
    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let len = br.read_aligned_u16()? as usize;
                let nlen = br.read_aligned_u16()?;
                if (len as u16) != !nlen {
                    return Err("Corrupt stored DEFLATE block length");
                }
                if out.len().saturating_add(len) > max_out {
                    return Err("Inflated data exceeds limit");
                }
                br.read_aligned_bytes(len, &mut out)?;
            }
            1 => {
                let (lit, dist) = fixed_tables()?;
                inflate_huffman(&mut br, &lit, &dist, &mut out, max_out)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut br)?;
                inflate_huffman(&mut br, &lit, &dist, &mut out, max_out)?;
            }
            _ => return Err("Reserved DEFLATE block type"),
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

/// Decompresses an RFC 1952 GZIP (`1F 8B 08`) stream and verifies its IEEE CRC32 trailer.
pub fn decompress_gzip(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    if data.len() < 18 || data[0] != 0x1F || data[1] != 0x8B || data[2] != 0x08 {
        return Err("Invalid GZIP header");
    }
    let flg = data[3];
    let mut pos = 10usize;
    if (flg & 0x04) != 0 {
        if pos + 2 > data.len() {
            return Err("Truncated GZIP FEXTRA");
        }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos = pos.checked_add(2 + xlen).ok_or("GZIP FEXTRA overflow")?;
    }
    if (flg & 0x08) != 0 {
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if (flg & 0x10) != 0 {
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        pos += 1;
    }
    if (flg & 0x02) != 0 {
        pos = pos.saturating_add(2);
    }
    if pos.saturating_add(8) > data.len() {
        return Err("Truncated GZIP payload");
    }
    let trailer_off = data.len() - 8;
    let plain = inflate_raw(&data[pos..trailer_off], max_out)?;
    let expected_crc = u32::from_le_bytes([
        data[trailer_off],
        data[trailer_off + 1],
        data[trailer_off + 2],
        data[trailer_off + 3],
    ]);
    if crc32(&plain) != expected_crc {
        return Err("GZIP CRC32 mismatch");
    }
    Ok(plain)
}

/// Decompresses an RFC 1952 GZIP (`1F 8B 08`) stream up to `max_out` bytes.
pub fn inflate_gzip(data: &[u8], max_out: usize) -> Result<Vec<u8>, &'static str> {
    decompress_gzip(data, max_out)
}

#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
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

/// Decoded PNG image preserving straight RGB channels alongside an 8-bit alpha mask.
#[derive(Clone)]
pub struct RgbaImage {
    pub width: usize,
    pub height: usize,
    pub src_width: usize,
    pub src_height: usize,
    pub pixels: Vec<Color>,
    pub alpha: Vec<u8>,
}

struct PngTrns {
    gray: Option<u16>,
    rgb: Option<(u16, u16, u16)>,
    palette_alpha: Vec<u8>,
}

struct ParsedPng {
    width: usize,
    height: usize,
    color_type: u8,
    bpp: usize,
    stride: usize,
    palette: Vec<Color>,
    trns: PngTrns,
    raw: Vec<u8>,
}

fn parse_png_chunks(bytes: &[u8]) -> Result<ParsedPng, &'static str> {
    if bytes.len() < 33 || bytes[0..8] != PNG_SIG {
        return Err("Invalid PNG signature");
    }
    let mut pos = 8usize;
    let mut width = 0usize;
    let mut height = 0usize;
    let mut color_type = 0u8;
    let mut saw_ihdr = false;
    let mut palette: Vec<Color> = Vec::new();
    let mut trns_raw: Vec<u8> = Vec::new();
    let mut idat: Vec<u8> = Vec::new();

    while pos + 12 <= bytes.len() {
        let len =
            u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
                as usize;
        let tag = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(len).ok_or("PNG chunk overflow")?;
        if data_end + 4 > bytes.len() {
            return Err("Truncated PNG chunk");
        }
        let payload = &bytes[data_start..data_end];
        let _expected_crc = crc32(&bytes[pos + 4..data_end]);
        pos = data_end + 4;

        match tag {
            b"IHDR" => {
                if payload.len() != 13 {
                    return Err("Invalid IHDR chunk length");
                }
                width =
                    u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
                height =
                    u32::from_be_bytes([payload[4], payload[5], payload[6], payload[7]]) as usize;
                let bit_depth = payload[8];
                color_type = payload[9];
                let comp = payload[10];
                let filt = payload[11];
                let interlace = payload[12];
                if width == 0 || height == 0 || width > 4096 || height > 4096 {
                    return Err("Unsupported PNG dimensions");
                }
                if bit_depth != 8 || comp != 0 || filt != 0 || interlace != 0 {
                    return Err("PNG must be 8-bit non-interlaced");
                }
                if !matches!(color_type, 0 | 2 | 3 | 4 | 6) {
                    return Err("Unsupported PNG color type");
                }
                saw_ihdr = true;
            }
            b"PLTE" => {
                if payload.len() % 3 != 0 {
                    return Err("Invalid PLTE chunk");
                }
                palette.clear();
                for ch in payload.chunks_exact(3) {
                    palette.push(Color::rgb(ch[0], ch[1], ch[2]));
                }
            }
            b"tRNS" => {
                trns_raw.clear();
                trns_raw.extend_from_slice(payload);
            }
            b"IDAT" => {
                idat.extend_from_slice(payload);
            }
            b"IEND" => break,
            _ => {}
        }
    }

    if !saw_ihdr || idat.is_empty() {
        return Err("Missing IHDR or IDAT chunk");
    }
    let bpp = match color_type {
        0 | 3 => 1usize,
        4 => 2usize,
        2 => 3usize,
        6 => 4usize,
        _ => return Err("Unsupported PNG color type"),
    };
    let stride = width.checked_mul(bpp).ok_or("PNG stride overflow")?;
    let expected_raw = height
        .checked_mul(1 + stride)
        .ok_or("PNG payload overflow")?;
    let raw = inflate_zlib(&idat, expected_raw)?;
    if raw.len() < expected_raw {
        return Err("Truncated PNG scanlines");
    }

    let trns = match color_type {
        0 if trns_raw.len() >= 2 => PngTrns {
            gray: Some(u16::from_be_bytes([trns_raw[0], trns_raw[1]])),
            rgb: None,
            palette_alpha: Vec::new(),
        },
        2 if trns_raw.len() >= 6 => PngTrns {
            gray: None,
            rgb: Some((
                u16::from_be_bytes([trns_raw[0], trns_raw[1]]),
                u16::from_be_bytes([trns_raw[2], trns_raw[3]]),
                u16::from_be_bytes([trns_raw[4], trns_raw[5]]),
            )),
            palette_alpha: Vec::new(),
        },
        3 => PngTrns {
            gray: None,
            rgb: None,
            palette_alpha: trns_raw,
        },
        _ => PngTrns {
            gray: None,
            rgb: None,
            palette_alpha: Vec::new(),
        },
    };

    Ok(ParsedPng {
        width,
        height,
        color_type,
        bpp,
        stride,
        palette,
        trns,
        raw,
    })
}

#[inline]
fn unfilter_scanline(
    ftype: u8,
    fbytes: &[u8],
    prev_row: &[u8],
    curr_row: &mut [u8],
    bpp: usize,
    y: usize,
) -> Result<(), &'static str> {
    let stride = curr_row.len();
    for i in 0..stride {
        let a = if i >= bpp { curr_row[i - bpp] } else { 0 };
        let b = if y > 0 { prev_row[i] } else { 0 };
        let c = if y > 0 && i >= bpp { prev_row[i - bpp] } else { 0 };
        curr_row[i] = match ftype {
            0 => fbytes[i],
            1 => fbytes[i].wrapping_add(a),
            2 => fbytes[i].wrapping_add(b),
            3 => fbytes[i].wrapping_add((((a as u16) + (b as u16)) / 2) as u8),
            4 => fbytes[i].wrapping_add(paeth(a, b, c)),
            _ => return Err("Unsupported PNG filter method"),
        };
    }
    Ok(())
}

#[inline]
fn decode_png_pixel(color_type: u8, curr_row: &[u8], px_off: usize, palette: &[Color]) -> Color {
    match color_type {
        0 => {
            let g = curr_row[px_off];
            Color::rgb(g, g, g)
        }
        2 => Color::rgb(curr_row[px_off], curr_row[px_off + 1], curr_row[px_off + 2]),
        3 => palette
            .get(curr_row[px_off] as usize)
            .copied()
            .unwrap_or(Color::rgb(0, 0, 0)),
        4 => {
            let g = curr_row[px_off] as u16;
            let a = curr_row[px_off + 1] as u16;
            if a == 255 {
                Color::rgb(g as u8, g as u8, g as u8)
            } else {
                let inv = 255 - a;
                Color::rgb(
                    ((g * a + 18 * inv) / 255) as u8,
                    ((g * a + 22 * inv) / 255) as u8,
                    ((g * a + 34 * inv) / 255) as u8,
                )
            }
        }
        6 => {
            let r = curr_row[px_off] as u16;
            let g = curr_row[px_off + 1] as u16;
            let b = curr_row[px_off + 2] as u16;
            let a = curr_row[px_off + 3] as u16;
            if a == 255 {
                Color::rgb(r as u8, g as u8, b as u8)
            } else {
                let inv = 255 - a;
                Color::rgb(
                    ((r * a + 18 * inv) / 255) as u8,
                    ((g * a + 22 * inv) / 255) as u8,
                    ((b * a + 34 * inv) / 255) as u8,
                )
            }
        }
        _ => Color::rgb(0, 0, 0),
    }
}

#[inline]
fn decode_png_pixel_rgba(
    color_type: u8,
    curr_row: &[u8],
    px_off: usize,
    palette: &[Color],
    trns: &PngTrns,
) -> (Color, u8) {
    match color_type {
        0 => {
            let g = curr_row[px_off];
            let a = if trns.gray == Some(g as u16) { 0 } else { 255 };
            (Color::rgb(g, g, g), a)
        }
        2 => {
            let r = curr_row[px_off];
            let g = curr_row[px_off + 1];
            let b = curr_row[px_off + 2];
            let a = if trns.rgb == Some((r as u16, g as u16, b as u16)) {
                0
            } else {
                255
            };
            (Color::rgb(r, g, b), a)
        }
        3 => {
            let idx = curr_row[px_off] as usize;
            let c = palette.get(idx).copied().unwrap_or(Color::rgb(0, 0, 0));
            let a = trns.palette_alpha.get(idx).copied().unwrap_or(255);
            (c, a)
        }
        4 => {
            let g = curr_row[px_off];
            let a = curr_row[px_off + 1];
            (Color::rgb(g, g, g), a)
        }
        6 => (
            Color::rgb(curr_row[px_off], curr_row[px_off + 1], curr_row[px_off + 2]),
            curr_row[px_off + 3],
        ),
        _ => (Color::rgb(0, 0, 0), 0),
    }
}

/// Pure-integer streaming alpha-weighted box/area downsampler preventing dark edge fringes.
struct RgbaBoxRowAccum {
    src_h: usize,
    out_w: usize,
    out_h: usize,
    src_to_ox: Vec<usize>,
    row_r: Vec<u64>,
    row_g: Vec<u64>,
    row_b: Vec<u64>,
    row_a: Vec<u64>,
    row_cnt: Vec<u64>,
    active_oy: Option<usize>,
}

impl RgbaBoxRowAccum {
    fn new(src_w: usize, src_h: usize, out_w: usize, out_h: usize) -> Self {
        let sw = src_w.max(1);
        let ow = out_w.max(1);
        let mut src_to_ox = Vec::with_capacity(src_w);
        for sx in 0..src_w {
            let ox = (((sx as u64) * (ow as u64)) / (sw as u64)).min((ow - 1) as u64) as usize;
            src_to_ox.push(ox);
        }
        Self {
            src_h: src_h.max(1),
            out_w: ow,
            out_h: out_h.max(1),
            src_to_ox,
            row_r: alloc::vec![0u64; ow],
            row_g: alloc::vec![0u64; ow],
            row_b: alloc::vec![0u64; ow],
            row_a: alloc::vec![0u64; ow],
            row_cnt: alloc::vec![0u64; ow],
            active_oy: None,
        }
    }

    #[inline]
    fn begin_row(&mut self, sy: usize, dst_pixels: &mut [Color], dst_alpha: &mut [u8]) {
        let oy = (((sy as u64) * (self.out_h as u64)) / (self.src_h as u64))
            .min((self.out_h - 1) as u64) as usize;
        if let Some(prev_oy) = self.active_oy {
            if prev_oy != oy {
                self.flush_oy(prev_oy, dst_pixels, dst_alpha);
            }
        }
        self.active_oy = Some(oy);
    }

    #[inline]
    fn push_pixel(&mut self, sx: usize, c: Color, a: u8) {
        let ox = self.src_to_ox[sx];
        let au = a as u64;
        self.row_r[ox] += (c.r as u64) * au;
        self.row_g[ox] += (c.g as u64) * au;
        self.row_b[ox] += (c.b as u64) * au;
        self.row_a[ox] += au;
        self.row_cnt[ox] += 1;
    }

    #[inline]
    fn finish(&mut self, dst_pixels: &mut [Color], dst_alpha: &mut [u8]) {
        if let Some(oy) = self.active_oy.take() {
            self.flush_oy(oy, dst_pixels, dst_alpha);
        }
    }

    fn flush_oy(&mut self, oy: usize, dst_pixels: &mut [Color], dst_alpha: &mut [u8]) {
        let start = oy * self.out_w;
        let end = start + self.out_w;
        let px_row = &mut dst_pixels[start..end];
        let a_row = &mut dst_alpha[start..end];
        for ox in 0..self.out_w {
            let cnt = self.row_cnt[ox];
            if cnt > 0 {
                let a_sum = self.row_a[ox];
                let denom = a_sum.max(1);
                let half_a = if a_sum > 0 { a_sum >> 1 } else { 0 };
                px_row[ox] = Color::rgb(
                    ((self.row_r[ox] + half_a) / denom).min(255) as u8,
                    ((self.row_g[ox] + half_a) / denom).min(255) as u8,
                    ((self.row_b[ox] + half_a) / denom).min(255) as u8,
                );
                a_row[ox] = ((a_sum + (cnt >> 1)) / cnt).min(255) as u8;
                self.row_r[ox] = 0;
                self.row_g[ox] = 0;
                self.row_b[ox] = 0;
                self.row_a[ox] = 0;
                self.row_cnt[ox] = 0;
            }
        }
    }
}

/// Decodes a standard non-interlaced 8-bit PNG (Gray / RGB / Indexed / Gray+Alpha / RGBA) without floating point.
pub fn decode_png(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    decode_png_inner(bytes, None)
}

/// Decodes a standard non-interlaced 8-bit PNG capped to `(cap_w, cap_h)` with pure-integer
/// streaming area/box averaging when downscaling.
#[allow(dead_code)]
pub fn decode_png_to_dims(
    bytes: &[u8],
    cap_w: usize,
    cap_h: usize,
) -> Result<WallpaperImage, &'static str> {
    decode_png_inner(bytes, Some((cap_w.max(1), cap_h.max(1))))
}

/// Decodes a standard non-interlaced 8-bit PNG (ColorTypes 0, 2, 3+`PLTE`+`tRNS`, 4, 6)
/// capped to `(cap_w, cap_h)`, preserving straight RGB and 8-bit alpha without dark premultiplication.
/// Uses pure-integer alpha-weighted area/box downsampling when downscaling.
pub fn decode_png_rgba_to_dims(
    bytes: &[u8],
    cap_w: usize,
    cap_h: usize,
) -> Result<RgbaImage, &'static str> {
    let parsed = parse_png_chunks(bytes)?;
    let (out_w, out_h) =
        wallpaper::fit_dims_within(parsed.width, parsed.height, cap_w.max(1), cap_h.max(1));
    let total_px = out_w.saturating_mul(out_h);
    let mut pixels = alloc::vec![Color::rgb(0, 0, 0); total_px];
    let mut alpha = alloc::vec![0u8; total_px];
    let mut prev_row = alloc::vec![0u8; parsed.stride];
    let mut curr_row = alloc::vec![0u8; parsed.stride];
    let mut box_acc = if out_w < parsed.width || out_h < parsed.height {
        Some(RgbaBoxRowAccum::new(parsed.width, parsed.height, out_w, out_h))
    } else {
        None
    };

    for y in 0..parsed.height {
        let src_row = &parsed.raw[y * (1 + parsed.stride)..(y + 1) * (1 + parsed.stride)];
        unfilter_scanline(
            src_row[0],
            &src_row[1..],
            &prev_row,
            &mut curr_row,
            parsed.bpp,
            y,
        )?;

        if let Some(ref mut acc) = box_acc {
            acc.begin_row(y, &mut pixels, &mut alpha);
            for sx in 0..parsed.width {
                let (c, a) = decode_png_pixel_rgba(
                    parsed.color_type,
                    &curr_row,
                    sx * parsed.bpp,
                    &parsed.palette,
                    &parsed.trns,
                );
                acc.push_pixel(sx, c, a);
            }
        } else {
            let dst_off = y * out_w;
            for sx in 0..out_w {
                let (c, a) = decode_png_pixel_rgba(
                    parsed.color_type,
                    &curr_row,
                    sx * parsed.bpp,
                    &parsed.palette,
                    &parsed.trns,
                );
                pixels[dst_off + sx] = c;
                alpha[dst_off + sx] = a;
            }
        }
        core::mem::swap(&mut prev_row, &mut curr_row);
    }
    if let Some(ref mut acc) = box_acc {
        acc.finish(&mut pixels, &mut alpha);
    }

    Ok(RgbaImage {
        width: out_w,
        height: out_h,
        src_width: parsed.width,
        src_height: parsed.height,
        pixels,
        alpha,
    })
}

fn decode_png_inner(
    bytes: &[u8],
    explicit_cap: Option<(usize, usize)>,
) -> Result<WallpaperImage, &'static str> {
    let parsed = parse_png_chunks(bytes)?;

    let (out_w, out_h) = match explicit_cap {
        Some((cw, ch)) => wallpaper::fit_dims_within(parsed.width, parsed.height, cw, ch),
        None => wallpaper::target_dims_for(parsed.width, parsed.height),
    };
    let mut pixels = alloc::vec![Color::rgb(0, 0, 0); out_w.saturating_mul(out_h)];
    let mut prev_row = alloc::vec![0u8; parsed.stride];
    let mut curr_row = alloc::vec![0u8; parsed.stride];
    let mut box_acc = if out_w < parsed.width || out_h < parsed.height {
        Some(wallpaper::BoxRowAccum::new(
            parsed.width,
            parsed.height,
            out_w,
            out_h,
        ))
    } else {
        None
    };

    // Two-row streaming reconstruction + single-row box accumulator when downscaling
    for y in 0..parsed.height {
        let src_row = &parsed.raw[y * (1 + parsed.stride)..(y + 1) * (1 + parsed.stride)];
        unfilter_scanline(
            src_row[0],
            &src_row[1..],
            &prev_row,
            &mut curr_row,
            parsed.bpp,
            y,
        )?;

        if let Some(ref mut acc) = box_acc {
            acc.begin_row(y, &mut pixels);
            for sx in 0..parsed.width {
                acc.push_pixel(
                    sx,
                    decode_png_pixel(
                        parsed.color_type,
                        &curr_row,
                        sx * parsed.bpp,
                        &parsed.palette,
                    ),
                );
            }
        } else {
            let dst_off = y * out_w;
            for sx in 0..out_w {
                pixels[dst_off + sx] = decode_png_pixel(
                    parsed.color_type,
                    &curr_row,
                    sx * parsed.bpp,
                    &parsed.palette,
                );
            }
        }
        core::mem::swap(&mut prev_row, &mut curr_row);
    }
    if let Some(ref mut acc) = box_acc {
        acc.finish(&mut pixels);
    }

    Ok(WallpaperImage {
        width: out_w,
        height: out_h,
        src_width: parsed.width,
        src_height: parsed.height,
        format: "PNG",
        pixels,
    })
}

fn encode_test_png(
    w: usize,
    h: usize,
    color_type: u8,
    plte: Option<&[u8]>,
    trns: Option<&[u8]>,
    raw_scanlines: &[u8],
) -> Vec<u8> {
    let mut zlib = Vec::with_capacity(raw_scanlines.len() + 16);
    zlib.push(0x78);
    zlib.push(0x01);
    zlib.push(0x01);
    let len16 = raw_scanlines.len() as u16;
    zlib.extend_from_slice(&len16.to_le_bytes());
    zlib.extend_from_slice(&(!len16).to_le_bytes());
    zlib.extend_from_slice(raw_scanlines);
    zlib.extend_from_slice(&adler32(raw_scanlines).to_be_bytes());

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.push(8);
    ihdr.push(color_type);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);

    let mut out = Vec::new();
    out.extend_from_slice(&PNG_SIG);
    push_chunk(&mut out, b"IHDR", &ihdr);
    if let Some(p) = plte {
        push_chunk(&mut out, b"PLTE", p);
    }
    if let Some(t) = trns {
        push_chunk(&mut out, b"tRNS", t);
    }
    push_chunk(&mut out, b"IDAT", &zlib);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

/// Runs PNG encode/decode + RGBA alpha + `tRNS` + alpha-weighted downsampling self-tests at boot.
pub fn self_test() -> bool {
    let mut src = Vec::with_capacity(64);
    for y in 0..8u8 {
        for x in 0..8u8 {
            src.push(Color::rgb(x * 31, y * 31, (x + y) * 16));
        }
    }
    let encoded = encode_png_rgb(8, 8, &src);
    let Ok(decoded) = decode_png(&encoded) else {
        return false;
    };
    if decoded.width != 8 || decoded.height != 8 || decoded.pixels.len() != 64 {
        return false;
    }
    for i in 0..64 {
        if decoded.pixels[i] != src[i] {
            return false;
        }
    }

    // RGBA (ColorType 6): 2x1 opaque white + transparent black -> full res & alpha-weighted 1x1
    let rgba_raw = [0u8, 255, 255, 255, 255, 0, 0, 0, 0];
    let rgba_png = encode_test_png(2, 1, 6, None, None, &rgba_raw);
    let Ok(rgba_full) = decode_png_rgba_to_dims(&rgba_png, 4, 4) else {
        return false;
    };
    if rgba_full.width != 2
        || rgba_full.height != 1
        || rgba_full.pixels[0] != Color::rgb(255, 255, 255)
        || rgba_full.alpha[0] != 255
        || rgba_full.pixels[1] != Color::rgb(0, 0, 0)
        || rgba_full.alpha[1] != 0
    {
        return false;
    }
    let Ok(rgba_down) = decode_png_rgba_to_dims(&rgba_png, 1, 1) else {
        return false;
    };
    if rgba_down.width != 1
        || rgba_down.height != 1
        || rgba_down.pixels[0] != Color::rgb(255, 255, 255)
        || rgba_down.alpha[0] != 128
    {
        return false;
    }

    // Indexed (ColorType 3) + PLTE + tRNS (including implicit 255 alpha past tRNS len)
    let plte = [10u8, 20, 30, 40, 180, 90, 220, 230, 240];
    let trns_idx = [0u8, 120];
    let idx_raw = [0u8, 0, 1, 2];
    let idx_png = encode_test_png(3, 1, 3, Some(&plte), Some(&trns_idx), &idx_raw);
    let Ok(idx_dec) = decode_png_rgba_to_dims(&idx_png, 8, 8) else {
        return false;
    };
    if idx_dec.width != 3
        || idx_dec.pixels[0] != Color::rgb(10, 20, 30)
        || idx_dec.alpha[0] != 0
        || idx_dec.pixels[1] != Color::rgb(40, 180, 90)
        || idx_dec.alpha[1] != 120
        || idx_dec.pixels[2] != Color::rgb(220, 230, 240)
        || idx_dec.alpha[2] != 255
    {
        return false;
    }

    // Gray+Alpha (ColorType 4): verify both RGBA and opaque WallpaperImage decoders
    let ga_raw = [0u8, 200, 128, 80, 255];
    let ga_png = encode_test_png(2, 1, 4, None, None, &ga_raw);
    let Ok(ga_rgba) = decode_png_rgba_to_dims(&ga_png, 4, 4) else {
        return false;
    };
    if ga_rgba.pixels[0] != Color::rgb(200, 200, 200)
        || ga_rgba.alpha[0] != 128
        || ga_rgba.pixels[1] != Color::rgb(80, 80, 80)
        || ga_rgba.alpha[1] != 255
    {
        return false;
    }
    if decode_png(&ga_png).is_err() {
        return false;
    }

    // RGB (ColorType 2) + single transparent key color tRNS
    let trns_rgb = [0u8, 12, 0, 34, 0, 56];
    let rgb_raw = [0u8, 12, 34, 56, 90, 100, 110];
    let rgb_png = encode_test_png(2, 1, 2, None, Some(&trns_rgb), &rgb_raw);
    let Ok(rgb_dec) = decode_png_rgba_to_dims(&rgb_png, 4, 4) else {
        return false;
    };
    if rgb_dec.alpha[0] != 0 || rgb_dec.alpha[1] != 255 {
        return false;
    }

    // Gray (ColorType 0) + single transparent gray key tRNS
    let trns_gray = [0u8, 42];
    let gray_raw = [0u8, 42, 200];
    let gray_png = encode_test_png(2, 1, 0, None, Some(&trns_gray), &gray_raw);
    let Ok(gray_dec) = decode_png_rgba_to_dims(&gray_png, 4, 4) else {
        return false;
    };
    gray_dec.alpha[0] == 0
        && gray_dec.alpha[1] == 255
        && gray_dec.pixels[1] == Color::rgb(200, 200, 200)
}
