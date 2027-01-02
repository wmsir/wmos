//! macOS Sequoia Fluid UX, Snap Tiling, 24-App Launchpad, iPhone Mirroring & AirDrop Radar.
//!
//! Pure `#![no_std]` (`alloc`) integer-only module with zero floating-point arithmetic.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use wmos_core::unified_suite::{UNIFIED_APP_COUNT, UnifiedAppCategory, UnifiedAppId};

use crate::gfx::blur::{self, DirtyRect, HidpiScale};
use crate::gfx::clipboard::{self, ClipKind, ClipPayload, SoftBusClipPacket};
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::icons::{self, SfSymbolKind};
use crate::gfx::plugin::{self, IconAppearanceMode, LiveActivityKind};
use crate::gfx::ttf;
use crate::gfx::ui::{
    StackBuf, TILE_ZONE_BOTTOM_LEFT, TILE_ZONE_BOTTOM_RIGHT, TILE_ZONE_CENTER, TILE_ZONE_LEFT,
    TILE_ZONE_RIGHT, TILE_ZONE_TOP_LEFT, TILE_ZONE_TOP_MAXIMIZE, TILE_ZONE_TOP_RIGHT,
    compute_tile_rect,
};
use crate::serial_println;

/// Number of applications displayed per Launchpad page (4x3 grid = 12, 2 pages = 24 apps).
pub const LAUNCHPAD_PER_PAGE: usize = 12;
/// Width of the floating Titanium-bezel `iPhone Mirroring` window.
pub const IPHONE_MIRROR_W: usize = 300;
/// Height of the floating Titanium-bezel `iPhone Mirroring` window.
pub const IPHONE_MIRROR_H: usize = 600;
/// Destination folder for files dragged into `iPhone Mirroring`.
pub const MIRROR_DOWNLOAD_DIR: &str = "/Users/wmos/Downloads";
/// Default TLS cipher metadata badge for AirDrop transfers.
pub const AIRDROP_DEFAULT_CIPHER: &str = "TLS 1.3 / ChaCha20-Poly1305";

const POPOVER_W: usize = 186;
const POPOVER_ITEM_H: usize = 28;
const POPOVER_PAD_Y: usize = 6;
const POPOVER_COUNT: usize = 5;

const LAUNCHPAD_CATEGORIES: [UnifiedAppCategory; 6] = [
    UnifiedAppCategory::SystemCore,
    UnifiedAppCategory::Productivity,
    UnifiedAppCategory::Communication,
    UnifiedAppCategory::MediaCreative,
    UnifiedAppCategory::ConnectedLife,
    UnifiedAppCategory::AdminUtilities,
];

#[inline]
fn color_from_rgb(rgb: u32) -> Color {
    Color::rgb(
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}

#[inline]
fn draw_ttf_centered_local(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    text: &str,
    px_size: u16,
    col: Color,
) {
    let tw = ttf::text_width_px(text, px_size).min(w);
    let tx = x + w.saturating_sub(tw) / 2;
    ttf::draw_str(fb, tx, y, text, px_size, col, w);
}

#[inline]
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let nb = needle.as_bytes();
    if nb.is_empty() {
        return true;
    }
    let hb = haystack.as_bytes();
    if nb.len() > hb.len() {
        return false;
    }
    for i in 0..=(hb.len() - nb.len()) {
        let mut matched = true;
        for j in 0..nb.len() {
            if !hb[i + j].eq_ignore_ascii_case(&nb[j]) {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

#[inline]
fn category_label_zh(cat: UnifiedAppCategory) -> &'static str {
    match cat {
        UnifiedAppCategory::SystemCore => "系统核心",
        UnifiedAppCategory::Productivity => "效率办公",
        UnifiedAppCategory::Communication => "通讯社交",
        UnifiedAppCategory::MediaCreative => "影音创意",
        UnifiedAppCategory::ConnectedLife => "互联生活",
        UnifiedAppCategory::AdminUtilities => "管理工具",
    }
}

/// Pure-integer quarter-wave sine lookup table in Q8 (`0..=90` degrees, step 6 degrees).
const SIN_Q8_LUT: [i32; 16] = [
    0, 27, 53, 79, 104, 128, 150, 171, 190, 207, 222, 234, 244, 250, 254, 256,
];

/// Returns `(sin_q8, cos_q8)` for an angle in degrees using pure integer arithmetic.
#[inline]
pub fn sin_cos_q8(angle_deg: u16) -> (i32, i32) {
    let deg = angle_deg % 360;
    let quad = deg / 90;
    let rem = (deg % 90) as usize;
    let idx = rem / 6;
    let frac = (rem % 6) as i32;
    let next = (idx + 1).min(15);
    let s = SIN_Q8_LUT[idx] + ((SIN_Q8_LUT[next] - SIN_Q8_LUT[idx]) * frac) / 6;
    let ci = 15 - idx;
    let cnext = ci.saturating_sub(1);
    let c = SIN_Q8_LUT[ci] + ((SIN_Q8_LUT[cnext] - SIN_Q8_LUT[ci]) * frac) / 6;
    match quad {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

// ============================================================================
// 1. Sequoia Window Snap Tiling Preview & Green Traffic-Light Popover
// ============================================================================

/// Pure-integer macOS Sequoia window snap tiling zones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SequoiaSnapZone {
    Left,
    Right,
    TopFill,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl SequoiaSnapZone {
    #[inline]
    pub const fn as_tile_zone(self) -> u8 {
        match self {
            Self::Left => TILE_ZONE_LEFT,
            Self::Right => TILE_ZONE_RIGHT,
            Self::TopFill => TILE_ZONE_TOP_MAXIMIZE,
            Self::TopLeft => TILE_ZONE_TOP_LEFT,
            Self::TopRight => TILE_ZONE_TOP_RIGHT,
            Self::BottomLeft => TILE_ZONE_BOTTOM_LEFT,
            Self::BottomRight => TILE_ZONE_BOTTOM_RIGHT,
        }
    }

    #[inline]
    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::Left, true) => "左侧半屏",
            (Self::Left, false) => "Left Half",
            (Self::Right, true) => "右侧半屏",
            (Self::Right, false) => "Right Half",
            (Self::TopFill, true) => "铺满屏幕",
            (Self::TopFill, false) => "Fill Screen",
            (Self::TopLeft, true) => "左上四分之一",
            (Self::TopLeft, false) => "Top-Left Quarter",
            (Self::TopRight, true) => "右上四分之一",
            (Self::TopRight, false) => "Top-Right Quarter",
            (Self::BottomLeft, true) => "左下四分之一",
            (Self::BottomLeft, false) => "Bottom-Left Quarter",
            (Self::BottomRight, true) => "右下四分之一",
            (Self::BottomRight, false) => "Bottom-Right Quarter",
        }
    }
}

/// Pure-integer edge/corner snap-zone detector for dragging a window across screen bounds.
#[inline]
pub fn detect_snap_zone(
    mx: usize,
    my: usize,
    screen_w: usize,
    screen_h: usize,
    top_bar_h: usize,
) -> Option<SequoiaSnapZone> {
    if screen_w == 0 || screen_h == 0 {
        return None;
    }
    let near_left = mx <= 14;
    let near_right = mx >= screen_w.saturating_sub(14);
    let near_top_corner = my <= top_bar_h.saturating_add(72);
    let near_bot_corner = my >= screen_h.saturating_sub(96);

    if near_left {
        if near_top_corner {
            Some(SequoiaSnapZone::TopLeft)
        } else if near_bot_corner {
            Some(SequoiaSnapZone::BottomLeft)
        } else {
            Some(SequoiaSnapZone::Left)
        }
    } else if near_right {
        if near_top_corner {
            Some(SequoiaSnapZone::TopRight)
        } else if near_bot_corner {
            Some(SequoiaSnapZone::BottomRight)
        } else {
            Some(SequoiaSnapZone::Right)
        }
    } else if my <= top_bar_h.saturating_add(6) {
        Some(SequoiaSnapZone::TopFill)
    } else {
        None
    }
}

/// Computes target window rectangle `(x, y, w, h)` for a [`SequoiaSnapZone`] inside `work`.
#[inline]
pub fn snap_zone_rect(
    zone: SequoiaSnapZone,
    work: (usize, usize, usize, usize),
) -> (usize, usize, usize, usize) {
    compute_tile_rect(zone.as_tile_zone(), work)
}

/// Renders a translucent frosted-glass Sequoia snap preview with a `1px` specular rim and
/// concentric inner radius over the target tile area.
#[allow(dead_code)]
pub fn draw_snap_preview(
    fb: &mut Framebuffer,
    zone: SequoiaSnapZone,
    work: (usize, usize, usize, usize),
    pal: ThemePalette,
    zh: bool,
) {
    let (sx, sy, sw, sh) = snap_zone_rect(zone, work);
    if sw < 24 || sh < 24 {
        return;
    }
    let outer_r = 14usize;
    let inner_r = outer_r.saturating_sub(2);
    fb.draw_glass_panel(
        sx,
        sy,
        sw,
        sh,
        outer_r,
        pal.accent,
        56,
        color::WHITE,
        186,
        true,
    );
    // Concentric 1px specular glass rim highlight.
    fb.draw_rounded_rect_outline_alpha(
        sx + 1,
        sy + 1,
        sw.saturating_sub(2),
        sh.saturating_sub(2),
        inner_r,
        color::WHITE,
        210,
    );
    fb.draw_rounded_rect_outline_alpha(
        sx + 2,
        sy + 2,
        sw.saturating_sub(4),
        sh.saturating_sub(4),
        inner_r.saturating_sub(1),
        pal.accent_bright,
        190,
    );
    let zlbl = zone.label(zh);
    let bw = (ttf::text_width_px(zlbl, 12) + 28).min(sw.saturating_sub(16));
    let bh = 28usize;
    let bx = sx + sw.saturating_sub(bw) / 2;
    let by = sy + sh.saturating_sub(bh) / 2;
    fb.fill_rounded_rect_alpha(bx, by, bw, bh, 10, pal.dock_bg, 220);
    fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 10, color::WHITE, 132);
    draw_ttf_centered_local(fb, bx, by + 7, bw, zlbl, 12, pal.text_primary);
}

/// Items in the green traffic-light Sequoia tiling popover menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TilePopoverItem {
    LeftHalf,
    RightHalf,
    Fill,
    Arrange,
    MoveToDisplay,
}

/// Ordered items in the green traffic-light tiling popover menu.
pub const TILE_POPOVER_ITEMS: [TilePopoverItem; POPOVER_COUNT] = [
    TilePopoverItem::LeftHalf,
    TilePopoverItem::RightHalf,
    TilePopoverItem::Fill,
    TilePopoverItem::Arrange,
    TilePopoverItem::MoveToDisplay,
];

impl TilePopoverItem {
    #[inline]
    #[allow(dead_code)]
    pub const fn index(self) -> usize {
        match self {
            Self::LeftHalf => 0,
            Self::RightHalf => 1,
            Self::Fill => 2,
            Self::Arrange => 3,
            Self::MoveToDisplay => 4,
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub const fn as_tile_zone(self) -> Option<u8> {
        match self {
            Self::LeftHalf => Some(TILE_ZONE_LEFT),
            Self::RightHalf => Some(TILE_ZONE_RIGHT),
            Self::Fill => Some(TILE_ZONE_TOP_MAXIMIZE),
            Self::Arrange => Some(TILE_ZONE_CENTER),
            Self::MoveToDisplay => None,
        }
    }

    #[inline]
    pub fn label(self, zh: bool) -> &'static str {
        match (self, zh) {
            (Self::LeftHalf, true) => "左侧半屏",
            (Self::LeftHalf, false) => "Left Half",
            (Self::RightHalf, true) => "右侧半屏",
            (Self::RightHalf, false) => "Right Half",
            (Self::Fill, true) => "铺满屏幕",
            (Self::Fill, false) => "Fill",
            (Self::Arrange, true) => "整齐排列",
            (Self::Arrange, false) => "Arrange",
            (Self::MoveToDisplay, true) => "移至显示器",
            (Self::MoveToDisplay, false) => "Move to Display",
        }
    }
}

/// Computes the clamped popover rectangle `(x, y, w, h)` beneath a green traffic-light button.
pub fn tile_popover_layout(
    anchor_x: usize,
    anchor_y: usize,
    screen_w: usize,
    screen_h: usize,
) -> (usize, usize, usize, usize) {
    let pw = POPOVER_W.min(screen_w.saturating_sub(12).max(112));
    let ph = POPOVER_COUNT * POPOVER_ITEM_H + POPOVER_PAD_Y * 2;
    let max_x = screen_w.saturating_sub(pw + 6);
    let max_y = screen_h.saturating_sub(ph + 6);
    let min_x = 6usize.min(max_x);
    let min_y = 6usize.min(max_y);
    let px = anchor_x.saturating_sub(24).clamp(min_x, max_x.max(min_x));
    let py = anchor_y.saturating_add(6).clamp(min_y, max_y.max(min_y));
    (px, py, pw, ph)
}

/// Hit-tests the green traffic-light tiling popover menu items.
pub fn hit_test_tile_popover(
    anchor_x: usize,
    anchor_y: usize,
    screen_w: usize,
    screen_h: usize,
    mx: usize,
    my: usize,
) -> Option<TilePopoverItem> {
    let (px, py, pw, ph) = tile_popover_layout(anchor_x, anchor_y, screen_w, screen_h);
    if mx < px
        || mx >= px + pw
        || my < py + POPOVER_PAD_Y
        || my >= py + ph.saturating_sub(POPOVER_PAD_Y)
    {
        return None;
    }
    let idx = (my - (py + POPOVER_PAD_Y)) / POPOVER_ITEM_H;
    TILE_POPOVER_ITEMS.get(idx).copied()
}

/// Draws the frosted Liquid Glass green traffic-light tiling popover with SF Symbol glyphs.
#[allow(clippy::too_many_arguments)]
pub fn draw_tile_popover(
    fb: &mut Framebuffer,
    anchor_x: usize,
    anchor_y: usize,
    screen_w: usize,
    screen_h: usize,
    pal: ThemePalette,
    hovered: Option<TilePopoverItem>,
    zh: bool,
) {
    let (px, py, pw, ph) = tile_popover_layout(anchor_x, anchor_y, screen_w, screen_h);
    let is_light = pal.dock_bg.r > 180;
    fb.draw_soft_shadow(px, py, pw, ph, 12, 14, 6, 132);
    fb.draw_glass_panel(
        px,
        py,
        pw,
        ph,
        12,
        pal.dock_bg,
        if is_light { 228 } else { 212 },
        color::WHITE,
        if is_light { 148 } else { 88 },
        true,
    );

    for (idx, &item) in TILE_POPOVER_ITEMS.iter().enumerate() {
        let ry = py + POPOVER_PAD_Y + idx * POPOVER_ITEM_H;
        let is_hov = hovered == Some(item);
        if is_hov {
            fb.fill_rounded_rect_alpha(
                px + 6,
                ry + 2,
                pw.saturating_sub(12),
                POPOVER_ITEM_H - 4,
                7,
                pal.accent,
                220,
            );
        }
        let fg = if is_hov {
            color::WHITE
        } else {
            pal.text_primary
        };
        let ix = px + 14;
        let iy = ry + 9;
        match item {
            TilePopoverItem::LeftHalf => icons::draw_tile_mini_icon(fb, ix, iy, 0, fg),
            TilePopoverItem::RightHalf => icons::draw_tile_mini_icon(fb, ix, iy, 1, fg),
            TilePopoverItem::Fill => icons::draw_tile_mini_icon(fb, ix, iy, 2, fg),
            TilePopoverItem::Arrange => {
                icons::draw_sf_symbol(fb, ix, ry + 7, 14, SfSymbolKind::GridLaunchpad, fg);
            }
            TilePopoverItem::MoveToDisplay => {
                icons::draw_sf_symbol(fb, ix, ry + 7, 14, SfSymbolKind::AirPlay, fg);
            }
        }
        ttf::draw_str(
            fb,
            px + 34,
            ry + 8,
            item.label(zh),
            12,
            fg,
            pw.saturating_sub(44),
        );
    }
}

// ============================================================================
// 2. Full 24-App Paginated Launchpad & Glass Folders
// ============================================================================

/// Hit-test outcome for the 24-app paginated Launchpad overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchpadHit {
    None,
    Outside,
    SearchBar,
    PageDot(usize),
    FolderChip(UnifiedAppCategory),
    CloseFolder,
    App(UnifiedAppId),
}

/// Interactive model backing the paginated 24-app Launchpad (`F5`) and category glass folders.
#[derive(Clone, Debug)]
pub struct LaunchpadModel {
    pub open: bool,
    pub page: usize,
    pub query: String,
    pub search_focused: bool,
    pub active_folder: Option<UnifiedAppCategory>,
    pub hovered_idx: Option<usize>,
}

impl Default for LaunchpadModel {
    fn default() -> Self {
        Self::new()
    }
}

impl LaunchpadModel {
    pub const fn new() -> Self {
        Self {
            open: false,
            page: 0,
            query: String::new(),
            search_focused: false,
            active_folder: None,
            hovered_idx: None,
        }
    }

    #[allow(dead_code)]
    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.active_folder = None;
            self.hovered_idx = None;
        }
    }

    pub fn set_query(&mut self, q: &str) {
        self.query = String::from(q);
        self.page = 0;
        self.active_folder = None;
    }

    pub fn clear_query(&mut self) {
        self.query.clear();
        self.page = 0;
    }

    pub fn push_query_char(&mut self, ch: char) {
        if self.query.len() < 32 {
            self.query.push(ch);
            self.page = 0;
            self.active_folder = None;
        }
    }

    pub fn pop_query_char(&mut self) {
        self.query.pop();
        self.page = 0;
    }

    pub fn open_folder(&mut self, cat: UnifiedAppCategory) {
        if self.active_folder == Some(cat) {
            self.active_folder = None;
        } else {
            self.active_folder = Some(cat);
        }
    }

    pub fn close_folder(&mut self) {
        self.active_folder = None;
    }

    /// Returns all `UnifiedAppId` entries belonging to `cat`.
    pub fn apps_in_category(cat: UnifiedAppCategory) -> Vec<UnifiedAppId> {
        let mut out = Vec::new();
        for app in UnifiedAppId::ALL {
            if app.descriptor().category == cat {
                out.push(app);
            }
        }
        out
    }

    /// Returns all apps matching `self.query` (empty query yields all 24 `UnifiedAppId` apps).
    pub fn filtered_apps(&self) -> Vec<UnifiedAppId> {
        let q = self.query.trim();
        let mut out = Vec::with_capacity(UNIFIED_APP_COUNT);
        for app in UnifiedAppId::ALL {
            if q.is_empty() {
                out.push(app);
                continue;
            }
            let d = app.descriptor();
            if contains_ascii_ci(d.slug, q)
                || contains_ascii_ci(d.title_en, q)
                || d.title_zh.contains(q)
                || contains_ascii_ci(d.category.label_en(), q)
            {
                out.push(app);
            }
        }
        out
    }

    /// Total number of pages required for the current filtered app list (`>= 1`).
    pub fn page_count(&self) -> usize {
        let count = self.filtered_apps().len();
        count.div_ceil(LAUNCHPAD_PER_PAGE).max(1)
    }

    pub fn set_page(&mut self, page: usize) {
        let max_p = self.page_count().saturating_sub(1);
        self.page = page.min(max_p);
    }

    pub fn next_page(&mut self) {
        let count = self.page_count();
        if count > 1 {
            self.page = (self.page + 1) % count;
        }
    }

    pub fn prev_page(&mut self) {
        let count = self.page_count();
        if count > 1 {
            self.page = (self.page + count - 1) % count;
        }
    }

    /// Returns the slice of apps displayed on the current Launchpad page.
    pub fn current_page_apps(&self) -> Vec<UnifiedAppId> {
        let apps = self.filtered_apps();
        let max_p = apps.len().div_ceil(LAUNCHPAD_PER_PAGE).max(1).saturating_sub(1);
        let page = self.page.min(max_p);
        let start = page * LAUNCHPAD_PER_PAGE;
        if start >= apps.len() {
            return Vec::new();
        }
        let end = (start + LAUNCHPAD_PER_PAGE).min(apps.len());
        apps[start..end].to_vec()
    }
}

/// Computes the centered Launchpad panel rectangle `(x, y, w, h)`.
pub fn launchpad_panel_rect(screen_w: usize, screen_h: usize) -> (usize, usize, usize, usize) {
    let lw = 640usize.min(screen_w.saturating_sub(48).max(320));
    let lh = 436usize.min(screen_h.saturating_sub(96).max(280));
    let lx = screen_w.saturating_sub(lw) / 2;
    let ly = screen_h.saturating_sub(lh) / 2;
    (lx, ly, lw, lh)
}

#[inline]
fn map_unified_to_legacy_icon(app: UnifiedAppId) -> Option<usize> {
    match app {
        UnifiedAppId::ActivityMonitor => Some(0),
        UnifiedAppId::Terminal => Some(1),
        UnifiedAppId::Finder => Some(2),
        UnifiedAppId::TextEdit => Some(3),
        UnifiedAppId::Calculator => Some(4),
        UnifiedAppId::PaintStudio => Some(5),
        UnifiedAppId::AppStore => Some(6),
        UnifiedAppId::Settings => Some(7),
        UnifiedAppId::HomeIot => Some(8),
        UnifiedAppId::Browser => Some(9),
        UnifiedAppId::MessagesChat => Some(10),
        UnifiedAppId::MediaPlayer => Some(11),
        UnifiedAppId::Calendar => Some(12),
        _ => None,
    }
}

fn draw_unified_app_glyph(fb: &mut Framebuffer, x: usize, y: usize, sz: usize, app: UnifiedAppId) {
    if let Some(legacy_idx) = map_unified_to_legacy_icon(app) {
        icons::draw_dock_icon(fb, x, y, sz, legacy_idx);
        return;
    }
    let desc = app.descriptor();
    let base = color_from_rgb(desc.accent_rgb);
    let r = (sz * 24 / 100).max(8);
    fb.fill_squircle_gradient_v(x, y, sz, sz, r, base.lighten(34), base.darken(28));
    fb.draw_squircle_rim_aa(x, y, sz, sz, r, color::WHITE, 82);
    let abbr = match app {
        UnifiedAppId::Notes => "Nt",
        UnifiedAppId::Photos => "Ph",
        UnifiedAppId::PreviewPdf => "PD",
        UnifiedAppId::Mail => "Ml",
        UnifiedAppId::Contacts => "Ct",
        UnifiedAppId::Weather => "Wx",
        UnifiedAppId::Maps => "Mp",
        UnifiedAppId::VoiceMemos => "Vm",
        UnifiedAppId::DiskUtility => "Dk",
        UnifiedAppId::ArchiveUtility => "Ar",
        UnifiedAppId::TimeMachine => "TM",
        _ => "Ap",
    };
    draw_ttf_centered_local(
        fb,
        x,
        y + sz.saturating_sub(14) / 2,
        sz,
        abbr,
        14,
        color::WHITE,
    );
}

fn launchpad_folder_popover_rect(
    lx: usize,
    ly: usize,
    lw: usize,
    lh: usize,
) -> (usize, usize, usize, usize) {
    let fw = 420usize.min(lw.saturating_sub(48));
    let fh = 212usize.min(lh.saturating_sub(100));
    (lx + lw.saturating_sub(fw) / 2, ly + lh.saturating_sub(fh) / 2, fw, fh)
}

/// Renders the paginated 24-app Sequoia Launchpad with search pill, page dots, and glass folders.
pub fn draw_launchpad_24(
    fb: &mut Framebuffer,
    model: &LaunchpadModel,
    screen_w: usize,
    screen_h: usize,
    pal: ThemePalette,
    zh: bool,
) {
    let (lx, ly, lw, lh) = launchpad_panel_rect(screen_w, screen_h);
    let is_light = pal.dock_bg.r > 180;
    fb.draw_soft_shadow(lx, ly, lw, lh, 20, 18, 8, 138);
    fb.draw_glass_panel(
        lx,
        ly,
        lw,
        lh,
        20,
        pal.dock_bg,
        if is_light { 206 } else { 194 },
        color::WHITE,
        if is_light { 150 } else { 78 },
        true,
    );

    // Search capsule
    let sw = 260usize.min(lw.saturating_sub(48));
    let sx = lx + lw.saturating_sub(sw) / 2;
    let sy = ly + 16;
    fb.fill_rounded_rect_alpha(
        sx,
        sy,
        sw,
        28,
        14,
        if is_light { color::WHITE } else { Color::rgb(18, 24, 38) },
        if is_light { 164 } else { 148 },
    );
    fb.draw_rounded_rect_outline_alpha(sx, sy, sw, 28, 14, color::WHITE, 82);
    icons::draw_search_icon(fb, sx + 12, sy + 8, pal.text_muted);
    let placeholder = if zh { "搜索 24 个应用..." } else { "Search 24 apps..." };
    let text = if model.query.is_empty() {
        placeholder
    } else {
        model.query.as_str()
    };
    let tcol = if model.query.is_empty() {
        pal.text_muted
    } else {
        pal.text_primary
    };
    ttf::draw_str(fb, sx + 30, sy + 8, text, 12, tcol, sw.saturating_sub(40));

    // Category glass folder chips
    let chip_y = ly + 52;
    let chip_gap = 6usize;
    let chip_w = (lw.saturating_sub(36 + chip_gap * 5)) / 6;
    for (ci, &cat) in LAUNCHPAD_CATEGORIES.iter().enumerate() {
        let cx = lx + 18 + ci * (chip_w + chip_gap);
        let active = model.active_folder == Some(cat);
        fb.fill_rounded_rect_alpha(
            cx,
            chip_y,
            chip_w,
            22,
            11,
            if active { pal.accent } else { color::WHITE },
            if active { 224 } else if is_light { 92 } else { 26 },
        );
        let clbl = if zh {
            category_label_zh(cat)
        } else {
            cat.label_en()
        };
        draw_ttf_centered_local(
            fb,
            cx,
            chip_y + 5,
            chip_w,
            clbl,
            10,
            if active { color::WHITE } else { pal.text_primary },
        );
    }

    // 4x3 App Grid for active page
    let page_apps = model.current_page_apps();
    let cols = 4usize;
    let rows = 3usize;
    let grid_y = ly + 88;
    let grid_h = lh.saturating_sub(124);
    let cell_w = (lw.saturating_sub(40)) / cols;
    let cell_h = (grid_h / rows).max(74);
    let icon_sz = 48usize.min(cell_h.saturating_sub(26));

    if page_apps.is_empty() {
        draw_ttf_centered_local(
            fb,
            lx + 20,
            grid_y + grid_h / 2 - 8,
            lw.saturating_sub(40),
            if zh { "未找到匹配的应用" } else { "No matching applications" },
            13,
            pal.text_muted,
        );
    } else {
        for (slot, &app) in page_apps.iter().enumerate() {
            let r = slot / cols;
            let c = slot % cols;
            let gx = lx + 20 + c * cell_w;
            let gy = grid_y + r * cell_h;
            let ix = gx + cell_w.saturating_sub(icon_sz) / 2;
            let iy = gy + 4;
            if model.hovered_idx == Some(slot) {
                fb.fill_rounded_rect_alpha(
                    ix.saturating_sub(6),
                    iy.saturating_sub(4),
                    icon_sz + 12,
                    icon_sz + 28,
                    12,
                    color::WHITE,
                    38,
                );
            }
            draw_unified_app_glyph(fb, ix, iy, icon_sz, app);
            let d = app.descriptor();
            let title = if zh { d.title_zh } else { d.title_en };
            draw_ttf_centered_local(fb, gx, iy + icon_sz + 6, cell_w, title, 11, pal.text_primary);
        }
    }

    // Page indicator dots
    let pages = model.page_count();
    let dots_y = ly + lh.saturating_sub(22);
    let total_dw = pages * 14;
    let dots_x0 = lx + lw.saturating_sub(total_dw) / 2 + 7;
    for p in 0..pages {
        let dcx = dots_x0 + p * 14;
        let col = if p == model.page {
            color::WHITE
        } else {
            pal.text_muted
        };
        fb.draw_circle_aa(dcx as isize * 2, dots_y as isize * 2, if p == model.page { 8 } else { 5 }, col);
    }

    // Active Category Glass Folder Popover
    if let Some(cat) = model.active_folder {
        let (fx, fy, fw, fh) = launchpad_folder_popover_rect(lx, ly, lw, lh);
        fb.draw_soft_shadow(fx, fy, fw, fh, 18, 16, 6, 150);
        fb.draw_glass_panel(
            fx,
            fy,
            fw,
            fh,
            18,
            if is_light {
                Color::rgb(242, 246, 255)
            } else {
                Color::rgb(24, 34, 54)
            },
            228,
            color::WHITE,
            138,
            true,
        );
        let ftitle = if zh {
            category_label_zh(cat)
        } else {
            cat.label_en()
        };
        draw_ttf_centered_local(fb, fx, fy + 14, fw, ftitle, 13, pal.text_primary);
        let cat_apps = LaunchpadModel::apps_in_category(cat);
        let fcols = cat_apps.len().clamp(1, 4);
        let fcell_w = (fw.saturating_sub(32)) / fcols;
        let fsz = 46usize;
        for (idx, &app) in cat_apps.iter().enumerate() {
            let col = idx % fcols;
            let row = idx / fcols;
            let ax = fx + 16 + col * fcell_w + fcell_w.saturating_sub(fsz) / 2;
            let ay = fy + 48 + row * 76;
            if ay + fsz + 18 > fy + fh {
                break;
            }
            draw_unified_app_glyph(fb, ax, ay, fsz, app);
            let d = app.descriptor();
            let title = if zh { d.title_zh } else { d.title_en };
            draw_ttf_centered_local(
                fb,
                fx + 16 + col * fcell_w,
                ay + fsz + 6,
                fcell_w,
                title,
                11,
                pal.text_primary,
            );
        }
    }
}

/// Hit-tests the paginated 24-app Launchpad overlay.
pub fn hit_test_launchpad_24(
    model: &LaunchpadModel,
    screen_w: usize,
    screen_h: usize,
    mx: usize,
    my: usize,
) -> LaunchpadHit {
    let (lx, ly, lw, lh) = launchpad_panel_rect(screen_w, screen_h);
    if mx < lx || mx >= lx + lw || my < ly || my >= ly + lh {
        return LaunchpadHit::Outside;
    }

    if let Some(cat) = model.active_folder {
        let (fx, fy, fw, fh) = launchpad_folder_popover_rect(lx, ly, lw, lh);
        if mx < fx || mx >= fx + fw || my < fy || my >= fy + fh {
            return LaunchpadHit::CloseFolder;
        }
        let cat_apps = LaunchpadModel::apps_in_category(cat);
        let fcols = cat_apps.len().clamp(1, 4);
        let fcell_w = (fw.saturating_sub(32)) / fcols;
        if mx >= fx + 16 && my >= fy + 48 {
            let col = (mx - fx - 16) / fcell_w;
            let row = (my - fy - 48) / 76;
            let idx = row * fcols + col;
            if col < fcols {
                if let Some(&app) = cat_apps.get(idx) {
                    return LaunchpadHit::App(app);
                }
            }
        }
        return LaunchpadHit::None;
    }

    // Search pill
    let sw = 260usize.min(lw.saturating_sub(48));
    let sx = lx + lw.saturating_sub(sw) / 2;
    let sy = ly + 16;
    if mx >= sx && mx < sx + sw && my >= sy && my < sy + 28 {
        return LaunchpadHit::SearchBar;
    }

    // Category glass folder chips
    let chip_y = ly + 52;
    let chip_gap = 6usize;
    let chip_w = (lw.saturating_sub(36 + chip_gap * 5)) / 6;
    if my >= chip_y && my < chip_y + 22 && mx >= lx + 18 {
        for (ci, &cat) in LAUNCHPAD_CATEGORIES.iter().enumerate() {
            let cx = lx + 18 + ci * (chip_w + chip_gap);
            if mx >= cx && mx < cx + chip_w {
                return LaunchpadHit::FolderChip(cat);
            }
        }
    }

    // Page dots
    let pages = model.page_count();
    let dots_y = ly + lh.saturating_sub(22);
    if my >= dots_y.saturating_sub(10) && my <= dots_y + 10 {
        let total_dw = pages * 14;
        let dots_x0 = lx + lw.saturating_sub(total_dw) / 2;
        if mx >= dots_x0 && mx < dots_x0 + total_dw {
            let p = (mx - dots_x0) / 14;
            if p < pages {
                return LaunchpadHit::PageDot(p);
            }
        }
    }

    // 4x3 App Grid
    let page_apps = model.current_page_apps();
    let cols = 4usize;
    let rows = 3usize;
    let grid_y = ly + 88;
    let grid_h = lh.saturating_sub(124);
    let cell_w = (lw.saturating_sub(40)) / cols;
    let cell_h = (grid_h / rows).max(74);
    if mx >= lx + 20 && my >= grid_y && my < grid_y + cell_h * rows {
        let col = (mx - lx - 20) / cell_w;
        let row = (my - grid_y) / cell_h;
        let slot = row * cols + col;
        if col < cols {
            if let Some(&app) = page_apps.get(slot) {
                return LaunchpadHit::App(app);
            }
        }
    }

    LaunchpadHit::None
}

// ============================================================================
// 3. macOS Sequoia iPhone Mirroring (300x600 Titanium-bezel floating window)
// ============================================================================

/// Active screen displayed inside the `iPhone Mirroring` window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MirrorView {
    Home,
    App(UnifiedAppId),
    Locked,
}

/// One queued drag-and-drop file transfer targeting `/Users/wmos/Downloads`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorTransferItem {
    pub file_name: String,
    pub dest_path: String,
    pub size_bytes: u64,
    pub progress_pct: u8,
    pub encrypted: bool,
}

/// Outcome returned when clicking inside the floating `iPhone Mirroring` window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum MirrorAction {
    Close,
    Home,
    ToggleIsland,
    OpenApp(UnifiedAppId),
    SwitchPage(usize),
    Unlock,
}

const MIRROR_HOME_APPS: [UnifiedAppId; 12] = [
    UnifiedAppId::Finder,
    UnifiedAppId::Browser,
    UnifiedAppId::MessagesChat,
    UnifiedAppId::MediaPlayer,
    UnifiedAppId::Calendar,
    UnifiedAppId::Notes,
    UnifiedAppId::Photos,
    UnifiedAppId::Weather,
    UnifiedAppId::Maps,
    UnifiedAppId::Mail,
    UnifiedAppId::Settings,
    UnifiedAppId::Terminal,
];

/// Interactive state for the `300x600` Titanium-bezel macOS Sequoia `iPhone Mirroring` window.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct IphoneMirrorState {
    pub visible: bool,
    pub focused: bool,
    pub x: usize,
    pub y: usize,
    pub view: MirrorView,
    pub last_key: Option<char>,
    pub last_click: Option<(usize, usize)>,
    pub transfers: Vec<MirrorTransferItem>,
    pub home_page: usize,
    pub island_expanded: bool,
}

impl IphoneMirrorState {
    pub fn new(screen_w: usize, screen_h: usize) -> Self {
        let x = screen_w.saturating_sub(IPHONE_MIRROR_W + 24);
        let y = screen_h.saturating_sub(IPHONE_MIRROR_H + 86).max(34);
        Self {
            visible: false,
            focused: false,
            x,
            y,
            view: MirrorView::Home,
            last_key: None,
            last_click: None,
            transfers: Vec::new(),
            home_page: 0,
            island_expanded: false,
        }
    }

    #[inline]
    #[allow(dead_code)]
    pub const fn rect(&self) -> (usize, usize, usize, usize) {
        (self.x, self.y, IPHONE_MIRROR_W, IPHONE_MIRROR_H)
    }

    pub fn toggle(&mut self) {
        self.visible = !self.visible;
    }

    #[allow(dead_code)]
    pub fn toggle_island(&mut self) {
        self.island_expanded = !self.island_expanded;
    }

    pub fn handle_key(&mut self, ch: char) -> bool {
        if !self.visible {
            return false;
        }
        self.last_key = Some(ch);
        if self.view == MirrorView::Locked && (ch == '\n' || ch == ' ') {
            self.view = MirrorView::Home;
        }
        true
    }

    /// Queues a drag-and-dropped file transfer into `/Users/wmos/Downloads/<file_name>`.
    pub fn enqueue_drop(&mut self, file_name: &str, size_bytes: u64) -> String {
        let base = file_name
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("transfer.bin");
        let dest_path = format!("{}/{}", MIRROR_DOWNLOAD_DIR, base);
        self.transfers.push(MirrorTransferItem {
            file_name: String::from(base),
            dest_path: dest_path.clone(),
            size_bytes,
            progress_pct: 12,
            encrypted: true,
        });
        if self.transfers.len() > 4 {
            self.transfers.remove(0);
        }
        dest_path
    }

    /// Advances active mirror file transfer progress percentages deterministically.
    pub fn advance_transfers(&mut self, step_pct: u8) {
        for t in &mut self.transfers {
            t.progress_pct = t.progress_pct.saturating_add(step_pct).min(100);
        }
    }

    /// Routes a mouse click at `(mx, my)` inside the `300x600` Titanium `iPhone Mirroring` frame.
    pub fn handle_click(&mut self, mx: usize, my: usize) -> Option<MirrorAction> {
        if !self.visible {
            self.focused = false;
            return None;
        }
        if mx < self.x || mx >= self.x + IPHONE_MIRROR_W || my < self.y || my >= self.y + IPHONE_MIRROR_H {
            self.focused = false;
            return None;
        }
        self.focused = true;
        let lx = mx - self.x;
        let ly = my - self.y;
        self.last_click = Some((lx, ly));

        // Close button in Titanium header
        if lx >= IPHONE_MIRROR_W - 34 && ly < 32 {
            self.visible = false;
            self.focused = false;
            return Some(MirrorAction::Close);
        }
        // Dynamic Island hit target
        let isl_w = if self.island_expanded { 244usize } else { 104usize };
        let isl_h = if self.island_expanded { 64usize } else { 24usize };
        let isl_x = (IPHONE_MIRROR_W.saturating_sub(isl_w)) / 2;
        let isl_y = 34usize;
        if lx >= isl_x && lx < isl_x + isl_w && ly >= isl_y && ly < isl_y + isl_h {
            self.island_expanded = !self.island_expanded;
            return Some(MirrorAction::ToggleIsland);
        }
        // Bottom Home Indicator bar
        if ly >= IPHONE_MIRROR_H - 28 {
            self.view = MirrorView::Home;
            return Some(MirrorAction::Home);
        }

        if self.view == MirrorView::Locked {
            self.view = MirrorView::Home;
            return Some(MirrorAction::Unlock);
        }

        if matches!(self.view, MirrorView::App(_)) {
            if ly < 78 && lx < 88 {
                self.view = MirrorView::Home;
                return Some(MirrorAction::Home);
            }
            return None;
        }

        // Home screen 3x4 icon grid
        let grid_x0 = 24usize;
        let grid_y0 = 112usize;
        let cell_w = (IPHONE_MIRROR_W - 48) / 3;
        let cell_h = 84usize;
        if lx >= grid_x0 && lx < grid_x0 + cell_w * 3 && ly >= grid_y0 && ly < grid_y0 + cell_h * 4 {
            let col = (lx - grid_x0) / cell_w;
            let row = (ly - grid_y0) / cell_h;
            let idx = row * 3 + col;
            if let Some(&app) = MIRROR_HOME_APPS.get(idx) {
                self.view = MirrorView::App(app);
                return Some(MirrorAction::OpenApp(app));
            }
        }

        None
    }
}

/// Renders the `300x600` Titanium-bezel floating macOS Sequoia `iPhone Mirroring` window.
pub fn draw_iphone_mirror(
    fb: &mut Framebuffer,
    state: &IphoneMirrorState,
    pal: ThemePalette,
    zh: bool,
    phase: u32,
) {
    if !state.visible {
        return;
    }
    let x = state.x;
    let y = state.y;
    let w = IPHONE_MIRROR_W;
    let h = IPHONE_MIRROR_H;

    // Outer Titanium shadow & brushed frame
    fb.draw_soft_shadow(x, y, w, h, 38, 22, 10, 162);
    fb.fill_squircle_gradient_v(x, y, w, h, 38, Color::rgb(138, 144, 156), Color::rgb(68, 72, 82));
    fb.draw_squircle_rim_aa(x, y, w, h, 38, color::WHITE, 118);

    // Subtle mirror title bar + close pill
    let title = if zh { "iPhone 镜像" } else { "iPhone Mirroring" };
    draw_ttf_centered_local(fb, x, y + 10, w, title, 11, color::WHITE);
    fb.draw_circle_aa((x + w - 20) as isize * 2, (y + 15) as isize * 2, 12, Color::rgb(255, 95, 87));

    // Inner OLED screen viewport
    let sx = x + 10;
    let sy = y + 28;
    let sw = w - 20;
    let sh = h - 38;
    fb.fill_squircle_gradient_v(sx, sy, sw, sh, 30, Color::rgb(16, 28, 56), Color::rgb(8, 12, 24));
    fb.draw_squircle_rim_aa(sx, sy, sw, sh, 30, color::WHITE, 36);

    // Dynamic Island
    let isl_w = if state.island_expanded { 244usize } else { 104usize };
    let isl_h = if state.island_expanded { 64usize } else { 24usize };
    let isl_x = x + (w.saturating_sub(isl_w)) / 2;
    let isl_y = y + 34;
    if state.island_expanded {
        let activity = if let Some(t) = state.transfers.last() {
            LiveActivityKind::AirDropTransfer {
                progress_pct: t.progress_pct,
                peer_hash: 0x18A4,
            }
        } else {
            LiveActivityKind::NowPlaying {
                pct: 48,
                playing: true,
            }
        };
        let label = state
            .transfers
            .last()
            .map(|t| t.file_name.as_str())
            .unwrap_or("Sequoia Nocturne");
        plugin::draw_live_activity_card(fb, isl_x, isl_y, isl_w, isl_h, activity, label, phase);
    } else {
        fb.fill_rounded_rect(isl_x, isl_y, isl_w, isl_h, 12, Color::rgb(0, 0, 0));
        fb.draw_rounded_rect_outline_alpha(isl_x, isl_y, isl_w, isl_h, 12, color::WHITE, 24);
    }

    match state.view {
        MirrorView::Locked => {
            draw_ttf_centered_local(fb, sx, sy + 160, sw, "10:24", 36, color::WHITE);
            draw_ttf_centered_local(
                fb,
                sx,
                sy + 216,
                sw,
                if zh { "点击以解锁 iPhone" } else { "Click to Unlock iPhone" },
                12,
                Color::rgb(174, 192, 224),
            );
        }
        MirrorView::App(app) => {
            let d = app.descriptor();
            let accent = color_from_rgb(d.accent_rgb);
            fb.fill_rounded_rect(sx + 16, sy + 52, 64, 24, 12, Color::rgb(32, 42, 64));
            draw_ttf_centered_local(fb, sx + 16, sy + 58, 64, if zh { "< 返回" } else { "< Home" }, 11, color::WHITE);
            draw_unified_app_glyph(fb, sx + (sw - 68) / 2, sy + 124, 68, app);
            draw_ttf_centered_local(
                fb,
                sx + 16,
                sy + 206,
                sw - 32,
                if zh { d.title_zh } else { d.title_en },
                16,
                color::WHITE,
            );
            fb.fill_rounded_rect_alpha(sx + 22, sy + 244, sw - 44, 160, 16, accent, 54);
            fb.draw_rounded_rect_outline_alpha(sx + 22, sy + 244, sw - 44, 160, 16, accent.lighten(42), 140);
            draw_ttf_centered_local(
                fb,
                sx + 28,
                sy + 314,
                sw - 56,
                if zh { "实时镜像视图已连接" } else { "Live Mirror Session Active" },
                12,
                color::WHITE,
            );
        }
        MirrorView::Home => {
            let grid_x0 = x + 24;
            let grid_y0 = y + 112;
            let cell_w = (w - 48) / 3;
            let cell_h = 84usize;
            for (idx, &app) in MIRROR_HOME_APPS.iter().enumerate() {
                let col = idx % 3;
                let row = idx / 3;
                let ax = grid_x0 + col * cell_w + (cell_w.saturating_sub(48)) / 2;
                let ay = grid_y0 + row * cell_h;
                draw_unified_app_glyph(fb, ax, ay, 48, app);
                let d = app.descriptor();
                draw_ttf_centered_local(
                    fb,
                    grid_x0 + col * cell_w,
                    ay + 52,
                    cell_w,
                    if zh { d.title_zh } else { d.title_en },
                    10,
                    color::WHITE,
                );
            }
        }
    }

    // Active drag-drop transfer banner targeting /Users/wmos/Downloads
    if let Some(t) = state.transfers.last() {
        let bx = sx + 14;
        let by = sy + sh - 74;
        let bw = sw - 28;
        fb.fill_rounded_rect_alpha(bx, by, bw, 44, 12, Color::rgb(16, 26, 46), 220);
        fb.draw_rounded_rect_outline_alpha(bx, by, bw, 44, 12, pal.accent_bright, 140);
        let mut msg = StackBuf::<48>::new();
        let _ = write!(msg, "{} · {}%", t.file_name, t.progress_pct);
        ttf::draw_str(fb, bx + 10, by + 8, msg.as_str(), 10, color::WHITE, bw - 20);
        fb.fill_rounded_rect(bx + 10, by + 28, bw - 20, 5, 2, Color::rgb(38, 52, 78));
        let fill_w = ((bw - 20) * (t.progress_pct as usize)) / 100;
        fb.fill_rounded_rect(bx + 10, by + 28, fill_w.max(6), 5, 2, Color::rgb(52, 211, 153));
    }

    // Bottom iOS Home Indicator
    fb.fill_rounded_rect_alpha(x + (w - 104) / 2, y + h - 18, 104, 4, 2, color::WHITE, 224);
}

// ============================================================================
// 4. AirDrop Concentric Radar & Encrypted Transfer Confirmation Card
// ============================================================================

/// Nearby peer discovered by the AirDrop concentric radar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AirDropNode {
    pub id: String,
    pub name: String,
    pub angle_deg: u16,
    pub ring: u8,
    pub verified: bool,
}

/// Encrypted AirDrop transfer confirmation card state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AirDropTransferCard {
    pub peer_name: String,
    pub file_name: String,
    pub size_bytes: u64,
    pub progress_pct: u8,
    pub tls_cipher: &'static str,
    pub accepted: bool,
    pub completed: bool,
}

impl AirDropTransferCard {
    pub fn new(peer_name: &str, file_name: &str, size_bytes: u64) -> Self {
        Self {
            peer_name: String::from(peer_name),
            file_name: String::from(file_name),
            size_bytes,
            progress_pct: 0,
            tls_cipher: AIRDROP_DEFAULT_CIPHER,
            accepted: false,
            completed: false,
        }
    }

    pub fn accept(&mut self) {
        self.accepted = true;
    }

    pub fn advance(&mut self, delta: u8) {
        if !self.accepted {
            return;
        }
        self.progress_pct = self.progress_pct.saturating_add(delta).min(100);
        if self.progress_pct >= 100 {
            self.completed = true;
        }
    }
}

/// Returns seeded nearby Apple ecosystem nodes for the AirDrop discovery radar.
pub fn default_airdrop_nodes() -> Vec<AirDropNode> {
    vec![
        AirDropNode {
            id: String::from("mac-studio"),
            name: String::from("Mac Studio"),
            angle_deg: 42,
            ring: 1,
            verified: true,
        },
        AirDropNode {
            id: String::from("iphone-16"),
            name: String::from("iPhone 16 Pro"),
            angle_deg: 145,
            ring: 2,
            verified: true,
        },
        AirDropNode {
            id: String::from("ipad-pro"),
            name: String::from("iPad Pro M4"),
            angle_deg: 280,
            ring: 2,
            verified: false,
        },
    ]
}

/// Renders a pure-integer concentric AirDrop discovery radar with animated pulse wave and nodes.
pub fn draw_airdrop_radar(
    fb: &mut Framebuffer,
    cx: usize,
    cy: usize,
    radius: usize,
    phase: u32,
    nodes: &[AirDropNode],
    pal: ThemePalette,
) {
    let r = radius.max(24);
    let cx2 = cx as isize * 2;
    let cy2 = cy as isize * 2;

    // 3 static concentric radar rings
    for i in 1..=3usize {
        let rr2 = ((r * i * 2) / 3) as isize;
        let alpha = match i {
            1 => 140u8,
            2 => 104u8,
            _ => 72u8,
        };
        fb.draw_ring_aa(cx2, cy2, rr2, (rr2 - 3).max(1), pal.accent_bright, alpha);
    }

    // Animated expanding integer pulse wave ring
    let pulse_frac = (phase % 60) as usize;
    let pulse_r = ((r * (12 + pulse_frac)) / 72).max(8).min(r);
    let pulse_alpha = (180usize.saturating_sub(pulse_frac * 2)).clamp(24, 180) as u8;
    fb.draw_ring_aa(
        cx2,
        cy2,
        (pulse_r * 2) as isize,
        ((pulse_r * 2).saturating_sub(4)) as isize,
        Color::rgb(96, 210, 255),
        pulse_alpha,
    );

    // Center self-node orb
    fb.draw_circle_aa(cx2, cy2, 22, pal.accent);
    fb.draw_circle_aa(cx2, cy2, 10, color::WHITE);

    // Peer device nodes placed via pure-integer Q8 trigonometry
    for node in nodes {
        let ring = node.ring.clamp(1, 3) as usize;
        let nr = (r * ring) / 3;
        let (sin_q8, cos_q8) = sin_cos_q8(node.angle_deg);
        let nx = (cx as i32 + (nr as i32 * cos_q8) / 256).max(6) as usize;
        let ny = (cy as i32 + (nr as i32 * sin_q8) / 256).max(6) as usize;
        let dot_col = if node.verified {
            Color::rgb(52, 211, 153)
        } else {
            Color::rgb(56, 189, 248)
        };
        fb.draw_circle_aa(nx as isize * 2, ny as isize * 2, 14, dot_col);
        fb.draw_circle_aa(nx as isize * 2, ny as isize * 2, 6, color::WHITE);
        draw_ttf_centered_local(
            fb,
            nx.saturating_sub(44),
            ny + 10,
            88,
            &node.name,
            9,
            color::WHITE,
        );
    }
}

/// Renders an encrypted AirDrop transfer confirmation card (`TLS 1.3 / ChaCha20-Poly1305`).
#[allow(clippy::too_many_arguments)]
pub fn draw_airdrop_transfer_card(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    card: &AirDropTransferCard,
    pal: ThemePalette,
    zh: bool,
) {
    if w < 120 || h < 84 {
        return;
    }
    fb.draw_soft_shadow(x, y, w, h, 16, 14, 6, 142);
    fb.draw_glass_panel(
        x,
        y,
        w,
        h,
        16,
        Color::rgb(16, 26, 46),
        228,
        Color::rgb(96, 210, 255),
        118,
        true,
    );
    icons::draw_sf_symbol(fb, x + 14, y + 14, 18, SfSymbolKind::LockShield, Color::rgb(52, 211, 153));
    ttf::draw_str(fb, x + 38, y + 14, &card.peer_name, 13, color::WHITE, w.saturating_sub(52));
    let mut detail = StackBuf::<64>::new();
    let _ = write!(detail, "{} ({} B)", card.file_name, card.size_bytes);
    ttf::draw_str(fb, x + 14, y + 38, detail.as_str(), 11, Color::rgb(206, 224, 248), w.saturating_sub(28));
    ttf::draw_str(
        fb,
        x + 14,
        y + 56,
        card.tls_cipher,
        10,
        Color::rgb(110, 231, 183),
        w.saturating_sub(28),
    );

    if card.accepted || card.completed {
        let bar_w = w.saturating_sub(28);
        let fill_w = (bar_w * (card.progress_pct.min(100) as usize)) / 100;
        fb.fill_rounded_rect(x + 14, y + h - 24, bar_w, 6, 3, Color::rgb(38, 52, 78));
        fb.fill_rounded_rect(
            x + 14,
            y + h - 24,
            fill_w.max(6),
            6,
            3,
            if card.completed {
                Color::rgb(52, 211, 153)
            } else {
                pal.accent_bright
            },
        );
    } else {
        let bw = (w.saturating_sub(36)) / 2;
        let by = y + h - 34;
        fb.fill_rounded_rect(x + 14, by, bw, 24, 8, Color::rgb(56, 66, 88));
        draw_ttf_centered_local(fb, x + 14, by + 6, bw, if zh { "拒绝" } else { "Decline" }, 11, color::WHITE);
        fb.fill_rounded_rect(x + 22 + bw, by, bw, 24, 8, pal.accent);
        draw_ttf_centered_local(fb, x + 22 + bw, by + 6, bw, if zh { "接受" } else { "Accept" }, 11, color::WHITE);
    }
}

// ============================================================================
// 5. Comprehensive WMOS v92.0.0 Selftest
// ============================================================================

/// Verifies snap zones, green tiling popover, 24-app Launchpad pagination/filtering, Q12 Dock
/// magnification, Dynamic Island Live Activities, `iPhone Mirroring` routing, AirDrop radar
/// rendering on a cleared offscreen `Framebuffer`, clipboard history sync, and dirty-rect
/// blur/vibrancy/HiDPI helpers.
pub fn sequoia_fluid_mirror_v92_selftest() -> bool {
    let work = (0usize, 26usize, 1280usize, 706usize);

    // 1. Snap zones (7 zones)
    if detect_snap_zone(4, 300, 1280, 800, 26) != Some(SequoiaSnapZone::Left)
        || detect_snap_zone(1275, 300, 1280, 800, 26) != Some(SequoiaSnapZone::Right)
        || detect_snap_zone(640, 28, 1280, 800, 26) != Some(SequoiaSnapZone::TopFill)
        || detect_snap_zone(4, 40, 1280, 800, 26) != Some(SequoiaSnapZone::TopLeft)
        || detect_snap_zone(1275, 40, 1280, 800, 26) != Some(SequoiaSnapZone::TopRight)
        || detect_snap_zone(4, 780, 1280, 800, 26) != Some(SequoiaSnapZone::BottomLeft)
        || detect_snap_zone(1275, 780, 1280, 800, 26) != Some(SequoiaSnapZone::BottomRight)
        || detect_snap_zone(640, 400, 1280, 800, 26).is_some()
    {
        return false;
    }
    let (lx, _, lw, _) = snap_zone_rect(SequoiaSnapZone::Left, work);
    let (rx, _, rw, _) = snap_zone_rect(SequoiaSnapZone::Right, work);
    if lx + lw > rx || rw == 0 {
        return false;
    }

    // 2. Green traffic-light tiling popover hit-test
    let (px, py, _, _) = tile_popover_layout(120, 60, 1280, 800);
    for (i, &expected) in TILE_POPOVER_ITEMS.iter().enumerate() {
        let hit = hit_test_tile_popover(
            120,
            60,
            1280,
            800,
            px + 32,
            py + POPOVER_PAD_Y + i * POPOVER_ITEM_H + 10,
        );
        if hit != Some(expected) {
            return false;
        }
    }
    if hit_test_tile_popover(120, 60, 1280, 800, 10, 10).is_some() {
        return false;
    }

    // 3. Full 24-app Launchpad pagination, filtering, and category glass folders
    let mut lp = LaunchpadModel::new();
    if lp.filtered_apps().len() != 24 || lp.page_count() != 2 {
        return false;
    }
    let p0 = lp.current_page_apps();
    lp.next_page();
    let p1 = lp.current_page_apps();
    if p0.len() != 12 || p1.len() != 12 || p0[0] == p1[0] {
        return false;
    }
    lp.set_query("mail");
    if lp.filtered_apps() != vec![UnifiedAppId::Mail] || lp.page_count() != 1 {
        return false;
    }
    lp.clear_query();
    lp.open_folder(UnifiedAppCategory::MediaCreative);
    if lp.active_folder != Some(UnifiedAppCategory::MediaCreative)
        || LaunchpadModel::apps_in_category(UnifiedAppCategory::MediaCreative).is_empty()
    {
        return false;
    }
    lp.close_folder();

    // 4. Q12 Dock magnification (idle strictly 1.0x, hover > 1.0x up to ~1.38x) + pin + icon modes
    let idle_q12 = plugin::dock_magnification_q12(0, 100, false);
    let peak_q12 = plugin::dock_magnification_q12(0, 100, true);
    let mid_q12 = plugin::dock_magnification_q12(50, 100, true);
    let far_q12 = plugin::dock_magnification_q12(120, 100, true);
    if idle_q12 != plugin::DOCK_MAG_Q12_ONE
        || peak_q12 != plugin::DOCK_MAG_Q12_MAX
        || !(peak_q12 > mid_q12 && mid_q12 > idle_q12)
        || far_q12 != plugin::DOCK_MAG_Q12_ONE
        || plugin::dock_magnified_size(42, idle_q12) != 42
        || plugin::dock_magnified_size(42, peak_q12) <= 42
    {
        return false;
    }
    let orig_mode = plugin::icon_appearance_mode();
    if orig_mode != IconAppearanceMode::Default {
        return false;
    }
    let base_c = Color::rgb(56, 189, 248);
    if plugin::transform_icon_color(base_c, IconAppearanceMode::Default) != base_c
        || plugin::transform_icon_color(base_c, IconAppearanceMode::Dark) == base_c
        || plugin::transform_icon_color(base_c, IconAppearanceMode::Tinted(0xFF8020)) == base_c
    {
        return false;
    }
    let min_slots = plugin::compute_minimized_dock_slots(1280, 800, {
        let mut m = [false; plugin::APP_COUNT];
        m[1] = true;
        m[3] = true;
        m
    });
    if min_slots.len() != 2 || min_slots[1].slot_x <= min_slots[0].slot_x {
        return false;
    }

    // 5. Dynamic Island Live Activity state + iPhone Mirroring click/key/drop routing
    plugin::set_island_airdrop_progress(true, 64);
    let island_ok = plugin::get_island_airdrop_progress() == (true, 64);
    plugin::set_island_airdrop_progress(false, 0);
    if !island_ok || plugin::get_island_airdrop_progress() != (false, 0) {
        return false;
    }

    let mut mirror = IphoneMirrorState::new(1280, 800);
    mirror.visible = true;
    let dest = mirror.enqueue_drop("notes.pdf", 4096);
    if dest != "/Users/wmos/Downloads/notes.pdf" || mirror.transfers.len() != 1 {
        return false;
    }
    mirror.advance_transfers(50);
    if mirror.transfers[0].progress_pct != 62 {
        return false;
    }
    if mirror.handle_click(mirror.x + 150, mirror.y + 44) != Some(MirrorAction::ToggleIsland)
        || !mirror.island_expanded
    {
        return false;
    }
    if !mirror.handle_key('a') || mirror.last_key != Some('a') {
        return false;
    }
    if mirror.handle_click(mirror.x + 56, mirror.y + 140) != Some(MirrorAction::OpenApp(UnifiedAppId::Finder)) {
        return false;
    }
    if mirror.handle_click(mirror.x + 150, mirror.y + IPHONE_MIRROR_H - 12) != Some(MirrorAction::Home) {
        return false;
    }

    // 6. Universal Clipboard SoftBus sync packet roundtrip
    let pkt = SoftBusClipPacket {
        version: clipboard::SOFTBUS_CLIP_VERSION,
        kind: ClipKind::Image,
        seq: 42,
        source_node: String::from("mac-studio"),
        text_or_summary: String::from("Screenshot 64x64"),
        image_meta: Some(clipboard::ClipImageMeta {
            w: 64,
            h: 64,
            byte_len: 16384,
            hash: clipboard::fnv1a_32(b"wmos-v92"),
        }),
    };
    let wire = clipboard::encode_softbus_clip_packet(&pkt);
    let parsed = match clipboard::decode_softbus_clip_packet(&wire) {
        Some(p) => p,
        None => return false,
    };
    if parsed != pkt || clipboard::decode_softbus_clip_packet(&wire[..6]).is_some() {
        return false;
    }
    let _ = ClipPayload::Text(String::new()); // ensure ClipPayload stays reachable

    // 7. Dirty-rect blur, Vibrancy text contrast, and HiDPI integer scaling
    let mut blur_buf = vec![0x00FF_FFFFu32; 48 * 48];
    for i in 0..blur_buf.len() {
        if i % 2 == 0 {
            blur_buf[i] = 0x0000_0000;
        }
    }
    let dr = DirtyRect::new(8, 8, 24, 24);
    let blurred_px = blur::box_blur_dirty_rects(&mut blur_buf, 48, &[dr], 2);
    if blurred_px != 24 * 24 {
        return false;
    }
    let dark_text = blur::vibrancy_text_color(220, true);
    let light_text = blur::vibrancy_text_color(32, true);
    if dark_text >= light_text
        || HidpiScale::Scale100.scale_px(100) != 100
        || HidpiScale::Scale150.scale_px(100) != 150
        || HidpiScale::Scale200.scale_px(100) != 200
        || HidpiScale::Scale150.unscale_px(150) != 100
        || HidpiScale::Scale200.unscale_px(200) != 100
    {
        return false;
    }

    // 8. Offscreen Framebuffer render check (cleared before drawing!)
    let fw = 680usize;
    let fh = 640usize;
    let mut vram = vec![0u32; fw * fh];
    let info = crate::boot_info::FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: fw,
        height: fh,
        pitch: fw * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(info);
    let bg = Color::rgb(12, 18, 30);
    fb.clear(bg);
    let bg_raw = bg.pack(&info);
    let pal = Theme::Dark.palette();

    let nodes = default_airdrop_nodes();
    draw_airdrop_radar(&mut fb, 160, 160, 96, 18, &nodes, pal);
    let mut radar_lit = 0usize;
    for py in 72..248 {
        for px in 72..248 {
            if fb.get_pixel_raw(px, py) != bg_raw {
                radar_lit += 1;
            }
        }
    }
    if radar_lit < 400 {
        return false;
    }

    let mut card = AirDropTransferCard::new("iPhone 16 Pro", "photo.png", 8192);
    card.accept();
    card.advance(75);
    draw_airdrop_transfer_card(&mut fb, 320, 40, 260, 118, &card, pal, false);
    draw_snap_preview(&mut fb, SequoiaSnapZone::Left, (0, 0, fw, fh), pal, false);
    draw_tile_popover(&mut fb, 140, 40, fw, fh, pal, Some(TilePopoverItem::Fill), false);
    draw_launchpad_24(&mut fb, &lp, fw, fh, pal, false);

    let mut mirror_draw = IphoneMirrorState::new(fw, fh);
    mirror_draw.visible = true;
    mirror_draw.x = 340;
    mirror_draw.y = 20;
    let _ = mirror_draw.enqueue_drop("demo.txt", 128);
    draw_iphone_mirror(&mut fb, &mirror_draw, pal, false, 12);
    plugin::draw_live_activity_card(
        &mut fb,
        24,
        340,
        280,
        72,
        LiveActivityKind::AirDropTransfer {
            progress_pct: 72,
            peer_hash: 0xABCD,
        },
        "Sending photo.png",
        9,
    );
    if fb.get_pixel_raw(mirror_draw.x + 150, mirror_draw.y + 300) == bg_raw {
        return false;
    }

    serial_println!(
        "[wmos] sequoia_fluid_mirror_v92 selftest ok snap=ok popover=ok launchpad24=ok dock_q12=ok mirror=ok radar=ok clip_sync=ok blur=ok"
    );
    true
}
