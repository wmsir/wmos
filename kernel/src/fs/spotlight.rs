//! Instant Full-Text & Metadata Search Indexer (macOS Spotlight / Windows Everything / HarmonyOS Celia).
//!
//! Pure `#![no_std]`, zero-float inverted search engine supporting ASCII case-folded
//! words, hyphen-compound normalization (e.g. `Wi-Fi` -> `wifi`), and CJK unigram + bigram
//! tokenization, backed by a `BTreeMap<String, Vec<(usize, u16)>>` posting index and a
//! deterministic pure-integer relevance ranker.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Reverse;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::sync::{self, RwSpinLock};
use crate::fs;
use crate::pkg;

const MAX_INDEXED_CONTENT_BYTES: usize = 32 * 1024;
const MAX_PREVIEW_BYTES: usize = 4096;
const MAX_SNIPPET_CHARS: usize = 96;
const MAX_PREFIX_EXPANSIONS: usize = 24;

// Pure-integer relevance weights.
const SCORE_TITLE_PREFIX_BOOST: u32 = 500;
const SCORE_TITLE_EXACT_BONUS: u32 = 250;
const SCORE_TITLE_SUBSTR_BOOST: u32 = 200;
const SCORE_PATH_SUBSTR_BOOST: u32 = 80;
const SCORE_EXACT_TOKEN_MATCH: u32 = 100;
const SCORE_TITLE_TOKEN_BONUS: u32 = 60;
const SCORE_PREFIX_TOKEN_MATCH: u32 = 45;
const SCORE_BODY_PHRASE_BONUS: u32 = 75;
const SCORE_ALL_TERMS_BONUS: u32 = 120;
const SCORE_TF_STEP: u32 = 12;
const SCORE_TF_CAP: u16 = 20;

/// Coarse document classification controlling category label and ranking weight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum DocCategory {
    App,
    Document,
    Code,
    Setting,
    Media,
    Binary,
    File,
}

impl DocCategory {
    /// Returns the default human-readable category label.
    #[allow(dead_code)]
    pub const fn label(self) -> &'static str {
        match self {
            Self::App => "App",
            Self::Document => "Document",
            Self::Code => "Code",
            Self::Setting => "Setting",
            Self::Media => "Media",
            Self::Binary => "Binary",
            Self::File => "File",
        }
    }

    /// Returns the pure-integer category priority weight used during ranking.
    #[allow(dead_code)]
    pub const fn weight(self) -> u32 {
        match self {
            Self::App => 45,
            Self::Document => 30,
            Self::Code => 25,
            Self::Setting => 20,
            Self::Media => 15,
            Self::Binary => 10,
            Self::File => 10,
        }
    }

    /// Infers a [`DocCategory`] from a normalized path and file extension.
    #[allow(dead_code)]
    pub fn from_path(path: &str) -> Self {
        let trimmed = path.trim_start_matches('/');
        if trimmed.starts_with("Applications/")
            || trimmed.ends_with(".app")
            || trimmed.ends_with(".desktop")
        {
            return Self::App;
        }
        if trimmed.starts_with("etc/") {
            return Self::Setting;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.ends_with(".c")
            || lower.ends_with(".h")
            || lower.ends_with(".rs")
            || lower.ends_with(".js")
            || lower.ends_with(".ts")
            || lower.ends_with(".py")
            || lower.ends_with(".sh")
            || lower.ends_with("/makefile")
            || lower == "makefile"
        {
            return Self::Code;
        }
        if lower.ends_with(".conf")
            || lower.ends_with(".cfg")
            || lower.ends_with(".ini")
            || lower.ends_with(".plist")
        {
            return Self::Setting;
        }
        if lower.ends_with(".txt")
            || lower.ends_with(".md")
            || lower.ends_with(".json")
            || lower.ends_with(".toml")
            || lower.ends_with(".xml")
            || lower.ends_with(".html")
            || lower.ends_with(".css")
            || lower.ends_with(".log")
            || lower.ends_with(".csv")
        {
            return Self::Document;
        }
        if is_media_extension(&lower) {
            return Self::Media;
        }
        if is_binary_extension(&lower) {
            return Self::Binary;
        }
        Self::File
    }
}

/// A single ranked search result returned by [`SpotlightIndex::search`] or [`search`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub struct SearchHit {
    pub path: String,
    pub title: String,
    pub category: String,
    pub score: u32,
    pub snippet: String,
}

/// Summary telemetry for a [`SpotlightIndex`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub struct SpotlightStats {
    pub doc_count: usize,
    pub token_count: usize,
    pub posting_count: usize,
    pub indexed_bytes: usize,
    pub skipped_binary_contents: usize,
    pub rebuild_generation: u64,
}

#[derive(Clone, Debug)]
struct IndexedDoc {
    path: String,
    title: String,
    title_lower: String,
    path_lower: String,
    category: String,
    kind: DocCategory,
    recency_rank: u32,
    preview_text: String,
    title_tokens: BTreeSet<String>,
}

/// Pure `#![no_std]` inverted full-text and metadata search index.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct SpotlightIndex {
    docs: Vec<IndexedDoc>,
    postings: BTreeMap<String, Vec<(usize, u16)>>,
    indexed_bytes: usize,
    skipped_binary_contents: usize,
    rebuild_generation: u64,
}

static GLOBAL_INDEX: RwSpinLock<Option<SpotlightIndex>> =
    RwSpinLock::with_level(None, sync::LOCK_LEVEL_SUBSYSTEM, "spotlight_index");

static REBUILD_GENERATION: AtomicU64 = AtomicU64::new(0);

impl SpotlightIndex {
    /// Creates an empty [`SpotlightIndex`].
    #[allow(dead_code)]
    pub const fn new() -> Self {
        Self {
            docs: Vec::new(),
            postings: BTreeMap::new(),
            indexed_bytes: 0,
            skipped_binary_contents: 0,
            rebuild_generation: 0,
        }
    }

    /// Indexes a document with explicit path, display title, category, optional UTF-8 body,
    /// and integer recency weight (`0..=30`).
    #[allow(dead_code)]
    pub fn index_document(
        &mut self,
        path: &str,
        title: &str,
        kind: DocCategory,
        category_override: Option<&str>,
        content: Option<&str>,
        recency_rank: u32,
    ) -> usize {
        let doc_id = self.docs.len();
        let display_title = if title.trim().is_empty() {
            basename_of(path)
        } else {
            title.trim()
        };
        let category = String::from(category_override.unwrap_or_else(|| kind.label()));

        let mut tf_map: BTreeMap<String, u16> = BTreeMap::new();
        let mut title_tokens: BTreeSet<String> = BTreeSet::new();

        // Index title and path tokens (weighted strongly in title_tokens).
        for tok in tokenize_for_index(display_title) {
            title_tokens.insert(tok.clone());
            bump_tf(&mut tf_map, tok, 2);
        }
        for tok in tokenize_for_index(path) {
            title_tokens.insert(tok.clone());
            bump_tf(&mut tf_map, tok, 1);
        }
        for tok in tokenize_for_index(&category) {
            bump_tf(&mut tf_map, tok, 1);
        }

        let preview_text = match content {
            Some(body) if !body.is_empty() => {
                let capped = truncate_utf8_prefix(body, MAX_INDEXED_CONTENT_BYTES);
                self.indexed_bytes = self.indexed_bytes.saturating_add(capped.len());
                for tok in tokenize_for_index(capped) {
                    bump_tf(&mut tf_map, tok, 1);
                }
                String::from(truncate_utf8_prefix(capped, MAX_PREVIEW_BYTES))
            }
            _ => String::new(),
        };

        for (token, tf) in tf_map {
            self.postings.entry(token).or_default().push((doc_id, tf));
        }

        self.docs.push(IndexedDoc {
            path: String::from(path),
            title: String::from(display_title),
            title_lower: display_title.to_ascii_lowercase(),
            path_lower: path.to_ascii_lowercase(),
            category,
            kind,
            recency_rank: recency_rank.min(30),
            preview_text,
            title_tokens,
        });

        doc_id
    }

    /// Indexes a raw filesystem file, cleanly filtering binary ELFs/images/media so
    /// only metadata is indexed for binaries while text documents are full-text indexed.
    #[allow(dead_code)]
    pub fn index_raw_file(&mut self, path: &str, raw_bytes: Option<&[u8]>, recency_rank: u32) -> usize {
        let kind = DocCategory::from_path(path);
        let title = basename_of(path);
        let ext_is_binary = is_non_text_extension(path);

        let text_body = if ext_is_binary {
            self.skipped_binary_contents = self.skipped_binary_contents.saturating_add(1);
            None
        } else if let Some(bytes) = raw_bytes {
            let probe = &bytes[..bytes.len().min(MAX_INDEXED_CONTENT_BYTES)];
            if looks_like_binary(probe) {
                self.skipped_binary_contents = self.skipped_binary_contents.saturating_add(1);
                None
            } else {
                match core::str::from_utf8(probe) {
                    Ok(s) => Some(s),
                    Err(_) => {
                        self.skipped_binary_contents =
                            self.skipped_binary_contents.saturating_add(1);
                        None
                    }
                }
            }
        } else {
            None
        };

        self.index_document(path, title, kind, None, text_body, recency_rank)
    }

    /// Executes an instant full-text & metadata query, returning up to `max_results`
    /// hits sorted by pure-integer relevance score (descending).
    #[allow(dead_code)]
    pub fn search(&self, query: &str, max_results: usize) -> Vec<SearchHit> {
        let trimmed = query.trim();
        if trimmed.is_empty() || max_results == 0 || self.docs.is_empty() {
            return Vec::new();
        }

        let q_lower = trimmed.to_ascii_lowercase();
        let q_tokens = tokenize_for_query(trimmed);
        if q_tokens.is_empty() {
            return Vec::new();
        }

        // Accumulate per-doc score and number of distinct query terms matched.
        let mut scores: BTreeMap<usize, (u32, usize)> = BTreeMap::new();

        for qtok in &q_tokens {
            let mut matched_docs: BTreeSet<usize> = BTreeSet::new();

            // 1. Exact token lookup in inverted posting list.
            if let Some(list) = self.postings.get(qtok) {
                for &(doc_id, tf) in list {
                    let doc = &self.docs[doc_id];
                    let tf_bonus = (tf.min(SCORE_TF_CAP) as u32) * SCORE_TF_STEP;
                    let title_bonus = if doc.title_tokens.contains(qtok) {
                        SCORE_TITLE_TOKEN_BONUS
                    } else {
                        0
                    };
                    let add = SCORE_EXACT_TOKEN_MATCH + tf_bonus + title_bonus;
                    let entry = scores.entry(doc_id).or_insert((0, 0));
                    entry.0 = entry.0.saturating_add(add);
                    if matched_docs.insert(doc_id) {
                        entry.1 += 1;
                    }
                }
            }

            // 2. Prefix token expansion via BTreeMap range scan (ASCII terms >= 2 bytes).
            if qtok.is_ascii() && qtok.len() >= 2 {
                let mut expanded = 0usize;
                for (key, list) in self.postings.range(qtok.clone()..) {
                    if !key.starts_with(qtok.as_str()) {
                        break;
                    }
                    if key == qtok {
                        continue;
                    }
                    expanded += 1;
                    if expanded > MAX_PREFIX_EXPANSIONS {
                        break;
                    }
                    for &(doc_id, tf) in list {
                        if matched_docs.contains(&doc_id) {
                            continue;
                        }
                        let tf_bonus = ((tf.min(SCORE_TF_CAP) as u32) * SCORE_TF_STEP) / 2;
                        let add = SCORE_PREFIX_TOKEN_MATCH + tf_bonus;
                        let entry = scores.entry(doc_id).or_insert((0, 0));
                        entry.0 = entry.0.saturating_add(add);
                        if matched_docs.insert(doc_id) {
                            entry.1 += 1;
                        }
                    }
                }
            }
        }

        // Also rescue direct title/filename prefix or substring hits when the user types
        // a partial filename or multi-character query not yet split on token boundaries.
        for (doc_id, doc) in self.docs.iter().enumerate() {
            let base_lower = basename_of(&doc.path_lower);
            if doc.title_lower.starts_with(&q_lower)
                || base_lower.starts_with(&q_lower)
                || doc.title_lower.contains(&q_lower)
                || doc.path_lower.contains(&q_lower)
            {
                scores.entry(doc_id).or_insert((0, 0));
            }
        }

        let term_count = q_tokens.len();
        let mut ranked: Vec<(u32, usize)> = Vec::with_capacity(scores.len());

        for (doc_id, (base_score, matched_terms)) in scores {
            let doc = &self.docs[doc_id];
            let base_lower = basename_of(&doc.path_lower);
            let mut total = base_score;

            if doc.title_lower == q_lower || base_lower == q_lower {
                total = total.saturating_add(SCORE_TITLE_PREFIX_BOOST + SCORE_TITLE_EXACT_BONUS);
            } else if doc.title_lower.starts_with(&q_lower) || base_lower.starts_with(&q_lower) {
                total = total.saturating_add(SCORE_TITLE_PREFIX_BOOST);
            } else if doc.title_lower.contains(&q_lower) {
                total = total.saturating_add(SCORE_TITLE_SUBSTR_BOOST);
            } else if doc.path_lower.contains(&q_lower) {
                total = total.saturating_add(SCORE_PATH_SUBSTR_BOOST);
            }

            if term_count > 1 && matched_terms >= term_count {
                total = total.saturating_add(SCORE_ALL_TERMS_BONUS);
            }

            if !doc.preview_text.is_empty() && contains_query_ci(&doc.preview_text, trimmed) {
                total = total.saturating_add(SCORE_BODY_PHRASE_BONUS);
            }

            if total == 0 {
                continue;
            }

            total = total
                .saturating_add(doc.kind.weight())
                .saturating_add(doc.recency_rank);
            ranked.push((total, doc_id));
        }

        ranked.sort_by(|a, b| {
            Reverse(a.0)
                .cmp(&Reverse(b.0))
                .then_with(|| self.docs[a.1].path.cmp(&self.docs[b.1].path))
        });
        ranked.truncate(max_results);

        ranked
            .into_iter()
            .map(|(score, doc_id)| {
                let doc = &self.docs[doc_id];
                let snippet = build_snippet(doc, trimmed, &q_tokens);
                SearchHit {
                    path: doc.path.clone(),
                    title: doc.title.clone(),
                    category: doc.category.clone(),
                    score,
                    snippet,
                }
            })
            .collect()
    }

    /// Returns summary statistics for this index instance.
    #[allow(dead_code)]
    pub fn stats(&self) -> SpotlightStats {
        let posting_count = self.postings.values().map(Vec::len).sum();
        SpotlightStats {
            doc_count: self.docs.len(),
            token_count: self.postings.len(),
            posting_count,
            indexed_bytes: self.indexed_bytes,
            skipped_binary_contents: self.skipped_binary_contents,
            rebuild_generation: self.rebuild_generation,
        }
    }
}

/// Rebuilds the global WMOS Spotlight index from live filesystems (RAMFS, FAT32 `/disk/`,
/// USB `/usb/`, Linux `/ext4/`), `/Applications/` bundles, and `pkg::catalog()`.
#[allow(dead_code)]
pub fn rebuild_index() -> SpotlightStats {
    let gen = REBUILD_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    let mut index = SpotlightIndex::new();
    index.rebuild_generation = gen;

    let mut seen_paths: BTreeSet<String> = BTreeSet::new();
    let mut recency_seq: u32 = 1;

    // 1. Index catalog applications & installed bundles under /Applications/.
    for spec in pkg::catalog() {
        let app_path = format!("/Applications/{}", spec.bundle_name);
        if seen_paths.insert(app_path.clone()) {
            let title = format!("{} ({})", spec.display_name, spec.display_name_zh);
            let meta_body = format!(
                "{} {} {} {} {} {}",
                spec.id,
                spec.bundle_name,
                spec.display_name,
                spec.display_name_zh,
                spec.description,
                spec.description_zh
            );
            index.index_document(
                &app_path,
                &title,
                DocCategory::App,
                Some(spec.category),
                Some(&meta_body),
                28,
            );
        }
    }

    for inst in pkg::installed() {
        let norm_path = ensure_leading_slash(&inst.bundle_path);
        if seen_paths.insert(norm_path.clone()) {
            let title = format!("{} ({})", inst.display_name, inst.display_name_zh);
            let meta_body = format!(
                "{} {} {} {} {}",
                inst.id, inst.bundle_name, inst.display_name, inst.display_name_zh, inst.category
            );
            index.index_document(
                &norm_path,
                &title,
                DocCategory::App,
                Some(&inst.category),
                Some(&meta_body),
                30,
            );
        }
    }

    // 2. Index any additional /Applications/*.app directories created outside pkg::catalog().
    for dir in fs::list_dirs() {
        if let Some(rest) = dir.strip_prefix("Applications/") {
            if !rest.is_empty() && !rest.contains('/') {
                let app_path = format!("/Applications/{}", rest);
                if seen_paths.insert(app_path.clone()) {
                    let clean_title = rest.strip_suffix(".app").unwrap_or(rest);
                    index.index_document(
                        &app_path,
                        clean_title,
                        DocCategory::App,
                        Some("App"),
                        Some(rest),
                        24,
                    );
                }
            }
        }
    }

    // 3. Scan live files across RAMFS, FAT32 /disk/, USB /usb/, and /ext4/.
    let mut all_entries = fs::list();
    all_entries.extend(fs::list_disk());
    all_entries.extend(fs::list_usb());
    all_entries.extend(fs::list_ext4());

    for entry in all_entries {
        let rel = entry.name.trim_start_matches('/');
        if rel.is_empty() || rel.starts_with(".Trash/") || rel == ".Trash" {
            continue;
        }
        let full_path = format!("/{}", rel);
        if !seen_paths.insert(full_path.clone()) {
            continue;
        }

        // Avoid reading large or binary blobs off block storage; index their metadata directly.
        let raw_bytes = if is_non_text_extension(rel) || entry.size > MAX_INDEXED_CONTENT_BYTES * 2 {
            None
        } else {
            fs::read(rel)
        };
        index.index_raw_file(&full_path, raw_bytes.as_deref(), recency_seq.min(20));
        recency_seq = recency_seq.saturating_add(1);
    }

    let summary = index.stats();
    let mut guard = GLOBAL_INDEX.write();
    *guard = Some(index);
    summary
}

/// Queries the global Spotlight index (lazily building it on first use if uninitialized).
#[allow(dead_code)]
pub fn search(query: &str, max_results: usize) -> Vec<SearchHit> {
    if query.trim().is_empty() || max_results == 0 {
        return Vec::new();
    }
    let needs_build = {
        let guard = GLOBAL_INDEX.read();
        guard.is_none()
    };
    if needs_build {
        let _ = rebuild_index();
    }
    let guard = GLOBAL_INDEX.read();
    match guard.as_ref() {
        Some(idx) => idx.search(query, max_results),
        None => Vec::new(),
    }
}

/// Returns statistics for the global Spotlight index (zeroed if never built).
#[allow(dead_code)]
pub fn stats() -> SpotlightStats {
    let guard = GLOBAL_INDEX.read();
    guard.as_ref().map_or_else(SpotlightStats::default, SpotlightIndex::stats)
}

fn ensure_leading_slash(path: &str) -> String {
    if path.starts_with('/') {
        String::from(path)
    } else {
        format!("/{}", path)
    }
}

fn basename_of(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

fn bump_tf(map: &mut BTreeMap<String, u16>, token: String, delta: u16) {
    let slot = map.entry(token).or_insert(0);
    *slot = slot.saturating_add(delta);
}

#[inline]
fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x3040..=0x30FF
            | 0xAC00..=0xD7AF
    )
}

fn flush_cjk_run(run: &mut Vec<char>, out: &mut Vec<String>, emit_unigrams_for_multi: bool) {
    if run.is_empty() {
        return;
    }
    if run.len() == 1 || emit_unigrams_for_multi {
        for &ch in run.iter() {
            let mut s = String::with_capacity(ch.len_utf8());
            s.push(ch);
            out.push(s);
        }
    }
    if run.len() >= 2 {
        for pair in run.windows(2) {
            let mut s = String::with_capacity(pair[0].len_utf8() + pair[1].len_utf8());
            s.push(pair[0]);
            s.push(pair[1]);
            out.push(s);
        }
    }
    run.clear();
}

fn tokenize_core(text: &str, is_query: bool) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut ascii_buf = String::new();
    let mut compound_buf = String::new();
    let mut compound_parts: usize = 0;
    let mut cjk_run: Vec<char> = Vec::new();

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            flush_cjk_run(&mut cjk_run, &mut tokens, !is_query);
            let low = ch.to_ascii_lowercase();
            ascii_buf.push(low);
            compound_buf.push(low);
        } else if ch == '-' && !ascii_buf.is_empty() {
            tokens.push(core::mem::take(&mut ascii_buf));
            compound_parts += 1;
        } else if is_cjk(ch) {
            if !ascii_buf.is_empty() {
                tokens.push(core::mem::take(&mut ascii_buf));
                if compound_parts > 0 {
                    tokens.push(core::mem::take(&mut compound_buf));
                } else {
                    compound_buf.clear();
                }
                compound_parts = 0;
            } else {
                compound_buf.clear();
                compound_parts = 0;
            }
            cjk_run.push(ch);
        } else {
            if !ascii_buf.is_empty() {
                tokens.push(core::mem::take(&mut ascii_buf));
                if compound_parts > 0 {
                    tokens.push(core::mem::take(&mut compound_buf));
                } else {
                    compound_buf.clear();
                }
                compound_parts = 0;
            } else {
                compound_buf.clear();
                compound_parts = 0;
            }
            flush_cjk_run(&mut cjk_run, &mut tokens, !is_query);
        }
    }

    if !ascii_buf.is_empty() {
        tokens.push(ascii_buf);
        if compound_parts > 0 {
            tokens.push(compound_buf);
        }
    }
    flush_cjk_run(&mut cjk_run, &mut tokens, !is_query);

    if is_query {
        let mut deduped = Vec::with_capacity(tokens.len());
        let mut seen = BTreeSet::new();
        for tok in tokens {
            if seen.insert(tok.clone()) {
                deduped.push(tok);
            }
        }
        deduped
    } else {
        tokens
    }
}

fn tokenize_for_index(text: &str) -> Vec<String> {
    tokenize_core(text, false)
}

fn tokenize_for_query(query: &str) -> Vec<String> {
    tokenize_core(query, true)
}

fn is_media_extension(lower_path: &str) -> bool {
    const MEDIA_EXTS: &[&str] = &[
        ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".tga", ".ppm", ".webp", ".ico", ".mp3", ".mp4",
        ".mkv", ".webm", ".avi", ".mov", ".wav", ".flac", ".ogg", ".aac",
    ];
    MEDIA_EXTS.iter().any(|ext| lower_path.ends_with(ext))
}

fn is_binary_extension(lower_path: &str) -> bool {
    const BIN_EXTS: &[&str] = &[
        ".elf", ".wasm", ".exe", ".dll", ".so", ".o", ".a", ".bin", ".img", ".iso", ".ttf",
        ".otf", ".woff", ".zip", ".gz", ".tar", ".xz", ".pdf",
    ];
    BIN_EXTS.iter().any(|ext| lower_path.ends_with(ext))
}

fn is_non_text_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    is_media_extension(&lower) || is_binary_extension(&lower)
}

fn looks_like_binary(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return false;
    }
    if bytes.starts_with(b"\x7fELF")
        || bytes.starts_with(b"\0asm")
        || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xFF\xD8\xFF")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || bytes.starts_with(b"%PDF-")
        || bytes.starts_with(b"PK\x03\x04")
    {
        return true;
    }
    let sample_len = bytes.len().min(512);
    let mut ctrl_bytes = 0usize;
    for &b in &bytes[..sample_len] {
        if b == 0 {
            return true;
        }
        if b < 0x09 || (0x0E..=0x1F).contains(&b) {
            ctrl_bytes += 1;
        }
    }
    ctrl_bytes * 10 > sample_len
}

fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn find_query_byte_offset(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() || haystack.is_empty() {
        return None;
    }
    if needle.is_ascii() {
        let nb = needle.as_bytes();
        let hb = haystack.as_bytes();
        if nb.len() > hb.len() {
            return None;
        }
        for i in 0..=(hb.len() - nb.len()) {
            if hb[i..i + nb.len()].eq_ignore_ascii_case(nb) && haystack.is_char_boundary(i) {
                return Some(i);
            }
        }
        None
    } else {
        haystack.find(needle)
    }
}

fn contains_query_ci(haystack: &str, needle: &str) -> bool {
    find_query_byte_offset(haystack, needle).is_some()
}

fn normalize_snippet_ws(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn build_snippet(doc: &IndexedDoc, query: &str, q_tokens: &[String]) -> String {
    if doc.preview_text.is_empty() {
        return format!("{} [{}]", doc.path, doc.category);
    }

    let match_byte = find_query_byte_offset(&doc.preview_text, query).or_else(|| {
        q_tokens
            .iter()
            .find_map(|tok| find_query_byte_offset(&doc.preview_text, tok))
    });

    let char_offsets: Vec<(usize, char)> = doc.preview_text.char_indices().collect();
    if char_offsets.is_empty() {
        return format!("{} [{}]", doc.path, doc.category);
    }

    let center_char = match match_byte {
        Some(byte_pos) => char_offsets
            .binary_search_by_key(&byte_pos, |&(idx, _)| idx)
            .unwrap_or(0),
        None => 0,
    };

    let start_char = center_char.saturating_sub(24);
    let end_char = (start_char + MAX_SNIPPET_CHARS).min(char_offsets.len());

    let start_byte = char_offsets[start_char].0;
    let end_byte = if end_char < char_offsets.len() {
        char_offsets[end_char].0
    } else {
        doc.preview_text.len()
    };

    let body = normalize_snippet_ws(&doc.preview_text[start_byte..end_byte]);
    let mut out = String::new();
    if start_char > 0 {
        out.push_str("...");
    }
    out.push_str(&body);
    if end_char < char_offsets.len() {
        out.push_str("...");
    }
    out
}

/// Self-test indexing English + Chinese OS documents, applications, and binary blobs,
/// validating ranking, CJK bigram search, snippet generation, binary filtering, and edge queries.
#[allow(dead_code)]
pub fn spotlight_selftest() -> bool {
    let mut idx = SpotlightIndex::new();

    idx.index_document(
        "/Applications/SequoiaDesktop.app",
        "Sequoia Desktop Shell",
        DocCategory::App,
        Some("App"),
        Some("macOS Sequoia unified glassmorphism desktop compositor, Stage Manager, and Mission Control."),
        28,
    );
    idx.index_document(
        "/home/wmos/Documents/cn_commercial_guide.txt",
        "WMOS 商业发行指南",
        DocCategory::Document,
        Some("Document"),
        Some("欢迎使用 WMOS 商业级操作系统，原生支持中文拼音输入法、Spotlight 即时全文检索与跨平台兼容层。"),
        25,
    );
    idx.index_document(
        "/etc/network/wifi.conf",
        "Wi-Fi Wireless Configuration",
        DocCategory::Setting,
        Some("Setting"),
        Some("WPA2-PSK Wi-Fi driver profile for Intel AX210 wireless networking and auto-connect."),
        22,
    );
    idx.index_document(
        "/home/wmos/Documents/release_notes.txt",
        "Release Notes",
        DocCategory::Document,
        Some("Document"),
        Some("Notes referencing sequoia desktop wallpaper tuning and general driver testing."),
        12,
    );
    idx.index_document(
        "/home/wmos/Code/net_tool.c",
        "net_tool.c",
        DocCategory::Code,
        Some("Code"),
        Some("int connect_socket(void) { return 0; }"),
        10,
    );

    // Binary ELF & GIF blobs: must be content-filtered while keeping filename metadata searchable.
    let fake_elf = b"\x7fELF\x02\x01\x01\x00\0\0\0\0sequoia_binary_payload_must_not_index";
    idx.index_raw_file("/bin/demo.elf", Some(fake_elf), 15);
    let fake_gif = b"GIF89a\x01\x00\x01\x00\0\0\0wifi_binary_gif_payload";
    idx.index_raw_file("/home/wmos/Movies/aurora_anim.gif", Some(fake_gif), 15);

    let st = idx.stats();
    if st.doc_count != 7 || st.token_count == 0 || st.skipped_binary_contents != 2 {
        return false;
    }

    // 1. Query "sequoia": SequoiaDesktop.app must outrank release_notes.txt, and demo.elf must NOT match.
    let seq_hits = idx.search("sequoia", 5);
    if seq_hits.len() < 2
        || seq_hits[0].path != "/Applications/SequoiaDesktop.app"
        || seq_hits[0].score <= seq_hits[1].score
        || seq_hits[0].snippet.is_empty()
        || seq_hits.iter().any(|h| h.path == "/bin/demo.elf")
    {
        return false;
    }

    // 2. Query "商业": Chinese guide must be top-ranked with snippet containing "商业".
    let cn_hits = idx.search("商业", 5);
    if cn_hits.is_empty()
        || cn_hits[0].path != "/home/wmos/Documents/cn_commercial_guide.txt"
        || !cn_hits[0].snippet.contains("商业")
        || cn_hits[0].score == 0
    {
        return false;
    }

    // 3. Query "wifi": wifi.conf must be top-ranked (via filename + Wi-Fi compound token), GIF must NOT match.
    let wifi_hits = idx.search("wifi", 5);
    if wifi_hits.is_empty()
        || wifi_hits[0].path != "/etc/network/wifi.conf"
        || wifi_hits[0].snippet.is_empty()
        || wifi_hits.iter().any(|h| h.path.ends_with(".gif"))
    {
        return false;
    }

    // 4. Binary filename metadata remains discoverable by filename.
    let gif_hits = idx.search("aurora", 5);
    if gif_hits.is_empty() || gif_hits[0].path != "/home/wmos/Movies/aurora_anim.gif" {
        return false;
    }

    // 5. Empty, whitespace, zero-limit, and missing query edge cases.
    if !idx.search("", 5).is_empty()
        || !idx.search("   \t\n ", 5).is_empty()
        || !idx.search("sequoia", 0).is_empty()
        || !idx.search("zzznonexistenttoken999", 5).is_empty()
    {
        return false;
    }

    true
}
