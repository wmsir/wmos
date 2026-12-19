/*
 * WMOS v34.0.0 Native Ring-3 C99 GUI App Demo (/home/wmos/Code/gui_demo.c)
 * Compile & run inside WMOS:
 *   cc /home/wmos/Code/gui_demo.c -o /disk/bin/gui_demo.elf
 *   gui_demo
 */
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include <wmos_gui.h>

#define WIN_W 340
#define WIN_H 200

int main(int argc, char **argv) {
    int win_id = wmos_win_open("WMOS C99 Native GUI App", WIN_W, WIN_H);
    if (win_id <= 0) {
        printf("GUI_DEMO_FAIL: wmos_win_open returned %d\n", win_id);
        return 1;
    }

    uint32_t *fb = (uint32_t *)malloc((size_t)(WIN_W * WIN_H) * sizeof(uint32_t));
    if (!fb) {
        wmos_win_close(win_id);
        return 2;
    }

    /* Render smooth Sequoia aurora gradient + glass card + color swatches */
    for (int y = 0; y < WIN_H; y++) {
        uint8_t r = (uint8_t)(18 + (y * 36) / WIN_H);
        uint8_t g = (uint8_t)(28 + (y * 62) / WIN_H);
        uint8_t b = (uint8_t)(58 + (y * 92) / WIN_H);
        uint32_t row_col = wmos_rgb(r, g, b);
        for (int x = 0; x < WIN_W; x++) {
            fb[y * WIN_W + x] = row_col;
        }
    }

    /* Glass accent panel & Apple-style rainbow bars */
    wmos_fill_rect(fb, WIN_W, WIN_H, 20, 22, WIN_W - 40, 156, wmos_rgb(28, 36, 54));
    wmos_fill_rect(fb, WIN_W, WIN_H, 20, 22, WIN_W - 40, 4, wmos_rgb(56, 189, 248));
    wmos_fill_rect(fb, WIN_W, WIN_H, 36, 44, 60, 44, wmos_rgb(16, 185, 129));
    wmos_fill_rect(fb, WIN_W, WIN_H, 108, 44, 60, 44, wmos_rgb(59, 130, 246));
    wmos_fill_rect(fb, WIN_W, WIN_H, 180, 44, 60, 44, wmos_rgb(168, 85, 247));
    wmos_fill_rect(fb, WIN_W, WIN_H, 252, 44, 52, 44, wmos_rgb(245, 158, 11));
    wmos_fill_rect(fb, WIN_W, WIN_H, 36, 106, WIN_W - 72, 16, wmos_rgb(51, 65, 85));
    wmos_fill_rect(fb, WIN_W, WIN_H, 36, 106, 196, 16, wmos_rgb(56, 189, 248));
    wmos_fill_rect(fb, WIN_W, WIN_H, 36, 136, WIN_W - 72, 24, wmos_rgb(37, 99, 235));

    int pres = wmos_win_present(win_id, fb, WIN_W * WIN_H);
    free(fb);
    if (pres < 0) {
        printf("GUI_DEMO_FAIL: present returned %d\n", pres);
        wmos_win_close(win_id);
        return 3;
    }

    wmos_win_event_t ev;
    int got_ev = wmos_win_poll(win_id, &ev);
    if (argc > 1 && strcmp(argv[1], "--close") == 0) {
        wmos_win_close(win_id);
    }
    printf("GUI_DEMO_PASS win_id=%d pixels=%d poll=%d\n", win_id, WIN_W * WIN_H, got_ev);
    return 0;
}
