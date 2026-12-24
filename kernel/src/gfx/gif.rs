//! Pure-integer `#![no_std]` GIF87a / GIF89a image decoder (up to 4K `4096x4096`, LZW, interlaced)
//! and lightweight uncompressed-code GIF89a sample encoder for boot self-testing & wallpaper demos.

use alloc::vec::Vec;

use crate::gfx::color::Color;
use crate::gfx::wallpaper::{self, WallpaperImage};

/// Decodes the first frame of a GIF87a or GIF89a file into a [`WallpaperImage`] (up to 4K).
pub fn decode_gif(bytes: &[u8]) -> Result<WallpaperImage, &'static str> {
    decode_gif_inner(bytes, None)
}

/// Decodes the first frame of a GIF87a or GIF89a file capped to `(cap_w, cap_h)` with pure-integer
/// area/box averaging when downscaling.
#[allow(dead_code)]
pub fn decode_gif_to_dims(
    bytes: &[u8],
    cap_w: usize,
    cap_h: usize,
) -> Result<WallpaperImage, &'static str> {
    decode_gif_inner(bytes, Some((cap_w.max(1), cap_h.max(1))))
}

fn decode_gif_inner(
    bytes: &[u8],
    explicit_cap: Option<(usize, usize)>,
) -> Result<WallpaperImage, &'static str> {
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

                let (out_w, out_h) = match explicit_cap {
                    Some((cw, ch)) => wallpaper::fit_dims_within(img_w, img_h, cw, ch),
                    None => wallpaper::target_dims_for(img_w, img_h),
                };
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

                if out_w < img_w || out_h < img_h {
                    let mut acc = wallpaper::BoxRowAccum::new(img_w, img_h, out_w, out_h);
                    for sy in 0..img_h {
                        acc.begin_row(sy, &mut pixels);
                        let raw_row = row_src[sy] * img_w;
                        for sx in 0..img_w {
                            let idx = indices.get(raw_row + sx).copied().unwrap_or(0) as usize;
                            let col = palette
                                .get(idx)
                                .copied()
                                .unwrap_or(Color::rgb(0, 0, 0));
                            acc.push_pixel(sx, col);
                        }
                    }
                    acc.finish(&mut pixels);
                } else {
                    for sy in 0..img_h {
                        let raw_row = row_src[sy] * img_w;
                        let dst_row = sy * out_w;
                        for sx in 0..img_w {
                            let idx = indices.get(raw_row + sx).copied().unwrap_or(0) as usize;
                            pixels[dst_row + sx] = palette
                                .get(idx)
                                .copied()
                                .unwrap_or(Color::rgb(0, 0, 0));
                        }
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

/// One decoded frame from a multi-frame Animated GIF89a.
#[derive(Clone)]
pub struct AnimatedGifFrame {
    pub pixels: Vec<Color>,
    pub delay_ms: u32,
}

/// Complete decoded multi-frame Animated GIF89a sequence.
pub struct AnimatedGif {
    pub width: usize,
    pub height: usize,
    pub src_width: usize,
    pub src_height: usize,
    pub frames: Vec<AnimatedGifFrame>,
}

/// Decodes all frames of a GIF87a/GIF89a animation (up to `max_frames`), honoring GCE delays and transparency.
pub fn decode_gif_frames(
    bytes: &[u8],
    max_frames: usize,
    max_w: usize,
    max_h: usize,
) -> Result<AnimatedGif, &'static str> {
    if bytes.len() < 13 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return Err("Invalid GIF signature");
    }
    let screen_w = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
    let screen_h = u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    if screen_w == 0 || screen_h == 0 || screen_w > 4096 || screen_h > 4096 {
        return Err("Unsupported GIF dimensions");
    }

    let packed = bytes[10];
    let has_gct = (packed & 0x80) != 0;
    let gct_size = 1usize << ((packed & 0x07) + 1);
    let bg_idx = bytes[11] as usize;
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

    let mut out_w = screen_w;
    let mut out_h = screen_h;
    if out_w > max_w {
        out_h = ((out_h as u64 * max_w as u64) / out_w as u64).max(1) as usize;
        out_w = max_w;
    }
    if out_h > max_h {
        out_w = ((out_w as u64 * max_h as u64) / out_h as u64).max(1) as usize;
        out_h = max_h;
    }

    let bg_color = gct.get(bg_idx).copied().unwrap_or(Color::rgb(12, 14, 22));
    let mut canvas = alloc::vec![bg_color; out_w.saturating_mul(out_h)];
    let mut frames = Vec::new();

    let mut next_delay_ms: u32 = 100;
    let mut next_trans_idx: Option<u8> = None;
    let mut next_disposal: u8 = 0;

    while pos < bytes.len() && frames.len() < max_frames {
        let intro = bytes[pos];
        pos += 1;
        match intro {
            0x21 => {
                if pos >= bytes.len() {
                    break;
                }
                let label = bytes[pos];
                pos += 1;
                if label == 0xF9 && pos + 5 <= bytes.len() && bytes[pos] == 4 {
                    let gce_packed = bytes[pos + 1];
                    next_disposal = (gce_packed >> 2) & 0x07;
                    let has_trans = (gce_packed & 1) != 0;
                    let delay_cs = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]) as u32;
                    next_delay_ms = if delay_cs == 0 { 100 } else { (delay_cs * 10).clamp(30, 2000) };
                    next_trans_idx = if has_trans { Some(bytes[pos + 4]) } else { None };
                    pos += 5;
                    if pos < bytes.len() && bytes[pos] == 0 {
                        pos += 1;
                    }
                } else {
                    while pos < bytes.len() {
                        let sub_len = bytes[pos] as usize;
                        pos += 1;
                        if sub_len == 0 {
                            break;
                        }
                        pos = pos.saturating_add(sub_len);
                    }
                }
            }
            0x2C => {
                if pos + 9 > bytes.len() {
                    break;
                }
                let left = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
                let top = u16::from_le_bytes([bytes[pos + 2], bytes[pos + 3]]) as usize;
                let img_w = u16::from_le_bytes([bytes[pos + 4], bytes[pos + 5]]) as usize;
                let img_h = u16::from_le_bytes([bytes[pos + 6], bytes[pos + 7]]) as usize;
                let ipacked = bytes[pos + 8];
                pos += 9;
                if img_w == 0 || img_h == 0 || img_w > 4096 || img_h > 4096 {
                    break;
                }
                let has_lct = (ipacked & 0x80) != 0;
                let interlaced = (ipacked & 0x40) != 0;
                let lct_size = 1usize << ((ipacked & 0x07) + 1);
                let palette: Vec<Color> = if has_lct {
                    if pos + lct_size * 3 > bytes.len() {
                        break;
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
                if palette.is_empty() || pos >= bytes.len() {
                    break;
                }
                let min_code_size = bytes[pos] as usize;
                pos += 1;
                if !(2..=8).contains(&min_code_size) {
                    break;
                }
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
                let Some(total_px) = img_w.checked_mul(img_h) else {
                    break;
                };
                let Ok(indices) = lzw_decode(&lzw_data, min_code_size, total_px) else {
                    break;
                };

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

                let prev_canvas = if next_disposal == 3 {
                    Some(canvas.clone())
                } else {
                    None
                };

                for oy in 0..out_h {
                    let sy_screen = ((oy as u64 * screen_h as u64) / out_h as u64) as usize;
                    if sy_screen < top || sy_screen >= top + img_h {
                        continue;
                    }
                    let iy = sy_screen - top;
                    let raw_row = row_src[iy.min(img_h - 1)] * img_w;
                    let dst_row = oy * out_w;
                    for ox in 0..out_w {
                        let sx_screen = ((ox as u64 * screen_w as u64) / out_w as u64) as usize;
                        if sx_screen < left || sx_screen >= left + img_w {
                            continue;
                        }
                        let ix = sx_screen - left;
                        let idx = indices.get(raw_row + ix).copied().unwrap_or(0);
                        if next_trans_idx == Some(idx) {
                            continue;
                        }
                        if let Some(&col) = palette.get(idx as usize) {
                            canvas[dst_row + ox] = col;
                        }
                    }
                }

                frames.push(AnimatedGifFrame {
                    pixels: canvas.clone(),
                    delay_ms: next_delay_ms,
                });

                if next_disposal == 2 {
                    for px in &mut canvas {
                        *px = bg_color;
                    }
                } else if let Some(prev) = prev_canvas {
                    canvas = prev;
                }
                next_delay_ms = 100;
                next_trans_idx = None;
                next_disposal = 0;
            }
            0x3B => break,
            _ => break,
        }
    }

    if frames.is_empty() {
        return Err("No image frames decoded from GIF");
    }

    Ok(AnimatedGif {
        width: out_w,
        height: out_h,
        src_width: screen_w,
        src_height: screen_h,
        frames,
    })
}

/// Generates an 8-frame 160x100 animated GIF89a (macOS Aurora Waves) for built-in video/GIF testing.
pub fn generate_demo_animated_gif() -> Vec<u8> {
    let w: u16 = 160;
    let h: u16 = 100;
    let frame_count: usize = 8;

    // 16-color twilight/aurora palette (4-bit indices -> min_code_size=4)
    let pal: [(u8, u8, u8); 16] = [
        (10, 14, 28),
        (16, 24, 48),
        (24, 38, 76),
        (32, 58, 112),
        (28, 92, 138),
        (24, 136, 152),
        (34, 182, 162),
        (72, 214, 168),
        (132, 234, 178),
        (98, 128, 224),
        (134, 92, 224),
        (184, 86, 198),
        (236, 108, 148),
        (248, 166, 98),
        (252, 218, 136),
        (248, 250, 255),
    ];

    let mut out = Vec::with_capacity(64 * 1024);
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.push(0x83); // GCT flag=1, color res=0, sort=0, size=2^(3+1)=16
    out.push(0); // bg index
    out.push(0); // aspect ratio
    for &(r, g, b) in &pal {
        out.push(r);
        out.push(g);
        out.push(b);
    }

    // NETSCAPE2.0 infinite loop application extension
    out.extend_from_slice(&[
        0x21, 0xFF, 0x0B, b'N', b'E', b'T', b'S', b'C', b'A', b'P', b'E', b'2', b'.', b'0', 0x03,
        0x01, 0x00, 0x00, 0x00,
    ]);

    for f in 0..frame_count {
        // Graphic Control Extension: delay = 10 cs (100 ms)
        out.extend_from_slice(&[0x21, 0xF9, 0x04, 0x04, 10, 0, 0, 0]);
        // Image Descriptor
        out.push(0x2C);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.push(0x00);

        // Uncompressed 5-bit LZW stream (min_code_size=4, clear=16, eoi=17)
        out.push(4);
        let mut bitstream = Vec::with_capacity((w as usize) * (h as usize));
        let mut bit_acc: u32 = 0;
        let mut bit_cnt: u32 = 0;
        let emit_code = |code: u32, acc: &mut u32, cnt: &mut u32, dst: &mut Vec<u8>| {
            *acc |= code << *cnt;
            *cnt += 5;
            while *cnt >= 8 {
                dst.push((*acc & 0xFF) as u8);
                *acc >>= 8;
                *cnt -= 8;
            }
        };

        emit_code(16, &mut bit_acc, &mut bit_cnt, &mut bitstream);
        let mut since_clear = 0usize;
        let phase = f * 20;
        let sun_x = 24 + f * 16;
        let sun_y = 26 + ((f % 4) * 3);

        for y in 0..(h as usize) {
            for x in 0..(w as usize) {
                let dx = x as isize - sun_x as isize;
                let dy = y as isize - sun_y as isize;
                let dist2 = dx * dx + dy * dy;
                let wave = ((x + phase) % 40) as isize - 20;
                let wave_h = 58 + (wave.abs() / 2);

                let idx: u32 = if dist2 <= 81 {
                    15
                } else if dist2 <= 180 {
                    14
                } else if dist2 <= 320 {
                    13
                } else if y < 22 {
                    if (x + f * 7) % 29 == 0 && y % 7 == 2 { 15 } else { 0 }
                } else if (y as isize) >= wave_h {
                    let depth = ((y as isize - wave_h) as usize) / 7;
                    (4 + depth.min(4)) as u32
                } else if y > 36 && ((x + y + phase) % 32) < 10 {
                    (9 + ((x + phase) / 16) % 4) as u32
                } else {
                    (1 + (y / 18).min(3)) as u32
                };

                emit_code(idx, &mut bit_acc, &mut bit_cnt, &mut bitstream);
                since_clear += 1;
                if since_clear >= 12 {
                    emit_code(16, &mut bit_acc, &mut bit_cnt, &mut bitstream);
                    since_clear = 0;
                }
            }
        }
        emit_code(17, &mut bit_acc, &mut bit_cnt, &mut bitstream);
        if bit_cnt > 0 {
            bitstream.push((bit_acc & 0xFF) as u8);
        }

        // Pack into <= 255-byte GIF sub-blocks
        for chunk in bitstream.chunks(255) {
            out.push(chunk.len() as u8);
            out.extend_from_slice(chunk);
        }
        out.push(0); // block terminator
    }

    out.push(0x3B); // GIF Trailer
    out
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
