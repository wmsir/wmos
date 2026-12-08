use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::arch::pit;
use crate::drivers::keyboard::KeyEvent;
use crate::fs;
use crate::gfx::clipboard;
use crate::gfx::color::{self, Color, Theme, ThemePalette};
use crate::gfx::fb::Framebuffer;
use crate::gfx::{font, i18n, icons};
use crate::gfx::ime::PinyinIme;
use crate::gfx::plugin::UiPluginId;
use crate::gfx::png;
use crate::gfx::shortcuts;
use crate::gfx::ui::{BORDER_W, Window};
use crate::gfx::wallpaper::{self, WallpaperImage};
use crate::iot::{self, DeviceKind};
use crate::license;
use crate::net::{self, httpd};
use crate::pkg::{self, LaunchResult};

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

pub enum PaintAction {
    SetWallpaper(String),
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

        let save_x = ox + 256;
        if save_x + 44 < ox + cw {
            draw_button(fb, save_x, size_y, 42, 18, "Save", color::ACCENT);
        }

        let bg_x = ox + 302;
        if bg_x + 54 < ox + cw {
            draw_button(fb, bg_x, size_y, 52, 18, "SetBG", color::DOT_GREEN);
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
    ) -> (bool, Option<PaintAction>) {
        if !left && !right {
            self.last_pt = None;
            return (false, None);
        }

        let (ox, oy) = win.client_origin();
        if just_pressed && left && my >= oy && my < oy + TOOLBAR_H {
            for i in 0..SWATCH_COLORS.len() {
                let sx = ox + 8 + i * 24;
                let sy = oy + 5;
                if mx >= sx && mx < sx + 18 && my >= sy && my < sy + 18 {
                    self.active_swatch = i;
                    return (true, None);
                }
            }
            let size_x = ox + 158;
            let size_y = oy + 5;
            if mx >= size_x && mx < size_x + 32 && my >= size_y && my < size_y + 18 {
                self.brush_radius = if self.brush_radius <= 1 { 3 } else { 1 };
                return (true, None);
            }
            let clr_x = ox + 198;
            if mx >= clr_x && mx < clr_x + 52 && my >= size_y && my < size_y + 18 {
                self.clear_canvas();
                return (true, None);
            }
            let save_x = ox + 256;
            if mx >= save_x && mx < save_x + 42 && my >= size_y && my < size_y + 18 {
                let bmp = wallpaper::encode_bmp_24(PAINT_CANVAS_W, PAINT_CANVAS_H, &self.canvas);
                let _ = fs::write("home/wmos/Pictures/paint.bmp", &bmp);
                let p_bytes = png::encode_png_rgb(PAINT_CANVAS_W, PAINT_CANVAS_H, &self.canvas);
                let _ = fs::write("home/wmos/Pictures/paint.png", &p_bytes);
                if fs::is_disk_mounted() && !fs::is_disk_readonly() {
                    let _ = fs::write("/disk/paint.bmp", &bmp);
                    let _ = fs::write("/disk/paint.png", &p_bytes);
                }
                return (true, None);
            }
            let bg_x = ox + 302;
            if mx >= bg_x && mx < bg_x + 52 && my >= size_y && my < size_y + 18 {
                let p_bytes = png::encode_png_rgb(PAINT_CANVAS_W, PAINT_CANVAS_H, &self.canvas);
                let _ = fs::write("home/wmos/Pictures/paint.png", &p_bytes);
                if fs::is_disk_mounted() && !fs::is_disk_readonly() {
                    let _ = fs::write("/disk/paint.png", &p_bytes);
                }
                return (
                    true,
                    Some(PaintAction::SetWallpaper(String::from(
                        "home/wmos/Pictures/paint.png",
                    ))),
                );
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
                return (true, None);
            }
        }

        self.last_pt = None;
        (false, None)
    }
}

pub struct NotepadApp {
    filename: String,
    read_only: bool,
    text: String,
    ime: PinyinIme,
    status: &'static str,
}

impl NotepadApp {
    pub fn new() -> Self {
        let text = fs::read_to_string("notes.txt").unwrap_or_default();
        Self {
            filename: String::from("notes.txt"),
            read_only: false,
            text,
            ime: PinyinIme::new(),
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
        if ev == KeyEvent::CtrlSpace {
            self.ime.toggle();
            self.status = if self.ime.is_enabled() { "IME:拼音" } else { "IME:EN" };
            return true;
        }
        if self.ime.is_enabled() {
            match ev {
                KeyEvent::Escape if !self.ime.buffer().is_empty() => {
                    self.ime.clear();
                    return true;
                }
                KeyEvent::Backspace if !self.ime.buffer().is_empty() => {
                    return self.ime.backspace();
                }
                KeyEvent::Char(b) if b.is_ascii_lowercase() => {
                    if self.ime.push_char(b) {
                        return true;
                    }
                }
                KeyEvent::Char(b @ b'1'..=b'9') if !self.ime.buffer().is_empty() => {
                    if let Some(ch) = self.ime.select_digit((b - b'0') as usize) {
                        self.text.push(ch);
                        self.status = "Modified";
                        return true;
                    }
                }
                KeyEvent::Char(b' ') | KeyEvent::Enter if !self.ime.buffer().is_empty() => {
                    if let Some(ch) = self.ime.commit_first() {
                        self.text.push(ch);
                        self.status = "Modified";
                        return true;
                    }
                }
                _ => {}
            }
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
            KeyEvent::Ctrl(b'c') => {
                clipboard::set(&self.text);
                self.status = "Copied";
                true
            }
            KeyEvent::Ctrl(b'v') => {
                let clip = clipboard::get();
                if clip.is_empty() {
                    false
                } else {
                    self.text.push_str(&clip);
                    self.status = "Pasted";
                    true
                }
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
            draw_button(fb, ox + 104, by, 44, 18, i18n::tr("Load", "加载"), color::TASKBAR_TAB_INACTIVE);
            draw_button(fb, ox + 154, by, 44, 18, i18n::tr("Save", "保存"), color::TASKBAR_TAB_ACTIVE);
            draw_button(fb, ox + 204, by, 50, 18, i18n::tr("Clear", "清空"), color::TASKBAR_TAB_INACTIVE);
        }

        let status_w = font::text_width(self.status);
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
        let ime_h = if self.ime.is_enabled() { 24usize } else { 0usize };
        let eh = ch.saturating_sub(TOOLBAR_H + 12 + ime_h);
        if ew < 24 || eh < 24 {
            return;
        }

        fb.fill_rect(ex, ey, ew, eh, color::TERM_BG);
        fb.draw_rect_outline(ex, ey, ew, eh, 1, color::WIN_BORDER);

        let text_x = ex + 8;
        let text_y = ey + 8;
        let max_text_w = ew.saturating_sub(16);
        let line_step = 15usize;
        let max_rows = eh.saturating_sub(12) / line_step;
        if max_text_w < 16 || max_rows == 0 {
            return;
        }

        let mut wrapped: Vec<String> = Vec::new();
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for ch_val in self.text.chars() {
            if ch_val == '\n' {
                wrapped.push(cur);
                cur = String::new();
                cur_w = 0;
            } else {
                let cw_px = font::char_width(ch_val);
                if cur_w + cw_px > max_text_w && !cur.is_empty() {
                    wrapped.push(cur);
                    cur = String::new();
                    cur_w = 0;
                }
                cur.push(ch_val);
                cur_w += cw_px;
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
                let cx = text_x + font::text_width(last_line).min(max_text_w.saturating_sub(8));
                let cy = text_y + row_idx * line_step;
                fb.draw_char(cx, cy, '_', color::TERM_CYAN, None);
            }
        }

        if self.ime.is_enabled() {
            let iy = ey + eh + 3;
            fb.fill_rect(ex, iy, ew, 20, color::WIN_TITLE_INACTIVE);
            fb.draw_rect_outline(ex, iy, ew, 20, 1, color::ACCENT_BRIGHT);
            let mut cands_fmt = String::new();
            for (ci, cch) in self.ime.candidates().chars().take(6).enumerate() {
                cands_fmt.push_str(&format!(" {}.{}", ci + 1, cch));
            }
            let ime_line = if self.ime.buffer().is_empty() {
                String::from("[拼] 输入小写拼音选字 (Ctrl+Space 切英文)")
            } else {
                format!("[拼] {} ->{}", self.ime.buffer(), cands_fmt)
            };
            fb.draw_str_clipped(ex + 6, iy + 6, ew.saturating_sub(12), &ime_line, color::TERM_CYAN, None);
        }
    }
}

pub enum FilesAction {
    OpenFile(String),
    OpenMedia(String),
    LaunchPkg(String),
    ExecElf(String),
    SetWallpaper(String),
    PinShortcut(String),
    OpenShortcut(String),
    InstallPkg(String),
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
const FINDER_PREVIEW_H: usize = 46;
const FINDER_SIDEBAR_ITEMS: [(&str, &str); 10] = [
    ("All Root", ""),
    ("Desktop", "home/wmos/Desktop"),
    ("Home", "home/wmos"),
    ("Documents", "home/wmos/Documents"),
    ("Pictures", "home/wmos/Pictures"),
    ("Movies", "home/wmos/Movies"),
    ("Downloads", "home/wmos/Downloads"),
    ("Apps", "Applications"),
    ("Disk", "disk"),
    ("Trash", ".Trash"),
];

pub struct FilesApp {
    cwd: String,
    entries: Vec<FinderItem>,
    selected: Option<usize>,
    scroll: usize,
    view_grid: bool,
    clipboard_src: Option<String>,
    renaming: bool,
    rename_buf: String,
    thumb_cache: Option<(String, WallpaperImage)>,
    last_click: Option<(usize, u64)>,
    next_note_id: usize,
    next_dir_id: usize,
    status: String,
}

impl FilesApp {
    pub fn new() -> Self {
        let mut app = Self {
            cwd: String::new(),
            entries: Vec::new(),
            selected: None,
            scroll: 0,
            view_grid: false,
            clipboard_src: None,
            renaming: false,
            rename_buf: String::new(),
            thumb_cache: None,
            last_click: None,
            next_note_id: 1,
            next_dir_id: 1,
            status: String::from("Ready"),
        };
        app.refresh();
        app
    }

    #[inline]
    pub fn is_renaming(&self) -> bool {
        self.renaming
    }

    pub fn navigate_to(&mut self, dir: &str) {
        self.cwd = String::from(dir.trim().trim_matches('/'));
        self.selected = None;
        self.last_click = None;
        self.renaming = false;
        self.refresh();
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
                    self.cwd = item.full_path;
                    self.selected = None;
                    self.last_click = None;
                    self.refresh();
                    self.status = String::from("Opened dir");
                    return (true, None);
                }
                if item.is_lnk {
                    self.status = format!("Open {}", item.name);
                    return (true, Some(FilesAction::OpenShortcut(item.full_path)));
                }
                let low = item.name.to_ascii_lowercase();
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

    pub fn refresh(&mut self) {
        self.entries.clear();
        if self.cwd == "disk" {
            for entry in fs::list_disk() {
                let short = entry.name.strip_prefix("disk/").unwrap_or(&entry.name);
                let is_img = wallpaper::is_image_path(short);
                self.entries.push(FinderItem {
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
                self.entries.push(FinderItem {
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
                self.entries.push(FinderItem {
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
                        self.entries.push(FinderItem {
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
                        self.entries.push(FinderItem {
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
        self.update_thumb_cache();
    }

    pub fn handle_key(&mut self, ev: KeyEvent) -> bool {
        if !self.renaming {
            return false;
        }
        match ev {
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

        // Top toolbar
        let by = oy + 5;
        if my >= by && my < by + 18 {
            // [<] Up dir
            if mx >= ox + 6 && mx < ox + 28 {
                self.renaming = false;
                if let Some((parent, _)) = self.cwd.rsplit_once('/') {
                    self.cwd = String::from(parent);
                } else {
                    self.cwd.clear();
                }
                self.selected = None;
                self.refresh();
                self.status = String::from("Up");
                return (true, None);
            }
            // [Open]
            if mx >= ox + 32 && mx < ox + 70 {
                return self.open_selected();
            }
            // [+Dir]
            if mx >= ox + 74 && mx < ox + 112 {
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
            if mx >= ox + 116 && mx < ox + 154 {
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
            if mx >= ox + 158 && mx < ox + 196 {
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
            if mx >= ox + 200 && mx < ox + 244 {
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
            if mx >= ox + 248 && mx < ox + 282 {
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
            if mx >= ox + 286 && mx < ox + 332 {
                if let Some(idx) = self.selected {
                    if let Some(item) = self.entries.get(idx).cloned() {
                        if self.cwd == ".Trash" {
                            match fs::restore_from_trash(&item.name, "") {
                                Ok(dest) => {
                                    self.refresh();
                                    self.status = format!("Restored {}", dest);
                                }
                                Err(e) => self.status = String::from(e),
                            }
                            return (true, None);
                        }
                        if item.is_app {
                            let _ = pkg::remove(&item.name);
                            self.refresh();
                            self.status = format!("Removed {}", item.name);
                            return (true, None);
                        }
                        if item.is_dir {
                            match fs::rmdir(&item.full_path) {
                                Ok(()) => {
                                    self.refresh();
                                    self.status = String::from("Removed dir");
                                }
                                Err(_) => self.status = String::from("Non-empty"),
                            }
                            return (true, None);
                        }
                        if item.is_disk && is_disk_readonly_path(&item.full_path) {
                            self.status = String::from("Protected");
                            return (true, None);
                        }
                        match fs::move_to_trash(&item.full_path) {
                            Ok(_) => {
                                self.refresh();
                                self.status = String::from("Moved to Trash");
                            }
                            Err(e) => self.status = String::from(e),
                        }
                        return (true, None);
                    }
                }
                return (false, None);
            }
            // [Grid/List]
            let view_x = ox + cw.saturating_sub(50);
            if mx >= view_x && mx < view_x + 44 {
                self.view_grid = !self.view_grid;
                self.status = String::from(if self.view_grid { "Grid view" } else { "List view" });
                return (true, None);
            }
        }

        // Left Sidebar hit test
        let sb_top = oy + TOOLBAR_H + 1;
        if mx >= ox && mx < ox + FINDER_SIDEBAR_W && my >= sb_top {
            let row = (my - (sb_top + 18)) / 20;
            if my >= sb_top + 18 && row < FINDER_SIDEBAR_ITEMS.len() {
                self.cwd = String::from(FINDER_SIDEBAR_ITEMS[row].1);
                self.selected = None;
                self.renaming = false;
                self.refresh();
                self.status = format!("{}", FINDER_SIDEBAR_ITEMS[row].0);
                return (true, None);
            }
        }

        // Quick Look bottom bar action button ([Set BG] / [+DT])
        let ex = ox + FINDER_SIDEBAR_W + 6;
        let ey = oy + TOOLBAR_H + 6;
        let ew = cw.saturating_sub(FINDER_SIDEBAR_W + 12);
        let eh = ch.saturating_sub(TOOLBAR_H + FINDER_PREVIEW_H + 14);
        let py = ey + eh + 4;
        let ph = ch.saturating_sub(TOOLBAR_H + eh + 14);
        if ph >= 28 && !self.renaming && my >= py + 4 && my < py + ph - 4 {
            if let Some(item) = self.selected.and_then(|i| self.entries.get(i)).cloned() {
                if item.is_img && mx >= ex + ew.saturating_sub(66) && mx < ex + ew - 6 {
                    self.status = format!("BG -> {}", item.name);
                    return (true, Some(FilesAction::SetWallpaper(item.full_path)));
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

        // Main file area hit test
        if mx >= ex && mx < ex + ew && my >= ey + 4 && my < ey + eh {
            if self.view_grid {
                let cols = 3usize;
                let cell_w = (ew.saturating_sub(8) / cols).max(1);
                let cell_h = 54usize;
                let col = (mx - ex - 4) / cell_w;
                let row = (my - ey - 4) / cell_h;
                let idx = self.scroll + row * cols + col.min(cols - 1);
                if idx < self.entries.len() {
                    let now = pit::ticks();
                    let is_dbl = self
                        .last_click
                        .map_or(false, |(pi, pt)| pi == idx && now.wrapping_sub(pt) <= 50);
                    self.selected = Some(idx);
                    self.update_thumb_cache();
                    self.status = self.entries[idx].name.clone();
                    if is_dbl {
                        self.last_click = None;
                        return self.open_selected();
                    }
                    self.last_click = Some((idx, now));
                    return (true, None);
                }
            } else {
                let row = (my - (ey + 4)) / 16;
                let idx = self.scroll + row;
                if idx < self.entries.len() {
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
                    self.status = if item.is_app {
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
            }
        }

        (false, None)
    }

    pub fn render(&self, fb: &mut Framebuffer, win: &Window, pal: ThemePalette) {
        let (ox, oy) = win.client_origin();
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let ch = (win.y + win.h).saturating_sub(oy + BORDER_W);
        if cw < 180 || ch < 120 {
            return;
        }

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, pal.title_inactive);
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, pal.win_border);

        let by = oy + 5;
        let in_trash = self.cwd == ".Trash";
        draw_button(fb, ox + 6, by, 22, 18, "<", pal.surface_alt);
        draw_button(fb, ox + 32, by, 38, 18, i18n::tr("Open", "打开"), pal.accent);
        draw_button(fb, ox + 74, by, 38, 18, i18n::tr("+Dir", "+目录"), pal.surface_alt);
        draw_button(fb, ox + 116, by, 38, 18, i18n::tr("+New", "+新建"), pal.surface_alt);
        draw_button(fb, ox + 158, by, 38, 18, i18n::tr("Copy", "复制"), pal.surface_alt);
        draw_button(
            fb,
            ox + 200,
            by,
            44,
            18,
            if in_trash { i18n::tr("Empty", "清空") } else { i18n::tr("Paste", "粘贴") },
            pal.surface_alt,
        );
        draw_button(fb, ox + 248, by, 34, 18, i18n::tr("Ren", "改名"), pal.surface_alt);
        draw_button(
            fb,
            ox + 286,
            by,
            46,
            18,
            if in_trash { i18n::tr("Rest", "还原") } else { i18n::tr("Trash", "删除") },
            if in_trash { color::DOT_GREEN } else { pal.surface_alt },
        );
        if cw >= 390 {
            let view_x = ox + cw.saturating_sub(50);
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
        let sb_h = ch.saturating_sub(TOOLBAR_H + 1);
        fb.fill_rect(ox, sb_y, FINDER_SIDEBAR_W, sb_h, pal.surface_alt);
        fb.draw_vline(ox + FINDER_SIDEBAR_W, sb_y, sb_h, pal.win_border);
        fb.draw_str(ox + 8, sb_y + 4, i18n::tr("Favorites", "常用位置"), pal.text_muted, None);
        const FINDER_SIDEBAR_ZH: [&str; FINDER_SIDEBAR_ITEMS.len()] = [
            "根目录", "桌面", "个人主目录", "文稿", "图片壁纸", "影片视频", "下载", "应用程序", "SATA 磁盘", "废纸篓",
        ];
        for (i, &(label, target)) in FINDER_SIDEBAR_ITEMS.iter().enumerate() {
            let iy = sb_y + 18 + i * 20;
            if iy + 18 > oy + ch {
                break;
            }
            let active = self.cwd == target;
            if active {
                fb.fill_rounded_rect(ox + 4, iy, FINDER_SIDEBAR_W - 8, 18, 4, pal.accent);
            }
            let fg = if active { color::WHITE } else { pal.text_primary };
            let shown_lbl = if i18n::is_zh() { FINDER_SIDEBAR_ZH[i] } else { label };
            fb.draw_str_clipped(ox + 8, iy + 5, FINDER_SIDEBAR_W - 14, shown_lbl, fg, None);
        }

        // Main file area
        let ex = ox + FINDER_SIDEBAR_W + 6;
        let ey = oy + TOOLBAR_H + 6;
        let ew = cw.saturating_sub(FINDER_SIDEBAR_W + 12);
        let eh = ch.saturating_sub(TOOLBAR_H + FINDER_PREVIEW_H + 14);
        if ew < 48 || eh < 32 {
            return;
        }
        fb.fill_rect(ex, ey, ew, eh, pal.term_bg);
        fb.draw_rect_outline(ex, ey, ew, eh, 1, pal.win_border);

        if self.view_grid {
            let cols = 3usize;
            let cell_w = (ew.saturating_sub(8) / cols).max(32);
            let cell_h = 54usize;
            let max_rows = eh.saturating_sub(8) / cell_h;
            for (r_idx, item) in self
                .entries
                .iter()
                .skip(self.scroll)
                .take(cols * max_rows)
                .enumerate()
            {
                let idx = self.scroll + r_idx;
                let col = r_idx % cols;
                let row = r_idx / cols;
                let cx = ex + 4 + col * cell_w;
                let cy = ey + 4 + row * cell_h;
                if self.selected == Some(idx) {
                    fb.fill_rounded_rect(cx + 2, cy + 2, cell_w - 4, cell_h - 4, 5, pal.surface_alt);
                    fb.draw_rounded_rect_outline(cx + 2, cy + 2, cell_w - 4, cell_h - 4, 5, pal.accent_bright);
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
                fb.draw_str_centered(cx, cy + 36, cell_w.saturating_sub(4), &item.name, pal.text_primary, None);
            }
        } else {
            let row_h = 16usize;
            let max_rows = eh.saturating_sub(8) / row_h;
            for (r, item) in self
                .entries
                .iter()
                .skip(self.scroll)
                .take(max_rows)
                .enumerate()
            {
                let idx = self.scroll + r;
                let ry = ey + 4 + r * row_h;
                if self.selected == Some(idx) {
                    fb.fill_rect(ex + 2, ry, ew.saturating_sub(4), row_h, color::TASKBAR_TAB_ACTIVE);
                }
                let (tag, tag_col) = if item.is_app {
                    ("[APP ]", pal.accent_bright)
                } else if item.is_img {
                    ("[IMG ]", Color::rgb(236, 72, 153))
                } else if item.is_lnk {
                    ("[LNK ]", color::TERM_CYAN)
                } else if item.is_dir {
                    ("[DIR ]", color::TERM_AMBER)
                } else if item.is_disk {
                    ("[DISK]", color::TERM_CYAN)
                } else {
                    ("[RAM ]", color::TERM_GREEN)
                };
                fb.draw_str(ex + 6, ry + 4, tag, tag_col, None);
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
                let name_max_w = ew.saturating_sub(68 + size_cols * 8);
                fb.draw_str_clipped(ex + 62, ry + 4, name_max_w, &item.name, color::TEXT_PRIMARY, None);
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

        // Bottom Quick Look Preview Bar
        let py = ey + eh + 4;
        let ph = ch.saturating_sub(TOOLBAR_H + eh + 14);
        if ph >= 28 {
            fb.fill_rect(ex, py, ew, ph, pal.surface_alt);
            fb.draw_rect_outline(ex, py, ew, ph, 1, pal.win_border);
            if self.renaming {
                let max_c = ew.saturating_sub(14) / 8;
                let msg = format!("Rename: {}_  (Enter=Save, Esc=Cancel)", self.rename_buf);
                for (ci, ch_val) in msg.chars().take(max_c).enumerate() {
                    fb.draw_char(ex + 6 + ci * 8, py + 8, ch_val, color::TERM_AMBER, None);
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
                    70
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
                    draw_button(fb, ex + ew - 64, py + 9, 58, 22, i18n::tr("Set BG", "设壁纸"), pal.accent);
                } else if !item.is_img && self.cwd != ".Trash" && ew >= 120 {
                    draw_button(fb, ex + ew - 54, py + 9, 48, 22, i18n::tr("+DT", "+桌面"), pal.accent);
                }
            } else {
                fb.draw_str(ex + 6, py + 12, i18n::tr("Empty folder", "空文件夹"), pal.text_muted, None);
            }
        }
    }
}

pub enum AppStoreAction {
    OpenApp(usize),
    OpenFile(String),
    RefreshDesktop,
}

/// Visual macOS App Store & `.app`/`.desktop` bundle installer UI.
pub struct AppStoreApp {
    show_installed_only: bool,
    auto_shortcut: bool,
    scroll: usize,
    status_line: String,
}

impl AppStoreApp {
    pub fn new() -> Self {
        Self {
            show_installed_only: false,
            auto_shortcut: false,
            scroll: 0,
            status_line: String::from("GET/.deb/.dmg | [+DT] pins Desktop (.app + .desktop)"),
        }
    }

    pub fn scroll_by(&mut self, delta: i32) -> bool {
        let total = pkg::catalog().len();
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

        // Tabs row: [Discover] [Installed] [Auto DT: OFF/ON]
        if my >= oy + 5 && my < oy + 23 {
            if mx >= ox + 8 && mx < ox + 80 {
                self.show_installed_only = false;
                return (true, None);
            }
            if mx >= ox + 84 && mx < ox + 162 {
                self.show_installed_only = true;
                return (true, None);
            }
            if mx >= ox + 166 && mx < ox + 266 {
                self.auto_shortcut = !self.auto_shortcut;
                self.status_line = String::from(if self.auto_shortcut {
                    "Auto-create Desktop shortcut on GET: ON"
                } else {
                    "Auto-create Desktop shortcut on GET: OFF"
                });
                return (true, None);
            }
        }

        let card_x = ox + 8;
        let card_w = cw.saturating_sub(16);
        let card_y0 = oy + TOOLBAR_H + 6;
        let card_h = 44usize;
        let max_cards = ch.saturating_sub(TOOLBAR_H + 46) / card_h;

        let catalog = pkg::catalog();
        let mut shown_idx = 0usize;
        for spec in catalog.iter().skip(self.scroll) {
            let inst = pkg::is_installed(spec.id);
            if self.show_installed_only && !inst {
                continue;
            }
            if shown_idx >= max_cards {
                break;
            }
            let cy = card_y0 + shown_idx * card_h;
            shown_idx += 1;
            let btn_y = cy + 10;
            if my >= btn_y && my < btn_y + 20 {
                if !inst {
                    let gx = card_x + card_w - 60;
                    if mx >= gx && mx < gx + 52 {
                        match pkg::install(spec.id) {
                            Ok(p) => {
                                if self.auto_shortcut {
                                    let _ = shortcuts::add_package(spec.id, None);
                                }
                                self.status_line = format!("Installed /{}", p.bundle_path);
                                return (true, Some(AppStoreAction::RefreshDesktop));
                            }
                            Err(e) => {
                                self.status_line = String::from(e);
                                return (true, None);
                            }
                        }
                    }
                } else {
                    let ox_open = card_x + card_w - 146;
                    let ox_dt = card_x + card_w - 94;
                    let ox_del = card_x + card_w - 42;
                    if mx >= ox_open && mx < ox_open + 46 {
                        match pkg::launch(spec.id) {
                            Ok(LaunchResult::Output(txt)) => {
                                let first = txt.lines().next().unwrap_or("Launched");
                                self.status_line = String::from(first);
                                return (true, None);
                            }
                            Ok(LaunchResult::OpenApp(app_idx)) => {
                                self.status_line = format!("Opened {}", spec.display_name);
                                return (true, Some(AppStoreAction::OpenApp(app_idx)));
                            }
                            Ok(LaunchResult::OpenFile(f)) => {
                                self.status_line = format!("Opening {}", f);
                                return (true, Some(AppStoreAction::OpenFile(f)));
                            }
                            Err(e) => {
                                self.status_line = String::from(e);
                                return (true, None);
                            }
                        }
                    }
                    if mx >= ox_dt && mx < ox_dt + 46 {
                        if shortcuts::has_package_shortcut(spec.id) {
                            match shortcuts::remove(spec.id) {
                                Ok(()) => {
                                    self.status_line = format!("Unpinned {} from Desktop", spec.id);
                                    return (true, Some(AppStoreAction::RefreshDesktop));
                                }
                                Err(e) => {
                                    self.status_line = String::from(e);
                                    return (true, None);
                                }
                            }
                        } else {
                            match shortcuts::add_package(spec.id, None) {
                                Ok(_) => {
                                    self.status_line = format!("Pinned {} -> Desktop", spec.display_name);
                                    return (true, Some(AppStoreAction::RefreshDesktop));
                                }
                                Err(e) => {
                                    self.status_line = String::from(e);
                                    return (true, None);
                                }
                            }
                        }
                    }
                    if mx >= ox_del && mx < ox_del + 36 {
                        match pkg::remove(spec.id) {
                            Ok(()) => {
                                self.status_line = format!("Removed {}", spec.bundle_name);
                                return (true, Some(AppStoreAction::RefreshDesktop));
                            }
                            Err(e) => {
                                self.status_line = String::from(e);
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

        fb.fill_rect(ox, oy, cw, ch, pal.win_bg);
        fb.fill_rect(ox, oy, cw, TOOLBAR_H, pal.title_inactive);
        fb.draw_hline(ox, oy + TOOLBAR_H, cw, pal.win_border);

        draw_button(
            fb,
            ox + 8,
            oy + 5,
            72,
            18,
            i18n::tr("Discover", "精选"),
            if !self.show_installed_only { pal.accent } else { pal.surface_alt },
        );
        draw_button(
            fb,
            ox + 84,
            oy + 5,
            78,
            18,
            i18n::tr("Installed", "已安装"),
            if self.show_installed_only { pal.accent } else { pal.surface_alt },
        );
        if cw >= 290 {
            draw_button(
                fb,
                ox + 166,
                oy + 5,
                100,
                18,
                if self.auto_shortcut {
                    i18n::tr("AutoDT: ON", "自动桌面:开")
                } else {
                    i18n::tr("AutoDT: OFF", "自动桌面:关")
                },
                if self.auto_shortcut { color::DOT_GREEN } else { pal.surface_alt },
            );
        }

        let badge = format!("{}/{}", pkg::installed().len(), pkg::catalog().len());
        let bw = badge.len() * 8;
        if cw > 276 + bw {
            fb.draw_str(ox + cw - bw - 8, oy + 10, &badge, pal.accent_bright, None);
        }

        let card_x = ox + 8;
        let card_w = cw.saturating_sub(16);
        let card_y0 = oy + TOOLBAR_H + 6;
        let card_h = 44usize;
        let max_cards = ch.saturating_sub(TOOLBAR_H + 46) / card_h;

        let mut shown = 0usize;
        for spec in pkg::catalog().iter().skip(self.scroll) {
            let inst = pkg::is_installed(spec.id);
            if self.show_installed_only && !inst {
                continue;
            }
            if shown >= max_cards {
                break;
            }
            let cy = card_y0 + shown * card_h;
            shown += 1;

            fb.fill_rounded_rect(card_x, cy, card_w, card_h - 4, 8, pal.surface_alt);
            fb.draw_rounded_rect_outline_alpha(card_x, cy, card_w, card_h - 4, 8, color::WHITE, 28);

            icons::draw_pkg_icon(fb, card_x + 7, cy + 4, 32, spec.id);

            let disp = if i18n::is_zh() { spec.display_name_zh } else { spec.display_name };
            let desc = if i18n::is_zh() { spec.description_zh } else { spec.description };
            let title = format!("{} v{} [{}]", disp, spec.version, spec.category);
            let reserve = if inst { 200 } else { 114 };
            let max_title_w = card_w.saturating_sub(reserve);
            fb.draw_str_clipped(card_x + 46, cy + 7, max_title_w, &title, pal.text_primary, None);
            fb.draw_str_clipped(card_x + 46, cy + 23, max_title_w, desc, pal.text_muted, None);

            if !inst {
                draw_button(fb, card_x + card_w - 60, cy + 10, 52, 20, i18n::tr("GET", "获取"), pal.accent);
            } else {
                let pinned = shortcuts::has_package_shortcut(spec.id);
                draw_button(fb, card_x + card_w - 146, cy + 10, 46, 20, i18n::tr("OPEN", "打开"), color::DOT_GREEN);
                draw_button(
                    fb,
                    card_x + card_w - 94,
                    cy + 10,
                    46,
                    20,
                    if pinned { i18n::tr("ON DT", "已钉") } else { i18n::tr("+DT", "+桌面") },
                    if pinned { color::TERM_AMBER } else { pal.accent },
                );
                draw_button(fb, card_x + card_w - 42, cy + 10, 36, 20, i18n::tr("DEL", "卸载"), color::DOT_RED);
            }
        }

        // Live output strip
        let fy = oy + ch.saturating_sub(32);
        fb.fill_rounded_rect(ox + 8, fy, cw.saturating_sub(16), 24, 6, pal.term_bg);
        fb.draw_rounded_rect_outline_alpha(ox + 8, fy, cw.saturating_sub(16), 24, 6, pal.win_border, 180);
        fb.draw_str_clipped(ox + 14, fy + 8, cw.saturating_sub(28), &self.status_line, color::TERM_CYAN, None);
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
        let orange = Color::rgb(255, 159, 10);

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
                let bg = if col == 3 || (row == 4 && col == 2) {
                    orange
                } else if row == 0 {
                    pal.title_active.lighten(18)
                } else {
                    pal.surface_alt
                };
                let fg = if col == 3 || (row == 4 && col == 2) {
                    color::WHITE
                } else {
                    pal.text_primary
                };
                fb.fill_rounded_gradient_v(bx, by, bw, bh, 8, bg.lighten(12), bg.darken(8));
                fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, 8, color::WHITE, 32);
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
    SetWallpaper(&'static str),
    CycleWallpaperFit,
    ToggleLocale,
    ToggleHttpd,
}

/// Interactive macOS-style System Settings panel for Pluggable UI, Appearance, Wallpaper, Language, and Services.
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
        let cw = win.w.saturating_sub(BORDER_W * 2);
        let x0 = ox + 14;
        let ui_gap = 6usize;
        let ui_pill_w = (cw.saturating_sub(28 + ui_gap * 5) / UiPluginId::ALL.len()).clamp(50, 74);
        let pill_w = 88usize;
        let gap = 8usize;

        // Row 1: UI Shell Plugin (6 shells: macOS, iPadOS, iOS, Classic, TTY, Kiosk)
        if my >= oy + 24 && my < oy + 44 {
            for (idx, &plugin_id) in UiPluginId::ALL.iter().enumerate() {
                let px = x0 + idx * (ui_pill_w + ui_gap);
                if mx >= px && mx < px + ui_pill_w {
                    return Some(SettingsAction::SetUiPlugin(plugin_id));
                }
            }
        }

        // Row 2: Appearance Theme (y = oy + 68 .. oy + 88)
        let themes = [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber];
        if my >= oy + 68 && my < oy + 88 {
            for (idx, &th) in themes.iter().enumerate() {
                let px = x0 + idx * (pill_w + gap);
                if mx >= px && mx < px + pill_w {
                    return Some(SettingsAction::SetTheme(th));
                }
            }
        }

        // Row 3: 4x2 Visual Wallpaper Photo Gallery (y = oy + 114..140 and oy + 146..172)
        let card_gap = 6usize;
        let card_w = (cw.saturating_sub(28 + card_gap * 3) / 4).clamp(64, 118);
        let card_h = 26usize;
        for (idx, &preset) in wallpaper::PRESETS.iter().enumerate() {
            let col = idx % 4;
            let row = idx / 4;
            let px = x0 + col * (card_w + card_gap);
            let py = oy + 114 + row * (card_h + 6);
            if mx >= px && mx < px + card_w && my >= py && my < py + card_h {
                return Some(SettingsAction::SetWallpaper(preset));
            }
        }

        // Row 3c: Wallpaper Fit & Language Toggle (y = oy + 178 .. oy + 200)
        if my >= oy + 178 && my < oy + 200 {
            if mx >= x0 && mx < x0 + 100 {
                return Some(SettingsAction::CycleWallpaperFit);
            }
            if mx >= x0 + 106 && mx < x0 + 210 {
                return Some(SettingsAction::ToggleLocale);
            }
        }

        // Row 4: Optional HTTP Backend toggle (y = oy + 224 .. oy + 244)
        if my >= oy + 224 && my < oy + 244 && mx >= x0 && mx < x0 + 220 {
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
        let ui_gap = 6usize;
        let ui_pill_w = (cw.saturating_sub(28 + ui_gap * 5) / UiPluginId::ALL.len()).clamp(50, 74);
        let pill_w = 88usize;
        let gap = 8usize;

        fb.draw_str(x0, oy + 8, i18n::tr("1. Apple Device & UI Shell (F2):", "1. 苹果多形态与可插拔外壳 (F2):"), pal.text_primary, None);
        let ui_labels = ["macOS", "iPadOS", "iOS 18", "Classic", "TTY", "Kiosk"];
        for (idx, &pid) in UiPluginId::ALL.iter().enumerate() {
            let px = x0 + idx * (ui_pill_w + ui_gap);
            if px + ui_pill_w > ox + cw - 4 {
                break;
            }
            let sel = pid == active_ui;
            let bg = if sel { pal.accent } else { pal.surface_alt };
            let fg = if sel { color::WHITE } else { pal.text_primary };
            fb.fill_rounded_rect(px, oy + 24, ui_pill_w, 20, 5, bg);
            fb.draw_rounded_rect_outline(px, oy + 24, ui_pill_w, 20, 5, pal.win_border);
            fb.draw_str_centered(px, oy + 30, ui_pill_w, ui_labels[idx], fg, None);
        }

        fb.draw_str(x0, oy + 52, i18n::tr("2. Appearance Theme (F3):", "2. 外观与配色主题 (F3):"), pal.text_primary, None);
        let themes = [Theme::Dark, Theme::Light, Theme::Ocean, Theme::Amber];
        for (idx, &th) in themes.iter().enumerate() {
            let px = x0 + idx * (pill_w + gap);
            if px + pill_w > ox + cw - 8 {
                break;
            }
            let sel = th == active_theme;
            let bg = if sel { pal.accent } else { pal.surface_alt };
            let fg = if sel { color::WHITE } else { pal.text_primary };
            fb.fill_rounded_rect(px, oy + 68, pill_w, 20, 5, bg);
            fb.draw_rounded_rect_outline(px, oy + 68, pill_w, 20, 5, pal.win_border);
            fb.draw_str_centered(px, oy + 74, pill_w, th.name(), fg, None);
        }

        fb.draw_str(
            x0,
            oy + 96,
            i18n::tr(
                "3. Photo Wallpaper (.jpg/.png/.gif/.bmp/.tga/.ppm, 4K):",
                "3. 相片壁纸图库 (.jpg/.png/.gif/.bmp/.tga/.ppm, 支持4K):",
            ),
            pal.text_primary,
            None,
        );
        let wp_info = wallpaper::info();
        let card_gap = 6usize;
        let card_w = (cw.saturating_sub(28 + card_gap * 3) / 4).clamp(64, 118);
        let card_h = 26usize;
        let wp_labels = [
            "Sequoia", "Sonoma", "Aurora", "Ocean", "Cupertino", "Alpine JPG", "4K UHD", "Gradient",
        ];
        for (idx, &preset) in wallpaper::PRESETS.iter().enumerate() {
            let col = idx % 4;
            let row = idx / 4;
            let px = x0 + col * (card_w + card_gap);
            let py = oy + 114 + row * (card_h + 6);
            if px + card_w > ox + cw - 8 {
                continue;
            }
            let sel = if preset == "gradient" {
                !wp_info.is_image
            } else {
                wp_info.source.ends_with(&format!("{}.bmp", preset))
                    || wp_info.source.ends_with(&format!("{}.png", preset))
                    || wp_info.source.ends_with(&format!("{}.jpg", preset))
                    || (preset == "4k" && wp_info.source.ends_with("sequoia_4k.jpg"))
                    || (preset == "alpine" && wp_info.source.ends_with("alpine_sunset.jpg"))
            };
            wallpaper::render_preset_swatch(fb, preset, px + 1, py + 1, card_w - 2, card_h - 2);
            fb.fill_rect_alpha(px + 2, py + card_h - 13, card_w - 4, 11, Color::rgb(10, 14, 22), 165);
            let lbl = wp_labels.get(idx).copied().unwrap_or(preset);
            fb.draw_str_centered(px, py + card_h - 12, card_w, lbl, color::WHITE, None);
            if sel {
                fb.draw_rounded_rect_outline(px, py, card_w, card_h, 6, pal.accent);
                fb.draw_rounded_rect_outline(px + 1, py + 1, card_w - 2, card_h - 2, 5, color::WHITE);
            } else {
                fb.draw_rounded_rect_outline(px, py, card_w, card_h, 6, pal.win_border);
            }
        }

        let fit_lbl = format!("{}: {}", i18n::tr("Fit", "适配"), wp_info.fit.label());
        fb.fill_rounded_rect(x0, oy + 178, 100, 22, 5, pal.surface_alt);
        fb.draw_rounded_rect_outline(x0, oy + 178, 100, 22, 5, pal.win_border);
        fb.draw_str_centered(x0, oy + 185, 100, fit_lbl.as_str(), pal.text_primary, None);

        let lang_lbl = i18n::tr("Lang: EN", "语言: 中文");
        fb.fill_rounded_rect(x0 + 106, oy + 178, 104, 22, 5, pal.accent);
        fb.draw_rounded_rect_outline(x0 + 106, oy + 178, 104, 22, 5, pal.win_border);
        fb.draw_str_centered(x0 + 106, oy + 185, 104, lang_lbl, color::WHITE, None);

        let wp_desc = if wp_info.is_image {
            let tag = if wp_info.src_width >= 3840 && wp_info.src_height >= 2160 {
                " 4K"
            } else {
                ""
            };
            format!(
                "{} {}x{}{} | {}",
                wp_info.format,
                wp_info.src_width,
                wp_info.src_height,
                tag,
                fb.resolution_tier()
            )
        } else {
            format!("Gradient | {}", fb.resolution_tier())
        };
        fb.draw_str_clipped(x0 + 218, oy + 185, cw.saturating_sub(238), &wp_desc, pal.accent_bright, None);

        fb.draw_str(x0, oy + 208, i18n::tr("4. Optional HTTP Backend (Personal = OFF):", "4. 可选 HTTP 沙箱接口 (个人模式默认关闭):"), pal.text_primary, None);
        let httpd_on = httpd::is_enabled();
        let (btn_lbl, btn_bg) = if httpd_on {
            ("HTTP :8080 [ON] - Click Stop", color::DOT_GREEN)
        } else {
            ("HTTP :8080 [OFF] - Click Start", pal.surface_alt)
        };
        let btn_w = 220usize.min(cw.saturating_sub(28));
        fb.fill_rounded_rect(x0, oy + 224, btn_w, 20, 5, btn_bg);
        fb.draw_rounded_rect_outline(x0, oy + 224, btn_w, 20, 5, pal.win_border);
        let fg = if httpd_on { color::WHITE } else { pal.text_primary };
        fb.draw_str(x0 + 8, oy + 230, btn_lbl, fg, None);

        if ch >= 285 {
            fb.draw_hline(x0, oy + 252, cw.saturating_sub(28), pal.win_border);
            let lic = license::info();
            let line1 = format!(
                "About: WMOS v27.0.0 x86_64 | {}x{} ({})",
                fb.width(),
                fb.height(),
                fb.resolution_tier()
            );
            let line2 = format!("HWID : {} | {} | {}", lic.hw_id, lic.tier.as_str(), i18n::current().code());
            fb.draw_str(x0, oy + 260, line1.as_str(), pal.accent_bright, None);
            fb.draw_str(x0, oy + 276, line2.as_str(), pal.text_muted, None);
        }
    }
}
