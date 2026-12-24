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

const NOTEPAD_FIND_BAR_H: usize = 24;
const NOTEPAD_STATUS_BAR_H: usize = 20;
const NOTEPAD_GUTTER_W: usize = 34;

#[derive(Clone, Copy, PartialEq, Eq)]
enum NotepadMode {
    Edit,
    Preview,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MdLineKind<'a> {
    Blank,
    Rule,
    H1(&'a str),
    H2(&'a str),
    H3(&'a str),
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
    btn_new: NotepadBtn,
    btn_load: NotepadBtn,
    btn_save: NotepadBtn,
    btn_md: NotepadBtn,
    btn_pdf: NotepadBtn,
    btn_find: NotepadBtn,
    buttons_end_x: usize,
}

struct FindBarLayout {
    fy: usize,
    input_x: usize,
    input_y: usize,
    input_w: usize,
    input_h: usize,
    count_x: usize,
    count_w: usize,
    btn_prev: NotepadBtn,
    btn_next: NotepadBtn,
    btn_close: NotepadBtn,
    btn_y: usize,
    btn_h: usize,
}

struct StatusBarLayout {
    sy: usize,
    ln_x: usize,
    ln_w: usize,
    show_ln_btn: bool,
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

fn wrap_editor_lines(text: &str, max_text_w: usize) -> Vec<WrappedRow> {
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
        } else {
            let cw_px = font::char_width(ch);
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

fn find_cursor_row_x(text: &str, rows: &[WrappedRow], cursor_pos: usize) -> (usize, usize) {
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
            let x_px = font::text_width(&text[row.byte_start..cp]);
            return (idx, x_px);
        }
    }
    let last_idx = rows.len().saturating_sub(1);
    let last_x = rows
        .get(last_idx)
        .map_or(0, |r| font::text_width(&text[r.byte_start..r.byte_end]));
    (last_idx, last_x)
}

fn compute_edit_viewport(
    text: &str,
    cursor_pos: usize,
    max_text_w: usize,
    max_rows: usize,
    scroll_row: usize,
    follow_cursor: bool,
) -> (Vec<WrappedRow>, usize, usize, usize) {
    let rows = wrap_editor_lines(text, max_text_w);
    let (cur_row, cur_x) = find_cursor_row_x(text, &rows, cursor_pos);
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

fn find_all_matches(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    if needle.is_empty() || haystack.is_empty() {
        return out;
    }
    let needle_chars: Vec<char> = needle.chars().map(|c| c.to_ascii_lowercase()).collect();
    let nlen = needle_chars.len();
    let hay: Vec<(usize, char)> = haystack.char_indices().collect();
    if hay.len() < nlen {
        return out;
    }
    let mut i = 0usize;
    while i + nlen <= hay.len() {
        let mut matched = true;
        for k in 0..nlen {
            if hay[i + k].1.to_ascii_lowercase() != needle_chars[k] {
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
    let (widths, gap, name_x, name_w, bx_start) = if cw >= 460 {
        let w = [42usize, 44, 44, 38, 38, 44];
        let total = 42 + 44 + 44 + 38 + 38 + 44 + 4 * 5;
        let nw = cw.saturating_sub(total + 88).clamp(80, 148);
        (w, 4usize, ox + 8, nw, ox + 8 + nw + 8)
    } else if cw >= 350 {
        let w = [38usize, 40, 40, 36, 36, 40];
        let total = 38 + 40 + 40 + 36 + 36 + 40 + 3 * 5;
        let nw = cw.saturating_sub(total + 84).clamp(44, 110);
        (w, 3usize, ox + 6, nw, ox + 6 + nw + 6)
    } else {
        let w = [34usize, 36, 36, 30, 30, 36];
        (w, 3usize, ox, 0usize, ox + 6)
    };

    let mut x = bx_start;
    let btn_new = NotepadBtn { x, w: widths[0] };
    x += widths[0] + gap;
    let btn_load = NotepadBtn { x, w: widths[1] };
    x += widths[1] + gap;
    let btn_save = NotepadBtn { x, w: widths[2] };
    x += widths[2] + gap;
    let btn_md = NotepadBtn { x, w: widths[3] };
    x += widths[3] + gap;
    let btn_pdf = NotepadBtn { x, w: widths[4] };
    x += widths[4] + gap;
    let btn_find = NotepadBtn { x, w: widths[5] };
    let buttons_end_x = x + widths[5];

    NotepadToolbarLayout {
        by,
        bh,
        name_x,
        name_w,
        btn_new,
        btn_load,
        btn_save,
        btn_md,
        btn_pdf,
        btn_find,
        buttons_end_x,
    }
}

fn compute_find_bar(ox: usize, oy: usize, cw: usize) -> FindBarLayout {
    let fy = oy + TOOLBAR_H;
    let btn_h = 16usize;
    let btn_y = fy + 4;
    let close_x = ox.saturating_add(cw.saturating_sub(26));
    let next_x = close_x.saturating_sub(23);
    let prev_x = next_x.saturating_sub(23);
    let count_w = if cw >= 280 { 44usize } else { 0usize };
    let count_x = prev_x.saturating_sub(count_w + 4);
    let input_x = ox + 6;
    let input_w = count_x.saturating_sub(input_x + 6).max(24);
    FindBarLayout {
        fy,
        input_x,
        input_y: fy + 3,
        input_w,
        input_h: 18,
        count_x,
        count_w,
        btn_prev: NotepadBtn { x: prev_x, w: 20 },
        btn_next: NotepadBtn { x: next_x, w: 20 },
        btn_close: NotepadBtn { x: close_x, w: 20 },
        btn_y,
        btn_h,
    }
}

fn compute_status_bar(ox: usize, oy: usize, cw: usize, ch: usize) -> StatusBarLayout {
    let sy = oy + ch.saturating_sub(NOTEPAD_STATUS_BAR_H);
    let ln_w = 24usize;
    let mode_reserve = 68usize;
    let show_ln_btn = cw >= 220;
    let ln_x = ox + cw.saturating_sub(mode_reserve + ln_w + 6);
    StatusBarLayout {
        sy,
        ln_x,
        ln_w,
        show_ln_btn,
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
) {
    let matches = if !find_query.is_empty() {
        find_all_matches(text, find_query)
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
    select_all: bool,
    untitled_seq: usize,
    mode: NotepadMode,
    show_line_nums: bool,
    find_open: bool,
    find_focus: bool,
    find_query: String,
    find_match_idx: usize,
    scroll_row: usize,
    follow_cursor: bool,
    dirty: bool,
    hover_scrollbar: bool,
    undo_stack: Vec<(String, usize)>,
    redo_stack: Vec<(String, usize)>,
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
            select_all: false,
            untitled_seq: 1,
            mode: NotepadMode::Edit,
            show_line_nums: true,
            find_open: false,
            find_focus: false,
            find_query: String::new(),
            find_match_idx: 0,
            scroll_row: 0,
            follow_cursor: true,
            dirty: false,
            hover_scrollbar: false,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            status: "Loaded",
        }
    }

    pub fn open_file(&mut self, name: &str) {
        let clean = name.trim().trim_start_matches('/');
        self.filename = String::from(clean);
        self.read_only = is_disk_readonly_path(clean);
        self.text = fs::read_to_string(clean).unwrap_or_default();
        self.cursor_pos = 0;
        self.select_all = false;
        self.mode = NotepadMode::Edit;
        self.find_open = false;
        self.find_focus = false;
        self.find_match_idx = 0;
        self.scroll_row = 0;
        self.follow_cursor = true;
        self.dirty = false;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.status = if self.read_only { "ReadOnly" } else { "Loaded" };
    }

    /// Scrolls the editor or Markdown preview vertically by `delta` rows, clamped cleanly.
    #[allow(dead_code)]
    pub fn scroll_by(&mut self, delta: i32) -> bool {
        if delta == 0 {
            return false;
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
        self.select_all = false;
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
        self.select_all = false;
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
            if fs::file_size(candidate.as_str()).is_none() {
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
        self.select_all = false;
        self.mode = NotepadMode::Edit;
        self.find_open = false;
        self.find_focus = false;
        self.find_match_idx = 0;
        self.scroll_row = 0;
        self.follow_cursor = true;
        self.dirty = false;
        self.undo_stack.clear();
        self.redo_stack.clear();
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
                self.find_focus = false;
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
        let matches = find_all_matches(self.text.as_str(), self.find_query.as_str());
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
        self.select_all = false;
        self.follow_cursor = true;
        self.status = "Match";
    }

    fn replace_selection_if_all(&mut self) {
        if self.select_all {
            self.text.clear();
            self.cursor_pos = 0;
            self.select_all = false;
        }
    }

    fn insert_at_cursor(&mut self, s: &str) {
        self.push_undo();
        self.replace_selection_if_all();
        let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
        self.text.insert_str(cp, s);
        self.cursor_pos = cp + s.len();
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
        if self.find_open && self.find_focus {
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
        let in_find = self.find_open && self.find_focus;
        match ev {
            KeyEvent::Ctrl(b's') => {
                self.save_current();
                true
            }
            KeyEvent::Ctrl(b'n') => {
                self.new_document();
                true
            }
            KeyEvent::Ctrl(b'f') => {
                if !self.find_open {
                    self.find_open = true;
                    self.find_focus = true;
                    self.status = "Find";
                } else {
                    self.find_open = false;
                    self.find_focus = false;
                    self.status = "Ready";
                }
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
                if in_find {
                    return false;
                }
                self.select_all = !self.text.is_empty();
                self.cursor_pos = self.text.len();
                self.status = "All Sel";
                true
            }
            KeyEvent::Ctrl(b'c') => {
                if in_find && !self.find_query.is_empty() {
                    clipboard::set(self.find_query.as_str());
                } else if self.select_all {
                    clipboard::set(self.text.as_str());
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
                if self.select_all {
                    clipboard::set(self.text.as_str());
                    self.text.clear();
                    self.cursor_pos = 0;
                    self.select_all = false;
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
                self.insert_at_cursor(clip.as_str());
                self.status = "Pasted";
                true
            }
            KeyEvent::Escape => {
                if self.find_open {
                    self.find_open = false;
                    self.find_focus = false;
                    self.status = "Ready";
                    true
                } else if self.select_all {
                    self.select_all = false;
                    true
                } else if self.mode == NotepadMode::Preview {
                    self.mode = NotepadMode::Edit;
                    self.status = "Edit";
                    true
                } else {
                    false
                }
            }
            KeyEvent::Tab => {
                if in_find {
                    self.find_focus = false;
                    true
                } else if self.read_only {
                    false
                } else {
                    self.insert_at_cursor("    ");
                    true
                }
            }
            KeyEvent::Left => {
                self.select_all = false;
                self.cursor_pos = prev_char_boundary(self.text.as_str(), self.cursor_pos);
                self.follow_cursor = true;
                true
            }
            KeyEvent::Right => {
                self.select_all = false;
                self.cursor_pos = next_char_boundary(self.text.as_str(), self.cursor_pos);
                self.follow_cursor = true;
                true
            }
            KeyEvent::Home => {
                self.select_all = false;
                let (ls, _) = line_bounds(self.text.as_str(), self.cursor_pos);
                self.cursor_pos = ls;
                self.follow_cursor = true;
                true
            }
            KeyEvent::End => {
                self.select_all = false;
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
                self.select_all = false;
                self.move_cursor_vertical(false);
                true
            }
            KeyEvent::Down => {
                if self.mode == NotepadMode::Preview {
                    self.scroll_row = self.scroll_row.saturating_add(1);
                    return true;
                }
                self.select_all = false;
                self.move_cursor_vertical(true);
                true
            }
            KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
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
                self.replace_selection_if_all();
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                self.text.insert(cp, b as char);
                self.cursor_pos = cp + 1;
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Modified";
                true
            }
            KeyEvent::Enter => {
                if in_find {
                    self.jump_to_match(1);
                    return true;
                }
                if self.read_only {
                    return false;
                }
                self.push_undo();
                self.replace_selection_if_all();
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                self.text.insert(cp, '\n');
                self.cursor_pos = cp + 1;
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Modified";
                true
            }
            KeyEvent::Backspace => {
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
                if self.select_all {
                    self.push_undo();
                    self.text.clear();
                    self.cursor_pos = 0;
                    self.select_all = false;
                    self.follow_cursor = true;
                    self.dirty = true;
                    self.status = "Modified";
                    return true;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if cp == 0 {
                    return false;
                }
                self.push_undo();
                let prev = prev_char_boundary(self.text.as_str(), cp);
                self.text.drain(prev..cp);
                self.cursor_pos = prev;
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Modified";
                true
            }
            KeyEvent::Delete => {
                if in_find {
                    return false;
                }
                if self.read_only {
                    return false;
                }
                if self.select_all {
                    self.push_undo();
                    self.text.clear();
                    self.cursor_pos = 0;
                    self.select_all = false;
                    self.follow_cursor = true;
                    self.dirty = true;
                    self.status = "Modified";
                    return true;
                }
                let cp = clamp_char_boundary(self.text.as_str(), self.cursor_pos);
                if cp >= self.text.len() {
                    return false;
                }
                self.push_undo();
                let next = next_char_boundary(self.text.as_str(), cp);
                self.text.drain(cp..next);
                self.cursor_pos = cp;
                self.follow_cursor = true;
                self.dirty = true;
                self.status = "Modified";
                true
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
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 64 || ch < TOOLBAR_H + NOTEPAD_STATUS_BAR_H + 24 {
            return false;
        }

        // Toolbar buttons
        let tb = compute_notepad_toolbar(ox, oy, cw);
        if my >= tb.by && my < tb.by + tb.bh {
            if tb.btn_new.contains(mx) {
                self.new_document();
                return true;
            }
            if tb.btn_load.contains(mx) {
                if !self.read_only {
                    self.push_undo();
                }
                self.text = fs::read_to_string(self.filename.as_str()).unwrap_or_default();
                self.cursor_pos = 0;
                self.select_all = false;
                self.scroll_row = 0;
                self.follow_cursor = true;
                self.dirty = false;
                self.status = if self.read_only { "ReadOnly" } else { "Loaded" };
                return true;
            }
            if tb.btn_save.contains(mx) {
                self.save_current();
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
                    self.find_focus = true;
                    self.status = "Find";
                } else {
                    self.find_open = false;
                    self.find_focus = false;
                    self.status = "Ready";
                }
                return true;
            }
        }

        // Inline Find bar
        let find_h = if self.find_open { NOTEPAD_FIND_BAR_H } else { 0 };
        if self.find_open {
            let fb_lay = compute_find_bar(ox, oy, cw);
            if my >= fb_lay.fy && my < fb_lay.fy + NOTEPAD_FIND_BAR_H {
                if my >= fb_lay.btn_y && my < fb_lay.btn_y + fb_lay.btn_h {
                    if fb_lay.btn_close.contains(mx) {
                        self.find_open = false;
                        self.find_focus = false;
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
                }
                if mx >= fb_lay.input_x && mx < fb_lay.input_x + fb_lay.input_w {
                    self.find_focus = true;
                    return true;
                }
                return true;
            }
        }

        // Status bar [LN] toggle
        let sb = compute_status_bar(ox, oy, cw, ch);
        if my >= sb.sy && my < oy + ch {
            if sb.show_ln_btn && mx >= sb.ln_x && mx < sb.ln_x + sb.ln_w {
                self.show_line_nums = !self.show_line_nums;
                return true;
            }
            return false;
        }

        // Editor area click-to-position cursor & interactive scrollbar track scrub
        let ex = ox + 6;
        let ey = oy + TOOLBAR_H + find_h + 6;
        let ew = cw.saturating_sub(12);
        let eh = ch.saturating_sub(TOOLBAR_H + find_h + NOTEPAD_STATUS_BAR_H + 12);
        if mx >= ex && mx < ex + ew && my >= ey && my < ey + eh {
            self.find_focus = false;
            self.select_all = false;
            let line_step = 15usize;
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
                        let rows = wrap_editor_lines(self.text.as_str(), max_text_w);
                        if let Some(ns) = scrollbar_click_to_offset(my, track_y, track_h, max_rows, rows.len()) {
                            self.scroll_row = ns;
                            self.follow_cursor = false;
                            return true;
                        }
                    }
                }
            }
            if self.mode == NotepadMode::Preview {
                return true;
            }
            let gutter_w = if self.show_line_nums && ew >= 120 {
                NOTEPAD_GUTTER_W
            } else {
                0
            };
            let text_x = ex + gutter_w + 8;
            let text_y = ey + 8;
            let max_text_w = ew.saturating_sub(gutter_w + 22);
            if max_text_w < 16 || max_rows == 0 {
                return true;
            }
            let (rows, skip, _, _) = compute_edit_viewport(
                self.text.as_str(),
                self.cursor_pos,
                max_text_w,
                max_rows,
                self.scroll_row,
                self.follow_cursor,
            );
            let click_vis_row = my.saturating_sub(text_y) / line_step;
            let row_idx = (skip + click_vis_row).min(rows.len().saturating_sub(1));
            let row = &rows[row_idx];
            if mx < text_x {
                self.cursor_pos = row.byte_start;
            } else {
                let rel_x = mx - text_x;
                let slice = &self.text[row.byte_start..row.byte_end];
                let mut acc_w = 0usize;
                let mut chosen = row.byte_end;
                for (rel_b, ch_val) in slice.char_indices() {
                    let cw_px = font::char_width(ch_val);
                    if rel_x < acc_w + cw_px / 2 {
                        chosen = row.byte_start + rel_b;
                        break;
                    }
                    acc_w += cw_px;
                }
                self.cursor_pos = clamp_char_boundary(self.text.as_str(), chosen);
            }
            self.scroll_row = skip;
            self.follow_cursor = true;
            return true;
        }

        false
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let find_h = if self.find_open { NOTEPAD_FIND_BAR_H } else { 0 };
        let ex = ox + 6;
        let ey = oy + TOOLBAR_H + find_h + 6;
        let ew = cw.saturating_sub(12);
        let eh = ch.saturating_sub(TOOLBAR_H + find_h + NOTEPAD_STATUS_BAR_H + 12);
        let over_sb = ew >= 24
            && eh >= 20
            && mx >= ex + ew.saturating_sub(12)
            && mx < ex + ew
            && my >= ey
            && my < ey + eh;
        if over_sb != self.hover_scrollbar {
            self.hover_scrollbar = over_sb;
            true
        } else {
            false
        }
    }

    pub fn clear_hover(&mut self) -> bool {
        if self.hover_scrollbar {
            self.hover_scrollbar = false;
            true
        } else {
            false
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
        if cw < 64 || ch < TOOLBAR_H + NOTEPAD_STATUS_BAR_H + 24 {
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
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, pal.win_border);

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

        let save_bg = if self.dirty || self.status == "Modified" {
            Color::rgb(214, 132, 24)
        } else {
            pal.accent
        };
        let md_bg = if self.mode == NotepadMode::Preview {
            pal.accent
        } else {
            btn_idle
        };
        let find_bg = if self.find_open {
            pal.accent
        } else {
            btn_idle
        };
        let pdf_bg = Color::rgb(148, 56, 76);

        draw_button(fb, tb.btn_new.x, tb.by, tb.btn_new.w, tb.bh, i18n::tr("New", "新建"), btn_idle);
        draw_button(fb, tb.btn_load.x, tb.by, tb.btn_load.w, tb.bh, i18n::tr("Load", "加载"), btn_idle);
        draw_button(fb, tb.btn_save.x, tb.by, tb.btn_save.w, tb.bh, i18n::tr("Save", "保存"), save_bg);
        draw_button(fb, tb.btn_md.x, tb.by, tb.btn_md.w, tb.bh, i18n::tr("MD", "预览"), md_bg);
        draw_button(fb, tb.btn_pdf.x, tb.by, tb.btn_pdf.w, tb.bh, "PDF", pdf_bg);
        draw_button(fb, tb.btn_find.x, tb.by, tb.btn_find.w, tb.bh, i18n::tr("Find", "查找"), find_bg);

        let status_w = font::text_width(self.status);
        let right_avail = (ox + cw).saturating_sub(tb.buttons_end_x + 12);
        if right_avail >= status_w && status_w > 0 {
            let st_col = match self.status {
                "Saved" | "PDF OK" => Color::rgb(34, 168, 76),
                "Modified" | "ReadOnly" | "No match" => Color::rgb(208, 128, 16),
                "Error" => color::DOT_RED,
                "New" | "Copied" | "Cut" | "Pasted" | "Find" | "Preview" | "Match" | "All Sel" => {
                    pal.accent_bright
                }
                _ => pal.text_muted,
            };
            fb.draw_str_clipped(
                ox + cw - status_w - 8,
                oy + 10,
                status_w,
                self.status,
                st_col,
                None,
            );
        }

        // Inline Find bar
        let find_h = if self.find_open { NOTEPAD_FIND_BAR_H } else { 0 };
        let matches = if self.find_open && !self.find_query.is_empty() {
            find_all_matches(self.text.as_str(), self.find_query.as_str())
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

            let input_border = if self.find_focus {
                pal.accent
            } else {
                pal.win_border
            };
            fb.fill_rounded_rect(fl.input_x, fl.input_y, fl.input_w, fl.input_h, 5, editor_bg);
            fb.draw_rounded_rect_outline(fl.input_x, fl.input_y, fl.input_w, fl.input_h, 5, input_border);

            let lbl = "Find:";
            fb.draw_str_clipped(fl.input_x + 5, fl.input_y + 5, 42, lbl, pal.text_muted, None);
            let qx = fl.input_x + 48;
            let qmax = fl.input_w.saturating_sub(56);
            fb.draw_str_clipped(qx, fl.input_y + 5, qmax, self.find_query.as_str(), pal.text_primary, None);
            if blink && self.find_focus {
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
                fb.draw_str_clipped(fl.count_x, fl.fy + 8, fl.count_w, &label, ccol, None);
            }

            draw_button(fb, fl.btn_prev.x, fl.btn_y, fl.btn_prev.w, fl.btn_h, "<", btn_idle);
            draw_button(fb, fl.btn_next.x, fl.btn_y, fl.btn_next.w, fl.btn_h, ">", btn_idle);
            draw_button(fb, fl.btn_close.x, fl.btn_y, fl.btn_close.w, fl.btn_h, "X", Color::rgb(138, 54, 64));
        }

        // Main editor / preview frame
        let ex = ox + 6;
        let ey = oy + TOOLBAR_H + find_h + 6;
        let ew = cw.saturating_sub(12);
        let eh = ch.saturating_sub(TOOLBAR_H + find_h + NOTEPAD_STATUS_BAR_H + 12);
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
                let line_step = 15usize;
                let max_rows = eh.saturating_sub(12) / line_step;

                if max_text_w >= 16 && max_rows > 0 {
                    let (rows, skip, cur_row, cur_x_px) = compute_edit_viewport(
                        self.text.as_str(),
                        self.cursor_pos,
                        max_text_w,
                        max_rows,
                        self.scroll_row,
                        self.follow_cursor,
                    );
                    let active_line_no = rows.get(cur_row).map_or(1, |r| r.line_no);

                    for (vis_i, row) in rows.iter().skip(skip).take(max_rows).enumerate() {
                        let abs_row = skip + vis_i;
                        let y = text_y + vis_i * line_step;
                        if abs_row == cur_row && !self.select_all {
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
                            let gcol = if row.line_no == active_line_no {
                                pal.accent_bright
                            } else {
                                pal.text_muted
                            };
                            fb.draw_str_clipped(ex + 5, y, gutter_w.saturating_sub(8), &ln_str, gcol, None);
                        }

                        let slice = &self.text[row.byte_start..row.byte_end];
                        let mut cx = text_x;
                        let limit = text_x.saturating_add(max_text_w);
                        for (rel_b, ch_val) in slice.char_indices() {
                            let cw_px = font::char_width(ch_val);
                            if cx.saturating_add(cw_px) > limit {
                                break;
                            }
                            let abs_b = row.byte_start + rel_b;
                            let (fg, bg) = if self.select_all {
                                (sel_fg, Some(sel_bg))
                            } else if let Some((midx, _)) = matches
                                .iter()
                                .enumerate()
                                .find(|&(_, &(ms, me))| abs_b >= ms && abs_b < me)
                            {
                                if midx == active_match_idx {
                                    (Color::rgb(16, 18, 24), Some(Color::rgb(245, 184, 58)))
                                } else {
                                    (pal.text_primary, Some(if is_light { Color::rgb(252, 232, 166) } else { Color::rgb(82, 66, 24) }))
                                }
                            } else {
                                (pal.text_primary, None)
                            };
                            if let Some(bgc) = bg {
                                fb.fill_rect(cx, y.saturating_sub(1), cw_px, 11, bgc);
                            }
                            fb.draw_char(cx, y, ch_val, fg, None);
                            cx = cx.saturating_add(cw_px);
                        }

                        if self.select_all && slice.is_empty() {
                            fb.fill_rect(text_x, y.saturating_sub(1), 6, 11, sel_bg);
                        }
                    }

                    if blink && !self.read_only && !(self.find_open && self.find_focus) {
                        if cur_row >= skip && cur_row < skip + max_rows {
                            let vis_cur = cur_row - skip;
                            let cx = text_x + cur_x_px.min(max_text_w.saturating_sub(2));
                            let cy = text_y + vis_cur * line_step;
                            fb.fill_rect(cx, cy.saturating_sub(1), 2, 11, pal.accent);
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
        fb.fill_rect(ox, sb.sy, cw, NOTEPAD_STATUS_BAR_H, pal.title_inactive);
        fb.draw_hline(ox, sb.sy, cw, pal.win_border);

        let (ln, col) = cursor_line_col(self.text.as_str(), self.cursor_pos);
        let words = count_words(self.text.as_str());
        let chars_cnt = self.text.chars().count();
        let left_info = if cw >= 410 {
            format!("Ln {}, Col {}  |  {} words / {} chars", ln, col, words, chars_cnt)
        } else if cw >= 290 {
            format!("Ln {}, Col {}  {}w/{}c", ln, col, words, chars_cnt)
        } else {
            format!("L{} C{}", ln, col)
        };
        let left_max = if sb.show_ln_btn {
            sb.ln_x.saturating_sub(ox + 14)
        } else {
            cw.saturating_sub(80)
        };
        fb.draw_str_clipped(ox + 8, sb.sy + 6, left_max, &left_info, pal.text_muted, None);

        if sb.show_ln_btn {
            let ln_bg = if self.show_line_nums {
                pal.accent
            } else {
                btn_idle
            };
            fb.fill_rounded_rect(sb.ln_x, sb.sy + 3, sb.ln_w, 14, 4, ln_bg);
            fb.draw_str_centered(
                sb.ln_x,
                sb.sy + 6,
                sb.ln_w,
                "LN",
                if self.show_line_nums {
                    color::WHITE
                } else {
                    pal.text_muted
                },
                None,
            );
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
                    draw_md_inline(fb, px + 8, cy + 1, max_w.saturating_sub(8), t, pal.text_primary, true, fq);
                    fb.draw_hline(px, cy + 14, max_w, pal.win_border_active);
                    cy += 20;
                }
                MdLineKind::H2(t) => {
                    if cy + 14 > max_y {
                        break;
                    }
                    draw_md_inline(fb, px, cy, max_w, t, pal.accent_bright, true, fq);
                    fb.draw_hline(px, cy + 12, max_w, pal.win_border);
                    cy += 17;
                }
                MdLineKind::H3(t) => {
                    if cy + 12 > max_y {
                        break;
                    }
                    draw_md_inline(fb, px, cy, max_w, t, Color::rgb(208, 128, 16), true, fq);
                    cy += 15;
                }
                MdLineKind::Bullet(t) => {
                    if cy + 10 > max_y {
                        break;
                    }
                    fb.fill_rounded_rect(px + 4, cy + 2, 4, 4, 2, pal.accent_bright);
                    draw_md_inline(fb, px + 14, cy, max_w.saturating_sub(14), t, pal.text_primary, false, fq);
                    cy += 14;
                }
                MdLineKind::Quote(t) => {
                    if cy + 10 > max_y {
                        break;
                    }
                    fb.fill_rect(px + 2, cy.saturating_sub(1), 3, 12, pal.accent);
                    draw_md_inline(fb, px + 10, cy, max_w.saturating_sub(10), t, pal.text_muted, false, fq);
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
                    draw_md_inline(fb, px, cy, max_w, t, pal.text_primary, false, fq);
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

const FINDER_SIDEBAR_W: usize = 96;
const FINDER_CRUMB_H: usize = 20;
const FINDER_PREVIEW_H: usize = 44;
const FINDER_STATUS_H: usize = 20;
const FINDER_SIDEBAR_ITEMS: [(&str, &str); 11] = [
    ("All Root", ""),
    ("Desktop", "home/wmos/Desktop"),
    ("Home", "home/wmos"),
    ("Documents", "home/wmos/Documents"),
    ("Pictures", "home/wmos/Pictures"),
    ("Movies", "home/wmos/Movies"),
    ("Downloads", "home/wmos/Downloads"),
    ("Apps", "Applications"),
    ("Disk", "disk"),
    ("USB Drive", "usb"),
    ("Trash", ".Trash"),
];

pub struct FilesApp {
    cwd: String,
    back_stack: Vec<String>,
    fwd_stack: Vec<String>,
    all_entries: Vec<FinderItem>,
    entries: Vec<FinderItem>,
    selected: Option<usize>,
    scroll: usize,
    visible_rows: core::cell::Cell<usize>,
    view_grid: bool,
    clipboard_src: Option<String>,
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
            selected: None,
            scroll: 0,
            visible_rows: core::cell::Cell::new(10),
            view_grid: false,
            clipboard_src: None,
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
            hover_scrollbar: false,
            status: String::from("Ready"),
        };
        app.refresh();
        app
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
        let limit = ex + ew.saturating_sub(4);
        for (idx, (lbl, target)) in segs.into_iter().enumerate() {
            if idx > 0 {
                cx += 12;
            }
            let sw = (ttf::text_width_px(&lbl, 11) + 10).clamp(24, 96);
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
        let list_w = ew.saturating_sub(10);
        if mx < ex || mx >= ex + list_w || my < ey + 4 || my >= ey + eh {
            return None;
        }
        if self.view_grid {
            let cols = Self::grid_cols(ew);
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
            let row = (my.saturating_sub(ey + 4)) / 18;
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
        let new_sb = if mx >= ox && mx < ox + FINDER_SIDEBAR_W && my >= sb_top + 18 && my < status_y {
            let row = (my - (sb_top + 18)) / 20;
            if row < FINDER_SIDEBAR_ITEMS.len() {
                Some(row)
            } else {
                None
            }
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
        let new_item = self.hit_test_entry(ex, ey, ew, eh, mx, my);
        let new_sbar = ew >= 24
            && eh >= 20
            && mx >= ex + ew.saturating_sub(11)
            && mx < ex + ew
            && my >= ey
            && my < ey + eh;
        let changed = new_sb != self.hover_sidebar
            || new_crumb != self.hover_crumb
            || new_item != self.hover_item
            || new_sbar != self.hover_scrollbar;
        self.hover_sidebar = new_sb;
        self.hover_crumb = new_crumb;
        self.hover_item = new_item;
        self.hover_scrollbar = new_sbar;
        changed
    }

    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hover_sidebar.is_some()
            || self.hover_crumb.is_some()
            || self.hover_item.is_some()
            || self.hover_scrollbar;
        self.hover_sidebar = None;
        self.hover_crumb = None;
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
        if self.filter_buf.is_empty() {
            self.entries = self.all_entries.clone();
        } else {
            let q = self.filter_buf.to_ascii_lowercase();
            self.entries = self
                .all_entries
                .iter()
                .filter(|item| item.name.to_ascii_lowercase().contains(&q))
                .cloned()
                .collect();
        }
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
                            if !new_leaf.is_empty() && !new_leaf.contains('/') && !item.is_dir && !item.is_disk {
                                let dst = if self.cwd.is_empty() {
                                    String::from(new_leaf)
                                } else {
                                    format!("{}/{}", self.cwd, new_leaf)
                                };
                                match fs::rename(&item.full_path, &dst) {
                                    Ok(()) => {
                                        self.status = format!("Renamed -> {}", new_leaf);
                                        self.refresh();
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
            KeyEvent::Escape if !self.filter_buf.is_empty() => {
                self.filter_buf.clear();
                self.apply_filter();
                self.status = String::from("Filter cleared");
                (true, None)
            }
            KeyEvent::Up => {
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
                self.status = self.entries[next].name.clone();
                (true, None)
            }
            KeyEvent::Down => {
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
                if self.cwd != "disk" && self.cwd != ".Trash" {
                    loop {
                        let cand = if self.cwd.is_empty() {
                            format!("folder_{}", self.next_dir_id)
                        } else {
                            format!("{}/folder_{}", self.cwd, self.next_dir_id)
                        };
                        self.next_dir_id += 1;
                        if !fs::is_dir(&cand) {
                            let _ = fs::mkdir(&cand);
                            self.refresh();
                            self.status = String::from("Dir created");
                            return (true, None);
                        }
                    }
                }
                return (false, None);
            }
            // [+New]
            if mx >= ox + 134 && mx < ox + 170 {
                if self.cwd != "disk" && self.cwd != ".Trash" {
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
                            self.status = format!("Copied {}", item.name);
                            return (true, None);
                        }
                    }
                }
                return (false, None);
            }
            // [Paste] or [Empty] in Trash
            if mx >= ox + 214 && mx < ox + 256 {
                if self.cwd == ".Trash" {
                    let n = fs::empty_trash();
                    self.refresh();
                    self.status = format!("Emptied {}", n);
                    return (true, None);
                } else if let Some(ref src) = self.clipboard_src.clone() {
                    let base = src.rsplit('/').next().unwrap_or("copy.txt");
                    let mut dst = if self.cwd.is_empty() {
                        String::from(base)
                    } else {
                        format!("{}/{}", self.cwd, base)
                    };
                    if &dst == src {
                        dst = if self.cwd.is_empty() {
                            format!("copy_{}", base)
                        } else {
                            format!("{}/copy_{}", self.cwd, base)
                        };
                    }
                    match fs::copy(src, &dst) {
                        Ok(_) => {
                            self.refresh();
                            self.status = format!("Pasted {}", base);
                        }
                        Err(e) => self.status = String::from(e),
                    }
                    return (true, None);
                }
                return (false, None);
            }
            // [Ren]
            if mx >= ox + 260 && mx < ox + 292 {
                if let Some(idx) = self.selected {
                    if let Some(item) = self.entries.get(idx) {
                        if !item.is_dir && !item.is_disk && self.cwd != ".Trash" {
                            self.renaming = true;
                            self.rename_buf = item.name.clone();
                            self.status = String::from("Renaming...");
                            return (true, None);
                        }
                    }
                }
                return (false, None);
            }
            // [Trash] or [Rest]
            if mx >= ox + 296 && mx < ox + 340 {
                return (self.trash_selected(), None);
            }
            // [Grid/List]
            let view_x = ox + cw.saturating_sub(50);
            if mx >= view_x && mx < view_x + 44 {
                self.view_grid = !self.view_grid;
                self.status = String::from(if self.view_grid { "Grid view" } else { "List view" });
                return (true, None);
            }
            // Compact filter chip click in toolbar
            if (self.filter_active || !self.filter_buf.is_empty()) && view_x > ox + 394 {
                let chip_x = ox + 344;
                let chip_w = view_x.saturating_sub(chip_x + 4);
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

        // Interactive Path Breadcrumb Bar hit test
        if my >= crumb_y && my < crumb_y + FINDER_CRUMB_H && mx >= ex && mx < ex + ew {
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

        // Left Sidebar hit test
        let sb_top = oy + TOOLBAR_H + 1;
        if mx >= ox && mx < ox + FINDER_SIDEBAR_W && my >= sb_top + 18 && my < status_y {
            let row = (my - (sb_top + 18)) / 20;
            if row < FINDER_SIDEBAR_ITEMS.len() {
                self.navigate_push(String::from(FINDER_SIDEBAR_ITEMS[row].1));
                self.status = format!("{}", FINDER_SIDEBAR_ITEMS[row].0);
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

        // Interactive right-edge overlay scrollbar track click/scrub
        let track_y = ey + 4;
        let track_h = eh.saturating_sub(8);
        if ew >= 24 && mx >= ex + ew.saturating_sub(11) && mx < ex + ew && my >= track_y && my < track_y + track_h {
            if self.view_grid {
                let cols = Self::grid_cols(ew);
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
            if (self.filter_active || !self.filter_buf.is_empty()) && view_x > ox + 394 {
                let chip_x = ox + 344;
                let chip_w = view_x.saturating_sub(chip_x + 4);
                let chip_bg = if self.filter_active {
                    pal.accent
                } else {
                    Color::rgb(30, 128, 196)
                };
                fb.fill_rounded_rect(chip_x, by, chip_w, 18, 5, chip_bg);
                fb.draw_rounded_rect_outline_alpha(chip_x, by, chip_w, 18, 5, color::WHITE, 64);
                let chip_txt = if self.filter_active {
                    format!("/{}_", self.filter_buf)
                } else {
                    format!("/{} x", self.filter_buf)
                };
                fb.draw_str_clipped(
                    chip_x + 5,
                    by + 5,
                    chip_w.saturating_sub(10),
                    &chip_txt,
                    color::WHITE,
                    None,
                );
            }
            draw_button(
                fb,
                view_x,
                by,
                44,
                18,
                if self.view_grid { i18n::tr("List", "列表") } else { i18n::tr("Grid", "网格") },
                pal.accent,
            );
        }

        // Sidebar
        let sb_y = oy + TOOLBAR_H + 1;
        let sb_h = status_y.saturating_sub(sb_y);
        fb.fill_rect(ox, sb_y, FINDER_SIDEBAR_W, sb_h, pal.surface_alt);
        fb.draw_vline(ox + FINDER_SIDEBAR_W, sb_y, sb_h, pal.win_border);
        ttf::draw_str(fb, ox + 8, sb_y + 3, i18n::tr("Favorites", "常用位置"), 11, pal.text_muted, FINDER_SIDEBAR_W - 12);
        const FINDER_SIDEBAR_ZH: [&str; FINDER_SIDEBAR_ITEMS.len()] = [
            "根目录", "桌面", "个人主目录", "文稿", "图片壁纸", "影片视频", "下载", "应用程序", "系统磁盘", "USB 优盘", "废纸篓",
        ];
        for (i, &(label, target)) in FINDER_SIDEBAR_ITEMS.iter().enumerate() {
            let iy = sb_y + 18 + i * 20;
            if iy + 18 > status_y {
                break;
            }
            let active = self.cwd == target;
            let hovered = !active && self.hover_sidebar == Some(i);
            if active {
                fb.fill_rounded_rect(ox + 4, iy, FINDER_SIDEBAR_W - 8, 18, 5, pal.accent);
            } else if hovered {
                fb.fill_rounded_rect(ox + 4, iy, FINDER_SIDEBAR_W - 8, 18, 5, hover_bg);
            }
            let fg = if active { color::WHITE } else { pal.text_primary };
            let shown_lbl = if i18n::is_zh() { FINDER_SIDEBAR_ZH[i] } else { label };
            ttf::draw_str(fb, ox + 9, iy + 3, shown_lbl, 12, fg, FINDER_SIDEBAR_W - 16);
        }

        // Interactive Path Breadcrumb Bar
        if ew >= 48 {
            fb.fill_rounded_rect(ex, crumb_y, ew, FINDER_CRUMB_H, 5, crumb_bg);
            fb.draw_rounded_rect_outline(ex, crumb_y, ew, FINDER_CRUMB_H, 5, pal.win_border);
            let ranges = self.crumb_hit_ranges(ex, ew);
            let last_i = ranges.len().saturating_sub(1);
            for (i, (cx, cw_s, lbl, _)) in ranges.iter().enumerate() {
                if i > 0 {
                    fb.draw_str(cx.saturating_sub(10), crumb_y + 6, ">", pal.text_muted, None);
                }
                let is_hov = self.hover_crumb == Some(i);
                if is_hov {
                    fb.fill_rounded_rect(*cx, crumb_y + 2, *cw_s, FINDER_CRUMB_H - 4, 4, hover_bg);
                }
                let fg = if i == last_i {
                    pal.text_primary
                } else if is_hov {
                    pal.accent_bright
                } else {
                    pal.text_muted
                };
                ttf::draw_str(fb, cx + 4, crumb_y + 4, lbl, 11, fg, cw_s.saturating_sub(8));
            }
        }

        // Main file area
        if ew < 48 || eh < 32 {
            return;
        }
        fb.fill_rounded_rect(ex, ey, ew, eh, 6, canvas_bg);
        fb.draw_rounded_rect_outline(ex, ey, ew, eh, 6, pal.win_border);

        let list_w = ew.saturating_sub(10);
        if self.entries.is_empty() {
            let empty_msg = if !self.filter_buf.is_empty() {
                i18n::tr("No matching items", "无匹配项")
            } else {
                i18n::tr("This folder is empty", "此文件夹为空")
            };
            let cx_mid = ex + ew / 2;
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
            let tw = ttf::text_width_px(empty_msg, 13).min(ew.saturating_sub(16));
            ttf::draw_str(
                fb,
                ex + ew.saturating_sub(tw) / 2,
                cy_mid + 4,
                empty_msg,
                13,
                pal.text_muted,
                ew.saturating_sub(16),
            );
        } else if self.view_grid {
            let cols = Self::grid_cols(ew);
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
                } else if is_hov {
                    fb.fill_rounded_rect(cx + 2, cy + 2, cell_w - 4, cell_h - 4, 7, hover_bg);
                }
                let ix = cx + cell_w.saturating_sub(26) / 2;
                let iy = cy + 6;
                icons::draw_finder_item_icon(
                    fb,
                    ix,
                    iy,
                    item.is_app,
                    item.is_img,
                    item.is_lnk,
                    item.is_dir,
                    item.is_disk,
                );
                let label_fg = if is_sel { color::WHITE } else { pal.text_primary };
                fb.draw_str_centered(cx, cy + 38, cell_w.saturating_sub(4), &item.name, label_fg, None);
            }
            let total_rows = (self.entries.len() + cols - 1) / cols;
            let scroll_row = self.scroll / cols;
            fb.draw_apple_scrollbar(
                ex + ew.saturating_sub(9),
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
            let max_rows = (eh.saturating_sub(8) / row_h).max(1);
            self.visible_rows.set(max_rows);
            for (r, item) in self
                .entries
                .iter()
                .skip(self.scroll)
                .take(max_rows)
                .enumerate()
            {
                let idx = self.scroll + r;
                let ry = ey + 4 + r * row_h;
                let is_sel = self.selected == Some(idx);
                let is_hov = !is_sel && self.hover_item == Some(idx);
                if is_sel {
                    fb.fill_rounded_rect(ex + 3, ry, list_w.saturating_sub(4), row_h - 1, 5, pal.accent);
                } else if is_hov {
                    fb.fill_rounded_rect(ex + 3, ry, list_w.saturating_sub(4), row_h - 1, 5, hover_bg);
                } else if r % 2 == 1 {
                    fb.fill_rect(ex + 3, ry, list_w.saturating_sub(4), row_h - 1, zebra_bg);
                }
                let is_wapp = !item.is_dir && item.name.to_ascii_lowercase().ends_with(".wapp");
                let (tag, tag_col) = if is_sel {
                    (
                        if item.is_app { "[APP ]" } else if is_wapp { "[WAPP]" } else if item.is_img { "[IMG ]" } else if item.is_lnk { "[LNK ]" } else if item.is_dir { "[DIR ]" } else if item.is_disk { "[DISK]" } else { "[RAM ]" },
                        color::WHITE,
                    )
                } else if item.is_app {
                    ("[APP ]", pal.accent_bright)
                } else if is_wapp {
                    ("[WAPP]", Color::rgb(34, 168, 76))
                } else if item.is_img {
                    ("[IMG ]", Color::rgb(218, 62, 138))
                } else if item.is_lnk {
                    ("[LNK ]", pal.accent_bright)
                } else if item.is_dir {
                    ("[DIR ]", Color::rgb(208, 128, 16))
                } else if item.is_disk {
                    ("[DISK]", pal.accent)
                } else {
                    ("[RAM ]", Color::rgb(34, 168, 76))
                };
                fb.draw_str(ex + 7, ry + 5, tag, tag_col, None);
                let size_str = if item.is_app {
                    String::from("<app>")
                } else if item.is_dir {
                    String::from("<dir>")
                } else if item.size >= 1024 {
                    format!("{}K", item.size / 1024)
                } else {
                    format!("{}B", item.size)
                };
                let size_cols = size_str.len();
                let name_max_w = list_w.saturating_sub(70 + size_cols * 8);
                let name_fg = if is_sel { color::WHITE } else { pal.text_primary };
                let size_fg = if is_sel { Color::rgb(228, 240, 255) } else { pal.text_muted };
                fb.draw_str_clipped(ex + 62, ry + 5, name_max_w, &item.name, name_fg, None);
                if list_w > (size_cols + 2) * 8 {
                    fb.draw_str(
                        ex + list_w - (size_cols + 1) * 8,
                        ry + 5,
                        size_str.as_str(),
                        size_fg,
                        None,
                    );
                }
            }
            fb.draw_apple_scrollbar(
                ex + ew.saturating_sub(9),
                ey + 4,
                eh.saturating_sub(8),
                self.scroll,
                max_rows,
                self.entries.len(),
                self.hover_scrollbar,
                !is_light,
            );
        }

        // Quick Look Preview Bar
        let ph = status_y.saturating_sub(py + 4);
        if ph >= 28 {
            fb.fill_rounded_rect(ex, py, ew, ph, 6, pal.surface_alt);
            fb.draw_rounded_rect_outline(ex, py, ew, ph, 6, pal.win_border);
            if self.renaming {
                let max_c = ew.saturating_sub(14) / 8;
                let msg = format!("Rename: {}_  (Enter=Save, Esc=Cancel)", self.rename_buf);
                for (ci, ch_val) in msg.chars().take(max_c).enumerate() {
                    fb.draw_char(ex + 6 + ci * 8, py + 8, ch_val, Color::rgb(208, 128, 16), None);
                }
            } else if self.filter_active {
                let max_c = ew.saturating_sub(14) / 8;
                let msg = format!(
                    "Filter: /{}_  ({} match | Enter=Apply, Esc=Clear)",
                    self.filter_buf,
                    self.entries.len()
                );
                for (ci, ch_val) in msg.chars().take(max_c).enumerate() {
                    fb.draw_char(ex + 6 + ci * 8, py + 8, ch_val, pal.accent_bright, None);
                }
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

        // Bottom Status Bar (`N items · X KiB` + active filter pill)
        fb.fill_rect(ox, status_y, cw, FINDER_STATUS_H, pal.title_inactive);
        fb.draw_hline(ox, status_y, cw, pal.win_border);
        let total_bytes: usize = self.entries.iter().map(|e| e.size).sum();
        let total_kib = (total_bytes + 1023) / 1024;
        let summary = if i18n::is_zh() {
            format!("{} 项 · {} KiB", self.entries.len(), total_kib)
        } else {
            format!("{} items · {} KiB", self.entries.len(), total_kib)
        };
        ttf::draw_str(fb, ox + 10, status_y + 4, &summary, 11, pal.text_muted, cw.saturating_sub(130));
        if !self.filter_buf.is_empty() {
            let pill = format!("Filter: /{}", self.filter_buf);
            let pw_pill = (ttf::text_width_px(&pill, 11) + 12).min(140);
            let px_pill = ox + cw.saturating_sub(pw_pill + 8);
            fb.fill_rounded_rect(px_pill, status_y + 3, pw_pill, 14, 7, pal.accent);
            ttf::draw_str(fb, px_pill + 6, status_y + 4, &pill, 11, color::WHITE, pw_pill.saturating_sub(10));
        } else if cw >= 240 {
            let st_w = ttf::text_width_px(&self.status, 11).min(140);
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

/// Visual Commercial `.wapp` App Store backed by live Ed25519 PKI verification and `/disk/apps/` persistence.
pub struct AppStoreApp {
    view: StoreView,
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
            scroll: 0,
            status_line: String::from("Signed .wapp Store | Root CA Ed25519 verified | /disk/apps/"),
            status_is_error: false,
            hover_tab: None,
            hover_card: None,
            hover_btn: None,
            hover_scrollbar: false,
        }
    }

    #[inline]
    fn card_height(ch: usize) -> usize {
        if ch >= 220 { 50 } else { 44 }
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
        let card_y0 = oy + TOOLBAR_H + 8;
        let card_h = Self::card_height(ch);
        let max_cards = ch.saturating_sub(TOOLBAR_H + 46) / card_h;
        let mut new_card = None;
        let mut new_btn = None;
        if mx >= card_x && mx < card_x + card_w && my >= card_y0 && max_cards > 0 {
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
        let list_h = ch.saturating_sub(TOOLBAR_H + 46);
        let new_sb = mx >= ox + cw.saturating_sub(12)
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
        let total = match self.view {
            StoreView::Discover | StoreView::Installed => store_live::catalog().len(),
            StoreView::Bundles => pkg::catalog().len(),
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

        // Tabs row: [Discover] [Installed] [Bundles]
        if my >= oy + 5 && my < oy + 23 {
            if mx >= ox + 8 && mx < ox + 78 {
                self.view = StoreView::Discover;
                self.scroll = 0;
                return (true, None);
            }
            if mx >= ox + 82 && mx < ox + 158 {
                self.view = StoreView::Installed;
                self.scroll = 0;
                return (true, None);
            }
            if mx >= ox + 162 && mx < ox + 228 {
                self.view = StoreView::Bundles;
                self.scroll = 0;
                return (true, None);
            }
        }

        let card_x = ox + 8;
        let card_w = cw.saturating_sub(24);
        let card_y0 = oy + TOOLBAR_H + 8;
        let card_h = Self::card_height(ch);
        let max_cards = ch.saturating_sub(TOOLBAR_H + 46) / card_h;
        let list_h = ch.saturating_sub(TOOLBAR_H + 46);

        // Interactive right-edge overlay scrollbar track click/scrub
        if mx >= ox + cw.saturating_sub(12) && mx < ox + cw && my >= card_y0 && my < card_y0 + list_h {
            let total = match self.view {
                StoreView::Bundles => pkg::catalog().len(),
                StoreView::Discover => store_live::catalog().len(),
                StoreView::Installed => store_live::catalog()
                    .iter()
                    .filter(|it| store_live::is_installed(it.id))
                    .count(),
            };
            if let Some(ns) = scrollbar_click_to_offset(my, card_y0, list_h, max_cards.max(1), total) {
                self.scroll = ns;
                return (true, None);
            }
        }

        if self.view == StoreView::Bundles {
            let mut shown_idx = 0usize;
            for spec in pkg::catalog().iter().skip(self.scroll) {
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

        let installed_only = self.view == StoreView::Installed;
        let catalog = store_live::catalog();
        let mut shown_idx = 0usize;
        for item in catalog.iter().skip(self.scroll) {
            let inst = store_live::is_installed(item.id);
            if installed_only && !inst {
                continue;
            }
            if shown_idx >= max_cards {
                break;
            }
            let cy = card_y0 + shown_idx * card_h;
            shown_idx += 1;
            let btn_y = cy + (card_h.saturating_sub(26)) / 2;
            if my >= btn_y && my < btn_y + 22 {
                if !inst {
                    let gx = card_x + card_w.saturating_sub(66);
                    if mx >= gx && mx < gx + 58 {
                        match store_live::install_catalog_app(item.id) {
                            Ok(rec) => {
                                let short_sha = &rec.sha256_hex[..12.min(rec.sha256_hex.len())];
                                self.status_is_error = false;
                                self.status_line = format!(
                                    "Installed {} v{} [Ed25519 {}..]",
                                    rec.id, rec.version, short_sha
                                );
                                return (true, Some(AppStoreAction::RefreshDesktop));
                            }
                            Err(e) => {
                                self.status_is_error = true;
                                self.status_line = format!("Install failed: {}", e);
                                return (true, None);
                            }
                        }
                    }
                } else {
                    let ox_open = card_x + card_w.saturating_sub(148);
                    let ox_dt = card_x + card_w.saturating_sub(96);
                    let ox_del = card_x + card_w.saturating_sub(44);
                    if mx >= ox_open && mx < ox_open + 46 {
                        match store_live::launch_app(item.id) {
                            Ok(out) => {
                                let first = out.lines().next().unwrap_or("Launched");
                                self.status_is_error = false;
                                self.status_line = format!("Run: {}", first);
                                return (true, None);
                            }
                            Err(e) => {
                                self.status_is_error = true;
                                self.status_line = format!("Launch failed: {}", e);
                                return (true, None);
                            }
                        }
                    }
                    if mx >= ox_dt && mx < ox_dt + 46 {
                        if shortcuts::has_package_shortcut(item.id) {
                            if shortcuts::remove_by_target_pkg(item.id) {
                                self.status_is_error = false;
                                self.status_line = format!("Unpinned {} from Desktop", item.id);
                                return (true, Some(AppStoreAction::RefreshDesktop));
                            }
                            self.status_is_error = true;
                            self.status_line = String::from("Desktop shortcut not found");
                            return (true, None);
                        } else {
                            match shortcuts::add_package(item.id, None) {
                                Ok(_) => {
                                    self.status_is_error = false;
                                    self.status_line = format!("Pinned {} -> Desktop", item.name);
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
                        match store_live::uninstall_app(item.id) {
                            Ok(()) => {
                                shortcuts::remove_for_package(item.id);
                                self.status_is_error = false;
                                self.status_line = format!("Uninstalled {} (/disk/apps synced)", item.id);
                                return (true, Some(AppStoreAction::RefreshDesktop));
                            }
                            Err(e) => {
                                self.status_is_error = true;
                                self.status_line = format!("Uninstall failed: {}", e);
                                return (true, None);
                            }
                        }
                    }
                }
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
        let card_tint = if is_light {
            Color::rgb(255, 255, 255)
        } else {
            Color::rgb(255, 255, 255)
        };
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

        let installed_records = store_live::list_installed_persistent();
        let catalog = store_live::catalog();
        let badge = if self.view == StoreView::Bundles {
            format!("{}/{}", pkg::installed().len(), pkg::catalog().len())
        } else {
            format!("{}/{}", installed_records.len(), catalog.len())
        };
        let bw = badge.len() * 8;

        // Real Ed25519 Verified trust badge in toolbar
        if cw >= 390 + bw {
            let pill_x = ox + 234;
            let pill_w = 140usize;
            fb.fill_rounded_rect(pill_x, oy + 5, pill_w, 18, 9, Color::rgb(22, 148, 92));
            fb.draw_rounded_rect_outline_alpha(pill_x, oy + 5, pill_w, 18, 9, color::WHITE, 52);
            fb.draw_str_centered(pill_x, oy + 10, pill_w, "Ed25519 Verified", color::WHITE, None);
        } else if cw >= 306 + bw {
            let pill_x = ox + 234;
            let pill_w = 64usize;
            fb.fill_rounded_rect(pill_x, oy + 5, pill_w, 18, 9, Color::rgb(22, 148, 92));
            fb.draw_str_centered(pill_x, oy + 10, pill_w, "Ed25519", color::WHITE, None);
        }

        if cw > 236 + bw {
            fb.draw_str(ox + cw - bw - 10, oy + 10, &badge, pal.accent_bright, None);
        }

        let card_x = ox + 8;
        let card_w = cw.saturating_sub(24);
        let card_y0 = oy + TOOLBAR_H + 8;
        let card_h = Self::card_height(ch);
        let card_body_h = card_h.saturating_sub(6);
        let max_cards = ch.saturating_sub(TOOLBAR_H + 46) / card_h;
        let list_h = ch.saturating_sub(TOOLBAR_H + 46);
        let total_items: usize;

        if self.view == StoreView::Bundles {
            let pkgs = pkg::catalog();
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
            let installed_only = self.view == StoreView::Installed;
            let filtered: Vec<_> = catalog
                .iter()
                .filter(|it| !installed_only || store_live::is_installed(it.id))
                .collect();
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

            if shown == 0 && installed_only {
                ttf::draw_str(
                    fb,
                    card_x + 12,
                    card_y0 + 18,
                    i18n::tr(
                        "No signed .wapp apps installed yet. Open Discover to install.",
                        "暂未安装签名 .wapp 应用，请切换到“精选”点击安装。",
                    ),
                    12,
                    pal.text_muted,
                    card_w.saturating_sub(24),
                );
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

pub struct IotApp {
    status: String,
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
            scroll: 0,
            hover_card: None,
            hover_toggle: None,
            hover_temp: None,
            hover_btn: None,
            hover_scrollbar: false,
        }
    }

    #[inline]
    fn iot_layout(win: &Window) -> (usize, usize, usize, usize, usize, usize, usize, usize, usize, usize) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        let hdr_h = 34usize;
        let ex = ox + 10;
        let ey = oy + hdr_h + 8;
        let ew = cw.saturating_sub(20);
        let eh = ch.saturating_sub(hdr_h + 16);
        let row_h = 62usize;
        let max_rows = (eh / row_h).max(1);
        (ox, oy, cw, ch, ex, ey, ew, eh, row_h, max_rows)
    }

    #[inline]
    fn header_btn_rects(ox: usize, oy: usize, cw: usize) -> ((usize, usize, usize, usize), (usize, usize, usize, usize)) {
        let by = oy + 7;
        let bh = 20usize;
        let dhcp_x = ox + 136;
        let dhcp_w = 54usize;
        let ref_x = dhcp_x + dhcp_w + 6;
        let ref_w = 66usize.min(cw.saturating_sub(ref_x.saturating_sub(ox) + 8));
        ((dhcp_x, by, dhcp_w, bh), (ref_x, by, ref_w, bh))
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        let total = iot::list().len();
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
        let new_btn = if cw >= 270 {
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
        let card_h = row_h.saturating_sub(8);
        let devices = iot::list();
        let mut new_card = None;
        let mut new_toggle = None;
        let mut new_temp = None;
        if mx >= ex && mx < ex + card_w && my >= ey && my < ey + eh {
            let slot = (my - ey) / row_h;
            let cy = ey + slot * row_h;
            if slot < max_rows && self.scroll + slot < devices.len() && my < cy + card_h {
                new_card = Some(slot);
                let toggle_x = ex + card_w.saturating_sub(48);
                let toggle_y = cy + card_h.saturating_sub(20) / 2;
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

        let ((dx, dy, dw, dh), (rx, ry, rw, rh)) = Self::header_btn_rects(ox, oy, cw);
        if cw >= 270 && my >= dy && my < dy + dh {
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

        if ew < 120 || eh < 48 {
            return false;
        }

        let devices = iot::list();
        if mx >= ex + ew.saturating_sub(11) && mx < ex + ew && my >= ey && my < ey + eh {
            if let Some(ns) = scrollbar_click_to_offset(my, ey, eh, max_rows, devices.len()) {
                self.scroll = ns;
                return true;
            }
        }

        let card_w = ew.saturating_sub(12);
        let card_h = row_h.saturating_sub(8);
        let skip = self.scroll.min(devices.len().saturating_sub(1));
        for (slot, dev) in devices.iter().skip(skip).take(max_rows).enumerate() {
            let cy = ey + slot * row_h;
            if my < cy || my >= cy + card_h {
                continue;
            }
            let toggle_x = ex + card_w.saturating_sub(48);
            let toggle_y = cy + card_h.saturating_sub(20) / 2;
            if mx >= toggle_x.saturating_sub(4)
                && mx < toggle_x + 42
                && my >= toggle_y.saturating_sub(5)
                && my < toggle_y + 25
            {
                match iot::toggle(dev.id) {
                    Ok(reply) => {
                        self.status = format!("{}: {}", dev.id, reply);
                    }
                    Err(e) => {
                        self.status = format!("{}: {}", dev.id, e);
                    }
                }
                return true;
            }
            if dev.kind == DeviceKind::UartMcu && card_w >= 210 {
                let temp_x = toggle_x.saturating_sub(56);
                if mx >= temp_x && mx < temp_x + 48 && my >= toggle_y.saturating_sub(2) && my < toggle_y + 22 {
                    match iot::mcu_send("temp") {
                        Ok(reply) => {
                            self.status = format!("mcu: {}", reply);
                        }
                        Err(e) => {
                            self.status = String::from(e);
                        }
                    }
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
        let hdr_h = 34usize;
        let canvas_bg = if is_light {
            Color::rgb(242, 244, 249)
        } else {
            pal.win_bg
        };

        fb.fill_rect(ox, oy, cw, ch, canvas_bg);
        fb.fill_rect(ox, oy, cw, hdr_h, pal.title_inactive);
        fb.draw_hline(ox, oy + hdr_h, cw, pal.win_border);

        // Left: Apple HomeKit network status pill
        let net_up = net::is_up();
        let ip_label = if net_up {
            let cfg = net::config();
            format!("{}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3])
        } else {
            String::from(i18n::tr("Home Offline", "局域网离线"))
        };
        let pill_w = 122usize.min(cw.saturating_sub(16));
        fb.fill_rounded_rect_alpha(
            ox + 8,
            oy + 7,
            pill_w,
            20,
            10,
            if is_light { color::WHITE } else { Color::rgb(255, 255, 255) },
            if is_light { 215 } else { 22 },
        );
        fb.draw_rounded_rect_outline_alpha(
            ox + 8,
            oy + 7,
            pill_w,
            20,
            10,
            if is_light { pal.win_border } else { color::WHITE },
            if is_light { 160 } else { 36 },
        );
        fb.draw_circle_aa(
            (ox + 18) as isize * 2,
            (oy + 17) as isize * 2,
            7,
            if net_up { Color::rgb(52, 199, 89) } else { color::TERM_AMBER },
        );
        ttf::draw_str(
            fb,
            ox + 26,
            oy + 11,
            &ip_label,
            11,
            pal.text_primary,
            pill_w.saturating_sub(24),
        );

        // Segmented HomeKit action pills: DHCP & Refresh
        let ((dx, dy, dw, dh), (rx, ry, rw, rh)) = Self::header_btn_rects(ox, oy, cw);
        if cw >= 270 && rw >= 36 {
            let dhcp_bg = if self.hover_btn == Some(0) {
                pal.accent.lighten(22)
            } else {
                pal.accent
            };
            let ref_base = pal.surface_alt;
            let ref_bg = if self.hover_btn == Some(1) {
                ref_base.lighten(if is_light { 8 } else { 22 })
            } else {
                ref_base
            };
            draw_pill_button(fb, dx, dy, dw, dh, "DHCP", dhcp_bg);
            draw_pill_button(fb, rx, ry, rw, rh, i18n::tr("Refresh", "刷新"), ref_bg);
        }

        // Right status subtitle in header
        let st_left = rx + rw + 10;
        let st_avail = (ox + cw).saturating_sub(st_left + 10);
        if st_avail >= 48 {
            let st_w = ttf::text_width_px(&self.status, 11).min(st_avail);
            let sx = ox + cw - st_w - 10;
            ttf::draw_str(fb, sx, oy + 11, &self.status, 11, pal.accent_bright, st_w);
        }

        if ew < 48 || eh < 48 {
            return;
        }

        let devices = iot::list();
        let card_w = ew.saturating_sub(12);
        let card_h = row_h.saturating_sub(8);
        let skip = self.scroll.min(devices.len().saturating_sub(1));

        for (slot, dev) in devices.iter().skip(skip).take(max_rows).enumerate() {
            let cy = ey + slot * row_h;
            let hovered = self.hover_card == Some(slot);
            let card_bg = if is_light {
                color::WHITE
            } else {
                Color::rgb(255, 255, 255)
            };
            let card_alpha = if is_light {
                if hovered { 255 } else { 232 }
            } else if dev.on {
                if hovered { 42 } else { 30 }
            } else if hovered {
                32
            } else {
                18
            };
            let rim_col = if hovered {
                pal.accent_bright
            } else if dev.on {
                Color::rgb(52, 199, 89)
            } else if is_light {
                pal.win_border
            } else {
                color::WHITE
            };
            let rim_alpha = if hovered {
                165
            } else if dev.on {
                if is_light { 135 } else { 96 }
            } else if is_light {
                150
            } else {
                28
            };

            fb.fill_rounded_rect_alpha(ex, cy, card_w, card_h, 12, card_bg, card_alpha);
            fb.draw_rounded_rect_outline_alpha(ex, cy, card_w, card_h, 12, rim_col, rim_alpha);

            // HomeKit circular accessory status glyph on card left
            let badge_sz = 32usize;
            let bx = ex + 10;
            let by = cy + card_h.saturating_sub(badge_sz) / 2;
            let (badge_col, badge_alpha, inner_col) = if dev.on {
                match dev.kind {
                    DeviceKind::UartMcu => (Color::rgb(245, 158, 11), 220, color::WHITE),
                    DeviceKind::WifiMqtt => (Color::rgb(14, 165, 233), 220, color::WHITE),
                    DeviceKind::WifiUdp => (Color::rgb(139, 92, 246), 220, color::WHITE),
                    DeviceKind::WifiHttp => (Color::rgb(52, 199, 89), 220, color::WHITE),
                }
            } else if is_light {
                (Color::rgb(218, 224, 236), 220, Color::rgb(112, 118, 134))
            } else {
                (Color::rgb(255, 255, 255), 26, Color::rgb(156, 166, 188))
            };
            fb.fill_rounded_rect_alpha(bx, by, badge_sz, badge_sz, 16, badge_col, badge_alpha);
            let bcx2 = (bx + badge_sz / 2) as isize * 2;
            let bcy2 = (by + badge_sz / 2) as isize * 2;
            fb.draw_ring_aa(bcx2, bcy2, 14, 10, inner_col, 230);
            if dev.on {
                fb.draw_circle_aa(bcx2, bcy2, 5, inner_col);
            }

            // Right-aligned tactile Apple HomeKit capsule toggle + optional MCU Temp pill
            let toggle_x = ex + card_w.saturating_sub(48);
            let toggle_y = cy + card_h.saturating_sub(20) / 2;
            let has_temp = dev.kind == DeviceKind::UartMcu && card_w >= 210;
            if card_w >= 130 {
                let tog_hov = self.hover_toggle == Some(slot);
                fb.draw_apple_toggle(toggle_x, toggle_y, dev.on, tog_hov, !is_light);
                if has_temp {
                    let temp_x = toggle_x.saturating_sub(56);
                    let temp_base = pal.surface_alt;
                    let temp_bg = if self.hover_temp == Some(slot) {
                        temp_base.lighten(if is_light { 8 } else { 22 })
                    } else {
                        temp_base
                    };
                    draw_pill_button(fb, temp_x, toggle_y, 48, 20, i18n::tr("Temp", "温度"), temp_bg);
                }
            }

            // Title + HomeKit status subtitle (TrueType, zero broken char-by-char loops!)
            let text_x = bx + badge_sz + 12;
            let right_reserve = if has_temp { 116 } else { 60 };
            let text_w = (ex + card_w).saturating_sub(text_x + right_reserve);
            let state_word = if dev.on {
                i18n::tr("On", "已开启")
            } else {
                i18n::tr("Off", "已关闭")
            };
            let title_line = format!("{} · {}", dev.name, state_word);
            ttf::draw_str(fb, text_x, cy + 9, &title_line, 13, pal.text_primary, text_w);

            let endpoint = match dev.kind {
                DeviceKind::WifiHttp => format!(
                    "HTTP {}.{}.{}.{}:{} {}",
                    dev.ip[0], dev.ip[1], dev.ip[2], dev.ip[3], dev.port, dev.target
                ),
                DeviceKind::WifiMqtt => format!(
                    "MQTT {}.{}.{}.{}:{} {}",
                    dev.ip[0], dev.ip[1], dev.ip[2], dev.ip[3], dev.port, dev.target
                ),
                DeviceKind::WifiUdp => format!(
                    "UDP {}.{}.{}.{}:{}",
                    dev.ip[0], dev.ip[1], dev.ip[2], dev.ip[3], dev.port
                ),
                DeviceKind::UartMcu => format!("UART COM2 {:#x} {}", dev.port, dev.target),
            };
            let sub_line = if dev.last_reply.is_empty() {
                endpoint
            } else {
                format!("{} · {}", endpoint, dev.last_reply)
            };
            let sub_col = if dev.on {
                if is_light {
                    Color::rgb(28, 134, 62)
                } else {
                    Color::rgb(110, 231, 183)
                }
            } else {
                pal.text_muted
            };
            ttf::draw_str(fb, text_x, cy + 30, &sub_line, 11, sub_col, text_w);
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
}

/// 64-bit integer macOS-style Calculator app (`no_std`, zero floats).
pub struct CalculatorApp {
    acc: i64,
    cur: i64,
    pending_op: Option<char>,
    fresh_input: bool,
    error: bool,
    hovered_cell: Option<(usize, usize)>,
}

const CALC_KEYS: [[&str; 4]; 5] = [
    ["C", "+/-", "%", "/"],
    ["7", "8", "9", "*"],
    ["4", "5", "6", "-"],
    ["1", "2", "3", "+"],
    ["0", "BS", "=", "="],
];

impl CalculatorApp {
    pub fn new() -> Self {
        Self {
            acc: 0,
            cur: 0,
            pending_op: None,
            fresh_input: true,
            error: false,
            hovered_cell: None,
        }
    }

    fn grid_geom(win: &Window) -> Option<(usize, usize, usize, usize, usize, usize, usize, usize, usize)> {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 120 || ch < 160 {
            return None;
        }
        let pad = 10usize;
        let disp_h = if ch >= 220 { 58usize } else { 44usize };
        let gx0 = ox + pad;
        let gy0 = oy + 8 + disp_h + 8;
        let gw = cw.saturating_sub(pad * 2);
        let gh = (oy + ch).saturating_sub(gy0 + 8);
        let cell_w = gw / 4;
        let cell_h = gh / 5;
        if cell_w < 12 || cell_h < 12 {
            return None;
        }
        Some((ox, oy, cw, ch, disp_h, gx0, gy0, cell_w, cell_h))
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let next = if let Some((_, _, _, _, _, gx0, gy0, cell_w, cell_h)) = Self::grid_geom(win) {
            if mx >= gx0 && my >= gy0 {
                let col = (mx - gx0) / cell_w;
                let row = (my - gy0) / cell_h;
                if col < 4 && row < 5 {
                    let norm_col = if row == 4 && col == 3 { 2 } else { col };
                    Some((row, norm_col))
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if next != self.hovered_cell {
            self.hovered_cell = next;
            true
        } else {
            false
        }
    }

    pub fn clear_hover(&mut self) -> bool {
        if self.hovered_cell.is_some() {
            self.hovered_cell = None;
            true
        } else {
            false
        }
    }

    fn clear(&mut self) {
        self.acc = 0;
        self.cur = 0;
        self.pending_op = None;
        self.fresh_input = true;
        self.error = false;
    }

    fn apply_op(&mut self) {
        let Some(op) = self.pending_op else {
            self.acc = self.cur;
            return;
        };
        let res = match op {
            '+' => self.acc.checked_add(self.cur),
            '-' => self.acc.checked_sub(self.cur),
            '*' => self.acc.checked_mul(self.cur),
            '/' => {
                if self.cur == 0 {
                    None
                } else {
                    self.acc.checked_div(self.cur)
                }
            }
            '%' => {
                if self.cur == 0 {
                    None
                } else {
                    self.acc.checked_rem(self.cur)
                }
            }
            _ => Some(self.cur),
        };
        match res {
            Some(v) => {
                self.acc = v;
                self.cur = v;
                self.error = false;
            }
            None => {
                self.error = true;
                self.pending_op = None;
            }
        }
    }

    fn press_token(&mut self, tok: &str) -> bool {
        match tok {
            "C" => {
                self.clear();
                true
            }
            "+/-" => {
                if !self.error {
                    self.cur = self.cur.saturating_neg();
                }
                true
            }
            "BS" => {
                if !self.error && !self.fresh_input {
                    self.cur /= 10;
                }
                true
            }
            "+" | "-" | "*" | "/" | "%" => {
                if self.error {
                    return false;
                }
                if !self.fresh_input && self.pending_op.is_some() {
                    self.apply_op();
                } else {
                    self.acc = self.cur;
                }
                self.pending_op = tok.chars().next();
                self.fresh_input = true;
                true
            }
            "=" => {
                if !self.error {
                    self.apply_op();
                    self.pending_op = None;
                    self.fresh_input = true;
                }
                true
            }
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                if self.error {
                    self.clear();
                }
                let digit = (d.as_bytes()[0] - b'0') as i64;
                if self.fresh_input {
                    self.cur = digit;
                    self.fresh_input = false;
                } else if let Some(next) = self.cur.checked_mul(10).and_then(|v| {
                    if self.cur < 0 {
                        v.checked_sub(digit)
                    } else {
                        v.checked_add(digit)
                    }
                }) {
                    self.cur = next;
                }
                true
            }
            _ => false,
        }
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        match ev {
            KeyEvent::Char(b) if b.is_ascii_digit() => {
                let s = [b];
                if let Ok(tok) = core::str::from_utf8(&s) {
                    return self.press_token(tok);
                }
                false
            }
            KeyEvent::Char(b'+') => self.press_token("+"),
            KeyEvent::Char(b'-') => self.press_token("-"),
            KeyEvent::Char(b'*') => self.press_token("*"),
            KeyEvent::Char(b'/') => self.press_token("/"),
            KeyEvent::Char(b'%') => self.press_token("%"),
            KeyEvent::Char(b'=') | KeyEvent::Enter => self.press_token("="),
            KeyEvent::Char(b'c') | KeyEvent::Char(b'C') | KeyEvent::Escape => self.press_token("C"),
            KeyEvent::Backspace => self.press_token("BS"),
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
        let Some((_, _, _, _, _, gx0, gy0, cell_w, cell_h)) = Self::grid_geom(win) else {
            return false;
        };
        if mx < gx0 || my < gy0 {
            return false;
        }
        let col = (mx - gx0) / cell_w;
        let row = (my - gy0) / cell_h;
        if col >= 4 || row >= 5 {
            return false;
        }
        self.press_token(CALC_KEYS[row][col])
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let Some((ox, oy, cw, ch, disp_h, gx0, gy0, cell_w, cell_h)) = Self::grid_geom(win) else {
            return;
        };
        let is_light = pal.win_bg.r > 180;
        let disp_bg = if is_light {
            Color::rgb(255, 255, 255)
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
        let orange = Color::rgb(255, 149, 0);

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        let pad = 10usize;
        let disp_w = cw.saturating_sub(pad * 2);
        fb.fill_rounded_rect(ox + pad, oy + 8, disp_w, disp_h, 10, disp_bg);
        fb.draw_rounded_rect_outline_alpha(
            ox + pad,
            oy + 8,
            disp_w,
            disp_h,
            10,
            pal.win_border,
            if is_light { 190 } else { 110 },
        );

        // Subtle expression preview above result when an operator is pending
        if let Some(op) = self.pending_op {
            let op_s = match op {
                '/' => "/",
                '*' => "x",
                '-' => "-",
                '+' => "+",
                '%' => "%",
                _ => "",
            };
            let expr = format!("{} {}", self.acc, op_s);
            let ew_px = ttf::text_width_px(&expr, 12).min(disp_w.saturating_sub(18));
            let ex = ox + pad + disp_w.saturating_sub(ew_px + 10);
            ttf::draw_str(fb, ex, oy + 12, &expr, 12, pal.text_muted, disp_w.saturating_sub(18));
        }

        let disp = if self.error {
            String::from("Error")
        } else {
            format!("{}", self.cur)
        };
        let avail_disp_w = disp_w.saturating_sub(20);
        let has_ttf = ttf::info().is_some();
        if has_ttf {
            let mut px_sz = if disp_h >= 54 { 28u16 } else { 22u16 };
            while px_sz > 14 && ttf::text_width_px(&disp, px_sz) > avail_disp_w {
                px_sz -= 2;
            }
            let tw = ttf::text_width_px(&disp, px_sz).min(avail_disp_w);
            let dx = ox + pad + disp_w.saturating_sub(tw + 10);
            let dy = oy + 8 + disp_h.saturating_sub(px_sz as usize + 6);
            ttf::draw_str(fb, dx, dy, &disp, px_sz, pal.text_primary, avail_disp_w);
        } else {
            let scale = if disp.len() * 16 <= avail_disp_w && disp_h >= 50 { 2usize } else { 1usize };
            let tw = disp.len() * 8 * scale;
            let dx = ox + pad + disp_w.saturating_sub(tw.min(avail_disp_w) + 10);
            let dy = oy + 8 + disp_h.saturating_sub(8 * scale + 8);
            if scale == 2 {
                fb.draw_str_scaled(dx, dy, &disp, pal.text_primary, None, 2);
            } else {
                fb.draw_str_clipped(dx, dy, avail_disp_w, &disp, pal.text_primary, None);
            }
        }

        let show_ac = self.cur == 0 && self.pending_op.is_none() && self.fresh_input;
        for row in 0..5 {
            for col in 0..4 {
                if row == 4 && col == 3 {
                    continue;
                }
                let tok = CALC_KEYS[row][col];
                let bx = gx0 + col * cell_w + 3;
                let by = gy0 + row * cell_h + 3;
                let bw = if row == 4 && col == 2 {
                    cell_w * 2 - 6
                } else {
                    cell_w.saturating_sub(6)
                };
                let bh = cell_h.saturating_sub(6);
                let is_op_col = col == 3;
                let is_eq = row == 4 && col == 2;
                let op_ch = tok.chars().next();
                let op_active = is_op_col && self.pending_op == op_ch && self.fresh_input;
                let hovered = self.hovered_cell == Some((row, col));

                let base_bg = if op_active {
                    color::WHITE
                } else if is_op_col || is_eq {
                    orange
                } else if row == 0 {
                    fn_bg
                } else {
                    num_bg
                };
                let bg = if hovered {
                    if op_active {
                        Color::rgb(255, 245, 232)
                    } else {
                        base_bg.lighten(22)
                    }
                } else {
                    base_bg
                };
                let fg = if op_active {
                    orange
                } else if is_op_col || is_eq {
                    color::WHITE
                } else {
                    pal.text_primary
                };

                let rad = (bh / 2).min(12);
                fb.fill_rounded_gradient_v(bx, by, bw, bh, rad, bg.lighten(10), bg.darken(6));
                fb.draw_rounded_rect_outline_alpha(
                    bx,
                    by,
                    bw,
                    bh,
                    rad,
                    if op_active { orange } else if hovered { color::WHITE } else { pal.win_border },
                    if op_active { 220 } else if hovered { 96 } else { 42 },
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
                        // Apple backspace pentagon + inner X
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
                        let sz = if lbl.len() == 1 { 16u16 } else { 13u16 };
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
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
    OtaConfirmSlot,
    OtaRollback,
    SetBrightness(u8),
    SetVolume(u8),
    ToggleMute,
    PlayTestChime,
}

/// Adaptive Apple System Settings (Sidebar + Grouped Inset Cards on PC/Tablet, compact top tabs on narrow viewports).
pub struct SettingsApp {
    tab: u8,
    health_notice: Option<String>,
    active_slider: Option<u8>,
    hover_pos: Option<(usize, usize)>,
}

impl SettingsApp {
    pub fn new() -> Self {
        Self {
            tab: 0,
            health_notice: None,
            active_slider: None,
            hover_pos: None,
        }
    }

    pub fn update_hover(&mut self, win: &Window, mx: usize, my: usize) -> bool {
        let next = if win.hit_test(mx, my) {
            Some((mx, my))
        } else {
            None
        };
        let prev = self.hover_pos;
        self.hover_pos = next;
        match (prev, next) {
            (None, None) => false,
            (Some((ax, ay)), Some((bx, by))) => ax / 8 != bx / 8 || ay / 8 != by / 8,
            _ => true,
        }
    }

    pub fn clear_hover(&mut self) -> bool {
        if self.hover_pos.is_some() {
            self.hover_pos = None;
            true
        } else {
            false
        }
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
                let bar_x = px + 148;
                let bar_w = pw.saturating_sub(186).max(40);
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
        let side_w = if use_sidebar { 132usize } else { 0usize };
        let px = ox + side_w + 12;
        let py = oy + if use_sidebar { 10 } else { 36 };
        let pw = cw.saturating_sub(side_w + 24);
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
        let (use_sidebar, ox, oy, cw, _ch, px, py, pw) = Self::content_geom(win);
        if cw < 160 {
            return None;
        }

        // Category navigation (Left Sidebar or Top Tab Strip)
        if use_sidebar {
            if mx >= ox + 8 && mx < ox + 124 && my >= oy + 14 && my < oy + 14 + 5 * 34 {
                let idx = ((my - (oy + 14)) / 34).min(4) as u8;
                if self.tab != idx {
                    self.tab = idx;
                    return Some(SettingsAction::Redraw);
                }
                return None;
            }
        } else if my >= oy + 6 && my < oy + 28 && mx >= ox + 8 && mx < ox + cw - 8 {
            let tw = (cw.saturating_sub(16) / 5).max(1);
            let idx = ((mx - (ox + 8)) / tw).min(4) as u8;
            if self.tab != idx {
                self.tab = idx;
                return Some(SettingsAction::Redraw);
            }
            return None;
        }

        if mx < px || mx >= px + pw {
            return None;
        }

        match self.tab {
            0 => {
                // Tab 0: Appearance & Device Form-Factor
                let ui_gap = 5usize;
                let ui_pill_w = (pw.saturating_sub(ui_gap * 5) / UiPluginId::ALL.len()).clamp(42, 68);
                if my >= py + 22 && my < py + 44 {
                    for (idx, &plugin_id) in UiPluginId::ALL.iter().enumerate() {
                        let x0 = px + idx * (ui_pill_w + ui_gap);
                        if mx >= x0 && mx < x0 + ui_pill_w {
                            return Some(SettingsAction::SetUiPlugin(plugin_id));
                        }
                    }
                }
                // Auto-Detect button + 4 Themes
                let th_y = py + 68;
                let th_gap = 6usize;
                let th_w = (pw.saturating_sub(th_gap * 4) / 5).clamp(48, 82);
                if my >= th_y && my < th_y + 22 {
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
                // 4x2 Photo Wallpaper Gallery
                let card_gap = 6usize;
                let card_w = (pw.saturating_sub(card_gap * 3) / 4).clamp(52, 108);
                let card_h = 28usize;
                let wp_y = py + 114;
                for (idx, &preset) in wallpaper::PRESETS.iter().enumerate() {
                    let col = idx % 4;
                    let row = idx / 4;
                    let x0 = px + col * (card_w + card_gap);
                    let y0 = wp_y + row * (card_h + 6);
                    if mx >= x0 && mx < x0 + card_w && my >= y0 && my < y0 + card_h {
                        return Some(SettingsAction::SetWallpaper(preset));
                    }
                }
                // Fit & Brightness controls
                let fit_y = wp_y + 2 * (card_h + 6) + 4;
                if my >= fit_y && my < fit_y + 24 {
                    if mx >= px && mx < px + 96 {
                        return Some(SettingsAction::CycleWallpaperFit);
                    }
                    let bar_x = px + 148;
                    let bar_w = pw.saturating_sub(186).max(40);
                    if mx >= bar_x && mx < bar_x + bar_w {
                        self.active_slider = Some(0);
                        let rel = mx.saturating_sub(bar_x).min(bar_w);
                        let pct = (40 + ((rel * 60) / bar_w)).clamp(40, 100) as u8;
                        return Some(SettingsAction::SetBrightness(pct));
                    }
                }
            }
            1 => {
                // Tab 1: General, Language, Touch Keyboard & Apple Continuity
                if my >= py + 24 && my < py + 52 {
                    return Some(SettingsAction::ToggleLocale);
                }
                if my >= py + 60 && my < py + 88 {
                    return Some(SettingsAction::ToggleVkb);
                }
                if my >= py + 96 && my < py + 124 {
                    return Some(SettingsAction::ToggleContinuity);
                }
            }
            2 => {
                // Tab 2: Sound (Intel HDA Volume / Mute / Test Chime) & Display Brightness
                if my >= py + 28 && my < py + 56 {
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
                if my >= py + 64 && my < py + 90 && mx >= px && mx < px + 150 {
                    return Some(SettingsAction::PlayTestChime);
                }
                if my >= py + 112 && my < py + 140 {
                    let bar_x = px + 56;
                    let bar_w = pw.saturating_sub(104).max(40);
                    if mx >= bar_x && mx < bar_x + bar_w {
                        self.active_slider = Some(2);
                        let rel = mx.saturating_sub(bar_x).min(bar_w);
                        let pct = (40 + ((rel * 60) / bar_w)).clamp(40, 100) as u8;
                        return Some(SettingsAction::SetBrightness(pct));
                    }
                }
            }
            3 => {
                // Tab 3: Bare-Metal PC Hardware Readiness, HTTP :8080 & Network/MicroVM Prefs
                if my >= py + 122 && my < py + 150 && mx >= px && mx < px + pw {
                    return Some(SettingsAction::ToggleHttpd);
                }
                let net_card_y = py + 168;
                let pill_y = net_card_y + 30;
                let pill_gap = 6usize;
                let pill_w = pw.saturating_sub(16 + pill_gap) / 2;
                if pill_w >= 48 && my >= pill_y && my < pill_y + 26 {
                    let p1_x = px + 8;
                    let p2_x = p1_x + pill_w + pill_gap;
                    if mx >= p1_x && mx < p1_x + pill_w {
                        return Some(SettingsAction::ToggleAutoDhcp);
                    }
                    if mx >= p2_x && mx < p2_x + pill_w {
                        return Some(SettingsAction::CycleMicroVmRam);
                    }
                }
            }
            _ => {
                // Tab 4: Software Update (A/B OTA Preflight + Slot Controls) & Crash Recovery
                let ota_card_y = py + 20;
                let ota_btn_y = ota_card_y + 82;
                let ota_btn_gap = 8usize;
                let ota_btn_w = ((pw.saturating_sub(20 + ota_btn_gap)) / 2).clamp(80, 146);
                if my >= ota_btn_y && my < ota_btn_y + 24 {
                    let b1_x = px + 10;
                    let b2_x = b1_x + ota_btn_w + ota_btn_gap;
                    if mx >= b1_x && mx < b1_x + ota_btn_w {
                        return Some(SettingsAction::OtaConfirmSlot);
                    }
                    if mx >= b2_x && mx < b2_x + ota_btn_w {
                        return Some(SettingsAction::OtaRollback);
                    }
                }
                let crash_card_y = py + 160;
                let clear_btn_x = px + 10;
                let clear_btn_y = crash_card_y + 58;
                let clear_btn_w = 156usize.min(pw.saturating_sub(20));
                if crate::arch::crash::status().has_dump
                    && mx >= clear_btn_x
                    && mx < clear_btn_x + clear_btn_w
                    && my >= clear_btn_y
                    && my < clear_btn_y + 22
                {
                    if crate::arch::crash::clear_dump() {
                        self.health_notice = Some(String::from("Crash dump cleared (/disk/crash/last.dmp)"));
                    } else {
                        self.health_notice = Some(String::from("No crash dump remained to clear"));
                    }
                    return Some(SettingsAction::Redraw);
                }
            }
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

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);

        let nav_labels = [
            i18n::tr("Display", "外观形态"),
            i18n::tr("Continuity", "多端接力"),
            i18n::tr("Sound", "声音显示"),
            i18n::tr("Hardware", "硬件装机"),
            i18n::tr("Update", "系统更新"),
        ];

        if use_sidebar {
            fb.fill_rect(ox, oy, 132, ch, side_bg);
            fb.fill_rect(ox + 132, oy, 1, ch, pal.win_border);
            for (i, &lbl) in nav_labels.iter().enumerate() {
                let ry = oy + 14 + i * 34;
                let sel = self.tab as usize == i;
                let hov = !sel && self.is_hovered(ox + 8, ry, 116, 28);
                if sel {
                    fb.fill_rounded_rect(ox + 8, ry, 116, 28, 7, pal.accent);
                } else if hov {
                    fb.fill_rounded_rect_alpha(
                        ox + 8,
                        ry,
                        116,
                        28,
                        7,
                        if is_light { Color::rgb(0, 0, 0) } else { color::WHITE },
                        if is_light { 18 } else { 22 },
                    );
                }
                ttf::draw_str(
                    fb,
                    ox + 18,
                    ry + 7,
                    lbl,
                    12,
                    if sel { color::WHITE } else { pal.text_primary },
                    98,
                );
            }
            // Bottom compact version footer on sidebar
            fb.draw_str_clipped(
                ox + 14,
                oy + ch.saturating_sub(22),
                110,
                "WMOS v68.0.0",
                pal.text_muted,
                None,
            );
        } else {
            let tw = (cw.saturating_sub(16) / 5).max(1);
            let compact_labels = [
                i18n::tr("Disp", "外观"),
                i18n::tr("Gen", "通用"),
                i18n::tr("Sound", "声音"),
                i18n::tr("HW", "硬件"),
                i18n::tr("OTA", "更新"),
            ];
            for (i, &lbl) in compact_labels.iter().enumerate() {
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
                fb.draw_str_centered(
                    tx + 2,
                    oy + 12,
                    tw.saturating_sub(4),
                    lbl,
                    if sel { color::WHITE } else { pal.text_primary },
                    None,
                );
            }
            fb.draw_hline(ox, oy + 32, cw, pal.win_border);
        }

        match self.tab {
            0 => {
                // Tab 0: Appearance & Apple Form-Factor
                fb.draw_str_clipped(
                    px,
                    py + 4,
                    pw,
                    i18n::tr("Apple Device Form-Factor (F2):", "苹果三端形态与外壳 (F2):"),
                    pal.text_primary,
                    None,
                );
                let ui_gap = 5usize;
                let ui_pill_w = (pw.saturating_sub(ui_gap * 5) / UiPluginId::ALL.len()).clamp(42, 68);
                let ui_labels = ["macOS", "iPadOS", "iOS 18", "Classic", "TTY", "Kiosk"];
                for (idx, &pid) in UiPluginId::ALL.iter().enumerate() {
                    let x0 = px + idx * (ui_pill_w + ui_gap);
                    if x0 + ui_pill_w > px + pw + 2 {
                        break;
                    }
                    let sel = pid == active_ui;
                    fb.fill_rounded_rect(x0, py + 22, ui_pill_w, 22, 6, if sel { pal.accent } else { card_bg });
                    fb.draw_rounded_rect_outline(x0, py + 22, ui_pill_w, 22, 6, pal.win_border);
                    fb.draw_str_centered(x0, py + 29, ui_pill_w, ui_labels[idx], if sel { color::WHITE } else { pal.text_primary }, None);
                }

                fb.draw_str_clipped(
                    px,
                    py + 52,
                    pw,
                    i18n::tr("Appearance Theme (F3) & Auto-Detect:", "外观主题 (F3) 与分辨率自动适配:"),
                    pal.text_primary,
                    None,
                );
                let th_y = py + 68;
                let th_gap = 6usize;
                let th_w = (pw.saturating_sub(th_gap * 4) / 5).clamp(48, 82);
                let themes = [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber];
                for (idx, &th) in themes.iter().enumerate() {
                    let x0 = px + idx * (th_w + th_gap);
                    let sel = th == active_theme;
                    fb.fill_rounded_rect(x0, th_y, th_w, 22, 6, if sel { pal.accent } else { card_bg });
                    fb.draw_rounded_rect_outline(x0, th_y, th_w, 22, 6, pal.win_border);
                    fb.draw_str_centered(x0, th_y + 7, th_w, th.name(), if sel { color::WHITE } else { pal.text_primary }, None);
                }
                let auto_x = px + 4 * (th_w + th_gap);
                let auto_w = (px + pw).saturating_sub(auto_x);
                if auto_w >= 36 {
                    fb.fill_rounded_rect(auto_x, th_y, auto_w, 22, 6, Color::rgb(26, 152, 96));
                    fb.draw_str_centered(auto_x, th_y + 7, auto_w, i18n::tr("Auto", "自动"), color::WHITE, None);
                }

                fb.draw_str_clipped(
                    px,
                    py + 98,
                    pw,
                    i18n::tr("4K Wallpaper Gallery:", "4K 相片壁纸图库:"),
                    pal.text_primary,
                    None,
                );
                let wp_info = wallpaper::info();
                let card_gap = 6usize;
                let card_w = (pw.saturating_sub(card_gap * 3) / 4).clamp(52, 108);
                let card_h = 28usize;
                let wp_y = py + 114;
                let wp_labels = ["Sequoia", "Yosemite", "Aurora", "Ocean", "Alpine", "Cosmic", "4K UHD", "Gradient"];
                for (idx, &preset) in wallpaper::PRESETS.iter().enumerate() {
                    let col = idx % 4;
                    let row = idx / 4;
                    let x0 = px + col * (card_w + card_gap);
                    let y0 = wp_y + row * (card_h + 6);
                    let sel = if preset == "gradient" {
                        !wp_info.is_image
                    } else {
                        wp_info.source.ends_with(&format!("{}.bmp", preset))
                            || wp_info.source.ends_with(&format!("{}.png", preset))
                            || wp_info.source.ends_with(&format!("{}.jpg", preset))
                            || (preset == "4k" && wp_info.source.ends_with("sequoia_4k.jpg"))
                            || (preset == "silk" && wp_info.source.ends_with("ios18_silk.jpg"))
                            || (preset == "sonoma" && (wp_info.source.ends_with("sonoma_horizon.jpg") || wp_info.source.ends_with("alpine_sunset.jpg")))
                            || (preset == "aurora" && wp_info.source.ends_with("aurora_hd.jpg"))
                            || (preset == "ocean" && wp_info.source.ends_with("ocean_pacific.jpg"))
                            || (preset == "cupertino" && wp_info.source.ends_with("cupertino_alpine.jpg"))
                    };
                    wallpaper::render_preset_swatch(fb, preset, x0 + 1, y0 + 1, card_w - 2, card_h - 2);
                    fb.fill_rect_alpha(x0 + 2, y0 + card_h - 13, card_w - 4, 11, Color::rgb(10, 14, 22), 165);
                    fb.draw_str_centered(x0, y0 + card_h - 12, card_w, wp_labels[idx], color::WHITE, None);
                    if sel {
                        fb.draw_rounded_rect_outline(x0, y0, card_w, card_h, 6, pal.accent);
                    } else {
                        fb.draw_rounded_rect_outline(x0, y0, card_w, card_h, 6, pal.win_border);
                    }
                }

                let fit_y = wp_y + 2 * (card_h + 6) + 4;
                let fit_lbl = format!("{}: {}", i18n::tr("Fit", "适配"), wp_info.fit.label());
                let fit_hov = self.is_hovered(px, fit_y, 96, 24);
                fb.fill_rounded_rect(px, fit_y, 96, 24, 6, if fit_hov { card_bg.lighten(14) } else { card_bg });
                fb.draw_rounded_rect_outline(px, fit_y, 96, 24, 6, if fit_hov { pal.accent } else { pal.win_border });
                fb.draw_str_centered(px, fit_y + 8, 96, &fit_lbl, pal.text_primary, None);

                fb.draw_str_clipped(px + 104, fit_y + 8, 42, i18n::tr("Lum", "亮度"), pal.text_muted, None);
                let bar_x = px + 148;
                let bar_w = pw.saturating_sub(186).max(40);
                let lum_norm = (((brightness_pct.clamp(40, 100) - 40) as usize * 100) / 60).min(100) as u8;
                let lum_hov = self.active_slider == Some(0) || self.is_hovered(bar_x, fit_y, bar_w, 24);
                fb.draw_apple_slider(
                    bar_x,
                    fit_y + 5,
                    bar_w,
                    lum_norm,
                    Color::rgb(250, 198, 24),
                    lum_hov,
                    !is_light,
                );
                let bp = format!("{}%", brightness_pct);
                fb.draw_str_clipped(bar_x + bar_w + 6, fit_y + 8, 34, &bp, pal.text_primary, None);

                if ch >= 256 {
                    let info_y = fit_y + 34;
                    let res_s = format!(
                        "Display: {}x{} ({}) | UI: {} ({})",
                        fb.width(),
                        fb.height(),
                        fb.resolution_tier(),
                        active_ui.name(),
                        active_ui.form_factor_name()
                    );
                    fb.draw_str_clipped(px, info_y, pw, &res_s, pal.accent_bright, None);
                }
            }
            1 => {
                // Tab 1: General, Language, Touch Keyboard & Apple Continuity
                fb.draw_str_clipped(
                    px,
                    py + 4,
                    pw,
                    i18n::tr("General, Touch & Apple Continuity:", "通用、触控输入与苹果多端接力:"),
                    pal.text_primary,
                    None,
                );
                // Row 0: Language selector pill
                let r0_y = py + 24;
                let r0_hov = self.is_hovered(px, r0_y, pw, 28);
                fb.fill_rounded_rect(px, r0_y, pw, 28, 8, if r0_hov { card_bg.lighten(10) } else { card_bg });
                fb.draw_rounded_rect_outline(px, r0_y, pw, 28, 8, if r0_hov { pal.accent } else { pal.win_border });
                ttf::draw_str(fb, px + 10, r0_y + 7, i18n::tr("System Language", "系统显示语言"), 12, pal.text_primary, pw.saturating_sub(118));
                let pill_w = 96usize.min(pw / 3);
                let pill_x = px + pw.saturating_sub(pill_w + 8);
                fb.fill_rounded_rect(pill_x, r0_y + 5, pill_w, 18, 9, pal.accent);
                fb.draw_str_centered(
                    pill_x,
                    r0_y + 9,
                    pill_w,
                    i18n::tr("English", "简体中文"),
                    color::WHITE,
                    None,
                );

                // Row 1 & Row 2: Tactile Apple capsule toggles
                let toggle_rows = [
                    (
                        py + 60,
                        i18n::tr("Touch Virtual Keyboard", "触控虚拟软键盘 (手机/平板)"),
                        vkb_open,
                    ),
                    (
                        py + 96,
                        i18n::tr("Apple Continuity Handoff", "苹果多端无缝接力 (Handoff)"),
                        continuity_on,
                    ),
                ];
                for &(ry, title, on) in &toggle_rows {
                    let hov = self.is_hovered(px, ry, pw, 28);
                    fb.fill_rounded_rect(px, ry, pw, 28, 8, if hov { card_bg.lighten(10) } else { card_bg });
                    fb.draw_rounded_rect_outline(px, ry, pw, 28, 8, if hov { pal.accent } else { pal.win_border });
                    ttf::draw_str(fb, px + 10, ry + 7, title, 12, pal.text_primary, pw.saturating_sub(58));
                    let tx = px + pw.saturating_sub(44);
                    fb.draw_apple_toggle(tx, ry + 4, on, hov, !is_light);
                }

                let lic = license::info();
                let about_y = py + 142;
                fb.fill_rounded_rect(px, about_y, pw, 64, 8, card_bg);
                fb.draw_rounded_rect_outline(px, about_y, pw, 64, 8, pal.win_border);
                let l1 = format!(
                    "WMOS v68.0.0 Unified OS | {}x{} ({})",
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
            2 => {
                // Tab 2: Sound (Intel HDA) & Display Brightness
                let (vol_pct, muted, plays) = crate::drivers::audio::mixer_state();
                let aud_name = crate::drivers::audio::info()
                    .map(|a| a.backend.name())
                    .unwrap_or("none");
                fb.draw_str_clipped(
                    px,
                    py + 4,
                    pw,
                    i18n::tr("Audio Output (Intel HDA / AC97):", "音频输出与混音 (Intel HDA / AC97):"),
                    pal.text_primary,
                    None,
                );
                fb.fill_rounded_rect(px, py + 28, pw, 28, 8, card_bg);
                fb.draw_rounded_rect_outline(px, py + 28, pw, 28, 8, pal.win_border);
                fb.draw_str_clipped(
                    px + 10,
                    py + 38,
                    44,
                    if muted { "MUTE" } else { i18n::tr("Vol", "音量") },
                    if muted { color::DOT_RED } else { pal.text_primary },
                    None,
                );
                let bar_x = px + 56;
                let bar_w = pw.saturating_sub(104).max(40);
                let vol_hov = self.active_slider == Some(1) || self.is_hovered(bar_x, py + 28, bar_w, 28);
                fb.draw_apple_slider(
                    bar_x,
                    py + 35,
                    bar_w,
                    if muted { 0 } else { vol_pct },
                    pal.accent_bright,
                    vol_hov,
                    !is_light,
                );
                let vl = format!("{}%", vol_pct);
                fb.draw_str_clipped(bar_x + bar_w + 8, py + 38, 36, &vl, pal.text_primary, None);

                let chime_hov = self.is_hovered(px, py + 64, 150, 26);
                fb.fill_rounded_rect(px, py + 64, 150, 26, 7, if chime_hov { pal.accent.lighten(20) } else { pal.accent });
                fb.draw_str_centered(
                    px,
                    py + 73,
                    150,
                    i18n::tr("Play Test Chime", "播放测试提示音"),
                    color::WHITE,
                    None,
                );
                let ainfo = format!("Driver: {} | Plays: {}", aud_name, plays);
                fb.draw_str_clipped(px + 160, py + 73, pw.saturating_sub(164), &ainfo, pal.text_muted, None);

                fb.draw_str_clipped(
                    px,
                    py + 96,
                    pw,
                    i18n::tr("Display Brightness (Real Dimmer):", "屏幕亮度调节 (全局实时生效):"),
                    pal.text_primary,
                    None,
                );
                fb.fill_rounded_rect(px, py + 112, pw, 28, 8, card_bg);
                fb.draw_rounded_rect_outline(px, py + 112, pw, 28, 8, pal.win_border);
                fb.draw_str_clipped(px + 10, py + 122, 44, i18n::tr("Lum", "亮度"), pal.text_primary, None);
                let lum_norm = (((brightness_pct.clamp(40, 100) - 40) as usize * 100) / 60).min(100) as u8;
                let lum_hov = self.active_slider == Some(2) || self.is_hovered(bar_x, py + 112, bar_w, 28);
                fb.draw_apple_slider(
                    bar_x,
                    py + 119,
                    bar_w,
                    lum_norm,
                    Color::rgb(250, 198, 24),
                    lum_hov,
                    !is_light,
                );
                let bl = format!("{}%", brightness_pct);
                fb.draw_str_clipped(bar_x + bar_w + 8, py + 122, 36, &bl, pal.text_primary, None);
            }
            3 => {
                // Tab 3: Bare-Metal PC Hardware Readiness, Services & Network/MicroVM Prefs
                let smp_s = crate::arch::smp::summary();
                let (hid_k, hid_m, _, _) = crate::drivers::xhci::hid_stats();
                let nic_name = crate::drivers::nic::active_kind().name();
                let disks = crate::drivers::block::list_disks();
                fb.draw_str_clipped(
                    px,
                    py + 4,
                    pw,
                    i18n::tr("PC Bare-Metal Hardware & Disk Installer:", "物理 PC 实机硬件与磁盘安装状态:"),
                    pal.text_primary,
                    None,
                );
                fb.fill_rounded_rect(px, py + 22, pw, 94, 8, card_bg);
                fb.draw_rounded_rect_outline(px, py + 22, pw, 94, 8, pal.win_border);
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
                fb.draw_str_clipped(px + 10, py + 30, pw.saturating_sub(20), &h1, color::TERM_GREEN, None);
                fb.draw_str_clipped(px + 10, py + 48, pw.saturating_sub(20), &h2, pal.accent_bright, None);
                fb.draw_str_clipped(px + 10, py + 66, pw.saturating_sub(20), &h3, pal.text_primary, None);
                fb.draw_str_clipped(px + 10, py + 84, pw.saturating_sub(20), h4, color::TERM_AMBER, None);

                let httpd_on = httpd::is_enabled();
                let httpd_hov = self.is_hovered(px, py + 122, pw, 28);
                fb.fill_rounded_rect(px, py + 122, pw, 28, 8, if httpd_hov { card_bg.lighten(10) } else { card_bg });
                fb.draw_rounded_rect_outline(px, py + 122, pw, 28, 8, if httpd_hov { pal.accent } else { pal.win_border });
                ttf::draw_str(
                    fb,
                    px + 10,
                    py + 129,
                    i18n::tr("HTTP :8080 Sandbox API", "HTTP :8080 本地沙箱服务"),
                    12,
                    pal.text_primary,
                    pw.saturating_sub(58),
                );
                fb.draw_apple_toggle(px + pw.saturating_sub(44), py + 126, httpd_on, httpd_hov, !is_light);

                // Network & MicroVM System Preferences Card
                let p = crate::prefs::get();
                let dns_str = if p.dns_ip == [0, 0, 0, 0] {
                    String::from("Auto (DHCP)")
                } else {
                    format!(
                        "{}.{}.{}.{}:{}",
                        p.dns_ip[0], p.dns_ip[1], p.dns_ip[2], p.dns_ip[3], p.dns_port
                    )
                };
                fb.draw_str_clipped(
                    px,
                    py + 154,
                    pw,
                    i18n::tr("Network & MicroVM Prefs:", "网络与 MicroVM 系统配置:"),
                    pal.text_primary,
                    None,
                );
                let net_card_y = py + 168;
                let net_card_h = 84usize;
                fb.fill_rounded_rect(px, net_card_y, pw, net_card_h, 8, card_bg);
                fb.draw_rounded_rect_outline(px, net_card_y, pw, net_card_h, 8, pal.win_border);
                let host_dns_line = format!("Host: {} | DNS: {}", p.hostname, dns_str);
                fb.draw_str_clipped(
                    px + 10,
                    net_card_y + 10,
                    pw.saturating_sub(20),
                    &host_dns_line,
                    pal.accent_bright,
                    None,
                );

                let pill_y = net_card_y + 30;
                let pill_gap = 6usize;
                let pill_w = pw.saturating_sub(16 + pill_gap) / 2;
                if pill_w >= 48 {
                    let p1_x = px + 8;
                    let p2_x = p1_x + pill_w + pill_gap;
                    let dhcp_hov = self.is_hovered(p1_x, pill_y, pill_w, 26);
                    fb.fill_rounded_rect(p1_x, pill_y, pill_w, 26, 7, if dhcp_hov { pal.surface_alt.lighten(12) } else { pal.surface_alt });
                    fb.draw_rounded_rect_outline(p1_x, pill_y, pill_w, 26, 7, if dhcp_hov { pal.accent } else { pal.win_border });
                    ttf::draw_str(
                        fb,
                        p1_x + 8,
                        pill_y + 7,
                        i18n::tr("Auto-DHCP", "自动 DHCP"),
                        11,
                        pal.text_primary,
                        pill_w.saturating_sub(48),
                    );
                    if pill_w >= 86 {
                        fb.draw_apple_toggle(p1_x + pill_w.saturating_sub(40), pill_y + 3, p.auto_dhcp, dhcp_hov, !is_light);
                    }
                    let vm_lbl = if pill_w >= 146 {
                        format!("MicroVM RAM: {}M", p.microvm_ram_mib)
                    } else {
                        format!("VM RAM: {}M", p.microvm_ram_mib)
                    };
                    let vm_hov = self.is_hovered(p2_x, pill_y, pill_w, 26);
                    draw_button(
                        fb,
                        p2_x,
                        pill_y + 1,
                        pill_w,
                        24,
                        &vm_lbl,
                        if vm_hov { pal.accent.lighten(20) } else { pal.accent },
                    );
                }

                fb.draw_str_clipped(
                    px + 10,
                    net_card_y + 62,
                    pw.saturating_sub(20),
                    i18n::tr(
                        "Saved to /disk/wmos-prefs.cfg | Click pills to toggle/cycle",
                        "已关联 /disk/wmos-prefs.cfg | 点击按钮即时保存",
                    ),
                    pal.text_muted,
                    None,
                );
            }
            _ => {
                // Tab 4: Software Update (A/B OTA Preflight + Slot Controls) & Crash Recovery
                let ab = crate::ota::ab::status();
                let (ota_pk, custom_key) = crate::ota::active_pubkey();
                let pk_hex = crate::crypto::ed25519::hex_encode(&ota_pk);
                let disk_rw = fs::is_disk_mounted() && !fs::is_disk_readonly();
                let nic_name = crate::drivers::nic::active_kind().name();
                let nic_ready = nic_name != "none";
                let preflight_ready = disk_rw && nic_ready;

                fb.draw_str_clipped(
                    px,
                    py + 4,
                    pw,
                    i18n::tr("Software Update & A/B OTA Preflight:", "系统软件更新与 A/B OTA 预检:"),
                    pal.text_primary,
                    None,
                );
                let ota_card_y = py + 20;
                let ota_card_h = 116usize;
                fb.fill_rounded_rect(px, ota_card_y, pw, ota_card_h, 8, card_bg);
                fb.draw_rounded_rect_outline(px, ota_card_y, pw, ota_card_h, 8, pal.win_border);

                let slot_line = format!(
                    "Active Slot: {} ({}) | Pending: {} | Tries: {}",
                    ab.active.as_str(),
                    if ab.confirmed { "Confirmed" } else { "Unconfirmed" },
                    ab.pending.map_or("None", |s| s.as_str()),
                    ab.boot_tries
                );
                let ver_line = format!(
                    "Slot A: v{} | Slot B: v{}",
                    ab.slot_a_ver, ab.slot_b_ver
                );
                let preflight_line = if preflight_ready {
                    format!(
                        "Preflight: READY (Disk RW + NIC={} + Ed25519)",
                        nic_name
                    )
                } else {
                    format!(
                        "Preflight: HOLD (Disk={} NIC={})",
                        if disk_rw { "RW" } else { "RO/None" },
                        nic_name
                    )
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

                let text_w = pw.saturating_sub(20);
                fb.draw_str_clipped(
                    px + 10,
                    ota_card_y + 8,
                    text_w,
                    &slot_line,
                    if ab.confirmed { color::TERM_GREEN } else { color::TERM_AMBER },
                    None,
                );
                fb.draw_str_clipped(px + 10, ota_card_y + 25, text_w, &ver_line, pal.text_primary, None);
                fb.draw_str_clipped(
                    px + 10,
                    ota_card_y + 42,
                    text_w,
                    &preflight_line,
                    if preflight_ready { pal.accent_bright } else { color::TERM_AMBER },
                    None,
                );
                fb.draw_str_clipped(px + 10, ota_card_y + 59, text_w, &key_line, pal.text_muted, None);

                let ota_btn_y = ota_card_y + 82;
                let ota_btn_gap = 8usize;
                let ota_btn_w = ((pw.saturating_sub(20 + ota_btn_gap)) / 2).clamp(80, 146);
                let b1_x = px + 10;
                let b2_x = b1_x + ota_btn_w + ota_btn_gap;
                draw_button(
                    fb,
                    b1_x,
                    ota_btn_y,
                    ota_btn_w,
                    24,
                    i18n::tr("Confirm Slot", "确认当前槽"),
                    color::DOT_GREEN,
                );
                draw_button(
                    fb,
                    b2_x,
                    ota_btn_y,
                    ota_btn_w,
                    24,
                    i18n::tr("Rollback", "回滚槽位"),
                    color::TERM_AMBER,
                );

                // Crash Recovery & System Health section
                fb.draw_str_clipped(
                    px,
                    py + 144,
                    pw,
                    i18n::tr("Crash Recovery & System Health:", "崩溃恢复与黑匣子健康状态:"),
                    pal.text_primary,
                    None,
                );
                let crash_card_y = py + 160;
                let crash_card_h = 92usize;
                fb.fill_rounded_rect(px, crash_card_y, pw, crash_card_h, 8, card_bg);
                fb.draw_rounded_rect_outline(px, crash_card_y, pw, crash_card_h, 8, pal.win_border);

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
                    draw_button(
                        fb,
                        px + 10,
                        crash_card_y + 58,
                        btn_w,
                        22,
                        i18n::tr("Clear Crash Dump", "清除崩溃转储"),
                        color::DOT_RED,
                    );
                } else {
                    let hdr = i18n::tr(
                        "System Healthy - Clean Boot (No Crash Dump)",
                        "系统健康 - 正常启动 (无崩溃转储)",
                    );
                    let ring_line = format!(
                        "Black-Box Ring: {} B buffered | Path: /disk/crash/last.dmp",
                        cst.ring_bytes
                    );
                    fb.draw_str_clipped(px + 10, crash_card_y + 10, text_w, hdr, color::TERM_GREEN, None);
                    fb.draw_str_clipped(px + 10, crash_card_y + 30, text_w, &ring_line, pal.text_primary, None);
                    let note = self.health_notice.as_deref().unwrap_or_else(|| {
                        i18n::tr(
                            "Shell: `crash summary` / `sysota status`",
                            "终端命令: `crash summary` / `sysota status`",
                        )
                    });
                    fb.draw_str_clipped(px + 10, crash_card_y + 54, text_w, note, pal.text_muted, None);
                }
            }
        }
    }
}
