/*
 * WMOS Deep-M5 SDK & Software GUI Blit/Alpha/CRC32 Stress Benchmark (sdk_gui_stress.c)
 *
 * Pure integer ISO C99 program (zero floating point) compiling cleanly with WMOS TinyCC
 * (`cc /home/wmos/Code/sdk_gui_stress.c`), static x86-64-v1 `musl-gcc`, and host GCC.
 * Exercises dynamic heap allocation (calloc/malloc/realloc/free), clipped 2D blitting,
 * Porter-Duff source-over alpha blending, fixed-point trigonometry, integer sqrt, and
 * IEEE 802.3 CRC32 verification across 16 frames of a 256x128 ARGB8888 framebuffer.
 */

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define FB_W        256
#define FB_H        128
#define FB_PIXELS   (FB_W * FB_H)
#define FRAMES      16
#define SPRITE_SIZE 64
#define CARD_W      96
#define CARD_H      48

static uint32_t g_crc32_table[256];

static void crc32_init_table(void) {
    for (uint32_t i = 0; i < 256U; i++) {
        uint32_t c = i;
        for (int b = 0; b < 8; b++) {
            if ((c & 1U) != 0U) {
                c = 0xEDB88320U ^ (c >> 1);
            } else {
                c >>= 1;
            }
        }
        g_crc32_table[i] = c;
    }
}

static uint32_t crc32_update_fb(uint32_t crc, const uint32_t *fb, size_t count) {
    uint32_t c = crc ^ 0xFFFFFFFFU;
    for (size_t i = 0; i < count; i++) {
        uint32_t px = fb[i];
        c = g_crc32_table[(c ^ (px & 0xFFU)) & 0xFFU] ^ (c >> 8);
        c = g_crc32_table[(c ^ ((px >> 8) & 0xFFU)) & 0xFFU] ^ (c >> 8);
        c = g_crc32_table[(c ^ ((px >> 16) & 0xFFU)) & 0xFFU] ^ (c >> 8);
        c = g_crc32_table[(c ^ ((px >> 24) & 0xFFU)) & 0xFFU] ^ (c >> 8);
    }
    return c ^ 0xFFFFFFFFU;
}

static uint32_t isqrt32(uint32_t n) {
    uint32_t res = 0U;
    uint32_t bit = 1U << 30;
    while (bit > n) {
        bit >>= 2;
    }
    while (bit != 0U) {
        if (n >= res + bit) {
            n -= res + bit;
            res = (res >> 1) + bit;
        } else {
            res >>= 1;
        }
        bit >>= 2;
    }
    return res;
}

/* Bhaskara-I pure-integer sine approximation in Q12 fixed-point ([-4096, +4096]) */
static int32_t isin_q12(int32_t deg) {
    int32_t a = deg % 360;
    if (a < 0) {
        a += 360;
    }
    int32_t sign = 1;
    if (a >= 180) {
        a -= 180;
        sign = -1;
    }
    int32_t p = a * (180 - a);
    int32_t num = 4096 * 4 * p;
    int32_t den = 40500 - p;
    int32_t val = (den > 0) ? (num / den) : 0;
    return sign * val;
}

static int32_t icos_q12(int32_t deg) {
    return isin_q12(deg + 90);
}

static uint32_t xorshift32(uint32_t *state) {
    uint32_t x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    return x;
}

static uint32_t make_argb(uint32_t a, uint32_t r, uint32_t g, uint32_t b) {
    return ((a & 0xFFU) << 24) | ((r & 0xFFU) << 16) | ((g & 0xFFU) << 8) | (b & 0xFFU);
}

/* Exact integer Porter-Duff source-over alpha blend into opaque ARGB8888 destination */
static uint32_t blend_pixel(uint32_t dst, uint32_t src) {
    uint32_t a = (src >> 24) & 0xFFU;
    if (a == 0U) {
        return dst;
    }
    if (a == 255U) {
        return 0xFF000000U | (src & 0x00FFFFFFU);
    }
    uint32_t inv = 255U - a;
    uint32_t sr = (src >> 16) & 0xFFU;
    uint32_t sg = (src >> 8) & 0xFFU;
    uint32_t sb = src & 0xFFU;
    uint32_t dr = (dst >> 16) & 0xFFU;
    uint32_t dg = (dst >> 8) & 0xFFU;
    uint32_t db = dst & 0xFFU;

    uint32_t or_ = (sr * a + dr * inv + 127U) / 255U;
    uint32_t og = (sg * a + dg * inv + 127U) / 255U;
    uint32_t ob = (sb * a + db * inv + 127U) / 255U;
    return 0xFF000000U | (or_ << 16) | (og << 8) | ob;
}

static void fill_rect_alpha(uint32_t *fb, int bw, int bh,
                            int x, int y, int w, int h, uint32_t argb) {
    int x0 = (x < 0) ? 0 : x;
    int y0 = (y < 0) ? 0 : y;
    int x1 = (x + w > bw) ? bw : (x + w);
    int y1 = (y + h > bh) ? bh : (y + h);
    if (x0 >= x1 || y0 >= y1) {
        return;
    }
    uint32_t a = (argb >> 24) & 0xFFU;
    if (a == 0U) {
        return;
    }
    if (a == 255U) {
        uint32_t solid = 0xFF000000U | (argb & 0x00FFFFFFU);
        for (int yy = y0; yy < y1; yy++) {
            uint32_t *row = fb + yy * bw;
            for (int xx = x0; xx < x1; xx++) {
                row[xx] = solid;
            }
        }
        return;
    }
    for (int yy = y0; yy < y1; yy++) {
        uint32_t *row = fb + yy * bw;
        for (int xx = x0; xx < x1; xx++) {
            row[xx] = blend_pixel(row[xx], argb);
        }
    }
}

static void blit_alpha(uint32_t *dst, int dw, int dh,
                       const uint32_t *src, int sw, int sh,
                       int dx, int dy) {
    int sx0 = (dx < 0) ? -dx : 0;
    int sy0 = (dy < 0) ? -dy : 0;
    int sx1 = (dx + sw > dw) ? (dw - dx) : sw;
    int sy1 = (dy + sh > dh) ? (dh - dy) : sh;
    if (sx0 >= sx1 || sy0 >= sy1) {
        return;
    }
    for (int sy = sy0; sy < sy1; sy++) {
        uint32_t *drow = dst + (dy + sy) * dw;
        const uint32_t *srow = src + sy * sw;
        for (int sx = sx0; sx < sx1; sx++) {
            drow[dx + sx] = blend_pixel(drow[dx + sx], srow[sx]);
        }
    }
}

static void blit_copy(uint32_t *dst, int dw, int dh,
                      const uint32_t *src, int sw, int sh,
                      int dx, int dy) {
    int sx0 = (dx < 0) ? -dx : 0;
    int sy0 = (dy < 0) ? -dy : 0;
    int sx1 = (dx + sw > dw) ? (dw - dx) : sw;
    int sy1 = (dy + sh > dh) ? (dh - dy) : sh;
    if (sx0 >= sx1 || sy0 >= sy1) {
        return;
    }
    size_t span_bytes = (size_t)(sx1 - sx0) * sizeof(uint32_t);
    for (int sy = sy0; sy < sy1; sy++) {
        memcpy(dst + (dy + sy) * dw + (dx + sx0),
               src + sy * sw + sx0,
               span_bytes);
    }
}

static void draw_line_alpha(uint32_t *fb, int bw, int bh,
                            int x0, int y0, int x1, int y1, uint32_t argb) {
    int dx = (x1 >= x0) ? (x1 - x0) : (x0 - x1);
    int sx = (x0 < x1) ? 1 : -1;
    int dy = (y1 >= y0) ? -(y1 - y0) : -(y0 - y1);
    int sy = (y0 < y1) ? 1 : -1;
    int err = dx + dy;

    for (;;) {
        if (x0 >= 0 && x0 < bw && y0 >= 0 && y0 < bh) {
            fb[y0 * bw + x0] = blend_pixel(fb[y0 * bw + x0], argb);
        }
        if (x0 == x1 && y0 == y1) {
            break;
        }
        int e2 = 2 * err;
        if (e2 >= dy) {
            err += dy;
            x0 += sx;
        }
        if (e2 <= dx) {
            err += dx;
            y0 += sy;
        }
    }
}

static void build_orb_sprite(uint32_t *sprite, int size) {
    int cx = size / 2;
    int cy = size / 2;
    int rad = (size / 2) - 2;
    uint32_t rad_q4 = (uint32_t)rad * 16U;

    for (int y = 0; y < size; y++) {
        for (int x = 0; x < size; x++) {
            int dx = x - cx;
            int dy = y - cy;
            uint32_t d2 = (uint32_t)(dx * dx + dy * dy);
            uint32_t dist_q4 = isqrt32(d2 * 256U);
            if (dist_q4 >= rad_q4) {
                sprite[y * size + x] = 0U;
                continue;
            }
            uint32_t edge = rad_q4 - dist_q4;
            uint32_t alpha = (edge >= 48U) ? 216U : ((edge * 216U) / 48U);
            uint32_t r = 48U + ((uint32_t)x * 160U) / (uint32_t)size;
            uint32_t g = 112U + ((uint32_t)(size - 1 - y) * 120U) / (uint32_t)size;
            uint32_t b = 220U - (dist_q4 * 80U) / rad_q4;
            sprite[y * size + x] = make_argb(alpha, r, g, b);
        }
    }
}

static void build_glass_card(uint32_t *card, int w, int h) {
    for (int y = 0; y < h; y++) {
        for (int x = 0; x < w; x++) {
            int border = (x == 0 || y == 0 || x == w - 1 || y == h - 1);
            if (border) {
                card[y * w + x] = make_argb(200U, 148U, 210U, 255U);
            } else if (y < 10) {
                card[y * w + x] = make_argb(180U, 42U, 64U, 96U);
            } else {
                uint32_t shade = 28U + ((uint32_t)y * 24U) / (uint32_t)h;
                card[y * w + x] = make_argb(156U, shade, shade + 10U, shade + 28U);
            }
        }
    }
}

int main(void) {
    crc32_init_table();

    uint32_t *fb = (uint32_t *)calloc((size_t)FB_PIXELS, sizeof(uint32_t));
    uint32_t *sprite = (uint32_t *)malloc((size_t)(SPRITE_SIZE * SPRITE_SIZE) * sizeof(uint32_t));
    uint32_t *card = (uint32_t *)malloc(1024U * sizeof(uint32_t));
    uint32_t *hud = (uint32_t *)malloc((size_t)(48 * 16) * sizeof(uint32_t));

    if (fb == NULL || sprite == NULL || card == NULL || hud == NULL) {
        free(hud);
        free(card);
        free(sprite);
        free(fb);
        printf("GUI_STRESS_FAIL alloc\n");
        return 1;
    }

    uint32_t *grown_card = (uint32_t *)realloc(card, (size_t)(CARD_W * CARD_H) * sizeof(uint32_t));
    if (grown_card == NULL) {
        free(hud);
        free(card);
        free(sprite);
        free(fb);
        printf("GUI_STRESS_FAIL realloc\n");
        return 2;
    }
    card = grown_card;

    build_orb_sprite(sprite, SPRITE_SIZE);
    build_glass_card(card, CARD_W, CARD_H);

    for (int y = 0; y < 16; y++) {
        for (int x = 0; x < 48; x++) {
            uint32_t r = 24U + (uint32_t)x * 3U;
            uint32_t g = 140U + (uint32_t)y * 6U;
            uint32_t b = 235U - (uint32_t)x * 2U;
            hud[y * 48 + x] = make_argb(255U, r, g, b);
        }
    }

    uint32_t prng = 0x574D4F53U;
    uint32_t crc = 0U;

    for (int f = 0; f < FRAMES; f++) {
        /* 1. Procedural integer aurora gradient backdrop */
        for (int y = 0; y < FB_H; y++) {
            uint32_t row_base_r = 14U + ((uint32_t)(y + f * 3) * 44U) / (uint32_t)(FB_H + FRAMES * 3);
            uint32_t row_base_g = 24U + ((uint32_t)y * 64U) / (uint32_t)FB_H;
            uint32_t *row = fb + y * FB_W;
            for (int x = 0; x < FB_W; x++) {
                uint32_t b = 52U + (((uint32_t)x + (uint32_t)(f * 7)) & 0x7FU);
                row[x] = make_argb(255U, row_base_r, row_base_g + ((uint32_t)x >> 4), b);
            }
        }

        /* 2. Solid and translucent clipped UI layers */
        fill_rect_alpha(fb, FB_W, FB_H, 8, 8, FB_W - 16, 18, make_argb(192U, 20U, 28U, 44U));
        fill_rect_alpha(fb, FB_W, FB_H, -12 + f * 6, 34, 72, 24, make_argb(144U, 56U, 189U, 248U));
        fill_rect_alpha(fb, FB_W, FB_H, FB_W - 56 + (f & 7), 86, 72, 30, make_argb(160U, 168U, 85U, 247U));

        /* 3. Blit translucent glass card and opaque HUD strip */
        int card_x = 18 + ((isin_q12(f * 22) * 28) / 4096);
        int card_y = 40 + ((icos_q12(f * 18) * 14) / 4096);
        blit_alpha(fb, FB_W, FB_H, card, CARD_W, CARD_H, card_x, card_y);
        blit_copy(fb, FB_W, FB_H, hud, 48, 16, FB_W - 58, 9);

        /* 4. Alpha-blit 4 orbiting procedural glass orbs (exercises edge clipping) */
        for (int k = 0; k < 4; k++) {
            int32_t angle = f * 23 + k * 90;
            int ox = (FB_W / 2) - (SPRITE_SIZE / 2) + ((icos_q12(angle) * 98) / 4096);
            int oy = (FB_H / 2) - (SPRITE_SIZE / 2) + ((isin_q12(angle * 2) * 44) / 4096);
            blit_alpha(fb, FB_W, FB_H, sprite, SPRITE_SIZE, SPRITE_SIZE, ox, oy);
        }

        /* 5. Anti-aliased-style translucent diagonal vectors driven by deterministic PRNG */
        for (int l = 0; l < 4; l++) {
            uint32_t rv = xorshift32(&prng);
            int lx0 = (int)(rv & 0xFFU);
            int ly0 = (int)((rv >> 8) & 0x7FU);
            int lx1 = (int)((rv >> 16) & 0xFFU);
            int ly1 = (int)((rv >> 24) & 0x7FU);
            draw_line_alpha(fb, FB_W, FB_H, lx0, ly0, lx1, ly1,
                            make_argb(128U, 240U, 196U, 64U));
        }

        /* 6. Fold frame pixels into running IEEE 802.3 CRC32 */
        crc = crc32_update_fb(crc, fb, (size_t)FB_PIXELS);
    }

    /* Sanity check non-trivial pixel variance in final frame */
    uint32_t px_or = 0U;
    uint32_t px_and = 0xFFFFFFFFU;
    for (size_t i = 0; i < (size_t)FB_PIXELS; i++) {
        px_or |= (fb[i] & 0x00FFFFFFU);
        px_and &= (fb[i] & 0x00FFFFFFU);
    }

    free(hud);
    free(card);
    free(sprite);
    free(fb);

    if (crc == 0U || px_or == px_and) {
        printf("GUI_STRESS_FAIL degenerate_fb crc32=%08x\n", (unsigned int)crc);
        return 3;
    }

    printf("GUI_STRESS_PASS frames=%d crc32=%08x\n", FRAMES, (unsigned int)crc);
    return 0;
}
