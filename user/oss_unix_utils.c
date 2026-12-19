/*
 * WMOS BusyBox-Style Multi-Call POSIX Unix Utilities (user/oss_unix_utils.c)
 *
 * Pure ISO C99, pure-integer (zero floating-point), zero external dependencies.
 * Compiles cleanly with both:
 *   - Host gcc: gcc -std=c99 -O2 -Wall -Wextra -Werror user/oss_unix_utils.c
 *   - Baseline x86-64-v1 static musl-gcc: musl-gcc -std=c99 -O2 -static -no-pie
 *
 * Implemented POSIX utilities (10 total):
 *   1. grep       (-i, -v, -n, -c, -q; regex ^, $, ., *, [...], \escape)
 *   2. wc         (-l, -w, -c)
 *   3. sort       (-r, -n, -u)
 *   4. uniq       (-c, -d, -u)
 *   5. cut        (-d <delim>, -f <list>, -c <list>)
 *   6. tr         (-d, -s; ranges a-z and escapes \n \t \r \\)
 *   7. sha256sum  (FIPS 180-4 SHA-256)
 *   8. tar        (POSIX USTAR create -cf, list -tf, extract -xf)
 *   9. expr       (precedence parser: | & rel + - * / % parens length)
 *  10. sed        (s/pat/rep/[gip], -n, -e)
 *
 * Running with `--self-test` or no arguments exercises all 10 utilities
 * end-to-end on real temporary files and prints:
 *   WMOS_UNIX_UTILS_PASS tools=10 failed=0
 */

#include <ctype.h>
#include <limits.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* ============================================================================
 * Core ISO C99 Memory & Buffer Helpers
 * ============================================================================ */

typedef struct {
    char  *data;
    size_t len;
    size_t cap;
} StrBuf;

static void sb_init(StrBuf *sb) {
    sb->data = NULL;
    sb->len  = 0;
    sb->cap  = 0;
}

static void sb_free(StrBuf *sb) {
    free(sb->data);
    sb->data = NULL;
    sb->len  = 0;
    sb->cap  = 0;
}

static int sb_reserve(StrBuf *sb, size_t extra) {
    size_t needed;
    size_t new_cap;
    char  *p;
    if (extra > SIZE_MAX - sb->len - 1) {
        return -1;
    }
    needed = sb->len + extra + 1;
    if (needed <= sb->cap) {
        return 0;
    }
    new_cap = sb->cap ? sb->cap : 128;
    while (new_cap < needed) {
        if (new_cap > SIZE_MAX / 2) {
            new_cap = needed;
            break;
        }
        new_cap *= 2;
    }
    p = (char *)realloc(sb->data, new_cap);
    if (!p) {
        return -1;
    }
    sb->data = p;
    sb->cap  = new_cap;
    return 0;
}

static int sb_append_mem(StrBuf *sb, const char *mem, size_t n) {
    if (sb_reserve(sb, n) != 0) {
        return -1;
    }
    if (n > 0) {
        memcpy(sb->data + sb->len, mem, n);
        sb->len += n;
    }
    sb->data[sb->len] = '\0';
    return 0;
}

static int sb_append_ch(StrBuf *sb, char c) {
    return sb_append_mem(sb, &c, 1);
}

static int sb_append_str(StrBuf *sb, const char *s) {
    return sb_append_mem(sb, s, strlen(s));
}

static int sb_append_u64(StrBuf *sb, uint64_t v) {
    char tmp[32];
    int  n = sprintf(tmp, "%llu", (unsigned long long)v);
    if (n < 0) {
        return -1;
    }
    return sb_append_mem(sb, tmp, (size_t)n);
}

static char *u_strndup(const char *s, size_t n) {
    char *p = (char *)malloc(n + 1);
    if (!p) {
        return NULL;
    }
    if (n > 0) {
        memcpy(p, s, n);
    }
    p[n] = '\0';
    return p;
}

static int u_tolower_ch(int c) {
    unsigned char uc = (unsigned char)c;
    if (uc >= 'A' && uc <= 'Z') {
        return (int)(uc - 'A' + 'a');
    }
    return (int)uc;
}

static const char *u_basename(const char *path) {
    const char *last = path;
    const char *p;
    for (p = path; *p != '\0'; p++) {
        if (*p == '/' || *p == '\\') {
            last = p + 1;
        }
    }
    return last;
}

static int read_stream_all(FILE *fp, uint8_t **out_buf, size_t *out_len) {
    size_t   cap = 1024;
    size_t   len = 0;
    uint8_t *buf = (uint8_t *)malloc(cap);
    if (!buf) {
        return -1;
    }
    for (;;) {
        size_t avail = cap - len;
        size_t got;
        if (avail < 256) {
            size_t   new_cap = cap * 2;
            uint8_t *tmp;
            if (new_cap < cap) {
                free(buf);
                return -1;
            }
            tmp = (uint8_t *)realloc(buf, new_cap);
            if (!tmp) {
                free(buf);
                return -1;
            }
            buf   = tmp;
            cap   = new_cap;
            avail = cap - len;
        }
        got = fread(buf + len, 1, avail, fp);
        len += got;
        if (got == 0) {
            if (ferror(fp)) {
                free(buf);
                return -1;
            }
            break;
        }
    }
    if (len == cap) {
        uint8_t *tmp = (uint8_t *)realloc(buf, cap + 1);
        if (!tmp) {
            free(buf);
            return -1;
        }
        buf = tmp;
    }
    buf[len] = '\0';
    *out_buf = buf;
    *out_len = len;
    return 0;
}

static int read_file_all(const char *path, uint8_t **out_buf, size_t *out_len) {
    FILE *fp;
    int   rc;
    if (strcmp(path, "-") == 0) {
        return read_stream_all(stdin, out_buf, out_len);
    }
    fp = fopen(path, "rb");
    if (!fp) {
        return -1;
    }
    rc = read_stream_all(fp, out_buf, out_len);
    fclose(fp);
    return rc;
}

static int write_file_all(const char *path, const void *data, size_t len) {
    FILE *fp = fopen(path, "wb");
    if (!fp) {
        return -1;
    }
    if (len > 0 && fwrite(data, 1, len, fp) != len) {
        fclose(fp);
        return -1;
    }
    return (fclose(fp) == 0) ? 0 : -1;
}

typedef struct {
    char  **items;
    size_t  count;
    size_t  cap;
    int    *had_nl;
} LineList;

static void lines_free(LineList *ll) {
    size_t i;
    for (i = 0; i < ll->count; i++) {
        free(ll->items[i]);
    }
    free(ll->items);
    free(ll->had_nl);
    ll->items  = NULL;
    ll->had_nl = NULL;
    ll->count  = 0;
    ll->cap    = 0;
}

static int lines_split(const char *text, size_t len, LineList *ll) {
    size_t pos = 0;
    ll->items  = NULL;
    ll->had_nl = NULL;
    ll->count  = 0;
    ll->cap    = 0;

    while (pos < len) {
        size_t start  = pos;
        int    has_nl = 0;
        size_t line_len;
        char  *copy;
        while (pos < len && text[pos] != '\n') {
            pos++;
        }
        line_len = pos - start;
        if (pos < len && text[pos] == '\n') {
            has_nl = 1;
            pos++;
        }
        if (line_len > 0 && text[start + line_len - 1] == '\r' && has_nl) {
            line_len--;
        }
        if (ll->count == ll->cap) {
            size_t new_cap = ll->cap ? ll->cap * 2 : 32;
            char **ni      = (char **)realloc(ll->items, new_cap * sizeof(char *));
            int   *nh      = (int *)realloc(ll->had_nl, new_cap * sizeof(int));
            if (!ni || !nh) {
                free(ni ? (void *)ni : (void *)ll->items);
                free(nh ? (void *)nh : (void *)ll->had_nl);
                ll->items  = NULL;
                ll->had_nl = NULL;
                return -1;
            }
            ll->items  = ni;
            ll->had_nl = nh;
            ll->cap    = new_cap;
        }
        copy = u_strndup(text + start, line_len);
        if (!copy) {
            lines_free(ll);
            return -1;
        }
        ll->items[ll->count]  = copy;
        ll->had_nl[ll->count] = has_nl;
        ll->count++;
    }
    return 0;
}

/* ============================================================================
 * Minimal Portable Regex Engine (for grep & sed)
 * Supports: ^ $ . * [set] [^set] \escape
 * ============================================================================ */

static int re_ch_eq(char a, char b, int icase) {
    if (icase) {
        return u_tolower_ch(a) == u_tolower_ch(b);
    }
    return a == b;
}

static int re_atom_match(const char *pat, size_t pat_len, size_t *consumed, char ch, int icase) {
    if (pat_len == 0) {
        return 0;
    }
    if (pat[0] == '\\' && pat_len >= 2) {
        *consumed = 2;
        return re_ch_eq(pat[1], ch, icase);
    }
    if (pat[0] == '.') {
        *consumed = 1;
        return 1;
    }
    if (pat[0] == '[') {
        size_t i       = 1;
        int    negated = 0;
        int    matched = 0;
        if (i < pat_len && pat[i] == '^') {
            negated = 1;
            i++;
        }
        while (i < pat_len && !(pat[i] == ']' && i > (size_t)(1 + negated))) {
            if (i + 2 < pat_len && pat[i + 1] == '-' && pat[i + 2] != ']') {
                int lo = icase ? u_tolower_ch(pat[i]) : (unsigned char)pat[i];
                int hi = icase ? u_tolower_ch(pat[i + 2]) : (unsigned char)pat[i + 2];
                int tc = icase ? u_tolower_ch(ch) : (unsigned char)ch;
                if (tc >= lo && tc <= hi) {
                    matched = 1;
                }
                i += 3;
            } else {
                if (re_ch_eq(pat[i], ch, icase)) {
                    matched = 1;
                }
                i++;
            }
        }
        if (i < pat_len && pat[i] == ']') {
            *consumed = i + 1;
            return negated ? !matched : matched;
        }
    }
    *consumed = 1;
    return re_ch_eq(pat[0], ch, icase);
}

static size_t re_atom_len(const char *pat, size_t pat_len) {
    size_t i = 0;
    if (pat_len == 0) {
        return 0;
    }
    if (pat[0] == '\\' && pat_len >= 2) {
        return 2;
    }
    if (pat[0] == '[') {
        int negated = 0;
        i           = 1;
        if (i < pat_len && pat[i] == '^') {
            negated = 1;
            i++;
        }
        while (i < pat_len && !(pat[i] == ']' && i > (size_t)(1 + negated))) {
            i++;
        }
        if (i < pat_len && pat[i] == ']') {
            return i + 1;
        }
    }
    return 1;
}

static int re_match_here(const char *pat, size_t pat_len,
                         const char *text, size_t text_len,
                         int icase, size_t *end_pos) {
    size_t alen;
    size_t consumed = 0;

    if (pat_len == 0) {
        if (end_pos) {
            *end_pos = 0;
        }
        return 1;
    }
    if (pat_len == 1 && pat[0] == '$') {
        if (text_len == 0) {
            if (end_pos) {
                *end_pos = 0;
            }
            return 1;
        }
        return 0;
    }
    alen = re_atom_len(pat, pat_len);
    if (alen < pat_len && pat[alen] == '*') {
        size_t max_k = 0;
        size_t k;
        while (max_k < text_len &&
               re_atom_match(pat, pat_len, &consumed, text[max_k], icase)) {
            max_k++;
        }
        for (k = max_k + 1; k > 0; k--) {
            size_t step = k - 1;
            size_t tail_end = 0;
            if (re_match_here(pat + alen + 1, pat_len - alen - 1,
                              text + step, text_len - step, icase, &tail_end)) {
                if (end_pos) {
                    *end_pos = step + tail_end;
                }
                return 1;
            }
        }
        return 0;
    }
    if (text_len > 0 && re_atom_match(pat, pat_len, &consumed, text[0], icase)) {
        size_t tail_end = 0;
        if (re_match_here(pat + consumed, pat_len - consumed,
                          text + 1, text_len - 1, icase, &tail_end)) {
            if (end_pos) {
                *end_pos = 1 + tail_end;
            }
            return 1;
        }
    }
    return 0;
}

static int re_search(const char *pat, const char *text, size_t text_len,
                     int icase, size_t *match_start, size_t *match_end) {
    size_t pat_len = strlen(pat);
    size_t pos;
    size_t rel_end = 0;

    if (pat_len > 0 && pat[0] == '^') {
        if (re_match_here(pat + 1, pat_len - 1, text, text_len, icase, &rel_end)) {
            if (match_start) {
                *match_start = 0;
            }
            if (match_end) {
                *match_end = rel_end;
            }
            return 1;
        }
        return 0;
    }
    for (pos = 0; pos <= text_len; pos++) {
        if (re_match_here(pat, pat_len, text + pos, text_len - pos, icase, &rel_end)) {
            if (match_start) {
                *match_start = pos;
            }
            if (match_end) {
                *match_end = pos + rel_end;
            }
            return 1;
        }
    }
    return 0;
}

/* ============================================================================
 * 1. grep
 * ============================================================================ */

static int run_grep_buf(const char *pat, const char *text, size_t len,
                        int icase, int invert, int show_line, int count_only,
                        StrBuf *out, size_t *out_matches) {
    LineList ll;
    size_t   i;
    size_t   matches = 0;

    if (lines_split(text, len, &ll) != 0) {
        return -1;
    }
    for (i = 0; i < ll.count; i++) {
        size_t ms = 0, me = 0;
        int    hit = re_search(pat, ll.items[i], strlen(ll.items[i]), icase, &ms, &me);
        if (invert) {
            hit = !hit;
        }
        if (hit) {
            matches++;
            if (!count_only) {
                if (show_line) {
                    if (sb_append_u64(out, (uint64_t)(i + 1)) != 0 ||
                        sb_append_ch(out, ':') != 0) {
                        lines_free(&ll);
                        return -1;
                    }
                }
                if (sb_append_str(out, ll.items[i]) != 0 ||
                    sb_append_ch(out, '\n') != 0) {
                    lines_free(&ll);
                    return -1;
                }
            }
        }
    }
    if (count_only) {
        if (sb_append_u64(out, (uint64_t)matches) != 0 || sb_append_ch(out, '\n') != 0) {
            lines_free(&ll);
            return -1;
        }
    }
    lines_free(&ll);
    if (out_matches) {
        *out_matches = matches;
    }
    return 0;
}

static int cmd_grep(int argc, char **argv) {
    int         icase = 0, invert = 0, show_line = 0, count_only = 0, quiet = 0;
    int         i = 1;
    const char *pat;
    const char *path = "-";
    uint8_t    *data = NULL;
    size_t      len  = 0;
    size_t      matches = 0;
    StrBuf      out;
    int         rc;

    while (i < argc && argv[i][0] == '-' && argv[i][1] != '\0') {
        const char *f = argv[i] + 1;
        while (*f) {
            if (*f == 'i') icase = 1;
            else if (*f == 'v') invert = 1;
            else if (*f == 'n') show_line = 1;
            else if (*f == 'c') count_only = 1;
            else if (*f == 'q') quiet = 1;
            else {
                fprintf(stderr, "grep: unknown option -%c\n", *f);
                return 2;
            }
            f++;
        }
        i++;
    }
    if (i >= argc) {
        fprintf(stderr, "grep: missing pattern\n");
        return 2;
    }
    pat = argv[i++];
    if (i < argc) {
        path = argv[i];
    }
    if (read_file_all(path, &data, &len) != 0) {
        fprintf(stderr, "grep: cannot read %s\n", path);
        return 2;
    }
    sb_init(&out);
    rc = run_grep_buf(pat, (const char *)data, len, icase, invert, show_line, count_only, &out, &matches);
    free(data);
    if (rc != 0) {
        sb_free(&out);
        return 2;
    }
    if (!quiet && out.len > 0) {
        fwrite(out.data, 1, out.len, stdout);
    }
    sb_free(&out);
    return (matches > 0) ? 0 : 1;
}

/* ============================================================================
 * 2. wc
 * ============================================================================ */

static void compute_wc(const uint8_t *buf, size_t len,
                       uint64_t *lines, uint64_t *words, uint64_t *bytes) {
    size_t   i;
    int      in_word = 0;
    uint64_t nl = 0, nw = 0;

    for (i = 0; i < len; i++) {
        unsigned char c = buf[i];
        if (c == '\n') {
            nl++;
        }
        if (c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f') {
            in_word = 0;
        } else if (!in_word) {
            in_word = 1;
            nw++;
        }
    }
    *lines = nl;
    *words = nw;
    *bytes = (uint64_t)len;
}

static int cmd_wc(int argc, char **argv) {
    int         show_l = 0, show_w = 0, show_c = 0;
    int         i = 1;
    const char *path = "-";
    uint8_t    *buf = NULL;
    size_t      len = 0;
    uint64_t    nl = 0, nw = 0, nb = 0;

    while (i < argc && argv[i][0] == '-' && argv[i][1] != '\0') {
        const char *f = argv[i] + 1;
        while (*f) {
            if (*f == 'l') show_l = 1;
            else if (*f == 'w') show_w = 1;
            else if (*f == 'c') show_c = 1;
            else {
                fprintf(stderr, "wc: unknown option -%c\n", *f);
                return 2;
            }
            f++;
        }
        i++;
    }
    if (!show_l && !show_w && !show_c) {
        show_l = show_w = show_c = 1;
    }
    if (i < argc) {
        path = argv[i];
    }
    if (read_file_all(path, &buf, &len) != 0) {
        fprintf(stderr, "wc: cannot read %s\n", path);
        return 1;
    }
    compute_wc(buf, len, &nl, &nw, &nb);
    free(buf);
    if (show_l) printf("%llu ", (unsigned long long)nl);
    if (show_w) printf("%llu ", (unsigned long long)nw);
    if (show_c) printf("%llu", (unsigned long long)nb);
    putchar('\n');
    return 0;
}

/* ============================================================================
 * 3. sort
 * ============================================================================ */

typedef struct {
    const char *text;
    size_t      orig_idx;
} SortEntry;

static int g_sort_numeric = 0;
static int g_sort_reverse = 0;

static int64_t parse_leading_i64(const char *s) {
    int64_t val = 0;
    int     neg = 0;
    while (*s == ' ' || *s == '\t') {
        s++;
    }
    if (*s == '-') {
        neg = 1;
        s++;
    } else if (*s == '+') {
        s++;
    }
    while (*s >= '0' && *s <= '9') {
        val = val * 10 + (int64_t)(*s - '0');
        s++;
    }
    return neg ? -val : val;
}

static int sort_cmp(const void *pa, const void *pb) {
    const SortEntry *a = (const SortEntry *)pa;
    const SortEntry *b = (const SortEntry *)pb;
    int              c;
    if (g_sort_numeric) {
        int64_t va = parse_leading_i64(a->text);
        int64_t vb = parse_leading_i64(b->text);
        c = (va < vb) ? -1 : ((va > vb) ? 1 : strcmp(a->text, b->text));
    } else {
        c = strcmp(a->text, b->text);
    }
    if (c == 0) {
        c = (a->orig_idx < b->orig_idx) ? -1 : (a->orig_idx > b->orig_idx ? 1 : 0);
    } else if (g_sort_reverse) {
        c = -c;
    }
    return c;
}

static int run_sort_buf(const char *text, size_t len,
                        int reverse, int numeric, int unique, StrBuf *out) {
    LineList   ll;
    SortEntry *arr;
    size_t     i;

    if (lines_split(text, len, &ll) != 0) {
        return -1;
    }
    if (ll.count == 0) {
        lines_free(&ll);
        return 0;
    }
    arr = (SortEntry *)malloc(ll.count * sizeof(SortEntry));
    if (!arr) {
        lines_free(&ll);
        return -1;
    }
    for (i = 0; i < ll.count; i++) {
        arr[i].text     = ll.items[i];
        arr[i].orig_idx = i;
    }
    g_sort_numeric = numeric;
    g_sort_reverse = reverse;
    qsort(arr, ll.count, sizeof(SortEntry), sort_cmp);

    for (i = 0; i < ll.count; i++) {
        if (unique && i > 0 && strcmp(arr[i].text, arr[i - 1].text) == 0) {
            continue;
        }
        if (sb_append_str(out, arr[i].text) != 0 || sb_append_ch(out, '\n') != 0) {
            free(arr);
            lines_free(&ll);
            return -1;
        }
    }
    free(arr);
    lines_free(&ll);
    return 0;
}

static int cmd_sort(int argc, char **argv) {
    int         reverse = 0, numeric = 0, unique = 0;
    int         i = 1;
    const char *path = "-";
    uint8_t    *buf = NULL;
    size_t      len = 0;
    StrBuf      out;
    int         rc;

    while (i < argc && argv[i][0] == '-' && argv[i][1] != '\0') {
        const char *f = argv[i] + 1;
        while (*f) {
            if (*f == 'r') reverse = 1;
            else if (*f == 'n') numeric = 1;
            else if (*f == 'u') unique = 1;
            else {
                fprintf(stderr, "sort: unknown option -%c\n", *f);
                return 2;
            }
            f++;
        }
        i++;
    }
    if (i < argc) {
        path = argv[i];
    }
    if (read_file_all(path, &buf, &len) != 0) {
        fprintf(stderr, "sort: cannot read %s\n", path);
        return 1;
    }
    sb_init(&out);
    rc = run_sort_buf((const char *)buf, len, reverse, numeric, unique, &out);
    free(buf);
    if (rc == 0 && out.len > 0) {
        fwrite(out.data, 1, out.len, stdout);
    }
    sb_free(&out);
    return (rc == 0) ? 0 : 1;
}

/* ============================================================================
 * 4. uniq
 * ============================================================================ */

static int run_uniq_buf(const char *text, size_t len,
                        int count_mode, int only_dup, int only_uniq, StrBuf *out) {
    LineList ll;
    size_t   i = 0;

    if (lines_split(text, len, &ll) != 0) {
        return -1;
    }
    while (i < ll.count) {
        size_t j = i + 1;
        size_t run;
        while (j < ll.count && strcmp(ll.items[j], ll.items[i]) == 0) {
            j++;
        }
        run = j - i;
        if ((!only_dup || run > 1) && (!only_uniq || run == 1)) {
            if (count_mode) {
                if (sb_append_u64(out, (uint64_t)run) != 0 || sb_append_ch(out, ' ') != 0) {
                    lines_free(&ll);
                    return -1;
                }
            }
            if (sb_append_str(out, ll.items[i]) != 0 || sb_append_ch(out, '\n') != 0) {
                lines_free(&ll);
                return -1;
            }
        }
        i = j;
    }
    lines_free(&ll);
    return 0;
}

static int cmd_uniq(int argc, char **argv) {
    int         count_mode = 0, only_dup = 0, only_uniq = 0;
    int         i = 1;
    const char *path = "-";
    uint8_t    *buf = NULL;
    size_t      len = 0;
    StrBuf      out;
    int         rc;

    while (i < argc && argv[i][0] == '-' && argv[i][1] != '\0') {
        const char *f = argv[i] + 1;
        while (*f) {
            if (*f == 'c') count_mode = 1;
            else if (*f == 'd') only_dup = 1;
            else if (*f == 'u') only_uniq = 1;
            else {
                fprintf(stderr, "uniq: unknown option -%c\n", *f);
                return 2;
            }
            f++;
        }
        i++;
    }
    if (i < argc) {
        path = argv[i];
    }
    if (read_file_all(path, &buf, &len) != 0) {
        fprintf(stderr, "uniq: cannot read %s\n", path);
        return 1;
    }
    sb_init(&out);
    rc = run_uniq_buf((const char *)buf, len, count_mode, only_dup, only_uniq, &out);
    free(buf);
    if (rc == 0 && out.len > 0) {
        fwrite(out.data, 1, out.len, stdout);
    }
    sb_free(&out);
    return (rc == 0) ? 0 : 1;
}

/* ============================================================================
 * 5. cut
 * ============================================================================ */

static int field_selected(const char *spec, size_t idx_1based) {
    const char *p = spec;
    while (*p) {
        size_t lo = 0, hi = 0;
        int    has_lo = 0, has_hi = 0;
        while (*p == ' ' || *p == ',') {
            p++;
        }
        if (*p == '\0') {
            break;
        }
        while (*p >= '0' && *p <= '9') {
            has_lo = 1;
            lo     = lo * 10 + (size_t)(*p - '0');
            p++;
        }
        if (*p == '-') {
            p++;
            while (*p >= '0' && *p <= '9') {
                has_hi = 1;
                hi     = hi * 10 + (size_t)(*p - '0');
                p++;
            }
            if (!has_lo) lo = 1;
            if (!has_hi) hi = SIZE_MAX;
            if (idx_1based >= lo && idx_1based <= hi) {
                return 1;
            }
        } else if (has_lo && idx_1based == lo) {
            return 1;
        }
        while (*p && *p != ',') {
            p++;
        }
    }
    return 0;
}

static int run_cut_buf(const char *text, size_t len, char delim,
                       const char *field_spec, const char *char_spec, StrBuf *out) {
    LineList ll;
    size_t   i;

    if (lines_split(text, len, &ll) != 0) {
        return -1;
    }
    for (i = 0; i < ll.count; i++) {
        const char *line = ll.items[i];
        size_t      llen = strlen(line);
        if (char_spec) {
            size_t c;
            for (c = 0; c < llen; c++) {
                if (field_selected(char_spec, c + 1)) {
                    if (sb_append_ch(out, line[c]) != 0) {
                        lines_free(&ll);
                        return -1;
                    }
                }
            }
        } else {
            size_t pos   = 0;
            size_t field = 1;
            int    emitted = 0;
            for (;;) {
                size_t start = pos;
                while (pos < llen && line[pos] != delim) {
                    pos++;
                }
                if (field_selected(field_spec, field)) {
                    if (emitted && sb_append_ch(out, delim) != 0) {
                        lines_free(&ll);
                        return -1;
                    }
                    if (sb_append_mem(out, line + start, pos - start) != 0) {
                        lines_free(&ll);
                        return -1;
                    }
                    emitted = 1;
                }
                if (pos >= llen) {
                    break;
                }
                pos++;
                field++;
            }
        }
        if (sb_append_ch(out, '\n') != 0) {
            lines_free(&ll);
            return -1;
        }
    }
    lines_free(&ll);
    return 0;
}

static int cmd_cut(int argc, char **argv) {
    char        delim      = '\t';
    const char *field_spec = NULL;
    const char *char_spec  = NULL;
    const char *path       = "-";
    int         i          = 1;
    uint8_t    *buf        = NULL;
    size_t      len        = 0;
    StrBuf      out;
    int         rc;

    while (i < argc && argv[i][0] == '-' && argv[i][1] != '\0') {
        if (strcmp(argv[i], "-d") == 0 && i + 1 < argc) {
            delim = argv[++i][0];
        } else if (strcmp(argv[i], "-f") == 0 && i + 1 < argc) {
            field_spec = argv[++i];
        } else if (strcmp(argv[i], "-c") == 0 && i + 1 < argc) {
            char_spec = argv[++i];
        } else {
            fprintf(stderr, "cut: invalid option %s\n", argv[i]);
            return 2;
        }
        i++;
    }
    if (!field_spec && !char_spec) {
        fprintf(stderr, "cut: requires -f or -c\n");
        return 2;
    }
    if (i < argc) {
        path = argv[i];
    }
    if (read_file_all(path, &buf, &len) != 0) {
        fprintf(stderr, "cut: cannot read %s\n", path);
        return 1;
    }
    sb_init(&out);
    rc = run_cut_buf((const char *)buf, len, delim, field_spec, char_spec, &out);
    free(buf);
    if (rc == 0 && out.len > 0) {
        fwrite(out.data, 1, out.len, stdout);
    }
    sb_free(&out);
    return (rc == 0) ? 0 : 1;
}

/* ============================================================================
 * 6. tr
 * ============================================================================ */

static int tr_expand_set(const char *spec, StrBuf *out) {
    size_t i = 0;
    size_t n = strlen(spec);
    while (i < n) {
        char c;
        if (spec[i] == '\\' && i + 1 < n) {
            i++;
            if (spec[i] == 'n') c = '\n';
            else if (spec[i] == 't') c = '\t';
            else if (spec[i] == 'r') c = '\r';
            else c = spec[i];
            i++;
        } else {
            c = spec[i++];
        }
        if (i + 1 < n && spec[i] == '-') {
            char end_c = spec[i + 1];
            unsigned char u;
            unsigned char u_start = (unsigned char)c;
            unsigned char u_end   = (unsigned char)end_c;
            i += 2;
            if (u_start <= u_end) {
                for (u = u_start; u <= u_end; u++) {
                    if (sb_append_ch(out, (char)u) != 0) {
                        return -1;
                    }
                    if (u == 255) {
                        break;
                    }
                }
            }
        } else if (sb_append_ch(out, c) != 0) {
            return -1;
        }
    }
    return 0;
}

static int run_tr_buf(const char *text, size_t len,
                      const char *set1_spec, const char *set2_spec,
                      int del_mode, int squeeze_mode, StrBuf *out) {
    StrBuf        s1, s2;
    unsigned char map[256];
    unsigned char in_s1[256];
    unsigned char in_sq[256];
    size_t        i;
    int           prev_valid = 0;
    unsigned char prev_ch    = 0;

    sb_init(&s1);
    sb_init(&s2);
    if (tr_expand_set(set1_spec, &s1) != 0) {
        sb_free(&s1);
        return -1;
    }
    if (!del_mode && set2_spec && tr_expand_set(set2_spec, &s2) != 0) {
        sb_free(&s1);
        sb_free(&s2);
        return -1;
    }
    for (i = 0; i < 256; i++) {
        map[i]   = (unsigned char)i;
        in_s1[i] = 0;
        in_sq[i] = 0;
    }
    for (i = 0; i < s1.len; i++) {
        unsigned char c1 = (unsigned char)s1.data[i];
        in_s1[c1] = 1;
        if (!del_mode && s2.len > 0) {
            size_t idx2 = (i < s2.len) ? i : (s2.len - 1);
            map[c1]     = (unsigned char)s2.data[idx2];
            in_sq[map[c1]] = 1;
        } else {
            in_sq[c1] = 1;
        }
    }
    if (squeeze_mode && s2.len > 0) {
        for (i = 0; i < s2.len; i++) {
            in_sq[(unsigned char)s2.data[i]] = 1;
        }
    }
    for (i = 0; i < len; i++) {
        unsigned char c = (unsigned char)text[i];
        if (del_mode && in_s1[c]) {
            continue;
        }
        c = map[c];
        if (squeeze_mode && prev_valid && c == prev_ch && in_sq[c]) {
            continue;
        }
        if (sb_append_ch(out, (char)c) != 0) {
            sb_free(&s1);
            sb_free(&s2);
            return -1;
        }
        prev_ch    = c;
        prev_valid = 1;
    }
    sb_free(&s1);
    sb_free(&s2);
    return 0;
}

static int cmd_tr(int argc, char **argv) {
    int         del_mode = 0, squeeze_mode = 0;
    int         i = 1;
    const char *s1;
    const char *s2 = NULL;
    uint8_t    *buf = NULL;
    size_t      len = 0;
    StrBuf      out;
    int         rc;

    while (i < argc && argv[i][0] == '-' && argv[i][1] != '\0') {
        const char *f = argv[i] + 1;
        while (*f) {
            if (*f == 'd') del_mode = 1;
            else if (*f == 's') squeeze_mode = 1;
            else {
                fprintf(stderr, "tr: unknown option -%c\n", *f);
                return 2;
            }
            f++;
        }
        i++;
    }
    if (i >= argc) {
        fprintf(stderr, "tr: missing SET1\n");
        return 2;
    }
    s1 = argv[i++];
    if (!del_mode && i < argc) {
        s2 = argv[i++];
    }
    if (read_stream_all(stdin, &buf, &len) != 0) {
        return 1;
    }
    sb_init(&out);
    rc = run_tr_buf((const char *)buf, len, s1, s2, del_mode, squeeze_mode, &out);
    free(buf);
    if (rc == 0 && out.len > 0) {
        fwrite(out.data, 1, out.len, stdout);
    }
    sb_free(&out);
    return (rc == 0) ? 0 : 1;
}

/* ============================================================================
 * 7. sha256sum (FIPS 180-4)
 * ============================================================================ */

static const uint32_t SHA256_K[64] = {
    0x428a2f98u, 0x71374491u, 0xb5c0fbcfu, 0xe9b5dba5u,
    0x3956c25bu, 0x59f111f1u, 0x923f82a4u, 0xab1c5ed5u,
    0xd807aa98u, 0x12835b01u, 0x243185beu, 0x550c7dc3u,
    0x72be5d74u, 0x80deb1feu, 0x9bdc06a7u, 0xc19bf174u,
    0xe49b69c1u, 0xefbe4786u, 0x0fc19dc6u, 0x240ca1ccu,
    0x2de92c6fu, 0x4a7484aau, 0x5cb0a9dcu, 0x76f988dau,
    0x983e5152u, 0xa831c66du, 0xb00327c8u, 0xbf597fc7u,
    0xc6e00bf3u, 0xd5a79147u, 0x06ca6351u, 0x14292967u,
    0x27b70a85u, 0x2e1b2138u, 0x4d2c6dfcu, 0x53380d13u,
    0x650a7354u, 0x766a0abbu, 0x81c2c92eu, 0x92722c85u,
    0xa2bfe8a1u, 0xa81a664bu, 0xc24b8b70u, 0xc76c51a3u,
    0xd192e819u, 0xd6990624u, 0xf40e3585u, 0x106aa070u,
    0x19a4c116u, 0x1e376c08u, 0x2748774cu, 0x34b0bcb5u,
    0x391c0cb3u, 0x4ed8aa4au, 0x5b9cca4fu, 0x682e6ff3u,
    0x748f82eeu, 0x78a5636fu, 0x84c87814u, 0x8cc70208u,
    0x90befffau, 0xa4506cebu, 0xbef9a3f7u, 0xc67178f2u
};

static uint32_t rotr32(uint32_t x, uint32_t n) {
    return (x >> n) | (x << (32u - n));
}

typedef struct {
    uint32_t h[8];
    uint64_t bitlen;
    uint8_t  block[64];
    size_t   block_len;
} Sha256Ctx;

static void sha256_compress(Sha256Ctx *ctx, const uint8_t blk[64]) {
    uint32_t w[64];
    uint32_t a, b, c, d, e, f, g, h;
    size_t   i;

    for (i = 0; i < 16; i++) {
        w[i] = ((uint32_t)blk[i * 4] << 24) |
               ((uint32_t)blk[i * 4 + 1] << 16) |
               ((uint32_t)blk[i * 4 + 2] << 8) |
               ((uint32_t)blk[i * 4 + 3]);
    }
    for (i = 16; i < 64; i++) {
        uint32_t s0 = rotr32(w[i - 15], 7) ^ rotr32(w[i - 15], 18) ^ (w[i - 15] >> 3);
        uint32_t s1 = rotr32(w[i - 2], 17) ^ rotr32(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16] + s0 + w[i - 7] + s1;
    }
    a = ctx->h[0]; b = ctx->h[1]; c = ctx->h[2]; d = ctx->h[3];
    e = ctx->h[4]; f = ctx->h[5]; g = ctx->h[6]; h = ctx->h[7];
    for (i = 0; i < 64; i++) {
        uint32_t S1    = rotr32(e, 6) ^ rotr32(e, 11) ^ rotr32(e, 25);
        uint32_t ch    = (e & f) ^ ((~e) & g);
        uint32_t temp1 = h + S1 + ch + SHA256_K[i] + w[i];
        uint32_t S0    = rotr32(a, 2) ^ rotr32(a, 13) ^ rotr32(a, 22);
        uint32_t maj   = (a & b) ^ (a & c) ^ (b & c);
        uint32_t temp2 = S0 + maj;
        h = g; g = f; f = e; e = d + temp1;
        d = c; c = b; b = a; a = temp1 + temp2;
    }
    ctx->h[0] += a; ctx->h[1] += b; ctx->h[2] += c; ctx->h[3] += d;
    ctx->h[4] += e; ctx->h[5] += f; ctx->h[6] += g; ctx->h[7] += h;
}

static void sha256_init(Sha256Ctx *ctx) {
    ctx->h[0] = 0x6a09e667u; ctx->h[1] = 0xbb67ae85u;
    ctx->h[2] = 0x3c6ef372u; ctx->h[3] = 0xa54ff53au;
    ctx->h[4] = 0x510e527fu; ctx->h[5] = 0x9b05688cu;
    ctx->h[6] = 0x1f83d9abu; ctx->h[7] = 0x5be0cd19u;
    ctx->bitlen    = 0;
    ctx->block_len = 0;
}

static void sha256_update(Sha256Ctx *ctx, const uint8_t *data, size_t len) {
    size_t i;
    for (i = 0; i < len; i++) {
        ctx->block[ctx->block_len++] = data[i];
        if (ctx->block_len == 64) {
            sha256_compress(ctx, ctx->block);
            ctx->bitlen += 512;
            ctx->block_len = 0;
        }
    }
}

static void sha256_final(Sha256Ctx *ctx, uint8_t out[32]) {
    size_t   i;
    uint64_t total_bits = ctx->bitlen + (uint64_t)ctx->block_len * 8ULL;

    ctx->block[ctx->block_len++] = 0x80;
    if (ctx->block_len > 56) {
        while (ctx->block_len < 64) {
            ctx->block[ctx->block_len++] = 0;
        }
        sha256_compress(ctx, ctx->block);
        ctx->block_len = 0;
    }
    while (ctx->block_len < 56) {
        ctx->block[ctx->block_len++] = 0;
    }
    for (i = 0; i < 8; i++) {
        ctx->block[56 + i] = (uint8_t)(total_bits >> (56 - i * 8));
    }
    sha256_compress(ctx, ctx->block);
    for (i = 0; i < 8; i++) {
        out[i * 4]     = (uint8_t)(ctx->h[i] >> 24);
        out[i * 4 + 1] = (uint8_t)(ctx->h[i] >> 16);
        out[i * 4 + 2] = (uint8_t)(ctx->h[i] >> 8);
        out[i * 4 + 3] = (uint8_t)(ctx->h[i]);
    }
}

static void sha256_hex(const uint8_t *data, size_t len, char hex[65]) {
    static const char H[] = "0123456789abcdef";
    Sha256Ctx ctx;
    uint8_t   digest[32];
    size_t    i;
    sha256_init(&ctx);
    sha256_update(&ctx, data, len);
    sha256_final(&ctx, digest);
    for (i = 0; i < 32; i++) {
        hex[i * 2]     = H[(digest[i] >> 4) & 0x0f];
        hex[i * 2 + 1] = H[digest[i] & 0x0f];
    }
    hex[64] = '\0';
}

static int cmd_sha256sum(int argc, char **argv) {
    int i;
    if (argc < 2) {
        uint8_t *buf = NULL;
        size_t   len = 0;
        char     hex[65];
        if (read_stream_all(stdin, &buf, &len) != 0) {
            return 1;
        }
        sha256_hex(buf, len, hex);
        free(buf);
        printf("%s  -\n", hex);
        return 0;
    }
    for (i = 1; i < argc; i++) {
        uint8_t *buf = NULL;
        size_t   len = 0;
        char     hex[65];
        if (read_file_all(argv[i], &buf, &len) != 0) {
            fprintf(stderr, "sha256sum: cannot read %s\n", argv[i]);
            return 1;
        }
        sha256_hex(buf, len, hex);
        free(buf);
        printf("%s  %s\n", hex, argv[i]);
    }
    return 0;
}

/* ============================================================================
 * 8. tar (POSIX USTAR create / list / extract)
 * ============================================================================ */

static int tar_is_safe_path(const char *path) {
    const char *p = path;
    if (!path || path[0] == '\0' || path[0] == '/' || path[0] == '\\') {
        return 0;
    }
    while (*p) {
        if (p[0] == '.' && p[1] == '.' &&
            (p[2] == '\0' || p[2] == '/' || p[2] == '\\')) {
            return 0;
        }
        while (*p && *p != '/' && *p != '\\') {
            p++;
        }
        while (*p == '/' || *p == '\\') {
            p++;
        }
    }
    return 1;
}

static uint64_t tar_parse_octal(const uint8_t *field, size_t n) {
    uint64_t val = 0;
    size_t   i;
    for (i = 0; i < n; i++) {
        unsigned char c = field[i];
        if (c == 0 || c == ' ') {
            if (val > 0 || c == 0) {
                break;
            }
            continue;
        }
        if (c < '0' || c > '7') {
            return 0;
        }
        val = (val << 3) | (uint64_t)(c - '0');
    }
    return val;
}

static int tar_header_checksum_ok(const uint8_t hdr[512]) {
    uint32_t expected = (uint32_t)tar_parse_octal(hdr + 148, 8);
    uint32_t sum      = 0;
    size_t   i;
    for (i = 0; i < 512; i++) {
        uint8_t b = (i >= 148 && i < 156) ? (uint8_t)' ' : hdr[i];
        sum += b;
    }
    return sum == expected;
}

static int tar_build_header(uint8_t hdr[512], const char *name, size_t size) {
    uint32_t sum = 0;
    size_t   nlen = strlen(name);
    size_t   i;

    memset(hdr, 0, 512);
    if (nlen <= 100) {
        memcpy(hdr, name, nlen);
    } else {
        const char *slash = NULL;
        size_t      idx;
        for (idx = 0; idx < nlen; idx++) {
            if (name[idx] == '/' && idx <= 155 && (nlen - idx - 1) <= 100) {
                slash = name + idx;
            }
        }
        if (!slash) {
            return -1;
        }
        memcpy(hdr + 345, name, (size_t)(slash - name));
        memcpy(hdr, slash + 1, strlen(slash + 1));
    }
    memcpy(hdr + 100, "0000644", 7);
    memcpy(hdr + 108, "0000000", 7);
    memcpy(hdr + 116, "0000000", 7);
    sprintf((char *)(hdr + 124), "%011lo", (unsigned long)size);
    memcpy(hdr + 136, "00000000000", 11);
    memset(hdr + 148, ' ', 8);
    hdr[156] = '0';
    memcpy(hdr + 257, "ustar", 5);
    hdr[262] = '\0';
    hdr[263] = '0';
    hdr[264] = '0';
    memcpy(hdr + 265, "root", 4);
    memcpy(hdr + 297, "root", 4);
    memcpy(hdr + 329, "0000000", 7);
    memcpy(hdr + 337, "0000000", 7);

    for (i = 0; i < 512; i++) {
        sum += hdr[i];
    }
    sprintf((char *)(hdr + 148), "%06o", (unsigned int)sum);
    hdr[154] = '\0';
    hdr[155] = ' ';
    return 0;
}

static void tar_extract_name(const uint8_t hdr[512], char out[257]) {
    char name[101];
    char prefix[156];
    memcpy(name, hdr, 100);
    name[100] = '\0';
    memcpy(prefix, hdr + 345, 155);
    prefix[155] = '\0';
    if (prefix[0] != '\0') {
        sprintf(out, "%s/%s", prefix, name);
    } else {
        strcpy(out, name);
    }
}

static int tar_is_zero_block(const uint8_t blk[512]) {
    size_t i;
    for (i = 0; i < 512; i++) {
        if (blk[i] != 0) {
            return 0;
        }
    }
    return 1;
}

static int tar_create(const char *archive_path, int nfiles,
                      const char **disk_paths, const char **entry_names) {
    FILE   *fp = fopen(archive_path, "wb");
    uint8_t zero[512];
    int     i;

    if (!fp) {
        return -1;
    }
    memset(zero, 0, sizeof(zero));
    for (i = 0; i < nfiles; i++) {
        uint8_t *data = NULL;
        size_t   len  = 0;
        uint8_t  hdr[512];
        size_t   pad;
        if (read_file_all(disk_paths[i], &data, &len) != 0) {
            fclose(fp);
            return -1;
        }
        if (tar_build_header(hdr, entry_names[i], len) != 0) {
            free(data);
            fclose(fp);
            return -1;
        }
        if (fwrite(hdr, 1, 512, fp) != 512 ||
            (len > 0 && fwrite(data, 1, len, fp) != len)) {
            free(data);
            fclose(fp);
            return -1;
        }
        free(data);
        pad = (512 - (len % 512)) % 512;
        if (pad > 0 && fwrite(zero, 1, pad, fp) != pad) {
            fclose(fp);
            return -1;
        }
    }
    if (fwrite(zero, 1, 512, fp) != 512 || fwrite(zero, 1, 512, fp) != 512) {
        fclose(fp);
        return -1;
    }
    return (fclose(fp) == 0) ? 0 : -1;
}

static int tar_list(const char *archive_path, StrBuf *out) {
    uint8_t *buf = NULL;
    size_t   len = 0;
    size_t   off = 0;

    if (read_file_all(archive_path, &buf, &len) != 0) {
        return -1;
    }
    while (off + 512 <= len) {
        const uint8_t *hdr = buf + off;
        char           name[257];
        uint64_t       fsize;
        uint64_t       blocks;
        if (tar_is_zero_block(hdr)) {
            break;
        }
        if (memcmp(hdr + 257, "ustar", 5) != 0 || !tar_header_checksum_ok(hdr)) {
            free(buf);
            return -1;
        }
        tar_extract_name(hdr, name);
        fsize  = tar_parse_octal(hdr + 124, 12);
        blocks = (fsize + 511ULL) / 512ULL;
        if (sb_append_str(out, name) != 0 || sb_append_ch(out, '\n') != 0) {
            free(buf);
            return -1;
        }
        if (blocks > (len - off - 512) / 512ULL) {
            free(buf);
            return -1;
        }
        off += 512 + (size_t)(blocks * 512ULL);
    }
    free(buf);
    return 0;
}

static int tar_extract(const char *archive_path, const char *dest_dir) {
    uint8_t *buf = NULL;
    size_t   len = 0;
    size_t   off = 0;

    if (read_file_all(archive_path, &buf, &len) != 0) {
        return -1;
    }
    while (off + 512 <= len) {
        const uint8_t *hdr = buf + off;
        char           name[257];
        char           target[512];
        uint64_t       fsize;
        uint64_t       blocks;
        if (tar_is_zero_block(hdr)) {
            break;
        }
        if (memcmp(hdr + 257, "ustar", 5) != 0 || !tar_header_checksum_ok(hdr)) {
            free(buf);
            return -1;
        }
        tar_extract_name(hdr, name);
        if (!tar_is_safe_path(name)) {
            free(buf);
            return -1;
        }
        fsize  = tar_parse_octal(hdr + 124, 12);
        blocks = (fsize + 511ULL) / 512ULL;
        if (blocks > (len - off - 512) / 512ULL) {
            free(buf);
            return -1;
        }
        if (hdr[156] == '0' || hdr[156] == '\0') {
            if (dest_dir && dest_dir[0] != '\0') {
                size_t dlen = strlen(dest_dir);
                size_t nlen = strlen(name);
                if (dlen + nlen + 2 >= sizeof(target)) {
                    free(buf);
                    return -1;
                }
                memcpy(target, dest_dir, dlen);
                target[dlen] = '/';
                memcpy(target + dlen + 1, name, nlen + 1);
            } else {
                strcpy(target, name);
            }
            if (write_file_all(target, buf + off + 512, (size_t)fsize) != 0) {
                free(buf);
                return -1;
            }
        }
        off += 512 + (size_t)(blocks * 512ULL);
    }
    free(buf);
    return 0;
}

static int cmd_tar(int argc, char **argv) {
    int         mode = 0; /* 'c', 't', 'x' */
    const char *archive = NULL;
    const char *dest_dir = NULL;
    int         i = 1;

    if (i < argc) {
        const char *m = argv[i++];
        if (m[0] == '-') m++;
        while (*m) {
            if (*m == 'c' || *m == 't' || *m == 'x') mode = *m;
            else if (*m == 'f' && i < argc) archive = argv[i++];
            else {
                fprintf(stderr, "tar: unsupported flag %c\n", *m);
                return 2;
            }
            m++;
        }
    }
    if (!mode || !archive) {
        fprintf(stderr, "tar: usage: tar -c|-t|-x -f <archive> [files...]\n");
        return 2;
    }
    if (mode == 'c') {
        int          nfiles = argc - i;
        const char **paths;
        int          k;
        int          rc;
        if (nfiles <= 0) {
            fprintf(stderr, "tar: no input files\n");
            return 2;
        }
        paths = (const char **)malloc((size_t)nfiles * sizeof(const char *));
        if (!paths) return 1;
        for (k = 0; k < nfiles; k++) paths[k] = argv[i + k];
        rc = tar_create(archive, nfiles, paths, paths);
        free(paths);
        return (rc == 0) ? 0 : 1;
    }
    if (mode == 't') {
        StrBuf out;
        int    rc;
        sb_init(&out);
        rc = tar_list(archive, &out);
        if (rc == 0 && out.len > 0) fwrite(out.data, 1, out.len, stdout);
        sb_free(&out);
        return (rc == 0) ? 0 : 1;
    }
    if (i + 1 < argc && strcmp(argv[i], "-C") == 0) {
        dest_dir = argv[i + 1];
    }
    return (tar_extract(archive, dest_dir) == 0) ? 0 : 1;
}

/* ============================================================================
 * 9. expr (recursive-descent integer/string evaluator)
 * ============================================================================ */

typedef struct {
    int     is_int;
    int64_t ival;
    char    sval[128];
} ExprVal;

typedef struct {
    int          argc;
    const char **argv;
    int          pos;
    int          err;
} ExprParser;

static int expr_is_int(const char *s, int64_t *out) {
    size_t  i = 0;
    int     neg = 0;
    int64_t v = 0;
    if (!s || s[0] == '\0') return 0;
    if (s[0] == '-') {
        neg = 1;
        i   = 1;
    } else if (s[0] == '+') {
        i = 1;
    }
    if (s[i] == '\0') return 0;
    for (; s[i] != '\0'; i++) {
        if (s[i] < '0' || s[i] > '9') return 0;
        v = v * 10 + (int64_t)(s[i] - '0');
    }
    *out = neg ? -v : v;
    return 1;
}

static int expr_truthy(const ExprVal *v) {
    if (v->is_int) return v->ival != 0;
    return v->sval[0] != '\0' && strcmp(v->sval, "0") != 0;
}

static void expr_set_int(ExprVal *v, int64_t x) {
    v->is_int = 1;
    v->ival   = x;
    sprintf(v->sval, "%lld", (long long)x);
}

static ExprVal expr_parse_or(ExprParser *p);

static ExprVal expr_parse_primary(ExprParser *p) {
    ExprVal     v;
    const char *tok;
    memset(&v, 0, sizeof(v));
    if (p->pos >= p->argc) {
        p->err = 1;
        return v;
    }
    tok = p->argv[p->pos++];
    if (strcmp(tok, "(") == 0) {
        v = expr_parse_or(p);
        if (p->pos >= p->argc || strcmp(p->argv[p->pos], ")") != 0) {
            p->err = 1;
            return v;
        }
        p->pos++;
        return v;
    }
    if (strcmp(tok, "length") == 0) {
        ExprVal arg = expr_parse_primary(p);
        expr_set_int(&v, (int64_t)strlen(arg.sval));
        return v;
    }
    if (expr_is_int(tok, &v.ival)) {
        v.is_int = 1;
    }
    strncpy(v.sval, tok, sizeof(v.sval) - 1);
    return v;
}

static ExprVal expr_parse_mul(ExprParser *p) {
    ExprVal lhs = expr_parse_primary(p);
    while (!p->err && p->pos < p->argc) {
        const char *op = p->argv[p->pos];
        ExprVal     rhs;
        if (strcmp(op, "*") != 0 && strcmp(op, "/") != 0 && strcmp(op, "%") != 0) {
            break;
        }
        p->pos++;
        rhs = expr_parse_primary(p);
        if (!lhs.is_int || !rhs.is_int) {
            p->err = 1;
            return lhs;
        }
        if (op[0] == '*') {
            expr_set_int(&lhs, lhs.ival * rhs.ival);
        } else {
            if (rhs.ival == 0) {
                p->err = 1;
                return lhs;
            }
            expr_set_int(&lhs, (op[0] == '/') ? (lhs.ival / rhs.ival) : (lhs.ival % rhs.ival));
        }
    }
    return lhs;
}

static ExprVal expr_parse_add(ExprParser *p) {
    ExprVal lhs = expr_parse_mul(p);
    while (!p->err && p->pos < p->argc) {
        const char *op = p->argv[p->pos];
        ExprVal     rhs;
        if (strcmp(op, "+") != 0 && strcmp(op, "-") != 0) {
            break;
        }
        p->pos++;
        rhs = expr_parse_mul(p);
        if (!lhs.is_int || !rhs.is_int) {
            p->err = 1;
            return lhs;
        }
        expr_set_int(&lhs, (op[0] == '+') ? (lhs.ival + rhs.ival) : (lhs.ival - rhs.ival));
    }
    return lhs;
}

static ExprVal expr_parse_rel(ExprParser *p) {
    ExprVal lhs = expr_parse_add(p);
    while (!p->err && p->pos < p->argc) {
        const char *op = p->argv[p->pos];
        ExprVal     rhs;
        int         cmp;
        int         res;
        if (strcmp(op, "=") != 0 && strcmp(op, "!=") != 0 &&
            strcmp(op, "<") != 0 && strcmp(op, "<=") != 0 &&
            strcmp(op, ">") != 0 && strcmp(op, ">=") != 0) {
            break;
        }
        p->pos++;
        rhs = expr_parse_add(p);
        if (lhs.is_int && rhs.is_int) {
            cmp = (lhs.ival < rhs.ival) ? -1 : ((lhs.ival > rhs.ival) ? 1 : 0);
        } else {
            cmp = strcmp(lhs.sval, rhs.sval);
        }
        if (strcmp(op, "=") == 0) res = (cmp == 0);
        else if (strcmp(op, "!=") == 0) res = (cmp != 0);
        else if (strcmp(op, "<") == 0) res = (cmp < 0);
        else if (strcmp(op, "<=") == 0) res = (cmp <= 0);
        else if (strcmp(op, ">") == 0) res = (cmp > 0);
        else res = (cmp >= 0);
        expr_set_int(&lhs, res);
    }
    return lhs;
}

static ExprVal expr_parse_and(ExprParser *p) {
    ExprVal lhs = expr_parse_rel(p);
    while (!p->err && p->pos < p->argc && strcmp(p->argv[p->pos], "&") == 0) {
        ExprVal rhs;
        p->pos++;
        rhs = expr_parse_rel(p);
        if (!expr_truthy(&lhs) || !expr_truthy(&rhs)) {
            expr_set_int(&lhs, 0);
        }
    }
    return lhs;
}

static ExprVal expr_parse_or(ExprParser *p) {
    ExprVal lhs = expr_parse_and(p);
    while (!p->err && p->pos < p->argc && strcmp(p->argv[p->pos], "|") == 0) {
        ExprVal rhs;
        p->pos++;
        rhs = expr_parse_and(p);
        if (!expr_truthy(&lhs)) {
            lhs = rhs;
        }
    }
    return lhs;
}

static int run_expr_eval(int argc, const char **argv, StrBuf *out, int *truthy) {
    ExprParser p;
    ExprVal    res;
    p.argc = argc;
    p.argv = argv;
    p.pos  = 0;
    p.err  = 0;
    res    = expr_parse_or(&p);
    if (p.err || p.pos != p.argc) {
        return -1;
    }
    if (truthy) {
        *truthy = expr_truthy(&res);
    }
    return sb_append_str(out, res.sval);
}

static int cmd_expr(int argc, char **argv) {
    StrBuf out;
    int    truthy = 0;
    int    rc;
    if (argc < 2) {
        fprintf(stderr, "expr: missing operand\n");
        return 2;
    }
    sb_init(&out);
    rc = run_expr_eval(argc - 1, (const char **)(argv + 1), &out, &truthy);
    if (rc != 0) {
        sb_free(&out);
        fprintf(stderr, "expr: syntax or arithmetic error\n");
        return 2;
    }
    printf("%s\n", out.data ? out.data : "");
    sb_free(&out);
    return truthy ? 0 : 1;
}

/* ============================================================================
 * 10. sed (s/pat/rep/[gip], -n, -e)
 * ============================================================================ */

static int sed_parse_subst(const char *script, char *pat, size_t pat_sz,
                           char *rep, size_t rep_sz,
                           int *global, int *icase, int *print_flag) {
    char   delim;
    size_t i = 2, pi = 0, ri = 0;

    if (!script || script[0] != 's' || script[1] == '\0') {
        return -1;
    }
    delim       = script[1];
    *global     = 0;
    *icase      = 0;
    *print_flag = 0;

    while (script[i] != '\0' && script[i] != delim) {
        if (script[i] == '\\' && script[i + 1] != '\0') {
            if (pi + 2 >= pat_sz) return -1;
            if (script[i + 1] == delim) {
                pat[pi++] = delim;
            } else {
                pat[pi++] = '\\';
                pat[pi++] = script[i + 1];
            }
            i += 2;
        } else {
            if (pi + 1 >= pat_sz) return -1;
            pat[pi++] = script[i++];
        }
    }
    if (script[i] != delim) return -1;
    pat[pi] = '\0';
    i++;

    while (script[i] != '\0' && script[i] != delim) {
        if (script[i] == '\\' && script[i + 1] != '\0') {
            if (ri + 1 >= rep_sz) return -1;
            rep[ri++] = script[i + 1];
            i += 2;
        } else {
            if (ri + 1 >= rep_sz) return -1;
            rep[ri++] = script[i++];
        }
    }
    if (script[i] != delim) return -1;
    rep[ri] = '\0';
    i++;

    while (script[i] != '\0') {
        if (script[i] == 'g') *global = 1;
        else if (script[i] == 'i') *icase = 1;
        else if (script[i] == 'p') *print_flag = 1;
        else return -1;
        i++;
    }
    return 0;
}

static int run_sed_buf(const char *script, const char *text, size_t len,
                       int suppress_default, StrBuf *out) {
    char     pat[256];
    char     rep[256];
    int      global = 0, icase = 0, print_flag = 0;
    LineList ll;
    size_t   i;

    if (sed_parse_subst(script, pat, sizeof(pat), rep, sizeof(rep),
                        &global, &icase, &print_flag) != 0) {
        return -1;
    }
    if (lines_split(text, len, &ll) != 0) {
        return -1;
    }
    for (i = 0; i < ll.count; i++) {
        const char *line    = ll.items[i];
        size_t      llen    = strlen(line);
        size_t      pos     = 0;
        int         changed = 0;
        StrBuf      res;
        sb_init(&res);
        while (pos <= llen) {
            size_t ms = 0, me = 0;
            if (!re_search(pat, line + pos, llen - pos, icase, &ms, &me)) {
                if (sb_append_mem(&res, line + pos, llen - pos) != 0) {
                    sb_free(&res);
                    lines_free(&ll);
                    return -1;
                }
                break;
            }
            if (sb_append_mem(&res, line + pos, ms) != 0 ||
                sb_append_str(&res, rep) != 0) {
                sb_free(&res);
                lines_free(&ll);
                return -1;
            }
            changed = 1;
            if (me == 0) {
                if (pos < llen) {
                    if (sb_append_ch(&res, line[pos]) != 0) {
                        sb_free(&res);
                        lines_free(&ll);
                        return -1;
                    }
                    pos++;
                } else {
                    break;
                }
            } else {
                pos += me;
            }
            if (!global) {
                if (sb_append_mem(&res, line + pos, llen - pos) != 0) {
                    sb_free(&res);
                    lines_free(&ll);
                    return -1;
                }
                break;
            }
        }
        if (!suppress_default || (print_flag && changed)) {
            if (sb_append_mem(out, res.data ? res.data : "", res.len) != 0 ||
                sb_append_ch(out, '\n') != 0) {
                sb_free(&res);
                lines_free(&ll);
                return -1;
            }
        }
        sb_free(&res);
    }
    lines_free(&ll);
    return 0;
}

static int cmd_sed(int argc, char **argv) {
    int         suppress = 0;
    const char *script   = NULL;
    const char *path     = "-";
    int         i        = 1;
    uint8_t    *buf      = NULL;
    size_t      len      = 0;
    StrBuf      out;
    int         rc;

    while (i < argc && argv[i][0] == '-' && argv[i][1] != '\0') {
        if (strcmp(argv[i], "-n") == 0) {
            suppress = 1;
        } else if (strcmp(argv[i], "-e") == 0 && i + 1 < argc) {
            script = argv[++i];
        } else {
            fprintf(stderr, "sed: unknown option %s\n", argv[i]);
            return 2;
        }
        i++;
    }
    if (!script && i < argc) {
        script = argv[i++];
    }
    if (!script) {
        fprintf(stderr, "sed: missing script\n");
        return 2;
    }
    if (i < argc) {
        path = argv[i];
    }
    if (read_file_all(path, &buf, &len) != 0) {
        fprintf(stderr, "sed: cannot read %s\n", path);
        return 1;
    }
    sb_init(&out);
    rc = run_sed_buf(script, (const char *)buf, len, suppress, &out);
    free(buf);
    if (rc == 0 && out.len > 0) {
        fwrite(out.data, 1, out.len, stdout);
    }
    sb_free(&out);
    return (rc == 0) ? 0 : 1;
}

/* ============================================================================
 * Built-in End-to-End Self-Test (--self-test)
 * ============================================================================ */

static const char *pick_temp_dir(void) {
    FILE *fp = fopen("/tmp/.wmos_unix_probe", "wb");
    if (fp) {
        fclose(fp);
        remove("/tmp/.wmos_unix_probe");
        return "/tmp";
    }
    return ".";
}

static int run_self_test(void) {
    int         failed = 0;
    const char *tdir   = pick_temp_dir();
    char        p_txt[256], p_a[256], p_b[256], p_tar[256];
    char        p_extract_a[256], p_extract_b[256];
    StrBuf      out, out2;

    sprintf(p_txt, "%s/wmos_ut_sample.txt", tdir);
    sprintf(p_a, "%s/wmos_ut_a.txt", tdir);
    sprintf(p_b, "%s/wmos_ut_b.txt", tdir);
    sprintf(p_tar, "%s/wmos_ut_arc.tar", tdir);
    strcpy(p_extract_a, "wmos_ut_a.txt");
    strcpy(p_extract_b, "wmos_ut_b.txt");

    /* 1. grep */
    {
        const char *sample = "Alpha one\nbeta two\nfoo123bar\nalpha end\n";
        size_t      m = 0;
        uint8_t    *fbuf = NULL;
        size_t      flen = 0;
        int         ok = 1;
        if (write_file_all(p_txt, sample, strlen(sample)) != 0 ||
            read_file_all(p_txt, &fbuf, &flen) != 0) {
            ok = 0;
        } else {
            sb_init(&out);
            if (run_grep_buf("^foo[0-9]*bar$", (const char *)fbuf, flen, 0, 0, 1, 0, &out, &m) != 0 ||
                m != 1 || strcmp(out.data ? out.data : "", "3:foo123bar\n") != 0) {
                ok = 0;
            }
            sb_free(&out);
            sb_init(&out);
            if (run_grep_buf("alpha", (const char *)fbuf, flen, 1, 0, 0, 1, &out, &m) != 0 ||
                m != 2 || strcmp(out.data ? out.data : "", "2\n") != 0) {
                ok = 0;
            }
            sb_free(&out);
            sb_init(&out);
            if (run_grep_buf("alpha", (const char *)fbuf, flen, 1, 1, 0, 1, &out, &m) != 0 ||
                m != 2) {
                ok = 0;
            }
            sb_free(&out);
            free(fbuf);
        }
        if (!ok) {
            fprintf(stderr, "FAIL: grep\n");
            failed++;
        }
    }

    /* 2. wc */
    {
        uint8_t *fbuf = NULL;
        size_t   flen = 0;
        uint64_t nl = 0, nw = 0, nb = 0;
        if (read_file_all(p_txt, &fbuf, &flen) != 0) {
            fprintf(stderr, "FAIL: wc (read)\n");
            failed++;
        } else {
            compute_wc(fbuf, flen, &nl, &nw, &nb);
            free(fbuf);
            if (nl != 4 || nw != 7 || nb != 39) {
                fprintf(stderr, "FAIL: wc got l=%llu w=%llu c=%llu\n",
                        (unsigned long long)nl, (unsigned long long)nw, (unsigned long long)nb);
                failed++;
            }
        }
    }

    /* 3. sort + 4. uniq (including sort | uniq pipeline) */
    {
        const char *words = "pear\napple\npear\nbanana\napple\napple\n";
        const char *nums  = "10\n2\n100\n-5\n";
        int         ok_sort = 1, ok_uniq = 1;

        sb_init(&out);
        if (run_sort_buf(words, strlen(words), 0, 0, 0, &out) != 0 ||
            strcmp(out.data ? out.data : "", "apple\napple\napple\nbanana\npear\npear\n") != 0) {
            ok_sort = 0;
        }
        sb_init(&out2);
        if (run_uniq_buf(out.data ? out.data : "", out.len, 1, 0, 0, &out2) != 0 ||
            strcmp(out2.data ? out2.data : "", "3 apple\n1 banana\n2 pear\n") != 0) {
            ok_uniq = 0;
        }
        sb_free(&out2);
        sb_init(&out2);
        if (run_uniq_buf(out.data ? out.data : "", out.len, 0, 1, 0, &out2) != 0 ||
            strcmp(out2.data ? out2.data : "", "apple\npear\n") != 0) {
            ok_uniq = 0;
        }
        sb_free(&out2);
        sb_init(&out2);
        if (run_uniq_buf(out.data ? out.data : "", out.len, 0, 0, 1, &out2) != 0 ||
            strcmp(out2.data ? out2.data : "", "banana\n") != 0) {
            ok_uniq = 0;
        }
        sb_free(&out2);
        sb_free(&out);

        sb_init(&out);
        if (run_sort_buf(nums, strlen(nums), 0, 1, 0, &out) != 0 ||
            strcmp(out.data ? out.data : "", "-5\n2\n10\n100\n") != 0) {
            ok_sort = 0;
        }
        sb_free(&out);

        sb_init(&out);
        if (run_sort_buf(words, strlen(words), 1, 0, 1, &out) != 0 ||
            strcmp(out.data ? out.data : "", "pear\nbanana\napple\n") != 0) {
            ok_sort = 0;
        }
        sb_free(&out);

        if (!ok_sort) {
            fprintf(stderr, "FAIL: sort\n");
            failed++;
        }
        if (!ok_uniq) {
            fprintf(stderr, "FAIL: uniq\n");
            failed++;
        }
    }

    /* 5. cut */
    {
        const char *csv = "alice,30,eng\nbob,25,ops\n";
        int         ok = 1;
        sb_init(&out);
        if (run_cut_buf(csv, strlen(csv), ',', "1,3", NULL, &out) != 0 ||
            strcmp(out.data ? out.data : "", "alice,eng\nbob,ops\n") != 0) {
            ok = 0;
        }
        sb_free(&out);
        sb_init(&out);
        if (run_cut_buf("abcdef\n", 7, ',', NULL, "2-4", &out) != 0 ||
            strcmp(out.data ? out.data : "", "bcd\n") != 0) {
            ok = 0;
        }
        sb_free(&out);
        if (!ok) {
            fprintf(stderr, "FAIL: cut\n");
            failed++;
        }
    }

    /* 6. tr */
    {
        int ok = 1;
        sb_init(&out);
        if (run_tr_buf("hello 123   world", 17, "a-z", "A-Z", 0, 0, &out) != 0 ||
            strcmp(out.data ? out.data : "", "HELLO 123   WORLD") != 0) {
            ok = 0;
        }
        sb_free(&out);
        sb_init(&out);
        if (run_tr_buf("a1b2c3", 6, "0-9", NULL, 1, 0, &out) != 0 ||
            strcmp(out.data ? out.data : "", "abc") != 0) {
            ok = 0;
        }
        sb_free(&out);
        sb_init(&out);
        if (run_tr_buf("foo   bar\n\nbaz", 14, " \n", " \n", 0, 1, &out) != 0 ||
            strcmp(out.data ? out.data : "", "foo bar\nbaz") != 0) {
            ok = 0;
        }
        sb_free(&out);
        if (!ok) {
            fprintf(stderr, "FAIL: tr\n");
            failed++;
        }
    }

    /* 7. sha256sum (FIPS 180-4 official vectors + multi-block) */
    {
        char        hex[65];
        const char *exp_abc   = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        const char *exp_empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        const char *multi     = "abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
        const char *exp_multi = "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1";
        int         ok = 1;

        sha256_hex((const uint8_t *)"abc", 3, hex);
        if (strcmp(hex, exp_abc) != 0) ok = 0;
        sha256_hex((const uint8_t *)"", 0, hex);
        if (strcmp(hex, exp_empty) != 0) ok = 0;
        sha256_hex((const uint8_t *)multi, strlen(multi), hex);
        if (strcmp(hex, exp_multi) != 0) ok = 0;

        if (!ok) {
            fprintf(stderr, "FAIL: sha256sum\n");
            failed++;
        }
    }

    /* 8. tar (USTAR create + list + extract + SHA-256 byte-for-byte roundtrip) */
    {
        const char *content_a = "WMOS USTAR payload A - 0123456789\n";
        const char *content_b = "Second archive member with padding check!\n";
        const char *disk_paths[2];
        const char *arc_names[2];
        char        orig_ha[65], orig_hb[65], ext_ha[65], ext_hb[65];
        uint8_t    *ea = NULL, *eb = NULL;
        size_t      la = 0, lb = 0;
        int         ok = 1;

        disk_paths[0] = p_a;
        disk_paths[1] = p_b;
        arc_names[0]  = p_extract_a;
        arc_names[1]  = p_extract_b;

        sha256_hex((const uint8_t *)content_a, strlen(content_a), orig_ha);
        sha256_hex((const uint8_t *)content_b, strlen(content_b), orig_hb);

        sb_init(&out);
        if (write_file_all(p_a, content_a, strlen(content_a)) != 0 ||
            write_file_all(p_b, content_b, strlen(content_b)) != 0 ||
            tar_create(p_tar, 2, disk_paths, arc_names) != 0 ||
            tar_list(p_tar, &out) != 0 ||
            strcmp(out.data ? out.data : "", "wmos_ut_a.txt\nwmos_ut_b.txt\n") != 0) {
            ok = 0;
        } else if (remove(p_a) != 0 || remove(p_b) != 0 ||
                   tar_extract(p_tar, tdir) != 0 ||
                   read_file_all(p_a, &ea, &la) != 0 ||
                   read_file_all(p_b, &eb, &lb) != 0) {
            ok = 0;
        } else {
            sha256_hex(ea, la, ext_ha);
            sha256_hex(eb, lb, ext_hb);
            if (la != strlen(content_a) || lb != strlen(content_b) ||
                strcmp(orig_ha, ext_ha) != 0 || strcmp(orig_hb, ext_hb) != 0 ||
                tar_is_safe_path("../escape") != 0 || tar_is_safe_path("/etc/passwd") != 0) {
                ok = 0;
            }
        }
        sb_free(&out);
        free(ea);
        free(eb);
        if (!ok) {
            fprintf(stderr, "FAIL: tar\n");
            failed++;
        }
    }

    /* 9. expr */
    {
        const char *e1[] = { "2", "+", "3", "*", "4" };
        const char *e2[] = { "(", "2", "+", "3", ")", "*", "4" };
        const char *e3[] = { "17", "%", "5" };
        const char *e4[] = { "10", ">", "3" };
        const char *e5[] = { "length", "wmos" };
        const char *e6[] = { "0", "|", "7" };
        int         tr = 0;
        int         ok = 1;

        sb_init(&out);
        if (run_expr_eval(5, e1, &out, &tr) != 0 || strcmp(out.data, "14") != 0 || !tr) ok = 0;
        sb_free(&out);
        sb_init(&out);
        if (run_expr_eval(7, e2, &out, &tr) != 0 || strcmp(out.data, "20") != 0 || !tr) ok = 0;
        sb_free(&out);
        sb_init(&out);
        if (run_expr_eval(3, e3, &out, &tr) != 0 || strcmp(out.data, "2") != 0 || !tr) ok = 0;
        sb_free(&out);
        sb_init(&out);
        if (run_expr_eval(3, e4, &out, &tr) != 0 || strcmp(out.data, "1") != 0 || !tr) ok = 0;
        sb_free(&out);
        sb_init(&out);
        if (run_expr_eval(2, e5, &out, &tr) != 0 || strcmp(out.data, "4") != 0 || !tr) ok = 0;
        sb_free(&out);
        sb_init(&out);
        if (run_expr_eval(3, e6, &out, &tr) != 0 || strcmp(out.data, "7") != 0 || !tr) ok = 0;
        sb_free(&out);
        if (!ok) {
            fprintf(stderr, "FAIL: expr\n");
            failed++;
        }
    }

    /* 10. sed */
    {
        const char *src = "foo bar foo\nno match\nFOO baz\n";
        int         ok  = 1;
        sb_init(&out);
        if (run_sed_buf("s/foo/qux/g", src, strlen(src), 0, &out) != 0 ||
            strcmp(out.data ? out.data : "", "qux bar qux\nno match\nFOO baz\n") != 0) {
            ok = 0;
        }
        sb_free(&out);
        sb_init(&out);
        if (run_sed_buf("s/foo/X/igp", src, strlen(src), 1, &out) != 0 ||
            strcmp(out.data ? out.data : "", "X bar X\nX baz\n") != 0) {
            ok = 0;
        }
        sb_free(&out);
        if (!ok) {
            fprintf(stderr, "FAIL: sed\n");
            failed++;
        }
    }

    remove(p_txt);
    remove(p_a);
    remove(p_b);
    remove(p_tar);

    if (failed == 0) {
        printf("WMOS_UNIX_UTILS_PASS tools=10 failed=0\n");
        return 0;
    }
    printf("WMOS_UNIX_UTILS_FAIL tools=10 failed=%d\n", failed);
    return 1;
}

/* ============================================================================
 * Multi-Call Dispatcher
 * ============================================================================ */

static int dispatch_tool(const char *name, int argc, char **argv) {
    if (strcmp(name, "grep") == 0) return cmd_grep(argc, argv);
    if (strcmp(name, "wc") == 0) return cmd_wc(argc, argv);
    if (strcmp(name, "sort") == 0) return cmd_sort(argc, argv);
    if (strcmp(name, "uniq") == 0) return cmd_uniq(argc, argv);
    if (strcmp(name, "cut") == 0) return cmd_cut(argc, argv);
    if (strcmp(name, "tr") == 0) return cmd_tr(argc, argv);
    if (strcmp(name, "sha256sum") == 0) return cmd_sha256sum(argc, argv);
    if (strcmp(name, "tar") == 0) return cmd_tar(argc, argv);
    if (strcmp(name, "expr") == 0) return cmd_expr(argc, argv);
    if (strcmp(name, "sed") == 0) return cmd_sed(argc, argv);
    return -1;
}

int main(int argc, char **argv) {
    const char *prog = (argc > 0 && argv[0]) ? u_basename(argv[0]) : "oss_unix_utils";
    int         rc;

    if (argc <= 1 || strcmp(argv[1], "--self-test") == 0) {
        return run_self_test();
    }
    rc = dispatch_tool(prog, argc, argv);
    if (rc >= 0) {
        return rc;
    }
    rc = dispatch_tool(argv[1], argc - 1, argv + 1);
    if (rc >= 0) {
        return rc;
    }
    fprintf(stderr, "oss_unix_utils: unknown tool '%s'\n", argv[1]);
    return 127;
}
