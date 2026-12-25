//! Cross-architecture `#![no_std]` Sogou/QQ-grade Chinese Pinyin Input Method Engine.
//!
//! Wave 1 locked interface contract — full implementation built by the `engine` Swarm worker.

#![allow(dead_code)]

pub mod lexicon;

use alloc::string::String;
use alloc::vec::Vec;

pub const DEFAULT_PAGE_SIZE: usize = 5;
pub const MAX_PAGE_SIZE: usize = 9;
pub const MAX_CANDIDATES: usize = 48;

/// Supported Pinyin input schemes (Full Pinyin + 4 mainstream Shuangpin layouts).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputScheme {
    Quanpin,
    Ziranma,
    Xiaohe,
    Microsoft,
    Sogou,
}

impl InputScheme {
    pub const ALL: [InputScheme; 5] = [
        InputScheme::Quanpin,
        InputScheme::Ziranma,
        InputScheme::Xiaohe,
        InputScheme::Microsoft,
        InputScheme::Sogou,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Quanpin => "quanpin",
            Self::Ziranma => "ziranma",
            Self::Xiaohe => "xiaohe",
            Self::Microsoft => "microsoft",
            Self::Sogou => "sogou",
        }
    }

    pub const fn name_zh(self) -> &'static str {
        match self {
            Self::Quanpin => "全拼",
            Self::Ziranma => "自然码双拼",
            Self::Xiaohe => "小鹤双拼",
            Self::Microsoft => "微软双拼",
            Self::Sogou => "搜狗双拼",
        }
    }

    pub const fn name_en(self) -> &'static str {
        match self {
            Self::Quanpin => "Full Pinyin",
            Self::Ziranma => "Ziranma SP",
            Self::Xiaohe => "Xiaohe SP",
            Self::Microsoft => "MS Shuangpin",
            Self::Sogou => "Sogou SP",
        }
    }

    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::Quanpin => "全",
            Self::Ziranma => "自",
            Self::Xiaohe => "鹤",
            Self::Microsoft => "微",
            Self::Sogou => "搜",
        }
    }

    pub const fn is_shuangpin(self) -> bool {
        !matches!(self, Self::Quanpin)
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Quanpin => Self::Ziranma,
            Self::Ziranma => Self::Xiaohe,
            Self::Xiaohe => Self::Microsoft,
            Self::Microsoft => Self::Sogou,
            Self::Sogou => Self::Quanpin,
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "quanpin" | "qp" | "full" | "pinyin" => Some(Self::Quanpin),
            "ziranma" | "zrm" | "shuangpin" | "sp" => Some(Self::Ziranma),
            "xiaohe" | "xh" | "flypy" => Some(Self::Xiaohe),
            "microsoft" | "ms" | "ms2003" => Some(Self::Microsoft),
            "sogou" | "sg" => Some(Self::Sogou),
            _ => None,
        }
    }

    /// Compact 3-row Shuangpin keymap reference strings for the IME Settings cheatsheet.
    pub const fn keymap_hint_rows(self) -> [&'static str; 3] {
        match self {
            Self::Quanpin => [
                "全拼模式: 直接输入完整声母与韵母，支持简拼与 ' 分词",
                "快捷键: Shift 中英切换 | Ctrl+. 中英标点 | Shift+Space 全半角",
                "扩展模式: v12+34 计算器/大写金额 | u 拆字/笔画/快捷符号",
            ],
            Self::Ziranma => [
                "Q:iu W:ei E:e R:uan T:ue Y:un U:sh/u I:ch/i O:o/uo P:ie",
                "A:a S:ong/iong D:ai F:en G:eng H:ang J:an K:ing/uai L:iang/uang",
                "Z:ou X:ia/ua C:ao V:zh/ui/v B:in N:iao M:ian",
            ],
            Self::Xiaohe => [
                "Q:iu W:ei E:e R:uan T:ue/ve Y:un U:sh/u I:ch/i O:o/uo P:ie",
                "A:a S:ong/iong D:ai F:en G:eng H:ang J:an K:uai/ing L:uang/iang",
                "Z:ou X:ia/ua C:ao V:zh/ui/v B:in N:iao M:ian",
            ],
            Self::Microsoft => [
                "Q:iu W:ia/ua E:e R:er/uan T:ue Y:uai/v U:sh/u I:ch/i O:o/uo P:un",
                "A:a S:ong/iong D:uang/iang F:en G:eng H:ang J:an K:ao L:ai",
                "Z:ei X:ie C:iao V:zh/ui/ve B:ou N:in M:ian ;:ing",
            ],
            Self::Sogou => [
                "Q:iu W:ia/ua E:e R:er/uan T:ue Y:uai/v U:sh/u I:ch/i O:o/uo P:un",
                "A:a S:ong/iong D:uang/iang F:en G:eng H:ang J:an K:ao L:ai",
                "Z:ei X:ie C:iao V:zh/ui/ve B:ou N:in M:ian ;:ing",
            ],
        }
    }
}

/// Granular 10-pair Fuzzy Pinyin bitmask (Sogou/QQ style).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FuzzyFlags(pub u16);

impl FuzzyFlags {
    pub const NONE: Self = Self(0);
    pub const Z_ZH: u16 = 1 << 0;
    pub const C_CH: u16 = 1 << 1;
    pub const S_SH: u16 = 1 << 2;
    pub const L_N: u16 = 1 << 3;
    pub const F_H: u16 = 1 << 4;
    pub const R_L: u16 = 1 << 5;
    pub const AN_ANG: u16 = 1 << 6;
    pub const EN_ENG: u16 = 1 << 7;
    pub const IN_ING: u16 = 1 << 8;
    pub const IAN_IANG: u16 = 1 << 9;
    pub const ALL: Self = Self(0x03FF);
    pub const SOUTH_PRESET: Self =
        Self(Self::Z_ZH | Self::C_CH | Self::S_SH | Self::L_N | Self::AN_ANG | Self::EN_ENG | Self::IN_ING);

    pub const PAIRS: [(u16, &'static str, &'static str); 10] = [
        (Self::Z_ZH, "z_zh", "z = zh"),
        (Self::C_CH, "c_ch", "c = ch"),
        (Self::S_SH, "s_sh", "s = sh"),
        (Self::L_N, "l_n", "l = n"),
        (Self::F_H, "f_h", "f = h"),
        (Self::R_L, "r_l", "r = l"),
        (Self::AN_ANG, "an_ang", "an = ang"),
        (Self::EN_ENG, "en_eng", "en = eng"),
        (Self::IN_ING, "in_ing", "in = ing"),
        (Self::IAN_IANG, "ian_iang", "ian = iang"),
    ];

    pub const fn is_any(self) -> bool {
        (self.0 & 0x03FF) != 0
    }

    pub const fn has(self, bit: u16) -> bool {
        (self.0 & bit) != 0
    }

    pub fn set(&mut self, bit: u16, on: bool) {
        if on {
            self.0 |= bit & 0x03FF;
        } else {
            self.0 &= !bit;
        }
    }

    pub fn toggle(&mut self, bit: u16) {
        self.0 ^= bit & 0x03FF;
    }

    pub fn bit_from_name(name: &str) -> Option<u16> {
        let low = name.trim().to_ascii_lowercase();
        for &(bit, key, _) in &Self::PAIRS {
            if low == key {
                return Some(bit);
            }
        }
        None
    }
}

/// Built-in Sogou / QQ Pinyin visual skins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImeSkin {
    LiquidGlass,
    SogouOrange,
    QqSkyBlue,
    InkDark,
}

impl ImeSkin {
    pub const ALL: [ImeSkin; 4] = [
        ImeSkin::LiquidGlass,
        ImeSkin::SogouOrange,
        ImeSkin::QqSkyBlue,
        ImeSkin::InkDark,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::LiquidGlass => "glass",
            Self::SogouOrange => "sogou",
            Self::QqSkyBlue => "qq",
            Self::InkDark => "ink",
        }
    }

    pub const fn name_zh(self) -> &'static str {
        match self {
            Self::LiquidGlass => "液态玻璃",
            Self::SogouOrange => "搜狗活力橙",
            Self::QqSkyBlue => "QQ晴空蓝",
            Self::InkDark => "极简墨黑",
        }
    }

    pub const fn name_en(self) -> &'static str {
        match self {
            Self::LiquidGlass => "Liquid Glass",
            Self::SogouOrange => "Sogou Orange",
            Self::QqSkyBlue => "QQ Sky Blue",
            Self::InkDark => "Ink Dark",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::LiquidGlass => Self::SogouOrange,
            Self::SogouOrange => Self::QqSkyBlue,
            Self::QqSkyBlue => Self::InkDark,
            Self::InkDark => Self::LiquidGlass,
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "glass" | "liquid" | "liquidglass" | "apple" => Some(Self::LiquidGlass),
            "sogou" | "orange" | "sogouorange" => Some(Self::SogouOrange),
            "qq" | "blue" | "qqblue" | "qqskyblue" => Some(Self::QqSkyBlue),
            "ink" | "dark" | "inkdark" => Some(Self::InkDark),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateLayout {
    Horizontal,
    Vertical,
}

impl CandidateLayout {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Horizontal => "horiz",
            Self::Vertical => "vert",
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Horizontal => Self::Vertical,
            Self::Vertical => Self::Horizontal,
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "horiz" | "horizontal" | "h" => Some(Self::Horizontal),
            "vert" | "vertical" | "v" => Some(Self::Vertical),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PunctMode {
    Chinese,
    English,
}

impl PunctMode {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Chinese => Self::English,
            Self::English => Self::Chinese,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WidthMode {
    Half,
    Full,
}

impl WidthMode {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Half => Self::Full,
            Self::Full => Self::Half,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMode {
    Chinese,
    English,
}

impl InputMode {
    pub const fn toggle(self) -> Self {
        match self {
            Self::Chinese => Self::English,
            Self::English => Self::Chinese,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateKind {
    Sentence,
    Phrase,
    Char,
    Jianpin,
    CustomPhrase,
    UserLearned,
    VModeCalc,
    VModeRmb,
    VModeDate,
    VModeEnglish,
    UModeSplit,
    UModeStroke,
    UModeSymbol,
    BigramAssoc,
    EnglishMix,
    FuzzyMatch,
    TypoFix,
}

impl CandidateKind {
    pub const fn badge_zh(self) -> Option<&'static str> {
        match self {
            Self::VModeCalc => Some("算"),
            Self::VModeRmb => Some("大写"),
            Self::VModeDate => Some("日期"),
            Self::VModeEnglish | Self::EnglishMix => Some("英"),
            Self::UModeSplit => Some("拆"),
            Self::UModeStroke => Some("画"),
            Self::UModeSymbol => Some("符"),
            Self::CustomPhrase => Some("短"),
            Self::BigramAssoc => Some("联"),
            Self::TypoFix => Some("纠"),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateItem {
    pub text: String,
    pub kind: CandidateKind,
    pub consumed_bytes: usize,
    pub hint: Option<String>,
    pub is_user_learned: bool,
    pub pinned: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CustomPhrase {
    pub abbr: String,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImeDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub weekday: u8,
}

impl Default for ImeDateTime {
    fn default() -> Self {
        Self {
            year: 2026,
            month: 12,
            day: 25,
            hour: 12,
            minute: 0,
            second: 0,
            weekday: 5,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ImeStats {
    pub total_chars: u64,
    pub total_words: u64,
    pub total_keystrokes: u64,
    pub start_secs: u64,
    pub last_secs: u64,
}

impl ImeStats {
    pub fn cpm(&self) -> u32 {
        let elapsed = self.last_secs.saturating_sub(self.start_secs).max(1);
        let scaled = self.total_chars.saturating_mul(60) / elapsed;
        scaled.min(9999) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImeConfig {
    pub scheme: InputScheme,
    pub fuzzy: FuzzyFlags,
    pub skin: ImeSkin,
    pub layout: CandidateLayout,
    pub punct: PunctMode,
    pub width: WidthMode,
    pub page_size: usize,
    pub show_status_bar: bool,
    pub follow_caret: bool,
    pub enter_commits_raw: bool,
    pub shift_toggles_mode: bool,
    pub smart_decimal_dot: bool,
    pub typo_correction: bool,
    pub cloud_assoc: bool,
}

impl Default for ImeConfig {
    fn default() -> Self {
        Self {
            scheme: InputScheme::Quanpin,
            fuzzy: FuzzyFlags::NONE,
            skin: ImeSkin::LiquidGlass,
            layout: CandidateLayout::Horizontal,
            punct: PunctMode::Chinese,
            width: WidthMode::Half,
            page_size: DEFAULT_PAGE_SIZE,
            show_status_bar: true,
            follow_caret: true,
            enter_commits_raw: true,
            shift_toggles_mode: true,
            smart_decimal_dot: true,
            typo_correction: true,
            cloud_assoc: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImePreeditView {
    pub committed_prefix: String,
    pub segmented_pinyin: String,
    pub raw_remaining: String,
    pub cursor_byte: usize,
    pub mode_badge: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DictStats {
    pub builtin_syllables: usize,
    pub builtin_phrases: usize,
    pub disk_phrases: usize,
    pub custom_phrases: usize,
    pub user_learned_words: usize,
}

/// Core Sogou/QQ-grade Pinyin IME engine (pure `#![no_std]` + `alloc`, zero floats).
pub struct PinyinImeEngine {
    enabled: bool,
    mode: InputMode,
    config: ImeConfig,
    raw_buf: String,
    cursor: usize,
    locked_prefix: String,
    locked_pinyin_len: usize,
    page: usize,
    highlight: usize,
    last_committed: String,
    double_quote_open: bool,
    single_quote_open: bool,
    stats: ImeStats,
    custom_phrases: Vec<CustomPhrase>,
    recent_symbols: Vec<String>,
}

impl PinyinImeEngine {
    pub fn new() -> Self {
        let mut custom_phrases = Vec::new();
        for &(abbr, text) in lexicon::DEFAULT_CUSTOM_PHRASES {
            custom_phrases.push(CustomPhrase {
                abbr: String::from(abbr),
                text: String::from(text),
            });
        }
        Self {
            enabled: false,
            mode: InputMode::Chinese,
            config: ImeConfig::default(),
            raw_buf: String::new(),
            cursor: 0,
            locked_prefix: String::new(),
            locked_pinyin_len: 0,
            page: 0,
            highlight: 0,
            last_committed: String::new(),
            double_quote_open: false,
            single_quote_open: false,
            stats: ImeStats::default(),
            custom_phrases,
            recent_symbols: Vec::new(),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
        if !on {
            self.clear();
        }
    }

    pub fn mode(&self) -> InputMode {
        self.mode
    }

    pub fn set_mode(&mut self, m: InputMode) {
        self.mode = m;
        if m == InputMode::English {
            self.clear();
        }
    }

    pub fn config(&self) -> &ImeConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut ImeConfig {
        &mut self.config
    }

    pub fn raw_buffer(&self) -> &str {
        self.raw_buf.as_str()
    }

    pub fn has_composition(&self) -> bool {
        self.enabled && self.mode == InputMode::Chinese && !self.raw_buf.is_empty()
    }

    pub fn clear(&mut self) {
        self.raw_buf.clear();
        self.cursor = 0;
        self.locked_prefix.clear();
        self.locked_pinyin_len = 0;
        self.page = 0;
        self.highlight = 0;
    }

    pub fn page_index(&self) -> usize {
        self.page
    }

    pub fn highlight_index(&self) -> usize {
        self.highlight
    }

    pub fn stats(&self) -> &ImeStats {
        &self.stats
    }

    pub fn custom_phrases(&self) -> &[CustomPhrase] {
        &self.custom_phrases
    }

    pub fn recent_symbols(&self) -> &[String] {
        &self.recent_symbols
    }

    pub fn record_symbol_used(&mut self, sym: &str) {
        if sym.is_empty() {
            return;
        }
        self.recent_symbols.retain(|s| s != sym);
        self.recent_symbols.insert(0, String::from(sym));
        self.recent_symbols.truncate(12);
    }

    pub fn dict_stats(&self) -> DictStats {
        DictStats {
            builtin_syllables: lexicon::SYLLABLE_TABLE.len(),
            builtin_phrases: lexicon::PHRASE_TABLE.len(),
            disk_phrases: 0,
            custom_phrases: self.custom_phrases.len(),
            user_learned_words: 0,
        }
    }

    pub fn preedit_view(&self) -> ImePreeditView {
        ImePreeditView {
            committed_prefix: self.locked_prefix.clone(),
            segmented_pinyin: self.raw_buf.clone(),
            raw_remaining: self.raw_buf.clone(),
            cursor_byte: self.cursor,
            mode_badge: self.config.scheme.name_zh(),
        }
    }

    pub fn candidates_page(
        &self,
        _page_size: usize,
        _now: ImeDateTime,
    ) -> (Vec<CandidateItem>, usize, bool, bool) {
        (Vec::new(), 0, false, false)
    }

    pub fn total_pages(&self, _page_size: usize, _now: ImeDateTime) -> usize {
        0
    }

    pub fn associations(&self) -> Vec<String> {
        Vec::new()
    }
}

pub fn selftest() -> bool {
    let eng = PinyinImeEngine::new();
    !eng.is_enabled() && eng.mode() == InputMode::Chinese
}
