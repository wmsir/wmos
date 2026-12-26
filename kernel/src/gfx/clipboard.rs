//! Rich system clipboard with 20-slot deduplicating, pin-preserving history (`gfx/clipboard.rs`).
//!
//! Supports `Text`, `Image`, and `FilePaths` payloads while preserving 100% backward
//! compatibility with [`set`] and [`get`]. Uses a leaf IRQ-masked spinlock with zero
//! nested lock acquisitions (`lockstats viol=0`).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::cpu;

/// Maximum number of retained entries in the system clipboard history ring.
pub const MAX_CLIP_HISTORY: usize = 20;

/// Payload category stored in a clipboard history slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipKind {
    Text,
    Image,
    FilePaths,
}

/// Typed clipboard data carried across applications.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipPayload {
    Text(String),
    Image {
        w: usize,
        h: usize,
        pixels: Vec<u32>,
    },
    FilePaths(Vec<String>),
}

impl ClipPayload {
    #[inline]
    pub fn kind(&self) -> ClipKind {
        match self {
            Self::Text(_) => ClipKind::Text,
            Self::Image { .. } => ClipKind::Image,
            Self::FilePaths(_) => ClipKind::FilePaths,
        }
    }

    /// Formats the payload as a plain text string for legacy text consumers.
    pub fn to_plain_text(&self) -> String {
        match self {
            Self::Text(s) => s.clone(),
            Self::Image { w, h, .. } => format!("[Image {}x{}]", w, h),
            Self::FilePaths(paths) => paths.join("\n"),
        }
    }
}

/// One entry in the 20-slot system clipboard history ring.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipHistoryItem {
    pub id: u64,
    pub kind: ClipKind,
    pub preview: String,
    pub payload: ClipPayload,
    pub pinned: bool,
}

#[derive(Clone)]
struct ClipState {
    current: ClipPayload,
    history: Vec<ClipHistoryItem>,
    next_id: u64,
}

impl ClipState {
    const fn new() -> Self {
        Self {
            current: ClipPayload::Text(String::new()),
            history: Vec::new(),
            next_id: 1,
        }
    }

    fn push_payload(&mut self, payload: ClipPayload, preview: String, record_history: bool) {
        self.current = payload.clone();
        if !record_history {
            return;
        }
        if let Some(pos) = self.history.iter().position(|item| item.payload == payload) {
            if pos > 0 {
                let mut existing = self.history.remove(pos);
                existing.preview = preview;
                self.history.insert(0, existing);
            } else {
                self.history[0].preview = preview;
            }
            return;
        }
        if self.history.len() >= MAX_CLIP_HISTORY {
            let Some(evict_idx) = self.history.iter().rposition(|item| !item.pinned) else {
                return;
            };
            self.history.remove(evict_idx);
        }
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        if self.next_id == 0 {
            self.next_id = 1;
        }
        let kind = payload.kind();
        self.history.insert(
            0,
            ClipHistoryItem {
                id,
                kind,
                preview,
                payload,
                pinned: false,
            },
        );
    }
}

struct ClipLock {
    locked: AtomicBool,
    inner: UnsafeCell<ClipState>,
}

unsafe impl Sync for ClipLock {}

static CLIP: ClipLock = ClipLock {
    locked: AtomicBool::new(false),
    inner: UnsafeCell::new(ClipState::new()),
};

struct IrqGuard<'a> {
    lock: &'a ClipLock,
    saved_if: bool,
}

impl<'a> IrqGuard<'a> {
    fn acquire(lock: &'a ClipLock) -> Self {
        let rflags: u64;
        unsafe {
            asm!("pushfq", "pop {}", out(reg) rflags, options(nomem, preserves_flags));
        }
        let saved_if = (rflags & 0x200) != 0;
        cpu::cli();
        while lock
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        Self { lock, saved_if }
    }

    #[inline]
    fn state_mut(&mut self) -> &mut ClipState {
        unsafe { &mut *self.lock.inner.get() }
    }
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        if self.saved_if {
            cpu::sti();
        }
    }
}

fn make_text_preview(text: &str) -> String {
    let mut out = String::new();
    let mut chars = 0usize;
    let mut prev_ws = true;
    for ch in text.chars() {
        let norm = match ch {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        };
        if norm == ' ' {
            if prev_ws {
                continue;
            }
            prev_ws = true;
        } else {
            prev_ws = false;
        }
        if chars >= 44 {
            out.push_str("...");
            break;
        }
        out.push(norm);
        chars += 1;
    }
    let trimmed = out.trim_end();
    if trimmed.is_empty() {
        String::from("(whitespace)")
    } else {
        String::from(trimmed)
    }
}

fn make_image_preview(w: usize, h: usize, label: &str) -> String {
    let clean = label.trim();
    if clean.is_empty() {
        format!("Image {}x{}", w, h)
    } else {
        format!("{} ({}x{})", clean, w, h)
    }
}

fn make_files_preview(paths: &[String]) -> String {
    let Some(first) = paths.first() else {
        return String::from("(0 files)");
    };
    let base = first.rsplit('/').next().unwrap_or(first.as_str());
    if paths.len() == 1 {
        String::from(base)
    } else {
        format!("{} (+{})", base, paths.len() - 1)
    }
}

/// Replaces the global OS clipboard contents with `text`.
pub fn set(text: &str) {
    let preview = if text.is_empty() {
        String::new()
    } else {
        make_text_preview(text)
    };
    let payload = ClipPayload::Text(String::from(text));
    let mut g = IrqGuard::acquire(&CLIP);
    g.state_mut().push_payload(payload, preview, !text.is_empty());
}

/// Returns a clone of the current global OS clipboard text.
pub fn get() -> String {
    let mut g = IrqGuard::acquire(&CLIP);
    g.state_mut().current.to_plain_text()
}

/// Stores an ARGB/XRGB pixel image into the global OS clipboard and 20-slot history ring.
#[allow(dead_code)]
pub fn set_image(w: usize, h: usize, pixels: Vec<u32>, label: &str) {
    if w == 0 || h == 0 || pixels.is_empty() {
        return;
    }
    let preview = make_image_preview(w, h, label);
    let payload = ClipPayload::Image { w, h, pixels };
    let mut g = IrqGuard::acquire(&CLIP);
    g.state_mut().push_payload(payload, preview, true);
}

/// Stores one or more filesystem paths into the global OS clipboard and 20-slot history ring.
#[allow(dead_code)]
pub fn set_files(paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let preview = make_files_preview(&paths);
    let payload = ClipPayload::FilePaths(paths);
    let mut g = IrqGuard::acquire(&CLIP);
    g.state_mut().push_payload(payload, preview, true);
}

/// Returns a clone of the active typed [`ClipPayload`].
#[allow(dead_code)]
pub fn get_payload() -> ClipPayload {
    let mut g = IrqGuard::acquire(&CLIP);
    g.state_mut().current.clone()
}

/// Returns a newest-first snapshot of all entries in the 20-slot clipboard history ring.
#[allow(dead_code)]
pub fn history_snapshot() -> Vec<ClipHistoryItem> {
    let mut g = IrqGuard::acquire(&CLIP);
    g.state_mut().history.clone()
}

/// Selects history slot `idx`, promotes it to the top of the ring, updates the active clipboard,
/// and returns its cloned [`ClipPayload`].
#[allow(dead_code)]
pub fn select_history(idx: usize) -> Option<ClipPayload> {
    let mut g = IrqGuard::acquire(&CLIP);
    let st = g.state_mut();
    if idx >= st.history.len() {
        return None;
    }
    if idx > 0 {
        let item = st.history.remove(idx);
        st.history.insert(0, item);
    }
    let payload = st.history[0].payload.clone();
    st.current = payload.clone();
    Some(payload)
}

/// Toggles the pinned flag on history slot `idx` and returns the resulting pinned state.
#[allow(dead_code)]
pub fn toggle_pin(idx: usize) -> bool {
    let mut g = IrqGuard::acquire(&CLIP);
    let st = g.state_mut();
    if let Some(item) = st.history.get_mut(idx) {
        item.pinned = !item.pinned;
        item.pinned
    } else {
        false
    }
}

/// Clears all unpinned entries from the history ring while preserving pinned items.
#[allow(dead_code)]
pub fn clear_unpinned() {
    let mut g = IrqGuard::acquire(&CLIP);
    let st = g.state_mut();
    st.history.retain(|item| item.pinned);
    if let Some(top) = st.history.first() {
        st.current = top.payload.clone();
    } else {
        st.current = ClipPayload::Text(String::new());
    }
}

/// Verifies v87.0.0 rich clipboard payloads (`Text`, `Image`, `FilePaths`), deduplication,
/// 20-slot wraparound pin preservation, `select_history`, `toggle_pin`, and `clear_unpinned`.
#[allow(dead_code)]
pub fn clipboard_v74_selftest() -> bool {
    let saved = {
        let mut g = IrqGuard::acquire(&CLIP);
        let prev = g.state_mut().clone();
        *g.state_mut() = ClipState::new();
        prev
    };

    let mut ok = true;

    // 1. Text set/get backward compatibility + deduplication
    set("pinned-token");
    set("pinned-token");
    let snap1 = history_snapshot();
    ok &= get() == "pinned-token"
        && get_payload() == ClipPayload::Text(String::from("pinned-token"))
        && snap1.len() == 1
        && snap1[0].kind == ClipKind::Text;

    // 2. Pin slot 0 and verify it survives 22 additional pushes past MAX_CLIP_HISTORY (20)
    ok &= toggle_pin(0);
    for n in 1..=22u32 {
        let s = format!("entry-{:02}", n);
        set(&s);
    }
    let snap_ring = history_snapshot();
    ok &= snap_ring.len() == MAX_CLIP_HISTORY
        && snap_ring
            .iter()
            .any(|it| it.pinned && it.payload == ClipPayload::Text(String::from("pinned-token")))
        && get() == "entry-22";

    // 3. Rich Image payload
    set_image(4, 3, vec![0x0028_C840; 12], "Capture");
    let img_ok = match get_payload() {
        ClipPayload::Image { w, h, ref pixels } => {
            w == 4 && h == 3 && pixels.len() == 12 && pixels[0] == 0x0028_C840
        }
        _ => false,
    };
    ok &= img_ok && get() == "[Image 4x3]";

    // 4. Rich FilePaths payload
    set_files(vec![
        String::from("/disk/report.pdf"),
        String::from("/disk/photo.bmp"),
    ]);
    let files_ok = match get_payload() {
        ClipPayload::FilePaths(ref paths) => {
            paths.len() == 2 && paths[0] == "/disk/report.pdf" && paths[1] == "/disk/photo.bmp"
        }
        _ => false,
    };
    ok &= files_ok && get().contains("/disk/report.pdf");

    // 5. select_history promotes pinned item back to top and restores active clipboard
    let snap_before_sel = history_snapshot();
    let pinned_pos = snap_before_sel
        .iter()
        .position(|it| it.pinned && it.payload == ClipPayload::Text(String::from("pinned-token")));
    if let Some(pos) = pinned_pos {
        let restored = select_history(pos);
        ok &= restored == Some(ClipPayload::Text(String::from("pinned-token")))
            && get() == "pinned-token"
            && history_snapshot().first().map(|it| it.pinned) == Some(true);
    } else {
        ok = false;
    }

    // 6. clear_unpinned preserves pinned item only and toggle_pin unpins cleanly
    clear_unpinned();
    let after_clear = history_snapshot();
    ok &= after_clear.len() == 1 && after_clear[0].pinned;
    ok &= !toggle_pin(0);
    clear_unpinned();
    ok &= history_snapshot().is_empty() && get().is_empty();

    // Restore original clipboard state cleanly
    {
        let mut g = IrqGuard::acquire(&CLIP);
        *g.state_mut() = saved;
    }

    ok
}
