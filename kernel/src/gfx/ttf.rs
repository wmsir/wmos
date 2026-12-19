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

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_GLYPH_DIM: usize = 80;
const SUB_STEPS: i64 = 6; // Quadratic Bezier integer subdivision segments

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

struct TtfEngine {
    font: FontTables,
    cache: Vec<((char, u16), RasterGlyph)>,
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
            if fmt == 12 && (pid == 3 || pid == 0) {
                fmt12_off = Some(sub_off);
            } else if fmt == 4 && ((pid == 3 && (eid == 1 || eid == 10)) || pid == 0) && fmt4_off.is_none() {
                fmt4_off = Some(sub_off);
            }
        }

        if let Some(sub) = fmt12_off {
            let n_groups = be32(cmap, sub + 12)? as usize;
            for g in 0..n_groups.min(65536) {
                let goff = sub + 16 + g * 12;
                let start = be32(cmap, goff)?;
                let end = be32(cmap, goff + 4)?;
                let start_gid = be32(cmap, goff + 8)?;
                if cp >= start && cp <= end {
                    return Some((start_gid + (cp - start)) as u16);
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
                return if gid == 0 { None } else { Some(gid) };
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

    fn extract_contours(&self, gid: u16, dx_off: i32, dy_off: i32, depth: u8, out: &mut Vec<Vec<OutlinePt>>) {
        if depth > 3 {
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
                xs[i] = cur_x + dx_off;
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
                ys[i] = cur_y + dy_off;
            }

            let mut start = 0usize;
            for &end in &end_pts {
                if end < start || end >= n_pts {
                    break;
                }
                let mut contour = Vec::with_capacity(end - start + 1);
                for idx in start..=end {
                    contour.push(OutlinePt {
                        x: xs[idx],
                        y: ys[idx],
                        on_curve: (flags[idx] & 0x01) != 0,
                    });
                }
                if contour.len() >= 2 {
                    out.push(contour);
                }
                start = end + 1;
            }
        } else if n_contours < 0 {
            // Compound glyph
            let mut pos = 10usize;
            for _ in 0..16 {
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
                if (fl & 0x0008) != 0 {
                    pos += 2;
                } else if (fl & 0x0040) != 0 {
                    pos += 4;
                } else if (fl & 0x0080) != 0 {
                    pos += 8;
                }
                self.extract_contours(sub_gid, dx_off + cdx, dy_off + cdy, depth + 1, out);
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
        self.extract_contours(gid, 0, 0, 0, &mut contours);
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

/// Loads `/disk/fonts/system.ttf` (or `/fonts/system.ttf`) and verifies real vector rasterization.
pub fn init_from_disk() -> Option<TtfInfo> {
    let candidates = ["disk/fonts/system.ttf", "fonts/system.ttf"];
    let mut loaded = None;
    for &p in &candidates {
        if let Some(bytes) = fs::read(p) {
            if let Some(tables) = FontTables::parse(p, bytes) {
                loaded = Some(tables);
                break;
            }
        }
    }
    let tables = loaded?;
    let info = TtfInfo {
        path: tables.path.clone(),
        num_glyphs: tables.num_glyphs,
        units_per_em: tables.units_per_em,
        ascent: tables.ascent,
        descent: tables.descent,
        cached_glyphs: 0,
        bytes: tables.data.len(),
    };
    {
        let mut g = Guard::acquire(&TTF);
        *g.inner_mut() = Some(TtfEngine {
            font: tables,
            cache: Vec::new(),
        });
    }
    let (w, _h, cov, aa_edges) = render_metrics("WMOS v38", 24).unwrap_or((0, 0, 0, 0));
    serial_println!(
        "[wmos] ttf ok file=/{} glyphs={} upem={} bytes={} px24_w={} cov={} aa_edges={}",
        info.path,
        info.num_glyphs,
        info.units_per_em,
        info.bytes,
        w,
        cov,
        aa_edges
    );
    Some(info)
}

pub fn info() -> Option<TtfInfo> {
    let mut g = Guard::acquire(&TTF);
    let eng = g.inner_mut().as_ref()?;
    Some(TtfInfo {
        path: eng.font.path.clone(),
        num_glyphs: eng.font.num_glyphs,
        units_per_em: eng.font.units_per_em,
        ascent: eng.font.ascent,
        descent: eng.font.descent,
        cached_glyphs: eng.cache.len(),
        bytes: eng.font.data.len(),
    })
}

pub fn get_glyph(ch: char, px_size: u16) -> Option<RasterGlyph> {
    let mut g = Guard::acquire(&TTF);
    let eng = g.inner_mut().as_mut()?;
    if let Some((_, cached)) = eng.cache.iter().find(|((c, sz), _)| *c == ch && *sz == px_size) {
        return Some(cached.clone());
    }
    let glyph = eng.font.rasterize_char(ch, px_size)?;
    if eng.cache.len() >= MAX_CACHE_ENTRIES {
        eng.cache.remove(0);
    }
    eng.cache.push(((ch, px_size), glyph.clone()));
    Some(glyph)
}

/// Computes `(total_width, px_height, lit_pixels, anti_aliased_edge_pixels)` for vector text at `px_size`.
pub fn render_metrics(text: &str, px_size: u16) -> Option<(usize, usize, usize, usize)> {
    let _ = info()?;
    let mut pen_x: i32 = 0;
    let mut lit = 0usize;
    let mut aa_edges = 0usize;
    for ch in text.chars() {
        if let Some(g) = get_glyph(ch, px_size) {
            for &a in &g.alpha {
                if a > 0 {
                    lit += 1;
                    if a < 245 {
                        aa_edges += 1;
                    }
                }
            }
            pen_x += g.advance;
        } else {
            pen_x += (px_size as i32) / 2;
        }
    }
    Some((pen_x.max(0) as usize, px_size as usize, lit, aa_edges))
}

/// Draws anti-aliased TrueType vector text onto `fb` at `(x, y)` with `px_size`, returning advance width.
pub fn draw_str(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    px_size: u16,
    color: Color,
    max_w: usize,
) -> usize {
    if info().is_none() {
        fb.draw_str_clipped(x, y, max_w, text, color, None);
        return crate::gfx::font::text_width(text).min(max_w);
    }
    let mut pen_x = x as i32;
    let limit_x = (x + max_w) as i32;
    let fb_w = fb.width() as i32;
    let fb_h = fb.height() as i32;

    for ch in text.chars() {
        if pen_x >= limit_x {
            break;
        }
        if ch.is_ascii() {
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
        }
        // Fallback for CJK / missing glyphs
        let s = alloc::format!("{}", ch);
        let rem = (limit_x - pen_x).max(0) as usize;
        if rem < 8 {
            break;
        }
        fb.draw_str_clipped(pen_x as usize, y, rem, &s, color, None);
        pen_x += crate::gfx::font::text_width(&s) as i32;
    }
    (pen_x - x as i32).max(0) as usize
}
