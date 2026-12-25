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

/// Parsed CSS3 stylesheet containing ordered rule blocks.
#[allow(dead_code)]
#[derive(Clone, Debug, Default)]
pub struct Stylesheet {
    rules: Vec<CssRule>,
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
    /// Creates an empty stylesheet.
    #[allow(dead_code)]
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    /// Parses CSS3 stylesheet rules (`selector { prop: val; }`).
    #[allow(dead_code)]
    pub fn parse_css(css: &str) -> Self {
        let mut sheet = Self::new();
        sheet.append_css(css);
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

            // Skip @-rules safely (e.g. @charset ...; or @media ... { ... })
            if bytes[i] == b'@' {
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

/// Unified WMOS v80.0.0 self-test covering Web Engine v7 (DOM/Storage/SPA),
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
    /// Creates an empty browser CSS cascade engine.
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    /// Sorts `(index, z_index)` pairs in stable ascending painter's-algorithm stacking context order.
    #[allow(dead_code)]
    pub fn sort_indices_by_z_index(z_list: &[(usize, i32)]) -> Vec<usize> {
        sort_indices_by_z_index(z_list)
    }

    /// Parses and appends CSS stylesheet rules up to the bounded 512-rule cap.
    ///
    /// Strips `/* ... */` comments, safely skips `@media`/`@keyframes`/`@font-face` blocks
    /// without losing subsequent rules, splits comma selectors, and indexes tag, `.class`,
    /// `#id`, `tag.class`, pseudo-classes, pseudo-elements, and descendant tail selectors.
    pub fn add_css(&mut self, css: &str) {
        if self.rules.len() >= MAX_BROWSER_CSS_RULES || css.is_empty() {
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

            // Safely skip @-rules (@media, @keyframes, @font-face, @import, @charset, etc.)
            if bytes[i] == b'@' {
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

/// Deterministic WMOS v80.0.0 self-test covering Blink/Servo-grade CSS custom properties,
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
