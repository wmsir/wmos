//! Curated, 100% glyph-verified Chinese Pinyin Lexicon for WMOS Pinyin Pro (Sogou/QQ experience).
//!
//! Wave 1 contract stub — populated in full by the `lexicon` Swarm worker.

/// Frequency-ordered single-character Hanzi table keyed by standard Pinyin syllable.
pub const SYLLABLE_TABLE: &[(&str, &str)] = &[
    ("ni", "你拟尼泥"),
    ("hao", "好号毫"),
    ("wo", "我握卧"),
    ("shi", "是时事使式试视实"),
    ("zhong", "中重种终钟"),
    ("guo", "国过果"),
    ("ren", "人任认忍"),
];

/// High-frequency multi-character Chinese phrase dictionary `(pinyin, &[(phrase, weight)])`.
pub const PHRASE_TABLE: &[(&str, &[(&str, u16)])] = &[
    ("nihao", &[("你好", 9500), ("拟好", 1200)]),
    ("zhongguo", &[("中国", 9800)]),
    ("wmos", &[("威梦系统", 9000), ("WMOS", 8500)]),
];

/// Curated next-word bigram association pairs `(prev_word, &[next_candidates])`.
pub const BIGRAM_TABLE: &[(&str, &[&str])] = &[
    ("你好", &["吗", "呀", "世界", "朋友"]),
    ("中国", &["人", "人民", "文化"]),
];

/// High-frequency mixed English words suggested in Chinese mode without switching IME.
pub const ENGLISH_MIX_TABLE: &[(&str, &str)] = &[
    ("wmos", "WMOS"),
    ("ok", "OK"),
    ("wifi", "WiFi"),
];

/// Sogou-style U-mode component-split (`拆字`) table `(components, &[hanzi])`.
pub const U_SPLIT_TABLE: &[(&str, &[&str])] = &[
    ("mumu", &["林"]),
    ("mumumu", &["森"]),
    ("riyue", &["明"]),
];

/// Sogou-style U-mode stroke-order (`h/s/p/n/z`) table `(strokes, hanzi_chars)`.
pub const U_STROKE_TABLE: &[(&str, &str)] = &[
    ("h", "一"),
    ("hh", "二"),
    ("hhh", "三"),
    ("hs", "十丁厂"),
    ("pn", "人八入"),
];

/// Categorized Symbol & Kaomoji tab descriptor for the Sogou/QQ Symbol Picker.
#[derive(Clone, Copy, Debug)]
pub struct SymbolTabSpec {
    pub id: &'static str,
    pub title_zh: &'static str,
    pub title_en: &'static str,
    pub items: &'static [&'static str],
}

/// 6-category symbol & kaomoji catalog verified against `font_cjk.rs` + ASCII/DejaVu glyphs.
pub const SYMBOL_TABS: &[SymbolTabSpec] = &[
    SymbolTabSpec {
        id: "punct",
        title_zh: "标点",
        title_en: "Punct",
        items: &["，", "。", "、", "；", "：", "？", "！", "“", "”", "《", "》", "【", "】", "—", "…", "·"],
    },
    SymbolTabSpec {
        id: "math",
        title_zh: "数学",
        title_en: "Math",
        items: &["+", "-", "*", "/", "=", "!=", "<=", ">=", "%", "°", "§"],
    },
    SymbolTabSpec {
        id: "arrow",
        title_zh: "箭头",
        title_en: "Arrow",
        items: &["->", "<-", "<->", "=>", ">>", "<<", "•"],
    },
    SymbolTabSpec {
        id: "num",
        title_zh: "序号",
        title_en: "List",
        items: &["(1)", "(2)", "(3)", "(4)", "(5)", "(6)", "(7)", "(8)", "(9)", "(10)"],
    },
    SymbolTabSpec {
        id: "kaomoji",
        title_zh: "颜文字",
        title_en: "Kaomoji",
        items: &["(^_^)", "(>_<)", "(T_T)", "(o_o)", "(-_-)", "(*_*)", "(=_=)", "\\(^o^)/"],
    },
    SymbolTabSpec {
        id: "date",
        title_zh: "日期",
        title_en: "Date",
        items: &["$DATE", "$TIME", "$WEEK", "$YEAR-$MONTH-$DAY"],
    },
];

/// Built-in default Sogou/QQ custom phrase abbreviations with macro support.
pub const DEFAULT_CUSTOM_PHRASES: &[(&str, &str)] = &[
    ("rq", "$DATE"),
    ("sj", "$TIME"),
    ("xq", "$WEEK"),
    ("wmos", "威梦操作系统"),
];
