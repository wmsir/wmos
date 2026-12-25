//! Coreutils text, stream, regex, hash, JSON (`jq`), math (`bc`), and archive (`tar`/`gzip`/`zip`/`dd`) utilities.
//!
//! 100% Rust Stable `#![no_std]` (`alloc`), pure-integer arithmetic (zero floating-point).
#![allow(dead_code)]

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use crate::arch::{cpu, pit, rtc};
use crate::boot_info::{BootSummary, FramebufferInfo};
use crate::crypto::{self, sha256, sha512};
use crate::drivers::wifi;
use crate::fs;
use crate::gfx::color::{self, Color, Theme};
use crate::gfx::plugin::UiPluginId;

use super::{CompatResult, ShellContext, ShellOut};

static XARGS_DEPTH: AtomicUsize = AtomicUsize::new(0);

/// Dispatches all POSIX/GNU/macOS text, stream, math, checksum, JSON, and archive utilities.
pub fn dispatch(
    prog: &str,
    args: &[String],
    stdin: Option<&str>,
    ctx: &mut ShellContext<'_>,
) -> Option<CompatResult> {
    match prog {
        "sed" => Some(cmd_sed(args, stdin, ctx)),
        "awk" => Some(cmd_awk(args, stdin, ctx)),
        "grep" => Some(cmd_grep(args, stdin, ctx, false, false)),
        "egrep" => Some(cmd_grep(args, stdin, ctx, true, false)),
        "fgrep" => Some(cmd_grep(args, stdin, ctx, false, true)),
        "cut" => Some(cmd_cut(args, stdin, ctx)),
        "tr" => Some(cmd_tr(args, stdin)),
        "sort" => Some(cmd_sort(args, stdin, ctx)),
        "uniq" => Some(cmd_uniq(args, stdin, ctx)),
        "diff" => Some(cmd_diff(args, stdin, ctx)),
        "cmp" => Some(cmd_cmp(args, stdin, ctx)),
        "comm" => Some(cmd_comm(args, stdin, ctx)),
        "paste" => Some(cmd_paste(args, stdin, ctx)),
        "tee" => Some(cmd_tee(args, stdin, ctx)),
        "xargs" => Some(cmd_xargs(args, stdin, ctx)),
        "echo" => Some(cmd_echo(args)),
        "printf" => Some(cmd_printf(args)),
        "cat" => Some(cmd_cat(args, stdin, ctx)),
        "head" => Some(cmd_head(args, stdin, ctx)),
        "tail" => Some(cmd_tail(args, stdin, ctx)),
        "wc" => Some(cmd_wc(args, stdin, ctx)),
        "tac" => Some(cmd_tac(args, stdin, ctx)),
        "rev" => Some(cmd_rev(args, stdin, ctx)),
        "nl" => Some(cmd_nl(args, stdin, ctx)),
        "fold" => Some(cmd_fold(args, stdin, ctx)),
        "column" => Some(cmd_column(args, stdin, ctx)),
        "yes" => Some(cmd_yes(args)),
        "seq" => Some(cmd_seq(args)),
        "shuf" => Some(cmd_shuf(args, stdin, ctx)),
        "strings" => Some(cmd_strings(args, stdin, ctx)),
        "hexdump" => Some(cmd_hexdump(args, stdin, ctx)),
        "xxd" => Some(cmd_xxd(args, stdin, ctx)),
        "od" => Some(cmd_od(args, stdin, ctx)),
        "base64" => Some(cmd_base64(args, stdin, ctx)),
        "md5sum" => Some(cmd_hash_sum("md5sum", HashAlg::Md5, args, stdin, ctx)),
        "md5" => Some(cmd_md5_macos(args, stdin, ctx)),
        "sha1sum" => Some(cmd_hash_sum("sha1sum", HashAlg::Sha1, args, stdin, ctx)),
        "sha256sum" => Some(cmd_hash_sum("sha256sum", HashAlg::Sha256, args, stdin, ctx)),
        "sha512sum" => Some(cmd_hash_sum("sha512sum", HashAlg::Sha512, args, stdin, ctx)),
        "shasum" => Some(cmd_shasum(args, stdin, ctx)),
        "cksum" => Some(cmd_cksum(args, stdin, ctx)),
        "expr" => Some(cmd_expr(args)),
        "bc" => Some(cmd_bc(args, stdin, ctx)),
        "factor" => Some(cmd_factor(args, stdin, ctx)),
        "jq" => Some(cmd_jq(args, stdin, ctx)),
        "tar" => Some(cmd_tar(args, ctx)),
        "gzip" => Some(cmd_gzip(args, stdin, ctx, false, false)),
        "gunzip" => Some(cmd_gzip(args, stdin, ctx, true, false)),
        "zcat" => Some(cmd_gzip(args, stdin, ctx, true, true)),
        "zip" => Some(cmd_zip(args, ctx)),
        "unzip" => Some(cmd_unzip(args, ctx)),
        "dd" => Some(cmd_dd(args, stdin, ctx)),
        _ => None,
    }
}

// ============================================================================
// Shared Text, Parsing & Formatting Helpers
// ============================================================================

fn split_lines_logical(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    body.split('\n').collect()
}

fn text_to_out(text: &str, col: Color) -> ShellOut {
    split_lines_logical(text)
        .into_iter()
        .map(|l| (String::from(l), col))
        .collect()
}

fn lines_to_out(lines: Vec<String>, col: Color) -> ShellOut {
    lines.into_iter().map(|l| (l, col)).collect()
}

fn load_multi_text(
    files: &[String],
    stdin: Option<&str>,
    ctx: &ShellContext<'_>,
) -> Result<String, String> {
    if files.is_empty() {
        return match stdin {
            Some(s) => Ok(String::from(s)),
            None => Ok(String::new()),
        };
    }
    let mut out = String::new();
    for f in files {
        let part = ctx
            .load_text_or_stdin(Some(f.as_str()), stdin)
            .map_err(|e| format!("{}: {}", f, e))?;
        out.push_str(&part);
        if !part.is_empty() && !part.ends_with('\n') && files.len() > 1 {
            out.push('\n');
        }
    }
    Ok(out)
}

fn load_multi_bytes(
    files: &[String],
    stdin: Option<&str>,
    ctx: &ShellContext<'_>,
) -> Result<Vec<u8>, String> {
    if files.is_empty() {
        return match stdin {
            Some(s) => Ok(s.as_bytes().to_vec()),
            None => Ok(Vec::new()),
        };
    }
    let mut out = Vec::new();
    for f in files {
        let part = ctx
            .load_bytes_or_stdin(Some(f.as_str()), stdin)
            .map_err(|e| format!("{}: {}", f, e))?;
        out.extend_from_slice(&part);
    }
    Ok(out)
}

fn parse_i64_str(s: &str) -> Option<i64> {
    s.trim().parse::<i64>().ok()
}

fn parse_i128_str(s: &str) -> Option<i128> {
    s.trim().parse::<i128>().ok()
}

fn parse_usize_str(s: &str) -> Option<usize> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        usize::from_str_radix(hex, 16).ok()
    } else if t.len() > 1 && t.starts_with('0') && t.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        usize::from_str_radix(t, 8).ok()
    } else {
        t.parse::<usize>().ok()
    }
}

fn parse_size_suffix(raw: &str) -> Option<usize> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let suffixes: &[(&str, usize)] = &[
        ("GB", 1_000_000_000),
        ("MB", 1_000_000),
        ("kB", 1_000),
        ("KB", 1_000),
        ("GiB", 1024 * 1024 * 1024),
        ("MiB", 1024 * 1024),
        ("KiB", 1024),
        ("G", 1024 * 1024 * 1024),
        ("g", 1024 * 1024 * 1024),
        ("M", 1024 * 1024),
        ("m", 1024 * 1024),
        ("K", 1024),
        ("k", 1024),
        ("b", 512),
        ("w", 2),
        ("c", 1),
    ];
    for &(suf, mult) in suffixes {
        if let Some(num) = t.strip_suffix(suf) {
            let n = parse_usize_str(num)?;
            return n.checked_mul(mult);
        }
    }
    parse_usize_str(t)
}

fn is_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn bytes_to_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn unescape_c_string(raw: &str, stop_on_c: bool) -> (String, bool) {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 1;
            match bytes[i] {
                b'n' => out.push('\n'),
                b't' => out.push('\t'),
                b'r' => out.push('\r'),
                b'\\' => out.push('\\'),
                b'"' => out.push('"'),
                b'\'' => out.push('\''),
                b'a' => out.push('\x07'),
                b'b' => out.push('\x08'),
                b'f' => out.push('\x0C'),
                b'v' => out.push('\x0B'),
                b'e' | b'E' => out.push('\x1B'),
                b'c' if stop_on_c => return (out, true),
                b'x' => {
                    let mut val = 0u8;
                    let mut cnt = 0usize;
                    while cnt < 2 && i + 1 < bytes.len() {
                        if let Some(d) = hex_val(bytes[i + 1]) {
                            val = (val << 4) | d;
                            i += 1;
                            cnt += 1;
                        } else {
                            break;
                        }
                    }
                    if cnt > 0 {
                        out.push(val as char);
                    } else {
                        out.push('\\');
                        out.push('x');
                    }
                }
                b'0'..=b'7' => {
                    let mut val = 0u32;
                    let mut cnt = 0usize;
                    if bytes[i] == b'0' && i + 1 < bytes.len() && (b'0'..=b'7').contains(&bytes[i + 1]) {
                        // `\0NNN` form (up to 3 octal digits after leading 0)
                        while cnt < 3 && i + 1 < bytes.len() && (b'0'..=b'7').contains(&bytes[i + 1]) {
                            i += 1;
                            val = (val << 3) | ((bytes[i] - b'0') as u32);
                            cnt += 1;
                        }
                    } else {
                        val = (bytes[i] - b'0') as u32;
                        cnt = 1;
                        while cnt < 3 && i + 1 < bytes.len() && (b'0'..=b'7').contains(&bytes[i + 1]) {
                            i += 1;
                            val = (val << 3) | ((bytes[i] - b'0') as u32);
                            cnt += 1;
                        }
                    }
                    out.push((val & 0xFF) as u8 as char);
                }
                other => {
                    out.push('\\');
                    out.push(other as char);
                }
            }
            i += 1;
        } else {
            let ch = raw[i..].chars().next().unwrap_or('\0');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    (out, false)
}

// ============================================================================
// Pure-Integer Regex Engine (ERE + BRE compatible, capture groups, safe bounds)
// ============================================================================

const MAX_REGEX_STEPS: usize = 200_000;

#[derive(Clone)]
enum CharMatcher {
    Any,
    Literal(char),
    Digit(bool),
    Word(bool),
    Space(bool),
    Class {
        negated: bool,
        singles: Vec<char>,
        ranges: Vec<(char, char)>,
    },
}

impl CharMatcher {
    fn matches(&self, c: char, icase: bool) -> bool {
        let cmp = if icase { c.to_ascii_lowercase() } else { c };
        match self {
            Self::Any => true,
            Self::Literal(target) => {
                let t = if icase {
                    target.to_ascii_lowercase()
                } else {
                    *target
                };
                cmp == t
            }
            Self::Digit(neg) => c.is_ascii_digit() ^ *neg,
            Self::Word(neg) => is_word_char(c) ^ *neg,
            Self::Space(neg) => c.is_ascii_whitespace() ^ *neg,
            Self::Class {
                negated,
                singles,
                ranges,
            } => {
                let mut hit = false;
                for &s in singles {
                    let st = if icase { s.to_ascii_lowercase() } else { s };
                    if cmp == st {
                        hit = true;
                        break;
                    }
                }
                if !hit {
                    for &(lo, hi) in ranges {
                        let lo_c = if icase { lo.to_ascii_lowercase() } else { lo };
                        let hi_c = if icase { hi.to_ascii_lowercase() } else { hi };
                        if cmp >= lo_c && cmp <= hi_c {
                            hit = true;
                            break;
                        }
                    }
                }
                hit ^ *negated
            }
        }
    }
}

#[derive(Clone)]
enum RegexNode {
    AnchorStart,
    AnchorEnd,
    WordBoundary(bool),
    Atom(CharMatcher),
    Group {
        index: usize,
        branches: Vec<Vec<RegexNode>>,
    },
    Repeat {
        inner: alloc::boxed::Box<RegexNode>,
        min: usize,
        max: Option<usize>,
    },
}

#[derive(Clone)]
struct Regex {
    branches: Vec<Vec<RegexNode>>,
    groups: usize,
    icase: bool,
}

#[derive(Clone)]
struct RegexMatch {
    start_char: usize,
    end_char: usize,
    captures: Vec<Option<(usize, usize)>>,
}

struct RegexParser {
    chars: Vec<char>,
    pos: usize,
    groups: usize,
}

impl RegexParser {
    fn parse(pattern: &str, icase: bool) -> Result<Regex, &'static str> {
        let mut p = Self {
            chars: pattern.chars().collect(),
            pos: 0,
            groups: 0,
        };
        let branches = p.parse_alternation(false)?;
        Ok(Regex {
            branches,
            groups: p.groups,
            icase,
        })
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn parse_alternation(&mut self, in_group: bool) -> Result<Vec<Vec<RegexNode>>, &'static str> {
        let mut branches = Vec::new();
        branches.push(self.parse_sequence(in_group)?);
        while let Some(c) = self.peek() {
            if c == '|' {
                self.pos += 1;
                branches.push(self.parse_sequence(in_group)?);
            } else if c == '\\' && self.chars.get(self.pos + 1) == Some(&'|') {
                self.pos += 2;
                branches.push(self.parse_sequence(in_group)?);
            } else {
                break;
            }
        }
        Ok(branches)
    }

    fn parse_sequence(&mut self, in_group: bool) -> Result<Vec<RegexNode>, &'static str> {
        let mut seq = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' {
                break;
            }
            if c == '\\' && self.chars.get(self.pos + 1) == Some(&'|') {
                break;
            }
            if in_group && (c == ')' || (c == '\\' && self.chars.get(self.pos + 1) == Some(&')'))) {
                break;
            }
            let atom = self.parse_atom()?;
            let quantified = self.parse_quantifier(atom);
            seq.push(quantified);
        }
        Ok(seq)
    }

    fn parse_atom(&mut self) -> Result<RegexNode, &'static str> {
        let c = self.peek().ok_or("unexpected end of regex")?;
        match c {
            '^' => {
                self.pos += 1;
                Ok(RegexNode::AnchorStart)
            }
            '$' => {
                self.pos += 1;
                Ok(RegexNode::AnchorEnd)
            }
            '.' => {
                self.pos += 1;
                Ok(RegexNode::Atom(CharMatcher::Any))
            }
            '[' => self.parse_class(),
            '(' => {
                let save_pos = self.pos;
                let save_groups = self.groups;
                self.pos += 1;
                self.groups += 1;
                let idx = self.groups;
                let branches = self.parse_alternation(true)?;
                if self.peek() == Some(')') {
                    self.pos += 1;
                    Ok(RegexNode::Group {
                        index: idx,
                        branches,
                    })
                } else {
                    self.pos = save_pos + 1;
                    self.groups = save_groups;
                    Ok(RegexNode::Atom(CharMatcher::Literal('(')))
                }
            }
            '\\' => {
                self.pos += 1;
                let Some(next) = self.peek() else {
                    return Ok(RegexNode::Atom(CharMatcher::Literal('\\')));
                };
                match next {
                    '(' => {
                        let save_pos = self.pos;
                        let save_groups = self.groups;
                        self.pos += 1;
                        self.groups += 1;
                        let idx = self.groups;
                        let branches = self.parse_alternation(true)?;
                        if self.peek() == Some('\\') && self.chars.get(self.pos + 1) == Some(&')') {
                            self.pos += 2;
                            Ok(RegexNode::Group {
                                index: idx,
                                branches,
                            })
                        } else {
                            self.pos = save_pos + 1;
                            self.groups = save_groups;
                            Ok(RegexNode::Atom(CharMatcher::Literal('(')))
                        }
                    }
                    'd' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Digit(false)))
                    }
                    'D' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Digit(true)))
                    }
                    'w' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Word(false)))
                    }
                    'W' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Word(true)))
                    }
                    's' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Space(false)))
                    }
                    'S' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Space(true)))
                    }
                    'b' => {
                        self.pos += 1;
                        Ok(RegexNode::WordBoundary(false))
                    }
                    'B' => {
                        self.pos += 1;
                        Ok(RegexNode::WordBoundary(true))
                    }
                    '<' | '>' => {
                        self.pos += 1;
                        Ok(RegexNode::WordBoundary(false))
                    }
                    't' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Literal('\t')))
                    }
                    'n' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Literal('\n')))
                    }
                    'r' => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Literal('\r')))
                    }
                    other => {
                        self.pos += 1;
                        Ok(RegexNode::Atom(CharMatcher::Literal(other)))
                    }
                }
            }
            other => {
                self.pos += 1;
                Ok(RegexNode::Atom(CharMatcher::Literal(other)))
            }
        }
    }

    fn parse_class(&mut self) -> Result<RegexNode, &'static str> {
        let start = self.pos;
        self.pos += 1; // skip '['
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut singles = Vec::new();
        let mut ranges = Vec::new();
        let mut first = true;
        while let Some(c) = self.peek() {
            if c == ']' && !first {
                self.pos += 1;
                return Ok(RegexNode::Atom(CharMatcher::Class {
                    negated,
                    singles,
                    ranges,
                }));
            }
            first = false;
            if c == '[' && self.chars.get(self.pos + 1) == Some(&':') {
                if let Some((class_name, end_pos)) = self.try_posix_class() {
                    push_posix_class_chars(class_name, &mut singles, &mut ranges);
                    self.pos = end_pos;
                    continue;
                }
            }
            let ch = if c == '\\' && self.pos + 1 < self.chars.len() {
                self.pos += 1;
                let esc = self.chars[self.pos];
                self.pos += 1;
                match esc {
                    't' => '\t',
                    'n' => '\n',
                    'r' => '\r',
                    'd' => {
                        ranges.push(('0', '9'));
                        continue;
                    }
                    's' => {
                        singles.extend_from_slice(&[' ', '\t', '\r', '\n']);
                        continue;
                    }
                    'w' => {
                        ranges.push(('a', 'z'));
                        ranges.push(('A', 'Z'));
                        ranges.push(('0', '9'));
                        singles.push('_');
                        continue;
                    }
                    other => other,
                }
            } else {
                self.pos += 1;
                c
            };
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|&n| n != ']') {
                self.pos += 1; // skip '-'
                let end_c = self.chars[self.pos];
                self.pos += 1;
                if ch <= end_c {
                    ranges.push((ch, end_c));
                } else {
                    ranges.push((end_c, ch));
                }
            } else {
                singles.push(ch);
            }
        }
        // Unclosed '[', treat literally
        self.pos = start + 1;
        Ok(RegexNode::Atom(CharMatcher::Literal('[')))
    }

    fn try_posix_class(&self) -> Option<(&'static str, usize)> {
        let mut end = self.pos + 2;
        let mut name = String::new();
        while end + 1 < self.chars.len() {
            if self.chars[end] == ':' && self.chars[end + 1] == ']' {
                let matched = match name.as_str() {
                    "digit" => "digit",
                    "alpha" => "alpha",
                    "alnum" => "alnum",
                    "lower" => "lower",
                    "upper" => "upper",
                    "space" => "space",
                    "blank" => "blank",
                    "xdigit" => "xdigit",
                    "punct" => "punct",
                    _ => return None,
                };
                return Some((matched, end + 2));
            }
            name.push(self.chars[end]);
            end += 1;
            if name.len() > 12 {
                return None;
            }
        }
        None
    }

    fn parse_quantifier(&mut self, node: RegexNode) -> RegexNode {
        if matches!(
            node,
            RegexNode::AnchorStart | RegexNode::AnchorEnd | RegexNode::WordBoundary(_)
        ) {
            return node;
        }
        let Some(c) = self.peek() else {
            return node;
        };
        let (min, max) = match c {
            '*' => {
                self.pos += 1;
                (0usize, None)
            }
            '+' => {
                self.pos += 1;
                (1usize, None)
            }
            '?' => {
                self.pos += 1;
                (0usize, Some(1))
            }
            '\\' if self.chars.get(self.pos + 1) == Some(&'+') => {
                self.pos += 2;
                (1usize, None)
            }
            '\\' if self.chars.get(self.pos + 1) == Some(&'?') => {
                self.pos += 2;
                (0usize, Some(1))
            }
            '{' => {
                if let Some((mn, mx, next_pos)) = self.try_brace_quant(false) {
                    self.pos = next_pos;
                    (mn, mx)
                } else {
                    return node;
                }
            }
            '\\' if self.chars.get(self.pos + 1) == Some(&'{') => {
                if let Some((mn, mx, next_pos)) = self.try_brace_quant(true) {
                    self.pos = next_pos;
                    (mn, mx)
                } else {
                    return node;
                }
            }
            _ => return node,
        };
        RegexNode::Repeat {
            inner: alloc::boxed::Box::new(node),
            min,
            max,
        }
    }

    fn try_brace_quant(&self, escaped: bool) -> Option<(usize, Option<usize>, usize)> {
        let mut p = self.pos + if escaped { 2 } else { 1 };
        let mut n1 = String::new();
        while p < self.chars.len() && self.chars[p].is_ascii_digit() {
            n1.push(self.chars[p]);
            p += 1;
        }
        if n1.is_empty() {
            return None;
        }
        let min = n1.parse::<usize>().ok()?;
        let mut max = Some(min);
        if p < self.chars.len() && self.chars[p] == ',' {
            p += 1;
            let mut n2 = String::new();
            while p < self.chars.len() && self.chars[p].is_ascii_digit() {
                n2.push(self.chars[p]);
                p += 1;
            }
            if n2.is_empty() {
                max = None;
            } else {
                max = Some(n2.parse::<usize>().ok()?);
            }
        }
        if escaped {
            if self.chars.get(p) == Some(&'\\') && self.chars.get(p + 1) == Some(&'}') {
                return Some((min, max, p + 2));
            }
        } else if self.chars.get(p) == Some(&'}') {
            return Some((min, max, p + 1));
        }
        None
    }
}

fn push_posix_class_chars(name: &str, singles: &mut Vec<char>, ranges: &mut Vec<(char, char)>) {
    match name {
        "digit" => ranges.push(('0', '9')),
        "lower" => ranges.push(('a', 'z')),
        "upper" => ranges.push(('A', 'Z')),
        "alpha" => {
            ranges.push(('a', 'z'));
            ranges.push(('A', 'Z'));
        }
        "alnum" => {
            ranges.push(('a', 'z'));
            ranges.push(('A', 'Z'));
            ranges.push(('0', '9'));
        }
        "xdigit" => {
            ranges.push(('0', '9'));
            ranges.push(('a', 'f'));
            ranges.push(('A', 'F'));
        }
        "blank" => {
            singles.push(' ');
            singles.push('\t');
        }
        "space" => {
            singles.extend_from_slice(&[' ', '\t', '\n', '\r', '\x0B', '\x0C']);
        }
        "punct" => {
            for b in 33u8..=126u8 {
                let c = b as char;
                if !c.is_ascii_alphanumeric() {
                    singles.push(c);
                }
            }
        }
        _ => {}
    }
}

impl Regex {
    fn compile(pattern: &str, icase: bool) -> Result<Self, &'static str> {
        RegexParser::parse(pattern, icase)
    }

    fn is_match(&self, text: &str) -> bool {
        self.find_first(text).is_some()
    }

    fn find_first(&self, text: &str) -> Option<RegexMatch> {
        let chars: Vec<char> = text.chars().collect();
        self.find_from(&chars, 0)
    }

    fn find_from(&self, chars: &[char], start_from: usize) -> Option<RegexMatch> {
        let mut steps = 0usize;
        for start in start_from..=chars.len() {
            let mut caps = vec![None; self.groups + 1];
            if let Some(end) = self.match_branches(&self.branches, chars, start, &mut caps, &mut steps) {
                caps[0] = Some((start, end));
                return Some(RegexMatch {
                    start_char: start,
                    end_char: end,
                    captures: caps,
                });
            }
            if steps >= MAX_REGEX_STEPS {
                break;
            }
        }
        None
    }

    fn find_at(&self, chars: &[char], pos: usize) -> Option<RegexMatch> {
        let mut steps = 0usize;
        let mut caps = vec![None; self.groups + 1];
        if let Some(end) = self.match_branches(&self.branches, chars, pos, &mut caps, &mut steps) {
            caps[0] = Some((pos, end));
            return Some(RegexMatch {
                start_char: pos,
                end_char: end,
                captures: caps,
            });
        }
        None
    }

    fn find_all(&self, text: &str) -> Vec<RegexMatch> {
        let chars: Vec<char> = text.chars().collect();
        let mut out = Vec::new();
        let mut pos = 0usize;
        while pos <= chars.len() {
            let Some(m) = self.find_from(&chars, pos) else {
                break;
            };
            let next_pos = if m.end_char > m.start_char {
                m.end_char
            } else {
                m.end_char + 1
            };
            out.push(m);
            if next_pos > chars.len() {
                break;
            }
            pos = next_pos;
        }
        out
    }

    fn match_branches(
        &self,
        branches: &[Vec<RegexNode>],
        chars: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        for br in branches {
            let saved = caps.clone();
            if let Some(end) = self.match_seq(br, 0, chars, pos, caps, steps) {
                return Some(end);
            }
            *caps = saved;
            if *steps >= MAX_REGEX_STEPS {
                return None;
            }
        }
        None
    }

    fn match_seq(
        &self,
        seq: &[RegexNode],
        idx: usize,
        chars: &[char],
        pos: usize,
        caps: &mut Vec<Option<(usize, usize)>>,
        steps: &mut usize,
    ) -> Option<usize> {
        *steps += 1;
        if *steps >= MAX_REGEX_STEPS {
            return None;
        }
        if idx >= seq.len() {
            return Some(pos);
        }
        match &seq[idx] {
            RegexNode::AnchorStart => {
                if pos == 0 {
                    self.match_seq(seq, idx + 1, chars, pos, caps, steps)
                } else {
                    None
                }
            }
            RegexNode::AnchorEnd => {
                if pos == chars.len() {
                    self.match_seq(seq, idx + 1, chars, pos, caps, steps)
                } else {
                    None
                }
            }
            RegexNode::WordBoundary(neg) => {
                let left_word = pos > 0 && is_word_char(chars[pos - 1]);
                let right_word = pos < chars.len() && is_word_char(chars[pos]);
                let is_b = left_word != right_word;
                if is_b ^ *neg {
                    self.match_seq(seq, idx + 1, chars, pos, caps, steps)
                } else {
                    None
                }
            }
            RegexNode::Atom(m) => {
                if pos < chars.len() && m.matches(chars[pos], self.icase) {
                    self.match_seq(seq, idx + 1, chars, pos + 1, caps, steps)
                } else {
                    None
                }
            }
            RegexNode::Group { index, branches } => {
                for br in branches {
                    let saved = caps.clone();
                    if let Some(after_group) = self.match_seq(br, 0, chars, pos, caps, steps) {
                        if *index < caps.len() {
                            caps[*index] = Some((pos, after_group));
                        }
                        if let Some(end) = self.match_seq(seq, idx + 1, chars, after_group, caps, steps) {
                            return Some(end);
                        }
                    }
                    *caps = saved;
                    if *steps >= MAX_REGEX_STEPS {
                        return None;
                    }
                }
                None
            }
            RegexNode::Repeat { inner, min, max } => {
                let mut states: Vec<(usize, Vec<Option<(usize, usize)>>)> = Vec::new();
                states.push((pos, caps.clone()));
                let limit = max.unwrap_or(chars.len() - pos + 1);
                let mut cur_pos = pos;
                let mut cur_caps = caps.clone();
                let single = core::slice::from_ref(inner.as_ref());
                for _ in 0..limit {
                    let mut next_caps = cur_caps.clone();
                    if let Some(np) = self.match_seq(single, 0, chars, cur_pos, &mut next_caps, steps) {
                        let progressed = np > cur_pos;
                        cur_pos = np;
                        cur_caps = next_caps;
                        states.push((cur_pos, cur_caps.clone()));
                        if !progressed && states.len() > *min + 1 {
                            break;
                        }
                    } else {
                        break;
                    }
                    if *steps >= MAX_REGEX_STEPS {
                        return None;
                    }
                }
                let max_count = states.len() - 1;
                if max_count < *min {
                    return None;
                }
                for count in (*min..=max_count).rev() {
                    let (st_pos, ref st_caps) = states[count];
                    let mut try_caps = st_caps.clone();
                    if let Some(end) = self.match_seq(seq, idx + 1, chars, st_pos, &mut try_caps, steps) {
                        *caps = try_caps;
                        return Some(end);
                    }
                    if *steps >= MAX_REGEX_STEPS {
                        return None;
                    }
                }
                None
            }
        }
    }
}

fn char_slice_to_string(chars: &[char], start: usize, end: usize) -> String {
    chars[start..end].iter().collect()
}

// ============================================================================
// 1. Stream Editing & Pattern Matching: sed, awk, grep/egrep/fgrep
// ============================================================================

#[derive(Clone)]
enum SedAddr {
    Line(usize),
    Last,
    Regex(Regex),
}

#[derive(Clone)]
enum SedOp {
    Sub {
        re: Regex,
        rep: String,
        global: bool,
        print: bool,
        nth: usize,
    },
    Delete,
    Print,
    Trans {
        src: Vec<char>,
        dst: Vec<char>,
    },
    Quit,
    LineNum,
    Append(String),
    Insert(String),
    Change(String),
}

#[derive(Clone)]
struct SedCmd {
    addr1: Option<SedAddr>,
    addr2: Option<SedAddr>,
    negated: bool,
    op: SedOp,
}

fn parse_sed_script(script: &str) -> Result<Vec<SedCmd>, String> {
    let chars: Vec<char> = script.chars().collect();
    let mut pos = 0usize;
    let mut cmds = Vec::new();
    while pos < chars.len() {
        while pos < chars.len()
            && (chars[pos].is_ascii_whitespace() || chars[pos] == ';')
        {
            pos += 1;
        }
        if pos >= chars.len() {
            break;
        }
        if chars[pos] == '#' {
            while pos < chars.len() && chars[pos] != '\n' {
                pos += 1;
            }
            continue;
        }
        let addr1 = parse_sed_addr(&chars, &mut pos)?;
        while pos < chars.len() && (chars[pos] == ' ' || chars[pos] == '\t') {
            pos += 1;
        }
        let addr2 = if pos < chars.len() && chars[pos] == ',' {
            pos += 1;
            while pos < chars.len() && (chars[pos] == ' ' || chars[pos] == '\t') {
                pos += 1;
            }
            parse_sed_addr(&chars, &mut pos)?
        } else {
            None
        };
        while pos < chars.len() && (chars[pos] == ' ' || chars[pos] == '\t') {
            pos += 1;
        }
        let negated = if pos < chars.len() && chars[pos] == '!' {
            pos += 1;
            while pos < chars.len() && (chars[pos] == ' ' || chars[pos] == '\t') {
                pos += 1;
            }
            true
        } else {
            false
        };
        if pos >= chars.len() {
            return Err(String::from("sed: missing command"));
        }
        let op_ch = chars[pos];
        pos += 1;
        let op = match op_ch {
            'd' => SedOp::Delete,
            'p' => SedOp::Print,
            'q' => SedOp::Quit,
            '=' => SedOp::LineNum,
            'a' | 'i' | 'c' => {
                if pos < chars.len() && chars[pos] == '\\' {
                    pos += 1;
                }
                if pos < chars.len() && chars[pos] == '\n' {
                    pos += 1;
                }
                let start = pos;
                while pos < chars.len() && chars[pos] != '\n' && chars[pos] != ';' {
                    pos += 1;
                }
                let text: String = chars[start..pos].iter().collect();
                match op_ch {
                    'a' => SedOp::Append(text),
                    'i' => SedOp::Insert(text),
                    _ => SedOp::Change(text),
                }
            }
            's' => {
                if pos >= chars.len() {
                    return Err(String::from("sed: unterminated s command"));
                }
                let delim = chars[pos];
                pos += 1;
                let pat = parse_sed_delimited(&chars, &mut pos, delim)?;
                let rep = parse_sed_delimited(&chars, &mut pos, delim)?;
                let mut global = false;
                let mut icase = false;
                let mut print = false;
                let mut nth = 0usize;
                while pos < chars.len() && !chars[pos].is_ascii_whitespace() && chars[pos] != ';' {
                    match chars[pos] {
                        'g' => global = true,
                        'i' | 'I' => icase = true,
                        'p' => print = true,
                        d if d.is_ascii_digit() => {
                            nth = nth.saturating_mul(10).saturating_add((d as u8 - b'0') as usize);
                        }
                        _ => {}
                    }
                    pos += 1;
                }
                let re = Regex::compile(&pat, icase)
                    .map_err(|e| format!("sed: invalid regex '{}': {}", pat, e))?;
                SedOp::Sub {
                    re,
                    rep,
                    global,
                    print,
                    nth,
                }
            }
            'y' => {
                if pos >= chars.len() {
                    return Err(String::from("sed: unterminated y command"));
                }
                let delim = chars[pos];
                pos += 1;
                let src_s = parse_sed_delimited(&chars, &mut pos, delim)?;
                let dst_s = parse_sed_delimited(&chars, &mut pos, delim)?;
                let src: Vec<char> = src_s.chars().collect();
                let dst: Vec<char> = dst_s.chars().collect();
                if src.len() != dst.len() {
                    return Err(String::from("sed: y command strings have different lengths"));
                }
                SedOp::Trans { src, dst }
            }
            other => return Err(format!("sed: unsupported command '{}'", other)),
        };
        cmds.push(SedCmd {
            addr1,
            addr2,
            negated,
            op,
        });
    }
    Ok(cmds)
}

fn parse_sed_addr(chars: &[char], pos: &mut usize) -> Result<Option<SedAddr>, String> {
    if *pos >= chars.len() {
        return Ok(None);
    }
    if chars[*pos] == '$' {
        *pos += 1;
        return Ok(Some(SedAddr::Last));
    }
    if chars[*pos].is_ascii_digit() {
        let mut n = 0usize;
        while *pos < chars.len() && chars[*pos].is_ascii_digit() {
            n = n.saturating_mul(10).saturating_add((chars[*pos] as u8 - b'0') as usize);
            *pos += 1;
        }
        return Ok(Some(SedAddr::Line(n)));
    }
    if chars[*pos] == '/' {
        *pos += 1;
        let pat = parse_sed_delimited(chars, pos, '/')?;
        let re = Regex::compile(&pat, false)
            .map_err(|e| format!("sed: invalid address regex '{}': {}", pat, e))?;
        return Ok(Some(SedAddr::Regex(re)));
    }
    Ok(None)
}

fn parse_sed_delimited(chars: &[char], pos: &mut usize, delim: char) -> Result<String, String> {
    let mut out = String::new();
    while *pos < chars.len() {
        let c = chars[*pos];
        if c == delim {
            *pos += 1;
            return Ok(out);
        }
        if c == '\\' && *pos + 1 < chars.len() {
            let next = chars[*pos + 1];
            if next == delim {
                out.push(delim);
                *pos += 2;
                continue;
            }
            out.push('\\');
            out.push(next);
            *pos += 2;
            continue;
        }
        out.push(c);
        *pos += 1;
    }
    Err(String::from("sed: unterminated delimiter"))
}

fn sed_addr_matches(addr: &SedAddr, line_no: usize, total: usize, line: &str) -> bool {
    match addr {
        SedAddr::Line(n) => line_no == *n,
        SedAddr::Last => line_no == total,
        SedAddr::Regex(re) => re.is_match(line),
    }
}

fn sed_expand_replacement(rep: &str, chars: &[char], m: &RegexMatch) -> String {
    let rchars: Vec<char> = rep.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;
    while i < rchars.len() {
        if rchars[i] == '&' {
            out.push_str(&char_slice_to_string(chars, m.start_char, m.end_char));
            i += 1;
        } else if rchars[i] == '\\' && i + 1 < rchars.len() {
            let next = rchars[i + 1];
            match next {
                '&' => out.push('&'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '0'..='9' => {
                    let g = (next as u8 - b'0') as usize;
                    if let Some(Some((s, e))) = m.captures.get(g) {
                        out.push_str(&char_slice_to_string(chars, *s, *e));
                    }
                }
                other => out.push(other),
            }
            i += 2;
        } else {
            out.push(rchars[i]);
            i += 1;
        }
    }
    out
}

fn sed_apply_sub(
    line: &str,
    re: &Regex,
    rep: &str,
    global: bool,
    nth: usize,
) -> (String, bool) {
    let chars: Vec<char> = line.chars().collect();
    if global && nth == 0 {
        let matches = re.find_all(line);
        if matches.is_empty() {
            return (String::from(line), false);
        }
        let mut out = String::new();
        let mut last = 0usize;
        for m in matches {
            if m.start_char < last {
                continue;
            }
            out.push_str(&char_slice_to_string(&chars, last, m.start_char));
            out.push_str(&sed_expand_replacement(rep, &chars, &m));
            last = m.end_char;
        }
        out.push_str(&char_slice_to_string(&chars, last, chars.len()));
        (out, true)
    } else {
        let target_idx = if nth == 0 { 1 } else { nth };
        let matches = re.find_all(line);
        let Some(m) = matches.get(target_idx - 1) else {
            return (String::from(line), false);
        };
        let mut out = String::new();
        out.push_str(&char_slice_to_string(&chars, 0, m.start_char));
        out.push_str(&sed_expand_replacement(rep, &chars, m));
        out.push_str(&char_slice_to_string(&chars, m.end_char, chars.len()));
        (out, true)
    }
}

fn run_sed_on_text(text: &str, cmds: &[SedCmd], quiet: bool) -> Vec<String> {
    let lines = split_lines_logical(text);
    let total = lines.len();
    let mut range_active = vec![false; cmds.len()];
    let mut out = Vec::new();
    for (idx, raw_line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let mut pat = String::from(*raw_line);
        let mut deleted = false;
        let mut quit = false;
        let mut appends: Vec<String> = Vec::new();

        for (ci, cmd) in cmds.iter().enumerate() {
            let active = match (&cmd.addr1, &cmd.addr2) {
                (None, _) => true,
                (Some(a1), None) => sed_addr_matches(a1, line_no, total, &pat),
                (Some(a1), Some(a2)) => {
                    if !range_active[ci] {
                        if sed_addr_matches(a1, line_no, total, &pat) {
                            let end_now = match a2 {
                                SedAddr::Line(n) => line_no >= *n,
                                _ => sed_addr_matches(a2, line_no, total, &pat),
                            };
                            if !end_now {
                                range_active[ci] = true;
                            }
                            true
                        } else {
                            false
                        }
                    } else {
                        if match a2 {
                            SedAddr::Line(n) => line_no >= *n,
                            _ => sed_addr_matches(a2, line_no, total, &pat),
                        } {
                            range_active[ci] = false;
                        }
                        true
                    }
                }
            };
            let matched = if cmd.negated { !active } else { active };
            if !matched {
                continue;
            }
            match &cmd.op {
                SedOp::Sub {
                    re,
                    rep,
                    global,
                    print,
                    nth,
                } => {
                    let (new_pat, did_sub) = sed_apply_sub(&pat, re, rep, *global, *nth);
                    pat = new_pat;
                    if did_sub && *print {
                        for l in split_lines_logical(&pat) {
                            out.push(String::from(l));
                        }
                    }
                }
                SedOp::Delete => {
                    deleted = true;
                    break;
                }
                SedOp::Print => {
                    for l in split_lines_logical(&pat) {
                        out.push(String::from(l));
                    }
                }
                SedOp::Trans { src, dst } => {
                    let mut next = String::with_capacity(pat.len());
                    for c in pat.chars() {
                        if let Some(pos) = src.iter().position(|&sc| sc == c) {
                            next.push(dst[pos]);
                        } else {
                            next.push(c);
                        }
                    }
                    pat = next;
                }
                SedOp::LineNum => {
                    out.push(format!("{}", line_no));
                }
                SedOp::Insert(t) => {
                    out.push(t.clone());
                }
                SedOp::Append(t) => {
                    appends.push(t.clone());
                }
                SedOp::Change(t) => {
                    out.push(t.clone());
                    deleted = true;
                    break;
                }
                SedOp::Quit => {
                    quit = true;
                    break;
                }
            }
        }
        if !deleted && !quiet {
            if pat.contains('\n') {
                for l in split_lines_logical(&pat) {
                    out.push(String::from(l));
                }
            } else {
                out.push(pat);
            }
        }
        for a in appends {
            out.push(a);
        }
        if quit {
            break;
        }
    }
    out
}

fn cmd_sed(args: &[String], stdin: Option<&str>, ctx: &mut ShellContext<'_>) -> CompatResult {
    let mut quiet = false;
    let mut in_place = false;
    let mut scripts: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    let mut end_opts = false;

    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            if a == "-n" || a == "--quiet" || a == "--silent" {
                quiet = true;
                i += 1;
                continue;
            }
            if a == "-E" || a == "-r" {
                i += 1;
                continue;
            }
            if a == "-e" {
                if i + 1 >= args.len() {
                    return CompatResult::err("sed: option -e requires an argument");
                }
                scripts.push(args[i + 1].clone());
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-e") {
                scripts.push(String::from(rest));
                i += 1;
                continue;
            }
            if a == "-i" || a.starts_with("-i") {
                in_place = true;
                // Handle BSD macOS `sed -i '' <script> <file>` empty backup suffix
                if a == "-i" && i + 2 < args.len() && args[i + 1].is_empty() {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            // Combined short flags like `-ne`, `-ni`
            let mut handled = true;
            let bytes = a.as_bytes();
            let mut j = 1usize;
            while j < bytes.len() {
                match bytes[j] {
                    b'n' => quiet = true,
                    b'i' => in_place = true,
                    b'E' | b'r' => {}
                    b'e' => {
                        if j + 1 < bytes.len() {
                            scripts.push(String::from(&a[j + 1..]));
                        } else if i + 1 < args.len() {
                            i += 1;
                            scripts.push(args[i].clone());
                        } else {
                            return CompatResult::err("sed: option -e requires an argument");
                        }
                        break;
                    }
                    _ => {
                        handled = false;
                        break;
                    }
                }
                j += 1;
            }
            if handled {
                i += 1;
                continue;
            }
        }
        if scripts.is_empty() {
            scripts.push(args[i].clone());
        } else {
            files.push(args[i].clone());
        }
        i += 1;
    }

    if scripts.is_empty() {
        return CompatResult::err("usage: sed [-n] [-i] [-e script] [script] [file ...]");
    }
    let combined = scripts.join("\n");
    let cmds = match parse_sed_script(&combined) {
        Ok(c) => c,
        Err(e) => return CompatResult::err(e),
    };

    if in_place && !files.is_empty() {
        for f in &files {
            let Some(text) = ctx.read_file_string(f) else {
                return CompatResult::err(format!("sed: {}: No such file or directory", f));
            };
            let result_lines = run_sed_on_text(&text, &cmds, quiet);
            let mut payload = result_lines.join("\n");
            if !result_lines.is_empty() {
                payload.push('\n');
            }
            if let Err(e) = ctx.write_file_bytes(f, payload.as_bytes()) {
                return CompatResult::err(format!("sed: {}: {}", f, e));
            }
        }
        return CompatResult::empty_ok();
    }

    let input = match load_multi_text(&files, stdin, ctx) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("sed: {}", e)),
    };
    let out = run_sed_on_text(&input, &cmds, quiet);
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

// ----------------------------------------------------------------------------
// AWK Interpreter (pure integer i128 arithmetic, ZERO floating-point)
// ----------------------------------------------------------------------------

const MAX_AWK_STEPS: usize = 200_000;

#[derive(Clone, Debug)]
enum AwkTok {
    Ident(String),
    Number(i128),
    Str(String),
    Regex(String),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Semi,
    Comma,
    Dollar,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    PlusPlus,
    MinusMinus,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    EqEq,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    Tilde,
    BangTilde,
    AndAnd,
    OrOr,
    Bang,
    Question,
    Colon,
    Newline,
}

fn lex_awk(src: &str) -> Result<Vec<AwkTok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut toks = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            continue;
        }
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '\n' {
            toks.push(AwkTok::Newline);
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    match chars[i] {
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        'r' => s.push('\r'),
                        '\\' => s.push('\\'),
                        '"' => s.push('"'),
                        other => s.push(other),
                    }
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            toks.push(AwkTok::Str(s));
            continue;
        }
        // Distinguish regex literal `/pat/` from division `/`
        let prev_is_val = matches!(
            toks.last(),
            Some(
                AwkTok::Ident(_)
                    | AwkTok::Number(_)
                    | AwkTok::Str(_)
                    | AwkTok::RParen
                    | AwkTok::RBracket
                    | AwkTok::PlusPlus
                    | AwkTok::MinusMinus
            )
        );
        if c == '/' && !prev_is_val {
            i += 1;
            let mut pat = String::new();
            while i < chars.len() && chars[i] != '/' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    if chars[i + 1] == '/' {
                        pat.push('/');
                        i += 2;
                        continue;
                    }
                    pat.push('\\');
                    pat.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                pat.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() {
                return Err(String::from("awk: unterminated regex literal"));
            }
            i += 1;
            toks.push(AwkTok::Regex(pat));
            continue;
        }
        if c.is_ascii_digit() {
            let mut n = 0i128;
            while i < chars.len() && chars[i].is_ascii_digit() {
                n = n.saturating_mul(10).saturating_add((chars[i] as u8 - b'0') as i128);
                i += 1;
            }
            toks.push(AwkTok::Number(n));
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let mut id = String::new();
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                id.push(chars[i]);
                i += 1;
            }
            toks.push(AwkTok::Ident(id));
            continue;
        }
        let next = chars.get(i + 1).copied();
        let tok = match (c, next) {
            ('+', Some('+')) => {
                i += 2;
                AwkTok::PlusPlus
            }
            ('-', Some('-')) => {
                i += 2;
                AwkTok::MinusMinus
            }
            ('+', Some('=')) => {
                i += 2;
                AwkTok::PlusEq
            }
            ('-', Some('=')) => {
                i += 2;
                AwkTok::MinusEq
            }
            ('*', Some('=')) => {
                i += 2;
                AwkTok::StarEq
            }
            ('/', Some('=')) => {
                i += 2;
                AwkTok::SlashEq
            }
            ('%', Some('=')) => {
                i += 2;
                AwkTok::PercentEq
            }
            ('=', Some('=')) => {
                i += 2;
                AwkTok::EqEq
            }
            ('!', Some('=')) => {
                i += 2;
                AwkTok::BangEq
            }
            ('!', Some('~')) => {
                i += 2;
                AwkTok::BangTilde
            }
            ('<', Some('=')) => {
                i += 2;
                AwkTok::Le
            }
            ('>', Some('=')) => {
                i += 2;
                AwkTok::Ge
            }
            ('&', Some('&')) => {
                i += 2;
                AwkTok::AndAnd
            }
            ('|', Some('|')) => {
                i += 2;
                AwkTok::OrOr
            }
            ('{', _) => {
                i += 1;
                AwkTok::LBrace
            }
            ('}', _) => {
                i += 1;
                AwkTok::RBrace
            }
            ('(', _) => {
                i += 1;
                AwkTok::LParen
            }
            (')', _) => {
                i += 1;
                AwkTok::RParen
            }
            ('[', _) => {
                i += 1;
                AwkTok::LBracket
            }
            (']', _) => {
                i += 1;
                AwkTok::RBracket
            }
            (';', _) => {
                i += 1;
                AwkTok::Semi
            }
            (',', _) => {
                i += 1;
                AwkTok::Comma
            }
            ('$', _) => {
                i += 1;
                AwkTok::Dollar
            }
            ('+', _) => {
                i += 1;
                AwkTok::Plus
            }
            ('-', _) => {
                i += 1;
                AwkTok::Minus
            }
            ('*', _) => {
                i += 1;
                AwkTok::Star
            }
            ('/', _) => {
                i += 1;
                AwkTok::Slash
            }
            ('%', _) => {
                i += 1;
                AwkTok::Percent
            }
            ('^', _) => {
                i += 1;
                AwkTok::Caret
            }
            ('=', _) => {
                i += 1;
                AwkTok::Eq
            }
            ('<', _) => {
                i += 1;
                AwkTok::Lt
            }
            ('>', _) => {
                i += 1;
                AwkTok::Gt
            }
            ('~', _) => {
                i += 1;
                AwkTok::Tilde
            }
            ('!', _) => {
                i += 1;
                AwkTok::Bang
            }
            ('?', _) => {
                i += 1;
                AwkTok::Question
            }
            (':', _) => {
                i += 1;
                AwkTok::Colon
            }
            (other, _) => return Err(format!("awk: unexpected character '{}'", other)),
        };
        toks.push(tok);
    }
    Ok(toks)
}

#[derive(Clone)]
enum AwkBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Match,
    NotMatch,
    And,
    Or,
}

#[derive(Clone)]
enum AwkAssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
}

#[derive(Clone)]
enum AwkLValue {
    Var(String),
    Array(String, alloc::boxed::Box<AwkExpr>),
    Field(alloc::boxed::Box<AwkExpr>),
}

#[derive(Clone)]
enum AwkExpr {
    Num(i128),
    Str(String),
    Regex(String),
    Var(String),
    Array(String, alloc::boxed::Box<AwkExpr>),
    Field(alloc::boxed::Box<AwkExpr>),
    UnaryNeg(alloc::boxed::Box<AwkExpr>),
    UnaryNot(alloc::boxed::Box<AwkExpr>),
    IncDec {
        target: AwkLValue,
        delta: i128,
        post: bool,
    },
    Assign {
        target: AwkLValue,
        op: AwkAssignOp,
        val: alloc::boxed::Box<AwkExpr>,
    },
    Bin {
        op: AwkBinOp,
        lhs: alloc::boxed::Box<AwkExpr>,
        rhs: alloc::boxed::Box<AwkExpr>,
    },
    Ternary {
        cond: alloc::boxed::Box<AwkExpr>,
        then_e: alloc::boxed::Box<AwkExpr>,
        else_e: alloc::boxed::Box<AwkExpr>,
    },
    Call {
        name: String,
        args: Vec<AwkExpr>,
    },
}

#[derive(Clone)]
enum AwkStmt {
    Block(Vec<AwkStmt>),
    Expr(AwkExpr),
    Print(Vec<AwkExpr>),
    Printf(Vec<AwkExpr>),
    If {
        cond: AwkExpr,
        then_s: alloc::boxed::Box<AwkStmt>,
        else_s: Option<alloc::boxed::Box<AwkStmt>>,
    },
    While {
        cond: AwkExpr,
        body: alloc::boxed::Box<AwkStmt>,
    },
    For {
        init: Option<alloc::boxed::Box<AwkStmt>>,
        cond: Option<AwkExpr>,
        step: Option<alloc::boxed::Box<AwkStmt>>,
        body: alloc::boxed::Box<AwkStmt>,
    },
    Next,
    Break,
    Continue,
    Exit(Option<AwkExpr>),
}

enum AwkPattern {
    Begin,
    End,
    Always,
    Expr(AwkExpr),
}

struct AwkRule {
    pat: AwkPattern,
    body: Vec<AwkStmt>,
}

struct AwkParser {
    toks: Vec<AwkTok>,
    pos: usize,
}

impl AwkParser {
    fn peek(&self) -> Option<&AwkTok> {
        self.toks.get(self.pos)
    }

    fn skip_nl(&mut self) {
        while matches!(self.peek(), Some(AwkTok::Newline)) {
            self.pos += 1;
        }
    }

    fn skip_seps(&mut self) {
        while matches!(self.peek(), Some(AwkTok::Newline | AwkTok::Semi)) {
            self.pos += 1;
        }
    }

    fn parse_program(&mut self) -> Result<Vec<AwkRule>, String> {
        let mut rules = Vec::new();
        self.skip_seps();
        while self.pos < self.toks.len() {
            let pat = match self.peek() {
                Some(AwkTok::Ident(s)) if s == "BEGIN" => {
                    self.pos += 1;
                    AwkPattern::Begin
                }
                Some(AwkTok::Ident(s)) if s == "END" => {
                    self.pos += 1;
                    AwkPattern::End
                }
                Some(AwkTok::LBrace) => AwkPattern::Always,
                _ => {
                    let e = self.parse_expr()?;
                    AwkPattern::Expr(e)
                }
            };
            self.skip_nl();
            let body = if matches!(self.peek(), Some(AwkTok::LBrace)) {
                self.parse_block_stmts()?
            } else {
                vec![AwkStmt::Print(vec![AwkExpr::Field(alloc::boxed::Box::new(
                    AwkExpr::Num(0),
                ))])]
            };
            rules.push(AwkRule { pat, body });
            self.skip_seps();
        }
        Ok(rules)
    }

    fn parse_block_stmts(&mut self) -> Result<Vec<AwkStmt>, String> {
        if !matches!(self.peek(), Some(AwkTok::LBrace)) {
            return Err(String::from("awk: expected '{'"));
        }
        self.pos += 1;
        let mut stmts = Vec::new();
        self.skip_seps();
        while self.pos < self.toks.len() && !matches!(self.peek(), Some(AwkTok::RBrace)) {
            stmts.push(self.parse_stmt()?);
            self.skip_seps();
        }
        if !matches!(self.peek(), Some(AwkTok::RBrace)) {
            return Err(String::from("awk: expected '}'"));
        }
        self.pos += 1;
        Ok(stmts)
    }

    fn parse_stmt(&mut self) -> Result<AwkStmt, String> {
        self.skip_nl();
        match self.peek() {
            Some(AwkTok::LBrace) => Ok(AwkStmt::Block(self.parse_block_stmts()?)),
            Some(AwkTok::Ident(s)) if s == "print" => {
                self.pos += 1;
                let mut args = Vec::new();
                if !matches!(
                    self.peek(),
                    None | Some(AwkTok::Semi | AwkTok::Newline | AwkTok::RBrace)
                ) {
                    args.push(self.parse_expr()?);
                    while matches!(self.peek(), Some(AwkTok::Comma)) {
                        self.pos += 1;
                        self.skip_nl();
                        args.push(self.parse_expr()?);
                    }
                }
                Ok(AwkStmt::Print(args))
            }
            Some(AwkTok::Ident(s)) if s == "printf" => {
                self.pos += 1;
                let mut args = Vec::new();
                if matches!(self.peek(), Some(AwkTok::LParen)) {
                    self.pos += 1;
                    if !matches!(self.peek(), Some(AwkTok::RParen)) {
                        args.push(self.parse_expr()?);
                        while matches!(self.peek(), Some(AwkTok::Comma)) {
                            self.pos += 1;
                            self.skip_nl();
                            args.push(self.parse_expr()?);
                        }
                    }
                    if matches!(self.peek(), Some(AwkTok::RParen)) {
                        self.pos += 1;
                    }
                } else if !matches!(
                    self.peek(),
                    None | Some(AwkTok::Semi | AwkTok::Newline | AwkTok::RBrace)
                ) {
                    args.push(self.parse_expr()?);
                    while matches!(self.peek(), Some(AwkTok::Comma)) {
                        self.pos += 1;
                        self.skip_nl();
                        args.push(self.parse_expr()?);
                    }
                }
                Ok(AwkStmt::Printf(args))
            }
            Some(AwkTok::Ident(s)) if s == "if" => {
                self.pos += 1;
                if !matches!(self.peek(), Some(AwkTok::LParen)) {
                    return Err(String::from("awk: expected '(' after if"));
                }
                self.pos += 1;
                let cond = self.parse_expr()?;
                if !matches!(self.peek(), Some(AwkTok::RParen)) {
                    return Err(String::from("awk: expected ')' after if condition"));
                }
                self.pos += 1;
                self.skip_nl();
                let then_s = alloc::boxed::Box::new(self.parse_stmt()?);
                self.skip_seps();
                let else_s = if matches!(self.peek(), Some(AwkTok::Ident(e)) if e == "else") {
                    self.pos += 1;
                    self.skip_nl();
                    Some(alloc::boxed::Box::new(self.parse_stmt()?))
                } else {
                    None
                };
                Ok(AwkStmt::If {
                    cond,
                    then_s,
                    else_s,
                })
            }
            Some(AwkTok::Ident(s)) if s == "while" => {
                self.pos += 1;
                if !matches!(self.peek(), Some(AwkTok::LParen)) {
                    return Err(String::from("awk: expected '(' after while"));
                }
                self.pos += 1;
                let cond = self.parse_expr()?;
                if !matches!(self.peek(), Some(AwkTok::RParen)) {
                    return Err(String::from("awk: expected ')' after while condition"));
                }
                self.pos += 1;
                self.skip_nl();
                let body = alloc::boxed::Box::new(self.parse_stmt()?);
                Ok(AwkStmt::While { cond, body })
            }
            Some(AwkTok::Ident(s)) if s == "for" => {
                self.pos += 1;
                if !matches!(self.peek(), Some(AwkTok::LParen)) {
                    return Err(String::from("awk: expected '(' after for"));
                }
                self.pos += 1;
                let init = if matches!(self.peek(), Some(AwkTok::Semi)) {
                    None
                } else {
                    Some(alloc::boxed::Box::new(AwkStmt::Expr(self.parse_expr()?)))
                };
                if !matches!(self.peek(), Some(AwkTok::Semi)) {
                    return Err(String::from("awk: expected ';' in for loop"));
                }
                self.pos += 1;
                let cond = if matches!(self.peek(), Some(AwkTok::Semi)) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                if !matches!(self.peek(), Some(AwkTok::Semi)) {
                    return Err(String::from("awk: expected second ';' in for loop"));
                }
                self.pos += 1;
                let step = if matches!(self.peek(), Some(AwkTok::RParen)) {
                    None
                } else {
                    Some(alloc::boxed::Box::new(AwkStmt::Expr(self.parse_expr()?)))
                };
                if !matches!(self.peek(), Some(AwkTok::RParen)) {
                    return Err(String::from("awk: expected ')' in for loop"));
                }
                self.pos += 1;
                self.skip_nl();
                let body = alloc::boxed::Box::new(self.parse_stmt()?);
                Ok(AwkStmt::For {
                    init,
                    cond,
                    step,
                    body,
                })
            }
            Some(AwkTok::Ident(s)) if s == "next" => {
                self.pos += 1;
                Ok(AwkStmt::Next)
            }
            Some(AwkTok::Ident(s)) if s == "break" => {
                self.pos += 1;
                Ok(AwkStmt::Break)
            }
            Some(AwkTok::Ident(s)) if s == "continue" => {
                self.pos += 1;
                Ok(AwkStmt::Continue)
            }
            Some(AwkTok::Ident(s)) if s == "exit" => {
                self.pos += 1;
                let code = if !matches!(
                    self.peek(),
                    None | Some(AwkTok::Semi | AwkTok::Newline | AwkTok::RBrace)
                ) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                Ok(AwkStmt::Exit(code))
            }
            _ => Ok(AwkStmt::Expr(self.parse_expr()?)),
        }
    }

    fn expr_to_lvalue(e: AwkExpr) -> Option<AwkLValue> {
        match e {
            AwkExpr::Var(n) => Some(AwkLValue::Var(n)),
            AwkExpr::Array(n, k) => Some(AwkLValue::Array(n, k)),
            AwkExpr::Field(idx) => Some(AwkLValue::Field(idx)),
            _ => None,
        }
    }

    fn parse_expr(&mut self) -> Result<AwkExpr, String> {
        let lhs = self.parse_ternary()?;
        let assign_op = match self.peek() {
            Some(AwkTok::Eq) => Some(AwkAssignOp::Set),
            Some(AwkTok::PlusEq) => Some(AwkAssignOp::Add),
            Some(AwkTok::MinusEq) => Some(AwkAssignOp::Sub),
            Some(AwkTok::StarEq) => Some(AwkAssignOp::Mul),
            Some(AwkTok::SlashEq) => Some(AwkAssignOp::Div),
            Some(AwkTok::PercentEq) => Some(AwkAssignOp::Mod),
            _ => None,
        };
        if let Some(op) = assign_op {
            let target = Self::expr_to_lvalue(lhs)
                .ok_or_else(|| String::from("awk: invalid assignment target"))?;
            self.pos += 1;
            let val = self.parse_expr()?;
            return Ok(AwkExpr::Assign {
                target,
                op,
                val: alloc::boxed::Box::new(val),
            });
        }
        Ok(lhs)
    }

    fn parse_ternary(&mut self) -> Result<AwkExpr, String> {
        let cond = self.parse_or()?;
        if matches!(self.peek(), Some(AwkTok::Question)) {
            self.pos += 1;
            let then_e = self.parse_expr()?;
            if !matches!(self.peek(), Some(AwkTok::Colon)) {
                return Err(String::from("awk: expected ':' in ternary"));
            }
            self.pos += 1;
            let else_e = self.parse_expr()?;
            return Ok(AwkExpr::Ternary {
                cond: alloc::boxed::Box::new(cond),
                then_e: alloc::boxed::Box::new(then_e),
                else_e: alloc::boxed::Box::new(else_e),
            });
        }
        Ok(cond)
    }

    fn parse_or(&mut self) -> Result<AwkExpr, String> {
        let mut lhs = self.parse_and()?;
        while matches!(self.peek(), Some(AwkTok::OrOr)) {
            self.pos += 1;
            let rhs = self.parse_and()?;
            lhs = AwkExpr::Bin {
                op: AwkBinOp::Or,
                lhs: alloc::boxed::Box::new(lhs),
                rhs: alloc::boxed::Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<AwkExpr, String> {
        let mut lhs = self.parse_match()?;
        while matches!(self.peek(), Some(AwkTok::AndAnd)) {
            self.pos += 1;
            let rhs = self.parse_match()?;
            lhs = AwkExpr::Bin {
                op: AwkBinOp::And,
                lhs: alloc::boxed::Box::new(lhs),
                rhs: alloc::boxed::Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_match(&mut self) -> Result<AwkExpr, String> {
        let mut lhs = self.parse_rel()?;
        while matches!(self.peek(), Some(AwkTok::Tilde | AwkTok::BangTilde)) {
            let op = if matches!(self.peek(), Some(AwkTok::Tilde)) {
                AwkBinOp::Match
            } else {
                AwkBinOp::NotMatch
            };
            self.pos += 1;
            let rhs = self.parse_rel()?;
            lhs = AwkExpr::Bin {
                op,
                lhs: alloc::boxed::Box::new(lhs),
                rhs: alloc::boxed::Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_rel(&mut self) -> Result<AwkExpr, String> {
        let mut lhs = self.parse_concat()?;
        loop {
            let op = match self.peek() {
                Some(AwkTok::EqEq) => AwkBinOp::Eq,
                Some(AwkTok::BangEq) => AwkBinOp::Ne,
                Some(AwkTok::Lt) => AwkBinOp::Lt,
                Some(AwkTok::Le) => AwkBinOp::Le,
                Some(AwkTok::Gt) => AwkBinOp::Gt,
                Some(AwkTok::Ge) => AwkBinOp::Ge,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_concat()?;
            lhs = AwkExpr::Bin {
                op,
                lhs: alloc::boxed::Box::new(lhs),
                rhs: alloc::boxed::Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn starts_concat_rhs(&self) -> bool {
        match self.peek() {
            Some(AwkTok::Number(_) | AwkTok::Str(_) | AwkTok::Dollar | AwkTok::LParen | AwkTok::Bang) => true,
            Some(AwkTok::Ident(s)) => !matches!(
                s.as_str(),
                "print" | "printf" | "if" | "else" | "while" | "for" | "next" | "break" | "continue" | "exit"
            ),
            _ => false,
        }
    }

    fn parse_concat(&mut self) -> Result<AwkExpr, String> {
        let mut lhs = self.parse_add()?;
        while self.starts_concat_rhs() {
            let rhs = self.parse_add()?;
            lhs = AwkExpr::Bin {
                op: AwkBinOp::Concat,
                lhs: alloc::boxed::Box::new(lhs),
                rhs: alloc::boxed::Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<AwkExpr, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            let op = match self.peek() {
                Some(AwkTok::Plus) => AwkBinOp::Add,
                Some(AwkTok::Minus) => AwkBinOp::Sub,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_mul()?;
            lhs = AwkExpr::Bin {
                op,
                lhs: alloc::boxed::Box::new(lhs),
                rhs: alloc::boxed::Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<AwkExpr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = match self.peek() {
                Some(AwkTok::Star) => AwkBinOp::Mul,
                Some(AwkTok::Slash) => AwkBinOp::Div,
                Some(AwkTok::Percent) => AwkBinOp::Mod,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.parse_unary()?;
            lhs = AwkExpr::Bin {
                op,
                lhs: alloc::boxed::Box::new(lhs),
                rhs: alloc::boxed::Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<AwkExpr, String> {
        match self.peek() {
            Some(AwkTok::Minus) => {
                self.pos += 1;
                Ok(AwkExpr::UnaryNeg(alloc::boxed::Box::new(self.parse_unary()?)))
            }
            Some(AwkTok::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(AwkTok::Bang) => {
                self.pos += 1;
                Ok(AwkExpr::UnaryNot(alloc::boxed::Box::new(self.parse_unary()?)))
            }
            Some(AwkTok::PlusPlus) => {
                self.pos += 1;
                let e = self.parse_power()?;
                let target = Self::expr_to_lvalue(e)
                    .ok_or_else(|| String::from("awk: invalid ++ target"))?;
                Ok(AwkExpr::IncDec {
                    target,
                    delta: 1,
                    post: false,
                })
            }
            Some(AwkTok::MinusMinus) => {
                self.pos += 1;
                let e = self.parse_power()?;
                let target = Self::expr_to_lvalue(e)
                    .ok_or_else(|| String::from("awk: invalid -- target"))?;
                Ok(AwkExpr::IncDec {
                    target,
                    delta: -1,
                    post: false,
                })
            }
            _ => self.parse_power(),
        }
    }

    fn parse_power(&mut self) -> Result<AwkExpr, String> {
        let lhs = self.parse_postfix()?;
        if matches!(self.peek(), Some(AwkTok::Caret)) {
            self.pos += 1;
            let rhs = self.parse_unary()?;
            return Ok(AwkExpr::Bin {
                op: AwkBinOp::Pow,
                lhs: alloc::boxed::Box::new(lhs),
                rhs: alloc::boxed::Box::new(rhs),
            });
        }
        Ok(lhs)
    }

    fn parse_postfix(&mut self) -> Result<AwkExpr, String> {
        let e = self.parse_primary()?;
        match self.peek() {
            Some(AwkTok::PlusPlus) => {
                self.pos += 1;
                let target = Self::expr_to_lvalue(e)
                    .ok_or_else(|| String::from("awk: invalid postfix ++ target"))?;
                Ok(AwkExpr::IncDec {
                    target,
                    delta: 1,
                    post: true,
                })
            }
            Some(AwkTok::MinusMinus) => {
                self.pos += 1;
                let target = Self::expr_to_lvalue(e)
                    .ok_or_else(|| String::from("awk: invalid postfix -- target"))?;
                Ok(AwkExpr::IncDec {
                    target,
                    delta: -1,
                    post: true,
                })
            }
            _ => Ok(e),
        }
    }

    fn parse_primary(&mut self) -> Result<AwkExpr, String> {
        match self.peek().cloned() {
            Some(AwkTok::Number(n)) => {
                self.pos += 1;
                Ok(AwkExpr::Num(n))
            }
            Some(AwkTok::Str(s)) => {
                self.pos += 1;
                Ok(AwkExpr::Str(s))
            }
            Some(AwkTok::Regex(p)) => {
                self.pos += 1;
                Ok(AwkExpr::Regex(p))
            }
            Some(AwkTok::Dollar) => {
                self.pos += 1;
                let idx = self.parse_primary()?;
                Ok(AwkExpr::Field(alloc::boxed::Box::new(idx)))
            }
            Some(AwkTok::LParen) => {
                self.pos += 1;
                let inner = self.parse_expr()?;
                if !matches!(self.peek(), Some(AwkTok::RParen)) {
                    return Err(String::from("awk: expected ')'"));
                }
                self.pos += 1;
                Ok(inner)
            }
            Some(AwkTok::Ident(name)) => {
                self.pos += 1;
                if matches!(self.peek(), Some(AwkTok::LParen)) {
                    self.pos += 1;
                    let mut args = Vec::new();
                    if !matches!(self.peek(), Some(AwkTok::RParen)) {
                        args.push(self.parse_expr()?);
                        while matches!(self.peek(), Some(AwkTok::Comma)) {
                            self.pos += 1;
                            self.skip_nl();
                            args.push(self.parse_expr()?);
                        }
                    }
                    if !matches!(self.peek(), Some(AwkTok::RParen)) {
                        return Err(String::from("awk: expected ')' in function call"));
                    }
                    self.pos += 1;
                    Ok(AwkExpr::Call { name, args })
                } else if matches!(self.peek(), Some(AwkTok::LBracket)) {
                    self.pos += 1;
                    let mut key = self.parse_expr()?;
                    while matches!(self.peek(), Some(AwkTok::Comma)) {
                        self.pos += 1;
                        let part = self.parse_expr()?;
                        key = AwkExpr::Bin {
                            op: AwkBinOp::Concat,
                            lhs: alloc::boxed::Box::new(AwkExpr::Bin {
                                op: AwkBinOp::Concat,
                                lhs: alloc::boxed::Box::new(key),
                                rhs: alloc::boxed::Box::new(AwkExpr::Str(String::from("\x1c"))),
                            }),
                            rhs: alloc::boxed::Box::new(part),
                        };
                    }
                    if !matches!(self.peek(), Some(AwkTok::RBracket)) {
                        return Err(String::from("awk: expected ']'"));
                    }
                    self.pos += 1;
                    Ok(AwkExpr::Array(name, alloc::boxed::Box::new(key)))
                } else if name == "length" {
                    Ok(AwkExpr::Call {
                        name,
                        args: Vec::new(),
                    })
                } else {
                    Ok(AwkExpr::Var(name))
                }
            }
            other => Err(format!("awk: unexpected token {:?}", other)),
        }
    }
}

#[derive(Clone)]
enum AwkVal {
    Num(i128),
    Str(String),
}

impl AwkVal {
    fn as_num(&self) -> i128 {
        match self {
            Self::Num(n) => *n,
            Self::Str(s) => parse_leading_i128(s),
        }
    }

    fn as_str(&self) -> String {
        match self {
            Self::Num(n) => format!("{}", n),
            Self::Str(s) => s.clone(),
        }
    }

    fn is_truthy(&self) -> bool {
        match self {
            Self::Num(n) => *n != 0,
            Self::Str(s) => !s.is_empty() && s != "0",
        }
    }

    fn is_numeric_str(&self) -> bool {
        match self {
            Self::Num(_) => true,
            Self::Str(s) => {
                let t = s.trim();
                !t.is_empty() && t.parse::<i128>().is_ok()
            }
        }
    }
}

fn parse_leading_i128(s: &str) -> i128 {
    let t = s.trim_start();
    let bytes = t.as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    let mut i = 0usize;
    let mut neg = false;
    if bytes[i] == b'-' {
        neg = true;
        i += 1;
    } else if bytes[i] == b'+' {
        i += 1;
    }
    let mut val = 0i128;
    let mut any = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        any = true;
        val = val.saturating_mul(10).saturating_add((bytes[i] - b'0') as i128);
        i += 1;
    }
    if !any {
        return 0;
    }
    if neg { -val } else { val }
}

enum AwkFlow {
    Normal,
    Next,
    Break,
    Continue,
    Exit(i32),
}

struct AwkRuntime {
    vars: BTreeMap<String, AwkVal>,
    arrays: BTreeMap<(String, String), AwkVal>,
    record: String,
    fields: Vec<String>,
    nr: i128,
    fnr: i128,
    filename: String,
    out_buf: String,
    steps: usize,
}

impl AwkRuntime {
    fn new(fs: &str) -> Self {
        let mut vars = BTreeMap::new();
        vars.insert(String::from("FS"), AwkVal::Str(String::from(fs)));
        vars.insert(String::from("OFS"), AwkVal::Str(String::from(" ")));
        vars.insert(String::from("ORS"), AwkVal::Str(String::from("\n")));
        Self {
            vars,
            arrays: BTreeMap::new(),
            record: String::new(),
            fields: Vec::new(),
            nr: 0,
            fnr: 0,
            filename: String::new(),
            out_buf: String::new(),
            steps: 0,
        }
    }

    fn set_record(&mut self, line: &str) {
        self.record = String::from(line);
        let fs = self
            .vars
            .get("FS")
            .map(|v| v.as_str())
            .unwrap_or_else(|| String::from(" "));
        self.fields = awk_split_fields(line, &fs);
    }

    fn get_var(&self, name: &str) -> AwkVal {
        match name {
            "NR" => AwkVal::Num(self.nr),
            "FNR" => AwkVal::Num(self.fnr),
            "NF" => AwkVal::Num(self.fields.len() as i128),
            "FILENAME" => AwkVal::Str(self.filename.clone()),
            _ => self.vars.get(name).cloned().unwrap_or(AwkVal::Str(String::new())),
        }
    }

    fn set_var(&mut self, name: &str, val: AwkVal) {
        match name {
            "NR" => self.nr = val.as_num(),
            "FNR" => self.fnr = val.as_num(),
            "NF" => {
                let n = val.as_num().max(0) as usize;
                self.fields.resize(n, String::new());
                self.rebuild_record();
            }
            _ => {
                self.vars.insert(String::from(name), val);
            }
        }
    }

    fn get_field(&self, idx: i128) -> AwkVal {
        if idx <= 0 {
            AwkVal::Str(self.record.clone())
        } else {
            self.fields
                .get((idx - 1) as usize)
                .map(|s| AwkVal::Str(s.clone()))
                .unwrap_or(AwkVal::Str(String::new()))
        }
    }

    fn set_field(&mut self, idx: i128, val: AwkVal) {
        if idx <= 0 {
            let s = val.as_str();
            self.set_record(&s);
        } else {
            let i = (idx - 1) as usize;
            if i >= self.fields.len() {
                self.fields.resize(i + 1, String::new());
            }
            self.fields[i] = val.as_str();
            self.rebuild_record();
        }
    }

    fn rebuild_record(&mut self) {
        let ofs = self
            .vars
            .get("OFS")
            .map(|v| v.as_str())
            .unwrap_or_else(|| String::from(" "));
        self.record = self.fields.join(&ofs);
    }

    fn get_lvalue(&mut self, lv: &AwkLValue) -> AwkVal {
        match lv {
            AwkLValue::Var(n) => self.get_var(n),
            AwkLValue::Array(n, k) => {
                let kv = self.eval_expr(k).as_str();
                self.arrays
                    .get(&(n.clone(), kv))
                    .cloned()
                    .unwrap_or(AwkVal::Num(0))
            }
            AwkLValue::Field(idx) => {
                let i = self.eval_expr(idx).as_num();
                self.get_field(i)
            }
        }
    }

    fn set_lvalue(&mut self, lv: &AwkLValue, val: AwkVal) {
        match lv {
            AwkLValue::Var(n) => self.set_var(n, val),
            AwkLValue::Array(n, k) => {
                let kv = self.eval_expr(k).as_str();
                self.arrays.insert((n.clone(), kv), val);
            }
            AwkLValue::Field(idx) => {
                let i = self.eval_expr(idx).as_num();
                self.set_field(i, val);
            }
        }
    }

    fn eval_stmts(&mut self, stmts: &[AwkStmt]) -> AwkFlow {
        for s in stmts {
            let f = self.eval_stmt(s);
            if !matches!(f, AwkFlow::Normal) {
                return f;
            }
        }
        AwkFlow::Normal
    }

    fn eval_stmt(&mut self, stmt: &AwkStmt) -> AwkFlow {
        self.steps += 1;
        if self.steps > MAX_AWK_STEPS {
            return AwkFlow::Exit(0);
        }
        match stmt {
            AwkStmt::Block(list) => self.eval_stmts(list),
            AwkStmt::Expr(e) => {
                let _ = self.eval_expr(e);
                AwkFlow::Normal
            }
            AwkStmt::Print(args) => {
                let ofs = self
                    .vars
                    .get("OFS")
                    .map(|v| v.as_str())
                    .unwrap_or_else(|| String::from(" "));
                let ors = self
                    .vars
                    .get("ORS")
                    .map(|v| v.as_str())
                    .unwrap_or_else(|| String::from("\n"));
                if args.is_empty() {
                    self.out_buf.push_str(&self.record);
                } else {
                    for (idx, a) in args.iter().enumerate() {
                        if idx > 0 {
                            self.out_buf.push_str(&ofs);
                        }
                        let v = self.eval_expr(a);
                        self.out_buf.push_str(&v.as_str());
                    }
                }
                self.out_buf.push_str(&ors);
                AwkFlow::Normal
            }
            AwkStmt::Printf(args) => {
                if !args.is_empty() {
                    let fmt = self.eval_expr(&args[0]).as_str();
                    let mut str_args = Vec::new();
                    for a in &args[1..] {
                        str_args.push(self.eval_expr(a).as_str());
                    }
                    let formatted = format_printf_once(&fmt, &str_args, &mut 0);
                    self.out_buf.push_str(&formatted);
                }
                AwkFlow::Normal
            }
            AwkStmt::If {
                cond,
                then_s,
                else_s,
            } => {
                if self.eval_expr(cond).is_truthy() {
                    self.eval_stmt(then_s)
                } else if let Some(es) = else_s {
                    self.eval_stmt(es)
                } else {
                    AwkFlow::Normal
                }
            }
            AwkStmt::While { cond, body } => {
                while self.steps <= MAX_AWK_STEPS && self.eval_expr(cond).is_truthy() {
                    match self.eval_stmt(body) {
                        AwkFlow::Normal | AwkFlow::Continue => {}
                        AwkFlow::Break => break,
                        other => return other,
                    }
                }
                AwkFlow::Normal
            }
            AwkStmt::For {
                init,
                cond,
                step,
                body,
            } => {
                if let Some(in_s) = init {
                    let f = self.eval_stmt(in_s);
                    if !matches!(f, AwkFlow::Normal) {
                        return f;
                    }
                }
                while self.steps <= MAX_AWK_STEPS {
                    if let Some(c) = cond {
                        if !self.eval_expr(c).is_truthy() {
                            break;
                        }
                    }
                    match self.eval_stmt(body) {
                        AwkFlow::Normal | AwkFlow::Continue => {}
                        AwkFlow::Break => break,
                        other => return other,
                    }
                    if let Some(st) = step {
                        let _ = self.eval_stmt(st);
                    }
                }
                AwkFlow::Normal
            }
            AwkStmt::Next => AwkFlow::Next,
            AwkStmt::Break => AwkFlow::Break,
            AwkStmt::Continue => AwkFlow::Continue,
            AwkStmt::Exit(opt) => {
                let code = opt.as_ref().map(|e| self.eval_expr(e).as_num() as i32).unwrap_or(0);
                AwkFlow::Exit(code)
            }
        }
    }

    fn eval_expr(&mut self, expr: &AwkExpr) -> AwkVal {
        self.steps += 1;
        if self.steps > MAX_AWK_STEPS {
            return AwkVal::Num(0);
        }
        match expr {
            AwkExpr::Num(n) => AwkVal::Num(*n),
            AwkExpr::Str(s) => AwkVal::Str(s.clone()),
            AwkExpr::Regex(pat) => {
                let hit = Regex::compile(pat, false)
                    .map(|r| r.is_match(&self.record))
                    .unwrap_or(false);
                AwkVal::Num(if hit { 1 } else { 0 })
            }
            AwkExpr::Var(n) => self.get_var(n),
            AwkExpr::Array(n, k) => {
                let kv = self.eval_expr(k).as_str();
                self.arrays
                    .get(&(n.clone(), kv))
                    .cloned()
                    .unwrap_or(AwkVal::Str(String::new()))
            }
            AwkExpr::Field(idx) => {
                let i = self.eval_expr(idx).as_num();
                self.get_field(i)
            }
            AwkExpr::UnaryNeg(e) => AwkVal::Num(self.eval_expr(e).as_num().saturating_neg()),
            AwkExpr::UnaryNot(e) => {
                AwkVal::Num(if self.eval_expr(e).is_truthy() { 0 } else { 1 })
            }
            AwkExpr::IncDec {
                target,
                delta,
                post,
            } => {
                let cur = self.get_lvalue(target).as_num();
                let next = cur.saturating_add(*delta);
                self.set_lvalue(target, AwkVal::Num(next));
                AwkVal::Num(if *post { cur } else { next })
            }
            AwkExpr::Assign { target, op, val } => {
                let rv = self.eval_expr(val);
                let new_v = match op {
                    AwkAssignOp::Set => rv,
                    AwkAssignOp::Add => {
                        AwkVal::Num(self.get_lvalue(target).as_num().saturating_add(rv.as_num()))
                    }
                    AwkAssignOp::Sub => {
                        AwkVal::Num(self.get_lvalue(target).as_num().saturating_sub(rv.as_num()))
                    }
                    AwkAssignOp::Mul => {
                        AwkVal::Num(self.get_lvalue(target).as_num().saturating_mul(rv.as_num()))
                    }
                    AwkAssignOp::Div => {
                        let d = rv.as_num();
                        if d == 0 {
                            AwkVal::Num(0)
                        } else {
                            AwkVal::Num(self.get_lvalue(target).as_num().wrapping_div(d))
                        }
                    }
                    AwkAssignOp::Mod => {
                        let d = rv.as_num();
                        if d == 0 {
                            AwkVal::Num(0)
                        } else {
                            AwkVal::Num(self.get_lvalue(target).as_num().wrapping_rem(d))
                        }
                    }
                };
                self.set_lvalue(target, new_v.clone());
                new_v
            }
            AwkExpr::Ternary {
                cond,
                then_e,
                else_e,
            } => {
                if self.eval_expr(cond).is_truthy() {
                    self.eval_expr(then_e)
                } else {
                    self.eval_expr(else_e)
                }
            }
            AwkExpr::Bin { op, lhs, rhs } => {
                match op {
                    AwkBinOp::And => {
                        let l = self.eval_expr(lhs).is_truthy();
                        let ok = l && self.eval_expr(rhs).is_truthy();
                        return AwkVal::Num(if ok { 1 } else { 0 });
                    }
                    AwkBinOp::Or => {
                        let l = self.eval_expr(lhs).is_truthy();
                        let ok = l || self.eval_expr(rhs).is_truthy();
                        return AwkVal::Num(if ok { 1 } else { 0 });
                    }
                    AwkBinOp::Match | AwkBinOp::NotMatch => {
                        let s = self.eval_expr(lhs).as_str();
                        let pat = match rhs.as_ref() {
                            AwkExpr::Regex(p) => p.clone(),
                            other => self.eval_expr(other).as_str(),
                        };
                        let hit = Regex::compile(&pat, false)
                            .map(|r| r.is_match(&s))
                            .unwrap_or(false);
                        let res = if matches!(op, AwkBinOp::Match) { hit } else { !hit };
                        return AwkVal::Num(if res { 1 } else { 0 });
                    }
                    _ => {}
                }
                let lv = self.eval_expr(lhs);
                let rv = self.eval_expr(rhs);
                match op {
                    AwkBinOp::Add => AwkVal::Num(lv.as_num().saturating_add(rv.as_num())),
                    AwkBinOp::Sub => AwkVal::Num(lv.as_num().saturating_sub(rv.as_num())),
                    AwkBinOp::Mul => AwkVal::Num(lv.as_num().saturating_mul(rv.as_num())),
                    AwkBinOp::Div => {
                        let d = rv.as_num();
                        AwkVal::Num(if d == 0 { 0 } else { lv.as_num().wrapping_div(d) })
                    }
                    AwkBinOp::Mod => {
                        let d = rv.as_num();
                        AwkVal::Num(if d == 0 { 0 } else { lv.as_num().wrapping_rem(d) })
                    }
                    AwkBinOp::Pow => {
                        let base = lv.as_num();
                        let exp = rv.as_num();
                        if exp < 0 {
                            AwkVal::Num(0)
                        } else {
                            let mut acc = 1i128;
                            let mut b = base;
                            let mut e = exp as u128;
                            while e > 0 {
                                if (e & 1) == 1 {
                                    acc = acc.saturating_mul(b);
                                }
                                e >>= 1;
                                if e > 0 {
                                    b = b.saturating_mul(b);
                                }
                            }
                            AwkVal::Num(acc)
                        }
                    }
                    AwkBinOp::Concat => AwkVal::Str(format!("{}{}", lv.as_str(), rv.as_str())),
                    AwkBinOp::Eq | AwkBinOp::Ne | AwkBinOp::Lt | AwkBinOp::Le | AwkBinOp::Gt | AwkBinOp::Ge => {
                        let ord = if lv.is_numeric_str() && rv.is_numeric_str() {
                            lv.as_num().cmp(&rv.as_num())
                        } else {
                            lv.as_str().cmp(&rv.as_str())
                        };
                        let ok = match op {
                            AwkBinOp::Eq => ord == core::cmp::Ordering::Equal,
                            AwkBinOp::Ne => ord != core::cmp::Ordering::Equal,
                            AwkBinOp::Lt => ord == core::cmp::Ordering::Less,
                            AwkBinOp::Le => ord != core::cmp::Ordering::Greater,
                            AwkBinOp::Gt => ord == core::cmp::Ordering::Greater,
                            AwkBinOp::Ge => ord != core::cmp::Ordering::Less,
                            _ => false,
                        };
                        AwkVal::Num(if ok { 1 } else { 0 })
                    }
                    _ => AwkVal::Num(0),
                }
            }
            AwkExpr::Call { name, args } => self.eval_builtin(name, args),
        }
    }

    fn eval_builtin(&mut self, name: &str, args: &[AwkExpr]) -> AwkVal {
        match name {
            "length" => {
                let s = if args.is_empty() {
                    self.record.clone()
                } else {
                    self.eval_expr(&args[0]).as_str()
                };
                AwkVal::Num(s.chars().count() as i128)
            }
            "toupper" => {
                let s = args.first().map(|a| self.eval_expr(a).as_str()).unwrap_or_default();
                AwkVal::Str(s.to_ascii_uppercase())
            }
            "tolower" => {
                let s = args.first().map(|a| self.eval_expr(a).as_str()).unwrap_or_default();
                AwkVal::Str(s.to_ascii_lowercase())
            }
            "substr" => {
                let s = args.first().map(|a| self.eval_expr(a).as_str()).unwrap_or_default();
                let start_1 = args.get(1).map(|a| self.eval_expr(a).as_num()).unwrap_or(1);
                let chars: Vec<char> = s.chars().collect();
                let start = if start_1 <= 1 { 0usize } else { (start_1 - 1) as usize };
                if start >= chars.len() {
                    return AwkVal::Str(String::new());
                }
                let take = if let Some(len_e) = args.get(2) {
                    self.eval_expr(len_e).as_num().max(0) as usize
                } else {
                    chars.len() - start
                };
                let end = (start + take).min(chars.len());
                AwkVal::Str(chars[start..end].iter().collect())
            }
            "index" => {
                let s = args.first().map(|a| self.eval_expr(a).as_str()).unwrap_or_default();
                let t = args.get(1).map(|a| self.eval_expr(a).as_str()).unwrap_or_default();
                if let Some(byte_pos) = s.find(&t) {
                    let char_pos = s[..byte_pos].chars().count() + 1;
                    AwkVal::Num(char_pos as i128)
                } else {
                    AwkVal::Num(0)
                }
            }
            "int" => {
                let n = args.first().map(|a| self.eval_expr(a).as_num()).unwrap_or(0);
                AwkVal::Num(n)
            }
            "split" => {
                let s = args.first().map(|a| self.eval_expr(a).as_str()).unwrap_or_default();
                let arr_name = match args.get(1) {
                    Some(AwkExpr::Var(n)) => n.clone(),
                    _ => return AwkVal::Num(0),
                };
                let sep = args
                    .get(2)
                    .map(|a| self.eval_expr(a).as_str())
                    .unwrap_or_else(|| self.get_var("FS").as_str());
                let parts = awk_split_fields(&s, &sep);
                let count = parts.len();
                for (i, p) in parts.into_iter().enumerate() {
                    self.arrays
                        .insert((arr_name.clone(), format!("{}", i + 1)), AwkVal::Str(p));
                }
                AwkVal::Num(count as i128)
            }
            "sub" | "gsub" => {
                let global = name == "gsub";
                let pat = match args.first() {
                    Some(AwkExpr::Regex(p)) => p.clone(),
                    Some(e) => self.eval_expr(e).as_str(),
                    None => return AwkVal::Num(0),
                };
                let rep = args.get(1).map(|e| self.eval_expr(e).as_str()).unwrap_or_default();
                let Ok(re) = Regex::compile(&pat, false) else {
                    return AwkVal::Num(0);
                };
                let target_lv = args.get(2).and_then(|e| AwkParser::expr_to_lvalue(e.clone()));
                let src = match &target_lv {
                    Some(lv) => self.get_lvalue(lv).as_str(),
                    None => self.record.clone(),
                };
                let (replaced, changed) = sed_apply_sub(&src, &re, &rep, global, 0);
                let cnt = if !changed {
                    0
                } else if global {
                    re.find_all(&src).len() as i128
                } else {
                    1
                };
                if let Some(lv) = target_lv {
                    self.set_lvalue(&lv, AwkVal::Str(replaced));
                } else {
                    self.set_record(&replaced);
                }
                AwkVal::Num(cnt)
            }
            _ => AwkVal::Num(0),
        }
    }
}

fn awk_split_fields(line: &str, fs: &str) -> Vec<String> {
    if fs == " " {
        line.split_whitespace().map(String::from).collect()
    } else if fs.is_empty() {
        line.chars().map(|c| c.to_string()).collect()
    } else if fs.len() == 1 {
        let sep = fs.chars().next().unwrap_or(' ');
        if line.is_empty() {
            Vec::new()
        } else {
            line.split(sep).map(String::from).collect()
        }
    } else if let Ok(re) = Regex::compile(fs, false) {
        let chars: Vec<char> = line.chars().collect();
        let matches = re.find_all(line);
        if matches.is_empty() {
            return if line.is_empty() {
                Vec::new()
            } else {
                vec![String::from(line)]
            };
        }
        let mut out = Vec::new();
        let mut last = 0usize;
        for m in matches {
            if m.start_char < last {
                continue;
            }
            out.push(char_slice_to_string(&chars, last, m.start_char));
            last = m.end_char;
        }
        out.push(char_slice_to_string(&chars, last, chars.len()));
        out
    } else {
        line.split(fs).map(String::from).collect()
    }
}

fn cmd_awk(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut fs = String::from(" ");
    let mut init_vars: Vec<(String, String)> = Vec::new();
    let mut program: Option<String> = None;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    let mut end_opts = false;

    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && program.is_none() && a.starts_with('-') && a.len() > 1 {
            if a == "-F" {
                if i + 1 >= args.len() {
                    return CompatResult::err("awk: option -F requires an argument");
                }
                fs = unescape_c_string(&args[i + 1], false).0;
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-F") {
                fs = unescape_c_string(rest, false).0;
                i += 1;
                continue;
            }
            if a == "-v" {
                if i + 1 >= args.len() {
                    return CompatResult::err("awk: option -v requires an argument");
                }
                if let Some((k, v)) = args[i + 1].split_once('=') {
                    init_vars.push((String::from(k), String::from(v)));
                }
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-v") {
                if let Some((k, v)) = rest.split_once('=') {
                    init_vars.push((String::from(k), String::from(v)));
                }
                i += 1;
                continue;
            }
        }
        if program.is_none() {
            program = Some(args[i].clone());
        } else {
            files.push(args[i].clone());
        }
        i += 1;
    }

    let Some(prog_src) = program else {
        return CompatResult::err("usage: awk [-F sep] [-v var=val] 'program' [file ...]");
    };
    let toks = match lex_awk(&prog_src) {
        Ok(t) => t,
        Err(e) => return CompatResult::err(e),
    };
    let mut parser = AwkParser { toks, pos: 0 };
    let rules = match parser.parse_program() {
        Ok(r) => r,
        Err(e) => return CompatResult::err(e),
    };

    let mut rt = AwkRuntime::new(&fs);
    for (k, v) in init_vars {
        let val = if let Ok(n) = v.parse::<i128>() {
            AwkVal::Num(n)
        } else {
            AwkVal::Str(v)
        };
        rt.set_var(&k, val);
    }

    let mut exit_code = 0i32;
    let mut exited = false;
    for r in &rules {
        if matches!(r.pat, AwkPattern::Begin) {
            if let AwkFlow::Exit(c) = rt.eval_stmts(&r.body) {
                exit_code = c;
                exited = true;
                break;
            }
        }
    }

    let has_non_begin = rules
        .iter()
        .any(|r| !matches!(r.pat, AwkPattern::Begin));

    if !exited && has_non_begin {
        let sources: Vec<(String, String)> = if files.is_empty() {
            match stdin {
                Some(s) => vec![(String::from("-"), String::from(s))],
                None => Vec::new(),
            }
        } else {
            let mut list = Vec::new();
            for f in &files {
                match ctx.load_text_or_stdin(Some(f.as_str()), stdin) {
                    Ok(txt) => list.push((f.clone(), txt)),
                    Err(e) => return CompatResult::err(format!("awk: {}: {}", f, e)),
                }
            }
            list
        };

        'outer: for (fname, content) in sources {
            rt.filename = fname;
            rt.fnr = 0;
            for line in split_lines_logical(&content) {
                rt.nr += 1;
                rt.fnr += 1;
                rt.set_record(line);
                for r in &rules {
                    let run = match &r.pat {
                        AwkPattern::Begin | AwkPattern::End => false,
                        AwkPattern::Always => true,
                        AwkPattern::Expr(e) => rt.eval_expr(e).is_truthy(),
                    };
                    if !run {
                        continue;
                    }
                    match rt.eval_stmts(&r.body) {
                        AwkFlow::Normal => {}
                        AwkFlow::Next => break,
                        AwkFlow::Exit(c) => {
                            exit_code = c;
                            break 'outer;
                        }
                        AwkFlow::Break | AwkFlow::Continue => {}
                    }
                }
            }
        }
    }

    for r in &rules {
        if matches!(r.pat, AwkPattern::End) {
            if let AwkFlow::Exit(c) = rt.eval_stmts(&r.body) {
                exit_code = c;
                break;
            }
        }
    }

    CompatResult {
        lines: text_to_out(&rt.out_buf, color::TEXT_PRIMARY),
        exit_code,
        action: crate::shell::ShellAction::None,
    }
}

// ----------------------------------------------------------------------------
// grep / egrep / fgrep
// ----------------------------------------------------------------------------

fn grep_line_matches(
    line: &str,
    patterns: &[String],
    compiled: &[Regex],
    fixed: bool,
    icase: bool,
    word: bool,
    whole_line: bool,
) -> Vec<(usize, usize)> {
    let chars: Vec<char> = line.chars().collect();
    let mut hits: Vec<(usize, usize)> = Vec::new();
    if fixed {
        let hay = if icase {
            line.to_ascii_lowercase()
        } else {
            String::from(line)
        };
        let hay_chars: Vec<char> = hay.chars().collect();
        for p in patterns {
            let needle = if icase {
                p.to_ascii_lowercase()
            } else {
                p.clone()
            };
            let nchars: Vec<char> = needle.chars().collect();
            if whole_line {
                if hay_chars == nchars {
                    hits.push((0, chars.len()));
                }
                continue;
            }
            if nchars.is_empty() {
                hits.push((0, 0));
                continue;
            }
            let mut pos = 0usize;
            while pos + nchars.len() <= hay_chars.len() {
                if hay_chars[pos..pos + nchars.len()] == nchars[..] {
                    let ok_word = if word {
                        let left_ok = pos == 0 || !is_word_char(chars[pos - 1]);
                        let right_ok = pos + nchars.len() == chars.len()
                            || !is_word_char(chars[pos + nchars.len()]);
                        left_ok && right_ok
                    } else {
                        true
                    };
                    if ok_word {
                        hits.push((pos, pos + nchars.len()));
                        pos += nchars.len();
                        continue;
                    }
                }
                pos += 1;
            }
        }
    } else {
        for re in compiled {
            for m in re.find_all(line) {
                if whole_line && (m.start_char != 0 || m.end_char != chars.len()) {
                    continue;
                }
                if word {
                    let left_ok = m.start_char == 0 || !is_word_char(chars[m.start_char - 1]);
                    let right_ok =
                        m.end_char == chars.len() || !is_word_char(chars[m.end_char]);
                    if !left_ok || !right_ok {
                        continue;
                    }
                }
                hits.push((m.start_char, m.end_char));
            }
        }
    }
    hits.sort_by_key(|&(s, e)| (s, e));
    hits.dedup();
    hits
}

fn collect_recursive_files(root: &str, ctx: &ShellContext<'_>) -> Vec<String> {
    let abs = ctx.resolve_path(root);
    let prefix = if abs == "/" {
        String::from("/")
    } else {
        format!("{}/", abs.trim_end_matches('/'))
    };
    let all = ctx.list_all_paths();
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for d in fs::list_dirs() {
        let p = if d.starts_with('/') { d } else { format!("/{}", d) };
        dirs.insert(p);
    }
    for vd in ["/proc", "/sys", "/dev", "/disk", "/usb", "/ext4"] {
        dirs.insert(String::from(vd));
    }
    let mut out = Vec::new();
    for p in all {
        if (p == abs || p.starts_with(&prefix)) && !dirs.contains(&p) {
            if ctx.read_file_bytes(&p).is_some() {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn cmd_grep(
    args: &[String],
    stdin: Option<&str>,
    ctx: &ShellContext<'_>,
    default_ere: bool,
    default_fixed: bool,
) -> CompatResult {
    let mut icase = false;
    let mut invert = false;
    let mut line_num = false;
    let mut count_only = false;
    let mut list_match = false;
    let mut list_nomatch = false;
    let mut recursive = false;
    let mut _ere = default_ere;
    let mut fixed = default_fixed;
    let mut only_matching = false;
    let mut word = false;
    let mut whole_line = false;
    let mut quiet = false;
    let mut force_header = false;
    let mut no_header = false;
    let mut after_ctx = 0usize;
    let mut before_ctx = 0usize;
    let mut max_count: Option<usize> = None;
    let mut patterns: Vec<String> = Vec::new();
    let mut targets: Vec<String> = Vec::new();

    let mut i = 0usize;
    let mut end_opts = false;
    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            let bytes = a.as_bytes();
            let mut j = 1usize;
            while j < bytes.len() {
                match bytes[j] {
                    b'i' => icase = true,
                    b'v' => invert = true,
                    b'n' => line_num = true,
                    b'c' => count_only = true,
                    b'l' => list_match = true,
                    b'L' => list_nomatch = true,
                    b'r' | b'R' => recursive = true,
                    b'E' => {
                        _ere = true;
                        fixed = false;
                    }
                    b'F' => fixed = true,
                    b'o' => only_matching = true,
                    b'w' => word = true,
                    b'x' => whole_line = true,
                    b'q' => quiet = true,
                    b'H' => {
                        force_header = true;
                        no_header = false;
                    }
                    b'h' => {
                        no_header = true;
                        force_header = false;
                    }
                    b'e' => {
                        if j + 1 < bytes.len() {
                            patterns.push(String::from(&a[j + 1..]));
                        } else if i + 1 < args.len() {
                            i += 1;
                            patterns.push(args[i].clone());
                        } else {
                            return CompatResult::err_code("grep: option -e requires pattern", 2);
                        }
                        break;
                    }
                    b'A' | b'B' | b'C' | b'm' => {
                        let flag = bytes[j];
                        let val_str = if j + 1 < bytes.len() {
                            String::from(&a[j + 1..])
                        } else if i + 1 < args.len() {
                            i += 1;
                            args[i].clone()
                        } else {
                            return CompatResult::err_code("grep: missing numeric argument", 2);
                        };
                        let Some(n) = parse_usize_str(&val_str) else {
                            return CompatResult::err_code(
                                format!("grep: invalid count '{}'", val_str),
                                2,
                            );
                        };
                        match flag {
                            b'A' => after_ctx = n,
                            b'B' => before_ctx = n,
                            b'C' => {
                                after_ctx = n;
                                before_ctx = n;
                            }
                            b'm' => max_count = Some(n),
                            _ => {}
                        }
                        break;
                    }
                    _ => {}
                }
                j += 1;
            }
            i += 1;
            continue;
        }
        if patterns.is_empty() {
            patterns.push(args[i].clone());
        } else {
            targets.push(args[i].clone());
        }
        i += 1;
    }

    if patterns.is_empty() {
        return CompatResult::err_code("usage: grep [options] PATTERN [FILE...]", 2);
    }

    let mut compiled = Vec::new();
    if !fixed {
        for p in &patterns {
            match Regex::compile(p, icase) {
                Ok(re) => compiled.push(re),
                Err(e) => return CompatResult::err_code(format!("grep: invalid regex: {}", e), 2),
            }
        }
    }

    let mut expanded_files: Vec<String> = Vec::new();
    if recursive {
        if targets.is_empty() {
            expanded_files.extend(collect_recursive_files(".", ctx));
        } else {
            for t in &targets {
                let rec = collect_recursive_files(t, ctx);
                if rec.is_empty() {
                    expanded_files.push(t.clone());
                } else {
                    expanded_files.extend(rec);
                }
            }
        }
    } else {
        expanded_files = targets;
    }

    let show_file = if no_header {
        false
    } else if force_header || recursive || expanded_files.len() > 1 {
        true
    } else {
        false
    };

    let sources: Vec<(String, String)> = if expanded_files.is_empty() {
        match stdin {
            Some(s) => vec![(String::from("(standard input)"), String::from(s))],
            None => Vec::new(),
        }
    } else {
        let mut s = Vec::new();
        for f in &expanded_files {
            match ctx.load_text_or_stdin(Some(f.as_str()), stdin) {
                Ok(content) => s.push((f.clone(), content)),
                Err(e) => {
                    return CompatResult::err_code(format!("grep: {}: {}", f, e), 2);
                }
            }
        }
        s
    };

    let mut out: ShellOut = Vec::new();
    let mut any_match = false;

    for (fname, content) in sources {
        let lines = split_lines_logical(&content);
        let mut match_flags = vec![false; lines.len()];
        let mut match_spans: Vec<Vec<(usize, usize)>> = Vec::with_capacity(lines.len());
        let mut file_matches = 0usize;

        for (idx, line) in lines.iter().enumerate() {
            let spans = grep_line_matches(
                line, &patterns, &compiled, fixed, icase, word, whole_line,
            );
            let matched = if invert { spans.is_empty() } else { !spans.is_empty() };
            if matched {
                if let Some(m) = max_count {
                    if file_matches >= m {
                        match_spans.push(Vec::new());
                        continue;
                    }
                }
                match_flags[idx] = true;
                file_matches += 1;
                any_match = true;
            }
            match_spans.push(spans);
        }

        if quiet {
            if any_match {
                return CompatResult::empty_ok();
            }
            continue;
        }
        if list_match {
            if file_matches > 0 {
                out.push((fname, color::TERM_CYAN));
            }
            continue;
        }
        if list_nomatch {
            if file_matches == 0 {
                out.push((fname, color::TERM_CYAN));
            }
            continue;
        }
        if count_only {
            let s = if show_file {
                format!("{}:{}", fname, file_matches)
            } else {
                format!("{}", file_matches)
            };
            out.push((s, color::TEXT_PRIMARY));
            continue;
        }

        if only_matching && !invert {
            for (idx, line) in lines.iter().enumerate() {
                if !match_flags[idx] {
                    continue;
                }
                let chars: Vec<char> = line.chars().collect();
                for &(s, e) in &match_spans[idx] {
                    let piece = char_slice_to_string(&chars, s, e);
                    let mut prefix = String::new();
                    if show_file {
                        prefix.push_str(&fname);
                        prefix.push(':');
                    }
                    if line_num {
                        prefix.push_str(&format!("{}:", idx + 1));
                    }
                    prefix.push_str(&piece);
                    out.push((prefix, color::TERM_GREEN));
                }
            }
            continue;
        }

        let mut print_flags = match_flags.clone();
        if before_ctx > 0 || after_ctx > 0 {
            for idx in 0..lines.len() {
                if match_flags[idx] {
                    let bstart = idx.saturating_sub(before_ctx);
                    let aend = (idx + after_ctx).min(lines.len().saturating_sub(1));
                    for k in bstart..=aend {
                        print_flags[k] = true;
                    }
                }
            }
        }

        let mut last_printed: Option<usize> = None;
        for (idx, line) in lines.iter().enumerate() {
            if !print_flags[idx] {
                continue;
            }
            if (before_ctx > 0 || after_ctx > 0) && last_printed.is_some_and(|p| idx > p + 1) {
                out.push((String::from("--"), color::TEXT_MUTED));
            }
            let sep = if match_flags[idx] { ':' } else { '-' };
            let mut row = String::new();
            if show_file {
                row.push_str(&fname);
                row.push(sep);
            }
            if line_num {
                row.push_str(&format!("{}{}", idx + 1, sep));
            }
            row.push_str(line);
            let col = if match_flags[idx] {
                color::TEXT_PRIMARY
            } else {
                color::TEXT_MUTED
            };
            out.push((row, col));
            last_printed = Some(idx);
        }
    }

    CompatResult {
        lines: out,
        exit_code: if any_match { 0 } else { 1 },
        action: crate::shell::ShellAction::None,
    }
}

// ----------------------------------------------------------------------------
// cut, tr, sort, uniq, diff, cmp, comm, paste, tee, xargs
// ----------------------------------------------------------------------------

fn parse_range_list(spec: &str) -> Result<Vec<(usize, Option<usize>)>, &'static str> {
    let mut ranges = Vec::new();
    for part in spec.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            let start = if a.is_empty() {
                1usize
            } else {
                a.parse::<usize>().map_err(|_| "invalid range start")?
            };
            let end = if b.is_empty() {
                None
            } else {
                Some(b.parse::<usize>().map_err(|_| "invalid range end")?)
            };
            if start == 0 {
                return Err("positions are 1-based");
            }
            ranges.push((start, end));
        } else {
            let n = p.parse::<usize>().map_err(|_| "invalid position")?;
            if n == 0 {
                return Err("positions are 1-based");
            }
            ranges.push((n, Some(n)));
        }
    }
    if ranges.is_empty() {
        return Err("empty range list");
    }
    Ok(ranges)
}

fn in_ranges(pos_1based: usize, ranges: &[(usize, Option<usize>)]) -> bool {
    for &(lo, hi) in ranges {
        if pos_1based >= lo && hi.map(|h| pos_1based <= h).unwrap_or(true) {
            return true;
        }
    }
    false
}

fn cmd_cut(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut delim = '\t';
    let mut fields_spec: Option<String> = None;
    let mut chars_spec: Option<String> = None;
    let mut only_delimited = false;
    let mut out_delim: Option<String> = None;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-d" {
            if i + 1 >= args.len() {
                return CompatResult::err("cut: -d requires a delimiter");
            }
            delim = args[i + 1].chars().next().unwrap_or('\t');
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-d") {
            delim = rest.chars().next().unwrap_or('\t');
            i += 1;
        } else if a == "-f" {
            if i + 1 >= args.len() {
                return CompatResult::err("cut: -f requires a list");
            }
            fields_spec = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-f") {
            fields_spec = Some(String::from(rest));
            i += 1;
        } else if a == "-c" || a == "-b" {
            if i + 1 >= args.len() {
                return CompatResult::err("cut: -c/-b requires a list");
            }
            chars_spec = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-c").or_else(|| a.strip_prefix("-b")) {
            chars_spec = Some(String::from(rest));
            i += 1;
        } else if a == "-s" {
            only_delimited = true;
            i += 1;
        } else if let Some(rest) = a.strip_prefix("--output-delimiter=") {
            out_delim = Some(String::from(rest));
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let text = match load_multi_text(&files, stdin, ctx) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("cut: {}", e)),
    };

    let mut out = Vec::new();
    if let Some(fspec) = fields_spec {
        let ranges = match parse_range_list(&fspec) {
            Ok(r) => r,
            Err(e) => return CompatResult::err(format!("cut: {}", e)),
        };
        let sep_out = out_delim.unwrap_or_else(|| delim.to_string());
        for line in split_lines_logical(&text) {
            if !line.contains(delim) {
                if !only_delimited {
                    out.push(String::from(line));
                }
                continue;
            }
            let parts: Vec<&str> = line.split(delim).collect();
            let mut chosen = Vec::new();
            for (idx, p) in parts.iter().enumerate() {
                if in_ranges(idx + 1, &ranges) {
                    chosen.push(*p);
                }
            }
            out.push(chosen.join(&sep_out));
        }
    } else if let Some(cspec) = chars_spec {
        let ranges = match parse_range_list(&cspec) {
            Ok(r) => r,
            Err(e) => return CompatResult::err(format!("cut: {}", e)),
        };
        for line in split_lines_logical(&text) {
            let mut s = String::new();
            for (idx, c) in line.chars().enumerate() {
                if in_ranges(idx + 1, &ranges) {
                    s.push(c);
                }
            }
            out.push(s);
        }
    } else {
        return CompatResult::err("cut: you must specify -f, -c, or -b");
    }

    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn expand_tr_set(spec: &str) -> Vec<char> {
    let chars: Vec<char> = spec.chars().collect();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '[' && chars.get(i + 1) == Some(&':') {
            let mut end = i + 2;
            let mut cname = String::new();
            let mut found = false;
            while end + 1 < chars.len() {
                if chars[end] == ':' && chars[end + 1] == ']' {
                    found = true;
                    break;
                }
                cname.push(chars[end]);
                end += 1;
            }
            if found {
                match cname.as_str() {
                    "lower" => out.extend('a'..='z'),
                    "upper" => out.extend('A'..='Z'),
                    "digit" => out.extend('0'..='9'),
                    "alpha" => {
                        out.extend('A'..='Z');
                        out.extend('a'..='z');
                    }
                    "alnum" => {
                        out.extend('0'..='9');
                        out.extend('A'..='Z');
                        out.extend('a'..='z');
                    }
                    "space" => out.extend_from_slice(&['\t', '\n', '\x0B', '\x0C', '\r', ' ']),
                    "blank" => out.extend_from_slice(&['\t', ' ']),
                    "xdigit" => {
                        out.extend('0'..='9');
                        out.extend('A'..='F');
                        out.extend('a'..='f');
                    }
                    "punct" => {
                        for b in 33u8..=126u8 {
                            let c = b as char;
                            if !c.is_ascii_alphanumeric() {
                                out.push(c);
                            }
                        }
                    }
                    "print" => {
                        for b in 32u8..=126u8 {
                            out.push(b as char);
                        }
                    }
                    "cntrl" => {
                        for b in 0u8..32u8 {
                            out.push(b as char);
                        }
                        out.push(127u8 as char);
                    }
                    _ => {}
                }
                i = end + 2;
                continue;
            }
        }
        let ch = if chars[i] == '\\' && i + 1 < chars.len() {
            i += 1;
            match chars[i] {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                '\\' => '\\',
                'a' => '\x07',
                'b' => '\x08',
                'f' => '\x0C',
                'v' => '\x0B',
                d if ('0'..='7').contains(&d) => {
                    let mut val = (d as u8 - b'0') as u32;
                    let mut cnt = 1usize;
                    while cnt < 3 && i + 1 < chars.len() && ('0'..='7').contains(&chars[i + 1]) {
                        i += 1;
                        val = (val << 3) | ((chars[i] as u8 - b'0') as u32);
                        cnt += 1;
                    }
                    (val & 0xFF) as u8 as char
                }
                other => other,
            }
        } else {
            chars[i]
        };
        if i + 2 < chars.len() && chars[i + 1] == '-' {
            let end_c = chars[i + 2];
            if ch <= end_c {
                for code in (ch as u32)..=(end_c as u32) {
                    if let Some(c) = char::from_u32(code) {
                        out.push(c);
                    }
                }
            } else {
                out.push(ch);
            }
            i += 3;
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}

fn cmd_tr(args: &[String], stdin: Option<&str>) -> CompatResult {
    let mut delete = false;
    let mut squeeze = false;
    let mut complement = false;
    let mut sets: Vec<String> = Vec::new();
    let mut end_opts = false;

    for a in args {
        if !end_opts && a == "--" {
            end_opts = true;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            for b in a.as_bytes()[1..].iter() {
                match b {
                    b'd' => delete = true,
                    b's' => squeeze = true,
                    b'c' | b'C' => complement = true,
                    _ => {}
                }
            }
        } else {
            sets.push(a.clone());
        }
    }

    if sets.is_empty() {
        return CompatResult::err("usage: tr [-d] [-s] [-c] SET1 [SET2]");
    }
    let input = stdin.unwrap_or("");
    let raw_set1 = expand_tr_set(&sets[0]);
    let set1: Vec<char> = if complement {
        (0u8..=127u8)
            .map(|b| b as char)
            .filter(|c| !raw_set1.contains(c))
            .collect()
    } else {
        raw_set1
    };
    let set2: Vec<char> = sets.get(1).map(|s| expand_tr_set(s)).unwrap_or_default();

    let mut result = String::with_capacity(input.len());
    if delete {
        for c in input.chars() {
            if set1.contains(&c) {
                continue;
            }
            if squeeze && !set2.is_empty() && set2.contains(&c) && result.ends_with(c) {
                continue;
            }
            result.push(c);
        }
    } else if !set2.is_empty() {
        let last2 = *set2.last().unwrap_or(&' ');
        for c in input.chars() {
            let mapped = if let Some(idx) = set1.iter().position(|&x| x == c) {
                *set2.get(idx).unwrap_or(&last2)
            } else {
                c
            };
            if squeeze && set2.contains(&mapped) && result.ends_with(mapped) {
                continue;
            }
            result.push(mapped);
        }
    } else if squeeze {
        for c in input.chars() {
            if set1.contains(&c) && result.ends_with(c) {
                continue;
            }
            result.push(c);
        }
    } else {
        return CompatResult::err("tr: missing operand SET2");
    }

    CompatResult::ok(text_to_out(&result, color::TEXT_PRIMARY))
}

/// Parses a signed decimal number into `(integer_part, fractional_scaled_1e9)` using pure integers.
fn parse_sort_numeric(raw: &str) -> (i128, i64) {
    let t = raw.trim_start();
    let bytes = t.as_bytes();
    if bytes.is_empty() {
        return (0, 0);
    }
    let mut i = 0usize;
    let mut neg = false;
    if bytes[i] == b'-' {
        neg = true;
        i += 1;
    } else if bytes[i] == b'+' {
        i += 1;
    }
    let mut whole = 0i128;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        whole = whole.saturating_mul(10).saturating_add((bytes[i] - b'0') as i128);
        i += 1;
    }
    let mut frac = 0i64;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        let mut scale = 100_000_000i64;
        while i < bytes.len() && bytes[i].is_ascii_digit() && scale > 0 {
            frac += ((bytes[i] - b'0') as i64) * scale;
            scale /= 10;
            i += 1;
        }
    }
    if neg {
        (-whole, -frac)
    } else {
        (whole, frac)
    }
}

/// Pure-integer human-size key `(unit_rank, scaled_val)` for `sort -h` (`B < K < M < G < T < P`).
fn parse_human_sort_key(raw: &str) -> (i8, i128, i64) {
    let t = raw.trim_start();
    let bytes = t.as_bytes();
    if bytes.is_empty() {
        return (0, 0, 0);
    }
    let mut i = 0usize;
    let mut neg = false;
    if bytes[i] == b'-' {
        neg = true;
        i += 1;
    } else if bytes[i] == b'+' {
        i += 1;
    }
    let num_start = i;
    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
        i += 1;
    }
    let (w, f) = parse_sort_numeric(&t[num_start..i]);
    let unit = bytes.get(i).copied().unwrap_or(0).to_ascii_uppercase();
    let rank: i8 = match unit {
        b'K' => 1,
        b'M' => 2,
        b'G' => 3,
        b'T' => 4,
        b'P' => 5,
        b'E' => 6,
        _ => 0,
    };
    if neg {
        (-rank, -w, -f)
    } else {
        (rank, w, f)
    }
}

fn extract_sort_key<'a>(line: &'a str, key_start: usize, key_end: Option<usize>, sep: Option<char>, ignore_blanks: bool) -> String {
    let base = if key_start == 0 {
        String::from(line)
    } else {
        let fields: Vec<&str> = match sep {
            Some(c) => line.split(c).collect(),
            None => line.split_whitespace().collect(),
        };
        let s_idx = key_start.saturating_sub(1);
        if s_idx >= fields.len() {
            String::new()
        } else {
            let e_idx = key_end.map(|e| e.min(fields.len())).unwrap_or(fields.len());
            if e_idx <= s_idx {
                String::new()
            } else {
                let joiner = sep.map(|c| c.to_string()).unwrap_or_else(|| String::from(" "));
                fields[s_idx..e_idx].join(&joiner)
            }
        }
    };
    if ignore_blanks {
        String::from(base.trim_start())
    } else {
        base
    }
}

fn cmd_sort(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut reverse = false;
    let mut numeric = false;
    let mut human = false;
    let mut unique = false;
    let mut fold_case = false;
    let mut ignore_blanks = false;
    let mut check_only = false;
    let mut key_start = 0usize;
    let mut key_end: Option<usize> = None;
    let mut sep: Option<char> = None;
    let mut out_file: Option<String> = None;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    let mut end_opts = false;
    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            let bytes = a.as_bytes();
            let mut j = 1usize;
            while j < bytes.len() {
                match bytes[j] {
                    b'r' => reverse = true,
                    b'n' => numeric = true,
                    b'h' => human = true,
                    b'u' => unique = true,
                    b'f' => fold_case = true,
                    b'b' => ignore_blanks = true,
                    b'c' => check_only = true,
                    b't' => {
                        let val = if j + 1 < bytes.len() {
                            String::from(&a[j + 1..])
                        } else if i + 1 < args.len() {
                            i += 1;
                            args[i].clone()
                        } else {
                            return CompatResult::err("sort: -t requires a separator");
                        };
                        sep = val.chars().next();
                        break;
                    }
                    b'o' => {
                        let val = if j + 1 < bytes.len() {
                            String::from(&a[j + 1..])
                        } else if i + 1 < args.len() {
                            i += 1;
                            args[i].clone()
                        } else {
                            return CompatResult::err("sort: -o requires a filename");
                        };
                        out_file = Some(val);
                        break;
                    }
                    b'k' => {
                        let val = if j + 1 < bytes.len() {
                            String::from(&a[j + 1..])
                        } else if i + 1 < args.len() {
                            i += 1;
                            args[i].clone()
                        } else {
                            return CompatResult::err("sort: -k requires a key definition");
                        };
                        let parts: Vec<&str> = val.split(',').collect();
                        let mut k1_digits = String::new();
                        for c in parts[0].chars() {
                            if c.is_ascii_digit() {
                                k1_digits.push(c);
                            } else {
                                match c {
                                    'n' => numeric = true,
                                    'r' => reverse = true,
                                    'h' => human = true,
                                    'f' => fold_case = true,
                                    'b' => ignore_blanks = true,
                                    _ => {}
                                }
                            }
                        }
                        if let Ok(k1) = k1_digits.parse::<usize>() {
                            key_start = k1;
                        }
                        if let Some(p2) = parts.get(1) {
                            let mut k2_digits = String::new();
                            for c in p2.chars() {
                                if c.is_ascii_digit() {
                                    k2_digits.push(c);
                                } else {
                                    match c {
                                        'n' => numeric = true,
                                        'r' => reverse = true,
                                        'h' => human = true,
                                        'f' => fold_case = true,
                                        'b' => ignore_blanks = true,
                                        _ => {}
                                    }
                                }
                            }
                            if let Ok(k2) = k2_digits.parse::<usize>() {
                                key_end = Some(k2);
                            }
                        }
                        break;
                    }
                    _ => {}
                }
                j += 1;
            }
            i += 1;
            continue;
        }
        files.push(args[i].clone());
        i += 1;
    }

    let text = match load_multi_text(&files, stdin, ctx) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("sort: {}", e)),
    };
    let mut lines: Vec<String> = split_lines_logical(&text).into_iter().map(String::from).collect();

    let cmp_lines = |a: &String, b: &String| -> core::cmp::Ordering {
        let ka = extract_sort_key(a, key_start, key_end, sep, ignore_blanks);
        let kb = extract_sort_key(b, key_start, key_end, sep, ignore_blanks);
        let ord = if human {
            parse_human_sort_key(&ka).cmp(&parse_human_sort_key(&kb))
        } else if numeric {
            parse_sort_numeric(&ka).cmp(&parse_sort_numeric(&kb))
        } else if fold_case {
            ka.to_ascii_lowercase().cmp(&kb.to_ascii_lowercase())
        } else {
            ka.cmp(&kb)
        };
        let ord = if ord == core::cmp::Ordering::Equal && key_start > 0 && !unique {
            if fold_case {
                a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())
            } else {
                a.cmp(b)
            }
        } else {
            ord
        };
        if reverse { ord.reverse() } else { ord }
    };

    if check_only {
        for w in lines.windows(2) {
            let ord = cmp_lines(&w[0], &w[1]);
            let bad = if unique {
                ord != core::cmp::Ordering::Less
            } else {
                ord == core::cmp::Ordering::Greater
            };
            if bad {
                return CompatResult::err_code(format!("sort: disorder: {}", w[1]), 1);
            }
        }
        return CompatResult::empty_ok();
    }

    lines.sort_by(&cmp_lines);
    if unique {
        let mut deduped: Vec<String> = Vec::with_capacity(lines.len());
        for l in lines {
            if let Some(prev) = deduped.last() {
                if cmp_lines(prev, &l) == core::cmp::Ordering::Equal {
                    continue;
                }
            }
            deduped.push(l);
        }
        lines = deduped;
    }

    if let Some(of) = out_file {
        let mut payload = lines.join("\n");
        if !lines.is_empty() {
            payload.push('\n');
        }
        if let Err(e) = ctx.write_file_bytes(&of, payload.as_bytes()) {
            return CompatResult::err(format!("sort: {}: {}", of, e));
        }
        return CompatResult::empty_ok();
    }

    CompatResult::ok(lines_to_out(lines, color::TEXT_PRIMARY))
}

fn cmd_uniq(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut show_count = false;
    let mut only_dups = false;
    let mut all_dups = false;
    let mut only_unique = false;
    let mut icase = false;
    let mut pos_args: Vec<String> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a.as_bytes()[1..].iter() {
                match b {
                    b'c' => show_count = true,
                    b'd' => only_dups = true,
                    b'D' => all_dups = true,
                    b'u' => only_unique = true,
                    b'i' => icase = true,
                    _ => {}
                }
            }
        } else {
            pos_args.push(a.clone());
        }
    }

    let text = match ctx.load_text_or_stdin(pos_args.first().map(|s| s.as_str()), stdin) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("uniq: {}", e)),
    };
    let lines = split_lines_logical(&text);
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < lines.len() {
        let cur = lines[i];
        let mut run = 1usize;
        while i + run < lines.len() {
            let same = if icase {
                cur.eq_ignore_ascii_case(lines[i + run])
            } else {
                cur == lines[i + run]
            };
            if same {
                run += 1;
            } else {
                break;
            }
        }
        if all_dups {
            if run > 1 {
                for k in 0..run {
                    out.push(String::from(lines[i + k]));
                }
            }
        } else {
            let emit = if only_dups && only_unique {
                false
            } else if only_dups {
                run > 1
            } else if only_unique {
                run == 1
            } else {
                true
            };
            if emit {
                if show_count {
                    out.push(format!("{:>7} {}", run, cur));
                } else {
                    out.push(String::from(cur));
                }
            }
        }
        i += run;
    }

    if let Some(of) = pos_args.get(1) {
        let mut payload = out.join("\n");
        if !out.is_empty() {
            payload.push('\n');
        }
        if let Err(e) = ctx.write_file_bytes(of, payload.as_bytes()) {
            return CompatResult::err(format!("uniq: {}: {}", of, e));
        }
        return CompatResult::empty_ok();
    }

    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

// ----------------------------------------------------------------------------
// diff (Genuine DP/LCS Unified & Normal Diff)
// ----------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

fn diff_norm_line(line: &str, icase: bool, ignore_all_ws: bool, ignore_ws_change: bool) -> String {
    let mut s = if ignore_all_ws {
        line.chars().filter(|c| !c.is_ascii_whitespace()).collect()
    } else if ignore_ws_change {
        let mut out = String::new();
        let mut in_ws = false;
        for c in line.chars() {
            if c.is_ascii_whitespace() {
                if !in_ws {
                    out.push(' ');
                    in_ws = true;
                }
            } else {
                in_ws = false;
                out.push(c);
            }
        }
        String::from(out.trim_end())
    } else {
        String::from(line)
    };
    if icase {
        s = s.to_ascii_lowercase();
    }
    s
}

fn compute_diff_ops(a: &[String], b: &[String]) -> Vec<DiffOp> {
    let mut prefix = 0usize;
    while prefix < a.len() && prefix < b.len() && a[prefix] == b[prefix] {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < a.len()
        && suffix + prefix < b.len()
        && a[a.len() - 1 - suffix] == b[b.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let mut ops = Vec::with_capacity(a.len() + b.len());
    for i in 0..prefix {
        ops.push(DiffOp::Equal(i, i));
    }

    let mid_a = &a[prefix..a.len() - suffix];
    let mid_b = &b[prefix..b.len() - suffix];
    let m = mid_a.len();
    let n = mid_b.len();

    if m == 0 {
        for j in 0..n {
            ops.push(DiffOp::Insert(prefix + j));
        }
    } else if n == 0 {
        for i in 0..m {
            ops.push(DiffOp::Delete(prefix + i));
        }
    } else if m.saturating_mul(n) <= 250_000 {
        // Exact DP LCS table
        let cols = n + 1;
        let mut dp = vec![0u32; (m + 1) * cols];
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                let idx = i * cols + j;
                dp[idx] = if mid_a[i] == mid_b[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if mid_a[i] == mid_b[j] {
                ops.push(DiffOp::Equal(prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                ops.push(DiffOp::Delete(prefix + i));
                i += 1;
            } else {
                ops.push(DiffOp::Insert(prefix + j));
                j += 1;
            }
        }
        while i < m {
            ops.push(DiffOp::Delete(prefix + i));
            i += 1;
        }
        while j < n {
            ops.push(DiffOp::Insert(prefix + j));
            j += 1;
        }
    } else {
        // Windowed greedy sync fallback for very large files
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if mid_a[i] == mid_b[j] {
                ops.push(DiffOp::Equal(prefix + i, prefix + j));
                i += 1;
                j += 1;
            } else {
                let mut found_b = None;
                for k in 1..=32 {
                    if j + k < n && mid_a[i] == mid_b[j + k] {
                        found_b = Some(k);
                        break;
                    }
                }
                let mut found_a = None;
                for k in 1..=32 {
                    if i + k < m && mid_a[i + k] == mid_b[j] {
                        found_a = Some(k);
                        break;
                    }
                }
                match (found_a, found_b) {
                    (Some(ka), Some(kb)) if kb < ka => {
                        for _ in 0..kb {
                            ops.push(DiffOp::Insert(prefix + j));
                            j += 1;
                        }
                    }
                    (Some(ka), _) => {
                        for _ in 0..ka {
                            ops.push(DiffOp::Delete(prefix + i));
                            i += 1;
                        }
                    }
                    (None, Some(kb)) => {
                        for _ in 0..kb {
                            ops.push(DiffOp::Insert(prefix + j));
                            j += 1;
                        }
                    }
                    (None, None) => {
                        ops.push(DiffOp::Delete(prefix + i));
                        ops.push(DiffOp::Insert(prefix + j));
                        i += 1;
                        j += 1;
                    }
                }
            }
        }
        while i < m {
            ops.push(DiffOp::Delete(prefix + i));
            i += 1;
        }
        while j < n {
            ops.push(DiffOp::Insert(prefix + j));
            j += 1;
        }
    }

    for k in 0..suffix {
        ops.push(DiffOp::Equal(a.len() - suffix + k, b.len() - suffix + k));
    }
    ops
}

fn cmd_diff(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut unified = false;
    let mut ctx_lines = 3usize;
    let mut brief = false;
    let mut icase = false;
    let mut ignore_all_ws = false;
    let mut ignore_ws_change = false;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-U" {
            if i + 1 >= args.len() {
                return CompatResult::err_code("diff: -U requires context line count", 2);
            }
            unified = true;
            ctx_lines = parse_usize_str(&args[i + 1]).unwrap_or(3);
            i += 2;
            continue;
        }
        if let Some(rest) = a.strip_prefix("-U") {
            unified = true;
            ctx_lines = parse_usize_str(rest).unwrap_or(3);
            i += 1;
            continue;
        }
        if a.starts_with('-') && a.len() > 1 {
            for b in a.as_bytes()[1..].iter() {
                match b {
                    b'u' => unified = true,
                    b'q' => brief = true,
                    b'i' => icase = true,
                    b'w' => ignore_all_ws = true,
                    b'b' => ignore_ws_change = true,
                    _ => {}
                }
            }
            i += 1;
            continue;
        }
        files.push(args[i].clone());
        i += 1;
    }

    if files.len() < 2 {
        return CompatResult::err_code("usage: diff [-u] [-q] [-i] [-w] [-b] FILE1 FILE2", 2);
    }
    let f1 = &files[0];
    let f2 = &files[1];
    let t1 = match ctx.load_text_or_stdin(Some(f1.as_str()), stdin) {
        Ok(s) => s,
        Err(e) => return CompatResult::err_code(format!("diff: {}: {}", f1, e), 2),
    };
    let t2 = match ctx.load_text_or_stdin(Some(f2.as_str()), stdin) {
        Ok(s) => s,
        Err(e) => return CompatResult::err_code(format!("diff: {}: {}", f2, e), 2),
    };

    let raw_a = split_lines_logical(&t1);
    let raw_b = split_lines_logical(&t2);
    let norm_a: Vec<String> = raw_a
        .iter()
        .map(|l| diff_norm_line(l, icase, ignore_all_ws, ignore_ws_change))
        .collect();
    let norm_b: Vec<String> = raw_b
        .iter()
        .map(|l| diff_norm_line(l, icase, ignore_all_ws, ignore_ws_change))
        .collect();

    let ops = compute_diff_ops(&norm_a, &norm_b);
    let has_diff = ops.iter().any(|op| !matches!(op, DiffOp::Equal(_, _)));
    if !has_diff {
        return CompatResult::empty_ok();
    }
    if brief {
        return CompatResult {
            lines: vec![(format!("Files {} and {} differ", f1, f2), color::TEXT_PRIMARY)],
            exit_code: 1,
            action: crate::shell::ShellAction::None,
        };
    }

    let mut out: ShellOut = Vec::new();
    if unified {
        out.push((format!("--- {}", f1), color::TERM_AMBER));
        out.push((format!("+++ {}", f2), color::TERM_AMBER));

        // Group non-equal ops into unified hunks separated by > 2 * ctx_lines equal ops
        let mut hunks: Vec<(usize, usize)> = Vec::new();
        let mut idx = 0usize;
        while idx < ops.len() {
            if !matches!(ops[idx], DiffOp::Equal(_, _)) {
                let start = idx.saturating_sub(ctx_lines);
                let mut end = idx;
                while end < ops.len() {
                    if !matches!(ops[end], DiffOp::Equal(_, _)) {
                        end += 1;
                    } else {
                        let mut eq_run = 0usize;
                        while end + eq_run < ops.len() && matches!(ops[end + eq_run], DiffOp::Equal(_, _)) {
                            eq_run += 1;
                        }
                        if end + eq_run < ops.len() && eq_run <= ctx_lines * 2 {
                            end += eq_run;
                        } else {
                            end = (end + ctx_lines).min(ops.len());
                            break;
                        }
                    }
                }
                hunks.push((start, end));
                idx = end;
            } else {
                idx += 1;
            }
        }

        for (hs, he) in hunks {
            let mut old_start = None;
            let mut new_start = None;
            let mut old_cnt = 0usize;
            let mut new_cnt = 0usize;
            for op in &ops[hs..he] {
                match *op {
                    DiffOp::Equal(ai, bi) => {
                        if old_start.is_none() {
                            old_start = Some(ai + 1);
                        }
                        if new_start.is_none() {
                            new_start = Some(bi + 1);
                        }
                        old_cnt += 1;
                        new_cnt += 1;
                    }
                    DiffOp::Delete(ai) => {
                        if old_start.is_none() {
                            old_start = Some(ai + 1);
                        }
                        old_cnt += 1;
                    }
                    DiffOp::Insert(bi) => {
                        if new_start.is_none() {
                            new_start = Some(bi + 1);
                        }
                        new_cnt += 1;
                    }
                }
            }
            let os = old_start.unwrap_or(0);
            let ns = new_start.unwrap_or(0);
            out.push((
                format!("@@ -{},{} +{},{} @@", os, old_cnt, ns, new_cnt),
                color::TERM_CYAN,
            ));
            for op in &ops[hs..he] {
                match *op {
                    DiffOp::Equal(ai, _) => {
                        out.push((format!(" {}", raw_a[ai]), color::TEXT_PRIMARY));
                    }
                    DiffOp::Delete(ai) => {
                        out.push((format!("-{}", raw_a[ai]), color::DOT_RED));
                    }
                    DiffOp::Insert(bi) => {
                        out.push((format!("+{}", raw_b[bi]), color::TERM_GREEN));
                    }
                }
            }
        }
    } else {
        // Normal POSIX diff output
        let mut idx = 0usize;
        let mut cur_a = 0usize;
        let mut cur_b = 0usize;
        while idx < ops.len() {
            match ops[idx] {
                DiffOp::Equal(ai, bi) => {
                    cur_a = ai + 1;
                    cur_b = bi + 1;
                    idx += 1;
                }
                _ => {
                    let mut dels = Vec::new();
                    let mut ins = Vec::new();
                    while idx < ops.len() && !matches!(ops[idx], DiffOp::Equal(_, _)) {
                        match ops[idx] {
                            DiffOp::Delete(ai) => {
                                dels.push(ai);
                                cur_a = ai + 1;
                            }
                            DiffOp::Insert(bi) => {
                                ins.push(bi);
                                cur_b = bi + 1;
                            }
                            _ => {}
                        }
                        idx += 1;
                    }
                    let fmt_range = |v: &[usize], fallback: usize| -> String {
                        if v.is_empty() {
                            format!("{}", fallback)
                        } else if v.len() == 1 {
                            format!("{}", v[0] + 1)
                        } else {
                            format!("{},{}", v[0] + 1, v[v.len() - 1] + 1)
                        }
                    };
                    let header = if dels.is_empty() {
                        format!("{}a{}", cur_a, fmt_range(&ins, cur_b))
                    } else if ins.is_empty() {
                        format!("{}d{}", fmt_range(&dels, cur_a), cur_b)
                    } else {
                        format!("{}c{}", fmt_range(&dels, cur_a), fmt_range(&ins, cur_b))
                    };
                    out.push((header, color::TERM_CYAN));
                    for &ai in &dels {
                        out.push((format!("< {}", raw_a[ai]), color::DOT_RED));
                    }
                    if !dels.is_empty() && !ins.is_empty() {
                        out.push((String::from("---"), color::TEXT_MUTED));
                    }
                    for &bi in &ins {
                        out.push((format!("> {}", raw_b[bi]), color::TERM_GREEN));
                    }
                }
            }
        }
    }

    CompatResult {
        lines: out,
        exit_code: 1,
        action: crate::shell::ShellAction::None,
    }
}

fn cmd_cmp(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut silent = false;
    let mut list_all = false;
    let mut files: Vec<String> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a.as_bytes()[1..].iter() {
                match b {
                    b's' => silent = true,
                    b'l' => list_all = true,
                    _ => {}
                }
            }
        } else {
            files.push(a.clone());
        }
    }
    if files.len() < 2 {
        return CompatResult::err_code("usage: cmp [-s|-l] FILE1 FILE2", 2);
    }
    let b1 = match ctx.load_bytes_or_stdin(Some(files[0].as_str()), stdin) {
        Ok(b) => b,
        Err(e) => return CompatResult::err_code(format!("cmp: {}: {}", files[0], e), 2),
    };
    let b2 = match ctx.load_bytes_or_stdin(Some(files[1].as_str()), stdin) {
        Ok(b) => b,
        Err(e) => return CompatResult::err_code(format!("cmp: {}: {}", files[1], e), 2),
    };
    let min_len = b1.len().min(b2.len());
    let mut line_no = 1usize;
    let mut out = Vec::new();
    let mut differs = false;
    for i in 0..min_len {
        if b1[i] != b2[i] {
            differs = true;
            if silent {
                return CompatResult {
                    lines: Vec::new(),
                    exit_code: 1,
                    action: crate::shell::ShellAction::None,
                };
            }
            if list_all {
                out.push((
                    format!("{:>6} {:>3o} {:>3o}", i + 1, b1[i], b2[i]),
                    color::TEXT_PRIMARY,
                ));
                if out.len() >= 256 {
                    break;
                }
            } else {
                return CompatResult {
                    lines: vec![(
                        format!(
                            "{} {} differ: byte {}, line {}",
                            files[0],
                            files[1],
                            i + 1,
                            line_no
                        ),
                        color::TEXT_PRIMARY,
                    )],
                    exit_code: 1,
                    action: crate::shell::ShellAction::None,
                };
            }
        }
        if b1[i] == b'\n' {
            line_no += 1;
        }
    }
    if b1.len() != b2.len() {
        differs = true;
        if !silent {
            let shorter = if b1.len() < b2.len() {
                &files[0]
            } else {
                &files[1]
            };
            out.push((format!("cmp: EOF on {}", shorter), color::TEXT_MUTED));
        }
    }
    CompatResult {
        lines: out,
        exit_code: if differs { 1 } else { 0 },
        action: crate::shell::ShellAction::None,
    }
}

fn cmd_comm(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut suppress1 = false;
    let mut suppress2 = false;
    let mut suppress3 = false;
    let mut icase = false;
    let mut files: Vec<String> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for b in a.as_bytes()[1..].iter() {
                match b {
                    b'1' => suppress1 = true,
                    b'2' => suppress2 = true,
                    b'3' => suppress3 = true,
                    b'i' => icase = true,
                    _ => {}
                }
            }
        } else {
            files.push(a.clone());
        }
    }
    if files.len() < 2 {
        return CompatResult::err("usage: comm [-123i] FILE1 FILE2");
    }
    let t1 = match ctx.load_text_or_stdin(Some(files[0].as_str()), stdin) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("comm: {}: {}", files[0], e)),
    };
    let t2 = match ctx.load_text_or_stdin(Some(files[1].as_str()), stdin) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("comm: {}: {}", files[1], e)),
    };
    let l1 = split_lines_logical(&t1);
    let l2 = split_lines_logical(&t2);
    let (mut i, mut j) = (0usize, 0usize);
    let p2 = if suppress1 { "" } else { "\t" };
    let p3 = match (suppress1, suppress2) {
        (true, true) => "",
        (true, false) | (false, true) => "\t",
        (false, false) => "\t\t",
    };
    let mut out = Vec::new();
    while i < l1.len() && j < l2.len() {
        let ord = if icase {
            l1[i].to_ascii_lowercase().cmp(&l2[j].to_ascii_lowercase())
        } else {
            l1[i].cmp(l2[j])
        };
        match ord {
            core::cmp::Ordering::Less => {
                if !suppress1 {
                    out.push(String::from(l1[i]));
                }
                i += 1;
            }
            core::cmp::Ordering::Greater => {
                if !suppress2 {
                    out.push(format!("{}{}", p2, l2[j]));
                }
                j += 1;
            }
            core::cmp::Ordering::Equal => {
                if !suppress3 {
                    out.push(format!("{}{}", p3, l1[i]));
                }
                i += 1;
                j += 1;
            }
        }
    }
    while i < l1.len() {
        if !suppress1 {
            out.push(String::from(l1[i]));
        }
        i += 1;
    }
    while j < l2.len() {
        if !suppress2 {
            out.push(format!("{}{}", p2, l2[j]));
        }
        j += 1;
    }
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn cmd_paste(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut delims: Vec<char> = vec!['\t'];
    let mut serial = false;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-s" {
            serial = true;
            i += 1;
        } else if a == "-d" {
            if i + 1 >= args.len() {
                return CompatResult::err("paste: -d requires delimiters");
            }
            let raw = unescape_c_string(&args[i + 1], false).0;
            delims = raw.chars().collect();
            if delims.is_empty() {
                delims.push('\t');
            }
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-d") {
            let raw = unescape_c_string(rest, false).0;
            delims = raw.chars().collect();
            if delims.is_empty() {
                delims.push('\t');
            }
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let mut cols: Vec<Vec<String>> = Vec::new();
    if files.is_empty() {
        cols.push(
            split_lines_logical(stdin.unwrap_or(""))
                .into_iter()
                .map(String::from)
                .collect(),
        );
    } else {
        for f in &files {
            let txt = match ctx.load_text_or_stdin(Some(f.as_str()), stdin) {
                Ok(s) => s,
                Err(e) => return CompatResult::err(format!("paste: {}: {}", f, e)),
            };
            cols.push(split_lines_logical(&txt).into_iter().map(String::from).collect());
        }
    }

    let mut out = Vec::new();
    if serial {
        for col in cols {
            let mut line = String::new();
            for (idx, item) in col.iter().enumerate() {
                if idx > 0 {
                    let d = delims[(idx - 1) % delims.len()];
                    if d != '\0' {
                        line.push(d);
                    }
                }
                line.push_str(item);
            }
            out.push(line);
        }
    } else {
        let max_rows = cols.iter().map(|c| c.len()).max().unwrap_or(0);
        for r in 0..max_rows {
            let mut line = String::new();
            for (c_idx, col) in cols.iter().enumerate() {
                if c_idx > 0 {
                    let d = delims[(c_idx - 1) % delims.len()];
                    if d != '\0' {
                        line.push(d);
                    }
                }
                if let Some(cell) = col.get(r) {
                    line.push_str(cell);
                }
            }
            out.push(line);
        }
    }
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn cmd_tee(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut append = false;
    let mut files: Vec<String> = Vec::new();
    for a in args {
        if a == "-a" || a == "--append" {
            append = true;
        } else if a == "-i" {
            // ignore interrupts flag
        } else {
            files.push(a.clone());
        }
    }
    let data = stdin.unwrap_or("");
    let mut payload = String::from(data);
    if !payload.is_empty() && !payload.ends_with('\n') {
        payload.push('\n');
    }
    for f in &files {
        if f == "-" {
            continue;
        }
        let res = if append {
            ctx.append_file_bytes(f, payload.as_bytes())
        } else {
            ctx.write_file_bytes(f, payload.as_bytes())
        };
        if let Err(e) = res {
            return CompatResult::err(format!("tee: {}: {}", f, e));
        }
    }
    CompatResult::ok(text_to_out(data, color::TEXT_PRIMARY))
}

fn cmd_xargs(args: &[String], stdin: Option<&str>, ctx: &mut ShellContext<'_>) -> CompatResult {
    let mut max_args: Option<usize> = None;
    let mut replace_str: Option<String> = None;
    let mut delim: Option<char> = None;
    let mut no_run_empty = false;
    let mut cmd_parts: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if cmd_parts.is_empty() && a.starts_with('-') && a.len() > 1 {
            if a == "-n" && i + 1 < args.len() {
                max_args = parse_usize_str(&args[i + 1]);
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-n") {
                max_args = parse_usize_str(rest);
                i += 1;
                continue;
            }
            if a == "-I" && i + 1 < args.len() {
                replace_str = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            if let Some(rest) = a.strip_prefix("-I") {
                replace_str = Some(String::from(rest));
                i += 1;
                continue;
            }
            if a == "-d" && i + 1 < args.len() {
                delim = unescape_c_string(&args[i + 1], false).0.chars().next();
                i += 2;
                continue;
            }
            if a == "-0" {
                delim = Some('\0');
                i += 1;
                continue;
            }
            if a == "-r" || a == "--no-run-if-empty" {
                no_run_empty = true;
                i += 1;
                continue;
            }
            if a == "-t" || a == "-p" {
                i += 1;
                continue;
            }
            if a == "--" {
                i += 1;
                cmd_parts.extend(args[i..].iter().cloned());
                break;
            }
        }
        cmd_parts.push(args[i].clone());
        i += 1;
    }

    let raw = stdin.unwrap_or("");
    let items: Vec<String> = if let Some(d) = delim {
        raw.split(d)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect()
    } else if replace_str.is_some() {
        split_lines_logical(raw)
            .into_iter()
            .filter(|s| !s.trim().is_empty())
            .map(|s| String::from(s.trim()))
            .collect()
    } else {
        raw.split_whitespace().map(String::from).collect()
    };

    if items.is_empty() && no_run_empty {
        return CompatResult::empty_ok();
    }

    // No command -> default `echo`-style batching
    if cmd_parts.is_empty() {
        if items.is_empty() {
            return CompatResult::empty_ok();
        }
        let batch_sz = max_args.unwrap_or(items.len()).max(1);
        let mut out = Vec::new();
        for chunk in items.chunks(batch_sz) {
            out.push(chunk.join(" "));
        }
        return CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY));
    }

    let depth = XARGS_DEPTH.fetch_add(1, Ordering::AcqRel);
    if depth >= 4 {
        XARGS_DEPTH.fetch_sub(1, Ordering::AcqRel);
        return CompatResult::err("xargs: maximum recursion depth exceeded");
    }

    let prog = cmd_parts[0].clone();
    let base_args = &cmd_parts[1..];
    let mut all_lines: ShellOut = Vec::new();
    let mut exit_code = 0i32;

    if let Some(placeholder) = replace_str {
        for item in &items {
            let expanded: Vec<String> = base_args
                .iter()
                .map(|a| a.replace(&placeholder, item))
                .collect();
            if let Some(res) = super::dispatch(&prog, &expanded, None, ctx) {
                if res.exit_code != 0 {
                    exit_code = res.exit_code;
                }
                all_lines.extend(res.lines);
            } else {
                all_lines.push((
                    format!("{} {}", prog, expanded.join(" ")),
                    color::TEXT_PRIMARY,
                ));
            }
        }
    } else {
        let batch_sz = max_args.unwrap_or(items.len().max(1)).max(1);
        let chunks: Vec<&[String]> = if items.is_empty() {
            vec![&[][..]]
        } else {
            items.chunks(batch_sz).collect()
        };
        for chunk in chunks {
            let mut call_args = base_args.to_vec();
            call_args.extend(chunk.iter().cloned());
            if let Some(res) = super::dispatch(&prog, &call_args, None, ctx) {
                if res.exit_code != 0 {
                    exit_code = res.exit_code;
                }
                all_lines.extend(res.lines);
            } else {
                all_lines.push((
                    format!("{} {}", prog, call_args.join(" ")),
                    color::TEXT_PRIMARY,
                ));
            }
        }
    }

    XARGS_DEPTH.fetch_sub(1, Ordering::AcqRel);
    CompatResult {
        lines: all_lines,
        exit_code,
        action: crate::shell::ShellAction::None,
    }
}

// ============================================================================
// 2. Core Text Formatting & Inspection
// ============================================================================

fn cmd_echo(args: &[String]) -> CompatResult {
    let mut no_newline = false;
    let mut interp = false;
    let mut idx = 0usize;
    while idx < args.len() {
        let a = args[idx].as_str();
        if a.starts_with('-') && a.len() > 1 {
            let valid = a.as_bytes()[1..]
                .iter()
                .all(|&b| b == b'n' || b == b'e' || b == b'E');
            if valid {
                for &b in &a.as_bytes()[1..] {
                    match b {
                        b'n' => no_newline = true,
                        b'e' => interp = true,
                        b'E' => interp = false,
                        _ => {}
                    }
                }
                idx += 1;
                continue;
            }
        }
        break;
    }
    let joined = args[idx..].join(" ");
    let text = if interp {
        unescape_c_string(&joined, true).0
    } else {
        joined
    };
    let _ = no_newline;
    if text.is_empty() {
        if no_newline {
            CompatResult::empty_ok()
        } else {
            CompatResult::ok_line(String::new(), color::TEXT_PRIMARY)
        }
    } else {
        CompatResult::ok(text_to_out(&text, color::TEXT_PRIMARY))
    }
}

fn format_printf_once(fmt: &str, args: &[String], arg_idx: &mut usize) -> String {
    let chars: Vec<char> = fmt.chars().collect();
    let mut out = String::new();
    let mut i = 0usize;

    while i < chars.len() {
        if chars[i] == '\\' && i + 1 < chars.len() {
            let slice: String = chars[i..].iter().collect();
            // Unescape single escape sequence at start
            let b = slice.as_bytes();
            let mut adv = 2usize;
            match b[1] {
                b'n' => out.push('\n'),
                b't' => out.push('\t'),
                b'r' => out.push('\r'),
                b'\\' => out.push('\\'),
                b'"' => out.push('"'),
                b'\'' => out.push('\''),
                b'a' => out.push('\x07'),
                b'b' => out.push('\x08'),
                b'f' => out.push('\x0C'),
                b'v' => out.push('\x0B'),
                b'e' => out.push('\x1B'),
                b'x' => {
                    let mut val = 0u8;
                    let mut cnt = 0usize;
                    while cnt < 2 && 2 + cnt < b.len() {
                        if let Some(d) = hex_val(b[2 + cnt]) {
                            val = (val << 4) | d;
                            cnt += 1;
                        } else {
                            break;
                        }
                    }
                    if cnt > 0 {
                        out.push(val as char);
                        adv = 2 + cnt;
                    } else {
                        out.push('\\');
                        out.push('x');
                    }
                }
                b'0'..=b'7' => {
                    let mut val = 0u32;
                    let mut cnt = 0usize;
                    while cnt < 3 && 1 + cnt < b.len() && (b'0'..=b'7').contains(&b[1 + cnt]) {
                        val = (val << 3) | ((b[1 + cnt] - b'0') as u32);
                        cnt += 1;
                    }
                    out.push((val & 0xFF) as u8 as char);
                    adv = 1 + cnt;
                }
                other => {
                    out.push('\\');
                    out.push(other as char);
                }
            }
            i += adv;
            continue;
        }
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if i + 1 < chars.len() && chars[i + 1] == '%' {
            out.push('%');
            i += 2;
            continue;
        }
        i += 1;
        let mut left_align = false;
        let mut zero_pad = false;
        let mut plus_sign = false;
        let mut space_sign = false;
        let mut alt_form = false;
        while i < chars.len() {
            match chars[i] {
                '-' => left_align = true,
                '0' => zero_pad = true,
                '+' => plus_sign = true,
                ' ' => space_sign = true,
                '#' => alt_form = true,
                _ => break,
            }
            i += 1;
        }
        let width: usize = if i < chars.len() && chars[i] == '*' {
            i += 1;
            let raw = args.get(*arg_idx).map(|s| s.as_str()).unwrap_or("0");
            *arg_idx += 1;
            let w = parse_leading_i128(raw);
            if w < 0 {
                left_align = true;
                (-w) as usize
            } else {
                w as usize
            }
        } else {
            let mut w = 0usize;
            while i < chars.len() && chars[i].is_ascii_digit() {
                w = w.saturating_mul(10).saturating_add((chars[i] as u8 - b'0') as usize);
                i += 1;
            }
            w
        };
        let precision: Option<usize> = if i < chars.len() && chars[i] == '.' {
            i += 1;
            if i < chars.len() && chars[i] == '*' {
                i += 1;
                let raw = args.get(*arg_idx).map(|s| s.as_str()).unwrap_or("0");
                *arg_idx += 1;
                Some(parse_leading_i128(raw).max(0) as usize)
            } else {
                let mut p = 0usize;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    p = p.saturating_mul(10).saturating_add((chars[i] as u8 - b'0') as usize);
                    i += 1;
                }
                Some(p)
            }
        } else {
            None
        };
        // Skip optional length modifiers (l, ll, h, z)
        while i < chars.len() && matches!(chars[i], 'l' | 'h' | 'z') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }
        let spec = chars[i];
        i += 1;
        let raw_arg = args.get(*arg_idx).map(|s| s.as_str()).unwrap_or("");
        *arg_idx += 1;

        let parse_printf_int = |s: &str| -> i128 {
            let t = s.trim();
            if let Some(rest) = t.strip_prefix('\'').or_else(|| t.strip_prefix('"')) {
                return rest.chars().next().map(|c| c as i128).unwrap_or(0);
            }
            if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                return i128::from_str_radix(hex, 16).unwrap_or(0);
            }
            if t.len() > 1 && t.starts_with('0') && t.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
                return i128::from_str_radix(t, 8).unwrap_or(0);
            }
            parse_leading_i128(t)
        };

        let formatted = match spec {
            's' => {
                let mut s = String::from(raw_arg);
                if let Some(p) = precision {
                    s = s.chars().take(p).collect();
                }
                pad_field(&s, width, left_align, ' ')
            }
            'b' => {
                let (mut s, _) = unescape_c_string(raw_arg, true);
                if let Some(p) = precision {
                    s = s.chars().take(p).collect();
                }
                pad_field(&s, width, left_align, ' ')
            }
            'c' => {
                let ch = raw_arg.chars().next().unwrap_or('\0');
                let s = if ch == '\0' { String::new() } else { ch.to_string() };
                pad_field(&s, width, left_align, ' ')
            }
            'd' | 'i' => {
                let n = parse_printf_int(raw_arg);
                let sign = if n < 0 {
                    "-"
                } else if plus_sign {
                    "+"
                } else if space_sign {
                    " "
                } else {
                    ""
                };
                let mut digits = format!("{}", n.unsigned_abs());
                if let Some(p) = precision {
                    if p == 0 && n == 0 {
                        digits.clear();
                    } else if digits.len() < p {
                        digits = format!("{}{}", "0".repeat(p - digits.len()), digits);
                    }
                }
                pad_numeric(sign, &digits, width, left_align, zero_pad && precision.is_none())
            }
            'u' => {
                let n = parse_printf_int(raw_arg) as u64;
                let mut digits = format!("{}", n);
                if let Some(p) = precision {
                    if digits.len() < p {
                        digits = format!("{}{}", "0".repeat(p - digits.len()), digits);
                    }
                }
                pad_numeric("", &digits, width, left_align, zero_pad && precision.is_none())
            }
            'x' | 'X' => {
                let n = parse_printf_int(raw_arg) as u64;
                let prefix = if alt_form && n != 0 {
                    if spec == 'x' { "0x" } else { "0X" }
                } else {
                    ""
                };
                let mut digits = if spec == 'x' {
                    format!("{:x}", n)
                } else {
                    format!("{:X}", n)
                };
                if let Some(p) = precision {
                    if digits.len() < p {
                        digits = format!("{}{}", "0".repeat(p - digits.len()), digits);
                    }
                }
                pad_numeric(prefix, &digits, width, left_align, zero_pad && precision.is_none())
            }
            'o' => {
                let n = parse_printf_int(raw_arg) as u64;
                let prefix = if alt_form && n != 0 { "0" } else { "" };
                let mut digits = format!("{:o}", n);
                if let Some(p) = precision {
                    if digits.len() < p {
                        digits = format!("{}{}", "0".repeat(p - digits.len()), digits);
                    }
                }
                pad_numeric(prefix, &digits, width, left_align, zero_pad && precision.is_none())
            }
            other => {
                let mut s = String::from("%");
                s.push(other);
                s
            }
        };
        out.push_str(&formatted);
    }
    out
}

fn pad_field(s: &str, width: usize, left: bool, fill: char) -> String {
    let len = s.chars().count();
    if len >= width {
        return String::from(s);
    }
    let pad: String = core::iter::repeat(fill).take(width - len).collect();
    if left {
        format!("{}{}", s, pad)
    } else {
        format!("{}{}", pad, s)
    }
}

fn pad_numeric(prefix: &str, digits: &str, width: usize, left: bool, zero_pad: bool) -> String {
    let total = prefix.len() + digits.len();
    if total >= width {
        return format!("{}{}", prefix, digits);
    }
    let pad_len = width - total;
    if left {
        format!("{}{}{}", prefix, digits, " ".repeat(pad_len))
    } else if zero_pad {
        format!("{}{}{}", prefix, "0".repeat(pad_len), digits)
    } else {
        format!("{}{}{}", " ".repeat(pad_len), prefix, digits)
    }
}

fn cmd_printf(args: &[String]) -> CompatResult {
    if args.is_empty() {
        return CompatResult::err("usage: printf FORMAT [ARGUMENT...]");
    }
    let mut start = 0usize;
    if args[0] == "--" {
        start = 1;
    }
    if start >= args.len() {
        return CompatResult::err("usage: printf FORMAT [ARGUMENT...]");
    }
    let fmt = &args[start];
    let val_args = &args[start + 1..];
    let mut out = String::new();
    let mut arg_idx = 0usize;
    loop {
        let before = arg_idx;
        out.push_str(&format_printf_once(fmt, val_args, &mut arg_idx));
        if arg_idx >= val_args.len() || arg_idx == before {
            break;
        }
    }
    CompatResult::ok(text_to_out(&out, color::TEXT_PRIMARY))
}

fn format_cat_visible(line: &str, show_nonprint: bool, show_tabs: bool, show_ends: bool) -> String {
    let mut out = String::with_capacity(line.len() + 4);
    for c in line.chars() {
        if c == '\t' && show_tabs {
            out.push_str("^I");
        } else if show_nonprint && (c as u32) < 32 && c != '\t' && c != '\n' {
            out.push('^');
            out.push(((c as u8) + 64) as char);
        } else if show_nonprint && (c as u32) == 127 {
            out.push_str("^?");
        } else {
            out.push(c);
        }
    }
    if show_ends {
        out.push('$');
    }
    out
}

fn cmd_cat(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut num_all = false;
    let mut num_nonblank = false;
    let mut squeeze_blank = false;
    let mut show_ends = false;
    let mut show_tabs = false;
    let mut show_nonprint = false;
    let mut files: Vec<String> = Vec::new();
    let mut end_opts = false;

    for a in args {
        if !end_opts && a == "--" {
            end_opts = true;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                match b {
                    b'n' => num_all = true,
                    b'b' => num_nonblank = true,
                    b's' => squeeze_blank = true,
                    b'E' => show_ends = true,
                    b'T' => show_tabs = true,
                    b'v' => show_nonprint = true,
                    b'A' => {
                        show_nonprint = true;
                        show_ends = true;
                        show_tabs = true;
                    }
                    b'e' => {
                        show_nonprint = true;
                        show_ends = true;
                    }
                    b't' => {
                        show_nonprint = true;
                        show_tabs = true;
                    }
                    b'u' => {}
                    _ => {}
                }
            }
        } else {
            files.push(a.clone());
        }
    }

    let mut chunks: Vec<String> = Vec::new();
    if files.is_empty() {
        if let Some(s) = stdin {
            chunks.push(String::from(s));
        } else {
            return CompatResult::err("usage: cat [-nbseAET] [file ...]");
        }
    } else {
        for f in &files {
            if f == "-" {
                chunks.push(String::from(stdin.unwrap_or("")));
            } else {
                let abs = ctx.resolve_path(f);
                let norm = ctx.to_fs_path(&abs);
                let Some(content) = ctx.read_file_string(f) else {
                    return CompatResult::err(format!("cat: {}: No such file or directory", f));
                };
                // Critical CI invariant: emit exact serial marker on explicit file reads
                crate::serial_println!("[wmos] fs cat {} ok", norm);
                chunks.push(content);
            }
        }
    }

    let mut out: ShellOut = Vec::new();
    let mut line_num = 1usize;
    let mut prev_blank = false;

    for chunk in chunks {
        for line in split_lines_logical(&chunk) {
            let is_blank = line.is_empty();
            if squeeze_blank && is_blank && prev_blank {
                continue;
            }
            prev_blank = is_blank;
            let body = if show_nonprint || show_tabs || show_ends {
                format_cat_visible(line, show_nonprint, show_tabs, show_ends)
            } else {
                String::from(line)
            };
            let formatted = if num_nonblank {
                if is_blank {
                    body
                } else {
                    let s = format!("{:>6}\t{}", line_num, body);
                    line_num += 1;
                    s
                }
            } else if num_all {
                let s = format!("{:>6}\t{}", line_num, body);
                line_num += 1;
                s
            } else {
                body
            };
            out.push((formatted, color::TEXT_PRIMARY));
        }
    }

    CompatResult::ok(out)
}

fn cmd_head(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut line_limit: i64 = 10;
    let mut byte_limit: Option<i64> = None;
    let mut quiet = false;
    let mut verbose = false;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    let mut end_opts = false;
    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && a == "-q" {
            quiet = true;
            verbose = false;
            i += 1;
        } else if !end_opts && a == "-v" {
            verbose = true;
            quiet = false;
            i += 1;
        } else if !end_opts && a == "-n" && i + 1 < args.len() {
            line_limit = parse_i64_str(&args[i + 1]).unwrap_or(10);
            byte_limit = None;
            i += 2;
        } else if !end_opts && a.starts_with("-n") && a.len() > 2 {
            line_limit = parse_i64_str(&a[2..]).unwrap_or(10);
            byte_limit = None;
            i += 1;
        } else if !end_opts && a == "-c" && i + 1 < args.len() {
            let raw = args[i + 1].as_str();
            byte_limit = if let Some(neg) = raw.strip_prefix('-') {
                parse_size_suffix(neg).map(|v| -(v as i64))
            } else {
                parse_size_suffix(raw).map(|v| v as i64)
            };
            i += 2;
        } else if !end_opts && a.starts_with("-c") && a.len() > 2 {
            let raw = &a[2..];
            byte_limit = if let Some(neg) = raw.strip_prefix('-') {
                parse_size_suffix(neg).map(|v| -(v as i64))
            } else {
                parse_size_suffix(raw).map(|v| v as i64)
            };
            i += 1;
        } else if !end_opts && a.starts_with('-') && a.len() > 1 && a[1..].bytes().all(|b| b.is_ascii_digit()) {
            line_limit = parse_i64_str(&a[1..]).unwrap_or(10);
            byte_limit = None;
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let sources: Vec<(String, Vec<u8>)> = if files.is_empty() {
        vec![(String::from("standard input"), stdin.unwrap_or("").as_bytes().to_vec())]
    } else {
        let mut s = Vec::new();
        for f in &files {
            match ctx.load_bytes_or_stdin(Some(f.as_str()), stdin) {
                Ok(b) => s.push((f.clone(), b)),
                Err(e) => return CompatResult::err(format!("head: {}: {}", f, e)),
            }
        }
        s
    };

    let show_headers = verbose || (!quiet && sources.len() > 1);
    let mut out: ShellOut = Vec::new();
    for (idx, (fname, bytes)) in sources.iter().enumerate() {
        if show_headers {
            if idx > 0 {
                out.push((String::new(), color::TEXT_PRIMARY));
            }
            out.push((format!("==> {} <==", fname), color::TERM_CYAN));
        }
        if let Some(blim) = byte_limit {
            let take = if blim >= 0 {
                (blim as usize).min(bytes.len())
            } else {
                bytes.len().saturating_sub((-blim) as usize)
            };
            let slice = String::from_utf8_lossy(&bytes[..take]);
            out.extend(text_to_out(&slice, color::TEXT_PRIMARY));
        } else {
            let text = String::from_utf8_lossy(bytes);
            let lines = split_lines_logical(&text);
            let take = if line_limit >= 0 {
                (line_limit as usize).min(lines.len())
            } else {
                lines.len().saturating_sub((-line_limit) as usize)
            };
            for l in &lines[..take] {
                out.push((String::from(*l), color::TEXT_PRIMARY));
            }
        }
    }
    CompatResult::ok(out)
}

fn cmd_tail(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut line_count: usize = 10;
    let mut from_start = false;
    let mut byte_mode: Option<(usize, bool)> = None;
    let mut quiet = false;
    let mut verbose = false;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    let mut end_opts = false;
    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && (a == "-f" || a == "-F") {
            i += 1;
        } else if !end_opts && a == "-q" {
            quiet = true;
            verbose = false;
            i += 1;
        } else if !end_opts && a == "-v" {
            verbose = true;
            quiet = false;
            i += 1;
        } else if !end_opts && a == "-n" && i + 1 < args.len() {
            let v = args[i + 1].as_str();
            if let Some(rest) = v.strip_prefix('+') {
                from_start = true;
                line_count = parse_usize_str(rest).unwrap_or(1);
            } else {
                from_start = false;
                line_count = parse_usize_str(v.trim_start_matches('-')).unwrap_or(10);
            }
            byte_mode = None;
            i += 2;
        } else if !end_opts && a.starts_with("-n") && a.len() > 2 {
            let v = &a[2..];
            if let Some(rest) = v.strip_prefix('+') {
                from_start = true;
                line_count = parse_usize_str(rest).unwrap_or(1);
            } else {
                from_start = false;
                line_count = parse_usize_str(v.trim_start_matches('-')).unwrap_or(10);
            }
            byte_mode = None;
            i += 1;
        } else if !end_opts && a == "-c" && i + 1 < args.len() {
            let v = args[i + 1].as_str();
            if let Some(rest) = v.strip_prefix('+') {
                byte_mode = Some((parse_size_suffix(rest).unwrap_or(1), true));
            } else {
                byte_mode = Some((parse_size_suffix(v.trim_start_matches('-')).unwrap_or(0), false));
            }
            i += 2;
        } else if !end_opts && a.starts_with("-c") && a.len() > 2 {
            let v = &a[2..];
            if let Some(rest) = v.strip_prefix('+') {
                byte_mode = Some((parse_size_suffix(rest).unwrap_or(1), true));
            } else {
                byte_mode = Some((parse_size_suffix(v.trim_start_matches('-')).unwrap_or(0), false));
            }
            i += 1;
        } else if !end_opts && a.starts_with('-') && a.len() > 1 && a[1..].bytes().all(|b| b.is_ascii_digit()) {
            from_start = false;
            line_count = parse_usize_str(&a[1..]).unwrap_or(10);
            byte_mode = None;
            i += 1;
        } else if !end_opts && a.starts_with('+') && a.len() > 1 && a[1..].bytes().all(|b| b.is_ascii_digit()) {
            from_start = true;
            line_count = parse_usize_str(&a[1..]).unwrap_or(1);
            byte_mode = None;
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let sources: Vec<(String, Vec<u8>)> = if files.is_empty() {
        vec![(String::from("standard input"), stdin.unwrap_or("").as_bytes().to_vec())]
    } else {
        let mut s = Vec::new();
        for f in &files {
            match ctx.load_bytes_or_stdin(Some(f.as_str()), stdin) {
                Ok(b) => s.push((f.clone(), b)),
                Err(e) => return CompatResult::err(format!("tail: {}: {}", f, e)),
            }
        }
        s
    };

    let show_headers = verbose || (!quiet && sources.len() > 1);
    let mut out: ShellOut = Vec::new();
    for (idx, (fname, bytes)) in sources.iter().enumerate() {
        if show_headers {
            if idx > 0 {
                out.push((String::new(), color::TEXT_PRIMARY));
            }
            out.push((format!("==> {} <==", fname), color::TERM_CYAN));
        }
        if let Some((cnt, is_from_start)) = byte_mode {
            let start = if is_from_start {
                cnt.saturating_sub(1).min(bytes.len())
            } else {
                bytes.len().saturating_sub(cnt)
            };
            let slice = String::from_utf8_lossy(&bytes[start..]);
            out.extend(text_to_out(&slice, color::TEXT_PRIMARY));
        } else {
            let text = String::from_utf8_lossy(bytes);
            let lines = split_lines_logical(&text);
            let start = if from_start {
                line_count.saturating_sub(1).min(lines.len())
            } else {
                lines.len().saturating_sub(line_count)
            };
            for l in &lines[start..] {
                out.push((String::from(*l), color::TEXT_PRIMARY));
            }
        }
    }
    CompatResult::ok(out)
}

fn cmd_wc(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut show_l = false;
    let mut show_w = false;
    let mut show_c = false;
    let mut show_m = false;
    let mut show_max_len = false;
    let mut files: Vec<String> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                match b {
                    b'l' => show_l = true,
                    b'w' => show_w = true,
                    b'c' => show_c = true,
                    b'm' => show_m = true,
                    b'L' => show_max_len = true,
                    _ => {}
                }
            }
        } else {
            files.push(a.clone());
        }
    }
    if !show_l && !show_w && !show_c && !show_m && !show_max_len {
        show_l = true;
        show_w = true;
        show_c = true;
    }

    let metrics_count = (show_l as usize)
        + (show_w as usize)
        + (show_c as usize)
        + (show_m as usize)
        + (show_max_len as usize);

    let count_one = |bytes: &[u8]| -> (usize, usize, usize, usize, usize) {
        let text = String::from_utf8_lossy(bytes);
        let lines = split_lines_logical(&text);
        let l_cnt = lines.len();
        let w_cnt = text.split_whitespace().count();
        let c_cnt = bytes.len();
        let m_cnt = text.chars().count();
        let max_l = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0);
        (l_cnt, w_cnt, c_cnt, m_cnt, max_l)
    };

    let format_row = |l: usize, w: usize, c: usize, m: usize, mx: usize, label: Option<&str>| -> String {
        let mut parts: Vec<String> = Vec::new();
        let single_no_label = metrics_count == 1 && label.is_none();
        let mut push_val = |v: usize| {
            if single_no_label {
                parts.push(format!("{}", v));
            } else {
                parts.push(format!("{:>7}", v));
            }
        };
        if show_l {
            push_val(l);
        }
        if show_w {
            push_val(w);
        }
        if show_m {
            push_val(m);
        }
        if show_c {
            push_val(c);
        }
        if show_max_len {
            push_val(mx);
        }
        let mut s = parts.join(" ");
        if let Some(name) = label {
            s.push(' ');
            s.push_str(name);
        }
        s
    };

    if files.is_empty() {
        let bytes = stdin.unwrap_or("").as_bytes();
        let (l, w, c, m, mx) = count_one(bytes);
        return CompatResult::ok_line(format_row(l, w, c, m, mx, None), color::TEXT_PRIMARY);
    }

    let mut out: ShellOut = Vec::new();
    let (mut tl, mut tw, mut tc, mut tm, mut tmx) = (0usize, 0usize, 0usize, 0usize, 0usize);
    for f in &files {
        let bytes = match ctx.load_bytes_or_stdin(Some(f.as_str()), stdin) {
            Ok(b) => b,
            Err(e) => return CompatResult::err(format!("wc: {}: {}", f, e)),
        };
        let (l, w, c, m, mx) = count_one(&bytes);
        tl += l;
        tw += w;
        tc += c;
        tm += m;
        if mx > tmx {
            tmx = mx;
        }
        out.push((format_row(l, w, c, m, mx, Some(f)), color::TEXT_PRIMARY));
    }
    if files.len() > 1 {
        out.push((format_row(tl, tw, tc, tm, tmx, Some("total")), color::TERM_CYAN));
    }
    CompatResult::ok(out)
}

fn cmd_tac(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let files: Vec<String> = args.iter().filter(|a| !a.starts_with('-') || a.as_str() == "-").cloned().collect();
    let text = match load_multi_text(&files, stdin, ctx) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("tac: {}", e)),
    };
    let mut lines: Vec<String> = split_lines_logical(&text).into_iter().map(String::from).collect();
    lines.reverse();
    CompatResult::ok(lines_to_out(lines, color::TEXT_PRIMARY))
}

fn cmd_rev(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let files: Vec<String> = args.iter().filter(|a| !a.starts_with('-') || a.as_str() == "-").cloned().collect();
    let text = match load_multi_text(&files, stdin, ctx) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("rev: {}", e)),
    };
    let out: Vec<String> = split_lines_logical(&text)
        .into_iter()
        .map(|l| l.chars().rev().collect())
        .collect();
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn cmd_nl(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut body_style = String::from("t");
    let mut width = 6usize;
    let mut sep = String::from("\t");
    let mut start_val = 1i64;
    let mut incr = 1i64;
    let mut fmt_style = String::from("rn");
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-b" && i + 1 < args.len() {
            body_style = args[i + 1].clone();
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-b") {
            body_style = String::from(rest);
            i += 1;
        } else if a == "-w" && i + 1 < args.len() {
            width = parse_usize_str(&args[i + 1]).unwrap_or(6);
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-w") {
            width = parse_usize_str(rest).unwrap_or(6);
            i += 1;
        } else if a == "-s" && i + 1 < args.len() {
            sep = args[i + 1].clone();
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-s") {
            sep = String::from(rest);
            i += 1;
        } else if a == "-v" && i + 1 < args.len() {
            start_val = parse_i64_str(&args[i + 1]).unwrap_or(1);
            i += 2;
        } else if a == "-i" && i + 1 < args.len() {
            incr = parse_i64_str(&args[i + 1]).unwrap_or(1);
            i += 2;
        } else if a == "-n" && i + 1 < args.len() {
            fmt_style = args[i + 1].clone();
            i += 2;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let text = match load_multi_text(&files, stdin, ctx) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("nl: {}", e)),
    };
    let mut num = start_val;
    let mut out = Vec::new();
    for line in split_lines_logical(&text) {
        let should_num = match body_style.as_str() {
            "a" => true,
            "n" => false,
            _ => !line.is_empty(),
        };
        if should_num {
            let num_str = format!("{}", num);
            let padded = match fmt_style.as_str() {
                "ln" => pad_field(&num_str, width, true, ' '),
                "rz" => pad_field(&num_str, width, false, '0'),
                _ => pad_field(&num_str, width, false, ' '),
            };
            out.push(format!("{}{}{}", padded, sep, line));
            num += incr;
        } else {
            out.push(format!("{}{}", " ".repeat(width + sep.len()), line));
        }
    }
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn cmd_fold(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut width = 80usize;
    let mut spaces = false;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-w" && i + 1 < args.len() {
            width = parse_usize_str(&args[i + 1]).unwrap_or(80).max(1);
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-w") {
            width = parse_usize_str(rest).unwrap_or(80).max(1);
            i += 1;
        } else if a == "-s" {
            spaces = true;
            i += 1;
        } else if a == "-b" {
            i += 1;
        } else if a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                if b == b's' {
                    spaces = true;
                }
            }
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let text = match load_multi_text(&files, stdin, ctx) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("fold: {}", e)),
    };
    let mut out = Vec::new();
    for line in split_lines_logical(&text) {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut pos = 0usize;
        while pos < chars.len() {
            let mut end = (pos + width).min(chars.len());
            if spaces && end < chars.len() {
                if let Some(sp) = chars[pos..end].iter().rposition(|&c| c == ' ' || c == '\t') {
                    end = pos + sp + 1;
                }
            }
            out.push(chars[pos..end].iter().collect());
            pos = end;
        }
    }
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn cmd_column(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut table_mode = false;
    let mut sep_chars: Option<String> = None;
    let mut out_sep = String::from("  ");
    let mut term_width = 80usize;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-t" {
            table_mode = true;
            i += 1;
        } else if a == "-s" && i + 1 < args.len() {
            sep_chars = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-s") {
            sep_chars = Some(String::from(rest));
            i += 1;
        } else if a == "-o" && i + 1 < args.len() {
            out_sep = args[i + 1].clone();
            i += 2;
        } else if a == "-c" && i + 1 < args.len() {
            term_width = parse_usize_str(&args[i + 1]).unwrap_or(80).max(1);
            i += 2;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let text = match load_multi_text(&files, stdin, ctx) {
        Ok(s) => s,
        Err(e) => return CompatResult::err(format!("column: {}", e)),
    };
    let lines = split_lines_logical(&text);

    if table_mode {
        let mut rows: Vec<Vec<String>> = Vec::with_capacity(lines.len());
        let mut col_widths: Vec<usize> = Vec::new();
        for l in lines {
            let cells: Vec<String> = if let Some(ref sc) = sep_chars {
                l.split(|c| sc.contains(c)).map(String::from).collect()
            } else {
                l.split_whitespace().map(String::from).collect()
            };
            for (ci, cell) in cells.iter().enumerate() {
                let w = cell.chars().count();
                if ci >= col_widths.len() {
                    col_widths.push(w);
                } else if w > col_widths[ci] {
                    col_widths[ci] = w;
                }
            }
            rows.push(cells);
        }
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let mut s = String::new();
            for (ci, cell) in row.iter().enumerate() {
                if ci + 1 == row.len() {
                    s.push_str(cell);
                } else {
                    s.push_str(&pad_field(cell, col_widths[ci], true, ' '));
                    s.push_str(&out_sep);
                }
            }
            out.push(s);
        }
        CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
    } else {
        let items: Vec<&str> = lines.into_iter().filter(|l| !l.is_empty()).collect();
        if items.is_empty() {
            return CompatResult::empty_ok();
        }
        let max_w = items.iter().map(|s| s.chars().count()).max().unwrap_or(1) + 2;
        let ncols = (term_width / max_w).max(1);
        let nrows = (items.len() + ncols - 1) / ncols;
        let mut out = Vec::with_capacity(nrows);
        for r in 0..nrows {
            let mut line = String::new();
            for c in 0..ncols {
                let idx = c * nrows + r;
                if idx < items.len() {
                    if c + 1 < ncols && (c + 1) * nrows + r < items.len() {
                        line.push_str(&pad_field(items[idx], max_w, true, ' '));
                    } else {
                        line.push_str(items[idx]);
                    }
                }
            }
            out.push(line);
        }
        CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
    }
}

fn cmd_yes(args: &[String]) -> CompatResult {
    let text = if args.is_empty() {
        String::from("y")
    } else {
        args.join(" ")
    };
    let mut out = Vec::with_capacity(64);
    for _ in 0..64 {
        out.push((text.clone(), color::TEXT_PRIMARY));
    }
    CompatResult::ok(out)
}

fn cmd_seq(args: &[String]) -> CompatResult {
    let mut sep: Option<String> = None;
    let mut equal_width = false;
    let mut nums: Vec<i64> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-s" && i + 1 < args.len() {
            sep = Some(unescape_c_string(&args[i + 1], false).0);
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-s") {
            sep = Some(unescape_c_string(rest, false).0);
            i += 1;
        } else if a == "-w" {
            equal_width = true;
            i += 1;
        } else if let Some(n) = parse_i64_str(a) {
            nums.push(n);
            i += 1;
        } else {
            return CompatResult::err(format!("seq: invalid number '{}'", a));
        }
    }
    let (first, step, last) = match nums.as_slice() {
        [l] => (1i64, 1i64, *l),
        [f, l] => (*f, if *f <= *l { 1 } else { -1 }, *l),
        [f, inc, l] => (*f, *inc, *l),
        _ => return CompatResult::err("usage: seq [-w] [-s SEP] [FIRST [INCREMENT]] LAST"),
    };
    if step == 0 {
        return CompatResult::err("seq: zero increment");
    }
    let max_width = if equal_width {
        format!("{}", first).len().max(format!("{}", last).len())
    } else {
        0
    };
    let mut items = Vec::new();
    let mut cur = first;
    while items.len() < 2048 {
        if (step > 0 && cur > last) || (step < 0 && cur < last) {
            break;
        }
        let s = if equal_width {
            if cur < 0 {
                let abs_s = format!("{}", cur.unsigned_abs());
                let pad = max_width.saturating_sub(abs_s.len() + 1);
                format!("-{}{}", "0".repeat(pad), abs_s)
            } else {
                pad_field(&format!("{}", cur), max_width, false, '0')
            }
        } else {
            format!("{}", cur)
        };
        items.push(s);
        match cur.checked_add(step) {
            Some(next) => cur = next,
            None => break,
        }
    }
    if let Some(s) = sep {
        let joined = items.join(&s);
        CompatResult::ok(text_to_out(&joined, color::TEXT_PRIMARY))
    } else {
        CompatResult::ok(lines_to_out(items, color::TEXT_PRIMARY))
    }
}

fn xorshift64(state: &mut u64) -> u64 {
    let mut x = *state;
    if x == 0 {
        x = 0x9E37_79B9_7F4A_7C15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn cmd_shuf(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut head_count: Option<usize> = None;
    let mut range: Option<(i64, i64)> = None;
    let mut echo_mode = false;
    let mut repeat = false;
    let mut rest: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if !echo_mode && a == "-n" && i + 1 < args.len() {
            head_count = parse_usize_str(&args[i + 1]);
            i += 2;
        } else if !echo_mode && a.starts_with("-n") && a.len() > 2 {
            head_count = parse_usize_str(&a[2..]);
            i += 1;
        } else if !echo_mode && a == "-i" && i + 1 < args.len() {
            if let Some((lo_s, hi_s)) = args[i + 1].split_once('-') {
                if let (Some(lo), Some(hi)) = (parse_i64_str(lo_s), parse_i64_str(hi_s)) {
                    range = Some((lo, hi));
                }
            }
            i += 2;
        } else if !echo_mode && a.starts_with("-i") && a.len() > 2 {
            if let Some((lo_s, hi_s)) = a[2..].split_once('-') {
                if let (Some(lo), Some(hi)) = (parse_i64_str(lo_s), parse_i64_str(hi_s)) {
                    range = Some((lo, hi));
                }
            }
            i += 1;
        } else if !echo_mode && a == "-e" {
            echo_mode = true;
            i += 1;
        } else if !echo_mode && a == "-r" {
            repeat = true;
            i += 1;
        } else {
            rest.push(args[i].clone());
            i += 1;
        }
    }

    let mut pool: Vec<String> = if echo_mode {
        rest
    } else if let Some((lo, hi)) = range {
        if hi < lo {
            return CompatResult::err("shuf: invalid range");
        }
        let count = ((hi - lo) as usize).saturating_add(1).min(4096);
        (0..count).map(|k| format!("{}", lo + k as i64)).collect()
    } else {
        let text = match load_multi_text(&rest, stdin, ctx) {
            Ok(s) => s,
            Err(e) => return CompatResult::err(format!("shuf: {}", e)),
        };
        split_lines_logical(&text).into_iter().map(String::from).collect()
    };

    if pool.is_empty() {
        return CompatResult::empty_ok();
    }

    let mut rng = pit::ticks().wrapping_mul(0x517C_C1B7_2722_0A95) ^ cpu::rdtsc() ^ 0xA076_1D64_78BD_642F;
    if rng == 0 {
        rng = 0x1234_5678_9ABC_DEF0;
    }

    if repeat {
        let n = head_count.unwrap_or(pool.len()).min(256);
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            let idx = (xorshift64(&mut rng) as usize) % pool.len();
            out.push(pool[idx].clone());
        }
        return CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY));
    }

    // Fisher-Yates shuffle
    for k in (1..pool.len()).rev() {
        let j = (xorshift64(&mut rng) as usize) % (k + 1);
        pool.swap(k, j);
    }
    if let Some(n) = head_count {
        pool.truncate(n);
    }
    CompatResult::ok(lines_to_out(pool, color::TEXT_PRIMARY))
}

fn cmd_strings(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut min_len = 4usize;
    let mut offset_radix: Option<char> = None;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-n" && i + 1 < args.len() {
            min_len = parse_usize_str(&args[i + 1]).unwrap_or(4).max(1);
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-n") {
            min_len = parse_usize_str(rest).unwrap_or(4).max(1);
            i += 1;
        } else if a == "-t" && i + 1 < args.len() {
            offset_radix = args[i + 1].chars().next();
            i += 2;
        } else if a.starts_with('-') && a.len() > 1 && a[1..].bytes().all(|b| b.is_ascii_digit()) {
            min_len = parse_usize_str(&a[1..]).unwrap_or(4).max(1);
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let bytes = match load_multi_bytes(&files, stdin, ctx) {
        Ok(b) => b,
        Err(e) => return CompatResult::err(format!("strings: {}", e)),
    };

    let mut out = Vec::new();
    let mut run_start = 0usize;
    let mut cur = String::new();
    let flush = |cur: &mut String, start: usize, out: &mut Vec<String>| {
        if cur.len() >= min_len && out.len() < 1024 {
            let line = match offset_radix {
                Some('x') => format!("{:>7x} {}", start, cur),
                Some('d') => format!("{:>7} {}", start, cur),
                Some('o') => format!("{:>7o} {}", start, cur),
                _ => cur.clone(),
            };
            out.push(line);
        }
        cur.clear();
    };
    for (idx, &b) in bytes.iter().enumerate() {
        if (0x20..=0x7E).contains(&b) || b == b'\t' {
            if cur.is_empty() {
                run_start = idx;
            }
            cur.push(b as char);
        } else {
            flush(&mut cur, run_start, &mut out);
        }
    }
    flush(&mut cur, run_start, &mut out);
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn cmd_hexdump(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut canonical = false;
    let mut max_len = 4096usize;
    let mut skip = 0usize;
    let mut no_squeeze = false;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-C" {
            canonical = true;
            i += 1;
        } else if a == "-v" {
            no_squeeze = true;
            i += 1;
        } else if a == "-n" && i + 1 < args.len() {
            max_len = parse_size_suffix(&args[i + 1]).unwrap_or(4096).min(16384);
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-n") {
            max_len = parse_size_suffix(rest).unwrap_or(4096).min(16384);
            i += 1;
        } else if a == "-s" && i + 1 < args.len() {
            skip = parse_size_suffix(&args[i + 1]).unwrap_or(0);
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-s") {
            skip = parse_size_suffix(rest).unwrap_or(0);
            i += 1;
        } else if a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                match b {
                    b'C' => canonical = true,
                    b'v' => no_squeeze = true,
                    _ => {}
                }
            }
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let bytes = match load_multi_bytes(&files, stdin, ctx) {
        Ok(b) => b,
        Err(e) => return CompatResult::err(format!("hexdump: {}", e)),
    };
    let start = skip.min(bytes.len());
    let end = (start + max_len).min(bytes.len());
    let slice = &bytes[start..end];

    let mut out = Vec::new();
    let mut prev_chunk: Option<&[u8]> = None;
    let mut starred = false;
    let mut off = 0usize;
    while off < slice.len() {
        let chunk = &slice[off..(off + 16).min(slice.len())];
        if !no_squeeze && prev_chunk == Some(chunk) && chunk.len() == 16 {
            if !starred {
                out.push(String::from("*"));
                starred = true;
            }
            off += 16;
            continue;
        }
        starred = false;
        prev_chunk = Some(chunk);
        let addr = start + off;
        if canonical {
            let mut line = format!("{:08x}  ", addr);
            for k in 0..16 {
                if k == 8 {
                    line.push(' ');
                }
                if k < chunk.len() {
                    line.push_str(&format!("{:02x} ", chunk[k]));
                } else {
                    line.push_str("   ");
                }
            }
            line.push_str(" |");
            for &b in chunk {
                line.push(if (0x20..=0x7E).contains(&b) { b as char } else { '.' });
            }
            line.push('|');
            out.push(line);
        } else {
            let mut line = format!("{:07x}", addr);
            let mut k = 0usize;
            while k < chunk.len() {
                let lo = chunk[k] as u16;
                let hi = chunk.get(k + 1).copied().unwrap_or(0) as u16;
                line.push_str(&format!(" {:04x}", lo | (hi << 8)));
                k += 2;
            }
            out.push(line);
        }
        off += 16;
    }
    if !slice.is_empty() {
        if canonical {
            out.push(format!("{:08x}", end));
        } else {
            out.push(format!("{:07x}", end));
        }
    }
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn cmd_xxd(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut plain = false;
    let mut reverse = false;
    let mut uppercase = false;
    let mut max_len = 4096usize;
    let mut skip = 0usize;
    let mut cols: Option<usize> = None;
    let mut group = 2usize;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-p" || a == "-ps" || a == "-plain" {
            plain = true;
            i += 1;
        } else if a == "-r" || a == "-revert" {
            reverse = true;
            i += 1;
        } else if a == "-u" {
            uppercase = true;
            i += 1;
        } else if a == "-l" && i + 1 < args.len() {
            max_len = parse_size_suffix(&args[i + 1]).unwrap_or(4096).min(16384);
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-l") {
            max_len = parse_size_suffix(rest).unwrap_or(4096).min(16384);
            i += 1;
        } else if a == "-s" && i + 1 < args.len() {
            skip = parse_size_suffix(&args[i + 1]).unwrap_or(0);
            i += 2;
        } else if a == "-c" && i + 1 < args.len() {
            cols = parse_usize_str(&args[i + 1]).map(|v| v.clamp(1, 64));
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-c") {
            cols = parse_usize_str(rest).map(|v| v.clamp(1, 64));
            i += 1;
        } else if a == "-g" && i + 1 < args.len() {
            group = parse_usize_str(&args[i + 1]).unwrap_or(2).max(1);
            i += 2;
        } else if a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                match b {
                    b'p' => plain = true,
                    b'r' => reverse = true,
                    b'u' => uppercase = true,
                    _ => {}
                }
            }
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    if reverse {
        let text = match ctx.load_text_or_stdin(files.first().map(|s| s.as_str()), stdin) {
            Ok(s) => s,
            Err(e) => return CompatResult::err(format!("xxd: {}", e)),
        };
        let mut decoded = Vec::new();
        if plain {
            let mut hi: Option<u8> = None;
            for b in text.bytes() {
                if let Some(n) = hex_val(b) {
                    if let Some(h) = hi.take() {
                        decoded.push((h << 4) | n);
                    } else {
                        hi = Some(n);
                    }
                }
            }
        } else {
            for line in split_lines_logical(&text) {
                let hex_part = if let Some((_, after_colon)) = line.split_once(':') {
                    // Stop before the two-space gap preceding ASCII column
                    after_colon.split("  ").next().unwrap_or(after_colon)
                } else {
                    line
                };
                let mut hi: Option<u8> = None;
                for b in hex_part.bytes() {
                    if let Some(n) = hex_val(b) {
                        if let Some(h) = hi.take() {
                            decoded.push((h << 4) | n);
                        } else {
                            hi = Some(n);
                        }
                    }
                }
            }
        }
        if let Some(out_file) = files.get(1) {
            if let Err(e) = ctx.write_file_bytes(out_file, &decoded) {
                return CompatResult::err(format!("xxd: {}: {}", out_file, e));
            }
            return CompatResult::empty_ok();
        }
        let s = String::from_utf8_lossy(&decoded);
        return CompatResult::ok(text_to_out(&s, color::TEXT_PRIMARY));
    }

    let bytes = match ctx.load_bytes_or_stdin(files.first().map(|s| s.as_str()), stdin) {
        Ok(b) => b,
        Err(e) => return CompatResult::err(format!("xxd: {}", e)),
    };
    let start = skip.min(bytes.len());
    let end = (start + max_len).min(bytes.len());
    let slice = &bytes[start..end];

    let mut out = Vec::new();
    if plain {
        let c = cols.unwrap_or(30);
        for chunk in slice.chunks(c) {
            let mut s = String::with_capacity(chunk.len() * 2);
            for &b in chunk {
                if uppercase {
                    s.push_str(&format!("{:02X}", b));
                } else {
                    s.push_str(&format!("{:02x}", b));
                }
            }
            out.push(s);
        }
    } else {
        let c = cols.unwrap_or(16);
        let mut off = 0usize;
        while off < slice.len() {
            let chunk = &slice[off..(off + c).min(slice.len())];
            let mut line = format!("{:08x}: ", start + off);
            for k in 0..c {
                if k < chunk.len() {
                    if uppercase {
                        line.push_str(&format!("{:02X}", chunk[k]));
                    } else {
                        line.push_str(&format!("{:02x}", chunk[k]));
                    }
                } else {
                    line.push_str("  ");
                }
                if (k + 1) % group == 0 {
                    line.push(' ');
                }
            }
            line.push(' ');
            for &b in chunk {
                line.push(if (0x20..=0x7E).contains(&b) { b as char } else { '.' });
            }
            out.push(line);
            off += c;
        }
    }
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

fn cmd_od(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut addr_radix = 'o';
    let mut fmt_kind = String::from("o2");
    let mut max_len = 4096usize;
    let mut skip = 0usize;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-A" && i + 1 < args.len() {
            addr_radix = args[i + 1].chars().next().unwrap_or('o');
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-A") {
            addr_radix = rest.chars().next().unwrap_or('o');
            i += 1;
        } else if a == "-t" && i + 1 < args.len() {
            fmt_kind = args[i + 1].clone();
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-t") {
            fmt_kind = String::from(rest);
            i += 1;
        } else if a == "-N" && i + 1 < args.len() {
            max_len = parse_size_suffix(&args[i + 1]).unwrap_or(4096).min(16384);
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-N") {
            max_len = parse_size_suffix(rest).unwrap_or(4096).min(16384);
            i += 1;
        } else if a == "-j" && i + 1 < args.len() {
            skip = parse_size_suffix(&args[i + 1]).unwrap_or(0);
            i += 2;
        } else if a == "-x" {
            fmt_kind = String::from("x2");
            i += 1;
        } else if a == "-c" {
            fmt_kind = String::from("c");
            i += 1;
        } else if a == "-b" {
            fmt_kind = String::from("o1");
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let bytes = match load_multi_bytes(&files, stdin, ctx) {
        Ok(b) => b,
        Err(e) => return CompatResult::err(format!("od: {}", e)),
    };
    let start = skip.min(bytes.len());
    let end = (start + max_len).min(bytes.len());
    let slice = &bytes[start..end];

    let fmt_addr = |addr: usize| -> String {
        match addr_radix {
            'n' => String::new(),
            'x' => format!("{:07x}", addr),
            'd' => format!("{:07}", addr),
            _ => format!("{:07o}", addr),
        }
    };

    let mut out = Vec::new();
    let mut off = 0usize;
    while off < slice.len() {
        let chunk = &slice[off..(off + 16).min(slice.len())];
        let mut line = fmt_addr(start + off);
        match fmt_kind.as_str() {
            "x1" => {
                for &b in chunk {
                    line.push_str(&format!(" {:02x}", b));
                }
            }
            "x2" => {
                let mut k = 0usize;
                while k < chunk.len() {
                    let v = (chunk[k] as u16) | ((chunk.get(k + 1).copied().unwrap_or(0) as u16) << 8);
                    line.push_str(&format!(" {:04x}", v));
                    k += 2;
                }
            }
            "x4" => {
                let mut k = 0usize;
                while k < chunk.len() {
                    let mut arr = [0u8; 4];
                    for m in 0..4 {
                        arr[m] = chunk.get(k + m).copied().unwrap_or(0);
                    }
                    line.push_str(&format!(" {:08x}", u32::from_le_bytes(arr)));
                    k += 4;
                }
            }
            "d1" => {
                for &b in chunk {
                    line.push_str(&format!(" {:>3}", b as i8));
                }
            }
            "u1" => {
                for &b in chunk {
                    line.push_str(&format!(" {:>3}", b));
                }
            }
            "d4" => {
                let mut k = 0usize;
                while k < chunk.len() {
                    let mut arr = [0u8; 4];
                    for m in 0..4 {
                        arr[m] = chunk.get(k + m).copied().unwrap_or(0);
                    }
                    line.push_str(&format!(" {:>11}", i32::from_le_bytes(arr)));
                    k += 4;
                }
            }
            "o1" => {
                for &b in chunk {
                    line.push_str(&format!(" {:03o}", b));
                }
            }
            "c" => {
                for &b in chunk {
                    let repr = match b {
                        0 => String::from(" \\0"),
                        b'\n' => String::from(" \\n"),
                        b'\r' => String::from(" \\r"),
                        b'\t' => String::from(" \\t"),
                        0x20..=0x7E => format!("  {}", b as char),
                        other => format!("{:03o}", other),
                    };
                    line.push(' ');
                    line.push_str(&repr);
                }
            }
            _ => {
                let mut k = 0usize;
                while k < chunk.len() {
                    let v = (chunk[k] as u16) | ((chunk.get(k + 1).copied().unwrap_or(0) as u16) << 8);
                    line.push_str(&format!(" {:06o}", v));
                    k += 2;
                }
            }
        }
        out.push(String::from(line.trim_start()));
        off += 16;
    }
    if addr_radix != 'n' {
        out.push(fmt_addr(end));
    }
    CompatResult::ok(lines_to_out(out, color::TEXT_PRIMARY))
}

// ============================================================================
// 3. Encoding, Checksums & Pure-Integer Math
// ============================================================================

const B64_ENC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(((data.len() + 2) / 3) * 4);
    let mut i = 0usize;
    while i < data.len() {
        let b0 = data[i] as u32;
        let has1 = i + 1 < data.len();
        let has2 = i + 2 < data.len();
        let b1 = if has1 { data[i + 1] as u32 } else { 0 };
        let b2 = if has2 { data[i + 2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(B64_ENC[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_ENC[((triple >> 12) & 0x3F) as usize] as char);
        if has1 {
            out.push(B64_ENC[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if has2 {
            out.push(B64_ENC[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        i += 3;
    }
    out
}

fn b64_dec_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut clean: Vec<u8> = Vec::with_capacity(data.len());
    for &b in data {
        if b.is_ascii_whitespace() {
            continue;
        }
        clean.push(b);
    }
    if clean.is_empty() {
        return Ok(Vec::new());
    }
    if clean.len() % 4 != 0 {
        return Err("invalid base64 length");
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks(4) {
        let v0 = b64_dec_val(chunk[0]).ok_or("invalid base64 character")? as u32;
        let v1 = b64_dec_val(chunk[1]).ok_or("invalid base64 character")? as u32;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let v2 = if pad2 {
            0
        } else {
            b64_dec_val(chunk[2]).ok_or("invalid base64 character")? as u32
        };
        let v3 = if pad3 {
            0
        } else {
            b64_dec_val(chunk[3]).ok_or("invalid base64 character")? as u32
        };
        let triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
        out.push(((triple >> 16) & 0xFF) as u8);
        if !pad2 {
            out.push(((triple >> 8) & 0xFF) as u8);
        }
        if !pad3 {
            out.push((triple & 0xFF) as u8);
        }
    }
    Ok(out)
}

fn cmd_base64(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut decode = false;
    let mut wrap = 76usize;
    let mut file: Option<String> = None;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-d" || a == "-D" || a == "--decode" {
            decode = true;
            i += 1;
        } else if (a == "-w" || a == "-b") && i + 1 < args.len() {
            wrap = parse_usize_str(&args[i + 1]).unwrap_or(76);
            i += 2;
        } else if let Some(rest) = a
            .strip_prefix("-w")
            .or_else(|| a.strip_prefix("--wrap="))
            .or_else(|| a.strip_prefix("-b"))
        {
            wrap = parse_usize_str(rest).unwrap_or(76);
            i += 1;
        } else if a == "-i" && i + 1 < args.len() {
            // macOS `base64 -i infile`
            file = Some(args[i + 1].clone());
            i += 2;
        } else if !a.starts_with('-') || a == "-" {
            file = Some(args[i].clone());
            i += 1;
        } else {
            i += 1;
        }
    }

    let bytes = match ctx.load_bytes_or_stdin(file.as_deref(), stdin) {
        Ok(b) => b,
        Err(e) => return CompatResult::err(format!("base64: {}", e)),
    };
    if decode {
        match base64_decode(&bytes) {
            Ok(dec) => {
                let s = String::from_utf8_lossy(&dec);
                CompatResult::ok(text_to_out(&s, color::TEXT_PRIMARY))
            }
            Err(e) => CompatResult::err(format!("base64: {}", e)),
        }
    } else {
        let enc = base64_encode(&bytes);
        if wrap == 0 || enc.len() <= wrap {
            CompatResult::ok_line(enc, color::TEXT_PRIMARY)
        } else {
            let mut out = Vec::new();
            let mut pos = 0usize;
            while pos < enc.len() {
                let end = (pos + wrap).min(enc.len());
                out.push((String::from(&enc[pos..end]), color::TEXT_PRIMARY));
                pos = end;
            }
            CompatResult::ok(out)
        }
    }
}

// ----------------------------------------------------------------------------
// RFC 1321 Pure-Rust MD5 + SHA-1 / SHA-256 / SHA-512 / shasum + CRC-32 / cksum
// ----------------------------------------------------------------------------

const MD5_S: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
    5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
    4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
    6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee,
    0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
    0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be,
    0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
    0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa,
    0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
    0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
    0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
    0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c,
    0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
    0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05,
    0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
    0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
    0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
    0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1,
    0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

fn md5_digest(data: &[u8]) -> [u8; 16] {
    let mut a0: u32 = 0x6745_2301;
    let mut b0: u32 = 0xEFCD_AB89;
    let mut c0: u32 = 0x98BA_DCFE;
    let mut d0: u32 = 0x1032_5476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    for block in padded.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a
                .wrapping_add(f)
                .wrapping_add(MD5_K[i])
                .wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(MD5_S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

#[derive(Clone, Copy)]
enum HashAlg {
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl HashAlg {
    fn hex(self, data: &[u8]) -> String {
        match self {
            Self::Md5 => bytes_to_hex_lower(&md5_digest(data)),
            Self::Sha1 => bytes_to_hex_lower(&wifi::sha1(data)),
            Self::Sha256 => sha256::hex(data),
            Self::Sha512 => sha512::hex_of(&sha512::digest(data)),
        }
    }
}

fn check_hash_manifest(
    prog: &str,
    default_alg: HashAlg,
    auto_alg: bool,
    manifest: &str,
    ctx: &ShellContext<'_>,
) -> CompatResult {
    let mut out: ShellOut = Vec::new();
    let mut failures = 0usize;
    for line in split_lines_logical(manifest) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((expected_raw, rest)) = trimmed.split_once(|c: char| c.is_ascii_whitespace()) else {
            continue;
        };
        let expected = expected_raw.trim().to_ascii_lowercase();
        let fname = rest.trim_start().trim_start_matches('*');
        let alg = if auto_alg {
            match expected.len() {
                32 => HashAlg::Md5,
                40 => HashAlg::Sha1,
                64 => HashAlg::Sha256,
                128 => HashAlg::Sha512,
                _ => default_alg,
            }
        } else {
            default_alg
        };
        match ctx.read_file_bytes(fname) {
            Some(bytes) => {
                let actual = alg.hex(&bytes);
                if actual == expected {
                    out.push((format!("{}: OK", fname), color::TERM_GREEN));
                } else {
                    out.push((format!("{}: FAILED", fname), color::DOT_RED));
                    failures += 1;
                }
            }
            None => {
                out.push((format!("{}: {}: No such file", prog, fname), color::DOT_RED));
                failures += 1;
            }
        }
    }
    if failures > 0 {
        out.push((
            format!("{}: WARNING: {} computed checksum(s) did NOT match", prog, failures),
            color::DOT_RED,
        ));
    }
    CompatResult {
        lines: out,
        exit_code: if failures == 0 { 0 } else { 1 },
        action: crate::shell::ShellAction::None,
    }
}

fn cmd_hash_sum(
    prog: &str,
    alg: HashAlg,
    args: &[String],
    stdin: Option<&str>,
    ctx: &ShellContext<'_>,
) -> CompatResult {
    let mut check = false;
    let mut files: Vec<String> = Vec::new();
    for a in args {
        if a == "-c" || a == "--check" {
            check = true;
        } else if a == "-b" || a == "-t" || a == "--binary" || a == "--text" {
            // accepted
        } else {
            files.push(a.clone());
        }
    }
    if check {
        let manifest = match load_multi_text(&files, stdin, ctx) {
            Ok(s) => s,
            Err(e) => return CompatResult::err(format!("{}: {}", prog, e)),
        };
        return check_hash_manifest(prog, alg, false, &manifest, ctx);
    }
    if files.is_empty() {
        let digest = alg.hex(stdin.unwrap_or("").as_bytes());
        return CompatResult::ok_line(format!("{}  -", digest), color::TEXT_PRIMARY);
    }
    let mut out: ShellOut = Vec::new();
    for f in &files {
        let bytes = match ctx.load_bytes_or_stdin(Some(f.as_str()), stdin) {
            Ok(b) => b,
            Err(e) => return CompatResult::err(format!("{}: {}: {}", prog, f, e)),
        };
        out.push((format!("{}  {}", alg.hex(&bytes), f), color::TEXT_PRIMARY));
    }
    CompatResult::ok(out)
}

fn cmd_md5_macos(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut quiet = false;
    let mut reverse = false;
    let mut strings_to_hash: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-q" {
            quiet = true;
            i += 1;
        } else if a == "-r" {
            reverse = true;
            i += 1;
        } else if a == "-s" && i + 1 < args.len() {
            strings_to_hash.push(args[i + 1].clone());
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-s") {
            strings_to_hash.push(String::from(rest));
            i += 1;
        } else if a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                match b {
                    b'q' => quiet = true,
                    b'r' => reverse = true,
                    _ => {}
                }
            }
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let mut out: ShellOut = Vec::new();
    for s in &strings_to_hash {
        let hex = bytes_to_hex_lower(&md5_digest(s.as_bytes()));
        let line = if quiet {
            hex
        } else if reverse {
            format!("{} \"{}\"", hex, s)
        } else {
            format!("MD5 (\"{}\") = {}", s, hex)
        };
        out.push((line, color::TEXT_PRIMARY));
    }
    for f in &files {
        let Some(bytes) = ctx.read_file_bytes(f) else {
            return CompatResult::err(format!("md5: {}: No such file or directory", f));
        };
        let hex = bytes_to_hex_lower(&md5_digest(&bytes));
        let line = if quiet {
            hex
        } else if reverse {
            format!("{} {}", hex, f)
        } else {
            format!("MD5 ({}) = {}", f, hex)
        };
        out.push((line, color::TEXT_PRIMARY));
    }
    if strings_to_hash.is_empty() && files.is_empty() {
        let hex = bytes_to_hex_lower(&md5_digest(stdin.unwrap_or("").as_bytes()));
        out.push((hex, color::TEXT_PRIMARY));
    }
    CompatResult::ok(out)
}

fn cmd_shasum(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut alg = HashAlg::Sha1;
    let mut explicit_alg = false;
    let mut check = false;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-a" && i + 1 < args.len() {
            explicit_alg = true;
            alg = match args[i + 1].as_str() {
                "1" => HashAlg::Sha1,
                "256" => HashAlg::Sha256,
                "512" => HashAlg::Sha512,
                other => return CompatResult::err(format!("shasum: unsupported algorithm {}", other)),
            };
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-a") {
            explicit_alg = true;
            alg = match rest {
                "1" => HashAlg::Sha1,
                "256" => HashAlg::Sha256,
                "512" => HashAlg::Sha512,
                other => return CompatResult::err(format!("shasum: unsupported algorithm {}", other)),
            };
            i += 1;
        } else if a == "-c" || a == "--check" {
            check = true;
            i += 1;
        } else if a == "-b" || a == "-t" || a == "-U" {
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    if check {
        let manifest = match load_multi_text(&files, stdin, ctx) {
            Ok(s) => s,
            Err(e) => return CompatResult::err(format!("shasum: {}", e)),
        };
        return check_hash_manifest("shasum", alg, !explicit_alg, &manifest, ctx);
    }
    if files.is_empty() {
        let hex = alg.hex(stdin.unwrap_or("").as_bytes());
        return CompatResult::ok_line(format!("{}  -", hex), color::TEXT_PRIMARY);
    }
    let mut out: ShellOut = Vec::new();
    for f in &files {
        let bytes = match ctx.load_bytes_or_stdin(Some(f.as_str()), stdin) {
            Ok(b) => b,
            Err(e) => return CompatResult::err(format!("shasum: {}: {}", f, e)),
        };
        out.push((format!("{}  {}", alg.hex(&bytes), f), color::TEXT_PRIMARY));
    }
    CompatResult::ok(out)
}

/// POSIX IEEE 802.3 CRC-32 (`cksum`: MSB-first polynomial 0x04C11DB7 + byte length octets + invert).
fn posix_cksum_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0;
    let feed = |crc: &mut u32, byte: u8| {
        *crc ^= (byte as u32) << 24;
        for _ in 0..8 {
            if (*crc & 0x8000_0000) != 0 {
                *crc = (*crc << 1) ^ 0x04C1_1DB7;
            } else {
                *crc <<= 1;
            }
        }
    };
    for &b in data {
        feed(&mut crc, b);
    }
    let mut len = data.len() as u64;
    while len > 0 {
        feed(&mut crc, (len & 0xFF) as u8);
        len >>= 8;
    }
    !crc
}

/// Standard reflected IEEE CRC-32 (RFC 1952 gzip & PKZIP, polynomial 0xEDB88320).
fn ieee_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn cmd_cksum(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let files: Vec<String> = args.iter().filter(|a| !a.starts_with('-') || a.as_str() == "-").cloned().collect();
    if files.is_empty() {
        let bytes = stdin.unwrap_or("").as_bytes();
        let crc = posix_cksum_crc32(bytes);
        return CompatResult::ok_line(format!("{} {}", crc, bytes.len()), color::TEXT_PRIMARY);
    }
    let mut out: ShellOut = Vec::new();
    for f in &files {
        let bytes = match ctx.load_bytes_or_stdin(Some(f.as_str()), stdin) {
            Ok(b) => b,
            Err(e) => return CompatResult::err(format!("cksum: {}: {}", f, e)),
        };
        let crc = posix_cksum_crc32(&bytes);
        out.push((format!("{} {} {}", crc, bytes.len(), f), color::TEXT_PRIMARY));
    }
    CompatResult::ok(out)
}

// ----------------------------------------------------------------------------
// expr (Full POSIX Precedence Parser)
// ----------------------------------------------------------------------------

struct ExprParser<'a> {
    args: &'a [String],
    pos: usize,
}

impl<'a> ExprParser<'a> {
    fn peek(&self) -> Option<&str> {
        self.args.get(self.pos).map(|s| s.as_str())
    }

    fn is_truthy(val: &str) -> bool {
        if val.is_empty() {
            return false;
        }
        if let Ok(n) = val.parse::<i128>() {
            n != 0
        } else {
            true
        }
    }

    fn parse_or(&mut self) -> Result<String, &'static str> {
        let mut lhs = self.parse_and()?;
        while self.peek() == Some("|") {
            self.pos += 1;
            let rhs = self.parse_and()?;
            if !Self::is_truthy(&lhs) {
                lhs = rhs;
            }
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<String, &'static str> {
        let mut lhs = self.parse_rel()?;
        while self.peek() == Some("&") {
            self.pos += 1;
            let rhs = self.parse_rel()?;
            if !Self::is_truthy(&lhs) || !Self::is_truthy(&rhs) {
                lhs = String::from("0");
            }
        }
        Ok(lhs)
    }

    fn parse_rel(&mut self) -> Result<String, &'static str> {
        let mut lhs = self.parse_add()?;
        while let Some(op @ ("=" | "==" | "!=" | "<" | "<=" | ">" | ">=")) = self.peek() {
            let op_s = String::from(op);
            self.pos += 1;
            let rhs = self.parse_add()?;
            let ord = match (lhs.parse::<i128>(), rhs.parse::<i128>()) {
                (Ok(a), Ok(b)) => a.cmp(&b),
                _ => lhs.cmp(&rhs),
            };
            let ok = match op_s.as_str() {
                "=" | "==" => ord == core::cmp::Ordering::Equal,
                "!=" => ord != core::cmp::Ordering::Equal,
                "<" => ord == core::cmp::Ordering::Less,
                "<=" => ord != core::cmp::Ordering::Greater,
                ">" => ord == core::cmp::Ordering::Greater,
                ">=" => ord != core::cmp::Ordering::Less,
                _ => false,
            };
            lhs = String::from(if ok { "1" } else { "0" });
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<String, &'static str> {
        let mut lhs = self.parse_mul()?;
        while let Some(op @ ("+" | "-")) = self.peek() {
            let is_add = op == "+";
            self.pos += 1;
            let rhs = self.parse_mul()?;
            let a = lhs.parse::<i128>().map_err(|_| "non-integer argument")?;
            let b = rhs.parse::<i128>().map_err(|_| "non-integer argument")?;
            let res = if is_add {
                a.saturating_add(b)
            } else {
                a.saturating_sub(b)
            };
            lhs = format!("{}", res);
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<String, &'static str> {
        let mut lhs = self.parse_colon()?;
        while let Some(op @ ("*" | "/" | "%")) = self.peek() {
            let kind = op.as_bytes()[0];
            self.pos += 1;
            let rhs = self.parse_colon()?;
            let a = lhs.parse::<i128>().map_err(|_| "non-integer argument")?;
            let b = rhs.parse::<i128>().map_err(|_| "non-integer argument")?;
            let res = match kind {
                b'*' => a.saturating_mul(b),
                b'/' => {
                    if b == 0 {
                        return Err("division by zero");
                    }
                    a.wrapping_div(b)
                }
                b'%' => {
                    if b == 0 {
                        return Err("division by zero");
                    }
                    a.wrapping_rem(b)
                }
                _ => 0,
            };
            lhs = format!("{}", res);
        }
        Ok(lhs)
    }

    fn parse_colon(&mut self) -> Result<String, &'static str> {
        let mut lhs = self.parse_primary()?;
        while self.peek() == Some(":") {
            self.pos += 1;
            let pat = self.parse_primary()?;
            lhs = expr_regex_match(&lhs, &pat)?;
        }
        Ok(lhs)
    }

    fn parse_primary(&mut self) -> Result<String, &'static str> {
        let tok = self.peek().ok_or("syntax error: unexpected end")?;
        match tok {
            "(" => {
                self.pos += 1;
                let v = self.parse_or()?;
                if self.peek() != Some(")") {
                    return Err("syntax error: missing ')'");
                }
                self.pos += 1;
                Ok(v)
            }
            "length" => {
                self.pos += 1;
                let s = self.parse_primary()?;
                Ok(format!("{}", s.chars().count()))
            }
            "substr" => {
                self.pos += 1;
                let s = self.parse_primary()?;
                let pos_s = self.parse_primary()?;
                let len_s = self.parse_primary()?;
                let pos1 = pos_s.parse::<i64>().map_err(|_| "non-integer position")?;
                let len = len_s.parse::<i64>().map_err(|_| "non-integer length")?;
                if pos1 <= 0 || len <= 0 {
                    return Ok(String::new());
                }
                let chars: Vec<char> = s.chars().collect();
                let start = (pos1 - 1) as usize;
                if start >= chars.len() {
                    return Ok(String::new());
                }
                let end = (start + len as usize).min(chars.len());
                Ok(chars[start..end].iter().collect())
            }
            "index" => {
                self.pos += 1;
                let s = self.parse_primary()?;
                let chars_set = self.parse_primary()?;
                for (i, c) in s.chars().enumerate() {
                    if chars_set.contains(c) {
                        return Ok(format!("{}", i + 1));
                    }
                }
                Ok(String::from("0"))
            }
            "match" => {
                self.pos += 1;
                let s = self.parse_primary()?;
                let pat = self.parse_primary()?;
                expr_regex_match(&s, &pat)
            }
            other => {
                let s = String::from(other);
                self.pos += 1;
                Ok(s)
            }
        }
    }
}

fn expr_regex_match(text: &str, pat: &str) -> Result<String, &'static str> {
    let anchored = if pat.starts_with('^') {
        String::from(pat)
    } else {
        format!("^{}", pat)
    };
    let re = Regex::compile(&anchored, false)?;
    let chars: Vec<char> = text.chars().collect();
    if let Some(m) = re.find_at(&chars, 0) {
        if re.groups > 0 {
            if let Some(Some((s, e))) = m.captures.get(1) {
                Ok(char_slice_to_string(&chars, *s, *e))
            } else {
                Ok(String::new())
            }
        } else {
            Ok(format!("{}", m.end_char - m.start_char))
        }
    } else if re.groups > 0 {
        Ok(String::new())
    } else {
        Ok(String::from("0"))
    }
}

fn cmd_expr(args: &[String]) -> CompatResult {
    if args.is_empty() {
        return CompatResult::err_code("usage: expr EXPRESSION", 2);
    }
    let mut p = ExprParser { args, pos: 0 };
    match p.parse_or() {
        Ok(val) => {
            if p.pos < args.len() {
                return CompatResult::err_code("expr: syntax error: trailing tokens", 2);
            }
            let truthy = ExprParser::is_truthy(&val);
            CompatResult {
                lines: vec![(val, color::TEXT_PRIMARY)],
                exit_code: if truthy { 0 } else { 1 },
                action: crate::shell::ShellAction::None,
            }
        }
        Err(e) => CompatResult::err_code(format!("expr: {}", e), 2),
    }
}

// ----------------------------------------------------------------------------
// bc (Pure-Integer i128 Fixed-Point Arbitrary-Scale Calculator — ZERO floats)
// ----------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct BcDec {
    val: i128,
    scale: u32,
}

fn pow10_u128(exp: u32) -> Option<u128> {
    let mut res = 1u128;
    for _ in 0..exp {
        res = res.checked_mul(10)?;
    }
    Some(res)
}

impl BcDec {
    fn from_int(n: i128) -> Self {
        Self { val: n, scale: 0 }
    }

    fn rescale(self, new_scale: u32) -> Self {
        if self.scale == new_scale {
            return self;
        }
        if new_scale > self.scale {
            let diff = new_scale - self.scale;
            if let Some(mult) = pow10_u128(diff).and_then(|m| i128::try_from(m).ok()) {
                if let Some(v) = self.val.checked_mul(mult) {
                    return Self {
                        val: v,
                        scale: new_scale,
                    };
                }
            }
            self
        } else {
            let diff = self.scale - new_scale;
            if let Some(div) = pow10_u128(diff).and_then(|m| i128::try_from(m).ok()) {
                Self {
                    val: self.val / div,
                    scale: new_scale,
                }
            } else {
                Self {
                    val: 0,
                    scale: new_scale,
                }
            }
        }
    }

    fn add(self, other: Self) -> Self {
        let sc = self.scale.max(other.scale);
        let a = self.rescale(sc);
        let b = other.rescale(sc);
        Self {
            val: a.val.saturating_add(b.val),
            scale: sc,
        }
    }

    fn sub(self, other: Self) -> Self {
        let sc = self.scale.max(other.scale);
        let a = self.rescale(sc);
        let b = other.rescale(sc);
        Self {
            val: a.val.saturating_sub(b.val),
            scale: sc,
        }
    }

    fn mul(self, other: Self, global_scale: u32) -> Self {
        let target_sc = (self.scale + other.scale).min(global_scale.max(self.scale.max(other.scale)));
        let raw_sc = self.scale + other.scale;
        let sign = (self.val < 0) ^ (other.val < 0);
        let ua = self.val.unsigned_abs();
        let ub = other.val.unsigned_abs();
        let prod = ua.saturating_mul(ub);
        let reduced = if raw_sc > target_sc {
            if let Some(div) = pow10_u128(raw_sc - target_sc) {
                prod / div
            } else {
                0
            }
        } else {
            prod
        };
        let mag = i128::try_from(reduced).unwrap_or(i128::MAX);
        Self {
            val: if sign { -mag } else { mag },
            scale: target_sc,
        }
    }

    /// Overflow-safe digit-by-digit long division producing exact `target_scale` fractional digits.
    fn div(self, other: Self, target_scale: u32) -> Result<Self, &'static str> {
        if other.val == 0 {
            return Err("bc: division by zero");
        }
        let sign = (self.val < 0) ^ (other.val < 0);
        let mut num = self.val.unsigned_abs();
        let den = other.val.unsigned_abs();
        let shift = (target_scale as i32) + (other.scale as i32) - (self.scale as i32);

        let q = if shift < 0 {
            if let Some(d10) = pow10_u128((-shift) as u32) {
                num /= d10;
                num / den
            } else {
                0
            }
        } else {
            let mut q_acc = num / den;
            let mut rem = num % den;
            for _ in 0..shift {
                rem = rem.saturating_mul(10);
                let digit = rem / den;
                rem %= den;
                q_acc = q_acc.saturating_mul(10).saturating_add(digit);
            }
            q_acc
        };
        let mag = i128::try_from(q).unwrap_or(i128::MAX);
        Ok(Self {
            val: if sign { -mag } else { mag },
            scale: target_scale,
        })
    }

    fn rem(self, other: Self, global_scale: u32) -> Result<Self, &'static str> {
        let q = self.div(other, global_scale)?;
        let prod = q.mul(other, global_scale);
        Ok(self.sub(prod))
    }

    fn pow(self, exp: i128, global_scale: u32) -> Result<Self, &'static str> {
        if exp == 0 {
            return Ok(Self::from_int(1));
        }
        let neg_exp = exp < 0;
        let e_abs = exp.unsigned_abs().min(64);
        let mut acc = Self::from_int(1);
        let mut base = self;
        let mut e = e_abs;
        let work_sc = global_scale.max(self.scale);
        while e > 0 {
            if (e & 1) == 1 {
                acc = acc.mul(base, work_sc);
            }
            e >>= 1;
            if e > 0 {
                base = base.mul(base, work_sc);
            }
        }
        if neg_exp {
            Self::from_int(1).div(acc, global_scale)
        } else {
            Ok(acc)
        }
    }

    fn sqrt(self, global_scale: u32) -> Result<Self, &'static str> {
        if self.val < 0 {
            return Err("bc: square root of negative number");
        }
        let target_sc = global_scale.max(self.scale).min(12);
        // Compute integer sqrt of `self * 10^(2 * target_sc)`
        let needed_shift = (2 * target_sc) as i32 - self.scale as i32;
        let scaled = if needed_shift >= 0 {
            let Some(m) = pow10_u128(needed_shift as u32) else {
                return Err("bc: sqrt overflow");
            };
            self.val.unsigned_abs().checked_mul(m).ok_or("bc: sqrt overflow")?
        } else if let Some(d) = pow10_u128((-needed_shift) as u32) {
            self.val.unsigned_abs() / d
        } else {
            0
        };
        if scaled == 0 {
            return Ok(Self {
                val: 0,
                scale: target_sc,
            });
        }
        // Pure-integer Newton's method for isqrt(u128)
        let mut x = 1u128 << ((128 - scaled.leading_zeros() + 1) / 2);
        loop {
            let next = (x + scaled / x) / 2;
            if next >= x {
                break;
            }
            x = next;
        }
        Ok(Self {
            val: x as i128,
            scale: target_sc,
        })
    }

    fn cmp_dec(self, other: Self) -> core::cmp::Ordering {
        let sc = self.scale.max(other.scale);
        self.rescale(sc).val.cmp(&other.rescale(sc).val)
    }

    fn format_base(self, obase: u32) -> String {
        if obase == 10 || self.scale > 0 {
            let neg = self.val < 0;
            let mag = self.val.unsigned_abs();
            if self.scale == 0 {
                return if neg {
                    format!("-{}", mag)
                } else {
                    format!("{}", mag)
                };
            }
            let div = pow10_u128(self.scale).unwrap_or(1);
            let whole = mag / div;
            let frac = mag % div;
            let frac_s = format!("{}", frac);
            let pad = (self.scale as usize).saturating_sub(frac_s.len());
            if neg {
                format!("-{}.{}{}", whole, "0".repeat(pad), frac_s)
            } else {
                format!("{}.{}{}", whole, "0".repeat(pad), frac_s)
            }
        } else {
            let neg = self.val < 0;
            let mut mag = self.val.unsigned_abs();
            let base = (obase.clamp(2, 16)) as u128;
            if mag == 0 {
                return String::from("0");
            }
            const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
            let mut chars = Vec::new();
            while mag > 0 {
                chars.push(DIGITS[(mag % base) as usize] as char);
                mag /= base;
            }
            chars.reverse();
            let s: String = chars.into_iter().collect();
            if neg {
                format!("-{}", s)
            } else {
                s
            }
        }
    }
}

#[derive(Clone, Debug)]
enum BcTok {
    Num(String),
    Ident(String),
    Str(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
    Eq,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    EqEq,
    BangEq,
    Lt,
    Le,
    Gt,
    Ge,
    AndAnd,
    OrOr,
    Bang,
    Semi,
    Newline,
}

fn lex_bc(src: &str) -> Result<Vec<BcTok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut toks = Vec::new();
    while i < chars.len() {
        let c = chars[i];
        if c == ' ' || c == '\t' || c == '\r' {
            i += 1;
            continue;
        }
        if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if c == '\n' {
            toks.push(BcTok::Newline);
            i += 1;
            continue;
        }
        if c == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                s.push(chars[i]);
                i += 1;
            }
            if i < chars.len() {
                i += 1;
            }
            toks.push(BcTok::Str(s));
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && chars.get(i + 1).is_some_and(|n| n.is_ascii_digit())) {
            let mut s = String::new();
            while i < chars.len()
                && (chars[i].is_ascii_digit()
                    || chars[i] == '.'
                    || ('A'..='F').contains(&chars[i]))
            {
                s.push(chars[i]);
                i += 1;
            }
            toks.push(BcTok::Num(s));
            continue;
        }
        if c.is_ascii_lowercase() || c == '_' || c == '.' {
            if c == '.' {
                toks.push(BcTok::Ident(String::from("last")));
                i += 1;
                continue;
            }
            let mut id = String::new();
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                id.push(chars[i]);
                i += 1;
            }
            toks.push(BcTok::Ident(id));
            continue;
        }
        let next = chars.get(i + 1).copied();
        let tok = match (c, next) {
            ('=', Some('=')) => {
                i += 2;
                BcTok::EqEq
            }
            ('!', Some('=')) => {
                i += 2;
                BcTok::BangEq
            }
            ('<', Some('=')) => {
                i += 2;
                BcTok::Le
            }
            ('>', Some('=')) => {
                i += 2;
                BcTok::Ge
            }
            ('+', Some('=')) => {
                i += 2;
                BcTok::PlusEq
            }
            ('-', Some('=')) => {
                i += 2;
                BcTok::MinusEq
            }
            ('*', Some('=')) => {
                i += 2;
                BcTok::StarEq
            }
            ('/', Some('=')) => {
                i += 2;
                BcTok::SlashEq
            }
            ('&', Some('&')) => {
                i += 2;
                BcTok::AndAnd
            }
            ('|', Some('|')) => {
                i += 2;
                BcTok::OrOr
            }
            ('+', _) => {
                i += 1;
                BcTok::Plus
            }
            ('-', _) => {
                i += 1;
                BcTok::Minus
            }
            ('*', _) => {
                i += 1;
                BcTok::Star
            }
            ('/', _) => {
                i += 1;
                BcTok::Slash
            }
            ('%', _) => {
                i += 1;
                BcTok::Percent
            }
            ('^', _) => {
                i += 1;
                BcTok::Caret
            }
            ('(', _) => {
                i += 1;
                BcTok::LParen
            }
            (')', _) => {
                i += 1;
                BcTok::RParen
            }
            ('=', _) => {
                i += 1;
                BcTok::Eq
            }
            ('<', _) => {
                i += 1;
                BcTok::Lt
            }
            ('>', _) => {
                i += 1;
                BcTok::Gt
            }
            ('!', _) => {
                i += 1;
                BcTok::Bang
            }
            (';', _) => {
                i += 1;
                BcTok::Semi
            }
            (other, _) => return Err(format!("bc: unexpected character '{}'", other)),
        };
        toks.push(tok);
    }
    Ok(toks)
}

struct BcEval {
    toks: Vec<BcTok>,
    pos: usize,
    scale: u32,
    ibase: u32,
    obase: u32,
    last: BcDec,
    vars: BTreeMap<String, BcDec>,
    out: Vec<String>,
}

impl BcEval {
    fn peek(&self) -> Option<&BcTok> {
        self.toks.get(self.pos)
    }

    fn parse_bc_num(&self, s: &str) -> Result<BcDec, String> {
        if self.ibase != 10 && !s.contains('.') {
            let base = self.ibase.clamp(2, 16);
            let mut acc = 0i128;
            for b in s.bytes() {
                let d = match b {
                    b'0'..=b'9' => (b - b'0') as u32,
                    b'A'..=b'F' => (b - b'A' + 10) as u32,
                    _ => return Err(format!("bc: invalid digit in '{}'", s)),
                };
                acc = acc.saturating_mul(base as i128).saturating_add(d as i128);
            }
            return Ok(BcDec::from_int(acc));
        }
        if let Some((whole_s, frac_s)) = s.split_once('.') {
            let whole: i128 = if whole_s.is_empty() {
                0
            } else {
                whole_s
                    .parse::<i128>()
                    .map_err(|_| format!("bc: invalid number '{}'", s))?
            };
            let sc = frac_s.len() as u32;
            let frac: i128 = if frac_s.is_empty() {
                0
            } else {
                frac_s
                    .parse::<i128>()
                    .map_err(|_| format!("bc: invalid number '{}'", s))?
            };
            let mult = pow10_u128(sc).and_then(|m| i128::try_from(m).ok()).unwrap_or(1);
            Ok(BcDec {
                val: whole.saturating_mul(mult).saturating_add(frac),
                scale: sc,
            })
        } else {
            let v = s
                .parse::<i128>()
                .map_err(|_| format!("bc: invalid number '{}'", s))?;
            Ok(BcDec::from_int(v))
        }
    }

    fn get_var(&self, name: &str) -> BcDec {
        match name {
            "scale" => BcDec::from_int(self.scale as i128),
            "ibase" => BcDec::from_int(self.ibase as i128),
            "obase" => BcDec::from_int(self.obase as i128),
            "last" => self.last,
            _ => self.vars.get(name).copied().unwrap_or(BcDec::from_int(0)),
        }
    }

    fn set_var(&mut self, name: &str, val: BcDec) {
        let int_v = val.rescale(0).val;
        match name {
            "scale" => self.scale = int_v.clamp(0, 20) as u32,
            "ibase" => self.ibase = int_v.clamp(2, 16) as u32,
            "obase" => self.obase = int_v.clamp(2, 16) as u32,
            "last" => self.last = val,
            _ => {
                self.vars.insert(String::from(name), val);
            }
        }
    }

    fn run(&mut self) -> Result<(), String> {
        while self.pos < self.toks.len() {
            while matches!(self.peek(), Some(BcTok::Semi | BcTok::Newline)) {
                self.pos += 1;
            }
            if self.pos >= self.toks.len() {
                break;
            }
            if let Some(BcTok::Ident(id)) = self.peek().cloned() {
                if id == "quit" {
                    break;
                }
                if id == "print" {
                    self.pos += 1;
                    let v = self.eval_expr()?.0;
                    self.out.push(v.format_base(self.obase));
                    continue;
                }
            }
            if let Some(BcTok::Str(s)) = self.peek().cloned() {
                self.pos += 1;
                self.out.push(s);
                continue;
            }
            let (val, was_assign) = self.eval_expr()?;
            self.last = val;
            if !was_assign {
                self.out.push(val.format_base(self.obase));
            }
        }
        Ok(())
    }

    fn eval_expr(&mut self) -> Result<(BcDec, bool), String> {
        if let Some(BcTok::Ident(name)) = self.peek().cloned() {
            if matches!(
                self.toks.get(self.pos + 1),
                Some(BcTok::Eq | BcTok::PlusEq | BcTok::MinusEq | BcTok::StarEq | BcTok::SlashEq)
            ) {
                let op = self.toks[self.pos + 1].clone();
                self.pos += 2;
                let (rhs, _) = self.eval_expr()?;
                let cur = self.get_var(&name);
                let new_v = match op {
                    BcTok::Eq => rhs,
                    BcTok::PlusEq => cur.add(rhs),
                    BcTok::MinusEq => cur.sub(rhs),
                    BcTok::StarEq => cur.mul(rhs, self.scale),
                    BcTok::SlashEq => cur.div(rhs, self.scale).map_err(String::from)?,
                    _ => rhs,
                };
                self.set_var(&name, new_v);
                return Ok((new_v, true));
            }
        }
        let v = self.eval_or()?;
        Ok((v, false))
    }

    fn eval_or(&mut self) -> Result<BcDec, String> {
        let mut lhs = self.eval_and()?;
        while matches!(self.peek(), Some(BcTok::OrOr)) {
            self.pos += 1;
            let rhs = self.eval_and()?;
            lhs = BcDec::from_int(if lhs.val != 0 || rhs.val != 0 { 1 } else { 0 });
        }
        Ok(lhs)
    }

    fn eval_and(&mut self) -> Result<BcDec, String> {
        let mut lhs = self.eval_rel()?;
        while matches!(self.peek(), Some(BcTok::AndAnd)) {
            self.pos += 1;
            let rhs = self.eval_rel()?;
            lhs = BcDec::from_int(if lhs.val != 0 && rhs.val != 0 { 1 } else { 0 });
        }
        Ok(lhs)
    }

    fn eval_rel(&mut self) -> Result<BcDec, String> {
        let mut lhs = self.eval_add()?;
        loop {
            let op = match self.peek() {
                Some(BcTok::EqEq) => 1,
                Some(BcTok::BangEq) => 2,
                Some(BcTok::Lt) => 3,
                Some(BcTok::Le) => 4,
                Some(BcTok::Gt) => 5,
                Some(BcTok::Ge) => 6,
                _ => break,
            };
            self.pos += 1;
            let rhs = self.eval_add()?;
            let ord = lhs.cmp_dec(rhs);
            let ok = match op {
                1 => ord == core::cmp::Ordering::Equal,
                2 => ord != core::cmp::Ordering::Equal,
                3 => ord == core::cmp::Ordering::Less,
                4 => ord != core::cmp::Ordering::Greater,
                5 => ord == core::cmp::Ordering::Greater,
                _ => ord != core::cmp::Ordering::Less,
            };
            lhs = BcDec::from_int(if ok { 1 } else { 0 });
        }
        Ok(lhs)
    }

    fn eval_add(&mut self) -> Result<BcDec, String> {
        let mut lhs = self.eval_mul()?;
        loop {
            match self.peek() {
                Some(BcTok::Plus) => {
                    self.pos += 1;
                    let rhs = self.eval_mul()?;
                    lhs = lhs.add(rhs);
                }
                Some(BcTok::Minus) => {
                    self.pos += 1;
                    let rhs = self.eval_mul()?;
                    lhs = lhs.sub(rhs);
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn eval_mul(&mut self) -> Result<BcDec, String> {
        let mut lhs = self.eval_unary()?;
        loop {
            match self.peek() {
                Some(BcTok::Star) => {
                    self.pos += 1;
                    let rhs = self.eval_unary()?;
                    lhs = lhs.mul(rhs, self.scale);
                }
                Some(BcTok::Slash) => {
                    self.pos += 1;
                    let rhs = self.eval_unary()?;
                    lhs = lhs.div(rhs, self.scale).map_err(String::from)?;
                }
                Some(BcTok::Percent) => {
                    self.pos += 1;
                    let rhs = self.eval_unary()?;
                    lhs = lhs.rem(rhs, self.scale).map_err(String::from)?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn eval_unary(&mut self) -> Result<BcDec, String> {
        match self.peek() {
            Some(BcTok::Minus) => {
                self.pos += 1;
                let v = self.eval_unary()?;
                Ok(BcDec {
                    val: v.val.saturating_neg(),
                    scale: v.scale,
                })
            }
            Some(BcTok::Plus) => {
                self.pos += 1;
                self.eval_unary()
            }
            Some(BcTok::Bang) => {
                self.pos += 1;
                let v = self.eval_unary()?;
                Ok(BcDec::from_int(if v.val == 0 { 1 } else { 0 }))
            }
            _ => self.eval_power(),
        }
    }

    fn eval_power(&mut self) -> Result<BcDec, String> {
        let lhs = self.eval_primary()?;
        if matches!(self.peek(), Some(BcTok::Caret)) {
            self.pos += 1;
            let rhs = self.eval_unary()?;
            let exp = rhs.rescale(0).val;
            return lhs.pow(exp, self.scale).map_err(String::from);
        }
        Ok(lhs)
    }

    fn eval_primary(&mut self) -> Result<BcDec, String> {
        match self.peek().cloned() {
            Some(BcTok::Num(s)) => {
                self.pos += 1;
                self.parse_bc_num(&s)
            }
            Some(BcTok::LParen) => {
                self.pos += 1;
                let (v, _) = self.eval_expr()?;
                if !matches!(self.peek(), Some(BcTok::RParen)) {
                    return Err(String::from("bc: missing ')'"));
                }
                self.pos += 1;
                Ok(v)
            }
            Some(BcTok::Ident(name)) => {
                self.pos += 1;
                if matches!(self.peek(), Some(BcTok::LParen)) {
                    self.pos += 1;
                    let (arg, _) = self.eval_expr()?;
                    if !matches!(self.peek(), Some(BcTok::RParen)) {
                        return Err(String::from("bc: missing ')' in function call"));
                    }
                    self.pos += 1;
                    match name.as_str() {
                        "sqrt" => arg.sqrt(self.scale).map_err(String::from),
                        "scale" => Ok(BcDec::from_int(arg.scale as i128)),
                        "length" => {
                            let digs = format!("{}", arg.val.unsigned_abs()).len();
                            Ok(BcDec::from_int(digs.max(arg.scale as usize) as i128))
                        }
                        _ => Err(format!("bc: unknown function '{}'", name)),
                    }
                } else {
                    Ok(self.get_var(&name))
                }
            }
            other => Err(format!("bc: syntax error near {:?}", other)),
        }
    }
}

fn cmd_bc(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut default_scale = 0u32;
    let mut exprs: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-l" || a == "--mathlib" {
            default_scale = 12;
            i += 1;
        } else if a == "-q" || a == "--quiet" {
            i += 1;
        } else if a == "-e" && i + 1 < args.len() {
            exprs.push(args[i + 1].clone());
            i += 2;
        } else if a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                if b == b'l' {
                    default_scale = 12;
                }
            }
            i += 1;
        } else {
            files.push(args[i].clone());
            i += 1;
        }
    }

    let mut source = String::new();
    for e in exprs {
        source.push_str(&e);
        source.push('\n');
    }
    if !files.is_empty() {
        match load_multi_text(&files, stdin, ctx) {
            Ok(t) => {
                source.push_str(&t);
                source.push('\n');
            }
            Err(e) => return CompatResult::err(format!("bc: {}", e)),
        }
    } else if source.is_empty() {
        if let Some(s) = stdin {
            source.push_str(s);
        } else {
            return CompatResult::err("usage: bc [-l] [-e expr] [file ...]");
        }
    }

    let toks = match lex_bc(&source) {
        Ok(t) => t,
        Err(e) => return CompatResult::err(e),
    };
    let mut eval = BcEval {
        toks,
        pos: 0,
        scale: default_scale,
        ibase: 10,
        obase: 10,
        last: BcDec::from_int(0),
        vars: BTreeMap::new(),
        out: Vec::new(),
    };
    if let Err(e) = eval.run() {
        return CompatResult::err(e);
    }
    CompatResult::ok(lines_to_out(eval.out, color::TEXT_PRIMARY))
}

fn factorize_u128(mut n: u128) -> Vec<u128> {
    let mut factors = Vec::new();
    if n <= 1 {
        return factors;
    }
    while n % 2 == 0 {
        factors.push(2);
        n /= 2;
    }
    while n % 3 == 0 {
        factors.push(3);
        n /= 3;
    }
    let mut d = 5u128;
    let mut steps = 0usize;
    while d.saturating_mul(d) <= n && steps < 500_000 {
        while n % d == 0 {
            factors.push(d);
            n /= d;
        }
        let d2 = d + 2;
        while n % d2 == 0 {
            factors.push(d2);
            n /= d2;
        }
        d += 6;
        steps += 1;
    }
    if n > 1 {
        factors.push(n);
    }
    factors
}

fn cmd_factor(args: &[String], stdin: Option<&str>, _ctx: &ShellContext<'_>) -> CompatResult {
    let mut inputs: Vec<String> = Vec::new();
    if !args.is_empty() {
        for a in args {
            if a != "--" {
                inputs.push(a.clone());
            }
        }
    } else if let Some(s) = stdin {
        for tok in s.split_whitespace() {
            inputs.push(String::from(tok));
        }
    } else {
        return CompatResult::err("usage: factor NUMBER...");
    }

    let mut out: ShellOut = Vec::new();
    for raw in inputs {
        let Ok(n) = raw.trim().parse::<u128>() else {
            return CompatResult::err(format!("factor: '{}' is not a valid positive integer", raw));
        };
        let facs = factorize_u128(n);
        if facs.is_empty() {
            out.push((format!("{}:", n), color::TEXT_PRIMARY));
        } else {
            let mut s = format!("{}:", n);
            for f in facs {
                s.push(' ');
                s.push_str(&format!("{}", f));
            }
            out.push((s, color::TEXT_PRIMARY));
        }
    }
    CompatResult::ok(out)
}

// ============================================================================
// 4A. JSON Query & Pretty-Printer (`jq`, pure integer — zero floating-point)
// ============================================================================

#[derive(Clone, PartialEq, Eq)]
enum JsonVal {
    Null,
    Bool(bool),
    Int(i128),
    NumStr(String),
    Str(String),
    Arr(Vec<JsonVal>),
    Obj(Vec<(String, JsonVal)>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    src: &'a str,
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            src,
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self, depth: usize) -> Result<JsonVal, String> {
        if depth > 64 {
            return Err(String::from("jq: JSON nesting depth exceeded"));
        }
        self.skip_ws();
        let b = self.peek().ok_or_else(|| String::from("jq: unexpected EOF"))?;
        match b {
            b'n' => {
                if self.src[self.pos..].starts_with("null") {
                    self.pos += 4;
                    Ok(JsonVal::Null)
                } else {
                    Err(String::from("jq: invalid literal"))
                }
            }
            b't' => {
                if self.src[self.pos..].starts_with("true") {
                    self.pos += 4;
                    Ok(JsonVal::Bool(true))
                } else {
                    Err(String::from("jq: invalid literal"))
                }
            }
            b'f' => {
                if self.src[self.pos..].starts_with("false") {
                    self.pos += 5;
                    Ok(JsonVal::Bool(false))
                } else {
                    Err(String::from("jq: invalid literal"))
                }
            }
            b'"' => self.parse_string().map(JsonVal::Str),
            b'[' => self.parse_array(depth + 1),
            b'{' => self.parse_object(depth + 1),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(format!("jq: unexpected byte '{}'", other as char)),
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(String::from("jq: expected '\"'"));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Ok(out);
            }
            if b == b'\\' {
                self.pos += 1;
                if self.pos >= self.bytes.len() {
                    return Err(String::from("jq: unterminated string escape"));
                }
                match self.bytes[self.pos] {
                    b'"' => {
                        out.push('"');
                        self.pos += 1;
                    }
                    b'\\' => {
                        out.push('\\');
                        self.pos += 1;
                    }
                    b'/' => {
                        out.push('/');
                        self.pos += 1;
                    }
                    b'b' => {
                        out.push('\x08');
                        self.pos += 1;
                    }
                    b'f' => {
                        out.push('\x0C');
                        self.pos += 1;
                    }
                    b'n' => {
                        out.push('\n');
                        self.pos += 1;
                    }
                    b'r' => {
                        out.push('\r');
                        self.pos += 1;
                    }
                    b't' => {
                        out.push('\t');
                        self.pos += 1;
                    }
                    b'u' => {
                        self.pos += 1;
                        if self.pos + 4 > self.bytes.len() {
                            return Err(String::from("jq: truncated \\u escape"));
                        }
                        let hex = &self.src[self.pos..self.pos + 4];
                        let code = u16::from_str_radix(hex, 16)
                            .map_err(|_| String::from("jq: invalid \\u escape"))?;
                        self.pos += 4;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.pos + 6 <= self.bytes.len()
                            && &self.src[self.pos..self.pos + 2] == "\\u"
                        {
                            if let Ok(lo) = u16::from_str_radix(&self.src[self.pos + 2..self.pos + 6], 16) {
                                if (0xDC00..=0xDFFF).contains(&lo) {
                                    self.pos += 6;
                                    let cp = 0x10000
                                        + (((code as u32 - 0xD800) << 10) | (lo as u32 - 0xDC00));
                                    if let Some(ch) = char::from_u32(cp) {
                                        out.push(ch);
                                        continue;
                                    }
                                }
                            }
                        }
                        out.push(char::from_u32(code as u32).unwrap_or('\u{FFFD}'));
                    }
                    other => {
                        out.push(other as char);
                        self.pos += 1;
                    }
                }
            } else {
                let ch = self.src[self.pos..].chars().next().unwrap_or('\0');
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        Err(String::from("jq: unterminated string"))
    }

    fn parse_number(&mut self) -> Result<JsonVal, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let mut is_frac = false;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else if b == b'.' || b == b'e' || b == b'E' {
                is_frac = true;
                self.pos += 1;
                if matches!(self.peek(), Some(b'+' | b'-')) {
                    self.pos += 1;
                }
            } else {
                break;
            }
        }
        let raw = &self.src[start..self.pos];
        if !is_frac {
            if let Ok(n) = raw.parse::<i128>() {
                return Ok(JsonVal::Int(n));
            }
        }
        if raw.is_empty() || raw == "-" {
            return Err(String::from("jq: invalid number"));
        }
        Ok(JsonVal::NumStr(String::from(raw)))
    }

    fn parse_array(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Arr(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonVal::Arr(items));
                }
                _ => return Err(String::from("jq: expected ',' or ']' in array")),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<JsonVal, String> {
        self.pos += 1; // '{'
        let mut pairs: Vec<(String, JsonVal)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Obj(pairs));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(String::from("jq: expected ':' in object"));
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            if let Some(existing) = pairs.iter_mut().find(|(k, _)| k == &key) {
                existing.1 = val;
            } else {
                pairs.push((key, val));
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonVal::Obj(pairs));
                }
                _ => return Err(String::from("jq: expected ',' or '}' in object")),
            }
        }
    }
}

fn json_escape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn json_format(val: &JsonVal, compact: bool, sort_keys: bool, indent: usize) -> String {
    match val {
        JsonVal::Null => String::from("null"),
        JsonVal::Bool(b) => String::from(if *b { "true" } else { "false" }),
        JsonVal::Int(n) => format!("{}", n),
        JsonVal::NumStr(s) => s.clone(),
        JsonVal::Str(s) => json_escape_str(s),
        JsonVal::Arr(items) => {
            if items.is_empty() {
                return String::from("[]");
            }
            if compact {
                let parts: Vec<String> = items
                    .iter()
                    .map(|v| json_format(v, true, sort_keys, 0))
                    .collect();
                format!("[{}]", parts.join(","))
            } else {
                let mut out = String::from("[\n");
                let pad = " ".repeat(indent + 2);
                for (idx, item) in items.iter().enumerate() {
                    out.push_str(&pad);
                    out.push_str(&json_format(item, false, sort_keys, indent + 2));
                    if idx + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&" ".repeat(indent));
                out.push(']');
                out
            }
        }
        JsonVal::Obj(pairs) => {
            if pairs.is_empty() {
                return String::from("{}");
            }
            let mut entries: Vec<&(String, JsonVal)> = pairs.iter().collect();
            if sort_keys {
                entries.sort_by(|a, b| a.0.cmp(&b.0));
            }
            if compact {
                let parts: Vec<String> = entries
                    .iter()
                    .map(|(k, v)| format!("{}:{}", json_escape_str(k), json_format(v, true, sort_keys, 0)))
                    .collect();
                format!("{{{}}}", parts.join(","))
            } else {
                let mut out = String::from("{\n");
                let pad = " ".repeat(indent + 2);
                for (idx, (k, v)) in entries.iter().enumerate() {
                    out.push_str(&pad);
                    out.push_str(&json_escape_str(k));
                    out.push_str(": ");
                    out.push_str(&json_format(v, false, sort_keys, indent + 2));
                    if idx + 1 < entries.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                out.push_str(&" ".repeat(indent));
                out.push('}');
                out
            }
        }
    }
}

#[derive(Clone)]
enum JqBinOp {
    Add,
    Sub,
    Mul,
    Div,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
    Alt,
}

#[derive(Clone)]
enum JqExpr {
    Identity,
    Lit(JsonVal),
    Var(String),
    Field(alloc::boxed::Box<JqExpr>, String, bool),
    Index(alloc::boxed::Box<JqExpr>, alloc::boxed::Box<JqExpr>, bool),
    Slice(
        alloc::boxed::Box<JqExpr>,
        Option<alloc::boxed::Box<JqExpr>>,
        Option<alloc::boxed::Box<JqExpr>>,
    ),
    Iter(alloc::boxed::Box<JqExpr>, bool),
    Pipe(alloc::boxed::Box<JqExpr>, alloc::boxed::Box<JqExpr>),
    Comma(alloc::boxed::Box<JqExpr>, alloc::boxed::Box<JqExpr>),
    Bin(JqBinOp, alloc::boxed::Box<JqExpr>, alloc::boxed::Box<JqExpr>),
    Neg(alloc::boxed::Box<JqExpr>),
    ArrayCtor(Option<alloc::boxed::Box<JqExpr>>),
    ObjCtor(Vec<(JqExpr, JqExpr)>),
    Call(String, Vec<JqExpr>),
}

struct JqParser {
    chars: Vec<char>,
    pos: usize,
}

impl JqParser {
    fn new(src: &str) -> Self {
        Self {
            chars: src.chars().collect(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.chars.len() && self.chars[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn starts_with(&self, s: &str) -> bool {
        let mut p = self.pos;
        for c in s.chars() {
            if self.chars.get(p) != Some(&c) {
                return false;
            }
            p += 1;
        }
        true
    }

    fn parse_pipe(&mut self) -> Result<JqExpr, String> {
        let mut lhs = self.parse_comma()?;
        loop {
            self.skip_ws();
            if self.peek() == Some('|') {
                self.pos += 1;
                let rhs = self.parse_comma()?;
                lhs = JqExpr::Pipe(alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_comma(&mut self) -> Result<JqExpr, String> {
        let mut lhs = self.parse_alt()?;
        loop {
            self.skip_ws();
            if self.peek() == Some(',') {
                self.pos += 1;
                let rhs = self.parse_alt()?;
                lhs = JqExpr::Comma(alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_alt(&mut self) -> Result<JqExpr, String> {
        let mut lhs = self.parse_or()?;
        loop {
            self.skip_ws();
            if self.starts_with("//") {
                self.pos += 2;
                let rhs = self.parse_or()?;
                lhs = JqExpr::Bin(
                    JqBinOp::Alt,
                    alloc::boxed::Box::new(lhs),
                    alloc::boxed::Box::new(rhs),
                );
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_or(&mut self) -> Result<JqExpr, String> {
        let mut lhs = self.parse_and()?;
        loop {
            self.skip_ws();
            if self.match_kw("or") {
                let rhs = self.parse_and()?;
                lhs = JqExpr::Bin(
                    JqBinOp::Or,
                    alloc::boxed::Box::new(lhs),
                    alloc::boxed::Box::new(rhs),
                );
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn parse_and(&mut self) -> Result<JqExpr, String> {
        let mut lhs = self.parse_cmp()?;
        loop {
            self.skip_ws();
            if self.match_kw("and") {
                let rhs = self.parse_cmp()?;
                lhs = JqExpr::Bin(
                    JqBinOp::And,
                    alloc::boxed::Box::new(lhs),
                    alloc::boxed::Box::new(rhs),
                );
            } else {
                break;
            }
        }
        Ok(lhs)
    }

    fn match_kw(&mut self, kw: &str) -> bool {
        if !self.starts_with(kw) {
            return false;
        }
        let after = self.pos + kw.len();
        if let Some(&c) = self.chars.get(after) {
            if c.is_ascii_alphanumeric() || c == '_' {
                return false;
            }
        }
        self.pos = after;
        true
    }

    fn parse_cmp(&mut self) -> Result<JqExpr, String> {
        let mut lhs = self.parse_add()?;
        loop {
            self.skip_ws();
            let op = if self.starts_with("==") {
                self.pos += 2;
                JqBinOp::Eq
            } else if self.starts_with("!=") {
                self.pos += 2;
                JqBinOp::Ne
            } else if self.starts_with("<=") {
                self.pos += 2;
                JqBinOp::Le
            } else if self.starts_with(">=") {
                self.pos += 2;
                JqBinOp::Ge
            } else if self.peek() == Some('<') {
                self.pos += 1;
                JqBinOp::Lt
            } else if self.peek() == Some('>') {
                self.pos += 1;
                JqBinOp::Gt
            } else {
                break;
            };
            let rhs = self.parse_add()?;
            lhs = JqExpr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_add(&mut self) -> Result<JqExpr, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            self.skip_ws();
            let op = match self.peek() {
                Some('+') => {
                    self.pos += 1;
                    JqBinOp::Add
                }
                Some('-') => {
                    self.pos += 1;
                    JqBinOp::Sub
                }
                _ => break,
            };
            let rhs = self.parse_mul()?;
            lhs = JqExpr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_mul(&mut self) -> Result<JqExpr, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            let op = if self.peek() == Some('*') {
                self.pos += 1;
                JqBinOp::Mul
            } else if self.peek() == Some('/') && !self.starts_with("//") {
                self.pos += 1;
                JqBinOp::Div
            } else {
                break;
            };
            let rhs = self.parse_unary()?;
            lhs = JqExpr::Bin(op, alloc::boxed::Box::new(lhs), alloc::boxed::Box::new(rhs));
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<JqExpr, String> {
        self.skip_ws();
        if self.peek() == Some('-') {
            self.pos += 1;
            return Ok(JqExpr::Neg(alloc::boxed::Box::new(self.parse_unary()?)));
        }
        self.parse_postfix()
    }

    fn parse_postfix(&mut self) -> Result<JqExpr, String> {
        let mut expr = self.parse_primary()?;
        loop {
            if self.peek() == Some('.') {
                self.pos += 1;
                let key = if self.peek() == Some('"') {
                    self.parse_jq_string()?
                } else {
                    self.parse_ident()?
                };
                let opt = if self.peek() == Some('?') {
                    self.pos += 1;
                    true
                } else {
                    false
                };
                expr = JqExpr::Field(alloc::boxed::Box::new(expr), key, opt);
            } else if self.peek() == Some('[') {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(']') {
                    self.pos += 1;
                    let opt = if self.peek() == Some('?') {
                        self.pos += 1;
                        true
                    } else {
                        false
                    };
                    expr = JqExpr::Iter(alloc::boxed::Box::new(expr), opt);
                } else if self.peek() == Some(':') {
                    self.pos += 1;
                    self.skip_ws();
                    let end = if self.peek() == Some(']') {
                        None
                    } else {
                        Some(alloc::boxed::Box::new(self.parse_pipe()?))
                    };
                    self.skip_ws();
                    if self.peek() != Some(']') {
                        return Err(String::from("jq: expected ']' in slice"));
                    }
                    self.pos += 1;
                    expr = JqExpr::Slice(alloc::boxed::Box::new(expr), None, end);
                } else {
                    let first = self.parse_pipe()?;
                    self.skip_ws();
                    if self.peek() == Some(':') {
                        self.pos += 1;
                        self.skip_ws();
                        let end = if self.peek() == Some(']') {
                            None
                        } else {
                            Some(alloc::boxed::Box::new(self.parse_pipe()?))
                        };
                        self.skip_ws();
                        if self.peek() != Some(']') {
                            return Err(String::from("jq: expected ']' in slice"));
                        }
                        self.pos += 1;
                        expr = JqExpr::Slice(
                            alloc::boxed::Box::new(expr),
                            Some(alloc::boxed::Box::new(first)),
                            end,
                        );
                    } else {
                        if self.peek() != Some(']') {
                            return Err(String::from("jq: expected ']'"));
                        }
                        self.pos += 1;
                        let opt = if self.peek() == Some('?') {
                            self.pos += 1;
                            true
                        } else {
                            false
                        };
                        expr = JqExpr::Index(
                            alloc::boxed::Box::new(expr),
                            alloc::boxed::Box::new(first),
                            opt,
                        );
                    }
                }
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<JqExpr, String> {
        self.skip_ws();
        let Some(c) = self.peek() else {
            return Err(String::from("jq: unexpected end of filter"));
        };
        match c {
            '.' => {
                self.pos += 1;
                if self.peek() == Some('"') {
                    let k = self.parse_jq_string()?;
                    let opt = if self.peek() == Some('?') {
                        self.pos += 1;
                        true
                    } else {
                        false
                    };
                    Ok(JqExpr::Field(alloc::boxed::Box::new(JqExpr::Identity), k, opt))
                } else if self
                    .peek()
                    .is_some_and(|n| n.is_ascii_alphabetic() || n == '_')
                {
                    let k = self.parse_ident()?;
                    let opt = if self.peek() == Some('?') {
                        self.pos += 1;
                        true
                    } else {
                        false
                    };
                    Ok(JqExpr::Field(alloc::boxed::Box::new(JqExpr::Identity), k, opt))
                } else {
                    Ok(JqExpr::Identity)
                }
            }
            '(' => {
                self.pos += 1;
                let inner = self.parse_pipe()?;
                self.skip_ws();
                if self.peek() != Some(')') {
                    return Err(String::from("jq: missing ')'"));
                }
                self.pos += 1;
                Ok(inner)
            }
            '[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(']') {
                    self.pos += 1;
                    return Ok(JqExpr::ArrayCtor(None));
                }
                let inner = self.parse_pipe()?;
                self.skip_ws();
                if self.peek() != Some(']') {
                    return Err(String::from("jq: missing ']'"));
                }
                self.pos += 1;
                Ok(JqExpr::ArrayCtor(Some(alloc::boxed::Box::new(inner))))
            }
            '{' => {
                self.pos += 1;
                let mut pairs = Vec::new();
                self.skip_ws();
                if self.peek() == Some('}') {
                    self.pos += 1;
                    return Ok(JqExpr::ObjCtor(pairs));
                }
                loop {
                    self.skip_ws();
                    let (key_expr, short_key) = if self.peek() == Some('"') {
                        let s = self.parse_jq_string()?;
                        (JqExpr::Lit(JsonVal::Str(s.clone())), Some(s))
                    } else if self.peek() == Some('(') {
                        self.pos += 1;
                        let e = self.parse_pipe()?;
                        self.skip_ws();
                        if self.peek() != Some(')') {
                            return Err(String::from("jq: missing ')' in object key"));
                        }
                        self.pos += 1;
                        (e, None)
                    } else {
                        let id = self.parse_ident()?;
                        (JqExpr::Lit(JsonVal::Str(id.clone())), Some(id))
                    };
                    self.skip_ws();
                    let val_expr = if self.peek() == Some(':') {
                        self.pos += 1;
                        self.parse_alt()?
                    } else if let Some(sk) = short_key {
                        JqExpr::Field(alloc::boxed::Box::new(JqExpr::Identity), sk, false)
                    } else {
                        return Err(String::from("jq: expected ':' in object constructor"));
                    };
                    pairs.push((key_expr, val_expr));
                    self.skip_ws();
                    if self.peek() == Some(',') {
                        self.pos += 1;
                    } else if self.peek() == Some('}') {
                        self.pos += 1;
                        break;
                    } else {
                        return Err(String::from("jq: expected ',' or '}' in object constructor"));
                    }
                }
                Ok(JqExpr::ObjCtor(pairs))
            }
            '"' => Ok(JqExpr::Lit(JsonVal::Str(self.parse_jq_string()?))),
            '$' => {
                self.pos += 1;
                Ok(JqExpr::Var(self.parse_ident()?))
            }
            d if d.is_ascii_digit() => {
                let mut s = String::new();
                let mut is_frac = false;
                while let Some(ch) = self.peek() {
                    if ch.is_ascii_digit() {
                        s.push(ch);
                        self.pos += 1;
                    } else if ch == '.' {
                        is_frac = true;
                        s.push(ch);
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
                if !is_frac {
                    if let Ok(n) = s.parse::<i128>() {
                        return Ok(JqExpr::Lit(JsonVal::Int(n)));
                    }
                }
                Ok(JqExpr::Lit(JsonVal::NumStr(s)))
            }
            ch if ch.is_ascii_alphabetic() || ch == '_' => {
                let id = self.parse_ident()?;
                match id.as_str() {
                    "null" => Ok(JqExpr::Lit(JsonVal::Null)),
                    "true" => Ok(JqExpr::Lit(JsonVal::Bool(true))),
                    "false" => Ok(JqExpr::Lit(JsonVal::Bool(false))),
                    _ => {
                        self.skip_ws();
                        let mut args = Vec::new();
                        if self.peek() == Some('(') {
                            self.pos += 1;
                            self.skip_ws();
                            if self.peek() != Some(')') {
                                args.push(self.parse_pipe()?);
                                self.skip_ws();
                                while self.peek() == Some(';') {
                                    self.pos += 1;
                                    args.push(self.parse_pipe()?);
                                    self.skip_ws();
                                }
                            }
                            if self.peek() != Some(')') {
                                return Err(String::from("jq: missing ')' in function call"));
                            }
                            self.pos += 1;
                        }
                        Ok(JqExpr::Call(id, args))
                    }
                }
            }
            other => Err(format!("jq: unexpected character '{}'", other)),
        }
    }

    fn parse_ident(&mut self) -> Result<String, String> {
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c.is_ascii_alphanumeric() || c == '_' {
                s.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        if s.is_empty() {
            return Err(String::from("jq: expected identifier"));
        }
        Ok(s)
    }

    fn parse_jq_string(&mut self) -> Result<String, String> {
        self.pos += 1; // '"'
        let mut s = String::new();
        while let Some(c) = self.peek() {
            if c == '"' {
                self.pos += 1;
                return Ok(s);
            }
            if c == '\\' && self.pos + 1 < self.chars.len() {
                self.pos += 1;
                match self.chars[self.pos] {
                    'n' => s.push('\n'),
                    't' => s.push('\t'),
                    'r' => s.push('\r'),
                    '\\' => s.push('\\'),
                    '"' => s.push('"'),
                    other => s.push(other),
                }
                self.pos += 1;
            } else {
                s.push(c);
                self.pos += 1;
            }
        }
        Err(String::from("jq: unterminated string"))
    }
}

fn jq_is_truthy(v: &JsonVal) -> bool {
    !matches!(v, JsonVal::Null | JsonVal::Bool(false))
}

fn jq_type_rank(v: &JsonVal) -> u8 {
    match v {
        JsonVal::Null => 0,
        JsonVal::Bool(false) => 1,
        JsonVal::Bool(true) => 2,
        JsonVal::Int(_) | JsonVal::NumStr(_) => 3,
        JsonVal::Str(_) => 4,
        JsonVal::Arr(_) => 5,
        JsonVal::Obj(_) => 6,
    }
}

fn jq_cmp(a: &JsonVal, b: &JsonVal) -> core::cmp::Ordering {
    let ra = jq_type_rank(a);
    let rb = jq_type_rank(b);
    if ra != rb {
        return ra.cmp(&rb);
    }
    match (a, b) {
        (JsonVal::Int(x), JsonVal::Int(y)) => x.cmp(y),
        (JsonVal::NumStr(x), JsonVal::NumStr(y)) => parse_sort_numeric(x).cmp(&parse_sort_numeric(y)),
        (JsonVal::Int(x), JsonVal::NumStr(y)) => (*x, 0).cmp(&parse_sort_numeric(y)),
        (JsonVal::NumStr(x), JsonVal::Int(y)) => parse_sort_numeric(x).cmp(&(*y, 0)),
        (JsonVal::Str(x), JsonVal::Str(y)) => x.cmp(y),
        (JsonVal::Arr(x), JsonVal::Arr(y)) => {
            for (xi, yi) in x.iter().zip(y.iter()) {
                let ord = jq_cmp(xi, yi);
                if ord != core::cmp::Ordering::Equal {
                    return ord;
                }
            }
            x.len().cmp(&y.len())
        }
        _ => core::cmp::Ordering::Equal,
    }
}

fn jq_eval(
    expr: &JqExpr,
    val: &JsonVal,
    vars: &BTreeMap<String, JsonVal>,
    depth: usize,
) -> Result<Vec<JsonVal>, String> {
    if depth > 64 {
        return Err(String::from("jq: evaluation depth exceeded"));
    }
    match expr {
        JqExpr::Identity => Ok(vec![val.clone()]),
        JqExpr::Lit(v) => Ok(vec![v.clone()]),
        JqExpr::Var(name) => Ok(vec![vars.get(name).cloned().unwrap_or(JsonVal::Null)]),
        JqExpr::Field(base, key, optional) => {
            let bases = jq_eval(base, val, vars, depth + 1)?;
            let mut out = Vec::new();
            for b in bases {
                match b {
                    JsonVal::Obj(pairs) => {
                        let found = pairs
                            .into_iter()
                            .find(|(k, _)| k == key)
                            .map(|(_, v)| v)
                            .unwrap_or(JsonVal::Null);
                        out.push(found);
                    }
                    JsonVal::Null => out.push(JsonVal::Null),
                    _ if *optional => {}
                    _ => return Err(format!("jq: cannot index non-object with .{}", key)),
                }
            }
            Ok(out)
        }
        JqExpr::Index(base, idx_e, optional) => {
            let bases = jq_eval(base, val, vars, depth + 1)?;
            let indices = jq_eval(idx_e, val, vars, depth + 1)?;
            let mut out = Vec::new();
            for b in &bases {
                for iv in &indices {
                    match (b, iv) {
                        (JsonVal::Arr(items), JsonVal::Int(n)) => {
                            let len = items.len() as i128;
                            let pos = if *n < 0 { len + *n } else { *n };
                            if pos >= 0 && (pos as usize) < items.len() {
                                out.push(items[pos as usize].clone());
                            } else {
                                out.push(JsonVal::Null);
                            }
                        }
                        (JsonVal::Obj(pairs), JsonVal::Str(k)) => {
                            let found = pairs
                                .iter()
                                .find(|(pk, _)| pk == k)
                                .map(|(_, v)| v.clone())
                                .unwrap_or(JsonVal::Null);
                            out.push(found);
                        }
                        (JsonVal::Null, _) => out.push(JsonVal::Null),
                        _ if *optional => {}
                        _ => return Err(String::from("jq: invalid index operation")),
                    }
                }
            }
            Ok(out)
        }
        JqExpr::Slice(base, start_e, end_e) => {
            let bases = jq_eval(base, val, vars, depth + 1)?;
            let s_opt = match start_e {
                Some(e) => jq_eval(e, val, vars, depth + 1)?.into_iter().next(),
                None => None,
            };
            let e_opt = match end_e {
                Some(e) => jq_eval(e, val, vars, depth + 1)?.into_iter().next(),
                None => None,
            };
            let mut out = Vec::new();
            for b in bases {
                match b {
                    JsonVal::Arr(items) => {
                        let len = items.len() as i128;
                        let st = match &s_opt {
                            Some(JsonVal::Int(n)) => (if *n < 0 { len + *n } else { *n }).clamp(0, len) as usize,
                            _ => 0,
                        };
                        let en = match &e_opt {
                            Some(JsonVal::Int(n)) => (if *n < 0 { len + *n } else { *n }).clamp(0, len) as usize,
                            _ => items.len(),
                        };
                        if st <= en {
                            out.push(JsonVal::Arr(items[st..en].to_vec()));
                        } else {
                            out.push(JsonVal::Arr(Vec::new()));
                        }
                    }
                    JsonVal::Str(s) => {
                        let chars: Vec<char> = s.chars().collect();
                        let len = chars.len() as i128;
                        let st = match &s_opt {
                            Some(JsonVal::Int(n)) => (if *n < 0 { len + *n } else { *n }).clamp(0, len) as usize,
                            _ => 0,
                        };
                        let en = match &e_opt {
                            Some(JsonVal::Int(n)) => (if *n < 0 { len + *n } else { *n }).clamp(0, len) as usize,
                            _ => chars.len(),
                        };
                        if st <= en {
                            out.push(JsonVal::Str(chars[st..en].iter().collect()));
                        } else {
                            out.push(JsonVal::Str(String::new()));
                        }
                    }
                    _ => out.push(JsonVal::Null),
                }
            }
            Ok(out)
        }
        JqExpr::Iter(base, optional) => {
            let bases = jq_eval(base, val, vars, depth + 1)?;
            let mut out = Vec::new();
            for b in bases {
                match b {
                    JsonVal::Arr(items) => out.extend(items),
                    JsonVal::Obj(pairs) => out.extend(pairs.into_iter().map(|(_, v)| v)),
                    _ if *optional => {}
                    _ => return Err(String::from("jq: cannot iterate over scalar value")),
                }
            }
            Ok(out)
        }
        JqExpr::Pipe(lhs, rhs) => {
            let mids = jq_eval(lhs, val, vars, depth + 1)?;
            let mut out = Vec::new();
            for m in mids {
                out.extend(jq_eval(rhs, &m, vars, depth + 1)?);
            }
            Ok(out)
        }
        JqExpr::Comma(lhs, rhs) => {
            let mut out = jq_eval(lhs, val, vars, depth + 1)?;
            out.extend(jq_eval(rhs, val, vars, depth + 1)?);
            Ok(out)
        }
        JqExpr::Neg(e) => {
            let mut out = Vec::new();
            for v in jq_eval(e, val, vars, depth + 1)? {
                match v {
                    JsonVal::Int(n) => out.push(JsonVal::Int(n.saturating_neg())),
                    _ => return Err(String::from("jq: cannot negate non-integer")),
                }
            }
            Ok(out)
        }
        JqExpr::ArrayCtor(opt) => {
            let items = match opt {
                Some(inner) => jq_eval(inner, val, vars, depth + 1)?,
                None => Vec::new(),
            };
            Ok(vec![JsonVal::Arr(items)])
        }
        JqExpr::ObjCtor(specs) => {
            let mut pairs = Vec::new();
            for (ke, ve) in specs {
                let k = match jq_eval(ke, val, vars, depth + 1)?.into_iter().next() {
                    Some(JsonVal::Str(s)) => s,
                    _ => return Err(String::from("jq: object key must evaluate to string")),
                };
                let v = jq_eval(ve, val, vars, depth + 1)?
                    .into_iter()
                    .next()
                    .unwrap_or(JsonVal::Null);
                pairs.push((k, v));
            }
            Ok(vec![JsonVal::Obj(pairs)])
        }
        JqExpr::Bin(op, lhs, rhs) => {
            if matches!(op, JqBinOp::Alt) {
                let lv = jq_eval(lhs, val, vars, depth + 1)?;
                let good: Vec<JsonVal> = lv.into_iter().filter(jq_is_truthy).collect();
                if !good.is_empty() {
                    return Ok(good);
                }
                return jq_eval(rhs, val, vars, depth + 1);
            }
            let lvals = jq_eval(lhs, val, vars, depth + 1)?;
            let rvals = jq_eval(rhs, val, vars, depth + 1)?;
            let mut out = Vec::new();
            for l in &lvals {
                for r in &rvals {
                    let res = match op {
                        JqBinOp::Add => match (l, r) {
                            (JsonVal::Null, x) | (x, JsonVal::Null) => x.clone(),
                            (JsonVal::Int(a), JsonVal::Int(b)) => JsonVal::Int(a.saturating_add(*b)),
                            (JsonVal::Str(a), JsonVal::Str(b)) => JsonVal::Str(format!("{}{}", a, b)),
                            (JsonVal::Arr(a), JsonVal::Arr(b)) => {
                                let mut c = a.clone();
                                c.extend(b.iter().cloned());
                                JsonVal::Arr(c)
                            }
                            (JsonVal::Obj(a), JsonVal::Obj(b)) => {
                                let mut c = a.clone();
                                for (k, v) in b {
                                    if let Some(ex) = c.iter_mut().find(|(ek, _)| ek == k) {
                                        ex.1 = v.clone();
                                    } else {
                                        c.push((k.clone(), v.clone()));
                                    }
                                }
                                JsonVal::Obj(c)
                            }
                            _ => return Err(String::from("jq: incompatible types for '+'")),
                        },
                        JqBinOp::Sub => match (l, r) {
                            (JsonVal::Int(a), JsonVal::Int(b)) => JsonVal::Int(a.saturating_sub(*b)),
                            (JsonVal::Arr(a), JsonVal::Arr(b)) => {
                                JsonVal::Arr(a.iter().filter(|x| !b.contains(x)).cloned().collect())
                            }
                            _ => return Err(String::from("jq: incompatible types for '-'")),
                        },
                        JqBinOp::Mul => match (l, r) {
                            (JsonVal::Int(a), JsonVal::Int(b)) => JsonVal::Int(a.saturating_mul(*b)),
                            (JsonVal::Str(s), JsonVal::Int(n)) => {
                                if *n <= 0 {
                                    JsonVal::Null
                                } else {
                                    JsonVal::Str(s.repeat((*n as usize).min(256)))
                                }
                            }
                            _ => return Err(String::from("jq: incompatible types for '*'")),
                        },
                        JqBinOp::Div => match (l, r) {
                            (JsonVal::Int(a), JsonVal::Int(b)) => {
                                if *b == 0 {
                                    return Err(String::from("jq: division by zero"));
                                }
                                JsonVal::Int(a.wrapping_div(*b))
                            }
                            (JsonVal::Str(s), JsonVal::Str(sep)) => JsonVal::Arr(
                                s.split(sep.as_str())
                                    .map(|p| JsonVal::Str(String::from(p)))
                                    .collect(),
                            ),
                            _ => return Err(String::from("jq: incompatible types for '/'")),
                        },
                        JqBinOp::Eq => JsonVal::Bool(l == r),
                        JqBinOp::Ne => JsonVal::Bool(l != r),
                        JqBinOp::Lt => JsonVal::Bool(jq_cmp(l, r) == core::cmp::Ordering::Less),
                        JqBinOp::Le => JsonVal::Bool(jq_cmp(l, r) != core::cmp::Ordering::Greater),
                        JqBinOp::Gt => JsonVal::Bool(jq_cmp(l, r) == core::cmp::Ordering::Greater),
                        JqBinOp::Ge => JsonVal::Bool(jq_cmp(l, r) != core::cmp::Ordering::Less),
                        JqBinOp::And => JsonVal::Bool(jq_is_truthy(l) && jq_is_truthy(r)),
                        JqBinOp::Or => JsonVal::Bool(jq_is_truthy(l) || jq_is_truthy(r)),
                        JqBinOp::Alt => l.clone(),
                    };
                    out.push(res);
                }
            }
            Ok(out)
        }
        JqExpr::Call(name, args) => match name.as_str() {
            "keys" | "keys_unsorted" => match val {
                JsonVal::Obj(pairs) => {
                    let mut ks: Vec<String> = pairs.iter().map(|(k, _)| k.clone()).collect();
                    if name == "keys" {
                        ks.sort();
                    }
                    Ok(vec![JsonVal::Arr(ks.into_iter().map(JsonVal::Str).collect())])
                }
                JsonVal::Arr(items) => Ok(vec![JsonVal::Arr(
                    (0..items.len()).map(|i| JsonVal::Int(i as i128)).collect(),
                )]),
                _ => Err(String::from("jq: keys requires object or array")),
            },
            "length" => {
                let len = match val {
                    JsonVal::Null => 0,
                    JsonVal::Str(s) => s.chars().count() as i128,
                    JsonVal::Arr(a) => a.len() as i128,
                    JsonVal::Obj(o) => o.len() as i128,
                    JsonVal::Int(n) => n.abs(),
                    _ => 0,
                };
                Ok(vec![JsonVal::Int(len)])
            }
            "type" => {
                let t = match val {
                    JsonVal::Null => "null",
                    JsonVal::Bool(_) => "boolean",
                    JsonVal::Int(_) | JsonVal::NumStr(_) => "number",
                    JsonVal::Str(_) => "string",
                    JsonVal::Arr(_) => "array",
                    JsonVal::Obj(_) => "object",
                };
                Ok(vec![JsonVal::Str(String::from(t))])
            }
            "values" => {
                if matches!(val, JsonVal::Null) {
                    Ok(Vec::new())
                } else {
                    Ok(vec![val.clone()])
                }
            }
            "empty" => Ok(Vec::new()),
            "not" => Ok(vec![JsonVal::Bool(!jq_is_truthy(val))]),
            "tostring" => Ok(vec![JsonVal::Str(match val {
                JsonVal::Str(s) => s.clone(),
                other => json_format(other, true, false, 0),
            })]),
            "tonumber" => match val {
                JsonVal::Int(n) => Ok(vec![JsonVal::Int(*n)]),
                JsonVal::NumStr(s) => Ok(vec![JsonVal::NumStr(s.clone())]),
                JsonVal::Str(s) => {
                    if let Ok(n) = s.trim().parse::<i128>() {
                        Ok(vec![JsonVal::Int(n)])
                    } else {
                        Ok(vec![JsonVal::NumStr(s.clone())])
                    }
                }
                _ => Err(String::from("jq: cannot convert to number")),
            },
            "ascii_downcase" => match val {
                JsonVal::Str(s) => Ok(vec![JsonVal::Str(s.to_ascii_lowercase())]),
                _ => Err(String::from("jq: ascii_downcase requires string")),
            },
            "ascii_upcase" => match val {
                JsonVal::Str(s) => Ok(vec![JsonVal::Str(s.to_ascii_uppercase())]),
                _ => Err(String::from("jq: ascii_upcase requires string")),
            },
            "reverse" => match val {
                JsonVal::Arr(items) => {
                    let mut rev = items.clone();
                    rev.reverse();
                    Ok(vec![JsonVal::Arr(rev)])
                }
                _ => Err(String::from("jq: reverse requires array")),
            },
            "sort" => match val {
                JsonVal::Arr(items) => {
                    let mut s = items.clone();
                    s.sort_by(jq_cmp);
                    Ok(vec![JsonVal::Arr(s)])
                }
                _ => Err(String::from("jq: sort requires array")),
            },
            "unique" => match val {
                JsonVal::Arr(items) => {
                    let mut s = items.clone();
                    s.sort_by(jq_cmp);
                    s.dedup();
                    Ok(vec![JsonVal::Arr(s)])
                }
                _ => Err(String::from("jq: unique requires array")),
            },
            "first" => match val {
                JsonVal::Arr(items) => Ok(vec![items.first().cloned().unwrap_or(JsonVal::Null)]),
                _ => Err(String::from("jq: first requires array")),
            },
            "last" => match val {
                JsonVal::Arr(items) => Ok(vec![items.last().cloned().unwrap_or(JsonVal::Null)]),
                _ => Err(String::from("jq: last requires array")),
            },
            "min" => match val {
                JsonVal::Arr(items) => Ok(vec![
                    items.iter().min_by(|a, b| jq_cmp(a, b)).cloned().unwrap_or(JsonVal::Null),
                ]),
                _ => Err(String::from("jq: min requires array")),
            },
            "max" => match val {
                JsonVal::Arr(items) => Ok(vec![
                    items.iter().max_by(|a, b| jq_cmp(a, b)).cloned().unwrap_or(JsonVal::Null),
                ]),
                _ => Err(String::from("jq: max requires array")),
            },
            "add" => match val {
                JsonVal::Arr(items) => {
                    if items.is_empty() {
                        return Ok(vec![JsonVal::Null]);
                    }
                    let mut acc = items[0].clone();
                    for item in &items[1..] {
                        acc = match (acc, item) {
                            (JsonVal::Int(a), JsonVal::Int(b)) => JsonVal::Int(a.saturating_add(*b)),
                            (JsonVal::Str(mut a), JsonVal::Str(b)) => {
                                a.push_str(b);
                                JsonVal::Str(a)
                            }
                            (JsonVal::Arr(mut a), JsonVal::Arr(b)) => {
                                a.extend(b.iter().cloned());
                                JsonVal::Arr(a)
                            }
                            (JsonVal::Null, x) => x.clone(),
                            (x, JsonVal::Null) => x,
                            _ => return Err(String::from("jq: add type mismatch")),
                        };
                    }
                    Ok(vec![acc])
                }
                _ => Err(String::from("jq: add requires array")),
            },
            "map" => {
                let f = args.first().ok_or_else(|| String::from("jq: map requires 1 argument"))?;
                match val {
                    JsonVal::Arr(items) => {
                        let mut out = Vec::new();
                        for it in items {
                            out.extend(jq_eval(f, it, vars, depth + 1)?);
                        }
                        Ok(vec![JsonVal::Arr(out)])
                    }
                    JsonVal::Obj(pairs) => {
                        let mut out = Vec::new();
                        for (_, v) in pairs {
                            out.extend(jq_eval(f, v, vars, depth + 1)?);
                        }
                        Ok(vec![JsonVal::Arr(out)])
                    }
                    _ => Err(String::from("jq: map requires array or object")),
                }
            }
            "select" => {
                let cond = args
                    .first()
                    .ok_or_else(|| String::from("jq: select requires 1 argument"))?;
                let res = jq_eval(cond, val, vars, depth + 1)?;
                if res.iter().any(jq_is_truthy) {
                    Ok(vec![val.clone()])
                } else {
                    Ok(Vec::new())
                }
            }
            "has" => {
                let k_e = args.first().ok_or_else(|| String::from("jq: has requires 1 arg"))?;
                let kv = jq_eval(k_e, val, vars, depth + 1)?
                    .into_iter()
                    .next()
                    .unwrap_or(JsonVal::Null);
                let hit = match (val, kv) {
                    (JsonVal::Obj(pairs), JsonVal::Str(k)) => pairs.iter().any(|(pk, _)| pk == &k),
                    (JsonVal::Arr(items), JsonVal::Int(n)) => n >= 0 && (n as usize) < items.len(),
                    _ => false,
                };
                Ok(vec![JsonVal::Bool(hit)])
            }
            "contains" => {
                let v_e = args
                    .first()
                    .ok_or_else(|| String::from("jq: contains requires 1 arg"))?;
                let needle = jq_eval(v_e, val, vars, depth + 1)?
                    .into_iter()
                    .next()
                    .unwrap_or(JsonVal::Null);
                let hit = match (val, &needle) {
                    (JsonVal::Str(a), JsonVal::Str(b)) => a.contains(b.as_str()),
                    (JsonVal::Arr(a), JsonVal::Arr(b)) => b.iter().all(|x| a.contains(x)),
                    (a, b) => a == b,
                };
                Ok(vec![JsonVal::Bool(hit)])
            }
            "startswith" | "endswith" => {
                let s_e = args
                    .first()
                    .ok_or_else(|| String::from("jq: startswith/endswith requires 1 arg"))?;
                let arg = jq_eval(s_e, val, vars, depth + 1)?
                    .into_iter()
                    .next()
                    .unwrap_or(JsonVal::Null);
                match (val, arg) {
                    (JsonVal::Str(a), JsonVal::Str(b)) => {
                        let ok = if name == "startswith" {
                            a.starts_with(b.as_str())
                        } else {
                            a.ends_with(b.as_str())
                        };
                        Ok(vec![JsonVal::Bool(ok)])
                    }
                    _ => Err(String::from("jq: startswith/endswith require strings")),
                }
            }
            "split" => {
                let s_e = args.first().ok_or_else(|| String::from("jq: split requires 1 arg"))?;
                let sep = jq_eval(s_e, val, vars, depth + 1)?
                    .into_iter()
                    .next()
                    .unwrap_or(JsonVal::Null);
                match (val, sep) {
                    (JsonVal::Str(a), JsonVal::Str(b)) => Ok(vec![JsonVal::Arr(
                        a.split(b.as_str())
                            .map(|p| JsonVal::Str(String::from(p)))
                            .collect(),
                    )]),
                    _ => Err(String::from("jq: split requires strings")),
                }
            }
            "join" => {
                let s_e = args.first().ok_or_else(|| String::from("jq: join requires 1 arg"))?;
                let sep = jq_eval(s_e, val, vars, depth + 1)?
                    .into_iter()
                    .next()
                    .unwrap_or(JsonVal::Null);
                match (val, sep) {
                    (JsonVal::Arr(items), JsonVal::Str(sep_s)) => {
                        let parts: Vec<String> = items
                            .iter()
                            .map(|v| match v {
                                JsonVal::Null => String::new(),
                                JsonVal::Str(s) => s.clone(),
                                other => json_format(other, true, false, 0),
                            })
                            .collect();
                        Ok(vec![JsonVal::Str(parts.join(&sep_s))])
                    }
                    _ => Err(String::from("jq: join requires array and string separator")),
                }
            }
            "to_entries" => match val {
                JsonVal::Obj(pairs) => {
                    let entries = pairs
                        .iter()
                        .map(|(k, v)| {
                            JsonVal::Obj(vec![
                                (String::from("key"), JsonVal::Str(k.clone())),
                                (String::from("value"), v.clone()),
                            ])
                        })
                        .collect();
                    Ok(vec![JsonVal::Arr(entries)])
                }
                _ => Err(String::from("jq: to_entries requires object")),
            },
            "from_entries" => match val {
                JsonVal::Arr(items) => {
                    let mut pairs = Vec::new();
                    for item in items {
                        if let JsonVal::Obj(fields) = item {
                            let k = fields
                                .iter()
                                .find(|(fk, _)| fk == "key" || fk == "name")
                                .and_then(|(_, v)| match v {
                                    JsonVal::Str(s) => Some(s.clone()),
                                    _ => None,
                                });
                            let v = fields
                                .iter()
                                .find(|(fk, _)| fk == "value")
                                .map(|(_, v)| v.clone())
                                .unwrap_or(JsonVal::Null);
                            if let Some(key) = k {
                                pairs.push((key, v));
                            }
                        }
                    }
                    Ok(vec![JsonVal::Obj(pairs)])
                }
                _ => Err(String::from("jq: from_entries requires array")),
            },
            other => Err(format!("jq: unknown function '{}'", other)),
        },
    }
}

fn cmd_jq(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut raw_output = false;
    let mut compact = false;
    let mut sort_keys = false;
    let mut null_input = false;
    let mut exit_status = false;
    let mut vars: BTreeMap<String, JsonVal> = BTreeMap::new();
    let mut filter_str: Option<String> = None;
    let mut files: Vec<String> = Vec::new();

    let mut i = 0usize;
    let mut end_opts = false;
    while i < args.len() {
        let a = args[i].as_str();
        if !end_opts && a == "--" {
            end_opts = true;
            i += 1;
            continue;
        }
        if !end_opts && a == "--arg" && i + 2 < args.len() {
            vars.insert(args[i + 1].clone(), JsonVal::Str(args[i + 2].clone()));
            i += 3;
            continue;
        }
        if !end_opts && a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                match b {
                    b'r' => raw_output = true,
                    b'c' => compact = true,
                    b'S' => sort_keys = true,
                    b'n' => null_input = true,
                    b'e' => exit_status = true,
                    _ => {}
                }
            }
            i += 1;
            continue;
        }
        if filter_str.is_none() {
            filter_str = Some(args[i].clone());
        } else {
            files.push(args[i].clone());
        }
        i += 1;
    }

    let filter = filter_str.unwrap_or_else(|| String::from("."));
    let mut fp = JqParser::new(&filter);
    let expr = match fp.parse_pipe() {
        Ok(e) => e,
        Err(e) => return CompatResult::err(e),
    };

    let inputs: Vec<JsonVal> = if null_input {
        vec![JsonVal::Null]
    } else {
        let text = match load_multi_text(&files, stdin, ctx) {
            Ok(s) => s,
            Err(e) => return CompatResult::err(format!("jq: {}", e)),
        };
        let mut jp = JsonParser::new(&text);
        let mut vals = Vec::new();
        loop {
            jp.skip_ws();
            if jp.pos >= jp.bytes.len() {
                break;
            }
            match jp.parse_value(0) {
                Ok(v) => vals.push(v),
                Err(e) => return CompatResult::err(e),
            }
        }
        vals
    };

    let mut out: ShellOut = Vec::new();
    let mut last_val: Option<JsonVal> = None;
    for inp in inputs {
        let results = match jq_eval(&expr, &inp, &vars, 0) {
            Ok(r) => r,
            Err(e) => return CompatResult::err(e),
        };
        for r in results {
            let formatted = if raw_output {
                match &r {
                    JsonVal::Str(s) => s.clone(),
                    other => json_format(other, compact, sort_keys, 0),
                }
            } else {
                json_format(&r, compact, sort_keys, 0)
            };
            last_val = Some(r);
            out.extend(text_to_out(&formatted, color::TEXT_PRIMARY));
        }
    }

    let code = if exit_status {
        match last_val {
            None => 4,
            Some(JsonVal::Null | JsonVal::Bool(false)) => 1,
            Some(_) => 0,
        }
    } else {
        0
    };
    CompatResult {
        lines: out,
        exit_code: code,
        action: crate::shell::ShellAction::None,
    }
}

// ============================================================================
// 4B. Real Archives & Block Copy: RFC 1951/1952 gzip/gunzip/zcat, USTAR tar,
//     PKZIP zip/unzip, and dd
// ============================================================================

const MAX_INFLATE_BYTES: usize = 4 * 1024 * 1024;

/// RFC 1951 DEFLATE stored-block encoder (100% standards compliant, lossless).
fn deflate_stored(data: &[u8]) -> Vec<u8> {
    if data.is_empty() {
        return vec![0x01, 0x00, 0x00, 0xFF, 0xFF];
    }
    let mut out = Vec::with_capacity(data.len() + ((data.len() / 65535) + 1) * 5);
    let mut pos = 0usize;
    while pos < data.len() {
        let take = (data.len() - pos).min(65535);
        let is_final = pos + take >= data.len();
        out.push(if is_final { 0x01 } else { 0x00 });
        let len = take as u16;
        let nlen = !len;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&nlen.to_le_bytes());
        out.extend_from_slice(&data[pos..pos + take]);
        pos += take;
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    bit_buf: u32,
    bit_cnt: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            bit_buf: 0,
            bit_cnt: 0,
        }
    }

    fn read_bits(&mut self, n: u32) -> Result<u32, &'static str> {
        while self.bit_cnt < n {
            if self.pos >= self.data.len() {
                return Err("inflate: unexpected EOF in bitstream");
            }
            self.bit_buf |= (self.data[self.pos] as u32) << self.bit_cnt;
            self.pos += 1;
            self.bit_cnt += 8;
        }
        let val = self.bit_buf & ((1u32 << n) - 1);
        self.bit_buf >>= n;
        self.bit_cnt -= n;
        Ok(val)
    }

    fn read_bit(&mut self) -> Result<u32, &'static str> {
        self.read_bits(1)
    }

    fn align_byte(&mut self) {
        self.bit_buf = 0;
        self.bit_cnt = 0;
    }

    fn read_u16_le_aligned(&mut self) -> Result<u16, &'static str> {
        if self.pos + 2 > self.data.len() {
            return Err("inflate: unexpected EOF in stored header");
        }
        let v = u16::from_le_bytes([self.data[self.pos], self.data[self.pos + 1]]);
        self.pos += 2;
        Ok(v)
    }
}

struct HuffTable {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl HuffTable {
    fn build(lengths: &[u8]) -> Result<Self, &'static str> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if (l as usize) >= 16 {
                return Err("inflate: invalid Huffman code length");
            }
            if l > 0 {
                counts[l as usize] += 1;
            }
        }
        let mut offsets = [0usize; 16];
        let mut total = 0usize;
        for bits in 1..16 {
            offsets[bits] = total;
            total += counts[bits] as usize;
        }
        let mut symbols = vec![0u16; total];
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                let l = len as usize;
                symbols[offsets[l]] = sym as u16;
                offsets[l] += 1;
            }
        }
        Ok(Self { counts, symbols })
    }

    fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, &'static str> {
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0usize;
        for len in 1..16 {
            code |= br.read_bit()?;
            let cnt = self.counts[len] as u32;
            if code < first + cnt {
                return Ok(self.symbols[index + (code - first) as usize]);
            }
            index += cnt as usize;
            first = (first + cnt) << 1;
            code <<= 1;
        }
        Err("inflate: invalid Huffman symbol")
    }
}

/// Full RFC 1951 DEFLATE decompressor (stored + fixed Huffman + dynamic Huffman).
fn inflate_raw(data: &[u8]) -> Result<Vec<u8>, &'static str> {
    const LEN_BASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEN_EXTRA: [u32; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DIST_BASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DIST_EXTRA: [u32; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    const CL_ORDER: [usize; 19] = [
        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
    ];

    let mut br = BitReader::new(data);
    let mut out: Vec<u8> = Vec::new();

    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                br.align_byte();
                let len = br.read_u16_le_aligned()? as usize;
                let nlen = br.read_u16_le_aligned()?;
                if (len as u16) != !nlen {
                    return Err("inflate: stored block length mismatch");
                }
                if br.pos + len > br.data.len() {
                    return Err("inflate: truncated stored block");
                }
                if out.len() + len > MAX_INFLATE_BYTES {
                    return Err("inflate: output exceeds safety cap");
                }
                out.extend_from_slice(&br.data[br.pos..br.pos + len]);
                br.pos += len;
            }
            1 | 2 => {
                let (lit_tab, dist_tab) = if btype == 1 {
                    let mut lit_lens = [0u8; 288];
                    for x in &mut lit_lens[0..=143] {
                        *x = 8;
                    }
                    for x in &mut lit_lens[144..=255] {
                        *x = 9;
                    }
                    for x in &mut lit_lens[256..=279] {
                        *x = 7;
                    }
                    for x in &mut lit_lens[280..=287] {
                        *x = 8;
                    }
                    let dist_lens = [5u8; 32];
                    (HuffTable::build(&lit_lens)?, HuffTable::build(&dist_lens)?)
                } else {
                    let hlit = (br.read_bits(5)? as usize) + 257;
                    let hdist = (br.read_bits(5)? as usize) + 1;
                    let hclen = (br.read_bits(4)? as usize) + 4;
                    let mut cl_lens = [0u8; 19];
                    for k in 0..hclen {
                        cl_lens[CL_ORDER[k]] = br.read_bits(3)? as u8;
                    }
                    let cl_tab = HuffTable::build(&cl_lens)?;
                    let total_codes = hlit + hdist;
                    let mut lens = Vec::with_capacity(total_codes);
                    while lens.len() < total_codes {
                        let sym = cl_tab.decode(&mut br)?;
                        match sym {
                            0..=15 => lens.push(sym as u8),
                            16 => {
                                let rep = (br.read_bits(2)? as usize) + 3;
                                let prev = *lens.last().ok_or("inflate: repeat without prev")?;
                                for _ in 0..rep {
                                    if lens.len() < total_codes {
                                        lens.push(prev);
                                    }
                                }
                            }
                            17 => {
                                let rep = (br.read_bits(3)? as usize) + 3;
                                for _ in 0..rep {
                                    if lens.len() < total_codes {
                                        lens.push(0);
                                    }
                                }
                            }
                            18 => {
                                let rep = (br.read_bits(7)? as usize) + 11;
                                for _ in 0..rep {
                                    if lens.len() < total_codes {
                                        lens.push(0);
                                    }
                                }
                            }
                            _ => return Err("inflate: invalid code-length symbol"),
                        }
                    }
                    (
                        HuffTable::build(&lens[..hlit])?,
                        HuffTable::build(&lens[hlit..hlit + hdist])?,
                    )
                };

                loop {
                    let sym = lit_tab.decode(&mut br)?;
                    if sym < 256 {
                        if out.len() >= MAX_INFLATE_BYTES {
                            return Err("inflate: output exceeds safety cap");
                        }
                        out.push(sym as u8);
                    } else if sym == 256 {
                        break;
                    } else if sym <= 285 {
                        let l_idx = (sym - 257) as usize;
                        let length =
                            (LEN_BASE[l_idx] as usize) + (br.read_bits(LEN_EXTRA[l_idx])? as usize);
                        let d_sym = dist_tab.decode(&mut br)? as usize;
                        if d_sym >= 30 {
                            return Err("inflate: invalid distance symbol");
                        }
                        let dist = (DIST_BASE[d_sym] as usize)
                            + (br.read_bits(DIST_EXTRA[d_sym])? as usize);
                        if dist == 0 || dist > out.len() {
                            return Err("inflate: distance out of bounds");
                        }
                        if out.len() + length > MAX_INFLATE_BYTES {
                            return Err("inflate: output exceeds safety cap");
                        }
                        for _ in 0..length {
                            let b = out[out.len() - dist];
                            out.push(b);
                        }
                    } else {
                        return Err("inflate: invalid literal/length symbol");
                    }
                }
            }
            _ => return Err("inflate: reserved block type 3"),
        }
        if bfinal != 0 {
            break;
        }
    }
    Ok(out)
}

fn gzip_compress(data: &[u8], orig_name: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 32);
    let flg: u8 = if orig_name.is_some() { 0x08 } else { 0x00 };
    out.push(0x1F);
    out.push(0x8B);
    out.push(0x08); // DEFLATE
    out.push(flg);
    let mtime = rtc::unix_timestamp() as u32;
    out.extend_from_slice(&mtime.to_le_bytes());
    out.push(0x00); // XFL
    out.push(0x03); // OS = Unix
    if let Some(name) = orig_name {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
    }
    let body = deflate_stored(data);
    out.extend_from_slice(&body);
    let crc = ieee_crc32(data);
    let isize_val = (data.len() as u32).to_le_bytes();
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&isize_val);
    out
}

fn gzip_decompress(data: &[u8]) -> Result<(Vec<u8>, Option<String>), &'static str> {
    if data.len() < 18 {
        return Err("gzip: file too short");
    }
    if data[0] != 0x1F || data[1] != 0x8B {
        return Err("gzip: not in gzip format");
    }
    if data[2] != 0x08 {
        return Err("gzip: unsupported compression method");
    }
    let flg = data[3];
    let mut pos = 10usize;
    if (flg & 0x04) != 0 {
        if pos + 2 > data.len() {
            return Err("gzip: truncated FEXTRA");
        }
        let xlen = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2 + xlen;
    }
    let mut fname: Option<String> = None;
    if (flg & 0x08) != 0 {
        let start = pos;
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        if pos >= data.len() {
            return Err("gzip: unterminated FNAME");
        }
        fname = Some(String::from_utf8_lossy(&data[start..pos]).into_owned());
        pos += 1;
    }
    if (flg & 0x10) != 0 {
        while pos < data.len() && data[pos] != 0 {
            pos += 1;
        }
        if pos >= data.len() {
            return Err("gzip: unterminated FCOMMENT");
        }
        pos += 1;
    }
    if (flg & 0x02) != 0 {
        pos += 2;
    }
    if pos + 8 > data.len() {
        return Err("gzip: truncated archive");
    }
    let trailer = data.len() - 8;
    let payload = inflate_raw(&data[pos..trailer])?;
    let expected_crc = u32::from_le_bytes([
        data[trailer],
        data[trailer + 1],
        data[trailer + 2],
        data[trailer + 3],
    ]);
    let expected_isize = u32::from_le_bytes([
        data[trailer + 4],
        data[trailer + 5],
        data[trailer + 6],
        data[trailer + 7],
    ]);
    if ieee_crc32(&payload) != expected_crc {
        return Err("gzip: CRC32 checksum mismatch");
    }
    if (payload.len() as u32) != expected_isize {
        return Err("gzip: ISIZE length mismatch");
    }
    Ok((payload, fname))
}

fn cmd_gzip(
    args: &[String],
    stdin: Option<&str>,
    ctx: &ShellContext<'_>,
    default_decomp: bool,
    default_stdout: bool,
) -> CompatResult {
    let mut decomp = default_decomp;
    let mut to_stdout = default_stdout;
    let mut keep = default_stdout;
    let mut test_only = false;
    let mut list_info = false;
    let mut files: Vec<String> = Vec::new();

    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                match b {
                    b'd' => decomp = true,
                    b'c' => to_stdout = true,
                    b'k' => keep = true,
                    b't' => {
                        decomp = true;
                        test_only = true;
                    }
                    b'l' => list_info = true,
                    b'f' | b'v' | b'q' | b'1'..=b'9' => {}
                    _ => {}
                }
            }
        } else {
            files.push(a.clone());
        }
    }

    if list_info {
        let mut out: ShellOut = vec![(
            String::from("  compressed uncompressed  ratio uncompressed_name"),
            color::TERM_CYAN,
        )];
        for f in &files {
            let Some(bytes) = ctx.read_file_bytes(f) else {
                return CompatResult::err(format!("gzip: {}: No such file or directory", f));
            };
            let (plain, fname) = match gzip_decompress(&bytes) {
                Ok(v) => v,
                Err(e) => return CompatResult::err(format!("{}: {}", f, e)),
            };
            let ratio_pct = if plain.is_empty() {
                0i64
            } else {
                100 - ((bytes.len() as i64 * 100) / (plain.len() as i64))
            };
            let uname = fname.unwrap_or_else(|| {
                String::from(f.strip_suffix(".gz").unwrap_or(f.as_str()))
            });
            out.push((
                format!("{:>12} {:>12} {:>5}% {}", bytes.len(), plain.len(), ratio_pct, uname),
                color::TEXT_PRIMARY,
            ));
        }
        return CompatResult::ok(out);
    }

    if files.is_empty() {
        let raw = stdin.unwrap_or("").as_bytes();
        if decomp {
            match gzip_decompress(raw) {
                Ok((plain, _)) => {
                    if test_only {
                        return CompatResult::empty_ok();
                    }
                    let s = String::from_utf8_lossy(&plain);
                    return CompatResult::ok(text_to_out(&s, color::TEXT_PRIMARY));
                }
                Err(e) => return CompatResult::err(e),
            }
        } else {
            let gz = gzip_compress(raw, None);
            return CompatResult::ok_line(
                format!("gzip: compressed {} B -> {} B", raw.len(), gz.len()),
                color::TERM_GREEN,
            );
        }
    }

    let mut out: ShellOut = Vec::new();
    for f in &files {
        let abs = ctx.resolve_path(f);
        let Some(bytes) = ctx.read_file_bytes(f) else {
            return CompatResult::err(format!("gzip: {}: No such file or directory", f));
        };
        if decomp {
            let (plain, _) = match gzip_decompress(&bytes) {
                Ok(v) => v,
                Err(e) => return CompatResult::err(format!("{}: {}", f, e)),
            };
            if test_only {
                continue;
            }
            if to_stdout {
                let s = String::from_utf8_lossy(&plain);
                out.extend(text_to_out(&s, color::TEXT_PRIMARY));
            } else {
                let out_path = if let Some(s) = abs.strip_suffix(".gz") {
                    String::from(s)
                } else if let Some(s) = abs.strip_suffix(".tgz") {
                    format!("{}.tar", s)
                } else {
                    format!("{}.out", abs)
                };
                if let Err(e) = ctx.write_file_bytes(&out_path, &plain) {
                    return CompatResult::err(format!("gunzip: {}: {}", out_path, e));
                }
                if !keep {
                    let _ = fs::remove(ctx.to_fs_path(&abs));
                }
            }
        } else {
            let leaf = abs.rsplit('/').next();
            let gz = gzip_compress(&bytes, leaf);
            if to_stdout {
                let s = String::from_utf8_lossy(&gz);
                out.extend(text_to_out(&s, color::TEXT_PRIMARY));
            } else {
                let out_path = format!("{}.gz", abs);
                if let Err(e) = ctx.write_file_bytes(&out_path, &gz) {
                    return CompatResult::err(format!("gzip: {}: {}", out_path, e));
                }
                if !keep {
                    let _ = fs::remove(ctx.to_fs_path(&abs));
                }
            }
        }
    }
    CompatResult::ok(out)
}

// ----------------------------------------------------------------------------
// POSIX USTAR `tar` (512-byte headers + checksums + optional `-z` gzip)
// ----------------------------------------------------------------------------

fn write_tar_octal(dst: &mut [u8], val: u64) {
    let width = dst.len().saturating_sub(1);
    let s = format!("{:0width$o}", val, width = width);
    let sb = s.as_bytes();
    let start = sb.len().saturating_sub(width);
    for (i, &b) in sb[start..].iter().enumerate() {
        if i < width {
            dst[i] = b;
        }
    }
    if let Some(last) = dst.last_mut() {
        *last = 0;
    }
}

fn parse_tar_octal(field: &[u8]) -> u64 {
    let mut val = 0u64;
    for &b in field {
        if b == 0 || b == b' ' {
            if val > 0 {
                break;
            }
            continue;
        }
        if (b'0'..=b'7').contains(&b) {
            val = (val << 3) | ((b - b'0') as u64);
        } else {
            break;
        }
    }
    val
}

fn tar_cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn build_ustar_header(name: &str, size: u64, is_dir: bool) -> [u8; 512] {
    let mut hdr = [0u8; 512];
    let clean = name.trim_start_matches('/');
    let (prefix, short_name) = if clean.len() <= 100 {
        ("", clean)
    } else if let Some(split) = clean[..clean.len().min(155)].rfind('/') {
        (&clean[..split], &clean[split + 1..])
    } else {
        ("", &clean[..100])
    };
    let nb = short_name.as_bytes();
    let nlen = nb.len().min(100);
    hdr[0..nlen].copy_from_slice(&nb[..nlen]);

    write_tar_octal(&mut hdr[100..108], if is_dir { 0o755 } else { 0o644 });
    write_tar_octal(&mut hdr[108..116], 0);
    write_tar_octal(&mut hdr[116..124], 0);
    write_tar_octal(&mut hdr[124..136], if is_dir { 0 } else { size });
    write_tar_octal(&mut hdr[136..148], rtc::unix_timestamp().max(0) as u64);
    hdr[148..156].fill(b' ');
    hdr[156] = if is_dir { b'5' } else { b'0' };
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[265..269].copy_from_slice(b"wmos");
    hdr[297..301].copy_from_slice(b"wmos");
    if !prefix.is_empty() {
        let pb = prefix.as_bytes();
        let plen = pb.len().min(155);
        hdr[345..345 + plen].copy_from_slice(&pb[..plen]);
    }
    let chksum: u64 = hdr.iter().map(|&b| b as u64).sum();
    let mut chk_buf = [0u8; 7];
    write_tar_octal(&mut chk_buf, chksum);
    hdr[148..155].copy_from_slice(&chk_buf);
    hdr[155] = b' ';
    hdr
}

fn verify_tar_checksum(hdr: &[u8; 512]) -> bool {
    let expected = parse_tar_octal(&hdr[148..156]);
    let mut actual: u64 = 0;
    for (i, &b) in hdr.iter().enumerate() {
        if (148..156).contains(&i) {
            actual += b' ' as u64;
        } else {
            actual += b as u64;
        }
    }
    actual == expected
}

fn resolve_under(base: &str, rel: &str, ctx: &ShellContext<'_>) -> String {
    if rel.starts_with('/') {
        ctx.resolve_path(rel)
    } else if base == "/" {
        ctx.resolve_path(&format!("/{}", rel))
    } else {
        ctx.resolve_path(&format!("{}/{}", base.trim_end_matches('/'), rel))
    }
}

fn sanitize_archive_member(name: &str) -> Option<String> {
    let mut parts = Vec::new();
    for seg in name.trim_start_matches('/').split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return None;
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn cmd_tar(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut mode: char = '\0';
    let mut verbose = false;
    let mut use_gzip = false;
    let mut archive_path: Option<String> = None;
    let mut chdir: Option<String> = None;
    let mut members: Vec<String> = Vec::new();

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        let is_flag_group = a.starts_with('-') && a.len() > 1
            || (i == 0
                && !a.is_empty()
                && a.bytes()
                    .all(|b| matches!(b, b'c' | b'x' | b't' | b'v' | b'z' | b'f')));
        if is_flag_group && mode == '\0' || (a.starts_with('-') && a.len() > 1) {
            let trimmed = a.trim_start_matches('-');
            let bytes = trimmed.as_bytes();
            let mut j = 0usize;
            while j < bytes.len() {
                match bytes[j] {
                    b'c' => mode = 'c',
                    b'x' => mode = 'x',
                    b't' => mode = 't',
                    b'v' => verbose = true,
                    b'z' => use_gzip = true,
                    b'f' => {
                        if j + 1 < bytes.len() {
                            archive_path = Some(String::from(&trimmed[j + 1..]));
                        } else if i + 1 < args.len() {
                            i += 1;
                            archive_path = Some(args[i].clone());
                        } else {
                            return CompatResult::err("tar: option -f requires an archive path");
                        }
                        break;
                    }
                    b'C' => {
                        if j + 1 < bytes.len() {
                            chdir = Some(String::from(&trimmed[j + 1..]));
                        } else if i + 1 < args.len() {
                            i += 1;
                            chdir = Some(args[i].clone());
                        } else {
                            return CompatResult::err("tar: option -C requires a directory");
                        }
                        break;
                    }
                    _ => {}
                }
                j += 1;
            }
            i += 1;
            continue;
        }
        members.push(args[i].clone());
        i += 1;
    }

    let Some(arch) = archive_path else {
        return CompatResult::err("usage: tar -[c|x|t][v][z]f ARCHIVE [-C DIR] [FILE...]");
    };
    let base_dir = chdir
        .as_deref()
        .map(|d| ctx.resolve_path(d))
        .unwrap_or_else(|| ctx.cwd.clone());

    match mode {
        'c' => {
            if members.is_empty() {
                return CompatResult::err("tar: cowardly refusing to create an empty archive");
            }
            let mut tar_bytes: Vec<u8> = Vec::new();
            let mut out: ShellOut = Vec::new();
            for m in &members {
                let full = resolve_under(&base_dir, m, ctx);
                if let Some(data) = ctx.read_file_bytes(&full) {
                    let stored_name = m.trim_start_matches('/');
                    let hdr = build_ustar_header(stored_name, data.len() as u64, false);
                    tar_bytes.extend_from_slice(&hdr);
                    tar_bytes.extend_from_slice(&data);
                    let rem = data.len() % 512;
                    if rem != 0 {
                        tar_bytes.resize(tar_bytes.len() + (512 - rem), 0);
                    }
                    if verbose {
                        out.push((String::from(stored_name), color::TEXT_PRIMARY));
                    }
                } else {
                    // Check if directory with files underneath
                    let sub_files = collect_recursive_files(&full, ctx);
                    if sub_files.is_empty() {
                        return CompatResult::err(format!("tar: {}: Cannot stat: No such file", m));
                    }
                    let base_prefix = if base_dir == "/" {
                        String::from("/")
                    } else {
                        format!("{}/", base_dir.trim_end_matches('/'))
                    };
                    for sf in sub_files {
                        if let Some(data) = ctx.read_file_bytes(&sf) {
                            let rel = sf
                                .strip_prefix(&base_prefix)
                                .unwrap_or(sf.trim_start_matches('/'));
                            let hdr = build_ustar_header(rel, data.len() as u64, false);
                            tar_bytes.extend_from_slice(&hdr);
                            tar_bytes.extend_from_slice(&data);
                            let rem = data.len() % 512;
                            if rem != 0 {
                                tar_bytes.resize(tar_bytes.len() + (512 - rem), 0);
                            }
                            if verbose {
                                out.push((String::from(rel), color::TEXT_PRIMARY));
                            }
                        }
                    }
                }
            }
            // End-of-archive: two 512-byte zero blocks
            tar_bytes.resize(tar_bytes.len() + 1024, 0);
            let final_bytes = if use_gzip {
                gzip_compress(&tar_bytes, None)
            } else {
                tar_bytes
            };
            if let Err(e) = ctx.write_file_bytes(&arch, &final_bytes) {
                return CompatResult::err(format!("tar: {}: {}", arch, e));
            }
            CompatResult::ok(out)
        }
        't' | 'x' => {
            let Some(raw) = ctx.read_file_bytes(&arch) else {
                return CompatResult::err(format!("tar: {}: Cannot open: No such file", arch));
            };
            let is_gz = use_gzip || (raw.len() >= 2 && raw[0] == 0x1F && raw[1] == 0x8B);
            let tar_data = if is_gz {
                match gzip_decompress(&raw) {
                    Ok((p, _)) => p,
                    Err(e) => return CompatResult::err(format!("tar: {}", e)),
                }
            } else {
                raw
            };
            let mut pos = 0usize;
            let mut out: ShellOut = Vec::new();
            while pos + 512 <= tar_data.len() {
                let mut hdr = [0u8; 512];
                hdr.copy_from_slice(&tar_data[pos..pos + 512]);
                pos += 512;
                if hdr.iter().all(|&b| b == 0) {
                    break;
                }
                if !verify_tar_checksum(&hdr) {
                    return CompatResult::err("tar: header checksum verification failed");
                }
                let name_part = tar_cstr(&hdr[0..100]);
                let prefix_part = tar_cstr(&hdr[345..500]);
                let full_name = if prefix_part.is_empty() {
                    name_part
                } else {
                    format!("{}/{}", prefix_part, name_part)
                };
                let size = parse_tar_octal(&hdr[124..136]) as usize;
                let typeflag = hdr[156];
                if pos + size > tar_data.len() {
                    return CompatResult::err("tar: unexpected EOF in archive member");
                }
                let data_slice = &tar_data[pos..pos + size];
                let padded = (size + 511) & !511;
                pos = (pos + padded).min(tar_data.len());

                if !members.is_empty() && !members.iter().any(|m| full_name == *m || full_name.starts_with(&format!("{}/", m))) {
                    continue;
                }

                if mode == 't' {
                    if verbose {
                        let kind = if typeflag == b'5' { "drwxr-xr-x" } else { "-rw-r--r--" };
                        out.push((
                            format!("{} wmos/wmos {:>8} {}", kind, size, full_name),
                            color::TEXT_PRIMARY,
                        ));
                    } else {
                        out.push((full_name, color::TEXT_PRIMARY));
                    }
                } else {
                    let Some(safe_rel) = sanitize_archive_member(&full_name) else {
                        return CompatResult::err(format!("tar: unsafe path '{}'", full_name));
                    };
                    let dest = resolve_under(&base_dir, &safe_rel, ctx);
                    if typeflag == b'5' || full_name.ends_with('/') {
                        let _ = fs::mkdir(ctx.to_fs_path(&dest));
                    } else {
                        if let Err(e) = ctx.write_file_bytes(&dest, data_slice) {
                            return CompatResult::err(format!("tar: {}: {}", dest, e));
                        }
                    }
                    if verbose {
                        out.push((safe_rel, color::TEXT_PRIMARY));
                    }
                }
            }
            CompatResult::ok(out)
        }
        _ => CompatResult::err("tar: must specify one of -c, -x, or -t"),
    }
}

// ----------------------------------------------------------------------------
// PKZIP `zip` & `unzip` (Local Headers + Central Directory + EOCD + CRC-32)
// ----------------------------------------------------------------------------

fn cmd_zip(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut recursive = false;
    let mut quiet = false;
    let mut pos_args: Vec<String> = Vec::new();
    for a in args {
        if a.starts_with('-') && a.len() > 1 {
            for &b in &a.as_bytes()[1..] {
                match b {
                    b'r' => recursive = true,
                    b'q' => quiet = true,
                    _ => {}
                }
            }
        } else {
            pos_args.push(a.clone());
        }
    }
    if pos_args.len() < 2 {
        return CompatResult::err("usage: zip [-r] [-q] ARCHIVE.zip FILE...");
    }
    let mut arch_name = pos_args[0].clone();
    if !arch_name.ends_with(".zip") {
        arch_name.push_str(".zip");
    }

    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    for target in &pos_args[1..] {
        let abs = ctx.resolve_path(target);
        if let Some(data) = ctx.read_file_bytes(&abs) {
            let entry_name = target.trim_start_matches('/');
            entries.push((String::from(entry_name), data));
        } else if recursive {
            let files = collect_recursive_files(&abs, ctx);
            if files.is_empty() {
                return CompatResult::err(format!("zip: {}: No such file or directory", target));
            }
            for f in files {
                if let Some(data) = ctx.read_file_bytes(&f) {
                    entries.push((String::from(f.trim_start_matches('/')), data));
                }
            }
        } else {
            return CompatResult::err(format!("zip: {}: No such file or directory", target));
        }
    }

    let mut zip_buf: Vec<u8> = Vec::new();
    let mut cd_buf: Vec<u8> = Vec::new();
    let mut out: ShellOut = Vec::new();

    for (name, data) in &entries {
        let local_offset = zip_buf.len() as u32;
        let crc = ieee_crc32(data);
        let size = data.len() as u32;
        let nb = name.as_bytes();
        let nlen = nb.len() as u16;

        // Local file header (30 bytes + name + data)
        zip_buf.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        zip_buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
        zip_buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        zip_buf.extend_from_slice(&0u16.to_le_bytes()); // method = STORE (0)
        zip_buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
        zip_buf.extend_from_slice(&0x5421u16.to_le_bytes()); // mod date
        zip_buf.extend_from_slice(&crc.to_le_bytes());
        zip_buf.extend_from_slice(&size.to_le_bytes());
        zip_buf.extend_from_slice(&size.to_le_bytes());
        zip_buf.extend_from_slice(&nlen.to_le_bytes());
        zip_buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        zip_buf.extend_from_slice(nb);
        zip_buf.extend_from_slice(data);

        // Central directory header (46 bytes + name)
        cd_buf.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        cd_buf.extend_from_slice(&20u16.to_le_bytes()); // version made by
        cd_buf.extend_from_slice(&20u16.to_le_bytes()); // version needed
        cd_buf.extend_from_slice(&0u16.to_le_bytes()); // flags
        cd_buf.extend_from_slice(&0u16.to_le_bytes()); // method = STORE
        cd_buf.extend_from_slice(&0u16.to_le_bytes()); // mod time
        cd_buf.extend_from_slice(&0x5421u16.to_le_bytes()); // mod date
        cd_buf.extend_from_slice(&crc.to_le_bytes());
        cd_buf.extend_from_slice(&size.to_le_bytes());
        cd_buf.extend_from_slice(&size.to_le_bytes());
        cd_buf.extend_from_slice(&nlen.to_le_bytes());
        cd_buf.extend_from_slice(&0u16.to_le_bytes()); // extra len
        cd_buf.extend_from_slice(&0u16.to_le_bytes()); // comment len
        cd_buf.extend_from_slice(&0u16.to_le_bytes()); // disk start
        cd_buf.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        cd_buf.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        cd_buf.extend_from_slice(&local_offset.to_le_bytes());
        cd_buf.extend_from_slice(nb);

        if !quiet {
            out.push((format!("  adding: {} (stored 0%)", name), color::TEXT_PRIMARY));
        }
    }

    let cd_offset = zip_buf.len() as u32;
    let cd_size = cd_buf.len() as u32;
    zip_buf.extend_from_slice(&cd_buf);

    // End of Central Directory (22 bytes)
    let count = entries.len() as u16;
    zip_buf.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes()); // disk num
    zip_buf.extend_from_slice(&0u16.to_le_bytes()); // disk start
    zip_buf.extend_from_slice(&count.to_le_bytes());
    zip_buf.extend_from_slice(&count.to_le_bytes());
    zip_buf.extend_from_slice(&cd_size.to_le_bytes());
    zip_buf.extend_from_slice(&cd_offset.to_le_bytes());
    zip_buf.extend_from_slice(&0u16.to_le_bytes()); // comment len

    if let Err(e) = ctx.write_file_bytes(&arch_name, &zip_buf) {
        return CompatResult::err(format!("zip: {}: {}", arch_name, e));
    }
    CompatResult::ok(out)
}

struct ZipEntry {
    name: String,
    method: u16,
    crc32: u32,
    comp_size: usize,
    uncomp_size: usize,
    local_offset: usize,
}

fn parse_zip_directory(data: &[u8]) -> Result<Vec<ZipEntry>, &'static str> {
    if data.len() < 22 {
        return Err("unzip: archive too small");
    }
    // Locate EOCD signature 0x06054B50 searching backward
    let search_start = data.len().saturating_sub(65557);
    let mut eocd_pos = None;
    let mut p = data.len() - 22;
    loop {
        if &data[p..p + 4] == &[0x50, 0x4B, 0x05, 0x06] {
            eocd_pos = Some(p);
            break;
        }
        if p == search_start {
            break;
        }
        p -= 1;
    }
    let eocd = eocd_pos.ok_or("unzip: End-of-Central-Directory signature not found")?;
    let total_entries = u16::from_le_bytes([data[eocd + 10], data[eocd + 11]]) as usize;
    let cd_offset = u32::from_le_bytes([
        data[eocd + 16],
        data[eocd + 17],
        data[eocd + 18],
        data[eocd + 19],
    ]) as usize;

    let mut entries = Vec::with_capacity(total_entries);
    let mut pos = cd_offset;
    for _ in 0..total_entries {
        if pos + 46 > data.len() || &data[pos..pos + 4] != &[0x50, 0x4B, 0x01, 0x02] {
            return Err("unzip: corrupt central directory entry");
        }
        let method = u16::from_le_bytes([data[pos + 10], data[pos + 11]]);
        let crc32 = u32::from_le_bytes([
            data[pos + 16],
            data[pos + 17],
            data[pos + 18],
            data[pos + 19],
        ]);
        let comp_size = u32::from_le_bytes([
            data[pos + 20],
            data[pos + 21],
            data[pos + 22],
            data[pos + 23],
        ]) as usize;
        let uncomp_size = u32::from_le_bytes([
            data[pos + 24],
            data[pos + 25],
            data[pos + 26],
            data[pos + 27],
        ]) as usize;
        let nlen = u16::from_le_bytes([data[pos + 28], data[pos + 29]]) as usize;
        let xlen = u16::from_le_bytes([data[pos + 30], data[pos + 31]]) as usize;
        let clen = u16::from_le_bytes([data[pos + 32], data[pos + 33]]) as usize;
        let local_offset = u32::from_le_bytes([
            data[pos + 42],
            data[pos + 43],
            data[pos + 44],
            data[pos + 45],
        ]) as usize;
        if pos + 46 + nlen + xlen + clen > data.len() {
            return Err("unzip: truncated central directory entry");
        }
        let name = String::from_utf8_lossy(&data[pos + 46..pos + 46 + nlen]).into_owned();
        entries.push(ZipEntry {
            name,
            method,
            crc32,
            comp_size,
            uncomp_size,
            local_offset,
        });
        pos += 46 + nlen + xlen + clen;
    }
    Ok(entries)
}

fn extract_zip_entry(data: &[u8], ent: &ZipEntry) -> Result<Vec<u8>, &'static str> {
    let off = ent.local_offset;
    if off + 30 > data.len() || &data[off..off + 4] != &[0x50, 0x4B, 0x03, 0x04] {
        return Err("unzip: corrupt local file header");
    }
    let nlen = u16::from_le_bytes([data[off + 26], data[off + 27]]) as usize;
    let xlen = u16::from_le_bytes([data[off + 28], data[off + 29]]) as usize;
    let payload_start = off + 30 + nlen + xlen;
    if payload_start + ent.comp_size > data.len() {
        return Err("unzip: truncated file payload");
    }
    let comp = &data[payload_start..payload_start + ent.comp_size];
    let plain = match ent.method {
        0 => comp.to_vec(),
        8 => inflate_raw(comp)?,
        _ => return Err("unzip: unsupported compression method"),
    };
    if ieee_crc32(&plain) != ent.crc32 {
        return Err("unzip: CRC-32 mismatch");
    }
    Ok(plain)
}

fn cmd_unzip(args: &[String], ctx: &ShellContext<'_>) -> CompatResult {
    let mut list_only = false;
    let mut to_stdout = false;
    let mut quiet = false;
    let mut dest_dir: Option<String> = None;
    let mut arch_path: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "-l" {
            list_only = true;
            i += 1;
        } else if a == "-p" {
            to_stdout = true;
            i += 1;
        } else if a == "-q" {
            quiet = true;
            i += 1;
        } else if a == "-o" {
            i += 1;
        } else if a == "-d" && i + 1 < args.len() {
            dest_dir = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(rest) = a.strip_prefix("-d") {
            dest_dir = Some(String::from(rest));
            i += 1;
        } else if arch_path.is_none() {
            arch_path = Some(args[i].clone());
            i += 1;
        } else {
            i += 1;
        }
    }

    let Some(arch) = arch_path else {
        return CompatResult::err("usage: unzip [-l] [-p] [-q] [-d DIR] ARCHIVE.zip");
    };
    let Some(bytes) = ctx.read_file_bytes(&arch) else {
        return CompatResult::err(format!("unzip: cannot find {}", arch));
    };
    let entries = match parse_zip_directory(&bytes) {
        Ok(e) => e,
        Err(e) => return CompatResult::err(e),
    };

    if list_only {
        let mut out: ShellOut = vec![
            (format!("Archive:  {}", arch), color::TERM_CYAN),
            (String::from("  Length      Name"), color::TEXT_MUTED),
            (String::from("---------    ----"), color::TEXT_MUTED),
        ];
        let mut total = 0usize;
        for e in &entries {
            total += e.uncomp_size;
            out.push((format!("{:>9}    {}", e.uncomp_size, e.name), color::TEXT_PRIMARY));
        }
        out.push((String::from("---------    ----"), color::TEXT_MUTED));
        out.push((
            format!("{:>9}    {} file(s)", total, entries.len()),
            color::TERM_GREEN,
        ));
        return CompatResult::ok(out);
    }

    let base_dir = dest_dir
        .as_deref()
        .map(|d| ctx.resolve_path(d))
        .unwrap_or_else(|| ctx.cwd.clone());
    let mut out: ShellOut = Vec::new();
    for e in &entries {
        if e.name.ends_with('/') {
            if !to_stdout {
                if let Some(safe) = sanitize_archive_member(&e.name) {
                    let dest = resolve_under(&base_dir, &safe, ctx);
                    let _ = fs::mkdir(ctx.to_fs_path(&dest));
                }
            }
            continue;
        }
        let plain = match extract_zip_entry(&bytes, e) {
            Ok(p) => p,
            Err(err) => return CompatResult::err(format!("{}: {}", e.name, err)),
        };
        if to_stdout {
            let s = String::from_utf8_lossy(&plain);
            out.extend(text_to_out(&s, color::TEXT_PRIMARY));
        } else {
            let Some(safe) = sanitize_archive_member(&e.name) else {
                return CompatResult::err(format!("unzip: unsafe path '{}'", e.name));
            };
            let dest = resolve_under(&base_dir, &safe, ctx);
            if let Err(err) = ctx.write_file_bytes(&dest, &plain) {
                return CompatResult::err(format!("unzip: {}: {}", dest, err));
            }
            if !quiet {
                out.push((format!(" extracting: {}", dest), color::TEXT_PRIMARY));
            }
        }
    }
    CompatResult::ok(out)
}

// ----------------------------------------------------------------------------
// dd (block device / VFS / /dev/zero / /dev/urandom / /dev/null copier)
// ----------------------------------------------------------------------------

fn cmd_dd(args: &[String], stdin: Option<&str>, ctx: &ShellContext<'_>) -> CompatResult {
    let mut if_path: Option<String> = None;
    let mut of_path: Option<String> = None;
    let mut ibs = 512usize;
    let mut obs = 512usize;
    let mut count: Option<usize> = None;
    let mut skip = 0usize;
    let mut seek = 0usize;
    let mut conv_ucase = false;
    let mut conv_lcase = false;
    let mut conv_notrunc = false;
    let mut conv_sync = false;
    let mut status_none = false;
    let mut status_noxfer = false;

    for a in args {
        if let Some(v) = a.strip_prefix("if=") {
            if_path = Some(String::from(v));
        } else if let Some(v) = a.strip_prefix("of=") {
            of_path = Some(String::from(v));
        } else if let Some(v) = a.strip_prefix("bs=") {
            let Some(sz) = parse_size_suffix(v) else {
                return CompatResult::err(format!("dd: invalid bs={}", v));
            };
            ibs = sz.max(1);
            obs = sz.max(1);
        } else if let Some(v) = a.strip_prefix("ibs=") {
            ibs = parse_size_suffix(v).unwrap_or(512).max(1);
        } else if let Some(v) = a.strip_prefix("obs=") {
            obs = parse_size_suffix(v).unwrap_or(512).max(1);
        } else if let Some(v) = a.strip_prefix("count=") {
            count = parse_size_suffix(v);
        } else if let Some(v) = a.strip_prefix("skip=") {
            skip = parse_size_suffix(v).unwrap_or(0);
        } else if let Some(v) = a.strip_prefix("seek=") {
            seek = parse_size_suffix(v).unwrap_or(0);
        } else if let Some(v) = a.strip_prefix("conv=") {
            for c in v.split(',') {
                match c {
                    "ucase" => conv_ucase = true,
                    "lcase" => conv_lcase = true,
                    "notrunc" => conv_notrunc = true,
                    "sync" => conv_sync = true,
                    _ => {}
                }
            }
        } else if let Some(v) = a.strip_prefix("status=") {
            match v {
                "none" => status_none = true,
                "noxfer" => status_noxfer = true,
                _ => {}
            }
        }
    }

    const MAX_DD_BYTES: usize = 2 * 1024 * 1024;
    let mut data: Vec<u8> = match if_path.as_deref() {
        Some("/dev/zero") => {
            let n = count.unwrap_or(1).saturating_mul(ibs).min(MAX_DD_BYTES);
            vec![0u8; n]
        }
        Some("/dev/urandom") | Some("/dev/random") => {
            let n = count.unwrap_or(1).saturating_mul(ibs).min(MAX_DD_BYTES);
            let mut buf = vec![0u8; n];
            crypto::csprng_fill(&mut buf);
            buf
        }
        Some("/dev/null") => Vec::new(),
        Some(path) => {
            let Some(all) = ctx.read_file_bytes(path) else {
                return CompatResult::err(format!("dd: failed to open '{}': No such file", path));
            };
            let start = skip.saturating_mul(ibs).min(all.len());
            let end = match count {
                Some(c) => start.saturating_add(c.saturating_mul(ibs)).min(all.len()),
                None => all.len(),
            };
            all[start..end].to_vec()
        }
        None => {
            let all = stdin.unwrap_or("").as_bytes();
            let start = skip.saturating_mul(ibs).min(all.len());
            let end = match count {
                Some(c) => start.saturating_add(c.saturating_mul(ibs)).min(all.len()),
                None => all.len(),
            };
            all[start..end].to_vec()
        }
    };

    if conv_sync && !data.is_empty() && data.len() % ibs != 0 {
        let pad = ibs - (data.len() % ibs);
        data.resize(data.len() + pad, 0);
    }
    if conv_ucase {
        for b in &mut data {
            b.make_ascii_uppercase();
        }
    } else if conv_lcase {
        for b in &mut data {
            b.make_ascii_lowercase();
        }
    }

    let total_bytes = data.len();
    let full_in = total_bytes / ibs;
    let part_in = usize::from(total_bytes % ibs != 0);
    let full_out = total_bytes / obs;
    let part_out = usize::from(total_bytes % obs != 0);

    let mut out: ShellOut = Vec::new();
    match of_path.as_deref() {
        Some("/dev/null") => {}
        Some(path) => {
            let seek_bytes = seek.saturating_mul(obs);
            let final_buf = if seek_bytes > 0 || conv_notrunc {
                let mut existing = ctx.read_file_bytes(path).unwrap_or_default();
                let needed = seek_bytes.saturating_add(data.len());
                if existing.len() < needed {
                    existing.resize(needed, 0);
                }
                existing[seek_bytes..seek_bytes + data.len()].copy_from_slice(&data);
                if !conv_notrunc && existing.len() > needed {
                    existing.truncate(needed);
                }
                existing
            } else {
                data
            };
            if let Err(e) = ctx.write_file_bytes(path, &final_buf) {
                return CompatResult::err(format!("dd: writing '{}': {}", path, e));
            }
        }
        None => {
            let s = String::from_utf8_lossy(&data);
            out.extend(text_to_out(&s, color::TEXT_PRIMARY));
        }
    }

    if !status_none {
        out.push((format!("{}+{} records in", full_in, part_in), color::TEXT_MUTED));
        out.push((format!("{}+{} records out", full_out, part_out), color::TEXT_MUTED));
        if !status_noxfer {
            out.push((format!("{} bytes copied", total_bytes), color::TERM_GREEN));
        }
    }
    CompatResult::ok(out)
}

// ============================================================================
// 5. Boot-Time Verification Suite (`text_utils_v72_selftest`)
// ============================================================================

fn mk_args(list: &[&str]) -> Vec<String> {
    list.iter().map(|&s| String::from(s)).collect()
}

fn first_line(res: &CompatResult) -> &str {
    res.lines.first().map(|(s, _)| s.as_str()).unwrap_or("")
}

fn joined_lines(res: &CompatResult) -> String {
    res.lines
        .iter()
        .map(|(s, _)| s.as_str())
        .collect::<Vec<&str>>()
        .join("\n")
}

/// Verifies `sed`/`awk`, `grep`/`diff`, `base64`/`md5`/`sha`/`cksum`/`bc`/`factor`, and `jq`/`tar`/`gzip`/`zip`/`dd`.
pub fn text_utils_v72_selftest() -> bool {
    let dummy_summary = BootSummary {
        limine_revision: 0,
        hhdm_offset: 0,
        memmap_entries: 0,
        total_ram_bytes: 0,
        usable_ram_bytes: 0,
        fb: FramebufferInfo {
            addr: core::ptr::null_mut(),
            width: 0,
            height: 0,
            pitch: 0,
            bpp: 32,
            red_mask_size: 8,
            red_mask_shift: 16,
            green_mask_size: 8,
            green_mask_shift: 8,
            blue_mask_size: 8,
            blue_mask_shift: 0,
        },
    };
    let mut cwd = String::from("/");
    let mut prev_cwd = String::from("/");
    let mut env = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    let history: Vec<String> = Vec::new();
    let mut dir_stack: Vec<String> = Vec::new();

    let mut ctx = ShellContext {
        cwd: &mut cwd,
        prev_cwd: &mut prev_cwd,
        env: &mut env,
        aliases: &mut aliases,
        history: &history,
        dir_stack: &mut dir_stack,
        last_exit_code: 0,
        active_ui: UiPluginId::MacOs,
        active_theme: Theme::Dark,
        summary: &dummy_summary,
    };

    // 1. sed_awk: sed, awk, cut, tr, sort, uniq, printf
    let sed_ok = {
        let r1 = dispatch("sed", &mk_args(&["s/foo/bar/g"]), Some("foo baz foo\n"), &mut ctx);
        let r2 = dispatch("sed", &mk_args(&["-n", "2p"]), Some("one\ntwo\nthree\n"), &mut ctx);
        let r3 = dispatch("sed", &mk_args(&["s|a|(&)|g"]), Some("aba\n"), &mut ctx);
        let r4 = dispatch("sed", &mk_args(&["y/abc/XYZ/"]), Some("cab\n"), &mut ctx);
        r1.as_ref().is_some_and(|r| r.exit_code == 0 && first_line(r) == "bar baz bar")
            && r2.as_ref().is_some_and(|r| r.exit_code == 0 && first_line(r) == "two")
            && r3.as_ref().is_some_and(|r| r.exit_code == 0 && first_line(r) == "(a)b(a)")
            && r4.as_ref().is_some_and(|r| r.exit_code == 0 && first_line(r) == "ZXY")
    };
    let awk_ok = {
        let r1 = dispatch(
            "awk",
            &mk_args(&["-F:", "{sum+=$2} END {print sum}"]),
            Some("a:10\nb:25\nc:7\n"),
            &mut ctx,
        );
        let r2 = dispatch(
            "awk",
            &mk_args(&["NR==2 {print toupper($1), length($1)}"]),
            Some("alpha\nbeta\n"),
            &mut ctx,
        );
        r1.as_ref().is_some_and(|r| r.exit_code == 0 && first_line(r) == "42")
            && r2.as_ref().is_some_and(|r| r.exit_code == 0 && first_line(r) == "BETA 4")
    };
    let text_pipes_ok = {
        let cut_r = dispatch("cut", &mk_args(&["-d:", "-f1,3"]), Some("u:x:1000:staff\n"), &mut ctx);
        let tr_r = dispatch("tr", &mk_args(&["a-z", "A-Z"]), Some("wmos72\n"), &mut ctx);
        let sort_r = dispatch("sort", &mk_args(&["-n", "-u"]), Some("10\n2\n10\n1\n"), &mut ctx);
        let uniq_r = dispatch("uniq", &mk_args(&["-c"]), Some("aa\naa\nbb\n"), &mut ctx);
        let pr_r = dispatch("printf", &mk_args(&["%04d-%-5s\\n", "7", "ok"]), None, &mut ctx);
        cut_r.as_ref().is_some_and(|r| first_line(r) == "u:1000")
            && tr_r.as_ref().is_some_and(|r| first_line(r) == "WMOS72")
            && sort_r.as_ref().is_some_and(|r| joined_lines(r) == "1\n2\n10")
            && uniq_r.as_ref().is_some_and(|r| {
                r.lines.len() == 2 && r.lines[0].0.trim() == "2 aa" && r.lines[1].0.trim() == "1 bb"
            })
            && pr_r.as_ref().is_some_and(|r| first_line(r) == "0007-ok   ")
    };
    let sed_awk_ok = sed_ok && awk_ok && text_pipes_ok;

    // 2. grep_diff: grep -E -n, wc -l, diff -u, comm, paste
    let _ = fs::mkdir("tmp/v72_selftest");
    let _ = ctx.write_file_bytes("/tmp/v72_selftest/a.txt", b"alpha\nold\ngamma\n");
    let _ = ctx.write_file_bytes("/tmp/v72_selftest/b.txt", b"alpha\nnew\ngamma\n");
    let _ = ctx.write_file_bytes("/tmp/v72_selftest/c1.txt", b"a\nb\nc\n");
    let _ = ctx.write_file_bytes("/tmp/v72_selftest/c2.txt", b"b\nc\nd\n");

    let grep_diff_ok = {
        let g = dispatch(
            "grep",
            &mk_args(&["-E", "-n", "foo|posix"]),
            Some("hello\nwmos posix shell\nfoo123\n"),
            &mut ctx,
        );
        let g_lines_ok = g.as_ref().is_some_and(|r| {
            r.exit_code == 0
                && r.lines.len() == 2
                && r.lines[0].0 == "2:wmos posix shell"
                && r.lines[1].0 == "3:foo123"
        });
        let g1 = dispatch(
            "grep",
            &mk_args(&["posix"]),
            Some("hello\nwmos posix shell\n"),
            &mut ctx,
        );
        let pipe_in = g1.as_ref().map(joined_lines).unwrap_or_default();
        let wc_r = dispatch("wc", &mk_args(&["-l"]), Some(&pipe_in), &mut ctx);
        let wc_ok = wc_r.as_ref().is_some_and(|r| first_line(r).trim() == "1");

        let diff_r = dispatch(
            "diff",
            &mk_args(&["-u", "/tmp/v72_selftest/a.txt", "/tmp/v72_selftest/b.txt"]),
            None,
            &mut ctx,
        );
        let diff_txt = diff_r.as_ref().map(joined_lines).unwrap_or_default();
        let diff_ok = diff_r.as_ref().is_some_and(|r| r.exit_code == 1)
            && diff_txt.contains("@@")
            && diff_txt.contains("-old")
            && diff_txt.contains("+new");

        let comm_r = dispatch(
            "comm",
            &mk_args(&["-12", "/tmp/v72_selftest/c1.txt", "/tmp/v72_selftest/c2.txt"]),
            None,
            &mut ctx,
        );
        let comm_ok = comm_r.as_ref().is_some_and(|r| joined_lines(r) == "b\nc");

        let paste_r = dispatch(
            "paste",
            &mk_args(&["-d,", "/tmp/v72_selftest/c1.txt", "/tmp/v72_selftest/c2.txt"]),
            None,
            &mut ctx,
        );
        let paste_ok = paste_r
            .as_ref()
            .is_some_and(|r| joined_lines(r) == "a,b\nb,c\nc,d");

        g_lines_ok && wc_ok && diff_ok && comm_ok && paste_ok
    };

    // 3. hash_b64: base64 roundtrip, md5/md5sum, sha256sum/shasum, cksum, bc, factor
    let hash_b64_ok = {
        let enc = dispatch("base64", &mk_args(&[]), Some("WMOS-v72!"), &mut ctx);
        let b64_s = enc.as_ref().map(first_line).unwrap_or("");
        let dec = dispatch("base64", &mk_args(&["-d"]), Some(b64_s), &mut ctx);
        let dec_mac = dispatch("base64", &mk_args(&["-D"]), Some(b64_s), &mut ctx);
        let b64_ok = b64_s == "V01PUy12NzIh"
            && dec.as_ref().is_some_and(|r| first_line(r) == "WMOS-v72!")
            && dec_mac.as_ref().is_some_and(|r| first_line(r) == "WMOS-v72!");

        let md5_mac = dispatch("md5", &mk_args(&["-q", "-s", "hello"]), None, &mut ctx);
        let md5_lin = dispatch("md5sum", &mk_args(&[]), Some("hello"), &mut ctx);
        let md5_ok = md5_mac
            .as_ref()
            .is_some_and(|r| first_line(r) == "5d41402abc4b2a76b9719d911017c592")
            && md5_lin
                .as_ref()
                .is_some_and(|r| first_line(r).starts_with("5d41402abc4b2a76b9719d911017c592"));

        let sha256_r = dispatch("sha256sum", &mk_args(&[]), Some("abc"), &mut ctx);
        let shasum_r = dispatch("shasum", &mk_args(&["-a", "256"]), Some("abc"), &mut ctx);
        let sha_ok = sha256_r.as_ref().is_some_and(|r| {
            first_line(r).starts_with("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        }) && shasum_r.as_ref().is_some_and(|r| {
            first_line(r).starts_with("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        });

        let cksum_r = dispatch("cksum", &mk_args(&[]), Some("hello"), &mut ctx);
        let cksum_ok = cksum_r.as_ref().is_some_and(|r| {
            let parts: Vec<&str> = first_line(r).split_whitespace().collect();
            parts.len() == 2 && parts[0].parse::<u32>().is_ok() && parts[1] == "5"
        });

        let bc_r = dispatch("bc", &mk_args(&[]), Some("scale=2; 5/2\na=7; a*6\n"), &mut ctx);
        let bc_ok = bc_r
            .as_ref()
            .is_some_and(|r| r.exit_code == 0 && joined_lines(r) == "2.50\n42");

        let fac_r = dispatch("factor", &mk_args(&["360"]), None, &mut ctx);
        let fac_ok = fac_r
            .as_ref()
            .is_some_and(|r| first_line(r) == "360: 2 2 2 3 3 5");

        b64_ok && md5_ok && sha_ok && cksum_ok && bc_ok && fac_ok
    };

    // 4. jq_tar: jq, tar -cf/-tf/-xf, gzip/zcat/gunzip, zip/unzip, dd if=/dev/zero
    let jq_tar_ok = {
        let sample_json = r#"{"os":{"name":"WMOS","ver":72},"tags":["posix","mac"]}"#;
        let jq1 = dispatch("jq", &mk_args(&["-r", ".os.name"]), Some(sample_json), &mut ctx);
        let jq2 = dispatch("jq", &mk_args(&[".tags | length"]), Some(sample_json), &mut ctx);
        let jq_ok = jq1.as_ref().is_some_and(|r| first_line(r) == "WMOS")
            && jq2.as_ref().is_some_and(|r| first_line(r) == "2");

        let _ = fs::mkdir("tmp/v72_selftest/src");
        let _ = ctx.write_file_bytes("/tmp/v72_selftest/src/note.txt", b"ustar payload ok\n");
        let tar_c = dispatch(
            "tar",
            &mk_args(&["-cf", "/tmp/v72_selftest/t.tar", "-C", "/tmp/v72_selftest/src", "note.txt"]),
            None,
            &mut ctx,
        );
        let tar_t = dispatch(
            "tar",
            &mk_args(&["-tf", "/tmp/v72_selftest/t.tar"]),
            None,
            &mut ctx,
        );
        let tar_x = dispatch(
            "tar",
            &mk_args(&["-xf", "/tmp/v72_selftest/t.tar", "-C", "/tmp/v72_selftest/out"]),
            None,
            &mut ctx,
        );
        let tar_ok = tar_c.as_ref().is_some_and(|r| r.exit_code == 0)
            && tar_t.as_ref().is_some_and(|r| joined_lines(r).contains("note.txt"))
            && tar_x.as_ref().is_some_and(|r| r.exit_code == 0)
            && ctx.read_file_bytes("/tmp/v72_selftest/out/note.txt").as_deref()
                == Some(b"ustar payload ok\n".as_slice());

        let _ = ctx.write_file_bytes("/tmp/v72_selftest/g.txt", b"gzip roundtrip line\n");
        let gz_c = dispatch("gzip", &mk_args(&["/tmp/v72_selftest/g.txt"]), None, &mut ctx);
        let zc = dispatch("zcat", &mk_args(&["/tmp/v72_selftest/g.txt.gz"]), None, &mut ctx);
        let gz_d = dispatch("gunzip", &mk_args(&["/tmp/v72_selftest/g.txt.gz"]), None, &mut ctx);
        let gz_ok = gz_c.as_ref().is_some_and(|r| r.exit_code == 0)
            && zc.as_ref().is_some_and(|r| first_line(r) == "gzip roundtrip line")
            && gz_d.as_ref().is_some_and(|r| r.exit_code == 0)
            && ctx.read_file_bytes("/tmp/v72_selftest/g.txt").as_deref()
                == Some(b"gzip roundtrip line\n".as_slice());

        let _ = ctx.write_file_bytes("/tmp/v72_selftest/z.txt", b"pkzip ok\n");
        let zip_c = dispatch(
            "zip",
            &mk_args(&["-q", "/tmp/v72_selftest/arc.zip", "/tmp/v72_selftest/z.txt"]),
            None,
            &mut ctx,
        );
        let zip_l = dispatch(
            "unzip",
            &mk_args(&["-l", "/tmp/v72_selftest/arc.zip"]),
            None,
            &mut ctx,
        );
        let zip_x = dispatch(
            "unzip",
            &mk_args(&["-q", "/tmp/v72_selftest/arc.zip", "-d", "/tmp/v72_selftest/uz"]),
            None,
            &mut ctx,
        );
        let zip_ok = zip_c.as_ref().is_some_and(|r| r.exit_code == 0)
            && zip_l.as_ref().is_some_and(|r| joined_lines(r).contains("z.txt"))
            && zip_x.as_ref().is_some_and(|r| r.exit_code == 0)
            && ctx
                .read_file_bytes("/tmp/v72_selftest/uz/tmp/v72_selftest/z.txt")
                .as_deref()
                == Some(b"pkzip ok\n".as_slice());

        let dd_r = dispatch(
            "dd",
            &mk_args(&["if=/dev/zero", "of=/tmp/v72_selftest/zero.bin", "bs=16", "count=4"]),
            None,
            &mut ctx,
        );
        let dd_ok = dd_r.as_ref().is_some_and(|r| r.exit_code == 0)
            && ctx
                .read_file_bytes("/tmp/v72_selftest/zero.bin")
                .is_some_and(|b| b.len() == 64 && b.iter().all(|&x| x == 0));

        jq_ok && tar_ok && gz_ok && zip_ok && dd_ok
    };

    let _ = fs::remove_tree("tmp/v72_selftest");

    if sed_awk_ok && grep_diff_ok && hash_b64_ok && jq_tar_ok {
        crate::serial_println!(
            "[wmos] text_utils_v72 selftest ok sed_awk=ok grep_diff=ok hash_b64=ok jq_tar=ok"
        );
        true
    } else {
        crate::serial_println!(
            "[wmos] text_utils_v72 selftest fail sed_awk={} grep_diff={} hash_b64={} jq_tar={}",
            sed_awk_ok,
            grep_diff_ok,
            hash_b64_ok,
            jq_tar_ok
        );
        false
    }
}
