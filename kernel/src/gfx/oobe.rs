//! Apple macOS Sequoia-Inspired First-Boot Setup Assistant (OOBE) Wizard (`oobe`).
//!
//! Provides a pure-integer `#![no_std]` 6-step onboarding state machine (`Welcome -> Language ->
//! Network -> Account -> Privacy -> Complete`), frosted-glass wizard rendering onto any linear
//! [`Framebuffer`], and safe `/disk/oobe.cfg` persistence that degrades to a clean no-op when
//! running diskless or in read-only Kiosk mode.

use alloc::format;
use alloc::string::String;
use alloc::vec;

use crate::boot_info::FramebufferInfo;
use crate::fs;
use crate::gfx::color::{self, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::font;

#[allow(dead_code)]
const OOBE_CFG_PATH: &str = "/disk/oobe.cfg";

/// Ordered 6-step commercial Setup Assistant state machine.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OobeStep {
    Welcome = 0,
    Language = 1,
    Network = 2,
    Account = 3,
    Privacy = 4,
    Complete = 5,
}

impl OobeStep {
    #[allow(dead_code)]
    pub const ALL: [OobeStep; 6] = [
        Self::Welcome,
        Self::Language,
        Self::Network,
        Self::Account,
        Self::Privacy,
        Self::Complete,
    ];

    #[allow(dead_code)]
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    #[allow(dead_code)]
    #[inline]
    pub const fn next(self) -> Self {
        match self {
            Self::Welcome => Self::Language,
            Self::Language => Self::Network,
            Self::Network => Self::Account,
            Self::Account => Self::Privacy,
            Self::Privacy => Self::Complete,
            Self::Complete => Self::Complete,
        }
    }

    #[allow(dead_code)]
    #[inline]
    pub const fn prev(self) -> Self {
        match self {
            Self::Welcome => Self::Welcome,
            Self::Language => Self::Welcome,
            Self::Network => Self::Language,
            Self::Account => Self::Network,
            Self::Privacy => Self::Account,
            Self::Complete => Self::Privacy,
        }
    }

    #[allow(dead_code)]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome to WMOS",
            Self::Language => "Language & Region",
            Self::Network => "Network Setup",
            Self::Account => "Create Your Account",
            Self::Privacy => "Privacy & Security",
            Self::Complete => "Setup Complete",
        }
    }

    #[allow(dead_code)]
    pub const fn subtitle(self) -> &'static str {
        match self {
            Self::Welcome => "Apple-Unified Commercial OS GA 1.0",
            Self::Language => "Choose your primary system locale",
            Self::Network => "Configure wired Ethernet or offline mode",
            Self::Account => "Set local user profile and hostname",
            Self::Privacy => "Disk encryption and diagnostics options",
            Self::Complete => "Your WMOS workstation is ready",
        }
    }
}

/// Configuration captured by the first-boot OOBE wizard and persisted to `/disk/oobe.cfg`.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OobeConfig {
    pub locale: String,
    pub hostname: String,
    pub username: String,
    pub telemetry_opt_in: bool,
    pub fde_enabled: bool,
    pub completed: bool,
}

impl Default for OobeConfig {
    fn default() -> Self {
        Self {
            locale: String::from("en_US.UTF-8"),
            hostname: String::from("wmos-mac"),
            username: String::from("wmos"),
            telemetry_opt_in: false,
            fde_enabled: true,
            completed: false,
        }
    }
}

impl OobeConfig {
    /// Serializes this configuration into a deterministic `key=value` text payload.
    #[allow(dead_code)]
    pub fn to_cfg_text(&self) -> String {
        format!(
            "locale={}\nhostname={}\nusername={}\ntelemetry_opt_in={}\nfde_enabled={}\ncompleted={}\n",
            self.locale,
            self.hostname,
            self.username,
            self.telemetry_opt_in,
            self.fde_enabled,
            self.completed
        )
    }

    /// Parses a `key=value` configuration file loaded from `/disk/oobe.cfg`.
    #[allow(dead_code)]
    pub fn from_cfg_text(text: &str) -> Self {
        let mut cfg = Self::default();
        for raw_line in text.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let key = k.trim();
            let val = v.trim();
            match key {
                "locale" if !val.is_empty() => cfg.locale = sanitize_field(val),
                "hostname" if !val.is_empty() => cfg.hostname = sanitize_field(val),
                "username" if !val.is_empty() => cfg.username = sanitize_field(val),
                "telemetry_opt_in" => cfg.telemetry_opt_in = parse_bool(val),
                "fde_enabled" => cfg.fde_enabled = parse_bool(val),
                "completed" => cfg.completed = parse_bool(val),
                _ => {}
            }
        }
        cfg
    }
}

#[allow(dead_code)]
fn sanitize_field(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if !ch.is_control() && out.len() < 64 {
            out.push(ch);
        }
    }
    out
}

#[allow(dead_code)]
fn parse_bool(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Interactive state and renderer for the graphical first-boot OOBE Setup Assistant.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct OobeState {
    step: OobeStep,
    config: OobeConfig,
}

impl Default for OobeState {
    fn default() -> Self {
        Self::new()
    }
}

impl OobeState {
    /// Creates a fresh OOBE wizard starting at [`OobeStep::Welcome`].
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            step: OobeStep::Welcome,
            config: OobeConfig::default(),
        }
    }

    /// Returns the currently active wizard step.
    #[allow(dead_code)]
    #[inline]
    pub fn step(&self) -> OobeStep {
        self.step
    }

    /// Returns an immutable reference to the accumulated OOBE configuration.
    #[allow(dead_code)]
    #[inline]
    pub fn config(&self) -> &OobeConfig {
        &self.config
    }

    /// Advances the wizard by one step, clamping at [`OobeStep::Complete`].
    #[allow(dead_code)]
    pub fn next_step(&mut self) -> OobeStep {
        self.step = self.step.next();
        self.step
    }

    /// Moves the wizard back by one step, clamping at [`OobeStep::Welcome`].
    #[allow(dead_code)]
    pub fn prev_step(&mut self) -> OobeStep {
        self.step = self.step.prev();
        self.step
    }

    /// Updates the selected system locale (e.g. `"en_US.UTF-8"` or `"zh_CN.UTF-8"`).
    #[allow(dead_code)]
    pub fn set_locale(&mut self, locale: &str) {
        let clean = sanitize_field(locale);
        if !clean.is_empty() {
            self.config.locale = clean;
        }
    }

    /// Updates the local user account name and machine hostname.
    #[allow(dead_code)]
    pub fn set_account(&mut self, username: &str, hostname: &str) {
        let clean_user = sanitize_field(username);
        if !clean_user.is_empty() {
            self.config.username = clean_user;
        }
        let clean_host = sanitize_field(hostname);
        if !clean_host.is_empty() {
            self.config.hostname = clean_host;
        }
    }

    /// Updates diagnostic telemetry opt-in and full-disk encryption (FDE) preferences.
    #[allow(dead_code)]
    pub fn set_privacy(&mut self, telemetry_opt_in: bool, fde_enabled: bool) {
        self.config.telemetry_opt_in = telemetry_opt_in;
        self.config.fde_enabled = fde_enabled;
    }

    /// Marks OOBE as completed and persists `/disk/oobe.cfg` plus system preferences
    /// (`locale`, `hostname`, `oobe_done=true`) when `/disk/` is mounted and writable.
    ///
    /// Safe no-op on diskless RAMFS sessions or read-only Kiosk mounts.
    #[allow(dead_code)]
    pub fn complete(&mut self) -> Result<(), &'static str> {
        self.step = OobeStep::Complete;
        self.config.completed = true;
        if fs::is_disk_mounted() && !fs::is_disk_readonly() {
            let payload = self.config.to_cfg_text();
            fs::write(OOBE_CFG_PATH, payload.as_bytes())?;
            if !self.config.locale.is_empty() {
                let _ = crate::prefs::set_field("locale", &self.config.locale);
            }
            if !self.config.hostname.is_empty() {
                let _ = crate::prefs::set_field("hostname", &self.config.hostname);
            }
            let _ = crate::prefs::set_field("oobe_done", "true");
        }
        Ok(())
    }

    /// Returns `true` if `/disk/oobe.cfg` exists on a mounted disk (with `completed=true`)
    /// or `crate::prefs::get().oobe_done` is `true`.
    #[allow(dead_code)]
    pub fn is_completed_on_disk() -> bool {
        if crate::prefs::get().oobe_done {
            return true;
        }
        if !fs::is_disk_mounted() {
            return false;
        }
        let Some(text) = fs::read_to_string(OOBE_CFG_PATH) else {
            return false;
        };
        OobeConfig::from_cfg_text(&text).completed
    }

    /// Renders the centered macOS Sequoia Setup Assistant frosted-glass wizard card
    /// with 6 progress dots, step title, option pills, and Back/Continue buttons in pure integer math.
    #[allow(dead_code)]
    pub fn render(&self, fb: &mut Framebuffer, palette: &ThemePalette) {
        let sw = fb.width();
        let sh = fb.height();
        if sw < 64 || sh < 64 {
            return;
        }

        // 1. Full-screen Sequoia atmospheric gradient backdrop + ambient orbs
        fb.fill_gradient_v(0, 0, sw, sh, palette.desktop_top, palette.desktop_bottom);
        let orb_r = (sw.min(sh) / 3).max(24) as isize;
        fb.draw_circle_aa_alpha(
            ((sw * 3) / 4) as isize * 2,
            (sh / 4) as isize * 2,
            orb_r * 2,
            palette.accent,
            34,
        );
        fb.draw_circle_aa_alpha(
            (sw / 4) as isize * 2,
            ((sh * 3) / 4) as isize * 2,
            (orb_r * 3 / 4) * 2,
            palette.accent_bright,
            26,
        );

        // 2. Responsive centered wizard card geometry
        let card_w = (sw * 72 / 100)
            .max(260usize.min(sw.saturating_sub(12)))
            .min(580usize.min(sw.saturating_sub(16)));
        let card_h = (sh * 80 / 100)
            .max(172usize.min(sh.saturating_sub(8)))
            .min(420usize.min(sh.saturating_sub(16)));
        let card_x = sw.saturating_sub(card_w) / 2;
        let card_y = sh.saturating_sub(card_h) / 2;
        let compact = card_h < 240 || card_w < 360;
        let radius = if compact { 12usize } else { 18usize };
        let pad = if compact { 14usize } else { 32usize };
        let inner_x = card_x + pad;
        let inner_w = card_w.saturating_sub(pad * 2);

        let is_light = palette.win_bg.r > 180;
        let glass_alpha = if is_light { 222 } else { 208 };
        let rim_color = if is_light {
            palette.win_border
        } else {
            color::WHITE
        };
        let rim_alpha = if is_light { 196 } else { 58 };

        // 3. Soft drop shadow + real frosted-glass blurred panel
        fb.draw_soft_shadow(
            card_x,
            card_y,
            card_w,
            card_h,
            radius,
            if compact { 8 } else { 14 },
            if compact { 4 } else { 8 },
            112,
        );
        fb.draw_glass_panel(
            card_x,
            card_y,
            card_w,
            card_h,
            radius,
            palette.win_bg,
            glass_alpha,
            rim_color,
            rim_alpha,
            true,
        );

        // 4. Six step progress indicator dots centered along top header
        let total_steps = OobeStep::ALL.len();
        let active_idx = self.step.index();
        let dot_spacing = if compact { 14usize } else { 20usize };
        let dots_span = dot_spacing * (total_steps - 1);
        let dots_x0 = card_x + card_w.saturating_sub(dots_span) / 2;
        let dots_y = card_y + if compact { 14 } else { 28 };
        for i in 0..total_steps {
            let cx = (dots_x0 + i * dot_spacing) as isize;
            let cy = dots_y as isize;
            let (col, r2) = if i == active_idx {
                (palette.accent, if compact { 8isize } else { 10isize })
            } else if i < active_idx {
                (palette.accent_bright, if compact { 6isize } else { 7isize })
            } else {
                (palette.win_border, if compact { 5isize } else { 6isize })
            };
            fb.draw_circle_aa(cx * 2, cy * 2, r2, col);
        }

        // 5. Step Title & Subtitle
        let title_y = card_y + if compact { 26 } else { 52 };
        let title = self.step.title();
        if !compact && card_w >= 460 && font::text_width(title) * 2 <= inner_w {
            let scaled_w = font::text_width(title) * 2;
            let tx = card_x + card_w.saturating_sub(scaled_w) / 2;
            fb.draw_str_scaled(tx, title_y, title, palette.text_primary, None, 2);
        } else {
            fb.draw_str_centered(inner_x, title_y, inner_w, title, palette.text_primary, None);
        }

        let sub_y = title_y + if compact { 14 } else { 26 };
        fb.draw_str_centered(
            inner_x,
            sub_y,
            inner_w,
            self.step.subtitle(),
            palette.text_muted,
            None,
        );

        // 6. Step-specific interactive option pills
        let pills_y = sub_y + if compact { 16 } else { 28 };
        let pill_h = if compact { 26usize } else { 42usize };
        let pill_gap = if compact { 8usize } else { 12usize };
        let pill_r = if compact { 8usize } else { 11usize };

        let (pill1_label, pill1_selected, pill2_label, pill2_selected) = match self.step {
            OobeStep::Welcome => (
                String::from("Hello  |  WMOS Commercial GA 1.0"),
                true,
                String::from("Guided First-Boot Assistant"),
                false,
            ),
            OobeStep::Language => {
                let is_zh = self.config.locale.to_ascii_lowercase().starts_with("zh");
                (
                    String::from("English (en_US.UTF-8)"),
                    !is_zh,
                    String::from("Chinese (zh_CN.UTF-8)"),
                    is_zh,
                )
            }
            OobeStep::Network => (
                String::from("Ethernet Auto DHCP (Recommended)"),
                true,
                String::from("Continue Offline / Configure Later"),
                false,
            ),
            OobeStep::Account => (
                format!("User: {}", self.config.username),
                true,
                format!("Host: {}", self.config.hostname),
                false,
            ),
            OobeStep::Privacy => (
                format!(
                    "Disk Encryption (FDE): {}",
                    if self.config.fde_enabled { "ON" } else { "OFF" }
                ),
                self.config.fde_enabled,
                format!(
                    "Diagnostics Telemetry: {}",
                    if self.config.telemetry_opt_in {
                        "ON"
                    } else {
                        "OFF"
                    }
                ),
                self.config.telemetry_opt_in,
            ),
            OobeStep::Complete => (
                format!(
                    "{}@{} [{}]",
                    self.config.username, self.config.hostname, self.config.locale
                ),
                true,
                if self.config.completed {
                    String::from("Configuration Saved — Ready")
                } else {
                    String::from("Click Finish to Enter Desktop")
                },
                self.config.completed,
            ),
        };

        draw_option_pill(
            fb,
            inner_x,
            pills_y,
            inner_w,
            pill_h,
            pill_r,
            &pill1_label,
            pill1_selected,
            palette,
        );
        draw_option_pill(
            fb,
            inner_x,
            pills_y + pill_h + pill_gap,
            inner_w,
            pill_h,
            pill_r,
            &pill2_label,
            pill2_selected,
            palette,
        );

        // 7. Footer divider & Back / Continue buttons
        let btn_h = if compact { 24usize } else { 32usize };
        let btn_pad_bottom = if compact { 8usize } else { 18usize };
        let btn_y = card_y + card_h.saturating_sub(btn_h + btn_pad_bottom);
        let div_y = btn_y.saturating_sub(if compact { 6 } else { 12 });
        fb.fill_rect_alpha(
            inner_x,
            div_y,
            inner_w,
            1,
            palette.win_border,
            if is_light { 160 } else { 96 },
        );

        let btn_w = if compact {
            86usize.min(inner_w / 2 - 4)
        } else {
            116usize.min(inner_w / 2 - 8)
        };
        let btn_r = btn_h / 2;

        // Back button (left side; muted on Welcome step)
        let back_enabled = self.step != OobeStep::Welcome;
        let back_bg = if back_enabled {
            palette.surface_alt
        } else {
            palette.win_bg
        };
        let back_fg = if back_enabled {
            palette.text_primary
        } else {
            palette.text_muted
        };
        fb.fill_rounded_rect_alpha(
            inner_x,
            btn_y,
            btn_w,
            btn_h,
            btn_r,
            back_bg,
            if back_enabled { 230 } else { 120 },
        );
        fb.draw_rounded_rect_outline_alpha(
            inner_x,
            btn_y,
            btn_w,
            btn_h,
            btn_r,
            palette.win_border,
            if back_enabled { 180 } else { 90 },
        );
        fb.draw_str_centered(
            inner_x,
            btn_y + btn_h.saturating_sub(8) / 2,
            btn_w,
            "Back",
            back_fg,
            None,
        );

        // Primary Next / Finish button (right side, macOS accent pill)
        let next_x = inner_x + inner_w.saturating_sub(btn_w);
        let next_label = if self.step == OobeStep::Complete {
            "Finish"
        } else {
            "Continue"
        };
        fb.fill_rounded_gradient_v(
            next_x,
            btn_y,
            btn_w,
            btn_h,
            btn_r,
            palette.accent_bright,
            palette.accent,
        );
        fb.draw_rounded_rect_outline_alpha(next_x, btn_y, btn_w, btn_h, btn_r, color::WHITE, 64);
        fb.draw_str_centered(
            next_x,
            btn_y + btn_h.saturating_sub(8) / 2,
            btn_w,
            next_label,
            color::WHITE,
            None,
        );
    }
}

#[allow(dead_code, clippy::too_many_arguments)]
fn draw_option_pill(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    label: &str,
    selected: bool,
    palette: &ThemePalette,
) {
    if w < 24 || h < 14 {
        return;
    }
    let fill = if selected {
        palette.accent.blend(palette.surface_alt, 56)
    } else {
        palette.surface_alt
    };
    let border = if selected {
        palette.accent_bright
    } else {
        palette.win_border
    };
    let border_alpha = if selected { 220 } else { 140 };

    fb.fill_rounded_rect_alpha(x, y, w, h, radius, fill, 224);
    fb.draw_rounded_rect_outline_alpha(x, y, w, h, radius, border, border_alpha);

    // Selection indicator dot on left edge of pill
    let dot_cx = (x + 14) as isize;
    let dot_cy = (y + h / 2) as isize;
    let dot_col = if selected {
        palette.accent_bright
    } else {
        palette.win_border
    };
    fb.draw_circle_aa(dot_cx * 2, dot_cy * 2, 7, dot_col);
    if selected {
        fb.draw_circle_aa(dot_cx * 2, dot_cy * 2, 3, color::WHITE);
    }

    let text_x = x + 26;
    let text_w = w.saturating_sub(34);
    let text_y = y + h.saturating_sub(8) / 2;
    let fg = if selected {
        palette.text_primary
    } else {
        palette.text_muted
    };
    fb.draw_str_clipped(text_x, text_y, text_w, label, fg, None);
}

/// Self-test verifying the 6-step OOBE state machine, Back navigation, final [`OobeConfig`],
/// config serialization round-trip, and 320x200 in-memory framebuffer rendering.
#[allow(dead_code)]
pub fn oobe_selftest() -> bool {
    let mut oobe = OobeState::new();
    if oobe.step() != OobeStep::Welcome || oobe.config().completed {
        return false;
    }
    // Back clamp at Welcome
    if oobe.prev_step() != OobeStep::Welcome {
        return false;
    }

    // Step 1 -> Language
    if oobe.next_step() != OobeStep::Language {
        return false;
    }
    oobe.set_locale("zh_CN.UTF-8");

    // Step 2 -> Network, then verify Back navigation to Language and forward again
    if oobe.next_step() != OobeStep::Network {
        return false;
    }
    if oobe.prev_step() != OobeStep::Language {
        return false;
    }
    if oobe.next_step() != OobeStep::Network {
        return false;
    }

    // Step 3 -> Account
    if oobe.next_step() != OobeStep::Account {
        return false;
    }
    oobe.set_account("alice", "wmos-workstation");

    // Step 4 -> Privacy
    if oobe.next_step() != OobeStep::Privacy {
        return false;
    }
    oobe.set_privacy(true, true);
    oobe.set_privacy(false, true);

    // Step 5 -> Complete (and forward clamp)
    if oobe.next_step() != OobeStep::Complete {
        return false;
    }
    if oobe.next_step() != OobeStep::Complete {
        return false;
    }

    // Snapshot /disk/oobe.cfg and prefs if writable so selftest never leaves stale artifacts on disk
    let writable_disk = fs::is_disk_mounted() && !fs::is_disk_readonly();
    let prev_disk_cfg = if writable_disk {
        fs::read(OOBE_CFG_PATH)
    } else {
        None
    };
    let prev_prefs = if writable_disk {
        Some((crate::prefs::get(), fs::read(crate::prefs::PREFS_PATH)))
    } else {
        None
    };

    if oobe.complete().is_err() {
        return false;
    }

    let disk_check_ok = if writable_disk {
        let p = crate::prefs::get();
        OobeState::is_completed_on_disk()
            && p.oobe_done
            && p.locale == "zh-CN"
            && p.hostname == "wmos-workstation"
    } else {
        true
    };

    if writable_disk {
        if let Some(orig) = prev_disk_cfg {
            let _ = fs::write(OOBE_CFG_PATH, &orig);
        } else {
            let _ = fs::remove(OOBE_CFG_PATH);
        }
        if let Some((orig_prefs, orig_prefs_file)) = prev_prefs {
            let _ = crate::prefs::set_field("locale", &orig_prefs.locale);
            let _ = crate::prefs::set_field("hostname", &orig_prefs.hostname);
            let _ = crate::prefs::set_field(
                "oobe_done",
                if orig_prefs.oobe_done { "true" } else { "false" },
            );
            if let Some(orig_bytes) = orig_prefs_file {
                let _ = fs::write(crate::prefs::PREFS_PATH, &orig_bytes);
            } else {
                let _ = fs::remove(crate::prefs::PREFS_PATH);
            }
        }
    }

    if !disk_check_ok {
        return false;
    }

    // Verify final OobeConfig fields and text serialization round-trip
    let cfg = oobe.config();
    if cfg.locale != "zh_CN.UTF-8"
        || cfg.username != "alice"
        || cfg.hostname != "wmos-workstation"
        || cfg.telemetry_opt_in
        || !cfg.fde_enabled
        || !cfg.completed
    {
        return false;
    }
    if OobeConfig::from_cfg_text(&cfg.to_cfg_text()) != *cfg {
        return false;
    }

    // Render onto a 320x200 in-memory test Framebuffer and verify non-zero rendered pixels
    let w = 320usize;
    let h = 200usize;
    let mut vram = vec![0u32; w * h];
    let info = FramebufferInfo {
        addr: vram.as_mut_ptr().cast::<u8>(),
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
    let palette = Theme::Dark.palette();

    let welcome_view = OobeState::new();
    welcome_view.render(&mut fb, &palette);
    fb.present_all();
    let welcome_sample = fb.get_pixel_raw(w / 2, h / 2);

    oobe.render(&mut fb, &palette);
    fb.present_all();
    let mut non_zero_fb = 0usize;
    for y in (0..h).step_by(4) {
        for x in (0..w).step_by(4) {
            if fb.get_pixel_raw(x, y) != 0 {
                non_zero_fb += 1;
            }
        }
    }
    let complete_center = fb.get_pixel_raw(w / 2, h / 2);
    drop(fb);

    let non_zero_vram = vram.iter().filter(|&&px| px != 0).count();
    non_zero_fb > 0 && non_zero_vram > (w * h) / 2 && (welcome_sample != 0 || complete_center != 0)
}
