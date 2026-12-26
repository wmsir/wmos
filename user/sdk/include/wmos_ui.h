/*
 * WMOS v38.0.0 Commercial Ring-3 GUI Component Toolkit SDK (<wmos_ui.h>)
 *
 * Builds declarative / immediate-mode Sequoia-styled desktop widgets on top of
 * <wmos_gui.h> WindowServer IPC (510..=515): rounded cards, buttons, sliders,
 * progress bars, tabs, textboxes, scrollable lists, and shared OS clipboard & IME.
 */
#ifndef _WMOS_UI_H
#define _WMOS_UI_H

#include <stdint.h>
#include <wmos_gui.h>

#define SYS_WMOS_CLIPBOARD 514
#define SYS_WMOS_WIN_IME   515

#define WMOS_CLIP_GET 0
#define WMOS_CLIP_SET 1

/* Sequoia Dark Theme Palette */
#define WMOS_COL_BG       0x131722u
#define WMOS_COL_CARD     0x1C2233u
#define WMOS_COL_BORDER   0x2F3952u
#define WMOS_COL_ACCENT   0x3B82F6u
#define WMOS_COL_GREEN    0x10B981u
#define WMOS_COL_AMBER    0xF59E0Bu
#define WMOS_COL_TEXT     0xF1F5F9u
#define WMOS_COL_MUTED    0x94A3B8u

typedef struct {
    uint32_t *pixels;
    int width;
    int height;
} wmos_ui_canvas_t;

static inline int wmos_clipboard_set(const char *text, int len) {
    return (int)__wmos_syscall3(SYS_WMOS_CLIPBOARD, WMOS_CLIP_SET, (long)(uintptr_t)text, (long)len);
}

static inline int wmos_clipboard_get(char *out, int cap) {
    return (int)__wmos_syscall3(SYS_WMOS_CLIPBOARD, WMOS_CLIP_GET, (long)(uintptr_t)out, (long)cap);
}

static inline int wmos_win_poll_ime(int win_id, char *out, int cap) {
    return (int)__wmos_syscall3(SYS_WMOS_WIN_IME, (long)win_id, (long)(uintptr_t)out, (long)cap);
}

static inline void wmos_ui_clear(wmos_ui_canvas_t *c, uint32_t col) {
    int n = c->width * c->height;
    for (int i = 0; i < n; i++) c->pixels[i] = col;
}

static inline void wmos_ui_rect(wmos_ui_canvas_t *c, int x, int y, int w, int h, uint32_t col) {
    wmos_fill_rect(c->pixels, c->width, c->height, x, y, w, h, col);
}

static inline void wmos_ui_border(wmos_ui_canvas_t *c, int x, int y, int w, int h, uint32_t col) {
    wmos_ui_rect(c, x, y, w, 1, col);
    wmos_ui_rect(c, x, y + h - 1, w, 1, col);
    wmos_ui_rect(c, x, y, 1, h, col);
    wmos_ui_rect(c, x + w - 1, y, 1, h, col);
}

static inline void wmos_ui_card(wmos_ui_canvas_t *c, int x, int y, int w, int h) {
    wmos_ui_rect(c, x + 1, y + 1, w - 2, h - 2, WMOS_COL_CARD);
    wmos_ui_border(c, x, y, w, h, WMOS_COL_BORDER);
}

/* Compact built-in 5x7 ASCII glyph rows for self-contained Ring-3 widget labels */
static inline void wmos_ui_draw_char(wmos_ui_canvas_t *c, int x, int y, char ch, uint32_t col) {
    static const uint8_t digits[10][5] = {
        {0x3E,0x51,0x49,0x45,0x3E},{0x00,0x42,0x7F,0x40,0x00},{0x42,0x61,0x51,0x49,0x46},
        {0x21,0x41,0x45,0x4B,0x31},{0x18,0x14,0x12,0x7F,0x10},{0x27,0x45,0x45,0x45,0x39},
        {0x3C,0x4A,0x49,0x49,0x30},{0x01,0x71,0x09,0x05,0x03},{0x36,0x49,0x49,0x49,0x36},
        {0x06,0x49,0x49,0x29,0x1E}
    };
    static const uint8_t letters[26][5] = {
        {0x7E,0x11,0x11,0x11,0x7E},{0x7F,0x49,0x49,0x49,0x36},{0x3E,0x41,0x41,0x41,0x22},
        {0x7F,0x41,0x41,0x22,0x1C},{0x7F,0x49,0x49,0x49,0x41},{0x7F,0x09,0x09,0x09,0x01},
        {0x3E,0x41,0x49,0x49,0x7A},{0x7F,0x08,0x08,0x08,0x7F},{0x00,0x41,0x7F,0x41,0x00},
        {0x20,0x40,0x41,0x3F,0x01},{0x7F,0x08,0x14,0x22,0x41},{0x7F,0x40,0x40,0x40,0x40},
        {0x7F,0x02,0x0C,0x02,0x7F},{0x7F,0x04,0x08,0x10,0x7F},{0x3E,0x41,0x41,0x41,0x3E},
        {0x7F,0x09,0x09,0x09,0x06},{0x3E,0x41,0x51,0x21,0x5E},{0x7F,0x09,0x19,0x29,0x46},
        {0x46,0x49,0x49,0x49,0x31},{0x01,0x01,0x7F,0x01,0x01},{0x3F,0x40,0x40,0x40,0x3F},
        {0x1F,0x20,0x40,0x20,0x1F},{0x3F,0x40,0x38,0x40,0x3F},{0x63,0x14,0x08,0x14,0x63},
        {0x07,0x08,0x70,0x08,0x07},{0x61,0x51,0x49,0x45,0x43}
    };
    const uint8_t *cols = 0;
    if (ch >= '0' && ch <= '9') cols = digits[ch - '0'];
    else if (ch >= 'A' && ch <= 'Z') cols = letters[ch - 'A'];
    else if (ch >= 'a' && ch <= 'z') cols = letters[ch - 'a'];
    if (!cols) return;
    for (int cx = 0; cx < 5; cx++) {
        uint8_t bits = cols[cx];
        for (int ry = 0; ry < 7; ry++) {
            if (bits & (1u << ry)) {
                int px = x + cx, py = y + ry;
                if (px >= 0 && px < c->width && py >= 0 && py < c->height) {
                    c->pixels[py * c->width + px] = col;
                }
            }
        }
    }
}

static inline void wmos_ui_text(wmos_ui_canvas_t *c, int x, int y, const char *s, uint32_t col) {
    int cx = x;
    while (*s) {
        wmos_ui_draw_char(c, cx, y, *s, col);
        cx += 6;
        s++;
    }
}

static inline void wmos_ui_button(wmos_ui_canvas_t *c, int x, int y, int w, int h, const char *label, int primary) {
    wmos_ui_rect(c, x, y, w, h, primary ? WMOS_COL_ACCENT : 0x263047u);
    wmos_ui_border(c, x, y, w, h, primary ? 0x60A5FAu : WMOS_COL_BORDER);
    wmos_ui_text(c, x + 10, y + (h - 7) / 2, label, WMOS_COL_TEXT);
}

static inline void wmos_ui_progress(wmos_ui_canvas_t *c, int x, int y, int w, int h, int pct, uint32_t fill_col) {
    if (pct < 0) pct = 0;
    if (pct > 100) pct = 100;
    wmos_ui_rect(c, x, y, w, h, 0x0F172Au);
    int fw = (w - 2) * pct / 100;
    if (fw > 0) wmos_ui_rect(c, x + 1, y + 1, fw, h - 2, fill_col);
    wmos_ui_border(c, x, y, w, h, WMOS_COL_BORDER);
}

static inline void wmos_ui_slider(wmos_ui_canvas_t *c, int x, int y, int w, int pct) {
    wmos_ui_progress(c, x, y + 4, w, 6, pct, WMOS_COL_ACCENT);
    int kx = x + (w - 10) * pct / 100;
    wmos_ui_rect(c, kx, y, 10, 14, WMOS_COL_TEXT);
}

static inline void wmos_ui_tabs(wmos_ui_canvas_t *c, int x, int y, const char **labels, int count, int active) {
    int cx = x;
    for (int i = 0; i < count; i++) {
        int tw = 74;
        wmos_ui_rect(c, cx, y, tw, 22, i == active ? WMOS_COL_ACCENT : 0x1E263Au);
        wmos_ui_text(c, cx + 8, y + 7, labels[i], WMOS_COL_TEXT);
        cx += tw + 6;
    }
}

static inline void wmos_ui_textbox(wmos_ui_canvas_t *c, int x, int y, int w, int h, const char *value) {
    wmos_ui_rect(c, x, y, w, h, 0x0B1020u);
    wmos_ui_border(c, x, y, w, h, WMOS_COL_ACCENT);
    wmos_ui_text(c, x + 8, y + (h - 7) / 2, value, WMOS_COL_TEXT);
}

static inline void wmos_ui_list(wmos_ui_canvas_t *c, int x, int y, int w, const char **items, int count, int selected) {
    for (int i = 0; i < count; i++) {
        int ry = y + i * 20;
        wmos_ui_rect(c, x, ry, w, 19, i == selected ? 0x253555u : 0x151B2Bu);
        wmos_ui_text(c, x + 8, ry + 6, items[i], i == selected ? WMOS_COL_TEXT : WMOS_COL_MUTED);
    }
    wmos_ui_border(c, x, y, w, count * 20, WMOS_COL_BORDER);
}

/* ============================================================================
 * WMOS v44.0.0 Commercial UI Toolkit Expansion
 * Themes (Dark / Light), Menu Bar, Dropdown Menu, Overlay ScrollView,
 * Modal Sheet Dialog, and Floating Translucent Toast Banner
 * ============================================================================ */

typedef struct {
    uint32_t bg;
    uint32_t surface;
    uint32_t surface_alt;
    uint32_t border;
    uint32_t accent;
    uint32_t accent_border;
    uint32_t text;
    uint32_t text_muted;
    uint32_t text_on_accent;
    uint32_t menubar_bg;
    uint32_t menu_bg;
    uint32_t menu_hover;
    uint32_t scroll_track;
    uint32_t scroll_thumb;
    uint32_t backdrop;
    uint32_t shadow;
    uint32_t toast_bg;
    int is_dark;
} wmos_ui_theme_t;

#if defined(__GNUC__) || defined(__clang__) || defined(__TINYC__)
#define _WMOS_UI_UNUSED __attribute__((unused))
#else
#define _WMOS_UI_UNUSED
#endif

static const wmos_ui_theme_t WMOS_THEME_DARK _WMOS_UI_UNUSED = {
    0x131722u, /* bg */
    0x1C2233u, /* surface */
    0x263047u, /* surface_alt */
    0x2F3952u, /* border */
    0x3B82F6u, /* accent */
    0x60A5FAu, /* accent_border */
    0xF1F5F9u, /* text */
    0x94A3B8u, /* text_muted */
    0xFFFFFFu, /* text_on_accent */
    0x111827u, /* menubar_bg */
    0x1E2538u, /* menu_bg */
    0x2563EBu, /* menu_hover */
    0x151B2Bu, /* scroll_track */
    0x64748Bu, /* scroll_thumb */
    0x050811u, /* backdrop */
    0x02040Au, /* shadow */
    0x1E293Bu, /* toast_bg */
    1          /* is_dark */
};

static const wmos_ui_theme_t WMOS_THEME_LIGHT _WMOS_UI_UNUSED = {
    0xF3F5F9u, /* bg */
    0xFFFFFFu, /* surface */
    0xE5EAF2u, /* surface_alt */
    0xCBD5E1u, /* border */
    0x2563EBu, /* accent */
    0x60A5FAu, /* accent_border */
    0x0F172Au, /* text */
    0x64748Bu, /* text_muted */
    0xFFFFFFu, /* text_on_accent */
    0xE8EDF5u, /* menubar_bg */
    0xFFFFFFu, /* menu_bg */
    0x2563EBu, /* menu_hover */
    0xE2E8F0u, /* scroll_track */
    0x94A3B8u, /* scroll_thumb */
    0x0F172Au, /* backdrop */
    0x334155u, /* shadow */
    0xFFFFFFu, /* toast_bg */
    0          /* is_dark */
};

static inline wmos_ui_theme_t *_wmos_ui_theme_state(void) {
    static int initialized = 0;
    static wmos_ui_theme_t current;
    if (!initialized) {
        current = WMOS_THEME_DARK;
        initialized = 1;
    }
    return &current;
}

static inline void wmos_ui_set_theme(const wmos_ui_theme_t *theme) {
    if (!theme) return;
    *_wmos_ui_theme_state() = *theme;
}

static inline const wmos_ui_theme_t *wmos_ui_get_theme(void) {
    return _wmos_ui_theme_state();
}

static inline int _wmos_ui_strlen(const char *s) {
    int n = 0;
    if (!s) return 0;
    while (s[n]) n++;
    return n;
}

static inline uint32_t wmos_ui_blend_pixel(uint32_t dst, uint32_t src, uint8_t alpha) {
    uint32_t inv = 255u - (uint32_t)alpha;
    uint32_t sr = (src >> 16) & 0xFFu;
    uint32_t sg = (src >> 8) & 0xFFu;
    uint32_t sb = src & 0xFFu;
    uint32_t dr = (dst >> 16) & 0xFFu;
    uint32_t dg = (dst >> 8) & 0xFFu;
    uint32_t db = dst & 0xFFu;
    uint32_t r = (sr * (uint32_t)alpha + dr * inv) / 255u;
    uint32_t g = (sg * (uint32_t)alpha + dg * inv) / 255u;
    uint32_t b = (sb * (uint32_t)alpha + db * inv) / 255u;
    return (r << 16) | (g << 8) | b;
}

static inline void wmos_ui_blend_rect(wmos_ui_canvas_t *c, int x, int y, int w, int h, uint32_t col, uint8_t alpha) {
    if (!c || !c->pixels || w <= 0 || h <= 0) return;
    int x0 = x < 0 ? 0 : x;
    int y0 = y < 0 ? 0 : y;
    int x1 = x + w > c->width ? c->width : x + w;
    int y1 = y + h > c->height ? c->height : y + h;
    for (int py = y0; py < y1; py++) {
        uint32_t *row = c->pixels + py * c->width;
        for (int px = x0; px < x1; px++) {
            row[px] = wmos_ui_blend_pixel(row[px], col, alpha);
        }
    }
}

static inline void _wmos_ui_text_clipped(wmos_ui_canvas_t *c, int x, int y, int max_w, const char *s, uint32_t col) {
    if (!c || !c->pixels || !s || max_w < 5) return;
    int cx = x;
    int limit = x + max_w;
    while (*s && cx + 5 <= limit) {
        wmos_ui_draw_char(c, cx, y, *s, col);
        cx += 6;
        s++;
    }
}

/* Sequoia top menu bar spanning canvas width with active pill highlight */
static inline void wmos_ui_menubar(wmos_ui_canvas_t *c, const char **items, int count, int active_idx) {
    if (!c || !c->pixels || c->width <= 0 || c->height <= 0) return;
    const wmos_ui_theme_t *th = wmos_ui_get_theme();
    int bar_h = 24;
    wmos_ui_rect(c, 0, 0, c->width, bar_h, th->menubar_bg);
    wmos_ui_rect(c, 0, bar_h - 1, c->width, 1, th->border);
    if (!items || count <= 0) return;

    int cx = 8;
    for (int i = 0; i < count; i++) {
        const char *label = items[i] ? items[i] : "";
        int len = _wmos_ui_strlen(label);
        int iw = len * 6 + 16;
        if (iw < 40) iw = 40;
        if (cx >= c->width - 4) break;
        if (cx + iw > c->width - 4) iw = c->width - 4 - cx;

        if (i == active_idx) {
            wmos_ui_rect(c, cx + 1, 3, iw - 2, bar_h - 6, th->accent);
            wmos_ui_rect(c, cx, 4, iw, bar_h - 8, th->accent);
            _wmos_ui_text_clipped(c, cx + 8, 8, iw - 12, label, th->text_on_accent);
        } else {
            _wmos_ui_text_clipped(c, cx + 8, 8, iw - 12, label, th->text);
        }
        cx += iw + 4;
    }
}

/* Frosted Sequoia dropdown menu with soft shadow, separators ("-"), and hover highlight */
static inline void wmos_ui_dropdown_menu(wmos_ui_canvas_t *c, int x, int y, int w, const char **items, int count, int hover_idx) {
    if (!c || !c->pixels || w <= 8) return;
    const wmos_ui_theme_t *th = wmos_ui_get_theme();
    int row_h = 22;
    int h = (count > 0 ? count * row_h : 12) + 8;

    /* Translucent drop shadow + frosted panel */
    wmos_ui_blend_rect(c, x + 3, y + 4, w, h, th->shadow, 96);
    wmos_ui_rect(c, x, y, w, h, th->menu_bg);
    wmos_ui_border(c, x, y, w, h, th->border);
    if (!items || count <= 0) return;

    for (int i = 0; i < count; i++) {
        int ry = y + 4 + i * row_h;
        const char *label = items[i] ? items[i] : "";
        if (label[0] == '-' && (label[1] == '\0' || label[1] == '-')) {
            wmos_ui_rect(c, x + 8, ry + row_h / 2, w - 16, 1, th->border);
            continue;
        }
        if (i == hover_idx) {
            wmos_ui_rect(c, x + 4, ry + 1, w - 8, row_h - 2, th->menu_hover);
            _wmos_ui_text_clipped(c, x + 10, ry + 7, w - 20, label, th->text_on_accent);
        } else {
            _wmos_ui_text_clipped(c, x + 10, ry + 7, w - 20, label, th->text);
        }
    }
}

/* Scrollable viewport frame with macOS-style overlay pill scrollbar thumb */
static inline void wmos_ui_scrollview(wmos_ui_canvas_t *c, int x, int y, int w, int h, int scroll_y, int content_h) {
    if (!c || !c->pixels || w <= 4 || h <= 4) return;
    const wmos_ui_theme_t *th = wmos_ui_get_theme();

    wmos_ui_rect(c, x + 1, y + 1, w - 2, h - 2, th->surface);
    wmos_ui_border(c, x, y, w, h, th->border);

    if (w < 14 || h < 14) return;

    int track_w = 5;
    int track_x = x + w - track_w - 3;
    int track_y = y + 4;
    int track_h = h - 8;
    if (track_h <= 4) return;

    wmos_ui_blend_rect(c, track_x, track_y, track_w, track_h, th->scroll_track, 140);

    if (content_h <= h) {
        wmos_ui_rect(c, track_x + 1, track_y, track_w - 2, track_h, th->scroll_thumb);
        return;
    }

    int max_scroll = content_h - h;
    int clamped = scroll_y;
    if (clamped < 0) clamped = 0;
    if (clamped > max_scroll) clamped = max_scroll;

    int64_t thumb_h_64 = ((int64_t)track_h * (int64_t)h) / (int64_t)content_h;
    int min_thumb = track_h < 16 ? track_h : 16;
    int thumb_h = (int)thumb_h_64;
    if (thumb_h < min_thumb) thumb_h = min_thumb;
    if (thumb_h > track_h) thumb_h = track_h;

    int avail = track_h - thumb_h;
    int thumb_y = track_y;
    if (avail > 0 && max_scroll > 0) {
        thumb_y = track_y + (int)(((int64_t)avail * (int64_t)clamped) / (int64_t)max_scroll);
    }

    /* Rounded-cap macOS overlay scrollbar thumb */
    if (thumb_h >= 4) {
        wmos_ui_rect(c, track_x + 1, thumb_y, track_w - 2, 1, th->scroll_thumb);
        wmos_ui_rect(c, track_x, thumb_y + 1, track_w, thumb_h - 2, th->scroll_thumb);
        wmos_ui_rect(c, track_x + 1, thumb_y + thumb_h - 1, track_w - 2, 1, th->scroll_thumb);
    } else {
        wmos_ui_rect(c, track_x, thumb_y, track_w, thumb_h, th->scroll_thumb);
    }
}

/* Centered modal dialog sheet with backdrop dimming & primary/secondary Sequoia buttons */
static inline void wmos_ui_dialog(
    wmos_ui_canvas_t *c,
    const char *title,
    const char *body,
    const char *ok_label,
    const char *cancel_label
) {
    if (!c || !c->pixels || c->width <= 0 || c->height <= 0) return;
    const wmos_ui_theme_t *th = wmos_ui_get_theme();

    /* Backdrop dimming across entire canvas */
    wmos_ui_blend_rect(c, 0, 0, c->width, c->height, th->backdrop, 148);

    int dw = c->width - 48;
    if (dw > 320) dw = 320;
    if (dw < 160) dw = c->width > 16 ? c->width - 16 : c->width;
    int dh = 128;
    if (dh > c->height - 20) dh = c->height > 20 ? c->height - 20 : c->height;
    int dx = (c->width - dw) / 2;
    int dy = (c->height - dh) / 2;

    /* Drop shadow + sheet body + accent top hairline */
    wmos_ui_blend_rect(c, dx + 4, dy + 6, dw, dh, th->shadow, 128);
    wmos_ui_rect(c, dx, dy, dw, dh, th->surface);
    wmos_ui_rect(c, dx + 1, dy + 1, dw - 2, 2, th->accent);
    wmos_ui_border(c, dx, dy, dw, dh, th->border);

    if (title) {
        _wmos_ui_text_clipped(c, dx + 14, dy + 13, dw - 28, title, th->text);
    }
    wmos_ui_rect(c, dx + 10, dy + 28, dw - 20, 1, th->border);

    /* Body lines with simple newline and width wrapping */
    if (body) {
        int bx = dx + 14;
        int by = dy + 38;
        int max_line_y = dy + dh - 44;
        int max_x = dx + dw - 14;
        const char *p = body;
        while (*p && by + 7 <= max_line_y) {
            if (*p == '\n') {
                bx = dx + 14;
                by += 11;
                p++;
                continue;
            }
            if (bx + 5 > max_x) {
                bx = dx + 14;
                by += 11;
                if (by + 7 > max_line_y) break;
            }
            wmos_ui_draw_char(c, bx, by, *p, th->text_muted);
            bx += 6;
            p++;
        }
    }

    /* Sequoia primary (OK) and secondary (Cancel) action buttons */
    int btn_h = 24;
    int btn_y = dy + dh - btn_h - 12;
    int right_edge = dx + dw - 14;

    if (ok_label) {
        int bw = _wmos_ui_strlen(ok_label) * 6 + 22;
        if (bw < 64) bw = 64;
        if (bw > (dw - 36) / 2) bw = (dw - 36) / 2;
        int bx = right_edge - bw;
        wmos_ui_rect(c, bx, btn_y, bw, btn_h, th->accent);
        wmos_ui_border(c, bx, btn_y, bw, btn_h, th->accent_border);
        int tx = bx + (bw - _wmos_ui_strlen(ok_label) * 6) / 2;
        if (tx < bx + 4) tx = bx + 4;
        _wmos_ui_text_clipped(c, tx, btn_y + (btn_h - 7) / 2, bw - 8, ok_label, th->text_on_accent);
        right_edge = bx - 8;
    }

    if (cancel_label) {
        int bw = _wmos_ui_strlen(cancel_label) * 6 + 22;
        if (bw < 64) bw = 64;
        if (bw > (dw - 36) / 2) bw = (dw - 36) / 2;
        int bx = right_edge - bw;
        if (bx < dx + 12) bx = dx + 12;
        wmos_ui_rect(c, bx, btn_y, bw, btn_h, th->surface_alt);
        wmos_ui_border(c, bx, btn_y, bw, btn_h, th->border);
        int tx = bx + (bw - _wmos_ui_strlen(cancel_label) * 6) / 2;
        if (tx < bx + 4) tx = bx + 4;
        _wmos_ui_text_clipped(c, tx, btn_y + (btn_h - 7) / 2, bw - 8, cancel_label, th->text);
    }
}

/* Floating translucent notification banner with left accent bar */
static inline void wmos_ui_toast(wmos_ui_canvas_t *c, const char *message, uint32_t accent_col) {
    if (!c || !c->pixels || c->width <= 16 || c->height <= 16) return;
    const wmos_ui_theme_t *th = wmos_ui_get_theme();
    const char *msg = message ? message : "";
    int msg_len = _wmos_ui_strlen(msg);

    int tw = msg_len * 6 + 28;
    if (tw < 120) tw = 120;
    if (tw > c->width - 20) tw = c->width - 20;
    int th_h = 28;
    if (th_h > c->height - 8) th_h = c->height - 8;

    int tx = (c->width - tw) / 2;
    int ty = c->height - th_h - 12;
    if (ty < 4) ty = 4;

    wmos_ui_blend_rect(c, tx + 2, ty + 3, tw, th_h, th->shadow, 96);
    wmos_ui_blend_rect(c, tx, ty, tw, th_h, th->toast_bg, 220);
    wmos_ui_border(c, tx, ty, tw, th_h, th->border);
    wmos_ui_rect(c, tx + 1, ty + 1, 4, th_h - 2, accent_col);
    _wmos_ui_text_clipped(c, tx + 12, ty + (th_h - 7) / 2, tw - 18, msg, th->text);
}

#endif /* _WMOS_UI_H */
