//! Pure-Rust `#![no_std]` Zero-Float TrueType (`.ttf`) Vector Font Engine (`gfx/ttf.rs`).
//!
//! Parses standard OpenType/TrueType `sfnt` tables (`head`, `maxp`, `hhea`, `hmtx`, `cmap` Format 4/12,
//! `loca` short/long, and `glyf` simple + compound outlines), subdivides quadratic Bezier curves in
//! exact 64-bit integer fixed-point math (strictly integer-only, zero floats), and rasterizes anti-aliased glyphs at
//! arbitrary pixel sizes (`12px..=64px`) via a 4x4 supersampled non-zero winding scanline rasterizer.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;
use crate::fs;
use crate::gfx::color::Color;
use crate::gfx::fb::Framebuffer;
use crate::serial_println;

pub const GLYPH_LRU_CAPACITY: usize = 512;
const MAX_GLYPH_DIM: usize = 80;
const SUB_STEPS: i64 = 6; // Quadratic Bezier integer subdivision segments
const F2DOT14_ONE: i32 = 16384; // 1.0 in TrueType F2Dot14 fixed-point

#[inline]
fn is_cjk_codepoint(ch: char) -> bool {
    ch >= '\u{2E80}'
}

#[inline]
fn div_f2dot14(v: i64) -> i32 {
    if v >= 0 {
        ((v + (F2DOT14_ONE as i64 / 2)) >> 14) as i32
    } else {
        -((-v + (F2DOT14_ONE as i64 / 2)) >> 14) as i32
    }
}

/// Pure-integer 2D affine transform (`F2Dot14` 2x2 matrix + FUnit translation) for composite glyphs.
#[derive(Clone, Copy)]
struct Affine2x3 {
    a: i32,  // xscale  (F2Dot14)
    b: i32,  // scale01 (F2Dot14)
    c: i32,  // scale10 (F2Dot14)
    d: i32,  // yscale  (F2Dot14)
    dx: i32, // x offset in FUnits
    dy: i32, // y offset in FUnits
}

impl Affine2x3 {
    const fn identity() -> Self {
        Self {
            a: F2DOT14_ONE,
            b: 0,
            c: 0,
            d: F2DOT14_ONE,
            dx: 0,
            dy: 0,
        }
    }

    #[inline]
    fn apply(&self, x: i32, y: i32) -> (i32, i32) {
        if self.a == F2DOT14_ONE && self.b == 0 && self.c == 0 && self.d == F2DOT14_ONE {
            return (x.saturating_add(self.dx), y.saturating_add(self.dy));
        }
        let nx = div_f2dot14(x as i64 * self.a as i64 + y as i64 * self.c as i64)
            .saturating_add(self.dx);
        let ny = div_f2dot14(x as i64 * self.b as i64 + y as i64 * self.d as i64)
            .saturating_add(self.dy);
        (nx, ny)
    }

    /// Composes `outer(inner(p))` in exact integer fixed-point math.
    #[inline]
    fn compose(outer: Self, inner: Self) -> Self {
        Self {
            a: div_f2dot14(outer.a as i64 * inner.a as i64 + outer.c as i64 * inner.b as i64),
            b: div_f2dot14(outer.b as i64 * inner.a as i64 + outer.d as i64 * inner.b as i64),
            c: div_f2dot14(outer.a as i64 * inner.c as i64 + outer.c as i64 * inner.d as i64),
            d: div_f2dot14(outer.b as i64 * inner.c as i64 + outer.d as i64 * inner.d as i64),
            dx: div_f2dot14(outer.a as i64 * inner.dx as i64 + outer.c as i64 * inner.dy as i64)
                .saturating_add(outer.dx),
            dy: div_f2dot14(outer.b as i64 * inner.dx as i64 + outer.d as i64 * inner.dy as i64)
                .saturating_add(outer.dy),
        }
    }
}

#[derive(Clone)]
pub struct TtfInfo {
    pub path: String,
    pub num_glyphs: u16,
    pub units_per_em: u16,
    pub ascent: i16,
    pub descent: i16,
    pub cached_glyphs: usize,
    pub bytes: usize,
}

#[derive(Clone)]
pub struct RasterGlyph {
    pub width: usize,
    pub height: usize,
    pub offset_x: i32,
    pub offset_y: i32,
    pub advance: i32,
    pub alpha: Vec<u8>, // row-major width * height (0..=255)
}

#[derive(Clone, Copy)]
struct OutlinePt {
    x: i32,
    y: i32,
    on_curve: bool,
}

#[derive(Clone, Copy)]
struct Edge {
    x0: i32, // 4x subpixel coordinates
    y0: i32,
    x1: i32,
    y1: i32,
    dir: i32, // +1 downward, -1 upward
}

struct FontTables {
    path: String,
    data: Vec<u8>,
    units_per_em: u16,
    num_glyphs: u16,
    ascent: i16,
    descent: i16,
    num_hmetrics: u16,
    loca_long: bool,
    cmap_off: usize,
    cmap_len: usize,
    loca_off: usize,
    loca_len: usize,
    glyf_off: usize,
    glyf_len: usize,
    hmtx_off: usize,
    hmtx_len: usize,
}

/// Cache key for the 512-slot `GlyphLruCache`: `(codepoint, px_size, weight)`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GlyphCacheKey {
    pub codepoint: u32,
    pub px_size: u8,
    pub weight: u8,
}

/// Cached rasterized alpha tile stored in `GlyphLruCache` along with LRU age telemetry.
#[derive(Clone)]
pub struct CachedGlyphTile {
    pub glyph: RasterGlyph,
    pub from_cjk: bool,
    pub last_used: u64,
}

/// Telemetry counters reported by `GlyphLruCache`.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct GlyphCacheStats {
    pub len: usize,
    pub capacity: usize,
    pub hits: u64,
    pub misses: u64,
    pub evictions: u64,
}

/// Fixed-capacity 512-slot LRU glyph tile cache keyed by `(codepoint, px_size, weight)`.
pub struct GlyphLruCache {
    capacity: usize,
    clock: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    slots: Vec<(GlyphCacheKey, CachedGlyphTile)>,
}

impl GlyphLruCache {
    /// Creates a new `GlyphLruCache` with capacity `capacity` (clamped to at least 1).
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            clock: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            slots: Vec::with_capacity(cap.min(GLYPH_LRU_CAPACITY)),
        }
    }

    #[inline]
    fn tick(&mut self) -> u64 {
        self.clock = self.clock.wrapping_add(1);
        self.clock
    }

    /// Looks up `key`, promoting it to MRU and incrementing `hits` (or `misses` on miss).
    pub fn get(&mut self, key: GlyphCacheKey) -> Option<&CachedGlyphTile> {
        let pos = self.slots.iter().position(|(k, _)| *k == key);
        if let Some(idx) = pos {
            let stamp = self.tick();
            self.hits = self.hits.saturating_add(1);
            let entry = &mut self.slots[idx].1;
            entry.last_used = stamp;
            return Some(entry);
        }
        self.misses = self.misses.saturating_add(1);
        None
    }

    /// Inserts or updates `key`, evicting the least-recently-used slot when full.
    pub fn insert(&mut self, key: GlyphCacheKey, glyph: RasterGlyph, from_cjk: bool) {
        let stamp = self.tick();
        if let Some((_, existing)) = self.slots.iter_mut().find(|(k, _)| *k == key) {
            existing.glyph = glyph;
            existing.from_cjk = from_cjk;
            existing.last_used = stamp;
            return;
        }
        let tile = CachedGlyphTile {
            glyph,
            from_cjk,
            last_used: stamp,
        };
        if self.slots.len() >= self.capacity {
            let mut victim = 0usize;
            let mut oldest = self.slots[0].1.last_used;
            for i in 1..self.slots.len() {
                if self.slots[i].1.last_used < oldest {
                    oldest = self.slots[i].1.last_used;
                    victim = i;
                }
            }
            self.slots[victim] = (key, tile);
            self.evictions = self.evictions.saturating_add(1);
        } else {
            self.slots.push((key, tile));
        }
    }

    /// Retains only slots matching `pred`.
    pub fn retain<F>(&mut self, mut pred: F)
    where
        F: FnMut(&GlyphCacheKey, &CachedGlyphTile) -> bool,
    {
        self.slots.retain(|(k, v)| pred(k, v));
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub fn count_where<F>(&self, mut pred: F) -> usize
    where
        F: FnMut(&CachedGlyphTile) -> bool,
    {
        self.slots.iter().filter(|(_, v)| pred(v)).count()
    }

    pub fn stats(&self) -> GlyphCacheStats {
        GlyphCacheStats {
            len: self.slots.len(),
            capacity: self.capacity,
            hits: self.hits,
            misses: self.misses,
            evictions: self.evictions,
        }
    }
}

struct TtfEngine {
    font: Option<FontTables>,
    cjk: Option<FontTables>,
    cache: GlyphLruCache,
}

impl TtfEngine {
    fn new(font: Option<FontTables>, cjk: Option<FontTables>) -> Self {
        Self {
            font,
            cjk,
            cache: GlyphLruCache::new(GLYPH_LRU_CAPACITY),
        }
    }

    fn get_glyph_with_source(&mut self, ch: char, px_size: u16) -> Option<(RasterGlyph, bool)> {
        let key = GlyphCacheKey {
            codepoint: ch as u32,
            px_size: px_size.clamp(1, 255) as u8,
            weight: 0,
        };
        if let Some(cached) = self.cache.get(key) {
            return Some((cached.glyph.clone(), cached.from_cjk));
        }

        let resolved = if let Some(ref primary) = self.font {
            if let Some(glyph) = primary.rasterize_char(ch, px_size) {
                Some((glyph, false))
            } else if is_cjk_codepoint(ch) {
                self.cjk
                    .as_ref()
                    .and_then(|cjk_font| cjk_font.rasterize_char(ch, px_size))
                    .map(|g| (g, true))
                    .or_else(|| rasterize_gb2312_pack_glyph(ch, px_size))
            } else {
                None
            }
        } else if is_cjk_codepoint(ch) {
            self.cjk
                .as_ref()
                .and_then(|cjk_font| cjk_font.rasterize_char(ch, px_size))
                .map(|g| (g, true))
                .or_else(|| rasterize_gb2312_pack_glyph(ch, px_size))
        } else {
            None
        }?;

        self.cache.insert(key, resolved.0.clone(), resolved.1);
        Some(resolved)
    }

    fn render_cjk_metrics_inner(
        &mut self,
        text: &str,
        px: u16,
    ) -> Option<(usize, usize, usize, usize, bool)> {
        if self.font.is_none() && self.cjk.is_none() {
            return None;
        }
        let mut pen_x: i32 = 0;
        let mut lit = 0usize;
        let mut aa_pixels = 0usize;
        let mut used_cjk_ttf = false;
        for ch in text.chars() {
            if let Some((g, from_cjk)) = self.get_glyph_with_source(ch, px) {
                if from_cjk {
                    used_cjk_ttf = true;
                }
                for &a in &g.alpha {
                    if a > 0 {
                        lit += 1;
                        if a < 245 {
                            aa_pixels += 1;
                        }
                    }
                }
                pen_x += g.advance;
            } else {
                pen_x += if is_cjk_codepoint(ch) {
                    px as i32
                } else {
                    (px as i32) / 2
                };
            }
        }
        Some((pen_x.max(0) as usize, px as usize, lit, aa_pixels, used_cjk_ttf))
    }
}

struct TtfLock {
    locked: AtomicBool,
    inner: UnsafeCell<Option<TtfEngine>>,
}

unsafe impl Sync for TtfLock {}

static TTF: TtfLock = TtfLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(None),
};

struct Guard<'a> {
    lock: &'a TtfLock,
    saved_if: bool,
}

impl<'a> Guard<'a> {
    fn acquire(lock: &'a TtfLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    fn inner_mut(&mut self) -> &mut Option<TtfEngine> {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

#[inline]
fn be16(b: &[u8], off: usize) -> Option<u16> {
    if off.checked_add(2)? <= b.len() {
        Some(u16::from_be_bytes([b[off], b[off + 1]]))
    } else {
        None
    }
}

#[inline]
fn be16i(b: &[u8], off: usize) -> Option<i16> {
    be16(b, off).map(|v| v as i16)
}

#[inline]
fn be32(b: &[u8], off: usize) -> Option<u32> {
    if off.checked_add(4)? <= b.len() {
        Some(u32::from_be_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]))
    } else {
        None
    }
}

impl FontTables {
    fn parse(path: &str, data: Vec<u8>) -> Option<Self> {
        let sfnt = be32(&data, 0)?;
        if sfnt != 0x0001_0000 && sfnt != 0x7472_7565 {
            return None;
        }
        let num_tables = be16(&data, 4)? as usize;
        let mut head = None;
        let mut maxp = None;
        let mut hhea = None;
        let mut hmtx = None;
        let mut cmap = None;
        let mut loca = None;
        let mut glyf = None;

        for i in 0..num_tables {
            let rec = 12 + i * 16;
            if rec + 16 > data.len() {
                break;
            }
            let tag = &data[rec..rec + 4];
            let off = be32(&data, rec + 8)? as usize;
            let len = be32(&data, rec + 12)? as usize;
            if off.checked_add(len)? > data.len() {
                continue;
            }
            match tag {
                b"head" => head = Some((off, len)),
                b"maxp" => maxp = Some((off, len)),
                b"hhea" => hhea = Some((off, len)),
                b"hmtx" => hmtx = Some((off, len)),
                b"cmap" => cmap = Some((off, len)),
                b"loca" => loca = Some((off, len)),
                b"glyf" => glyf = Some((off, len)),
                _ => {}
            }
        }

        let (head_off, _) = head?;
        let (maxp_off, _) = maxp?;
        let (hhea_off, _) = hhea?;
        let (hmtx_off, hmtx_len) = hmtx?;
        let (cmap_off, cmap_len) = cmap?;
        let (loca_off, loca_len) = loca?;
        let (glyf_off, glyf_len) = glyf?;

        let units_per_em = be16(&data, head_off + 18)?;
        if units_per_em == 0 {
            return None;
        }
        let loca_fmt = be16i(&data, head_off + 50)?;
        let num_glyphs = be16(&data, maxp_off + 4)?;
        let ascent = be16i(&data, hhea_off + 4)?;
        let descent = be16i(&data, hhea_off + 6)?;
        let num_hmetrics = be16(&data, hhea_off + 34)?.max(1);

        Some(Self {
            path: String::from(path),
            data,
            units_per_em,
            num_glyphs,
            ascent,
            descent,
            num_hmetrics,
            loca_long: loca_fmt != 0,
            cmap_off,
            cmap_len,
            loca_off,
            loca_len,
            glyf_off,
            glyf_len,
            hmtx_off,
            hmtx_len,
        })
    }

    fn info(&self, cached_glyphs: usize) -> TtfInfo {
        TtfInfo {
            path: self.path.clone(),
            num_glyphs: self.num_glyphs,
            units_per_em: self.units_per_em,
            ascent: self.ascent,
            descent: self.descent,
            cached_glyphs,
            bytes: self.data.len(),
        }
    }

    fn glyph_index(&self, ch: char) -> Option<u16> {
        let cp = ch as u32;
        let cmap = &self.data[self.cmap_off..self.cmap_off + self.cmap_len];
        let num_sub = be16(cmap, 2)? as usize;

        let mut fmt12_off = None;
        let mut fmt4_off = None;
        for i in 0..num_sub {
            let rec = 4 + i * 8;
            let pid = be16(cmap, rec)?;
            let eid = be16(cmap, rec + 2)?;
            let sub_off = be32(cmap, rec + 4)? as usize;
            if sub_off + 2 > cmap.len() {
                continue;
            }
            let fmt = be16(cmap, sub_off)?;
            if fmt == 12 && ((pid == 3 && eid == 10) || pid == 0) {
                fmt12_off = Some(sub_off);
            } else if fmt == 12 && fmt12_off.is_none() {
                fmt12_off = Some(sub_off);
            } else if fmt == 4
                && ((pid == 3 && (eid == 1 || eid == 10)) || pid == 0)
                && fmt4_off.is_none()
            {
                fmt4_off = Some(sub_off);
            }
        }

        if let Some(sub) = fmt12_off {
            let n_groups = (be32(cmap, sub + 12)? as usize).min(65536);
            if n_groups > 0 && sub + 16 + n_groups * 12 <= cmap.len() {
                if n_groups <= 32 {
                    for g in 0..n_groups {
                        let goff = sub + 16 + g * 12;
                        let start = be32(cmap, goff)?;
                        let end = be32(cmap, goff + 4)?;
                        let start_gid = be32(cmap, goff + 8)?;
                        if cp >= start && cp <= end {
                            let gid = start_gid.saturating_add(cp - start);
                            if gid != 0 && gid < self.num_glyphs as u32 {
                                return Some(gid as u16);
                            }
                            return None;
                        }
                    }
                } else {
                    let mut lo = 0usize;
                    let mut hi = n_groups;
                    while lo < hi {
                        let mid = lo + (hi - lo) / 2;
                        let goff = sub + 16 + mid * 12;
                        let start = be32(cmap, goff)?;
                        let end = be32(cmap, goff + 4)?;
                        if cp < start {
                            hi = mid;
                        } else if cp > end {
                            lo = mid + 1;
                        } else {
                            let start_gid = be32(cmap, goff + 8)?;
                            let gid = start_gid.saturating_add(cp - start);
                            if gid != 0 && gid < self.num_glyphs as u32 {
                                return Some(gid as u16);
                            }
                            return None;
                        }
                    }
                }
            }
        }

        if let Some(sub) = fmt4_off {
            if cp > 0xFFFF {
                return None;
            }
            let c16 = cp as u16;
            let seg_count = (be16(cmap, sub + 6)? / 2) as usize;
            let end_base = sub + 14;
            let start_base = end_base + seg_count * 2 + 2;
            let delta_base = start_base + seg_count * 2;
            let range_base = delta_base + seg_count * 2;

            for i in 0..seg_count {
                let end_c = be16(cmap, end_base + i * 2)?;
                if c16 > end_c {
                    continue;
                }
                let start_c = be16(cmap, start_base + i * 2)?;
                if c16 < start_c {
                    return None;
                }
                let delta = be16i(cmap, delta_base + i * 2)? as i32;
                let roff = be16(cmap, range_base + i * 2)? as usize;
                let gid = if roff == 0 {
                    ((c16 as i32 + delta) & 0xFFFF) as u16
                } else {
                    let gaddr = range_base + i * 2 + roff + ((c16 - start_c) as usize) * 2;
                    let raw = be16(cmap, gaddr)?;
                    if raw == 0 {
                        0
                    } else {
                        ((raw as i32 + delta) & 0xFFFF) as u16
                    }
                };
                return if gid == 0 || gid >= self.num_glyphs {
                    None
                } else {
                    Some(gid)
                };
            }
        }
        None
    }

    fn advance_width(&self, gid: u16) -> u16 {
        let hmtx = &self.data[self.hmtx_off..self.hmtx_off + self.hmtx_len];
        let idx = (gid as usize).min((self.num_hmetrics as usize).saturating_sub(1));
        be16(hmtx, idx * 4).unwrap_or(self.units_per_em / 2)
    }

    fn glyph_slice(&self, gid: u16) -> Option<&[u8]> {
        if gid >= self.num_glyphs {
            return None;
        }
        let loca = &self.data[self.loca_off..self.loca_off + self.loca_len];
        let (o0, o1) = if self.loca_long {
            let i = (gid as usize) * 4;
            (be32(loca, i)? as usize, be32(loca, i + 4)? as usize)
        } else {
            let i = (gid as usize) * 2;
            ((be16(loca, i)? as usize) * 2, (be16(loca, i + 2)? as usize) * 2)
        };
        if o1 <= o0 || o1 > self.glyf_len {
            return None;
        }
        Some(&self.data[self.glyf_off + o0..self.glyf_off + o1])
    }

    fn extract_contours(
        &self,
        gid: u16,
        xform: Affine2x3,
        depth: u8,
        out: &mut Vec<Vec<OutlinePt>>,
    ) {
        if depth > 4 {
            return;
        }
        let Some(g) = self.glyph_slice(gid) else {
            return;
        };
        let Some(n_contours) = be16i(g, 0) else {
            return;
        };
        if n_contours > 0 {
            let nc = n_contours as usize;
            let mut end_pts = Vec::with_capacity(nc);
            for i in 0..nc {
                if let Some(ep) = be16(g, 10 + i * 2) {
                    end_pts.push(ep as usize);
                } else {
                    return;
                }
            }
            let Some(&last_pt) = end_pts.last() else {
                return;
            };
            let n_pts = last_pt + 1;
            if n_pts > 4096 {
                return;
            }
            let Some(ins_len) = be16(g, 10 + nc * 2) else {
                return;
            };
            let mut pos = 12 + nc * 2 + (ins_len as usize);
            if pos > g.len() {
                return;
            }

            let mut flags = Vec::with_capacity(n_pts);
            while flags.len() < n_pts && pos < g.len() {
                let fl = g[pos];
                pos += 1;
                flags.push(fl);
                if (fl & 0x08) != 0 && pos < g.len() {
                    let rep = g[pos] as usize;
                    pos += 1;
                    for _ in 0..rep {
                        if flags.len() < n_pts {
                            flags.push(fl);
                        }
                    }
                }
            }
            if flags.len() != n_pts {
                return;
            }

            let mut xs = vec![0i32; n_pts];
            let mut cur_x = 0i32;
            for i in 0..n_pts {
                let fl = flags[i];
                if (fl & 0x02) != 0 {
                    if pos >= g.len() { return; }
                    let d = g[pos] as i32;
                    pos += 1;
                    cur_x += if (fl & 0x10) != 0 { d } else { -d };
                } else if (fl & 0x10) == 0 {
                    let Some(d) = be16i(g, pos) else { return; };
                    pos += 2;
                    cur_x += d as i32;
                }
                xs[i] = cur_x;
            }

            let mut ys = vec![0i32; n_pts];
            let mut cur_y = 0i32;
            for i in 0..n_pts {
                let fl = flags[i];
                if (fl & 0x04) != 0 {
                    if pos >= g.len() { return; }
                    let d = g[pos] as i32;
                    pos += 1;
                    cur_y += if (fl & 0x20) != 0 { d } else { -d };
                } else if (fl & 0x20) == 0 {
                    let Some(d) = be16i(g, pos) else { return; };
                    pos += 2;
                    cur_y += d as i32;
                }
                ys[i] = cur_y;
            }

            let mut start = 0usize;
            for &end in &end_pts {
                if end < start || end >= n_pts {
                    break;
                }
                let mut contour = Vec::with_capacity(end - start + 1);
                for idx in start..=end {
                    let (tx, ty) = xform.apply(xs[idx], ys[idx]);
                    contour.push(OutlinePt {
                        x: tx,
                        y: ty,
                        on_curve: (flags[idx] & 0x01) != 0,
                    });
                }
                if contour.len() >= 2 {
                    out.push(contour);
                }
                start = end + 1;
            }
        } else if n_contours < 0 {
            // Compound glyph with full F2Dot14 2x2 affine + offset transforms
            let mut pos = 10usize;
            for _ in 0..32 {
                let (Some(fl), Some(sub_gid)) = (be16(g, pos), be16(g, pos + 2)) else {
                    break;
                };
                pos += 4;
                let (cdx, cdy) = if (fl & 0x0001) != 0 {
                    let (Some(a), Some(b)) = (be16i(g, pos), be16i(g, pos + 2)) else { break; };
                    pos += 4;
                    if (fl & 0x0002) != 0 { (a as i32, b as i32) } else { (0, 0) }
                } else {
                    if pos + 2 > g.len() { break; }
                    let a = g[pos] as i8 as i32;
                    let b = g[pos + 1] as i8 as i32;
                    pos += 2;
                    if (fl & 0x0002) != 0 { (a, b) } else { (0, 0) }
                };
                let (ma, mb, mc, md) = if (fl & 0x0008) != 0 {
                    let Some(s) = be16i(g, pos) else { break; };
                    pos += 2;
                    let si = s as i32;
                    (si, 0, 0, si)
                } else if (fl & 0x0040) != 0 {
                    let (Some(sx), Some(sy)) = (be16i(g, pos), be16i(g, pos + 2)) else { break; };
                    pos += 4;
                    (sx as i32, 0, 0, sy as i32)
                } else if (fl & 0x0080) != 0 {
                    let (Some(a), Some(b), Some(c), Some(d)) = (
                        be16i(g, pos),
                        be16i(g, pos + 2),
                        be16i(g, pos + 4),
                        be16i(g, pos + 6),
                    ) else {
                        break;
                    };
                    pos += 8;
                    (a as i32, b as i32, c as i32, d as i32)
                } else {
                    (F2DOT14_ONE, 0, 0, F2DOT14_ONE)
                };
                let (eff_dx, eff_dy) = if (fl & 0x0800) != 0 && (fl & 0x1000) == 0 {
                    (
                        div_f2dot14(cdx as i64 * ma as i64 + cdy as i64 * mc as i64),
                        div_f2dot14(cdx as i64 * mb as i64 + cdy as i64 * md as i64),
                    )
                } else {
                    (cdx, cdy)
                };
                let comp = Affine2x3 {
                    a: ma,
                    b: mb,
                    c: mc,
                    d: md,
                    dx: eff_dx,
                    dy: eff_dy,
                };
                let next_xform = Affine2x3::compose(xform, comp);
                self.extract_contours(sub_gid, next_xform, depth + 1, out);
                if (fl & 0x0020) == 0 {
                    break;
                }
            }
        }
    }

    fn rasterize_char(&self, ch: char, px_size: u16) -> Option<RasterGlyph> {
        let px = (px_size as i64).clamp(10, 64);
        let gid = self.glyph_index(ch)?;
        let upem = self.units_per_em as i64;
        let adv = ((self.advance_width(gid) as i64 * px + upem / 2) / upem).max(2) as i32;

        let mut contours = Vec::new();
        self.extract_contours(gid, Affine2x3::identity(), 0, &mut contours);
        if contours.is_empty() {
            return Some(RasterGlyph {
                width: 0,
                height: 0,
                offset_x: 0,
                offset_y: 0,
                advance: adv,
                alpha: Vec::new(),
            });
        }

        let scale_num = px * 4; // 4x supersampling
        let asc = self.ascent as i64;
        let to_sub = |fx: i32, fy: i32| -> (i32, i32) {
            let sx = ((fx as i64) * scale_num) / upem;
            let sy = ((asc - fy as i64) * scale_num) / upem;
            (sx as i32, sy as i32)
        };

        let mut raw_edges: Vec<(i32, i32, i32, i32)> = Vec::new();
        let mut min_sx = i32::MAX;
        let mut max_sx = i32::MIN;
        let mut min_sy = i32::MAX;
        let mut max_sy = i32::MIN;

        let mut push_seg = |x0: i32, y0: i32, x1: i32, y1: i32| {
            min_sx = min_sx.min(x0).min(x1);
            max_sx = max_sx.max(x0).max(x1);
            min_sy = min_sy.min(y0).min(y1);
            max_sy = max_sy.max(y0).max(y1);
            if y0 != y1 {
                raw_edges.push((x0, y0, x1, y1));
            }
        };

        for contour in &contours {
            let m = contour.len();
            // Expand implied on-curve midpoints so every off-curve point has on-curve neighbors
            let mut pts: Vec<OutlinePt> = Vec::with_capacity(m * 2);
            for i in 0..m {
                let a = contour[i];
                let b = contour[(i + 1) % m];
                pts.push(a);
                if !a.on_curve && !b.on_curve {
                    pts.push(OutlinePt {
                        x: (a.x + b.x) / 2,
                        y: (a.y + b.y) / 2,
                        on_curve: true,
                    });
                }
            }
            if pts.is_empty() {
                continue;
            }
            // Rotate so pts[0] is on-curve
            let first_on = pts.iter().position(|p| p.on_curve).unwrap_or(0);
            pts.rotate_left(first_on);

            let n = pts.len();
            let mut i = 0usize;
            while i < n {
                let p0 = pts[i];
                let p1 = pts[(i + 1) % n];
                if p1.on_curve {
                    let (x0, y0) = to_sub(p0.x, p0.y);
                    let (x1, y1) = to_sub(p1.x, p1.y);
                    push_seg(x0, y0, x1, y1);
                    i += 1;
                } else {
                    let p2 = pts[(i + 2) % n];
                    let (ax, ay) = to_sub(p0.x, p0.y);
                    let (bx, by) = to_sub(p1.x, p1.y);
                    let (cx, cy) = to_sub(p2.x, p2.y);
                    let mut px0 = ax;
                    let mut py0 = ay;
                    for step in 1..=SUB_STEPS {
                        let t = step;
                        let u = SUB_STEPS - t;
                        let den = SUB_STEPS * SUB_STEPS;
                        let nx = ((u * u * ax as i64 + 2 * u * t * bx as i64 + t * t * cx as i64) / den) as i32;
                        let ny = ((u * u * ay as i64 + 2 * u * t * by as i64 + t * t * cy as i64) / den) as i32;
                        push_seg(px0, py0, nx, ny);
                        px0 = nx;
                        py0 = ny;
                    }
                    i += 2;
                }
            }
        }

        if raw_edges.is_empty() || min_sx > max_sx || min_sy > max_sy {
            return Some(RasterGlyph {
                width: 0,
                height: 0,
                offset_x: 0,
                offset_y: 0,
                advance: adv,
                alpha: Vec::new(),
            });
        }

        let px_min_x = min_sx.div_euclid(4);
        let px_max_x = max_sx.div_euclid(4) + 1;
        let px_min_y = min_sy.div_euclid(4);
        let px_max_y = max_sy.div_euclid(4) + 1;

        let w = ((px_max_x - px_min_x).max(1) as usize).min(MAX_GLYPH_DIM);
        let h = ((px_max_y - px_min_y).max(1) as usize).min(MAX_GLYPH_DIM);
        let origin_sx = px_min_x * 4;
        let origin_sy = px_min_y * 4;

        let mut edges = Vec::with_capacity(raw_edges.len());
        for (x0, y0, x1, y1) in raw_edges {
            let sx0 = x0 - origin_sx;
            let sy0 = y0 - origin_sy;
            let sx1 = x1 - origin_sx;
            let sy1 = y1 - origin_sy;
            if sy0 < sy1 {
                edges.push(Edge { x0: sx0, y0: sy0, x1: sx1, y1: sy1, dir: 1 });
            } else {
                edges.push(Edge { x0: sx1, y0: sy1, x1: sx0, y1: sy0, dir: -1 });
            }
        }

        let mut alpha = vec![0u8; w * h];
        let mut crossings: Vec<(i32, i32)> = Vec::with_capacity(32);
        let mut row_cov = vec![0u16; w];
        let max_sub_x = (w * 4) as i32;

        for py in 0..h {
            row_cov.fill(0);
            for sub in 0..4i32 {
                let sy2 = (py as i32 * 4 + sub) * 2 + 1; // half-integer scanline avoids vertex double-hit
                crossings.clear();
                for e in &edges {
                    let y0_2 = e.y0 * 2;
                    let y1_2 = e.y1 * 2;
                    if sy2 >= y0_2 && sy2 < y1_2 {
                        let dy = (y1_2 - y0_2) as i64;
                        let num = (e.x1 - e.x0) as i64 * (sy2 - y0_2) as i64;
                        let x_sub = e.x0 + (num / dy) as i32;
                        crossings.push((x_sub, e.dir));
                    }
                }
                crossings.sort_unstable_by_key(|c| c.0);
                let mut winding = 0i32;
                let mut prev_x = 0i32;
                for &(cx, dir) in &crossings {
                    let clamped = cx.clamp(0, max_sub_x);
                    if winding != 0 && clamped > prev_x {
                        for sx in prev_x..clamped {
                            let idx = (sx / 4) as usize;
                            if idx < w {
                                row_cov[idx] += 1;
                            }
                        }
                    }
                    winding += dir;
                    prev_x = clamped;
                }
            }
            for px_i in 0..w {
                let c = row_cov[px_i].min(16);
                alpha[py * w + px_i] = ((c * 255 + 8) / 16) as u8;
            }
        }

        Some(RasterGlyph {
            width: w,
            height: h,
            offset_x: px_min_x,
            offset_y: px_min_y,
            advance: adv,
            alpha,
        })
    }
}

static HAS_PRIMARY_TTF: AtomicBool = AtomicBool::new(false);
static HAS_CJK_TTF: AtomicBool = AtomicBool::new(false);

const PRIMARY_FONT_PATHS: [&str; 2] = ["disk/fonts/system.ttf", "fonts/system.ttf"];
const CJK_FONT_PATHS: [&str; 2] = ["disk/fonts/cjk.ttf", "fonts/cjk.ttf"];

fn install_primary(tables: FontTables, cjk_loaded: Option<FontTables>) -> TtfInfo {
    let info = tables.info(0);
    {
        let mut g = Guard::acquire(&TTF);
        let prev_cjk = g.inner_mut().take().and_then(|e| e.cjk);
        let cjk = cjk_loaded.or(prev_cjk);
        HAS_CJK_TTF.store(cjk.is_some(), Ordering::Release);
        *g.inner_mut() = Some(TtfEngine::new(Some(tables), cjk));
        HAS_PRIMARY_TTF.store(true, Ordering::Release);
    }
    let (w, _h, cov, aa_edges) = render_metrics("WMOS v38", 24).unwrap_or((0, 0, 0, 0));
    let log_path = info.path.trim_start_matches('/');
    serial_println!(
        "[wmos] ttf ok file=/{} glyphs={} upem={} bytes={} px24_w={} cov={} aa_edges={}",
        log_path,
        info.num_glyphs,
        info.units_per_em,
        info.bytes,
        w,
        cov,
        aa_edges
    );
    info
}

fn log_cjk_loaded(ci: &TtfInfo) {
    let log_path = ci.path.trim_start_matches('/');
    serial_println!(
        "[wmos] ttf cjk ok file=/{} glyphs={} upem={} bytes={}",
        log_path,
        ci.num_glyphs,
        ci.units_per_em,
        ci.bytes
    );
}

/// Loads the primary TrueType font from raw `.ttf` bytes (for example, a Limine boot module).
#[allow(dead_code)]
pub fn load_primary_from_bytes(path: &str, data: Vec<u8>) -> Option<TtfInfo> {
    let tables = FontTables::parse(path, data)?;
    Some(install_primary(tables, None))
}

/// Loads `/disk/fonts/system.ttf` first, falling back to RAMFS `/fonts/system.ttf` (populated
/// from the Limine boot module on 0-disk Live ISO boots) without clobbering an already-loaded
/// boot module primary font. Also loads optional `/disk/fonts/cjk.ttf` or `/fonts/cjk.ttf`.
pub fn init_from_disk() -> Option<TtfInfo> {
    let disk_loaded = fs::read(PRIMARY_FONT_PATHS[0])
        .and_then(|bytes| FontTables::parse(PRIMARY_FONT_PATHS[0], bytes));
    let loaded = if disk_loaded.is_some() {
        disk_loaded
    } else if info().is_some() {
        None
    } else {
        fs::read(PRIMARY_FONT_PATHS[1])
            .and_then(|bytes| FontTables::parse(PRIMARY_FONT_PATHS[1], bytes))
    };

    let mut cjk_loaded = None;
    for &p in &CJK_FONT_PATHS {
        if let Some(bytes) = fs::read(p) {
            if let Some(tables) = FontTables::parse(p, bytes) {
                cjk_loaded = Some(tables);
                break;
            }
        }
    }
    let cjk_meta = cjk_loaded.as_ref().map(|t| t.info(0));

    if let Some(tables) = loaded {
        let info = install_primary(tables, cjk_loaded);
        if let Some(ci) = cjk_meta {
            log_cjk_loaded(&ci);
        }
        return Some(info);
    }

    if let Some(cjk_tables) = cjk_loaded {
        let mut g = Guard::acquire(&TTF);
        let eng = g
            .inner_mut()
            .get_or_insert_with(|| TtfEngine::new(None, None));
        eng.cjk = Some(cjk_tables);
        HAS_CJK_TTF.store(true, Ordering::Release);
        eng.cache
            .retain(|k, cg| k.codepoint < 0x2E80 && !cg.from_cjk);
        if let Some(ci) = cjk_meta {
            log_cjk_loaded(&ci);
        }
    }
    info()
}

/// Loads a secondary CJK TrueType font from raw `.ttf` bytes into the fallback CJK slot.
#[allow(dead_code)]
pub fn load_cjk_from_bytes(path: &str, data: Vec<u8>) -> Result<TtfInfo, &'static str> {
    let tables = FontTables::parse(path, data).ok_or("Invalid CJK TrueType font")?;
    let info = tables.info(0);
    {
        let mut g = Guard::acquire(&TTF);
        let eng = g
            .inner_mut()
            .get_or_insert_with(|| TtfEngine::new(None, None));
        eng.cjk = Some(tables);
        HAS_CJK_TTF.store(true, Ordering::Release);
        eng.cache
            .retain(|k, cg| k.codepoint < 0x2E80 && !cg.from_cjk);
    }
    Ok(info)
}

pub fn info() -> Option<TtfInfo> {
    let mut g = Guard::acquire(&TTF);
    let eng = g.inner_mut().as_ref()?;
    let primary = eng.font.as_ref()?;
    let primary_cached = eng.cache.count_where(|cg| !cg.from_cjk);
    Some(primary.info(primary_cached))
}

#[allow(dead_code)]
pub fn cjk_info() -> Option<TtfInfo> {
    let mut g = Guard::acquire(&TTF);
    let eng = g.inner_mut().as_ref()?;
    let cjk = eng.cjk.as_ref()?;
    let cjk_cached = eng.cache.count_where(|cg| cg.from_cjk);
    Some(cjk.info(cjk_cached))
}

/// Returns telemetry stats `(len, capacity, hits, misses, evictions)` for the global `GlyphLruCache`.
#[allow(dead_code)]
pub fn glyph_cache_stats() -> GlyphCacheStats {
    let mut g = Guard::acquire(&TTF);
    if let Some(eng) = g.inner_mut().as_ref() {
        eng.cache.stats()
    } else {
        GlyphCacheStats {
            len: 0,
            capacity: GLYPH_LRU_CAPACITY,
            hits: 0,
            misses: 0,
            evictions: 0,
        }
    }
}

fn rasterize_gb2312_pack_glyph(ch: char, px_size: u16) -> Option<(RasterGlyph, bool)> {
    let target = cjk_scaled_size(px_size);
    let alpha = crate::gfx::font_cjk::gb2312_lookup_scaled(ch, target)?;
    let adv = cjk_scaled_advance(px_size);
    let offset_y = ((px_size as i32) - (target as i32)) / 2;
    Some((
        RasterGlyph {
            width: target,
            height: target,
            offset_x: 0,
            offset_y,
            advance: adv,
            alpha,
        },
        true,
    ))
}

#[allow(dead_code)]
pub fn has_cjk_ttf() -> bool {
    HAS_CJK_TTF.load(Ordering::Acquire)
}

#[inline]
fn has_any_ttf_fast() -> bool {
    HAS_PRIMARY_TTF.load(Ordering::Relaxed) || HAS_CJK_TTF.load(Ordering::Relaxed)
}

pub fn get_glyph(ch: char, px_size: u16) -> Option<RasterGlyph> {
    let mut g = Guard::acquire(&TTF);
    let eng = g.inner_mut().as_mut()?;
    eng.get_glyph_with_source(ch, px_size).map(|(glyph, _)| glyph)
}

/// Computes `(total_width, px_height, lit_pixels, anti_aliased_edge_pixels)` for vector text at `px_size`.
pub fn render_metrics(text: &str, px_size: u16) -> Option<(usize, usize, usize, usize)> {
    let (w, h, lit, aa, _) = render_cjk_metrics(text, px_size)?;
    Some((w, h, lit, aa))
}

/// Computes `(width, height, lit_pixels, aa_pixels, used_cjk_ttf)` for mixed Latin/CJK vector text.
#[allow(dead_code)]
pub fn render_cjk_metrics(text: &str, px: u16) -> Option<(usize, usize, usize, usize, bool)> {
    let mut g = Guard::acquire(&TTF);
    let eng = g.inner_mut().as_mut()?;
    eng.render_cjk_metrics_inner(text, px)
}

/// Draws anti-aliased TrueType vector text onto `fb` at `(x, y)` with `px_size`, returning advance width.
#[inline]
fn cjk_scaled_size(px_size: u16) -> usize {
    let px = px_size as usize;
    if px >= 16 {
        px.saturating_sub(1).clamp(15, 64)
    } else {
        12
    }
}

#[inline]
fn cjk_scaled_advance(px_size: u16) -> i32 {
    if px_size >= 16 {
        (cjk_scaled_size(px_size) + 1) as i32
    } else {
        13
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_cjk_12x12_aa(
    fb: &mut Framebuffer,
    x: i32,
    y: usize,
    bits: &[u16; 12],
    px_size: u16,
    color: Color,
    shadow_alpha: Option<u8>,
    limit_x: i32,
) -> i32 {
    let target = cjk_scaled_size(px_size);
    let adv = cjk_scaled_advance(px_size);
    if x + adv > limit_x {
        return 0;
    }
    let fb_w = fb.width() as i32;
    let fb_h = fb.height() as i32;
    let gy0 = y.saturating_add((px_size as usize).saturating_sub(target) / 2) as i32;
    let shadow = Color::rgb(0, 0, 0);
    let fg_raw = color.pack(&fb.info());

    if target == 12 {
        for (row, &row_bits) in bits.iter().enumerate() {
            let dy = gy0 + row as i32;
            if dy < 0 || dy >= fb_h {
                continue;
            }
            for col in 0..12usize {
                if (row_bits & (0x8000 >> col)) == 0 {
                    continue;
                }
                let dx = x + col as i32;
                if let Some(sa) = shadow_alpha {
                    if sa > 0 && dx >= 0 && dx < fb_w && dy + 1 >= 0 && dy + 1 < fb_h {
                        fb.blend_pixel(dx as usize, (dy + 1) as usize, shadow, sa);
                    }
                }
                if dx >= 0 && dx < fb_w && dx < limit_x {
                    fb.put_pixel_raw(dx as usize, dy as usize, fg_raw);
                }
            }
        }
        return adv;
    }

    // Pure-integer division-free Q16 bilinear upscaling of 12x12 CJK glyph with crisp AA contrast curve.
    let denom = (target - 1).max(1) as u32;
    let step_q16 = (11u32 << 16) / denom;
    let mut v_q16 = 0u32;
    for oy in 0..target {
        let dy = gy0 + oy as i32;
        if dy >= 0 && dy < fb_h {
            let sy0 = ((v_q16 >> 16) as usize).min(11);
            let sy1 = (sy0 + 1).min(11);
            let fy = (v_q16 >> 8) & 0xFF;
            let ify = 256 - fy;
            let row0 = bits[sy0];
            let row1 = bits[sy1];
            let mut u_q16 = 0u32;
            for ox in 0..target {
                let dx = x + ox as i32;
                if dx >= 0 && dx < fb_w && dx < limit_x {
                    let sx0 = ((u_q16 >> 16) as usize).min(11);
                    let sx1 = (sx0 + 1).min(11);
                    let fx = (u_q16 >> 8) & 0xFF;
                    let ifx = 256 - fx;

                    let p00 = if (row0 & (0x8000 >> sx0)) != 0 { 255u32 } else { 0u32 };
                    let p10 = if (row0 & (0x8000 >> sx1)) != 0 { 255u32 } else { 0u32 };
                    let p01 = if (row1 & (0x8000 >> sx0)) != 0 { 255u32 } else { 0u32 };
                    let p11 = if (row1 & (0x8000 >> sx1)) != 0 { 255u32 } else { 0u32 };
                    let top = (p00 * ifx + p10 * fx) >> 8;
                    let bot = (p01 * ifx + p11 * fx) >> 8;
                    let raw = (top * ify + bot * fy) >> 8;
                    let a: u8 = if raw <= 44 {
                        0
                    } else if raw >= 192 {
                        255
                    } else {
                        (((raw - 44) * 441) >> 8).min(255) as u8
                    };
                    if a > 0 {
                        if let Some(sa) = shadow_alpha {
                            let s1 = (((a as u16) * (sa as u16) + 127) / 255) as u8;
                            if s1 > 0 && dy + 1 >= 0 && dy + 1 < fb_h {
                                fb.blend_pixel(dx as usize, (dy + 1) as usize, shadow, s1);
                            }
                        }
                        if a == 255 {
                            fb.put_pixel_raw(dx as usize, dy as usize, fg_raw);
                        } else {
                            fb.blend_pixel(dx as usize, dy as usize, color, a);
                        }
                    }
                }
                u_q16 += step_q16;
            }
        }
        v_q16 += step_q16;
    }
    adv
}

#[inline]
pub fn is_supported_emoji(ch: char) -> bool {
    crate::gfx::richtext::is_supported_emoji(ch)
}

/// Draws a multi-color shaded Unicode emoji mini-icon at `(x, y)` sized to `px_size`.
#[inline]
pub fn draw_color_emoji(fb: &mut Framebuffer, x: usize, y: usize, px_size: u16, ch: char) -> bool {
    crate::gfx::richtext::draw_color_emoji(fb, x, y, px_size.clamp(10, 64) as usize, ch)
}

#[inline]
fn is_emoji_variation_selector(ch: char) -> bool {
    matches!(ch, '\u{FE0E}' | '\u{FE0F}')
}

#[inline]
fn text_contains_emoji(text: &str) -> bool {
    text.chars()
        .any(|ch| is_supported_emoji(ch) || is_emoji_variation_selector(ch))
}

#[inline]
fn boosted_alpha(a: u8, boost_q8: u16) -> u8 {
    (((a as u32) * (boost_q8 as u32) + 128) >> 8).min(255) as u8
}

pub fn draw_str(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    px_size: u16,
    color: Color,
    max_w: usize,
) -> usize {
    if !has_any_ttf_fast() {
        if !text_contains_emoji(text) {
            fb.draw_str_clipped(x, y, max_w, text, color, None);
            return crate::gfx::font::text_width(text).min(max_w);
        }
        let mut pen_x = x;
        let limit_x = x.saturating_add(max_w);
        let esz = px_size.clamp(10, 64) as usize;
        for ch in text.chars() {
            if pen_x >= limit_x {
                break;
            }
            if is_emoji_variation_selector(ch) {
                continue;
            }
            if is_supported_emoji(ch) {
                if pen_x.saturating_add(esz) > limit_x {
                    break;
                }
                let _ = draw_color_emoji(fb, pen_x, y, esz as u16, ch);
                pen_x = pen_x.saturating_add(esz + 1);
                continue;
            }
            let s = alloc::format!("{}", ch);
            let rem = limit_x.saturating_sub(pen_x);
            let w = crate::gfx::font::text_width(&s);
            if w > rem {
                break;
            }
            fb.draw_str_clipped(pen_x, y, rem, &s, color, None);
            pen_x = pen_x.saturating_add(w);
        }
        return pen_x.saturating_sub(x);
    }
    let cjk_ttf = HAS_CJK_TTF.load(Ordering::Relaxed);
    let mut pen_x = x as i32;
    let limit_x = (x + max_w) as i32;
    let fb_w = fb.width() as i32;
    let fb_h = fb.height() as i32;

    for ch in text.chars() {
        if pen_x >= limit_x {
            break;
        }
        if is_emoji_variation_selector(ch) {
            continue;
        }
        if is_supported_emoji(ch) {
            let esz = px_size.clamp(10, 64) as i32;
            if pen_x + esz > limit_x {
                break;
            }
            let _ = draw_color_emoji(fb, pen_x.max(0) as usize, y, esz as u16, ch);
            pen_x += esz + 1;
            continue;
        }
        // Lock-free CJK fast path when no CJK TrueType font or GB2312 pack is installed
        if !cjk_ttf && !crate::gfx::font_cjk::has_gb2312_pack() && (ch as u32) >= 0x2E80 {
            if let Some(cjk_bits) = crate::gfx::font_cjk::glyph_12x12(ch) {
                let adv = draw_cjk_12x12_aa(fb, pen_x, y, cjk_bits, px_size, color, None, limit_x);
                if adv == 0 {
                    break;
                }
                pen_x += adv;
                continue;
            }
        }
        if let Some(g) = get_glyph(ch, px_size) {
            if pen_x + g.advance > limit_x {
                break;
            }
            let gx0 = pen_x + g.offset_x;
            let gy0 = (y as i32) + g.offset_y;
            for row in 0..g.height {
                let dy = gy0 + row as i32;
                if dy < 0 || dy >= fb_h {
                    continue;
                }
                for col in 0..g.width {
                    let a = g.alpha[row * g.width + col];
                    if a == 0 {
                        continue;
                    }
                    let dx = gx0 + col as i32;
                    if dx >= 0 && dx < fb_w && dx < limit_x {
                        fb.blend_pixel(dx as usize, dy as usize, color, a);
                    }
                }
            }
            pen_x += g.advance;
            continue;
        }
        if let Some(cjk_bits) = crate::gfx::font_cjk::glyph_12x12(ch) {
            let adv = draw_cjk_12x12_aa(fb, pen_x, y, cjk_bits, px_size, color, None, limit_x);
            if adv == 0 {
                break;
            }
            pen_x += adv;
            continue;
        }
        // Fallback to bitmap font for missing glyphs with vertical baseline alignment
        let s = alloc::format!("{}", ch);
        let rem = (limit_x - pen_x).max(0) as usize;
        if rem < 8 {
            break;
        }
        let bm_y = if (ch as u32) > 0x7E {
            y.saturating_add((px_size as usize).saturating_sub(12) / 2)
        } else {
            y.saturating_add((px_size as usize).saturating_sub(8) / 2)
        };
        fb.draw_str_clipped(pen_x as usize, bm_y, rem, &s, color, None);
        pen_x += crate::gfx::font::text_width(&s) as i32;
    }
    (pen_x - x as i32).max(0) as usize
}

/// Draws text with synthetic CoreText-style stem weight (`Regular`, `Medium`, `Semibold`, `Bold`)
/// and full-color Unicode emoji interception.
#[allow(clippy::too_many_arguments)]
pub fn draw_str_weighted(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    px_size: u16,
    weight: crate::gfx::richtext::FontWeight,
    color: Color,
    max_w: usize,
) -> usize {
    use crate::gfx::richtext::FontWeight;
    if weight == FontWeight::Regular {
        return draw_str(fb, x, y, text, px_size, color, max_w);
    }
    let dilation = weight.stem_dilation_px() as usize;
    let boost = weight.alpha_boost_q8();
    if !has_any_ttf_fast() {
        let drawn = draw_str(fb, x, y, text, px_size, color, max_w);
        if dilation > 0 && max_w > 1 && !text_contains_emoji(text) {
            let _ = draw_str(fb, x.saturating_add(1), y, text, px_size, color, max_w.saturating_sub(1));
            return drawn.saturating_add(1).min(max_w);
        }
        return drawn;
    }

    let cjk_ttf = HAS_CJK_TTF.load(Ordering::Relaxed);
    let mut pen_x = x as i32;
    let limit_x = (x + max_w) as i32;
    let fb_w = fb.width() as i32;
    let fb_h = fb.height() as i32;
    let extra_adv = if weight == FontWeight::Bold { 1 } else { 0 };

    for ch in text.chars() {
        if pen_x >= limit_x {
            break;
        }
        if is_emoji_variation_selector(ch) {
            continue;
        }
        if is_supported_emoji(ch) {
            let esz = px_size.clamp(10, 64) as i32;
            if pen_x + esz > limit_x {
                break;
            }
            let _ = draw_color_emoji(fb, pen_x.max(0) as usize, y, esz as u16, ch);
            pen_x += esz + 1;
            continue;
        }
        if !cjk_ttf && !crate::gfx::font_cjk::has_gb2312_pack() && (ch as u32) >= 0x2E80 {
            if let Some(cjk_bits) = crate::gfx::font_cjk::glyph_12x12(ch) {
                let adv = draw_cjk_12x12_aa(fb, pen_x, y, cjk_bits, px_size, color, None, limit_x);
                if dilation > 0 && pen_x + 1 < limit_x {
                    let _ = draw_cjk_12x12_aa(fb, pen_x + 1, y, cjk_bits, px_size, color, None, limit_x);
                }
                if adv == 0 {
                    break;
                }
                pen_x += adv + extra_adv;
                continue;
            }
        }
        if let Some(g) = get_glyph(ch, px_size) {
            if pen_x + g.advance + extra_adv > limit_x {
                break;
            }
            let gx0 = pen_x + g.offset_x;
            let gy0 = (y as i32) + g.offset_y;
            for row in 0..g.height {
                let dy = gy0 + row as i32;
                if dy < 0 || dy >= fb_h {
                    continue;
                }
                for col in 0..g.width {
                    let raw_a = g.alpha[row * g.width + col];
                    if raw_a == 0 {
                        continue;
                    }
                    let a = boosted_alpha(raw_a, boost);
                    let dx = gx0 + col as i32;
                    if dx >= 0 && dx < fb_w && dx < limit_x {
                        fb.blend_pixel(dx as usize, dy as usize, color, a);
                    }
                    if dilation > 0 {
                        let dx2 = dx + 1;
                        let sa = if weight == FontWeight::Bold {
                            (a as u16 * 192 >> 8) as u8
                        } else {
                            (a as u16 * 116 >> 8) as u8
                        };
                        if sa > 0 && dx2 >= 0 && dx2 < fb_w && dx2 < limit_x {
                            fb.blend_pixel(dx2 as usize, dy as usize, color, sa);
                        }
                    }
                }
            }
            pen_x += g.advance + extra_adv;
            continue;
        }
        let s = alloc::format!("{}", ch);
        let rem = (limit_x - pen_x).max(0) as usize;
        if rem < 8 {
            break;
        }
        fb.draw_str_clipped(pen_x as usize, y, rem, &s, color, None);
        if dilation > 0 && rem > 9 {
            fb.draw_str_clipped((pen_x + 1) as usize, y, rem - 1, &s, color, None);
        }
        pen_x += crate::gfx::font::text_width(&s) as i32 + extra_adv;
    }
    (pen_x - x as i32).max(0) as usize
}

/// Measures rendered pixel width of `text` at `px_size` and `weight`.
#[allow(dead_code)]
pub fn text_width_weighted_px(
    text: &str,
    px_size: u16,
    weight: crate::gfx::richtext::FontWeight,
) -> usize {
    let base = text_width_px(text, px_size);
    if weight == crate::gfx::richtext::FontWeight::Bold {
        let extra = text
            .chars()
            .filter(|&c| !is_emoji_variation_selector(c) && !is_supported_emoji(c))
            .count();
        base.saturating_add(extra)
    } else {
        base
    }
}

/// Measures the rendered pixel width of `text` at `px_size` using TrueType metrics (with bitmap fallback).
pub fn text_width_px(text: &str, px_size: u16) -> usize {
    let esz = px_size.clamp(10, 64) as usize;
    if !has_any_ttf_fast() {
        if !text_contains_emoji(text) {
            return crate::gfx::font::text_width(text);
        }
        let mut w = 0usize;
        for ch in text.chars() {
            if is_emoji_variation_selector(ch) {
                continue;
            }
            if is_supported_emoji(ch) {
                w = w.saturating_add(esz + 1);
            } else {
                w = w.saturating_add(crate::gfx::font::char_width(ch));
            }
        }
        return w;
    }
    let cjk_ttf = HAS_CJK_TTF.load(Ordering::Relaxed);
    let mut w = 0i32;
    for ch in text.chars() {
        if is_emoji_variation_selector(ch) {
            continue;
        }
        if is_supported_emoji(ch) {
            w += (esz as i32) + 1;
        } else if !cjk_ttf && (ch as u32) >= 0x2E80 {
            w += cjk_scaled_advance(px_size);
        } else if let Some(g) = get_glyph(ch, px_size) {
            w += g.advance;
        } else if (ch as u32) > 0x7E {
            w += cjk_scaled_advance(px_size);
        } else {
            w += crate::gfx::font::char_width(ch) as i32;
        }
    }
    w.max(0) as usize
}

/// Draws anti-aliased TrueType text with a soft translucent drop shadow for crisp legibility over glass/wallpapers.
#[allow(clippy::too_many_arguments)]
pub fn draw_str_shadowed(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    px_size: u16,
    color: Color,
    shadow_alpha: u8,
    max_w: usize,
) -> usize {
    if !has_any_ttf_fast() {
        if !text_contains_emoji(text) {
            fb.draw_str_shadowed_soft(x, y, max_w, text, color);
            return crate::gfx::font::text_width(text).min(max_w);
        }
        let mut pen_x = x;
        let limit_x = x.saturating_add(max_w);
        let esz = px_size.clamp(10, 64) as usize;
        for ch in text.chars() {
            if pen_x >= limit_x {
                break;
            }
            if is_emoji_variation_selector(ch) {
                continue;
            }
            if is_supported_emoji(ch) {
                if pen_x.saturating_add(esz) > limit_x {
                    break;
                }
                let _ = draw_color_emoji(fb, pen_x, y, esz as u16, ch);
                pen_x = pen_x.saturating_add(esz + 1);
                continue;
            }
            let s = alloc::format!("{}", ch);
            let rem = limit_x.saturating_sub(pen_x);
            let w = crate::gfx::font::text_width(&s);
            if w > rem {
                break;
            }
            fb.draw_str_shadowed_soft(pen_x, y, rem, &s, color);
            pen_x = pen_x.saturating_add(w);
        }
        return pen_x.saturating_sub(x);
    }
    let cjk_ttf = HAS_CJK_TTF.load(Ordering::Relaxed);
    let shadow = Color::rgb(0, 0, 0);
    let sa = shadow_alpha.min(200);
    let sa_soft = ((sa as u16) * 45 / 100) as u8;
    let mut pen_x = x as i32;
    let limit_x = (x + max_w) as i32;
    let fb_w = fb.width() as i32;
    let fb_h = fb.height() as i32;

    for ch in text.chars() {
        if pen_x >= limit_x {
            break;
        }
        if is_emoji_variation_selector(ch) {
            continue;
        }
        if is_supported_emoji(ch) {
            let esz = px_size.clamp(10, 64) as i32;
            if pen_x + esz > limit_x {
                break;
            }
            let _ = draw_color_emoji(fb, pen_x.max(0) as usize, y, esz as u16, ch);
            pen_x += esz + 1;
            continue;
        }
        if !cjk_ttf && !crate::gfx::font_cjk::has_gb2312_pack() && (ch as u32) >= 0x2E80 {
            if let Some(cjk_bits) = crate::gfx::font_cjk::glyph_12x12(ch) {
                let adv = draw_cjk_12x12_aa(fb, pen_x, y, cjk_bits, px_size, color, Some(sa), limit_x);
                if adv == 0 {
                    break;
                }
                pen_x += adv;
                continue;
            }
        }
        if let Some(g) = get_glyph(ch, px_size) {
            if pen_x + g.advance > limit_x {
                break;
            }
            let gx0 = pen_x + g.offset_x;
            let gy0 = (y as i32) + g.offset_y;
            for row in 0..g.height {
                let dy = gy0 + row as i32;
                for col in 0..g.width {
                    let a = g.alpha[row * g.width + col];
                    if a == 0 {
                        continue;
                    }
                    let dx = gx0 + col as i32;
                    let s1 = (((a as u16) * (sa as u16) + 127) / 255) as u8;
                    if s1 > 0 && dx >= 0 && dx < fb_w && dy + 1 >= 0 && dy + 1 < fb_h {
                        fb.blend_pixel(dx as usize, (dy + 1) as usize, shadow, s1);
                    }
                    let s2 = (((a as u16) * (sa_soft as u16) + 127) / 255) as u8;
                    if s2 > 0 && dx + 1 >= 0 && dx + 1 < fb_w && dy + 1 >= 0 && dy + 1 < fb_h {
                        fb.blend_pixel((dx + 1) as usize, (dy + 1) as usize, shadow, s2);
                    }
                    if dy >= 0 && dy < fb_h && dx >= 0 && dx < fb_w && dx < limit_x {
                        fb.blend_pixel(dx as usize, dy as usize, color, a);
                    }
                }
            }
            pen_x += g.advance;
            continue;
        }
        if let Some(cjk_bits) = crate::gfx::font_cjk::glyph_12x12(ch) {
            let adv = draw_cjk_12x12_aa(fb, pen_x, y, cjk_bits, px_size, color, Some(sa), limit_x);
            if adv == 0 {
                break;
            }
            pen_x += adv;
            continue;
        }
        let s = alloc::format!("{}", ch);
        let rem = (limit_x - pen_x).max(0) as usize;
        if rem < 8 {
            break;
        }
        let bm_y = if (ch as u32) > 0x7E {
            y.saturating_add((px_size as usize).saturating_sub(12) / 2)
        } else {
            y.saturating_add((px_size as usize).saturating_sub(8) / 2)
        };
        fb.draw_str_shadowed_soft(pen_x as usize, bm_y, rem, &s, color);
        pen_x += crate::gfx::font::text_width(&s) as i32;
    }
    (pen_x - x as i32).max(0) as usize
}

#[allow(dead_code)]
fn push_be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

#[allow(dead_code)]
fn push_be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

#[allow(dead_code)]
fn encode_simple_glyph(pts: &[(i16, i16, bool)]) -> Vec<u8> {
    let mut min_x = i16::MAX;
    let mut min_y = i16::MAX;
    let mut max_x = i16::MIN;
    let mut max_y = i16::MIN;
    for &(x, y, _) in pts {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    let mut g = Vec::new();
    push_be16(&mut g, 1u16); // numberOfContours = 1
    push_be16(&mut g, min_x as u16);
    push_be16(&mut g, min_y as u16);
    push_be16(&mut g, max_x as u16);
    push_be16(&mut g, max_y as u16);
    push_be16(&mut g, (pts.len() - 1) as u16); // endPtsOfContours[0]
    push_be16(&mut g, 0u16); // instructionLength
    for &(_, _, on_curve) in pts {
        g.push(if on_curve { 0x01 } else { 0x00 });
    }
    let mut prev_x = 0i16;
    for &(x, _, _) in pts {
        push_be16(&mut g, x.wrapping_sub(prev_x) as u16);
        prev_x = x;
    }
    let mut prev_y = 0i16;
    for &(_, y, _) in pts {
        push_be16(&mut g, y.wrapping_sub(prev_y) as u16);
        prev_y = y;
    }
    while g.len() % 4 != 0 {
        g.push(0);
    }
    g
}

#[allow(dead_code)]
fn assemble_sfnt(tables: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let num_tables = tables.len() as u16;
    let header_len = 12 + tables.len() * 16;
    let mut out = Vec::with_capacity(header_len + 512);
    push_be32(&mut out, 0x0001_0000);
    push_be16(&mut out, num_tables);
    push_be16(&mut out, 64); // searchRange
    push_be16(&mut out, 2); // entrySelector
    push_be16(&mut out, 48); // rangeShift

    let mut cur_off = header_len;
    for (tag, data) in tables {
        out.extend_from_slice(tag);
        push_be32(&mut out, 0); // checksum
        push_be32(&mut out, cur_off as u32);
        push_be32(&mut out, data.len() as u32);
        cur_off += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(data);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    out
}

#[allow(dead_code)]
fn build_selftest_ttf_common(
    num_glyphs: u16,
    advance: u16,
    cmap: Vec<u8>,
    glyphs: &[Vec<u8>],
) -> Vec<u8> {
    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm = 1000
    head[50..52].copy_from_slice(&1i16.to_be_bytes()); // indexToLocFormat = long (32-bit)

    let mut maxp = Vec::with_capacity(6);
    push_be32(&mut maxp, 0x0001_0000);
    push_be16(&mut maxp, num_glyphs);

    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&850i16.to_be_bytes()); // ascent
    hhea[6..8].copy_from_slice(&(-150i16).to_be_bytes()); // descent
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes()); // numberOfHMetrics

    let mut hmtx = Vec::with_capacity(num_glyphs as usize * 4);
    for _ in 0..num_glyphs {
        push_be16(&mut hmtx, advance);
        push_be16(&mut hmtx, 0);
    }

    let mut loca = Vec::with_capacity((num_glyphs as usize + 1) * 4);
    let mut glyf = Vec::new();
    for g in glyphs {
        push_be32(&mut loca, glyf.len() as u32);
        glyf.extend_from_slice(g);
    }
    push_be32(&mut loca, glyf.len() as u32);

    assemble_sfnt(&[
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
    ])
}

#[allow(dead_code)]
fn build_selftest_latin_ttf() -> Vec<u8> {
    // cmap Format 4 mapping only 'A' (0x0041) -> gid 1
    let mut cmap = Vec::with_capacity(44);
    push_be16(&mut cmap, 0); // version
    push_be16(&mut cmap, 1); // numTables
    push_be16(&mut cmap, 3); // platformID = Windows
    push_be16(&mut cmap, 1); // encodingID = Unicode BMP
    push_be32(&mut cmap, 12); // subtable offset
    push_be16(&mut cmap, 4); // format = 4
    push_be16(&mut cmap, 32); // length
    push_be16(&mut cmap, 0); // language
    push_be16(&mut cmap, 4); // segCountX2 = 2 * 2
    push_be16(&mut cmap, 4); // searchRange
    push_be16(&mut cmap, 1); // entrySelector
    push_be16(&mut cmap, 0); // rangeShift
    push_be16(&mut cmap, 0x0041); // endCode[0]
    push_be16(&mut cmap, 0xFFFF); // endCode[1]
    push_be16(&mut cmap, 0); // reservedPad
    push_be16(&mut cmap, 0x0041); // startCode[0]
    push_be16(&mut cmap, 0xFFFF); // startCode[1]
    push_be16(&mut cmap, (-0x0040i16) as u16); // idDelta[0]: 0x41 - 0x40 = 1
    push_be16(&mut cmap, 1); // idDelta[1]: 0xFFFF + 1 = 0
    push_be16(&mut cmap, 0); // idRangeOffset[0]
    push_be16(&mut cmap, 0); // idRangeOffset[1]

    let notdef = Vec::new();
    let glyph_a = encode_simple_glyph(&[
        (100, 0, true),
        (500, 0, true),
        (300, 750, true),
    ]);
    build_selftest_ttf_common(2, 600, cmap, &[notdef, glyph_a])
}

#[allow(dead_code)]
fn build_selftest_cjk_ttf() -> Vec<u8> {
    // cmap Format 12 mapping:
    //   U+4E2D ('中') -> gid 1 (simple square)
    //   U+56FD ('国') -> gid 2 (composite: 0.5x scale + offset AND 2x2 shear + offset)
    //   U+20000 (CJK Ext-B non-BMP) -> gid 3 (quadratic Bezier curved glyph)
    let mut cmap = Vec::with_capacity(64);
    push_be16(&mut cmap, 0); // version
    push_be16(&mut cmap, 1); // numTables
    push_be16(&mut cmap, 3); // platformID = Windows
    push_be16(&mut cmap, 10); // encodingID = Unicode full repertoire
    push_be32(&mut cmap, 12); // subtable offset
    push_be16(&mut cmap, 12); // format = 12
    push_be16(&mut cmap, 0); // reserved
    push_be32(&mut cmap, 52); // length = 16 + 3 * 12
    push_be32(&mut cmap, 0); // language
    push_be32(&mut cmap, 3); // numGroups
    // Group 0: '中' (0x4E2D) -> gid 1
    push_be32(&mut cmap, 0x4E2D);
    push_be32(&mut cmap, 0x4E2D);
    push_be32(&mut cmap, 1);
    // Group 1: '国' (0x56FD) -> gid 2
    push_be32(&mut cmap, 0x56FD);
    push_be32(&mut cmap, 0x56FD);
    push_be32(&mut cmap, 2);
    // Group 2: U+20000 (non-BMP) -> gid 3
    push_be32(&mut cmap, 0x20000);
    push_be32(&mut cmap, 0x20000);
    push_be32(&mut cmap, 3);

    let notdef = Vec::new();
    let gid1_square = encode_simple_glyph(&[
        (0, 0, true),
        (800, 0, true),
        (800, 800, true),
        (0, 800, true),
    ]);

    // Composite glyph gid 2 referencing gid 1 with scale+offset and 2x2 shear+offset
    let mut gid2_comp = Vec::new();
    push_be16(&mut gid2_comp, (-1i16) as u16); // numberOfContours = -1 (composite)
    push_be16(&mut gid2_comp, 0); // xMin
    push_be16(&mut gid2_comp, 0); // yMin
    push_be16(&mut gid2_comp, 1000); // xMax
    push_be16(&mut gid2_comp, 800); // yMax
    // Component 1: WE_HAVE_A_SCALE (0.5x) + offset (50, 50) + MORE_COMPONENTS
    push_be16(&mut gid2_comp, 0x0001 | 0x0002 | 0x0008 | 0x0020);
    push_be16(&mut gid2_comp, 1); // sub_gid = 1
    push_be16(&mut gid2_comp, 50i16 as u16); // dx = 50
    push_be16(&mut gid2_comp, 50i16 as u16); // dy = 50
    push_be16(&mut gid2_comp, 8192i16 as u16); // scale = 0.5
    // Component 2: WE_HAVE_A_TWO_BY_TWO [0.5, 0, 0.25, 0.5] + offset (300, 100)
    push_be16(&mut gid2_comp, 0x0001 | 0x0002 | 0x0080);
    push_be16(&mut gid2_comp, 1); // sub_gid = 1
    push_be16(&mut gid2_comp, 300i16 as u16); // dx = 300
    push_be16(&mut gid2_comp, 100i16 as u16); // dy = 100
    push_be16(&mut gid2_comp, 8192i16 as u16); // xscale = 0.5
    push_be16(&mut gid2_comp, 0i16 as u16); // scale01 = 0.0
    push_be16(&mut gid2_comp, 4096i16 as u16); // scale10 = 0.25
    push_be16(&mut gid2_comp, 8192i16 as u16); // yscale = 0.5
    while gid2_comp.len() % 4 != 0 {
        gid2_comp.push(0);
    }

    // gid 3: non-BMP CJK glyph with curved quadratic Bezier contour
    let gid3_curve = encode_simple_glyph(&[
        (100, 100, true),
        (900, 100, true),
        (900, 750, false),
        (500, 800, true),
        (100, 750, false),
    ]);

    build_selftest_ttf_common(4, 1000, cmap, &[notdef, gid1_square, gid2_comp, gid3_curve])
}

/// Self-test verifying `cmap` Format 12 non-BMP/BMP parsing, composite glyph F2Dot14 affine+offset
/// transforms, and automatic Latin->CJK fallback routing without mutating live global font state.
#[allow(dead_code)]
pub fn ttf_cjk_selftest() -> bool {
    let Some(latin_font) = FontTables::parse("selftest/latin.ttf", build_selftest_latin_ttf()) else {
        return false;
    };
    let Some(cjk_font) = FontTables::parse("selftest/cjk.ttf", build_selftest_cjk_ttf()) else {
        return false;
    };

    // 1. Verify cmap Format 4 (Latin) vs Format 12 (BMP + non-BMP CJK)
    if latin_font.glyph_index('A') != Some(1) || latin_font.glyph_index('中').is_some() {
        return false;
    }
    if cjk_font.glyph_index('中') != Some(1)
        || cjk_font.glyph_index('国') != Some(2)
        || cjk_font.glyph_index('\u{20000}') != Some(3)
        || cjk_font.glyph_index('A').is_some()
    {
        return false;
    }

    // 2. Verify composite glyph affine + offset transforms numerically
    let mut comp_contours = Vec::new();
    cjk_font.extract_contours(2, Affine2x3::identity(), 0, &mut comp_contours);
    if comp_contours.len() != 2 || comp_contours[0].len() != 4 || comp_contours[1].len() != 4 {
        return false;
    }
    // Component 1: 0.5x scale + (50, 50) transforms (0,0)->(50,50) and (800,800)->(450,450)
    if comp_contours[0][0].x != 50
        || comp_contours[0][0].y != 50
        || comp_contours[0][2].x != 450
        || comp_contours[0][2].y != 450
    {
        return false;
    }
    // Component 2: [0.5, 0, 0.25, 0.5] + (300, 100) transforms (800,800)->(900,500), (0,800)->(500,500)
    if comp_contours[1][2].x != 900
        || comp_contours[1][2].y != 500
        || comp_contours[1][3].x != 500
        || comp_contours[1][3].y != 500
    {
        return false;
    }

    // 3. Verify primary->CJK fallback routing & cache provenance in TtfEngine
    let mut eng = TtfEngine::new(Some(latin_font), Some(cjk_font));
    let Some((w_lat, h_lat, lit_lat, _aa_lat, used_cjk_lat)) = eng.render_cjk_metrics_inner("A", 24) else {
        return false;
    };
    if w_lat == 0 || h_lat != 24 || lit_lat == 0 || used_cjk_lat {
        return false;
    }

    let Some((w_mix, h_mix, lit_mix, aa_mix, used_cjk_mix)) =
        eng.render_cjk_metrics_inner("A中国\u{20000}", 24)
    else {
        return false;
    };
    if w_mix <= w_lat || h_mix != 24 || lit_mix <= lit_lat || aa_mix == 0 || !used_cjk_mix {
        return false;
    }

    // 4. Verify cache hit preserves `used_cjk_ttf = true`
    let Some((_, _, _, _, used_cjk_cached)) = eng.render_cjk_metrics_inner("国", 24) else {
        return false;
    };
    used_cjk_cached
}

/// Self-test for v62 TrueType boot-module parsing, `text_width_px`, bounds-safe `draw_str_shadowed`,
/// and disk/RAMFS fallback readiness without mutating live global font state.
#[allow(dead_code)]
pub fn ttf_v62_selftest() -> bool {
    // 1. Verify boot-module / RAMFS candidate ordering and non-destructive parse path
    if PRIMARY_FONT_PATHS != ["disk/fonts/system.ttf", "fonts/system.ttf"] {
        return false;
    }
    if FontTables::parse("fonts/system.ttf", vec![0xDE, 0xAD, 0xBE, 0xEF]).is_some() {
        return false;
    }
    let Some(latin_font) = FontTables::parse("fonts/system.ttf", build_selftest_latin_ttf()) else {
        return false;
    };
    let mut eng = TtfEngine::new(Some(latin_font), None);
    let Some((g_a, from_cjk)) = eng.get_glyph_with_source('A', 16) else {
        return false;
    };
    if from_cjk || g_a.width == 0 || g_a.height == 0 || g_a.advance <= 0 {
        return false;
    }
    if eng.get_glyph_with_source('B', 16).is_some() {
        return false;
    }
    let mut empty_eng = TtfEngine::new(None, None);
    if empty_eng.get_glyph_with_source('A', 16).is_some() {
        return false;
    }

    // 2. Verify `text_width_px` in both active-TTF and bitmap-fallback modes
    if text_width_px("", 16) != 0 || text_width_px("WMOS", 16) == 0 {
        return false;
    }

    // 3. Verify `draw_str_shadowed` renders pixels and respects tight/zero bounds safely
    let w = 64usize;
    let h = 24usize;
    let mut vram = vec![0u32; w * h];
    let fb_info = crate::boot_info::FramebufferInfo {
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
    let mut fb = Framebuffer::new(fb_info);
    let adv = draw_str_shadowed(&mut fb, 2, 4, "WMOS", 16, Color::rgb(255, 255, 255), 140, 60);
    if adv == 0 {
        return false;
    }
    let mut lit = false;
    for py in 0..h {
        for px in 0..w {
            if fb.get_pixel_raw(px, py) != 0 {
                lit = true;
                break;
            }
        }
        if lit {
            break;
        }
    }
    if !lit {
        return false;
    }
    if draw_str_shadowed(&mut fb, 60, 20, "CLIP", 16, Color::rgb(255, 255, 255), 140, 0) != 0 {
        return false;
    }
    let _ = draw_str_shadowed(&mut fb, 62, 22, "EDGE", 16, Color::rgb(255, 255, 255), 140, 8);
    true
}

/// Self-test for WMOS v86.0.0: `WMFNT2` GB2312-80 compact font pack parsing, O(log n) binary search,
/// 2-bpp alpha unpacking & integer scaling, optional VFS pack verification, and 512-slot `GlyphLruCache`
/// hit/miss counters, LRU promotion, and eviction.
#[allow(dead_code)]
pub fn gb2312_lru_font_v86_selftest() -> bool {
    use crate::gfx::font_cjk::{
        build_synthetic_wmfnt2, scale_alpha_16x16, unpack_alpha_16x16, Gb2312FontPack,
        GB2312_FONT_PATHS, GB2312_FULL_COUNT, WMFNT2_GLYPH_BYTES,
    };

    // 1. Build & parse synthetic WMFNT2 buffer covering L1 + L2 Hanzi with all 4 2-bpp levels
    let mut tile_a = [0u8; WMFNT2_GLYPH_BYTES];
    tile_a[0] = 0b11_10_01_00; // pixels 0..4 => levels 0,1,2,3 => alpha 0,85,170,255
    tile_a[1] = 0xFF;
    let mut tile_b = [0x55u8; WMFNT2_GLYPH_BYTES];
    tile_b[0] = 0xAA;
    let entries: [(u32, [u8; WMFNT2_GLYPH_BYTES]); 8] = [
        ('一' as u32, tile_a),
        ('中' as u32, tile_b),
        ('国' as u32, tile_a),
        ('爨' as u32, tile_b),
        ('的' as u32, tile_a),
        ('饕' as u32, tile_b),
        ('齄' as u32, tile_a),
        ('龌' as u32, tile_b),
    ];
    let raw = build_synthetic_wmfnt2(&entries);
    let Some(pack) = Gb2312FontPack::parse(raw.clone()) else {
        return false;
    };
    if pack.glyph_count() != 8 || pack.glyph_w() != 16 || pack.glyph_h() != 16 || pack.bpp() != 2 {
        return false;
    }

    // O(log n) lookup hits & misses
    for &(cp, _) in &entries {
        let Some(ch) = char::from_u32(cp) else {
            return false;
        };
        if pack.lookup_index(ch).is_none() || pack.glyph_alpha_16x16(ch).is_none() {
            return false;
        }
    }
    if pack.lookup_index('A').is_some()
        || pack.lookup_index('\u{4E01}').is_some()
        || pack.lookup_index('\u{9F98}').is_some()
    {
        return false;
    }

    // Exact 2-bpp unpack and integer scaling checks
    let alpha_a = unpack_alpha_16x16(&tile_a);
    if alpha_a[0] != 0 || alpha_a[1] != 85 || alpha_a[2] != 170 || alpha_a[3] != 255 {
        return false;
    }
    if scale_alpha_16x16(&alpha_a, 12).len() != 144
        || scale_alpha_16x16(&alpha_a, 16).len() != 256
        || scale_alpha_16x16(&alpha_a, 24).len() != 576
    {
        return false;
    }

    // Malformed buffers must be rejected (bad magic, bad CRC32, unsorted index)
    let mut bad_magic = raw.clone();
    bad_magic[0] = b'X';
    if Gb2312FontPack::parse(bad_magic).is_some() {
        return false;
    }
    let mut bad_crc = raw.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0x5A;
    if Gb2312FontPack::parse(bad_crc).is_some() {
        return false;
    }
    let mut bad_order = raw;
    // Swap index[0] and index[1] and recompute CRC32 so order validation specifically triggers
    let i0 = 24usize;
    let i1 = 28usize;
    for b in 0..4 {
        bad_order.swap(i0 + b, i1 + b);
    }
    let body_len = bad_order.len() - 4;
    let new_crc = crate::gfx::font_cjk::wmfnt2_crc32(&bad_order[..body_len]);
    bad_order[body_len..].copy_from_slice(&new_crc.to_le_bytes());
    if Gb2312FontPack::parse(bad_order).is_some() {
        return false;
    }

    // 2. Verify `/fonts/gb2312_6763.wmfnt` if present on VFS (fail if malformed, gracefully skip if absent)
    for &vfs_path in &GB2312_FONT_PATHS {
        match Gb2312FontPack::try_load_path(vfs_path) {
            Err(_) => return false,
            Ok(Some(vfs_pack)) => {
                if vfs_pack.glyph_count() != GB2312_FULL_COUNT {
                    return false;
                }
                for ch in ['一', '中', '国', '的', '齄', '龌', '爨', '饕'] {
                    let Some(tile) = vfs_pack.lookup_packed(ch) else {
                        return false;
                    };
                    if !tile.iter().any(|&b| b != 0) {
                        return false;
                    }
                }
            }
            Ok(None) => {}
        }
    }

    // 3. Test 512-slot GlyphLruCache: hit/miss counters, 3-tuple key, LRU promotion & eviction
    let mut lru = GlyphLruCache::new(GLYPH_LRU_CAPACITY);
    let mk_glyph = |tag: u8| RasterGlyph {
        width: 1,
        height: 1,
        offset_x: 0,
        offset_y: 0,
        advance: 16,
        alpha: vec![tag],
    };

    let k0 = GlyphCacheKey { codepoint: 0x4E00, px_size: 16, weight: 0 };
    if lru.get(k0).is_some() {
        return false;
    }
    if lru.stats().misses != 1 || lru.stats().hits != 0 {
        return false;
    }

    // Fill all 512 slots with distinct codepoints
    for i in 0..GLYPH_LRU_CAPACITY {
        let k = GlyphCacheKey {
            codepoint: 0x4E00 + i as u32,
            px_size: 16,
            weight: 0,
        };
        lru.insert(k, mk_glyph((i & 0xFF) as u8), true);
    }
    if lru.len() != GLYPH_LRU_CAPACITY || lru.stats().evictions != 0 {
        return false;
    }

    // Promote entry 0 to MRU so entry 1 becomes LRU victim
    if lru.get(k0).is_none() || lru.stats().hits != 1 {
        return false;
    }

    // Distinct px_size and weight must miss even for same codepoint
    let k0_bold = GlyphCacheKey { codepoint: 0x4E00, px_size: 16, weight: 1 };
    let k0_24 = GlyphCacheKey { codepoint: 0x4E00, px_size: 24, weight: 0 };
    if lru.get(k0_bold).is_some() || lru.get(k0_24).is_some() {
        return false;
    }

    // Insert 2 new entries -> evicts entry 1 and entry 2, retains promoted entry 0
    let k_new1 = GlyphCacheKey { codepoint: 0x4E00 + 512, px_size: 16, weight: 0 };
    let k_new2 = GlyphCacheKey { codepoint: 0x4E00 + 513, px_size: 16, weight: 0 };
    lru.insert(k_new1, mk_glyph(0xEE), true);
    lru.insert(k_new2, mk_glyph(0xEF), true);
    let st = lru.stats();
    if st.len != GLYPH_LRU_CAPACITY || st.evictions != 2 {
        return false;
    }

    let k1 = GlyphCacheKey { codepoint: 0x4E01, px_size: 16, weight: 0 };
    if lru.get(k1).is_some() || lru.get(k0).is_none() {
        return false;
    }
    let final_stats = lru.stats();
    final_stats.hits == 2 && final_stats.misses == 4 && final_stats.evictions == 2
}
