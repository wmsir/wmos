//! Pure-integer `#![no_std]` Image Open & Edit Studio (`Paint` / `画板`).
//!
//! Opens JPEG/PNG/GIF/BMP/TGA/PPM/WebP images via `wallpaper::decode_image` (with
//! `media::decode_path` fallback), provides full drawing/retouching tools, iterative BFS
//! flood-fill, crop, eyedropper, geometric transforms, convolution/color filters, zoom/pan,
//! bounded undo/redo, and PNG/BMP export with zero floating-point arithmetic.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::apps::is_disk_readonly_path;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::media::{self, DecodedMedia, MediaKind};
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::{i18n, jpeg, png, ttf, wallpaper};
use crate::mem::heap;
use crate::serial_println;

pub const DEFAULT_CANVAS_W: usize = 480;
pub const DEFAULT_CANVAS_H: usize = 320;
pub const MAX_EDIT_W: usize = 640;
pub const MAX_EDIT_H: usize = 480;
const MAX_UNDO: usize = 12;
const MAX_UNDO_BYTES: usize = 14 * 1024 * 1024;
const FILL_TOLERANCE: i32 = 24;

const CANVAS_BG: Color = Color::rgb(250, 251, 253);
const TB_ROW_H: usize = 26;
const TOOLBAR_H: usize = 80;
const STATUS_H: usize = 22;
const CANVAS_PAD: usize = 10;
const MAX_TEXT_ANNOT_BYTES: usize = 96;

const PALETTE_NAMES: [&str; 12] = [
    "Black", "White", "Red", "Orange", "Yellow", "Green",
    "Cyan", "Blue", "Indigo", "Purple", "Pink", "Gray",
];

const PALETTE_COLORS: [Color; 12] = [
    Color::rgb(20, 22, 28),    // Black
    Color::rgb(255, 255, 255), // White
    Color::rgb(228, 66, 66),   // Red
    Color::rgb(245, 140, 44),  // Orange
    Color::rgb(244, 206, 54),  // Yellow
    Color::rgb(52, 199, 89),   // Green
    Color::rgb(50, 196, 226),  // Cyan
    Color::rgb(54, 126, 246),  // Blue
    Color::rgb(88, 86, 214),   // Indigo
    Color::rgb(175, 82, 222),  // Purple
    Color::rgb(244, 92, 156),  // Pink
    Color::rgb(142, 148, 160), // Gray
];

const BRUSH_RADII: [usize; 3] = [0, 1, 3]; // 1px, 3px, ~6px

pub enum PaintAction {
    SetWallpaper(String),
    Saved(String),
    Notify(String, String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum EditTool {
    Brush,
    Eraser,
    Line,
    Arrow,
    Rect,
    Circle,
    Text,
    Fill,
    Crop,
    Eyedropper,
}

impl EditTool {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Brush => "Brush",
            Self::Eraser => "Erase",
            Self::Line => "Line",
            Self::Arrow => "Arrow",
            Self::Rect => "Rect",
            Self::Circle => "Circle",
            Self::Text => "Text",
            Self::Fill => "Fill",
            Self::Crop => "Crop",
            Self::Eyedropper => "Pick",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Brush => "Pen",
            Self::Eraser => "Ers",
            Self::Line => "Lin",
            Self::Arrow => "Arw",
            Self::Rect => "Rct",
            Self::Circle => "Cir",
            Self::Text => "Txt",
            Self::Fill => "Fil",
            Self::Crop => "Crp",
            Self::Eyedropper => "Pik",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PhotoFilter {
    Orig,
    Vivid,
    Warm,
    Cool,
    Noir,
    Mono,
}

impl PhotoFilter {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Orig => "Orig",
            Self::Vivid => "Vivid",
            Self::Warm => "Warm",
            Self::Cool => "Cool",
            Self::Noir => "Noir",
            Self::Mono => "Mono",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CropAspect {
    Free,
    Ratio16x9,
    Ratio4x3,
    Ratio1x1,
}

impl CropAspect {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Ratio16x9 => "16:9",
            Self::Ratio4x3 => "4:3",
            Self::Ratio1x1 => "1:1",
        }
    }

    pub const fn ratio(self) -> Option<(usize, usize)> {
        match self {
            Self::Free => None,
            Self::Ratio16x9 => Some((16, 9)),
            Self::Ratio4x3 => Some((4, 3)),
            Self::Ratio1x1 => Some((1, 1)),
        }
    }
}

#[derive(Clone)]
pub struct Histogram64 {
    pub r: [u32; 64],
    pub g: [u32; 64],
    pub b: [u32; 64],
    pub luma: [u32; 64],
    pub max_bin: u32,
    pub total_pixels: u32,
}

impl Histogram64 {
    const fn empty() -> Self {
        Self {
            r: [0; 64],
            g: [0; 64],
            b: [0; 64],
            luma: [0; 64],
            max_bin: 1,
            total_pixels: 0,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ZoomMode {
    Fit,
    Pct100,
    Pct200,
}

impl ZoomMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Fit => "Fit",
            Self::Pct100 => "1x",
            Self::Pct200 => "2x",
        }
    }

    pub const fn status_pct(self) -> &'static str {
        match self {
            Self::Fit => "FIT",
            Self::Pct100 => "100%",
            Self::Pct200 => "200%",
        }
    }

    pub const fn zoom_in(self) -> Self {
        match self {
            Self::Fit => Self::Pct100,
            Self::Pct100 | Self::Pct200 => Self::Pct200,
        }
    }

    pub const fn zoom_out(self) -> Self {
        match self {
            Self::Pct200 => Self::Pct100,
            Self::Pct100 | Self::Fit => Self::Fit,
        }
    }

    pub const fn cycle(self) -> Self {
        match self {
            Self::Fit => Self::Pct100,
            Self::Pct100 => Self::Pct200,
            Self::Pct200 => Self::Fit,
        }
    }
}

struct UndoFrame {
    w: usize,
    h: usize,
    pixels: Vec<Color>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolbarCmd {
    Open,
    Save,
    New,
    Undo,
    Redo,
    SetBg,
    Tool(EditTool),
    BrushSize,
    Zoom,
    Swatch(usize),
    Rot90,
    FlipH,
    FlipV,
    Bright(i16),
    Contrast,
    Grayscale,
    Sepia,
    Invert,
    Blur,
    Sharpen,
    PhotoFilter(PhotoFilter),
    Compare,
    AutoEnhance,
    ToggleHist,
    CropAspect(CropAspect),
    ApplyCrop,
    CancelCrop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PaintHover {
    None,
    Toolbar(ToolbarCmd),
    PickerRow(usize),
    PickerCancel,
    PickerScrollbar,
}

#[derive(Clone, Copy)]
struct HitRect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    cmd: ToolbarCmd,
}

#[derive(Clone, Copy)]
struct PickerLayout {
    px: usize,
    py: usize,
    pw: usize,
    ph: usize,
    list_x: usize,
    list_y: usize,
    list_w: usize,
    row_h: usize,
    vis_rows: usize,
    cancel_x: usize,
    cancel_y: usize,
    cancel_w: usize,
    cancel_h: usize,
}

pub struct PaintApp {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<Color>,
    original_pixels: Option<(usize, usize, Vec<Color>)>,
    active_filter: PhotoFilter,
    compare_original: bool,
    crop_aspect: CropAspect,
    show_histogram: bool,
    histogram: Histogram64,
    text_cursor: Option<(isize, isize)>,
    text_buffer: String,
    current_path: Option<String>,
    dirty: bool,
    tool: EditTool,
    active_color: Color,
    active_swatch: Option<usize>,
    brush_idx: usize,
    zoom: ZoomMode,
    pan_x: usize,
    pan_y: usize,
    undo: Vec<UndoFrame>,
    redo: Vec<UndoFrame>,
    last_pt: Option<(isize, isize)>,
    drag_start: Option<(isize, isize)>,
    drag_curr: Option<(isize, isize)>,
    crop_rect: Option<(usize, usize, usize, usize)>,
    picker_open: bool,
    picker_items: Vec<String>,
    picker_selected: usize,
    status: String,
    sampled_rgb: Option<Color>,
    hover: PaintHover,
    hover_rect: Option<(usize, usize, usize, usize)>,
}

#[allow(dead_code)]
pub type ImageEditorApp = PaintApp;

impl PaintApp {
    pub fn new() -> Self {
        let init_px = vec![CANVAS_BG; DEFAULT_CANVAS_W * DEFAULT_CANVAS_H];
        let mut app = Self {
            width: DEFAULT_CANVAS_W,
            height: DEFAULT_CANVAS_H,
            original_pixels: Some((DEFAULT_CANVAS_W, DEFAULT_CANVAS_H, init_px.clone())),
            pixels: init_px,
            active_filter: PhotoFilter::Orig,
            compare_original: false,
            crop_aspect: CropAspect::Free,
            show_histogram: false,
            histogram: Histogram64::empty(),
            text_cursor: None,
            text_buffer: String::new(),
            current_path: None,
            dirty: false,
            tool: EditTool::Brush,
            active_color: PALETTE_COLORS[7],
            active_swatch: Some(7),
            brush_idx: 1,
            zoom: ZoomMode::Fit,
            pan_x: 0,
            pan_y: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            last_pt: None,
            drag_start: None,
            drag_curr: None,
            crop_rect: None,
            picker_open: false,
            picker_items: Vec::new(),
            picker_selected: 0,
            status: String::from("Ready"),
            sampled_rgb: None,
            hover: PaintHover::None,
            hover_rect: None,
        };
        app.recompute_histogram();
        app
    }

    pub fn new_blank(&mut self, w: usize, h: usize) {
        let nw = w.clamp(8, MAX_EDIT_W);
        let nh = h.clamp(8, MAX_EDIT_H);
        let blank = vec![CANVAS_BG; nw * nh];
        self.width = nw;
        self.height = nh;
        self.original_pixels = Some((nw, nh, blank.clone()));
        self.pixels = blank;
        self.active_filter = PhotoFilter::Orig;
        self.compare_original = false;
        self.text_cursor = None;
        self.text_buffer.clear();
        self.current_path = None;
        self.dirty = false;
        self.undo.clear();
        self.redo.clear();
        self.last_pt = None;
        self.drag_start = None;
        self.drag_curr = None;
        self.crop_rect = None;
        self.zoom = ZoomMode::Fit;
        self.pan_x = 0;
        self.pan_y = 0;
        self.picker_open = false;
        self.recompute_histogram();
        self.status = format!("New {}x{}", nw, nh);
    }

    pub fn has_loaded_photo_or_edits(&self) -> bool {
        self.current_path.is_some() || self.dirty
    }

    pub fn open_default_studio_photo(&mut self) {
        if fs::read("home/wmos/Pictures/sequoia_4k.jpg").is_some() {
            let _ = self.open_file("/home/wmos/Pictures/sequoia_4k.jpg");
        }
    }

    pub fn open_file(&mut self, path: &str) -> Result<String, String> {
        let raw = path.trim();
        if raw.is_empty() {
            return Err(String::from("Empty image path"));
        }
        let norm = raw.trim_start_matches('/');
        let abs = format!("/{}", norm);

        let bytes = fs::read(raw)
            .or_else(|| fs::read(norm))
            .or_else(|| fs::read(&abs));

        let decoded = if let Some(ref buf) = bytes {
            if buf.len() >= 3 && buf[0] == 0xFF && buf[1] == 0xD8 && buf[2] == 0xFF {
                jpeg::decode_jpeg_to_dims(buf, MAX_EDIT_W, MAX_EDIT_H)
                    .map(|img| (img.width, img.height, img.pixels))
            } else {
                wallpaper::decode_image(buf).map(|img| (img.width, img.height, img.pixels))
            }
        } else {
            Err("File not found")
        };

        let (src_w, src_h, src_pixels) = match decoded {
            Ok((w, h, px)) if w > 0 && h > 0 && px.len() >= w.saturating_mul(h) => (w, h, px),
            _ => match media::decode_path(&abs, 1) {
                Ok(DecodedMedia::Photo {
                    width,
                    height,
                    pixels,
                    ..
                }) if width > 0 && height > 0 && pixels.len() >= width.saturating_mul(height) => {
                    (width, height, pixels)
                }
                Ok(DecodedMedia::Video {
                    width,
                    height,
                    mut frames,
                    ..
                }) if width > 0 && height > 0 && !frames.is_empty() => {
                    let frame = frames.remove(0);
                    if frame.pixels.len() >= width.saturating_mul(height) {
                        (width, height, frame.pixels)
                    } else {
                        return Err(format!("Corrupt frame in {}", abs));
                    }
                }
                Ok(_) => return Err(format!("Not an image: {}", abs)),
                Err(media::MediaError::Failed(msg)) => {
                    return Err(format!("Decode failed ({}): {}", abs, msg));
                }
                Err(media::MediaError::PluginRequired { codec_desc, .. }) => {
                    return Err(format!("Codec plugin required: {}", codec_desc));
                }
            },
        };

        let (ew, eh, pixels) = downscale_if_needed(src_w, src_h, &src_pixels, MAX_EDIT_W, MAX_EDIT_H);
        self.width = ew;
        self.height = eh;
        self.original_pixels = Some((ew, eh, pixels.clone()));
        self.pixels = pixels;
        self.active_filter = PhotoFilter::Orig;
        self.compare_original = false;
        self.text_cursor = None;
        self.text_buffer.clear();
        self.current_path = Some(String::from(norm));
        self.dirty = false;
        self.undo.clear();
        self.redo.clear();
        self.last_pt = None;
        self.drag_start = None;
        self.drag_curr = None;
        self.crop_rect = None;
        self.zoom = ZoomMode::Fit;
        self.pan_x = 0;
        self.pan_y = 0;
        self.picker_open = false;
        self.recompute_histogram();
        self.status = format!("Opened {}x{}", ew, eh);
        serial_println!("[wmos] imgedit open path={} w={} h={}", abs, ew, eh);
        Ok(self.status.clone())
    }

    pub fn save_current(&mut self) -> Result<(String, usize), String> {
        let (out_path, as_bmp, mirror_default) = match &self.current_path {
            None => (String::from("home/wmos/Pictures/paint.png"), false, true),
            Some(p) => {
                let norm = p.trim().trim_start_matches('/');
                let lower = norm.to_ascii_lowercase();
                let disk_ro = norm.starts_with("disk/") && fs::is_disk_readonly();
                let writable = !is_disk_readonly_path(norm) && !disk_ro;
                if writable && lower.ends_with(".png") {
                    (String::from(norm), false, false)
                } else if writable && lower.ends_with(".bmp") {
                    (String::from(norm), true, false)
                } else {
                    let leaf = norm.rsplit('/').next().unwrap_or("image");
                    let stem = match leaf.rfind('.') {
                        Some(dot) if dot > 0 => &leaf[..dot],
                        _ => leaf,
                    };
                    let safe_stem = if stem.is_empty() { "image" } else { stem };
                    (format!("home/wmos/Pictures/{}_edited.png", safe_stem), false, false)
                }
            }
        };

        let bytes = if as_bmp {
            wallpaper::encode_bmp_24(self.width, self.height, &self.pixels)
        } else {
            png::encode_png_rgb(self.width, self.height, &self.pixels)
        };

        if let Err(e) = fs::write(&out_path, &bytes) {
            self.status = format!("Save fail: {}", e);
            return Err(String::from(e));
        }

        if mirror_default {
            if fs::is_disk_mounted() && !fs::is_disk_readonly() {
                let _ = fs::write("/disk/paint.png", &bytes);
            }
        }

        self.dirty = false;
        self.status = format!("Saved {}B", bytes.len());
        serial_println!(
            "[wmos] imgedit save path=/{} w={} h={} bytes={}",
            out_path,
            self.width,
            self.height,
            bytes.len()
        );
        Ok((out_path, bytes.len()))
    }

    fn save_for_wallpaper(&mut self) -> Result<String, &'static str> {
        let p_bytes = png::encode_png_rgb(self.width, self.height, &self.pixels);
        let target = "home/wmos/Pictures/paint.png";
        fs::write(target, &p_bytes)?;
        if fs::is_disk_mounted() && !fs::is_disk_readonly() {
            let _ = fs::write("/disk/paint.png", &p_bytes);
        }
        self.status = String::from("Wallpaper set");
        Ok(String::from(target))
    }

    fn push_undo(&mut self) {
        let cur_bytes = self.pixels.len().saturating_mul(core::mem::size_of::<Color>());
        let mut total_bytes: usize = self
            .undo
            .iter()
            .map(|f| f.pixels.len().saturating_mul(core::mem::size_of::<Color>()))
            .sum();
        let free = heap::stats().free_bytes;
        while !self.undo.is_empty()
            && (self.undo.len() >= MAX_UNDO
                || total_bytes.saturating_add(cur_bytes) > MAX_UNDO_BYTES
                || free < cur_bytes.saturating_add(8 * 1024 * 1024))
        {
            let removed = self.undo.remove(0);
            total_bytes = total_bytes
                .saturating_sub(removed.pixels.len().saturating_mul(core::mem::size_of::<Color>()));
        }
        if free >= cur_bytes.saturating_add(4 * 1024 * 1024) {
            self.undo.push(UndoFrame {
                w: self.width,
                h: self.height,
                pixels: self.pixels.clone(),
            });
            self.redo.clear();
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo.pop() else {
            self.status = String::from("Nothing to undo");
            return false;
        };
        let cur = UndoFrame {
            w: self.width,
            h: self.height,
            pixels: core::mem::replace(&mut self.pixels, prev.pixels),
        };
        self.redo.push(cur);
        self.width = prev.w;
        self.height = prev.h;
        self.crop_rect = None;
        self.drag_start = None;
        self.drag_curr = None;
        self.dirty = true;
        self.recompute_histogram();
        self.status = format!("Undo ({})", self.undo.len());
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            self.status = String::from("Nothing to redo");
            return false;
        };
        let cur = UndoFrame {
            w: self.width,
            h: self.height,
            pixels: core::mem::replace(&mut self.pixels, next.pixels),
        };
        self.undo.push(cur);
        self.width = next.w;
        self.height = next.h;
        self.crop_rect = None;
        self.drag_start = None;
        self.drag_curr = None;
        self.dirty = true;
        self.recompute_histogram();
        self.status = format!("Redo ({})", self.redo.len());
        true
    }

    pub fn recompute_histogram(&mut self) {
        let mut h = Histogram64::empty();
        let count = self.width.saturating_mul(self.height).min(self.pixels.len());
        for &c in self.pixels.iter().take(count) {
            let rb = (c.r as usize) >> 2;
            let gb = (c.g as usize) >> 2;
            let bb = (c.b as usize) >> 2;
            let luma = ((77 * c.r as u32 + 150 * c.g as u32 + 29 * c.b as u32) >> 8) as usize;
            let lb = (luma >> 2).min(63);
            h.r[rb] = h.r[rb].saturating_add(1);
            h.g[gb] = h.g[gb].saturating_add(1);
            h.b[bb] = h.b[bb].saturating_add(1);
            h.luma[lb] = h.luma[lb].saturating_add(1);
        }
        let mut mx = 1u32;
        for i in 0..64 {
            mx = mx.max(h.r[i]).max(h.g[i]).max(h.b[i]).max(h.luma[i]);
        }
        h.max_bin = mx;
        h.total_pixels = count as u32;
        self.histogram = h;
    }

    #[allow(dead_code)]
    pub fn histogram(&self) -> &Histogram64 {
        &self.histogram
    }

    pub fn capture_original_snapshot(&mut self) {
        self.original_pixels = Some((self.width, self.height, self.pixels.clone()));
    }

    pub fn apply_photo_filter(&mut self, filter: PhotoFilter) {
        if self.original_pixels.is_none() {
            self.capture_original_snapshot();
        }
        self.push_undo();
        let (ow, oh, src) = match &self.original_pixels {
            Some((w, h, px)) if *w == self.width && *h == self.height && px.len() == self.pixels.len() => {
                (*w, *h, px.clone())
            }
            Some((w, h, px)) if filter == PhotoFilter::Orig && !px.is_empty() => (*w, *h, px.clone()),
            _ => {
                self.capture_original_snapshot();
                (self.width, self.height, self.pixels.clone())
            }
        };
        let mut dst = Vec::with_capacity(src.len());
        for c in src {
            let out = match filter {
                PhotoFilter::Orig => c,
                PhotoFilter::Vivid => {
                    let l = (77 * c.r as i32 + 150 * c.g as i32 + 29 * c.b as i32) >> 8;
                    let sr = l + (((c.r as i32 - l) * 352) >> 8);
                    let sg = l + (((c.g as i32 - l) * 352) >> 8);
                    let sb = l + (((c.b as i32 - l) * 352) >> 8);
                    let cr = ((((sr - 128) * 276) >> 8) + 128).clamp(0, 255) as u8;
                    let cg = ((((sg - 128) * 276) >> 8) + 128).clamp(0, 255) as u8;
                    let cb = ((((sb - 128) * 276) >> 8) + 128).clamp(0, 255) as u8;
                    Color::rgb(cr, cg, cb)
                }
                PhotoFilter::Warm => {
                    let nr = (((c.r as i32 * 276) >> 8) + 8).clamp(0, 255) as u8;
                    let ng = (((c.g as i32 * 262) >> 8) + 3).clamp(0, 255) as u8;
                    let nb = ((c.b as i32 * 228) >> 8).clamp(0, 255) as u8;
                    Color::rgb(nr, ng, nb)
                }
                PhotoFilter::Cool => {
                    let nr = ((c.r as i32 * 230) >> 8).clamp(0, 255) as u8;
                    let ng = (((c.g as i32 * 256) >> 8) + 2).clamp(0, 255) as u8;
                    let nb = (((c.b as i32 * 282) >> 8) + 8).clamp(0, 255) as u8;
                    Color::rgb(nr, ng, nb)
                }
                PhotoFilter::Noir => {
                    let l = (77 * c.r as i32 + 150 * c.g as i32 + 29 * c.b as i32) >> 8;
                    let nl = ((((l - 128) * 384) >> 8) + 122).clamp(0, 255) as u8;
                    Color::rgb(nl, nl, nl)
                }
                PhotoFilter::Mono => {
                    let l = (77 * c.r as i32 + 150 * c.g as i32 + 29 * c.b as i32) >> 8;
                    let nl = (((l * 246) >> 8) + 8).clamp(0, 255) as u8;
                    Color::rgb(nl, nl, nl)
                }
            };
            dst.push(out);
        }
        self.width = ow;
        self.height = oh;
        self.pixels = dst;
        self.active_filter = filter;
        self.compare_original = false;
        self.dirty = filter != PhotoFilter::Orig;
        self.recompute_histogram();
        self.status = format!("Filter: {}", filter.label());
    }

    pub fn auto_enhance(&mut self) {
        let n = self.width.saturating_mul(self.height).min(self.pixels.len());
        if n == 0 {
            return;
        }
        self.push_undo();
        // Step 1: Pure-integer Gray-World White Balance gains (Q8 fixed-point)
        let mut sum_r = 0u64;
        let mut sum_g = 0u64;
        let mut sum_b = 0u64;
        for &c in self.pixels.iter().take(n) {
            sum_r += c.r as u64;
            sum_g += c.g as u64;
            sum_b += c.b as u64;
        }
        let mean_r = (sum_r / n as u64).max(1);
        let mean_g = (sum_g / n as u64).max(1);
        let mean_b = (sum_b / n as u64).max(1);
        let mean_gray = (mean_r + mean_g + mean_b) / 3;
        let gain_r = ((mean_gray.saturating_mul(256)) / mean_r).clamp(192, 336) as i32;
        let gain_g = ((mean_gray.saturating_mul(256)) / mean_g).clamp(192, 336) as i32;
        let gain_b = ((mean_gray.saturating_mul(256)) / mean_b).clamp(192, 336) as i32;

        // Step 2: 2%-98% Luma Percentile Contrast Stretch on balanced pixels
        let mut luma_hist = [0u32; 256];
        for c in self.pixels.iter_mut().take(n) {
            c.r = ((c.r as i32 * gain_r) >> 8).clamp(0, 255) as u8;
            c.g = ((c.g as i32 * gain_g) >> 8).clamp(0, 255) as u8;
            c.b = ((c.b as i32 * gain_b) >> 8).clamp(0, 255) as u8;
            let l = ((77 * c.r as u32 + 150 * c.g as u32 + 29 * c.b as u32) >> 8).min(255) as usize;
            luma_hist[l] = luma_hist[l].saturating_add(1);
        }

        let lo_target = ((n as u64 * 2) / 100) as u32;
        let hi_target = ((n as u64 * 98) / 100) as u32;
        let mut acc = 0u32;
        let mut lo = 0i32;
        let mut hi = 255i32;
        let mut found_lo = false;
        for (bin, &cnt) in luma_hist.iter().enumerate() {
            acc = acc.saturating_add(cnt);
            if !found_lo && acc >= lo_target {
                lo = bin as i32;
                found_lo = true;
            }
            if acc >= hi_target {
                hi = bin as i32;
                break;
            }
        }
        if hi > lo + 8 {
            let span = hi - lo;
            for c in self.pixels.iter_mut().take(n) {
                c.r = (((c.r as i32 - lo) * 255) / span).clamp(0, 255) as u8;
                c.g = (((c.g as i32 - lo) * 255) / span).clamp(0, 255) as u8;
                c.b = (((c.b as i32 - lo) * 255) / span).clamp(0, 255) as u8;
            }
        }
        self.compare_original = false;
        self.dirty = true;
        self.recompute_histogram();
        self.status = String::from("Auto Enhanced");
    }

    #[allow(dead_code)]
    pub fn set_crop_aspect(&mut self, aspect: CropAspect) {
        self.crop_aspect = aspect;
        self.status = format!("Crop {}", aspect.label());
    }

    pub fn constrain_crop_rect(
        &self,
        x0: isize,
        y0: isize,
        x1: isize,
        y1: isize,
    ) -> (usize, usize, usize, usize) {
        if self.width == 0 || self.height == 0 {
            return (0, 0, 0, 0);
        }
        let ax = x0.clamp(0, (self.width - 1) as isize);
        let ay = y0.clamp(0, (self.height - 1) as isize);
        let cx = x1.clamp(0, (self.width - 1) as isize);
        let cy = y1.clamp(0, (self.height - 1) as isize);
        let dir_x = if cx >= ax { 1isize } else { -1isize };
        let dir_y = if cy >= ay { 1isize } else { -1isize };
        let max_w = if dir_x > 0 {
            self.width - ax as usize
        } else {
            ax as usize + 1
        };
        let max_h = if dir_y > 0 {
            self.height - ay as usize
        } else {
            ay as usize + 1
        };
        let raw_w = ((cx - ax).abs() as usize + 1).min(max_w).max(1);
        let raw_h = ((cy - ay).abs() as usize + 1).min(max_h).max(1);

        let (rw, rh) = if let Some((num, den)) = self.crop_aspect.ratio() {
            let w_from_w = raw_w;
            let h_from_w = ((w_from_w.saturating_mul(den)) / num).max(1);
            if h_from_w <= raw_h && h_from_w <= max_h {
                (w_from_w, h_from_w)
            } else {
                let h_lim = raw_h.min(max_h);
                let w_from_h = ((h_lim.saturating_mul(num)) / den).max(1).min(max_w);
                let h_adj = ((w_from_h.saturating_mul(den)) / num).max(1).min(max_h);
                (w_from_h, h_adj)
            }
        } else {
            (raw_w, raw_h)
        };

        let lx = if dir_x > 0 {
            ax as usize
        } else {
            (ax as usize + 1).saturating_sub(rw)
        };
        let ty = if dir_y > 0 {
            ay as usize
        } else {
            (ay as usize + 1).saturating_sub(rh)
        };
        (lx, ty, rw, rh)
    }

    #[inline]
    fn blend_pixel_canvas(&mut self, x: isize, y: isize, col: Color, alpha: u8) {
        if alpha == 0 || x < 0 || y < 0 || x >= self.width as isize || y >= self.height as isize {
            return;
        }
        let idx = y as usize * self.width + x as usize;
        if alpha == 255 {
            self.pixels[idx] = col;
        } else {
            let dst = self.pixels[idx];
            let a = alpha as u32;
            let inv = 255 - a;
            self.pixels[idx] = Color::rgb(
                ((col.r as u32 * a + dst.r as u32 * inv) / 255) as u8,
                ((col.g as u32 * a + dst.g as u32 * inv) / 255) as u8,
                ((col.b as u32 * a + dst.b as u32 * inv) / 255) as u8,
            );
        }
    }

    /// Draws an anti-aliased line shaft + pure-integer filled triangle arrowhead onto `self.pixels`.
    pub fn draw_arrow_shape(
        &mut self,
        x0: isize,
        y0: isize,
        x1: isize,
        y1: isize,
        radius: usize,
        col: Color,
    ) {
        let dx = (x1 - x0) as i64;
        let dy = (y1 - y0) as i64;
        let len_sq = dx * dx + dy * dy;
        let len = isqrt_u64(len_sq as u64) as i64;
        if len < 2 {
            self.plot_brush(x0, y0, radius as isize, col);
            return;
        }
        // Unit vector in Q8 fixed-point
        let ux = (dx * 256) / len;
        let uy = (dy * 256) / len;
        let px = -uy;
        let py = ux;

        let head_len = ((10 + (radius as i64) * 4).min(len / 2)).max(6);
        let head_half_w = ((head_len * 5) / 8).max(4);
        let bx = x1 as i64 - (ux * head_len) / 256;
        let by = y1 as i64 - (uy * head_len) / 256;

        // 1. Anti-aliased line shaft from (x0, y0) to arrowhead base (bx, by)
        let shaft_x0 = x0 as i64;
        let shaft_y0 = y0 as i64;
        let sdx = bx - shaft_x0;
        let sdy = by - shaft_y0;
        let slen2 = (sdx * sdx + sdy * sdy).max(1);
        let half_t2 = ((radius as i64) * 2 + 1).max(1);
        let pad = radius as isize + 2;
        let min_x = (shaft_x0.min(bx) as isize - pad).max(0);
        let max_x = (shaft_x0.max(bx) as isize + pad).min(self.width.saturating_sub(1) as isize);
        let min_y = (shaft_y0.min(by) as isize - pad).max(0);
        let max_y = (shaft_y0.max(by) as isize + pad).min(self.height.saturating_sub(1) as isize);
        for yy in min_y..=max_y {
            for xx in min_x..=max_x {
                let vx = xx as i64 - shaft_x0;
                let vy = yy as i64 - shaft_y0;
                let proj = ((vx * sdx + vy * sdy) * 256 / slen2).clamp(0, 256);
                let cx = (shaft_x0 * 256 + sdx * proj) - (xx as i64 * 256);
                let cy = (shaft_y0 * 256 + sdy * proj) - (yy as i64 * 256);
                let dist_q8 = isqrt_u64((cx * cx + cy * cy) as u64) as i64;
                let outer_q8 = (half_t2 * 128) + 192;
                let inner_q8 = (half_t2 * 128).saturating_sub(64);
                if dist_q8 <= inner_q8 {
                    self.blend_pixel_canvas(xx, yy, col, 255);
                } else if dist_q8 < outer_q8 {
                    let cov = ((outer_q8 - dist_q8) * 255) / (outer_q8 - inner_q8).max(1);
                    self.blend_pixel_canvas(xx, yy, col, cov.clamp(0, 255) as u8);
                }
            }
        }

        // 2. Pure-integer filled triangle arrowhead (tip, left wing, right wing)
        let tip = (x1 as i64, y1 as i64);
        let left = (bx + (px * head_half_w) / 256, by + (py * head_half_w) / 256);
        let right = (bx - (px * head_half_w) / 256, by - (py * head_half_w) / 256);
        self.fill_triangle_pixels(tip, left, right, col);
    }

    fn fill_triangle_pixels(&mut self, a: (i64, i64), b: (i64, i64), c: (i64, i64), col: Color) {
        let min_x = a.0.min(b.0).min(c.0).max(0);
        let max_x = a.0.max(b.0).max(c.0).min(self.width.saturating_sub(1) as i64);
        let min_y = a.1.min(b.1).min(c.1).max(0);
        let max_y = a.1.max(b.1).max(c.1).min(self.height.saturating_sub(1) as i64);
        let edge = |p: (i64, i64), q: (i64, i64), r: (i64, i64)| -> i64 {
            (r.0 - p.0) * (q.1 - p.1) - (r.1 - p.1) * (q.0 - p.0)
        };
        let area = edge(a, b, c);
        if area == 0 {
            self.stroke_line(a.0 as isize, a.1 as isize, b.0 as isize, b.1 as isize, 0, col);
            self.stroke_line(a.0 as isize, a.1 as isize, c.0 as isize, c.1 as isize, 0, col);
            return;
        }
        for yy in min_y..=max_y {
            for xx in min_x..=max_x {
                let p = (xx, yy);
                let w0 = edge(b, c, p);
                let w1 = edge(c, a, p);
                let w2 = edge(a, b, p);
                let inside = if area > 0 {
                    w0 >= 0 && w1 >= 0 && w2 >= 0
                } else {
                    w0 <= 0 && w1 <= 0 && w2 <= 0
                };
                if inside {
                    self.pixels[yy as usize * self.width + xx as usize] = col;
                }
            }
        }
    }

    #[allow(dead_code)]
    pub fn start_text_at(&mut self, cx: isize, cy: isize) {
        self.tool = EditTool::Text;
        self.text_cursor = Some((
            cx.clamp(0, self.width.saturating_sub(1) as isize),
            cy.clamp(0, self.height.saturating_sub(1) as isize),
        ));
        self.text_buffer.clear();
        self.status = String::from("Type text (Enter=Apply, Esc=Cancel)");
    }

    pub fn commit_text_annotation(&mut self) -> bool {
        let Some((tx, ty)) = self.text_cursor.take() else {
            return false;
        };
        let text = core::mem::take(&mut self.text_buffer);
        if text.is_empty() || self.width == 0 || self.height == 0 {
            self.status = String::from("Ready");
            return false;
        }
        self.push_undo();
        let px_size: u16 = match self.brush_idx {
            0 => 12,
            1 => 16,
            _ => 22,
        };
        let x0 = tx.max(0) as usize;
        let y0 = ty.max(0) as usize;
        let box_w = self.width.saturating_sub(x0).max(1);
        let box_h = ((px_size as usize) + 12).min(self.height.saturating_sub(y0)).max(1);
        let mut scratch = vec![0u32; box_w * box_h];
        let fb_info = crate::boot_info::FramebufferInfo {
            addr: scratch.as_mut_ptr() as *mut u8,
            width: box_w,
            height: box_h,
            pitch: box_w * 4,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        };
        let mut tmp_fb = Framebuffer::new(fb_info);
        for ry in 0..box_h {
            let src_row = (y0 + ry) * self.width + x0;
            for rx in 0..box_w {
                tmp_fb.put_pixel(rx, ry, self.pixels[src_row + rx]);
            }
        }
        ttf::draw_str(&mut tmp_fb, 0, 1, &text, px_size, self.active_color, box_w);
        for ry in 0..box_h {
            let dst_row = (y0 + ry) * self.width + x0;
            for rx in 0..box_w {
                self.pixels[dst_row + rx] = Color::unpack(tmp_fb.get_pixel_raw(rx, ry), &fb_info);
            }
        }
        self.dirty = true;
        self.recompute_histogram();
        self.status = String::from("Text applied");
        true
    }

    fn refresh_picker_items(&mut self) {
        let mut items: Vec<String> = Vec::new();
        let mut push_unique = |raw: &str| {
            let norm = raw.trim().trim_start_matches('/');
            if norm.is_empty() || norm.starts_with(".Trash/") || norm.starts_with("tmp/") {
                return;
            }
            if norm.starts_with("disk/bin/")
                || norm.starts_with("disk/sdk/")
                || norm.starts_with("disk/lib/")
                || norm.starts_with("disk/plugins/")
            {
                return;
            }
            let lower = norm.to_ascii_lowercase();
            if !(wallpaper::is_image_path(&lower) || lower.ends_with(".webp")) {
                return;
            }
            let abs = format!("/{}", norm);
            if !items.iter().any(|e| e == &abs) {
                items.push(abs);
            }
        };

        for p in wallpaper::list_available() {
            push_unique(&p);
        }
        for e in media::list_library() {
            if e.kind == MediaKind::Photo || e.ext == "gif" || e.ext == "webp" {
                push_unique(&e.path);
            }
        }
        for f in fs::list() {
            push_unique(&f.name);
        }
        for f in fs::list_disk() {
            push_unique(&f.name);
        }
        for f in fs::list_usb() {
            push_unique(&f.name);
        }

        items.sort_by(|a, b| {
            let pa = picker_priority(a);
            let pb = picker_priority(b);
            pa.cmp(&pb).then_with(|| a.cmp(b))
        });

        self.picker_items = items;
        if self.picker_selected >= self.picker_items.len() {
            self.picker_selected = 0;
        }
    }

    pub fn toggle_picker(&mut self) {
        self.picker_open = !self.picker_open;
        if self.picker_open {
            self.refresh_picker_items();
            self.status = format!("{} images", self.picker_items.len());
        } else {
            self.status = String::from("Ready");
        }
    }

    #[inline]
    fn set_active_color(&mut self, c: Color) {
        self.active_color = c;
        self.active_swatch = PALETTE_COLORS.iter().position(|&p| p == c);
    }

    #[inline]
    fn brush_radius(&self) -> usize {
        BRUSH_RADII[self.brush_idx % BRUSH_RADII.len()]
    }

    #[inline]
    fn plot_brush(&mut self, cx: isize, cy: isize, radius: isize, col: Color) {
        let w = self.width as isize;
        let h = self.height as isize;
        let r2 = radius * radius;
        for oy in (cy - radius)..=(cy + radius) {
            if oy < 0 || oy >= h {
                continue;
            }
            let dy = oy - cy;
            for ox in (cx - radius)..=(cx + radius) {
                if ox < 0 || ox >= w {
                    continue;
                }
                let dx = ox - cx;
                if radius > 1 && dx * dx + dy * dy > r2 + 1 {
                    continue;
                }
                self.pixels[oy as usize * self.width + ox as usize] = col;
            }
        }
    }

    fn stroke_line(&mut self, x0: isize, y0: isize, x1: isize, y1: isize, radius: usize, col: Color) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut x = x0;
        let mut y = y0;
        let r = radius as isize;
        loop {
            self.plot_brush(x, y, r, col);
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

    fn draw_rect_shape(&mut self, x0: isize, y0: isize, x1: isize, y1: isize, radius: usize, col: Color) {
        let lx = x0.min(x1);
        let rx = x0.max(x1);
        let ty = y0.min(y1);
        let by = y0.max(y1);
        self.stroke_line(lx, ty, rx, ty, radius, col);
        self.stroke_line(lx, by, rx, by, radius, col);
        self.stroke_line(lx, ty, lx, by, radius, col);
        self.stroke_line(rx, ty, rx, by, radius, col);
    }

    fn draw_ellipse_shape(&mut self, x0: isize, y0: isize, x1: isize, y1: isize, radius: usize, col: Color) {
        let lx = x0.min(x1);
        let rx = x0.max(x1);
        let ty = y0.min(y1);
        let by = y0.max(y1);
        let a = ((rx - lx) / 2).max(0);
        let b = ((by - ty) / 2).max(0);
        let cx = lx + a;
        let cy = ty + b;
        let r = radius as isize;
        if a == 0 && b == 0 {
            self.plot_brush(cx, cy, r, col);
            return;
        }
        if a == 0 || b == 0 {
            self.stroke_line(lx, ty, rx, by, radius, col);
            return;
        }

        // Pure-integer midpoint ellipse scan (32 segments or pixel-exact Bresenham ellipse).
        let a2 = (a as i64) * (a as i64);
        let b2 = (b as i64) * (b as i64);
        let mut x: i64 = 0;
        let mut y: i64 = b as i64;
        let mut px: i64 = 0;
        let mut py: i64 = 2 * a2 * y;

        let plot4 = |me: &mut Self, ox: i64, oy: i64| {
            me.plot_brush(cx + ox as isize, cy + oy as isize, r, col);
            me.plot_brush(cx - ox as isize, cy + oy as isize, r, col);
            me.plot_brush(cx + ox as isize, cy - oy as isize, r, col);
            me.plot_brush(cx - ox as isize, cy - oy as isize, r, col);
        };

        let mut d1: i64 = b2 - a2 * (b as i64) + a2 / 4;
        while px < py {
            plot4(self, x, y);
            x += 1;
            px += 2 * b2;
            if d1 < 0 {
                d1 += b2 + px;
            } else {
                y -= 1;
                py -= 2 * a2;
                d1 += b2 + px - py;
            }
        }
        let mut d2: i64 = b2 * (x * x + x) + a2 * (y - 1) * (y - 1) - a2 * b2;
        while y >= 0 {
            plot4(self, x, y);
            y -= 1;
            py -= 2 * a2;
            if d2 > 0 {
                d2 += a2 - py;
            } else {
                x += 1;
                px += 2 * b2;
                d2 += a2 - py + px;
            }
        }
    }

    /// Iterative queue-based BFS flood-fill (zero recursion) with integer Manhattan tolerance.
    pub fn flood_fill(&mut self, sx: isize, sy: isize, fill_col: Color, tolerance: i32) {
        if sx < 0 || sy < 0 || sx >= self.width as isize || sy >= self.height as isize {
            return;
        }
        let w = self.width;
        let h = self.height;
        let start_idx = sy as usize * w + sx as usize;
        let target = self.pixels[start_idx];
        if color_dist(target, fill_col) == 0 {
            return;
        }

        let total = w * h;
        let mut visited = vec![false; total];
        let mut queue: VecDeque<usize> = VecDeque::new();
        visited[start_idx] = true;
        queue.push_back(start_idx);

        while let Some(idx) = queue.pop_front() {
            self.pixels[idx] = fill_col;
            let x = idx % w;
            let y = idx / w;
            if x > 0 {
                let n = idx - 1;
                if !visited[n] && color_dist(self.pixels[n], target) <= tolerance {
                    visited[n] = true;
                    queue.push_back(n);
                }
            }
            if x + 1 < w {
                let n = idx + 1;
                if !visited[n] && color_dist(self.pixels[n], target) <= tolerance {
                    visited[n] = true;
                    queue.push_back(n);
                }
            }
            if y > 0 {
                let n = idx - w;
                if !visited[n] && color_dist(self.pixels[n], target) <= tolerance {
                    visited[n] = true;
                    queue.push_back(n);
                }
            }
            if y + 1 < h {
                let n = idx + w;
                if !visited[n] && color_dist(self.pixels[n], target) <= tolerance {
                    visited[n] = true;
                    queue.push_back(n);
                }
            }
        }
    }

    pub fn pick_color(&mut self, x: isize, y: isize) -> Option<Color> {
        if x < 0 || y < 0 || x >= self.width as isize || y >= self.height as isize {
            return None;
        }
        let c = self.pixels[y as usize * self.width + x as usize];
        self.set_active_color(c);
        self.sampled_rgb = Some(c);
        self.status = format!("RGB({},{},{})", c.r, c.g, c.b);
        self.tool = EditTool::Brush;
        Some(c)
    }

    pub fn rotate_90_cw(&mut self) {
        self.push_undo();
        let old_w = self.width;
        let old_h = self.height;
        let new_w = old_h;
        let new_h = old_w;
        let mut dst = vec![CANVAS_BG; new_w * new_h];
        for y in 0..old_h {
            for x in 0..old_w {
                dst[x * new_w + (new_w - 1 - y)] = self.pixels[y * old_w + x];
            }
        }
        self.width = new_w;
        self.height = new_h;
        self.pixels = dst;
        self.crop_rect = None;
        self.pan_x = 0;
        self.pan_y = 0;
        self.dirty = true;
        self.status = format!("Rot90 {}x{}", new_w, new_h);
    }

    pub fn flip_h(&mut self) {
        self.push_undo();
        let w = self.width;
        let h = self.height;
        for y in 0..h {
            let row = y * w;
            for x in 0..(w / 2) {
                self.pixels.swap(row + x, row + (w - 1 - x));
            }
        }
        self.crop_rect = None;
        self.dirty = true;
        self.status = String::from("Flip H");
    }

    pub fn flip_v(&mut self) {
        self.push_undo();
        let w = self.width;
        let h = self.height;
        for y in 0..(h / 2) {
            let top = y * w;
            let bot = (h - 1 - y) * w;
            for x in 0..w {
                self.pixels.swap(top + x, bot + x);
            }
        }
        self.crop_rect = None;
        self.dirty = true;
        self.status = String::from("Flip V");
    }

    pub fn adjust_brightness(&mut self, delta: i16) {
        self.push_undo();
        for c in &mut self.pixels {
            c.r = (c.r as i16 + delta).clamp(0, 255) as u8;
            c.g = (c.g as i16 + delta).clamp(0, 255) as u8;
            c.b = (c.b as i16 + delta).clamp(0, 255) as u8;
        }
        self.dirty = true;
        self.recompute_histogram();
        self.status = format!("Bright {:+}", delta);
    }

    pub fn adjust_contrast(&mut self) {
        self.push_undo();
        for c in &mut self.pixels {
            c.r = ((((c.r as i32 - 128) * 320) >> 8) + 128).clamp(0, 255) as u8;
            c.g = ((((c.g as i32 - 128) * 320) >> 8) + 128).clamp(0, 255) as u8;
            c.b = ((((c.b as i32 - 128) * 320) >> 8) + 128).clamp(0, 255) as u8;
        }
        self.dirty = true;
        self.recompute_histogram();
        self.status = String::from("Contrast +");
    }

    pub fn apply_grayscale(&mut self) {
        self.push_undo();
        for c in &mut self.pixels {
            let l = ((77 * c.r as u32 + 150 * c.g as u32 + 29 * c.b as u32) >> 8) as u8;
            c.r = l;
            c.g = l;
            c.b = l;
        }
        self.dirty = true;
        self.recompute_histogram();
        self.status = String::from("Grayscale");
    }

    pub fn apply_sepia(&mut self) {
        self.push_undo();
        for c in &mut self.pixels {
            let r = c.r as u32;
            let g = c.g as u32;
            let b = c.b as u32;
            c.r = ((101 * r + 197 * g + 48 * b) >> 8).min(255) as u8;
            c.g = ((89 * r + 176 * g + 43 * b) >> 8).min(255) as u8;
            c.b = ((70 * r + 137 * g + 34 * b) >> 8).min(255) as u8;
        }
        self.dirty = true;
        self.recompute_histogram();
        self.status = String::from("Sepia");
    }

    pub fn apply_invert(&mut self) {
        self.push_undo();
        for c in &mut self.pixels {
            c.r = 255 - c.r;
            c.g = 255 - c.g;
            c.b = 255 - c.b;
        }
        self.dirty = true;
        self.recompute_histogram();
        self.status = String::from("Invert");
    }

    pub fn apply_blur(&mut self) {
        self.push_undo();
        let w = self.width;
        let h = self.height;
        let src = self.pixels.clone();
        for y in 0..h {
            let ym1 = y.saturating_sub(1);
            let yp1 = (y + 1).min(h - 1);
            for x in 0..w {
                let xm1 = x.saturating_sub(1);
                let xp1 = (x + 1).min(w - 1);
                let mut sr: u32 = 0;
                let mut sg: u32 = 0;
                let mut sb: u32 = 0;
                for ny in [ym1, y, yp1] {
                    let row = ny * w;
                    for nx in [xm1, x, xp1] {
                        let p = src[row + nx];
                        sr += p.r as u32;
                        sg += p.g as u32;
                        sb += p.b as u32;
                    }
                }
                self.pixels[y * w + x] = Color::rgb((sr / 9) as u8, (sg / 9) as u8, (sb / 9) as u8);
            }
        }
        self.dirty = true;
        self.recompute_histogram();
        self.status = String::from("Blur 3x3");
    }

    pub fn apply_sharpen(&mut self) {
        self.push_undo();
        let w = self.width;
        let h = self.height;
        let src = self.pixels.clone();
        for y in 0..h {
            let ym1 = y.saturating_sub(1);
            let yp1 = (y + 1).min(h - 1);
            for x in 0..w {
                let xm1 = x.saturating_sub(1);
                let xp1 = (x + 1).min(w - 1);
                let c = src[y * w + x];
                let t = src[ym1 * w + x];
                let b = src[yp1 * w + x];
                let l = src[y * w + xm1];
                let r = src[y * w + xp1];
                let nr = (5 * c.r as i32 - t.r as i32 - b.r as i32 - l.r as i32 - r.r as i32)
                    .clamp(0, 255) as u8;
                let ng = (5 * c.g as i32 - t.g as i32 - b.g as i32 - l.g as i32 - r.g as i32)
                    .clamp(0, 255) as u8;
                let nb = (5 * c.b as i32 - t.b as i32 - b.b as i32 - l.b as i32 - r.b as i32)
                    .clamp(0, 255) as u8;
                self.pixels[y * w + x] = Color::rgb(nr, ng, nb);
            }
        }
        self.dirty = true;
        self.recompute_histogram();
        self.status = String::from("Sharpen");
    }

    pub fn apply_crop_rect(&mut self, rx: usize, ry: usize, rw: usize, rh: usize) -> bool {
        if rx >= self.width || ry >= self.height {
            return false;
        }
        let cw = rw.min(self.width - rx);
        let ch = rh.min(self.height - ry);
        if cw < 8 || ch < 8 {
            self.status = String::from("Crop min 8x8");
            return false;
        }
        self.push_undo();
        let mut dst = Vec::with_capacity(cw * ch);
        for y in 0..ch {
            let row = (ry + y) * self.width + rx;
            dst.extend_from_slice(&self.pixels[row..row + cw]);
        }
        self.width = cw;
        self.height = ch;
        self.pixels = dst;
        self.crop_rect = None;
        self.pan_x = 0;
        self.pan_y = 0;
        self.dirty = true;
        self.recompute_histogram();
        self.status = format!("Cropped {}x{}", cw, ch);
        true
    }

    pub fn apply_crop(&mut self) -> bool {
        let Some((x, y, w, h)) = self.crop_rect else {
            return false;
        };
        self.apply_crop_rect(x, y, w, h)
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return false;
        }
        if self.picker_open {
            if self.picker_items.is_empty() {
                return false;
            }
            if delta > 0 {
                self.picker_selected = self.picker_selected.saturating_sub(1);
            } else {
                self.picker_selected = (self.picker_selected + 1).min(self.picker_items.len() - 1);
            }
            return true;
        }
        let next = if delta > 0 {
            self.zoom.zoom_in()
        } else {
            self.zoom.zoom_out()
        };
        if next != self.zoom {
            self.zoom = next;
            if self.zoom == ZoomMode::Fit {
                self.pan_x = 0;
                self.pan_y = 0;
            }
            self.status = format!("Zoom {}", self.zoom.status_pct());
            true
        } else {
            false
        }
    }

    fn workspace_rect(win: &Window) -> Option<(usize, usize, usize, usize)> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 48 || ch < TOOLBAR_H + STATUS_H + 24 {
            return None;
        }
        let vx = ox + CANVAS_PAD;
        let vy = oy + TOOLBAR_H + CANVAS_PAD;
        let vw = cw.saturating_sub(CANVAS_PAD * 2);
        let vh = ch.saturating_sub(TOOLBAR_H + STATUS_H + CANVAS_PAD * 2);
        if vw < 16 || vh < 16 {
            None
        } else {
            Some((vx, vy, vw, vh))
        }
    }

    /// Returns `(dst_x, dst_y, dst_w, dst_h)` of the canvas inside the window workspace.
    fn display_rect(&self, win: &Window) -> Option<(usize, usize, usize, usize)> {
        let (vx, vy, vw, vh) = Self::workspace_rect(win)?;
        if self.width == 0 || self.height == 0 {
            return None;
        }
        match self.zoom {
            ZoomMode::Fit => {
                let (dw, dh) = fit_aspect(self.width, self.height, vw, vh);
                let dx = vx + (vw.saturating_sub(dw)) / 2;
                let dy = vy + (vh.saturating_sub(dh)) / 2;
                Some((dx, dy, dw, dh))
            }
            ZoomMode::Pct100 => {
                let dw = self.width;
                let dh = self.height;
                let dx = if dw < vw {
                    vx + (vw - dw) / 2
                } else {
                    vx
                };
                let dy = if dh < vh {
                    vy + (vh - dh) / 2
                } else {
                    vy
                };
                Some((dx, dy, dw, dh))
            }
            ZoomMode::Pct200 => {
                let dw = self.width.saturating_mul(2);
                let dh = self.height.saturating_mul(2);
                let dx = if dw < vw {
                    vx + (vw - dw) / 2
                } else {
                    vx
                };
                let dy = if dh < vh {
                    vy + (vh - dh) / 2
                } else {
                    vy
                };
                Some((dx, dy, dw, dh))
            }
        }
    }

    pub fn screen_to_canvas(&self, win: &Window, mx: usize, my: usize) -> Option<(isize, isize)> {
        let (vx, vy, vw, vh) = Self::workspace_rect(win)?;
        if mx < vx || mx >= vx + vw || my < vy || my >= vy + vh {
            return None;
        }
        let (dx, dy, dw, dh) = self.display_rect(win)?;
        let (pan_x, pan_y) = self.clamped_pan(vw, vh, dw, dh);
        let rx = (mx as isize) - (dx as isize) + (pan_x as isize);
        let ry = (my as isize) - (dy as isize) + (pan_y as isize);
        if rx < 0 || ry < 0 || rx >= dw as isize || ry >= dh as isize {
            return None;
        }
        let cx = ((rx as u64 * self.width as u64) / (dw.max(1) as u64)) as usize;
        let cy = ((ry as u64 * self.height as u64) / (dh.max(1) as u64)) as usize;
        Some((cx.min(self.width - 1) as isize, cy.min(self.height - 1) as isize))
    }

    fn clamped_pan(&self, vw: usize, vh: usize, dw: usize, dh: usize) -> (usize, usize) {
        if self.zoom == ZoomMode::Fit {
            return (0, 0);
        }
        let max_px = dw.saturating_sub(vw);
        let max_py = dh.saturating_sub(vh);
        (self.pan_x.min(max_px), self.pan_y.min(max_py))
    }

    fn canvas_to_screen(
        &self,
        win: &Window,
        cx: isize,
        cy: isize,
    ) -> Option<(isize, isize)> {
        let (_, _, vw, vh) = Self::workspace_rect(win)?;
        let (dx, dy, dw, dh) = self.display_rect(win)?;
        let (pan_x, pan_y) = self.clamped_pan(vw, vh, dw, dh);
        let sx = dx as isize - pan_x as isize
            + ((cx as i64 * dw as i64) / self.width.max(1) as i64) as isize;
        let sy = dy as isize - pan_y as isize
            + ((cy as i64 * dh as i64) / self.height.max(1) as i64) as isize;
        Some((sx, sy))
    }

    fn picker_layout(&self, win: &Window) -> Option<PickerLayout> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let pw = (cw.saturating_sub(48)).clamp(200, 460);
        let ph = (ch.saturating_sub(TOOLBAR_H + STATUS_H + 28)).clamp(120, 300);
        let px = ox + (cw.saturating_sub(pw)) / 2;
        let py = oy + TOOLBAR_H + (ch.saturating_sub(TOOLBAR_H + STATUS_H + ph)) / 2;
        let row_h = 20usize;
        let list_y = py + 28;
        let list_h = ph.saturating_sub(60);
        let vis_rows = (list_h / row_h).max(1);
        Some(PickerLayout {
            px,
            py,
            pw,
            ph,
            list_x: px + 8,
            list_y,
            list_w: pw.saturating_sub(16),
            row_h,
            vis_rows,
            cancel_x: px + pw.saturating_sub(72),
            cancel_y: py + ph.saturating_sub(26),
            cancel_w: 62,
            cancel_h: 19,
        })
    }

    fn layout_toolbar(&self, win: &Window) -> Vec<HitRect> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let right_lim = ox + cw.saturating_sub(4);
        let mut hits = Vec::with_capacity(48);

        // Row 1: Open, Save, New, Undo, Redo, SetBG | Markup Tools (+ Arrow & Text) | Size | Zoom
        let mut x = ox + 6;
        let y1 = oy + 3;
        let push1 = |hits: &mut Vec<HitRect>, cur_x: &mut usize, w: usize, cmd: ToolbarCmd| {
            if *cur_x + w <= right_lim {
                hits.push(HitRect { x: *cur_x, y: y1, w, h: 20, cmd });
                *cur_x += w + 2;
            } else {
                *cur_x = right_lim + 1;
            }
        };

        push1(&mut hits, &mut x, 38, ToolbarCmd::Open);
        push1(&mut hits, &mut x, 36, ToolbarCmd::Save);
        push1(&mut hits, &mut x, 30, ToolbarCmd::New);
        push1(&mut hits, &mut x, 36, ToolbarCmd::Undo);
        push1(&mut hits, &mut x, 36, ToolbarCmd::Redo);
        push1(&mut hits, &mut x, 42, ToolbarCmd::SetBg);
        x += 3;
        for tool in [
            EditTool::Brush,
            EditTool::Eraser,
            EditTool::Line,
            EditTool::Arrow,
            EditTool::Rect,
            EditTool::Circle,
            EditTool::Text,
            EditTool::Fill,
            EditTool::Crop,
            EditTool::Eyedropper,
        ] {
            push1(&mut hits, &mut x, 27, ToolbarCmd::Tool(tool));
        }
        x += 3;
        push1(&mut hits, &mut x, 30, ToolbarCmd::BrushSize);
        push1(&mut hits, &mut x, 30, ToolbarCmd::Zoom);

        // Row 2: Active swatch + 12 circular color dots | Rot90, FH, FV, B+, B-, C+, Gr, Sp, Iv, Bl, Sh | Apply/X
        let mut x2 = ox + 6 + 22; // reserve 16px circular live swatch + gap
        let y2 = oy + TB_ROW_H + 4;
        for i in 0..PALETTE_COLORS.len() {
            if x2 + 14 <= right_lim {
                hits.push(HitRect {
                    x: x2,
                    y: y2 + 2,
                    w: 14,
                    h: 14,
                    cmd: ToolbarCmd::Swatch(i),
                });
                x2 += 16;
            }
        }
        x2 += 5;
        let push2 = |hits: &mut Vec<HitRect>, cur_x: &mut usize, w: usize, cmd: ToolbarCmd| {
            if *cur_x + w <= right_lim {
                hits.push(HitRect { x: *cur_x, y: y2, w, h: 19, cmd });
                *cur_x += w + 2;
            } else {
                *cur_x = right_lim + 1;
            }
        };

        push2(&mut hits, &mut x2, 28, ToolbarCmd::Rot90);
        push2(&mut hits, &mut x2, 22, ToolbarCmd::FlipH);
        push2(&mut hits, &mut x2, 22, ToolbarCmd::FlipV);
        push2(&mut hits, &mut x2, 22, ToolbarCmd::Bright(18));
        push2(&mut hits, &mut x2, 22, ToolbarCmd::Bright(-18));
        push2(&mut hits, &mut x2, 22, ToolbarCmd::Contrast);
        push2(&mut hits, &mut x2, 22, ToolbarCmd::Grayscale);
        push2(&mut hits, &mut x2, 22, ToolbarCmd::Sepia);
        push2(&mut hits, &mut x2, 22, ToolbarCmd::Invert);
        push2(&mut hits, &mut x2, 22, ToolbarCmd::Blur);
        push2(&mut hits, &mut x2, 22, ToolbarCmd::Sharpen);
        if self.crop_rect.is_some() {
            x2 += 2;
            push2(&mut hits, &mut x2, 40, ToolbarCmd::ApplyCrop);
            push2(&mut hits, &mut x2, 18, ToolbarCmd::CancelCrop);
        }

        // Row 3: Apple Photo Filter Strip (Orig|Vivid|Warm|Cool|Noir|Mono) + Compare + Auto + Hist + Crop Aspects
        let mut x3 = ox + 6;
        let y3 = oy + TB_ROW_H * 2 + 4;
        let push3 = |hits: &mut Vec<HitRect>, cur_x: &mut usize, w: usize, cmd: ToolbarCmd| {
            if *cur_x + w <= right_lim {
                hits.push(HitRect { x: *cur_x, y: y3, w, h: 19, cmd });
                *cur_x += w + 3;
            } else {
                *cur_x = right_lim + 1;
            }
        };

        for flt in [
            PhotoFilter::Orig,
            PhotoFilter::Vivid,
            PhotoFilter::Warm,
            PhotoFilter::Cool,
            PhotoFilter::Noir,
            PhotoFilter::Mono,
        ] {
            let fw = match flt {
                PhotoFilter::Vivid => 38,
                PhotoFilter::Warm => 38,
                _ => 34,
            };
            push3(&mut hits, &mut x3, fw, ToolbarCmd::PhotoFilter(flt));
        }
        x3 += 3;
        push3(&mut hits, &mut x3, 52, ToolbarCmd::Compare);
        push3(&mut hits, &mut x3, 36, ToolbarCmd::AutoEnhance);
        push3(&mut hits, &mut x3, 34, ToolbarCmd::ToggleHist);

        if self.tool == EditTool::Crop {
            x3 += 4;
            for asp in [
                CropAspect::Free,
                CropAspect::Ratio16x9,
                CropAspect::Ratio4x3,
                CropAspect::Ratio1x1,
            ] {
                let aw = if asp == CropAspect::Free { 34 } else { 32 };
                push3(&mut hits, &mut x3, aw, ToolbarCmd::CropAspect(asp));
            }
        }

        hits
    }

    fn exec_toolbar_cmd(&mut self, cmd: ToolbarCmd) -> Option<PaintAction> {
        match cmd {
            ToolbarCmd::Open => {
                self.toggle_picker();
                None
            }
            ToolbarCmd::Save => match self.save_current() {
                Ok((p, _)) => Some(PaintAction::Saved(p)),
                Err(e) => Some(PaintAction::Notify(
                    String::from(i18n::tr("Save Failed", "保存失败")),
                    e,
                )),
            },
            ToolbarCmd::New => {
                self.new_blank(DEFAULT_CANVAS_W, DEFAULT_CANVAS_H);
                None
            }
            ToolbarCmd::Undo => {
                let _ = self.undo();
                None
            }
            ToolbarCmd::Redo => {
                let _ = self.redo();
                None
            }
            ToolbarCmd::SetBg => match self.save_for_wallpaper() {
                Ok(p) => Some(PaintAction::SetWallpaper(p)),
                Err(e) => Some(PaintAction::Notify(
                    String::from(i18n::tr("Wallpaper Failed", "壁纸设置失败")),
                    String::from(e),
                )),
            },
            ToolbarCmd::Tool(t) => {
                if self.text_cursor.is_some() && !self.text_buffer.is_empty() {
                    let _ = self.commit_text_annotation();
                } else {
                    self.text_cursor = None;
                    self.text_buffer.clear();
                }
                self.tool = t;
                self.drag_start = None;
                self.drag_curr = None;
                if t != EditTool::Crop {
                    self.crop_rect = None;
                }
                self.status = format!("Tool: {}", t.label());
                None
            }
            ToolbarCmd::BrushSize => {
                self.brush_idx = (self.brush_idx + 1) % BRUSH_RADII.len();
                self.status = format!("Size {}px", match self.brush_idx {
                    0 => 1,
                    1 => 3,
                    _ => 6,
                });
                None
            }
            ToolbarCmd::Zoom => {
                self.zoom = self.zoom.cycle();
                if self.zoom == ZoomMode::Fit {
                    self.pan_x = 0;
                    self.pan_y = 0;
                }
                self.status = format!("Zoom {}", self.zoom.status_pct());
                None
            }
            ToolbarCmd::Swatch(i) => {
                if let Some(&c) = PALETTE_COLORS.get(i) {
                    self.active_color = c;
                    self.active_swatch = Some(i);
                    self.sampled_rgb = Some(c);
                    self.status = format!("RGB({},{},{})", c.r, c.g, c.b);
                }
                None
            }
            ToolbarCmd::Rot90 => {
                self.rotate_90_cw();
                None
            }
            ToolbarCmd::FlipH => {
                self.flip_h();
                None
            }
            ToolbarCmd::FlipV => {
                self.flip_v();
                None
            }
            ToolbarCmd::Bright(d) => {
                self.adjust_brightness(d);
                None
            }
            ToolbarCmd::Contrast => {
                self.adjust_contrast();
                None
            }
            ToolbarCmd::Grayscale => {
                self.apply_grayscale();
                None
            }
            ToolbarCmd::Sepia => {
                self.apply_sepia();
                None
            }
            ToolbarCmd::Invert => {
                self.apply_invert();
                None
            }
            ToolbarCmd::Blur => {
                self.apply_blur();
                None
            }
            ToolbarCmd::Sharpen => {
                self.apply_sharpen();
                None
            }
            ToolbarCmd::PhotoFilter(flt) => {
                self.apply_photo_filter(flt);
                None
            }
            ToolbarCmd::Compare => {
                self.compare_original = !self.compare_original;
                self.status = String::from(if self.compare_original {
                    "Comparing Original"
                } else {
                    "Edited View"
                });
                None
            }
            ToolbarCmd::AutoEnhance => {
                self.auto_enhance();
                None
            }
            ToolbarCmd::ToggleHist => {
                self.show_histogram = !self.show_histogram;
                if self.show_histogram {
                    self.recompute_histogram();
                }
                None
            }
            ToolbarCmd::CropAspect(asp) => {
                self.set_crop_aspect(asp);
                None
            }
            ToolbarCmd::ApplyCrop => {
                let _ = self.apply_crop();
                None
            }
            ToolbarCmd::CancelCrop => {
                self.crop_rect = None;
                self.status = String::from("Crop cancelled");
                None
            }
        }
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> (bool, Option<PaintAction>) {
        if self.text_cursor.is_some() {
            match ev {
                KeyEvent::Enter => {
                    let _ = self.commit_text_annotation();
                    return (true, None);
                }
                KeyEvent::Escape => {
                    self.text_cursor = None;
                    self.text_buffer.clear();
                    self.status = String::from("Text cancelled");
                    return (true, None);
                }
                KeyEvent::Backspace => {
                    let _ = self.text_buffer.pop();
                    return (true, None);
                }
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                    if self.text_buffer.len() < MAX_TEXT_ANNOT_BYTES {
                        self.text_buffer.push(b as char);
                    }
                    return (true, None);
                }
                _ => return (false, None),
            }
        }
        if self.picker_open {
            match ev {
                KeyEvent::Escape => {
                    self.picker_open = false;
                    self.status = String::from("Ready");
                    return (true, None);
                }
                KeyEvent::Up => {
                    if self.picker_selected > 0 {
                        self.picker_selected -= 1;
                    }
                    return (true, None);
                }
                KeyEvent::Down => {
                    if !self.picker_items.is_empty()
                        && self.picker_selected + 1 < self.picker_items.len()
                    {
                        self.picker_selected += 1;
                    }
                    return (true, None);
                }
                KeyEvent::Enter => {
                    if let Some(p) = self.picker_items.get(self.picker_selected).cloned() {
                        match self.open_file(&p) {
                            Ok(_) => return (true, None),
                            Err(e) => {
                                self.status = e.clone();
                                return (
                                    true,
                                    Some(PaintAction::Notify(String::from("Open Failed"), e)),
                                );
                            }
                        }
                    }
                    return (true, None);
                }
                _ => return (false, None),
            }
        }

        match ev {
            KeyEvent::Ctrl(b'z') => (self.undo(), None),
            KeyEvent::Ctrl(b'y') => (self.redo(), None),
            KeyEvent::Ctrl(b's') => match self.save_current() {
                Ok((p, _)) => (true, Some(PaintAction::Saved(p))),
                Err(e) => (
                    true,
                    Some(PaintAction::Notify(String::from("Save Failed"), e)),
                ),
            },
            KeyEvent::Ctrl(b'o') => {
                self.toggle_picker();
                (true, None)
            }
            KeyEvent::Ctrl(b'n') => {
                self.new_blank(DEFAULT_CANVAS_W, DEFAULT_CANVAS_H);
                (true, None)
            }
            KeyEvent::Enter => {
                if self.crop_rect.is_some() {
                    let ok = self.apply_crop();
                    (ok, None)
                } else {
                    (false, None)
                }
            }
            KeyEvent::Escape => {
                if self.crop_rect.is_some() || self.drag_start.is_some() {
                    self.crop_rect = None;
                    self.drag_start = None;
                    self.drag_curr = None;
                    self.status = String::from("Cancelled");
                    (true, None)
                } else {
                    (false, None)
                }
            }
            KeyEvent::Char(b'r') | KeyEvent::Char(b'R') => {
                self.rotate_90_cw();
                (true, None)
            }
            KeyEvent::Char(b'h') | KeyEvent::Char(b'H') => {
                self.flip_h();
                (true, None)
            }
            KeyEvent::Char(b'v') | KeyEvent::Char(b'V') => {
                self.flip_v();
                (true, None)
            }
            KeyEvent::Char(b'g') | KeyEvent::Char(b'G') => {
                self.apply_grayscale();
                (true, None)
            }
            KeyEvent::Char(b'+') | KeyEvent::Char(b'=') => (self.scroll_by(1), None),
            KeyEvent::Char(b'-') => (self.scroll_by(-1), None),
            KeyEvent::Left if self.zoom != ZoomMode::Fit => {
                self.pan_x = self.pan_x.saturating_sub(24);
                (true, None)
            }
            KeyEvent::Right if self.zoom != ZoomMode::Fit => {
                self.pan_x = self.pan_x.saturating_add(24);
                (true, None)
            }
            KeyEvent::Up if self.zoom != ZoomMode::Fit => {
                self.pan_y = self.pan_y.saturating_sub(24);
                (true, None)
            }
            KeyEvent::Down if self.zoom != ZoomMode::Fit => {
                self.pan_y = self.pan_y.saturating_add(24);
                (true, None)
            }
            _ => (false, None),
        }
    }

    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        left: bool,
        right: bool,
        just_pressed: bool,
    ) -> (bool, Option<PaintAction>) {
        if !left && !right {
            self.last_pt = None;
            return (false, None);
        }

        // Open image modal swallows clicks when active.
        if self.picker_open && just_pressed && left {
            let Some(pl) = self.picker_layout(win) else {
                return (true, None);
            };
            if mx >= pl.cancel_x
                && mx < pl.cancel_x + pl.cancel_w
                && my >= pl.cancel_y
                && my < pl.cancel_y + pl.cancel_h
            {
                self.picker_open = false;
                self.status = String::from("Ready");
                return (true, None);
            }
            if mx < pl.px || mx >= pl.px + pl.pw || my < pl.py || my >= pl.py + pl.ph {
                self.picker_open = false;
                self.status = String::from("Ready");
                return (true, None);
            }
            if mx >= pl.list_x && mx < pl.list_x + pl.list_w && my >= pl.list_y {
                let rel_y = my - pl.list_y;
                let row = rel_y / pl.row_h;
                if row < pl.vis_rows {
                    let start = picker_scroll_offset(
                        self.picker_selected,
                        pl.vis_rows,
                        self.picker_items.len(),
                    );
                    let idx = start + row;
                    if let Some(path) = self.picker_items.get(idx).cloned() {
                        self.picker_selected = idx;
                        match self.open_file(&path) {
                            Ok(_) => return (true, None),
                            Err(e) => {
                                self.status = e.clone();
                                return (
                                    true,
                                    Some(PaintAction::Notify(String::from("Open Failed"), e)),
                                );
                            }
                        }
                    }
                }
            }
            return (true, None);
        }

        // Toolbar hit tests on left click down.
        let (_, oy) = win.client_origin();
        if just_pressed && left && my >= oy && my < oy + TOOLBAR_H {
            let hits = self.layout_toolbar(win);
            for hr in hits {
                if mx >= hr.x && mx < hr.x + hr.w && my >= hr.y && my < hr.y + hr.h {
                    let act = self.exec_toolbar_cmd(hr.cmd);
                    return (true, act);
                }
            }
            return (false, None);
        }

        if let Some((lx, ly)) = self.screen_to_canvas(win, mx, my) {
            if right {
                if just_pressed {
                    self.push_undo();
                }
                let (px0, py0) = self.last_pt.unwrap_or((lx, ly));
                self.stroke_line(px0, py0, lx, ly, 3, CANVAS_BG);
                self.last_pt = Some((lx, ly));
                self.dirty = true;
                return (true, None);
            }

            match self.tool {
                EditTool::Brush | EditTool::Eraser => {
                    if just_pressed {
                        self.push_undo();
                    }
                    let col = if self.tool == EditTool::Eraser {
                        CANVAS_BG
                    } else {
                        self.active_color
                    };
                    let rad = if self.tool == EditTool::Eraser {
                        self.brush_radius().max(1)
                    } else {
                        self.brush_radius()
                    };
                    let (px0, py0) = self.last_pt.unwrap_or((lx, ly));
                    self.stroke_line(px0, py0, lx, ly, rad, col);
                    self.last_pt = Some((lx, ly));
                    self.dirty = true;
                    return (true, None);
                }
                EditTool::Line
                | EditTool::Arrow
                | EditTool::Rect
                | EditTool::Circle
                | EditTool::Crop => {
                    if just_pressed {
                        self.drag_start = Some((lx, ly));
                        self.drag_curr = Some((lx, ly));
                        return (true, None);
                    }
                    if self.drag_start.is_some() {
                        self.drag_curr = Some((lx, ly));
                        return (true, None);
                    }
                }
                EditTool::Text => {
                    if just_pressed {
                        if self.text_cursor.is_some() && !self.text_buffer.is_empty() {
                            let _ = self.commit_text_annotation();
                        }
                        self.start_text_at(lx, ly);
                        return (true, None);
                    }
                }
                EditTool::Fill => {
                    if just_pressed {
                        self.push_undo();
                        self.flood_fill(lx, ly, self.active_color, FILL_TOLERANCE);
                        self.dirty = true;
                        self.recompute_histogram();
                        self.status = String::from("Filled");
                        return (true, None);
                    }
                }
                EditTool::Eyedropper => {
                    if just_pressed {
                        let _ = self.pick_color(lx, ly);
                        return (true, None);
                    }
                }
            }
        }

        self.last_pt = None;
        (false, None)
    }

    pub fn handle_mouse_release(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
    ) -> (bool, Option<PaintAction>) {
        let had_brush_stroke = self.last_pt.is_some();
        self.last_pt = None;
        let Some((x0, y0)) = self.drag_start.take() else {
            if had_brush_stroke {
                self.recompute_histogram();
            }
            return (false, None);
        };
        let (x1, y1) = self
            .screen_to_canvas(win, mx, my)
            .or(self.drag_curr)
            .unwrap_or((x0, y0));
        self.drag_curr = None;

        match self.tool {
            EditTool::Line => {
                self.push_undo();
                self.stroke_line(x0, y0, x1, y1, self.brush_radius(), self.active_color);
                self.dirty = true;
                self.recompute_histogram();
                (true, None)
            }
            EditTool::Arrow => {
                self.push_undo();
                self.draw_arrow_shape(x0, y0, x1, y1, self.brush_radius(), self.active_color);
                self.dirty = true;
                self.recompute_histogram();
                (true, None)
            }
            EditTool::Rect => {
                self.push_undo();
                self.draw_rect_shape(x0, y0, x1, y1, self.brush_radius(), self.active_color);
                self.dirty = true;
                self.recompute_histogram();
                (true, None)
            }
            EditTool::Circle => {
                self.push_undo();
                self.draw_ellipse_shape(x0, y0, x1, y1, self.brush_radius(), self.active_color);
                self.dirty = true;
                self.recompute_histogram();
                (true, None)
            }
            EditTool::Crop => {
                let (lx, ty, cw, ch) = self.constrain_crop_rect(x0, y0, x1, y1);
                if cw >= 8 && ch >= 8 {
                    self.crop_rect = Some((lx, ty, cw, ch));
                    self.status = format!("Crop {}x{} [Apply]", cw, ch);
                } else {
                    self.crop_rect = None;
                    self.status = String::from("Crop min 8x8");
                }
                (true, None)
            }
            _ => (false, None),
        }
    }

    #[allow(dead_code)]
    pub fn wants_keyboard(&self) -> bool {
        self.text_cursor.is_some()
    }

    #[allow(dead_code)]
    pub fn insert_text(&mut self, s: &str) -> bool {
        if self.text_cursor.is_none() || s.is_empty() {
            return false;
        }
        let mut inserted = false;
        for ch in s.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if self.text_buffer.len() + ch.len_utf8() <= MAX_TEXT_ANNOT_BYTES {
                self.text_buffer.push(ch);
                inserted = true;
            }
        }
        inserted
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if mx < ox || mx >= ox + cw || my < oy || my >= oy + ch {
            return self.clear_hover();
        }
        let mut next = PaintHover::None;
        let mut next_rect: Option<(usize, usize, usize, usize)> = None;

        if self.picker_open {
            if let Some(pl) = self.picker_layout(win) {
                if mx >= pl.cancel_x
                    && mx < pl.cancel_x + pl.cancel_w
                    && my >= pl.cancel_y
                    && my < pl.cancel_y + pl.cancel_h
                {
                    next = PaintHover::PickerCancel;
                } else {
                    let has_sb = self.picker_items.len() > pl.vis_rows;
                    if has_sb
                        && mx >= pl.list_x + pl.list_w.saturating_sub(10)
                        && mx < pl.list_x + pl.list_w
                        && my >= pl.list_y
                        && my < pl.list_y + pl.vis_rows * pl.row_h
                    {
                        next = PaintHover::PickerScrollbar;
                    } else if mx >= pl.list_x && mx < pl.list_x + pl.list_w && my >= pl.list_y {
                        let row = (my - pl.list_y) / pl.row_h;
                        if row < pl.vis_rows {
                            let start = picker_scroll_offset(
                                self.picker_selected,
                                pl.vis_rows,
                                self.picker_items.len(),
                            );
                            let idx = start + row;
                            if idx < self.picker_items.len() {
                                next = PaintHover::PickerRow(idx);
                            }
                        }
                    }
                }
            }
        } else if my >= oy && my < oy + TOOLBAR_H {
            for hr in self.layout_toolbar(win) {
                if mx >= hr.x && mx < hr.x + hr.w && my >= hr.y && my < hr.y + hr.h {
                    next = PaintHover::Toolbar(hr.cmd);
                    next_rect = Some((hr.x, hr.y, hr.w, hr.h));
                    break;
                }
            }
        }

        if next != self.hover || next_rect != self.hover_rect {
            self.hover = next;
            self.hover_rect = next_rect;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn clear_hover(&mut self) -> bool {
        if self.hover != PaintHover::None || self.hover_rect.is_some() {
            self.hover = PaintHover::None;
            self.hover_rect = None;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn render_themed(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 48 || ch < TOOLBAR_H + STATUS_H + 16 {
            return;
        }

        let is_light = pal.win_bg.r > 180;
        let studio_bg = if is_light {
            Color::rgb(228, 232, 240)
        } else {
            pal.term_bg
        };
        let toolbar_bg = if is_light {
            Color::rgb(246, 248, 252)
        } else {
            pal.surface_alt
        };
        let toolbar_div = pal.win_border;
        let status_bg = if is_light {
            Color::rgb(240, 243, 248)
        } else {
            pal.bar_bg
        };
        let btn_base = if is_light {
            Color::rgb(232, 236, 244)
        } else {
            Color::rgb(52, 58, 72)
        };
        let btn_hover = if is_light {
            Color::rgb(218, 224, 236)
        } else {
            Color::rgb(68, 76, 94)
        };
        let btn_disabled = if is_light {
            Color::rgb(240, 242, 247)
        } else {
            Color::rgb(38, 42, 52)
        };
        let btn_neutral_fg = pal.text_primary;
        let btn_border = if is_light {
            pal.win_border
        } else {
            Color::rgb(255, 255, 255)
        };
        let btn_border_alpha = if is_light { 160u8 } else { 36u8 };

        // Background + Apple Photos & Preview 3-row toolbar chrome
        fb.fill_rect(ox, oy, cw, ch, studio_bg);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, toolbar_bg);
        fb.draw_hline(ox, oy + TB_ROW_H, cw, toolbar_div);
        fb.draw_hline(ox, oy + TB_ROW_H * 2, cw, toolbar_div);
        fb.draw_hline(ox, oy + TOOLBAR_H - 1, cw, toolbar_div);

        // Live active circular color swatch on Row 2 left
        let sw_cx2 = (ox + 14) as isize * 2;
        let sw_cy2 = (oy + TB_ROW_H + 13) as isize * 2;
        fb.draw_circle_aa(sw_cx2, sw_cy2, 15, self.active_color);
        fb.draw_ring_aa(
            sw_cx2,
            sw_cy2,
            16,
            14,
            if is_light {
                Color::rgb(120, 128, 144)
            } else {
                color::WHITE
            },
            200,
        );

        // Render toolbar buttons & circular swatches from single-source-of-truth layout
        let hits = self.layout_toolbar(win);
        for hr in hits {
            let is_hov = self.hover == PaintHover::Toolbar(hr.cmd);
            match hr.cmd {
                ToolbarCmd::Swatch(i) => {
                    if let Some(&col) = PALETTE_COLORS.get(i) {
                        let cx2 = (hr.x + hr.w / 2) as isize * 2;
                        let cy2 = (hr.y + hr.h / 2) as isize * 2;
                        let selected = self.active_swatch == Some(i);
                        fb.draw_circle_aa(cx2, cy2, 11, col);
                        // Subtle contrast rim so white in Light mode & black in Dark mode stay crisp
                        let rim_col = if is_light {
                            Color::rgb(0, 0, 0)
                        } else {
                            Color::rgb(255, 255, 255)
                        };
                        fb.draw_ring_aa(cx2, cy2, 12, 10, rim_col, 68);
                        if selected {
                            // Apple double-ring halo around active swatch
                            fb.draw_ring_aa(cx2, cy2, 13, 11, toolbar_bg, 255);
                            fb.draw_ring_aa(cx2, cy2, 16, 13, pal.accent, 250);
                        } else if is_hov {
                            fb.draw_ring_aa(
                                cx2,
                                cy2,
                                15,
                                13,
                                if is_light {
                                    Color::rgb(64, 72, 88)
                                } else {
                                    color::WHITE
                                },
                                180,
                            );
                        }
                    }
                }
                ToolbarCmd::Open => {
                    let bg = if is_hov {
                        pal.accent.lighten(20)
                    } else if is_light {
                        Color::rgb(220, 234, 255)
                    } else {
                        Color::rgb(52, 84, 148)
                    };
                    let fg = if is_light && !is_hov {
                        pal.accent
                    } else {
                        color::WHITE
                    };
                    draw_studio_btn(fb, hr, "Open", bg, fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::Save => {
                    let bg = if is_hov { pal.accent.lighten(22) } else { pal.accent };
                    draw_studio_btn(fb, hr, "Save", bg, color::WHITE, btn_border, 48);
                }
                ToolbarCmd::New => {
                    let bg = if is_hov { btn_hover } else { btn_base };
                    draw_studio_btn(fb, hr, "New", bg, btn_neutral_fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::Undo => {
                    let disabled = self.undo.is_empty();
                    let bg = if disabled {
                        btn_disabled
                    } else if is_hov {
                        btn_hover
                    } else {
                        btn_base
                    };
                    let fg = if disabled { pal.text_muted } else { btn_neutral_fg };
                    draw_studio_btn(fb, hr, "Undo", bg, fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::Redo => {
                    let disabled = self.redo.is_empty();
                    let bg = if disabled {
                        btn_disabled
                    } else if is_hov {
                        btn_hover
                    } else {
                        btn_base
                    };
                    let fg = if disabled { pal.text_muted } else { btn_neutral_fg };
                    draw_studio_btn(fb, hr, "Redo", bg, fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::SetBg => {
                    let base = Color::rgb(36, 152, 88);
                    let bg = if is_hov { base.lighten(22) } else { base };
                    draw_studio_btn(fb, hr, "SetBG", bg, color::WHITE, btn_border, 48);
                }
                ToolbarCmd::Tool(t) => {
                    let active = self.tool == t;
                    let bg = if active {
                        if is_hov { pal.accent.lighten(16) } else { pal.accent }
                    } else if is_hov {
                        btn_hover
                    } else {
                        btn_base
                    };
                    let fg = if active { color::WHITE } else { btn_neutral_fg };
                    draw_studio_btn(fb, hr, t.short_label(), bg, fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::BrushSize => {
                    let lbl = match self.brush_idx {
                        0 => "1px",
                        1 => "3px",
                        _ => "6px",
                    };
                    let bg = if is_hov { btn_hover } else { btn_base };
                    draw_studio_btn(fb, hr, lbl, bg, btn_neutral_fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::Zoom => {
                    let bg = if is_hov { btn_hover } else { btn_base };
                    draw_studio_btn(
                        fb,
                        hr,
                        self.zoom.label(),
                        bg,
                        btn_neutral_fg,
                        btn_border,
                        btn_border_alpha,
                    );
                }
                ToolbarCmd::Rot90
                | ToolbarCmd::FlipH
                | ToolbarCmd::FlipV
                | ToolbarCmd::Bright(_)
                | ToolbarCmd::Contrast
                | ToolbarCmd::Grayscale
                | ToolbarCmd::Sepia
                | ToolbarCmd::Invert
                | ToolbarCmd::Blur
                | ToolbarCmd::Sharpen => {
                    let lbl = match hr.cmd {
                        ToolbarCmd::Rot90 => "Rot",
                        ToolbarCmd::FlipH => "FH",
                        ToolbarCmd::FlipV => "FV",
                        ToolbarCmd::Bright(d) => {
                            if d > 0 { "B+" } else { "B-" }
                        }
                        ToolbarCmd::Contrast => "C+",
                        ToolbarCmd::Grayscale => "Gr",
                        ToolbarCmd::Sepia => "Sp",
                        ToolbarCmd::Invert => "Iv",
                        ToolbarCmd::Blur => "Bl",
                        ToolbarCmd::Sharpen => "Sh",
                        _ => "",
                    };
                    let bg = if is_hov { btn_hover } else { btn_base };
                    draw_studio_btn(fb, hr, lbl, bg, btn_neutral_fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::PhotoFilter(flt) => {
                    let active = self.active_filter == flt && !self.compare_original;
                    let bg = if active {
                        if is_hov { pal.accent.lighten(16) } else { pal.accent }
                    } else if is_hov {
                        btn_hover
                    } else {
                        btn_base
                    };
                    let fg = if active { color::WHITE } else { btn_neutral_fg };
                    draw_studio_btn(fb, hr, flt.label(), bg, fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::Compare => {
                    let active = self.compare_original;
                    let bg = if active {
                        if is_hov { Color::rgb(255, 174, 42) } else { Color::rgb(234, 148, 18) }
                    } else if is_hov {
                        btn_hover
                    } else {
                        btn_base
                    };
                    let fg = if active { color::WHITE } else { btn_neutral_fg };
                    draw_studio_btn(fb, hr, "Compare", bg, fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::AutoEnhance => {
                    let base = Color::rgb(88, 86, 214);
                    let bg = if is_hov { base.lighten(20) } else { base };
                    draw_studio_btn(fb, hr, "Auto", bg, color::WHITE, btn_border, 48);
                }
                ToolbarCmd::ToggleHist => {
                    let active = self.show_histogram;
                    let bg = if active {
                        if is_hov { pal.accent.lighten(16) } else { pal.accent }
                    } else if is_hov {
                        btn_hover
                    } else {
                        btn_base
                    };
                    let fg = if active { color::WHITE } else { btn_neutral_fg };
                    draw_studio_btn(fb, hr, "Hist", bg, fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::CropAspect(asp) => {
                    let active = self.crop_aspect == asp;
                    let bg = if active {
                        if is_hov { pal.accent.lighten(16) } else { pal.accent }
                    } else if is_hov {
                        btn_hover
                    } else {
                        btn_base
                    };
                    let fg = if active { color::WHITE } else { btn_neutral_fg };
                    draw_studio_btn(fb, hr, asp.label(), bg, fg, btn_border, btn_border_alpha);
                }
                ToolbarCmd::ApplyCrop => {
                    let base = Color::rgb(36, 152, 88);
                    let bg = if is_hov { base.lighten(20) } else { base };
                    draw_studio_btn(fb, hr, "Apply", bg, color::WHITE, btn_border, 48);
                }
                ToolbarCmd::CancelCrop => {
                    let base = Color::rgb(215, 58, 73);
                    let bg = if is_hov { base.lighten(20) } else { base };
                    draw_studio_btn(fb, hr, "X", bg, color::WHITE, btn_border, 48);
                }
            }
        }

        // Workspace canvas rendering with subtle checkerboard backdrop + soft shadow elevation
        if let (Some((vx, vy, vw, vh)), Some((dx, dy, dw, dh))) =
            (Self::workspace_rect(win), self.display_rect(win))
        {
            let (pan_x, pan_y) = self.clamped_pan(vw, vh, dw, dh);
            let vis_x0 = dx.max(vx);
            let vis_y0 = dy.max(vy);
            let vis_x1 = (dx + dw).saturating_sub(pan_x).min(vx + vw);
            let vis_y1 = (dy + dh).saturating_sub(pan_y).min(vy + vh);

            if vis_x0 < vis_x1 && vis_y0 < vis_y1 {
                let vis_w = vis_x1 - vis_x0;
                let vis_h = vis_y1 - vis_y0;
                // Sleek soft drop shadow beneath the active image canvas
                let frame_pad = 4usize;
                let fx = vis_x0.saturating_sub(frame_pad).max(ox + 2);
                let fy = vis_y0.saturating_sub(frame_pad).max(oy + TOOLBAR_H + 2);
                let fx1 = (vis_x1 + frame_pad).min(ox + cw.saturating_sub(2));
                let fy1 = (vis_y1 + frame_pad).min(oy + ch.saturating_sub(STATUS_H + 2));
                let fw = fx1.saturating_sub(fx);
                let fh = fy1.saturating_sub(fy);
                if fw >= 8 && fh >= 8 {
                    fb.draw_soft_shadow(
                        fx,
                        fy,
                        fw,
                        fh,
                        5,
                        10,
                        4,
                        if is_light { 56 } else { 128 },
                    );
                    // Subtle 6x6 checkerboard framing collar around the canvas
                    let (cb_a, cb_b) = if is_light {
                        (Color::rgb(244, 246, 250), Color::rgb(218, 224, 234))
                    } else {
                        (Color::rgb(46, 50, 62), Color::rgb(34, 38, 48))
                    };
                    draw_checkerboard_collar(fb, fx, fy, fw, fh, vis_x0, vis_y0, vis_x1, vis_y1, cb_a, cb_b);
                    fb.draw_rounded_rect_outline(
                        fx,
                        fy,
                        fw,
                        fh,
                        4,
                        if is_light {
                            Color::rgb(186, 194, 208)
                        } else {
                            Color::rgb(78, 86, 106)
                        },
                    );
                }

                let (src_w, src_h, src_slice): (usize, usize, &[Color]) =
                    if self.compare_original {
                        if let Some((ow, oh, ref opx)) = self.original_pixels {
                            if ow > 0 && oh > 0 && opx.len() >= ow * oh {
                                (ow, oh, opx.as_slice())
                            } else {
                                (self.width, self.height, self.pixels.as_slice())
                            }
                        } else {
                            (self.width, self.height, self.pixels.as_slice())
                        }
                    } else {
                        (self.width, self.height, self.pixels.as_slice())
                    };
                for sy in vis_y0..vis_y1 {
                    let img_y = (((sy - dy + pan_y) as u64 * src_h as u64)
                        / dh.max(1) as u64) as usize;
                    let row_off = img_y.min(src_h - 1) * src_w;
                    for sx in vis_x0..vis_x1 {
                        let img_x = (((sx - dx + pan_x) as u64 * src_w as u64)
                            / dw.max(1) as u64) as usize;
                        fb.put_pixel(sx, sy, src_slice[row_off + img_x.min(src_w - 1)]);
                    }
                }
                if self.compare_original && vis_w >= 84 && vis_h >= 28 {
                    let bx = vis_x0 + 8;
                    let by = vis_y0 + 8;
                    fb.fill_rounded_rect_alpha(bx, by, 68, 20, 7, Color::rgb(18, 20, 28), 210);
                    fb.draw_rounded_rect_outline_alpha(bx, by, 68, 20, 7, color::WHITE, 90);
                    ttf::draw_str(fb, bx + 10, by + 4, "Original", 11, color::WHITE, 52);
                }
            }

            // Live drag preview for Line / Arrow / Rect / Circle / Aspect-Constrained Crop
            if let (Some((cx0, cy0)), Some((cx1, cy1))) = (self.drag_start, self.drag_curr) {
                let clip = (vx, vy, vx + vw, vy + vh);
                if self.tool == EditTool::Crop {
                    let (rx, ry, rw, rh) = self.constrain_crop_rect(cx0, cy0, cx1, cy1);
                    if let (Some((sx0, sy0)), Some((sx1, sy1))) = (
                        self.canvas_to_screen(win, rx as isize, ry as isize),
                        self.canvas_to_screen(
                            win,
                            (rx + rw).saturating_sub(1) as isize,
                            (ry + rh).saturating_sub(1) as isize,
                        ),
                    ) {
                        preview_rect(fb, sx0, sy0, sx1, sy1, clip, Color::rgb(255, 214, 64), true);
                        draw_crop_thirds_and_handles(fb, sx0, sy0, sx1, sy1, clip);
                    }
                } else if let (Some((sx0, sy0)), Some((sx1, sy1))) = (
                    self.canvas_to_screen(win, cx0, cy0),
                    self.canvas_to_screen(win, cx1, cy1),
                ) {
                    match self.tool {
                        EditTool::Line => {
                            preview_line(fb, sx0, sy0, sx1, sy1, clip, self.active_color);
                        }
                        EditTool::Arrow => {
                            preview_arrow(fb, sx0, sy0, sx1, sy1, clip, self.active_color);
                        }
                        EditTool::Rect => {
                            preview_rect(fb, sx0, sy0, sx1, sy1, clip, self.active_color, false);
                        }
                        EditTool::Circle => {
                            preview_ellipse(fb, sx0, sy0, sx1, sy1, clip, self.active_color);
                        }
                        _ => {}
                    }
                }
            }

            // Persistent active crop selection box (dimmed exterior + 3x3 Rule-of-Thirds + corner L-brackets)
            if let Some((rx, ry, rw, rh)) = self.crop_rect {
                if let (Some((sx0, sy0)), Some((sx1, sy1))) = (
                    self.canvas_to_screen(win, rx as isize, ry as isize),
                    self.canvas_to_screen(
                        win,
                        (rx + rw).saturating_sub(1) as isize,
                        (ry + rh).saturating_sub(1) as isize,
                    ),
                ) {
                    let clip = (vx, vy, vx + vw, vy + vh);
                    let cx0 = (sx0.max(vis_x0 as isize) as usize).min(vis_x1);
                    let cy0 = (sy0.max(vis_y0 as isize) as usize).min(vis_y1);
                    let cx1 = ((sx1 + 1).max(vis_x0 as isize) as usize).min(vis_x1);
                    let cy1 = ((sy1 + 1).max(vis_y0 as isize) as usize).min(vis_y1);
                    if cy0 > vis_y0 {
                        fb.fill_rect_alpha(vis_x0, vis_y0, vis_x1 - vis_x0, cy0 - vis_y0, color::BLACK, 92);
                    }
                    if vis_y1 > cy1 {
                        fb.fill_rect_alpha(vis_x0, cy1, vis_x1 - vis_x0, vis_y1 - cy1, color::BLACK, 92);
                    }
                    if cx0 > vis_x0 && cy1 > cy0 {
                        fb.fill_rect_alpha(vis_x0, cy0, cx0 - vis_x0, cy1 - cy0, color::BLACK, 92);
                    }
                    if vis_x1 > cx1 && cy1 > cy0 {
                        fb.fill_rect_alpha(cx1, cy0, vis_x1 - cx1, cy1 - cy0, color::BLACK, 92);
                    }
                    preview_rect(fb, sx0, sy0, sx1, sy1, clip, Color::rgb(255, 214, 64), true);
                    draw_crop_thirds_and_handles(fb, sx0, sy0, sx1, sy1, clip);
                }
            }

            // Inline Apple Preview Text Annotation Live Preview + Caret
            if let Some((tx, ty)) = self.text_cursor {
                if let Some((sx, sy)) = self.canvas_to_screen(win, tx, ty) {
                    if sx >= vx as isize && sy >= vy as isize {
                        let px_sz: u16 = match self.brush_idx {
                            0 => 12,
                            1 => 16,
                            _ => 22,
                        };
                        let bx = sx as usize;
                        let by = sy as usize;
                        let tw = ttf::text_width_px(&self.text_buffer, px_sz);
                        let box_w = (tw + 14).clamp(48, (vx + vw).saturating_sub(bx + 4).max(48));
                        let box_h = (px_sz as usize + 8).min((vy + vh).saturating_sub(by + 2).max(16));
                        if bx + box_w <= vx + vw && by + box_h <= vy + vh {
                            fb.fill_rounded_rect_alpha(
                                bx.saturating_sub(3),
                                by.saturating_sub(2),
                                box_w,
                                box_h,
                                5,
                                Color::rgb(20, 24, 34),
                                128,
                            );
                            fb.draw_rounded_rect_outline(
                                bx.saturating_sub(3),
                                by.saturating_sub(2),
                                box_w,
                                box_h,
                                5,
                                pal.accent,
                            );
                            if !self.text_buffer.is_empty() {
                                ttf::draw_str(fb, bx, by + 1, &self.text_buffer, px_sz, self.active_color, box_w.saturating_sub(8));
                            }
                            let caret_x = bx + tw.min(box_w.saturating_sub(10));
                            fb.fill_rect(caret_x, by + 1, 2, px_sz as usize, pal.accent);
                        }
                    }
                }
            }

            // Floating Translucent 64-Bin RGB / Luma Histogram Card at bottom-right of canvas
            if self.show_histogram && vw >= 164 && vh >= 92 {
                let hw = 148usize;
                let hh = 78usize;
                let hx = vx + vw.saturating_sub(hw + 6);
                let hy = vy + vh.saturating_sub(hh + 6);
                draw_histogram_card(fb, hx, hy, hw, hh, &self.histogram, !is_light);
            }
        }

        // Bottom status bar (TrueType with pixel-accurate clipping, safe for CJK filenames!)
        let sy = oy + ch.saturating_sub(STATUS_H);
        fb.fill_rect(ox, sy, cw, STATUS_H, status_bg);
        fb.draw_hline(ox, sy, cw, toolbar_div);
        let fname = self
            .current_path
            .as_deref()
            .and_then(|p| p.rsplit('/').next())
            .unwrap_or("Untitled");
        let dirty_mark = if self.dirty { "*" } else { "" };
        let rgb_str = match self.sampled_rgb {
            Some(c) => format!("RGB({},{},{})", c.r, c.g, c.b),
            None => format!(
                "RGB({},{},{})",
                self.active_color.r, self.active_color.g, self.active_color.b
            ),
        };
        let line = format!(
            "{}{}  |  {}x{}  |  {}  |  {}  |  {}  |  U:{}  |  {}",
            fname,
            dirty_mark,
            self.width,
            self.height,
            self.tool.label(),
            self.zoom.status_pct(),
            rgb_str,
            self.undo.len(),
            self.status
        );
        let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
        let st_ty = sy + if has_ttf {
            STATUS_H.saturating_sub(11) / 2
        } else {
            STATUS_H.saturating_sub(8) / 2
        };
        ttf::draw_str(fb, ox + 8, st_ty, &line, 11, pal.text_muted, cw.saturating_sub(16));

        // Floating Apple tooltip when hovering a toolbar button or swatch
        if !self.picker_open {
            if let (PaintHover::Toolbar(cmd), Some((hx, hy, hw, _))) = (self.hover, self.hover_rect) {
                let tip = toolbar_tooltip(cmd);
                let tip_cx = hx + hw / 2;
                let tip_bottom = hy.saturating_sub(2).max(32);
                fb.draw_apple_tooltip(tip_cx, tip_bottom, tip, !is_light);
            }
        }

        // Modal Open Image Picker overlay
        if self.picker_open {
            self.render_picker(fb, win, pal);
        }
    }

    #[allow(dead_code)]
    pub fn render(&self, fb: &mut Framebuffer, win: &Window) {
        self.render_themed(fb, win, Theme::Dark.palette());
    }

    fn render_picker(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let Some(pl) = self.picker_layout(win) else {
            return;
        };
        let is_light = pal.win_bg.r > 180;
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        fb.fill_rect_alpha(ox, oy, cw, ch, color::BLACK, if is_light { 36 } else { 88 });

        let (glass_tint, glass_alpha, border_alpha) = if is_light {
            (Color::rgb(248, 250, 254), 228u8, 170u8)
        } else {
            (Color::rgb(24, 28, 38), 218u8, 86u8)
        };
        fb.draw_soft_shadow(pl.px, pl.py, pl.pw, pl.ph, 12, 14, 6, if is_light { 86 } else { 154 });
        fb.draw_glass_panel(
            pl.px,
            pl.py,
            pl.pw,
            pl.ph,
            12,
            glass_tint,
            glass_alpha,
            pal.win_border,
            border_alpha,
            true,
        );
        fb.draw_hline(pl.px + 8, pl.py + 25, pl.pw.saturating_sub(16), pal.win_border);

        let title = i18n::tr("Open Image", "打开图片");
        ttf::draw_str(
            fb,
            pl.px + 12,
            pl.py + 6,
            title,
            13,
            pal.text_primary,
            pl.pw.saturating_sub(90),
        );
        let count_lbl = format!("{} files", self.picker_items.len());
        let cw_lbl = ttf::text_width_px(&count_lbl, 11);
        if pl.pw > cw_lbl + 110 {
            ttf::draw_str(
                fb,
                pl.px + pl.pw - cw_lbl - 12,
                pl.py + 8,
                &count_lbl,
                11,
                pal.text_muted,
                cw_lbl + 4,
            );
        }

        let has_sb = self.picker_items.len() > pl.vis_rows;
        let row_w = if has_sb {
            pl.list_w.saturating_sub(10)
        } else {
            pl.list_w
        };

        if self.picker_items.is_empty() {
            ttf::draw_str(
                fb,
                pl.list_x + 8,
                pl.list_y + 12,
                i18n::tr("No image files found", "未找到图片文件"),
                12,
                pal.text_muted,
                row_w.saturating_sub(12),
            );
        } else {
            let start = picker_scroll_offset(
                self.picker_selected,
                pl.vis_rows,
                self.picker_items.len(),
            );
            let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
            for row in 0..pl.vis_rows {
                let idx = start + row;
                let Some(path) = self.picker_items.get(idx) else {
                    break;
                };
                let ry = pl.list_y + row * pl.row_h;
                let selected = idx == self.picker_selected;
                let hovered = self.hover == PaintHover::PickerRow(idx);
                if selected {
                    fb.fill_rounded_rect(pl.list_x, ry, row_w, pl.row_h - 1, 6, pal.accent);
                } else if hovered {
                    let hbg = if is_light {
                        Color::rgb(226, 232, 244)
                    } else {
                        Color::rgb(46, 52, 68)
                    };
                    fb.fill_rounded_rect(pl.list_x, ry, row_w, pl.row_h - 1, 6, hbg);
                } else if row % 2 == 1 {
                    let alt = if is_light {
                        Color::rgb(238, 242, 248)
                    } else {
                        Color::rgb(32, 36, 48)
                    };
                    fb.fill_rounded_rect_alpha(pl.list_x, ry, row_w, pl.row_h - 1, 5, alt, 140);
                }
                let ty = ry + if has_ttf {
                    pl.row_h.saturating_sub(12) / 2
                } else {
                    pl.row_h.saturating_sub(8) / 2
                };
                ttf::draw_str(
                    fb,
                    pl.list_x + 8,
                    ty,
                    path,
                    12,
                    if selected { color::WHITE } else { pal.text_primary },
                    row_w.saturating_sub(14),
                );
            }
            if has_sb {
                fb.draw_apple_scrollbar(
                    pl.list_x + pl.list_w.saturating_sub(7),
                    pl.list_y,
                    pl.vis_rows * pl.row_h,
                    start,
                    pl.vis_rows,
                    self.picker_items.len(),
                    self.hover == PaintHover::PickerScrollbar,
                    !is_light,
                );
            }
        }

        let cancel_hov = self.hover == PaintHover::PickerCancel;
        let cancel_bg = if cancel_hov {
            if is_light {
                Color::rgb(218, 224, 236)
            } else {
                Color::rgb(86, 94, 114)
            }
        } else if is_light {
            Color::rgb(232, 236, 244)
        } else {
            Color::rgb(64, 70, 86)
        };
        draw_studio_btn(
            fb,
            HitRect {
                x: pl.cancel_x,
                y: pl.cancel_y,
                w: pl.cancel_w,
                h: pl.cancel_h,
                cmd: ToolbarCmd::Open,
            },
            i18n::tr("Cancel", "取消"),
            cancel_bg,
            pal.text_primary,
            pal.win_border,
            if is_light { 160 } else { 64 },
        );
    }
}

#[inline]
fn color_dist(a: Color, b: Color) -> i32 {
    (a.r as i32 - b.r as i32).abs()
        + (a.g as i32 - b.g as i32).abs()
        + (a.b as i32 - b.b as i32).abs()
}

fn picker_priority(abs_path: &str) -> u8 {
    if abs_path.starts_with("/home/wmos/Pictures/") {
        0
    } else if abs_path.starts_with("/home/wmos/Desktop/") {
        1
    } else if abs_path.starts_with("/home/wmos/Downloads/") {
        2
    } else if abs_path.starts_with("/disk/Media/") {
        3
    } else if abs_path.starts_with("/disk/") {
        4
    } else {
        5
    }
}

fn picker_scroll_offset(selected: usize, vis: usize, len: usize) -> usize {
    if len <= vis {
        return 0;
    }
    selected
        .saturating_sub(vis / 2)
        .min(len.saturating_sub(vis))
}

fn toolbar_tooltip(cmd: ToolbarCmd) -> &'static str {
    match cmd {
        ToolbarCmd::Open => i18n::tr("Open Image (Ctrl+O)", "打开图片 (Ctrl+O)"),
        ToolbarCmd::Save => i18n::tr("Save PNG (Ctrl+S)", "保存图片 (Ctrl+S)"),
        ToolbarCmd::New => i18n::tr("New Canvas (Ctrl+N)", "新建画布 (Ctrl+N)"),
        ToolbarCmd::Undo => i18n::tr("Undo (Ctrl+Z)", "撤销 (Ctrl+Z)"),
        ToolbarCmd::Redo => i18n::tr("Redo (Ctrl+Y)", "重做 (Ctrl+Y)"),
        ToolbarCmd::SetBg => i18n::tr("Set as Wallpaper", "设为桌面壁纸"),
        ToolbarCmd::Tool(EditTool::Brush) => i18n::tr("Brush", "画笔"),
        ToolbarCmd::Tool(EditTool::Eraser) => i18n::tr("Eraser", "橡皮擦"),
        ToolbarCmd::Tool(EditTool::Line) => i18n::tr("Line", "直线"),
        ToolbarCmd::Tool(EditTool::Arrow) => i18n::tr("Arrow Markup", "箭头标注"),
        ToolbarCmd::Tool(EditTool::Rect) => i18n::tr("Rectangle", "矩形"),
        ToolbarCmd::Tool(EditTool::Circle) => i18n::tr("Ellipse", "椭圆"),
        ToolbarCmd::Tool(EditTool::Text) => i18n::tr("Text Markup", "文字标注"),
        ToolbarCmd::Tool(EditTool::Fill) => i18n::tr("Fill", "油漆桶填充"),
        ToolbarCmd::Tool(EditTool::Crop) => i18n::tr("Crop", "裁剪"),
        ToolbarCmd::Tool(EditTool::Eyedropper) => i18n::tr("Eyedropper", "吸管取色"),
        ToolbarCmd::BrushSize => i18n::tr("Brush Size", "画笔粗细"),
        ToolbarCmd::Zoom => i18n::tr("Zoom Mode", "缩放比例"),
        ToolbarCmd::Swatch(i) => PALETTE_NAMES.get(i).copied().unwrap_or("Color"),
        ToolbarCmd::Rot90 => i18n::tr("Rotate 90 deg", "顺时针旋转 90°"),
        ToolbarCmd::FlipH => i18n::tr("Flip Horizontal", "水平翻转"),
        ToolbarCmd::FlipV => i18n::tr("Flip Vertical", "垂直翻转"),
        ToolbarCmd::Bright(d) => {
            if d > 0 {
                i18n::tr("Brightness +", "增加亮度")
            } else {
                i18n::tr("Brightness -", "降低亮度")
            }
        }
        ToolbarCmd::Contrast => i18n::tr("Contrast +", "增强对比度"),
        ToolbarCmd::Grayscale => i18n::tr("Grayscale", "黑白灰度"),
        ToolbarCmd::Sepia => i18n::tr("Sepia Tone", "复古怀旧"),
        ToolbarCmd::Invert => i18n::tr("Invert Colors", "反色滤镜"),
        ToolbarCmd::Blur => i18n::tr("Box Blur 3x3", "柔和模糊"),
        ToolbarCmd::Sharpen => i18n::tr("Sharpen", "锐化增强"),
        ToolbarCmd::PhotoFilter(PhotoFilter::Orig) => i18n::tr("Original Photo", "还原原图"),
        ToolbarCmd::PhotoFilter(PhotoFilter::Vivid) => i18n::tr("Vivid Filter", "鲜明滤镜"),
        ToolbarCmd::PhotoFilter(PhotoFilter::Warm) => i18n::tr("Warm Filter", "暖调滤镜"),
        ToolbarCmd::PhotoFilter(PhotoFilter::Cool) => i18n::tr("Cool Filter", "冷调滤镜"),
        ToolbarCmd::PhotoFilter(PhotoFilter::Noir) => i18n::tr("Noir Filter", "反差黑白"),
        ToolbarCmd::PhotoFilter(PhotoFilter::Mono) => i18n::tr("Mono Filter", "柔和单色"),
        ToolbarCmd::Compare => i18n::tr("Compare Original", "原图对比"),
        ToolbarCmd::AutoEnhance => i18n::tr("Auto Enhance", "一键自动增强"),
        ToolbarCmd::ToggleHist => i18n::tr("RGB/Luma Histogram", "实时直方图"),
        ToolbarCmd::CropAspect(CropAspect::Free) => i18n::tr("Free Crop", "自由裁剪"),
        ToolbarCmd::CropAspect(CropAspect::Ratio16x9) => i18n::tr("16:9 Crop", "16:9 裁剪"),
        ToolbarCmd::CropAspect(CropAspect::Ratio4x3) => i18n::tr("4:3 Crop", "4:3 裁剪"),
        ToolbarCmd::CropAspect(CropAspect::Ratio1x1) => i18n::tr("1:1 Square Crop", "1:1 正方形裁剪"),
        ToolbarCmd::ApplyCrop => i18n::tr("Apply Crop (Enter)", "确认裁剪 (Enter)"),
        ToolbarCmd::CancelCrop => i18n::tr("Cancel Crop (Esc)", "取消裁剪 (Esc)"),
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_checkerboard_collar(
    fb: &mut Framebuffer,
    fx: usize,
    fy: usize,
    fw: usize,
    fh: usize,
    ix0: usize,
    iy0: usize,
    ix1: usize,
    iy1: usize,
    col_a: Color,
    col_b: Color,
) {
    let cell = 4usize;
    for py in fy..(fy + fh) {
        let cy = (py - fy) / cell;
        for px in fx..(fx + fw) {
            if px >= ix0 && px < ix1 && py >= iy0 && py < iy1 {
                continue;
            }
            let cx = (px - fx) / cell;
            let c = if ((cx + cy) & 1) == 0 { col_a } else { col_b };
            fb.put_pixel(px, py, c);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_studio_btn(
    fb: &mut Framebuffer,
    hr: HitRect,
    label: &str,
    bg: Color,
    fg: Color,
    border: Color,
    border_alpha: u8,
) {
    fb.fill_rounded_rect(hr.x, hr.y, hr.w, hr.h, 5, bg);
    fb.draw_rounded_rect_outline_alpha(hr.x, hr.y, hr.w, hr.h, 5, border, border_alpha);
    let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    let max_w = hr.w.saturating_sub(2);
    let tw = ttf::text_width_px(label, 11).min(max_w);
    let tx = hr.x + hr.w.saturating_sub(tw) / 2;
    let ty = hr.y + if has_ttf {
        hr.h.saturating_sub(11) / 2
    } else {
        hr.h.saturating_sub(8) / 2
    };
    ttf::draw_str(fb, tx, ty, label, 11, fg, max_w);
}

fn fit_aspect(src_w: usize, src_h: usize, max_w: usize, max_h: usize) -> (usize, usize) {
    if src_w == 0 || src_h == 0 || max_w == 0 || max_h == 0 {
        return (1, 1);
    }
    if (src_w as u64) * (max_h as u64) >= (max_w as u64) * (src_h as u64) {
        let w = max_w.max(1);
        let h = (((src_h as u64) * (w as u64)) / (src_w as u64).max(1)).max(1) as usize;
        (w, h.min(max_h))
    } else {
        let h = max_h.max(1);
        let w = (((src_w as u64) * (h as u64)) / (src_h as u64).max(1)).max(1) as usize;
        (w.min(max_w), h)
    }
}

/// Pure-integer bilinear downscaler preserving aspect ratio inside `(max_w, max_h)`.
fn downscale_if_needed(
    sw: usize,
    sh: usize,
    src: &[Color],
    max_w: usize,
    max_h: usize,
) -> (usize, usize, Vec<Color>) {
    if sw <= max_w && sh <= max_h {
        let len = sw.saturating_mul(sh);
        return (sw, sh, src[..len].to_vec());
    }
    let (dw, dh) = fit_aspect(sw, sh, max_w, max_h);
    let mut dst = Vec::with_capacity(dw * dh);
    let max_sx = sw.saturating_sub(1);
    let max_sy = sh.saturating_sub(1);
    let x_step = if dw > 1 {
        ((max_sx as u64) << 16) / ((dw - 1) as u64)
    } else {
        0
    };
    let y_step = if dh > 1 {
        ((max_sy as u64) << 16) / ((dh - 1) as u64)
    } else {
        0
    };

    for y in 0..dh {
        let fy = (y as u64) * y_step;
        let y0 = (fy >> 16) as usize;
        let y1 = (y0 + 1).min(max_sy);
        let wy = (fy & 0xFFFF) as u32 >> 8; // 0..=255
        let iwy = 256 - wy;
        let row0 = y0 * sw;
        let row1 = y1 * sw;
        for x in 0..dw {
            let fx = (x as u64) * x_step;
            let x0 = (fx >> 16) as usize;
            let x1 = (x0 + 1).min(max_sx);
            let wx = (fx & 0xFFFF) as u32 >> 8;
            let iwx = 256 - wx;

            let p00 = src[row0 + x0];
            let p10 = src[row0 + x1];
            let p01 = src[row1 + x0];
            let p11 = src[row1 + x1];

            let r_top = (p00.r as u32 * iwx + p10.r as u32 * wx) >> 8;
            let r_bot = (p01.r as u32 * iwx + p11.r as u32 * wx) >> 8;
            let g_top = (p00.g as u32 * iwx + p10.g as u32 * wx) >> 8;
            let g_bot = (p01.g as u32 * iwx + p11.g as u32 * wx) >> 8;
            let b_top = (p00.b as u32 * iwx + p10.b as u32 * wx) >> 8;
            let b_bot = (p01.b as u32 * iwx + p11.b as u32 * wx) >> 8;

            dst.push(Color::rgb(
                ((r_top * iwy + r_bot * wy) >> 8) as u8,
                ((g_top * iwy + g_bot * wy) >> 8) as u8,
                ((b_top * iwy + b_bot * wy) >> 8) as u8,
            ));
        }
    }
    (dw, dh, dst)
}

#[inline]
fn put_clipped(fb: &mut Framebuffer, x: isize, y: isize, clip: (usize, usize, usize, usize), c: Color) {
    if x >= clip.0 as isize && x < clip.2 as isize && y >= clip.1 as isize && y < clip.3 as isize {
        fb.put_pixel(x as usize, y as usize, c);
    }
}

fn preview_line(
    fb: &mut Framebuffer,
    x0: isize,
    y0: isize,
    x1: isize,
    y1: isize,
    clip: (usize, usize, usize, usize),
    c: Color,
) {
    let dx = (x1 - x0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let dy = -(y1 - y0).abs();
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;
    let mut x = x0;
    let mut y = y0;
    let mut step = 0usize;
    loop {
        if (step & 3) < 3 {
            put_clipped(fb, x, y, clip, c);
        }
        step = step.wrapping_add(1);
        if x == x1 && y == y1 || step > 4096 {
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

fn preview_rect(
    fb: &mut Framebuffer,
    x0: isize,
    y0: isize,
    x1: isize,
    y1: isize,
    clip: (usize, usize, usize, usize),
    c: Color,
    dashed: bool,
) {
    let lx = x0.min(x1);
    let rx = x0.max(x1);
    let ty = y0.min(y1);
    let by = y0.max(y1);
    for x in lx..=rx {
        if !dashed || (((x - lx) as usize) & 4) == 0 {
            put_clipped(fb, x, ty, clip, c);
            put_clipped(fb, x, by, clip, c);
        }
    }
    for y in ty..=by {
        if !dashed || (((y - ty) as usize) & 4) == 0 {
            put_clipped(fb, lx, y, clip, c);
            put_clipped(fb, rx, y, clip, c);
        }
    }
}

fn preview_ellipse(
    fb: &mut Framebuffer,
    x0: isize,
    y0: isize,
    x1: isize,
    y1: isize,
    clip: (usize, usize, usize, usize),
    c: Color,
) {
    let lx = x0.min(x1);
    let rx = x0.max(x1);
    let ty = y0.min(y1);
    let by = y0.max(y1);
    let a = ((rx - lx) / 2).max(1);
    let b = ((by - ty) / 2).max(1);
    let cx = lx + a;
    let cy = ty + b;
    let a2 = (a as i64) * (a as i64);
    let b2 = (b as i64) * (b as i64);
    let mut x: i64 = 0;
    let mut y: i64 = b as i64;
    let mut px: i64 = 0;
    let mut py: i64 = 2 * a2 * y;
    let mut d1: i64 = b2 - a2 * (b as i64) + a2 / 4;
    let mut step = 0usize;
    while px < py && step < 4096 {
        if (step & 2) == 0 {
            put_clipped(fb, cx + x as isize, cy + y as isize, clip, c);
            put_clipped(fb, cx - x as isize, cy + y as isize, clip, c);
            put_clipped(fb, cx + x as isize, cy - y as isize, clip, c);
            put_clipped(fb, cx - x as isize, cy - y as isize, clip, c);
        }
        x += 1;
        px += 2 * b2;
        if d1 < 0 {
            d1 += b2 + px;
        } else {
            y -= 1;
            py -= 2 * a2;
            d1 += b2 + px - py;
        }
        step += 1;
    }
    let mut d2: i64 = b2 * (x * x + x) + a2 * (y - 1) * (y - 1) - a2 * b2;
    while y >= 0 && step < 8192 {
        if (step & 2) == 0 {
            put_clipped(fb, cx + x as isize, cy + y as isize, clip, c);
            put_clipped(fb, cx - x as isize, cy + y as isize, clip, c);
            put_clipped(fb, cx + x as isize, cy - y as isize, clip, c);
            put_clipped(fb, cx - x as isize, cy - y as isize, clip, c);
        }
        y -= 1;
        py -= 2 * a2;
        if d2 > 0 {
            d2 += a2 - py;
        } else {
            x += 1;
            px += 2 * b2;
            d2 += a2 - py + px;
        }
        step += 1;
    }
}

/// Comprehensive in-memory + read-only VFS self-test for the Image Open & Edit Studio.
pub fn image_editor_selftest() -> bool {
    let mut ed = PaintApp::new();
    ed.new_blank(32, 24);
    if ed.width != 32 || ed.height != 24 {
        serial_println!("[wmos] imgedit selftest fail: init dims");
        return false;
    }

    // 1. Drawing tools: Brush, Line, Rect, Circle, BFS Flood-Fill, Eyedropper
    let red = Color::rgb(220, 40, 40);
    let blue = Color::rgb(30, 80, 220);
    let green = Color::rgb(40, 190, 60);
    ed.plot_brush(1, 1, 0, red);
    if ed.pixels[1 * 32 + 1] != red {
        serial_println!("[wmos] imgedit selftest fail: brush");
        return false;
    }
    ed.stroke_line(0, 0, 10, 0, 0, blue);
    if ed.pixels[5] != blue {
        serial_println!("[wmos] imgedit selftest fail: line");
        return false;
    }
    ed.draw_rect_shape(4, 4, 16, 16, 0, Color::rgb(0, 0, 0));
    ed.draw_ellipse_shape(20, 4, 30, 14, 0, green);
    ed.flood_fill(10, 10, green, FILL_TOLERANCE);
    if ed.pixels[10 * 32 + 10] != green || ed.pixels[20 * 32 + 2] == green {
        serial_println!("[wmos] imgedit selftest fail: flood_fill");
        return false;
    }
    let picked = ed.pick_color(10, 10);
    if picked != Some(green) || ed.active_color != green {
        serial_println!("[wmos] imgedit selftest fail: eyedropper");
        return false;
    }

    // 2. Transforms: Rotate 90 CW, FlipH, FlipV, Crop
    let corner_src = Color::rgb(12, 34, 56);
    ed.pixels[0] = corner_src;
    let pre_rot_w = ed.width;
    let pre_rot_h = ed.height;
    let pre_rot_px0 = ed.pixels[0];
    ed.rotate_90_cw();
    if ed.width != pre_rot_h || ed.height != pre_rot_w {
        serial_println!("[wmos] imgedit selftest fail: rotate dims");
        return false;
    }
    if ed.pixels[ed.width - 1] != corner_src {
        serial_println!("[wmos] imgedit selftest fail: rotate corner");
        return false;
    }
    if !ed.undo() || ed.width != pre_rot_w || ed.height != pre_rot_h || ed.pixels[0] != pre_rot_px0 {
        serial_println!("[wmos] imgedit selftest fail: undo rotate");
        return false;
    }
    if !ed.redo() || ed.width != pre_rot_h || ed.height != pre_rot_w {
        serial_println!("[wmos] imgedit selftest fail: redo rotate");
        return false;
    }
    let _ = ed.undo(); // back to 32x24

    ed.flip_h();
    if ed.pixels[31] != corner_src {
        serial_println!("[wmos] imgedit selftest fail: flip_h");
        return false;
    }
    ed.flip_v();
    if ed.pixels[23 * 32 + 31] != corner_src {
        serial_println!("[wmos] imgedit selftest fail: flip_v");
        return false;
    }

    let pre_crop_w = ed.width;
    let pre_crop_h = ed.height;
    let sample_crop = ed.pixels[5 * 32 + 6];
    if !ed.apply_crop_rect(6, 5, 16, 12) || ed.width != 16 || ed.height != 12 || ed.pixels[0] != sample_crop {
        serial_println!("[wmos] imgedit selftest fail: crop");
        return false;
    }
    if !ed.undo() || ed.width != pre_crop_w || ed.height != pre_crop_h {
        serial_println!("[wmos] imgedit selftest fail: undo crop");
        return false;
    }
    if !ed.redo() || ed.width != 16 || ed.height != 12 {
        serial_println!("[wmos] imgedit selftest fail: redo crop");
        return false;
    }

    // 3. Filters: brightness, contrast, grayscale, sepia, invert, blur, sharpen
    let base_c = Color::rgb(100, 120, 140);
    ed.pixels.fill(base_c);
    ed.adjust_brightness(20);
    if ed.pixels[0] != Color::rgb(120, 140, 160) {
        serial_println!("[wmos] imgedit selftest fail: brightness");
        return false;
    }
    ed.adjust_contrast();
    let mid_c = ed.pixels[0];
    ed.apply_grayscale();
    let g_c = ed.pixels[0];
    if !(g_c.r == g_c.g && g_c.g == g_c.b) || mid_c == base_c {
        serial_println!("[wmos] imgedit selftest fail: contrast/grayscale");
        return false;
    }
    ed.pixels.fill(Color::rgb(180, 100, 60));
    ed.apply_sepia();
    let sep = ed.pixels[0];
    if sep.r < sep.b {
        serial_println!("[wmos] imgedit selftest fail: sepia");
        return false;
    }
    ed.apply_invert();
    if ed.pixels[0] != Color::rgb(255 - sep.r, 255 - sep.g, 255 - sep.b) {
        serial_println!("[wmos] imgedit selftest fail: invert");
        return false;
    }
    ed.pixels.fill(Color::rgb(10, 10, 10));
    ed.pixels[5 * 16 + 5] = Color::rgb(200, 200, 200);
    ed.apply_blur();
    if ed.pixels[5 * 16 + 5].r >= 200 || ed.pixels[5 * 16 + 4].r <= 10 {
        serial_println!("[wmos] imgedit selftest fail: blur");
        return false;
    }
    ed.pixels.fill(Color::rgb(80, 80, 80));
    ed.pixels[5 * 16 + 5] = Color::rgb(120, 120, 120);
    ed.apply_sharpen();
    if ed.pixels[5 * 16 + 5].r <= 120 {
        serial_println!("[wmos] imgedit selftest fail: sharpen");
        return false;
    }

    // 4. PNG & BMP encode -> decode round-trip
    let mut rt = PaintApp::new();
    rt.new_blank(16, 12);
    for y in 0..12 {
        for x in 0..16 {
            rt.pixels[y * 16 + x] = Color::rgb((x * 16) as u8, (y * 20) as u8, ((x + y) * 9) as u8);
        }
    }
    let png_bytes = png::encode_png_rgb(rt.width, rt.height, &rt.pixels);
    let bmp_bytes = wallpaper::encode_bmp_24(rt.width, rt.height, &rt.pixels);
    let Ok(png_dec) = wallpaper::decode_image(&png_bytes) else {
        serial_println!("[wmos] imgedit selftest fail: png decode");
        return false;
    };
    let Ok(bmp_dec) = wallpaper::decode_image(&bmp_bytes) else {
        serial_println!("[wmos] imgedit selftest fail: bmp decode");
        return false;
    };
    if png_dec.width != 16 || png_dec.height != 12 || png_dec.pixels != rt.pixels {
        serial_println!("[wmos] imgedit selftest fail: png roundtrip");
        return false;
    }
    if bmp_dec.width != 16 || bmp_dec.height != 12 || bmp_dec.pixels != rt.pixels {
        serial_println!("[wmos] imgedit selftest fail: bmp roundtrip");
        return false;
    }

    // 5. Read-only VFS image open check + verify zero synthetic paint.bmp left in Pictures/
    if fs::read("home/wmos/Pictures/sequoia_4k.jpg").is_some() {
        let mut vo = PaintApp::new();
        if vo.open_file("/home/wmos/Pictures/sequoia_4k.jpg").is_err()
            || vo.width == 0
            || vo.height == 0
        {
            serial_println!("[wmos] imgedit selftest fail: vfs open");
            return false;
        }
    }
    if fs::read("home/wmos/Pictures/paint.bmp").is_some() {
        let _ = fs::remove("home/wmos/Pictures/paint.bmp");
        serial_println!("[wmos] imgedit selftest fail: unexpected paint.bmp");
        return false;
    }

    serial_println!(
        "[wmos] imgedit selftest ok open=ok tools=ok filters=ok transform=ok crop=ok undo=ok save_png=ok"
    );
    true
}

fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = n;
    let mut y = (x + 1) >> 1;
    while y < x {
        x = y;
        y = (x + n / x) >> 1;
    }
    x
}

fn preview_arrow(
    fb: &mut Framebuffer,
    x0: isize,
    y0: isize,
    x1: isize,
    y1: isize,
    clip: (usize, usize, usize, usize),
    c: Color,
) {
    preview_line(fb, x0, y0, x1, y1, clip, c);
    let dx = (x1 - x0) as i64;
    let dy = (y1 - y0) as i64;
    let len = isqrt_u64((dx * dx + dy * dy) as u64) as i64;
    if len < 4 {
        return;
    }
    let ux = (dx * 256) / len;
    let uy = (dy * 256) / len;
    let px = -uy;
    let py = ux;
    let hl = (len / 3).clamp(6, 14);
    let hw = (hl * 5) / 8;
    let bx = x1 as i64 - (ux * hl) / 256;
    let by = y1 as i64 - (uy * hl) / 256;
    let lx = (bx + (px * hw) / 256) as isize;
    let ly = (by + (py * hw) / 256) as isize;
    let rx = (bx - (px * hw) / 256) as isize;
    let ry = (by - (py * hw) / 256) as isize;
    preview_line(fb, x1, y1, lx, ly, clip, c);
    preview_line(fb, x1, y1, rx, ry, clip, c);
    preview_line(fb, lx, ly, rx, ry, clip, c);
}

fn draw_crop_thirds_and_handles(
    fb: &mut Framebuffer,
    x0: isize,
    y0: isize,
    x1: isize,
    y1: isize,
    clip: (usize, usize, usize, usize),
) {
    let lx = (x0.min(x1).max(clip.0 as isize) as usize).min(clip.2);
    let rx = (x0.max(x1).min(clip.2.saturating_sub(1) as isize).max(clip.0 as isize) as usize).min(clip.2);
    let ty = (y0.min(y1).max(clip.1 as isize) as usize).min(clip.3);
    let by = (y0.max(y1).min(clip.3.saturating_sub(1) as isize).max(clip.1 as isize) as usize).min(clip.3);
    let rw = rx.saturating_sub(lx);
    let rh = by.saturating_sub(ty);
    if rw < 12 || rh < 12 {
        return;
    }
    // 3x3 Translucent Rule-of-Thirds guide lines
    let vx1 = lx + rw / 3;
    let vx2 = lx + (rw * 2) / 3;
    let hy1 = ty + rh / 3;
    let hy2 = ty + (rh * 2) / 3;
    fb.fill_rect_alpha(vx1, ty, 1, rh, color::WHITE, 130);
    fb.fill_rect_alpha(vx2, ty, 1, rh, color::WHITE, 130);
    fb.fill_rect_alpha(lx, hy1, rw, 1, color::WHITE, 130);
    fb.fill_rect_alpha(lx, hy2, rw, 1, color::WHITE, 130);

    // Crisp white corner L-brackets
    let arm = 10usize.min(rw / 3).min(rh / 3).max(4);
    let t = 2usize;
    fb.fill_rect(lx, ty, arm, t, color::WHITE);
    fb.fill_rect(lx, ty, t, arm, color::WHITE);
    fb.fill_rect(rx.saturating_sub(arm - 1), ty, arm, t, color::WHITE);
    fb.fill_rect(rx.saturating_sub(t - 1), ty, t, arm, color::WHITE);
    fb.fill_rect(lx, by.saturating_sub(t - 1), arm, t, color::WHITE);
    fb.fill_rect(lx, by.saturating_sub(arm - 1), t, arm, color::WHITE);
    fb.fill_rect(rx.saturating_sub(arm - 1), by.saturating_sub(t - 1), arm, t, color::WHITE);
    fb.fill_rect(rx.saturating_sub(t - 1), by.saturating_sub(arm - 1), t, arm, color::WHITE);
}

fn draw_histogram_card(
    fb: &mut Framebuffer,
    hx: usize,
    hy: usize,
    hw: usize,
    hh: usize,
    hist: &Histogram64,
    dark: bool,
) {
    fb.draw_soft_shadow(hx, hy, hw, hh, 10, 10, 4, if dark { 140 } else { 78 });
    fb.draw_glass_panel(
        hx,
        hy,
        hw,
        hh,
        10,
        if dark { Color::rgb(18, 22, 32) } else { Color::rgb(246, 248, 252) },
        if dark { 218 } else { 228 },
        if dark { color::WHITE } else { Color::rgb(176, 184, 200) },
        if dark { 52 } else { 160 },
        true,
    );
    let hdr_col = if dark { Color::rgb(198, 206, 224) } else { Color::rgb(68, 76, 92) };
    ttf::draw_str(fb, hx + 8, hy + 5, "RGB / Luma", 10, hdr_col, hw.saturating_sub(16));

    let gx = hx + 10;
    let gy = hy + 20;
    let gh = hh.saturating_sub(26).max(16);
    let max_b = hist.max_bin.max(1) as u64;
    for i in 0..64 {
        let bx = gx + i * 2;
        if bx + 2 > hx + hw.saturating_sub(6) {
            break;
        }
        let rh = ((hist.r[i] as u64 * gh as u64) / max_b) as usize;
        let gh_c = ((hist.g[i] as u64 * gh as u64) / max_b) as usize;
        let bh = ((hist.b[i] as u64 * gh as u64) / max_b) as usize;
        let lh = ((hist.luma[i] as u64 * gh as u64) / max_b) as usize;
        if rh > 0 {
            fb.fill_rect_alpha(bx, gy + gh - rh, 2, rh, Color::rgb(255, 69, 58), 110);
        }
        if gh_c > 0 {
            fb.fill_rect_alpha(bx, gy + gh - gh_c, 2, gh_c, Color::rgb(48, 209, 88), 110);
        }
        if bh > 0 {
            fb.fill_rect_alpha(bx, gy + gh - bh, 2, bh, Color::rgb(54, 134, 255), 110);
        }
        if lh > 0 {
            let ly = gy + gh - lh;
            fb.fill_rect_alpha(
                bx,
                ly,
                2,
                2.min(lh),
                if dark { color::WHITE } else { Color::rgb(32, 36, 46) },
                215,
            );
        }
    }
}

/// Aggregated WMOS v92.0.0 Media & Comms Pro self-test covering Apple Photos Pro,
/// Apple Safari Pro, Apple Messages Pro, and Apple Music/QuickTime Pro.
#[allow(dead_code)]
pub fn media_comms_v69_selftest() -> bool {
    use crate::gfx::browser::BrowserApp;
    use crate::gfx::chat::ChatApp;
    use crate::gfx::player::MediaPlayerApp;
    use crate::net::chat::ROOM_LAN_HALL;

    // 1. PaintApp (Apple Photos & Preview Markup Pro)
    let mut paint = PaintApp::new();
    paint.new_blank(64, 48);
    for y in 0..48 {
        for x in 0..64 {
            paint.pixels[y * 64 + x] = Color::rgb(
                (60 + x * 2) as u8,
                (80 + y * 2) as u8,
                (140 - (x / 2)) as u8,
            );
        }
    }
    paint.capture_original_snapshot();
    let orig_snap = paint.pixels.clone();
    paint.apply_photo_filter(PhotoFilter::Vivid);
    let vivid_changed = paint.pixels != orig_snap;
    paint.apply_photo_filter(PhotoFilter::Noir);
    let noir_mono = paint.pixels[10 * 64 + 10].r == paint.pixels[10 * 64 + 10].g
        && paint.pixels[10 * 64 + 10].g == paint.pixels[10 * 64 + 10].b;
    paint.apply_photo_filter(PhotoFilter::Orig);
    let orig_restored = paint.pixels == orig_snap;

    paint.recompute_histogram();
    let hist_sum: u32 = paint.histogram().luma.iter().copied().sum();
    let hist_ok = hist_sum == (64 * 48) && paint.histogram().max_bin > 0;

    paint.set_crop_aspect(CropAspect::Ratio16x9);
    let (_, _, cw16, ch16) = paint.constrain_crop_rect(0, 0, 63, 47);
    let ratio16_ok = cw16 >= 16 && ch16 >= 9 && ((cw16 * 9).abs_diff(ch16 * 16) <= 16);
    paint.set_crop_aspect(CropAspect::Ratio1x1);
    let (_, _, cw1, ch1) = paint.constrain_crop_rect(0, 0, 63, 47);
    let ratio1_ok = cw1 == ch1 && cw1 >= 16;

    paint.new_blank(80, 40);
    let blank_snap = paint.pixels.clone();
    paint.draw_arrow_shape(6, 20, 44, 20, 1, Color::rgb(220, 40, 40));
    let arrow_ok = paint.pixels != blank_snap;

    let pre_txt = paint.pixels.clone();
    paint.start_text_at(4, 4);
    let kbd_on = paint.wants_keyboard();
    let ins_ok = paint.insert_text("WMOS");
    let (commit_handled, _) = paint.handle_key(KeyEvent::Enter);
    let kbd_off = !paint.wants_keyboard();
    let text_ok = kbd_on && ins_ok && commit_handled && kbd_off && paint.pixels != pre_txt;

    let photo_pro = vivid_changed && noir_mono && orig_restored && hist_ok && ratio16_ok && ratio1_ok && arrow_ok && text_ok;

    // 2. BrowserApp (Apple Safari Pro)
    let mut browser = BrowserApp::new();
    let z_lo = browser.set_active_zoom(40);
    let z_hi = browser.set_active_zoom(240);
    let z_reset = browser.handle_key(KeyEvent::Ctrl(b'0')) && browser.active_zoom() == 100;
    let z_up = browser.handle_key(KeyEvent::Ctrl(b'=')) && browser.active_zoom() > 100;
    let z_dn = browser.handle_key(KeyEvent::Ctrl(b'-')) && browser.active_zoom() == 100;
    let zoom_ok = z_lo == 75 && z_hi == 150 && z_reset && z_up && z_dn;

    let hist_before = browser.global_history_len();
    browser.navigate("chrome://version");
    let hist_after = browser.global_history_len();
    let history_ok = hist_after > hist_before;

    let opened_2 = browser.handle_key(KeyEvent::Ctrl(b't')) && browser.tab_count() == 2;
    let pinned_on = browser.toggle_active_tab_pinned();
    let pin_protected = !browser.close_active_tab() && browser.tab_count() == 2;
    let unpinned = !browser.toggle_active_tab_pinned();
    let closed_ok = browser.close_active_tab() && browser.tab_count() == 1;
    let reopened_ok = browser.reopen_closed_tab() && browser.tab_count() == 2;
    let tabs_ok = opened_2 && pinned_on && pin_protected && unpinned && closed_ok && reopened_ok;
    let browser_pro = zoom_ok && history_ok && tabs_ok;

    // 3. ChatApp (Apple Messages Pro)
    let mut chat_app = ChatApp::new();
    let r_add1 = chat_app.toggle_reaction(42, "♥") && chat_app.reaction_count(42) == 1;
    let r_add2 = chat_app.toggle_reaction(42, "+1") && chat_app.reaction_count(42) == 2;
    let r_rem1 = !chat_app.toggle_reaction(42, "♥") && chat_app.reaction_count(42) == 1;
    let pin_on = chat_app.toggle_pin_channel(ROOM_LAN_HALL) && chat_app.is_channel_pinned(ROOM_LAN_HALL);
    let pin_off = !chat_app.toggle_pin_channel(ROOM_LAN_HALL) && !chat_app.is_channel_pinned(ROOM_LAN_HALL);
    chat_app.set_search_query("lan");
    let search_ok = chat_app.matches_search("LAN Hall") && !chat_app.matches_search("Music Club");
    let chat_pro = r_add1 && r_add2 && r_rem1 && pin_on && pin_off && search_ok;

    // 4. MediaPlayerApp (Apple Music & QuickTime Pro)
    let mut player = MediaPlayerApp::new();
    player.enqueue_path("/disk/Media/track1.mp3");
    player.enqueue_path("/disk/Media/track2.mp3");
    let q_push_ok = player.queue_len() == 2;
    player.clear_queue();
    let q_clear_ok = player.queue_len() == 0;
    let v1 = player.cycle_visualizer();
    let v2 = player.cycle_visualizer();
    let v3 = player.cycle_visualizer();
    let v4 = player.cycle_visualizer();
    let viz_ok = v1 == "Mirror" && v2 == "Peak" && v3 == "Vinyl" && v4 == "Bars";
    let fav_on = player.toggle_favorite("/disk/Media/track1.mp3")
        && player.is_favorite("/disk/Media/track1.mp3");
    let fav_off = !player.toggle_favorite("/disk/Media/track1.mp3")
        && !player.is_favorite("/disk/Media/track1.mp3");
    let player_pro = q_push_ok && q_clear_ok && viz_ok && fav_on && fav_off;

    let ok = photo_pro && browser_pro && chat_pro && player_pro;
    if ok {
        serial_println!(
            "[wmos] media_comms_v69 selftest ok photo_pro=ok browser_pro=ok chat_pro=ok player_pro=ok"
        );
    } else {
        serial_println!(
            "[wmos] media_comms_v69 selftest fail photo_pro={} browser_pro={} chat_pro={} player_pro={}",
            photo_pro,
            browser_pro,
            chat_pro,
            player_pro
        );
    }
    ok
}

// ============================================================================
// Pure-Integer Clean Up Retouch Brush, 256-Bin Histogram & Tone Curve (v92.0.0)
// ============================================================================

/// Full-resolution 256-bin RGB and luminance histogram for photo grading.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Histogram256 {
    pub r: [u32; 256],
    pub g: [u32; 256],
    pub b: [u32; 256],
    pub luma: [u32; 256],
    pub total_pixels: u32,
}

#[allow(dead_code)]
impl Histogram256 {
    pub const fn empty() -> Self {
        Self {
            r: [0; 256],
            g: [0; 256],
            b: [0; 256],
            luma: [0; 256],
            total_pixels: 0,
        }
    }
}

/// Pure-integer tone-curve presets for generating 256-entry lookup tables.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneCurvePreset {
    Linear,
    AutoContrast,
    VividPunch,
    ShadowLift,
    HighKey,
    MatteFilm,
}

/// Computes a 256-bin RGB + BT.601 luminance histogram over a tightly packed RGBA buffer.
#[allow(dead_code)]
pub fn compute_histogram_256(rgba: &[u8], width: usize, height: usize) -> Histogram256 {
    let mut hist = Histogram256::empty();
    let Some(count) = width.checked_mul(height) else {
        return hist;
    };
    let Some(req) = count.checked_mul(4) else {
        return hist;
    };
    if count == 0 || rgba.len() < req {
        return hist;
    }
    for px in 0..count {
        let off = px * 4;
        let r = rgba[off];
        let g = rgba[off + 1];
        let b = rgba[off + 2];
        let y = ((77u32 * r as u32 + 150u32 * g as u32 + 29u32 * b as u32) >> 8).min(255) as usize;
        hist.r[r as usize] = hist.r[r as usize].saturating_add(1);
        hist.g[g as usize] = hist.g[g as usize].saturating_add(1);
        hist.b[b as usize] = hist.b[b as usize].saturating_add(1);
        hist.luma[y] = hist.luma[y].saturating_add(1);
    }
    hist.total_pixels = count.min(u32::MAX as usize) as u32;
    hist
}

/// Computes a 256-bin RGB + BT.601 luminance histogram over `Color` pixels.
#[allow(dead_code)]
pub fn compute_histogram_256_colors(pixels: &[Color], width: usize, height: usize) -> Histogram256 {
    let mut hist = Histogram256::empty();
    let Some(count) = width.checked_mul(height) else {
        return hist;
    };
    let n = count.min(pixels.len());
    for &c in pixels.iter().take(n) {
        let y = ((77u32 * c.r as u32 + 150u32 * c.g as u32 + 29u32 * c.b as u32) >> 8).min(255)
            as usize;
        hist.r[c.r as usize] = hist.r[c.r as usize].saturating_add(1);
        hist.g[c.g as usize] = hist.g[c.g as usize].saturating_add(1);
        hist.b[c.b as usize] = hist.b[c.b as usize].saturating_add(1);
        hist.luma[y] = hist.luma[y].saturating_add(1);
    }
    hist.total_pixels = n.min(u32::MAX as usize) as u32;
    hist
}

/// Generates a pure-integer 256-entry tone-curve LUT for `preset` and `hist`.
#[allow(dead_code)]
pub fn build_tone_curve_lut(preset: ToneCurvePreset, hist: &Histogram256) -> [u8; 256] {
    let mut lut = [0u8; 256];
    match preset {
        ToneCurvePreset::Linear => {
            for i in 0..256 {
                lut[i] = i as u8;
            }
        }
        ToneCurvePreset::AutoContrast => {
            let total = hist.total_pixels;
            if total == 0 {
                for i in 0..256 {
                    lut[i] = i as u8;
                }
                return lut;
            }
            let lo_t = ((total as u64) * 2) / 100;
            let hi_t = ((total as u64) * 98) / 100;
            let mut acc: u64 = 0;
            let mut lo: i32 = 0;
            let mut hi: i32 = 255;
            let mut got_lo = false;
            for (bin, &cnt) in hist.luma.iter().enumerate() {
                acc = acc.saturating_add(cnt as u64);
                if !got_lo && acc >= lo_t {
                    lo = bin as i32;
                    got_lo = true;
                }
                if acc >= hi_t {
                    hi = bin as i32;
                    break;
                }
            }
            if hi <= lo + 4 {
                for i in 0..256 {
                    lut[i] = i as u8;
                }
            } else {
                let span = hi - lo;
                for i in 0..256 {
                    let v = (((i as i32 - lo) * 255) / span).clamp(0, 255);
                    lut[i] = v as u8;
                }
            }
        }
        ToneCurvePreset::VividPunch => {
            // Pure-integer cubic-like S-curve: deepens shadows slightly, boosts highlights smoothly.
            for i in 0..256 {
                let x = i as i32;
                let t = (x * x * (765 - 2 * x)) / (255 * 255);
                let blended = (x * 160 + t * 96) / 256;
                lut[i] = blended.clamp(0, 255) as u8;
            }
        }
        ToneCurvePreset::ShadowLift => {
            // Integer quadratic toe lift keeping white point anchored at 255.
            for i in 0..256 {
                let x = i as i32;
                let lift = ((255 - x) * x) / 640;
                lut[i] = (x + lift).clamp(0, 255) as u8;
            }
        }
        ToneCurvePreset::HighKey => {
            for i in 0..256 {
                let x = i as i32;
                let lifted = (x * 224) / 255 + 31;
                lut[i] = lifted.clamp(0, 255) as u8;
            }
        }
        ToneCurvePreset::MatteFilm => {
            // Raised black point (18) and soft ceiling (240).
            for i in 0..256 {
                let x = i as i32;
                let v = 18 + (x * 222) / 255;
                lut[i] = v.clamp(0, 255) as u8;
            }
        }
    }
    lut
}

/// Applies a 256-entry RGB tone-curve LUT in place to an RGBA pixel buffer (preserving alpha).
#[allow(dead_code)]
pub fn apply_tone_curve_rgba(rgba: &mut [u8], width: usize, height: usize, lut: &[u8; 256]) {
    let Some(count) = width.checked_mul(height) else {
        return;
    };
    let Some(req) = count.checked_mul(4) else {
        return;
    };
    if rgba.len() < req {
        return;
    }
    for px in 0..count {
        let off = px * 4;
        rgba[off] = lut[rgba[off] as usize];
        rgba[off + 1] = lut[rgba[off + 1] as usize];
        rgba[off + 2] = lut[rgba[off + 2] as usize];
    }
}

/// Telemetry returned by [`clean_up_inpaint_brush`] and [`clean_up_inpaint_stroke`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanUpResult {
    pub pixels_inpainted: usize,
    pub passes: u8,
    pub avg_delta: u32,
}

/// Pure-integer neighborhood patch-inpainting `Clean Up` (`智能消除`) retouch brush.
///
/// Iteratively fills pixels inside the circular brush `(cx, cy, radius)` from valid surrounding
/// pixels (8-connected weighted diffusion with unmasked neighbors preferred first so blemishes
/// and stray objects converge smoothly into the surrounding background while preserving alpha).
#[allow(dead_code)]
pub fn clean_up_inpaint_brush(
    rgba: &mut [u8],
    width: usize,
    height: usize,
    cx: usize,
    cy: usize,
    radius: usize,
    passes: u8,
) -> CleanUpResult {
    let Some(total) = width.checked_mul(height) else {
        return CleanUpResult {
            pixels_inpainted: 0,
            passes: 0,
            avg_delta: 0,
        };
    };
    let Some(req) = total.checked_mul(4) else {
        return CleanUpResult {
            pixels_inpainted: 0,
            passes: 0,
            avg_delta: 0,
        };
    };
    if total == 0 || radius == 0 || rgba.len() < req {
        return CleanUpResult {
            pixels_inpainted: 0,
            passes: 0,
            avg_delta: 0,
        };
    }

    let r = radius.min(48);
    let r2 = (r as i64) * (r as i64);
    let x0 = cx.saturating_sub(r);
    let y0 = cy.saturating_sub(r);
    let x1 = cx.saturating_add(r).min(width.saturating_sub(1));
    let y1 = cy.saturating_add(r).min(height.saturating_sub(1));
    let patch_w = x1.saturating_sub(x0) + 1;
    let patch_h = y1.saturating_sub(y0) + 1;
    let patch_len = patch_w * patch_h;

    let mut target_mask = vec![false; patch_len];
    let mut targets: Vec<(usize, usize)> = Vec::new();
    for py in y0..=y1 {
        let dy = py as i64 - cy as i64;
        for px in x0..=x1 {
            let dx = px as i64 - cx as i64;
            if dx * dx + dy * dy <= r2 {
                let idx = (py - y0) * patch_w + (px - x0);
                target_mask[idx] = true;
                targets.push((px, py));
            }
        }
    }
    if targets.is_empty() {
        return CleanUpResult {
            pixels_inpainted: 0,
            passes: 0,
            avg_delta: 0,
        };
    }

    // Snapshot original RGB for delta telemetry.
    let mut orig_rgb: Vec<(u8, u8, u8)> = Vec::with_capacity(targets.len());
    for &(px, py) in &targets {
        let off = (py * width + px) * 4;
        orig_rgb.push((rgba[off], rgba[off + 1], rgba[off + 2]));
    }

    // Compute mean color of the outer unmasked ring as a stable fallback seed.
    let rx0 = cx.saturating_sub(r + 2);
    let ry0 = cy.saturating_sub(r + 2);
    let rx1 = cx.saturating_add(r + 2).min(width.saturating_sub(1));
    let ry1 = cy.saturating_add(r + 2).min(height.saturating_sub(1));
    let ring_r2 = ((r + 2) as i64) * ((r + 2) as i64);
    let mut ring_sr: u64 = 0;
    let mut ring_sg: u64 = 0;
    let mut ring_sb: u64 = 0;
    let mut ring_cnt: u64 = 0;
    for py in ry0..=ry1 {
        let dy = py as i64 - cy as i64;
        for px in rx0..=rx1 {
            let dx = px as i64 - cx as i64;
            let d2 = dx * dx + dy * dy;
            if d2 > r2 && d2 <= ring_r2 {
                let off = (py * width + px) * 4;
                ring_sr += rgba[off] as u64;
                ring_sg += rgba[off + 1] as u64;
                ring_sb += rgba[off + 2] as u64;
                ring_cnt += 1;
            }
        }
    }
    if ring_cnt > 0 {
        let seed_r = (ring_sr / ring_cnt) as u8;
        let seed_g = (ring_sg / ring_cnt) as u8;
        let seed_b = (ring_sb / ring_cnt) as u8;
        for &(px, py) in &targets {
            let off = (py * width + px) * 4;
            rgba[off] = seed_r;
            rgba[off + 1] = seed_g;
            rgba[off + 2] = seed_b;
        }
    }

    let num_passes = passes.clamp(1, 8);
    let mut next_rgb = vec![(0u8, 0u8, 0u8); targets.len()];
    let dirs: [(isize, isize, u32); 8] = [
        (-1, 0, 2),
        (1, 0, 2),
        (0, -1, 2),
        (0, 1, 2),
        (-1, -1, 1),
        (1, -1, 1),
        (-1, 1, 1),
        (1, 1, 1),
    ];

    for _pass in 0..num_passes {
        for (ti, &(px, py)) in targets.iter().enumerate() {
            let mut sr: u32 = 0;
            let mut sg: u32 = 0;
            let mut sb: u32 = 0;
            let mut wt_sum: u32 = 0;
            for &(dx, dy, base_w) in &dirs {
                let nx = px as isize + dx;
                let ny = py as isize + dy;
                if nx < 0 || ny < 0 || nx >= width as isize || ny >= height as isize {
                    continue;
                }
                let nux = nx as usize;
                let nuy = ny as usize;
                let is_masked = if nux >= x0 && nux <= x1 && nuy >= y0 && nuy <= y1 {
                    target_mask[(nuy - y0) * patch_w + (nux - x0)]
                } else {
                    false
                };
                // Weight boundary (unmasked) neighbors 3x higher to propagate real texture inward.
                let w = if is_masked { base_w } else { base_w * 3 };
                let off = (nuy * width + nux) * 4;
                sr += rgba[off] as u32 * w;
                sg += rgba[off + 1] as u32 * w;
                sb += rgba[off + 2] as u32 * w;
                wt_sum += w;
            }
            if wt_sum > 0 {
                next_rgb[ti] = ((sr / wt_sum) as u8, (sg / wt_sum) as u8, (sb / wt_sum) as u8);
            } else {
                let off = (py * width + px) * 4;
                next_rgb[ti] = (rgba[off], rgba[off + 1], rgba[off + 2]);
            }
        }
        for (ti, &(px, py)) in targets.iter().enumerate() {
            let off = (py * width + px) * 4;
            rgba[off] = next_rgb[ti].0;
            rgba[off + 1] = next_rgb[ti].1;
            rgba[off + 2] = next_rgb[ti].2;
        }
    }

    let mut delta_sum: u64 = 0;
    for (ti, &(px, py)) in targets.iter().enumerate() {
        let off = (py * width + px) * 4;
        let (or, og, ob) = orig_rgb[ti];
        delta_sum += (rgba[off].abs_diff(or) as u64)
            + (rgba[off + 1].abs_diff(og) as u64)
            + (rgba[off + 2].abs_diff(ob) as u64);
    }
    let avg_delta = (delta_sum / (targets.len() as u64 * 3)) as u32;
    CleanUpResult {
        pixels_inpainted: targets.len(),
        passes: num_passes,
        avg_delta,
    }
}

/// Applies the `Clean Up` patch-inpainting brush across a sequence of stroke points.
#[allow(dead_code)]
pub fn clean_up_inpaint_stroke(
    rgba: &mut [u8],
    width: usize,
    height: usize,
    points: &[(usize, usize)],
    radius: usize,
    passes: u8,
) -> CleanUpResult {
    let mut total_px = 0usize;
    let mut delta_acc: u64 = 0;
    let mut steps: u64 = 0;
    for &(px, py) in points.iter().take(64) {
        let res = clean_up_inpaint_brush(rgba, width, height, px, py, radius, passes);
        total_px = total_px.saturating_add(res.pixels_inpainted);
        delta_acc = delta_acc.saturating_add(res.avg_delta as u64);
        steps += 1;
    }
    CleanUpResult {
        pixels_inpainted: total_px,
        passes: passes.clamp(1, 8),
        avg_delta: if steps > 0 {
            (delta_acc / steps) as u32
        } else {
            0
        },
    }
}
