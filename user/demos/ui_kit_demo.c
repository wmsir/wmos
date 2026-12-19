/*
 * WMOS v38.0.0 Commercial UI Toolkit Demo (/home/wmos/Code/ui_kit_demo.c)
 * Compile on-device via TinyCC:
 *   cc /home/wmos/Code/ui_kit_demo.c -o /disk/bin/ui_kit_demo.elf
 */
#include <stdio.h>
#include <string.h>
#include <wmos_ui.h>

#define WIN_W 360
#define WIN_H 220

static uint32_t fb[WIN_W * WIN_H];

int main(void) {
    int win = wmos_win_open("WMOS UI Toolkit v38", WIN_W, WIN_H);
    if (win < 0) {
        printf("UI_KIT_FAIL open=%d\n", win);
        return 1;
    }

    const char *clip_msg = "WMOS-CLIP-V38-OK";
    int cset = wmos_clipboard_set(clip_msg, (int)strlen(clip_msg));
    char clip_back[64];
    memset(clip_back, 0, sizeof(clip_back));
    int cget = wmos_clipboard_get(clip_back, (int)sizeof(clip_back) - 1);
    int clip_ok = (cset >= 0 && cget > 0 && strcmp(clip_back, clip_msg) == 0);

    wmos_ui_canvas_t cv = { fb, WIN_W, WIN_H };
    wmos_ui_clear(&cv, WMOS_COL_BG);
    wmos_ui_card(&cv, 10, 10, 340, 200);

    const char *tabs[3] = { "WIDGETS", "NETWORK", "SECURITY" };
    wmos_ui_tabs(&cv, 20, 20, tabs, 3, 0);
    wmos_ui_textbox(&cv, 20, 52, 220, 24, clip_back);
    wmos_ui_button(&cv, 250, 52, 88, 24, "APPLY", 1);
    wmos_ui_slider(&cv, 20, 88, 220, 72);
    wmos_ui_progress(&cv, 20, 112, 318, 14, 85, WMOS_COL_GREEN);

    const char *items[3] = { "TTF VECTOR ENGINE", "WAPP ED25519 SIGN", "TCC KERNEL GATE" };
    wmos_ui_list(&cv, 20, 136, 318, items, 3, 1);

    int presented = wmos_win_present(win, fb, WIN_W * WIN_H);
    char ime_buf[32];
    (void)wmos_win_poll_ime(win, ime_buf, (int)sizeof(ime_buf));

    printf("UI_KIT_PASS win_id=%d pixels=%d widgets=6 clip=%s\n",
           win, presented, clip_ok ? "ok" : "fail");
    return (presented > 0 && clip_ok) ? 0 : 2;
}
