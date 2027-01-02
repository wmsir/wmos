use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::pit;
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{font, i18n, icons, ttf};
use crate::gfx::plugin::UiPluginId;
use crate::gfx::shortcuts;
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::wallpaper::{self, WallpaperImage};
pub use crate::gfx::image_editor::{PaintAction, PaintApp};
use crate::iot::{self, DeviceKind};
use crate::license;
use crate::net::{self, httpd};
use crate::pkg::{self, LaunchResult, store_live};

const TOOLBAR_H: usize = 28;

/// Maps a vertical click `my` inside a right-edge overlay scrollbar track `[track_y .. track_y + track_h)`
/// proportionally to a scroll index in `0..=(total - visible)`. Returns `None` when not scrollable.
#[inline]
fn scrollbar_click_to_offset(
    my: usize,
    track_y: usize,
    track_h: usize,
    visible: usize,
    total: usize,
) -> Option<usize> {
    if total <= visible || visible == 0 || track_h < 12 {
        return None;
    }
    let max_scroll = total - visible;
    let span = track_h.saturating_sub(1).max(1);
    let rel = my.saturating_sub(track_y).min(span);
    Some(((rel as u64).saturating_mul(max_scroll as u64) / (span as u64)) as usize)
}

/// Clips the 4 corners of an already-blitted rectangular image at `(x, y, w, h)` to a smooth
/// anti-aliased Apple superellipse squircle of corner radius `radius` against `outer_bg`.
fn round_clip_rect_aa(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    outer_bg: Color,
) {
    if w < 4 || h < 4 {
        return;
    }
    let r = radius.min(w / 2).min(h / 2).min(24);
    if r <= 1 {
        return;
    }
    for ly in 0..r {
        let top_y = y + ly;
        let bot_y = y + h - 1 - ly;
        for lx in 0..r {
            let cov = crate::gfx::fb::squircle_corner_cov_4x4(r, lx, ly);
            if cov == 255 {
                continue;
            }
            let inv = 255u8.saturating_sub(cov);
            let left_x = x + lx;
            let right_x = x + w - 1 - lx;
            fb.blend_pixel(left_x, top_y, outer_bg, inv);
            fb.blend_pixel(right_x, top_y, outer_bg, inv);
            fb.blend_pixel(left_x, bot_y, outer_bg, inv);
            fb.blend_pixel(right_x, bot_y, outer_bg, inv);
        }
    }
}

/// Draws centered anti-aliased TrueType text inside `(x, y, w, h)` with clean bitmap fallback alignment.
#[allow(clippy::too_many_arguments)]
fn draw_ttf_centered(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    text: &str,
    px_size: u16,
    fg: Color,
) {
    if w < 4 || text.is_empty() {
        return;
    }
    let max_w = w.saturating_sub(4);
    let tw = ttf::text_width_px(text, px_size).min(max_w);
    let tx = x + w.saturating_sub(tw) / 2;
    let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    let ty = if has_ttf {
        y + h.saturating_sub(px_size as usize) / 2
    } else {
        y + h.saturating_sub(8) / 2
    };
    ttf::draw_str(fb, tx, ty, text, px_size, fg, max_w);
}

/// Draws centered shadowed TrueType text inside `(x, y, w, h)` for crisp readability over imagery.
#[allow(clippy::too_many_arguments)]
fn draw_ttf_centered_shadowed(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    text: &str,
    px_size: u16,
    fg: Color,
    shadow_alpha: u8,
) {
    if w < 4 || text.is_empty() {
        return;
    }
    let max_w = w.saturating_sub(4);
    let tw = ttf::text_width_px(text, px_size).min(max_w);
    let tx = x + w.saturating_sub(tw) / 2;
    let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
    let ty = if has_ttf {
        y + h.saturating_sub(px_size as usize) / 2
    } else {
        y + h.saturating_sub(8) / 2
    };
    ttf::draw_str_shadowed(fb, tx, ty, text, px_size, fg, shadow_alpha, max_w);
}

pub(crate) fn is_disk_readonly_path(name: &str) -> bool {
    let norm = name.trim().trim_start_matches('/');
    if norm == "disk" {
        return true;
    }
    if let Some(rest) = norm.strip_prefix("disk/") {
        rest.is_empty() || rest.contains('/')
    } else {
        false
    }
}

const NOTEPAD_FIND_BAR_H: usize = 44;
const NOTEPAD_FMT_BAR_H: usize = 22;
const NOTEPAD_UNSAVED_BAR_H: usize = 24;
const NOTEPAD_SIDEBAR_W: usize = 136;
const NOTEPAD_STATUS_BAR_H: usize = 20;
const NOTEPAD_GUTTER_W: usize = 34;
const MAX_EDITOR_TABS: usize = 6;
const NOTEPAD_TAB_BAR_H: usize = 22;
const NOTEPAD_PROMPT_BAR_H: usize = 26;
const NOTEPAD_CONSOLE_H: usize = 96;
const CODE_CONSOLE_MAX_LINES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum EditorLang {
    Plain,
    Markdown,
    Rust,
    C,
    Cpp,
    JavaScript,
    Python,
    Config,
    Html,
    Shell,
}

impl EditorLang {
    fn from_filename(name: &str) -> Self {
        let leaf = name.rsplit('/').next().unwrap_or(name).trim();
        let raw_ext = match leaf.rsplit_once('.') {
            Some((_, e)) => e,
            None => return Self::Plain,
        };
        if raw_ext == "C" {
            return Self::Cpp;
        }
        let ext = raw_ext.to_ascii_lowercase();
        match ext.as_str() {
            "md" | "markdown" => Self::Markdown,
            "rs" => Self::Rust,
            "c" | "h" => Self::C,
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" => Self::Cpp,
            "js" | "ts" | "jsx" | "tsx" | "mjs" => Self::JavaScript,
            "py" => Self::Python,
            "cfg" | "conf" | "toml" | "json" | "ini" | "yaml" | "yml" => Self::Config,
            "html" | "htm" | "css" | "xml" | "svg" => Self::Html,
            "sh" | "bash" | "zsh" => Self::Shell,
            _ => Self::Plain,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Plain => "Plain",
            Self::Markdown => "Markdown",
            Self::Rust => "Rust",
            Self::C => "C",
            Self::Cpp => "C++20",
            Self::JavaScript => "JS",
            Self::Python => "Python",
            Self::Config => "Config",
            Self::Html => "HTML",
            Self::Shell => "Shell",
        }
    }

    fn short_badge(self) -> &'static str {
        match self {
            Self::Plain => "TXT",
            Self::Markdown => "MD",
            Self::Rust => "RS",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::JavaScript => "JS",
            Self::Python => "PY",
            Self::Config => "CFG",
            Self::Html => "WEB",
            Self::Shell => "SH",
        }
    }

    fn is_c_or_cpp(self) -> bool {
        matches!(self, Self::C | Self::Cpp)
    }

    fn comment_prefix(self) -> &'static str {
        match self {
            Self::Python | Self::Shell | Self::Config => "# ",
            _ => "// ",
        }
    }
}

/// Parses standard GNU GCC / G++ / TinyCC diagnostic lines such as:
/// - `main.cpp:14:9: error: expected ';' before '}' token` -> `Some((14, 9, true))`
/// - `foo.c:7:3: warning: unused variable 'x'` -> `Some((7, 3, false))`
/// - `foo.c:12: error: undeclared identifier` -> `Some((12, 1, true))`
///
/// Returns `(line_1based, col_1based, is_error)` or `None` for non-diagnostic lines.
pub fn parse_gcc_diagnostic_line(diag: &str) -> Option<(usize, usize, bool)> {
    let trimmed = diag.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (prefix, is_error) = if let Some((p, _)) = trimmed.split_once(": fatal error:") {
        (p, true)
    } else if let Some((p, _)) = trimmed.split_once(": error:") {
        (p, true)
    } else if let Some((p, _)) = trimmed.split_once(": warning:") {
        (p, false)
    } else {
        return None;
    };

    let (before_last, last_tok) = prefix.rsplit_once(':')?;
    if last_tok.is_empty() || !last_tok.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n1 = last_tok.parse::<usize>().ok()?;

    if let Some((file_part, line_tok)) = before_last.rsplit_once(':') {
        if !line_tok.is_empty() && line_tok.bytes().all(|b| b.is_ascii_digit()) {
            let line = line_tok.parse::<usize>().ok()?;
            let col = n1;
            let fp = file_part.trim();
            if line == 0
                || col == 0
                || fp.is_empty()
                || fp.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            return Some((line, col, is_error));
        }
    }

    let fp = before_last.trim();
    if n1 == 0 || fp.is_empty() || fp.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((n1, 1, is_error))
}

/// Integrated Code Studio build & run console state inside `NotepadApp`.
#[derive(Clone)]
pub struct CodeBuildConsole {
    pub output_lines: Vec<String>,
    pub compiler_badge: &'static str,
    pub exit_code: Option<i64>,
    pub visible: bool,
    pub error_line: Option<usize>,
    pub error_col: Option<usize>,
    pub last_build_target: String,
    pub scroll: usize,
}

impl CodeBuildConsole {
    pub fn new() -> Self {
        Self {
            output_lines: Vec::new(),
            compiler_badge: "TinyCC",
            exit_code: None,
            visible: false,
            error_line: None,
            error_col: None,
            last_build_target: String::new(),
            scroll: 0,
        }
    }

    pub fn clear(&mut self) {
        self.output_lines.clear();
        self.exit_code = None;
        self.error_line = None;
        self.error_col = None;
        self.scroll = 0;
    }

    pub fn toggle_visible(&mut self) {
        self.visible = !self.visible;
    }

    pub fn set_result(
        &mut self,
        compiler_badge: &'static str,
        target: String,
        exit_code: i64,
        mut lines: Vec<String>,
    ) {
        if lines.len() > CODE_CONSOLE_MAX_LINES {
            lines.truncate(CODE_CONSOLE_MAX_LINES);
        }
        let mut first_err: Option<(usize, usize)> = None;
        let mut first_warn: Option<(usize, usize)> = None;
        for ln in &lines {
            if let Some((line_no, col_no, is_err)) = parse_gcc_diagnostic_line(ln.as_str()) {
                if is_err && first_err.is_none() {
                    first_err = Some((line_no, col_no));
                } else if !is_err && first_warn.is_none() {
                    first_warn = Some((line_no, col_no));
                }
            }
        }
        let chosen = first_err.or(if exit_code != 0 { first_warn } else { None });
        self.compiler_badge = compiler_badge;
        self.last_build_target = target;
        self.exit_code = Some(exit_code);
        self.error_line = chosen.map(|(l, _)| l);
        self.error_col = chosen.map(|(_, c)| c);
        self.output_lines = lines;
        self.scroll = 0;
        self.visible = true;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyntaxTokenKind {
    Normal,
    Keyword,
    StringLit,
    Comment,
    Number,
    Heading,
    Key,
    Punct,
}

fn syntax_color(kind: SyntaxTokenKind, pal: ThemePalette, is_light: bool) -> Color {
    match kind {
        SyntaxTokenKind::Normal => pal.text_primary,
        SyntaxTokenKind::Keyword => {
            if is_light {
                Color::rgb(155, 35, 147)
            } else {
                Color::rgb(198, 120, 221)
            }
        }
        SyntaxTokenKind::StringLit => {
            if is_light {
                Color::rgb(26, 128, 62)
            } else {
                Color::rgb(152, 195, 121)
            }
        }
        SyntaxTokenKind::Comment => {
            if is_light {
                Color::rgb(106, 122, 138)
            } else {
                Color::rgb(108, 124, 146)
            }
        }
        SyntaxTokenKind::Number => {
            if is_light {
                Color::rgb(28, 72, 206)
            } else {
                Color::rgb(209, 154, 102)
            }
        }
        SyntaxTokenKind::Heading => {
            if is_light {
                Color::rgb(0, 102, 204)
            } else {
                Color::rgb(97, 175, 239)
            }
        }
        SyntaxTokenKind::Key => {
            if is_light {
                Color::rgb(142, 74, 16)
            } else {
                Color::rgb(229, 192, 123)
            }
        }
        SyntaxTokenKind::Punct => {
            if is_light {
                Color::rgb(96, 106, 124)
            } else {
                Color::rgb(150, 164, 184)
            }
        }
    }
}

fn is_lang_keyword(word: &str, lang: EditorLang) -> bool {
    match lang {
        EditorLang::Rust => matches!(
            word,
            "fn" | "let"
                | "mut"
                | "pub"
                | "struct"
                | "enum"
                | "impl"
                | "trait"
                | "for"
                | "while"
                | "loop"
                | "if"
                | "else"
                | "match"
                | "return"
                | "use"
                | "mod"
                | "const"
                | "static"
                | "type"
                | "where"
                | "as"
                | "in"
                | "ref"
                | "move"
                | "unsafe"
                | "extern"
                | "crate"
                | "self"
                | "Self"
                | "super"
                | "true"
                | "false"
                | "Some"
                | "None"
                | "Ok"
                | "Err"
                | "usize"
                | "isize"
                | "u8"
                | "u16"
                | "u32"
                | "u64"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "bool"
                | "str"
                | "char"
                | "Vec"
                | "String"
                | "Option"
                | "Result"
        ),
        EditorLang::C => matches!(
            word,
            "int" | "void"
                | "char"
                | "short"
                | "long"
                | "unsigned"
                | "signed"
                | "const"
                | "static"
                | "extern"
                | "struct"
                | "union"
                | "enum"
                | "typedef"
                | "sizeof"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "goto"
                | "volatile"
                | "inline"
                | "bool"
                | "true"
                | "false"
                | "NULL"
                | "size_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "int32_t"
                | "int64_t"
        ),
        EditorLang::Cpp => matches!(
            word,
            "int" | "void"
                | "char"
                | "short"
                | "long"
                | "unsigned"
                | "signed"
                | "const"
                | "static"
                | "extern"
                | "struct"
                | "union"
                | "enum"
                | "typedef"
                | "sizeof"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "goto"
                | "volatile"
                | "inline"
                | "bool"
                | "true"
                | "false"
                | "NULL"
                | "size_t"
                | "ptrdiff_t"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "namespace"
                | "class"
                | "template"
                | "typename"
                | "constexpr"
                | "consteval"
                | "constinit"
                | "concept"
                | "requires"
                | "auto"
                | "nullptr"
                | "override"
                | "final"
                | "virtual"
                | "public"
                | "private"
                | "protected"
                | "try"
                | "catch"
                | "throw"
                | "noexcept"
                | "using"
                | "thread_local"
                | "static_cast"
                | "dynamic_cast"
                | "const_cast"
                | "reinterpret_cast"
                | "new"
                | "delete"
                | "this"
                | "operator"
                | "friend"
                | "explicit"
                | "mutable"
                | "decltype"
                | "alignas"
                | "alignof"
                | "static_assert"
                | "export"
                | "module"
                | "import"
                | "co_await"
                | "co_return"
                | "co_yield"
                | "char8_t"
                | "char16_t"
                | "char32_t"
                | "wchar_t"
                | "std"
                | "thread"
                | "mutex"
                | "lock_guard"
                | "unique_lock"
                | "atomic"
                | "vector"
                | "string"
                | "string_view"
                | "array"
                | "map"
                | "unordered_map"
                | "set"
                | "span"
                | "optional"
                | "variant"
                | "unique_ptr"
                | "shared_ptr"
                | "weak_ptr"
                | "make_unique"
                | "make_shared"
                | "iostream"
                | "cout"
                | "cerr"
                | "endl"
                | "move"
                | "forward"
        ),
        EditorLang::JavaScript => matches!(
            word,
            "function" | "const"
                | "let"
                | "var"
                | "return"
                | "if"
                | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "class"
                | "extends"
                | "new"
                | "this"
                | "super"
                | "import"
                | "export"
                | "from"
                | "async"
                | "await"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "typeof"
                | "instanceof"
                | "in"
                | "of"
                | "true"
                | "false"
                | "null"
                | "undefined"
                | "interface"
                | "type"
        ),
        EditorLang::Python => matches!(
            word,
            "def" | "class"
                | "return"
                | "if"
                | "elif"
                | "else"
                | "for"
                | "while"
                | "break"
                | "continue"
                | "pass"
                | "import"
                | "from"
                | "as"
                | "with"
                | "try"
                | "except"
                | "finally"
                | "raise"
                | "yield"
                | "lambda"
                | "and"
                | "or"
                | "not"
                | "in"
                | "is"
                | "None"
                | "True"
                | "False"
                | "async"
                | "await"
                | "global"
                | "nonlocal"
                | "self"
        ),
        EditorLang::Shell => matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "fi"
                | "for"
                | "do"
                | "done"
                | "while"
                | "until"
                | "case"
                | "esac"
                | "in"
                | "function"
                | "return"
                | "exit"
                | "local"
                | "export"
                | "set"
                | "unset"
                | "echo"
                | "printf"
                | "cd"
                | "read"
                | "true"
                | "false"
        ),
        _ => false,
    }
}

#[inline]
fn fill_tok(out: &mut [SyntaxTokenKind], start: usize, end: usize, kind: SyntaxTokenKind) {
    let hi = end.min(out.len());
    for slot in &mut out[start.min(hi)..hi] {
        *slot = kind;
    }
}

fn classify_syntax_line(line: &str, lang: EditorLang) -> Vec<SyntaxTokenKind> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut out = alloc::vec![SyntaxTokenKind::Normal; n];
    if n == 0 || lang == EditorLang::Plain {
        return out;
    }

    match lang {
        EditorLang::Markdown => {
            let lead = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
            let rest = &line[lead..];
            if rest.starts_with('#') {
                fill_tok(&mut out, 0, n, SyntaxTokenKind::Heading);
                return out;
            }
            if rest.starts_with('>') {
                fill_tok(&mut out, 0, n, SyntaxTokenKind::Comment);
                return out;
            }
            if rest.starts_with("```") {
                fill_tok(&mut out, 0, n, SyntaxTokenKind::Keyword);
                return out;
            }
            if rest.starts_with("- [ ] ")
                || rest.starts_with("- [x] ")
                || rest.starts_with("- [X] ")
                || rest.starts_with("* [ ] ")
                || rest.starts_with("* [x] ")
                || rest.starts_with("* [X] ")
            {
                fill_tok(&mut out, lead, lead + 5, SyntaxTokenKind::Keyword);
            } else if rest.starts_with("- ") || rest.starts_with("* ") {
                fill_tok(&mut out, lead, lead + 1, SyntaxTokenKind::Keyword);
            }
            let mut i = lead;
            while i < n {
                if bytes[i] == b'`' {
                    let s = i;
                    i += 1;
                    while i < n && bytes[i] != b'`' {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    fill_tok(&mut out, s, i, SyntaxTokenKind::StringLit);
                } else if i + 1 < n && bytes[i] == b'*' && bytes[i + 1] == b'*' {
                    let s = i;
                    i += 2;
                    while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'*') {
                        i += 1;
                    }
                    if i + 1 < n {
                        i += 2;
                        fill_tok(&mut out, s, i, SyntaxTokenKind::Heading);
                    }
                } else {
                    i += 1;
                }
            }
            return out;
        }
        EditorLang::Config => {
            let lead = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
            let rest = &line[lead..];
            if rest.starts_with('#') || rest.starts_with(';') || rest.starts_with("//") {
                fill_tok(&mut out, 0, n, SyntaxTokenKind::Comment);
                return out;
            }
            let trimmed = rest.trim_end();
            if trimmed.starts_with('[') && trimmed.ends_with(']') {
                fill_tok(&mut out, lead, lead + trimmed.len(), SyntaxTokenKind::Heading);
                return out;
            }
            // Locate key separator (`=` or `:`) outside quotes
            let mut sep: Option<usize> = None;
            let mut in_q: Option<u8> = None;
            let mut i = lead;
            while i < n {
                let b = bytes[i];
                if let Some(q) = in_q {
                    if b == b'\\' && i + 1 < n {
                        i += 2;
                        continue;
                    }
                    if b == q {
                        in_q = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    in_q = Some(b);
                } else if b == b'=' || b == b':' {
                    sep = Some(i);
                    break;
                } else if b == b'#' {
                    fill_tok(&mut out, i, n, SyntaxTokenKind::Comment);
                    return out;
                }
                i += 1;
            }
            if let Some(sp) = sep {
                let mut ks = lead;
                let mut ke = sp;
                while ks < ke && (bytes[ks] == b' ' || bytes[ks] == b'\t') {
                    ks += 1;
                }
                while ke > ks && (bytes[ke - 1] == b' ' || bytes[ke - 1] == b'\t') {
                    ke -= 1;
                }
                if ks < ke {
                    fill_tok(&mut out, ks, ke, SyntaxTokenKind::Key);
                }
                out[sp] = SyntaxTokenKind::Punct;
                i = sp + 1;
            } else {
                i = lead;
            }
            while i < n {
                let b = bytes[i];
                if b == b'#' || (b == b'/' && i + 1 < n && bytes[i + 1] == b'/') {
                    fill_tok(&mut out, i, n, SyntaxTokenKind::Comment);
                    break;
                } else if b == b'"' || b == b'\'' {
                    let q = b;
                    let s = i;
                    i += 1;
                    while i < n {
                        if bytes[i] == b'\\' && i + 1 < n {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == q {
                            i += 1;
                            break;
                        }
                        i += 1;
                    }
                    fill_tok(&mut out, s, i, SyntaxTokenKind::StringLit);
                } else if b.is_ascii_digit() {
                    let s = i;
                    i += 1;
                    while i < n
                        && (bytes[i].is_ascii_hexdigit()
                            || bytes[i] == b'x'
                            || bytes[i] == b'X'
                            || bytes[i] == b'.'
                            || bytes[i] == b'_')
                    {
                        i += 1;
                    }
                    fill_tok(&mut out, s, i, SyntaxTokenKind::Number);
                } else if b.is_ascii_alphabetic() || b == b'_' {
                    let s = i;
                    i += 1;
                    while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-') {
                        i += 1;
                    }
                    if matches!(&line[s..i], "true" | "false" | "null" | "yes" | "no") {
                        fill_tok(&mut out, s, i, SyntaxTokenKind::Keyword);
                    }
                } else if matches!(b, b'{' | b'}' | b'[' | b']' | b',' | b':' | b'=') {
                    out[i] = SyntaxTokenKind::Punct;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            return out;
        }
        EditorLang::Html => {
            let mut i = 0usize;
            let mut in_tag = false;
            while i < n {
                if i + 3 < n && &bytes[i..i + 4] == b"<!--" {
                    let s = i;
                    i += 4;
                    while i + 2 < n && &bytes[i..i + 3] != b"-->" {
                        i += 1;
                    }
                    i = if i + 2 < n { i + 3 } else { n };
                    fill_tok(&mut out, s, i, SyntaxTokenKind::Comment);
                } else if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    let s = i;
                    i += 2;
                    while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = if i + 1 < n { i + 2 } else { n };
                    fill_tok(&mut out, s, i, SyntaxTokenKind::Comment);
                } else if bytes[i] == b'<' {
                    out[i] = SyntaxTokenKind::Punct;
                    i += 1;
                    if i < n && (bytes[i] == b'/' || bytes[i] == b'!') {
                        out[i] = SyntaxTokenKind::Punct;
                        i += 1;
                    }
                    let ts = i;
                    while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_') {
                        i += 1;
                    }
                    fill_tok(&mut out, ts, i, SyntaxTokenKind::Keyword);
                    in_tag = true;
                } else if bytes[i] == b'>' {
                    out[i] = SyntaxTokenKind::Punct;
                    in_tag = false;
                    i += 1;
                } else if bytes[i] == b'"' || bytes[i] == b'\'' {
                    let q = bytes[i];
                    let s = i;
                    i += 1;
                    while i < n && bytes[i] != q {
                        i += 1;
                    }
                    if i < n {
                        i += 1;
                    }
                    fill_tok(&mut out, s, i, SyntaxTokenKind::StringLit);
                } else if in_tag && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
                    let s = i;
                    while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_') {
                        i += 1;
                    }
                    fill_tok(&mut out, s, i, SyntaxTokenKind::Key);
                } else if !in_tag && bytes[i] == b'#' && i + 1 < n && bytes[i + 1].is_ascii_hexdigit() {
                    let s = i;
                    i += 1;
                    while i < n && bytes[i].is_ascii_hexdigit() {
                        i += 1;
                    }
                    fill_tok(&mut out, s, i, SyntaxTokenKind::Number);
                } else if matches!(bytes[i], b'=' | b':' | b';' | b'{' | b'}' | b'/' | b'(' | b')') {
                    out[i] = SyntaxTokenKind::Punct;
                    i += 1;
                } else {
                    i += 1;
                }
            }
            return out;
        }
        _ => {}
    }

    // Code languages: Rust, C, C++20, JavaScript, Python, Shell
    let hash_comment = matches!(lang, EditorLang::Python | EditorLang::Shell);
    let slash_comment = matches!(
        lang,
        EditorLang::Rust | EditorLang::C | EditorLang::Cpp | EditorLang::JavaScript
    );
    let lead = bytes.iter().take_while(|&&b| b == b' ' || b == b'\t').count();

    if matches!(lang, EditorLang::C | EditorLang::Cpp) && lead < n && bytes[lead] == b'#' {
        let mut i = lead + 1;
        while i < n && (bytes[i] == b' ' || bytes[i] == b'\t') {
            i += 1;
        }
        while i < n && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
            i += 1;
        }
        fill_tok(&mut out, lead, i, SyntaxTokenKind::Keyword);
        while i < n {
            if bytes[i] == b'<' || bytes[i] == b'"' {
                let end_ch = if bytes[i] == b'<' { b'>' } else { b'"' };
                let s = i;
                i += 1;
                while i < n && bytes[i] != end_ch {
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
                fill_tok(&mut out, s, i, SyntaxTokenKind::StringLit);
            } else if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'/' {
                fill_tok(&mut out, i, n, SyntaxTokenKind::Comment);
                break;
            } else if i + 1 < n && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                let s = i;
                i += 2;
                while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = if i + 1 < n { i + 2 } else { n };
                fill_tok(&mut out, s, i, SyntaxTokenKind::Comment);
            } else if bytes[i].is_ascii_digit() {
                let s = i;
                i += 1;
                while i < n
                    && (bytes[i].is_ascii_alphanumeric()
                        || bytes[i] == b'_'
                        || bytes[i] == b'.'
                        || (lang == EditorLang::Cpp
                            && bytes[i] == b'\''
                            && i + 1 < n
                            && bytes[i + 1].is_ascii_hexdigit()))
                {
                    i += 1;
                }
                fill_tok(&mut out, s, i, SyntaxTokenKind::Number);
            } else {
                i += 1;
            }
        }
        return out;
    }

    if lang == EditorLang::Rust && lead + 1 < n && bytes[lead] == b'#' && bytes[lead + 1] == b'[' {
        fill_tok(&mut out, lead, n, SyntaxTokenKind::Key);
        return out;
    }

    let mut i = 0usize;
    while i < n {
        let b = bytes[i];
        if slash_comment && b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            fill_tok(&mut out, i, n, SyntaxTokenKind::Comment);
            break;
        }
        if slash_comment && b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            let s = i;
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = if i + 1 < n { i + 2 } else { n };
            fill_tok(&mut out, s, i, SyntaxTokenKind::Comment);
            continue;
        }
        if hash_comment && b == b'#' {
            fill_tok(&mut out, i, n, SyntaxTokenKind::Comment);
            break;
        }
        if b == b'"' || (b == b'`' && matches!(lang, EditorLang::JavaScript | EditorLang::Shell)) {
            let q = b;
            let s = i;
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            fill_tok(&mut out, s, i, SyntaxTokenKind::StringLit);
            continue;
        }
        if b == b'\'' {
            if matches!(lang, EditorLang::JavaScript | EditorLang::Python | EditorLang::Shell) {
                let s = i;
                i += 1;
                while i < n {
                    if bytes[i] == b'\\' && i + 1 < n {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == b'\'' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                fill_tok(&mut out, s, i, SyntaxTokenKind::StringLit);
                continue;
            } else {
                // Rust/C char literal ('a' or '\n') without swallowing Rust lifetimes ('a)
                if i + 2 < n && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'' {
                    fill_tok(&mut out, i, i + 3, SyntaxTokenKind::StringLit);
                    i += 3;
                    continue;
                }
                if i + 3 < n && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                    fill_tok(&mut out, i, i + 4, SyntaxTokenKind::StringLit);
                    i += 4;
                    continue;
                }
            }
        }
        if lang == EditorLang::Shell && b == b'$' {
            let s = i;
            i += 1;
            if i < n && bytes[i] == b'{' {
                while i < n && bytes[i] != b'}' {
                    i += 1;
                }
                if i < n {
                    i += 1;
                }
            } else {
                while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
            }
            fill_tok(&mut out, s, i, SyntaxTokenKind::Key);
            continue;
        }
        if b.is_ascii_digit() {
            let s = i;
            i += 1;
            while i < n
                && (bytes[i].is_ascii_alphanumeric()
                    || bytes[i] == b'_'
                    || bytes[i] == b'.'
                    || (lang == EditorLang::Cpp
                        && bytes[i] == b'\''
                        && i + 1 < n
                        && bytes[i + 1].is_ascii_hexdigit()))
            {
                i += 1;
            }
            fill_tok(&mut out, s, i, SyntaxTokenKind::Number);
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let s = i;
            i += 1;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if is_lang_keyword(&line[s..i], lang) {
                fill_tok(&mut out, s, i, SyntaxTokenKind::Keyword);
            }
            continue;
        }
        if matches!(
            b,
            b'(' | b')'
                | b'{'
                | b'}'
                | b'['
                | b']'
                | b';'
                | b','
                | b'.'
                | b':'
                | b'='
                | b'+'
                | b'-'
                | b'*'
                | b'/'
                | b'!'
                | b'&'
                | b'|'
                | b'<'
                | b'>'
                | b'^'
                | b'%'
                | b'?'
        ) {
            out[i] = SyntaxTokenKind::Punct;
        }
        i += 1;
    }
    out
}

fn is_supported_text_file(name: &str) -> bool {
    let low = name.trim().to_ascii_lowercase();
    if low == "notes.txt" || low.ends_with("/notes.txt") {
        return true;
    }
    let ext = match low.rsplit('/').next().unwrap_or("").rsplit_once('.') {
        Some((_, e)) => e,
        None => return false,
    };
    matches!(
        ext,
        "txt" | "md"
            | "c"
            | "h"
            | "cpp"
            | "cc"
            | "cxx"
            | "hpp"
            | "hh"
            | "hxx"
            | "rs"
            | "js"
            | "ts"
            | "py"
            | "json"
            | "toml"
            | "cfg"
            | "conf"
            | "ini"
            | "sh"
            | "html"
            | "htm"
            | "css"
            | "log"
    )
}

#[inline]
fn editor_font_metrics(font_scale: u8) -> (u16, usize) {
    match font_scale {
        0 => (11, 13),
        2 => (15, 19),
        _ => (13, 15),
    }
}

#[inline]
fn editor_char_width(ch: char, font_scale: u8) -> usize {
    let (px, _) = editor_font_metrics(font_scale);
    if ttf::info().is_some() || ttf::has_cjk_ttf() {
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        ttf::text_width_px(s, px).max(1)
    } else {
        font::char_width(ch)
    }
}

#[inline]
fn editor_text_width(s: &str, font_scale: u8) -> usize {
    let (px, _) = editor_font_metrics(font_scale);
    if ttf::info().is_some() || ttf::has_cjk_ttf() {
        ttf::text_width_px(s, px)
    } else {
        font::text_width(s)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WordCharClass {
    AsciiWord,
    Cjk,
    Space,
    Other,
}

#[inline]
fn classify_word_char(ch: char) -> WordCharClass {
    let code = ch as u32;
    if ch.is_ascii_alphanumeric() || ch == '_' {
        WordCharClass::AsciiWord
    } else if (0x4E00..=0x9FFF).contains(&code)
        || (0x3400..=0x4DBF).contains(&code)
        || (0x3040..=0x30FF).contains(&code)
    {
        WordCharClass::Cjk
    } else if ch == ' ' || ch == '\t' {
        WordCharClass::Space
    } else {
        WordCharClass::Other
    }
}

fn word_range_at(text: &str, pos: usize) -> (usize, usize) {
    if text.is_empty() {
        return (0, 0);
    }
    let mut p = clamp_char_boundary(text, pos);
    if p >= text.len() || text[p..].starts_with('\n') {
        if p == 0 {
            return (0, 0);
        }
        let prev = prev_char_boundary(text, p);
        if text[prev..].starts_with('\n') {
            return (p, p);
        }
        p = prev;
    }
    let Some(ch) = text[p..].chars().next() else {
        return (p, p);
    };
    if ch == '\n' {
        return (p, p);
    }
    let cls = classify_word_char(ch);
    let mut start = p;
    let mut end = p + ch.len_utf8();
    if cls == WordCharClass::Other {
        return (start, end);
    }
    while start > 0 {
        let prev = prev_char_boundary(text, start);
        if let Some(pch) = text[prev..start].chars().next() {
            if pch != '\n' && classify_word_char(pch) == cls {
                start = prev;
                continue;
            }
        }
        break;
    }
    while end < text.len() {
        if let Some(nch) = text[end..].chars().next() {
            if nch != '\n' && classify_word_char(nch) == cls {
                end += nch.len_utf8();
                continue;
            }
        }
        break;
    }
    (start, end)
}

struct EditorDocTab {
    filename: String,
    read_only: bool,
    text: String,
    cursor_pos: usize,
    sel_anchor: Option<usize>,
    select_all: bool,
    mode: NotepadMode,
    scroll_row: usize,
    dirty: bool,
    undo_stack: Vec<(String, usize)>,
    redo_stack: Vec<(String, usize)>,
    status: &'static str,
}

impl EditorDocTab {
    fn empty() -> Self {
        Self {
            filename: String::new(),
            read_only: false,
            text: String::new(),
            cursor_pos: 0,
            sel_anchor: None,
            select_all: false,
            mode: NotepadMode::Edit,
            scroll_row: 0,
            dirty: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            status: "Ready",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NotepadMode {
    Edit,
    Preview,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NotepadFindFocus {
    None,
    Find,
    Replace,
}

#[derive(Clone, PartialEq, Eq)]
enum PendingNoteAction {
    NewDoc,
    OpenFile(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MdLineKind<'a> {
    Blank,
    Rule,
    H1(&'a str),
    H2(&'a str),
    H3(&'a str),
    Check(bool, &'a str),
    Bullet(&'a str),
    Quote(&'a str),
    CodeFence,
    CodeLine(&'a str),
    Body(&'a str),
}

struct WrappedRow {
    line_no: usize,
    is_first: bool,
    byte_start: usize,
    byte_end: usize,
}

struct NotepadBtn {
    x: usize,
    w: usize,
}

impl NotepadBtn {
    #[inline]
    fn contains(&self, mx: usize) -> bool {
        mx >= self.x && mx < self.x.saturating_add(self.w)
    }
}

struct NotepadToolbarLayout {
    by: usize,
    bh: usize,
    name_x: usize,
    name_w: usize,
    btn_notes: NotepadBtn,
    btn_new: NotepadBtn,
    btn_open: NotepadBtn,
    btn_save: NotepadBtn,
    btn_save_as: NotepadBtn,
    btn_md: NotepadBtn,
    btn_pdf: NotepadBtn,
    btn_find: NotepadBtn,
    buttons_end_x: usize,
}

struct TabBarLayout {
    ty: usize,
    tab_w: usize,
    gap: usize,
    start_x: usize,
    plus_btn: NotepadBtn,
}

struct FilePickerRect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    filter_y: usize,
    list_y: usize,
    row_h: usize,
    max_rows: usize,
    close_x: usize,
    close_y: usize,
}

struct FindBarLayout {
    fy: usize,
    input_x: usize,
    input_y: usize,
    input_w: usize,
    input_h: usize,
    btn_case: NotepadBtn,
    count_x: usize,
    count_w: usize,
    btn_prev: NotepadBtn,
    btn_next: NotepadBtn,
    btn_close: NotepadBtn,
    btn_y: usize,
    btn_h: usize,
    rep_y: usize,
    rep_input_x: usize,
    rep_input_w: usize,
    btn_rep: NotepadBtn,
    btn_all: NotepadBtn,
}

struct StatusBarLayout {
    sy: usize,
    wrap_x: usize,
    wrap_w: usize,
    show_wrap_btn: bool,
    ln_x: usize,
    ln_w: usize,
    show_ln_btn: bool,
    meta_x: usize,
    meta_w: usize,
    show_meta: bool,
}

struct CodeBarLayout {
    btn_run: NotepadBtn,
    pill_tc: NotepadBtn,
    btn_console: NotepadBtn,
    btn_dup: NotepadBtn,
    btn_zoom_out: NotepadBtn,
    btn_zoom_in: NotepadBtn,
    end_x: usize,
}

fn compute_code_bar(fx: usize, fw: usize) -> CodeBarLayout {
    let compact = fw < 360;
    let run_w = if compact { 46usize } else { 66usize };
    let tc_w = if compact { 52usize } else { 64usize };
    let con_w = if compact { 38usize } else { 54usize };
    let dup_w = 28usize;
    let zm_w = 22usize;
    let gap = if compact { 4usize } else { 5usize };

    let mut x = fx + 8;
    let btn_run = NotepadBtn { x, w: run_w };
    x += run_w + gap;
    let pill_tc = NotepadBtn { x, w: tc_w };
    x += tc_w + gap;
    let btn_console = NotepadBtn { x, w: con_w };
    x += con_w + gap;
    let btn_dup = NotepadBtn { x, w: dup_w };
    x += dup_w + 4;
    let btn_zoom_out = NotepadBtn { x, w: zm_w };
    x += zm_w + 4;
    let btn_zoom_in = NotepadBtn { x, w: zm_w };
    let end_x = x + zm_w;

    CodeBarLayout {
        btn_run,
        pill_tc,
        btn_console,
        btn_dup,
        btn_zoom_out,
        btn_zoom_in,
        end_x,
    }
}

#[inline]
fn clamp_char_boundary(s: &str, pos: usize) -> usize {
    let mut p = pos.min(s.len());
    while p > 0 && !s.is_char_boundary(p) {
        p -= 1;
    }
    p
}

#[inline]
fn prev_char_boundary(s: &str, pos: usize) -> usize {
    let p = clamp_char_boundary(s, pos);
    if p == 0 {
        return 0;
    }
    let mut prev = p - 1;
    while prev > 0 && !s.is_char_boundary(prev) {
        prev -= 1;
    }
    prev
}

#[inline]
fn next_char_boundary(s: &str, pos: usize) -> usize {
    let p = clamp_char_boundary(s, pos);
    if p >= s.len() {
        return s.len();
    }
    let mut next = p + 1;
    while next < s.len() && !s.is_char_boundary(next) {
        next += 1;
    }
    next
}

fn line_bounds(s: &str, pos: usize) -> (usize, usize) {
    let p = clamp_char_boundary(s, pos);
    let start = s[..p].rfind('\n').map_or(0, |idx| idx + 1);
    let end = s[p..].find('\n').map_or(s.len(), |rel| p + rel);
    (start, end)
}

fn cursor_line_col(s: &str, pos: usize) -> (usize, usize) {
    let p = clamp_char_boundary(s, pos);
    let before = &s[..p];
    let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
    let ls = before.rfind('\n').map_or(0, |idx| idx + 1);
    let col = before[ls..].chars().count() + 1;
    (line, col)
}

fn count_words(s: &str) -> usize {
    let mut words = 0usize;
    let mut in_word = false;
    for ch in s.chars() {
        let code = ch as u32;
        if (0x4E00..=0x9FFF).contains(&code) {
            if in_word {
                words += 1;
                in_word = false;
            }
            words += 1;
        } else if ch.is_whitespace() {
            if in_word {
                words += 1;
                in_word = false;
            }
        } else {
            in_word = true;
        }
    }
    if in_word {
        words += 1;
    }
    words
}

fn wrap_editor_lines(
    text: &str,
    max_text_w: usize,
    word_wrap: bool,
    font_scale: u8,
) -> Vec<WrappedRow> {
    let mut rows: Vec<WrappedRow> = Vec::new();
    let mut line_no = 1usize;
    let mut is_first = true;
    let mut row_start = 0usize;
    let mut cur_w = 0usize;
    for (bidx, ch) in text.char_indices() {
        if ch == '\n' {
            rows.push(WrappedRow {
                line_no,
                is_first,
                byte_start: row_start,
                byte_end: bidx,
            });
            line_no += 1;
            is_first = true;
            row_start = bidx + 1;
            cur_w = 0;
        } else if word_wrap {
            let cw_px = editor_char_width(ch, font_scale);
            if cur_w.saturating_add(cw_px) > max_text_w && bidx > row_start {
                rows.push(WrappedRow {
                    line_no,
                    is_first,
                    byte_start: row_start,
                    byte_end: bidx,
                });
                is_first = false;
                row_start = bidx;
                cur_w = cw_px;
            } else {
                cur_w = cur_w.saturating_add(cw_px);
            }
        }
    }
    rows.push(WrappedRow {
        line_no,
        is_first,
        byte_start: row_start,
        byte_end: text.len(),
    });
    rows
}

fn find_cursor_row_x(
    text: &str,
    rows: &[WrappedRow],
    cursor_pos: usize,
    font_scale: u8,
) -> (usize, usize) {
    let cp = clamp_char_boundary(text, cursor_pos);
    for (idx, row) in rows.iter().enumerate() {
        if cp >= row.byte_start && cp <= row.byte_end {
            if cp == row.byte_end {
                if let Some(next) = rows.get(idx + 1) {
                    if !next.is_first && next.byte_start == cp {
                        continue;
                    }
                }
            }
            let x_px = editor_text_width(&text[row.byte_start..cp], font_scale);
            return (idx, x_px);
        }
    }
    let last_idx = rows.len().saturating_sub(1);
    let last_x = rows
        .get(last_idx)
        .map_or(0, |r| editor_text_width(&text[r.byte_start..r.byte_end], font_scale));
    (last_idx, last_x)
}

fn compute_edit_viewport(
    text: &str,
    cursor_pos: usize,
    max_text_w: usize,
    max_rows: usize,
    scroll_row: usize,
    follow_cursor: bool,
    word_wrap: bool,
    font_scale: u8,
) -> (Vec<WrappedRow>, usize, usize, usize) {
    let rows = wrap_editor_lines(text, max_text_w, word_wrap, font_scale);
    let (cur_row, cur_x) = find_cursor_row_x(text, &rows, cursor_pos, font_scale);
    let max_skip = rows.len().saturating_sub(max_rows);
    let mut skip = scroll_row.min(max_skip);
    if follow_cursor && max_rows > 0 {
        if cur_row < skip {
            skip = cur_row;
        } else if cur_row >= skip + max_rows {
            skip = cur_row + 1 - max_rows;
        }
    }
    (rows, skip, cur_row, cur_x)
}

fn find_all_matches_ex(haystack: &str, needle: &str, case_sensitive: bool) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if needle.is_empty() || haystack.is_empty() {
        return out;
    }
    let needle_chars: Vec<char> = if case_sensitive {
        needle.chars().collect()
    } else {
        needle.chars().map(|c| c.to_ascii_lowercase()).collect()
    };
    let nlen = needle_chars.len();
    let hay: Vec<(usize, char)> = haystack.char_indices().collect();
    if hay.len() < nlen {
        return out;
    }
    let mut i = 0usize;
    while i + nlen <= hay.len() {
        let mut matched = true;
        for k in 0..nlen {
            let hc = if case_sensitive {
                hay[i + k].1
            } else {
                hay[i + k].1.to_ascii_lowercase()
            };
            if hc != needle_chars[k] {
                matched = false;
                break;
            }
        }
        if matched {
            let start = hay[i].0;
            let end = if i + nlen < hay.len() {
                hay[i + nlen].0
            } else {
                haystack.len()
            };
            out.push((start, end));
            i += nlen;
        } else {
            i += 1;
        }
    }
    out
}

fn find_all_matches(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    find_all_matches_ex(haystack, needle, false)
}

fn is_horizontal_rule(line: &str) -> bool {
    let t = line.trim();
    if t.len() < 3 {
        return false;
    }
    let mut first: Option<char> = None;
    for ch in t.chars() {
        if ch != '-' && ch != '*' && ch != '_' {
            return false;
        }
        match first {
            None => first = Some(ch),
            Some(f) if f != ch => return false,
            _ => {}
        }
    }
    true
}

fn parse_markdown_lines(text: &str) -> Vec<MdLineKind<'_>> {
    let mut out = Vec::new();
    let mut in_code = false;
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            in_code = !in_code;
            out.push(MdLineKind::CodeFence);
            continue;
        }
        if in_code {
            out.push(MdLineKind::CodeLine(line));
            continue;
        }
        if trimmed.is_empty() {
            out.push(MdLineKind::Blank);
        } else if is_horizontal_rule(trimmed) {
            out.push(MdLineKind::Rule);
        } else if let Some(rest) = line.strip_prefix("### ") {
            out.push(MdLineKind::H3(rest));
        } else if let Some(rest) = line.strip_prefix("## ") {
            out.push(MdLineKind::H2(rest));
        } else if let Some(rest) = line.strip_prefix("# ") {
            out.push(MdLineKind::H1(rest));
        } else if let Some(rest) = line.strip_prefix("- [ ] ").or_else(|| line.strip_prefix("* [ ] ")) {
            out.push(MdLineKind::Check(false, rest));
        } else if let Some(rest) = line
            .strip_prefix("- [x] ")
            .or_else(|| line.strip_prefix("- [X] "))
            .or_else(|| line.strip_prefix("* [x] "))
            .or_else(|| line.strip_prefix("* [X] "))
        {
            out.push(MdLineKind::Check(true, rest));
        } else if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
            out.push(MdLineKind::Bullet(rest));
        } else if let Some(rest) = line.strip_prefix("> ") {
            out.push(MdLineKind::Quote(rest));
        } else {
            out.push(MdLineKind::Body(line));
        }
    }
    out
}

fn compute_notepad_toolbar(ox: usize, oy: usize, cw: usize) -> NotepadToolbarLayout {
    let by = oy + 5;
    let bh = 18;
    let (widths, gap, name_x, name_w, bx_start) = if cw >= 540 {
        let w = [44usize, 34, 38, 38, 52, 28, 30, 38];
        let total: usize = w.iter().sum::<usize>() + 4 * 7;
        let nw = cw.saturating_sub(total + 76).clamp(56, 128);
        (w, 4usize, ox + 8, nw, ox + 8 + nw + 8)
    } else if cw >= 440 {
        let w = [42usize, 30, 36, 36, 50, 26, 28, 36];
        let total: usize = w.iter().sum::<usize>() + 3 * 7;
        let nw = cw.saturating_sub(total + 64).clamp(44, 96);
        (w, 3usize, ox + 6, nw, ox + 6 + nw + 6)
    } else if cw >= 350 {
        let w = [38usize, 28, 34, 34, 48, 24, 26, 34];
        let total: usize = w.iter().sum::<usize>() + 2 * 7;
        if cw >= 390 {
            let nw = cw.saturating_sub(total + 18).clamp(24, 60);
            (w, 2usize, ox + 6, nw, ox + 6 + nw + 6)
        } else {
            (w, 2usize, ox, 0usize, ox + 6)
        }
    } else {
        let w = [34usize, 26, 30, 30, 36, 22, 24, 30];
        (w, 2usize, ox, 0usize, ox + 4)
    };

    let mut x = bx_start;
    let btn_notes = NotepadBtn { x, w: widths[0] };
    x += widths[0] + gap;
    let btn_new = NotepadBtn { x, w: widths[1] };
    x += widths[1] + gap;
    let btn_open = NotepadBtn { x, w: widths[2] };
    x += widths[2] + gap;
    let btn_save = NotepadBtn { x, w: widths[3] };
    x += widths[3] + gap;
    let btn_save_as = NotepadBtn { x, w: widths[4] };
    x += widths[4] + gap;
    let btn_md = NotepadBtn { x, w: widths[5] };
    x += widths[5] + gap;
    let btn_pdf = NotepadBtn { x, w: widths[6] };
    x += widths[6] + gap;
    let btn_find = NotepadBtn { x, w: widths[7] };
    let buttons_end_x = x + widths[7];

    NotepadToolbarLayout {
        by,
        bh,
        name_x,
        name_w,
        btn_notes,
        btn_new,
        btn_open,
        btn_save,
        btn_save_as,
        btn_md,
        btn_pdf,
        btn_find,
        buttons_end_x,
    }
}

fn compute_tab_bar(ox: usize, oy: usize, cw: usize, tab_count: usize) -> TabBarLayout {
    let ty = oy + TOOLBAR_H;
    let n = tab_count.clamp(1, MAX_EDITOR_TABS);
    let gap = 3usize;
    let plus_w = 20usize;
    let start_x = ox + 6;
    let avail = cw.saturating_sub(12 + plus_w + 4);
    let tab_w = (avail.saturating_sub(gap * n.saturating_sub(1)) / n).clamp(48, 148);
    let plus_x = start_x + n * tab_w + n.saturating_sub(1) * gap + 4;
    TabBarLayout {
        ty,
        tab_w,
        gap,
        start_x,
        plus_btn: NotepadBtn {
            x: plus_x.min(ox + cw.saturating_sub(plus_w + 4)),
            w: plus_w,
        },
    }
}

fn compute_file_picker_rect(ox: usize, oy: usize, cw: usize, ch: usize) -> FilePickerRect {
    let top_chrome = TOOLBAR_H + NOTEPAD_TAB_BAR_H;
    let usable_h = ch.saturating_sub(top_chrome + NOTEPAD_STATUS_BAR_H + 16);
    let w = cw.saturating_sub(32).clamp(200, 420);
    let h = usable_h.clamp(124, 260);
    let x = ox + cw.saturating_sub(w) / 2;
    let y = oy + top_chrome + 8;
    let filter_y = y + 26;
    let list_y = filter_y + 26;
    let row_h = 22usize;
    let max_rows = (y + h).saturating_sub(list_y + 8) / row_h;
    FilePickerRect {
        x,
        y,
        w,
        h,
        filter_y,
        list_y,
        row_h,
        max_rows: max_rows.max(1),
        close_x: x + w.saturating_sub(24),
        close_y: y + 5,
    }
}

fn compute_find_bar(ox: usize, oy: usize, cw: usize) -> FindBarLayout {
    let fy = oy + TOOLBAR_H + NOTEPAD_TAB_BAR_H;
    let btn_h = 16usize;
    let btn_y = fy + 3;
    let close_x = ox.saturating_add(cw.saturating_sub(24));
    let next_x = close_x.saturating_sub(22);
    let prev_x = next_x.saturating_sub(22);
    let case_w = 24usize;
    let case_x = prev_x.saturating_sub(case_w + 3);
    let count_w = if cw >= 310 { 38usize } else { 0usize };
    let count_x = case_x.saturating_sub(count_w + 4);
    let input_x = ox + 6;
    let input_w = count_x.saturating_sub(input_x + 5).max(24);

    let rep_y = fy + 23;
    let all_w = 34usize;
    let rep_w = 34usize;
    let all_x = ox.saturating_add(cw.saturating_sub(all_w + 6));
    let rep_x = all_x.saturating_sub(rep_w + 4);
    let rep_input_x = ox + 6;
    let rep_input_w = rep_x.saturating_sub(rep_input_x + 6).max(24);

    FindBarLayout {
        fy,
        input_x,
        input_y: fy + 2,
        input_w,
        input_h: 18,
        btn_case: NotepadBtn { x: case_x, w: case_w },
        count_x,
        count_w,
        btn_prev: NotepadBtn { x: prev_x, w: 20 },
        btn_next: NotepadBtn { x: next_x, w: 20 },
        btn_close: NotepadBtn { x: close_x, w: 20 },
        btn_y,
        btn_h,
        rep_y,
        rep_input_x,
        rep_input_w,
        btn_rep: NotepadBtn { x: rep_x, w: rep_w },
        btn_all: NotepadBtn { x: all_x, w: all_w },
    }
}

fn compute_status_bar(ox: usize, oy: usize, cw: usize, ch: usize) -> StatusBarLayout {
    let sy = oy + ch.saturating_sub(NOTEPAD_STATUS_BAR_H);
    let mode_reserve = 58usize;
    let show_meta = cw >= 420;
    let meta_w = if cw >= 520 { 132usize } else { 112usize };
    let meta_x = ox + cw.saturating_sub(mode_reserve + meta_w + 8);
    let ln_w = 24usize;
    let show_ln_btn = cw >= 220;
    let right_anchor = if show_meta {
        meta_x.saturating_sub(6)
    } else {
        ox + cw.saturating_sub(mode_reserve + 6)
    };
    let ln_x = right_anchor.saturating_sub(ln_w);
    let wrap_w = 36usize;
    let show_wrap_btn = cw >= 270;
    let wrap_x = ln_x.saturating_sub(wrap_w + 4);
    StatusBarLayout {
        sy,
        wrap_x,
        wrap_w,
        show_wrap_btn,
        ln_x,
        ln_w,
        show_ln_btn,
        meta_x,
        meta_w,
        show_meta,
    }
}

fn pdf_export_path(filename: &str) -> String {
    let base = filename.rsplit('/').next().unwrap_or(filename).trim();
    let stem = match base.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => base,
    };
    let safe = if stem.is_empty() { "document" } else { stem };
    format!("home/wmos/Documents/{}.pdf", safe)
}

fn push_pdf_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\t' => out.push_str("  "),
            '\r' => {}
            c if (0x20..=0x7E).contains(&(c as u32)) => out.push(c),
            _ => out.push('?'),
        }
    }
}

fn wrap_pdf_line(s: &str, max_chars: usize) -> Vec<String> {
    if max_chars == 0 || s.is_empty() {
        return alloc::vec![String::new()];
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut cur_len = 0usize;
    let mut last_space: Option<usize> = None;
    for ch in s.chars() {
        let piece = if ch == '\t' { "  " } else { "" };
        if ch == '\t' {
            if cur_len + 2 > max_chars && !cur.is_empty() {
                out.push(cur);
                cur = String::new();
                cur_len = 0;
            }
            cur.push_str(piece);
            cur_len += 2;
            last_space = Some(cur.len());
            continue;
        }
        let safe_ch = if (0x20..=0x7E).contains(&(ch as u32)) {
            ch
        } else {
            '?'
        };
        if cur_len >= max_chars {
            if let Some(sp_idx) = last_space {
                let tail = String::from(cur[sp_idx..].trim_start());
                let head = String::from(cur[..sp_idx].trim_end());
                out.push(head);
                cur = tail;
                cur_len = cur.chars().count();
                last_space = None;
            } else {
                out.push(cur);
                cur = String::new();
                cur_len = 0;
            }
        }
        cur.push(safe_ch);
        cur_len += 1;
        if safe_ch == ' ' {
            last_space = Some(cur.len());
        }
    }
    out.push(cur);
    out
}

/// Generates a self-contained, valid `%PDF-1.4` byte buffer using pure integer layout math.
pub fn export_text_to_pdf_bytes(title: &str, body: &str) -> Vec<u8> {
    const PAGE_W: i32 = 612;
    const PAGE_H: i32 = 792;
    const MARGIN_L: i32 = 54;
    const MARGIN_R: i32 = 558;
    const TOP_Y: i32 = 738;
    const BOTTOM_Y: i32 = 68;

    let mut pages: Vec<String> = Vec::new();
    let mut cur_stream = String::new();
    let mut y = TOP_Y;

    let push_text = |stream: &mut String, font_key: &str, size: i32, x: i32, py: i32, text: &str| {
        stream.push_str("BT ");
        stream.push_str(font_key);
        stream.push_str(&format!(" {} Tf 1 0 0 1 {} {} Tm (", size, x, py));
        push_pdf_escaped(stream, text);
        stream.push_str(") Tj ET\n");
    };

    let finish_page = |pages: &mut Vec<String>, stream: &mut String, new_y: &mut i32| {
        let mut done = String::new();
        core::mem::swap(&mut done, stream);
        pages.push(done);
        *new_y = TOP_Y;
    };

    let clean_title = title.trim();
    if !clean_title.is_empty() {
        for wl in wrap_pdf_line(clean_title, 54) {
            push_text(&mut cur_stream, "/F2", 16, MARGIN_L, y, &wl);
            y -= 20;
        }
        cur_stream.push_str(&format!(
            "0.7 w {} {} m {} {} l S\n",
            MARGIN_L,
            y + 12,
            MARGIN_R,
            y + 12
        ));
        y -= 8;
    }

    for kind in parse_markdown_lines(body) {
        match kind {
            MdLineKind::CodeFence => {
                y -= 4;
            }
            MdLineKind::Blank => {
                y -= 8;
                if y < BOTTOM_Y {
                    finish_page(&mut pages, &mut cur_stream, &mut y);
                }
            }
            MdLineKind::Rule => {
                if y < BOTTOM_Y + 12 {
                    finish_page(&mut pages, &mut cur_stream, &mut y);
                }
                cur_stream.push_str(&format!(
                    "0.6 w {} {} m {} {} l S\n",
                    MARGIN_L,
                    y + 4,
                    MARGIN_R,
                    y + 4
                ));
                y -= 12;
            }
            MdLineKind::H1(t) => {
                for wl in wrap_pdf_line(t, 54) {
                    if y < BOTTOM_Y + 18 {
                        finish_page(&mut pages, &mut cur_stream, &mut y);
                    }
                    push_text(&mut cur_stream, "/F2", 15, MARGIN_L, y, &wl);
                    y -= 19;
                }
                cur_stream.push_str(&format!(
                    "0.5 w {} {} m {} {} l S\n",
                    MARGIN_L,
                    y + 13,
                    MARGIN_R,
                    y + 13
                ));
                y -= 4;
            }
            MdLineKind::H2(t) => {
                for wl in wrap_pdf_line(t, 64) {
                    if y < BOTTOM_Y + 16 {
                        finish_page(&mut pages, &mut cur_stream, &mut y);
                    }
                    push_text(&mut cur_stream, "/F2", 13, MARGIN_L, y, &wl);
                    y -= 17;
                }
            }
            MdLineKind::H3(t) => {
                for wl in wrap_pdf_line(t, 70) {
                    if y < BOTTOM_Y + 14 {
                        finish_page(&mut pages, &mut cur_stream, &mut y);
                    }
                    push_text(&mut cur_stream, "/F2", 12, MARGIN_L, y, &wl);
                    y -= 15;
                }
            }
            MdLineKind::Check(done, t) => {
                let wrapped = wrap_pdf_line(t, 74);
                for (idx, wl) in wrapped.iter().enumerate() {
                    if y < BOTTOM_Y + 12 {
                        finish_page(&mut pages, &mut cur_stream, &mut y);
                    }
                    if idx == 0 {
                        push_text(
                            &mut cur_stream,
                            "/F2",
                            11,
                            MARGIN_L + 4,
                            y,
                            if done { "[x]" } else { "[ ]" },
                        );
                    }
                    push_text(&mut cur_stream, "/F1", 11, MARGIN_L + 24, y, wl);
                    y -= 14;
                }
            }
            MdLineKind::Bullet(t) => {
                let wrapped = wrap_pdf_line(t, 78);
                for (idx, wl) in wrapped.iter().enumerate() {
                    if y < BOTTOM_Y + 12 {
                        finish_page(&mut pages, &mut cur_stream, &mut y);
                    }
                    if idx == 0 {
                        push_text(&mut cur_stream, "/F2", 11, MARGIN_L + 4, y, "-");
                    }
                    push_text(&mut cur_stream, "/F1", 11, MARGIN_L + 14, y, wl);
                    y -= 14;
                }
            }
            MdLineKind::Quote(t) => {
                for wl in wrap_pdf_line(t, 78) {
                    if y < BOTTOM_Y + 12 {
                        finish_page(&mut pages, &mut cur_stream, &mut y);
                    }
                    cur_stream.push_str(&format!(
                        "1.5 w {} {} m {} {} l S\n",
                        MARGIN_L + 4,
                        y - 2,
                        MARGIN_L + 4,
                        y + 10
                    ));
                    push_text(&mut cur_stream, "/F1", 11, MARGIN_L + 14, y, &wl);
                    y -= 14;
                }
            }
            MdLineKind::CodeLine(t) => {
                for wl in wrap_pdf_line(t, 76) {
                    if y < BOTTOM_Y + 12 {
                        finish_page(&mut pages, &mut cur_stream, &mut y);
                    }
                    push_text(&mut cur_stream, "/F3", 10, MARGIN_L + 10, y, &wl);
                    y -= 13;
                }
            }
            MdLineKind::Body(t) => {
                for wl in wrap_pdf_line(t, 82) {
                    if y < BOTTOM_Y + 12 {
                        finish_page(&mut pages, &mut cur_stream, &mut y);
                    }
                    push_text(&mut cur_stream, "/F1", 11, MARGIN_L, y, &wl);
                    y -= 14;
                }
            }
        }
    }

    if !cur_stream.is_empty() || pages.is_empty() {
        pages.push(cur_stream);
    }

    let page_count = pages.len();
    for (pidx, stream) in pages.iter_mut().enumerate() {
        let footer = format!("WMOS Document  |  Page {} / {}", pidx + 1, page_count);
        push_text(stream, "/F1", 9, MARGIN_L, 36, &footer);
    }

    let total_objs = 5 + page_count * 2;
    let mut offsets = alloc::vec![0usize; total_objs + 1];
    let mut out: Vec<u8> = Vec::with_capacity(1024 + body.len() * 2);

    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut kids = String::new();
    for p in 0..page_count {
        if p > 0 {
            kids.push(' ');
        }
        let page_obj = 7 + p * 2;
        kids.push_str(&format!("{} 0 R", page_obj));
    }

    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets[2] = out.len();
    out.extend_from_slice(
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [ {} ] /Count {} >>\nendobj\n",
            kids, page_count
        )
        .as_bytes(),
    );

    offsets[3] = out.len();
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    offsets[4] = out.len();
    out.extend_from_slice(
        b"4 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    offsets[5] = out.len();
    out.extend_from_slice(
        b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>\nendobj\n",
    );

    for (p, stream) in pages.iter().enumerate() {
        let content_id = 6 + p * 2;
        let page_id = 7 + p * 2;
        offsets[content_id] = out.len();
        out.extend_from_slice(
            format!(
                "{} 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
                content_id,
                stream.len(),
                stream
            )
            .as_bytes(),
        );

        offsets[page_id] = out.len();
        out.extend_from_slice(
            format!(
                "{} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Resources << /Font << /F1 3 0 R /F2 4 0 R /F3 5 0 R >> >> /Contents {} 0 R >>\nendobj\n",
                page_id, PAGE_W, PAGE_H, content_id
            )
            .as_bytes(),
        );
    }

    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", total_objs + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..] {
        out.extend_from_slice(format!("{:010} 00000 n \n", off).as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
            total_objs + 1,
            xref_offset
        )
        .as_bytes(),
    );
    out
}

fn draw_md_inline(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    max_w: usize,
    text: &str,
    base_fg: Color,
    bold_base: bool,
    find_query: &str,
    case_sensitive: bool,
) {
    let matches = if !find_query.is_empty() {
        find_all_matches_ex(text, find_query, case_sensitive)
    } else {
        Vec::new()
    };
    let mut cx = x;
    let limit = x.saturating_add(max_w);
    let mut in_code = false;
    let mut in_bold = bold_base;
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (bidx, ch) = chars[i];
        if !in_code && ch == '*' && i + 1 < chars.len() && chars[i + 1].1 == '*' {
            in_bold = !in_bold;
            i += 2;
            continue;
        }
        if ch == '`' {
            in_code = !in_code;
            i += 1;
            continue;
        }
        let cw = font::char_width(ch);
        if cx.saturating_add(cw) > limit {
            break;
        }
        let is_match = matches.iter().any(|&(ms, me)| bidx >= ms && bidx < me);
        let (fg, bg) = if is_match {
            (Color::rgb(16, 18, 24), Some(Color::rgb(186, 130, 32)))
        } else if in_code {
            (color::TERM_CYAN, Some(Color::rgb(24, 36, 56)))
        } else {
            (base_fg, None)
        };
        if let Some(bgc) = bg {
            fb.fill_rect(cx, y.saturating_sub(1), cw, 11, bgc);
        }
        fb.draw_char(cx, y, ch, fg, None);
        if in_bold && !in_code {
            fb.draw_char(cx.saturating_add(1), y, ch, fg, None);
        }
        cx = cx.saturating_add(cw);
        i += 1;
    }
}

const NOTEPAD_UNDO_CAP: usize = 32;

pub struct NotepadApp {
    filename: String,
    read_only: bool,
    text: String,
    cursor_pos: usize,
    sel_anchor: Option<usize>,
    select_all: bool,
    drag_selecting: bool,
    last_click_ticks: Option<u64>,
    last_click_pos: usize,
    untitled_seq: usize,
    mode: NotepadMode,
    show_line_nums: bool,
    word_wrap: bool,
    font_scale: u8,
    sidebar_open: bool,
    sidebar_scroll: usize,
    hover_sidebar: Option<usize>,
    find_open: bool,
    find_focus: bool,
    find_field: NotepadFindFocus,
    find_query: String,
    replace_query: String,
    find_case_sensitive: bool,
    find_match_idx: usize,
    file_picker_open: bool,
    file_picker_filter: String,
    file_picker_scroll: usize,
    file_picker_sel: usize,
    save_as_open: bool,
    save_as_input: String,
    goto_open: bool,
    goto_input: String,
    pending_action: Option<PendingNoteAction>,
    scroll_row: usize,
    follow_cursor: bool,
    dirty: bool,
    hover_scrollbar: bool,
    undo_stack: Vec<(String, usize)>,
    redo_stack: Vec<(String, usize)>,
    tabs: Vec<EditorDocTab>,
    active_tab: usize,
    build_console: CodeBuildConsole,
    status: &'static str,
}

impl NotepadApp {
    pub fn new() -> Self {
        let text = fs::read_to_string("notes.txt").unwrap_or_default();
        let cursor_pos = text.len();
        Self {
            filename: String::from("notes.txt"),
            read_only: false,
            text,
            cursor_pos,
            sel_anchor: None,
            select_all: false,
            drag_selecting: false,
            last_click_ticks: None,
            last_click_pos: 0,
            untitled_seq: 1,
            mode: NotepadMode::Edit,
            show_line_nums: true,
            word_wrap: true,
            font_scale: 1,
            sidebar_open: false,
            sidebar_scroll: 0,
            hover_sidebar: None,
            find_open: false,
            find_focus: false,
            find_field: NotepadFindFocus::None,
            find_query: String::new(),
            replace_query: String::new(),
            find_case_sensitive: false,
            find_match_idx: 0,
            file_picker_open: false,
            file_picker_filter: String::new(),
            file_picker_scroll: 0,
            file_picker_sel: 0,
            save_as_open: false,
            save_as_input: String::new(),
            goto_open: false,
            goto_input: String::new(),
            pending_action: None,
            scroll_row: 0,
            follow_cursor: true,
            dirty: false,
            hover_scrollbar: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            tabs: alloc::vec![EditorDocTab::empty()],
            active_tab: 0,
            build_console: CodeBuildConsole::new(),
            status: "Loaded",
        }
    }

    /// Returns `true` when the active buffer is a C or C++20 source/header file.
    pub fn is_code_buildable(&self) -> bool {
        EditorLang::from_filename(self.filename.as_str()).is_c_or_cpp()
    }

    /// Returns the short live toolchain status badge (`"G++ 13.3"` / `"GCC 13.3"` / `"TCC"`)
    /// and whether that backend is currently mounted and ready.
    pub fn active_toolchain_pill(&self) -> (&'static str, bool) {
        match EditorLang::from_filename(self.filename.as_str()) {
            EditorLang::Cpp => ("G++ 13.3", crate::user::gnu_gcc::is_real_gxx_available()),
            EditorLang::C => {
                if crate::user::gnu_gcc::is_real_gcc_available() {
                    ("GCC 13.3", true)
                } else {
                    ("TCC", crate::user::cc::is_available())
                }
            }
            _ => ("", false),
        }
    }

    #[allow(dead_code)]
    pub fn build_console(&self) -> &CodeBuildConsole {
        &self.build_console
    }

    #[allow(dead_code)]
    pub fn build_console_mut(&mut self) -> &mut CodeBuildConsole {
        &mut self.build_console
    }

    /// Jumps the editor cursor straight to a 1-based `(line, col)` coordinate.
    pub fn jump_to_line_col(&mut self, line_1based: usize, col_1based: usize) -> bool {
        if line_1based == 0 {
            return false;
        }
        let mut cur_line = 1usize;
        let mut line_start = 0usize;
        for (idx, b) in self.text.bytes().enumerate() {
            if cur_line == line_1based {
                break;
            }
            if b == b'\n' {
                cur_line += 1;
                line_start = idx + 1;
            }
        }
        let line_end = self.text[line_start..]
            .find('\n')
            .map_or(self.text.len(), |rel| line_start + rel);
        let target_col = col_1based.saturating_sub(1);
        let mut byte_pos = line_start;
        for (ci, (rel, _)) in self.text[line_start..line_end].char_indices().enumerate() {
            if ci == target_col {
                byte_pos = line_start + rel;
                break;
            }
            byte_pos = line_end;
        }
        if self.text[line_start..line_end].chars().count() <= target_col {
            byte_pos = line_end;
        }
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), byte_pos);
        self.clear_selection();
        self.mode = NotepadMode::Edit;
        self.follow_cursor = true;
        self.status = "Jumped";
        true
    }

    /// Saves the active buffer (or writes to `/tmp/scratch.cpp` / `/tmp/scratch.c` when untitled)
    /// and invokes GNU G++ 13.3 (`-std=c++20`), GNU GCC 13.3 (`-std=gnu11 -lm`), or TinyCC
    /// fallback, streaming compiler diagnostics & program stdout into `self.build_console`.
    pub fn build_and_run_active_file(&mut self) -> bool {
        let detected = EditorLang::from_filename(self.filename.as_str());
        let leaf_low = self
            .filename
            .rsplit('/')
            .next()
            .unwrap_or(self.filename.as_str())
            .trim()
            .to_ascii_lowercase();
        let is_untitled = self.filename.trim().is_empty() || leaf_low.starts_with("untitled");

        let build_lang = match detected {
            EditorLang::Cpp => EditorLang::Cpp,
            EditorLang::C => EditorLang::C,
            _ if is_untitled => {
                if self.text.contains("#include <iostream>")
                    || self.text.contains("std::")
                    || self.text.contains("namespace ")
                    || self.text.contains("constexpr ")
                {
                    EditorLang::Cpp
                } else {
                    EditorLang::C
                }
            }
            _ => {
                self.build_console.set_result(
                    "TinyCC",
                    self.filename.clone(),
                    1,
                    alloc::vec![String::from(
                        "Code Studio Run supports C (.c) and C++20 (.cpp/.cc/.cxx/.hpp) files."
                    )],
                );
                self.status = "Build Err";
                return false;
            }
        };

        let target_fs = if is_untitled || self.read_only || !detected.is_c_or_cpp() {
            let _ = fs::mkdir("tmp");
            if build_lang == EditorLang::Cpp {
                String::from("tmp/scratch.cpp")
            } else {
                String::from("tmp/scratch.c")
            }
        } else {
            String::from(self.filename.trim().trim_start_matches('/'))
        };

        if let Err(e) = fs::write(target_fs.as_str(), self.text.as_bytes()) {
            let badge = if build_lang == EditorLang::Cpp {
                "GNU G++ 13.3"
            } else if crate::user::gnu_gcc::is_real_gcc_available() {
                "GNU GCC 13.3"
            } else {
                "TinyCC"
            };
            self.build_console.set_result(
                badge,
                format!("/{}", target_fs),
                1,
                alloc::vec![format!("Failed to save buffer before build: {}", e)],
            );
            self.status = "Error";
            return false;
        }
        if !is_untitled && !self.read_only && detected.is_c_or_cpp() {
            self.dirty = false;
        }

        let abs_path = format!("/{}", target_fs);
        let cwd = abs_path
            .rsplit_once('/')
            .map(|(d, _)| if d.is_empty() { "/" } else { d })
            .unwrap_or("/");

        let mut lines: Vec<String> = Vec::new();
        let (compiler_badge, exit_code) = match build_lang {
            EditorLang::Cpp => {
                let badge = "GNU G++ 13.3";
                if !crate::user::gnu_gcc::is_real_gxx_available() {
                    lines.push(String::from(
                        "GNU G++ 13.3 toolchain (/opt/gcc/bin/g++) is not mounted.",
                    ));
                    lines.push(String::from(
                        "Mount WMOSGCC FAT32 disk at /opt/gcc to compile & run C++20 natively.",
                    ));
                    self.build_console
                        .set_result(badge, abs_path.clone(), 1, lines);
                    self.status = "No G++";
                    crate::serial_println!(
                        "[wmos] code_studio build target={} compiler={} exit=1 (unmounted)",
                        abs_path,
                        badge
                    );
                    return true;
                }
                let args = alloc::vec![
                    String::from("--run"),
                    String::from("-O2"),
                    String::from("-Wall"),
                    String::from("-std=c++20"),
                    abs_path.clone(),
                ];
                match crate::user::gnu_gcc::invoke_gxx(&args, cwd) {
                    Ok(res) => {
                        for ln in res.stdout.lines() {
                            if !ln.trim().is_empty() {
                                lines.push(String::from(ln));
                            }
                        }
                        let run_code = if let Some(exec) = res.run_exec {
                            for ln in exec.stdout.lines() {
                                lines.push(String::from(ln));
                            }
                            exec.exit_code
                        } else {
                            res.exit_code
                        };
                        lines.push(format!(
                            "[{} OK — exit={}, {} B ELF]",
                            badge, run_code, res.out_bytes
                        ));
                        (badge, run_code)
                    }
                    Err(err_msg) => {
                        for ln in err_msg.lines() {
                            if !ln.trim().is_empty() {
                                lines.push(String::from(ln));
                            }
                        }
                        if lines.is_empty() {
                            lines.push(String::from("g++ compilation failed"));
                        }
                        (badge, 1)
                    }
                }
            }
            _ => {
                if crate::user::gnu_gcc::is_real_gcc_available() {
                    let badge = "GNU GCC 13.3";
                    let args = alloc::vec![
                        String::from("--run"),
                        String::from("-O2"),
                        String::from("-Wall"),
                        String::from("-std=gnu11"),
                        abs_path.clone(),
                        String::from("-lm"),
                    ];
                    match crate::user::gnu_gcc::invoke_gcc(&args, cwd) {
                        Ok(res) => {
                            for ln in res.stdout.lines() {
                                if !ln.trim().is_empty() {
                                    lines.push(String::from(ln));
                                }
                            }
                            let run_code = if let Some(exec) = res.run_exec {
                                for ln in exec.stdout.lines() {
                                    lines.push(String::from(ln));
                                }
                                exec.exit_code
                            } else {
                                res.exit_code
                            };
                            lines.push(format!(
                                "[{} OK — exit={}, {} B ELF]",
                                badge, run_code, res.out_bytes
                            ));
                            (badge, run_code)
                        }
                        Err(err_msg) => {
                            for ln in err_msg.lines() {
                                if !ln.trim().is_empty() {
                                    lines.push(String::from(ln));
                                }
                            }
                            if lines.is_empty() {
                                lines.push(String::from("gcc compilation failed"));
                            }
                            (badge, 1)
                        }
                    }
                } else {
                    let badge = "TinyCC";
                    match crate::user::cc::compile_and_run(abs_path.as_str(), &[]) {
                        Ok(run_res) => {
                            for ln in run_res.exec.stdout.lines() {
                                lines.push(String::from(ln));
                            }
                            let run_code = run_res.exec.exit_code;
                            lines.push(format!(
                                "[{} OK — exit={}, {} B ELF]",
                                badge, run_code, run_res.elf_bytes
                            ));
                            (badge, run_code)
                        }
                        Err(err_msg) => {
                            for ln in err_msg.lines() {
                                if !ln.trim().is_empty() {
                                    lines.push(String::from(ln));
                                }
                            }
                            if lines.is_empty() {
                                lines.push(String::from("TinyCC compilation failed"));
                            }
                            (badge, 1)
                        }
                    }
                }
            }
        };

        self.build_console
            .set_result(compiler_badge, abs_path.clone(), exit_code, lines);
        if exit_code != 0 {
            if let Some(err_ln) = self.build_console.error_line {
                let err_col = self.build_console.error_col.unwrap_or(1);
                let _ = self.jump_to_line_col(err_ln, err_col);
            }
            self.status = if self.build_console.error_line.is_some() {
                "Build Err"
            } else {
                "Run Err"
            };
        } else {
            self.status = "Run OK";
        }
        crate::serial_println!(
            "[wmos] code_studio build target={} compiler={} exit={}",
            abs_path,
            compiler_badge,
            exit_code
        );
        true
    }

    fn tab_filename(&self, idx: usize) -> &str {
        if idx == self.active_tab {
            self.filename.as_str()
        } else if let Some(tab) = self.tabs.get(idx) {
            tab.filename.as_str()
        } else {
            ""
        }
    }

    fn tab_dirty(&self, idx: usize) -> bool {
        if idx == self.active_tab {
            self.dirty
        } else {
            self.tabs.get(idx).map_or(false, |t| t.dirty)
        }
    }

    fn stash_active_tab(&mut self) {
        if self.tabs.is_empty() {
            self.tabs.push(EditorDocTab::empty());
            self.active_tab = 0;
        }
        let idx = self.active_tab.min(self.tabs.len() - 1);
        let slot = &mut self.tabs[idx];
        slot.filename = core::mem::take(&mut self.filename);
        slot.read_only = self.read_only;
        slot.text = core::mem::take(&mut self.text);
        slot.cursor_pos = self.cursor_pos;
        slot.sel_anchor = self.sel_anchor;
        slot.select_all = self.select_all;
        slot.mode = self.mode;
        slot.scroll_row = self.scroll_row;
        slot.dirty = self.dirty;
        slot.undo_stack = core::mem::take(&mut self.undo_stack);
        slot.redo_stack = core::mem::take(&mut self.redo_stack);
        slot.status = self.status;
    }

    fn load_tab_from_slot(&mut self, idx: usize) {
        if self.tabs.is_empty() {
            return;
        }
        let target = idx.min(self.tabs.len() - 1);
        self.active_tab = target;
        let slot = core::mem::replace(&mut self.tabs[target], EditorDocTab::empty());
        self.filename = slot.filename;
        self.read_only = slot.read_only;
        self.text = slot.text;
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), slot.cursor_pos);
        self.sel_anchor = slot
            .sel_anchor
            .map(|a| clamp_char_boundary(self.text.as_str(), a));
        self.select_all = slot.select_all && !self.text.is_empty();
        self.mode = slot.mode;
        self.scroll_row = slot.scroll_row;
        self.dirty = slot.dirty;
        self.undo_stack = slot.undo_stack;
        self.redo_stack = slot.redo_stack;
        self.status = slot.status;
        self.drag_selecting = false;
        self.pending_action = None;
        self.find_match_idx = 0;
        self.follow_cursor = true;
        self.build_console.error_line = None;
        self.build_console.error_col = None;
    }

    fn switch_tab(&mut self, idx: usize) -> bool {
        if idx >= self.tabs.len() || idx == self.active_tab {
            return false;
        }
        self.stash_active_tab();
        self.load_tab_from_slot(idx);
        true
    }

    #[allow(dead_code)]
    pub fn has_multiple_tabs(&self) -> bool {
        self.tabs.len() > 1
    }

    #[allow(dead_code)]
    pub fn new_tab(&mut self) {
        if self.tabs.len() >= MAX_EDITOR_TABS {
            self.status = "Max tabs";
            return;
        }
        self.stash_active_tab();
        self.tabs.push(EditorDocTab::empty());
        self.active_tab = self.tabs.len() - 1;
        self.new_document();
    }

    #[allow(dead_code)]
    pub fn close_active_tab(&mut self) -> bool {
        if self.tabs.len() <= 1 {
            return false;
        }
        let idx = self.active_tab.min(self.tabs.len() - 1);
        self.tabs.remove(idx);
        let next = idx.min(self.tabs.len() - 1);
        self.load_tab_from_slot(next);
        true
    }

    fn close_tab_at(&mut self, idx: usize) -> bool {
        if self.tabs.len() <= 1 || idx >= self.tabs.len() {
            return false;
        }
        if idx == self.active_tab {
            return self.close_active_tab();
        }
        self.tabs.remove(idx);
        if idx < self.active_tab {
            self.active_tab -= 1;
        }
        true
    }

    fn selection_range(&self) -> Option<(usize, usize)> {
        if self.select_all && !self.text.is_empty() {
            return Some((0, self.text.len()));
        }
        let anchor = self.sel_anchor?;
        let a = clamp_char_boundary(self.text.as_str(), anchor);
        let c = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        if a != c {
            Some((a.min(c), a.max(c)))
        } else {
            None
        }
    }

    fn clear_selection(&mut self) {
        self.sel_anchor = None;
        self.select_all = false;
    }

    fn delete_selection_if_any(&mut self) -> bool {
        if let Some((start, end)) = self.selection_range() {
            self.text.drain(start..end);
            self.cursor_pos = start;
            self.clear_selection();
            true
        } else {
            false
        }
    }

    pub fn open_file(&mut self, name: &str) {
        let clean = name.trim().trim_start_matches('/');
        if let Some(existing) = (0..self.tabs.len())
            .find(|&i| i != self.active_tab && self.tab_filename(i) == clean)
        {
            self.switch_tab(existing);
            self.file_picker_open = false;
            self.save_as_open = false;
            self.goto_open = false;
            return;
        }
        if self.filename != clean {
            let leaf_low = self
                .filename
                .rsplit('/')
                .next()
                .unwrap_or(self.filename.as_str())
                .to_ascii_lowercase();
            let is_blank_reusable = !self.dirty
                && self.text.is_empty()
                && (leaf_low == "notes.txt" || leaf_low.starts_with("untitled"));
            if !is_blank_reusable && self.tabs.len() < MAX_EDITOR_TABS {
                self.stash_active_tab();
                self.tabs.push(EditorDocTab::empty());
                self.active_tab = self.tabs.len() - 1;
            }
        }
        self.filename = String::from(clean);
        self.read_only = is_disk_readonly_path(clean);
        self.text = fs::read_to_string(clean).unwrap_or_default();
        self.cursor_pos = 0;
        self.sel_anchor = None;
        self.select_all = false;
        self.drag_selecting = false;
        self.mode = NotepadMode::Edit;
        self.find_open = false;
        self.find_focus = false;
        self.find_field = NotepadFindFocus::None;
        self.find_match_idx = 0;
        self.file_picker_open = false;
        self.save_as_open = false;
        self.goto_open = false;
        self.pending_action = None;
        self.scroll_row = 0;
        self.follow_cursor = true;
        self.dirty = false;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.build_console.error_line = None;
        self.build_console.error_col = None;
        self.status = if self.read_only { "ReadOnly" } else { "Loaded" };
    }

    #[allow(dead_code)]
    pub fn open_file_picker(&mut self) {
        self.file_picker_open = !self.file_picker_open;
        if self.file_picker_open {
            self.save_as_open = false;
            self.goto_open = false;
            self.pending_action = None;
            self.set_find_field(NotepadFindFocus::None);
            self.file_picker_filter.clear();
            self.file_picker_scroll = 0;
            self.file_picker_sel = 0;
            self.status = "Open";
        } else {
            self.status = "Ready";
        }
    }

    fn list_picker_files(&self) -> Vec<(String, usize, bool)> {
        let mut all: Vec<(String, usize, bool)> = Vec::new();
        let needle = self.file_picker_filter.trim().to_ascii_lowercase();
        let mut push_unique = |name: String, size: usize| {
            let clean = String::from(name.trim().trim_start_matches('/'));
            if !is_supported_text_file(clean.as_str()) {
                return;
            }
            if !needle.is_empty() && !clean.to_ascii_lowercase().contains(needle.as_str()) {
                return;
            }
            if all.iter().any(|(existing, _, _)| existing == &clean) {
                return;
            }
            let ro = is_disk_readonly_path(clean.as_str());
            all.push((clean, size, ro));
        };
        for entry in fs::list() {
            push_unique(entry.name, entry.size);
        }
        for entry in fs::list_disk() {
            push_unique(entry.name, entry.size);
        }
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    #[allow(dead_code)]
    pub fn open_save_as(&mut self) {
        self.save_as_open = !self.save_as_open;
        if self.save_as_open {
            self.file_picker_open = false;
            self.goto_open = false;
            self.pending_action = None;
            self.set_find_field(NotepadFindFocus::None);
            if self.filename.is_empty() || self.read_only {
                self.save_as_input = String::from("home/wmos/Documents/untitled.txt");
            } else {
                self.save_as_input = self.filename.clone();
            }
            self.status = "Save As";
        } else {
            self.status = "Ready";
        }
    }

    fn commit_save_as(&mut self) -> bool {
        let target = String::from(self.save_as_input.trim().trim_start_matches('/'));
        if target.is_empty() {
            self.status = "Error";
            return true;
        }
        if is_disk_readonly_path(target.as_str()) {
            self.status = "ReadOnly";
            return true;
        }
        match fs::write(target.as_str(), self.text.as_bytes()) {
            Ok(_) => {
                self.filename = target;
                self.read_only = is_disk_readonly_path(self.filename.as_str());
                self.dirty = false;
                self.save_as_open = false;
                self.status = "Saved";
                crate::serial_println!(
                    "[wmos] notepad saved {} ({} B)",
                    self.filename,
                    self.text.len()
                );
            }
            Err(_) => {
                self.status = "Error";
            }
        }
        true
    }

    #[allow(dead_code)]
    pub fn open_goto_line(&mut self) {
        self.goto_open = !self.goto_open;
        if self.goto_open {
            self.file_picker_open = false;
            self.save_as_open = false;
            self.pending_action = None;
            self.set_find_field(NotepadFindFocus::None);
            self.goto_input.clear();
            self.status = "Go to line";
        } else {
            self.status = "Ready";
        }
    }

    fn commit_goto_line(&mut self) -> bool {
        let target_line = self.goto_input.trim().parse::<usize>().unwrap_or(0);
        self.goto_open = false;
        if target_line == 0 {
            self.status = "Cancelled";
            return true;
        }
        let mut cur_line = 1usize;
        let mut byte_pos = 0usize;
        for (idx, b) in self.text.bytes().enumerate() {
            if cur_line == target_line {
                break;
            }
            if b == b'\n' {
                cur_line += 1;
                byte_pos = idx + 1;
            }
        }
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), byte_pos);
        self.clear_selection();
        self.mode = NotepadMode::Edit;
        self.follow_cursor = true;
        self.status = "Jumped";
        true
    }

    fn toggle_line_comment(&mut self) -> bool {
        if self.read_only || self.mode != NotepadMode::Edit {
            return false;
        }
        let prefix = EditorLang::from_filename(self.filename.as_str()).comment_prefix();
        let prefix_trim = prefix.trim_end();
        let (ls, _) = line_bounds(self.text.as_str(), self.cursor_pos);
        let indent = self.text[ls..]
            .bytes()
            .take_while(|&b| b == b' ' || b == b'\t')
            .count();
        let code_pos = ls + indent;
        let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        self.push_undo();
        if self.text[code_pos..].starts_with(prefix) {
            self.text.drain(code_pos..code_pos + prefix.len());
            if cp >= code_pos + prefix.len() {
                self.cursor_pos = cp - prefix.len();
            } else if cp > code_pos {
                self.cursor_pos = code_pos;
            }
        } else if self.text[code_pos..].starts_with(prefix_trim) {
            self.text.drain(code_pos..code_pos + prefix_trim.len());
            if cp >= code_pos + prefix_trim.len() {
                self.cursor_pos = cp - prefix_trim.len();
            } else if cp > code_pos {
                self.cursor_pos = code_pos;
            }
        } else {
            self.text.insert_str(code_pos, prefix);
            if cp >= code_pos {
                self.cursor_pos = cp + prefix.len();
            }
        }
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        self.clear_selection();
        self.follow_cursor = true;
        self.dirty = true;
        self.status = "Comment";
        true
    }

    fn duplicate_current_line(&mut self) -> bool {
        if self.read_only || self.mode != NotepadMode::Edit {
            return false;
        }
        self.push_undo();
        let (ls, le) = line_bounds(self.text.as_str(), self.cursor_pos);
        let line_copy = String::from(&self.text[ls..le]);
        let insert = format!("\n{}", line_copy);
        self.text.insert_str(le, insert.as_str());
        self.cursor_pos = le + insert.len();
        self.clear_selection();
        self.follow_cursor = true;
        self.dirty = true;
        self.status = "Duplicated";
        true
    }

    fn list_sidebar_notes(&self) -> Vec<(String, String, String)> {
        let mut out: Vec<(String, String, String)> = Vec::new();
        let mut seen_cur = false;
        let mut paths: Vec<String> = Vec::new();
        for entry in fs::list() {
            let low = entry.name.to_ascii_lowercase();
            let is_doc_ext = low.ends_with(".md") || low.ends_with(".txt");
            if is_doc_ext
                && (entry.name.starts_with("home/wmos/Documents/") || entry.name == "notes.txt")
            {
                if entry.name == self.filename {
                    seen_cur = true;
                }
                paths.push(entry.name);
            }
        }
        if !seen_cur && !self.filename.is_empty() {
            paths.insert(0, self.filename.clone());
        }
        for path in paths {
            let title = String::from(path.rsplit('/').next().unwrap_or(path.as_str()));
            let raw = if path == self.filename {
                self.text.clone()
            } else {
                fs::read_to_string(path.as_str()).unwrap_or_default()
            };
            let snippet = raw
                .lines()
                .map(|l| l.trim())
                .find(|l| !l.is_empty())
                .map(|l| {
                    l.trim_start_matches('#')
                        .trim_start_matches('-')
                        .trim_start_matches("[ ]")
                        .trim_start_matches("[x]")
                        .trim_start_matches("[X]")
                        .trim()
                })
                .unwrap_or("Empty note");
            out.push((path, title, String::from(snippet)));
        }
        out
    }

    fn request_new_document(&mut self) {
        if self.dirty {
            self.pending_action = Some(PendingNoteAction::NewDoc);
            self.status = "Unsaved";
        } else {
            self.new_document();
        }
    }

    fn request_open_file(&mut self, path: String) {
        if path == self.filename {
            return;
        }
        let already_open = (0..self.tabs.len())
            .any(|i| i != self.active_tab && self.tab_filename(i) == path.as_str());
        if already_open || self.tabs.len() < MAX_EDITOR_TABS || !self.dirty {
            self.open_file(&path);
        } else {
            self.pending_action = Some(PendingNoteAction::OpenFile(path));
            self.status = "Unsaved";
        }
    }

    fn execute_pending_action(&mut self, save_first: bool) {
        let Some(action) = self.pending_action.take() else {
            return;
        };
        if save_first {
            self.save_current();
        }
        match action {
            PendingNoteAction::NewDoc => self.new_document(),
            PendingNoteAction::OpenFile(path) => self.open_file(&path),
        }
    }

    fn apply_format_pill(&mut self, pill_idx: usize) -> bool {
        match pill_idx {
            7 => {
                self.font_scale = self.font_scale.saturating_sub(1);
                self.status = "Zoom -";
                return true;
            }
            8 => {
                self.font_scale = (self.font_scale + 1).min(2);
                self.status = "Zoom +";
                return true;
            }
            _ => {}
        }
        if self.read_only || self.mode != NotepadMode::Edit {
            return false;
        }
        match pill_idx {
            0 => {
                self.push_undo();
                if let Some((s, e)) = self.selection_range() {
                    let inner = String::from(&self.text[s..e]);
                    let wrapped = format!("**{}**", inner);
                    self.text.replace_range(s..e, wrapped.as_str());
                    self.cursor_pos = s + wrapped.len();
                    self.clear_selection();
                } else {
                    let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                    self.text.insert_str(cp, "**bold**");
                    self.cursor_pos = cp + 6;
                }
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Formatted";
                true
            }
            1 | 2 | 3 | 4 => {
                let prefix = match pill_idx {
                    1 => "# ",
                    2 => "## ",
                    3 => "- ",
                    _ => "- [ ] ",
                };
                self.push_undo();
                self.clear_selection();
                let (ls, _) = line_bounds(self.text.as_str(), self.cursor_pos);
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if self.text[ls..].starts_with(prefix) {
                    self.text.drain(ls..ls + prefix.len());
                    self.cursor_pos = cp.saturating_sub(prefix.len()).max(ls);
                } else {
                    self.text.insert_str(ls, prefix);
                    self.cursor_pos = cp + prefix.len();
                }
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Formatted";
                true
            }
            5 => {
                self.push_undo();
                if let Some((s, e)) = self.selection_range() {
                    let inner = String::from(&self.text[s..e]);
                    let wrapped = format!("`{}`", inner);
                    self.text.replace_range(s..e, wrapped.as_str());
                    self.cursor_pos = s + wrapped.len();
                    self.clear_selection();
                } else {
                    let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                    self.text.insert_str(cp, "`code`");
                    self.cursor_pos = cp + 5;
                }
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Formatted";
                true
            }
            6 => self.duplicate_current_line(),
            _ => false,
        }
    }

    pub(crate) fn toggle_checklist_at_line(&mut self, target_line: usize) -> bool {
        if self.read_only {
            return false;
        }
        let mut cur_line = 0usize;
        let mut line_start = 0usize;
        let bytes = self.text.as_bytes();
        while cur_line < target_line && line_start <= bytes.len() {
            if let Some(rel) = self.text[line_start..].find('\n') {
                line_start += rel + 1;
                cur_line += 1;
            } else {
                return false;
            }
        }
        if cur_line != target_line || line_start >= self.text.len() {
            return false;
        }
        let rest = &self.text[line_start..];
        let replacement = if rest.starts_with("- [ ] ") {
            Some((6usize, "- [x] "))
        } else if rest.starts_with("- [x] ") || rest.starts_with("- [X] ") {
            Some((6usize, "- [ ] "))
        } else if rest.starts_with("* [ ] ") {
            Some((6usize, "* [x] "))
        } else if rest.starts_with("* [x] ") || rest.starts_with("* [X] ") {
            Some((6usize, "* [ ] "))
        } else {
            None
        };
        let Some((plen, next_prefix)) = replacement else {
            return false;
        };
        self.push_undo();
        self.text.replace_range(line_start..line_start + plen, next_prefix);
        self.clear_selection();
        self.dirty = true;
        self.status = "Toggled";
        true
    }

    fn replace_current_match(&mut self) -> bool {
        if self.read_only || self.find_query.is_empty() {
            return false;
        }
        let matches = find_all_matches_ex(
            self.text.as_str(),
            self.find_query.as_str(),
            self.find_case_sensitive,
        );
        if matches.is_empty() {
            self.status = "No match";
            return false;
        }
        let idx = self.find_match_idx % matches.len();
        let (ms, me) = matches[idx];
        self.push_undo();
        self.text.replace_range(ms..me, self.replace_query.as_str());
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), ms + self.replace_query.len());
        self.clear_selection();
        self.follow_cursor = true;
        self.dirty = true;
        let next_matches = find_all_matches_ex(
            self.text.as_str(),
            self.find_query.as_str(),
            self.find_case_sensitive,
        );
        if next_matches.is_empty() {
            self.find_match_idx = 0;
        } else {
            self.find_match_idx = idx % next_matches.len();
        }
        self.status = "Replaced";
        true
    }

    fn replace_all_matches(&mut self) -> usize {
        if self.read_only || self.find_query.is_empty() {
            return 0;
        }
        let matches = find_all_matches_ex(
            self.text.as_str(),
            self.find_query.as_str(),
            self.find_case_sensitive,
        );
        if matches.is_empty() {
            self.status = "No match";
            return 0;
        }
        self.push_undo();
        let mut rebuilt = String::with_capacity(self.text.len());
        let mut last = 0usize;
        for &(ms, me) in &matches {
            rebuilt.push_str(&self.text[last..ms]);
            rebuilt.push_str(self.replace_query.as_str());
            last = me;
        }
        rebuilt.push_str(&self.text[last..]);
        let count = matches.len();
        self.text = rebuilt;
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        self.clear_selection();
        self.follow_cursor = true;
        self.dirty = true;
        self.find_match_idx = 0;
        self.status = "Replaced All";
        count
    }

    fn set_find_field(&mut self, field: NotepadFindFocus) {
        self.find_field = field;
        self.find_focus = field != NotepadFindFocus::None;
    }

    fn preview_row_height(kind: MdLineKind<'_>) -> usize {
        match kind {
            MdLineKind::CodeFence => 4,
            MdLineKind::Blank => 8,
            MdLineKind::Rule => 11,
            MdLineKind::H1(_) => 20,
            MdLineKind::H2(_) => 17,
            MdLineKind::H3(_) => 15,
            MdLineKind::Check(_, _) => 15,
            MdLineKind::Bullet(_) => 14,
            MdLineKind::Quote(_) => 14,
            MdLineKind::CodeLine(_) => 13,
            MdLineKind::Body(_) => 14,
        }
    }

    fn console_drawer_height(&self, ch: usize) -> usize {
        if self.build_console.visible && ch >= 200 {
            NOTEPAD_CONSOLE_H.min(ch / 3)
        } else {
            0
        }
    }

    fn notepad_editor_bounds(&self, ox: usize, oy: usize, cw: usize, ch: usize) -> (usize, usize, usize, usize, usize) {
        let side_w = if self.sidebar_open && cw >= 320 {
            NOTEPAD_SIDEBAR_W
        } else {
            0
        };
        let tab_h = NOTEPAD_TAB_BAR_H;
        let find_h = if self.find_open { NOTEPAD_FIND_BAR_H } else { 0 };
        let prompt_h = if self.save_as_open || self.goto_open {
            NOTEPAD_PROMPT_BAR_H
        } else {
            0
        };
        let fmt_h = if self.mode == NotepadMode::Edit && ch >= 160 {
            NOTEPAD_FMT_BAR_H
        } else {
            0
        };
        let unsaved_h = if self.pending_action.is_some() {
            NOTEPAD_UNSAVED_BAR_H
        } else {
            0
        };
        let console_h = self.console_drawer_height(ch);
        let top_h = TOOLBAR_H + tab_h + find_h + prompt_h + fmt_h + unsaved_h;
        let ex = ox + side_w + 6;
        let ey = oy + top_h + 6;
        let ew = cw.saturating_sub(side_w + 12);
        let eh = ch.saturating_sub(top_h + NOTEPAD_STATUS_BAR_H + console_h + 12);
        (side_w, ex, ey, ew, eh)
    }

    /// Scrolls the editor, Open File Picker, or Markdown preview vertically by `delta` rows, clamped cleanly.
    #[allow(dead_code)]
    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return false;
        }
        if self.file_picker_open {
            let total = self.list_picker_files().len();
            let prev = self.file_picker_scroll;
            if delta < 0 {
                self.file_picker_scroll = self
                    .file_picker_scroll
                    .saturating_sub(delta.unsigned_abs() as usize);
            } else {
                let max_s = total.saturating_sub(1);
                self.file_picker_scroll = self
                    .file_picker_scroll
                    .saturating_add(delta as usize)
                    .min(max_s);
            }
            return self.file_picker_scroll != prev;
        }
        let prev = self.scroll_row;
        if delta < 0 {
            let step = delta.unsigned_abs() as usize;
            self.scroll_row = self.scroll_row.saturating_sub(step);
        } else {
            let step = delta as usize;
            let soft_cap = self
                .text
                .bytes()
                .filter(|&b| b == b'\n')
                .count()
                .saturating_add(self.text.len() / 16)
                .saturating_add(16);
            self.scroll_row = self.scroll_row.saturating_add(step).min(soft_cap);
        }
        self.follow_cursor = false;
        self.scroll_row != prev
    }

    fn push_undo(&mut self) {
        let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        if let Some((last_text, last_cp)) = self.undo_stack.last() {
            if *last_text == self.text && *last_cp == cp {
                self.redo_stack.clear();
                return;
            }
        }
        if self.undo_stack.len() >= NOTEPAD_UNDO_CAP {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push((self.text.clone(), cp));
        self.redo_stack.clear();
    }

    fn undo(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        let Some((prev_text, prev_cp)) = self.undo_stack.pop() else {
            return false;
        };
        if self.redo_stack.len() >= NOTEPAD_UNDO_CAP {
            self.redo_stack.remove(0);
        }
        let cur_cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        let cur_text = core::mem::replace(&mut self.text, prev_text);
        self.redo_stack.push((cur_text, cur_cp));
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), prev_cp);
        self.clear_selection();
        self.follow_cursor = true;
        self.dirty = true;
        self.status = "Undone";
        true
    }

    fn redo(&mut self) -> bool {
        if self.read_only {
            return false;
        }
        let Some((next_text, next_cp)) = self.redo_stack.pop() else {
            return false;
        };
        if self.undo_stack.len() >= NOTEPAD_UNDO_CAP {
            self.undo_stack.remove(0);
        }
        let cur_cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        let cur_text = core::mem::replace(&mut self.text, next_text);
        self.undo_stack.push((cur_text, cur_cp));
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), next_cp);
        self.clear_selection();
        self.follow_cursor = true;
        self.dirty = true;
        self.status = "Redone";
        true
    }

    fn new_document(&mut self) {
        let mut chosen = String::new();
        for _ in 0..999 {
            let candidate = format!("home/wmos/Documents/untitled-{}.md", self.untitled_seq);
            self.untitled_seq = self.untitled_seq.saturating_add(1);
            let in_tab = (0..self.tabs.len())
                .any(|i| i != self.active_tab && self.tab_filename(i) == candidate.as_str());
            if fs::file_size(candidate.as_str()).is_none() && !in_tab {
                chosen = candidate;
                break;
            }
        }
        if chosen.is_empty() {
            chosen = String::from("home/wmos/Documents/untitled.md");
        }
        self.filename = chosen;
        self.read_only = false;
        self.text.clear();
        self.cursor_pos = 0;
        self.clear_selection();
        self.drag_selecting = false;
        self.mode = NotepadMode::Edit;
        self.find_open = false;
        self.find_focus = false;
        self.find_field = NotepadFindFocus::None;
        self.find_match_idx = 0;
        self.file_picker_open = false;
        self.save_as_open = false;
        self.goto_open = false;
        self.pending_action = None;
        self.scroll_row = 0;
        self.follow_cursor = true;
        self.dirty = false;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.build_console.error_line = None;
        self.build_console.error_col = None;
        self.status = "New";
    }

    fn save_current(&mut self) {
        if self.read_only {
            self.status = "ReadOnly";
            return;
        }
        match fs::write(self.filename.as_str(), self.text.as_bytes()) {
            Ok(_) => {
                crate::serial_println!(
                    "[wmos] notepad saved {} ({} B)",
                    self.filename,
                    self.text.len()
                );
                self.dirty = false;
                self.status = "Saved";
            }
            Err(_) => {
                self.status = "Error";
            }
        }
    }

    fn export_pdf(&mut self) {
        let short_title = self
            .filename
            .rsplit('/')
            .next()
            .unwrap_or(self.filename.as_str());
        let out_path = pdf_export_path(self.filename.as_str());
        let pdf_bytes = export_text_to_pdf_bytes(short_title, self.text.as_str());
        match fs::write(out_path.as_str(), &pdf_bytes) {
            Ok(_) => {
                crate::serial_println!(
                    "[wmos] notepad exported pdf {} ({} B)",
                    out_path,
                    pdf_bytes.len()
                );
                self.status = "PDF OK";
            }
            Err(_) => {
                self.status = "Error";
            }
        }
    }

    fn toggle_preview(&mut self) {
        self.mode = match self.mode {
            NotepadMode::Edit => {
                self.set_find_field(NotepadFindFocus::None);
                self.scroll_row = 0;
                self.status = "Preview";
                NotepadMode::Preview
            }
            NotepadMode::Preview => {
                self.follow_cursor = true;
                self.status = "Edit";
                NotepadMode::Edit
            }
        };
    }

    fn jump_to_match(&mut self, delta: isize) {
        let matches = find_all_matches_ex(
            self.text.as_str(),
            self.find_query.as_str(),
            self.find_case_sensitive,
        );
        if matches.is_empty() {
            self.find_match_idx = 0;
            self.status = "No match";
            return;
        }
        let len = matches.len();
        let next = if delta >= 0 {
            (self.find_match_idx + delta as usize) % len
        } else {
            let back = (-delta) as usize % len;
            (self.find_match_idx + len - back) % len
        };
        self.find_match_idx = next;
        self.cursor_pos = clamp_char_boundary(self.text.as_str(), matches[next].0);
        self.clear_selection();
        self.follow_cursor = true;
        self.status = "Match";
    }

    fn insert_at_cursor(&mut self, s: &str) {
        self.push_undo();
        let _ = self.delete_selection_if_any();
        let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        self.text.insert_str(cp, s);
        self.cursor_pos = cp + s.len();
        self.clear_selection();
        self.follow_cursor = true;
        self.dirty = true;
        self.status = "Modified";
    }

    fn move_cursor_vertical(&mut self, down: bool) {
        let (ls, le) = line_bounds(self.text.as_str(), self.cursor_pos);
        let col_chars = self.text[ls..clamp_char_boundary(self.text.as_str(), self.cursor_pos)]
            .chars()
            .count();
        if !down {
            if ls == 0 {
                self.cursor_pos = 0;
            } else {
                let prev_end = ls - 1;
                let prev_start = self.text[..prev_end].rfind('\n').map_or(0, |idx| idx + 1);
                let target_slice = &self.text[prev_start..prev_end];
                let mut pos = prev_start;
                for (cnt, (rel, _)) in target_slice.char_indices().enumerate() {
                    if cnt == col_chars {
                        pos = prev_start + rel;
                        break;
                    }
                    pos = prev_end;
                }
                if target_slice.chars().count() <= col_chars {
                    pos = prev_end;
                }
                self.cursor_pos = clamp_char_boundary(self.text.as_str(), pos);
            }
        } else if le >= self.text.len() {
            self.cursor_pos = self.text.len();
        } else {
            let next_start = le + 1;
            let next_end = self.text[next_start..]
                .find('\n')
                .map_or(self.text.len(), |rel| next_start + rel);
            let target_slice = &self.text[next_start..next_end];
            let mut pos = next_start;
            for (cnt, (rel, _)) in target_slice.char_indices().enumerate() {
                if cnt == col_chars {
                    pos = next_start + rel;
                    break;
                }
                pos = next_end;
            }
            if target_slice.chars().count() <= col_chars {
                pos = next_end;
            }
            self.cursor_pos = clamp_char_boundary(self.text.as_str(), pos);
        }
        self.follow_cursor = true;
    }

    pub fn insert_text(&mut self, s: &str) -> bool {
        if s.is_empty() {
            return false;
        }
        if self.file_picker_open {
            self.file_picker_filter.push_str(s);
            self.file_picker_sel = 0;
            self.file_picker_scroll = 0;
            return true;
        }
        if self.save_as_open {
            self.save_as_input.push_str(s);
            return true;
        }
        if self.goto_open {
            let mut pushed = false;
            for ch in s.chars() {
                if ch.is_ascii_digit() && self.goto_input.len() < 6 {
                    self.goto_input.push(ch);
                    pushed = true;
                }
            }
            return pushed;
        }
        if self.find_open && self.find_field == NotepadFindFocus::Replace {
            self.replace_query.push_str(s);
            return true;
        }
        if self.find_open && (self.find_field == NotepadFindFocus::Find || self.find_focus) {
            self.find_query.push_str(s);
            self.find_match_idx = 0;
            self.jump_to_match(0);
            return true;
        }
        if self.read_only {
            return false;
        }
        self.insert_at_cursor(s);
        true
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        if self.file_picker_open {
            return match ev {
                KeyEvent::Escape | KeyEvent::Ctrl(b'o') => {
                    self.file_picker_open = false;
                    self.status = "Ready";
                    true
                }
                KeyEvent::Up => {
                    self.file_picker_sel = self.file_picker_sel.saturating_sub(1);
                    if self.file_picker_sel < self.file_picker_scroll {
                        self.file_picker_scroll = self.file_picker_sel;
                    }
                    true
                }
                KeyEvent::Down => {
                    let count = self.list_picker_files().len();
                    if count > 0 {
                        self.file_picker_sel = (self.file_picker_sel + 1).min(count - 1);
                        if self.file_picker_sel >= self.file_picker_scroll + 8 {
                            self.file_picker_scroll = self.file_picker_sel.saturating_sub(7);
                        }
                    }
                    true
                }
                KeyEvent::Enter => {
                    let files = self.list_picker_files();
                    if let Some((path, _, _)) = files.get(self.file_picker_sel) {
                        let p = path.clone();
                        self.open_file(p.as_str());
                    } else {
                        self.file_picker_open = false;
                        self.status = "Ready";
                    }
                    true
                }
                KeyEvent::Backspace => {
                    if self.file_picker_filter.pop().is_some() {
                        self.file_picker_sel = 0;
                        self.file_picker_scroll = 0;
                        true
                    } else {
                        false
                    }
                }
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                    self.file_picker_filter.push(b as char);
                    self.file_picker_sel = 0;
                    self.file_picker_scroll = 0;
                    true
                }
                KeyEvent::Ctrl(b'v') => {
                    let clip = clipboard::get();
                    if clip.is_empty() {
                        false
                    } else {
                        self.file_picker_filter.push_str(clip.as_str());
                        self.file_picker_sel = 0;
                        self.file_picker_scroll = 0;
                        true
                    }
                }
                _ => false,
            };
        }

        if self.save_as_open {
            return match ev {
                KeyEvent::Escape => {
                    self.save_as_open = false;
                    self.status = "Cancelled";
                    true
                }
                KeyEvent::Enter => self.commit_save_as(),
                KeyEvent::Backspace => self.save_as_input.pop().is_some(),
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                    self.save_as_input.push(b as char);
                    true
                }
                KeyEvent::Ctrl(b'c') => {
                    if !self.save_as_input.is_empty() {
                        clipboard::set(self.save_as_input.as_str());
                    }
                    true
                }
                KeyEvent::Ctrl(b'v') => {
                    let clip = clipboard::get();
                    if clip.is_empty() {
                        false
                    } else {
                        self.save_as_input.push_str(clip.as_str());
                        true
                    }
                }
                _ => false,
            };
        }

        if self.goto_open {
            return match ev {
                KeyEvent::Escape | KeyEvent::Ctrl(b'g') => {
                    self.goto_open = false;
                    self.status = "Cancelled";
                    true
                }
                KeyEvent::Enter => self.commit_goto_line(),
                KeyEvent::Backspace => self.goto_input.pop().is_some(),
                KeyEvent::Char(b) if b.is_ascii_digit() => {
                    if self.goto_input.len() < 6 {
                        self.goto_input.push(b as char);
                    }
                    true
                }
                _ => false,
            };
        }

        let in_replace = self.find_open && self.find_field == NotepadFindFocus::Replace;
        let in_find = self.find_open && !in_replace && (self.find_field == NotepadFindFocus::Find || self.find_focus);
        match ev {
            KeyEvent::F5 => {
                if self.is_code_buildable() {
                    self.build_and_run_active_file();
                    true
                } else {
                    false
                }
            }
            KeyEvent::Ctrl(b'r') => {
                if self.is_code_buildable() {
                    self.build_and_run_active_file();
                    true
                } else {
                    false
                }
            }
            KeyEvent::Ctrl(b't') => {
                self.new_tab();
                true
            }
            KeyEvent::Ctrl(b'w') => self.close_active_tab(),
            KeyEvent::Ctrl(b'o') => {
                self.open_file_picker();
                true
            }
            KeyEvent::Ctrl(b'g') => {
                self.open_goto_line();
                true
            }
            KeyEvent::Ctrl(b'/') | KeyEvent::Ctrl(b'?') => self.toggle_line_comment(),
            KeyEvent::Ctrl(b'-') | KeyEvent::Ctrl(b'_') => {
                self.font_scale = self.font_scale.saturating_sub(1);
                self.status = "Zoom -";
                true
            }
            KeyEvent::Ctrl(b'=') | KeyEvent::Ctrl(b'+') => {
                self.font_scale = (self.font_scale + 1).min(2);
                self.status = "Zoom +";
                true
            }
            KeyEvent::Ctrl(b'0') => {
                self.font_scale = 1;
                self.status = "Zoom 100%";
                true
            }
            KeyEvent::Ctrl(b's') => {
                self.save_current();
                true
            }
            KeyEvent::Ctrl(b'n') => {
                self.request_new_document();
                true
            }
            KeyEvent::Ctrl(b'f') => {
                if !self.find_open {
                    self.find_open = true;
                    self.set_find_field(NotepadFindFocus::Find);
                    self.status = "Find";
                } else {
                    self.find_open = false;
                    self.set_find_field(NotepadFindFocus::None);
                    self.status = "Ready";
                }
                true
            }
            KeyEvent::Ctrl(b'h') => {
                self.find_open = true;
                if self.find_query.is_empty() {
                    self.set_find_field(NotepadFindFocus::Find);
                } else {
                    self.set_find_field(NotepadFindFocus::Replace);
                }
                self.status = "Replace";
                true
            }
            KeyEvent::Ctrl(b'p') => {
                self.toggle_preview();
                true
            }
            KeyEvent::Ctrl(b'e') => {
                self.export_pdf();
                true
            }
            KeyEvent::Ctrl(b'z') => self.undo(),
            KeyEvent::Ctrl(b'y') => self.redo(),
            KeyEvent::Ctrl(b'u') => self.scroll_by(-8),
            KeyEvent::Ctrl(b'd') => self.scroll_by(8),
            KeyEvent::Ctrl(b'l') => {
                self.show_line_nums = !self.show_line_nums;
                true
            }
            KeyEvent::Ctrl(b'a') => {
                if in_find || in_replace {
                    return false;
                }
                self.select_all = !self.text.is_empty();
                self.sel_anchor = if self.text.is_empty() { None } else { Some(0) };
                self.cursor_pos = self.text.len();
                self.status = "All Sel";
                true
            }
            KeyEvent::Ctrl(b'c') => {
                if in_replace && !self.replace_query.is_empty() {
                    clipboard::set(self.replace_query.as_str());
                } else if in_find && !self.find_query.is_empty() {
                    clipboard::set(self.find_query.as_str());
                } else if let Some((s, e)) = self.selection_range() {
                    clipboard::set(&self.text[s..e]);
                } else {
                    let (ls, le) = line_bounds(self.text.as_str(), self.cursor_pos);
                    if ls < le {
                        clipboard::set(&self.text[ls..le]);
                    } else {
                        clipboard::set(self.text.as_str());
                    }
                }
                self.status = "Copied";
                true
            }
            KeyEvent::Ctrl(b'x') => {
                if in_replace {
                    if self.replace_query.is_empty() {
                        return false;
                    }
                    clipboard::set(self.replace_query.as_str());
                    self.replace_query.clear();
                    self.status = "Cut";
                    return true;
                }
                if in_find {
                    if self.find_query.is_empty() {
                        return false;
                    }
                    clipboard::set(self.find_query.as_str());
                    self.find_query.clear();
                    self.find_match_idx = 0;
                    self.status = "Cut";
                    return true;
                }
                if self.read_only {
                    self.status = "ReadOnly";
                    return true;
                }
                if self.text.is_empty() {
                    return false;
                }
                self.push_undo();
                if let Some((s, e)) = self.selection_range() {
                    clipboard::set(&self.text[s..e]);
                    self.text.drain(s..e);
                    self.cursor_pos = s;
                    self.clear_selection();
                } else {
                    let (ls, le) = line_bounds(self.text.as_str(), self.cursor_pos);
                    clipboard::set(&self.text[ls..le]);
                    let drain_end = if le < self.text.len() && self.text.as_bytes()[le] == b'\n' {
                        le + 1
                    } else {
                        le
                    };
                    self.text.drain(ls..drain_end);
                    self.cursor_pos = clamp_char_boundary(self.text.as_str(), ls);
                }
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Cut";
                true
            }
            KeyEvent::Ctrl(b'v') => {
                let clip = clipboard::get();
                if clip.is_empty() {
                    return false;
                }
                if in_replace {
                    self.replace_query.push_str(clip.as_str());
                    return true;
                }
                if in_find {
                    self.find_query.push_str(clip.as_str());
                    self.find_match_idx = 0;
                    self.jump_to_match(0);
                    return true;
                }
                if self.read_only {
                    self.status = "ReadOnly";
                    return true;
                }
                // Smart paste: avoid doubling auto-inserted leading spaces on an otherwise empty line
                if self.selection_range().is_none() {
                    let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                    let (ls, le) = line_bounds(self.text.as_str(), cp);
                    let before = &self.text[ls..cp];
                    if cp == le
                        && !before.is_empty()
                        && before.bytes().all(|b| b == b' ')
                        && clip.starts_with(before)
                    {
                        self.push_undo();
                        self.text.replace_range(ls..cp, clip.as_str());
                        self.cursor_pos = ls + clip.len();
                        self.clear_selection();
                        self.follow_cursor = true;
                        self.dirty = true;
                        self.status = "Pasted";
                        return true;
                    }
                }
                self.insert_at_cursor(clip.as_str());
                self.status = "Pasted";
                true
            }
            KeyEvent::Escape => {
                if self.pending_action.is_some() {
                    self.pending_action = None;
                    self.status = "Cancelled";
                    true
                } else if self.find_open {
                    self.find_open = false;
                    self.set_find_field(NotepadFindFocus::None);
                    self.status = "Ready";
                    true
                } else if self.selection_range().is_some()
                    || self.sel_anchor.is_some()
                    || self.select_all
                {
                    self.clear_selection();
                    true
                } else if self.mode == NotepadMode::Preview {
                    self.mode = NotepadMode::Edit;
                    self.status = "Edit";
                    true
                } else if self.build_console.visible {
                    self.build_console.visible = false;
                    self.status = "Ready";
                    true
                } else {
                    false
                }
            }
            KeyEvent::Tab => {
                if in_find {
                    self.set_find_field(NotepadFindFocus::Replace);
                    true
                } else if in_replace {
                    self.set_find_field(NotepadFindFocus::None);
                    true
                } else if self.read_only {
                    false
                } else {
                    self.insert_at_cursor("    ");
                    true
                }
            }
            KeyEvent::ShiftLeft => {
                if in_find || in_replace || self.mode == NotepadMode::Preview {
                    return false;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if self.sel_anchor.is_none() {
                    self.sel_anchor = Some(if self.select_all { 0 } else { cp });
                }
                self.select_all = false;
                self.cursor_pos = prev_char_boundary(self.text.as_str(), cp);
                self.follow_cursor = true;
                true
            }
            KeyEvent::ShiftRight => {
                if in_find || in_replace || self.mode == NotepadMode::Preview {
                    return false;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if self.sel_anchor.is_none() {
                    self.sel_anchor = Some(if self.select_all { 0 } else { cp });
                }
                self.select_all = false;
                self.cursor_pos = next_char_boundary(self.text.as_str(), cp);
                self.follow_cursor = true;
                true
            }
            KeyEvent::ShiftHome => {
                if in_find || in_replace || self.mode == NotepadMode::Preview {
                    return false;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if self.sel_anchor.is_none() {
                    self.sel_anchor = Some(if self.select_all { 0 } else { cp });
                }
                self.select_all = false;
                let (ls, _) = line_bounds(self.text.as_str(), cp);
                self.cursor_pos = ls;
                self.follow_cursor = true;
                true
            }
            KeyEvent::ShiftEnd => {
                if in_find || in_replace || self.mode == NotepadMode::Preview {
                    return false;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if self.sel_anchor.is_none() {
                    self.sel_anchor = Some(if self.select_all { 0 } else { cp });
                }
                self.select_all = false;
                let (_, le) = line_bounds(self.text.as_str(), cp);
                self.cursor_pos = le;
                self.follow_cursor = true;
                true
            }
            KeyEvent::ShiftUp => {
                if in_find || in_replace || self.mode == NotepadMode::Preview {
                    return false;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if self.sel_anchor.is_none() {
                    self.sel_anchor = Some(if self.select_all { 0 } else { cp });
                }
                self.select_all = false;
                self.move_cursor_vertical(false);
                true
            }
            KeyEvent::ShiftDown => {
                if in_find || in_replace || self.mode == NotepadMode::Preview {
                    return false;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if self.sel_anchor.is_none() {
                    self.sel_anchor = Some(if self.select_all { 0 } else { cp });
                }
                self.select_all = false;
                self.move_cursor_vertical(true);
                true
            }
            KeyEvent::Left => {
                self.clear_selection();
                self.cursor_pos = prev_char_boundary(self.text.as_str(), self.cursor_pos);
                self.follow_cursor = true;
                true
            }
            KeyEvent::Right => {
                self.clear_selection();
                self.cursor_pos = next_char_boundary(self.text.as_str(), self.cursor_pos);
                self.follow_cursor = true;
                true
            }
            KeyEvent::Home => {
                self.clear_selection();
                let (ls, _) = line_bounds(self.text.as_str(), self.cursor_pos);
                self.cursor_pos = ls;
                self.follow_cursor = true;
                true
            }
            KeyEvent::End => {
                self.clear_selection();
                let (_, le) = line_bounds(self.text.as_str(), self.cursor_pos);
                self.cursor_pos = le;
                self.follow_cursor = true;
                true
            }
            KeyEvent::Up => {
                if self.mode == NotepadMode::Preview {
                    self.scroll_row = self.scroll_row.saturating_sub(1);
                    return true;
                }
                self.clear_selection();
                self.move_cursor_vertical(false);
                true
            }
            KeyEvent::Down => {
                if self.mode == NotepadMode::Preview {
                    self.scroll_row = self.scroll_row.saturating_add(1);
                    return true;
                }
                self.clear_selection();
                self.move_cursor_vertical(true);
                true
            }
            KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                if in_replace {
                    self.replace_query.push(b as char);
                    return true;
                }
                if in_find {
                    self.find_query.push(b as char);
                    self.find_match_idx = 0;
                    self.jump_to_match(0);
                    return true;
                }
                if self.read_only {
                    return false;
                }
                self.push_undo();
                let _ = self.delete_selection_if_any();
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                self.text.insert(cp, b as char);
                self.cursor_pos = cp + 1;
                self.clear_selection();
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Modified";
                true
            }
            KeyEvent::Enter => {
                if in_replace {
                    let _ = self.replace_current_match();
                    return true;
                }
                if in_find {
                    self.jump_to_match(1);
                    return true;
                }
                if self.read_only {
                    return false;
                }
                self.push_undo();
                let _ = self.delete_selection_if_any();
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                let (ls, le) = line_bounds(self.text.as_str(), cp);
                let before = &self.text[ls..cp];
                let indent_len = before.bytes().take_while(|&b| b == b' ' || b == b'\t').count();
                let indent = String::from(&before[..indent_len]);
                let after_indent = &before[indent_len..];

                let list_prefix = if after_indent.starts_with("- [ ] ")
                    || after_indent.starts_with("- [x] ")
                    || after_indent.starts_with("- [X] ")
                {
                    Some((6usize, "- [ ] "))
                } else if after_indent.starts_with("* [ ] ")
                    || after_indent.starts_with("* [x] ")
                    || after_indent.starts_with("* [X] ")
                {
                    Some((6usize, "* [ ] "))
                } else if after_indent.starts_with("- ") {
                    Some((2usize, "- "))
                } else if after_indent.starts_with("* ") {
                    Some((2usize, "* "))
                } else {
                    None
                };

                if let Some((orig_len, cont_prefix)) = list_prefix {
                    if after_indent.len() == orig_len && cp == le {
                        self.text.drain(ls..cp);
                        self.cursor_pos = ls;
                    } else {
                        let ins = format!("\n{}{}", indent, cont_prefix);
                        self.text.insert_str(cp, ins.as_str());
                        self.cursor_pos = cp + ins.len();
                    }
                } else if !indent.is_empty() {
                    let ins = format!("\n{}", indent);
                    self.text.insert_str(cp, ins.as_str());
                    self.cursor_pos = cp + ins.len();
                } else {
                    self.text.insert(cp, '\n');
                    self.cursor_pos = cp + 1;
                }
                self.clear_selection();
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Modified";
                true
            }
            KeyEvent::Backspace => {
                if in_replace {
                    return self.replace_query.pop().is_some();
                }
                if in_find {
                    if self.find_query.pop().is_some() {
                        self.find_match_idx = 0;
                        if !self.find_query.is_empty() {
                            self.jump_to_match(0);
                        } else {
                            self.status = "Find";
                        }
                        return true;
                    }
                    return false;
                }
                if self.read_only {
                    return false;
                }
                if self.selection_range().is_some() {
                    self.push_undo();
                    let _ = self.delete_selection_if_any();
                    self.follow_cursor = true;
                    self.dirty = true;
                    self.status = "Modified";
                    return true;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if cp == 0 {
                    self.clear_selection();
                    return false;
                }
                self.push_undo();
                let prev = prev_char_boundary(self.text.as_str(), cp);
                self.text.drain(prev..cp);
                self.cursor_pos = prev;
                self.clear_selection();
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Modified";
                true
            }
            KeyEvent::Delete => {
                if in_find || in_replace {
                    return false;
                }
                if self.read_only {
                    return false;
                }
                if self.selection_range().is_some() {
                    self.push_undo();
                    let _ = self.delete_selection_if_any();
                    self.follow_cursor = true;
                    self.dirty = true;
                    self.status = "Modified";
                    return true;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if cp >= self.text.len() {
                    self.clear_selection();
                    return false;
                }
                self.push_undo();
                let next = next_char_boundary(self.text.as_str(), cp);
                self.text.drain(cp..next);
                self.cursor_pos = cp;
                self.clear_selection();
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Modified";
                true
            }
            _ => false,
        }
    }

    fn hit_test_editor_byte(
        &self,
        win: &Window,
        mx: usize,
        my: usize,
        clamp_outside: bool,
    ) -> Option<(usize, usize)> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let (_, ex, ey, ew, eh) = self.notepad_editor_bounds(ox, oy, cw, ch);
        if ew < 24 || eh < 20 {
            return None;
        }
        if !clamp_outside && (mx < ex || mx >= ex + ew || my < ey || my >= ey + eh) {
            return None;
        }
        let (_, line_step) = editor_font_metrics(self.font_scale);
        let max_rows = eh.saturating_sub(12) / line_step;
        let gutter_w = if self.show_line_nums && ew >= 120 {
            NOTEPAD_GUTTER_W
        } else {
            0
        };
        let text_x = ex + gutter_w + 8;
        let text_y = ey + 8;
        let max_text_w = ew.saturating_sub(gutter_w + 22);
        if max_text_w < 16 || max_rows == 0 {
            return None;
        }
        let (rows, skip, _, _) = compute_edit_viewport(
            self.text.as_str(),
            self.cursor_pos,
            max_text_w,
            max_rows,
            self.scroll_row,
            self.follow_cursor,
            self.word_wrap,
            self.font_scale,
        );
        let clamped_my = my.clamp(text_y, ey + eh.saturating_sub(1));
        let click_vis_row = clamped_my.saturating_sub(text_y) / line_step;
        let row_idx = (skip + click_vis_row).min(rows.len().saturating_sub(1));
        let row = &rows[row_idx];
        let pos = if mx <= text_x {
            row.byte_start
        } else {
            let rel_x = mx - text_x;
            let slice = &self.text[row.byte_start..row.byte_end];
            let mut acc_w = 0usize;
            let mut chosen = row.byte_end;
            for (rel_b, ch_val) in slice.char_indices() {
                let cw_px = editor_char_width(ch_val, self.font_scale);
                if rel_x < acc_w + cw_px / 2 {
                    chosen = row.byte_start + rel_b;
                    break;
                }
                acc_w += cw_px;
            }
            clamp_char_boundary(self.text.as_str(), chosen)
        };
        Some((pos, skip))
    }

    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        just_pressed: bool,
    ) -> bool {
        if !just_pressed {
            return false;
        }
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 64 || ch < TOOLBAR_H + NOTEPAD_TAB_BAR_H + NOTEPAD_STATUS_BAR_H + 24 {
            return false;
        }

        // Open File Picker modal intercepts clicks first
        if self.file_picker_open {
            let fp = compute_file_picker_rect(ox, oy, cw, ch);
            if mx < fp.x || mx >= fp.x + fp.w || my < fp.y || my >= fp.y + fp.h {
                self.file_picker_open = false;
                self.status = "Ready";
                return true;
            }
            if mx >= fp.close_x && mx < fp.close_x + 18 && my >= fp.close_y && my < fp.close_y + 16 {
                self.file_picker_open = false;
                self.status = "Ready";
                return true;
            }
            if my >= fp.list_y && my < fp.list_y + fp.max_rows * fp.row_h {
                let slot = (my - fp.list_y) / fp.row_h;
                let files = self.list_picker_files();
                if let Some((path, _, _)) = files.get(self.file_picker_scroll + slot) {
                    let p = path.clone();
                    self.open_file(p.as_str());
                    return true;
                }
            }
            return true;
        }

        // Toolbar buttons
        let tb = compute_notepad_toolbar(ox, oy, cw);
        if my >= tb.by && my < tb.by + tb.bh {
            if tb.btn_notes.contains(mx) {
                self.sidebar_open = !self.sidebar_open;
                self.sidebar_scroll = 0;
                return true;
            }
            if tb.btn_new.contains(mx) {
                self.request_new_document();
                return true;
            }
            if tb.btn_open.contains(mx) {
                self.open_file_picker();
                return true;
            }
            if tb.btn_save.contains(mx) {
                self.save_current();
                return true;
            }
            if tb.btn_save_as.contains(mx) {
                self.open_save_as();
                return true;
            }
            if tb.btn_md.contains(mx) {
                self.toggle_preview();
                return true;
            }
            if tb.btn_pdf.contains(mx) {
                self.export_pdf();
                return true;
            }
            if tb.btn_find.contains(mx) {
                if !self.find_open {
                    self.find_open = true;
                    self.set_find_field(NotepadFindFocus::Find);
                    self.status = "Find";
                } else {
                    self.find_open = false;
                    self.set_find_field(NotepadFindFocus::None);
                    self.status = "Ready";
                }
                return true;
            }
        }

        // Document Tab Bar
        let tabs_lay = compute_tab_bar(ox, oy, cw, self.tabs.len());
        if my >= tabs_lay.ty && my < tabs_lay.ty + NOTEPAD_TAB_BAR_H {
            if tabs_lay.plus_btn.contains(mx) {
                self.new_tab();
                return true;
            }
            let n = self.tabs.len();
            for idx in 0..n {
                let tx = tabs_lay.start_x + idx * (tabs_lay.tab_w + tabs_lay.gap);
                if mx >= tx && mx < tx + tabs_lay.tab_w {
                    if n > 1 && tabs_lay.tab_w >= 54 && mx >= tx + tabs_lay.tab_w - 17 {
                        return self.close_tab_at(idx);
                    }
                    let _ = self.switch_tab(idx);
                    return true;
                }
            }
            return true;
        }

        // Inline Find & Replace bar
        let find_h = if self.find_open { NOTEPAD_FIND_BAR_H } else { 0 };
        if self.find_open {
            let fb_lay = compute_find_bar(ox, oy, cw);
            if my >= fb_lay.fy && my < fb_lay.fy + NOTEPAD_FIND_BAR_H {
                if my < fb_lay.rep_y {
                    if my >= fb_lay.btn_y && my < fb_lay.btn_y + fb_lay.btn_h {
                        if fb_lay.btn_close.contains(mx) {
                            self.find_open = false;
                            self.set_find_field(NotepadFindFocus::None);
                            self.status = "Ready";
                            return true;
                        }
                        if fb_lay.btn_prev.contains(mx) {
                            self.jump_to_match(-1);
                            return true;
                        }
                        if fb_lay.btn_next.contains(mx) {
                            self.jump_to_match(1);
                            return true;
                        }
                        if fb_lay.btn_case.contains(mx) {
                            self.find_case_sensitive = !self.find_case_sensitive;
                            self.find_match_idx = 0;
                            if !self.find_query.is_empty() {
                                self.jump_to_match(0);
                            }
                            return true;
                        }
                    }
                    if mx >= fb_lay.input_x && mx < fb_lay.input_x + fb_lay.input_w {
                        self.set_find_field(NotepadFindFocus::Find);
                        return true;
                    }
                } else {
                    if fb_lay.btn_rep.contains(mx) {
                        let _ = self.replace_current_match();
                        return true;
                    }
                    if fb_lay.btn_all.contains(mx) {
                        let _ = self.replace_all_matches();
                        return true;
                    }
                    if mx >= fb_lay.rep_input_x && mx < fb_lay.rep_input_x + fb_lay.rep_input_w {
                        self.set_find_field(NotepadFindFocus::Replace);
                        return true;
                    }
                }
                return true;
            }
        }

        // Inline Save As / Go To Line Prompt Bar
        let prompt_h = if self.save_as_open || self.goto_open {
            NOTEPAD_PROMPT_BAR_H
        } else {
            0
        };
        if prompt_h > 0 {
            let py = oy + TOOLBAR_H + NOTEPAD_TAB_BAR_H + find_h;
            if my >= py && my < py + prompt_h {
                let close_x = ox + cw.saturating_sub(26);
                let ok_w = 44usize;
                let ok_x = close_x.saturating_sub(ok_w + 4);
                if mx >= close_x && mx < close_x + 20 {
                    self.save_as_open = false;
                    self.goto_open = false;
                    self.status = "Cancelled";
                    return true;
                }
                if mx >= ok_x && mx < ok_x + ok_w {
                    if self.save_as_open {
                        return self.commit_save_as();
                    } else if self.goto_open {
                        return self.commit_goto_line();
                    }
                }
                return true;
            }
        }

        let sb = compute_status_bar(ox, oy, cw, ch);
        let (side_w, ex, ey, ew, eh) = self.notepad_editor_bounds(ox, oy, cw, ch);
        let body_top_y = oy + TOOLBAR_H + NOTEPAD_TAB_BAR_H + find_h + prompt_h;

        // Collapsible Apple Notes Sidebar hit test
        if side_w > 0 && mx >= ox && mx < ox + side_w && my >= body_top_y && my < sb.sy {
            let sby = body_top_y;
            if my >= sby + 4 && my < sby + 22 && mx >= ox + side_w.saturating_sub(48) && mx < ox + side_w - 6 {
                self.new_tab();
                return true;
            }
            let list_y = sby + 26;
            if my >= list_y {
                let row = (my - list_y) / 34;
                let notes = self.list_sidebar_notes();
                if let Some((path, _, _)) = notes.get(self.sidebar_scroll + row) {
                    self.request_open_file(path.clone());
                    return true;
                }
            }
            return true;
        }

        // Formatting / Code Studio Action Strip (Edit mode)
        let fmt_h = if self.mode == NotepadMode::Edit && ch >= 160 {
            NOTEPAD_FMT_BAR_H
        } else {
            0
        };
        let fmt_y = body_top_y;
        if fmt_h > 0 && my >= fmt_y && my < fmt_y + fmt_h && mx >= ox + side_w {
            if self.is_code_buildable() {
                let fx = ox + side_w;
                let fw = cw.saturating_sub(side_w);
                let cb = compute_code_bar(fx, fw);
                if cb.btn_run.contains(mx) {
                    let _ = self.build_and_run_active_file();
                    return true;
                }
                if cb.btn_console.contains(mx) || cb.pill_tc.contains(mx) {
                    self.build_console.toggle_visible();
                    return true;
                }
                if cb.btn_dup.contains(mx) {
                    return self.duplicate_current_line();
                }
                if cb.btn_zoom_out.contains(mx) {
                    self.font_scale = self.font_scale.saturating_sub(1);
                    self.status = "Zoom -";
                    return true;
                }
                if cb.btn_zoom_in.contains(mx) {
                    self.font_scale = (self.font_scale + 1).min(2);
                    self.status = "Zoom +";
                    return true;
                }
                return true;
            }
            let mut px = ox + side_w + 8;
            let pill_widths = [22usize, 24, 24, 22, 24, 22, 30, 24, 24];
            for (idx, &pw_b) in pill_widths.iter().enumerate() {
                if mx >= px && mx < px + pw_b {
                    return self.apply_format_pill(idx);
                }
                px += pw_b + 4;
            }
            return true;
        }

        // Bottom Code Build Console Drawer click handling (Jump / Clear / Close / click diagnostic line)
        let console_h = self.console_drawer_height(ch);
        if console_h > 0 {
            let cy = sb.sy.saturating_sub(console_h);
            let cx = ox + side_w;
            let c_w = cw.saturating_sub(side_w);
            if my >= cy && my < sb.sy && mx >= cx && mx < cx + c_w {
                if my < cy + 20 {
                    let close_x = cx + c_w.saturating_sub(22);
                    let clear_x = close_x.saturating_sub(42);
                    if mx >= close_x && mx < close_x + 18 {
                        self.build_console.visible = false;
                        return true;
                    }
                    if mx >= clear_x && mx < clear_x + 38 {
                        self.build_console.clear();
                        return true;
                    }
                    if let Some(err_ln) = self.build_console.error_line {
                        let jump_x = clear_x.saturating_sub(54);
                        if mx >= jump_x && mx < jump_x + 50 {
                            let err_col = self.build_console.error_col.unwrap_or(1);
                            let _ = self.jump_to_line_col(err_ln, err_col);
                            return true;
                        }
                    }
                    return true;
                }
                let body_y = cy + 22;
                if my >= body_y {
                    let row_idx = self.build_console.scroll + (my - body_y) / 12;
                    if let Some(line) = self.build_console.output_lines.get(row_idx) {
                        if let Some((ln, col, _)) = parse_gcc_diagnostic_line(line.as_str()) {
                            self.build_console.error_line = Some(ln);
                            self.build_console.error_col = Some(col);
                            let _ = self.jump_to_line_col(ln, col);
                        }
                    }
                }
                return true;
            }
        }

        // Unsaved Changes Confirmation Banner
        if self.pending_action.is_some() {
            let uy = body_top_y + fmt_h;
            if my >= uy && my < uy + NOTEPAD_UNSAVED_BAR_H && mx >= ox + side_w {
                let right = ox + cw - 8;
                let cancel_x = right.saturating_sub(48);
                let discard_x = cancel_x.saturating_sub(56);
                let save_x = discard_x.saturating_sub(46);
                if mx >= save_x && mx < save_x + 42 {
                    self.execute_pending_action(true);
                    return true;
                }
                if mx >= discard_x && mx < discard_x + 52 {
                    self.execute_pending_action(false);
                    return true;
                }
                if mx >= cancel_x && mx < cancel_x + 48 {
                    self.pending_action = None;
                    self.status = "Cancelled";
                    return true;
                }
                return true;
            }
        }

        // Status bar [Wrap] and [LN] toggles
        if my >= sb.sy && my < oy + ch {
            if sb.show_wrap_btn && mx >= sb.wrap_x && mx < sb.wrap_x + sb.wrap_w {
                self.word_wrap = !self.word_wrap;
                self.status = if self.word_wrap { "Wrap On" } else { "Wrap Off" };
                return true;
            }
            if sb.show_ln_btn && mx >= sb.ln_x && mx < sb.ln_x + sb.ln_w {
                self.show_line_nums = !self.show_line_nums;
                return true;
            }
            return false;
        }

        // Editor area click-to-position cursor, double-click word select, drag select, Preview checklist & scrollbar scrub
        if mx >= ex && mx < ex + ew && my >= ey && my < ey + eh {
            self.set_find_field(NotepadFindFocus::None);
            let (_, line_step) = editor_font_metrics(self.font_scale);
            let max_rows = eh.saturating_sub(12) / line_step;
            let track_y = ey + 4;
            let track_h = eh.saturating_sub(8);
            if ew >= 24 && mx >= ex + ew.saturating_sub(12) && my >= track_y && my < track_y + track_h {
                if self.mode == NotepadMode::Preview {
                    let items = parse_markdown_lines(self.text.as_str());
                    if let Some(ns) = scrollbar_click_to_offset(my, track_y, track_h, max_rows.max(1), items.len()) {
                        self.scroll_row = ns;
                        self.follow_cursor = false;
                        return true;
                    }
                } else if max_rows > 0 {
                    let gutter_w = if self.show_line_nums && ew >= 120 {
                        NOTEPAD_GUTTER_W
                    } else {
                        0
                    };
                    let max_text_w = ew.saturating_sub(gutter_w + 22);
                    if max_text_w >= 16 {
                        let rows = wrap_editor_lines(
                            self.text.as_str(),
                            max_text_w,
                            self.word_wrap,
                            self.font_scale,
                        );
                        if let Some(ns) = scrollbar_click_to_offset(my, track_y, track_h, max_rows, rows.len()) {
                            self.scroll_row = ns;
                            self.follow_cursor = false;
                            return true;
                        }
                    }
                }
            }
            if self.mode == NotepadMode::Preview {
                let items = parse_markdown_lines(self.text.as_str());
                let skip = self.scroll_row.min(items.len().saturating_sub(1));
                let mut cy = ey + 8;
                let max_y = ey + eh.saturating_sub(8);
                let mut hit_line: Option<usize> = None;
                for (offset, kind) in items.iter().skip(skip).enumerate() {
                    if cy >= max_y {
                        break;
                    }
                    let rh = Self::preview_row_height(*kind);
                    if my >= cy && my < cy + rh {
                        if matches!(*kind, MdLineKind::Check(_, _)) {
                            hit_line = Some(skip + offset);
                        }
                        break;
                    }
                    cy += rh;
                }
                if let Some(line_idx) = hit_line {
                    let _ = self.toggle_checklist_at_line(line_idx);
                }
                return true;
            }
            if let Some((pos, skip)) = self.hit_test_editor_byte(win, mx, my, false) {
                let now = pit::ticks();
                let is_double_click = self
                    .last_click_ticks
                    .map_or(false, |prev| {
                        now >= prev
                            && now.saturating_sub(prev) <= 40
                            && pos.abs_diff(self.last_click_pos) <= 2
                    });
                self.scroll_row = skip;
                self.select_all = false;
                if is_double_click {
                    let (ws, we) = word_range_at(self.text.as_str(), pos);
                    self.sel_anchor = Some(ws);
                    self.cursor_pos = we;
                    self.drag_selecting = false;
                    self.last_click_ticks = None;
                    self.status = "Word Sel";
                } else {
                    self.cursor_pos = pos;
                    self.sel_anchor = Some(pos);
                    self.drag_selecting = true;
                    self.last_click_ticks = Some(now);
                    self.last_click_pos = pos;
                }
                self.follow_cursor = true;
            }
            return true;
        }

        false
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let (side_w, ex, ey, ew, eh) = self.notepad_editor_bounds(ox, oy, cw, ch);
        let find_h = if self.find_open { NOTEPAD_FIND_BAR_H } else { 0 };
        let prompt_h = if self.save_as_open || self.goto_open {
            NOTEPAD_PROMPT_BAR_H
        } else {
            0
        };
        let sb = compute_status_bar(ox, oy, cw, ch);
        let body_top_y = oy + TOOLBAR_H + NOTEPAD_TAB_BAR_H + find_h + prompt_h;
        let over_sb = ew >= 24
            && eh >= 20
            && mx >= ex + ew.saturating_sub(12)
            && mx < ex + ew
            && my >= ey
            && my < ey + eh;
        let new_side = if side_w > 0
            && mx >= ox
            && mx < ox + side_w
            && my >= body_top_y + 26
            && my < sb.sy
        {
            Some((my - (body_top_y + 26)) / 34)
        } else {
            None
        };
        let changed = over_sb != self.hover_scrollbar || new_side != self.hover_sidebar;
        self.hover_scrollbar = over_sb;
        self.hover_sidebar = new_side;
        changed
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hover_scrollbar || self.hover_sidebar.is_some();
        self.hover_scrollbar = false;
        self.hover_sidebar = None;
        changed
    }

    #[allow(dead_code)]
    pub fn handle_mouse_drag(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        if !self.drag_selecting || self.mode != NotepadMode::Edit || self.file_picker_open {
            return false;
        }
        let Some((pos, skip)) = self.hit_test_editor_byte(win, mx, my, true) else {
            return false;
        };
        if pos != self.cursor_pos {
            self.cursor_pos = pos;
            self.scroll_row = skip;
            self.select_all = false;
            self.follow_cursor = true;
            return true;
        }
        false
    }

    #[allow(dead_code)]
    pub fn end_mouse_drag(&mut self) {
        self.drag_selecting = false;
        if self.sel_anchor == Some(self.cursor_pos) {
            self.sel_anchor = None;
        }
    }

    #[allow(dead_code)]
    pub fn render(&self, fb: &mut Framebuffer, win: &Window, blink: bool) {
        self.render_themed(fb, win, blink, Theme::Dark.palette());
    }

    pub fn render_themed(&self, fb: &mut Framebuffer, win: &Window, blink: bool, pal: ThemePalette) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 64 || ch < TOOLBAR_H + NOTEPAD_TAB_BAR_H + NOTEPAD_STATUS_BAR_H + 24 {
            return;
        }
        let is_light = pal.win_bg.r > 180;
        let editor_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            pal.term_bg
        };
        let gutter_bg = if is_light {
            Color::rgb(242, 244, 249)
        } else {
            Color::rgb(14, 18, 30)
        };
        let active_row_bg = if is_light {
            Color::rgb(236, 243, 255)
        } else {
            Color::rgb(22, 30, 46)
        };
        let find_bg_bar = if is_light {
            Color::rgb(236, 239, 246)
        } else {
            Color::rgb(18, 24, 38)
        };
        let tab_strip_bg = if is_light {
            Color::rgb(228, 232, 240)
        } else {
            Color::rgb(15, 19, 30)
        };
        let btn_idle = pal.surface_alt;
        let sel_bg = if is_light {
            Color::rgb(180, 212, 255)
        } else {
            Color::rgb(38, 72, 128)
        };
        let sel_fg = if is_light {
            Color::rgb(18, 24, 36)
        } else {
            color::WHITE
        };

        // Background + toolbar chrome
        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, pal.title_inactive);
        fb.draw_hline(ox, oy + TOOLBAR_H - 1, cw, pal.win_border);

        let tb = compute_notepad_toolbar(ox, oy, cw);
        if tb.name_w > 0 {
            let short_name = self
                .filename
                .rsplit('/')
                .next()
                .unwrap_or(self.filename.as_str());
            let mut nx = tb.name_x;
            let mut nw = tb.name_w;
            if self.dirty && nw > 12 {
                fb.draw_circle_aa((nx + 4) as isize * 2, (oy + 14) as isize * 2, 7, pal.accent);
                nx += 11;
                nw = nw.saturating_sub(11);
            }
            ttf::draw_str(fb, nx, oy + 7, short_name, 12, pal.accent_bright, nw);
        }

        let notes_bg = if self.sidebar_open { pal.accent } else { btn_idle };
        let open_bg = if self.file_picker_open { pal.accent } else { btn_idle };
        let save_bg = if self.dirty || self.status == "Modified" {
            Color::rgb(214, 132, 24)
        } else {
            pal.accent
        };
        let save_as_bg = if self.save_as_open { pal.accent } else { btn_idle };
        let md_bg = if self.mode == NotepadMode::Preview { pal.accent } else { btn_idle };
        let find_bg = if self.find_open { pal.accent } else { btn_idle };
        let pdf_bg = Color::rgb(148, 56, 76);

        let save_as_lbl = if tb.btn_save_as.w >= 48 {
            i18n::tr("SaveAs", "另存为")
        } else {
            i18n::tr("SvAs", "另存")
        };

        draw_button(fb, tb.btn_notes.x, tb.by, tb.btn_notes.w, tb.bh, i18n::tr("Notes", "笔记"), notes_bg);
        draw_button(fb, tb.btn_new.x, tb.by, tb.btn_new.w, tb.bh, i18n::tr("New", "新建"), btn_idle);
        draw_button(fb, tb.btn_open.x, tb.by, tb.btn_open.w, tb.bh, i18n::tr("Open", "打开"), open_bg);
        draw_button(fb, tb.btn_save.x, tb.by, tb.btn_save.w, tb.bh, i18n::tr("Save", "保存"), save_bg);
        draw_button(fb, tb.btn_save_as.x, tb.by, tb.btn_save_as.w, tb.bh, save_as_lbl, save_as_bg);
        draw_button(fb, tb.btn_md.x, tb.by, tb.btn_md.w, tb.bh, i18n::tr("MD", "预览"), md_bg);
        draw_button(fb, tb.btn_pdf.x, tb.by, tb.btn_pdf.w, tb.bh, "PDF", pdf_bg);
        draw_button(fb, tb.btn_find.x, tb.by, tb.btn_find.w, tb.bh, i18n::tr("Find", "查找"), find_bg);

        let status_w = font::text_width(self.status);
        let right_avail = (ox + cw).saturating_sub(tb.buttons_end_x + 10);
        if right_avail >= status_w && status_w > 0 {
            let st_col = match self.status {
                "Saved" | "PDF OK" | "Replaced" | "Replaced All" | "Toggled" | "Run OK" => {
                    Color::rgb(34, 168, 76)
                }
                "Modified" | "ReadOnly" | "No match" | "Unsaved" | "Max tabs" | "No G++" => {
                    Color::rgb(208, 128, 16)
                }
                "Error" | "Build Err" | "Run Err" => color::DOT_RED,
                "New"
                | "Copied"
                | "Cut"
                | "Pasted"
                | "Find"
                | "Replace"
                | "Preview"
                | "Match"
                | "All Sel"
                | "Word Sel"
                | "Formatted"
                | "Open"
                | "Save As"
                | "Go to line"
                | "Jumped"
                | "Comment"
                | "Duplicated" => pal.accent_bright,
                _ => pal.text_muted,
            };
            fb.draw_str_clipped(
                ox + cw - status_w - 6,
                oy + 10,
                status_w,
                self.status,
                st_col,
                None,
            );
        }

        // Document Tab Strip (Apple / VS Code style)
        let tabs_lay = compute_tab_bar(ox, oy, cw, self.tabs.len());
        fb.fill_rect(ox, tabs_lay.ty, cw, NOTEPAD_TAB_BAR_H, tab_strip_bg);
        fb.draw_hline(ox, tabs_lay.ty + NOTEPAD_TAB_BAR_H - 1, cw, pal.win_border);
        let n_tabs = self.tabs.len();
        for idx in 0..n_tabs {
            let tx = tabs_lay.start_x + idx * (tabs_lay.tab_w + tabs_lay.gap);
            let is_active = idx == self.active_tab;
            let pill_bg = if is_active { editor_bg } else { btn_idle };
            fb.fill_rounded_rect(tx, tabs_lay.ty + 2, tabs_lay.tab_w, NOTEPAD_TAB_BAR_H - 3, 5, pill_bg);
            if is_active {
                fb.fill_rect(tx + 5, tabs_lay.ty + 2, tabs_lay.tab_w.saturating_sub(10), 2, pal.accent);
                fb.draw_rounded_rect_outline(tx, tabs_lay.ty + 2, tabs_lay.tab_w, NOTEPAD_TAB_BAR_H - 3, 5, pal.win_border);
            }
            let fname = self.tab_filename(idx);
            let leaf = fname.rsplit('/').next().unwrap_or(fname);
            let leaf_lbl = if leaf.is_empty() { "untitled" } else { leaf };
            let mut lx = tx + 6;
            let has_close = n_tabs > 1 && tabs_lay.tab_w >= 54;
            let close_reserve = if has_close { 18 } else { 6 };
            if self.tab_dirty(idx) {
                fb.draw_circle_aa((lx + 3) as isize * 2, (tabs_lay.ty + 11) as isize * 2, 5, pal.accent);
                lx += 9;
            }
            let lbl_max = (tx + tabs_lay.tab_w).saturating_sub(lx + close_reserve);
            let fg = if is_active { pal.text_primary } else { pal.text_muted };
            if lbl_max >= 12 {
                ttf::draw_str(fb, lx, tabs_lay.ty + 5, leaf_lbl, 11, fg, lbl_max);
            }
            if has_close {
                let cx0 = tx + tabs_lay.tab_w - 13;
                let cy0 = tabs_lay.ty + 8;
                let xcol = if is_active { pal.text_muted } else { pal.win_border_active };
                fb.draw_line_aa(cx0 as i64, cy0 as i64, (cx0 + 5) as i64, (cy0 + 5) as i64, 10, xcol, 220);
                fb.draw_line_aa((cx0 + 5) as i64, cy0 as i64, cx0 as i64, (cy0 + 5) as i64, 10, xcol, 220);
            }
        }
        let plus_col = if n_tabs < MAX_EDITOR_TABS { btn_idle } else { tab_strip_bg };
        fb.fill_rounded_rect(tabs_lay.plus_btn.x, tabs_lay.ty + 3, tabs_lay.plus_btn.w, 16, 4, plus_col);
        fb.draw_rounded_rect_outline(tabs_lay.plus_btn.x, tabs_lay.ty + 3, tabs_lay.plus_btn.w, 16, 4, pal.win_border);
        fb.draw_str_centered(
            tabs_lay.plus_btn.x,
            tabs_lay.ty + 7,
            tabs_lay.plus_btn.w,
            "+",
            if n_tabs < MAX_EDITOR_TABS { pal.text_primary } else { pal.text_muted },
            None,
        );

        // Inline Find & Replace bar
        let find_h = if self.find_open { NOTEPAD_FIND_BAR_H } else { 0 };
        let matches = if self.find_open && !self.find_query.is_empty() {
            find_all_matches_ex(
                self.text.as_str(),
                self.find_query.as_str(),
                self.find_case_sensitive,
            )
        } else {
            Vec::new()
        };
        let active_match_idx = if matches.is_empty() {
            0
        } else {
            self.find_match_idx % matches.len()
        };

        if self.find_open {
            let fl = compute_find_bar(ox, oy, cw);
            fb.fill_rect(ox, fl.fy, cw, NOTEPAD_FIND_BAR_H, find_bg_bar);
            fb.draw_hline(ox, fl.fy + NOTEPAD_FIND_BAR_H - 1, cw, pal.win_border);

            let find_focused = self.find_field == NotepadFindFocus::Find || (self.find_focus && self.find_field != NotepadFindFocus::Replace);
            let rep_focused = self.find_field == NotepadFindFocus::Replace;

            let input_border = if find_focused { pal.accent } else { pal.win_border };
            fb.fill_rounded_rect(fl.input_x, fl.input_y, fl.input_w, fl.input_h, 5, editor_bg);
            fb.draw_rounded_rect_outline(fl.input_x, fl.input_y, fl.input_w, fl.input_h, 5, input_border);
            if find_focused {
                fb.draw_focus_ring_aa(fl.input_x, fl.input_y, fl.input_w, fl.input_h, 5, pal.accent);
            }

            fb.draw_str_clipped(fl.input_x + 5, fl.input_y + 5, 42, "Find:", pal.text_muted, None);
            let qx = fl.input_x + 48;
            let qmax = fl.input_w.saturating_sub(54);
            fb.draw_str_clipped(qx, fl.input_y + 5, qmax, self.find_query.as_str(), pal.text_primary, None);
            if blink && find_focused {
                let cx = qx + font::text_width(self.find_query.as_str()).min(qmax.saturating_sub(2));
                fb.fill_rect(cx, fl.input_y + 4, 2, 10, pal.accent);
            }

            if fl.count_w > 0 && !self.find_query.is_empty() {
                let label = if matches.is_empty() {
                    String::from("0/0")
                } else {
                    format!("{}/{}", active_match_idx + 1, matches.len())
                };
                let ccol = if matches.is_empty() {
                    Color::rgb(208, 128, 16)
                } else {
                    Color::rgb(34, 168, 76)
                };
                fb.draw_str_clipped(fl.count_x, fl.fy + 7, fl.count_w, &label, ccol, None);
            }

            draw_button(
                fb,
                fl.btn_case.x,
                fl.btn_y,
                fl.btn_case.w,
                fl.btn_h,
                "Aa",
                if self.find_case_sensitive { pal.accent } else { btn_idle },
            );
            draw_button(fb, fl.btn_prev.x, fl.btn_y, fl.btn_prev.w, fl.btn_h, "<", btn_idle);
            draw_button(fb, fl.btn_next.x, fl.btn_y, fl.btn_next.w, fl.btn_h, ">", btn_idle);
            draw_button(fb, fl.btn_close.x, fl.btn_y, fl.btn_close.w, fl.btn_h, "X", Color::rgb(138, 54, 64));

            // Row 2: Replace input + [Rep] + [All]
            let rep_border = if rep_focused { pal.accent } else { pal.win_border };
            fb.fill_rounded_rect(fl.rep_input_x, fl.rep_y, fl.rep_input_w, 18, 5, editor_bg);
            fb.draw_rounded_rect_outline(fl.rep_input_x, fl.rep_y, fl.rep_input_w, 18, 5, rep_border);
            if rep_focused {
                fb.draw_focus_ring_aa(fl.rep_input_x, fl.rep_y, fl.rep_input_w, 18, 5, pal.accent);
            }
            fb.draw_str_clipped(fl.rep_input_x + 5, fl.rep_y + 5, 36, "Rep:", pal.text_muted, None);
            let rx = fl.rep_input_x + 42;
            let rmax = fl.rep_input_w.saturating_sub(48);
            fb.draw_str_clipped(rx, fl.rep_y + 5, rmax, self.replace_query.as_str(), pal.text_primary, None);
            if blink && rep_focused {
                let cx = rx + font::text_width(self.replace_query.as_str()).min(rmax.saturating_sub(2));
                fb.fill_rect(cx, fl.rep_y + 4, 2, 10, pal.accent);
            }
            draw_button(fb, fl.btn_rep.x, fl.rep_y + 1, fl.btn_rep.w, 16, "Rep", pal.accent);
            draw_button(fb, fl.btn_all.x, fl.rep_y + 1, fl.btn_all.w, 16, "All", Color::rgb(38, 148, 92));
        }

        // Inline Save As / Go To Line prompt bar
        let prompt_h = if self.save_as_open || self.goto_open {
            NOTEPAD_PROMPT_BAR_H
        } else {
            0
        };
        if prompt_h > 0 {
            let py = oy + TOOLBAR_H + NOTEPAD_TAB_BAR_H + find_h;
            fb.fill_rect(ox, py, cw, prompt_h, find_bg_bar);
            fb.draw_hline(ox, py + prompt_h - 1, cw, pal.accent);
            let close_x = ox + cw.saturating_sub(26);
            let ok_w = 44usize;
            let ok_x = close_x.saturating_sub(ok_w + 4);
            let (lbl, val, ok_lbl) = if self.save_as_open {
                (i18n::tr("Save As:", "另存为:"), self.save_as_input.as_str(), i18n::tr("Save", "保存"))
            } else {
                (i18n::tr("Go to line:", "跳转到行:"), self.goto_input.as_str(), i18n::tr("Go", "跳转"))
            };
            let lbl_w = font::text_width(lbl).min(88);
            fb.draw_str_clipped(ox + 8, py + 9, lbl_w + 4, lbl, pal.accent_bright, None);
            let in_x = ox + 12 + lbl_w;
            let in_w = ok_x.saturating_sub(in_x + 6).max(32);
            fb.fill_rounded_rect(in_x, py + 4, in_w, 18, 5, editor_bg);
            fb.draw_rounded_rect_outline(in_x, py + 4, in_w, 18, 5, pal.accent);
            fb.draw_focus_ring_aa(in_x, py + 4, in_w, 18, 5, pal.accent);
            fb.draw_str_clipped(in_x + 6, py + 9, in_w.saturating_sub(12), val, pal.text_primary, None);
            if blink {
                let cx = in_x + 6 + font::text_width(val).min(in_w.saturating_sub(14));
                fb.fill_rect(cx, py + 8, 2, 10, pal.accent);
            }
            draw_button(fb, ok_x, py + 4, ok_w, 18, ok_lbl, Color::rgb(34, 168, 76));
            draw_button(fb, close_x, py + 4, 20, 18, "X", Color::rgb(138, 54, 64));
        }

        let sb = compute_status_bar(ox, oy, cw, ch);
        let (side_w, ex, ey, ew, eh) = self.notepad_editor_bounds(ox, oy, cw, ch);
        let body_top_y = oy + TOOLBAR_H + NOTEPAD_TAB_BAR_H + find_h + prompt_h;

        // Collapsible Apple Notes Sidebar
        if side_w > 0 {
            let sby = body_top_y;
            let sbh = sb.sy.saturating_sub(sby);
            let side_bg = if is_light {
                Color::rgb(238, 240, 246)
            } else {
                Color::rgb(22, 26, 36)
            };
            fb.fill_rect(ox, sby, side_w, sbh, side_bg);
            fb.draw_vline(ox + side_w, sby, sbh, pal.win_border);
            ttf::draw_str(fb, ox + 8, sby + 6, i18n::tr("All Notes", "全部笔记"), 11, pal.text_muted, 72);
            draw_button(fb, ox + side_w.saturating_sub(48), sby + 4, 42, 16, "+ Tab", pal.accent);
            fb.draw_hline(ox, sby + 23, side_w, pal.win_border);

            let notes = self.list_sidebar_notes();
            let list_y = sby + 26;
            let max_vis = sbh.saturating_sub(28) / 34;
            for (slot, (path, title, snippet)) in notes.iter().skip(self.sidebar_scroll).take(max_vis).enumerate() {
                let ry = list_y + slot * 34;
                let active = *path == self.filename;
                let hov = !active && self.hover_sidebar == Some(slot);
                if active {
                    fb.fill_rounded_rect(ox + 4, ry, side_w - 8, 30, 6, pal.accent);
                } else if hov {
                    fb.fill_rounded_rect(ox + 4, ry, side_w - 8, 30, 6, pal.surface_alt);
                }
                let tcol = if active { color::WHITE } else { pal.text_primary };
                let scol = if active { Color::rgb(224, 238, 255) } else { pal.text_muted };
                ttf::draw_str(fb, ox + 9, ry + 3, title, 11, tcol, side_w - 18);
                ttf::draw_str(fb, ox + 9, ry + 16, snippet, 10, scol, side_w - 18);
            }
        }

        // Formatting / Apple Xcode-Inspired Code Studio Action Strip (Edit mode)
        let fmt_h = if self.mode == NotepadMode::Edit && ch >= 160 {
            NOTEPAD_FMT_BAR_H
        } else {
            0
        };
        if fmt_h > 0 {
            let fy = body_top_y;
            let fx = ox + side_w;
            let fw = cw.saturating_sub(side_w);
            fb.fill_rect(fx, fy, fw, fmt_h, find_bg_bar);
            fb.draw_hline(fx, fy + fmt_h - 1, fw, pal.win_border);
            if self.is_code_buildable() {
                let cb = compute_code_bar(fx, fw);
                let run_bg = Color::rgb(36, 166, 84);
                fb.fill_rounded_rect(cb.btn_run.x, fy + 3, cb.btn_run.w, 16, 4, run_bg);
                let tx0 = (cb.btn_run.x as i64 + 7) * 16;
                let ty0 = (fy as i64 + 11) * 16;
                fb.fill_rounded_triangle_aa(
                    (tx0, ty0 - 52),
                    (tx0, ty0 + 52),
                    (tx0 + 76, ty0),
                    6,
                    color::WHITE,
                    245,
                );
                let run_lbl = if cb.btn_run.w >= 60 { "Run F5" } else { "Run" };
                fb.draw_str_clipped(
                    cb.btn_run.x + 15,
                    fy + 7,
                    cb.btn_run.w.saturating_sub(17),
                    run_lbl,
                    color::WHITE,
                    None,
                );

                // Live Toolchain Status Pill (G++ 13.3 / GCC 13.3 / TCC)
                let (tc_lbl, tc_ready) = self.active_toolchain_pill();
                let tc_bg = if tc_ready {
                    if tc_lbl == "TCC" {
                        Color::rgb(26, 128, 146)
                    } else {
                        Color::rgb(52, 98, 214)
                    }
                } else {
                    Color::rgb(168, 108, 24)
                };
                if cb.pill_tc.x + cb.pill_tc.w <= fx + fw - 4 {
                    fb.fill_rounded_rect(cb.pill_tc.x, fy + 3, cb.pill_tc.w, 16, 4, tc_bg);
                    fb.draw_str_centered(
                        cb.pill_tc.x,
                        fy + 7,
                        cb.pill_tc.w,
                        tc_lbl,
                        color::WHITE,
                        None,
                    );
                }

                // Console drawer toggle button
                if cb.btn_console.x + cb.btn_console.w <= fx + fw - 4 {
                    let con_bg = if self.build_console.visible {
                        pal.accent
                    } else {
                        btn_idle
                    };
                    let con_fg = if self.build_console.visible {
                        color::WHITE
                    } else {
                        pal.text_primary
                    };
                    fb.fill_rounded_rect(cb.btn_console.x, fy + 3, cb.btn_console.w, 16, 4, con_bg);
                    fb.draw_rounded_rect_outline(
                        cb.btn_console.x,
                        fy + 3,
                        cb.btn_console.w,
                        16,
                        4,
                        pal.win_border,
                    );
                    let con_lbl = if cb.btn_console.w >= 48 {
                        "Console"
                    } else {
                        "Out"
                    };
                    fb.draw_str_centered(
                        cb.btn_console.x,
                        fy + 7,
                        cb.btn_console.w,
                        con_lbl,
                        con_fg,
                        None,
                    );
                    if self.build_console.error_line.is_some() {
                        fb.draw_circle_aa(
                            (cb.btn_console.x + cb.btn_console.w - 4) as isize * 2,
                            (fy + 6) as isize * 2,
                            5,
                            color::DOT_RED,
                        );
                    }
                }

                for &(btn_x, btn_w, lbl) in &[
                    (cb.btn_dup.x, cb.btn_dup.w, "Dup"),
                    (cb.btn_zoom_out.x, cb.btn_zoom_out.w, "A-"),
                    (cb.btn_zoom_in.x, cb.btn_zoom_in.w, "A+"),
                ] {
                    if btn_x + btn_w <= fx + fw - 4 {
                        fb.fill_rounded_rect(btn_x, fy + 3, btn_w, 16, 4, btn_idle);
                        fb.draw_rounded_rect_outline(btn_x, fy + 3, btn_w, 16, 4, pal.win_border);
                        fb.draw_str_centered(btn_x, fy + 7, btn_w, lbl, pal.text_primary, None);
                    }
                }

                let tip_x = cb.end_x + 8;
                let tip_w = (fx + fw).saturating_sub(tip_x + 8);
                if tip_w >= 88 {
                    fb.draw_str_clipped(
                        tip_x,
                        fy + 7,
                        tip_w,
                        i18n::tr("F5 Build & Run | Ctrl+/ Comment", "F5 编译运行 | Ctrl+/ 注释"),
                        pal.text_muted,
                        None,
                    );
                }
            } else {
                let mut px = fx + 8;
                let pills: [(&str, usize); 9] = [
                    ("B", 22),
                    ("H1", 24),
                    ("H2", 24),
                    ("*", 22),
                    ("[x]", 24),
                    ("`", 22),
                    ("Dup", 30),
                    ("A-", 24),
                    ("A+", 24),
                ];
                for (idx, &(lbl, pw_b)) in pills.iter().enumerate() {
                    if px + pw_b > fx + fw - 6 {
                        break;
                    }
                    fb.fill_rounded_rect(px, fy + 3, pw_b, 16, 4, btn_idle);
                    fb.draw_rounded_rect_outline(px, fy + 3, pw_b, 16, 4, pal.win_border);
                    if idx == 3 {
                        fb.draw_circle_aa((px + pw_b / 2) as isize * 2, (fy + 11) as isize * 2, 5, pal.accent_bright);
                    } else if idx == 4 {
                        let cx2 = (px + pw_b / 2) as isize * 2;
                        let cy2 = (fy + 11) as isize * 2;
                        fb.draw_circle_aa(cx2, cy2, 10, pal.accent);
                        fb.draw_line_aa((px + pw_b / 2 - 3) as i64, (fy + 11) as i64, (px + pw_b / 2 - 1) as i64, (fy + 13) as i64, 12, color::WHITE, 240);
                        fb.draw_line_aa((px + pw_b / 2 - 1) as i64, (fy + 13) as i64, (px + pw_b / 2 + 3) as i64, (fy + 9) as i64, 12, color::WHITE, 240);
                    } else {
                        fb.draw_str_centered(px, fy + 7, pw_b, lbl, pal.text_primary, None);
                    }
                    px += pw_b + 4;
                }
                let tip_x = px + 6;
                let tip_w = (fx + fw).saturating_sub(tip_x + 8);
                if tip_w >= 88 {
                    fb.draw_str_clipped(
                        tip_x,
                        fy + 7,
                        tip_w,
                        i18n::tr("Ctrl+O Open | Ctrl+G Line | Ctrl+/", "Ctrl+O 打开 | Ctrl+G 跳行 | Ctrl+/ 注释"),
                        pal.text_muted,
                        None,
                    );
                }
            }
        }

        // Unsaved Changes Confirmation Banner
        if self.pending_action.is_some() {
            let uy = body_top_y + fmt_h;
            let ux = ox + side_w;
            let uw = cw.saturating_sub(side_w);
            let warn_bg = if is_light {
                Color::rgb(255, 244, 214)
            } else {
                Color::rgb(68, 48, 16)
            };
            fb.fill_rect(ux, uy, uw, NOTEPAD_UNSAVED_BAR_H, warn_bg);
            fb.draw_hline(ux, uy + NOTEPAD_UNSAVED_BAR_H - 1, uw, Color::rgb(214, 132, 24));
            let right = ox + cw - 8;
            let cancel_x = right.saturating_sub(48);
            let discard_x = cancel_x.saturating_sub(56);
            let save_x = discard_x.saturating_sub(46);
            let msg_w = save_x.saturating_sub(ux + 12);
            if msg_w >= 40 {
                ttf::draw_str(
                    fb,
                    ux + 8,
                    uy + 6,
                    i18n::tr("Save unsaved changes?", "是否保存未保存的更改?"),
                    11,
                    Color::rgb(235, 164, 34),
                    msg_w,
                );
            }
            draw_button(fb, save_x, uy + 3, 42, 18, i18n::tr("Save", "保存"), Color::rgb(34, 168, 76));
            draw_button(fb, discard_x, uy + 3, 52, 18, i18n::tr("Discard", "放弃"), color::DOT_RED);
            draw_button(fb, cancel_x, uy + 3, 48, 18, i18n::tr("Cancel", "取消"), btn_idle);
        }

        let lang = EditorLang::from_filename(self.filename.as_str());
        let sel_range = self.selection_range();

        // Main editor / preview frame
        if ew >= 24 && eh >= 20 {
            fb.fill_rounded_rect(ex, ey, ew, eh, 6, editor_bg);
            fb.draw_rounded_rect_outline(ex, ey, ew, eh, 6, pal.win_border);

            if self.mode == NotepadMode::Preview {
                self.render_markdown_preview(fb, ex, ey, ew, eh, pal);
            } else {
                let gutter_w = if self.show_line_nums && ew >= 120 {
                    NOTEPAD_GUTTER_W
                } else {
                    0
                };
                if gutter_w > 0 {
                    fb.fill_rect(ex + 1, ey + 1, gutter_w - 1, eh.saturating_sub(2), gutter_bg);
                    fb.draw_vline(ex + gutter_w, ey + 1, eh.saturating_sub(2), pal.win_border);
                }

                let text_x = ex + gutter_w + 8;
                let text_y = ey + 8;
                let max_text_w = ew.saturating_sub(gutter_w + 22);
                let (px_size, line_step) = editor_font_metrics(self.font_scale);
                let max_rows = eh.saturating_sub(12) / line_step;
                let has_ttf = ttf::info().is_some() || ttf::has_cjk_ttf();
                let hl_h = line_step.saturating_sub(2).max(10);

                if max_text_w >= 16 && max_rows > 0 {
                    let (rows, skip, cur_row, cur_x_px) = compute_edit_viewport(
                        self.text.as_str(),
                        self.cursor_pos,
                        max_text_w,
                        max_rows,
                        self.scroll_row,
                        self.follow_cursor,
                        self.word_wrap,
                        self.font_scale,
                    );
                    let active_line_no = rows.get(cur_row).map_or(1, |r| r.line_no);
                    let mut cached_line_no = 0usize;
                    let mut cached_line_start = 0usize;
                    let mut cached_tokens: Vec<SyntaxTokenKind> = Vec::new();

                    for (vis_i, row) in rows.iter().skip(skip).take(max_rows).enumerate() {
                        let abs_row = skip + vis_i;
                        let y = text_y + vis_i * line_step;
                        let is_err_line = self.build_console.error_line == Some(row.line_no);
                        if is_err_line {
                            let err_row_bg = if is_light {
                                Color::rgb(255, 224, 226)
                            } else {
                                Color::rgb(82, 24, 30)
                            };
                            fb.fill_rect(
                                ex + gutter_w + 1,
                                y.saturating_sub(2),
                                ew.saturating_sub(gutter_w + 10),
                                line_step,
                                err_row_bg,
                            );
                        } else if abs_row == cur_row && sel_range.is_none() {
                            fb.fill_rect(
                                ex + gutter_w + 1,
                                y.saturating_sub(2),
                                ew.saturating_sub(gutter_w + 10),
                                line_step,
                                active_row_bg,
                            );
                        }
                        if gutter_w > 0 && row.is_first {
                            let ln_str = format!("{:>3}", row.line_no % 1000);
                            let gcol = if is_err_line {
                                Color::rgb(248, 86, 86)
                            } else if row.line_no == active_line_no {
                                pal.accent_bright
                            } else {
                                pal.text_muted
                            };
                            let gy = y + line_step.saturating_sub(10) / 2;
                            if is_err_line {
                                fb.draw_circle_aa(
                                    (ex + 4) as isize * 2,
                                    (gy + 4) as isize * 2,
                                    5,
                                    color::DOT_RED,
                                );
                            }
                            fb.draw_str_clipped(ex + 5, gy, gutter_w.saturating_sub(8), &ln_str, gcol, None);
                        }

                        if row.line_no != cached_line_no {
                            let (ls, le) = line_bounds(self.text.as_str(), row.byte_start);
                            cached_line_no = row.line_no;
                            cached_line_start = ls;
                            cached_tokens = classify_syntax_line(&self.text[ls..le], lang);
                        }

                        let slice = &self.text[row.byte_start..row.byte_end];
                        let limit = text_x.saturating_add(max_text_w);
                        let bm_y = y + line_step.saturating_sub(10) / 2;
                        let mut cx = text_x;
                        let mut run_start: Option<usize> = None;
                        let mut run_x = text_x;
                        let mut run_w = 0usize;
                        let mut run_fg = pal.text_primary;
                        let mut run_bg: Option<Color> = None;

                        let flush_run = |fb: &mut Framebuffer,
                                         s: &str,
                                         rs: usize,
                                         re: usize,
                                         rx: usize,
                                         rw: usize,
                                         fg: Color,
                                         bg: Option<Color>| {
                            if rs >= re || rw == 0 {
                                return;
                            }
                            if let Some(bgc) = bg {
                                fb.fill_rect(rx, y.saturating_sub(1), rw, hl_h, bgc);
                            }
                            let seg = &s[rs..re];
                            if has_ttf {
                                ttf::draw_str(fb, rx, y, seg, px_size, fg, rw + 4);
                            } else {
                                let mut px_c = rx;
                                for c in seg.chars() {
                                    fb.draw_char(px_c, bm_y, c, fg, None);
                                    px_c = px_c.saturating_add(font::char_width(c));
                                }
                            }
                        };

                        for (rel_b, ch_val) in slice.char_indices() {
                            let cw_px = editor_char_width(ch_val, self.font_scale);
                            if cx.saturating_add(cw_px) > limit {
                                if let Some(rs) = run_start.take() {
                                    flush_run(fb, slice, rs, rel_b, run_x, run_w, run_fg, run_bg);
                                }
                                break;
                            }
                            let abs_b = row.byte_start + rel_b;
                            let (fg, bg) = if sel_range.map_or(false, |(s, e)| abs_b >= s && abs_b < e) {
                                (sel_fg, Some(sel_bg))
                            } else if let Some((midx, _)) = matches
                                .iter()
                                .enumerate()
                                .find(|&(_, &(ms, me))| abs_b >= ms && abs_b < me)
                            {
                                if midx == active_match_idx {
                                    (Color::rgb(16, 18, 24), Some(Color::rgb(245, 184, 58)))
                                } else {
                                    (
                                        pal.text_primary,
                                        Some(if is_light {
                                            Color::rgb(252, 232, 166)
                                        } else {
                                            Color::rgb(82, 66, 24)
                                        }),
                                    )
                                }
                            } else {
                                let tok = cached_tokens
                                    .get(abs_b.saturating_sub(cached_line_start))
                                    .copied()
                                    .unwrap_or(SyntaxTokenKind::Normal);
                                (syntax_color(tok, pal, is_light), None)
                            };

                            if let Some(rs) = run_start {
                                if fg == run_fg && bg == run_bg {
                                    run_w = run_w.saturating_add(cw_px);
                                } else {
                                    flush_run(fb, slice, rs, rel_b, run_x, run_w, run_fg, run_bg);
                                    run_start = Some(rel_b);
                                    run_x = cx;
                                    run_w = cw_px;
                                    run_fg = fg;
                                    run_bg = bg;
                                }
                            } else {
                                run_start = Some(rel_b);
                                run_x = cx;
                                run_w = cw_px;
                                run_fg = fg;
                                run_bg = bg;
                            }
                            cx = cx.saturating_add(cw_px);
                        }
                        if let Some(rs) = run_start {
                            flush_run(fb, slice, rs, slice.len(), run_x, run_w, run_fg, run_bg);
                        }

                        if slice.is_empty()
                            && sel_range.map_or(false, |(s, e)| s <= row.byte_start && e > row.byte_start)
                        {
                            fb.fill_rect(text_x, y.saturating_sub(1), 6, hl_h, sel_bg);
                        }
                    }

                    if blink
                        && !self.read_only
                        && !(self.find_open && self.find_focus)
                        && !self.file_picker_open
                        && !self.save_as_open
                        && !self.goto_open
                    {
                        if cur_row >= skip && cur_row < skip + max_rows {
                            let vis_cur = cur_row - skip;
                            let cx = text_x + cur_x_px.min(max_text_w.saturating_sub(2));
                            let cy = text_y + vis_cur * line_step;
                            fb.fill_rect(cx, cy.saturating_sub(1), 2, hl_h, pal.accent);
                        }
                    }

                    fb.draw_apple_scrollbar(
                        ex + ew.saturating_sub(9),
                        ey + 4,
                        eh.saturating_sub(8),
                        skip,
                        max_rows,
                        rows.len(),
                        self.hover_scrollbar,
                        !is_light,
                    );
                }
            }
        }

        // Bottom Status Bar
        let sb = compute_status_bar(ox, oy, cw, ch);

        // Integrated Code Studio Build & Diagnostics Console Drawer
        let console_h = self.console_drawer_height(ch);
        if console_h > 0 {
            let cy = sb.sy.saturating_sub(console_h);
            let cx = ox + side_w;
            let c_w = cw.saturating_sub(side_w);
            let con_bg = if is_light {
                Color::rgb(246, 248, 252)
            } else {
                Color::rgb(13, 17, 26)
            };
            let hdr_bg = if is_light {
                Color::rgb(232, 236, 244)
            } else {
                Color::rgb(20, 26, 40)
            };
            fb.fill_rect(cx, cy, c_w, console_h, con_bg);
            fb.fill_rect(cx, cy, c_w, 20, hdr_bg);
            fb.draw_hline(cx, cy, c_w, pal.win_border_active);
            fb.draw_hline(cx, cy + 19, c_w, pal.win_border);

            let badge_w = (font::text_width(self.build_console.compiler_badge) + 10).min(104);
            let badge_col = if self.build_console.compiler_badge == "TinyCC" {
                Color::rgb(26, 128, 146)
            } else {
                Color::rgb(52, 98, 214)
            };
            fb.fill_rounded_rect(cx + 6, cy + 3, badge_w, 14, 4, badge_col);
            fb.draw_str_centered(
                cx + 6,
                cy + 6,
                badge_w,
                self.build_console.compiler_badge,
                color::WHITE,
                None,
            );
            let mut hx = cx + 6 + badge_w + 6;
            if let Some(code) = self.build_console.exit_code {
                let exit_lbl = format!("EXIT {}", code);
                let ew_b = (font::text_width(&exit_lbl) + 8).min(56);
                let ecol = if code == 0 {
                    Color::rgb(34, 168, 76)
                } else {
                    color::DOT_RED
                };
                fb.fill_rounded_rect(hx, cy + 3, ew_b, 14, 4, ecol);
                fb.draw_str_centered(hx, cy + 6, ew_b, &exit_lbl, color::WHITE, None);
                hx += ew_b + 6;
            }

            let close_x = cx + c_w.saturating_sub(22);
            let clear_x = close_x.saturating_sub(42);
            let mut right_bound = clear_x;
            if let Some(err_ln) = self.build_console.error_line {
                let jump_x = clear_x.saturating_sub(54);
                let jlbl = format!("Jump L{}", err_ln);
                fb.fill_rounded_rect(jump_x, cy + 3, 50, 14, 4, Color::rgb(198, 56, 62));
                fb.draw_str_centered(jump_x, cy + 6, 50, &jlbl, color::WHITE, None);
                right_bound = jump_x;
            }
            fb.fill_rounded_rect(clear_x, cy + 3, 38, 14, 4, btn_idle);
            fb.draw_str_centered(clear_x, cy + 6, 38, "Clear", pal.text_primary, None);
            fb.fill_rounded_rect(close_x, cy + 3, 18, 14, 4, Color::rgb(138, 54, 64));
            fb.draw_str_centered(close_x, cy + 6, 18, "X", color::WHITE, None);

            let tgt_max = right_bound.saturating_sub(hx + 8);
            if tgt_max >= 28 && !self.build_console.last_build_target.is_empty() {
                let leaf = self
                    .build_console
                    .last_build_target
                    .rsplit('/')
                    .next()
                    .unwrap_or(self.build_console.last_build_target.as_str());
                fb.draw_str_clipped(hx, cy + 6, tgt_max, leaf, pal.text_muted, None);
            }

            let body_y = cy + 22;
            let max_vis = console_h.saturating_sub(24) / 12;
            let text_max = c_w.saturating_sub(16);
            if self.build_console.output_lines.is_empty() {
                fb.draw_str_clipped(
                    cx + 8,
                    body_y + 2,
                    text_max,
                    i18n::tr(
                        "Press Run (F5) to build & execute C/C++20 in Ring-3.",
                        "按 Run (F5) 在 Ring-3 中编译并运行 C/C++20。",
                    ),
                    pal.text_muted,
                    None,
                );
            } else {
                let skip = self
                    .build_console
                    .scroll
                    .min(self.build_console.output_lines.len().saturating_sub(1));
                for (slot, line) in self
                    .build_console
                    .output_lines
                    .iter()
                    .skip(skip)
                    .take(max_vis.max(1))
                    .enumerate()
                {
                    let ry = body_y + slot * 12;
                    let col = match parse_gcc_diagnostic_line(line.as_str()) {
                        Some((_, _, true)) => {
                            if is_light {
                                Color::rgb(196, 32, 32)
                            } else {
                                Color::rgb(255, 118, 118)
                            }
                        }
                        Some((_, _, false)) => {
                            if is_light {
                                Color::rgb(176, 108, 12)
                            } else {
                                Color::rgb(245, 184, 58)
                            }
                        }
                        None if line.starts_with('[') && line.contains("OK") => {
                            if is_light {
                                Color::rgb(24, 132, 66)
                            } else {
                                Color::rgb(112, 224, 148)
                            }
                        }
                        None => pal.text_primary,
                    };
                    fb.draw_str_clipped(cx + 8, ry + 1, text_max, line.as_str(), col, None);
                }
            }
        }

        fb.fill_rect(ox, sb.sy, cw, NOTEPAD_STATUS_BAR_H, pal.title_inactive);
        fb.draw_hline(ox, sb.sy, cw, pal.win_border);

        let (ln, col) = cursor_line_col(self.text.as_str(), self.cursor_pos);
        let words = count_words(self.text.as_str());
        let chars_cnt = self.text.chars().count();
        let left_info = if let Some((s, e)) = sel_range {
            let sel_chars = self.text[s..e].chars().count();
            if cw >= 420 {
                format!("Ln {}, Col {} | {}w/{}c ({} sel)", ln, col, words, chars_cnt, sel_chars)
            } else {
                format!("Ln {}, Col {} ({} sel)", ln, col, sel_chars)
            }
        } else if cw >= 310 {
            format!("Ln {}, Col {} | {}w/{}c", ln, col, words, chars_cnt)
        } else {
            format!("L{} C{}", ln, col)
        };
        let left_limit_x = if sb.show_wrap_btn {
            sb.wrap_x
        } else if sb.show_ln_btn {
            sb.ln_x
        } else {
            ox + cw.saturating_sub(64)
        };
        let left_max = left_limit_x.saturating_sub(ox + 12);
        fb.draw_str_clipped(ox + 8, sb.sy + 6, left_max, &left_info, pal.text_muted, None);

        if sb.show_wrap_btn {
            let wrap_bg = if self.word_wrap { pal.accent } else { btn_idle };
            fb.fill_rounded_rect(sb.wrap_x, sb.sy + 3, sb.wrap_w, 14, 4, wrap_bg);
            fb.draw_str_centered(
                sb.wrap_x,
                sb.sy + 6,
                sb.wrap_w,
                "Wrap",
                if self.word_wrap { color::WHITE } else { pal.text_muted },
                None,
            );
        }

        if sb.show_ln_btn {
            let ln_bg = if self.show_line_nums { pal.accent } else { btn_idle };
            fb.fill_rounded_rect(sb.ln_x, sb.sy + 3, sb.ln_w, 14, 4, ln_bg);
            fb.draw_str_centered(
                sb.ln_x,
                sb.sy + 6,
                sb.ln_w,
                "LN",
                if self.show_line_nums { color::WHITE } else { pal.text_muted },
                None,
            );
        }

        if sb.show_meta {
            let has_ttf = ttf::info().is_some();
            if has_ttf {
                let meta = format!("UTF-8 · LF · {}", lang.label());
                ttf::draw_str(fb, sb.meta_x, sb.sy + 4, &meta, 10, pal.text_muted, sb.meta_w);
            } else {
                let meta = format!("UTF-8 | LF | {}", lang.label());
                fb.draw_str_clipped(sb.meta_x, sb.sy + 6, sb.meta_w, &meta, pal.text_muted, None);
            }
        }

        let (mode_lbl, mode_col) = if self.read_only {
            ("RO", Color::rgb(208, 128, 16))
        } else if self.find_open {
            ("FIND", Color::rgb(208, 128, 16))
        } else if self.mode == NotepadMode::Preview {
            ("PREVIEW", pal.accent_bright)
        } else {
            ("EDIT", Color::rgb(34, 168, 76))
        };
        let mw = font::text_width(mode_lbl);
        fb.draw_str_clipped(ox + cw - mw - 8, sb.sy + 6, mw, mode_lbl, mode_col, None);

        // Frosted Open File Picker Modal Overlay
        if self.file_picker_open {
            self.render_file_picker_modal(fb, ox, oy, cw, ch, blink, pal, is_light);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_file_picker_modal(
        &self,
        fb: &mut Framebuffer,
        ox: usize,
        oy: usize,
        cw: usize,
        ch: usize,
        blink: bool,
        pal: ThemePalette,
        is_light: bool,
    ) {
        let top_y = oy + TOOLBAR_H + NOTEPAD_TAB_BAR_H;
        let dim_h = ch.saturating_sub(TOOLBAR_H + NOTEPAD_TAB_BAR_H + NOTEPAD_STATUS_BAR_H);
        let scrim = if is_light {
            Color::rgb(20, 26, 38)
        } else {
            Color::rgb(4, 6, 12)
        };
        fb.fill_rect_alpha(ox, top_y, cw, dim_h, scrim, 110);

        let fp = compute_file_picker_rect(ox, oy, cw, ch);
        let card_bg = if is_light {
            Color::rgb(248, 250, 254)
        } else {
            Color::rgb(24, 30, 44)
        };
        let input_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(14, 18, 28)
        };
        fb.fill_rounded_rect_alpha(fp.x, fp.y, fp.w, fp.h, 8, card_bg, 242);
        fb.draw_rounded_rect_outline(fp.x, fp.y, fp.w, fp.h, 8, pal.win_border_active);

        ttf::draw_str(
            fb,
            fp.x + 10,
            fp.y + 6,
            i18n::tr("Open File (RAMFS & /disk)", "打开文件 (RAMFS & /disk)"),
            12,
            pal.text_primary,
            fp.w.saturating_sub(44),
        );
        draw_button(fb, fp.close_x, fp.close_y, 18, 16, "X", Color::rgb(138, 54, 64));
        fb.draw_hline(fp.x + 1, fp.y + 23, fp.w.saturating_sub(2), pal.win_border);

        // Filter input box
        let fx = fp.x + 10;
        let fw = fp.w.saturating_sub(20);
        fb.fill_rounded_rect(fx, fp.filter_y, fw, 20, 5, input_bg);
        fb.draw_rounded_rect_outline(fx, fp.filter_y, fw, 20, 5, pal.accent);
        fb.draw_focus_ring_aa(fx, fp.filter_y, fw, 20, 5, pal.accent);
        fb.draw_str_clipped(fx + 6, fp.filter_y + 6, 56, "Filter:", pal.text_muted, None);
        let qx = fx + 64;
        let qmax = fw.saturating_sub(72);
        fb.draw_str_clipped(qx, fp.filter_y + 6, qmax, self.file_picker_filter.as_str(), pal.text_primary, None);
        if blink {
            let cx = qx + font::text_width(self.file_picker_filter.as_str()).min(qmax.saturating_sub(2));
            fb.fill_rect(cx, fp.filter_y + 5, 2, 10, pal.accent);
        }

        // Scrollable file list
        let files = self.list_picker_files();
        if files.is_empty() {
            ttf::draw_str(
                fb,
                fp.x + 14,
                fp.list_y + 8,
                i18n::tr("No matching text files", "无匹配的文本文件"),
                11,
                pal.text_muted,
                fp.w.saturating_sub(28),
            );
            return;
        }
        let skip = self.file_picker_scroll.min(files.len().saturating_sub(1));
        for (slot, (path, size, ro)) in files.iter().skip(skip).take(fp.max_rows).enumerate() {
            let abs_i = skip + slot;
            let ry = fp.list_y + slot * fp.row_h;
            let selected = abs_i == self.file_picker_sel;
            if selected {
                fb.fill_rounded_rect(fp.x + 8, ry + 1, fp.w.saturating_sub(16), fp.row_h - 2, 5, pal.accent);
            }
            let badge = EditorLang::from_filename(path.as_str()).short_badge();
            let badge_bg = if selected { Color::rgb(255, 255, 255) } else { pal.surface_alt };
            let badge_fg = if selected { pal.accent } else { pal.accent_bright };
            fb.fill_rounded_rect(fp.x + 12, ry + 4, 28, 14, 3, badge_bg);
            fb.draw_str_centered(fp.x + 12, ry + 7, 28, badge, badge_fg, None);

            let fg = if selected { color::WHITE } else { pal.text_primary };
            let muted = if selected { Color::rgb(220, 236, 255) } else { pal.text_muted };
            let meta = if *ro {
                format!("{}B RO", size)
            } else {
                format!("{}B", size)
            };
            let mw = font::text_width(&meta).min(68);
            let name_x = fp.x + 46;
            let name_w = fp.w.saturating_sub(64 + mw);
            ttf::draw_str(fb, name_x, ry + 5, path.as_str(), 11, fg, name_w);
            fb.draw_str_clipped(fp.x + fp.w - mw - 12, ry + 7, mw, &meta, muted, None);
        }
    }

    fn render_markdown_preview(
        &self,
        fb: &mut Framebuffer,
        ex: usize,
        ey: usize,
        ew: usize,
        eh: usize,
        pal: ThemePalette,
    ) {
        let is_light = pal.win_bg.r > 180;
        let px = ex + 10;
        let max_w = ew.saturating_sub(26);
        if max_w < 24 {
            return;
        }
        let max_y = ey + eh.saturating_sub(8);
        let fq = if self.find_open {
            self.find_query.as_str()
        } else {
            ""
        };
        let code_bg = if is_light {
            Color::rgb(238, 241, 248)
        } else {
            Color::rgb(18, 26, 40)
        };
        let code_fg = if is_light {
            Color::rgb(24, 118, 62)
        } else {
            color::TERM_GREEN
        };

        let items = parse_markdown_lines(self.text.as_str());
        let skip = self.scroll_row.min(items.len().saturating_sub(1));
        let mut cy = ey + 8;
        let mut rendered = 0usize;
        for kind in items.iter().skip(skip) {
            if cy >= max_y {
                break;
            }
            rendered += 1;
            match *kind {
                MdLineKind::CodeFence => {
                    cy += 4;
                }
                MdLineKind::Blank => {
                    cy += 8;
                }
                MdLineKind::Rule => {
                    let ly = cy + 4;
                    if ly < max_y {
                        fb.draw_hline(px, ly, max_w, pal.win_border);
                    }
                    cy += 11;
                }
                MdLineKind::H1(t) => {
                    if cy + 16 > max_y {
                        break;
                    }
                    fb.fill_rect(px, cy.saturating_sub(1), 3, 12, pal.accent_bright);
                    draw_md_inline(fb, px + 8, cy + 1, max_w.saturating_sub(8), t, pal.text_primary, true, fq, self.find_case_sensitive);
                    fb.draw_hline(px, cy + 14, max_w, pal.win_border_active);
                    cy += 20;
                }
                MdLineKind::H2(t) => {
                    if cy + 14 > max_y {
                        break;
                    }
                    draw_md_inline(fb, px, cy, max_w, t, pal.accent_bright, true, fq, self.find_case_sensitive);
                    fb.draw_hline(px, cy + 12, max_w, pal.win_border);
                    cy += 17;
                }
                MdLineKind::H3(t) => {
                    if cy + 12 > max_y {
                        break;
                    }
                    draw_md_inline(fb, px, cy, max_w, t, Color::rgb(208, 128, 16), true, fq, self.find_case_sensitive);
                    cy += 15;
                }
                MdLineKind::Check(done, t) => {
                    if cy + 12 > max_y {
                        break;
                    }
                    let cx2 = (px + 7) as isize * 2;
                    let cy2 = (cy + 5) as isize * 2;
                    if done {
                        fb.draw_circle_aa(cx2, cy2, 11, pal.accent);
                        fb.draw_line_aa((px + 4) as i64, (cy + 5) as i64, (px + 6) as i64, (cy + 8) as i64, 14, color::WHITE, 245);
                        fb.draw_line_aa((px + 6) as i64, (cy + 8) as i64, (px + 10) as i64, (cy + 3) as i64, 14, color::WHITE, 245);
                    } else {
                        fb.draw_ring_aa(cx2, cy2, 11, 8, pal.text_muted, 230);
                    }
                    let fg = if done { pal.text_muted } else { pal.text_primary };
                    draw_md_inline(fb, px + 18, cy, max_w.saturating_sub(18), t, fg, false, fq, self.find_case_sensitive);
                    cy += 15;
                }
                MdLineKind::Bullet(t) => {
                    if cy + 10 > max_y {
                        break;
                    }
                    fb.fill_rounded_rect(px + 4, cy + 2, 4, 4, 2, pal.accent_bright);
                    draw_md_inline(fb, px + 14, cy, max_w.saturating_sub(14), t, pal.text_primary, false, fq, self.find_case_sensitive);
                    cy += 14;
                }
                MdLineKind::Quote(t) => {
                    if cy + 10 > max_y {
                        break;
                    }
                    fb.fill_rect(px + 2, cy.saturating_sub(1), 3, 12, pal.accent);
                    draw_md_inline(fb, px + 10, cy, max_w.saturating_sub(10), t, pal.text_muted, false, fq, self.find_case_sensitive);
                    cy += 14;
                }
                MdLineKind::CodeLine(t) => {
                    if cy + 12 > max_y {
                        break;
                    }
                    fb.fill_rect(px, cy.saturating_sub(2), max_w, 13, code_bg);
                    fb.fill_rect(px, cy.saturating_sub(2), 2, 13, code_fg);
                    fb.draw_str_clipped(px + 7, cy, max_w.saturating_sub(10), t, code_fg, None);
                    cy += 13;
                }
                MdLineKind::Body(t) => {
                    if cy + 10 > max_y {
                        break;
                    }
                    draw_md_inline(fb, px, cy, max_w, t, pal.text_primary, false, fq, self.find_case_sensitive);
                    cy += 14;
                }
            }
        }
        fb.draw_apple_scrollbar(
            ex + ew.saturating_sub(9),
            ey + 4,
            eh.saturating_sub(8),
            skip,
            rendered.max(1),
            items.len(),
            self.hover_scrollbar,
            !is_light,
        );
    }
}

/// Built-in verification for the upgraded `NotepadApp` (cursor ops, Markdown, Find, and `%PDF-1.4`).
#[allow(dead_code)]
pub fn notepad_upgrade_selftest() -> bool {
    let mut app = NotepadApp::new();
    app.read_only = false;
    app.text.clear();
    app.cursor_pos = 0;
    app.select_all = false;
    app.mode = NotepadMode::Edit;
    app.find_open = false;
    app.find_focus = false;

    // 1. Mid-string cursor insert/delete/arrow + UTF-8 safety
    if !app.insert_text("Hello World") || app.cursor_pos != 11 {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: initial insert");
        return false;
    }
    let _ = app.handle_key(KeyEvent::Home);
    if app.cursor_pos != 0 {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: Home");
        return false;
    }
    for _ in 0..5 {
        let _ = app.handle_key(KeyEvent::Right);
    }
    if app.cursor_pos != 5 {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: Right*5");
        return false;
    }
    let _ = app.handle_key(KeyEvent::Char(b','));
    if app.text != "Hello, World" || app.cursor_pos != 6 {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: mid-insert");
        return false;
    }
    let _ = app.handle_key(KeyEvent::End);
    let _ = app.handle_key(KeyEvent::Enter);
    let _ = app.insert_text("Line2");
    let _ = app.handle_key(KeyEvent::Up);
    let _ = app.handle_key(KeyEvent::Home);
    let _ = app.handle_key(KeyEvent::Delete);
    let _ = app.handle_key(KeyEvent::End);
    let _ = app.handle_key(KeyEvent::Backspace);
    if app.text != "ello, Worl\nLine2" {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: nav/del/bs got={:?}", app.text);
        return false;
    }
    // Multi-byte UTF-8 boundary check
    let _ = app.handle_key(KeyEvent::Ctrl(b'a'));
    let _ = app.handle_key(KeyEvent::Backspace);
    let _ = app.insert_text("你好");
    let _ = app.handle_key(KeyEvent::Left);
    let _ = app.handle_key(KeyEvent::Backspace);
    if app.text != "好" {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: utf8 got={:?}", app.text);
        return false;
    }

    // 2. Markdown parsing check
    let md_sample = "# Title\n## Sub\n- item\n`code`\n---\n> quote\n```\nlet x = 1;\n```";
    let parsed = parse_markdown_lines(md_sample);
    let md_ok = parsed.len() == 9
        && matches!(parsed[0], MdLineKind::H1("Title"))
        && matches!(parsed[1], MdLineKind::H2("Sub"))
        && matches!(parsed[2], MdLineKind::Bullet("item"))
        && matches!(parsed[3], MdLineKind::Body("`code`"))
        && matches!(parsed[4], MdLineKind::Rule)
        && matches!(parsed[5], MdLineKind::Quote("quote"))
        && matches!(parsed[6], MdLineKind::CodeFence)
        && matches!(parsed[7], MdLineKind::CodeLine("let x = 1;"))
        && matches!(parsed[8], MdLineKind::CodeFence);
    if !md_ok {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: markdown parse");
        return false;
    }

    // 3. Find match counting & keyboard toggle
    app.text = String::from("Alpha beta ALPHA\nalpha!");
    app.cursor_pos = 0;
    let matches = find_all_matches(app.text.as_str(), "alpha");
    if matches.len() != 3 || matches[0] != (0, 5) || matches[1] != (11, 16) || matches[2] != (17, 22) {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: find count={}", matches.len());
        return false;
    }
    let _ = app.handle_key(KeyEvent::Ctrl(b'f'));
    if !app.find_open || !app.find_focus {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: find open");
        return false;
    }
    let _ = app.insert_text("alpha");
    if app.cursor_pos != 0 {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: find jump0");
        return false;
    }
    let _ = app.handle_key(KeyEvent::Enter);
    if app.cursor_pos != 11 {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: find jump1");
        return false;
    }
    let _ = app.handle_key(KeyEvent::Escape);
    if app.find_open {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: find close");
        return false;
    }

    // 4. Undo/Redo (bounded 32), 4-space Tab, Copy/Paste, and scroll_by assertions
    app.undo_stack.clear();
    app.redo_stack.clear();
    app.text.clear();
    app.cursor_pos = 0;
    app.select_all = false;
    let _ = app.insert_text("first");
    let _ = app.handle_key(KeyEvent::Enter);
    let _ = app.handle_key(KeyEvent::Tab);
    let _ = app.insert_text("second");
    if app.text != "first\n    second" {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: tab4 got={:?}", app.text);
        return false;
    }
    if !app.handle_key(KeyEvent::Ctrl(b'z')) || app.text != "first\n    " {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: undo1");
        return false;
    }
    if !app.handle_key(KeyEvent::Ctrl(b'y')) || app.text != "first\n    second" {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: redo1");
        return false;
    }
    let prev_clip = clipboard::get();
    let _ = app.handle_key(KeyEvent::Home);
    let _ = app.handle_key(KeyEvent::Ctrl(b'c'));
    let _ = app.handle_key(KeyEvent::End);
    let _ = app.handle_key(KeyEvent::Enter);
    let _ = app.handle_key(KeyEvent::Ctrl(b'v'));
    let clip_ok = app.text == "first\n    second\n    second";
    clipboard::set(prev_clip.as_str());
    if !clip_ok {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: clip got={:?}", app.text);
        return false;
    }
    app.scroll_row = 0;
    let s1 = app.scroll_by(4);
    let s2 = app.scroll_row == 4 && !app.follow_cursor;
    let s3 = app.scroll_by(-10) && app.scroll_row == 0 && !app.scroll_by(-1) && !app.scroll_by(0);
    if !s1 || !s2 || !s3 {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: scroll_by");
        return false;
    }
    // Verify undo stack stays bounded at NOTEPAD_UNDO_CAP
    for _ in 0..(NOTEPAD_UNDO_CAP + 8) {
        let _ = app.handle_key(KeyEvent::Char(b'x'));
    }
    if app.undo_stack.len() > NOTEPAD_UNDO_CAP {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: undo cap");
        return false;
    }

    // 5. Pure-buffer %PDF-1.4 export check (zero dirty VFS files)
    let pdf = export_text_to_pdf_bytes(
        "WMOS Document",
        "# Hello\nBody (escaped) \\ test\n---\n- bullet\n```\ncode()\n```",
    );
    let has_hdr = pdf.starts_with(b"%PDF-1.4\n");
    let has_xref = pdf.windows(6).any(|w| w == b"\nxref\n");
    let has_eof = pdf.ends_with(b"%%EOF\n") || pdf.ends_with(b"%%EOF");
    let has_obj1 = pdf.windows(7).any(|w| w == b"1 0 obj");
    if !has_hdr || !has_xref || !has_eof || !has_obj1 {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: pdf invalid len={}", pdf.len());
        return false;
    }

    // Verify startxref offset points directly to "xref\n" (parse ASCII tail; PDF header contains binary bytes).
    let sx_ok = pdf
        .windows(10)
        .rposition(|w| w == b"startxref\n")
        .and_then(|pos| core::str::from_utf8(&pdf[pos + 10..]).ok())
        .and_then(|tail| tail.lines().next())
        .and_then(|n| n.trim().parse::<usize>().ok())
        .map_or(false, |off| pdf.get(off..off + 5) == Some(b"xref\n"));
    if !sx_ok {
        crate::serial_println!("[wmos] notepad_v56 selftest fail: pdf startxref mismatch");
        return false;
    }

    crate::serial_println!(
        "[wmos] notepad_v56 selftest ok cursor=ok md=ok find=ok undo=ok clip=ok scroll=ok pdf_bytes={}",
        pdf.len()
    );
    true
}

pub enum FilesAction {
    OpenFile(String),
    OpenMedia(String),
    EditImage(String),
    LaunchPkg(String),
    ExecElf(String),
    SetWallpaper(String),
    PinShortcut(String),
    OpenShortcut(String),
    InstallPkg(String),
    InstallWapp(String),
    OpenDesktop(String),
    #[allow(dead_code)]
    OpenPdf(String),
    #[allow(dead_code)]
    OpenArchive(String),
    #[allow(dead_code)]
    AirDropFile(String),
    #[allow(dead_code)]
    PrintFile(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FinderSortCol {
    Name,
    Size,
    Type,
}

#[derive(Clone)]
struct FinderItem {
    name: String,
    full_path: String,
    is_disk: bool,
    is_dir: bool,
    is_app: bool,
    is_img: bool,
    is_lnk: bool,
    size: usize,
}

const FINDER_SIDEBAR_W: usize = 114;
const FINDER_SIDEBAR_ROW_H: usize = 18;
const FINDER_SIDEBAR_ROW_STEP: usize = 19;
const FINDER_CRUMB_H: usize = 22;
const FINDER_COL_HDR_H: usize = 18;
const FINDER_PREVIEW_H: usize = 44;
const FINDER_STATUS_H: usize = 20;
const FINDER_INSPECTOR_W: usize = 166;

#[derive(Clone, Copy)]
struct FinderSidebarItem {
    label: &'static str,
    label_zh: &'static str,
    target: &'static str,
    symbol: icons::SfSymbolKind,
    icon_color: Color,
    is_location: bool,
}

#[derive(Clone, Copy)]
struct FinderSidebarRow {
    idx: usize,
    y: usize,
    item: FinderSidebarItem,
}

const FINDER_FAVORITES_ITEMS: [FinderSidebarItem; 7] = [
    FinderSidebarItem {
        label: "Recents",
        label_zh: "最近项目",
        target: "",
        symbol: icons::SfSymbolKind::ClockDial,
        icon_color: Color::rgb(0, 122, 255),
        is_location: false,
    },
    FinderSidebarItem {
        label: "Desktop",
        label_zh: "桌面",
        target: "home/wmos/Desktop",
        symbol: icons::SfSymbolKind::AirPlay,
        icon_color: Color::rgb(0, 122, 255),
        is_location: false,
    },
    FinderSidebarItem {
        label: "Documents",
        label_zh: "文稿",
        target: "home/wmos/Documents",
        symbol: icons::SfSymbolKind::HomeOutline,
        icon_color: Color::rgb(0, 122, 255),
        is_location: false,
    },
    FinderSidebarItem {
        label: "Downloads",
        label_zh: "下载",
        target: "home/wmos/Downloads",
        symbol: icons::SfSymbolKind::Globe,
        icon_color: Color::rgb(0, 122, 255),
        is_location: false,
    },
    FinderSidebarItem {
        label: "Pictures",
        label_zh: "图片",
        target: "home/wmos/Pictures",
        symbol: icons::SfSymbolKind::Sparkles,
        icon_color: Color::rgb(50, 173, 230),
        is_location: false,
    },
    FinderSidebarItem {
        label: "Music",
        label_zh: "音乐",
        target: "home/wmos/Music",
        symbol: icons::SfSymbolKind::SpeakerWave,
        icon_color: Color::rgb(255, 45, 85),
        is_location: false,
    },
    FinderSidebarItem {
        label: "Videos",
        label_zh: "影片",
        target: "home/wmos/Movies",
        symbol: icons::SfSymbolKind::Sliders,
        icon_color: Color::rgb(88, 86, 214),
        is_location: false,
    },
];

const FINDER_LOC_DISK: FinderSidebarItem = FinderSidebarItem {
    label: "Disk",
    label_zh: "系统磁盘",
    target: "disk",
    symbol: icons::SfSymbolKind::CubeTransparent,
    icon_color: Color::rgb(0, 122, 255),
    is_location: true,
};
const FINDER_LOC_USB: FinderSidebarItem = FinderSidebarItem {
    label: "USB",
    label_zh: "USB 优盘",
    target: "usb",
    symbol: icons::SfSymbolKind::AntennaWaves,
    icon_color: Color::rgb(52, 199, 89),
    is_location: true,
};
const FINDER_LOC_GCC: FinderSidebarItem = FinderSidebarItem {
    label: "/opt/gcc",
    label_zh: "GCC 工具链",
    target: "opt/gcc",
    symbol: icons::SfSymbolKind::CpuChip,
    icon_color: Color::rgb(255, 149, 0),
    is_location: true,
};
const FINDER_LOC_EXT4: FinderSidebarItem = FinderSidebarItem {
    label: "/ext4",
    label_zh: "ext4 磁盘",
    target: "ext4",
    symbol: icons::SfSymbolKind::LockShield,
    icon_color: Color::rgb(99, 102, 241),
    is_location: true,
};
const FINDER_LOC_TRASH: FinderSidebarItem = FinderSidebarItem {
    label: "Trash",
    label_zh: "废纸篓",
    target: ".Trash",
    symbol: icons::SfSymbolKind::ArrowRefresh,
    icon_color: Color::rgb(142, 142, 147),
    is_location: true,
};

// ============================================================================
// WMOS v92.0.0: Finder View Modes, 7-Color Tags, Smart Folders & Quick Look
// ============================================================================

/// Display mode for the macOS Sequoia Finder content pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinderViewMode {
    List,
    Grid,
    Columns,
}

impl FinderViewMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::List => "List",
            Self::Grid => "Grid",
            Self::Columns => "Cols",
        }
    }

    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::List => "列表",
            Self::Grid => "网格",
            Self::Columns => "分栏",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::List => Self::Grid,
            Self::Grid => Self::Columns,
            Self::Columns => Self::List,
        }
    }
}

/// Classic 7 macOS Finder tag colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinderTagColor {
    Red,
    Orange,
    Yellow,
    Green,
    Blue,
    Purple,
    Gray,
}

impl FinderTagColor {
    pub const ALL: [FinderTagColor; 7] = [
        FinderTagColor::Red,
        FinderTagColor::Orange,
        FinderTagColor::Yellow,
        FinderTagColor::Green,
        FinderTagColor::Blue,
        FinderTagColor::Purple,
        FinderTagColor::Gray,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Red => "Red",
            Self::Orange => "Orange",
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Blue => "Blue",
            Self::Purple => "Purple",
            Self::Gray => "Gray",
        }
    }

    #[allow(dead_code)]
    pub const fn label_zh(self) -> &'static str {
        match self {
            Self::Red => "红色",
            Self::Orange => "橙色",
            Self::Yellow => "黄色",
            Self::Green => "绿色",
            Self::Blue => "蓝色",
            Self::Purple => "紫色",
            Self::Gray => "灰色",
        }
    }

    pub const fn rgb(self) -> Color {
        match self {
            Self::Red => Color::rgb(255, 69, 58),
            Self::Orange => Color::rgb(255, 159, 10),
            Self::Yellow => Color::rgb(255, 214, 10),
            Self::Green => Color::rgb(48, 209, 88),
            Self::Blue => Color::rgb(10, 132, 255),
            Self::Purple => Color::rgb(191, 90, 242),
            Self::Gray => Color::rgb(152, 152, 157),
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "red" => Some(Self::Red),
            "orange" => Some(Self::Orange),
            "yellow" => Some(Self::Yellow),
            "green" => Some(Self::Green),
            "blue" => Some(Self::Blue),
            "purple" => Some(Self::Purple),
            "gray" | "grey" => Some(Self::Gray),
            _ => None,
        }
    }
}

/// Smart Folder preset query filters for Finder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum FinderSmartFolder {
    None,
    AllTags,
    SourceCode,
    Images,
    Documents,
    Media,
    Archives,
}

impl FinderSmartFolder {
    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::AllTags => "Tagged",
            Self::SourceCode => "Source Code",
            Self::Images => "Images",
            Self::Documents => "Documents",
            Self::Media => "Media",
            Self::Archives => "Archives",
        }
    }

    pub fn matches(self, item_name: &str, tags: &[FinderTagColor]) -> bool {
        let low = item_name.to_ascii_lowercase();
        match self {
            Self::None => true,
            Self::AllTags => !tags.is_empty(),
            Self::SourceCode => matches!(
                EditorLang::from_filename(&low),
                EditorLang::Rust
                    | EditorLang::C
                    | EditorLang::Cpp
                    | EditorLang::JavaScript
                    | EditorLang::Python
                    | EditorLang::Shell
                    | EditorLang::Html
            ),
            Self::Images => wallpaper::is_image_path(&low),
            Self::Documents => {
                low.ends_with(".pdf")
                    || low.ends_with(".md")
                    || low.ends_with(".txt")
                    || low.ends_with(".doc")
                    || low.ends_with(".rtf")
            }
            Self::Media => crate::gfx::media::is_media_file(&low),
            Self::Archives => {
                low.ends_with(".tar")
                    || low.ends_with(".tar.gz")
                    || low.ends_with(".tgz")
                    || low.ends_with(".zip")
                    || low.ends_with(".gz")
            }
        }
    }
}

/// Content classification for the frosted Sequoia Quick Look modal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickLookKind {
    Image,
    Media,
    Pdf,
    Archive,
    SourceCode,
    Text,
    Directory,
    Binary,
}

impl QuickLookKind {
    pub fn classify(name: &str, is_dir: bool) -> Self {
        if is_dir {
            return Self::Directory;
        }
        let low = name.to_ascii_lowercase();
        if wallpaper::is_image_path(&low) {
            Self::Image
        } else if crate::gfx::media::is_media_file(&low) {
            Self::Media
        } else if low.ends_with(".pdf") {
            Self::Pdf
        } else if low.ends_with(".tar")
            || low.ends_with(".tar.gz")
            || low.ends_with(".tgz")
            || low.ends_with(".zip")
            || low.ends_with(".gz")
        {
            Self::Archive
        } else {
            match EditorLang::from_filename(&low) {
                EditorLang::C
                | EditorLang::Cpp
                | EditorLang::Rust
                | EditorLang::JavaScript
                | EditorLang::Python
                | EditorLang::Html
                | EditorLang::Shell => Self::SourceCode,
                EditorLang::Markdown | EditorLang::Config => Self::Text,
                EditorLang::Plain if low.ends_with(".txt") || low.ends_with(".log") => Self::Text,
                EditorLang::Plain => Self::Binary,
            }
        }
    }

    pub const fn badge(self) -> &'static str {
        match self {
            Self::Image => "IMAGE",
            Self::Media => "MEDIA",
            Self::Pdf => "PDF",
            Self::Archive => "ARCHIVE",
            Self::SourceCode => "CODE",
            Self::Text => "TEXT",
            Self::Directory => "FOLDER",
            Self::Binary => "BINARY",
        }
    }
}

fn count_pdf_pages_fast(bytes: &[u8]) -> usize {
    if bytes.len() < 8 || !bytes.starts_with(b"%PDF") {
        return 0;
    }
    let needle = b"/Type /Page";
    let mut count = 0usize;
    let mut i = 0usize;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let next_b = bytes.get(i + needle.len()).copied().unwrap_or(b' ');
            if next_b != b's' {
                count += 1;
            }
            i += needle.len();
        } else {
            i += 1;
        }
    }
    count.max(1)
}

fn scan_archive_entries_preview(bytes: &[u8], name_low: &str) -> Vec<String> {
    let mut lines = Vec::new();
    if name_low.ends_with(".zip") || bytes.starts_with(b"PK\x03\x04") {
        let mut off = 0usize;
        while off + 30 <= bytes.len() && lines.len() < 16 {
            if &bytes[off..off + 4] != b"PK\x03\x04" {
                break;
            }
            let comp_sz = u32::from_le_bytes([
                bytes[off + 18],
                bytes[off + 19],
                bytes[off + 20],
                bytes[off + 21],
            ]) as usize;
            let fn_len = u16::from_le_bytes([bytes[off + 26], bytes[off + 27]]) as usize;
            let ex_len = u16::from_le_bytes([bytes[off + 28], bytes[off + 29]]) as usize;
            let fn_start = off + 30;
            let fn_end = fn_start.saturating_add(fn_len).min(bytes.len());
            let entry_name = String::from_utf8_lossy(&bytes[fn_start..fn_end]);
            lines.push(format!("{}  ({} B)", entry_name, comp_sz));
            let next_off = fn_start.saturating_add(fn_len).saturating_add(ex_len).saturating_add(comp_sz);
            if next_off <= off {
                break;
            }
            off = next_off;
        }
    } else if bytes.len() >= 512 && name_low.ends_with(".tar") {
        let mut off = 0usize;
        while off + 512 <= bytes.len() && lines.len() < 16 {
            let hdr = &bytes[off..off + 512];
            if hdr.iter().all(|&b| b == 0) {
                break;
            }
            let end_n = hdr[..100].iter().position(|&b| b == 0).unwrap_or(100);
            let entry_name = String::from_utf8_lossy(&hdr[..end_n]);
            let sz_raw = core::str::from_utf8(&hdr[124..136]).unwrap_or("").trim_matches(|c| c == '\0' || c == ' ');
            let sz = usize::from_str_radix(sz_raw, 8).unwrap_or(0);
            lines.push(format!("{}  ({} B)", entry_name, sz));
            let blocks = (sz + 511) / 512;
            off = off.saturating_add(512 + blocks * 512);
        }
    }
    if lines.is_empty() {
        lines.push(format!("Compressed archive ({} bytes)", bytes.len()));
    }
    lines
}

/// Modal Quick Look state triggered by `Space` or the Quick Look eye button.
#[derive(Clone, Debug)]
pub struct QuickLookState {
    pub open: bool,
    pub kind: QuickLookKind,
    pub path: String,
    pub title: String,
    pub scroll: usize,
    pub size_bytes: usize,
    pub detail_lines: Vec<String>,
    pub source_lang: &'static str,
    pub page_count: usize,
}

impl QuickLookState {
    pub fn new() -> Self {
        Self {
            open: false,
            kind: QuickLookKind::Text,
            path: String::new(),
            title: String::new(),
            scroll: 0,
            size_bytes: 0,
            detail_lines: Vec::new(),
            source_lang: "Plain",
            page_count: 0,
        }
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn scroll_by(&mut self, delta: isize) {
        if delta < 0 {
            self.scroll = self.scroll.saturating_sub((-delta) as usize);
        } else {
            let max_s = self.detail_lines.len().saturating_sub(1);
            self.scroll = self.scroll.saturating_add(delta as usize).min(max_s);
        }
    }

    /// Populates Quick Look directly from in-memory bytes (deterministic & zero-IO for selftests).
    pub fn load_bytes(&mut self, path: &str, name: &str, is_dir: bool, bytes: &[u8]) {
        self.path = String::from(path);
        self.title = String::from(name);
        self.scroll = 0;
        self.size_bytes = bytes.len();
        self.kind = QuickLookKind::classify(name, is_dir);
        self.source_lang = EditorLang::from_filename(name).label();
        self.page_count = 0;
        self.detail_lines.clear();

        let low = name.to_ascii_lowercase();
        match self.kind {
            QuickLookKind::Directory => {
                self.detail_lines.push(format!("Folder: /{}", path));
                self.detail_lines.push(String::from("Press Enter or click to inspect contents"));
            }
            QuickLookKind::Image => {
                if let Ok(img) = wallpaper::decode_image(bytes) {
                    self.detail_lines.push(format!(
                        "{}  {}x{} px  ({} B)",
                        img.format, img.src_width, img.src_height, bytes.len()
                    ));
                } else {
                    self.detail_lines.push(format!("Image asset ({} B)", bytes.len()));
                }
            }
            QuickLookKind::Media => {
                let meta = crate::gfx::media::parse_id3_metadata(bytes);
                if !meta.title.is_empty() {
                    self.detail_lines.push(format!("Title: {}", meta.title));
                }
                if !meta.artist.is_empty() {
                    self.detail_lines.push(format!("Artist: {}", meta.artist));
                }
                if !meta.album.is_empty() {
                    self.detail_lines.push(format!("Album: {}", meta.album));
                }
                let kind_lbl = if low.ends_with(".mp4") || low.ends_with(".mkv") {
                    "Video Container (H.264/MP4)"
                } else {
                    "Audio Stream (MP3/WAV)"
                };
                self.detail_lines.push(format!("Format: {}", kind_lbl));
                self.detail_lines.push(format!("Size: {} bytes", bytes.len()));
            }
            QuickLookKind::Pdf => {
                let pages = count_pdf_pages_fast(bytes);
                self.page_count = pages;
                self.detail_lines.push(format!("PDF Document — {} page(s)", pages));
                self.detail_lines.push(format!("Size: {} bytes", bytes.len()));
                self.detail_lines.push(String::from("Open in Preview for full annotation"));
            }
            QuickLookKind::Archive => {
                self.detail_lines = scan_archive_entries_preview(bytes, &low);
            }
            QuickLookKind::SourceCode | QuickLookKind::Text => {
                let txt = core::str::from_utf8(bytes).unwrap_or("(non-UTF-8 text)");
                for line in txt.lines().take(128) {
                    self.detail_lines.push(String::from(line));
                }
                if self.detail_lines.is_empty() {
                    self.detail_lines.push(String::from("(empty file)"));
                }
            }
            QuickLookKind::Binary => {
                self.detail_lines.push(format!("Binary payload ({} bytes)", bytes.len()));
                let preview_len = bytes.len().min(64);
                let mut row = String::new();
                for (i, &b) in bytes[..preview_len].iter().enumerate() {
                    row.push_str(&format!("{:02X} ", b));
                    if (i + 1) % 8 == 0 {
                        self.detail_lines.push(row.clone());
                        row.clear();
                    }
                }
                if !row.is_empty() {
                    self.detail_lines.push(row);
                }
            }
        }
    }

    pub fn load_item(&mut self, path: &str, name: &str, is_dir: bool, size: usize) {
        if is_dir {
            self.load_bytes(path, name, true, &[]);
            self.size_bytes = size;
            return;
        }
        let data = fs::read(path).unwrap_or_default();
        self.load_bytes(path, name, false, &data);
        if data.is_empty() && size > 0 {
            self.size_bytes = size;
        }
    }
}

pub struct FilesApp {
    cwd: String,
    back_stack: Vec<String>,
    fwd_stack: Vec<String>,
    all_entries: Vec<FinderItem>,
    entries: Vec<FinderItem>,
    col_parent_entries: Vec<FinderItem>,
    col_child_entries: Vec<FinderItem>,
    selected: Option<usize>,
    scroll: usize,
    visible_rows: core::cell::Cell<usize>,
    view_grid: bool,
    view_mode: FinderViewMode,
    sort_col: FinderSortCol,
    sort_asc: bool,
    quick_look_open: bool,
    quick_look: QuickLookState,
    tags: alloc::collections::BTreeMap<String, Vec<FinderTagColor>>,
    active_tag_filter: Option<FinderTagColor>,
    smart_folder: FinderSmartFolder,
    clipboard_src: Option<String>,
    clipboard_cut: bool,
    renaming: bool,
    rename_buf: String,
    filter_active: bool,
    filter_buf: String,
    thumb_cache: Option<(String, WallpaperImage)>,
    last_click: Option<(usize, u64)>,
    next_note_id: usize,
    next_dir_id: usize,
    hover_sidebar: Option<usize>,
    hover_item: Option<usize>,
    hover_crumb: Option<usize>,
    hover_action_pill: Option<usize>,
    hover_scrollbar: bool,
    status: String,
}

impl FilesApp {
    pub fn new() -> Self {
        let mut app = Self {
            cwd: String::new(),
            back_stack: Vec::new(),
            fwd_stack: Vec::new(),
            all_entries: Vec::new(),
            entries: Vec::new(),
            col_parent_entries: Vec::new(),
            col_child_entries: Vec::new(),
            selected: None,
            scroll: 0,
            visible_rows: core::cell::Cell::new(10),
            view_grid: false,
            view_mode: FinderViewMode::List,
            sort_col: FinderSortCol::Name,
            sort_asc: true,
            quick_look_open: false,
            quick_look: QuickLookState::new(),
            tags: alloc::collections::BTreeMap::new(),
            active_tag_filter: None,
            smart_folder: FinderSmartFolder::None,
            clipboard_src: None,
            clipboard_cut: false,
            renaming: false,
            rename_buf: String::new(),
            filter_active: false,
            filter_buf: String::new(),
            thumb_cache: None,
            last_click: None,
            next_note_id: 1,
            next_dir_id: 1,
            hover_sidebar: None,
            hover_item: None,
            hover_crumb: None,
            hover_action_pill: None,
            hover_scrollbar: false,
            status: String::from("Ready"),
        };
        app.refresh();
        app
    }

    #[inline]
    fn is_archive_name(low: &str) -> bool {
        low.ends_with(".tar")
            || low.ends_with(".tar.gz")
            || low.ends_with(".tgz")
            || low.ends_with(".gz")
            || low.ends_with(".zip")
    }

    /// Returns `[(x, y, w, h); 3]` for Finder's compact action pills: `[AirDrop, Print, Archive]`.
    fn action_pill_rects(
        ex: usize,
        ew: usize,
        crumb_y: usize,
    ) -> Option<[(usize, usize, usize, usize); 3]> {
        if ew < 220 {
            return None;
        }
        let y = crumb_y + 2;
        let h = FINDER_CRUMB_H.saturating_sub(4);
        let gap = 4usize;
        let w_arc = 50usize;
        let w_prt = 40usize;
        let w_ad = 52usize;
        let x_arc = ex + ew.saturating_sub(4 + w_arc);
        let x_prt = x_arc.saturating_sub(gap + w_prt);
        let x_ad = x_prt.saturating_sub(gap + w_ad);
        Some([
            (x_ad, y, w_ad, h),
            (x_prt, y, w_prt, h),
            (x_arc, y, w_arc, h),
        ])
    }

    /// Builds dynamic Finder sidebar rows (Favorites + Locations, including `/opt/gcc` and `/ext4`
    /// when mounted) so rendering, hover tracking, and click hit-testing share exact coordinates.
    fn sidebar_rows(sb_y: usize, status_y: usize) -> (usize, Vec<FinderSidebarRow>) {
        let mut rows = Vec::with_capacity(12);
        let mut cur_y = sb_y + 17;
        let mut idx = 0usize;
        for &item in &FINDER_FAVORITES_ITEMS {
            if cur_y + FINDER_SIDEBAR_ROW_H > status_y {
                return (cur_y, rows);
            }
            rows.push(FinderSidebarRow { idx, y: cur_y, item });
            idx += 1;
            cur_y += FINDER_SIDEBAR_ROW_STEP;
        }
        let loc_hdr_y = cur_y + 3;
        cur_y = loc_hdr_y + 15;

        let mut locs: Vec<FinderSidebarItem> = Vec::with_capacity(5);
        locs.push(FINDER_LOC_DISK);
        locs.push(FINDER_LOC_USB);
        if fs::has_gcc_disk() {
            locs.push(FINDER_LOC_GCC);
        }
        if fs::is_ext4_mounted() {
            locs.push(FINDER_LOC_EXT4);
        }
        locs.push(FINDER_LOC_TRASH);

        for item in locs {
            if cur_y + FINDER_SIDEBAR_ROW_H > status_y {
                break;
            }
            rows.push(FinderSidebarRow { idx, y: cur_y, item });
            idx += 1;
            cur_y += FINDER_SIDEBAR_ROW_STEP;
        }
        (loc_hdr_y, rows)
    }

    fn item_type_label(item: &FinderItem) -> &'static str {
        if item.is_app {
            return "App Bundle";
        }
        if item.is_dir {
            return "Folder";
        }
        if item.is_img {
            return "Image";
        }
        if item.is_lnk {
            return "Shortcut";
        }
        let low = item.name.to_ascii_lowercase();
        if low.ends_with(".wapp") {
            "WAPP Pkg"
        } else if low.ends_with(".md") {
            "Markdown"
        } else if low.ends_with(".txt") {
            "Text"
        } else if low.ends_with(".pdf") {
            "PDF Doc"
        } else if Self::is_archive_name(&low) {
            "Archive"
        } else if low.ends_with(".elf") || low.ends_with(".wasm") {
            "Executable"
        } else if low.ends_with(".cfg") || low.ends_with(".json") || low.ends_with(".toml") {
            "Config"
        } else if low.ends_with(".h") || low.ends_with(".hpp") {
            "C/C++ Header"
        } else if low.ends_with(".c") || low.ends_with(".cpp") || low.ends_with(".rs") || low.ends_with(".sh") {
            "Source"
        } else if item.full_path.starts_with("opt/gcc/") {
            "GCC Toolchain"
        } else if item.full_path.starts_with("ext4/") {
            "ext4 File"
        } else if item.is_disk {
            "FAT32 File"
        } else {
            "File"
        }
    }

    fn item_type_sort_key(item: &FinderItem) -> String {
        if item.is_app {
            String::from("0_app")
        } else if item.is_dir {
            String::from("0_dir")
        } else if let Some((_, ext)) = item.name.rsplit_once('.') {
            ext.to_ascii_lowercase()
        } else {
            String::from("zzz_file")
        }
    }

    fn item_is_readonly(item: &FinderItem) -> bool {
        is_disk_readonly_path(&item.full_path)
            || item.full_path == "opt/gcc"
            || item.full_path.starts_with("opt/gcc/")
            || (item.is_disk && fs::is_disk_readonly())
    }

    fn list_area_width(&self, ew: usize) -> usize {
        if self.quick_look_open && ew >= 320 {
            ew.saturating_sub(FINDER_INSPECTOR_W + 6)
        } else {
            ew
        }
    }

    fn cycle_sort(&mut self) {
        match (self.sort_col, self.sort_asc) {
            (FinderSortCol::Name, true) => {
                self.sort_col = FinderSortCol::Name;
                self.sort_asc = false;
            }
            (FinderSortCol::Name, false) => {
                self.sort_col = FinderSortCol::Size;
                self.sort_asc = false;
            }
            (FinderSortCol::Size, _) => {
                self.sort_col = FinderSortCol::Type;
                self.sort_asc = true;
            }
            (FinderSortCol::Type, _) => {
                self.sort_col = FinderSortCol::Name;
                self.sort_asc = true;
            }
        }
        self.apply_filter();
        let dir = if self.sort_asc { "Asc" } else { "Desc" };
        let col = match self.sort_col {
            FinderSortCol::Name => "Name",
            FinderSortCol::Size => "Size",
            FinderSortCol::Type => "Type",
        };
        self.status = format!("Sort: {} {}", col, dir);
    }

    fn toggle_sort_col(&mut self, col: FinderSortCol) {
        if self.sort_col == col {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort_col = col;
            self.sort_asc = true;
        }
        self.apply_filter();
        self.update_miller_columns();
    }

    fn start_rename_selected(&mut self) -> bool {
        let Some(idx) = self.selected else {
            return false;
        };
        let Some(item) = self.entries.get(idx).cloned() else {
            return false;
        };
        if self.cwd == ".Trash" || item.is_app || item.name == "disk" {
            return false;
        }
        if item.is_disk && Self::item_is_readonly(&item) {
            self.status = String::from("Protected");
            return true;
        }
        if item.is_dir && item.is_disk {
            return false;
        }
        self.renaming = true;
        self.rename_buf = item.name;
        self.status = String::from("Renaming...");
        true
    }

    fn create_new_folder(&mut self, enter_rename: bool) -> bool {
        if self.cwd == "disk"
            || self.cwd == "usb"
            || self.cwd == ".Trash"
            || self.cwd == "opt/gcc"
            || self.cwd.starts_with("opt/gcc/")
        {
            return false;
        }
        loop {
            let leaf = format!("folder_{}", self.next_dir_id);
            let cand = if self.cwd.is_empty() {
                leaf.clone()
            } else {
                format!("{}/{}", self.cwd, leaf)
            };
            self.next_dir_id += 1;
            if !fs::is_dir(&cand) {
                let _ = fs::mkdir(&cand);
                self.refresh();
                if let Some(pos) = self.entries.iter().position(|e| e.name == leaf) {
                    self.selected = Some(pos);
                    self.ensure_selected_visible();
                }
                if enter_rename {
                    self.renaming = true;
                    self.rename_buf = leaf;
                    self.status = String::from("Name new folder...");
                } else {
                    self.status = String::from("Dir created");
                }
                return true;
            }
        }
    }

    fn duplicate_selected(&mut self) -> bool {
        if self.cwd == ".Trash" || (self.cwd == "disk" && fs::is_disk_readonly()) {
            return false;
        }
        let Some(idx) = self.selected else {
            return false;
        };
        let Some(item) = self.entries.get(idx).cloned() else {
            return false;
        };
        if item.is_dir || item.is_app {
            return false;
        }
        let (stem, ext_opt) = match item.name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s, Some(e)),
            _ => (item.name.as_str(), None),
        };
        let mut seq = 1usize;
        loop {
            let dup_leaf = match (ext_opt, seq) {
                (Some(ext), 1) => format!("{}_copy.{}", stem, ext),
                (Some(ext), n) => format!("{}_copy_{}.{}", stem, n, ext),
                (None, 1) => format!("{}_copy", stem),
                (None, n) => format!("{}_copy_{}", stem, n),
            };
            let dst = if self.cwd.is_empty() {
                dup_leaf.clone()
            } else {
                format!("{}/{}", self.cwd, dup_leaf)
            };
            if fs::file_size(&dst).is_none() {
                match fs::copy(&item.full_path, &dst) {
                    Ok(_) => {
                        self.refresh();
                        if let Some(pos) = self.entries.iter().position(|e| e.name == dup_leaf) {
                            self.selected = Some(pos);
                            self.ensure_selected_visible();
                        }
                        self.status = format!("Duplicated {}", dup_leaf);
                    }
                    Err(e) => self.status = String::from(e),
                }
                return true;
            }
            seq += 1;
            if seq > 999 {
                return false;
            }
        }
    }

    fn paste_clipboard(&mut self) -> bool {
        if self.cwd == ".Trash" {
            let n = fs::empty_trash();
            self.refresh();
            self.status = format!("Emptied {}", n);
            return true;
        }
        let Some(src) = self.clipboard_src.clone() else {
            return false;
        };
        let base = src.rsplit('/').next().unwrap_or("copy.txt");
        let mut dst = if self.cwd.is_empty() {
            String::from(base)
        } else {
            format!("{}/{}", self.cwd, base)
        };
        if dst == src {
            if self.clipboard_cut {
                self.clipboard_cut = false;
                self.clipboard_src = None;
                self.status = String::from("Same folder");
                return true;
            }
            dst = if self.cwd.is_empty() {
                format!("copy_{}", base)
            } else {
                format!("{}/copy_{}", self.cwd, base)
            };
        }
        match fs::copy(&src, &dst) {
            Ok(_) => {
                if self.clipboard_cut {
                    let _ = fs::remove(&src);
                    self.clipboard_src = None;
                    self.clipboard_cut = false;
                    self.status = format!("Moved {}", base);
                } else {
                    self.status = format!("Pasted {}", base);
                }
                self.refresh();
            }
            Err(e) => self.status = String::from(e),
        }
        true
    }

    fn rename_ramfs_dir(src: &str, dst: &str) -> Result<(), &'static str> {
        if fs::is_dir(dst) {
            return Err("Target dir exists");
        }
        fs::mkdir(dst)?;
        let prefix = format!("{}/", src);
        for d in fs::list_dirs() {
            if let Some(rel) = d.strip_prefix(&prefix) {
                let _ = fs::mkdir(&format!("{}/{}", dst, rel));
            }
        }
        for f in fs::list() {
            if let Some(rel) = f.name.strip_prefix(&prefix) {
                let _ = fs::copy(&f.name, &format!("{}/{}", dst, rel));
            }
        }
        let _ = fs::remove_tree(src);
        Ok(())
    }

    #[inline]
    fn grid_cols(ew: usize) -> usize {
        (ew.saturating_sub(14) / 118).clamp(2, 6)
    }

    fn navigate_push(&mut self, target: String) {
        if self.cwd != target {
            if self.back_stack.len() >= 32 {
                self.back_stack.remove(0);
            }
            self.back_stack.push(self.cwd.clone());
            self.fwd_stack.clear();
            self.cwd = target;
        }
        self.selected = None;
        self.last_click = None;
        self.renaming = false;
        self.filter_active = false;
        self.filter_buf.clear();
        self.scroll = 0;
        self.refresh();
    }

    fn go_back(&mut self) -> bool {
        if let Some(prev) = self.back_stack.pop() {
            if self.fwd_stack.len() >= 32 {
                self.fwd_stack.remove(0);
            }
            self.fwd_stack.push(self.cwd.clone());
            self.cwd = prev;
            self.selected = None;
            self.last_click = None;
            self.renaming = false;
            self.filter_active = false;
            self.filter_buf.clear();
            self.scroll = 0;
            self.refresh();
            self.status = String::from("Back");
            return true;
        }
        if !self.cwd.is_empty() {
            let parent = self
                .cwd
                .rsplit_once('/')
                .map(|(p, _)| String::from(p))
                .unwrap_or_default();
            self.navigate_push(parent);
            self.status = String::from("Up");
            return true;
        }
        false
    }

    fn go_forward(&mut self) -> bool {
        if let Some(next) = self.fwd_stack.pop() {
            if self.back_stack.len() >= 32 {
                self.back_stack.remove(0);
            }
            self.back_stack.push(self.cwd.clone());
            self.cwd = next;
            self.selected = None;
            self.last_click = None;
            self.renaming = false;
            self.filter_active = false;
            self.filter_buf.clear();
            self.scroll = 0;
            self.refresh();
            self.status = String::from("Forward");
            return true;
        }
        false
    }

    fn breadcrumb_segments(&self) -> Vec<(String, String)> {
        let mut segs = Vec::new();
        segs.push((String::from(i18n::tr("Root", "根目录")), String::new()));
        if !self.cwd.is_empty() {
            let mut acc = String::new();
            for part in self.cwd.split('/').filter(|p| !p.is_empty()) {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(part);
                segs.push((String::from(part), acc.clone()));
            }
        }
        segs
    }

    fn layout_rects(win: &Window) -> (usize, usize, usize, usize, usize, usize, usize, usize, usize, usize, usize) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let ex = ox + FINDER_SIDEBAR_W + 6;
        let ew = cw.saturating_sub(FINDER_SIDEBAR_W + 12);
        let crumb_y = oy + TOOLBAR_H + 4;
        let ey = crumb_y + FINDER_CRUMB_H + 4;
        let status_y = oy + ch.saturating_sub(FINDER_STATUS_H);
        let show_preview = ch >= TOOLBAR_H + FINDER_CRUMB_H + FINDER_PREVIEW_H + FINDER_STATUS_H + 64;
        let ph = if show_preview { FINDER_PREVIEW_H } else { 0 };
        let py = status_y.saturating_sub(ph + if show_preview { 4 } else { 0 });
        let eh = py.saturating_sub(ey + 4);
        (ox, oy, cw, ch, ex, ew, crumb_y, ey, eh, py, status_y)
    }

    fn crumb_hit_ranges(&self, ex: usize, ew: usize) -> Vec<(usize, usize, String, String)> {
        let segs = self.breadcrumb_segments();
        let mut out = Vec::new();
        let mut cx = ex + 4;
        let limit = if let Some([(ad_x, _, _, _), _, _]) = Self::action_pill_rects(ex, ew, 0) {
            ad_x.saturating_sub(6)
        } else {
            ex + ew.saturating_sub(4)
        };
        for (idx, (lbl, target)) in segs.into_iter().enumerate() {
            if idx > 0 {
                cx += 11;
            }
            let icon_pad = if idx == 0 { 16usize } else { 0usize };
            let sw = (ttf::text_width_px(&lbl, 11) + 12 + icon_pad).clamp(28, 108);
            if cx + 16 >= limit {
                break;
            }
            let clamped_w = sw.min(limit.saturating_sub(cx));
            out.push((cx, clamped_w, lbl, target));
            cx += clamped_w;
        }
        out
    }

    fn hit_test_entry(&self, ex: usize, ey: usize, ew: usize, eh: usize, mx: usize, my: usize) -> Option<usize> {
        let area_w = self.list_area_width(ew);
        let list_w = area_w.saturating_sub(10);
        if mx < ex || mx >= ex + list_w || my < ey + 4 || my >= ey + eh {
            return None;
        }
        if self.view_grid {
            let cols = Self::grid_cols(area_w);
            let cell_w = (list_w.saturating_sub(8) / cols).max(1);
            let cell_h = 56usize;
            let col = (mx.saturating_sub(ex + 4)) / cell_w;
            let row = (my.saturating_sub(ey + 4)) / cell_h;
            let idx = self.scroll + row * cols + col.min(cols - 1);
            if idx < self.entries.len() {
                Some(idx)
            } else {
                None
            }
        } else {
            let rows_y = ey + FINDER_COL_HDR_H + 2;
            if my < rows_y {
                return None;
            }
            let row = (my.saturating_sub(rows_y)) / 18;
            let idx = self.scroll + row;
            if idx < self.entries.len() {
                Some(idx)
            } else {
                None
            }
        }
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy, _cw, _ch, ex, ew, crumb_y, ey, eh, _py, status_y) = Self::layout_rects(win);
        let sb_top = oy + TOOLBAR_H + 1;
        let new_sb = if mx >= ox && mx < ox + FINDER_SIDEBAR_W && my >= sb_top && my < status_y {
            let (_, rows) = Self::sidebar_rows(sb_top, status_y);
            rows.iter()
                .find(|r| my >= r.y && my < r.y + FINDER_SIDEBAR_ROW_H)
                .map(|r| r.idx)
        } else {
            None
        };
        let new_crumb = if my >= crumb_y && my < crumb_y + FINDER_CRUMB_H && mx >= ex && mx < ex + ew {
            self.crumb_hit_ranges(ex, ew)
                .iter()
                .position(|(cx, cw_s, _, _)| mx >= *cx && mx < cx + cw_s)
        } else {
            None
        };
        let new_action_pill = if let Some(pills) = Self::action_pill_rects(ex, ew, crumb_y) {
            pills
                .iter()
                .position(|&(px_p, py_p, pw_p, ph_p)| mx >= px_p && mx < px_p + pw_p && my >= py_p && my < py_p + ph_p)
        } else {
            None
        };
        let new_item = self.hit_test_entry(ex, ey, ew, eh, mx, my);
        let area_w = self.list_area_width(ew);
        let new_sbar = area_w >= 24
            && eh >= 20
            && mx >= ex + area_w.saturating_sub(11)
            && mx < ex + area_w
            && my >= ey
            && my < ey + eh;
        let changed = new_sb != self.hover_sidebar
            || new_crumb != self.hover_crumb
            || new_action_pill != self.hover_action_pill
            || new_item != self.hover_item
            || new_sbar != self.hover_scrollbar;
        self.hover_sidebar = new_sb;
        self.hover_crumb = new_crumb;
        self.hover_action_pill = new_action_pill;
        self.hover_item = new_item;
        self.hover_scrollbar = new_sbar;
        changed
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hover_sidebar.is_some()
            || self.hover_crumb.is_some()
            || self.hover_action_pill.is_some()
            || self.hover_item.is_some()
            || self.hover_scrollbar;
        self.hover_sidebar = None;
        self.hover_crumb = None;
        self.hover_action_pill = None;
        self.hover_item = None;
        self.hover_scrollbar = false;
        changed
    }

    /// Right-click hit test on Finder items: selects the item under `(mx, my)` and returns
    /// `(display_target, is_app, is_img)` so `DesktopState` can open a Finder-specific context menu.
    pub fn handle_right_click(&mut self, win: &Window, mx: usize, my: usize) -> Option<(String, bool, bool)> {
        let (_ox, _oy, _cw, _ch, ex, ew, _crumb_y, ey, eh, _py, _status_y) = Self::layout_rects(win);
        let idx = self.hit_test_entry(ex, ey, ew, eh, mx, my)?;
        self.selected = Some(idx);
        self.update_thumb_cache();
        let item = self.entries.get(idx)?;
        let target = if item.is_app {
            item.name.clone()
        } else {
            item.full_path.clone()
        };
        Some((target, item.is_app, item.is_img))
    }

    pub fn open_selected_action(&mut self) -> (bool, Option<FilesAction>) {
        self.open_selected()
    }

    #[allow(dead_code)]
    pub fn airdrop_selected(&mut self) -> (bool, Option<FilesAction>) {
        if self.cwd == ".Trash" {
            return (false, None);
        }
        let Some(item) = self.selected.and_then(|i| self.entries.get(i)).cloned() else {
            return (false, None);
        };
        if item.is_dir {
            self.status = String::from("Select a file");
            return (true, None);
        }
        self.status = format!("AirDrop {}", item.name);
        (true, Some(FilesAction::AirDropFile(item.full_path)))
    }

    #[allow(dead_code)]
    pub fn print_selected(&mut self) -> (bool, Option<FilesAction>) {
        if self.cwd == ".Trash" {
            return (false, None);
        }
        let Some(item) = self.selected.and_then(|i| self.entries.get(i)).cloned() else {
            return (false, None);
        };
        if item.is_dir {
            self.status = String::from("Select a file");
            return (true, None);
        }
        self.status = format!("Print {}", item.name);
        (true, Some(FilesAction::PrintFile(item.full_path)))
    }

    #[allow(dead_code)]
    pub fn archive_selected(&mut self) -> (bool, Option<FilesAction>) {
        if self.cwd == ".Trash" {
            return (false, None);
        }
        let Some(item) = self.selected.and_then(|i| self.entries.get(i)).cloned() else {
            return (false, None);
        };
        self.status = format!("Archive {}", item.name);
        (true, Some(FilesAction::OpenArchive(item.full_path)))
    }

    pub fn trash_selected(&mut self) -> bool {
        let Some(idx) = self.selected else {
            return false;
        };
        let Some(item) = self.entries.get(idx).cloned() else {
            return false;
        };
        if self.cwd == ".Trash" {
            match fs::restore_from_trash(&item.name, "") {
                Ok(dest) => {
                    self.refresh();
                    self.status = format!("Restored {}", dest);
                    true
                }
                Err(e) => {
                    self.status = String::from(e);
                    true
                }
            }
        } else if item.is_app {
            let _ = pkg::remove(&item.name);
            self.refresh();
            self.status = format!("Removed {}", item.name);
            true
        } else if item.is_dir {
            match fs::rmdir(&item.full_path) {
                Ok(()) => {
                    self.refresh();
                    self.status = String::from("Removed dir");
                }
                Err(_) => self.status = String::from("Non-empty"),
            }
            true
        } else if item.is_disk && is_disk_readonly_path(&item.full_path) {
            self.status = String::from("Protected");
            true
        } else {
            match fs::move_to_trash(&item.full_path) {
                Ok(_) => {
                    self.refresh();
                    self.status = String::from("Moved to Trash");
                }
                Err(e) => self.status = String::from(e),
            }
            true
        }
    }

    pub fn pin_selected_target(&self) -> Option<String> {
        if self.cwd == ".Trash" {
            return None;
        }
        let item = self.selected.and_then(|i| self.entries.get(i))?;
        Some(if item.is_app {
            item.name.clone()
        } else {
            item.full_path.clone()
        })
    }

    #[inline]
    pub fn is_renaming(&self) -> bool {
        self.renaming
    }

    #[inline]
    pub fn is_filtering(&self) -> bool {
        self.filter_active
    }

    #[allow(dead_code)]
    #[inline]
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    #[inline]
    pub fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    #[allow(dead_code)]
    #[inline]
    pub fn selected_name(&self) -> Option<&str> {
        self.selected
            .and_then(|i| self.entries.get(i))
            .map(|e| e.name.as_str())
    }

    #[allow(dead_code)]
    #[inline]
    pub fn filter_text(&self) -> &str {
        &self.filter_buf
    }

    #[allow(dead_code)]
    #[inline]
    pub fn cwd_str(&self) -> &str {
        &self.cwd
    }

    #[allow(dead_code)]
    pub fn view_mode(&self) -> FinderViewMode {
        if self.view_mode == FinderViewMode::Columns {
            FinderViewMode::Columns
        } else if self.view_grid {
            FinderViewMode::Grid
        } else {
            FinderViewMode::List
        }
    }

    #[allow(dead_code)]
    pub fn set_view_mode(&mut self, mode: FinderViewMode) {
        self.view_mode = mode;
        self.view_grid = mode == FinderViewMode::Grid;
        if mode == FinderViewMode::Columns {
            self.update_miller_columns();
        }
        self.status = format!("{} view", mode.label());
    }

    /// Toggles one of the 7 macOS Finder tag colors on `path`. Returns `true` if now assigned.
    #[allow(dead_code)]
    pub fn toggle_tag(&mut self, path: &str, tag: FinderTagColor) -> bool {
        let list = self.tags.entry(String::from(path)).or_default();
        let added = if let Some(pos) = list.iter().position(|&t| t == tag) {
            list.remove(pos);
            false
        } else {
            list.push(tag);
            true
        };
        if list.is_empty() {
            self.tags.remove(path);
        }
        if self.active_tag_filter.is_some() || self.smart_folder == FinderSmartFolder::AllTags {
            self.apply_filter();
        }
        added
    }

    #[allow(dead_code)]
    pub fn item_tags(&self, path: &str) -> &[FinderTagColor] {
        self.tags.get(path).map(|v| v.as_slice()).unwrap_or(&[])
    }

    #[allow(dead_code)]
    pub fn set_tag_filter(&mut self, tag: Option<FinderTagColor>) {
        self.active_tag_filter = tag;
        self.apply_filter();
        self.status = match tag {
            Some(t) => format!("Tag: {}", t.label()),
            None => String::from("All items"),
        };
    }

    #[allow(dead_code)]
    pub fn set_smart_folder(&mut self, folder: FinderSmartFolder) {
        self.smart_folder = folder;
        self.apply_filter();
        self.status = match folder {
            FinderSmartFolder::None => String::from("Ready"),
            f => format!("Smart: {}", f.label()),
        };
    }

    #[allow(dead_code)]
    pub fn quick_look_state(&self) -> &QuickLookState {
        &self.quick_look
    }

    #[allow(dead_code)]
    pub fn open_quick_look_selected(&mut self) -> bool {
        let Some(item) = self.selected.and_then(|i| self.entries.get(i)).cloned() else {
            return false;
        };
        self.quick_look.load_item(&item.full_path, &item.name, item.is_dir, item.size);
        self.quick_look.open = true;
        self.quick_look_open = true;
        self.update_thumb_cache();
        self.status = String::from("Quick Look Open");
        true
    }

    #[allow(dead_code)]
    pub fn close_quick_look(&mut self) {
        self.quick_look.close();
        self.quick_look_open = false;
        self.status = String::from("Quick Look Closed");
    }

    /// Returns `(parent_count, current_count, child_count)` for the 3-pane Miller Column view.
    #[allow(dead_code)]
    pub fn miller_columns_snapshot(&self) -> (usize, usize, usize) {
        (
            self.col_parent_entries.len(),
            self.entries.len(),
            self.col_child_entries.len(),
        )
    }

    fn list_dir_items_simple(dir: &str) -> Vec<FinderItem> {
        let mut out = Vec::new();
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{}/", dir)
        };
        if dir.is_empty() {
            out.push(FinderItem {
                name: String::from("disk"),
                full_path: String::from("disk"),
                is_disk: true,
                is_dir: true,
                is_app: false,
                is_img: false,
                is_lnk: false,
                size: 0,
            });
        }
        for d in fs::list_dirs() {
            if let Some(rest) = d.strip_prefix(&prefix) {
                if !rest.is_empty() && !rest.contains('/') && !(dir.is_empty() && rest == ".Trash") {
                    out.push(FinderItem {
                        name: String::from(rest),
                        full_path: d.clone(),
                        is_disk: false,
                        is_dir: true,
                        is_app: rest.ends_with(".app"),
                        is_img: false,
                        is_lnk: false,
                        size: 0,
                    });
                }
            }
        }
        for entry in fs::list() {
            if let Some(rest) = entry.name.strip_prefix(&prefix) {
                if !rest.contains('/') && !(dir.is_empty() && rest.starts_with(".Trash")) {
                    let item_name = String::from(rest);
                    let is_img = wallpaper::is_image_path(rest);
                    let is_lnk = rest.ends_with(".lnk");
                    out.push(FinderItem {
                        name: item_name,
                        full_path: entry.name,
                        is_disk: false,
                        is_dir: false,
                        is_app: false,
                        is_img,
                        is_lnk,
                        size: entry.size,
                    });
                }
            }
        }
        out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())));
        out
    }

    fn update_miller_columns(&mut self) {
        if self.cwd.is_empty() {
            self.col_parent_entries.clear();
        } else {
            let parent = self
                .cwd
                .rsplit_once('/')
                .map(|(p, _)| p)
                .unwrap_or("");
            self.col_parent_entries = Self::list_dir_items_simple(parent);
        }
        self.update_miller_child_preview();
    }

    fn update_miller_child_preview(&mut self) {
        self.col_child_entries.clear();
        if let Some(sel) = self.selected.and_then(|i| self.entries.get(i)) {
            if sel.is_dir && !sel.is_app {
                self.col_child_entries = Self::list_dir_items_simple(&sel.full_path);
            }
        }
    }

    pub fn navigate_to(&mut self, dir: &str) {
        let clean = String::from(dir.trim().trim_matches('/'));
        self.navigate_push(clean);
    }

    /// Scrolls the Finder item list/grid in response to mouse-wheel delta (`+` up, `-` down).
    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 || self.entries.is_empty() {
            return false;
        }
        let step: usize = if self.view_grid { 3 } else { 1 };
        let max_s = self.entries.len().saturating_sub(1);
        let new_scroll = if delta < 0 {
            self.scroll
                .saturating_add(step.saturating_mul((-delta) as usize))
                .min(max_s)
        } else {
            self.scroll
                .saturating_sub(step.saturating_mul(delta as usize))
        };
        if new_scroll != self.scroll {
            self.scroll = new_scroll;
            true
        } else {
            false
        }
    }

    fn open_selected(&mut self) -> (bool, Option<FilesAction>) {
        if let Some(idx) = self.selected {
            if let Some(item) = self.entries.get(idx).cloned() {
                if item.is_app {
                    self.status = format!("Launch {}", item.name);
                    return (true, Some(FilesAction::LaunchPkg(item.name)));
                }
                if item.is_dir {
                    self.navigate_push(item.full_path);
                    self.status = String::from("Opened dir");
                    return (true, None);
                }
                if item.is_lnk {
                    self.status = format!("Open {}", item.name);
                    return (true, Some(FilesAction::OpenShortcut(item.full_path)));
                }
                let low = item.name.to_ascii_lowercase();
                if low.ends_with(".wapp") {
                    self.status = format!("Install {}", item.name);
                    return (true, Some(FilesAction::InstallWapp(item.full_path)));
                }
                if low.ends_with(".desktop") {
                    self.status = format!("Run {}", item.name);
                    return (true, Some(FilesAction::OpenDesktop(item.full_path)));
                }
                if low.ends_with(".deb")
                    || low.ends_with(".dmg")
                    || low.ends_with(".pkg")
                    || low.ends_with(".appimage")
                    || low.ends_with(".exe")
                    || low.ends_with(".msi")
                {
                    self.status = format!("Install {}", item.name);
                    return (true, Some(FilesAction::InstallPkg(item.full_path)));
                }
                if item.name.ends_with(".elf") {
                    self.status = format!("Exec {}", item.name);
                    return (true, Some(FilesAction::ExecElf(item.full_path)));
                }
                if low.ends_with(".pdf") {
                    self.status = format!("Preview {}", item.name);
                    return (true, Some(FilesAction::OpenPdf(item.full_path)));
                }
                if Self::is_archive_name(&low) {
                    self.status = format!("Archive {}", item.name);
                    return (true, Some(FilesAction::OpenArchive(item.full_path)));
                }
                if crate::gfx::media::is_media_file(&item.full_path) {
                    self.status = format!("Play {}", item.name);
                    return (true, Some(FilesAction::OpenMedia(item.full_path)));
                }
                self.status = String::from("Opened");
                return (true, Some(FilesAction::OpenFile(item.full_path)));
            }
        }
        (false, None)
    }

    fn update_thumb_cache(&mut self) {
        let Some(item) = self.selected.and_then(|i| self.entries.get(i)) else {
            self.thumb_cache = None;
            return;
        };
        if !item.is_img {
            self.thumb_cache = None;
            return;
        }
        if self
            .thumb_cache
            .as_ref()
            .map_or(false, |(p, _)| p == &item.full_path)
        {
            return;
        }
        if let Some(bytes) = fs::read(&item.full_path) {
            if let Ok(img) = wallpaper::decode_image(&bytes) {
                self.thumb_cache = Some((item.full_path.clone(), img));
                return;
            }
        }
        self.thumb_cache = None;
    }

    fn ensure_selected_visible(&mut self) {
        let Some(sel) = self.selected else {
            return;
        };
        let vis = self.visible_rows.get().max(1);
        if sel < self.scroll {
            self.scroll = sel;
        } else if sel >= self.scroll + vis {
            self.scroll = sel + 1 - vis;
        }
    }

    fn apply_filter(&mut self) {
        let q = self.filter_buf.to_ascii_lowercase();
        let tag_filter = self.active_tag_filter;
        let smart = self.smart_folder;
        self.entries = self
            .all_entries
            .iter()
            .filter(|item| {
                if !q.is_empty() && !item.name.to_ascii_lowercase().contains(&q) {
                    return false;
                }
                let item_tags = self.tags.get(&item.full_path).map(|v| v.as_slice()).unwrap_or(&[]);
                if let Some(req_tag) = tag_filter {
                    if !item_tags.contains(&req_tag) {
                        return false;
                    }
                }
                if !smart.matches(&item.name, item_tags) {
                    return false;
                }
                true
            })
            .cloned()
            .collect();
        let sort_col = self.sort_col;
        let sort_asc = self.sort_asc;
        self.entries.sort_by(|a, b| {
            // Keep folders grouped ahead of files (consistent with macOS Finder & desktop_v66_ux_selftest)
            let dir_ord = b.is_dir.cmp(&a.is_dir);
            if dir_ord != core::cmp::Ordering::Equal {
                return dir_ord;
            }
            let ord = match sort_col {
                FinderSortCol::Name => a
                    .name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
                    .then_with(|| a.name.cmp(&b.name)),
                FinderSortCol::Size => a
                    .size
                    .cmp(&b.size)
                    .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
                FinderSortCol::Type => Self::item_type_sort_key(a)
                    .cmp(&Self::item_type_sort_key(b))
                    .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
            };
            if sort_asc { ord } else { ord.reverse() }
        });
        if self.entries.is_empty() {
            self.selected = None;
            self.scroll = 0;
        } else {
            if let Some(sel) = self.selected {
                if sel >= self.entries.len() {
                    self.selected = Some(self.entries.len() - 1);
                }
            } else {
                self.selected = Some(0);
            }
            if self.scroll >= self.entries.len() {
                self.scroll = 0;
            }
            self.ensure_selected_visible();
        }
        self.update_thumb_cache();
        self.update_miller_child_preview();
    }

    pub fn refresh(&mut self) {
        self.all_entries.clear();
        if self.cwd == "disk" {
            for entry in fs::list_disk() {
                let short = entry.name.strip_prefix("disk/").unwrap_or(&entry.name);
                let is_img = wallpaper::is_image_path(short);
                self.all_entries.push(FinderItem {
                    name: String::from(short),
                    full_path: entry.name,
                    is_disk: true,
                    is_dir: false,
                    is_app: false,
                    is_img,
                    is_lnk: false,
                    size: entry.size,
                });
            }
        } else if self.cwd == "usb" {
            for entry in fs::list_usb() {
                let short = entry.name.strip_prefix("usb/").unwrap_or(&entry.name);
                let is_img = wallpaper::is_image_path(short);
                self.all_entries.push(FinderItem {
                    name: String::from(short),
                    full_path: entry.name,
                    is_disk: true,
                    is_dir: false,
                    is_app: false,
                    is_img,
                    is_lnk: false,
                    size: entry.size,
                });
            }
        } else if self.cwd == "opt/gcc" || self.cwd.starts_with("opt/gcc/") {
            let prefix = format!("{}/", self.cwd);
            let mut seen_dirs: Vec<String> = Vec::new();
            for entry in fs::list_gcc() {
                if let Some(rest) = entry.name.strip_prefix(&prefix) {
                    if let Some((seg, _)) = rest.split_once('/') {
                        if !seg.is_empty() && !seen_dirs.iter().any(|d| d == seg) {
                            seen_dirs.push(String::from(seg));
                            self.all_entries.push(FinderItem {
                                name: String::from(seg),
                                full_path: format!("{}{}", prefix, seg),
                                is_disk: true,
                                is_dir: true,
                                is_app: false,
                                is_img: false,
                                is_lnk: false,
                                size: 0,
                            });
                        }
                    } else if !rest.is_empty() {
                        let is_img = wallpaper::is_image_path(rest);
                        self.all_entries.push(FinderItem {
                            name: String::from(rest),
                            full_path: entry.name,
                            is_disk: true,
                            is_dir: false,
                            is_app: false,
                            is_img,
                            is_lnk: false,
                            size: entry.size,
                        });
                    }
                }
            }
        } else if self.cwd == "ext4" || self.cwd.starts_with("ext4/") {
            let rel = self
                .cwd
                .strip_prefix("ext4")
                .unwrap_or("")
                .trim_start_matches('/');
            if let Ok(entries) = fs::ext4_list_dir(rel) {
                for entry in entries {
                    if entry.name == "." || entry.name == ".." {
                        continue;
                    }
                    let full_path = format!("{}/{}", self.cwd, entry.name);
                    let is_img = !entry.is_dir && wallpaper::is_image_path(&entry.name);
                    self.all_entries.push(FinderItem {
                        name: entry.name,
                        full_path,
                        is_disk: true,
                        is_dir: entry.is_dir,
                        is_app: false,
                        is_img,
                        is_lnk: false,
                        size: entry.size,
                    });
                }
            }
        } else if self.cwd == ".Trash" {
            for entry in fs::list_trash() {
                let fp = format!(".Trash/{}", entry.name);
                let is_dir = fs::is_dir(&fp);
                self.all_entries.push(FinderItem {
                    name: entry.name.clone(),
                    full_path: fp,
                    is_disk: false,
                    is_dir,
                    is_app: false,
                    is_img: !is_dir && wallpaper::is_image_path(&entry.name),
                    is_lnk: false,
                    size: entry.size,
                });
            }
        } else {
            let prefix = if self.cwd.is_empty() {
                String::new()
            } else {
                format!("{}/", self.cwd)
            };
            if self.cwd.is_empty() {
                self.all_entries.push(FinderItem {
                    name: String::from("disk"),
                    full_path: String::from("disk"),
                    is_disk: true,
                    is_dir: true,
                    is_app: false,
                    is_img: false,
                    is_lnk: false,
                    size: 0,
                });
                if fs::is_ext4_mounted() {
                    self.all_entries.push(FinderItem {
                        name: String::from("ext4"),
                        full_path: String::from("ext4"),
                        is_disk: true,
                        is_dir: true,
                        is_app: false,
                        is_img: false,
                        is_lnk: false,
                        size: 0,
                    });
                }
            } else if self.cwd == "opt" && fs::has_gcc_disk() {
                self.all_entries.push(FinderItem {
                    name: String::from("gcc"),
                    full_path: String::from("opt/gcc"),
                    is_disk: true,
                    is_dir: true,
                    is_app: false,
                    is_img: false,
                    is_lnk: false,
                    size: 0,
                });
            }
            for dir in fs::list_dirs() {
                if let Some(rest) = dir.strip_prefix(&prefix) {
                    if !rest.is_empty() && !rest.contains('/') && !(self.cwd.is_empty() && rest == ".Trash") {
                        self.all_entries.push(FinderItem {
                            name: String::from(rest),
                            full_path: dir.clone(),
                            is_disk: false,
                            is_dir: true,
                            is_app: rest.ends_with(".app"),
                            is_img: false,
                            is_lnk: false,
                            size: 0,
                        });
                    }
                }
            }
            for entry in fs::list() {
                if let Some(rest) = entry.name.strip_prefix(&prefix) {
                    if !rest.contains('/') && !(self.cwd.is_empty() && rest.starts_with(".Trash")) {
                        let is_img = wallpaper::is_image_path(rest);
                        let is_lnk = rest.ends_with(".lnk");
                        self.all_entries.push(FinderItem {
                            name: String::from(rest),
                            full_path: entry.name,
                            is_disk: false,
                            is_dir: false,
                            is_app: false,
                            is_img,
                            is_lnk,
                            size: entry.size,
                        });
                    }
                }
            }
        }

        self.apply_filter();
        self.update_miller_columns();
    }

    pub fn insert_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        if self.renaming {
            let mut inserted = false;
            for ch in text.chars() {
                if ch == '/' || ch == '\r' || ch == '\n' {
                    continue;
                }
                if self.rename_buf.len() + ch.len_utf8() <= 48 {
                    self.rename_buf.push(ch);
                    inserted = true;
                }
            }
            return inserted;
        }
        if self.filter_active {
            let mut inserted = false;
            for ch in text.chars() {
                if ch == '/' || ch == '\r' || ch == '\n' {
                    continue;
                }
                if self.filter_buf.len() + ch.len_utf8() <= 24 {
                    self.filter_buf.push(ch);
                    inserted = true;
                }
            }
            if inserted {
                self.apply_filter();
                self.status = format!("Filter: {}", self.filter_buf);
            }
            return inserted;
        }
        false
    }

    #[allow(dead_code)]
    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        self.handle_key_action(ev).0
    }

    pub fn handle_key_action(&mut self, ev: KeyEvent) -> (bool, Option<FilesAction>) {
        if self.renaming {
            let handled = match ev {
                KeyEvent::Escape => {
                    self.renaming = false;
                    self.rename_buf.clear();
                    self.status = String::from("Rename cancelled");
                    true
                }
                KeyEvent::Backspace => {
                    self.rename_buf.pop();
                    true
                }
                KeyEvent::Enter => {
                    let new_leaf = self.rename_buf.trim();
                    if let Some(idx) = self.selected {
                        if let Some(item) = self.entries.get(idx).cloned() {
                            if !new_leaf.is_empty() && !new_leaf.contains('/') && new_leaf != item.name {
                                let dst = if self.cwd.is_empty() {
                                    String::from(new_leaf)
                                } else {
                                    format!("{}/{}", self.cwd, new_leaf)
                                };
                                let res = if item.is_dir && !item.is_disk && !item.is_app {
                                    Self::rename_ramfs_dir(&item.full_path, &dst)
                                } else if !item.is_dir && !Self::item_is_readonly(&item) {
                                    fs::rename(&item.full_path, &dst)
                                } else {
                                    Err("Protected")
                                };
                                match res {
                                    Ok(()) => {
                                        let target_leaf = String::from(new_leaf);
                                        self.status = format!("Renamed -> {}", target_leaf);
                                        self.refresh();
                                        if let Some(pos) = self.entries.iter().position(|e| e.name == target_leaf) {
                                            self.selected = Some(pos);
                                        }
                                    }
                                    Err(e) => {
                                        self.status = String::from(e);
                                    }
                                }
                            }
                        }
                    }
                    self.renaming = false;
                    self.rename_buf.clear();
                    true
                }
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) && b != b'/' && self.rename_buf.len() < 32 => {
                    self.rename_buf.push(b as char);
                    true
                }
                _ => false,
            };
            return (handled, None);
        }

        if self.filter_active {
            match ev {
                KeyEvent::Escape => {
                    self.filter_active = false;
                    self.filter_buf.clear();
                    self.apply_filter();
                    self.status = String::from("Filter cleared");
                    return (true, None);
                }
                KeyEvent::Enter => {
                    self.filter_active = false;
                    self.status = if self.filter_buf.is_empty() {
                        String::from("Ready")
                    } else {
                        format!("Filter: {}", self.filter_buf)
                    };
                    return (true, None);
                }
                KeyEvent::Backspace => {
                    if self.filter_buf.pop().is_some() {
                        self.apply_filter();
                        self.status = if self.filter_buf.is_empty() {
                            String::from("Filter...")
                        } else {
                            format!("Filter: {}", self.filter_buf)
                        };
                    } else {
                        self.filter_active = false;
                        self.status = String::from("Ready");
                    }
                    return (true, None);
                }
                KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) && self.filter_buf.len() < 24 => {
                    self.filter_buf.push(b as char);
                    self.apply_filter();
                    self.status = format!("Filter: {}", self.filter_buf);
                    return (true, None);
                }
                _ => return (false, None),
            }
        }

        match ev {
            KeyEvent::Char(b'/') => {
                self.filter_active = true;
                self.status = String::from("Filter...");
                (true, None)
            }
            KeyEvent::Char(b' ') => {
                if self.quick_look_open {
                    self.close_quick_look();
                } else if !self.open_quick_look_selected() {
                    self.quick_look_open = true;
                    self.quick_look.open = true;
                    self.status = String::from("Quick Look Open");
                }
                (true, None)
            }
            KeyEvent::Ctrl(b'c') => {
                if let Some(item) = self.selected.and_then(|i| self.entries.get(i)) {
                    if !item.is_dir {
                        self.clipboard_src = Some(item.full_path.clone());
                        self.clipboard_cut = false;
                        self.status = format!("Copied {}", item.name);
                        return (true, None);
                    }
                }
                (false, None)
            }
            KeyEvent::Ctrl(b'x') => {
                if let Some(item) = self.selected.and_then(|i| self.entries.get(i)) {
                    if !item.is_dir && self.cwd != ".Trash" && !Self::item_is_readonly(item) {
                        self.clipboard_src = Some(item.full_path.clone());
                        self.clipboard_cut = true;
                        self.status = format!("Cut {}", item.name);
                        return (true, None);
                    }
                }
                (false, None)
            }
            KeyEvent::Ctrl(b'v') => (self.paste_clipboard(), None),
            KeyEvent::Ctrl(b'd') => (self.duplicate_selected(), None),
            KeyEvent::Ctrl(b'n') => (self.create_new_folder(true), None),
            KeyEvent::F2 => (self.start_rename_selected(), None),
            KeyEvent::Delete => (self.trash_selected(), None),
            KeyEvent::Escape if !self.filter_buf.is_empty() => {
                self.filter_buf.clear();
                self.apply_filter();
                self.status = String::from("Filter cleared");
                (true, None)
            }
            KeyEvent::Escape if self.quick_look_open => {
                self.close_quick_look();
                (true, None)
            }
            KeyEvent::Left if self.view_mode() == FinderViewMode::Columns && !self.quick_look.open => {
                if !self.cwd.is_empty() {
                    let parent = self
                        .cwd
                        .rsplit_once('/')
                        .map(|(p, _)| String::from(p))
                        .unwrap_or_default();
                    self.navigate_push(parent);
                    self.status = String::from("Column Parent");
                    return (true, None);
                }
                (false, None)
            }
            KeyEvent::Right if self.view_mode() == FinderViewMode::Columns && !self.quick_look.open => {
                if let Some(item) = self.selected.and_then(|i| self.entries.get(i)).cloned() {
                    if item.is_dir && !item.is_app {
                        self.navigate_push(item.full_path);
                        self.status = String::from("Column Child");
                        return (true, None);
                    }
                }
                (false, None)
            }
            KeyEvent::PageUp if self.quick_look.open => {
                self.quick_look.scroll_by(-8);
                (true, None)
            }
            KeyEvent::PageDown if self.quick_look.open => {
                self.quick_look.scroll_by(8);
                (true, None)
            }
            KeyEvent::Up => {
                if self.quick_look.open {
                    self.quick_look.scroll_by(-1);
                    return (true, None);
                }
                if self.entries.is_empty() {
                    return (false, None);
                }
                let next = match self.selected {
                    Some(i) => i.saturating_sub(1),
                    None => 0,
                };
                self.selected = Some(next);
                self.ensure_selected_visible();
                self.update_thumb_cache();
                self.update_miller_child_preview();
                self.status = self.entries[next].name.clone();
                (true, None)
            }
            KeyEvent::Down => {
                if self.quick_look.open {
                    self.quick_look.scroll_by(1);
                    return (true, None);
                }
                if self.entries.is_empty() {
                    return (false, None);
                }
                let max_i = self.entries.len() - 1;
                let next = match self.selected {
                    Some(i) => (i + 1).min(max_i),
                    None => 0,
                };
                self.selected = Some(next);
                self.ensure_selected_visible();
                self.update_thumb_cache();
                self.update_miller_child_preview();
                self.status = self.entries[next].name.clone();
                (true, None)
            }
            KeyEvent::Enter => self.open_selected(),
            KeyEvent::Backspace => {
                let parent = self
                    .cwd
                    .rsplit_once('/')
                    .map(|(p, _)| String::from(p))
                    .unwrap_or_default();
                self.navigate_push(parent);
                self.status = String::from("Up");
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
        just_pressed: bool,
    ) -> (bool, Option<FilesAction>) {
        if !just_pressed {
            return (false, None);
        }
        let (ox, oy, cw, ch, ex, ew, crumb_y, ey, eh, py, status_y) = Self::layout_rects(win);

        // Top toolbar
        let by = oy + 5;
        if my >= by && my < by + 18 {
            // [<] Back
            if mx >= ox + 6 && mx < ox + 26 {
                return (self.go_back(), None);
            }
            // [>] Forward
            if mx >= ox + 28 && mx < ox + 48 {
                return (self.go_forward(), None);
            }
            // [Open]
            if mx >= ox + 52 && mx < ox + 90 {
                return self.open_selected();
            }
            // [+Dir]
            if mx >= ox + 94 && mx < ox + 130 {
                return (self.create_new_folder(false), None);
            }
            // [+New]
            if mx >= ox + 134 && mx < ox + 170 {
                if self.cwd != "disk"
                    && self.cwd != ".Trash"
                    && self.cwd != "opt/gcc"
                    && !self.cwd.starts_with("opt/gcc/")
                {
                    loop {
                        let cand = if self.cwd.is_empty() {
                            format!("note_{}.txt", self.next_note_id)
                        } else {
                            format!("{}/note_{}.txt", self.cwd, self.next_note_id)
                        };
                        self.next_note_id += 1;
                        if fs::read(&cand).is_none() {
                            let _ = fs::write(&cand, b"New note\n");
                            self.refresh();
                            self.status = String::from("Created");
                            return (true, None);
                        }
                    }
                }
                return (false, None);
            }
            // [Copy]
            if mx >= ox + 174 && mx < ox + 210 {
                if let Some(idx) = self.selected {
                    if let Some(item) = self.entries.get(idx) {
                        if !item.is_dir {
                            self.clipboard_src = Some(item.full_path.clone());
                            self.clipboard_cut = false;
                            self.status = format!("Copied {}", item.name);
                            return (true, None);
                        }
                    }
                }
                return (false, None);
            }
            // [Paste] or [Empty] in Trash
            if mx >= ox + 214 && mx < ox + 256 {
                return (self.paste_clipboard(), None);
            }
            // [Ren]
            if mx >= ox + 260 && mx < ox + 292 {
                return (self.start_rename_selected(), None);
            }
            // [Trash] or [Rest]
            if mx >= ox + 296 && mx < ox + 340 {
                return (self.trash_selected(), None);
            }
            // [Grid/Cols/List], [Info], [Sort]
            let view_x = ox + cw.saturating_sub(50);
            if mx >= view_x && mx < view_x + 44 {
                let next_mode = self.view_mode().next();
                self.set_view_mode(next_mode);
                return (true, None);
            }
            let info_x = view_x.saturating_sub(42);
            if cw >= 420 && mx >= info_x && mx < info_x + 38 {
                if self.quick_look_open {
                    self.close_quick_look();
                } else if !self.open_quick_look_selected() {
                    self.quick_look_open = true;
                    self.quick_look.open = true;
                    self.status = String::from("Quick Look Open");
                }
                return (true, None);
            }
            let sort_x = info_x.saturating_sub(44);
            if cw >= 470 && mx >= sort_x && mx < sort_x + 40 {
                self.cycle_sort();
                return (true, None);
            }
            // Compact filter chip click in toolbar
            let right_edge = if cw >= 470 { sort_x } else if cw >= 420 { info_x } else { view_x };
            if (self.filter_active || !self.filter_buf.is_empty()) && right_edge > ox + 394 {
                let chip_x = ox + 344;
                let chip_w = right_edge.saturating_sub(chip_x + 4);
                if mx >= chip_x && mx < chip_x + chip_w {
                    if !self.filter_buf.is_empty() && mx >= chip_x + chip_w.saturating_sub(18) {
                        self.filter_active = false;
                        self.filter_buf.clear();
                        self.apply_filter();
                        self.status = String::from("Filter cleared");
                    } else {
                        self.filter_active = !self.filter_active;
                    }
                    return (true, None);
                }
            }
        }

        // Interactive Path Breadcrumb Bar & Compact Context Action Pills (`AirDrop` / `Print` / `Archive`)
        if my >= crumb_y && my < crumb_y + FINDER_CRUMB_H && mx >= ex && mx < ex + ew {
            if let Some(pills) = Self::action_pill_rects(ex, ew, crumb_y) {
                for (p_idx, &(px_p, py_p, pw_p, ph_p)) in pills.iter().enumerate() {
                    if mx >= px_p && mx < px_p + pw_p && my >= py_p && my < py_p + ph_p {
                        return match p_idx {
                            0 => self.airdrop_selected(),
                            1 => self.print_selected(),
                            _ => self.archive_selected(),
                        };
                    }
                }
            }
            let ranges = self.crumb_hit_ranges(ex, ew);
            for (cx, cw_s, lbl, target) in ranges {
                if mx >= cx && mx < cx + cw_s {
                    self.navigate_push(target);
                    self.status = lbl;
                    return (true, None);
                }
            }
            return (false, None);
        }

        // Left Sidebar hit test (Favorites + Locations + 7-Color Finder Tags strip)
        let sb_top = oy + TOOLBAR_H + 1;
        if mx >= ox && mx < ox + FINDER_SIDEBAR_W && my >= sb_top && my < status_y {
            let tag_bar_y = status_y.saturating_sub(24);
            if my >= tag_bar_y && my < status_y && status_y.saturating_sub(sb_top) >= 240 {
                let rel_x = mx.saturating_sub(ox + 8);
                let ti = rel_x / 14;
                if ti < FinderTagColor::ALL.len() {
                    let chosen = FinderTagColor::ALL[ti];
                    if self.active_tag_filter == Some(chosen) {
                        self.set_tag_filter(None);
                    } else {
                        self.set_tag_filter(Some(chosen));
                    }
                    return (true, None);
                }
            }
            let (_, rows) = Self::sidebar_rows(sb_top, status_y);
            if let Some(hit) = rows.iter().find(|r| my >= r.y && my < r.y + FINDER_SIDEBAR_ROW_H) {
                self.active_tag_filter = None;
                self.smart_folder = FinderSmartFolder::None;
                self.navigate_push(String::from(hit.item.target));
                self.status = String::from(hit.item.label);
                return (true, None);
            }
        }

        // Quick Look bottom bar action button ([Set BG] / [+DT])
        let ph = status_y.saturating_sub(py + 4);
        if ph >= 28 && !self.renaming && my >= py + 4 && my < py + ph {
            if let Some(item) = self.selected.and_then(|i| self.entries.get(i)).cloned() {
                if item.is_img && mx >= ex + ew.saturating_sub(66) && mx < ex + ew - 6 {
                    self.status = format!("BG -> {}", item.name);
                    return (true, Some(FilesAction::SetWallpaper(item.full_path)));
                }
                if item.is_img
                    && ew >= 170
                    && mx >= ex + ew.saturating_sub(118)
                    && mx < ex + ew.saturating_sub(68)
                {
                    self.status = format!("Edit -> {}", item.name);
                    return (true, Some(FilesAction::EditImage(item.full_path)));
                }
                if !item.is_img && self.cwd != ".Trash" && mx >= ex + ew.saturating_sub(56) && mx < ex + ew - 6 {
                    let target_spec = if item.is_app {
                        item.name
                    } else {
                        item.full_path
                    };
                    self.status = String::from("Pinned to Desktop");
                    return (true, Some(FilesAction::PinShortcut(target_spec)));
                }
            }
        }

        // Frosted Quick Look modal close hit test when open
        if self.quick_look.open {
            let (qlx, qly, qlw, qlh) = Self::quick_look_modal_rect(ox, oy, cw, ch);
            if mx >= qlx + qlw.saturating_sub(28) && mx < qlx + qlw - 6 && my >= qly + 6 && my < qly + 24 {
                self.close_quick_look();
                return (true, None);
            }
            if mx < qlx || mx >= qlx + qlw || my < qly || my >= qly + qlh {
                self.close_quick_look();
                return (true, None);
            }
            return (true, None);
        }

        // Quick Look right inspector [X] close button hit test
        let area_w = self.list_area_width(ew);
        if self.quick_look_open && ew >= 320 {
            let ql_x = ex + area_w + 6;
            let ql_w = ew.saturating_sub(area_w + 6);
            if mx >= ql_x + ql_w.saturating_sub(24) && mx < ql_x + ql_w - 4 && my >= ey + 4 && my < ey + 20 {
                self.close_quick_look();
                return (true, None);
            }
        }

        // 3-Pane Miller Column view hit test
        if self.view_mode() == FinderViewMode::Columns && mx >= ex && mx < ex + area_w && my >= ey && my < ey + eh {
            let pane_w = (area_w.saturating_sub(2)) / 3;
            let row_h = 18usize;
            let rows_y = ey + 20;
            if my >= rows_y && pane_w >= 48 {
                let row = (my - rows_y) / row_h;
                if mx < ex + pane_w {
                    if let Some(p_item) = self.col_parent_entries.get(row).cloned() {
                        if p_item.is_dir && !p_item.is_app {
                            self.navigate_push(p_item.full_path);
                            return (true, None);
                        }
                    }
                } else if mx < ex + pane_w * 2 + 1 {
                    let idx = self.scroll + row;
                    if idx < self.entries.len() {
                        let now = pit::ticks();
                        let is_dbl = self
                            .last_click
                            .map_or(false, |(pi, pt)| pi == idx && now.wrapping_sub(pt) <= 50);
                        self.selected = Some(idx);
                        self.update_thumb_cache();
                        self.update_miller_child_preview();
                        if is_dbl {
                            self.last_click = None;
                            return self.open_selected();
                        }
                        self.last_click = Some((idx, now));
                        self.status = self.entries[idx].name.clone();
                        return (true, None);
                    }
                } else if let Some(c_item) = self.col_child_entries.get(row).cloned() {
                    if c_item.is_dir && !c_item.is_app {
                        self.navigate_push(c_item.full_path);
                        return (true, None);
                    }
                }
            }
            return (true, None);
        }

        // List View Sortable Column Headers (`Name` / `Type` / `Size`)
        if !self.view_grid && mx >= ex && mx < ex + area_w && my >= ey && my < ey + FINDER_COL_HDR_H {
            let list_w = area_w.saturating_sub(10);
            let type_x = ex + (list_w * 58) / 100;
            let size_x = ex + (list_w * 78) / 100;
            if mx >= size_x {
                self.toggle_sort_col(FinderSortCol::Size);
            } else if mx >= type_x {
                self.toggle_sort_col(FinderSortCol::Type);
            } else {
                self.toggle_sort_col(FinderSortCol::Name);
            }
            return (true, None);
        }

        // Interactive right-edge overlay scrollbar track click/scrub
        let track_y = ey + if self.view_grid { 4 } else { FINDER_COL_HDR_H + 2 };
        let track_h = eh.saturating_sub(if self.view_grid { 8 } else { FINDER_COL_HDR_H + 6 });
        if area_w >= 24 && mx >= ex + area_w.saturating_sub(11) && mx < ex + area_w && my >= track_y && my < track_y + track_h {
            if self.view_grid {
                let cols = Self::grid_cols(area_w);
                let max_rows = (track_h / 56).max(1);
                let total_rows = (self.entries.len() + cols - 1) / cols;
                if let Some(row_off) = scrollbar_click_to_offset(my, track_y, track_h, max_rows, total_rows) {
                    self.scroll = (row_off * cols).min(self.entries.len().saturating_sub(1));
                    return (true, None);
                }
            } else {
                let max_rows = (track_h / 18).max(1);
                if let Some(ns) = scrollbar_click_to_offset(my, track_y, track_h, max_rows, self.entries.len()) {
                    self.scroll = ns;
                    return (true, None);
                }
            }
        }

        // Main file area hit test
        if let Some(idx) = self.hit_test_entry(ex, ey, ew, eh, mx, my) {
            let now = pit::ticks();
            let is_dbl = self
                .last_click
                .map_or(false, |(pi, pt)| pi == idx && now.wrapping_sub(pt) <= 50);
            self.selected = Some(idx);
            self.update_thumb_cache();
            if is_dbl {
                self.last_click = None;
                return self.open_selected();
            }
            self.last_click = Some((idx, now));
            let item = &self.entries[idx];
            self.status = if self.view_grid {
                item.name.clone()
            } else if item.is_app {
                String::from("macOS App Bundle")
            } else if item.is_img {
                String::from("Bitmap Image")
            } else if item.is_lnk {
                String::from("Desktop Shortcut")
            } else if item.is_dir {
                String::from("Folder")
            } else if item.is_disk {
                String::from("FAT32 Disk")
            } else {
                String::from("RAMFS File")
            };
            return (true, None);
        }
        let _ = ch;
        (false, None)
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let (ox, oy, cw, ch, ex, ew, crumb_y, ey, eh, py, status_y) = Self::layout_rects(win);
        if cw < 180 || ch < 120 {
            return;
        }
        let is_light = pal.win_bg.r > 180;
        let canvas_bg = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            pal.term_bg
        };
        let zebra_bg = if is_light {
            Color::rgb(246, 248, 252)
        } else {
            Color::rgb(22, 26, 36)
        };
        let hover_bg = if is_light {
            Color::rgb(232, 238, 248)
        } else {
            Color::rgb(42, 48, 64)
        };
        let crumb_bg = if is_light {
            Color::rgb(242, 244, 249)
        } else {
            Color::rgb(26, 30, 40)
        };

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, pal.title_inactive);
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, pal.win_border);

        let by = oy + 5;
        let in_trash = self.cwd == ".Trash";
        let can_back = !self.back_stack.is_empty() || !self.cwd.is_empty();
        let can_fwd = !self.fwd_stack.is_empty();
        draw_button(
            fb,
            ox + 6,
            by,
            20,
            18,
            "<",
            if can_back { pal.surface_alt } else { pal.title_inactive },
        );
        draw_button(
            fb,
            ox + 28,
            by,
            20,
            18,
            ">",
            if can_fwd { pal.surface_alt } else { pal.title_inactive },
        );
        draw_button(fb, ox + 52, by, 38, 18, i18n::tr("Open", "打开"), pal.accent);
        draw_button(fb, ox + 94, by, 36, 18, i18n::tr("+Dir", "+目录"), pal.surface_alt);
        draw_button(fb, ox + 134, by, 36, 18, i18n::tr("+New", "+新建"), pal.surface_alt);
        draw_button(fb, ox + 174, by, 36, 18, i18n::tr("Copy", "复制"), pal.surface_alt);
        draw_button(
            fb,
            ox + 214,
            by,
            42,
            18,
            if in_trash { i18n::tr("Empty", "清空") } else { i18n::tr("Paste", "粘贴") },
            pal.surface_alt,
        );
        draw_button(fb, ox + 260, by, 32, 18, i18n::tr("Ren", "改名"), pal.surface_alt);
        draw_button(
            fb,
            ox + 296,
            by,
            44,
            18,
            if in_trash { i18n::tr("Rest", "还原") } else { i18n::tr("Trash", "删除") },
            if in_trash { color::DOT_GREEN } else { pal.surface_alt },
        );
        if cw >= 398 {
            let view_x = ox + cw.saturating_sub(50);
            let info_x = view_x.saturating_sub(42);
            let sort_x = info_x.saturating_sub(44);
            let right_edge = if cw >= 470 { sort_x } else if cw >= 420 { info_x } else { view_x };
            if (self.filter_active || !self.filter_buf.is_empty()) && right_edge > ox + 394 {
                let chip_x = ox + 344;
                let chip_w = right_edge.saturating_sub(chip_x + 4);
                let chip_bg = if self.filter_active {
                    pal.accent
                } else {
                    Color::rgb(30, 128, 196)
                };
                fb.fill_rounded_rect(chip_x, by, chip_w, 18, 5, chip_bg);
                fb.draw_rounded_rect_outline_alpha(chip_x, by, chip_w, 18, 5, color::WHITE, 82);
                if self.filter_active {
                    fb.draw_focus_ring_aa(chip_x, by, chip_w, 18, 5, pal.accent);
                }
                let chip_txt = if self.filter_active {
                    format!("/{}_", self.filter_buf)
                } else {
                    format!("/{} x", self.filter_buf)
                };
                ttf::draw_str(
                    fb,
                    chip_x + 5,
                    by + 3,
                    &chip_txt,
                    11,
                    color::WHITE,
                    chip_w.saturating_sub(10),
                );
            }
            if cw >= 470 {
                let s_lbl = match self.sort_col {
                    FinderSortCol::Name => if self.sort_asc { "Nm^" } else { "Nmv" },
                    FinderSortCol::Size => if self.sort_asc { "Sz^" } else { "Szv" },
                    FinderSortCol::Type => if self.sort_asc { "Ty^" } else { "Tyv" },
                };
                draw_button(fb, sort_x, by, 40, 18, s_lbl, pal.surface_alt);
            }
            if cw >= 420 {
                draw_button(
                    fb,
                    info_x,
                    by,
                    38,
                    18,
                    i18n::tr("Info", "简介"),
                    if self.quick_look_open { pal.accent } else { pal.surface_alt },
                );
            }
            draw_button(
                fb,
                view_x,
                by,
                44,
                18,
                if i18n::is_zh() {
                    self.view_mode().next().label_zh()
                } else {
                    self.view_mode().next().label()
                },
                pal.accent,
            );
        }

        // macOS Sequoia Grouped Sidebar (Favorites + Locations with 14px SF Symbols & Pill Selection)
        let sb_y = oy + TOOLBAR_H + 1;
        let sb_h = status_y.saturating_sub(sb_y);
        let sb_bg = if is_light {
            Color::rgb(236, 240, 248)
        } else {
            Color::rgb(24, 28, 38)
        };
        fb.fill_rect(ox, sb_y, FINDER_SIDEBAR_W, sb_h, sb_bg);
        fb.draw_vline(ox + FINDER_SIDEBAR_W, sb_y, sb_h, pal.win_border);

        ttf::draw_str(
            fb,
            ox + 10,
            sb_y + 3,
            i18n::tr("Favorites", "常用位置"),
            10,
            pal.text_muted,
            FINDER_SIDEBAR_W.saturating_sub(14),
        );
        let (loc_hdr_y, sb_rows) = Self::sidebar_rows(sb_y, status_y);
        if sb_rows.iter().any(|r| r.item.is_location) && loc_hdr_y + 12 < status_y {
            fb.fill_rect_alpha(
                ox + 10,
                loc_hdr_y.saturating_sub(2),
                FINDER_SIDEBAR_W.saturating_sub(20),
                1,
                if is_light { pal.win_border } else { color::WHITE },
                if is_light { 120 } else { 24 },
            );
            ttf::draw_str(
                fb,
                ox + 10,
                loc_hdr_y + 1,
                i18n::tr("Locations", "位置"),
                10,
                pal.text_muted,
                FINDER_SIDEBAR_W.saturating_sub(14),
            );
        }
        let pill_x = ox + 5;
        let pill_w = FINDER_SIDEBAR_W.saturating_sub(10);
        for row in &sb_rows {
            let iy = row.y;
            let target = row.item.target;
            let active = self.cwd == target
                || (target == "opt/gcc" && self.cwd.starts_with("opt/gcc/"))
                || (target == "ext4" && self.cwd.starts_with("ext4/"));
            let hovered = !active && self.hover_sidebar == Some(row.idx);
            if active {
                let sel_col = if is_light {
                    pal.accent
                } else {
                    pal.accent.blend(Color::rgb(60, 74, 104), 56)
                };
                fb.fill_rounded_rect_alpha(pill_x, iy, pill_w, FINDER_SIDEBAR_ROW_H, 6, sel_col, 224);
                if pill_w > 12 {
                    fb.fill_rect_alpha(
                        pill_x + 6,
                        iy + 1,
                        pill_w - 12,
                        1,
                        color::WHITE,
                        if is_light { 96 } else { 66 },
                    );
                }
                fb.draw_rounded_rect_outline_alpha(
                    pill_x,
                    iy,
                    pill_w,
                    FINDER_SIDEBAR_ROW_H,
                    6,
                    color::WHITE,
                    if is_light { 68 } else { 52 },
                );
            } else if hovered {
                fb.fill_rounded_rect_alpha(
                    pill_x,
                    iy,
                    pill_w,
                    FINDER_SIDEBAR_ROW_H,
                    6,
                    if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                    if is_light { 18 } else { 22 },
                );
            }
            let icon_col = if active { color::WHITE } else { row.item.icon_color };
            icons::draw_sf_symbol(
                fb,
                pill_x + 5,
                iy + FINDER_SIDEBAR_ROW_H.saturating_sub(14) / 2,
                14,
                row.item.symbol,
                icon_col,
            );
            let fg = if active { color::WHITE } else { pal.text_primary };
            let shown_lbl = if i18n::is_zh() {
                row.item.label_zh
            } else {
                row.item.label
            };
            ttf::draw_str(
                fb,
                pill_x + 23,
                iy + 3,
                shown_lbl,
                11,
                fg,
                pill_w.saturating_sub(27),
            );
        }

        // 7-Color macOS Finder Tags Filter Dot Strip at bottom of sidebar
        if status_y.saturating_sub(sb_y) >= 240 {
            let tag_y = status_y.saturating_sub(18);
            fb.fill_rect_alpha(
                ox + 8,
                tag_y.saturating_sub(6),
                FINDER_SIDEBAR_W.saturating_sub(16),
                1,
                if is_light { pal.win_border } else { color::WHITE },
                if is_light { 110 } else { 24 },
            );
            for (ti, &tag) in FinderTagColor::ALL.iter().enumerate() {
                let dx = ox + 12 + ti * 14;
                let active_t = self.active_tag_filter == Some(tag);
                if active_t {
                    fb.draw_circle_aa((dx as isize) * 2, (tag_y as isize + 4) * 2, 11, color::WHITE);
                }
                fb.draw_circle_aa((dx as isize) * 2, (tag_y as isize + 4) * 2, 8, tag.rgb());
            }
        }

        // Interactive Sequoia Path Breadcrumb Bar with Rounded Path Pills
        if ew >= 48 {
            fb.fill_rounded_rect(ex, crumb_y, ew, FINDER_CRUMB_H, 6, crumb_bg);
            fb.draw_rounded_rect_outline(ex, crumb_y, ew, FINDER_CRUMB_H, 6, pal.win_border);
            let ranges = self.crumb_hit_ranges(ex, ew);
            let last_i = ranges.len().saturating_sub(1);
            let root_sym = if self.cwd == "opt/gcc" || self.cwd.starts_with("opt/gcc/") {
                icons::SfSymbolKind::CpuChip
            } else if self.cwd == "ext4" || self.cwd.starts_with("ext4/") {
                icons::SfSymbolKind::LockShield
            } else if self.cwd == "disk" || self.cwd.starts_with("disk/") {
                icons::SfSymbolKind::CubeTransparent
            } else {
                icons::SfSymbolKind::HomeOutline
            };
            let pill_h = FINDER_CRUMB_H.saturating_sub(4);
            let pill_y = crumb_y + 2;
            for (i, (cx, cw_s, lbl, _)) in ranges.iter().enumerate() {
                if i > 0 {
                    fb.draw_str(cx.saturating_sub(9), crumb_y + 7, ">", pal.text_muted, None);
                }
                let is_last = i == last_i;
                let is_hov = self.hover_crumb == Some(i);
                if is_last {
                    let act_col = if is_light {
                        pal.accent
                    } else {
                        pal.accent.blend(Color::rgb(52, 66, 98), 48)
                    };
                    fb.fill_rounded_rect_alpha(*cx, pill_y, *cw_s, pill_h, 5, act_col, if is_light { 42 } else { 78 });
                    if *cw_s > 10 {
                        fb.fill_rect_alpha(*cx + 5, pill_y + 1, *cw_s - 10, 1, color::WHITE, if is_light { 92 } else { 52 });
                    }
                    fb.draw_rounded_rect_outline_alpha(*cx, pill_y, *cw_s, pill_h, 5, pal.accent, 152);
                } else if is_hov {
                    fb.fill_rounded_rect(*cx, pill_y, *cw_s, pill_h, 5, hover_bg);
                    fb.draw_rounded_rect_outline_alpha(*cx, pill_y, *cw_s, pill_h, 5, pal.accent_bright, 140);
                } else {
                    fb.fill_rounded_rect_alpha(
                        *cx,
                        pill_y,
                        *cw_s,
                        pill_h,
                        5,
                        if is_light { color::WHITE } else { color::WHITE },
                        if is_light { 132 } else { 18 },
                    );
                    fb.draw_rounded_rect_outline_alpha(*cx, pill_y, *cw_s, pill_h, 5, pal.win_border, 108);
                }
                let fg = if is_last {
                    if is_light { pal.accent.darken(28) } else { color::WHITE }
                } else if is_hov {
                    pal.accent_bright
                } else {
                    pal.text_muted
                };
                if i == 0 && *cw_s >= 24 {
                    icons::draw_sf_symbol(
                        fb,
                        cx + 4,
                        pill_y + pill_h.saturating_sub(12) / 2,
                        12,
                        root_sym,
                        if is_last { pal.accent_bright } else { pal.text_muted },
                    );
                    ttf::draw_str(fb, cx + 19, pill_y + 3, lbl, 11, fg, cw_s.saturating_sub(23));
                } else {
                    ttf::draw_str(fb, cx + 6, pill_y + 3, lbl, 11, fg, cw_s.saturating_sub(10));
                }
            }
            if let Some(pills) = Self::action_pill_rects(ex, ew, crumb_y) {
                let has_sel_item = self.cwd != ".Trash" && self.selected.and_then(|i| self.entries.get(i)).is_some();
                let has_sel_file = self.cwd != ".Trash"
                    && self
                        .selected
                        .and_then(|i| self.entries.get(i))
                        .map_or(false, |it| !it.is_dir);
                let pill_specs: [(&str, Color, bool); 3] = [
                    (i18n::tr("AirDrop", "隔空"), Color::rgb(10, 132, 255), has_sel_file),
                    (i18n::tr("Print", "打印"), Color::rgb(94, 92, 230), has_sel_file),
                    (i18n::tr("Archive", "归档"), Color::rgb(218, 132, 24), has_sel_item),
                ];
                for (p_idx, &(px_p, py_p, pw_p, ph_p)) in pills.iter().enumerate() {
                    let (lbl, tint, enabled) = pill_specs[p_idx];
                    let is_hov = enabled && self.hover_action_pill == Some(p_idx);
                    if enabled {
                        fb.fill_rounded_rect_alpha(
                            px_p,
                            py_p,
                            pw_p,
                            ph_p,
                            5,
                            tint,
                            if is_hov { 228 } else if is_light { 36 } else { 54 },
                        );
                        fb.draw_rounded_rect_outline_alpha(
                            px_p,
                            py_p,
                            pw_p,
                            ph_p,
                            5,
                            if is_hov { color::WHITE } else { tint },
                            if is_hov { 145 } else { 150 },
                        );
                    } else {
                        fb.fill_rounded_rect_alpha(px_p, py_p, pw_p, ph_p, 5, pal.text_muted, 20);
                        fb.draw_rounded_rect_outline_alpha(px_p, py_p, pw_p, ph_p, 5, pal.win_border, 90);
                    }
                    let fg_p = if !enabled {
                        pal.text_muted
                    } else if is_hov {
                        color::WHITE
                    } else if is_light {
                        tint.darken(24)
                    } else {
                        color::WHITE
                    };
                    draw_ttf_centered(fb, px_p, py_p, pw_p, ph_p, lbl, 10, fg_p);
                }
            }
        }

        // Main file area (+ optional right-side Quick Look Inspector pane)
        if ew < 48 || eh < 32 {
            return;
        }
        let area_w = self.list_area_width(ew);
        fb.fill_rounded_rect(ex, ey, area_w, eh, 6, canvas_bg);
        fb.draw_rounded_rect_outline(ex, ey, area_w, eh, 6, pal.win_border);

        let list_w = area_w.saturating_sub(10);
        if self.view_mode() == FinderViewMode::Columns {
            self.render_miller_columns(fb, ex, ey, area_w, eh, pal, is_light);
        } else if !self.view_grid && area_w >= 80 && eh >= FINDER_COL_HDR_H + 10 {
            let hdr_bg = if is_light {
                Color::rgb(240, 243, 249)
            } else {
                Color::rgb(26, 31, 43)
            };
            fb.fill_rect(ex + 1, ey + 1, area_w.saturating_sub(2), FINDER_COL_HDR_H - 1, hdr_bg);
            fb.draw_hline(ex + 1, ey + FINDER_COL_HDR_H, area_w.saturating_sub(2), pal.win_border);
            let type_x = ex + (list_w * 58) / 100;
            let size_x = ex + (list_w * 78) / 100;
            let arrow = if self.sort_asc { " ^" } else { " v" };
            let nm_lbl = if self.sort_col == FinderSortCol::Name {
                format!("{}{}", i18n::tr("Name", "名称"), arrow)
            } else {
                String::from(i18n::tr("Name", "名称"))
            };
            let ty_lbl = if self.sort_col == FinderSortCol::Type {
                format!("{}{}", i18n::tr("Type", "种类"), arrow)
            } else {
                String::from(i18n::tr("Type", "种类"))
            };
            let sz_lbl = if self.sort_col == FinderSortCol::Size {
                format!("{}{}", i18n::tr("Size", "大小"), arrow)
            } else {
                String::from(i18n::tr("Size", "大小"))
            };
            ttf::draw_str(
                fb,
                ex + 8,
                ey + 3,
                &nm_lbl,
                11,
                if self.sort_col == FinderSortCol::Name { pal.accent_bright } else { pal.text_muted },
                type_x.saturating_sub(ex + 12),
            );
            if list_w >= 160 {
                fb.draw_vline(type_x.saturating_sub(4), ey + 3, FINDER_COL_HDR_H - 6, pal.win_border);
                ttf::draw_str(
                    fb,
                    type_x,
                    ey + 3,
                    &ty_lbl,
                    11,
                    if self.sort_col == FinderSortCol::Type { pal.accent_bright } else { pal.text_muted },
                    size_x.saturating_sub(type_x + 4),
                );
            }
            if list_w >= 120 {
                fb.draw_vline(size_x.saturating_sub(4), ey + 3, FINDER_COL_HDR_H - 6, pal.win_border);
                ttf::draw_str(
                    fb,
                    size_x,
                    ey + 3,
                    &sz_lbl,
                    11,
                    if self.sort_col == FinderSortCol::Size { pal.accent_bright } else { pal.text_muted },
                    (ex + list_w).saturating_sub(size_x),
                );
            }
        }

        if self.view_mode() == FinderViewMode::Columns {
            // Already rendered by render_miller_columns above
        } else if self.entries.is_empty() {
            let empty_msg = if !self.filter_buf.is_empty() {
                i18n::tr("No matching items", "无匹配项")
            } else {
                i18n::tr("This folder is empty", "此文件夹为空")
            };
            let cx_mid = ex + area_w / 2;
            let cy_mid = ey + eh / 2;
            fb.fill_rounded_rect_alpha(
                cx_mid.saturating_sub(16),
                cy_mid.saturating_sub(24),
                32,
                22,
                5,
                pal.text_muted,
                42,
            );
            fb.fill_rounded_rect_alpha(
                cx_mid.saturating_sub(16),
                cy_mid.saturating_sub(28),
                14,
                6,
                2,
                pal.text_muted,
                54,
            );
            let tw = ttf::text_width_px(empty_msg, 13).min(area_w.saturating_sub(16));
            ttf::draw_str(
                fb,
                ex + area_w.saturating_sub(tw) / 2,
                cy_mid + 4,
                empty_msg,
                13,
                pal.text_muted,
                area_w.saturating_sub(16),
            );
        } else if self.view_grid {
            let cols = Self::grid_cols(area_w);
            let cell_w = (list_w.saturating_sub(8) / cols).max(32);
            let cell_h = 56usize;
            let max_rows = (eh.saturating_sub(8) / cell_h).max(1);
            let vis_items = cols * max_rows;
            self.visible_rows.set(vis_items.max(cols));
            for (r_idx, item) in self
                .entries
                .iter()
                .skip(self.scroll)
                .take(vis_items)
                .enumerate()
            {
                let idx = self.scroll + r_idx;
                let col = r_idx % cols;
                let row = r_idx / cols;
                let cx = ex + 4 + col * cell_w;
                let cy = ey + 4 + row * cell_h;
                let is_sel = self.selected == Some(idx);
                let is_hov = !is_sel && self.hover_item == Some(idx);
                if is_sel {
                    fb.fill_rounded_rect(cx + 2, cy + 2, cell_w - 4, cell_h - 4, 7, pal.accent);
                    fb.draw_rounded_rect_outline_alpha(cx + 2, cy + 2, cell_w - 4, cell_h - 4, 7, color::WHITE, 78);
                } else if is_hov {
                    fb.fill_rounded_rect(cx + 2, cy + 2, cell_w - 4, cell_h - 4, 7, hover_bg);
                    fb.draw_rounded_rect_outline_alpha(cx + 2, cy + 2, cell_w - 4, cell_h - 4, 7, pal.accent_bright, 96);
                }
                let ix = cx + cell_w.saturating_sub(26) / 2;
                let iy = cy + 6;
                icons::draw_finder_item_icon_for_name(
                    fb,
                    ix,
                    iy,
                    &item.name,
                    item.is_app,
                    item.is_img,
                    item.is_lnk,
                    item.is_dir,
                    item.is_disk,
                );
                let label_fg = if is_sel { color::WHITE } else { pal.text_primary };
                draw_ttf_centered(fb, cx + 2, cy + 37, cell_w.saturating_sub(4), 15, &item.name, 11, label_fg);
            }
            let total_rows = (self.entries.len() + cols - 1) / cols;
            let scroll_row = self.scroll / cols;
            fb.draw_apple_scrollbar(
                ex + area_w.saturating_sub(9),
                ey + 4,
                eh.saturating_sub(8),
                scroll_row,
                max_rows,
                total_rows,
                self.hover_scrollbar,
                !is_light,
            );
        } else {
            let row_h = 18usize;
            let rows_y = ey + FINDER_COL_HDR_H + 2;
            let rows_h = eh.saturating_sub(FINDER_COL_HDR_H + 6);
            let max_rows = (rows_h / row_h).max(1);
            self.visible_rows.set(max_rows);
            let type_x = ex + (list_w * 58) / 100;
            let size_x = ex + (list_w * 78) / 100;
            for (r, item) in self
                .entries
                .iter()
                .skip(self.scroll)
                .take(max_rows)
                .enumerate()
            {
                let idx = self.scroll + r;
                let ry = rows_y + r * row_h;
                let is_sel = self.selected == Some(idx);
                let is_hov = !is_sel && self.hover_item == Some(idx);
                if is_sel {
                    fb.fill_rounded_rect(ex + 3, ry, list_w.saturating_sub(4), row_h - 1, 5, pal.accent);
                    fb.draw_rounded_rect_outline_alpha(ex + 3, ry, list_w.saturating_sub(4), row_h - 1, 5, color::WHITE, 62);
                } else if is_hov {
                    fb.fill_rounded_rect(ex + 3, ry, list_w.saturating_sub(4), row_h - 1, 5, hover_bg);
                    fb.draw_rounded_rect_outline_alpha(ex + 3, ry, list_w.saturating_sub(4), row_h - 1, 5, pal.accent_bright, 82);
                } else if r % 2 == 1 {
                    fb.fill_rect(ex + 3, ry, list_w.saturating_sub(4), row_h - 1, zebra_bg);
                }
                let is_wapp = !item.is_dir && item.name.to_ascii_lowercase().ends_with(".wapp");
                let (tag, tag_col) = if item.is_app {
                    ("APP", pal.accent_bright)
                } else if is_wapp {
                    ("WAPP", Color::rgb(34, 168, 76))
                } else if item.is_img {
                    ("IMG", Color::rgb(218, 62, 138))
                } else if item.is_lnk {
                    ("LNK", pal.accent_bright)
                } else if item.is_dir {
                    ("DIR", Color::rgb(208, 128, 16))
                } else if item.full_path.starts_with("opt/gcc/") {
                    ("GCC", Color::rgb(255, 149, 0))
                } else if item.full_path.starts_with("ext4/") {
                    ("EXT4", Color::rgb(99, 102, 241))
                } else if item.is_disk {
                    ("DISK", pal.accent)
                } else {
                    ("RAM", Color::rgb(34, 168, 76))
                };
                fb.fill_rounded_rect_alpha(
                    ex + 7,
                    ry + 2,
                    40,
                    13,
                    4,
                    if is_sel { color::WHITE } else { tag_col },
                    if is_sel { 44 } else if is_light { 34 } else { 42 },
                );
                draw_ttf_centered(
                    fb,
                    ex + 7,
                    ry + 2,
                    40,
                    13,
                    tag,
                    10,
                    if is_sel { color::WHITE } else { tag_col },
                );
                let size_str = if item.is_app {
                    String::from("<app>")
                } else if item.is_dir {
                    String::from("<dir>")
                } else if item.size >= 1024 {
                    format!("{}K", item.size / 1024)
                } else {
                    format!("{}B", item.size)
                };
                let name_fg = if is_sel { color::WHITE } else { pal.text_primary };
                let size_fg = if is_sel { Color::rgb(228, 240, 255) } else { pal.text_muted };
                let name_limit = if list_w >= 160 {
                    type_x.saturating_sub(ex + 58)
                } else {
                    size_x.saturating_sub(ex + 58)
                };
                ttf::draw_str(fb, ex + 54, ry + 3, &item.name, 11, name_fg, name_limit);
                if let Some(item_tags) = self.tags.get(&item.full_path) {
                    let dot_base = type_x.saturating_sub(12);
                    for (ti, &tcol) in item_tags.iter().take(3).enumerate() {
                        let dx = dot_base.saturating_sub(ti * 9);
                        if dx > ex + 58 {
                            fb.draw_circle_aa((dx as isize) * 2, ((ry + 9) * 2) as isize, 6, tcol.rgb());
                        }
                    }
                }
                if list_w >= 160 {
                    ttf::draw_str(
                        fb,
                        type_x,
                        ry + 3,
                        Self::item_type_label(item),
                        11,
                        size_fg,
                        size_x.saturating_sub(type_x + 4),
                    );
                }
                if list_w >= 120 {
                    ttf::draw_str(
                        fb,
                        size_x,
                        ry + 3,
                        size_str.as_str(),
                        11,
                        size_fg,
                        (ex + list_w).saturating_sub(size_x + 2),
                    );
                }
            }
            fb.draw_apple_scrollbar(
                ex + area_w.saturating_sub(9),
                rows_y,
                rows_h,
                self.scroll,
                max_rows,
                self.entries.len(),
                self.hover_scrollbar,
                !is_light,
            );
        }

        // Apple Quick Look / Get Info Inspector Panel (Right Pane)
        if self.quick_look_open && ew >= 320 {
            let ql_x = ex + area_w + 6;
            let ql_w = ew.saturating_sub(area_w + 6);
            fb.fill_rounded_rect(ql_x, ey, ql_w, eh, 6, pal.surface_alt);
            fb.draw_rounded_rect_outline(ql_x, ey, ql_w, eh, 6, pal.win_border);
            ttf::draw_str(fb, ql_x + 8, ey + 6, i18n::tr("Quick Look", "快速查看"), 11, pal.accent_bright, ql_w.saturating_sub(32));
            draw_button(fb, ql_x + ql_w.saturating_sub(24), ey + 4, 18, 16, "X", pal.title_inactive);
            fb.draw_hline(ql_x + 1, ey + 23, ql_w.saturating_sub(2), pal.win_border);

            if let Some(item) = self.selected.and_then(|i| self.entries.get(i)) {
                let ix = ql_x + 8;
                let iw = ql_w.saturating_sub(16);
                let mut iy = ey + 28;
                icons::draw_finder_item_icon_for_name(
                    fb,
                    ix,
                    iy,
                    &item.name,
                    item.is_app,
                    item.is_img,
                    item.is_lnk,
                    item.is_dir,
                    item.is_disk,
                );
                ttf::draw_str(fb, ix + 30, iy + 2, &item.name, 12, pal.text_primary, iw.saturating_sub(32));
                ttf::draw_str(fb, ix + 30, iy + 16, Self::item_type_label(item), 10, pal.text_muted, iw.saturating_sub(32));
                iy += 32;

                let ro = Self::item_is_readonly(item);
                let badge_col = if ro { Color::rgb(208, 128, 16) } else { Color::rgb(34, 168, 76) };
                fb.fill_rounded_rect(ix, iy, 68, 14, 7, badge_col);
                fb.draw_str_centered(ix, iy + 3, 68, if ro { "ReadOnly" } else { "Writable" }, color::WHITE, None);
                iy += 18;

                let p_str = format!("/{}", item.full_path);
                fb.draw_str_clipped(ix, iy, iw, &p_str, pal.accent_bright, None);
                iy += 12;
                let sz_str = if item.is_dir {
                    String::from("Size: <Directory>")
                } else {
                    format!("Size: {} B", item.size)
                };
                fb.draw_str_clipped(ix, iy, iw, &sz_str, pal.text_primary, None);
                iy += 14;
                fb.draw_hline(ix, iy, iw, pal.win_border);
                iy += 6;

                if item.is_img {
                    if let Some((ref cpath, ref img)) = self.thumb_cache {
                        if cpath == &item.full_path && iy + 52 <= ey + eh - 4 {
                            let tw = iw.min(120);
                            fb.blit_rgb_thumbnail(ix, iy, tw, 48, img.width, img.height, &img.pixels);
                            fb.draw_rect_outline(ix, iy, tw, 48, 1, pal.win_border);
                            iy += 54;
                            let dim = format!("{}x{} {}", img.src_width, img.src_height, img.format);
                            fb.draw_str_clipped(ix, iy, iw, &dim, pal.text_muted, None);
                        }
                    }
                } else if !item.is_dir {
                    let body = fs::read_to_string(&item.full_path).unwrap_or_else(|| String::from("(binary data)"));
                    for line in body.lines().take(6) {
                        if iy + 11 > ey + eh - 4 {
                            break;
                        }
                        fb.draw_str_clipped(ix, iy, iw, line, pal.text_muted, None);
                        iy += 12;
                    }
                } else {
                    fb.draw_str_clipped(ix, iy, iw, "Folder contents:", pal.text_muted, None);
                }
            } else {
                ttf::draw_str(fb, ql_x + 8, ey + 34, i18n::tr("No item selected", "未选择项目"), 11, pal.text_muted, ql_w.saturating_sub(16));
            }
        }

        // Quick Look Preview Bar
        let ph = status_y.saturating_sub(py + 4);
        if ph >= 28 {
            fb.fill_rounded_rect(ex, py, ew, ph, 6, pal.surface_alt);
            fb.draw_rounded_rect_outline(ex, py, ew, ph, 6, pal.win_border);
            if self.renaming {
                let fx = ex + 6;
                let fw = ew.saturating_sub(12);
                let fh = ph.saturating_sub(10).clamp(18, 24);
                let fy = py + ph.saturating_sub(fh) / 2;
                fb.fill_rounded_rect(fx, fy, fw, fh, 6, canvas_bg);
                fb.draw_rounded_rect_outline(fx, fy, fw, fh, 6, pal.accent);
                fb.draw_focus_ring_aa(fx, fy, fw, fh, 6, pal.accent);
                let msg = format!("Rename: {}_  (Enter=Save, Esc=Cancel)", self.rename_buf);
                ttf::draw_str(
                    fb,
                    fx + 8,
                    fy + fh.saturating_sub(12) / 2,
                    &msg,
                    11,
                    Color::rgb(208, 128, 16),
                    fw.saturating_sub(16),
                );
            } else if self.filter_active {
                let fx = ex + 6;
                let fw = ew.saturating_sub(12);
                let fh = ph.saturating_sub(10).clamp(18, 24);
                let fy = py + ph.saturating_sub(fh) / 2;
                fb.fill_rounded_rect(fx, fy, fw, fh, 6, canvas_bg);
                fb.draw_rounded_rect_outline(fx, fy, fw, fh, 6, pal.accent);
                fb.draw_focus_ring_aa(fx, fy, fw, fh, 6, pal.accent);
                let msg = format!(
                    "Filter: /{}_  ({} match | Enter=Apply, Esc=Clear)",
                    self.filter_buf,
                    self.entries.len()
                );
                ttf::draw_str(
                    fb,
                    fx + 8,
                    fy + fh.saturating_sub(12) / 2,
                    &msg,
                    11,
                    pal.accent_bright,
                    fw.saturating_sub(16),
                );
            } else if let Some(item) = self.selected.and_then(|i| self.entries.get(i)) {
                let mut text_x = ex + 6;
                if item.is_img {
                    if let Some((ref cpath, ref img)) = self.thumb_cache {
                        if cpath == &item.full_path && ph >= 34 {
                            fb.blit_rgb_thumbnail(ex + 4, py + 6, 40, 28, img.width, img.height, &img.pixels);
                            fb.draw_rect_outline(ex + 4, py + 6, 40, 28, 1, pal.win_border);
                            text_x = ex + 50;
                        }
                    }
                }
                let btn_reserve = if item.is_img {
                    if ew >= 170 { 122 } else { 70 }
                } else if self.cwd != ".Trash" {
                    60
                } else {
                    8
                };
                let avail_w = (ex + ew).saturating_sub(text_x + btn_reserve);
                let max_c = avail_w / 8;
                let hdr = format!("/{} | {}", item.full_path, self.status);
                for (ci, ch_val) in hdr.chars().take(max_c).enumerate() {
                    fb.draw_char(text_x + ci * 8, py + 6, ch_val, pal.accent_bright, None);
                }
                let preview = if item.is_app {
                    pkg::bundle_info(&item.name).unwrap_or_else(|| String::from("macOS .app bundle"))
                } else if !item.is_dir && item.name.to_ascii_lowercase().ends_with(".wapp") {
                    String::from("Signed WMOS .wapp bundle - [Open] to install")
                } else if item.is_img {
                    if let Some((ref cpath, ref img)) = self.thumb_cache {
                        if cpath == &item.full_path {
                            let tag = if img.src_width >= 3840 && img.src_height >= 2160 {
                                " (4K)"
                            } else {
                                ""
                            };
                            format!(
                                "{} {}x{}{} ({} B) - [Set BG]",
                                img.format, img.src_width, img.src_height, tag, item.size
                            )
                        } else {
                            format!("Photo ({} B)", item.size)
                        }
                    } else {
                        format!("Photo ({} B)", item.size)
                    }
                } else if !item.is_dir {
                    fs::read_to_string(&item.full_path).unwrap_or_else(|| String::from("(binary)"))
                } else {
                    String::from("(Directory - [Open] or [+DT])")
                };
                let first_line = preview.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
                for (ci, ch_val) in first_line.chars().take(max_c).enumerate() {
                    fb.draw_char(text_x + ci * 8, py + 22, ch_val, pal.text_muted, None);
                }

                if item.is_img && ew >= 120 {
                    if ew >= 170 {
                        draw_button(
                            fb,
                            ex + ew - 118,
                            py + 9,
                            48,
                            22,
                            i18n::tr("Edit", "编辑"),
                            Color::rgb(52, 148, 96),
                        );
                    }
                    draw_button(fb, ex + ew - 64, py + 9, 58, 22, i18n::tr("Set BG", "设壁纸"), pal.accent);
                } else if !item.is_img && self.cwd != ".Trash" && ew >= 120 {
                    draw_button(fb, ex + ew - 54, py + 9, 48, 22, i18n::tr("+DT", "+桌面"), pal.accent);
                }
            } else {
                fb.draw_str(
                    ex + 8,
                    py + 14,
                    i18n::tr("Select an item for Quick Look preview", "选择项目以查看快速预览"),
                    pal.text_muted,
                    None,
                );
            }
        }

        // Bottom Status & Finder Path Pill Bar (`N items · X KiB` + breadcrumb path pills + status)
        fb.fill_rect(ox, status_y, cw, FINDER_STATUS_H, pal.title_inactive);
        fb.draw_hline(ox, status_y, cw, pal.win_border);
        let total_bytes: usize = self.entries.iter().map(|e| e.size).sum();
        let total_kib = (total_bytes + 1023) / 1024;
        let summary = if i18n::is_zh() {
            format!("{} 项 · {} KiB", self.entries.len(), total_kib)
        } else {
            format!("{} items · {} KiB", self.entries.len(), total_kib)
        };
        let sum_w = ttf::text_width_px(&summary, 11).min(cw.saturating_sub(130));
        ttf::draw_str(fb, ox + 10, status_y + 4, &summary, 11, pal.text_muted, sum_w);

        let right_reserve = if !self.filter_buf.is_empty() {
            let pill = format!("Filter: /{}", self.filter_buf);
            (ttf::text_width_px(&pill, 11) + 22).min(152)
        } else if cw >= 240 {
            (ttf::text_width_px(&self.status, 11) + 20).min(130)
        } else {
            10
        };
        let path_start = (ox + 18 + sum_w).max(ox + FINDER_SIDEBAR_W + 6);
        let path_limit = (ox + cw).saturating_sub(right_reserve + 6);
        if path_limit > path_start + 36 {
            let f_segs = self.breadcrumb_segments();
            let last_fi = f_segs.len().saturating_sub(1);
            let mut fx = path_start;
            for (fi, (flbl, _)) in f_segs.iter().enumerate() {
                if fi > 0 {
                    if fx + 10 >= path_limit {
                        break;
                    }
                    fb.draw_str(fx + 1, status_y + 6, ">", pal.text_muted, None);
                    fx += 9;
                }
                let fpw = (ttf::text_width_px(flbl, 10) + 10).clamp(22, 80);
                if fx + fpw > path_limit {
                    break;
                }
                let is_cur = fi == last_fi;
                fb.fill_rounded_rect_alpha(
                    fx,
                    status_y + 3,
                    fpw,
                    14,
                    4,
                    if is_cur { pal.accent } else if is_light { color::WHITE } else { color::WHITE },
                    if is_cur { if is_light { 36 } else { 64 } } else if is_light { 120 } else { 18 },
                );
                fb.draw_rounded_rect_outline_alpha(
                    fx,
                    status_y + 3,
                    fpw,
                    14,
                    4,
                    if is_cur { pal.accent } else { pal.win_border },
                    if is_cur { 130 } else { 88 },
                );
                let ffg = if is_cur {
                    if is_light { pal.accent.darken(24) } else { color::WHITE }
                } else {
                    pal.text_muted
                };
                ttf::draw_str(fb, fx + 5, status_y + 4, flbl, 10, ffg, fpw.saturating_sub(8));
                fx += fpw + 2;
            }
        }

        if !self.filter_buf.is_empty() {
            let pill = format!("Filter: /{}", self.filter_buf);
            let pw_pill = (ttf::text_width_px(&pill, 11) + 12).min(140);
            let px_pill = ox + cw.saturating_sub(pw_pill + 8);
            fb.fill_rounded_rect(px_pill, status_y + 3, pw_pill, 14, 7, pal.accent);
            ttf::draw_str(fb, px_pill + 6, status_y + 4, &pill, 11, color::WHITE, pw_pill.saturating_sub(10));
        } else if cw >= 240 {
            let st_w = ttf::text_width_px(&self.status, 11).min(120);
            ttf::draw_str(
                fb,
                ox + cw.saturating_sub(st_w + 10),
                status_y + 4,
                &self.status,
                11,
                pal.text_muted,
                st_w,
            );
        }

        // Frosted Sequoia Quick Look Modal Overlay (drawn only when explicitly opened)
        if self.quick_look.open {
            self.render_quick_look_modal(fb, ox, oy, cw, ch, pal, is_light);
        }
    }

    fn quick_look_modal_rect(ox: usize, oy: usize, cw: usize, ch: usize) -> (usize, usize, usize, usize) {
        let mw = cw.saturating_sub(48).clamp(240, 480);
        let mh = ch.saturating_sub(48).clamp(160, 320);
        let mx = ox + cw.saturating_sub(mw) / 2;
        let my = oy + ch.saturating_sub(mh) / 2;
        (mx, my, mw, mh)
    }

    fn render_miller_columns(
        &self,
        fb: &mut Framebuffer,
        ex: usize,
        ey: usize,
        area_w: usize,
        eh: usize,
        pal: ThemePalette,
        is_light: bool,
    ) {
        if area_w < 120 || eh < 40 {
            return;
        }
        let pane_w = (area_w.saturating_sub(2)) / 3;
        let p0_x = ex;
        let p1_x = ex + pane_w + 1;
        let p2_x = p1_x + pane_w + 1;
        let p2_w = ex.saturating_add(area_w).saturating_sub(p2_x);
        let hdr_h = 18usize;
        let hdr_bg = if is_light {
            Color::rgb(240, 243, 249)
        } else {
            Color::rgb(26, 31, 43)
        };
        let row_h = 18usize;
        let rows_y = ey + hdr_h + 2;
        let max_rows = eh.saturating_sub(hdr_h + 6) / row_h;

        // Vertical column dividers & headers
        fb.fill_rect(ex + 1, ey + 1, area_w.saturating_sub(2), hdr_h - 1, hdr_bg);
        fb.draw_hline(ex + 1, ey + hdr_h, area_w.saturating_sub(2), pal.win_border);
        fb.draw_vline(p1_x.saturating_sub(1), ey, eh, pal.win_border);
        fb.draw_vline(p2_x.saturating_sub(1), ey, eh, pal.win_border);

        ttf::draw_str(fb, p0_x + 6, ey + 3, i18n::tr("Parent", "上级"), 10, pal.text_muted, pane_w.saturating_sub(12));
        ttf::draw_str(fb, p1_x + 6, ey + 3, i18n::tr("Current", "当前"), 10, pal.accent_bright, pane_w.saturating_sub(12));
        ttf::draw_str(fb, p2_x + 6, ey + 3, i18n::tr("Preview", "预览"), 10, pal.text_muted, p2_w.saturating_sub(12));

        // Pane 0: Parent directory
        for (r, item) in self.col_parent_entries.iter().take(max_rows).enumerate() {
            let ry = rows_y + r * row_h;
            let is_cur = !self.cwd.is_empty() && self.cwd == item.full_path;
            if is_cur {
                fb.fill_rounded_rect(p0_x + 3, ry, pane_w.saturating_sub(6), row_h - 1, 4, pal.surface_alt);
            }
            let fg = if is_cur { pal.accent_bright } else { pal.text_primary };
            ttf::draw_str(fb, p0_x + 8, ry + 3, &item.name, 10, fg, pane_w.saturating_sub(22));
            if item.is_dir {
                fb.draw_str(p0_x + pane_w.saturating_sub(12), ry + 5, ">", pal.text_muted, None);
            }
        }

        // Pane 1: Current directory (with 7-color tag dots & folder chevrons)
        for (r, item) in self.entries.iter().skip(self.scroll).take(max_rows).enumerate() {
            let idx = self.scroll + r;
            let ry = rows_y + r * row_h;
            let is_sel = self.selected == Some(idx);
            if is_sel {
                fb.fill_rounded_rect(p1_x + 3, ry, pane_w.saturating_sub(6), row_h - 1, 4, pal.accent);
            }
            let fg = if is_sel { color::WHITE } else { pal.text_primary };
            ttf::draw_str(fb, p1_x + 8, ry + 3, &item.name, 10, fg, pane_w.saturating_sub(34));
            if let Some(item_tags) = self.tags.get(&item.full_path) {
                for (ti, &tc) in item_tags.iter().take(2).enumerate() {
                    let dx = p1_x + pane_w.saturating_sub(18 + ti * 8);
                    fb.draw_circle_aa((dx as isize) * 2, ((ry + 9) * 2) as isize, 5, tc.rgb());
                }
            }
            if item.is_dir {
                fb.draw_str(p1_x + pane_w.saturating_sub(12), ry + 5, ">", fg, None);
            }
        }

        // Pane 2: Child folder listing or quick metadata card
        if !self.col_child_entries.is_empty() {
            for (r, item) in self.col_child_entries.iter().take(max_rows).enumerate() {
                let ry = rows_y + r * row_h;
                ttf::draw_str(fb, p2_x + 8, ry + 3, &item.name, 10, pal.text_primary, p2_w.saturating_sub(16));
            }
        } else if let Some(sel) = self.selected.and_then(|i| self.entries.get(i)) {
            let mut py = rows_y + 6;
            icons::draw_finder_item_icon_for_name(
                fb,
                p2_x + p2_w.saturating_sub(26) / 2,
                py,
                &sel.name,
                sel.is_app,
                sel.is_img,
                sel.is_lnk,
                sel.is_dir,
                sel.is_disk,
            );
            py += 34;
            draw_ttf_centered(fb, p2_x + 4, py, p2_w.saturating_sub(8), 14, &sel.name, 11, pal.text_primary);
            py += 18;
            let meta = format!("{} | {} B", Self::item_type_label(sel), sel.size);
            draw_ttf_centered(fb, p2_x + 4, py, p2_w.saturating_sub(8), 12, &meta, 10, pal.text_muted);
        }
    }

    fn render_quick_look_modal(
        &self,
        fb: &mut Framebuffer,
        ox: usize,
        oy: usize,
        cw: usize,
        ch: usize,
        pal: ThemePalette,
        is_light: bool,
    ) {
        let (mx, my, mw, mh) = Self::quick_look_modal_rect(ox, oy, cw, ch);
        fb.draw_soft_shadow(mx, my, mw, mh, 12, 18, 8, 128);
        let glass_tint = if is_light {
            Color::rgb(248, 250, 255)
        } else {
            Color::rgb(26, 30, 44)
        };
        fb.draw_glass_panel(
            mx,
            my,
            mw,
            mh,
            12,
            glass_tint,
            if is_light { 242 } else { 232 },
            color::WHITE,
            if is_light { 160 } else { 52 },
            true,
        );

        // Header bar with badge & close button
        let title_str = if self.quick_look.title.is_empty() {
            "Quick Look"
        } else {
            self.quick_look.title.as_str()
        };
        ttf::draw_str(fb, mx + 12, my + 9, title_str, 12, pal.text_primary, mw.saturating_sub(110));
        fb.fill_rounded_rect(mx + mw.saturating_sub(86), my + 7, 52, 16, 8, pal.accent);
        draw_ttf_centered(fb, mx + mw.saturating_sub(86), my + 7, 52, 16, self.quick_look.kind.badge(), 9, color::WHITE);
        draw_button(fb, mx + mw.saturating_sub(28), my + 6, 20, 18, "X", Color::rgb(255, 69, 58));
        fb.draw_hline(mx + 1, my + 30, mw.saturating_sub(2), pal.win_border);

        // Content body
        let bx = mx + 12;
        let by = my + 38;
        let bw = mw.saturating_sub(24);
        let bh = mh.saturating_sub(48);

        if self.quick_look.kind == QuickLookKind::Image {
            if let Some((ref cpath, ref img)) = self.thumb_cache {
                if cpath == &self.quick_look.path {
                    let tw = bw.min(220);
                    let th = bh.saturating_sub(26).min(140);
                    fb.blit_rgb_thumbnail(bx, by, tw, th, img.width, img.height, &img.pixels);
                    fb.draw_rect_outline(bx, by, tw, th, 1, pal.win_border);
                }
            }
            if let Some(meta) = self.quick_look.detail_lines.first() {
                ttf::draw_str(fb, bx, by + bh.saturating_sub(16), meta, 11, pal.text_muted, bw);
            }
        } else if matches!(self.quick_look.kind, QuickLookKind::SourceCode | QuickLookKind::Text) {
            let lang = EditorLang::from_filename(&self.quick_look.title);
            let line_h = 13usize;
            let max_vis = (bh / line_h).max(1);
            for (slot, line) in self
                .quick_look
                .detail_lines
                .iter()
                .skip(self.quick_look.scroll)
                .take(max_vis)
                .enumerate()
            {
                let ly = by + slot * line_h;
                let lno = format!("{:>3}", self.quick_look.scroll + slot + 1);
                fb.draw_str(bx, ly + 2, &lno, pal.text_muted, None);
                let toks = classify_syntax_line(line, lang);
                let mut cx = bx + 32;
                let limit = bx + bw;
                for (bi, ch_val) in line.char_indices() {
                    if cx + 8 > limit {
                        break;
                    }
                    let tk = toks.get(bi).copied().unwrap_or(SyntaxTokenKind::Normal);
                    let fg = syntax_color(tk, pal, is_light);
                    fb.draw_char(cx, ly + 2, ch_val, fg, None);
                    cx += font::char_width(ch_val);
                }
            }
        } else {
            let line_h = 16usize;
            let max_vis = (bh / line_h).max(1);
            for (slot, line) in self
                .quick_look
                .detail_lines
                .iter()
                .skip(self.quick_look.scroll)
                .take(max_vis)
                .enumerate()
            {
                let ly = by + slot * line_h;
                ttf::draw_str(fb, bx, ly, line, 11, pal.text_primary, bw);
            }
        }
    }
}

pub enum AppStoreAction {
    OpenApp(usize),
    OpenFile(String),
    RefreshDesktop,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreView {
    Discover,
    Installed,
    Bundles,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StoreCategory {
    All,
    Productivity,
    Developer,
    Network,
    Utilities,
    Multimedia,
}

impl StoreCategory {
    const ALL: [StoreCategory; 6] = [
        StoreCategory::All,
        StoreCategory::Productivity,
        StoreCategory::Developer,
        StoreCategory::Network,
        StoreCategory::Utilities,
        StoreCategory::Multimedia,
    ];

    fn label(self) -> &'static str {
        match self {
            StoreCategory::All => "All",
            StoreCategory::Productivity => "Productivity",
            StoreCategory::Developer => "Developer",
            StoreCategory::Network => "Network",
            StoreCategory::Utilities => "Utilities",
            StoreCategory::Multimedia => "Multimedia",
        }
    }

    fn matches(self, cat: &str) -> bool {
        match self {
            StoreCategory::All => true,
            StoreCategory::Productivity => {
                cat.eq_ignore_ascii_case("Productivity") || cat.eq_ignore_ascii_case("Office") || cat.eq_ignore_ascii_case("Docs")
            }
            StoreCategory::Developer => {
                cat.eq_ignore_ascii_case("Developer") || cat.eq_ignore_ascii_case("Dev") || cat.eq_ignore_ascii_case("DevTools")
            }
            StoreCategory::Network => {
                cat.eq_ignore_ascii_case("Network") || cat.eq_ignore_ascii_case("Net")
            }
            StoreCategory::Utilities => {
                cat.eq_ignore_ascii_case("Utilities") || cat.eq_ignore_ascii_case("System") || cat.eq_ignore_ascii_case("Bench")
            }
            StoreCategory::Multimedia => {
                cat.eq_ignore_ascii_case("Multimedia") || cat.eq_ignore_ascii_case("Media") || cat.eq_ignore_ascii_case("Audio")
            }
        }
    }
}

const STORE_CAT_BAR_H: usize = 24;

/// Visual Commercial `.wapp` App Store backed by live Ed25519 PKI verification and `/disk/apps/` persistence.
pub struct AppStoreApp {
    view: StoreView,
    category: StoreCategory,
    search_query: String,
    search_focused: bool,
    detail_app_id: Option<String>,
    last_launch_log: Option<(String, String)>,
    scroll: usize,
    status_line: String,
    status_is_error: bool,
    hover_tab: Option<u8>,
    hover_card: Option<usize>,
    hover_btn: Option<(usize, u8)>,
    hover_scrollbar: bool,
}

impl AppStoreApp {
    pub fn new() -> Self {
        Self {
            view: StoreView::Discover,
            category: StoreCategory::All,
            search_query: String::new(),
            search_focused: false,
            detail_app_id: None,
            last_launch_log: None,
            scroll: 0,
            status_line: String::from("Signed .wapp Store | Root CA Ed25519 verified | /disk/apps/"),
            status_is_error: false,
            hover_tab: None,
            hover_card: None,
            hover_btn: None,
            hover_scrollbar: false,
        }
    }

    #[allow(dead_code)]
    pub fn wants_keyboard(&self) -> bool {
        self.search_focused
    }

    #[allow(dead_code)]
    pub fn handle_key(&mut self, ev: KeyEvent) -> (bool, Option<AppStoreAction>) {
        match ev {
            KeyEvent::Escape => {
                if self.search_focused || !self.search_query.is_empty() {
                    self.search_focused = false;
                    self.search_query.clear();
                    self.scroll = 0;
                    return (true, None);
                }
                if self.detail_app_id.is_some() {
                    self.detail_app_id = None;
                    return (true, None);
                }
                (false, None)
            }
            _ if !self.search_focused => (false, None),
            KeyEvent::Enter => {
                self.search_focused = false;
                (true, None)
            }
            KeyEvent::Backspace => {
                if self.search_query.pop().is_some() {
                    self.scroll = 0;
                    (true, None)
                } else {
                    self.search_focused = false;
                    (true, None)
                }
            }
            KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) && self.search_query.len() < 32 => {
                self.search_query.push(b as char);
                self.scroll = 0;
                self.detail_app_id = None;
                (true, None)
            }
            _ => (false, None),
        }
    }

    #[allow(dead_code)]
    pub fn insert_text(&mut self, s: &str) -> bool {
        if !self.search_focused || s.is_empty() {
            return false;
        }
        let mut added = false;
        for ch in s.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if self.search_query.len() + ch.len_utf8() <= 32 {
                self.search_query.push(ch);
                added = true;
            }
        }
        if added {
            self.scroll = 0;
            self.detail_app_id = None;
        }
        added
    }

    fn filtered_store_items(&self) -> Vec<&'static store_live::StoreCatalogItem> {
        let installed_only = self.view == StoreView::Installed;
        let q = self.search_query.trim().to_ascii_lowercase();
        store_live::catalog()
            .iter()
            .filter(|it| {
                if installed_only && !store_live::is_installed(it.id) {
                    return false;
                }
                if !self.category.matches(it.category) {
                    return false;
                }
                if !q.is_empty() {
                    let hit = it.name.to_ascii_lowercase().contains(&q)
                        || it.description.to_ascii_lowercase().contains(&q)
                        || it.developer.to_ascii_lowercase().contains(&q)
                        || it.id.to_ascii_lowercase().contains(&q)
                        || it.category.to_ascii_lowercase().contains(&q);
                    if !hit {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    fn filtered_bundle_items(&self) -> Vec<&'static pkg::PkgSpec> {
        let q = self.search_query.trim().to_ascii_lowercase();
        pkg::catalog()
            .iter()
            .filter(|spec| {
                if !self.category.matches(spec.category) {
                    return false;
                }
                if !q.is_empty() {
                    let hit = spec.display_name.to_ascii_lowercase().contains(&q)
                        || spec.description.to_ascii_lowercase().contains(&q)
                        || spec.id.to_ascii_lowercase().contains(&q)
                        || spec.category.to_ascii_lowercase().contains(&q);
                    if !hit {
                        return false;
                    }
                }
                true
            })
            .collect()
    }

    fn search_box_rect(ox: usize, oy: usize, cw: usize) -> Option<(usize, usize, usize, usize)> {
        let sx = ox + 234;
        let right_reserve = 50usize;
        if cw < 320 || sx + 74 + right_reserve > ox + cw {
            return None;
        }
        let sw = (ox + cw).saturating_sub(sx + right_reserve).min(176);
        Some((sx, oy + 5, sw, 18))
    }

    fn category_chip_rects(ox: usize, oy: usize, cw: usize) -> Vec<(StoreCategory, usize, usize, usize, usize)> {
        let mut out = Vec::new();
        let cy = oy + TOOLBAR_H + 4;
        let mut cx = ox + 8;
        let limit = ox + cw.saturating_sub(8);
        for &cat in &StoreCategory::ALL {
            let lbl = cat.label();
            let w = (ttf::text_width_px(lbl, 11) + 14).clamp(32, 92);
            if cx + w > limit {
                break;
            }
            out.push((cat, cx, cy, w, 18));
            cx += w + 5;
        }
        out
    }

    fn perform_store_action(&mut self, item_id: &str, item_name: &str, act_kind: u8) -> (bool, Option<AppStoreAction>) {
        match act_kind {
            0 => match store_live::install_catalog_app(item_id) {
                Ok(rec) => {
                    let short_sha = &rec.sha256_hex[..12.min(rec.sha256_hex.len())];
                    self.status_is_error = false;
                    self.status_line = format!(
                        "Installed {} v{} [Ed25519 {}..]",
                        rec.id, rec.version, short_sha
                    );
                    (true, Some(AppStoreAction::RefreshDesktop))
                }
                Err(e) => {
                    self.status_is_error = true;
                    self.status_line = format!("Install failed: {}", e);
                    (true, None)
                }
            },
            1 => match store_live::launch_app(item_id) {
                Ok(out) => {
                    let first = out.lines().next().unwrap_or("Launched");
                    self.status_is_error = false;
                    self.status_line = format!("Run: {}", first);
                    self.last_launch_log = Some((String::from(item_id), out));
                    (true, None)
                }
                Err(e) => {
                    self.status_is_error = true;
                    self.status_line = format!("Launch failed: {}", e);
                    (true, None)
                }
            },
            2 => {
                if shortcuts::has_package_shortcut(item_id) {
                    if shortcuts::remove_by_target_pkg(item_id) {
                        self.status_is_error = false;
                        self.status_line = format!("Unpinned {} from Desktop", item_id);
                        return (true, Some(AppStoreAction::RefreshDesktop));
                    }
                    self.status_is_error = true;
                    self.status_line = String::from("Desktop shortcut not found");
                    (true, None)
                } else {
                    match shortcuts::add_package(item_id, None) {
                        Ok(_) => {
                            self.status_is_error = false;
                            self.status_line = format!("Pinned {} -> Desktop", item_name);
                            (true, Some(AppStoreAction::RefreshDesktop))
                        }
                        Err(e) => {
                            self.status_is_error = true;
                            self.status_line = String::from(e);
                            (true, None)
                        }
                    }
                }
            }
            _ => match store_live::uninstall_app(item_id) {
                Ok(()) => {
                    shortcuts::remove_for_package(item_id);
                    self.status_is_error = false;
                    self.status_line = format!("Uninstalled {} (/disk/apps synced)", item_id);
                    (true, Some(AppStoreAction::RefreshDesktop))
                }
                Err(e) => {
                    self.status_is_error = true;
                    self.status_line = format!("Uninstall failed: {}", e);
                    (true, None)
                }
            },
        }
    }

    #[inline]
    fn card_height(ch: usize) -> usize {
        if ch >= 240 { 50 } else { 44 }
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let new_tab = if my >= oy + 5 && my < oy + 23 {
            if mx >= ox + 8 && mx < ox + 78 {
                Some(0)
            } else if mx >= ox + 82 && mx < ox + 158 {
                Some(1)
            } else if mx >= ox + 162 && mx < ox + 228 {
                Some(2)
            } else {
                None
            }
        } else {
            None
        };
        let card_x = ox + 8;
        let card_w = cw.saturating_sub(24);
        let card_y0 = oy + TOOLBAR_H + STORE_CAT_BAR_H + 6;
        let card_h = Self::card_height(ch);
        let list_h = ch.saturating_sub(TOOLBAR_H + STORE_CAT_BAR_H + 44);
        let max_cards = list_h / card_h;
        let mut new_card = None;
        let mut new_btn = None;
        if self.detail_app_id.is_none() && mx >= card_x && mx < card_x + card_w && my >= card_y0 && max_cards > 0 {
            let slot = (my - card_y0) / card_h;
            let cy = card_y0 + slot * card_h;
            if slot < max_cards && my < cy + card_h.saturating_sub(6) {
                new_card = Some(slot);
                let btn_y = cy + (card_h.saturating_sub(26)) / 2;
                if my >= btn_y && my < btn_y + 22 {
                    if mx >= card_x + card_w.saturating_sub(42) && mx < card_x + card_w.saturating_sub(6) {
                        new_btn = Some((slot, 3));
                    } else if mx >= card_x + card_w.saturating_sub(66) && mx < card_x + card_w.saturating_sub(6) {
                        new_btn = Some((slot, 0));
                    } else if mx >= card_x + card_w.saturating_sub(96) && mx < card_x + card_w.saturating_sub(46) {
                        new_btn = Some((slot, 2));
                    } else if mx >= card_x + card_w.saturating_sub(148) && mx < card_x + card_w.saturating_sub(100) {
                        new_btn = Some((slot, 1));
                    }
                }
            }
        }
        let new_sb = self.detail_app_id.is_none()
            && mx >= ox + cw.saturating_sub(12)
            && mx < ox + cw
            && my >= card_y0
            && my < card_y0 + list_h;
        let changed = new_tab != self.hover_tab
            || new_card != self.hover_card
            || new_btn != self.hover_btn
            || new_sb != self.hover_scrollbar;
        self.hover_tab = new_tab;
        self.hover_card = new_card;
        self.hover_btn = new_btn;
        self.hover_scrollbar = new_sb;
        changed
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hover_tab.is_some()
            || self.hover_card.is_some()
            || self.hover_btn.is_some()
            || self.hover_scrollbar;
        self.hover_tab = None;
        self.hover_card = None;
        self.hover_btn = None;
        self.hover_scrollbar = false;
        changed
    }

    pub fn sync_external_notice(&mut self, msg: String, is_err: bool) {
        self.status_line = msg;
        self.status_is_error = is_err;
    }

    fn draw_store_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize, app_id: &str) {
        match app_id {
            "wmos-calc-pro" => icons::draw_dock_icon(fb, x, y, size, 4),
            "wmos-hex-inspect" => icons::draw_pkg_icon(fb, x, y, size, "devtools"),
            "wmos-net-bench" => icons::draw_pkg_icon(fb, x, y, size, "sysbench"),
            "wmos-sys-diag" => icons::draw_pkg_icon(fb, x, y, size, "hello-cli"),
            "wmos-md-viewer" => icons::draw_pkg_icon(fb, x, y, size, "marknote"),
            "wmos-audio-tone" => icons::draw_pkg_icon(fb, x, y, size, "wmos-media"),
            _ => icons::draw_pkg_icon(fb, x, y, size, app_id),
        }
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if self.detail_app_id.is_some() {
            return false;
        }
        let total = match self.view {
            StoreView::Discover | StoreView::Installed => self.filtered_store_items().len(),
            StoreView::Bundles => self.filtered_bundle_items().len(),
        };
        if delta == 0 || total == 0 {
            return false;
        }
        let max_s = total.saturating_sub(1);
        let ns = if delta < 0 {
            self.scroll.saturating_add((-delta) as usize).min(max_s)
        } else {
            self.scroll.saturating_sub(delta as usize)
        };
        if ns != self.scroll {
            self.scroll = ns;
            true
        } else {
            false
        }
    }

    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        just_pressed: bool,
    ) -> (bool, Option<AppStoreAction>) {
        if !just_pressed {
            return (false, None);
        }
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);

        // Toolbar Search Bar hit test
        if let Some((sx, sy, sw, sh)) = Self::search_box_rect(ox, oy, cw) {
            if mx >= sx && mx < sx + sw && my >= sy && my < sy + sh {
                if !self.search_query.is_empty() && mx >= sx + sw.saturating_sub(16) {
                    self.search_query.clear();
                    self.search_focused = false;
                    self.scroll = 0;
                } else {
                    self.search_focused = true;
                }
                return (true, None);
            }
        }
        self.search_focused = false;

        // Tabs row: [Discover] [Installed] [Bundles]
        if my >= oy + 5 && my < oy + 23 {
            if mx >= ox + 8 && mx < ox + 78 {
                self.view = StoreView::Discover;
                self.detail_app_id = None;
                self.scroll = 0;
                return (true, None);
            }
            if mx >= ox + 82 && mx < ox + 158 {
                self.view = StoreView::Installed;
                self.detail_app_id = None;
                self.scroll = 0;
                return (true, None);
            }
            if mx >= ox + 162 && mx < ox + 228 {
                self.view = StoreView::Bundles;
                self.detail_app_id = None;
                self.scroll = 0;
                return (true, None);
            }
        }

        // Inline App Detail & Ed25519 Trust Sheet hit test
        if let Some(detail_id) = self.detail_app_id.clone() {
            let sheet_y = oy + TOOLBAR_H + 6;
            if mx >= ox + 10 && mx < ox + 74 && my >= sheet_y && my < sheet_y + 20 {
                self.detail_app_id = None;
                return (true, None);
            }
            if let Some(item) = store_live::catalog().iter().find(|i| i.id == detail_id.as_str()) {
                let hdr_y = sheet_y + 26;
                let btn_y = hdr_y + 18;
                let card_x = ox + 10;
                let card_w = cw.saturating_sub(20);
                if my >= btn_y && my < btn_y + 22 {
                    let inst = store_live::is_installed(item.id);
                    if !inst {
                        let gx = card_x + card_w.saturating_sub(68);
                        if mx >= gx && mx < gx + 60 {
                            return self.perform_store_action(item.id, item.name, 0);
                        }
                    } else {
                        let ox_open = card_x + card_w.saturating_sub(152);
                        let ox_dt = card_x + card_w.saturating_sub(100);
                        let ox_del = card_x + card_w.saturating_sub(48);
                        if mx >= ox_open && mx < ox_open + 46 {
                            return self.perform_store_action(item.id, item.name, 1);
                        }
                        if mx >= ox_dt && mx < ox_dt + 46 {
                            return self.perform_store_action(item.id, item.name, 2);
                        }
                        if mx >= ox_del && mx < ox_del + 38 {
                            return self.perform_store_action(item.id, item.name, 3);
                        }
                    }
                }
            }
            return (false, None);
        }

        // Category Filter Chips hit test
        for (cat, cx, cy, cw_chip, ch_chip) in Self::category_chip_rects(ox, oy, cw) {
            if mx >= cx && mx < cx + cw_chip && my >= cy && my < cy + ch_chip {
                self.category = cat;
                self.scroll = 0;
                return (true, None);
            }
        }

        let card_x = ox + 8;
        let card_w = cw.saturating_sub(24);
        let card_y0 = oy + TOOLBAR_H + STORE_CAT_BAR_H + 6;
        let card_h = Self::card_height(ch);
        let list_h = ch.saturating_sub(TOOLBAR_H + STORE_CAT_BAR_H + 44);
        let max_cards = list_h / card_h;

        // Interactive right-edge overlay scrollbar track click/scrub
        if mx >= ox + cw.saturating_sub(12) && mx < ox + cw && my >= card_y0 && my < card_y0 + list_h {
            let total = match self.view {
                StoreView::Bundles => self.filtered_bundle_items().len(),
                StoreView::Discover | StoreView::Installed => self.filtered_store_items().len(),
            };
            if let Some(ns) = scrollbar_click_to_offset(my, card_y0, list_h, max_cards.max(1), total) {
                self.scroll = ns;
                return (true, None);
            }
        }

        if self.view == StoreView::Bundles {
            let filtered = self.filtered_bundle_items();
            let mut shown_idx = 0usize;
            for spec in filtered.iter().skip(self.scroll) {
                if shown_idx >= max_cards {
                    break;
                }
                let inst = pkg::is_installed(spec.id);
                let cy = card_y0 + shown_idx * card_h;
                shown_idx += 1;
                let btn_y = cy + (card_h.saturating_sub(26)) / 2;
                if my >= btn_y && my < btn_y + 22 {
                    if !inst {
                        let gx = card_x + card_w.saturating_sub(62);
                        if mx >= gx && mx < gx + 54 {
                            match pkg::install(spec.id) {
                                Ok(p) => {
                                    self.status_is_error = false;
                                    self.status_line = format!("Installed /{}", p.bundle_path);
                                    return (true, Some(AppStoreAction::RefreshDesktop));
                                }
                                Err(e) => {
                                    self.status_is_error = true;
                                    self.status_line = String::from(e);
                                    return (true, None);
                                }
                            }
                        }
                    } else {
                        let ox_open = card_x + card_w.saturating_sub(148);
                        let ox_dt = card_x + card_w.saturating_sub(96);
                        let ox_del = card_x + card_w.saturating_sub(44);
                        if mx >= ox_open && mx < ox_open + 46 {
                            match pkg::launch(spec.id) {
                                Ok(LaunchResult::Output(txt)) => {
                                    let first = txt.lines().next().unwrap_or("Launched");
                                    self.status_is_error = false;
                                    self.status_line = String::from(first);
                                    return (true, None);
                                }
                                Ok(LaunchResult::OpenApp(app_idx)) => {
                                    self.status_is_error = false;
                                    self.status_line = format!("Opened {}", spec.display_name);
                                    return (true, Some(AppStoreAction::OpenApp(app_idx)));
                                }
                                Ok(LaunchResult::OpenFile(f)) => {
                                    self.status_is_error = false;
                                    self.status_line = format!("Opening {}", f);
                                    return (true, Some(AppStoreAction::OpenFile(f)));
                                }
                                Err(e) => {
                                    self.status_is_error = true;
                                    self.status_line = String::from(e);
                                    return (true, None);
                                }
                            }
                        }
                        if mx >= ox_dt && mx < ox_dt + 46 {
                            if shortcuts::has_package_shortcut(spec.id) {
                                match shortcuts::remove(spec.id) {
                                    Ok(()) => {
                                        self.status_is_error = false;
                                        self.status_line = format!("Unpinned {} from Desktop", spec.id);
                                        return (true, Some(AppStoreAction::RefreshDesktop));
                                    }
                                    Err(e) => {
                                        self.status_is_error = true;
                                        self.status_line = String::from(e);
                                        return (true, None);
                                    }
                                }
                            } else {
                                match shortcuts::add_package(spec.id, None) {
                                    Ok(_) => {
                                        self.status_is_error = false;
                                        self.status_line = format!("Pinned {} -> Desktop", spec.display_name);
                                        return (true, Some(AppStoreAction::RefreshDesktop));
                                    }
                                    Err(e) => {
                                        self.status_is_error = true;
                                        self.status_line = String::from(e);
                                        return (true, None);
                                    }
                                }
                            }
                        }
                        if mx >= ox_del && mx < ox_del + 38 {
                            match pkg::remove(spec.id) {
                                Ok(()) => {
                                    self.status_is_error = false;
                                    self.status_line = format!("Removed {}", spec.bundle_name);
                                    return (true, Some(AppStoreAction::RefreshDesktop));
                                }
                                Err(e) => {
                                    self.status_is_error = true;
                                    self.status_line = String::from(e);
                                    return (true, None);
                                }
                            }
                        }
                    }
                }
            }
            return (false, None);
        }

        let filtered = self.filtered_store_items();
        let mut shown_idx = 0usize;
        for item in filtered.iter().skip(self.scroll) {
            if shown_idx >= max_cards {
                break;
            }
            let inst = store_live::is_installed(item.id);
            let cy = card_y0 + shown_idx * card_h;
            let card_body_h = card_h.saturating_sub(6);
            shown_idx += 1;
            let btn_y = cy + (card_h.saturating_sub(26)) / 2;
            if my >= btn_y && my < btn_y + 22 {
                if !inst {
                    let gx = card_x + card_w.saturating_sub(66);
                    if mx >= gx && mx < gx + 58 {
                        return self.perform_store_action(item.id, item.name, 0);
                    }
                } else {
                    let ox_open = card_x + card_w.saturating_sub(148);
                    let ox_dt = card_x + card_w.saturating_sub(96);
                    let ox_del = card_x + card_w.saturating_sub(44);
                    if mx >= ox_open && mx < ox_open + 46 {
                        return self.perform_store_action(item.id, item.name, 1);
                    }
                    if mx >= ox_dt && mx < ox_dt + 46 {
                        return self.perform_store_action(item.id, item.name, 2);
                    }
                    if mx >= ox_del && mx < ox_del + 38 {
                        return self.perform_store_action(item.id, item.name, 3);
                    }
                }
            }
            // Clicking card body opens inline App Detail & Ed25519 Trust Sheet
            if mx >= card_x && mx < card_x + card_w && my >= cy && my < cy + card_body_h {
                self.detail_app_id = Some(String::from(item.id));
                return (true, None);
            }
        }
        (false, None)
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 200 || ch < 140 {
            return;
        }
        let is_light = pal.win_bg.r > 180;
        let card_tint = color::WHITE;
        let status_bg = if is_light {
            Color::rgb(236, 239, 246)
        } else {
            pal.term_bg
        };

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, pal.title_inactive);
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, pal.win_border);

        let tab_bg = |active: bool, idx: u8| -> Color {
            if active {
                pal.accent
            } else if self.hover_tab == Some(idx) {
                pal.surface_alt.lighten(if is_light { 10 } else { 22 })
            } else {
                pal.surface_alt
            }
        };
        draw_button(fb, ox + 8, oy + 5, 70, 18, i18n::tr("Discover", "精选"), tab_bg(self.view == StoreView::Discover, 0));
        draw_button(fb, ox + 82, oy + 5, 76, 18, i18n::tr("Installed", "已安装"), tab_bg(self.view == StoreView::Installed, 1));
        if cw >= 260 {
            draw_button(fb, ox + 162, oy + 5, 66, 18, i18n::tr("Bundles", "套件"), tab_bg(self.view == StoreView::Bundles, 2));
        }

        // Live Search Bar in Toolbar
        if let Some((sx, sy, sw, sh)) = Self::search_box_rect(ox, oy, cw) {
            let s_bg = if is_light { color::WHITE } else { pal.term_bg };
            fb.fill_rounded_rect(sx, sy, sw, sh, 9, s_bg);
            fb.draw_rounded_rect_outline(
                sx,
                sy,
                sw,
                sh,
                9,
                if self.search_focused { pal.accent } else { pal.win_border },
            );
            if self.search_focused {
                fb.draw_focus_ring_aa(sx, sy, sw, sh, 9, pal.accent);
            }
            icons::draw_search_icon(fb, sx + 5, sy + 3, pal.text_muted);
            let txt_max = sw.saturating_sub(if self.search_query.is_empty() { 24 } else { 36 });
            if self.search_query.is_empty() && !self.search_focused {
                ttf::draw_str(fb, sx + 20, sy + 3, i18n::tr("Search apps...", "搜索应用..."), 11, pal.text_muted, txt_max);
            } else {
                let disp = if self.search_focused {
                    format!("{}_", self.search_query)
                } else {
                    self.search_query.clone()
                };
                ttf::draw_str(fb, sx + 20, sy + 3, &disp, 11, pal.text_primary, txt_max);
            }
            if !self.search_query.is_empty() {
                fb.draw_str(sx + sw.saturating_sub(12), sy + 5, "x", pal.text_muted, None);
            }
        }

        let installed_records = store_live::list_installed_persistent();
        let catalog = store_live::catalog();
        let badge = if self.view == StoreView::Bundles {
            format!("{}/{}", pkg::installed().len(), pkg::catalog().len())
        } else {
            format!("{}/{}", installed_records.len(), catalog.len())
        };
        let bw = badge.len() * 8;
        if cw > 236 + bw {
            fb.draw_str(ox + cw - bw - 10, oy + 10, &badge, pal.accent_bright, None);
        }

        // Inline App Detail & Ed25519 Trust Sheet
        if let Some(ref detail_id) = self.detail_app_id {
            if let Some(item) = catalog.iter().find(|it| it.id == detail_id.as_str()) {
                let sheet_y = oy + TOOLBAR_H + 6;
                let card_x = ox + 10;
                let card_w = cw.saturating_sub(20);
                let bottom_limit = oy + ch.saturating_sub(38);

                draw_pill_button(fb, card_x, sheet_y, 64, 20, i18n::tr("< Back", "< 返回"), pal.surface_alt);
                fb.fill_rounded_rect(card_x + 72, sheet_y + 1, 134, 18, 9, Color::rgb(22, 148, 92));
                fb.draw_str_centered(card_x + 72, sheet_y + 6, 134, "Ed25519 Root CA", color::WHITE, None);

                let inst_rec = installed_records.iter().find(|r| r.id == item.id);
                let inst = inst_rec.is_some() || store_live::is_installed(item.id);

                // Header Card
                let hdr_y = sheet_y + 26;
                let hdr_h = 60usize;
                let card_alpha = if is_light { 232 } else { 24 };
                fb.fill_rounded_rect_alpha(card_x, hdr_y, card_w, hdr_h, 12, card_tint, card_alpha);
                fb.draw_rounded_rect_outline_alpha(card_x, hdr_y, card_w, hdr_h, 12, pal.win_border, 160);
                Self::draw_store_icon(fb, card_x + 10, hdr_y + 8, 44, item.id);

                let btn_reserve = if inst { 164 } else { 80 };
                let info_w = card_w.saturating_sub(66 + btn_reserve);
                ttf::draw_str(fb, card_x + 62, hdr_y + 8, item.name, 14, pal.text_primary, info_w);
                let meta_line = format!("v{} · {} · {} KB · {}", item.version, item.developer, item.size_kb, item.category);
                ttf::draw_str(fb, card_x + 62, hdr_y + 26, &meta_line, 11, pal.accent_bright, info_w);
                ttf::draw_str(fb, card_x + 62, hdr_y + 42, item.description, 11, pal.text_muted, card_w.saturating_sub(72));

                let btn_y = hdr_y + 18;
                if !inst {
                    draw_pill_button(fb, card_x + card_w.saturating_sub(68), btn_y, 60, 22, i18n::tr("GET", "安装"), pal.accent);
                } else {
                    let pinned = shortcuts::has_package_shortcut(item.id);
                    draw_pill_button(fb, card_x + card_w.saturating_sub(152), btn_y, 46, 22, i18n::tr("OPEN", "运行"), color::DOT_GREEN);
                    draw_pill_button(
                        fb,
                        card_x + card_w.saturating_sub(100),
                        btn_y,
                        46,
                        22,
                        if pinned { i18n::tr("ON DT", "已钉") } else { i18n::tr("+DT", "+桌面") },
                        if pinned { color::TERM_AMBER } else { pal.accent },
                    );
                    draw_pill_button(fb, card_x + card_w.saturating_sub(48), btn_y, 38, 22, i18n::tr("DEL", "卸载"), color::DOT_RED);
                }

                // Ed25519 Trust & Persistence Card
                let trust_y = hdr_y + hdr_h + 8;
                let trust_h = 74usize;
                if trust_y + trust_h <= bottom_limit {
                    fb.fill_rounded_rect_alpha(card_x, trust_y, card_w, trust_h, 10, card_tint, card_alpha);
                    fb.draw_rounded_rect_outline_alpha(card_x, trust_y, card_w, trust_h, 10, Color::rgb(22, 148, 92), 140);
                    let wapp_path = inst_rec
                        .map(|r| r.wapp_path.clone())
                        .unwrap_or_else(|| format!("/disk/apps/{}.wapp", item.id));
                    let root_hex = crate::crypto::ed25519::hex_encode(&crate::pkg::wapp::store_root_public_key());
                    let sha_line = if let Some(rec) = inst_rec {
                        format!("SHA-256: {}..", &rec.sha256_hex[..32.min(rec.sha256_hex.len())])
                    } else {
                        String::from("SHA-256: Computed & verified on install (FIPS 180-4)")
                    };
                    let tw = card_w.saturating_sub(20);
                    ttf::draw_str(fb, card_x + 10, trust_y + 7, "Ed25519 Two-Tier PKI Trust Sheet", 12, Color::rgb(34, 168, 76), tw);
                    fb.draw_str_clipped(card_x + 10, trust_y + 24, tw, &format!("Bundle : {}", wapp_path), pal.text_primary, None);
                    fb.draw_str_clipped(card_x + 10, trust_y + 39, tw, &format!("Root CA: {}.. (Verified)", &root_hex[..24]), pal.accent_bright, None);
                    fb.draw_str_clipped(card_x + 10, trust_y + 54, tw, &sha_line, pal.text_muted, None);
                }

                // Multi-line Launch Output Log Card
                let log_y = trust_y + trust_h + 8;
                let log_h = bottom_limit.saturating_sub(log_y);
                if log_h >= 40 {
                    fb.fill_rounded_rect(card_x, log_y, card_w, log_h, 10, status_bg);
                    fb.draw_rounded_rect_outline(card_x, log_y, card_w, log_h, 10, pal.win_border);
                    ttf::draw_str(fb, card_x + 10, log_y + 6, i18n::tr("Launch Output Log", "运行输出日志"), 11, pal.accent_bright, card_w.saturating_sub(20));
                    let log_txt = match self.last_launch_log {
                        Some((ref lid, ref out)) if lid == item.id => out.as_str(),
                        _ => "Click OPEN to run signed Wasm/ELF payload and view full multi-line output.",
                    };
                    let mut ly = log_y + 22;
                    for line in log_txt.lines().take(6) {
                        if ly + 11 > log_y + log_h - 4 {
                            break;
                        }
                        fb.draw_str_clipped(card_x + 10, ly, card_w.saturating_sub(20), line, pal.text_primary, None);
                        ly += 12;
                    }
                }

                // Live status feedback banner
                let fy = oy + ch.saturating_sub(32);
                fb.fill_rounded_rect(ox + 8, fy, cw.saturating_sub(16), 24, 8, status_bg);
                fb.draw_rounded_rect_outline_alpha(
                    ox + 8,
                    fy,
                    cw.saturating_sub(16),
                    24,
                    8,
                    if self.status_is_error { color::DOT_RED } else { pal.win_border },
                    200,
                );
                ttf::draw_str(
                    fb,
                    ox + 14,
                    fy + 6,
                    &self.status_line,
                    11,
                    if self.status_is_error { color::DOT_RED } else { pal.accent_bright },
                    cw.saturating_sub(28),
                );
                return;
            }
        }

        // Clickable Category Filter Chips Strip
        for (cat, cx, cy, cw_chip, ch_chip) in Self::category_chip_rects(ox, oy, cw) {
            let active = self.category == cat;
            let bg = if active {
                pal.accent
            } else if is_light {
                Color::rgb(230, 234, 242)
            } else {
                pal.surface_alt
            };
            fb.fill_rounded_rect(cx, cy, cw_chip, ch_chip, 9, bg);
            if !active {
                fb.draw_rounded_rect_outline(cx, cy, cw_chip, ch_chip, 9, pal.win_border);
            }
            let tw = ttf::text_width_px(cat.label(), 11).min(cw_chip.saturating_sub(8));
            ttf::draw_str(
                fb,
                cx + cw_chip.saturating_sub(tw) / 2,
                cy + 3,
                cat.label(),
                11,
                if active { color::WHITE } else { pal.text_primary },
                cw_chip.saturating_sub(6),
            );
        }

        let card_x = ox + 8;
        let card_w = cw.saturating_sub(24);
        let card_y0 = oy + TOOLBAR_H + STORE_CAT_BAR_H + 6;
        let card_h = Self::card_height(ch);
        let card_body_h = card_h.saturating_sub(6);
        let list_h = ch.saturating_sub(TOOLBAR_H + STORE_CAT_BAR_H + 44);
        let max_cards = list_h / card_h;
        let total_items: usize;

        if self.view == StoreView::Bundles {
            let pkgs = self.filtered_bundle_items();
            total_items = pkgs.len();
            let mut shown = 0usize;
            for spec in pkgs.iter().skip(self.scroll) {
                if shown >= max_cards {
                    break;
                }
                let inst = pkg::is_installed(spec.id);
                let cy = card_y0 + shown * card_h;
                let hovered = self.hover_card == Some(shown);
                let slot = shown;
                shown += 1;

                let alpha = if is_light {
                    if hovered { 242 } else { 208 }
                } else if hovered {
                    38
                } else {
                    20
                };
                fb.fill_rounded_rect_alpha(card_x, cy, card_w, card_body_h, 12, card_tint, alpha);
                fb.draw_rounded_rect_outline_alpha(
                    card_x,
                    cy,
                    card_w,
                    card_body_h,
                    12,
                    if hovered { pal.accent_bright } else if is_light { pal.win_border } else { color::WHITE },
                    if hovered { 156 } else if is_light { 160 } else { 32 },
                );
                icons::draw_pkg_icon(fb, card_x + 8, cy + (card_body_h.saturating_sub(32)) / 2, 32, spec.id);

                let disp = if i18n::is_zh() { spec.display_name_zh } else { spec.display_name };
                let desc = if i18n::is_zh() { spec.description_zh } else { spec.description };
                let title = format!("{} v{} [{}]", disp, spec.version, spec.category);
                let reserve = if inst { 202 } else { 118 };
                let max_title_w = card_w.saturating_sub(reserve);
                ttf::draw_str(fb, card_x + 48, cy + 7, &title, 12, pal.text_primary, max_title_w);
                ttf::draw_str(fb, card_x + 48, cy + 24, desc, 11, pal.text_muted, max_title_w);

                let btn_y = cy + (card_body_h.saturating_sub(20)) / 2;
                if !inst {
                    let c = if self.hover_btn == Some((slot, 0)) { pal.accent.lighten(24) } else { pal.accent };
                    draw_pill_button(fb, card_x + card_w.saturating_sub(62), btn_y, 54, 20, i18n::tr("GET", "获取"), c);
                } else {
                    let pinned = shortcuts::has_package_shortcut(spec.id);
                    let c_open = if self.hover_btn == Some((slot, 1)) { color::DOT_GREEN.lighten(24) } else { color::DOT_GREEN };
                    let c_pin_base = if pinned { color::TERM_AMBER } else { pal.accent };
                    let c_pin = if self.hover_btn == Some((slot, 2)) { c_pin_base.lighten(24) } else { c_pin_base };
                    let c_del = if self.hover_btn == Some((slot, 3)) { color::DOT_RED.lighten(24) } else { color::DOT_RED };
                    draw_pill_button(fb, card_x + card_w.saturating_sub(148), btn_y, 46, 20, i18n::tr("OPEN", "打开"), c_open);
                    draw_pill_button(
                        fb,
                        card_x + card_w.saturating_sub(96),
                        btn_y,
                        46,
                        20,
                        if pinned { i18n::tr("ON DT", "已钉") } else { i18n::tr("+DT", "+桌面") },
                        c_pin,
                    );
                    draw_pill_button(fb, card_x + card_w.saturating_sub(44), btn_y, 38, 20, i18n::tr("DEL", "卸载"), c_del);
                }
            }
        } else {
            let filtered = self.filtered_store_items();
            total_items = filtered.len();
            let mut shown = 0usize;
            for item in filtered.iter().skip(self.scroll) {
                if shown >= max_cards {
                    break;
                }
                let inst = store_live::is_installed(item.id);
                let cy = card_y0 + shown * card_h;
                let hovered = self.hover_card == Some(shown);
                let slot = shown;
                shown += 1;

                let alpha = if is_light {
                    if hovered { 242 } else { 208 }
                } else if hovered {
                    38
                } else {
                    20
                };
                fb.fill_rounded_rect_alpha(card_x, cy, card_w, card_body_h, 12, card_tint, alpha);
                fb.draw_rounded_rect_outline_alpha(
                    card_x,
                    cy,
                    card_w,
                    card_body_h,
                    12,
                    if hovered { pal.accent_bright } else if is_light { pal.win_border } else { color::WHITE },
                    if hovered { 156 } else if is_light { 160 } else { 32 },
                );

                Self::draw_store_icon(fb, card_x + 8, cy + (card_body_h.saturating_sub(32)) / 2, 32, item.id);

                let title = format!("{} v{} [{}]", item.name, item.version, item.category);
                let sub = if inst {
                    format!("Ed25519 Verified | {} | {}", item.developer, item.description)
                } else {
                    format!("{} | {} KB | {}", item.developer, item.size_kb, item.description)
                };
                let reserve = if inst { 202 } else { 122 };
                let max_title_w = card_w.saturating_sub(reserve);
                ttf::draw_str(fb, card_x + 48, cy + 7, &title, 12, pal.text_primary, max_title_w);
                ttf::draw_str(
                    fb,
                    card_x + 48,
                    cy + 24,
                    &sub,
                    11,
                    if inst { Color::rgb(34, 168, 76) } else { pal.text_muted },
                    max_title_w,
                );

                let btn_y = cy + (card_body_h.saturating_sub(20)) / 2;
                if !inst {
                    let c = if self.hover_btn == Some((slot, 0)) { pal.accent.lighten(24) } else { pal.accent };
                    draw_pill_button(
                        fb,
                        card_x + card_w.saturating_sub(66),
                        btn_y,
                        58,
                        20,
                        i18n::tr("GET", "安装"),
                        c,
                    );
                } else {
                    let pinned = shortcuts::has_package_shortcut(item.id);
                    let c_open = if self.hover_btn == Some((slot, 1)) { color::DOT_GREEN.lighten(24) } else { color::DOT_GREEN };
                    let c_pin_base = if pinned { color::TERM_AMBER } else { pal.accent };
                    let c_pin = if self.hover_btn == Some((slot, 2)) { c_pin_base.lighten(24) } else { c_pin_base };
                    let c_del = if self.hover_btn == Some((slot, 3)) { color::DOT_RED.lighten(24) } else { color::DOT_RED };
                    draw_pill_button(fb, card_x + card_w.saturating_sub(148), btn_y, 46, 20, i18n::tr("OPEN", "运行"), c_open);
                    draw_pill_button(
                        fb,
                        card_x + card_w.saturating_sub(96),
                        btn_y,
                        46,
                        20,
                        if pinned { i18n::tr("ON DT", "已钉") } else { i18n::tr("+DT", "+桌面") },
                        c_pin,
                    );
                    draw_pill_button(fb, card_x + card_w.saturating_sub(44), btn_y, 38, 20, i18n::tr("DEL", "卸载"), c_del);
                }
            }

            if shown == 0 {
                let empty_msg = if !self.search_query.is_empty() || self.category != StoreCategory::All {
                    i18n::tr("No matching apps for current filter.", "当前筛选条件下没有匹配的应用。")
                } else {
                    i18n::tr(
                        "No signed .wapp apps installed yet. Open Discover to install.",
                        "暂未安装签名 .wapp 应用，请切换到“精选”点击安装。",
                    )
                };
                ttf::draw_str(fb, card_x + 12, card_y0 + 18, empty_msg, 12, pal.text_muted, card_w.saturating_sub(24));
            }
        }

        fb.draw_apple_scrollbar(
            ox + cw.saturating_sub(11),
            card_y0,
            list_h,
            self.scroll,
            max_cards.max(1),
            total_items,
            self.hover_scrollbar,
            !is_light,
        );

        // Live status feedback banner
        let fy = oy + ch.saturating_sub(32);
        fb.fill_rounded_rect(ox + 8, fy, cw.saturating_sub(16), 24, 8, status_bg);
        fb.draw_rounded_rect_outline_alpha(
            ox + 8,
            fy,
            cw.saturating_sub(16),
            24,
            8,
            if self.status_is_error { color::DOT_RED } else { pal.win_border },
            200,
        );
        ttf::draw_str(
            fb,
            ox + 14,
            fy + 6,
            &self.status_line,
            11,
            if self.status_is_error { color::DOT_RED } else { pal.accent_bright },
            cw.saturating_sub(28),
        );
    }
}

fn draw_pill_button(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    label: &str,
    bg: Color,
) {
    let rad = (h / 2).max(6);
    fb.fill_rounded_gradient_v(x, y, w, h, rad, bg.lighten(16), bg.darken(8));
    if w > 12 {
        fb.fill_rect_alpha(x + 6, y + 1, w - 12, 1, color::WHITE, 52);
    }
    fb.draw_rounded_rect_outline_alpha(x, y, w, h, rad, color::WHITE, 46);
    let ty = y + h.saturating_sub(8) / 2;
    let lum = (bg.r as u16 * 3 + bg.g as u16 * 6 + bg.b as u16) / 10;
    let fg = if lum > 190 { Color::rgb(20, 22, 28) } else { color::WHITE };
    fb.draw_str_centered(x, ty, w, label, fg, None);
}

fn draw_button(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    label: &str,
    bg: Color,
) {
    let rad = (h / 3).clamp(4, 7);
    fb.fill_rounded_gradient_v(x, y, w, h, rad, bg.lighten(18), bg.darken(10));
    if w > 8 {
        fb.fill_rect_alpha(x + 4, y + 1, w - 8, 1, color::WHITE, 46);
    }
    fb.draw_rounded_rect_outline_alpha(x, y, w, h, rad, color::WHITE, 42);
    let ty = y + h.saturating_sub(8) / 2;
    let lum = (bg.r as u16 * 3 + bg.g as u16 * 6 + bg.b as u16) / 10;
    let fg = if lum > 190 { Color::rgb(20, 22, 28) } else { color::WHITE };
    fb.draw_str_centered(x, ty, w, label, fg, None);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HomeScene {
    Morning,
    Focus,
    Night,
    Away,
}

impl HomeScene {
    const ALL: [HomeScene; 4] = [
        HomeScene::Morning,
        HomeScene::Focus,
        HomeScene::Night,
        HomeScene::Away,
    ];

    fn label(self) -> &'static str {
        match self {
            HomeScene::Morning => "Morning",
            HomeScene::Focus => "Focus",
            HomeScene::Night => "Night",
            HomeScene::Away => "Away",
        }
    }

    fn label_zh(self) -> &'static str {
        match self {
            HomeScene::Morning => "晨起",
            HomeScene::Focus => "专注",
            HomeScene::Night => "晚安",
            HomeScene::Away => "离家",
        }
    }

    fn accent(self) -> Color {
        match self {
            HomeScene::Morning => Color::rgb(245, 158, 11),
            HomeScene::Focus => Color::rgb(10, 132, 255),
            HomeScene::Night => Color::rgb(124, 92, 246),
            HomeScene::Away => Color::rgb(52, 168, 142),
        }
    }

    fn device_states(self) -> [bool; 4] {
        // Order: [lamp, ac, plug, mcu]
        match self {
            HomeScene::Morning => [true, false, true, false],
            HomeScene::Focus => [true, true, true, true],
            HomeScene::Night => [false, true, false, false],
            HomeScene::Away => [false, false, false, false],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HomeRoom {
    All,
    Living,
    Office,
    Lab,
}

impl HomeRoom {
    const ALL: [HomeRoom; 4] = [
        HomeRoom::All,
        HomeRoom::Living,
        HomeRoom::Office,
        HomeRoom::Lab,
    ];

    fn label(self) -> &'static str {
        match self {
            HomeRoom::All => "All",
            HomeRoom::Living => "Living",
            HomeRoom::Office => "Office",
            HomeRoom::Lab => "Lab",
        }
    }

    fn label_zh(self) -> &'static str {
        match self {
            HomeRoom::All => "全部",
            HomeRoom::Living => "客厅",
            HomeRoom::Office => "书房",
            HomeRoom::Lab => "实验室",
        }
    }
}

const HOME_HDR_H: usize = 32;
const HOME_SCENES_H: usize = 26;
const HOME_TILES_H: usize = 42;
const HOME_ROOMS_H: usize = 24;
const HOME_AUTO_H: usize = 26;

pub struct IotApp {
    status: String,
    active_scene: Option<HomeScene>,
    room_filter: HomeRoom,
    local_power: [Option<bool>; 4],
    lamp_brightness: u8,
    ac_target_c: i32,
    ambient_temp_c: i32,
    auto_good_night: bool,
    auto_temp_ac: bool,
    scroll: usize,
    hover_card: Option<usize>,
    hover_toggle: Option<usize>,
    hover_temp: Option<usize>,
    hover_btn: Option<u8>,
    hover_scrollbar: bool,
}

impl IotApp {
    pub fn new() -> Self {
        Self {
            status: String::from("Ready"),
            active_scene: None,
            room_filter: HomeRoom::All,
            local_power: [None; 4],
            lamp_brightness: 75,
            ac_target_c: 24,
            ambient_temp_c: 24,
            auto_good_night: true,
            auto_temp_ac: true,
            scroll: 0,
            hover_card: None,
            hover_toggle: None,
            hover_temp: None,
            hover_btn: None,
            hover_scrollbar: false,
        }
    }

    fn device_slot(id: &str) -> Option<usize> {
        match id {
            "lamp" => Some(0),
            "ac" => Some(1),
            "plug" => Some(2),
            "mcu" => Some(3),
            _ => None,
        }
    }

    fn device_room(id: &str) -> HomeRoom {
        match id {
            "ac" | "plug" => HomeRoom::Living,
            "lamp" => HomeRoom::Office,
            "mcu" => HomeRoom::Lab,
            _ => HomeRoom::Living,
        }
    }

    fn effective_power(&self, dev: &iot::SmartDevice) -> bool {
        if let Some(slot) = Self::device_slot(dev.id) {
            if let Some(ov) = self.local_power[slot] {
                return ov;
            }
        }
        dev.on
    }

    fn apply_scene(&mut self, scene: HomeScene) {
        let states = scene.device_states();
        for i in 0..4 {
            self.local_power[i] = Some(states[i]);
        }
        match scene {
            HomeScene::Morning => self.lamp_brightness = 85,
            HomeScene::Focus => {
                self.lamp_brightness = 100;
                self.ac_target_c = 22;
            }
            HomeScene::Night => {
                self.lamp_brightness = 15;
                self.ac_target_c = 25;
            }
            HomeScene::Away => {}
        }
        self.active_scene = Some(scene);
        self.status = format!("Scene: {} applied", scene.label());
    }

    fn filtered_devices(&self) -> Vec<iot::SmartDevice> {
        let all = iot::list();
        if self.room_filter == HomeRoom::All {
            return all;
        }
        all.into_iter()
            .filter(|d| Self::device_room(d.id) == self.room_filter)
            .collect()
    }

    fn active_device_counts(&self, all: &[iot::SmartDevice]) -> (usize, usize, usize) {
        let mut active = 0usize;
        let mut watts = 0usize;
        for d in all {
            if self.effective_power(d) {
                active += 1;
                watts += match d.id {
                    "lamp" => (12usize * self.lamp_brightness as usize + 50) / 100,
                    "ac" => 850usize + (30 - self.ac_target_c).max(0) as usize * 45,
                    "plug" => 120usize,
                    "mcu" => 5usize,
                    _ => 15usize,
                };
            }
        }
        (active, all.len(), watts)
    }

    fn parse_temp_from_reply(reply: &str) -> Option<i32> {
        let bytes = reply.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit() {
                let mut val: i32 = 0;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    val = val.saturating_mul(10).saturating_add((bytes[i] - b'0') as i32);
                    i += 1;
                }
                if (0..=60).contains(&val) {
                    return Some(val);
                }
            }
            i += 1;
        }
        None
    }

    #[inline]
    fn iot_layout(win: &Window) -> (usize, usize, usize, usize, usize, usize, usize, usize, usize, usize) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let top_h = HOME_HDR_H + HOME_SCENES_H + HOME_TILES_H + HOME_ROOMS_H + 8;
        let ex = ox + 10;
        let ey = oy + top_h;
        let ew = cw.saturating_sub(20);
        let eh = ch.saturating_sub(top_h + HOME_AUTO_H + 8);
        let row_h = 72usize;
        let max_rows = (eh / row_h).max(1);
        (ox, oy, cw, ch, ex, ey, ew, eh, row_h, max_rows)
    }

    #[inline]
    fn header_btn_rects(ox: usize, oy: usize, cw: usize) -> ((usize, usize, usize, usize), (usize, usize, usize, usize)) {
        let by = oy + 6;
        let bh = 20usize;
        let dhcp_x = ox + 132;
        let dhcp_w = 50usize;
        let ref_x = dhcp_x + dhcp_w + 6;
        let ref_w = 60usize.min(cw.saturating_sub(ref_x.saturating_sub(ox) + 8));
        ((dhcp_x, by, dhcp_w, bh), (ref_x, by, ref_w, bh))
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        let total = self.filtered_devices().len();
        if delta == 0 || total == 0 {
            return false;
        }
        let max_s = total.saturating_sub(1);
        let ns = if delta < 0 {
            self.scroll.saturating_add((-delta) as usize).min(max_s)
        } else {
            self.scroll.saturating_sub(delta as usize)
        };
        if ns != self.scroll {
            self.scroll = ns;
            true
        } else {
            false
        }
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy, cw, _ch, ex, ey, ew, eh, row_h, max_rows) = Self::iot_layout(win);
        let ((dx, dy, dw, dh), (rx, ry, rw, rh)) = Self::header_btn_rects(ox, oy, cw);
        let new_btn = if cw >= 260 {
            if mx >= dx && mx < dx + dw && my >= dy && my < dy + dh {
                Some(0)
            } else if mx >= rx && mx < rx + rw && my >= ry && my < ry + rh {
                Some(1)
            } else {
                None
            }
        } else {
            None
        };
        let card_w = ew.saturating_sub(12);
        let card_h = row_h.saturating_sub(6);
        let devices = self.filtered_devices();
        let mut new_card = None;
        let mut new_toggle = None;
        let mut new_temp = None;
        if mx >= ex && mx < ex + card_w && my >= ey && my < ey + eh {
            let slot = (my - ey) / row_h;
            let cy = ey + slot * row_h;
            if slot < max_rows && self.scroll + slot < devices.len() && my < cy + card_h {
                new_card = Some(slot);
                let toggle_x = ex + card_w.saturating_sub(48);
                let toggle_y = cy + 12;
                if mx >= toggle_x.saturating_sub(4)
                    && mx < toggle_x + 40
                    && my >= toggle_y.saturating_sub(4)
                    && my < toggle_y + 24
                {
                    new_toggle = Some(slot);
                } else if devices[self.scroll + slot].kind == DeviceKind::UartMcu && card_w >= 210 {
                    let temp_x = toggle_x.saturating_sub(56);
                    if mx >= temp_x && mx < temp_x + 48 && my >= toggle_y && my < toggle_y + 20 {
                        new_temp = Some(slot);
                    }
                }
            }
        }
        let new_sb = ew >= 48
            && eh >= 20
            && mx >= ex + ew.saturating_sub(11)
            && mx < ex + ew
            && my >= ey
            && my < ey + eh;
        let changed = new_btn != self.hover_btn
            || new_card != self.hover_card
            || new_toggle != self.hover_toggle
            || new_temp != self.hover_temp
            || new_sb != self.hover_scrollbar;
        self.hover_btn = new_btn;
        self.hover_card = new_card;
        self.hover_toggle = new_toggle;
        self.hover_temp = new_temp;
        self.hover_scrollbar = new_sb;
        changed
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hover_card.is_some()
            || self.hover_toggle.is_some()
            || self.hover_temp.is_some()
            || self.hover_btn.is_some()
            || self.hover_scrollbar;
        self.hover_card = None;
        self.hover_toggle = None;
        self.hover_temp = None;
        self.hover_btn = None;
        self.hover_scrollbar = false;
        changed
    }

    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        just_pressed: bool,
    ) -> bool {
        if !just_pressed {
            return false;
        }
        let (ox, oy, cw, ch, ex, ey, ew, eh, row_h, max_rows) = Self::iot_layout(win);
        if cw < 64 || ch < 64 {
            return false;
        }

        // Top Header: DHCP & Refresh
        let ((dx, dy, dw, dh), (rx, ry, rw, rh)) = Self::header_btn_rects(ox, oy, cw);
        if cw >= 260 && my >= dy && my < dy + dh {
            if mx >= dx && mx < dx + dw {
                match net::dhcp_acquire() {
                    Ok(cfg) => {
                        self.status = format!(
                            "DHCP {}.{}.{}.{}",
                            cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3]
                        );
                    }
                    Err(e) => {
                        self.status = String::from(e);
                    }
                }
                return true;
            }
            if mx >= rx && mx < rx + rw && my >= ry && my < ry + rh {
                self.status = String::from(i18n::tr("Refreshed", "已刷新"));
                return true;
            }
        }

        // HomeKit Scenes Bar (Morning, Focus, Night, Away)
        let scenes_y = oy + HOME_HDR_H + 3;
        if my >= scenes_y && my < scenes_y + 20 && cw >= 120 {
            let gap = 6usize;
            let sw = (cw.saturating_sub(20 + gap * 3) / 4).max(24);
            for (i, &scene) in HomeScene::ALL.iter().enumerate() {
                let sx = ox + 10 + i * (sw + gap);
                if mx >= sx && mx < sx + sw {
                    self.apply_scene(scene);
                    return true;
                }
            }
        }

        // Room Filter Tabs (All | Living | Office | Lab)
        let rooms_y = oy + HOME_HDR_H + HOME_SCENES_H + HOME_TILES_H + 5;
        if my >= rooms_y && my < rooms_y + 20 && cw >= 120 {
            let gap = 6usize;
            let rw_tab = (cw.saturating_sub(20 + gap * 3) / 4).clamp(36, 86);
            for (i, &room) in HomeRoom::ALL.iter().enumerate() {
                let rtx = ox + 10 + i * (rw_tab + gap);
                if mx >= rtx && mx < rtx + rw_tab {
                    self.room_filter = room;
                    self.scroll = 0;
                    self.status = format!("Room: {}", room.label());
                    return true;
                }
            }
        }

        // Bottom Automations Footer Strip
        let auto_y = oy + ch.saturating_sub(HOME_AUTO_H);
        if my >= auto_y && my < oy + ch && cw >= 180 {
            let mid = ox + cw / 2;
            if mx >= ox + 8 && mx < mid.saturating_sub(4) {
                self.auto_good_night = !self.auto_good_night;
                self.status = format!(
                    "Auto 22:00 Good Night: {}",
                    if self.auto_good_night { "ON" } else { "OFF" }
                );
                return true;
            }
            if mx >= mid + 4 && mx < ox + cw.saturating_sub(8) {
                self.auto_temp_ac = !self.auto_temp_ac;
                if self.auto_temp_ac && self.ambient_temp_c >= 28 {
                    self.local_power[1] = Some(true);
                }
                self.status = format!(
                    "Auto Temp>=28C->AC: {}",
                    if self.auto_temp_ac { "ON" } else { "OFF" }
                );
                return true;
            }
        }

        if ew < 120 || eh < 48 {
            return false;
        }

        let devices = self.filtered_devices();
        if mx >= ex + ew.saturating_sub(11) && mx < ex + ew && my >= ey && my < ey + eh {
            if let Some(ns) = scrollbar_click_to_offset(my, ey, eh, max_rows, devices.len()) {
                self.scroll = ns;
                return true;
            }
        }

        let card_w = ew.saturating_sub(12);
        let card_h = row_h.saturating_sub(6);
        let skip = self.scroll.min(devices.len().saturating_sub(1));
        for (slot, dev) in devices.iter().skip(skip).take(max_rows).enumerate() {
            let cy = ey + slot * row_h;
            if my < cy || my >= cy + card_h {
                continue;
            }
            let toggle_x = ex + card_w.saturating_sub(48);
            let toggle_y = cy + 12;
            if mx >= toggle_x.saturating_sub(4)
                && mx < toggle_x + 42
                && my >= toggle_y.saturating_sub(4)
                && my < toggle_y + 24
            {
                let next_on = !self.effective_power(dev);
                self.active_scene = None;
                if let Some(dslot) = Self::device_slot(dev.id) {
                    self.local_power[dslot] = Some(next_on);
                }
                if net::is_up() {
                    match iot::toggle(dev.id) {
                        Ok(reply) => {
                            self.status = format!("{}: {}", dev.id, reply);
                        }
                        Err(e) => {
                            self.status = format!("{}: {} ({})", dev.id, if next_on { "ON" } else { "OFF" }, e);
                        }
                    }
                } else {
                    self.status = format!("{}: {}", dev.id, if next_on { "ON" } else { "OFF" });
                }
                return true;
            }
            if dev.kind == DeviceKind::UartMcu && card_w >= 210 {
                let temp_x = toggle_x.saturating_sub(56);
                if mx >= temp_x && mx < temp_x + 48 && my >= toggle_y.saturating_sub(2) && my < toggle_y + 22 {
                    match iot::mcu_send("temp") {
                        Ok(reply) => {
                            if let Some(t) = Self::parse_temp_from_reply(&reply) {
                                self.ambient_temp_c = t;
                                if self.auto_temp_ac && t >= 28 {
                                    self.local_power[1] = Some(true);
                                }
                            }
                            self.status = format!("mcu: {}", reply);
                        }
                        Err(e) => {
                            self.status = String::from(e);
                        }
                    }
                    return true;
                }
            }
            // Per-device Lamp Brightness Slider (0-100%)
            if dev.id == "lamp" && my >= cy + 44 && my < cy + card_h && card_w >= 180 {
                let slider_x = ex + 106;
                let slider_w = card_w.saturating_sub(156).max(48);
                if mx >= slider_x && mx < slider_x + slider_w {
                    let rel = mx.saturating_sub(slider_x).min(slider_w);
                    let pct = ((rel * 100) / slider_w).min(100) as u8;
                    self.lamp_brightness = pct;
                    self.local_power[0] = Some(pct > 0);
                    self.active_scene = None;
                    self.status = format!("Lamp brightness: {}%", pct);
                    return true;
                }
            }
            // Per-device AC Target Temperature Stepper (16-30C)
            if dev.id == "ac" && my >= cy + 42 && my < cy + card_h && card_w >= 180 {
                let minus_x = ex + 114;
                let plus_x = ex + 188;
                if mx >= minus_x && mx < minus_x + 22 {
                    self.ac_target_c = (self.ac_target_c - 1).clamp(16, 30);
                    self.local_power[1] = Some(true);
                    self.active_scene = None;
                    self.status = format!("AC target: {}C", self.ac_target_c);
                    return true;
                }
                if mx >= plus_x && mx < plus_x + 22 {
                    self.ac_target_c = (self.ac_target_c + 1).clamp(16, 30);
                    self.local_power[1] = Some(true);
                    self.active_scene = None;
                    self.status = format!("AC target: {}C", self.ac_target_c);
                    return true;
                }
            }
        }
        false
    }

    #[allow(dead_code)]
    pub fn render(&self, fb: &mut Framebuffer, win: &Window) {
        self.render_themed(fb, win, Theme::Dark.palette());
    }

    pub fn render_themed(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let (ox, oy, cw, ch, ex, ey, ew, eh, row_h, max_rows) = Self::iot_layout(win);
        if cw < 64 || ch < 64 {
            return;
        }
        let is_light = pal.win_bg.r > 180;
        let canvas_bg = if is_light {
            Color::rgb(242, 244, 249)
        } else {
            pal.win_bg
        };

        fb.fill_rect(ox, oy, cw, ch, canvas_bg);
        fb.fill_rect(ox, oy, cw, HOME_HDR_H, pal.title_inactive);
        fb.draw_hline(ox, oy + HOME_HDR_H, cw, pal.win_border);

        // Left: Apple HomeKit network status pill
        let net_up = net::is_up();
        let ip_label = if net_up {
            let cfg = net::config();
            format!("{}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3])
        } else {
            String::from(i18n::tr("Offline", "局域网离线"))
        };
        let pill_w = 118usize.min(cw.saturating_sub(16));
        fb.fill_rounded_rect_alpha(
            ox + 8,
            oy + 6,
            pill_w,
            20,
            10,
            color::WHITE,
            if is_light { 215 } else { 22 },
        );
        fb.draw_rounded_rect_outline_alpha(
            ox + 8,
            oy + 6,
            pill_w,
            20,
            10,
            if is_light { pal.win_border } else { color::WHITE },
            if is_light { 160 } else { 36 },
        );
        fb.draw_circle_aa(
            (ox + 18) as isize * 2,
            (oy + 16) as isize * 2,
            7,
            if net_up { Color::rgb(52, 199, 89) } else { color::TERM_AMBER },
        );
        ttf::draw_str(fb, ox + 26, oy + 10, &ip_label, 11, pal.text_primary, pill_w.saturating_sub(22));

        let ((dx, dy, dw, dh), (rx, ry, rw, rh)) = Self::header_btn_rects(ox, oy, cw);
        if cw >= 260 && rw >= 36 {
            let dhcp_bg = if self.hover_btn == Some(0) { pal.accent.lighten(22) } else { pal.accent };
            let ref_bg = if self.hover_btn == Some(1) {
                pal.surface_alt.lighten(if is_light { 8 } else { 22 })
            } else {
                pal.surface_alt
            };
            draw_pill_button(fb, dx, dy, dw, dh, "DHCP", dhcp_bg);
            draw_pill_button(fb, rx, ry, rw, rh, i18n::tr("Refresh", "刷新"), ref_bg);
        }

        let st_left = rx + rw + 10;
        let st_avail = (ox + cw).saturating_sub(st_left + 10);
        if st_avail >= 48 {
            let st_w = ttf::text_width_px(&self.status, 11).min(st_avail);
            ttf::draw_str(fb, ox + cw - st_w - 10, oy + 10, &self.status, 11, pal.accent_bright, st_w);
        }

        // HomeKit Scenes Bar: Morning | Focus | Night | Away
        let scenes_y = oy + HOME_HDR_H + 3;
        if cw >= 120 {
            let gap = 6usize;
            let sw = (cw.saturating_sub(20 + gap * 3) / 4).max(24);
            for (i, &scene) in HomeScene::ALL.iter().enumerate() {
                let sx = ox + 10 + i * (sw + gap);
                let active = self.active_scene == Some(scene);
                let bg = if active { scene.accent() } else { pal.surface_alt };
                let lbl = if i18n::is_zh() { scene.label_zh() } else { scene.label() };
                draw_pill_button(fb, sx, scenes_y, sw, 20, lbl, bg);
            }
        }

        // 4 Live Sensor Summary Tiles (Climate, Active, Power, Network)
        let all_devs = iot::list();
        let (active_n, total_n, est_watts) = self.active_device_counts(&all_devs);
        let tiles_y = oy + HOME_HDR_H + HOME_SCENES_H + 3;
        if cw >= 160 {
            let gap = 6usize;
            let tw_tile = (cw.saturating_sub(20 + gap * 3) / 4).max(32);
            let tile_data: [(&str, String, Color); 4] = [
                (
                    i18n::tr("Climate", "室温"),
                    format!("{}°C", self.ambient_temp_c),
                    Color::rgb(245, 158, 11),
                ),
                (
                    i18n::tr("Active", "运行"),
                    format!("{}/{}", active_n, total_n),
                    Color::rgb(52, 199, 89),
                ),
                (
                    i18n::tr("Power", "功耗"),
                    format!("~{}W", est_watts),
                    Color::rgb(139, 92, 246),
                ),
                (
                    i18n::tr("Network", "网络"),
                    ip_label.clone(),
                    if net_up { pal.accent_bright } else { color::TERM_AMBER },
                ),
            ];
            for (i, (k, v, col)) in tile_data.iter().enumerate() {
                let tx = ox + 10 + i * (tw_tile + gap);
                fb.fill_rounded_rect_alpha(
                    tx,
                    tiles_y,
                    tw_tile,
                    38,
                    9,
                    color::WHITE,
                    if is_light { 225 } else { 20 },
                );
                fb.draw_rounded_rect_outline_alpha(
                    tx,
                    tiles_y,
                    tw_tile,
                    38,
                    9,
                    if is_light { pal.win_border } else { color::WHITE },
                    if is_light { 145 } else { 30 },
                );
                ttf::draw_str(fb, tx + 8, tiles_y + 4, k, 10, pal.text_muted, tw_tile.saturating_sub(14));
                ttf::draw_str(fb, tx + 8, tiles_y + 18, v, 12, *col, tw_tile.saturating_sub(14));
            }
        }

        // Room Filter Tabs: All | Living | Office | Lab
        let rooms_y = oy + HOME_HDR_H + HOME_SCENES_H + HOME_TILES_H + 5;
        if cw >= 120 {
            let gap = 6usize;
            let rw_tab = (cw.saturating_sub(20 + gap * 3) / 4).clamp(36, 86);
            for (i, &room) in HomeRoom::ALL.iter().enumerate() {
                let rtx = ox + 10 + i * (rw_tab + gap);
                let active = self.room_filter == room;
                let bg = if active { pal.accent } else { pal.surface_alt };
                let lbl = if i18n::is_zh() { room.label_zh() } else { room.label() };
                fb.fill_rounded_rect(rtx, rooms_y, rw_tab, 18, 9, bg);
                if !active {
                    fb.draw_rounded_rect_outline(rtx, rooms_y, rw_tab, 18, 9, pal.win_border);
                }
                let tw = ttf::text_width_px(lbl, 11).min(rw_tab.saturating_sub(8));
                ttf::draw_str(
                    fb,
                    rtx + rw_tab.saturating_sub(tw) / 2,
                    rooms_y + 3,
                    lbl,
                    11,
                    if active { color::WHITE } else { pal.text_primary },
                    rw_tab.saturating_sub(6),
                );
            }
        }

        // Device Cards List
        if ew >= 48 && eh >= 44 {
            let devices = self.filtered_devices();
            let card_w = ew.saturating_sub(12);
            let card_h = row_h.saturating_sub(6);
            let skip = self.scroll.min(devices.len().saturating_sub(1));

            for (slot, dev) in devices.iter().skip(skip).take(max_rows).enumerate() {
                let cy = ey + slot * row_h;
                let is_on = self.effective_power(dev);
                let hovered = self.hover_card == Some(slot);
                let card_alpha = if is_light {
                    if hovered { 255 } else { 232 }
                } else if is_on {
                    if hovered { 42 } else { 30 }
                } else if hovered {
                    32
                } else {
                    18
                };
                let rim_col = if hovered {
                    pal.accent_bright
                } else if is_on {
                    Color::rgb(52, 199, 89)
                } else if is_light {
                    pal.win_border
                } else {
                    color::WHITE
                };
                let rim_alpha = if hovered {
                    165
                } else if is_on {
                    if is_light { 135 } else { 96 }
                } else if is_light {
                    150
                } else {
                    28
                };

                fb.fill_rounded_rect_alpha(ex, cy, card_w, card_h, 12, color::WHITE, card_alpha);
                fb.draw_rounded_rect_outline_alpha(ex, cy, card_w, card_h, 12, rim_col, rim_alpha);

                let badge_sz = 30usize;
                let bx = ex + 10;
                let by = cy + 9;
                let (badge_col, badge_alpha, inner_col) = if is_on {
                    match dev.kind {
                        DeviceKind::UartMcu => (Color::rgb(245, 158, 11), 220, color::WHITE),
                        DeviceKind::WifiMqtt => (Color::rgb(14, 165, 233), 220, color::WHITE),
                        DeviceKind::WifiUdp => (Color::rgb(139, 92, 246), 220, color::WHITE),
                        DeviceKind::WifiHttp => (Color::rgb(52, 199, 89), 220, color::WHITE),
                    }
                } else if is_light {
                    (Color::rgb(218, 224, 236), 220, Color::rgb(112, 118, 134))
                } else {
                    (color::WHITE, 26, Color::rgb(156, 166, 188))
                };
                fb.fill_rounded_rect_alpha(bx, by, badge_sz, badge_sz, 15, badge_col, badge_alpha);
                let bcx2 = (bx + badge_sz / 2) as isize * 2;
                let bcy2 = (by + badge_sz / 2) as isize * 2;
                fb.draw_ring_aa(bcx2, bcy2, 13, 9, inner_col, 230);
                if is_on {
                    fb.draw_circle_aa(bcx2, bcy2, 5, inner_col);
                }

                let toggle_x = ex + card_w.saturating_sub(48);
                let toggle_y = cy + 12;
                let has_temp = dev.kind == DeviceKind::UartMcu && card_w >= 210;
                if card_w >= 130 {
                    let tog_hov = self.hover_toggle == Some(slot);
                    fb.draw_apple_toggle(toggle_x, toggle_y, is_on, tog_hov, !is_light);
                    if has_temp {
                        let temp_x = toggle_x.saturating_sub(56);
                        let temp_bg = if self.hover_temp == Some(slot) {
                            pal.surface_alt.lighten(if is_light { 8 } else { 22 })
                        } else {
                            pal.surface_alt
                        };
                        draw_pill_button(fb, temp_x, toggle_y, 48, 20, i18n::tr("Temp", "温度"), temp_bg);
                    }
                }

                let text_x = bx + badge_sz + 10;
                let right_reserve = if has_temp { 116 } else { 60 };
                let text_w = (ex + card_w).saturating_sub(text_x + right_reserve);
                let room_lbl = Self::device_room(dev.id).label();
                let state_word = if is_on {
                    i18n::tr("On", "已开启")
                } else {
                    i18n::tr("Off", "已关闭")
                };
                let title_line = format!("{} [{}] · {}", dev.name, room_lbl, state_word);
                ttf::draw_str(fb, text_x, cy + 7, &title_line, 12, pal.text_primary, text_w);

                let endpoint = match dev.kind {
                    DeviceKind::WifiHttp => format!("HTTP {}.{}.{}.{}:{}", dev.ip[0], dev.ip[1], dev.ip[2], dev.ip[3], dev.port),
                    DeviceKind::WifiMqtt => format!("MQTT {}.{}.{}.{}:{}", dev.ip[0], dev.ip[1], dev.ip[2], dev.ip[3], dev.port),
                    DeviceKind::WifiUdp => format!("UDP {}.{}.{}.{}:{}", dev.ip[0], dev.ip[1], dev.ip[2], dev.ip[3], dev.port),
                    DeviceKind::UartMcu => format!("UART COM2 {:#x} {}", dev.port, dev.target),
                };
                let sub_col = if is_on {
                    if is_light { Color::rgb(28, 134, 62) } else { Color::rgb(110, 231, 183) }
                } else {
                    pal.text_muted
                };
                ttf::draw_str(fb, text_x, cy + 23, &endpoint, 10, sub_col, text_w);

                // Per-device level controls (Lamp Brightness Slider / AC Temp Stepper)
                if dev.id == "lamp" && card_w >= 180 {
                    ttf::draw_str(fb, text_x, cy + 44, i18n::tr("Bright", "亮度"), 11, pal.text_muted, 50);
                    let slider_x = ex + 106;
                    let slider_w = card_w.saturating_sub(156).max(48);
                    fb.draw_apple_slider(
                        slider_x,
                        cy + 46,
                        slider_w,
                        self.lamp_brightness,
                        Color::rgb(250, 198, 24),
                        hovered,
                        !is_light,
                    );
                    let pct_s = format!("{}%", self.lamp_brightness);
                    fb.draw_str_clipped(slider_x + slider_w + 6, cy + 47, 36, &pct_s, pal.text_primary, None);
                } else if dev.id == "ac" && card_w >= 180 {
                    ttf::draw_str(fb, text_x, cy + 44, i18n::tr("Target", "温度"), 11, pal.text_muted, 54);
                    let minus_x = ex + 114;
                    let plus_x = ex + 188;
                    draw_pill_button(fb, minus_x, cy + 42, 22, 18, "-", pal.surface_alt);
                    let t_s = format!("{}°C", self.ac_target_c);
                    ttf::draw_str(fb, minus_x + 28, cy + 44, &t_s, 12, pal.accent_bright, 42);
                    draw_pill_button(fb, plus_x, cy + 42, 22, 18, "+", pal.surface_alt);
                } else if !dev.last_reply.is_empty() {
                    let rline = format!("Reply: {}", dev.last_reply);
                    ttf::draw_str(fb, text_x, cy + 44, &rline, 10, pal.text_muted, card_w.saturating_sub(64));
                }
            }

            fb.draw_apple_scrollbar(
                ex + ew.saturating_sub(9),
                ey + 2,
                eh.saturating_sub(4),
                skip,
                max_rows,
                devices.len(),
                self.hover_scrollbar,
                !is_light,
            );
        }

        // Compact Toggleable Automations Footer Strip
        let auto_y = oy + ch.saturating_sub(HOME_AUTO_H);
        fb.fill_rect(ox, auto_y, cw, HOME_AUTO_H, pal.title_inactive);
        fb.draw_hline(ox, auto_y, cw, pal.win_border);
        if cw >= 180 {
            let half = (cw.saturating_sub(24)) / 2;
            let a1_x = ox + 8;
            let a2_x = a1_x + half + 8;
            let draw_auto_pill = |fb: &mut Framebuffer, x: usize, w: usize, on: bool, txt: &str| {
                fb.fill_rounded_rect(x, auto_y + 4, w, 18, 9, if on { Color::rgb(30, 128, 84) } else { pal.surface_alt });
                fb.draw_circle_aa(
                    (x + 9) as isize * 2,
                    (auto_y + 13) as isize * 2,
                    5,
                    if on { Color::rgb(134, 239, 172) } else { pal.text_muted },
                );
                ttf::draw_str(
                    fb,
                    x + 17,
                    auto_y + 7,
                    txt,
                    10,
                    if on { color::WHITE } else { pal.text_muted },
                    w.saturating_sub(22),
                );
            };
            draw_auto_pill(fb, a1_x, half, self.auto_good_night, "22:00 Good Night");
            draw_auto_pill(fb, a2_x, half, self.auto_temp_ac, "Temp >= 28C -> AC ON");
        }
    }
}

const CALC_SCALE: i128 = 1_000_000_000;
const CALC_MAX_INT: u128 = 999_999_999_999_999;
const CALC_MAX_ABS: u128 = CALC_MAX_INT * (CALC_SCALE as u128);
const CALC_HIST_CAP: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalcMode {
    Basic,
    Sci,
    Prog,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CalcOp {
    Add,
    Sub,
    Mul,
    Div,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl CalcOp {
    fn sym(self) -> &'static str {
        match self {
            CalcOp::Add => "+",
            CalcOp::Sub => "-",
            CalcOp::Mul => "x",
            CalcOp::Div => "/",
            CalcOp::BitAnd => "AND",
            CalcOp::BitOr => "OR",
            CalcOp::BitXor => "XOR",
            CalcOp::Shl => "<<",
            CalcOp::Shr => ">>",
        }
    }
}

fn fp_clamp_signed(mag: u128, neg: bool) -> Option<i128> {
    if mag > CALC_MAX_ABS {
        return None;
    }
    let v = mag as i128;
    Some(if neg && v != 0 { -v } else { v })
}

fn fp_mul(a: i128, b: i128) -> Option<i128> {
    if a == 0 || b == 0 {
        return Some(0);
    }
    let neg = (a < 0) ^ (b < 0);
    let ua = a.unsigned_abs();
    let ub = b.unsigned_abs();
    let s = CALC_SCALE as u128;
    let qa = ua / s;
    let ra = ua % s;
    let qb = ub / s;
    let rb = ub % s;

    let t1 = qa.checked_mul(qb)?.checked_mul(s)?;
    let t2 = qa.checked_mul(rb)?;
    let t3 = qb.checked_mul(ra)?;
    let t4 = (ra.checked_mul(rb)? + s / 2) / s;
    let mag = t1.checked_add(t2)?.checked_add(t3)?.checked_add(t4)?;
    fp_clamp_signed(mag, neg)
}

fn fp_div(a: i128, b: i128) -> Option<i128> {
    if b == 0 {
        return None;
    }
    if a == 0 {
        return Some(0);
    }
    let neg = (a < 0) ^ (b < 0);
    let ua = a.unsigned_abs();
    let ub = b.unsigned_abs();
    let s = CALC_SCALE as u128;

    let q = ua / ub;
    let mut r = ua % ub;
    let mut frac: u128 = 0;
    for _ in 0..3 {
        r = r.checked_mul(1000)?;
        let d = r / ub;
        r %= ub;
        frac = frac * 1000 + d;
    }
    if r.saturating_mul(2) >= ub {
        frac += 1;
    }
    let mag = q.checked_mul(s)?.checked_add(frac)?;
    fp_clamp_signed(mag, neg)
}

fn fp_sqrt(a: i128) -> Option<i128> {
    if a < 0 {
        return None;
    }
    if a == 0 {
        return Some(0);
    }
    let n = (a as u128).checked_mul(CALC_SCALE as u128)?;
    let bits = 128 - n.leading_zeros();
    let mut x = 1u128 << ((bits + 1) / 2);
    loop {
        let nx = (x + n / x) >> 1;
        if nx >= x {
            break;
        }
        x = nx;
    }
    if n.saturating_sub(x.saturating_mul(x)) > x {
        x += 1;
    }
    fp_clamp_signed(x, false)
}

fn format_fp(val: i128, neg_zero: bool, force_dot: bool, min_frac: u32, grouped: bool) -> String {
    let neg = val < 0 || (neg_zero && val == 0);
    let ua = val.unsigned_abs();
    let s = CALC_SCALE as u128;
    let int_part = ua / s;
    let frac_part = ua % s;

    let raw_int = format!("{}", int_part);
    let mut out = String::new();
    if neg {
        out.push('-');
    }
    if grouped && raw_int.len() > 3 {
        let len = raw_int.len();
        for (i, ch) in raw_int.chars().enumerate() {
            if i > 0 && (len - i) % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
    } else {
        out.push_str(&raw_int);
    }

    let frac_full = format!("{:09}", frac_part);
    let mut keep = frac_full.len();
    let min_keep = (min_frac as usize).min(9);
    while keep > min_keep && frac_full.as_bytes()[keep - 1] == b'0' {
        keep -= 1;
    }
    if keep > 0 || force_dot {
        out.push('.');
        out.push_str(&frac_full[..keep]);
    }
    out
}

fn parse_fp(raw: &str) -> Option<i128> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        let v = u64::from_str_radix(hex.trim(), 16).ok()? as i64;
        return Some((v as i128).saturating_mul(CALC_SCALE));
    }
    let mut neg = false;
    let mut rest = t;
    if let Some(r) = rest.strip_prefix('-') {
        neg = true;
        rest = r;
    } else if let Some(r) = rest.strip_prefix('+') {
        rest = r;
    }
    let mut int_part: u128 = 0;
    let mut frac_part: u128 = 0;
    let mut frac_weight: u128 = (CALC_SCALE as u128) / 10;
    let mut seen_dot = false;
    let mut seen_digit = false;
    for ch in rest.chars() {
        if ch == ',' || ch == '_' || ch == ' ' {
            continue;
        }
        if ch == '.' {
            if seen_dot {
                return None;
            }
            seen_dot = true;
            continue;
        }
        if let Some(d) = ch.to_digit(10) {
            seen_digit = true;
            if !seen_dot {
                int_part = int_part.checked_mul(10)?.checked_add(d as u128)?;
                if int_part > CALC_MAX_INT {
                    return None;
                }
            } else if frac_weight > 0 {
                frac_part += (d as u128) * frac_weight;
                frac_weight /= 10;
            }
        } else {
            return None;
        }
    }
    if !seen_digit {
        return None;
    }
    let mag = int_part.checked_mul(CALC_SCALE as u128)?.checked_add(frac_part)?;
    fp_clamp_signed(mag, neg)
}

/// Pure-integer fixed-point Apple Calculator Pro (`i128` 9-decimal fixed point, Sci/Prog modes, History tape).
pub struct CalculatorApp {
    acc: i128,
    cur: i128,
    memory: i128,
    pending_op: Option<CalcOp>,
    last_op: Option<CalcOp>,
    last_rhs: i128,
    fresh_input: bool,
    entry_has_dot: bool,
    entry_frac_digits: u32,
    entry_neg: bool,
    error: bool,
    mode: CalcMode,
    show_hist: bool,
    expr_ribbon: String,
    history: Vec<(String, String, i128)>,
    hovered_cell: Option<(usize, usize)>,
    hovered_extra: Option<(usize, usize)>,
    hovered_mode_btn: Option<u8>,
    last_pressed_cell: Option<(usize, usize)>,
    last_pressed_extra: Option<(usize, usize)>,
    last_pressed_tick: u64,
}

const CALC_KEYS: [[&str; 4]; 5] = [
    ["C", "+/-", "%", "/"],
    ["7", "8", "9", "*"],
    ["4", "5", "6", "-"],
    ["1", "2", "3", "+"],
    ["0", ".", "BS", "="],
];

const CALC_SCI_KEYS: [[&str; 5]; 2] = [
    ["x2", "x3", "sqrt", "1/x", "|x|"],
    ["n!", "MC", "MR", "M+", "M-"],
];

const CALC_PROG_KEYS: [&str; 6] = ["AND", "OR", "XOR", "NOT", "<<", ">>"];

struct CalcLayout {
    ox: usize,
    oy: usize,
    cw: usize,
    ch: usize,
    mode_y: usize,
    disp_y: usize,
    disp_h: usize,
    prog_y: usize,
    prog_h: usize,
    extra_y: usize,
    extra_h: usize,
    gx0: usize,
    gy0: usize,
    gw: usize,
    cell_w: usize,
    cell_h: usize,
    hist_rect: Option<(usize, usize, usize, usize)>,
}

impl CalculatorApp {
    pub fn new() -> Self {
        Self {
            acc: 0,
            cur: 0,
            memory: 0,
            pending_op: None,
            last_op: None,
            last_rhs: 0,
            fresh_input: true,
            entry_has_dot: false,
            entry_frac_digits: 0,
            entry_neg: false,
            error: false,
            mode: CalcMode::Basic,
            show_hist: false,
            expr_ribbon: String::new(),
            history: Vec::new(),
            hovered_cell: None,
            hovered_extra: None,
            hovered_mode_btn: None,
            last_pressed_cell: None,
            last_pressed_extra: None,
            last_pressed_tick: 0,
        }
    }

    fn record_press_for_token(&mut self, tok: &str) {
        self.last_pressed_extra = None;
        for (r, row) in CALC_KEYS.iter().enumerate() {
            for (c, &k) in row.iter().enumerate() {
                if k == tok {
                    self.last_pressed_cell = Some((r, c));
                    self.last_pressed_tick = pit::ticks();
                    return;
                }
            }
        }
    }

    fn compute_layout(&self, win: &Window) -> Option<CalcLayout> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 120 || ch < 160 {
            return None;
        }
        let pad = 8usize;
        let mode_y = oy + 5;
        let mode_h = 20usize;
        let disp_y = mode_y + mode_h + 5;

        let hist_side = self.show_hist && cw >= 360;
        let hist_w = if hist_side { 132usize } else { 0usize };
        let main_w = cw.saturating_sub(pad * 2 + if hist_side { hist_w + 6 } else { 0 });

        let disp_h = if ch >= 280 {
            54usize
        } else if ch >= 220 {
            46usize
        } else {
            38usize
        };

        let prog_y = disp_y + disp_h + 4;
        let prog_h = if self.mode == CalcMode::Prog {
            if ch >= 270 { 44usize } else { 32usize }
        } else {
            0usize
        };
        let extra_y = prog_y + if prog_h > 0 { prog_h + 4 } else { 0 };
        let extra_h = match self.mode {
            CalcMode::Basic => 0usize,
            CalcMode::Sci => if ch >= 270 { 46usize } else { 38usize },
            CalcMode::Prog => if ch >= 270 { 24usize } else { 20usize },
        };

        let gx0 = ox + pad;
        let gy0 = extra_y + if extra_h > 0 { extra_h + 4 } else { 0 };
        let gh = (oy + ch).saturating_sub(gy0 + 6);
        let cell_w = main_w / 4;
        let cell_h = gh / 5;
        if cell_w < 12 || cell_h < 12 {
            return None;
        }
        let hist_rect = if self.show_hist {
            if hist_side {
                Some((gx0 + main_w + 6, disp_y, hist_w, (oy + ch).saturating_sub(disp_y + 6)))
            } else {
                Some((gx0, gy0, main_w, gh))
            }
        } else {
            None
        };
        Some(CalcLayout {
            ox,
            oy,
            cw,
            ch,
            mode_y,
            disp_y,
            disp_h,
            prog_y,
            prog_h,
            extra_y,
            extra_h,
            gx0,
            gy0,
            gw: main_w,
            cell_w,
            cell_h,
            hist_rect,
        })
    }

    fn display_string(&self) -> String {
        if self.error {
            String::from("Error")
        } else if !self.fresh_input {
            format_fp(self.cur, self.entry_neg, self.entry_has_dot, self.entry_frac_digits, true)
        } else {
            format_fp(self.cur, false, false, 0, true)
        }
    }

    fn prog_hex_string(&self) -> String {
        let v = (self.cur / CALC_SCALE) as i64;
        format!("0x{:X}", v as u64)
    }

    fn prog_bin_string(val: i64) -> String {
        let u = val as u64;
        if u == 0 {
            return String::from("0");
        }
        let mut s = format!("{:b}", u);
        if s.len() > 24 {
            let cut = s.len() - 24;
            s = format!("..{}", &s[cut..]);
        }
        s
    }

    fn record_history(&mut self, expr: String, res_val: i128) {
        let res_str = format_fp(res_val, false, false, 0, true);
        if self.history.len() >= CALC_HIST_CAP {
            self.history.remove(0);
        }
        self.history.push((expr, res_str, res_val));
    }

    fn reset_entry(&mut self) {
        self.cur = 0;
        self.fresh_input = true;
        self.entry_has_dot = false;
        self.entry_frac_digits = 0;
        self.entry_neg = false;
    }

    fn clear_all(&mut self) {
        self.acc = 0;
        self.reset_entry();
        self.pending_op = None;
        self.last_op = None;
        self.last_rhs = 0;
        self.expr_ribbon.clear();
        self.error = false;
    }

    fn is_ac_state(&self) -> bool {
        self.error || (self.cur == 0 && self.fresh_input && !self.entry_has_dot)
    }

    fn eval_binary(op: CalcOp, lhs: i128, rhs: i128) -> Option<i128> {
        match op {
            CalcOp::Add => {
                let v = lhs.checked_add(rhs)?;
                fp_clamp_signed(v.unsigned_abs(), v < 0)
            }
            CalcOp::Sub => {
                let v = lhs.checked_sub(rhs)?;
                fp_clamp_signed(v.unsigned_abs(), v < 0)
            }
            CalcOp::Mul => fp_mul(lhs, rhs),
            CalcOp::Div => fp_div(lhs, rhs),
            CalcOp::BitAnd => {
                let a = (lhs / CALC_SCALE) as i64;
                let b = (rhs / CALC_SCALE) as i64;
                Some(((a & b) as i128).saturating_mul(CALC_SCALE))
            }
            CalcOp::BitOr => {
                let a = (lhs / CALC_SCALE) as i64;
                let b = (rhs / CALC_SCALE) as i64;
                Some(((a | b) as i128).saturating_mul(CALC_SCALE))
            }
            CalcOp::BitXor => {
                let a = (lhs / CALC_SCALE) as i64;
                let b = (rhs / CALC_SCALE) as i64;
                Some(((a ^ b) as i128).saturating_mul(CALC_SCALE))
            }
            CalcOp::Shl => {
                let a = (lhs / CALC_SCALE) as i64;
                let b = ((rhs / CALC_SCALE) as i64).clamp(0, 63) as u32;
                Some((a.wrapping_shl(b) as i128).saturating_mul(CALC_SCALE))
            }
            CalcOp::Shr => {
                let a = (lhs / CALC_SCALE) as i64;
                let b = ((rhs / CALC_SCALE) as i64).clamp(0, 63) as u32;
                Some((a.wrapping_shr(b) as i128).saturating_mul(CALC_SCALE))
            }
        }
    }

    fn apply_pending_op(&mut self, record_eq: bool) {
        let Some(op) = self.pending_op else {
            self.acc = self.cur;
            return;
        };
        let lhs = self.acc;
        let rhs = self.cur;
        match Self::eval_binary(op, lhs, rhs) {
            Some(v) => {
                let expr = format!(
                    "{} {} {} =",
                    format_fp(lhs, false, false, 0, true),
                    op.sym(),
                    format_fp(rhs, false, false, 0, true)
                );
                self.acc = v;
                self.cur = v;
                self.error = false;
                if record_eq {
                    self.expr_ribbon = expr.clone();
                    self.record_history(expr, v);
                } else {
                    self.expr_ribbon = format!("{} {}", format_fp(v, false, false, 0, true), op.sym());
                }
            }
            None => {
                self.error = true;
                self.pending_op = None;
                self.expr_ribbon.clear();
            }
        }
    }

    fn press_sci_or_prog(&mut self, tok: &str) -> bool {
        if self.error && tok != "MC" {
            return false;
        }
        match tok {
            "MC" => {
                self.memory = 0;
                true
            }
            "MR" => {
                self.cur = self.memory;
                self.fresh_input = true;
                self.entry_has_dot = false;
                self.entry_frac_digits = 0;
                self.entry_neg = false;
                self.error = false;
                true
            }
            "M+" => {
                if let Some(m) = self.memory.checked_add(self.cur) {
                    if m.unsigned_abs() <= CALC_MAX_ABS {
                        self.memory = m;
                    }
                }
                self.fresh_input = true;
                true
            }
            "M-" => {
                if let Some(m) = self.memory.checked_sub(self.cur) {
                    if m.unsigned_abs() <= CALC_MAX_ABS {
                        self.memory = m;
                    }
                }
                self.fresh_input = true;
                true
            }
            "x2" | "x3" | "sqrt" | "1/x" | "|x|" | "n!" | "NOT" => {
                let input = self.cur;
                let in_str = format_fp(input, false, false, 0, true);
                let (res, expr) = match tok {
                    "x2" => (fp_mul(input, input), format!("sqr({}) =", in_str)),
                    "x3" => (
                        fp_mul(input, input).and_then(|sq| fp_mul(sq, input)),
                        format!("cube({}) =", in_str),
                    ),
                    "sqrt" => (fp_sqrt(input), format!("sqrt({}) =", in_str)),
                    "1/x" => (fp_div(CALC_SCALE, input), format!("1/({}) =", in_str)),
                    "|x|" => (input.checked_abs(), format!("|{}| =", in_str)),
                    "n!" => {
                        if input < 0 || input % CALC_SCALE != 0 {
                            (None, format!("({})! =", in_str))
                        } else {
                            let n = input / CALC_SCALE;
                            if n > 20 {
                                (None, format!("{}! =", n))
                            } else {
                                let mut acc_f: u128 = 1;
                                for k in 2..=(n as u128) {
                                    acc_f = acc_f.saturating_mul(k);
                                }
                                let scaled = acc_f.checked_mul(CALC_SCALE as u128).and_then(|m| {
                                    if m <= i128::MAX as u128 {
                                        Some(m as i128)
                                    } else {
                                        None
                                    }
                                });
                                (scaled, format!("{}! =", n))
                            }
                        }
                    }
                    _ => {
                        let v = (input / CALC_SCALE) as i64;
                        let inv = (!v as i128).saturating_mul(CALC_SCALE);
                        (Some(inv), format!("NOT({}) =", v))
                    }
                };
                match res {
                    Some(v) => {
                        self.cur = v;
                        self.fresh_input = true;
                        self.entry_has_dot = false;
                        self.entry_frac_digits = 0;
                        self.entry_neg = false;
                        self.expr_ribbon = expr.clone();
                        self.record_history(expr, v);
                    }
                    None => {
                        self.error = true;
                        self.pending_op = None;
                    }
                }
                true
            }
            "AND" | "OR" | "XOR" | "<<" | ">>" => {
                let op = match tok {
                    "AND" => CalcOp::BitAnd,
                    "OR" => CalcOp::BitOr,
                    "XOR" => CalcOp::BitXor,
                    "<<" => CalcOp::Shl,
                    _ => CalcOp::Shr,
                };
                if !self.fresh_input && self.pending_op.is_some() {
                    self.apply_pending_op(false);
                } else {
                    self.acc = self.cur;
                }
                if !self.error {
                    self.pending_op = Some(op);
                    self.fresh_input = true;
                    self.entry_has_dot = false;
                    self.entry_frac_digits = 0;
                    self.entry_neg = false;
                    self.expr_ribbon = format!("{} {}", format_fp(self.acc, false, false, 0, true), op.sym());
                }
                true
            }
            _ => false,
        }
    }

    fn press_token(&mut self, tok: &str) -> bool {
        match tok {
            "C" => {
                if self.is_ac_state() || (self.pending_op.is_none() && self.acc == 0) {
                    self.clear_all();
                } else {
                    self.reset_entry();
                }
                true
            }
            "+/-" => {
                if !self.error {
                    if self.cur == 0 {
                        self.entry_neg = !self.entry_neg;
                    } else {
                        self.cur = self.cur.saturating_neg();
                        self.entry_neg = self.cur < 0;
                    }
                }
                true
            }
            "%" => {
                if self.error {
                    return false;
                }
                let hundred = 100 * CALC_SCALE;
                let pct = match self.pending_op {
                    Some(CalcOp::Add) | Some(CalcOp::Sub) => {
                        fp_div(self.cur, hundred).and_then(|r| fp_mul(self.acc, r))
                    }
                    _ => fp_div(self.cur, hundred),
                };
                match pct {
                    Some(v) => {
                        self.cur = v;
                        self.fresh_input = false;
                        self.entry_has_dot = false;
                        self.entry_frac_digits = 0;
                        self.entry_neg = v < 0;
                    }
                    None => {
                        self.error = true;
                        self.pending_op = None;
                    }
                }
                true
            }
            "." => {
                if self.error {
                    self.clear_all();
                }
                if self.fresh_input {
                    self.cur = 0;
                    self.fresh_input = false;
                    self.entry_has_dot = true;
                    self.entry_frac_digits = 0;
                    self.entry_neg = false;
                } else if !self.entry_has_dot {
                    self.entry_has_dot = true;
                    self.entry_frac_digits = 0;
                }
                true
            }
            "BS" => {
                if self.error || self.fresh_input {
                    return true;
                }
                let neg = self.cur < 0 || self.entry_neg;
                let ua = self.cur.unsigned_abs();
                let s = CALC_SCALE as u128;
                if self.entry_has_dot {
                    if self.entry_frac_digits == 0 {
                        self.entry_has_dot = false;
                    } else {
                        let pow = 10u128.pow(9 - self.entry_frac_digits);
                        let trimmed = (ua / (pow * 10)) * (pow * 10);
                        self.entry_frac_digits -= 1;
                        self.cur = if neg && trimmed != 0 { -(trimmed as i128) } else { trimmed as i128 };
                    }
                } else {
                    let int_part = (ua / s) / 10;
                    let mag = int_part * s;
                    self.cur = if neg && mag != 0 { -(mag as i128) } else { mag as i128 };
                    if mag == 0 {
                        self.entry_neg = false;
                    }
                }
                true
            }
            "+" | "-" | "*" | "/" => {
                if self.error {
                    return false;
                }
                let op = match tok {
                    "+" => CalcOp::Add,
                    "-" => CalcOp::Sub,
                    "*" => CalcOp::Mul,
                    _ => CalcOp::Div,
                };
                if !self.fresh_input && self.pending_op.is_some() {
                    self.apply_pending_op(false);
                } else {
                    self.acc = self.cur;
                }
                if !self.error {
                    self.pending_op = Some(op);
                    self.fresh_input = true;
                    self.entry_has_dot = false;
                    self.entry_frac_digits = 0;
                    self.entry_neg = false;
                    self.expr_ribbon = format!("{} {}", format_fp(self.acc, false, false, 0, true), op.sym());
                }
                true
            }
            "=" => {
                if self.error {
                    return true;
                }
                if let Some(op) = self.pending_op {
                    self.last_op = Some(op);
                    self.last_rhs = self.cur;
                    self.apply_pending_op(true);
                    self.pending_op = None;
                    self.fresh_input = true;
                    self.entry_has_dot = false;
                    self.entry_frac_digits = 0;
                    self.entry_neg = false;
                } else if let Some(op) = self.last_op {
                    self.acc = self.cur;
                    self.cur = self.last_rhs;
                    self.pending_op = Some(op);
                    self.apply_pending_op(true);
                    self.pending_op = None;
                    self.fresh_input = true;
                    self.entry_has_dot = false;
                    self.entry_frac_digits = 0;
                    self.entry_neg = false;
                }
                true
            }
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                if self.error {
                    self.clear_all();
                }
                let digit = (d.as_bytes()[0] - b'0') as u128;
                let s = CALC_SCALE as u128;
                if self.fresh_input {
                    self.cur = (digit as i128) * CALC_SCALE;
                    self.fresh_input = false;
                    self.entry_has_dot = false;
                    self.entry_frac_digits = 0;
                    self.entry_neg = false;
                } else if self.entry_has_dot {
                    if self.entry_frac_digits < 9 {
                        self.entry_frac_digits += 1;
                        let weight = 10u128.pow(9 - self.entry_frac_digits);
                        let neg = self.cur < 0 || self.entry_neg;
                        let mag = self.cur.unsigned_abs().saturating_add(digit * weight);
                        if let Some(next) = fp_clamp_signed(mag, neg) {
                            self.cur = next;
                        }
                    }
                } else {
                    let neg = self.cur < 0 || self.entry_neg;
                    let int_part = self.cur.unsigned_abs() / s;
                    if let Some(ni) = int_part.checked_mul(10).and_then(|v| v.checked_add(digit)) {
                        if ni <= CALC_MAX_INT {
                            let mag = ni * s;
                            self.cur = if neg && mag != 0 { -(mag as i128) } else { mag as i128 };
                        }
                    }
                }
                true
            }
            _ => self.press_sci_or_prog(tok),
        }
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let mut next_cell = None;
        let mut next_extra = None;
        let mut next_mode = None;
        if let Some(lay) = self.compute_layout(win) {
            if my >= lay.mode_y && my < lay.mode_y + 20 {
                let hist_w = 42usize;
                let seg_total = lay.cw.saturating_sub(16 + hist_w + 4);
                let seg_w = (seg_total / 3).max(28);
                let x0 = lay.ox + 8;
                let hx = lay.ox + lay.cw.saturating_sub(8 + hist_w);
                if mx >= x0 && mx < x0 + seg_w {
                    next_mode = Some(0);
                } else if mx >= x0 + seg_w + 2 && mx < x0 + seg_w * 2 + 2 {
                    next_mode = Some(1);
                } else if mx >= x0 + (seg_w + 2) * 2 && mx < x0 + seg_w * 3 + 4 {
                    next_mode = Some(2);
                } else if mx >= hx && mx < hx + hist_w {
                    next_mode = Some(3);
                }
            } else {
                let in_hist = lay
                    .hist_rect
                    .map_or(false, |(hx, hy, hw, hh)| mx >= hx && mx < hx + hw && my >= hy && my < hy + hh);
                if !in_hist {
                    if lay.extra_h > 0
                        && my >= lay.extra_y
                        && my < lay.extra_y + lay.extra_h
                        && mx >= lay.gx0
                        && mx < lay.gx0 + lay.gw
                    {
                        match self.mode {
                            CalcMode::Sci => {
                                let row = if my >= lay.extra_y + lay.extra_h / 2 { 1 } else { 0 };
                                let col = ((mx - lay.gx0) * 5 / lay.gw.max(1)).min(4);
                                next_extra = Some((row, col));
                            }
                            CalcMode::Prog => {
                                let col = ((mx - lay.gx0) * 6 / lay.gw.max(1)).min(5);
                                next_extra = Some((0, col));
                            }
                            CalcMode::Basic => {}
                        }
                    } else if mx >= lay.gx0 && mx < lay.gx0 + lay.gw && my >= lay.gy0 {
                        let col = (mx - lay.gx0) / lay.cell_w;
                        let row = (my - lay.gy0) / lay.cell_h;
                        if col < 4 && row < 5 {
                            next_cell = Some((row, col));
                        }
                    }
                }
            }
        }
        let changed = next_cell != self.hovered_cell
            || next_extra != self.hovered_extra
            || next_mode != self.hovered_mode_btn;
        self.hovered_cell = next_cell;
        self.hovered_extra = next_extra;
        self.hovered_mode_btn = next_mode;
        changed
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hovered_cell.is_some()
            || self.hovered_extra.is_some()
            || self.hovered_mode_btn.is_some();
        self.hovered_cell = None;
        self.hovered_extra = None;
        self.hovered_mode_btn = None;
        changed
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        match ev {
            KeyEvent::Char(b) if b.is_ascii_digit() => {
                let s = [b];
                if let Ok(tok) = core::str::from_utf8(&s) {
                    self.record_press_for_token(tok);
                    return self.press_token(tok);
                }
                false
            }
            KeyEvent::Char(b'.') => {
                self.record_press_for_token(".");
                self.press_token(".")
            }
            KeyEvent::Char(b'+') => {
                self.record_press_for_token("+");
                self.press_token("+")
            }
            KeyEvent::Char(b'-') => {
                self.record_press_for_token("-");
                self.press_token("-")
            }
            KeyEvent::Char(b'*') => {
                self.record_press_for_token("*");
                self.press_token("*")
            }
            KeyEvent::Char(b'/') => {
                self.record_press_for_token("/");
                self.press_token("/")
            }
            KeyEvent::Char(b'%') => {
                self.record_press_for_token("%");
                self.press_token("%")
            }
            KeyEvent::Char(b'=') | KeyEvent::Enter => {
                self.record_press_for_token("=");
                self.press_token("=")
            }
            KeyEvent::Char(b'c') | KeyEvent::Char(b'C') | KeyEvent::Escape => {
                self.record_press_for_token("C");
                self.press_token("C")
            }
            KeyEvent::Backspace => {
                self.record_press_for_token("BS");
                self.press_token("BS")
            }
            KeyEvent::Ctrl(b'c') => {
                if !self.error {
                    let plain = format_fp(self.cur, false, false, 0, false);
                    clipboard::set(&plain);
                    return true;
                }
                false
            }
            KeyEvent::Ctrl(b'v') => {
                let clip = clipboard::get();
                if let Some(v) = parse_fp(&clip) {
                    self.cur = v;
                    self.error = false;
                    self.fresh_input = true;
                    self.entry_has_dot = false;
                    self.entry_frac_digits = 0;
                    self.entry_neg = false;
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        just_pressed: bool,
    ) -> bool {
        if !just_pressed {
            return false;
        }
        let Some(lay) = self.compute_layout(win) else {
            return false;
        };

        // Top Segmented Mode Bar: [Basic] [Sci] [Prog] + [Hist]
        if my >= lay.mode_y && my < lay.mode_y + 20 {
            let gap = 4usize;
            let hist_w = 42usize;
            let seg_total = lay.cw.saturating_sub(16 + hist_w + gap);
            let seg_w = (seg_total / 3).max(28);
            let x0 = lay.ox + 8;
            if mx >= x0 && mx < x0 + seg_w {
                self.mode = CalcMode::Basic;
                return true;
            }
            if mx >= x0 + seg_w + 2 && mx < x0 + seg_w * 2 + 2 {
                self.mode = CalcMode::Sci;
                return true;
            }
            if mx >= x0 + (seg_w + 2) * 2 && mx < x0 + seg_w * 3 + 4 {
                self.mode = CalcMode::Prog;
                return true;
            }
            let hx = lay.ox + lay.cw.saturating_sub(8 + hist_w);
            if mx >= hx && mx < hx + hist_w {
                self.show_hist = !self.show_hist;
                return true;
            }
        }

        // History Tape Drawer hit test
        if let Some((hx, hy, hw, hh)) = lay.hist_rect {
            if mx >= hx && mx < hx + hw && my >= hy && my < hy + hh {
                if my >= hy + 4 && my < hy + 20 && mx >= hx + hw.saturating_sub(44) {
                    self.history.clear();
                    return true;
                }
                if my >= hy + 24 {
                    let row = (my - (hy + 24)) / 26;
                    let idx = self.history.len().checked_sub(1 + row);
                    if let Some(i) = idx {
                        if let Some((_, _, val)) = self.history.get(i) {
                            self.cur = *val;
                            self.error = false;
                            self.fresh_input = true;
                            self.entry_has_dot = false;
                            self.entry_frac_digits = 0;
                            self.entry_neg = false;
                            if lay.cw < 360 {
                                self.show_hist = false;
                            }
                            return true;
                        }
                    }
                }
                return true;
            }
        }

        // Extra Scientific / Programmer key rows
        if lay.extra_h > 0 && my >= lay.extra_y && my < lay.extra_y + lay.extra_h && mx >= lay.gx0 && mx < lay.gx0 + lay.gw {
            match self.mode {
                CalcMode::Sci => {
                    let row = if my >= lay.extra_y + lay.extra_h / 2 { 1 } else { 0 };
                    let col = ((mx - lay.gx0) * 5 / lay.gw.max(1)).min(4);
                    self.last_pressed_cell = None;
                    self.last_pressed_extra = Some((row, col));
                    self.last_pressed_tick = pit::ticks();
                    return self.press_sci_or_prog(CALC_SCI_KEYS[row][col]);
                }
                CalcMode::Prog => {
                    let col = ((mx - lay.gx0) * 6 / lay.gw.max(1)).min(5);
                    self.last_pressed_cell = None;
                    self.last_pressed_extra = Some((0, col));
                    self.last_pressed_tick = pit::ticks();
                    return self.press_sci_or_prog(CALC_PROG_KEYS[col]);
                }
                CalcMode::Basic => {}
            }
        }

        // Main 4x5 Apple Keypad
        if mx < lay.gx0 || mx >= lay.gx0 + lay.gw || my < lay.gy0 {
            return false;
        }
        let col = (mx - lay.gx0) / lay.cell_w;
        let row = (my - lay.gy0) / lay.cell_h;
        if col >= 4 || row >= 5 {
            return false;
        }
        self.last_pressed_extra = None;
        self.last_pressed_cell = Some((row, col));
        self.last_pressed_tick = pit::ticks();
        self.press_token(CALC_KEYS[row][col])
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let Some(lay) = self.compute_layout(win) else {
            return;
        };
        let is_light = pal.win_bg.r > 180;
        let disp_bg = if is_light {
            color::WHITE
        } else {
            Color::rgb(22, 24, 30)
        };
        let num_bg = if is_light {
            Color::rgb(236, 238, 244)
        } else {
            Color::rgb(52, 54, 62)
        };
        let fn_bg = if is_light {
            Color::rgb(214, 218, 228)
        } else {
            Color::rgb(78, 82, 92)
        };
        let sci_bg = if is_light {
            Color::rgb(224, 230, 244)
        } else {
            Color::rgb(42, 48, 66)
        };
        let orange = Color::rgb(255, 149, 0);

        fb.fill_rect(lay.ox, lay.oy, lay.cw, lay.ch, pal.win_bg);

        // Top Segmented Mode Bar: Basic | Sci | Prog + Hist
        let hist_w = 42usize;
        let seg_total = lay.cw.saturating_sub(16 + hist_w + 4);
        let seg_w = (seg_total / 3).max(28);
        let modes = [(CalcMode::Basic, "Basic"), (CalcMode::Sci, "Sci"), (CalcMode::Prog, "Prog")];
        for (i, &(m, lbl)) in modes.iter().enumerate() {
            let sx = lay.ox + 8 + i * (seg_w + 2);
            let active = self.mode == m;
            let hov = self.hovered_mode_btn == Some(i as u8);
            let bg = if active {
                if hov { pal.accent.lighten(16) } else { pal.accent }
            } else if hov {
                pal.surface_alt.lighten(20)
            } else {
                pal.surface_alt
            };
            draw_pill_button(fb, sx, lay.mode_y, seg_w, 19, lbl, bg);
        }
        let hx_btn = lay.ox + lay.cw.saturating_sub(8 + hist_w);
        let hist_hov = self.hovered_mode_btn == Some(3);
        let hist_bg = if self.show_hist {
            if hist_hov { orange.lighten(18) } else { orange }
        } else if hist_hov {
            pal.surface_alt.lighten(20)
        } else {
            pal.surface_alt
        };
        draw_pill_button(fb, hx_btn, lay.mode_y, hist_w, 19, "Hist", hist_bg);

        // Main Display Panel
        fb.fill_rounded_rect(lay.gx0, lay.disp_y, lay.gw, lay.disp_h, 10, disp_bg);
        fb.draw_rounded_rect_outline_alpha(
            lay.gx0,
            lay.disp_y,
            lay.gw,
            lay.disp_h,
            10,
            pal.win_border,
            if is_light { 190 } else { 110 },
        );

        // Subtle `M` memory badge in display top-left when memory != 0
        if self.memory != 0 {
            fb.fill_rounded_rect(lay.gx0 + 7, lay.disp_y + 6, 16, 14, 4, pal.accent);
            fb.draw_str_centered(lay.gx0 + 7, lay.disp_y + 9, 16, "M", color::WHITE, None);
        }

        // Full expression ribbon at top-right of display
        if !self.expr_ribbon.is_empty() {
            let max_ew = lay.gw.saturating_sub(36);
            let ew_px = ttf::text_width_px(&self.expr_ribbon, 11).min(max_ew);
            let ex = lay.gx0 + lay.gw.saturating_sub(ew_px + 10);
            ttf::draw_str(fb, ex, lay.disp_y + 5, &self.expr_ribbon, 11, pal.text_muted, max_ew);
        }

        let disp = self.display_string();
        let avail_disp_w = lay.gw.saturating_sub(18);
        let has_ttf = ttf::info().is_some();
        if has_ttf {
            let mut px_sz = if lay.disp_h >= 50 { 26u16 } else { 20u16 };
            while px_sz > 12 && ttf::text_width_px(&disp, px_sz) > avail_disp_w {
                px_sz -= 2;
            }
            let tw = ttf::text_width_px(&disp, px_sz).min(avail_disp_w);
            let dx = lay.gx0 + lay.gw.saturating_sub(tw + 10);
            let dy = lay.disp_y + lay.disp_h.saturating_sub(px_sz as usize + 5);
            ttf::draw_str(fb, dx, dy, &disp, px_sz, pal.text_primary, avail_disp_w);
        } else {
            let scale = if disp.len() * 16 <= avail_disp_w && lay.disp_h >= 46 { 2usize } else { 1usize };
            let tw = disp.len() * 8 * scale;
            let dx = lay.gx0 + lay.gw.saturating_sub(tw.min(avail_disp_w) + 10);
            let dy = lay.disp_y + lay.disp_h.saturating_sub(8 * scale + 6);
            if scale == 2 {
                fb.draw_str_scaled(dx, dy, &disp, pal.text_primary, None, 2);
            } else {
                fb.draw_str_clipped(dx, dy, avail_disp_w, &disp, pal.text_primary, None);
            }
        }

        // Programmer Mode HEX / DEC / OCT / BIN Readout Card
        if lay.prog_h > 0 {
            let val = (self.cur / CALC_SCALE) as i64;
            let uval = val as u64;
            fb.fill_rounded_rect(lay.gx0, lay.prog_y, lay.gw, lay.prog_h, 7, disp_bg);
            fb.draw_rounded_rect_outline(lay.gx0, lay.prog_y, lay.gw, lay.prog_h, 7, pal.win_border);
            let half = lay.gw / 2;
            let r1_y = lay.prog_y + 4;
            let r2_y = lay.prog_y + lay.prog_h / 2 + 1;
            let hex_s = format!("HEX {:X}", uval);
            let dec_s = format!("DEC {}", val);
            let oct_s = format!("OCT {:o}", uval);
            let bin_s = format!("BIN {}", Self::prog_bin_string(val));
            fb.draw_str_clipped(lay.gx0 + 6, r1_y, half.saturating_sub(10), &hex_s, pal.accent_bright, None);
            fb.draw_str_clipped(lay.gx0 + half, r1_y, half.saturating_sub(6), &dec_s, pal.text_primary, None);
            fb.draw_str_clipped(lay.gx0 + 6, r2_y, half.saturating_sub(10), &oct_s, Color::rgb(34, 168, 76), None);
            fb.draw_str_clipped(lay.gx0 + half, r2_y, half.saturating_sub(6), &bin_s, Color::rgb(208, 128, 16), None);
        }

        let press_live = pit::ticks().saturating_sub(self.last_pressed_tick) <= 14;

        // Extra Sci / Prog Key Strip
        if lay.extra_h > 0 {
            match self.mode {
                CalcMode::Sci => {
                    let row_h = lay.extra_h / 2;
                    let col_w = lay.gw / 5;
                    let labels: [[&str; 5]; 2] = [
                        ["x^2", "x^3", "sqrt", "1/x", "|x|"],
                        ["n!", "MC", "MR", "M+", "M-"],
                    ];
                    for r in 0..2 {
                        for c in 0..5 {
                            let bx = lay.gx0 + c * col_w + 2;
                            let by = lay.extra_y + r * row_h + 1;
                            let bw = col_w.saturating_sub(4);
                            let bh = row_h.saturating_sub(2);
                            let base_bg = if r == 1 && c == 2 && self.memory != 0 {
                                pal.accent
                            } else {
                                sci_bg
                            };
                            let hov = self.hovered_extra == Some((r, c));
                            let pressed = press_live && self.last_pressed_extra == Some((r, c));
                            let bg = if pressed {
                                base_bg.lighten(34)
                            } else if hov {
                                base_bg.lighten(20)
                            } else {
                                base_bg
                            };
                            draw_button(fb, bx, by, bw, bh, labels[r][c], bg);
                            if pressed {
                                fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 5, pal.accent_bright, 196);
                            } else if hov {
                                fb.fill_rounded_rect_alpha(
                                    bx + 1,
                                    by + 1,
                                    bw.saturating_sub(2),
                                    (bh / 2).max(2),
                                    4,
                                    color::WHITE,
                                    if is_light { 52 } else { 32 },
                                );
                                fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 5, color::WHITE, 120);
                            }
                        }
                    }
                }
                CalcMode::Prog => {
                    let col_w = lay.gw / 6;
                    for (c, &lbl) in CALC_PROG_KEYS.iter().enumerate() {
                        let bx = lay.gx0 + c * col_w + 2;
                        let by = lay.extra_y + 1;
                        let bw = col_w.saturating_sub(4);
                        let bh = lay.extra_h.saturating_sub(2);
                        let active = matches!(
                            (lbl, self.pending_op),
                            ("AND", Some(CalcOp::BitAnd))
                                | ("OR", Some(CalcOp::BitOr))
                                | ("XOR", Some(CalcOp::BitXor))
                                | ("<<", Some(CalcOp::Shl))
                                | (">>", Some(CalcOp::Shr))
                        ) && self.fresh_input;
                        let hov = self.hovered_extra == Some((0, c));
                        let pressed = press_live && self.last_pressed_extra == Some((0, c));
                        let base_bg = if active { orange } else { sci_bg };
                        let bg = if pressed {
                            base_bg.lighten(34)
                        } else if hov {
                            base_bg.lighten(20)
                        } else {
                            base_bg
                        };
                        draw_button(fb, bx, by, bw, bh, lbl, bg);
                        if pressed {
                            fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 5, pal.accent_bright, 196);
                        } else if hov {
                            fb.fill_rounded_rect_alpha(
                                bx + 1,
                                by + 1,
                                bw.saturating_sub(2),
                                (bh / 2).max(2),
                                4,
                                color::WHITE,
                                if is_light { 52 } else { 32 },
                            );
                            fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 5, color::WHITE, 120);
                        }
                    }
                }
                CalcMode::Basic => {}
            }
        }

        // Main 4x5 Keypad (skip when narrow-mode History Drawer overlays it)
        let hist_covers_keys = self.show_hist && lay.cw < 360;
        if !hist_covers_keys {
            let show_ac = self.is_ac_state();
            for row in 0..5 {
                for col in 0..4 {
                    let tok = CALC_KEYS[row][col];
                    let bx = lay.gx0 + col * lay.cell_w + 3;
                    let pressed = press_live && self.last_pressed_cell == Some((row, col));
                    let by = lay.gy0 + row * lay.cell_h + 3 + if pressed { 1 } else { 0 };
                    let bw = lay.cell_w.saturating_sub(6);
                    let bh = lay.cell_h.saturating_sub(if pressed { 7 } else { 6 });
                    let is_op_col = col == 3;
                    let op_match = match tok {
                        "/" => Some(CalcOp::Div),
                        "*" => Some(CalcOp::Mul),
                        "-" => Some(CalcOp::Sub),
                        "+" => Some(CalcOp::Add),
                        _ => None,
                    };
                    let op_active = op_match.is_some() && self.pending_op == op_match && self.fresh_input;
                    let hovered = self.hovered_cell == Some((row, col));

                    let base_bg = if op_active {
                        color::WHITE
                    } else if is_op_col {
                        orange
                    } else if row == 0 {
                        fn_bg
                    } else {
                        num_bg
                    };
                    let bg = if pressed {
                        if op_active {
                            Color::rgb(255, 236, 214)
                        } else if is_op_col {
                            orange.lighten(38)
                        } else {
                            base_bg.lighten(34)
                        }
                    } else if hovered {
                        if op_active {
                            Color::rgb(255, 245, 232)
                        } else {
                            base_bg.lighten(24)
                        }
                    } else {
                        base_bg
                    };
                    let fg = if op_active {
                        orange
                    } else if is_op_col {
                        color::WHITE
                    } else {
                        pal.text_primary
                    };

                    let rad = (bh / 2).min(12);
                    if pressed {
                        fb.fill_rounded_gradient_v(bx, by, bw, bh, rad, bg.darken(4), bg.lighten(10));
                    } else {
                        fb.fill_rounded_gradient_v(bx, by, bw, bh, rad, bg.lighten(10), bg.darken(6));
                    }
                    if hovered && !pressed {
                        // Subtle Apple hovered-key top sheen brightening
                        fb.fill_rounded_rect_alpha(
                            bx + 2,
                            by + 1,
                            bw.saturating_sub(4),
                            (bh / 2).max(3),
                            rad.saturating_sub(1),
                            color::WHITE,
                            if is_light { 58 } else { 36 },
                        );
                        if bw > rad * 2 + 2 {
                            fb.fill_rect_alpha(bx + rad, by + 1, bw - rad * 2, 1, color::WHITE, 118);
                        }
                    } else if pressed {
                        fb.fill_rounded_rect_alpha(
                            bx + 1,
                            by + 1,
                            bw.saturating_sub(2),
                            bh.saturating_sub(2),
                            rad.saturating_sub(1),
                            color::WHITE,
                            if is_light { 44 } else { 28 },
                        );
                    }
                    fb.draw_rounded_rect_outline_alpha(
                        bx,
                        by,
                        bw,
                        bh,
                        rad,
                        if pressed {
                            if is_op_col { color::WHITE } else { pal.accent_bright }
                        } else if op_active {
                            orange
                        } else if hovered {
                            color::WHITE
                        } else {
                            pal.win_border
                        },
                        if pressed { 216 } else if op_active { 220 } else if hovered { 132 } else { 42 },
                    );

                    let cx = (bx + bw / 2) as i64;
                    let cy = (by + bh / 2) as i64;
                    match tok {
                        "/" => {
                            fb.draw_line_aa(cx - 5, cy, cx + 5, cy, 14, fg, 245);
                            fb.draw_circle_aa(cx as isize * 2, (cy - 4) as isize * 2, 3, fg);
                            fb.draw_circle_aa(cx as isize * 2, (cy + 4) as isize * 2, 3, fg);
                        }
                        "*" => {
                            fb.draw_line_aa(cx - 4, cy - 4, cx + 4, cy + 4, 14, fg, 245);
                            fb.draw_line_aa(cx + 4, cy - 4, cx - 4, cy + 4, 14, fg, 245);
                        }
                        "-" => {
                            fb.draw_line_aa(cx - 5, cy, cx + 5, cy, 14, fg, 245);
                        }
                        "+" => {
                            fb.draw_line_aa(cx - 5, cy, cx + 5, cy, 14, fg, 245);
                            fb.draw_line_aa(cx, cy - 5, cx, cy + 5, 14, fg, 245);
                        }
                        "BS" => {
                            fb.draw_line_aa(cx - 6, cy, cx - 2, cy - 4, 12, fg, 240);
                            fb.draw_line_aa(cx - 6, cy, cx - 2, cy + 4, 12, fg, 240);
                            fb.draw_line_aa(cx - 2, cy - 4, cx + 6, cy - 4, 12, fg, 240);
                            fb.draw_line_aa(cx - 2, cy + 4, cx + 6, cy + 4, 12, fg, 240);
                            fb.draw_line_aa(cx + 6, cy - 4, cx + 6, cy + 4, 12, fg, 240);
                            fb.draw_line_aa(cx, cy - 2, cx + 4, cy + 2, 10, fg, 240);
                            fb.draw_line_aa(cx + 4, cy - 2, cx, cy + 2, 10, fg, 240);
                        }
                        _ => {
                            let lbl = if tok == "C" {
                                if show_ac { "AC" } else { "C" }
                            } else {
                                tok
                            };
                            let sz = if lbl.len() == 1 { 15u16 } else { 12u16 };
                            let tw = ttf::text_width_px(lbl, sz).min(bw.saturating_sub(4));
                            let tx = bx + bw.saturating_sub(tw) / 2;
                            let ty = if has_ttf {
                                by + bh.saturating_sub(sz as usize) / 2
                            } else {
                                by + bh.saturating_sub(8) / 2
                            };
                            ttf::draw_str(fb, tx, ty, lbl, sz, fg, bw.saturating_sub(4));
                        }
                    }
                }
            }
        }

        // Clickable History Tape Drawer
        if let Some((hx, hy, hw, hh)) = lay.hist_rect {
            fb.fill_rounded_rect(hx, hy, hw, hh, 10, disp_bg);
            fb.draw_rounded_rect_outline(hx, hy, hw, hh, 10, pal.win_border);
            ttf::draw_str(fb, hx + 8, hy + 5, i18n::tr("History", "历史"), 11, pal.accent_bright, hw.saturating_sub(54));
            draw_button(fb, hx + hw.saturating_sub(44), hy + 4, 38, 16, "Clear", pal.surface_alt);
            fb.draw_hline(hx + 1, hy + 22, hw.saturating_sub(2), pal.win_border);

            if self.history.is_empty() {
                ttf::draw_str(fb, hx + 8, hy + 32, i18n::tr("No calculations", "暂无记录"), 11, pal.text_muted, hw.saturating_sub(16));
            } else {
                let max_vis = hh.saturating_sub(26) / 26;
                for (slot, (expr, res, _)) in self.history.iter().rev().take(max_vis).enumerate() {
                    let ry = hy + 24 + slot * 26;
                    if slot % 2 == 1 {
                        fb.fill_rect(hx + 3, ry, hw.saturating_sub(6), 24, pal.surface_alt);
                    }
                    fb.draw_str_clipped(hx + 6, ry + 2, hw.saturating_sub(12), expr, pal.text_muted, None);
                    fb.draw_str_clipped(hx + 6, ry + 13, hw.saturating_sub(12), res, pal.text_primary, None);
                }
            }
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum SettingsAction {
    Redraw,
    SetUiPlugin(UiPluginId),
    AutoDetectUi,
    SetTheme(Theme),
    SetWallpaper(&'static str),
    CycleWallpaperFit,
    ToggleLocale,
    ToggleHttpd,
    ToggleVkb,
    ToggleContinuity,
    ToggleAutoDhcp,
    CycleMicroVmRam,
    #[allow(dead_code)]
    SetHostname(String),
    #[allow(dead_code)]
    SetDnsIp(String),
    #[allow(dead_code)]
    RenewDhcp,
    OtaConfirmSlot,
    OtaRollback,
    SetBrightness(u8),
    SetVolume(u8),
    ToggleMute,
    PlayTestChime,
    ToggleNightShift,
    ToggleFocusDnd,
    #[allow(dead_code)]
    OpenTimeMachine,
    #[allow(dead_code)]
    OpenAudioMixer,
    #[allow(dead_code)]
    OpenDiskUtility,
    #[allow(dead_code)]
    CycleHotCorner(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsEditFocus {
    None,
    Search,
    Hostname,
    Dns,
}

const SETTINGS_DISP_HERO_Y: usize = 4;
const SETTINGS_DISP_HERO_H: usize = 86;
const SETTINGS_DISP_GALLERY_HDR_Y: usize = 96;
const SETTINGS_DISP_GALLERY_Y: usize = 114;
const SETTINGS_DISP_CARD_H: usize = 48;
const SETTINGS_DISP_CARD_GAP: usize = 7;
const SETTINGS_DISP_EXP_HDR_Y: usize = 226;
const SETTINGS_DISP_BRIGHT_Y: usize = 244;
const SETTINGS_DISP_ROW_H: usize = 30;
const SETTINGS_DISP_NIGHTSHIFT_Y: usize = 280;
const SETTINGS_DISP_FOCUS_Y: usize = 316;
const SETTINGS_DISP_THEME_HDR_Y: usize = 356;
const SETTINGS_DISP_THEME_Y: usize = 374;
const SETTINGS_DISP_THEME_H: usize = 26;
const SETTINGS_DISP_FORM_HDR_Y: usize = 410;
const SETTINGS_DISP_FORM_Y: usize = 428;
const SETTINGS_DISP_FORM_H: usize = 24;
const SETTINGS_DISP_HOTCORNER_HDR_Y: usize = 462;
const SETTINGS_DISP_HOTCORNER_Y: usize = 480;
const SETTINGS_DISP_HOTCORNER_H: usize = 68;
const SETTINGS_DISP_INFO_Y: usize = 556;
const SETTINGS_GEN_TOOLS_Y: usize = 234;
const SETTINGS_GEN_TOOLS_H: usize = 28;
const SETTINGS_GEN_ACCOUNTS_Y: usize = 270;
const SETTINGS_GEN_ACCOUNTS_H: usize = 66;
const SETTINGS_GEN_ABOUT_Y: usize = 344;
const SETTINGS_GEN_V91_Y: usize = 418;
const SETTINGS_GEN_V91_H: usize = 84;
const SETTINGS_SND_MIXER_Y: usize = 148;
const SETTINGS_SND_MIXER_H: usize = 30;
const SETTINGS_SIDEBAR_W: usize = 140;
const SETTINGS_SIDEBAR_ROW_Y0: usize = 40;
const SETTINGS_SIDEBAR_ROW_H: usize = 26;
const SETTINGS_SIDEBAR_ROW_STEP: usize = 30;
const SETTINGS_TAB_COUNT: usize = 7;

#[derive(Clone, Copy)]
enum SettingsBadgeIcon {
    Wifi,
    Sf(icons::SfSymbolKind),
}

#[derive(Clone, Copy)]
struct SettingsSidebarEntry {
    label_en: &'static str,
    label_zh: &'static str,
    compact_en: &'static str,
    compact_zh: &'static str,
    badge_color: Color,
    icon: SettingsBadgeIcon,
}

const SETTINGS_SIDEBAR_ENTRIES: [SettingsSidebarEntry; SETTINGS_TAB_COUNT] = [
    SettingsSidebarEntry {
        label_en: "Display",
        label_zh: "显示壁纸",
        compact_en: "Disp",
        compact_zh: "显示",
        badge_color: Color::rgb(50, 173, 230), // Cyan #32ADE6
        icon: SettingsBadgeIcon::Sf(icons::SfSymbolKind::SunMax),
    },
    SettingsSidebarEntry {
        label_en: "General",
        label_zh: "通用存储",
        compact_en: "Gen",
        compact_zh: "通用",
        badge_color: Color::rgb(99, 102, 241), // Slate/Indigo #6366F1
        icon: SettingsBadgeIcon::Sf(icons::SfSymbolKind::CubeTransparent),
    },
    SettingsSidebarEntry {
        label_en: "Sound",
        label_zh: "声音音频",
        compact_en: "Snd",
        compact_zh: "声音",
        badge_color: Color::rgb(255, 45, 85), // Rose Pink #FF2D55
        icon: SettingsBadgeIcon::Sf(icons::SfSymbolKind::SpeakerWave),
    },
    SettingsSidebarEntry {
        label_en: "Network",
        label_zh: "网络硬件",
        compact_en: "Net",
        compact_zh: "网络",
        badge_color: Color::rgb(0, 122, 255), // Apple Blue #007AFF
        icon: SettingsBadgeIcon::Wifi,
    },
    SettingsSidebarEntry {
        label_en: "Security",
        label_zh: "隐私安全",
        compact_en: "Sec",
        compact_zh: "安全",
        badge_color: Color::rgb(255, 149, 0), // Orange #FF9500
        icon: SettingsBadgeIcon::Sf(icons::SfSymbolKind::LockShield),
    },
    SettingsSidebarEntry {
        label_en: "Appearance",
        label_zh: "外观主题",
        compact_en: "Look",
        compact_zh: "外观",
        badge_color: Color::rgb(88, 86, 214), // Indigo #5856D6
        icon: SettingsBadgeIcon::Sf(icons::SfSymbolKind::ContrastHalf),
    },
    SettingsSidebarEntry {
        label_en: "System",
        label_zh: "性能开发",
        compact_en: "Sys",
        compact_zh: "系统",
        badge_color: Color::rgb(52, 199, 89), // Emerald #34C759
        icon: SettingsBadgeIcon::Sf(icons::SfSymbolKind::CpuChip),
    },
];

/// Renders an authentic macOS Sequoia `20x20` colored rounded-square (`r = 5`) SF Symbol badge
/// with subtle `1px` top specular highlight and optical white glyph centering.
fn draw_sequoia_settings_badge(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    base: Color,
    icon: SettingsBadgeIcon,
) {
    fb.fill_rounded_gradient_v(x, y, 20, 20, 5, base.lighten(18), base.darken(14));
    fb.fill_rect_alpha(x + 4, y + 1, 12, 1, color::WHITE, 134);
    fb.draw_rounded_rect_outline_alpha(x, y, 20, 20, 5, color::WHITE, 56);
    match icon {
        SettingsBadgeIcon::Wifi => {
            icons::draw_wifi_icon(fb, x + 3, y + 5, true, color::WHITE);
        }
        SettingsBadgeIcon::Sf(sym) => {
            icons::draw_sf_symbol(fb, x + 3, y + 3, 14, sym, color::WHITE);
        }
    }
}

/// Renders the live v91 developer toolchain & storage capability 2x2 badge card inside General/About
/// and System/Developer panes (`GNU GCC/G++ 13.3.0 C++20`, `POSIX pthreads/futex`, `4-Port AHCI`, `16 MiB ext4`).
fn draw_v91_toolchain_storage_badges(
    fb: &mut Framebuffer,
    px: usize,
    y: usize,
    pw: usize,
    card_bg: Color,
    pal: ThemePalette,
    is_light: bool,
) {
    fb.fill_rounded_rect(px, y, pw, SETTINGS_GEN_V91_H, 8, card_bg);
    if pw > 16 {
        fb.fill_rect_alpha(px + 8, y + 1, pw - 16, 1, color::WHITE, if is_light { 112 } else { 32 });
    }
    fb.draw_rounded_rect_outline(px, y, pw, SETTINGS_GEN_V91_H, 8, pal.win_border);

    let gcc_ok = fs::has_gcc_disk();
    let gcc_sub = if let Some(info) = fs::gcc_disk_info() {
        format!("/opt/gcc ({} files · {})", info.file_count, info.bus.name())
    } else {
        String::from("C++20 /opt/gcc Ready")
    };
    let ahci_cnt = crate::drivers::block::list_disks()
        .iter()
        .filter(|d| d.bus.ahci_slot().is_some())
        .count();
    let ahci_sub = if ahci_cnt > 0 {
        format!("{} Port(s) Active (ahci0-3)", ahci_cnt)
    } else {
        String::from("ahci / ahci1-3 Ready")
    };
    let ext4_ok = fs::is_ext4_mounted();
    let ext4_sub = if let Some(info) = fs::ext4_info() {
        let mib = ((info.blocks_count as u64).saturating_mul(info.block_size as u64)) / (1024 * 1024);
        format!("/ext4 ({} MiB · JBD2)", mib.max(16))
    } else {
        String::from("Multi-Group Extent Ready")
    };

    let items: [(&str, &str, Color, icons::SfSymbolKind, bool); 4] = [
        (
            "GNU GCC/G++ 13.3.0 C++20",
            gcc_sub.as_str(),
            Color::rgb(255, 149, 0),
            icons::SfSymbolKind::CpuChip,
            gcc_ok,
        ),
        (
            "POSIX pthreads/futex",
            "Kernel SMP Mutex & TLS",
            Color::rgb(88, 86, 214),
            icons::SfSymbolKind::Sliders,
            true,
        ),
        (
            "4-Port AHCI",
            ahci_sub.as_str(),
            Color::rgb(14, 165, 233),
            icons::SfSymbolKind::CubeTransparent,
            ahci_cnt > 0,
        ),
        (
            "16 MiB ext4",
            ext4_sub.as_str(),
            Color::rgb(52, 199, 89),
            icons::SfSymbolKind::LockShield,
            ext4_ok,
        ),
    ];

    let pad = 7usize;
    let gap_x = 7usize;
    let gap_y = 6usize;
    let cell_w = pw.saturating_sub(pad * 2 + gap_x) / 2;
    let cell_h = 32usize;
    for (idx, &(title, sub, tint, sym, live)) in items.iter().enumerate() {
        let col = idx & 1;
        let row = (idx >> 1) & 1;
        let cx = px + pad + col * (cell_w + gap_x);
        let cy = y + 7 + row * (cell_h + gap_y);
        if cell_w < 44 {
            continue;
        }
        fb.fill_rounded_rect_alpha(
            cx,
            cy,
            cell_w,
            cell_h,
            6,
            tint,
            if is_light { 24 } else { 34 },
        );
        fb.draw_rounded_rect_outline_alpha(cx, cy, cell_w, cell_h, 6, tint, if live { 142 } else { 88 });
        draw_sequoia_settings_badge(fb, cx + 5, cy + 6, tint, SettingsBadgeIcon::Sf(sym));
        let text_x = cx + 29;
        let text_w = cell_w.saturating_sub(34);
        ttf::draw_str(fb, text_x, cy + 5, title, 10, pal.text_primary, text_w);
        ttf::draw_str(
            fb,
            text_x,
            cy + 18,
            sub,
            9,
            if live { pal.accent_bright } else { pal.text_muted },
            text_w,
        );
    }
}

/// Adaptive Apple System Settings (Sidebar + Search + Grouped Inset Cards + Segmented Storage + Scrolling).
pub struct SettingsApp {
    tab: u8,
    search_query: String,
    edit_focus: SettingsEditFocus,
    edit_buf: String,
    scroll_y: usize,
    max_scroll: core::cell::Cell<usize>,
    hover_scrollbar: bool,
    health_notice: Option<String>,
    active_slider: Option<u8>,
    hover_pos: Option<(usize, usize)>,
    night_shift_on: bool,
    focus_dnd_on: bool,
    hot_corners: [u8; 4],
    selected_4k_alias: bool,
}

impl SettingsApp {
    pub fn new() -> Self {
        Self {
            tab: 0,
            search_query: String::new(),
            edit_focus: SettingsEditFocus::None,
            edit_buf: String::new(),
            scroll_y: 0,
            max_scroll: core::cell::Cell::new(0),
            hover_scrollbar: false,
            health_notice: None,
            active_slider: None,
            hover_pos: None,
            night_shift_on: false,
            focus_dnd_on: false,
            hot_corners: [1, 2, 3, 4],
            selected_4k_alias: false,
        }
    }

    #[allow(dead_code)]
    pub fn sync_display_modes(&mut self, night_shift: bool, focus_dnd: bool) {
        self.night_shift_on = night_shift;
        self.focus_dnd_on = focus_dnd;
    }

    fn tab_keywords(tab: u8) -> &'static str {
        match tab {
            0 => "display hidpi wallpaper gallery preview night shift warm focus dnd do not disturb brightness hot corner corners resolution",
            1 => "general about storage language locale english chinese touch virtual keyboard vkb continuity handoff ramfs disk utility time machine backup backups accounts users user gcc toolchain ext4 ahci pthreads futex",
            2 => "sound audio volume mute chime brightness display hda ac97 mixer output devices",
            3 => "hardware network wifi wi-fi hostname dns dhcp renew microvm ram http cpu usb nic disk installer",
            4 => "privacy security update software ota slot confirm rollback crash dump recovery health ed25519",
            5 => "appearance theme dark light ocean amber wallpaper macos ipad ios form factor fit night shift focus",
            _ => "power battery system cpu smp developer toolchain gcc g++ c++20 pthreads futex ahci ext4 performance",
        }
    }

    fn tab_matches_search(tab: u8, query: &str) -> bool {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        Self::tab_keywords(tab).contains(&q)
    }

    fn tab_content_height(tab: u8) -> usize {
        match tab {
            0 => 582,
            1 => 512,
            2 => 192,
            3 => 316,
            4 => 272,
            5 => 246,
            _ => 296,
        }
    }

    fn display_hot_corner_rect(px: usize, pw: usize, idx: usize) -> (usize, usize, usize, usize) {
        let pad = 8usize;
        let gap_x = 8usize;
        let gap_y = 6usize;
        let pill_w = pw.saturating_sub(pad * 2 + gap_x) / 2;
        let pill_h = 23usize;
        let col = idx & 1;
        let row = (idx >> 1) & 1;
        let x0 = px + pad + col * (pill_w + gap_x);
        let rel_y = SETTINGS_DISP_HOTCORNER_Y + 8 + row * (pill_h + gap_y);
        (x0, rel_y, pill_w, pill_h)
    }

    fn general_storage_tool_rects(
        px: usize,
        pw: usize,
    ) -> ((usize, usize, usize, usize), (usize, usize, usize, usize)) {
        let gap = 8usize;
        let left_w = pw.saturating_sub(gap) / 2;
        let right_w = pw.saturating_sub(left_w + gap);
        (
            (px, SETTINGS_GEN_TOOLS_Y, left_w, SETTINGS_GEN_TOOLS_H),
            (px + left_w + gap, SETTINGS_GEN_TOOLS_Y, right_w, SETTINGS_GEN_TOOLS_H),
        )
    }

    fn sound_mixer_btn_rect(px: usize, pw: usize) -> (usize, usize, usize, usize) {
        (px, SETTINGS_SND_MIXER_Y, pw, SETTINGS_SND_MIXER_H)
    }

    fn hot_corner_action_label(mode: u8) -> &'static str {
        match mode % 6 {
            0 => i18n::tr("Off", "关闭"),
            1 => i18n::tr("Mission Ctrl", "调度中心"),
            2 => i18n::tr("Desktop", "显示桌面"),
            3 => i18n::tr("Spotlight", "聚焦搜索"),
            4 => i18n::tr("Lock Screen", "锁定屏幕"),
            _ => i18n::tr("Screenshot", "屏幕截图"),
        }
    }

    fn display_hero_thumb_rect(px: usize, pw: usize, card_y: usize) -> (usize, usize, usize, usize) {
        let tw = ((pw * 36) / 100).clamp(80, 112);
        let th = ((tw * 10) / 16).clamp(50, 70);
        let ty = card_y + SETTINGS_DISP_HERO_H.saturating_sub(th) / 2;
        (px + 8, ty, tw, th)
    }

    fn display_hero_fit_rect(px: usize, pw: usize) -> (usize, usize, usize, usize) {
        let tw = ((pw * 36) / 100).clamp(80, 112);
        let mx0 = px + 8 + tw + 12;
        let mw = (px + pw).saturating_sub(mx0 + 8);
        let fit_w = mw.min(118);
        (mx0, SETTINGS_DISP_HERO_Y + 58, fit_w, 20)
    }

    fn display_gallery_card_rect(px: usize, pw: usize, idx: usize) -> (usize, usize, usize, usize) {
        let card_gap = SETTINGS_DISP_CARD_GAP;
        let card_w = (pw.saturating_sub(card_gap * 3) / 4).clamp(54, 114);
        let col = idx % 4;
        let row = idx / 4;
        let x0 = px + col * (card_w + card_gap);
        let rel_y = SETTINGS_DISP_GALLERY_Y + row * (SETTINGS_DISP_CARD_H + card_gap);
        (x0, rel_y, card_w, SETTINGS_DISP_CARD_H)
    }

    fn display_brightness_bar_rect(px: usize, pw: usize) -> (usize, usize) {
        let bar_x = px + 88;
        let bar_w = pw.saturating_sub(136).max(40);
        (bar_x, bar_w)
    }

    fn wallpaper_preset_matches(
        preset: &str,
        wp_info: &wallpaper::WallpaperInfo,
        prefer_4k_alias: bool,
    ) -> bool {
        if preset == "gradient" {
            return !wp_info.is_image || wp_info.source == "gradient";
        }
        let src = wp_info.source.as_str();
        let is_sequoia = src.ends_with("sequoia_4k.jpg")
            || src.ends_with("Sequoia4K.jpg")
            || src.ends_with("sequoia.jpg")
            || src.ends_with("sequoia.bmp")
            || src.ends_with("sequoia.png");
        match preset {
            "sequoia" => is_sequoia && !prefer_4k_alias,
            "sonoma" => {
                src.ends_with("sonoma_horizon.jpg")
                    || src.ends_with("sonoma.bmp")
                    || src.ends_with("alpine_sunset.jpg")
            }
            "aurora" => src.ends_with("aurora_hd.jpg") || src.ends_with("aurora.bmp"),
            "ocean" => {
                src.ends_with("ocean_pacific.jpg")
                    || src.ends_with("ocean.bmp")
                    || src.ends_with("ocean_wave.gif")
            }
            "cupertino" => {
                src.ends_with("cupertino_alpine.jpg")
                    || src.ends_with("wmos-linux.jpg")
                    || src.ends_with("cupertino.png")
                    || src.ends_with("cupertino.bmp")
            }
            "silk" => src.ends_with("ios18_silk.jpg") || src.ends_with("silk.jpg"),
            "4k" => is_sequoia && prefer_4k_alias,
            _ => false,
        }
    }

    fn wallpaper_display_name(wp_info: &wallpaper::WallpaperInfo) -> String {
        if !wp_info.is_image || wp_info.source == "gradient" {
            return String::from("Mesh");
        }
        let src = wp_info.source.as_str();
        if src.ends_with("sequoia_4k.jpg") || src.ends_with("Sequoia4K.jpg") {
            String::from("Sequoia 4K")
        } else if src.ends_with("sequoia.jpg")
            || src.ends_with("sequoia.bmp")
            || src.ends_with("sequoia.png")
        {
            String::from("Sequoia")
        } else if src.ends_with("sonoma_horizon.jpg")
            || src.ends_with("sonoma.bmp")
            || src.ends_with("alpine_sunset.jpg")
        {
            String::from("Sonoma")
        } else if src.ends_with("aurora_hd.jpg") || src.ends_with("aurora.bmp") {
            String::from("Aurora")
        } else if src.ends_with("ocean_pacific.jpg")
            || src.ends_with("ocean.bmp")
            || src.ends_with("ocean_wave.gif")
        {
            String::from("Ocean")
        } else if src.ends_with("cupertino_alpine.jpg")
            || src.ends_with("wmos-linux.jpg")
            || src.ends_with("cupertino.png")
            || src.ends_with("cupertino.bmp")
        {
            String::from("Alpine")
        } else if src.ends_with("ios18_silk.jpg") || src.ends_with("silk.jpg") {
            String::from("Silk")
        } else {
            let leaf = src.rsplit('/').next().unwrap_or(src);
            let stem = leaf.rsplit_once('.').map(|(s, _)| s).unwrap_or(leaf);
            if stem.is_empty() {
                String::from("Custom")
            } else {
                String::from(stem)
            }
        }
    }

    fn sync_tab_to_search(&mut self) {
        if !Self::tab_matches_search(self.tab, &self.search_query) {
            for t in 0..(SETTINGS_TAB_COUNT as u8) {
                if Self::tab_matches_search(t, &self.search_query) {
                    self.tab = t;
                    self.scroll_y = 0;
                    break;
                }
            }
        }
    }

    fn compute_storage_breakdown() -> (usize, usize, usize, usize, usize) {
        let mut apps_b = 0usize;
        let mut docs_b = 0usize;
        let mut media_b = 0usize;
        let mut sys_b = 0usize;

        let mut classify = |name: &str, size: usize| {
            let low = name.to_ascii_lowercase();
            if low.ends_with(".wapp")
                || low.ends_with(".elf")
                || low.ends_with(".wasm")
                || low.starts_with("applications/")
                || low.starts_with("disk/apps/")
            {
                apps_b = apps_b.saturating_add(size);
            } else if low.ends_with(".txt")
                || low.ends_with(".md")
                || low.ends_with(".pdf")
                || low.ends_with(".csv")
                || low.ends_with(".json")
                || low.contains("/documents/")
            {
                docs_b = docs_b.saturating_add(size);
            } else if low.ends_with(".bmp")
                || low.ends_with(".png")
                || low.ends_with(".jpg")
                || low.ends_with(".jpeg")
                || low.ends_with(".gif")
                || low.ends_with(".wav")
                || low.ends_with(".mp3")
                || low.ends_with(".avi")
                || low.contains("/pictures/")
                || low.contains("/movies/")
            {
                media_b = media_b.saturating_add(size);
            } else {
                sys_b = sys_b.saturating_add(size);
            }
        };

        for e in fs::list() {
            classify(&e.name, e.size);
        }
        for e in fs::list_disk() {
            classify(&e.name, e.size);
        }

        let used = apps_b
            .saturating_add(docs_b)
            .saturating_add(media_b)
            .saturating_add(sys_b);
        let nominal_cap = (used.saturating_mul(2)).max(16 * 1024 * 1024);
        let free_b = nominal_cap.saturating_sub(used);
        (apps_b, docs_b, media_b, sys_b, free_b)
    }

    fn format_bytes_short(bytes: usize) -> String {
        if bytes >= 1024 * 1024 {
            format!("{}M", bytes / (1024 * 1024))
        } else if bytes >= 1024 {
            format!("{}K", (bytes + 511) / 1024)
        } else {
            format!("{}B", bytes)
        }
    }

    #[allow(dead_code)]
    pub fn wants_keyboard(&self) -> bool {
        self.edit_focus != SettingsEditFocus::None
    }

    #[allow(dead_code)]
    pub fn handle_key(&mut self, ev: KeyEvent) -> (bool, Option<SettingsAction>) {
        if self.edit_focus == SettingsEditFocus::None {
            return (false, None);
        }
        match ev {
            KeyEvent::Escape => {
                if self.edit_focus == SettingsEditFocus::Search {
                    self.search_query.clear();
                }
                self.edit_buf.clear();
                self.edit_focus = SettingsEditFocus::None;
                (true, Some(SettingsAction::Redraw))
            }
            KeyEvent::Enter => {
                let focus = self.edit_focus;
                let val = String::from(self.edit_buf.trim());
                self.edit_focus = SettingsEditFocus::None;
                match focus {
                    SettingsEditFocus::Search => (true, Some(SettingsAction::Redraw)),
                    SettingsEditFocus::Hostname => {
                        if val.is_empty() {
                            (true, Some(SettingsAction::Redraw))
                        } else {
                            (true, Some(SettingsAction::SetHostname(val)))
                        }
                    }
                    SettingsEditFocus::Dns => {
                        let effective = if val.is_empty() {
                            String::from("auto")
                        } else {
                            val
                        };
                        (true, Some(SettingsAction::SetDnsIp(effective)))
                    }
                    SettingsEditFocus::None => (false, None),
                }
            }
            KeyEvent::Backspace => {
                match self.edit_focus {
                    SettingsEditFocus::Search => {
                        self.search_query.pop();
                        self.sync_tab_to_search();
                    }
                    SettingsEditFocus::Hostname | SettingsEditFocus::Dns => {
                        self.edit_buf.pop();
                    }
                    SettingsEditFocus::None => {}
                }
                (true, Some(SettingsAction::Redraw))
            }
            KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                let ch = b as char;
                match self.edit_focus {
                    SettingsEditFocus::Search => {
                        if self.search_query.len() < 28 {
                            self.search_query.push(ch);
                            self.sync_tab_to_search();
                        }
                    }
                    SettingsEditFocus::Hostname => {
                        if self.edit_buf.len() < 32
                            && (ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.')
                        {
                            self.edit_buf.push(ch);
                        }
                    }
                    SettingsEditFocus::Dns => {
                        if self.edit_buf.len() < 24
                            && (ch.is_ascii_digit() || ch == '.' || ch.is_ascii_alphabetic())
                        {
                            self.edit_buf.push(ch);
                        }
                    }
                    SettingsEditFocus::None => {}
                }
                (true, Some(SettingsAction::Redraw))
            }
            _ => (false, None),
        }
    }

    #[allow(dead_code)]
    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return false;
        }
        let max_s = self.max_scroll.get();
        if max_s == 0 {
            return false;
        }
        let step = (delta.unsigned_abs() as usize).saturating_mul(24);
        let ns = if delta < 0 {
            self.scroll_y.saturating_add(step).min(max_s)
        } else {
            self.scroll_y.saturating_sub(step)
        };
        if ns != self.scroll_y {
            self.scroll_y = ns;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn insert_text(&mut self, s: &str) -> bool {
        if s.is_empty() || self.edit_focus == SettingsEditFocus::None {
            return false;
        }
        let mut added = false;
        for ch in s.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            match self.edit_focus {
                SettingsEditFocus::Search => {
                    if self.search_query.len() + ch.len_utf8() <= 28 {
                        self.search_query.push(ch);
                        added = true;
                    }
                }
                SettingsEditFocus::Hostname => {
                    if self.edit_buf.len() < 32
                        && (ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.')
                    {
                        self.edit_buf.push(ch);
                        added = true;
                    }
                }
                SettingsEditFocus::Dns => {
                    if self.edit_buf.len() < 24
                        && (ch.is_ascii_digit() || ch == '.' || ch.is_ascii_alphabetic())
                    {
                        self.edit_buf.push(ch);
                        added = true;
                    }
                }
                SettingsEditFocus::None => {}
            }
        }
        if added && self.edit_focus == SettingsEditFocus::Search {
            self.sync_tab_to_search();
        }
        added
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (_, ox, oy, cw, ch, _, py, _) = Self::content_geom(win);
        let over_sb = cw >= 160 && mx >= ox + cw.saturating_sub(12) && mx < ox + cw && my >= py && my < oy + ch;
        let sb_changed = over_sb != self.hover_scrollbar;
        self.hover_scrollbar = over_sb;
        let next = if win.hit_test(mx, my) {
            Some((mx, my))
        } else {
            None
        };
        let prev = self.hover_pos;
        self.hover_pos = next;
        let pos_changed = match (prev, next) {
            (None, None) => false,
            (Some((ax, ay)), Some((bx, by))) => ax / 8 != bx / 8 || ay / 8 != by / 8,
            _ => true,
        };
        sb_changed || pos_changed
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hover_pos.is_some() || self.hover_scrollbar;
        self.hover_pos = None;
        self.hover_scrollbar = false;
        changed
    }

    pub fn end_drag(&mut self) {
        self.active_slider = None;
    }

    pub fn is_dragging_slider(&self) -> bool {
        self.active_slider.is_some()
    }

    pub fn handle_drag(&mut self, win: &Window, mx: usize, _my: usize) -> Option<SettingsAction> {
        let slider = self.active_slider?;
        let (_, _, _, cw, _, px, _, pw) = Self::content_geom(win);
        if cw < 160 {
            return None;
        }
        match slider {
            0 if self.tab == 0 => {
                let (bar_x, bar_w) = Self::display_brightness_bar_rect(px, pw);
                let rel = mx.saturating_sub(bar_x).min(bar_w);
                let pct = (40 + ((rel * 60) / bar_w)).clamp(40, 100) as u8;
                Some(SettingsAction::SetBrightness(pct))
            }
            1 if self.tab == 2 => {
                let bar_x = px + 56;
                let bar_w = pw.saturating_sub(104).max(40);
                let rel = mx.saturating_sub(bar_x).min(bar_w);
                let pct = ((rel * 100) / bar_w).min(100) as u8;
                Some(SettingsAction::SetVolume(pct))
            }
            2 if self.tab == 2 => {
                let bar_x = px + 56;
                let bar_w = pw.saturating_sub(104).max(40);
                let rel = mx.saturating_sub(bar_x).min(bar_w);
                let pct = (40 + ((rel * 60) / bar_w)).clamp(40, 100) as u8;
                Some(SettingsAction::SetBrightness(pct))
            }
            _ => None,
        }
    }

    #[inline]
    fn is_hovered(&self, x: usize, y: usize, w: usize, h: usize) -> bool {
        if let Some((mx, my)) = self.hover_pos {
            mx >= x && mx < x + w && my >= y && my < y + h
        } else {
            false
        }
    }

    fn content_geom(win: &Window) -> (bool, usize, usize, usize, usize, usize, usize, usize) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let use_sidebar = cw >= 460;
        let side_w = if use_sidebar { SETTINGS_SIDEBAR_W } else { 0usize };
        let px = ox + side_w + 12;
        let py = oy + if use_sidebar { 10 } else { 36 };
        let pw = cw.saturating_sub(side_w + 28);
        (use_sidebar, ox, oy, cw, ch, px, py.min(oy + ch), pw)
    }
}

impl SettingsApp {
    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        just_pressed: bool,
    ) -> Option<SettingsAction> {
        if !just_pressed {
            return None;
        }
        let (use_sidebar, ox, oy, cw, ch, px, py, pw) = Self::content_geom(win);
        if cw < 160 {
            return None;
        }

        // Sidebar Search Box hit test
        if use_sidebar
            && mx >= ox + 8
            && mx < ox + SETTINGS_SIDEBAR_W.saturating_sub(8)
            && my >= oy + 10
            && my < oy + 32
        {
            if !self.search_query.is_empty() && mx >= ox + SETTINGS_SIDEBAR_W.saturating_sub(24) {
                self.search_query.clear();
                self.edit_focus = SettingsEditFocus::None;
            } else {
                self.edit_focus = SettingsEditFocus::Search;
            }
            return Some(SettingsAction::Redraw);
        }

        // Category navigation (Left Sidebar with 7 Sequoia Rows or Top Tab Strip)
        if use_sidebar {
            let max_y = oy + SETTINGS_SIDEBAR_ROW_Y0 + SETTINGS_TAB_COUNT * SETTINGS_SIDEBAR_ROW_STEP;
            if mx >= ox + 8
                && mx < ox + SETTINGS_SIDEBAR_W.saturating_sub(8)
                && my >= oy + SETTINGS_SIDEBAR_ROW_Y0
                && my < max_y
            {
                let idx = ((my - (oy + SETTINGS_SIDEBAR_ROW_Y0)) / SETTINGS_SIDEBAR_ROW_STEP)
                    .min(SETTINGS_TAB_COUNT - 1) as u8;
                self.edit_focus = SettingsEditFocus::None;
                if self.tab != idx {
                    self.tab = idx;
                    self.scroll_y = 0;
                    return Some(SettingsAction::Redraw);
                }
                return None;
            }
        } else if my >= oy + 6 && my < oy + 28 && mx >= ox + 8 && mx < ox + cw - 8 {
            let tw = (cw.saturating_sub(16) / SETTINGS_TAB_COUNT).max(1);
            let idx = ((mx - (ox + 8)) / tw).min(SETTINGS_TAB_COUNT - 1) as u8;
            self.edit_focus = SettingsEditFocus::None;
            if self.tab != idx {
                self.tab = idx;
                self.scroll_y = 0;
                return Some(SettingsAction::Redraw);
            }
            return None;
        }

        // Right-edge overlay vertical scrollbar click/scrub
        let pane_h = (oy + ch).saturating_sub(py + 6);
        let content_h = Self::tab_content_height(self.tab);
        let max_s = content_h.saturating_sub(pane_h);
        self.max_scroll.set(max_s);
        let cur_scroll = self.scroll_y.min(max_s);
        if mx >= ox + cw.saturating_sub(12) && mx < ox + cw && my >= py && my < py + pane_h {
            if let Some(ns) = scrollbar_click_to_offset(my, py, pane_h, pane_h.max(1), content_h) {
                self.scroll_y = ns.min(max_s);
                return Some(SettingsAction::Redraw);
            }
        }

        if mx < px || mx >= px + pw || my < py {
            if self.edit_focus != SettingsEditFocus::None {
                self.edit_focus = SettingsEditFocus::None;
                return Some(SettingsAction::Redraw);
            }
            return None;
        }

        let ly = (my - py) + cur_scroll;
        let prev_focus = self.edit_focus;
        self.edit_focus = SettingsEditFocus::None;

        match self.tab {
            0 => {
                // Tab 0: Display & Wallpaper Gallery Pro
                // 1. Hero Active Wallpaper Preview Fit Mode pill
                let (fit_x, fit_rel_y, fit_w, fit_h) = Self::display_hero_fit_rect(px, pw);
                if fit_w >= 24 && mx >= fit_x && mx < fit_x + fit_w && ly >= fit_rel_y && ly < fit_rel_y + fit_h {
                    return Some(SettingsAction::CycleWallpaperFit);
                }

                // 2. Tall Rounded Studio Wallpaper Gallery cards
                for (idx, &preset) in wallpaper::PRESETS.iter().enumerate() {
                    let (x0, y0, card_w, card_h) = Self::display_gallery_card_rect(px, pw, idx);
                    if mx >= x0 && mx < x0 + card_w && ly >= y0 && ly < y0 + card_h {
                        self.selected_4k_alias = preset == "4k";
                        return Some(SettingsAction::SetWallpaper(preset));
                    }
                }

                // 3. Brightness slider row
                if ly >= SETTINGS_DISP_BRIGHT_Y && ly < SETTINGS_DISP_BRIGHT_Y + SETTINGS_DISP_ROW_H {
                    let (bar_x, bar_w) = Self::display_brightness_bar_rect(px, pw);
                    if mx >= bar_x && mx < bar_x + bar_w {
                        self.active_slider = Some(0);
                        let rel = mx.saturating_sub(bar_x).min(bar_w);
                        let pct = (40 + ((rel * 60) / bar_w)).clamp(40, 100) as u8;
                        return Some(SettingsAction::SetBrightness(pct));
                    }
                }

                // 4. Night Shift (Warm Display) toggle row
                if ly >= SETTINGS_DISP_NIGHTSHIFT_Y && ly < SETTINGS_DISP_NIGHTSHIFT_Y + SETTINGS_DISP_ROW_H {
                    self.night_shift_on = !self.night_shift_on;
                    return Some(SettingsAction::ToggleNightShift);
                }

                // 5. Focus / Do Not Disturb toggle row
                if ly >= SETTINGS_DISP_FOCUS_Y && ly < SETTINGS_DISP_FOCUS_Y + SETTINGS_DISP_ROW_H {
                    self.focus_dnd_on = !self.focus_dnd_on;
                    return Some(SettingsAction::ToggleFocusDnd);
                }

                // 6. Appearance Theme Swatches & Auto-Detect
                let th_gap = 6usize;
                let th_w = (pw.saturating_sub(th_gap * 4) / 5).clamp(48, 82);
                if ly >= SETTINGS_DISP_THEME_Y && ly < SETTINGS_DISP_THEME_Y + SETTINGS_DISP_THEME_H {
                    let themes = [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber];
                    for (idx, &th) in themes.iter().enumerate() {
                        let x0 = px + idx * (th_w + th_gap);
                        if mx >= x0 && mx < x0 + th_w {
                            return Some(SettingsAction::SetTheme(th));
                        }
                    }
                    let auto_x = px + 4 * (th_w + th_gap);
                    if mx >= auto_x && mx < px + pw {
                        return Some(SettingsAction::AutoDetectUi);
                    }
                }

                // 7. Apple Device Form-Factor Pills
                let ui_gap = 5usize;
                let ui_pill_w = (pw.saturating_sub(ui_gap * 5) / UiPluginId::ALL.len()).clamp(42, 68);
                if ly >= SETTINGS_DISP_FORM_Y && ly < SETTINGS_DISP_FORM_Y + SETTINGS_DISP_FORM_H {
                    for (idx, &plugin_id) in UiPluginId::ALL.iter().enumerate() {
                        let x0 = px + idx * (ui_pill_w + ui_gap);
                        if mx >= x0 && mx < x0 + ui_pill_w {
                            return Some(SettingsAction::SetUiPlugin(plugin_id));
                        }
                    }
                }

                // 8. Hot Corners Interactive 4-Corner Pill Matrix (`TL`, `TR`, `BL`, `BR`)
                for idx in 0..4usize {
                    let (hx, hry, hw, hh) = Self::display_hot_corner_rect(px, pw, idx);
                    if mx >= hx && mx < hx + hw && ly >= hry && ly < hry + hh {
                        self.hot_corners[idx] = (self.hot_corners[idx] + 1) % 6;
                        return Some(SettingsAction::CycleHotCorner(idx));
                    }
                }
            }
            1 => {
                // Tab 1: General, Language, Touch Keyboard, Apple Continuity, Storage Tools & Accounts
                if ly >= 24 && ly < 52 {
                    return Some(SettingsAction::ToggleLocale);
                }
                if ly >= 60 && ly < 88 {
                    return Some(SettingsAction::ToggleVkb);
                }
                if ly >= 96 && ly < 124 {
                    return Some(SettingsAction::ToggleContinuity);
                }
                let ((du_x, du_ry, du_w, du_h), (tm_x, tm_ry, tm_w, tm_h)) =
                    Self::general_storage_tool_rects(px, pw);
                if mx >= du_x && mx < du_x + du_w && ly >= du_ry && ly < du_ry + du_h {
                    return Some(SettingsAction::OpenDiskUtility);
                }
                if mx >= tm_x && mx < tm_x + tm_w && ly >= tm_ry && ly < tm_ry + tm_h {
                    return Some(SettingsAction::OpenTimeMachine);
                }
            }
            2 => {
                // Tab 2: Sound (Intel HDA Volume / Mute / Test Chime / Pro Mixer) & Display Brightness
                if ly >= 28 && ly < 56 {
                    let bar_x = px + 56;
                    let bar_w = pw.saturating_sub(104).max(40);
                    if mx < bar_x {
                        return Some(SettingsAction::ToggleMute);
                    }
                    if mx >= bar_x && mx < bar_x + bar_w {
                        self.active_slider = Some(1);
                        let rel = mx.saturating_sub(bar_x).min(bar_w);
                        let pct = ((rel * 100) / bar_w).min(100) as u8;
                        return Some(SettingsAction::SetVolume(pct));
                    }
                }
                if ly >= 64 && ly < 90 && mx >= px && mx < px + 150 {
                    return Some(SettingsAction::PlayTestChime);
                }
                if ly >= 112 && ly < 140 {
                    let bar_x = px + 56;
                    let bar_w = pw.saturating_sub(104).max(40);
                    if mx >= bar_x && mx < bar_x + bar_w {
                        self.active_slider = Some(2);
                        let rel = mx.saturating_sub(bar_x).min(bar_w);
                        let pct = (40 + ((rel * 60) / bar_w)).clamp(40, 100) as u8;
                        return Some(SettingsAction::SetBrightness(pct));
                    }
                }
                let (mx_x, mx_ry, mx_w, mx_h) = Self::sound_mixer_btn_rect(px, pw);
                if mx >= mx_x && mx < mx_x + mx_w && ly >= mx_ry && ly < mx_ry + mx_h {
                    return Some(SettingsAction::OpenAudioMixer);
                }
            }
            3 => {
                // Tab 3: Bare-Metal Hardware, HTTP :8080, Inline Hostname/DNS & Renew DHCP
                if ly >= 122 && ly < 150 && mx >= px && mx < px + pw {
                    return Some(SettingsAction::ToggleHttpd);
                }
                let net_card_y = 168usize;
                // Row 1 inside Net Card: Hostname inline field (rel +8..+28)
                if ly >= net_card_y + 8 && ly < net_card_y + 28 && mx >= px + 8 && mx < px + pw - 8 {
                    let p = crate::prefs::get();
                    self.edit_focus = SettingsEditFocus::Hostname;
                    self.edit_buf = p.hostname;
                    return Some(SettingsAction::Redraw);
                }
                // Row 2 inside Net Card: DNS inline field (rel +34..+54)
                if ly >= net_card_y + 34 && ly < net_card_y + 54 && mx >= px + 8 && mx < px + pw - 8 {
                    let p = crate::prefs::get();
                    self.edit_focus = SettingsEditFocus::Dns;
                    self.edit_buf = if p.dns_ip == [0, 0, 0, 0] {
                        String::from("auto")
                    } else {
                        format!("{}.{}.{}.{}", p.dns_ip[0], p.dns_ip[1], p.dns_ip[2], p.dns_ip[3])
                    };
                    return Some(SettingsAction::Redraw);
                }
                // Row 3 inside Net Card: Auto-DHCP | MicroVM RAM | Renew DHCP
                let pill_y = net_card_y + 62;
                let pill_gap = 6usize;
                let pill_w = pw.saturating_sub(16 + pill_gap * 2) / 3;
                if pill_w >= 40 && ly >= pill_y && ly < pill_y + 24 {
                    let p1_x = px + 8;
                    let p2_x = p1_x + pill_w + pill_gap;
                    let p3_x = p2_x + pill_w + pill_gap;
                    if mx >= p1_x && mx < p1_x + pill_w {
                        return Some(SettingsAction::ToggleAutoDhcp);
                    }
                    if mx >= p2_x && mx < p2_x + pill_w {
                        return Some(SettingsAction::CycleMicroVmRam);
                    }
                    if mx >= p3_x && mx < p3_x + pill_w {
                        return Some(SettingsAction::RenewDhcp);
                    }
                }
            }
            4 => {
                // Tab 4: Privacy, Security & Software Update (A/B OTA Preflight + Slot Controls + Crash Recovery)
                let ota_card_y = 20usize;
                let ota_btn_y = ota_card_y + 82;
                let ota_btn_gap = 8usize;
                let ota_btn_w = ((pw.saturating_sub(20 + ota_btn_gap)) / 2).clamp(80, 146);
                if ly >= ota_btn_y && ly < ota_btn_y + 24 {
                    let b1_x = px + 10;
                    let b2_x = b1_x + ota_btn_w + ota_btn_gap;
                    if mx >= b1_x && mx < b1_x + ota_btn_w {
                        return Some(SettingsAction::OtaConfirmSlot);
                    }
                    if mx >= b2_x && mx < b2_x + ota_btn_w {
                        return Some(SettingsAction::OtaRollback);
                    }
                }
                let crash_card_y = 160usize;
                let clear_btn_x = px + 10;
                let clear_btn_y = crash_card_y + 58;
                let clear_btn_w = 156usize.min(pw.saturating_sub(20));
                if crate::arch::crash::status().has_dump
                    && mx >= clear_btn_x
                    && mx < clear_btn_x + clear_btn_w
                    && ly >= clear_btn_y
                    && ly < clear_btn_y + 22
                {
                    if crate::arch::crash::clear_dump() {
                        self.health_notice = Some(String::from("Crash dump cleared (/disk/crash/last.dmp)"));
                    } else {
                        self.health_notice = Some(String::from("No crash dump remained to clear"));
                    }
                    return Some(SettingsAction::Redraw);
                }
            }
            5 => {
                // Tab 5: Appearance & Theme Quick Controls
                let th_gap = 6usize;
                let th_w = (pw.saturating_sub(th_gap * 4) / 5).clamp(48, 82);
                if ly >= 44 && ly < 70 {
                    let themes = [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber];
                    for (idx, &th) in themes.iter().enumerate() {
                        let x0 = px + idx * (th_w + th_gap);
                        if mx >= x0 && mx < x0 + th_w {
                            return Some(SettingsAction::SetTheme(th));
                        }
                    }
                    let auto_x = px + 4 * (th_w + th_gap);
                    if mx >= auto_x && mx < px + pw {
                        return Some(SettingsAction::AutoDetectUi);
                    }
                }
                let ui_gap = 5usize;
                let ui_pill_w = (pw.saturating_sub(ui_gap * 5) / UiPluginId::ALL.len()).clamp(42, 68);
                if ly >= 96 && ly < 120 {
                    for (idx, &plugin_id) in UiPluginId::ALL.iter().enumerate() {
                        let x0 = px + idx * (ui_pill_w + ui_gap);
                        if mx >= x0 && mx < x0 + ui_pill_w {
                            return Some(SettingsAction::SetUiPlugin(plugin_id));
                        }
                    }
                }
                if ly >= 134 && ly < 164 {
                    self.night_shift_on = !self.night_shift_on;
                    return Some(SettingsAction::ToggleNightShift);
                }
                if ly >= 170 && ly < 200 {
                    self.focus_dnd_on = !self.focus_dnd_on;
                    return Some(SettingsAction::ToggleFocusDnd);
                }
            }
            _ => {
                // Tab 6: Power, System & Developer Toolchain
                if ly >= 250 && ly < 278 {
                    let gap = 8usize;
                    let left_w = pw.saturating_sub(gap) / 2;
                    if mx >= px && mx < px + left_w {
                        return Some(SettingsAction::OpenDiskUtility);
                    }
                    if mx >= px + left_w + gap && mx < px + pw {
                        return Some(SettingsAction::OpenTimeMachine);
                    }
                }
            }
        }
        if prev_focus != SettingsEditFocus::None {
            return Some(SettingsAction::Redraw);
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &self,
        fb: &mut Framebuffer,
        win: &Window,
        active_ui: UiPluginId,
        active_theme: Theme,
        pal: ThemePalette,
        brightness_pct: u8,
        vkb_open: bool,
        continuity_on: bool,
    ) {
        let (use_sidebar, ox, oy, cw, ch, px, py, pw) = Self::content_geom(win);
        if cw < 160 || ch < 140 {
            return;
        }
        let is_light = active_theme == Theme::Light;
        let side_bg = if is_light {
            Color::rgb(232, 236, 244)
        } else {
            Color::rgb(26, 30, 42)
        };
        let card_bg = if is_light {
            Color::rgb(248, 250, 255)
        } else {
            Color::rgb(34, 40, 56)
        };
        let field_bg = if is_light { color::WHITE } else { pal.term_bg };

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);

        if use_sidebar {
            let row_w = SETTINGS_SIDEBAR_W.saturating_sub(16);
            fb.fill_rect(ox, oy, SETTINGS_SIDEBAR_W, ch, side_bg);
            fb.fill_rect(ox + SETTINGS_SIDEBAR_W, oy, 1, ch, pal.win_border);

            // Sidebar Search Box
            let s_focused = self.edit_focus == SettingsEditFocus::Search;
            fb.fill_rounded_rect(ox + 8, oy + 10, row_w, 22, 7, field_bg);
            fb.draw_rounded_rect_outline(
                ox + 8,
                oy + 10,
                row_w,
                22,
                7,
                if s_focused { pal.accent } else { pal.win_border },
            );
            if s_focused {
                fb.draw_focus_ring_aa(ox + 8, oy + 10, row_w, 22, 7, pal.accent);
            }
            icons::draw_search_icon(fb, ox + 13, oy + 15, pal.text_muted);
            if self.search_query.is_empty() && !s_focused {
                ttf::draw_str(
                    fb,
                    ox + 28,
                    oy + 15,
                    i18n::tr("Search", "搜索"),
                    11,
                    pal.text_muted,
                    row_w.saturating_sub(24),
                );
            } else {
                let s_disp = if s_focused {
                    format!("{}_", self.search_query)
                } else {
                    self.search_query.clone()
                };
                ttf::draw_str(
                    fb,
                    ox + 28,
                    oy + 15,
                    &s_disp,
                    11,
                    pal.text_primary,
                    row_w.saturating_sub(36),
                );
                if !self.search_query.is_empty() {
                    fb.draw_str(ox + SETTINGS_SIDEBAR_W.saturating_sub(20), oy + 17, "x", pal.text_muted, None);
                }
            }

            // macOS Sequoia Settings Sidebar Rows with Authentic 20x20 Colored Rounded-Square SF Badges
            for (i, entry) in SETTINGS_SIDEBAR_ENTRIES.iter().enumerate() {
                let ry = oy + SETTINGS_SIDEBAR_ROW_Y0 + i * SETTINGS_SIDEBAR_ROW_STEP;
                if ry + SETTINGS_SIDEBAR_ROW_H + 24 > oy + ch {
                    break;
                }
                let sel = self.tab as usize == i;
                let matched = Self::tab_matches_search(i as u8, &self.search_query);
                let hov = !sel && self.is_hovered(ox + 8, ry, row_w, SETTINGS_SIDEBAR_ROW_H);
                if sel {
                    let sel_bg = if is_light {
                        pal.accent
                    } else {
                        pal.accent.blend(Color::rgb(56, 70, 100), 48)
                    };
                    fb.fill_rounded_rect_alpha(ox + 8, ry, row_w, SETTINGS_SIDEBAR_ROW_H, 6, sel_bg, 232);
                    if row_w > 12 {
                        fb.fill_rect_alpha(
                            ox + 14,
                            ry + 1,
                            row_w - 12,
                            1,
                            color::WHITE,
                            if is_light { 92 } else { 62 },
                        );
                    }
                    fb.draw_rounded_rect_outline_alpha(
                        ox + 8,
                        ry,
                        row_w,
                        SETTINGS_SIDEBAR_ROW_H,
                        6,
                        color::WHITE,
                        56,
                    );
                } else if hov {
                    fb.fill_rounded_rect_alpha(
                        ox + 8,
                        ry,
                        row_w,
                        SETTINGS_SIDEBAR_ROW_H,
                        6,
                        if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                        if is_light { 18 } else { 22 },
                    );
                }
                draw_sequoia_settings_badge(fb, ox + 11, ry + 3, entry.badge_color, entry.icon);
                let fg = if sel {
                    color::WHITE
                } else if matched {
                    pal.text_primary
                } else {
                    pal.text_muted
                };
                let lbl = if i18n::is_zh() { entry.label_zh } else { entry.label_en };
                ttf::draw_str(fb, ox + 36, ry + 6, lbl, 12, fg, row_w.saturating_sub(32));
            }
            fb.draw_str_clipped(
                ox + 14,
                oy + ch.saturating_sub(22),
                SETTINGS_SIDEBAR_W.saturating_sub(20),
                "WMOS v92.0.0",
                pal.text_muted,
                None,
            );
        } else {
            let tw = (cw.saturating_sub(16) / SETTINGS_TAB_COUNT).max(1);
            for (i, entry) in SETTINGS_SIDEBAR_ENTRIES.iter().enumerate() {
                let tx = ox + 8 + i * tw;
                let sel = self.tab as usize == i;
                let hov = !sel && self.is_hovered(tx + 2, oy + 6, tw.saturating_sub(4), 22);
                fb.fill_rounded_rect(
                    tx + 2,
                    oy + 6,
                    tw.saturating_sub(4),
                    22,
                    6,
                    if sel { pal.accent } else if hov { pal.surface_alt.lighten(18) } else { pal.surface_alt },
                );
                let lbl = if i18n::is_zh() { entry.compact_zh } else { entry.compact_en };
                draw_ttf_centered(
                    fb,
                    tx + 2,
                    oy + 6,
                    tw.saturating_sub(4),
                    22,
                    lbl,
                    10,
                    if sel { color::WHITE } else { pal.text_primary },
                );
            }
            fb.draw_hline(ox, oy + 32, cw, pal.win_border);
        }

        // Scrollable Right Content Pane
        let pane_h = (oy + ch).saturating_sub(py + 6);
        let content_h = Self::tab_content_height(self.tab);
        let max_s = content_h.saturating_sub(pane_h);
        self.max_scroll.set(max_s);
        let scroll = self.scroll_y.min(max_s);
        let clip_bot = oy + ch.saturating_sub(4);

        let vis_y = |rel_y: usize, h: usize| -> Option<usize> {
            if rel_y < scroll {
                return None;
            }
            let y = py + (rel_y - scroll);
            if y + h <= clip_bot {
                Some(y)
            } else {
                None
            }
        };

        match self.tab {
            0 => {
                // Tab 0: Display & Wallpaper Gallery Pro
                let wp_info = wallpaper::info();

                // 1. Hero Active Wallpaper Preview Card (16:10 rounded preview + TrueType metadata + Fit pill)
                if let Some(hero_y) = vis_y(SETTINGS_DISP_HERO_Y, SETTINGS_DISP_HERO_H) {
                    fb.fill_rounded_rect(px, hero_y, pw, SETTINGS_DISP_HERO_H, 10, card_bg);
                    if pw > 16 {
                        fb.fill_rect_alpha(px + 8, hero_y + 1, pw - 16, 1, color::WHITE, if is_light { 120 } else { 34 });
                    }
                    fb.draw_rounded_rect_outline_alpha(
                        px,
                        hero_y,
                        pw,
                        SETTINGS_DISP_HERO_H,
                        10,
                        pal.win_border,
                        if is_light { 190 } else { 150 },
                    );

                    let (tx, ty, tw, th) = Self::display_hero_thumb_rect(px, pw, hero_y);
                    let drawn_img = wallpaper::render_thumbnail(fb, tx, ty, tw, th);
                    if !drawn_img {
                        fb.fill_rounded_gradient_v(
                            tx,
                            ty,
                            tw,
                            th,
                            8,
                            Color::rgb(26, 40, 82),
                            Color::rgb(82, 46, 114),
                        );
                        fb.fill_rounded_rect_alpha(
                            tx + 6,
                            ty + th / 2,
                            tw.saturating_sub(12),
                            th / 3,
                            6,
                            Color::rgb(52, 168, 224),
                            44,
                        );
                    }
                    round_clip_rect_aa(fb, tx, ty, tw, th, 8, card_bg);
                    if tw > 16 {
                        fb.fill_rect_alpha(tx + 8, ty + 1, tw - 16, 1, color::WHITE, 78);
                    }
                    fb.draw_rounded_rect_outline_alpha(
                        tx,
                        ty,
                        tw,
                        th,
                        8,
                        color::WHITE,
                        if is_light { 165 } else { 96 },
                    );
                    fb.draw_rounded_rect_outline_alpha(
                        tx.saturating_sub(1),
                        ty.saturating_sub(1),
                        tw + 2,
                        th + 2,
                        9,
                        pal.win_border,
                        120,
                    );

                    let info_x = tx + tw + 12;
                    let info_w = (px + pw).saturating_sub(info_x + 8);
                    if info_w >= 48 {
                        ttf::draw_str(
                            fb,
                            info_x,
                            hero_y + 9,
                            i18n::tr("Active Wallpaper", "当前桌面壁纸"),
                            10,
                            pal.text_muted,
                            info_w,
                        );
                        let wp_name = Self::wallpaper_display_name(&wp_info);
                        ttf::draw_str(fb, info_x, hero_y + 23, &wp_name, 13, pal.text_primary, info_w);
                        let res_meta = if wp_info.is_image {
                            format!(
                                "{}x{} · {}",
                                wp_info.src_width.max(wp_info.width),
                                wp_info.src_height.max(wp_info.height),
                                wp_info.format
                            )
                        } else {
                            format!("{}x{} · Mesh", fb.width(), fb.height())
                        };
                        ttf::draw_str(fb, info_x, hero_y + 40, &res_meta, 11, pal.accent_bright, info_w);

                        let (fit_x, fit_rel_y, fit_w, fit_h) = Self::display_hero_fit_rect(px, pw);
                        let fit_y = hero_y + (fit_rel_y - SETTINGS_DISP_HERO_Y);
                        if fit_w >= 24 {
                            let fit_hov = self.is_hovered(fit_x, fit_y, fit_w, fit_h);
                            let fit_bg = if fit_hov {
                                pal.accent
                            } else if is_light {
                                Color::rgb(232, 237, 246)
                            } else {
                                Color::rgb(46, 54, 74)
                            };
                            fb.fill_rounded_rect(fit_x, fit_y, fit_w, fit_h, 9, fit_bg);
                            fb.draw_rounded_rect_outline_alpha(
                                fit_x,
                                fit_y,
                                fit_w,
                                fit_h,
                                9,
                                if fit_hov { color::WHITE } else { pal.win_border },
                                if fit_hov { 140 } else { 170 },
                            );
                            let fit_lbl = format!("{}: {}", i18n::tr("Fit", "适配"), wp_info.fit.label());
                            draw_ttf_centered(
                                fb,
                                fit_x,
                                fit_y,
                                fit_w,
                                fit_h,
                                &fit_lbl,
                                11,
                                if fit_hov { color::WHITE } else { pal.text_primary },
                            );
                        }
                    }
                }

                // 2. Tall Rounded Studio Photo Gallery (48px tall rounded r=8 cards)
                if let Some(y) = vis_y(SETTINGS_DISP_GALLERY_HDR_Y, 14) {
                    ttf::draw_str(
                        fb,
                        px,
                        y,
                        i18n::tr("Studio Wallpaper Gallery", "工作室相片壁纸图库"),
                        11,
                        pal.text_primary,
                        pw,
                    );
                }
                const WP_GALLERY_LABELS: [&str; 8] = [
                    "Sequoia",
                    "Sonoma",
                    "Aurora",
                    "Ocean",
                    "Alpine",
                    "Silk",
                    "4K Master",
                    "Mesh",
                ];
                for (idx, &preset) in wallpaper::PRESETS.iter().enumerate() {
                    let (x0, rel_y, card_w, card_h) = Self::display_gallery_card_rect(px, pw, idx);
                    if let Some(y0) = vis_y(rel_y, card_h) {
                        let sel = Self::wallpaper_preset_matches(
                            preset,
                            &wp_info,
                            self.selected_4k_alias,
                        );
                        let hov = !sel && self.is_hovered(x0, y0, card_w, card_h);

                        wallpaper::render_preset_swatch(fb, preset, x0, y0, card_w, card_h);
                        round_clip_rect_aa(fb, x0, y0, card_w, card_h, 8, pal.win_bg);

                        if card_w > 16 {
                            fb.fill_rect_alpha(x0 + 8, y0 + 1, card_w - 16, 1, color::WHITE, 58);
                        }

                        // Clean semi-transparent bottom caption pill in TrueType
                        let pill_h = 15usize;
                        let pill_x = x0 + 3;
                        let pill_w = card_w.saturating_sub(6);
                        let pill_y = y0 + card_h.saturating_sub(pill_h + 2);
                        fb.fill_rounded_rect_alpha(
                            pill_x,
                            pill_y,
                            pill_w,
                            pill_h,
                            6,
                            Color::rgb(10, 14, 24),
                            166,
                        );
                        fb.draw_rounded_rect_outline_alpha(
                            pill_x,
                            pill_y,
                            pill_w,
                            pill_h,
                            6,
                            color::WHITE,
                            34,
                        );
                        draw_ttf_centered_shadowed(
                            fb,
                            pill_x,
                            pill_y,
                            pill_w,
                            pill_h,
                            WP_GALLERY_LABELS[idx],
                            10,
                            color::WHITE,
                            128,
                        );

                        if sel {
                            fb.draw_focus_ring_aa(x0, y0, card_w, card_h, 8, pal.accent);
                            fb.draw_rounded_rect_outline(x0, y0, card_w, card_h, 8, pal.accent);
                            // Top-right circular Apple blue checkmark badge
                            let badge_cx = x0 + card_w.saturating_sub(10);
                            let badge_cy = y0 + 10;
                            fb.draw_circle_aa_alpha(
                                badge_cx as isize * 2,
                                (badge_cy + 1) as isize * 2,
                                15,
                                Color::rgb(0, 0, 0),
                                84,
                            );
                            fb.draw_circle_aa(
                                badge_cx as isize * 2,
                                badge_cy as isize * 2,
                                14,
                                Color::rgb(10, 132, 255),
                            );
                            fb.draw_ring_aa(
                                badge_cx as isize * 2,
                                badge_cy as isize * 2,
                                14,
                                12,
                                color::WHITE,
                                230,
                            );
                            icons::draw_check_icon_aa(
                                fb,
                                badge_cx.saturating_sub(5),
                                badge_cy.saturating_sub(5),
                                10,
                                color::WHITE,
                            );
                        } else if hov {
                            fb.draw_rounded_rect_outline_alpha(
                                x0.saturating_sub(1),
                                y0.saturating_sub(1),
                                card_w + 2,
                                card_h + 2,
                                9,
                                pal.accent_bright,
                                148,
                            );
                            fb.draw_rounded_rect_outline_alpha(
                                x0,
                                y0,
                                card_w,
                                card_h,
                                8,
                                color::WHITE,
                                196,
                            );
                        } else {
                            fb.draw_rounded_rect_outline_alpha(
                                x0,
                                y0,
                                card_w,
                                card_h,
                                8,
                                pal.win_border,
                                175,
                            );
                        }
                    }
                }

                // 3. Display Experience Controls (Brightness + Night Shift + Focus / Do Not Disturb)
                if let Some(y) = vis_y(SETTINGS_DISP_EXP_HDR_Y, 14) {
                    ttf::draw_str(
                        fb,
                        px,
                        y,
                        i18n::tr("Display & Focus", "显示与专注体验"),
                        11,
                        pal.text_primary,
                        pw,
                    );
                }
                if let Some(br_y) = vis_y(SETTINGS_DISP_BRIGHT_Y, SETTINGS_DISP_ROW_H) {
                    let (bar_x, bar_w) = Self::display_brightness_bar_rect(px, pw);
                    let row_hov = self.active_slider == Some(0) || self.is_hovered(px, br_y, pw, SETTINGS_DISP_ROW_H);
                    let lum_hov = self.active_slider == Some(0) || self.is_hovered(bar_x, br_y, bar_w, SETTINGS_DISP_ROW_H);
                    fb.fill_rounded_rect(
                        px,
                        br_y,
                        pw,
                        SETTINGS_DISP_ROW_H,
                        8,
                        if row_hov { card_bg.lighten(8) } else { card_bg },
                    );
                    fb.draw_rounded_rect_outline(
                        px,
                        br_y,
                        pw,
                        SETTINGS_DISP_ROW_H,
                        8,
                        if lum_hov { pal.accent } else { pal.win_border },
                    );
                    ttf::draw_str(
                        fb,
                        px + 10,
                        br_y + 8,
                        i18n::tr("Brightness", "屏幕亮度"),
                        12,
                        pal.text_primary,
                        74,
                    );
                    let lum_norm = (((brightness_pct.clamp(40, 100) - 40) as usize * 100) / 60).min(100) as u8;
                    fb.draw_apple_slider(
                        bar_x,
                        br_y + 8,
                        bar_w,
                        lum_norm,
                        Color::rgb(250, 198, 24),
                        lum_hov,
                        !is_light,
                    );
                    let bp = format!("{}%", brightness_pct);
                    ttf::draw_str(
                        fb,
                        bar_x + bar_w + 8,
                        br_y + 8,
                        &bp,
                        11,
                        pal.text_primary,
                        38,
                    );
                }
                if let Some(ns_y) = vis_y(SETTINGS_DISP_NIGHTSHIFT_Y, SETTINGS_DISP_ROW_H) {
                    let hov = self.is_hovered(px, ns_y, pw, SETTINGS_DISP_ROW_H);
                    fb.fill_rounded_rect(
                        px,
                        ns_y,
                        pw,
                        SETTINGS_DISP_ROW_H,
                        8,
                        if hov { card_bg.lighten(10) } else { card_bg },
                    );
                    fb.draw_rounded_rect_outline(
                        px,
                        ns_y,
                        pw,
                        SETTINGS_DISP_ROW_H,
                        8,
                        if hov { pal.accent } else { pal.win_border },
                    );
                    let badge_bg = if self.night_shift_on {
                        Color::rgb(255, 149, 0)
                    } else if is_light {
                        Color::rgb(214, 174, 112)
                    } else {
                        Color::rgb(96, 74, 46)
                    };
                    fb.fill_rounded_rect(px + 8, ns_y + 5, 20, 20, 6, badge_bg);
                    icons::draw_nightshift_icon_aa(fb, px + 11, ns_y + 8, 14, color::WHITE);
                    ttf::draw_str(
                        fb,
                        px + 35,
                        ns_y + 8,
                        i18n::tr("Night Shift (Warm Display)", "夜览模式 (暖色调护眼)"),
                        12,
                        pal.text_primary,
                        pw.saturating_sub(86),
                    );
                    fb.draw_apple_toggle(
                        px + pw.saturating_sub(44),
                        ns_y + 5,
                        self.night_shift_on,
                        hov,
                        !is_light,
                    );
                }
                if let Some(dnd_y) = vis_y(SETTINGS_DISP_FOCUS_Y, SETTINGS_DISP_ROW_H) {
                    let hov = self.is_hovered(px, dnd_y, pw, SETTINGS_DISP_ROW_H);
                    fb.fill_rounded_rect(
                        px,
                        dnd_y,
                        pw,
                        SETTINGS_DISP_ROW_H,
                        8,
                        if hov { card_bg.lighten(10) } else { card_bg },
                    );
                    fb.draw_rounded_rect_outline(
                        px,
                        dnd_y,
                        pw,
                        SETTINGS_DISP_ROW_H,
                        8,
                        if hov { pal.accent } else { pal.win_border },
                    );
                    let badge_bg = if self.focus_dnd_on {
                        Color::rgb(94, 92, 230)
                    } else if is_light {
                        Color::rgb(154, 152, 212)
                    } else {
                        Color::rgb(64, 62, 116)
                    };
                    fb.fill_rounded_rect(px + 8, dnd_y + 5, 20, 20, 6, badge_bg);
                    icons::draw_moon_icon_aa(fb, px + 11, dnd_y + 8, 14, color::WHITE);
                    ttf::draw_str(
                        fb,
                        px + 35,
                        dnd_y + 8,
                        i18n::tr("Focus / Do Not Disturb", "专注模式 / 勿扰"),
                        12,
                        pal.text_primary,
                        pw.saturating_sub(86),
                    );
                    fb.draw_apple_toggle(
                        px + pw.saturating_sub(44),
                        dnd_y + 5,
                        self.focus_dnd_on,
                        hov,
                        !is_light,
                    );
                }

                // 4. Appearance Theme Swatches (F3) & Auto-Detect
                if let Some(y) = vis_y(SETTINGS_DISP_THEME_HDR_Y, 14) {
                    ttf::draw_str(
                        fb,
                        px,
                        y,
                        i18n::tr("Appearance Theme (F3) & Auto-Detect", "外观主题 (F3) 与分辨率自动适配"),
                        11,
                        pal.text_primary,
                        pw,
                    );
                }
                if let Some(th_y) = vis_y(SETTINGS_DISP_THEME_Y, SETTINGS_DISP_THEME_H) {
                    let th_gap = 6usize;
                    let th_w = (pw.saturating_sub(th_gap * 4) / 5).clamp(48, 82);
                    let themes = [
                        (Theme::Dark, Color::rgb(32, 38, 54)),
                        (Theme::Light, Color::rgb(242, 246, 254)),
                        (Theme::Ocean, Color::rgb(24, 112, 178)),
                        (Theme::Amber, Color::rgb(232, 148, 30)),
                    ];
                    for (idx, &(th, dot_col)) in themes.iter().enumerate() {
                        let x0 = px + idx * (th_w + th_gap);
                        let sel = th == active_theme;
                        let hov = !sel && self.is_hovered(x0, th_y, th_w, SETTINGS_DISP_THEME_H);
                        let chip_bg = if sel {
                            pal.accent
                        } else if hov {
                            card_bg.lighten(12)
                        } else {
                            card_bg
                        };
                        fb.fill_rounded_rect(x0, th_y, th_w, SETTINGS_DISP_THEME_H, 7, chip_bg);
                        fb.draw_rounded_rect_outline(
                            x0,
                            th_y,
                            th_w,
                            SETTINGS_DISP_THEME_H,
                            7,
                            if sel { pal.accent } else if hov { pal.accent_bright } else { pal.win_border },
                        );
                        if sel {
                            fb.draw_focus_ring_aa(x0, th_y, th_w, SETTINGS_DISP_THEME_H, 7, pal.accent);
                        }
                        if th_w >= 54 {
                            let dot_cx = (x0 + 10) as isize * 2;
                            let dot_cy = (th_y + SETTINGS_DISP_THEME_H / 2) as isize * 2;
                            fb.draw_circle_aa(dot_cx, dot_cy, 8, dot_col);
                            fb.draw_ring_aa(dot_cx, dot_cy, 8, 6, color::WHITE, 180);
                            draw_ttf_centered(
                                fb,
                                x0 + 15,
                                th_y,
                                th_w.saturating_sub(17),
                                SETTINGS_DISP_THEME_H,
                                th.name(),
                                11,
                                if sel { color::WHITE } else { pal.text_primary },
                            );
                        } else {
                            draw_ttf_centered(
                                fb,
                                x0,
                                th_y,
                                th_w,
                                SETTINGS_DISP_THEME_H,
                                th.name(),
                                11,
                                if sel { color::WHITE } else { pal.text_primary },
                            );
                        }
                    }
                    let auto_x = px + 4 * (th_w + th_gap);
                    let auto_w = (px + pw).saturating_sub(auto_x);
                    if auto_w >= 36 {
                        let auto_hov = self.is_hovered(auto_x, th_y, auto_w, SETTINGS_DISP_THEME_H);
                        let auto_bg = if auto_hov {
                            Color::rgb(34, 174, 112)
                        } else {
                            Color::rgb(26, 152, 96)
                        };
                        fb.fill_rounded_rect(auto_x, th_y, auto_w, SETTINGS_DISP_THEME_H, 7, auto_bg);
                        draw_ttf_centered(
                            fb,
                            auto_x,
                            th_y,
                            auto_w,
                            SETTINGS_DISP_THEME_H,
                            i18n::tr("Auto", "自动"),
                            11,
                            color::WHITE,
                        );
                    }
                }

                // 5. Apple Device Form-Factor (F2)
                if let Some(y) = vis_y(SETTINGS_DISP_FORM_HDR_Y, 14) {
                    ttf::draw_str(
                        fb,
                        px,
                        y,
                        i18n::tr("Apple Device Form-Factor (F2)", "苹果三端形态与外壳 (F2)"),
                        11,
                        pal.text_primary,
                        pw,
                    );
                }
                if let Some(y) = vis_y(SETTINGS_DISP_FORM_Y, SETTINGS_DISP_FORM_H) {
                    let ui_gap = 5usize;
                    let ui_pill_w = (pw.saturating_sub(ui_gap * 5) / UiPluginId::ALL.len()).clamp(42, 68);
                    let ui_labels = ["macOS", "iPadOS", "iOS 18", "Classic", "TTY", "Kiosk"];
                    for (idx, &pid) in UiPluginId::ALL.iter().enumerate() {
                        let x0 = px + idx * (ui_pill_w + ui_gap);
                        if x0 + ui_pill_w > px + pw + 2 {
                            break;
                        }
                        let sel = pid == active_ui;
                        let hov = !sel && self.is_hovered(x0, y, ui_pill_w, SETTINGS_DISP_FORM_H);
                        let bg = if sel {
                            pal.accent
                        } else if hov {
                            card_bg.lighten(12)
                        } else {
                            card_bg
                        };
                        fb.fill_rounded_rect(x0, y, ui_pill_w, SETTINGS_DISP_FORM_H, 7, bg);
                        fb.draw_rounded_rect_outline(
                            x0,
                            y,
                            ui_pill_w,
                            SETTINGS_DISP_FORM_H,
                            7,
                            if sel { pal.accent } else if hov { pal.accent_bright } else { pal.win_border },
                        );
                        draw_ttf_centered(
                            fb,
                            x0,
                            y,
                            ui_pill_w,
                            SETTINGS_DISP_FORM_H,
                            ui_labels[idx],
                            11,
                            if sel { color::WHITE } else { pal.text_primary },
                        );
                    }
                }

                // 6. Hot Corners Interactive 4-Corner Pill Matrix (`TL`, `TR`, `BL`, `BR`)
                if let Some(y) = vis_y(SETTINGS_DISP_HOTCORNER_HDR_Y, 14) {
                    ttf::draw_str(
                        fb,
                        px,
                        y,
                        i18n::tr("Hot Corners (Click Corner to Cycle Action)", "触发角 (点击屏幕四角切换快捷操作)"),
                        11,
                        pal.text_primary,
                        pw,
                    );
                }
                if let Some(hc_y) = vis_y(SETTINGS_DISP_HOTCORNER_Y, SETTINGS_DISP_HOTCORNER_H) {
                    fb.fill_rounded_rect(px, hc_y, pw, SETTINGS_DISP_HOTCORNER_H, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, hc_y, pw, SETTINGS_DISP_HOTCORNER_H, 8, pal.win_border);
                    const CORNER_TAGS: [&str; 4] = ["TL", "TR", "BL", "BR"];
                    for idx in 0..4usize {
                        let (hx, hry, hw, hh) = Self::display_hot_corner_rect(px, pw, idx);
                        let hy = hc_y + (hry - SETTINGS_DISP_HOTCORNER_Y);
                        let active = self.hot_corners[idx] % 6 != 0;
                        let hov = self.is_hovered(hx, hy, hw, hh);
                        let pill_bg = if hov {
                            pal.accent
                        } else if active {
                            if is_light {
                                Color::rgb(228, 238, 254)
                            } else {
                                Color::rgb(42, 54, 78)
                            }
                        } else if is_light {
                            Color::rgb(236, 240, 246)
                        } else {
                            Color::rgb(30, 35, 48)
                        };
                        fb.fill_rounded_rect(hx, hy, hw, hh, 6, pill_bg);
                        fb.draw_rounded_rect_outline_alpha(
                            hx,
                            hy,
                            hw,
                            hh,
                            6,
                            if hov {
                                color::WHITE
                            } else if active {
                                pal.accent_bright
                            } else {
                                pal.win_border
                            },
                            if hov || active { 180 } else { 140 },
                        );
                        let badge_bg = if hov {
                            color::WHITE
                        } else if active {
                            pal.accent
                        } else {
                            pal.text_muted
                        };
                        fb.fill_rounded_rect_alpha(
                            hx + 4,
                            hy + 4,
                            22,
                            hh.saturating_sub(8),
                            4,
                            badge_bg,
                            if hov { 52 } else { 220 },
                        );
                        draw_ttf_centered(
                            fb,
                            hx + 4,
                            hy + 4,
                            22,
                            hh.saturating_sub(8),
                            CORNER_TAGS[idx],
                            10,
                            color::WHITE,
                        );
                        let act_lbl = Self::hot_corner_action_label(self.hot_corners[idx]);
                        let lbl_fg = if hov {
                            color::WHITE
                        } else if active {
                            pal.text_primary
                        } else {
                            pal.text_muted
                        };
                        ttf::draw_str(
                            fb,
                            hx + 30,
                            hy + 5,
                            act_lbl,
                            11,
                            lbl_fg,
                            hw.saturating_sub(36),
                        );
                    }
                }

                // 7. Live Display Status Footer
                if let Some(info_y) = vis_y(SETTINGS_DISP_INFO_Y, 16) {
                    let res_s = format!(
                        "Display: {}x{} ({}) | UI: {} ({})",
                        fb.width(),
                        fb.height(),
                        fb.resolution_tier(),
                        active_ui.name(),
                        active_ui.form_factor_name()
                    );
                    ttf::draw_str(fb, px, info_y, &res_s, 11, pal.accent_bright, pw);
                }
            }
            1 => {
                // Tab 1: General, Language, Touch Keyboard, Apple Continuity & Visual Segmented Storage Bar
                if let Some(y) = vis_y(4, 14) {
                    fb.draw_str_clipped(
                        px,
                        y,
                        pw,
                        i18n::tr("General, Touch & Apple Continuity:", "通用、触控输入与苹果多端接力:"),
                        pal.text_primary,
                        None,
                    );
                }
                if let Some(r0_y) = vis_y(24, 28) {
                    let r0_hov = self.is_hovered(px, r0_y, pw, 28);
                    fb.fill_rounded_rect(px, r0_y, pw, 28, 8, if r0_hov { card_bg.lighten(10) } else { card_bg });
                    fb.draw_rounded_rect_outline(px, r0_y, pw, 28, 8, if r0_hov { pal.accent } else { pal.win_border });
                    ttf::draw_str(fb, px + 10, r0_y + 7, i18n::tr("System Language", "系统显示语言"), 12, pal.text_primary, pw.saturating_sub(118));
                    let pill_w = 96usize.min(pw / 3);
                    let pill_x = px + pw.saturating_sub(pill_w + 8);
                    fb.fill_rounded_rect(pill_x, r0_y + 5, pill_w, 18, 9, pal.accent);
                    fb.draw_str_centered(pill_x, r0_y + 9, pill_w, i18n::tr("English", "简体中文"), color::WHITE, None);
                }

                let toggle_rows = [
                    (60usize, i18n::tr("Touch Virtual Keyboard", "触控虚拟软键盘 (手机/平板)"), vkb_open),
                    (96usize, i18n::tr("Apple Continuity Handoff", "苹果多端无缝接力 (Handoff)"), continuity_on),
                ];
                for &(rel_y, title, on) in &toggle_rows {
                    if let Some(ry) = vis_y(rel_y, 28) {
                        let hov = self.is_hovered(px, ry, pw, 28);
                        fb.fill_rounded_rect(px, ry, pw, 28, 8, if hov { card_bg.lighten(10) } else { card_bg });
                        fb.draw_rounded_rect_outline(px, ry, pw, 28, 8, if hov { pal.accent } else { pal.win_border });
                        ttf::draw_str(fb, px + 10, ry + 7, title, 12, pal.text_primary, pw.saturating_sub(58));
                        fb.draw_apple_toggle(px + pw.saturating_sub(44), ry + 4, on, hov, !is_light);
                    }
                }

                // Visual Segmented macOS Sequoia Storage Breakdown Bar (RAMFS + FAT32 /disk/)
                if let Some(st_y) = vis_y(134, 92) {
                    let (apps_b, docs_b, media_b, sys_b, free_b) = Self::compute_storage_breakdown();
                    let total_b = apps_b
                        .saturating_add(docs_b)
                        .saturating_add(media_b)
                        .saturating_add(sys_b)
                        .saturating_add(free_b)
                        .max(1);
                    let used_b = total_b.saturating_sub(free_b);

                    fb.fill_rounded_rect(px, st_y, pw, 92, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, st_y, pw, 92, 8, pal.win_border);
                    let hdr = format!(
                        "{}: {} used / {} total (RAMFS + /disk/)",
                        i18n::tr("Storage", "存储空间"),
                        Self::format_bytes_short(used_b),
                        Self::format_bytes_short(total_b)
                    );
                    ttf::draw_str(fb, px + 10, st_y + 8, &hdr, 12, pal.text_primary, pw.saturating_sub(20));

                    let bar_x = px + 10;
                    let bar_y = st_y + 28;
                    let bar_w = pw.saturating_sub(20).max(40);
                    let bar_h = 14usize;
                    let free_col = if is_light {
                        Color::rgb(206, 212, 224)
                    } else {
                        Color::rgb(72, 80, 96)
                    };
                    fb.fill_rounded_rect(bar_x, bar_y, bar_w, bar_h, 5, free_col);

                    let segs: [(&str, usize, Color); 5] = [
                        ("Apps", apps_b, Color::rgb(10, 132, 255)),
                        ("Docs", docs_b, Color::rgb(48, 209, 88)),
                        ("Media", media_b, Color::rgb(191, 90, 242)),
                        ("System", sys_b, Color::rgb(255, 159, 10)),
                        ("Free", free_b, free_col),
                    ];
                    let mut sx = bar_x;
                    let end_x = bar_x + bar_w;
                    for &(_, bytes, col) in &segs[..4] {
                        if bytes == 0 || sx >= end_x {
                            continue;
                        }
                        let mut sw = ((bytes as u64).saturating_mul(bar_w as u64) / (total_b as u64)) as usize;
                        if sw < 4 {
                            sw = 4;
                        }
                        sw = sw.min(end_x.saturating_sub(sx));
                        if sw > 0 {
                            fb.fill_rect(sx, bar_y + 1, sw, bar_h - 2, col);
                            sx = sx.saturating_add(sw);
                            if sx < end_x {
                                fb.draw_vline(sx, bar_y + 1, bar_h - 2, card_bg);
                                sx += 1;
                            }
                        }
                    }
                    fb.draw_rounded_rect_outline(bar_x, bar_y, bar_w, bar_h, 5, pal.win_border);

                    // Legend (2 rows if compact, 1 row if wide)
                    let leg_w = bar_w / 3;
                    for (i, &(lbl, bytes, col)) in segs.iter().enumerate() {
                        let col_i = i % 3;
                        let row_i = i / 3;
                        let lx = bar_x + col_i * leg_w;
                        let ly = st_y + 50 + row_i * 18;
                        fb.draw_circle_aa((lx + 4) as isize * 2, (ly + 5) as isize * 2, 7, col);
                        let item_s = format!("{} {}", lbl, Self::format_bytes_short(bytes));
                        fb.draw_str_clipped(lx + 12, ly + 1, leg_w.saturating_sub(14), &item_s, pal.text_muted, None);
                    }
                }

                // Storage & System Pro Action Buttons (`Disk Utility...` & `Time Machine Backups...`)
                if let Some(tools_y) = vis_y(SETTINGS_GEN_TOOLS_Y, SETTINGS_GEN_TOOLS_H) {
                    let ((du_x, _, du_w, du_h), (tm_x, _, tm_w, tm_h)) =
                        Self::general_storage_tool_rects(px, pw);
                    let du_hov = self.is_hovered(du_x, tools_y, du_w, du_h);
                    fb.fill_rounded_rect(
                        du_x,
                        tools_y,
                        du_w,
                        du_h,
                        8,
                        if du_hov { pal.accent } else { card_bg },
                    );
                    fb.draw_rounded_rect_outline(
                        du_x,
                        tools_y,
                        du_w,
                        du_h,
                        8,
                        if du_hov { pal.accent_bright } else { pal.win_border },
                    );
                    if du_w >= 44 {
                        icons::draw_suite_icon_aa(fb, du_x + 6, tools_y + 6, 16, 7);
                        ttf::draw_str(
                            fb,
                            du_x + 26,
                            tools_y + 8,
                            i18n::tr("Disk Utility...", "磁盘工具..."),
                            11,
                            if du_hov { color::WHITE } else { pal.text_primary },
                            du_w.saturating_sub(32),
                        );
                    }

                    let tm_hov = self.is_hovered(tm_x, tools_y, tm_w, tm_h);
                    fb.fill_rounded_rect(
                        tm_x,
                        tools_y,
                        tm_w,
                        tm_h,
                        8,
                        if tm_hov { Color::rgb(16, 152, 134) } else { card_bg },
                    );
                    fb.draw_rounded_rect_outline(
                        tm_x,
                        tools_y,
                        tm_w,
                        tm_h,
                        8,
                        if tm_hov { Color::rgb(46, 214, 168) } else { pal.win_border },
                    );
                    if tm_w >= 44 {
                        icons::draw_suite_icon_aa(fb, tm_x + 6, tools_y + 6, 16, 8);
                        ttf::draw_str(
                            fb,
                            tm_x + 26,
                            tools_y + 8,
                            i18n::tr("Time Machine Backups...", "时间机器备份..."),
                            11,
                            if tm_hov { color::WHITE } else { pal.text_primary },
                            tm_w.saturating_sub(32),
                        );
                    }
                }

                // Live Accounts & Users Summary Card (`crate::auth::list_users()`)
                if let Some(acc_y) = vis_y(SETTINGS_GEN_ACCOUNTS_Y, SETTINGS_GEN_ACCOUNTS_H) {
                    let cur_u = crate::auth::current_user();
                    let users = crate::auth::list_users();
                    fb.fill_rounded_rect(px, acc_y, pw, SETTINGS_GEN_ACCOUNTS_H, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, acc_y, pw, SETTINGS_GEN_ACCOUNTS_H, 8, pal.win_border);
                    let av_cx = (px + 22) as isize * 2;
                    let av_cy = (acc_y + 24) as isize * 2;
                    fb.draw_circle_shaded_aa(
                        av_cx,
                        av_cy,
                        24,
                        Color::rgb(98, 186, 255),
                        Color::rgb(10, 132, 255),
                        Color::rgb(18, 76, 198),
                        255,
                    );
                    let initial = cur_u
                        .username
                        .chars()
                        .next()
                        .map(|c| c.to_ascii_uppercase())
                        .unwrap_or('U');
                    let mut init_buf = [0u8; 4];
                    let init_s = initial.encode_utf8(&mut init_buf);
                    draw_ttf_centered(fb, px + 10, acc_y + 12, 24, 24, init_s, 12, color::WHITE);

                    let role_s = if cur_u.is_admin { "Admin" } else { "Standard" };
                    let cur_hdr = format!(
                        "{} (uid {} · {})",
                        cur_u.username, cur_u.uid, role_s
                    );
                    ttf::draw_str(fb, px + 42, acc_y + 9, &cur_hdr, 12, pal.text_primary, pw.saturating_sub(50));
                    let home_line = format!("Home: {} · Active Session", cur_u.home);
                    ttf::draw_str(fb, px + 42, acc_y + 25, &home_line, 10, pal.accent_bright, pw.saturating_sub(50));

                    let mut u_list = format!("{} ({}): ", i18n::tr("Accounts", "系统账户"), users.len());
                    for (ui, u) in users.iter().enumerate() {
                        if ui > 0 {
                            u_list.push_str(", ");
                        }
                        u_list.push_str(&u.username);
                        if u.is_admin {
                            u_list.push_str("[admin]");
                        }
                    }
                    ttf::draw_str(fb, px + 10, acc_y + 46, &u_list, 10, pal.text_muted, pw.saturating_sub(20));
                }

                // About System Card
                if let Some(about_y) = vis_y(SETTINGS_GEN_ABOUT_Y, 66) {
                    let lic = license::info();
                    fb.fill_rounded_rect(px, about_y, pw, 66, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, about_y, pw, 66, 8, pal.win_border);
                    let l1 = format!(
                        "WMOS v92.0.0 Unified OS | {}x{} ({})",
                        fb.width(),
                        fb.height(),
                        fb.resolution_tier()
                    );
                    let l2 = format!("HWID: {} | Tier: {} | Locale: {}", lic.hw_id, lic.tier.as_str(), i18n::current().code());
                    let l3 = i18n::tr(
                        "Phone (iOS 18) + Tablet (iPadOS 18) + PC (macOS Sequoia)",
                        "手机 (iOS 18) + 平板 (iPadOS 18) + 电脑 (macOS Sequoia) 一体融合",
                    );
                    fb.draw_str_clipped(px + 10, about_y + 10, pw.saturating_sub(20), &l1, pal.accent_bright, None);
                    fb.draw_str_clipped(px + 10, about_y + 28, pw.saturating_sub(20), &l2, pal.text_primary, None);
                    fb.draw_str_clipped(px + 10, about_y + 46, pw.saturating_sub(20), l3, pal.text_muted, None);
                }

                // Live v91 Developer Toolchain & Storage Badges
                if let Some(v91_y) = vis_y(SETTINGS_GEN_V91_Y, SETTINGS_GEN_V91_H) {
                    draw_v91_toolchain_storage_badges(fb, px, v91_y, pw, card_bg, pal, is_light);
                }
            }
            2 => {
                // Tab 2: Sound (Intel HDA) & Display Brightness
                let (vol_pct, muted, plays) = crate::drivers::audio::mixer_state();
                let aud_name = crate::drivers::audio::info()
                    .map(|a| a.backend.name())
                    .unwrap_or("none");
                if let Some(y) = vis_y(4, 14) {
                    fb.draw_str_clipped(px, y, pw, i18n::tr("Audio Output (Intel HDA / AC97):", "音频输出与混音 (Intel HDA / AC97):"), pal.text_primary, None);
                }
                let bar_x = px + 56;
                let bar_w = pw.saturating_sub(104).max(40);
                if let Some(y) = vis_y(28, 28) {
                    fb.fill_rounded_rect(px, y, pw, 28, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, y, pw, 28, 8, pal.win_border);
                    fb.draw_str_clipped(
                        px + 10,
                        y + 10,
                        44,
                        if muted { "MUTE" } else { i18n::tr("Vol", "音量") },
                        if muted { color::DOT_RED } else { pal.text_primary },
                        None,
                    );
                    let vol_hov = self.active_slider == Some(1) || self.is_hovered(bar_x, y, bar_w, 28);
                    fb.draw_apple_slider(bar_x, y + 7, bar_w, if muted { 0 } else { vol_pct }, pal.accent_bright, vol_hov, !is_light);
                    let vl = format!("{}%", vol_pct);
                    fb.draw_str_clipped(bar_x + bar_w + 8, y + 10, 36, &vl, pal.text_primary, None);
                }
                if let Some(y) = vis_y(64, 26) {
                    let chime_hov = self.is_hovered(px, y, 150, 26);
                    fb.fill_rounded_rect(px, y, 150, 26, 7, if chime_hov { pal.accent.lighten(20) } else { pal.accent });
                    fb.draw_str_centered(px, y + 9, 150, i18n::tr("Play Test Chime", "播放测试提示音"), color::WHITE, None);
                    let ainfo = format!("Driver: {} | Plays: {}", aud_name, plays);
                    fb.draw_str_clipped(px + 160, y + 9, pw.saturating_sub(164), &ainfo, pal.text_muted, None);
                }
                if let Some(y) = vis_y(96, 14) {
                    fb.draw_str_clipped(px, y, pw, i18n::tr("Display Brightness (Real Dimmer):", "屏幕亮度调节 (全局实时生效):"), pal.text_primary, None);
                }
                if let Some(y) = vis_y(112, 28) {
                    fb.fill_rounded_rect(px, y, pw, 28, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, y, pw, 28, 8, pal.win_border);
                    fb.draw_str_clipped(px + 10, y + 10, 44, i18n::tr("Lum", "亮度"), pal.text_primary, None);
                    let lum_norm = (((brightness_pct.clamp(40, 100) - 40) as usize * 100) / 60).min(100) as u8;
                    let lum_hov = self.active_slider == Some(2) || self.is_hovered(bar_x, y, bar_w, 28);
                    fb.draw_apple_slider(bar_x, y + 7, bar_w, lum_norm, Color::rgb(250, 198, 24), lum_hov, !is_light);
                    let bl = format!("{}%", brightness_pct);
                    fb.draw_str_clipped(bar_x + bar_w + 8, y + 10, 36, &bl, pal.text_primary, None);
                }
                if let Some(mx_y) = vis_y(SETTINGS_SND_MIXER_Y, SETTINGS_SND_MIXER_H) {
                    let (mx_x, _, mx_w, mx_h) = Self::sound_mixer_btn_rect(px, pw);
                    let mx_hov = self.is_hovered(mx_x, mx_y, mx_w, mx_h);
                    fb.fill_rounded_rect(
                        mx_x,
                        mx_y,
                        mx_w,
                        mx_h,
                        8,
                        if mx_hov { pal.accent } else { card_bg },
                    );
                    fb.draw_rounded_rect_outline(
                        mx_x,
                        mx_y,
                        mx_w,
                        mx_h,
                        8,
                        if mx_hov { pal.accent_bright } else { pal.win_border },
                    );
                    icons::draw_suite_icon_aa(fb, mx_x + 8, mx_y + 7, 16, 6);
                    ttf::draw_str(
                        fb,
                        mx_x + 30,
                        mx_y + 8,
                        i18n::tr("Sound Mixer & Output Devices...", "声音混音器与输出设备..."),
                        12,
                        if mx_hov { color::WHITE } else { pal.text_primary },
                        mx_w.saturating_sub(54),
                    );
                    ttf::draw_str(
                        fb,
                        mx_x + mx_w.saturating_sub(18),
                        mx_y + 8,
                        ">",
                        12,
                        if mx_hov { color::WHITE } else { pal.text_muted },
                        14,
                    );
                }
            }
            3 => {
                // Tab 3: Bare-Metal PC Hardware Readiness, HTTP :8080, Inline Hostname/DNS & Renew DHCP
                let smp_s = crate::arch::smp::summary();
                let (hid_k, hid_m, _, _) = crate::drivers::xhci::hid_stats();
                let nic_name = crate::drivers::nic::active_kind().name();
                let disks = crate::drivers::block::list_disks();
                if let Some(y) = vis_y(4, 14) {
                    fb.draw_str_clipped(px, y, pw, i18n::tr("PC Bare-Metal Hardware & Disk Installer:", "物理 PC 实机硬件与磁盘安装状态:"), pal.text_primary, None);
                }
                if let Some(y) = vis_y(22, 94) {
                    fb.fill_rounded_rect(px, y, pw, 94, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, y, pw, 94, 8, pal.win_border);
                    let h1 = format!(
                        "CPU/SMP : {}/{} cores | Input: USB HID {}kbd/{}mouse + PS/2",
                        smp_s.online_cpus, smp_s.total_cpus, hid_k, hid_m
                    );
                    let h2 = format!(
                        "Network : Wired NIC={} | Boot Disk={}",
                        nic_name,
                        crate::drivers::block::active_bus_name()
                    );
                    let h3 = format!("Disks   : {} attached (run `hwcheck` / `install list`)", disks.len());
                    let h4 = i18n::tr(
                        "Install : `install nvme --yes` or `install ahci --yes`",
                        "实机安装: 在终端执行 `install nvme --yes` 或 `install ahci --yes`",
                    );
                    fb.draw_str_clipped(px + 10, y + 8, pw.saturating_sub(20), &h1, color::TERM_GREEN, None);
                    fb.draw_str_clipped(px + 10, y + 26, pw.saturating_sub(20), &h2, pal.accent_bright, None);
                    fb.draw_str_clipped(px + 10, y + 44, pw.saturating_sub(20), &h3, pal.text_primary, None);
                    fb.draw_str_clipped(px + 10, y + 62, pw.saturating_sub(20), h4, color::TERM_AMBER, None);
                }
                if let Some(y) = vis_y(122, 28) {
                    let httpd_on = httpd::is_enabled();
                    let httpd_hov = self.is_hovered(px, y, pw, 28);
                    fb.fill_rounded_rect(px, y, pw, 28, 8, if httpd_hov { card_bg.lighten(10) } else { card_bg });
                    fb.draw_rounded_rect_outline(px, y, pw, 28, 8, if httpd_hov { pal.accent } else { pal.win_border });
                    ttf::draw_str(fb, px + 10, y + 7, i18n::tr("HTTP :8080 Sandbox API", "HTTP :8080 本地沙箱服务"), 12, pal.text_primary, pw.saturating_sub(58));
                    fb.draw_apple_toggle(px + pw.saturating_sub(44), y + 4, httpd_on, httpd_hov, !is_light);
                }
                if let Some(y) = vis_y(154, 14) {
                    fb.draw_str_clipped(px, y, pw, i18n::tr("Network & MicroVM Prefs (Click fields to edit):", "网络与 MicroVM 系统配置 (点击输入框修改):"), pal.text_primary, None);
                }
                if let Some(net_card_y) = vis_y(168, 118) {
                    let p = crate::prefs::get();
                    let dns_str = if p.dns_ip == [0, 0, 0, 0] {
                        String::from("Auto (DHCP)")
                    } else {
                        format!(
                            "{}.{}.{}.{}:{}",
                            p.dns_ip[0], p.dns_ip[1], p.dns_ip[2], p.dns_ip[3], p.dns_port
                        )
                    };
                    fb.fill_rounded_rect(px, net_card_y, pw, 118, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, net_card_y, pw, 118, 8, pal.win_border);

                    // Row 1: Editable Hostname field
                    let host_editing = self.edit_focus == SettingsEditFocus::Hostname;
                    let hy = net_card_y + 8;
                    fb.fill_rounded_rect(px + 8, hy, pw.saturating_sub(16), 20, 5, field_bg);
                    fb.draw_rounded_rect_outline(px + 8, hy, pw.saturating_sub(16), 20, 5, if host_editing { pal.accent } else { pal.win_border });
                    if host_editing {
                        fb.draw_focus_ring_aa(px + 8, hy, pw.saturating_sub(16), 20, 5, pal.accent);
                    }
                    fb.draw_str_clipped(px + 14, hy + 6, 76, "Hostname:", pal.text_muted, None);
                    let h_val = if host_editing {
                        format!("{}_ (Enter)", self.edit_buf)
                    } else {
                        p.hostname.clone()
                    };
                    fb.draw_str_clipped(px + 92, hy + 6, pw.saturating_sub(106), &h_val, if host_editing { pal.accent_bright } else { pal.text_primary }, None);

                    // Row 2: Editable Custom DNS field
                    let dns_editing = self.edit_focus == SettingsEditFocus::Dns;
                    let dy = net_card_y + 34;
                    fb.fill_rounded_rect(px + 8, dy, pw.saturating_sub(16), 20, 5, field_bg);
                    fb.draw_rounded_rect_outline(px + 8, dy, pw.saturating_sub(16), 20, 5, if dns_editing { pal.accent } else { pal.win_border });
                    if dns_editing {
                        fb.draw_focus_ring_aa(px + 8, dy, pw.saturating_sub(16), 20, 5, pal.accent);
                    }
                    fb.draw_str_clipped(px + 14, dy + 6, 76, "DNS IP:", pal.text_muted, None);
                    let d_val = if dns_editing {
                        format!("{}_ (Enter)", self.edit_buf)
                    } else {
                        dns_str
                    };
                    fb.draw_str_clipped(px + 92, dy + 6, pw.saturating_sub(106), &d_val, if dns_editing { pal.accent_bright } else { pal.text_primary }, None);

                    // Row 3: Auto-DHCP | MicroVM RAM | Renew DHCP
                    let pill_y = net_card_y + 62;
                    let pill_gap = 6usize;
                    let pill_w = pw.saturating_sub(16 + pill_gap * 2) / 3;
                    if pill_w >= 40 {
                        let p1_x = px + 8;
                        let p2_x = p1_x + pill_w + pill_gap;
                        let p3_x = p2_x + pill_w + pill_gap;
                        let dhcp_hov = self.is_hovered(p1_x, pill_y, pill_w, 24);
                        let dhcp_lbl = if p.auto_dhcp { "DHCP: ON" } else { "DHCP: OFF" };
                        draw_button(
                            fb,
                            p1_x,
                            pill_y,
                            pill_w,
                            24,
                            dhcp_lbl,
                            if p.auto_dhcp {
                                Color::rgb(34, 168, 76)
                            } else if dhcp_hov {
                                pal.surface_alt.lighten(16)
                            } else {
                                pal.surface_alt
                            },
                        );
                        let vm_lbl = format!("VM: {}M", p.microvm_ram_mib);
                        let vm_hov = self.is_hovered(p2_x, pill_y, pill_w, 24);
                        draw_button(fb, p2_x, pill_y, pill_w, 24, &vm_lbl, if vm_hov { pal.accent.lighten(20) } else { pal.accent });
                        let renew_hov = self.is_hovered(p3_x, pill_y, pill_w, 24);
                        draw_button(
                            fb,
                            p3_x,
                            pill_y,
                            pill_w,
                            24,
                            i18n::tr("Renew DHCP", "续租 DHCP"),
                            if renew_hov { Color::rgb(26, 152, 96).lighten(18) } else { Color::rgb(26, 152, 96) },
                        );
                    }

                    fb.draw_str_clipped(
                        px + 10,
                        net_card_y + 94,
                        pw.saturating_sub(20),
                        i18n::tr(
                            "Persisted to /disk/wmos-prefs.cfg | Enter commits edits",
                            "保存至 /disk/wmos-prefs.cfg | 按 Enter 立即生效",
                        ),
                        pal.text_muted,
                        None,
                    );
                }
            }
            4 => {
                // Tab 4: Privacy, Security & Software Update (A/B OTA Preflight + Slot Controls) & Crash Recovery
                let ab = crate::ota::ab::status();
                let (ota_pk, custom_key) = crate::ota::active_pubkey();
                let pk_hex = crate::crypto::ed25519::hex_encode(&ota_pk);
                let disk_rw = fs::is_disk_mounted() && !fs::is_disk_readonly();
                let nic_name = crate::drivers::nic::active_kind().name();
                let nic_ready = nic_name != "none";
                let preflight_ready = disk_rw && nic_ready;

                if let Some(y) = vis_y(4, 14) {
                    fb.draw_str_clipped(px, y, pw, i18n::tr("Privacy, Security & A/B OTA Preflight:", "隐私安全、系统更新与 A/B OTA 预检:"), pal.text_primary, None);
                }
                let text_w = pw.saturating_sub(20);
                if let Some(ota_card_y) = vis_y(20, 116) {
                    fb.fill_rounded_rect(px, ota_card_y, pw, 116, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, ota_card_y, pw, 116, 8, pal.win_border);

                    let slot_line = format!(
                        "Active Slot: {} ({}) | Pending: {} | Tries: {}",
                        ab.active.as_str(),
                        if ab.confirmed { "Confirmed" } else { "Unconfirmed" },
                        ab.pending.map_or("None", |s| s.as_str()),
                        ab.boot_tries
                    );
                    let ver_line = format!("Slot A: v{} | Slot B: v{}", ab.slot_a_ver, ab.slot_b_ver);
                    let preflight_line = if preflight_ready {
                        format!("Preflight: READY (Disk RW + NIC={} + Ed25519)", nic_name)
                    } else {
                        format!("Preflight: HOLD (Disk={} NIC={})", if disk_rw { "RW" } else { "RO/None" }, nic_name)
                    };
                    let key_line = if ab.staged_bytes > 0 {
                        let sha_s = &ab.staged_sha256[..12.min(ab.staged_sha256.len())];
                        format!("Staged: {} B sha256={}.. | Key={}..", ab.staged_bytes, sha_s, &pk_hex[..10])
                    } else {
                        format!(
                            "Ed25519 Key: {}.. ({}) | Strict: {}",
                            &pk_hex[..12],
                            if custom_key { "Custom" } else { "Default" },
                            if crate::ota::is_strict() { "ON" } else { "OFF" }
                        )
                    };

                    fb.draw_str_clipped(px + 10, ota_card_y + 8, text_w, &slot_line, if ab.confirmed { color::TERM_GREEN } else { color::TERM_AMBER }, None);
                    fb.draw_str_clipped(px + 10, ota_card_y + 25, text_w, &ver_line, pal.text_primary, None);
                    fb.draw_str_clipped(px + 10, ota_card_y + 42, text_w, &preflight_line, if preflight_ready { pal.accent_bright } else { color::TERM_AMBER }, None);
                    fb.draw_str_clipped(px + 10, ota_card_y + 59, text_w, &key_line, pal.text_muted, None);

                    let ota_btn_y = ota_card_y + 82;
                    let ota_btn_gap = 8usize;
                    let ota_btn_w = ((pw.saturating_sub(20 + ota_btn_gap)) / 2).clamp(80, 146);
                    draw_button(fb, px + 10, ota_btn_y, ota_btn_w, 24, i18n::tr("Confirm Slot", "确认当前槽"), color::DOT_GREEN);
                    draw_button(fb, px + 10 + ota_btn_w + ota_btn_gap, ota_btn_y, ota_btn_w, 24, i18n::tr("Rollback", "回滚槽位"), color::TERM_AMBER);
                }
                if let Some(y) = vis_y(144, 14) {
                    fb.draw_str_clipped(px, y, pw, i18n::tr("Crash Recovery & System Health:", "崩溃恢复与黑匣子健康状态:"), pal.text_primary, None);
                }
                if let Some(crash_card_y) = vis_y(160, 92) {
                    fb.fill_rounded_rect(px, crash_card_y, pw, 92, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, crash_card_y, pw, 92, 8, pal.win_border);
                    let cst = crate::arch::crash::status();
                    let csum = crate::arch::crash::human_summary();
                    if cst.has_dump {
                        let hdr = format!(
                            "Crash Dump Present ({} B | prev_boot={})",
                            cst.bytes,
                            if cst.previous_on_boot { "yes" } else { "no" }
                        );
                        let detail = csum.unwrap_or_else(|| {
                            String::from("Dump present at /disk/crash/last.dmp (run `crash show`)")
                        });
                        fb.draw_str_clipped(px + 10, crash_card_y + 10, text_w, &hdr, color::TERM_AMBER, None);
                        fb.draw_str_clipped(px + 10, crash_card_y + 30, text_w, &detail, pal.text_primary, None);
                        let btn_w = 156usize.min(text_w);
                        draw_button(fb, px + 10, crash_card_y + 58, btn_w, 22, i18n::tr("Clear Crash Dump", "清除崩溃转储"), color::DOT_RED);
                    } else {
                        let hdr = i18n::tr("System Healthy - Clean Boot (No Crash Dump)", "系统健康 - 正常启动 (无崩溃转储)");
                        let ring_line = format!("Black-Box Ring: {} B buffered | Path: /disk/crash/last.dmp", cst.ring_bytes);
                        fb.draw_str_clipped(px + 10, crash_card_y + 10, text_w, hdr, color::TERM_GREEN, None);
                        fb.draw_str_clipped(px + 10, crash_card_y + 30, text_w, &ring_line, pal.text_primary, None);
                        let note = self.health_notice.as_deref().unwrap_or_else(|| {
                            i18n::tr("Shell: `crash summary` / `sysota status`", "终端命令: `crash summary` / `sysota status`")
                        });
                        fb.draw_str_clipped(px + 10, crash_card_y + 54, text_w, note, pal.text_muted, None);
                    }
                }
            }
            5 => {
                // Tab 5: Sequoia Appearance, Theme Swatches & Form-Factor Studio
                if let Some(hy) = vis_y(4, 30) {
                    fb.fill_rounded_rect(px, hy, pw, 30, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, hy, pw, 30, 8, pal.win_border);
                    draw_sequoia_settings_badge(
                        fb,
                        px + 8,
                        hy + 5,
                        Color::rgb(88, 86, 214),
                        SettingsBadgeIcon::Sf(icons::SfSymbolKind::Sparkles),
                    );
                    ttf::draw_str(
                        fb,
                        px + 34,
                        hy + 8,
                        i18n::tr("Sequoia Appearance & Liquid Glass", "Sequoia 外观主题与液态玻璃"),
                        12,
                        pal.text_primary,
                        pw.saturating_sub(44),
                    );
                }
                if let Some(th_y) = vis_y(44, 26) {
                    let th_gap = 6usize;
                    let th_w = (pw.saturating_sub(th_gap * 4) / 5).clamp(48, 82);
                    let themes = [
                        (Theme::Dark, Color::rgb(32, 38, 54)),
                        (Theme::Light, Color::rgb(242, 246, 254)),
                        (Theme::Ocean, Color::rgb(24, 112, 178)),
                        (Theme::Amber, Color::rgb(232, 148, 30)),
                    ];
                    for (idx, &(th, dot_col)) in themes.iter().enumerate() {
                        let x0 = px + idx * (th_w + th_gap);
                        let sel = th == active_theme;
                        let hov = !sel && self.is_hovered(x0, th_y, th_w, 26);
                        fb.fill_rounded_rect(x0, th_y, th_w, 26, 7, if sel { pal.accent } else if hov { card_bg.lighten(12) } else { card_bg });
                        fb.draw_rounded_rect_outline(x0, th_y, th_w, 26, 7, if sel { pal.accent } else { pal.win_border });
                        fb.draw_circle_aa((x0 + 10) as isize * 2, (th_y + 13) as isize * 2, 8, dot_col);
                        draw_ttf_centered(fb, x0 + 15, th_y, th_w.saturating_sub(17), 26, th.name(), 11, if sel { color::WHITE } else { pal.text_primary });
                    }
                    let auto_x = px + 4 * (th_w + th_gap);
                    let auto_w = (px + pw).saturating_sub(auto_x);
                    if auto_w >= 36 {
                        fb.fill_rounded_rect(auto_x, th_y, auto_w, 26, 7, Color::rgb(26, 152, 96));
                        draw_ttf_centered(fb, auto_x, th_y, auto_w, 26, i18n::tr("Auto", "自动"), 11, color::WHITE);
                    }
                }
                if let Some(y) = vis_y(78, 14) {
                    ttf::draw_str(fb, px, y, i18n::tr("Device Form-Factor (F2)", "三端设备形态 (F2)"), 11, pal.text_primary, pw);
                }
                if let Some(y) = vis_y(96, 24) {
                    let ui_gap = 5usize;
                    let ui_pill_w = (pw.saturating_sub(ui_gap * 5) / UiPluginId::ALL.len()).clamp(42, 68);
                    let ui_labels = ["macOS", "iPadOS", "iOS 18", "Classic", "TTY", "Kiosk"];
                    for (idx, &pid) in UiPluginId::ALL.iter().enumerate() {
                        let x0 = px + idx * (ui_pill_w + ui_gap);
                        if x0 + ui_pill_w > px + pw + 2 {
                            break;
                        }
                        let sel = pid == active_ui;
                        fb.fill_rounded_rect(x0, y, ui_pill_w, 24, 7, if sel { pal.accent } else { card_bg });
                        fb.draw_rounded_rect_outline(x0, y, ui_pill_w, 24, 7, if sel { pal.accent } else { pal.win_border });
                        draw_ttf_centered(fb, x0, y, ui_pill_w, 24, ui_labels[idx], 11, if sel { color::WHITE } else { pal.text_primary });
                    }
                }
                if let Some(ns_y) = vis_y(134, 30) {
                    let hov = self.is_hovered(px, ns_y, pw, 30);
                    fb.fill_rounded_rect(px, ns_y, pw, 30, 8, if hov { card_bg.lighten(10) } else { card_bg });
                    fb.draw_rounded_rect_outline(px, ns_y, pw, 30, 8, pal.win_border);
                    draw_sequoia_settings_badge(fb, px + 8, ns_y + 5, Color::rgb(255, 149, 0), SettingsBadgeIcon::Sf(icons::SfSymbolKind::SunMax));
                    ttf::draw_str(fb, px + 35, ns_y + 8, i18n::tr("Night Shift (Warm Display)", "夜览模式 (暖色调护眼)"), 12, pal.text_primary, pw.saturating_sub(86));
                    fb.draw_apple_toggle(px + pw.saturating_sub(44), ns_y + 5, self.night_shift_on, hov, !is_light);
                }
                if let Some(dnd_y) = vis_y(170, 30) {
                    let hov = self.is_hovered(px, dnd_y, pw, 30);
                    fb.fill_rounded_rect(px, dnd_y, pw, 30, 8, if hov { card_bg.lighten(10) } else { card_bg });
                    fb.draw_rounded_rect_outline(px, dnd_y, pw, 30, 8, pal.win_border);
                    draw_sequoia_settings_badge(fb, px + 8, dnd_y + 5, Color::rgb(88, 86, 214), SettingsBadgeIcon::Sf(icons::SfSymbolKind::ContrastHalf));
                    ttf::draw_str(fb, px + 35, dnd_y + 8, i18n::tr("Focus / Do Not Disturb", "专注模式 / 勿扰"), 12, pal.text_primary, pw.saturating_sub(86));
                    fb.draw_apple_toggle(px + pw.saturating_sub(44), dnd_y + 5, self.focus_dnd_on, hov, !is_light);
                }
            }
            _ => {
                // Tab 6: Power, System Telemetry & v91 Developer Toolchain / Storage Stack
                let smp_s = crate::arch::smp::summary();
                let disks = crate::drivers::block::list_disks();
                let ahci_cnt = disks.iter().filter(|d| d.bus.ahci_slot().is_some()).count();
                let up_sec = pit::ticks() / 100;

                if let Some(hy) = vis_y(4, 30) {
                    fb.fill_rounded_rect(px, hy, pw, 30, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, hy, pw, 30, 8, pal.win_border);
                    draw_sequoia_settings_badge(
                        fb,
                        px + 8,
                        hy + 5,
                        Color::rgb(52, 199, 89),
                        SettingsBadgeIcon::Sf(icons::SfSymbolKind::CpuChip),
                    );
                    ttf::draw_str(
                        fb,
                        px + 34,
                        hy + 8,
                        i18n::tr("WMOS v91 System, Power & Developer Toolchain", "WMOS v91 系统性能与开发者工具链"),
                        12,
                        pal.text_primary,
                        pw.saturating_sub(44),
                    );
                }
                if let Some(sys_y) = vis_y(42, 92) {
                    fb.fill_rounded_rect(px, sys_y, pw, 92, 8, card_bg);
                    fb.draw_rounded_rect_outline(px, sys_y, pw, 92, 8, pal.win_border);
                    let s1 = format!(
                        "Power & SMP : {}/{} CPU cores online | Uptime {}s | AC Optimal",
                        smp_s.online_cpus, smp_s.total_cpus, up_sec
                    );
                    let s2 = format!(
                        "Storage Bus : {} block disks ({} SATA AHCI port(s) on ahci0-3)",
                        disks.len(),
                        ahci_cnt
                    );
                    let s3 = format!(
                        "Toolchain   : GNU GCC/G++ 13.3.0 C++20 (/opt/gcc={})",
                        if fs::has_gcc_disk() { "Mounted RO" } else { "Standby" }
                    );
                    let s4 = format!(
                        "Linux FS    : 16 MiB ext4 Multi-Group Extent (/ext4={})",
                        if fs::is_ext4_mounted() { "Mounted RW" } else { "Standby" }
                    );
                    fb.draw_str_clipped(px + 10, sys_y + 10, pw.saturating_sub(20), &s1, color::TERM_GREEN, None);
                    fb.draw_str_clipped(px + 10, sys_y + 28, pw.saturating_sub(20), &s2, pal.accent_bright, None);
                    fb.draw_str_clipped(px + 10, sys_y + 46, pw.saturating_sub(20), &s3, pal.text_primary, None);
                    fb.draw_str_clipped(px + 10, sys_y + 64, pw.saturating_sub(20), &s4, pal.text_muted, None);
                }
                if let Some(y) = vis_y(142, 14) {
                    ttf::draw_str(
                        fb,
                        px,
                        y,
                        i18n::tr("Live v91 Developer & Storage Stack:", "实时 v91 开发者工具链与存储栈:"),
                        11,
                        pal.text_primary,
                        pw,
                    );
                }
                if let Some(v91_y) = vis_y(158, SETTINGS_GEN_V91_H) {
                    draw_v91_toolchain_storage_badges(fb, px, v91_y, pw, card_bg, pal, is_light);
                }
                if let Some(btn_y) = vis_y(250, 28) {
                    let gap = 8usize;
                    let left_w = pw.saturating_sub(gap) / 2;
                    let right_w = pw.saturating_sub(left_w + gap);
                    let du_hov = self.is_hovered(px, btn_y, left_w, 28);
                    fb.fill_rounded_rect(px, btn_y, left_w, 28, 8, if du_hov { pal.accent } else { card_bg });
                    fb.draw_rounded_rect_outline(px, btn_y, left_w, 28, 8, if du_hov { pal.accent_bright } else { pal.win_border });
                    icons::draw_sf_symbol(fb, px + 8, btn_y + 7, 14, icons::SfSymbolKind::CubeTransparent, if du_hov { color::WHITE } else { pal.accent_bright });
                    ttf::draw_str(fb, px + 26, btn_y + 8, i18n::tr("Disk Utility...", "磁盘工具..."), 11, if du_hov { color::WHITE } else { pal.text_primary }, left_w.saturating_sub(32));

                    let tm_x = px + left_w + gap;
                    let tm_hov = self.is_hovered(tm_x, btn_y, right_w, 28);
                    fb.fill_rounded_rect(tm_x, btn_y, right_w, 28, 8, if tm_hov { Color::rgb(16, 152, 134) } else { card_bg });
                    fb.draw_rounded_rect_outline(tm_x, btn_y, right_w, 28, 8, if tm_hov { Color::rgb(46, 214, 168) } else { pal.win_border });
                    icons::draw_sf_symbol(fb, tm_x + 8, btn_y + 7, 14, icons::SfSymbolKind::ClockDial, if tm_hov { color::WHITE } else { Color::rgb(46, 214, 168) });
                    ttf::draw_str(fb, tm_x + 26, btn_y + 8, i18n::tr("Time Machine...", "时间机器..."), 11, if tm_hov { color::WHITE } else { pal.text_primary }, right_w.saturating_sub(32));
                }
            }
        }

        fb.draw_apple_scrollbar(
            ox + cw.saturating_sub(9),
            py,
            pane_h,
            scroll,
            pane_h.max(1),
            content_h,
            self.hover_scrollbar,
            !is_light,
        );
    }
}

/// Aggregated v92.0.0 Apple Sequoia Core Productivity Suite Pro self-test.
/// Verifies CalculatorApp (fixed-point decimal, unary %, Sci sqrt, Prog hex, History tape),
/// NotepadApp (Find & Replace + Markdown checklist toggle + Smart Enter),
/// FilesApp (Name/Size/Type sorting + Quick Look toggle),
/// AppStoreApp (category & live search filtering), and IotApp (HomeKit Scenes & room filter).
#[allow(dead_code)]
pub fn productivity_apps_v69_selftest() -> bool {
    // 1. CalculatorApp Pro checks
    let mut calc = CalculatorApp::new();
    let _ = calc.handle_key(KeyEvent::Char(b'5'));
    let _ = calc.handle_key(KeyEvent::Char(b'/'));
    let _ = calc.handle_key(KeyEvent::Char(b'2'));
    let _ = calc.handle_key(KeyEvent::Enter);
    let calc_div_ok = calc.display_string() == "2.5";

    let _ = calc.handle_key(KeyEvent::Char(b'C'));
    let _ = calc.handle_key(KeyEvent::Char(b'C'));
    let _ = calc.handle_key(KeyEvent::Char(b'2'));
    let _ = calc.handle_key(KeyEvent::Char(b'0'));
    let _ = calc.handle_key(KeyEvent::Char(b'0'));
    let _ = calc.handle_key(KeyEvent::Char(b'+'));
    let _ = calc.handle_key(KeyEvent::Char(b'1'));
    let _ = calc.handle_key(KeyEvent::Char(b'0'));
    let _ = calc.handle_key(KeyEvent::Char(b'%'));
    let _ = calc.handle_key(KeyEvent::Enter);
    let calc_pct_ok = calc.display_string() == "220";

    let _ = calc.handle_key(KeyEvent::Char(b'C'));
    let _ = calc.handle_key(KeyEvent::Char(b'C'));
    let _ = calc.handle_key(KeyEvent::Char(b'9'));
    let _ = calc.press_sci_or_prog("sqrt");
    let calc_sqrt_ok = calc.display_string() == "3";

    let _ = calc.handle_key(KeyEvent::Char(b'C'));
    let _ = calc.handle_key(KeyEvent::Char(b'C'));
    let _ = calc.handle_key(KeyEvent::Char(b'2'));
    let _ = calc.handle_key(KeyEvent::Char(b'5'));
    let _ = calc.handle_key(KeyEvent::Char(b'5'));
    let calc_hex_ok = calc.prog_hex_string() == "0xFF";
    let calc_hist_ok = calc.history.len() >= 3 && calc.history[0].1 == "2.5";
    let calc_ok = calc_div_ok && calc_pct_ok && calc_sqrt_ok && calc_hex_ok && calc_hist_ok;
    if !calc_ok {
        crate::serial_println!(
            "[wmos] productivity_apps_v69 selftest fail: calc div={} pct={} sqrt={} hex={} hist={}",
            calc_div_ok, calc_pct_ok, calc_sqrt_ok, calc_hex_ok, calc_hist_ok
        );
        return false;
    }

    // 2. NotepadApp Pro checks (Find & Replace + Markdown checklist toggle + Smart Enter)
    let mut notes = NotepadApp::new();
    notes.read_only = false;
    notes.text = String::from("foo bar FOO");
    notes.cursor_pos = 0;
    notes.find_open = true;
    notes.find_query = String::from("foo");
    notes.replace_query = String::from("baz");
    notes.find_case_sensitive = false;
    let rep_n = notes.replace_all_matches();
    let rep_ok = rep_n == 2 && notes.text == "baz bar baz";

    notes.text = String::from("- [ ] Buy milk\n- [x] Ship v69");
    notes.cursor_pos = notes.text.len();
    let parsed = parse_markdown_lines(notes.text.as_str());
    let chk_parse_ok = parsed.len() == 2
        && matches!(parsed[0], MdLineKind::Check(false, "Buy milk"))
        && matches!(parsed[1], MdLineKind::Check(true, "Ship v69"));
    let tog1 = notes.toggle_checklist_at_line(0) && notes.text.starts_with("- [x] Buy milk");
    let tog2 = notes.toggle_checklist_at_line(0) && notes.text.starts_with("- [ ] Buy milk");
    let _ = notes.handle_key(KeyEvent::Enter);
    let smart_enter_ok = notes.text.ends_with("\n- [ ] ");
    let notes_ok = rep_ok && chk_parse_ok && tog1 && tog2 && smart_enter_ok;
    if !notes_ok {
        crate::serial_println!(
            "[wmos] productivity_apps_v69 selftest fail: notes rep={} parse={} tog={}/{} enter={}",
            rep_ok, chk_parse_ok, tog1, tog2, smart_enter_ok
        );
        return false;
    }

    // 3. FilesApp Pro checks (Name/Size/Type sorting + Quick Look toggle)
    const V69_DIR: &str = "tmp/.v69_finder_test";
    const F1: &str = "tmp/.v69_finder_test/b_small.txt";
    const F2: &str = "tmp/.v69_finder_test/a_big.md";
    const F3: &str = "tmp/.v69_finder_test/c_mid.cfg";
    let _ = fs::mkdir("tmp");
    let _ = fs::mkdir(V69_DIR);
    let _ = fs::write(F1, b"hi");
    let _ = fs::write(F2, b"01234567890123456789");
    let _ = fs::write(F3, b"key=val\n");

    let mut finder = FilesApp::new();
    finder.navigate_to(V69_DIR);
    let name_ok = finder.entries.len() == 3
        && finder.entries[0].name == "a_big.md"
        && finder.entries[1].name == "b_small.txt"
        && finder.entries[2].name == "c_mid.cfg";
    finder.toggle_sort_col(FinderSortCol::Size); // Size Asc: 2, 8, 20
    let size_asc_ok = finder.entries[0].name == "b_small.txt" && finder.entries[2].name == "a_big.md";
    finder.toggle_sort_col(FinderSortCol::Size); // Size Desc: 20, 8, 2
    let size_desc_ok = finder.entries[0].name == "a_big.md" && finder.entries[2].name == "b_small.txt";
    finder.toggle_sort_col(FinderSortCol::Type); // Type Asc: cfg, md, txt
    let type_ok = finder.entries[0].name == "c_mid.cfg"
        && finder.entries[1].name == "a_big.md"
        && finder.entries[2].name == "b_small.txt";
    let ql_on = finder.handle_key_action(KeyEvent::Char(b' ')).0 && finder.quick_look_open;
    let ql_off = finder.handle_key_action(KeyEvent::Char(b' ')).0 && !finder.quick_look_open;

    let _ = fs::remove(F1);
    let _ = fs::remove(F2);
    let _ = fs::remove(F3);
    let _ = fs::rmdir(V69_DIR);

    let finder_ok = name_ok && size_asc_ok && size_desc_ok && type_ok && ql_on && ql_off;
    if !finder_ok {
        crate::serial_println!(
            "[wmos] productivity_apps_v69 selftest fail: finder name={} sz={}/{} type={} ql={}/{}",
            name_ok, size_asc_ok, size_desc_ok, type_ok, ql_on, ql_off
        );
        return false;
    }

    // 4. AppStoreApp Pro checks (Category & Live Search filtering)
    let mut store = AppStoreApp::new();
    let all_n = store.filtered_store_items().len();
    store.category = StoreCategory::Productivity;
    let prod_items = store.filtered_store_items();
    let cat_ok = !prod_items.is_empty()
        && prod_items.len() < all_n
        && prod_items.iter().all(|it| it.category == "Productivity");
    store.category = StoreCategory::All;
    store.search_focused = true;
    let _ = store.insert_text("net");
    let search_items = store.filtered_store_items();
    let search_ok = search_items.len() == 1 && search_items[0].id == "wmos-net-bench";
    let store_ok = all_n >= 6 && cat_ok && search_ok;
    if !store_ok {
        crate::serial_println!(
            "[wmos] productivity_apps_v69 selftest fail: store all={} cat={} search={}",
            all_n, cat_ok, search_ok
        );
        return false;
    }

    // 5. IotApp Pro checks (HomeKit Scenes & Room Filter)
    if iot::list().is_empty() {
        iot::init();
    }
    let mut home = IotApp::new();
    home.apply_scene(HomeScene::Focus);
    let all_devs = iot::list();
    let focus_ok = home.active_scene == Some(HomeScene::Focus)
        && home.active_device_counts(&all_devs).0 == 4;
    home.apply_scene(HomeScene::Night);
    let night_ok = home.active_scene == Some(HomeScene::Night)
        && home.active_device_counts(&all_devs).0 == 1;
    home.apply_scene(HomeScene::Away);
    let away_ok = home.active_device_counts(&all_devs).0 == 0;
    home.room_filter = HomeRoom::Living;
    let living_ok = home.filtered_devices().len() == 2;
    home.room_filter = HomeRoom::Office;
    let office_ok = home.filtered_devices().len() == 1;
    home.room_filter = HomeRoom::Lab;
    let lab_ok = home.filtered_devices().len() == 1;
    home.room_filter = HomeRoom::All;
    let home_ok = focus_ok && night_ok && away_ok && living_ok && office_ok && lab_ok;
    if !home_ok {
        crate::serial_println!(
            "[wmos] productivity_apps_v69 selftest fail: home focus={} night={} away={} rooms={}/{}/{}",
            focus_ok, night_ok, away_ok, living_ok, office_ok, lab_ok
        );
        return false;
    }

    crate::serial_println!(
        "[wmos] productivity_apps_v69 selftest ok calc=ok notes=ok finder=ok store=ok home=ok"
    );
    true
}

/// Built-in verification for WMOS v92.0.0 System Default Text Editor Pro (`NotepadApp`).
#[allow(dead_code)]
pub fn text_editor_v70_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    // 1. Multi-tab verification: new_tab, open_file into tabs, dedup switch, independent buffers, close_active_tab
    const T1: &str = "tmp/.v70_t1.rs";
    const T2: &str = "tmp/.v70_t2.c";
    let _ = fs::write(T1, b"fn alpha() {}");
    let _ = fs::write(T2, b"int beta = 2;");

    let mut app = NotepadApp::new();
    app.read_only = false;
    app.text = String::from("tab0_initial");
    app.dirty = true;
    let init_single = !app.has_multiple_tabs();

    app.new_tab();
    let tab2_created = app.has_multiple_tabs() && app.tabs.len() == 2 && app.text.is_empty();
    let _ = app.insert_text("tab1_buf");

    app.open_file(T1);
    let tab3_opened = app.tabs.len() == 3 && app.filename == T1 && app.text == "fn alpha() {}";
    app.open_file(T2);
    let tab4_opened = app.tabs.len() == 4 && app.filename == T2 && app.text == "int beta = 2;";

    // Opening already-open T1 must switch to it without creating a 5th tab
    app.open_file(T1);
    let dedup_ok = app.tabs.len() == 4 && app.filename == T1 && app.text == "fn alpha() {}";
    let sw0_ok = app.switch_tab(0) && app.text == "tab0_initial";
    let sw1_ok = app.switch_tab(1) && app.text == "tab1_buf";

    let close1 = app.close_active_tab() && app.tabs.len() == 3;
    let close2 = app.close_active_tab() && app.tabs.len() == 2;
    let close3 = app.close_active_tab() && app.tabs.len() == 1 && !app.has_multiple_tabs();
    let close_last_denied = !app.close_active_tab();

    let _ = fs::remove(T1);
    let _ = fs::remove(T2);

    let tabs_ok = init_single
        && tab2_created
        && tab3_opened
        && tab4_opened
        && dedup_ok
        && sw0_ok
        && sw1_ok
        && close1
        && close2
        && close3
        && close_last_denied;
    if !tabs_ok {
        crate::serial_println!(
            "[wmos] text_editor_v70 selftest fail: tabs init={} t2={} t3={} t4={} dedup={} sw={}/{} cl={}/{}/{}/{}",
            init_single, tab2_created, tab3_opened, tab4_opened, dedup_ok, sw0_ok, sw1_ok,
            close1, close2, close3, close_last_denied
        );
        return false;
    }

    // 2. Partial selection: ShiftRight*5, Ctrl+C/Ctrl+X, partial replace, format-pill **wrap**, ShiftHome, mouse drag
    let prev_clip = clipboard::get();
    app.read_only = false;
    app.text = String::from("Hello World!");
    app.cursor_pos = 0;
    app.clear_selection();
    for _ in 0..5 {
        let _ = app.handle_key(KeyEvent::ShiftRight);
    }
    let sel_5_ok = app.selection_range() == Some((0, 5));
    let _ = app.handle_key(KeyEvent::Ctrl(b'c'));
    let copy_ok = clipboard::get() == "Hello";
    let _ = app.handle_key(KeyEvent::Ctrl(b'x'));
    let cut_ok = app.text == " World!" && app.cursor_pos == 0 && app.selection_range().is_none();

    // Partial replace of "World" -> "WMOS"
    app.cursor_pos = 1;
    for _ in 0..5 {
        let _ = app.handle_key(KeyEvent::ShiftRight);
    }
    let _ = app.insert_text("WMOS");
    let replace_ok = app.text == " WMOS!";

    // ShiftHome from end of "WMOS" (byte 5) selects 0..5; also test ShiftEnd / ShiftLeft / ShiftUp / ShiftDown
    let _ = app.handle_key(KeyEvent::ShiftHome);
    let shift_home_ok = app.selection_range() == Some((0, 5));
    let _ = app.handle_key(KeyEvent::Home);
    let _ = app.handle_key(KeyEvent::ShiftEnd);
    let shift_end_ok = app.selection_range() == Some((0, 6));
    let _ = app.handle_key(KeyEvent::ShiftLeft);
    let shift_left_ok = app.selection_range() == Some((0, 5));
    app.text = String::from("row1\nrow2");
    app.cursor_pos = 0;
    app.clear_selection();
    let _ = app.handle_key(KeyEvent::ShiftDown);
    let shift_down_ok = app.selection_range() == Some((0, 5));
    let _ = app.handle_key(KeyEvent::ShiftUp);
    let shift_up_ok = app.selection_range().is_none();

    // Format pills B (**sel**) and ` (`sel`) wrap partial selection; Dup duplicates line
    app.text = String::from("alpha beta");
    app.cursor_pos = 0;
    app.clear_selection();
    for _ in 0..5 {
        let _ = app.handle_key(KeyEvent::ShiftRight);
    }
    let wrap_pill_ok = app.apply_format_pill(0) && app.text == "**alpha** beta";
    app.cursor_pos = 10;
    app.clear_selection();
    for _ in 0..4 {
        let _ = app.handle_key(KeyEvent::ShiftRight);
    }
    let code_pill_ok = app.apply_format_pill(5) && app.text == "**alpha** `beta`";
    let dup_ok = app.apply_format_pill(6) && app.text == "**alpha** `beta`\n**alpha** `beta`";

    // Mouse click + drag selection + double-click word selection check
    let test_win = Window {
        x: 8,
        y: 8,
        w: 464,
        h: 304,
        title: "TextEditorV70",
        active: true,
    };
    app.text = String::from("abcdef ghijkl");
    app.cursor_pos = 0;
    app.clear_selection();
    app.last_click_ticks = None;
    let (ox, oy) = test_win.client_origin();
    let cw = test_win.w.saturating_sub(BORDER_W * 2);
    let ch = (test_win.y + test_win.h).saturating_sub(oy + BORDER_W);
    let (_, ex, ey, ew, _) = app.notepad_editor_bounds(ox, oy, cw, ch);
    let gutter_w = if app.show_line_nums && ew >= 120 { NOTEPAD_GUTTER_W } else { 0 };
    let text_x = ex + gutter_w + 8;
    let text_y = ey + 10;
    let _ = app.handle_mouse(&test_win, text_x + 2, text_y, true);
    let dragged = app.handle_mouse_drag(&test_win, text_x + 42, text_y);
    app.end_mouse_drag();
    let drag_ok = dragged && app.selection_range().is_some();
    // Double-click word selection on "abcdef"
    app.last_click_ticks = None;
    let _ = app.handle_mouse(&test_win, text_x + 12, text_y, true);
    app.end_mouse_drag();
    let _ = app.handle_mouse(&test_win, text_x + 12, text_y, true);
    let dbl_word_ok = app.selection_range() == Some((0, 6));

    clipboard::set(prev_clip.as_str());

    let selection_ok = sel_5_ok
        && copy_ok
        && cut_ok
        && replace_ok
        && shift_home_ok
        && shift_end_ok
        && shift_left_ok
        && shift_down_ok
        && shift_up_ok
        && wrap_pill_ok
        && code_pill_ok
        && dup_ok
        && drag_ok
        && dbl_word_ok;
    if !selection_ok {
        crate::serial_println!(
            "[wmos] text_editor_v70 selftest fail: selection s5={} cp={} cut={} rep={} sh={}/{}/{}/{}/{} pill={}/{}/{} drag={} dbl={}",
            sel_5_ok, copy_ok, cut_ok, replace_ok, shift_home_ok, shift_end_ok, shift_left_ok,
            shift_down_ok, shift_up_ok, wrap_pill_ok, code_pill_ok, dup_ok, drag_ok, dbl_word_ok
        );
        return false;
    }

    // 3. Syntax highlighting verification across Rust, C, Markdown, Config
    let lang_ok = EditorLang::from_filename("kernel/main.rs") == EditorLang::Rust
        && EditorLang::from_filename("driver.c") == EditorLang::C
        && EditorLang::from_filename("notes.md") == EditorLang::Markdown
        && EditorLang::from_filename("wmos.cfg") == EditorLang::Config;

    let rs_tok = classify_syntax_line("fn main() { // hi", EditorLang::Rust);
    let rs_ok = rs_tok.len() == 17
        && rs_tok[0] == SyntaxTokenKind::Keyword
        && rs_tok[1] == SyntaxTokenKind::Keyword
        && rs_tok[12] == SyntaxTokenKind::Comment
        && rs_tok[16] == SyntaxTokenKind::Comment;

    let c_tok = classify_syntax_line("int x = \"str\";", EditorLang::C);
    let c_ok = c_tok.len() == 14
        && c_tok[0] == SyntaxTokenKind::Keyword
        && c_tok[8] == SyntaxTokenKind::StringLit
        && c_tok[12] == SyntaxTokenKind::StringLit;

    let md_tok = classify_syntax_line("# Heading", EditorLang::Markdown);
    let md_ok = md_tok.len() == 9
        && md_tok[0] == SyntaxTokenKind::Heading
        && md_tok[8] == SyntaxTokenKind::Heading;

    let cfg_tok = classify_syntax_line("key=val", EditorLang::Config);
    let cfg_ok = cfg_tok.len() == 7
        && cfg_tok[0] == SyntaxTokenKind::Key
        && cfg_tok[2] == SyntaxTokenKind::Key
        && cfg_tok[3] == SyntaxTokenKind::Punct;

    let syntax_ok = lang_ok && rs_ok && c_ok && md_ok && cfg_ok;
    if !syntax_ok {
        crate::serial_println!(
            "[wmos] text_editor_v70 selftest fail: syntax lang={} rs={} c={} md={} cfg={}",
            lang_ok, rs_ok, c_ok, md_ok, cfg_ok
        );
        return false;
    }

    // 4. Save As + Open File Picker verification
    const SAVE_AS_TMP: &str = "tmp/.v70_saveas.txt";
    app.read_only = false;
    app.text = String::from("v70 save-as payload");
    app.dirty = true;
    app.open_save_as();
    let sa_opened = app.save_as_open;
    app.save_as_input.clear();
    let _ = app.insert_text(SAVE_AS_TMP);
    let _ = app.handle_key(KeyEvent::Enter);
    let sa_written = !app.save_as_open
        && !app.dirty
        && app.filename == SAVE_AS_TMP
        && fs::read_to_string(SAVE_AS_TMP).as_deref() == Some("v70 save-as payload");

    app.open_file_picker();
    let fp_opened = app.file_picker_open;
    let _ = app.insert_text(".v70_saveas");
    let fp_found = app
        .list_picker_files()
        .iter()
        .any(|(p, _, _)| p == SAVE_AS_TMP);
    let _ = app.handle_key(KeyEvent::Escape);
    let fp_closed = !app.file_picker_open;
    let _ = fs::remove(SAVE_AS_TMP);

    let save_open_ok = sa_opened && sa_written && fp_opened && fp_found && fp_closed;
    if !save_open_ok {
        crate::serial_println!(
            "[wmos] text_editor_v70 selftest fail: save_open sa={}/{} fp={}/{}/{}",
            sa_opened, sa_written, fp_opened, fp_found, fp_closed
        );
        return false;
    }

    // 5. Go To Line (Ctrl+G) + Ctrl+/ comment toggle + Wrap toggle + Font Zoom + Light/Dark offscreen smoke render
    app.filename = String::from("demo.rs");
    app.read_only = false;
    app.text = String::from("line1\nline2\nlet x = 42;\nline4");
    app.cursor_pos = 0;
    app.clear_selection();

    let _ = app.handle_key(KeyEvent::Ctrl(b'g'));
    let goto_opened = app.goto_open;
    let _ = app.handle_key(KeyEvent::Char(b'3'));
    let _ = app.handle_key(KeyEvent::Enter);
    let goto_jumped = !app.goto_open && cursor_line_col(app.text.as_str(), app.cursor_pos).0 == 3;

    let _ = app.handle_key(KeyEvent::Ctrl(b'/'));
    let cmt_on = app.text.contains("\n// let x = 42;\n");
    let _ = app.handle_key(KeyEvent::Ctrl(b'/'));
    let cmt_off = app.text.contains("\nlet x = 42;\n");

    let long_line = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let wrapped_n = wrap_editor_lines(long_line, 120, true, 1).len();
    let unwrapped_n = wrap_editor_lines(long_line, 120, false, 1).len();
    app.word_wrap = false;
    let wrap_toggle_ok = wrapped_n > 1 && unwrapped_n == 1 && !app.word_wrap;
    app.word_wrap = true;

    let _ = app.handle_key(KeyEvent::Ctrl(b'-'));
    let z0 = app.font_scale == 0;
    let _ = app.handle_key(KeyEvent::Ctrl(b'='));
    let _ = app.handle_key(KeyEvent::Ctrl(b'='));
    let z2 = app.font_scale == 2;
    let _ = app.handle_key(KeyEvent::Ctrl(b'0'));
    let z1 = app.font_scale == 1;
    let zoom_ok = z0 && z2 && z1;

    // Offscreen Framebuffer smoke-render in Light & Dark themes
    let fw = 480usize;
    let fh = 320usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let fb_info = FramebufferInfo {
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
    let mut fb = Framebuffer::new(fb_info);
    app.new_tab();
    let _ = app.insert_text("fn demo() { // comment\n    let v = \"ok\";\n}");
    app.sel_anchor = Some(0);
    app.cursor_pos = 7;

    app.render_themed(&mut fb, &test_win, true, Theme::Light.palette());
    let px_light = fb.get_pixel_raw(200, 180);
    app.render_themed(&mut fb, &test_win, true, Theme::Dark.palette());
    let px_dark = fb.get_pixel_raw(200, 180);
    app.open_file_picker();
    app.render_themed(&mut fb, &test_win, true, Theme::Dark.palette());
    app.open_file_picker();
    app.open_save_as();
    app.render_themed(&mut fb, &test_win, true, Theme::Light.palette());
    app.open_goto_line();
    app.render_themed(&mut fb, &test_win, true, Theme::Dark.palette());
    let render_ok = px_light != px_dark;

    let goto_ok =
        goto_opened && goto_jumped && cmt_on && cmt_off && wrap_toggle_ok && zoom_ok && render_ok;
    if !goto_ok {
        crate::serial_println!(
            "[wmos] text_editor_v70 selftest fail: goto op={} jmp={} cmt={}/{} wrap={} zoom={} rnd={}",
            goto_opened, goto_jumped, cmt_on, cmt_off, wrap_toggle_ok, zoom_ok, render_ok
        );
        return false;
    }

    crate::serial_println!(
        "[wmos] text_editor_v70 selftest ok tabs=ok selection=ok syntax=ok save_open=ok goto=ok"
    );
    true
}

/// Built-in verification for WMOS v92.0.0 Settings Gallery Pro, Display Toggles & App Focus UX Polish.
#[allow(dead_code)]
pub fn apps_v73_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    let fw = 520usize;
    let fh = 420usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let fb_info = FramebufferInfo {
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
    let mut fb = Framebuffer::new(fb_info);

    let set_win = Window {
        x: 8,
        y: 8,
        w: 500,
        h: 400,
        title: "System Settings",
        active: true,
    };
    let (_, ox, oy, _, _, px, py, pw) = SettingsApp::content_geom(&set_win);

    // 1. Settings -> Display & Studio Wallpaper Gallery Pro (tall card_h >= 44, non-uniform photo cards, click -> SetWallpaper)
    let mut settings = SettingsApp::new();
    settings.render(
        &mut fb,
        &set_win,
        UiPluginId::MacOs,
        Theme::Dark,
        Theme::Dark.palette(),
        90,
        false,
        true,
    );

    let count_distinct_pixels = |f: &Framebuffer, rx: usize, ry: usize, rw: usize, rh: usize| -> usize {
        let mut seen: Vec<u32> = Vec::new();
        for sy in (ry..ry + rh).step_by(2) {
            for sx in (rx..rx + rw).step_by(3) {
                let p = f.get_pixel_raw(sx, sy);
                if !seen.contains(&p) {
                    seen.push(p);
                    if seen.len() >= 12 {
                        return seen.len();
                    }
                }
            }
        }
        seen.len()
    };

    let (c0_x, c0_ry, c0_w, c0_h) = SettingsApp::display_gallery_card_rect(px, pw, 0);
    let (c3_x, c3_ry, c3_w, c3_h) = SettingsApp::display_gallery_card_rect(px, pw, 3);
    let (c6_x, c6_ry, c6_w, c6_h) = SettingsApp::display_gallery_card_rect(px, pw, 6);
    let card_h_ok = c0_h >= 44 && c3_h >= 44 && c6_h >= 44;
    let c0_distinct = count_distinct_pixels(&fb, c0_x + 4, py + c0_ry + 4, c0_w.saturating_sub(8), c0_h.saturating_sub(20));
    let c3_distinct = count_distinct_pixels(&fb, c3_x + 4, py + c3_ry + 4, c3_w.saturating_sub(8), c3_h.saturating_sub(20));
    let non_uniform_ok = c0_distinct >= 6 && c3_distinct >= 6;

    let click_c0 = settings.handle_mouse(&set_win, c0_x + c0_w / 2, py + c0_ry + c0_h / 2, true);
    let click_c3 = settings.handle_mouse(&set_win, c3_x + c3_w / 2, py + c3_ry + c3_h / 2, true);
    let click_c6 = settings.handle_mouse(&set_win, c6_x + c6_w / 2, py + c6_ry + c6_h / 2, true);
    let (fit_x, fit_ry, fit_w, fit_h) = SettingsApp::display_hero_fit_rect(px, pw);
    let click_fit = settings.handle_mouse(&set_win, fit_x + fit_w / 2, py + fit_ry + fit_h / 2, true);
    let gallery_ok = card_h_ok
        && non_uniform_ok
        && click_c0 == Some(SettingsAction::SetWallpaper("sequoia"))
        && click_c3 == Some(SettingsAction::SetWallpaper("ocean"))
        && click_c6 == Some(SettingsAction::SetWallpaper("4k"))
        && click_fit == Some(SettingsAction::CycleWallpaperFit);
    if !gallery_ok {
        crate::serial_println!(
            "[wmos] apps_v73 selftest fail: gallery ch={} dist={}/{} c0={} c3={} c6={} fit={}",
            c0_h,
            c0_distinct,
            c3_distinct,
            click_c0 == Some(SettingsAction::SetWallpaper("sequoia")),
            click_c3 == Some(SettingsAction::SetWallpaper("ocean")),
            click_c6 == Some(SettingsAction::SetWallpaper("4k")),
            click_fit == Some(SettingsAction::CycleWallpaperFit),
        );
        return false;
    }

    // 2. Display Experience Toggles (Night Shift + Focus / Do Not Disturb)
    let ns_act = settings.handle_mouse(&set_win, px + pw / 2, py + SETTINGS_DISP_NIGHTSHIFT_Y + 15, true);
    let ns_on = settings.night_shift_on;
    let dnd_act = settings.handle_mouse(&set_win, px + pw / 2, py + SETTINGS_DISP_FOCUS_Y + 15, true);
    let dnd_on = settings.focus_dnd_on;
    settings.render(
        &mut fb,
        &set_win,
        UiPluginId::MacOs,
        Theme::Light,
        Theme::Light.palette(),
        85,
        false,
        true,
    );
    let _ = settings.scroll_by(-6);
    settings.render(
        &mut fb,
        &set_win,
        UiPluginId::MacOs,
        Theme::Dark,
        Theme::Dark.palette(),
        85,
        false,
        true,
    );
    let ns_off_act = settings.handle_mouse(
        &set_win,
        px + pw / 2,
        py + (SETTINGS_DISP_NIGHTSHIFT_Y + 15).saturating_sub(settings.scroll_y),
        true,
    );
    let display_toggles_ok = ns_act == Some(SettingsAction::ToggleNightShift)
        && ns_on
        && dnd_act == Some(SettingsAction::ToggleFocusDnd)
        && dnd_on
        && ns_off_act == Some(SettingsAction::ToggleNightShift)
        && !settings.night_shift_on;
    if !display_toggles_ok {
        crate::serial_println!(
            "[wmos] apps_v73 selftest fail: display_toggles ns={} on={} dnd={} on={} off={}",
            ns_act == Some(SettingsAction::ToggleNightShift),
            ns_on,
            dnd_act == Some(SettingsAction::ToggleFocusDnd),
            dnd_on,
            ns_off_act == Some(SettingsAction::ToggleNightShift),
        );
        return false;
    }

    // 3. Focus Ring & Interactive Polish UX across Settings, Finder, Calculator, Notes & App Store
    settings.scroll_y = 0;
    settings.edit_focus = SettingsEditFocus::None;
    settings.render(
        &mut fb,
        &set_win,
        UiPluginId::MacOs,
        Theme::Dark,
        Theme::Dark.palette(),
        90,
        false,
        true,
    );
    let unfocused_ring_outer = fb.get_pixel_raw(ox + 6, oy + 20);
    let unfocused_ring_inner = fb.get_pixel_raw(ox + 7, oy + 20);
    let _ = settings.handle_mouse(&set_win, ox + 32, oy + 18, true);
    let search_focused_ok = settings.edit_focus == SettingsEditFocus::Search;
    settings.render(
        &mut fb,
        &set_win,
        UiPluginId::MacOs,
        Theme::Dark,
        Theme::Dark.palette(),
        90,
        false,
        true,
    );
    let focused_ring_outer = fb.get_pixel_raw(ox + 6, oy + 20);
    let focused_ring_inner = fb.get_pixel_raw(ox + 7, oy + 20);
    let settings_ring_ok = search_focused_ok
        && (focused_ring_outer != unfocused_ring_outer || focused_ring_inner != unfocused_ring_inner);

    // Network tab Hostname & DNS focus ring smoke render
    settings.tab = 3;
    settings.edit_focus = SettingsEditFocus::Hostname;
    settings.render(
        &mut fb,
        &set_win,
        UiPluginId::MacOs,
        Theme::Dark,
        Theme::Dark.palette(),
        90,
        false,
        true,
    );
    settings.edit_focus = SettingsEditFocus::Dns;
    settings.render(
        &mut fb,
        &set_win,
        UiPluginId::MacOs,
        Theme::Light,
        Theme::Light.palette(),
        90,
        false,
        true,
    );

    // Finder filter & rename focus ring smoke render (List + Grid)
    let finder_win = Window {
        x: 8,
        y: 8,
        w: 500,
        h: 360,
        title: "Finder",
        active: true,
    };
    let mut finder = FilesApp::new();
    let _ = finder.handle_key_action(KeyEvent::Char(b'/'));
    let finder_filter_ok = finder.is_filtering();
    finder.render(&mut fb, &finder_win, Theme::Dark.palette());
    finder.view_grid = true;
    finder.render(&mut fb, &finder_win, Theme::Light.palette());
    finder.filter_active = false;
    finder.renaming = true;
    finder.rename_buf = String::from("notes_v73.md");
    finder.render(&mut fb, &finder_win, Theme::Dark.palette());

    // Calculator hovered-key sheen & press feedback smoke render
    let calc_win = Window {
        x: 20,
        y: 20,
        w: 260,
        h: 300,
        title: "Calculator",
        active: true,
    };
    let mut calc = CalculatorApp::new();
    let _ = calc.update_hover(&calc_win, 92, 190);
    calc.render(&mut fb, &calc_win, Theme::Dark.palette());
    let _ = calc.handle_mouse(&calc_win, 92, 190, true);
    calc.render(&mut fb, &calc_win, Theme::Dark.palette());

    // Notes Find / Replace / SaveAs / GoTo focus rings + App Store focused search smoke render
    let notes_win = Window {
        x: 10,
        y: 10,
        w: 464,
        h: 304,
        title: "Notes",
        active: true,
    };
    let mut notes = NotepadApp::new();
    notes.find_open = true;
    notes.find_focus = true;
    notes.find_field = NotepadFindFocus::Find;
    notes.render_themed(&mut fb, &notes_win, true, Theme::Dark.palette());
    notes.find_field = NotepadFindFocus::Replace;
    notes.render_themed(&mut fb, &notes_win, true, Theme::Dark.palette());
    notes.open_save_as();
    notes.render_themed(&mut fb, &notes_win, true, Theme::Light.palette());
    notes.open_goto_line();
    notes.render_themed(&mut fb, &notes_win, true, Theme::Dark.palette());

    let mut store = AppStoreApp::new();
    store.search_focused = true;
    store.render(&mut fb, &finder_win, Theme::Dark.palette());

    let focus_ux_ok = settings_ring_ok && finder_filter_ok;
    if !focus_ux_ok {
        crate::serial_println!(
            "[wmos] apps_v73 selftest fail: focus_ux settings_ring={} finder_filter={}",
            settings_ring_ok,
            finder_filter_ok
        );
        return false;
    }

    crate::serial_println!(
        "[wmos] apps_v73 selftest ok gallery=ok display_toggles=ok focus_ux=ok"
    );
    true
}

/// Built-in verification for WMOS v92.0.0 Suite SDF Icons, Finder PDF/Archive/AirDrop/Print
/// integration, Settings Pro panels (Audio Mixer, Disk Utility, Time Machine, Hot Corners,
/// live Auth accounts), and dynamic per-app macOS Menu Bar metadata.
#[allow(dead_code)]
pub fn apps_integration_v74_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    let make_info = |fw: usize, fh: usize, ptr: *mut u8| FramebufferInfo {
        addr: ptr,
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

    // 1. Verify all 12 `icons::draw_suite_icon_aa` icons at 32px & 48px render distinct non-blank pixels
    let suite_icons_ok = {
        let fw = 64usize;
        let fh = 64usize;
        let mut vram = alloc::vec![0u32; fw * fh];
        let info = make_info(fw, fh, vram.as_mut_ptr() as *mut u8);
        let mut fb = Framebuffer::new(info);
        let bg = Color::rgb(18, 28, 46);
        let bg_raw = bg.pack(&info);

        let measure = |f: &Framebuffer, ox: usize, oy: usize, sz: usize| -> (u64, usize, usize) {
            let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
            let mut changed = 0usize;
            let mut seen: Vec<u32> = Vec::new();
            for py in oy..(oy + sz) {
                for px in ox..(ox + sz) {
                    let raw = f.get_pixel_raw(px, py);
                    if raw != bg_raw {
                        changed += 1;
                    }
                    hash ^= raw as u64;
                    hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
                    if seen.len() < 16 && !seen.contains(&raw) {
                        seen.push(raw);
                    }
                }
            }
            (hash, changed, seen.len())
        };

        let mut hashes_32 = [0u64; 12];
        let mut hashes_48 = [0u64; 12];
        let mut all_valid = true;

        for kind in 0..12u8 {
            fb.clear(bg);
            icons::draw_suite_icon_aa(&mut fb, 16, 16, 32, kind);
            let (h32, ch32, d32) = measure(&fb, 16, 16, 32);
            if ch32 < 400 || d32 < 6 {
                all_valid = false;
                break;
            }
            hashes_32[kind as usize] = h32;

            fb.clear(bg);
            icons::draw_suite_icon_aa(&mut fb, 8, 8, 48, kind);
            let (h48, ch48, d48) = measure(&fb, 8, 8, 48);
            if ch48 < 900 || d48 < 8 {
                all_valid = false;
                break;
            }
            hashes_48[kind as usize] = h48;
        }

        // Edge-size & out-of-range kind safety checks (zero panics)
        icons::draw_suite_icon_aa(&mut fb, 0, 0, 0, 0);
        icons::draw_suite_icon_aa(&mut fb, 0, 0, 4, 3);
        icons::draw_suite_icon_aa(&mut fb, 4, 4, 8, 11);
        icons::draw_suite_icon_aa(&mut fb, 8, 8, 32, 99);

        let mut unique_ok = true;
        for i in 0..12usize {
            for j in (i + 1)..12usize {
                if hashes_32[i] == hashes_32[j] || hashes_48[i] == hashes_48[j] {
                    unique_ok = false;
                }
            }
        }
        all_valid && unique_ok
    };
    if !suite_icons_ok {
        crate::serial_println!("[wmos] apps_integration_v74 selftest fail: suite_icons");
        return false;
    }

    // 2. Verify Finder `.pdf` -> OpenPdf, `.tar`/`.tar.gz`/`.tgz`/`.gz`/`.zip` -> OpenArchive,
    //    plus AirDrop / Print / Archive toolbar pill hit-testing & dispatch
    let finder_ok = {
        const TEST_DIR: &str = "tmp/.v74_finder_int";
        const FILES: [&str; 6] = [
            "tmp/.v74_finder_int/spec.pdf",
            "tmp/.v74_finder_int/pkg.tar",
            "tmp/.v74_finder_int/src.tar.gz",
            "tmp/.v74_finder_int/bak.tgz",
            "tmp/.v74_finder_int/log.gz",
            "tmp/.v74_finder_int/docs.zip",
        ];
        let _ = fs::mkdir("tmp");
        let _ = fs::mkdir(TEST_DIR);
        for &p in &FILES {
            let _ = fs::write(p, b"WMOS-V74-TEST");
        }

        let mut finder = FilesApp::new();
        finder.navigate_to(TEST_DIR);

        let open_by_name = |f: &mut FilesApp, leaf: &str| -> Option<FilesAction> {
            let pos = f.entries.iter().position(|e| e.name == leaf)?;
            f.selected = Some(pos);
            f.handle_key_action(KeyEvent::Enter).1
        };

        let pdf_ok = matches!(
            open_by_name(&mut finder, "spec.pdf"),
            Some(FilesAction::OpenPdf(ref p)) if p.ends_with("spec.pdf")
        );
        let tar_ok = matches!(
            open_by_name(&mut finder, "pkg.tar"),
            Some(FilesAction::OpenArchive(ref p)) if p.ends_with("pkg.tar")
        );
        let targz_ok = matches!(
            open_by_name(&mut finder, "src.tar.gz"),
            Some(FilesAction::OpenArchive(ref p)) if p.ends_with("src.tar.gz")
        );
        let tgz_ok = matches!(
            open_by_name(&mut finder, "bak.tgz"),
            Some(FilesAction::OpenArchive(ref p)) if p.ends_with("bak.tgz")
        );
        let gz_ok = matches!(
            open_by_name(&mut finder, "log.gz"),
            Some(FilesAction::OpenArchive(ref p)) if p.ends_with("log.gz")
        );
        let zip_ok = matches!(
            open_by_name(&mut finder, "docs.zip"),
            Some(FilesAction::OpenArchive(ref p)) if p.ends_with("docs.zip")
        );

        let fw = 520usize;
        let fh = 380usize;
        let mut vram = alloc::vec![0u32; fw * fh];
        let info = make_info(fw, fh, vram.as_mut_ptr() as *mut u8);
        let mut fb = Framebuffer::new(info);
        let fwin = Window {
            x: 8,
            y: 8,
            w: 500,
            h: 360,
            title: "Finder",
            active: true,
        };
        if let Some(pos) = finder.entries.iter().position(|e| e.name == "spec.pdf") {
            finder.selected = Some(pos);
        }
        finder.render(&mut fb, &fwin, Theme::Dark.palette());

        let (_, _, _, _, ex, ew, crumb_y, _, _, _, _) = FilesApp::layout_rects(&fwin);
        let pills_ok = if let Some(pills) = FilesApp::action_pill_rects(ex, ew, crumb_y) {
            let (ad_x, ad_y, ad_w, ad_h) = pills[0];
            let (pr_x, pr_y, pr_w, pr_h) = pills[1];
            let (ar_x, ar_y, ar_w, ar_h) = pills[2];
            let ad_act = finder.handle_mouse(&fwin, ad_x + ad_w / 2, ad_y + ad_h / 2, true).1;
            let pr_act = finder.handle_mouse(&fwin, pr_x + pr_w / 2, pr_y + pr_h / 2, true).1;
            let ar_act = finder.handle_mouse(&fwin, ar_x + ar_w / 2, ar_y + ar_h / 2, true).1;
            matches!(ad_act, Some(FilesAction::AirDropFile(ref p)) if p.ends_with("spec.pdf"))
                && matches!(pr_act, Some(FilesAction::PrintFile(ref p)) if p.ends_with("spec.pdf"))
                && matches!(ar_act, Some(FilesAction::OpenArchive(ref p)) if p.ends_with("spec.pdf"))
        } else {
            false
        };

        for &p in &FILES {
            let _ = fs::remove(p);
        }
        let _ = fs::rmdir(TEST_DIR);

        pdf_ok && tar_ok && targz_ok && tgz_ok && gz_ok && zip_ok && pills_ok
    };
    if !finder_ok {
        crate::serial_println!("[wmos] apps_integration_v74 selftest fail: finder_archive_pdf");
        return false;
    }

    // 3. Verify Settings emits OpenTimeMachine, OpenAudioMixer, OpenDiskUtility, CycleHotCorner(0..4)
    //    and renders live `crate::auth::list_users()` accounts summary cleanly
    let settings_ok = {
        let fw = 520usize;
        let fh = 420usize;
        let mut vram = alloc::vec![0u32; fw * fh];
        let info = make_info(fw, fh, vram.as_mut_ptr() as *mut u8);
        let mut fb = Framebuffer::new(info);
        let swin = Window {
            x: 8,
            y: 8,
            w: 500,
            h: 400,
            title: "System Settings",
            active: true,
        };
        let (_, _, _, _, _, px, py, pw) = SettingsApp::content_geom(&swin);
        let mut settings = SettingsApp::new();

        // Tab 0: scroll to Hot Corners and verify CycleHotCorner(0..4)
        settings.tab = 0;
        settings.scroll_y = 220;
        settings.render(
            &mut fb,
            &swin,
            UiPluginId::MacOs,
            Theme::Dark,
            Theme::Dark.palette(),
            90,
            false,
            true,
        );
        let cur_s0 = settings.scroll_y.min(settings.max_scroll.get());
        let mut hc_ok = true;
        for idx in 0..4usize {
            let (hx, hry, hw, hh) = SettingsApp::display_hot_corner_rect(px, pw, idx);
            let click_y = py + (hry + hh / 2).saturating_sub(cur_s0);
            let act = settings.handle_mouse(&swin, hx + hw / 2, click_y, true);
            if act != Some(SettingsAction::CycleHotCorner(idx)) {
                hc_ok = false;
                break;
            }
        }

        // Tab 1: General / Storage -> OpenDiskUtility & OpenTimeMachine + live auth::list_users()
        settings.tab = 1;
        settings.scroll_y = 0;
        settings.render(
            &mut fb,
            &swin,
            UiPluginId::MacOs,
            Theme::Light,
            Theme::Light.palette(),
            90,
            false,
            true,
        );
        let users_ok = !crate::auth::list_users().is_empty();
        let ((du_x, du_ry, du_w, du_h), (tm_x, tm_ry, tm_w, tm_h)) =
            SettingsApp::general_storage_tool_rects(px, pw);
        let du_act = settings.handle_mouse(&swin, du_x + du_w / 2, py + du_ry + du_h / 2, true);
        let tm_act = settings.handle_mouse(&swin, tm_x + tm_w / 2, py + tm_ry + tm_h / 2, true);

        // Tab 2: Sound -> OpenAudioMixer
        settings.tab = 2;
        settings.scroll_y = 0;
        settings.render(
            &mut fb,
            &swin,
            UiPluginId::MacOs,
            Theme::Dark,
            Theme::Dark.palette(),
            90,
            false,
            true,
        );
        let (mx_x, mx_ry, mx_w, mx_h) = SettingsApp::sound_mixer_btn_rect(px, pw);
        let mx_act = settings.handle_mouse(&swin, mx_x + mx_w / 2, py + mx_ry + mx_h / 2, true);

        hc_ok
            && users_ok
            && du_act == Some(SettingsAction::OpenDiskUtility)
            && tm_act == Some(SettingsAction::OpenTimeMachine)
            && mx_act == Some(SettingsAction::OpenAudioMixer)
    };
    if !settings_ok {
        crate::serial_println!("[wmos] apps_integration_v74 selftest fail: settings_tabs");
        return false;
    }

    // 4. Verify `plugin::active_app_menu_labels` returns distinct contextual menus per app
    let m_term = crate::gfx::plugin::active_app_menu_labels(1);
    let m_finder = crate::gfx::plugin::active_app_menu_labels(2);
    let m_text = crate::gfx::plugin::active_app_menu_labels(3);
    let m_browser = crate::gfx::plugin::active_app_menu_labels(9);
    let menus_ok = m_finder != m_browser
        && m_finder != m_text
        && m_finder != m_term
        && m_browser != m_text
        && m_browser != m_term
        && m_text != m_term
        && m_term[0] == i18n::tr("Shell", "终端")
        && m_text[2] == i18n::tr("Format", "格式")
        && m_browser[3] == i18n::tr("History", "历史")
        && m_browser[4] == i18n::tr("Bookmarks", "书签");
    if !menus_ok {
        crate::serial_println!("[wmos] apps_integration_v74 selftest fail: menus");
        return false;
    }

    crate::serial_println!(
        "[wmos] apps_integration_v74 selftest ok finder_archive_pdf=ok settings_tabs=ok suite_icons=ok"
    );
    true
}

/// Deterministic self-test for WMOS v92.0.0 Native C/C++20 Code Studio:
/// verifies `.cpp`/`.cc`/`.cxx`/`.hpp`/`.hh`/`.hxx`/`.C`/`.c` language detection,
/// C++20 syntax token classification, `parse_gcc_diagnostic_line` error/warning/reject cases,
/// `CodeBuildConsole` state transitions, cursor error jump, and Light/Dark offscreen rendering.
#[allow(dead_code)]
pub fn code_studio_v89_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    // 1. Language detection & status badges for C++20 and C extensions
    let lang_ok = EditorLang::from_filename("/home/wmos/Code/main.cpp") == EditorLang::Cpp
        && EditorLang::from_filename("algo.cc") == EditorLang::Cpp
        && EditorLang::from_filename("vec.cxx") == EditorLang::Cpp
        && EditorLang::from_filename("math.hpp") == EditorLang::Cpp
        && EditorLang::from_filename("defs.hh") == EditorLang::Cpp
        && EditorLang::from_filename("types.hxx") == EditorLang::Cpp
        && EditorLang::from_filename("legacy.C") == EditorLang::Cpp
        && EditorLang::from_filename("driver.c") == EditorLang::C
        && EditorLang::from_filename("api.h") == EditorLang::C
        && EditorLang::Cpp.label() == "C++20"
        && EditorLang::Cpp.short_badge() == "C++"
        && EditorLang::C.label() == "C"
        && EditorLang::Cpp.is_c_or_cpp()
        && EditorLang::C.is_c_or_cpp()
        && !EditorLang::Markdown.is_c_or_cpp()
        && is_supported_text_file("main.cpp")
        && is_supported_text_file("engine.hpp")
        && is_supported_text_file("worker.cxx");
    if !lang_ok {
        crate::serial_println!("[wmos] code_studio_v89 selftest fail: lang");
        return false;
    }

    // 2. C++20 syntax token classification (preprocessor, keywords, comments, strings, char, numbers)
    let inc_line = "#include <iostream> // std io";
    let inc_tok = classify_syntax_line(inc_line, EditorLang::Cpp);
    let inc_ok = inc_tok.len() == inc_line.len()
        && inc_tok[0] == SyntaxTokenKind::Keyword
        && inc_tok[7] == SyntaxTokenKind::Keyword
        && inc_tok[9] == SyntaxTokenKind::StringLit
        && inc_tok[18] == SyntaxTokenKind::StringLit
        && inc_tok[20] == SyntaxTokenKind::Comment
        && inc_tok[inc_line.len() - 1] == SyntaxTokenKind::Comment;

    let kw_line = "template <typename T> concept Addable = requires(T a) { co_return nullptr; };";
    let kw_tok = classify_syntax_line(kw_line, EditorLang::Cpp);
    let kw_ok = kw_tok.len() == kw_line.len()
        && kw_tok[0] == SyntaxTokenKind::Keyword
        && kw_tok[10] == SyntaxTokenKind::Keyword
        && kw_tok[22] == SyntaxTokenKind::Keyword
        && kw_tok[40] == SyntaxTokenKind::Keyword
        && kw_tok[56] == SyntaxTokenKind::Keyword
        && kw_tok[66] == SyntaxTokenKind::Keyword;

    let num_line = "constexpr auto n = 1'000; /* block */ const char* s = \"hi\"; char c = 'x';";
    let num_tok = classify_syntax_line(num_line, EditorLang::Cpp);
    let num_ok = num_tok.len() == num_line.len()
        && num_tok[0] == SyntaxTokenKind::Keyword
        && num_tok[10] == SyntaxTokenKind::Keyword
        && num_tok[19] == SyntaxTokenKind::Number
        && num_tok[20] == SyntaxTokenKind::Number
        && num_tok[23] == SyntaxTokenKind::Number
        && num_tok[26] == SyntaxTokenKind::Comment
        && num_tok[36] == SyntaxTokenKind::Comment
        && num_tok[54] == SyntaxTokenKind::StringLit
        && num_tok[57] == SyntaxTokenKind::StringLit
        && num_tok[69] == SyntaxTokenKind::StringLit
        && num_tok[71] == SyntaxTokenKind::StringLit;

    let ns_line = "namespace app { std::vector<std::string> v; std::unique_ptr<int> p; }";
    let ns_tok = classify_syntax_line(ns_line, EditorLang::Cpp);
    let ns_ok = ns_tok.len() == ns_line.len()
        && ns_tok[0] == SyntaxTokenKind::Keyword
        && ns_tok[16] == SyntaxTokenKind::Keyword
        && ns_tok[21] == SyntaxTokenKind::Keyword
        && ns_tok[33] == SyntaxTokenKind::Keyword
        && ns_tok[49] == SyntaxTokenKind::Keyword;

    let cpp20_syntax_ok = inc_ok && kw_ok && num_ok && ns_ok;
    if !cpp20_syntax_ok {
        crate::serial_println!(
            "[wmos] code_studio_v89 selftest fail: cpp20_syntax inc={} kw={} num={} ns={}",
            inc_ok, kw_ok, num_ok, ns_ok
        );
        return false;
    }

    // 3. GCC / G++ / TinyCC diagnostic parser verification
    let diag_ok = parse_gcc_diagnostic_line("main.cpp:14:9: error: expected ';' before '}' token")
        == Some((14, 9, true))
        && parse_gcc_diagnostic_line(
            "/home/wmos/Code/foo.c:7:3: warning: unused variable 'x' [-Wunused-variable]",
        ) == Some((7, 3, false))
        && parse_gcc_diagnostic_line(
            "/tmp/scratch.cpp:22:15: fatal error: iostream: No such file or directory",
        ) == Some((22, 15, true))
        && parse_gcc_diagnostic_line("foo.c:12: error: undeclared identifier")
            == Some((12, 1, true))
        && parse_gcc_diagnostic_line("Hello from WMOS C++20!").is_none()
        && parse_gcc_diagnostic_line("main.cpp:14:9: note: suggested alternative").is_none()
        && parse_gcc_diagnostic_line("In file included from main.cpp:1:").is_none()
        && parse_gcc_diagnostic_line("main.cpp: In function 'int main()':").is_none()
        && parse_gcc_diagnostic_line("main.cpp:0:5: error: invalid line").is_none()
        && parse_gcc_diagnostic_line("14:9: error: missing filename").is_none();
    if !diag_ok {
        crate::serial_println!("[wmos] code_studio_v89 selftest fail: diag_parse");
        return false;
    }

    // 4. CodeBuildConsole state transitions, cursor error jump, and offscreen Dark/Light smoke render
    let mut con = CodeBuildConsole::new();
    let init_ok = !con.visible
        && con.exit_code.is_none()
        && con.error_line.is_none()
        && con.output_lines.is_empty();

    con.set_result(
        "GNU G++ 13.3",
        String::from("/tmp/demo.cpp"),
        1,
        alloc::vec![
            String::from("/tmp/demo.cpp:2:5: warning: unused variable 'y'"),
            String::from("/tmp/demo.cpp:3:12: error: expected ';' before '}'"),
        ],
    );
    let err_state_ok = con.visible
        && con.compiler_badge == "GNU G++ 13.3"
        && con.exit_code == Some(1)
        && con.error_line == Some(3)
        && con.error_col == Some(12)
        && con.last_build_target == "/tmp/demo.cpp"
        && con.output_lines.len() == 2;

    con.set_result(
        "GNU GCC 13.3",
        String::from("/tmp/demo.c"),
        0,
        alloc::vec![String::from("42"), String::from("[GNU GCC 13.3 OK — exit=0]")],
    );
    let ok_state_ok = con.visible
        && con.compiler_badge == "GNU GCC 13.3"
        && con.exit_code == Some(0)
        && con.error_line.is_none();

    con.toggle_visible();
    let hide_ok = !con.visible;
    con.toggle_visible();
    let show_ok = con.visible;
    con.clear();
    let clear_ok = con.output_lines.is_empty() && con.exit_code.is_none() && con.error_line.is_none();

    let mut app = NotepadApp::new();
    app.filename = String::from("tmp/demo.cpp");
    app.read_only = false;
    app.text = String::from("#include <iostream>\nint main() {\n    auto x = 42;\n    return 0;\n}");
    app.build_console.set_result(
        "GNU G++ 13.3",
        String::from("/tmp/demo.cpp"),
        1,
        alloc::vec![String::from("tmp/demo.cpp:3:10: error: test diagnostic")],
    );
    let jumped = app.jump_to_line_col(3, 10);
    let (j_ln, j_col) = cursor_line_col(app.text.as_str(), app.cursor_pos);
    let jump_ok = jumped && j_ln == 3 && j_col == 10 && app.is_code_buildable();

    let fw = 520usize;
    let fh = 360usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let fb_info = FramebufferInfo {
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
    let mut fb = Framebuffer::new(fb_info);
    let win = Window {
        x: 8,
        y: 8,
        w: 500,
        h: 340,
        title: "TextEdit",
        active: true,
    };
    app.render_themed(&mut fb, &win, true, Theme::Dark.palette());
    let px_dark = fb.get_pixel_raw(200, 290);
    app.render_themed(&mut fb, &win, true, Theme::Light.palette());
    let px_light = fb.get_pixel_raw(200, 290);
    let render_ok = px_dark != px_light;

    let console_ok = init_ok
        && err_state_ok
        && ok_state_ok
        && hide_ok
        && show_ok
        && clear_ok
        && jump_ok
        && render_ok;
    if !console_ok {
        crate::serial_println!(
            "[wmos] code_studio_v89 selftest fail: console init={} err={} ok={} tog={}/{} clr={} jmp={} rnd={}",
            init_ok, err_state_ok, ok_state_ok, hide_ok, show_ok, clear_ok, jump_ok, render_ok
        );
        return false;
    }

    crate::serial_println!(
        "[wmos] code_studio_v89 selftest ok lang=ok cpp20_syntax=ok diag_parse=ok console=ok"
    );
    true
}

/// Deterministic self-test for WMOS v92.0.0 macOS Sequoia Finder sidebar SF Symbols & breadcrumb
/// path pills, System Settings `20x20` colored rounded-square SF Symbol badges across Light & Dark
/// themes, live v91 toolchain/storage cards, and Disk Utility rendering via `apple_utils`.
#[allow(dead_code)]
pub fn apps_sequoia_ui_v91_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;
    use crate::gfx::apple_utils::{AppleUtilTab, AppleUtilsOverlay};

    let make_info = |fw: usize, fh: usize, ptr: *mut u8| FramebufferInfo {
        addr: ptr,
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

    let region_stats = |f: &Framebuffer, rx: usize, ry: usize, rw: usize, rh: usize| -> (u64, usize) {
        let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
        let mut seen: Vec<u32> = Vec::new();
        for sy in ry..(ry + rh).min(f.height()) {
            for sx in rx..(rx + rw).min(f.width()) {
                let raw = f.get_pixel_raw(sx, sy);
                hash ^= raw as u64;
                hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
                if seen.len() < 24 && !seen.contains(&raw) {
                    seen.push(raw);
                }
            }
        }
        (hash, seen.len())
    };

    // 1. Finder Sequoia Sidebar SF Symbols, Active Pill, Breadcrumb Path Pills & Dynamic Mount Navigation
    let finder_ok = {
        let fw = 560usize;
        let fh = 400usize;
        let mut vram = alloc::vec![0u32; fw * fh];
        let info = make_info(fw, fh, vram.as_mut_ptr() as *mut u8);
        let mut fb = Framebuffer::new(info);
        let win = Window {
            x: 8,
            y: 8,
            w: 540,
            h: 380,
            title: "Finder",
            active: true,
        };
        let (ox, oy, _cw, _ch, ex, ew, crumb_y, _ey, _eh, _py, status_y) = FilesApp::layout_rects(&win);
        let sb_top = oy + TOOLBAR_H + 1;
        let (_, sb_rows) = FilesApp::sidebar_rows(sb_top, status_y);

        let mut finder = FilesApp::new();
        finder.navigate_to("home/wmos/Documents");
        finder.render(&mut fb, &win, Theme::Dark.palette());

        let mut icon_rows_rendered = 0usize;
        for row in &sb_rows {
            let (_, distinct) = region_stats(&fb, ox + 10, row.y + 2, 14, 14);
            if distinct >= 3 {
                icon_rows_rendered += 1;
            }
        }
        let (crumb_dark_h, crumb_distinct) = region_stats(&fb, ex + 2, crumb_y + 1, ew.saturating_sub(160), FINDER_CRUMB_H - 2);
        let (_, footer_distinct) = region_stats(&fb, ox + FINDER_SIDEBAR_W + 6, status_y + 2, 180, FINDER_STATUS_H - 4);

        // Verify hover & click on sidebar + safe navigation into `/opt/gcc` and `/ext4`
        let hover_ok = sb_rows
            .first()
            .map_or(false, |r| finder.update_hover(&win, ox + 20, r.y + 6));
        finder.navigate_to("opt/gcc");
        finder.render(&mut fb, &win, Theme::Light.palette());
        let (crumb_light_h, _) = region_stats(&fb, ex + 2, crumb_y + 1, ew.saturating_sub(160), FINDER_CRUMB_H - 2);
        finder.navigate_to("ext4");
        finder.render(&mut fb, &win, Theme::Dark.palette());

        sb_rows.len() >= 9
            && icon_rows_rendered >= 6
            && crumb_distinct >= 4
            && footer_distinct >= 3
            && crumb_dark_h != crumb_light_h
            && hover_ok
    };
    if !finder_ok {
        crate::serial_println!("[wmos] apps_sequoia_ui_v91 selftest fail: finder_sf");
        return false;
    }

    // 2. System Settings 20x20 Colored Rounded-Square SF Symbol Badges (Light & Dark) + v91 Toolchain Cards
    let settings_ok = {
        let fw = 560usize;
        let fh = 420usize;
        let mut vram = alloc::vec![0u32; fw * fh];
        let info = make_info(fw, fh, vram.as_mut_ptr() as *mut u8);
        let mut fb = Framebuffer::new(info);
        let win = Window {
            x: 8,
            y: 8,
            w: 540,
            h: 400,
            title: "System Settings",
            active: true,
        };
        let (use_sb, ox, oy, _, _, _, _, _) = SettingsApp::content_geom(&win);
        let mut settings = SettingsApp::new();

        let check_badges = |f: &Framebuffer| -> (bool, [u64; SETTINGS_TAB_COUNT]) {
            let mut hashes = [0u64; SETTINGS_TAB_COUNT];
            let mut ok = true;
            for i in 0..SETTINGS_TAB_COUNT {
                let ry = oy + SETTINGS_SIDEBAR_ROW_Y0 + i * SETTINGS_SIDEBAR_ROW_STEP;
                let (h, distinct) = region_stats(f, ox + 11, ry + 3, 20, 20);
                hashes[i] = h;
                if distinct < 5 {
                    ok = false;
                }
            }
            let mut unique_pairs = true;
            for i in 0..SETTINGS_TAB_COUNT {
                for j in (i + 1)..SETTINGS_TAB_COUNT {
                    if hashes[i] == hashes[j] {
                        unique_pairs = false;
                    }
                }
            }
            (ok && unique_pairs, hashes)
        };

        settings.render(
            &mut fb,
            &win,
            UiPluginId::MacOs,
            Theme::Dark,
            Theme::Dark.palette(),
            92,
            false,
            true,
        );
        let (dark_badges_ok, dark_hashes) = check_badges(&fb);

        settings.render(
            &mut fb,
            &win,
            UiPluginId::MacOs,
            Theme::Light,
            Theme::Light.palette(),
            92,
            false,
            true,
        );
        let (light_badges_ok, light_hashes) = check_badges(&fb);

        // Verify sidebar click switching across all 7 categories + General/System v91 cards smoke render
        let mut nav_ok = true;
        for i in 1..SETTINGS_TAB_COUNT {
            let ry = oy + SETTINGS_SIDEBAR_ROW_Y0 + i * SETTINGS_SIDEBAR_ROW_STEP + 10;
            let act = settings.handle_mouse(&win, ox + 40, ry, true);
            if act != Some(SettingsAction::Redraw) || settings.tab as usize != i {
                nav_ok = false;
                break;
            }
            settings.render(
                &mut fb,
                &win,
                UiPluginId::MacOs,
                if (i & 1) == 0 { Theme::Dark } else { Theme::Light },
                if (i & 1) == 0 { Theme::Dark.palette() } else { Theme::Light.palette() },
                90,
                false,
                true,
            );
        }
        // Scroll General tab to verify live v91 toolchain & storage badge card renders cleanly
        settings.tab = 1;
        settings.scroll_y = 180;
        settings.render(
            &mut fb,
            &win,
            UiPluginId::MacOs,
            Theme::Dark,
            Theme::Dark.palette(),
            90,
            false,
            true,
        );

        use_sb && dark_badges_ok && light_badges_ok && dark_hashes != light_hashes && nav_ok
    };
    if !settings_ok {
        crate::serial_println!("[wmos] apps_sequoia_ui_v91 selftest fail: settings_badges");
        return false;
    }

    // 3. Disk Utility & Apple Utilities Clean Rendering (Dark + Light) via `apple_utils`
    let disk_util_ok = {
        let fw = 640usize;
        let fh = 420usize;
        let mut vram = alloc::vec![0u32; fw * fh];
        let info = make_info(fw, fh, vram.as_mut_ptr() as *mut u8);
        let mut fb = Framebuffer::new(info);
        let mut overlay = AppleUtilsOverlay::new();
        overlay.open(AppleUtilTab::DiskUtility);

        fb.clear(Color::rgb(0, 0, 0));
        overlay.draw(&mut fb, fw, fh, Theme::Dark.palette(), (220, 120));
        let (du_dark_h, du_dark_distinct) = region_stats(&fb, 40, 80, 560, 280);

        fb.clear(Color::rgb(255, 255, 255));
        overlay.draw(&mut fb, fw, fh, Theme::Light.palette(), (220, 120));
        let (du_light_h, du_light_distinct) = region_stats(&fb, 40, 80, 560, 280);

        // Smoke render Archive & Time Machine SF Symbol polish with zero panics
        overlay.open(AppleUtilTab::Archive);
        overlay.draw(&mut fb, fw, fh, Theme::Dark.palette(), (260, 180));
        overlay.open(AppleUtilTab::TimeMachine);
        overlay.draw(&mut fb, fw, fh, Theme::Dark.palette(), (300, 200));
        overlay.close();

        du_dark_distinct >= 12 && du_light_distinct >= 12 && du_dark_h != du_light_h
    };
    if !disk_util_ok {
        crate::serial_println!("[wmos] apps_sequoia_ui_v91 selftest fail: disk_util");
        return false;
    }

    crate::serial_println!(
        "[wmos] apps_sequoia_ui_v91 selftest ok finder_sf=ok settings_badges=ok disk_util=ok"
    );
    true
}

// ============================================================================
// WMOS v92.0.0: Xcode / Code Studio Pro 4-Zone IDE
// ============================================================================

/// Structured diagnostic emitted by GCC/G++/rustc build output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdeDiagnostic {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub is_error: bool,
    pub message: String,
}

/// Parses `file:line:col: error/warning: message` lines using `parse_gcc_diagnostic_line`.
pub fn parse_ide_diagnostics(lines: &[String]) -> Vec<IdeDiagnostic> {
    let mut out = Vec::new();
    for raw in lines {
        if let Some((line, col, is_error)) = parse_gcc_diagnostic_line(raw) {
            let trimmed = raw.trim();
            let file = trimmed
                .split(':')
                .next()
                .unwrap_or("")
                .trim();
            let msg = if let Some((_, after)) = trimmed.split_once(": fatal error:") {
                after.trim()
            } else if let Some((_, after)) = trimmed.split_once(": error:") {
                after.trim()
            } else if let Some((_, after)) = trimmed.split_once(": warning:") {
                after.trim()
            } else {
                trimmed
            };
            out.push(IdeDiagnostic {
                file: String::from(file),
                line,
                col,
                is_error,
                message: String::from(msg),
            });
        }
    }
    out
}

/// Bottom console view selector for `CodeStudioPro`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdeConsoleTab {
    Diagnostics,
    Output,
    Debug,
}

/// Node displayed in the left project tree (`/opt/gcc/examples`, `/Users/wmos`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdeTreeNode {
    pub path: String,
    pub label: String,
    pub is_dir: bool,
    pub depth: u8,
}

/// Editor tab inside the center multi-tab pane of `CodeStudioPro`.
#[derive(Clone)]
#[allow(dead_code)]
pub struct IdeTab {
    pub path: String,
    pub title: String,
    pub content: String,
    pub cursor_line: usize,
    pub cursor_col: usize,
    pub scroll_line: usize,
    pub breakpoints: Vec<usize>,
    pub dirty: bool,
}

impl IdeTab {
    fn lang(&self) -> EditorLang {
        EditorLang::from_filename(&self.path)
    }

    pub fn has_breakpoint(&self, line_1based: usize) -> bool {
        self.breakpoints.contains(&line_1based)
    }

    pub fn toggle_breakpoint(&mut self, line_1based: usize) -> bool {
        if line_1based == 0 {
            return false;
        }
        if let Some(pos) = self.breakpoints.iter().position(|&b| b == line_1based) {
            self.breakpoints.remove(pos);
            false
        } else {
            self.breakpoints.push(line_1based);
            self.breakpoints.sort_unstable();
            true
        }
    }
}

/// Register watch entry displayed in the Debug console sub-pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdeRegisterEntry {
    pub name: &'static str,
    pub value: u64,
}

/// Stack frame entry displayed in the Debug console sub-pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IdeStackFrame {
    pub index: usize,
    pub symbol: String,
    pub file: String,
    pub line: usize,
}

struct CodeStudioLayout {
    tree_x: usize,
    tree_w: usize,
    ed_x: usize,
    ed_w: usize,
    preview_x: usize,
    preview_w: usize,
    body_y: usize,
    body_h: usize,
    tab_y: usize,
    tab_h: usize,
    gutter_w: usize,
    con_y: usize,
    con_h: usize,
    con_hdr_h: usize,
}

/// 4-Zone Xcode / Code Studio Pro IDE:
/// - Left: Project Tree (`/opt/gcc/examples`, `/Users/wmos`)
/// - Center: Syntax-highlighted multi-tab C11/C++20/Rust editor with gutter breakpoints
/// - Right: Live UI Canvas Preview parsed from the active buffer
/// - Bottom: Build / Diagnostics / Register & Stack Debug console
pub struct CodeStudioPro {
    pub tree: Vec<IdeTreeNode>,
    pub tabs: Vec<IdeTab>,
    pub active_tab: usize,
    pub console: CodeBuildConsole,
    pub diagnostics: Vec<IdeDiagnostic>,
    pub console_tab: IdeConsoleTab,
    pub registers: Vec<IdeRegisterEntry>,
    pub stack_frames: Vec<IdeStackFrame>,
    pub selected_tree_idx: Option<usize>,
    pub status: String,
}

impl Default for CodeStudioPro {
    fn default() -> Self {
        Self::new()
    }
}

impl CodeStudioPro {
    pub fn new() -> Self {
        let demo_cpp = String::from(
            "// title: WMOS Sequoia Card\n\
             // button: Build Now\n\
             #include <iostream>\n\
             int main() {\n\
                 int count = 42;\n\
                 std::cout << \"Ready \" << count << std::endl;\n\
                 return 0;\n\
             }\n",
        );
        let demo_rs = String::from(
            "// title: Kernel Canvas\n\
             // button: Run Probe\n\
             pub fn kernel_entry(x: usize) -> usize {\n\
                 let scaled = x * 2 + 1;\n\
                 scaled\n\
             }\n",
        );
        let mut ide = Self {
            tree: Vec::new(),
            tabs: alloc::vec![
                IdeTab {
                    path: String::from("/opt/gcc/examples/hello.cpp"),
                    title: String::from("hello.cpp"),
                    content: demo_cpp,
                    cursor_line: 4,
                    cursor_col: 1,
                    scroll_line: 0,
                    breakpoints: alloc::vec![5],
                    dirty: false,
                },
                IdeTab {
                    path: String::from("/Users/wmos/main.rs"),
                    title: String::from("main.rs"),
                    content: demo_rs,
                    cursor_line: 3,
                    cursor_col: 1,
                    scroll_line: 0,
                    breakpoints: Vec::new(),
                    dirty: false,
                },
            ],
            active_tab: 0,
            console: CodeBuildConsole::new(),
            diagnostics: Vec::new(),
            console_tab: IdeConsoleTab::Diagnostics,
            registers: alloc::vec![
                IdeRegisterEntry { name: "rax", value: 0x0000_0000_0000_002A },
                IdeRegisterEntry { name: "rbx", value: 0x0000_0000_0000_0000 },
                IdeRegisterEntry { name: "rcx", value: 0x0000_0000_0000_0007 },
                IdeRegisterEntry { name: "rdx", value: 0x0000_0000_0000_0010 },
                IdeRegisterEntry { name: "rsi", value: 0xFFFF_8000_0010_2040 },
                IdeRegisterEntry { name: "rdi", value: 0xFFFF_8000_0010_2000 },
                IdeRegisterEntry { name: "rbp", value: 0xFFFF_8000_007F_EF80 },
                IdeRegisterEntry { name: "rsp", value: 0xFFFF_8000_007F_EF40 },
            ],
            stack_frames: alloc::vec![
                IdeStackFrame {
                    index: 0,
                    symbol: String::from("main"),
                    file: String::from("hello.cpp"),
                    line: 5,
                },
                IdeStackFrame {
                    index: 1,
                    symbol: String::from("_start"),
                    file: String::from("crt0.c"),
                    line: 18,
                },
            ],
            selected_tree_idx: Some(1),
            status: String::from("Ready"),
        };
        ide.console.visible = true;
        ide.load_project_tree();
        ide
    }

    /// Scans `/opt/gcc/examples` and `/Users/wmos` into the left project tree with clean fallbacks.
    pub fn load_project_tree(&mut self) {
        self.tree.clear();
        self.tree.push(IdeTreeNode {
            path: String::from("/opt/gcc/examples"),
            label: String::from("/opt/gcc/examples"),
            is_dir: true,
            depth: 0,
        });
        let mut found_gcc = 0usize;
        for entry in fs::list_gcc() {
            if let Some(rest) = entry.name.strip_prefix("opt/gcc/examples/") {
                if !rest.is_empty() && !rest.contains('/') && found_gcc < 12 {
                    self.tree.push(IdeTreeNode {
                        path: format!("/{}", entry.name),
                        label: String::from(rest),
                        is_dir: false,
                        depth: 1,
                    });
                    found_gcc += 1;
                }
            }
        }
        if found_gcc == 0 {
            for sample in &["hello.c", "hello.cpp", "matrix.c"] {
                self.tree.push(IdeTreeNode {
                    path: format!("/opt/gcc/examples/{}", sample),
                    label: String::from(*sample),
                    is_dir: false,
                    depth: 1,
                });
            }
        }

        self.tree.push(IdeTreeNode {
            path: String::from("/Users/wmos"),
            label: String::from("/Users/wmos"),
            is_dir: true,
            depth: 0,
        });
        let mut found_user = 0usize;
        for entry in fs::list() {
            if let Some(rest) = entry
                .name
                .strip_prefix("home/wmos/")
                .or_else(|| entry.name.strip_prefix("Users/wmos/"))
            {
                if !rest.is_empty() && !rest.contains('/') && found_user < 12 {
                    self.tree.push(IdeTreeNode {
                        path: format!("/Users/wmos/{}", rest),
                        label: String::from(rest),
                        is_dir: false,
                        depth: 1,
                    });
                    found_user += 1;
                }
            }
        }
        if found_user == 0 {
            for sample in &["main.rs", "app.cpp", "ui_demo.c"] {
                self.tree.push(IdeTreeNode {
                    path: format!("/Users/wmos/{}", sample),
                    label: String::from(*sample),
                    is_dir: false,
                    depth: 1,
                });
            }
        }
    }

    #[allow(dead_code)]
    pub fn open_tab(&mut self, path: &str, content: String) {
        if let Some(pos) = self.tabs.iter().position(|t| t.path == path) {
            self.active_tab = pos;
            return;
        }
        let title = path.rsplit('/').next().unwrap_or(path);
        if self.tabs.len() >= MAX_EDITOR_TABS {
            self.tabs.remove(0);
        }
        self.tabs.push(IdeTab {
            path: String::from(path),
            title: String::from(title),
            content,
            cursor_line: 1,
            cursor_col: 1,
            scroll_line: 0,
            breakpoints: Vec::new(),
            dirty: false,
        });
        self.active_tab = self.tabs.len() - 1;
    }

    pub fn toggle_breakpoint(&mut self, line_1based: usize) -> bool {
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            let set = tab.toggle_breakpoint(line_1based);
            self.status = if set {
                format!("Breakpoint set at line {}", line_1based)
            } else {
                format!("Breakpoint cleared at line {}", line_1based)
            };
            return set;
        }
        false
    }

    pub fn has_breakpoint(&self, line_1based: usize) -> bool {
        self.tabs
            .get(self.active_tab)
            .map_or(false, |t| t.has_breakpoint(line_1based))
    }

    pub fn ingest_build_output(
        &mut self,
        compiler_badge: &'static str,
        target: &str,
        exit_code: i64,
        lines: Vec<String>,
    ) {
        self.diagnostics = parse_ide_diagnostics(&lines);
        self.console
            .set_result(compiler_badge, String::from(target), exit_code, lines);
        self.console_tab = if !self.diagnostics.is_empty() {
            IdeConsoleTab::Diagnostics
        } else {
            IdeConsoleTab::Output
        };
        self.status = if exit_code == 0 {
            format!("Build OK ({} diag)", self.diagnostics.len())
        } else {
            format!("Build Err ({} diag)", self.diagnostics.len())
        };
    }

    pub fn jump_to_diagnostic(&mut self, diag_idx: usize) -> bool {
        let Some(d) = self.diagnostics.get(diag_idx).cloned() else {
            return false;
        };
        if let Some(tab_pos) = self
            .tabs
            .iter()
            .position(|t| t.path.ends_with(&d.file) || t.title == d.file)
        {
            self.active_tab = tab_pos;
        }
        if let Some(tab) = self.tabs.get_mut(self.active_tab) {
            let max_line = tab.content.lines().count().max(1);
            let target_line = d.line.clamp(1, max_line);
            tab.cursor_line = target_line;
            tab.cursor_col = d.col.max(1);
            if target_line <= tab.scroll_line {
                tab.scroll_line = target_line.saturating_sub(1);
            } else if target_line > tab.scroll_line + 12 {
                tab.scroll_line = target_line.saturating_sub(4);
            }
            self.status = format!("Jumped to {}:{}", d.file, target_line);
            return true;
        }
        false
    }

    fn compute_layout(win: &Window) -> CodeStudioLayout {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let top_y = oy + TOOLBAR_H;
        let con_h = if ch >= 260 { 112 } else { 78 };
        let con_y = oy + ch.saturating_sub(con_h);
        let body_h = con_y.saturating_sub(top_y);
        let tree_w = if cw >= 520 { 132 } else { 0 };
        let preview_w = if cw >= 580 { 156 } else { 0 };
        let ed_x = ox + tree_w;
        let ed_w = cw.saturating_sub(tree_w + preview_w);
        let preview_x = ed_x + ed_w;
        CodeStudioLayout {
            tree_x: ox,
            tree_w,
            ed_x,
            ed_w,
            preview_x,
            preview_w,
            body_y: top_y,
            body_h,
            tab_y: top_y,
            tab_h: 22,
            gutter_w: 38,
            con_y,
            con_h,
            con_hdr_h: 22,
        }
    }

    fn parse_canvas_directives(content: &str) -> (String, String) {
        let mut title = String::from("Live Preview");
        let mut btn = String::from("Action");
        for line in content.lines().take(24) {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("// title:") {
                let s = rest.trim();
                if !s.is_empty() {
                    title = String::from(s);
                }
            } else if let Some(rest) = t.strip_prefix("// button:") {
                let s = rest.trim();
                if !s.is_empty() {
                    btn = String::from(s);
                }
            }
        }
        (title, btn)
    }

    #[allow(dead_code)]
    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        match ev {
            KeyEvent::Ctrl(b'b') => {
                let cur_ln = self.tabs.get(self.active_tab).map(|t| t.cursor_line).unwrap_or(1);
                self.toggle_breakpoint(cur_ln);
                true
            }
            KeyEvent::Up => {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    tab.cursor_line = tab.cursor_line.saturating_sub(1).max(1);
                    if tab.cursor_line <= tab.scroll_line {
                        tab.scroll_line = tab.cursor_line.saturating_sub(1);
                    }
                    return true;
                }
                false
            }
            KeyEvent::Down => {
                if let Some(tab) = self.tabs.get_mut(self.active_tab) {
                    let max_ln = tab.content.lines().count().max(1);
                    tab.cursor_line = (tab.cursor_line + 1).min(max_ln);
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    #[allow(dead_code)]
    pub fn handle_mouse(&mut self, win: &Window, mx: usize, my: usize, just_pressed: bool) -> bool {
        if !just_pressed {
            return false;
        }
        let (ox, oy) = win.client_origin();
        let lay = Self::compute_layout(win);

        // Top toolbar Run / Console tab shortcuts
        if my >= oy && my < oy + TOOLBAR_H {
            if mx >= ox + 8 && mx < ox + 72 {
                self.console_tab = IdeConsoleTab::Diagnostics;
                self.status = String::from("Analyzed active target");
                return true;
            }
            return false;
        }

        // Zone A: Project tree click
        if lay.tree_w > 0 && mx >= lay.tree_x && mx < lay.tree_x + lay.tree_w && my >= lay.body_y + 20 && my < lay.con_y {
            let row = (my - (lay.body_y + 20)) / 18;
            if let Some(node) = self.tree.get(row).cloned() {
                self.selected_tree_idx = Some(row);
                if !node.is_dir {
                    let fs_key = node.path.trim_start_matches('/');
                    let body = fs::read_to_string(fs_key).unwrap_or_else(|| {
                        format!("// title: {}\n// button: Run\n// Loaded from project tree\n", node.label)
                    });
                    self.open_tab(&node.path, body);
                    self.status = format!("Opened {}", node.label);
                }
                return true;
            }
        }

        // Zone B: Editor tab strip & gutter breakpoint toggle dots
        if mx >= lay.ed_x && mx < lay.ed_x + lay.ed_w && my >= lay.body_y && my < lay.con_y {
            if my < lay.tab_y + lay.tab_h {
                let tw = (lay.ed_w / self.tabs.len().max(1)).clamp(64, 140);
                let ti = (mx - lay.ed_x) / tw;
                if ti < self.tabs.len() {
                    self.active_tab = ti;
                    return true;
                }
            } else if mx < lay.ed_x + lay.gutter_w {
                let row = (my - (lay.tab_y + lay.tab_h + 4)) / 14;
                let scroll = self.tabs.get(self.active_tab).map(|t| t.scroll_line).unwrap_or(0);
                let line_1based = scroll + row + 1;
                self.toggle_breakpoint(line_1based);
                return true;
            }
        }

        // Zone D: Bottom console sub-tabs & clickable diagnostics jump-to-line
        if my >= lay.con_y && my < lay.con_y + lay.con_h {
            if my < lay.con_y + lay.con_hdr_h {
                let rel_x = mx.saturating_sub(ox + 6);
                if rel_x < 92 {
                    self.console_tab = IdeConsoleTab::Diagnostics;
                    return true;
                } else if rel_x < 164 {
                    self.console_tab = IdeConsoleTab::Output;
                    return true;
                } else if rel_x < 236 {
                    self.console_tab = IdeConsoleTab::Debug;
                    return true;
                }
            } else if self.console_tab == IdeConsoleTab::Diagnostics {
                let row = (my - (lay.con_y + lay.con_hdr_h + 2)) / 15;
                if row < self.diagnostics.len() {
                    return self.jump_to_diagnostic(row);
                }
            }
        }

        false
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 240 || ch < 160 {
            return;
        }
        let is_light = pal.win_bg.r > 180;
        let lay = Self::compute_layout(win);
        let pane_bg = if is_light { Color::rgb(242, 244, 249) } else { Color::rgb(22, 26, 36) };
        let ed_bg = if is_light { Color::rgb(255, 255, 255) } else { Color::rgb(16, 20, 30) };

        // Top toolbar
        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, pal.title_inactive);
        fb.draw_hline(ox, oy + TOOLBAR_H - 1, cw, pal.win_border);
        draw_button(fb, ox + 8, oy + 5, 64, 18, "Build", Color::rgb(48, 176, 88));
        ttf::draw_str(fb, ox + 82, oy + 7, "WMOS Code Studio Pro", 12, pal.text_primary, cw.saturating_sub(200));
        let st_w = ttf::text_width_px(&self.status, 10).min(140);
        ttf::draw_str(fb, ox + cw.saturating_sub(st_w + 8), oy + 8, &self.status, 10, pal.text_muted, st_w);

        // Zone A: Left Project Tree (/opt/gcc/examples, /Users/wmos)
        if lay.tree_w > 0 {
            fb.fill_rect(lay.tree_x, lay.body_y, lay.tree_w, lay.body_h, pane_bg);
            fb.draw_vline(lay.tree_x + lay.tree_w - 1, lay.body_y, lay.body_h, pal.win_border);
            ttf::draw_str(fb, lay.tree_x + 8, lay.body_y + 4, "PROJECT", 10, pal.text_muted, lay.tree_w - 16);
            let max_vis = lay.body_h.saturating_sub(22) / 18;
            for (slot, node) in self.tree.iter().take(max_vis).enumerate() {
                let ry = lay.body_y + 20 + slot * 18;
                let selected = self.selected_tree_idx == Some(slot);
                if selected {
                    fb.fill_rounded_rect(lay.tree_x + 4, ry, lay.tree_w - 10, 16, 4, pal.accent);
                }
                let indent = (node.depth as usize) * 10;
                let fg = if selected {
                    color::WHITE
                } else if node.is_dir {
                    pal.accent_bright
                } else {
                    pal.text_primary
                };
                ttf::draw_str(
                    fb,
                    lay.tree_x + 8 + indent,
                    ry + 2,
                    &node.label,
                    10,
                    fg,
                    lay.tree_w.saturating_sub(16 + indent),
                );
            }
        }

        // Zone B: Center Multi-Tab Syntax-Highlighted Editor with Breakpoint Gutter
        fb.fill_rect(lay.ed_x, lay.body_y, lay.ed_w, lay.body_h, ed_bg);
        fb.fill_rect(lay.ed_x, lay.tab_y, lay.ed_w, lay.tab_h, pane_bg);
        fb.draw_hline(lay.ed_x, lay.tab_y + lay.tab_h - 1, lay.ed_w, pal.win_border);
        if !self.tabs.is_empty() {
            let tw = (lay.ed_w / self.tabs.len()).clamp(64, 140);
            for (ti, tab) in self.tabs.iter().enumerate() {
                let tx = lay.ed_x + ti * tw;
                let act = ti == self.active_tab;
                if act {
                    fb.fill_rect(tx, lay.tab_y, tw, lay.tab_h - 1, ed_bg);
                    fb.fill_rect(tx, lay.tab_y + lay.tab_h - 2, tw, 2, pal.accent);
                }
                ttf::draw_str(
                    fb,
                    tx + 8,
                    lay.tab_y + 5,
                    &tab.title,
                    10,
                    if act { pal.text_primary } else { pal.text_muted },
                    tw.saturating_sub(14),
                );
            }
        }

        let code_y0 = lay.tab_y + lay.tab_h + 4;
        let code_h = lay.body_h.saturating_sub(lay.tab_h + 6);
        fb.fill_rect(lay.ed_x, lay.tab_y + lay.tab_h, lay.gutter_w, code_h + 2, pane_bg);
        fb.draw_vline(lay.ed_x + lay.gutter_w - 1, lay.tab_y + lay.tab_h, code_h + 2, pal.win_border);

        if let Some(tab) = self.tabs.get(self.active_tab) {
            let lang = tab.lang();
            let line_h = 14usize;
            let max_vis = (code_h / line_h).max(1);
            for (slot, line) in tab.content.lines().skip(tab.scroll_line).take(max_vis).enumerate() {
                let line_1based = tab.scroll_line + slot + 1;
                let ly = code_y0 + slot * line_h;
                let is_err = self.diagnostics.iter().any(|d| d.line == line_1based && d.is_error);
                if is_err {
                    fb.fill_rect_alpha(lay.ed_x + lay.gutter_w, ly, lay.ed_w.saturating_sub(lay.gutter_w), line_h, Color::rgb(255, 69, 58), 44);
                } else if line_1based == tab.cursor_line {
                    fb.fill_rect_alpha(lay.ed_x + lay.gutter_w, ly, lay.ed_w.saturating_sub(lay.gutter_w), line_h, pal.accent, if is_light { 24 } else { 36 });
                }
                if tab.has_breakpoint(line_1based) {
                    fb.draw_circle_aa((lay.ed_x + 7) as isize * 2, (ly + 7) as isize * 2, 7, Color::rgb(255, 59, 48));
                }
                let lno = format!("{:>3}", line_1based);
                fb.draw_str(lay.ed_x + 12, ly + 2, &lno, if is_err { Color::rgb(255, 69, 58) } else { pal.text_muted }, None);

                let toks = classify_syntax_line(line, lang);
                let mut cx = lay.ed_x + lay.gutter_w + 6;
                let limit = lay.ed_x + lay.ed_w.saturating_sub(4);
                for (bi, ch_val) in line.char_indices() {
                    if cx + 8 > limit {
                        break;
                    }
                    let tk = toks.get(bi).copied().unwrap_or(SyntaxTokenKind::Normal);
                    let fg = syntax_color(tk, pal, is_light);
                    fb.draw_char(cx, ly + 2, ch_val, fg, None);
                    cx += font::char_width(ch_val);
                }
            }
        }

        // Zone C: Right Live UI Canvas Preview
        if lay.preview_w > 0 {
            fb.fill_rect(lay.preview_x, lay.body_y, lay.preview_w, lay.body_h, pane_bg);
            fb.draw_vline(lay.preview_x, lay.body_y, lay.body_h, pal.win_border);
            ttf::draw_str(fb, lay.preview_x + 8, lay.body_y + 4, "LIVE CANVAS", 10, pal.text_muted, lay.preview_w - 16);

            let (p_title, p_btn) = self
                .tabs
                .get(self.active_tab)
                .map(|t| Self::parse_canvas_directives(&t.content))
                .unwrap_or_else(|| (String::from("Preview"), String::from("Run")));
            let card_x = lay.preview_x + 10;
            let card_y = lay.body_y + 24;
            let card_w = lay.preview_w.saturating_sub(20);
            let card_h = lay.body_h.saturating_sub(36).clamp(80, 180);
            fb.fill_rounded_rect(card_x, card_y, card_w, card_h, 10, ed_bg);
            fb.draw_rounded_rect_outline(card_x, card_y, card_w, card_h, 10, pal.win_border);
            fb.draw_circle_aa((card_x + 10) as isize * 2, (card_y + 10) as isize * 2, 5, color::DOT_RED);
            fb.draw_circle_aa((card_x + 20) as isize * 2, (card_y + 10) as isize * 2, 5, color::DOT_YELLOW);
            fb.draw_circle_aa((card_x + 30) as isize * 2, (card_y + 10) as isize * 2, 5, color::DOT_GREEN);
            ttf::draw_str(fb, card_x + 10, card_y + 24, &p_title, 11, pal.text_primary, card_w.saturating_sub(20));
            let bw = card_w.saturating_sub(24).min(100);
            draw_button(fb, card_x + 10, card_y + card_h.saturating_sub(32), bw, 20, &p_btn, pal.accent);
        }

        // Zone D: Bottom Build / Diagnostics / Debug Console
        fb.fill_rect(ox, lay.con_y, cw, lay.con_h, pane_bg);
        fb.draw_hline(ox, lay.con_y, cw, pal.win_border);
        let d_lbl = format!("Diag ({})", self.diagnostics.len());
        draw_button(
            fb,
            ox + 6,
            lay.con_y + 3,
            82,
            16,
            &d_lbl,
            if self.console_tab == IdeConsoleTab::Diagnostics { pal.accent } else { pal.surface_alt },
        );
        draw_button(
            fb,
            ox + 92,
            lay.con_y + 3,
            68,
            16,
            "Output",
            if self.console_tab == IdeConsoleTab::Output { pal.accent } else { pal.surface_alt },
        );
        draw_button(
            fb,
            ox + 164,
            lay.con_y + 3,
            68,
            16,
            "Debug",
            if self.console_tab == IdeConsoleTab::Debug { pal.accent } else { pal.surface_alt },
        );
        fb.draw_hline(ox, lay.con_y + lay.con_hdr_h, cw, pal.win_border);

        let cy = lay.con_y + lay.con_hdr_h + 4;
        let max_rows = lay.con_h.saturating_sub(lay.con_hdr_h + 8) / 15;
        match self.console_tab {
            IdeConsoleTab::Diagnostics => {
                if self.diagnostics.is_empty() {
                    ttf::draw_str(fb, ox + 10, cy, "No compiler diagnostics", 10, pal.text_muted, cw.saturating_sub(20));
                } else {
                    for (i, d) in self.diagnostics.iter().take(max_rows).enumerate() {
                        let fg = if d.is_error { Color::rgb(255, 69, 58) } else { Color::rgb(235, 168, 28) };
                        let line = format!("{}:{}:{}: {}", d.file, d.line, d.col, d.message);
                        ttf::draw_str(fb, ox + 10, cy + i * 15, &line, 10, fg, cw.saturating_sub(20));
                    }
                }
            }
            IdeConsoleTab::Output => {
                for (i, ln) in self.console.output_lines.iter().take(max_rows).enumerate() {
                    ttf::draw_str(fb, ox + 10, cy + i * 15, ln, 10, pal.text_primary, cw.saturating_sub(20));
                }
            }
            IdeConsoleTab::Debug => {
                let half_w = cw / 2;
                for (i, reg) in self.registers.iter().take(max_rows).enumerate() {
                    let line = format!("{}: 0x{:016X}", reg.name, reg.value);
                    ttf::draw_str(fb, ox + 10, cy + i * 15, &line, 10, pal.accent_bright, half_w.saturating_sub(20));
                }
                for (i, fr) in self.stack_frames.iter().take(max_rows).enumerate() {
                    let line = format!("#{} {} ({}:{})", fr.index, fr.symbol, fr.file, fr.line);
                    ttf::draw_str(fb, ox + half_w + 8, cy + i * 15, &line, 10, pal.text_primary, half_w.saturating_sub(18));
                }
            }
        }
    }
}

/// Deterministic self-test for WMOS v92.0.0:
/// 1. Finder Quick Look classification, source preview scrolling, and frosted modal render
/// 2. Finder 3-pane Miller Column view & `Left`/`Right` navigation
/// 3. Finder 7-color tag assignment, tag filtering, and Smart Folder preset queries
/// 4. RFC 6238 TOTP (SHA-1/SHA-256), Base32, weak/reused audit, Wi-Fi QR matrix (`keychain`)
/// 5. Standalone Sequoia Passwords 2x3 bento app (`apple_utils`)
/// 6. WMOS Xcode / Code Studio Pro 4-zone IDE (diagnostics jump-to-line, breakpoints, render)
#[allow(dead_code)]
pub fn finder_passwords_xcode_v92_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;

    let make_info = |fw: usize, fh: usize, ptr: *mut u8| FramebufferInfo {
        addr: ptr,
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

    // 1. Quick Look classification, bytes loading, scroll, and offscreen modal render
    let ql_classify_ok = QuickLookKind::classify("photo.png", false) == QuickLookKind::Image
        && QuickLookKind::classify("song.mp3", false) == QuickLookKind::Media
        && QuickLookKind::classify("clip.mp4", false) == QuickLookKind::Media
        && QuickLookKind::classify("manual.pdf", false) == QuickLookKind::Pdf
        && QuickLookKind::classify("backup.tar.gz", false) == QuickLookKind::Archive
        && QuickLookKind::classify("main.rs", false) == QuickLookKind::SourceCode
        && QuickLookKind::classify("hello.cpp", false) == QuickLookKind::SourceCode
        && QuickLookKind::classify("notes.md", false) == QuickLookKind::Text
        && QuickLookKind::classify("docs", true) == QuickLookKind::Directory;

    let mut ql = QuickLookState::new();
    let sample_src = b"int main() {\n  int a = 1;\n  int b = 2;\n  int c = 3;\n  return a + b + c;\n}\n";
    ql.load_bytes("home/wmos/demo.c", "demo.c", false, sample_src);
    let ql_src_ok = ql.kind == QuickLookKind::SourceCode && ql.detail_lines.len() >= 6;
    ql.scroll_by(2);
    let ql_scroll_ok = ql.scroll == 2;
    ql.scroll_by(-10);
    let ql_clamp_ok = ql.scroll == 0;

    let pdf_stub = b"%PDF-1.4\n1 0 obj << /Type /Pages >> endobj\n2 0 obj << /Type /Page >> endobj\n3 0 obj << /Type /Page >> endobj\n";
    ql.load_bytes("docs/guide.pdf", "guide.pdf", false, pdf_stub);
    let ql_pdf_ok = ql.kind == QuickLookKind::Pdf && ql.page_count == 2;

    if !(ql_classify_ok && ql_src_ok && ql_scroll_ok && ql_clamp_ok && ql_pdf_ok) {
        crate::serial_println!("[wmos] finder_passwords_xcode_v92 selftest fail: quick_look");
        return false;
    }

    // 2. Finder Miller Columns + 7-Color Tags + Smart Folders + Offscreen Render
    let fw = 640usize;
    let fh = 440usize;
    let mut vram = alloc::vec![0u32; fw * fh];
    let mut fb = Framebuffer::new(make_info(fw, fh, vram.as_mut_ptr() as *mut u8));
    let win = Window {
        x: 8,
        y: 8,
        w: 620,
        h: 420,
        title: "Finder",
        active: true,
    };

    let mut finder = FilesApp::new();
    finder.set_view_mode(FinderViewMode::Columns);
    let col_mode_ok = finder.view_mode() == FinderViewMode::Columns;
    let tag_ok = FinderTagColor::ALL.len() == 7
        && FinderTagColor::from_name("purple") == Some(FinderTagColor::Purple)
        && FinderTagColor::from_name("unknown").is_none()
        && finder.toggle_tag("disk", FinderTagColor::Red)
        && finder.item_tags("disk") == [FinderTagColor::Red]
        && FinderSmartFolder::SourceCode.matches("main.cpp", &[])
        && !FinderSmartFolder::SourceCode.matches("photo.png", &[])
        && FinderSmartFolder::AllTags.matches("disk", &[FinderTagColor::Red]);

    fb.clear(Color::rgb(0, 0, 0));
    finder.render(&mut fb, &win, Theme::Dark.palette());
    let px_cols = fb.get_pixel_raw(300, 180);
    finder.quick_look.load_bytes("home/wmos/demo.c", "demo.c", false, sample_src);
    finder.quick_look.open = true;
    finder.quick_look_open = true;
    fb.clear(Color::rgb(0, 0, 0));
    finder.render(&mut fb, &win, Theme::Light.palette());
    let px_modal = fb.get_pixel_raw(300, 180);
    finder.close_quick_look();

    // Ensure tag filter works cleanly
    finder.set_tag_filter(Some(FinderTagColor::Red));
    let filtered_tag_ok = finder.entries.iter().all(|e| finder.item_tags(&e.full_path).contains(&FinderTagColor::Red));
    finder.set_tag_filter(None);

    if !(col_mode_ok && tag_ok && filtered_tag_ok && px_cols != px_modal) {
        crate::serial_println!("[wmos] finder_passwords_xcode_v92 selftest fail: finder_cols_tags");
        return false;
    }

    // 3. RFC 6238 TOTP / Base32 / Weak+Reused Audit / Wi-Fi QR Matrix
    if !crate::auth::keychain::keychain_totp_v92_selftest() {
        return false;
    }

    // 4. Standalone Sequoia Passwords App 2x3 Bento UI
    if !crate::gfx::apple_utils::passwords_v92_selftest() {
        crate::serial_println!("[wmos] finder_passwords_xcode_v92 selftest fail: passwords_ui");
        return false;
    }

    // 5. WMOS Xcode / Code Studio Pro 4-Zone IDE
    let mut ide = CodeStudioPro::new();
    let tree_ok = ide.tree.iter().any(|n| n.label == "/opt/gcc/examples")
        && ide.tree.iter().any(|n| n.label == "/Users/wmos");
    let bp_on = ide.toggle_breakpoint(3) && ide.has_breakpoint(3);
    let bp_off = !ide.toggle_breakpoint(3) && !ide.has_breakpoint(3);
    ide.ingest_build_output(
        "GNU G++ 13.3",
        "/opt/gcc/examples/hello.cpp",
        1,
        alloc::vec![
            String::from("hello.cpp:6:5: warning: unused value"),
            String::from("hello.cpp:5:12: error: expected ';' before return"),
        ],
    );
    let diag_ok = ide.diagnostics.len() == 2
        && ide.diagnostics[1].is_error
        && ide.diagnostics[1].line == 5
        && ide.diagnostics[1].col == 12
        && ide.jump_to_diagnostic(1)
        && ide.tabs[ide.active_tab].cursor_line == 5;

    let ide_win = Window {
        x: 4,
        y: 4,
        w: 632,
        h: 432,
        title: "Code Studio Pro",
        active: true,
    };
    fb.clear(Color::rgb(0, 0, 0));
    ide.render(&mut fb, &ide_win, Theme::Dark.palette());
    let px_ide_dark = fb.get_pixel_raw(320, 200);
    fb.clear(Color::rgb(255, 255, 255));
    ide.render(&mut fb, &ide_win, Theme::Light.palette());
    let px_ide_light = fb.get_pixel_raw(320, 200);

    if !(tree_ok && bp_on && bp_off && diag_ok && px_ide_dark != px_ide_light) {
        crate::serial_println!(
            "[wmos] finder_passwords_xcode_v92 selftest fail: xcode tree={} bp={}/{} diag={}",
            tree_ok,
            bp_on,
            bp_off,
            diag_ok
        );
        return false;
    }

    crate::serial_println!(
        "[wmos] finder_passwords_xcode_v92 selftest ok ql=ok miller=ok tags7=ok totp=ok passwords=ok xcode4=ok"
    );
    true
}
