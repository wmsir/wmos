//! Sogou / QQ Pinyin Visual Product Surfaces (`gfx/ime_ui.rs`):
//! - Caret-following Horizontal / Vertical Candidate Window with 4 skins
//! - Draggable Floating Status Bar Pill (`中/英 | 标点 | 全半角 | 方案 | 符 | 肤 | ⚙`)
//! - 6-Category Symbol & Kaomoji Picker Overlay
//! - 4-Tab IME Settings, Shuangpin Cheatsheet, Custom Phrase & Stats Center
//!
//! Wave 1 contract stub — implemented in full by the `ime_ui` Swarm worker.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;

use wmos_core::pinyin_ime::{
    CandidateItem, CandidateLayout, CustomPhrase, DictStats, FuzzyFlags, ImeConfig, ImePreeditView,
    ImeSkin, ImeStats, InputMode, InputScheme, PunctMode, WidthMode,
};

use crate::drivers::keyboard::KeyEvent;
use crate::gfx::color::{Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::plugin::UiPluginId;

/// Snapshot of IME state rendered by the candidate window, floating status bar, and panels.
#[derive(Clone, Debug)]
pub struct ImeRenderState {
    pub enabled: bool,
    pub mode: InputMode,
    pub config: ImeConfig,
    pub preedit: ImePreeditView,
    pub page_candidates: Vec<CandidateItem>,
    pub highlight_idx: usize,
    pub page_index: usize,
    pub total_pages: usize,
    pub has_prev: bool,
    pub has_next: bool,
    pub associations: Vec<String>,
    pub stats: ImeStats,
    pub dict_stats: DictStats,
    pub custom_phrases: Vec<CustomPhrase>,
    pub recent_symbols: Vec<String>,
}

/// Interactive actions returned from IME UI overlays to `desktop.rs`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImeUiAction {
    None,
    Redraw,
    SelectCandidate(usize),
    DeleteCandidate(usize),
    PinCandidate(usize),
    PrevPage,
    NextPage,
    ToggleMode,
    TogglePunct,
    ToggleWidth,
    CycleScheme,
    SetScheme(InputScheme),
    ToggleFuzzyBit(u16),
    ApplyFuzzyPreset(FuzzyFlags),
    CycleSkin,
    SetSkin(ImeSkin),
    ToggleLayout,
    SetPageSize(usize),
    ToggleShowStatusBar,
    ToggleFollowCaret,
    ToggleEnterRaw,
    ToggleShiftSwitch,
    ToggleSmartDot,
    ToggleTypoFix,
    ToggleCloudAssoc,
    InsertSymbol(String),
    AddCustomPhrase(String, String),
    RemoveCustomPhrase(String),
    SaveDisk,
    ReloadDisk,
    ResetUserFreq,
    CloseOverlays,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImeSettingsTab {
    Scheme,
    Fuzzy,
    Skin,
    DictStats,
}

/// Persistent UI state for Sogou/QQ Pinyin floating status bar, candidate popup,
/// Symbol/Kaomoji picker, and Settings/Lexicon center.
pub struct ImeUiManager {
    pub status_pos: Option<(usize, usize)>,
    pub symbol_picker_open: bool,
    pub settings_open: bool,
    pub settings_tab: ImeSettingsTab,
    pub symbol_tab: usize,
}

impl ImeUiManager {
    pub const fn new() -> Self {
        Self {
            status_pos: None,
            symbol_picker_open: false,
            settings_open: false,
            settings_tab: ImeSettingsTab::Scheme,
            symbol_tab: 0,
        }
    }

    pub fn is_modal_open(&self) -> bool {
        self.symbol_picker_open || self.settings_open
    }

    pub fn open_symbol_picker(&mut self) {
        self.symbol_picker_open = true;
        self.settings_open = false;
    }

    pub fn open_settings(&mut self, tab: ImeSettingsTab) {
        self.settings_open = true;
        self.settings_tab = tab;
        self.symbol_picker_open = false;
    }

    pub fn close_overlays(&mut self) {
        self.symbol_picker_open = false;
        self.settings_open = false;
    }

    pub fn wants_keyboard(&self) -> bool {
        self.settings_open || self.symbol_picker_open
    }

    pub fn update_hover(
        &mut self,
        _mx: usize,
        _my: usize,
        _screen_w: usize,
        _screen_h: usize,
        _ui: UiPluginId,
        _caret: Option<(usize, usize)>,
        _state: &ImeRenderState,
    ) -> bool {
        false
    }

    pub fn handle_mouse_move(
        &mut self,
        _mx: usize,
        _my: usize,
        _screen_w: usize,
        _screen_h: usize,
        _ui: UiPluginId,
    ) -> bool {
        false
    }

    pub fn handle_mouse_up(&mut self) -> bool {
        false
    }

    pub fn handle_click(
        &mut self,
        _mx: usize,
        _my: usize,
        _right_click: bool,
        _screen_w: usize,
        _screen_h: usize,
        _ui: UiPluginId,
        _caret: Option<(usize, usize)>,
        _state: &ImeRenderState,
    ) -> (bool, ImeUiAction) {
        (false, ImeUiAction::None)
    }

    pub fn handle_key(&mut self, _ev: KeyEvent) -> (bool, ImeUiAction) {
        (false, ImeUiAction::None)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_candidate_window(
        &self,
        _fb: &mut Framebuffer,
        _screen_w: usize,
        _screen_h: usize,
        _ui: UiPluginId,
        _theme: Theme,
        _pal: ThemePalette,
        _caret: Option<(usize, usize)>,
        _state: &ImeRenderState,
    ) {
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_status_bar(
        &self,
        _fb: &mut Framebuffer,
        _screen_w: usize,
        _screen_h: usize,
        _ui: UiPluginId,
        _theme: Theme,
        _pal: ThemePalette,
        _state: &ImeRenderState,
    ) {
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_overlays(
        &self,
        _fb: &mut Framebuffer,
        _screen_w: usize,
        _screen_h: usize,
        _ui: UiPluginId,
        _theme: Theme,
        _pal: ThemePalette,
        _state: &ImeRenderState,
    ) {
    }
}

pub fn ime_ui_v74_selftest() -> bool {
    let _ = (
        CandidateLayout::Horizontal,
        PunctMode::Chinese,
        WidthMode::Half,
        ImeSkin::SogouOrange,
    );
    true
}
