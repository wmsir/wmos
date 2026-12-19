//! Pure-integer Apple macOS-inspired glossy squircle icons, desktop artwork, and menu bar glyphs.

use crate::gfx::color::{self, Color};
use crate::gfx::fb::Framebuffer;
use crate::gfx::shortcuts::{DesktopShortcut, ShortcutTarget};
use crate::gfx::wallpaper;

#[inline]
fn sc(v: usize, size: usize) -> usize {
    (v * size + 21) / 42
}

#[inline]
fn sc_i(v: isize, size: usize) -> isize {
    (v * size as isize + 21) / 42
}

/// Draws a macOS glossy squircle icon container with subtle shadow, vertical gradient, and glass rim.
pub fn draw_squircle_base(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    top: Color,
    bottom: Color,
    with_shadow: bool,
) {
    let r = (size * 22 / 100).max(5);
    if with_shadow {
        fb.fill_rounded_rect_alpha(
            x.saturating_sub(1),
            y + 3,
            size + 2,
            size,
            r + 1,
            Color::rgb(0, 0, 0),
            44,
        );
        fb.fill_rounded_rect_alpha(x, y + 2, size, size, r, Color::rgb(0, 0, 0), 86);
    }
    fb.fill_rounded_gradient_v(x, y, size, size, r, top, bottom);
    // Subtle glossy top specular inner sheen
    if size >= 24 {
        let inset = (r / 2).max(3);
        let span = size.saturating_sub(inset * 2);
        if span > 0 {
            fb.fill_rect_alpha(x + inset, y + 1, span, 1, color::WHITE, 64);
            fb.fill_rect_alpha(x + inset + 1, y + 2, span.saturating_sub(2), 1, color::WHITE, 26);
        }
    }
    fb.draw_rounded_rect_outline_alpha(x, y, size, size, r, color::WHITE, 54);
}

/// Renders one of the 13 built-in macOS-style glossy squircle application icons.
pub fn draw_dock_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize, app_idx: usize) {
    match app_idx {
        0 => draw_icon_monitor(fb, x, y, size),
        1 => draw_icon_terminal(fb, x, y, size),
        2 => draw_icon_finder(fb, x, y, size),
        3 => draw_icon_notes(fb, x, y, size),
        4 => draw_icon_calculator(fb, x, y, size),
        5 => draw_icon_paint(fb, x, y, size),
        6 => draw_icon_appstore(fb, x, y, size),
        7 => draw_icon_settings(fb, x, y, size),
        8 => draw_icon_iot(fb, x, y, size),
        9 => draw_icon_chrome(fb, x, y, size),
        10 => draw_icon_qq(fb, x, y, size),
        11 => draw_icon_media(fb, x, y, size),
        _ => draw_icon_calendar(fb, x, y, size),
    }
}

/// Renders an icon for an installable App Store / `.app` / `.deb` / `.dmg` / `.exe` package.
pub fn draw_pkg_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize, pkg_id: &str) {
    match pkg_id {
        "google-chrome" | "chrome" => draw_icon_chrome(fb, x, y, size),
        "wmos-qq" | "qq" | "chat" => draw_icon_qq(fb, x, y, size),
        "wmos-media" | "media" | "player" | "codec-ffmpeg" | "ffmpeg-universal" => {
            draw_icon_media(fb, x, y, size)
        }
        "wmos-calendar" | "calendar" | "cal" => draw_icon_calendar(fb, x, y, size),
        "worldclock" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(36, 44, 72),
                Color::rgb(18, 22, 38),
                true,
            );
            let cx2 = (x * 2 + size) as isize;
            let cy2 = (y * 2 + size) as isize;
            let r2 = ((size * 36) / 50).max(8) as isize;
            fb.draw_circle_aa(cx2, cy2, r2, Color::rgb(246, 248, 252));
            let cx = x + size / 2;
            let cy = y + size / 2;
            fb.draw_line(
                cx as isize,
                cy as isize,
                (cx + sc(7, size)) as isize,
                (cy - sc(5, size)) as isize,
                0,
                Color::rgb(24, 28, 38),
            );
            fb.draw_line(
                cx as isize,
                cy as isize,
                cx as isize,
                (cy - sc(9, size)) as isize,
                0,
                Color::rgb(24, 28, 38),
            );
            fb.draw_line(
                cx as isize,
                cy as isize,
                (cx - sc(6, size)) as isize,
                (cy + sc(6, size)) as isize,
                0,
                Color::rgb(255, 136, 20),
            );
            fb.draw_circle_aa(cx2, cy2, 3, Color::rgb(255, 136, 20));
        }
        "sysbench" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(14, 116, 144),
                Color::rgb(15, 23, 42),
                true,
            );
            let cx2 = (x * 2 + size) as isize;
            let cy2 = (y * 2 + size + sc(4, size)) as isize;
            let r2 = ((size * 34) / 50).max(8) as isize;
            fb.draw_circle_aa_alpha(cx2, cy2, r2, Color::rgb(56, 189, 248), 75);
            fb.draw_circle_aa(cx2, cy2, r2 - 4, Color::rgb(15, 32, 54));
            let cx = x + size / 2;
            let cy = y + size / 2 + sc(2, size);
            fb.draw_line(
                cx as isize,
                cy as isize,
                (cx + sc(9, size)) as isize,
                (cy - sc(8, size)) as isize,
                0,
                Color::rgb(52, 211, 153),
            );
            fb.draw_circle_aa(cx2, cy2, 4, color::WHITE);
            fb.fill_rounded_rect(
                x + sc(10, size),
                y + sc(31, size),
                sc(22, size),
                sc(4, size).max(2),
                2,
                Color::rgb(56, 189, 248),
            );
        }
        "weather" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(56, 189, 248),
                Color::rgb(29, 108, 224),
                true,
            );
            let sx2 = (x + sc(26, size)) as isize * 2;
            let sy2 = (y + sc(15, size)) as isize * 2;
            fb.draw_circle_aa(sx2, sy2, sc_i(13, size), Color::rgb(253, 224, 71));
            fb.draw_circle_aa_alpha(sx2, sy2, sc_i(16, size), Color::rgb(254, 240, 138), 70);
            let c1x = (x + sc(15, size)) as isize * 2;
            let c2x = (x + sc(22, size)) as isize * 2;
            let c3x = (x + sc(28, size)) as isize * 2;
            let cy_c = (y + sc(25, size)) as isize * 2;
            fb.draw_circle_aa(c1x, cy_c, sc_i(11, size), Color::rgb(248, 250, 255));
            fb.draw_circle_aa(c2x, cy_c - sc_i(5, size), sc_i(13, size), Color::rgb(255, 255, 255));
            fb.draw_circle_aa(c3x, cy_c, sc_i(10, size), Color::rgb(236, 244, 255));
            fb.fill_rounded_rect(
                x + sc(10, size),
                y + sc(24, size),
                sc(22, size),
                sc(7, size).max(4),
                3,
                Color::rgb(245, 249, 255),
            );
        }
        "hello-cli" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(16, 185, 129),
                Color::rgb(6, 95, 70),
                true,
            );
            let inset = sc(9, size);
            let box_s = size.saturating_sub(inset * 2);
            fb.fill_rounded_rect(
                x + inset,
                y + inset,
                box_s,
                box_s,
                4,
                Color::rgb(12, 34, 28),
            );
            fb.draw_rounded_rect_outline_alpha(
                x + inset,
                y + inset,
                box_s,
                box_s,
                4,
                Color::rgb(167, 243, 208),
                200,
            );
            let cx = x + size / 2;
            let cy = y + size / 2;
            fb.draw_line(
                (cx - sc(6, size)) as isize,
                (cy - sc(4, size)) as isize,
                (cx - sc(1, size)) as isize,
                cy as isize,
                0,
                Color::rgb(110, 231, 183),
            );
            fb.draw_line(
                (cx - sc(6, size)) as isize,
                (cy + sc(4, size)) as isize,
                (cx - sc(1, size)) as isize,
                cy as isize,
                0,
                Color::rgb(110, 231, 183),
            );
            fb.fill_rect(cx + sc(1, size), cy + sc(2, size), sc(6, size).max(4), 2, color::WHITE);
        }
        "marknote" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(251, 191, 36),
                Color::rgb(217, 119, 6),
                true,
            );
            let px = x + sc(9, size);
            let py = y + sc(7, size);
            let pw = sc(24, size);
            let ph = sc(28, size);
            fb.fill_rounded_rect(px, py, pw, ph, 3, Color::rgb(255, 253, 248));
            fb.fill_rect(px + sc(15, size), py, sc(5, size).max(3), sc(10, size), color::DOT_RED);
            for i in 0..3usize {
                fb.fill_rect(
                    px + sc(4, size),
                    py + sc(12 + i * 5, size),
                    pw.saturating_sub(sc(8, size)),
                    2,
                    Color::rgb(180, 186, 198),
                );
            }
        }
        "devtools" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(139, 92, 246),
                Color::rgb(76, 29, 149),
                true,
            );
            let cy = (y + size / 2) as isize;
            let lx = (x + sc(11, size)) as isize;
            let rx = (x + sc(31, size)) as isize;
            let d = sc_i(5, size).max(3);
            fb.draw_line(lx + d, cy - d, lx, cy, 0, color::WHITE);
            fb.draw_line(lx, cy, lx + d, cy + d, 0, color::WHITE);
            fb.draw_line(rx - d, cy - d, rx, cy, 0, color::WHITE);
            fb.draw_line(rx, cy, rx - d, cy + d, 0, color::WHITE);
            fb.draw_line(
                (x + sc(23, size)) as isize,
                cy - d - 1,
                (x + sc(19, size)) as isize,
                cy + d + 1,
                0,
                Color::rgb(196, 181, 253),
            );
        }
        "homedash" => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(20, 184, 166),
                Color::rgb(15, 118, 110),
                true,
            );
            let base_y = y + sc(32, size);
            let bw = sc(5, size).max(3);
            let hs = [sc(10, size), sc(18, size), sc(14, size)];
            for (i, &bh) in hs.iter().enumerate() {
                let bx = x + sc(10 + i * 8, size);
                fb.fill_rounded_rect(bx, base_y.saturating_sub(bh), bw, bh, 2, color::WHITE);
            }
        }
        _ => {
            draw_squircle_base(
                fb,
                x,
                y,
                size,
                Color::rgb(99, 102, 241),
                Color::rgb(55, 48, 163),
                true,
            );
            let px = x + sc(11, size);
            let py = y + sc(11, size);
            let ps = sc(20, size);
            fb.fill_rounded_rect(px, py, ps, ps, 4, Color::rgb(224, 231, 255));
            fb.draw_hline(px, py + ps / 2, ps, Color::rgb(99, 102, 241));
            fb.draw_vline(px + ps / 2, py, ps, Color::rgb(99, 102, 241));
        }
    }
}

/// Renders a rich desktop icon (Macintosh HD, Pictures gallery, Wire-Mesh Trash, Aqua Folder, or App).
pub fn draw_desktop_icon(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    sc_item: &DesktopShortcut,
    trash_count: usize,
) {
    if sc_item.id == "disk" {
        draw_icon_disk(fb, x, y, size);
        return;
    }
    if sc_item.id == "trash" {
        draw_icon_trash(fb, x, y, size, trash_count > 0);
        return;
    }
    match &sc_item.target {
        ShortcutTarget::BuiltinApp(idx) => draw_dock_icon(fb, x, y, size, *idx),
        ShortcutTarget::Package(id) => draw_pkg_icon(fb, x, y, size, id),
        ShortcutTarget::Dir(path) => {
            if path == "disk" {
                draw_icon_disk(fb, x, y, size);
            } else if path == ".Trash" {
                draw_icon_trash(fb, x, y, size, trash_count > 0);
            } else if path.ends_with("Pictures") {
                draw_icon_pictures(fb, x, y, size);
            } else {
                draw_icon_folder(fb, x, y, size);
            }
        }
        ShortcutTarget::File(path) => {
            if wallpaper::is_image_path(path) {
                draw_icon_pictures(fb, x, y, size);
            } else if path.ends_with(".elf") {
                draw_pkg_icon(fb, x, y, size, "hello-cli");
            } else {
                draw_icon_document(fb, x, y, size);
            }
        }
    }
}

/// Draws a miniature `28x24` icon for Finder Grid view.
pub fn draw_finder_item_icon(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    is_app: bool,
    is_img: bool,
    is_lnk: bool,
    is_dir: bool,
    is_disk: bool,
) {
    if is_disk && is_dir {
        draw_icon_disk(fb, x, y, 26);
    } else if is_app {
        draw_icon_appstore(fb, x + 1, y, 24);
    } else if is_img {
        draw_icon_pictures(fb, x + 1, y, 24);
    } else if is_dir {
        draw_icon_folder(fb, x, y, 26);
    } else if is_lnk {
        draw_squircle_base(
            fb,
            x + 1,
            y,
            24,
            Color::rgb(56, 189, 248),
            Color::rgb(2, 132, 199),
            false,
        );
        fb.draw_line(
            (x + 8) as isize,
            (y + 16) as isize,
            (x + 17) as isize,
            (y + 7) as isize,
            0,
            color::WHITE,
        );
        fb.draw_hline(x + 12, y + 7, 6, color::WHITE);
        fb.draw_vline(x + 17, y + 7, 6, color::WHITE);
    } else {
        draw_icon_document(fb, x + 2, y, 24);
    }
}

fn draw_icon_monitor(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Brushed slate-silver outer metallic rim around dark emerald oscilloscope screen
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(138, 152, 168),
        Color::rgb(74, 86, 102),
        true,
    );
    let pad = (size / 14).max(2);
    let inner = size.saturating_sub(pad * 2);
    let ir = (inner * 18 / 100).max(3);
    fb.fill_rounded_gradient_v(
        x + pad,
        y + pad,
        inner,
        inner,
        ir,
        Color::rgb(26, 38, 48),
        Color::rgb(12, 18, 26),
    );
    // Faint oscilloscope grid
    let step = (size / 4).max(6);
    for g in 1..4usize {
        fb.fill_rect_alpha(
            x + pad + 2,
            y + g * step,
            inner.saturating_sub(4),
            1,
            Color::rgb(52, 211, 153),
            38,
        );
    }
    // Crisp EKG pulse polyline
    let pts: [(usize, usize); 7] = [
        (5, 22),
        (13, 22),
        (17, 11),
        (22, 31),
        (26, 16),
        (30, 22),
        (37, 22),
    ];
    let glow = Color::rgb(16, 185, 129);
    let core = Color::rgb(134, 239, 172);
    for pair in pts.windows(2) {
        let (x0, y0) = (x + sc(pair[0].0, size), y + sc(pair[0].1, size));
        let (x1, y1) = (x + sc(pair[1].0, size), y + sc(pair[1].1, size));
        fb.draw_line(x0 as isize, y0 as isize, x1 as isize, y1 as isize, 1, glow);
        fb.draw_line(x0 as isize, y0 as isize, x1 as isize, y1 as isize, 0, core);
    }
}

fn draw_icon_terminal(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Silver metallic bezel around obsidian terminal display
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(214, 218, 226),
        Color::rgb(138, 144, 156),
        true,
    );
    let pad = (size / 11).max(3);
    let inner = size.saturating_sub(pad * 2);
    let ir = (inner * 18 / 100).max(3);
    fb.fill_rounded_gradient_v(
        x + pad,
        y + pad,
        inner,
        inner,
        ir,
        Color::rgb(34, 37, 44),
        Color::rgb(16, 18, 22),
    );
    // Crisp `>_` vector strokes
    let gx0 = (x + sc(10, size)) as isize;
    let gy0 = (y + sc(13, size)) as isize;
    let gx1 = (x + sc(17, size)) as isize;
    let gy1 = (y + sc(18, size)) as isize;
    let gy2 = (y + sc(23, size)) as isize;
    fb.draw_line(gx0, gy0, gx1, gy1, 0, color::WHITE);
    fb.draw_line(gx0, gy0 + 1, gx1, gy1 + 1, 0, color::WHITE);
    fb.draw_line(gx0, gy2, gx1, gy1, 0, color::WHITE);
    fb.draw_line(gx0, gy2 + 1, gx1, gy1 + 1, 0, color::WHITE);
    fb.fill_rounded_rect(
        x + sc(20, size),
        y + sc(23, size),
        sc(10, size).max(5),
        sc(3, size).max(2),
        1,
        Color::rgb(125, 211, 252),
    );
}

fn draw_icon_finder(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Iconic macOS two-tone Finder smiling face
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(72, 182, 255),
        Color::rgb(24, 118, 245),
        true,
    );
    let r = (size * 22 / 100).max(5);
    let half = size / 2;
    // Right pale ice-porcelain face half with curved S-nose profile
    for row in 1..size.saturating_sub(1) {
        let py = y + row;
        let nose_shift = if row < size * 30 / 100 {
            1isize
        } else if row < size * 58 / 100 {
            -2isize
        } else if row < size * 66 / 100 {
            2isize
        } else {
            1isize
        };
        let split_x = ((half as isize) + nose_shift).max(3) as usize;
        let right_end = if row < r || row + r >= size {
            let ly = if row < r { row } else { size - 1 - row };
            let mut end = size.saturating_sub(1);
            while end > split_x && end > size.saturating_sub(r) {
                let lx = size - 1 - end;
                let dx = r.saturating_sub(lx);
                let dy = r.saturating_sub(ly);
                if dx * dx + dy * dy <= r * r {
                    break;
                }
                end -= 1;
            }
            end
        } else {
            size.saturating_sub(1)
        };
        if right_end > split_x {
            let t = ((row * 255) / size.max(1)) as u8;
            let col = Color::rgb(242, 249, 255).lerp(Color::rgb(208, 230, 252), t);
            fb.fill_rect(x + split_x, py, right_end - split_x, 1, col);
        }
        // Subtle nose crease shadow
        fb.blend_pixel(x + split_x, py, Color::rgb(16, 62, 142), 140);
    }
    // Horizontal nose bottom notch
    let ny = y + size * 58 / 100;
    fb.fill_rect(x + half.saturating_sub(2), ny, 5, 2, Color::rgb(16, 62, 142));

    // Two expressive navy eyes
    let eye_col = Color::rgb(20, 42, 82);
    let eye_h = sc(6, size).max(3);
    let eye_w = sc(3, size).max(2);
    fb.fill_rounded_rect(x + sc(11, size), y + sc(12, size), eye_w, eye_h, 1, eye_col);
    fb.fill_rounded_rect(x + sc(28, size), y + sc(12, size), eye_w, eye_h, 1, eye_col);

    // Warm curved smile across lower face
    let smile_y = y + sc(29, size);
    let sx0 = x + sc(11, size);
    let sx1 = x + sc(31, size);
    let span = sx1.saturating_sub(sx0).max(1);
    for dx in 0..=span {
        let mid = span / 2;
        let off = dx.abs_diff(mid);
        let curve = (off * off * sc(4, size)) / (mid * mid).max(1);
        let py = smile_y.saturating_sub(curve);
        fb.fill_rect(sx0 + dx, py, 2, 2, eye_col);
    }
    fb.draw_rounded_rect_outline_alpha(x, y, size, size, r, color::WHITE, 64);
}

fn draw_icon_notes(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(252, 252, 250),
        Color::rgb(228, 232, 240),
        true,
    );
    let r = (size * 22 / 100).max(5);
    let cap_h = sc(11, size).max(7);
    fb.fill_top_rounded_gradient_v(
        x,
        y,
        size,
        cap_h,
        r,
        Color::rgb(253, 200, 48),
        Color::rgb(234, 152, 16),
    );
    fb.draw_hline(x + 2, y + cap_h, size.saturating_sub(4), Color::rgb(212, 142, 24));
    for i in 0..3usize {
        let ly = y + cap_h + sc(6 + i * 7, size);
        if ly + 2 < y + size - 3 {
            fb.fill_rect(
                x + sc(6, size),
                ly,
                size.saturating_sub(sc(12, size)),
                1,
                Color::rgb(190, 196, 208),
            );
        }
    }
    // Mini angled pencil on bottom-right
    let px0 = (x + sc(25, size)) as isize;
    let py0 = (y + sc(33, size)) as isize;
    let px1 = (x + sc(34, size)) as isize;
    let py1 = (y + sc(24, size)) as isize;
    fb.draw_line(px0, py0, px1, py1, 1, Color::rgb(245, 158, 11));
    fb.put_pixel(px0 as usize, py0 as usize, Color::rgb(42, 46, 56));
    fb.draw_rounded_rect_outline_alpha(x, y, size, size, r, color::WHITE, 56);
}

fn draw_icon_calculator(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(58, 60, 68),
        Color::rgb(30, 32, 38),
        true,
    );
    // Mini dark display strip
    fb.fill_rounded_rect(
        x + sc(6, size),
        y + sc(6, size),
        size.saturating_sub(sc(12, size)),
        sc(9, size).max(5),
        3,
        Color::rgb(22, 24, 30),
    );
    fb.fill_rect(
        x + sc(22, size),
        y + sc(9, size),
        sc(11, size).max(4),
        2,
        Color::rgb(226, 232, 240),
    );
    // 3x3 keycap grid with iconic Apple Calculator orange right column
    let kw = sc(8, size).max(4);
    let kh = sc(6, size).max(3);
    let gap_x = sc(2, size).max(1);
    let gap_y = sc(2, size).max(1);
    let gx0 = x + sc(6, size);
    let gy0 = y + sc(18, size);
    for r_i in 0..3usize {
        for c_i in 0..3usize {
            let bx = gx0 + c_i * (kw + gap_x);
            let by = gy0 + r_i * (kh + gap_y);
            let col = if c_i == 2 {
                Color::rgb(255, 159, 10)
            } else if r_i == 0 {
                Color::rgb(132, 136, 146)
            } else {
                Color::rgb(90, 94, 104)
            };
            fb.fill_rounded_rect(bx, by, kw, kh, 2, col);
        }
    }
}

fn draw_icon_paint(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(244, 114, 182),
        Color::rgb(124, 58, 237),
        true,
    );
    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size + sc(2, size)) as isize;
    fb.draw_circle_aa(cx2, cy2, sc_i(25, size), Color::rgb(250, 246, 240));
    // Palette thumb hole
    fb.draw_circle_aa(
        cx2 + sc_i(11, size),
        cy2 + sc_i(8, size),
        sc_i(6, size),
        Color::rgb(148, 72, 224),
    );
    // 4 colorful paint dollops
    let dots: [(isize, isize, Color); 4] = [
        (-10, -8, Color::rgb(239, 68, 68)),
        (0, -12, Color::rgb(250, 204, 21)),
        (10, -7, Color::rgb(34, 197, 94)),
        (-11, 5, Color::rgb(14, 165, 233)),
    ];
    for &(dx, dy, col) in &dots {
        fb.draw_circle_aa(cx2 + sc_i(dx, size), cy2 + sc_i(dy, size), sc_i(5, size).max(3), col);
    }
}

fn draw_icon_appstore(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(46, 196, 255),
        Color::rgb(24, 86, 224),
        true,
    );
    // Iconic Apple App Store white crossed 'A' frame
    let cx = (x + size / 2) as isize;
    let top_y = (y + sc(9, size)) as isize;
    let bot_y = (y + sc(31, size)) as isize;
    let left_x = (x + sc(10, size)) as isize;
    let right_x = (x + sc(32, size)) as isize;
    let bar_y = (y + sc(25, size)) as isize;
    let stroke = if size >= 36 { 1 } else { 0 };
    fb.draw_line(cx, top_y, left_x, bot_y, stroke, color::WHITE);
    fb.draw_line(cx, top_y, right_x, bot_y, stroke, color::WHITE);
    fb.draw_line(left_x - 1, bar_y, right_x + 1, bar_y, stroke, color::WHITE);
}

fn draw_icon_settings(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(206, 214, 224),
        Color::rgb(106, 114, 128),
        true,
    );
    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size) as isize;
    let gear_col = Color::rgb(54, 60, 72);
    // 8 gear teeth around circumference
    let teeth: [(isize, isize); 8] = [
        (0, -24),
        (17, -17),
        (24, 0),
        (17, 17),
        (0, 24),
        (-17, 17),
        (-24, 0),
        (-17, -17),
    ];
    for &(tx, ty) in &teeth {
        fb.draw_circle_aa(
            cx2 + sc_i(tx, size),
            cy2 + sc_i(ty, size),
            sc_i(6, size).max(3),
            gear_col,
        );
    }
    fb.draw_circle_aa(cx2, cy2, sc_i(22, size), gear_col);
    fb.draw_circle_aa(cx2, cy2, sc_i(14, size), Color::rgb(176, 184, 196));
    fb.draw_circle_aa(cx2, cy2, sc_i(8, size), Color::rgb(72, 80, 94));
    fb.draw_circle_aa(cx2, cy2, sc_i(4, size), Color::rgb(230, 236, 244));
}

fn draw_icon_iot(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(34, 211, 238),
        Color::rgb(3, 105, 161),
        true,
    );
    let cx = (x + size / 2) as isize;
    let roof_y = (y + sc(12, size)) as isize;
    let eave_y = (y + sc(22, size)) as isize;
    let lx = (x + sc(9, size)) as isize;
    let rx = (x + sc(33, size)) as isize;
    // House body
    fb.fill_rounded_rect(
        x + sc(13, size),
        y + sc(21, size),
        sc(16, size),
        sc(13, size),
        2,
        color::WHITE,
    );
    // Gabled roof
    let s = if size >= 36 { 1 } else { 0 };
    fb.draw_line(cx, roof_y, lx, eave_y, s, color::WHITE);
    fb.draw_line(cx, roof_y, rx, eave_y, s, color::WHITE);
    // Warm amber glowing smart window
    fb.fill_rounded_rect(
        x + sc(18, size),
        y + sc(25, size),
        sc(6, size).max(4),
        sc(6, size).max(4),
        1,
        Color::rgb(251, 191, 36),
    );
}

/// Draws a crisp Apple-style glossy squircle icon containing a pure-integer 4-color Google Chrome wheel.
pub fn draw_icon_chrome(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(252, 253, 255),
        Color::rgb(230, 236, 245),
        true,
    );
    if size < 10 {
        return;
    }

    let cx8 = ((x * 2 + size) as i64) * 4;
    let cy8 = ((y * 2 + size) as i64) * 4;
    let r_out8 = (((size as i64) * 38 * 8) / 100).max(24);
    let r_white8 = (r_out8 * 48) / 100;
    let r_blue8 = (r_out8 * 38) / 100;

    let r_out_sq = r_out8 * r_out8;
    let r_white_sq = r_white8 * r_white8;
    let r_blue_sq = r_blue8 * r_blue8;
    let r_w_1000 = 1000 * r_white8;

    let col_red = Color::rgb(234, 67, 53);
    let col_yellow = Color::rgb(251, 188, 5);
    let col_green = Color::rgb(52, 168, 83);
    let col_white = Color::rgb(255, 255, 255);
    let blue_top = Color::rgb(66, 133, 244);
    let blue_bot = Color::rgb(26, 115, 232);

    let fb_w = fb.width();
    let fb_h = fb.height();
    let pad = (size / 12).max(1);
    let min_x = x.saturating_add(pad).min(fb_w);
    let max_x = x.saturating_add(size.saturating_sub(pad)).min(fb_w);
    let min_y = y.saturating_add(pad).min(fb_h);
    let max_y = y.saturating_add(size.saturating_sub(pad)).min(fb_h);

    // 4x4 subpixel supersampled Chrome aperture geometry (pure integer math, zero floats)
    for py in min_y..max_y {
        let py8 = (py as i64) * 8;
        for px in min_x..max_x {
            let px8 = (px as i64) * 8;
            let mut sum_r = 0u32;
            let mut sum_g = 0u32;
            let mut sum_b = 0u32;
            let mut hits = 0u32;

            for sy in 0..4i64 {
                let dy = py8 + sy * 2 + 1 - cy8;
                let dy2 = dy * dy;
                for sx in 0..4i64 {
                    let dx = px8 + sx * 2 + 1 - cx8;
                    let d2 = dx * dx + dy2;
                    if d2 > r_out_sq {
                        continue;
                    }
                    hits += 1;
                    let c = if d2 <= r_blue_sq {
                        let span = (r_blue8 * 2).max(1);
                        let t = (((dy + r_blue8) * 255) / span).clamp(0, 255) as u8;
                        blue_top.lerp(blue_bot, t)
                    } else if d2 <= r_white_sq {
                        col_white
                    } else {
                        // Exact 120-degree tangent pinwheel partition around inner white circle:
                        // Wedge 1 (upper-left, c3 >= 0 && c1 < 0): Red vs Green across Line 3
                        // Wedge 2 (right, c1 >= 0 && c2 < 0): Yellow vs Red across Line 1
                        // Wedge 3 (bottom-left, c2 >= 0 && c3 < 0): Green vs Yellow across Line 2
                        let c1 = dx;
                        let c2 = -500 * dx + 866 * dy;
                        let c3 = -500 * dx - 866 * dy;
                        if c1 >= 0 && c2 < 0 {
                            let s1 = -1000 * dy - r_w_1000;
                            if s1 > 0 { col_red } else { col_yellow }
                        } else if c2 >= 0 && c3 < 0 {
                            let s2 = 866 * dx + 500 * dy - r_w_1000;
                            if s2 > 0 { col_yellow } else { col_green }
                        } else {
                            let s3 = -866 * dx + 500 * dy - r_w_1000;
                            if s3 > 0 { col_green } else { col_red }
                        }
                    };
                    sum_r += c.r as u32;
                    sum_g += c.g as u32;
                    sum_b += c.b as u32;
                }
            }

            if hits > 0 {
                let avg = Color::rgb(
                    ((sum_r + hits / 2) / hits) as u8,
                    ((sum_g + hits / 2) / hits) as u8,
                    ((sum_b + hits / 2) / hits) as u8,
                );
                if hits == 16 {
                    fb.put_pixel(px, py, avg);
                } else {
                    let alpha = ((hits * 255 + 8) / 16) as u8;
                    fb.blend_pixel(px, py, avg, alpha);
                }
            }
        }
    }

    // Subtle specular sheen on upper-left of Chrome blue center orb
    let cx = x + size / 2;
    let cy = y + size / 2;
    let hl_off = sc(2, size).max(1);
    fb.blend_pixel(
        cx.saturating_sub(hl_off),
        cy.saturating_sub(hl_off),
        color::WHITE,
        140,
    );
    fb.blend_pixel(
        cx.saturating_sub(hl_off).saturating_add(1),
        cy.saturating_sub(hl_off),
        color::WHITE,
        90,
    );
}

/// Renders a pure-integer glossy QQ-style Penguin Squircle icon (sky-blue tile + black penguin + red scarf).
pub fn draw_icon_qq(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(26, 178, 255),
        Color::rgb(10, 108, 232),
        true,
    );
    let cx2 = (x * 2 + size) as isize;
    // Black penguin body + head
    fb.draw_circle_aa(cx2, (y + sc(26, size)) as isize * 2, sc_i(22, size).max(8), Color::rgb(22, 25, 32));
    fb.draw_circle_aa(cx2, (y + sc(16, size)) as isize * 2, sc_i(17, size).max(6), Color::rgb(22, 25, 32));
    // White belly
    fb.draw_circle_aa(cx2, (y + sc(28, size)) as isize * 2, sc_i(14, size).max(5), Color::rgb(248, 251, 255));
    // Two bright white eyes with dark pupils
    let eye_y2 = (y + sc(14, size)) as isize * 2;
    let eye_dx = sc_i(5, size).max(2);
    let eye_r = sc_i(5, size).max(3);
    fb.draw_circle_aa(cx2 - eye_dx * 2, eye_y2, eye_r, color::WHITE);
    fb.draw_circle_aa(cx2 + eye_dx * 2, eye_y2, eye_r, color::WHITE);
    fb.draw_circle_aa(cx2 - eye_dx * 2 + 1, eye_y2, (eye_r / 2).max(1), Color::rgb(18, 22, 30));
    fb.draw_circle_aa(cx2 + eye_dx * 2 - 1, eye_y2, (eye_r / 2).max(1), Color::rgb(18, 22, 30));
    // Golden penguin beak
    let beak_w = sc(10, size).max(4);
    let beak_h = sc(4, size).max(2);
    fb.fill_rounded_rect(
        x + (size.saturating_sub(beak_w)) / 2,
        y + sc(17, size),
        beak_w,
        beak_h,
        2,
        Color::rgb(255, 178, 24),
    );
    // Iconic vibrant red QQ scarf across neck + trailing tail
    let scarf_w = sc(20, size).max(8);
    let scarf_h = sc(4, size).max(2);
    let scarf_x = x + (size.saturating_sub(scarf_w)) / 2;
    let scarf_y = y + sc(21, size);
    fb.fill_rounded_rect(scarf_x, scarf_y, scarf_w, scarf_h, 2, Color::rgb(238, 44, 54));
    fb.fill_rounded_rect(
        scarf_x + scarf_w.saturating_sub(sc(5, size).max(3)),
        scarf_y + scarf_h.saturating_sub(1),
        sc(4, size).max(2),
        sc(6, size).max(3),
        1,
        Color::rgb(212, 30, 42),
    );
    // Golden feet at bottom
    let foot_w = sc(6, size).max(3);
    let foot_h = sc(3, size).max(2);
    let foot_y = y + sc(35, size);
    fb.fill_rounded_rect(x + sc(12, size), foot_y, foot_w, foot_h, 1, Color::rgb(255, 168, 20));
    fb.fill_rounded_rect(x + sc(24, size), foot_y, foot_w, foot_h, 1, Color::rgb(255, 168, 20));
}

/// Renders an Apple TV / QuickTime-inspired glossy coral-magenta-violet Media Player squircle icon.
pub fn draw_icon_media(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(255, 82, 114),
        Color::rgb(138, 42, 226),
        true,
    );
    if size < 12 {
        return;
    }

    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size) as isize;
    // Translucent outer cinema lens halo
    let ring_r2 = ((size * 34) / 50).max(8) as isize;
    fb.draw_circle_aa(cx2, cy2, ring_r2, Color::rgb(255, 220, 232));
    fb.draw_circle_aa(cx2, cy2, (ring_r2 - 3).max(4), Color::rgb(196, 54, 152));

    // Crisp 4x4 supersampled right-pointing play triangle (pure integer math)
    let left_x = (x + sc(16, size)) as i64;
    let right_x = (x + sc(30, size)) as i64;
    let top_y = (y + sc(13, size)) as i64;
    let bot_y = (y + sc(29, size)) as i64;
    let mid_y2 = top_y + bot_y; // 2 * cy
    let span_x = (right_x - left_x).max(1);
    let half_h2 = (bot_y - top_y).max(2);

    let fb_w = fb.width();
    let fb_h = fb.height();
    let min_x = (left_x.max(0) as usize).min(fb_w);
    let max_x = ((right_x + 2).max(0) as usize).min(fb_w);
    let min_y = (top_y.max(0) as usize).min(fb_h);
    let max_y = ((bot_y + 2).max(0) as usize).min(fb_h);

    for py in min_y..max_y {
        for px in min_x..max_x {
            let mut hits = 0u32;
            for sy in 0..4i64 {
                let sy4 = (py as i64) * 4 + sy; // 4x coords
                let dy8 = (sy4 * 2 - mid_y2 * 4).abs();
                for sx in 0..4i64 {
                    let sx4 = (px as i64) * 4 + sx;
                    let dx4 = sx4 - left_x * 4;
                    if dx4 >= 0 && dx4 <= span_x * 4 {
                        // Linearly shrinking half-height from left_x to right_x
                        let max_dy8 = (half_h2 * 4 * (span_x * 4 - dx4)) / (span_x * 4);
                        if dy8 <= max_dy8 {
                            hits += 1;
                        }
                    }
                }
            }
            if hits == 16 {
                fb.put_pixel(px, py, color::WHITE);
            } else if hits > 0 {
                let alpha = ((hits * 255 + 8) / 16) as u8;
                fb.blend_pixel(px, py, color::WHITE, alpha);
            }
        }
    }
}

/// Renders an Apple macOS/iOS-style Calendar squircle icon displaying today's live CMOS RTC day.
pub fn draw_icon_calendar(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(252, 253, 255),
        Color::rgb(230, 235, 244),
        true,
    );
    if size < 14 {
        return;
    }
    let r = (size * 22 / 100).max(5);
    let hdr_h = sc(12, size).max(6);
    fb.fill_top_rounded_gradient_v(
        x,
        y,
        size,
        hdr_h,
        r,
        Color::rgb(245, 76, 66),
        Color::rgb(218, 44, 38),
    );
    // Subtle header divider & twin calendar binding rings
    fb.fill_rect(x + 2, y + hdr_h, size.saturating_sub(4), 1, Color::rgb(208, 214, 224));
    let pin_w = sc(3, size).max(2);
    let pin_h = sc(5, size).max(3);
    fb.fill_rounded_rect(x + sc(10, size), y + sc(2, size), pin_w, pin_h, 1, Color::rgb(255, 232, 230));
    fb.fill_rounded_rect(
        x + size.saturating_sub(sc(10, size) + pin_w),
        y + sc(2, size),
        pin_w,
        pin_h,
        1,
        Color::rgb(255, 232, 230),
    );
    // Dynamic live day number from CMOS RTC
    let dt = crate::arch::rtc::read();
    let d = dt.day.clamp(1, 31);
    let mut buf = [0u8; 2];
    let day_str = if d >= 10 {
        buf[0] = b'0' + (d / 10);
        buf[1] = b'0' + (d % 10);
        core::str::from_utf8(&buf).unwrap_or("18")
    } else {
        buf[0] = b'0' + d;
        core::str::from_utf8(&buf[..1]).unwrap_or("1")
    };
    let body_y = y + hdr_h + 1;
    let body_h = size.saturating_sub(hdr_h + 2);
    if size >= 34 {
        let tw = day_str.len() * 16;
        let tx = x + size.saturating_sub(tw) / 2;
        let ty = body_y + body_h.saturating_sub(16) / 2;
        fb.draw_str_scaled(tx, ty, day_str, Color::rgb(28, 32, 42), None, 2);
    } else {
        let ty = body_y + body_h.saturating_sub(8) / 2;
        fb.draw_str_centered(x, ty, size, day_str, Color::rgb(28, 32, 42), None);
    }
}

fn draw_icon_disk(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Brushed aluminum Macintosh HD enclosure
    let top_y = y + sc(6, size);
    let body_h = sc(30, size);
    let r = (size / 7).max(4);
    fb.fill_rounded_rect_alpha(x, top_y + 3, size, body_h, r, Color::rgb(0, 0, 0), 82);
    fb.fill_rounded_gradient_v(
        x,
        top_y,
        size,
        body_h,
        r,
        Color::rgb(232, 237, 244),
        Color::rgb(156, 166, 180),
    );
    // Front dark anodized lip
    let lip_h = sc(8, size).max(5);
    let lip_y = top_y + body_h - lip_h;
    fb.fill_rounded_gradient_v(
        x,
        lip_y,
        size,
        lip_h,
        r.min(4),
        Color::rgb(96, 104, 118),
        Color::rgb(58, 64, 76),
    );
    // Subtle drive slot & glowing green activity LED
    fb.fill_rect(
        x + sc(6, size),
        lip_y + lip_h / 2,
        sc(18, size),
        2,
        Color::rgb(32, 36, 44),
    );
    fb.draw_circle_aa(
        (x + sc(33, size)) as isize * 2,
        (lip_y + lip_h / 2 + 1) as isize * 2,
        4,
        Color::rgb(52, 211, 153),
    );
    fb.draw_rounded_rect_outline_alpha(x, top_y, size, body_h, r, color::WHITE, 96);
}

fn draw_icon_pictures(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Classic macOS Photos alpine sunset gallery tile
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(248, 250, 255),
        Color::rgb(220, 226, 238),
        true,
    );
    let pad = (size / 11).max(2);
    let iw = size.saturating_sub(pad * 2);
    let ih = size.saturating_sub(pad * 2);
    let ix = x + pad;
    let iy = y + pad;
    fb.fill_rounded_gradient_v(
        ix,
        iy,
        iw,
        ih,
        4,
        Color::rgb(56, 42, 118),
        Color::rgb(244, 146, 94),
    );
    // Golden sun disc
    fb.draw_circle_aa(
        (ix + iw * 68 / 100) as isize * 2,
        (iy + ih * 36 / 100) as isize * 2,
        sc_i(8, size).max(4),
        Color::rgb(254, 240, 138),
    );
    // Layered mountain silhouettes
    for px in 0..iw {
        let p1 = ih * 55 / 100 + ((px * 2).abs_diff(iw / 2) * ih) / (iw * 2).max(1);
        let p2 = ih * 64 / 100 + (px.abs_diff((iw * 3) / 4) * ih) / (iw * 2).max(1);
        if p1 < ih {
            fb.fill_rect(ix + px, iy + p1, 1, ih - p1, Color::rgb(78, 52, 112));
        }
        if p2 < ih {
            fb.fill_rect(ix + px, iy + p2, 1, ih - p2, Color::rgb(28, 22, 48));
        }
    }
}

fn draw_icon_trash(fb: &mut Framebuffer, x: usize, y: usize, size: usize, filled: bool) {
    // Authentic macOS translucent silver wire-mesh wastebasket
    let top_y = y + sc(6, size);
    let bot_y = y + size.saturating_sub(sc(3, size));
    let bh = bot_y.saturating_sub(top_y).max(12);
    let top_w = sc(30, size);
    let bot_w = sc(22, size);
    let cx = x + size / 2;

    // Ground shadow
    fb.fill_rounded_rect_alpha(
        cx.saturating_sub(bot_w / 2 + 1),
        bot_y.saturating_sub(2),
        bot_w + 2,
        5,
        3,
        Color::rgb(0, 0, 0),
        90,
    );

    // Crumpled white paper balls peeking out when filled!
    if filled {
        fb.draw_circle_aa(
            (cx.saturating_sub(sc(5, size))) as isize * 2,
            (top_y + sc(3, size)) as isize * 2,
            sc_i(10, size),
            Color::rgb(245, 245, 240),
        );
        fb.draw_circle_aa(
            (cx + sc(5, size)) as isize * 2,
            (top_y + sc(2, size)) as isize * 2,
            sc_i(9, size),
            Color::rgb(232, 236, 244),
        );
        fb.draw_circle_aa(
            cx as isize * 2,
            (top_y + sc(6, size)) as isize * 2,
            sc_i(10, size),
            Color::rgb(255, 255, 255),
        );
    }

    // Tapered translucent wire-mesh basket body
    for row in 0..bh {
        let w_row = top_w - ((top_w - bot_w) * row) / bh.max(1);
        let rx0 = cx.saturating_sub(w_row / 2);
        let py = top_y + row;
        fb.fill_rect_alpha(rx0, py, w_row, 1, Color::rgb(212, 220, 232), 145);
        // Horizontal mesh rings
        if row % 5 == 0 {
            fb.fill_rect_alpha(rx0, py, w_row, 1, Color::rgb(138, 148, 166), 170);
        }
        // Vertical / diagonal wire strands
        for col in (2..w_row.saturating_sub(2)).step_by(4) {
            fb.blend_pixel(rx0 + col, py, Color::rgb(78, 88, 106), 145);
        }
        // Crisp metallic side edges
        fb.put_pixel(rx0, py, Color::rgb(235, 240, 248));
        fb.put_pixel(rx0 + w_row.saturating_sub(1), py, Color::rgb(150, 160, 176));
    }

    // Polished silver top rim & base ring
    fb.fill_rounded_rect(
        cx.saturating_sub(top_w / 2 + 1),
        top_y,
        top_w + 2,
        3,
        1,
        Color::rgb(238, 242, 248),
    );
    fb.fill_rounded_rect(
        cx.saturating_sub(bot_w / 2),
        bot_y.saturating_sub(2),
        bot_w,
        3,
        1,
        Color::rgb(186, 194, 208),
    );
}

fn draw_icon_folder(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Iconic macOS Aqua sky-blue folder
    let fy = y + sc(7, size);
    let fw = size;
    let fh = sc(30, size);
    let tab_w = sc(16, size);
    let tab_h = sc(6, size).max(4);
    fb.fill_rounded_rect_alpha(x, fy + 4, fw, fh, 5, Color::rgb(0, 0, 0), 82);
    // Back flap + tab
    fb.fill_rounded_rect(x, fy, tab_w, tab_h + 3, 3, Color::rgb(46, 148, 232));
    fb.fill_rounded_rect(x, fy + tab_h.saturating_sub(2), fw, fh - 2, 5, Color::rgb(52, 158, 242));
    // Front luminous Aqua gradient flap
    let front_y = fy + tab_h;
    let front_h = fh.saturating_sub(tab_h);
    fb.fill_rounded_gradient_v(
        x,
        front_y,
        fw,
        front_h,
        5,
        Color::rgb(112, 208, 255),
        Color::rgb(26, 132, 245),
    );
    fb.fill_rect_alpha(x + 4, front_y + 1, fw.saturating_sub(8), 1, color::WHITE, 96);
    fb.draw_rounded_rect_outline_alpha(x, front_y, fw, front_h, 5, color::WHITE, 46);
}

fn draw_icon_document(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    let px = x + sc(5, size);
    let py = y + sc(3, size);
    let pw = sc(32, size);
    let ph = sc(36, size);
    fb.fill_rounded_rect_alpha(px, py + 2, pw, ph, 4, Color::rgb(0, 0, 0), 82);
    fb.fill_rounded_gradient_v(
        px,
        py,
        pw,
        ph,
        4,
        Color::rgb(252, 253, 255),
        Color::rgb(224, 230, 240),
    );
    // Folded dog-ear corner
    let fold = sc(8, size).max(5);
    fb.fill_rect(px + pw - fold, py, fold, fold, Color::rgb(198, 208, 224));
    // Ruled text lines
    for i in 0..4usize {
        let ly = py + sc(11 + i * 6, size);
        if ly + 2 < py + ph - 3 {
            let lw = if i == 3 {
                pw * 55 / 100
            } else {
                pw.saturating_sub(sc(10, size))
            };
            fb.fill_rect(px + sc(5, size), ly, lw, 2, Color::rgb(148, 160, 180));
        }
    }
    fb.draw_rounded_rect_outline_alpha(px, py, pw, ph, 4, color::WHITE, 80);
}

/// Crisp `12x13` Apple-inspired geometric emblem for the far-left macOS menu bar.
pub fn draw_wmos_emblem(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    const GLYPH: [u16; 13] = [
        0b0000_0011_0000,
        0b0000_0110_0000,
        0b0000_0100_0000,
        0b0011_1001_1100,
        0b0111_1111_1110,
        0b1111_1111_1100,
        0b1111_1111_1000,
        0b1111_1111_1000,
        0b1111_1111_1100,
        0b1111_1111_1110,
        0b0111_1111_1100,
        0b0011_1111_1000,
        0b0001_1001_1000,
    ];
    for (row, &bits) in GLYPH.iter().enumerate() {
        for c in 0..12usize {
            if (bits & (0x0800 >> c)) != 0 {
                fb.blend_pixel(x + c, y + row + 1, Color::rgb(0, 0, 0), 110);
                fb.put_pixel(x + c, y + row, col);
            }
        }
    }
}

/// Authentic macOS Control Center double toggle-slider micro-icon (`14x12`).
pub fn draw_cc_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    // Top pill track + left knob
    fb.draw_rounded_rect_outline_alpha(x, y + 1, 13, 5, 2, col, 210);
    fb.fill_rounded_rect(x + 1, y + 2, 4, 3, 1, col);
    // Bottom pill track + right knob
    fb.draw_rounded_rect_outline_alpha(x, y + 7, 13, 5, 2, col, 210);
    fb.fill_rounded_rect(x + 8, y + 8, 4, 3, 1, col);
}

/// Authentic macOS Spotlight magnifying glass micro-icon (`12x12`, transparent lens).
pub fn draw_search_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    const RING: [u16; 11] = [
        0b0011_1000_000,
        0b0100_0100_000,
        0b1000_0010_000,
        0b1000_0010_000,
        0b1000_0010_000,
        0b0100_0100_000,
        0b0011_1010_000,
        0b0000_0001_100,
        0b0000_0000_110,
        0b0000_0000_011,
        0b0000_0000_001,
    ];
    for (row, &bits) in RING.iter().enumerate() {
        for c in 0..11usize {
            if (bits & (0x0400 >> c)) != 0 {
                fb.blend_pixel(x + c, y + row + 1, Color::rgb(0, 0, 0), 95);
                fb.put_pixel(x + c, y + row, col);
            }
        }
    }
}

/// Sleek mini desktop monitor micro-icon (`14x11`) for Show Desktop button.
pub fn draw_desktop_mini_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y, 13, 9, 2, col, 220);
    fb.fill_rect_alpha(x + 2, y + 2, 9, 5, col, 70);
    fb.fill_rect(x + 4, y + 10, 5, 1, col);
}

/// Crisp 3-arc Wi-Fi / Network signal micro-icon (`13x10`).
pub fn draw_wifi_icon(fb: &mut Framebuffer, x: usize, y: usize, active: bool, col: Color) {
    let alpha = if active { 235 } else { 95 };
    fb.fill_rect_alpha(x + 2, y + 1, 9, 1, col, alpha);
    fb.blend_pixel(x + 1, y + 2, col, alpha);
    fb.blend_pixel(x + 11, y + 2, col, alpha);
    fb.fill_rect_alpha(x + 4, y + 4, 5, 1, col, alpha);
    fb.blend_pixel(x + 3, y + 5, col, alpha);
    fb.blend_pixel(x + 9, y + 5, col, alpha);
    fb.fill_rect_alpha(x + 5, y + 7, 3, 2, col, alpha);
}

/// Miniature window tiling diagram (`14x10`) for Control Center (`0=Left`, `1=Right`, `2=Full`).
pub fn draw_tile_mini_icon(fb: &mut Framebuffer, x: usize, y: usize, mode: u8, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y, 14, 10, 2, col, 180);
    match mode {
        0 => fb.fill_rect(x + 2, y + 2, 5, 6, col),
        1 => fb.fill_rect(x + 7, y + 2, 5, 6, col),
        _ => fb.fill_rect(x + 2, y + 2, 10, 6, col),
    }
}
