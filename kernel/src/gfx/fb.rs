use alloc::vec::Vec;

use crate::boot_info::FramebufferInfo;
use crate::gfx::color::Color;
use crate::gfx::{font, font_cjk};

const MAX_BACKBUFFER_PIXELS: usize = 3_000_000;

pub struct Framebuffer {
    info: FramebufferInfo,
    backbuffer: Option<Vec<u32>>,
}

impl Framebuffer {
    pub fn new(info: FramebufferInfo) -> Self {
        let backbuffer = match info.width.checked_mul(info.height) {
            Some(n)
                if !info.addr.is_null()
                    && n > 0
                    && n <= MAX_BACKBUFFER_PIXELS
                    && (info.bpp == 32 || info.bpp == 24) =>
            {
                Some(alloc::vec![0u32; n])
            }
            _ => None,
        };
        Self { info, backbuffer }
    }

    pub fn width(&self) -> usize {
        self.info.width
    }

    pub fn height(&self) -> usize {
        self.info.height
    }

    pub fn is_double_buffered(&self) -> bool {
        self.backbuffer.is_some()
    }

    pub fn backbuffer_bytes(&self) -> usize {
        self.backbuffer
            .as_ref()
            .map_or(0, |v| v.len().saturating_mul(core::mem::size_of::<u32>()))
    }

    #[inline]
    fn pixel_offset(&self, x: usize, y: usize) -> Option<usize> {
        if self.info.addr.is_null() || x >= self.info.width || y >= self.info.height {
            return None;
        }
        let bpp_bytes = match self.info.bpp {
            32 => 4usize,
            24 => 3usize,
            _ => return None,
        };
        y.checked_mul(self.info.pitch)?
            .checked_add(x.checked_mul(bpp_bytes)?)
    }

    #[inline]
    unsafe fn write_vram_raw_at(addr: *mut u8, bpp: u16, offset: usize, raw: u32) {
        let p = addr.add(offset);
        match bpp {
            32 => {
                if (p as usize) & 3 == 0 {
                    p.cast::<u32>().write_volatile(raw);
                } else {
                    let bytes = raw.to_le_bytes();
                    p.add(0).write_volatile(bytes[0]);
                    p.add(1).write_volatile(bytes[1]);
                    p.add(2).write_volatile(bytes[2]);
                    p.add(3).write_volatile(bytes[3]);
                }
            }
            24 => {
                let bytes = raw.to_le_bytes();
                p.add(0).write_volatile(bytes[0]);
                p.add(1).write_volatile(bytes[1]);
                p.add(2).write_volatile(bytes[2]);
            }
            _ => {}
        }
    }

    pub fn put_pixel(&mut self, x: usize, y: usize, color: Color) {
        let raw = color.pack(&self.info);
        self.put_pixel_raw(x, y, raw);
    }

    pub fn put_pixel_raw(&mut self, x: usize, y: usize, raw: u32) {
        if x >= self.info.width || y >= self.info.height {
            return;
        }
        if let Some(ref mut bb) = self.backbuffer {
            bb[y * self.info.width + x] = raw;
            return;
        }
        if let Some(offset) = self.pixel_offset(x, y) {
            unsafe {
                Self::write_vram_raw_at(self.info.addr, self.info.bpp, offset, raw);
            }
        }
    }

    pub fn get_pixel_raw(&self, x: usize, y: usize) -> u32 {
        if x >= self.info.width || y >= self.info.height {
            return 0;
        }
        if let Some(ref bb) = self.backbuffer {
            return bb[y * self.info.width + x];
        }
        let Some(offset) = self.pixel_offset(x, y) else {
            return 0;
        };
        unsafe {
            let p = self.info.addr.add(offset);
            match self.info.bpp {
                32 => {
                    if (p as usize) & 3 == 0 {
                        p.cast::<u32>().read_volatile()
                    } else {
                        let b0 = p.add(0).read_volatile();
                        let b1 = p.add(1).read_volatile();
                        let b2 = p.add(2).read_volatile();
                        let b3 = p.add(3).read_volatile();
                        u32::from_le_bytes([b0, b1, b2, b3])
                    }
                }
                24 => {
                    let b0 = p.add(0).read_volatile();
                    let b1 = p.add(1).read_volatile();
                    let b2 = p.add(2).read_volatile();
                    u32::from_le_bytes([b0, b1, b2, 0])
                }
                _ => 0,
            }
        }
    }

    /// Flushes a dirty rectangle from the RAM backbuffer to MMIO VRAM.
    pub fn present_rect(&self, x: usize, y: usize, w: usize, h: usize) {
        let Some(ref bb) = self.backbuffer else {
            return;
        };
        if self.info.addr.is_null() || w == 0 || h == 0 {
            return;
        }
        let bpp_bytes = match self.info.bpp {
            32 => 4usize,
            24 => 3usize,
            _ => return,
        };
        let x_end = x.saturating_add(w).min(self.info.width);
        let y_end = y.saturating_add(h).min(self.info.height);
        if x >= x_end || y >= y_end {
            return;
        }

        for py in y..y_end {
            let Some(row_base) = py.checked_mul(self.info.pitch) else {
                break;
            };
            let Some(col_off) = x.checked_mul(bpp_bytes) else {
                break;
            };
            let Some(dst_off) = row_base.checked_add(col_off) else {
                break;
            };
            let src_start = py * self.info.width + x;
            let src_end = py * self.info.width + x_end;
            let src_row = &bb[src_start..src_end];

            unsafe {
                let dst_ptr = self.info.addr.add(dst_off);
                if self.info.bpp == 32 && ((dst_ptr as usize) & 3 == 0) {
                    let dst_u32 = dst_ptr.cast::<u32>();
                    for (i, &raw) in src_row.iter().enumerate() {
                        dst_u32.add(i).write_volatile(raw);
                    }
                } else if self.info.bpp == 32 {
                    for (i, &raw) in src_row.iter().enumerate() {
                        let bytes = raw.to_le_bytes();
                        let p = dst_ptr.add(i * 4);
                        p.add(0).write_volatile(bytes[0]);
                        p.add(1).write_volatile(bytes[1]);
                        p.add(2).write_volatile(bytes[2]);
                        p.add(3).write_volatile(bytes[3]);
                    }
                } else {
                    for (i, &raw) in src_row.iter().enumerate() {
                        let bytes = raw.to_le_bytes();
                        let p = dst_ptr.add(i * 3);
                        p.add(0).write_volatile(bytes[0]);
                        p.add(1).write_volatile(bytes[1]);
                        p.add(2).write_volatile(bytes[2]);
                    }
                }
            }
        }
    }

    pub fn present_all(&self) {
        self.present_rect(0, 0, self.info.width, self.info.height);
    }

    #[allow(dead_code)]
    pub fn clear(&mut self, color: Color) {
        self.fill_rect(0, 0, self.info.width, self.info.height, color);
    }

    pub fn fill_rect(&mut self, x: usize, y: usize, w: usize, h: usize, color: Color) {
        if w == 0 || h == 0 {
            return;
        }
        let x_end = x.saturating_add(w).min(self.info.width);
        let y_end = y.saturating_add(h).min(self.info.height);
        if x >= x_end || y >= y_end {
            return;
        }
        let raw = color.pack(&self.info);

        if let Some(ref mut bb) = self.backbuffer {
            let width = self.info.width;
            for py in y..y_end {
                let row_start = py * width + x;
                let row_end = py * width + x_end;
                bb[row_start..row_end].fill(raw);
            }
            return;
        }

        if self.info.addr.is_null() {
            return;
        }
        let bpp_bytes = match self.info.bpp {
            32 => 4usize,
            24 => 3usize,
            _ => return,
        };
        for py in y..y_end {
            let Some(row_base) = py.checked_mul(self.info.pitch) else {
                break;
            };
            for px in x..x_end {
                if let Some(offset) = px.checked_mul(bpp_bytes).and_then(|dx| row_base.checked_add(dx)) {
                    unsafe {
                        Self::write_vram_raw_at(self.info.addr, self.info.bpp, offset, raw);
                    }
                }
            }
        }
    }

    fn fill_gradient_rows(
        &mut self,
        rx: usize,
        ry: usize,
        rw: usize,
        rh: usize,
        grad_y0: usize,
        grad_h: usize,
        top: Color,
        bottom: Color,
    ) {
        if rw == 0 || rh == 0 || grad_h == 0 {
            return;
        }
        let x_end = rx.saturating_add(rw).min(self.info.width);
        let y_end = ry.saturating_add(rh).min(self.info.height);
        if rx >= x_end || ry >= y_end {
            return;
        }
        let denom = grad_h.saturating_sub(1);

        if let Some(ref mut bb) = self.backbuffer {
            let width = self.info.width;
            for py in ry..y_end {
                let num = py.saturating_sub(grad_y0).min(denom);
                let c = if denom == 0 {
                    top
                } else {
                    Color::rgb(
                        lerp_u8(top.r, bottom.r, num, denom),
                        lerp_u8(top.g, bottom.g, num, denom),
                        lerp_u8(top.b, bottom.b, num, denom),
                    )
                };
                let raw = c.pack(&self.info);
                bb[py * width + rx..py * width + x_end].fill(raw);
            }
            return;
        }

        if self.info.addr.is_null() {
            return;
        }
        let bpp_bytes = match self.info.bpp {
            32 => 4usize,
            24 => 3usize,
            _ => return,
        };
        for py in ry..y_end {
            let num = py.saturating_sub(grad_y0).min(denom);
            let c = if denom == 0 {
                top
            } else {
                Color::rgb(
                    lerp_u8(top.r, bottom.r, num, denom),
                    lerp_u8(top.g, bottom.g, num, denom),
                    lerp_u8(top.b, bottom.b, num, denom),
                )
            };
            let raw = c.pack(&self.info);
            let Some(row_base) = py.checked_mul(self.info.pitch) else {
                break;
            };
            for px in rx..x_end {
                if let Some(offset) = px.checked_mul(bpp_bytes).and_then(|dx| row_base.checked_add(dx)) {
                    unsafe {
                        Self::write_vram_raw_at(self.info.addr, self.info.bpp, offset, raw);
                    }
                }
            }
        }
    }

    pub fn fill_gradient_v(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        top: Color,
        bottom: Color,
    ) {
        self.fill_gradient_rows(x, y, w, h, y, h, top, bottom);
    }

    #[allow(dead_code)]
    pub fn fill_gradient_v_region(
        &mut self,
        rx: usize,
        ry: usize,
        rw: usize,
        rh: usize,
        total_h: usize,
        top: Color,
        bottom: Color,
    ) {
        let clamped_end = ry.saturating_add(rh).min(total_h);
        if ry >= clamped_end {
            return;
        }
        self.fill_gradient_rows(rx, ry, rw, clamped_end - ry, 0, total_h, top, bottom);
    }

    /// Blits a decoded RGB image (`img_w x img_h`) into `(dx, dy, dw, dh)` using pure integer math.
    /// `fit`: `0 = Cover`, `1 = Stretch`, `2 = Tile`.
    pub fn blit_rgb_image(
        &mut self,
        dx: usize,
        dy: usize,
        dw: usize,
        dh: usize,
        img_w: usize,
        img_h: usize,
        pixels: &[Color],
        fit: u8,
    ) {
        if dw == 0
            || dh == 0
            || img_w == 0
            || img_h == 0
            || pixels.len() < img_w.saturating_mul(img_h)
        {
            return;
        }
        let x_end = dx.saturating_add(dw).min(self.info.width);
        let y_end = dy.saturating_add(dh).min(self.info.height);
        if dx >= x_end || dy >= y_end {
            return;
        }
        let draw_w = x_end - dx;
        let draw_h = y_end - dy;

        let (crop_x, crop_y, crop_w, crop_h) = if fit == 0 {
            let lhs = (img_w as u64).saturating_mul(dh as u64);
            let rhs = (dw as u64).saturating_mul(img_h as u64);
            if lhs > rhs {
                let cw = (((dw as u64) * (img_h as u64)) / (dh as u64))
                    .max(1)
                    .min(img_w as u64) as usize;
                ((img_w - cw) / 2, 0usize, cw, img_h)
            } else {
                let ch = (((dh as u64) * (img_w as u64)) / (dw as u64))
                    .max(1)
                    .min(img_h as u64) as usize;
                (0usize, (img_h - ch) / 2, img_w, ch)
            }
        } else {
            (0usize, 0usize, img_w, img_h)
        };

        let mut src_x_lut = Vec::with_capacity(draw_w);
        for px in 0..draw_w {
            let sx = match fit {
                0 => crop_x + (((px as u64) * (crop_w as u64)) / (dw as u64)) as usize,
                1 => (((px as u64) * (img_w as u64)) / (dw as u64)) as usize,
                _ => px % img_w,
            };
            src_x_lut.push(sx.min(img_w - 1));
        }

        let mut row_packed = alloc::vec![0u32; img_w];
        let mut last_sy: Option<usize> = None;

        for py in 0..draw_h {
            let sy = match fit {
                0 => crop_y + (((py as u64) * (crop_h as u64)) / (dh as u64)) as usize,
                1 => (((py as u64) * (img_h as u64)) / (dh as u64)) as usize,
                _ => py % img_h,
            }
            .min(img_h - 1);

            if last_sy != Some(sy) {
                let row_off = sy * img_w;
                for i in 0..img_w {
                    row_packed[i] = pixels[row_off + i].pack(&self.info);
                }
                last_sy = Some(sy);
            }

            let dst_y = dy + py;
            if let Some(ref mut bb) = self.backbuffer {
                let dst_start = dst_y * self.info.width + dx;
                let dst_slice = &mut bb[dst_start..dst_start + draw_w];
                for (px, &sx) in src_x_lut.iter().enumerate() {
                    dst_slice[px] = row_packed[sx];
                }
            } else {
                for (px, &sx) in src_x_lut.iter().enumerate() {
                    self.put_pixel_raw(dx + px, dst_y, row_packed[sx]);
                }
            }
        }
    }

    /// Blits a scaled cover-fit thumbnail of `pixels` into `(dx, dy, dw, dh)`.
    pub fn blit_rgb_thumbnail(
        &mut self,
        dx: usize,
        dy: usize,
        dw: usize,
        dh: usize,
        img_w: usize,
        img_h: usize,
        pixels: &[Color],
    ) {
        self.blit_rgb_image(dx, dy, dw, dh, img_w, img_h, pixels, 0);
    }

    pub fn draw_hline(&mut self, x: usize, y: usize, w: usize, color: Color) {
        self.fill_rect(x, y, w, 1, color);
    }

    #[allow(dead_code)]
    pub fn draw_vline(&mut self, x: usize, y: usize, h: usize, color: Color) {
        self.fill_rect(x, y, 1, h, color);
    }

    pub fn draw_rect_outline(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        thickness: usize,
        color: Color,
    ) {
        if w == 0 || h == 0 || thickness == 0 {
            return;
        }
        let t = thickness.min(w).min(h);
        self.fill_rect(x, y, w, t, color);
        self.fill_rect(x, y + h - t, w, t, color);
        self.fill_rect(x, y, t, h, color);
        self.fill_rect(x + w - t, y, t, h, color);
    }

    /// Fills a rounded rectangle using pure integer quarter-circle math (`no_std`, no floats).
    pub fn fill_rounded_rect(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        color: Color,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).min(16);
        if r <= 1 {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        let r2 = (2 * r) * (2 * r);
        for row in 0..h {
            let inset = if row < r {
                let dy = 2 * (r - row) - 1;
                corner_inset(r, dy, r2)
            } else if row >= h - r {
                let dy = 2 * (row - (h - r)) + 1;
                corner_inset(r, dy, r2)
            } else {
                0
            };
            let span = w.saturating_sub(inset * 2);
            if span > 0 {
                self.fill_rect(x + inset, y + row, span, 1, color);
            }
        }
    }

    /// Draws a 1px outline around a rounded rectangle using integer corner geometry.
    pub fn draw_rounded_rect_outline(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        color: Color,
    ) {
        if w < 2 || h < 2 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).min(16);
        if r <= 1 {
            self.draw_rect_outline(x, y, w, h, 1, color);
            return;
        }
        let r2 = (2 * r) * (2 * r);
        let mut prev_inset = r;
        for row in 0..h {
            let inset = if row < r {
                let dy = 2 * (r - row) - 1;
                corner_inset(r, dy, r2)
            } else if row >= h - r {
                let dy = 2 * (row - (h - r)) + 1;
                corner_inset(r, dy, r2)
            } else {
                0
            };
            if row == 0 || row + 1 == h {
                let span = w.saturating_sub(inset * 2);
                if span > 0 {
                    self.fill_rect(x + inset, y + row, span, 1, color);
                }
            } else {
                let min_i = inset.min(prev_inset);
                let max_i = inset.max(prev_inset);
                for i in min_i..=max_i {
                    if i * 2 < w {
                        self.put_pixel(x + i, y + row, color);
                        self.put_pixel(x + w - 1 - i, y + row, color);
                    }
                }
            }
            prev_inset = inset;
        }
    }

    #[allow(dead_code)]
    pub fn draw_line(
        &mut self,
        x0: isize,
        y0: isize,
        x1: isize,
        y1: isize,
        radius: usize,
        color: Color,
    ) {
        let raw = color.pack(&self.info);
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut x = x0;
        let mut y = y0;
        let r = radius as isize;

        loop {
            for oy in (y - r)..=(y + r) {
                if oy < 0 || oy >= self.info.height as isize {
                    continue;
                }
                for ox in (x - r)..=(x + r) {
                    if ox < 0 || ox >= self.info.width as isize {
                        continue;
                    }
                    self.put_pixel_raw(ox as usize, oy as usize, raw);
                }
            }
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    pub fn draw_char(&mut self, x: usize, y: usize, ch: char, fg: Color, bg: Option<Color>) {
        if let Some(cjk_bits) = font_cjk::glyph_12x12(ch) {
            let fg_raw = fg.pack(&self.info);
            let bg_raw = bg.map(|c| c.pack(&self.info));
            let base_y = y.saturating_sub(2);
            for (row, &row_bits) in cjk_bits.iter().enumerate() {
                let py = base_y.saturating_add(row);
                for col in 0..12usize {
                    let px = x.saturating_add(col);
                    if (row_bits & (0x8000 >> col)) != 0 {
                        self.put_pixel_raw(px, py, fg_raw);
                    } else if let Some(b_raw) = bg_raw {
                        self.put_pixel_raw(px, py, b_raw);
                    }
                }
            }
            return;
        }

        let bits = font::glyph(ch);
        let fg_raw = fg.pack(&self.info);
        let bg_raw = bg.map(|c| c.pack(&self.info));

        for (row, &row_bits) in bits.iter().enumerate() {
            let py = y.saturating_add(row);
            for col in 0..8usize {
                let px = x.saturating_add(col);
                if (row_bits & (0x80 >> col)) != 0 {
                    self.put_pixel_raw(px, py, fg_raw);
                } else if let Some(b_raw) = bg_raw {
                    self.put_pixel_raw(px, py, b_raw);
                }
            }
        }
    }

    pub fn draw_str(&mut self, x: usize, y: usize, s: &str, fg: Color, bg: Option<Color>) {
        let mut cx = x;
        let mut cy = y;
        let line_step = if s.chars().any(|c| (c as u32) > 0x7E) {
            14
        } else {
            8
        };
        for ch in s.chars() {
            if ch == '\n' {
                cx = x;
                cy = cy.saturating_add(line_step);
                continue;
            }
            self.draw_char(cx, cy, ch, fg, bg);
            cx = cx.saturating_add(font::char_width(ch));
        }
    }

    /// Draws UTF-8 text clipped strictly to `max_w` pixels using proportional glyph widths.
    pub fn draw_str_clipped(
        &mut self,
        x: usize,
        y: usize,
        max_w: usize,
        s: &str,
        fg: Color,
        bg: Option<Color>,
    ) {
        let mut cx = x;
        let limit = x.saturating_add(max_w);
        for ch in s.chars() {
            if ch == '\n' {
                break;
            }
            let cw = font::char_width(ch);
            if cx.saturating_add(cw) > limit {
                break;
            }
            self.draw_char(cx, y, ch, fg, bg);
            cx = cx.saturating_add(cw);
        }
    }

    /// Draws UTF-8 text centered horizontally within `[x, x + w)` using [`font::text_width`].
    pub fn draw_str_centered(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        s: &str,
        fg: Color,
        bg: Option<Color>,
    ) {
        let tw = font::text_width(s);
        let sx = x.saturating_add(w.saturating_sub(tw) / 2);
        self.draw_str_clipped(sx, y, w, s, fg, bg);
    }

    #[allow(dead_code)]
    pub fn draw_str_scaled(
        &mut self,
        x: usize,
        y: usize,
        s: &str,
        fg: Color,
        bg: Option<Color>,
        scale: usize,
    ) {
        if scale == 0 {
            return;
        }
        if scale == 1 {
            self.draw_str(x, y, s, fg, bg);
            return;
        }
        let mut cx = x;
        let mut cy = y;
        let step = 8usize.saturating_mul(scale);
        for ch in s.chars() {
            if ch == '\n' {
                cx = x;
                cy = cy.saturating_add(step);
                continue;
            }
            let bits = font::glyph(ch);
            for (row, &row_bits) in bits.iter().enumerate() {
                let py = cy.saturating_add(row.saturating_mul(scale));
                for col in 0..8usize {
                    let px = cx.saturating_add(col.saturating_mul(scale));
                    if (row_bits & (0x80 >> col)) != 0 {
                        self.fill_rect(px, py, scale, scale, fg);
                    } else if let Some(bg_col) = bg {
                        self.fill_rect(px, py, scale, scale, bg_col);
                    }
                }
            }
            cx = cx.saturating_add(step);
        }
    }
}

#[inline]
fn corner_inset(r: usize, dy: usize, r2: usize) -> usize {
    let dy2 = dy * dy;
    let mut inset = 0usize;
    for cx in 0..r {
        let dx = 2 * (r - cx) - 1;
        if dx * dx + dy2 > r2 {
            inset = cx + 1;
        } else {
            break;
        }
    }
    inset
}

#[inline]
fn lerp_u8(a: u8, b: u8, num: usize, denom: usize) -> u8 {
    let a64 = a as i64;
    let b64 = b as i64;
    let v = a64 + ((b64 - a64) * (num as i64)) / (denom as i64);
    v.clamp(0, 255) as u8
}
