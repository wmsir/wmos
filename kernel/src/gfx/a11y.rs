//! WMOS System Accessibility Engine (VoiceOver / Narrator / Daltonizer / Magnifier).
//!
//! Pure-integer (`#![no_std]`, zero floating-point) accessibility subsystem providing:
//! - Semantic UI Accessibility Tree (`A11yTree` / `A11yNode` / `A11yRole`) with
//!   cyclic Tab / Shift-Tab focus traversal, z-order / smallest-area hit-testing,
//!   and screen-reader spoken announcement formatting (e.g. `"Button: Wi-Fi, On"`).
//! - Real-time pixel filters (`ColorFilterMode`) including High-Contrast, Rec.709
//!   Q10 Grayscale, Color Invert, and exact Q10 3x3 LMS Daltonization correction
//!   matrices for Protanopia, Deuteranopia, and Tritanopia.
//! - Pure-integer 2x / 3x Screen Magnifier (`magnify_region`) with edge-safe
//!   viewport clamping and exact uniform pixel block scaling.

use alloc::string::String;
use alloc::vec::Vec;

/// Q10 unity constant (`1.0` in 10-bit fractional fixed-point).
const Q10_ONE: i32 = 1_024;
const Q10_HALF: i32 = 512;

/// Exact Q10 3x3 LMS Daltonization correction matrix for Protanopia (L-cone deficiency).
/// Derived from normalized Hunt-Pointer-Estevez LMS + Vienot projection + Fidaner error shift.
/// Every row sums to exactly 1024 so neutral black, grays, and white stay invariant.
const DALTON_PROTAN_Q10: [[i32; 3]; 3] = [
    [1_024, 0, 0],
    [420, 604, 0],
    [599, -599, 1_024],
];

/// Exact Q10 3x3 LMS Daltonization correction matrix for Deuteranopia (M-cone deficiency).
/// Every row sums to exactly 1024 so neutral black, grays, and white stay invariant.
const DALTON_DEUTAN_Q10: [[i32; 3]; 3] = [
    [1_024, 0, 0],
    [141, 883, 0],
    [508, -508, 1_024],
];

/// Exact Q10 3x3 LMS Daltonization correction matrix for Tritanopia (S-cone deficiency).
/// Shifts lost blue-yellow cone error oppositely into red and green channels to maximize
/// blue-vs-green and blue-vs-yellow contrast while keeping neutral grays exact (row sum = 1024).
const DALTON_TRITAN_Q10: [[i32; 3]; 3] = [
    [1_024, -757, 757],
    [0, 1_780, -756],
    [0, 0, 1_024],
];

/// Semantic UI role for a node in the accessibility tree.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum A11yRole {
    Window,
    Button,
    TextField,
    Menu,
    ListItem,
    Slider,
    Toggle,
    Heading,
}

#[allow(dead_code)]
impl A11yRole {
    /// Returns the human-readable spoken role name used by the screen reader.
    pub const fn spoken_name(self) -> &'static str {
        match self {
            Self::Window => "Window",
            Self::Button => "Button",
            Self::TextField => "Text Field",
            Self::Menu => "Menu",
            Self::ListItem => "List Item",
            Self::Slider => "Slider",
            Self::Toggle => "Toggle",
            Self::Heading => "Heading",
        }
    }

    /// Returns `true` if controls with this role participate in keyboard Tab focus traversal.
    pub const fn is_interactive(self) -> bool {
        !matches!(self, Self::Window | Self::Heading)
    }
}

/// Single semantic widget node inside [`A11yTree`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct A11yNode {
    pub id: u32,
    pub role: A11yRole,
    pub label: String,
    pub value: String,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub focused: bool,
    pub enabled: bool,
}

#[allow(dead_code)]
impl A11yNode {
    /// Returns `true` when this node can receive keyboard Tab focus.
    pub fn is_focusable(&self) -> bool {
        self.enabled && self.role.is_interactive()
    }

    /// Returns `true` if point `(px, py)` lies inside `[x, x + w) x [y, y + h)`.
    pub fn contains(&self, px: i32, py: i32) -> bool {
        if self.w == 0 || self.h == 0 {
            return false;
        }
        let x_end = (self.x as i64) + (self.w as i64);
        let y_end = (self.y as i64) + (self.h as i64);
        let px64 = px as i64;
        let py64 = py as i64;
        px64 >= (self.x as i64) && px64 < x_end && py64 >= (self.y as i64) && py64 < y_end
    }

    /// Formats a screen-reader spoken cue such as `"Button: Wi-Fi, On"` or
    /// `"Slider: Brightness, 80%"` or `"Button: Submit, Disabled"`.
    pub fn format_announcement(&self) -> String {
        let mut out = String::from(self.role.spoken_name());
        if !self.label.is_empty() {
            out.push_str(": ");
            out.push_str(&self.label);
        }
        if !self.value.is_empty() {
            out.push_str(", ");
            out.push_str(&self.value);
        }
        if !self.enabled {
            out.push_str(", Disabled");
        }
        out
    }

    #[inline]
    fn area(&self) -> u64 {
        (self.w as u64).saturating_mul(self.h as u64)
    }
}

/// System-wide UI Accessibility Tree supporting keyboard focus navigation,
/// pointer hit-testing, and spoken VoiceOver/Narrator announcements.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct A11yTree {
    nodes: Vec<A11yNode>,
    next_id: u32,
}

#[allow(dead_code)]
impl A11yTree {
    /// Creates an empty accessibility tree.
    pub const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            next_id: 1,
        }
    }

    /// Removes all nodes from the tree.
    pub fn clear(&mut self) {
        self.nodes.clear();
    }

    /// Returns the number of registered nodes.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns `true` if no nodes are registered.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns an immutable slice of all nodes in registration order.
    pub fn nodes(&self) -> &[A11yNode] {
        &self.nodes
    }

    /// Inserts a pre-built [`A11yNode`], enforcing the single-focus invariant.
    /// If `node.id == 0`, assigns the next monotonic non-zero ID.
    pub fn add_node(&mut self, mut node: A11yNode) -> u32 {
        if node.id == 0 {
            let id = self.alloc_id();
            node.id = id;
        } else if node.id >= self.next_id {
            self.next_id = node.id.saturating_add(1).max(1);
        }

        if node.focused {
            if node.is_focusable() {
                for existing in &mut self.nodes {
                    existing.focused = false;
                }
            } else {
                node.focused = false;
            }
        }

        let id = node.id;
        self.nodes.push(node);
        id
    }

    /// Convenience constructor that creates and inserts a node, returning its ID.
    #[allow(clippy::too_many_arguments)]
    pub fn push_node(
        &mut self,
        role: A11yRole,
        label: &str,
        value: &str,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        enabled: bool,
    ) -> u32 {
        let id = self.alloc_id();
        self.add_node(A11yNode {
            id,
            role,
            label: String::from(label),
            value: String::from(value),
            x,
            y,
            w,
            h,
            focused: false,
            enabled,
        })
    }

    /// Removes a node by ID. Returns `true` if a node was removed.
    pub fn remove_node(&mut self, id: u32) -> bool {
        if let Some(pos) = self.nodes.iter().position(|n| n.id == id) {
            self.nodes.remove(pos);
            true
        } else {
            false
        }
    }

    /// Looks up a node by ID.
    pub fn node(&self, id: u32) -> Option<&A11yNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// Updates a node's dynamic value string (e.g. `"On"` -> `"Off"`, `"50%"` -> `"75%"`).
    pub fn set_value(&mut self, id: u32, value: &str) -> bool {
        if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) {
            node.value.clear();
            node.value.push_str(value);
            true
        } else {
            false
        }
    }

    /// Enables or disables a node; clears its focus if disabled.
    pub fn set_enabled(&mut self, id: u32, enabled: bool) -> bool {
        if let Some(node) = self.nodes.iter_mut().find(|n| n.id == id) {
            node.enabled = enabled;
            if !enabled {
                node.focused = false;
            }
            true
        } else {
            false
        }
    }

    /// Moves focus directly to `id` if it exists and is focusable.
    pub fn set_focus(&mut self, id: u32) -> bool {
        let target_idx = match self.nodes.iter().position(|n| n.id == id) {
            Some(idx) if self.nodes[idx].is_focusable() => idx,
            _ => return false,
        };
        for node in &mut self.nodes {
            node.focused = false;
        }
        self.nodes[target_idx].focused = true;
        true
    }

    /// Clears keyboard focus across all nodes.
    pub fn clear_focus(&mut self) {
        for node in &mut self.nodes {
            node.focused = false;
        }
    }

    /// Returns the currently focused node, if any.
    pub fn focused(&self) -> Option<&A11yNode> {
        self.nodes.iter().find(|n| n.focused)
    }

    /// Tab traversal: advances focus cyclically to the next focusable node.
    pub fn focus_next(&mut self) -> Option<&A11yNode> {
        let len = self.nodes.len();
        if len == 0 {
            return None;
        }
        let cur = self.nodes.iter().position(|n| n.focused);
        let start = match cur {
            Some(idx) => (idx + 1) % len,
            None => 0,
        };
        let mut chosen = None;
        for step in 0..len {
            let idx = (start + step) % len;
            if self.nodes[idx].is_focusable() {
                chosen = Some(idx);
                break;
            }
        }
        let target = chosen?;
        for node in &mut self.nodes {
            node.focused = false;
        }
        self.nodes[target].focused = true;
        Some(&self.nodes[target])
    }

    /// Shift-Tab traversal: moves focus cyclically to the previous focusable node.
    pub fn focus_prev(&mut self) -> Option<&A11yNode> {
        let len = self.nodes.len();
        if len == 0 {
            return None;
        }
        let cur = self.nodes.iter().position(|n| n.focused);
        let start = match cur {
            Some(idx) => (idx + len - 1) % len,
            None => len - 1,
        };
        let mut chosen = None;
        for step in 0..len {
            let idx = (start + len - step) % len;
            if self.nodes[idx].is_focusable() {
                chosen = Some(idx);
                break;
            }
        }
        let target = chosen?;
        for node in &mut self.nodes {
            node.focused = false;
        }
        self.nodes[target].focused = true;
        Some(&self.nodes[target])
    }

    /// Pointer hit-testing: returns the most specific (smallest-area, top-most on ties)
    /// node whose bounding rectangle contains `(px, py)`.
    pub fn hit_test(&self, px: i32, py: i32) -> Option<&A11yNode> {
        let mut best: Option<&A11yNode> = None;
        for node in &self.nodes {
            if !node.contains(px, py) {
                continue;
            }
            match best {
                None => best = Some(node),
                Some(prev) => {
                    // Prefer smaller nested widgets over enclosing containers,
                    // and later (higher z-order) nodes on equal area.
                    if node.area() <= prev.area() {
                        best = Some(node);
                    }
                }
            }
        }
        best
    }

    /// Generates the spoken announcement for the currently focused node.
    pub fn announce_focused(&self) -> Option<String> {
        self.focused().map(A11yNode::format_announcement)
    }

    /// Generates the spoken announcement for a specific node by ID.
    pub fn announce_node(&self, id: u32) -> Option<String> {
        self.node(id).map(A11yNode::format_announcement)
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id.max(1);
        self.next_id = id.wrapping_add(1).max(1);
        id
    }
}

/// Full-screen accessibility color filter and color-blindness Daltonization modes.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorFilterMode {
    None,
    HighContrast,
    Grayscale,
    Invert,
    Protanopia,
    Deuteranopia,
    Tritanopia,
}

#[allow(dead_code)]
impl ColorFilterMode {
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::HighContrast => "High Contrast",
            Self::Grayscale => "Grayscale",
            Self::Invert => "Invert Colors",
            Self::Protanopia => "Protanopia (Red-Weak Daltonize)",
            Self::Deuteranopia => "Deuteranopia (Green-Weak Daltonize)",
            Self::Tritanopia => "Tritanopia (Blue-Yellow Daltonize)",
        }
    }

    /// Returns the Q10 3x3 integer LMS Daltonization matrix for dichromacy modes.
    pub const fn dalton_matrix_q10(self) -> Option<[[i32; 3]; 3]> {
        match self {
            Self::Protanopia => Some(DALTON_PROTAN_Q10),
            Self::Deuteranopia => Some(DALTON_DEUTAN_Q10),
            Self::Tritanopia => Some(DALTON_TRITAN_Q10),
            _ => None,
        }
    }
}

/// Applies the selected pure-integer color filter to a single `0xAARRGGBB` / `0x00RRGGBB` pixel,
/// preserving the upper alpha byte untouched.
#[allow(dead_code)]
#[inline]
pub const fn filter_pixel(pixel: u32, mode: ColorFilterMode) -> u32 {
    if matches!(mode, ColorFilterMode::None) {
        return pixel;
    }
    let alpha = pixel & 0xFF00_0000;
    let r = ((pixel >> 16) & 0xFF) as i32;
    let g = ((pixel >> 8) & 0xFF) as i32;
    let b = (pixel & 0xFF) as i32;

    let (nr, ng, nb) = match mode {
        ColorFilterMode::None => (r, g, b),
        ColorFilterMode::HighContrast => (
            clamp_u8((r - 128) * 2 + 128),
            clamp_u8((g - 128) * 2 + 128),
            clamp_u8((b - 128) * 2 + 128),
        ),
        ColorFilterMode::Grayscale => {
            // Exact Q10 Rec.709 luminance: (218*R + 732*G + 74*B + 512) >> 10
            let y = clamp_u8((218 * r + 732 * g + 74 * b + Q10_HALF) >> 10);
            (y, y, y)
        }
        ColorFilterMode::Invert => (255 - r, 255 - g, 255 - b),
        ColorFilterMode::Protanopia => apply_matrix_q10(r, g, b, &DALTON_PROTAN_Q10),
        ColorFilterMode::Deuteranopia => apply_matrix_q10(r, g, b, &DALTON_DEUTAN_Q10),
        ColorFilterMode::Tritanopia => apply_matrix_q10(r, g, b, &DALTON_TRITAN_Q10),
    };

    alpha | ((nr as u32) << 16) | ((ng as u32) << 8) | (nb as u32)
}

/// Applies a pure-integer accessibility color filter in-place across a 32-bit pixel buffer.
#[allow(dead_code)]
pub fn apply_color_filter(pixels: &mut [u32], mode: ColorFilterMode) {
    if matches!(mode, ColorFilterMode::None) {
        return;
    }
    for px in pixels.iter_mut() {
        *px = filter_pixel(*px, mode);
    }
}

#[inline]
const fn apply_matrix_q10(r: i32, g: i32, b: i32, m: &[[i32; 3]; 3]) -> (i32, i32, i32) {
    let nr = (m[0][0] * r + m[0][1] * g + m[0][2] * b + Q10_HALF) >> 10;
    let ng = (m[1][0] * r + m[1][1] * g + m[1][2] * b + Q10_HALF) >> 10;
    let nb = (m[2][0] * r + m[2][1] * g + m[2][2] * b + Q10_HALF) >> 10;
    (clamp_u8(nr), clamp_u8(ng), clamp_u8(nb))
}

#[inline]
const fn clamp_u8(v: i32) -> i32 {
    if v < 0 {
        0
    } else if v > 255 {
        255
    } else {
        v
    }
}

/// Pure-integer screen magnifier copying a zoomed viewport around `(cx, cy)` from `src`
/// (`src_w x src_h`) into `dst` (`dst_w x dst_h`) using exact `zoom x zoom` pixel blocks
/// (supports `zoom = 2` for 2x, `zoom = 3` for 3x, clamped to `1..=8`).
///
/// Returns `false` if dimensions are zero or slices are smaller than required.
#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub fn magnify_region(
    src: &[u32],
    src_w: usize,
    src_h: usize,
    cx: usize,
    cy: usize,
    zoom_x2_or_x3: u8,
    dst: &mut [u32],
    dst_w: usize,
    dst_h: usize,
) -> bool {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return false;
    }
    let src_len = match src_w.checked_mul(src_h) {
        Some(n) if src.len() >= n => n,
        _ => return false,
    };
    let dst_len = match dst_w.checked_mul(dst_h) {
        Some(n) if dst.len() >= n => n,
        _ => return false,
    };
    let _ = (src_len, dst_len);

    let z = (zoom_x2_or_x3 as usize).clamp(1, 8);
    let view_w = dst_w.div_ceil(z);
    let view_h = dst_h.div_ceil(z);

    let clamped_cx = cx.min(src_w - 1);
    let clamped_cy = cy.min(src_h - 1);

    let max_ox = src_w.saturating_sub(view_w);
    let max_oy = src_h.saturating_sub(view_h);

    let origin_x = clamped_cx.saturating_sub(dst_w / (2 * z)).min(max_ox);
    let origin_y = clamped_cy.saturating_sub(dst_h / (2 * z)).min(max_oy);

    for dy in 0..dst_h {
        let sy = (origin_y + dy / z).min(src_h - 1);
        let src_row = sy * src_w;
        let dst_row = dy * dst_w;
        for dx in 0..dst_w {
            let sx = (origin_x + dx / z).min(src_w - 1);
            dst[dst_row + dx] = src[src_row + sx];
        }
    }

    true
}

/// Top-level system accessibility state bundling the semantic tree, color filter,
/// screen-reader toggle, and magnifier preferences.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct A11yEngine {
    pub tree: A11yTree,
    pub color_filter: ColorFilterMode,
    pub screen_reader_enabled: bool,
    pub magnifier_enabled: bool,
    pub magnifier_zoom: u8,
}

#[allow(dead_code)]
impl A11yEngine {
    pub const fn new() -> Self {
        Self {
            tree: A11yTree::new(),
            color_filter: ColorFilterMode::None,
            screen_reader_enabled: false,
            magnifier_enabled: false,
            magnifier_zoom: 2,
        }
    }

    pub fn set_color_filter(&mut self, mode: ColorFilterMode) {
        self.color_filter = mode;
    }

    pub fn set_magnifier(&mut self, enabled: bool, zoom: u8) {
        self.magnifier_enabled = enabled;
        self.magnifier_zoom = zoom.clamp(1, 8);
    }

    pub fn set_screen_reader(&mut self, enabled: bool) {
        self.screen_reader_enabled = enabled;
    }

    /// Applies the active color filter to a framebuffer slice if enabled.
    pub fn post_process_frame(&self, pixels: &mut [u32]) {
        apply_color_filter(pixels, self.color_filter);
    }
}

impl Default for A11yEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn unpack_rgb(px: u32) -> (i32, i32, i32) {
    (
        ((px >> 16) & 0xFF) as i32,
        ((px >> 8) & 0xFF) as i32,
        (px & 0xFF) as i32,
    )
}

#[inline]
fn luma_q10(px: u32) -> i32 {
    let (r, g, b) = unpack_rgb(px);
    (218 * r + 732 * g + 74 * b + Q10_HALF) >> 10
}

#[inline]
fn rgb_manhattan(a: u32, b: u32) -> i32 {
    let (ar, ag, ab) = unpack_rgb(a);
    let (br, bg, bb) = unpack_rgb(b);
    (ar - br).abs() + (ag - bg).abs() + (ab - bb).abs()
}

/// Comprehensive self-test verifying:
/// 1. Accessibility tree Tab/Shift-Tab focus traversal, hit-testing, and spoken announcements.
/// 2. High-contrast, grayscale, invert, and all 3 LMS Daltonization matrices (neutral gray
///    invariance + crisp red/green & blue/green hue/luminance channel separation).
/// 3. 2x and 3x pure-integer screen magnifier pixel scaling and edge clamping.
#[allow(dead_code)]
pub fn a11y_selftest() -> bool {
    // 1. Semantic Accessibility Tree: focus traversal, hit-test, and spoken cues.
    let mut tree = A11yTree::new();
    let win_id = tree.push_node(A11yRole::Window, "Settings", "", 0, 0, 800, 600, true);
    let _hdr_id = tree.push_node(A11yRole::Heading, "Network", "", 20, 20, 200, 24, true);
    let wifi_id = tree.push_node(A11yRole::Button, "Wi-Fi", "On", 20, 60, 140, 32, true);
    let dis_id = tree.push_node(A11yRole::Button, "Airplane", "Off", 20, 100, 140, 32, false);
    let vol_id = tree.push_node(A11yRole::Slider, "Volume", "75%", 20, 140, 180, 24, true);
    let tog_id = tree.push_node(A11yRole::Toggle, "Dark Mode", "On", 20, 180, 140, 28, true);

    // Tab traversal must skip non-interactive Window/Heading and disabled Airplane button.
    let f1 = match tree.focus_next() {
        Some(n) => n.id,
        None => return false,
    };
    if f1 != wifi_id {
        return false;
    }
    if tree.announce_focused().as_deref() != Some("Button: Wi-Fi, On") {
        return false;
    }

    let f2 = match tree.focus_next() {
        Some(n) => n.id,
        None => return false,
    };
    if f2 != vol_id || tree.announce_focused().as_deref() != Some("Slider: Volume, 75%") {
        return false;
    }

    let f3 = match tree.focus_next() {
        Some(n) => n.id,
        None => return false,
    };
    if f3 != tog_id || tree.announce_focused().as_deref() != Some("Toggle: Dark Mode, On") {
        return false;
    }

    // Wrap forward back to Wi-Fi, then Shift-Tab back to Dark Mode.
    if tree.focus_next().map(|n| n.id) != Some(wifi_id) {
        return false;
    }
    if tree.focus_prev().map(|n| n.id) != Some(tog_id) {
        return false;
    }

    // Disabled node announcement includes ", Disabled" and refuses focus.
    if tree.set_focus(dis_id) {
        return false;
    }
    if tree.announce_node(dis_id).as_deref() != Some("Button: Airplane, Off, Disabled") {
        return false;
    }

    // Hit-test finds nested Wi-Fi button over enclosing Settings window, and window on empty area.
    if tree.hit_test(50, 75).map(|n| n.id) != Some(wifi_id) {
        return false;
    }
    if tree.hit_test(700, 500).map(|n| n.id) != Some(win_id) {
        return false;
    }
    if tree.hit_test(900, 700).is_some() {
        return false;
    }

    // 2. Color-filter & Daltonization verification.
    // Every Daltonization matrix row must sum to Q10_ONE (1024) for exact gray invariance.
    for mode in [
        ColorFilterMode::Protanopia,
        ColorFilterMode::Deuteranopia,
        ColorFilterMode::Tritanopia,
    ] {
        let mat = match mode.dalton_matrix_q10() {
            Some(m) => m,
            None => return false,
        };
        for row in mat {
            if row[0] + row[1] + row[2] != Q10_ONE {
                return false;
            }
        }
    }

    // High-contrast boosts separation between mid-dark and mid-light UI tones while keeping alpha.
    let mut hc = [0xFF50_5050u32, 0xFFB0_B0B0u32];
    apply_color_filter(&mut hc, ColorFilterMode::HighContrast);
    if (hc[0] & 0xFF00_0000) != 0xFF00_0000 || (hc[1] & 0xFF00_0000) != 0xFF00_0000 {
        return false;
    }
    if luma_q10(hc[1]) - luma_q10(hc[0]) <= 0xB0 - 0x50 {
        return false;
    }

    // Grayscale converts pure red into neutral gray with R == G == B.
    let mut gs = [0xFFDC_2828u32];
    apply_color_filter(&mut gs, ColorFilterMode::Grayscale);
    let (gr, gg, gb) = unpack_rgb(gs[0]);
    if gr != gg || gg != gb || gr == 0 {
        return false;
    }

    // Invert complements RGB channels exactly.
    let mut inv = [0xFF10_80F0u32];
    apply_color_filter(&mut inv, ColorFilterMode::Invert);
    if inv[0] != 0xFFEF_7F0Fu32 {
        return false;
    }

    // Protanopia & Deuteranopia Daltonization:
    // Feed red swatch, green swatch, and neutral gray; verify neutral gray is preserved
    // and red vs green gain strong separation in the blue hue channel (which R-G dichromats see!).
    let red_swatch: u32 = 0xFFDC_2828; // (220, 40, 40)
    let green_swatch: u32 = 0xFF28_C828; // (40, 200, 40)
    let blue_swatch: u32 = 0xFF28_3CDC; // (40, 60, 220)
    let gray_swatch: u32 = 0xFF80_8080; // (128, 128, 128)

    for rg_mode in [ColorFilterMode::Protanopia, ColorFilterMode::Deuteranopia] {
        let mut buf = [red_swatch, green_swatch, gray_swatch];
        apply_color_filter(&mut buf, rg_mode);
        if buf[2] != gray_swatch {
            return false;
        }
        let (_, _, red_b) = unpack_rgb(buf[0]);
        let (_, _, grn_b) = unpack_rgb(buf[1]);
        // Originally both red & green had identical blue = 40; Daltonization shifts them apart.
        if (red_b - grn_b).abs() < 80 {
            return false;
        }
        if rgb_manhattan(buf[0], buf[1]) < 200 {
            return false;
        }
    }

    // Tritanopia Daltonization:
    // Preserves neutral gray and strongly separates both red-vs-green and blue-vs-green
    // into distinct red/green luminance and hue channels.
    let mut tritan_buf = [red_swatch, green_swatch, blue_swatch, gray_swatch];
    apply_color_filter(&mut tritan_buf, ColorFilterMode::Tritanopia);
    if tritan_buf[3] != gray_swatch {
        return false;
    }
    let (tr_r, tr_g, _) = unpack_rgb(tritan_buf[0]);
    let (tg_r, tg_g, _) = unpack_rgb(tritan_buf[1]);
    let (tb_r, tb_g, _) = unpack_rgb(tritan_buf[2]);
    // Red vs Green and Blue vs Green are sharply separated in R and G channels.
    if (tr_r - tg_r).abs() < 150 || (tr_g - tg_g).abs() < 150 {
        return false;
    }
    if (tb_r - tg_r).abs() < 100 || (tb_g - tg_g).abs() < 150 {
        return false;
    }

    // 3. Pure-integer 2x and 3x Screen Magnifier verification.
    let mut src = [0u32; 64]; // 8x8 source grid with unique per-coordinate pixel tags
    for y in 0..8 {
        for x in 0..8 {
            src[y * 8 + x] = 0xFF00_0000 | ((y as u32) << 8) | (x as u32);
        }
    }

    // 2x magnification into 8x8 destination centered at (4, 4) -> covers src [2..6, 2..6].
    let mut dst2 = [0u32; 64];
    if !magnify_region(&src, 8, 8, 4, 4, 2, &mut dst2, 8, 8) {
        return false;
    }
    for dy in 0..8 {
        for dx in 0..8 {
            let expected = src[(2 + dy / 2) * 8 + (2 + dx / 2)];
            if dst2[dy * 8 + dx] != expected {
                return false;
            }
        }
    }

    // 3x magnification into 9x9 destination centered at (4, 4) -> covers src [3..6, 3..6].
    let mut dst3 = [0u32; 81];
    if !magnify_region(&src, 8, 8, 4, 4, 3, &mut dst3, 9, 9) {
        return false;
    }
    for dy in 0..9 {
        for dx in 0..9 {
            let expected = src[(3 + dy / 3) * 8 + (3 + dx / 3)];
            if dst3[dy * 9 + dx] != expected {
                return false;
            }
        }
    }

    // Corner clamping at (0, 0) produces clean top-left 2x zoom without out-of-bounds panic.
    let mut dst_corner = [0u32; 16]; // 4x4 -> src [0..2, 0..2]
    if !magnify_region(&src, 8, 8, 0, 0, 2, &mut dst_corner, 4, 4) {
        return false;
    }
    if dst_corner[0] != src[0]
        || dst_corner[1] != src[0]
        || dst_corner[2] != src[1]
        || dst_corner[8] != src[8]
    {
        return false;
    }

    // Invalid empty dimensions are rejected safely.
    if magnify_region(&src, 0, 8, 0, 0, 2, &mut dst2, 8, 8) {
        return false;
    }

    true
}
