//! WMOS Desktop Live Hot-Path (`gfx/desktop_hotpath.rs`).
//!
//! 100% pure-integer `#![no_std]` unified desktop compositing and interactive app host:
//! 1. [`DirtyRectCompositor`]: `32x32` tile dirty-bitmask compositor with Liquid Glass backdrop
//!    blur (`gfx::blur`) and vector SVG icon blitting (`gfx::svg`).
//! 2. [`DesktopAppHost`]: Interactive GUI window host backing live instances of
//!    `office_suite::{DocsEditor, Spreadsheet, MailBox, PhotoEditPipeline}`, syntax-highlighted
//!    Code IDE, and `web_engine` v6 DOM/CSS3/Layout/DisplayList browser views.
//! 3. [`render_a11y_audio_frame`]: Live VoiceOver A11y -> offline formant TTS (16 kHz) ->
//!    3x pure-integer linear resample (48 kHz) -> `CoreAudioGraph` (spatial crossfeed + Q14
//!    3-band EQ + hyperbolic soft limiter) stereo PCM bridge for Intel HDA DMA.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::drivers::coreaudio::{
    AudioEndpoint, AudioRole, CoreAudioGraph, EqSettings, LIMITER_CEILING,
};
use crate::drivers::tts;
use crate::gfx::{a11y, blur, font, office_suite, richtext, svg, web_engine};

/// Edge length in pixels for each compositor dirty tile (`32x32`).
#[allow(dead_code)]
pub const TILE_SIZE: usize = 32;

/// Window chrome height of the frosted macOS-style titlebar.
#[allow(dead_code)]
pub const TITLEBAR_H: usize = 28;
/// Window chrome height of the context-sensitive action toolbar.
#[allow(dead_code)]
pub const TOOLBAR_H: usize = 30;
/// Window chrome height of the bottom status bar.
#[allow(dead_code)]
pub const STATUSBAR_H: usize = 20;
/// Combined top chrome height (`TITLEBAR_H + TOOLBAR_H`).
#[allow(dead_code)]
pub const CHROME_TOP_H: usize = TITLEBAR_H + TOOLBAR_H;

const CONTENT_PAD_X: i32 = 8;
const TOOLBAR_BTN_X0: i32 = 8;
const TOOLBAR_BTN_Y0: i32 = (TITLEBAR_H + 5) as i32;
const TOOLBAR_BTN_W: i32 = 64;
const TOOLBAR_BTN_H: i32 = 20;
const TOOLBAR_BTN_GAP: i32 = 5;

const SHEET_ROW_HDR_W: i32 = 28;
const SHEET_COL_HDR_H: i32 = 16;
const SHEET_COL_W: i32 = 68;
const SHEET_ROW_H: i32 = 16;
const SHEET_VISIBLE_ROWS: usize = 6;

const ICON_SIZE: usize = 16;
const PHOTO_DIM: usize = 32;
const DEFAULT_WEB_VP_W: i32 = 304;
const DEFAULT_WEB_VP_H: i32 = 116;

// ============================================================================
// Pure-Integer Pixel & Typography Helpers (0xAARRGGBB / LE BGRA)
// ============================================================================

#[inline]
const fn pack_bgra(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[inline]
fn blend_rgb(dst: u32, src_rgb: u32, alpha: u8) -> u32 {
    if alpha == 0 {
        return dst;
    }
    if alpha == 255 {
        return 0xFF00_0000 | (src_rgb & 0x00FF_FFFF);
    }
    let a = alpha as u32;
    let inv = 255 - a;
    let sr = (src_rgb >> 16) & 0xFF;
    let sg = (src_rgb >> 8) & 0xFF;
    let sb = src_rgb & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (sr * a + dr * inv + 127) / 255;
    let g = (sg * a + dg * inv + 127) / 255;
    let b = (sb * a + db * inv + 127) / 255;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

#[inline]
fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = 1u64 << ((65 - n.leading_zeros()) >> 1);
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

#[inline]
fn luma_rec601(px: u32) -> u64 {
    let r = ((px >> 16) & 0xFF) as u64;
    let g = ((px >> 8) & 0xFF) as u64;
    let b = (px & 0xFF) as u64;
    (r * 77 + g * 150 + b * 29 + 128) >> 8
}

#[inline]
fn fill_rect(
    fb: &mut [u32],
    stride: usize,
    max_h: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: u32,
) {
    if stride == 0 || max_h == 0 || w <= 0 || h <= 0 {
        return;
    }
    let x0 = x.max(0) as usize;
    let y0 = y.max(0) as usize;
    let x1 = (x.saturating_add(w).max(0) as usize).min(stride);
    let y1 = (y.saturating_add(h).max(0) as usize).min(max_h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let solid = 0xFF00_0000 | (color & 0x00FF_FFFF);
    for py in y0..y1 {
        let row = py * stride;
        if row + x1 <= fb.len() {
            fb[row + x0..row + x1].fill(solid);
        }
    }
}

#[inline]
fn fill_rect_alpha(
    fb: &mut [u32],
    stride: usize,
    max_h: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    rgb: u32,
    alpha: u8,
) {
    if stride == 0 || max_h == 0 || w <= 0 || h <= 0 || alpha == 0 {
        return;
    }
    let x0 = x.max(0) as usize;
    let y0 = y.max(0) as usize;
    let x1 = (x.saturating_add(w).max(0) as usize).min(stride);
    let y1 = (y.saturating_add(h).max(0) as usize).min(max_h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    for py in y0..y1 {
        let row = py * stride;
        if row + x1 > fb.len() {
            break;
        }
        for px in x0..x1 {
            fb[row + px] = blend_rgb(fb[row + px], rgb, alpha);
        }
    }
}

#[inline]
fn stroke_rect(
    fb: &mut [u32],
    stride: usize,
    max_h: usize,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    color: u32,
) {
    if w <= 0 || h <= 0 {
        return;
    }
    fill_rect(fb, stride, max_h, x, y, w, 1, color);
    fill_rect(fb, stride, max_h, x, y.saturating_add(h - 1), w, 1, color);
    fill_rect(fb, stride, max_h, x, y, 1, h, color);
    fill_rect(fb, stride, max_h, x.saturating_add(w - 1), y, 1, h, color);
}

fn fill_circle_aa(
    fb: &mut [u32],
    stride: usize,
    max_h: usize,
    cx: i32,
    cy: i32,
    radius: i32,
    rgb: u32,
) {
    if stride == 0 || max_h == 0 || radius <= 0 {
        return;
    }
    let r_fp = (radius as i64) * 256;
    let min_x = (cx - radius - 1).max(0) as usize;
    let max_x = ((cx + radius + 2).max(0) as usize).min(stride);
    let min_y = (cy - radius - 1).max(0) as usize;
    let max_y = ((cy + radius + 2).max(0) as usize).min(max_h);
    for py in min_y..max_y {
        let dy = ((py as i64) - (cy as i64)) * 256;
        let dy2 = (dy.unsigned_abs()).saturating_mul(dy.unsigned_abs());
        let row = py * stride;
        if row + max_x > fb.len() {
            break;
        }
        for px in min_x..max_x {
            let dx = ((px as i64) - (cx as i64)) * 256;
            let d2 = (dx.unsigned_abs())
                .saturating_mul(dx.unsigned_abs())
                .saturating_add(dy2);
            let dist = isqrt_u64(d2) as i64 - r_fp;
            let cov = if dist <= -128 {
                255u8
            } else if dist >= 128 {
                0u8
            } else {
                (((128 - dist) * 255 + 128) >> 8).clamp(0, 255) as u8
            };
            if cov > 0 {
                fb[row + px] = blend_rgb(fb[row + px], rgb, cov);
            }
        }
    }
}

fn draw_ascii_glyph_weight(
    fb: &mut [u32],
    stride: usize,
    max_h: usize,
    x: i32,
    y: i32,
    ch: char,
    rgb: u32,
    weight: u16,
) {
    let rows = font::glyph(ch);
    for (gy, &bits) in rows.iter().enumerate() {
        let py = y.saturating_add(gy as i32);
        if py < 0 || py as usize >= max_h {
            continue;
        }
        let synth = richtext::synthesize_weight_row(bits, weight);
        if synth == 0 {
            continue;
        }
        let row = (py as usize) * stride;
        for gx in 0..9i32 {
            let mask = 0x80u16 >> (gx.min(7) as u32);
            let hit = if gx < 8 {
                (synth & mask) != 0
            } else {
                (synth & 0x0100) != 0
            };
            if !hit {
                continue;
            }
            let px = x.saturating_add(gx);
            if px >= 0 && (px as usize) < stride {
                let idx = row + px as usize;
                if idx < fb.len() {
                    fb[idx] = 0xFF00_0000 | (rgb & 0x00FF_FFFF);
                }
            }
        }
    }
}

/// Draws text using `gfx::richtext::shape_text` for BiDi/kerning/ligatures and
/// `richtext::synthesize_weight_row` for crisp variable font weight (`400` regular, `700` bold).
fn draw_text(
    fb: &mut [u32],
    stride: usize,
    max_h: usize,
    x: i32,
    y: i32,
    text: &str,
    rgb: u32,
    weight: u16,
    max_x: i32,
) {
    if text.is_empty() || stride == 0 || max_h == 0 || x >= max_x {
        return;
    }
    let shaped = richtext::shape_text(text, 12, weight);
    let mut pen_x = x;
    for g in shaped {
        if pen_x + 7 > max_x {
            break;
        }
        if g.is_emoji {
            if pen_x >= 0 && y >= 0 {
                let _ = richtext::render_color_emoji(
                    g.codepoint,
                    fb,
                    stride,
                    pen_x as usize,
                    y as usize,
                );
            }
            pen_x = pen_x.saturating_add(16);
            continue;
        }
        // Unfold Latin ligatures emitted by `shape_text` into crisp 8x8 ASCII glyphs.
        match g.codepoint {
            '\u{FB01}' => {
                draw_ascii_glyph_weight(fb, stride, max_h, pen_x, y, 'f', rgb, weight);
                pen_x = pen_x.saturating_add(7);
                if pen_x + 7 <= max_x {
                    draw_ascii_glyph_weight(fb, stride, max_h, pen_x, y, 'i', rgb, weight);
                }
                pen_x = pen_x.saturating_add(6);
            }
            '\u{FB02}' => {
                draw_ascii_glyph_weight(fb, stride, max_h, pen_x, y, 'f', rgb, weight);
                pen_x = pen_x.saturating_add(7);
                if pen_x + 7 <= max_x {
                    draw_ascii_glyph_weight(fb, stride, max_h, pen_x, y, 'l', rgb, weight);
                }
                pen_x = pen_x.saturating_add(6);
            }
            '\u{FB03}' => {
                for ch in ['f', 'f', 'i'] {
                    if pen_x + 7 > max_x {
                        break;
                    }
                    draw_ascii_glyph_weight(fb, stride, max_h, pen_x, y, ch, rgb, weight);
                    pen_x = pen_x.saturating_add(6);
                }
            }
            '\u{FB04}' => {
                for ch in ['f', 'f', 'l'] {
                    if pen_x + 7 > max_x {
                        break;
                    }
                    draw_ascii_glyph_weight(fb, stride, max_h, pen_x, y, ch, rgb, weight);
                    pen_x = pen_x.saturating_add(6);
                }
            }
            ch => {
                if ch != ' ' {
                    draw_ascii_glyph_weight(fb, stride, max_h, pen_x, y, ch, rgb, weight);
                }
                let step = if weight >= 650 { 8 } else { 7 };
                pen_x = pen_x.saturating_add(g.advance.max(step).min(9));
            }
        }
    }
}

fn draw_wallpaper_gradient(fb: &mut [u32], stride: usize, h: usize, accent_rgb: u32) {
    let ar = ((accent_rgb >> 16) & 0xFF) as usize;
    let ag = ((accent_rgb >> 8) & 0xFF) as usize;
    let ab = (accent_rgb & 0xFF) as usize;
    let h_den = h.max(1);
    let w_den = stride.max(1);
    for py in 0..h {
        let row = py * stride;
        if row + stride > fb.len() {
            break;
        }
        let vy = (py * 255) / h_den;
        let base_r = (24 + (vy * 30) / 255 + (ar * 48) / 255).min(255);
        let base_g = (32 + (vy * 22) / 255 + (ag * 42) / 255).min(255);
        let base_b = (58 + (vy * 42) / 255 + (ab * 60) / 255).min(255);
        for px in 0..stride {
            let hx = (px * 255) / w_den;
            let wave = ((px ^ py) & 15) as usize;
            let r = (base_r + (hx * 38) / 255 + wave / 3).min(255) as u8;
            let g = (base_g + (hx * 18) / 255 + wave / 4).min(255) as u8;
            let b = (base_b + ((255 - hx) * 28) / 255 + wave / 2).min(255) as u8;
            fb[row + px] = pack_bgra(r, g, b);
        }
    }
}

fn blit_keyed_icon(
    fb: &mut [u32],
    stride: usize,
    max_h: usize,
    dst_x: usize,
    dst_y: usize,
    icon: &[u32],
    icon_dim: usize,
    key_rgb: u32,
) {
    if icon_dim == 0 || icon.len() < icon_dim.saturating_mul(icon_dim) {
        return;
    }
    let key = key_rgb & 0x00FF_FFFF;
    for iy in 0..icon_dim {
        let py = dst_y + iy;
        if py >= max_h {
            break;
        }
        let row = py * stride;
        for ix in 0..icon_dim {
            let px = dst_x + ix;
            if px >= stride {
                break;
            }
            let src = icon[iy * icon_dim + ix];
            if (src & 0x00FF_FFFF) != key {
                fb[row + px] = 0xFF00_0000 | (src & 0x00FF_FFFF);
            }
        }
    }
}

fn rasterize_app_icon(svg_src: &str, bg_key: u32) -> Vec<u32> {
    match svg::parse_svg(svg_src) {
        Ok(doc) => svg::rasterize_svg(&doc, ICON_SIZE, ICON_SIZE, bg_key & 0x00FF_FFFF),
        Err(_) => vec![bg_key & 0x00FF_FFFF; ICON_SIZE * ICON_SIZE],
    }
}

fn draw_scaled_argb(
    fb: &mut [u32],
    stride: usize,
    max_h: usize,
    dst_x: usize,
    dst_y: usize,
    dst_w: usize,
    dst_h: usize,
    src: &[u32],
    src_w: usize,
    src_h: usize,
) {
    if dst_w == 0 || dst_h == 0 || src_w == 0 || src_h == 0 {
        return;
    }
    if src.len() < src_w.saturating_mul(src_h) {
        return;
    }
    let end_y = dst_y.saturating_add(dst_h).min(max_h);
    let end_x = dst_x.saturating_add(dst_w).min(stride);
    for py in dst_y..end_y {
        let sy = ((py - dst_y) * src_h) / dst_h;
        let src_row = sy * src_w;
        let dst_row = py * stride;
        if dst_row + end_x > fb.len() {
            break;
        }
        for px in dst_x..end_x {
            let sx = ((px - dst_x) * src_w) / dst_w;
            fb[dst_row + px] = 0xFF00_0000 | (src[src_row + sx] & 0x00FF_FFFF);
        }
    }
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

// ============================================================================
// 1. Dirty-Rect 32x32 Tile Compositor (`DirtyRectCompositor`)
// ============================================================================

/// Pure-integer `32x32` tile dirty-rectangle compositor tracking changed screen regions
/// via a compact bitmask so incremental UI updates skip untouched tiles completely.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct DirtyRectCompositor {
    width: usize,
    height: usize,
    tiles_x: usize,
    tiles_y: usize,
    total_tiles: usize,
    dirty_words: Vec<u64>,
    dirty_count: usize,
}

#[allow(dead_code)]
impl DirtyRectCompositor {
    /// Creates a clean tile compositor covering a `width x height` pixel surface.
    pub fn new(width: usize, height: usize) -> Self {
        let tiles_x = width.div_ceil(TILE_SIZE);
        let tiles_y = height.div_ceil(TILE_SIZE);
        let total_tiles = tiles_x.saturating_mul(tiles_y);
        let word_count = total_tiles.div_ceil(64);
        Self {
            width,
            height,
            tiles_x,
            tiles_y,
            total_tiles,
            dirty_words: vec![0u64; word_count],
            dirty_count: 0,
        }
    }

    #[inline]
    pub const fn width(&self) -> usize {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> usize {
        self.height
    }

    #[inline]
    pub const fn tiles_x(&self) -> usize {
        self.tiles_x
    }

    #[inline]
    pub const fn tiles_y(&self) -> usize {
        self.tiles_y
    }

    #[inline]
    pub const fn total_tiles(&self) -> usize {
        self.total_tiles
    }

    /// Marks every `32x32` tile overlapping rectangle `(x, y, w, h)` dirty.
    pub fn mark_dirty(&mut self, x: usize, y: usize, w: usize, h: usize) {
        if w == 0 || h == 0 || self.width == 0 || self.height == 0 || self.total_tiles == 0 {
            return;
        }
        if x >= self.width || y >= self.height {
            return;
        }
        let x1_excl = x.saturating_add(w).min(self.width);
        let y1_excl = y.saturating_add(h).min(self.height);
        if x >= x1_excl || y >= y1_excl {
            return;
        }

        let tx0 = x / TILE_SIZE;
        let ty0 = y / TILE_SIZE;
        let tx1 = (x1_excl - 1) / TILE_SIZE;
        let ty1 = (y1_excl - 1) / TILE_SIZE;

        for ty in ty0..=ty1 {
            let row_tile = ty * self.tiles_x;
            for tx in tx0..=tx1 {
                let idx = row_tile + tx;
                if idx >= self.total_tiles {
                    continue;
                }
                let word = idx >> 6;
                let mask = 1u64 << (idx & 63);
                if (self.dirty_words[word] & mask) == 0 {
                    self.dirty_words[word] |= mask;
                    self.dirty_count = self.dirty_count.saturating_add(1);
                }
            }
        }
    }

    /// Marks all tiles dirty for a full-screen initial or mode-switch presentation.
    pub fn mark_full_dirty(&mut self) {
        if self.total_tiles == 0 {
            return;
        }
        let full_words = self.total_tiles / 64;
        for w in &mut self.dirty_words[..full_words] {
            *w = u64::MAX;
        }
        let rem = self.total_tiles % 64;
        if rem > 0 {
            self.dirty_words[full_words] = (1u64 << rem) - 1;
        }
        self.dirty_count = self.total_tiles;
    }

    /// Clears all dirty bits without copying pixels.
    pub fn clear(&mut self) {
        self.dirty_words.fill(0);
        self.dirty_count = 0;
    }

    /// Returns the number of tiles currently marked dirty.
    #[inline]
    pub const fn dirty_tile_count(&self) -> usize {
        self.dirty_count
    }

    /// Returns `true` when tile `(tx, ty)` is currently marked dirty.
    pub fn is_tile_dirty(&self, tx: usize, ty: usize) -> bool {
        if tx >= self.tiles_x || ty >= self.tiles_y {
            return false;
        }
        let idx = ty * self.tiles_x + tx;
        (self.dirty_words[idx >> 6] & (1u64 << (idx & 63))) != 0
    }

    /// Computes exact clamped pixel count covered by currently dirty tiles.
    pub fn dirty_pixel_count(&self) -> usize {
        if self.dirty_count == 0 || self.tiles_x == 0 {
            return 0;
        }
        let mut pixels = 0usize;
        for (wi, &word) in self.dirty_words.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let idx = wi * 64 + b;
                if idx >= self.total_tiles {
                    break;
                }
                let ty = idx / self.tiles_x;
                let tx = idx % self.tiles_x;
                let x0 = tx * TILE_SIZE;
                let y0 = ty * TILE_SIZE;
                let x1 = (x0 + TILE_SIZE).min(self.width);
                let y1 = (y0 + TILE_SIZE).min(self.height);
                pixels = pixels.saturating_add((x1 - x0) * (y1 - y0));
            }
        }
        pixels
    }

    /// Returns the dirty-pixel coverage ratio as an integer percentage (`0..=100`, ceiling
    /// rounded to `1` whenever at least one pixel is dirty).
    pub fn dirty_pixel_ratio_pct(&self) -> u32 {
        let total_px = self.width.saturating_mul(self.height);
        if total_px == 0 || self.dirty_count == 0 {
            return 0;
        }
        let dirty_px = self.dirty_pixel_count().min(total_px);
        let pct = (dirty_px.saturating_mul(100) + total_px - 1) / total_px;
        pct.min(100) as u32
    }

    /// Copies only dirty `32x32` tiles from `back` into `front`, clears dirty flags,
    /// and returns the exact number of pixels blitted.
    pub fn present_dirty(&mut self, front: &mut [u32], back: &[u32], w: usize, h: usize) -> usize {
        if w == 0 || h == 0 || self.dirty_count == 0 || self.tiles_x == 0 {
            self.clear();
            return 0;
        }
        let max_rows = (front.len() / w).min(back.len() / w).min(h).min(self.height);
        let eff_w = w.min(self.width);
        if eff_w == 0 || max_rows == 0 {
            self.clear();
            return 0;
        }

        let mut blitted = 0usize;
        for (wi, &word) in self.dirty_words.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let b = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let idx = wi * 64 + b;
                if idx >= self.total_tiles {
                    break;
                }
                let ty = idx / self.tiles_x;
                let tx = idx % self.tiles_x;
                let x0 = tx * TILE_SIZE;
                let y0 = ty * TILE_SIZE;
                if x0 >= eff_w || y0 >= max_rows {
                    continue;
                }
                let x1 = (x0 + TILE_SIZE).min(eff_w);
                let y1 = (y0 + TILE_SIZE).min(max_rows);
                for py in y0..y1 {
                    let row = py * w;
                    front[row + x0..row + x1].copy_from_slice(&back[row + x0..row + x1]);
                }
                blitted = blitted.saturating_add((x1 - x0) * (y1 - y0));
            }
        }

        self.clear();
        blitted
    }
}

/// Renders a Liquid Glass frosted window header panel with soft drop shadow and optional
/// vector SVG icon directly onto `fb` using `gfx::blur` and `gfx::svg`.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn render_glass_chrome(
    fb: &mut [u32],
    stride: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    titlebar_h: usize,
    tint_rgb: u32,
    tint_alpha: u8,
    icon_svg: Option<&str>,
) {
    if stride == 0 || w == 0 || h == 0 || fb.is_empty() {
        return;
    }
    let max_h = fb.len() / stride;
    if x >= stride || y >= max_h {
        return;
    }
    let rw = w.min(stride - x);
    let rh = h.min(max_h - y);
    let tb_h = titlebar_h.min(rh);

    blur::draw_soft_shadow(fb, stride, x, y, rw, rh, 6, 96);
    if tb_h > 0 {
        blur::apply_liquid_glass(fb, stride, x, y, rw, tb_h, 3, tint_rgb, tint_alpha, true);
    }
    if let Some(svg_src) = icon_svg {
        let key = tint_rgb & 0x00FF_FFFF;
        let icon = rasterize_app_icon(svg_src, key);
        if tb_h >= ICON_SIZE + 2 && rw >= ICON_SIZE + 8 {
            blit_keyed_icon(
                fb,
                stride,
                max_h,
                x + 6,
                y + (tb_h - ICON_SIZE) / 2,
                &icon,
                ICON_SIZE,
                key,
            );
        }
    }
}

// ============================================================================
// 2. Interactive Office Suite & Web Engine v6 Window Host (`DesktopAppHost`)
// ============================================================================

const SVG_ICON_DOCS: &str = r##"<svg viewBox="0 0 32 32"><rect x="2" y="2" width="28" height="28" rx="7" fill="#2563EB"/><rect x="8" y="6" width="16" height="20" rx="2" fill="#FFFFFF"/><rect x="11" y="11" width="10" height="2" fill="#2563EB"/><rect x="11" y="15" width="10" height="2" fill="#60A5FA"/><rect x="11" y="19" width="7" height="2" fill="#60A5FA"/></svg>"##;
const SVG_ICON_SHEETS: &str = r##"<svg viewBox="0 0 32 32"><rect x="2" y="2" width="28" height="28" rx="7" fill="#16A34A"/><rect x="7" y="8" width="18" height="16" rx="2" fill="#FFFFFF"/><rect x="9" y="10" width="6" height="5" fill="#86EFAC"/><rect x="17" y="10" width="6" height="5" fill="#22C55E"/><rect x="9" y="17" width="6" height="5" fill="#22C55E"/><rect x="17" y="17" width="6" height="5" fill="#15803D"/></svg>"##;
const SVG_ICON_MAIL: &str = r##"<svg viewBox="0 0 32 32"><rect x="2" y="2" width="28" height="28" rx="7" fill="#0284C7"/><rect x="6" y="9" width="20" height="14" rx="2" fill="#FFFFFF"/><path d="M 6 10 L 16 18 L 26 10" fill="none" stroke="#0284C7" stroke-width="2.5"/></svg>"##;
const SVG_ICON_PHOTO: &str = r##"<svg viewBox="0 0 32 32"><rect x="2" y="2" width="28" height="28" rx="7" fill="#D946EF"/><circle cx="16" cy="16" r="8" fill="#FFFFFF"/><circle cx="16" cy="16" r="4" fill="#A21CAF"/><circle cx="23" cy="9" r="2" fill="#FDE047"/></svg>"##;
const SVG_ICON_IDE: &str = r##"<svg viewBox="0 0 32 32"><rect x="2" y="2" width="28" height="28" rx="7" fill="#0F172A"/><path d="M 12 10 L 6 16 L 12 22" fill="none" stroke="#38BDF8" stroke-width="2.5"/><path d="M 20 10 L 26 16 L 20 22" fill="none" stroke="#C084FC" stroke-width="2.5"/><line x1="18" y1="9" x2="14" y2="23" stroke="#4ADE80" stroke-width="2"/></svg>"##;
const SVG_ICON_WEB: &str = r##"<svg viewBox="0 0 32 32"><rect x="2" y="2" width="28" height="28" rx="7" fill="#EA580C"/><circle cx="16" cy="16" r="9" fill="#FFFFFF"/><circle cx="16" cy="16" r="5" fill="#0284C7"/><polygon points="16,9 19,16 16,23 13,16" fill="#FDBA74"/></svg>"##;

const ICON_BG_KEY: u32 = 0x001E_293B;

/// Supported live desktop applications inside [`DesktopAppHost`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostedAppKind {
    Docs,
    Sheets,
    Mail,
    PhotoStudio,
    CodeIde,
    WebBrowserV6,
}

#[allow(dead_code)]
impl HostedAppKind {
    /// Human-readable window title shown in the frosted titlebar.
    pub const fn title(self) -> &'static str {
        match self {
            Self::Docs => "WMOS Docs",
            Self::Sheets => "WMOS Sheets",
            Self::Mail => "WMOS Mail",
            Self::PhotoStudio => "Photos Studio",
            Self::CodeIde => "Code IDE",
            Self::WebBrowserV6 => "Browser v6",
        }
    }

    /// Reverse-DNS catalog identifier matching `office_suite::COMMERCIAL_APP_CATALOG`.
    pub const fn app_id(self) -> &'static str {
        match self {
            Self::Docs => "wmos.docs",
            Self::Sheets => "wmos.sheets",
            Self::Mail => "wmos.mail",
            Self::PhotoStudio => "wmos.photo_studio",
            Self::CodeIde => "wmos.code_ide",
            Self::WebBrowserV6 => "wmos.browser_v6",
        }
    }

    /// Primary RGB accent color used for focus rings, highlights, and wallpaper tinting.
    pub const fn accent_rgb(self) -> u32 {
        match self {
            Self::Docs => 0x0025_63EB,
            Self::Sheets => 0x0016_A34A,
            Self::Mail => 0x0002_84C7,
            Self::PhotoStudio => 0x00C0_26D3,
            Self::CodeIde => 0x0038_BDF8,
            Self::WebBrowserV6 => 0x00EA_580C,
        }
    }

    /// Built-in inline SVG vector icon source for this app.
    pub const fn icon_svg(self) -> &'static str {
        match self {
            Self::Docs => SVG_ICON_DOCS,
            Self::Sheets => SVG_ICON_SHEETS,
            Self::Mail => SVG_ICON_MAIL,
            Self::PhotoStudio => SVG_ICON_PHOTO,
            Self::CodeIde => SVG_ICON_IDE,
            Self::WebBrowserV6 => SVG_ICON_WEB,
        }
    }

    const fn toolbar_labels(self) -> [&'static str; 4] {
        match self {
            Self::Docs => ["Undo", "Redo", "Head", "Item"],
            Self::Sheets => ["A1", "B1", "Sum", "Reset"],
            Self::Mail => ["Inbox", "Sent", "Arch", "Clear"],
            Self::PhotoStudio => ["Sepia", "Gray", "Flip", "Reset"],
            Self::CodeIde => ["Rust", "C", "JS", "Lua"],
            Self::WebBrowserV6 => ["Home", "Bench", "Mutate", "Reset"],
        }
    }
}

fn build_photo_sample() -> Vec<u32> {
    let mut img = vec![0u32; PHOTO_DIM * PHOTO_DIM];
    for y in 0..PHOTO_DIM {
        for x in 0..PHOTO_DIM {
            let sky = y < 18;
            let dx = (x as i32) - 23;
            let dy = (y as i32) - 8;
            let px = if dx * dx + dy * dy <= 16 {
                pack_bgra(255, 214, 72)
            } else if sky {
                let r = (36 + x * 4).min(255) as u8;
                let g = (118 + y * 5).min(255) as u8;
                let b = (210 + (PHOTO_DIM - y)).min(255) as u8;
                pack_bgra(r, g, b)
            } else {
                let peak = 18 + ((x as i32 - 11).abs() / 2);
                if (y as i32) >= peak {
                    let stripe = ((x + y) & 3) as u8 * 8;
                    pack_bgra(38 + stripe, 148 + stripe / 2, 92 + stripe)
                } else {
                    pack_bgra(72, 86, 118)
                }
            };
            img[y * PHOTO_DIM + x] = px;
        }
    }
    img
}

fn web_page_html(url: &str) -> String {
    let safe_url = escape_html(url);
    if url.starts_with("wmos://bench") {
        format!(
            "<html><head><style>\
            body {{ margin: 0; padding: 4px; background-color: #0b1120; color: #f8fafc; font-size: 8px; }}\
            header {{ padding: 4px; margin: 2px; background-color: #1e293b; border-radius: 3px; }}\
            .row {{ display: flex; gap: 5px; padding: 3px; margin: 2px; background-color: #172554; }}\
            button {{ background-color: #0284c7; color: #ffffff; padding: 4px; border-radius: 3px; }}\
            #action-btn {{ background-color: #16a34a; }}\
            .card {{ background-color: #312e81; padding: 5px; margin: 2px; border-radius: 3px; }}\
            </style></head><body>\
            <header id=\"hdr\">Bench {safe_url}</header>\
            <div id=\"toolbar\" class=\"row\">\
            <button id=\"action-btn\">Run</button>\
            <button id=\"tile-btn\">Tiles</button>\
            <button id=\"pcm-btn\">Audio</button>\
            </div>\
            <div id=\"hero-status\" class=\"card\">DirtyRect 98pct Audio 48kHz</div>\
            </body></html>"
        )
    } else {
        format!(
            "<html><head><style>\
            body {{ margin: 0; padding: 4px; background-color: #f1f5f9; color: #0f172a; font-size: 8px; }}\
            header {{ padding: 4px; margin: 2px; background-color: #0f172a; color: #f8fafc; border-radius: 3px; }}\
            .row {{ display: flex; gap: 5px; padding: 3px; margin: 2px; background-color: #e2e8f0; }}\
            button {{ background-color: #2563eb; color: #ffffff; padding: 4px; border-radius: 3px; }}\
            #action-btn {{ background-color: #ea580c; }}\
            #docs-btn {{ background-color: #16a34a; }}\
            .card {{ background-color: #1e3a8a; color: #f8fafc; padding: 5px; margin: 2px; border-radius: 3px; }}\
            </style></head><body>\
            <header id=\"hdr\">{safe_url}</header>\
            <div id=\"toolbar\" class=\"row\">\
            <button id=\"action-btn\">Go</button>\
            <button id=\"docs-btn\">Docs</button>\
            <button id=\"nav-btn\">Sync</button>\
            </div>\
            <div id=\"hero-status\" class=\"card\">WMOS Web Engine v6 Live</div>\
            </body></html>"
        )
    }
}

/// Interactive window host embedding real WMOS Office Suite productivity engines
/// and Web Engine v6 DOM/CSS3/Layout/DisplayList rendering.
#[allow(dead_code)]
pub struct DesktopAppHost {
    active_app: HostedAppKind,
    docs: office_suite::DocsEditor,
    docs_active_block: usize,
    sheets: office_suite::Spreadsheet,
    sheet_cursor: office_suite::CellCoord,
    sheet_input: String,
    sheet_input_dirty: bool,
    mail: office_suite::MailBox,
    mail_folder: office_suite::MailFolder,
    mail_filter: String,
    mail_selected_uid: Option<u64>,
    photo: office_suite::PhotoEditPipeline,
    photo_src: Vec<u32>,
    code_lang: office_suite::CodeLang,
    code_lines: Vec<String>,
    web_url: String,
    web_url_editing: bool,
    web_click_count: u32,
    web_doc: web_engine::DomDocument,
    web_sheet: web_engine::Stylesheet,
    web_styles: Vec<web_engine::ComputedStyle>,
    web_boxes: Vec<web_engine::LayoutBox>,
    web_display_list: Vec<web_engine::DisplayCommand>,
    web_viewport_w: i32,
    web_viewport_h: i32,
    a11y_tree: a11y::A11yTree,
    cached_icon: Vec<u32>,
    dirty_seq: u64,
    last_status: String,
}

#[allow(dead_code)]
impl Default for DesktopAppHost {
    fn default() -> Self {
        Self::new()
    }
}

#[allow(dead_code)]
impl DesktopAppHost {
    /// Initializes all 6 live desktop engines with ready-to-use commercial sample data.
    pub fn new() -> Self {
        let mut docs = office_suite::DocsEditor::new();
        docs.push_heading(1, "WMOS Phase VI Notes");
        let docs_active_block = docs.push_paragraph("Live compositor and office");
        docs.push_bullet("Dirty 32x32 tile blit");
        docs.push_code("rust", "fn ready() -> bool { true }");

        let mut sheets = office_suite::Spreadsheet::new();
        let _ = sheets.set_a1("A1", "10");
        let _ = sheets.set_a1("A2", "20");
        let _ = sheets.set_a1("A3", "30");
        let _ = sheets.set_a1("A4", "40");
        let _ = sheets.set_a1("A5", "50");
        let _ = sheets.set_a1("B1", "=SUM(A1:A5)");
        let _ = sheets.set_a1("B2", "=AVG(A1:A5)");
        let _ = sheets.set_a1("B3", "=MIN(A1:A5)");
        let _ = sheets.set_a1("B4", "=MAX(A1:A5)");
        let _ = sheets.set_a1("B5", "=IF(B1>100,1,0)");
        let sheet_cursor = office_suite::CellCoord::new(0, 1).unwrap_or(office_suite::CellCoord {
            col: 0,
            row: 1,
        });

        let mut mail = office_suite::MailBox::new();
        let first_uid = mail
            .ingest_raw(
                office_suite::MailFolder::Inbox,
                concat!(
                    "From: release@wmos.dev\r\n",
                    "To: eng@wmos.dev\r\n",
                    "Subject: Phase VI HotPath Ready\r\n",
                    "Date: Sat, 19 Dec 2026 19:00:00 +0000\r\n",
                    "Message-ID: <p6-1@wmos.dev>\r\n",
                    "\r\n",
                    "Dirty-rect tiles and audio bridge online."
                ),
            )
            .ok();
        let _ = mail.ingest_raw(
            office_suite::MailFolder::Inbox,
            concat!(
                "From: qa@wmos.dev\r\n",
                "To: eng@wmos.dev\r\n",
                "Subject: Web Engine v6 Pass\r\n",
                "Date: Sat, 19 Dec 2026 19:10:00 +0000\r\n",
                "Message-ID: <p6-2@wmos.dev>\r\n",
                "\r\n",
                "HTML5 layout and DOM bridge verified."
            ),
        );
        let _ = mail.ingest_raw(
            office_suite::MailFolder::Sent,
            concat!(
                "From: eng@wmos.dev\n",
                "To: release@wmos.dev\n",
                "Subject: Re: Phase VI HotPath Ready\n",
                "Date: Sat, 19 Dec 2026 19:15:00 +0000\n",
                "Message-ID: <p6-3@wmos.dev>\n",
                "In-Reply-To: <p6-1@wmos.dev>\n",
                "\n",
                "Confirmed green on stable no_std."
            ),
        );
        let _ = mail.ingest_raw(
            office_suite::MailFolder::Archive,
            concat!(
                "From: ops@wmos.dev\r\n",
                "To: team@wmos.dev\r\n",
                "Subject: Nightly Snapshot Digest\r\n",
                "Date: Sat, 19 Dec 2026 12:00:00 +0000\r\n",
                "Message-ID: <p6-4@wmos.dev>\r\n",
                "\r\n",
                "All snapshots intact."
            ),
        );

        let code_lines = vec![
            String::from("pub fn present(tiles: usize) -> bool {"),
            String::from("    let ok: bool = tiles > 0; // live"),
            String::from("    let tag: str = \"wmos\";"),
            String::from("    ok && tag == \"wmos\""),
            String::from("}"),
        ];

        let web_url = String::from("wmos://home");
        let web_doc = web_engine::DomDocument::parse_html(&web_page_html(&web_url));
        let web_sheet = web_engine::Stylesheet::parse_css(".card { border-radius: 3px; }");

        let mut host = Self {
            active_app: HostedAppKind::Docs,
            docs,
            docs_active_block,
            sheets,
            sheet_cursor,
            sheet_input: String::from("10"),
            sheet_input_dirty: false,
            mail,
            mail_folder: office_suite::MailFolder::Inbox,
            mail_filter: String::new(),
            mail_selected_uid: first_uid,
            photo: office_suite::PhotoEditPipeline::new(),
            photo_src: build_photo_sample(),
            code_lang: office_suite::CodeLang::Rust,
            code_lines,
            web_url,
            web_url_editing: false,
            web_click_count: 0,
            web_doc,
            web_sheet,
            web_styles: Vec::new(),
            web_boxes: Vec::new(),
            web_display_list: Vec::new(),
            web_viewport_w: DEFAULT_WEB_VP_W,
            web_viewport_h: DEFAULT_WEB_VP_H,
            a11y_tree: a11y::A11yTree::new(),
            cached_icon: rasterize_app_icon(HostedAppKind::Docs.icon_svg(), ICON_BG_KEY),
            dirty_seq: 1,
            last_status: String::from("Ready"),
        };
        host.rebuild_web_pipeline();
        host.rebuild_a11y_tree();
        host
    }

    /// Returns the currently active hosted application.
    #[inline]
    pub const fn active_app(&self) -> HostedAppKind {
        self.active_app
    }

    /// Monotonic counter incremented whenever state changes require redraw.
    #[inline]
    pub const fn dirty_seq(&self) -> u64 {
        self.dirty_seq
    }

    /// Returns the live status bar message.
    pub fn last_status(&self) -> &str {
        &self.last_status
    }

    /// Exposes the live Docs engine for inspection.
    pub fn docs(&self) -> &office_suite::DocsEditor {
        &self.docs
    }

    /// Exposes the live Sheets engine for inspection.
    pub fn sheets(&self) -> &office_suite::Spreadsheet {
        &self.sheets
    }

    /// Exposes the live Mail store for inspection.
    pub fn mail(&self) -> &office_suite::MailBox {
        &self.mail
    }

    /// Exposes the live WebV6 DOM document for inspection.
    pub fn web_doc(&self) -> &web_engine::DomDocument {
        &self.web_doc
    }

    /// Switches the active window application, refreshing its cached vector icon and A11y tree.
    pub fn open_app(&mut self, kind: HostedAppKind) {
        self.active_app = kind;
        self.cached_icon = rasterize_app_icon(kind.icon_svg(), ICON_BG_KEY);
        self.last_status = match kind {
            HostedAppKind::Docs => {
                let s = self.docs.stats();
                format!("{}w {}c", s.word_count, s.char_count)
            }
            HostedAppKind::Sheets => self.sheet_status_line(),
            HostedAppKind::Mail => {
                format!(
                    "{} msg ({} unread)",
                    self.mail.list_folder(self.mail_folder).len(),
                    self.mail.unread_count(self.mail_folder)
                )
            }
            HostedAppKind::PhotoStudio => {
                format!(
                    "B:{} C:{}",
                    self.photo.brightness, self.photo.contrast
                )
            }
            HostedAppKind::CodeIde => {
                format!("{}L {}", self.code_lines.len(), code_lang_name(self.code_lang))
            }
            HostedAppKind::WebBrowserV6 => {
                format!("{} boxes", self.web_boxes.len())
            }
        };
        self.rebuild_a11y_tree();
        self.dirty_seq = self.dirty_seq.saturating_add(1);
    }

    /// Updates the Web Engine v6 layout viewport dimensions so hit-testing matches render size.
    pub fn relayout_web(&mut self, viewport_w: i32, viewport_h: i32) {
        self.web_viewport_w = viewport_w.max(64);
        self.web_viewport_h = viewport_h.max(48);
        self.rebuild_web_pipeline();
        self.dirty_seq = self.dirty_seq.saturating_add(1);
    }

    /// Navigates Browser v6 to `url`, rebuilding HTML5 DOM, CSS3 cascade, layout, and display list.
    pub fn navigate_web(&mut self, url: &str) {
        self.web_url = String::from(url.trim());
        if self.web_url.is_empty() {
            self.web_url.push_str("wmos://home");
        }
        self.web_doc = web_engine::DomDocument::parse_html(&web_page_html(&self.web_url));
        self.rebuild_web_pipeline();
        self.last_status = format!("Nav {}", self.web_url);
        self.rebuild_a11y_tree();
        self.dirty_seq = self.dirty_seq.saturating_add(1);
    }

    /// Directly selects a spreadsheet cell and syncs the formula input buffer.
    pub fn select_sheet_cell(&mut self, coord: office_suite::CellCoord) {
        self.sheet_cursor = coord;
        self.sheet_input = String::from(self.sheets.raw_cell(coord).unwrap_or(""));
        self.sheet_input_dirty = false;
        self.last_status = self.sheet_status_line();
        self.dirty_seq = self.dirty_seq.saturating_add(1);
    }

    /// Synthesizes a spoken VoiceOver 48 kHz HDA stereo audio frame for the currently focused A11y widget.
    pub fn announce_focused_audio(&self) -> Option<(usize, u16)> {
        let node = self.a11y_tree.focused()?;
        Some(render_a11y_audio_frame(
            node.role.spoken_name(),
            &node.label,
            &node.value,
        ))
    }

    /// Dispatches a keyboard character directly to the active live app engine.
    pub fn handle_key(&mut self, ch: char) {
        match self.active_app {
            HostedAppKind::Docs => self.handle_docs_key(ch),
            HostedAppKind::Sheets => self.handle_sheets_key(ch),
            HostedAppKind::Mail => self.handle_mail_key(ch),
            HostedAppKind::PhotoStudio => self.handle_photo_key(ch),
            HostedAppKind::CodeIde => self.handle_code_key(ch),
            HostedAppKind::WebBrowserV6 => self.handle_web_key(ch),
        }
        self.dirty_seq = self.dirty_seq.saturating_add(1);
    }

    /// Dispatches a window-relative pointer click, hit-testing titlebar controls, toolbar buttons,
    /// Sheets grid cells, Mail messages, Docs blocks, or Web Engine v6 DOM elements.
    pub fn handle_click(&mut self, rel_x: i32, rel_y: i32) -> Option<String> {
        if rel_x < 0 || rel_y < 0 {
            return None;
        }

        // 1. Titlebar macOS traffic-light hit-tests.
        if rel_y < TITLEBAR_H as i32 {
            let cy = (TITLEBAR_H / 2) as i32;
            if (rel_y - cy).abs() <= 7 {
                if (rel_x - 14).abs() <= 6 {
                    self.last_status = String::from("Close clicked");
                    return Some(String::from("window:close"));
                }
                if (rel_x - 30).abs() <= 6 {
                    self.last_status = String::from("Minimize clicked");
                    return Some(String::from("window:minimize"));
                }
                if (rel_x - 46).abs() <= 6 {
                    self.last_status = String::from("Maximize clicked");
                    return Some(String::from("window:maximize"));
                }
            }
            return None;
        }

        // 2. Context-sensitive toolbar button hit-tests.
        if rel_y >= TITLEBAR_H as i32 && rel_y < CHROME_TOP_H as i32 {
            if rel_y >= TOOLBAR_BTN_Y0 && rel_y < TOOLBAR_BTN_Y0 + TOOLBAR_BTN_H {
                for idx in 0..4i32 {
                    let bx = TOOLBAR_BTN_X0 + idx * (TOOLBAR_BTN_W + TOOLBAR_BTN_GAP);
                    if rel_x >= bx && rel_x < bx + TOOLBAR_BTN_W {
                        let action = self.trigger_toolbar_button(idx as usize);
                        self.dirty_seq = self.dirty_seq.saturating_add(1);
                        self.rebuild_a11y_tree();
                        return Some(action);
                    }
                }
                if self.active_app == HostedAppKind::WebBrowserV6 && rel_x >= 286 {
                    self.web_url_editing = true;
                    self.last_status = String::from("Editing URL");
                    self.dirty_seq = self.dirty_seq.saturating_add(1);
                    return Some(String::from("toolbar:url_bar"));
                }
            }
            return None;
        }

        // 3. Content-area app-specific hit-testing.
        let content_y = CHROME_TOP_H as i32;
        let hit = match self.active_app {
            HostedAppKind::Docs => self.click_docs(rel_y - content_y),
            HostedAppKind::Sheets => self.click_sheets(rel_x - CONTENT_PAD_X, rel_y - content_y),
            HostedAppKind::Mail => self.click_mail(rel_x - CONTENT_PAD_X, rel_y - content_y),
            HostedAppKind::PhotoStudio => {
                self.photo.set_sharpen(!self.photo.sharpen);
                self.last_status = format!("Sharpen {}", self.photo.sharpen);
                Some(String::from("photo:toggle_sharpen"))
            }
            HostedAppKind::CodeIde => {
                let line_rel = rel_y - content_y - 6;
                if line_rel >= 0 {
                    let idx = (line_rel / 14) as usize;
                    if idx < self.code_lines.len() {
                        let diags = office_suite::diagnose_code_line(
                            self.code_lang,
                            idx + 1,
                            &self.code_lines[idx],
                        );
                        self.last_status = format!("L{} ({} diag)", idx + 1, diags.len());
                        Some(format!("ide:line:{}", idx + 1))
                    } else {
                        None
                    }
                } else {
                    None
                }
            }
            HostedAppKind::WebBrowserV6 => {
                self.click_web(rel_x - CONTENT_PAD_X, rel_y - content_y)
            }
        };

        if hit.is_some() {
            self.dirty_seq = self.dirty_seq.saturating_add(1);
            self.rebuild_a11y_tree();
        }
        hit
    }

    /// Renders the complete frosted macOS-style window and active live app surface directly into
    /// a `u32` BGRA framebuffer (`0xFFRR_GGBB` / little-endian `[B, G, R, A]`).
    pub fn render_window_bgra(&self, fb: &mut [u32], w: usize, h: usize) {
        if w == 0 || h == 0 || fb.is_empty() {
            return;
        }
        let eff_h = h.min(fb.len() / w);
        if eff_h == 0 {
            return;
        }
        let accent = self.active_app.accent_rgb();

        // 1. Vibrant desktop backdrop behind frosted chrome so Liquid Glass blur shows depth.
        draw_wallpaper_gradient(fb, w, eff_h, accent);

        // 2. Frosted titlebar & toolbar using `gfx::blur` + cached `gfx::svg` vector icon.
        let top_h = CHROME_TOP_H.min(eff_h);
        blur::apply_liquid_glass(fb, w, 0, 0, w, top_h, 4, ICON_BG_KEY, 196, true);
        if TITLEBAR_H < eff_h {
            fill_rect(fb, w, eff_h, 0, TITLEBAR_H as i32, w as i32, 1, 0x0047_5569);
        }
        if top_h > 0 && top_h < eff_h {
            fill_rect(fb, w, eff_h, 0, top_h as i32, w as i32, 1, 0x0033_4155);
        }

        // macOS traffic lights (close / minimize / maximize).
        let cy = (TITLEBAR_H / 2) as i32;
        fill_circle_aa(fb, w, eff_h, 14, cy, 5, 0x00FF_5F57);
        fill_circle_aa(fb, w, eff_h, 30, cy, 5, 0x00FE_BC2E);
        fill_circle_aa(fb, w, eff_h, 46, cy, 5, 0x0028_C840);

        // Vector SVG icon + shaped bold window title.
        let icon_x = 60usize;
        let icon_y = (TITLEBAR_H.saturating_sub(ICON_SIZE)) / 2;
        blit_keyed_icon(fb, w, eff_h, icon_x, icon_y, &self.cached_icon, ICON_SIZE, ICON_BG_KEY);

        let title = self.active_app.title();
        let title_w = (title.len() * 8) as i32;
        let tx = (((w as i32) - title_w) / 2).max((icon_x + ICON_SIZE + 8) as i32);
        draw_text(
            fb,
            w,
            eff_h,
            tx,
            ((TITLEBAR_H.saturating_sub(8)) / 2) as i32,
            title,
            0x00F8_FAFC,
            700,
            (w as i32).saturating_sub(6),
        );

        // 3. Action toolbar buttons + formula / URL / filter readout.
        let labels = self.active_app.toolbar_labels();
        for (idx, label) in labels.iter().enumerate() {
            let bx = TOOLBAR_BTN_X0 + (idx as i32) * (TOOLBAR_BTN_W + TOOLBAR_BTN_GAP);
            if bx + TOOLBAR_BTN_W >= w as i32 {
                break;
            }
            let bg = if idx == 0 { accent } else { 0x0033_4155 };
            fill_rect(fb, w, eff_h, bx, TOOLBAR_BTN_Y0, TOOLBAR_BTN_W, TOOLBAR_BTN_H, bg);
            stroke_rect(fb, w, eff_h, bx, TOOLBAR_BTN_Y0, TOOLBAR_BTN_W, TOOLBAR_BTN_H, 0x0064_748B);
            draw_text(
                fb,
                w,
                eff_h,
                bx + 6,
                TOOLBAR_BTN_Y0 + 6,
                label,
                0x00F8_FAFC,
                600,
                bx + TOOLBAR_BTN_W - 2,
            );
        }

        // 4. Right-hand toolbar context box (formula bar / URL bar / Mail filter).
        let bar_x = TOOLBAR_BTN_X0 + 4 * (TOOLBAR_BTN_W + TOOLBAR_BTN_GAP) + 4;
        if bar_x + 24 < w as i32 {
            let bar_w = (w as i32) - bar_x - 8;
            fill_rect(fb, w, eff_h, bar_x, TOOLBAR_BTN_Y0, bar_w, TOOLBAR_BTN_H, 0x000F_172A);
            stroke_rect(fb, w, eff_h, bar_x, TOOLBAR_BTN_Y0, bar_w, TOOLBAR_BTN_H, accent);
            let ctx_text = match self.active_app {
                HostedAppKind::Sheets => {
                    format!("{}:{}", self.sheet_cursor.to_a1(), self.sheet_input)
                }
                HostedAppKind::WebBrowserV6 => self.web_url.clone(),
                HostedAppKind::Mail => {
                    if self.mail_filter.is_empty() {
                        String::from("filter...")
                    } else {
                        self.mail_filter.clone()
                    }
                }
                _ => String::from(self.active_app.app_id()),
            };
            draw_text(
                fb,
                w,
                eff_h,
                bar_x + 4,
                TOOLBAR_BTN_Y0 + 6,
                &ctx_text,
                0x00E2_E8F0,
                400,
                bar_x + bar_w - 2,
            );
        }

        // 5. Active application body surface.
        let body_y = CHROME_TOP_H as i32;
        let body_h = (eff_h as i32).saturating_sub(body_y + STATUSBAR_H as i32);
        if body_h > 4 {
            match self.active_app {
                HostedAppKind::Docs => self.render_docs(fb, w, eff_h, body_y, body_h),
                HostedAppKind::Sheets => self.render_sheets(fb, w, eff_h, body_y, body_h),
                HostedAppKind::Mail => self.render_mail(fb, w, eff_h, body_y, body_h),
                HostedAppKind::PhotoStudio => self.render_photo(fb, w, eff_h, body_y, body_h),
                HostedAppKind::CodeIde => self.render_code_ide(fb, w, eff_h, body_y, body_h),
                HostedAppKind::WebBrowserV6 => self.render_web_v6(fb, w, eff_h, body_y, body_h),
            }
        }

        // 6. Frosted bottom status bar + color emoji status badge.
        if eff_h > STATUSBAR_H {
            let sy = eff_h - STATUSBAR_H;
            fill_rect_alpha(fb, w, eff_h, 0, sy as i32, w as i32, STATUSBAR_H as i32, 0x000F_172A, 224);
            fill_rect(fb, w, eff_h, 0, sy as i32, w as i32, 1, 0x0033_4155);
            let _ = richtext::render_color_emoji('\u{2705}', fb, w, 6, sy + 2);
            let spec_name = office_suite::find_catalog_app(self.active_app.app_id())
                .map(|s| s.name)
                .unwrap_or(self.active_app.title());
            let footer = format!("{} | {}", spec_name, self.last_status);
            draw_text(
                fb,
                w,
                eff_h,
                26,
                (sy + 6) as i32,
                &footer,
                0x00CB_D5E1,
                400,
                (w as i32).saturating_sub(6),
            );
        }

        // Crisp outer window border.
        stroke_rect(fb, w, eff_h, 0, 0, w as i32, eff_h as i32, 0x0094_A3B8);
    }

    // ---- Key handlers ----

    fn handle_docs_key(&mut self, ch: char) {
        if self.docs.blocks().is_empty() {
            self.docs_active_block = self.docs.push_paragraph("");
        }
        let idx = self.docs_active_block.min(self.docs.blocks().len() - 1);
        match ch {
            '\x08' | '\x7f' => {
                let updated = match &self.docs.blocks()[idx] {
                    office_suite::DocBlock::Heading { level, text } => {
                        let mut t = text.clone();
                        t.pop();
                        office_suite::DocBlock::Heading {
                            level: *level,
                            text: t,
                        }
                    }
                    office_suite::DocBlock::Paragraph { text } => {
                        let mut t = text.clone();
                        t.pop();
                        office_suite::DocBlock::Paragraph { text: t }
                    }
                    office_suite::DocBlock::Bullet { text } => {
                        let mut t = text.clone();
                        t.pop();
                        office_suite::DocBlock::Bullet { text: t }
                    }
                    office_suite::DocBlock::Code { language, code } => {
                        let mut c = code.clone();
                        c.pop();
                        office_suite::DocBlock::Code {
                            language: language.clone(),
                            code: c,
                        }
                    }
                };
                let _ = self.docs.update_block(idx, updated);
            }
            '\n' | '\r' => {
                self.docs_active_block = self.docs.push_paragraph("");
            }
            c if c >= ' ' && c != '\x7f' => {
                let updated = match &self.docs.blocks()[idx] {
                    office_suite::DocBlock::Heading { level, text } => {
                        let mut t = text.clone();
                        t.push(c);
                        office_suite::DocBlock::Heading {
                            level: *level,
                            text: t,
                        }
                    }
                    office_suite::DocBlock::Paragraph { text } => {
                        let mut t = text.clone();
                        t.push(c);
                        office_suite::DocBlock::Paragraph { text: t }
                    }
                    office_suite::DocBlock::Bullet { text } => {
                        let mut t = text.clone();
                        t.push(c);
                        office_suite::DocBlock::Bullet { text: t }
                    }
                    office_suite::DocBlock::Code { language, code } => {
                        let mut c_str = code.clone();
                        c_str.push(c);
                        office_suite::DocBlock::Code {
                            language: language.clone(),
                            code: c_str,
                        }
                    }
                };
                let _ = self.docs.update_block(idx, updated);
            }
            _ => return,
        }
        let s = self.docs.stats();
        self.last_status = format!("{}w {}c", s.word_count, s.char_count);
    }

    fn handle_sheets_key(&mut self, ch: char) {
        match ch {
            '\t' => {
                let next_col = (self.sheet_cursor.col + 1) % 6;
                if let Some(c) = office_suite::CellCoord::new(next_col, self.sheet_cursor.row) {
                    self.select_sheet_cell(c);
                }
                return;
            }
            '\x08' | '\x7f' => {
                self.sheet_input.pop();
                self.sheet_input_dirty = true;
                self.sheets.set_cell(self.sheet_cursor, &self.sheet_input);
            }
            '\n' | '\r' => {
                self.sheets.set_cell(self.sheet_cursor, &self.sheet_input);
                let next_row = (self.sheet_cursor.row + 1).min(SHEET_VISIBLE_ROWS as u16);
                if let Some(c) = office_suite::CellCoord::new(self.sheet_cursor.col, next_row) {
                    self.sheet_cursor = c;
                    self.sheet_input = String::from(self.sheets.raw_cell(c).unwrap_or(""));
                }
                self.sheet_input_dirty = false;
            }
            c if c >= ' ' && c != '\x7f' => {
                if !self.sheet_input_dirty {
                    self.sheet_input.clear();
                    self.sheet_input_dirty = true;
                }
                self.sheet_input.push(c);
                self.sheets.set_cell(self.sheet_cursor, &self.sheet_input);
            }
            _ => return,
        }
        self.last_status = self.sheet_status_line();
    }

    fn handle_mail_key(&mut self, ch: char) {
        match ch {
            '\x08' | '\x7f' => {
                self.mail_filter.pop();
            }
            '\n' | '\r' => {
                if let Some(first_uid) = self.filtered_mail_uids().first().copied() {
                    self.mail_selected_uid = Some(first_uid);
                    self.mail.mark_read(first_uid, true);
                }
            }
            c if c >= ' ' && c != '\x7f' => {
                self.mail_filter.push(c);
            }
            _ => return,
        }
        let matches = self.filtered_mail_uids().len();
        self.last_status = format!("Filter '{}': {} hits", self.mail_filter, matches);
    }

    fn handle_photo_key(&mut self, ch: char) {
        match ch {
            '+' | '=' => {
                let next = self.photo.brightness.saturating_add(10);
                self.photo.set_brightness(next);
            }
            '-' | '_' => {
                let next = self.photo.brightness.saturating_sub(10);
                self.photo.set_brightness(next);
            }
            'c' | 'C' => {
                let next = self.photo.contrast.saturating_add(15);
                self.photo.set_contrast(if next > 60 { -30 } else { next });
            }
            's' | 'S' => {
                self.photo.set_sepia(!self.photo.sepia);
            }
            'g' | 'G' => {
                self.photo.set_grayscale(!self.photo.grayscale);
            }
            'h' | 'H' => {
                self.photo.set_sharpen(!self.photo.sharpen);
            }
            'f' | 'F' => {
                self.photo.set_flip_horizontal(!self.photo.flip_horizontal);
            }
            'r' | 'R' => {
                self.photo.reset();
            }
            _ => return,
        }
        self.last_status = format!(
            "B:{} C:{} S:{} G:{}",
            self.photo.brightness, self.photo.contrast, self.photo.sepia, self.photo.grayscale
        );
    }

    fn handle_code_key(&mut self, ch: char) {
        if self.code_lines.is_empty() {
            self.code_lines.push(String::new());
        }
        match ch {
            '\x08' | '\x7f' => {
                if let Some(last) = self.code_lines.last_mut() {
                    if last.pop().is_none() && self.code_lines.len() > 1 {
                        self.code_lines.pop();
                    }
                }
            }
            '\n' | '\r' => {
                if self.code_lines.len() < 32 {
                    self.code_lines.push(String::new());
                }
            }
            c if c >= ' ' && c != '\x7f' => {
                if let Some(last) = self.code_lines.last_mut() {
                    last.push(c);
                }
            }
            _ => return,
        }
        let diag_count: usize = self
            .code_lines
            .iter()
            .enumerate()
            .map(|(i, line)| office_suite::diagnose_code_line(self.code_lang, i + 1, line).len())
            .sum();
        self.last_status = format!(
            "{}L {} {} diag",
            self.code_lines.len(),
            code_lang_name(self.code_lang),
            diag_count
        );
    }

    fn handle_web_key(&mut self, ch: char) {
        match ch {
            '\x08' | '\x7f' => {
                self.web_url.pop();
                self.mutate_web_status(&format!("URL: {}", self.web_url));
            }
            '\n' | '\r' => {
                self.web_url_editing = false;
                let target = self.web_url.clone();
                self.navigate_web(&target);
            }
            c if c >= ' ' && c != '\x7f' => {
                self.web_url.push(c);
                let live_label = format!("URL: {}", self.web_url);
                self.mutate_web_status(&live_label);
            }
            _ => {}
        }
    }

    // ---- Click helpers ----

    fn trigger_toolbar_button(&mut self, idx: usize) -> String {
        match self.active_app {
            HostedAppKind::Docs => match idx {
                0 => {
                    let ok = self.docs.undo();
                    if self.docs_active_block >= self.docs.blocks().len() {
                        self.docs_active_block = self.docs.blocks().len().saturating_sub(1);
                    }
                    self.last_status = String::from(if ok { "Undone" } else { "Nothing to undo" });
                    String::from("toolbar:undo")
                }
                1 => {
                    let ok = self.docs.redo();
                    self.last_status = String::from(if ok { "Redone" } else { "Nothing to redo" });
                    String::from("toolbar:redo")
                }
                2 => {
                    self.docs_active_block = self.docs.push_heading(2, "New Section");
                    self.last_status = String::from("Added heading");
                    String::from("toolbar:heading")
                }
                _ => {
                    self.docs_active_block = self.docs.push_bullet("Key point");
                    self.last_status = String::from("Added bullet");
                    String::from("toolbar:bullet")
                }
            },
            HostedAppKind::Sheets => match idx {
                0 => {
                    if let Some(c) = office_suite::CellCoord::new(0, 1) {
                        self.select_sheet_cell(c);
                    }
                    String::from("toolbar:cell_a1")
                }
                1 => {
                    if let Some(c) = office_suite::CellCoord::new(1, 1) {
                        self.select_sheet_cell(c);
                    }
                    String::from("toolbar:cell_b1")
                }
                2 => {
                    let _ = self.sheets.set_a1("B1", "=SUM(A1:A5)");
                    self.last_status = self.sheet_status_line();
                    String::from("toolbar:sum")
                }
                _ => {
                    let _ = self.sheets.set_a1("A1", "10");
                    let _ = self.sheets.set_a1("B1", "=SUM(A1:A5)");
                    self.select_sheet_cell(office_suite::CellCoord { col: 0, row: 1 });
                    String::from("toolbar:reset")
                }
            },
            HostedAppKind::Mail => match idx {
                0 => {
                    self.mail_folder = office_suite::MailFolder::Inbox;
                    self.last_status = format!("Inbox: {}", self.mail.list_folder(self.mail_folder).len());
                    String::from("toolbar:inbox")
                }
                1 => {
                    self.mail_folder = office_suite::MailFolder::Sent;
                    self.last_status = format!("Sent: {}", self.mail.list_folder(self.mail_folder).len());
                    String::from("toolbar:sent")
                }
                2 => {
                    self.mail_folder = office_suite::MailFolder::Archive;
                    self.last_status = format!("Archive: {}", self.mail.list_folder(self.mail_folder).len());
                    String::from("toolbar:archive")
                }
                _ => {
                    self.mail_filter.clear();
                    self.last_status = String::from("Filter cleared");
                    String::from("toolbar:clear_filter")
                }
            },
            HostedAppKind::PhotoStudio => match idx {
                0 => {
                    self.photo.set_sepia(!self.photo.sepia);
                    self.last_status = format!("Sepia {}", self.photo.sepia);
                    String::from("toolbar:sepia")
                }
                1 => {
                    self.photo.set_grayscale(!self.photo.grayscale);
                    self.last_status = format!("Gray {}", self.photo.grayscale);
                    String::from("toolbar:gray")
                }
                2 => {
                    self.photo.set_flip_horizontal(!self.photo.flip_horizontal);
                    self.last_status = format!("Flip {}", self.photo.flip_horizontal);
                    String::from("toolbar:flip")
                }
                _ => {
                    self.photo.reset();
                    self.last_status = String::from("Photo reset");
                    String::from("toolbar:reset")
                }
            },
            HostedAppKind::CodeIde => {
                self.code_lang = match idx {
                    0 => office_suite::CodeLang::Rust,
                    1 => office_suite::CodeLang::C,
                    2 => office_suite::CodeLang::JavaScript,
                    _ => office_suite::CodeLang::Lua,
                };
                self.last_status = format!("Lang {}", code_lang_name(self.code_lang));
                format!("toolbar:lang_{}", code_lang_name(self.code_lang))
            }
            HostedAppKind::WebBrowserV6 => match idx {
                0 => {
                    self.navigate_web("wmos://home");
                    String::from("toolbar:home")
                }
                1 => {
                    self.navigate_web("wmos://bench");
                    String::from("toolbar:bench")
                }
                2 => {
                    self.web_click_count = self.web_click_count.saturating_add(1);
                    let msg = format!("DOM Mutated #{}", self.web_click_count);
                    self.mutate_web_status(&msg);
                    String::from("toolbar:mutate")
                }
                _ => {
                    self.web_click_count = 0;
                    self.navigate_web("wmos://home");
                    String::from("toolbar:reset")
                }
            },
        }
    }

    fn click_docs(&mut self, local_y: i32) -> Option<String> {
        if local_y < 8 {
            return None;
        }
        let idx = ((local_y - 8) / 20) as usize;
        if idx < self.docs.blocks().len() {
            self.docs_active_block = idx;
            self.last_status = format!("Block #{}", idx + 1);
            Some(format!("docs:block:{}", idx))
        } else {
            None
        }
    }

    fn click_sheets(&mut self, local_x: i32, local_y: i32) -> Option<String> {
        let gx = local_x - SHEET_ROW_HDR_W;
        let gy = local_y - 4 - SHEET_COL_HDR_H;
        if gx < 0 || gy < 0 {
            return None;
        }
        let col = (gx / SHEET_COL_W) as usize;
        let row = (gy / SHEET_ROW_H) as usize + 1;
        if col <= 25 && (1..=99).contains(&row) {
            let coord = office_suite::CellCoord::new(col as u8, row as u16)?;
            self.select_sheet_cell(coord);
            Some(format!("sheet:cell:{}", coord.to_a1()))
        } else {
            None
        }
    }

    fn click_mail(&mut self, local_x: i32, local_y: i32) -> Option<String> {
        if local_x < 0 || local_y < 6 {
            return None;
        }
        let row = ((local_y - 6) / 24) as usize;
        let uids = self.filtered_mail_uids();
        let uid = uids.get(row).copied()?;
        self.mail_selected_uid = Some(uid);
        self.mail.mark_read(uid, true);
        self.last_status = format!("Selected mail #{}", uid);
        Some(format!("mail:msg:{}", uid))
    }

    fn click_web(&mut self, local_x: i32, local_y: i32) -> Option<String> {
        if local_x < 0 || local_y < 0 {
            return None;
        }
        let nid = web_engine::hit_test(&self.web_boxes, local_x, local_y)?;
        let label = match self.web_doc.nodes.get(nid).map(|n| &n.kind) {
            Some(web_engine::DomNodeKind::Element { tag, id, .. }) => {
                if !id.is_empty() {
                    format!("#{}", id)
                } else {
                    tag.clone()
                }
            }
            _ => String::from("node"),
        };
        self.web_click_count = self.web_click_count.saturating_add(1);
        let ops = [
            web_engine::DomBridgeOp::SetText {
                id: String::from("hero-status"),
                text: format!("Clicked {} ({})", label, self.web_click_count),
            },
            web_engine::DomBridgeOp::SetStyle {
                id: String::from("hero-status"),
                decl: String::from("background-color: #065f46;"),
            },
        ];
        let _ = web_engine::apply_js_mutations(&mut self.web_doc, &ops);
        self.rebuild_web_pipeline();
        self.last_status = format!("Hit {}", label);
        Some(format!("web:node:{}:{}", nid, label))
    }

    // ---- Internal engine helpers ----

    fn filtered_mail_uids(&self) -> Vec<u64> {
        if self.mail_filter.is_empty() {
            self.mail
                .list_folder(self.mail_folder)
                .into_iter()
                .map(|m| m.uid)
                .collect()
        } else {
            self.mail
                .search_subject(&self.mail_filter)
                .into_iter()
                .map(|m| m.uid)
                .collect()
        }
    }

    fn sheet_status_line(&self) -> String {
        let sum_str = match self.sheets.eval_a1("B1") {
            Ok(v) => office_suite::format_fixed100(v),
            Err(e) => String::from(e),
        };
        format!("{} B1={}", self.sheet_cursor.to_a1(), sum_str)
    }

    fn mutate_web_status(&mut self, msg: &str) {
        let ops = [web_engine::DomBridgeOp::SetText {
            id: String::from("hero-status"),
            text: String::from(msg),
        }];
        let _ = web_engine::apply_js_mutations(&mut self.web_doc, &ops);
        self.rebuild_web_pipeline();
        self.last_status = String::from(msg);
    }

    fn rebuild_web_pipeline(&mut self) {
        self.web_styles = web_engine::compute_styles(&self.web_doc, &self.web_sheet);
        self.web_boxes = web_engine::compute_layout(
            &self.web_doc,
            &self.web_styles,
            self.web_viewport_w,
            self.web_viewport_h,
        );
        self.web_display_list = web_engine::build_display_list(&self.web_doc, &self.web_boxes);
    }

    fn rebuild_a11y_tree(&mut self) {
        self.a11y_tree.clear();
        let _ = self.a11y_tree.push_node(
            a11y::A11yRole::Window,
            self.active_app.title(),
            "",
            0,
            0,
            self.web_viewport_w.max(320) as u32,
            240,
            true,
        );
        let labels = self.active_app.toolbar_labels();
        let mut first_btn = 0u32;
        for (idx, label) in labels.iter().enumerate() {
            let bx = TOOLBAR_BTN_X0 + (idx as i32) * (TOOLBAR_BTN_W + TOOLBAR_BTN_GAP);
            let id = self.a11y_tree.push_node(
                a11y::A11yRole::Button,
                label,
                if idx == 0 { "Active" } else { "Ready" },
                bx,
                TOOLBAR_BTN_Y0,
                TOOLBAR_BTN_W as u32,
                TOOLBAR_BTN_H as u32,
                true,
            );
            if idx == 0 {
                first_btn = id;
            }
        }
        if first_btn != 0 {
            let _ = self.a11y_tree.set_focus(first_btn);
        }
    }

    // ---- App renderers ----

    fn render_docs(&self, fb: &mut [u32], w: usize, h: usize, y0: i32, body_h: i32) {
        let pad = CONTENT_PAD_X;
        let card_w = (w as i32).saturating_sub(pad * 2);
        fill_rect(fb, w, h, pad, y0 + 4, card_w, body_h - 8, 0x00FF_FFFF);
        stroke_rect(fb, w, h, pad, y0 + 4, card_w, body_h - 8, 0x00CB_D5E1);
        let mut cy = y0 + 10;
        let max_y = y0 + body_h - 8;
        let max_x = pad + card_w - 6;

        for (idx, block) in self.docs.blocks().iter().enumerate() {
            if cy + 12 > max_y {
                break;
            }
            if idx == self.docs_active_block {
                fill_rect(fb, w, h, pad + 3, cy - 2, card_w - 6, 16, 0x00EF_F6FF);
            }
            match block {
                office_suite::DocBlock::Heading { text, .. } => {
                    draw_text(fb, w, h, pad + 8, cy, text, 0x001E_3A8A, 700, max_x);
                    fill_rect(fb, w, h, pad + 8, cy + 11, (card_w - 20).max(0), 1, 0x00BF_DBFE);
                }
                office_suite::DocBlock::Paragraph { text } => {
                    draw_text(fb, w, h, pad + 8, cy, text, 0x001E_293B, 400, max_x);
                }
                office_suite::DocBlock::Bullet { text } => {
                    fill_circle_aa(fb, w, h, pad + 11, cy + 4, 2, 0x0025_63EB);
                    draw_text(fb, w, h, pad + 18, cy, text, 0x0033_4155, 400, max_x);
                }
                office_suite::DocBlock::Code { code, .. } => {
                    fill_rect(fb, w, h, pad + 8, cy - 1, (card_w - 16).max(0), 13, 0x000F_172A);
                    draw_text(fb, w, h, pad + 12, cy + 1, code, 0x004A_DE80, 400, max_x);
                }
            }
            cy = cy.saturating_add(20);
        }
    }

    fn render_sheets(&self, fb: &mut [u32], w: usize, h: usize, y0: i32, body_h: i32) {
        let gx0 = CONTENT_PAD_X;
        let gy0 = y0 + 4;
        let grid_w = (w as i32).saturating_sub(gx0 * 2);
        let grid_h = body_h.saturating_sub(8);
        fill_rect(fb, w, h, gx0, gy0, grid_w, grid_h, 0x00FF_FFFF);

        let vis_cols = (((grid_w - SHEET_ROW_HDR_W).max(0)) / SHEET_COL_W)
            .clamp(1, 8) as usize;
        let vis_rows = (((grid_h - SHEET_COL_HDR_H).max(0)) / SHEET_ROW_H)
            .clamp(1, SHEET_VISIBLE_ROWS as i32) as usize;

        // Column header strip.
        fill_rect(fb, w, h, gx0, gy0, grid_w, SHEET_COL_HDR_H, 0x00F1_F5F9);
        for c in 0..vis_cols {
            let cx = gx0 + SHEET_ROW_HDR_W + (c as i32) * SHEET_COL_W;
            let hdr = format!("{}", (b'A' + c as u8) as char);
            draw_text(fb, w, h, cx + 28, gy0 + 4, &hdr, 0x0033_4155, 700, cx + SHEET_COL_W);
            fill_rect(fb, w, h, cx, gy0, 1, grid_h, 0x00CB_D5E1);
        }

        // Data rows with live evaluated formula values.
        for r in 0..vis_rows {
            let ry = gy0 + SHEET_COL_HDR_H + (r as i32) * SHEET_ROW_H;
            let row_num = (r + 1) as u16;
            fill_rect(fb, w, h, gx0, ry, SHEET_ROW_HDR_W, SHEET_ROW_H, 0x00F1_F5F9);
            fill_rect(fb, w, h, gx0, ry, grid_w, 1, 0x00E2_E8F0);
            let r_label = format!("{}", row_num);
            draw_text(fb, w, h, gx0 + 8, ry + 4, &r_label, 0x0047_5569, 600, gx0 + SHEET_ROW_HDR_W);

            for c in 0..vis_cols {
                let cx = gx0 + SHEET_ROW_HDR_W + (c as i32) * SHEET_COL_W;
                let coord = office_suite::CellCoord {
                    col: c as u8,
                    row: row_num,
                };
                if let Some(raw) = self.sheets.raw_cell(coord) {
                    let is_formula = raw.starts_with('=');
                    let (disp, col_rgb) = match self.sheets.eval_cell(coord) {
                        Ok(val) => (
                            office_suite::format_fixed100(val),
                            if is_formula { 0x0015_803D } else { 0x000F_172A },
                        ),
                        Err(_) => (String::from("#ERR"), 0x00DC_2626),
                    };
                    if is_formula {
                        fill_rect(fb, w, h, cx + 1, ry + 1, SHEET_COL_W - 2, SHEET_ROW_H - 2, 0x00F0_FDF4);
                    }
                    draw_text(fb, w, h, cx + 4, ry + 4, &disp, col_rgb, 400, cx + SHEET_COL_W - 2);
                }
                if coord == self.sheet_cursor {
                    stroke_rect(fb, w, h, cx, ry, SHEET_COL_W, SHEET_ROW_H, 0x0025_63EB);
                }
            }
        }
        stroke_rect(fb, w, h, gx0, gy0, grid_w, grid_h, 0x0094_A3B8);
    }

    fn render_mail(&self, fb: &mut [u32], w: usize, h: usize, y0: i32, body_h: i32) {
        let pad = CONTENT_PAD_X;
        let total_w = (w as i32).saturating_sub(pad * 2);
        let list_w = (total_w * 48) / 100;
        let pane_h = body_h.saturating_sub(8);
        fill_rect(fb, w, h, pad, y0 + 4, list_w, pane_h, 0x00F8_FAFC);
        fill_rect(fb, w, h, pad + list_w + 4, y0 + 4, total_w - list_w - 4, pane_h, 0x00FF_FFFF);
        stroke_rect(fb, w, h, pad, y0 + 4, list_w, pane_h, 0x00CB_D5E1);
        stroke_rect(fb, w, h, pad + list_w + 4, y0 + 4, total_w - list_w - 4, pane_h, 0x00CB_D5E1);

        let uids = self.filtered_mail_uids();
        let mut cy = y0 + 8;
        for &uid in uids.iter().take(4) {
            let Some(msg) = self.mail.get(uid) else {
                continue;
            };
            if cy + 20 > y0 + body_h - 6 {
                break;
            }
            if Some(uid) == self.mail_selected_uid {
                fill_rect(fb, w, h, pad + 2, cy - 2, list_w - 4, 22, 0x00DB_EAFE);
            }
            if !msg.read {
                fill_circle_aa(fb, w, h, pad + 7, cy + 7, 2, 0x0002_84C7);
            }
            draw_text(fb, w, h, pad + 13, cy, &msg.subject, 0x000F_172A, 600, pad + list_w - 4);
            draw_text(fb, w, h, pad + 13, cy + 10, &msg.from, 0x0064_748B, 400, pad + list_w - 4);
            cy = cy.saturating_add(24);
        }

        let rx = pad + list_w + 10;
        let rmax = pad + total_w - 4;
        if let Some(uid) = self.mail_selected_uid {
            if let Some(msg) = self.mail.get(uid) {
                draw_text(fb, w, h, rx, y0 + 10, &msg.subject, 0x000F_172A, 700, rmax);
                draw_text(fb, w, h, rx, y0 + 24, &msg.from, 0x0002_84C7, 400, rmax);
                fill_rect(fb, w, h, rx, y0 + 36, (rmax - rx).max(0), 1, 0x00E2_E8F0);
                draw_text(fb, w, h, rx, y0 + 44, &msg.body, 0x0033_4155, 400, rmax);
            }
        }
    }

    fn render_photo(&self, fb: &mut [u32], w: usize, h: usize, y0: i32, body_h: i32) {
        let pad = CONTENT_PAD_X;
        let card_w = (w as i32).saturating_sub(pad * 2);
        fill_rect(fb, w, h, pad, y0 + 4, card_w, body_h - 8, 0x001E_1B4B);
        stroke_rect(fb, w, h, pad, y0 + 4, card_w, body_h - 8, 0x00C0_26D3);

        let filtered = self
            .photo
            .apply(&self.photo_src, PHOTO_DIM, PHOTO_DIM)
            .unwrap_or_else(|_| self.photo_src.clone());
        let side = ((card_w - 36) / 2).min(body_h - 32).max(24) as usize;
        let ox = (pad + 10) as usize;
        let fx = ox + side + 16;
        let py = (y0 + 18) as usize;
        draw_text(fb, w, h, ox as i32, y0 + 8, "Original", 0x00E2_E8F0, 600, (ox + side) as i32);
        draw_text(fb, w, h, fx as i32, y0 + 8, "Filtered", 0x00F5_D0FE, 600, (fx + side) as i32);
        draw_scaled_argb(fb, w, h, ox, py, side, side, &self.photo_src, PHOTO_DIM, PHOTO_DIM);
        draw_scaled_argb(fb, w, h, fx, py, side, side, &filtered, PHOTO_DIM, PHOTO_DIM);
        stroke_rect(fb, w, h, ox as i32, py as i32, side as i32, side as i32, 0x0094_A3B8);
        stroke_rect(fb, w, h, fx as i32, py as i32, side as i32, side as i32, 0x00E8_79F9);
    }

    fn render_code_ide(&self, fb: &mut [u32], w: usize, h: usize, y0: i32, body_h: i32) {
        let pad = CONTENT_PAD_X;
        let ed_w = (w as i32).saturating_sub(pad * 2);
        let ed_h = body_h.saturating_sub(8);
        fill_rect(fb, w, h, pad, y0 + 4, ed_w, ed_h, 0x000F_172A);
        fill_rect(fb, w, h, pad, y0 + 4, 24, ed_h, 0x001E_293B);
        stroke_rect(fb, w, h, pad, y0 + 4, ed_w, ed_h, 0x0033_4155);

        let mut cy = y0 + 10;
        let max_y = y0 + body_h - 8;
        let max_x = pad + ed_w - 6;
        for (i, line) in self.code_lines.iter().enumerate() {
            if cy + 12 > max_y {
                break;
            }
            let num = format!("{:2}", i + 1);
            draw_text(fb, w, h, pad + 3, cy, &num, 0x0064_748B, 400, pad + 22);
            let toks = office_suite::tokenize_code_line(self.code_lang, line);
            for tok in toks {
                let col = match tok.kind {
                    office_suite::CodeTokenKind::Keyword => 0x00C0_84FC,
                    office_suite::CodeTokenKind::Type => 0x0038_BDF8,
                    office_suite::CodeTokenKind::StringLit => 0x004A_DE80,
                    office_suite::CodeTokenKind::Comment => 0x0064_748B,
                    office_suite::CodeTokenKind::Number => 0x00FB_BF24,
                    office_suite::CodeTokenKind::Identifier => 0x00E2_E8F0,
                    office_suite::CodeTokenKind::Operator => 0x00F4_72B6,
                    office_suite::CodeTokenKind::Punctuation => 0x0094_A3B8,
                };
                if tok.end <= line.len() && tok.start < tok.end {
                    let tx = pad + 28 + (tok.start as i32) * 7;
                    draw_text(fb, w, h, tx, cy, &line[tok.start..tok.end], col, 400, max_x);
                }
            }
            let diags = office_suite::diagnose_code_line(self.code_lang, i + 1, line);
            if !diags.is_empty() {
                fill_rect(fb, w, h, pad + 28, cy + 10, (ed_w - 34).max(0), 2, 0x00EF_4444);
            }
            cy = cy.saturating_add(14);
        }
    }

    fn render_web_v6(&self, fb: &mut [u32], w: usize, h: usize, y0: i32, body_h: i32) {
        let pad = CONTENT_PAD_X as usize;
        let vw = w.saturating_sub(pad * 2);
        let vh = (body_h.saturating_sub(6)).max(0) as usize;
        if vw == 0 || vh == 0 {
            return;
        }
        let mut view_fb = vec![0xFFFF_FFFFu32; vw.saturating_mul(vh)];
        if (vw as i32) == self.web_viewport_w && (vh as i32) == self.web_viewport_h {
            let _ = web_engine::rasterize_display_list(&self.web_display_list, &mut view_fb, vw, vh);
        } else {
            let boxes = web_engine::compute_layout(&self.web_doc, &self.web_styles, vw as i32, vh as i32);
            let cmds = web_engine::build_display_list(&self.web_doc, &boxes);
            let _ = web_engine::rasterize_display_list(&cmds, &mut view_fb, vw, vh);
        }

        let dst_y0 = y0.max(0) as usize;
        let copy_h = vh.min(h.saturating_sub(dst_y0));
        for ry in 0..copy_h {
            let dst_off = (dst_y0 + ry) * w + pad;
            let src_off = ry * vw;
            if dst_off + vw <= fb.len() && src_off + vw <= view_fb.len() {
                fb[dst_off..dst_off + vw].copy_from_slice(&view_fb[src_off..src_off + vw]);
            }
        }
        stroke_rect(fb, w, h, pad as i32, dst_y0 as i32, vw as i32, copy_h as i32, 0x0094_A3B8);
    }
}

const fn code_lang_name(lang: office_suite::CodeLang) -> &'static str {
    match lang {
        office_suite::CodeLang::Rust => "Rust",
        office_suite::CodeLang::C => "C",
        office_suite::CodeLang::JavaScript => "JS",
        office_suite::CodeLang::Lua => "Lua",
    }
}

// ============================================================================
// 3. Live VoiceOver A11y -> TTS -> 48 kHz CoreAudio Spatial Stereo HDA Bridge
// ============================================================================

/// Resamples signed 16-bit mono PCM from 16 kHz to 48 kHz using exact 3x pure-integer
/// linear interpolation suitable for Intel HDA DMA ring submission.
fn resample_mono_16k_to_48k(mono_16k: &[i16]) -> Vec<i16> {
    if mono_16k.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(mono_16k.len().saturating_mul(3));
    for i in 0..mono_16k.len() {
        let s0 = mono_16k[i] as i32;
        let s1 = if i + 1 < mono_16k.len() {
            mono_16k[i + 1] as i32
        } else {
            s0
        };
        out.push(s0 as i16);
        out.push(((s0 * 2 + s1) / 3) as i16);
        out.push(((s0 + s1 * 2) / 3) as i16);
    }
    out
}

/// Synthesizes a VoiceOver accessibility announcement into interleaved 48 kHz stereo PCM
/// routed through `CoreAudioGraph` (headphone spatial crossfeed, Q14 3-band EQ, soft peak limiter).
#[allow(dead_code)]
pub fn synthesize_a11y_hda_stereo(role: &str, label: &str, value: &str) -> (Vec<i16>, u16) {
    let mono_16k = tts::speak_a11y_announcement(role, label, value);
    if mono_16k.is_empty() {
        return (Vec::new(), 0);
    }
    let mono_48k = resample_mono_16k_to_48k(&mono_16k);
    let mut graph = CoreAudioGraph::new();
    graph.set_active_endpoint(AudioEndpoint::HeadphoneJack);
    graph.set_eq(EqSettings::new(1, 2, 1));
    let Some(vo_id) = graph.create_session("VoiceOver", AudioRole::VoiceCall) else {
        return (Vec::new(), 0);
    };
    let _ = graph.set_session_pan(vo_id, -10);

    let mut stereo_48k = vec![0i16; mono_48k.len().saturating_mul(2)];
    let metrics = graph.mix_frame_stereo(&[(vo_id, &mono_48k)], &mut stereo_48k);
    let peak = metrics.peak_l.max(metrics.peak_r);
    (stereo_48k, peak)
}

/// Renders a live VoiceOver A11y -> offline TTS -> CoreAudio spatial mixer -> 48 kHz HDA stereo
/// PCM buffer and returns `(hda_stereo_sample_count, peak_amplitude)`.
#[allow(dead_code)]
pub fn render_a11y_audio_frame(role: &str, label: &str, value: &str) -> (usize, u16) {
    let (stereo_48k, peak) = synthesize_a11y_hda_stereo(role, label, value);
    (stereo_48k.len(), peak)
}

// ============================================================================
// 4. Integrated Hot-Path Self-Test
// ============================================================================

fn frame_signature(fb: &[u32], w: usize, h: usize) -> (u64, u64, [u32; 64]) {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    let total = w.saturating_mul(h).min(fb.len());
    let mut sum_luma: u64 = 0;
    let step = (total / 256).max(1);
    let mut samples = 0u64;
    let mut idx = 0usize;
    while idx < total {
        let px = fb[idx];
        hash ^= px as u64;
        hash = hash.wrapping_mul(0x0100_0000_01B3);
        sum_luma += luma_rec601(px);
        samples += 1;
        idx += step;
    }
    let mean = if samples > 0 { sum_luma / samples } else { 0 };
    let mut var_sum: u64 = 0;
    idx = 0;
    while idx < total {
        let diff = luma_rec601(fb[idx]).abs_diff(mean);
        var_sum += diff * diff;
        idx += step;
    }
    let var = if samples > 0 { var_sum / samples } else { 0 };
    let mut thumb = [0u32; 64];
    for (ti, slot) in thumb.iter_mut().enumerate() {
        let s_idx = (ti * total) / 64;
        if s_idx < fb.len() {
            *slot = fb[s_idx];
        }
    }
    (hash, var, thumb)
}

/// Self-tests the dirty-rect tile compositor (`>= 75%` pixel savings), live Office Suite &
/// Web Engine v6 interactive GUI window rendering/mutation, and VoiceOver -> TTS -> CoreAudio ->
/// 48 kHz HDA stereo PCM pipeline.
#[allow(dead_code)]
pub fn desktop_hotpath_selftest() -> bool {
    const W: usize = 320;
    const H: usize = 200;
    const FULL_PX: usize = W * H;

    // 1. Dirty-rect tile compositor incremental savings (>= 75% saved vs full redraw).
    let mut comp = DirtyRectCompositor::new(W, H);
    let mut front = vec![0xFF10_2030u32; FULL_PX];
    let mut back = front.clone();
    comp.mark_dirty(32, 32, 48, 48);
    let ratio_pct = comp.dirty_pixel_ratio_pct();
    let saved_pct = 100u32.saturating_sub(ratio_pct);
    if comp.dirty_tile_count() != 4 || saved_pct < 75 {
        return false;
    }
    // Paint modified patch inside backbuffer dirty region and verify exact partial blit.
    for py in 32..80 {
        for px in 32..80 {
            back[py * W + px] = 0xFFFE_DCBA;
        }
    }
    let blitted = comp.present_dirty(&mut front, &back, W, H);
    if blitted != 4 * TILE_SIZE * TILE_SIZE || blitted * 4 > FULL_PX {
        return false;
    }
    if front[40 * W + 40] != 0xFFFE_DCBA || front[0] != 0xFF10_2030 || comp.dirty_tile_count() != 0
    {
        return false;
    }
    comp.mark_full_dirty();
    if comp.dirty_pixel_ratio_pct() != 100 || comp.present_dirty(&mut front, &back, W, H) != FULL_PX
    {
        return false;
    }

    // 2. Interactive Office Suite & WebV6 host rendering + live mutation checks.
    let mut host = DesktopAppHost::new();
    let mut fb = vec![0u32; FULL_PX];

    // Docs: render, type text, confirm char count & frame signature update.
    host.open_app(HostedAppKind::Docs);
    let docs_chars_before = host.docs().char_count();
    host.render_window_bgra(&mut fb, W, H);
    let docs_before = frame_signature(&fb, W, H);
    host.handle_key('!');
    host.render_window_bgra(&mut fb, W, H);
    let docs_sig = frame_signature(&fb, W, H);
    if host.docs().char_count() != docs_chars_before + 1
        || docs_sig.0 == docs_before.0
        || docs_sig.1 < 50
    {
        return false;
    }

    // Sheets: click A1, type "99", verify B1 (=SUM(A1:A5)) live recalculates to 239.00.
    host.open_app(HostedAppKind::Sheets);
    host.render_window_bgra(&mut fb, W, H);
    let sheets_before = frame_signature(&fb, W, H);
    let click_a1 = host.handle_click(CONTENT_PAD_X + SHEET_ROW_HDR_W + 4, CHROME_TOP_H as i32 + SHEET_COL_HDR_H + 8);
    if click_a1.as_deref() != Some("sheet:cell:A1") {
        return false;
    }
    host.handle_key('9');
    host.handle_key('9');
    host.handle_key('\n');
    if host.sheets().eval_a1("B1") != Ok(23_900) {
        return false;
    }
    host.render_window_bgra(&mut fb, W, H);
    let sheets_sig = frame_signature(&fb, W, H);
    if sheets_sig.0 == sheets_before.0 || sheets_sig.1 < 50 {
        return false;
    }

    // Code IDE: append live code characters and verify distinct non-blank frame.
    host.open_app(HostedAppKind::CodeIde);
    host.handle_key(' ');
    host.handle_key('/');
    host.handle_key('/');
    host.render_window_bgra(&mut fb, W, H);
    let ide_sig = frame_signature(&fb, W, H);
    if ide_sig.1 < 50 {
        return false;
    }

    // WebBrowserV6: render, hit-test click inside DOM toolbar/button, verify live mutation.
    host.open_app(HostedAppKind::WebBrowserV6);
    host.relayout_web((W - (CONTENT_PAD_X as usize) * 2) as i32, (H - CHROME_TOP_H - STATUSBAR_H - 6) as i32);
    host.render_window_bgra(&mut fb, W, H);
    let web_before = frame_signature(&fb, W, H);
    let web_hit = host.handle_click(CONTENT_PAD_X + 20, CHROME_TOP_H as i32 + 34);
    if web_hit.is_none() {
        return false;
    }
    host.render_window_bgra(&mut fb, W, H);
    let web_sig = frame_signature(&fb, W, H);
    if web_sig.0 == web_before.0 || web_sig.1 < 50 {
        return false;
    }

    // Confirm Mail and PhotoStudio render cleanly as well.
    host.open_app(HostedAppKind::Mail);
    host.handle_key('p');
    host.render_window_bgra(&mut fb, W, H);
    let mail_sig = frame_signature(&fb, W, H);
    if mail_sig.1 < 50 {
        return false;
    }
    host.open_app(HostedAppKind::PhotoStudio);
    host.handle_key('s');
    host.render_window_bgra(&mut fb, W, H);
    let photo_sig = frame_signature(&fb, W, H);
    if photo_sig.1 < 50 {
        return false;
    }

    // Ensure Docs, Sheets (post-edit), Code IDE, and WebV6 frames are pairwise distinct.
    let core_sigs = [docs_sig, sheets_sig, ide_sig, web_sig];
    for i in 0..core_sigs.len() {
        for j in (i + 1)..core_sigs.len() {
            if core_sigs[i].0 == core_sigs[j].0 || core_sigs[i].2 == core_sigs[j].2 {
                return false;
            }
        }
    }

    // 3. Live VoiceOver A11y -> offline TTS -> CoreAudio -> 48 kHz HDA stereo PCM.
    let (audio_samples, audio_peak) = render_a11y_audio_frame("Button", "Confirm", "On");
    if audio_samples < 1_536 || audio_peak == 0 || audio_peak > LIMITER_CEILING as u16 {
        return false;
    }

    crate::serial_println!(
        "[wmos] desktop_hotpath selftest ok dirty_saved_pct={} apps=6 audio_samples={} audio_peak={}",
        saved_pct,
        audio_samples,
        audio_peak
    );
    true
}
