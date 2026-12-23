/*
 * WMOS Linux Chrome MicroVM Guest Daemon (wmos-chrome-guest)
 *
 * Pure ISO C99, pure integer implementation (zero floating-point types or ops).
 * Bridges an unmodified Linux Chromium / Google Chrome instance running inside
 * Xvfb inside a WMOS VT-x / AMD-V MicroVM to the WMOS host desktop Chrome window
 * via shared physical memory:
 *   - 0xE0000000 : SharedFbHeader ("WMFB", 64 bytes) + BGRA pixels (0x00RRGGBB)
 *   - 0xE1000000 : SharedInputRing ("WMIN", 64-entry SPSC ring + 256B URL mailbox)
 *
 * Build (Linux static or dynamic):
 *   gcc -std=c99 -O2 -Wall -Wextra -Werror tools/wmos_chrome_microvm_guest.c -o wmos-chrome-guest
 *
 * Self-test (Windows & Linux, zero external dependencies):
 *   gcc -std=c99 -O2 -Wall -Wextra -Werror tools/wmos_chrome_microvm_guest.c -o wmos_chrome_guest_test
 *   ./wmos_chrome_guest_test --self-test
 */

#ifndef _WIN32
#define _POSIX_C_SOURCE 200809L
#ifdef __linux__
#define _DEFAULT_SOURCE
#endif
#endif

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#ifndef _WIN32
#include <fcntl.h>
#include <signal.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#endif

#ifdef __linux__
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/mount.h>
#include <sys/reboot.h>
#include <sys/socket.h>
#include <sys/syscall.h>
#include <sys/sysmacros.h>
#include <sys/time.h>
#if !defined(SYS_finit_module) && defined(__x86_64__)
#define SYS_finit_module 313
#endif
#endif

/* -------------------------------------------------------------------------- */
/* WMOS MicroVM Shared-Memory Protocol Constants                              */
/* -------------------------------------------------------------------------- */

#define WMOS_FB_PHYS_DEFAULT   0xE0000000UL
#define WMOS_IN_PHYS_DEFAULT   0xE1000000UL

#define WMOS_FB_MAGIC          0x574D4642U /* "WMFB" */
#define WMOS_IN_MAGIC          0x574D494EU /* "WMIN" */
#define WMOS_PROTO_VERSION     1U
#define WMOS_IN_VERSION        2U

#define WMOS_INPUT_RING_CAP    64U
#define WMOS_URL_MAILBOX_CAP   256U
#define WMOS_URL_SLOTS         4U
#define WMOS_MAILBOX_CAP       256U
#define WMOS_PAGE_SIZE         4096U

#define WMOS_CHROME_BOOTING    0U
#define WMOS_CHROME_READY      1U
#define WMOS_CHROME_NAVIGATING 2U
#define WMOS_CHROME_CRASHED    3U

#define WMOS_EVT_MOUSE_MOVE      1U
#define WMOS_EVT_MOUSE_DOWN      2U
#define WMOS_EVT_MOUSE_UP        3U
#define WMOS_EVT_MOUSE_WHEEL     4U
#define WMOS_EVT_KEY_CHAR        5U
#define WMOS_EVT_KEY_SPECIAL     6U
#define WMOS_EVT_NAVIGATE_URL    7U
#define WMOS_EVT_IME_UTF8        8U
#define WMOS_EVT_CLIPBOARD_SYNC  9U
#define WMOS_EVT_MOUSE_RIGHT     10U
#define WMOS_EVT_AUDIO_CTL       11U

#define WMOS_CLIP_HOST_TO_GUEST  0U
#define WMOS_CLIP_GUEST_TO_HOST  1U
#define WMOS_MOUSE_RIGHT_CLICK   0U
#define WMOS_MOUSE_RIGHT_DOWN    1U
#define WMOS_MOUSE_RIGHT_UP      2U
#define WMOS_AUDIO_MUTE          0U
#define WMOS_AUDIO_UNMUTE        1U
#define WMOS_AUDIO_SET_VOLUME    2U

/* WMOS KeySpecial codes aligned with kernel/src/drivers/keyboard.rs */
#define WMOS_KEY_BACKSPACE     1U
#define WMOS_KEY_DELETE        2U
#define WMOS_KEY_ENTER         3U
#define WMOS_KEY_TAB           4U
#define WMOS_KEY_ESCAPE        5U
#define WMOS_KEY_HOME          6U
#define WMOS_KEY_END           7U
#define WMOS_KEY_UP            8U
#define WMOS_KEY_DOWN          9U
#define WMOS_KEY_LEFT          10U
#define WMOS_KEY_RIGHT         11U
#define WMOS_KEY_F1            12U
#define WMOS_KEY_F2            13U
#define WMOS_KEY_F3            14U
#define WMOS_KEY_F4            15U
#define WMOS_KEY_F5            16U
#define WMOS_KEY_F6            17U
#define WMOS_KEY_PAGE_UP       18U
#define WMOS_KEY_PAGE_DOWN     19U
#define WMOS_KEY_CTRL_BASE     0x100U

#define WMOS_DEFAULT_WIDTH     1024U
#define WMOS_DEFAULT_HEIGHT    768U
#define WMOS_MAX_WIDTH         4096U
#define WMOS_MAX_HEIGHT        2160U

/* -------------------------------------------------------------------------- */
/* Shared Memory Wire Structures (matching kernel/src/arch/microvm_dev.rs)    */
/* -------------------------------------------------------------------------- */

typedef struct {
    uint32_t magic;
    uint32_t version;
    uint32_t width;
    uint32_t height;
    uint32_t stride;
    uint32_t frame_seq;
    uint32_t dirty_x;
    uint32_t dirty_y;
    uint32_t dirty_w;
    uint32_t dirty_h;
    uint32_t chrome_state;
    uint32_t reserved[5];
} SharedFbHeader;

typedef struct {
    uint32_t type;
    uint32_t a;
    uint32_t b;
    uint32_t c;
} SharedInputEvent;

typedef struct {
    uint32_t magic;
    uint32_t version;
    uint32_t head;
    uint32_t tail;
    uint32_t cap;
    uint32_t dropped;
    uint32_t url_lens[WMOS_URL_SLOTS];
    uint32_t reserved[6]; /* [0]=clip_host_len, [1]=clip_guest_len, [2]=ime_len */
    SharedInputEvent events[WMOS_INPUT_RING_CAP];
    char url_mailbox[WMOS_URL_SLOTS][WMOS_URL_MAILBOX_CAP];
    char clipboard_host[WMOS_MAILBOX_CAP];
    char clipboard_guest[WMOS_MAILBOX_CAP];
    char ime_mailbox[WMOS_MAILBOX_CAP];
    uint8_t pad[1216];
} SharedInputRing;

/* Compile-time ISO C99 wire-layout assertions (byte-for-byte with microvm_dev.rs) */
typedef char wmos_assert_fb_hdr_64[sizeof(SharedFbHeader) == 64U ? 1 : -1];
typedef char wmos_assert_in_evt_16[sizeof(SharedInputEvent) == 16U ? 1 : -1];
typedef char wmos_assert_in_ring_4096[sizeof(SharedInputRing) == 4096U ? 1 : -1];
typedef char wmos_assert_off_events[offsetof(SharedInputRing, events) == 64U ? 1 : -1];
typedef char wmos_assert_off_url[offsetof(SharedInputRing, url_mailbox) == 1088U ? 1 : -1];
typedef char wmos_assert_off_clip_h[offsetof(SharedInputRing, clipboard_host) == 2112U ? 1 : -1];
typedef char wmos_assert_off_clip_g[offsetof(SharedInputRing, clipboard_guest) == 2368U ? 1 : -1];
typedef char wmos_assert_off_ime[offsetof(SharedInputRing, ime_mailbox) == 2624U ? 1 : -1];

/* -------------------------------------------------------------------------- */
/* Memory Barrier & String / Integer Helpers                                  */
/* -------------------------------------------------------------------------- */

static void wmos_memory_barrier(void) {
#if defined(__GNUC__) || defined(__clang__)
    __asm__ __volatile__("" ::: "memory");
#endif
}

static void magic_to_str(uint32_t magic, char out[5]) {
    out[0] = (char)((magic >> 24) & 0xFFU);
    out[1] = (char)((magic >> 16) & 0xFFU);
    out[2] = (char)((magic >> 8) & 0xFFU);
    out[3] = (char)(magic & 0xFFU);
    out[4] = '\0';
}

static uint32_t g_crc32_table[256];
static int g_crc32_table_ready = 0;

static void crc32_init_table(void) {
    uint32_t i;
    uint32_t b;
    for (i = 0U; i < 256U; i++) {
        uint32_t c = i;
        for (b = 0U; b < 8U; b++) {
            uint32_t poly = (c & 1U) ? 0xEDB88320U : 0U;
            c = (c >> 1) ^ poly;
        }
        g_crc32_table[i] = c;
    }
    g_crc32_table_ready = 1;
}

static uint32_t crc32_ieee(const uint8_t *data, size_t len) {
    uint32_t crc = 0xFFFFFFFFU;
    size_t i;
    if (!g_crc32_table_ready) {
        crc32_init_table();
    }
    for (i = 0U; i < len; i++) {
        crc = (crc >> 8) ^ g_crc32_table[(crc ^ (uint32_t)data[i]) & 0xFFU];
    }
    return ~crc;
}

static uint32_t fnv1a_pixels(const uint32_t *pixels, uint32_t count) {
    uint32_t hash = 2166136261U;
    uint32_t i;
    for (i = 0U; i < count; i++) {
        uint32_t p = pixels[i];
        hash ^= (p & 0xFFU);
        hash *= 16777619U;
        hash ^= ((p >> 8) & 0xFFU);
        hash *= 16777619U;
        hash ^= ((p >> 16) & 0xFFU);
        hash *= 16777619U;
        hash ^= ((p >> 24) & 0xFFU);
        hash *= 16777619U;
    }
    return hash;
}

static int parse_u32_arg(const char *s, uint32_t *out) {
    char *end = NULL;
    unsigned long v;
    if (s == NULL || s[0] == '\0' || s[0] == '-') {
        return -1;
    }
    errno = 0;
    v = strtoul(s, &end, 0);
    if (errno != 0 || end == s || *end != '\0' || v > 0xFFFFFFFFUL) {
        return -1;
    }
    *out = (uint32_t)v;
    return 0;
}

static int parse_u64_arg(const char *s, uint64_t *out) {
    char *end = NULL;
    unsigned long long v;
    if (s == NULL || s[0] == '\0' || s[0] == '-') {
        return -1;
    }
    errno = 0;
    v = strtoull(s, &end, 0);
    if (errno != 0 || end == s || *end != '\0') {
        return -1;
    }
    *out = (uint64_t)v;
    return 0;
}

/* -------------------------------------------------------------------------- */
/* SPSC Ring & Framebuffer Protocol Operations                                */
/* -------------------------------------------------------------------------- */

static void fb_header_init(SharedFbHeader *hdr, uint32_t width, uint32_t height) {
    uint32_t i;
    hdr->magic = WMOS_FB_MAGIC;
    hdr->version = WMOS_PROTO_VERSION;
    hdr->width = width;
    hdr->height = height;
    hdr->stride = width; /* stride in pixels, matching microvm_dev.rs */
    hdr->frame_seq = 0U;
    hdr->dirty_x = 0U;
    hdr->dirty_y = 0U;
    hdr->dirty_w = 0U;
    hdr->dirty_h = 0U;
    hdr->chrome_state = WMOS_CHROME_BOOTING;
    for (i = 0U; i < 5U; i++) {
        hdr->reserved[i] = 0U;
    }
    wmos_memory_barrier();
}

static void fb_commit_dirty(SharedFbHeader *hdr, uint32_t dx, uint32_t dy, uint32_t dw, uint32_t dh) {
    hdr->dirty_x = dx;
    hdr->dirty_y = dy;
    hdr->dirty_w = dw;
    hdr->dirty_h = dh;
    wmos_memory_barrier();
    hdr->frame_seq = hdr->frame_seq + 1U;
    wmos_memory_barrier();
}

static int input_ring_is_valid(const SharedInputRing *ring) {
    return (ring->magic == WMOS_IN_MAGIC &&
            (ring->version == 1U || ring->version == WMOS_IN_VERSION) &&
            ring->cap == WMOS_INPUT_RING_CAP);
}

static void input_ring_init(SharedInputRing *ring) {
    uint32_t i;
    ring->magic = WMOS_IN_MAGIC;
    ring->version = WMOS_IN_VERSION;
    ring->head = 0U;
    ring->tail = 0U;
    ring->cap = WMOS_INPUT_RING_CAP;
    ring->dropped = 0U;
    for (i = 0U; i < WMOS_URL_SLOTS; i++) {
        ring->url_lens[i] = 0U;
    }
    for (i = 0U; i < 6U; i++) {
        ring->reserved[i] = 0U;
    }
    for (i = 0U; i < WMOS_INPUT_RING_CAP; i++) {
        ring->events[i].type = 0U;
        ring->events[i].a = 0U;
        ring->events[i].b = 0U;
        ring->events[i].c = 0U;
    }
    memset(ring->url_mailbox, 0, sizeof(ring->url_mailbox));
    memset(ring->clipboard_host, 0, sizeof(ring->clipboard_host));
    memset(ring->clipboard_guest, 0, sizeof(ring->clipboard_guest));
    memset(ring->ime_mailbox, 0, sizeof(ring->ime_mailbox));
    memset(ring->pad, 0, sizeof(ring->pad));
    wmos_memory_barrier();
}

static int input_ring_push(SharedInputRing *ring, const SharedInputEvent *ev) {
    uint32_t head;
    uint32_t tail;
    uint32_t slot;
    if (!input_ring_is_valid(ring)) {
        return -1;
    }
    head = ring->head;
    wmos_memory_barrier();
    tail = ring->tail;
    if ((head - tail) >= WMOS_INPUT_RING_CAP) {
        ring->dropped = ring->dropped + 1U;
        return -1;
    }
    slot = head & (WMOS_INPUT_RING_CAP - 1U);
    ring->events[slot].type = ev->type;
    ring->events[slot].a = ev->a;
    ring->events[slot].b = ev->b;
    ring->events[slot].c = ev->c;
    wmos_memory_barrier();
    ring->head = head + 1U;
    return 0;
}

static int input_ring_pop(SharedInputRing *ring, SharedInputEvent *out) {
    uint32_t head;
    uint32_t tail;
    uint32_t slot;
    if (!input_ring_is_valid(ring)) {
        return -1;
    }
    tail = ring->tail;
    wmos_memory_barrier();
    head = ring->head;
    if (tail == head) {
        return 1; /* empty */
    }
    slot = tail & (WMOS_INPUT_RING_CAP - 1U);
    out->type = ring->events[slot].type;
    out->a = ring->events[slot].a;
    out->b = ring->events[slot].b;
    out->c = ring->events[slot].c;
    wmos_memory_barrier();
    ring->tail = tail + 1U;
    return 0;
}

static uint32_t copy_cstr_buf(char *dst, size_t dst_cap, const char *src) {
    size_t len = 0U;
    size_t max_len;
    if (dst_cap == 0U) {
        return 0U;
    }
    max_len = dst_cap - 1U;
    memset(dst, 0, dst_cap);
    if (src != NULL) {
        len = strlen(src);
        if (len > max_len) {
            len = max_len;
            while (len > 0U && (((unsigned char)src[len]) & 0xC0U) == 0x80U) {
                len--;
            }
        }
        if (len > 0U) {
            memcpy(dst, src, len);
        }
    }
    dst[len] = '\0';
    return (uint32_t)len;
}

static size_t read_cstr_buf(const char *src, size_t src_cap, uint32_t len_hint, char *out, size_t out_cap) {
    size_t limit = src_cap;
    size_t len = 0U;
    if (out_cap == 0U) {
        return 0U;
    }
    if (len_hint > 0U && (size_t)len_hint < limit) {
        limit = (size_t)len_hint;
    }
    while (len < limit && src[len] != '\0') {
        len++;
    }
    if (len >= out_cap) {
        len = out_cap - 1U;
    }
    if (len > 0U) {
        memcpy(out, src, len);
    }
    out[len] = '\0';
    return len;
}

static int input_ring_write_url(SharedInputRing *ring, uint32_t slot_idx, const char *url) {
    size_t len;
    if (slot_idx >= WMOS_URL_SLOTS || url == NULL) {
        return -1;
    }
    len = strlen(url);
    if (len == 0U || len >= WMOS_URL_MAILBOX_CAP) {
        return -1;
    }
    memset(ring->url_mailbox[slot_idx], 0, WMOS_URL_MAILBOX_CAP);
    memcpy(ring->url_mailbox[slot_idx], url, len);
    ring->url_mailbox[slot_idx][len] = '\0';
    wmos_memory_barrier();
    ring->url_lens[slot_idx] = (uint32_t)len;
    return 0;
}

static int input_ring_read_url(const SharedInputRing *ring, uint32_t slot_idx, char *out, size_t out_cap) {
    uint32_t len;
    uint32_t i;
    if (slot_idx >= WMOS_URL_SLOTS || out_cap < 2U) {
        return -1;
    }
    wmos_memory_barrier();
    len = ring->url_lens[slot_idx];
    if (len == 0U) {
        size_t n = 0U;
        while (n < WMOS_URL_MAILBOX_CAP && ring->url_mailbox[slot_idx][n] != '\0') {
            n++;
        }
        len = (uint32_t)n;
    }
    if (len == 0U || len > WMOS_URL_MAILBOX_CAP || (size_t)len >= out_cap) {
        return -1;
    }
    for (i = 0U; i < len; i++) {
        unsigned char ch = (unsigned char)ring->url_mailbox[slot_idx][i];
        if (ch < 0x20U || ch == 0x7FU) {
            return -1;
        }
        out[i] = (char)ch;
    }
    out[len] = '\0';
    return 0;
}

static uint32_t input_ring_write_host_clipboard(SharedInputRing *ring, const char *text) {
    uint32_t len = copy_cstr_buf(ring->clipboard_host, WMOS_MAILBOX_CAP, text);
    wmos_memory_barrier();
    ring->reserved[0] = len;
    return len;
}

static uint32_t input_ring_write_guest_clipboard(SharedInputRing *ring, const char *text) {
    uint32_t len = copy_cstr_buf(ring->clipboard_guest, WMOS_MAILBOX_CAP, text);
    wmos_memory_barrier();
    ring->reserved[1] = len;
    return len;
}

static uint32_t input_ring_write_ime(SharedInputRing *ring, const char *text) {
    uint32_t len = copy_cstr_buf(ring->ime_mailbox, WMOS_MAILBOX_CAP, text);
    wmos_memory_barrier();
    ring->reserved[2] = len;
    return len;
}

/* -------------------------------------------------------------------------- */
/* Pure-Integer Dirty-Rect Sync & Chrome Test Frame Renderer                  */
/* -------------------------------------------------------------------------- */

static int compute_and_copy_dirty(
    const uint32_t *src,
    uint32_t *dst,
    uint32_t *shadow,
    uint32_t width,
    uint32_t height,
    uint32_t *out_dx,
    uint32_t *out_dy,
    uint32_t *out_dw,
    uint32_t *out_dh
) {
    uint32_t min_x = width;
    uint32_t min_y = height;
    uint32_t max_x = 0U;
    uint32_t max_y = 0U;
    int any_dirty = 0;
    uint32_t y;
    uint32_t x;

    for (y = 0U; y < height; y++) {
        const uint32_t *srow = src + (size_t)y * width;
        uint32_t *shrow = shadow + (size_t)y * width;
        uint32_t *drow = dst + (size_t)y * width;
        for (x = 0U; x < width; x++) {
            uint32_t px = srow[x];
            if (px != shrow[x]) {
                shrow[x] = px;
                drow[x] = px;
                if (!any_dirty) {
                    any_dirty = 1;
                    min_x = x;
                    max_x = x;
                    min_y = y;
                    max_y = y;
                } else {
                    if (x < min_x) min_x = x;
                    if (x > max_x) max_x = x;
                    if (y < min_y) min_y = y;
                    if (y > max_y) max_y = y;
                }
            }
        }
    }

    if (!any_dirty) {
        *out_dx = 0U;
        *out_dy = 0U;
        *out_dw = 0U;
        *out_dh = 0U;
        return 0;
    }

    *out_dx = min_x;
    *out_dy = min_y;
    *out_dw = (max_x - min_x) + 1U;
    *out_dh = (max_y - min_y) + 1U;
    return 1;
}

static void fill_rect(
    uint32_t *buf,
    uint32_t stride_px,
    uint32_t fb_w,
    uint32_t fb_h,
    uint32_t rx,
    uint32_t ry,
    uint32_t rw,
    uint32_t rh,
    uint32_t argb
) {
    uint32_t y;
    uint32_t x;
    uint32_t y_end = ry + rh;
    uint32_t x_end = rx + rw;
    if (rx >= fb_w || ry >= fb_h) {
        return;
    }
    if (x_end > fb_w) x_end = fb_w;
    if (y_end > fb_h) y_end = fb_h;
    for (y = ry; y < y_end; y++) {
        uint32_t *row = buf + (size_t)y * stride_px;
        for (x = rx; x < x_end; x++) {
            row[x] = argb;
        }
    }
}

static void render_test_chrome_frame(uint32_t *buf, uint32_t w, uint32_t h, int phase) {
    uint32_t y;
    uint32_t x;

    /* Page canvas background (light slate) */
    fill_rect(buf, w, w, h, 0U, 0U, w, h, 0x00F5F7FAU);
    /* Chrome tab strip */
    fill_rect(buf, w, w, h, 0U, 0U, w, 28U, 0x00DEE1E6U);
    /* Active tab pill */
    fill_rect(buf, w, w, h, 10U, 4U, 132U, 24U, 0x00FFFFFFU);
    /* Toolbar + Omnibox bar */
    fill_rect(buf, w, w, h, 0U, 28U, w, 34U, 0x00FFFFFFU);
    fill_rect(buf, w, w, h, 12U, 34U, w - 24U, 22U, 0x00F1F3F4U);
    /* Separator */
    fill_rect(buf, w, w, h, 0U, 62U, w, 1U, 0x00DADCE0U);

    /* Subtle integer gradient header card */
    for (y = 78U; y < 148U && y < h; y++) {
        uint32_t dy = y - 78U;
        uint32_t r = 26U + (dy / 2U);
        uint32_t g = 115U + (dy / 3U);
        uint32_t b = 232U - (dy / 4U);
        uint32_t color = (r << 16) | (g << 8) | b;
        uint32_t *row = buf + (size_t)y * w;
        for (x = 24U; x + 24U < w; x++) {
            row[x] = color;
        }
    }
    /* Crisp content skeleton accents inside hero card */
    fill_rect(buf, w, w, h, 38U, 96U, 128U, 8U, 0x00FFFFFFU);
    fill_rect(buf, w, w, h, 38U, 112U, 196U, 5U, 0x00DBEAFEU);
    fill_rect(buf, w, w, h, 38U, 124U, 160U, 5U, 0x00BFDBFEU);

    if (phase >= 2) {
        /* Phase 2: partial update (status badge + cursor highlight) for dirty-rect check */
        fill_rect(buf, w, w, h, 36U, 160U, 140U, 24U, 0x00188038U);
        fill_rect(buf, w, w, h, 184U, 160U, 48U, 24U, 0x00F9AB00U);
    }
}

/* -------------------------------------------------------------------------- */
/* Self-Test Mode (Windows & Linux, zero external dependencies)               */
/* -------------------------------------------------------------------------- */

static int run_self_test(void) {
    const uint32_t w = 320U;
    const uint32_t h = 200U;
    const uint32_t pixel_count = w * h;
    const size_t fb_bytes = sizeof(SharedFbHeader) + (size_t)pixel_count * sizeof(uint32_t);
    const char *test_url = "https://qq.com/";
    const char *test_ime = "\xE4\xB8\xAD\xE6\x96\x87"; /* UTF-8 "中文" */
    const char *test_host_clip = "WMOS_HOST_CLIP_V62";
    const char *test_guest_clip = "WMOS_GUEST_CLIP_ACK:https://qq.com/";
    const uint8_t crc_vec_in[] = "123456789";

    uint8_t *fb_region = NULL;
    uint32_t *scratch_frame = NULL;
    uint32_t *shadow_frame = NULL;
    SharedFbHeader *hdr = NULL;
    uint32_t *shm_pixels = NULL;
    SharedInputRing *ring = NULL;

    uint32_t dx = 0U, dy = 0U, dw = 0U, dh = 0U;
    uint32_t checksum1 = 0U;
    uint32_t checksum2 = 0U;
    uint32_t crc2 = 0U;
    uint32_t ime_len = 0U;
    uint32_t clip_len = 0U;
    SharedInputEvent sent[11];
    SharedInputEvent popped;
    char popped_url[WMOS_URL_MAILBOX_CAP];
    char popped_ime[WMOS_MAILBOX_CAP];
    char popped_clip[WMOS_MAILBOX_CAP];
    char fb_magic_str[5];
    char in_magic_str[5];
    uint32_t i;
    int rc = 1;

    if (crc32_ieee(crc_vec_in, 9U) != 0xCBF43926U) {
        fprintf(stderr, "self-test: CRC32 IEEE vector mismatch\n");
        return 1;
    }

    fb_region = (uint8_t *)calloc(1U, fb_bytes);
    scratch_frame = (uint32_t *)calloc(pixel_count, sizeof(uint32_t));
    shadow_frame = (uint32_t *)calloc(pixel_count, sizeof(uint32_t));
    ring = (SharedInputRing *)calloc(1U, sizeof(SharedInputRing));

    if (fb_region == NULL || scratch_frame == NULL || shadow_frame == NULL || ring == NULL) {
        fprintf(stderr, "self-test: allocation failure\n");
        goto cleanup;
    }

    hdr = (SharedFbHeader *)fb_region;
    shm_pixels = (uint32_t *)(fb_region + sizeof(SharedFbHeader));

    fb_header_init(hdr, w, h);
    input_ring_init(ring);

    magic_to_str(hdr->magic, fb_magic_str);
    magic_to_str(ring->magic, in_magic_str);
    if (strcmp(fb_magic_str, "WMFB") != 0 || strcmp(in_magic_str, "WMIN") != 0 ||
        ring->version != WMOS_IN_VERSION || hdr->stride != w) {
        fprintf(stderr, "self-test: header mismatch (%s / %s ver=%u stride=%u)\n",
                fb_magic_str, in_magic_str, ring->version, hdr->stride);
        goto cleanup;
    }

    /* Frame 1: full Chrome boot frame */
    hdr->chrome_state = WMOS_CHROME_READY;
    render_test_chrome_frame(scratch_frame, w, h, 1);
    if (!compute_and_copy_dirty(scratch_frame, shm_pixels, shadow_frame, w, h, &dx, &dy, &dw, &dh)) {
        fprintf(stderr, "self-test: frame 1 produced no dirty pixels\n");
        goto cleanup;
    }
    fb_commit_dirty(hdr, dx, dy, dw, dh);
    checksum1 = fnv1a_pixels(shm_pixels, pixel_count);
    if (hdr->frame_seq != 1U || checksum1 == 0U || dw != w || dh != h) {
        fprintf(stderr, "self-test: frame 1 check failed (seq=%u dw=%u dh=%u)\n",
                hdr->frame_seq, dw, dh);
        goto cleanup;
    }

    /* Frame 2: localized dirty-rect update + IEEE 802.3 CRC32 */
    render_test_chrome_frame(scratch_frame, w, h, 2);
    if (!compute_and_copy_dirty(scratch_frame, shm_pixels, shadow_frame, w, h, &dx, &dy, &dw, &dh)) {
        fprintf(stderr, "self-test: frame 2 produced no dirty pixels\n");
        goto cleanup;
    }
    crc2 = crc32_ieee((const uint8_t *)shm_pixels, (size_t)pixel_count * 4U);
    hdr->reserved[0] = crc2;
    fb_commit_dirty(hdr, dx, dy, dw, dh);
    checksum2 = fnv1a_pixels(shm_pixels, pixel_count);
    if (hdr->frame_seq != 2U || checksum2 == 0U || checksum2 == checksum1 || crc2 == 0U) {
        fprintf(stderr, "self-test: frame 2 check failed (seq=%u crc=0x%08x)\n", hdr->frame_seq, crc2);
        goto cleanup;
    }
    if (dx != 36U || dy != 160U || dw != 196U || dh != 24U) {
        fprintf(stderr, "self-test: unexpected dirty rect (%u,%u %ux%u)\n", dx, dy, dw, dh);
        goto cleanup;
    }

    /* Populate WMIN v2 mailboxes + push all 11 event kinds */
    if (input_ring_write_url(ring, 0U, test_url) != 0) {
        fprintf(stderr, "self-test: failed to write URL mailbox\n");
        goto cleanup;
    }
    ime_len = input_ring_write_ime(ring, test_ime);
    clip_len = input_ring_write_host_clipboard(ring, test_host_clip);
    (void)input_ring_write_guest_clipboard(ring, test_guest_clip);

    sent[0].type  = WMOS_EVT_MOUSE_MOVE;     sent[0].a  = 120U; sent[0].b  = 45U;  sent[0].c  = 0U;
    sent[1].type  = WMOS_EVT_MOUSE_DOWN;     sent[1].a  = 120U; sent[1].b  = 45U;  sent[1].c  = 1U;
    sent[2].type  = WMOS_EVT_MOUSE_UP;       sent[2].a  = 120U; sent[2].b  = 45U;  sent[2].c  = 1U;
    sent[3].type  = WMOS_EVT_MOUSE_WHEEL;    sent[3].a  = 160U; sent[3].b  = 100U; sent[3].c  = (uint32_t)(int32_t)(-3);
    sent[4].type  = WMOS_EVT_KEY_CHAR;       sent[4].a  = (uint32_t)'q'; sent[4].b = 0U; sent[4].c = 0U;
    sent[5].type  = WMOS_EVT_KEY_SPECIAL;    sent[5].a  = WMOS_KEY_ENTER; sent[5].b = 0U; sent[5].c = 0U;
    sent[6].type  = WMOS_EVT_NAVIGATE_URL;   sent[6].a  = 0U; sent[6].b = 0U; sent[6].c = 0U;
    sent[7].type  = WMOS_EVT_IME_UTF8;       sent[7].a  = ime_len; sent[7].b = 0U; sent[7].c = 0U;
    sent[8].type  = WMOS_EVT_CLIPBOARD_SYNC; sent[8].a  = clip_len; sent[8].b = WMOS_CLIP_HOST_TO_GUEST; sent[8].c = 0U;
    sent[9].type  = WMOS_EVT_MOUSE_RIGHT;    sent[9].a  = 64U; sent[9].b = 48U; sent[9].c = WMOS_MOUSE_RIGHT_CLICK;
    sent[10].type = WMOS_EVT_AUDIO_CTL;      sent[10].a = WMOS_AUDIO_SET_VOLUME; sent[10].b = 75U; sent[10].c = 0U;

    for (i = 0U; i < 11U; i++) {
        if (input_ring_push(ring, &sent[i]) != 0) {
            fprintf(stderr, "self-test: ring push failed at %u\n", i);
            goto cleanup;
        }
    }

    /* Pop and verify every event and mailbox byte-for-byte */
    memset(popped_url, 0, sizeof(popped_url));
    memset(popped_ime, 0, sizeof(popped_ime));
    memset(popped_clip, 0, sizeof(popped_clip));
    for (i = 0U; i < 11U; i++) {
        if (input_ring_pop(ring, &popped) != 0) {
            fprintf(stderr, "self-test: ring pop failed at %u\n", i);
            goto cleanup;
        }
        if (popped.type != sent[i].type || popped.a != sent[i].a ||
            popped.b != sent[i].b || popped.c != sent[i].c) {
            fprintf(stderr, "self-test: event mismatch at %u\n", i);
            goto cleanup;
        }
        if (popped.type == WMOS_EVT_NAVIGATE_URL) {
            if (input_ring_read_url(ring, popped.a, popped_url, sizeof(popped_url)) != 0 ||
                strcmp(popped_url, test_url) != 0) {
                fprintf(stderr, "self-test: URL mismatch (%s != %s)\n", popped_url, test_url);
                goto cleanup;
            }
        } else if (popped.type == WMOS_EVT_IME_UTF8) {
            (void)read_cstr_buf(ring->ime_mailbox, WMOS_MAILBOX_CAP, popped.a,
                                popped_ime, sizeof(popped_ime));
            if (strcmp(popped_ime, test_ime) != 0) {
                fprintf(stderr, "self-test: IME UTF-8 mismatch\n");
                goto cleanup;
            }
        } else if (popped.type == WMOS_EVT_CLIPBOARD_SYNC) {
            (void)read_cstr_buf(ring->clipboard_host, WMOS_MAILBOX_CAP, popped.a,
                                popped_clip, sizeof(popped_clip));
            if (strcmp(popped_clip, test_host_clip) != 0) {
                fprintf(stderr, "self-test: host clipboard mismatch\n");
                goto cleanup;
            }
        }
    }

    (void)read_cstr_buf(ring->clipboard_guest, WMOS_MAILBOX_CAP, ring->reserved[1],
                        popped_clip, sizeof(popped_clip));
    if (strcmp(popped_clip, test_guest_clip) != 0 || ring->tail != 11U) {
        fprintf(stderr, "self-test: guest clipboard or tail mismatch\n");
        goto cleanup;
    }

    /* Verify ring is now empty */
    if (input_ring_pop(ring, &popped) != 1) {
        fprintf(stderr, "self-test: ring not empty after draining\n");
        goto cleanup;
    }

    printf("WMOS_CHROME_MICROVM_GUEST_PASS fb_magic=%s in_ver=%u seq=%u crc32=0x%08x events=11 url=%s\n",
           fb_magic_str, ring->version, hdr->frame_seq, crc2, popped_url);
    rc = 0;

cleanup:
    free(fb_region);
    free(scratch_frame);
    free(shadow_frame);
    free(ring);
    return rc;
}

/* -------------------------------------------------------------------------- */
/* Linux Real MicroVM Guest Runtime (Xvfb + Chromium + xdotool + /dev/mem)    */
/* -------------------------------------------------------------------------- */

typedef struct {
    const char *fb_dev;
    const char *shm_file;
    const char *chrome_bin;
    const char *xvfb_display;
    const char *fbdir;
    const char *initial_url;
    uint64_t fb_phys;
    uint64_t in_phys;
    uint32_t width;
    uint32_t height;
    uint32_t max_frames;
    int self_test;
    int rootfs_probe;
} GuestConfig;

#ifndef _WIN32

static volatile sig_atomic_t g_stop_requested = 0;

static void handle_stop_signal(int sig) {
    (void)sig;
    g_stop_requested = 1;
}

static void sleep_ms(uint32_t ms) {
    struct timespec req;
    req.tv_sec = (time_t)(ms / 1000U);
    req.tv_nsec = (long)((ms % 1000U) * 1000000UL);
    while (nanosleep(&req, &req) == -1 && errno == EINTR) {
        if (g_stop_requested) {
            break;
        }
    }
}

static int path_join(char *dst, size_t dst_cap, const char *dir, const char *name) {
    size_t dlen = strlen(dir);
    size_t nlen = strlen(name);
    int need_slash = (dlen > 0U && dir[dlen - 1U] != '/') ? 1 : 0;
    size_t total = dlen + (size_t)need_slash + nlen;
    if (total >= dst_cap) {
        return -1;
    }
    memcpy(dst, dir, dlen);
    if (need_slash) {
        dst[dlen] = '/';
    }
    memcpy(dst + dlen + (size_t)need_slash, name, nlen);
    dst[total] = '\0';
    return 0;
}

static uint32_t read_be32(const uint8_t *p) {
    return ((uint32_t)p[0] << 24) |
           ((uint32_t)p[1] << 16) |
           ((uint32_t)p[2] << 8) |
           (uint32_t)p[3];
}

static int spawn_and_wait_cmd(const char *display, char *const argv[]) {
    pid_t pid = fork();
    int status = 0;
    if (pid < 0) {
        return -1;
    }
    if (pid == 0) {
        int devnull = open("/dev/null", O_RDWR);
        if (devnull >= 0) {
            dup2(devnull, STDIN_FILENO);
            dup2(devnull, STDOUT_FILENO);
            dup2(devnull, STDERR_FILENO);
            if (devnull > STDERR_FILENO) {
                close(devnull);
            }
        }
        if (display != NULL) {
            setenv("DISPLAY", display, 1);
        }
        execvp(argv[0], argv);
        _exit(127);
    }
    if (waitpid(pid, &status, 0) < 0) {
        return -1;
    }
    if (WIFEXITED(status) && WEXITSTATUS(status) == 0) {
        return 0;
    }
    return -1;
}

static pid_t spawn_xvfb(const GuestConfig *cfg) {
    char screen_spec[64];
    pid_t pid;
    mkdir(cfg->fbdir, 0755);
    snprintf(screen_spec, sizeof(screen_spec), "%ux%ux24", cfg->width, cfg->height);

    pid = fork();
    if (pid < 0) {
        return -1;
    }
    if (pid == 0) {
        char *argv_xvfb[] = {
            "Xvfb",
            (char *)cfg->xvfb_display,
            "-screen",
            "0",
            screen_spec,
            "-fbdir",
            (char *)cfg->fbdir,
            "-nolisten",
            "tcp",
            NULL
        };
        execvp("Xvfb", argv_xvfb);
        _exit(127);
    }
    return pid;
}

static pid_t spawn_chrome(const GuestConfig *cfg) {
    char win_size[64];
    pid_t pid;
    snprintf(win_size, sizeof(win_size), "--window-size=%u,%u", cfg->width, cfg->height);

    pid = fork();
    if (pid < 0) {
        return -1;
    }
    if (pid == 0) {
        char *argv_chrome[] = {
            (char *)cfg->chrome_bin,
            "--no-sandbox",
            "--disable-gpu",
            "--kiosk",
            "--disable-dev-shm-usage",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-networking",
            "--disable-sync",
            "--start-maximized",
            "--window-position=0,0",
            win_size,
            "--user-data-dir=/tmp/wmos-chrome-profile",
            (char *)cfg->initial_url,
            NULL
        };
        setenv("DISPLAY", cfg->xvfb_display, 1);
        execvp(cfg->chrome_bin, argv_chrome);
        _exit(127);
    }
    return pid;
}

static void xdotool_mouse_move(const char *display, uint32_t x, uint32_t y) {
    char sx[16];
    char sy[16];
    char *argv[] = { "xdotool", "mousemove", "--sync", sx, sy, NULL };
    snprintf(sx, sizeof(sx), "%u", x);
    snprintf(sy, sizeof(sy), "%u", y);
    (void)spawn_and_wait_cmd(display, argv);
}

static void xdotool_mouse_btn(const char *display, const char *action, uint32_t btn, uint32_t x, uint32_t y) {
    char sx[16];
    char sy[16];
    char sbtn[16];
    char *argv[] = { "xdotool", "mousemove", "--sync", sx, sy, (char *)action, sbtn, NULL };
    uint32_t xbtn = (btn >= 1U && btn <= 5U) ? btn : 1U;
    snprintf(sx, sizeof(sx), "%u", x);
    snprintf(sy, sizeof(sy), "%u", y);
    snprintf(sbtn, sizeof(sbtn), "%u", xbtn);
    (void)spawn_and_wait_cmd(display, argv);
}

static void xdotool_key_name(const char *display, const char *key_name) {
    char *argv[] = { "xdotool", "key", "--clearmodifiers", (char *)key_name, NULL };
    (void)spawn_and_wait_cmd(display, argv);
}

static void xdotool_key_char(const char *display, uint32_t ch) {
    char txt[2];
    if (ch == (uint32_t)'\n' || ch == (uint32_t)'\r') {
        xdotool_key_name(display, "Return");
        return;
    }
    if (ch == (uint32_t)'\t') {
        xdotool_key_name(display, "Tab");
        return;
    }
    if (ch == 0x08U || ch == 0x7FU) {
        xdotool_key_name(display, "BackSpace");
        return;
    }
    if (ch < 0x20U || ch >= 0x7FU) {
        return;
    }
    txt[0] = (char)ch;
    txt[1] = '\0';
    {
        char *argv[] = { "xdotool", "type", "--clearmodifiers", "--delay", "0", "--", txt, NULL };
        (void)spawn_and_wait_cmd(display, argv);
    }
}

static void xdotool_key_special(const char *display, uint32_t code) {
    const char *keysym = NULL;
    switch (code) {
        case WMOS_KEY_BACKSPACE: keysym = "BackSpace"; break;
        case WMOS_KEY_DELETE:    keysym = "Delete"; break;
        case WMOS_KEY_ENTER:     keysym = "Return"; break;
        case WMOS_KEY_TAB:       keysym = "Tab"; break;
        case WMOS_KEY_ESCAPE:    keysym = "Escape"; break;
        case WMOS_KEY_HOME:      keysym = "Home"; break;
        case WMOS_KEY_END:       keysym = "End"; break;
        case WMOS_KEY_UP:        keysym = "Up"; break;
        case WMOS_KEY_DOWN:      keysym = "Down"; break;
        case WMOS_KEY_LEFT:      keysym = "Left"; break;
        case WMOS_KEY_RIGHT:     keysym = "Right"; break;
        case WMOS_KEY_F1:        keysym = "F1"; break;
        case WMOS_KEY_F2:        keysym = "F2"; break;
        case WMOS_KEY_F3:        keysym = "F3"; break;
        case WMOS_KEY_F4:        keysym = "F4"; break;
        case WMOS_KEY_F5:        keysym = "F5"; break;
        case WMOS_KEY_F6:        keysym = "F6"; break;
        case WMOS_KEY_PAGE_UP:   keysym = "Prior"; break;
        case WMOS_KEY_PAGE_DOWN: keysym = "Next"; break;
        default:
            if (code >= WMOS_KEY_CTRL_BASE && code < WMOS_KEY_CTRL_BASE + 128U) {
                uint32_t ch = code - WMOS_KEY_CTRL_BASE;
                if ((ch >= (uint32_t)'a' && ch <= (uint32_t)'z') ||
                    (ch >= (uint32_t)'A' && ch <= (uint32_t)'Z')) {
                    char combo[16];
                    char lower = (ch >= (uint32_t)'A' && ch <= (uint32_t)'Z')
                                     ? (char)(ch + 32U)
                                     : (char)ch;
                    snprintf(combo, sizeof(combo), "ctrl+%c", lower);
                    xdotool_key_name(display, combo);
                }
            }
            return;
    }
    if (keysym != NULL) {
        xdotool_key_name(display, keysym);
    }
}

static void xdotool_type_utf8(const char *display, const char *text) {
    char *argv_type[] = { "xdotool", "type", "--clearmodifiers", "--delay", "0", "--", (char *)text, NULL };
    if (text == NULL || text[0] == '\0') {
        return;
    }
    (void)spawn_and_wait_cmd(display, argv_type);
}

static int xclip_set_clipboard(const char *display, const char *text) {
    int fds[2];
    pid_t pid;
    int status = 0;
    size_t len = (text != NULL) ? strlen(text) : 0U;
    size_t written = 0U;

    if (pipe(fds) != 0) {
        return -1;
    }
    pid = fork();
    if (pid < 0) {
        close(fds[0]);
        close(fds[1]);
        return -1;
    }
    if (pid == 0) {
        char *argv[] = { "xclip", "-selection", "clipboard", NULL };
        int devnull = open("/dev/null", O_RDWR);
        close(fds[1]);
        if (dup2(fds[0], STDIN_FILENO) < 0) {
            _exit(127);
        }
        close(fds[0]);
        if (devnull >= 0) {
            (void)dup2(devnull, STDOUT_FILENO);
            (void)dup2(devnull, STDERR_FILENO);
            if (devnull > STDERR_FILENO) {
                close(devnull);
            }
        }
        if (display != NULL) {
            setenv("DISPLAY", display, 1);
        }
        execvp("xclip", argv);
        _exit(127);
    }
    close(fds[0]);
    while (written < len) {
        ssize_t n = write(fds[1], text + written, len - written);
        if (n <= 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        written += (size_t)n;
    }
    close(fds[1]);
    if (waitpid(pid, &status, 0) < 0) {
        return -1;
    }
    return (WIFEXITED(status) && WEXITSTATUS(status) == 0) ? 0 : -1;
}

static void xdotool_navigate_url(const char *display, const char *url) {
    char *argv_type[] = { "xdotool", "type", "--clearmodifiers", "--delay", "0", "--", (char *)url, NULL };
    xdotool_key_name(display, "ctrl+l");
    sleep_ms(30U);
    (void)spawn_and_wait_cmd(display, argv_type);
    xdotool_key_name(display, "Return");
}

static void process_input_ring(SharedInputRing *ring, SharedFbHeader *hdr, const GuestConfig *cfg) {
    SharedInputEvent ev;
    char url_buf[WMOS_URL_MAILBOX_CAP];
    char text_buf[WMOS_MAILBOX_CAP];
    uint32_t processed = 0U;

    while (processed < WMOS_INPUT_RING_CAP) {
        int pop_rc = input_ring_pop(ring, &ev);
        if (pop_rc != 0) {
            break;
        }
        processed++;
        switch (ev.type) {
            case WMOS_EVT_MOUSE_MOVE:
                xdotool_mouse_move(cfg->xvfb_display, ev.a, ev.b);
                break;
            case WMOS_EVT_MOUSE_DOWN:
                xdotool_mouse_btn(cfg->xvfb_display, "mousedown", ev.c, ev.a, ev.b);
                break;
            case WMOS_EVT_MOUSE_UP:
                xdotool_mouse_btn(cfg->xvfb_display, "mouseup", ev.c, ev.a, ev.b);
                break;
            case WMOS_EVT_MOUSE_WHEEL: {
                int32_t delta = (int32_t)ev.c;
                uint32_t btn = (delta >= 0) ? 4U : 5U;
                xdotool_mouse_btn(cfg->xvfb_display, "click", btn, ev.a, ev.b);
                break;
            }
            case WMOS_EVT_MOUSE_RIGHT: {
                const char *act = "click";
                if (ev.c == WMOS_MOUSE_RIGHT_DOWN) {
                    act = "mousedown";
                } else if (ev.c == WMOS_MOUSE_RIGHT_UP) {
                    act = "mouseup";
                }
                xdotool_mouse_btn(cfg->xvfb_display, act, 3U, ev.a, ev.b);
                break;
            }
            case WMOS_EVT_KEY_CHAR:
                xdotool_key_char(cfg->xvfb_display, ev.a);
                break;
            case WMOS_EVT_KEY_SPECIAL:
                xdotool_key_special(cfg->xvfb_display, ev.a);
                break;
            case WMOS_EVT_NAVIGATE_URL:
                if (input_ring_read_url(ring, ev.a, url_buf, sizeof(url_buf)) == 0) {
                    hdr->chrome_state = WMOS_CHROME_NAVIGATING;
                    wmos_memory_barrier();
                    xdotool_navigate_url(cfg->xvfb_display, url_buf);
                    hdr->chrome_state = WMOS_CHROME_READY;
                    wmos_memory_barrier();
                }
                break;
            case WMOS_EVT_IME_UTF8:
                (void)read_cstr_buf(ring->ime_mailbox, WMOS_MAILBOX_CAP, ev.a,
                                    text_buf, sizeof(text_buf));
                xdotool_type_utf8(cfg->xvfb_display, text_buf);
                break;
            case WMOS_EVT_CLIPBOARD_SYNC:
                if (ev.b == WMOS_CLIP_HOST_TO_GUEST) {
                    (void)read_cstr_buf(ring->clipboard_host, WMOS_MAILBOX_CAP, ev.a,
                                        text_buf, sizeof(text_buf));
                    (void)xclip_set_clipboard(cfg->xvfb_display, text_buf);
                }
                break;
            case WMOS_EVT_AUDIO_CTL:
                /* Audio control acknowledged; Xvfb guest runs headless without PulseAudio. */
                break;
            default:
                break;
        }
    }
}

static int read_xwd_frame(
    const char *xwd_path,
    uint32_t *scratch,
    uint32_t target_w,
    uint32_t target_h
) {
    struct stat st;
    int fd;
    void *map_ptr;
    const uint8_t *base;
    uint32_t hdr_size;
    uint32_t version;
    uint32_t xwd_w;
    uint32_t xwd_h;
    uint32_t bpp;
    uint32_t bpl;
    uint32_t ncolors;
    uint32_t red_mask;
    size_t pix_off;
    uint32_t copy_w;
    uint32_t copy_h;
    uint32_t y;
    uint32_t x;

    fd = open(xwd_path, O_RDONLY);
    if (fd < 0) {
        return -1;
    }
    if (fstat(fd, &st) != 0 || st.st_size < 100) {
        close(fd);
        return -1;
    }

    map_ptr = mmap(NULL, (size_t)st.st_size, PROT_READ, MAP_SHARED, fd, 0);
    close(fd);
    if (map_ptr == MAP_FAILED) {
        return -1;
    }

    base = (const uint8_t *)map_ptr;
    hdr_size = read_be32(base + 0);
    version = read_be32(base + 4);
    xwd_w = read_be32(base + 16);
    xwd_h = read_be32(base + 20);
    bpp = read_be32(base + 44);
    bpl = read_be32(base + 48);
    red_mask = read_be32(base + 56);
    ncolors = read_be32(base + 76);

    if (version != 7U || hdr_size < 100U || (bpp != 24U && bpp != 32U)) {
        munmap(map_ptr, (size_t)st.st_size);
        return -1;
    }

    pix_off = (size_t)hdr_size + (size_t)ncolors * 12U;
    if (pix_off + (size_t)bpl * xwd_h > (size_t)st.st_size) {
        munmap(map_ptr, (size_t)st.st_size);
        return -1;
    }

    copy_w = (xwd_w < target_w) ? xwd_w : target_w;
    copy_h = (xwd_h < target_h) ? xwd_h : target_h;

    for (y = 0U; y < copy_h; y++) {
        const uint8_t *srow = base + pix_off + (size_t)y * bpl;
        uint32_t *drow = scratch + (size_t)y * target_w;
        if (bpp == 32U) {
            if (red_mask == 0x00FF0000U) {
                /* XWD ZPixmap LSBFirst BGRA in memory -> 0x00RRGGBB */
                for (x = 0U; x < copy_w; x++) {
                    const uint8_t *px = srow + (size_t)x * 4U;
                    drow[x] = ((uint32_t)px[2] << 16) | ((uint32_t)px[1] << 8) | (uint32_t)px[0];
                }
            } else {
                for (x = 0U; x < copy_w; x++) {
                    const uint8_t *px = srow + (size_t)x * 4U;
                    drow[x] = ((uint32_t)px[1] << 16) | ((uint32_t)px[2] << 8) | (uint32_t)px[3];
                }
            }
        } else {
            for (x = 0U; x < copy_w; x++) {
                const uint8_t *px = srow + (size_t)x * 3U;
                drow[x] = ((uint32_t)px[2] << 16) | ((uint32_t)px[1] << 8) | (uint32_t)px[0];
            }
        }
    }

    munmap(map_ptr, (size_t)st.st_size);
    return 0;
}

#ifdef __linux__
static void pid1_kmsg_log(int kmsg_fd, const char *msg) {
    char line[384];
    int n;
    if (msg == NULL) {
        return;
    }
    if (kmsg_fd >= 0) {
        n = snprintf(line, sizeof(line), "<3>%s\n", msg);
        if (n > 0) {
            size_t len = (size_t)n;
            ssize_t wr;
            if (len >= sizeof(line)) {
                len = sizeof(line) - 1U;
            }
            wr = write(kmsg_fd, line, len);
            (void)wr;
        }
    }
    printf("%s\n", msg);
    fflush(stdout);
}

static int run_linux_pid1_init(void) {
    const uint32_t w = 320U;
    const uint32_t h = 200U;
    const uint32_t pixel_count = w * h;
    const size_t fb_bytes = sizeof(SharedFbHeader) + (size_t)pixel_count * sizeof(uint32_t);
    const size_t fb_map_bytes = ((fb_bytes + WMOS_PAGE_SIZE - 1U) / WMOS_PAGE_SIZE) * WMOS_PAGE_SIZE;
    const size_t in_map_bytes = WMOS_PAGE_SIZE;

    int kmsg_fd = -1;
    int fd = -1;
    void *fb_map = MAP_FAILED;
    void *in_map = MAP_FAILED;
    SharedFbHeader *hdr = NULL;
    uint32_t *shm_pixels = NULL;
    SharedInputRing *ring = NULL;
    SharedInputEvent ev;
    uint32_t wmin_acked = 0U;
    uint32_t crc = 0U;
    uint32_t processed = 0U;
    char url_buf[WMOS_URL_MAILBOX_CAP];
    char clip_ack[320];
    char tmp_buf[WMOS_MAILBOX_CAP];
    char log_buf[360];

    memset(url_buf, 0, sizeof(url_buf));

    (void)mkdir("/dev", 0755);
    (void)mount("devtmpfs", "/dev", "devtmpfs", 0, NULL);
    if (access("/dev/kmsg", F_OK) != 0) {
        (void)mknod("/dev/kmsg", (mode_t)(S_IFCHR | 0600), makedev(1, 11));
    }
    kmsg_fd = open("/dev/kmsg", O_WRONLY);
    pid1_kmsg_log(kmsg_fd, "[wmos-guest-init] pid=1 linux_ring3_ok=true");

    if (access("/dev/mem", F_OK) != 0) {
        (void)mknod("/dev/mem", (mode_t)(S_IFCHR | 0600), makedev(1, 1));
    }

    fd = open("/dev/mem", O_RDWR | O_SYNC);
    if (fd < 0) {
        snprintf(log_buf, sizeof(log_buf),
                 "[wmos-guest-init] open /dev/mem failed errno=%d (%s)",
                 errno, strerror(errno));
        pid1_kmsg_log(kmsg_fd, log_buf);
        goto do_reboot;
    }

    fb_map = mmap(NULL, fb_map_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)WMOS_FB_PHYS_DEFAULT);
    in_map = mmap(NULL, in_map_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)WMOS_IN_PHYS_DEFAULT);
    if (fb_map == MAP_FAILED || in_map == MAP_FAILED) {
        snprintf(log_buf, sizeof(log_buf),
                 "[wmos-guest-init] mmap failed errno=%d (%s)",
                 errno, strerror(errno));
        pid1_kmsg_log(kmsg_fd, log_buf);
        goto do_reboot;
    }

    hdr = (SharedFbHeader *)fb_map;
    shm_pixels = (uint32_t *)((uint8_t *)fb_map + sizeof(SharedFbHeader));
    ring = (SharedInputRing *)in_map;

    if (ring->magic != WMOS_IN_MAGIC) {
        snprintf(log_buf, sizeof(log_buf),
                 "[wmos-guest-init] WMIN magic mismatch got=0x%08x", ring->magic);
        pid1_kmsg_log(kmsg_fd, log_buf);
        goto do_reboot;
    }

    while (processed < WMOS_INPUT_RING_CAP && input_ring_pop(ring, &ev) == 0) {
        processed++;
        wmin_acked++;
        switch (ev.type) {
            case WMOS_EVT_NAVIGATE_URL:
                (void)input_ring_read_url(ring, ev.a, url_buf, sizeof(url_buf));
                break;
            case WMOS_EVT_CLIPBOARD_SYNC:
                (void)read_cstr_buf(ring->clipboard_host, WMOS_MAILBOX_CAP, ev.a,
                                    tmp_buf, sizeof(tmp_buf));
                break;
            case WMOS_EVT_IME_UTF8:
                (void)read_cstr_buf(ring->ime_mailbox, WMOS_MAILBOX_CAP, ev.a,
                                    tmp_buf, sizeof(tmp_buf));
                break;
            default:
                break;
        }
    }
    ring->tail = ring->head;
    wmos_memory_barrier();

    if (url_buf[0] == '\0') {
        (void)copy_cstr_buf(url_buf, sizeof(url_buf), "https://qq.com/");
    }

    snprintf(clip_ack, sizeof(clip_ack), "WMOS_GUEST_CLIP_ACK:%s", url_buf);
    (void)input_ring_write_guest_clipboard(ring, clip_ack);
    wmos_memory_barrier();

    fb_header_init(hdr, w, h);
    hdr->chrome_state = WMOS_CHROME_READY;
    render_test_chrome_frame(shm_pixels, w, h, 1);
    fb_commit_dirty(hdr, 0U, 0U, w, h);

    render_test_chrome_frame(shm_pixels, w, h, 2);
    wmos_memory_barrier();
    crc = crc32_ieee((const uint8_t *)shm_pixels, (size_t)pixel_count * 4U);
    hdr->reserved[0] = crc;
    hdr->chrome_state = WMOS_CHROME_READY;
    wmos_memory_barrier();
    fb_commit_dirty(hdr, 36U, 160U, 196U, 24U);

    snprintf(log_buf, sizeof(log_buf),
             "[wmos-guest-init] wmfb_live seq=%u crc32=0x%08x wmin_acked=%u url=%s",
             hdr->frame_seq, crc, wmin_acked, url_buf);
    pid1_kmsg_log(kmsg_fd, log_buf);

do_reboot:
    if (fb_map != MAP_FAILED) {
        munmap(fb_map, fb_map_bytes);
    }
    if (in_map != MAP_FAILED) {
        munmap(in_map, in_map_bytes);
    }
    if (fd >= 0) {
        close(fd);
    }
    if (kmsg_fd >= 0) {
        close(kmsg_fd);
    }
    fflush(stdout);
    fflush(stderr);
    (void)reboot(0x01234567); /* LINUX_REBOOT_CMD_RESTART */
    for (;;) {
        (void)pause();
    }
    return 0;
}

static int read_small_file(const char *path, char *buf, size_t cap) {
    int fd;
    size_t total = 0U;
    ssize_t n;
    if (path == NULL || buf == NULL || cap < 2U) {
        return -1;
    }
    fd = open(path, O_RDONLY);
    if (fd < 0) {
        return -1;
    }
    while (total + 1U < cap) {
        n = read(fd, buf + total, (cap - 1U) - total);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            close(fd);
            return -1;
        }
        if (n == 0) {
            break;
        }
        total += (size_t)n;
    }
    close(fd);
    buf[total] = '\0';
    return (int)total;
}

static void trim_ascii_whitespace(char *s) {
    size_t len;
    size_t start = 0U;
    if (s == NULL) {
        return;
    }
    len = strlen(s);
    while (len > 0U && (s[len - 1U] == '\n' || s[len - 1U] == '\r' ||
                        s[len - 1U] == ' ' || s[len - 1U] == '\t')) {
        s[--len] = '\0';
    }
    while (s[start] == ' ' || s[start] == '\t' || s[start] == '\r' || s[start] == '\n') {
        start++;
    }
    if (start > 0U) {
        memmove(s, s + start, strlen(s + start) + 1U);
    }
}

static int extract_cmdline_param(const char *cmdline, const char *key, char *out, size_t out_cap) {
    const char *p = cmdline;
    size_t key_len;
    if (cmdline == NULL || key == NULL || out == NULL || out_cap < 2U) {
        return 0;
    }
    key_len = strlen(key);
    while (*p != '\0') {
        while (*p == ' ' || *p == '\t' || *p == '\n' || *p == '\r') {
            p++;
        }
        if (*p == '\0') {
            break;
        }
        if (strncmp(p, key, key_len) == 0) {
            const char *val = p + key_len;
            size_t n = 0U;
            while (*val != '\0' && *val != ' ' && *val != '\t' && *val != '\n' && *val != '\r') {
                if (n + 1U < out_cap) {
                    out[n++] = *val;
                }
                val++;
            }
            out[n] = '\0';
            return (n > 0U) ? 1 : 0;
        }
        while (*p != '\0' && *p != ' ' && *p != '\t' && *p != '\n' && *p != '\r') {
            p++;
        }
    }
    return 0;
}

static uint32_t parse_memtotal_mib(const char *meminfo) {
    const char *p = meminfo;
    uint32_t kb = 0U;
    if (meminfo == NULL) {
        return 0U;
    }
    while (*p != '\0') {
        if (strncmp(p, "MemTotal:", 9U) == 0) {
            p += 9U;
            while (*p == ' ' || *p == '\t') {
                p++;
            }
            while (*p >= '0' && *p <= '9') {
                uint32_t d = (uint32_t)(*p - '0');
                if (kb <= 0xFFFFFFFFU / 10U) {
                    kb = kb * 10U + d;
                }
                p++;
            }
            return kb / 1024U;
        }
        while (*p != '\0' && *p != '\n') {
            p++;
        }
        if (*p == '\n') {
            p++;
        }
    }
    return 0U;
}

static void stage1_fail_reboot(int kmsg_fd, const char *step, int err) {
    char log_buf[320];
    snprintf(log_buf, sizeof(log_buf),
             "[wmos-guest-init] stage1 error=%s errno=%d",
             step, err);
    pid1_kmsg_log(kmsg_fd, log_buf);
    if (kmsg_fd >= 0) {
        close(kmsg_fd);
    }
    fflush(stdout);
    fflush(stderr);
    (void)reboot(0x01234567); /* LINUX_REBOOT_CMD_RESTART */
    for (;;) {
        (void)pause();
    }
}

static int run_linux_stage1_init(const char *root_dev) {
    int kmsg_fd = -1;
    char order_buf[4096];
    char log_buf[320];
    uint32_t loaded = 0U;
    uint32_t waited;
    struct stat st;
    int dev_ready = 0;
    int last_err = ENOENT;
    char *init_argv[2];

    (void)mkdir("/proc", 0755);
    if (mount("proc", "/proc", "proc", 0, NULL) != 0 && errno != EBUSY) {
        last_err = errno;
    }
    (void)mkdir("/sys", 0755);
    if (mount("sysfs", "/sys", "sysfs", 0, NULL) != 0 && errno != EBUSY) {
        last_err = errno;
    }
    (void)mkdir("/dev", 0755);
    if (mount("devtmpfs", "/dev", "devtmpfs", 0, NULL) != 0 && errno != EBUSY) {
        last_err = errno;
    }
    if (access("/dev/kmsg", F_OK) != 0) {
        (void)mknod("/dev/kmsg", (mode_t)(S_IFCHR | 0600), makedev(1, 11));
    }
    kmsg_fd = open("/dev/kmsg", O_WRONLY | O_CLOEXEC);

    if (read_small_file("/lib/modules/wmos.order", order_buf, sizeof(order_buf)) > 0) {
        char *line = order_buf;
        while (*line != '\0') {
            char *next = strchr(line, '\n');
            if (next != NULL) {
                *next = '\0';
                next++;
            } else {
                next = line + strlen(line);
            }
            trim_ascii_whitespace(line);
            if (line[0] != '\0' && line[0] != '#') {
                int mfd = open(line, O_RDONLY | O_CLOEXEC);
                if (mfd < 0) {
                    stage1_fail_reboot(kmsg_fd, "open_module", errno);
                }
                if (syscall(SYS_finit_module, mfd, "", 0) != 0) {
                    int ferr = errno;
                    close(mfd);
                    if (ferr != EEXIST) {
                        stage1_fail_reboot(kmsg_fd, "finit_module", ferr);
                    }
                } else {
                    close(mfd);
                    loaded++;
                }
            }
            line = next;
        }
    }

    snprintf(log_buf, sizeof(log_buf), "[wmos-guest-init] modules loaded=%u", loaded);
    pid1_kmsg_log(kmsg_fd, log_buf);

    /* Poll for root block device up to 15 s (300 x 50 ms). */
    for (waited = 0U; waited < 300U; waited++) {
        if (stat(root_dev, &st) == 0 && S_ISBLK(st.st_mode)) {
            dev_ready = 1;
            break;
        }
        last_err = errno;
        sleep_ms(50U);
    }
    if (!dev_ready) {
        stage1_fail_reboot(kmsg_fd, "wait_root_dev", last_err);
    }

    (void)mkdir("/mnt", 0755);
    (void)mkdir("/mnt/root", 0755);
    if (mount(root_dev, "/mnt/root", "ext4", MS_RDONLY, NULL) != 0) {
        stage1_fail_reboot(kmsg_fd, "mount_root", errno);
    }

    snprintf(log_buf, sizeof(log_buf),
             "[wmos-guest-init] rootfs mounted dev=%s fstype=ext4 ro=1",
             root_dev);
    pid1_kmsg_log(kmsg_fd, log_buf);

    if (mount("/dev", "/mnt/root/dev", NULL, MS_MOVE, NULL) != 0) {
        stage1_fail_reboot(kmsg_fd, "move_dev", errno);
    }
    if (mount("/proc", "/mnt/root/proc", NULL, MS_MOVE, NULL) != 0) {
        stage1_fail_reboot(kmsg_fd, "move_proc", errno);
    }
    if (mount("/sys", "/mnt/root/sys", NULL, MS_MOVE, NULL) != 0) {
        stage1_fail_reboot(kmsg_fd, "move_sys", errno);
    }
    if (chdir("/mnt/root") != 0) {
        stage1_fail_reboot(kmsg_fd, "chdir_root", errno);
    }
    if (mount(".", "/", NULL, MS_MOVE, NULL) != 0) {
        stage1_fail_reboot(kmsg_fd, "move_newroot", errno);
    }
    if (chroot(".") != 0) {
        stage1_fail_reboot(kmsg_fd, "chroot", errno);
    }
    if (chdir("/") != 0) {
        stage1_fail_reboot(kmsg_fd, "chdir_slash", errno);
    }

    init_argv[0] = "/sbin/wmos-chrome-init";
    init_argv[1] = NULL;
    execv("/sbin/wmos-chrome-init", init_argv);
    stage1_fail_reboot(kmsg_fd, "execv", errno);
    return 1;
}

static int dns_response_has_a_record(const uint8_t *resp, size_t len,
                                     uint8_t ip0, uint8_t ip1, uint8_t ip2, uint8_t ip3) {
    uint16_t qdcount;
    uint16_t ancount;
    size_t pos = 12U;
    uint16_t idx;

    if (len < 16U) {
        return 0;
    }
    if (resp[0] != 0x57U || resp[1] != 0x4DU) {
        return 0;
    }
    if ((resp[2] & 0x80U) == 0U || (resp[3] & 0x0FU) != 0U) {
        return 0;
    }
    qdcount = (uint16_t)(((uint16_t)resp[4] << 8) | (uint16_t)resp[5]);
    ancount = (uint16_t)(((uint16_t)resp[6] << 8) | (uint16_t)resp[7]);
    if (ancount == 0U) {
        return 0;
    }

    for (idx = 0U; idx < qdcount; idx++) {
        uint32_t hops = 0U;
        while (pos < len && hops < 64U) {
            uint8_t lab = resp[pos];
            hops++;
            if (lab == 0U) {
                pos++;
                break;
            }
            if ((lab & 0xC0U) == 0xC0U) {
                if (pos + 2U > len) {
                    return 0;
                }
                pos += 2U;
                break;
            }
            if (pos + 1U + (size_t)lab > len) {
                return 0;
            }
            pos += 1U + (size_t)lab;
        }
        if (pos + 4U > len) {
            return 0;
        }
        pos += 4U;
    }

    for (idx = 0U; idx < ancount; idx++) {
        uint16_t rtype;
        uint16_t rclass;
        uint16_t rdlen;
        uint32_t hops = 0U;
        while (pos < len && hops < 64U) {
            uint8_t lab = resp[pos];
            hops++;
            if (lab == 0U) {
                pos++;
                break;
            }
            if ((lab & 0xC0U) == 0xC0U) {
                if (pos + 2U > len) {
                    return 0;
                }
                pos += 2U;
                break;
            }
            if (pos + 1U + (size_t)lab > len) {
                return 0;
            }
            pos += 1U + (size_t)lab;
        }
        if (pos + 10U > len) {
            return 0;
        }
        rtype = (uint16_t)(((uint16_t)resp[pos] << 8) | (uint16_t)resp[pos + 1U]);
        rclass = (uint16_t)(((uint16_t)resp[pos + 2U] << 8) | (uint16_t)resp[pos + 3U]);
        rdlen = (uint16_t)(((uint16_t)resp[pos + 8U] << 8) | (uint16_t)resp[pos + 9U]);
        pos += 10U;
        if (pos + (size_t)rdlen > len) {
            return 0;
        }
        if (rtype == 1U && rclass == 1U && rdlen == 4U &&
            resp[pos] == ip0 && resp[pos + 1U] == ip1 &&
            resp[pos + 2U] == ip2 && resp[pos + 3U] == ip3) {
            return 1;
        }
        pos += (size_t)rdlen;
    }
    return 0;
}

static void probe_guest_nat_network(int kmsg_fd) {
    static const uint8_t dns_query[28] = {
        0x57U, 0x4DU, 0x01U, 0x00U, 0x00U, 0x01U, 0x00U, 0x00U,
        0x00U, 0x00U, 0x00U, 0x00U,
        0x04U, (uint8_t)'w', (uint8_t)'m', (uint8_t)'o', (uint8_t)'s',
        0x05U, (uint8_t)'l', (uint8_t)'o', (uint8_t)'c', (uint8_t)'a', (uint8_t)'l',
        0x00U, 0x00U, 0x01U, 0x00U, 0x01U
    };
    static const char http_req[] = "GET / HTTP/1.0\r\nHost: wmos.local\r\n\r\n";

    int dns_ok = 0;
    int tcp_ok = 0;
    int udp_fd = -1;
    int tcp_fd = -1;
    struct timeval tv;
    struct sockaddr_in dst;
    uint8_t dns_resp[256];
    char http_resp[1024];
    char log_buf[320];
    int attempt;

    tv.tv_sec = 2;
    tv.tv_usec = 0;

    /* 1. Bounded UDP DNS probe for wmos.local against gateway 10.0.20.1:53. */
    udp_fd = socket(AF_INET, SOCK_DGRAM, 0);
    if (udp_fd >= 0) {
        (void)setsockopt(udp_fd, SOL_SOCKET, SO_RCVTIMEO, &tv, (socklen_t)sizeof(tv));
        (void)setsockopt(udp_fd, SOL_SOCKET, SO_SNDTIMEO, &tv, (socklen_t)sizeof(tv));
        memset(&dst, 0, sizeof(dst));
        dst.sin_family = AF_INET;
        dst.sin_port = htons(53U);
        dst.sin_addr.s_addr = htonl(0x0A001401U); /* 10.0.20.1 */

        for (attempt = 0; attempt < 2 && !dns_ok; attempt++) {
            ssize_t sent = sendto(udp_fd, dns_query, sizeof(dns_query), 0,
                                  (const struct sockaddr *)&dst, (socklen_t)sizeof(dst));
            if (sent == (ssize_t)sizeof(dns_query)) {
                ssize_t got = recvfrom(udp_fd, dns_resp, sizeof(dns_resp), 0, NULL, NULL);
                if (got > 0 &&
                    dns_response_has_a_record(dns_resp, (size_t)got, 10U, 0U, 20U, 1U)) {
                    dns_ok = 1;
                }
            }
        }
        close(udp_fd);
    }

    /* 2. Bounded TCP HTTP GET probe against gateway 10.0.20.1:80. */
    tcp_fd = socket(AF_INET, SOCK_STREAM, 0);
    if (tcp_fd >= 0) {
        (void)setsockopt(tcp_fd, SOL_SOCKET, SO_RCVTIMEO, &tv, (socklen_t)sizeof(tv));
        (void)setsockopt(tcp_fd, SOL_SOCKET, SO_SNDTIMEO, &tv, (socklen_t)sizeof(tv));
        memset(&dst, 0, sizeof(dst));
        dst.sin_family = AF_INET;
        dst.sin_port = htons(80U);
        dst.sin_addr.s_addr = htonl(0x0A001401U); /* 10.0.20.1 */

        if (connect(tcp_fd, (const struct sockaddr *)&dst, (socklen_t)sizeof(dst)) == 0) {
            size_t req_len = sizeof(http_req) - 1U;
            ssize_t sent = send(tcp_fd, http_req, req_len, 0);
            if (sent == (ssize_t)req_len) {
                size_t total = 0U;
                while (total + 1U < sizeof(http_resp)) {
                    ssize_t n = recv(tcp_fd, http_resp + total,
                                     sizeof(http_resp) - 1U - total, 0);
                    if (n <= 0) {
                        break;
                    }
                    total += (size_t)n;
                }
                http_resp[total] = '\0';
                if (strstr(http_resp, "HTTP/1.1 200 OK") != NULL) {
                    tcp_ok = 1;
                }
            }
        }
        close(tcp_fd);
    }

    snprintf(log_buf, sizeof(log_buf),
             "[wmos-guest-rootfs] net_nat %s ip=10.0.20.2 gw=10.0.20.1 dns=%s tcp=%s",
             (dns_ok && tcp_ok) ? "ok" : "fail",
             dns_ok ? "ok" : "fail",
             tcp_ok ? "ok" : "fail");
    pid1_kmsg_log(kmsg_fd, log_buf);
}

static int run_rootfs_probe(const GuestConfig *cfg) {
    const uint32_t w = 640U;
    const uint32_t h = 400U;
    const uint32_t pixel_count = w * h;
    const size_t fb_bytes = sizeof(SharedFbHeader) + (size_t)pixel_count * sizeof(uint32_t);
    const size_t fb_map_bytes = ((fb_bytes + WMOS_PAGE_SIZE - 1U) / WMOS_PAGE_SIZE) * WMOS_PAGE_SIZE;
    const size_t in_map_bytes = WMOS_PAGE_SIZE;

    int kmsg_fd = -1;
    int fd = -1;
    void *fb_map = MAP_FAILED;
    void *in_map = MAP_FAILED;
    SharedFbHeader *hdr = NULL;
    uint32_t *shm_pixels = NULL;
    SharedInputRing *ring = NULL;
    char alpine_rel[64];
    char meminfo_buf[1024];
    char log_buf[360];
    char url_buf[WMOS_URL_MAILBOX_CAP];
    char clip_ack[320];
    uint32_t mem_mib = 0U;
    uint32_t frame_count = 0U;
    int rc = 1;

    if (access("/dev/kmsg", F_OK) != 0) {
        (void)mknod("/dev/kmsg", (mode_t)(S_IFCHR | 0600), makedev(1, 11));
    }
    kmsg_fd = open("/dev/kmsg", O_WRONLY | O_CLOEXEC);

    if (read_small_file("/etc/alpine-release", alpine_rel, sizeof(alpine_rel)) > 0) {
        trim_ascii_whitespace(alpine_rel);
        if (alpine_rel[0] == '\0') {
            (void)copy_cstr_buf(alpine_rel, sizeof(alpine_rel), "unknown");
        }
    } else {
        (void)copy_cstr_buf(alpine_rel, sizeof(alpine_rel), "unknown");
    }

    if (read_small_file("/proc/meminfo", meminfo_buf, sizeof(meminfo_buf)) > 0) {
        mem_mib = parse_memtotal_mib(meminfo_buf);
    }

    if (access(cfg->fb_dev, F_OK) != 0 && strcmp(cfg->fb_dev, "/dev/mem") == 0) {
        (void)mknod("/dev/mem", (mode_t)(S_IFCHR | 0600), makedev(1, 1));
    }
    fd = open(cfg->fb_dev, O_RDWR | O_SYNC);
    if (fd < 0) {
        snprintf(log_buf, sizeof(log_buf),
                 "[wmos-guest-rootfs] open %s failed errno=%d", cfg->fb_dev, errno);
        pid1_kmsg_log(kmsg_fd, log_buf);
        goto cleanup;
    }

    fb_map = mmap(NULL, fb_map_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)cfg->fb_phys);
    in_map = mmap(NULL, in_map_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)cfg->in_phys);
    if (fb_map == MAP_FAILED || in_map == MAP_FAILED) {
        snprintf(log_buf, sizeof(log_buf),
                 "[wmos-guest-rootfs] mmap failed errno=%d", errno);
        pid1_kmsg_log(kmsg_fd, log_buf);
        goto cleanup;
    }

    hdr = (SharedFbHeader *)fb_map;
    shm_pixels = (uint32_t *)((uint8_t *)fb_map + sizeof(SharedFbHeader));
    ring = (SharedInputRing *)in_map;

    if (ring->magic != WMOS_IN_MAGIC) {
        snprintf(log_buf, sizeof(log_buf),
                 "[wmos-guest-rootfs] WMIN magic mismatch got=0x%08x", ring->magic);
        pid1_kmsg_log(kmsg_fd, log_buf);
        goto cleanup;
    }

    snprintf(log_buf, sizeof(log_buf),
             "[wmos-guest-rootfs] probe ok root=/dev/vda alpine=%s mem_mib=%u",
             alpine_rel, mem_mib);
    pid1_kmsg_log(kmsg_fd, log_buf);

    probe_guest_nat_network(kmsg_fd);

    fb_header_init(hdr, w, h);
    hdr->chrome_state = WMOS_CHROME_READY;
    wmos_memory_barrier();

    signal(SIGINT, handle_stop_signal);
    signal(SIGTERM, handle_stop_signal);

    while (!g_stop_requested) {
        SharedInputEvent ev;
        uint32_t processed = 0U;
        uint32_t bar_w = 240U;
        uint32_t pos;
        uint32_t crc;

        while (processed < WMOS_INPUT_RING_CAP && input_ring_pop(ring, &ev) == 0) {
            processed++;
            if (ev.type == WMOS_EVT_NAVIGATE_URL) {
                memset(url_buf, 0, sizeof(url_buf));
                if (input_ring_read_url(ring, ev.a, url_buf, sizeof(url_buf)) == 0) {
                    snprintf(log_buf, sizeof(log_buf),
                             "[wmos-guest-rootfs] nav_ack url=%s", url_buf);
                    pid1_kmsg_log(kmsg_fd, log_buf);
                    snprintf(clip_ack, sizeof(clip_ack),
                             "WMOS_GUEST_NAV_ACK:%s", url_buf);
                    (void)input_ring_write_guest_clipboard(ring, clip_ack);
                    wmos_memory_barrier();
                }
            }
        }

        render_test_chrome_frame(shm_pixels, w, h, 2);
        pos = (frame_count * 12U) % (bar_w - 32U);
        fill_rect(shm_pixels, w, w, h, 38U, 212U, bar_w, 14U, 0x00DCE1E8U);
        fill_rect(shm_pixels, w, w, h, 38U + pos, 212U, 32U, 14U, 0x001A73E8U);
        fill_rect(shm_pixels, w, w, h, w - 60U, 94U, 24U, 24U,
                  ((frame_count & 1U) == 0U) ? 0x00188038U : 0x0034A853U);

        wmos_memory_barrier();
        crc = crc32_ieee((const uint8_t *)shm_pixels, (size_t)pixel_count * 4U);
        hdr->reserved[0] = crc;
        hdr->chrome_state = WMOS_CHROME_READY;
        wmos_memory_barrier();
        fb_commit_dirty(hdr, 0U, 0U, w, h);

        frame_count++;
        if ((frame_count % 50U) == 0U) {
            snprintf(log_buf, sizeof(log_buf),
                     "[wmos-guest-rootfs] frames=%u", frame_count);
            pid1_kmsg_log(kmsg_fd, log_buf);
        }

        sleep_ms(100U);
    }

    rc = 0;

cleanup:
    if (fb_map != MAP_FAILED) {
        munmap(fb_map, fb_map_bytes);
    }
    if (in_map != MAP_FAILED) {
        munmap(in_map, in_map_bytes);
    }
    if (fd >= 0) {
        close(fd);
    }
    if (kmsg_fd >= 0) {
        close(kmsg_fd);
    }
    return rc;
}
#endif

static int run_linux_guest(const GuestConfig *cfg) {
    const uint32_t pixel_count = cfg->width * cfg->height;
    const size_t fb_bytes = sizeof(SharedFbHeader) + (size_t)pixel_count * sizeof(uint32_t);
    const size_t fb_map_bytes = ((fb_bytes + WMOS_PAGE_SIZE - 1U) / WMOS_PAGE_SIZE) * WMOS_PAGE_SIZE;
    const size_t in_map_bytes = WMOS_PAGE_SIZE;

    int fd = -1;
    void *fb_map = MAP_FAILED;
    void *in_map = MAP_FAILED;
    SharedFbHeader *hdr = NULL;
    uint32_t *shm_pixels = NULL;
    SharedInputRing *ring = NULL;
    uint32_t *scratch = NULL;
    uint32_t *shadow = NULL;
    pid_t xvfb_pid = -1;
    pid_t chrome_pid = -1;
    char xwd_path[512];
    uint32_t dx = 0U, dy = 0U, dw = 0U, dh = 0U;
    uint32_t wait_ticks;
    uint32_t ticks = 0U;
    int rc = 1;

    if (path_join(xwd_path, sizeof(xwd_path), cfg->fbdir, "Xvfb_screen0") != 0) {
        fprintf(stderr, "wmos-chrome-guest: fbdir path too long\n");
        return 1;
    }

    scratch = (uint32_t *)calloc(pixel_count, sizeof(uint32_t));
    shadow = (uint32_t *)calloc(pixel_count, sizeof(uint32_t));
    if (scratch == NULL || shadow == NULL) {
        fprintf(stderr, "wmos-chrome-guest: out of memory\n");
        goto cleanup;
    }

    if (cfg->shm_file != NULL) {
        size_t total_shm = fb_map_bytes + in_map_bytes;
        fd = open(cfg->shm_file, O_RDWR | O_CREAT, 0600);
        if (fd < 0) {
            fprintf(stderr, "wmos-chrome-guest: failed to open shm-file %s: %s\n",
                    cfg->shm_file, strerror(errno));
            goto cleanup;
        }
        if (ftruncate(fd, (off_t)total_shm) != 0) {
            fprintf(stderr, "wmos-chrome-guest: ftruncate failed: %s\n", strerror(errno));
            goto cleanup;
        }
        fb_map = mmap(NULL, fb_map_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        in_map = mmap(NULL, in_map_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)fb_map_bytes);
    } else {
        fd = open(cfg->fb_dev, O_RDWR | O_SYNC);
        if (fd < 0) {
            fprintf(stderr, "wmos-chrome-guest: failed to open %s: %s\n",
                    cfg->fb_dev, strerror(errno));
            goto cleanup;
        }
        fb_map = mmap(NULL, fb_map_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)cfg->fb_phys);
        in_map = mmap(NULL, in_map_bytes, PROT_READ | PROT_WRITE, MAP_SHARED, fd, (off_t)cfg->in_phys);
    }

    if (fb_map == MAP_FAILED || in_map == MAP_FAILED) {
        fprintf(stderr, "wmos-chrome-guest: mmap failed: %s\n", strerror(errno));
        goto cleanup;
    }

    hdr = (SharedFbHeader *)fb_map;
    shm_pixels = (uint32_t *)((uint8_t *)fb_map + sizeof(SharedFbHeader));
    ring = (SharedInputRing *)in_map;

    fb_header_init(hdr, cfg->width, cfg->height);
    if (ring->magic != WMOS_IN_MAGIC) {
        input_ring_init(ring);
    }

    /* Emit initial booting splash frame */
    render_test_chrome_frame(scratch, cfg->width, cfg->height, 1);
    if (compute_and_copy_dirty(scratch, shm_pixels, shadow, cfg->width, cfg->height, &dx, &dy, &dw, &dh)) {
        fb_commit_dirty(hdr, dx, dy, dw, dh);
    }

    signal(SIGINT, handle_stop_signal);
    signal(SIGTERM, handle_stop_signal);

    xvfb_pid = spawn_xvfb(cfg);
    if (xvfb_pid < 0) {
        fprintf(stderr, "wmos-chrome-guest: failed to spawn Xvfb\n");
        hdr->chrome_state = WMOS_CHROME_CRASHED;
        goto cleanup;
    }

    for (wait_ticks = 0U; wait_ticks < 100U; wait_ticks++) {
        if (access(xwd_path, R_OK) == 0) {
            break;
        }
        sleep_ms(50U);
    }

    chrome_pid = spawn_chrome(cfg);
    if (chrome_pid < 0) {
        fprintf(stderr, "wmos-chrome-guest: failed to spawn %s\n", cfg->chrome_bin);
        hdr->chrome_state = WMOS_CHROME_CRASHED;
        goto cleanup;
    }

    hdr->chrome_state = WMOS_CHROME_READY;
    wmos_memory_barrier();

    while (!g_stop_requested) {
        int status = 0;
        pid_t exited = waitpid(chrome_pid, &status, WNOHANG);
        if (exited == chrome_pid) {
            hdr->chrome_state = WMOS_CHROME_CRASHED;
            wmos_memory_barrier();
            break;
        }

        process_input_ring(ring, hdr, cfg);

        if (read_xwd_frame(xwd_path, scratch, cfg->width, cfg->height) == 0) {
            if (compute_and_copy_dirty(scratch, shm_pixels, shadow,
                                       cfg->width, cfg->height, &dx, &dy, &dw, &dh)) {
                fb_commit_dirty(hdr, dx, dy, dw, dh);
            }
        }

        ticks++;
        if (cfg->max_frames > 0U && ticks >= cfg->max_frames) {
            break;
        }
        sleep_ms(16U);
    }

    rc = 0;

cleanup:
    if (chrome_pid > 0) {
        kill(chrome_pid, SIGTERM);
        (void)waitpid(chrome_pid, NULL, 0);
    }
    if (xvfb_pid > 0) {
        kill(xvfb_pid, SIGTERM);
        (void)waitpid(xvfb_pid, NULL, 0);
    }
    if (fb_map != MAP_FAILED) {
        munmap(fb_map, fb_map_bytes);
    }
    if (in_map != MAP_FAILED) {
        munmap(in_map, in_map_bytes);
    }
    if (fd >= 0) {
        close(fd);
    }
    free(scratch);
    free(shadow);
    return rc;
}

#else

static int run_rootfs_probe(const GuestConfig *cfg) {
    (void)cfg;
    fprintf(stderr,
            "wmos-chrome-guest: --rootfs-probe requires Linux; "
            "run with --self-test on Windows.\n");
    return 1;
}

static int run_linux_guest(const GuestConfig *cfg) {
    (void)cfg;
    fprintf(stderr,
            "wmos-chrome-guest: --fb-dev /dev/mem runtime requires Linux; "
            "run with --self-test on Windows.\n");
    return 1;
}

#endif

/* -------------------------------------------------------------------------- */
/* CLI Argument Parsing & Entry Point                                         */
/* -------------------------------------------------------------------------- */

static void print_usage(const char *prog) {
    printf("Usage: %s [OPTIONS]\n", prog);
    printf("  --self-test             Run offline C99 protocol self-test (Windows & Linux)\n");
    printf("  --rootfs-probe          Run live ext4 rootfs WMFB/WMIN probe loop (Linux)\n");
    printf("  --fb-dev <path>         Shared physical memory device (default: /dev/mem)\n");
    printf("  --shm-file <path>       File-backed shared memory for non-root CI testing\n");
    printf("  --fb-phys <addr>        Framebuffer physical address (default: 0xe0000000)\n");
    printf("  --in-phys <addr>        Input ring physical address (default: 0xe1000000)\n");
    printf("  --width <px>            Display width in pixels (default: 1024)\n");
    printf("  --height <px>           Display height in pixels (default: 768)\n");
    printf("  --chrome-bin <path>     Chromium/Chrome binary (default: /usr/bin/chromium)\n");
    printf("  --xvfb-display <disp>   Xvfb X11 display (default: :99)\n");
    printf("  --fbdir <dir>           Xvfb XWD framebuffer dir (default: /tmp/wmos-xvfb)\n");
    printf("  --url <url>             Initial browser URL (default: about:blank)\n");
    printf("  --max-frames <n>        Exit cleanly after N loop iterations (0 = unlimited)\n");
    printf("  --help                  Show this help\n");
}

int main(int argc, char **argv) {
    GuestConfig cfg;
    int i;

    cfg.fb_dev = "/dev/mem";
    cfg.shm_file = NULL;
    cfg.chrome_bin = "/usr/bin/chromium";
    cfg.xvfb_display = ":99";
    cfg.fbdir = "/tmp/wmos-xvfb";
    cfg.initial_url = "about:blank";
    cfg.fb_phys = (uint64_t)WMOS_FB_PHYS_DEFAULT;
    cfg.in_phys = (uint64_t)WMOS_IN_PHYS_DEFAULT;
    cfg.width = WMOS_DEFAULT_WIDTH;
    cfg.height = WMOS_DEFAULT_HEIGHT;
    cfg.max_frames = 0U;
    cfg.self_test = 0;
    cfg.rootfs_probe = 0;

    for (i = 1; i < argc; i++) {
        if (strcmp(argv[i], "--self-test") == 0) {
            cfg.self_test = 1;
        } else if (strcmp(argv[i], "--rootfs-probe") == 0) {
            cfg.rootfs_probe = 1;
        } else if (strcmp(argv[i], "--help") == 0 || strcmp(argv[i], "-h") == 0) {
            print_usage(argv[0]);
            return 0;
        } else if (strcmp(argv[i], "--fb-dev") == 0 && (i + 1) < argc) {
            cfg.fb_dev = argv[++i];
        } else if (strcmp(argv[i], "--shm-file") == 0 && (i + 1) < argc) {
            cfg.shm_file = argv[++i];
        } else if (strcmp(argv[i], "--chrome-bin") == 0 && (i + 1) < argc) {
            cfg.chrome_bin = argv[++i];
        } else if (strcmp(argv[i], "--xvfb-display") == 0 && (i + 1) < argc) {
            cfg.xvfb_display = argv[++i];
        } else if (strcmp(argv[i], "--fbdir") == 0 && (i + 1) < argc) {
            cfg.fbdir = argv[++i];
        } else if (strcmp(argv[i], "--url") == 0 && (i + 1) < argc) {
            cfg.initial_url = argv[++i];
        } else if (strcmp(argv[i], "--fb-phys") == 0 && (i + 1) < argc) {
            if (parse_u64_arg(argv[++i], &cfg.fb_phys) != 0) {
                fprintf(stderr, "Invalid --fb-phys value\n");
                return 1;
            }
        } else if (strcmp(argv[i], "--in-phys") == 0 && (i + 1) < argc) {
            if (parse_u64_arg(argv[++i], &cfg.in_phys) != 0) {
                fprintf(stderr, "Invalid --in-phys value\n");
                return 1;
            }
        } else if (strcmp(argv[i], "--width") == 0 && (i + 1) < argc) {
            if (parse_u32_arg(argv[++i], &cfg.width) != 0 ||
                cfg.width == 0U || cfg.width > WMOS_MAX_WIDTH) {
                fprintf(stderr, "Invalid --width (1..%u)\n", WMOS_MAX_WIDTH);
                return 1;
            }
        } else if (strcmp(argv[i], "--height") == 0 && (i + 1) < argc) {
            if (parse_u32_arg(argv[++i], &cfg.height) != 0 ||
                cfg.height == 0U || cfg.height > WMOS_MAX_HEIGHT) {
                fprintf(stderr, "Invalid --height (1..%u)\n", WMOS_MAX_HEIGHT);
                return 1;
            }
        } else if (strcmp(argv[i], "--max-frames") == 0 && (i + 1) < argc) {
            if (parse_u32_arg(argv[++i], &cfg.max_frames) != 0) {
                fprintf(stderr, "Invalid --max-frames\n");
                return 1;
            }
        } else {
            fprintf(stderr, "Unknown or incomplete argument: %s\n", argv[i]);
            print_usage(argv[0]);
            return 1;
        }
    }

    if (cfg.self_test) {
        return run_self_test();
    }

    if (cfg.rootfs_probe) {
        return run_rootfs_probe(&cfg);
    }

#ifdef __linux__
    if (argc == 1 && getpid() == 1 &&
        access("/usr/bin/chromium", X_OK) != 0 &&
        access("/usr/bin/chromium-browser", X_OK) != 0 &&
        access("/usr/bin/google-chrome-stable", X_OK) != 0 &&
        access("/mnt/root/usr/bin/wmos-chrome-guest", X_OK) != 0) {
        char cmdline_buf[1024];
        char root_dev[128];
        (void)mkdir("/proc", 0755);
        (void)mount("proc", "/proc", "proc", 0, NULL);
        memset(cmdline_buf, 0, sizeof(cmdline_buf));
        memset(root_dev, 0, sizeof(root_dev));
        if (read_small_file("/proc/cmdline", cmdline_buf, sizeof(cmdline_buf)) > 0 &&
            extract_cmdline_param(cmdline_buf, "wmos_root=", root_dev, sizeof(root_dev))) {
            return run_linux_stage1_init(root_dev);
        }
        return run_linux_pid1_init();
    }
#endif

    return run_linux_guest(&cfg);
}
