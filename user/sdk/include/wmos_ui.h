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
    return (int)__wmos_syscall3(SYS_WMOS_CLIPBOARD, WMOS_CLIP_SET, (long)text, (long)len);
}

static inline int wmos_clipboard_get(char *out, int cap) {
    return (int)__wmos_syscall3(SYS_WMOS_CLIPBOARD, WMOS_CLIP_GET, (long)out, (long)cap);
}

static inline int wmos_win_poll_ime(int win_id, char *out, int cap) {
    return (int)__wmos_syscall3(SYS_WMOS_WIN_IME, (long)win_id, (long)out, (long)cap);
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

#endif /* _WMOS_UI_H */
