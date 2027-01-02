//! Pure-integer `#![no_std]` Daily-Driver Productivity Suite (`gfx/productivity.rs`).
//!
//! Provides four self-contained desktop productivity engines with zero floating-point math:
//! 1. PDF 1.4 writer & strict parser (`PdfDocument`, `encode_pdf14`, `parse_pdf14`).
//! 2. Quick Look universal file preview probe (`quick_look_probe`, `QuickLookCard`).
//! 3. Lossless 24-bit BMP capture & inter-frame XOR + RLE screen recorder
//!    (`encode_bmp24`, `decode_bmp24`, `ScreenRecorder`).
//! 4. Offline 16 kHz PCM MFCC/DTW voice command decoder (`VoiceCommandDecoder`,
//!    `extract_mfcc_sequence`, `dtw_distance`).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Exact serial-style marker identifying a passing productivity self-test.
#[allow(dead_code)]
pub const PRODUCTIVITY_SELFTEST_OK: &str =
    "[wmos] productivity selftest ok pdf=1.4 quicklook=11 bmp=ok recorder=rle voice=mfcc_dtw";

// ============================================================================
// 1. PDF 1.4 Document Writer & Strict Parser
// ============================================================================

const PDF_A4_WIDTH_PT: u32 = 595;
const PDF_A4_HEIGHT_PT: u32 = 842;
const PDF_LETTER_WIDTH_PT: u32 = 612;
const PDF_LETTER_HEIGHT_PT: u32 = 792;
const MAX_PDF_XREF_ENTRIES: usize = 65_536;
const MAX_PDF_PAGE_DEPTH: usize = 8;

/// A single text page inside a [`PdfDocument`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfPage {
    pub width_pt: u32,
    pub height_pt: u32,
    pub lines: Vec<String>,
}

/// High-level document description serialized by [`encode_pdf14`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfDocument {
    pub title: String,
    pub author: String,
    pub pages: Vec<PdfPage>,
}

impl PdfDocument {
    #[allow(dead_code)]
    pub fn new(title: &str, author: &str) -> Self {
        Self {
            title: String::from(title),
            author: String::from(author),
            pages: Vec::new(),
        }
    }

    #[allow(dead_code)]
    pub fn add_page(&mut self, width_pt: u32, height_pt: u32, lines: Vec<String>) -> &mut Self {
        self.pages.push(PdfPage {
            width_pt: width_pt.max(72),
            height_pt: height_pt.max(72),
            lines,
        });
        self
    }

    #[allow(dead_code)]
    pub fn add_a4_page(&mut self, lines: Vec<String>) -> &mut Self {
        self.add_page(PDF_A4_WIDTH_PT, PDF_A4_HEIGHT_PT, lines)
    }

    #[allow(dead_code)]
    pub fn add_letter_page(&mut self, lines: Vec<String>) -> &mut Self {
        self.add_page(PDF_LETTER_WIDTH_PT, PDF_LETTER_HEIGHT_PT, lines)
    }
}

/// A parsed cross-reference table entry from a PDF 1.4 document.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfXrefEntry {
    pub obj_num: u32,
    pub offset: usize,
    pub generation: u16,
    pub in_use: bool,
}

/// Structured result returned by [`parse_pdf14`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedPdf {
    pub major_version: u8,
    pub minor_version: u8,
    pub title: Option<String>,
    pub page_count: u32,
    pub xref_entries: Vec<PdfXrefEntry>,
    pub start_xref: usize,
    pub text_lines: Vec<String>,
}

fn pdf_escape_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_ascii() && (c as u8) >= 0x20 && (c as u8) <= 0x7E => out.push(c),
            c if (c as u32) <= 0xFF => {
                out.push_str(&format!("\\{:03o}", c as u32));
            }
            _ => out.push('?'),
        }
    }
    out
}

fn pdf_unescape_bytes(raw: &[u8]) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        if b == b'\\' {
            i += 1;
            if i >= raw.len() {
                break;
            }
            match raw[i] {
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'b' => out.push('\x08'),
                b'f' => out.push('\x0C'),
                b'(' => out.push('('),
                b')' => out.push(')'),
                b'\\' => out.push('\\'),
                b'\r' => {
                    if i + 1 < raw.len() && raw[i + 1] == b'\n' {
                        i += 1;
                    }
                }
                b'\n' => {}
                d @ b'0'..=b'7' => {
                    let mut val = (d - b'0') as u32;
                    let mut digits = 1usize;
                    while digits < 3 && i + 1 < raw.len() {
                        let nd = raw[i + 1];
                        if matches!(nd, b'0'..=b'7') {
                            val = (val << 3) | (nd - b'0') as u32;
                            i += 1;
                            digits += 1;
                        } else {
                            break;
                        }
                    }
                    let byte = (val & 0xFF) as u8;
                    if byte.is_ascii() {
                        out.push(byte as char);
                    } else {
                        out.push(char::from(byte));
                    }
                }
                other => {
                    if other.is_ascii() {
                        out.push(other as char);
                    }
                }
            }
        } else if b.is_ascii() {
            out.push(b as char);
        } else {
            out.push(char::from(b));
        }
        i += 1;
    }
    out
}

fn build_page_content_stream(page: &PdfPage) -> Vec<u8> {
    let margin_x = 54u32.min(page.width_pt / 6);
    let start_y = page.height_pt.saturating_sub(54).max(12);
    let mut s = format!("BT\n/F1 12 Tf\n{} {} Td\n16 TL\n", margin_x, start_y);
    for (idx, line) in page.lines.iter().enumerate() {
        if idx > 0 {
            s.push_str("T*\n");
        }
        s.push('(');
        s.push_str(&pdf_escape_string(line));
        s.push_str(") Tj\n");
    }
    s.push_str("ET");
    s.into_bytes()
}

/// Encodes a [`PdfDocument`] into a spec-compliant `%PDF-1.4` byte buffer with exact
/// 20-byte `xref` offsets, `trailer`, `startxref`, and `%%EOF`.
#[allow(dead_code)]
pub fn encode_pdf14(doc: &PdfDocument) -> Vec<u8> {
    let fallback_pages = [PdfPage {
        width_pt: PDF_A4_WIDTH_PT,
        height_pt: PDF_A4_HEIGHT_PT,
        lines: Vec::new(),
    }];
    let pages: &[PdfPage] = if doc.pages.is_empty() {
        &fallback_pages
    } else {
        &doc.pages
    };

    let has_info = !doc.title.is_empty() || !doc.author.is_empty();
    let page_count = pages.len();
    let first_page_obj = 4usize;
    let info_obj_id = first_page_obj + page_count * 2;
    let total_objects = if has_info {
        info_obj_id + 1
    } else {
        info_obj_id
    };

    let mut offsets = vec![0usize; total_objects];
    let mut out = Vec::with_capacity(512 + page_count * 256);
    // Binary comment marker signals binary-safe transport per PDF 1.4 section 3.4.1.
    out.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    // Object 1: Catalog
    offsets[1] = out.len();
    out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    // Object 2: Pages tree root
    offsets[2] = out.len();
    let mut kids = String::new();
    for i in 0..page_count {
        if i > 0 {
            kids.push(' ');
        }
        kids.push_str(&format!("{} 0 R", first_page_obj + i * 2));
    }
    out.extend_from_slice(
        format!(
            "2 0 obj\n<< /Type /Pages /Kids [ {} ] /Count {} >>\nendobj\n",
            kids, page_count
        )
        .as_bytes(),
    );

    // Object 3: Standard Type1 Helvetica font
    offsets[3] = out.len();
    out.extend_from_slice(
        b"3 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
    );

    // Objects 4..: Page + Content Stream pairs
    for (i, page) in pages.iter().enumerate() {
        let page_id = first_page_obj + i * 2;
        let stream_id = page_id + 1;
        let stream = build_page_content_stream(page);

        offsets[page_id] = out.len();
        out.extend_from_slice(
            format!(
                "{} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [ 0 0 {} {} ] /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>\nendobj\n",
                page_id, page.width_pt, page.height_pt, stream_id
            )
            .as_bytes(),
        );

        offsets[stream_id] = out.len();
        out.extend_from_slice(
            format!(
                "{} 0 obj\n<< /Length {} >>\nstream\n",
                stream_id,
                stream.len()
            )
            .as_bytes(),
        );
        out.extend_from_slice(&stream);
        out.extend_from_slice(b"\nendstream\nendobj\n");
    }

    // Optional Info dictionary
    if has_info {
        offsets[info_obj_id] = out.len();
        let mut dict = String::from("<<");
        if !doc.title.is_empty() {
            dict.push_str(&format!(" /Title ({})", pdf_escape_string(&doc.title)));
        }
        if !doc.author.is_empty() {
            dict.push_str(&format!(" /Author ({})", pdf_escape_string(&doc.author)));
        }
        dict.push_str(" >>");
        out.extend_from_slice(format!("{} 0 obj\n{}\nendobj\n", info_obj_id, dict).as_bytes());
    }

    // Exact 20-byte xref table entries: 10-digit offset + ' ' + 5-digit gen + ' ' + [n|f] + " \n"
    let xref_offset = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", total_objects).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for &off in &offsets[1..total_objects] {
        out.extend_from_slice(format!("{:010} 00000 n \n", off).as_bytes());
    }

    let info_ref = if has_info {
        format!(" /Info {} 0 R", info_obj_id)
    } else {
        String::new()
    };
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R{} >>\nstartxref\n{}\n%%EOF\n",
            total_objects, info_ref, xref_offset
        )
        .as_bytes(),
    );
    out
}

fn is_pdf_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n' | 0x0C | 0x00)
}

fn is_pdf_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn rfind_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|w| w == needle)
}

fn skip_pdf_ws(data: &[u8], mut pos: usize) -> usize {
    while pos < data.len() {
        if is_pdf_ws(data[pos]) {
            pos += 1;
        } else if data[pos] == b'%' {
            while pos < data.len() && data[pos] != b'\n' && data[pos] != b'\r' {
                pos += 1;
            }
        } else {
            break;
        }
    }
    pos
}

fn parse_pdf_uint(data: &[u8], pos: usize) -> Option<(u64, usize)> {
    let mut i = skip_pdf_ws(data, pos);
    let start = i;
    let mut val = 0u64;
    while i < data.len() && data[i].is_ascii_digit() {
        val = val.checked_mul(10)?.checked_add((data[i] - b'0') as u64)?;
        i += 1;
    }
    if i == start {
        None
    } else {
        Some((val, i))
    }
}

fn find_pdf_key_pos(dict: &[u8], key: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    while i < dict.len() {
        let b = dict[i];
        if b == b'\\' && paren_depth > 0 {
            i = i.saturating_add(2);
            continue;
        }
        if b == b'(' {
            paren_depth += 1;
            i += 1;
            continue;
        }
        if b == b')' && paren_depth > 0 {
            paren_depth -= 1;
            i += 1;
            continue;
        }
        if paren_depth == 0 && b == b'/' && dict[i + 1..].starts_with(key) {
            let after = i + 1 + key.len();
            if after >= dict.len() || is_pdf_ws(dict[after]) || is_pdf_delim(dict[after]) {
                return Some(after);
            }
        }
        i += 1;
    }
    None
}

fn parse_pdf_ref(dict: &[u8], key: &[u8]) -> Option<(u32, u16)> {
    let pos = find_pdf_key_pos(dict, key)?;
    let (obj, p1) = parse_pdf_uint(dict, pos)?;
    let (gen, p2) = parse_pdf_uint(dict, p1)?;
    let p3 = skip_pdf_ws(dict, p2);
    if p3 < dict.len() && dict[p3] == b'R' {
        let next = p3 + 1;
        if next >= dict.len() || is_pdf_ws(dict[next]) || is_pdf_delim(dict[next]) {
            return Some((u32::try_from(obj).ok()?, u16::try_from(gen).ok()?));
        }
    }
    None
}

fn parse_pdf_ref_array(dict: &[u8], key: &[u8]) -> Option<Vec<(u32, u16)>> {
    let pos = skip_pdf_ws(dict, find_pdf_key_pos(dict, key)?);
    if pos >= dict.len() || dict[pos] != b'[' {
        return None;
    }
    let mut i = pos + 1;
    let mut refs = Vec::new();
    loop {
        i = skip_pdf_ws(dict, i);
        if i >= dict.len() {
            return None;
        }
        if dict[i] == b']' {
            return Some(refs);
        }
        let (obj, p1) = parse_pdf_uint(dict, i)?;
        let (gen, p2) = parse_pdf_uint(dict, p1)?;
        let p3 = skip_pdf_ws(dict, p2);
        if p3 >= dict.len() || dict[p3] != b'R' {
            return None;
        }
        refs.push((u32::try_from(obj).ok()?, u16::try_from(gen).ok()?));
        i = p3 + 1;
    }
}

fn parse_pdf_literal_string(data: &[u8], open_paren: usize) -> Option<(String, usize)> {
    if open_paren >= data.len() || data[open_paren] != b'(' {
        return None;
    }
    let mut i = open_paren + 1;
    let mut depth = 1usize;
    let start = i;
    while i < data.len() {
        let b = data[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some((pdf_unescape_bytes(&data[start..i]), i + 1));
            }
        }
        i += 1;
    }
    None
}

fn parse_pdf_name_value(dict: &[u8], key: &[u8]) -> Option<Vec<u8>> {
    let pos = skip_pdf_ws(dict, find_pdf_key_pos(dict, key)?);
    if pos >= dict.len() || dict[pos] != b'/' {
        return None;
    }
    let start = pos + 1;
    let mut end = start;
    while end < dict.len() && !is_pdf_ws(dict[end]) && !is_pdf_delim(dict[end]) {
        end += 1;
    }
    if end == start {
        None
    } else {
        Some(dict[start..end].to_vec())
    }
}

fn parse_pdf_dict_slice(data: &[u8], start: usize) -> Option<(&[u8], usize)> {
    let p = skip_pdf_ws(data, start);
    if !data[p..].starts_with(b"<<") {
        return None;
    }
    let mut i = p + 2;
    let mut dict_depth = 1usize;
    let mut paren_depth = 0usize;
    while i < data.len() {
        let b = data[i];
        if paren_depth > 0 {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'(' {
                paren_depth += 1;
            } else if b == b')' {
                paren_depth -= 1;
            }
            i += 1;
            continue;
        }
        if b == b'(' {
            paren_depth = 1;
            i += 1;
            continue;
        }
        if data[i..].starts_with(b"<<") {
            dict_depth += 1;
            i += 2;
            continue;
        }
        if data[i..].starts_with(b">>") {
            dict_depth -= 1;
            if dict_depth == 0 {
                return Some((&data[p..i + 2], i + 2));
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    None
}

fn parse_xref_table(
    data: &[u8],
    start_xref: usize,
) -> Result<(Vec<PdfXrefEntry>, usize), &'static str> {
    if start_xref >= data.len() {
        return Err("startxref offset out of range");
    }
    let mut pos = skip_pdf_ws(data, start_xref);
    if !data[pos..].starts_with(b"xref") {
        return Err("Missing xref keyword at startxref");
    }
    pos += 4;
    if pos >= data.len() || !is_pdf_ws(data[pos]) {
        return Err("Invalid xref header");
    }

    let mut entries = Vec::new();
    loop {
        pos = skip_pdf_ws(data, pos);
        if data[pos..].starts_with(b"trailer") {
            return Ok((entries, pos));
        }
        let (first_obj, p1) = parse_pdf_uint(data, pos).ok_or("Invalid xref subsection start")?;
        let (count, p2) = parse_pdf_uint(data, p1).ok_or("Invalid xref subsection count")?;
        let count_usize = usize::try_from(count).map_err(|_| "xref count overflow")?;
        if count_usize > MAX_PDF_XREF_ENTRIES
            || entries.len().saturating_add(count_usize) > MAX_PDF_XREF_ENTRIES
        {
            return Err("xref entry limit exceeded");
        }
        pos = p2;
        for idx in 0..count_usize {
            pos = skip_pdf_ws(data, pos);
            let line_end = data[pos..]
                .iter()
                .position(|&b| b == b'\n' || b == b'\r')
                .map(|off| pos + off)
                .ok_or("Truncated xref entry")?;
            let line = &data[pos..line_end];
            if line.len() < 17 {
                return Err("Malformed xref entry length");
            }
            let (off_u64, after_off) =
                parse_pdf_uint(line, 0).ok_or("Malformed xref offset field")?;
            let (gen_u64, after_gen) =
                parse_pdf_uint(line, after_off).ok_or("Malformed xref generation field")?;
            let flag_pos = skip_pdf_ws(line, after_gen);
            if flag_pos >= line.len() {
                return Err("Missing xref entry flag");
            }
            let in_use = match line[flag_pos] {
                b'n' => true,
                b'f' => false,
                _ => return Err("Invalid xref entry flag"),
            };
            let offset = usize::try_from(off_u64).map_err(|_| "xref offset overflow")?;
            let generation = u16::try_from(gen_u64).map_err(|_| "xref generation overflow")?;
            let obj_num = u32::try_from(first_obj.saturating_add(idx as u64))
                .map_err(|_| "xref object number overflow")?;
            if in_use {
                if offset >= start_xref {
                    return Err("In-use xref offset points past xref table");
                }
                let expected = format!("{} {} obj", obj_num, generation);
                let slice = data.get(offset..).ok_or("xref offset out of bounds")?;
                if !slice.starts_with(expected.as_bytes()) {
                    return Err("xref entry does not point to matching object header");
                }
                let after = offset + expected.len();
                if after >= data.len() || (!is_pdf_ws(data[after]) && !is_pdf_delim(data[after])) {
                    return Err("Invalid object header delimiter");
                }
            }
            entries.push(PdfXrefEntry {
                obj_num,
                offset,
                generation,
                in_use,
            });
            pos = line_end;
        }
    }
}

fn find_xref_entry(entries: &[PdfXrefEntry], obj_num: u32, gen: u16) -> Option<&PdfXrefEntry> {
    entries
        .iter()
        .find(|e| e.in_use && e.obj_num == obj_num && e.generation == gen)
}

fn get_pdf_object_body<'a>(
    data: &'a [u8],
    entries: &[PdfXrefEntry],
    obj_num: u32,
    gen: u16,
) -> Result<&'a [u8], &'static str> {
    let entry = find_xref_entry(entries, obj_num, gen).ok_or("Referenced PDF object missing")?;
    let header = format!("{} {} obj", obj_num, gen);
    let tail = data
        .get(entry.offset + header.len()..)
        .ok_or("Truncated PDF object")?;
    // Advance past a stream block before locating `endobj` so content cannot spoof it.
    let body_end = if let Some((dict, after_dict)) = parse_pdf_dict_slice(tail, 0) {
        let kw = skip_pdf_ws(tail, after_dict);
        if tail[kw..].starts_with(b"stream") {
            let mut sstart = kw + 6;
            if tail.get(sstart) == Some(&b'\r') && tail.get(sstart + 1) == Some(&b'\n') {
                sstart += 2;
            } else if tail.get(sstart) == Some(&b'\n') {
                sstart += 1;
            } else {
                return Err("Missing EOL after stream keyword");
            }
            let after_stream = if let Some(len_pos) = find_pdf_key_pos(dict, b"Length") {
                if let Some((declared_len, _)) = parse_pdf_uint(dict, len_pos) {
                    let dlen =
                        usize::try_from(declared_len).map_err(|_| "Stream length overflow")?;
                    let send = sstart
                        .checked_add(dlen)
                        .ok_or("Stream end overflow")?;
                    if send > tail.len() {
                        return Err("Truncated PDF stream payload");
                    }
                    let mut chk = send;
                    if tail.get(chk) == Some(&b'\r') && tail.get(chk + 1) == Some(&b'\n') {
                        chk += 2;
                    } else if tail.get(chk) == Some(&b'\n') || tail.get(chk) == Some(&b'\r') {
                        chk += 1;
                    }
                    if !tail[chk..].starts_with(b"endstream") {
                        return Err("Missing endstream after declared length");
                    }
                    chk + 9
                } else {
                    let es = find_bytes(&tail[sstart..], b"endstream")
                        .ok_or("Missing endstream")?;
                    sstart + es + 9
                }
            } else {
                let es =
                    find_bytes(&tail[sstart..], b"endstream").ok_or("Missing endstream")?;
                sstart + es + 9
            };
            let eo = find_bytes(&tail[after_stream..], b"endobj")
                .ok_or("Missing endobj after stream")?;
            after_stream + eo
        } else {
            let eo = find_bytes(&tail[after_dict..], b"endobj").ok_or("Missing endobj")?;
            after_dict + eo
        }
    } else {
        find_bytes(tail, b"endobj").ok_or("Missing endobj")?
    };
    Ok(&tail[..body_end])
}

fn extract_stream_bytes<'a>(obj_body: &'a [u8]) -> Result<&'a [u8], &'static str> {
    let (dict, after_dict) = parse_pdf_dict_slice(obj_body, 0).ok_or("Missing stream dictionary")?;
    let mut s = skip_pdf_ws(obj_body, after_dict);
    if !obj_body[s..].starts_with(b"stream") {
        return Err("Missing stream keyword");
    }
    s += 6;
    if obj_body.get(s) == Some(&b'\r') && obj_body.get(s + 1) == Some(&b'\n') {
        s += 2;
    } else if obj_body.get(s) == Some(&b'\n') {
        s += 1;
    } else {
        return Err("Missing EOL after stream keyword");
    }
    if let Some(len_pos) = find_pdf_key_pos(dict, b"Length") {
        if let Some((len_u64, _)) = parse_pdf_uint(dict, len_pos) {
            let len = usize::try_from(len_u64).map_err(|_| "Stream length overflow")?;
            let end = s.checked_add(len).ok_or("Stream end overflow")?;
            return obj_body.get(s..end).ok_or("Truncated PDF stream");
        }
    }
    let es = find_bytes(&obj_body[s..], b"endstream").ok_or("Missing endstream")?;
    let mut end = s + es;
    if end > s && obj_body[end - 1] == b'\n' {
        end -= 1;
    }
    if end > s && obj_body[end - 1] == b'\r' {
        end -= 1;
    }
    Ok(&obj_body[s..end])
}

fn extract_text_from_stream(stream: &[u8], out_lines: &mut Vec<String>) {
    let mut i = 0usize;
    let mut in_text = false;
    let mut current_line = String::new();
    let flush_line = |buf: &mut String, out: &mut Vec<String>| {
        if !buf.is_empty() {
            out.push(core::mem::take(buf));
        }
    };

    while i < stream.len() {
        i = skip_pdf_ws(stream, i);
        if i >= stream.len() {
            break;
        }
        if !in_text {
            if stream[i..].starts_with(b"BT")
                && (i + 2 == stream.len()
                    || is_pdf_ws(stream[i + 2])
                    || is_pdf_delim(stream[i + 2]))
            {
                in_text = true;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }

        match stream[i] {
            b'(' => {
                if let Some((txt, next)) = parse_pdf_literal_string(stream, i) {
                    let after = skip_pdf_ws(stream, next);
                    if stream[after..].starts_with(b"Tj")
                        && (after + 2 == stream.len()
                            || is_pdf_ws(stream[after + 2])
                            || is_pdf_delim(stream[after + 2]))
                    {
                        current_line.push_str(&txt);
                        i = after + 2;
                        continue;
                    }
                    i = next;
                    continue;
                }
                i += 1;
            }
            b'[' => {
                let mut j = i + 1;
                let mut combined = String::new();
                while j < stream.len() {
                    j = skip_pdf_ws(stream, j);
                    if j >= stream.len() {
                        break;
                    }
                    if stream[j] == b']' {
                        j += 1;
                        break;
                    }
                    if stream[j] == b'(' {
                        if let Some((seg, next)) = parse_pdf_literal_string(stream, j) {
                            combined.push_str(&seg);
                            j = next;
                            continue;
                        }
                    }
                    j += 1;
                }
                let after = skip_pdf_ws(stream, j);
                if stream[after..].starts_with(b"TJ")
                    && (after + 2 == stream.len()
                        || is_pdf_ws(stream[after + 2])
                        || is_pdf_delim(stream[after + 2]))
                {
                    current_line.push_str(&combined);
                    i = after + 2;
                } else {
                    i = j;
                }
            }
            b'T' if stream[i..].starts_with(b"T*")
                && (i + 2 == stream.len()
                    || is_pdf_ws(stream[i + 2])
                    || is_pdf_delim(stream[i + 2])) =>
            {
                flush_line(&mut current_line, out_lines);
                i += 2;
            }
            b'T' if (stream[i..].starts_with(b"Td") || stream[i..].starts_with(b"TD"))
                && (i + 2 == stream.len()
                    || is_pdf_ws(stream[i + 2])
                    || is_pdf_delim(stream[i + 2])) =>
            {
                flush_line(&mut current_line, out_lines);
                i += 2;
            }
            b'E' if stream[i..].starts_with(b"ET")
                && (i + 2 == stream.len()
                    || is_pdf_ws(stream[i + 2])
                    || is_pdf_delim(stream[i + 2])) =>
            {
                flush_line(&mut current_line, out_lines);
                in_text = false;
                i += 2;
            }
            _ => i += 1,
        }
    }
    flush_line(&mut current_line, out_lines);
}

fn collect_page_streams(
    data: &[u8],
    entries: &[PdfXrefEntry],
    obj_num: u32,
    gen: u16,
    depth: usize,
    out_lines: &mut Vec<String>,
) -> Result<(), &'static str> {
    if depth > MAX_PDF_PAGE_DEPTH {
        return Err("PDF page tree nesting too deep");
    }
    let body = get_pdf_object_body(data, entries, obj_num, gen)?;
    let (dict, _) = parse_pdf_dict_slice(body, 0).ok_or("Missing page dictionary")?;
    let ty = parse_pdf_name_value(dict, b"Type");
    if ty.as_deref() == Some(b"Pages") {
        if let Some(kids) = parse_pdf_ref_array(dict, b"Kids") {
            for (kid_obj, kid_gen) in kids {
                collect_page_streams(data, entries, kid_obj, kid_gen, depth + 1, out_lines)?;
            }
        }
        return Ok(());
    }
    if ty.as_deref() != Some(b"Page") {
        return Err("Expected /Type /Page or /Pages node");
    }
    if let Some((c_obj, c_gen)) = parse_pdf_ref(dict, b"Contents") {
        let cbody = get_pdf_object_body(data, entries, c_obj, c_gen)?;
        let stream = extract_stream_bytes(cbody)?;
        extract_text_from_stream(stream, out_lines);
    } else if let Some(carr) = parse_pdf_ref_array(dict, b"Contents") {
        for (c_obj, c_gen) in carr {
            let cbody = get_pdf_object_body(data, entries, c_obj, c_gen)?;
            let stream = extract_stream_bytes(cbody)?;
            extract_text_from_stream(stream, out_lines);
        }
    }
    Ok(())
}

/// Strictly parses a PDF 1.x byte buffer, verifying header, `%%EOF`, `startxref`,
/// `xref` object pointers, `trailer`, catalog, page count, and content stream text.
#[allow(dead_code)]
pub fn parse_pdf14(data: &[u8]) -> Result<ParsedPdf, &'static str> {
    if data.len() < 16 || !data.starts_with(b"%PDF-") {
        return Err("Missing %PDF- header");
    }
    let major_b = data[5];
    let dot = data[6];
    let minor_b = data[7];
    if major_b != b'1' || dot != b'.' || !matches!(minor_b, b'0'..=b'7') {
        return Err("Unsupported PDF version");
    }
    let major_version = major_b - b'0';
    let minor_version = minor_b - b'0';

    let mut trimmed_end = data.len();
    while trimmed_end > 0 && is_pdf_ws(data[trimmed_end - 1]) {
        trimmed_end -= 1;
    }
    if trimmed_end < 5 || !data[..trimmed_end].ends_with(b"%%EOF") {
        return Err("Missing %%EOF marker");
    }
    let before_eof = trimmed_end - 5;
    let startxref_pos = rfind_bytes(&data[..before_eof], b"startxref")
        .ok_or("Missing startxref marker")?;
    let (start_xref_u64, _) =
        parse_pdf_uint(&data[..before_eof], startxref_pos + 9).ok_or("Invalid startxref offset")?;
    let start_xref = usize::try_from(start_xref_u64).map_err(|_| "startxref overflow")?;

    let (xref_entries, trailer_pos) = parse_xref_table(data, start_xref)?;
    if !data[trailer_pos..].starts_with(b"trailer") {
        return Err("Missing trailer keyword");
    }
    let (trailer_dict, _) = parse_pdf_dict_slice(&data[..startxref_pos], trailer_pos + 7)
        .ok_or("Malformed trailer dictionary")?;

    let size_pos = find_pdf_key_pos(trailer_dict, b"Size").ok_or("Missing trailer /Size")?;
    let (size_val, _) =
        parse_pdf_uint(trailer_dict, size_pos).ok_or("Invalid trailer /Size")?;
    if size_val == 0 {
        return Err("Invalid zero trailer /Size");
    }

    let (root_obj, root_gen) =
        parse_pdf_ref(trailer_dict, b"Root").ok_or("Missing trailer /Root")?;
    let root_body = get_pdf_object_body(data, &xref_entries, root_obj, root_gen)?;
    let (root_dict, _) = parse_pdf_dict_slice(root_body, 0).ok_or("Malformed catalog dictionary")?;
    if parse_pdf_name_value(root_dict, b"Type").as_deref() != Some(b"Catalog") {
        return Err("Root object is not /Type /Catalog");
    }

    let (pages_obj, pages_gen) =
        parse_pdf_ref(root_dict, b"Pages").ok_or("Catalog missing /Pages reference")?;
    let pages_body = get_pdf_object_body(data, &xref_entries, pages_obj, pages_gen)?;
    let (pages_dict, _) = parse_pdf_dict_slice(pages_body, 0).ok_or("Malformed /Pages dictionary")?;
    if parse_pdf_name_value(pages_dict, b"Type").as_deref() != Some(b"Pages") {
        return Err("Pages target is not /Type /Pages");
    }
    let count_pos = find_pdf_key_pos(pages_dict, b"Count").ok_or("Pages missing /Count")?;
    let (count_u64, _) = parse_pdf_uint(pages_dict, count_pos).ok_or("Invalid /Count value")?;
    let page_count = u32::try_from(count_u64).map_err(|_| "/Count overflow")?;

    let title = if let Some((info_obj, info_gen)) = parse_pdf_ref(trailer_dict, b"Info") {
        if let Ok(info_body) = get_pdf_object_body(data, &xref_entries, info_obj, info_gen) {
            if let Some((info_dict, _)) = parse_pdf_dict_slice(info_body, 0) {
                if let Some(tpos) = find_pdf_key_pos(info_dict, b"Title") {
                    let tp = skip_pdf_ws(info_dict, tpos);
                    parse_pdf_literal_string(info_dict, tp).map(|(s, _)| s)
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let mut text_lines = Vec::new();
    collect_page_streams(data, &xref_entries, pages_obj, pages_gen, 0, &mut text_lines)?;

    Ok(ParsedPdf {
        major_version,
        minor_version,
        title,
        page_count,
        xref_entries,
        start_xref,
        text_lines,
    })
}

// ============================================================================
// 2. Quick Look Universal File Preview Engine
// ============================================================================

const MAX_QUICK_LOOK_LINES: usize = 12;
const MAX_QUICK_LOOK_LINE_CHARS: usize = 96;
const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Format taxonomy recognized by [`quick_look_probe`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickLookFormat {
    Pdf,
    Markdown,
    Json,
    Csv,
    Png,
    Jpeg,
    Svg,
    Elf64,
    Gguf,
    Ustar,
    PlainText,
}

impl QuickLookFormat {
    #[allow(dead_code)]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pdf => "PDF Document",
            Self::Markdown => "Markdown",
            Self::Json => "JSON Data",
            Self::Csv => "CSV Table",
            Self::Png => "PNG Image",
            Self::Jpeg => "JPEG Image",
            Self::Svg => "SVG Vector",
            Self::Elf64 => "ELF64 Binary",
            Self::Gguf => "GGUF Model",
            Self::Ustar => "USTAR Archive",
            Self::PlainText => "Plain Text",
        }
    }
}

/// Preview metadata and snippet lines produced for a spacebar Quick Look overlay.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickLookCard {
    pub format: QuickLookFormat,
    pub format_label: &'static str,
    pub filename: String,
    pub title: String,
    pub size_bytes: usize,
    pub metadata_summary: String,
    pub preview_lines: Vec<String>,
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push_str("...");
            break;
        }
        if ch.is_control() && ch != '\t' {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

fn lower_extension(filename: &str) -> String {
    let base = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
    match base.rsplit_once('.') {
        Some((_, ext)) => {
            let mut s = String::with_capacity(ext.len());
            for ch in ext.chars() {
                s.push(ch.to_ascii_lowercase());
            }
            s
        }
        None => String::new(),
    }
}

fn parse_jpeg_dimensions(data: &[u8]) -> Option<(u16, u16, u8)> {
    let mut i = 2usize;
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < data.len() && data[i] == 0xFF {
            i += 1;
        }
        if i >= data.len() {
            break;
        }
        let marker = data[i];
        i += 1;
        if marker == 0xD8 || marker == 0xD9 || marker == 0x01 || matches!(marker, 0xD0..=0xD7) {
            continue;
        }
        if i + 2 > data.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([data[i], data[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > data.len() {
            break;
        }
        if matches!(marker, 0xC0..=0xC3) && seg_len >= 8 {
            let h = u16::from_be_bytes([data[i + 3], data[i + 4]]);
            let w = u16::from_be_bytes([data[i + 5], data[i + 6]]);
            let comps = data[i + 7];
            return Some((w, h, comps));
        }
        i += seg_len;
    }
    None
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let bytes = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let bytes = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64_le(data: &[u8], off: usize) -> Option<u64> {
    let bytes = data.get(off..off + 8)?;
    Some(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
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
        if matches!(b, b'0'..=b'7') {
            val = (val << 3) | (b - b'0') as u64;
        } else {
            break;
        }
    }
    val
}

fn probe_ustar(filename: &str, data: &[u8]) -> QuickLookCard {
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut total_payload = 0u64;
    let mut preview = Vec::new();
    while pos + 512 <= data.len() {
        let hdr = &data[pos..pos + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        let name_end = hdr[..100].iter().position(|&b| b == 0).unwrap_or(100);
        let name = core::str::from_utf8(&hdr[..name_end]).unwrap_or("<non-utf8>");
        let size = parse_tar_octal(&hdr[124..136]);
        count += 1;
        total_payload = total_payload.saturating_add(size);
        if preview.len() < MAX_QUICK_LOOK_LINES {
            preview.push(truncate_chars(
                &format!("{} ({} B)", name, size),
                MAX_QUICK_LOOK_LINE_CHARS,
            ));
        }
        let blocks = size.div_ceil(512);
        let advance = match blocks.checked_mul(512).and_then(|n| n.checked_add(512)) {
            Some(a) => match usize::try_from(a) {
                Ok(v) => v,
                Err(_) => break,
            },
            None => break,
        };
        if advance == 0 || pos.checked_add(advance).is_none() {
            break;
        }
        pos += advance;
    }
    QuickLookCard {
        format: QuickLookFormat::Ustar,
        format_label: QuickLookFormat::Ustar.label(),
        filename: String::from(filename),
        title: String::from(filename),
        size_bytes: data.len(),
        metadata_summary: format!("{} entries | {} B payload", count, total_payload),
        preview_lines: preview,
    }
}

fn probe_xml_attr(text: &str, attr: &str) -> Option<String> {
    let needle = format!("{}=\"", attr);
    if let Some(pos) = text.find(&needle) {
        let rest = &text[pos + needle.len()..];
        let end = rest.find('"')?;
        return Some(String::from(&rest[..end]));
    }
    let single = format!("{}='", attr);
    if let Some(pos) = text.find(&single) {
        let rest = &text[pos + single.len()..];
        let end = rest.find('\'')?;
        return Some(String::from(&rest[..end]));
    }
    None
}

fn count_csv_fields(line: &str) -> usize {
    let mut count = 1usize;
    let mut in_quotes = false;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                if in_quotes && bytes.get(i + 1) == Some(&b'"') {
                    i += 1;
                } else {
                    in_quotes = !in_quotes;
                }
            }
            b',' if !in_quotes => count += 1,
            _ => {}
        }
        i += 1;
    }
    count
}

fn analyze_json(text: &str) -> (usize, usize, &'static str) {
    let trimmed = text.trim();
    let kind = if trimmed.starts_with('{') {
        "object"
    } else if trimmed.starts_with('[') {
        "array"
    } else {
        "value"
    };
    let mut depth = 0usize;
    let mut max_depth = 0usize;
    let mut top_items = 0usize;
    let mut saw_content_at_depth1 = false;
    let mut in_str = false;
    let mut escape = false;

    for ch in trimmed.chars() {
        if in_str {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => {
                in_str = true;
                if depth == 1 {
                    saw_content_at_depth1 = true;
                }
            }
            '{' | '[' => {
                if depth == 1 {
                    saw_content_at_depth1 = true;
                }
                depth += 1;
                if depth > max_depth {
                    max_depth = depth;
                }
            }
            '}' | ']' => {
                if depth == 1 && saw_content_at_depth1 {
                    top_items += 1;
                    saw_content_at_depth1 = false;
                }
                depth = depth.saturating_sub(1);
            }
            ',' if depth == 1 => {
                top_items += 1;
                saw_content_at_depth1 = false;
            }
            c if !c.is_whitespace() && depth == 1 => {
                saw_content_at_depth1 = true;
            }
            _ => {}
        }
    }
    (top_items, max_depth, kind)
}

fn take_preview_lines(text: &str) -> Vec<String> {
    text.lines()
        .take(MAX_QUICK_LOOK_LINES)
        .map(|l| truncate_chars(l, MAX_QUICK_LOOK_LINE_CHARS))
        .collect()
}

/// Automatically detects file format from magic bytes or extension and builds a
/// metadata + preview-line [`QuickLookCard`] suitable for an overlay sheet.
#[allow(dead_code)]
pub fn quick_look_probe(filename: &str, data: &[u8]) -> QuickLookCard {
    // 1. Binary magic-byte signatures take precedence over filename extensions.
    if data.starts_with(&PNG_MAGIC) {
        let (meta, lines) = if data.len() >= 26 && &data[12..16] == b"IHDR" {
            let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
            let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
            let bit_depth = data[24];
            let color_type = match data[25] {
                0 => "Grayscale",
                2 => "RGB",
                3 => "Indexed",
                4 => "Gray+Alpha",
                6 => "RGBA",
                _ => "Other",
            };
            (
                format!("{}x{} px | {}-bit {}", w, h, bit_depth, color_type),
                vec![
                    format!("Image: {} x {} pixels", w, h),
                    format!("Color: {} ({}-bit)", color_type, bit_depth),
                ],
            )
        } else {
            (
                String::from("Truncated PNG header"),
                vec![String::from("PNG signature present, IHDR incomplete")],
            )
        };
        return QuickLookCard {
            format: QuickLookFormat::Png,
            format_label: QuickLookFormat::Png.label(),
            filename: String::from(filename),
            title: String::from(filename),
            size_bytes: data.len(),
            metadata_summary: meta,
            preview_lines: lines,
        };
    }

    if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        let (meta, lines) = match parse_jpeg_dimensions(data) {
            Some((w, h, comps)) => (
                format!("{}x{} px | {} ch", w, h, comps),
                vec![
                    format!("JPEG frame: {} x {} pixels", w, h),
                    format!("Components: {}", comps),
                ],
            ),
            None => (
                String::from("JPEG stream (SOF not found)"),
                vec![String::from("JPEG SOI marker present, dimensions missing")],
            ),
        };
        return QuickLookCard {
            format: QuickLookFormat::Jpeg,
            format_label: QuickLookFormat::Jpeg.label(),
            filename: String::from(filename),
            title: String::from(filename),
            size_bytes: data.len(),
            metadata_summary: meta,
            preview_lines: lines,
        };
    }

    if data.starts_with(b"%PDF-") {
        return match parse_pdf14(data) {
            Ok(parsed) => {
                let title = parsed.title.unwrap_or_else(|| String::from(filename));
                let meta = format!(
                    "PDF {}.{} | {} pages | {} xref",
                    parsed.major_version,
                    parsed.minor_version,
                    parsed.page_count,
                    parsed.xref_entries.len()
                );
                let preview = parsed
                    .text_lines
                    .into_iter()
                    .take(MAX_QUICK_LOOK_LINES)
                    .map(|l| truncate_chars(&l, MAX_QUICK_LOOK_LINE_CHARS))
                    .collect();
                QuickLookCard {
                    format: QuickLookFormat::Pdf,
                    format_label: QuickLookFormat::Pdf.label(),
                    filename: String::from(filename),
                    title,
                    size_bytes: data.len(),
                    metadata_summary: meta,
                    preview_lines: preview,
                }
            }
            Err(err) => QuickLookCard {
                format: QuickLookFormat::Pdf,
                format_label: QuickLookFormat::Pdf.label(),
                filename: String::from(filename),
                title: String::from(filename),
                size_bytes: data.len(),
                metadata_summary: format!("Invalid PDF: {}", err),
                preview_lines: vec![truncate_chars(err, MAX_QUICK_LOOK_LINE_CHARS)],
            },
        };
    }

    if data.starts_with(&[0x7F, b'E', b'L', b'F']) && data.get(4) == Some(&2) {
        let e_type = match read_u16_le(data, 16) {
            Some(1) => "REL",
            Some(2) => "EXEC",
            Some(3) => "DYN",
            Some(4) => "CORE",
            _ => "UNKNOWN",
        };
        let arch = match read_u16_le(data, 18) {
            Some(0x3E) => "x86_64",
            Some(0xB7) => "AArch64",
            Some(0xF3) => "RISC-V",
            Some(0x03) => "x86",
            Some(other) => {
                return QuickLookCard {
                    format: QuickLookFormat::Elf64,
                    format_label: QuickLookFormat::Elf64.label(),
                    filename: String::from(filename),
                    title: String::from(filename),
                    size_bytes: data.len(),
                    metadata_summary: format!("ELF64 {} | machine=0x{:X}", e_type, other),
                    preview_lines: vec![format!("Type: {} | Machine ID: 0x{:X}", e_type, other)],
                };
            }
            None => "truncated",
        };
        let entry = read_u64_le(data, 24).unwrap_or(0);
        let phnum = read_u16_le(data, 56).unwrap_or(0);
        let shnum = read_u16_le(data, 60).unwrap_or(0);
        return QuickLookCard {
            format: QuickLookFormat::Elf64,
            format_label: QuickLookFormat::Elf64.label(),
            filename: String::from(filename),
            title: String::from(filename),
            size_bytes: data.len(),
            metadata_summary: format!(
                "{} {} | entry=0x{:X} | ph={} sh={}",
                arch, e_type, entry, phnum, shnum
            ),
            preview_lines: vec![
                format!("Architecture: {} ({})", arch, e_type),
                format!("Entry point: 0x{:016X}", entry),
                format!("Headers: {} program, {} section", phnum, shnum),
            ],
        };
    }

    if data.starts_with(b"GGUF") {
        let ver = read_u32_le(data, 4).unwrap_or(0);
        let tensors = read_u64_le(data, 8).unwrap_or(0);
        let kvs = read_u64_le(data, 16).unwrap_or(0);
        return QuickLookCard {
            format: QuickLookFormat::Gguf,
            format_label: QuickLookFormat::Gguf.label(),
            filename: String::from(filename),
            title: String::from(filename),
            size_bytes: data.len(),
            metadata_summary: format!("GGUF v{} | {} tensors | {} kv", ver, tensors, kvs),
            preview_lines: vec![
                format!("Format version: {}", ver),
                format!("Tensors: {}", tensors),
                format!("Metadata entries: {}", kvs),
            ],
        };
    }

    if data.len() >= 512 && &data[257..262] == b"ustar" {
        return probe_ustar(filename, data);
    }

    // 2. Text-oriented formats via content inspection and file extension fallback.
    let ext = lower_extension(filename);
    if let Ok(text) = core::str::from_utf8(data) {
        let trimmed = text.trim_start();
        if ext == "svg" || trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && text.contains("<svg")) {
            let vb = probe_xml_attr(text, "viewBox");
            let w = probe_xml_attr(text, "width");
            let h = probe_xml_attr(text, "height");
            let shape_count = ["<rect", "<circle", "<path", "<line", "<polygon", "<ellipse", "<text"]
                .iter()
                .map(|tag| text.matches(tag).count())
                .sum::<usize>();
            let dims = match (w, h, vb) {
                (Some(wv), Some(hv), _) => format!("{}x{}", wv, hv),
                (_, _, Some(view)) => format!("viewBox {}", view),
                _ => String::from("scalable"),
            };
            return QuickLookCard {
                format: QuickLookFormat::Svg,
                format_label: QuickLookFormat::Svg.label(),
                filename: String::from(filename),
                title: String::from(filename),
                size_bytes: data.len(),
                metadata_summary: format!("{} | {} primitives", dims, shape_count),
                preview_lines: take_preview_lines(text),
            };
        }

        if ext == "json"
            || (trimmed.starts_with('{') && text.trim_end().ends_with('}') && text.contains(':'))
            || (trimmed.starts_with('[') && text.trim_end().ends_with(']'))
        {
            let (items, depth, kind) = analyze_json(text);
            return QuickLookCard {
                format: QuickLookFormat::Json,
                format_label: QuickLookFormat::Json.label(),
                filename: String::from(filename),
                title: String::from(filename),
                size_bytes: data.len(),
                metadata_summary: format!("{} | {} top items | depth {}", kind, items, depth),
                preview_lines: take_preview_lines(text),
            };
        }

        if ext == "md"
            || ext == "markdown"
            || (trimmed.starts_with("# ") && (text.contains('\n') || text.contains("**")))
        {
            let line_count = text.lines().count();
            let headings = text
                .lines()
                .filter(|l| l.trim_start().starts_with('#'))
                .count();
            let title = text
                .lines()
                .find_map(|l| {
                    let t = l.trim_start();
                    t.strip_prefix("# ").map(|h| String::from(h.trim()))
                })
                .unwrap_or_else(|| String::from(filename));
            return QuickLookCard {
                format: QuickLookFormat::Markdown,
                format_label: QuickLookFormat::Markdown.label(),
                filename: String::from(filename),
                title,
                size_bytes: data.len(),
                metadata_summary: format!("{} lines | {} headings", line_count, headings),
                preview_lines: take_preview_lines(text),
            };
        }

        if ext == "csv" {
            let mut lines_iter = text.lines().filter(|l| !l.trim().is_empty());
            let header = lines_iter.next().unwrap_or("");
            let cols = if header.is_empty() {
                0
            } else {
                count_csv_fields(header)
            };
            let data_rows = lines_iter.count();
            return QuickLookCard {
                format: QuickLookFormat::Csv,
                format_label: QuickLookFormat::Csv.label(),
                filename: String::from(filename),
                title: String::from(filename),
                size_bytes: data.len(),
                metadata_summary: format!("{} rows | {} cols", data_rows, cols),
                preview_lines: take_preview_lines(text),
            };
        }

        let line_count = text.lines().count();
        let word_count = text.split_whitespace().count();
        let title = text
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(|l| truncate_chars(l.trim(), 48))
            .unwrap_or_else(|| String::from(filename));
        return QuickLookCard {
            format: QuickLookFormat::PlainText,
            format_label: QuickLookFormat::PlainText.label(),
            filename: String::from(filename),
            title,
            size_bytes: data.len(),
            metadata_summary: format!("{} lines | {} words", line_count, word_count),
            preview_lines: take_preview_lines(text),
        };
    }

    // 3. Unknown binary fallback rendered safely without invalid UTF-8 panics.
    let mut hex_line = String::new();
    for (i, &b) in data.iter().take(16).enumerate() {
        if i > 0 {
            hex_line.push(' ');
        }
        hex_line.push_str(&format!("{:02X}", b));
    }
    QuickLookCard {
        format: QuickLookFormat::PlainText,
        format_label: QuickLookFormat::PlainText.label(),
        filename: String::from(filename),
        title: String::from(filename),
        size_bytes: data.len(),
        metadata_summary: format!("Binary data | {} bytes", data.len()),
        preview_lines: if hex_line.is_empty() {
            Vec::new()
        } else {
            vec![hex_line]
        },
    }
}

// ============================================================================
// 3. Lossless 24-bit BMP Capture & XOR+RLE Screen Recorder
// ============================================================================

const BMP_HEADER_SIZE: usize = 54;
const RLE_TAG_ZERO_RUN: u8 = 0x00;
const RLE_TAG_SOLID_RUN: u8 = 0x01;
const RLE_TAG_LITERAL_RUN: u8 = 0x02;

/// Encodes a `w x h` `0x00RRGGBB` / `ARGB` framebuffer slice into an uncompressed
/// bottom-up 24-bit Windows BMP byte buffer.
#[allow(dead_code)]
pub fn encode_bmp24(fb: &[u32], w: usize, h: usize) -> Vec<u8> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let row_bytes = match w.checked_mul(3).and_then(|n| n.checked_add(3)) {
        Some(n) => n & !3,
        None => return Vec::new(),
    };
    let pixel_bytes = match row_bytes.checked_mul(h) {
        Some(n) => n,
        None => return Vec::new(),
    };
    let file_size = match pixel_bytes.checked_add(BMP_HEADER_SIZE) {
        Some(n) if n <= u32::MAX as usize => n,
        _ => return Vec::new(),
    };

    let mut out = Vec::with_capacity(file_size);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(BMP_HEADER_SIZE as u32).to_le_bytes());

    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bpp
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes()); // ~72 DPI
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let pad = row_bytes - w * 3;
    for y in (0..h).rev() {
        let row_off = y.saturating_mul(w);
        for x in 0..w {
            let p = fb.get(row_off + x).copied().unwrap_or(0);
            out.push((p & 0xFF) as u8); // B
            out.push(((p >> 8) & 0xFF) as u8); // G
            out.push(((p >> 16) & 0xFF) as u8); // R
        }
        for _ in 0..pad {
            out.push(0);
        }
    }
    out
}

/// Decodes an uncompressed 24-bit Windows BMP back into `(width, height, 0x00RRGGBB pixels)`.
#[allow(dead_code)]
pub fn decode_bmp24(data: &[u8]) -> Result<(usize, usize, Vec<u32>), &'static str> {
    if data.len() < BMP_HEADER_SIZE || !data.starts_with(b"BM") {
        return Err("Invalid BMP signature or header");
    }
    let data_offset = read_u32_le(data, 10).ok_or("Missing BMP offset")? as usize;
    let dib_size = read_u32_le(data, 14).ok_or("Missing DIB size")?;
    if dib_size < 40 {
        return Err("Unsupported DIB header size");
    }
    let width_i32 = read_u32_le(data, 18).ok_or("Missing BMP width")? as i32;
    let height_i32 = read_u32_le(data, 22).ok_or("Missing BMP height")? as i32;
    let planes = read_u16_le(data, 26).ok_or("Missing BMP planes")?;
    let bpp = read_u16_le(data, 28).ok_or("Missing BMP bpp")?;
    let compression = read_u32_le(data, 30).ok_or("Missing BMP compression")?;
    if width_i32 <= 0 || height_i32 == 0 || planes != 1 || bpp != 24 || compression != 0 {
        return Err("Unsupported BMP pixel format");
    }
    let w = width_i32 as usize;
    let top_down = height_i32 < 0;
    let h = height_i32.unsigned_abs() as usize;
    let row_bytes = w
        .checked_mul(3)
        .and_then(|n| n.checked_add(3))
        .map(|n| n & !3)
        .ok_or("BMP stride overflow")?;
    let needed = row_bytes.checked_mul(h).ok_or("BMP image size overflow")?;
    if data_offset
        .checked_add(needed)
        .map_or(true, |end| end > data.len())
    {
        return Err("Truncated BMP pixel payload");
    }
    let pixel_count = w.checked_mul(h).ok_or("BMP pixel count overflow")?;
    let mut pixels = vec![0u32; pixel_count];
    for row in 0..h {
        let src_row = data_offset + row * row_bytes;
        let dst_y = if top_down { row } else { h - 1 - row };
        let dst_off = dst_y * w;
        for x in 0..w {
            let off = src_row + x * 3;
            let b = data[off] as u32;
            let g = data[off + 1] as u32;
            let r = data[off + 2] as u32;
            pixels[dst_off + x] = (r << 16) | (g << 8) | b;
        }
    }
    Ok((w, h, pixels))
}

fn push_varint(out: &mut Vec<u8>, mut val: usize) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        if val == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn read_varint(data: &[u8], pos: &mut usize) -> Result<usize, &'static str> {
    let mut val = 0usize;
    let mut shift = 0u32;
    loop {
        let b = *data.get(*pos).ok_or("Truncated RLE varint")?;
        *pos += 1;
        val |= ((b & 0x7F) as usize)
            .checked_shl(shift)
            .ok_or("RLE varint overflow")?;
        if b & 0x80 == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= usize::BITS {
            return Err("RLE varint too wide");
        }
    }
}

fn rle_encode_u32(words: &[u32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(words.len() / 2 + 16);
    let mut i = 0usize;
    while i < words.len() {
        let w = words[i];
        if w == 0 {
            let start = i;
            while i < words.len() && words[i] == 0 {
                i += 1;
            }
            out.push(RLE_TAG_ZERO_RUN);
            push_varint(&mut out, i - start);
            continue;
        }

        let mut run_end = i + 1;
        while run_end < words.len() && words[run_end] == w {
            run_end += 1;
        }
        if run_end - i >= 2 {
            out.push(RLE_TAG_SOLID_RUN);
            push_varint(&mut out, run_end - i);
            out.extend_from_slice(&w.to_le_bytes());
            i = run_end;
            continue;
        }

        let lit_start = i;
        i += 1;
        while i < words.len() {
            if words[i] == 0 {
                break;
            }
            if i + 1 < words.len() && words[i] == words[i + 1] {
                break;
            }
            i += 1;
        }
        out.push(RLE_TAG_LITERAL_RUN);
        push_varint(&mut out, i - lit_start);
        for &lit in &words[lit_start..i] {
            out.extend_from_slice(&lit.to_le_bytes());
        }
    }
    out
}

fn rle_decode_xor_into(
    encoded: &[u8],
    dst: &mut [u32],
    is_keyframe: bool,
) -> Result<(), &'static str> {
    let total = dst.len();
    let mut pos = 0usize;
    let mut out_idx = 0usize;
    while pos < encoded.len() {
        let tag = encoded[pos];
        pos += 1;
        let count = read_varint(encoded, &mut pos)?;
        if count == 0 {
            return Err("Zero-length RLE run");
        }
        let end_idx = out_idx
            .checked_add(count)
            .ok_or("RLE run index overflow")?;
        if end_idx > total {
            return Err("RLE stream exceeds framebuffer size");
        }
        match tag {
            RLE_TAG_ZERO_RUN => {
                if is_keyframe {
                    dst[out_idx..end_idx].fill(0);
                }
            }
            RLE_TAG_SOLID_RUN => {
                let bytes = encoded.get(pos..pos + 4).ok_or("Truncated RLE solid word")?;
                pos += 4;
                let word = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                if is_keyframe {
                    dst[out_idx..end_idx].fill(word);
                } else {
                    for slot in &mut dst[out_idx..end_idx] {
                        *slot ^= word;
                    }
                }
            }
            RLE_TAG_LITERAL_RUN => {
                let byte_len = count.checked_mul(4).ok_or("RLE literal length overflow")?;
                let bytes = encoded
                    .get(pos..pos + byte_len)
                    .ok_or("Truncated RLE literal run")?;
                pos += byte_len;
                for (k, chunk) in bytes.chunks_exact(4).enumerate() {
                    let word = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    if is_keyframe {
                        dst[out_idx + k] = word;
                    } else {
                        dst[out_idx + k] ^= word;
                    }
                }
            }
            _ => return Err("Unknown RLE tag byte"),
        }
        out_idx = end_idx;
    }
    if out_idx != total {
        return Err("Incomplete RLE frame payload");
    }
    Ok(())
}

/// One compressed frame stored inside [`ScreenRecorder`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedScreenFrame {
    pub is_keyframe: bool,
    pub data: Vec<u8>,
}

/// Lossless multi-frame screen recorder using inter-frame XOR + tagged-varint RLE.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct ScreenRecorder {
    width: usize,
    height: usize,
    prev_frame: Vec<u32>,
    frames: Vec<EncodedScreenFrame>,
}

impl ScreenRecorder {
    #[allow(dead_code)]
    pub fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            prev_frame: Vec::new(),
            frames: Vec::new(),
        }
    }

    #[allow(dead_code)]
    pub fn width(&self) -> usize {
        self.width
    }

    #[allow(dead_code)]
    pub fn height(&self) -> usize {
        self.height
    }

    #[allow(dead_code)]
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    #[allow(dead_code)]
    pub fn frame_data(&self, index: usize) -> Option<&EncodedScreenFrame> {
        self.frames.get(index)
    }

    /// Compresses `fb` as a keyframe (frame 0) or XOR delta against the previous frame.
    #[allow(dead_code)]
    pub fn record_frame(&mut self, fb: &[u32]) -> Result<usize, &'static str> {
        let expected = self
            .width
            .checked_mul(self.height)
            .ok_or("Recorder dimensions overflow")?;
        if expected == 0 || fb.len() != expected {
            return Err("Framebuffer length does not match recorder dimensions");
        }
        let is_keyframe = self.frames.is_empty();
        let data = if is_keyframe {
            self.prev_frame.clear();
            self.prev_frame.extend_from_slice(fb);
            rle_encode_u32(fb)
        } else {
            let mut delta = Vec::with_capacity(expected);
            for (&cur, &prev) in fb.iter().zip(self.prev_frame.iter()) {
                delta.push(cur ^ prev);
            }
            self.prev_frame.copy_from_slice(fb);
            rle_encode_u32(&delta)
        };
        let len = data.len();
        self.frames.push(EncodedScreenFrame { is_keyframe, data });
        Ok(len)
    }

    /// Losslessly reconstructs frame `index` by decoding from the nearest keyframe.
    #[allow(dead_code)]
    pub fn replay_frame(&self, index: usize) -> Result<Vec<u32>, &'static str> {
        if index >= self.frames.len() {
            return Err("Frame index out of range");
        }
        let expected = self
            .width
            .checked_mul(self.height)
            .ok_or("Recorder dimensions overflow")?;
        let mut key_idx = index;
        while key_idx > 0 && !self.frames[key_idx].is_keyframe {
            key_idx -= 1;
        }
        if !self.frames[key_idx].is_keyframe {
            return Err("Missing keyframe for replay");
        }
        let mut buf = vec![0u32; expected];
        for frame in &self.frames[key_idx..=index] {
            rle_decode_xor_into(&frame.data, &mut buf, frame.is_keyframe)?;
        }
        Ok(buf)
    }

    #[allow(dead_code)]
    pub fn raw_bytes(&self) -> usize {
        self.width
            .saturating_mul(self.height)
            .saturating_mul(4)
            .saturating_mul(self.frames.len())
    }

    #[allow(dead_code)]
    pub fn compressed_bytes(&self) -> usize {
        self.frames.iter().map(|f| f.data.len()).sum()
    }

    /// Whole-recording space savings percentage (`0..=100`).
    #[allow(dead_code)]
    pub fn compression_savings_pct(&self) -> u32 {
        let raw = self.raw_bytes() as u64;
        let comp = self.compressed_bytes() as u64;
        if raw == 0 || comp >= raw {
            return 0;
        }
        (((raw - comp) * 100) / raw) as u32
    }

    /// Per-frame space savings percentage (`0..=100`).
    #[allow(dead_code)]
    pub fn frame_savings_pct(&self, index: usize) -> u32 {
        let Some(frame) = self.frames.get(index) else {
            return 0;
        };
        let raw = (self.width.saturating_mul(self.height).saturating_mul(4)) as u64;
        let comp = frame.data.len() as u64;
        if raw == 0 || comp >= raw {
            return 0;
        }
        (((raw - comp) * 100) / raw) as u32
    }
}

// ============================================================================
// 4. Offline Pure-Integer MFCC + DTW Voice Command Decoder
// ============================================================================

/// Fixed input PCM sample rate (16 kHz mono signed 16-bit).
#[allow(dead_code)]
pub const VOICE_SAMPLE_RATE_HZ: u32 = 16_000;
/// Analysis frame width in samples (16 ms at 16 kHz).
#[allow(dead_code)]
pub const VOICE_FRAME_LEN: usize = 256;
/// Analysis hop size in samples (8 ms stride, 50% overlap).
#[allow(dead_code)]
pub const VOICE_FRAME_HOP: usize = 128;
/// Spectral filterbank bands and MFCC cepstral vector dimensionality.
#[allow(dead_code)]
pub const VOICE_BANDS: usize = 8;

const Q14_ONE: i32 = 16_384;
const BAND_CENTER_HZ: [u32; VOICE_BANDS] = [300, 600, 1000, 1500, 2200, 3100, 4300, 5800];

/// Quarter-wave `round(sin(i * pi / 128) * 16384)` for `i = 0..=64`.
const SIN_Q14: [i32; 65] = [
    0, 402, 804, 1205, 1606, 2006, 2404, 2801, 3196, 3590, 3981, 4370, 4756, 5139, 5520, 5897,
    6270, 6639, 7005, 7366, 7723, 8076, 8423, 8765, 9102, 9434, 9760, 10080, 10394, 10702, 11003,
    11297, 11585, 11866, 12140, 12406, 12665, 12916, 13160, 13395, 13623, 13842, 14053, 14256,
    14449, 14635, 14811, 14978, 15137, 15286, 15426, 15557, 15679, 15791, 15893, 15986, 16069,
    16143, 16207, 16261, 16305, 16340, 16364, 16379, 16384,
];

fn sin_q14_quad(angle_q14: u16) -> i32 {
    if angle_q14 >= 16_384 {
        return Q14_ONE;
    }
    let idx = (angle_q14 >> 8) as usize;
    let frac = (angle_q14 & 0xFF) as i32;
    let a = SIN_Q14[idx];
    let b = SIN_Q14[idx + 1];
    a + (((b - a) * frac + 128) >> 8)
}

/// Pure-integer sine over `[0, 2*pi)` mapped to `0..=65535`, scaled by `16384`.
fn sin_q14(phase: u16) -> i32 {
    let quad = phase >> 14;
    let rem = phase & 0x3FFF;
    match quad {
        0 => sin_q14_quad(rem),
        1 => sin_q14_quad(16_384 - rem),
        2 => -sin_q14_quad(rem),
        _ => -sin_q14_quad(16_384 - rem),
    }
}

/// Pure-integer cosine over `[0, 2*pi)` mapped to `0..=65535`, scaled by `16384`.
fn cos_q14(phase: u16) -> i32 {
    sin_q14(phase.wrapping_add(16_384))
}

/// Pure-integer base-2 logarithm scaled by `256` (Q8 fixed-point).
fn log2_q8(x: u64) -> i32 {
    if x <= 1 {
        return 0;
    }
    let msb = 63 - x.leading_zeros();
    let mut v: u64 = if msb >= 15 {
        x >> (msb - 15)
    } else {
        x << (15 - msb)
    };
    let mut frac = 0i32;
    for bit in (0..8).rev() {
        v = (v * v) >> 15;
        if v >= 65_536 {
            v >>= 1;
            frac |= 1 << bit;
        }
    }
    (msb as i32) * 256 + frac
}

/// Supported offline spoken commands.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceCommand {
    HeyWmos,
    OpenChrome,
    LockScreen,
    TakeScreenshot,
}

impl VoiceCommand {
    #[allow(dead_code)]
    pub const ALL: [VoiceCommand; 4] = [
        Self::HeyWmos,
        Self::OpenChrome,
        Self::LockScreen,
        Self::TakeScreenshot,
    ];

    #[allow(dead_code)]
    pub const fn phrase(self) -> &'static str {
        match self {
            Self::HeyWmos => "hey wmos",
            Self::OpenChrome => "open chrome",
            Self::LockScreen => "lock screen",
            Self::TakeScreenshot => "take screenshot",
        }
    }
}

/// One 8-dimensional fixed-point MFCC-style cepstral frame.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MfccFrame {
    pub coeffs: [i32; VOICE_BANDS],
}

/// Classification result returned by [`VoiceCommandDecoder::classify`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceMatch {
    pub command: VoiceCommand,
    pub phrase: &'static str,
    pub distance: u64,
    pub confidence_pct: u8,
}

/// Enrolled acoustic template for one [`VoiceCommand`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceTemplate {
    pub command: VoiceCommand,
    pub frames: Vec<MfccFrame>,
}

fn pre_emphasis(raw: &[i16], out: &mut [i32; VOICE_FRAME_LEN]) {
    if raw.is_empty() {
        out.fill(0);
        return;
    }
    out[0] = raw[0] as i32;
    for i in 1..VOICE_FRAME_LEN {
        let cur = raw.get(i).copied().unwrap_or(0) as i32;
        let prev = raw.get(i - 1).copied().unwrap_or(0) as i32;
        // alpha = 124 / 128 = 0.96875 (~0.97 speech pre-emphasis)
        out[i] = cur - ((prev * 124) >> 7);
    }
}

fn apply_hamming_window(samples: &mut [i32; VOICE_FRAME_LEN]) {
    let denom = (VOICE_FRAME_LEN - 1) as u64;
    for (n, s) in samples.iter_mut().enumerate() {
        let phase = ((n as u64 * 65_536) / denom) as u16;
        // 0.54 - 0.46 * cos(2*pi*n/(N-1)) in Q14
        let w = 8_847 - ((7_537 * cos_q14(phase)) >> 14);
        *s = (*s * w) >> 14;
    }
}

fn goertzel_energy(windowed: &[i32; VOICE_FRAME_LEN], freq_hz: u32) -> u64 {
    let phase = ((freq_hz as u64 * 65_536) / VOICE_SAMPLE_RATE_HZ as u64) as u16;
    let coeff = (2 * cos_q14(phase)) as i64;
    let mut s_prev = 0i64;
    let mut s_prev2 = 0i64;
    for &sample in windowed.iter() {
        let s = (sample as i64) + ((coeff * s_prev) >> 14) - s_prev2;
        s_prev2 = s_prev;
        s_prev = s;
    }
    let sp = s_prev as i128;
    let sp2 = s_prev2 as i128;
    let cross = ((sp * sp2) >> 14) * (coeff as i128);
    let power = sp * sp + sp2 * sp2 - cross;
    if power <= 0 {
        0
    } else if power > u64::MAX as i128 {
        u64::MAX
    } else {
        power as u64
    }
}

fn dct_ii_8(log_energies: &[i32; VOICE_BANDS]) -> MfccFrame {
    let mut coeffs = [0i32; VOICE_BANDS];
    for (c, slot) in coeffs.iter_mut().enumerate() {
        let mut acc = 0i64;
        for (b, &le) in log_energies.iter().enumerate() {
            // cos(pi * c * (b + 0.5) / 8) -> phase in 0..65536 = c * (2*b + 1) * 2048
            let phase = ((c * (2 * b + 1) * 2048) & 0xFFFF) as u16;
            acc += (le as i64) * (cos_q14(phase) as i64);
        }
        *slot = (acc / (Q14_ONE as i64 * 4)) as i32;
    }
    MfccFrame { coeffs }
}

/// Extracts an active-speech sequence of 8-dim fixed-point MFCC frames from 16 kHz mono PCM.
#[allow(dead_code)]
pub fn extract_mfcc_sequence(pcm: &[i16]) -> Vec<MfccFrame> {
    if pcm.len() < VOICE_FRAME_LEN {
        return Vec::new();
    }
    let mut raw_frames: Vec<(u64, MfccFrame)> = Vec::new();
    let mut peak_energy = 0u64;
    let mut buf = [0i32; VOICE_FRAME_LEN];
    let mut pos = 0usize;

    while pos + VOICE_FRAME_LEN <= pcm.len() {
        pre_emphasis(&pcm[pos..pos + VOICE_FRAME_LEN], &mut buf);
        apply_hamming_window(&mut buf);

        let mut log_e = [0i32; VOICE_BANDS];
        let mut total_energy = 0u64;
        for (b, &freq) in BAND_CENTER_HZ.iter().enumerate() {
            let e = goertzel_energy(&buf, freq);
            total_energy = total_energy.saturating_add(e);
            log_e[b] = log2_q8(e.max(1));
        }
        if total_energy > peak_energy {
            peak_energy = total_energy;
        }
        raw_frames.push((total_energy, dct_ii_8(&log_e)));
        pos += VOICE_FRAME_HOP;
    }

    // Reject pure silence so ambient zero buffers do not match any command.
    if peak_energy < 10_000 {
        return Vec::new();
    }
    let threshold = peak_energy / 64;
    let first = raw_frames.iter().position(|(e, _)| *e >= threshold);
    let last = raw_frames.iter().rposition(|(e, _)| *e >= threshold);
    let (Some(start), Some(end)) = (first, last) else {
        return Vec::new();
    };

    let mut frames: Vec<MfccFrame> = raw_frames[start..=end].iter().map(|(_, f)| *f).collect();
    // Utterance-level DC cepstral mean normalization for microphone-gain invariance.
    let mean_c0 = frames
        .iter()
        .map(|f| f.coeffs[0] as i64)
        .sum::<i64>()
        / (frames.len() as i64);
    for frame in &mut frames {
        frame.coeffs[0] = (frame.coeffs[0] as i64 - mean_c0) as i32;
    }
    frames
}

fn mfcc_l1_distance(a: &MfccFrame, b: &MfccFrame) -> u64 {
    let mut dist = 0u64;
    for k in 0..VOICE_BANDS {
        dist = dist.saturating_add((a.coeffs[k] - b.coeffs[k]).unsigned_abs() as u64);
    }
    dist
}

/// Computes length-normalized Dynamic Time Warping L1 distance between two MFCC sequences.
#[allow(dead_code)]
pub fn dtw_distance(seq_a: &[MfccFrame], seq_b: &[MfccFrame]) -> u64 {
    let n = seq_a.len();
    let m = seq_b.len();
    if n == 0 || m == 0 {
        return u64::MAX;
    }
    let inf = u64::MAX / 4;
    let mut prev = vec![inf; m + 1];
    let mut curr = vec![inf; m + 1];
    prev[0] = 0;

    for i in 1..=n {
        curr[0] = inf;
        for j in 1..=m {
            let cost = mfcc_l1_distance(&seq_a[i - 1], &seq_b[j - 1]);
            let best_prev = prev[j].min(curr[j - 1]).min(prev[j - 1]);
            curr[j] = best_prev.saturating_add(cost);
        }
        core::mem::swap(&mut prev, &mut curr);
    }
    prev[m] / ((n + m) as u64)
}

fn command_syllable_formants(command: VoiceCommand) -> [(u32, u32, usize); 3] {
    // Distinct (primary_hz, secondary_hz, duration_ms) formant contours per phrase.
    match command {
        VoiceCommand::HeyWmos => [(600, 2200, 140), (300, 1000, 160), (1500, 3100, 150)],
        VoiceCommand::OpenChrome => [(300, 1500, 150), (1000, 4300, 140), (600, 3100, 160)],
        VoiceCommand::LockScreen => [(1000, 2200, 140), (4300, 5800, 150), (600, 1500, 150)],
        VoiceCommand::TakeScreenshot => [(3100, 5800, 130), (1500, 4300, 160), (300, 2200, 160)],
    }
}

/// Synthesizes a deterministic 16 kHz mono formant contour representing `command`
/// at `tempo_pct` (100 = nominal) and `gain_pct` (100 = nominal) for calibration/testing.
#[allow(dead_code)]
pub fn synthesize_command_pcm(command: VoiceCommand, tempo_pct: u32, gain_pct: u32) -> Vec<i16> {
    let tempo = tempo_pct.clamp(50, 200) as u64;
    let gain = gain_pct.clamp(10, 150) as i32;
    let segments = command_syllable_formants(command);
    let mut pcm = Vec::new();
    let mut p1 = 0u32;
    let mut p2 = 0u32;

    for &(f1, f2, dur_ms) in &segments {
        let base_samples = (dur_ms as u64 * VOICE_SAMPLE_RATE_HZ as u64) / 1000;
        let samples = ((base_samples * 100) / tempo).max(VOICE_FRAME_LEN as u64) as usize;
        let step1 = ((f1 as u64 * 65_536) / VOICE_SAMPLE_RATE_HZ as u64) as u32;
        let step2 = ((f2 as u64 * 65_536) / VOICE_SAMPLE_RATE_HZ as u64) as u32;
        let fade = (samples / 8).max(16);

        for n in 0..samples {
            let env = if n < fade {
                ((n as i32) * 100) / (fade as i32)
            } else if n + fade >= samples {
                (((samples - n) as i32) * 100) / (fade as i32)
            } else {
                100
            };
            let wave = (sin_q14(p1 as u16) * 3 + sin_q14(p2 as u16) * 2) / 5;
            let amp = (wave * env / 100) * gain / 100;
            pcm.push(amp.clamp(i16::MIN as i32, i16::MAX as i32) as i16);
            p1 = p1.wrapping_add(step1);
            p2 = p2.wrapping_add(step2);
        }
        // Brief inter-syllable gap.
        let gap = ((24u64 * VOICE_SAMPLE_RATE_HZ as u64) / 1000) as usize;
        pcm.resize(pcm.len() + gap, 0);
    }
    pcm
}

/// Pure-integer offline voice command template matcher using MFCC features and DTW.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct VoiceCommandDecoder {
    templates: Vec<VoiceTemplate>,
    max_distance: u64,
}

impl VoiceCommandDecoder {
    /// Builds a decoder pre-populated with acoustic templates for all four commands.
    #[allow(dead_code)]
    pub fn new_default() -> Self {
        let mut decoder = Self {
            templates: Vec::with_capacity(VoiceCommand::ALL.len()),
            max_distance: 2_200,
        };
        for &cmd in &VoiceCommand::ALL {
            let pcm = synthesize_command_pcm(cmd, 100, 100);
            let _ = decoder.enroll(cmd, &pcm);
        }
        decoder
    }

    #[allow(dead_code)]
    pub fn template_count(&self) -> usize {
        self.templates.len()
    }

    /// Registers or replaces the acoustic template for `command` from live 16 kHz PCM.
    #[allow(dead_code)]
    pub fn enroll(&mut self, command: VoiceCommand, pcm: &[i16]) -> bool {
        let frames = extract_mfcc_sequence(pcm);
        if frames.is_empty() {
            return false;
        }
        if let Some(existing) = self.templates.iter_mut().find(|t| t.command == command) {
            existing.frames = frames;
        } else {
            self.templates.push(VoiceTemplate { command, frames });
        }
        true
    }

    /// Classifies an input 16 kHz PCM utterance against enrolled templates.
    #[allow(dead_code)]
    pub fn classify(&self, pcm: &[i16]) -> Option<VoiceMatch> {
        let query = extract_mfcc_sequence(pcm);
        if query.is_empty() || self.templates.is_empty() {
            return None;
        }
        let mut best: Option<(VoiceCommand, u64)> = None;
        for tpl in &self.templates {
            let dist = dtw_distance(&query, &tpl.frames);
            if best.map_or(true, |(_, d)| dist < d) {
                best = Some((tpl.command, dist));
            }
        }
        let (command, distance) = best?;
        if distance > self.max_distance {
            return None;
        }
        let confidence_pct = (((self.max_distance.saturating_sub(distance)) * 100)
            / self.max_distance.max(1))
        .min(100) as u8;
        Some(VoiceMatch {
            command,
            phrase: command.phrase(),
            distance,
            confidence_pct,
        })
    }
}

// ============================================================================
// 5. Integrated Productivity Suite Self-Test
// ============================================================================

fn build_test_ustar(filename: &str, payload: &[u8]) -> Vec<u8> {
    let mut buf = vec![0u8; 512 + payload.len().div_ceil(512) * 512 + 1024];
    let name_bytes = filename.as_bytes();
    let nlen = name_bytes.len().min(99);
    buf[..nlen].copy_from_slice(&name_bytes[..nlen]);
    buf[100..107].copy_from_slice(b"0000644");
    let size_oct = format!("{:011o}", payload.len());
    buf[124..135].copy_from_slice(size_oct.as_bytes());
    buf[156] = b'0';
    buf[257..263].copy_from_slice(b"ustar\0");
    buf[263..265].copy_from_slice(b"00");
    buf[512..512 + payload.len()].copy_from_slice(payload);
    buf
}

fn build_test_elf64() -> Vec<u8> {
    let mut elf = vec![0u8; 64];
    elf[0..4].copy_from_slice(&[0x7F, b'E', b'L', b'F']);
    elf[4] = 2; // 64-bit
    elf[5] = 1; // little-endian
    elf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    elf[18..20].copy_from_slice(&0x3Eu16.to_le_bytes()); // x86_64
    elf[24..32].copy_from_slice(&0x0040_1000u64.to_le_bytes());
    elf[56..58].copy_from_slice(&3u16.to_le_bytes());
    elf[60..62].copy_from_slice(&12u16.to_le_bytes());
    elf
}

fn build_test_gguf() -> Vec<u8> {
    let mut g = vec![0u8; 24];
    g[0..4].copy_from_slice(b"GGUF");
    g[4..8].copy_from_slice(&3u32.to_le_bytes());
    g[8..16].copy_from_slice(&196u64.to_le_bytes());
    g[16..24].copy_from_slice(&28u64.to_le_bytes());
    g
}

fn build_test_png_header(w: u32, h: u32) -> Vec<u8> {
    let mut png = Vec::with_capacity(33);
    png.extend_from_slice(&PNG_MAGIC);
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&w.to_be_bytes());
    png.extend_from_slice(&h.to_be_bytes());
    png.push(8); // bit depth
    png.push(6); // RGBA
    png.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0]);
    png
}

fn build_test_jpeg_header(w: u16, h: u16) -> Vec<u8> {
    let mut jpg = Vec::with_capacity(20);
    jpg.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xC0]);
    jpg.extend_from_slice(&11u16.to_be_bytes());
    jpg.push(8); // precision
    jpg.extend_from_slice(&h.to_be_bytes());
    jpg.extend_from_slice(&w.to_be_bytes());
    jpg.push(3); // components
    jpg.extend_from_slice(&[1, 0x22, 0, 2, 0x11, 1]);
    jpg.extend_from_slice(&[0xFF, 0xD9]);
    jpg
}

/// Runs end-to-end verification across PDF 1.4, Quick Look, BMP/XOR-RLE screen recording,
/// and offline MFCC/DTW voice command classification.
#[allow(dead_code)]
pub fn productivity_selftest() -> bool {
    // 1. PDF 1.4 writer/parser round-trip & malformed rejection.
    let mut doc = PdfDocument::new("WMOS Field Report (Draft)", "WMOS Kernel");
    doc.add_a4_page(vec![
        String::from("Hello PDF 1.4 from WMOS"),
        String::from("Escaped chars: (parens) and \\backslash\\"),
    ]);
    doc.add_letter_page(vec![String::from("Page two summary line")]);
    let pdf_bytes = encode_pdf14(&doc);
    let Ok(parsed) = parse_pdf14(&pdf_bytes) else {
        return false;
    };
    if parsed.major_version != 1
        || parsed.minor_version != 4
        || parsed.page_count != 2
        || parsed.title.as_deref() != Some("WMOS Field Report (Draft)")
        || parsed.text_lines.len() != 3
        || parsed.text_lines[0] != "Hello PDF 1.4 from WMOS"
        || parsed.text_lines[1] != "Escaped chars: (parens) and \\backslash\\"
        || parsed.text_lines[2] != "Page two summary line"
        || parsed.xref_entries.len() < 8
    {
        return false;
    }
    // Negative tests: truncated, bad magic, corrupted xref offset, missing %%EOF.
    if parse_pdf14(&pdf_bytes[..pdf_bytes.len() / 2]).is_ok()
        || parse_pdf14(b"NOT-A-PDF-HEADER-AT-ALL").is_ok()
        || parse_pdf14(&pdf_bytes[..pdf_bytes.len() - 6]).is_ok()
    {
        return false;
    }
    let mut bad_xref = pdf_bytes.clone();
    if let Some(off) = find_bytes(&bad_xref, b"00000 n ") {
        if off >= 12 {
            bad_xref[off - 2] = if bad_xref[off - 2] == b'9' { b'8' } else { b'9' };
        }
    }
    if parse_pdf14(&bad_xref).is_ok() {
        return false;
    }

    // 2. Quick Look universal format detection across all 11 supported formats.
    let ql_cases: &[(QuickLookFormat, &str, Vec<u8>)] = &[
        (QuickLookFormat::Pdf, "report.pdf", pdf_bytes.clone()),
        (
            QuickLookFormat::Markdown,
            "README.md",
            b"# WMOS Guide\n\nBody text with **bold**.\n".to_vec(),
        ),
        (
            QuickLookFormat::Json,
            "config.json",
            br#"{"name":"wmos","version":50,"ready":true}"#.to_vec(),
        ),
        (
            QuickLookFormat::Csv,
            "metrics.csv",
            b"app,ram_mib,fps\ndocs,48,60\nsheets,64,60\n".to_vec(),
        ),
        (
            QuickLookFormat::Png,
            "shot.png",
            build_test_png_header(1920, 1080),
        ),
        (
            QuickLookFormat::Jpeg,
            "photo.jpg",
            build_test_jpeg_header(1280, 720),
        ),
        (
            QuickLookFormat::Svg,
            "icon.svg",
            br#"<svg width="64" height="64"><rect x="4" y="4" width="56" height="56"/><circle cx="32" cy="32" r="12"/></svg>"#.to_vec(),
        ),
        (QuickLookFormat::Elf64, "app.elf", build_test_elf64()),
        (QuickLookFormat::Gguf, "model.gguf", build_test_gguf()),
        (
            QuickLookFormat::Ustar,
            "bundle.tar",
            build_test_ustar("hello.txt", b"archive payload"),
        ),
        (
            QuickLookFormat::PlainText,
            "notes.txt",
            b"First note line\nSecond note line\n".to_vec(),
        ),
    ];
    for (expected_fmt, name, bytes) in ql_cases {
        let card = quick_look_probe(name, bytes);
        if card.format != *expected_fmt
            || card.format_label != expected_fmt.label()
            || card.size_bytes != bytes.len()
            || card.metadata_summary.is_empty()
        {
            return false;
        }
    }
    let md_card = quick_look_probe("README.md", b"# WMOS Guide\nLine 2\n");
    if md_card.title != "WMOS Guide" || md_card.preview_lines.is_empty() {
        return false;
    }

    // 3. Lossless 24-bit BMP capture & XOR+RLE multi-frame screen recording (>70% savings).
    let (w, h) = (64usize, 32usize);
    let mut frames = Vec::with_capacity(4);
    let mut base = vec![0x001E_293Bu32; w * h];
    // Draw a solid taskbar strip at bottom.
    for y in (h - 4)..h {
        for x in 0..w {
            base[y * w + x] = 0x0033_4155;
        }
    }
    frames.push(base);
    for step in 1..4usize {
        let mut next = frames[step - 1].clone();
        // Incremental cursor/window patch covering <5% of pixels.
        let bx = step * 8;
        let by = 6;
        for y in by..(by + 6) {
            for x in bx..(bx + 8) {
                next[y * w + x] = 0x00E2_E8F0 ^ ((x as u32) << 4) ^ (step as u32);
            }
        }
        frames.push(next);
    }

    let bmp = encode_bmp24(&frames[0], w, h);
    if !bmp.starts_with(b"BM") {
        return false;
    }
    let Ok((bw, bh, decoded_bmp)) = decode_bmp24(&bmp) else {
        return false;
    };
    if bw != w || bh != h || decoded_bmp != frames[0] {
        return false;
    }

    let mut recorder = ScreenRecorder::new(w, h);
    for frame in &frames {
        if recorder.record_frame(frame).is_err() {
            return false;
        }
    }
    if recorder.frame_count() != frames.len() || recorder.compression_savings_pct() <= 70 {
        return false;
    }
    for (idx, expected) in frames.iter().enumerate() {
        let Ok(replayed) = recorder.replay_frame(idx) else {
            return false;
        };
        if replayed != *expected {
            return false;
        }
        if idx > 0 && recorder.frame_savings_pct(idx) <= 70 {
            return false;
        }
    }

    // 4. Offline MFCC + DTW voice command decoder (tempo/gain invariance + silence reject).
    let decoder = VoiceCommandDecoder::new_default();
    if decoder.template_count() != VoiceCommand::ALL.len() {
        return false;
    }
    let silence = vec![0i16; VOICE_FRAME_LEN * 8];
    if decoder.classify(&silence).is_some() {
        return false;
    }
    for &cmd in &VoiceCommand::ALL {
        let warped = synthesize_command_pcm(cmd, 85, 70);
        let Some(matched) = decoder.classify(&warped) else {
            return false;
        };
        if matched.command != cmd || matched.phrase != cmd.phrase() {
            return false;
        }
    }
    // Verify distinct acoustic patterns yield strictly smaller intra-class DTW distance.
    let a = extract_mfcc_sequence(&synthesize_command_pcm(VoiceCommand::HeyWmos, 100, 100));
    let a_fast = extract_mfcc_sequence(&synthesize_command_pcm(VoiceCommand::HeyWmos, 120, 80));
    let b = extract_mfcc_sequence(&synthesize_command_pcm(VoiceCommand::TakeScreenshot, 100, 100));
    if a.is_empty() || a_fast.is_empty() || b.is_empty() {
        return false;
    }
    if dtw_distance(&a, &a_fast) >= dtw_distance(&a, &b) {
        return false;
    }

    true
}

// ============================================================================
// v92.0.0 Keynote Slideshow, Preview PDF Annotator & Freeform Infinite Board
// ============================================================================

/// Built-in visual theme templates for Keynote presentations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum SlideTheme {
    KeynoteMidnight,
    EditorialPaper,
    AuroraGlass,
    SolarMinimal,
}

impl SlideTheme {
    pub const fn label(self) -> &'static str {
        match self {
            Self::KeynoteMidnight => "Midnight",
            Self::EditorialPaper => "Editorial",
            Self::AuroraGlass => "Aurora",
            Self::SolarMinimal => "Solar",
        }
    }

    pub const fn bg_colors(self) -> (crate::gfx::color::Color, crate::gfx::color::Color) {
        use crate::gfx::color::Color;
        match self {
            Self::KeynoteMidnight => (Color::rgb(12, 18, 36), Color::rgb(28, 36, 68)),
            Self::EditorialPaper => (Color::rgb(250, 248, 244), Color::rgb(238, 232, 222)),
            Self::AuroraGlass => (Color::rgb(14, 34, 54), Color::rgb(24, 68, 78)),
            Self::SolarMinimal => (Color::rgb(255, 250, 238), Color::rgb(252, 232, 198)),
        }
    }

    pub const fn text_colors(self) -> (crate::gfx::color::Color, crate::gfx::color::Color) {
        use crate::gfx::color::Color;
        match self {
            Self::KeynoteMidnight | Self::AuroraGlass => {
                (Color::rgb(248, 250, 252), Color::rgb(186, 204, 228))
            }
            Self::EditorialPaper | Self::SolarMinimal => {
                (Color::rgb(24, 24, 27), Color::rgb(82, 82, 91))
            }
        }
    }

    pub const fn accent_color(self) -> crate::gfx::color::Color {
        use crate::gfx::color::Color;
        match self {
            Self::KeynoteMidnight => Color::rgb(56, 189, 248),
            Self::EditorialPaper => Color::rgb(190, 24, 93),
            Self::AuroraGlass => Color::rgb(52, 211, 153),
            Self::SolarMinimal => Color::rgb(217, 119, 6),
        }
    }
}

/// Single slide inside a [`KeynoteDeck`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeynoteSlide {
    pub title: String,
    pub subtitle: String,
    pub bullets: Vec<String>,
    pub speaker_notes: String,
    pub theme: SlideTheme,
}

impl KeynoteSlide {
    pub fn new(title: &str, subtitle: &str, theme: SlideTheme) -> Self {
        Self {
            title: String::from(title.trim()),
            subtitle: String::from(subtitle.trim()),
            bullets: Vec::new(),
            speaker_notes: String::new(),
            theme,
        }
    }
}

/// Multi-slide Keynote presentation deck with theme templates and presenter fullscreen toggle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeynoteDeck {
    pub title: String,
    pub slides: Vec<KeynoteSlide>,
    pub current_index: usize,
    pub presenter_fullscreen: bool,
}

impl KeynoteDeck {
    pub fn new(title: &str) -> Self {
        Self {
            title: String::from(title.trim()),
            slides: Vec::new(),
            current_index: 0,
            presenter_fullscreen: false,
        }
    }

    pub fn add_slide(&mut self, slide: KeynoteSlide) -> usize {
        self.slides.push(slide);
        self.slides.len() - 1
    }

    pub fn current_slide(&self) -> Option<&KeynoteSlide> {
        self.slides.get(self.current_index)
    }

    pub fn next_slide(&mut self) -> bool {
        if self.current_index + 1 < self.slides.len() {
            self.current_index += 1;
            true
        } else {
            false
        }
    }

    pub fn prev_slide(&mut self) -> bool {
        if self.current_index > 0 {
            self.current_index -= 1;
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn goto_slide(&mut self, idx: usize) -> bool {
        if idx < self.slides.len() {
            self.current_index = idx;
            true
        } else {
            false
        }
    }

    pub fn toggle_presenter_fullscreen(&mut self) -> bool {
        self.presenter_fullscreen = !self.presenter_fullscreen;
        self.presenter_fullscreen
    }

    #[allow(dead_code)]
    pub fn apply_theme_all(&mut self, theme: SlideTheme) {
        for s in &mut self.slides {
            s.theme = theme;
        }
    }

    /// Renders the active slide canvas with themed gradient, bullets, and footer indicator.
    pub fn draw_slide_stage(
        &self,
        fb: &mut crate::gfx::fb::Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        _pal: crate::gfx::color::ThemePalette,
    ) {
        let Some(slide) = self.current_slide() else {
            return;
        };
        if w < 140 || h < 100 {
            return;
        }
        let (top, bot) = slide.theme.bg_colors();
        let (fg, muted) = slide.theme.text_colors();
        let accent = slide.theme.accent_color();
        fb.fill_gradient_v_region(x, y, w, h, h, top, bot);
        fb.draw_rounded_rect_outline_alpha(x, y, w, h, if self.presenter_fullscreen { 0 } else { 10 }, accent, 180);
        fb.fill_rounded_rect_alpha(x + 20, y + 18, 48, 4, 2, accent, 240);
        fb.draw_str_clipped(x + 20, y + 30, w.saturating_sub(40), &slide.title, fg, None);
        if !slide.subtitle.is_empty() {
            fb.draw_str_clipped(x + 20, y + 50, w.saturating_sub(40), &slide.subtitle, muted, None);
        }
        let mut by = y + 78;
        for b in &slide.bullets {
            if by + 18 > y + h.saturating_sub(26) {
                break;
            }
            fb.draw_circle_aa_alpha(((x + 26) as isize) * 2, ((by + 6) as isize) * 2, 5, accent, 240);
            fb.draw_str_clipped(x + 38, by, w.saturating_sub(54), b, fg, None);
            by += 22;
        }
        let counter = format!(
            "{} / {}  [{}]",
            self.current_index + 1,
            self.slides.len(),
            slide.theme.label()
        );
        fb.draw_str_clipped(
            x + 20,
            (y + h).saturating_sub(20),
            w.saturating_sub(40),
            &counter,
            muted,
            None,
        );
    }
}

/// Preview PDF highlight marker colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PdfHighlightColor {
    Yellow,
    Green,
    Pink,
}

impl PdfHighlightColor {
    pub const fn code(self) -> &'static str {
        match self {
            Self::Yellow => "Y",
            Self::Green => "G",
            Self::Pink => "P",
        }
    }

    pub fn from_code(raw: &str) -> Option<Self> {
        match raw.trim() {
            "Y" | "y" | "yellow" => Some(Self::Yellow),
            "G" | "g" | "green" => Some(Self::Green),
            "P" | "p" | "pink" => Some(Self::Pink),
            _ => None,
        }
    }

    pub const fn to_color(self) -> crate::gfx::color::Color {
        use crate::gfx::color::Color;
        match self {
            Self::Yellow => Color::rgb(250, 204, 21),
            Self::Green => Color::rgb(74, 222, 128),
            Self::Pink => Color::rgb(244, 114, 182),
        }
    }
}

/// A highlighted character span on a PDF page line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfHighlightSpan {
    pub page: usize,
    pub line: usize,
    pub start_col: usize,
    pub end_col: usize,
    pub color: PdfHighlightColor,
}

/// A vector signature polyline stamped onto a PDF page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfSignatureStroke {
    pub page: usize,
    pub points: Vec<(i32, i32)>,
    pub color_rgb: u32,
}

/// Sidebar thumbnail metadata for a PDF page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PdfThumbnailMeta {
    pub page_index: usize,
    pub width_pt: u32,
    pub height_pt: u32,
    pub line_count: usize,
    pub annotation_count: usize,
}

/// Preview PDF annotator supporting thumbnail metadata, yellow/green/pink highlights,
/// vector signature strokes, and lossless serialize/deserialize persistence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PdfAnnotator {
    pub doc_title: String,
    pub pages: Vec<PdfPage>,
    pub highlights: Vec<PdfHighlightSpan>,
    pub signatures: Vec<PdfSignatureStroke>,
}

impl PdfAnnotator {
    /// Builds an annotator wrapping a [`PdfDocument`].
    pub fn from_document(doc: &PdfDocument) -> Self {
        Self {
            doc_title: doc.title.clone(),
            pages: doc.pages.clone(),
            highlights: Vec::new(),
            signatures: Vec::new(),
        }
    }

    pub fn add_highlight(
        &mut self,
        page: usize,
        line: usize,
        start_col: usize,
        end_col: usize,
        color: PdfHighlightColor,
    ) -> usize {
        let (s, e) = if start_col <= end_col {
            (start_col, end_col)
        } else {
            (end_col, start_col)
        };
        self.highlights.push(PdfHighlightSpan {
            page,
            line,
            start_col: s,
            end_col: e,
            color,
        });
        self.highlights.len() - 1
    }

    pub fn add_signature_stroke(
        &mut self,
        page: usize,
        points: Vec<(i32, i32)>,
        color_rgb: u32,
    ) -> usize {
        self.signatures.push(PdfSignatureStroke {
            page,
            points,
            color_rgb: color_rgb & 0x00FF_FFFF,
        });
        self.signatures.len() - 1
    }

    #[allow(dead_code)]
    pub fn remove_highlight(&mut self, index: usize) -> bool {
        if index < self.highlights.len() {
            self.highlights.remove(index);
            true
        } else {
            false
        }
    }

    #[allow(dead_code)]
    pub fn clear_page_signatures(&mut self, page: usize) {
        self.signatures.retain(|s| s.page != page);
    }

    /// Generates thumbnail sidebar metadata for all pages including annotation counts.
    pub fn thumbnails(&self) -> Vec<PdfThumbnailMeta> {
        self.pages
            .iter()
            .enumerate()
            .map(|(idx, page)| {
                let hl = self.highlights.iter().filter(|h| h.page == idx).count();
                let sg = self.signatures.iter().filter(|s| s.page == idx).count();
                PdfThumbnailMeta {
                    page_index: idx,
                    width_pt: page.width_pt,
                    height_pt: page.height_pt,
                    line_count: page.lines.len(),
                    annotation_count: hl + sg,
                }
            })
            .collect()
    }

    /// Serializes all highlights and vector signatures to a compact line-oriented text format.
    pub fn serialize_annotations(&self) -> String {
        let mut out = String::from("WMOS_PDF_ANNOT_V1\n");
        for hl in &self.highlights {
            out.push_str(&format!(
                "HL|{}|{}|{}|{}|{}\n",
                hl.page,
                hl.line,
                hl.start_col,
                hl.end_col,
                hl.color.code()
            ));
        }
        for sig in &self.signatures {
            out.push_str(&format!("SIG|{}|{:06X}|", sig.page, sig.color_rgb & 0x00FF_FFFF));
            for (i, &(px, py)) in sig.points.iter().enumerate() {
                if i > 0 {
                    out.push(';');
                }
                out.push_str(&format!("{},{}", px, py));
            }
            out.push('\n');
        }
        out
    }

    /// Replaces annotations from a payload produced by [`Self::serialize_annotations`].
    /// Returns the total count of loaded annotation records.
    pub fn deserialize_annotations(&mut self, data: &str) -> Result<usize, &'static str> {
        let mut lines = data.lines();
        let header = lines.next().ok_or("empty_annotations")?.trim();
        if header != "WMOS_PDF_ANNOT_V1" {
            return Err("invalid_header");
        }
        let mut hls = Vec::new();
        let mut sigs = Vec::new();
        for raw in lines {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("HL|") {
                let parts: Vec<&str> = rest.split('|').collect();
                if parts.len() != 5 {
                    return Err("bad_highlight_record");
                }
                let page = parts[0].parse::<usize>().map_err(|_| "bad_page")?;
                let ln = parts[1].parse::<usize>().map_err(|_| "bad_line")?;
                let s = parts[2].parse::<usize>().map_err(|_| "bad_col")?;
                let e = parts[3].parse::<usize>().map_err(|_| "bad_col")?;
                let color = PdfHighlightColor::from_code(parts[4]).ok_or("bad_color")?;
                hls.push(PdfHighlightSpan {
                    page,
                    line: ln,
                    start_col: s,
                    end_col: e,
                    color,
                });
            } else if let Some(rest) = line.strip_prefix("SIG|") {
                let parts: Vec<&str> = rest.split('|').collect();
                if parts.len() != 3 {
                    return Err("bad_sig_record");
                }
                let page = parts[0].parse::<usize>().map_err(|_| "bad_page")?;
                let color_rgb = u32::from_str_radix(parts[1], 16).map_err(|_| "bad_color")?;
                let mut pts = Vec::new();
                if !parts[2].is_empty() {
                    for pair in parts[2].split(';') {
                        let (xs, ys) = pair.split_once(',').ok_or("bad_point")?;
                        let px = xs.parse::<i32>().map_err(|_| "bad_coord")?;
                        let py = ys.parse::<i32>().map_err(|_| "bad_coord")?;
                        pts.push((px, py));
                    }
                }
                sigs.push(PdfSignatureStroke {
                    page,
                    points: pts,
                    color_rgb: color_rgb & 0x00FF_FFFF,
                });
            } else {
                return Err("unknown_record");
            }
        }
        let total = hls.len() + sigs.len();
        self.highlights = hls;
        self.signatures = sigs;
        Ok(total)
    }

    /// Renders thumbnail sidebar + active PDF page + highlight overlays + vector signatures.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_annotator_view(
        &self,
        fb: &mut crate::gfx::fb::Framebuffer,
        x: usize,
        y: usize,
        w: usize,
        h: usize,
        active_page: usize,
        pal: crate::gfx::color::ThemePalette,
    ) {
        use crate::gfx::color::Color;
        if w < 180 || h < 120 {
            return;
        }
        let sidebar_w = 64usize;
        fb.fill_rounded_rect_alpha(x, y, sidebar_w, h, 8, pal.surface_alt, 230);
        for meta in self.thumbnails().iter().take(6) {
            let ty = y + 8 + meta.page_index * 48;
            if ty + 40 > y + h {
                break;
            }
            let selected = meta.page_index == active_page;
            fb.fill_rounded_rect_alpha(
                x + 8,
                ty,
                sidebar_w - 16,
                40,
                4,
                Color::rgb(255, 255, 255),
                245,
            );
            fb.draw_rounded_rect_outline_alpha(
                x + 8,
                ty,
                sidebar_w - 16,
                40,
                4,
                if selected { pal.accent } else { pal.win_border },
                240,
            );
            let tag = format!("P{}", meta.page_index + 1);
            fb.draw_str_centered(x + 8, ty + 12, sidebar_w - 16, &tag, Color::rgb(30, 41, 59), None);
        }

        let px = x + sidebar_w + 10;
        let pw = w.saturating_sub(sidebar_w + 10);
        fb.fill_rounded_rect_alpha(px, y, pw, h, 8, Color::rgb(252, 252, 250), 255);
        fb.draw_rounded_rect_outline_alpha(px, y, pw, h, 8, pal.win_border, 190);

        if let Some(page) = self.pages.get(active_page) {
            for hl in self.highlights.iter().filter(|h| h.page == active_page) {
                let hy = y + 16 + hl.line * 18;
                let hx = px + 14 + hl.start_col * 8;
                let hw = (hl.end_col.saturating_sub(hl.start_col).max(1)) * 8;
                if hy + 14 <= y + h && hx < px + pw {
                    fb.fill_rect_alpha(
                        hx,
                        hy,
                        hw.min((px + pw).saturating_sub(hx)),
                        14,
                        hl.color.to_color(),
                        115,
                    );
                }
            }
            for (li, line) in page.lines.iter().enumerate() {
                let ly = y + 16 + li * 18;
                if ly + 16 > y + h {
                    break;
                }
                fb.draw_str_clipped(px + 14, ly, pw.saturating_sub(28), line, Color::rgb(24, 24, 27), None);
            }
            for sig in self.signatures.iter().filter(|s| s.page == active_page) {
                let col = Color::rgb(
                    ((sig.color_rgb >> 16) & 0xFF) as u8,
                    ((sig.color_rgb >> 8) & 0xFF) as u8,
                    (sig.color_rgb & 0xFF) as u8,
                );
                for seg in sig.points.windows(2) {
                    let x0 = (px as i64) + (seg[0].0 as i64);
                    let y0 = (y as i64) + (seg[0].1 as i64);
                    let x1 = (px as i64) + (seg[1].0 as i64);
                    let y1 = (y as i64) + (seg[1].1 as i64);
                    fb.draw_line_aa(x0, y0, x1, y1, 14, col, 245);
                }
            }
        }
    }
}

/// Content variants placed onto a [`FreeformBoard`] infinite canvas.
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum FreeformItemKind {
    StickyNote { color_rgb: u32, text: String },
    ShapeRect { fill_rgb: u32, label: String },
    ShapeEllipse { fill_rgb: u32, label: String },
    ArrowConnector { to_x: i32, to_y: i32, color_rgb: u32 },
}

/// A single positioned item on the Freeform infinite board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreeformItem {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub kind: FreeformItemKind,
}

/// Pan/zoom dot-grid infinite whiteboard (`无边记`) holding sticky notes, shapes, and arrows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FreeformBoard {
    pub cam_x: i32,
    pub cam_y: i32,
    /// Zoom percentage clamped to `25..=400`.
    pub zoom_pct: i32,
    pub items: Vec<FreeformItem>,
    pub selected_id: Option<u32>,
    next_id: u32,
}

impl Default for FreeformBoard {
    fn default() -> Self {
        Self::new()
    }
}

impl FreeformBoard {
    pub fn new() -> Self {
        Self {
            cam_x: 0,
            cam_y: 0,
            zoom_pct: 100,
            items: Vec::new(),
            selected_id: None,
            next_id: 1,
        }
    }

    pub fn add_sticky(&mut self, x: i32, y: i32, w: i32, h: i32, color_rgb: u32, text: &str) -> u32 {
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        self.items.push(FreeformItem {
            id,
            x,
            y,
            w: w.max(24),
            h: h.max(24),
            kind: FreeformItemKind::StickyNote {
                color_rgb: color_rgb & 0x00FF_FFFF,
                text: String::from(text),
            },
        });
        id
    }

    pub fn add_rect(&mut self, x: i32, y: i32, w: i32, h: i32, fill_rgb: u32, label: &str) -> u32 {
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        self.items.push(FreeformItem {
            id,
            x,
            y,
            w: w.max(16),
            h: h.max(16),
            kind: FreeformItemKind::ShapeRect {
                fill_rgb: fill_rgb & 0x00FF_FFFF,
                label: String::from(label),
            },
        });
        id
    }

    #[allow(dead_code)]
    pub fn add_ellipse(&mut self, x: i32, y: i32, w: i32, h: i32, fill_rgb: u32, label: &str) -> u32 {
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        self.items.push(FreeformItem {
            id,
            x,
            y,
            w: w.max(16),
            h: h.max(16),
            kind: FreeformItemKind::ShapeEllipse {
                fill_rgb: fill_rgb & 0x00FF_FFFF,
                label: String::from(label),
            },
        });
        id
    }

    pub fn add_arrow(&mut self, from_x: i32, from_y: i32, to_x: i32, to_y: i32, color_rgb: u32) -> u32 {
        let id = self.next_id.max(1);
        self.next_id = id.saturating_add(1);
        self.items.push(FreeformItem {
            id,
            x: from_x,
            y: from_y,
            w: (to_x - from_x).abs().max(8),
            h: (to_y - from_y).abs().max(8),
            kind: FreeformItemKind::ArrowConnector {
                to_x,
                to_y,
                color_rgb: color_rgb & 0x00FF_FFFF,
            },
        });
        id
    }

    pub fn pan(&mut self, dx: i32, dy: i32) {
        self.cam_x = self.cam_x.saturating_add(dx);
        self.cam_y = self.cam_y.saturating_add(dy);
    }

    pub fn set_zoom(&mut self, pct: i32) {
        self.zoom_pct = pct.clamp(25, 400);
    }

    /// Maps a world coordinate to screen coordinates inside viewport anchored at `(vx, vy)`.
    pub fn world_to_screen(&self, wx: i32, wy: i32, vx: i32, vy: i32) -> (i32, i32) {
        let z = self.zoom_pct.clamp(25, 400) as i64;
        let sx = (vx as i64) + (((wx as i64) - (self.cam_x as i64)) * z) / 100;
        let sy = (vy as i64) + (((wy as i64) - (self.cam_y as i64)) * z) / 100;
        (sx as i32, sy as i32)
    }

    /// Maps a screen coordinate back into infinite-board world coordinates.
    pub fn screen_to_world(&self, sx: i32, sy: i32, vx: i32, vy: i32) -> (i32, i32) {
        let z = self.zoom_pct.clamp(25, 400) as i64;
        let wx = (self.cam_x as i64) + (((sx as i64) - (vx as i64)) * 100) / z;
        let wy = (self.cam_y as i64) + (((sy as i64) - (vy as i64)) * 100) / z;
        (wx as i32, wy as i32)
    }

    /// Hit-tests items top-to-bottom at screen coordinate `(sx, sy)` inside viewport `(vx, vy)`.
    pub fn hit_test(&self, sx: i32, sy: i32, vx: i32, vy: i32) -> Option<u32> {
        let (wx, wy) = self.screen_to_world(sx, sy, vx, vy);
        for item in self.items.iter().rev() {
            match item.kind {
                FreeformItemKind::ArrowConnector { to_x, to_y, .. } => {
                    let min_x = item.x.min(to_x) - 6;
                    let max_x = item.x.max(to_x) + 6;
                    let min_y = item.y.min(to_y) - 6;
                    let max_y = item.y.max(to_y) + 6;
                    if wx >= min_x && wx <= max_x && wy >= min_y && wy <= max_y {
                        return Some(item.id);
                    }
                }
                _ => {
                    if wx >= item.x
                        && wx <= item.x.saturating_add(item.w)
                        && wy >= item.y
                        && wy <= item.y.saturating_add(item.h)
                    {
                        return Some(item.id);
                    }
                }
            }
        }
        None
    }

    /// Renders the clipped dot-grid background and transformed board elements.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_board(
        &self,
        fb: &mut crate::gfx::fb::Framebuffer,
        vx: usize,
        vy: usize,
        vw: usize,
        vh: usize,
        pal: crate::gfx::color::ThemePalette,
    ) {
        use crate::gfx::color::Color;
        if vw < 80 || vh < 60 {
            return;
        }
        let is_light = pal.win_bg.r > 180;
        let bg = if is_light {
            Color::rgb(248, 250, 252)
        } else {
            Color::rgb(20, 24, 32)
        };
        let dot_col = if is_light {
            Color::rgb(203, 213, 225)
        } else {
            Color::rgb(51, 65, 85)
        };
        fb.fill_rect(vx, vy, vw, vh, bg);

        let step = ((24 * self.zoom_pct.clamp(25, 400)) / 100).max(8) as usize;
        let off_x = ((-self.cam_x * self.zoom_pct) / 100).rem_euclid(step as i32) as usize;
        let off_y = ((-self.cam_y * self.zoom_pct) / 100).rem_euclid(step as i32) as usize;
        let mut gy = vy + off_y;
        while gy < vy + vh {
            let mut gx = vx + off_x;
            while gx < vx + vw {
                fb.put_pixel(gx, gy, dot_col);
                gx += step;
            }
            gy += step;
        }

        let z = self.zoom_pct.clamp(25, 400);
        let right = (vx + vw) as i32;
        let bottom = (vy + vh) as i32;

        for item in &self.items {
            let (sx, sy) = self.world_to_screen(item.x, item.y, vx as i32, vy as i32);
            let sw = ((item.w as i64 * z as i64) / 100).max(4) as i32;
            let sh = ((item.h as i64 * z as i64) / 100).max(4) as i32;
            let selected = self.selected_id == Some(item.id);
            let rgb = |v: u32| Color::rgb(((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8);

            match &item.kind {
                FreeformItemKind::StickyNote { color_rgb, text } => {
                    if sx + sw < vx as i32 || sx >= right || sy + sh < vy as i32 || sy >= bottom {
                        continue;
                    }
                    let cx0 = sx.max(vx as i32) as usize;
                    let cy0 = sy.max(vy as i32) as usize;
                    let cx1 = (sx + sw).min(right) as usize;
                    let cy1 = (sy + sh).min(bottom) as usize;
                    let cw = cx1.saturating_sub(cx0);
                    let ch = cy1.saturating_sub(cy0);
                    if cw > 2 && ch > 2 {
                        fb.fill_rounded_rect_alpha(cx0, cy0, cw, ch, 6, rgb(*color_rgb), 240);
                        fb.draw_rounded_rect_outline_alpha(
                            cx0,
                            cy0,
                            cw,
                            ch,
                            6,
                            if selected { pal.accent } else { Color::rgb(120, 100, 40) },
                            220,
                        );
                        fb.draw_str_clipped(cx0 + 6, cy0 + 8, cw.saturating_sub(12), text, Color::rgb(24, 24, 27), None);
                    }
                }
                FreeformItemKind::ShapeRect { fill_rgb, label } => {
                    if sx + sw < vx as i32 || sx >= right || sy + sh < vy as i32 || sy >= bottom {
                        continue;
                    }
                    let cx0 = sx.max(vx as i32) as usize;
                    let cy0 = sy.max(vy as i32) as usize;
                    let cx1 = (sx + sw).min(right) as usize;
                    let cy1 = (sy + sh).min(bottom) as usize;
                    let cw = cx1.saturating_sub(cx0);
                    let ch = cy1.saturating_sub(cy0);
                    if cw > 2 && ch > 2 {
                        fb.fill_rounded_rect_alpha(cx0, cy0, cw, ch, 8, rgb(*fill_rgb), 220);
                        if selected {
                            fb.draw_rounded_rect_outline_alpha(cx0, cy0, cw, ch, 8, pal.accent, 255);
                        }
                        if !label.is_empty() {
                            fb.draw_str_centered(cx0, cy0 + ch / 2 - 6, cw, label, Color::rgb(255, 255, 255), None);
                        }
                    }
                }
                FreeformItemKind::ShapeEllipse { fill_rgb, label } => {
                    let cx = sx + sw / 2;
                    let cy = sy + sh / 2;
                    if cx >= vx as i32 && cx < right && cy >= vy as i32 && cy < bottom {
                        fb.fill_ellipse_aa(
                            (cx as i64) * 16,
                            (cy as i64) * 16,
                            ((sw / 2).max(2) as i64) * 16,
                            ((sh / 2).max(2) as i64) * 16,
                            rgb(*fill_rgb),
                            225,
                        );
                        if !label.is_empty() {
                            let lx = (cx - sw / 2).max(vx as i32) as usize;
                            fb.draw_str_centered(lx, (cy - 6).max(vy as i32) as usize, sw as usize, label, Color::rgb(255, 255, 255), None);
                        }
                    }
                }
                FreeformItemKind::ArrowConnector { to_x, to_y, color_rgb } => {
                    let (ex, ey) = self.world_to_screen(*to_x, *to_y, vx as i32, vy as i32);
                    let x0 = sx.clamp(vx as i32, right - 1) as i64;
                    let y0 = sy.clamp(vy as i32, bottom - 1) as i64;
                    let x1 = ex.clamp(vx as i32, right - 1) as i64;
                    let y1 = ey.clamp(vy as i32, bottom - 1) as i64;
                    fb.draw_line_aa(x0, y0, x1, y1, 18, rgb(*color_rgb), 235);
                    fb.draw_circle_aa_alpha((x1 as isize) * 2, (y1 as isize) * 2, 7, rgb(*color_rgb), 245);
                }
            }
        }
    }
}
