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
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{i18n, icons, ttf};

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
        self.title_localized(false)
    }

    #[allow(dead_code)]
    pub const fn title_localized(self, zh: bool) -> &'static str {
        if zh {
            match self {
                Self::Welcome => "欢迎使用 WMOS",
                Self::Language => "语言与地区",
                Self::Network => "网络设置",
                Self::Account => "创建本地账户",
                Self::Privacy => "隐私与安全",
                Self::Complete => "设置已完成",
            }
        } else {
            match self {
                Self::Welcome => "Welcome to WMOS",
                Self::Language => "Language & Region",
                Self::Network => "Network Setup",
                Self::Account => "Create Your Account",
                Self::Privacy => "Privacy & Security",
                Self::Complete => "Setup Complete",
            }
        }
    }

    #[allow(dead_code)]
    pub const fn subtitle(self) -> &'static str {
        self.subtitle_localized(false)
    }

    #[allow(dead_code)]
    pub const fn subtitle_localized(self, zh: bool) -> &'static str {
        if zh {
            match self {
                Self::Welcome => "Apple 风格统一商业操作系统 GA 1.0",
                Self::Language => "选择您的首选系统语言与区域",
                Self::Network => "配置有线以太网或离线使用模式",
                Self::Account => "设置本机用户名与设备主机名",
                Self::Privacy => "管理全盘加密与诊断遥测选项",
                Self::Complete => "您的 WMOS 工作站已准备就绪",
            }
        } else {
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
    locale_explicit: bool,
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
            locale_explicit: false,
        }
    }

    /// Returns whether the Setup Assistant should render Simplified Chinese (`zh-CN`).
    #[allow(dead_code)]
    #[inline]
    pub fn is_zh(&self) -> bool {
        let cfg_zh = self.config.locale.to_ascii_lowercase().starts_with("zh");
        if self.locale_explicit {
            cfg_zh
        } else {
            cfg_zh || i18n::is_zh()
        }
    }

    /// Returns the localized title for the active step based on `config.locale` / `i18n::is_zh()`.
    #[allow(dead_code)]
    #[inline]
    pub fn active_title(&self) -> &'static str {
        self.step.title_localized(self.is_zh())
    }

    /// Returns the localized subtitle for the active step based on `config.locale` / `i18n::is_zh()`.
    #[allow(dead_code)]
    #[inline]
    pub fn active_subtitle(&self) -> &'static str {
        self.step.subtitle_localized(self.is_zh())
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
            self.locale_explicit = true;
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

    /// Renders the centered macOS Sequoia Setup Assistant Liquid Glass wizard card
    /// with 6 progress dots, vector step emblem, TrueType headings, bilingual option cards,
    /// and Back/Continue buttons in pure integer math.
    #[allow(dead_code)]
    pub fn render(&self, fb: &mut Framebuffer, palette: &ThemePalette) {
        let sw = fb.width();
        let sh = fb.height();
        if sw < 64 || sh < 64 {
            return;
        }

        let zh = self.is_zh();
        let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
        let is_light = palette.win_bg.r > 180;

        // 1. Full-screen Sequoia atmospheric gradient backdrop + ambient orbs
        fb.fill_gradient_v(0, 0, sw, sh, palette.desktop_top, palette.desktop_bottom);
        let orb_r = (sw.min(sh) / 3).max(24) as isize;
        fb.draw_circle_aa_alpha(
            ((sw * 3) / 4) as isize * 2,
            (sh / 4) as isize * 2,
            orb_r * 2,
            palette.accent,
            if is_light { 26 } else { 36 },
        );
        fb.draw_circle_aa_alpha(
            (sw / 4) as isize * 2,
            ((sh * 3) / 4) as isize * 2,
            (orb_r * 3 / 4) * 2,
            palette.accent_bright,
            if is_light { 20 } else { 28 },
        );

        // 2. Responsive centered wizard card geometry
        let card_w = (sw * 72 / 100)
            .max(260usize.min(sw.saturating_sub(12)))
            .min(580usize.min(sw.saturating_sub(16)));
        let card_h = (sh * 80 / 100)
            .max(172usize.min(sh.saturating_sub(8)))
            .min(430usize.min(sh.saturating_sub(16)));
        let card_x = sw.saturating_sub(card_w) / 2;
        let card_y = sh.saturating_sub(card_h) / 2;
        let compact = card_h < 250 || card_w < 360;
        let radius = if compact { 12usize } else { 20usize };
        let pad = if compact { 14usize } else { 34usize };
        let inner_x = card_x + pad;
        let inner_w = card_w.saturating_sub(pad * 2);

        let glass_tint = if is_light {
            Color::rgb(248, 250, 254)
        } else {
            Color::rgb(22, 27, 40)
        };
        let glass_alpha = if is_light { 234 } else { 216 };
        let rim_color = if is_light {
            Color::rgb(202, 210, 224)
        } else {
            color::WHITE
        };
        let rim_alpha = if is_light { 190 } else { 66 };

        // 3. Elevated Liquid Glass shadow + frosted panel + top specular sheen
        fb.draw_soft_shadow(
            card_x,
            card_y,
            card_w,
            card_h,
            radius,
            if compact { 8 } else { 18 },
            if compact { 4 } else { 9 },
            if is_light { 84 } else { 132 },
        );
        fb.draw_glass_panel(
            card_x,
            card_y,
            card_w,
            card_h,
            radius,
            glass_tint,
            glass_alpha,
            rim_color,
            rim_alpha,
            true,
        );
        if is_light && card_w > radius * 2 {
            fb.fill_rect_alpha(
                card_x + radius,
                card_y + 1,
                card_w.saturating_sub(radius * 2),
                1,
                color::WHITE,
                215,
            );
        }

        // 4. Six step progress indicator dots centered along top header
        let total_steps = OobeStep::ALL.len();
        let active_idx = self.step.index();
        let dot_spacing = if compact { 14usize } else { 20usize };
        let dots_span = dot_spacing * (total_steps - 1);
        let dots_x0 = card_x + card_w.saturating_sub(dots_span) / 2;
        let dots_y = card_y + if compact { 12 } else { 24 };
        for i in 0..total_steps {
            let cx = (dots_x0 + i * dot_spacing) as isize;
            let cy = dots_y as isize;
            let (col, r2) = if i == active_idx {
                (palette.accent, if compact { 7isize } else { 10isize })
            } else if i < active_idx {
                (palette.accent_bright, if compact { 5isize } else { 7isize })
            } else {
                (
                    if is_light {
                        Color::rgb(198, 206, 220)
                    } else {
                        palette.win_border
                    },
                    if compact { 4isize } else { 6isize },
                )
            };
            fb.draw_circle_aa(cx * 2, cy * 2, r2, col);
        }

        // 5. Clean per-step vector emblem squircle badge above the step title
        let emblem_sz = if compact { 20usize } else { 44usize };
        let emblem_x = card_x + card_w.saturating_sub(emblem_sz) / 2;
        let emblem_y = card_y + if compact { 20 } else { 42 };
        draw_step_emblem(fb, emblem_x, emblem_y, emblem_sz, self.step, palette);

        // 6. Crisp TrueType Step Title (22px full / 15px compact) & Subtitle
        let title_px: u16 = if compact { 14 } else { 22 };
        let sub_px: u16 = if compact { 11 } else { 13 };
        let title_y = emblem_y + emblem_sz + if compact { 4 } else { 12 };
        let title = self.active_title();
        let title_fg = if is_light {
            Color::rgb(18, 22, 32)
        } else {
            palette.text_primary
        };
        draw_centered_ttf(fb, inner_x, title_y, inner_w, title, title_px, title_fg, has_ttf);

        let sub_y = title_y + if compact { 14 } else { 30 };
        let sub_fg = if is_light {
            Color::rgb(96, 106, 124)
        } else {
            palette.text_muted
        };
        draw_centered_ttf(
            fb,
            inner_x,
            sub_y,
            inner_w,
            self.active_subtitle(),
            sub_px,
            sub_fg,
            has_ttf,
        );

        // 7. Step-specific interactive option pills or clean non-selectable info cards
        let pills_y = sub_y + if compact { 14 } else { 28 };
        let pill_h = if compact { 24usize } else { 48usize };
        let pill_gap = if compact { 6usize } else { 12usize };
        let pill_r = if compact { 8usize } else { 12usize };

        let (pill1_label, pill1_style, pill2_label, pill2_style) = match self.step {
            OobeStep::Welcome => (
                String::from(if zh {
                    "你好 \u{00B7} WMOS 商业版 GA 1.0"
                } else {
                    "Hello \u{00B7} WMOS Commercial GA 1.0"
                }),
                PillStyle::Info,
                String::from(if zh {
                    "引导式首次启动设置助理"
                } else {
                    "Guided First-Boot Setup Assistant"
                }),
                PillStyle::Info,
            ),
            OobeStep::Language => (
                String::from(if zh {
                    "英语 \u{00B7} English (en_US.UTF-8)"
                } else {
                    "English (en_US.UTF-8)"
                }),
                PillStyle::Radio(!zh),
                String::from(if zh {
                    "简体中文 (zh_CN.UTF-8)"
                } else {
                    "Chinese (zh_CN.UTF-8)"
                }),
                PillStyle::Radio(zh),
            ),
            OobeStep::Network => (
                String::from(if zh {
                    "以太网自动 DHCP（推荐）"
                } else {
                    "Ethernet Auto DHCP (Recommended)"
                }),
                PillStyle::Radio(true),
                String::from(if zh {
                    "暂不联网 \u{00B7} 稍后配置"
                } else {
                    "Continue Offline \u{00B7} Configure Later"
                }),
                PillStyle::Radio(false),
            ),
            OobeStep::Account => (
                if zh {
                    format!("本地账户：{}", self.config.username)
                } else {
                    format!("User Account: {}", self.config.username)
                },
                PillStyle::Info,
                if zh {
                    format!("设备主机名：{}", self.config.hostname)
                } else {
                    format!("Device Hostname: {}", self.config.hostname)
                },
                PillStyle::Info,
            ),
            OobeStep::Privacy => (
                if zh {
                    format!(
                        "全盘加密 (FDE)：{}",
                        if self.config.fde_enabled { "已开启" } else { "已关闭" }
                    )
                } else {
                    format!(
                        "Disk Encryption (FDE): {}",
                        if self.config.fde_enabled { "Enabled" } else { "Off" }
                    )
                },
                PillStyle::Radio(self.config.fde_enabled),
                if zh {
                    format!(
                        "诊断遥测上报：{}",
                        if self.config.telemetry_opt_in {
                            "已开启"
                        } else {
                            "已关闭"
                        }
                    )
                } else {
                    format!(
                        "Diagnostics Telemetry: {}",
                        if self.config.telemetry_opt_in {
                            "Enabled"
                        } else {
                            "Off"
                        }
                    )
                },
                PillStyle::Radio(self.config.telemetry_opt_in),
            ),
            OobeStep::Complete => (
                format!(
                    "{}@{} \u{00B7} {}",
                    self.config.username, self.config.hostname, self.config.locale
                ),
                PillStyle::Info,
                if self.config.completed {
                    String::from(if zh {
                        "配置已保存 \u{00B7} 准备进入桌面"
                    } else {
                        "Configuration Saved \u{00B7} Ready"
                    })
                } else {
                    String::from(if zh {
                        "点击「完成」立即进入桌面"
                    } else {
                        "Click Finish to Enter Desktop"
                    })
                },
                PillStyle::Info,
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
            pill1_style,
            palette,
            is_light,
            compact,
            has_ttf,
        );
        draw_option_pill(
            fb,
            inner_x,
            pills_y + pill_h + pill_gap,
            inner_w,
            pill_h,
            pill_r,
            &pill2_label,
            pill2_style,
            palette,
            is_light,
            compact,
            has_ttf,
        );

        // 8. Footer divider & localized TrueType Back / Continue / Finish buttons
        let btn_h = if compact { 24usize } else { 34usize };
        let btn_pad_bottom = if compact { 8usize } else { 20usize };
        let btn_y = card_y + card_h.saturating_sub(btn_h + btn_pad_bottom);
        let div_y = btn_y.saturating_sub(if compact { 6 } else { 14 });
        fb.fill_rect_alpha(
            inner_x,
            div_y,
            inner_w,
            1,
            if is_light {
                Color::rgb(206, 214, 226)
            } else {
                color::WHITE
            },
            if is_light { 180 } else { 32 },
        );

        let btn_w = if compact {
            86usize.min(inner_w / 2 - 4)
        } else {
            122usize.min(inner_w / 2 - 8)
        };
        let btn_r = btn_h / 2;
        let btn_px: u16 = if compact { 11 } else { 13 };

        // Back button (left side; muted on Welcome step)
        let back_enabled = self.step != OobeStep::Welcome;
        let back_bg = if is_light {
            if back_enabled {
                color::WHITE
            } else {
                Color::rgb(236, 240, 246)
            }
        } else if back_enabled {
            Color::rgb(42, 48, 66)
        } else {
            Color::rgb(28, 32, 46)
        };
        let back_fg = if back_enabled {
            if is_light {
                Color::rgb(24, 28, 38)
            } else {
                color::WHITE
            }
        } else if is_light {
            Color::rgb(154, 164, 180)
        } else {
            palette.text_muted
        };
        if is_light && back_enabled {
            fb.draw_soft_shadow(inner_x, btn_y, btn_w, btn_h, btn_r, 4, 2, 26);
        }
        fb.fill_rounded_rect_alpha(
            inner_x,
            btn_y,
            btn_w,
            btn_h,
            btn_r,
            back_bg,
            if back_enabled { 242 } else { 150 },
        );
        fb.draw_rounded_rect_outline_alpha(
            inner_x,
            btn_y,
            btn_w,
            btn_h,
            btn_r,
            if is_light {
                Color::rgb(192, 200, 214)
            } else {
                color::WHITE
            },
            if back_enabled {
                if is_light { 196 } else { 52 }
            } else {
                if is_light { 110 } else { 24 }
            },
        );
        let back_label = if zh { "返回" } else { "Back" };
        draw_button_label(fb, inner_x, btn_y, btn_w, btn_h, back_label, btn_px, back_fg, has_ttf);

        // Primary Continue / Finish button (right side, Apple accent pill)
        let next_x = inner_x + inner_w.saturating_sub(btn_w);
        let next_label = if self.step == OobeStep::Complete {
            if zh { "完成" } else { "Finish" }
        } else if zh {
            "继续"
        } else {
            "Continue"
        };
        fb.draw_soft_shadow(next_x, btn_y, btn_w, btn_h, btn_r, 6, 2, 54);
        fb.fill_rounded_gradient_v(
            next_x,
            btn_y,
            btn_w,
            btn_h,
            btn_r,
            palette.accent_bright,
            palette.accent,
        );
        fb.draw_rounded_rect_outline_alpha(next_x, btn_y, btn_w, btn_h, btn_r, color::WHITE, 82);
        draw_button_label(fb, next_x, btn_y, btn_w, btn_h, next_label, btn_px, color::WHITE, has_ttf);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PillStyle {
    Info,
    Radio(bool),
}

#[allow(clippy::too_many_arguments)]
fn draw_centered_ttf(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    text: &str,
    px_size: u16,
    color: Color,
    has_ttf: bool,
) {
    let tw = ttf::text_width_px(text, px_size).min(w);
    let tx = x + w.saturating_sub(tw) / 2;
    let ty = if has_ttf { y } else { y + 1 };
    ttf::draw_str(fb, tx, ty, text, px_size, color, w);
}

#[allow(clippy::too_many_arguments)]
fn draw_button_label(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    text: &str,
    px_size: u16,
    color: Color,
    has_ttf: bool,
) {
    let tw = ttf::text_width_px(text, px_size).min(w.saturating_sub(6));
    let tx = x + w.saturating_sub(tw) / 2;
    let ty = y + if has_ttf {
        h.saturating_sub(px_size as usize) / 2
    } else {
        h.saturating_sub(8) / 2
    };
    ttf::draw_str(fb, tx, ty, text, px_size, color, w.saturating_sub(4));
}

/// Renders a crisp pure-integer squircle vector emblem tailored to each OOBE step.
fn draw_step_emblem(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    step: OobeStep,
    palette: &ThemePalette,
) {
    if size < 16 {
        return;
    }
    let r = (size * 24 / 100).max(4);
    let (top, bot) = match step {
        OobeStep::Welcome => (palette.accent_bright, palette.accent),
        OobeStep::Language => (Color::rgb(56, 189, 248), Color::rgb(14, 116, 224)),
        OobeStep::Network => (Color::rgb(45, 212, 191), Color::rgb(13, 148, 136)),
        OobeStep::Account => (Color::rgb(129, 140, 248), Color::rgb(79, 70, 229)),
        OobeStep::Privacy => (Color::rgb(168, 85, 247), Color::rgb(107, 33, 168)),
        OobeStep::Complete => (Color::rgb(52, 211, 153), Color::rgb(16, 163, 74)),
    };
    fb.fill_squircle_alpha(x, y + 2, size, size, r, Color::rgb(0, 0, 0), 52);
    fb.fill_squircle_gradient_v(x, y, size, size, r, top, bot);
    fb.draw_squircle_rim_aa(x, y, size, size, r, color::WHITE, 64);

    let cx = (x + size / 2) as i64;
    let cy = (y + size / 2) as i64;
    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size) as isize;
    let st = ((size / 20).max(1) as i64) * 14;

    match step {
        OobeStep::Welcome => {
            if size >= 28 {
                icons::draw_wmos_emblem(fb, x + size.saturating_sub(12) / 2, y + size.saturating_sub(13) / 2, color::WHITE);
            } else {
                fb.draw_circle_aa(cx2, cy2, (size as isize / 3).max(4), color::WHITE);
            }
        }
        OobeStep::Language => {
            let rad = ((size * 30) / 100).max(5) as isize;
            fb.draw_ring_aa(cx2, cy2, rad * 2, (rad * 2 - 3).max(2), color::WHITE, 245);
            let span = (rad as i64).saturating_sub(1);
            fb.draw_line_aa(cx - span, cy, cx + span, cy, st.min(16), color::WHITE, 235);
            fb.draw_line_aa(cx, cy - span, cx, cy + span, st.min(16), color::WHITE, 235);
            if size >= 34 {
                fb.draw_ring_aa(cx2, cy2, rad * 2 - 4, (rad * 2 - 6).max(2), color::WHITE, 110);
            }
        }
        OobeStep::Network => {
            if size >= 28 {
                icons::draw_wifi_icon(fb, x + size.saturating_sub(13) / 2, y + size.saturating_sub(10) / 2, true, color::WHITE);
            } else {
                fb.draw_circle_aa(cx2, cy2 + 2, 4, color::WHITE);
            }
        }
        OobeStep::Account => {
            let head_r = ((size * 15) / 100).max(3) as isize;
            let sh_r = ((size * 26) / 100).max(5) as isize;
            fb.draw_circle_aa(cx2, cy2 - head_r * 2, head_r * 2, color::WHITE);
            fb.draw_circle_aa_alpha(cx2, cy2 + sh_r * 2 - 2, sh_r * 2, color::WHITE, 230);
        }
        OobeStep::Privacy => {
            let half_w = ((size * 22) / 100).max(4) as i64;
            let top_y = cy - ((size * 24) / 100).max(4) as i64;
            let mid_y = cy + ((size * 4) / 100) as i64;
            let bot_y = cy + ((size * 28) / 100).max(5) as i64;
            fb.draw_line_aa(cx, top_y, cx + half_w, top_y + 3, st, color::WHITE, 248);
            fb.draw_line_aa(cx, top_y, cx - half_w, top_y + 3, st, color::WHITE, 248);
            fb.draw_line_aa(cx - half_w, top_y + 3, cx - half_w, mid_y, st, color::WHITE, 248);
            fb.draw_line_aa(cx + half_w, top_y + 3, cx + half_w, mid_y, st, color::WHITE, 248);
            fb.draw_line_aa(cx - half_w, mid_y, cx, bot_y, st, color::WHITE, 248);
            fb.draw_line_aa(cx + half_w, mid_y, cx, bot_y, st, color::WHITE, 248);
        }
        OobeStep::Complete => {
            let d = ((size * 18) / 100).max(3) as i64;
            let ck_t = st + 4;
            fb.draw_line_aa(cx - d, cy, cx - d / 4, cy + d * 3 / 4, ck_t, color::WHITE, 255);
            fb.draw_line_aa(cx - d / 4, cy + d * 3 / 4, cx + d + 1, cy - d * 3 / 4, ck_t, color::WHITE, 255);
        }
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
    style: PillStyle,
    palette: &ThemePalette,
    is_light: bool,
    compact: bool,
    has_ttf: bool,
) {
    if w < 24 || h < 14 {
        return;
    }
    let selected = matches!(style, PillStyle::Radio(true));
    let (fill, fill_alpha, border, border_alpha) = if is_light {
        if selected {
            (Color::rgb(235, 245, 255), 248u8, palette.accent, 232u8)
        } else {
            (color::WHITE, 242u8, Color::rgb(198, 206, 220), 192u8)
        }
    } else if selected {
        (palette.accent, 56u8, palette.accent_bright, 224u8)
    } else {
        (color::WHITE, 18u8, color::WHITE, 38u8)
    };

    if is_light {
        fb.draw_soft_shadow(x, y, w, h, radius, 4, 2, if selected { 30 } else { 22 });
    }
    fb.fill_rounded_rect_alpha(x, y, w, h, radius, fill, fill_alpha);
    if w > radius * 2 {
        fb.fill_rect_alpha(
            x + radius,
            y + 1,
            w.saturating_sub(radius * 2),
            1,
            color::WHITE,
            if is_light { 210 } else { 32 },
        );
    }
    fb.draw_rounded_rect_outline_alpha(x, y, w, h, radius, border, border_alpha);

    let px_size: u16 = if compact { 11 } else { 13 };
    let text_y = y + if has_ttf {
        h.saturating_sub(px_size as usize) / 2
    } else {
        h.saturating_sub(8) / 2
    };

    match style {
        PillStyle::Info => {
            // Non-selectable info card: crisp vertical accent indicator (NO fake radio dot!)
            let bar_h = h.saturating_sub(if compact { 10 } else { 20 }).max(8);
            let bar_y = y + h.saturating_sub(bar_h) / 2;
            fb.fill_rounded_rect_alpha(x + 12, bar_y, 3, bar_h, 2, palette.accent, 200);
            let text_x = x + 24;
            let text_w = w.saturating_sub(34);
            let fg = if is_light {
                Color::rgb(22, 26, 36)
            } else {
                palette.text_primary
            };
            ttf::draw_str(fb, text_x, text_y, label, px_size, fg, text_w);
        }
        PillStyle::Radio(is_sel) => {
            let dot_cx = (x + 18) as isize;
            let dot_cy = (y + h / 2) as isize;
            let dot_r2 = if compact { 7isize } else { 10isize };
            if is_sel {
                fb.draw_circle_aa(dot_cx * 2, dot_cy * 2, dot_r2, palette.accent);
                fb.draw_circle_aa(dot_cx * 2, dot_cy * 2, (dot_r2 / 2).max(3), color::WHITE);
            } else {
                let ring_col = if is_light {
                    Color::rgb(172, 182, 198)
                } else {
                    Color::rgb(112, 124, 146)
                };
                fb.draw_ring_aa(dot_cx * 2, dot_cy * 2, dot_r2, (dot_r2 - 3).max(2), ring_col, 220);
            }
            let text_x = x + 34;
            let text_w = w.saturating_sub(44);
            let fg = if is_sel {
                if is_light {
                    Color::rgb(16, 22, 34)
                } else {
                    color::WHITE
                }
            } else if is_light {
                Color::rgb(68, 76, 94)
            } else {
                Color::rgb(186, 196, 214)
            };
            ttf::draw_str(fb, text_x, text_y, label, px_size, fg, text_w);
        }
    }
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
