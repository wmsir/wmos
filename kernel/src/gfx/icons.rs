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

/// Draws a crisp Apple red notification count badge anchored to the top-right corner of an app icon.
#[allow(dead_code)]
pub fn draw_badge_count(
    fb: &mut Framebuffer,
    icon_x: usize,
    icon_y: usize,
    icon_sz: usize,
    count: usize,
) {
    if count == 0 || icon_sz < 16 {
        return;
    }
    let mut num_buf = [0u8; 4];
    let label: &str = if count > 99 {
        "99+"
    } else if count >= 10 {
        num_buf[0] = b'0' + (count / 10) as u8;
        num_buf[1] = b'0' + (count % 10) as u8;
        core::str::from_utf8(&num_buf[..2]).unwrap_or("99")
    } else {
        num_buf[0] = b'0' + count as u8;
        core::str::from_utf8(&num_buf[..1]).unwrap_or("1")
    };

    let bh = (icon_sz * 34 / 100).clamp(14, 20);
    let bw = match label.len() {
        1 => bh,
        2 => bh + 6,
        _ => bh + 12,
    };
    let anchor_x = icon_x.saturating_add(icon_sz.saturating_sub(3));
    let anchor_y = icon_y.saturating_add(2);
    let bx = anchor_x
        .saturating_sub(bw / 2)
        .min(fb.width().saturating_sub(bw + 1));
    let by = anchor_y.saturating_sub(bh / 3);
    let rad = bh / 2;

    fb.fill_rounded_rect_alpha(bx, by + 2, bw, bh, rad, Color::rgb(0, 0, 0), 96);
    if bw == bh {
        let cx2 = (bx * 2 + bw) as isize;
        let cy2 = (by * 2 + bh) as isize;
        fb.draw_circle_radial_aa(
            cx2,
            cy2,
            bh as isize,
            Color::rgb(255, 82, 72),
            Color::rgb(228, 36, 30),
            255,
        );
        fb.draw_ring_aa(cx2, cy2, bh as isize, (bh as isize - 2).max(2), color::WHITE, 68);
    } else {
        fb.fill_rounded_gradient_v(
            bx,
            by,
            bw,
            bh,
            rad,
            Color::rgb(255, 82, 72),
            Color::rgb(228, 36, 30),
        );
        fb.draw_rounded_rect_outline_alpha(bx, by, bw, bh, rad, color::WHITE, 72);
    }

    let has_ttf = crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf();
    let px_sz = (bh.saturating_sub(4)).clamp(10, 13) as u16;
    let tw = crate::gfx::ttf::text_width_px(label, px_sz).min(bw.saturating_sub(2));
    let tx = bx + bw.saturating_sub(tw) / 2;
    let ty = by
        + if has_ttf {
            bh.saturating_sub(px_sz as usize) / 2
        } else {
            bh.saturating_sub(8) / 2
        };
    crate::gfx::ttf::draw_str(fb, tx, ty, label, px_sz, color::WHITE, bw);
}

/// Draws a macOS Sequoia true `n=4` superellipse squircle icon container with soft dual shadow,
/// smooth vertical gradient, subtle top glass sheen, and ultra-delicate hairline rim.
pub fn draw_squircle_base(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    size: usize,
    top: Color,
    bottom: Color,
    with_shadow: bool,
) {
    let r = (size * 24 / 100).max(5);
    if with_shadow {
        fb.fill_squircle_alpha(
            x.saturating_sub(1),
            y + 3,
            size + 2,
            size,
            r + 1,
            Color::rgb(0, 0, 0),
            36,
        );
        fb.fill_squircle_alpha(x, y + 2, size, size, r, Color::rgb(0, 0, 0), 74);
    }
    fb.fill_squircle_gradient_v(x, y, size, size, r, top, bottom);
    if size >= 24 {
        let inset = (r * 3 / 5).max(4);
        let span = size.saturating_sub(inset * 2);
        if span > 0 {
            fb.fill_rect_alpha(x + inset, y + 1, span, 1, color::WHITE, 46);
            fb.fill_rect_alpha(x + inset + 1, y + 2, span.saturating_sub(2), 1, color::WHITE, 18);
        }
    }
    fb.draw_squircle_rim_aa(x, y, size, size, r, color::WHITE, 30);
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
            fb.draw_circle_radial_aa(
                cx2,
                cy2,
                r2,
                Color::rgb(252, 253, 255),
                Color::rgb(228, 234, 244),
                255,
            );
            fb.draw_ring_aa(cx2, cy2, r2, (r2 - 2).max(2), Color::rgb(160, 172, 192), 140);
            let cx = (x + size / 2) as i64;
            let cy = (y + size / 2) as i64;
            let hand_t = (sc(1, size).max(1) as i64) * 11;
            fb.draw_line_aa(
                cx,
                cy,
                cx + sc(7, size) as i64,
                cy - sc(5, size) as i64,
                hand_t,
                Color::rgb(24, 28, 38),
                250,
            );
            fb.draw_line_aa(
                cx,
                cy,
                cx,
                cy - sc(9, size) as i64,
                hand_t,
                Color::rgb(24, 28, 38),
                250,
            );
            fb.draw_line_aa(
                cx,
                cy,
                cx - sc(6, size) as i64,
                cy + sc(6, size) as i64,
                (hand_t * 3) / 4,
                Color::rgb(255, 136, 20),
                250,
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
            let cx = (x + size / 2) as i64;
            let cy = (y + size / 2 + sc(2, size)) as i64;
            let nt = (sc(1, size).max(1) as i64) * 11;
            fb.draw_line_aa(
                cx,
                cy,
                cx + sc(9, size) as i64,
                cy - sc(8, size) as i64,
                nt + 10,
                Color::rgb(52, 211, 153),
                96,
            );
            fb.draw_line_aa(
                cx,
                cy,
                cx + sc(9, size) as i64,
                cy - sc(8, size) as i64,
                nt,
                Color::rgb(167, 243, 208),
                255,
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
            let cx = (x + size / 2) as i64;
            let cy = (y + size / 2) as i64;
            let st = (sc(1, size).max(1) as i64) * 12;
            fb.draw_line_aa(
                cx - sc(6, size) as i64,
                cy - sc(4, size) as i64,
                cx - sc(1, size) as i64,
                cy,
                st,
                Color::rgb(110, 231, 183),
                252,
            );
            fb.draw_line_aa(
                cx - sc(6, size) as i64,
                cy + sc(4, size) as i64,
                cx - sc(1, size) as i64,
                cy,
                st,
                Color::rgb(110, 231, 183),
                252,
            );
            fb.fill_rect(
                (cx as usize) + sc(1, size),
                (cy as usize) + sc(2, size),
                sc(6, size).max(4),
                2,
                color::WHITE,
            );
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
            let cy = (y + size / 2) as i64;
            let lx = (x + sc(11, size)) as i64;
            let rx = (x + sc(31, size)) as i64;
            let d = sc_i(5, size).max(3) as i64;
            let st = (sc(1, size).max(1) as i64) * 12;
            fb.draw_line_aa(lx + d, cy - d, lx, cy, st, color::WHITE, 252);
            fb.draw_line_aa(lx, cy, lx + d, cy + d, st, color::WHITE, 252);
            fb.draw_line_aa(rx - d, cy - d, rx, cy, st, color::WHITE, 252);
            fb.draw_line_aa(rx, cy, rx - d, cy + d, st, color::WHITE, 252);
            fb.draw_line_aa(
                (x + sc(23, size)) as i64,
                cy - d - 1,
                (x + sc(19, size)) as i64,
                cy + d + 1,
                st,
                Color::rgb(196, 181, 253),
                248,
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

/// Draws an iOS-authentic blue folder squircle icon for the `Files` app on iOS SpringBoard.
#[allow(dead_code)]
pub fn draw_ios_files_icon(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Clean pearlescent-white n=4 squircle tile (#F5F7FB -> #E8EEF6)
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(245, 247, 251),
        Color::rgb(232, 238, 246),
        true,
    );
    if size < 14 {
        return;
    }

    // Centered Apple sky-blue layered rounded folder glyph inside the squircle tile
    let fw = (size * 68 / 100).max(12);
    let fh = (size * 54 / 100).max(10);
    let fx = x + size.saturating_sub(fw) / 2;
    let fy = y + size.saturating_sub(fh) / 2 + sc(1, size).min(1);
    let fr = (fw / 8).clamp(2, 6);
    let tab_w = (fw * 42 / 100).max(6);
    let tab_h = (fh * 22 / 100).max(3);

    // Subtle elevation shadow beneath folder on the pearlescent tile
    fb.fill_rounded_rect_alpha(fx, fy + 2, fw, fh, fr, Color::rgb(18, 62, 132), 44);

    // Back folder tab + deeper sky-blue back pocket
    fb.fill_rounded_rect(fx, fy, tab_w, tab_h + fr, fr.min(3), Color::rgb(14, 112, 224));
    fb.fill_rounded_rect(
        fx + tab_w.saturating_sub(fr),
        fy + tab_h / 2,
        fr + 3,
        tab_h,
        2,
        Color::rgb(14, 112, 224),
    );
    let back_y = fy + tab_h.saturating_sub(1);
    let back_h = fh.saturating_sub(tab_h.saturating_sub(1));
    fb.fill_rounded_gradient_v(
        fx,
        back_y,
        fw,
        back_h,
        fr,
        Color::rgb(24, 128, 240),
        Color::rgb(10, 96, 206),
    );

    // Crisp luminous divider groove between back tab and front pocket
    let front_y = fy + tab_h + sc(2, size).max(2);
    let front_h = (fy + fh).saturating_sub(front_y).max(4);
    if fw > fr * 2 {
        fb.fill_rect_alpha(
            fx + fr,
            front_y.saturating_sub(1),
            fw.saturating_sub(fr * 2),
            1,
            Color::rgb(188, 228, 255),
            165,
        );
    }

    // Front rich Apple sky-blue layered rounded folder body
    fb.fill_rounded_gradient_v(
        fx,
        front_y,
        fw,
        front_h,
        fr,
        Color::rgb(72, 188, 255),
        Color::rgb(14, 122, 254),
    );
    if fw > fr * 2 {
        fb.fill_rect_alpha(
            fx + fr,
            front_y + 1,
            fw.saturating_sub(fr * 2),
            1,
            color::WHITE,
            96,
        );
    }
    fb.draw_rounded_rect_outline_alpha(fx, front_y, fw, front_h, fr, color::WHITE, 42);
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
        fb.draw_line_aa(
            (x + 8) as i64,
            (y + 16) as i64,
            (x + 17) as i64,
            (y + 7) as i64,
            11,
            color::WHITE,
            252,
        );
        fb.draw_hline(x + 12, y + 7, 6, color::WHITE);
        fb.draw_vline(x + 17, y + 7, 6, color::WHITE);
    } else {
        draw_icon_document(fb, x + 2, y, 24);
    }
}

fn draw_icon_monitor(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Full-bleed dark machined-slate n=4 squircle silhouette with sleek metallic bezel
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(58, 72, 86),
        Color::rgb(24, 34, 44),
        true,
    );
    let r = (size * 24 / 100).max(5);
    let pad = (size / 22).max(1);
    let inner = size.saturating_sub(pad * 2);
    let ir = r.saturating_sub(pad).max(3);
    fb.fill_squircle_gradient_v(
        x + pad,
        y + pad,
        inner,
        inner,
        ir,
        Color::rgb(22, 34, 44),
        Color::rgb(10, 16, 24),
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
            36,
        );
    }
    // Crisp anti-aliased glowing EKG pulse polyline spanning full screen width
    let pts: [(usize, usize); 7] = [
        (4, 22),
        (12, 22),
        (16, 10),
        (22, 32),
        (27, 15),
        (31, 22),
        (38, 22),
    ];
    let glow = Color::rgb(16, 185, 129);
    let core = Color::rgb(167, 243, 208);
    let thick = (sc(2, size).max(1) as i64) * 10;
    for pair in pts.windows(2) {
        let (x0, y0) = ((x + sc(pair[0].0, size)) as i64, (y + sc(pair[0].1, size)) as i64);
        let (x1, y1) = ((x + sc(pair[1].0, size)) as i64, (y + sc(pair[1].1, size)) as i64);
        fb.draw_line_aa(x0, y0, x1, y1, thick + 16, glow, 92);
        fb.draw_line_aa(x0, y0, x1, y1, thick, core, 255);
    }
    fb.draw_squircle_rim_aa(x, y, size, size, r, Color::rgb(168, 190, 210), 66);
}

fn draw_icon_terminal(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Full-bleed dark titanium n=4 squircle silhouette with tight silver rim (harmonized icon scale)
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(82, 88, 102),
        Color::rgb(36, 40, 50),
        true,
    );
    let r = (size * 24 / 100).max(5);
    let pad = (size / 22).max(1);
    let inner = size.saturating_sub(pad * 2);
    let ir = r.saturating_sub(pad).max(3);
    fb.fill_squircle_gradient_v(
        x + pad,
        y + pad,
        inner,
        inner,
        ir,
        Color::rgb(30, 33, 40),
        Color::rgb(14, 16, 20),
    );
    // Crisp anti-aliased `>_` vector strokes
    let gx0 = (x + sc(9, size)) as i64;
    let gy0 = (y + sc(12, size)) as i64;
    let gx1 = (x + sc(17, size)) as i64;
    let gy1 = (y + sc(18, size)) as i64;
    let gy2 = (y + sc(24, size)) as i64;
    let st = (sc(2, size).max(1) as i64) * 12;
    fb.draw_line_aa(gx0, gy0, gx1, gy1, st, color::WHITE, 252);
    fb.draw_line_aa(gx0, gy2, gx1, gy1, st, color::WHITE, 252);
    fb.draw_line_aa(
        (x + sc(20, size)) as i64,
        (y + sc(25, size)) as i64,
        (x + sc(31, size)) as i64,
        (y + sc(25, size)) as i64,
        st,
        Color::rgb(125, 211, 252),
        252,
    );
    fb.draw_squircle_rim_aa(x, y, size, size, r, Color::rgb(212, 220, 232), 78);
}

fn draw_icon_finder(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    // Iconic macOS Sequoia two-tone Finder smiling face masked strictly inside an n=4 squircle
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(72, 194, 255),
        Color::rgb(18, 108, 244),
        true,
    );
    let r = (size * 24 / 100).max(5);
    let half = size / 2;
    // Right pale porcelain face half clipped with exact 4x4 n=4 squircle corner alpha coverage
    for row in 0..size {
        let py = y + row;
        let t_q = (row as i64 * 100) / size.max(1) as i64;
        let nose_shift: isize = if t_q < 22 {
            (sc(2, size) as isize).max(1)
        } else if t_q < 56 {
            let u = t_q - 22;
            let curve = (u * (34 - u)) / 100;
            -(((curve as isize) * sc(3, size) as isize) / 3).min(sc(4, size) as isize) + 1
        } else if t_q < 64 {
            (sc(2, size) as isize).max(1)
        } else {
            1
        };
        let split_x = ((half as isize) + nose_shift).clamp(3, size.saturating_sub(2) as isize) as usize;
        let t = ((row * 255) / size.max(1)) as u8;
        let col = Color::rgb(242, 248, 255).lerp(Color::rgb(202, 224, 250), t);
        let in_corner_y = row < r || row + r >= size;
        let ly = if row < r { row } else { size - 1 - row };

        if !in_corner_y {
            fb.fill_rect(x + split_x, py, size.saturating_sub(split_x), 1, col);
        } else {
            let right_corner_start = size.saturating_sub(r).max(split_x);
            if right_corner_start > split_x {
                fb.fill_rect(x + split_x, py, right_corner_start - split_x, 1, col);
            }
            for col_x in right_corner_start..size {
                let lx = size - 1 - col_x;
                let cov = crate::gfx::fb::squircle_corner_cov_4x4(r, lx, ly);
                if cov == 255 {
                    fb.put_pixel(x + col_x, py, col);
                } else if cov > 0 {
                    fb.blend_pixel(x + col_x, py, col, cov);
                }
            }
        }
        // Soft anti-aliased nose ridge contour (only inside vertical interior)
        if row >= 2 && row + 2 < size {
            fb.blend_pixel(x + split_x, py, Color::rgb(12, 58, 138), 112);
            fb.blend_pixel(x + split_x.saturating_sub(1), py, Color::rgb(16, 72, 162), 46);
        }
    }
    // Smooth nose bottom hook
    fb.draw_line_aa(
        (x + half.saturating_sub(sc(2, size))) as i64,
        (y + size * 58 / 100) as i64,
        (x + half + sc(2, size)) as i64,
        (y + size * 58 / 100) as i64,
        12,
        Color::rgb(14, 58, 134),
        152,
    );

    // Two expressive AA vertical pill eyes
    let eye_col = Color::rgb(18, 38, 76);
    let ex_l = (x + sc(12, size)) as i64;
    let ex_r = (x + sc(30, size)) as i64;
    let ey0 = (y + sc(12, size)) as i64;
    let ey1 = (y + sc(17, size)) as i64;
    let eye_t = (sc(2, size).max(1) as i64) * 10;
    fb.draw_line_aa(ex_l, ey0, ex_l, ey1, eye_t, eye_col, 248);
    fb.draw_line_aa(ex_r, ey0, ex_r, ey1, eye_t, eye_col, 248);

    // Smooth anti-aliased warm smile arc across lower face
    let segs = 6usize;
    let sx0 = x + sc(10, size);
    let sx1 = x + sc(32, size);
    let span = sx1.saturating_sub(sx0).max(1);
    let base_sy = y + sc(29, size);
    let smile_t = (sc(2, size).max(1) as i64) * 9;
    for i in 0..segs {
        let px0 = sx0 + (span * i) / segs;
        let px1 = sx0 + (span * (i + 1)) / segs;
        let d0 = px0.abs_diff(sx0 + span / 2);
        let d1 = px1.abs_diff(sx0 + span / 2);
        let mid2 = ((span / 2) * (span / 2)).max(1);
        let py0 = base_sy.saturating_sub((d0 * d0 * sc(5, size)) / mid2);
        let py1 = base_sy.saturating_sub((d1 * d1 * sc(5, size)) / mid2);
        fb.draw_line_aa(px0 as i64, py0 as i64, px1 as i64, py1 as i64, smile_t, eye_col, 245);
    }
    if size >= 24 {
        let inset = (r * 3 / 5).max(4);
        let span_s = size.saturating_sub(inset * 2);
        if span_s > 0 {
            fb.fill_rect_alpha(x + inset, y + 1, span_s, 1, color::WHITE, 46);
        }
    }
    fb.draw_squircle_rim_aa(x, y, size, size, r, color::WHITE, 36);
}

fn draw_icon_notes(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(246, 247, 250),
        Color::rgb(224, 229, 238),
        true,
    );
    let r = (size * 24 / 100).max(5);
    let cap_h = sc(11, size).max(7);
    fb.fill_top_squircle_gradient_v(
        x,
        y,
        size,
        cap_h,
        r,
        Color::rgb(255, 204, 52),
        Color::rgb(236, 154, 16),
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
    // Warm AA stitched rule + mini pencil with eraser, ferrule, body, wood tip, and graphite
    for dx in (4..size.saturating_sub(4)).step_by(4) {
        fb.fill_rect_alpha(x + dx, y + cap_h + 2, 2, 1, Color::rgb(186, 152, 86), 90);
    }
    let px0 = (x + sc(23, size)) as i64;
    let py0 = (y + sc(34, size)) as i64;
    let px1 = (x + sc(34, size)) as i64;
    let py1 = (y + sc(23, size)) as i64;
    let p_thick = (sc(2, size).max(1) as i64) * 14;
    fb.draw_line_aa(px0 + 1, py0 + 2, px1 + 1, py1 + 2, p_thick, Color::rgb(0, 0, 0), 56);
    fb.draw_line_aa(px0, py0, px1, py1, p_thick, Color::rgb(245, 158, 11), 255);
    fb.draw_line_aa(px1 - 2, py1 + 2, px1, py1, p_thick, Color::rgb(244, 114, 182), 255);
    fb.draw_line_aa(px0, py0, px0 + 3, py0 - 3, p_thick - 4, Color::rgb(252, 211, 160), 255);
    fb.draw_line_aa(px0 - 1, py0 + 1, px0 + 1, py0 - 1, 10, Color::rgb(32, 36, 48), 255);
    if size >= 24 {
        let inset = (r * 3 / 5).max(4);
        let span_s = size.saturating_sub(inset * 2);
        if span_s > 0 {
            fb.fill_rect_alpha(x + inset, y + 1, span_s, 1, color::WHITE, 52);
        }
    }
    fb.draw_squircle_rim_aa(x, y, size, size, r, color::WHITE, 34);
}

fn draw_icon_calculator(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(52, 56, 66),
        Color::rgb(24, 26, 33),
        true,
    );
    // Smooth dark recessed OLED display strip with hairline rim + sleek AA readout bar
    let disp_x = x + sc(6, size);
    let disp_y = y + sc(6, size);
    let disp_w = size.saturating_sub(sc(12, size));
    let disp_h = sc(9, size).max(5);
    let disp_r = (disp_h / 3).max(2);
    fb.fill_rounded_gradient_v(
        disp_x,
        disp_y,
        disp_w,
        disp_h,
        disp_r,
        Color::rgb(16, 18, 24),
        Color::rgb(26, 30, 38),
    );
    fb.draw_rounded_rect_outline_alpha(disp_x, disp_y, disp_w, disp_h, disp_r, color::WHITE, 26);
    fb.draw_line_aa(
        (x + sc(22, size)) as i64,
        (disp_y + disp_h / 2) as i64,
        (x + sc(33, size)) as i64,
        (disp_y + disp_h / 2) as i64,
        (sc(1, size).max(1) as i64) * 12,
        Color::rgb(236, 242, 250),
        245,
    );
    // Crisp circular anti-aliased iOS/macOS tactile keycaps (dark digits, grey top row, Apple orange operators)
    let r2 = sc_i(7, size).max(4);
    let col_xs = [sc(10, size), sc(21, size), sc(32, size)];
    let row_ys = [sc(21, size), sc(28, size), sc(35, size)];
    for (r_i, &ry_off) in row_ys.iter().enumerate() {
        for (c_i, &cx_off) in col_xs.iter().enumerate() {
            let cx2 = (x + cx_off) as isize * 2;
            let cy2 = (y + ry_off) as isize * 2;
            let (inner, outer) = if c_i == 2 {
                (Color::rgb(255, 178, 46), Color::rgb(236, 128, 6))
            } else if r_i == 0 {
                (Color::rgb(168, 174, 186), Color::rgb(122, 128, 140))
            } else {
                (Color::rgb(104, 110, 122), Color::rgb(68, 72, 82))
            };
            fb.draw_circle_aa_alpha(cx2, cy2 + 2, r2, Color::rgb(0, 0, 0), 56);
            fb.draw_circle_radial_aa(cx2, cy2, r2, inner, outer, 255);
            fb.draw_ring_aa(cx2, cy2, r2, (r2 - 2).max(2), color::WHITE, 32);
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
    // 4 glossy 3D radial-shaded paint dollops + AA wooden brush
    let dots: [(isize, isize, Color, Color); 4] = [
        (-10, -8, Color::rgb(255, 126, 126), Color::rgb(220, 38, 38)),
        (0, -12, Color::rgb(254, 240, 138), Color::rgb(234, 179, 8)),
        (10, -7, Color::rgb(110, 231, 183), Color::rgb(16, 185, 129)),
        (-11, 5, Color::rgb(125, 211, 252), Color::rgb(14, 116, 200)),
    ];
    for &(dx, dy, inner, outer) in &dots {
        let r_d = sc_i(5, size).max(3);
        fb.draw_circle_radial_aa(cx2 + sc_i(dx, size), cy2 + sc_i(dy, size), r_d, inner, outer, 255);
    }
    fb.draw_line_aa(
        (x + sc(22, size)) as i64,
        (y + sc(28, size)) as i64,
        (x + sc(34, size)) as i64,
        (y + sc(12, size)) as i64,
        (sc(2, size).max(1) as i64) * 10,
        Color::rgb(120, 74, 42),
        245,
    );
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
    // Iconic Apple App Store 3 overlapping AA rounded bars forming 'A'
    let cx = (x + size / 2) as i64;
    let top_y = (y + sc(9, size)) as i64;
    let bot_y = (y + sc(32, size)) as i64;
    let left_x = (x + sc(10, size)) as i64;
    let right_x = (x + sc(32, size)) as i64;
    let bar_y = (y + sc(25, size)) as i64;
    let st = (sc(3, size).max(2) as i64) * 12;
    fb.draw_line_aa(cx - 1, top_y, left_x, bot_y, st, color::WHITE, 250);
    fb.draw_line_aa(cx + 1, top_y, right_x, bot_y, st, Color::rgb(224, 242, 255), 245);
    fb.draw_line_aa(left_x - 1, bar_y, right_x + 1, bar_y, st, color::WHITE, 250);
}

fn draw_icon_settings(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(208, 214, 224),
        Color::rgb(110, 118, 132),
        true,
    );
    let cx = (x + size / 2) as i64;
    let cy = (y + size / 2) as i64;
    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size) as isize;
    // 12 precision machined AA gear teeth via radial capsule strokes + layered brushed titanium rings
    let tooth_t = (sc(2, size).max(1) as i64) * 14;
    let gear_shadow = Color::rgb(26, 30, 38);
    let gear_col = Color::rgb(64, 72, 86);
    let dirs: [(i64, i64); 6] = [
        (0, 14),
        (7, 12),
        (12, 7),
        (14, 0),
        (12, -7),
        (7, -12),
    ];
    for &(dx, dy) in &dirs {
        let sx = sc_i(dx as isize, size) as i64;
        let sy = sc_i(dy as isize, size) as i64;
        fb.draw_line_aa(cx - sx, cy - sy + 1, cx + sx, cy + sy + 1, tooth_t, gear_shadow, 90);
        fb.draw_line_aa(cx - sx, cy - sy, cx + sx, cy + sy, tooth_t, gear_col, 252);
    }
    fb.draw_circle_radial_aa(
        cx2,
        cy2,
        sc_i(23, size),
        Color::rgb(106, 116, 132),
        Color::rgb(46, 52, 64),
        255,
    );
    fb.draw_ring_aa(cx2, cy2, sc_i(23, size), sc_i(20, size), Color::rgb(220, 228, 240), 74);
    fb.draw_circle_radial_aa(
        cx2,
        cy2,
        sc_i(16, size),
        Color::rgb(222, 228, 238),
        Color::rgb(148, 156, 172),
        255,
    );
    fb.draw_ring_aa(cx2, cy2, sc_i(12, size), sc_i(8, size), Color::rgb(58, 66, 80), 238);
    fb.draw_circle_radial_aa(
        cx2,
        cy2,
        sc_i(7, size),
        Color::rgb(246, 250, 255),
        Color::rgb(176, 184, 198),
        255,
    );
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
    // Layered AA gabled roof eaves + warm glowing smart home window
    let s = (sc(2, size).max(1) as i64) * 14;
    fb.draw_line_aa(cx as i64, roof_y as i64, lx as i64, eave_y as i64, s, color::WHITE, 255);
    fb.draw_line_aa(cx as i64, roof_y as i64, rx as i64, eave_y as i64, s, color::WHITE, 255);
    // Warm amber radial glowing smart window
    let wx = (x + sc(21, size)) as isize * 2;
    let wy = (y + sc(28, size)) as isize * 2;
    fb.draw_circle_radial_aa(wx, wy, sc_i(7, size).max(3), Color::rgb(254, 240, 138), Color::rgb(245, 158, 11), 245);
}

/// Draws a crisp Apple-style glossy squircle icon containing a pure-integer 4-color Google Chrome wheel.
pub fn draw_icon_chrome(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(238, 242, 248),
        Color::rgb(220, 227, 238),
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
    let col_white = Color::rgb(244, 247, 252);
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

/// Draws crisp anti-aliased rounded-stroke vector digits (`'0'..='9'` and `':'`) using pure integer math.
/// Used as a high-clarity fallback on 0-disk Live ISO boots when `/disk/fonts/system.ttf` is absent.
pub fn draw_vector_digits_aa(
    fb: &mut Framebuffer,
    x: usize,
    y: usize,
    text: &str,
    digit_h: usize,
    color: Color,
) {
    let h = digit_h.max(10) as i64;
    let w = (h * 58 / 100).max(6);
    let half_h = h / 2;
    let gap = (h / 5).max(3);
    let thick = ((h * 11 / 100).max(1)) * 11;
    let mut cx = x as i64;
    let cy0 = y as i64 + 1;
    let cy1 = cy0 + half_h;
    let cy2 = cy0 + h - 2;

    for ch in text.chars() {
        if ch == ':' {
            let dot_x = cx + (h / 8).max(2);
            let r2 = ((h / 11).max(2) as isize) * 2;
            fb.draw_circle_aa(dot_x as isize * 2, (cy0 + half_h / 2) as isize * 2, r2, color);
            fb.draw_circle_aa(dot_x as isize * 2, (cy1 + half_h / 2) as isize * 2, r2, color);
            cx += (h / 4).max(4) + gap;
            continue;
        }
        let segs: u8 = match ch {
            '0' => 0b0111_111,
            '1' => 0b0000_110,
            '2' => 0b1011_011,
            '3' => 0b1001_111,
            '4' => 0b1100_110,
            '5' => 0b1101_101,
            '6' => 0b1111_101,
            '7' => 0b0000_111,
            '8' => 0b1111_111,
            '9' => 0b1101_111,
            _ => {
                cx += w / 2 + gap;
                continue;
            }
        };
        let lx = cx + 1;
        let rx = cx + w - 1;
        // a (top), b (top-right), c (bottom-right), d (bottom), e (bottom-left), f (top-left), g (mid)
        if (segs & 0b0000_001) != 0 {
            fb.draw_line_aa(lx + 1, cy0, rx - 1, cy0, thick, color, 252);
        }
        if (segs & 0b0000_010) != 0 {
            fb.draw_line_aa(rx, cy0 + 1, rx, cy1 - 1, thick, color, 252);
        }
        if (segs & 0b0000_100) != 0 {
            fb.draw_line_aa(rx, cy1 + 1, rx, cy2 - 1, thick, color, 252);
        }
        if (segs & 0b0001_000) != 0 {
            fb.draw_line_aa(lx + 1, cy2, rx - 1, cy2, thick, color, 252);
        }
        if (segs & 0b0010_000) != 0 {
            fb.draw_line_aa(lx, cy1 + 1, lx, cy2 - 1, thick, color, 252);
        }
        if (segs & 0b0100_000) != 0 {
            fb.draw_line_aa(lx, cy0 + 1, lx, cy1 - 1, thick, color, 252);
        }
        if (segs & 0b1000_000) != 0 {
            fb.draw_line_aa(lx + 1, cy1, rx - 1, cy1, thick, color, 252);
        }
        cx += w + gap;
    }
}

/// Renders a pure-integer glossy QQ-style Penguin Squircle icon (radial-shaded penguin + crimson scarf).
pub fn draw_icon_qq(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(32, 188, 255),
        Color::rgb(8, 102, 228),
        true,
    );
    let cx2 = (x * 2 + size) as isize;
    // Soft radial-shaded penguin body + head
    fb.draw_circle_radial_aa(
        cx2,
        (y + sc(26, size)) as isize * 2,
        sc_i(22, size).max(8),
        Color::rgb(46, 52, 66),
        Color::rgb(14, 16, 22),
        255,
    );
    fb.draw_circle_radial_aa(
        cx2,
        (y + sc(16, size)) as isize * 2,
        sc_i(17, size).max(6),
        Color::rgb(54, 60, 76),
        Color::rgb(16, 18, 24),
        255,
    );
    // Crisp radial-shaded pearl-white belly
    fb.draw_circle_radial_aa(
        cx2,
        (y + sc(28, size)) as isize * 2,
        sc_i(14, size).max(5),
        Color::rgb(255, 255, 255),
        Color::rgb(220, 232, 248),
        255,
    );
    // Two bright white eyes with glossy dark pupils and white specular catchlights
    let eye_y2 = (y + sc(14, size)) as isize * 2;
    let eye_dx = sc_i(5, size).max(2);
    let eye_r = sc_i(5, size).max(3);
    fb.draw_circle_aa(cx2 - eye_dx * 2, eye_y2, eye_r, color::WHITE);
    fb.draw_circle_aa(cx2 + eye_dx * 2, eye_y2, eye_r, color::WHITE);
    fb.draw_circle_aa(cx2 - eye_dx * 2 + 1, eye_y2, (eye_r / 2).max(1), Color::rgb(16, 20, 28));
    fb.draw_circle_aa(cx2 + eye_dx * 2 - 1, eye_y2, (eye_r / 2).max(1), Color::rgb(16, 20, 28));
    fb.draw_circle_aa_alpha(cx2 - eye_dx * 2, eye_y2 - 2, 1, color::WHITE, 210);
    fb.draw_circle_aa_alpha(cx2 + eye_dx * 2 - 2, eye_y2 - 2, 1, color::WHITE, 210);
    // Smooth rounded teardrop golden beak
    let beak_cx = (x + size / 2) as isize * 2;
    let beak_cy = (y + sc(19, size)) as isize * 2;
    fb.draw_circle_radial_aa(
        beak_cx,
        beak_cy,
        sc_i(5, size).max(3),
        Color::rgb(255, 214, 72),
        Color::rgb(245, 152, 12),
        255,
    );
    // Iconic vibrant crimson QQ scarf with subtle drop shadow & trailing ribbon
    let scarf_w = sc(20, size).max(8);
    let scarf_h = sc(4, size).max(2);
    let scarf_x = x + (size.saturating_sub(scarf_w)) / 2;
    let scarf_y = y + sc(21, size);
    fb.fill_rounded_rect_alpha(scarf_x, scarf_y + 1, scarf_w, scarf_h, 2, Color::rgb(0, 0, 0), 72);
    fb.fill_rounded_gradient_v(
        scarf_x,
        scarf_y,
        scarf_w,
        scarf_h,
        2,
        Color::rgb(255, 76, 82),
        Color::rgb(208, 28, 38),
    );
    fb.fill_rounded_gradient_v(
        scarf_x + scarf_w.saturating_sub(sc(5, size).max(3)),
        scarf_y + scarf_h.saturating_sub(1),
        sc(4, size).max(2),
        sc(6, size).max(3),
        1,
        Color::rgb(232, 42, 52),
        Color::rgb(176, 20, 30),
    );
    // Softly shaded golden feet
    let foot_w = sc(6, size).max(3);
    let foot_h = sc(3, size).max(2);
    let foot_y = y + sc(35, size);
    fb.fill_rounded_gradient_v(
        x + sc(12, size),
        foot_y,
        foot_w,
        foot_h,
        1,
        Color::rgb(255, 204, 64),
        Color::rgb(238, 146, 10),
    );
    fb.fill_rounded_gradient_v(
        x + sc(24, size),
        foot_y,
        foot_w,
        foot_h,
        1,
        Color::rgb(255, 204, 64),
        Color::rgb(238, 146, 10),
    );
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
    // Translucent layered cinema lens ring via smooth 4x4 AA ring primitive
    let ring_r2 = ((size * 34) / 50).max(8) as isize;
    fb.draw_ring_aa(cx2, cy2, ring_r2, (ring_r2 - 4).max(4), color::WHITE, 210);
    fb.draw_circle_radial_aa(
        cx2,
        cy2,
        (ring_r2 - 4).max(4),
        Color::rgb(232, 86, 156),
        Color::rgb(142, 42, 188),
        160,
    );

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

/// Renders an Apple macOS/iOS-style Calendar squircle icon displaying today's live CMOS RTC month & day.
pub fn draw_icon_calendar(fb: &mut Framebuffer, x: usize, y: usize, size: usize) {
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(254, 254, 255),
        Color::rgb(236, 240, 247),
        true,
    );
    if size < 14 {
        return;
    }
    let r = (size * 24 / 100).max(5);
    let hdr_h = sc(13, size).max(8);
    fb.fill_top_squircle_gradient_v(
        x,
        y,
        size,
        hdr_h,
        r,
        Color::rgb(255, 69, 58),
        Color::rgb(218, 40, 34),
    );
    if size >= 24 {
        let inset = (r * 3 / 5).max(4);
        let span_s = size.saturating_sub(inset * 2);
        if span_s > 0 {
            fb.fill_rect_alpha(x + inset, y + 1, span_s, 1, color::WHITE, 56);
        }
    }
    // Crisp hairline divider beneath smooth Apple Calendar red header (zero flanking pins)
    fb.fill_rect_alpha(
        x + 1,
        y + hdr_h,
        size.saturating_sub(2),
        1,
        Color::rgb(182, 42, 38),
        112,
    );

    // Dynamic live month + day number from CMOS RTC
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
    let has_ttf = crate::gfx::ttf::info().is_some() || crate::gfx::ttf::has_cjk_ttf();
    if size >= 34 && has_ttf {
        const MONTHS: [&str; 12] = [
            "JAN", "FEB", "MAR", "APR", "MAY", "JUN", "JUL", "AUG", "SEP", "OCT", "NOV", "DEC",
        ];
        let mon = MONTHS[(dt.month.clamp(1, 12) - 1) as usize];
        let mon_px = ((hdr_h * 64) / 100).clamp(8, 11) as u16;
        let mw = crate::gfx::ttf::text_width_px(mon, mon_px);
        if mw + 6 < size {
            let mx = x + size.saturating_sub(mw) / 2;
            let my = y + hdr_h.saturating_sub(mon_px as usize) / 2;
            crate::gfx::ttf::draw_str(fb, mx, my, mon, mon_px, Color::rgb(255, 250, 250), size);
        }
    }
    let body_y = y + hdr_h + 1;
    let body_h = size.saturating_sub(hdr_h + 2);
    if size >= 30 && has_ttf {
        let px_s = ((body_h * 74) / 100).clamp(14, 25) as u16;
        let tw = crate::gfx::ttf::text_width_px(day_str, px_s);
        let tx = x + size.saturating_sub(tw) / 2;
        let ty = body_y + body_h.saturating_sub(px_s as usize) / 2;
        crate::gfx::ttf::draw_str(fb, tx, ty, day_str, px_s, Color::rgb(24, 28, 36), size);
    } else if size >= 30 {
        let dh = ((body_h * 64) / 100).clamp(12, 20);
        let dw = (dh * 58 / 100).max(6);
        let gap = (dh / 5).max(3);
        let tw = day_str.len() * (dw + gap) - gap;
        let tx = x + size.saturating_sub(tw) / 2;
        let ty = body_y + body_h.saturating_sub(dh) / 2;
        draw_vector_digits_aa(fb, tx, ty, day_str, dh, Color::rgb(24, 28, 36));
    } else {
        let ty = body_y + body_h.saturating_sub(8) / 2;
        fb.draw_str_centered(x, ty, size, day_str, Color::rgb(24, 28, 36), None);
    }
    fb.draw_squircle_rim_aa(x, y, size, size, r, color::WHITE, 36);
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
    // Iconic macOS / iOS Photos translucent 8-petal rainbow pinwheel flower
    draw_squircle_base(
        fb,
        x,
        y,
        size,
        Color::rgb(255, 255, 255),
        Color::rgb(238, 242, 248),
        true,
    );
    let cx2 = (x * 2 + size) as isize;
    let cy2 = (y * 2 + size) as isize;
    let dist = sc_i(13, size).max(6);
    let d_diag = (dist * 707) / 1000;
    let pr = sc_i(9, size).max(4);
    let petals: [(isize, isize, Color); 8] = [
        (0, -dist, Color::rgb(255, 149, 0)),      // Top orange
        (d_diag, -d_diag, Color::rgb(255, 204, 0)), // Top-right amber
        (dist, 0, Color::rgb(163, 230, 53)),       // Right lime
        (d_diag, d_diag, Color::rgb(52, 199, 89)), // Bottom-right emerald
        (0, dist, Color::rgb(50, 173, 230)),       // Bottom cyan
        (-d_diag, d_diag, Color::rgb(0, 122, 255)),// Bottom-left blue
        (-dist, 0, Color::rgb(175, 82, 222)),      // Left violet
        (-d_diag, -d_diag, Color::rgb(255, 55, 95)), // Top-left coral
    ];
    for &(dx, dy, col) in &petals {
        fb.draw_circle_aa_alpha(cx2 + dx, cy2 + dy, pr, col, 185);
    }
    fb.draw_circle_aa_alpha(cx2, cy2, (pr / 2).max(2), color::WHITE, 210);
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

/// Authentic macOS Control Center double toggle-slider micro-icon (`14x12`, crisp AA).
pub fn draw_cc_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y + 1, 13, 5, 2, col, 225);
    fb.draw_circle_aa((x + 3) as isize * 2 + 1, (y + 3) as isize * 2 + 1, 3, col);
    fb.draw_rounded_rect_outline_alpha(x, y + 7, 13, 5, 2, col, 225);
    fb.draw_circle_aa((x + 9) as isize * 2 + 1, (y + 9) as isize * 2 + 1, 3, col);
}

/// Authentic macOS Spotlight magnifying glass micro-icon (`12x12`, smooth AA ring + angled handle).
pub fn draw_search_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    let cx2 = (x + 4) as isize * 2 + 1;
    let cy2 = (y + 4) as isize * 2 + 1;
    fb.draw_ring_aa(cx2, cy2 + 2, 9, 6, Color::rgb(0, 0, 0), 75);
    fb.draw_ring_aa(cx2, cy2, 9, 6, col, 240);
    fb.draw_line_aa((x + 7) as i64, (y + 7) as i64, (x + 11) as i64, (y + 11) as i64, 12, col, 240);
}

/// Sleek mini desktop monitor micro-icon (`14x11`) for Show Desktop button.
pub fn draw_desktop_mini_icon(fb: &mut Framebuffer, x: usize, y: usize, col: Color) {
    fb.draw_rounded_rect_outline_alpha(x, y, 13, 9, 2, col, 220);
    fb.fill_rect_alpha(x + 2, y + 2, 9, 5, col, 70);
    fb.fill_rect(x + 4, y + 10, 5, 1, col);
}

/// Crisp anti-aliased concentric-arc Wi-Fi signal micro-icon (`13x10`, pure integer math).
pub fn draw_wifi_icon(fb: &mut Framebuffer, x: usize, y: usize, active: bool, col: Color) {
    let alpha = if active { 238 } else { 95 };
    let cx8 = ((x + 6) as i64) * 8 + 4;
    let cy8 = ((y + 8) as i64) * 8 + 4;
    // Two smooth 4x4 supersampled curved upper arcs (outer r=6.8..8.0, inner r=3.8..5.0)
    let bands: [(i64, i64); 2] = [(54 * 54, 64 * 64), (30 * 30, 40 * 40)];
    for py in y.saturating_sub(1)..=(y + 9) {
        let py8 = (py as i64) * 8;
        for px in x.saturating_sub(1)..=(x + 13) {
            let px8 = (px as i64) * 8;
            let mut hits = 0u16;
            for sy in 0..4i64 {
                let dy = py8 + sy * 2 + 1 - cy8;
                if dy >= 0 {
                    continue;
                }
                let max_dx = (-dy * 11) / 10;
                let dy2 = dy * dy;
                for sx in 0..4i64 {
                    let dx = px8 + sx * 2 + 1 - cx8;
                    if dx.abs() > max_dx {
                        continue;
                    }
                    let d2 = dx * dx + dy2;
                    if (d2 >= bands[0].0 && d2 <= bands[0].1)
                        || (d2 >= bands[1].0 && d2 <= bands[1].1)
                    {
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let eff = (((hits as u32) * (alpha as u32) + 8) / 16) as u8;
                if eff > 0 {
                    fb.blend_pixel(px, py, col, eff);
                }
            }
        }
    }
    fb.draw_circle_aa_alpha((x + 6) as isize * 2 + 1, (y + 8) as isize * 2 + 1, 3, col, alpha);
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
