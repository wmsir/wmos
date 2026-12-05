use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::plugin::UiPluginId;
use crate::gfx::ui::{BORDER_W, Window};
use crate::iot::{self, DeviceKind};
use crate::license;
use crate::net::{self, httpd};

const TOOLBAR_H: usize = 28;

pub const PAINT_CANVAS_W: usize = 360;
pub const PAINT_CANVAS_H: usize = 220;
const PAINT_BG: Color = Color::rgb(245, 247, 250);

const SWATCH_COLORS: [Color; 6] = [
    Color::rgb(24, 28, 38),
    color::DOT_RED,
    color::DOT_YELLOW,
    color::DOT_GREEN,
    color::TERM_CYAN,
    color::ACCENT,
];

fn is_disk_readonly_path(name: &str) -> bool {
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

pub struct PaintApp {
    canvas: Vec<Color>,
    active_swatch: usize,
    brush_radius: usize,
    last_pt: Option<(isize, isize)>,
}

impl PaintApp {
    pub fn new() -> Self {
        Self {
            canvas: alloc::vec![PAINT_BG; PAINT_CANVAS_W * PAINT_CANVAS_H],
            active_swatch: 5,
            brush_radius: 1,
            last_pt: None,
        }
    }

    fn clear_canvas(&mut self) {
        self.canvas.fill(PAINT_BG);
    }

    fn plot_canvas_brush(&mut self, cx: isize, cy: isize, radius: isize, col: Color) {
        for oy in (cy - radius)..=(cy + radius) {
            if oy < 0 || oy >= PAINT_CANVAS_H as isize {
                continue;
            }
            for ox in (cx - radius)..=(cx + radius) {
                if ox < 0 || ox >= PAINT_CANVAS_W as isize {
                    continue;
                }
                self.canvas[oy as usize * PAINT_CANVAS_W + ox as usize] = col;
            }
        }
    }

    fn stroke_canvas(
        &mut self,
        x0: isize,
        y0: isize,
        x1: isize,
        y1: isize,
        radius: usize,
        col: Color,
    ) {
        let dx = (x1 - x0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let dy = -(y1 - y0).abs();
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut x = x0;
        let mut y = y0;
        let r = radius as isize;

        loop {
            self.plot_canvas_brush(x, y, r, col);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    fn canvas_viewport(win: &Window) -> Option<(usize, usize, usize, usize)> {
        let (ox, oy) = win.client_origin();
        let cx = ox + 8;
        let cy = oy + TOOLBAR_H + 6;
        let max_w = win.w.saturating_sub(BORDER_W * 2 + 16);
        let max_h = (win.y + win.h).saturating_sub(cy + 8);
        let vw = PAINT_CANVAS_W.min(max_w);
        let vh = PAINT_CANVAS_H.min(max_h);
        if vw < 16 || vh < 16 {
            None
        } else {
            Some((cx, cy, vw, vh))
        }
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 32 || ch < TOOLBAR_H + 16 {
            return;
        }

        fb.fill_rect(ox, oy, cw, ch, color::WIN_BG);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, color::WIN_TITLE_INACTIVE);
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, color::WIN_BORDER);

        for (i, &col) in SWATCH_COLORS.iter().enumerate() {
            let sx = ox + 8 + i * 24;
            let sy = oy + 5;
            if sx + 18 >= ox + cw {
                break;
            }
            fb.fill_rect(sx, sy, 18, 18, col);
            let border = if i == self.active_swatch {
                color::TEXT_PRIMARY
            } else {
                color::WIN_BORDER
            };
            fb.draw_rect_outline(sx, sy, 18, 18, 1, border);
        }

        let size_x = ox + 158;
        let size_y = oy + 5;
        if size_x + 36 < ox + cw {
            let size_label = if self.brush_radius <= 1 { "[S]" } else { "[L]" };
            draw_button(fb, size_x, size_y, 32, 18, size_label, color::TASKBAR_TAB_ACTIVE);
        }

        let clr_x = ox + 198;
        if clr_x + 56 < ox + cw {
            draw_button(fb, clr_x, size_y, 52, 18, "Clear", color::TASKBAR_TAB_INACTIVE);
        }

        if let Some((cx, cy, vw, vh)) = Self::canvas_viewport(win) {
            fb.draw_rect_outline(cx - 1, cy - 1, vw + 2, vh + 2, 1, color::WIN_BORDER);
            for py in 0..vh {
                let row_off = py * PAINT_CANVAS_W;
                for px in 0..vw {
                    fb.put_pixel(cx + px, cy + py, self.canvas[row_off + px]);
                }
            }
        }
    }

    pub fn handle_mouse(
        &mut self,
        win: &Window,
        mx: usize,
        my: usize,
        left: bool,
        right: bool,
        just_pressed: bool,
    ) -> bool {
        if !left && !right {
            self.last_pt = None;
            return false;
        }

        let (ox, oy) = win.client_origin();
        if just_pressed && left && my >= oy && my < oy + TOOLBAR_H {
            for i in 0..SWATCH_COLORS.len() {
                let sx = ox + 8 + i * 24;
                let sy = oy + 5;
                if mx >= sx && mx < sx + 18 && my >= sy && my < sy + 18 {
                    self.active_swatch = i;
                    return true;
                }
            }
            let size_x = ox + 158;
            let size_y = oy + 5;
            if mx >= size_x && mx < size_x + 32 && my >= size_y && my < size_y + 18 {
                self.brush_radius = if self.brush_radius <= 1 { 3 } else { 1 };
                return true;
            }
            let clr_x = ox + 198;
            if mx >= clr_x && mx < clr_x + 52 && my >= size_y && my < size_y + 18 {
                self.clear_canvas();
                return true;
            }
        }

        if let Some((cx, cy, vw, vh)) = Self::canvas_viewport(win) {
            if mx >= cx && mx < cx + vw && my >= cy && my < cy + vh {
                let lx = (mx - cx) as isize;
                let ly = (my - cy) as isize;
                let col = if right {
                    PAINT_BG
                } else {
                    SWATCH_COLORS[self.active_swatch]
                };
                let rad = if right { 3 } else { self.brush_radius };
                let (px0, py0) = self.last_pt.unwrap_or((lx, ly));
                self.stroke_canvas(px0, py0, lx, ly, rad, col);
                self.last_pt = Some((lx, ly));
                return true;
            }
        }

        self.last_pt = None;
        false
    }
}

pub struct NotepadApp {
    filename: String,
    read_only: bool,
    text: String,
    status: &'static str,
}

impl NotepadApp {
    pub fn new() -> Self {
        let text = fs::read_to_string("notes.txt").unwrap_or_default();
        Self {
            filename: String::from("notes.txt"),
            read_only: false,
            text,
            status: "Loaded",
        }
    }

    pub fn open_file(&mut self, name: &str) {
        let clean = name.trim().trim_start_matches('/');
        self.filename = String::from(clean);
        self.read_only = is_disk_readonly_path(clean);
        self.text = fs::read_to_string(clean).unwrap_or_default();
        self.status = if self.read_only { "ReadOnly" } else { "Loaded" };
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        if self.read_only {
            return false;
        }
        match ev {
            KeyEvent::Char(b) if (0x20..=0x7E).contains(&b) => {
                self.text.push(b as char);
                self.status = "Modified";
                true
            }
            KeyEvent::Enter => {
                self.text.push('\n');
                self.status = "Modified";
                true
            }
            KeyEvent::Backspace => {
                if self.text.pop().is_some() {
                    self.status = "Modified";
                    true
                } else {
                    false
                }
            }
            KeyEvent::Tab => {
                self.text.push_str("  ");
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
        let by = oy + 5;
        if my < by || my >= by + 18 {
            return false;
        }
        let load_x = ox + 104;
        let save_x = ox + 154;
        let clear_x = ox + 204;

        if mx >= load_x && mx < load_x + 44 {
            self.text = fs::read_to_string(self.filename.as_str()).unwrap_or_default();
            self.status = if self.read_only { "ReadOnly" } else { "Loaded" };
            return true;
        }
        if mx >= save_x && mx < save_x + 44 {
            if self.read_only {
                self.status = "ReadOnly";
                return true;
            }
            match fs::write(self.filename.as_str(), self.text.as_bytes()) {
                Ok(_) => {
                    crate::serial_println!(
                        "[wmos] notepad saved {} ({} B)",
                        self.filename,
                        self.text.len()
                    );
                    self.status = "Saved";
                }
                Err(_) => {
                    self.status = "Error";
                }
            }
            return true;
        }
        if mx >= clear_x && mx < clear_x + 50 {
            if self.read_only {
                self.status = "ReadOnly";
                return true;
            }
            self.text.clear();
            self.status = "Cleared";
            return true;
        }
        false
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window, blink: bool) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 64 || ch < TOOLBAR_H + 24 {
            return;
        }

        fb.fill_rect(ox, oy, cw, ch, color::WIN_BG);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, color::WIN_TITLE_INACTIVE);
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, color::WIN_BORDER);

        let short_name = self
            .filename
            .rsplit('/')
            .next()
            .unwrap_or(self.filename.as_str());
        for (i, ch_val) in short_name.chars().take(11).enumerate() {
            fb.draw_char(ox + 8 + i * 8, oy + 10, ch_val, color::TERM_CYAN, None);
        }

        let by = oy + 5;
        if ox + 258 < ox + cw {
            draw_button(fb, ox + 104, by, 44, 18, "Load", color::TASKBAR_TAB_INACTIVE);
            draw_button(fb, ox + 154, by, 44, 18, "Save", color::TASKBAR_TAB_ACTIVE);
            draw_button(fb, ox + 204, by, 50, 18, "Clear", color::TASKBAR_TAB_INACTIVE);
        }

        let status_w = self.status.len() * 8;
        if cw > 268 + status_w {
            let st_col = match self.status {
                "Saved" => color::TERM_GREEN,
                "Modified" | "ReadOnly" => color::TERM_AMBER,
                _ => color::TEXT_MUTED,
            };
            fb.draw_str(ox + cw - status_w - 8, oy + 10, self.status, st_col, None);
        }

        let ex = ox + 6;
        let ey = oy + TOOLBAR_H + 6;
        let ew = cw.saturating_sub(12);
        let eh = ch.saturating_sub(TOOLBAR_H + 12);
        if ew < 24 || eh < 24 {
            return;
        }

        fb.fill_rect(ex, ey, ew, eh, color::TERM_BG);
        fb.draw_rect_outline(ex, ey, ew, eh, 1, color::WIN_BORDER);

        let text_x = ex + 8;
        let text_y = ey + 8;
        let max_cols = ew.saturating_sub(16) / 8;
        let line_step = 14usize;
        let max_rows = eh.saturating_sub(12) / line_step;
        if max_cols == 0 || max_rows == 0 {
            return;
        }

        let mut wrapped: Vec<String> = Vec::new();
        let mut cur = String::new();
        for ch_val in self.text.chars() {
            if ch_val == '\n' {
                wrapped.push(cur);
                cur = String::new();
            } else {
                if cur.len() >= max_cols {
                    wrapped.push(cur);
                    cur = String::new();
                }
                cur.push(ch_val);
            }
        }
        wrapped.push(cur);

        let skip = wrapped.len().saturating_sub(max_rows);
        let mut row_idx = 0usize;
        for (i, line) in wrapped.iter().skip(skip).enumerate() {
            let y = text_y + i * line_step;
            fb.draw_str(text_x, y, line.as_str(), color::TEXT_PRIMARY, None);
            row_idx = i;
        }

        if blink && !self.read_only {
            if let Some(last_line) = wrapped.last() {
                let cx = text_x + last_line.len().min(max_cols.saturating_sub(1)) * 8;
                let cy = text_y + row_idx * line_step;
                fb.draw_char(cx, cy, '_', color::TERM_CYAN, None);
            }
        }
    }
}

pub enum FilesAction {
    OpenFile(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FilesFilter {
    All,
    Home,
    Disk,
}

pub struct FilesApp {
    entries: Vec<(String, bool, bool, usize)>,
    filter: FilesFilter,
    selected: Option<usize>,
    scroll: usize,
    next_note_id: usize,
    status: &'static str,
}

impl FilesApp {
    pub fn new() -> Self {
        let mut app = Self {
            entries: Vec::new(),
            filter: FilesFilter::All,
            selected: None,
            scroll: 0,
            next_note_id: 1,
            status: "Ready",
        };
        app.refresh();
        app
    }

    pub fn refresh(&mut self) {
        self.entries.clear();
        if self.filter == FilesFilter::All {
            for dir in fs::list_dirs() {
                self.entries.push((dir, false, true, 0));
            }
        }
        if self.filter != FilesFilter::Disk {
            for entry in fs::list() {
                if self.filter == FilesFilter::Home && !entry.name.starts_with("home/") {
                    continue;
                }
                self.entries.push((entry.name, false, false, entry.size));
            }
        }
        if self.filter != FilesFilter::Home {
            for entry in fs::list_disk() {
                self.entries.push((entry.name, true, false, entry.size));
            }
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
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);

        let by = oy + 5;
        if my >= by && my < by + 18 {
            if mx >= ox + 8 && mx < ox + 52 {
                if let Some(idx) = self.selected {
                    if let Some((name, _, is_dir, _)) = self.entries.get(idx) {
                        if *is_dir {
                            self.status = "Directory";
                            return (true, None);
                        }
                        self.status = "Opened";
                        return (true, Some(FilesAction::OpenFile(name.clone())));
                    }
                }
                return (false, None);
            }
            if mx >= ox + 58 && mx < ox + 98 {
                loop {
                    let candidate = format!("note_{}.txt", self.next_note_id);
                    self.next_note_id += 1;
                    if fs::read(candidate.as_str()).is_none() {
                        let _ = fs::write(candidate.as_str(), b"New note\n");
                        self.refresh();
                        self.selected = self
                            .entries
                            .iter()
                            .position(|(n, is_disk, is_dir, _)| !*is_disk && !*is_dir && n == &candidate);
                        self.status = "Created";
                        return (true, None);
                    }
                }
            }
            if mx >= ox + 104 && mx < ox + 144 {
                if let Some(idx) = self.selected {
                    if let Some((name, is_disk, is_dir, _)) = self.entries.get(idx).cloned() {
                        if is_dir {
                            match fs::rmdir(name.as_str()) {
                                Ok(()) => {
                                    self.refresh();
                                    self.status = "Removed dir";
                                }
                                Err(_) => {
                                    self.status = "Non-empty";
                                }
                            }
                            return (true, None);
                        }
                        if is_disk && is_disk_readonly_path(name.as_str()) {
                            self.status = "Protected";
                            return (true, None);
                        }
                        match fs::remove(name.as_str()) {
                            Ok(()) => {
                                self.refresh();
                                self.status = "Deleted";
                            }
                            Err(_) => {
                                self.status = "Protected";
                            }
                        }
                        return (true, None);
                    }
                }
                return (false, None);
            }
            if mx >= ox + 150 && mx < ox + 214 {
                self.refresh();
                self.status = "Refreshed";
                return (true, None);
            }
            if mx >= ox + 220 && mx < ox + 266 {
                self.filter = match self.filter {
                    FilesFilter::All => FilesFilter::Home,
                    FilesFilter::Home => FilesFilter::Disk,
                    FilesFilter::Disk => FilesFilter::All,
                };
                self.refresh();
                self.status = match self.filter {
                    FilesFilter::All => "All",
                    FilesFilter::Home => "Home",
                    FilesFilter::Disk => "Disk",
                };
                return (true, None);
            }
        }

        let ex = ox + 6;
        let ey = oy + TOOLBAR_H + 6;
        let ew = cw.saturating_sub(12);
        let eh = ch.saturating_sub(TOOLBAR_H + 12);
        if mx >= ex && mx < ex + ew && my >= ey + 4 && my < ey + eh {
            let row = (my - (ey + 4)) / 16;
            let idx = self.scroll + row;
            if idx < self.entries.len() {
                self.selected = Some(idx);
                self.status = if self.entries[idx].2 {
                    "Directory"
                } else if self.entries[idx].1 {
                    if is_disk_readonly_path(self.entries[idx].0.as_str()) {
                        "Protected"
                    } else {
                        "FAT32 RW"
                    }
                } else {
                    "RAMFS"
                };
                return (true, None);
            }
        }

        (false, None)
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 64 || ch < TOOLBAR_H + 24 {
            return;
        }

        fb.fill_rect(ox, oy, cw, ch, color::WIN_BG);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, color::WIN_TITLE_INACTIVE);
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, color::WIN_BORDER);

        let by = oy + 5;
        let scope_lbl = match self.filter {
            FilesFilter::All => "All",
            FilesFilter::Home => "Home",
            FilesFilter::Disk => "Disk",
        };
        if ox + 270 < ox + cw {
            draw_button(fb, ox + 8, by, 44, 18, "Open", color::TASKBAR_TAB_ACTIVE);
            draw_button(fb, ox + 58, by, 40, 18, "New", color::TASKBAR_TAB_INACTIVE);
            draw_button(fb, ox + 104, by, 40, 18, "Del", color::TASKBAR_TAB_INACTIVE);
            draw_button(fb, ox + 150, by, 64, 18, "Refresh", color::TASKBAR_TAB_INACTIVE);
            draw_button(fb, ox + 220, by, 46, 18, scope_lbl, color::ACCENT);
        }

        let badge = format!("{} | {}", self.entries.len(), self.status);
        let bw = badge.len() * 8;
        if cw > 274 + bw {
            let bcol = if self.status == "Protected" || self.status == "Non-empty" {
                color::TERM_AMBER
            } else {
                color::TERM_CYAN
            };
            fb.draw_str(ox + cw - bw - 8, oy + 10, badge.as_str(), bcol, None);
        }

        let ex = ox + 6;
        let ey = oy + TOOLBAR_H + 6;
        let ew = cw.saturating_sub(12);
        let eh = ch.saturating_sub(TOOLBAR_H + 12);
        if ew < 32 || eh < 24 {
            return;
        }

        fb.fill_rect(ex, ey, ew, eh, color::TERM_BG);
        fb.draw_rect_outline(ex, ey, ew, eh, 1, color::WIN_BORDER);

        let row_h = 16usize;
        let max_rows = eh.saturating_sub(8) / row_h;
        let max_cols = ew.saturating_sub(16) / 8;

        for (r, (name, is_disk, is_dir, size)) in
            self.entries.iter().skip(self.scroll).take(max_rows).enumerate()
        {
            let idx = self.scroll + r;
            let ry = ey + 4 + r * row_h;
            if self.selected == Some(idx) {
                fb.fill_rect(ex + 2, ry, ew.saturating_sub(4), row_h, color::TASKBAR_TAB_ACTIVE);
            }

            let (tag, tag_col) = if *is_dir {
                ("[DIR ]", color::TERM_AMBER)
            } else if *is_disk {
                ("[DISK]", color::TERM_CYAN)
            } else {
                ("[RAM ]", color::TERM_GREEN)
            };
            fb.draw_str(ex + 6, ry + 4, tag, tag_col, None);

            let size_str = if *is_dir {
                String::from("<dir>")
            } else if *size >= 1024 {
                format!("{}K", size / 1024)
            } else {
                format!("{}B", size)
            };
            let size_cols = size_str.len();
            let name_cols = max_cols.saturating_sub(8 + size_cols);
            for (ci, ch_val) in name.chars().take(name_cols).enumerate() {
                fb.draw_char(ex + 6 + (7 + ci) * 8, ry + 4, ch_val, color::TEXT_PRIMARY, None);
            }
            if ew > (size_cols + 2) * 8 {
                fb.draw_str(
                    ex + ew - (size_cols + 1) * 8,
                    ry + 4,
                    size_str.as_str(),
                    color::TEXT_MUTED,
                    None,
                );
            }
        }
    }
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
    fb.fill_rect(x, y, w, h, bg);
    fb.draw_rect_outline(x, y, w, h, 1, color::WIN_BORDER);
    let text_w = label.len() * 8;
    let tx = x + w.saturating_sub(text_w) / 2;
    let ty = y + h.saturating_sub(8) / 2;
    fb.draw_str(tx, ty, label, color::TEXT_PRIMARY, None);
}

pub struct IotApp {
    status: String,
}

impl IotApp {
    pub fn new() -> Self {
        Self {
            status: String::from("Ready"),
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

        let by = oy + 5;
        if my >= by && my < by + 18 {
            if mx >= ox + 140 && mx < ox + 188 {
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
            if mx >= ox + 194 && mx < ox + 258 {
                self.status = String::from("Refreshed");
                return true;
            }
        }

        let ex = ox + 6;
        let ey = oy + TOOLBAR_H + 6;
        let ew = cw.saturating_sub(12);
        let eh = ch.saturating_sub(TOOLBAR_H + 12);
        if ew < 130 || eh < 48 {
            return false;
        }

        let row_h = 56usize;
        let max_rows = eh.saturating_sub(8) / row_h;
        let devices = iot::list();
        for (i, dev) in devices.iter().take(max_rows).enumerate() {
            let ry = ey + 4 + i * row_h;
            let toggle_x = ex + ew - 68;
            if mx >= toggle_x && mx < toggle_x + 60 && my >= ry + 5 && my < ry + 23 {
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
            if dev.kind == DeviceKind::UartMcu {
                let temp_x = ex + ew - 120;
                if mx >= temp_x && mx < temp_x + 46 && my >= ry + 5 && my < ry + 23 {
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

    pub fn render(&self, fb: &mut Framebuffer, win: &Window) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 64 || ch < TOOLBAR_H + 32 {
            return;
        }

        fb.fill_rect(ox, oy, cw, ch, color::WIN_BG);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, color::WIN_TITLE_INACTIVE);
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, color::WIN_BORDER);

        let ip_label = if net::is_up() {
            let cfg = net::config();
            format!("IP {}.{}.{}.{}", cfg.ip[0], cfg.ip[1], cfg.ip[2], cfg.ip[3])
        } else {
            String::from("Net: Offline")
        };
        for (i, ch_val) in ip_label.chars().take(16).enumerate() {
            fb.draw_char(ox + 8 + i * 8, oy + 10, ch_val, color::TERM_CYAN, None);
        }

        let by = oy + 5;
        if ox + 262 < ox + cw {
            draw_button(fb, ox + 140, by, 48, 18, "DHCP", color::TASKBAR_TAB_ACTIVE);
            draw_button(fb, ox + 194, by, 64, 18, "Refresh", color::TASKBAR_TAB_INACTIVE);
        }

        let max_st_chars = cw.saturating_sub(268) / 8;
        if max_st_chars > 0 {
            let st_len = self.status.len().min(max_st_chars);
            let sx = ox + cw - st_len * 8 - 8;
            for (i, ch_val) in self.status.chars().take(st_len).enumerate() {
                fb.draw_char(sx + i * 8, oy + 10, ch_val, color::TERM_GREEN, None);
            }
        }

        let ex = ox + 6;
        let ey = oy + TOOLBAR_H + 6;
        let ew = cw.saturating_sub(12);
        let eh = ch.saturating_sub(TOOLBAR_H + 12);
        if ew < 48 || eh < 48 {
            return;
        }

        fb.fill_rect(ex, ey, ew, eh, color::TERM_BG);
        fb.draw_rect_outline(ex, ey, ew, eh, 1, color::WIN_BORDER);

        let row_h = 56usize;
        let max_rows = eh.saturating_sub(8) / row_h;
        let devices = iot::list();
        for (i, dev) in devices.iter().take(max_rows).enumerate() {
            let ry = ey + 4 + i * row_h;
            fb.fill_rect(ex + 4, ry + 2, ew.saturating_sub(8), row_h - 4, color::WIN_BG);
            fb.draw_rect_outline(ex + 4, ry + 2, ew.saturating_sub(8), row_h - 4, 1, color::WIN_BORDER);

            let badge = if dev.on { "[ON ]" } else { "[OFF]" };
            let badge_col = if dev.on { color::TERM_GREEN } else { color::TEXT_MUTED };
            fb.draw_str(ex + 10, ry + 9, badge, badge_col, None);

            let name_max = ew.saturating_sub(196) / 8;
            for (ci, ch_val) in dev.name.chars().take(name_max).enumerate() {
                fb.draw_char(ex + 56 + ci * 8, ry + 9, ch_val, color::TEXT_PRIMARY, None);
            }

            if ew >= 140 {
                let toggle_x = ex + ew - 68;
                draw_button(
                    fb,
                    toggle_x,
                    ry + 6,
                    60,
                    18,
                    "Toggle",
                    color::TASKBAR_TAB_ACTIVE,
                );
                if dev.kind == DeviceKind::UartMcu && ew >= 190 {
                    let temp_x = ex + ew - 120;
                    draw_button(
                        fb,
                        temp_x,
                        ry + 6,
                        46,
                        18,
                        "Temp",
                        color::TASKBAR_TAB_INACTIVE,
                    );
                }
            }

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
                    "UDP  {}.{}.{}.{}:{}",
                    dev.ip[0], dev.ip[1], dev.ip[2], dev.ip[3], dev.port
                ),
                DeviceKind::UartMcu => format!("UART COM2 {:#x} {}", dev.port, dev.target),
            };
            let reply = if dev.last_reply.is_empty() {
                String::from("-")
            } else {
                dev.last_reply.clone()
            };
            let line2 = format!("{} | {}", endpoint, reply);
            let max_cols = ew.saturating_sub(20) / 8;
            for (ci, ch_val) in line2.chars().take(max_cols).enumerate() {
                fb.draw_char(ex + 10 + ci * 8, ry + 32, ch_val, color::TERM_CYAN, None);
            }
        }
    }
}

/// 64-bit integer macOS-style Calculator app (`no_std`, zero floats).
pub struct CalculatorApp {
    acc: i64,
    cur: i64,
    pending_op: Option<char>,
    fresh_input: bool,
    error: bool,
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
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 120 || ch < 180 {
            return false;
        }
        let pad = 10usize;
        let gx0 = ox + pad;
        let gy0 = oy + 52;
        let gw = cw.saturating_sub(pad * 2);
        let gh = ch.saturating_sub(62);
        let cell_w = gw / 4;
        let cell_h = gh / 5;
        if mx < gx0 || my < gy0 || cell_w < 12 || cell_h < 12 {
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
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 120 || ch < 160 {
            return;
        }

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        let pad = 10usize;
        let disp_w = cw.saturating_sub(pad * 2);
        fb.fill_rounded_rect(ox + pad, oy + 8, disp_w, 36, 6, pal.term_bg);
        fb.draw_rounded_rect_outline(ox + pad, oy + 8, disp_w, 36, 6, pal.win_border);

        let disp = if self.error {
            String::from("Error")
        } else {
            format!("{}", self.cur)
        };
        let max_c = disp_w.saturating_sub(16) / 8;
        let shown_c = disp.len().min(max_c);
        let dx = ox + pad + disp_w.saturating_sub(shown_c * 8 + 10);
        for (i, ch_val) in disp.chars().take(max_c).enumerate() {
            fb.draw_char(dx + i * 8, oy + 22, ch_val, color::TEXT_PRIMARY, None);
        }

        let gx0 = ox + pad;
        let gy0 = oy + 52;
        let gw = disp_w;
        let gh = ch.saturating_sub(62);
        let cell_w = gw / 4;
        let cell_h = gh / 5;
        let orange = Color::rgb(245, 158, 11);

        for row in 0..5 {
            for col in 0..4 {
                if row == 4 && col == 3 {
                    continue;
                }
                let tok = CALC_KEYS[row][col];
                let bx = gx0 + col * cell_w + 2;
                let by = gy0 + row * cell_h + 2;
                let bw = if row == 4 && col == 2 {
                    cell_w * 2 - 4
                } else {
                    cell_w.saturating_sub(4)
                };
                let bh = cell_h.saturating_sub(4);
                let bg = if col == 3 || (row == 4 && col == 2) {
                    orange
                } else if row == 0 {
                    pal.title_active
                } else {
                    pal.surface_alt
                };
                let fg = if col == 3 || (row == 4 && col == 2) {
                    color::WHITE
                } else {
                    pal.text_primary
                };
                fb.fill_rounded_rect(bx, by, bw, bh, 5, bg);
                fb.draw_rounded_rect_outline(bx, by, bw, bh, 5, pal.win_border);
                let tx = bx + bw.saturating_sub(tok.len() * 8) / 2;
                let ty = by + bh.saturating_sub(8) / 2;
                fb.draw_str(tx, ty, tok, fg, None);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SettingsAction {
    SetUiPlugin(UiPluginId),
    SetTheme(Theme),
    ToggleHttpd,
}

/// Interactive macOS-style System Settings panel for Pluggable UI, Appearance, and Optional Services.
pub struct SettingsApp;

impl SettingsApp {
    pub fn new() -> Self {
        Self
    }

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
        let (ox, oy) = win.client_origin();
        let x0 = ox + 14;
        let pill_w = 88usize;
        let gap = 8usize;

        // Row 1: UI Shell Plugin (y = oy + 32 .. oy + 54)
        let r1_y = oy + 32;
        if my >= r1_y && my < r1_y + 22 {
            for (idx, &plugin_id) in UiPluginId::ALL.iter().enumerate() {
                let px = x0 + idx * (pill_w + gap);
                if mx >= px && mx < px + pill_w {
                    return Some(SettingsAction::SetUiPlugin(plugin_id));
                }
            }
        }

        // Row 2: Appearance Theme (y = oy + 92 .. oy + 114)
        let r2_y = oy + 92;
        let themes = [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber];
        if my >= r2_y && my < r2_y + 22 {
            for (idx, &th) in themes.iter().enumerate() {
                let px = x0 + idx * (pill_w + gap);
                if mx >= px && mx < px + pill_w {
                    return Some(SettingsAction::SetTheme(th));
                }
            }
        }

        // Row 3: Optional HTTP Backend toggle (y = oy + 152 .. oy + 174)
        let r3_y = oy + 152;
        if my >= r3_y && my < r3_y + 22 && mx >= x0 && mx < x0 + 220 {
            return Some(SettingsAction::ToggleHttpd);
        }

        None
    }

    pub fn render(
        &self,
        fb: &mut Framebuffer,
        win: &Window,
        active_ui: UiPluginId,
        active_theme: Theme,
        pal: ThemePalette,
    ) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 160 || ch < 160 {
            return;
        }

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        let x0 = ox + 14;
        let pill_w = 88usize;
        let gap = 8usize;

        fb.draw_str(x0, oy + 12, "1. Pluggable Desktop UI Shell (F2):", pal.text_primary, None);
        let ui_labels = ["macOS", "Classic", "Terminal", "Kiosk"];
        for (idx, &pid) in UiPluginId::ALL.iter().enumerate() {
            let px = x0 + idx * (pill_w + gap);
            if px + pill_w > ox + cw - 8 {
                break;
            }
            let sel = pid == active_ui;
            let bg = if sel { pal.accent } else { pal.surface_alt };
            let fg = if sel { color::WHITE } else { pal.text_primary };
            fb.fill_rounded_rect(px, oy + 32, pill_w, 22, 5, bg);
            fb.draw_rounded_rect_outline(px, oy + 32, pill_w, 22, 5, pal.win_border);
            let tx = px + pill_w.saturating_sub(ui_labels[idx].len() * 8) / 2;
            fb.draw_str(tx, oy + 39, ui_labels[idx], fg, None);
        }

        fb.draw_str(x0, oy + 72, "2. Appearance Theme (F3):", pal.text_primary, None);
        let themes = [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber];
        for (idx, &th) in themes.iter().enumerate() {
            let px = x0 + idx * (pill_w + gap);
            if px + pill_w > ox + cw - 8 {
                break;
            }
            let sel = th == active_theme;
            let bg = if sel { pal.accent } else { pal.surface_alt };
            let fg = if sel { color::WHITE } else { pal.text_primary };
            fb.fill_rounded_rect(px, oy + 92, pill_w, 22, 5, bg);
            fb.draw_rounded_rect_outline(px, oy + 92, pill_w, 22, 5, pal.win_border);
            let tx = px + pill_w.saturating_sub(th.name().len() * 8) / 2;
            fb.draw_str(tx, oy + 99, th.name(), fg, None);
        }

        fb.draw_str(x0, oy + 132, "3. Optional Backend Service (Personal Mode = OFF):", pal.text_primary, None);
        let httpd_on = httpd::is_enabled();
        let (btn_lbl, btn_bg) = if httpd_on {
            ("HTTP :8080 [ON] - Click Stop", color::DOT_GREEN)
        } else {
            ("HTTP :8080 [OFF] - Click Start", pal.surface_alt)
        };
        let btn_w = 220usize.min(cw.saturating_sub(28));
        fb.fill_rounded_rect(x0, oy + 152, btn_w, 22, 5, btn_bg);
        fb.draw_rounded_rect_outline(x0, oy + 152, btn_w, 22, 5, pal.win_border);
        let fg = if httpd_on { color::WHITE } else { pal.text_primary };
        fb.draw_str(x0 + 8, oy + 159, btn_lbl, fg, None);

        if ch >= 245 {
            fb.draw_hline(x0, oy + 190, cw.saturating_sub(28), pal.win_border);
            let lic = license::info();
            let line1 = format!("About: WMOS v8.0.0 x86_64 | Tier: {}", lic.tier.as_str());
            let line2 = format!("HWID : {} | Mode: {}", lic.hw_id, lic.mode.as_str());
            fb.draw_str(x0, oy + 202, line1.as_str(), pal.accent_bright, None);
            fb.draw_str(x0, oy + 220, line2.as_str(), pal.text_muted, None);
        }
    }
}
