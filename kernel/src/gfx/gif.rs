//! Pure-integer `#![no_std]` GIF87a / GIF89a image decoder (up to 4K `4096x4096`, LZW, interlaced)
//! and lightweight uncompressed-code GIF89a sample encoder for boot self-testing & wallpaper demos.

use alloc::vec::Vec;

use crate::gfx::color::Color;
use crate::gfx::wallpaper::{self, WallpaperImage};

/// Decodes the first frame of a GIF87a or GIF89a file into a [`WallpaperImage`] (up to 4K).
pub fn decode_gif(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    if bytes.len() < 13 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return Err("Invalid GIF signature");
    }
    let screen_w = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
    let screen_h = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    if screen_w == 0 || screen_h == 0 || screen_w > 4096 || screen_h > 4096 {
        return Err("Unsupported GIF dimensions (max 4096x4096)");
    }

    let packed = bytes[10];
    let has_gct = (packed & 0x80) != 0;
    let gct_size = 1usize << ((packed & 0x07) + 1);
    let mut pos = 13usize;

    let mut gct: Vec<Color> = Vec::new();
    if has_gct {
        if pos + gct_size * 3 > bytes.len() {
            return Err("Truncated GIF global color table");
        }
        gct.reserve(gct_size);
        for i in 0..gct_size {
            let p = pos + i * 3;
            gct.push(Color::rgb(bytes[p], bytes[p + 1], bytes[p + 2]));
        }
        pos += gct_size * 3;
    }

    // Walk blocks until first Image Descriptor (0x2C)
    while pos < bytes.len() {
        let intro = bytes[pos];
        pos += 1;
        match intro {
            0x21 => {
                // Extension block
                if pos >= bytes.len() {
                    break;
                }
                pos += 1; // label
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    pos = pos.saturating_add(sub_len);
                }
            }
            0x2C => {
                if pos + 9 > bytes.len() {
                    return Err("Truncated GIF image descriptor");
                }
                let _left = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                let _top = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
                let img_w = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]) as usize;
                let img_h = u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]) as usize;
                let ipacked = bytes[pos + 8];
                pos += 9;

                if img_w == 0 || img_h == 0 || img_w > 4096 || img_h > 4096 {
                    return Err("Invalid GIF frame dimensions");
                }
                let has_lct = (ipacked & 0x80) != 0;
                let interlaced = (ipacked & 0x40) != 0;
                let lct_size = 1usize << ((ipacked & 0x07) + 1);
                let palette: Vec<Color> = if has_lct {
                    if pos + lct_size * 3 > bytes.len() {
                        return Err("Truncated GIF local color table");
                    }
                    let mut pal = Vec::with_capacity(lct_size);
                    for i in 0..lct_size {
                        let p = pos + i * 3;
                        pal.push(Color::rgb(bytes[p], bytes[p + 1], bytes[p + 2]));
                    }
                    pos += lct_size * 3;
                    pal
                } else {
                    gct.clone()
                };
                if palette.is_empty() {
                    return Err("GIF missing color table");
                }
                if pos >= bytes.len() {
                    return Err("Truncated GIF LZW code size");
                }
                let min_code_size = bytes[pos] as usize;
                pos += 1;
                if !(2..=8).contains(&min_code_size) {
                    return Err("Unsupported GIF LZW min code size");
                }

                // Gather LZW sub-blocks
                let mut lzw_data = Vec::new();
                while pos < bytes.len() {
                    let sub_len = bytes[pos] as usize;
                    pos += 1;
                    if sub_len == 0 {
                        break;
                    }
                    let end = pos.saturating_add(sub_len).min(bytes.len());
                    lzw_data.extend_from_slice(&bytes[pos..end]);
                    pos = end;
                }

                let total_px = img_w.checked_mul(img_h).ok_or("GIF size overflow")?;
                let indices = lzw_decode(&lzw_data, min_code_size, total_px)?;

                let (out_w, out_h) = wallpaper::target_dims_for(img_w, img_h);
                let mut pixels = alloc::vec![Color::rgb(0, 0, 0); out_w.saturating_mul(out_h)];

                // Build de-interlace row map if needed
                let mut row_src = Vec::with_capacity(img_h);
                if interlaced {
                    row_src.resize(img_h, 0usize);
                    let mut seq = 0usize;
                    for &(start, step) in &[(0usize, 8usize), (4, 8), (2, 4), (1, 2)] {
                        let mut r = start;
                        while r < img_h {
                            row_src[r] = seq;
                            seq += 1;
                            r += step;
                        }
                    }
                } else {
                    for r in 0..img_h {
                        row_src.push(r);
                    }
                }

                for oy in 0..out_h {
                    let sy = ((oy as u64 * img_h as u64) / out_h as u64) as usize;
                    let raw_row = row_src[sy.min(img_h - 1)] * img_w;
                    let dst_row = oy * out_w;
                    for ox in 0..out_w {
                        let sx = ((ox as u64 * img_w as u64) / out_w as u64) as usize;
                        let idx = indices
                            .get(raw_row + sx.min(img_w - 1))
                            .copied()
                            .unwrap_or(0) as usize;
                        pixels[dst_row + ox] = palette
                            .get(idx)
                            .copied()
                            .unwrap_or(Color::rgb(0, 0, 0));
                    }
                }

                return Ok(WallpaperImage {
                    width: out_w,
                    height: out_h,
                    src_width: img_w,
                    src_height: img_h,
                    format: "GIF",
                    pixels,
                });
            }
            0x3B => break, // Trailer
            _ => break,
        }
    }

    Err("No image frame found in GIF")
}

fn lzw_decode(data: &[u8], min_code_size: usize, expected: usize) -> Result<Vec<u8>, &'static str> {
    let clear_code = 1usize << min_code_size;
    let eoi_code = clear_code + 1;

    let mut prefix = alloc::vec![0u16; 4096];
    let mut suffix = alloc::vec![0u8; 4096];
    let mut stack = Vec::with_capacity(4096);
    for i in 0..clear_code {
        suffix[i] = i as u8;
    }

    let mut code_size = min_code_size + 1;
    let mut next_code = eoi_code + 1;
    let mut prev_code: Option<usize> = None;
    let mut first_char = 0u8;

    let mut bit_pos = 0usize;
    let mut out = Vec::with_capacity(expected.min(2_000_000));

    let read_code = |bp: &mut usize, bits: usize| -> Option<usize> {
        let mut val = 0usize;
        for i in 0..bits {
            let byte_idx = (*bp + i) / 8;
            if byte_idx >= data.len() {
                return None;
            }
            let bit = (data[byte_idx] >> ((*bp + i) & 7)) & 1;
            val |= (bit as usize) << i;
        }
        *bp += bits;
        Some(val)
    };

    while out.len() < expected {
        let Some(code) = read_code(&mut bit_pos, code_size) else {
            break;
        };
        if code == clear_code {
            code_size = min_code_size + 1;
            next_code = eoi_code + 1;
            prev_code = None;
            continue;
        }
        if code == eoi_code {
            break;
        }

        let Some(old) = prev_code else {
            if code >= clear_code {
                return Err("Invalid initial GIF LZW code");
            }
            out.push(code as u8);
            prev_code = Some(code);
            first_char = code as u8;
            continue;
        };

        stack.clear();
        let mut cur = code;
        if cur >= next_code {
            if cur > next_code {
                return Err("Corrupt GIF LZW code");
            }
            stack.push(first_char);
            cur = old;
        }
        while cur >= clear_code {
            if stack.len() >= 4096 {
                return Err("GIF LZW cycle detected");
            }
            stack.push(suffix[cur]);
            cur = prefix[cur] as usize;
        }
        first_char = cur as u8;
        stack.push(first_char);

        while let Some(b) = stack.pop() {
            if out.len() < expected {
                out.push(b);
            }
        }

        if next_code < 4096 {
            prefix[next_code] = old as u16;
            suffix[next_code] = first_char;
            next_code += 1;
            if next_code == (1usize << code_size) && code_size < 12 {
                code_size += 1;
            }
        }
        prev_code = Some(code);
    }

    Ok(out)
}

/// Encodes an indexed 16-color GIF89a image (periodic Clear codes -> zero-collision valid LZW).
pub fn encode_gif_16(w: usize, h: usize, palette: &[Color; 16], indices: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h + 128);
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(0xB3); // GCT present, 4-bit color (16 entries = 2^(3+1))
    out.push(0x00); // bg
    out.push(0x00); // aspect
    for c in palette {
        out.push(c.r);
        out.push(c.g);
        out.push(c.b);
    }
    // Image Descriptor
    out.push(0x2C);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(0x00);
    // LZW min code size = 4 (clear=16, eoi=17, 5-bit codes; emit Clear every 12 symbols so width stays 5 bits)
    out.push(4);

    let mut packed = Vec::new();
    let mut bit_buf = 0u32;
    let mut bit_cnt = 0u8;
    let push_code = |code: u16, buf: &mut u32, cnt: &mut u8, dst: &mut Vec<u8>| {
        *buf |= (code as u32) << *cnt;
        *cnt += 5;
        while *cnt >= 8 {
            dst.push((*buf & 0xFF) as u8);
            *buf >>= 8;
            *cnt -= 8;
        }
    };
    push_code(16, &mut bit_buf, &mut bit_cnt, &mut packed);
    for (i, &idx) in indices.iter().take(w * h).enumerate() {
        if i > 0 && (i % 12) == 0 {
            push_code(16, &mut bit_buf, &mut bit_cnt, &mut packed);
        }
        push_code((idx & 0x0F) as u16, &mut bit_buf, &mut bit_cnt, &mut packed);
    }
    push_code(17, &mut bit_buf, &mut bit_cnt, &mut packed);
    if bit_cnt > 0 {
        packed.push((bit_buf & 0xFF) as u8);
    }

    let mut pos = 0usize;
    while pos < packed.len() {
        let n = (packed.len() - pos).min(255);
        out.push(n as u8);
        out.extend_from_slice(&packed[pos..pos + n]);
        pos += n;
    }
    out.push(0x00); // block terminator
    out.push(0x3B); // GIF trailer
    out
}

/// Runs a GIF89a encode -> decode self-test at boot.
pub fn self_test() -> bool {
    let mut pal = [Color::rgb(0, 0, 0); 16];
    for i in 0..16usize {
        pal[i] = Color::rgb((i * 17) as u8, ((15 - i) * 17) as u8, 128);
    }
    let mut idx = Vec::with_capacity(64);
    for i in 0..64usize {
        idx.push((i % 16) as u8);
    }
    let bytes = encode_gif_16(8, 8, &pal, &idx);
    let Ok(dec) = decode_gif(&bytes) else {
        return false;
    };
    dec.width == 8 && dec.height == 8 && dec.pixels[0] == pal[0] && dec.pixels[15] == pal[15]
}
