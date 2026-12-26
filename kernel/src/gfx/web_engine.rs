//! Modern Web Engine Core v7 (`gfx/web_engine.rs`).
//!
//! Pure-integer `#![no_std]` web engine pipeline featuring:
//! 1. HTML5 tokenizer & arena-backed DOM tree (`DomDocument`, `DomNode`, `DomNodeKind`).
//! 2. CSS3 stylesheet parser & W3C specificity cascade (`Stylesheet`, `Specificity`, `ComputedStyle`).
//! 3. Integer box layout tree (`Block`, `FlexRow`, `FlexCol`, `Grid`, `None`), hit-testing & DisplayList rasterizer.
//! 4. Live DOM mutation & event bridge (`DomBridgeOp`, `DomEventListener`, `dispatch_click_event`, `apply_js_mutations`).
//! 5. Per-origin W3C `localStorage` (`WebStorageStore`) with `/disk/browser_storage.cfg` persistence.
//! 6. Heavy-SPA complexity analyzer (`SpaComplexityReport`, `analyze_spa_complexity`) for Linux Chrome MicroVM handoff.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::fmt;

use crate::fs;

// ============================================================================
// 1. HTML5 Tokenizer & Arena DOM Tree
// ============================================================================

/// Arena index uniquely identifying a node inside [`DomDocument`].
pub type DomNodeId = usize;

/// Payload kind for a DOM arena node.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomNodeKind {
    Document,
    Element {
        tag: String,
        id: String,
        classes: Vec<String>,
        inline_style: String,
        attrs: Vec<(String, String)>,
    },
    Text(String),
}

/// Arena-allocated DOM tree node.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomNode {
    pub id: DomNodeId,
    pub parent: Option<DomNodeId>,
    pub children: Vec<DomNodeId>,
    pub kind: DomNodeKind,
}

/// Action executed when a DOM event is dispatched on a matching node.
#[allow(dead_code)]
#[derive(Clone)]
pub enum DomEventHandler {
    /// Updates text content of `target_id` (or the listener's own node if `target_id` is empty).
    SetText { target_id: String, text: String },
    /// Applies a batch of JS-to-DOM mutation operations.
    Mutations(Vec<DomBridgeOp>),
    /// Executes a native Rust DOM callback with mutable access to the document and target node.
    Callback(fn(&mut DomDocument, DomNodeId)),
}

impl fmt::Debug for DomEventHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SetText { target_id, text } => f
                .debug_struct("SetText")
                .field("target_id", target_id)
                .field("text", text)
                .finish(),
            Self::Mutations(ops) => f.debug_tuple("Mutations").field(ops).finish(),
            Self::Callback(_) => f.write_str("Callback(<fn>)"),
        }
    }
}

/// Registered DOM event listener attached to a node inside [`DomDocument`].
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct DomEventListener {
    pub node_id: DomNodeId,
    pub event: String,
    pub handler: DomEventHandler,
}

/// Arena-backed HTML5 DOM document.
#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct DomDocument {
    pub nodes: Vec<DomNode>,
    pub root: DomNodeId,
    event_listeners: Vec<DomEventListener>,
}

const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
    "source", "track", "wbr",
];

fn is_void_element(tag: &str) -> bool {
    VOID_ELEMENTS.iter().any(|&v| v == tag)
}

fn is_raw_text_element(tag: &str) -> bool {
    tag == "style" || tag == "script"
}

fn is_non_rendered_element(tag: &str) -> bool {
    matches!(tag, "head" | "style" | "script" | "meta" | "title" | "link")
}

fn to_ascii_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        out.push(ch.to_ascii_lowercase());
    }
    out
}

fn decode_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return String::from(input);
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            if let Some(rel_semi) = input[i..].find(';') {
                let entity = &input[i + 1..i + rel_semi];
                let decoded = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                        u32::from_str_radix(&entity[2..], 16)
                            .ok()
                            .and_then(char::from_u32)
                    }
                    _ if entity.starts_with('#') => entity[1..]
                        .parse::<u32>()
                        .ok()
                        .and_then(char::from_u32),
                    _ => None,
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    i += rel_semi + 1;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collapse_html_whitespace(raw: &str) -> String {
    let mut out = String::new();
    let mut in_ws = false;
    for ch in raw.chars() {
        if ch.is_ascii_whitespace() {
            if !in_ws && !out.is_empty() {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(ch);
            in_ws = false;
        }
    }
    while out.ends_with(' ') {
        out.pop();
    }
    out
}

fn split_classes(class_list: &str) -> Vec<String> {
    let mut classes = Vec::new();
    for tok in class_list.split_ascii_whitespace() {
        if !tok.is_empty() {
            classes.push(String::from(tok));
        }
    }
    classes
}

fn parse_tag_attributes(attr_src: &str) -> Vec<(String, String)> {
    let bytes = attr_src.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut attrs = Vec::new();

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len || bytes[i] == b'/' {
            break;
        }

        let name_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'/'
            && bytes[i] != b'>'
        {
            i += 1;
        }
        if i == name_start {
            i += 1;
            continue;
        }
        let name = to_ascii_lower(&attr_src[name_start..i]);

        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }

        let value = if i < len && bytes[i] == b'=' {
            i += 1;
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < len && (bytes[i] == b'"' || bytes[i] == b'\'') {
                let quote = bytes[i];
                i += 1;
                let val_start = i;
                while i < len && bytes[i] != quote {
                    i += 1;
                }
                let raw_val = &attr_src[val_start..i];
                if i < len {
                    i += 1;
                }
                decode_html_entities(raw_val)
            } else {
                let val_start = i;
                while i < len
                    && !bytes[i].is_ascii_whitespace()
                    && bytes[i] != b'>'
                    && bytes[i] != b'/'
                {
                    i += 1;
                }
                decode_html_entities(&attr_src[val_start..i])
            }
        } else {
            String::new()
        };

        attrs.push((name, value));
    }

    attrs
}

fn find_closing_raw_tag(html: &str, start: usize, tag: &str) -> Option<(usize, usize)> {
    let bytes = html.as_bytes();
    let tag_bytes = tag.as_bytes();
    let mut i = start;
    while i + 2 + tag_bytes.len() < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'/' {
            let name_start = i + 2;
            let name_end = name_start + tag_bytes.len();
            if name_end <= bytes.len() {
                let mut matched = true;
                for k in 0..tag_bytes.len() {
                    if bytes[name_start + k].to_ascii_lowercase() != tag_bytes[k] {
                        matched = false;
                        break;
                    }
                }
                if matched {
                    let mut j = name_end;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && bytes[j] == b'>' {
                        return Some((i, j + 1));
                    }
                }
            }
        }
        i += 1;
    }
    None
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote: u8 = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

impl DomDocument {
    /// Creates an empty DOM document containing only the root `Document` node.
    #[allow(dead_code)]
    pub fn new() -> Self {
        let root_node = DomNode {
            id: 0,
            parent: None,
            children: Vec::new(),
            kind: DomNodeKind::Document,
        };
        Self {
            nodes: vec![root_node],
            root: 0,
            event_listeners: Vec::new(),
        }
    }

    fn alloc_node(&mut self, parent: Option<DomNodeId>, kind: DomNodeKind) -> DomNodeId {
        let id = self.nodes.len();
        self.nodes.push(DomNode {
            id,
            parent,
            children: Vec::new(),
            kind,
        });
        if let Some(pid) = parent {
            if pid < self.nodes.len() {
                self.nodes[pid].children.push(id);
            }
        }
        id
    }

    /// Tokenizes and parses an HTML5 document (including `<style>` blocks, comments,
    /// void elements, self-closing tags, and entity decoding) into an arena DOM tree.
    #[allow(dead_code)]
    pub fn parse_html(html: &str) -> Self {
        let mut doc = Self::new();
        let mut stack: Vec<DomNodeId> = vec![doc.root];
        let bytes = html.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        while i < len {
            if bytes[i] == b'<' {
                // HTML comment: <!-- ... -->
                if html[i..].starts_with("<!--") {
                    if let Some(end_rel) = html[i + 4..].find("-->") {
                        i = i + 4 + end_rel + 3;
                    } else {
                        break;
                    }
                    continue;
                }

                // Declaration / DOCTYPE / Processing instruction: <!...> or <?...>
                if i + 1 < len && (bytes[i + 1] == b'!' || bytes[i + 1] == b'?') {
                    if let Some(gt) = find_tag_end(bytes, i + 2) {
                        i = gt + 1;
                    } else {
                        break;
                    }
                    continue;
                }

                let Some(gt) = find_tag_end(bytes, i + 1) else {
                    break;
                };
                let inside = html[i + 1..gt].trim();
                i = gt + 1;

                if inside.is_empty() {
                    continue;
                }

                // Closing tag </tag>
                if let Some(rest) = inside.strip_prefix('/') {
                    let close_name = to_ascii_lower(
                        rest.split_ascii_whitespace().next().unwrap_or(""),
                    );
                    if !close_name.is_empty() {
                        let mut match_pos = None;
                        for idx in (1..stack.len()).rev() {
                            if let DomNodeKind::Element { ref tag, .. } = doc.nodes[stack[idx]].kind {
                                if *tag == close_name {
                                    match_pos = Some(idx);
                                    break;
                                }
                            }
                        }
                        if let Some(pos) = match_pos {
                            stack.truncate(pos);
                        }
                    }
                    continue;
                }

                // Opening or self-closing tag
                let self_closing = inside.ends_with('/');
                let body = if self_closing {
                    inside[..inside.len() - 1].trim_end()
                } else {
                    inside
                };

                let mut split_idx = body.len();
                for (b_idx, ch) in body.char_indices() {
                    if ch.is_ascii_whitespace() {
                        split_idx = b_idx;
                        break;
                    }
                }
                let tag = to_ascii_lower(&body[..split_idx]);
                if tag.is_empty() {
                    continue;
                }
                let attr_part = if split_idx < body.len() {
                    &body[split_idx..]
                } else {
                    ""
                };
                let attrs = parse_tag_attributes(attr_part);

                let mut el_id = String::new();
                let mut classes = Vec::new();
                let mut inline_style = String::new();
                for (k, v) in &attrs {
                    if k == "id" {
                        el_id = v.clone();
                    } else if k == "class" {
                        classes = split_classes(v);
                    } else if k == "style" {
                        inline_style = v.clone();
                    }
                }

                let parent = *stack.last().unwrap_or(&doc.root);
                let node_id = doc.alloc_node(
                    Some(parent),
                    DomNodeKind::Element {
                        tag: tag.clone(),
                        id: el_id,
                        classes,
                        inline_style,
                        attrs,
                    },
                );

                if is_raw_text_element(&tag) && !self_closing {
                    if let Some((close_start, close_after)) = find_closing_raw_tag(html, i, &tag) {
                        let raw_text = &html[i..close_start];
                        if !raw_text.is_empty() {
                            doc.alloc_node(Some(node_id), DomNodeKind::Text(String::from(raw_text)));
                        }
                        i = close_after;
                    } else {
                        let raw_text = &html[i..];
                        if !raw_text.is_empty() {
                            doc.alloc_node(Some(node_id), DomNodeKind::Text(String::from(raw_text)));
                        }
                        i = len;
                    }
                } else if !self_closing && !is_void_element(&tag) {
                    stack.push(node_id);
                }
            } else {
                let text_start = i;
                while i < len && bytes[i] != b'<' {
                    i += 1;
                }
                let raw = &html[text_start..i];
                let decoded = decode_html_entities(raw);
                let parent = *stack.last().unwrap_or(&doc.root);
                let preserve_ws = match doc.nodes[parent].kind {
                    DomNodeKind::Element { ref tag, .. } => tag == "pre" || tag == "code",
                    _ => false,
                };
                let final_text = if preserve_ws {
                    decoded
                } else {
                    collapse_html_whitespace(&decoded)
                };
                if !final_text.is_empty() {
                    doc.alloc_node(Some(parent), DomNodeKind::Text(final_text));
                }
            }
        }

        doc
    }

    /// Collects all reachable DOM node IDs in document preorder (DFS).
    fn preorder_nodes(&self) -> Vec<DomNodeId> {
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut stack = vec![self.root];
        while let Some(nid) = stack.pop() {
            if nid >= self.nodes.len() {
                continue;
            }
            order.push(nid);
            let children = &self.nodes[nid].children;
            for &cid in children.iter().rev() {
                stack.push(cid);
            }
        }
        order
    }

    /// Returns the first element in document order whose `id` attribute equals `id`.
    #[allow(dead_code)]
    pub fn get_element_by_id(&self, id: &str) -> Option<DomNodeId> {
        if id.is_empty() {
            return None;
        }
        for nid in self.preorder_nodes() {
            if let DomNodeKind::Element { id: ref el_id, .. } = self.nodes[nid].kind {
                if el_id == id {
                    return Some(nid);
                }
            }
        }
        None
    }

    /// Queries an element by ID selector (`"my-id"` or `"#my-id"`).
    #[allow(dead_code)]
    pub fn query_selector_id(&self, id: &str) -> Option<DomNodeId> {
        let trimmed = id.trim();
        let bare = trimmed.strip_prefix('#').unwrap_or(trimmed).trim();
        self.get_element_by_id(bare)
    }

    /// Registers an event listener (e.g. `"click"`) on `node_id`.
    #[allow(dead_code)]
    pub fn add_event_listener(
        &mut self,
        node_id: DomNodeId,
        event: &str,
        handler: DomEventHandler,
    ) -> bool {
        if node_id >= self.nodes.len() {
            return false;
        }
        let norm_event = to_ascii_lower(event.trim());
        if norm_event.is_empty() {
            return false;
        }
        self.event_listeners.push(DomEventListener {
            node_id,
            event: norm_event,
            handler,
        });
        true
    }

    /// Dispatches a `"click"` event at `target_id` with W3C DOM bubbling up to the document root.
    ///
    /// Returns the number of matching listeners invoked.
    #[allow(dead_code)]
    pub fn dispatch_click_event(&mut self, target_id: DomNodeId) -> usize {
        if target_id >= self.nodes.len() {
            return 0;
        }
        let mut path: Vec<DomNodeId> = Vec::new();
        let mut cur = Some(target_id);
        let mut guard = 0usize;
        while let Some(nid) = cur {
            if nid >= self.nodes.len() || guard >= MAX_LAYOUT_DEPTH {
                break;
            }
            path.push(nid);
            cur = self.nodes[nid].parent;
            guard += 1;
        }

        let mut matching: Vec<(DomNodeId, DomEventHandler)> = Vec::new();
        for &nid in &path {
            for listener in &self.event_listeners {
                if listener.node_id == nid && listener.event == "click" {
                    matching.push((nid, listener.handler.clone()));
                }
            }
        }

        let invoked = matching.len();
        for (listener_nid, handler) in matching {
            match handler {
                DomEventHandler::SetText {
                    target_id: dst_id,
                    text,
                } => {
                    if dst_id.is_empty() {
                        let _ = self.set_text_content(listener_nid, &text);
                    } else if let Some(dst_nid) = self.query_selector_id(&dst_id) {
                        let _ = self.set_text_content(dst_nid, &text);
                    }
                }
                DomEventHandler::Mutations(ops) => {
                    let _ = apply_js_mutations(self, &ops);
                }
                DomEventHandler::Callback(cb) => {
                    cb(self, target_id);
                }
            }
        }
        invoked
    }

    /// Returns the first element matching a CSS selector (`#id`, `.class`, `tag`,
    /// compound `tag.class`, descendant `A B`, child `A > B`, or comma-separated list).
    #[allow(dead_code)]
    pub fn query_selector(&self, sel: &str) -> Option<DomNodeId> {
        let parsed = parse_selector_list(sel);
        if parsed.is_empty() {
            return None;
        }
        for nid in self.preorder_nodes() {
            if matches!(self.nodes[nid].kind, DomNodeKind::Element { .. })
                && parsed.iter().any(|s| selector_matches(self, nid, s))
            {
                return Some(nid);
            }
        }
        None
    }

    /// Returns all elements in document order matching a CSS selector list.
    #[allow(dead_code)]
    pub fn query_selector_all(&self, sel: &str) -> Vec<DomNodeId> {
        let parsed = parse_selector_list(sel);
        if parsed.is_empty() {
            return Vec::new();
        }
        let mut hits = Vec::new();
        for nid in self.preorder_nodes() {
            if matches!(self.nodes[nid].kind, DomNodeKind::Element { .. })
                && parsed.iter().any(|s| selector_matches(self, nid, s))
            {
                hits.push(nid);
            }
        }
        hits
    }

    /// Replaces the text content of an element or text node.
    #[allow(dead_code)]
    pub fn set_text_content(&mut self, id: DomNodeId, text: &str) -> bool {
        if id >= self.nodes.len() {
            return false;
        }
        match self.nodes[id].kind {
            DomNodeKind::Text(ref mut s) => {
                *s = String::from(text);
                true
            }
            DomNodeKind::Element { .. } => {
                let old_children = core::mem::take(&mut self.nodes[id].children);
                for cid in old_children {
                    if cid < self.nodes.len() {
                        self.nodes[cid].parent = None;
                    }
                }
                if !text.is_empty() {
                    self.alloc_node(Some(id), DomNodeKind::Text(String::from(text)));
                }
                true
            }
            DomNodeKind::Document => false,
        }
    }

    /// Updates an element's inline `style` declarations (merging new declarations over
    /// existing inline properties, or clearing inline styles if `css_decl` is empty).
    #[allow(dead_code)]
    pub fn set_inline_style(&mut self, id: DomNodeId, css_decl: &str) -> bool {
        if id >= self.nodes.len() {
            return false;
        }
        let merged = match self.nodes[id].kind {
            DomNodeKind::Element {
                ref inline_style, ..
            } => {
                if css_decl.trim().is_empty() {
                    String::new()
                } else {
                    merge_inline_declarations(inline_style, css_decl)
                }
            }
            _ => return false,
        };

        if let DomNodeKind::Element {
            ref mut inline_style,
            ref mut attrs,
            ..
        } = self.nodes[id].kind
        {
            *inline_style = merged.clone();
            if let Some((_, val)) = attrs.iter_mut().find(|(k, _)| k == "style") {
                *val = merged;
            } else if !merged.is_empty() {
                attrs.push((String::from("style"), merged));
            }
            true
        } else {
            false
        }
    }

    /// Appends a new element child to `parent` and returns its allocated [`DomNodeId`].
    #[allow(dead_code)]
    pub fn append_element(
        &mut self,
        parent: DomNodeId,
        tag: &str,
        id: &str,
        class_list: &str,
    ) -> Option<DomNodeId> {
        if parent >= self.nodes.len() {
            return None;
        }
        if matches!(self.nodes[parent].kind, DomNodeKind::Text(_)) {
            return None;
        }
        let norm_tag = to_ascii_lower(tag.trim());
        if norm_tag.is_empty() {
            return None;
        }
        let classes = split_classes(class_list);
        let mut attrs = Vec::new();
        if !id.is_empty() {
            attrs.push((String::from("id"), String::from(id)));
        }
        if !class_list.trim().is_empty() {
            attrs.push((String::from("class"), String::from(class_list.trim())));
        }
        let cid = self.alloc_node(
            Some(parent),
            DomNodeKind::Element {
                tag: norm_tag,
                id: String::from(id),
                classes,
                inline_style: String::new(),
                attrs,
            },
        );
        Some(cid)
    }

    /// Recursively collects all descendant text content of node `id` in document order.
    #[allow(dead_code)]
    pub fn text_content(&self, id: DomNodeId) -> String {
        if id >= self.nodes.len() {
            return String::new();
        }
        let mut out = String::new();
        let mut stack = vec![id];
        while let Some(nid) = stack.pop() {
            if nid >= self.nodes.len() {
                continue;
            }
            match self.nodes[nid].kind {
                DomNodeKind::Text(ref s) => out.push_str(s),
                DomNodeKind::Document | DomNodeKind::Element { .. } => {
                    for &cid in self.nodes[nid].children.iter().rev() {
                        stack.push(cid);
                    }
                }
            }
        }
        out
    }

    /// Extracts concatenated CSS text from all `<style>` elements in document order.
    #[allow(dead_code)]
    pub fn extract_style_css(&self) -> String {
        let mut css = String::new();
        for nid in self.preorder_nodes() {
            if let DomNodeKind::Element { ref tag, .. } = self.nodes[nid].kind {
                if tag == "style" {
                    let block = self.text_content(nid);
                    if !block.is_empty() {
                        css.push_str(&block);
                        css.push('\n');
                    }
                }
            }
        }
        css
    }

    /// Concatenates only direct `Text` children of an element node.
    fn direct_text(&self, id: DomNodeId) -> String {
        if id >= self.nodes.len() {
            return String::new();
        }
        let mut out = String::new();
        for &cid in &self.nodes[id].children {
            if cid < self.nodes.len() {
                if let DomNodeKind::Text(ref s) = self.nodes[cid].kind {
                    if !s.is_empty() {
                        if !out.is_empty() {
                            out.push(' ');
                        }
                        out.push_str(s);
                    }
                }
            }
        }
        out
    }
}

impl Default for DomDocument {
    fn default() -> Self {
        Self::new()
    }
}

fn merge_inline_declarations(existing: &str, added: &str) -> String {
    let mut entries: Vec<(String, String)> = Vec::new();
    for raw_src in [existing, added] {
        for part in raw_src.split(';') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(colon) = trimmed.find(':') {
                let prop = to_ascii_lower(trimmed[..colon].trim());
                let val = trimmed[colon + 1..].trim();
                if prop.is_empty() || val.is_empty() {
                    continue;
                }
                if let Some((_, slot)) = entries.iter_mut().find(|(p, _)| *p == prop) {
                    *slot = String::from(val);
                } else {
                    entries.push((prop, String::from(val)));
                }
            }
        }
    }
    let mut out = String::new();
    for (idx, (prop, val)) in entries.iter().enumerate() {
        if idx > 0 {
            out.push_str("; ");
        }
        out.push_str(prop);
        out.push_str(": ");
        out.push_str(val);
    }
    out
}

// ============================================================================
// 2. CSS3 Stylesheet Parser & W3C Specificity Cascade Engine
// ============================================================================

/// W3C CSS Selectors Level 3 specificity tuple `(ids, classes, tags)`.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Specificity(pub u16, pub u16, pub u16);

/// Supported CSS display layout modes.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayMode {
    Block,
    FlexRow,
    FlexCol,
    Grid,
    None,
}

/// Pure-integer computed style properties for a DOM node.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ComputedStyle {
    pub display: DisplayMode,
    pub color: u32,
    pub bg_color: Option<u32>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub padding: i32,
    pub margin: i32,
    pub gap: i32,
    pub border_radius: i32,
    pub font_size: i32,
    pub grid_columns: i32,
}

impl Default for ComputedStyle {
    fn default() -> Self {
        Self {
            display: DisplayMode::Block,
            color: 0xFF11_1827,
            bg_color: None,
            width: None,
            height: None,
            padding: 0,
            margin: 0,
            gap: 0,
            border_radius: 0,
            font_size: 16,
            grid_columns: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SimpleSelector {
    tag: Option<String>,
    ids: Vec<String>,
    classes: Vec<String>,
}

impl SimpleSelector {
    fn specificity(&self) -> Specificity {
        let id_c = self.ids.len().min(u16::MAX as usize) as u16;
        let cls_c = self.classes.len().min(u16::MAX as usize) as u16;
        let tag_c = if self.tag.is_some() { 1 } else { 0 };
        Specificity(id_c, cls_c, tag_c)
    }

    fn matches_node(&self, node: &DomNode) -> bool {
        let DomNodeKind::Element {
            ref tag,
            ref id,
            ref classes,
            ..
        } = node.kind
        else {
            return false;
        };

        if let Some(ref req_tag) = self.tag {
            if tag != req_tag {
                return false;
            }
        }
        for req_id in &self.ids {
            if id != req_id {
                return false;
            }
        }
        for req_cls in &self.classes {
            if !classes.iter().any(|c| c == req_cls) {
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ComplexSelector {
    /// Sequence of simple selectors paired with the combinator leading from the previous part.
    parts: Vec<(Option<Combinator>, SimpleSelector)>,
    specificity: Specificity,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CssDeclaration {
    name: String,
    value: String,
    important: bool,
}

#[derive(Clone, Debug)]
struct CssRule {
    selectors: Vec<ComplexSelector>,
    declarations: Vec<CssDeclaration>,
}

/// Live viewport and color-scheme context used to evaluate CSS `@media` queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewportMediaContext {
    pub width: usize,
    pub height: usize,
    pub dark_mode: bool,
}

impl Default for ViewportMediaContext {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 800,
            dark_mode: false,
        }
    }
}

fn parse_media_len_px(raw: &str) -> Option<usize> {
    let t = raw.trim().to_ascii_lowercase();
    if t == "0" {
        return Some(0);
    }
    if let Some(num) = t.strip_suffix("px") {
        return num.trim().parse::<usize>().ok();
    }
    if let Some(num) = t.strip_suffix("rem").or_else(|| t.strip_suffix("em")) {
        return num.trim().parse::<usize>().ok().map(|v| v.saturating_mul(16));
    }
    None
}

fn eval_media_feature(feat: &str, ctx: ViewportMediaContext) -> bool {
    let inner = feat.trim().trim_start_matches('(').trim_end_matches(')').trim();
    let Some((raw_k, raw_v)) = inner.split_once(':') else {
        return false;
    };
    let k = raw_k.trim().to_ascii_lowercase();
    let v = raw_v.trim().to_ascii_lowercase();
    match k.as_str() {
        "max-width" => parse_media_len_px(&v).map_or(false, |px| ctx.width <= px),
        "min-width" => parse_media_len_px(&v).map_or(false, |px| ctx.width >= px),
        "max-height" => parse_media_len_px(&v).map_or(false, |px| ctx.height <= px),
        "min-height" => parse_media_len_px(&v).map_or(false, |px| ctx.height >= px),
        "prefers-color-scheme" => match v.as_str() {
            "dark" => ctx.dark_mode,
            "light" => !ctx.dark_mode,
            _ => false,
        },
        "orientation" => match v.as_str() {
            "landscape" => ctx.width >= ctx.height,
            "portrait" => ctx.height > ctx.width,
            _ => false,
        },
        _ => false,
    }
}

fn split_media_and_terms(branch: &str) -> Vec<&str> {
    let bytes = branch.as_bytes();
    let len = bytes.len();
    let mut terms = Vec::new();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    let mut i = 0usize;
    while i < len {
        let b = bytes[i];
        if b == b'(' {
            paren_depth += 1;
            i += 1;
        } else if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
            i += 1;
        } else if paren_depth == 0
            && i + 3 <= len
            && bytes[i..i + 3].eq_ignore_ascii_case(b"and")
            && (i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b')')
            && (i + 3 == len || bytes[i + 3].is_ascii_whitespace() || bytes[i + 3] == b'(')
        {
            let seg = branch[start..i].trim();
            if !seg.is_empty() {
                terms.push(seg);
            }
            i += 3;
            start = i;
        } else {
            i += 1;
        }
    }
    let tail = branch[start..].trim();
    if !tail.is_empty() {
        terms.push(tail);
    }
    terms
}

fn eval_single_media_query(raw: &str, ctx: ViewportMediaContext) -> bool {
    let mut q = raw.trim();
    if q.is_empty() {
        return true;
    }
    let mut negate = false;
    if q.len() >= 4 && q[..4].eq_ignore_ascii_case("not ") {
        negate = true;
        q = q[4..].trim();
    } else if q.len() >= 5 && q[..5].eq_ignore_ascii_case("only ") {
        q = q[5..].trim();
    }
    let terms = split_media_and_terms(q);
    if terms.is_empty() {
        return false;
    }
    let mut ok = true;
    for term in terms {
        let t = term.trim();
        let matched = if t.starts_with('(') && t.ends_with(')') {
            eval_media_feature(t, ctx)
        } else {
            let low = t.to_ascii_lowercase();
            matches!(low.as_str(), "all" | "screen")
        };
        if !matched {
            ok = false;
            break;
        }
    }
    if negate { !ok } else { ok }
}

/// Evaluates a pure-integer CSS `@media` query list (comma OR, `and` combinator, `not`/`only`).
/// Supports `screen`, `all`, `(max-width: Npx)`, `(min-width: Npx)`, `(max-height: Npx)`,
/// `(min-height: Npx)`, `(prefers-color-scheme: dark|light)`, and `(orientation: ...)`.
pub fn eval_media_query(query: &str, ctx: ViewportMediaContext) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return true;
    }
    let mut any = false;
    let bytes = trimmed.as_bytes();
    let mut start = 0usize;
    let mut paren_depth = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
        } else if b == b',' && paren_depth == 0 {
            if eval_single_media_query(&trimmed[start..i], ctx) {
                any = true;
                break;
            }
            start = i + 1;
        }
    }
    if !any {
        any = eval_single_media_query(&trimmed[start..], ctx);
    }
    any
}

fn split_at_rule_header_and_body(cleaned: &str, start: usize) -> Option<(&str, &str, usize)> {
    let bytes = cleaned.as_bytes();
    let len = bytes.len();
    let mut i = start;
    let mut quote: u8 = 0;
    while i < len {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < len {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            i += 1;
        } else if b == b';' {
            return None;
        } else if b == b'{' {
            let header = cleaned[start..i].trim();
            i += 1;
            let body_start = i;
            let mut depth = 1usize;
            while i < len && depth > 0 {
                let bb = bytes[i];
                if quote != 0 {
                    if bb == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if bb == quote {
                        quote = 0;
                    }
                    i += 1;
                    continue;
                } else if bb == b'"' || bb == b'\'' {
                    quote = bb;
                } else if bb == b'{' {
                    depth += 1;
                } else if bb == b'}' {
                    depth -= 1;
                    if depth == 0 {
                        let body = &cleaned[body_start..i];
                        return Some((header, body, i + 1));
                    }
                }
                i += 1;
            }
            return Some((header, &cleaned[body_start..len], len));
        } else {
            i += 1;
        }
    }
    None
}

/// Parsed CSS3 stylesheet containing ordered rule blocks.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    rules: Vec<CssRule>,
    viewport: ViewportMediaContext,
}

fn strip_css_comments(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                break;
            }
        } else {
            let ch = css[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn parse_simple_selector(token: &str) -> Option<SimpleSelector> {
    let s = token.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut tag = None;
    let mut ids = Vec::new();
    let mut classes = Vec::new();

    if bytes[0] == b'*' {
        i = 1;
    } else if bytes[0] != b'#' && bytes[0] != b'.' && bytes[0] != b':' {
        let start = i;
        while i < bytes.len() && bytes[i] != b'#' && bytes[i] != b'.' && bytes[i] != b':' {
            i += 1;
        }
        let raw_tag = &s[start..i];
        if !raw_tag.is_empty() {
            tag = Some(to_ascii_lower(raw_tag));
        }
    }

    while i < bytes.len() {
        let marker = bytes[i];
        i += 1;
        let start = i;
        while i < bytes.len() && bytes[i] != b'#' && bytes[i] != b'.' && bytes[i] != b':' {
            i += 1;
        }
        let ident = &s[start..i];
        if ident.is_empty() {
            continue;
        }
        match marker {
            b'#' => ids.push(String::from(ident)),
            b'.' => classes.push(String::from(ident)),
            _ => {}
        }
    }

    Some(SimpleSelector { tag, ids, classes })
}

fn parse_complex_selector(src: &str) -> Option<ComplexSelector> {
    let trimmed = src.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut spaced = String::with_capacity(trimmed.len() + 8);
    for ch in trimmed.chars() {
        if ch == '>' {
            spaced.push_str(" > ");
        } else {
            spaced.push(ch);
        }
    }

    let mut parts: Vec<(Option<Combinator>, SimpleSelector)> = Vec::new();
    let mut pending_comb: Option<Combinator> = None;

    for tok in spaced.split_ascii_whitespace() {
        if tok == ">" {
            pending_comb = Some(Combinator::Child);
            continue;
        }
        let simple = parse_simple_selector(tok)?;
        let comb = if parts.is_empty() {
            None
        } else {
            Some(pending_comb.unwrap_or(Combinator::Descendant))
        };
        pending_comb = None;
        parts.push((comb, simple));
    }

    if parts.is_empty() {
        return None;
    }

    let mut spec = Specificity(0, 0, 0);
    for (_, simple) in &parts {
        let s = simple.specificity();
        spec.0 = spec.0.saturating_add(s.0);
        spec.1 = spec.1.saturating_add(s.1);
        spec.2 = spec.2.saturating_add(s.2);
    }

    Some(ComplexSelector {
        parts,
        specificity: spec,
    })
}

fn parse_selector_list(src: &str) -> Vec<ComplexSelector> {
    let mut out = Vec::new();
    for piece in src.split(',') {
        if let Some(sel) = parse_complex_selector(piece) {
            out.push(sel);
        }
    }
    out
}

fn selector_matches(doc: &DomDocument, node_id: DomNodeId, sel: &ComplexSelector) -> bool {
    if node_id >= doc.nodes.len() || sel.parts.is_empty() {
        return false;
    }
    selector_matches_at(doc, node_id, sel, sel.parts.len() - 1)
}

fn selector_matches_at(
    doc: &DomDocument,
    node_id: DomNodeId,
    sel: &ComplexSelector,
    part_idx: usize,
) -> bool {
    if node_id >= doc.nodes.len() {
        return false;
    }
    let (comb, ref simple) = sel.parts[part_idx];
    if !simple.matches_node(&doc.nodes[node_id]) {
        return false;
    }
    if part_idx == 0 {
        return true;
    }

    match comb.unwrap_or(Combinator::Descendant) {
        Combinator::Child => {
            if let Some(pid) = doc.nodes[node_id].parent {
                selector_matches_at(doc, pid, sel, part_idx - 1)
            } else {
                false
            }
        }
        Combinator::Descendant => {
            let mut cur = doc.nodes[node_id].parent;
            while let Some(anc) = cur {
                if selector_matches_at(doc, anc, sel, part_idx - 1) {
                    return true;
                }
                cur = if anc < doc.nodes.len() {
                    doc.nodes[anc].parent
                } else {
                    None
                };
            }
            false
        }
    }
}

fn parse_declarations(block: &str) -> Vec<CssDeclaration> {
    let mut decls = Vec::new();
    for part in block.split(';') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(colon) = trimmed.find(':') else {
            continue;
        };
        let name = to_ascii_lower(trimmed[..colon].trim());
        let raw_val = trimmed[colon + 1..].trim();
        if name.is_empty() || raw_val.is_empty() {
            continue;
        }

        let (val_str, important) = if let Some(stripped) = strip_important_suffix(raw_val) {
            (stripped, true)
        } else {
            (raw_val, false)
        };

        decls.push(CssDeclaration {
            name,
            value: String::from(val_str),
            important,
        });
    }
    decls
}

fn strip_important_suffix(val: &str) -> Option<&str> {
    let lower = to_ascii_lower(val);
    if lower.ends_with("!important") {
        let cut = val.len().saturating_sub("!important".len());
        Some(val[..cut].trim_end())
    } else {
        None
    }
}

impl Stylesheet {
    /// Creates an empty stylesheet with default viewport `(1280, 800, light)`.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            rules: Vec::new(),
            viewport: ViewportMediaContext::default(),
        }
    }

    /// Parses CSS3 stylesheet rules (`selector { prop: val; }`).
    #[allow(dead_code)]
    pub fn parse_css(css: &str) -> Self {
        let mut sheet = Self::new();
        sheet.append_css(css);
        sheet
    }

    /// Parses CSS3 stylesheet rules evaluating `@media` queries against the live viewport.
    #[allow(dead_code)]
    pub fn parse_css_for_viewport(css: &str, width: usize, height: usize, dark_mode: bool) -> Self {
        let mut sheet = Self {
            rules: Vec::new(),
            viewport: ViewportMediaContext {
                width,
                height,
                dark_mode,
            },
        };
        sheet.append_css_depth(css, 0);
        sheet
    }

    /// Extracts all `<style>` blocks from a parsed [`DomDocument`] and parses them.
    #[allow(dead_code)]
    pub fn from_document(doc: &DomDocument) -> Self {
        let css = doc.extract_style_css();
        Self::parse_css(&css)
    }

    /// Appends additional CSS rules into this stylesheet.
    #[allow(dead_code)]
    pub fn append_css(&mut self, css: &str) {
        self.append_css_depth(css, 0);
    }

    /// Appends CSS rules while evaluating `@media` blocks against an explicit viewport context.
    #[allow(dead_code)]
    pub fn append_css_for_viewport(
        &mut self,
        css: &str,
        width: usize,
        height: usize,
        dark_mode: bool,
    ) {
        let prev = self.viewport;
        self.viewport = ViewportMediaContext {
            width,
            height,
            dark_mode,
        };
        self.append_css_depth(css, 0);
        self.viewport = prev;
    }

    fn append_css_depth(&mut self, css: &str, recursion_depth: usize) {
        if recursion_depth > 4 {
            return;
        }
        let cleaned = strip_css_comments(css);
        let bytes = cleaned.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        while i < len {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                break;
            }

            // Evaluate @media blocks against the active viewport; skip other @-rules safely.
            if bytes[i] == b'@' {
                if let Some((hdr, body, next_i)) = split_at_rule_header_and_body(&cleaned, i) {
                    let is_media = hdr.len() >= 6
                        && hdr[..6].eq_ignore_ascii_case("@media")
                        && (hdr.len() == 6
                            || hdr.as_bytes()[6].is_ascii_whitespace()
                            || hdr.as_bytes()[6] == b'(');
                    if is_media {
                        if eval_media_query(&hdr[6..], self.viewport) {
                            self.append_css_depth(body, recursion_depth + 1);
                        }
                    }
                    i = next_i;
                    continue;
                }
                let mut depth = 0usize;
                while i < len {
                    if bytes[i] == b';' && depth == 0 {
                        i += 1;
                        break;
                    } else if bytes[i] == b'{' {
                        depth += 1;
                        i += 1;
                    } else if bytes[i] == b'}' {
                        i += 1;
                        if depth <= 1 {
                            break;
                        }
                        depth -= 1;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }

            let sel_start = i;
            while i < len && bytes[i] != b'{' {
                i += 1;
            }
            if i >= len {
                break;
            }
            let sel_str = &cleaned[sel_start..i];
            i += 1; // skip '{'

            let decl_start = i;
            let mut brace_depth = 1usize;
            while i < len && brace_depth > 0 {
                if bytes[i] == b'{' {
                    brace_depth += 1;
                } else if bytes[i] == b'}' {
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        break;
                    }
                }
                i += 1;
            }
            let decl_str = &cleaned[decl_start..i];
            if i < len && bytes[i] == b'}' {
                i += 1;
            }

            let selectors = parse_selector_list(sel_str);
            let declarations = parse_declarations(decl_str);
            if !selectors.is_empty() && !declarations.is_empty() {
                self.rules.push(CssRule {
                    selectors,
                    declarations,
                });
            }
        }
    }

    /// Returns the number of parsed CSS rule blocks.
    #[allow(dead_code)]
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }
}

fn parse_px_value(val: &str) -> Option<i32> {
    let tok = val.split_ascii_whitespace().next()?;
    let lower = to_ascii_lower(tok);
    if lower == "auto" || lower == "none" {
        return None;
    }
    let num_str = lower.strip_suffix("px").unwrap_or(&lower);
    num_str.parse::<i32>().ok()
}

fn parse_alpha_component(raw: &str) -> Option<u8> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(dot) = s.find('.') {
        let int_part = s[..dot].parse::<u32>().ok()?;
        let frac_str = &s[dot + 1..];
        let mut scale = 1u32;
        let mut frac = 0u32;
        for b in frac_str.bytes().take(4) {
            if !b.is_ascii_digit() {
                return None;
            }
            frac = frac * 10 + u32::from(b - b'0');
            scale *= 10;
        }
        let total = int_part.saturating_mul(scale).saturating_add(frac);
        if total >= scale {
            return Some(255);
        }
        let alpha = (total.saturating_mul(255) + scale / 2) / scale;
        Some(alpha.min(255) as u8)
    } else {
        let n = s.parse::<u32>().ok()?;
        if n == 0 {
            Some(0)
        } else if n == 1 {
            Some(255)
        } else {
            Some(n.min(255) as u8)
        }
    }
}

fn parse_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_css_color(raw: &str) -> Option<Option<u32>> {
    let lower = to_ascii_lower(raw.trim());
    let first_tok = lower.split_ascii_whitespace().next().unwrap_or("");
    if first_tok == "transparent" || first_tok == "none" {
        return Some(None);
    }

    if let Some(hex) = first_tok.strip_prefix('#') {
        let b = hex.as_bytes();
        let argb = match b.len() {
            3 => {
                let r = parse_hex_nibble(b[0])? * 17;
                let g = parse_hex_nibble(b[1])? * 17;
                let bl = parse_hex_nibble(b[2])? * 17;
                0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(bl)
            }
            4 => {
                let r = parse_hex_nibble(b[0])? * 17;
                let g = parse_hex_nibble(b[1])? * 17;
                let bl = parse_hex_nibble(b[2])? * 17;
                let a = parse_hex_nibble(b[3])? * 17;
                (u32::from(a) << 24) | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(bl)
            }
            6 => {
                let rgb = u32::from_str_radix(hex, 16).ok()?;
                0xFF00_0000 | rgb
            }
            8 => {
                let rgba = u32::from_str_radix(hex, 16).ok()?;
                let r = (rgba >> 24) & 0xFF;
                let g = (rgba >> 16) & 0xFF;
                let bl = (rgba >> 8) & 0xFF;
                let a = rgba & 0xFF;
                (a << 24) | (r << 16) | (g << 8) | bl
            }
            _ => return None,
        };
        return Some(Some(argb));
    }

    if let Some(inner) = lower
        .strip_prefix("rgb(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let mut parts = inner.split(',').map(|p| p.trim());
        let r = parts.next()?.parse::<u32>().ok()?.min(255);
        let g = parts.next()?.parse::<u32>().ok()?.min(255);
        let b = parts.next()?.parse::<u32>().ok()?.min(255);
        return Some(Some(0xFF00_0000 | (r << 16) | (g << 8) | b));
    }

    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let mut parts = inner.split(',').map(|p| p.trim());
        let r = parts.next()?.parse::<u32>().ok()?.min(255);
        let g = parts.next()?.parse::<u32>().ok()?.min(255);
        let b = parts.next()?.parse::<u32>().ok()?.min(255);
        let a = u32::from(parse_alpha_component(parts.next()?)?);
        return Some(Some((a << 24) | (r << 16) | (g << 8) | b));
    }

    let named = match first_tok {
        "black" => 0xFF00_0000,
        "white" => 0xFFFF_FFFF,
        "red" => 0xFFFF_0000,
        "green" => 0xFF00_8000,
        "lime" => 0xFF00_FF00,
        "blue" => 0xFF00_00FF,
        "yellow" => 0xFFFF_FF00,
        "cyan" | "aqua" => 0xFF00_FFFF,
        "magenta" | "fuchsia" => 0xFFFF_00FF,
        "gray" | "grey" => 0xFF80_8080,
        "silver" => 0xFFC0_C0C0,
        "orange" => 0xFFFF_A500,
        "purple" => 0xFF80_0080,
        "navy" => 0xFF00_0080,
        "teal" => 0xFF00_8080,
        "maroon" => 0xFF80_0000,
        "olive" => 0xFF80_8000,
        "pink" => 0xFFFF_C0CB,
        "slate" => 0xFF47_5569,
        _ => return None,
    };
    Some(Some(named))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CascadePriority {
    important: bool,
    inline: bool,
    specificity: Specificity,
    order: u32,
}

impl Ord for CascadePriority {
    fn cmp(&self, other: &Self) -> Ordering {
        self.important
            .cmp(&other.important)
            .then_with(|| self.inline.cmp(&other.inline))
            .then_with(|| self.specificity.cmp(&other.specificity))
            .then_with(|| self.order.cmp(&other.order))
    }
}

impl PartialOrd for CascadePriority {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawDisplay {
    Block,
    Flex,
    FlexRow,
    FlexCol,
    Grid,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlexDir {
    Row,
    Column,
}

#[derive(Default)]
struct CascadeState {
    display: Option<(CascadePriority, RawDisplay)>,
    flex_dir: Option<(CascadePriority, FlexDir)>,
    color: Option<(CascadePriority, u32)>,
    bg_color: Option<(CascadePriority, Option<u32>)>,
    width: Option<(CascadePriority, Option<i32>)>,
    height: Option<(CascadePriority, Option<i32>)>,
    padding: Option<(CascadePriority, i32)>,
    margin: Option<(CascadePriority, i32)>,
    gap: Option<(CascadePriority, i32)>,
    border_radius: Option<(CascadePriority, i32)>,
    font_size: Option<(CascadePriority, i32)>,
    grid_columns: Option<(CascadePriority, i32)>,
}

fn parse_grid_columns(val: &str) -> Option<i32> {
    let lower = to_ascii_lower(val.trim());
    if lower.is_empty() {
        return None;
    }
    if let Some(inner) = lower
        .strip_prefix("repeat(")
        .and_then(|s| s.strip_suffix(')'))
    {
        if let Some(first) = inner.split(',').next() {
            if let Ok(n) = first.trim().parse::<i32>() {
                return Some(n.clamp(1, 12));
            }
        }
    }
    let count = lower.split_ascii_whitespace().count();
    if count > 0 {
        Some((count as i32).clamp(1, 12))
    } else {
        None
    }
}

fn update_slot<T>(slot: &mut Option<(CascadePriority, T)>, prio: CascadePriority, val: T) {
    let should_replace = match slot {
        None => true,
        Some((prev, _)) => prio >= *prev,
    };
    if should_replace {
        *slot = Some((prio, val));
    }
}

fn apply_declaration_to_state(state: &mut CascadeState, decl: &CssDeclaration, prio: CascadePriority) {
    match decl.name.as_str() {
        "display" => {
            let v = to_ascii_lower(decl.value.trim());
            let parsed = match v.as_str() {
                "block" | "inline" | "inline-block" => Some(RawDisplay::Block),
                "flex" => Some(RawDisplay::Flex),
                "flex-row" => Some(RawDisplay::FlexRow),
                "flex-col" | "flex-column" => Some(RawDisplay::FlexCol),
                "grid" => Some(RawDisplay::Grid),
                "none" => Some(RawDisplay::None),
                _ => None,
            };
            if let Some(d) = parsed {
                update_slot(&mut state.display, prio, d);
            }
        }
        "flex-direction" => {
            let v = to_ascii_lower(decl.value.trim());
            match v.as_str() {
                "row" | "row-reverse" => update_slot(&mut state.flex_dir, prio, FlexDir::Row),
                "column" | "col" | "column-reverse" => {
                    update_slot(&mut state.flex_dir, prio, FlexDir::Column)
                }
                _ => {}
            }
        }
        "color" => {
            if let Some(Some(argb)) = parse_css_color(&decl.value) {
                update_slot(&mut state.color, prio, argb);
            }
        }
        "background-color" | "background" => {
            if let Some(opt_argb) = parse_css_color(&decl.value) {
                update_slot(&mut state.bg_color, prio, opt_argb);
            }
        }
        "width" => {
            let trimmed = to_ascii_lower(decl.value.trim());
            if trimmed == "auto" {
                update_slot(&mut state.width, prio, None);
            } else if let Some(px) = parse_px_value(&decl.value) {
                update_slot(&mut state.width, prio, Some(px.max(0)));
            }
        }
        "height" => {
            let trimmed = to_ascii_lower(decl.value.trim());
            if trimmed == "auto" {
                update_slot(&mut state.height, prio, None);
            } else if let Some(px) = parse_px_value(&decl.value) {
                update_slot(&mut state.height, prio, Some(px.max(0)));
            }
        }
        "padding" => {
            if let Some(px) = parse_px_value(&decl.value) {
                update_slot(&mut state.padding, prio, px.max(0));
            }
        }
        "margin" => {
            if let Some(px) = parse_px_value(&decl.value) {
                update_slot(&mut state.margin, prio, px.max(0));
            }
        }
        "gap" => {
            if let Some(px) = parse_px_value(&decl.value) {
                update_slot(&mut state.gap, prio, px.max(0));
            }
        }
        "border-radius" => {
            if let Some(px) = parse_px_value(&decl.value) {
                update_slot(&mut state.border_radius, prio, px.max(0));
            }
        }
        "font-size" => {
            if let Some(px) = parse_px_value(&decl.value) {
                update_slot(&mut state.font_size, prio, px.clamp(6, 96));
            }
        }
        "grid-template-columns" => {
            if let Some(cols) = parse_grid_columns(&decl.value) {
                update_slot(&mut state.grid_columns, prio, cols);
            }
        }
        _ => {}
    }
}

/// Computes cascaded and inherited [`ComputedStyle`] for every node in `doc`.
///
/// Automatically extracts embedded `<style>` blocks from `doc`, layers `sheet` rules
/// using W3C specificity `(ids, classes, tags)` + source order, applies inline `style="..."`
/// with highest author specificity, and inherits `color` and `font_size` from parent nodes.
#[allow(dead_code)]
pub fn compute_styles(doc: &DomDocument, sheet: &Stylesheet) -> Vec<ComputedStyle> {
    let mut styles = vec![ComputedStyle::default(); doc.nodes.len()];
    let embedded = Stylesheet::from_document(doc);

    // Build combined ordered rule view (embedded <style> rules followed by external sheet rules)
    let mut combined_rules: Vec<&CssRule> =
        Vec::with_capacity(embedded.rules.len() + sheet.rules.len());
    for r in &embedded.rules {
        combined_rules.push(r);
    }
    for r in &sheet.rules {
        combined_rules.push(r);
    }

    for nid in doc.preorder_nodes() {
        let parent_style = doc.nodes[nid]
            .parent
            .and_then(|pid| styles.get(pid).copied());

        let mut base = ComputedStyle::default();
        if let Some(ps) = parent_style {
            base.color = ps.color;
            base.font_size = ps.font_size;
        }

        match doc.nodes[nid].kind {
            DomNodeKind::Document => {
                base.display = DisplayMode::Block;
                styles[nid] = base;
            }
            DomNodeKind::Text(_) => {
                if let Some(ps) = parent_style {
                    if ps.display == DisplayMode::None {
                        base.display = DisplayMode::None;
                    }
                }
                styles[nid] = base;
            }
            DomNodeKind::Element {
                ref tag,
                ref inline_style,
                ..
            } => {
                if is_non_rendered_element(tag) {
                    base.display = DisplayMode::None;
                }

                let mut cascade = CascadeState::default();
                let mut decl_order: u32 = 0;

                for rule in &combined_rules {
                    let mut best_spec: Option<Specificity> = None;
                    for sel in &rule.selectors {
                        if selector_matches(doc, nid, sel) {
                            best_spec = match best_spec {
                                None => Some(sel.specificity),
                                Some(prev) => Some(prev.max(sel.specificity)),
                            };
                        }
                    }
                    if let Some(spec) = best_spec {
                        for decl in &rule.declarations {
                            decl_order = decl_order.saturating_add(1);
                            let prio = CascadePriority {
                                important: decl.important,
                                inline: false,
                                specificity: spec,
                                order: decl_order,
                            };
                            apply_declaration_to_state(&mut cascade, decl, prio);
                        }
                    }
                }

                if !inline_style.is_empty() {
                    let inline_decls = parse_declarations(inline_style);
                    for decl in &inline_decls {
                        decl_order = decl_order.saturating_add(1);
                        let prio = CascadePriority {
                            important: decl.important,
                            inline: true,
                            specificity: Specificity(u16::MAX, u16::MAX, u16::MAX),
                            order: decl_order,
                        };
                        apply_declaration_to_state(&mut cascade, decl, prio);
                    }
                }

                if let Some((_, raw_disp)) = cascade.display {
                    base.display = match raw_disp {
                        RawDisplay::Block => DisplayMode::Block,
                        RawDisplay::None => DisplayMode::None,
                        RawDisplay::Flex => match cascade.flex_dir {
                            Some((_, FlexDir::Column)) => DisplayMode::FlexCol,
                            _ => DisplayMode::FlexRow,
                        },
                        RawDisplay::FlexRow => match cascade.flex_dir {
                            Some((_, FlexDir::Column)) => DisplayMode::FlexCol,
                            _ => DisplayMode::FlexRow,
                        },
                        RawDisplay::FlexCol => match cascade.flex_dir {
                            Some((_, FlexDir::Row)) => DisplayMode::FlexRow,
                            _ => DisplayMode::FlexCol,
                        },
                        RawDisplay::Grid => DisplayMode::Grid,
                    };
                }

                if let Some((_, c)) = cascade.color {
                    base.color = c;
                }
                if let Some((_, bg)) = cascade.bg_color {
                    base.bg_color = bg;
                }
                if let Some((_, w)) = cascade.width {
                    base.width = w;
                }
                if let Some((_, h)) = cascade.height {
                    base.height = h;
                }
                if let Some((_, p)) = cascade.padding {
                    base.padding = p;
                }
                if let Some((_, m)) = cascade.margin {
                    base.margin = m;
                }
                if let Some((_, g)) = cascade.gap {
                    base.gap = g;
                }
                if let Some((_, r)) = cascade.border_radius {
                    base.border_radius = r;
                }
                if let Some((_, fs)) = cascade.font_size {
                    base.font_size = fs;
                }
                if let Some((_, gc)) = cascade.grid_columns {
                    base.grid_columns = gc;
                }

                styles[nid] = base;
            }
        }
    }

    styles
}

// ============================================================================
// 3. Pure-Integer Box Layout Tree, Hit-Testing & DisplayList Rasterizer
// ============================================================================

/// Axis-aligned integer bounding rectangle in viewport pixel coordinates.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayoutRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl LayoutRect {
    /// Returns `true` if integer point `(px, py)` falls inside `[x, x + w) x [y, y + h)`.
    #[allow(dead_code)]
    pub fn contains(&self, px: i32, py: i32) -> bool {
        if self.w <= 0 || self.h <= 0 {
            return false;
        }
        px >= self.x
            && py >= self.y
            && px < self.x.saturating_add(self.w)
            && py < self.y.saturating_add(self.h)
    }
}

/// Laid-out DOM element box with resolved pixel rect and computed style.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayoutBox {
    pub node: DomNodeId,
    pub rect: LayoutRect,
    pub style: ComputedStyle,
}

const MAX_LAYOUT_DEPTH: usize = 128;

fn style_for(styles: &[ComputedStyle], id: DomNodeId) -> ComputedStyle {
    styles.get(id).copied().unwrap_or_default()
}

fn glyph_scale(font_size: i32) -> i32 {
    (font_size.max(8) / 8).max(1)
}

fn measure_text_px(text: &str, font_size: i32) -> (i32, i32) {
    if text.is_empty() {
        return (0, 0);
    }
    let scale = glyph_scale(font_size);
    let cell = 8i32.saturating_mul(scale);
    let mut max_cols: i32 = 0;
    let mut cur_cols: i32 = 0;
    let mut lines: i32 = 1;
    for ch in text.chars() {
        if ch == '\n' {
            if cur_cols > max_cols {
                max_cols = cur_cols;
            }
            cur_cols = 0;
            lines = lines.saturating_add(1);
        } else {
            cur_cols = cur_cols.saturating_add(1);
        }
    }
    if cur_cols > max_cols {
        max_cols = cur_cols;
    }
    let w = max_cols.saturating_mul(cell);
    let h = lines.saturating_mul(cell.max(font_size.max(8)));
    (w, h)
}

fn is_visible_element(doc: &DomDocument, styles: &[ComputedStyle], nid: DomNodeId) -> bool {
    if nid >= doc.nodes.len() {
        return false;
    }
    match doc.nodes[nid].kind {
        DomNodeKind::Element { ref tag, .. } => {
            !is_non_rendered_element(tag) && style_for(styles, nid).display != DisplayMode::None
        }
        _ => false,
    }
}

fn intrinsic_element_width(
    doc: &DomDocument,
    styles: &[ComputedStyle],
    nid: DomNodeId,
    max_w: i32,
    depth: usize,
) -> i32 {
    if depth >= MAX_LAYOUT_DEPTH || !is_visible_element(doc, styles, nid) {
        return 0;
    }
    let st = style_for(styles, nid);
    if let Some(explicit_w) = st.width {
        return explicit_w.max(0);
    }

    let direct_txt = doc.direct_text(nid);
    let (txt_w, _) = measure_text_px(&direct_txt, st.font_size);

    let mut children_w: i32 = 0;
    let mut visible_count: i32 = 0;
    for &cid in &doc.nodes[nid].children {
        if !is_visible_element(doc, styles, cid) {
            continue;
        }
        let cst = style_for(styles, cid);
        let cw = intrinsic_element_width(doc, styles, cid, max_w, depth + 1);
        let outer_w = cw.saturating_add(cst.margin.saturating_mul(2));
        if st.display == DisplayMode::FlexRow {
            if visible_count > 0 {
                children_w = children_w.saturating_add(st.gap);
            }
            children_w = children_w.saturating_add(outer_w);
        } else if outer_w > children_w {
            children_w = outer_w;
        }
        visible_count = visible_count.saturating_add(1);
    }

    let inner_w = txt_w.max(children_w);
    let total = inner_w.saturating_add(st.padding.saturating_mul(2));
    if max_w > 0 && total > max_w {
        max_w
    } else {
        total
    }
}

fn layout_element(
    doc: &DomDocument,
    styles: &[ComputedStyle],
    nid: DomNodeId,
    x: i32,
    y: i32,
    w: i32,
    out: &mut Vec<LayoutBox>,
    depth: usize,
) -> LayoutRect {
    if depth >= MAX_LAYOUT_DEPTH || !is_visible_element(doc, styles, nid) {
        return LayoutRect { x, y, w: 0, h: 0 };
    }

    let st = style_for(styles, nid);
    let box_w = w.max(0);
    let my_idx = out.len();
    out.push(LayoutBox {
        node: nid,
        rect: LayoutRect {
            x,
            y,
            w: box_w,
            h: 0,
        },
        style: st,
    });

    let pad = st.padding.max(0);
    let content_x = x.saturating_add(pad);
    let content_y = y.saturating_add(pad);
    let content_w = (box_w - pad.saturating_mul(2)).max(0);

    let direct_txt = doc.direct_text(nid);
    let (_, txt_h) = measure_text_px(&direct_txt, st.font_size);

    let visible_children: Vec<DomNodeId> = doc.nodes[nid]
        .children
        .iter()
        .copied()
        .filter(|&cid| is_visible_element(doc, styles, cid))
        .collect();

    let text_block_h = if txt_h > 0 && !visible_children.is_empty() {
        txt_h.saturating_add(st.gap.max(2))
    } else {
        txt_h
    };

    let content_h = match st.display {
        DisplayMode::FlexRow => {
            let mut cur_x = content_x;
            let row_y = content_y.saturating_add(text_block_h);
            let mut max_child_outer_h: i32 = 0;

            for (idx, &cid) in visible_children.iter().enumerate() {
                let cst = style_for(styles, cid);
                if idx > 0 {
                    cur_x = cur_x.saturating_add(st.gap.max(0));
                }
                let cm = cst.margin.max(0);
                cur_x = cur_x.saturating_add(cm);
                let child_w = match cst.width {
                    Some(ew) => ew.max(0),
                    None => intrinsic_element_width(doc, styles, cid, content_w, depth + 1),
                };
                let child_y = row_y.saturating_add(cm);
                let crect = layout_element(doc, styles, cid, cur_x, child_y, child_w, out, depth + 1);
                cur_x = cur_x.saturating_add(crect.w).saturating_add(cm);
                let outer_h = crect.h.saturating_add(cm.saturating_mul(2));
                if outer_h > max_child_outer_h {
                    max_child_outer_h = outer_h;
                }
            }
            text_block_h.saturating_add(max_child_outer_h)
        }
        DisplayMode::Block | DisplayMode::FlexCol => {
            let mut cur_y = content_y.saturating_add(text_block_h);
            for (idx, &cid) in visible_children.iter().enumerate() {
                let cst = style_for(styles, cid);
                if idx > 0 && st.display == DisplayMode::FlexCol {
                    cur_y = cur_y.saturating_add(st.gap.max(0));
                }
                let cm = cst.margin.max(0);
                cur_y = cur_y.saturating_add(cm);
                let child_x = content_x.saturating_add(cm);
                let avail_w = (content_w - cm.saturating_mul(2)).max(0);
                let child_w = cst.width.unwrap_or(avail_w).max(0);
                let crect = layout_element(doc, styles, cid, child_x, cur_y, child_w, out, depth + 1);
                cur_y = cur_y.saturating_add(crect.h).saturating_add(cm);
            }
            (cur_y - content_y).max(txt_h)
        }
        DisplayMode::Grid => {
            let cols = st.grid_columns.max(1);
            let gap = st.gap.max(0);
            let total_gaps = gap.saturating_mul(cols.saturating_sub(1));
            let cell_w = ((content_w - total_gaps).max(0)) / cols;
            let mut cur_y = content_y.saturating_add(text_block_h);
            let mut row_max_h: i32 = 0;

            for (idx, &cid) in visible_children.iter().enumerate() {
                let col = (idx as i32) % cols;
                if idx > 0 && col == 0 {
                    cur_y = cur_y.saturating_add(row_max_h).saturating_add(gap);
                    row_max_h = 0;
                }
                let cst = style_for(styles, cid);
                let cm = cst.margin.max(0);
                let cell_x = content_x.saturating_add(col.saturating_mul(cell_w.saturating_add(gap)));
                let avail_w = (cell_w - cm.saturating_mul(2)).max(0);
                let child_w = cst.width.unwrap_or(avail_w).max(0);
                let crect = layout_element(
                    doc,
                    styles,
                    cid,
                    cell_x.saturating_add(cm),
                    cur_y.saturating_add(cm),
                    child_w,
                    out,
                    depth + 1,
                );
                let outer_h = crect.h.saturating_add(cm.saturating_mul(2));
                if outer_h > row_max_h {
                    row_max_h = outer_h;
                }
            }
            cur_y = cur_y.saturating_add(row_max_h);
            (cur_y - content_y).max(txt_h)
        }
        DisplayMode::None => 0,
    };

    let auto_h = content_h.saturating_add(pad.saturating_mul(2));
    let final_h = st.height.unwrap_or(auto_h).max(0);
    out[my_idx].rect.h = final_h;
    out[my_idx].rect
}

/// Computes pure-integer box layout in painter's preorder (`parent` before `children`).
///
/// Handles `Block`, `FlexRow`, `FlexCol`, `DisplayMode::None`, `padding`, `margin`, and `gap`.
#[allow(dead_code)]
pub fn compute_layout(
    doc: &DomDocument,
    styles: &[ComputedStyle],
    viewport_w: i32,
    viewport_h: i32,
) -> Vec<LayoutBox> {
    let vp_w = viewport_w.max(0);
    let _vp_h = viewport_h.max(0);
    let mut boxes = Vec::new();
    if doc.root >= doc.nodes.len() {
        return boxes;
    }

    let mut cur_y: i32 = 0;
    let top_children = doc.nodes[doc.root].children.clone();
    for cid in top_children {
        if !is_visible_element(doc, styles, cid) {
            continue;
        }
        let cst = style_for(styles, cid);
        let cm = cst.margin.max(0);
        cur_y = cur_y.saturating_add(cm);
        let child_x = cm;
        let avail_w = (vp_w - cm.saturating_mul(2)).max(0);
        let child_w = cst.width.unwrap_or(avail_w).max(0);
        let crect = layout_element(doc, styles, cid, child_x, cur_y, child_w, &mut boxes, 0);
        cur_y = cur_y.saturating_add(crect.h).saturating_add(cm);
    }

    boxes
}

/// Returns the deepest / last-painted [`DomNodeId`] whose layout box contains `(x, y)`.
#[allow(dead_code)]
pub fn hit_test(boxes: &[LayoutBox], x: i32, y: i32) -> Option<DomNodeId> {
    for b in boxes.iter().rev() {
        if b.rect.contains(x, y) {
            return Some(b.node);
        }
    }
    None
}

/// Display list paint primitive for software ARGB rasterization.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayCommand {
    FillRect {
        rect: LayoutRect,
        color: u32,
        radius: i32,
    },
    DrawText {
        x: i32,
        y: i32,
        text: String,
        color: u32,
        size: i32,
    },
}

/// Converts a laid-out box tree and DOM document into an ordered display list.
#[allow(dead_code)]
pub fn build_display_list(doc: &DomDocument, boxes: &[LayoutBox]) -> Vec<DisplayCommand> {
    let mut cmds = Vec::new();
    for b in boxes {
        if let Some(bg) = b.style.bg_color {
            if b.rect.w > 0 && b.rect.h > 0 && ((bg >> 24) & 0xFF) != 0 {
                cmds.push(DisplayCommand::FillRect {
                    rect: b.rect,
                    color: bg,
                    radius: b.style.border_radius.max(0),
                });
            }
        }
        let txt = doc.direct_text(b.node);
        if !txt.is_empty() && ((b.style.color >> 24) & 0xFF) != 0 {
            let pad = b.style.padding.max(0);
            cmds.push(DisplayCommand::DrawText {
                x: b.rect.x.saturating_add(pad),
                y: b.rect.y.saturating_add(pad),
                text: txt,
                color: b.style.color,
                size: b.style.font_size.max(8),
            });
        }
    }
    cmds
}

/// Self-contained 8x8 ASCII bitmap font (0x20..=0x7E) for standalone `#![no_std]` rasterization.
const WEB_FONT_8X8: [[u8; 8]; 95] = [
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // ' '
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x00, 0x18, 0x00], // '!'
    [0x6C, 0x6C, 0x48, 0x00, 0x00, 0x00, 0x00, 0x00], // '"'
    [0x36, 0x36, 0x7F, 0x36, 0x7F, 0x36, 0x36, 0x00], // '#'
    [0x18, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x18, 0x00], // '$'
    [0x62, 0x64, 0x08, 0x10, 0x26, 0x46, 0x00, 0x00], // '%'
    [0x38, 0x44, 0x38, 0x54, 0x4A, 0x44, 0x3A, 0x00], // '&'
    [0x18, 0x18, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00], // '\''
    [0x0C, 0x18, 0x30, 0x30, 0x30, 0x18, 0x0C, 0x00], // '('
    [0x30, 0x18, 0x0C, 0x0C, 0x0C, 0x18, 0x30, 0x00], // ')'
    [0x00, 0x66, 0x3C, 0xFF, 0x3C, 0x66, 0x00, 0x00], // '*'
    [0x00, 0x18, 0x18, 0x7E, 0x18, 0x18, 0x00, 0x00], // '+'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x30], // ','
    [0x00, 0x00, 0x00, 0x7E, 0x00, 0x00, 0x00, 0x00], // '-'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x18, 0x18, 0x00], // '.'
    [0x06, 0x0C, 0x18, 0x30, 0x60, 0xC0, 0x80, 0x00], // '/'
    [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0x00], // '0'
    [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0x00], // '1'
    [0x3C, 0x66, 0x06, 0x1C, 0x30, 0x60, 0x7E, 0x00], // '2'
    [0x3C, 0x66, 0x06, 0x1C, 0x06, 0x66, 0x3C, 0x00], // '3'
    [0x0C, 0x1C, 0x3C, 0x6C, 0x7E, 0x0C, 0x0C, 0x00], // '4'
    [0x7E, 0x60, 0x7C, 0x06, 0x06, 0x66, 0x3C, 0x00], // '5'
    [0x3C, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x3C, 0x00], // '6'
    [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x30, 0x30, 0x00], // '7'
    [0x3C, 0x66, 0x66, 0x3C, 0x66, 0x66, 0x3C, 0x00], // '8'
    [0x3C, 0x66, 0x66, 0x3E, 0x06, 0x0C, 0x38, 0x00], // '9'
    [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x00, 0x00], // ':'
    [0x00, 0x18, 0x18, 0x00, 0x18, 0x18, 0x30, 0x00], // ';'
    [0x0C, 0x18, 0x30, 0x60, 0x30, 0x18, 0x0C, 0x00], // '<'
    [0x00, 0x00, 0x7E, 0x00, 0x7E, 0x00, 0x00, 0x00], // '='
    [0x30, 0x18, 0x0C, 0x06, 0x0C, 0x18, 0x30, 0x00], // '>'
    [0x3C, 0x66, 0x06, 0x0C, 0x18, 0x00, 0x18, 0x00], // '?'
    [0x3C, 0x66, 0x6E, 0x6E, 0x6C, 0x60, 0x3E, 0x00], // '@'
    [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x00], // 'A'
    [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0x00], // 'B'
    [0x3C, 0x66, 0x60, 0x60, 0x60, 0x66, 0x3C, 0x00], // 'C'
    [0x78, 0x6C, 0x66, 0x66, 0x66, 0x6C, 0x78, 0x00], // 'D'
    [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x7E, 0x00], // 'E'
    [0x7E, 0x60, 0x60, 0x78, 0x60, 0x60, 0x60, 0x00], // 'F'
    [0x3C, 0x66, 0x60, 0x6E, 0x66, 0x66, 0x3E, 0x00], // 'G'
    [0x66, 0x66, 0x66, 0x7E, 0x66, 0x66, 0x66, 0x00], // 'H'
    [0x3C, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00], // 'I'
    [0x1E, 0x0C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38, 0x00], // 'J'
    [0x66, 0x6C, 0x78, 0x70, 0x78, 0x6C, 0x66, 0x00], // 'K'
    [0x60, 0x60, 0x60, 0x60, 0x60, 0x60, 0x7E, 0x00], // 'L'
    [0xC6, 0xEE, 0xFE, 0xD6, 0xC6, 0xC6, 0xC6, 0x00], // 'M'
    [0x66, 0x76, 0x7E, 0x7E, 0x6E, 0x66, 0x66, 0x00], // 'N'
    [0x3C, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00], // 'O'
    [0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60, 0x60, 0x00], // 'P'
    [0x3C, 0x66, 0x66, 0x66, 0x6A, 0x6C, 0x36, 0x00], // 'Q'
    [0x7C, 0x66, 0x66, 0x7C, 0x6C, 0x66, 0x66, 0x00], // 'R'
    [0x3C, 0x66, 0x60, 0x3C, 0x06, 0x66, 0x3C, 0x00], // 'S'
    [0x7E, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00], // 'T'
    [0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x00], // 'U'
    [0x66, 0x66, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00], // 'V'
    [0xC6, 0xC6, 0xC6, 0xD6, 0xFE, 0xEE, 0xC6, 0x00], // 'W'
    [0x66, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x66, 0x00], // 'X'
    [0x66, 0x66, 0x66, 0x3C, 0x18, 0x18, 0x18, 0x00], // 'Y'
    [0x7E, 0x06, 0x0C, 0x18, 0x30, 0x60, 0x7E, 0x00], // 'Z'
    [0x3C, 0x30, 0x30, 0x30, 0x30, 0x30, 0x3C, 0x00], // '['
    [0xC0, 0x60, 0x30, 0x18, 0x0C, 0x06, 0x02, 0x00], // '\\'
    [0x3C, 0x0C, 0x0C, 0x0C, 0x0C, 0x0C, 0x3C, 0x00], // ']'
    [0x18, 0x3C, 0x66, 0x00, 0x00, 0x00, 0x00, 0x00], // '^'
    [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xFF], // '_'
    [0x30, 0x18, 0x0C, 0x00, 0x00, 0x00, 0x00, 0x00], // '`'
    [0x00, 0x00, 0x3C, 0x06, 0x3E, 0x66, 0x3E, 0x00], // 'a'
    [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x7C, 0x00], // 'b'
    [0x00, 0x00, 0x3C, 0x60, 0x60, 0x60, 0x3C, 0x00], // 'c'
    [0x06, 0x06, 0x3E, 0x66, 0x66, 0x66, 0x3E, 0x00], // 'd'
    [0x00, 0x00, 0x3C, 0x66, 0x7E, 0x60, 0x3C, 0x00], // 'e'
    [0x1C, 0x30, 0x7C, 0x30, 0x30, 0x30, 0x30, 0x00], // 'f'
    [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x3C], // 'g'
    [0x60, 0x60, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00], // 'h'
    [0x18, 0x00, 0x38, 0x18, 0x18, 0x18, 0x3C, 0x00], // 'i'
    [0x0C, 0x00, 0x1C, 0x0C, 0x0C, 0x6C, 0x6C, 0x38], // 'j'
    [0x60, 0x60, 0x66, 0x6C, 0x78, 0x6C, 0x66, 0x00], // 'k'
    [0x38, 0x18, 0x18, 0x18, 0x18, 0x18, 0x3C, 0x00], // 'l'
    [0x00, 0x00, 0xEC, 0xFE, 0xD6, 0xC6, 0xC6, 0x00], // 'm'
    [0x00, 0x00, 0x7C, 0x66, 0x66, 0x66, 0x66, 0x00], // 'n'
    [0x00, 0x00, 0x3C, 0x66, 0x66, 0x66, 0x3C, 0x00], // 'o'
    [0x00, 0x00, 0x7C, 0x66, 0x66, 0x7C, 0x60, 0x60], // 'p'
    [0x00, 0x00, 0x3E, 0x66, 0x66, 0x3E, 0x06, 0x06], // 'q'
    [0x00, 0x00, 0x5C, 0x66, 0x60, 0x60, 0x60, 0x00], // 'r'
    [0x00, 0x00, 0x3E, 0x60, 0x3C, 0x06, 0x7C, 0x00], // 's'
    [0x30, 0x30, 0x7C, 0x30, 0x30, 0x34, 0x18, 0x00], // 't'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x66, 0x3E, 0x00], // 'u'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x3C, 0x18, 0x00], // 'v'
    [0x00, 0x00, 0xC6, 0xC6, 0xD6, 0xFE, 0x6C, 0x00], // 'w'
    [0x00, 0x00, 0x66, 0x3C, 0x18, 0x3C, 0x66, 0x00], // 'x'
    [0x00, 0x00, 0x66, 0x66, 0x66, 0x3E, 0x06, 0x3C], // 'y'
    [0x00, 0x00, 0x7E, 0x0C, 0x18, 0x30, 0x7E, 0x00], // 'z'
    [0x1C, 0x30, 0x30, 0x60, 0x30, 0x30, 0x1C, 0x00], // '{'
    [0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x18, 0x00], // '|'
    [0x38, 0x0C, 0x0C, 0x06, 0x0C, 0x0C, 0x38, 0x00], // '}'
    [0x32, 0x4C, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00], // '~'
];

const FALLBACK_GLYPH: [u8; 8] = [0x7E, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7E, 0x00];

fn glyph_for(ch: char) -> &'static [u8; 8] {
    let code = ch as u32;
    if (0x20..=0x7E).contains(&code) {
        &WEB_FONT_8X8[(code - 0x20) as usize]
    } else {
        &FALLBACK_GLYPH
    }
}

#[inline]
fn blend_argb(dst: u32, src: u32) -> u32 {
    let a = (src >> 24) & 0xFF;
    if a == 0 {
        return dst;
    }
    if a == 255 {
        return src;
    }
    let inv = 255 - a;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (sr * a + dr * inv + 127) / 255;
    let g = (sg * a + dg * inv + 127) / 255;
    let b = (sb * a + db * inv + 127) / 255;
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

#[inline]
fn inside_rounded_rect(lx: i32, ly: i32, w: i32, h: i32, r: i32) -> bool {
    if r <= 0 {
        return true;
    }
    let r64 = i64::from(r);
    let r2 = r64 * r64;

    let (dx, dy) = if lx < r && ly < r {
        (i64::from(r - 1 - lx), i64::from(r - 1 - ly))
    } else if lx >= w - r && ly < r {
        (i64::from(lx - (w - r)), i64::from(r - 1 - ly))
    } else if lx < r && ly >= h - r {
        (i64::from(r - 1 - lx), i64::from(ly - (h - r)))
    } else if lx >= w - r && ly >= h - r {
        (i64::from(lx - (w - r)), i64::from(ly - (h - r)))
    } else {
        return true;
    };
    dx * dx + dy * dy <= r2
}

/// Rasterizes a display list into a 32-bit ARGB framebuffer (`fb_w * fb_h`).
///
/// Returns the total number of painted pixels written.
#[allow(dead_code)]
pub fn rasterize_display_list(
    cmds: &[DisplayCommand],
    fb: &mut [u32],
    fb_w: usize,
    fb_h: usize,
) -> usize {
    if fb_w == 0 || fb_h == 0 || fb.is_empty() {
        return 0;
    }
    let max_rows = fb_h.min(fb.len() / fb_w);
    if max_rows == 0 {
        return 0;
    }
    let max_w_i32 = fb_w.min(i32::MAX as usize) as i32;
    let max_h_i32 = max_rows.min(i32::MAX as usize) as i32;
    let mut painted: usize = 0;

    for cmd in cmds {
        match cmd {
            DisplayCommand::FillRect {
                rect,
                color,
                radius,
            } => {
                if rect.w <= 0 || rect.h <= 0 || ((*color >> 24) & 0xFF) == 0 {
                    continue;
                }
                let x0 = rect.x.max(0);
                let y0 = rect.y.max(0);
                let x1 = rect.x.saturating_add(rect.w).min(max_w_i32);
                let y1 = rect.y.saturating_add(rect.h).min(max_h_i32);
                if x0 >= x1 || y0 >= y1 {
                    continue;
                }
                let r = (*radius).max(0).min(rect.w / 2).min(rect.h / 2);
                for py in y0..y1 {
                    let ly = py - rect.y;
                    let row_base = (py as usize) * fb_w;
                    for px in x0..x1 {
                        let lx = px - rect.x;
                        if r > 0 && !inside_rounded_rect(lx, ly, rect.w, rect.h, r) {
                            continue;
                        }
                        let idx = row_base + (px as usize);
                        fb[idx] = blend_argb(fb[idx], *color);
                        painted = painted.saturating_add(1);
                    }
                }
            }
            DisplayCommand::DrawText {
                x,
                y,
                text,
                color,
                size,
            } => {
                if ((*color >> 24) & 0xFF) == 0 || text.is_empty() {
                    continue;
                }
                let scale = glyph_scale(*size);
                let adv = 8i32.saturating_mul(scale);
                let mut pen_x = *x;
                let mut pen_y = *y;

                for ch in text.chars() {
                    if ch == '\n' {
                        pen_x = *x;
                        pen_y = pen_y.saturating_add(adv);
                        continue;
                    }
                    let bitmap = glyph_for(ch);
                    for (gy, &row_bits) in bitmap.iter().enumerate() {
                        if row_bits == 0 {
                            continue;
                        }
                        for gx in 0..8usize {
                            if (row_bits & (0x80u8 >> gx)) == 0 {
                                continue;
                            }
                            let base_px = pen_x.saturating_add((gx as i32) * scale);
                            let base_py = pen_y.saturating_add((gy as i32) * scale);
                            for sy in 0..scale {
                                let py = base_py.saturating_add(sy);
                                if py < 0 || py >= max_h_i32 {
                                    continue;
                                }
                                let row_off = (py as usize) * fb_w;
                                for sx in 0..scale {
                                    let px = base_px.saturating_add(sx);
                                    if px < 0 || px >= max_w_i32 {
                                        continue;
                                    }
                                    let idx = row_off + (px as usize);
                                    fb[idx] = blend_argb(fb[idx], *color);
                                    painted = painted.saturating_add(1);
                                }
                            }
                        }
                    }
                    pen_x = pen_x.saturating_add(adv);
                }
            }
        }
    }

    painted
}

// ============================================================================
// 4. JS <-> DOM Mutation Bridge
// ============================================================================

/// Scriptable DOM mutation operation dispatched from JS runtime into [`DomDocument`].
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomBridgeOp {
    SetText {
        id: String,
        text: String,
    },
    SetStyle {
        id: String,
        decl: String,
    },
    AppendChild {
        parent_id: String,
        tag: String,
        new_id: String,
        class_name: String,
        text: String,
    },
}

/// Applies a batch of JS-to-DOM mutation operations and returns the count applied.
#[allow(dead_code)]
pub fn apply_js_mutations(doc: &mut DomDocument, ops: &[DomBridgeOp]) -> usize {
    let mut applied = 0usize;
    for op in ops {
        match op {
            DomBridgeOp::SetText { id, text } => {
                if let Some(nid) = doc.get_element_by_id(id) {
                    if doc.set_text_content(nid, text) {
                        applied += 1;
                    }
                }
            }
            DomBridgeOp::SetStyle { id, decl } => {
                if let Some(nid) = doc.get_element_by_id(id) {
                    if doc.set_inline_style(nid, decl) {
                        applied += 1;
                    }
                }
            }
            DomBridgeOp::AppendChild {
                parent_id,
                tag,
                new_id,
                class_name,
                text,
            } => {
                if let Some(pid) = doc.get_element_by_id(parent_id) {
                    if let Some(cid) = doc.append_element(pid, tag, new_id, class_name) {
                        if !text.is_empty() {
                            let _ = doc.set_text_content(cid, text);
                        }
                        applied += 1;
                    }
                }
            }
        }
    }
    applied
}

// ============================================================================
// 5. Self-Test Suite
// ============================================================================

/// Runs an end-to-end verification of HTML5 parsing, CSS3 specificity & inheritance,
/// integer flex/block layout, hit-testing, JS-DOM mutations, and ARGB rasterization.
#[allow(dead_code)]
pub fn web_engine_v6_selftest() -> bool {
    // Verify Specificity Ord contract: #id > tag.class > .class > tag
    if !(Specificity(1, 0, 0) > Specificity(0, 1, 1)
        && Specificity(0, 1, 1) > Specificity(0, 1, 0)
        && Specificity(0, 1, 0) > Specificity(0, 0, 1))
    {
        return false;
    }

    let html = r#"<!DOCTYPE html>
<html>
<head>
  <title>WMOS Web v6</title>
  <style>
    /* Base document styles with inherited color & font-size */
    body { margin: 0; padding: 4px; background-color: #0f172a; color: #f8fafc; font-size: 8px; }
    header { padding: 4px; margin: 2px; background-color: #1e293b; border-radius: 2px; }
    .toolbar { display: flex; gap: 6px; padding: 4px; margin: 2px; background-color: #334155; }
    button { background-color: #475569; padding: 4px; border-radius: 3px; }
    .btn { background-color: #64748b; }
    button.btn { background-color: #2563eb; }
    #submit-btn { background-color: #16a34a; width: 68px; height: 20px; }
    #inline-btn { background-color: #9333ea; }
    .modal { display: none; padding: 6px; margin: 2px; background-color: #1e1b4b; border-radius: 4px; }
    .notice { background-color: #0284c7; padding: 3px; }
  </style>
</head>
<body>
  <header id="hdr" class="banner">WMOS Engine v6</header>
  <div id="toolbar" class="toolbar">
    <button id="plain-btn">Tag</button>
    <button id="class-btn" class="btn">Cls</button>
    <button id="submit-btn" class="btn">Submit</button>
    <button id="inline-btn" class="btn" style="background-color: #dc2626;">Stop</button>
  </div>
  <div id="modal" class="modal">Dialog</div>
</body>
</html>"#;

    let mut doc = DomDocument::parse_html(html);
    let extra_sheet = Stylesheet::parse_css(".banner { border-radius: 4px; }");

    let Some(hdr_id) = doc.get_element_by_id("hdr") else {
        return false;
    };
    let Some(plain_btn_id) = doc.get_element_by_id("plain-btn") else {
        return false;
    };
    let Some(class_btn_id) = doc.get_element_by_id("class-btn") else {
        return false;
    };
    let Some(submit_btn_id) = doc.get_element_by_id("submit-btn") else {
        return false;
    };
    let Some(inline_btn_id) = doc.get_element_by_id("inline-btn") else {
        return false;
    };
    let Some(modal_id) = doc.get_element_by_id("modal") else {
        return false;
    };

    // Selector queries
    if doc.query_selector("#toolbar > button#submit-btn") != Some(submit_btn_id) {
        return false;
    }
    if doc.query_selector_all("button.btn").len() != 3 {
        return false;
    }

    // Compute styles and verify CSS3 specificity cascade + inheritance
    let styles_before = compute_styles(&doc, &extra_sheet);
    // tag (0,0,1) -> #475569
    if styles_before[plain_btn_id].bg_color != Some(0xFF47_5569) {
        return false;
    }
    // compound tag.class (0,1,1) beats .class (0,1,0) and tag (0,0,1) -> #2563eb
    if styles_before[class_btn_id].bg_color != Some(0xFF25_63EB) {
        return false;
    }
    // #id (1,0,0) beats tag.class (0,1,1) -> #16a34a
    if styles_before[submit_btn_id].bg_color != Some(0xFF16_A34A) {
        return false;
    }
    // inline style beats #id -> #dc2626
    if styles_before[inline_btn_id].bg_color != Some(0xFFDC_2626) {
        return false;
    }
    // Inherited color & font_size from body, plus external sheet rule on .banner
    if styles_before[hdr_id].color != 0xFFF8_FAFC
        || styles_before[hdr_id].font_size != 8
        || styles_before[hdr_id].border_radius != 4
    {
        return false;
    }
    // Hidden modal starts with DisplayMode::None
    if styles_before[modal_id].display != DisplayMode::None {
        return false;
    }

    // Initial layout on 256x160 viewport
    let boxes_before = compute_layout(&doc, &styles_before, 256, 160);
    if boxes_before.iter().any(|b| b.node == modal_id) {
        return false;
    }

    let Some(plain_box) = boxes_before.iter().find(|b| b.node == plain_btn_id) else {
        return false;
    };
    let Some(class_box) = boxes_before.iter().find(|b| b.node == class_btn_id) else {
        return false;
    };
    let Some(submit_box) = boxes_before.iter().find(|b| b.node == submit_btn_id) else {
        return false;
    };
    let Some(inline_box) = boxes_before.iter().find(|b| b.node == inline_btn_id) else {
        return false;
    };

    // Verify FlexRow horizontal X progression with gap=6
    if !(plain_box.rect.x + plain_box.rect.w + 6 == class_box.rect.x
        && class_box.rect.x + class_box.rect.w + 6 == submit_box.rect.x
        && submit_box.rect.x + submit_box.rect.w + 6 == inline_box.rect.x)
    {
        return false;
    }
    if submit_box.rect.w != 68 || submit_box.rect.h != 20 {
        return false;
    }

    // Verify deepest hit-test lands on #submit-btn
    let hit_x = submit_box.rect.x + submit_box.rect.w / 2;
    let hit_y = submit_box.rect.y + submit_box.rect.h / 2;
    if hit_test(&boxes_before, hit_x, hit_y) != Some(submit_btn_id) {
        return false;
    }

    // Apply JS <-> DOM mutations: change button text, reveal modal, append child
    let ops = [
        DomBridgeOp::SetText {
            id: String::from("submit-btn"),
            text: String::from("Done!"),
        },
        DomBridgeOp::SetStyle {
            id: String::from("modal"),
            decl: String::from("display: block; background-color: #312e81;"),
        },
        DomBridgeOp::AppendChild {
            parent_id: String::from("modal"),
            tag: String::from("p"),
            new_id: String::from("modal-msg"),
            class_name: String::from("notice"),
            text: String::from("Saved OK"),
        },
    ];
    if apply_js_mutations(&mut doc, &ops) != 3 {
        return false;
    }
    if doc.text_content(submit_btn_id) != "Done!" {
        return false;
    }
    let Some(msg_id) = doc.get_element_by_id("modal-msg") else {
        return false;
    };
    if doc.text_content(msg_id) != "Saved OK" {
        return false;
    }

    // Recompute styles & layout after mutation
    let styles_after = compute_styles(&doc, &extra_sheet);
    if styles_after[modal_id].display != DisplayMode::Block
        || styles_after[modal_id].bg_color != Some(0xFF31_2E81)
    {
        return false;
    }
    let boxes_after = compute_layout(&doc, &styles_after, 256, 160);
    if boxes_after.len() != boxes_before.len() + 2 {
        return false;
    }
    let Some(msg_box) = boxes_after.iter().find(|b| b.node == msg_id) else {
        return false;
    };
    if hit_test(
        &boxes_after,
        msg_box.rect.x + 2,
        msg_box.rect.y + 2,
    ) != Some(msg_id)
    {
        return false;
    }

    // Build display list and rasterize into 256x160 ARGB framebuffer
    let cmds = build_display_list(&doc, &boxes_after);
    if cmds.is_empty() {
        return false;
    }
    let mut fb = vec![0u32; 256 * 160];
    let painted_pixels = rasterize_display_list(&cmds, &mut fb, 256, 160);
    if painted_pixels == 0 {
        return false;
    }

    // Confirm real pixels were written at #submit-btn background corner interior
    let sample_x = (submit_box.rect.x + submit_box.rect.w - 4) as usize;
    let sample_y = (submit_box.rect.y + submit_box.rect.h - 4) as usize;
    if fb[sample_y * 256 + sample_x] != 0xFF16_A34A {
        return false;
    }

    crate::serial_println!(
        "[wmos] web_engine_v6 selftest ok nodes={} boxes={} cmds={} pixels={}",
        doc.nodes.len(),
        boxes_after.len(),
        cmds.len(),
        painted_pixels
    );
    true
}

// ============================================================================
// 6. W3C Per-Origin `localStorage` (`WebStorageStore`) + Disk Persistence
// ============================================================================

/// Disk path used to persist per-origin browser `localStorage` entries.
#[allow(dead_code)]
pub const BROWSER_STORAGE_DISK_PATH: &str = "disk/browser_storage.cfg";

const WEB_STORAGE_HEADER: &str = "# WMOS-WEBSTORAGE-V1";
const MAX_WEB_STORAGE_ENTRIES: usize = 256;
const MAX_WEB_STORAGE_VALUE_BYTES: usize = 4096;

/// Normalizes a full URL or origin string into a canonical W3C origin key (`scheme://host[:port]`).
#[allow(dead_code)]
pub fn normalize_origin(url_or_origin: &str) -> String {
    let trimmed = url_or_origin.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some(pos) = trimmed.find("://") {
        let scheme = to_ascii_lower(&trimmed[..pos]);
        let rest = &trimmed[pos + 3..];
        if scheme == "file" {
            return String::from("file://local");
        }
        let authority = rest
            .split(|c| c == '/' || c == '?' || c == '#')
            .next()
            .unwrap_or("")
            .trim();
        let norm_auth = to_ascii_lower(authority);
        if norm_auth.is_empty() {
            return format!("{}://local", scheme);
        }
        return format!("{}://{}", scheme, norm_auth);
    }
    let host_part = trimmed
        .split(|c| c == '/' || c == '?' || c == '#')
        .next()
        .unwrap_or(trimmed)
        .trim();
    to_ascii_lower(host_part)
}

fn escape_storage_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\p"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn unescape_storage_field(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('\\') => out.push('\\'),
                Some('p') => out.push('|'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WebStorageEntry {
    origin: String,
    key: String,
    value: String,
}

/// Pure-Rust `#![no_std]` W3C `localStorage` engine with strict per-origin isolation
/// and lossless `/disk/browser_storage.cfg` serialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WebStorageStore {
    entries: Vec<WebStorageEntry>,
}

impl WebStorageStore {
    /// Creates an empty per-origin `WebStorageStore`.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Sets `key = value` scoped strictly to `origin`.
    #[allow(dead_code)]
    pub fn set_item(&mut self, origin: &str, key: &str, value: &str) -> bool {
        let norm_origin = normalize_origin(origin);
        if norm_origin.is_empty() || key.is_empty() || value.len() > MAX_WEB_STORAGE_VALUE_BYTES {
            return false;
        }
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|e| e.origin == norm_origin && e.key == key)
        {
            existing.value = String::from(value);
            return true;
        }
        if self.entries.len() >= MAX_WEB_STORAGE_ENTRIES {
            return false;
        }
        self.entries.push(WebStorageEntry {
            origin: norm_origin,
            key: String::from(key),
            value: String::from(value),
        });
        true
    }

    /// Reads `key` strictly within `origin`, returning `None` for other origins.
    #[allow(dead_code)]
    pub fn get_item(&self, origin: &str, key: &str) -> Option<&str> {
        let norm_origin = normalize_origin(origin);
        if norm_origin.is_empty() || key.is_empty() {
            return None;
        }
        self.entries
            .iter()
            .find(|e| e.origin == norm_origin && e.key == key)
            .map(|e| e.value.as_str())
    }

    /// Removes `key` strictly within `origin`. Returns `true` if an entry was removed.
    #[allow(dead_code)]
    pub fn remove_item(&mut self, origin: &str, key: &str) -> bool {
        let norm_origin = normalize_origin(origin);
        if let Some(pos) = self
            .entries
            .iter()
            .position(|e| e.origin == norm_origin && e.key == key)
        {
            self.entries.remove(pos);
            true
        } else {
            false
        }
    }

    /// Removes all stored items belonging to `origin`, preserving all other origins.
    #[allow(dead_code)]
    pub fn clear(&mut self, origin: &str) {
        let norm_origin = normalize_origin(origin);
        self.entries.retain(|e| e.origin != norm_origin);
    }

    /// Returns the number of stored keys for `origin` (W3C `Storage.length`).
    #[allow(dead_code)]
    pub fn len(&self, origin: &str) -> usize {
        let norm_origin = normalize_origin(origin);
        self.entries
            .iter()
            .filter(|e| e.origin == norm_origin)
            .count()
    }

    /// Returns `true` when `origin` has no stored items.
    #[allow(dead_code)]
    pub fn is_empty(&self, origin: &str) -> bool {
        self.len(origin) == 0
    }

    /// Returns total entries across all origins.
    #[allow(dead_code)]
    pub fn total_len(&self) -> usize {
        self.entries.len()
    }

    /// Returns all `(key, value)` pairs stored for `origin`.
    #[allow(dead_code)]
    pub fn origin_entries(&self, origin: &str) -> Vec<(&str, &str)> {
        let norm_origin = normalize_origin(origin);
        self.entries
            .iter()
            .filter(|e| e.origin == norm_origin)
            .map(|e| (e.key.as_str(), e.value.as_str()))
            .collect()
    }

    /// Serializes all per-origin entries into `/disk/browser_storage.cfg` text format.
    #[allow(dead_code)]
    pub fn serialize(&self) -> String {
        let mut out = String::from(WEB_STORAGE_HEADER);
        out.push('\n');
        for e in &self.entries {
            out.push_str(&escape_storage_field(&e.origin));
            out.push('|');
            out.push_str(&escape_storage_field(&e.key));
            out.push('|');
            out.push_str(&escape_storage_field(&e.value));
            out.push('\n');
        }
        out
    }

    /// Parses `/disk/browser_storage.cfg` text format back into a [`WebStorageStore`].
    #[allow(dead_code)]
    pub fn deserialize(text: &str) -> Self {
        let mut store = Self::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let mut parts = trimmed.splitn(3, '|');
            let (Some(raw_o), Some(raw_k), Some(raw_v)) =
                (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let origin = unescape_storage_field(raw_o);
            let key = unescape_storage_field(raw_k);
            let value = unescape_storage_field(raw_v);
            let _ = store.set_item(&origin, &key, &value);
        }
        store
    }

    /// Persists this store to `/disk/browser_storage.cfg` when the disk is mounted and writable.
    #[allow(dead_code)]
    pub fn save_to_disk(&self) -> Result<(), &'static str> {
        if !fs::is_disk_mounted() || fs::is_disk_readonly() {
            return Err("Disk unavailable or read-only");
        }
        let payload = self.serialize();
        fs::write(BROWSER_STORAGE_DISK_PATH, payload.as_bytes()).map(|_| ())
    }

    /// Loads persisted browser storage from `/disk/browser_storage.cfg`, or returns an empty store.
    #[allow(dead_code)]
    pub fn load_from_disk() -> Self {
        if !fs::is_disk_mounted() {
            return Self::new();
        }
        match fs::read_to_string(BROWSER_STORAGE_DISK_PATH) {
            Some(text) => Self::deserialize(&text),
            None => Self::new(),
        }
    }
}

// ============================================================================
// 7. Heavy-SPA Complexity Analyzer & Linux Chrome MicroVM Auto-Detect
// ============================================================================

/// Pure-integer complexity classification for deciding native vs Linux Chrome MicroVM rendering.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpaComplexityReport {
    pub score: u16,
    pub has_webrtc: bool,
    pub has_wasm: bool,
    pub script_count: usize,
    pub recommend_linux_chrome: bool,
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let hb = haystack.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let last_start = hb.len() - nb.len();
    for i in 0..=last_start {
        let mut matched = true;
        for j in 0..nb.len() {
            if hb[i + j].to_ascii_lowercase() != nb[j].to_ascii_lowercase() {
                matched = false;
                break;
            }
        }
        if matched {
            return true;
        }
    }
    false
}

fn count_script_tags_and_inline_bytes(html: &str) -> (usize, usize) {
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut script_count = 0usize;
    let mut inline_bytes = 0usize;

    while i + 7 <= len {
        if bytes[i] == b'<'
            && bytes[i + 1].to_ascii_lowercase() == b's'
            && bytes[i + 2].to_ascii_lowercase() == b'c'
            && bytes[i + 3].to_ascii_lowercase() == b'r'
            && bytes[i + 4].to_ascii_lowercase() == b'i'
            && bytes[i + 5].to_ascii_lowercase() == b'p'
            && bytes[i + 6].to_ascii_lowercase() == b't'
            && (i + 7 == len
                || bytes[i + 7].is_ascii_whitespace()
                || bytes[i + 7] == b'>'
                || bytes[i + 7] == b'/')
        {
            script_count += 1;
            if let Some(gt) = find_tag_end(bytes, i + 7) {
                let body_start = gt + 1;
                if let Some((close_start, close_after)) =
                    find_closing_raw_tag(html, body_start, "script")
                {
                    inline_bytes = inline_bytes.saturating_add(close_start.saturating_sub(body_start));
                    i = close_after;
                    continue;
                }
                i = body_start;
                continue;
            }
        }
        i += 1;
    }

    (script_count, inline_bytes)
}

fn extract_url_host_lower(url: &str) -> String {
    let trimmed = url.trim();
    let after_scheme = match trimmed.find("://") {
        Some(pos) => &trimmed[pos + 3..],
        None => trimmed,
    };
    let authority = after_scheme
        .split(|c| c == '/' || c == '?' || c == '#')
        .next()
        .unwrap_or("");
    let host_only = authority.split(':').next().unwrap_or(authority);
    to_ascii_lower(host_only)
}

fn host_matches_domain(host: &str, domain: &str) -> bool {
    if host == domain {
        return true;
    }
    if host.len() > domain.len() && host.ends_with(domain) {
        host.as_bytes()[host.len() - domain.len() - 1] == b'.'
    } else {
        false
    }
}

const HEAVY_SPA_DOMAINS: &[&str] = &[
    "bilibili.com",
    "b23.tv",
    "wx.qq.com",
    "weixin.qq.com",
    "web.wechat.com",
    "mp.weixin.qq.com",
    "feishu.cn",
    "larksuite.com",
    "larkoffice.com",
    "github.com",
    "youtube.com",
    "youtu.be",
    "figma.com",
    "docs.google.com",
    "mail.google.com",
    "meet.google.com",
    "notion.so",
    "discord.com",
    "slack.com",
    "x.com",
    "twitter.com",
    "douyin.com",
    "xiaohongshu.com",
    "zhihu.com",
    "taobao.com",
    "jd.com",
    "music.163.com",
    "y.qq.com",
    "v.qq.com",
    "iqiyi.com",
    "chatgpt.com",
    "claude.ai",
];

/// Analyzes HTML source and URL to detect heavy modern SPAs (Bilibili, WeChat Web, Feishu,
/// GitHub, WebRTC, WebAssembly, large JS bundles) and decide whether to recommend 1-click
/// handoff to WMOS's VT-x Linux Chrome MicroVM.
#[allow(dead_code)]
pub fn analyze_spa_complexity(html: &str, url: &str) -> SpaComplexityReport {
    let url_trimmed = url.trim();
    if contains_ascii_ci(url_trimmed, "chrome://")
        && url_trimmed.to_ascii_lowercase().starts_with("chrome://")
    {
        return SpaComplexityReport::default();
    }

    let host = extract_url_host_lower(url_trimmed);
    let known_heavy_domain = !host.is_empty()
        && HEAVY_SPA_DOMAINS
            .iter()
            .any(|&dom| host_matches_domain(&host, dom));

    let has_webrtc = contains_ascii_ci(html, "RTCPeerConnection")
        || contains_ascii_ci(html, "RTCDataChannel")
        || contains_ascii_ci(html, "navigator.mediaDevices")
        || contains_ascii_ci(html, "getUserMedia")
        || contains_ascii_ci(html, "getDisplayMedia");

    let has_wasm = contains_ascii_ci(html, "WebAssembly.instantiate")
        || contains_ascii_ci(html, "WebAssembly.compile")
        || contains_ascii_ci(html, "WebAssembly.Module")
        || contains_ascii_ci(html, "WebAssembly.Instance")
        || contains_ascii_ci(html, ".wasm");

    let (script_count, inline_script_bytes) = count_script_tags_and_inline_bytes(html);

    let mut score: u16 = 0;
    if known_heavy_domain {
        score = score.saturating_add(48);
    }
    if has_webrtc {
        score = score.saturating_add(35);
    }
    if has_wasm {
        score = score.saturating_add(30);
    }

    score = score.saturating_add(if script_count >= 8 {
        30
    } else if script_count >= 4 {
        18
    } else if script_count >= 2 {
        8
    } else if script_count == 1 {
        3
    } else {
        0
    });

    if inline_script_bytes >= 8192 {
        score = score.saturating_add(25);
    } else if inline_script_bytes >= 2048 {
        score = score.saturating_add(12);
    }

    let mut framework_hits: u16 = 0;
    if contains_ascii_ci(html, "__NEXT_DATA__")
        || contains_ascii_ci(html, "react-dom")
        || contains_ascii_ci(html, "data-reactroot")
        || contains_ascii_ci(html, "hydrateRoot(")
    {
        framework_hits += 1;
    }
    if contains_ascii_ci(html, "__NUXT__")
        || contains_ascii_ci(html, "vue.runtime")
        || contains_ascii_ci(html, "ng-version")
        || contains_ascii_ci(html, "svelte-")
    {
        framework_hits += 1;
    }
    if contains_ascii_ci(html, "webpackChunk")
        || contains_ascii_ci(html, "webpackJsonp")
        || contains_ascii_ci(html, "bundle.js")
        || contains_ascii_ci(html, "vendor.js")
        || contains_ascii_ci(html, "chunk-")
        || contains_ascii_ci(html, "type=\"module\"")
    {
        framework_hits += 1;
    }
    if contains_ascii_ci(html, "SharedArrayBuffer")
        || contains_ascii_ci(html, "serviceWorker.register")
        || contains_ascii_ci(html, "WebGL2RenderingContext")
        || contains_ascii_ci(html, "MediaSource")
        || contains_ascii_ci(html, "hls.js")
        || contains_ascii_ci(html, "flv.js")
    {
        framework_hits += 1;
    }
    score = score.saturating_add(framework_hits.saturating_mul(14).min(42));
    score = score.min(100);

    let recommend_linux_chrome = score >= 45 || has_webrtc || has_wasm || known_heavy_domain;

    SpaComplexityReport {
        score,
        has_webrtc,
        has_wasm,
        script_count,
        recommend_linux_chrome,
    }
}

// ============================================================================
// 8. Unified WMOS v76 Self-Test (Web Engine v7 + Cloud E2EE + Signed App Store)
// ============================================================================

fn v76_selftest_click_callback(doc: &mut DomDocument, target_id: DomNodeId) {
    let _ = doc.set_text_content(target_id, "Clicked-v76");
    if let Some(status_id) = doc.query_selector_id("#status-badge") {
        let _ = doc.set_text_content(status_id, "EventDispatched");
    }
}

fn verify_web_dom_storage_v76() -> bool {
    // 1. DOM query_selector_id + set_text_content + add_event_listener + dispatch_click_event + CSS Grid
    let html = r#"<!DOCTYPE html>
<html>
<head>
  <style>
    .grid { display: grid; grid-template-columns: repeat(2, 1fr); gap: 8px; padding: 4px; }
    .card { height: 24px; background-color: #1e293b; color: #f8fafc; }
  </style>
</head>
<body>
  <div id="grid-wrap" class="grid">
    <div id="status-badge" class="card">Idle</div>
    <button id="action-btn" class="card">Run</button>
  </div>
</body>
</html>"#;

    let mut doc = DomDocument::parse_html(html);
    let Some(btn_id) = doc.query_selector_id("#action-btn") else {
        return false;
    };
    let Some(status_id) = doc.query_selector_id("status-badge") else {
        return false;
    };
    let Some(grid_id) = doc.query_selector_id("grid-wrap") else {
        return false;
    };

    if !doc.set_text_content(status_id, "Ready") || doc.text_content(status_id) != "Ready" {
        return false;
    }
    if !doc.add_event_listener(btn_id, "click", DomEventHandler::Callback(v76_selftest_click_callback)) {
        return false;
    }
    if !doc.add_event_listener(
        grid_id,
        "click",
        DomEventHandler::SetText {
            target_id: String::from("#status-badge"),
            text: String::from("BubbledOK"),
        },
    ) {
        return false;
    }
    let fired = doc.dispatch_click_event(btn_id);
    if fired != 2
        || doc.text_content(btn_id) != "Clicked-v76"
        || doc.text_content(status_id) != "BubbledOK"
    {
        return false;
    }

    // Verify pure-integer CSS Grid 2-column layout
    let styles = compute_styles(&doc, &Stylesheet::new());
    if styles[grid_id].display != DisplayMode::Grid || styles[grid_id].grid_columns != 2 {
        return false;
    }
    let boxes = compute_layout(&doc, &styles, 200, 120);
    let Some(s_box) = boxes.iter().find(|b| b.node == status_id) else {
        return false;
    };
    let Some(b_box) = boxes.iter().find(|b| b.node == btn_id) else {
        return false;
    };
    if !(s_box.rect.y == b_box.rect.y && b_box.rect.x > s_box.rect.x) {
        return false;
    }

    // 2. WebStorageStore per-origin isolation & serialize/deserialize round-trip
    let mut store = WebStorageStore::new();
    let origin_a = "https://App.WMOS.org/dashboard?tab=1";
    let origin_b = "https://other.wmos.org/";
    let origin_http = "http://app.wmos.org/";

    if !store.set_item(origin_a, "theme", "sequoia|dark\\glass\nline2")
        || !store.set_item(origin_a, "token", "abc-123")
        || !store.set_item(origin_b, "theme", "light")
        || !store.set_item(origin_http, "theme", "plain-http")
    {
        return false;
    }
    if store.len(origin_a) != 2
        || store.len(origin_b) != 1
        || store.len(origin_http) != 1
        || store.get_item(origin_a, "theme") != Some("sequoia|dark\\glass\nline2")
        || store.get_item(origin_b, "theme") != Some("light")
        || store.get_item(origin_b, "token").is_some()
        || store.get_item(origin_http, "token").is_some()
    {
        return false;
    }
    let serialized = store.serialize();
    let mut restored = WebStorageStore::deserialize(&serialized);
    if restored != store
        || restored.get_item("https://app.wmos.org", "theme") != Some("sequoia|dark\\glass\nline2")
    {
        return false;
    }
    if !restored.remove_item(origin_a, "token") || restored.len(origin_a) != 1 {
        return false;
    }
    restored.clear(origin_a);
    if restored.len(origin_a) != 0 || restored.len(origin_b) != 1 {
        return false;
    }

    // 3. Heavy-SPA complexity analyzer: lightweight HTML vs heavy WebRTC/Wasm/SPA
    let simple_html = "<!DOCTYPE html><html><body><h1>WMOS Docs</h1><p>Static guide.</p></body></html>";
    let simple_rep = analyze_spa_complexity(simple_html, "http://10.0.2.2:18080/welcome.html");
    if simple_rep.recommend_linux_chrome
        || simple_rep.has_webrtc
        || simple_rep.has_wasm
        || simple_rep.script_count != 0
    {
        return false;
    }
    let internal_rep = analyze_spa_complexity("<script>new RTCPeerConnection()</script>", "chrome://newtab");
    if internal_rep.recommend_linux_chrome {
        return false;
    }

    let heavy_html = r#"<!DOCTYPE html><html><head>
        <script src="/static/vendor.js"></script>
        <script src="/static/chunk-main.js"></script>
        <script>
            const pc = new RTCPeerConnection();
            WebAssembly.instantiate(buf);
            window.__NEXT_DATA__ = {};
            self.webpackChunkApp = [];
        </script>
        <script src="/static/player-hls.js"></script>
    </head><body><div id="root" data-reactroot></div></body></html>"#;
    let heavy_rep = analyze_spa_complexity(heavy_html, "https://www.bilibili.com/video/BV1xx");
    if !heavy_rep.recommend_linux_chrome
        || !heavy_rep.has_webrtc
        || !heavy_rep.has_wasm
        || heavy_rep.script_count != 4
        || heavy_rep.score < 80
    {
        return false;
    }

    let gh_rep = analyze_spa_complexity("<html><body>GitHub SPA</body></html>", "https://github.com/wmos/kernel");
    let feishu_rep = analyze_spa_complexity("<html><body>Feishu</body></html>", "https://my.feishu.cn/docx/abc");
    let wx_rep = analyze_spa_complexity("<html><body>WeChat</body></html>", "https://wx.qq.com/");
    gh_rep.recommend_linux_chrome && feishu_rep.recommend_linux_chrome && wx_rep.recommend_linux_chrome
}

/// Unified WMOS v86.0.0 self-test covering Web Engine v7 (DOM/Storage/SPA),
/// Cloud E2EE Multi-Domain Sync, and Signed App Store Dependency Resolver & Upgrades.
#[allow(dead_code)]
pub fn web_cloud_store_v76_selftest() -> bool {
    let web_ok = verify_web_dom_storage_v76();
    let cloud_ok = crate::net::cloud::cloud_v76_selftest();
    let pkg_ok = crate::pkg::pkg_v76_selftest();

    if web_ok && cloud_ok && pkg_ok {
        crate::serial_println!(
            "[wmos] web_cloud_store_v76 selftest ok web_dom_storage=ok cloud_e2ee_sync=ok pkg_signed_deps=ok"
        );
        true
    } else {
        crate::serial_println!(
            "[wmos] web_cloud_store_v76 selftest fail web_dom_storage={} cloud_e2ee_sync={} pkg_signed_deps={}",
            web_ok,
            cloud_ok,
            pkg_ok
        );
        false
    }
}

// ============================================================================
// 9. Browser CSS Cascade Engine, Full HTML Entity Decoder & HTTP Decompression
// ============================================================================

const MAX_BROWSER_CSS_RULES: usize = 512;
const MAX_CSS_VAR_DEPTH: usize = 8;

/// CSS positioning scheme (`static`, `relative`, `absolute`, `fixed`, `sticky`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CssPositionMode {
    #[default]
    Static,
    Relative,
    Absolute,
    Fixed,
    Sticky,
}

/// Resolved CSS visual and layout properties for direct consumption by `gfx::browser`.
#[allow(dead_code)]
#[derive(Clone, Default, PartialEq, Eq)]
pub struct BrowserCssProps {
    pub display_none: bool,
    pub display_flex: bool,
    pub flex_column: bool,
    pub display_grid: bool,
    pub grid_cols: usize,
    pub display_inline: bool,
    pub bg_color: Option<crate::gfx::color::Color>,
    pub fg_color: Option<crate::gfx::color::Color>,
    pub border_color: Option<crate::gfx::color::Color>,
    pub border_radius: usize,
    pub font_size_px: Option<u16>,
    pub font_bold: bool,
    pub text_align_center: bool,
    pub text_align_right: bool,
    pub width_px: Option<usize>,
    pub max_width_px: Option<usize>,
    pub height_px: Option<usize>,
    pub padding_px: usize,
    pub gap_px: usize,
    pub position: CssPositionMode,
    pub z_index: i32,
    pub top_px: Option<i32>,
    pub left_px: Option<i32>,
    pub right_px: Option<i32>,
    pub bottom_px: Option<i32>,
    pub flex_wrap: bool,
    pub overflow_hidden: bool,
    pub box_shadow: Option<(i32, i32, usize, crate::gfx::color::Color, u8)>,
    pub linear_gradient: Option<(crate::gfx::color::Color, crate::gfx::color::Color, bool)>,
    pub before_content: Option<alloc::string::String>,
    pub after_content: Option<alloc::string::String>,
}

fn fmt_opt_color(c: Option<crate::gfx::color::Color>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match c {
        Some(col) => write!(f, "Some(Color({}, {}, {}))", col.r, col.g, col.b),
        None => f.write_str("None"),
    }
}

impl fmt::Debug for BrowserCssProps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        struct ColorDbg(Option<crate::gfx::color::Color>);
        impl fmt::Debug for ColorDbg {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                fmt_opt_color(self.0, f)
            }
        }
        struct BoxShadowDbg(Option<(i32, i32, usize, crate::gfx::color::Color, u8)>);
        impl fmt::Debug for BoxShadowDbg {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self.0 {
                    Some((dx, dy, blur, col, alpha)) => write!(
                        f,
                        "Some(({}, {}, {}, Color({}, {}, {}), {}))",
                        dx, dy, blur, col.r, col.g, col.b, alpha
                    ),
                    None => f.write_str("None"),
                }
            }
        }
        struct LinearGradDbg(Option<(crate::gfx::color::Color, crate::gfx::color::Color, bool)>);
        impl fmt::Debug for LinearGradDbg {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self.0 {
                    Some((c0, c1, horiz)) => write!(
                        f,
                        "Some((Color({}, {}, {}), Color({}, {}, {}), {}))",
                        c0.r, c0.g, c0.b, c1.r, c1.g, c1.b, horiz
                    ),
                    None => f.write_str("None"),
                }
            }
        }
        f.debug_struct("BrowserCssProps")
            .field("display_none", &self.display_none)
            .field("display_flex", &self.display_flex)
            .field("flex_column", &self.flex_column)
            .field("display_grid", &self.display_grid)
            .field("grid_cols", &self.grid_cols)
            .field("display_inline", &self.display_inline)
            .field("bg_color", &ColorDbg(self.bg_color))
            .field("fg_color", &ColorDbg(self.fg_color))
            .field("border_color", &ColorDbg(self.border_color))
            .field("border_radius", &self.border_radius)
            .field("font_size_px", &self.font_size_px)
            .field("font_bold", &self.font_bold)
            .field("text_align_center", &self.text_align_center)
            .field("text_align_right", &self.text_align_right)
            .field("width_px", &self.width_px)
            .field("max_width_px", &self.max_width_px)
            .field("height_px", &self.height_px)
            .field("padding_px", &self.padding_px)
            .field("gap_px", &self.gap_px)
            .field("position", &self.position)
            .field("z_index", &self.z_index)
            .field("top_px", &self.top_px)
            .field("left_px", &self.left_px)
            .field("right_px", &self.right_px)
            .field("bottom_px", &self.bottom_px)
            .field("flex_wrap", &self.flex_wrap)
            .field("overflow_hidden", &self.overflow_hidden)
            .field("box_shadow", &BoxShadowDbg(self.box_shadow))
            .field("linear_gradient", &LinearGradDbg(self.linear_gradient))
            .field("before_content", &self.before_content)
            .field("after_content", &self.after_content)
            .finish()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowserPseudoClass {
    Hover,
    FirstChild,
    LastChild,
    NthChild(i32, i32),
}

impl BrowserPseudoClass {
    fn matches(self, child_index: usize, child_count: usize, hovered: bool) -> bool {
        match self {
            Self::Hover => hovered,
            Self::FirstChild => child_count > 0 && child_index == 0,
            Self::LastChild => child_count > 0 && child_index.saturating_add(1) == child_count,
            Self::NthChild(a, b) => {
                if child_count == 0 || child_index >= child_count {
                    return false;
                }
                let pos = (child_index.min((i32::MAX as usize) - 1) as i32) + 1;
                if a == 0 {
                    b >= 1 && pos == b
                } else if a > 0 {
                    let diff = pos - b;
                    diff >= 0 && (diff % a) == 0
                } else {
                    let step = -a;
                    let diff = b - pos;
                    diff >= 0 && (diff % step) == 0
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowserPseudoElement {
    Before,
    After,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BrowserCssSelector {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    pseudos: Vec<BrowserPseudoClass>,
    pseudo_element: Option<BrowserPseudoElement>,
    is_root_pseudo: bool,
    has_non_html_ancestors: bool,
    specificity: Specificity,
}

impl BrowserCssSelector {
    fn matches_state(
        &self,
        tag_lower: &str,
        id: Option<&str>,
        classes: &[&str],
        child_index: usize,
        child_count: usize,
        hovered: bool,
        target_pseudo_el: Option<BrowserPseudoElement>,
    ) -> bool {
        if self.pseudo_element != target_pseudo_el {
            return false;
        }
        if self.is_root_pseudo && tag_lower != "html" {
            return false;
        }
        if let Some(ref req_tag) = self.tag {
            if tag_lower != req_tag {
                return false;
            }
        }
        if let Some(ref req_id) = self.id {
            match id {
                Some(actual_id) if actual_id == req_id => {}
                _ => return false,
            }
        }
        for req_cls in &self.classes {
            if !classes.iter().any(|&c| c == req_cls) {
                return false;
            }
        }
        for &pseudo in &self.pseudos {
            if !pseudo.matches(child_index, child_count, hovered) {
                return false;
            }
        }
        true
    }

    /// Returns `Some(0)` for document `:root` / `html` variable scope or `Some(1)` for `body` scope.
    fn doc_var_scope(&self) -> Option<u8> {
        if self.has_non_html_ancestors
            || self.id.is_some()
            || !self.classes.is_empty()
            || !self.pseudos.is_empty()
            || self.pseudo_element.is_some()
        {
            return None;
        }
        if self.is_root_pseudo {
            match self.tag.as_deref() {
                None | Some("html") => return Some(0),
                _ => return None,
            }
        }
        match self.tag.as_deref() {
            Some("html") => Some(0),
            Some("body") => Some(1),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
struct BrowserCssRule {
    selectors: Vec<BrowserCssSelector>,
    declarations: Vec<CssDeclaration>,
}

/// Lightweight bounded-memory CSS stylesheet cascade engine for `gfx::browser`.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct BrowserCssEngine {
    rules: Vec<BrowserCssRule>,
    viewport: ViewportMediaContext,
}

fn parse_nth_child_expr(raw: &str) -> Option<(i32, i32)> {
    let mut compact = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if !ch.is_ascii_whitespace() {
            compact.push(ch.to_ascii_lowercase());
        }
    }
    if compact.is_empty() {
        return None;
    }
    if compact == "odd" {
        return Some((2, 1));
    }
    if compact == "even" {
        return Some((2, 0));
    }
    if let Some(n_pos) = compact.find('n') {
        let a_str = &compact[..n_pos];
        let b_str = &compact[n_pos + 1..];
        let a = match a_str {
            "" | "+" => 1,
            "-" => -1,
            _ => a_str.parse::<i32>().ok()?,
        };
        let b = if b_str.is_empty() {
            0
        } else {
            b_str.parse::<i32>().ok()?
        };
        Some((a, b))
    } else {
        let b = compact.parse::<i32>().ok()?;
        Some((0, b))
    }
}

fn parse_browser_selector(raw: &str) -> Option<BrowserCssSelector> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('[') || trimmed.contains(']') {
        return None;
    }

    // Split descendant / child / sibling combinators and extract the tail compound selector
    let mut tokens: Vec<&str> = Vec::new();
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut paren_depth = 0usize;
    let mut tok_start: Option<usize> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'(' {
            paren_depth += 1;
            if tok_start.is_none() {
                tok_start = Some(i);
            }
        } else if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
        } else if paren_depth == 0
            && (b.is_ascii_whitespace() || b == b'>' || b == b'+' || b == b'~')
        {
            if let Some(st) = tok_start.take() {
                tokens.push(&trimmed[st..i]);
            }
        } else if tok_start.is_none() {
            tok_start = Some(i);
        }
        i += 1;
    }
    if let Some(st) = tok_start {
        tokens.push(&trimmed[st..]);
    }
    let tail = *tokens.last()?;
    let has_ancestors = tokens.len() > 1;
    let all_plain_root_ancestors = !has_ancestors
        || tokens[..tokens.len() - 1]
            .iter()
            .all(|&anc| anc.eq_ignore_ascii_case("html") || anc.eq_ignore_ascii_case(":root"));
    let has_non_html_ancestors = !all_plain_root_ancestors;

    // Separate pseudo-classes/pseudo-elements on the tail
    let (core_tail, pseudo_tail) = match tail.find(':') {
        Some(pos) => (&tail[..pos], Some(&tail[pos..])),
        None => (tail, None),
    };

    let mut pseudos: Vec<BrowserPseudoClass> = Vec::new();
    let mut pseudo_element: Option<BrowserPseudoElement> = None;
    let mut is_root_pseudo = false;

    if let Some(pt) = pseudo_tail {
        let pb = pt.as_bytes();
        let mut q = 0usize;
        while q < pb.len() {
            if pb[q] != b':' {
                return None;
            }
            let is_double = q + 1 < pb.len() && pb[q + 1] == b':';
            q += if is_double { 2 } else { 1 };
            let name_start = q;
            while q < pb.len() && pb[q] != b':' && pb[q] != b'(' {
                q += 1;
            }
            if q == name_start {
                return None;
            }
            let name_lower = to_ascii_lower(&pt[name_start..q]);
            let arg = if q < pb.len() && pb[q] == b'(' {
                q += 1;
                let arg_start = q;
                let mut pd = 1usize;
                while q < pb.len() && pd > 0 {
                    if pb[q] == b'(' {
                        pd += 1;
                    } else if pb[q] == b')' {
                        pd -= 1;
                        if pd == 0 {
                            break;
                        }
                    }
                    q += 1;
                }
                if pd != 0 {
                    return None;
                }
                let inner = &pt[arg_start..q];
                q += 1; // skip ')'
                Some(inner)
            } else {
                None
            };

            // Pseudo-element must be terminal in a selector
            if pseudo_element.is_some() {
                return None;
            }

            match (is_double, name_lower.as_str(), arg) {
                (_, "before", None) => {
                    pseudo_element = Some(BrowserPseudoElement::Before);
                }
                (_, "after", None) => {
                    pseudo_element = Some(BrowserPseudoElement::After);
                }
                (false, "root", None) => {
                    is_root_pseudo = true;
                }
                (false, "hover", None) => {
                    pseudos.push(BrowserPseudoClass::Hover);
                }
                (false, "first-child", None) => {
                    pseudos.push(BrowserPseudoClass::FirstChild);
                }
                (false, "last-child", None) => {
                    pseudos.push(BrowserPseudoClass::LastChild);
                }
                (false, "nth-child", Some(expr)) => {
                    let (a, b) = parse_nth_child_expr(expr)?;
                    pseudos.push(BrowserPseudoClass::NthChild(a, b));
                }
                _ => return None,
            }
        }
    }

    let mut tag: Option<String> = None;
    let mut id: Option<String> = None;
    let mut classes: Vec<String> = Vec::new();

    if !core_tail.is_empty() {
        let tb = core_tail.as_bytes();
        let mut p = 0usize;
        if tb[0] == b'*' {
            p = 1;
        } else if tb[0] != b'#' && tb[0] != b'.' {
            let st = p;
            while p < tb.len() && tb[p] != b'#' && tb[p] != b'.' {
                p += 1;
            }
            let raw_tag = &core_tail[st..p];
            if !raw_tag.is_empty() {
                tag = Some(to_ascii_lower(raw_tag));
            }
        }
        while p < tb.len() {
            let marker = tb[p];
            p += 1;
            let st = p;
            while p < tb.len() && tb[p] != b'#' && tb[p] != b'.' {
                p += 1;
            }
            let ident = &core_tail[st..p];
            if ident.is_empty() {
                return None;
            }
            match marker {
                b'#' => {
                    if id.is_some() {
                        return None;
                    }
                    id = Some(String::from(ident));
                }
                b'.' => classes.push(String::from(ident)),
                _ => return None,
            }
        }
    }

    // Reject universal/empty tail selectors so `*` or `.foo *` does not clobber elements
    if tag.is_none()
        && id.is_none()
        && classes.is_empty()
        && pseudos.is_empty()
        && pseudo_element.is_none()
        && !is_root_pseudo
    {
        return None;
    }

    // Prevent ancestor-gated root/body overrides (e.g. `.dark body`) from tainting default `body`
    if has_non_html_ancestors && id.is_none() && classes.is_empty() && pseudos.is_empty() {
        if is_root_pseudo {
            return None;
        }
        if let Some(ref t) = tag {
            if t == "body" || t == "html" {
                return None;
            }
        }
    }

    let id_c = if id.is_some() { 1u16 } else { 0u16 };
    let pseudo_cls_c = pseudos.len().saturating_add(usize::from(is_root_pseudo));
    let cls_c = classes
        .len()
        .saturating_add(pseudo_cls_c)
        .min(u16::MAX as usize) as u16;
    let tag_c = u16::from(tag.is_some()).saturating_add(u16::from(pseudo_element.is_some()));

    Some(BrowserCssSelector {
        tag,
        id,
        classes,
        pseudos,
        pseudo_element,
        is_root_pseudo,
        has_non_html_ancestors,
        specificity: Specificity(id_c, cls_c, tag_c),
    })
}

fn split_selector_commas(src: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut quote: u8 = 0;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = b,
                b'(' => paren += 1,
                b')' => paren = paren.saturating_sub(1),
                b'[' => bracket += 1,
                b']' => bracket = bracket.saturating_sub(1),
                b',' if paren == 0 && bracket == 0 => {
                    out.push(&src[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    if start <= src.len() {
        out.push(&src[start..]);
    }
    out
}

fn split_css_value_tokens(val: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let bytes = val.as_bytes();
    let mut i = 0usize;
    let mut paren = 0usize;
    let mut quote: u8 = 0;
    let mut start: Option<usize> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            if start.is_none() {
                start = Some(i);
            }
            quote = b;
        } else if b == b'(' {
            if start.is_none() {
                start = Some(i);
            }
            paren += 1;
        } else if b == b')' {
            paren = paren.saturating_sub(1);
        } else if paren == 0 && b.is_ascii_whitespace() {
            if let Some(st) = start.take() {
                tokens.push(&val[st..i]);
            }
        } else if start.is_none() {
            start = Some(i);
        }
        i += 1;
    }
    if let Some(st) = start {
        tokens.push(&val[st..]);
    }
    tokens
}

/// Parses a non-negative decimal string into fixed-point milli-units (`val * 1000`) using pure integer math.
fn parse_nonneg_milli(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('-') {
        return None;
    }
    let s = s.strip_prefix('+').unwrap_or(s);
    if s.is_empty() {
        return None;
    }
    if let Some(dot) = s.find('.') {
        let int_str = &s[..dot];
        let frac_str = &s[dot + 1..];
        if int_str.is_empty() && frac_str.is_empty() {
            return None;
        }
        let int_part = if int_str.is_empty() {
            0u64
        } else {
            int_str.parse::<u64>().ok()?
        };
        let mut frac_milli = 0u64;
        let mut weight = 100u64;
        for b in frac_str.bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            if weight > 0 {
                frac_milli += u64::from(b - b'0') * weight;
                weight /= 10;
            }
        }
        int_part.checked_mul(1000)?.checked_add(frac_milli)
    } else {
        s.parse::<u64>().ok()?.checked_mul(1000)
    }
}

fn parse_css_px_or_em(val: &str, allow_em: bool) -> Option<usize> {
    let tok = split_css_value_tokens(val).into_iter().next()?;
    let lower = to_ascii_lower(tok);
    if lower == "0" {
        return Some(0);
    }
    if let Some(num) = lower.strip_suffix("px") {
        let milli = parse_nonneg_milli(num)?;
        return Some(((milli + 500) / 1000).min(16384) as usize);
    }
    if allow_em {
        if let Some(num) = lower.strip_suffix("rem") {
            let milli = parse_nonneg_milli(num)?;
            return Some(((milli.saturating_mul(16) + 500) / 1000).min(16384) as usize);
        }
        if let Some(num) = lower.strip_suffix("em") {
            let milli = parse_nonneg_milli(num)?;
            return Some(((milli.saturating_mul(16) + 500) / 1000).min(16384) as usize);
        }
        if let Some(num) = lower.strip_suffix("pt") {
            let milli = parse_nonneg_milli(num)?;
            return Some(((milli.saturating_mul(4) + 1500) / 3000).min(16384) as usize);
        }
    }
    None
}

fn parse_browser_grid_cols(val: &str) -> Option<usize> {
    let lower = to_ascii_lower(val.trim());
    if lower.is_empty() || lower == "none" || lower == "auto" {
        return None;
    }
    if let Some(inner) = lower
        .strip_prefix("repeat(")
        .and_then(|s| s.strip_suffix(')'))
    {
        if let Some(first) = inner.split(',').next() {
            let f = first.trim();
            if let Ok(n) = f.parse::<usize>() {
                if n > 0 {
                    return Some(n.min(16));
                }
            } else if f == "auto-fit" || f == "auto-fill" {
                return Some(2);
            }
        }
    }
    let count = split_css_value_tokens(&lower)
        .into_iter()
        .filter(|tok| !tok.starts_with('['))
        .count();
    if count > 0 {
        Some(count.min(16))
    } else {
        None
    }
}

fn parse_rgb_channel_u8(raw: &str) -> Option<u8> {
    let s = raw.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let milli = parse_nonneg_milli(pct)?;
        let val = (milli.saturating_mul(255) + 50_000) / 100_000;
        Some(val.min(255) as u8)
    } else {
        let milli = parse_nonneg_milli(s)?;
        Some(((milli + 500) / 1000).min(255) as u8)
    }
}

/// Parses a single CSS color token into `Some(Some(Color))` (visible), `Some(None)` (transparent),
/// or `None` (not a recognized color token).
fn parse_browser_color_token(tok: &str) -> Option<Option<crate::gfx::color::Color>> {
    use crate::gfx::color::Color;
    let lower = to_ascii_lower(tok.trim());
    if lower.is_empty() {
        return None;
    }
    if lower == "transparent" {
        return Some(None);
    }

    if let Some(hex) = lower.strip_prefix('#') {
        let b = hex.as_bytes();
        return match b.len() {
            3 => {
                let r = parse_hex_nibble(b[0])? * 17;
                let g = parse_hex_nibble(b[1])? * 17;
                let bl = parse_hex_nibble(b[2])? * 17;
                Some(Some(Color::rgb(r, g, bl)))
            }
            4 => {
                let r = parse_hex_nibble(b[0])? * 17;
                let g = parse_hex_nibble(b[1])? * 17;
                let bl = parse_hex_nibble(b[2])? * 17;
                let a = parse_hex_nibble(b[3])? * 17;
                if a == 0 {
                    Some(None)
                } else {
                    Some(Some(Color::rgb(r, g, bl)))
                }
            }
            6 => {
                let rgb = u32::from_str_radix(hex, 16).ok()?;
                Some(Some(Color::rgb(
                    ((rgb >> 16) & 0xFF) as u8,
                    ((rgb >> 8) & 0xFF) as u8,
                    (rgb & 0xFF) as u8,
                )))
            }
            8 => {
                let rgba = u32::from_str_radix(hex, 16).ok()?;
                let r = ((rgba >> 24) & 0xFF) as u8;
                let g = ((rgba >> 16) & 0xFF) as u8;
                let bl = ((rgba >> 8) & 0xFF) as u8;
                let a = (rgba & 0xFF) as u8;
                if a == 0 {
                    Some(None)
                } else {
                    Some(Some(Color::rgb(r, g, bl)))
                }
            }
            _ => None,
        };
    }

    if let Some(inner) = lower
        .strip_prefix("rgb(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let (rgb_part, alpha_part) = match inner.find('/') {
            Some(pos) => (&inner[..pos], Some(inner[pos + 1..].trim())),
            None => (inner, None),
        };
        let parts: Vec<&str> = if rgb_part.contains(',') {
            rgb_part.split(',').map(|p| p.trim()).collect()
        } else {
            rgb_part.split_ascii_whitespace().collect()
        };
        if parts.len() < 3 {
            return None;
        }
        let r = parse_rgb_channel_u8(parts[0])?;
        let g = parse_rgb_channel_u8(parts[1])?;
        let b = parse_rgb_channel_u8(parts[2])?;
        let a_str = alpha_part.or_else(|| parts.get(3).copied());
        if let Some(a_raw) = a_str {
            let a = parse_alpha_component(a_raw)?;
            if a == 0 {
                return Some(None);
            }
        }
        return Some(Some(Color::rgb(r, g, b)));
    }

    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let (rgb_part, alpha_part) = match inner.find('/') {
            Some(pos) => (&inner[..pos], Some(inner[pos + 1..].trim())),
            None => (inner, None),
        };
        let parts: Vec<&str> = if rgb_part.contains(',') {
            rgb_part.split(',').map(|p| p.trim()).collect()
        } else {
            rgb_part.split_ascii_whitespace().collect()
        };
        if parts.len() < 3 {
            return None;
        }
        let r = parse_rgb_channel_u8(parts[0])?;
        let g = parse_rgb_channel_u8(parts[1])?;
        let b = parse_rgb_channel_u8(parts[2])?;
        let a_raw = alpha_part.or_else(|| parts.get(3).copied())?;
        let a = parse_alpha_component(a_raw)?;
        if a == 0 {
            return Some(None);
        }
        return Some(Some(Color::rgb(r, g, b)));
    }

    let rgb: Option<(u8, u8, u8)> = match lower.as_str() {
        "black" => Some((0, 0, 0)),
        "white" => Some((255, 255, 255)),
        "red" => Some((255, 0, 0)),
        "green" => Some((0, 128, 0)),
        "lime" => Some((0, 255, 0)),
        "blue" => Some((0, 0, 255)),
        "yellow" => Some((255, 255, 0)),
        "cyan" | "aqua" => Some((0, 255, 255)),
        "magenta" | "fuchsia" => Some((255, 0, 255)),
        "gray" | "grey" => Some((128, 128, 128)),
        "silver" => Some((192, 192, 192)),
        "lightgray" | "lightgrey" => Some((211, 211, 211)),
        "darkgray" | "darkgrey" => Some((169, 169, 169)),
        "dimgray" | "dimgrey" => Some((105, 105, 105)),
        "gainsboro" => Some((220, 220, 220)),
        "whitesmoke" => Some((245, 245, 245)),
        "snow" => Some((255, 250, 250)),
        "ghostwhite" => Some((248, 248, 255)),
        "aliceblue" => Some((240, 248, 255)),
        "ivory" => Some((255, 255, 240)),
        "beige" => Some((245, 245, 220)),
        "orange" => Some((255, 165, 0)),
        "darkorange" => Some((255, 140, 0)),
        "orangered" => Some((255, 69, 0)),
        "tomato" => Some((255, 99, 71)),
        "coral" => Some((255, 127, 80)),
        "crimson" => Some((220, 20, 60)),
        "darkred" => Some((139, 0, 0)),
        "firebrick" => Some((178, 34, 34)),
        "maroon" => Some((128, 0, 0)),
        "pink" => Some((255, 192, 203)),
        "hotpink" => Some((255, 105, 180)),
        "deeppink" => Some((255, 20, 147)),
        "purple" => Some((128, 0, 128)),
        "rebeccapurple" => Some((102, 51, 153)),
        "indigo" => Some((75, 0, 130)),
        "violet" => Some((238, 130, 238)),
        "lavender" => Some((230, 230, 250)),
        "navy" => Some((0, 0, 128)),
        "darkblue" => Some((0, 0, 139)),
        "midnightblue" => Some((25, 25, 112)),
        "royalblue" => Some((65, 105, 225)),
        "dodgerblue" => Some((30, 144, 255)),
        "deepskyblue" => Some((0, 191, 255)),
        "skyblue" => Some((135, 206, 235)),
        "lightblue" => Some((173, 216, 230)),
        "steelblue" => Some((70, 130, 180)),
        "cornflowerblue" => Some((100, 149, 237)),
        "teal" => Some((0, 128, 128)),
        "darkcyan" => Some((0, 139, 139)),
        "turquoise" => Some((64, 224, 208)),
        "darkgreen" => Some((0, 100, 0)),
        "forestgreen" => Some((34, 139, 34)),
        "seagreen" => Some((46, 139, 87)),
        "lightgreen" => Some((144, 238, 144)),
        "olive" => Some((128, 128, 0)),
        "gold" => Some((255, 215, 0)),
        "khaki" => Some((240, 230, 140)),
        "brown" => Some((165, 42, 42)),
        "chocolate" => Some((210, 105, 30)),
        "tan" => Some((210, 180, 140)),
        "slate" | "slategray" | "slategrey" => Some((112, 128, 144)),
        "darkslategray" | "darkslategrey" => Some((47, 79, 79)),
        "lightslategray" | "lightslategrey" => Some((119, 136, 153)),
        _ => None,
    };
    rgb.map(|(r, g, b)| Some(Color::rgb(r, g, b)))
}

fn parse_browser_declarations(block: &str) -> Vec<CssDeclaration> {
    let mut decls = Vec::new();
    let bytes = block.as_bytes();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut quote: u8 = 0;
    let mut i = 0usize;

    while i <= bytes.len() {
        let is_sep = if i == bytes.len() {
            true
        } else {
            let b = bytes[i];
            if quote != 0 {
                if b == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if b == quote {
                    quote = 0;
                }
                false
            } else {
                match b {
                    b'"' | b'\'' => {
                        quote = b;
                        false
                    }
                    b'(' => {
                        paren += 1;
                        false
                    }
                    b')' => {
                        paren = paren.saturating_sub(1);
                        false
                    }
                    b';' if paren == 0 => true,
                    _ => false,
                }
            }
        };

        if is_sep {
            let trimmed = block[start..i].trim();
            start = i + 1;
            if !trimmed.is_empty() {
                if let Some(colon) = trimmed.find(':') {
                    let raw_name = trimmed[..colon].trim();
                    let name = if raw_name.starts_with("--") {
                        String::from(raw_name)
                    } else {
                        to_ascii_lower(raw_name)
                    };
                    let raw_val = trimmed[colon + 1..].trim();
                    if !name.is_empty() && !raw_val.is_empty() {
                        let (val_str, important) =
                            if let Some(stripped) = strip_important_suffix(raw_val) {
                                (stripped, true)
                            } else {
                                (raw_val, false)
                            };
                        decls.push(CssDeclaration {
                            name,
                            value: String::from(val_str),
                            important,
                        });
                    }
                }
            }
        }
        i += 1;
    }
    decls
}

fn is_css_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn try_expand_css_vars(
    raw: &str,
    vars: &[(String, String)],
    stack: &mut Vec<String>,
    depth: usize,
) -> Option<String> {
    if !contains_ascii_ci(raw, "var(") {
        return Some(String::from(raw));
    }
    if depth >= MAX_CSS_VAR_DEPTH {
        return None;
    }

    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;
    let mut quote: u8 = 0;

    while i < len {
        let b = bytes[i];
        if quote != 0 {
            out.push(b as char);
            if b == b'\\' && i + 1 < len {
                let ch = raw[i + 1..].chars().next().unwrap_or(' ');
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }

        if b == b'"' || b == b'\'' {
            quote = b;
            out.push(b as char);
            i += 1;
            continue;
        }

        if i + 4 <= len
            && raw[i..i + 4].eq_ignore_ascii_case("var(")
            && (i == 0 || !is_css_ident_byte(bytes[i - 1]))
        {
            let mut j = i + 4;
            let mut pd = 1usize;
            let mut inner_quote: u8 = 0;
            while j < len && pd > 0 {
                let jb = bytes[j];
                if inner_quote != 0 {
                    if jb == b'\\' && j + 1 < len {
                        j += 2;
                        continue;
                    }
                    if jb == inner_quote {
                        inner_quote = 0;
                    }
                } else if jb == b'"' || jb == b'\'' {
                    inner_quote = jb;
                } else if jb == b'(' {
                    pd += 1;
                } else if jb == b')' {
                    pd -= 1;
                    if pd == 0 {
                        break;
                    }
                }
                j += 1;
            }
            if pd != 0 {
                return None;
            }

            let inner = &raw[i + 4..j];
            let ib = inner.as_bytes();
            let mut comma_pos: Option<usize> = None;
            let mut c_pd = 0usize;
            let mut c_quote: u8 = 0;
            let mut k = 0usize;
            while k < ib.len() {
                let kb = ib[k];
                if c_quote != 0 {
                    if kb == b'\\' && k + 1 < ib.len() {
                        k += 2;
                        continue;
                    }
                    if kb == c_quote {
                        c_quote = 0;
                    }
                } else if kb == b'"' || kb == b'\'' {
                    c_quote = kb;
                } else if kb == b'(' {
                    c_pd += 1;
                } else if kb == b')' {
                    c_pd = c_pd.saturating_sub(1);
                } else if kb == b',' && c_pd == 0 {
                    comma_pos = Some(k);
                    break;
                }
                k += 1;
            }

            let (var_name, fallback) = match comma_pos {
                Some(cp) => (inner[..cp].trim(), Some(inner[cp + 1..].trim())),
                None => (inner.trim(), None),
            };
            if !var_name.starts_with("--") || var_name.len() <= 2 {
                return None;
            }

            let resolved = if !stack.iter().any(|s| s == var_name) {
                if let Some((_, raw_var_val)) = vars.iter().find(|(n, _)| n == var_name) {
                    stack.push(String::from(var_name));
                    let res = try_expand_css_vars(raw_var_val.trim(), vars, stack, depth + 1);
                    stack.pop();
                    res
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(piece) = resolved {
                out.push_str(&piece);
            } else if let Some(fb_raw) = fallback {
                let piece = try_expand_css_vars(fb_raw, vars, stack, depth + 1)?;
                out.push_str(&piece);
            } else {
                return None;
            }

            i = j + 1;
            continue;
        }

        let ch = raw[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }

    Some(out)
}

fn parse_signed_css_length_i32(tok: &str) -> Option<i32> {
    let trimmed = tok.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (neg, mag) = if let Some(rest) = trimmed.strip_prefix('-') {
        (true, rest.trim())
    } else if let Some(rest) = trimmed.strip_prefix('+') {
        (false, rest.trim())
    } else {
        (false, trimmed)
    };
    let lower = to_ascii_lower(mag);
    let px_u64 = if lower == "0" {
        0u64
    } else if let Some(num) = lower.strip_suffix("px") {
        (parse_nonneg_milli(num)? + 500) / 1000
    } else if let Some(num) = lower.strip_suffix("rem") {
        (parse_nonneg_milli(num)?.saturating_mul(16) + 500) / 1000
    } else if let Some(num) = lower.strip_suffix("em") {
        (parse_nonneg_milli(num)?.saturating_mul(16) + 500) / 1000
    } else if let Some(num) = lower.strip_suffix("pt") {
        (parse_nonneg_milli(num)?.saturating_mul(4) + 1500) / 3000
    } else {
        return None;
    };
    let clamped = px_u64.min(16384) as i32;
    Some(if neg { -clamped } else { clamped })
}

fn parse_signed_css_offset(val: &str) -> Option<Option<i32>> {
    let tok = split_css_value_tokens(val).into_iter().next()?;
    let lower = to_ascii_lower(tok);
    if lower == "auto" || lower == "none" {
        return Some(None);
    }
    parse_signed_css_length_i32(tok).map(Some)
}

fn parse_alpha_component_pct(raw: &str) -> Option<u8> {
    let s = raw.trim();
    if let Some(pct) = s.strip_suffix('%') {
        let milli = parse_nonneg_milli(pct)?;
        let val = (milli.saturating_mul(255) + 50_000) / 100_000;
        Some(val.min(255) as u8)
    } else {
        parse_alpha_component(s)
    }
}

fn parse_color_and_alpha_token(tok: &str) -> Option<(crate::gfx::color::Color, u8)> {
    use crate::gfx::color::Color;
    let lower = to_ascii_lower(tok.trim());
    if lower.is_empty() {
        return None;
    }
    if lower == "transparent" {
        return Some((Color::rgb(0, 0, 0), 0));
    }
    if let Some(hex) = lower.strip_prefix('#') {
        let b = hex.as_bytes();
        return match b.len() {
            3 => {
                let r = parse_hex_nibble(b[0])? * 17;
                let g = parse_hex_nibble(b[1])? * 17;
                let bl = parse_hex_nibble(b[2])? * 17;
                Some((Color::rgb(r, g, bl), 255))
            }
            4 => {
                let r = parse_hex_nibble(b[0])? * 17;
                let g = parse_hex_nibble(b[1])? * 17;
                let bl = parse_hex_nibble(b[2])? * 17;
                let a = parse_hex_nibble(b[3])? * 17;
                Some((Color::rgb(r, g, bl), a))
            }
            6 => {
                let rgb = u32::from_str_radix(hex, 16).ok()?;
                Some((
                    Color::rgb(
                        ((rgb >> 16) & 0xFF) as u8,
                        ((rgb >> 8) & 0xFF) as u8,
                        (rgb & 0xFF) as u8,
                    ),
                    255,
                ))
            }
            8 => {
                let rgba = u32::from_str_radix(hex, 16).ok()?;
                Some((
                    Color::rgb(
                        ((rgba >> 24) & 0xFF) as u8,
                        ((rgba >> 16) & 0xFF) as u8,
                        ((rgba >> 8) & 0xFF) as u8,
                    ),
                    (rgba & 0xFF) as u8,
                ))
            }
            _ => None,
        };
    }

    if let Some(inner) = lower
        .strip_prefix("rgb(")
        .or_else(|| lower.strip_prefix("rgba("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let is_rgba_fn = lower.starts_with("rgba(");
        let (rgb_part, alpha_part) = match inner.find('/') {
            Some(pos) => (&inner[..pos], Some(inner[pos + 1..].trim())),
            None => (inner, None),
        };
        let parts: Vec<&str> = if rgb_part.contains(',') {
            rgb_part.split(',').map(|p| p.trim()).collect()
        } else {
            rgb_part.split_ascii_whitespace().collect()
        };
        if parts.len() < 3 {
            return None;
        }
        let r = parse_rgb_channel_u8(parts[0])?;
        let g = parse_rgb_channel_u8(parts[1])?;
        let b = parse_rgb_channel_u8(parts[2])?;
        let a_str = alpha_part.or_else(|| parts.get(3).copied());
        let a = match a_str {
            Some(a_raw) => parse_alpha_component_pct(a_raw)?,
            None if is_rgba_fn => return None,
            None => 255,
        };
        return Some((Color::rgb(r, g, b), a));
    }

    match parse_browser_color_token(tok)? {
        Some(col) => Some((col, 255)),
        None => Some((Color::rgb(0, 0, 0), 0)),
    }
}

fn parse_box_shadow(
    val: &str,
) -> Option<Option<(i32, i32, usize, crate::gfx::color::Color, u8)>> {
    use crate::gfx::color::Color;
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = to_ascii_lower(trimmed);
    if lower == "none" {
        return Some(None);
    }

    for piece in split_selector_commas(trimmed) {
        let tokens = split_css_value_tokens(piece);
        if tokens.is_empty() {
            continue;
        }
        let mut lengths: Vec<i32> = Vec::new();
        let mut color_alpha: Option<(Color, u8)> = None;
        let mut valid = true;

        for tok in tokens {
            if tok.eq_ignore_ascii_case("inset") {
                continue;
            }
            if let Some(len_px) = parse_signed_css_length_i32(tok) {
                lengths.push(len_px);
            } else if color_alpha.is_none() {
                if let Some(ca) = parse_color_and_alpha_token(tok) {
                    color_alpha = Some(ca);
                } else {
                    valid = false;
                    break;
                }
            } else {
                valid = false;
                break;
            }
        }

        if valid && (2..=4).contains(&lengths.len()) {
            let dx = lengths[0];
            let dy = lengths[1];
            let blur_px = if lengths.len() >= 3 {
                lengths[2].max(0) as usize
            } else {
                0
            };
            let (col, alpha) = color_alpha.unwrap_or((Color::rgb(0, 0, 0), 255));
            return Some(Some((dx, dy, blur_px, col, alpha)));
        }
    }

    None
}

fn parse_gradient_direction_horizontal(arg: &str) -> Option<bool> {
    let lower = to_ascii_lower(arg.trim());
    if lower.is_empty() {
        return None;
    }
    if let Some(rest) = lower.strip_prefix("to ") {
        let words: Vec<&str> = rest.split_ascii_whitespace().collect();
        if words.is_empty() {
            return None;
        }
        return match words[0] {
            "right" | "left" => Some(true),
            "top" | "bottom" => Some(false),
            _ => None,
        };
    }
    let (neg, mag) = if let Some(r) = lower.strip_prefix('-') {
        (true, r.trim())
    } else if let Some(r) = lower.strip_prefix('+') {
        (false, r.trim())
    } else {
        (false, lower.as_str())
    };
    if let Some(deg_str) = mag.strip_suffix("deg") {
        let milli = parse_nonneg_milli(deg_str)?;
        let mut deg = ((milli + 500) / 1000) as i64;
        if neg {
            deg = -deg;
        }
        let rem = deg.rem_euclid(180);
        return Some((45..=135).contains(&rem));
    }
    if let Some(turn_str) = mag.strip_suffix("turn") {
        let milli = parse_nonneg_milli(turn_str)?;
        let mut deg = ((milli.saturating_mul(360) + 500) / 1000) as i64;
        if neg {
            deg = -deg;
        }
        let rem = deg.rem_euclid(180);
        return Some((45..=135).contains(&rem));
    }
    None
}

fn parse_linear_gradient(
    val: &str,
) -> Option<(crate::gfx::color::Color, crate::gfx::color::Color, bool)> {
    use crate::gfx::color::Color;
    let bytes = val.as_bytes();
    let needle = b"linear-gradient(";
    if bytes.len() < needle.len() {
        return None;
    }
    let mut start_idx: Option<usize> = None;
    for i in 0..=(bytes.len() - needle.len()) {
        if val[i..i + needle.len()].eq_ignore_ascii_case("linear-gradient(") {
            start_idx = Some(i + needle.len());
            break;
        }
    }
    let arg_start = start_idx?;
    let mut j = arg_start;
    let mut pd = 1usize;
    while j < bytes.len() && pd > 0 {
        if bytes[j] == b'(' {
            pd += 1;
        } else if bytes[j] == b')' {
            pd -= 1;
            if pd == 0 {
                break;
            }
        }
        j += 1;
    }
    if pd != 0 {
        return None;
    }

    let inner = &val[arg_start..j];
    let parts = split_selector_commas(inner);
    if parts.len() < 2 {
        return None;
    }

    let mut idx = 0usize;
    let mut horizontal = false;
    if let Some(h) = parse_gradient_direction_horizontal(parts[0]) {
        horizontal = h;
        idx = 1;
    }

    let mut stops: Vec<Color> = Vec::new();
    for part in &parts[idx..] {
        let mut found_col: Option<Color> = None;
        for tok in split_css_value_tokens(part) {
            if let Some(opt_col) = parse_browser_color_token(tok) {
                found_col = Some(opt_col.unwrap_or(Color::rgb(0, 0, 0)));
                break;
            }
        }
        if let Some(c) = found_col {
            stops.push(c);
        }
    }

    if stops.len() < 2 {
        return None;
    }
    Some((stops[0], stops[stops.len() - 1], horizontal))
}

fn parse_css_content_string(val: &str) -> Option<Option<String>> {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = to_ascii_lower(trimmed);
    if lower == "none" || lower == "normal" {
        return Some(None);
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && (bytes[0] == b'"' || bytes[0] == b'\'') && bytes[bytes.len() - 1] == bytes[0] {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('n') | Some('a') | Some('A') => out.push('\n'),
                    Some(escaped) => out.push(escaped),
                    None => {}
                }
            } else {
                out.push(ch);
            }
        }
        return Some(Some(out));
    }
    None
}

fn parse_browser_color_from_shorthand(val: &str) -> Option<Option<crate::gfx::color::Color>> {
    let tokens = split_css_value_tokens(val);
    if tokens.len() == 1 {
        let lower = to_ascii_lower(tokens[0]);
        if lower == "none" {
            return Some(None);
        }
    }
    let mut saw_transparent = false;
    for tok in tokens {
        if contains_ascii_ci(tok, "gradient(") {
            continue;
        }
        if let Some(parsed) = parse_browser_color_token(tok) {
            if parsed.is_some() {
                return Some(parsed);
            }
            saw_transparent = true;
        }
    }
    if saw_transparent {
        Some(None)
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowserDisplay {
    Block,
    Flex,
    InlineFlex,
    Grid,
    InlineGrid,
    Inline,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BrowserTextAlign {
    Left,
    Center,
    Right,
}

#[derive(Default)]
struct BrowserCascadeState {
    display: Option<(CascadePriority, BrowserDisplay)>,
    hidden_vis: Option<(CascadePriority, bool)>,
    zero_opacity: Option<(CascadePriority, bool)>,
    flex_column: Option<(CascadePriority, bool)>,
    grid_cols: Option<(CascadePriority, usize)>,
    bg_color: Option<(CascadePriority, Option<crate::gfx::color::Color>)>,
    fg_color: Option<(CascadePriority, crate::gfx::color::Color)>,
    border_color: Option<(CascadePriority, Option<crate::gfx::color::Color>)>,
    border_radius: Option<(CascadePriority, usize)>,
    font_size_px: Option<(CascadePriority, u16)>,
    font_bold: Option<(CascadePriority, bool)>,
    text_align: Option<(CascadePriority, BrowserTextAlign)>,
    width_px: Option<(CascadePriority, Option<usize>)>,
    max_width_px: Option<(CascadePriority, Option<usize>)>,
    height_px: Option<(CascadePriority, Option<usize>)>,
    padding_px: Option<(CascadePriority, usize)>,
    gap_px: Option<(CascadePriority, usize)>,
    position: Option<(CascadePriority, CssPositionMode)>,
    z_index: Option<(CascadePriority, i32)>,
    top_px: Option<(CascadePriority, Option<i32>)>,
    left_px: Option<(CascadePriority, Option<i32>)>,
    right_px: Option<(CascadePriority, Option<i32>)>,
    bottom_px: Option<(CascadePriority, Option<i32>)>,
    flex_wrap: Option<(CascadePriority, bool)>,
    overflow_hidden: Option<(CascadePriority, bool)>,
    box_shadow: Option<(
        CascadePriority,
        Option<(i32, i32, usize, crate::gfx::color::Color, u8)>,
    )>,
    linear_gradient: Option<(
        CascadePriority,
        Option<(crate::gfx::color::Color, crate::gfx::color::Color, bool)>,
    )>,
    before_content: Option<(CascadePriority, Option<String>)>,
    after_content: Option<(CascadePriority, Option<String>)>,
}

fn apply_browser_decl(
    state: &mut BrowserCascadeState,
    name: &str,
    val: &str,
    prio: CascadePriority,
) {
    match name {
        "display" => {
            let v = to_ascii_lower(val.trim());
            let parsed = match v.as_str() {
                "none" => Some(BrowserDisplay::None),
                "flex" => Some(BrowserDisplay::Flex),
                "inline-flex" => Some(BrowserDisplay::InlineFlex),
                "grid" => Some(BrowserDisplay::Grid),
                "inline-grid" => Some(BrowserDisplay::InlineGrid),
                "inline" | "inline-block" => Some(BrowserDisplay::Inline),
                "block" | "flow-root" | "list-item" | "table" => Some(BrowserDisplay::Block),
                _ => None,
            };
            if let Some(d) = parsed {
                update_slot(&mut state.display, prio, d);
            }
        }
        "visibility" => {
            let v = to_ascii_lower(val.trim());
            match v.as_str() {
                "hidden" | "collapse" => update_slot(&mut state.hidden_vis, prio, true),
                "visible" => update_slot(&mut state.hidden_vis, prio, false),
                _ => {}
            }
        }
        "opacity" => {
            if let Some(alpha) = parse_alpha_component(val) {
                update_slot(&mut state.zero_opacity, prio, alpha == 0);
            }
        }
        "flex-direction" => {
            let v = to_ascii_lower(val.trim());
            match v.as_str() {
                "column" | "column-reverse" | "col" => {
                    update_slot(&mut state.flex_column, prio, true)
                }
                "row" | "row-reverse" => update_slot(&mut state.flex_column, prio, false),
                _ => {}
            }
        }
        "flex-wrap" => {
            let v = to_ascii_lower(val.trim());
            match v.as_str() {
                "wrap" | "wrap-reverse" => update_slot(&mut state.flex_wrap, prio, true),
                "nowrap" => update_slot(&mut state.flex_wrap, prio, false),
                _ => {}
            }
        }
        "flex-flow" => {
            for tok in val.split_ascii_whitespace() {
                let lower = to_ascii_lower(tok);
                match lower.as_str() {
                    "column" | "column-reverse" | "col" => {
                        update_slot(&mut state.flex_column, prio, true)
                    }
                    "row" | "row-reverse" => update_slot(&mut state.flex_column, prio, false),
                    "wrap" | "wrap-reverse" => update_slot(&mut state.flex_wrap, prio, true),
                    "nowrap" => update_slot(&mut state.flex_wrap, prio, false),
                    _ => {}
                }
            }
        }
        "overflow" | "overflow-x" | "overflow-y" => {
            let lower = to_ascii_lower(val.trim());
            let mut saw_any = false;
            let mut is_hidden = false;
            for tok in lower.split_ascii_whitespace() {
                match tok {
                    "hidden" | "clip" => {
                        saw_any = true;
                        is_hidden = true;
                    }
                    "visible" | "auto" | "scroll" => {
                        saw_any = true;
                    }
                    _ => {}
                }
            }
            if saw_any {
                update_slot(&mut state.overflow_hidden, prio, is_hidden);
            }
        }
        "position" => {
            let v = to_ascii_lower(val.trim());
            let mode = match v.as_str() {
                "static" => Some(CssPositionMode::Static),
                "relative" => Some(CssPositionMode::Relative),
                "absolute" => Some(CssPositionMode::Absolute),
                "fixed" => Some(CssPositionMode::Fixed),
                "sticky" | "-webkit-sticky" => Some(CssPositionMode::Sticky),
                _ => None,
            };
            if let Some(m) = mode {
                update_slot(&mut state.position, prio, m);
            }
        }
        "z-index" => {
            let lower = to_ascii_lower(val.trim());
            if lower == "auto" {
                update_slot(&mut state.z_index, prio, 0);
            } else if let Ok(z) = lower.parse::<i32>() {
                update_slot(&mut state.z_index, prio, z);
            }
        }
        "top" => {
            if let Some(off) = parse_signed_css_offset(val) {
                update_slot(&mut state.top_px, prio, off);
            }
        }
        "left" => {
            if let Some(off) = parse_signed_css_offset(val) {
                update_slot(&mut state.left_px, prio, off);
            }
        }
        "right" => {
            if let Some(off) = parse_signed_css_offset(val) {
                update_slot(&mut state.right_px, prio, off);
            }
        }
        "bottom" => {
            if let Some(off) = parse_signed_css_offset(val) {
                update_slot(&mut state.bottom_px, prio, off);
            }
        }
        "inset" => {
            if let Some(off) = parse_signed_css_offset(val) {
                update_slot(&mut state.top_px, prio, off);
                update_slot(&mut state.left_px, prio, off);
                update_slot(&mut state.right_px, prio, off);
                update_slot(&mut state.bottom_px, prio, off);
            }
        }
        "box-shadow" => {
            if let Some(shadow_opt) = parse_box_shadow(val) {
                update_slot(&mut state.box_shadow, prio, shadow_opt);
            }
        }
        "grid-template-columns" => {
            if let Some(cols) = parse_browser_grid_cols(val) {
                update_slot(&mut state.grid_cols, prio, cols);
            }
        }
        "background" => {
            let has_grad = if let Some(grad) = parse_linear_gradient(val) {
                update_slot(&mut state.linear_gradient, prio, Some(grad));
                true
            } else {
                false
            };
            if let Some(col_opt) = parse_browser_color_from_shorthand(val) {
                update_slot(&mut state.bg_color, prio, col_opt);
                if !has_grad {
                    update_slot(&mut state.linear_gradient, prio, None);
                }
            }
        }
        "background-color" => {
            if let Some(col_opt) = parse_browser_color_from_shorthand(val) {
                update_slot(&mut state.bg_color, prio, col_opt);
            }
        }
        "background-image" => {
            let lower = to_ascii_lower(val.trim());
            if lower == "none" {
                update_slot(&mut state.linear_gradient, prio, None);
            } else if let Some(grad) = parse_linear_gradient(val) {
                update_slot(&mut state.linear_gradient, prio, Some(grad));
            }
        }
        "color" => {
            if let Some(Some(col)) = parse_browser_color_token(val) {
                update_slot(&mut state.fg_color, prio, col);
            }
        }
        "border" | "border-color" => {
            let trimmed_lower = to_ascii_lower(val.trim());
            if trimmed_lower == "none" || trimmed_lower == "0" {
                update_slot(&mut state.border_color, prio, None);
            } else if let Some(col_opt) = parse_browser_color_from_shorthand(val) {
                update_slot(&mut state.border_color, prio, col_opt);
            }
        }
        "border-radius" => {
            if let Some(px) = parse_css_px_or_em(val, true) {
                update_slot(&mut state.border_radius, prio, px);
            }
        }
        "font-size" => {
            let lower = to_ascii_lower(val.trim());
            let parsed_px = parse_css_px_or_em(&lower, true).or_else(|| match lower.as_str() {
                "xx-small" => Some(10),
                "x-small" => Some(11),
                "small" => Some(13),
                "medium" => Some(16),
                "large" => Some(18),
                "x-large" => Some(24),
                "xx-large" => Some(32),
                _ => None,
            });
            if let Some(px) = parsed_px {
                update_slot(&mut state.font_size_px, prio, px.clamp(6, 128) as u16);
            }
        }
        "font-weight" => {
            let lower = to_ascii_lower(val.trim());
            match lower.as_str() {
                "bold" | "bolder" => update_slot(&mut state.font_bold, prio, true),
                "normal" | "lighter" => update_slot(&mut state.font_bold, prio, false),
                _ => {
                    if let Ok(weight) = lower.parse::<u16>() {
                        update_slot(&mut state.font_bold, prio, weight >= 600);
                    }
                }
            }
        }
        "text-align" => {
            let lower = to_ascii_lower(val.trim());
            match lower.as_str() {
                "center" => update_slot(&mut state.text_align, prio, BrowserTextAlign::Center),
                "right" | "end" => {
                    update_slot(&mut state.text_align, prio, BrowserTextAlign::Right)
                }
                "left" | "start" | "justify" => {
                    update_slot(&mut state.text_align, prio, BrowserTextAlign::Left)
                }
                _ => {}
            }
        }
        "width" => {
            let lower = to_ascii_lower(val.trim());
            if lower == "auto" || lower == "none" {
                update_slot(&mut state.width_px, prio, None);
            } else if let Some(px) = parse_css_px_or_em(&lower, true) {
                update_slot(&mut state.width_px, prio, Some(px));
            }
        }
        "max-width" => {
            let lower = to_ascii_lower(val.trim());
            if lower == "auto" || lower == "none" {
                update_slot(&mut state.max_width_px, prio, None);
            } else if let Some(px) = parse_css_px_or_em(&lower, true) {
                update_slot(&mut state.max_width_px, prio, Some(px));
            }
        }
        "height" => {
            let lower = to_ascii_lower(val.trim());
            if lower == "auto" || lower == "none" {
                update_slot(&mut state.height_px, prio, None);
            } else if let Some(px) = parse_css_px_or_em(&lower, true) {
                update_slot(&mut state.height_px, prio, Some(px));
            }
        }
        "padding" => {
            if let Some(px) = parse_css_px_or_em(val, true) {
                update_slot(&mut state.padding_px, prio, px);
            }
        }
        "gap" | "grid-gap" | "column-gap" | "row-gap" => {
            if let Some(px) = parse_css_px_or_em(val, true) {
                update_slot(&mut state.gap_px, prio, px);
            }
        }
        _ => {}
    }
}

fn upsert_custom_var(
    vars: &mut Vec<(String, (u8, CascadePriority), String)>,
    name: &str,
    scope: u8,
    prio: CascadePriority,
    value: &str,
) {
    let key = (scope, prio);
    if let Some((_, prev_key, prev_val)) = vars.iter_mut().find(|(n, _, _)| n == name) {
        if key >= *prev_key {
            *prev_key = key;
            *prev_val = String::from(value);
        }
    } else {
        vars.push((String::from(name), key, String::from(value)));
    }
}

/// Sorts `(index, z_index)` pairs in stable ascending painter's-algorithm stacking context order.
#[allow(dead_code)]
pub fn sort_indices_by_z_index(z_list: &[(usize, i32)]) -> Vec<usize> {
    let mut tagged: Vec<(i32, usize, usize)> = Vec::with_capacity(z_list.len());
    for (seq, &(idx, z)) in z_list.iter().enumerate() {
        tagged.push((z, seq, idx));
    }
    tagged.sort_unstable_by_key(|&(z, seq, _)| (z, seq));
    let mut out = Vec::with_capacity(tagged.len());
    for (_, _, idx) in tagged {
        out.push(idx);
    }
    out
}

impl BrowserCssEngine {
    /// Creates an empty browser CSS cascade engine with default viewport `(1280, 800, light)`.
    pub fn new() -> Self {
        Self {
            rules: Vec::new(),
            viewport: ViewportMediaContext::default(),
        }
    }

    /// Creates a CSS cascade engine configured for an explicit live `(width, height, dark_mode)` viewport.
    #[allow(dead_code)]
    pub fn new_for_viewport(width: usize, height: usize, dark_mode: bool) -> Self {
        Self {
            rules: Vec::new(),
            viewport: ViewportMediaContext {
                width,
                height,
                dark_mode,
            },
        }
    }

    /// Updates the viewport context used for subsequent `@media` evaluations.
    #[allow(dead_code)]
    pub fn set_viewport(&mut self, width: usize, height: usize, dark_mode: bool) {
        self.viewport = ViewportMediaContext {
            width,
            height,
            dark_mode,
        };
    }

    /// Parses CSS with `@media` rules evaluated against an explicit `(width, height, dark_mode)` context.
    #[allow(dead_code)]
    pub fn add_css_for_viewport(&mut self, css: &str, width: usize, height: usize, dark_mode: bool) {
        let prev = self.viewport;
        self.viewport = ViewportMediaContext {
            width,
            height,
            dark_mode,
        };
        self.add_css_depth(css, 0);
        self.viewport = prev;
    }

    /// Sorts `(index, z_index)` pairs in stable ascending painter's-algorithm stacking context order.
    #[allow(dead_code)]
    pub fn sort_indices_by_z_index(z_list: &[(usize, i32)]) -> Vec<usize> {
        sort_indices_by_z_index(z_list)
    }

    /// Parses and appends CSS stylesheet rules up to the bounded 512-rule cap.
    ///
    /// Strips `/* ... */` comments, evaluates `@media` blocks against the live viewport context,
    /// safely skips `@keyframes`/`@font-face`/`@import`/`@charset` blocks without losing subsequent
    /// rules, splits comma selectors, and indexes tag, `.class`, `#id`, `tag.class`, pseudo-classes,
    /// pseudo-elements, and descendant tail selectors.
    pub fn add_css(&mut self, css: &str) {
        self.add_css_depth(css, 0);
    }

    fn add_css_depth(&mut self, css: &str, recursion_depth: usize) {
        if recursion_depth > 4 || self.rules.len() >= MAX_BROWSER_CSS_RULES || css.is_empty() {
            return;
        }
        let cleaned = strip_css_comments(css);
        let bytes = cleaned.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;

        while i < len && self.rules.len() < MAX_BROWSER_CSS_RULES {
            while i < len && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= len {
                break;
            }

            // Evaluate @media blocks against the live viewport; skip other @-rules safely.
            if bytes[i] == b'@' {
                if let Some((hdr, body, next_i)) = split_at_rule_header_and_body(&cleaned, i) {
                    let is_media = hdr.len() >= 6
                        && hdr[..6].eq_ignore_ascii_case("@media")
                        && (hdr.len() == 6
                            || hdr.as_bytes()[6].is_ascii_whitespace()
                            || hdr.as_bytes()[6] == b'(');
                    if is_media {
                        let cond = &hdr[6..];
                        if eval_media_query(cond, self.viewport) {
                            self.add_css_depth(body, recursion_depth + 1);
                        }
                    }
                    i = next_i;
                    continue;
                }
                let mut depth = 0usize;
                let mut quote: u8 = 0;
                while i < len {
                    let b = bytes[i];
                    if quote != 0 {
                        if b == b'\\' && i + 1 < len {
                            i += 2;
                            continue;
                        }
                        if b == quote {
                            quote = 0;
                        }
                        i += 1;
                        continue;
                    }
                    if b == b'"' || b == b'\'' {
                        quote = b;
                        i += 1;
                    } else if b == b';' && depth == 0 {
                        i += 1;
                        break;
                    } else if b == b'{' {
                        depth += 1;
                        i += 1;
                    } else if b == b'}' {
                        i += 1;
                        if depth <= 1 {
                            break;
                        }
                        depth -= 1;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }

            let sel_start = i;
            let mut quote: u8 = 0;
            while i < len {
                let b = bytes[i];
                if quote != 0 {
                    if b == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if b == quote {
                        quote = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = b;
                } else if b == b'{' {
                    break;
                } else if b == b'}' {
                    // Stray closing brace: resync after it
                    i += 1;
                    break;
                }
                i += 1;
            }
            if i >= len || bytes[i] != b'{' {
                continue;
            }
            let sel_str = &cleaned[sel_start..i];
            i += 1; // skip '{'

            let decl_start = i;
            let mut brace_depth = 1usize;
            quote = 0;
            while i < len && brace_depth > 0 {
                let b = bytes[i];
                if quote != 0 {
                    if b == b'\\' && i + 1 < len {
                        i += 2;
                        continue;
                    }
                    if b == quote {
                        quote = 0;
                    }
                } else if b == b'"' || b == b'\'' {
                    quote = b;
                } else if b == b'{' {
                    brace_depth += 1;
                } else if b == b'}' {
                    brace_depth -= 1;
                    if brace_depth == 0 {
                        break;
                    }
                }
                i += 1;
            }
            let decl_str = &cleaned[decl_start..i];
            if i < len && bytes[i] == b'}' {
                i += 1;
            }

            let mut selectors = Vec::new();
            for piece in split_selector_commas(sel_str) {
                if let Some(sel) = parse_browser_selector(piece) {
                    selectors.push(sel);
                }
            }
            if selectors.is_empty() {
                continue;
            }
            let declarations = parse_browser_declarations(decl_str);
            if !declarations.is_empty() {
                self.rules.push(BrowserCssRule {
                    selectors,
                    declarations,
                });
            }
        }
    }

    /// Cascades all matching stylesheet rules by specificity (`tag < class < id < inline style`)
    /// plus `!important`, source order, CSS custom properties (`var(--*)`), structural/hover
    /// pseudo-classes, and `::before`/`::after` `content` into a resolved [`BrowserCssProps`].
    #[allow(dead_code)]
    pub fn resolve_with_state(
        &self,
        tag: &str,
        id: Option<&str>,
        classes: &str,
        inline_style: &str,
        child_index: usize,
        child_count: usize,
        hovered: bool,
    ) -> BrowserCssProps {
        let tag_lower = to_ascii_lower(tag.trim());
        let clean_id = id.map(|s| s.trim()).filter(|s| !s.is_empty());
        let class_list: Vec<&str> = classes
            .split_ascii_whitespace()
            .filter(|c| !c.is_empty())
            .collect();
        let inline_decls = if inline_style.trim().is_empty() {
            Vec::new()
        } else {
            parse_browser_declarations(inline_style)
        };

        // Pass 1: Collect CSS custom properties (`--*`) from `:root`/`html`, `body`,
        // matching element rules, and inline `style`.
        let mut raw_vars: Vec<(String, (u8, CascadePriority), String)> = Vec::new();
        let mut var_order: u32 = 0;

        for rule in &self.rules {
            let mut best_elem_spec: Option<Specificity> = None;
            let mut best_doc_scope: Option<(u8, Specificity)> = None;

            for sel in &rule.selectors {
                if sel.matches_state(
                    &tag_lower,
                    clean_id,
                    &class_list,
                    child_index,
                    child_count,
                    hovered,
                    None,
                ) {
                    best_elem_spec = match best_elem_spec {
                        None => Some(sel.specificity),
                        Some(prev) => Some(prev.max(sel.specificity)),
                    };
                } else if let Some(doc_scope) = sel.doc_var_scope() {
                    // `html` does not inherit from `body`
                    if !(tag_lower == "html" && doc_scope == 1) {
                        let cand = (doc_scope, sel.specificity);
                        best_doc_scope = match best_doc_scope {
                            None => Some(cand),
                            Some(prev) => Some(prev.max(cand)),
                        };
                    }
                }
            }

            let var_match = if let Some(spec) = best_elem_spec {
                Some((2u8, spec))
            } else {
                best_doc_scope
            };

            if let Some((scope, spec)) = var_match {
                for decl in &rule.declarations {
                    if decl.name.starts_with("--") {
                        var_order = var_order.saturating_add(1);
                        let prio = CascadePriority {
                            important: decl.important,
                            inline: false,
                            specificity: spec,
                            order: var_order,
                        };
                        upsert_custom_var(&mut raw_vars, &decl.name, scope, prio, &decl.value);
                    }
                }
            }
        }

        for decl in &inline_decls {
            if decl.name.starts_with("--") {
                var_order = var_order.saturating_add(1);
                let prio = CascadePriority {
                    important: decl.important,
                    inline: true,
                    specificity: Specificity(u16::MAX, u16::MAX, u16::MAX),
                    order: var_order,
                };
                upsert_custom_var(&mut raw_vars, &decl.name, 2, prio, &decl.value);
            }
        }

        let vars: Vec<(String, String)> = raw_vars
            .into_iter()
            .map(|(n, _, v)| (n, v))
            .collect();

        // Pass 2: Cascade normal declarations + `::before`/`::after` `content` with `var(...)` expansion.
        let mut cascade = BrowserCascadeState::default();
        let mut order: u32 = 0;
        let mut var_stack: Vec<String> = Vec::new();

        for rule in &self.rules {
            let mut best_spec: Option<Specificity> = None;
            let mut best_before_spec: Option<Specificity> = None;
            let mut best_after_spec: Option<Specificity> = None;

            for sel in &rule.selectors {
                if sel.matches_state(
                    &tag_lower,
                    clean_id,
                    &class_list,
                    child_index,
                    child_count,
                    hovered,
                    None,
                ) {
                    best_spec = match best_spec {
                        None => Some(sel.specificity),
                        Some(prev) => Some(prev.max(sel.specificity)),
                    };
                }
                if sel.matches_state(
                    &tag_lower,
                    clean_id,
                    &class_list,
                    child_index,
                    child_count,
                    hovered,
                    Some(BrowserPseudoElement::Before),
                ) {
                    best_before_spec = match best_before_spec {
                        None => Some(sel.specificity),
                        Some(prev) => Some(prev.max(sel.specificity)),
                    };
                }
                if sel.matches_state(
                    &tag_lower,
                    clean_id,
                    &class_list,
                    child_index,
                    child_count,
                    hovered,
                    Some(BrowserPseudoElement::After),
                ) {
                    best_after_spec = match best_after_spec {
                        None => Some(sel.specificity),
                        Some(prev) => Some(prev.max(sel.specificity)),
                    };
                }
            }

            if let Some(spec) = best_spec {
                for decl in &rule.declarations {
                    if decl.name.starts_with("--") {
                        continue;
                    }
                    order = order.saturating_add(1);
                    var_stack.clear();
                    let Some(expanded) = try_expand_css_vars(&decl.value, &vars, &mut var_stack, 0)
                    else {
                        continue;
                    };
                    let prio = CascadePriority {
                        important: decl.important,
                        inline: false,
                        specificity: spec,
                        order,
                    };
                    apply_browser_decl(&mut cascade, &decl.name, &expanded, prio);
                }
            }

            if let Some(spec) = best_before_spec {
                for decl in &rule.declarations {
                    if decl.name == "content" {
                        order = order.saturating_add(1);
                        var_stack.clear();
                        if let Some(expanded) =
                            try_expand_css_vars(&decl.value, &vars, &mut var_stack, 0)
                        {
                            if let Some(parsed_content) = parse_css_content_string(&expanded) {
                                let prio = CascadePriority {
                                    important: decl.important,
                                    inline: false,
                                    specificity: spec,
                                    order,
                                };
                                update_slot(&mut cascade.before_content, prio, parsed_content);
                            }
                        }
                    }
                }
            }

            if let Some(spec) = best_after_spec {
                for decl in &rule.declarations {
                    if decl.name == "content" {
                        order = order.saturating_add(1);
                        var_stack.clear();
                        if let Some(expanded) =
                            try_expand_css_vars(&decl.value, &vars, &mut var_stack, 0)
                        {
                            if let Some(parsed_content) = parse_css_content_string(&expanded) {
                                let prio = CascadePriority {
                                    important: decl.important,
                                    inline: false,
                                    specificity: spec,
                                    order,
                                };
                                update_slot(&mut cascade.after_content, prio, parsed_content);
                            }
                        }
                    }
                }
            }
        }

        for decl in &inline_decls {
            if decl.name.starts_with("--") {
                continue;
            }
            order = order.saturating_add(1);
            var_stack.clear();
            let Some(expanded) = try_expand_css_vars(&decl.value, &vars, &mut var_stack, 0) else {
                continue;
            };
            let prio = CascadePriority {
                important: decl.important,
                inline: true,
                specificity: Specificity(u16::MAX, u16::MAX, u16::MAX),
                order,
            };
            apply_browser_decl(&mut cascade, &decl.name, &expanded, prio);
        }

        let mut props = BrowserCssProps::default();
        if let Some((_, disp)) = cascade.display {
            match disp {
                BrowserDisplay::None => props.display_none = true,
                BrowserDisplay::Flex => props.display_flex = true,
                BrowserDisplay::InlineFlex => {
                    props.display_flex = true;
                    props.display_inline = true;
                }
                BrowserDisplay::Grid => props.display_grid = true,
                BrowserDisplay::InlineGrid => {
                    props.display_grid = true;
                    props.display_inline = true;
                }
                BrowserDisplay::Inline => props.display_inline = true,
                BrowserDisplay::Block => {}
            }
        }
        if cascade.hidden_vis.map(|(_, v)| v).unwrap_or(false)
            || cascade.zero_opacity.map(|(_, v)| v).unwrap_or(false)
        {
            props.display_none = true;
        }
        if let Some((_, fc)) = cascade.flex_column {
            props.flex_column = fc;
        }
        if let Some((_, gc)) = cascade.grid_cols {
            props.grid_cols = gc;
        }
        if let Some((_, bg)) = cascade.bg_color {
            props.bg_color = bg;
        }
        if let Some((_, fg)) = cascade.fg_color {
            props.fg_color = Some(fg);
        }
        if let Some((_, bc)) = cascade.border_color {
            props.border_color = bc;
        }
        if let Some((_, br)) = cascade.border_radius {
            props.border_radius = br;
        }
        if let Some((_, fs)) = cascade.font_size_px {
            props.font_size_px = Some(fs);
        }
        if let Some((_, fb)) = cascade.font_bold {
            props.font_bold = fb;
        }
        if let Some((_, ta)) = cascade.text_align {
            match ta {
                BrowserTextAlign::Center => props.text_align_center = true,
                BrowserTextAlign::Right => props.text_align_right = true,
                BrowserTextAlign::Left => {}
            }
        }
        if let Some((_, w)) = cascade.width_px {
            props.width_px = w;
        }
        if let Some((_, mw)) = cascade.max_width_px {
            props.max_width_px = mw;
        }
        if let Some((_, h)) = cascade.height_px {
            props.height_px = h;
        }
        if let Some((_, p)) = cascade.padding_px {
            props.padding_px = p;
        }
        if let Some((_, g)) = cascade.gap_px {
            props.gap_px = g;
        }
        if let Some((_, pos)) = cascade.position {
            props.position = pos;
        }
        if let Some((_, z)) = cascade.z_index {
            props.z_index = z;
        }
        if let Some((_, top)) = cascade.top_px {
            props.top_px = top;
        }
        if let Some((_, left)) = cascade.left_px {
            props.left_px = left;
        }
        if let Some((_, right)) = cascade.right_px {
            props.right_px = right;
        }
        if let Some((_, bottom)) = cascade.bottom_px {
            props.bottom_px = bottom;
        }
        if let Some((_, fw)) = cascade.flex_wrap {
            props.flex_wrap = fw;
        }
        if let Some((_, oh)) = cascade.overflow_hidden {
            props.overflow_hidden = oh;
        }
        if let Some((_, bs)) = cascade.box_shadow {
            props.box_shadow = bs;
        }
        if let Some((_, lg)) = cascade.linear_gradient {
            props.linear_gradient = lg;
        }
        if let Some((_, bc)) = cascade.before_content {
            props.before_content = bc;
        }
        if let Some((_, ac)) = cascade.after_content {
            props.after_content = ac;
        }

        props
    }

    /// Cascades all matching stylesheet rules by specificity (`tag < class < id < inline style`)
    /// plus `!important` and source order into a resolved [`BrowserCssProps`].
    pub fn resolve(
        &self,
        tag: &str,
        id: Option<&str>,
        classes: &str,
        inline_style: &str,
    ) -> BrowserCssProps {
        self.resolve_with_state(tag, id, classes, inline_style, 0, 1, false)
    }

    /// Resolves effective document `(bg_color, fg_color)` across `html` and `body`.
    pub fn body_colors(
        &self,
    ) -> (
        Option<crate::gfx::color::Color>,
        Option<crate::gfx::color::Color>,
    ) {
        let html_props = self.resolve("html", None, "", "");
        let body_props = self.resolve("body", None, "", "");
        (
            body_props.bg_color.or(html_props.bg_color),
            body_props.fg_color.or(html_props.fg_color),
        )
    }

    /// Returns the number of parsed stylesheet rule blocks currently stored.
    pub fn rule_count(&self) -> usize {
        self.rules.len()
    }
}

/// Decodes named, decimal (`&#NNN;`), and hexadecimal (`&#xHHH;`) HTML character entities.
pub fn decode_html_entities_full(s: &str) -> String {
    if !s.contains('&') {
        return String::from(s);
    }
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0usize;

    while i < len {
        if bytes[i] == b'&' {
            let search_end = (i + 16).min(len);
            let mut semi_pos = None;
            let mut j = i + 1;
            while j < search_end {
                let b = bytes[j];
                if b == b';' {
                    semi_pos = Some(j);
                    break;
                }
                if b == b'&' || b.is_ascii_whitespace() {
                    break;
                }
                j += 1;
            }
            if let Some(semi) = semi_pos {
                let entity = &s[i + 1..semi];
                let decoded = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    "copy" => Some('\u{00A9}'),
                    "reg" => Some('\u{00AE}'),
                    "trade" => Some('\u{2122}'),
                    "middot" => Some('\u{00B7}'),
                    "bull" => Some('\u{2022}'),
                    "mdash" => Some('\u{2014}'),
                    "ndash" => Some('\u{2013}'),
                    "hellip" => Some('\u{2026}'),
                    "laquo" => Some('\u{00AB}'),
                    "raquo" => Some('\u{00BB}'),
                    "lsaquo" => Some('\u{2039}'),
                    "rsaquo" => Some('\u{203A}'),
                    "times" => Some('\u{00D7}'),
                    "divide" => Some('\u{00F7}'),
                    "yen" => Some('\u{00A5}'),
                    "euro" => Some('\u{20AC}'),
                    "pound" => Some('\u{00A3}'),
                    "ldquo" => Some('\u{201C}'),
                    "rdquo" => Some('\u{201D}'),
                    "lsquo" => Some('\u{2018}'),
                    "rsquo" => Some('\u{2019}'),
                    "deg" => Some('\u{00B0}'),
                    "plusmn" => Some('\u{00B1}'),
                    "larr" => Some('\u{2190}'),
                    "uarr" => Some('\u{2191}'),
                    "rarr" => Some('\u{2192}'),
                    "darr" => Some('\u{2193}'),
                    _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                        u32::from_str_radix(&entity[2..], 16)
                            .ok()
                            .filter(|&cp| cp != 0)
                            .and_then(char::from_u32)
                    }
                    _ if entity.starts_with('#') => entity[1..]
                        .parse::<u32>()
                        .ok()
                        .filter(|&cp| cp != 0)
                        .and_then(char::from_u32),
                    _ => None,
                };
                if let Some(ch) = decoded {
                    out.push(ch);
                    i = semi + 1;
                    continue;
                }
            }
        }
        let ch = s[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Decompresses GZIP (`1F 8B`) or zlib (`78 9C|01|DA`) HTTP response bodies up to 2 MiB,
/// falling back to the raw input bytes on decompression failure or uncompressed payloads.
pub fn maybe_decompress_http_body(bytes: &[u8]) -> Vec<u8> {
    const MAX_HTTP_BODY_INFLATE: usize = 2 * 1024 * 1024;
    if bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B {
        if let Ok(plain) = crate::gfx::png::inflate_gzip(bytes, MAX_HTTP_BODY_INFLATE) {
            return plain;
        }
    } else if bytes.len() >= 2
        && bytes[0] == 0x78
        && matches!(bytes[1], 0x9C | 0x01 | 0xDA)
    {
        if let Ok(plain) = crate::gfx::png::inflate_zlib(bytes, MAX_HTTP_BODY_INFLATE) {
            return plain;
        }
    }
    bytes.to_vec()
}

/// Self-test covering `BrowserCssEngine`, `decode_html_entities_full`, and `maybe_decompress_http_body`.
#[allow(dead_code)]
pub fn browser_css_v77_selftest() -> bool {
    use crate::gfx::color::Color;

    let mut engine = BrowserCssEngine::new();
    engine.add_css(
        r#"
        /* Header & body colors */
        html { background: #f8fafc; color: #0f172a; }
        body { color: #1e293b; }
        @media (prefers-color-scheme: dark) {
            body { background: #000000; color: #ffffff; }
        }
        @keyframes pulse { 0% { opacity: 0; } 100% { opacity: 1; } }
        @font-face { font-family: "Test"; src: url("test.woff2"); }
        div { color: red; padding: 4px; }
        .card { display: flex; flex-direction: column; background-color: #123456; border: 1px solid #cbd5e1; border-radius: 8px; gap: 6px; font-weight: 700; text-align: center; max-width: 640px; }
        div.card { color: rgb(10, 20, 30); }
        #hero { color: #ffffff; width: 320px; height: 120px; font-size: 1.5rem; }
        .grid-wrap { display: grid; grid-template-columns: repeat(3, minmax(0, 1fr)); }
        .hidden-vis { visibility: hidden; }
        .zero-op { opacity: 0; }
        .trans-bg { background: rgba(0, 0, 0, 0); }
        nav a.link { color: dodgerblue; display: inline-block; }
        "#,
    );

    if engine.rule_count() < 10 {
        return false;
    }
    let (bg, fg) = engine.body_colors();
    if bg != Some(Color::rgb(0xF8, 0xFA, 0xFC)) || fg != Some(Color::rgb(0x1E, 0x29, 0x3B)) {
        return false;
    }

    let hero = engine.resolve("div", Some("hero"), "card", "padding: 12px;");
    if !hero.display_flex
        || !hero.flex_column
        || hero.display_none
        || hero.bg_color != Some(Color::rgb(0x12, 0x34, 0x56))
        || hero.fg_color != Some(Color::rgb(255, 255, 255))
        || hero.border_color != Some(Color::rgb(0xCB, 0xD5, 0xE1))
        || hero.border_radius != 8
        || hero.gap_px != 6
        || !hero.font_bold
        || !hero.text_align_center
        || hero.width_px != Some(320)
        || hero.max_width_px != Some(640)
        || hero.height_px != Some(120)
        || hero.font_size_px != Some(24)
        || hero.padding_px != 12
    {
        return false;
    }

    let grid = engine.resolve("section", None, "grid-wrap", "");
    if !grid.display_grid || grid.grid_cols != 3 {
        return false;
    }
    if !engine.resolve("div", None, "hidden-vis", "").display_none
        || !engine.resolve("div", None, "zero-op", "").display_none
        || engine.resolve("div", None, "trans-bg", "").bg_color.is_some()
    {
        return false;
    }
    let link = engine.resolve("a", None, "link", "");
    if !link.display_inline || link.fg_color != Some(Color::rgb(30, 144, 255)) {
        return false;
    }

    let decoded = decode_html_entities_full(
        "&amp;&lt;&gt;&quot;&apos;&#39;&nbsp;&copy;&reg;&trade;&middot;&bull;&mdash;&ndash;&hellip;&laquo;&raquo;&lsaquo;&rsaquo;&times;&divide;&yen;&euro;&pound;&#65;&#x42;",
    );
    if decoded != "&<>\"'' \u{00A9}\u{00AE}\u{2122}\u{00B7}\u{2022}\u{2014}\u{2013}\u{2026}\u{00AB}\u{00BB}\u{2039}\u{203A}\u{00D7}\u{00F7}\u{00A5}\u{20AC}\u{00A3}AB" {
        return false;
    }

    // Plain payload passes through untouched; invalid gzip falls back safely
    let raw = b"<html>ok</html>";
    if maybe_decompress_http_body(raw) != raw {
        return false;
    }
    let bad_gz = [0x1F, 0x8B, 0x08, 0x00, 0xFF];
    if maybe_decompress_http_body(&bad_gz) != bad_gz {
        return false;
    }
    true
}

// ============================================================================
// 10. SPA Dynamic DOM Runtime (`MutationObserver`, `IntersectionObserver`)
//     & Modern Web APIs (`IndexedDbStore`, `SessionStorageStore`, RFC 6455 `WebSocket`)
// ============================================================================

const MAX_MUTATION_OBSERVERS: usize = 128;
const MAX_MUTATION_QUEUE_LEN: usize = 512;

/// Category of DOM mutation captured by [`MutationObserverHub`].
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DomMutationKind {
    ChildList,
    Attributes,
    CharacterData,
}

/// W3C-style mutation record queued for a registered `MutationObserver`.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomMutationRecord {
    pub kind: DomMutationKind,
    pub target_node: usize,
    pub attr_name: Option<alloc::string::String>,
    pub old_value: Option<alloc::string::String>,
    pub new_value: Option<alloc::string::String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MutationSubscription {
    observer_id: usize,
    root_node: usize,
    child_list: bool,
    attributes: bool,
    character_data: bool,
}

#[derive(Clone, Debug)]
struct ObserverQueue {
    observer_id: usize,
    records: Vec<DomMutationRecord>,
}

/// Bounded `#![no_std]` `MutationObserver` dispatcher tracking DOM `childList`,
/// `attributes`, and `characterData` mutations across observed root nodes.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct MutationObserverHub {
    subscriptions: Vec<MutationSubscription>,
    queues: Vec<ObserverQueue>,
}

impl MutationObserverHub {
    /// Creates an empty `MutationObserverHub`.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self {
            subscriptions: Vec::new(),
            queues: Vec::new(),
        }
    }

    /// Registers or updates an observer watching `root_node` (`0` watches the document root).
    #[allow(dead_code)]
    pub fn observe(
        &mut self,
        observer_id: usize,
        root_node: usize,
        child_list: bool,
        attributes: bool,
        character_data: bool,
    ) {
        if !child_list && !attributes && !character_data {
            return;
        }
        if let Some(existing) = self
            .subscriptions
            .iter_mut()
            .find(|s| s.observer_id == observer_id && s.root_node == root_node)
        {
            existing.child_list = child_list;
            existing.attributes = attributes;
            existing.character_data = character_data;
        } else if self.subscriptions.len() < MAX_MUTATION_OBSERVERS {
            self.subscriptions.push(MutationSubscription {
                observer_id,
                root_node,
                child_list,
                attributes,
                character_data,
            });
        }
        if !self.queues.iter().any(|q| q.observer_id == observer_id)
            && self.queues.len() < MAX_MUTATION_OBSERVERS
        {
            self.queues.push(ObserverQueue {
                observer_id,
                records: Vec::new(),
            });
        }
    }

    /// Disconnects `observer_id` and clears its pending mutation records.
    #[allow(dead_code)]
    pub fn disconnect(&mut self, observer_id: usize) {
        self.subscriptions.retain(|s| s.observer_id != observer_id);
        self.queues.retain(|q| q.observer_id != observer_id);
    }

    /// Records a DOM mutation and enqueues a [`DomMutationRecord`] for every matching observer.
    ///
    /// Returns the number of observer queues that received the record.
    #[allow(dead_code)]
    pub fn record_mutation(
        &mut self,
        kind: DomMutationKind,
        target_node: usize,
        attr_name: Option<&str>,
        old_value: Option<&str>,
        new_value: Option<&str>,
    ) -> usize {
        let mut matched_ids: Vec<usize> = Vec::new();
        for sub in &self.subscriptions {
            let kind_ok = match kind {
                DomMutationKind::ChildList => sub.child_list,
                DomMutationKind::Attributes => sub.attributes,
                DomMutationKind::CharacterData => sub.character_data,
            };
            if !kind_ok {
                continue;
            }
            if (sub.root_node == 0 || sub.root_node == target_node)
                && !matched_ids.contains(&sub.observer_id)
            {
                matched_ids.push(sub.observer_id);
            }
        }

        if matched_ids.is_empty() {
            return 0;
        }

        let rec = DomMutationRecord {
            kind,
            target_node,
            attr_name: attr_name.map(String::from),
            old_value: old_value.map(String::from),
            new_value: new_value.map(String::from),
        };

        let mut delivered = 0usize;
        for oid in matched_ids {
            if let Some(q) = self.queues.iter_mut().find(|q| q.observer_id == oid) {
                if q.records.len() < MAX_MUTATION_QUEUE_LEN {
                    q.records.push(rec.clone());
                    delivered += 1;
                }
            } else if self.queues.len() < MAX_MUTATION_OBSERVERS {
                self.queues.push(ObserverQueue {
                    observer_id: oid,
                    records: vec![rec.clone()],
                });
                delivered += 1;
            }
        }
        delivered
    }

    /// Drains and returns all queued [`DomMutationRecord`] entries for `observer_id`.
    #[allow(dead_code)]
    pub fn take_records(&mut self, observer_id: usize) -> Vec<DomMutationRecord> {
        if let Some(q) = self.queues.iter_mut().find(|q| q.observer_id == observer_id) {
            core::mem::take(&mut q.records)
        } else {
            Vec::new()
        }
    }

    /// Returns the number of unread mutation records queued for `observer_id`.
    #[allow(dead_code)]
    pub fn pending_count(&self, observer_id: usize) -> usize {
        self.queues
            .iter()
            .find(|q| q.observer_id == observer_id)
            .map(|q| q.records.len())
            .unwrap_or(0)
    }
}

/// Pure-integer `IntersectionObserver` snapshot for a laid-out DOM node.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IntersectionEntry {
    pub node_id: usize,
    pub is_intersecting: bool,
    pub ratio_pct: u8,
    pub intersection_rect: LayoutRect,
}

/// Computes pure-integer viewport intersections and clipped area ratios (`0..=100%`)
/// for lazy-loading images and infinite-scroll SPA feeds.
#[allow(dead_code)]
pub fn compute_viewport_intersections(
    boxes: &[(usize, LayoutRect)],
    viewport_scroll_y: i32,
    viewport_w: usize,
    viewport_h: usize,
    threshold_pct: u8,
) -> Vec<IntersectionEntry> {
    let vp_x0: i64 = 0;
    let vp_y0: i64 = i64::from(viewport_scroll_y);
    let vp_x1: i64 = (viewport_w.min(i32::MAX as usize)) as i64;
    let vp_y1: i64 = vp_y0 + (viewport_h.min(i32::MAX as usize)) as i64;
    let clamped_thresh = threshold_pct.min(100);

    let mut entries = Vec::with_capacity(boxes.len());
    for &(node_id, rect) in boxes {
        if rect.w <= 0 || rect.h <= 0 || viewport_w == 0 || viewport_h == 0 {
            entries.push(IntersectionEntry {
                node_id,
                is_intersecting: false,
                ratio_pct: 0,
                intersection_rect: LayoutRect {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0,
                },
            });
            continue;
        }

        let bx0 = i64::from(rect.x);
        let by0 = i64::from(rect.y);
        let bx1 = bx0 + i64::from(rect.w);
        let by1 = by0 + i64::from(rect.h);

        let ix0 = bx0.max(vp_x0);
        let iy0 = by0.max(vp_y0);
        let ix1 = bx1.min(vp_x1);
        let iy1 = by1.min(vp_y1);

        if ix1 > ix0 && iy1 > iy0 {
            let iw = ix1 - ix0;
            let ih = iy1 - iy0;
            let inter_area = (iw as u128) * (ih as u128);
            let box_area = (rect.w as u128) * (rect.h as u128);
            let ratio_pct = ((inter_area * 100 + box_area / 2) / box_area).min(100) as u8;
            let is_intersecting = if clamped_thresh == 0 {
                true
            } else {
                ratio_pct >= clamped_thresh
            };
            entries.push(IntersectionEntry {
                node_id,
                is_intersecting,
                ratio_pct,
                intersection_rect: LayoutRect {
                    x: ix0 as i32,
                    y: (iy0 - vp_y0) as i32,
                    w: iw as i32,
                    h: ih as i32,
                },
            });
        } else {
            entries.push(IntersectionEntry {
                node_id,
                is_intersecting: false,
                ratio_pct: 0,
                intersection_rect: LayoutRect {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0,
                },
            });
        }
    }

    entries
}

/// Per-tab `sessionStorage` engine sharing the per-origin key-value contract of [`WebStorageStore`].
#[allow(dead_code)]
pub type SessionStorageStore = WebStorageStore;

const INDEXED_DB_HEADER: &str = "# WMOS-INDEXEDDB-V1";
const MAX_IDB_OBJECT_STORES: usize = 64;
const MAX_IDB_RECORDS_PER_STORE: usize = 512;
const MAX_IDB_VALUE_BYTES: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
struct IdbObjectStore {
    origin: String,
    store_name: String,
    records: Vec<(String, String)>,
}

/// Per-origin `#![no_std]` `IndexedDB` object-store engine with sorted key-range prefix queries
/// and lossless text serialization.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IndexedDbStore {
    stores: Vec<IdbObjectStore>,
}

impl IndexedDbStore {
    /// Creates an empty `IndexedDbStore`.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self { stores: Vec::new() }
    }

    /// Creates an object store `(origin, store_name)` if it does not already exist.
    #[allow(dead_code)]
    pub fn create_object_store(&mut self, origin: &str, store_name: &str) -> bool {
        let norm_origin = normalize_origin(origin);
        let clean_store = store_name.trim();
        if norm_origin.is_empty() || clean_store.is_empty() {
            return false;
        }
        if self
            .stores
            .iter()
            .any(|s| s.origin == norm_origin && s.store_name == clean_store)
        {
            return true;
        }
        if self.stores.len() >= MAX_IDB_OBJECT_STORES {
            return false;
        }
        self.stores.push(IdbObjectStore {
            origin: norm_origin,
            store_name: String::from(clean_store),
            records: Vec::new(),
        });
        true
    }

    /// Inserts or updates `key -> json_val` in `(origin, store_name)` in sorted key order.
    #[allow(dead_code)]
    pub fn put(&mut self, origin: &str, store_name: &str, key: &str, json_val: &str) -> bool {
        let norm_origin = normalize_origin(origin);
        let clean_store = store_name.trim();
        if norm_origin.is_empty()
            || clean_store.is_empty()
            || key.is_empty()
            || json_val.len() > MAX_IDB_VALUE_BYTES
        {
            return false;
        }
        if !self.create_object_store(&norm_origin, clean_store) {
            return false;
        }
        let Some(store) = self
            .stores
            .iter_mut()
            .find(|s| s.origin == norm_origin && s.store_name == clean_store)
        else {
            return false;
        };
        match store.records.binary_search_by(|(k, _)| k.as_str().cmp(key)) {
            Ok(pos) => {
                store.records[pos].1 = String::from(json_val);
                true
            }
            Err(insert_pos) => {
                if store.records.len() >= MAX_IDB_RECORDS_PER_STORE {
                    return false;
                }
                store
                    .records
                    .insert(insert_pos, (String::from(key), String::from(json_val)));
                true
            }
        }
    }

    /// Reads the JSON payload stored at `(origin, store_name, key)`.
    #[allow(dead_code)]
    pub fn get(&self, origin: &str, store_name: &str, key: &str) -> Option<&str> {
        let norm_origin = normalize_origin(origin);
        let clean_store = store_name.trim();
        if norm_origin.is_empty() || clean_store.is_empty() || key.is_empty() {
            return None;
        }
        let store = self
            .stores
            .iter()
            .find(|s| s.origin == norm_origin && s.store_name == clean_store)?;
        let idx = store
            .records
            .binary_search_by(|(k, _)| k.as_str().cmp(key))
            .ok()?;
        Some(store.records[idx].1.as_str())
    }

    /// Deletes `key` from `(origin, store_name)`. Returns `true` if a record existed.
    #[allow(dead_code)]
    pub fn delete(&mut self, origin: &str, store_name: &str, key: &str) -> bool {
        let norm_origin = normalize_origin(origin);
        let clean_store = store_name.trim();
        let Some(store) = self
            .stores
            .iter_mut()
            .find(|s| s.origin == norm_origin && s.store_name == clean_store)
        else {
            return false;
        };
        match store.records.binary_search_by(|(k, _)| k.as_str().cmp(key)) {
            Ok(idx) => {
                store.records.remove(idx);
                true
            }
            Err(_) => false,
        }
    }

    /// Queries all `(key, json_val)` records in `(origin, store_name)` whose key starts with `key_prefix`.
    #[allow(dead_code)]
    pub fn query_prefix(
        &self,
        origin: &str,
        store_name: &str,
        key_prefix: &str,
    ) -> Vec<(String, String)> {
        let norm_origin = normalize_origin(origin);
        let clean_store = store_name.trim();
        let Some(store) = self
            .stores
            .iter()
            .find(|s| s.origin == norm_origin && s.store_name == clean_store)
        else {
            return Vec::new();
        };
        store
            .records
            .iter()
            .filter(|(k, _)| k.starts_with(key_prefix))
            .cloned()
            .collect()
    }

    /// Returns the number of records stored in `(origin, store_name)`.
    #[allow(dead_code)]
    pub fn count(&self, origin: &str, store_name: &str) -> usize {
        let norm_origin = normalize_origin(origin);
        let clean_store = store_name.trim();
        self.stores
            .iter()
            .find(|s| s.origin == norm_origin && s.store_name == clean_store)
            .map(|s| s.records.len())
            .unwrap_or(0)
    }

    /// Serializes all object stores and JSON records into lossless line-oriented text.
    #[allow(dead_code)]
    pub fn serialize(&self) -> String {
        let mut out = String::from(INDEXED_DB_HEADER);
        out.push('\n');
        for store in &self.stores {
            let esc_origin = escape_storage_field(&store.origin);
            let esc_store = escape_storage_field(&store.store_name);
            out.push_str("S|");
            out.push_str(&esc_origin);
            out.push('|');
            out.push_str(&esc_store);
            out.push('\n');
            for (k, v) in &store.records {
                out.push_str("R|");
                out.push_str(&esc_origin);
                out.push('|');
                out.push_str(&esc_store);
                out.push('|');
                out.push_str(&escape_storage_field(k));
                out.push('|');
                out.push_str(&escape_storage_field(v));
                out.push('\n');
            }
        }
        out
    }

    /// Reconstructs an [`IndexedDbStore`] from [`IndexedDbStore::serialize`] text.
    #[allow(dead_code)]
    pub fn deserialize(text: &str) -> Self {
        let mut db = Self::new();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("S|") {
                let mut parts = rest.splitn(2, '|');
                if let (Some(raw_o), Some(raw_s)) = (parts.next(), parts.next()) {
                    let _ = db.create_object_store(
                        &unescape_storage_field(raw_o),
                        &unescape_storage_field(raw_s),
                    );
                }
            } else if let Some(rest) = trimmed.strip_prefix("R|") {
                let mut parts = rest.splitn(4, '|');
                if let (Some(raw_o), Some(raw_s), Some(raw_k), Some(raw_v)) =
                    (parts.next(), parts.next(), parts.next(), parts.next())
                {
                    let _ = db.put(
                        &unescape_storage_field(raw_o),
                        &unescape_storage_field(raw_s),
                        &unescape_storage_field(raw_k),
                        &unescape_storage_field(raw_v),
                    );
                }
            }
        }
        db
    }
}

/// RFC 6455 WebSocket frame opcode.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsOpcode {
    Continuation,
    Text,
    Binary,
    Close,
    Ping,
    Pong,
}

impl WsOpcode {
    fn to_wire_u8(self) -> u8 {
        match self {
            Self::Continuation => 0x0,
            Self::Text => 0x1,
            Self::Binary => 0x2,
            Self::Close => 0x8,
            Self::Ping => 0x9,
            Self::Pong => 0xA,
        }
    }

    fn from_wire_u8(raw: u8) -> Option<Self> {
        match raw {
            0x0 => Some(Self::Continuation),
            0x1 => Some(Self::Text),
            0x2 => Some(Self::Binary),
            0x8 => Some(Self::Close),
            0x9 => Some(Self::Ping),
            0xA => Some(Self::Pong),
            _ => None,
        }
    }
}

/// Decoded RFC 6455 WebSocket frame.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WsFrame {
    pub fin: bool,
    pub opcode: WsOpcode,
    pub payload: alloc::vec::Vec<u8>,
}

const WS_RFC6455_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const WS_BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn ws_sha1_digest(data: &[u8]) -> [u8; 20] {
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let rem = (data.len() + 1) % 64;
    let zero_pad = if rem <= 56 { 56 - rem } else { 120 - rem };
    let mut msg = Vec::with_capacity(data.len() + 1 + zero_pad + 8);
    msg.extend_from_slice(data);
    msg.push(0x80);
    msg.resize(data.len() + 1 + zero_pad, 0);
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            let base = i * 4;
            w[i] = u32::from_be_bytes([
                chunk[base],
                chunk[base + 1],
                chunk[base + 2],
                chunk[base + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let mut a = h0;
        let mut b = h1;
        let mut c = h2;
        let mut d = h3;
        let mut e = h4;

        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = if i < 20 {
                ((b & c) | ((!b) & d), 0x5A82_7999u32)
            } else if i < 40 {
                (b ^ c ^ d, 0x6ED9_EBA1u32)
            } else if i < 60 {
                ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32)
            } else {
                (b ^ c ^ d, 0xCA62_C1D6u32)
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn ws_base64_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(((bytes.len() + 2) / 3) * 4);
    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        let b0 = bytes[i];
        let b1 = bytes[i + 1];
        let b2 = bytes[i + 2];
        out.push(WS_BASE64_ALPHABET[(b0 >> 2) as usize] as char);
        out.push(WS_BASE64_ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(WS_BASE64_ALPHABET[(((b1 & 0x0F) << 2) | (b2 >> 6)) as usize] as char);
        out.push(WS_BASE64_ALPHABET[(b2 & 0x3F) as usize] as char);
        i += 3;
    }
    match bytes.len() - i {
        1 => {
            let b0 = bytes[i];
            out.push(WS_BASE64_ALPHABET[(b0 >> 2) as usize] as char);
            out.push(WS_BASE64_ALPHABET[((b0 & 0x03) << 4) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let b0 = bytes[i];
            let b1 = bytes[i + 1];
            out.push(WS_BASE64_ALPHABET[(b0 >> 2) as usize] as char);
            out.push(WS_BASE64_ALPHABET[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
            out.push(WS_BASE64_ALPHABET[((b1 & 0x0F) << 2) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// Computes RFC 6455 `Sec-WebSocket-Accept` (`Base64(SHA-1(client_key + GUID))`).
#[allow(dead_code)]
pub fn ws_compute_accept_key(client_key_b64: &str) -> String {
    let clean = client_key_b64.trim();
    let mut buf = Vec::with_capacity(clean.len() + WS_RFC6455_GUID.len());
    buf.extend_from_slice(clean.as_bytes());
    buf.extend_from_slice(WS_RFC6455_GUID);
    let digest = ws_sha1_digest(&buf);
    ws_base64_encode(&digest)
}

/// Encodes a client-to-server RFC 6455 WebSocket frame (`FIN = 1`, `MASK = 1`)
/// supporting 7-bit (`<126`), 16-bit (`126..=65535`), and 64-bit (`>65535`) payload lengths.
#[allow(dead_code)]
pub fn ws_encode_client_frame(opcode: WsOpcode, payload: &[u8], mask_key: [u8; 4]) -> Vec<u8> {
    let len = payload.len();
    let ext_len_bytes = if len < 126 {
        0
    } else if len <= 65_535 {
        2
    } else {
        8
    };
    let mut frame = Vec::with_capacity(2 + ext_len_bytes + 4 + len);
    frame.push(0x80 | opcode.to_wire_u8());
    if len < 126 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65_535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    frame.extend_from_slice(&mask_key);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask_key[i & 3]);
    }
    frame
}

/// Decodes a masked or unmasked RFC 6455 WebSocket frame from `buf`, returning `(frame, consumed_bytes)`.
#[allow(dead_code)]
pub fn ws_decode_frame(buf: &[u8]) -> Option<(WsFrame, usize)> {
    if buf.len() < 2 {
        return None;
    }
    let b0 = buf[0];
    let b1 = buf[1];
    if (b0 & 0x70) != 0 {
        return None;
    }
    let fin = (b0 & 0x80) != 0;
    let opcode = WsOpcode::from_wire_u8(b0 & 0x0F)?;
    let masked = (b1 & 0x80) != 0;
    let len7 = (b1 & 0x7F) as usize;

    let mut pos = 2usize;
    let payload_len = if len7 < 126 {
        len7
    } else if len7 == 126 {
        if buf.len() < pos + 2 {
            return None;
        }
        let n = u16::from_be_bytes([buf[pos], buf[pos + 1]]) as usize;
        pos += 2;
        n
    } else {
        if buf.len() < pos + 8 {
            return None;
        }
        let raw64 = u64::from_be_bytes([
            buf[pos],
            buf[pos + 1],
            buf[pos + 2],
            buf[pos + 3],
            buf[pos + 4],
            buf[pos + 5],
            buf[pos + 6],
            buf[pos + 7],
        ]);
        if (raw64 >> 63) != 0 {
            return None;
        }
        pos += 8;
        usize::try_from(raw64).ok()?
    };

    let mask = if masked {
        if buf.len() < pos + 4 {
            return None;
        }
        let m = [buf[pos], buf[pos + 1], buf[pos + 2], buf[pos + 3]];
        pos += 4;
        m
    } else {
        [0u8; 4]
    };

    let end = pos.checked_add(payload_len)?;
    if buf.len() < end {
        return None;
    }

    let mut payload = Vec::with_capacity(payload_len);
    if masked {
        for (idx, &b) in buf[pos..end].iter().enumerate() {
            payload.push(b ^ mask[idx & 3]);
        }
    } else {
        payload.extend_from_slice(&buf[pos..end]);
    }

    Some((
        WsFrame {
            fin,
            opcode,
            payload,
        },
        end,
    ))
}

/// Deterministic WMOS v86.0.0 self-test covering Blink/Servo-grade CSS custom properties,
/// sticky/z-index stacking, structural & hover pseudo-classes, `::before`/`::after`,
/// `box-shadow`, `linear-gradient`, `MutationObserverHub`, `compute_viewport_intersections`,
/// `IndexedDbStore`, `SessionStorageStore`, and RFC 6455 `WebSocket` handshake & codec.
#[allow(dead_code)]
pub fn web_spa_css_v78_selftest() -> bool {
    use crate::gfx::color::Color;

    // 1. CSS custom properties (`--*`, nested `var()`, cycle-safe fallback), `position: sticky`,
    //    `top`/`left`/`right`/`bottom`, `z-index`, `flex-wrap`, `overflow`, `box-shadow`,
    //    `linear-gradient`, and `sort_indices_by_z_index`.
    let mut css = BrowserCssEngine::new();
    css.add_css(
        r#"
        :root {
            --brand: #0969da;
            --brand-alias: var(--brand);
            --grad-end: #2563eb;
            --cyc-a: var(--cyc-b);
            --cyc-b: var(--cyc-a);
            --badge-label: "HOT";
        }
        .nav-bar {
            position: sticky;
            top: 0;
            left: -4px;
            right: 8px;
            bottom: 12px;
            z-index: 10;
            display: flex;
            flex-wrap: wrap;
            overflow: hidden;
            color: var(--brand-alias);
            border-color: var(--cyc-a, #cbd5e1);
            box-shadow: 0 4px 12px rgba(0, 0, 0, 0.15);
            background: linear-gradient(90deg, var(--brand), var(--grad-end));
        }
        .row { background-color: #ffffff; color: #1e293b; }
        .row:first-child { font-weight: bold; }
        .row:last-child { border-radius: 6px; }
        .row:nth-child(even) { background-color: #f1f5f9; }
        .row:hover { color: var(--brand); background-color: #e0f2fe; }
        .row::before { content: var(--badge-label); }
        .row::after { content: "END"; }
        "#,
    );

    let nav = css.resolve("header", None, "nav-bar", "");
    let css_vars_pos_z = nav.fg_color == Some(Color::rgb(0x09, 0x69, 0xDA))
        && nav.border_color == Some(Color::rgb(0xCB, 0xD5, 0xE1))
        && nav.position == CssPositionMode::Sticky
        && nav.top_px == Some(0)
        && nav.left_px == Some(-4)
        && nav.right_px == Some(8)
        && nav.bottom_px == Some(12)
        && nav.z_index == 10
        && nav.display_flex
        && nav.flex_wrap
        && nav.overflow_hidden
        && nav.box_shadow == Some((0, 4, 12, Color::rgb(0, 0, 0), 38))
        && nav.linear_gradient
            == Some((
                Color::rgb(0x09, 0x69, 0xDA),
                Color::rgb(0x25, 0x63, 0xEB),
                true,
            ))
        && BrowserCssEngine::sort_indices_by_z_index(&[
            (10, 5),
            (20, 0),
            (30, -2),
            (40, 0),
            (50, 5),
        ]) == vec![30, 20, 40, 10, 50];

    // 2. Pseudo-classes (`:first-child`, `:last-child`, `:nth-child(even)`, `:hover`) + `::before` / `::after`
    let row0 = css.resolve_with_state("div", None, "row", "", 0, 3, false);
    let row1_even = css.resolve_with_state("div", None, "row", "", 1, 3, false);
    let row2_hover = css.resolve_with_state("div", None, "row", "", 2, 3, true);
    let pseudo_nested = row0.font_bold
        && row0.border_radius == 0
        && row0.bg_color == Some(Color::rgb(0xFF, 0xFF, 0xFF))
        && row1_even.bg_color == Some(Color::rgb(0xF1, 0xF5, 0xF9))
        && !row1_even.font_bold
        && row2_hover.border_radius == 6
        && row2_hover.fg_color == Some(Color::rgb(0x09, 0x69, 0xDA))
        && row2_hover.bg_color == Some(Color::rgb(0xE0, 0xF2, 0xFE))
        && row1_even.before_content.as_deref() == Some("HOT")
        && row1_even.after_content.as_deref() == Some("END");

    // 3. `MutationObserverHub` record & drain + `compute_viewport_intersections` (`0%`, `50%`, `100%`)
    let mut hub = MutationObserverHub::new();
    hub.observe(1, 0, true, true, false);
    hub.observe(2, 42, false, false, true);
    let n1 = hub.record_mutation(
        DomMutationKind::Attributes,
        42,
        Some("class"),
        Some("idle"),
        Some("active"),
    );
    let n2 = hub.record_mutation(
        DomMutationKind::CharacterData,
        42,
        None,
        Some("0"),
        Some("1"),
    );
    let n3 = hub.record_mutation(DomMutationKind::ChildList, 99, None, None, None);
    let pending_ok = n1 == 1
        && n2 == 1
        && n3 == 1
        && hub.pending_count(1) == 2
        && hub.pending_count(2) == 1;
    let recs1 = hub.take_records(1);
    let recs2 = hub.take_records(2);
    let drain_ok = recs1.len() == 2
        && recs1[0].kind == DomMutationKind::Attributes
        && recs1[0].attr_name.as_deref() == Some("class")
        && recs1[1].kind == DomMutationKind::ChildList
        && recs2.len() == 1
        && recs2[0].kind == DomMutationKind::CharacterData
        && recs2[0].new_value.as_deref() == Some("1")
        && hub.pending_count(1) == 0
        && hub.pending_count(2) == 0;

    let sample_boxes = [
        (1usize, LayoutRect { x: 10, y: 120, w: 80, h: 60 }), // 100% inside [100..300)
        (2usize, LayoutRect { x: 10, y: 250, w: 80, h: 100 }), // 50% inside [100..300)
        (3usize, LayoutRect { x: 10, y: 340, w: 80, h: 60 }), // 0% outside [100..300)
    ];
    let inter = compute_viewport_intersections(&sample_boxes, 100, 200, 200, 50);
    let inter_ok = inter.len() == 3
        && inter[0].is_intersecting
        && inter[0].ratio_pct == 100
        && inter[0].intersection_rect == LayoutRect { x: 10, y: 20, w: 80, h: 60 }
        && inter[1].is_intersecting
        && inter[1].ratio_pct == 50
        && inter[1].intersection_rect == LayoutRect { x: 10, y: 150, w: 80, h: 50 }
        && !inter[2].is_intersecting
        && inter[2].ratio_pct == 0
        && inter[2].intersection_rect == LayoutRect { x: 0, y: 0, w: 0, h: 0 };
    let mutation_intersection = pending_ok && drain_ok && inter_ok;

    // 4. `IndexedDbStore` CRUD + prefix query + serialize round-trip + `SessionStorageStore`
    //    + RFC 6455 `ws_compute_accept_key` vector + masked frame encode/decode round-trip.
    let mut idb = IndexedDbStore::new();
    let origin = "https://App.WMOS.org/feed";
    let store_created = idb.create_object_store(origin, "articles")
        && idb.put(origin, "articles", "post:002", "{\"title\":\"CSS v78\"}")
        && idb.put(origin, "articles", "post:001", "{\"title\":\"SPA DOM|Pipe\"}")
        && idb.put(origin, "articles", "draft:01", "{\"title\":\"Draft\"}");
    let prefix_hits = idb.query_prefix("https://app.wmos.org", "articles", "post:");
    let serialized_idb = idb.serialize();
    let mut restored_idb = IndexedDbStore::deserialize(&serialized_idb);
    let mut sess = SessionStorageStore::new();
    let _ = sess.set_item(origin, "tab_scroll", "120");
    let idb_ok = store_created
        && idb.count(origin, "articles") == 3
        && idb.get(origin, "articles", "post:001") == Some("{\"title\":\"SPA DOM|Pipe\"}")
        && idb.get("https://evil.example.com", "articles", "post:001").is_none()
        && prefix_hits.len() == 2
        && prefix_hits[0].0 == "post:001"
        && prefix_hits[1].0 == "post:002"
        && restored_idb == idb
        && restored_idb.delete(origin, "articles", "draft:01")
        && restored_idb.count(origin, "articles") == 2
        && sess.get_item(origin, "tab_scroll") == Some("120");

    let accept = ws_compute_accept_key("dGhlIHNhbXBsZSBub25jZQ==");
    let mask = [0x37, 0xFA, 0x21, 0x3D];
    let msg_small = b"Hello WMOS v78 WebSocket!";
    let enc_small = ws_encode_client_frame(WsOpcode::Text, msg_small, mask);
    let dec_small = ws_decode_frame(&enc_small);

    let msg_med = vec![0x5Au8; 320];
    let enc_med = ws_encode_client_frame(WsOpcode::Binary, &msg_med, mask);
    let dec_med = ws_decode_frame(&enc_med);

    let msg_large = vec![0xA5u8; 65_540];
    let enc_large = ws_encode_client_frame(WsOpcode::Binary, &msg_large, mask);
    let dec_large = ws_decode_frame(&enc_large);

    let ws_ok = accept == "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        && matches!(
            dec_small,
            Some((ref f, used))
                if used == enc_small.len()
                    && f.fin
                    && f.opcode == WsOpcode::Text
                    && f.payload.as_slice() == msg_small
        )
        && matches!(
            dec_med,
            Some((ref f, used))
                if used == enc_med.len()
                    && f.fin
                    && f.opcode == WsOpcode::Binary
                    && f.payload == msg_med
        )
        && matches!(
            dec_large,
            Some((ref f, used))
                if used == enc_large.len()
                    && f.fin
                    && f.opcode == WsOpcode::Binary
                    && f.payload == msg_large
        );

    let idb_ws = idb_ok && ws_ok;

    if css_vars_pos_z && pseudo_nested && mutation_intersection && idb_ws {
        crate::serial_println!(
            "[wmos] web_spa_css_v78 selftest ok css_vars_pos_z=ok pseudo_nested=ok mutation_intersection=ok idb_ws=ok"
        );
        true
    } else {
        false
    }
}

// ============================================================================
// 8. Wave 1 (v86.0.0) Non-VT-x Modern Web Engine Core:
//    Q16.16 Fixed-Point CSS calc() + Nested Flex/Grid Box-Tree Solver
// ============================================================================

#[allow(dead_code)]
mod v81_native_engine {
use super::*;

/// Fractional bit shift for Q16.16 fixed-point coordinates, percentages, and shader math.
pub const Q16_SHIFT: i32 = 16;
/// Unit scalar `1.0` represented in Q16.16 fixed-point (`65536`).
pub const Q16_ONE: i32 = 1 << Q16_SHIFT;

/// Converts an integer value to Q16.16 fixed-point.
#[inline]
pub const fn q16_from_int(v: i32) -> i32 {
    v.saturating_mul(Q16_ONE)
}

/// Converts a Q16.16 fixed-point value to the nearest integer.
#[inline]
pub const fn q16_to_int_round(v: i32) -> i32 {
    if v >= 0 {
        ((v as i64 + 32_768) >> 16) as i32
    } else {
        -(((-(v as i64) + 32_768) >> 16) as i32)
    }
}

/// Multiplies two Q16.16 fixed-point numbers (`(a * b) >> 16`).
#[inline]
pub const fn q16_mul(a: i32, b: i32) -> i32 {
    (((a as i64) * (b as i64)) >> 16) as i32
}

/// Divides two Q16.16 fixed-point numbers (`(a << 16) / b`), returning `0` on zero divisor.
#[inline]
pub const fn q16_div(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else {
        (((a as i64) << 16) / (b as i64)) as i32
    }
}

/// Parses an ASCII decimal string (e.g. `"100"`, `"-24"`, `"33.333"`, `"0.5"`) into Q16.16
/// using pure integer arithmetic.
pub fn parse_decimal_q16(src: &str) -> Option<i32> {
    let s = src.trim();
    if s.is_empty() {
        return None;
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
        return None;
    }

    let mut int_part: i64 = 0;
    let mut saw_digit = false;
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        saw_digit = true;
        int_part = int_part
            .saturating_mul(10)
            .saturating_add((bytes[idx] - b'0') as i64);
        idx += 1;
    }

    let mut frac_num: i64 = 0;
    let mut frac_den: i64 = 1;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let mut places = 0u32;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            saw_digit = true;
            if places < 6 {
                frac_num = frac_num * 10 + (bytes[idx] - b'0') as i64;
                frac_den *= 10;
                places += 1;
            }
            idx += 1;
        }
    }

    if !saw_digit || idx != bytes.len() {
        return None;
    }

    let frac_q16 = ((frac_num << 16) + (frac_den / 2)) / frac_den;
    let mag_q16 = (int_part.saturating_mul(Q16_ONE as i64)).saturating_add(frac_q16);
    let signed = if neg { -mag_q16 } else { mag_q16 };
    Some(signed.clamp(i32::MIN as i64, i32::MAX as i64) as i32)
}

struct CssCalcParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    basis_px: i32,
}

impl<'a> CssCalcParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn parse_expr(&mut self) -> Option<(i64, bool)> {
        let (mut acc, mut is_px) = self.parse_term()?;
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                break;
            }
            let op = self.bytes[self.pos];
            if op != b'+' && op != b'-' {
                break;
            }
            self.pos += 1;
            let (rhs, rhs_px) = self.parse_term()?;
            is_px = is_px || rhs_px;
            if op == b'+' {
                acc = acc.saturating_add(rhs);
            } else {
                acc = acc.saturating_sub(rhs);
            }
        }
        Some((acc, is_px))
    }

    fn parse_term(&mut self) -> Option<(i64, bool)> {
        let (mut acc, mut is_px) = self.parse_factor()?;
        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                break;
            }
            let op = self.bytes[self.pos];
            if op != b'*' && op != b'/' {
                break;
            }
            self.pos += 1;
            let (rhs, rhs_px) = self.parse_factor()?;
            if op == b'*' {
                acc = (acc.saturating_mul(rhs)) >> 16;
                is_px = is_px || rhs_px;
            } else {
                if rhs == 0 {
                    return None;
                }
                acc = (acc << 16) / rhs;
            }
        }
        Some((acc, is_px))
    }

    fn parse_factor(&mut self) -> Option<(i64, bool)> {
        self.skip_ws();
        if self.pos >= self.bytes.len() {
            return None;
        }
        let b = self.bytes[self.pos];
        if b == b'(' {
            self.pos += 1;
            let inner = self.parse_expr()?;
            self.skip_ws();
            if self.pos >= self.bytes.len() || self.bytes[self.pos] != b')' {
                return None;
            }
            self.pos += 1;
            return Some(inner);
        }
        if (b == b'+' || b == b'-')
            && self.pos + 1 < self.bytes.len()
            && self.bytes[self.pos + 1] == b'('
        {
            self.pos += 1;
            let (v, px) = self.parse_factor()?;
            return Some((if b == b'-' { -v } else { v }, px));
        }

        // Handle optional calc(...) wrapper nested inside expression
        if self.pos + 5 <= self.bytes.len()
            && self.bytes[self.pos..self.pos + 5].eq_ignore_ascii_case(b"calc(")
        {
            self.pos += 5;
            let inner = self.parse_expr()?;
            self.skip_ws();
            if self.pos >= self.bytes.len() || self.bytes[self.pos] != b')' {
                return None;
            }
            self.pos += 1;
            return Some(inner);
        }

        let start = self.pos;
        if self.bytes[self.pos] == b'+' || self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_digit() || self.bytes[self.pos] == b'.')
        {
            if self.bytes[self.pos].is_ascii_digit() {
                saw_digit = true;
            }
            self.pos += 1;
        }
        if !saw_digit {
            return None;
        }
        let num_str = core::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        let val_q16 = parse_decimal_q16(num_str)? as i64;

        let unit_start = self.pos;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphabetic() || self.bytes[self.pos] == b'%')
        {
            self.pos += 1;
        }
        let unit = core::str::from_utf8(&self.bytes[unit_start..self.pos])
            .ok()?
            .to_ascii_lowercase();
        match unit.as_str() {
            "" => Some((val_q16, false)),
            "px" => Some((val_q16, true)),
            "%" => {
                let resolved_q16 = (val_q16.saturating_mul(self.basis_px as i64)) / 100;
                Some((resolved_q16, true))
            }
            "rem" | "em" => Some((val_q16.saturating_mul(16), true)),
            _ => None,
        }
    }
}

/// Evaluates a CSS length (`24px`, `100%`, `1.5rem`, `calc(100% - 24px)`, `calc(120px + 36px)`)
/// into exact integer pixels using Q16.16 fixed-point arithmetic against `basis_px`.
pub fn eval_css_calc_px(expr: &str, basis_px: i32) -> Option<i32> {
    let trimmed = expr.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    if trimmed == "0" {
        return Some(0);
    }
    let body = if trimmed.len() >= 6
        && trimmed.as_bytes()[..5].eq_ignore_ascii_case(b"calc(")
        && trimmed.ends_with(')')
    {
        &trimmed[5..trimmed.len() - 1]
    } else {
        trimmed
    };
    let mut parser = CssCalcParser {
        bytes: body.as_bytes(),
        pos: 0,
        basis_px,
    };
    let (val_q16, _) = parser.parse_expr()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return None;
    }
    let clamped = val_q16.clamp(i32::MIN as i64, i32::MAX as i64) as i32;
    Some(q16_to_int_round(clamped))
}

/// Exact resolved pixel geometry `(x, y, w, h)` computed by [`CssBoxLayoutSolver`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComputedLayoutRect {
    pub node_id: DomNodeId,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl ComputedLayoutRect {
    /// Returns `true` when point `(px, py)` lies inside `[x, x + w) x [y, y + h)`.
    pub fn contains(&self, px: i32, py: i32) -> bool {
        self.w > 0
            && self.h > 0
            && px >= self.x
            && py >= self.y
            && px < self.x.saturating_add(self.w)
            && py < self.y.saturating_add(self.h)
    }
}

/// CSS `display` mode supported by [`CssBoxLayoutSolver`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssBoxDisplay {
    Block,
    Flex,
    Grid,
    None,
}

/// CSS `flex-direction` axis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssFlexDirection {
    Row,
    Column,
}

/// CSS `justify-content` main-axis distribution mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssJustifyContent {
    FlexStart,
    Center,
    FlexEnd,
    SpaceBetween,
    SpaceAround,
}

/// CSS `align-items` cross-axis alignment mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssAlignItems {
    Stretch,
    Center,
    FlexStart,
    FlexEnd,
}

/// CSS Grid column track sizing unit (`<px>`, `<fr>`, `minmax(min_px, <fr>)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CssGridTrack {
    Px(i32),
    Fr(i32),
    MinMax { min_px: i32, fr_q16: i32 },
}

/// CSS Grid `grid-template-columns` specification including `repeat(N, 1fr)` and `auto-fit` `minmax`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CssGridTrackSpec {
    Explicit(Vec<CssGridTrack>),
    AutoFitMinMax { min_px: i32, fr_q16: i32 },
}

/// Four-edge box-model spacing (`top`, `right`, `bottom`, `left`) in pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CssEdges {
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub left: i32,
}

impl CssEdges {
    pub const fn uniform(v: i32) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }

    pub const fn horiz(self) -> i32 {
        self.left.saturating_add(self.right)
    }

    pub const fn vert(self) -> i32 {
        self.top.saturating_add(self.bottom)
    }
}

/// Resolved CSS Flexbox/Grid box-model style for a [`DomDocument`] node.
#[derive(Clone, Debug)]
pub struct CssBoxStyle {
    pub display: CssBoxDisplay,
    pub flex_direction: CssFlexDirection,
    pub flex_grow_q16: i32,
    pub flex_shrink_q16: i32,
    pub flex_wrap: bool,
    pub justify_content: CssJustifyContent,
    pub align_items: CssAlignItems,
    pub row_gap: i32,
    pub col_gap: i32,
    pub padding: CssEdges,
    pub margin: CssEdges,
    pub width_expr: Option<String>,
    pub height_expr: Option<String>,
    pub flex_basis_expr: Option<String>,
    pub min_width_expr: Option<String>,
    pub max_width_expr: Option<String>,
    pub min_height_expr: Option<String>,
    pub max_height_expr: Option<String>,
    pub grid_tracks: Option<CssGridTrackSpec>,
    pub font_size: i32,
}

impl Default for CssBoxStyle {
    fn default() -> Self {
        Self {
            display: CssBoxDisplay::Block,
            flex_direction: CssFlexDirection::Row,
            flex_grow_q16: 0,
            flex_shrink_q16: Q16_ONE,
            flex_wrap: false,
            justify_content: CssJustifyContent::FlexStart,
            align_items: CssAlignItems::Stretch,
            row_gap: 0,
            col_gap: 0,
            padding: CssEdges::default(),
            margin: CssEdges::default(),
            width_expr: None,
            height_expr: None,
            flex_basis_expr: None,
            min_width_expr: None,
            max_width_expr: None,
            min_height_expr: None,
            max_height_expr: None,
            grid_tracks: None,
            font_size: 16,
        }
    }
}

fn parse_edges_shorthand(val: &str, basis_px: i32) -> Option<CssEdges> {
    let mut vals = Vec::new();
    for tok in val.split_ascii_whitespace() {
        vals.push(eval_css_calc_px(tok, basis_px)?.max(0));
    }
    match vals.len() {
        1 => Some(CssEdges::uniform(vals[0])),
        2 => Some(CssEdges {
            top: vals[0],
            right: vals[1],
            bottom: vals[0],
            left: vals[1],
        }),
        3 => Some(CssEdges {
            top: vals[0],
            right: vals[1],
            bottom: vals[2],
            left: vals[1],
        }),
        4 => Some(CssEdges {
            top: vals[0],
            right: vals[1],
            bottom: vals[2],
            left: vals[3],
        }),
        _ => None,
    }
}

fn parse_single_grid_track(token: &str) -> Option<CssGridTrack> {
    let t = to_ascii_lower(token.trim());
    if t.is_empty() {
        return None;
    }
    if let Some(inner) = t
        .strip_prefix("minmax(")
        .and_then(|s| s.strip_suffix(')'))
    {
        let mut parts = inner.split(',');
        let min_s = parts.next()?.trim();
        let max_s = parts.next()?.trim();
        let min_px = eval_css_calc_px(min_s, 0).unwrap_or(0).max(0);
        let fr_q16 = if let Some(fr_num) = max_s.strip_suffix("fr") {
            parse_decimal_q16(fr_num).unwrap_or(Q16_ONE).max(1)
        } else {
            Q16_ONE
        };
        return Some(CssGridTrack::MinMax { min_px, fr_q16 });
    }
    if let Some(fr_num) = t.strip_suffix("fr") {
        let q16 = parse_decimal_q16(fr_num).unwrap_or(Q16_ONE).max(1);
        return Some(CssGridTrack::Fr(q16));
    }
    let px = eval_css_calc_px(&t, 0)?.max(0);
    Some(CssGridTrack::Px(px))
}

fn split_top_level_css_tokens(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for ch in src.chars() {
        match ch {
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            c if c.is_ascii_whitespace() && depth == 0 => {
                if !cur.trim().is_empty() {
                    out.push(String::from(cur.trim()));
                    cur.clear();
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        out.push(String::from(cur.trim()));
    }
    out
}

fn parse_grid_track_spec(raw: &str) -> Option<CssGridTrackSpec> {
    let lower = to_ascii_lower(raw.trim());
    if lower.is_empty() {
        return None;
    }
    if let Some(inner) = lower
        .strip_prefix("repeat(")
        .and_then(|s| s.strip_suffix(')'))
    {
        if let Some(comma) = inner.find(',') {
            let count_part = inner[..comma].trim();
            let track_part = inner[comma + 1..].trim();
            if count_part == "auto-fit" || count_part == "auto-fill" {
                if let Some(CssGridTrack::MinMax { min_px, fr_q16 }) =
                    parse_single_grid_track(track_part)
                {
                    return Some(CssGridTrackSpec::AutoFitMinMax {
                        min_px: min_px.max(1),
                        fr_q16,
                    });
                }
                if let Some(CssGridTrack::Px(px)) = parse_single_grid_track(track_part) {
                    return Some(CssGridTrackSpec::AutoFitMinMax {
                        min_px: px.max(1),
                        fr_q16: 0,
                    });
                }
            } else if let Ok(n) = count_part.parse::<usize>() {
                let count = n.clamp(1, 24);
                let mut tracks = Vec::new();
                for sub in split_top_level_css_tokens(track_part) {
                    if let Some(tr) = parse_single_grid_track(&sub) {
                        tracks.push(tr);
                    }
                }
                if !tracks.is_empty() {
                    let mut expanded = Vec::with_capacity(count * tracks.len());
                    for _ in 0..count {
                        expanded.extend_from_slice(&tracks);
                    }
                    return Some(CssGridTrackSpec::Explicit(expanded));
                }
            }
        }
    }

    let mut tracks = Vec::new();
    for tok in split_top_level_css_tokens(&lower) {
        if let Some(tr) = parse_single_grid_track(&tok) {
            tracks.push(tr);
        }
    }
    if tracks.is_empty() {
        None
    } else {
        Some(CssGridTrackSpec::Explicit(tracks))
    }
}

fn apply_box_decl(style: &mut CssBoxStyle, prop: &str, raw_val: &str) {
    let val = raw_val.trim();
    if val.is_empty() {
        return;
    }
    let low = to_ascii_lower(val);
    match prop {
        "display" => {
            style.display = match low.as_str() {
                "flex" | "inline-flex" => CssBoxDisplay::Flex,
                "grid" | "inline-grid" => CssBoxDisplay::Grid,
                "none" => CssBoxDisplay::None,
                _ => CssBoxDisplay::Block,
            };
        }
        "flex-direction" => {
            if low.starts_with("column") || low == "col" {
                style.flex_direction = CssFlexDirection::Column;
            } else if low.starts_with("row") {
                style.flex_direction = CssFlexDirection::Row;
            }
        }
        "flex-wrap" => {
            style.flex_wrap = low == "wrap" || low == "wrap-reverse";
        }
        "flex-grow" => {
            if let Some(q16) = parse_decimal_q16(&low) {
                style.flex_grow_q16 = q16.max(0);
            }
        }
        "flex-shrink" => {
            if let Some(q16) = parse_decimal_q16(&low) {
                style.flex_shrink_q16 = q16.max(0);
            }
        }
        "flex-basis" => {
            style.flex_basis_expr = if low == "auto" {
                None
            } else {
                Some(String::from(val))
            };
        }
        "flex" => {
            if low == "none" {
                style.flex_grow_q16 = 0;
                style.flex_shrink_q16 = 0;
            } else if low == "auto" {
                style.flex_grow_q16 = Q16_ONE;
                style.flex_shrink_q16 = Q16_ONE;
                style.flex_basis_expr = None;
            } else {
                let parts: Vec<&str> = val.split_ascii_whitespace().collect();
                if let Some(g) = parts.first().and_then(|s| parse_decimal_q16(s)) {
                    style.flex_grow_q16 = g.max(0);
                    if parts.len() == 1 {
                        style.flex_shrink_q16 = Q16_ONE;
                        style.flex_basis_expr = Some(String::from("0px"));
                    }
                }
                if parts.len() >= 2 {
                    if let Some(sh) = parse_decimal_q16(parts[1]) {
                        style.flex_shrink_q16 = sh.max(0);
                    } else {
                        style.flex_basis_expr = Some(String::from(parts[1]));
                    }
                }
                if parts.len() >= 3 {
                    style.flex_basis_expr = if parts[2].eq_ignore_ascii_case("auto") {
                        None
                    } else {
                        Some(String::from(parts[2]))
                    };
                }
            }
        }
        "justify-content" => {
            style.justify_content = match low.as_str() {
                "center" => CssJustifyContent::Center,
                "flex-end" | "end" | "right" => CssJustifyContent::FlexEnd,
                "space-between" => CssJustifyContent::SpaceBetween,
                "space-around" | "space-evenly" => CssJustifyContent::SpaceAround,
                _ => CssJustifyContent::FlexStart,
            };
        }
        "align-items" => {
            style.align_items = match low.as_str() {
                "center" => CssAlignItems::Center,
                "flex-start" | "start" | "top" => CssAlignItems::FlexStart,
                "flex-end" | "end" | "bottom" => CssAlignItems::FlexEnd,
                _ => CssAlignItems::Stretch,
            };
        }
        "gap" | "grid-gap" => {
            let mut toks = val.split_ascii_whitespace();
            if let Some(first) = toks.next().and_then(|t| eval_css_calc_px(t, 0)) {
                let r = first.max(0);
                let c = toks
                    .next()
                    .and_then(|t| eval_css_calc_px(t, 0))
                    .map(|v| v.max(0))
                    .unwrap_or(r);
                style.row_gap = r;
                style.col_gap = c;
            }
        }
        "row-gap" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.row_gap = px.max(0);
            }
        }
        "column-gap" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.col_gap = px.max(0);
            }
        }
        "padding" => {
            if let Some(edges) = parse_edges_shorthand(val, 0) {
                style.padding = edges;
            }
        }
        "padding-top" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.padding.top = px.max(0);
            }
        }
        "padding-right" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.padding.right = px.max(0);
            }
        }
        "padding-bottom" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.padding.bottom = px.max(0);
            }
        }
        "padding-left" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.padding.left = px.max(0);
            }
        }
        "margin" => {
            if let Some(edges) = parse_edges_shorthand(val, 0) {
                style.margin = edges;
            }
        }
        "margin-top" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.margin.top = px.max(0);
            }
        }
        "margin-right" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.margin.right = px.max(0);
            }
        }
        "margin-bottom" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.margin.bottom = px.max(0);
            }
        }
        "margin-left" => {
            if let Some(px) = eval_css_calc_px(val, 0) {
                style.margin.left = px.max(0);
            }
        }
        "width" => {
            style.width_expr = if low == "auto" {
                None
            } else {
                Some(String::from(val))
            };
        }
        "height" => {
            style.height_expr = if low == "auto" {
                None
            } else {
                Some(String::from(val))
            };
        }
        "min-width" => {
            style.min_width_expr = if low == "auto" || low == "none" {
                None
            } else {
                Some(String::from(val))
            };
        }
        "max-width" => {
            style.max_width_expr = if low == "none" || low == "auto" {
                None
            } else {
                Some(String::from(val))
            };
        }
        "min-height" => {
            style.min_height_expr = if low == "auto" || low == "none" {
                None
            } else {
                Some(String::from(val))
            };
        }
        "max-height" => {
            style.max_height_expr = if low == "none" || low == "auto" {
                None
            } else {
                Some(String::from(val))
            };
        }
        "grid-template-columns" => {
            style.grid_tracks = parse_grid_track_spec(val);
        }
        "font-size" => {
            if let Some(px) = eval_css_calc_px(val, 16) {
                style.font_size = px.clamp(6, 96);
            }
        }
        _ => {}
    }
}

/// Pure-integer Q16.16 nested CSS Flexbox + CSS Grid + Block box-tree geometry solver.
pub struct CssBoxLayoutSolver;

impl CssBoxLayoutSolver {
    /// Parses `html` into a [`DomDocument`] and computes nested Flex/Grid/Block layout rectangles.
    pub fn solve_html(
        html: &str,
        viewport_w: i32,
        viewport_h: i32,
    ) -> (DomDocument, Vec<ComputedLayoutRect>) {
        let doc = DomDocument::parse_html(html);
        let rects = Self::solve_document(&doc, "", viewport_w, viewport_h);
        (doc, rects)
    }

    /// Looks up the computed [`ComputedLayoutRect`] of the first element with `id == elem_id`.
    pub fn rect_for_id(
        rects: &[ComputedLayoutRect],
        doc: &DomDocument,
        elem_id: &str,
    ) -> Option<ComputedLayoutRect> {
        let nid = doc.query_selector_id(elem_id)?;
        rects.iter().copied().find(|r| r.node_id == nid)
    }

    /// Computes exact `(x, y, w, h)` pixel boxes for every visible element in `doc`.
    pub fn solve_document(
        doc: &DomDocument,
        extra_css: &str,
        viewport_w: i32,
        viewport_h: i32,
    ) -> Vec<ComputedLayoutRect> {
        let styles = Self::compute_box_styles(doc, extra_css);
        let vp_w = viewport_w.max(0);
        let vp_h = viewport_h.max(0);
        let mut out = Vec::new();
        if doc.root >= doc.nodes.len() {
            return out;
        }

        // Unwrap structural <html> / <body> wrappers if present, or lay out top-level visible children
        let mut roots = Vec::new();
        Self::collect_layout_roots(doc, &styles, doc.root, &mut roots);

        let mut cur_y = 0i32;
        for nid in roots {
            let st = &styles[nid];
            cur_y = cur_y.saturating_add(st.margin.top);
            let avail_w = (vp_w - st.margin.horiz()).max(0);
            let w = Self::resolve_clamped_dim(
                st.width_expr.as_deref(),
                avail_w,
                avail_w,
                st.min_width_expr.as_deref(),
                st.max_width_expr.as_deref(),
            );
            let h_hint = st
                .height_expr
                .as_deref()
                .and_then(|e| eval_css_calc_px(e, vp_h))
                .map(|h| Self::clamp_dim(h, vp_h, st.min_height_expr.as_deref(), st.max_height_expr.as_deref()));
            let rect = Self::solve_node(
                doc,
                &styles,
                nid,
                st.margin.left,
                cur_y,
                w,
                h_hint,
                vp_h,
                &mut out,
                0,
            );
            cur_y = cur_y
                .saturating_add(rect.h)
                .saturating_add(st.margin.bottom);
        }
        out
    }

    fn collect_layout_roots(
        doc: &DomDocument,
        styles: &[CssBoxStyle],
        nid: DomNodeId,
        roots: &mut Vec<DomNodeId>,
    ) {
        for &cid in &doc.nodes[nid].children {
            if cid >= doc.nodes.len() {
                continue;
            }
            if let DomNodeKind::Element { ref tag, .. } = doc.nodes[cid].kind {
                if is_non_rendered_element(tag) || styles[cid].display == CssBoxDisplay::None {
                    continue;
                }
                if (tag == "html" || tag == "body")
                    && styles[cid].display == CssBoxDisplay::Block
                    && styles[cid].width_expr.is_none()
                    && styles[cid].padding == CssEdges::default()
                    && styles[cid].margin == CssEdges::default()
                {
                    Self::collect_layout_roots(doc, styles, cid, roots);
                } else {
                    roots.push(cid);
                }
            }
        }
    }

    fn compute_box_styles(doc: &DomDocument, extra_css: &str) -> Vec<CssBoxStyle> {
        let mut combined_css = doc.extract_style_css();
        if !extra_css.trim().is_empty() {
            combined_css.push('\n');
            combined_css.push_str(extra_css);
        }
        let sheet = Stylesheet::parse_css(&combined_css);
        let mut styles = vec![CssBoxStyle::default(); doc.nodes.len()];

        for nid in doc.preorder_nodes() {
            let parent_fs = doc.nodes[nid]
                .parent
                .and_then(|p| styles.get(p))
                .map(|s| s.font_size)
                .unwrap_or(16);
            let mut st = CssBoxStyle {
                font_size: parent_fs,
                ..CssBoxStyle::default()
            };

            if let DomNodeKind::Element {
                ref tag,
                ref inline_style,
                ..
            } = doc.nodes[nid].kind
            {
                if is_non_rendered_element(tag) {
                    st.display = CssBoxDisplay::None;
                    styles[nid] = st;
                    continue;
                }

                let mut matched: Vec<(CascadePriority, &CssDeclaration)> = Vec::new();
                let mut order: u32 = 0;
                for rule in &sheet.rules {
                    let mut best_spec: Option<Specificity> = None;
                    for sel in &rule.selectors {
                        if selector_matches(doc, nid, sel) {
                            best_spec = Some(match best_spec {
                                None => sel.specificity,
                                Some(prev) => prev.max(sel.specificity),
                            });
                        }
                    }
                    if let Some(spec) = best_spec {
                        for decl in &rule.declarations {
                            order = order.saturating_add(1);
                            matched.push((
                                CascadePriority {
                                    important: decl.important,
                                    inline: false,
                                    specificity: spec,
                                    order,
                                },
                                decl,
                            ));
                        }
                    }
                }
                matched.sort_by(|a, b| a.0.cmp(&b.0));
                for (_, decl) in matched {
                    apply_box_decl(&mut st, &decl.name, &decl.value);
                }

                if !inline_style.is_empty() {
                    for decl in parse_declarations(inline_style) {
                        apply_box_decl(&mut st, &decl.name, &decl.value);
                    }
                }
            }
            styles[nid] = st;
        }
        styles
    }

    fn clamp_dim(
        val: i32,
        basis: i32,
        min_expr: Option<&str>,
        max_expr: Option<&str>,
    ) -> i32 {
        let mut v = val.max(0);
        if let Some(mx) = max_expr.and_then(|e| eval_css_calc_px(e, basis)) {
            v = v.min(mx.max(0));
        }
        if let Some(mn) = min_expr.and_then(|e| eval_css_calc_px(e, basis)) {
            v = v.max(mn.max(0));
        }
        v
    }

    fn resolve_clamped_dim(
        expr: Option<&str>,
        basis: i32,
        fallback: i32,
        min_expr: Option<&str>,
        max_expr: Option<&str>,
    ) -> i32 {
        let raw = expr
            .and_then(|e| eval_css_calc_px(e, basis))
            .unwrap_or(fallback);
        Self::clamp_dim(raw, basis, min_expr, max_expr)
    }

    fn is_visible(doc: &DomDocument, styles: &[CssBoxStyle], nid: DomNodeId) -> bool {
        if nid >= doc.nodes.len() {
            return false;
        }
        match doc.nodes[nid].kind {
            DomNodeKind::Element { ref tag, .. } => {
                !is_non_rendered_element(tag) && styles[nid].display != CssBoxDisplay::None
            }
            _ => false,
        }
    }

    fn intrinsic_width(
        doc: &DomDocument,
        styles: &[CssBoxStyle],
        nid: DomNodeId,
        basis_w: i32,
        depth: usize,
    ) -> i32 {
        if depth >= MAX_LAYOUT_DEPTH || !Self::is_visible(doc, styles, nid) {
            return 0;
        }
        let st = &styles[nid];
        if let Some(w_expr) = st.flex_basis_expr.as_deref().or(st.width_expr.as_deref()) {
            if let Some(px) = eval_css_calc_px(w_expr, basis_w) {
                return Self::clamp_dim(
                    px,
                    basis_w,
                    st.min_width_expr.as_deref(),
                    st.max_width_expr.as_deref(),
                );
            }
        }
        let (txt_w, _) = measure_text_px(&doc.direct_text(nid), st.font_size);
        let inner_basis = (basis_w - st.padding.horiz()).max(0);
        let mut child_acc = 0i32;
        let mut count = 0i32;
        for &cid in &doc.nodes[nid].children {
            if !Self::is_visible(doc, styles, cid) {
                continue;
            }
            let cst = &styles[cid];
            let cw = Self::intrinsic_width(doc, styles, cid, inner_basis, depth + 1)
                .saturating_add(cst.margin.horiz());
            if st.display == CssBoxDisplay::Flex && st.flex_direction == CssFlexDirection::Row {
                if count > 0 {
                    child_acc = child_acc.saturating_add(st.col_gap);
                }
                child_acc = child_acc.saturating_add(cw);
            } else if cw > child_acc {
                child_acc = cw;
            }
            count += 1;
        }
        let raw = txt_w.max(child_acc).saturating_add(st.padding.horiz());
        Self::clamp_dim(
            raw,
            basis_w,
            st.min_width_expr.as_deref(),
            st.max_width_expr.as_deref(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_node(
        doc: &DomDocument,
        styles: &[CssBoxStyle],
        nid: DomNodeId,
        x: i32,
        y: i32,
        w: i32,
        forced_h: Option<i32>,
        parent_h_basis: i32,
        out: &mut Vec<ComputedLayoutRect>,
        depth: usize,
    ) -> ComputedLayoutRect {
        if depth >= MAX_LAYOUT_DEPTH || !Self::is_visible(doc, styles, nid) {
            return ComputedLayoutRect {
                node_id: nid,
                x,
                y,
                w: 0,
                h: 0,
            };
        }

        let st = &styles[nid];
        let box_w = w.max(0);
        let my_slot = out.len();
        out.push(ComputedLayoutRect {
            node_id: nid,
            x,
            y,
            w: box_w,
            h: 0,
        });

        let cx = x.saturating_add(st.padding.left);
        let cy = y.saturating_add(st.padding.top);
        let cw = (box_w - st.padding.horiz()).max(0);

        let explicit_box_h = forced_h.or_else(|| {
            st.height_expr
                .as_deref()
                .and_then(|e| eval_css_calc_px(e, parent_h_basis))
                .map(|h| {
                    Self::clamp_dim(
                        h,
                        parent_h_basis,
                        st.min_height_expr.as_deref(),
                        st.max_height_expr.as_deref(),
                    )
                })
        });
        let inner_h_basis = explicit_box_h
            .map(|bh| (bh - st.padding.vert()).max(0))
            .unwrap_or(parent_h_basis);

        let (_, txt_h) = measure_text_px(&doc.direct_text(nid), st.font_size);
        let children: Vec<DomNodeId> = doc.nodes[nid]
            .children
            .iter()
            .copied()
            .filter(|&cid| Self::is_visible(doc, styles, cid))
            .collect();
        let text_lead_h = if txt_h > 0 && !children.is_empty() {
            txt_h.saturating_add(st.row_gap.max(2))
        } else {
            txt_h
        };

        let inner_used_h = match st.display {
            CssBoxDisplay::Block => Self::solve_block_children(
                doc,
                styles,
                &children,
                cx,
                cy.saturating_add(text_lead_h),
                cw,
                inner_h_basis,
                out,
                depth,
            )
            .saturating_add(text_lead_h)
            .max(txt_h),
            CssBoxDisplay::Flex => {
                if st.flex_direction == CssFlexDirection::Row {
                    Self::solve_flex_row(
                        doc,
                        styles,
                        st,
                        &children,
                        cx,
                        cy.saturating_add(text_lead_h),
                        cw,
                        explicit_box_h.map(|bh| (bh - st.padding.vert() - text_lead_h).max(0)),
                        inner_h_basis,
                        out,
                        depth,
                    )
                    .saturating_add(text_lead_h)
                    .max(txt_h)
                } else {
                    Self::solve_flex_column(
                        doc,
                        styles,
                        st,
                        &children,
                        cx,
                        cy.saturating_add(text_lead_h),
                        cw,
                        explicit_box_h.map(|bh| (bh - st.padding.vert() - text_lead_h).max(0)),
                        inner_h_basis,
                        out,
                        depth,
                    )
                    .saturating_add(text_lead_h)
                    .max(txt_h)
                }
            }
            CssBoxDisplay::Grid => Self::solve_grid_children(
                doc,
                styles,
                st,
                &children,
                cx,
                cy.saturating_add(text_lead_h),
                cw,
                inner_h_basis,
                out,
                depth,
            )
            .saturating_add(text_lead_h)
            .max(txt_h),
            CssBoxDisplay::None => 0,
        };

        let auto_box_h = inner_used_h.saturating_add(st.padding.vert());
        let final_h = explicit_box_h.unwrap_or_else(|| {
            Self::clamp_dim(
                auto_box_h,
                parent_h_basis,
                st.min_height_expr.as_deref(),
                st.max_height_expr.as_deref(),
            )
        });
        out[my_slot].h = final_h;
        out[my_slot]
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_block_children(
        doc: &DomDocument,
        styles: &[CssBoxStyle],
        children: &[DomNodeId],
        cx: i32,
        start_y: i32,
        cw: i32,
        h_basis: i32,
        out: &mut Vec<ComputedLayoutRect>,
        depth: usize,
    ) -> i32 {
        let mut cur_y = start_y;
        for &cid in children {
            let cst = &styles[cid];
            cur_y = cur_y.saturating_add(cst.margin.top);
            let avail_w = (cw - cst.margin.horiz()).max(0);
            let child_w = Self::resolve_clamped_dim(
                cst.width_expr.as_deref(),
                cw,
                avail_w,
                cst.min_width_expr.as_deref(),
                cst.max_width_expr.as_deref(),
            );
            let rect = Self::solve_node(
                doc,
                styles,
                cid,
                cx.saturating_add(cst.margin.left),
                cur_y,
                child_w,
                None,
                h_basis,
                out,
                depth + 1,
            );
            cur_y = cur_y
                .saturating_add(rect.h)
                .saturating_add(cst.margin.bottom);
        }
        (cur_y - start_y).max(0)
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_flex_row(
        doc: &DomDocument,
        styles: &[CssBoxStyle],
        st: &CssBoxStyle,
        children: &[DomNodeId],
        cx: i32,
        start_y: i32,
        cw: i32,
        definite_cross_h: Option<i32>,
        h_basis: i32,
        out: &mut Vec<ComputedLayoutRect>,
        depth: usize,
    ) -> i32 {
        if children.is_empty() {
            return 0;
        }
        let base_widths: Vec<i32> = children
            .iter()
            .map(|&cid| {
                let cst = &styles[cid];
                if let Some(b_expr) = cst.flex_basis_expr.as_deref().or(cst.width_expr.as_deref()) {
                    if let Some(px) = eval_css_calc_px(b_expr, cw) {
                        return Self::clamp_dim(
                            px,
                            cw,
                            cst.min_width_expr.as_deref(),
                            cst.max_width_expr.as_deref(),
                        );
                    }
                }
                Self::intrinsic_width(doc, styles, cid, cw, depth + 1)
            })
            .collect();

        // Partition children into flex lines (single line unless flex_wrap is true)
        let mut lines: Vec<(usize, usize)> = Vec::new();
        let mut line_start = 0usize;
        let mut line_used = 0i32;
        for i in 0..children.len() {
            let outer_w = base_widths[i].saturating_add(styles[children[i]].margin.horiz());
            let add_gap = if i > line_start { st.col_gap } else { 0 };
            if st.flex_wrap && i > line_start && line_used + add_gap + outer_w > cw {
                lines.push((line_start, i));
                line_start = i;
                line_used = outer_w;
            } else {
                line_used = line_used.saturating_add(add_gap).saturating_add(outer_w);
            }
        }
        lines.push((line_start, children.len()));

        let single_line = lines.len() == 1;
        let mut cur_line_y = start_y;

        for (line_idx, &(ls, le)) in lines.iter().enumerate() {
            if line_idx > 0 {
                cur_line_y = cur_line_y.saturating_add(st.row_gap);
            }
            let count = le - ls;
            let total_gaps = st.col_gap.saturating_mul((count.saturating_sub(1)) as i32);
            let mut widths = vec![0i32; count];
            let mut total_outer = total_gaps;
            let mut total_grow_q16: i64 = 0;
            let mut total_shrink_q16: i64 = 0;

            for k in 0..count {
                let cid = children[ls + k];
                let cst = &styles[cid];
                widths[k] = base_widths[ls + k];
                total_outer = total_outer
                    .saturating_add(widths[k])
                    .saturating_add(cst.margin.horiz());
                total_grow_q16 += cst.flex_grow_q16 as i64;
                total_shrink_q16 += cst.flex_shrink_q16 as i64;
            }

            let free_px = cw - total_outer;
            if free_px > 0 && total_grow_q16 > 0 {
                let mut rem = free_px;
                let mut rem_grow = total_grow_q16;
                for k in 0..count {
                    let cst = &styles[children[ls + k]];
                    let g = cst.flex_grow_q16 as i64;
                    if g > 0 && rem_grow > 0 {
                        let share = if g == rem_grow {
                            rem
                        } else {
                            ((rem as i64 * g) / rem_grow) as i32
                        };
                        let grown = Self::clamp_dim(
                            widths[k].saturating_add(share),
                            cw,
                            cst.min_width_expr.as_deref(),
                            cst.max_width_expr.as_deref(),
                        );
                        let delta = grown - widths[k];
                        widths[k] = grown;
                        rem -= delta;
                        rem_grow -= g;
                    }
                }
            } else if free_px < 0 && total_shrink_q16 > 0 {
                let mut deficit = -free_px;
                let mut rem_shrink = total_shrink_q16;
                for k in 0..count {
                    let cst = &styles[children[ls + k]];
                    let sh = cst.flex_shrink_q16 as i64;
                    if sh > 0 && rem_shrink > 0 {
                        let cut = if sh == rem_shrink {
                            deficit
                        } else {
                            ((deficit as i64 * sh) / rem_shrink) as i32
                        };
                        let shrunk = Self::clamp_dim(
                            (widths[k] - cut).max(0),
                            cw,
                            cst.min_width_expr.as_deref(),
                            cst.max_width_expr.as_deref(),
                        );
                        let delta = widths[k] - shrunk;
                        widths[k] = shrunk;
                        deficit = (deficit - delta).max(0);
                        rem_shrink -= sh;
                    }
                }
            }

            // Recompute remaining space after flex grow/shrink for justify-content
            let resolved_outer: i32 = (0..count)
                .map(|k| widths[k].saturating_add(styles[children[ls + k]].margin.horiz()))
                .sum::<i32>()
                .saturating_add(total_gaps);
            let leftover = (cw - resolved_outer).max(0);

            let (lead_offset, extra_between) = match st.justify_content {
                CssJustifyContent::FlexStart => (0, 0),
                CssJustifyContent::Center => (leftover / 2, 0),
                CssJustifyContent::FlexEnd => (leftover, 0),
                CssJustifyContent::SpaceBetween => {
                    if count > 1 {
                        (0, leftover / ((count - 1) as i32))
                    } else {
                        (0, 0)
                    }
                }
                CssJustifyContent::SpaceAround => {
                    let step = leftover / (count as i32).max(1);
                    (step / 2, step)
                }
            };

            // Measure pass per item to determine line cross height
            let snap_len = out.len();
            let mut item_x = vec![0i32; count];
            let mut item_h = vec![0i32; count];
            let mut cur_x = cx.saturating_add(lead_offset);
            let mut line_cross_h = if single_line {
                definite_cross_h.unwrap_or(0)
            } else {
                0
            };

            for k in 0..count {
                let cid = children[ls + k];
                let cst = &styles[cid];
                if k > 0 {
                    cur_x = cur_x
                        .saturating_add(st.col_gap)
                        .saturating_add(extra_between);
                }
                cur_x = cur_x.saturating_add(cst.margin.left);
                item_x[k] = cur_x;
                let rect = Self::solve_node(
                    doc,
                    styles,
                    cid,
                    cur_x,
                    cur_line_y.saturating_add(cst.margin.top),
                    widths[k],
                    None,
                    h_basis,
                    out,
                    depth + 1,
                );
                item_h[k] = rect.h;
                let outer_h = rect.h.saturating_add(cst.margin.vert());
                if outer_h > line_cross_h {
                    line_cross_h = outer_h;
                }
                cur_x = cur_x
                    .saturating_add(widths[k])
                    .saturating_add(cst.margin.right);
            }

            // Second pass if align-items requires vertical offset or Stretch height update
            let needs_relayout = (0..count).any(|k| {
                let cst = &styles[children[ls + k]];
                let avail_cross = (line_cross_h - cst.margin.vert()).max(0);
                match st.align_items {
                    CssAlignItems::Stretch => {
                        cst.height_expr.is_none() && item_h[k] != avail_cross
                    }
                    CssAlignItems::Center | CssAlignItems::FlexEnd => item_h[k] != avail_cross,
                    CssAlignItems::FlexStart => false,
                }
            });

            if needs_relayout {
                out.truncate(snap_len);
                for k in 0..count {
                    let cid = children[ls + k];
                    let cst = &styles[cid];
                    let avail_cross = (line_cross_h - cst.margin.vert()).max(0);
                    let (item_y, forced_h) = match st.align_items {
                        CssAlignItems::Stretch if cst.height_expr.is_none() => {
                            let sh = Self::clamp_dim(
                                avail_cross,
                                line_cross_h,
                                cst.min_height_expr.as_deref(),
                                cst.max_height_expr.as_deref(),
                            );
                            (cur_line_y.saturating_add(cst.margin.top), Some(sh))
                        }
                        CssAlignItems::Center => (
                            cur_line_y
                                .saturating_add(cst.margin.top)
                                .saturating_add((avail_cross - item_h[k]).max(0) / 2),
                            None,
                        ),
                        CssAlignItems::FlexEnd => (
                            cur_line_y
                                .saturating_add(cst.margin.top)
                                .saturating_add((avail_cross - item_h[k]).max(0)),
                            None,
                        ),
                        _ => (cur_line_y.saturating_add(cst.margin.top), None),
                    };
                    Self::solve_node(
                        doc,
                        styles,
                        cid,
                        item_x[k],
                        item_y,
                        widths[k],
                        forced_h,
                        line_cross_h,
                        out,
                        depth + 1,
                    );
                }
            }

            cur_line_y = cur_line_y.saturating_add(line_cross_h);
        }

        (cur_line_y - start_y).max(0)
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_flex_column(
        doc: &DomDocument,
        styles: &[CssBoxStyle],
        st: &CssBoxStyle,
        children: &[DomNodeId],
        cx: i32,
        start_y: i32,
        cw: i32,
        definite_main_h: Option<i32>,
        h_basis: i32,
        out: &mut Vec<ComputedLayoutRect>,
        depth: usize,
    ) -> i32 {
        if children.is_empty() {
            return 0;
        }
        let count = children.len();
        let snap_len = out.len();
        let mut child_widths = vec![0i32; count];
        let mut base_heights = vec![0i32; count];
        let total_gaps = st.row_gap.saturating_mul((count.saturating_sub(1)) as i32);
        let mut total_outer_h = total_gaps;
        let mut total_grow_q16: i64 = 0;

        for (k, &cid) in children.iter().enumerate() {
            let cst = &styles[cid];
            let avail_w = (cw - cst.margin.horiz()).max(0);
            let w = if st.align_items == CssAlignItems::Stretch && cst.width_expr.is_none() {
                Self::clamp_dim(
                    avail_w,
                    cw,
                    cst.min_width_expr.as_deref(),
                    cst.max_width_expr.as_deref(),
                )
            } else if let Some(we) = cst.width_expr.as_deref() {
                Self::resolve_clamped_dim(
                    Some(we),
                    cw,
                    avail_w,
                    cst.min_width_expr.as_deref(),
                    cst.max_width_expr.as_deref(),
                )
            } else {
                Self::intrinsic_width(doc, styles, cid, cw, depth + 1)
            };
            child_widths[k] = w;
            let forced_base = cst
                .flex_basis_expr
                .as_deref()
                .and_then(|e| eval_css_calc_px(e, h_basis));
            let rect = Self::solve_node(
                doc,
                styles,
                cid,
                cx.saturating_add(cst.margin.left),
                start_y,
                w,
                forced_base,
                h_basis,
                out,
                depth + 1,
            );
            base_heights[k] = rect.h;
            total_outer_h = total_outer_h
                .saturating_add(rect.h)
                .saturating_add(cst.margin.vert());
            total_grow_q16 += cst.flex_grow_q16 as i64;
        }

        // Re-emit children with resolved vertical positions, flex-grow, justify-content, and cross alignment
        out.truncate(snap_len);
        let target_h = definite_main_h.unwrap_or(total_outer_h);
        let free_h = target_h - total_outer_h;
        if free_h > 0 && total_grow_q16 > 0 {
            let mut rem = free_h;
            let mut rem_grow = total_grow_q16;
            for k in 0..count {
                let cst = &styles[children[k]];
                let g = cst.flex_grow_q16 as i64;
                if g > 0 && rem_grow > 0 {
                    let share = if g == rem_grow {
                        rem
                    } else {
                        ((rem as i64 * g) / rem_grow) as i32
                    };
                    base_heights[k] = Self::clamp_dim(
                        base_heights[k].saturating_add(share),
                        target_h,
                        cst.min_height_expr.as_deref(),
                        cst.max_height_expr.as_deref(),
                    );
                    rem -= share;
                    rem_grow -= g;
                }
            }
        }

        let resolved_outer_h: i32 = (0..count)
            .map(|k| base_heights[k].saturating_add(styles[children[k]].margin.vert()))
            .sum::<i32>()
            .saturating_add(total_gaps);
        let leftover = (target_h - resolved_outer_h).max(0);
        let (lead_y, extra_between) = match st.justify_content {
            CssJustifyContent::FlexStart => (0, 0),
            CssJustifyContent::Center => (leftover / 2, 0),
            CssJustifyContent::FlexEnd => (leftover, 0),
            CssJustifyContent::SpaceBetween => {
                if count > 1 {
                    (0, leftover / ((count - 1) as i32))
                } else {
                    (0, 0)
                }
            }
            CssJustifyContent::SpaceAround => {
                let step = leftover / (count as i32).max(1);
                (step / 2, step)
            }
        };

        let mut cur_y = start_y.saturating_add(lead_y);
        for k in 0..count {
            let cid = children[k];
            let cst = &styles[cid];
            if k > 0 {
                cur_y = cur_y
                    .saturating_add(st.row_gap)
                    .saturating_add(extra_between);
            }
            cur_y = cur_y.saturating_add(cst.margin.top);
            let avail_cross = (cw - cst.margin.horiz()).max(0);
            let item_x = match st.align_items {
                CssAlignItems::Center => cx
                    .saturating_add(cst.margin.left)
                    .saturating_add((avail_cross - child_widths[k]).max(0) / 2),
                CssAlignItems::FlexEnd => cx
                    .saturating_add(cst.margin.left)
                    .saturating_add((avail_cross - child_widths[k]).max(0)),
                _ => cx.saturating_add(cst.margin.left),
            };
            let forced_h = if definite_main_h.is_some() && cst.flex_grow_q16 > 0 {
                Some(base_heights[k])
            } else {
                None
            };
            let rect = Self::solve_node(
                doc,
                styles,
                cid,
                item_x,
                cur_y,
                child_widths[k],
                forced_h,
                h_basis,
                out,
                depth + 1,
            );
            cur_y = cur_y
                .saturating_add(rect.h)
                .saturating_add(cst.margin.bottom);
        }
        (cur_y - start_y).max(definite_main_h.unwrap_or(0))
    }

    fn resolve_grid_column_widths(st: &CssBoxStyle, cw: i32) -> Vec<i32> {
        let spec = st
            .grid_tracks
            .clone()
            .unwrap_or_else(|| CssGridTrackSpec::Explicit(vec![CssGridTrack::Fr(Q16_ONE)]));
        let tracks: Vec<CssGridTrack> = match spec {
            CssGridTrackSpec::Explicit(list) => {
                if list.is_empty() {
                    vec![CssGridTrack::Fr(Q16_ONE)]
                } else {
                    list
                }
            }
            CssGridTrackSpec::AutoFitMinMax { min_px, fr_q16 } => {
                let eff_min = min_px.max(1);
                let step = eff_min.saturating_add(st.col_gap).max(1);
                let cols = ((cw.saturating_add(st.col_gap)) / step).clamp(1, 24) as usize;
                vec![CssGridTrack::MinMax { min_px: eff_min, fr_q16 }; cols]
            }
        };

        let cols = tracks.len();
        let total_gaps = st.col_gap.saturating_mul((cols.saturating_sub(1)) as i32);
        let mut widths = vec![0i32; cols];
        let mut total_fr_q16: i64 = 0;
        let mut base_sum = total_gaps;

        for (i, tr) in tracks.iter().enumerate() {
            match *tr {
                CssGridTrack::Px(px) => {
                    widths[i] = px.max(0);
                    base_sum = base_sum.saturating_add(widths[i]);
                }
                CssGridTrack::Fr(fr) => {
                    total_fr_q16 += fr.max(1) as i64;
                }
                CssGridTrack::MinMax { min_px, fr_q16 } => {
                    widths[i] = min_px.max(0);
                    base_sum = base_sum.saturating_add(widths[i]);
                    total_fr_q16 += fr_q16.max(0) as i64;
                }
            }
        }

        let free_px = (cw - base_sum).max(0);
        if free_px > 0 && total_fr_q16 > 0 {
            let mut rem = free_px;
            let mut rem_fr = total_fr_q16;
            for (i, tr) in tracks.iter().enumerate() {
                let fr = match *tr {
                    CssGridTrack::Fr(f) => f.max(1) as i64,
                    CssGridTrack::MinMax { fr_q16, .. } => fr_q16.max(0) as i64,
                    CssGridTrack::Px(_) => 0,
                };
                if fr > 0 && rem_fr > 0 {
                    let add = if fr == rem_fr {
                        rem
                    } else {
                        ((rem as i64 * fr) / rem_fr) as i32
                    };
                    widths[i] = widths[i].saturating_add(add);
                    rem -= add;
                    rem_fr -= fr;
                }
            }
        }
        widths
    }

    #[allow(clippy::too_many_arguments)]
    fn solve_grid_children(
        doc: &DomDocument,
        styles: &[CssBoxStyle],
        st: &CssBoxStyle,
        children: &[DomNodeId],
        cx: i32,
        start_y: i32,
        cw: i32,
        h_basis: i32,
        out: &mut Vec<ComputedLayoutRect>,
        depth: usize,
    ) -> i32 {
        if children.is_empty() {
            return 0;
        }
        let col_widths = Self::resolve_grid_column_widths(st, cw);
        let cols = col_widths.len().max(1);
        let mut col_offsets = vec![0i32; cols];
        let mut acc_x = 0i32;
        for c in 0..cols {
            col_offsets[c] = acc_x;
            acc_x = acc_x
                .saturating_add(col_widths[c])
                .saturating_add(st.col_gap);
        }

        let mut cur_y = start_y;
        let mut idx = 0usize;
        while idx < children.len() {
            let row_end = (idx + cols).min(children.len());
            if idx > 0 {
                cur_y = cur_y.saturating_add(st.row_gap);
            }
            let snap_len = out.len();
            let mut row_max_h = 0i32;
            let mut cell_h = Vec::with_capacity(row_end - idx);
            let mut cell_w = Vec::with_capacity(row_end - idx);

            for col in 0..(row_end - idx) {
                let cid = children[idx + col];
                let cst = &styles[cid];
                let track_w = col_widths[col];
                let avail_w = (track_w - cst.margin.horiz()).max(0);
                let item_w = Self::resolve_clamped_dim(
                    cst.width_expr.as_deref(),
                    track_w,
                    avail_w,
                    cst.min_width_expr.as_deref(),
                    cst.max_width_expr.as_deref(),
                );
                let rect = Self::solve_node(
                    doc,
                    styles,
                    cid,
                    cx.saturating_add(col_offsets[col]).saturating_add(cst.margin.left),
                    cur_y.saturating_add(cst.margin.top),
                    item_w,
                    None,
                    h_basis,
                    out,
                    depth + 1,
                );
                cell_w.push(item_w);
                cell_h.push(rect.h);
                let outer_h = rect.h.saturating_add(cst.margin.vert());
                if outer_h > row_max_h {
                    row_max_h = outer_h;
                }
            }

            if st.align_items == CssAlignItems::Stretch
                && (0..(row_end - idx)).any(|col| {
                    let cst = &styles[children[idx + col]];
                    cst.height_expr.is_none() && cell_h[col] != (row_max_h - cst.margin.vert()).max(0)
                })
            {
                out.truncate(snap_len);
                for col in 0..(row_end - idx) {
                    let cid = children[idx + col];
                    let cst = &styles[cid];
                    let stretch_h = if cst.height_expr.is_none() {
                        Some(Self::clamp_dim(
                            (row_max_h - cst.margin.vert()).max(0),
                            row_max_h,
                            cst.min_height_expr.as_deref(),
                            cst.max_height_expr.as_deref(),
                        ))
                    } else {
                        None
                    };
                    Self::solve_node(
                        doc,
                        styles,
                        cid,
                        cx.saturating_add(col_offsets[col]).saturating_add(cst.margin.left),
                        cur_y.saturating_add(cst.margin.top),
                        cell_w[col],
                        stretch_h,
                        row_max_h,
                        out,
                        depth + 1,
                    );
                }
            }

            cur_y = cur_y.saturating_add(row_max_h);
            idx = row_end;
        }
        (cur_y - start_y).max(0)
    }
}

// ============================================================================
// 9. <canvas> WebGL-2D / Software 3D Programmable Fixed-Point Shader Pipeline
// ============================================================================

const SIN_Q16_TABLE: [i32; 91] = [
    0, 1144, 2287, 3430, 4572, 5712, 6850, 7987, 9121, 10252, 11380, 12505, 13626, 14742, 15855,
    16962, 18064, 19161, 20252, 21336, 22415, 23486, 24550, 25607, 26656, 27697, 28729, 29753,
    30767, 31772, 32768, 33754, 34729, 35693, 36647, 37590, 38521, 39441, 40348, 41243, 42126,
    42995, 43852, 44695, 45525, 46341, 47143, 47930, 48703, 49461, 50203, 50931, 51643, 52339,
    53020, 53684, 54332, 54963, 55578, 56175, 56756, 57319, 57865, 58393, 58903, 59396, 59870,
    60326, 60764, 61183, 61584, 61966, 62328, 62672, 62997, 63303, 63589, 63856, 64104, 64332,
    64540, 64729, 64898, 65048, 65177, 65287, 65376, 65446, 65496, 65526, 65536,
];

/// Computes `sin(deg)` in Q16.16 fixed-point for integer degrees using a quadrant-folded LUT.
pub fn sin_deg_q16(deg: i32) -> i32 {
    let norm = deg.rem_euclid(360);
    if norm <= 90 {
        SIN_Q16_TABLE[norm as usize]
    } else if norm <= 180 {
        SIN_Q16_TABLE[(180 - norm) as usize]
    } else if norm <= 270 {
        -SIN_Q16_TABLE[(norm - 180) as usize]
    } else {
        -SIN_Q16_TABLE[(360 - norm) as usize]
    }
}

/// Computes `cos(deg)` in Q16.16 fixed-point for integer degrees.
pub fn cos_deg_q16(deg: i32) -> i32 {
    sin_deg_q16(deg.saturating_add(90))
}

/// Integer Newton-Raphson square root for Q16.16 vector normalization.
fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let mut x = 1u64 << ((64 - n.leading_zeros() + 1) / 2);
    loop {
        let nx = (x + n / x) >> 1;
        if nx >= x {
            return x;
        }
        x = nx;
    }
}

fn normalize_vec3_q16(v: [i32; 3]) -> [i32; 3] {
    let sx = (v[0] as i64) * (v[0] as i64);
    let sy = (v[1] as i64) * (v[1] as i64);
    let sz = (v[2] as i64) * (v[2] as i64);
    let sum = (sx + sy + sz) as u64;
    let len = isqrt_u64(sum) as i64;
    if len <= 0 {
        return [0, 0, Q16_ONE];
    }
    [
        (((v[0] as i64) << 16) / len) as i32,
        (((v[1] as i64) << 16) / len) as i32,
        (((v[2] as i64) << 16) / len) as i32,
    ]
}

/// 4-component Q16.16 homogeneous coordinate vector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Vec4Q16 {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub w: i32,
}

/// Row-major 4x4 transformation matrix in Q16.16 fixed-point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mat4Q16 {
    pub m: [i32; 16],
}

impl Default for Mat4Q16 {
    fn default() -> Self {
        Self::identity()
    }
}

impl Mat4Q16 {
    /// Returns the 4x4 Q16.16 identity matrix.
    pub const fn identity() -> Self {
        Self {
            m: [
                Q16_ONE, 0, 0, 0,
                0, Q16_ONE, 0, 0,
                0, 0, Q16_ONE, 0,
                0, 0, 0, Q16_ONE,
            ],
        }
    }

    /// Multiplies `self * rhs` using 64-bit Q16.16 accumulators.
    pub fn mul(&self, rhs: &Self) -> Self {
        let mut out = [0i32; 16];
        for r in 0..4 {
            for c in 0..4 {
                let mut acc: i64 = 0;
                for k in 0..4 {
                    acc += (self.m[r * 4 + k] as i64) * (rhs.m[k * 4 + c] as i64);
                }
                out[r * 4 + c] = (acc >> 16).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
            }
        }
        Self { m: out }
    }

    /// Builds a 3D translation matrix from Q16.16 offsets `(tx, ty, tz)`.
    pub const fn translation(tx_q16: i32, ty_q16: i32, tz_q16: i32) -> Self {
        Self {
            m: [
                Q16_ONE, 0, 0, tx_q16,
                0, Q16_ONE, 0, ty_q16,
                0, 0, Q16_ONE, tz_q16,
                0, 0, 0, Q16_ONE,
            ],
        }
    }

    /// Builds a 3D non-uniform scale matrix from Q16.16 scale factors.
    pub const fn scale(sx_q16: i32, sy_q16: i32, sz_q16: i32) -> Self {
        Self {
            m: [
                sx_q16, 0, 0, 0,
                0, sy_q16, 0, 0,
                0, 0, sz_q16, 0,
                0, 0, 0, Q16_ONE,
            ],
        }
    }

    /// Builds an X-axis rotation matrix for integer `deg` degrees.
    pub fn rotation_x_deg(deg: i32) -> Self {
        let s = sin_deg_q16(deg);
        let c = cos_deg_q16(deg);
        Self {
            m: [
                Q16_ONE, 0, 0, 0,
                0, c, -s, 0,
                0, s, c, 0,
                0, 0, 0, Q16_ONE,
            ],
        }
    }

    /// Builds a Y-axis rotation matrix for integer `deg` degrees.
    pub fn rotation_y_deg(deg: i32) -> Self {
        let s = sin_deg_q16(deg);
        let c = cos_deg_q16(deg);
        Self {
            m: [
                c, 0, s, 0,
                0, Q16_ONE, 0, 0,
                -s, 0, c, 0,
                0, 0, 0, Q16_ONE,
            ],
        }
    }

    /// Builds a Z-axis rotation matrix for integer `deg` degrees.
    pub fn rotation_z_deg(deg: i32) -> Self {
        let s = sin_deg_q16(deg);
        let c = cos_deg_q16(deg);
        Self {
            m: [
                c, -s, 0, 0,
                s, c, 0, 0,
                0, 0, Q16_ONE, 0,
                0, 0, 0, Q16_ONE,
            ],
        }
    }

    /// Builds a right-handed perspective projection matrix looking down `-Z`.
    pub fn perspective_q16(
        focal_q16: i32,
        aspect_q16: i32,
        near_q16: i32,
        far_q16: i32,
    ) -> Self {
        let safe_aspect = aspect_q16.max(1024);
        let denom = (near_q16 - far_q16).min(-256);
        let fx = q16_div(focal_q16, safe_aspect);
        let fy = focal_q16;
        let a = q16_div(far_q16.saturating_add(near_q16), denom);
        let b = q16_div(q16_mul(far_q16, near_q16).saturating_mul(2), denom);
        Self {
            m: [
                fx, 0, 0, 0,
                0, fy, 0, 0,
                0, 0, a, b,
                0, 0, -Q16_ONE, 0,
            ],
        }
    }

    /// Transforms a homogeneous Q16.16 vector `self * v`.
    pub fn transform_vec4(&self, v: Vec4Q16) -> Vec4Q16 {
        let vec_arr = [v.x as i64, v.y as i64, v.z as i64, v.w as i64];
        let mut res = [0i32; 4];
        for r in 0..4 {
            let mut acc: i64 = 0;
            for c in 0..4 {
                acc += (self.m[r * 4 + c] as i64) * vec_arr[c];
            }
            res[r] = (acc >> 16).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        }
        Vec4Q16 {
            x: res[0],
            y: res[1],
            z: res[2],
            w: res[3],
        }
    }

    /// Transforms a 3D direction/normal vector by the upper-left 3x3 submatrix.
    pub fn transform_dir3(&self, dir: [i32; 3]) -> [i32; 3] {
        let d = [dir[0] as i64, dir[1] as i64, dir[2] as i64];
        let mut out = [0i32; 3];
        for r in 0..3 {
            let mut acc: i64 = 0;
            for c in 0..3 {
                acc += (self.m[r * 4 + c] as i64) * d[c];
            }
            out[r] = (acc >> 16).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
        }
        out
    }
}

/// Programmable vertex attribute record in Q16.16 fixed-point for [`WebGlLiteContext`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlVertexQ16 {
    pub pos: [i32; 3],
    pub normal: [i32; 3],
    pub color: [u8; 4],
    pub uv: [i32; 2],
}

/// Fragment shader pipeline modes supported by [`WebGlLiteContext`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebGlPresetShader {
    GouraudVertexColor,
    PhongDirectionalLit,
    CheckerboardTextured,
    RgbaTextureLit,
}

/// Pure-integer Q16.16 `<canvas>` WebGL-2D & Software 3D programmable shader rasterizer
/// with 16-bit Z-buffer (`Vec<u16>`), barycentric edge-function interpolation, and RGBA texture sampling.
#[derive(Clone, Debug)]
pub struct WebGlLiteContext {
    pub width: usize,
    pub height: usize,
    pub color_buf: Vec<u8>,
    pub depth_buf: Vec<u16>,
    pub fill_style_2d: [u8; 4],
    pub cull_backface: bool,
    vertex_buffers: Vec<Vec<GlVertexQ16>>,
    bound_buffer: Option<usize>,
    active_shader: WebGlPresetShader,
    mvp: Mat4Q16,
    model: Mat4Q16,
    light_dir_q16: [i32; 3],
    texture: Option<(usize, usize, Vec<u8>)>,
    draw_op_count: usize,
}

impl WebGlLiteContext {
    /// Allocates a new WebGL/2D RGBA framebuffer + 16-bit Z-buffer of `width x height`.
    pub fn new(width: usize, height: usize) -> Self {
        let w = width.clamp(1, 1024);
        let h = height.clamp(1, 1024);
        let mut color_buf = vec![0u8; w * h * 4];
        for px in color_buf.chunks_exact_mut(4) {
            px[0] = 15;
            px[1] = 23;
            px[2] = 42;
            px[3] = 255;
        }
        let light = normalize_vec3_q16([36_000, 48_000, 52_000]);
        Self {
            width: w,
            height: h,
            color_buf,
            depth_buf: vec![u16::MAX; w * h],
            fill_style_2d: [59, 130, 246, 255],
            cull_backface: false,
            vertex_buffers: Vec::new(),
            bound_buffer: None,
            active_shader: WebGlPresetShader::PhongDirectionalLit,
            mvp: Mat4Q16::identity(),
            model: Mat4Q16::identity(),
            light_dir_q16: light,
            texture: None,
            draw_op_count: 0,
        }
    }

    /// W3C `canvas.getContext(kind)` constructor supporting `"webgl"`, `"webgl2"`, `"experimental-webgl"`, and `"2d"`.
    pub fn get_context(kind: &str, width: usize, height: usize) -> Option<Self> {
        let low = to_ascii_lower(kind.trim());
        if matches!(
            low.as_str(),
            "webgl" | "webgl2" | "experimental-webgl" | "2d"
        ) {
            Some(Self::new(width, height))
        } else {
            None
        }
    }

    /// Returns total completed draw / clear / 2D fill operations on this context.
    pub fn draw_ops_executed(&self) -> usize {
        self.draw_op_count
    }

    /// Clears the RGBA color attachment and optionally resets the 16-bit Z-buffer to `u16::MAX`.
    pub fn gl_clear(&mut self, r: u8, g: u8, b: u8, a: u8, clear_depth: bool) {
        for px in self.color_buf.chunks_exact_mut(4) {
            px[0] = r;
            px[1] = g;
            px[2] = b;
            px[3] = a;
        }
        if clear_depth {
            for d in &mut self.depth_buf {
                *d = u16::MAX;
            }
        }
    }

    /// Uploads a vertex array into an immutable buffer slot and returns its buffer handle.
    pub fn gl_create_buffer(&mut self, vertices: Vec<GlVertexQ16>) -> usize {
        let id = self.vertex_buffers.len();
        self.vertex_buffers.push(vertices);
        self.bound_buffer = Some(id);
        id
    }

    /// Binds an existing vertex buffer slot as active for [`Self::gl_draw_triangles`].
    pub fn gl_bind_buffer(&mut self, buf_id: usize) -> bool {
        if buf_id < self.vertex_buffers.len() {
            self.bound_buffer = Some(buf_id);
            true
        } else {
            false
        }
    }

    /// Selects the active fixed-point programmable fragment shader preset.
    pub fn gl_use_preset_shader(&mut self, shader: WebGlPresetShader) {
        self.active_shader = shader;
    }

    /// Sets the Model-View-Projection Q16.16 uniform matrix.
    pub fn gl_set_mvp(&mut self, mvp: Mat4Q16) {
        self.mvp = mvp;
    }

    /// Sets the Model Q16.16 uniform matrix used to rotate vertex normals for directional lighting.
    pub fn gl_set_model(&mut self, model: Mat4Q16) {
        self.model = model;
    }

    /// Sets and normalizes the directional light vector in Q16.16 world space.
    pub fn gl_set_light_dir(&mut self, lx_q16: i32, ly_q16: i32, lz_q16: i32) {
        self.light_dir_q16 = normalize_vec3_q16([lx_q16, ly_q16, lz_q16]);
    }

    /// Binds an RGBA8888 2D texture (`tex_w * tex_h * 4` bytes) for [`WebGlPresetShader::RgbaTextureLit`].
    pub fn gl_bind_rgba_texture(&mut self, tex_w: usize, tex_h: usize, rgba: Vec<u8>) -> bool {
        if tex_w == 0 || tex_h == 0 || rgba.len() < tex_w.saturating_mul(tex_h).saturating_mul(4) {
            return false;
        }
        self.texture = Some((tex_w, tex_h, rgba));
        true
    }

    /// 2D Canvas `fillRect(x, y, w, h)` helper writing directly into the RGBA buffer.
    pub fn fill_rect_2d(&mut self, x: i32, y: i32, w: i32, h: i32, rgba: [u8; 4]) {
        if w <= 0 || h <= 0 {
            return;
        }
        let x0 = x.max(0) as usize;
        let y0 = y.max(0) as usize;
        let x1 = x.saturating_add(w).clamp(0, self.width as i32) as usize;
        let y1 = y.saturating_add(h).clamp(0, self.height as i32) as usize;
        for yy in y0..y1 {
            for xx in x0..x1 {
                let off = (yy * self.width + xx) * 4;
                self.color_buf[off] = rgba[0];
                self.color_buf[off + 1] = rgba[1];
                self.color_buf[off + 2] = rgba[2];
                self.color_buf[off + 3] = rgba[3];
            }
        }
        self.draw_op_count = self.draw_op_count.saturating_add(1);
    }

    /// Rasterizes `count` vertices (as `count / 3` triangles starting at `first`) from the bound buffer
    /// using Q16.16 perspective divide, 2D edge-function barycentric coordinates, and 16-bit Z-buffering.
    ///
    /// Returns the number of fragments that passed the Z-buffer test and updated `color_buf`.
    pub fn gl_draw_triangles(&mut self, first: usize, count: usize) -> usize {
        let Some(buf_id) = self.bound_buffer else {
            return 0;
        };
        let Some(verts_src) = self.vertex_buffers.get(buf_id) else {
            return 0;
        };
        if first >= verts_src.len() || count < 3 {
            return 0;
        }
        let end = first.saturating_add(count).min(verts_src.len());
        let slice = verts_src[first..end].to_vec();
        let tri_count = slice.len() / 3;

        let vp_w = self.width as i64;
        let vp_h = self.height as i64;
        let mut fragments = 0usize;

        #[derive(Clone, Copy)]
        struct ScreenVert {
            sx: i64,
            sy: i64,
            z_u16: u16,
            color: [u8; 4],
            uv: [i32; 2],
            shade_q16: i32,
            spec_q16: i32,
        }

        for t in 0..tri_count {
            let tri = [slice[t * 3], slice[t * 3 + 1], slice[t * 3 + 2]];
            let mut sv = [ScreenVert {
                sx: 0,
                sy: 0,
                z_u16: 0,
                color: [0; 4],
                uv: [0; 2],
                shade_q16: Q16_ONE,
                spec_q16: 0,
            }; 3];
            let mut valid = true;

            for i in 0..3 {
                let v = &tri[i];
                let clip = self.mvp.transform_vec4(Vec4Q16 {
                    x: v.pos[0],
                    y: v.pos[1],
                    z: v.pos[2],
                    w: Q16_ONE,
                });
                if clip.w <= 256 {
                    valid = false;
                    break;
                }
                let ndc_x = q16_div(clip.x, clip.w);
                let ndc_y = q16_div(clip.y, clip.w);
                let ndc_z = q16_div(clip.z, clip.w);
                if ndc_z < -Q16_ONE - 8192 || ndc_z > Q16_ONE + 8192 {
                    valid = false;
                    break;
                }

                let sx = (((ndc_x as i64 + Q16_ONE as i64) * vp_w) >> 17)
                    .clamp(-2048, vp_w + 2048);
                let sy = (((Q16_ONE as i64 - ndc_y as i64) * vp_h) >> 17)
                    .clamp(-2048, vp_h + 2048);
                let z_norm = ((ndc_z as i64 + Q16_ONE as i64) * 32_767) >> 16;
                let z_u16 = z_norm.clamp(0, 65_534) as u16;

                let wn = normalize_vec3_q16(self.model.transform_dir3(v.normal));
                let ndotl = (((wn[0] as i64 * self.light_dir_q16[0] as i64)
                    + (wn[1] as i64 * self.light_dir_q16[1] as i64)
                    + (wn[2] as i64 * self.light_dir_q16[2] as i64))
                    >> 16)
                    .max(0) as i32;
                // Ambient 0.28 + Diffuse 0.72
                let shade_q16 = (18_350i32).saturating_add(q16_mul(ndotl, 47_186));
                // Blinn-Phong half-vector approximation along +Z viewer
                let half_vec = normalize_vec3_q16([
                    self.light_dir_q16[0],
                    self.light_dir_q16[1],
                    self.light_dir_q16[2].saturating_add(Q16_ONE),
                ]);
                let ndoth = (((wn[0] as i64 * half_vec[0] as i64)
                    + (wn[1] as i64 * half_vec[1] as i64)
                    + (wn[2] as i64 * half_vec[2] as i64))
                    >> 16)
                    .max(0) as i32;
                let spec2 = q16_mul(ndoth, ndoth);
                let spec4 = q16_mul(spec2, spec2);
                let spec8 = q16_mul(spec4, spec4);

                sv[i] = ScreenVert {
                    sx,
                    sy,
                    z_u16,
                    color: v.color,
                    uv: v.uv,
                    shade_q16,
                    spec_q16: q16_mul(spec8, 22_000),
                };
            }

            if !valid {
                continue;
            }

            let edge_fn = |ax: i64, ay: i64, bx: i64, by: i64, px: i64, py: i64| -> i64 {
                (px - ax) * (by - ay) - (py - ay) * (bx - ax)
            };

            let mut area = edge_fn(sv[0].sx, sv[0].sy, sv[1].sx, sv[1].sy, sv[2].sx, sv[2].sy);
            if area == 0 {
                continue;
            }
            if area < 0 {
                if self.cull_backface {
                    continue;
                }
                sv.swap(1, 2);
                area = -area;
            }

            let min_x = sv[0].sx.min(sv[1].sx).min(sv[2].sx).max(0) as usize;
            let max_x = sv[0]
                .sx
                .max(sv[1].sx)
                .max(sv[2].sx)
                .min((self.width - 1) as i64)
                .max(0) as usize;
            let min_y = sv[0].sy.min(sv[1].sy).min(sv[2].sy).max(0) as usize;
            let max_y = sv[0]
                .sy
                .max(sv[1].sy)
                .max(sv[2].sy)
                .min((self.height - 1) as i64)
                .max(0) as usize;
            if min_x > max_x || min_y > max_y {
                continue;
            }

            for py in min_y..=max_y {
                for px in min_x..=max_x {
                    let pxi = px as i64;
                    let pyi = py as i64;
                    let w0 = edge_fn(sv[1].sx, sv[1].sy, sv[2].sx, sv[2].sy, pxi, pyi);
                    let w1 = edge_fn(sv[2].sx, sv[2].sy, sv[0].sx, sv[0].sy, pxi, pyi);
                    let w2 = edge_fn(sv[0].sx, sv[0].sy, sv[1].sx, sv[1].sy, pxi, pyi);
                    if w0 < 0 || w1 < 0 || w2 < 0 {
                        continue;
                    }

                    let b0 = ((w0 << 16) / area) as i64;
                    let b1 = ((w1 << 16) / area) as i64;
                    let b2 = (Q16_ONE as i64 - b0 - b1).max(0);

                    let z_interp = ((sv[0].z_u16 as i64 * b0
                        + sv[1].z_u16 as i64 * b1
                        + sv[2].z_u16 as i64 * b2)
                        >> 16)
                        .clamp(0, 65_534) as u16;

                    let idx = py * self.width + px;
                    if z_interp >= self.depth_buf[idx] {
                        continue;
                    }
                    self.depth_buf[idx] = z_interp;

                    let mut r = ((sv[0].color[0] as i64 * b0
                        + sv[1].color[0] as i64 * b1
                        + sv[2].color[0] as i64 * b2)
                        >> 16) as i32;
                    let mut g = ((sv[0].color[1] as i64 * b0
                        + sv[1].color[1] as i64 * b1
                        + sv[2].color[1] as i64 * b2)
                        >> 16) as i32;
                    let mut b = ((sv[0].color[2] as i64 * b0
                        + sv[1].color[2] as i64 * b1
                        + sv[2].color[2] as i64 * b2)
                        >> 16) as i32;
                    let mut a = ((sv[0].color[3] as i64 * b0
                        + sv[1].color[3] as i64 * b1
                        + sv[2].color[3] as i64 * b2)
                        >> 16) as i32;

                    let u_q16 = ((sv[0].uv[0] as i64 * b0
                        + sv[1].uv[0] as i64 * b1
                        + sv[2].uv[0] as i64 * b2)
                        >> 16) as i32;
                    let v_q16 = ((sv[0].uv[1] as i64 * b0
                        + sv[1].uv[1] as i64 * b1
                        + sv[2].uv[1] as i64 * b2)
                        >> 16) as i32;
                    let shade = ((sv[0].shade_q16 as i64 * b0
                        + sv[1].shade_q16 as i64 * b1
                        + sv[2].shade_q16 as i64 * b2)
                        >> 16) as i32;
                    let spec = ((sv[0].spec_q16 as i64 * b0
                        + sv[1].spec_q16 as i64 * b1
                        + sv[2].spec_q16 as i64 * b2)
                        >> 16) as i32;

                    match self.active_shader {
                        WebGlPresetShader::GouraudVertexColor => {}
                        WebGlPresetShader::PhongDirectionalLit => {
                            let spec_add = (spec * 255) >> 16;
                            r = ((r * shade) >> 16) + spec_add;
                            g = ((g * shade) >> 16) + spec_add;
                            b = ((b * shade) >> 16) + spec_add;
                        }
                        WebGlPresetShader::CheckerboardTextured => {
                            let cu = (u_q16 >> 14) & 1;
                            let cv = (v_q16 >> 14) & 1;
                            let boost = if (cu ^ cv) == 0 { Q16_ONE } else { 44_000 };
                            let mul = q16_mul(shade, boost);
                            let spec_add = (spec * 220) >> 16;
                            r = ((r * mul) >> 16) + spec_add;
                            g = ((g * mul) >> 16) + spec_add;
                            b = ((b * mul) >> 16) + spec_add;
                        }
                        WebGlPresetShader::RgbaTextureLit => {
                            if let Some((tw, th, ref tex)) = self.texture {
                                let uu = u_q16.rem_euclid(Q16_ONE);
                                let vv = v_q16.rem_euclid(Q16_ONE);
                                let tx = (((uu as usize) * tw) >> 16).min(tw - 1);
                                let ty = (((vv as usize) * th) >> 16).min(th - 1);
                                let toff = (ty * tw + tx) * 4;
                                r = (((tex[toff] as i32 * r) / 255) * shade) >> 16;
                                g = (((tex[toff + 1] as i32 * g) / 255) * shade) >> 16;
                                b = (((tex[toff + 2] as i32 * b) / 255) * shade) >> 16;
                                a = (tex[toff + 3] as i32 * a) / 255;
                            } else {
                                r = (r * shade) >> 16;
                                g = (g * shade) >> 16;
                                b = (b * shade) >> 16;
                            }
                        }
                    }

                    let off = idx * 4;
                    self.color_buf[off] = r.clamp(0, 255) as u8;
                    self.color_buf[off + 1] = g.clamp(0, 255) as u8;
                    self.color_buf[off + 2] = b.clamp(0, 255) as u8;
                    self.color_buf[off + 3] = a.clamp(0, 255) as u8;
                    fragments += 1;
                }
            }
        }
        self.draw_op_count = self.draw_op_count.saturating_add(1);
        fragments
    }

    /// Exports the rendered RGBA buffer into `(Vec<Color>, Vec<u8>)` ready for `BrowserApp` `PageBlock::Image`.
    pub fn to_color_alpha_buffers(&self) -> (Vec<crate::gfx::color::Color>, Vec<u8>) {
        let count = self.width * self.height;
        let mut pixels = Vec::with_capacity(count);
        let mut alpha = Vec::with_capacity(count);
        for px in self.color_buf.chunks_exact(4) {
            pixels.push(crate::gfx::color::Color::rgb(px[0], px[1], px[2]));
            alpha.push(px[3]);
        }
        (pixels, alpha)
    }

    /// Renders a declarative `<canvas data-webgl="...">` scene specification (`"cube"`, `"pyramid"`,
    /// `"checker-cube"`, or semicolon-separated directives such as `"clear:#0f172a;cube:35"`).
    pub fn render_preset_scene(&mut self, spec: &str) -> usize {
        let clean = spec.trim();
        let mut total_frags = 0usize;
        self.gl_clear(15, 23, 42, 255, true);

        let directives: Vec<&str> = if clean.is_empty() {
            vec!["cube"]
        } else {
            clean.split(';').collect()
        };

        for raw_dir in directives {
            let d = raw_dir.trim();
            if d.is_empty() {
                continue;
            }
            let low = to_ascii_lower(d);
            if let Some(hex_col) = low.strip_prefix("clear:") {
                if let Some(Some(argb)) = parse_css_color(hex_col) {
                    let a = ((argb >> 24) & 0xFF) as u8;
                    let r = ((argb >> 16) & 0xFF) as u8;
                    let g = ((argb >> 8) & 0xFF) as u8;
                    let b = (argb & 0xFF) as u8;
                    self.gl_clear(r, g, b, a, true);
                }
                continue;
            }
            if let Some(rect_spec) = low.strip_prefix("rect:") {
                let parts: Vec<&str> = rect_spec.split(',').collect();
                if parts.len() >= 5 {
                    let rx = parts[0].trim().parse::<i32>().unwrap_or(0);
                    let ry = parts[1].trim().parse::<i32>().unwrap_or(0);
                    let rw = parts[2].trim().parse::<i32>().unwrap_or(32);
                    let rh = parts[3].trim().parse::<i32>().unwrap_or(32);
                    let rgba = if let Some(Some(argb)) = parse_css_color(parts[4].trim()) {
                        [
                            ((argb >> 16) & 0xFF) as u8,
                            ((argb >> 8) & 0xFF) as u8,
                            (argb & 0xFF) as u8,
                            ((argb >> 24) & 0xFF) as u8,
                        ]
                    } else {
                        [59, 130, 246, 255]
                    };
                    self.fill_rect_2d(rx, ry, rw, rh, rgba);
                    total_frags = total_frags.saturating_add((rw.max(0) * rh.max(0)) as usize);
                }
                continue;
            }

            let mut rot_y = 34i32;
            let rot_x = 22i32;
            let mut use_checker = low.contains("checker");
            if let Some(colon) = low.find(':') {
                let arg = low[colon + 1..].trim();
                let arg_num = arg.strip_prefix("rot=").unwrap_or(arg);
                if let Ok(deg) = arg_num.parse::<i32>() {
                    rot_y = deg;
                }
            }
            if low.starts_with("cube") || low.starts_with("checker") || low == "webgl" {
                if low == "cube" {
                    use_checker = true;
                }
                let verts = build_unit_cube_vertices_q16();
                let vcount = verts.len();
                let bid = self.gl_create_buffer(verts);
                let _ = self.gl_bind_buffer(bid);
                self.gl_use_preset_shader(if use_checker {
                    WebGlPresetShader::CheckerboardTextured
                } else {
                    WebGlPresetShader::PhongDirectionalLit
                });
                let aspect = q16_div(q16_from_int(self.width as i32), q16_from_int(self.height as i32));
                let proj = Mat4Q16::perspective_q16(
                    110_000,
                    aspect,
                    32_768,
                    q16_from_int(20),
                );
                let model = Mat4Q16::translation(0, 0, -210_000)
                    .mul(&Mat4Q16::rotation_x_deg(rot_x))
                    .mul(&Mat4Q16::rotation_y_deg(rot_y));
                self.gl_set_model(
                    Mat4Q16::rotation_x_deg(rot_x).mul(&Mat4Q16::rotation_y_deg(rot_y)),
                );
                self.gl_set_mvp(proj.mul(&model));
                total_frags = total_frags.saturating_add(self.gl_draw_triangles(0, vcount));
            } else if low.starts_with("pyramid") || low.starts_with("prism") {
                let verts = build_pyramid_vertices_q16();
                let vcount = verts.len();
                let bid = self.gl_create_buffer(verts);
                let _ = self.gl_bind_buffer(bid);
                self.gl_use_preset_shader(WebGlPresetShader::PhongDirectionalLit);
                let aspect = q16_div(q16_from_int(self.width as i32), q16_from_int(self.height as i32));
                let proj = Mat4Q16::perspective_q16(
                    110_000,
                    aspect,
                    32_768,
                    q16_from_int(20),
                );
                let model = Mat4Q16::translation(0, -10_000, -205_000)
                    .mul(&Mat4Q16::rotation_x_deg(18))
                    .mul(&Mat4Q16::rotation_y_deg(rot_y));
                self.gl_set_model(
                    Mat4Q16::rotation_x_deg(18).mul(&Mat4Q16::rotation_y_deg(rot_y)),
                );
                self.gl_set_mvp(proj.mul(&model));
                total_frags = total_frags.saturating_add(self.gl_draw_triangles(0, vcount));
            }
        }
        total_frags
    }
}

/// Generates a 36-vertex (12-triangle) shaded 3D cube mesh in Q16.16 coordinates (`[-0.75, +0.75]^3`).
pub fn build_unit_cube_vertices_q16() -> Vec<GlVertexQ16> {
    let h: i32 = 49_152; // 0.75 in Q16.16
    let faces: [([[i32; 3]; 4], [i32; 3], [u8; 4]); 6] = [
        // Front (+Z) — Azure Blue
        (
            [[-h, -h, h], [h, -h, h], [h, h, h], [-h, h, h]],
            [0, 0, Q16_ONE],
            [59, 130, 246, 255],
        ),
        // Back (-Z) — Indigo
        (
            [[h, -h, -h], [-h, -h, -h], [-h, h, -h], [h, h, -h]],
            [0, 0, -Q16_ONE],
            [99, 102, 241, 255],
        ),
        // Top (+Y) — Emerald Teal
        (
            [[-h, h, h], [h, h, h], [h, h, -h], [-h, h, -h]],
            [0, Q16_ONE, 0],
            [16, 185, 129, 255],
        ),
        // Bottom (-Y) — Slate Cyan
        (
            [[-h, -h, -h], [h, -h, -h], [h, -h, h], [-h, -h, h]],
            [0, -Q16_ONE, 0],
            [14, 165, 233, 255],
        ),
        // Right (+X) — Amber Coral
        (
            [[h, -h, h], [h, -h, -h], [h, h, -h], [h, h, h]],
            [Q16_ONE, 0, 0],
            [245, 158, 11, 255],
        ),
        // Left (-X) — Rose Purple
        (
            [[-h, -h, -h], [-h, -h, h], [-h, h, h], [-h, h, -h]],
            [-Q16_ONE, 0, 0],
            [236, 72, 153, 255],
        ),
    ];

    let uvs = [
        [0, Q16_ONE],
        [Q16_ONE, Q16_ONE],
        [Q16_ONE, 0],
        [0, 0],
    ];
    let mut out = Vec::with_capacity(36);
    for (quad, normal, color) in faces {
        for &vi in &[0usize, 1, 2, 0, 2, 3] {
            out.push(GlVertexQ16 {
                pos: quad[vi],
                normal,
                color,
                uv: uvs[vi],
            });
        }
    }
    out
}

fn build_pyramid_vertices_q16() -> Vec<GlVertexQ16> {
    let h: i32 = 52_000;
    let apex = [0, h, 0];
    let base = [[-h, -h, h], [h, -h, h], [h, -h, -h], [-h, -h, -h]];
    let colors: [[u8; 4]; 4] = [
        [56, 189, 248, 255],
        [52, 211, 153, 255],
        [251, 191, 36, 255],
        [167, 139, 250, 255],
    ];
    let normals: [[i32; 3]; 4] = [
        [0, 29_300, 58_600],
        [58_600, 29_300, 0],
        [0, 29_300, -58_600],
        [-58_600, 29_300, 0],
    ];
    let mut out = Vec::with_capacity(18);
    for side in 0..4 {
        let p0 = base[side];
        let p1 = base[(side + 1) % 4];
        let n = normals[side];
        let c = colors[side];
        out.push(GlVertexQ16 { pos: p0, normal: n, color: c, uv: [0, Q16_ONE] });
        out.push(GlVertexQ16 { pos: p1, normal: n, color: c, uv: [Q16_ONE, Q16_ONE] });
        out.push(GlVertexQ16 { pos: apex, normal: n, color: c, uv: [32_768, 0] });
    }
    out
}

// ============================================================================
// 10. Live <script> DOM + Inline WebAssembly Component Runtime (NativeSpaRuntime)
// ============================================================================

impl DomDocument {
    /// Creates a detached HTML element node (`document.createElement(tag)`).
    pub fn create_element(&mut self, tag: &str) -> DomNodeId {
        let norm_tag = to_ascii_lower(tag.trim());
        let final_tag = if norm_tag.is_empty() {
            String::from("div")
        } else {
            norm_tag
        };
        self.alloc_node(
            None,
            DomNodeKind::Element {
                tag: final_tag,
                id: String::new(),
                classes: Vec::new(),
                inline_style: String::new(),
                attrs: Vec::new(),
            },
        )
    }

    /// Re-parents `child` as the last child of `parent` (`parent.appendChild(child)`).
    pub fn append_child(&mut self, parent: DomNodeId, child: DomNodeId) -> bool {
        if parent >= self.nodes.len() || child >= self.nodes.len() || parent == child {
            return false;
        }
        if matches!(self.nodes[parent].kind, DomNodeKind::Text(_)) {
            return false;
        }
        let mut anc = Some(parent);
        while let Some(aid) = anc {
            if aid == child {
                return false;
            }
            anc = self.nodes.get(aid).and_then(|n| n.parent);
        }
        if let Some(old_p) = self.nodes[child].parent {
            if old_p < self.nodes.len() {
                self.nodes[old_p].children.retain(|&c| c != child);
            }
        }
        self.nodes[child].parent = Some(parent);
        if !self.nodes[parent].children.contains(&child) {
            self.nodes[parent].children.push(child);
        }
        true
    }

    /// Reads an attribute value from element `node_id` (`el.getAttribute(attr)`).
    pub fn get_attribute(&self, node_id: DomNodeId, attr: &str) -> Option<String> {
        let key = to_ascii_lower(attr.trim());
        if let Some(DomNode {
            kind: DomNodeKind::Element { ref attrs, .. },
            ..
        }) = self.nodes.get(node_id)
        {
            attrs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
        } else {
            None
        }
    }

    /// Sets an attribute on element `node_id`, synchronizing `id`, `classes`, and `inline_style`.
    pub fn set_attribute(&mut self, node_id: DomNodeId, attr: &str, value: &str) -> bool {
        let key = to_ascii_lower(attr.trim());
        if key.is_empty() || node_id >= self.nodes.len() {
            return false;
        }
        if let DomNodeKind::Element {
            ref mut id,
            ref mut classes,
            ref mut inline_style,
            ref mut attrs,
            ..
        } = self.nodes[node_id].kind
        {
            if key == "id" {
                *id = String::from(value);
            } else if key == "class" {
                *classes = split_classes(value);
            } else if key == "style" {
                *inline_style = String::from(value);
            }
            if let Some((_, slot)) = attrs.iter_mut().find(|(k, _)| *k == key) {
                *slot = String::from(value);
            } else {
                attrs.push((key, String::from(value)));
            }
            true
        } else {
            false
        }
    }

    fn sync_class_attr(&mut self, node_id: DomNodeId) {
        if let DomNodeKind::Element {
            ref classes,
            ref mut attrs,
            ..
        } = self.nodes[node_id].kind
        {
            let joined = classes.join(" ");
            if let Some((_, slot)) = attrs.iter_mut().find(|(k, _)| k == "class") {
                *slot = joined;
            } else if !joined.is_empty() {
                attrs.push((String::from("class"), joined));
            }
        }
    }

    /// Adds a CSS class token (`el.classList.add(cls)`).
    pub fn class_list_add(&mut self, node_id: DomNodeId, cls: &str) -> bool {
        let tok = cls.trim();
        if tok.is_empty() || node_id >= self.nodes.len() {
            return false;
        }
        let changed = if let DomNodeKind::Element {
            ref mut classes, ..
        } = self.nodes[node_id].kind
        {
            if !classes.iter().any(|c| c == tok) {
                classes.push(String::from(tok));
                true
            } else {
                false
            }
        } else {
            false
        };
        if changed {
            self.sync_class_attr(node_id);
        }
        changed
    }

    /// Removes a CSS class token (`el.classList.remove(cls)`).
    pub fn class_list_remove(&mut self, node_id: DomNodeId, cls: &str) -> bool {
        let tok = cls.trim();
        if tok.is_empty() || node_id >= self.nodes.len() {
            return false;
        }
        let changed = if let DomNodeKind::Element {
            ref mut classes, ..
        } = self.nodes[node_id].kind
        {
            let before = classes.len();
            classes.retain(|c| c != tok);
            classes.len() != before
        } else {
            false
        };
        if changed {
            self.sync_class_attr(node_id);
        }
        changed
    }

    /// Toggles a CSS class token (`el.classList.toggle(cls)`), returning `true` if now present.
    pub fn class_list_toggle(&mut self, node_id: DomNodeId, cls: &str) -> bool {
        if self.class_list_contains(node_id, cls) {
            let _ = self.class_list_remove(node_id, cls);
            false
        } else {
            let _ = self.class_list_add(node_id, cls);
            true
        }
    }

    /// Returns `true` when `cls` is present on `node_id` (`el.classList.contains(cls)`).
    pub fn class_list_contains(&self, node_id: DomNodeId, cls: &str) -> bool {
        let tok = cls.trim();
        if let Some(DomNode {
            kind: DomNodeKind::Element { ref classes, .. },
            ..
        }) = self.nodes.get(node_id)
        {
            classes.iter().any(|c| c == tok)
        } else {
            false
        }
    }

    /// Sets or updates a single inline CSS property (`el.style.setProperty(prop, val)`).
    pub fn set_style_property(&mut self, node_id: DomNodeId, prop: &str, val: &str) -> bool {
        let clean_prop = to_ascii_lower(prop.trim());
        if clean_prop.is_empty() {
            return false;
        }
        let decl = format!("{}: {}", clean_prop, val.trim());
        self.set_inline_style(node_id, &decl)
    }

    /// Serializes the live [`DomDocument`] back to valid HTML5 markup, preserving `<style>`,
    /// `<script>`, `<canvas>`, void elements, attributes, and mutated text/children.
    pub fn serialize_html(&self) -> String {
        let mut out = String::new();
        self.serialize_node(self.root, &mut out);
        out
    }

    fn serialize_node(&self, nid: DomNodeId, out: &mut String) {
        if nid >= self.nodes.len() {
            return;
        }
        match self.nodes[nid].kind {
            DomNodeKind::Document => {
                for &cid in &self.nodes[nid].children {
                    self.serialize_node(cid, out);
                }
            }
            DomNodeKind::Text(ref txt) => {
                let raw_parent = self
                    .nodes[nid]
                    .parent
                    .and_then(|p| self.nodes.get(p))
                    .map(|pn| {
                        matches!(
                            pn.kind,
                            DomNodeKind::Element { ref tag, .. } if is_raw_text_element(tag)
                        )
                    })
                    .unwrap_or(false);
                if raw_parent {
                    out.push_str(txt);
                } else {
                    for ch in txt.chars() {
                        match ch {
                            '&' => out.push_str("&amp;"),
                            '<' => out.push_str("&lt;"),
                            '>' => out.push_str("&gt;"),
                            _ => out.push(ch),
                        }
                    }
                }
            }
            DomNodeKind::Element {
                ref tag,
                ref attrs,
                ..
            } => {
                out.push('<');
                out.push_str(tag);
                for (k, v) in attrs {
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    for ch in v.chars() {
                        match ch {
                            '"' => out.push_str("&quot;"),
                            '&' => out.push_str("&amp;"),
                            _ => out.push(ch),
                        }
                    }
                    out.push('"');
                }
                out.push('>');
                if !is_void_element(tag) {
                    for &cid in &self.nodes[nid].children {
                        self.serialize_node(cid, out);
                    }
                    out.push_str("</");
                    out.push_str(tag);
                    out.push('>');
                }
            }
        }
    }
}

/// Dynamic runtime value in [`NativeSpaRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpaJsVal {
    Undefined,
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Bytes(Vec<u8>),
    Array(Vec<SpaJsVal>),
    Object(Vec<(String, SpaJsVal)>),
    DomElem(DomNodeId),
    DomClassList(DomNodeId),
    DomStyle(DomNodeId),
    CanvasCtx(usize),
    WasmResult(usize),
    WasmInstance(usize),
    WasmExports(usize),
    Function {
        params: Vec<String>,
        body: String,
    },
}

impl SpaJsVal {
    pub fn is_truthy(&self) -> bool {
        match self {
            Self::Undefined | Self::Null => false,
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Str(s) => !s.is_empty(),
            _ => true,
        }
    }

    pub fn to_i64(&self) -> i64 {
        match self {
            Self::Bool(b) => i64::from(*b),
            Self::Int(n) => *n,
            Self::Str(s) => s.trim().parse::<i64>().unwrap_or(0),
            _ => 0,
        }
    }

    pub fn to_js_string(&self) -> String {
        match self {
            Self::Undefined => String::from("undefined"),
            Self::Null => String::from("null"),
            Self::Bool(b) => String::from(if *b { "true" } else { "false" }),
            Self::Int(n) => format!("{}", n),
            Self::Str(s) => s.clone(),
            Self::Array(items) => {
                let mut s = String::new();
                for (i, it) in items.iter().enumerate() {
                    if i > 0 {
                        s.push(',');
                    }
                    s.push_str(&it.to_js_string());
                }
                s
            }
            _ => json_stringify_val(self),
        }
    }
}

fn spa_base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity((input.len() * 3) / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        buf = (buf << 6) | (val as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// Parses a JSON string (`JSON.parse`) into a [`SpaJsVal`] AST value.
pub fn json_parse_val(src: &str) -> Option<SpaJsVal> {
    struct JsonCur<'a> {
        b: &'a [u8],
        p: usize,
    }
    impl<'a> JsonCur<'a> {
        fn ws(&mut self) {
            while self.p < self.b.len() && self.b[self.p].is_ascii_whitespace() {
                self.p += 1;
            }
        }
        fn parse_val(&mut self) -> Option<SpaJsVal> {
            self.ws();
            if self.p >= self.b.len() {
                return None;
            }
            match self.b[self.p] {
                b'n' if self.b[self.p..].starts_with(b"null") => {
                    self.p += 4;
                    Some(SpaJsVal::Null)
                }
                b't' if self.b[self.p..].starts_with(b"true") => {
                    self.p += 4;
                    Some(SpaJsVal::Bool(true))
                }
                b'f' if self.b[self.p..].starts_with(b"false") => {
                    self.p += 5;
                    Some(SpaJsVal::Bool(false))
                }
                b'"' => Some(SpaJsVal::Str(self.parse_str()?)),
                b'[' => {
                    self.p += 1;
                    let mut arr = Vec::new();
                    self.ws();
                    if self.p < self.b.len() && self.b[self.p] == b']' {
                        self.p += 1;
                        return Some(SpaJsVal::Array(arr));
                    }
                    loop {
                        arr.push(self.parse_val()?);
                        self.ws();
                        if self.p >= self.b.len() {
                            return None;
                        }
                        if self.b[self.p] == b']' {
                            self.p += 1;
                            break;
                        }
                        if self.b[self.p] != b',' {
                            return None;
                        }
                        self.p += 1;
                    }
                    Some(SpaJsVal::Array(arr))
                }
                b'{' => {
                    self.p += 1;
                    let mut obj = Vec::new();
                    self.ws();
                    if self.p < self.b.len() && self.b[self.p] == b'}' {
                        self.p += 1;
                        return Some(SpaJsVal::Object(obj));
                    }
                    loop {
                        self.ws();
                        let k = self.parse_str()?;
                        self.ws();
                        if self.p >= self.b.len() || self.b[self.p] != b':' {
                            return None;
                        }
                        self.p += 1;
                        let v = self.parse_val()?;
                        if let Some((_, slot)) = obj.iter_mut().find(|(ek, _)| *ek == k) {
                            *slot = v;
                        } else {
                            obj.push((k, v));
                        }
                        self.ws();
                        if self.p >= self.b.len() {
                            return None;
                        }
                        if self.b[self.p] == b'}' {
                            self.p += 1;
                            break;
                        }
                        if self.b[self.p] != b',' {
                            return None;
                        }
                        self.p += 1;
                    }
                    Some(SpaJsVal::Object(obj))
                }
                b'-' | b'0'..=b'9' => {
                    let s = self.p;
                    if self.b[self.p] == b'-' {
                        self.p += 1;
                    }
                    while self.p < self.b.len() && self.b[self.p].is_ascii_digit() {
                        self.p += 1;
                    }
                    // Consume optional fractional suffix while storing integer portion
                    let int_end = self.p;
                    if self.p < self.b.len() && self.b[self.p] == b'.' {
                        self.p += 1;
                        while self.p < self.b.len() && self.b[self.p].is_ascii_digit() {
                            self.p += 1;
                        }
                    }
                    let txt = core::str::from_utf8(&self.b[s..int_end]).ok()?;
                    Some(SpaJsVal::Int(txt.parse::<i64>().ok()?))
                }
                _ => None,
            }
        }
        fn parse_str(&mut self) -> Option<String> {
            if self.p >= self.b.len() || self.b[self.p] != b'"' {
                return None;
            }
            self.p += 1;
            let mut out = String::new();
            while self.p < self.b.len() {
                let c = self.b[self.p];
                if c == b'"' {
                    self.p += 1;
                    return Some(out);
                }
                if c == b'\\' {
                    self.p += 1;
                    if self.p >= self.b.len() {
                        return None;
                    }
                    match self.b[self.p] {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        other => out.push(other as char),
                    }
                    self.p += 1;
                } else {
                    let ch = core::str::from_utf8(&self.b[self.p..])
                        .ok()?
                        .chars()
                        .next()?;
                    out.push(ch);
                    self.p += ch.len_utf8();
                }
            }
            None
        }
    }

    let mut cur = JsonCur {
        b: src.as_bytes(),
        p: 0,
    };
    let val = cur.parse_val()?;
    cur.ws();
    if cur.p == cur.b.len() {
        Some(val)
    } else {
        None
    }
}

/// Serializes a [`SpaJsVal`] into canonical JSON (`JSON.stringify`).
pub fn json_stringify_val(val: &SpaJsVal) -> String {
    fn push_escaped_json_str(s: &str, out: &mut String) {
        out.push('"');
        for ch in s.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                _ => out.push(ch),
            }
        }
        out.push('"');
    }

    let mut out = String::new();
    match val {
        SpaJsVal::Undefined | SpaJsVal::Null => out.push_str("null"),
        SpaJsVal::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        SpaJsVal::Int(n) => out.push_str(&format!("{}", n)),
        SpaJsVal::Str(s) => push_escaped_json_str(s, &mut out),
        SpaJsVal::Bytes(bytes) => {
            out.push('[');
            for (i, b) in bytes.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&format!("{}", b));
            }
            out.push(']');
        }
        SpaJsVal::Array(items) => {
            out.push('[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&json_stringify_val(it));
            }
            out.push(']');
        }
        SpaJsVal::Object(entries) => {
            out.push('{');
            for (i, (k, v)) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                push_escaped_json_str(k, &mut out);
                out.push(':');
                out.push_str(&json_stringify_val(v));
            }
            out.push('}');
        }
        _ => out.push_str("{}"),
    }
    out
}

#[derive(Clone, Debug)]
struct SpaJsListener {
    node_id: DomNodeId,
    event: String,
    callback: SpaJsVal,
}

/// Non-VT-x in-kernel `<script>` DOM + inline WebAssembly (`crate::user::wasm::WasmModule`)
/// live component runtime (`NativeSpaRuntime`).
pub struct NativeSpaRuntime {
    pub doc: DomDocument,
    pub vars: Vec<(String, SpaJsVal)>,
    pub wasm_modules: Vec<crate::user::wasm::WasmModule>,
    pub named_wasm: Vec<(String, usize)>,
    pub canvases: Vec<(DomNodeId, String, WebGlLiteContext)>,
    pub console_logs: Vec<String>,
    pub mutation_count: usize,
    listeners: Vec<SpaJsListener>,
    raf_queue: Vec<SpaJsVal>,
    step_budget: usize,
}

impl fmt::Debug for NativeSpaRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeSpaRuntime")
            .field("nodes", &self.doc.nodes.len())
            .field("wasm_modules", &self.wasm_modules.len())
            .field("canvases", &self.canvases.len())
            .field("mutation_count", &self.mutation_count)
            .finish()
    }
}

const MAX_SPA_JS_STEPS: usize = 50_000;

impl NativeSpaRuntime {
    /// Creates an unexecuted runtime bound to an existing [`DomDocument`].
    pub fn new(doc: DomDocument) -> Self {
        Self {
            doc,
            vars: Vec::new(),
            wasm_modules: Vec::new(),
            named_wasm: Vec::new(),
            canvases: Vec::new(),
            console_logs: Vec::new(),
            mutation_count: 0,
            listeners: Vec::new(),
            raf_queue: Vec::new(),
            step_budget: MAX_SPA_JS_STEPS,
        }
    }

    /// Parses an HTML5 document, instantiates embedded `<script type="application/wasm">` blocks
    /// via `crate::user::wasm::WasmModule`, and executes all inline `<script>` blocks on the live DOM.
    pub fn from_html(html: &str) -> Self {
        let doc = DomDocument::parse_html(html);
        let mut rt = Self::new(doc);
        rt.run_document_scripts();
        rt
    }

    /// Parses an HTML5 document and executes both external `<script src="...">` subresources
    /// (fetched via `fetcher`, bounded by `max_scripts` and loop-guarded) and inline `<script>`
    /// blocks in document order against the live DOM.
    pub fn from_html_with_external_scripts<F>(
        html: &str,
        max_scripts: usize,
        mut fetcher: F,
    ) -> Self
    where
        F: FnMut(&str) -> Option<String>,
    {
        let doc = DomDocument::parse_html(html);
        let mut rt = Self::new(doc);
        let mut wasm_scripts: Vec<(String, String)> = Vec::new();
        let mut js_scripts: Vec<String> = Vec::new();
        let mut seen_srcs: Vec<String> = Vec::new();
        let mut fetched_count = 0usize;

        for nid in rt.doc.preorder_nodes() {
            if let DomNodeKind::Element {
                ref tag,
                ref id,
                ref attrs,
                ..
            } = rt.doc.nodes[nid].kind
            {
                if tag != "script" {
                    continue;
                }
                let stype = attrs
                    .iter()
                    .find(|(k, _)| k == "type")
                    .map(|(_, v)| to_ascii_lower(v.trim()))
                    .unwrap_or_default();
                let is_js = stype.is_empty()
                    || stype == "text/javascript"
                    || stype == "application/javascript"
                    || stype == "module";
                if let Some((_, raw_src)) = attrs.iter().find(|(k, v)| k == "src" && !v.trim().is_empty()) {
                    let src = raw_src.trim();
                    let low = to_ascii_lower(src);
                    if !is_js
                        || low.starts_with("javascript:")
                        || low.starts_with("data:")
                        || fetched_count >= max_scripts
                        || seen_srcs.iter().any(|s| s == src)
                    {
                        continue;
                    }
                    seen_srcs.push(String::from(src));
                    fetched_count += 1;
                    if let Some(code) = fetcher(src) {
                        if !code.trim().is_empty() {
                            js_scripts.push(code);
                        }
                    }
                    continue;
                }
                let body = rt.doc.text_content(nid);
                if body.trim().is_empty() {
                    continue;
                }
                if stype == "application/wasm" {
                    wasm_scripts.push((id.clone(), body));
                } else if is_js {
                    js_scripts.push(body);
                }
            }
        }

        for (wid, raw_b64) in wasm_scripts {
            if let Some(bytes) = decode_wasm_source_text(&raw_b64) {
                if let Ok(midx) = rt.instantiate_wasm(&bytes) {
                    if !wid.is_empty() {
                        rt.named_wasm.push((wid, midx));
                    }
                }
            }
        }

        for script in js_scripts {
            let _ = rt.eval_script(&script);
        }
        rt
    }

    /// Extracts deduplicated external `<script src="...">` URLs from the document (bounded by `max_count`).
    #[allow(dead_code)]
    pub fn extract_external_script_srcs(&self, max_count: usize) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for nid in self.doc.preorder_nodes() {
            if out.len() >= max_count {
                break;
            }
            if let DomNodeKind::Element {
                ref tag, ref attrs, ..
            } = self.doc.nodes[nid].kind
            {
                if tag != "script" {
                    continue;
                }
                if let Some((_, raw_src)) = attrs.iter().find(|(k, v)| k == "src" && !v.trim().is_empty()) {
                    let src = raw_src.trim();
                    let low = to_ascii_lower(src);
                    if low.starts_with("javascript:") || low.starts_with("data:") {
                        continue;
                    }
                    if !out.iter().any(|s| s == src) {
                        out.push(String::from(src));
                    }
                }
            }
        }
        out
    }

    /// Compiles and stores a raw `\0asm` WebAssembly 1.0 MVP binary module via `crate::user::wasm`.
    pub fn instantiate_wasm(&mut self, wasm_bytes: &[u8]) -> Result<usize, &'static str> {
        let module = crate::user::wasm::WasmModule::parse(wasm_bytes)?;
        let idx = self.wasm_modules.len();
        self.wasm_modules.push(module);
        Ok(idx)
    }

    /// Invokes an exported WebAssembly function on module `module_idx`.
    pub fn invoke_wasm_export(
        &self,
        module_idx: usize,
        export_name: &str,
        args: &[i64],
    ) -> Result<i64, &'static str> {
        let module = self
            .wasm_modules
            .get(module_idx)
            .ok_or("Invalid Wasm module index")?;
        module.invoke(export_name, args)
    }

    /// Returns a rendered `<canvas>` context by element `id`, if one was accessed by script.
    pub fn canvas_context_by_id(&self, elem_id: &str) -> Option<&WebGlLiteContext> {
        self.canvases
            .iter()
            .find(|(_, id, ctx)| id == elem_id && ctx.draw_ops_executed() > 0)
            .map(|(_, _, ctx)| ctx)
    }

    /// Returns the first `<canvas>` context that executed draw calls during `<script>` evaluation.
    pub fn first_rendered_canvas(&self) -> Option<&WebGlLiteContext> {
        self.canvases
            .iter()
            .find(|(_, _, ctx)| ctx.draw_ops_executed() > 0)
            .map(|(_, _, ctx)| ctx)
    }

    fn run_document_scripts(&mut self) {
        let mut wasm_scripts: Vec<(String, String)> = Vec::new();
        let mut js_scripts: Vec<String> = Vec::new();

        for nid in self.doc.preorder_nodes() {
            if let DomNodeKind::Element {
                ref tag,
                ref id,
                ref attrs,
                ..
            } = self.doc.nodes[nid].kind
            {
                if tag != "script" {
                    continue;
                }
                if attrs.iter().any(|(k, v)| k == "src" && !v.trim().is_empty()) {
                    continue;
                }
                let stype = attrs
                    .iter()
                    .find(|(k, _)| k == "type")
                    .map(|(_, v)| to_ascii_lower(v.trim()))
                    .unwrap_or_default();
                let body = self.doc.text_content(nid);
                if body.trim().is_empty() {
                    continue;
                }
                if stype == "application/wasm" {
                    wasm_scripts.push((id.clone(), body));
                } else if stype.is_empty()
                    || stype == "text/javascript"
                    || stype == "application/javascript"
                    || stype == "module"
                {
                    js_scripts.push(body);
                }
            }
        }

        for (wid, raw_b64) in wasm_scripts {
            if let Some(bytes) = decode_wasm_source_text(&raw_b64) {
                if let Ok(midx) = self.instantiate_wasm(&bytes) {
                    if !wid.is_empty() {
                        self.named_wasm.push((wid, midx));
                    }
                }
            }
        }

        for script in js_scripts {
            let _ = self.eval_script(&script);
        }
    }

    /// Evaluates a JavaScript snippet against the live `DomDocument` and Wasm table.
    pub fn eval_script(&mut self, script: &str) -> SpaJsVal {
        self.step_budget = MAX_SPA_JS_STEPS;
        let (val, _) = self.exec_block_source(script);
        val
    }

    /// Dispatches a `"click"` event on `target_id` with DOM parent bubbling, executing both
    /// registered JS `addEventListener('click', ...)` callbacks and native [`DomDocument`] listeners.
    pub fn dispatch_click(&mut self, target_id: DomNodeId) -> usize {
        if target_id >= self.doc.nodes.len() {
            return 0;
        }
        let mut path = Vec::new();
        let mut cur = Some(target_id);
        let mut guard = 0usize;
        while let Some(nid) = cur {
            if nid >= self.doc.nodes.len() || guard >= MAX_LAYOUT_DEPTH {
                break;
            }
            path.push(nid);
            cur = self.doc.nodes[nid].parent;
            guard += 1;
        }

        let mut cbs = Vec::new();
        for &nid in &path {
            for l in &self.listeners {
                if l.node_id == nid && l.event == "click" {
                    cbs.push((nid, l.callback.clone()));
                }
            }
        }

        let mut count = self.doc.dispatch_click_event(target_id);
        for (nid, cb) in cbs {
            let ev = SpaJsVal::Object(vec![
                (String::from("type"), SpaJsVal::Str(String::from("click"))),
                (String::from("target"), SpaJsVal::DomElem(target_id)),
                (String::from("currentTarget"), SpaJsVal::DomElem(nid)),
            ]);
            let _ = self.call_js_function(&cb, &[ev]);
            count += 1;
        }
        count
    }

    /// Dispatches a `"click"` event on the element with `id == elem_id`.
    pub fn dispatch_click_by_id(&mut self, elem_id: &str) -> usize {
        if let Some(nid) = self.doc.query_selector_id(elem_id) {
            self.dispatch_click(nid)
        } else {
            0
        }
    }

    /// Steps one `requestAnimationFrame` tick, invoking all queued frame callbacks with `timestamp_ms`.
    pub fn step_animation_frame(&mut self, timestamp_ms: i64) -> usize {
        let queued = core::mem::take(&mut self.raf_queue);
        let count = queued.len();
        for cb in queued {
            let _ = self.call_js_function(&cb, &[SpaJsVal::Int(timestamp_ms)]);
        }
        count
    }

    fn get_var(&self, name: &str) -> Option<SpaJsVal> {
        self.vars
            .iter()
            .rev()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.clone())
    }

    fn set_var(&mut self, name: &str, val: SpaJsVal, declare_new: bool) {
        if !declare_new {
            if let Some((_, slot)) = self.vars.iter_mut().rev().find(|(k, _)| k == name) {
                *slot = val;
                return;
            }
        }
        if let Some((_, slot)) = self.vars.iter_mut().rev().find(|(k, _)| k == name) {
            *slot = val;
        } else {
            self.vars.push((String::from(name), val));
        }
    }

    fn ensure_canvas_for_node(&mut self, nid: DomNodeId) -> usize {
        if let Some(pos) = self.canvases.iter().position(|(id, _, _)| *id == nid) {
            return pos;
        }
        let w = self
            .doc
            .get_attribute(nid, "width")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(240)
            .clamp(16, 512);
        let h = self
            .doc
            .get_attribute(nid, "height")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or(120)
            .clamp(16, 512);
        let el_id = self.doc.get_attribute(nid, "id").unwrap_or_default();
        let idx = self.canvases.len();
        self.canvases.push((nid, el_id, WebGlLiteContext::new(w, h)));
        idx
    }

    fn call_js_function(&mut self, func: &SpaJsVal, args: &[SpaJsVal]) -> SpaJsVal {
        let SpaJsVal::Function { ref params, ref body } = func else {
            return SpaJsVal::Undefined;
        };
        if self.step_budget == 0 {
            return SpaJsVal::Undefined;
        }
        let saved_len = self.vars.len();
        for (i, p) in params.iter().enumerate() {
            let v = args.get(i).cloned().unwrap_or(SpaJsVal::Undefined);
            self.vars.push((p.clone(), v));
        }
        let trimmed = body.trim();
        let res = if trimmed.starts_with('{') && trimmed.ends_with('}') {
            self.exec_block_source(&trimmed[1..trimmed.len() - 1]).0
        } else {
            self.eval_expr_str(trimmed)
        };
        self.vars.truncate(saved_len);
        res
    }

    fn exec_block_source(&mut self, src: &str) -> (SpaJsVal, bool) {
        let stmts = split_js_statements(src);
        let mut last = SpaJsVal::Undefined;
        for raw_stmt in stmts {
            if self.step_budget == 0 {
                break;
            }
            self.step_budget -= 1;
            let stmt = strip_js_comments(&raw_stmt);
            let s = stmt.trim();
            if s.is_empty() {
                continue;
            }
            if s.starts_with('{') && s.ends_with('}') {
                let (v, ret) = self.exec_block_source(&s[1..s.len() - 1]);
                if ret {
                    return (v, true);
                }
                last = v;
                continue;
            }
            if let Some(rest) = strip_js_keyword(s, "return") {
                let val = if rest.trim().is_empty() {
                    SpaJsVal::Undefined
                } else {
                    self.eval_expr_str(rest.trim())
                };
                return (val, true);
            }
            if let Some(rest) = strip_js_keyword(s, "function") {
                let rest = rest.trim();
                if let Some(lp) = rest.find('(') {
                    let fname = rest[..lp].trim();
                    if let Some((rp, body_src)) = extract_paren_and_brace(rest, lp) {
                        let params = parse_param_names(&rest[lp + 1..rp]);
                        let fn_val = SpaJsVal::Function {
                            params,
                            body: body_src,
                        };
                        if !fname.is_empty() {
                            self.set_var(fname, fn_val, true);
                        }
                        continue;
                    }
                }
            }
            if strip_js_keyword(s, "if").is_some() {
                if let Some((v, ret)) = self.exec_if_stmt(s) {
                    if ret {
                        return (v, true);
                    }
                    last = v;
                    continue;
                }
            }
            if strip_js_keyword(s, "while").is_some() {
                if let Some((v, ret)) = self.exec_while_stmt(s) {
                    if ret {
                        return (v, true);
                    }
                    last = v;
                    continue;
                }
            }
            if let Some(decl_rest) = strip_js_keyword(s, "const")
                .or_else(|| strip_js_keyword(s, "let"))
                .or_else(|| strip_js_keyword(s, "var"))
            {
                let decl = decl_rest.trim();
                if let Some(eq_idx) = find_top_level_assign(decl) {
                    let name = decl[..eq_idx].trim();
                    let rhs_src = decl[eq_idx + 1..].trim();
                    let val = self.eval_expr_str(rhs_src);
                    self.set_var(name, val, true);
                } else if !decl.is_empty() {
                    self.set_var(decl, SpaJsVal::Undefined, true);
                }
                continue;
            }
            if let Some(eq_idx) = find_top_level_assign(s) {
                let lhs = s[..eq_idx].trim();
                let rhs = s[eq_idx + 1..].trim();
                let val = self.eval_expr_str(rhs);
                self.assign_lhs(lhs, val.clone());
                last = val;
                continue;
            }
            last = self.eval_expr_str(s);
        }
        (last, false)
    }

    fn exec_if_stmt(&mut self, s: &str) -> Option<(SpaJsVal, bool)> {
        let lp = s.find('(')?;
        let rp = find_matching_delim(s.as_bytes(), lp, b'(', b')')?;
        let cond_src = &s[lp + 1..rp];
        let after_cond = s[rp + 1..].trim();
        let (then_src, rest_after_then) = take_stmt_or_block(after_cond)?;
        let cond = self.eval_expr_str(cond_src).is_truthy();
        if cond {
            let inner = unwrap_braces(&then_src);
            return Some(self.exec_block_source(inner));
        }
        let rem = rest_after_then.trim();
        if let Some(else_rest) = strip_js_keyword(rem, "else") {
            let (else_src, _) = take_stmt_or_block(else_rest.trim())?;
            let inner = unwrap_braces(&else_src);
            return Some(self.exec_block_source(inner));
        }
        Some((SpaJsVal::Undefined, false))
    }

    fn exec_while_stmt(&mut self, s: &str) -> Option<(SpaJsVal, bool)> {
        let lp = s.find('(')?;
        let rp = find_matching_delim(s.as_bytes(), lp, b'(', b')')?;
        let cond_src = &s[lp + 1..rp];
        let (body_src, _) = take_stmt_or_block(s[rp + 1..].trim())?;
        let inner = unwrap_braces(&body_src);
        let mut last = SpaJsVal::Undefined;
        let mut guard = 0usize;
        while self.step_budget > 0 && guard < 1024 && self.eval_expr_str(cond_src).is_truthy() {
            let (v, ret) = self.exec_block_source(inner);
            if ret {
                return Some((v, true));
            }
            last = v;
            guard += 1;
        }
        Some((last, false))
    }

    fn assign_lhs(&mut self, lhs: &str, val: SpaJsVal) {
        if let Some(dot) = rfind_top_level_dot(lhs) {
            let recv_src = lhs[..dot].trim();
            let prop = lhs[dot + 1..].trim();
            let recv = self.eval_expr_str(recv_src);
            match recv {
                SpaJsVal::DomElem(nid) => {
                    match prop {
                        "textContent" | "innerText" | "innerHTML" => {
                            if self.doc.set_text_content(nid, &val.to_js_string()) {
                                self.mutation_count += 1;
                            }
                        }
                        "id" | "className" => {
                            let attr = if prop == "className" { "class" } else { "id" };
                            if self.doc.set_attribute(nid, attr, &val.to_js_string()) {
                                self.mutation_count += 1;
                            }
                        }
                        _ => {
                            if self.doc.set_attribute(nid, prop, &val.to_js_string()) {
                                self.mutation_count += 1;
                            }
                        }
                    }
                }
                SpaJsVal::DomStyle(nid) => {
                    let css_prop = camel_to_kebab(prop);
                    if self.doc.set_style_property(nid, &css_prop, &val.to_js_string()) {
                        self.mutation_count += 1;
                    }
                }
                SpaJsVal::CanvasCtx(cidx) => {
                    if prop == "fillStyle" {
                        if let Some(Some(argb)) = parse_css_color(&val.to_js_string()) {
                            if let Some((_, _, ref mut ctx)) = self.canvases.get_mut(cidx) {
                                ctx.fill_style_2d = [
                                    ((argb >> 16) & 0xFF) as u8,
                                    ((argb >> 8) & 0xFF) as u8,
                                    (argb & 0xFF) as u8,
                                    ((argb >> 24) & 0xFF) as u8,
                                ];
                            }
                        }
                    }
                }
                SpaJsVal::Object(mut entries) => {
                    if let Some((_, slot)) = entries.iter_mut().find(|(k, _)| k == prop) {
                        *slot = val;
                    } else {
                        entries.push((String::from(prop), val));
                    }
                    self.set_var(recv_src, SpaJsVal::Object(entries), false);
                }
                _ => {}
            }
            return;
        }
        self.set_var(lhs, val, false);
    }

    fn eval_expr_str(&mut self, raw: &str) -> SpaJsVal {
        let mut s = raw.trim();
        while s.ends_with(';') {
            s = s[..s.len() - 1].trim();
        }
        if s.is_empty() {
            return SpaJsVal::Undefined;
        }
        if let Some(rest) = strip_js_keyword(s, "await") {
            return self.eval_expr_str(rest);
        }
        if let Some(rest) = strip_js_keyword(s, "new") {
            return self.eval_expr_str(rest);
        }

        // Arrow function: (a, b) => ... or x => ...
        if let Some((params, body)) = try_parse_arrow_fn(s) {
            return SpaJsVal::Function { params, body };
        }
        // Anonymous function expression: function(a, b) { ... }
        if let Some(rest) = strip_js_keyword(s, "function") {
            let rest = rest.trim();
            if let Some(lp) = rest.find('(') {
                if let Some((rp, body)) = extract_paren_and_brace(rest, lp) {
                    let params = parse_param_names(&rest[lp + 1..rp]);
                    return SpaJsVal::Function { params, body };
                }
            }
        }

        // Binary operators in precedence order (lowest to highest)
        if let Some((l, r)) = split_top_level_binop(s, "||") {
            let lv = self.eval_expr_str(l);
            return if lv.is_truthy() {
                lv
            } else {
                self.eval_expr_str(r)
            };
        }
        if let Some((l, r)) = split_top_level_binop(s, "&&") {
            let lv = self.eval_expr_str(l);
            return if !lv.is_truthy() {
                lv
            } else {
                self.eval_expr_str(r)
            };
        }
        for op in ["===", "!==", "==", "!=", "<=", ">=", "<", ">"] {
            if let Some((l, r)) = split_top_level_binop(s, op) {
                let lv = self.eval_expr_str(l);
                let rv = self.eval_expr_str(r);
                let res = match op {
                    "===" | "==" => lv == rv,
                    "!==" | "!=" => lv != rv,
                    "<=" => lv.to_i64() <= rv.to_i64(),
                    ">=" => lv.to_i64() >= rv.to_i64(),
                    "<" => lv.to_i64() < rv.to_i64(),
                    ">" => lv.to_i64() > rv.to_i64(),
                    _ => false,
                };
                return SpaJsVal::Bool(res);
            }
        }
        if let Some((l, op, r)) = split_top_level_add_sub(s) {
            let lv = self.eval_expr_str(l);
            let rv = self.eval_expr_str(r);
            if op == b'+' {
                if matches!(lv, SpaJsVal::Str(_)) || matches!(rv, SpaJsVal::Str(_)) {
                    let mut cat = lv.to_js_string();
                    cat.push_str(&rv.to_js_string());
                    return SpaJsVal::Str(cat);
                }
                return SpaJsVal::Int(lv.to_i64().wrapping_add(rv.to_i64()));
            } else {
                return SpaJsVal::Int(lv.to_i64().wrapping_sub(rv.to_i64()));
            }
        }
        if let Some((l, op, r)) = split_top_level_mul_div(s) {
            let lv = self.eval_expr_str(l).to_i64();
            let rv = self.eval_expr_str(r).to_i64();
            let v = match op {
                b'*' => lv.wrapping_mul(rv),
                b'/' => if rv == 0 { 0 } else { lv.wrapping_div(rv) },
                b'%' => if rv == 0 { 0 } else { lv.wrapping_rem(rv) },
                _ => 0,
            };
            return SpaJsVal::Int(v);
        }

        if let Some(inner) = s.strip_prefix('!') {
            return SpaJsVal::Bool(!self.eval_expr_str(inner).is_truthy());
        }
        if let Some(inner) = s.strip_prefix('-') {
            if !inner.trim().is_empty() && !inner.trim().as_bytes()[0].is_ascii_digit() {
                return SpaJsVal::Int(-self.eval_expr_str(inner).to_i64());
            }
        }

        self.eval_postfix_chain(s)
    }

    fn eval_postfix_chain(&mut self, s: &str) -> SpaJsVal {
        let bytes = s.as_bytes();
        // Identify primary base token / literal / parenthesized group
        let (mut val, mut pos) = if bytes[0] == b'(' {
            if let Some(rp) = find_matching_delim(bytes, 0, b'(', b')') {
                (self.eval_expr_str(&s[1..rp]), rp + 1)
            } else {
                return SpaJsVal::Undefined;
            }
        } else if bytes[0] == b'"' || bytes[0] == b'\'' || bytes[0] == b'`' {
            if let Some((lit, next)) = parse_js_string_literal(s, 0) {
                (SpaJsVal::Str(lit), next)
            } else {
                return SpaJsVal::Undefined;
            }
        } else if bytes[0] == b'[' {
            if let Some(rb) = find_matching_delim(bytes, 0, b'[', b']') {
                let items = split_top_level_commas(&s[1..rb])
                    .into_iter()
                    .filter(|p| !p.trim().is_empty())
                    .map(|p| self.eval_expr_str(&p))
                    .collect();
                (SpaJsVal::Array(items), rb + 1)
            } else {
                return SpaJsVal::Undefined;
            }
        } else if bytes[0] == b'{' {
            if let Some(rb) = find_matching_delim(bytes, 0, b'{', b'}') {
                let mut entries = Vec::new();
                for pair in split_top_level_commas(&s[1..rb]) {
                    let p = pair.trim();
                    if p.is_empty() {
                        continue;
                    }
                    if let Some(colon) = find_top_level_char(p, b':') {
                        let k_raw = p[..colon].trim();
                        let k = if (k_raw.starts_with('"') && k_raw.ends_with('"'))
                            || (k_raw.starts_with('\'') && k_raw.ends_with('\''))
                        {
                            String::from(&k_raw[1..k_raw.len() - 1])
                        } else {
                            String::from(k_raw)
                        };
                        let v = self.eval_expr_str(&p[colon + 1..]);
                        entries.push((k, v));
                    }
                }
                (SpaJsVal::Object(entries), rb + 1)
            } else {
                return SpaJsVal::Undefined;
            }
        } else {
            let mut end = 0usize;
            if bytes[0] == b'-' {
                end += 1;
            }
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b'$')
            {
                end += 1;
            }
            let ident = &s[..end];
            let primary = self.eval_ident(ident);
            (primary, end)
        };

        // Process chained `.prop`, `.method(args)`, `[idx]`, and `(args)` calls
        while pos < bytes.len() {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            if bytes[pos] == b'.' {
                pos += 1;
                while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                    pos += 1;
                }
                let mstart = pos;
                while pos < bytes.len()
                    && (bytes[pos].is_ascii_alphanumeric()
                        || bytes[pos] == b'_'
                        || bytes[pos] == b'$')
                {
                    pos += 1;
                }
                let member = &s[mstart..pos];
                let mut ws_pos = pos;
                while ws_pos < bytes.len() && bytes[ws_pos].is_ascii_whitespace() {
                    ws_pos += 1;
                }
                if ws_pos < bytes.len() && bytes[ws_pos] == b'(' {
                    let Some(rp) = find_matching_delim(bytes, ws_pos, b'(', b')') else {
                        break;
                    };
                    let args: Vec<SpaJsVal> = split_top_level_commas(&s[ws_pos + 1..rp])
                        .into_iter()
                        .filter(|a| !a.trim().is_empty())
                        .map(|a| self.eval_expr_str(&a))
                        .collect();
                    val = self.invoke_member_method(val, member, &args);
                    pos = rp + 1;
                } else {
                    val = self.read_member_prop(val, member);
                }
            } else if bytes[pos] == b'[' {
                let Some(rb) = find_matching_delim(bytes, pos, b'[', b']') else {
                    break;
                };
                let key_val = self.eval_expr_str(&s[pos + 1..rb]);
                val = match (&val, &key_val) {
                    (SpaJsVal::Array(items), SpaJsVal::Int(i)) if *i >= 0 => items
                        .get(*i as usize)
                        .cloned()
                        .unwrap_or(SpaJsVal::Undefined),
                    (SpaJsVal::Bytes(bs), SpaJsVal::Int(i)) if *i >= 0 => bs
                        .get(*i as usize)
                        .map(|&b| SpaJsVal::Int(b as i64))
                        .unwrap_or(SpaJsVal::Undefined),
                    (SpaJsVal::Object(entries), _) => {
                        let k = key_val.to_js_string();
                        entries
                            .iter()
                            .find(|(ek, _)| *ek == k)
                            .map(|(_, ev)| ev.clone())
                            .unwrap_or(SpaJsVal::Undefined)
                    }
                    _ => SpaJsVal::Undefined,
                };
                pos = rb + 1;
            } else if bytes[pos] == b'(' {
                let Some(rp) = find_matching_delim(bytes, pos, b'(', b')') else {
                    break;
                };
                let args: Vec<SpaJsVal> = split_top_level_commas(&s[pos + 1..rp])
                    .into_iter()
                    .filter(|a| !a.trim().is_empty())
                    .map(|a| self.eval_expr_str(&a))
                    .collect();
                val = self.invoke_free_callable(val, &args);
                pos = rp + 1;
            } else {
                break;
            }
        }
        val
    }

    fn eval_ident(&self, ident: &str) -> SpaJsVal {
        match ident {
            "" | "undefined" => SpaJsVal::Undefined,
            "null" => SpaJsVal::Null,
            "true" => SpaJsVal::Bool(true),
            "false" => SpaJsVal::Bool(false),
            "document" => SpaJsVal::Str(String::from("__builtin:document")),
            "WebAssembly" => SpaJsVal::Str(String::from("__builtin:WebAssembly")),
            "JSON" => SpaJsVal::Str(String::from("__builtin:JSON")),
            "console" => SpaJsVal::Str(String::from("__builtin:console")),
            "Uint8Array" => SpaJsVal::Str(String::from("__builtin:Uint8Array")),
            "requestAnimationFrame" => SpaJsVal::Str(String::from("__builtin:rAF")),
            "atob" => SpaJsVal::Str(String::from("__builtin:atob")),
            "btoa" => SpaJsVal::Str(String::from("__builtin:btoa")),
            _ => {
                if let Some(hex) = ident.strip_prefix("0x").or_else(|| ident.strip_prefix("0X")) {
                    if let Ok(n) = i64::from_str_radix(hex, 16) {
                        return SpaJsVal::Int(n);
                    }
                }
                if let Ok(n) = ident.parse::<i64>() {
                    return SpaJsVal::Int(n);
                }
                self.get_var(ident).unwrap_or(SpaJsVal::Undefined)
            }
        }
    }

    fn invoke_free_callable(&mut self, callee: SpaJsVal, args: &[SpaJsVal]) -> SpaJsVal {
        match callee {
            SpaJsVal::Str(ref tag) if tag == "__builtin:rAF" => {
                if let Some(cb) = args.first() {
                    self.raf_queue.push(cb.clone());
                }
                SpaJsVal::Int(self.raf_queue.len() as i64)
            }
            SpaJsVal::Str(ref tag) if tag == "__builtin:Uint8Array" => {
                SpaJsVal::Bytes(extract_wasm_bytes_from_val(args.first()).unwrap_or_default())
            }
            SpaJsVal::Str(ref tag) if tag == "__builtin:atob" => {
                let s = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                SpaJsVal::Bytes(spa_base64_decode(&s).unwrap_or_default())
            }
            SpaJsVal::Str(ref tag) if tag == "__builtin:btoa" => {
                let s = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                SpaJsVal::Str(ws_base64_encode(s.as_bytes()))
            }
            SpaJsVal::Function { .. } => self.call_js_function(&callee, args),
            _ => SpaJsVal::Undefined,
        }
    }

    fn read_member_prop(&mut self, recv: SpaJsVal, prop: &str) -> SpaJsVal {
        match recv {
            SpaJsVal::Str(ref tag) if tag == "__builtin:document" => {
                if prop == "body" {
                    let nid = self
                        .doc
                        .query_selector("body")
                        .or_else(|| self.doc.nodes[self.doc.root].children.first().copied())
                        .unwrap_or(self.doc.root);
                    SpaJsVal::DomElem(nid)
                } else {
                    SpaJsVal::Undefined
                }
            }
            SpaJsVal::DomElem(nid) => match prop {
                "textContent" | "innerText" => SpaJsVal::Str(self.doc.text_content(nid)),
                "id" => SpaJsVal::Str(self.doc.get_attribute(nid, "id").unwrap_or_default()),
                "className" => {
                    SpaJsVal::Str(self.doc.get_attribute(nid, "class").unwrap_or_default())
                }
                "classList" => SpaJsVal::DomClassList(nid),
                "style" => SpaJsVal::DomStyle(nid),
                _ => self
                    .doc
                    .get_attribute(nid, prop)
                    .map(SpaJsVal::Str)
                    .unwrap_or(SpaJsVal::Null),
            },
            SpaJsVal::WasmResult(midx) => match prop {
                "instance" => SpaJsVal::WasmInstance(midx),
                "exports" => SpaJsVal::WasmExports(midx),
                _ => SpaJsVal::Undefined,
            },
            SpaJsVal::WasmInstance(midx) => {
                if prop == "exports" {
                    SpaJsVal::WasmExports(midx)
                } else {
                    SpaJsVal::Undefined
                }
            }
            SpaJsVal::Array(ref items) if prop == "length" => SpaJsVal::Int(items.len() as i64),
            SpaJsVal::Bytes(ref bs) if prop == "length" => SpaJsVal::Int(bs.len() as i64),
            SpaJsVal::Str(ref s) if prop == "length" => SpaJsVal::Int(s.chars().count() as i64),
            SpaJsVal::Object(ref entries) => entries
                .iter()
                .find(|(k, _)| k == prop)
                .map(|(_, v)| v.clone())
                .unwrap_or(SpaJsVal::Undefined),
            _ => SpaJsVal::Undefined,
        }
    }

    fn invoke_member_method(
        &mut self,
        recv: SpaJsVal,
        method: &str,
        args: &[SpaJsVal],
    ) -> SpaJsVal {
        match recv {
            SpaJsVal::Str(ref tag) if tag == "__builtin:document" => match method {
                "getElementById" => {
                    let id = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    self.doc
                        .get_element_by_id(&id)
                        .map(SpaJsVal::DomElem)
                        .unwrap_or(SpaJsVal::Null)
                }
                "querySelector" => {
                    let sel = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    self.doc
                        .query_selector(&sel)
                        .map(SpaJsVal::DomElem)
                        .unwrap_or(SpaJsVal::Null)
                }
                "createElement" => {
                    let t = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    let nid = self.doc.create_element(&t);
                    self.mutation_count += 1;
                    SpaJsVal::DomElem(nid)
                }
                _ => SpaJsVal::Undefined,
            },
            SpaJsVal::Str(ref tag) if tag == "__builtin:JSON" => match method {
                "parse" => {
                    let s = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    json_parse_val(&s).unwrap_or(SpaJsVal::Null)
                }
                "stringify" => {
                    let v = args.first().cloned().unwrap_or(SpaJsVal::Null);
                    SpaJsVal::Str(json_stringify_val(&v))
                }
                _ => SpaJsVal::Undefined,
            },
            SpaJsVal::Str(ref tag) if tag == "__builtin:console" => {
                if method == "log" || method == "info" {
                    let mut line = String::new();
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            line.push(' ');
                        }
                        line.push_str(&a.to_js_string());
                    }
                    self.console_logs.push(line);
                }
                SpaJsVal::Undefined
            }
            SpaJsVal::Str(ref tag) if tag == "__builtin:Uint8Array" && method == "from" => {
                SpaJsVal::Bytes(extract_wasm_bytes_from_val(args.first()).unwrap_or_default())
            }
            SpaJsVal::Str(ref tag) if tag == "__builtin:WebAssembly" => {
                if method == "instantiate" {
                    if let Some(first) = args.first() {
                        if let SpaJsVal::DomElem(nid) = first {
                            let id_attr = self.doc.get_attribute(*nid, "id").unwrap_or_default();
                            if let Some((_, midx)) =
                                self.named_wasm.iter().find(|(k, _)| *k == id_attr)
                            {
                                return SpaJsVal::WasmResult(*midx);
                            }
                            let raw_txt = self.doc.text_content(*nid);
                            if let Some(bytes) = decode_wasm_source_text(&raw_txt) {
                                if let Ok(midx) = self.instantiate_wasm(&bytes) {
                                    return SpaJsVal::WasmResult(midx);
                                }
                            }
                        } else if let SpaJsVal::Str(ref id_or_b64) = first {
                            if let Some((_, midx)) =
                                self.named_wasm.iter().find(|(k, _)| k == id_or_b64)
                            {
                                return SpaJsVal::WasmResult(*midx);
                            }
                        }
                        if let Some(bytes) = extract_wasm_bytes_from_val(Some(first)) {
                            if let Ok(midx) = self.instantiate_wasm(&bytes) {
                                return SpaJsVal::WasmResult(midx);
                            }
                        }
                    }
                    SpaJsVal::Null
                } else {
                    SpaJsVal::Undefined
                }
            }
            SpaJsVal::WasmResult(midx) if method == "then" => {
                if let Some(cb) = args.first() {
                    let out = self.call_js_function(cb, &[SpaJsVal::WasmResult(midx)]);
                    return out;
                }
                SpaJsVal::WasmResult(midx)
            }
            SpaJsVal::WasmExports(midx) => {
                let i_args: Vec<i64> = args.iter().map(SpaJsVal::to_i64).collect();
                match self.invoke_wasm_export(midx, method, &i_args) {
                    Ok(res) => SpaJsVal::Int(res),
                    Err(_) => SpaJsVal::Null,
                }
            }
            SpaJsVal::DomElem(nid) => match method {
                "setAttribute" => {
                    let k = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    let v = args.get(1).map(SpaJsVal::to_js_string).unwrap_or_default();
                    if self.doc.set_attribute(nid, &k, &v) {
                        self.mutation_count += 1;
                    }
                    SpaJsVal::Undefined
                }
                "getAttribute" => {
                    let k = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    self.doc
                        .get_attribute(nid, &k)
                        .map(SpaJsVal::Str)
                        .unwrap_or(SpaJsVal::Null)
                }
                "appendChild" => {
                    if let Some(SpaJsVal::DomElem(cid)) = args.first() {
                        if self.doc.append_child(nid, *cid) {
                            self.mutation_count += 1;
                        }
                        return SpaJsVal::DomElem(*cid);
                    }
                    SpaJsVal::Null
                }
                "addEventListener" => {
                    let ev = to_ascii_lower(
                        &args.first().map(SpaJsVal::to_js_string).unwrap_or_default(),
                    );
                    if let Some(cb) = args.get(1) {
                        if !ev.is_empty() {
                            self.listeners.push(SpaJsListener {
                                node_id: nid,
                                event: ev,
                                callback: cb.clone(),
                            });
                        }
                    }
                    SpaJsVal::Undefined
                }
                "getContext" => {
                    let kind = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    let low = to_ascii_lower(kind.trim());
                    if matches!(
                        low.as_str(),
                        "webgl" | "webgl2" | "experimental-webgl" | "2d"
                    ) {
                        let cidx = self.ensure_canvas_for_node(nid);
                        SpaJsVal::CanvasCtx(cidx)
                    } else {
                        SpaJsVal::Null
                    }
                }
                _ => SpaJsVal::Undefined,
            },
            SpaJsVal::DomClassList(nid) => match method {
                "add" => {
                    for a in args {
                        if self.doc.class_list_add(nid, &a.to_js_string()) {
                            self.mutation_count += 1;
                        }
                    }
                    SpaJsVal::Undefined
                }
                "remove" => {
                    for a in args {
                        if self.doc.class_list_remove(nid, &a.to_js_string()) {
                            self.mutation_count += 1;
                        }
                    }
                    SpaJsVal::Undefined
                }
                "toggle" => {
                    let cls = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    let active = self.doc.class_list_toggle(nid, &cls);
                    self.mutation_count += 1;
                    SpaJsVal::Bool(active)
                }
                "contains" => {
                    let cls = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    SpaJsVal::Bool(self.doc.class_list_contains(nid, &cls))
                }
                _ => SpaJsVal::Undefined,
            },
            SpaJsVal::DomStyle(nid) => {
                if method == "setProperty" {
                    let p = args.first().map(SpaJsVal::to_js_string).unwrap_or_default();
                    let v = args.get(1).map(SpaJsVal::to_js_string).unwrap_or_default();
                    if self.doc.set_style_property(nid, &p, &v) {
                        self.mutation_count += 1;
                    }
                }
                SpaJsVal::Undefined
            }
            SpaJsVal::CanvasCtx(cidx) => {
                if let Some((_, _, ref mut ctx)) = self.canvases.get_mut(cidx) {
                    match method {
                        "fillRect" => {
                            let x = args.first().map(SpaJsVal::to_i64).unwrap_or(0) as i32;
                            let y = args.get(1).map(SpaJsVal::to_i64).unwrap_or(0) as i32;
                            let w = args.get(2).map(SpaJsVal::to_i64).unwrap_or(0) as i32;
                            let h = args.get(3).map(SpaJsVal::to_i64).unwrap_or(0) as i32;
                            let col = ctx.fill_style_2d;
                            ctx.fill_rect_2d(x, y, w, h, col);
                        }
                        "clearRect" => {
                            let x = args.first().map(SpaJsVal::to_i64).unwrap_or(0) as i32;
                            let y = args.get(1).map(SpaJsVal::to_i64).unwrap_or(0) as i32;
                            let w = args.get(2).map(SpaJsVal::to_i64).unwrap_or(0) as i32;
                            let h = args.get(3).map(SpaJsVal::to_i64).unwrap_or(0) as i32;
                            ctx.fill_rect_2d(x, y, w, h, [16, 20, 32, 255]);
                        }
                        "renderPreset" | "drawPresetCube" => {
                            let spec = args
                                .first()
                                .map(SpaJsVal::to_js_string)
                                .unwrap_or_else(|| String::from("cube"));
                            let frags = ctx.render_preset_scene(&spec);
                            return SpaJsVal::Int(frags as i64);
                        }
                        _ => {}
                    }
                }
                SpaJsVal::Undefined
            }
            _ => SpaJsVal::Undefined,
        }
    }
}

fn decode_wasm_source_text(raw: &str) -> Option<Vec<u8>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(bytes) = spa_base64_decode(trimmed) {
        if bytes.len() >= 8 && &bytes[0..4] == b"\0asm" {
            return Some(bytes);
        }
    }
    // Fallback: whitespace/comma separated hex or decimal byte list
    let mut bytes = Vec::new();
    for tok in trimmed.split(|c: char| c == ',' || c.is_ascii_whitespace() || c == '[' || c == ']')
    {
        if tok.is_empty() {
            continue;
        }
        let b = if let Some(h) = tok.strip_prefix("0x").or_else(|| tok.strip_prefix("0X")) {
            u8::from_str_radix(h, 16).ok()?
        } else {
            tok.parse::<u8>().ok()?
        };
        bytes.push(b);
    }
    if bytes.len() >= 8 && &bytes[0..4] == b"\0asm" {
        Some(bytes)
    } else {
        None
    }
}

fn extract_wasm_bytes_from_val(val: Option<&SpaJsVal>) -> Option<Vec<u8>> {
    match val? {
        SpaJsVal::Bytes(b) => Some(b.clone()),
        SpaJsVal::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for it in items {
                out.push((it.to_i64() & 0xFF) as u8);
            }
            Some(out)
        }
        SpaJsVal::Str(s) => decode_wasm_source_text(s),
        _ => None,
    }
}

fn camel_to_kebab(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn strip_js_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            quote = b;
            let ch = src[i..].chars().next().unwrap_or(' ');
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = src[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn split_js_statements(src: &str) -> Vec<String> {
    let cleaned = strip_js_comments(src);
    let bytes = cleaned.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => {
                c_depth = c_depth.saturating_sub(1);
                if p_depth == 0 && b_depth == 0 && c_depth == 0 {
                    // Check if followed by `else`
                    let mut look = i + 1;
                    while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                        look += 1;
                    }
                    let is_else = strip_js_keyword(&cleaned[look..], "else").is_some();
                    let is_obj_rhs = cleaned[start..=i].contains('=');
                    if !is_else && !is_obj_rhs {
                        let seg = cleaned[start..=i].trim();
                        if !seg.is_empty() {
                            out.push(String::from(seg));
                        }
                        start = i + 1;
                    }
                }
            }
            b';' if p_depth == 0 && b_depth == 0 && c_depth == 0 => {
                let seg = cleaned[start..i].trim();
                if !seg.is_empty() {
                    out.push(String::from(seg));
                }
                start = i + 1;
            }
            b'\n' if p_depth == 0 && b_depth == 0 && c_depth == 0 => {
                let seg = cleaned[start..i].trim();
                let continues = seg.ends_with('.')
                    || seg.ends_with('+')
                    || seg.ends_with('=')
                    || seg.ends_with(',');
                let mut look = i + 1;
                while look < bytes.len() && (bytes[look] == b' ' || bytes[look] == b'\t' || bytes[look] == b'\r') {
                    look += 1;
                }
                let next_chain = look < bytes.len() && bytes[look] == b'.';
                if !seg.is_empty() && !continues && !next_chain {
                    out.push(String::from(seg));
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if start < cleaned.len() {
        let tail = cleaned[start..].trim();
        if !tail.is_empty() {
            out.push(String::from(tail));
        }
    }
    out
}

fn strip_js_keyword<'a>(s: &'a str, kw: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(kw)?;
    if rest.is_empty() {
        return Some(rest);
    }
    let first = rest.as_bytes()[0];
    if first.is_ascii_alphanumeric() || first == b'_' || first == b'$' {
        None
    } else {
        Some(rest)
    }
}

fn find_matching_delim(bytes: &[u8], open_idx: usize, open_ch: u8, close_ch: u8) -> Option<usize> {
    let mut depth = 0usize;
    let mut quote = 0u8;
    let mut i = open_idx;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' || b == b'`' {
            quote = b;
        } else if b == open_ch {
            depth += 1;
        } else if b == close_ch {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

fn extract_paren_and_brace(s: &str, lp: usize) -> Option<(usize, String)> {
    let bytes = s.as_bytes();
    let rp = find_matching_delim(bytes, lp, b'(', b')')?;
    let mut lb = rp + 1;
    while lb < bytes.len() && bytes[lb].is_ascii_whitespace() {
        lb += 1;
    }
    if lb >= bytes.len() || bytes[lb] != b'{' {
        return None;
    }
    let rb = find_matching_delim(bytes, lb, b'{', b'}')?;
    Some((rp, String::from(&s[lb..=rb])))
}

fn take_stmt_or_block(s: &str) -> Option<(String, &str)> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes[0] == b'{' {
        let rb = find_matching_delim(bytes, 0, b'{', b'}')?;
        return Some((String::from(&s[..=rb]), &s[rb + 1..]));
    }
    if let Some(semi) = find_top_level_char(s, b';') {
        Some((String::from(&s[..semi]), &s[semi + 1..]))
    } else {
        Some((String::from(s), ""))
    }
}

fn unwrap_braces(s: &str) -> &str {
    let t = s.trim();
    if t.starts_with('{') && t.ends_with('}') {
        &t[1..t.len() - 1]
    } else {
        t
    }
}

fn parse_param_names(src: &str) -> Vec<String> {
    src.split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect()
}

fn try_parse_arrow_fn(s: &str) -> Option<(Vec<String>, String)> {
    let bytes = s.as_bytes();
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;
    let mut arrow_pos = None;
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => c_depth = c_depth.saturating_sub(1),
            b'=' if bytes[i + 1] == b'>' && p_depth == 0 && b_depth == 0 && c_depth == 0 => {
                arrow_pos = Some(i);
                break;
            }
            _ => {}
        }
        i += 1;
    }
    let idx = arrow_pos?;
    let head = s[..idx].trim();
    let body = String::from(s[idx + 2..].trim());
    let params = if head.starts_with('(') && head.ends_with(')') {
        parse_param_names(&head[1..head.len() - 1])
    } else if !head.is_empty()
        && head
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'$')
    {
        vec![String::from(head)]
    } else {
        return None;
    };
    Some((params, body))
}

fn find_top_level_assign(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => c_depth = c_depth.saturating_sub(1),
            b'=' if p_depth == 0 && b_depth == 0 && c_depth == 0 => {
                let prev = if i > 0 { bytes[i - 1] } else { 0 };
                let next = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
                if prev != b'='
                    && prev != b'!'
                    && prev != b'<'
                    && prev != b'>'
                    && next != b'='
                    && next != b'>'
                {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_top_level_char(s: &str, needle: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => c_depth = c_depth.saturating_sub(1),
            x if x == needle && p_depth == 0 && b_depth == 0 && c_depth == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn rfind_top_level_dot(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;
    let mut last_dot = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => c_depth = c_depth.saturating_sub(1),
            b'.' if p_depth == 0 && b_depth == 0 && c_depth == 0 => last_dot = Some(i),
            _ => {}
        }
        i += 1;
    }
    last_dot
}

fn split_top_level_commas(s: &str) -> Vec<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => c_depth = c_depth.saturating_sub(1),
            b',' if p_depth == 0 && b_depth == 0 && c_depth == 0 => {
                out.push(String::from(s[start..i].trim()));
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(String::from(s[start..].trim()));
    out
}

fn split_top_level_binop<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let ob = op.as_bytes();
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;
    let mut last_hit = None;
    let mut i = 0usize;
    while i + ob.len() <= bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => c_depth = c_depth.saturating_sub(1),
            _ => {
                if p_depth == 0
                    && b_depth == 0
                    && c_depth == 0
                    && &bytes[i..i + ob.len()] == ob
                {
                    let prev = if i > 0 { bytes[i - 1] } else { 0 };
                    let next = if i + ob.len() < bytes.len() {
                        bytes[i + ob.len()]
                    } else {
                        0
                    };
                    let ambig_eq = (op == "==" || op == "!=") && next == b'=';
                    let ambig_cmp = (op == "<" || op == ">") && (next == b'=' || prev == b'=');
                    if !ambig_eq && !ambig_cmp {
                        last_hit = Some(i);
                        i += ob.len();
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    let idx = last_hit?;
    Some((s[..idx].trim(), s[idx + ob.len()..].trim()))
}

fn split_top_level_add_sub(s: &str) -> Option<(&str, u8, &str)> {
    let bytes = s.as_bytes();
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;
    let mut last_hit = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => c_depth = c_depth.saturating_sub(1),
            b'+' | b'-' if p_depth == 0 && b_depth == 0 && c_depth == 0 && i > 0 => {
                let left = s[..i].trim_end();
                if !left.is_empty() {
                    let lb = left.as_bytes()[left.len() - 1];
                    if !matches!(lb, b'+' | b'-' | b'*' | b'/' | b'%' | b'=' | b'(' | b'[' | b',')
                    {
                        last_hit = Some((i, b));
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    let (idx, op) = last_hit?;
    Some((s[..idx].trim(), op, s[idx + 1..].trim()))
}

fn split_top_level_mul_div(s: &str) -> Option<(&str, u8, &str)> {
    let bytes = s.as_bytes();
    let mut quote = 0u8;
    let mut p_depth = 0usize;
    let mut b_depth = 0usize;
    let mut c_depth = 0usize;
    let mut last_hit = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' | b'`' => quote = b,
            b'(' => p_depth += 1,
            b')' => p_depth = p_depth.saturating_sub(1),
            b'[' => b_depth += 1,
            b']' => b_depth = b_depth.saturating_sub(1),
            b'{' => c_depth += 1,
            b'}' => c_depth = c_depth.saturating_sub(1),
            b'*' | b'/' | b'%' if p_depth == 0 && b_depth == 0 && c_depth == 0 && i > 0 => {
                last_hit = Some((i, b));
            }
            _ => {}
        }
        i += 1;
    }
    let (idx, op) = last_hit?;
    Some((s[..idx].trim(), op, s[idx + 1..].trim()))
}

fn parse_js_string_literal(s: &str, start: usize) -> Option<(String, usize)> {
    let bytes = s.as_bytes();
    if start >= bytes.len() {
        return None;
    }
    let quote = bytes[start];
    let mut i = start + 1;
    let mut out = String::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return Some((out, i + 1));
        }
        if b == b'\\' {
            i += 1;
            if i >= bytes.len() {
                return None;
            }
            match bytes[i] {
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'\\' => out.push('\\'),
                b'\'' => out.push('\''),
                b'"' => out.push('"'),
                b'`' => out.push('`'),
                other => out.push(other as char),
            }
            i += 1;
        } else {
            let ch = s[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

// ============================================================================
// 11. WebRTC Real-Time Media & DataChannel Engine (SDP + ICE STUN + SRTP + SCTP)
// ============================================================================

/// RFC 5389 / RFC 8445 STUN header magic cookie (`0x2112A442`).
pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_RESPONSE: u16 = 0x0101;
const STUN_ATTR_USERNAME: u16 = 0x0006;
const STUN_ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
const STUN_ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const STUN_ATTR_FINGERPRINT: u16 = 0x8028;
const STUN_FINGERPRINT_XOR: u32 = 0x5354_554E;

const SCTP_PPID_DCEP: u32 = 50;
const SCTP_PPID_WEBRTC_STRING: u32 = 51;
const SCTP_PPID_WEBRTC_BINARY: u32 = 53;

fn webrtc_hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = ws_sha1_digest(key);
        k_block[..20].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(64 + data.len());
    for &b in &k_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(data);
    let inner_hash = ws_sha1_digest(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    for &b in &k_block {
        outer.push(b ^ 0x5C);
    }
    outer.extend_from_slice(&inner_hash);
    ws_sha1_digest(&outer)
}

fn webrtc_crc32_ieee(data: &[u8]) -> u32 {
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

fn webrtc_crc32c_sctp(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0x82F6_3B78;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

const SRTP_AES_SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76,
    0xca, 0x82, 0xc9, 0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0,
    0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f, 0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15,
    0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07, 0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75,
    0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3, 0x29, 0xe3, 0x2f, 0x84,
    0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58, 0xcf,
    0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8,
    0x51, 0xa3, 0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2,
    0xcd, 0x0c, 0x13, 0xec, 0x5f, 0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73,
    0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88, 0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb,
    0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac, 0x62, 0x91, 0x95, 0xe4, 0x79,
    0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a, 0xae, 0x08,
    0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a,
    0x70, 0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e,
    0xe1, 0xf8, 0x98, 0x11, 0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf,
    0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42, 0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

const SRTP_AES_RCON: [u8; 10] = [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1b, 0x36];

#[inline]
fn srtp_xtime(x: u8) -> u8 {
    (x << 1) ^ (if (x & 0x80) != 0 { 0x1b } else { 0 })
}

fn srtp_aes128_expand_key(key: &[u8; 16]) -> [[u8; 16]; 11] {
    let mut rk = [[0u8; 16]; 11];
    rk[0] = *key;
    for r in 1..=10 {
        let prev = rk[r - 1];
        let mut next = [0u8; 16];
        next[0] = prev[0] ^ SRTP_AES_SBOX[prev[13] as usize] ^ SRTP_AES_RCON[r - 1];
        next[1] = prev[1] ^ SRTP_AES_SBOX[prev[14] as usize];
        next[2] = prev[2] ^ SRTP_AES_SBOX[prev[15] as usize];
        next[3] = prev[3] ^ SRTP_AES_SBOX[prev[12] as usize];
        for i in 4..16 {
            next[i] = prev[i] ^ next[i - 4];
        }
        rk[r] = next;
    }
    rk
}

fn srtp_aes128_encrypt_block(rk: &[[u8; 16]; 11], input: &[u8; 16]) -> [u8; 16] {
    let mut s = *input;
    for i in 0..16 {
        s[i] ^= rk[0][i];
    }
    for round in 1..=10 {
        for b in &mut s {
            *b = SRTP_AES_SBOX[*b as usize];
        }
        let t = s[1];
        s[1] = s[5];
        s[5] = s[9];
        s[9] = s[13];
        s[13] = t;
        s.swap(2, 10);
        s.swap(6, 14);
        let t3 = s[15];
        s[15] = s[11];
        s[11] = s[7];
        s[7] = s[3];
        s[3] = t3;

        if round < 10 {
            for col in 0..4 {
                let c = col * 4;
                let a0 = s[c];
                let a1 = s[c + 1];
                let a2 = s[c + 2];
                let a3 = s[c + 3];
                let xr = a0 ^ a1 ^ a2 ^ a3;
                s[c] ^= xr ^ srtp_xtime(a0 ^ a1);
                s[c + 1] ^= xr ^ srtp_xtime(a1 ^ a2);
                s[c + 2] ^= xr ^ srtp_xtime(a2 ^ a3);
                s[c + 3] ^= xr ^ srtp_xtime(a3 ^ a0);
            }
        }
        for i in 0..16 {
            s[i] ^= rk[round][i];
        }
    }
    s
}

/// Parsed WebRTC SDP Offer/Answer session parameters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SdpSessionDesc {
    pub is_offer: bool,
    pub ice_ufrag: String,
    pub ice_pwd: String,
    pub fingerprint_sha256: String,
    pub has_audio_savpf: bool,
    pub has_datachannel_sctp: bool,
    pub sctp_port: u16,
}

/// Verified RFC 8445 / RFC 5389 STUN Binding message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StunParsedMsg {
    pub is_response: bool,
    pub transaction_id: [u8; 12],
    pub username: Option<String>,
    pub xor_mapped_address: Option<([u8; 4], u16)>,
}

/// Decoded RTP media packet recovered by [`SrtpContext::open_srtp_packet`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RtpPacket {
    pub payload_type: u8,
    pub sequence: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub payload: Vec<u8>,
}

/// RFC 3711 `AES_CM_128_HMAC_SHA1_80` SRTP packet sealer and authenticated opener.
#[derive(Clone, Debug)]
pub struct SrtpContext {
    round_keys: [[u8; 16]; 11],
    salt: [u8; 14],
    auth_key: [u8; 20],
    pub roc: u32,
}

impl SrtpContext {
    /// Initializes an RFC 3711 SRTP session from a 16-byte AES-128 key, 14-byte salt, and 20-byte HMAC-SHA1 key.
    pub fn new(aes_key: [u8; 16], salt: [u8; 14], auth_key: [u8; 20]) -> Self {
        Self {
            round_keys: srtp_aes128_expand_key(&aes_key),
            salt,
            auth_key,
            roc: 0,
        }
    }

    /// Derives deterministic SRTP session keys from DTLS-SRTP keying material via SHA-256.
    pub fn from_shared_material(label: &[u8], secret: &[u8]) -> Self {
        let mut seed_a = Vec::with_capacity(label.len() + secret.len() + 4);
        seed_a.extend_from_slice(label);
        seed_a.extend_from_slice(secret);
        seed_a.extend_from_slice(b":enc");
        let d_enc = crate::crypto::sha256::digest(&seed_a);

        let mut seed_b = Vec::with_capacity(label.len() + secret.len() + 5);
        seed_b.extend_from_slice(label);
        seed_b.extend_from_slice(secret);
        seed_b.extend_from_slice(b":auth");
        let d_auth = crate::crypto::sha256::digest(&seed_b);

        let mut aes_key = [0u8; 16];
        let mut salt = [0u8; 14];
        let mut auth_key = [0u8; 20];
        aes_key.copy_from_slice(&d_enc[0..16]);
        salt.copy_from_slice(&d_enc[16..30]);
        auth_key.copy_from_slice(&d_auth[0..20]);
        Self::new(aes_key, salt, auth_key)
    }

    fn apply_aes_cm_stream(&self, ssrc: u32, seq: u16, buf: &mut [u8]) {
        // RFC 3711 Section 4.1.1: IV = (k_s * 2^16) XOR (SSRC * 2^64) XOR (i * 2^16)
        let mut iv_base = [0u8; 16];
        iv_base[0..14].copy_from_slice(&self.salt);
        let ssrc_be = ssrc.to_be_bytes();
        for k in 0..4 {
            iv_base[4 + k] ^= ssrc_be[k];
        }
        let pkt_index: u64 = ((self.roc as u64) << 16) | (seq as u64);
        let idx_be = pkt_index.to_be_bytes();
        for k in 0..6 {
            iv_base[8 + k] ^= idx_be[2 + k];
        }

        let mut block_ctr: u16 = 0;
        let mut off = 0usize;
        while off < buf.len() {
            let mut ctr_blk = iv_base;
            let c_be = block_ctr.to_be_bytes();
            ctr_blk[14] ^= c_be[0];
            ctr_blk[15] ^= c_be[1];
            let ks = srtp_aes128_encrypt_block(&self.round_keys, &ctr_blk);
            let take = (buf.len() - off).min(16);
            for i in 0..take {
                buf[off + i] ^= ks[i];
            }
            off += take;
            block_ctr = block_ctr.wrapping_add(1);
        }
    }

    /// Encrypts and authenticates an RTP frame into an RFC 3711 SRTP packet (`header(12) || ciphertext || tag(10)`).
    pub fn seal_rtp_packet(
        &self,
        payload_type: u8,
        sequence: u16,
        timestamp: u32,
        ssrc: u32,
        payload: &[u8],
    ) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(12 + payload.len() + 10);
        pkt.push(0x80); // RTP v2
        pkt.push(payload_type & 0x7F);
        pkt.extend_from_slice(&sequence.to_be_bytes());
        pkt.extend_from_slice(&timestamp.to_be_bytes());
        pkt.extend_from_slice(&ssrc.to_be_bytes());
        pkt.extend_from_slice(payload);

        self.apply_aes_cm_stream(ssrc, sequence, &mut pkt[12..]);

        let mut auth_input = Vec::with_capacity(pkt.len() + 4);
        auth_input.extend_from_slice(&pkt);
        auth_input.extend_from_slice(&self.roc.to_be_bytes());
        let mac = webrtc_hmac_sha1(&self.auth_key, &auth_input);
        pkt.extend_from_slice(&mac[..10]);
        pkt
    }

    /// Verifies the 80-bit HMAC-SHA1 tag in constant time and decrypts an RFC 3711 SRTP packet.
    pub fn open_srtp_packet(&self, packet: &[u8]) -> Result<RtpPacket, &'static str> {
        if packet.len() < 22 {
            return Err("SRTP packet shorter than 22-byte minimum");
        }
        if (packet[0] >> 6) != 2 {
            return Err("Invalid RTP version in SRTP header");
        }
        let tag_pos = packet.len() - 10;
        let signed_portion = &packet[..tag_pos];
        let wire_tag = &packet[tag_pos..];

        let mut auth_input = Vec::with_capacity(signed_portion.len() + 4);
        auth_input.extend_from_slice(signed_portion);
        auth_input.extend_from_slice(&self.roc.to_be_bytes());
        let expected_mac = webrtc_hmac_sha1(&self.auth_key, &auth_input);
        if !crate::crypto::hmac::ct_eq(wire_tag, &expected_mac[..10]) {
            return Err("SRTP HMAC-SHA1-80 authentication failed");
        }

        let payload_type = packet[1] & 0x7F;
        let sequence = u16::from_be_bytes([packet[2], packet[3]]);
        let timestamp = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
        let ssrc = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
        let mut payload = signed_portion[12..].to_vec();
        self.apply_aes_cm_stream(ssrc, sequence, &mut payload);

        Ok(RtpPacket {
            payload_type,
            sequence,
            timestamp,
            ssrc,
            payload,
        })
    }
}

/// Decoded WebRTC SCTP DataChannel frame (RFC 8831 / RFC 4960).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataChannelMessage {
    pub stream_id: u16,
    pub reliable: bool,
    pub is_text: bool,
    pub tsn: u32,
    pub payload: Vec<u8>,
}

impl DataChannelMessage {
    /// Returns the UTF-8 string view when `is_text` is true.
    pub fn as_text(&self) -> Option<&str> {
        if self.is_text {
            core::str::from_utf8(&self.payload).ok()
        } else {
            None
        }
    }
}

/// Full WebRTC Peer Session implementing SDP Offer/Answer, RFC 8445 ICE STUN Binding
/// (`XOR-MAPPED-ADDRESS` + `MESSAGE-INTEGRITY` + `FINGERPRINT`), SRTP AES-CTR media encryption,
/// and SCTP DataChannel reliable/unordered framing.
#[derive(Clone, Debug)]
pub struct WebRtcPeerSession {
    pub local_ufrag: String,
    pub local_pwd: String,
    pub local_fingerprint: String,
    pub sctp_port: u16,
    pub local_ssrc: u32,
    pub remote_desc: Option<SdpSessionDesc>,
    srtp_tx: Option<SrtpContext>,
    srtp_rx: Option<SrtpContext>,
    next_tsn: u32,
    next_stream_seq: u16,
}

impl WebRtcPeerSession {
    /// Creates a new WebRTC peer endpoint from deterministic or CSPRNG seed material.
    pub fn new(ufrag: &str, pwd: &str, cert_der_seed: &[u8], local_ssrc: u32) -> Self {
        let digest = crate::crypto::sha256::digest(cert_der_seed);
        let mut fp = String::with_capacity(95);
        for (i, b) in digest.iter().enumerate() {
            if i > 0 {
                fp.push(':');
            }
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            fp.push(HEX[(b >> 4) as usize] as char);
            fp.push(HEX[(b & 0x0F) as usize] as char);
        }
        Self {
            local_ufrag: String::from(ufrag),
            local_pwd: String::from(pwd),
            local_fingerprint: fp,
            sctp_port: 5000,
            local_ssrc,
            remote_desc: None,
            srtp_tx: None,
            srtp_rx: None,
            next_tsn: 1,
            next_stream_seq: 0,
        }
    }

    /// Generates an RFC 8866 / WebRTC SDP Offer advertising Opus `UDP/TLS/RTP/SAVPF` audio
    /// and `UDP/DTLS/SCTP webrtc-datachannel`.
    pub fn create_offer(&self) -> String {
        self.format_sdp(true)
    }

    fn format_sdp(&self, is_offer: bool) -> String {
        let setup_role = if is_offer { "actpass" } else { "active" };
        format!(
            "v=0\r\n\
             o=- 810001 2 IN IP4 0.0.0.0\r\n\
             s=-\r\n\
             t=0 0\r\n\
             a=group:BUNDLE 0 1\r\n\
             a=ice-ufrag:{}\r\n\
             a=ice-pwd:{}\r\n\
             a=fingerprint:sha-256 {}\r\n\
             a=setup:{}\r\n\
             m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n\
             c=IN IP4 0.0.0.0\r\n\
             a=mid:0\r\n\
             a=sendrecv\r\n\
             a=rtpmap:111 opus/48000/2\r\n\
             m=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n\
             c=IN IP4 0.0.0.0\r\n\
             a=mid:1\r\n\
             a=sctp-port:{}\r\n\
             a=max-message-size:65536\r\n",
            self.local_ufrag, self.local_pwd, self.local_fingerprint, setup_role, self.sctp_port
        )
    }

    /// Parses and validates an incoming WebRTC SDP Offer or Answer.
    pub fn parse_sdp(sdp: &str) -> Result<SdpSessionDesc, &'static str> {
        let mut saw_v0 = false;
        let mut is_offer = true;
        let mut ufrag = String::new();
        let mut pwd = String::new();
        let mut fp = String::new();
        let mut has_audio = false;
        let mut has_dc = false;
        let mut sctp_port = 5000u16;

        for raw_line in sdp.lines() {
            let line = raw_line.trim();
            if line == "v=0" {
                saw_v0 = true;
            } else if let Some(v) = line.strip_prefix("a=ice-ufrag:") {
                ufrag = String::from(v.trim());
            } else if let Some(v) = line.strip_prefix("a=ice-pwd:") {
                pwd = String::from(v.trim());
            } else if let Some(v) = line.strip_prefix("a=fingerprint:sha-256 ") {
                fp = String::from(v.trim());
            } else if let Some(v) = line.strip_prefix("a=setup:") {
                if v.trim() == "active" || v.trim() == "passive" {
                    is_offer = false;
                }
            } else if line.starts_with("m=audio ") && line.contains("UDP/TLS/RTP/SAVPF") {
                has_audio = true;
            } else if line.starts_with("m=application ")
                && line.contains("UDP/DTLS/SCTP")
                && line.contains("webrtc-datachannel")
            {
                has_dc = true;
            } else if let Some(v) = line.strip_prefix("a=sctp-port:") {
                if let Ok(p) = v.trim().parse::<u16>() {
                    sctp_port = p;
                }
            }
        }

        if !saw_v0 || ufrag.is_empty() || pwd.is_empty() || fp.is_empty() {
            return Err("Invalid WebRTC SDP missing v=0, ice-ufrag, ice-pwd, or sha-256 fingerprint");
        }
        Ok(SdpSessionDesc {
            is_offer,
            ice_ufrag: ufrag,
            ice_pwd: pwd,
            fingerprint_sha256: fp,
            has_audio_savpf: has_audio,
            has_datachannel_sctp: has_dc,
            sctp_port,
        })
    }

    fn derive_pair_srtp(&mut self, remote: &SdpSessionDesc, local_is_offerer: bool) {
        let (offer_fp, answer_fp, offer_pwd, answer_pwd) = if local_is_offerer {
            (
                self.local_fingerprint.as_str(),
                remote.fingerprint_sha256.as_str(),
                self.local_pwd.as_str(),
                remote.ice_pwd.as_str(),
            )
        } else {
            (
                remote.fingerprint_sha256.as_str(),
                self.local_fingerprint.as_str(),
                remote.ice_pwd.as_str(),
                self.local_pwd.as_str(),
            )
        };
        let shared = format!("{}|{}|{}|{}", offer_fp, answer_fp, offer_pwd, answer_pwd);
        let c2s = SrtpContext::from_shared_material(b"DTLS-SRTP-OFFER-TO-ANSWER", shared.as_bytes());
        let s2c = SrtpContext::from_shared_material(b"DTLS-SRTP-ANSWER-TO-OFFER", shared.as_bytes());
        if local_is_offerer {
            self.srtp_tx = Some(c2s);
            self.srtp_rx = Some(s2c);
        } else {
            self.srtp_tx = Some(s2c);
            self.srtp_rx = Some(c2s);
        }
    }

    /// Applies a remote SDP Offer, derives bidirectional DTLS-SRTP keys, and returns an SDP Answer.
    pub fn accept_offer_and_create_answer(&mut self, offer_sdp: &str) -> Result<String, &'static str> {
        let desc = Self::parse_sdp(offer_sdp)?;
        self.derive_pair_srtp(&desc, false);
        self.remote_desc = Some(desc);
        Ok(self.format_sdp(false))
    }

    /// Applies a remote SDP Answer on the offering peer and activates DTLS-SRTP keys.
    pub fn accept_answer(&mut self, answer_sdp: &str) -> Result<(), &'static str> {
        let desc = Self::parse_sdp(answer_sdp)?;
        self.derive_pair_srtp(&desc, true);
        self.remote_desc = Some(desc);
        Ok(())
    }

    /// Builds an RFC 8445 ICE STUN Binding Request signed with `MESSAGE-INTEGRITY` (HMAC-SHA1)
    /// and `FINGERPRINT` (IEEE CRC-32 XOR `0x5354554E`).
    pub fn build_stun_binding_request(&self, tx_id: [u8; 12]) -> Result<Vec<u8>, &'static str> {
        let remote = self
            .remote_desc
            .as_ref()
            .ok_or("Remote SDP not configured for ICE STUN")?;
        let username = format!("{}:{}", remote.ice_ufrag, self.local_ufrag);
        let ubytes = username.as_bytes();
        let padded_ulen = (ubytes.len() + 3) & !3;

        let mut pkt = Vec::with_capacity(20 + 4 + padded_ulen + 24 + 8);
        pkt.extend_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        pkt.extend_from_slice(&tx_id);

        // USERNAME attribute (0x0006)
        pkt.extend_from_slice(&STUN_ATTR_USERNAME.to_be_bytes());
        pkt.extend_from_slice(&(ubytes.len() as u16).to_be_bytes());
        pkt.extend_from_slice(ubytes);
        while pkt.len() < 20 + 4 + padded_ulen {
            pkt.push(0);
        }

        append_stun_integrity_and_fingerprint(&mut pkt, remote.ice_pwd.as_bytes());
        Ok(pkt)
    }

    /// Builds an RFC 8445 ICE STUN Binding Success Response encoding `reflexive_ip:reflexive_port`
    /// inside `XOR-MAPPED-ADDRESS` (`0x0020`), signed with `MESSAGE-INTEGRITY` + `FINGERPRINT`.
    pub fn build_stun_binding_response(
        &self,
        tx_id: [u8; 12],
        reflexive_ip: [u8; 4],
        reflexive_port: u16,
    ) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(20 + 12 + 24 + 8);
        pkt.extend_from_slice(&STUN_BINDING_RESPONSE.to_be_bytes());
        pkt.extend_from_slice(&0u16.to_be_bytes());
        pkt.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        pkt.extend_from_slice(&tx_id);

        // XOR-MAPPED-ADDRESS (0x0020): [0x00, 0x01 (IPv4), xport_be16, xip_be32]
        let xport = reflexive_port ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
        let xip = u32::from_be_bytes(reflexive_ip) ^ STUN_MAGIC_COOKIE;
        pkt.extend_from_slice(&STUN_ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
        pkt.extend_from_slice(&8u16.to_be_bytes());
        pkt.push(0x00);
        pkt.push(0x01);
        pkt.extend_from_slice(&xport.to_be_bytes());
        pkt.extend_from_slice(&xip.to_be_bytes());

        append_stun_integrity_and_fingerprint(&mut pkt, self.local_pwd.as_bytes());
        pkt
    }

    /// Verifies and parses an incoming STUN Binding Request (using `local_pwd`) or Response (using `remote.ice_pwd`).
    pub fn verify_and_parse_stun(&self, pkt: &[u8]) -> Result<StunParsedMsg, &'static str> {
        if pkt.len() < 20 {
            return Err("STUN packet too short");
        }
        let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
        let key = if msg_type == STUN_BINDING_REQUEST {
            self.local_pwd.as_bytes()
        } else {
            self.remote_desc
                .as_ref()
                .ok_or("Missing remote SDP for STUN response verification")?
                .ice_pwd
                .as_bytes()
        };
        verify_stun_wire_packet(pkt, key)
    }

    /// Seals an outgoing audio frame with the negotiated DTLS-SRTP transmit context.
    pub fn seal_audio_rtp(
        &self,
        payload_type: u8,
        sequence: u16,
        timestamp: u32,
        payload: &[u8],
    ) -> Result<Vec<u8>, &'static str> {
        let tx = self.srtp_tx.as_ref().ok_or("SRTP TX context not established")?;
        Ok(tx.seal_rtp_packet(payload_type, sequence, timestamp, self.local_ssrc, payload))
    }

    /// Verifies and decrypts an incoming SRTP audio packet with the negotiated DTLS-SRTP receive context.
    pub fn open_audio_srtp(&self, packet: &[u8]) -> Result<RtpPacket, &'static str> {
        let rx = self.srtp_rx.as_ref().ok_or("SRTP RX context not established")?;
        rx.open_srtp_packet(packet)
    }

    /// Encodes a UTF-8 WebRTC DataChannel message inside a CRC-32c protected SCTP `DATA` packet.
    pub fn encode_datachannel_text(
        &mut self,
        stream_id: u16,
        reliable: bool,
        text: &str,
    ) -> Vec<u8> {
        self.encode_sctp_datachannel_packet(
            stream_id,
            reliable,
            SCTP_PPID_WEBRTC_STRING,
            text.as_bytes(),
        )
    }

    /// Encodes a binary WebRTC DataChannel message inside a CRC-32c protected SCTP `DATA` packet.
    pub fn encode_datachannel_binary(
        &mut self,
        stream_id: u16,
        reliable: bool,
        data: &[u8],
    ) -> Vec<u8> {
        self.encode_sctp_datachannel_packet(stream_id, reliable, SCTP_PPID_WEBRTC_BINARY, data)
    }

    /// Encodes an RFC 4960 / RFC 8831 SCTP Common Header + `DATA` chunk with Castagnoli CRC-32c.
    pub fn encode_sctp_datachannel_packet(
        &mut self,
        stream_id: u16,
        reliable: bool,
        ppid: u32,
        payload: &[u8],
    ) -> Vec<u8> {
        let tsn = self.next_tsn;
        self.next_tsn = self.next_tsn.wrapping_add(1);
        let sseq = if reliable {
            let s = self.next_stream_seq;
            self.next_stream_seq = self.next_stream_seq.wrapping_add(1);
            s
        } else {
            0
        };

        let dst_port = self
            .remote_desc
            .as_ref()
            .map(|d| d.sctp_port)
            .unwrap_or(self.sctp_port);
        let chunk_len = (16 + payload.len()) as u16;
        let padded_payload_len = (payload.len() + 3) & !3;
        // Flags: B=0x02, E=0x01, U=0x04 when unordered (!reliable)
        let chunk_flags: u8 = if reliable { 0x03 } else { 0x07 };

        let mut pkt = Vec::with_capacity(12 + 16 + padded_payload_len);
        // 12-byte SCTP Common Header
        pkt.extend_from_slice(&self.sctp_port.to_be_bytes());
        pkt.extend_from_slice(&dst_port.to_be_bytes());
        pkt.extend_from_slice(&0x574D_4F53u32.to_be_bytes()); // Verification tag
        pkt.extend_from_slice(&0u32.to_be_bytes()); // Checksum placeholder (LE per RFC 4960)

        // 16-byte SCTP DATA Chunk Header + user data
        pkt.push(0x00); // Chunk type = DATA (0)
        pkt.push(chunk_flags);
        pkt.extend_from_slice(&chunk_len.to_be_bytes());
        pkt.extend_from_slice(&tsn.to_be_bytes());
        pkt.extend_from_slice(&stream_id.to_be_bytes());
        pkt.extend_from_slice(&sseq.to_be_bytes());
        pkt.extend_from_slice(&ppid.to_be_bytes());
        pkt.extend_from_slice(payload);
        while pkt.len() < 12 + 16 + padded_payload_len {
            pkt.push(0);
        }

        let crc = webrtc_crc32c_sctp(&pkt);
        pkt[8..12].copy_from_slice(&crc.to_le_bytes());
        pkt
    }

    /// Verifies SCTP Castagnoli CRC-32c and decodes a WebRTC DataChannel `DATA` chunk.
    pub fn decode_datachannel_packet(&self, pkt: &[u8]) -> Result<DataChannelMessage, &'static str> {
        if pkt.len() < 28 {
            return Err("SCTP DataChannel packet shorter than 28 bytes");
        }
        let wire_crc = u32::from_le_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]);
        let mut zeroed = pkt.to_vec();
        zeroed[8..12].copy_from_slice(&0u32.to_le_bytes());
        if webrtc_crc32c_sctp(&zeroed) != wire_crc {
            return Err("SCTP CRC-32c checksum mismatch");
        }
        if pkt[12] != 0x00 {
            return Err("Unsupported SCTP chunk type (expected DATA=0)");
        }
        let flags = pkt[13];
        let chunk_len = u16::from_be_bytes([pkt[14], pkt[15]]) as usize;
        if chunk_len < 16 || 12 + chunk_len > pkt.len() {
            return Err("Invalid SCTP DATA chunk length");
        }
        let tsn = u32::from_be_bytes([pkt[16], pkt[17], pkt[18], pkt[19]]);
        let stream_id = u16::from_be_bytes([pkt[20], pkt[21]]);
        let ppid = u32::from_be_bytes([pkt[24], pkt[25], pkt[26], pkt[27]]);
        let reliable = (flags & 0x04) == 0;
        let is_text = ppid == SCTP_PPID_WEBRTC_STRING || ppid == SCTP_PPID_DCEP;
        let payload = pkt[28..12 + chunk_len].to_vec();

        Ok(DataChannelMessage {
            stream_id,
            reliable,
            is_text,
            tsn,
            payload,
        })
    }
}

fn append_stun_integrity_and_fingerprint(pkt: &mut Vec<u8>, ice_pwd: &[u8]) {
    // RFC 5389 Section 15.4: header length includes MESSAGE-INTEGRITY (24 bytes), excluding FINGERPRINT
    let len_for_mi = (pkt.len() - 20 + 24) as u16;
    pkt[2..4].copy_from_slice(&len_for_mi.to_be_bytes());
    let mac = webrtc_hmac_sha1(ice_pwd, pkt);
    pkt.extend_from_slice(&STUN_ATTR_MESSAGE_INTEGRITY.to_be_bytes());
    pkt.extend_from_slice(&20u16.to_be_bytes());
    pkt.extend_from_slice(&mac);

    // RFC 5389 Section 15.5: header length includes FINGERPRINT (8 bytes)
    let len_for_fp = (pkt.len() - 20 + 8) as u16;
    pkt[2..4].copy_from_slice(&len_for_fp.to_be_bytes());
    let fp = webrtc_crc32_ieee(pkt) ^ STUN_FINGERPRINT_XOR;
    pkt.extend_from_slice(&STUN_ATTR_FINGERPRINT.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&fp.to_be_bytes());
}

fn verify_stun_wire_packet(pkt: &[u8], ice_pwd: &[u8]) -> Result<StunParsedMsg, &'static str> {
    if pkt.len() < 20 {
        return Err("STUN header truncated");
    }
    let msg_type = u16::from_be_bytes([pkt[0], pkt[1]]);
    if msg_type != STUN_BINDING_REQUEST && msg_type != STUN_BINDING_RESPONSE {
        return Err("Unsupported STUN message type");
    }
    let msg_len = u16::from_be_bytes([pkt[2], pkt[3]]) as usize;
    if 20 + msg_len != pkt.len() {
        return Err("STUN message length mismatch");
    }
    let cookie = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);
    if cookie != STUN_MAGIC_COOKIE {
        return Err("Invalid STUN magic cookie (expected 0x2112A442)");
    }
    let mut tx_id = [0u8; 12];
    tx_id.copy_from_slice(&pkt[8..20]);

    let mut pos = 20usize;
    let mut username = None;
    let mut xor_mapped = None;
    let mut saw_mi = false;
    let mut saw_fp = false;

    while pos + 4 <= pkt.len() {
        let atype = u16::from_be_bytes([pkt[pos], pkt[pos + 1]]);
        let alen = u16::from_be_bytes([pkt[pos + 2], pkt[pos + 3]]) as usize;
        if pos + 4 + alen > pkt.len() {
            return Err("STUN attribute exceeds packet bounds");
        }
        let aval = &pkt[pos + 4..pos + 4 + alen];
        match atype {
            STUN_ATTR_USERNAME => {
                if let Ok(s) = core::str::from_utf8(aval) {
                    username = Some(String::from(s));
                }
            }
            STUN_ATTR_XOR_MAPPED_ADDRESS => {
                if alen >= 8 && aval[1] == 0x01 {
                    let xport = u16::from_be_bytes([aval[2], aval[3]]);
                    let port = xport ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
                    let xip = u32::from_be_bytes([aval[4], aval[5], aval[6], aval[7]]);
                    let ip = (xip ^ STUN_MAGIC_COOKIE).to_be_bytes();
                    xor_mapped = Some((ip, port));
                }
            }
            STUN_ATTR_MESSAGE_INTEGRITY => {
                if alen != 20 {
                    return Err("Invalid STUN MESSAGE-INTEGRITY length");
                }
                let mut prefix = pkt[..pos].to_vec();
                let adj_len = (pos - 20 + 24) as u16;
                prefix[2..4].copy_from_slice(&adj_len.to_be_bytes());
                let expected = webrtc_hmac_sha1(ice_pwd, &prefix);
                if !crate::crypto::hmac::ct_eq(aval, &expected) {
                    return Err("STUN MESSAGE-INTEGRITY HMAC-SHA1 verification failed");
                }
                saw_mi = true;
            }
            STUN_ATTR_FINGERPRINT => {
                if alen != 4 {
                    return Err("Invalid STUN FINGERPRINT length");
                }
                let wire_fp = u32::from_be_bytes([aval[0], aval[1], aval[2], aval[3]]);
                let mut prefix = pkt[..pos].to_vec();
                let adj_len = (pos - 20 + 8) as u16;
                prefix[2..4].copy_from_slice(&adj_len.to_be_bytes());
                let expected_fp = webrtc_crc32_ieee(&prefix) ^ STUN_FINGERPRINT_XOR;
                if wire_fp != expected_fp {
                    return Err("STUN FINGERPRINT CRC-32 mismatch");
                }
                saw_fp = true;
            }
            _ => {}
        }
        let padded = (alen + 3) & !3;
        pos += 4 + padded;
    }

    if !saw_mi || !saw_fp {
        return Err("STUN packet missing required MESSAGE-INTEGRITY or FINGERPRINT");
    }

    Ok(StunParsedMsg {
        is_response: msg_type == STUN_BINDING_RESPONSE,
        transaction_id: tx_id,
        username,
        xor_mapped_address: xor_mapped,
    })
}

// ============================================================================
// 12. Wave 1 (v86.0.0) End-to-End Native Web Engine Self-Test
// ============================================================================

/// Runs deterministic Wave 1 (`v86.0.0`) Non-VT-x Native Modern Web Engine self-tests:
/// 1. Nested 2D CSS Flexbox + Grid (`repeat(3, 1fr)` & `auto-fit minmax`) + Q16.16 `calc(100% - 24px)`,
/// 2. Live `<script>` DOM runtime + `addEventListener('click')` + `requestAnimationFrame` + `WebAssembly.instantiate` via `crate::user::wasm`,
/// 3. `<canvas>` `WebGlLiteContext` Q16.16 `Mat4Q16` Z-buffered 3D triangle shader & RGBA texture pipeline,
/// 4. `WebRtcPeerSession` SDP Offer/Answer + RFC 8445 STUN `XOR-MAPPED-ADDRESS` + RFC 3711 SRTP + SCTP DataChannel.
pub fn native_web_v81_selftest() -> bool {
    // 1. Nested Flex + Grid + CSS calc() Q16.16 box-tree solver verification
    let layout_html = r#"
        <style>
            #shell { width: calc(100% - 24px); padding: 12px; display: flex; flex-direction: column; gap: 10px; }
            #topbar { display: flex; flex-direction: row; justify-content: space-between; align-items: center; height: 40px; }
            #logo { width: 90px; height: 24px; }
            #actions { width: calc(100px + 20px); height: 28px; }
            #split { display: flex; flex-direction: row; gap: 16px; align-items: stretch; }
            #sidebar { width: 100px; height: 60px; flex-grow: 0; }
            #grid-pane { flex-grow: 1; min-width: 120px; display: grid; grid-template-columns: repeat(3, 1fr); gap: 10px; }
            .cell { height: 44px; }
            #auto-grid { display: grid; grid-template-columns: repeat(auto-fit, minmax(110px, 1fr)); gap: 8px; }
            .ac { height: 32px; }
        </style>
        <div id="shell">
            <div id="topbar"><div id="logo"></div><div id="actions"></div></div>
            <div id="split">
                <div id="sidebar"></div>
                <div id="grid-pane">
                    <div id="c1" class="cell"></div>
                    <div id="c2" class="cell"></div>
                    <div id="c3" class="cell"></div>
                </div>
            </div>
            <div id="auto-grid">
                <div id="a1" class="ac"></div>
                <div id="a2" class="ac"></div>
                <div id="a3" class="ac"></div>
            </div>
        </div>
    "#;
    let (ldoc, rects) = CssBoxLayoutSolver::solve_html(layout_html, 424, 320);
    let r_shell = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "shell").unwrap_or_default();
    let r_logo = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "logo").unwrap_or_default();
    let r_act = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "actions").unwrap_or_default();
    let r_side = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "sidebar").unwrap_or_default();
    let r_gpane = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "grid-pane").unwrap_or_default();
    let r_c1 = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "c1").unwrap_or_default();
    let r_c2 = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "c2").unwrap_or_default();
    let r_c3 = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "c3").unwrap_or_default();
    let r_a1 = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "a1").unwrap_or_default();
    let r_a3 = CssBoxLayoutSolver::rect_for_id(&rects, &ldoc, "a3").unwrap_or_default();

    let flex_grid_calc = eval_css_calc_px("calc(100% - 24px)", 424) == Some(400)
        && r_shell.x == 0
        && r_shell.w == 400
        && r_logo.x == 12
        && r_logo.y == 20
        && r_act.x == 268
        && r_act.y == 18
        && r_act.w == 120
        && r_side.w == 100
        && r_side.h == 60
        && r_gpane.x == 128
        && r_gpane.w == 260
        && r_gpane.h == 60
        && r_c1.x == 128
        && r_c1.w == 80
        && r_c2.x == 218
        && r_c2.w == 80
        && r_c3.x == 308
        && r_c3.w == 80
        && r_a1.w == 120
        && r_a3.w == 120;

    // 2. Native <script> DOM + inline WebAssembly.instantiate via crate::user::wasm
    let wasm_b64 = ws_base64_encode(crate::user::wasm::DEMO_WASM_BYTES);
    let spa_html = format!(
        "<div id=\"root\"><span id=\"out\" class=\"idle\">boot</span><button id=\"go\">Compute</button></div>\
         <script type=\"application/wasm\" id=\"demo-wasm\">{}</script>\
         <script>\
           const cfg = JSON.parse('{{\"a\":17,\"b\":25,\"n\":10}}');\
           const el = document.querySelector('#out');\
           WebAssembly.instantiate(document.getElementById('demo-wasm')).then(m => {{\
             const s = m.instance.exports.add(cfg.a, cfg.b);\
             const f = m.instance.exports.fib(cfg.n);\
             el.textContent = 'sum=' + s + ',fib=' + f;\
             el.classList.remove('idle');\
             el.classList.add('ready');\
             el.setAttribute('data-json', JSON.stringify(cfg));\
             el.style.setProperty('color', '#10b981');\
           }});\
           const badge = document.createElement('em');\
           badge.id = 'raf-tag';\
           badge.textContent = 'init';\
           document.getElementById('root').appendChild(badge);\
           document.getElementById('go').addEventListener('click', () => {{\
             el.classList.toggle('clicked');\
             el.textContent = 'clicked:97';\
           }});\
           requestAnimationFrame(ts => {{\
             document.getElementById('raf-tag').textContent = 'raf:' + ts;\
           }});\
         </script>",
        wasm_b64
    );
    let mut rt = NativeSpaRuntime::from_html(&spa_html);
    let out_nid = rt.doc.get_element_by_id("out").unwrap_or(usize::MAX);
    let init_dom_ok = out_nid < rt.doc.nodes.len()
        && rt.doc.text_content(out_nid) == "sum=42,fib=55"
        && rt.doc.class_list_contains(out_nid, "ready")
        && !rt.doc.class_list_contains(out_nid, "idle")
        && rt
            .doc
            .get_attribute(out_nid, "data-json")
            .as_deref()
            == Some("{\"a\":17,\"b\":25,\"n\":10}");
    let clicks = rt.dispatch_click_by_id("go");
    let raf_ran = rt.step_animation_frame(16);
    let raf_nid = rt.doc.get_element_by_id("raf-tag").unwrap_or(usize::MAX);
    let dom_js_wasm = init_dom_ok
        && clicks >= 1
        && raf_ran == 1
        && rt.doc.text_content(out_nid) == "clicked:97"
        && rt.doc.class_list_contains(out_nid, "clicked")
        && raf_nid < rt.doc.nodes.len()
        && rt.doc.text_content(raf_nid) == "raf:16";

    // 3. <canvas> WebGlLiteContext Q16.16 Z-buffered 3D triangle shader & RGBA texture verification
    let mut gl = WebGlLiteContext::get_context("webgl", 96, 72).unwrap_or_else(|| WebGlLiteContext::new(96, 72));
    gl.gl_clear(10, 14, 24, 255, true);
    let h_tri = 48_000i32;
    let z_near = -131_072i32; // -2.0 in Q16.16
    let z_far = -262_144i32;  // -4.0 in Q16.16
    let test_verts = vec![
        // Triangle 0 (far red)
        GlVertexQ16 { pos: [-h_tri, -h_tri, z_far], normal: [0, 0, Q16_ONE], color: [220, 30, 30, 255], uv: [0, 0] },
        GlVertexQ16 { pos: [h_tri, -h_tri, z_far], normal: [0, 0, Q16_ONE], color: [220, 30, 30, 255], uv: [Q16_ONE, 0] },
        GlVertexQ16 { pos: [0, h_tri, z_far], normal: [0, 0, Q16_ONE], color: [220, 30, 30, 255], uv: [32_768, Q16_ONE] },
        // Triangle 1 (near emerald, occludes center)
        GlVertexQ16 { pos: [-h_tri, -h_tri, z_near], normal: [0, 0, Q16_ONE], color: [20, 220, 120, 255], uv: [0, 0] },
        GlVertexQ16 { pos: [h_tri, -h_tri, z_near], normal: [0, 0, Q16_ONE], color: [20, 220, 120, 255], uv: [Q16_ONE, 0] },
        GlVertexQ16 { pos: [0, h_tri, z_near], normal: [0, 0, Q16_ONE], color: [20, 220, 120, 255], uv: [32_768, Q16_ONE] },
    ];
    let vbo = gl.gl_create_buffer(test_verts);
    let _ = gl.gl_bind_buffer(vbo);
    gl.gl_use_preset_shader(WebGlPresetShader::GouraudVertexColor);
    let aspect = q16_div(q16_from_int(96), q16_from_int(72));
    let proj = Mat4Q16::perspective_q16(90_000, aspect, 32_768, q16_from_int(16));
    gl.gl_set_mvp(proj);
    let f_far1 = gl.gl_draw_triangles(0, 3);
    let f_near = gl.gl_draw_triangles(3, 3);
    // Re-draw far red triangle after near emerald -> Z-buffer MUST reject center overwrite!
    let _ = gl.gl_draw_triangles(0, 3);
    let c_idx = (36 * 96 + 48) * 4;
    let z_occluded_ok = f_far1 > 20
        && f_near > 40
        && gl.color_buf[c_idx + 1] >= 180
        && gl.color_buf[c_idx] <= 40;

    let mut cube_gl = WebGlLiteContext::new(96, 72);
    let mut tex4 = Vec::with_capacity(64);
    for _ in 0..16 {
        tex4.extend_from_slice(&[240, 248, 255, 255]);
    }
    let tex_bound = cube_gl.gl_bind_rgba_texture(4, 4, tex4);
    let cube_frags = cube_gl.render_preset_scene("cube:35");
    let webgl_q16 = z_occluded_ok && tex_bound && cube_frags > 200;

    // 4. WebRtcPeerSession SDP + RFC 8445 STUN XOR-MAPPED-ADDRESS + SRTP + SCTP DataChannel
    let mut alice = WebRtcPeerSession::new("aliceU81", "aliceIceSecretPwd2026!", b"alice-cert-v81", 0x1122_3344);
    let mut bob = WebRtcPeerSession::new("bobU81", "bobIceSecretPwd2026!!", b"bob-cert-v81", 0x5566_7788);

    let offer = alice.create_offer();
    let offer_tags_ok = offer.contains("v=0")
        && offer.contains("a=ice-ufrag:aliceU81")
        && offer.contains("a=fingerprint:sha-256 ")
        && offer.contains("m=audio 9 UDP/TLS/RTP/SAVPF")
        && offer.contains("m=application 9 UDP/DTLS/SCTP webrtc-datachannel");

    let answer = bob.accept_offer_and_create_answer(&offer).unwrap_or_default();
    let sdp_handshake_ok = offer_tags_ok && !answer.is_empty() && alice.accept_answer(&answer).is_ok();

    let tx_id = [0x81, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B];
    let stun_req = alice.build_stun_binding_request(tx_id).unwrap_or_default();
    let req_parsed = bob.verify_and_parse_stun(&stun_req);
    let stun_resp = bob.build_stun_binding_response(tx_id, [203, 0, 113, 42], 54_321);
    let resp_parsed = alice.verify_and_parse_stun(&stun_resp);
    let mut tampered_stun = stun_resp.clone();
    if tampered_stun.len() > 24 {
        tampered_stun[24] ^= 0xFF;
    }
    let stun_ok = req_parsed.is_ok()
        && matches!(
            resp_parsed,
            Ok(ref m)
                if m.is_response
                    && m.transaction_id == tx_id
                    && m.xor_mapped_address == Some(([203, 0, 113, 42], 54_321))
        )
        && alice.verify_and_parse_stun(&tampered_stun).is_err();

    let audio_frame = b"WMOS_OPUS_PCM_20MS_FRAME";
    let sealed_srtp = alice.seal_audio_rtp(111, 42, 1920, audio_frame).unwrap_or_default();
    let opened_srtp = bob.open_audio_srtp(&sealed_srtp);
    let mut tampered_srtp = sealed_srtp.clone();
    if tampered_srtp.len() > 16 {
        tampered_srtp[14] ^= 0x55;
    }
    let srtp_ok = matches!(
        opened_srtp,
        Ok(ref p)
            if p.payload_type == 111
                && p.sequence == 42
                && p.timestamp == 1920
                && p.ssrc == 0x1122_3344
                && p.payload.as_slice() == audio_frame
    ) && bob.open_audio_srtp(&tampered_srtp).is_err();

    let dc_rel_pkt = alice.encode_datachannel_text(1, true, "wmos-v81-datachannel-ok");
    let dc_rel_dec = bob.decode_datachannel_packet(&dc_rel_pkt);
    let dc_unord_pkt = bob.encode_datachannel_binary(3, false, &[0xCA, 0xFE, 0x81, 0x00]);
    let dc_unord_dec = alice.decode_datachannel_packet(&dc_unord_pkt);
    let dc_ok = matches!(
        dc_rel_dec,
        Ok(ref m)
            if m.stream_id == 1
                && m.reliable
                && m.as_text() == Some("wmos-v81-datachannel-ok")
    ) && matches!(
        dc_unord_dec,
        Ok(ref m)
            if m.stream_id == 3
                && !m.reliable
                && !m.is_text
                && m.payload == vec![0xCA, 0xFE, 0x81, 0x00]
    );

    let webrtc_stun_srtp = sdp_handshake_ok && stun_ok && srtp_ok && dc_ok;

    if flex_grid_calc && dom_js_wasm && webgl_q16 && webrtc_stun_srtp {
        crate::serial_println!(
            "[wmos] native_web_v81 selftest ok flex_grid_calc=ok dom_js_wasm=ok webgl_q16=ok webrtc_stun_srtp=ok"
        );
        true
    } else {
        crate::serial_println!(
            "[wmos] native_web_v81 selftest fail flex_grid_calc={} dom_js_wasm={} webgl_q16={} webrtc_stun_srtp={}",
            flex_grid_calc,
            dom_js_wasm,
            webgl_q16,
            webrtc_stun_srtp
        );
        false
    }
}
}

#[allow(unused_imports)]
pub use v81_native_engine::*;



