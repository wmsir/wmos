use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicU8, Ordering};

use crate::boot_info::FramebufferInfo;
use crate::gfx::color::Color;
use crate::gfx::{font, font_cjk, wallpaper};

// Supports up to full DCI 4K (4096x2160) & UHD 4K (3840x2160) double-buffered framebuffers.
const MAX_BACKBUFFER_PIXELS: usize = 8_847_360;
const MAX_GLASS_CACHE_SLOTS: usize = 12;
const MAX_GLASS_CACHE_PANEL_PIXELS: usize = 128_000;
// Cap combined cached pixel buffers at 960,000 u32s (~3.66 MiB < 4 MiB total).
const MAX_GLASS_CACHE_TOTAL_PIXELS: usize = 960_000;

// Sub-LSB 4x4 Bayer ordered rounding thresholds in Q16 (2048..=63488, mean 32768 = 0.5 LSB):
// preserves solid colors bit-identically while eliminating 8-bit gradient banding.
const BAYER4_Q16: [u32; 16] = [
     2_048, 34_816, 10_240, 43_008,
    51_200, 18_432, 59_392, 26_624,
    14_336, 47_104,  6_144, 38_912,
    63_488, 30_720, 55_296, 22_528,
];

static GLASS_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static GLASS_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, PartialEq, Eq)]
struct GlassCacheKey {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bw: usize,
    bh: usize,
    radius: usize,
    tint_raw: u32,
    tint_alpha: u8,
    specular_top: bool,
    wall_gen: u64,
    bg_sample_hash: u64,
}

struct GlassCacheSlot {
    key: Option<GlassCacheKey>,
    pixels: Vec<u32>,
}

impl GlassCacheSlot {
    const fn empty() -> Self {
        Self {
            key: None,
            pixels: Vec::new(),
        }
    }
}

struct GlassCache {
    slots: [GlassCacheSlot; MAX_GLASS_CACHE_SLOTS],
    next_slot: usize,
}

impl GlassCache {
    const fn new() -> Self {
        Self {
            slots: [const { GlassCacheSlot::empty() }; MAX_GLASS_CACHE_SLOTS],
            next_slot: 0,
        }
    }

    fn find(&self, key: &GlassCacheKey) -> Option<usize> {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.key.as_ref() == Some(key) {
                return Some(i);
            }
        }
        None
    }

    fn allocate_slot(&mut self, count: usize) -> usize {
        let idx = self.next_slot;
        self.next_slot = (idx + 1) % MAX_GLASS_CACHE_SLOTS;
        self.slots[idx].key = None;

        let mut total_other: usize = self
            .slots
            .iter()
            .enumerate()
            .filter(|&(i, s)| i != idx && s.key.is_some())
            .map(|(_, s)| s.pixels.len())
            .sum();

        let mut evict = self.next_slot;
        for _ in 0..(MAX_GLASS_CACHE_SLOTS - 1) {
            if total_other.saturating_add(count) <= MAX_GLASS_CACHE_TOTAL_PIXELS {
                break;
            }
            if evict != idx && self.slots[evict].key.is_some() {
                total_other = total_other.saturating_sub(self.slots[evict].pixels.len());
                self.slots[evict].key = None;
                self.slots[evict].pixels = Vec::new();
            }
            evict = (evict + 1) % MAX_GLASS_CACHE_SLOTS;
        }

        let buf = &mut self.slots[idx].pixels;
        if buf.capacity() > count.saturating_mul(2).saturating_add(4096) {
            *buf = Vec::new();
        }
        buf.clear();
        buf.resize(count, 0);
        idx
    }
}

/// Returns `(hits, misses)` accumulated by the liquid-glass blur cache.
#[allow(dead_code)]
pub fn glass_cache_stats() -> (u64, u64) {
    (
        GLASS_CACHE_HITS.load(Ordering::Relaxed),
        GLASS_CACHE_MISSES.load(Ordering::Relaxed),
    )
}

/// Copies `byte_len` bytes from `src` to `dst` using 64-byte unrolled `u64` bursts for aligned
/// interior pixels (matching x86-64 Write-Combining fill buffers) plus byte tails.
///
/// # Safety
/// `src` must be valid for reads of `byte_len` bytes, `dst` must be valid for writes of
/// `byte_len` bytes, and `[src, src + byte_len)` must not overlap `[dst, dst + byte_len)`.
pub unsafe fn copy_scanline_wc_64b(dst: *mut u8, src: *const u8, byte_len: usize) {
    if byte_len == 0 || dst.is_null() || src.is_null() {
        return;
    }

    let mut offset = 0usize;
    let head = ((8 - ((dst as usize) & 7)) & 7).min(byte_len);
    while offset < head {
        unsafe {
            dst.add(offset).write_volatile(src.add(offset).read());
        }
        offset += 1;
    }

    let remaining = byte_len - offset;
    let burst_end = offset + (remaining & !63usize);
    while offset < burst_end {
        unsafe {
            let s = src.add(offset);
            let d = dst.add(offset).cast::<u64>();
            let w0 = s.add(0).cast::<u64>().read_unaligned();
            let w1 = s.add(8).cast::<u64>().read_unaligned();
            let w2 = s.add(16).cast::<u64>().read_unaligned();
            let w3 = s.add(24).cast::<u64>().read_unaligned();
            let w4 = s.add(32).cast::<u64>().read_unaligned();
            let w5 = s.add(40).cast::<u64>().read_unaligned();
            let w6 = s.add(48).cast::<u64>().read_unaligned();
            let w7 = s.add(56).cast::<u64>().read_unaligned();
            d.add(0).write_volatile(w0);
            d.add(1).write_volatile(w1);
            d.add(2).write_volatile(w2);
            d.add(3).write_volatile(w3);
            d.add(4).write_volatile(w4);
            d.add(5).write_volatile(w5);
            d.add(6).write_volatile(w6);
            d.add(7).write_volatile(w7);
        }
        offset += 64;
    }

    let tail_qwords_end = offset + ((byte_len - offset) & !7usize);
    while offset < tail_qwords_end {
        unsafe {
            let w = src.add(offset).cast::<u64>().read_unaligned();
            dst.add(offset).cast::<u64>().write_volatile(w);
        }
        offset += 8;
    }

    while offset < byte_len {
        unsafe {
            dst.add(offset).write_volatile(src.add(offset).read());
        }
        offset += 1;
    }
}

pub struct Framebuffer {
    info: FramebufferInfo,
    backbuffer: Option<Vec<u32>>,
    blur_sr: Vec<u8>,
    blur_sg: Vec<u8>,
    blur_sb: Vec<u8>,
    blur_tr: Vec<u8>,
    blur_tg: Vec<u8>,
    blur_tb: Vec<u8>,
    glass_cache: GlassCache,
    wc_state: AtomicU8,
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
                let needed = n.saturating_mul(4);
                let free = crate::mem::heap::stats().free_bytes;
                if free >= needed.saturating_add(16 * 1024 * 1024) {
                    Some(alloc::vec![0u32; n])
                } else {
                    None
                }
            }
            _ => None,
        };
        Self {
            info,
            backbuffer,
            blur_sr: Vec::new(),
            blur_sg: Vec::new(),
            blur_sb: Vec::new(),
            blur_tr: Vec::new(),
            blur_tg: Vec::new(),
            blur_tb: Vec::new(),
            glass_cache: GlassCache::new(),
            wc_state: AtomicU8::new(0),
        }
    }

    /// Remaps the linear hardware GOP framebuffer as Write-Combining (`WC`) via `IA32_PAT` slot
    /// `PA4`. Guarded so each `Framebuffer` attempts remapping at most once; callers must not
    /// invoke this on heap-backed software test framebuffers.
    #[allow(dead_code)]
    pub fn enable_framebuffer_wc(&self) -> bool {
        match self.wc_state.load(Ordering::Acquire) {
            1 => return true,
            2 => return false,
            _ => {}
        }
        if self.info.addr.is_null() {
            self.wc_state.store(2, Ordering::Release);
            return false;
        }
        let Some(total_bytes) = self.info.pitch.checked_mul(self.info.height) else {
            self.wc_state.store(2, Ordering::Release);
            return false;
        };
        if total_bytes == 0 || !crate::mem::vmm::pat_wc_active() {
            self.wc_state.store(2, Ordering::Release);
            return false;
        }
        let ok = crate::mem::vmm::remap_range_write_combining(self.info.addr as u64, total_bytes)
            .is_ok();
        self.wc_state.store(if ok { 1 } else { 2 }, Ordering::Release);
        ok
    }

    pub fn width(&self) -> usize {
        self.info.width
    }

    pub fn height(&self) -> usize {
        self.info.height
    }

    pub fn info(&self) -> FramebufferInfo {
        self.info
    }

    pub fn resolution_tier(&self) -> &'static str {
        if self.info.width >= 3840 || self.info.height >= 2160 {
            "4K UHD"
        } else if self.info.width >= 2560 || self.info.height >= 1440 {
            "2K QHD"
        } else if self.info.width >= 1920 || self.info.height >= 1080 {
            "1080p FHD"
        } else {
            "HD"
        }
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

    #[inline]
    pub fn get_pixel(&self, x: usize, y: usize) -> Color {
        Color::unpack(self.get_pixel_raw(x, y), &self.info)
    }

    /// Alpha-blends `color` over the existing framebuffer pixel at `(x, y)` (`alpha` in `0..=255`).
    #[inline]
    pub fn blend_pixel(&mut self, x: usize, y: usize, color: Color, alpha: u8) {
        if alpha == 0 || x >= self.info.width || y >= self.info.height {
            return;
        }
        if alpha == 255 {
            self.put_pixel(x, y, color);
            return;
        }
        let info = self.info;
        if let Some(ref mut bb) = self.backbuffer {
            let idx = y * info.width + x;
            let dst = Color::unpack(bb[idx], &info);
            bb[idx] = color.blend(dst, alpha).pack(&info);
            return;
        }
        let dst = self.get_pixel(x, y);
        self.put_pixel(x, y, color.blend(dst, alpha));
    }

    /// Copies a sub-rectangle from a pre-packed `u32` pixel buffer (`src_w x src_h`) into `(dst_x, dst_y)`.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_raw_rect(
        &mut self,
        dst_x: usize,
        dst_y: usize,
        src_w: usize,
        src_h: usize,
        src_x: usize,
        src_y: usize,
        w: usize,
        h: usize,
        buf: &[u32],
    ) {
        if w == 0 || h == 0 || src_w == 0 || src_h == 0 || buf.len() < src_w.saturating_mul(src_h) {
            return;
        }
        let copy_w = w
            .min(self.info.width.saturating_sub(dst_x))
            .min(src_w.saturating_sub(src_x));
        let copy_h = h
            .min(self.info.height.saturating_sub(dst_y))
            .min(src_h.saturating_sub(src_y));
        if copy_w == 0 || copy_h == 0 {
            return;
        }
        if let Some(ref mut bb) = self.backbuffer {
            let fb_w = self.info.width;
            for row in 0..copy_h {
                let s0 = (src_y + row) * src_w + src_x;
                let d0 = (dst_y + row) * fb_w + dst_x;
                bb[d0..d0 + copy_w].copy_from_slice(&buf[s0..s0 + copy_w]);
            }
            return;
        }
        for row in 0..copy_h {
            let s0 = (src_y + row) * src_w + src_x;
            let py = dst_y + row;
            for col in 0..copy_w {
                self.put_pixel_raw(dst_x + col, py, buf[s0 + col]);
            }
        }
    }

    /// Alpha-blends a solid rectangle over the current framebuffer contents (`alpha` in `0..=255`).
    pub fn fill_rect_alpha(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        color: Color,
        alpha: u8,
    ) {
        if w == 0 || h == 0 || alpha == 0 {
            return;
        }
        if alpha == 255 {
            self.fill_rect(x, y, w, h, color);
            return;
        }
        let x_end = x.saturating_add(w).min(self.info.width);
        let y_end = y.saturating_add(h).min(self.info.height);
        if x >= x_end || y >= y_end {
            return;
        }
        let info = self.info;
        if let Some(ref mut bb) = self.backbuffer {
            let width = info.width;
            for py in y..y_end {
                let row_off = py * width;
                for px in x..x_end {
                    let dst = Color::unpack(bb[row_off + px], &info);
                    bb[row_off + px] = color.blend(dst, alpha).pack(&info);
                }
            }
            return;
        }
        for py in y..y_end {
            for px in x..x_end {
                self.blend_pixel(px, py, color, alpha);
            }
        }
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
                if self.info.bpp == 32 {
                    copy_scanline_wc_64b(
                        dst_ptr,
                        src_row.as_ptr().cast::<u8>(),
                        src_row.len().saturating_mul(4),
                    );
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
        if crate::mem::vmm::pat_wc_active() {
            unsafe {
                core::arch::asm!("sfence", options(nostack, preserves_flags));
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
        let info = self.info;
        let solid = denom == 0 || top == bottom;

        if let Some(ref mut bb) = self.backbuffer {
            let width = info.width;
            if solid {
                let raw = top.pack(&info);
                for py in ry..y_end {
                    bb[py * width + rx..py * width + x_end].fill(raw);
                }
                return;
            }
            let den_i = denom as i64;
            let r0 = (top.r as i64) << 16;
            let g0 = (top.g as i64) << 16;
            let b0 = (top.b as i64) << 16;
            let dr = bottom.r as i64 - top.r as i64;
            let dg = bottom.g as i64 - top.g as i64;
            let db = bottom.b as i64 - top.b as i64;

            for py in ry..y_end {
                let num = py.saturating_sub(grad_y0).min(denom) as i64;
                let r_q16 = r0 + ((dr * num) << 16) / den_i;
                let g_q16 = g0 + ((dg * num) << 16) / den_i;
                let b_q16 = b0 + ((db * num) << 16) / den_i;
                let bayer_row = (py & 3) * 4;
                let mut row_raw = [0u32; 4];
                for col_mod in 0..4usize {
                    let dith = BAYER4_Q16[bayer_row + col_mod] as i64;
                    let r = ((r_q16 + dith) >> 16).clamp(0, 255) as u8;
                    let g = ((g_q16 + dith) >> 16).clamp(0, 255) as u8;
                    let b = ((b_q16 + dith) >> 16).clamp(0, 255) as u8;
                    row_raw[col_mod] = Color::rgb(r, g, b).pack(&info);
                }
                let row_off = py * width;
                if row_raw[0] == row_raw[1]
                    && row_raw[0] == row_raw[2]
                    && row_raw[0] == row_raw[3]
                {
                    bb[row_off + rx..row_off + x_end].fill(row_raw[0]);
                } else {
                    for px in rx..x_end {
                        bb[row_off + px] = row_raw[px & 3];
                    }
                }
            }
            return;
        }

        if info.addr.is_null() {
            return;
        }
        let bpp_bytes = match info.bpp {
            32 => 4usize,
            24 => 3usize,
            _ => return,
        };
        let den_i = denom.max(1) as i64;
        let r0 = (top.r as i64) << 16;
        let g0 = (top.g as i64) << 16;
        let b0 = (top.b as i64) << 16;
        let dr = bottom.r as i64 - top.r as i64;
        let dg = bottom.g as i64 - top.g as i64;
        let db = bottom.b as i64 - top.b as i64;
        let solid_raw = top.pack(&info);

        for py in ry..y_end {
            let Some(row_base) = py.checked_mul(info.pitch) else {
                break;
            };
            if solid {
                for px in rx..x_end {
                    if let Some(offset) = px.checked_mul(bpp_bytes).and_then(|dx| row_base.checked_add(dx)) {
                        unsafe {
                            Self::write_vram_raw_at(info.addr, info.bpp, offset, solid_raw);
                        }
                    }
                }
                continue;
            }
            let num = py.saturating_sub(grad_y0).min(denom) as i64;
            let r_q16 = r0 + ((dr * num) << 16) / den_i;
            let g_q16 = g0 + ((dg * num) << 16) / den_i;
            let b_q16 = b0 + ((db * num) << 16) / den_i;
            let bayer_row = (py & 3) * 4;
            let mut row_raw = [0u32; 4];
            for col_mod in 0..4usize {
                let dith = BAYER4_Q16[bayer_row + col_mod] as i64;
                let r = ((r_q16 + dith) >> 16).clamp(0, 255) as u8;
                let g = ((g_q16 + dith) >> 16).clamp(0, 255) as u8;
                let b = ((b_q16 + dith) >> 16).clamp(0, 255) as u8;
                row_raw[col_mod] = Color::rgb(r, g, b).pack(&info);
            }
            for px in rx..x_end {
                if let Some(offset) = px.checked_mul(bpp_bytes).and_then(|dx| row_base.checked_add(dx)) {
                    unsafe {
                        Self::write_vram_raw_at(info.addr, info.bpp, offset, row_raw[px & 3]);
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

    /// Scales an RGB image (`img_w x img_h`) into a pre-packed `dw x dh` `Vec<u32>` using
    /// pure-integer 8-bit fixed-point bilinear interpolation (`fit`: `0=Cover`, `1=Stretch`, `2=Tile`).
    pub fn pack_bilinear_rgb_image(
        &self,
        dw: usize,
        dh: usize,
        img_w: usize,
        img_h: usize,
        pixels: &[Color],
        fit: u8,
    ) -> Vec<u32> {
        let mut out = alloc::vec![0u32; dw.saturating_mul(dh)];
        if dw == 0
            || dh == 0
            || img_w == 0
            || img_h == 0
            || pixels.len() < img_w.saturating_mul(img_h)
        {
            return out;
        }
        let info = self.info;
        if fit == 2 {
            let mut packed_src = Vec::with_capacity(img_w * img_h);
            for &c in &pixels[..img_w * img_h] {
                packed_src.push(c.pack(&info));
            }
            for py in 0..dh {
                let sy = py % img_h;
                let src_row = sy * img_w;
                let dst_row = py * dw;
                for px in 0..dw {
                    out[dst_row + px] = packed_src[src_row + (px % img_w)];
                }
            }
            return out;
        }

        let (crop_x, crop_y, crop_w, crop_h) = compute_fit_crop(dw, dh, img_w, img_h, fit);
        let x_lut = build_bilinear_lut(dw, dw, crop_x, crop_w, img_w);

        for py in 0..dh {
            let (y0, y1, fy) = sample_bilinear_axis(py, dh, crop_y, crop_h, img_h);
            let inv_y = 256 - fy;
            let row0 = y0 * img_w;
            let row1 = y1 * img_w;
            let dst_row = py * dw;
            let bayer_row = (py & 3) * 4;
            for (px, &(x0, x1, fx)) in x_lut.iter().enumerate() {
                let inv_x = 256 - fx;
                let w00 = inv_x * inv_y;
                let w10 = fx * inv_y;
                let w01 = inv_x * fy;
                let w11 = fx * fy;
                let c00 = pixels[row0 + x0];
                let c10 = pixels[row0 + x1];
                let c01 = pixels[row1 + x0];
                let c11 = pixels[row1 + x1];
                let dith = BAYER4_Q16[bayer_row + (px & 3)];
                let r = ((c00.r as u32 * w00
                    + c10.r as u32 * w10
                    + c01.r as u32 * w01
                    + c11.r as u32 * w11
                    + dith)
                    >> 16)
                    .min(255) as u8;
                let g = ((c00.g as u32 * w00
                    + c10.g as u32 * w10
                    + c01.g as u32 * w01
                    + c11.g as u32 * w11
                    + dith)
                    >> 16)
                    .min(255) as u8;
                let b = ((c00.b as u32 * w00
                    + c10.b as u32 * w10
                    + c01.b as u32 * w01
                    + c11.b as u32 * w11
                    + dith)
                    >> 16)
                    .min(255) as u8;
                out[dst_row + px] = Color::rgb(r, g, b).pack(&info);
            }
        }
        out
    }

    /// Blits a decoded RGB image (`img_w x img_h`) into `(dx, dy, dw, dh)` using pure-integer
    /// bilinear upscaling (`fit`: `0 = Cover`, `1 = Stretch`, `2 = Tile`).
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
        let info = self.info;

        if fit == 2 {
            let mut row_packed = alloc::vec![0u32; img_w];
            let mut last_sy: Option<usize> = None;
            for py in 0..draw_h {
                let sy = py % img_h;
                if last_sy != Some(sy) {
                    let row_off = sy * img_w;
                    for i in 0..img_w {
                        row_packed[i] = pixels[row_off + i].pack(&info);
                    }
                    last_sy = Some(sy);
                }
                let dst_y = dy + py;
                if let Some(ref mut bb) = self.backbuffer {
                    let dst_start = dst_y * info.width + dx;
                    let dst_slice = &mut bb[dst_start..dst_start + draw_w];
                    for px in 0..draw_w {
                        dst_slice[px] = row_packed[px % img_w];
                    }
                } else {
                    for px in 0..draw_w {
                        self.put_pixel_raw(dx + px, dst_y, row_packed[px % img_w]);
                    }
                }
            }
            return;
        }

        let (crop_x, crop_y, crop_w, crop_h) = compute_fit_crop(dw, dh, img_w, img_h, fit);
        let x_lut = build_bilinear_lut(draw_w, dw, crop_x, crop_w, img_w);

        for py in 0..draw_h {
            let (y0, y1, fy) = sample_bilinear_axis(py, dh, crop_y, crop_h, img_h);
            let inv_y = 256 - fy;
            let row0 = y0 * img_w;
            let row1 = y1 * img_w;
            let dst_y = dy + py;

            if let Some(ref mut bb) = self.backbuffer {
                let dst_start = dst_y * info.width + dx;
                let dst_slice = &mut bb[dst_start..dst_start + draw_w];
                for (px, &(x0, x1, fx)) in x_lut.iter().enumerate() {
                    let inv_x = 256 - fx;
                    let w00 = inv_x * inv_y;
                    let w10 = fx * inv_y;
                    let w01 = inv_x * fy;
                    let w11 = fx * fy;
                    let c00 = pixels[row0 + x0];
                    let c10 = pixels[row0 + x1];
                    let c01 = pixels[row1 + x0];
                    let c11 = pixels[row1 + x1];
                    let r = ((c00.r as u32 * w00
                        + c10.r as u32 * w10
                        + c01.r as u32 * w01
                        + c11.r as u32 * w11
                        + 32_768)
                        >> 16) as u8;
                    let g = ((c00.g as u32 * w00
                        + c10.g as u32 * w10
                        + c01.g as u32 * w01
                        + c11.g as u32 * w11
                        + 32_768)
                        >> 16) as u8;
                    let b = ((c00.b as u32 * w00
                        + c10.b as u32 * w10
                        + c01.b as u32 * w01
                        + c11.b as u32 * w11
                        + 32_768)
                        >> 16) as u8;
                    dst_slice[px] = Color::rgb(r, g, b).pack(&info);
                }
            } else {
                for (px, &(x0, x1, fx)) in x_lut.iter().enumerate() {
                    let inv_x = 256 - fx;
                    let w00 = inv_x * inv_y;
                    let w10 = fx * inv_y;
                    let w01 = inv_x * fy;
                    let w11 = fx * fy;
                    let c00 = pixels[row0 + x0];
                    let c10 = pixels[row0 + x1];
                    let c01 = pixels[row1 + x0];
                    let c11 = pixels[row1 + x1];
                    let r = ((c00.r as u32 * w00
                        + c10.r as u32 * w10
                        + c01.r as u32 * w01
                        + c11.r as u32 * w11
                        + 32_768)
                        >> 16) as u8;
                    let g = ((c00.g as u32 * w00
                        + c10.g as u32 * w10
                        + c01.g as u32 * w01
                        + c11.g as u32 * w11
                        + 32_768)
                        >> 16) as u8;
                    let b = ((c00.b as u32 * w00
                        + c10.b as u32 * w10
                        + c01.b as u32 * w01
                        + c11.b as u32 * w11
                        + 32_768)
                        >> 16) as u8;
                    self.put_pixel(dx + px, dst_y, Color::rgb(r, g, b));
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

    /// Fills a rounded rectangle with 4x4 subpixel anti-aliased corners (`no_std`, pure integer).
    pub fn fill_rounded_rect(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        color: Color,
    ) {
        self.fill_rounded_rect_alpha(x, y, w, h, radius, color, 255);
    }

    /// Alpha-blends an anti-aliased rounded rectangle over the framebuffer (`alpha` in `0..=255`).
    pub fn fill_rounded_rect_alpha(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        color: Color,
        alpha: u8,
    ) {
        if w == 0 || h == 0 || alpha == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).min(48);
        if r <= 1 {
            self.fill_rect_alpha(x, y, w, h, color, alpha);
            return;
        }
        let mid_w = w.saturating_sub(r * 2);
        // Middle non-corner vertical band
        if h > r * 2 {
            self.fill_rect_alpha(x, y + r, w, h - r * 2, color, alpha);
        }
        // Top & bottom center spans between corner boxes
        if mid_w > 0 {
            self.fill_rect_alpha(x + r, y, mid_w, r, color, alpha);
            self.fill_rect_alpha(x + r, y + h - r, mid_w, r, color, alpha);
        }
        // 4 anti-aliased corner quadrants (4x4 integer supersampling)
        for ly in 0..r {
            let top_y = y + ly;
            let bot_y = y + h - 1 - ly;
            for lx in 0..r {
                let cov = corner_cov_4x4(r, lx, ly);
                if cov == 0 {
                    continue;
                }
                let eff = (((cov as u16) * (alpha as u16) + 127) / 255) as u8;
                if eff == 0 {
                    continue;
                }
                let left_x = x + lx;
                let right_x = x + w - 1 - lx;
                self.blend_pixel(left_x, top_y, color, eff);
                self.blend_pixel(right_x, top_y, color, eff);
                self.blend_pixel(left_x, bot_y, color, eff);
                self.blend_pixel(right_x, bot_y, color, eff);
            }
        }
    }

    /// Fills a vertical gradient clipped smoothly inside an anti-aliased rounded rectangle.
    pub fn fill_rounded_gradient_v(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        top: Color,
        bottom: Color,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).min(48);
        let denom = h.saturating_sub(1);
        for row in 0..h {
            let col = if denom == 0 {
                top
            } else {
                Color::rgb(
                    lerp_u8(top.r, bottom.r, row, denom),
                    lerp_u8(top.g, bottom.g, row, denom),
                    lerp_u8(top.b, bottom.b, row, denom),
                )
            };
            let py = y + row;
            if r <= 1 || (row >= r && row + r < h) {
                self.fill_rect(x, py, w, 1, col);
            } else {
                let ly = if row < r { row } else { h - 1 - row };
                if w > r * 2 {
                    self.fill_rect(x + r, py, w - r * 2, 1, col);
                }
                for lx in 0..r {
                    let cov = corner_cov_4x4(r, lx, ly);
                    if cov > 0 {
                        self.blend_pixel(x + lx, py, col, cov);
                        self.blend_pixel(x + w - 1 - lx, py, col, cov);
                    }
                }
            }
        }
    }

    /// Fills a vertical gradient with rounded top-left and top-right corners only (macOS titlebars).
    pub fn fill_top_rounded_gradient_v(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        top: Color,
        bottom: Color,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h).min(48);
        let denom = h.saturating_sub(1);
        for row in 0..h {
            let col = if denom == 0 {
                top
            } else {
                Color::rgb(
                    lerp_u8(top.r, bottom.r, row, denom),
                    lerp_u8(top.g, bottom.g, row, denom),
                    lerp_u8(top.b, bottom.b, row, denom),
                )
            };
            let py = y + row;
            if r <= 1 || row >= r {
                self.fill_rect(x, py, w, 1, col);
            } else {
                if w > r * 2 {
                    self.fill_rect(x + r, py, w - r * 2, 1, col);
                }
                for lx in 0..r {
                    let cov = corner_cov_4x4(r, lx, row);
                    if cov > 0 {
                        self.blend_pixel(x + lx, py, col, cov);
                        self.blend_pixel(x + w - 1 - lx, py, col, cov);
                    }
                }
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
        self.draw_rounded_rect_outline_alpha(x, y, w, h, radius, color, 255);
    }

    /// Draws a translucent 1px anti-aliased rounded outline (`alpha` in `0..=255`) for glass & hairline rims.
    pub fn draw_rounded_rect_outline_alpha(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        color: Color,
        alpha: u8,
    ) {
        if w < 2 || h < 2 || alpha == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).min(48);
        if r <= 1 {
            self.fill_rect_alpha(x, y, w, 1, color, alpha);
            self.fill_rect_alpha(x, y + h - 1, w, 1, color, alpha);
            if h > 2 {
                self.fill_rect_alpha(x, y + 1, 1, h - 2, color, alpha);
                self.fill_rect_alpha(x + w - 1, y + 1, 1, h - 2, color, alpha);
            }
            return;
        }
        let mid_w = w.saturating_sub(r * 2);
        if mid_w > 0 {
            self.fill_rect_alpha(x + r, y, mid_w, 1, color, alpha);
            self.fill_rect_alpha(x + r, y + h - 1, mid_w, 1, color, alpha);
        }
        if h > r * 2 {
            self.fill_rect_alpha(x, y + r, 1, h - r * 2, color, alpha);
            self.fill_rect_alpha(x + w - 1, y + r, 1, h - r * 2, color, alpha);
        }
        // Smooth 4x4 subpixel anti-aliased ring coverage in the 4 corners
        let r_out = r as isize;
        let r_in = (r_out - 1).max(0);
        for ly in 0..r {
            let top_y = y + ly;
            let bot_y = y + h - 1 - ly;
            for lx in 0..r {
                let c_out = corner_cov_4x4(r, lx, ly);
                if c_out == 0 {
                    continue;
                }
                let c_in = if r_in > 0 && lx >= 1 && ly >= 1 {
                    corner_cov_4x4(r_in as usize, lx - 1, ly - 1)
                } else {
                    0
                };
                let ring = c_out.saturating_sub(c_in);
                if ring == 0 {
                    continue;
                }
                let eff = (((ring as u16) * (alpha as u16) + 127) / 255) as u8;
                if eff == 0 {
                    continue;
                }
                let left_x = x + lx;
                let right_x = x + w - 1 - lx;
                self.blend_pixel(left_x, top_y, color, eff);
                self.blend_pixel(right_x, top_y, color, eff);
                self.blend_pixel(left_x, bot_y, color, eff);
                self.blend_pixel(right_x, bot_y, color, eff);
            }
        }
    }

    /// Fills a continuous-curvature Apple-style `n=4` superellipse squircle with `alpha` blending.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_squircle_alpha(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        color: Color,
        alpha: u8,
    ) {
        if w == 0 || h == 0 || alpha == 0 {
            return;
        }
        let rad = r.min(w / 2).min(h / 2).max(1);
        let inset = rad;
        if h > inset * 2 {
            self.fill_rect_alpha(x, y + inset, w, h - inset * 2, color, alpha);
        }
        if w > inset * 2 {
            self.fill_rect_alpha(x + inset, y, w - inset * 2, inset, color, alpha);
            self.fill_rect_alpha(x + inset, y + h - inset, w - inset * 2, inset, color, alpha);
        }
        for ly in 0..inset {
            let ty = y + ly;
            let by = y + h - 1 - ly;
            for lx in 0..inset {
                let cov = squircle_corner_cov_4x4(rad, lx, ly);
                if cov == 0 {
                    continue;
                }
                let eff = (((cov as u16) * (alpha as u16) + 127) / 255) as u8;
                if eff == 0 {
                    continue;
                }
                let lx_p = x + lx;
                let rx_p = x + w - 1 - lx;
                self.blend_pixel(lx_p, ty, color, eff);
                self.blend_pixel(rx_p, ty, color, eff);
                self.blend_pixel(lx_p, by, color, eff);
                self.blend_pixel(rx_p, by, color, eff);
            }
        }
    }

    /// Fills a vertical gradient clipped smoothly inside an `n=4` superellipse squircle.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_squircle_gradient_v(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        top: Color,
        bottom: Color,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        let rad = r.min(w / 2).min(h / 2).max(1);
        let denom = h.saturating_sub(1);
        for row in 0..h {
            let col = if denom == 0 {
                top
            } else {
                Color::rgb(
                    lerp_u8(top.r, bottom.r, row, denom),
                    lerp_u8(top.g, bottom.g, row, denom),
                    lerp_u8(top.b, bottom.b, row, denom),
                )
            };
            let py = y + row;
            if row >= rad && row + rad < h {
                self.fill_rect(x, py, w, 1, col);
            } else {
                let ly = if row < rad { row } else { h - 1 - row };
                if w > rad * 2 {
                    self.fill_rect(x + rad, py, w - rad * 2, 1, col);
                }
                for lx in 0..rad {
                    let cov = squircle_corner_cov_4x4(rad, lx, ly);
                    if cov > 0 {
                        self.blend_pixel(x + lx, py, col, cov);
                        self.blend_pixel(x + w - 1 - lx, py, col, cov);
                    }
                }
            }
        }
    }

    /// Fills a vertical gradient clipped strictly to the top cap of an `n=4` superellipse squircle.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_top_squircle_gradient_v(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        top: Color,
        bottom: Color,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        let rad = r.min(w / 2).max(1);
        let denom = h.saturating_sub(1);
        for row in 0..h {
            let col = if denom == 0 {
                top
            } else {
                Color::rgb(
                    lerp_u8(top.r, bottom.r, row, denom),
                    lerp_u8(top.g, bottom.g, row, denom),
                    lerp_u8(top.b, bottom.b, row, denom),
                )
            };
            let py = y + row;
            if row >= rad {
                self.fill_rect(x, py, w, 1, col);
            } else {
                if w > rad * 2 {
                    self.fill_rect(x + rad, py, w - rad * 2, 1, col);
                }
                for lx in 0..rad {
                    let cov = squircle_corner_cov_4x4(rad, lx, row);
                    if cov > 0 {
                        self.blend_pixel(x + lx, py, col, cov);
                        self.blend_pixel(x + w - 1 - lx, py, col, cov);
                    }
                }
            }
        }
    }

    /// Draws an anti-aliased 1px specular rim following an `n=4` superellipse squircle perimeter.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_squircle_rim_aa(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        color: Color,
        alpha: u8,
    ) {
        if w < 3 || h < 3 || alpha == 0 {
            return;
        }
        let rad = r.min(w / 2).min(h / 2).max(1);
        let mid_w = w.saturating_sub(rad * 2);
        if mid_w > 0 {
            self.fill_rect_alpha(x + rad, y, mid_w, 1, color, alpha);
            self.fill_rect_alpha(x + rad, y + h - 1, mid_w, 1, color, alpha / 2);
        }
        if h > rad * 2 {
            let side_a = ((alpha as u16) * 72 / 100) as u8;
            self.fill_rect_alpha(x, y + rad, 1, h - rad * 2, color, side_a);
            self.fill_rect_alpha(x + w - 1, y + rad, 1, h - rad * 2, color, side_a);
        }
        let inner_rad = rad.saturating_sub(1);
        for ly in 0..rad {
            let ty = y + ly;
            let by = y + h - 1 - ly;
            let top_fade = alpha;
            let bot_fade = alpha / 2;
            for lx in 0..rad {
                let c_out = squircle_corner_cov_4x4(rad, lx, ly);
                if c_out == 0 {
                    continue;
                }
                let c_in = if inner_rad > 0 && lx >= 1 && ly >= 1 {
                    squircle_corner_cov_4x4(inner_rad, lx - 1, ly - 1)
                } else {
                    0
                };
                let ring = c_out.saturating_sub(c_in);
                if ring == 0 {
                    continue;
                }
                let eff_top = (((ring as u16) * (top_fade as u16) + 127) / 255) as u8;
                let eff_bot = (((ring as u16) * (bot_fade as u16) + 127) / 255) as u8;
                let lx_p = x + lx;
                let rx_p = x + w - 1 - lx;
                if eff_top > 0 {
                    self.blend_pixel(lx_p, ty, color, eff_top);
                    self.blend_pixel(rx_p, ty, color, eff_top);
                }
                if eff_bot > 0 {
                    self.blend_pixel(lx_p, by, color, eff_bot);
                    self.blend_pixel(rx_p, by, color, eff_bot);
                }
            }
        }
    }

    /// Draws an anti-aliased horizontal capsule (pill shape) with rounded end caps.
    #[allow(dead_code)]
    pub fn draw_capsule_aa(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        color: Color,
        alpha: u8,
    ) {
        if w == 0 || h == 0 || alpha == 0 {
            return;
        }
        let r = (h / 2).min(w / 2);
        self.fill_rounded_rect_alpha(x, y, w, h, r, color, alpha);
    }

    /// Draws a 4x4 anti-aliased circle with smooth radial interpolation from `inner` to `outer`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_circle_radial_aa(
        &mut self,
        cx_2: isize,
        cy_2: isize,
        r_2: isize,
        inner: Color,
        outer: Color,
        alpha: u8,
    ) {
        if r_2 <= 0 || alpha == 0 {
            return;
        }
        let cx8 = cx_2 * 4;
        let cy8 = cy_2 * 4;
        let r8 = r_2 * 4;
        let r8_sq = (r8 as i64) * (r8 as i64);

        let min_x = ((cx_2 - r_2) / 2 - 1).max(0) as usize;
        let max_x = (((cx_2 + r_2) / 2 + 1).min(self.info.width as isize - 1)).max(0) as usize;
        let min_y = ((cy_2 - r_2) / 2 - 1).max(0) as usize;
        let max_y = (((cy_2 + r_2) / 2 + 1).min(self.info.height as isize - 1)).max(0) as usize;

        for py in min_y..=max_y {
            let py8 = (py as isize) * 8;
            for px in min_x..=max_x {
                let px8 = (px as isize) * 8;
                let mut hits = 0u16;
                for sy in 0..4isize {
                    let dy = (py8 + sy * 2 + 1 - cy8) as i64;
                    let dy2 = dy * dy;
                    for sx in 0..4isize {
                        let dx = (px8 + sx * 2 + 1 - cx8) as i64;
                        if dx * dx + dy2 <= r8_sq {
                            hits += 1;
                        }
                    }
                }
                if hits > 0 {
                    let dx_c = (px8 + 4 - cx8) as i64;
                    let dy_c = (py8 + 4 - cy8) as i64;
                    let d2 = (dx_c * dx_c + dy_c * dy_c).min(r8_sq);
                    let t = ((d2 * 255) / r8_sq.max(1)) as usize;
                    let col = Color::rgb(
                        lerp_u8(inner.r, outer.r, t, 255),
                        lerp_u8(inner.g, outer.g, t, 255),
                        lerp_u8(inner.b, outer.b, t, 255),
                    );
                    let cov = ((hits * 255 + 8) / 16) as u16;
                    let eff = ((cov * alpha as u16 + 127) / 255) as u8;
                    if eff > 0 {
                        self.blend_pixel(px, py, col, eff);
                    }
                }
            }
        }
    }

    /// Draws an anti-aliased hollow ring between `r_inner_2` and `r_outer_2` (half-pixel units).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_ring_aa(
        &mut self,
        cx_2: isize,
        cy_2: isize,
        r_outer_2: isize,
        r_inner_2: isize,
        color: Color,
        alpha: u8,
    ) {
        if r_outer_2 <= 0 || alpha == 0 {
            return;
        }
        let cx8 = cx_2 * 4;
        let cy8 = cy_2 * 4;
        let ro8 = r_outer_2 * 4;
        let ri8 = r_inner_2.max(0) * 4;
        let ro_sq = (ro8 as i64) * (ro8 as i64);
        let ri_sq = (ri8 as i64) * (ri8 as i64);

        let min_x = ((cx_2 - r_outer_2) / 2 - 1).max(0) as usize;
        let max_x = (((cx_2 + r_outer_2) / 2 + 1).min(self.info.width as isize - 1)).max(0) as usize;
        let min_y = ((cy_2 - r_outer_2) / 2 - 1).max(0) as usize;
        let max_y = (((cy_2 + r_outer_2) / 2 + 1).min(self.info.height as isize - 1)).max(0) as usize;

        for py in min_y..=max_y {
            let py8 = (py as isize) * 8;
            for px in min_x..=max_x {
                let px8 = (px as isize) * 8;
                let mut hits = 0u16;
                for sy in 0..4isize {
                    let dy = (py8 + sy * 2 + 1 - cy8) as i64;
                    let dy2 = dy * dy;
                    for sx in 0..4isize {
                        let dx = (px8 + sx * 2 + 1 - cx8) as i64;
                        let d2 = dx * dx + dy2;
                        if d2 <= ro_sq && d2 >= ri_sq {
                            hits += 1;
                        }
                    }
                }
                if hits > 0 {
                    let cov = ((hits * 255 + 8) / 16) as u16;
                    let eff = ((cov * alpha as u16 + 127) / 255) as u8;
                    if eff > 0 {
                        self.blend_pixel(px, py, color, eff);
                    }
                }
            }
        }
    }

    /// Draws a smooth 4x4 anti-aliased filled circle using half-pixel integer coordinates
    /// (`cx_2 = 2 * cx`, `cy_2 = 2 * cy`, `r_2 = 2 * radius`).
    pub fn draw_circle_aa(&mut self, cx_2: isize, cy_2: isize, r_2: isize, color: Color) {
        self.draw_circle_aa_alpha(cx_2, cy_2, r_2, color, 255);
    }

    /// Draws an alpha-blended 4x4 anti-aliased filled circle using half-pixel integer coordinates.
    pub fn draw_circle_aa_alpha(
        &mut self,
        cx_2: isize,
        cy_2: isize,
        r_2: isize,
        color: Color,
        alpha: u8,
    ) {
        if r_2 <= 0 || alpha == 0 {
            return;
        }
        let cx8 = cx_2 * 4;
        let cy8 = cy_2 * 4;
        let r8 = r_2 * 4;
        let r8_sq = (r8 as i64) * (r8 as i64);

        let min_x = ((cx_2 - r_2) / 2 - 1).max(0) as usize;
        let max_x = (((cx_2 + r_2) / 2 + 1).min(self.info.width as isize - 1)).max(0) as usize;
        let min_y = ((cy_2 - r_2) / 2 - 1).max(0) as usize;
        let max_y = (((cy_2 + r_2) / 2 + 1).min(self.info.height as isize - 1)).max(0) as usize;

        for py in min_y..=max_y {
            let py8 = (py as isize) * 8;
            for px in min_x..=max_x {
                let px8 = (px as isize) * 8;
                let mut hits = 0u16;
                for sy in 0..4isize {
                    let dy = (py8 + sy * 2 + 1 - cy8) as i64;
                    let dy2 = dy * dy;
                    for sx in 0..4isize {
                        let dx = (px8 + sx * 2 + 1 - cx8) as i64;
                        if dx * dx + dy2 <= r8_sq {
                            hits += 1;
                        }
                    }
                }
                if hits > 0 {
                    let cov = ((hits * 255 + 8) / 16) as u16;
                    let eff = ((cov * alpha as u16 + 127) / 255) as u8;
                    if eff > 0 {
                        self.blend_pixel(px, py, color, eff);
                    }
                }
            }
        }
    }

    /// Draws a multi-layer translucent macOS-style soft drop shadow around `(x, y, w, h)`,
    /// skipping the interior `(x + r .. x + w - r, y + r .. y + h - r)` so shadows render ~8x faster
    /// and never darken pixels behind frosted-glass panels.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_soft_shadow(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        spread: usize,
        offset_y: usize,
        max_alpha: u8,
    ) {
        if w == 0 || h == 0 || max_alpha == 0 {
            return;
        }
        let r = radius.min(w / 2).min(h / 2).min(48);
        let hole_x0 = x.saturating_add(r);
        let hole_y0 = y.saturating_add(r);
        let hole_x1 = x.saturating_add(w).saturating_sub(r);
        let hole_y1 = y.saturating_add(h).saturating_sub(r);
        let has_hole = hole_x0 < hole_x1 && hole_y0 < hole_y1;

        let layers: [(usize, usize, u8); 6] = [
            (spread, offset_y + spread / 2, max_alpha / 10),
            ((spread * 4) / 5, offset_y + (spread * 2) / 5, max_alpha / 7),
            ((spread * 3) / 5, offset_y + spread / 4, max_alpha / 5),
            ((spread * 2) / 5, offset_y + 3, max_alpha / 4),
            (spread / 5, offset_y + 2, max_alpha / 3),
            (1, offset_y.min(2), max_alpha / 2),
        ];
        let black = Color::rgb(0, 0, 0);
        for &(exp, oy, a) in &layers {
            if a == 0 {
                continue;
            }
            let sx = x.saturating_sub(exp);
            let sy = y.saturating_add(oy).saturating_sub(exp / 3);
            let sw = w.saturating_add(exp * 2);
            let sh = h.saturating_add(exp + exp / 2);
            let sr = radius.saturating_add(exp / 2).min(sw / 2).min(sh / 2).min(48);
            if !has_hole {
                self.fill_rounded_rect_alpha(sx, sy, sw, sh, sr, black, a);
                continue;
            }
            // Top & bottom corner bands
            let mid_w = sw.saturating_sub(sr * 2);
            if mid_w > 0 {
                self.fill_rect_alpha_excl(sx + sr, sy, mid_w, sr, hole_x0, hole_y0, hole_x1, hole_y1, black, a);
                self.fill_rect_alpha_excl(
                    sx + sr,
                    sy + sh - sr,
                    mid_w,
                    sr,
                    hole_x0,
                    hole_y0,
                    hole_x1,
                    hole_y1,
                    black,
                    a,
                );
            }
            // Middle vertical band (excluding interior hole)
            if sh > sr * 2 {
                self.fill_rect_alpha_excl(
                    sx,
                    sy + sr,
                    sw,
                    sh - sr * 2,
                    hole_x0,
                    hole_y0,
                    hole_x1,
                    hole_y1,
                    black,
                    a,
                );
            }
            // 4 anti-aliased shadow corner quadrants
            for ly in 0..sr {
                let top_y = sy + ly;
                let bot_y = sy + sh - 1 - ly;
                for lx in 0..sr {
                    let cov = corner_cov_4x4(sr, lx, ly);
                    if cov == 0 {
                        continue;
                    }
                    let eff = (((cov as u16) * (a as u16) + 127) / 255) as u8;
                    if eff == 0 {
                        continue;
                    }
                    let left_x = sx + lx;
                    let right_x = sx + sw - 1 - lx;
                    if !(left_x >= hole_x0 && left_x < hole_x1 && top_y >= hole_y0 && top_y < hole_y1) {
                        self.blend_pixel(left_x, top_y, black, eff);
                    }
                    if !(right_x >= hole_x0 && right_x < hole_x1 && top_y >= hole_y0 && top_y < hole_y1) {
                        self.blend_pixel(right_x, top_y, black, eff);
                    }
                    if !(left_x >= hole_x0 && left_x < hole_x1 && bot_y >= hole_y0 && bot_y < hole_y1) {
                        self.blend_pixel(left_x, bot_y, black, eff);
                    }
                    if !(right_x >= hole_x0 && right_x < hole_x1 && bot_y >= hole_y0 && bot_y < hole_y1) {
                        self.blend_pixel(right_x, bot_y, black, eff);
                    }
                }
            }
        }
    }

    /// Alpha-blends rectangle `(x, y, w, h)` while skipping an interior axis-aligned cutout `(hx0..hx1, hy0..hy1)`.
    #[allow(clippy::too_many_arguments)]
    fn fill_rect_alpha_excl(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        hx0: usize,
        hy0: usize,
        hx1: usize,
        hy1: usize,
        color: Color,
        alpha: u8,
    ) {
        let x1 = x.saturating_add(w);
        let y1 = y.saturating_add(h);
        if x >= x1 || y >= y1 {
            return;
        }
        // No overlap with hole
        if x1 <= hx0 || x >= hx1 || y1 <= hy0 || y >= hy1 {
            self.fill_rect_alpha(x, y, w, h, color, alpha);
            return;
        }
        // Top strip above hole
        if y < hy0 {
            self.fill_rect_alpha(x, y, w, hy0 - y, color, alpha);
        }
        // Bottom strip below hole
        if y1 > hy1 {
            self.fill_rect_alpha(x, hy1, w, y1 - hy1, color, alpha);
        }
        // Left & right side strips alongside hole
        let mid_y0 = y.max(hy0);
        let mid_y1 = y1.min(hy1);
        if mid_y0 < mid_y1 {
            let mid_h = mid_y1 - mid_y0;
            if x < hx0 {
                self.fill_rect_alpha(x, mid_y0, hx0 - x, mid_h, color, alpha);
            }
            if x1 > hx1 {
                self.fill_rect_alpha(hx1, mid_y0, x1 - hx1, mid_h, color, alpha);
            }
        }
    }

    /// Renders a macOS-inspired frosted-glass panel by running a fast 2-pass separable integer
    /// box blur (`radius = 3`) on the background pixels behind `(x, y, w, h)`, tinting them,
    /// masking with 4x4 anti-aliased rounded corners, and drawing a subtle specular glass rim.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_glass_panel(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        tint: Color,
        tint_alpha: u8,
        border: Color,
        border_alpha: u8,
        specular_top: bool,
    ) {
        if w == 0 || h == 0 {
            return;
        }
        let x1 = x.saturating_add(w).min(self.info.width);
        let y1 = y.saturating_add(h).min(self.info.height);
        if x >= x1 || y >= y1 {
            return;
        }
        let bw = x1 - x;
        let bh = y1 - y;
        let info = self.info;

        let count = bw.saturating_mul(bh);
        let blur_mem_needed = count.saturating_mul(6);
        let blur_can_alloc = count <= self.blur_sr.capacity()
            || crate::mem::heap::stats().free_bytes >= blur_mem_needed.saturating_add(4 * 1024 * 1024);
        if count > 640_000 || !blur_can_alloc {
            // Safety cap against huge transient blur buffers; fall back to clean translucent fill.
            self.fill_rounded_rect_alpha(x, y, w, h, radius, tint, tint_alpha.max(200));
            if specular_top && w > 12 && h > 4 {
                let r_fb = radius.min(w / 2).min(h / 2).min(48);
                let span = w.saturating_sub(r_fb * 2);
                if span > 0 {
                    self.fill_rect_alpha(x + r_fb, y + 1, span, 1, Color::rgb(255, 255, 255), 40);
                }
            }
            if border_alpha > 0 {
                self.draw_rounded_rect_outline_alpha(x, y, w, h, radius, border, border_alpha);
            }
            return;
        }

        let r = radius.min(w / 2).min(h / 2).min(48);
        let tint_raw = tint.pack(&info);
        let cacheable = count <= MAX_GLASS_CACHE_PANEL_PIXELS;
        let key = if cacheable {
            Some(GlassCacheKey {
                x,
                y,
                w,
                h,
                bw,
                bh,
                radius: r,
                tint_raw,
                tint_alpha,
                specular_top,
                wall_gen: wallpaper::generation(),
                bg_sample_hash: self.hash_glass_bg(x, y, bw, bh),
            })
        } else {
            None
        };

        if let Some(ref k) = key {
            if let Some(hit_idx) = self.glass_cache.find(k) {
                GLASS_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
                let cached = &self.glass_cache.slots[hit_idx].pixels;
                blit_cached_glass(&info, &mut self.backbuffer, x, y, w, h, bw, bh, r, cached);
                if border_alpha > 0 {
                    self.draw_rounded_rect_outline_alpha(x, y, w, h, radius, border, border_alpha);
                }
                return;
            }
        }

        GLASS_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);

        self.blur_sr.clear();
        self.blur_sr.resize(count, 0);
        self.blur_sg.clear();
        self.blur_sg.resize(count, 0);
        self.blur_sb.clear();
        self.blur_sb.resize(count, 0);
        self.blur_tr.clear();
        self.blur_tr.resize(count, 0);
        self.blur_tg.clear();
        self.blur_tg.resize(count, 0);
        self.blur_tb.clear();
        self.blur_tb.resize(count, 0);

        let sr = &mut self.blur_sr;
        let sg = &mut self.blur_sg;
        let sb = &mut self.blur_sb;
        if let Some(ref bb) = self.backbuffer {
            let fb_w = info.width;
            for ry in 0..bh {
                let src_row = (y + ry) * fb_w + x;
                let dst_row = ry * bw;
                for rx in 0..bw {
                    let c = Color::unpack(bb[src_row + rx], &info);
                    sr[dst_row + rx] = c.r;
                    sg[dst_row + rx] = c.g;
                    sb[dst_row + rx] = c.b;
                }
            }
        } else {
            for ry in 0..bh {
                let dst_row = ry * bw;
                for rx in 0..bw {
                    let raw = read_vram_raw_info(&info, x + rx, y + ry);
                    let c = Color::unpack(raw, &info);
                    sr[dst_row + rx] = c.r;
                    sg[dst_row + rx] = c.g;
                    sb[dst_row + rx] = c.b;
                }
            }
        }

        // Two-pass separable box blur (br=5 then br=3) for Apple-style Gaussian liquid-glass frost
        let tr = &mut self.blur_tr;
        let tg = &mut self.blur_tg;
        let tb = &mut self.blur_tb;

        for &br in &[5usize, 3usize] {
            let diam = (br * 2 + 1) as u32;
            let half = diam / 2;
            // Horizontal pass
            for ry in 0..bh {
                let row = ry * bw;
                let mut acc_r = 0u32;
                let mut acc_g = 0u32;
                let mut acc_b = 0u32;
                for k in 0..=(br * 2) {
                    let sx = k.saturating_sub(br).min(bw - 1);
                    acc_r += sr[row + sx] as u32;
                    acc_g += sg[row + sx] as u32;
                    acc_b += sb[row + sx] as u32;
                }
                for rx in 0..bw {
                    tr[row + rx] = ((acc_r + half) / diam) as u8;
                    tg[row + rx] = ((acc_g + half) / diam) as u8;
                    tb[row + rx] = ((acc_b + half) / diam) as u8;
                    let out_x = rx.saturating_sub(br);
                    let in_x = (rx + br + 1).min(bw - 1);
                    acc_r = acc_r + sr[row + in_x] as u32 - sr[row + out_x] as u32;
                    acc_g = acc_g + sg[row + in_x] as u32 - sg[row + out_x] as u32;
                    acc_b = acc_b + sb[row + in_x] as u32 - sb[row + out_x] as u32;
                }
            }
            // Vertical pass
            for rx in 0..bw {
                let mut acc_r = 0u32;
                let mut acc_g = 0u32;
                let mut acc_b = 0u32;
                for k in 0..=(br * 2) {
                    let sy = k.saturating_sub(br).min(bh - 1);
                    let idx = sy * bw + rx;
                    acc_r += tr[idx] as u32;
                    acc_g += tg[idx] as u32;
                    acc_b += tb[idx] as u32;
                }
                for ry in 0..bh {
                    let idx = ry * bw + rx;
                    sr[idx] = ((acc_r + half) / diam) as u8;
                    sg[idx] = ((acc_g + half) / diam) as u8;
                    sb[idx] = ((acc_b + half) / diam) as u8;
                    let out_y = ry.saturating_sub(br);
                    let in_y = (ry + br + 1).min(bh - 1);
                    let out_idx = out_y * bw + rx;
                    let in_idx = in_y * bw + rx;
                    acc_r = acc_r + tr[in_idx] as u32 - tr[out_idx] as u32;
                    acc_g = acc_g + tg[in_idx] as u32 - tg[out_idx] as u32;
                    acc_b = acc_b + tb[in_idx] as u32 - tb[out_idx] as u32;
                }
            }
        }

        if let Some(k) = key {
            let slot_idx = self.glass_cache.allocate_slot(count);
            let cached = &mut self.glass_cache.slots[slot_idx].pixels;
            for ry in 0..bh {
                let row = ry * bw;
                let in_top = r > 1 && ry < r;
                let in_bot = r > 1 && ry + r >= h;
                let ly = if in_top {
                    ry
                } else if in_bot {
                    h - 1 - ry
                } else {
                    r
                };
                for rx in 0..bw {
                    let cov = if (in_top || in_bot) && (rx < r || rx + r >= w) {
                        let lx = if rx < r { rx } else { w - 1 - rx };
                        corner_cov_4x4(r, lx, ly)
                    } else {
                        255
                    };
                    if cov == 0 {
                        continue;
                    }
                    // +12% Apple vibrancy saturation lift (pure integer math)
                    let br_r = sr[row + rx] as i32;
                    let br_g = sg[row + rx] as i32;
                    let br_b = sb[row + rx] as i32;
                    let luma = (br_r * 77 + br_g * 150 + br_b * 29) >> 8;
                    let vib_r = (luma + ((br_r - luma) * 112) / 100).clamp(0, 255) as u8;
                    let vib_g = (luma + ((br_g - luma) * 112) / 100).clamp(0, 255) as u8;
                    let vib_b = (luma + ((br_b - luma) * 112) / 100).clamp(0, 255) as u8;
                    let blurred = Color::rgb(vib_r, vib_g, vib_b);
                    let mut col = tint.blend(blurred, tint_alpha);
                    if specular_top {
                        let spec_a = glass_specular_alpha(rx, ry, w, h, r);
                        if spec_a > 0 {
                            col = Color::rgb(255, 255, 255).blend(col, spec_a);
                        }
                    }
                    cached[row + rx] = col.pack(&info);
                }
            }
            self.glass_cache.slots[slot_idx].key = Some(k);
            blit_cached_glass(&info, &mut self.backbuffer, x, y, w, h, bw, bh, r, cached);
        } else {
            for ry in 0..bh {
                let py = y + ry;
                let row = ry * bw;
                let in_top = r > 1 && ry < r;
                let in_bot = r > 1 && ry + r >= h;
                let ly = if in_top {
                    ry
                } else if in_bot {
                    h - 1 - ry
                } else {
                    r
                };
                for rx in 0..bw {
                    let cov = if (in_top || in_bot) && (rx < r || rx + r >= w) {
                        let lx = if rx < r { rx } else { w - 1 - rx };
                        corner_cov_4x4(r, lx, ly)
                    } else {
                        255
                    };
                    if cov == 0 {
                        continue;
                    }
                    let br_r = sr[row + rx] as i32;
                    let br_g = sg[row + rx] as i32;
                    let br_b = sb[row + rx] as i32;
                    let luma = (br_r * 77 + br_g * 150 + br_b * 29) >> 8;
                    let vib_r = (luma + ((br_r - luma) * 112) / 100).clamp(0, 255) as u8;
                    let vib_g = (luma + ((br_g - luma) * 112) / 100).clamp(0, 255) as u8;
                    let vib_b = (luma + ((br_b - luma) * 112) / 100).clamp(0, 255) as u8;
                    let blurred = Color::rgb(vib_r, vib_g, vib_b);
                    let mut col = tint.blend(blurred, tint_alpha);
                    if specular_top {
                        let spec_a = glass_specular_alpha(rx, ry, w, h, r);
                        if spec_a > 0 {
                            col = Color::rgb(255, 255, 255).blend(col, spec_a);
                        }
                    }
                    let raw = col.pack(&info);
                    if cov == 255 {
                        write_pixel_raw_disjoint(&info, &mut self.backbuffer, x + rx, py, raw);
                    } else {
                        blend_pixel_disjoint(&info, &mut self.backbuffer, x + rx, py, col, cov);
                    }
                }
            }
        }

        if border_alpha > 0 {
            self.draw_rounded_rect_outline_alpha(x, y, w, h, radius, border, border_alpha);
        }
    }

    fn hash_glass_bg(&self, x: usize, y: usize, bw: usize, bh: usize) -> u64 {
        const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
        const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
        let max_x = bw.saturating_sub(1);
        let max_y = bh.saturating_sub(1);
        let xs = [
            x + (bw / 8).min(max_x),
            x + ((bw * 3) / 8).min(max_x),
            x + (bw / 2).min(max_x),
            x + ((bw * 7) / 8).min(max_x),
        ];
        let ys = [
            y + (bh / 6).min(max_y),
            y + (bh / 2).min(max_y),
            y + ((bh * 2) / 3).min(max_y),
            y + ((bh * 5) / 6).min(max_y),
        ];
        let mut h = FNV_OFFSET;
        if let Some(ref bb) = self.backbuffer {
            let fb_w = self.info.width;
            for &sy in &ys {
                let row = sy * fb_w;
                for &sx in &xs {
                    for b in bb[row + sx].to_le_bytes() {
                        h ^= b as u64;
                        h = h.wrapping_mul(FNV_PRIME);
                    }
                }
            }
        } else {
            for &sy in &ys {
                for &sx in &xs {
                    for b in read_vram_raw_info(&self.info, sx, sy).to_le_bytes() {
                        h ^= b as u64;
                        h = h.wrapping_mul(FNV_PRIME);
                    }
                }
            }
        }
        h
    }

    /// Draws a pure-integer analytical SDF anti-aliased capsule line segment
    /// (`thickness_q4` is half-thickness in 1/16 px units; 256-level AA ramp over `+-0.75 px`).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_line_aa(
        &mut self,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
        thickness_q4: i64,
        color: Color,
        alpha: u8,
    ) {
        self.draw_capsule_seg_aa(
            x0.saturating_mul(16),
            y0.saturating_mul(16),
            x1.saturating_mul(16),
            y1.saturating_mul(16),
            thickness_q4,
            color,
            alpha,
        );
    }

    /// Draws an analytical SDF rounded capsule segment with Q4 (`1/16` px) endpoints and radius,
    /// using a 256-level anti-aliasing edge ramp across `+-0.75 px` (`+-12` Q4 units).
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_capsule_seg_aa(
        &mut self,
        x0_q4: i64,
        y0_q4: i64,
        x1_q4: i64,
        y1_q4: i64,
        radius_q4: i64,
        color: Color,
        alpha: u8,
    ) {
        if alpha == 0 || radius_q4 <= 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let pad_q4 = radius_q4.saturating_add(20);
        let Some((min_x, max_x, min_y, max_y)) = q4_bbox_pixels(
            x0_q4.min(x1_q4),
            x0_q4.max(x1_q4),
            y0_q4.min(y1_q4),
            y0_q4.max(y1_q4),
            pad_q4,
            self.info.width,
            self.info.height,
        ) else {
            return;
        };

        let abx = x1_q4 - x0_q4;
        let aby = y1_q4 - y0_q4;
        let (len_sq, len_q8) = seg_len_q8(abx, aby);
        let radius_q8 = radius_q4.saturating_mul(16);
        let outer_q4 = radius_q4.saturating_add(13) as u128;
        let outer_q4_sq = outer_q4 * outer_q4;
        let inner_q4_sq = if radius_q4 > 12 {
            let inner = (radius_q4 - 12) as u128;
            inner * inner
        } else {
            0
        };

        for py in min_y..=max_y {
            let py_q4 = (py as i64) * 16 + 8;
            for px in min_x..=max_x {
                let px_q4 = (px as i64) * 16 + 8;
                let apx = (px_q4 - x0_q4) as i128;
                let apy = (py_q4 - y0_q4) as i128;
                let cov = if len_sq == 0 || len_q8 == 0 {
                    let d2 = (apx * apx + apy * apy) as u128;
                    if d2 >= outer_q4_sq {
                        0
                    } else if inner_q4_sq > 0 && d2 <= inner_q4_sq {
                        255
                    } else {
                        sdf_cov_q8(dist_q8_from_d2_q4(d2) - radius_q8)
                    }
                } else {
                    let dot = apx * (abx as i128) + apy * (aby as i128);
                    if dot <= 0 {
                        let d2 = (apx * apx + apy * apy) as u128;
                        if d2 >= outer_q4_sq {
                            0
                        } else if inner_q4_sq > 0 && d2 <= inner_q4_sq {
                            255
                        } else {
                            sdf_cov_q8(dist_q8_from_d2_q4(d2) - radius_q8)
                        }
                    } else if dot >= len_sq {
                        let bpx = (px_q4 - x1_q4) as i128;
                        let bpy = (py_q4 - y1_q4) as i128;
                        let d2 = (bpx * bpx + bpy * bpy) as u128;
                        if d2 >= outer_q4_sq {
                            0
                        } else if inner_q4_sq > 0 && d2 <= inner_q4_sq {
                            255
                        } else {
                            sdf_cov_q8(dist_q8_from_d2_q4(d2) - radius_q8)
                        }
                    } else {
                        let cross = (apx * (aby as i128) - apy * (abx as i128)).unsigned_abs();
                        let dist_q8 = div_u128_by_u64(
                            cross.saturating_mul(256).saturating_add((len_q8 >> 1) as u128),
                            len_q8,
                        )
                        .min(i64::MAX as u64) as i64;
                        sdf_cov_q8(dist_q8 - radius_q8)
                    }
                };
                let eff = mul_alpha(cov, alpha);
                if eff > 0 {
                    self.blend_pixel(px, py, color, eff);
                }
            }
        }
    }

    /// Draws an analytical SDF rounded capsule segment with a smooth vertical gradient
    /// from `top_col` at the top extent to `bot_col` at the bottom extent.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_capsule_seg_grad_aa(
        &mut self,
        x0_q4: i64,
        y0_q4: i64,
        x1_q4: i64,
        y1_q4: i64,
        radius_q4: i64,
        top_col: Color,
        bot_col: Color,
        alpha: u8,
    ) {
        if alpha == 0 || radius_q4 <= 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let pad_q4 = radius_q4.saturating_add(20);
        let Some((min_x, max_x, min_y, max_y)) = q4_bbox_pixels(
            x0_q4.min(x1_q4),
            x0_q4.max(x1_q4),
            y0_q4.min(y1_q4),
            y0_q4.max(y1_q4),
            pad_q4,
            self.info.width,
            self.info.height,
        ) else {
            return;
        };

        let abx = x1_q4 - x0_q4;
        let aby = y1_q4 - y0_q4;
        let (len_sq, len_q8) = seg_len_q8(abx, aby);
        let radius_q8 = radius_q4.saturating_mul(16);
        let outer_q4 = radius_q4.saturating_add(13) as u128;
        let outer_q4_sq = outer_q4 * outer_q4;
        let inner_q4_sq = if radius_q4 > 12 {
            let inner = (radius_q4 - 12) as u128;
            inner * inner
        } else {
            0
        };
        let y_top_q4 = y0_q4.min(y1_q4).saturating_sub(radius_q4);
        let y_bot_q4 = y0_q4.max(y1_q4).saturating_add(radius_q4);
        let y_span = (y_bot_q4 - y_top_q4).max(1);

        for py in min_y..=max_y {
            let py_q4 = (py as i64) * 16 + 8;
            let t = (((py_q4 - y_top_q4) * 255) / y_span).clamp(0, 255) as usize;
            let row_col = Color::rgb(
                lerp_u8(top_col.r, bot_col.r, t, 255),
                lerp_u8(top_col.g, bot_col.g, t, 255),
                lerp_u8(top_col.b, bot_col.b, t, 255),
            );
            for px in min_x..=max_x {
                let px_q4 = (px as i64) * 16 + 8;
                let apx = (px_q4 - x0_q4) as i128;
                let apy = (py_q4 - y0_q4) as i128;
                let cov = if len_sq == 0 || len_q8 == 0 {
                    let d2 = (apx * apx + apy * apy) as u128;
                    if d2 >= outer_q4_sq {
                        0
                    } else if inner_q4_sq > 0 && d2 <= inner_q4_sq {
                        255
                    } else {
                        sdf_cov_q8(dist_q8_from_d2_q4(d2) - radius_q8)
                    }
                } else {
                    let dot = apx * (abx as i128) + apy * (aby as i128);
                    if dot <= 0 {
                        let d2 = (apx * apx + apy * apy) as u128;
                        if d2 >= outer_q4_sq {
                            0
                        } else if inner_q4_sq > 0 && d2 <= inner_q4_sq {
                            255
                        } else {
                            sdf_cov_q8(dist_q8_from_d2_q4(d2) - radius_q8)
                        }
                    } else if dot >= len_sq {
                        let bpx = (px_q4 - x1_q4) as i128;
                        let bpy = (py_q4 - y1_q4) as i128;
                        let d2 = (bpx * bpx + bpy * bpy) as u128;
                        if d2 >= outer_q4_sq {
                            0
                        } else if inner_q4_sq > 0 && d2 <= inner_q4_sq {
                            255
                        } else {
                            sdf_cov_q8(dist_q8_from_d2_q4(d2) - radius_q8)
                        }
                    } else {
                        let cross = (apx * (aby as i128) - apy * (abx as i128)).unsigned_abs();
                        let dist_q8 = div_u128_by_u64(
                            cross.saturating_mul(256).saturating_add((len_q8 >> 1) as u128),
                            len_q8,
                        )
                        .min(i64::MAX as u64) as i64;
                        sdf_cov_q8(dist_q8 - radius_q8)
                    }
                };
                let eff = mul_alpha(cov, alpha);
                if eff > 0 {
                    self.blend_pixel(px, py, row_col, eff);
                }
            }
        }
    }

    /// Draws an analytical SDF circular arc with smooth rounded endcaps.
    ///
    /// Sweep convention in screen coordinates (`+x` right, `+y` down):
    /// - `start_dir_q8` and `end_dir_q8` are direction vectors (typically unit vectors scaled by 256,
    ///   e.g. `(-181, -181)` to `(181, -181)` for a 90-degree top Wi-Fi arc).
    /// - When `large_arc == false`: sweeps clockwise across the minor sector (`<= 180` deg; exact
    ///   180-degree opposite vectors sweep clockwise from `start_dir_q8` to `end_dir_q8`).
    /// - When `large_arc == true`: sweeps clockwise across the major sector (`> 180` deg, e.g.
    ///   `(-222, 128)` to `(222, 128)` for a 240-degree gauge; identical directions draw a full 360-degree ring).
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_arc_aa(
        &mut self,
        cx_q4: i64,
        cy_q4: i64,
        radius_q4: i64,
        half_thick_q4: i64,
        start_dir_q8: (i64, i64),
        end_dir_q8: (i64, i64),
        large_arc: bool,
        color: Color,
        alpha: u8,
    ) {
        if alpha == 0
            || radius_q4 <= 0
            || half_thick_q4 <= 0
            || self.info.width == 0
            || self.info.height == 0
        {
            return;
        }
        let (mut sx, mut sy) = start_dir_q8;
        let (mut ex, mut ey) = end_dir_q8;
        if (sx == 0 && sy == 0) || (ex == 0 && ey == 0) {
            return;
        }
        while sx.abs().max(sy.abs()) > 65_536 {
            sx >>= 1;
            sy >>= 1;
        }
        while ex.abs().max(ey.abs()) > 65_536 {
            ex >>= 1;
            ey >>= 1;
        }
        let s_len = isqrt_u64((sx * sx + sy * sy) as u64).max(1) as i64;
        let e_len = isqrt_u64((ex * ex + ey * ey) as u64).max(1) as i64;

        let pad_q4 = radius_q4.saturating_add(half_thick_q4).saturating_add(20);
        let Some((min_x, max_x, min_y, max_y)) = q4_bbox_pixels(
            cx_q4,
            cx_q4,
            cy_q4,
            cy_q4,
            pad_q4,
            self.info.width,
            self.info.height,
        ) else {
            return;
        };

        let r_q8 = radius_q4.saturating_mul(16);
        let ht_q8 = half_thick_q4.saturating_mul(16);
        let esx_q8 = (r_q8 * sx) / s_len;
        let esy_q8 = (r_q8 * sy) / s_len;
        let eex_q8 = (r_q8 * ex) / e_len;
        let eey_q8 = (r_q8 * ey) / e_len;

        let outer_r_q4 = radius_q4.saturating_add(half_thick_q4).saturating_add(13) as u128;
        let outer_r_sq = outer_r_q4 * outer_r_q4;
        let inner_r_sq = if radius_q4 > half_thick_q4.saturating_add(13) {
            let ir = (radius_q4 - half_thick_q4 - 13) as u128;
            ir * ir
        } else {
            0
        };

        let cross_se = cross_q4(sx, sy, ex, ey);
        let dot_se = (sx as i128) * (ex as i128) + (sy as i128) * (ey as i128);
        let mode: u8;
        let (ax, ay, bx, by) = if cross_se == 0 && dot_se > 0 {
            mode = if large_arc { 0 } else { 1 }; // 0 = full 360, 1 = zero-sweep dot
            (sx, sy, ex, ey)
        } else if cross_se == 0 {
            mode = 2; // exact 180-deg CW from start_dir to end_dir
            (sx, sy, ex, ey)
        } else if !large_arc {
            mode = 3; // minor arc (<= 180 deg)
            if cross_se > 0 {
                (sx, sy, ex, ey)
            } else {
                (ex, ey, sx, sy)
            }
        } else {
            mode = 4; // major arc (> 180 deg)
            if cross_se < 0 {
                (sx, sy, ex, ey)
            } else {
                (ex, ey, sx, sy)
            }
        };

        for py in min_y..=max_y {
            let py_q4 = (py as i64) * 16 + 8;
            let vy_q4 = py_q4 - cy_q4;
            let vy_q8 = vy_q4.saturating_mul(16) as i128;
            for px in min_x..=max_x {
                let px_q4 = (px as i64) * 16 + 8;
                let vx_q4 = px_q4 - cx_q4;
                let d2_q4 = ((vx_q4 as i128) * (vx_q4 as i128) + (vy_q4 as i128) * (vy_q4 as i128)) as u128;
                if d2_q4 >= outer_r_sq || (inner_r_sq > 0 && d2_q4 <= inner_r_sq) {
                    continue;
                }
                let in_sector = match mode {
                    0 => true,
                    1 => false,
                    2 => cross_q4(ax, ay, vx_q4, vy_q4) >= 0,
                    3 => cross_q4(ax, ay, vx_q4, vy_q4) >= 0 && cross_q4(vx_q4, vy_q4, bx, by) >= 0,
                    _ => cross_q4(ax, ay, vx_q4, vy_q4) >= 0 || cross_q4(vx_q4, vy_q4, bx, by) >= 0,
                };
                let dist_q8 = if in_sector {
                    (dist_q8_from_d2_q4(d2_q4) - r_q8).abs()
                } else {
                    let vx_q8 = vx_q4.saturating_mul(16) as i128;
                    let dxs = vx_q8 - (esx_q8 as i128);
                    let dys = vy_q8 - (esy_q8 as i128);
                    let dxe = vx_q8 - (eex_q8 as i128);
                    let dye = vy_q8 - (eey_q8 as i128);
                    let d2_s = (dxs * dxs + dys * dys) as u128;
                    let d2_e = (dxe * dxe + dye * dye) as u128;
                    isqrt_u128_fast(d2_s.min(d2_e)) as i64
                };
                let cov = sdf_cov_q8(dist_q8 - ht_q8);
                let eff = mul_alpha(cov, alpha);
                if eff > 0 {
                    self.blend_pixel(px, py, color, eff);
                }
            }
        }
    }

    /// Fills an axis-aligned ellipse with pure-integer gradient-normalized analytical SDF
    /// anti-aliasing (`256` levels across `+-0.75 px`).
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_ellipse_aa(
        &mut self,
        cx_q4: i64,
        cy_q4: i64,
        rx_q4: i64,
        ry_q4: i64,
        color: Color,
        alpha: u8,
    ) {
        if alpha == 0 || rx_q4 <= 0 || ry_q4 <= 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let rx = rx_q4.min(1_048_576);
        let ry = ry_q4.min(1_048_576);
        let Some((min_x, max_x, min_y, max_y)) = q4_bbox_pixels(
            cx_q4.saturating_sub(rx),
            cx_q4.saturating_add(rx),
            cy_q4.saturating_sub(ry),
            cy_q4.saturating_add(ry),
            20,
            self.info.width,
            self.info.height,
        ) else {
            return;
        };

        let a = rx as u128;
        let b = ry as u128;
        let ab_16 = a * b * 16;
        let min_r_q8 = rx.min(ry).saturating_mul(16);

        for py in min_y..=max_y {
            let py_q4 = (py as i64) * 16 + 8;
            let y = (py_q4 - cy_q4).unsigned_abs() as u128;
            let ya = y * a;
            let ya_sq = ya * ya;
            let yaa = ya * a;
            let yaa_sq = yaa * yaa;
            for px in min_x..=max_x {
                let px_q4 = (px as i64) * 16 + 8;
                let x = (px_q4 - cx_q4).unsigned_abs() as u128;
                let sdf_q8 = if x == 0 && y == 0 {
                    -min_r_q8
                } else {
                    let xb = x * b;
                    let n0_sq = xb * xb + ya_sq;
                    let n0_16 = isqrt_u128_fast(n0_sq << 8) as u128;
                    let xbb = xb * b;
                    let n1_sq = xbb * xbb + yaa_sq;
                    let n1_16 = isqrt_u128_fast(n1_sq << 8).max(1);
                    if n0_16 >= ab_16 {
                        let diff = n0_16 - ab_16;
                        div_u128_by_u64(n0_16.saturating_mul(diff), n1_16).min(i64::MAX as u64)
                            as i64
                    } else {
                        let diff = ab_16 - n0_16;
                        let q = div_u128_by_u64(n0_16.saturating_mul(diff), n1_16)
                            .min(i64::MAX as u64) as i64;
                        (-q).max(-min_r_q8)
                    }
                };
                let cov = sdf_cov_q8(sdf_q8);
                let eff = mul_alpha(cov, alpha);
                if eff > 0 {
                    self.blend_pixel(px, py, color, eff);
                }
            }
        }
    }

    /// Draws an analytical SDF circle with authentic Apple 3D off-center top-left `(-r/3, -r/3)`
    /// radial spherical shading (`light_col -> mid_col -> rim_col`) in half-pixel coordinates.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_circle_shaded_aa(
        &mut self,
        cx_2: isize,
        cy_2: isize,
        r_2: isize,
        light_col: Color,
        mid_col: Color,
        rim_col: Color,
        alpha: u8,
    ) {
        if r_2 <= 0 || alpha == 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let cx_q4 = (cx_2 as i64).saturating_mul(8);
        let cy_q4 = (cy_2 as i64).saturating_mul(8);
        let r_q4 = (r_2 as i64).saturating_mul(8);
        let r_q8 = r_q4.saturating_mul(16);
        let Some((min_x, max_x, min_y, max_y)) = q4_bbox_pixels(
            cx_q4,
            cx_q4,
            cy_q4,
            cy_q4,
            r_q4.saturating_add(20),
            self.info.width,
            self.info.height,
        ) else {
            return;
        };

        let outer_q4 = r_q4.saturating_add(13) as u128;
        let outer_sq = outer_q4 * outer_q4;
        let inner_sq = if r_q4 > 12 {
            let ir = (r_q4 - 12) as u128;
            ir * ir
        } else {
            0
        };
        let lx_q4 = cx_q4 - r_q4 / 3;
        let ly_q4 = cy_q4 - r_q4 / 3;
        let max_ldist = ((r_q4 * 147) / 100).max(1);

        for py in min_y..=max_y {
            let py_q4 = (py as i64) * 16 + 8;
            let dy = (py_q4 - cy_q4) as i128;
            let dy_sq = dy * dy;
            let ldy = (py_q4 - ly_q4) as i128;
            let ldy_sq = ldy * ldy;
            for px in min_x..=max_x {
                let px_q4 = (px as i64) * 16 + 8;
                let dx = (px_q4 - cx_q4) as i128;
                let d2 = (dx * dx + dy_sq) as u128;
                if d2 >= outer_sq {
                    continue;
                }
                let cov = if inner_sq > 0 && d2 <= inner_sq {
                    255
                } else {
                    sdf_cov_q8(dist_q8_from_d2_q4(d2) - r_q8)
                };
                let eff = mul_alpha(cov, alpha);
                if eff == 0 {
                    continue;
                }
                let ldx = (px_q4 - lx_q4) as i128;
                let ldist = isqrt_u128_fast((ldx * ldx + ldy_sq) as u128) as i64;
                let u = ((ldist * 255) / max_ldist).clamp(0, 255) as usize;
                let col = if u <= 127 {
                    let t = u * 2;
                    Color::rgb(
                        lerp_u8(light_col.r, mid_col.r, t, 254),
                        lerp_u8(light_col.g, mid_col.g, t, 254),
                        lerp_u8(light_col.b, mid_col.b, t, 254),
                    )
                } else {
                    let t = (u - 128) * 2;
                    Color::rgb(
                        lerp_u8(mid_col.r, rim_col.r, t, 254),
                        lerp_u8(mid_col.g, rim_col.g, t, 254),
                        lerp_u8(mid_col.b, rim_col.b, t, 254),
                    )
                };
                self.blend_pixel(px, py, col, eff);
            }
        }
    }

    /// Fills a winding-independent analytical SDF triangle in Q4 (`1/16` px) coordinates.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_triangle_aa(
        &mut self,
        p0_q4: (i64, i64),
        p1_q4: (i64, i64),
        p2_q4: (i64, i64),
        color: Color,
        alpha: u8,
    ) {
        self.fill_rounded_triangle_aa(p0_q4, p1_q4, p2_q4, 0, color, alpha);
    }

    /// Fills a winding-independent exact analytical SDF rounded triangle (`dist = triangle_sdf - corner_r_q4`)
    /// in Q4 (`1/16` px) coordinates.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_triangle_aa(
        &mut self,
        p0_q4: (i64, i64),
        p1_q4: (i64, i64),
        p2_q4: (i64, i64),
        corner_r_q4: i64,
        color: Color,
        alpha: u8,
    ) {
        if alpha == 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let cr_q4 = corner_r_q4.max(0);
        let area2 = cross_q4(
            p1_q4.0 - p0_q4.0,
            p1_q4.1 - p0_q4.1,
            p2_q4.0 - p0_q4.0,
            p2_q4.1 - p0_q4.1,
        );
        if area2 == 0 && cr_q4 == 0 {
            return;
        }
        let (a, b, c) = if area2 < 0 {
            (p0_q4, p2_q4, p1_q4)
        } else {
            (p0_q4, p1_q4, p2_q4)
        };

        let min_xq = a.0.min(b.0).min(c.0);
        let max_xq = a.0.max(b.0).max(c.0);
        let min_yq = a.1.min(b.1).min(c.1);
        let max_yq = a.1.max(b.1).max(c.1);
        let Some((min_x, max_x, min_y, max_y)) = q4_bbox_pixels(
            min_xq,
            max_xq,
            min_yq,
            max_yq,
            cr_q4.saturating_add(20),
            self.info.width,
            self.info.height,
        ) else {
            return;
        };

        let e0 = (b.0 - a.0, b.1 - a.1);
        let e1 = (c.0 - b.0, c.1 - b.1);
        let e2 = (a.0 - c.0, a.1 - c.1);
        let (l0_sq, l0_q8) = seg_len_q8(e0.0, e0.1);
        let (l1_sq, l1_q8) = seg_len_q8(e1.0, e1.1);
        let (l2_sq, l2_q8) = seg_len_q8(e2.0, e2.1);
        let cr_q8 = cr_q4.saturating_mul(16);

        for py in min_y..=max_y {
            let py_q4 = (py as i64) * 16 + 8;
            for px in min_x..=max_x {
                let px_q4 = (px as i64) * 16 + 8;
                let tri_sdf_q8 = if area2 == 0 {
                    let d0 = seg_dist_q8(px_q4, py_q4, a.0, a.1, b.0, b.1, e0.0, e0.1, l0_sq, l0_q8);
                    let d1 = seg_dist_q8(px_q4, py_q4, b.0, b.1, c.0, c.1, e1.0, e1.1, l1_sq, l1_q8);
                    let d2 = seg_dist_q8(px_q4, py_q4, c.0, c.1, a.0, a.1, e2.0, e2.1, l2_sq, l2_q8);
                    d0.min(d1).min(d2)
                } else {
                    let c0 = cross_q4(e0.0, e0.1, px_q4 - a.0, py_q4 - a.1);
                    let c1 = cross_q4(e1.0, e1.1, px_q4 - b.0, py_q4 - b.1);
                    let c2 = cross_q4(e2.0, e2.1, px_q4 - c.0, py_q4 - c.1);
                    if c0 >= 0 && c1 >= 0 && c2 >= 0 {
                        let mut min_in = i64::MAX;
                        if l0_q8 > 0 {
                            let d = div_u128_by_u64(
                                (c0 as u128).saturating_mul(256).saturating_add((l0_q8 >> 1) as u128),
                                l0_q8,
                            )
                            .min(i64::MAX as u64) as i64;
                            min_in = min_in.min(d);
                        }
                        if l1_q8 > 0 {
                            let d = div_u128_by_u64(
                                (c1 as u128).saturating_mul(256).saturating_add((l1_q8 >> 1) as u128),
                                l1_q8,
                            )
                            .min(i64::MAX as u64) as i64;
                            min_in = min_in.min(d);
                        }
                        if l2_q8 > 0 {
                            let d = div_u128_by_u64(
                                (c2 as u128).saturating_mul(256).saturating_add((l2_q8 >> 1) as u128),
                                l2_q8,
                            )
                            .min(i64::MAX as u64) as i64;
                            min_in = min_in.min(d);
                        }
                        -min_in
                    } else {
                        let mut min_out = i64::MAX;
                        if c0 < 0 {
                            min_out = min_out.min(seg_dist_q8(
                                px_q4, py_q4, a.0, a.1, b.0, b.1, e0.0, e0.1, l0_sq, l0_q8,
                            ));
                        }
                        if c1 < 0 {
                            min_out = min_out.min(seg_dist_q8(
                                px_q4, py_q4, b.0, b.1, c.0, c.1, e1.0, e1.1, l1_sq, l1_q8,
                            ));
                        }
                        if c2 < 0 {
                            min_out = min_out.min(seg_dist_q8(
                                px_q4, py_q4, c.0, c.1, a.0, a.1, e2.0, e2.1, l2_sq, l2_q8,
                            ));
                        }
                        min_out
                    }
                };
                let cov = sdf_cov_q8(tri_sdf_q8 - cr_q8);
                let eff = mul_alpha(cov, alpha);
                if eff > 0 {
                    self.blend_pixel(px, py, color, eff);
                }
            }
        }
    }

    /// Fills a winding-independent analytical SDF convex quadrilateral in Q4 (`1/16` px)
    /// coordinates with a smooth vertical gradient from `top_col` to `bot_col`.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_quad_aa(
        &mut self,
        pts_q4: [(i64, i64); 4],
        top_col: Color,
        bot_col: Color,
        alpha: u8,
    ) {
        if alpha == 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let area2 = cross_q4(
            pts_q4[1].0 - pts_q4[0].0,
            pts_q4[1].1 - pts_q4[0].1,
            pts_q4[2].0 - pts_q4[0].0,
            pts_q4[2].1 - pts_q4[0].1,
        ) + cross_q4(
            pts_q4[2].0 - pts_q4[0].0,
            pts_q4[2].1 - pts_q4[0].1,
            pts_q4[3].0 - pts_q4[0].0,
            pts_q4[3].1 - pts_q4[0].1,
        );
        if area2 == 0 {
            return;
        }
        let v = if area2 < 0 {
            [pts_q4[0], pts_q4[3], pts_q4[2], pts_q4[1]]
        } else {
            pts_q4
        };

        let min_xq = v[0].0.min(v[1].0).min(v[2].0).min(v[3].0);
        let max_xq = v[0].0.max(v[1].0).max(v[2].0).max(v[3].0);
        let min_yq = v[0].1.min(v[1].1).min(v[2].1).min(v[3].1);
        let max_yq = v[0].1.max(v[1].1).max(v[2].1).max(v[3].1);
        let Some((min_x, max_x, min_y, max_y)) = q4_bbox_pixels(
            min_xq,
            max_xq,
            min_yq,
            max_yq,
            20,
            self.info.width,
            self.info.height,
        ) else {
            return;
        };

        let mut edges = [(0i64, 0i64, 0i128, 0u64); 4];
        for i in 0..4 {
            let nxt = (i + 1) & 3;
            let ex = v[nxt].0 - v[i].0;
            let ey = v[nxt].1 - v[i].1;
            let (lsq, lq8) = seg_len_q8(ex, ey);
            edges[i] = (ex, ey, lsq, lq8);
        }
        let y_span = (max_yq - min_yq).max(1);

        for py in min_y..=max_y {
            let py_q4 = (py as i64) * 16 + 8;
            let t = (((py_q4 - min_yq) * 255) / y_span).clamp(0, 255) as usize;
            let row_col = Color::rgb(
                lerp_u8(top_col.r, bot_col.r, t, 255),
                lerp_u8(top_col.g, bot_col.g, t, 255),
                lerp_u8(top_col.b, bot_col.b, t, 255),
            );
            for px in min_x..=max_x {
                let px_q4 = (px as i64) * 16 + 8;
                let mut cs = [0i128; 4];
                let mut all_in = true;
                for i in 0..4 {
                    let c = cross_q4(edges[i].0, edges[i].1, px_q4 - v[i].0, py_q4 - v[i].1);
                    cs[i] = c;
                    if c < 0 {
                        all_in = false;
                    }
                }
                let sdf_q8 = if all_in {
                    let mut min_in = i64::MAX;
                    for i in 0..4 {
                        let lq8 = edges[i].3;
                        if lq8 > 0 {
                            let d = div_u128_by_u64(
                                (cs[i] as u128).saturating_mul(256).saturating_add((lq8 >> 1) as u128),
                                lq8,
                            )
                            .min(i64::MAX as u64) as i64;
                            min_in = min_in.min(d);
                        }
                    }
                    -min_in
                } else {
                    let mut min_out = i64::MAX;
                    for i in 0..4 {
                        if cs[i] < 0 {
                            let nxt = (i + 1) & 3;
                            let d = seg_dist_q8(
                                px_q4, py_q4, v[i].0, v[i].1, v[nxt].0, v[nxt].1, edges[i].0,
                                edges[i].1, edges[i].2, edges[i].3,
                            );
                            min_out = min_out.min(d);
                        }
                    }
                    min_out
                };
                let cov = sdf_cov_q8(sdf_q8);
                let eff = mul_alpha(cov, alpha);
                if eff > 0 {
                    self.blend_pixel(px, py, row_col, eff);
                }
            }
        }
    }

    /// Draws a smooth quadratic Bezier curve subdivided into 12 pure-integer segments and
    /// rasterized via single-pass analytical SDF minimum distance (zero double-blending at joints).
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_quad_bezier_aa(
        &mut self,
        p0_q4: (i64, i64),
        p1_q4: (i64, i64),
        p2_q4: (i64, i64),
        radius_q4: i64,
        color: Color,
        alpha: u8,
    ) {
        if alpha == 0 || radius_q4 <= 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        const SEGS: usize = 12;
        let mut pts = [(0i64, 0i64); SEGS + 1];
        let mut min_xq = i64::MAX;
        let mut max_xq = i64::MIN;
        let mut min_yq = i64::MAX;
        let mut max_yq = i64::MIN;

        for (k, pt) in pts.iter_mut().enumerate() {
            let u = (SEGS - k) as i64;
            let v = k as i64;
            let w0 = u * u;
            let w1 = 2 * u * v;
            let w2 = v * v;
            let nx = w0 * p0_q4.0 + w1 * p1_q4.0 + w2 * p2_q4.0;
            let ny = w0 * p0_q4.1 + w1 * p1_q4.1 + w2 * p2_q4.1;
            let bx = (nx + if nx >= 0 { 72 } else { -72 }) / 144;
            let by = (ny + if ny >= 0 { 72 } else { -72 }) / 144;
            *pt = (bx, by);
            min_xq = min_xq.min(bx);
            max_xq = max_xq.max(bx);
            min_yq = min_yq.min(by);
            max_yq = max_yq.max(by);
        }

        let pad_q4 = radius_q4.saturating_add(20);
        let Some((min_x, max_x, min_y, max_y)) = q4_bbox_pixels(
            min_xq,
            max_xq,
            min_yq,
            max_yq,
            pad_q4,
            self.info.width,
            self.info.height,
        ) else {
            return;
        };

        #[derive(Clone, Copy)]
        struct BezSeg {
            x0: i64,
            y0: i64,
            x1: i64,
            y1: i64,
            abx: i64,
            aby: i64,
            len_sq: i128,
            len_q8: u64,
            min_x: i64,
            max_x: i64,
            min_y: i64,
            max_y: i64,
        }

        let mut segs = [BezSeg {
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
            abx: 0,
            aby: 0,
            len_sq: 0,
            len_q8: 0,
            min_x: 0,
            max_x: 0,
            min_y: 0,
            max_y: 0,
        }; SEGS];
        for i in 0..SEGS {
            let a = pts[i];
            let b = pts[i + 1];
            let abx = b.0 - a.0;
            let aby = b.1 - a.1;
            let (len_sq, len_q8) = seg_len_q8(abx, aby);
            segs[i] = BezSeg {
                x0: a.0,
                y0: a.1,
                x1: b.0,
                y1: b.1,
                abx,
                aby,
                len_sq,
                len_q8,
                min_x: a.0.min(b.0),
                max_x: a.0.max(b.0),
                min_y: a.1.min(b.1),
                max_y: a.1.max(b.1),
            };
        }

        let radius_q8 = radius_q4.saturating_mul(16);
        let inner_q8 = radius_q8 - 192;
        let outer_q8 = radius_q8 + 192;
        let seg_pad_q4 = radius_q4.saturating_add(16);

        for py in min_y..=max_y {
            let py_q4 = (py as i64) * 16 + 8;
            for px in min_x..=max_x {
                let px_q4 = (px as i64) * 16 + 8;
                let mut min_dist_q8 = i64::MAX;
                for s in &segs {
                    if px_q4 < s.min_x - seg_pad_q4
                        || px_q4 > s.max_x + seg_pad_q4
                        || py_q4 < s.min_y - seg_pad_q4
                        || py_q4 > s.max_y + seg_pad_q4
                    {
                        continue;
                    }
                    let d = seg_dist_q8(
                        px_q4, py_q4, s.x0, s.y0, s.x1, s.y1, s.abx, s.aby, s.len_sq, s.len_q8,
                    );
                    if d < min_dist_q8 {
                        min_dist_q8 = d;
                        if min_dist_q8 <= inner_q8 {
                            break;
                        }
                    }
                }
                if min_dist_q8 < outer_q8 {
                    let cov = sdf_cov_q8(min_dist_q8 - radius_q8);
                    let eff = mul_alpha(cov, alpha);
                    if eff > 0 {
                        self.blend_pixel(px, py, color, eff);
                    }
                }
            }
        }
    }

    /// Draws a soft multi-layer grounded squircle drop shadow (tight contact shadow + soft
    /// downward ambient falloff) beneath an `n=4` superellipse squircle `(x, y, w, h, r)`.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_squircle_shadow_aa(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        r: usize,
        dy: usize,
        spread: usize,
        max_alpha: u8,
    ) {
        if w == 0 || h == 0 || max_alpha == 0 {
            return;
        }
        let black = Color::rgb(0, 0, 0);
        let draw_layer = |fb: &mut Self, exp: usize, oy: usize, extra_h: usize, a: u8| {
            if a == 0 {
                return;
            }
            let left_trim = exp.saturating_sub(x);
            let sx = x.saturating_sub(exp);
            let sw = w.saturating_add(exp * 2).saturating_sub(left_trim);
            let sy = y.saturating_add(oy);
            let sh = h.saturating_add(extra_h);
            let sr = r.saturating_add(exp / 2).min(sw / 2).min(sh / 2).max(1);
            fb.fill_squircle_alpha(sx, sy, sw, sh, sr, black, a);
        };

        // 1. Wide ambient plume
        if spread >= 2 {
            draw_layer(self, spread, dy.saturating_add(spread / 2), spread, max_alpha / 6);
        }
        // 2. Mid downward ambient falloff
        if spread >= 1 {
            let mid_exp = ((spread * 2) / 3).max(1);
            draw_layer(self, mid_exp, dy, spread / 2, max_alpha / 4);
        }
        // 3. Inner soft body shadow
        let inner_oy = if dy > 0 { ((dy * 2) / 3).max(1) } else { 0 };
        draw_layer(self, spread / 3, inner_oy, 0, ((max_alpha as u16 * 3) / 8) as u8);
        // 4. Tight grounded contact shadow directly under the squircle base
        let contact_oy = dy.min(1);
        draw_layer(self, 0, contact_oy, 0, ((max_alpha as u16 * 5) / 8) as u8);
    }

    /// Renders an Apple macOS Sequoia / iOS 18 3-layer depth & lighting stack inside an `n=4`
    /// continuous squircle (`r = (size * 24 / 100).max(5)`):
    /// 1. Grounded downward soft squircle drop shadow (`draw_squircle_shadow_aa`).
    /// 2. Smooth vertical gradient fill clipped cleanly by `squircle_corner_cov_4x4`.
    /// 3. Subtle top glass dome radial sheen (`y < size * 45 / 100`) clipped inside the squircle.
    /// 4. Directional curved 1px inner specular rim (white `rim_alpha` across top & upper sides,
    ///    tapering smoothly into a subtle dark bottom inner bevel).
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_squircle_apple_base(
        &mut self,
        x: usize,
        y: usize,
        size: usize,
        top_col: Color,
        bot_col: Color,
        rim_alpha: u8,
        gloss_alpha: u8,
    ) {
        if size == 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let r = (size * 24 / 100).max(5).min(size / 2).max(1);
        let inner_r = r.saturating_sub(1);

        // Layer 1: Grounded downward soft squircle drop shadow
        let shadow_dy = (size / 18).clamp(1, 3);
        let shadow_spread = (size / 14).clamp(1, 4);
        self.draw_squircle_shadow_aa(x, y, size, size, r, shadow_dy, shadow_spread, 84);

        // Layers 2 + 3 + 4 composited in a single exact squircle-clipped pass
        let denom = size.saturating_sub(1);
        let gloss_h = (size * 45 / 100).max(1);
        let gloss_h_sq = (gloss_h * gloss_h) as u32;
        let cx2 = size as i64 - 1;
        let cx2_sq = (cx2 * cx2).max(1);
        let rim_top_end = (size * 70 / 100).max(1);
        let bot_start = (size * 72 / 100).min(denom);
        let bot_span = denom.saturating_sub(bot_start).max(1);
        let top_luma = (((top_col.r as u32) * 77 + (top_col.g as u32) * 150 + (top_col.b as u32) * 29) >> 8) as u16;
        let bot_luma = (((bot_col.r as u32) * 77 + (bot_col.g as u32) * 150 + (bot_col.b as u32) * 29) >> 8) as u16;
        let avg_luma = (top_luma + bot_luma) / 2;
        let dark_tile = avg_luma < 72;
        let light_tile = avg_luma >= 225;
        let eff_rim_alpha = if rim_alpha > 0 && dark_tile {
            rim_alpha.max(94)
        } else {
            rim_alpha
        };
        let white = Color::rgb(255, 255, 255);
        let spec_col = if dark_tile {
            Color::rgb(242, 248, 255)
        } else {
            white
        };
        let pearl_edge = Color::rgb(168, 182, 204);
        let black = Color::rgb(0, 0, 0);

        for ry in 0..size {
            let py = y.saturating_add(ry);
            if py >= self.info.height {
                break;
            }
            let base_row = if denom == 0 {
                top_col
            } else {
                Color::rgb(
                    lerp_u8(top_col.r, bot_col.r, ry, denom),
                    lerp_u8(top_col.g, bot_col.g, ry, denom),
                    lerp_u8(top_col.b, bot_col.b, ry, denom),
                )
            };
            let in_top = ry < r;
            let in_bot = ry + r >= size;
            let ly = if in_top {
                ry
            } else if in_bot {
                size - 1 - ry
            } else {
                r
            };
            let v_factor = if gloss_alpha > 0 && ry < gloss_h {
                let v_rem = (gloss_h - ry) as u32;
                (v_rem * v_rem * 255) / gloss_h_sq
            } else {
                0
            };

            for rx in 0..size {
                let px = x.saturating_add(rx);
                if px >= self.info.width {
                    break;
                }
                let in_left = rx < r;
                let in_right = rx + r >= size;
                let in_corner = (in_top || in_bot) && (in_left || in_right);
                let (cov, rim_weight) = if in_corner {
                    let lx = if in_left { rx } else { size - 1 - rx };
                    let c_out = squircle_corner_cov_4x4(r, lx, ly);
                    if c_out == 0 {
                        continue;
                    }
                    let c_in = if inner_r > 0 && lx >= 1 && ly >= 1 {
                        squircle_corner_cov_4x4(inner_r, lx - 1, ly - 1)
                    } else {
                        0
                    };
                    let rw = if c_out > c_in {
                        ((((c_out - c_in) as u32) * 255) / (c_out as u32)).min(255) as u8
                    } else {
                        0
                    };
                    (c_out, rw)
                } else {
                    let on_edge = ry == 0 || ry == denom || rx == 0 || rx == denom;
                    (255u8, if on_edge { 255u8 } else { 0u8 })
                };

                let mut col = base_row;

                // Layer 3: Subtle top glass dome radial sheen clipped strictly inside squircle
                if v_factor > 0 {
                    let dx2 = ((rx as i64) * 2 - cx2).abs();
                    let h_sq = ((dx2 * dx2 * 255) / cx2_sq) as u32;
                    let h_factor = 255u32.saturating_sub((h_sq * 128) / 255);
                    let ga = (((gloss_alpha as u32) * v_factor * h_factor + 32_512) / (255 * 255))
                        as u8;
                    if ga > 0 {
                        col = white.blend(col, ga);
                    }
                }

                // Layer 4: Directional curved 1px inner specular rim + adaptive bottom bevel
                if rim_weight > 0 {
                    if eff_rim_alpha > 0 && ry < rim_top_end {
                        let spec_a = (((eff_rim_alpha as u32) * ((rim_top_end - ry) as u32))
                            / (rim_top_end as u32)) as u8;
                        let eff_rim = mul_alpha(spec_a, rim_weight);
                        if eff_rim > 0 {
                            col = spec_col.blend(col, eff_rim);
                        }
                    } else if dark_tile && eff_rim_alpha > 0 && ry < denom {
                        let side_lift = mul_alpha(22, rim_weight);
                        if side_lift > 0 {
                            col = spec_col.blend(col, side_lift);
                        }
                    }
                    if light_tile && ry > 0 {
                        let pearl_a = (18u32 + ((24u32 * (ry as u32)) / denom.max(1) as u32)) as u8;
                        let eff_pearl = mul_alpha(pearl_a, rim_weight);
                        if eff_pearl > 0 {
                            col = pearl_edge.blend(col, eff_pearl);
                        }
                    } else if ry >= bot_start && size >= 6 {
                        let max_bevel = if dark_tile { 42u32 } else { 36u32 };
                        let bevel_a = ((max_bevel * ((ry - bot_start) as u32)) / (bot_span as u32)) as u8;
                        let eff_bevel = mul_alpha(bevel_a, rim_weight);
                        if eff_bevel > 0 {
                            col = black.blend(col, eff_bevel);
                        }
                    }
                } else if eff_rim_alpha > 0 && ry == 1 && !in_left && !in_right {
                    let sub_lip = if dark_tile {
                        (eff_rim_alpha * 2) / 5
                    } else {
                        eff_rim_alpha / 3
                    };
                    if sub_lip > 0 {
                        col = spec_col.blend(col, sub_lip);
                    }
                }

                if cov == 255 {
                    self.put_pixel(px, py, col);
                } else {
                    self.blend_pixel(px, py, col, cov);
                }
            }
        }
    }

    /// Draws a sleek macOS overlay pill scrollbar (`w = 5` normally, `7` when hovered).
    /// Does nothing when `total <= visible`.
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_apple_scrollbar(
        &mut self,
        x: usize,
        y: usize,
        h: usize,
        scroll_pos: usize,
        visible: usize,
        total: usize,
        hovered: bool,
        dark: bool,
    ) {
        if total <= visible || visible == 0 || h < 12 {
            return;
        }
        let thumb_w = if hovered { 7usize } else { 5usize };
        let thumb_x = if hovered { x } else { x.saturating_add(1) };

        if hovered {
            let track_col = if dark {
                Color::rgb(255, 255, 255)
            } else {
                Color::rgb(0, 0, 0)
            };
            let track_alpha = if dark { 24 } else { 18 };
            self.fill_rounded_rect_alpha(x, y, 7, h, 3, track_col, track_alpha);
            self.draw_rounded_rect_outline_alpha(
                x,
                y,
                7,
                h,
                3,
                track_col,
                if dark { 20 } else { 14 },
            );
        }

        let inset = 2usize;
        let track_h = h.saturating_sub(inset * 2);
        if track_h < 8 {
            return;
        }
        let thumb_h = (((track_h as u64).saturating_mul(visible as u64)) / (total as u64))
            .max(20)
            .min(track_h as u64) as usize;
        let max_scroll = total - visible;
        let pos = scroll_pos.min(max_scroll);
        let travel = track_h.saturating_sub(thumb_h);
        let thumb_y = y + inset + (((travel as u64).saturating_mul(pos as u64)) / (max_scroll as u64)) as usize;
        let rad = thumb_w / 2;

        let (thumb_col, thumb_alpha, rim_col, rim_alpha) = if dark {
            (
                Color::rgb(255, 255, 255),
                if hovered { 158 } else { 104 },
                Color::rgb(0, 0, 0),
                if hovered { 48 } else { 32 },
            )
        } else {
            (
                Color::rgb(32, 36, 44),
                if hovered { 144 } else { 92 },
                Color::rgb(255, 255, 255),
                if hovered { 54 } else { 38 },
            )
        };
        self.fill_rounded_rect_alpha(thumb_x, thumb_y, thumb_w, thumb_h, rad, thumb_col, thumb_alpha);
        self.draw_rounded_rect_outline_alpha(thumb_x, thumb_y, thumb_w, thumb_h, rad, rim_col, rim_alpha);
    }

    /// Draws an iOS/macOS `36x20` tactile capsule switch with Apple green active track and floating knob.
    #[allow(dead_code)]
    pub fn draw_apple_toggle(&mut self, x: usize, y: usize, on: bool, hovered: bool, dark: bool) {
        let w = 36usize;
        let h = 20usize;
        let r = 10usize;
        if on {
            let track_col = if hovered {
                Color::rgb(64, 214, 102)
            } else {
                Color::rgb(52, 199, 89)
            };
            self.fill_rounded_rect_alpha(x, y, w, h, r, track_col, 255);
            self.fill_rect_alpha(x + 9, y + 1, w - 18, 1, Color::rgb(255, 255, 255), 52);
            self.draw_rounded_rect_outline_alpha(x, y, w, h, r, Color::rgb(30, 148, 60), 110);
        } else {
            let (track_col, track_alpha, rim_col, rim_alpha) = if dark {
                (
                    Color::rgb(120, 122, 132),
                    if hovered { 126 } else { 96 },
                    Color::rgb(255, 255, 255),
                    if hovered { 52 } else { 34 },
                )
            } else {
                (
                    Color::rgb(120, 122, 132),
                    if hovered { 96 } else { 72 },
                    Color::rgb(0, 0, 0),
                    if hovered { 36 } else { 24 },
                )
            };
            self.fill_rounded_rect_alpha(x, y, w, h, r, track_col, track_alpha);
            self.fill_rect_alpha(x + 9, y + 1, w - 18, 1, Color::rgb(0, 0, 0), 22);
            self.draw_rounded_rect_outline_alpha(x, y, w, h, r, rim_col, rim_alpha);
        }

        // Crisp 16x16 circular white knob with soft ambient drop shadow
        let knob_cx2 = if on {
            (x + 26) as isize * 2
        } else {
            (x + 10) as isize * 2
        };
        let knob_cy2 = (y + 10) as isize * 2;
        self.draw_circle_aa_alpha(knob_cx2, knob_cy2 + 3, 16, Color::rgb(0, 0, 0), 42);
        self.draw_circle_aa_alpha(knob_cx2, knob_cy2 + 1, 16, Color::rgb(0, 0, 0), 64);
        self.draw_circle_radial_aa(
            knob_cx2,
            knob_cy2,
            16,
            Color::rgb(255, 255, 255),
            if hovered {
                Color::rgb(246, 249, 255)
            } else {
                Color::rgb(238, 241, 246)
            },
            255,
        );
        self.draw_ring_aa(knob_cx2, knob_cy2, 16, 14, Color::rgb(0, 0, 0), 26);
    }

    /// Draws an Apple HIG slider (`4px` rounded track, glowing accent fill, `14x14` white thumb knob).
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_apple_slider(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        pct: u8,
        accent: Color,
        hovered: bool,
        dark: bool,
    ) {
        if w < 16 {
            return;
        }
        let cy = y + 7;
        let track_y = cy.saturating_sub(2);
        let (track_col, track_alpha) = if dark {
            (Color::rgb(255, 255, 255), if hovered { 58 } else { 42 })
        } else {
            (Color::rgb(0, 0, 0), if hovered { 44 } else { 30 })
        };
        self.fill_rounded_rect_alpha(x, track_y, w, 4, 2, track_col, track_alpha);

        let p = pct.min(100) as usize;
        let travel = w.saturating_sub(14);
        let knob_cx = x + 7 + (travel.saturating_mul(p)) / 100;
        let fill_w = knob_cx.saturating_sub(x).min(w);
        if fill_w >= 2 {
            let active_col = if hovered { accent.lighten(20) } else { accent };
            // Subtle accent ambient glow behind filled track
            self.fill_rounded_rect_alpha(
                x,
                track_y.saturating_sub(1),
                fill_w,
                6,
                3,
                active_col,
                if hovered { 56 } else { 36 },
            );
            self.fill_rounded_rect_alpha(x, track_y, fill_w, 4, 2, active_col, 255);
            if fill_w > 6 {
                self.fill_rect_alpha(x + 2, track_y, fill_w - 4, 1, Color::rgb(255, 255, 255), 54);
            }
        }

        // Crisp 14x14 circular white thumb knob with soft drop shadow and subtle border
        let cx2 = knob_cx as isize * 2;
        let cy2 = cy as isize * 2;
        self.draw_circle_aa_alpha(
            cx2,
            cy2 + 3,
            15,
            Color::rgb(0, 0, 0),
            if hovered { 72 } else { 54 },
        );
        self.draw_circle_aa_alpha(
            cx2,
            cy2,
            14,
            if dark {
                Color::rgb(0, 0, 0)
            } else {
                Color::rgb(120, 128, 140)
            },
            if hovered { 92 } else { 68 },
        );
        self.draw_circle_radial_aa(
            cx2,
            cy2,
            13,
            Color::rgb(255, 255, 255),
            if hovered {
                Color::rgb(248, 250, 255)
            } else {
                Color::rgb(236, 240, 246)
            },
            255,
        );
    }

    /// Draws a 1px anti-aliased rounded rectangle outline at signed coordinates `(ox, oy)`
    /// clipped cleanly to framebuffer bounds without shifting inward at screen edges.
    #[allow(clippy::too_many_arguments)]
    fn stroke_rounded_rect_clipped_alpha(
        &mut self,
        ox: isize,
        oy: isize,
        ow: usize,
        oh: usize,
        radius: usize,
        color: Color,
        alpha: u8,
    ) {
        if ow < 2 || oh < 2 || alpha == 0 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let fb_w = self.info.width as isize;
        let fb_h = self.info.height as isize;
        let r = radius.min(ow / 2).min(oh / 2).min(48);

        let mut plot = |px: isize, py: isize, eff: u8| {
            if eff > 0 && px >= 0 && py >= 0 && px < fb_w && py < fb_h {
                self.blend_pixel(px as usize, py as usize, color, eff);
            }
        };

        if r <= 1 {
            let x_end = ox + ow as isize;
            let y_bot = oy + oh as isize - 1;
            for px in ox..x_end {
                plot(px, oy, alpha);
                plot(px, y_bot, alpha);
            }
            if oh > 2 {
                let x_right = ox + ow as isize - 1;
                for py in (oy + 1)..y_bot {
                    plot(ox, py, alpha);
                    plot(x_right, py, alpha);
                }
            }
            return;
        }

        let r_i = r as isize;
        let mid_w = ow.saturating_sub(r * 2);
        if mid_w > 0 {
            let y_top = oy;
            let y_bot = oy + oh as isize - 1;
            for dx in 0..mid_w as isize {
                let px = ox + r_i + dx;
                plot(px, y_top, alpha);
                plot(px, y_bot, alpha);
            }
        }
        if oh > r * 2 {
            let mid_h = oh - r * 2;
            let x_left = ox;
            let x_right = ox + ow as isize - 1;
            for dy in 0..mid_h as isize {
                let py = oy + r_i + dy;
                plot(x_left, py, alpha);
                plot(x_right, py, alpha);
            }
        }

        let r_in = r.saturating_sub(1);
        for ly in 0..r {
            let top_y = oy + ly as isize;
            let bot_y = oy + oh as isize - 1 - ly as isize;
            for lx in 0..r {
                let c_out = corner_cov_4x4(r, lx, ly);
                if c_out == 0 {
                    continue;
                }
                let c_in = if r_in > 0 && lx >= 1 && ly >= 1 {
                    corner_cov_4x4(r_in, lx - 1, ly - 1)
                } else {
                    0
                };
                let ring = c_out.saturating_sub(c_in);
                if ring == 0 {
                    continue;
                }
                let eff = mul_alpha(ring, alpha);
                if eff == 0 {
                    continue;
                }
                let left_x = ox + lx as isize;
                let right_x = ox + ow as isize - 1 - lx as isize;
                plot(left_x, top_y, eff);
                plot(right_x, top_y, eff);
                plot(left_x, bot_y, eff);
                plot(right_x, bot_y, eff);
            }
        }
    }

    /// Draws a silky 3-layer translucent Apple outer accent keyboard focus halo around `(x, y, w, h)`
    /// (outer soft feather `alpha=44`, mid `alpha=108`, crisp inner 1px `alpha=188`), safely clipped
    /// to framebuffer bounds without clobbering the inner control rectangle.
    #[allow(dead_code)]
    pub fn draw_focus_ring_aa(
        &mut self,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        radius: usize,
        accent: Color,
    ) {
        if w < 4 || h < 4 || self.info.width == 0 || self.info.height == 0 {
            return;
        }
        let xi = x as isize;
        let yi = y as isize;
        // 3 concentric 1px outer rings: soft feather (3px), mid glow (2px), crisp inner halo (1px)
        const LAYERS: [(usize, u8); 3] = [(3, 44), (2, 108), (1, 188)];
        for &(outset, alpha) in &LAYERS {
            let d = outset as isize;
            self.stroke_rounded_rect_clipped_alpha(
                xi - d,
                yi - d,
                w.saturating_add(outset * 2),
                h.saturating_add(outset * 2),
                radius.saturating_add(outset),
                accent,
                alpha,
            );
        }
    }

    /// Draws an Apple frosted pill tooltip (`r=7`, drop shadow, specular rim, downward caret at `(cx, bottom_y)`).
    #[allow(dead_code)]
    pub fn draw_apple_tooltip(&mut self, cx: usize, bottom_y: usize, text: &str, dark: bool) {
        if text.is_empty() || self.info.width < 32 || bottom_y < 30 {
            return;
        }
        let tw = crate::gfx::ttf::text_width_px(text, 12);
        let pad_x = 10usize;
        let pill_h = 24usize;
        let caret_h = 5usize;
        let r = 7usize;
        let pill_w = (tw + pad_x * 2).clamp(32, self.info.width.saturating_sub(12));
        let px = cx
            .saturating_sub(pill_w / 2)
            .min(self.info.width.saturating_sub(pill_w + 4))
            .max(4);
        let py = bottom_y.saturating_sub(pill_h + caret_h);

        let (tint, tint_alpha, border, border_alpha, fg) = if dark {
            (
                Color::rgb(30, 34, 46),
                206u8,
                Color::rgb(255, 255, 255),
                62u8,
                Color::rgb(248, 250, 255),
            )
        } else {
            (
                Color::rgb(246, 248, 252),
                222u8,
                Color::rgb(168, 176, 192),
                156u8,
                Color::rgb(24, 28, 36),
            )
        };

        self.draw_soft_shadow(px, py, pill_w, pill_h, r, 10, 4, if dark { 126 } else { 86 });
        self.draw_glass_panel(px, py, pill_w, pill_h, r, tint, tint_alpha, border, border_alpha, true);

        // Downward triangular caret pointing cleanly to (cx, bottom_y)
        let caret_min = px + r + 2;
        let caret_max = px + pill_w.saturating_sub(r + 3);
        let caret_x = if caret_min <= caret_max {
            cx.clamp(caret_min, caret_max)
        } else {
            px + pill_w / 2
        };
        let caret_top = py + pill_h;
        if caret_h >= 2 && caret_top > 0 {
            let throat_half = caret_h - 2;
            self.fill_rect_alpha(
                caret_x.saturating_sub(throat_half),
                caret_top - 1,
                throat_half * 2 + 1,
                1,
                tint,
                228,
            );
        }
        let shadow_col = Color::rgb(0, 0, 0);
        for row in 0..caret_h {
            let half = caret_h.saturating_sub(1 + row);
            let cy_row = caret_top + row;
            let lx = caret_x.saturating_sub(half);
            let rx = caret_x.saturating_add(half);
            if half > 0 {
                self.blend_pixel(lx.saturating_sub(1), cy_row + 1, shadow_col, 42);
                self.blend_pixel(rx + 1, cy_row + 1, shadow_col, 42);
            } else {
                self.blend_pixel(caret_x, cy_row + 1, shadow_col, 56);
            }
            if rx > lx + 1 {
                self.fill_rect_alpha(lx + 1, cy_row, rx - lx - 1, 1, tint, tint_alpha.max(216));
            }
            self.blend_pixel(lx, cy_row, tint, tint_alpha.max(220));
            self.blend_pixel(lx, cy_row, border, border_alpha);
            if rx != lx {
                self.blend_pixel(rx, cy_row, tint, tint_alpha.max(220));
                self.blend_pixel(rx, cy_row, border, border_alpha);
            }
        }

        let has_ttf = crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf();
        let max_text_w = pill_w.saturating_sub(pad_x);
        let draw_w = tw.min(max_text_w);
        let tx = px + pill_w.saturating_sub(draw_w) / 2;
        let ty = py
            + if has_ttf {
                pill_h.saturating_sub(13) / 2
            } else {
                pill_h.saturating_sub(8) / 2
            };
        crate::gfx::ttf::draw_str(self, tx, ty, text, 12, fg, max_text_w);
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

    /// Draws UTF-8 text clipped to `max_w` with a subtle 1px translucent shadow for legibility on glass/wallpapers.
    pub fn draw_str_shadowed(&mut self, x: usize, y: usize, max_w: usize, s: &str, fg: Color) {
        let mut cx = x;
        let limit = x.saturating_add(max_w);
        let shadow = Color::rgb(0, 0, 0);
        for ch in s.chars() {
            if ch == '\n' {
                break;
            }
            let cw = font::char_width(ch);
            if cx.saturating_add(cw) > limit {
                break;
            }
            self.draw_char_alpha(cx, y + 1, ch, shadow, 150);
            self.draw_char(cx, y, ch, fg, None);
            cx = cx.saturating_add(cw);
        }
    }

    /// Draws UTF-8 text with a soft 2-tap ambient drop shadow for floating labels over wallpapers.
    pub fn draw_str_shadowed_soft(&mut self, x: usize, y: usize, max_w: usize, s: &str, fg: Color) {
        let mut cx = x;
        let limit = x.saturating_add(max_w);
        let shadow = Color::rgb(0, 0, 0);
        for ch in s.chars() {
            if ch == '\n' {
                break;
            }
            let cw = font::char_width(ch);
            if cx.saturating_add(cw) > limit {
                break;
            }
            self.draw_char_alpha(cx, y + 1, ch, shadow, 155);
            self.draw_char_alpha(cx + 1, y + 1, ch, shadow, 70);
            self.draw_char(cx, y, ch, fg, None);
            cx = cx.saturating_add(cw);
        }
    }

    /// Draws centered shadowed UTF-8 text within `[x, x + w)`.
    #[allow(dead_code)]
    pub fn draw_str_centered_shadowed(&mut self, x: usize, y: usize, w: usize, s: &str, fg: Color) {
        let tw = font::text_width(s);
        let sx = x.saturating_add(w.saturating_sub(tw) / 2);
        self.draw_str_shadowed(sx, y, w, s, fg);
    }

    fn draw_char_alpha(&mut self, x: usize, y: usize, ch: char, fg: Color, alpha: u8) {
        if let Some(cjk_bits) = font_cjk::glyph_12x12(ch) {
            let base_y = y.saturating_sub(2);
            for (row, &row_bits) in cjk_bits.iter().enumerate() {
                let py = base_y.saturating_add(row);
                for col in 0..12usize {
                    if (row_bits & (0x8000 >> col)) != 0 {
                        self.blend_pixel(x.saturating_add(col), py, fg, alpha);
                    }
                }
            }
            return;
        }
        let bits = font::glyph(ch);
        for (row, &row_bits) in bits.iter().enumerate() {
            let py = y.saturating_add(row);
            for col in 0..8usize {
                if (row_bits & (0x80 >> col)) != 0 {
                    self.blend_pixel(x.saturating_add(col), py, fg, alpha);
                }
            }
        }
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

/// Pure-integer 4x4 subpixel supersampled `n=4` superellipse squircle corner coverage (`0..=255`).
/// Uses `i128` fourth-power arithmetic (`dx^4 + dy^4 <= r^4`) for Apple continuous-curvature icons.
#[inline]
pub fn squircle_corner_cov_4x4(r: usize, lx: usize, ly: usize) -> u8 {
    let r8 = (r as i128) * 8;
    if r8 <= 0 {
        return 255;
    }
    let r4 = r8 * r8;
    let r4_sq = r4 * r4;
    let base_x = (lx as i128) * 8;
    let base_y = (ly as i128) * 8;
    let mut hits = 0u16;
    for sy in 0..4i128 {
        let dy = r8 - (base_y + sy * 2 + 1);
        let dy2 = dy * dy;
        let dy4 = dy2 * dy2;
        for sx in 0..4i128 {
            let dx = r8 - (base_x + sx * 2 + 1);
            let dx2 = dx * dx;
            let dx4 = dx2 * dx2;
            if dx4 + dy4 <= r4_sq {
                hits += 1;
            }
        }
    }
    ((hits * 255 + 8) / 16) as u8
}

/// Pure-integer Liquid Glass specular highlight alpha (`0..=255`) for `(rx, ry)` inside a
/// `w x h` panel with corner radius `r`: curved top-corner gleam along `ry <= r` + subtle bottom bounce rim.
#[inline]
fn glass_specular_alpha(rx: usize, ry: usize, w: usize, h: usize, r: usize) -> u8 {
    if w < 6 || h < 6 {
        return 0;
    }
    if ry >= 1 && ry <= r.max(2) {
        if rx >= r && rx + r < w {
            return match ry {
                1 => 46,
                2 => 16,
                _ => 0,
            };
        }
        if r > 1 && rx >= 1 && rx + 1 < w {
            let lx = if rx < r { rx } else { w - 1 - rx };
            let c_out = corner_cov_4x4(r - 1, lx - 1, ry - 1);
            if c_out > 0 {
                let c_in = if r > 2 && lx >= 2 && ry >= 2 {
                    corner_cov_4x4(r - 2, lx - 2, ry - 2)
                } else {
                    0
                };
                let ring = c_out.saturating_sub(c_in);
                if ring > 0 {
                    let vert_fade = 52usize.saturating_sub((ry.saturating_sub(1) * 38) / r.max(1));
                    return ((ring as u16 * vert_fade as u16 + 127) / 255) as u8;
                }
            }
        }
        return 0;
    }
    if ry + 1 < h && ry + r.max(2) >= h {
        let ly = h - 1 - ry;
        if rx >= r && rx + r < w {
            return if ly == 1 { 16 } else { 0 };
        }
        if r > 1 && rx >= 1 && rx + 1 < w && ly >= 1 {
            let lx = if rx < r { rx } else { w - 1 - rx };
            let c_out = corner_cov_4x4(r - 1, lx - 1, ly - 1);
            if c_out > 0 {
                let c_in = if r > 2 && lx >= 2 && ly >= 2 {
                    corner_cov_4x4(r - 2, lx - 2, ly - 2)
                } else {
                    0
                };
                let ring = c_out.saturating_sub(c_in);
                if ring > 0 {
                    let vert_fade = 18usize.saturating_sub((ly.saturating_sub(1) * 12) / r.max(1));
                    return ((ring as u16 * vert_fade as u16 + 127) / 255) as u8;
                }
            }
        }
    }
    0
}

/// Pure-integer 4x4 subpixel supersampled corner coverage (`0..=255`) for rounded rectangles.
#[inline]
fn corner_cov_4x4(r: usize, lx: usize, ly: usize) -> u8 {
    let r8 = (r as isize) * 8;
    let r8_sq = (r8 as i64) * (r8 as i64);
    let base_x = (lx as isize) * 8;
    let base_y = (ly as isize) * 8;
    let mut hits = 0u16;
    for sy in 0..4isize {
        let dy = (r8 - (base_y + sy * 2 + 1)) as i64;
        let dy2 = dy * dy;
        for sx in 0..4isize {
            let dx = (r8 - (base_x + sx * 2 + 1)) as i64;
            if dx * dx + dy2 <= r8_sq {
                hits += 1;
            }
        }
    }
    ((hits * 255 + 8) / 16) as u8
}

#[inline]
fn compute_fit_crop(
    dw: usize,
    dh: usize,
    img_w: usize,
    img_h: usize,
    fit: u8,
) -> (usize, usize, usize, usize) {
    if fit == 0 {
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
    }
}

#[inline]
fn sample_bilinear_axis(
    p: usize,
    dst_len: usize,
    crop_start: usize,
    crop_len: usize,
    src_len: usize,
) -> (usize, usize, u32) {
    if dst_len <= 1 || crop_len <= 1 || src_len <= 1 {
        let s = crop_start.min(src_len.saturating_sub(1));
        return (s, s, 0);
    }
    let u = ((crop_start as u64) << 8)
        + (((p as u64) * (((crop_len - 1) as u64) << 8)) / ((dst_len - 1) as u64));
    let s0 = ((u >> 8) as usize).min(src_len - 1);
    let s1 = (s0 + 1).min(src_len - 1);
    let frac = (u & 0xFF) as u32;
    (s0, s1, frac)
}

fn build_bilinear_lut(
    draw_w: usize,
    dst_w: usize,
    crop_x: usize,
    crop_w: usize,
    img_w: usize,
) -> Vec<(usize, usize, u32)> {
    let mut lut = Vec::with_capacity(draw_w);
    for px in 0..draw_w {
        lut.push(sample_bilinear_axis(px, dst_w, crop_x, crop_w, img_w));
    }
    lut
}

#[inline]
fn read_vram_raw_info(info: &FramebufferInfo, x: usize, y: usize) -> u32 {
    if info.addr.is_null() || x >= info.width || y >= info.height {
        return 0;
    }
    let bpp_bytes = match info.bpp {
        32 => 4usize,
        24 => 3usize,
        _ => return 0,
    };
    let Some(offset) = y
        .checked_mul(info.pitch)
        .and_then(|r| x.checked_mul(bpp_bytes).and_then(|dx| r.checked_add(dx)))
    else {
        return 0;
    };
    unsafe {
        let p = info.addr.add(offset);
        match info.bpp {
            32 => {
                if (p as usize) & 3 == 0 {
                    p.cast::<u32>().read_volatile()
                } else {
                    u32::from_le_bytes([
                        p.add(0).read_volatile(),
                        p.add(1).read_volatile(),
                        p.add(2).read_volatile(),
                        p.add(3).read_volatile(),
                    ])
                }
            }
            24 => u32::from_le_bytes([
                p.add(0).read_volatile(),
                p.add(1).read_volatile(),
                p.add(2).read_volatile(),
                0,
            ]),
            _ => 0,
        }
    }
}

#[inline]
fn write_pixel_raw_disjoint(
    info: &FramebufferInfo,
    backbuffer: &mut Option<Vec<u32>>,
    x: usize,
    y: usize,
    raw: u32,
) {
    if x >= info.width || y >= info.height {
        return;
    }
    if let Some(ref mut bb) = backbuffer {
        bb[y * info.width + x] = raw;
        return;
    }
    if info.addr.is_null() {
        return;
    }
    let bpp_bytes = match info.bpp {
        32 => 4usize,
        24 => 3usize,
        _ => return,
    };
    if let Some(offset) = y
        .checked_mul(info.pitch)
        .and_then(|r| x.checked_mul(bpp_bytes).and_then(|dx| r.checked_add(dx)))
    {
        unsafe {
            Framebuffer::write_vram_raw_at(info.addr, info.bpp, offset, raw);
        }
    }
}

#[inline]
fn blend_pixel_disjoint(
    info: &FramebufferInfo,
    backbuffer: &mut Option<Vec<u32>>,
    x: usize,
    y: usize,
    color: Color,
    alpha: u8,
) {
    if alpha == 0 || x >= info.width || y >= info.height {
        return;
    }
    if alpha == 255 {
        write_pixel_raw_disjoint(info, backbuffer, x, y, color.pack(info));
        return;
    }
    if let Some(ref mut bb) = backbuffer {
        let idx = y * info.width + x;
        let dst = Color::unpack(bb[idx], info);
        bb[idx] = color.blend(dst, alpha).pack(info);
        return;
    }
    let dst = Color::unpack(read_vram_raw_info(info, x, y), info);
    write_pixel_raw_disjoint(info, backbuffer, x, y, color.blend(dst, alpha).pack(info));
}

#[allow(clippy::too_many_arguments)]
fn blit_cached_glass(
    info: &FramebufferInfo,
    backbuffer: &mut Option<Vec<u32>>,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    bw: usize,
    bh: usize,
    r: usize,
    cached: &[u32],
) {
    let left_end = r.min(bw);
    let right_start = w.saturating_sub(r).min(bw);
    for ry in 0..bh {
        let py = y + ry;
        let src_row = ry * bw;
        let in_top = r > 1 && ry < r;
        let in_bot = r > 1 && ry + r >= h;
        if !in_top && !in_bot {
            if let Some(ref mut bb) = backbuffer {
                let dst_row = py * info.width + x;
                bb[dst_row..dst_row + bw].copy_from_slice(&cached[src_row..src_row + bw]);
            } else {
                for rx in 0..bw {
                    write_pixel_raw_disjoint(info, backbuffer, x + rx, py, cached[src_row + rx]);
                }
            }
            continue;
        }
        let ly = if in_top { ry } else { h - 1 - ry };
        for rx in 0..left_end {
            let cov = corner_cov_4x4(r, rx, ly);
            if cov == 255 {
                write_pixel_raw_disjoint(info, backbuffer, x + rx, py, cached[src_row + rx]);
            } else if cov > 0 {
                let col = Color::unpack(cached[src_row + rx], info);
                blend_pixel_disjoint(info, backbuffer, x + rx, py, col, cov);
            }
        }
        if right_start > left_end {
            if let Some(ref mut bb) = backbuffer {
                let dst_row = py * info.width + x + left_end;
                bb[dst_row..dst_row + (right_start - left_end)]
                    .copy_from_slice(&cached[src_row + left_end..src_row + right_start]);
            } else {
                for rx in left_end..right_start {
                    write_pixel_raw_disjoint(info, backbuffer, x + rx, py, cached[src_row + rx]);
                }
            }
        }
        for rx in right_start..bw {
            let lx = w - 1 - rx;
            let cov = corner_cov_4x4(r, lx, ly);
            if cov == 255 {
                write_pixel_raw_disjoint(info, backbuffer, x + rx, py, cached[src_row + rx]);
            } else if cov > 0 {
                let col = Color::unpack(cached[src_row + rx], info);
                blend_pixel_disjoint(info, backbuffer, x + rx, py, col, cov);
            }
        }
    }
}

/// Self-test verifying liquid-glass blur cache miss, bit-exact hit, and background-change invalidation.
#[allow(dead_code)]
pub fn glass_cache_selftest() -> bool {
    let w = 64usize;
    let h = 48usize;
    let mut vram = alloc::vec![0u32; w * h];
    let info = FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: w,
        height: h,
        pitch: w * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(info);
    let paint_bg = |f: &mut Framebuffer| {
        f.fill_gradient_v(0, 0, w, h, Color::rgb(24, 56, 128), Color::rgb(220, 128, 84));
    };
    let snapshot = |f: &Framebuffer| -> Vec<u32> {
        let mut out = Vec::with_capacity(w * h);
        for py in 0..h {
            for px in 0..w {
                out.push(f.get_pixel_raw(px, py));
            }
        }
        out
    };

    let tint = Color::rgb(28, 34, 52);
    let border = Color::rgb(255, 255, 255);
    let (h0, m0) = glass_cache_stats();

    // 1. First call populates the slot (cache miss).
    paint_bg(&mut fb);
    fb.draw_glass_panel(8, 8, 48, 32, 8, tint, 140, border, 80, true);
    let (h1, m1) = glass_cache_stats();
    if h1 != h0 || m1 != m0 + 1 {
        return false;
    }
    let pass1 = snapshot(&fb);

    // 2. Identical background + parameters hits cache and produces bit-exact output.
    paint_bg(&mut fb);
    fb.draw_glass_panel(8, 8, 48, 32, 8, tint, 140, border, 80, true);
    let (h2, m2) = glass_cache_stats();
    if h2 != h1 + 1 || m2 != m1 {
        return false;
    }
    let pass2 = snapshot(&fb);
    if pass1 != pass2 {
        return false;
    }

    // 3. Modifying a sampled background pixel inside the panel invalidates the slot.
    paint_bg(&mut fb);
    fb.put_pixel(8 + 48 / 2, 8 + 32 / 2, Color::rgb(255, 48, 24));
    fb.draw_glass_panel(8, 8, 48, 32, 8, tint, 140, border, 80, true);
    let (h3, m3) = glass_cache_stats();
    if h3 != h2 || m3 != m2 + 1 {
        return false;
    }
    let pass3 = snapshot(&fb);
    pass3 != pass1
}

#[inline]
fn lerp_u8(a: u8, b: u8, num: usize, denom: usize) -> u8 {
    let a64 = a as i64;
    let b64 = b as i64;
    let v = a64 + ((b64 - a64) * (num as i64)) / (denom as i64);
    v.clamp(0, 255) as u8
}

/// Pure-integer exact floor square root across the entire `u64` range
/// (`r * r <= n < (r + 1) * (r + 1)`), overflow-safe up to `u64::MAX`.
#[inline]
pub fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let shift = (64 - n.leading_zeros() + 1) >> 1;
    let mut x = 1u64 << shift;
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Fast pure-integer square root for `u128` values using `isqrt_u64` (zero `u128` division).
#[allow(dead_code)]
#[inline]
fn isqrt_u128_fast(n: u128) -> u64 {
    if n <= u64::MAX as u128 {
        return isqrt_u64(n as u64);
    }
    let bits = 128 - n.leading_zeros();
    let half_shift = (bits - 64 + 1) >> 1;
    let scaled = (n >> (half_shift * 2)) as u64;
    isqrt_u64(scaled) << half_shift
}

/// Hardware `u64`-backed division of a `u128` numerator by a `u64` denominator.
#[inline]
fn div_u128_by_u64(mut num: u128, mut den: u64) -> u64 {
    if den == 0 {
        return u64::MAX;
    }
    if num <= u64::MAX as u128 {
        return (num as u64) / den;
    }
    while num > u64::MAX as u128 && den > 1 {
        num >>= 1;
        den >>= 1;
    }
    if num <= u64::MAX as u128 {
        (num as u64) / den.max(1)
    } else {
        u64::MAX
    }
}

/// Maps Q8 signed distance (`1/256` px, negative inside, positive outside) to 256-level
/// analytical anti-aliasing coverage across `+-0.75 px` (`+-12` Q4 = `+-192` Q8).
#[inline]
fn sdf_cov_q8(sdf_q8: i64) -> u8 {
    const AA_HALF_Q8: i64 = 192;
    const AA_SPAN_Q8: i64 = 384;
    if sdf_q8 <= -AA_HALF_Q8 {
        255
    } else if sdf_q8 >= AA_HALF_Q8 {
        0
    } else {
        (((AA_HALF_Q8 - sdf_q8) * 255 + AA_HALF_Q8) / AA_SPAN_Q8) as u8
    }
}

#[inline]
fn mul_alpha(cov: u8, alpha: u8) -> u8 {
    if cov == 0 || alpha == 0 {
        0
    } else if cov == 255 {
        alpha
    } else if alpha == 255 {
        cov
    } else {
        (((cov as u16) * (alpha as u16) + 127) / 255) as u8
    }
}

#[inline]
fn q4_bbox_pixels(
    min_x_q4: i64,
    max_x_q4: i64,
    min_y_q4: i64,
    max_y_q4: i64,
    pad_q4: i64,
    fb_w: usize,
    fb_h: usize,
) -> Option<(usize, usize, usize, usize)> {
    if fb_w == 0 || fb_h == 0 {
        return None;
    }
    let x0 = min_x_q4.saturating_sub(pad_q4).div_euclid(16).max(0);
    let x1 = max_x_q4
        .saturating_add(pad_q4)
        .div_euclid(16)
        .min(fb_w as i64 - 1);
    let y0 = min_y_q4.saturating_sub(pad_q4).div_euclid(16).max(0);
    let y1 = max_y_q4
        .saturating_add(pad_q4)
        .div_euclid(16)
        .min(fb_h as i64 - 1);
    if x0 > x1 || y0 > y1 {
        return None;
    }
    Some((x0 as usize, x1 as usize, y0 as usize, y1 as usize))
}

#[inline]
fn dist_q8_from_d2_q4(d2_q4: u128) -> i64 {
    if d2_q4 <= (u64::MAX as u128 >> 8) {
        isqrt_u64((d2_q4 as u64) << 8) as i64
    } else if d2_q4 <= u64::MAX as u128 {
        (isqrt_u64(d2_q4 as u64) as i64).saturating_mul(16)
    } else {
        i64::MAX / 4
    }
}

#[inline]
fn seg_len_q8(dx: i64, dy: i64) -> (i128, u64) {
    let len_sq = (dx as i128) * (dx as i128) + (dy as i128) * (dy as i128);
    let len_q8 = dist_q8_from_d2_q4(len_sq as u128).max(0) as u64;
    (len_sq, len_q8)
}

#[allow(dead_code)]
#[inline]
fn cross_q4(ax: i64, ay: i64, bx: i64, by: i64) -> i128 {
    (ax as i128) * (by as i128) - (ay as i128) * (bx as i128)
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
#[inline]
fn seg_dist_q8(
    px_q4: i64,
    py_q4: i64,
    x0_q4: i64,
    y0_q4: i64,
    x1_q4: i64,
    y1_q4: i64,
    abx: i64,
    aby: i64,
    len_sq: i128,
    len_q8: u64,
) -> i64 {
    let apx = (px_q4 - x0_q4) as i128;
    let apy = (py_q4 - y0_q4) as i128;
    if len_sq == 0 || len_q8 == 0 {
        let d2 = (apx * apx + apy * apy) as u128;
        return dist_q8_from_d2_q4(d2);
    }
    let dot = apx * (abx as i128) + apy * (aby as i128);
    if dot <= 0 {
        let d2 = (apx * apx + apy * apy) as u128;
        return dist_q8_from_d2_q4(d2);
    }
    if dot >= len_sq {
        let bpx = (px_q4 - x1_q4) as i128;
        let bpy = (py_q4 - y1_q4) as i128;
        let d2 = (bpx * bpx + bpy * bpy) as u128;
        return dist_q8_from_d2_q4(d2);
    }
    let cross = (apx * (aby as i128) - apy * (abx as i128)).unsigned_abs();
    div_u128_by_u64(
        cross.saturating_mul(256).saturating_add((len_q8 >> 1) as u128),
        len_q8,
    )
    .min(i64::MAX as u64) as i64
}

/// Self-test verifying `isqrt_u64` exactness and all v71 pure-integer analytical SDF primitives.
#[allow(dead_code)]
pub fn fb_sdf_v71_selftest() -> bool {
    // 1. Exact integer square root verification across edge cases and full u64 range
    let isqrt_cases: [(u64, u64); 10] = [
        (0, 0),
        (1, 1),
        (2, 1),
        (15, 3),
        (16, 4),
        (65_535, 255),
        (65_536, 256),
        (1_000_000_000_000, 1_000_000),
        ((u32::MAX as u64) * (u32::MAX as u64) - 1, u32::MAX as u64 - 1),
        (u64::MAX, u32::MAX as u64),
    ];
    for &(input, expected) in &isqrt_cases {
        if isqrt_u64(input) != expected {
            return false;
        }
    }

    let w = 96usize;
    let h = 96usize;
    let mut vram = alloc::vec![0u32; w * h];
    let info = FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: w,
        height: h,
        pitch: w * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(info);
    let black = Color::rgb(0, 0, 0);
    let white = Color::rgb(255, 255, 255);

    // 2. Analytical SDF capsule AA ramp verification (solid core + smooth intermediate ramp)
    fb.clear(black);
    fb.draw_capsule_seg_aa(12 * 16, 14 * 16, 78 * 16, 52 * 16, 28, white, 255);
    let mut solid_hits = 0usize;
    let mut seen_levels = [false; 256];
    for py in 8..60 {
        for px in 8..86 {
            let r = fb.get_pixel(px, py).r;
            if r == 255 {
                solid_hits += 1;
            } else if r > 0 {
                seen_levels[r as usize] = true;
            }
        }
    }
    let distinct_aa_levels = seen_levels.iter().filter(|&&v| v).count();
    if solid_hits < 20 || distinct_aa_levels < 8 {
        return false;
    }

    // Smoke-test gradient capsule
    fb.clear(black);
    fb.draw_capsule_seg_grad_aa(
        48 * 16,
        16 * 16,
        48 * 16,
        80 * 16,
        40,
        Color::rgb(255, 40, 40),
        Color::rgb(40, 60, 255),
        255,
    );
    let cap_top = fb.get_pixel(48, 20);
    let cap_bot = fb.get_pixel(48, 76);
    if cap_top.r <= cap_top.b || cap_bot.b <= cap_bot.r {
        return false;
    }

    // 3. Arc (90-deg Wi-Fi minor arc & 240-deg large gauge), rounded triangle, quad, bezier,
    //    ellipse, and 3D shaded sphere smoke tests
    fb.clear(black);
    fb.draw_arc_aa(48 * 16, 48 * 16, 20 * 16, 24, (-181, -181), (181, -181), false, white, 255);
    if fb.get_pixel(48, 28).r < 200 || fb.get_pixel(48, 68).r != 0 {
        return false;
    }
    fb.clear(black);
    fb.draw_arc_aa(48 * 16, 48 * 16, 20 * 16, 24, (-222, 128), (222, 128), true, white, 255);
    if fb.get_pixel(48, 28).r < 200
        || fb.get_pixel(28, 48).r < 200
        || fb.get_pixel(68, 48).r < 200
        || fb.get_pixel(48, 68).r != 0
    {
        return false;
    }

    fb.clear(black);
    fb.fill_rounded_triangle_aa((48 * 16, 22 * 16), (72 * 16, 68 * 16), (24 * 16, 68 * 16), 32, white, 255);
    if fb.get_pixel(48, 52).r != 255 || fb.get_pixel(48, 20).r < 180 || fb.get_pixel(4, 4).r != 0 {
        return false;
    }
    fb.clear(black);
    // Reverse winding verification for fill_triangle_aa
    fb.fill_triangle_aa((48 * 16, 22 * 16), (24 * 16, 68 * 16), (72 * 16, 68 * 16), white, 255);
    if fb.get_pixel(48, 52).r != 255 || fb.get_pixel(4, 4).r != 0 {
        return false;
    }

    fb.clear(black);
    fb.fill_quad_aa(
        [(28 * 16, 20 * 16), (68 * 16, 20 * 16), (76 * 16, 76 * 16), (20 * 16, 76 * 16)],
        Color::rgb(240, 40, 40),
        Color::rgb(40, 80, 240),
        255,
    );
    let q_top = fb.get_pixel(48, 26);
    let q_bot = fb.get_pixel(48, 70);
    if q_top.r <= q_top.b || q_bot.b <= q_bot.r || fb.get_pixel(4, 4).r != 0 {
        return false;
    }

    // Bezier single-pass non-double-blending verification (alpha = 180 -> midpoint stays ~180)
    fb.clear(black);
    fb.draw_quad_bezier_aa((18 * 16, 36 * 16), (48 * 16, 76 * 16), (78 * 16, 36 * 16), 24, white, 180);
    let bz_mid = fb.get_pixel(48, 56).r;
    if bz_mid < 165 || bz_mid > 195 {
        return false;
    }

    // Axis-aligned analytical SDF ellipse
    fb.clear(black);
    fb.fill_ellipse_aa(48 * 16, 48 * 16, 24 * 16, 12 * 16, white, 255);
    if fb.get_pixel(48, 48).r != 255 || fb.get_pixel(66, 48).r < 200 || fb.get_pixel(48, 66).r != 0 {
        return false;
    }

    // 3D off-center spherical shading verification (top-left brighter than bottom-right)
    fb.clear(black);
    fb.draw_circle_shaded_aa(
        48 * 2,
        48 * 2,
        20 * 2,
        Color::rgb(255, 255, 255),
        Color::rgb(140, 140, 140),
        Color::rgb(36, 36, 36),
        255,
    );
    let sph_tl = fb.get_pixel(42, 42).r;
    let sph_br = fb.get_pixel(56, 56).r;
    if sph_tl <= sph_br || sph_tl < 180 || fb.get_pixel(4, 4).r != 0 {
        return false;
    }

    // 4. Apple 3-layer squircle base: corner transparency + top specular > bottom bevel + shadow
    let bg = Color::rgb(24, 48, 88);
    fb.clear(bg);
    fb.fill_squircle_apple_base(
        24,
        24,
        48,
        Color::rgb(100, 100, 100),
        Color::rgb(100, 100, 100),
        64,
        44,
    );
    let corner_tl = fb.get_pixel(24, 24);
    let corner_tr = fb.get_pixel(24 + 47, 24);
    let top_spec = fb.get_pixel(24 + 24, 24);
    let mid_body = fb.get_pixel(24 + 24, 24 + 30);
    let bot_bevel = fb.get_pixel(24 + 24, 24 + 47);
    let under_shadow = fb.get_pixel(24 + 24, 24 + 49);
    if corner_tl != bg || corner_tr != bg {
        return false;
    }
    if top_spec.r <= mid_body.r || mid_body.r <= bot_bevel.r {
        return false;
    }
    if under_shadow.b >= bg.b {
        return false;
    }

    crate::serial_println!(
        "[wmos] fb_sdf_v71 selftest ok isqrt=ok capsule=ok arc_tri=ok squircle_apple=ok"
    );
    true
}
