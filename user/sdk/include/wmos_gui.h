/*
 * WMOS v34.0.0 Native Ring-3 WindowServer GUI App SDK (<wmos_gui.h>)
 *
 * Allows C99 user-space applications compiled on-device with TinyCC (`cc app.c`)
 * to create native macOS Sequoia-framed desktop windows, blit RGB32 pixel surfaces,
 * and receive real mouse/keyboard events via WindowServer IPC syscalls (510..=513).
 */
#ifndef _WMOS_GUI_H
#define _WMOS_GUI_H

#include <stdint.h>

#define SYS_WMOS_WIN_OPEN    510
#define SYS_WMOS_WIN_PRESENT 511
#define SYS_WMOS_WIN_POLL    512
#define SYS_WMOS_WIN_CLOSE   513

#define WMOS_EV_NONE       0
#define WMOS_EV_MOUSE_DOWN 1
#define WMOS_EV_KEY_CHAR   2
#define WMOS_EV_CLOSE      3

typedef struct {
    uint32_t kind;
    int32_t a;
    int32_t b;
} wmos_win_event_t;

#if defined(__GNUC__) && !defined(__TINYC__) && defined(__x86_64__) && !defined(_WIN32)
static inline long __wmos_syscall1(long n, long a1) {
    long ret = n;
    __asm__ volatile("syscall" : "+a"(ret) : "D"(a1) : "rcx", "r11", "memory");
    return ret;
}
static inline long __wmos_syscall2(long n, long a1, long a2) {
    long ret = n;
    __asm__ volatile("syscall" : "+a"(ret) : "D"(a1), "S"(a2) : "rcx", "r11", "memory");
    return ret;
}
static inline long __wmos_syscall3(long n, long a1, long a2, long a3) {
    long ret = n;
    __asm__ volatile("syscall" : "+a"(ret) : "D"(a1), "S"(a2), "d"(a3) : "rcx", "r11", "memory");
    return ret;
}
#else
extern long __wmos_syscall1(long n, long a1);
extern long __wmos_syscall2(long n, long a1, long a2);
extern long __wmos_syscall3(long n, long a1, long a2, long a3);
#endif

static inline uint32_t wmos_rgb(uint8_t r, uint8_t g, uint8_t b) {
    return ((uint32_t)r << 16) | ((uint32_t)g << 8) | (uint32_t)b;
}

static inline int wmos_win_open(const char *title, int w, int h) {
    return (int)__wmos_syscall3(SYS_WMOS_WIN_OPEN, (long)(uintptr_t)title, (long)w, (long)h);
}

static inline int wmos_win_present(int win_id, const uint32_t *pixels, int count) {
    return (int)__wmos_syscall3(SYS_WMOS_WIN_PRESENT, (long)win_id, (long)(uintptr_t)pixels, (long)count);
}

static inline int wmos_win_poll(int win_id, wmos_win_event_t *ev) {
    return (int)__wmos_syscall2(SYS_WMOS_WIN_POLL, (long)win_id, (long)(uintptr_t)ev);
}

static inline int wmos_win_close(int win_id) {
    return (int)__wmos_syscall1(SYS_WMOS_WIN_CLOSE, (long)win_id);
}

static inline void wmos_fill_rect(uint32_t *buf, int bw, int bh, int x, int y, int w, int h, uint32_t col) {
    int yy, xx;
    for (yy = y; yy < y + h; yy++) {
        if (yy < 0 || yy >= bh) continue;
        for (xx = x; xx < x + w; xx++) {
            if (xx < 0 || xx >= bw) continue;
            buf[yy * bw + xx] = col;
        }
    }
}

#endif /* _WMOS_GUI_H */
