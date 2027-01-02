//! WMOS Commercial 24-App Native Catalog & Productivity Suite Core (`gfx/office_suite.rs`).
//!
//! 100% pure-integer `#![no_std]` implementation providing:
//! 1. 24-app commercial native catalog (`COMMERCIAL_APP_CATALOG`) with RAM budgets & sandbox caps.
//! 2. WMOS Sheets: fixed-point (`x100`) spreadsheet formula engine (`SUM`, `AVG`, `MIN`, `MAX`,
//!    `COUNT`, `ABS`, `IF`, arithmetic precedence, and DFS cycle detection).
//! 3. WMOS Docs: structured block document editor with multi-level undo/redo, word/character
//!    counters, and Markdown export.
//! 4. WMOS Mail: RFC 5322 email parser (header folding + CRLF/LF) and multi-folder thread store.
//! 5. WMOS Photo Studio: non-destructive pure-integer ARGB8888 filter pipeline (brightness,
//!    contrast, sepia, Rec.709 grayscale, 3x3 sharpen kernel, horizontal flip).
//! 6. WMOS Code IDE: syntax tokenizer and line diagnostics for Rust, C, JavaScript, and Lua.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Exact serial marker emitted when [`office_suite_selftest`] completes successfully.
#[allow(dead_code)]
pub const SELFTEST_OK_MARKER: &str =
    "[wmos] office_suite selftest ok apps=24 sheets=ok docs=ok mail=ok photo=ok ide=ok";

// ============================================================================
// 1. 24-App Commercial Native App Catalog
// ============================================================================

/// Sandbox capability bit: read access to permitted VFS paths (matches `sandbox::CAP_FS_READ`).
#[allow(dead_code)]
pub const APP_CAP_FS_READ: u32 = 1 << 0;
/// Sandbox capability bit: write access to permitted VFS paths (matches `sandbox::CAP_FS_WRITE`).
#[allow(dead_code)]
pub const APP_CAP_FS_WRITE: u32 = 1 << 1;
/// Sandbox capability bit: outbound/inbound network sockets (matches `sandbox::CAP_NET`).
#[allow(dead_code)]
pub const APP_CAP_NET: u32 = 1 << 2;
/// Sandbox capability bit: child process / toolchain execution (matches `sandbox::CAP_EXEC`).
#[allow(dead_code)]
pub const APP_CAP_EXEC: u32 = 1 << 3;
/// Sandbox capability bit: filesystem snapshot & backup control (matches `sandbox::CAP_SNAP`).
#[allow(dead_code)]
pub const APP_CAP_SNAP: u32 = 1 << 4;
/// Sandbox capability bit: CoreAudio playback/capture graph access.
#[allow(dead_code)]
pub const APP_CAP_AUDIO: u32 = 1 << 5;
/// Sandbox capability bit: hardware-accelerated GPU / compositor surfaces.
#[allow(dead_code)]
pub const APP_CAP_GPU: u32 = 1 << 6;
/// Sandbox capability bit: FIDO2 / Passkey / hardware keystore access.
#[allow(dead_code)]
pub const APP_CAP_CRYPTO: u32 = 1 << 7;

/// Metadata specification for a native WMOS commercial desktop application.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommercialAppSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub zh_name: &'static str,
    pub category: &'static str,
    pub min_ram_mib: u32,
    pub sandbox_caps: u32,
}

/// Ordered commercial application categories represented in [`COMMERCIAL_APP_CATALOG`].
#[allow(dead_code)]
pub const COMMERCIAL_APP_CATEGORIES: [&str; 5] = [
    "Productivity",
    "Media & Creative",
    "Developer",
    "System & Security",
    "Communication",
];

/// Complete 24-app WMOS commercial native application catalog across 5 categories.
#[allow(dead_code)]
pub const COMMERCIAL_APP_CATALOG: [CommercialAppSpec; 24] = [
    // Productivity (6)
    CommercialAppSpec {
        id: "wmos.docs",
        name: "WMOS Docs",
        zh_name: "文稿",
        category: "Productivity",
        min_ram_mib: 48,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE,
    },
    CommercialAppSpec {
        id: "wmos.sheets",
        name: "WMOS Sheets",
        zh_name: "表格",
        category: "Productivity",
        min_ram_mib: 64,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE,
    },
    CommercialAppSpec {
        id: "wmos.slides",
        name: "WMOS Slides",
        zh_name: "演示文稿",
        category: "Productivity",
        min_ram_mib: 64,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_GPU,
    },
    CommercialAppSpec {
        id: "wmos.notes",
        name: "WMOS Notes",
        zh_name: "备忘录",
        category: "Productivity",
        min_ram_mib: 24,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE,
    },
    CommercialAppSpec {
        id: "wmos.mail",
        name: "WMOS Mail",
        zh_name: "邮件",
        category: "Productivity",
        min_ram_mib: 48,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_NET | APP_CAP_CRYPTO,
    },
    CommercialAppSpec {
        id: "wmos.calendar",
        name: "WMOS Calendar",
        zh_name: "日历",
        category: "Productivity",
        min_ram_mib: 24,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE,
    },
    // Media & Creative (4)
    CommercialAppSpec {
        id: "wmos.photo_studio",
        name: "Photos Studio",
        zh_name: "照片工作室",
        category: "Media & Creative",
        min_ram_mib: 128,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_GPU,
    },
    CommercialAppSpec {
        id: "wmos.music",
        name: "WMOS Music",
        zh_name: "音乐",
        category: "Media & Creative",
        min_ram_mib: 48,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_AUDIO | APP_CAP_NET,
    },
    CommercialAppSpec {
        id: "wmos.video_player",
        name: "Video Player",
        zh_name: "视频播放器",
        category: "Media & Creative",
        min_ram_mib: 96,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_AUDIO | APP_CAP_GPU,
    },
    CommercialAppSpec {
        id: "wmos.vector_draw",
        name: "Vector SVG Draw",
        zh_name: "矢量绘图",
        category: "Media & Creative",
        min_ram_mib: 64,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_GPU,
    },
    // Developer (4)
    CommercialAppSpec {
        id: "wmos.terminal",
        name: "Terminal",
        zh_name: "终端",
        category: "Developer",
        min_ram_mib: 32,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_EXEC,
    },
    CommercialAppSpec {
        id: "wmos.code_ide",
        name: "Code IDE",
        zh_name: "代码编辑器",
        category: "Developer",
        min_ram_mib: 128,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_EXEC,
    },
    CommercialAppSpec {
        id: "wmos.hex_inspector",
        name: "Hex/ELF Inspector",
        zh_name: "十六进制分析器",
        category: "Developer",
        min_ram_mib: 32,
        sandbox_caps: APP_CAP_FS_READ,
    },
    CommercialAppSpec {
        id: "wmos.sdk_builder",
        name: "SDK Builder",
        zh_name: "SDK 构建器",
        category: "Developer",
        min_ram_mib: 128,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_EXEC | APP_CAP_NET,
    },
    // System & Security (7)
    CommercialAppSpec {
        id: "wmos.finder",
        name: "Finder",
        zh_name: "访达",
        category: "System & Security",
        min_ram_mib: 32,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE,
    },
    CommercialAppSpec {
        id: "wmos.settings",
        name: "Settings",
        zh_name: "系统设置",
        category: "System & Security",
        min_ram_mib: 32,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_NET,
    },
    CommercialAppSpec {
        id: "wmos.activity_monitor",
        name: "Activity Monitor",
        zh_name: "活动监视器",
        category: "System & Security",
        min_ram_mib: 24,
        sandbox_caps: APP_CAP_FS_READ,
    },
    CommercialAppSpec {
        id: "wmos.disk_utility",
        name: "Disk Utility",
        zh_name: "磁盘工具",
        category: "System & Security",
        min_ram_mib: 32,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_SNAP,
    },
    CommercialAppSpec {
        id: "wmos.time_machine",
        name: "Time Machine",
        zh_name: "时间机器",
        category: "System & Security",
        min_ram_mib: 48,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_SNAP,
    },
    CommercialAppSpec {
        id: "wmos.passkey_vault",
        name: "Passkey Vault",
        zh_name: "通行密钥库",
        category: "System & Security",
        min_ram_mib: 24,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_CRYPTO,
    },
    CommercialAppSpec {
        id: "wmos.firewall_vpn",
        name: "Firewall/VPN",
        zh_name: "防火墙与 VPN",
        category: "System & Security",
        min_ram_mib: 32,
        sandbox_caps: APP_CAP_NET | APP_CAP_CRYPTO,
    },
    // Communication (3)
    CommercialAppSpec {
        id: "wmos.qq",
        name: "WMOS QQ",
        zh_name: "WMOS QQ",
        category: "Communication",
        min_ram_mib: 64,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_NET | APP_CAP_AUDIO,
    },
    CommercialAppSpec {
        id: "wmos.browser_v6",
        name: "Browser v6",
        zh_name: "浏览器 v6",
        category: "Communication",
        min_ram_mib: 192,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_NET | APP_CAP_GPU | APP_CAP_AUDIO,
    },
    CommercialAppSpec {
        id: "wmos.softbus_drop",
        name: "SoftBus Drop",
        zh_name: "软总线隔空投送",
        category: "Communication",
        min_ram_mib: 32,
        sandbox_caps: APP_CAP_FS_READ | APP_CAP_FS_WRITE | APP_CAP_NET | APP_CAP_CRYPTO,
    },
];

/// Looks up a commercial app specification by its reverse-DNS identifier (e.g. `"wmos.sheets"`).
#[allow(dead_code)]
pub fn find_catalog_app(id: &str) -> Option<&'static CommercialAppSpec> {
    COMMERCIAL_APP_CATALOG.iter().find(|spec| spec.id == id)
}

/// Returns all commercial apps belonging to `category`.
#[allow(dead_code)]
pub fn apps_in_category(category: &str) -> Vec<&'static CommercialAppSpec> {
    COMMERCIAL_APP_CATALOG
        .iter()
        .filter(|spec| spec.category == category)
        .collect()
}

// ============================================================================
// 2. WMOS Sheets — Pure-Integer Fixed-Point (x100) Spreadsheet Engine
// ============================================================================

/// Fixed-point denominator for WMOS Sheets (`100` represents `1.00`).
#[allow(dead_code)]
pub const SHEET_FIXED_SCALE: i64 = 100;

const SHEET_MAX_COL: u8 = 25; // 'A' (0) .. 'Z' (25)
const SHEET_MIN_ROW: u16 = 1;
const SHEET_MAX_ROW: u16 = 99;
const SHEET_MAX_EVAL_DEPTH: usize = 64;

/// Validated spreadsheet cell coordinate (`A1`..`Z99`, where `col` is `0..=25` and `row` is `1..=99`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CellCoord {
    pub col: u8,
    pub row: u16,
}

#[allow(dead_code)]
impl CellCoord {
    /// Constructs a validated cell coordinate, returning `None` if outside `A1`..`Z99`.
    pub const fn new(col: u8, row: u16) -> Option<Self> {
        if col <= SHEET_MAX_COL && row >= SHEET_MIN_ROW && row <= SHEET_MAX_ROW {
            Some(Self { col, row })
        } else {
            None
        }
    }

    /// Parses an A1-notation reference (case-insensitive, `"A1"`..`"Z99"`).
    pub fn parse(s: &str) -> Option<Self> {
        let bytes = s.trim().as_bytes();
        if bytes.len() < 2 || bytes.len() > 3 {
            return None;
        }
        let col_byte = bytes[0].to_ascii_uppercase();
        if !col_byte.is_ascii_uppercase() {
            return None;
        }
        let col = col_byte - b'A';
        let mut row: u16 = 0;
        for &b in &bytes[1..] {
            if !b.is_ascii_digit() {
                return None;
            }
            row = row.checked_mul(10)?.checked_add((b - b'0') as u16)?;
        }
        Self::new(col, row)
    }

    /// Formats this coordinate back to canonical uppercase A1 notation (e.g. `"B12"`).
    pub fn to_a1(self) -> String {
        let col_ch = (b'A' + self.col.min(SHEET_MAX_COL)) as char;
        format!("{}{}", col_ch, self.row)
    }
}

/// Formats a fixed-point (`x100`) integer value as a decimal string (e.g. `1250` -> `"12.50"`).
#[allow(dead_code)]
pub fn format_fixed100(value: i64) -> String {
    let v = value as i128;
    let neg = v < 0;
    let mag = if neg { -v } else { v };
    let whole = mag / 100;
    let frac = mag % 100;
    if neg {
        format!("-{}.{:02}", whole, frac)
    } else {
        format!("{}.{:02}", whole, frac)
    }
}

/// Parses an integer or decimal literal into fixed-point `x100` (`i64`) using pure integer math.
#[allow(dead_code)]
pub fn parse_fixed100(raw: &str) -> Result<i64, &'static str> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty_number");
    }
    let bytes = s.as_bytes();
    let mut idx = 0usize;
    let mut neg = false;
    if bytes[idx] == b'-' {
        neg = true;
        idx += 1;
    } else if bytes[idx] == b'+' {
        idx += 1;
    }
    if idx >= bytes.len() {
        return Err("invalid_number");
    }

    let mut whole: i128 = 0;
    let mut saw_int_digit = false;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        saw_int_digit = true;
        whole = whole
            .checked_mul(10)
            .and_then(|v| v.checked_add((bytes[idx] - b'0') as i128))
            .ok_or("overflow")?;
        idx += 1;
    }

    let mut frac: i128 = 0;
    let mut saw_frac_digit = false;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let mut frac_digits = 0u8;
        let mut round_up = false;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            saw_frac_digit = true;
            let d = (bytes[idx] - b'0') as i128;
            if frac_digits == 0 {
                frac += d * 10;
            } else if frac_digits == 1 {
                frac += d;
            } else if frac_digits == 2 && d >= 5 {
                round_up = true;
            }
            frac_digits = frac_digits.saturating_add(1);
            idx += 1;
        }
        if round_up {
            frac += 1;
        }
    }

    if idx != bytes.len() || (!saw_int_digit && !saw_frac_digit) {
        return Err("invalid_number");
    }

    let scaled = whole
        .checked_mul(SHEET_FIXED_SCALE as i128)
        .and_then(|v| v.checked_add(frac))
        .ok_or("overflow")?;
    let signed = if neg { -scaled } else { scaled };
    i64::try_from(signed).map_err(|_| "overflow")
}

#[inline]
fn fixed100_mul(a: i64, b: i64) -> Result<i64, &'static str> {
    let prod = (a as i128) * (b as i128);
    let rounded = if prod >= 0 {
        (prod + 50) / 100
    } else {
        (prod - 50) / 100
    };
    i64::try_from(rounded).map_err(|_| "overflow")
}

#[inline]
fn fixed100_div(a: i64, b: i64) -> Result<i64, &'static str> {
    if b == 0 {
        return Err("div_by_zero");
    }
    let num = (a as i128) * 100;
    let den = b as i128;
    let q = num / den;
    i64::try_from(q).map_err(|_| "overflow")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FormulaTok {
    Number(i64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
    Comma,
    Colon,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

fn tokenize_formula(expr: &str) -> Result<Vec<FormulaTok>, &'static str> {
    let bytes = expr.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b.is_ascii_digit() || (b == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            let mut seen_dot = false;
            while i < bytes.len() {
                let c = bytes[i];
                if c.is_ascii_digit() {
                    i += 1;
                } else if c == b'.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            let val = parse_fixed100(&expr[start..i])?;
            out.push(FormulaTok::Number(val));
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(FormulaTok::Ident(String::from(&expr[start..i])));
            continue;
        }
        match b {
            b'+' => {
                out.push(FormulaTok::Plus);
                i += 1;
            }
            b'-' => {
                out.push(FormulaTok::Minus);
                i += 1;
            }
            b'*' => {
                out.push(FormulaTok::Star);
                i += 1;
            }
            b'/' => {
                out.push(FormulaTok::Slash);
                i += 1;
            }
            b'(' => {
                out.push(FormulaTok::LParen);
                i += 1;
            }
            b')' => {
                out.push(FormulaTok::RParen);
                i += 1;
            }
            b',' => {
                out.push(FormulaTok::Comma);
                i += 1;
            }
            b':' => {
                out.push(FormulaTok::Colon);
                i += 1;
            }
            b'=' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    i += 2;
                } else {
                    i += 1;
                }
                out.push(FormulaTok::Eq);
            }
            b'!' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(FormulaTok::Ne);
                    i += 2;
                } else {
                    return Err("unexpected_token");
                }
            }
            b'<' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(FormulaTok::Le);
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    out.push(FormulaTok::Ne);
                    i += 2;
                } else {
                    out.push(FormulaTok::Lt);
                    i += 1;
                }
            }
            b'>' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'=' {
                    out.push(FormulaTok::Ge);
                    i += 2;
                } else {
                    out.push(FormulaTok::Gt);
                    i += 1;
                }
            }
            _ => return Err("unexpected_token"),
        }
    }
    Ok(out)
}

/// Pure-integer fixed-point (`x100`) spreadsheet workbook with formula evaluation and cycle detection.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct Spreadsheet {
    cells: BTreeMap<CellCoord, String>,
}

#[allow(dead_code)]
impl Spreadsheet {
    /// Creates an empty spreadsheet (`A1`..`Z99`).
    pub fn new() -> Self {
        Self {
            cells: BTreeMap::new(),
        }
    }

    /// Sets the raw content of `coord` (numeric literal like `"42"` / `"12.5"`, formula `"=..."`, or label).
    pub fn set_cell(&mut self, coord: CellCoord, content: &str) {
        let trimmed = content.trim();
        if trimmed.is_empty() {
            self.cells.remove(&coord);
        } else {
            self.cells.insert(coord, String::from(trimmed));
        }
    }

    /// Sets a cell addressed by A1 notation (e.g. `"A1"`, `"=SUM(A1:A5)"`).
    pub fn set_a1(&mut self, a1: &str, content: &str) -> Result<(), &'static str> {
        let coord = CellCoord::parse(a1).ok_or("invalid_coord")?;
        self.set_cell(coord, content);
        Ok(())
    }

    /// Stores an integer value directly into `coord` (scaled automatically to `value * 100`).
    pub fn set_int(&mut self, coord: CellCoord, value: i64) {
        self.cells.insert(coord, format!("{}", value));
    }

    /// Stores a pre-scaled fixed-point (`x100`) value directly into `coord`.
    pub fn set_fixed100(&mut self, coord: CellCoord, value_x100: i64) {
        self.cells.insert(coord, format_fixed100(value_x100));
    }

    /// Clears a cell from the grid.
    pub fn clear_cell(&mut self, coord: CellCoord) {
        self.cells.remove(&coord);
    }

    /// Returns the raw text or formula stored at `coord`, if populated.
    pub fn raw_cell(&self, coord: CellCoord) -> Option<&str> {
        self.cells.get(&coord).map(String::as_str)
    }

    /// Returns the number of populated cells in the spreadsheet.
    pub fn cell_count(&self) -> usize {
        self.cells.len()
    }

    /// Evaluates `coord` into a fixed-point `x100` integer, returning `Err("circular_ref")` on cycles.
    pub fn eval_cell(&self, coord: CellCoord) -> Result<i64, &'static str> {
        let mut visiting = BTreeSet::new();
        let mut memo = BTreeMap::new();
        self.eval_cell_inner(coord, &mut visiting, &mut memo, 0)
    }

    /// Evaluates a cell addressed by A1 notation into a fixed-point `x100` integer.
    pub fn eval_a1(&self, a1: &str) -> Result<i64, &'static str> {
        let coord = CellCoord::parse(a1).ok_or("invalid_coord")?;
        self.eval_cell(coord)
    }

    /// Evaluates all currently populated cells, preserving per-cell error diagnostics.
    pub fn eval_all(&self) -> BTreeMap<CellCoord, Result<i64, &'static str>> {
        let mut out = BTreeMap::new();
        for &coord in self.cells.keys() {
            out.insert(coord, self.eval_cell(coord));
        }
        out
    }

    fn eval_cell_inner(
        &self,
        coord: CellCoord,
        visiting: &mut BTreeSet<CellCoord>,
        memo: &mut BTreeMap<CellCoord, i64>,
        depth: usize,
    ) -> Result<i64, &'static str> {
        if depth > SHEET_MAX_EVAL_DEPTH {
            return Err("eval_depth_exceeded");
        }
        if let Some(&cached) = memo.get(&coord) {
            return Ok(cached);
        }
        if !visiting.insert(coord) {
            return Err("circular_ref");
        }

        let res = match self.cells.get(&coord) {
            None => Ok(0),
            Some(raw) => {
                if let Some(formula) = raw.strip_prefix('=') {
                    let tokens = tokenize_formula(formula)?;
                    let mut parser = FormulaParser {
                        sheet: self,
                        tokens: &tokens,
                        pos: 0,
                        visiting,
                        memo,
                        depth: depth + 1,
                    };
                    let val = parser.parse_comparison()?;
                    if parser.pos != parser.tokens.len() {
                        Err("trailing_tokens")
                    } else {
                        Ok(val)
                    }
                } else {
                    parse_fixed100(raw).map_err(|_| "not_a_number")
                }
            }
        };

        visiting.remove(&coord);
        if let Ok(val) = res {
            memo.insert(coord, val);
        }
        res
    }
}

struct FormulaParser<'a> {
    sheet: &'a Spreadsheet,
    tokens: &'a [FormulaTok],
    pos: usize,
    visiting: &'a mut BTreeSet<CellCoord>,
    memo: &'a mut BTreeMap<CellCoord, i64>,
    depth: usize,
}

impl<'a> FormulaParser<'a> {
    fn peek(&self) -> Option<&FormulaTok> {
        self.tokens.get(self.pos)
    }

    fn peek_at(&self, offset: usize) -> Option<&FormulaTok> {
        self.tokens.get(self.pos + offset)
    }

    fn parse_comparison(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_additive()?;
        while let Some(tok) = self.peek() {
            let op = match tok {
                FormulaTok::Eq => 0u8,
                FormulaTok::Ne => 1,
                FormulaTok::Lt => 2,
                FormulaTok::Le => 3,
                FormulaTok::Gt => 4,
                FormulaTok::Ge => 5,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_additive()?;
            let truth = match op {
                0 => lhs == rhs,
                1 => lhs != rhs,
                2 => lhs < rhs,
                3 => lhs <= rhs,
                4 => lhs > rhs,
                _ => lhs >= rhs,
            };
            lhs = if truth { SHEET_FIXED_SCALE } else { 0 };
        }
        Ok(lhs)
    }

    fn parse_additive(&mut self) -> Result<i64, &'static str> {
        let mut acc = self.parse_multiplicative()?;
        while let Some(tok) = self.peek() {
            match tok {
                FormulaTok::Plus => {
                    self.pos += 1;
                    let rhs = self.parse_multiplicative()?;
                    acc = acc.checked_add(rhs).ok_or("overflow")?;
                }
                FormulaTok::Minus => {
                    self.pos += 1;
                    let rhs = self.parse_multiplicative()?;
                    acc = acc.checked_sub(rhs).ok_or("overflow")?;
                }
                _ => break,
            }
        }
        Ok(acc)
    }

    fn parse_multiplicative(&mut self) -> Result<i64, &'static str> {
        let mut acc = self.parse_unary()?;
        while let Some(tok) = self.peek() {
            match tok {
                FormulaTok::Star => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    acc = fixed100_mul(acc, rhs)?;
                }
                FormulaTok::Slash => {
                    self.pos += 1;
                    let rhs = self.parse_unary()?;
                    acc = fixed100_div(acc, rhs)?;
                }
                _ => break,
            }
        }
        Ok(acc)
    }

    fn parse_unary(&mut self) -> Result<i64, &'static str> {
        match self.peek() {
            Some(FormulaTok::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(FormulaTok::Minus) => {
                self.pos += 1;
                let v = self.parse_unary()?;
                v.checked_neg().ok_or("overflow")
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<i64, &'static str> {
        match self.peek().cloned() {
            Some(FormulaTok::Number(n)) => {
                self.pos += 1;
                Ok(n)
            }
            Some(FormulaTok::LParen) => {
                self.pos += 1;
                let val = self.parse_comparison()?;
                if !matches!(self.peek(), Some(FormulaTok::RParen)) {
                    return Err("missing_rparen");
                }
                self.pos += 1;
                Ok(val)
            }
            Some(FormulaTok::Ident(name)) => {
                self.pos += 1;
                if matches!(self.peek(), Some(FormulaTok::LParen)) {
                    self.parse_function_call(&name)
                } else {
                    let coord = CellCoord::parse(&name).ok_or("invalid_ref")?;
                    self.sheet
                        .eval_cell_inner(coord, self.visiting, self.memo, self.depth)
                }
            }
            _ => Err("unexpected_token"),
        }
    }

    fn skip_balanced_arg(&mut self) -> Result<(), &'static str> {
        let mut paren_depth = 0usize;
        while let Some(tok) = self.peek() {
            match tok {
                FormulaTok::LParen => {
                    paren_depth += 1;
                    self.pos += 1;
                }
                FormulaTok::RParen => {
                    if paren_depth == 0 {
                        return Ok(());
                    }
                    paren_depth -= 1;
                    self.pos += 1;
                }
                FormulaTok::Comma if paren_depth == 0 => return Ok(()),
                _ => self.pos += 1,
            }
        }
        Err("missing_rparen")
    }

    fn parse_function_call(&mut self, name: &str) -> Result<i64, &'static str> {
        // Consume '('
        self.pos += 1;
        let upper = name.to_ascii_uppercase();
        if upper == "IF" {
            let cond = self.parse_comparison()?;
            if !matches!(self.peek(), Some(FormulaTok::Comma)) {
                return Err("if_arity");
            }
            self.pos += 1;
            let result = if cond != 0 {
                let then_val = self.parse_comparison()?;
                if !matches!(self.peek(), Some(FormulaTok::Comma)) {
                    return Err("if_arity");
                }
                self.pos += 1;
                self.skip_balanced_arg()?;
                then_val
            } else {
                self.skip_balanced_arg()?;
                if !matches!(self.peek(), Some(FormulaTok::Comma)) {
                    return Err("if_arity");
                }
                self.pos += 1;
                self.parse_comparison()?
            };
            if !matches!(self.peek(), Some(FormulaTok::RParen)) {
                return Err("missing_rparen");
            }
            self.pos += 1;
            return Ok(result);
        }

        if upper == "ABS" {
            let v = self.parse_comparison()?;
            if !matches!(self.peek(), Some(FormulaTok::RParen)) {
                return Err("missing_rparen");
            }
            self.pos += 1;
            return v.checked_abs().ok_or("overflow");
        }

        let mut values: Vec<i64> = Vec::new();
        if !matches!(self.peek(), Some(FormulaTok::RParen)) {
            loop {
                if let (
                    Some(FormulaTok::Ident(start_s)),
                    Some(FormulaTok::Colon),
                    Some(FormulaTok::Ident(end_s)),
                ) = (self.peek().cloned(), self.peek_at(1), self.peek_at(2).cloned())
                {
                    let start = CellCoord::parse(&start_s).ok_or("invalid_range")?;
                    let end = CellCoord::parse(&end_s).ok_or("invalid_range")?;
                    self.pos += 3;
                    let c0 = start.col.min(end.col);
                    let c1 = start.col.max(end.col);
                    let r0 = start.row.min(end.row);
                    let r1 = start.row.max(end.row);
                    for col in c0..=c1 {
                        for row in r0..=r1 {
                            let c = CellCoord { col, row };
                            if self.visiting.contains(&c) {
                                return Err("circular_ref");
                            }
                            if let Some(raw) = self.sheet.cells.get(&c) {
                                if raw.starts_with('=') {
                                    let val = self.sheet.eval_cell_inner(
                                        c,
                                        self.visiting,
                                        self.memo,
                                        self.depth,
                                    )?;
                                    values.push(val);
                                } else if let Ok(val) = parse_fixed100(raw) {
                                    values.push(val);
                                }
                            }
                        }
                    }
                } else {
                    let val = self.parse_comparison()?;
                    values.push(val);
                }

                if matches!(self.peek(), Some(FormulaTok::Comma)) {
                    self.pos += 1;
                } else {
                    break;
                }
            }
        }

        if !matches!(self.peek(), Some(FormulaTok::RParen)) {
            return Err("missing_rparen");
        }
        self.pos += 1;

        match upper.as_str() {
            "SUM" => {
                let mut sum: i128 = 0;
                for v in values {
                    sum += v as i128;
                }
                i64::try_from(sum).map_err(|_| "overflow")
            }
            "AVG" | "AVERAGE" => {
                if values.is_empty() {
                    return Ok(0);
                }
                let mut sum: i128 = 0;
                for &v in &values {
                    sum += v as i128;
                }
                let avg = sum / (values.len() as i128);
                i64::try_from(avg).map_err(|_| "overflow")
            }
            "MIN" => Ok(values.into_iter().min().unwrap_or(0)),
            "MAX" => Ok(values.into_iter().max().unwrap_or(0)),
            "COUNT" => {
                let n = (values.len() as i128) * (SHEET_FIXED_SCALE as i128);
                i64::try_from(n).map_err(|_| "overflow")
            }
            _ => Err("unknown_function"),
        }
    }
}

// ============================================================================
// 3. WMOS Docs — Rich Block Document Engine
// ============================================================================

const DOCS_MAX_UNDO_DEPTH: usize = 64;

/// Structured rich-text block within a WMOS Docs document.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocBlock {
    Heading { level: u8, text: String },
    Paragraph { text: String },
    Bullet { text: String },
    Code { language: String, code: String },
}

#[allow(dead_code)]
impl DocBlock {
    /// Creates a heading block with `level` clamped to `1..=6`.
    pub fn heading(level: u8, text: &str) -> Self {
        Self::Heading {
            level: level.clamp(1, 6),
            text: String::from(text),
        }
    }

    /// Creates a plain paragraph block.
    pub fn paragraph(text: &str) -> Self {
        Self::Paragraph {
            text: String::from(text),
        }
    }

    /// Creates a bullet-list item block.
    pub fn bullet(text: &str) -> Self {
        Self::Bullet {
            text: String::from(text),
        }
    }

    /// Creates a fenced code block with an optional language tag.
    pub fn code(language: &str, code: &str) -> Self {
        Self::Code {
            language: String::from(language),
            code: String::from(code),
        }
    }

    fn content_str(&self) -> &str {
        match self {
            Self::Heading { text, .. }
            | Self::Paragraph { text }
            | Self::Bullet { text } => text.as_str(),
            Self::Code { code, .. } => code.as_str(),
        }
    }
}

/// Summary statistics for a WMOS Docs document.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocStats {
    pub block_count: usize,
    pub word_count: usize,
    pub char_count: usize,
}

/// Rich block document editor with multi-level undo/redo and Markdown serialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct DocsEditor {
    blocks: Vec<DocBlock>,
    undo_stack: Vec<Vec<DocBlock>>,
    redo_stack: Vec<Vec<DocBlock>>,
}

#[allow(dead_code)]
impl DocsEditor {
    /// Creates an empty document with an empty undo/redo history.
    pub fn new() -> Self {
        Self {
            blocks: Vec::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
        }
    }

    fn snapshot_for_undo(&mut self) {
        if self.undo_stack.len() >= DOCS_MAX_UNDO_DEPTH {
            self.undo_stack.remove(0);
        }
        self.undo_stack.push(self.blocks.clone());
        self.redo_stack.clear();
    }

    /// Appends any [`DocBlock`] and returns its zero-based block index.
    pub fn push_block(&mut self, block: DocBlock) -> usize {
        self.snapshot_for_undo();
        let normalized = match block {
            DocBlock::Heading { level, text } => DocBlock::Heading {
                level: level.clamp(1, 6),
                text,
            },
            other => other,
        };
        self.blocks.push(normalized);
        self.blocks.len() - 1
    }

    /// Appends a heading block (clamping `level` to `1..=6`) and returns its index.
    pub fn push_heading(&mut self, level: u8, text: &str) -> usize {
        self.push_block(DocBlock::heading(level, text))
    }

    /// Appends a paragraph block and returns its index.
    pub fn push_paragraph(&mut self, text: &str) -> usize {
        self.push_block(DocBlock::paragraph(text))
    }

    /// Appends a bullet item block and returns its index.
    pub fn push_bullet(&mut self, text: &str) -> usize {
        self.push_block(DocBlock::bullet(text))
    }

    /// Appends a fenced code block and returns its index.
    pub fn push_code(&mut self, language: &str, code: &str) -> usize {
        self.push_block(DocBlock::code(language, code))
    }

    /// Inserts a block at `index` (`0..=blocks.len()`).
    pub fn insert_block(&mut self, index: usize, block: DocBlock) -> Result<(), &'static str> {
        if index > self.blocks.len() {
            return Err("index_out_of_bounds");
        }
        self.snapshot_for_undo();
        let normalized = match block {
            DocBlock::Heading { level, text } => DocBlock::Heading {
                level: level.clamp(1, 6),
                text,
            },
            other => other,
        };
        self.blocks.insert(index, normalized);
        Ok(())
    }

    /// Replaces the block at `index` in place, recording an undo snapshot.
    pub fn update_block(&mut self, index: usize, block: DocBlock) -> Result<(), &'static str> {
        if index >= self.blocks.len() {
            return Err("index_out_of_bounds");
        }
        self.snapshot_for_undo();
        let normalized = match block {
            DocBlock::Heading { level, text } => DocBlock::Heading {
                level: level.clamp(1, 6),
                text,
            },
            other => other,
        };
        self.blocks[index] = normalized;
        Ok(())
    }

    /// Removes and returns the block at `index`, recording an undo snapshot.
    pub fn remove_block(&mut self, index: usize) -> Option<DocBlock> {
        if index >= self.blocks.len() {
            return None;
        }
        self.snapshot_for_undo();
        Some(self.blocks.remove(index))
    }

    /// Reverts the most recent edit; returns `false` when no undo state exists.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.blocks.clone());
        self.blocks = prev;
        true
    }

    /// Re-applies the most recently undone edit; returns `false` when redo stack is empty.
    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.blocks.clone());
        self.blocks = next;
        true
    }

    /// Returns whether at least one undo snapshot is available.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// Returns whether at least one redo snapshot is available.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Returns the number of stored undo levels.
    pub fn undo_depth(&self) -> usize {
        self.undo_stack.len()
    }

    /// Returns the number of stored redo levels.
    pub fn redo_depth(&self) -> usize {
        self.redo_stack.len()
    }

    /// Returns an immutable slice of all document blocks.
    pub fn blocks(&self) -> &[DocBlock] {
        &self.blocks
    }

    /// Counts whitespace-delimited words across all document blocks.
    pub fn word_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|b| b.content_str().split_whitespace().count())
            .sum()
    }

    /// Counts UTF-8 Unicode scalar characters across all document blocks.
    pub fn char_count(&self) -> usize {
        self.blocks
            .iter()
            .map(|b| b.content_str().chars().count())
            .sum()
    }

    /// Returns aggregate block, word, and character counts.
    pub fn stats(&self) -> DocStats {
        DocStats {
            block_count: self.blocks.len(),
            word_count: self.word_count(),
            char_count: self.char_count(),
        }
    }

    /// Exports the entire document to clean CommonMark/GitHub-Flavored Markdown.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        for (i, block) in self.blocks.iter().enumerate() {
            if i > 0 {
                let prev_is_bullet = matches!(self.blocks[i - 1], DocBlock::Bullet { .. });
                let cur_is_bullet = matches!(block, DocBlock::Bullet { .. });
                if prev_is_bullet && cur_is_bullet {
                    out.push('\n');
                } else {
                    out.push_str("\n\n");
                }
            }
            match block {
                DocBlock::Heading { level, text } => {
                    for _ in 0..(*level).clamp(1, 6) {
                        out.push('#');
                    }
                    out.push(' ');
                    out.push_str(text);
                }
                DocBlock::Paragraph { text } => {
                    out.push_str(text);
                }
                DocBlock::Bullet { text } => {
                    out.push_str("- ");
                    out.push_str(text);
                }
                DocBlock::Code { language, code } => {
                    out.push_str("```");
                    out.push_str(language);
                    out.push('\n');
                    out.push_str(code);
                    out.push_str("\n```");
                }
            }
        }
        out
    }
}

// ============================================================================
// 4. WMOS Mail — RFC 5322 Email Parser & Thread Store
// ============================================================================

/// Standard WMOS Mail mailbox folders.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum MailFolder {
    Inbox,
    Sent,
    Archive,
    Trash,
}

/// Parsed RFC 5322 email message stored inside [`MailBox`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailMessage {
    pub uid: u64,
    pub folder: MailFolder,
    pub read: bool,
    pub from: String,
    pub to: String,
    pub subject: String,
    pub date: String,
    pub message_id: String,
    pub in_reply_to: Option<String>,
    pub body: String,
}

/// Parses an RFC 5322 email message (CRLF or LF line endings, folded headers, header/body split).
#[allow(dead_code)]
pub fn parse_rfc5322(raw: &str) -> Result<MailMessage, &'static str> {
    if raw.trim().is_empty() {
        return Err("empty_message");
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    let mut body_start_offset: Option<usize> = None;
    let mut cursor = 0usize;
    let bytes = raw.as_bytes();

    while cursor < bytes.len() {
        let line_start = cursor;
        while cursor < bytes.len() && bytes[cursor] != b'\n' {
            cursor += 1;
        }
        let line_end_no_lf = cursor;
        if cursor < bytes.len() && bytes[cursor] == b'\n' {
            cursor += 1;
        }
        let line = raw[line_start..line_end_no_lf].trim_end_matches('\r');
        if line.is_empty() {
            body_start_offset = Some(cursor);
            break;
        }

        // RFC 5322 Section 2.2.3 header unfolding (leading SP or HTAB)
        if line.starts_with(' ') || line.starts_with('\t') {
            if let Some(last) = headers.last_mut() {
                if !last.1.is_empty() {
                    last.1.push(' ');
                }
                last.1.push_str(line.trim());
            } else {
                return Err("malformed_header_continuation");
            }
        } else if let Some((name, val)) = line.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            if key.is_empty() {
                return Err("empty_header_name");
            }
            headers.push((key, String::from(val.trim())));
        } else {
            return Err("malformed_header_line");
        }
    }

    let mut from = String::new();
    let mut to = String::new();
    let mut subject = String::new();
    let mut date = String::new();
    let mut message_id = String::new();
    let mut in_reply_to: Option<String> = None;

    for (k, v) in headers {
        match k.as_str() {
            "from" => from = v,
            "to" => to = v,
            "subject" => subject = v,
            "date" => date = v,
            "message-id" => message_id = v,
            "in-reply-to" => {
                if !v.is_empty() {
                    in_reply_to = Some(v);
                }
            }
            _ => {}
        }
    }

    if from.is_empty() {
        return Err("missing_from");
    }

    let raw_body = match body_start_offset {
        Some(off) if off <= raw.len() => &raw[off..],
        _ => "",
    };
    let mut body = String::with_capacity(raw_body.len());
    for (idx, part) in raw_body.split('\n').enumerate() {
        if idx > 0 {
            body.push('\n');
        }
        body.push_str(part.trim_end_matches('\r'));
    }

    Ok(MailMessage {
        uid: 0,
        folder: MailFolder::Inbox,
        read: false,
        from,
        to,
        subject,
        date,
        message_id,
        in_reply_to,
        body,
    })
}

fn contains_ascii_case_insensitive(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    for win in h.windows(n.len()) {
        if win
            .iter()
            .zip(n.iter())
            .all(|(&a, &b)| a.to_ascii_lowercase() == b.to_ascii_lowercase())
        {
            return true;
        }
    }
    false
}

/// Multi-folder RFC 5322 email store with thread reconstruction and subject search.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct MailBox {
    messages: Vec<MailMessage>,
    next_uid: u64,
}

#[allow(dead_code)]
impl MailBox {
    /// Creates an empty mailbox across Inbox, Sent, Archive, and Trash.
    pub fn new() -> Self {
        Self {
            messages: Vec::new(),
            next_uid: 1,
        }
    }

    /// Parses a raw RFC 5322 email and stores it in `folder`, returning its assigned UID.
    pub fn ingest_raw(&mut self, folder: MailFolder, raw: &str) -> Result<u64, &'static str> {
        let mut msg = parse_rfc5322(raw)?;
        msg.folder = folder;
        Ok(self.add_message(folder, msg))
    }

    /// Inserts a pre-built [`MailMessage`] into `folder` and returns its assigned UID.
    pub fn add_message(&mut self, folder: MailFolder, mut msg: MailMessage) -> u64 {
        let uid = self.next_uid.max(1);
        self.next_uid = uid.saturating_add(1);
        msg.uid = uid;
        msg.folder = folder;
        self.messages.push(msg);
        uid
    }

    /// Retrieves a message by its unique mailbox UID.
    pub fn get(&self, uid: u64) -> Option<&MailMessage> {
        self.messages.iter().find(|m| m.uid == uid)
    }

    /// Moves a message to a different folder (`Inbox`/`Sent`/`Archive`/`Trash`).
    pub fn move_to_folder(&mut self, uid: u64, folder: MailFolder) -> bool {
        if let Some(m) = self.messages.iter_mut().find(|m| m.uid == uid) {
            m.folder = folder;
            true
        } else {
            false
        }
    }

    /// Updates a message's read/unread status.
    pub fn mark_read(&mut self, uid: u64, read: bool) -> bool {
        if let Some(m) = self.messages.iter_mut().find(|m| m.uid == uid) {
            m.read = read;
            true
        } else {
            false
        }
    }

    /// Permanently deletes a message from the mailbox.
    pub fn delete_permanently(&mut self, uid: u64) -> bool {
        if let Some(pos) = self.messages.iter().position(|m| m.uid == uid) {
            self.messages.remove(pos);
            true
        } else {
            false
        }
    }

    /// Lists all messages currently located in `folder`.
    pub fn list_folder(&self, folder: MailFolder) -> Vec<&MailMessage> {
        self.messages
            .iter()
            .filter(|m| m.folder == folder)
            .collect()
    }

    /// Counts unread messages in `folder`.
    pub fn unread_count(&self, folder: MailFolder) -> usize {
        self.messages
            .iter()
            .filter(|m| m.folder == folder && !m.read)
            .count()
    }

    /// Returns total number of messages across all folders.
    pub fn total_count(&self) -> usize {
        self.messages.len()
    }

    /// Searches all mailbox messages whose `Subject:` matches `query` (case-insensitive substring).
    pub fn search_subject(&self, query: &str) -> Vec<&MailMessage> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        self.messages
            .iter()
            .filter(|m| contains_ascii_case_insensitive(&m.subject, q))
            .collect()
    }

    /// Reconstructs the full conversation thread containing `message_id` (root + replies by `In-Reply-To:`).
    pub fn thread_for(&self, message_id: &str) -> Vec<&MailMessage> {
        if message_id.is_empty() {
            return Vec::new();
        }
        let mut by_id: BTreeMap<&str, &MailMessage> = BTreeMap::new();
        for m in &self.messages {
            if !m.message_id.is_empty() {
                by_id.insert(m.message_id.as_str(), m);
            }
        }

        // Walk upward to root with cycle guard.
        let mut root_id = message_id;
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        while let Some(cur) = by_id.get(root_id) {
            if !seen.insert(root_id) {
                break;
            }
            if let Some(ref parent) = cur.in_reply_to {
                if by_id.contains_key(parent.as_str()) {
                    root_id = parent.as_str();
                    continue;
                }
            }
            break;
        }

        let mut thread_ids: BTreeSet<&str> = BTreeSet::new();
        thread_ids.insert(root_id);
        loop {
            let mut grew = false;
            for m in &self.messages {
                if let Some(ref parent) = m.in_reply_to {
                    if thread_ids.contains(parent.as_str())
                        && !m.message_id.is_empty()
                        && thread_ids.insert(m.message_id.as_str())
                    {
                        grew = true;
                    }
                }
            }
            if !grew {
                break;
            }
        }

        self.messages
            .iter()
            .filter(|m| {
                (!m.message_id.is_empty() && thread_ids.contains(m.message_id.as_str()))
                    || m.in_reply_to
                        .as_deref()
                        .map(|p| thread_ids.contains(p))
                        .unwrap_or(false)
            })
            .collect()
    }
}

// ============================================================================
// 5. WMOS Photo Studio — Non-Destructive Pure-Integer Image Filter Pipeline
// ============================================================================

#[inline]
const fn clamp_u8(v: i32) -> u8 {
    if v < 0 {
        0
    } else if v > 255 {
        255
    } else {
        v as u8
    }
}

#[inline]
const fn pack_argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Non-destructive pure-integer filter stack for `ARGB8888` (`&[u32]`) image buffers.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PhotoEditPipeline {
    pub brightness: i16,
    pub contrast: i16,
    pub sepia: bool,
    pub grayscale: bool,
    pub sharpen: bool,
    pub flip_horizontal: bool,
}

#[allow(dead_code)]
impl PhotoEditPipeline {
    /// Creates an identity (no-op) non-destructive editing pipeline.
    pub const fn new() -> Self {
        Self {
            brightness: 0,
            contrast: 0,
            sepia: false,
            grayscale: false,
            sharpen: false,
            flip_horizontal: false,
        }
    }

    /// Sets brightness adjustment clamped to `-100..=100`.
    pub fn set_brightness(&mut self, value: i16) -> &mut Self {
        self.brightness = value.clamp(-100, 100);
        self
    }

    /// Sets contrast adjustment clamped to `-100..=100`.
    pub fn set_contrast(&mut self, value: i16) -> &mut Self {
        self.contrast = value.clamp(-100, 100);
        self
    }

    /// Enables or disables pure-integer sepia toning.
    pub fn set_sepia(&mut self, enabled: bool) -> &mut Self {
        self.sepia = enabled;
        self
    }

    /// Enables or disables Rec.709 Q10 integer grayscale conversion.
    pub fn set_grayscale(&mut self, enabled: bool) -> &mut Self {
        self.grayscale = enabled;
        self
    }

    /// Enables or disables the 3x3 integer sharpen convolution kernel.
    pub fn set_sharpen(&mut self, enabled: bool) -> &mut Self {
        self.sharpen = enabled;
        self
    }

    /// Enables or disables horizontal mirroring.
    pub fn set_flip_horizontal(&mut self, enabled: bool) -> &mut Self {
        self.flip_horizontal = enabled;
        self
    }

    /// Resets all parameters back to non-destructive identity state.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Returns `true` when all edits are at neutral/off settings.
    pub const fn is_identity(&self) -> bool {
        self.brightness == 0
            && self.contrast == 0
            && !self.sepia
            && !self.grayscale
            && !self.sharpen
            && !self.flip_horizontal
    }

    /// Applies the full filter stack non-destructively into a newly allocated ARGB8888 buffer.
    pub fn apply(
        &self,
        src: &[u32],
        width: usize,
        height: usize,
    ) -> Result<Vec<u32>, &'static str> {
        let total = width.checked_mul(height).ok_or("dimension_overflow")?;
        if width == 0 || height == 0 || src.len() != total {
            return Err("invalid_buffer_dimensions");
        }
        let mut dst = vec![0u32; total];
        self.apply_into(src, &mut dst, width, height)?;
        Ok(dst)
    }

    /// Applies the full filter stack non-destructively from `src` into `dst` without modifying `src`.
    pub fn apply_into(
        &self,
        src: &[u32],
        dst: &mut [u32],
        width: usize,
        height: usize,
    ) -> Result<(), &'static str> {
        let total = width.checked_mul(height).ok_or("dimension_overflow")?;
        if width == 0 || height == 0 || src.len() != total || dst.len() != total {
            return Err("invalid_buffer_dimensions");
        }

        let brightness = self.brightness.clamp(-100, 100) as i32;
        let bright_delta = (brightness * 255) / 100;
        let contrast = self.contrast.clamp(-100, 100) as i32;
        let contrast_q8 = if contrast == 0 {
            256
        } else {
            let c = (contrast * 255) / 100;
            (259 * (c + 255) * 256) / (255 * (259 - c))
        };

        // Pass 1: per-pixel tonal pipeline (brightness -> contrast -> sepia -> grayscale).
        for (out_px, &in_px) in dst.iter_mut().zip(src.iter()) {
            let a = ((in_px >> 24) & 0xFF) as u8;
            let mut r = ((in_px >> 16) & 0xFF) as i32;
            let mut g = ((in_px >> 8) & 0xFF) as i32;
            let mut b = (in_px & 0xFF) as i32;

            if brightness != 0 {
                r = clamp_u8(r + bright_delta) as i32;
                g = clamp_u8(g + bright_delta) as i32;
                b = clamp_u8(b + bright_delta) as i32;
            }

            if contrast != 0 {
                r = clamp_u8((((r - 128) * contrast_q8 + 128) >> 8) + 128) as i32;
                g = clamp_u8((((g - 128) * contrast_q8 + 128) >> 8) + 128) as i32;
                b = clamp_u8((((b - 128) * contrast_q8 + 128) >> 8) + 128) as i32;
            }

            if self.sepia {
                // Q10 integer sepia matrix:
                // R' = 0.393R + 0.769G + 0.189B
                // G' = 0.349R + 0.686G + 0.168B
                // B' = 0.272R + 0.534G + 0.131B
                let sr = clamp_u8((402 * r + 787 * g + 194 * b + 512) >> 10) as i32;
                let sg = clamp_u8((357 * r + 702 * g + 172 * b + 512) >> 10) as i32;
                let sb = clamp_u8((279 * r + 547 * g + 134 * b + 512) >> 10) as i32;
                r = sr;
                g = sg;
                b = sb;
            }

            if self.grayscale {
                // Exact Q10 Rec.709 luminance (218 + 732 + 74 = 1024).
                let y = clamp_u8((218 * r + 732 * g + 74 * b + 512) >> 10) as i32;
                r = y;
                g = y;
                b = y;
            }

            *out_px = pack_argb(a, r as u8, g as u8, b as u8);
        }

        // Pass 2: 3x3 sharpen convolution kernel ([0,-1,0; -1,5,-1; 0,-1,0]) with edge clamping.
        if self.sharpen {
            let tmp = dst.to_vec();
            for y in 0..height {
                let y_up = y.saturating_sub(1);
                let y_dn = (y + 1).min(height - 1);
                for x in 0..width {
                    let x_lt = x.saturating_sub(1);
                    let x_rt = (x + 1).min(width - 1);
                    let c = tmp[y * width + x];
                    let u = tmp[y_up * width + x];
                    let d = tmp[y_dn * width + x];
                    let l = tmp[y * width + x_lt];
                    let ri = tmp[y * width + x_rt];

                    let a = ((c >> 24) & 0xFF) as u8;
                    let nr = clamp_u8(
                        5 * (((c >> 16) & 0xFF) as i32)
                            - (((u >> 16) & 0xFF) as i32)
                            - (((d >> 16) & 0xFF) as i32)
                            - (((l >> 16) & 0xFF) as i32)
                            - (((ri >> 16) & 0xFF) as i32),
                    );
                    let ng = clamp_u8(
                        5 * (((c >> 8) & 0xFF) as i32)
                            - (((u >> 8) & 0xFF) as i32)
                            - (((d >> 8) & 0xFF) as i32)
                            - (((l >> 8) & 0xFF) as i32)
                            - (((ri >> 8) & 0xFF) as i32),
                    );
                    let nb = clamp_u8(
                        5 * ((c & 0xFF) as i32)
                            - ((u & 0xFF) as i32)
                            - ((d & 0xFF) as i32)
                            - ((l & 0xFF) as i32)
                            - ((ri & 0xFF) as i32),
                    );
                    dst[y * width + x] = pack_argb(a, nr, ng, nb);
                }
            }
        }

        // Pass 3: horizontal mirror per scanline.
        if self.flip_horizontal {
            for y in 0..height {
                let row = &mut dst[y * width..(y + 1) * width];
                row.reverse();
            }
        }

        Ok(())
    }
}

// ============================================================================
// 6. WMOS Code IDE — Syntax Tokenizer & Line Diagnostics
// ============================================================================

/// Supported programming languages for WMOS Code IDE syntax highlighting and diagnostics.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeLang {
    Rust,
    C,
    JavaScript,
    Lua,
}

/// Lexical classification of a syntax token produced by [`tokenize_code_line`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeTokenKind {
    Keyword,
    Type,
    StringLit,
    Comment,
    Number,
    Identifier,
    Operator,
    Punctuation,
}

/// Byte-offset span (`[start..end)`) and lexical category of a single line token.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeToken {
    pub kind: CodeTokenKind,
    pub start: usize,
    pub end: usize,
}

/// Diagnostic severity level reported by [`diagnose_code_line`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagSeverity {
    Warning,
    Error,
}

/// Line-level syntax or style diagnostic for WMOS Code IDE.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CodeDiagnostic {
    pub line: usize,
    pub col: usize,
    pub severity: DiagSeverity,
    pub message: &'static str,
}

fn is_keyword(lang: CodeLang, word: &str) -> bool {
    match lang {
        CodeLang::Rust => matches!(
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
                | "in"
                | "as"
                | "break"
                | "continue"
                | "true"
                | "false"
                | "self"
                | "super"
                | "crate"
                | "unsafe"
                | "extern"
                | "ref"
                | "move"
                | "async"
                | "await"
                | "dyn"
        ),
        CodeLang::C => matches!(
            word,
            "if" | "else"
                | "for"
                | "while"
                | "do"
                | "switch"
                | "case"
                | "default"
                | "break"
                | "continue"
                | "return"
                | "struct"
                | "union"
                | "enum"
                | "typedef"
                | "static"
                | "extern"
                | "const"
                | "volatile"
                | "inline"
                | "sizeof"
                | "goto"
                | "auto"
                | "register"
                | "restrict"
        ),
        CodeLang::JavaScript => matches!(
            word,
            "function"
                | "const"
                | "let"
                | "var"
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
                | "return"
                | "class"
                | "extends"
                | "new"
                | "this"
                | "super"
                | "import"
                | "export"
                | "from"
                | "try"
                | "catch"
                | "finally"
                | "throw"
                | "async"
                | "await"
                | "typeof"
                | "instanceof"
                | "in"
                | "of"
                | "true"
                | "false"
                | "null"
                | "undefined"
                | "yield"
        ),
        CodeLang::Lua => matches!(
            word,
            "local"
                | "function"
                | "end"
                | "if"
                | "then"
                | "elseif"
                | "else"
                | "for"
                | "while"
                | "do"
                | "repeat"
                | "until"
                | "in"
                | "return"
                | "break"
                | "and"
                | "or"
                | "not"
                | "true"
                | "false"
                | "nil"
                | "goto"
        ),
    }
}

fn is_builtin_type(lang: CodeLang, word: &str) -> bool {
    match lang {
        CodeLang::Rust => matches!(
            word,
            "u8" | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i16"
                | "i32"
                | "i64"
                | "i128"
                | "isize"
                | "bool"
                | "char"
                | "str"
                | "String"
                | "Vec"
                | "Option"
                | "Result"
                | "Box"
                | "BTreeMap"
                | "BTreeSet"
                | "Self"
        ),
        CodeLang::C => matches!(
            word,
            "void"
                | "char"
                | "short"
                | "int"
                | "long"
                | "signed"
                | "unsigned"
                | "bool"
                | "size_t"
                | "ssize_t"
                | "uint8_t"
                | "uint16_t"
                | "uint32_t"
                | "uint64_t"
                | "int8_t"
                | "int16_t"
                | "int32_t"
                | "int64_t"
                | "uintptr_t"
                | "intptr_t"
                | "FILE"
        ),
        CodeLang::JavaScript => matches!(
            word,
            "Number"
                | "String"
                | "Boolean"
                | "Object"
                | "Array"
                | "Map"
                | "Set"
                | "Promise"
                | "Uint8Array"
                | "Int32Array"
                | "BigInt"
                | "Symbol"
                | "Error"
                | "Date"
                | "RegExp"
        ),
        CodeLang::Lua => matches!(
            word,
            "table" | "string" | "number" | "boolean" | "thread" | "userdata" | "integer" | "any"
        ),
    }
}

fn scan_quoted(bytes: &[u8], start: usize, quote: u8) -> (usize, bool) {
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if bytes[i] == quote {
            return (i + 1, true);
        }
        i += 1;
    }
    (bytes.len(), false)
}

/// Tokenizes a single source line into syntax-highlighted spans for Rust, C, JavaScript, or Lua.
#[allow(dead_code)]
pub fn tokenize_code_line(lang: CodeLang, line: &str) -> Vec<CodeToken> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < n {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        // Line & block comments
        if lang == CodeLang::Lua && b == b'-' && i + 1 < n && bytes[i + 1] == b'-' {
            tokens.push(CodeToken {
                kind: CodeTokenKind::Comment,
                start: i,
                end: n,
            });
            break;
        }
        if lang != CodeLang::Lua && b == b'/' && i + 1 < n && bytes[i + 1] == b'/' {
            tokens.push(CodeToken {
                kind: CodeTokenKind::Comment,
                start: i,
                end: n,
            });
            break;
        }
        if lang != CodeLang::Lua && b == b'/' && i + 1 < n && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < n && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            let end = if i + 1 < n { i + 2 } else { n };
            tokens.push(CodeToken {
                kind: CodeTokenKind::Comment,
                start,
                end,
            });
            i = end;
            continue;
        }

        // String / char / template literals
        if b == b'"' || (lang == CodeLang::JavaScript && b == b'`') {
            let (end, _) = scan_quoted(bytes, i, b);
            tokens.push(CodeToken {
                kind: CodeTokenKind::StringLit,
                start: i,
                end,
            });
            i = end;
            continue;
        }
        if b == b'\'' {
            if lang == CodeLang::Rust {
                // Distinguish Rust char literal ('a', '\n') from lifetime ('a, 'static).
                let is_char_lit = (i + 2 < n && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'')
                    || (i + 3 < n && bytes[i + 1] == b'\\');
                if is_char_lit {
                    let (end, _) = scan_quoted(bytes, i, b'\'');
                    tokens.push(CodeToken {
                        kind: CodeTokenKind::StringLit,
                        start: i,
                        end,
                    });
                    i = end;
                } else {
                    tokens.push(CodeToken {
                        kind: CodeTokenKind::Punctuation,
                        start: i,
                        end: i + 1,
                    });
                    i += 1;
                }
            } else {
                let (end, _) = scan_quoted(bytes, i, b'\'');
                tokens.push(CodeToken {
                    kind: CodeTokenKind::StringLit,
                    start: i,
                    end,
                });
                i = end;
            }
            continue;
        }

        // Numeric literals (hex, binary, octal, decimal, integer suffix)
        if b.is_ascii_digit() {
            let start = i;
            if b == b'0' && i + 1 < n && matches!(bytes[i + 1], b'x' | b'X' | b'b' | b'B' | b'o' | b'O')
            {
                i += 2;
                while i < n && (bytes[i].is_ascii_hexdigit() || bytes[i] == b'_') {
                    i += 1;
                }
            } else {
                i += 1;
                while i < n && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                    i += 1;
                }
                if i + 1 < n && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                    i += 1;
                    while i < n && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                        i += 1;
                    }
                }
            }
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(CodeToken {
                kind: CodeTokenKind::Number,
                start,
                end: i,
            });
            continue;
        }

        // Identifiers, Keywords, and Built-in Types
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < n && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &line[start..i];
            let kind = if is_keyword(lang, word) {
                CodeTokenKind::Keyword
            } else if is_builtin_type(lang, word) {
                CodeTokenKind::Type
            } else {
                CodeTokenKind::Identifier
            };
            tokens.push(CodeToken {
                kind,
                start,
                end: i,
            });
            continue;
        }

        // Multi-char operators & single-char operators/punctuation
        if matches!(
            b,
            b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'!' | b'<' | b'>' | b'&' | b'|' | b'^' | b'~'
        ) {
            let start = i;
            i += 1;
            if i < n
                && matches!(
                    (b, bytes[i]),
                    (b'-', b'>')
                        | (b'=', b'>')
                        | (b'=', b'=')
                        | (b'!', b'=')
                        | (b'<', b'=')
                        | (b'>', b'=')
                        | (b'&', b'&')
                        | (b'|', b'|')
                        | (b'<', b'<')
                        | (b'>', b'>')
                        | (b'+', b'=')
                        | (b'-', b'=')
                        | (b'*', b'=')
                        | (b'/', b'=')
                        | (b'~', b'=')
                )
            {
                i += 1;
            }
            tokens.push(CodeToken {
                kind: CodeTokenKind::Operator,
                start,
                end: i,
            });
            continue;
        }

        // Advance by one full UTF-8 character so spans always lie on char boundaries.
        let ch_len = line[i..].chars().next().map(char::len_utf8).unwrap_or(1);
        tokens.push(CodeToken {
            kind: CodeTokenKind::Punctuation,
            start: i,
            end: i + ch_len,
        });
        i += ch_len;
    }

    tokens
}

/// Runs single-line diagnostics (unterminated strings, mismatched delimiters, long lines).
#[allow(dead_code)]
pub fn diagnose_code_line(lang: CodeLang, line_no: usize, line: &str) -> Vec<CodeDiagnostic> {
    let mut diags = Vec::new();
    let bytes = line.as_bytes();
    let tokens = tokenize_code_line(lang, line);

    if line.chars().count() > 120 {
        diags.push(CodeDiagnostic {
            line: line_no,
            col: 121,
            severity: DiagSeverity::Warning,
            message: "line exceeds 120 characters",
        });
    }

    let mut stack: Vec<(u8, usize)> = Vec::new();
    for tok in &tokens {
        match tok.kind {
            CodeTokenKind::StringLit => {
                let slice = &bytes[tok.start..tok.end];
                let quote = slice[0];
                let closed = if slice.len() >= 2 && slice[slice.len() - 1] == quote {
                    // Verify closing quote is not escaped by an odd run of backslashes.
                    let mut backslashes = 0usize;
                    let mut k = slice.len() - 1;
                    while k > 0 && slice[k - 1] == b'\\' {
                        backslashes += 1;
                        k -= 1;
                    }
                    backslashes % 2 == 0
                } else {
                    false
                };
                if !closed {
                    diags.push(CodeDiagnostic {
                        line: line_no,
                        col: tok.start + 1,
                        severity: DiagSeverity::Error,
                        message: "unterminated string literal",
                    });
                }
            }
            CodeTokenKind::Punctuation if tok.end - tok.start == 1 => {
                let ch = bytes[tok.start];
                match ch {
                    b'(' | b'[' | b'{' => stack.push((ch, tok.start + 1)),
                    b')' | b']' | b'}' => {
                        let expected_open = match ch {
                            b')' => b'(',
                            b']' => b'[',
                            _ => b'{',
                        };
                        match stack.pop() {
                            Some((open, _)) if open == expected_open => {}
                            _ => diags.push(CodeDiagnostic {
                                line: line_no,
                                col: tok.start + 1,
                                severity: DiagSeverity::Error,
                                message: "unmatched closing delimiter",
                            }),
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    for (_, col) in stack {
        diags.push(CodeDiagnostic {
            line: line_no,
            col,
            severity: DiagSeverity::Error,
            message: "unclosed delimiter on line",
        });
    }

    diags
}

// ============================================================================
// 7. Comprehensive Self-Test Suite
// ============================================================================

#[cfg(target_os = "none")]
#[inline]
fn emit_selftest_ok() {
    crate::serial_println!(
        "[wmos] office_suite selftest ok apps=24 sheets=ok docs=ok mail=ok photo=ok ide=ok"
    );
}

#[cfg(not(target_os = "none"))]
#[inline]
fn emit_selftest_ok() {}

/// Verifies all 6 subsystems of the WMOS Commercial App Catalog & Productivity Suite.
///
/// Emits `[wmos] office_suite selftest ok apps=24 sheets=ok docs=ok mail=ok photo=ok ide=ok`
/// on COM1 serial when running inside the WMOS kernel.
#[allow(dead_code)]
pub fn office_suite_selftest() -> bool {
    // 1. Verify 24 unique commercial catalog apps across all 5 categories.
    if COMMERCIAL_APP_CATALOG.len() != 24 {
        return false;
    }
    let mut ids = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut zh_names = BTreeSet::new();
    let mut categories = BTreeSet::new();
    for spec in &COMMERCIAL_APP_CATALOG {
        if spec.id.is_empty()
            || spec.name.is_empty()
            || spec.zh_name.is_empty()
            || spec.category.is_empty()
            || spec.min_ram_mib == 0
            || spec.sandbox_caps == 0
        {
            return false;
        }
        if !ids.insert(spec.id) || !names.insert(spec.name) || !zh_names.insert(spec.zh_name) {
            return false;
        }
        categories.insert(spec.category);
    }
    if ids.len() != 24 || categories.len() != COMMERCIAL_APP_CATEGORIES.len() {
        return false;
    }
    for cat in COMMERCIAL_APP_CATEGORIES {
        if apps_in_category(cat).is_empty() {
            return false;
        }
    }
    if find_catalog_app("wmos.docs").is_none()
        || find_catalog_app("wmos.sheets").is_none()
        || find_catalog_app("wmos.mail").is_none()
        || find_catalog_app("wmos.photo_studio").is_none()
        || find_catalog_app("wmos.code_ide").is_none()
    {
        return false;
    }

    // 2. Verify WMOS Sheets formula engine (SUM, AVG, MIN, MAX, binary arithmetic, IF, cycle detection).
    let mut sheet = Spreadsheet::new();
    if sheet.set_a1("A1", "10").is_err()
        || sheet.set_a1("A2", "20").is_err()
        || sheet.set_a1("A3", "30").is_err()
        || sheet.set_a1("A4", "40").is_err()
        || sheet.set_a1("A5", "50").is_err()
        || sheet.set_a1("B1", "=SUM(A1:A5)").is_err()
        || sheet.set_a1("B2", "=AVG(A1:A5)").is_err()
        || sheet.set_a1("B3", "=MIN(A1:A5)").is_err()
        || sheet.set_a1("B4", "=MAX(A1:A5)").is_err()
        || sheet.set_a1("B5", "=A1+B1*2").is_err()
        || sheet.set_a1("C1", "=IF(B1>100, 1, 0)").is_err()
        || sheet.set_a1("C2", "=IF(A1>100, 1, 0)").is_err()
        || sheet.set_a1("C3", "12.5").is_err()
        || sheet.set_a1("C4", "=C3*2").is_err()
        || sheet.set_a1("C5", "=B1/4").is_err()
    {
        return false;
    }
    if sheet.eval_a1("B1") != Ok(15_000)
        || sheet.eval_a1("B2") != Ok(3_000)
        || sheet.eval_a1("B3") != Ok(1_000)
        || sheet.eval_a1("B4") != Ok(5_000)
        || sheet.eval_a1("B5") != Ok(31_000)
        || sheet.eval_a1("C1") != Ok(100)
        || sheet.eval_a1("C2") != Ok(0)
        || sheet.eval_a1("C4") != Ok(2_500)
        || sheet.eval_a1("C5") != Ok(3_750)
    {
        return false;
    }
    // Cycle detection (self-ref, mutual 2-node ref, range self-ref) must return Err("circular_ref").
    if sheet.set_a1("D1", "=D1+1").is_err()
        || sheet.set_a1("E1", "=E2+1").is_err()
        || sheet.set_a1("E2", "=E1+1").is_err()
        || sheet.set_a1("F1", "=SUM(F1:F3)").is_err()
    {
        return false;
    }
    if sheet.eval_a1("D1") != Err("circular_ref")
        || sheet.eval_a1("E1") != Err("circular_ref")
        || sheet.eval_a1("F1") != Err("circular_ref")
    {
        return false;
    }

    // 3. Verify WMOS Docs block editing, multi-level undo/redo, word/char counters, and Markdown export.
    let mut doc = DocsEditor::new();
    doc.push_heading(1, "WMOS Suite");
    let p_idx = doc.push_paragraph("Pure integer office core");
    doc.push_bullet("Zero float ops");
    doc.push_code("rust", "fn ok() -> bool { true }");
    if doc.stats().block_count != 4 || doc.word_count() != 16 || doc.char_count() != 72 {
        return false;
    }
    if doc
        .update_block(p_idx, DocBlock::paragraph("Updated commercial text"))
        .is_err()
    {
        return false;
    }
    if doc.blocks()[p_idx] != DocBlock::paragraph("Updated commercial text") {
        return false;
    }
    if !doc.undo() || doc.blocks()[p_idx] != DocBlock::paragraph("Pure integer office core") {
        return false;
    }
    if !doc.redo() || doc.blocks()[p_idx] != DocBlock::paragraph("Updated commercial text") {
        return false;
    }
    let md = doc.to_markdown();
    if !md.contains("# WMOS Suite")
        || !md.contains("Updated commercial text")
        || !md.contains("- Zero float ops")
        || !md.contains("```rust\nfn ok() -> bool { true }\n```")
    {
        return false;
    }

    // 4. Verify WMOS Mail RFC 5322 parsing, folders, threading, and subject search.
    let mut mailbox = MailBox::new();
    let raw_root = concat!(
        "From: alice@wmos.dev\r\n",
        "To: bob@wmos.dev\r\n",
        "Subject: WMOS Commercial\r\n",
        " Release Readiness\r\n",
        "Date: Sat, 19 Dec 2026 10:00:00 +0000\r\n",
        "Message-ID: <msg-100@wmos.dev>\r\n",
        "\r\n",
        "Hello Bob,\r\n",
        "All 24 apps are ready."
    );
    let raw_reply = concat!(
        "From: bob@wmos.dev\n",
        "To: alice@wmos.dev\n",
        "Subject: Re: WMOS Commercial Release Readiness\n",
        "Date: Sat, 19 Dec 2026 10:05:00 +0000\n",
        "Message-ID: <msg-101@wmos.dev>\n",
        "In-Reply-To: <msg-100@wmos.dev>\n",
        "\n",
        "Confirmed, shipping now."
    );
    let raw_other = concat!(
        "From: ops@wmos.dev\r\n",
        "To: team@wmos.dev\r\n",
        "Subject: Weekly Backup Digest\r\n",
        "Date: Sat, 19 Dec 2026 11:00:00 +0000\r\n",
        "Message-ID: <msg-200@wmos.dev>\r\n",
        "\r\n",
        "Snapshots verified."
    );

    let Ok(u1) = mailbox.ingest_raw(MailFolder::Inbox, raw_root) else {
        return false;
    };
    let Ok(u2) = mailbox.ingest_raw(MailFolder::Sent, raw_reply) else {
        return false;
    };
    let Ok(u3) = mailbox.ingest_raw(MailFolder::Archive, raw_other) else {
        return false;
    };
    let Some(m1) = mailbox.get(u1) else {
        return false;
    };
    if m1.from != "alice@wmos.dev"
        || m1.to != "bob@wmos.dev"
        || m1.subject != "WMOS Commercial Release Readiness"
        || m1.message_id != "<msg-100@wmos.dev>"
        || m1.in_reply_to.is_some()
        || !m1.body.contains("All 24 apps are ready.")
    {
        return false;
    }
    if mailbox.search_subject("commercial release").len() != 2
        || mailbox.search_subject("backup").len() != 1
        || mailbox.thread_for("<msg-101@wmos.dev>").len() != 2
    {
        return false;
    }
    if !mailbox.move_to_folder(u3, MailFolder::Trash)
        || mailbox.list_folder(MailFolder::Trash).len() != 1
        || mailbox.list_folder(MailFolder::Archive).len() != 0
        || mailbox.list_folder(MailFolder::Sent).len() != 1
        || mailbox.get(u2).and_then(|m| m.in_reply_to.as_deref()) != Some("<msg-100@wmos.dev>")
    {
        return false;
    }

    // 5. Verify WMOS Photo Studio non-destructive pure-integer ARGB8888 filter pipeline.
    let src_img: [u32; 16] = [
        0xFF20_4060, 0xFF80_6040, 0xFF40_A0C0, 0xFFE0_8020,
        0xFF30_3030, 0xFFC0_2020, 0xFF20_C020, 0xFF20_20C0,
        0x8050_7090, 0xFF90_7050, 0xFF60_6060, 0xFFA0_A0A0,
        0xFF10_2030, 0xFF40_5060, 0xFF70_8090, 0xFFB0_C0D0,
    ];
    let src_snapshot = src_img;
    let id_pipe = PhotoEditPipeline::new();
    let Ok(id_out) = id_pipe.apply(&src_img, 4, 4) else {
        return false;
    };
    if id_out.as_slice() != &src_img[..] {
        return false;
    }

    let mut gray_pipe = PhotoEditPipeline::new();
    gray_pipe.set_grayscale(true);
    let Ok(gray_out) = gray_pipe.apply(&src_img, 4, 4) else {
        return false;
    };
    // Alpha preserved on semi-transparent pixel index 8 (0x80...) and R == G == B.
    let g8 = gray_out[8];
    if (g8 >> 24) != 0x80
        || ((g8 >> 16) & 0xFF) != ((g8 >> 8) & 0xFF)
        || ((g8 >> 8) & 0xFF) != (g8 & 0xFF)
    {
        return false;
    }

    let mut full_pipe = PhotoEditPipeline::new();
    full_pipe
        .set_brightness(15)
        .set_contrast(20)
        .set_sepia(true)
        .set_sharpen(true)
        .set_flip_horizontal(true);
    let Ok(filtered) = full_pipe.apply(&src_img, 4, 4) else {
        return false;
    };
    if src_img != src_snapshot || filtered.as_slice() == &src_img[..] {
        return false;
    }
    // Verify horizontal flip alone mirrors left-to-right accurately.
    let mut flip_pipe = PhotoEditPipeline::new();
    flip_pipe.set_flip_horizontal(true);
    let Ok(flipped) = flip_pipe.apply(&src_img, 4, 4) else {
        return false;
    };
    if flipped[0] != src_img[3] || flipped[3] != src_img[0] || flipped[12] != src_img[15] {
        return false;
    }

    // 6. Verify WMOS Code IDE syntax tokenizer & line diagnostics across Rust, C, JS, and Lua.
    let rust_line = "pub fn add(x: usize) -> u32 { let s = \"hi\"; 42 } // ok";
    let rust_toks = tokenize_code_line(CodeLang::Rust, rust_line);
    let has_tok = |toks: &[CodeToken], src: &str, kind: CodeTokenKind, text: &str| {
        toks.iter()
            .any(|t| t.kind == kind && &src[t.start..t.end] == text)
    };
    if !has_tok(&rust_toks, rust_line, CodeTokenKind::Keyword, "pub")
        || !has_tok(&rust_toks, rust_line, CodeTokenKind::Keyword, "fn")
        || !has_tok(&rust_toks, rust_line, CodeTokenKind::Identifier, "add")
        || !has_tok(&rust_toks, rust_line, CodeTokenKind::Type, "usize")
        || !has_tok(&rust_toks, rust_line, CodeTokenKind::Type, "u32")
        || !has_tok(&rust_toks, rust_line, CodeTokenKind::StringLit, "\"hi\"")
        || !has_tok(&rust_toks, rust_line, CodeTokenKind::Number, "42")
        || !has_tok(&rust_toks, rust_line, CodeTokenKind::Comment, "// ok")
    {
        return false;
    }

    let c_line = "static uint32_t v = 0x2A; /* c */";
    let c_toks = tokenize_code_line(CodeLang::C, c_line);
    if !has_tok(&c_toks, c_line, CodeTokenKind::Keyword, "static")
        || !has_tok(&c_toks, c_line, CodeTokenKind::Type, "uint32_t")
        || !has_tok(&c_toks, c_line, CodeTokenKind::Number, "0x2A")
        || !has_tok(&c_toks, c_line, CodeTokenKind::Comment, "/* c */")
    {
        return false;
    }

    let js_line = "const msg = 'ready'; // js";
    let js_toks = tokenize_code_line(CodeLang::JavaScript, js_line);
    if !has_tok(&js_toks, js_line, CodeTokenKind::Keyword, "const")
        || !has_tok(&js_toks, js_line, CodeTokenKind::StringLit, "'ready'")
        || !has_tok(&js_toks, js_line, CodeTokenKind::Comment, "// js")
    {
        return false;
    }

    let lua_line = "local n = 9 -- lua";
    let lua_toks = tokenize_code_line(CodeLang::Lua, lua_line);
    if !has_tok(&lua_toks, lua_line, CodeTokenKind::Keyword, "local")
        || !has_tok(&lua_toks, lua_line, CodeTokenKind::Identifier, "n")
        || !has_tok(&lua_toks, lua_line, CodeTokenKind::Number, "9")
        || !has_tok(&lua_toks, lua_line, CodeTokenKind::Comment, "-- lua")
    {
        return false;
    }

    let bad_diags = diagnose_code_line(CodeLang::Rust, 1, "let s = \"unterminated");
    if !bad_diags
        .iter()
        .any(|d| d.severity == DiagSeverity::Error && d.message == "unterminated string literal")
    {
        return false;
    }
    if !diagnose_code_line(CodeLang::Rust, 2, rust_line).is_empty() {
        return false;
    }

    emit_selftest_ok();
    true
}

// ============================================================================
// v92.0.0 iPadOS 18 Math Notes (`数学笔记`) Q16.16 Engine & Numbers CSV/Charts
// ============================================================================

/// Fixed-point Q16.16 unit constant (`1.0 == 65536`).
pub const Q16_ONE: i64 = 1 << 16;

/// Quarter-wave exact Q16.16 sine lookup table for integer degrees `0..=90`.
const SIN_DEG_Q16: [i64; 91] = [
        0,  1144,  2287,  3430,  4572,  5712,  6850,  7987,  9121, 10252,
    11380, 12505, 13626, 14742, 15855, 16962, 18064, 19161, 20252, 21336,
    22415, 23486, 24550, 25607, 26656, 27697, 28729, 29753, 30767, 31772,
    32768, 33754, 34729, 35693, 36647, 37590, 38521, 39441, 40348, 41243,
    42126, 42995, 43852, 44695, 45525, 46341, 47143, 47930, 48703, 49461,
    50203, 50931, 51643, 52339, 53020, 53684, 54332, 54963, 55578, 56175,
    56756, 57319, 57865, 58393, 58903, 59396, 59870, 60326, 60764, 61183,
    61584, 61966, 62328, 62672, 62997, 63303, 63589, 63856, 64104, 64332,
    64540, 64729, 64898, 65048, 65177, 65287, 65376, 65446, 65496, 65526,
    65536,
];

/// Converts a signed integer to Q16.16 fixed-point representation.
#[inline]
pub const fn q16_from_int(n: i64) -> i64 {
    n.saturating_mul(Q16_ONE)
}

/// Rounds a Q16.16 value to the nearest signed integer.
#[inline]
#[allow(dead_code)]
pub const fn q16_to_int_rounded(v: i64) -> i64 {
    if v >= 0 {
        (v.saturating_add(Q16_ONE / 2)) >> 16
    } else {
        -(((-v).saturating_add(Q16_ONE / 2)) >> 16)
    }
}

/// Pure-integer absolute value in Q16.16.
#[inline]
pub const fn q16_abs(v: i64) -> i64 {
    if v < 0 { v.saturating_neg() } else { v }
}

#[inline]
fn q16_mul(a: i64, b: i64) -> Result<i64, &'static str> {
    let prod = (a as i128) * (b as i128);
    i64::try_from(prod >> 16).map_err(|_| "q16_overflow")
}

#[inline]
fn q16_div(a: i64, b: i64) -> Result<i64, &'static str> {
    if b == 0 {
        return Err("div_by_zero");
    }
    let num = (a as i128) << 16;
    i64::try_from(num / (b as i128)).map_err(|_| "q16_overflow")
}

fn isqrt_u128(n: u128) -> u128 {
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

/// Computes `sqrt(v)` in pure-integer Q16.16 (`Err` for negative inputs).
pub fn q16_sqrt(v: i64) -> Result<i64, &'static str> {
    if v < 0 {
        return Err("negative_sqrt");
    }
    let scaled = (v as u128) << 16;
    let root = isqrt_u128(scaled);
    i64::try_from(root).map_err(|_| "q16_overflow")
}

/// Computes `sin(deg)` in pure-integer Q16.16 using the 91-entry quarter-wave LUT with interpolation.
pub fn q16_sin_deg(deg_q16: i64) -> i64 {
    let period = 360 * Q16_ONE;
    let mut norm = deg_q16.rem_euclid(period);
    let mut sign = 1i64;
    if norm >= 180 * Q16_ONE {
        norm -= 180 * Q16_ONE;
        sign = -1;
    }
    if norm > 90 * Q16_ONE {
        norm = 180 * Q16_ONE - norm;
    }
    let idx = (norm >> 16).clamp(0, 90) as usize;
    let frac = norm & 0xFFFF;
    let v0 = SIN_DEG_Q16[idx];
    let val = if idx < 90 && frac != 0 {
        let v1 = SIN_DEG_Q16[idx + 1];
        v0 + (((v1 - v0) * frac) >> 16)
    } else {
        v0
    };
    val * sign
}

/// Computes `cos(deg)` in pure-integer Q16.16 via phase shift `sin(deg + 90)`.
#[inline]
pub fn q16_cos_deg(deg_q16: i64) -> i64 {
    q16_sin_deg(deg_q16.saturating_add(90 * Q16_ONE))
}

/// Computes `base ^ exp` in Q16.16 (exact exponentiation by squaring for integer exponents).
pub fn q16_pow(base: i64, exp: i64) -> Result<i64, &'static str> {
    if exp == 0 {
        return Ok(Q16_ONE);
    }
    let int_exp = exp >> 16;
    if (exp & 0xFFFF) != 0 {
        return Err("non_integer_exponent");
    }
    let neg = int_exp < 0;
    let mut e = int_exp.unsigned_abs();
    if e > 64 {
        return Err("exponent_too_large");
    }
    let mut result = Q16_ONE;
    let mut factor = base;
    while e > 0 {
        if (e & 1) == 1 {
            result = q16_mul(result, factor)?;
        }
        e >>= 1;
        if e > 0 {
            factor = q16_mul(factor, factor)?;
        }
    }
    if neg {
        q16_div(Q16_ONE, result)
    } else {
        Ok(result)
    }
}

/// Formats a Q16.16 value cleanly (e.g. `54 * Q16_ONE` -> `"54"`, `32768` -> `"0.5"`).
pub fn q16_format(v: i64) -> String {
    let neg = v < 0;
    let mag = (v as i128).unsigned_abs();
    let whole = mag >> 16;
    let frac_bits = mag & 0xFFFF;
    let frac_4 = ((frac_bits * 10_000) + 32_768) >> 16;
    let (adj_whole, adj_frac) = if frac_4 >= 10_000 {
        (whole + 1, 0u128)
    } else {
        (whole, frac_4)
    };
    if adj_frac == 0 {
        if neg && adj_whole != 0 {
            format!("-{}", adj_whole)
        } else {
            format!("{}", adj_whole)
        }
    } else {
        let mut frac_s = format!("{:04}", adj_frac);
        while frac_s.ends_with('0') {
            frac_s.pop();
        }
        if neg {
            format!("-{}.{}", adj_whole, frac_s)
        } else {
            format!("{}.{}", adj_whole, frac_s)
        }
    }
}

fn parse_q16_literal(s: &str) -> Result<i64, &'static str> {
    let t = s.trim();
    if t.is_empty() {
        return Err("empty_number");
    }
    let bytes = t.as_bytes();
    let mut i = 0usize;
    let mut whole: i128 = 0;
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        saw_digit = true;
        whole = whole
            .checked_mul(10)
            .and_then(|v| v.checked_add((bytes[i] - b'0') as i128))
            .ok_or("q16_overflow")?;
        i += 1;
    }
    let mut frac_num: i128 = 0;
    let mut frac_den: i128 = 1;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            saw_digit = true;
            if frac_den < 1_000_000 {
                frac_num = frac_num * 10 + (bytes[i] - b'0') as i128;
                frac_den *= 10;
            }
            i += 1;
        }
    }
    if i != bytes.len() || !saw_digit {
        return Err("invalid_number");
    }
    let scaled = whole
        .checked_mul(Q16_ONE as i128)
        .and_then(|v| v.checked_add((frac_num * (Q16_ONE as i128) + (frac_den / 2)) / frac_den))
        .ok_or("q16_overflow")?;
    i64::try_from(scaled).map_err(|_| "q16_overflow")
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MathTok {
    Num(i64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Caret,
    LParen,
    RParen,
}

fn tokenize_math_expr(expr: &str) -> Result<Vec<MathTok>, &'static str> {
    let b = expr.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && i + 1 < b.len() && b[i + 1].is_ascii_digit()) {
            let start = i;
            let mut dot = false;
            while i < b.len() {
                if b[i].is_ascii_digit() {
                    i += 1;
                } else if b[i] == b'.' && !dot {
                    dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(MathTok::Num(parse_q16_literal(&expr[start..i])?));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            out.push(MathTok::Ident(String::from(&expr[start..i])));
            continue;
        }
        match c {
            b'+' => out.push(MathTok::Plus),
            b'-' => out.push(MathTok::Minus),
            b'*' => out.push(MathTok::Star),
            b'/' => out.push(MathTok::Slash),
            b'^' => out.push(MathTok::Caret),
            b'(' => out.push(MathTok::LParen),
            b')' => out.push(MathTok::RParen),
            _ => return Err("unexpected_token"),
        }
        i += 1;
    }
    Ok(out)
}

struct MathParser<'a> {
    toks: &'a [MathTok],
    pos: usize,
    vars: &'a BTreeMap<String, i64>,
}

impl<'a> MathParser<'a> {
    fn peek(&self) -> Option<&MathTok> {
        self.toks.get(self.pos)
    }

    fn parse_add_sub(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_mul_div()?;
        loop {
            match self.peek() {
                Some(MathTok::Plus) => {
                    self.pos += 1;
                    lhs = lhs.checked_add(self.parse_mul_div()?).ok_or("q16_overflow")?;
                }
                Some(MathTok::Minus) => {
                    self.pos += 1;
                    lhs = lhs.checked_sub(self.parse_mul_div()?).ok_or("q16_overflow")?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_mul_div(&mut self) -> Result<i64, &'static str> {
        let mut lhs = self.parse_unary()?;
        loop {
            match self.peek() {
                Some(MathTok::Star) => {
                    self.pos += 1;
                    lhs = q16_mul(lhs, self.parse_unary()?)?;
                }
                Some(MathTok::Slash) => {
                    self.pos += 1;
                    lhs = q16_div(lhs, self.parse_unary()?)?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<i64, &'static str> {
        match self.peek() {
            Some(MathTok::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(MathTok::Minus) => {
                self.pos += 1;
                let v = self.parse_unary()?;
                v.checked_neg().ok_or("q16_overflow")
            }
            _ => self.parse_pow(),
        }
    }

    fn parse_pow(&mut self) -> Result<i64, &'static str> {
        let base = self.parse_primary()?;
        if matches!(self.peek(), Some(MathTok::Caret)) {
            self.pos += 1;
            let exp = self.parse_unary()?;
            q16_pow(base, exp)
        } else {
            Ok(base)
        }
    }

    fn parse_primary(&mut self) -> Result<i64, &'static str> {
        match self.peek().cloned() {
            Some(MathTok::Num(n)) => {
                self.pos += 1;
                Ok(n)
            }
            Some(MathTok::LParen) => {
                self.pos += 1;
                let v = self.parse_add_sub()?;
                if !matches!(self.peek(), Some(MathTok::RParen)) {
                    return Err("missing_rparen");
                }
                self.pos += 1;
                Ok(v)
            }
            Some(MathTok::Ident(name)) => {
                self.pos += 1;
                if matches!(self.peek(), Some(MathTok::LParen)) {
                    self.pos += 1;
                    let arg = self.parse_add_sub()?;
                    if !matches!(self.peek(), Some(MathTok::RParen)) {
                        return Err("missing_rparen");
                    }
                    self.pos += 1;
                    match name.to_ascii_lowercase().as_str() {
                        "sqrt" => q16_sqrt(arg),
                        "sin_deg" | "sin" => Ok(q16_sin_deg(arg)),
                        "cos_deg" | "cos" => Ok(q16_cos_deg(arg)),
                        "abs" => Ok(q16_abs(arg)),
                        _ => Err("unknown_function"),
                    }
                } else {
                    self.vars.get(&name).copied().ok_or("unknown_var")
                }
            }
            _ => Err("unexpected_token"),
        }
    }
}

/// Evaluated line record inside an iPadOS 18-style Math Notes document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MathNoteLine {
    pub raw: String,
    pub assigned_var: Option<String>,
    pub result_q16: Option<i64>,
    pub formatted_result: Option<String>,
    pub error: Option<&'static str>,
}

/// Pure-integer Q16.16 algebraic Math Notes engine with variable state & 2D curve plotting.
#[derive(Clone, Debug, Default)]
pub struct MathNotesEngine {
    vars: BTreeMap<String, i64>,
    pub lines: Vec<MathNoteLine>,
}

fn is_valid_var_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl MathNotesEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_var(&self, name: &str) -> Option<i64> {
        self.vars.get(name).copied()
    }

    #[allow(dead_code)]
    pub fn set_var(&mut self, name: &str, value_q16: i64) {
        self.vars.insert(String::from(name), value_q16);
    }

    /// Evaluates a pure algebraic expression string against the current variable table.
    pub fn eval_expr(&self, expr: &str) -> Result<i64, &'static str> {
        let toks = tokenize_math_expr(expr)?;
        if toks.is_empty() {
            return Err("empty_expr");
        }
        let mut p = MathParser {
            toks: &toks,
            pos: 0,
            vars: &self.vars,
        };
        let val = p.parse_add_sub()?;
        if p.pos != toks.len() {
            return Err("trailing_tokens");
        }
        Ok(val)
    }

    /// Evaluates a single Math Notes line (`x = 12`, `3*x + 18 =`, or plain expression).
    pub fn eval_line(&mut self, line: &str) -> MathNoteLine {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            let rec = MathNoteLine {
                raw: String::from(line),
                assigned_var: None,
                result_q16: None,
                formatted_result: None,
                error: None,
            };
            self.lines.push(rec.clone());
            return rec;
        }
        let expr_body = trimmed.strip_suffix('=').map(str::trim).unwrap_or(trimmed);
        if let Some((lhs, rhs)) = expr_body.split_once('=') {
            let var_name = lhs.trim();
            if is_valid_var_name(var_name) {
                match self.eval_expr(rhs) {
                    Ok(v) => {
                        self.vars.insert(String::from(var_name), v);
                        let rec = MathNoteLine {
                            raw: String::from(line),
                            assigned_var: Some(String::from(var_name)),
                            result_q16: Some(v),
                            formatted_result: Some(q16_format(v)),
                            error: None,
                        };
                        self.lines.push(rec.clone());
                        return rec;
                    }
                    Err(e) => {
                        let rec = MathNoteLine {
                            raw: String::from(line),
                            assigned_var: Some(String::from(var_name)),
                            result_q16: None,
                            formatted_result: None,
                            error: Some(e),
                        };
                        self.lines.push(rec.clone());
                        return rec;
                    }
                }
            }
        }
        match self.eval_expr(expr_body) {
            Ok(v) => {
                let rec = MathNoteLine {
                    raw: String::from(line),
                    assigned_var: None,
                    result_q16: Some(v),
                    formatted_result: Some(q16_format(v)),
                    error: None,
                };
                self.lines.push(rec.clone());
                rec
            }
            Err(e) => {
                let rec = MathNoteLine {
                    raw: String::from(line),
                    assigned_var: None,
                    result_q16: None,
                    formatted_result: None,
                    error: Some(e),
                };
                self.lines.push(rec.clone());
                rec
            }
        }
    }

    /// Evaluates a multi-line Math Notes document from scratch.
    pub fn eval_document(&mut self, text: &str) -> &[MathNoteLine] {
        self.vars.clear();
        self.lines.clear();
        for line in text.lines() {
            let _ = self.eval_line(line);
        }
        &self.lines
    }

    /// Samples a 2D curve `y = expr(x)` over `[x_min_q16, x_max_q16]` without mutating `self.vars`.
    pub fn sample_function_curve(
        &self,
        expr: &str,
        x_min_q16: i64,
        x_max_q16: i64,
        samples: usize,
    ) -> Vec<(i64, Option<i64>)> {
        let count = samples.max(2);
        let rhs = expr
            .trim()
            .strip_prefix("y=")
            .or_else(|| expr.trim().strip_prefix("y ="))
            .unwrap_or(expr.trim());
        let toks = match tokenize_math_expr(rhs) {
            Ok(t) if !t.is_empty() => t,
            _ => return Vec::new(),
        };
        let mut scope = self.vars.clone();
        let mut pts = Vec::with_capacity(count);
        let span = (x_max_q16 as i128) - (x_min_q16 as i128);
        for i in 0..count {
            let x = (x_min_q16 as i128 + (span * i as i128) / ((count - 1) as i128)) as i64;
            scope.insert(String::from("x"), x);
            let mut p = MathParser {
                toks: &toks,
                pos: 0,
                vars: &scope,
            };
            let y = if let Ok(v) = p.parse_add_sub() {
                if p.pos == toks.len() { Some(v) } else { None }
            } else {
                None
            };
            pts.push((x, y));
        }
        pts
    }

    /// Renders Math Notes lines with amber handwritten-style results and an optional 2D plot.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_math_notes_panel(
        &self,
        fb: &mut crate::gfx::fb::Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        plot_expr: Option<&str>,
        x_min_q16: i64,
        x_max_q16: i64,
        pal: crate::gfx::color::ThemePalette,
    ) {
        use crate::gfx::color::Color;
        if w < 180 || h < 120 {
            return;
        }
        let amber = Color::rgb(0xF5, 0x9E, 0x0B);
        let is_light = pal.win_bg.r > 180;
        let paper = if is_light {
            Color::rgb(255, 253, 245)
        } else {
            Color::rgb(24, 26, 34)
        };
        fb.fill_rounded_rect_alpha(x, y, w, h, 10, paper, 245);
        fb.draw_rounded_rect_outline_alpha(x, y, w, h, 10, pal.win_border, 190);

        let lines_h = if plot_expr.is_some() { h / 2 } else { h };
        let mut ly = y + 12;
        for row in &self.lines {
            if ly + 18 > y + lines_h {
                break;
            }
            let raw_w = (row.raw.len() * 8).min(w.saturating_sub(80));
            fb.draw_str_clipped(x + 12, ly, raw_w + 4, &row.raw, pal.text_primary, None);
            if let Some(ref res) = row.formatted_result {
                let badge = if row.raw.trim_end().ends_with('=') {
                    format!(" {}", res)
                } else {
                    format!(" = {}", res)
                };
                fb.draw_str_clipped(
                    x + 16 + raw_w,
                    ly,
                    w.saturating_sub(raw_w + 28),
                    &badge,
                    amber,
                    None,
                );
            }
            ly += 20;
        }

        if let Some(expr) = plot_expr {
            let py = y + lines_h + 6;
            let ph = (y + h).saturating_sub(py + 10);
            let px = x + 12;
            let pw = w.saturating_sub(24);
            if pw >= 80 && ph >= 48 {
                let grid_bg = if is_light {
                    Color::rgb(244, 242, 234)
                } else {
                    Color::rgb(16, 18, 26)
                };
                fb.fill_rounded_rect_alpha(px, py, pw, ph, 6, grid_bg, 235);
                let pts = self.sample_function_curve(expr, x_min_q16, x_max_q16, 48);
                let mut y_min = i64::MAX;
                let mut y_max = i64::MIN;
                for &(_, oy) in &pts {
                    if let Some(yv) = oy {
                        y_min = y_min.min(yv);
                        y_max = y_max.max(yv);
                    }
                }
                if y_min <= y_max {
                    if y_min == y_max {
                        y_min = y_min.saturating_sub(Q16_ONE);
                        y_max = y_max.saturating_add(Q16_ONE);
                    }
                    let y_span = ((y_max as i128) - (y_min as i128)).max(1);
                    let axis_col = Color::rgb(100, 116, 139);
                    if y_min <= 0 && y_max >= 0 {
                        let zy = py + ph - 4 - (((0i128 - y_min as i128) * (ph as i128 - 8)) / y_span) as usize;
                        fb.draw_hline(px + 4, zy, pw.saturating_sub(8), axis_col);
                    }
                    let mut prev: Option<(i64, i64)> = None;
                    for (idx, &(_, oy)) in pts.iter().enumerate() {
                        if let Some(yv) = oy {
                            let sx = (px + 4 + (idx * pw.saturating_sub(8)) / pts.len().saturating_sub(1).max(1)) as i64;
                            let sy = (py + ph - 4 - (((yv as i128 - y_min as i128) * (ph as i128 - 8)) / y_span) as usize) as i64;
                            if let Some((lx, ly0)) = prev {
                                fb.draw_line_aa(lx, ly0, sx, sy, 14, amber, 245);
                            }
                            prev = Some((sx, sy));
                        } else {
                            prev = None;
                        }
                    }
                }
            }
        }
    }
}

/// Chart rendering modes for WMOS Numbers spreadsheets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum NumbersChartKind {
    Bar,
    Line,
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if in_quotes {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    let _ = chars.next();
                    cur.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                cur.push(ch);
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ',' {
            fields.push(cur);
            cur = String::new();
        } else {
            cur.push(ch);
        }
    }
    fields.push(cur);
    fields
}

fn escape_csv_field(s: &str) -> String {
    if s.contains(',') || s.contains('"') || s.contains('\n') {
        let mut out = String::from("\"");
        for ch in s.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out
    } else {
        String::from(s)
    }
}

impl Spreadsheet {
    /// Imports CSV text starting at `A1`, returning the number of populated cells.
    pub fn import_csv(&mut self, csv: &str) -> usize {
        let mut count = 0usize;
        for (row_idx, raw_line) in csv.lines().enumerate() {
            let line = raw_line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            let row = (row_idx + 1) as u16;
            if row > SHEET_MAX_ROW {
                break;
            }
            for (col_idx, field) in parse_csv_line(line).into_iter().enumerate() {
                let col = col_idx as u8;
                if col > SHEET_MAX_COL {
                    break;
                }
                let trimmed = field.trim();
                if !trimmed.is_empty() {
                    if let Some(coord) = CellCoord::new(col, row) {
                        self.set_cell(coord, trimmed);
                        count += 1;
                    }
                }
            }
        }
        count
    }

    /// Exports rows `1..=max_row` and columns `0..=max_col` as CSV text (raw content or formulas).
    pub fn export_csv(&self, max_col: u8, max_row: u16) -> String {
        let cols = max_col.min(SHEET_MAX_COL);
        let rows = max_row.clamp(SHEET_MIN_ROW, SHEET_MAX_ROW);
        let mut out = String::new();
        for r in 1..=rows {
            for c in 0..=cols {
                if c > 0 {
                    out.push(',');
                }
                if let Some(coord) = CellCoord::new(c, r) {
                    if let Some(raw) = self.raw_cell(coord) {
                        out.push_str(&escape_csv_field(raw));
                    }
                }
            }
            out.push('\n');
        }
        out
    }

    /// Extracts evaluated numeric series `(A1_label, value_x100)` across a rectangular range.
    pub fn extract_series_x100(&self, start_a1: &str, end_a1: &str) -> Vec<(String, i64)> {
        let (Some(s), Some(e)) = (CellCoord::parse(start_a1), CellCoord::parse(end_a1)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for c in s.col.min(e.col)..=s.col.max(e.col) {
            for r in s.row.min(e.row)..=s.row.max(e.row) {
                if let Some(coord) = CellCoord::new(c, r) {
                    if let Ok(val) = self.eval_cell(coord) {
                        out.push((coord.to_a1(), val));
                    }
                }
            }
        }
        out
    }

    /// Renders a pure-integer Bar or Line chart for range `start_a1:end_a1`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_numbers_chart(
        &self,
        fb: &mut crate::gfx::fb::Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        start_a1: &str,
        end_a1: &str,
        kind: NumbersChartKind,
        title: &str,
        pal: crate::gfx::color::ThemePalette,
    ) {
        use crate::gfx::color::Color;
        if w < 140 || h < 90 {
            return;
        }
        let series = self.extract_series_x100(start_a1, end_a1);
        fb.fill_rounded_rect_alpha(x, y, w, h, 10, pal.surface_alt, 235);
        fb.draw_rounded_rect_outline_alpha(x, y, w, h, 10, pal.win_border, 180);
        fb.draw_str_clipped(x + 12, y + 8, w.saturating_sub(24), title, pal.text_primary, None);

        let plot_x = x + 14;
        let plot_y = y + 30;
        let plot_w = w.saturating_sub(28);
        let plot_h = h.saturating_sub(50);
        if series.is_empty() || plot_w < 40 || plot_h < 32 {
            return;
        }

        let max_v = series.iter().map(|&(_, v)| v).max().unwrap_or(100).max(1);
        let min_v = series.iter().map(|&(_, v)| v).min().unwrap_or(0).min(0);
        let span = ((max_v as i128) - (min_v as i128)).max(1);
        let base_y = plot_y + plot_h;
        fb.draw_hline(plot_x, base_y, plot_w, pal.text_muted);

        let n = series.len();
        let slot_w = (plot_w / n).max(8);
        let bar_color = Color::rgb(0x0A, 0x84, 0xFF);
        let mut prev_pt: Option<(i64, i64)> = None;

        for (i, (label, val)) in series.iter().enumerate() {
            let norm_h = (((*val as i128 - min_v as i128) * (plot_h as i128)) / span).max(2) as usize;
            let cx = plot_x + i * slot_w + slot_w / 2;
            let top_y = base_y.saturating_sub(norm_h);
            match kind {
                NumbersChartKind::Bar => {
                    let bw = (slot_w * 65 / 100).max(4);
                    let bx = cx.saturating_sub(bw / 2);
                    fb.fill_rounded_rect_alpha(bx, top_y, bw, norm_h, 3, bar_color, 230);
                }
                NumbersChartKind::Line => {
                    let cur = (cx as i64, top_y as i64);
                    if let Some((lx, ly)) = prev_pt {
                        fb.draw_line_aa(lx, ly, cur.0, cur.1, 14, bar_color, 245);
                    }
                    fb.draw_circle_aa_alpha((cur.0 as isize) * 2, (cur.1 as isize) * 2, 6, Color::rgb(0x30, 0xD1, 0x58), 255);
                    prev_pt = Some(cur);
                }
            }
            fb.draw_str_centered(plot_x + i * slot_w, base_y + 4, slot_w, label, pal.text_muted, None);
        }
    }
}

/// Comprehensive v92.0.0 selftest covering Reminders/Calendar sync, Clock Pro,
/// Shortcuts Studio, Math Notes Q16.16 solver, Numbers formulas/CSV/charts,
/// Keynote & PDF annotator roundtrip, Time Machine timeline, and Freeform board.
pub fn apple_apps_math_tm_v92_selftest() -> bool {
    use crate::boot_info::FramebufferInfo;
    use crate::fs::snapshot::TimeMachineStore;
    use crate::gfx::apple_suite::TimeMachineTimelineView;
    use crate::gfx::calendar::{
        delete_reminder_by_id, list_reminders, ClockProSuite, PomodoroPhase, RemindersBoard,
        CAT_WORK,
    };
    use crate::gfx::color::Theme;
    use crate::gfx::fb::Framebuffer;
    use crate::gfx::productivity::{
        FreeformBoard, KeynoteDeck, KeynoteSlide, PdfAnnotator, PdfDocument, PdfHighlightColor,
        SlideTheme,
    };
    use crate::gfx::shortcuts::{BlockRunStatus, ShortcutWorkflow};

    let pal = Theme::Dark.palette();
    let fb_w = 320usize;
    let fb_h = 200usize;
    let mut vram = vec![0u32; fb_w * fb_h];
    let info = FramebufferInfo {
        addr: vram.as_mut_ptr() as *mut u8,
        width: fb_w,
        height: fb_h,
        pitch: fb_w * 4,
        bpp: 32,
        red_mask_size: 8,
        red_mask_shift: 16,
        green_mask_size: 8,
        green_mask_shift: 8,
        blue_mask_size: 8,
        blue_mask_shift: 0,
    };
    let mut fb = Framebuffer::new(info);
    let bg_black = crate::gfx::color::Color::rgb(0, 0, 0);

    // 1. Reminders Pro + Bidirectional Calendar Sync
    let mut board = RemindersBoard::new();
    let r_id = board.add_item("v92 Sync Probe", 2026, 6, 15, Some(10 * 60), 2, true, CAT_WORK);
    let Some(sub_id) = board.add_subtask(r_id, "Check sync") else {
        return false;
    };
    if board.toggle_subtask(r_id, sub_id) != Some(true) {
        return false;
    }
    let counts = board.kanban_counts(2026, 6, 15);
    if counts.today != 1 || counts.scheduled != 1 || counts.all != 1 || counts.flagged != 1 {
        return false;
    }
    let cal_before = list_reminders().len();
    let Some(linked_ev_id) = board.sync_item_to_calendar(r_id) else {
        return false;
    };
    let cal_after = list_reminders();
    let sync_ok = cal_after.len() == cal_before + 1
        && cal_after.iter().any(|e| e.id == linked_ev_id && e.title == "v92 Sync Probe");
    let toggled_ok = board.toggle_done(r_id) == Some(true)
        && list_reminders().iter().any(|e| e.id == linked_ev_id && e.done);
    let _ = delete_reminder_by_id(linked_ev_id);
    if !sync_ok || !toggled_ok {
        return false;
    }
    fb.clear(bg_black);
    board.draw_kanban_bento(&mut fb, 0, 0, fb_w, fb_h, (2026, 6, 15), pal);

    // 2. Clock Pro: Alarm trigger/snooze, Stopwatch ms+lap, Pomodoro phase transitions
    let mut clock = ClockProSuite::new();
    let aid = clock.add_alarm(8, 30, "Test Alarm", true);
    if !clock.poll_alarms(8, 30, 1).contains(&aid) {
        return false;
    }
    if let Some(a) = clock.alarms.iter_mut().find(|a| a.id == aid) {
        a.snooze(8, 30, 5);
        if a.check_trigger(8, 32, 1) || !a.check_trigger(8, 35, 1) {
            return false;
        }
    }
    clock.stopwatch.start();
    clock.stopwatch.advance_ms(1250);
    let l1 = clock.stopwatch.lap();
    clock.stopwatch.advance_ms(750);
    let l2 = clock.stopwatch.lap();
    if l1.1 != 1250 || l2.1 != 2000 || l2.2 != 750 {
        return false;
    }
    clock.pomodoro.start();
    if !clock.pomodoro.advance_secs(25 * 60) || clock.pomodoro.phase != PomodoroPhase::ShortBreak {
        return false;
    }
    if !clock.pomodoro.advance_secs(5 * 60) || clock.pomodoro.phase != PomodoroPhase::Focus {
        return false;
    }
    fb.clear(bg_black);
    crate::gfx::calendar::draw_clock_pro_panel(&mut fb, 0, 0, fb_w, fb_h, &clock, 12, 30, 45, pal);

    // 3. Visual Shortcuts Studio chained execution
    let mut wf = ShortcutWorkflow::default_note_summary_flow();
    if wf.blocks.len() != 4 {
        return false;
    }
    let traces_ok = {
        let traces = wf.execute_with_input("Alpha beta\nGamma delta");
        traces.len() == 4 && traces.iter().all(|t| t.status == BlockRunStatus::Ok)
    };
    if !wf.last_run_ok || !traces_ok || wf.last_notification.is_none() {
        return false;
    }
    fb.clear(bg_black);
    wf.draw_workflow_studio(&mut fb, 0, 0, fb_w, fb_h, pal);

    // 4. Math Notes Q16.16 solver + curve plotter
    let mut math = MathNotesEngine::new();
    math.eval_document("x = 12\n3*x + 18 =\nsqrt(144) =\nsin_deg(90) =\ncos_deg(0) =\nabs(-7) =");
    if math.get_var("x") != Some(q16_from_int(12)) {
        return false;
    }
    let line1 = math.lines.get(1);
    let line2 = math.lines.get(2);
    let line3 = math.lines.get(3);
    let line4 = math.lines.get(4);
    let line5 = math.lines.get(5);
    if line1.and_then(|l| l.formatted_result.as_deref()) != Some("54")
        || line2.and_then(|l| l.formatted_result.as_deref()) != Some("12")
        || line3.and_then(|l| l.formatted_result.as_deref()) != Some("1")
        || line4.and_then(|l| l.formatted_result.as_deref()) != Some("1")
        || line5.and_then(|l| l.formatted_result.as_deref()) != Some("7")
    {
        return false;
    }
    let curve = math.sample_function_curve("y = sin_deg(x*4)", 0, q16_from_int(90), 16);
    if curve.len() != 16 || curve.iter().any(|&(_, y)| y.is_none()) {
        return false;
    }
    fb.clear(bg_black);
    math.draw_math_notes_panel(
        &mut fb,
        0,
        0,
        fb_w,
        fb_h,
        Some("y = sin_deg(x*4)"),
        0,
        q16_from_int(90),
        pal,
    );

    // 5. Numbers formulas (SUM/AVG/MIN/MAX/IF) + CSV roundtrip + chart render
    let mut sheet = Spreadsheet::new();
    let imported = sheet.import_csv("10\n20\n30\n40\n50\n60\n70\n80\n");
    if imported != 8 {
        return false;
    }
    let _ = sheet.set_a1("B1", "=SUM(A1:A8)");
    let _ = sheet.set_a1("B2", "=AVG(A1:A8)");
    let _ = sheet.set_a1("B3", "=MIN(A1:A8)");
    let _ = sheet.set_a1("B4", "=MAX(A1:A8)");
    let _ = sheet.set_a1("B5", "=IF(B1>300, 1, 0)");
    if sheet.eval_a1("B1") != Ok(36_000)
        || sheet.eval_a1("B2") != Ok(4_500)
        || sheet.eval_a1("B3") != Ok(1_000)
        || sheet.eval_a1("B4") != Ok(8_000)
        || sheet.eval_a1("B5") != Ok(100)
    {
        return false;
    }
    let exported = sheet.export_csv(1, 8);
    let mut roundtrip = Spreadsheet::new();
    if roundtrip.import_csv(&exported) == 0 || roundtrip.eval_a1("B1") != Ok(36_000) {
        return false;
    }
    fb.clear(bg_black);
    sheet.draw_numbers_chart(
        &mut fb,
        0,
        0,
        fb_w,
        fb_h,
        "A1",
        "A8",
        NumbersChartKind::Bar,
        "Sales",
        pal,
    );

    // 6. Keynote deck navigation & PDF highlight/signature persistence roundtrip
    let mut deck = KeynoteDeck::new("WMOS v92 Keynote");
    deck.add_slide(KeynoteSlide::new("Intro", "Pure Integer OS", SlideTheme::KeynoteMidnight));
    deck.add_slide(KeynoteSlide::new("Architecture", "Zero Float", SlideTheme::AuroraGlass));
    if !deck.next_slide() || deck.current_index != 1 || !deck.prev_slide() || deck.current_index != 0 {
        return false;
    }
    if !deck.toggle_presenter_fullscreen() {
        return false;
    }
    fb.clear(bg_black);
    deck.draw_slide_stage(&mut fb, 0, 0, fb_w, fb_h, pal);

    let mut pdf_doc = PdfDocument::new("Spec", "WMOS");
    pdf_doc.add_a4_page(vec![String::from("WMOS v92 Spec")]);
    pdf_doc.add_a4_page(vec![String::from("Page 2 Details")]);
    let mut annot = PdfAnnotator::from_document(&pdf_doc);
    annot.add_highlight(0, 0, 0, 4, PdfHighlightColor::Yellow);
    annot.add_highlight(0, 0, 5, 8, PdfHighlightColor::Green);
    annot.add_highlight(1, 0, 0, 6, PdfHighlightColor::Pink);
    annot.add_signature_stroke(0, vec![(10, 120), (30, 110), (50, 125)], 0x1D4E_D8);
    let ser = annot.serialize_annotations();
    let mut annot2 = PdfAnnotator::from_document(&pdf_doc);
    if annot2.deserialize_annotations(&ser) != Ok(4)
        || annot2.highlights != annot.highlights
        || annot2.signatures != annot.signatures
        || annot2.thumbnails().len() != 2
    {
        return false;
    }
    fb.clear(bg_black);
    annot.draw_annotator_view(&mut fb, 0, 0, fb_w, fb_h, 0, pal);

    // 7. Time Machine starfield timeline & single-file restore
    let mut store = TimeMachineStore::new();
    let s1 = store.create_snapshot("h-01", &[("/note.txt", b"v1")], 1_700_000_000);
    let _s2 = store.create_snapshot("h-02", &[("/note.txt", b"v2"), ("/new.txt", b"hi")], 1_700_003_600);
    let mut tm = TimeMachineTimelineView::new();
    tm.sync_from_store(&store);
    if tm.snapshots.len() != 2 || !tm.step_older() {
        return false;
    }
    let Some(sel) = tm.selected() else {
        return false;
    };
    if sel.id != s1 || !tm.request_restore_file(s1, "/note.txt") {
        return false;
    }
    let Some((rid, rpath, rdata)) = tm.execute_restore_from_store(&store) else {
        return false;
    };
    if rid != s1 || rpath != "/note.txt" || rdata.as_slice() != b"v1" {
        return false;
    }
    fb.clear(bg_black);
    tm.draw_starfield_timeline(&mut fb, 0, 0, fb_w, fb_h, pal);

    // 8. Freeform infinite board pan/zoom/hit-test
    let mut ff = FreeformBoard::new();
    let sticky_id = ff.add_sticky(40, 40, 120, 80, 0xFE_F08A, "Idea");
    let _rect_id = ff.add_rect(220, 40, 80, 60, 0x3B_82F6, "Box");
    let _arrow_id = ff.add_arrow(160, 80, 220, 70, 0xF5_9E0B);
    if ff.hit_test(60, 60, 0, 0) != Some(sticky_id) {
        return false;
    }
    ff.pan(20, 10);
    ff.set_zoom(200);
    // World (40,40) at cam (20,10) zoom 200% -> screen ((40-20)*2, (40-10)*2) = (40, 60)
    if ff.world_to_screen(40, 40, 0, 0) != (40, 60) {
        return false;
    }
    if ff.hit_test(45, 65, 0, 0) != Some(sticky_id) {
        return false;
    }
    fb.clear(bg_black);
    ff.draw_board(&mut fb, 0, 0, fb_w, fb_h, pal);

    true
}
