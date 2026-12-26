/*
 * WMOS v25.0.0 Lightweight C99 Standard Runtime Library (libwmos.c -> /disk/sdk/libwmos.a)
 *
 * Zero external dependencies. Directly targets the WMOS Ring-3 Linux x86_64 syscall ABI
 * so programs compiled on-device by TinyCC (/disk/bin/tcc.elf) link in milliseconds into
 * standalone static x86_64 ELF64 executables with full stdio, heap, string, math & POSIX I/O.
 */

#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>
#include <stdarg.h>
#include <limits.h>
#include <errno.h>
#include <ctype.h>
#include <string.h>
#include <stdlib.h>
#include <stdio.h>
#include <math.h>
#include <unistd.h>
#include <fcntl.h>
#include <time.h>
#define _WMOS_LIBC_BUILD 1
#include <wmos.h>

/* Linux x86_64 syscall numbers implemented in kernel/src/arch/syscall.rs */
#define NR_READ          0
#define NR_WRITE         1
#define NR_OPEN          2
#define NR_CLOSE         3
#define NR_LSEEK         8
#define NR_BRK           12
#define NR_GETPID        39
#define NR_EXIT_GROUP    231
#define NR_SCHED_YIELD   24
#define NR_RENAME        82
#define NR_UNLINK        87
#define NR_GETTIMEOFDAY  96
#define NR_GETUID        102
#define NR_GETPPID       110
#define NR_CLOCK_GETTIME 228
#define NR_WMOS_SPAWN    450

extern long __wmos_syscall0(long n);
extern long __wmos_syscall1(long n, long a1);
extern long __wmos_syscall2(long n, long a1, long a2);
extern long __wmos_syscall3(long n, long a1, long a2, long a3);
extern long __wmos_syscall4(long n, long a1, long a2, long a3, long a4);

extern int main(int argc, char **argv, char **envp);

int errno = 0;
static char **g_envp = NULL;

static long set_err(long r) {
    if (r < 0 && r > -4096) {
        errno = (int)(-r);
        return -1;
    }
    return r;
}

/* =========================== POSIX / Syscall Layer =========================== */

ssize_t read(int fd, void *buf, size_t count) {
    return (ssize_t)set_err(__wmos_syscall3(NR_READ, fd, (long)buf, (long)count));
}

ssize_t write(int fd, const void *buf, size_t count) {
    return (ssize_t)set_err(__wmos_syscall3(NR_WRITE, fd, (long)buf, (long)count));
}

int open(const char *path, int flags, ...) {
    int mode = 0644;
    if (flags & O_CREAT) {
        va_list ap;
        va_start(ap, flags);
        mode = va_arg(ap, int);
        va_end(ap);
    }
    return (int)set_err(__wmos_syscall3(NR_OPEN, (long)path, flags, mode));
}

int close(int fd) {
    return (int)set_err(__wmos_syscall1(NR_CLOSE, fd));
}

off_t lseek(int fd, off_t offset, int whence) {
    return (off_t)set_err(__wmos_syscall3(NR_LSEEK, fd, (long)offset, whence));
}

int unlink(const char *path) {
    return (int)set_err(__wmos_syscall1(NR_UNLINK, (long)path));
}

int remove(const char *path) {
    return unlink(path);
}

int rename(const char *oldpath, const char *newpath) {
    return (int)set_err(__wmos_syscall2(NR_RENAME, (long)oldpath, (long)newpath));
}

int getpid(void)  { return (int)__wmos_syscall0(NR_GETPID); }
int getppid(void) { return (int)__wmos_syscall0(NR_GETPPID); }
int getuid(void)  { return (int)__wmos_syscall0(NR_GETUID); }

int clock_gettime(int clk_id, struct timespec *tp) {
    return (int)set_err(__wmos_syscall2(NR_CLOCK_GETTIME, clk_id, (long)tp));
}

time_t time(time_t *tloc) {
    struct timespec ts;
    ts.tv_sec = 0;
    ts.tv_nsec = 0;
    clock_gettime(CLOCK_REALTIME, &ts);
    if (tloc) *tloc = ts.tv_sec;
    return ts.tv_sec;
}

clock_t clock(void) {
    struct timespec ts;
    ts.tv_sec = 0;
    ts.tv_nsec = 0;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (clock_t)(ts.tv_sec * 1000000L + ts.tv_nsec / 1000L);
}

int usleep(unsigned int usec) {
    struct timespec start, now;
    clock_gettime(CLOCK_MONOTONIC, &start);
    long target_us = (long)usec;
    for (int i = 0; i < 2000; i++) {
        clock_gettime(CLOCK_MONOTONIC, &now);
        long elapsed = (now.tv_sec - start.tv_sec) * 1000000L + (now.tv_nsec - start.tv_nsec) / 1000L;
        if (elapsed >= target_us) break;
        __wmos_syscall0(NR_SCHED_YIELD);
    }
    return 0;
}

unsigned int sleep(unsigned int seconds) {
    usleep(seconds * 1000000U);
    return 0;
}

int wmos_spawn(const char *path, char *const argv[]) {
    return (int)set_err(__wmos_syscall2(NR_WMOS_SPAWN, (long)path, (long)argv));
}

long wmos_uptime(void) {
    return __wmos_syscall1(NR_GETTIMEOFDAY, 0);
}

/* =========================== Memory & String =========================== */

void *memcpy(void *dst, const void *src, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    while (n--) *d++ = *s++;
    return dst;
}

void *memmove(void *dst, const void *src, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    const unsigned char *s = (const unsigned char *)src;
    if (d < s) {
        while (n--) *d++ = *s++;
    } else if (d > s) {
        d += n;
        s += n;
        while (n--) *--d = *--s;
    }
    return dst;
}

void *memset(void *dst, int c, size_t n) {
    unsigned char *d = (unsigned char *)dst;
    while (n--) *d++ = (unsigned char)c;
    return dst;
}

int memcmp(const void *a, const void *b, size_t n) {
    const unsigned char *p = (const unsigned char *)a;
    const unsigned char *q = (const unsigned char *)b;
    for (size_t i = 0; i < n; i++) {
        if (p[i] != q[i]) return (int)p[i] - (int)q[i];
    }
    return 0;
}

void *memchr(const void *s, int c, size_t n) {
    const unsigned char *p = (const unsigned char *)s;
    for (size_t i = 0; i < n; i++) {
        if (p[i] == (unsigned char)c) return (void *)(p + i);
    }
    return NULL;
}

size_t strlen(const char *s) {
    size_t n = 0;
    while (s[n]) n++;
    return n;
}

size_t strnlen(const char *s, size_t maxlen) {
    size_t n = 0;
    while (n < maxlen && s[n]) n++;
    return n;
}

char *strcpy(char *dst, const char *src) {
    char *r = dst;
    while ((*dst++ = *src++) != 0) {}
    return r;
}

char *strncpy(char *dst, const char *src, size_t n) {
    size_t i = 0;
    for (; i < n && src[i]; i++) dst[i] = src[i];
    for (; i < n; i++) dst[i] = '\0';
    return dst;
}

char *strcat(char *dst, const char *src) {
    char *r = dst;
    while (*dst) dst++;
    while ((*dst++ = *src++) != 0) {}
    return r;
}

char *strncat(char *dst, const char *src, size_t n) {
    char *r = dst;
    while (*dst) dst++;
    size_t i = 0;
    for (; i < n && src[i]; i++) dst[i] = src[i];
    dst[i] = '\0';
    return r;
}

int strcmp(const char *a, const char *b) {
    while (*a && (*a == *b)) { a++; b++; }
    return (int)(unsigned char)*a - (int)(unsigned char)*b;
}

int strncmp(const char *a, const char *b, size_t n) {
    for (size_t i = 0; i < n; i++) {
        if (a[i] != b[i] || !a[i]) return (int)(unsigned char)a[i] - (int)(unsigned char)b[i];
    }
    return 0;
}

char *strchr(const char *s, int c) {
    for (;;) {
        if (*s == (char)c) return (char *)s;
        if (!*s) return NULL;
        s++;
    }
}

char *strrchr(const char *s, int c) {
    const char *last = NULL;
    for (;;) {
        if (*s == (char)c) last = s;
        if (!*s) return (char *)last;
        s++;
    }
}

char *strstr(const char *hay, const char *needle) {
    if (!*needle) return (char *)hay;
    size_t nlen = strlen(needle);
    for (; *hay; hay++) {
        if (*hay == *needle && strncmp(hay, needle, nlen) == 0) return (char *)hay;
    }
    return NULL;
}

char *strdup(const char *s) {
    size_t n = strlen(s) + 1;
    char *p = (char *)malloc(n);
    if (p) memcpy(p, s, n);
    return p;
}

/* =========================== ctype =========================== */

int isspace(int c)  { return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f'; }
int isdigit(int c)  { return c >= '0' && c <= '9'; }
int isupper(int c)  { return c >= 'A' && c <= 'Z'; }
int islower(int c)  { return c >= 'a' && c <= 'z'; }
int isalpha(int c)  { return isupper(c) || islower(c); }
int isalnum(int c)  { return isalpha(c) || isdigit(c); }
int isxdigit(int c) { return isdigit(c) || (c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F'); }
int isprint(int c)  { return c >= 0x20 && c <= 0x7E; }
int toupper(int c)  { return islower(c) ? (c - 'a' + 'A') : c; }
int tolower(int c)  { return isupper(c) ? (c - 'A' + 'a') : c; }

/* =========================== Heap Allocator (SYS_BRK) =========================== */

typedef struct HeapBlock {
    size_t size;
    int free;
    struct HeapBlock *next;
} HeapBlock;

static HeapBlock *g_heap_head = NULL;
static uintptr_t g_brk_cur = 0;

static void *sbrk_grow(size_t bytes) {
    if (g_brk_cur == 0) {
        long cur = __wmos_syscall1(NR_BRK, 0);
        if (cur <= 0) return NULL;
        g_brk_cur = (uintptr_t)cur;
    }
    uintptr_t aligned_base = (g_brk_cur + 15U) & ~(uintptr_t)15U;
    uintptr_t req = aligned_base + ((bytes + 15U) & ~(uintptr_t)15U);
    long res = __wmos_syscall1(NR_BRK, (long)req);
    if ((uintptr_t)res < req) return NULL;
    g_brk_cur = (uintptr_t)res;
    return (void *)aligned_base;
}

void *malloc(size_t size) {
    if (size == 0) size = 16;
    size = (size + 15U) & ~(size_t)15U;
    HeapBlock *prev = NULL;
    for (HeapBlock *b = g_heap_head; b; b = b->next) {
        if (b->free && b->size >= size) {
            if (b->size >= size + sizeof(HeapBlock) + 32) {
                HeapBlock *split = (HeapBlock *)((unsigned char *)(b + 1) + size);
                split->size = b->size - size - sizeof(HeapBlock);
                split->free = 1;
                split->next = b->next;
                b->size = size;
                b->next = split;
            }
            b->free = 0;
            return (void *)(b + 1);
        }
        prev = b;
    }
    size_t alloc_sz = size + sizeof(HeapBlock);
    if (alloc_sz < 4096) alloc_sz = 4096;
    HeapBlock *nb = (HeapBlock *)sbrk_grow(alloc_sz);
    if (!nb) return NULL;
    nb->size = alloc_sz - sizeof(HeapBlock);
    nb->free = 0;
    nb->next = NULL;
    if (nb->size >= size + sizeof(HeapBlock) + 32) {
        HeapBlock *rem = (HeapBlock *)((unsigned char *)(nb + 1) + size);
        rem->size = nb->size - size - sizeof(HeapBlock);
        rem->free = 1;
        rem->next = NULL;
        nb->size = size;
        nb->next = rem;
    }
    if (prev) prev->next = nb;
    else g_heap_head = nb;
    return (void *)(nb + 1);
}

void free(void *ptr) {
    if (!ptr) return;
    HeapBlock *b = ((HeapBlock *)ptr) - 1;
    b->free = 1;
    for (HeapBlock *cur = g_heap_head; cur && cur->next; ) {
        unsigned char *end = (unsigned char *)(cur + 1) + cur->size;
        if (cur->free && cur->next->free && end == (unsigned char *)cur->next) {
            cur->size += sizeof(HeapBlock) + cur->next->size;
            cur->next = cur->next->next;
        } else {
            cur = cur->next;
        }
    }
}

void *calloc(size_t nmemb, size_t size) {
    size_t total = nmemb * size;
    void *p = malloc(total);
    if (p) memset(p, 0, total);
    return p;
}

void *realloc(void *ptr, size_t size) {
    if (!ptr) return malloc(size);
    if (size == 0) { free(ptr); return NULL; }
    HeapBlock *b = ((HeapBlock *)ptr) - 1;
    if (b->size >= size) return ptr;
    void *np = malloc(size);
    if (!np) return NULL;
    memcpy(np, ptr, b->size);
    free(ptr);
    return np;
}

/* =========================== stdlib Helpers =========================== */

int abs(int x) { return x < 0 ? -x : x; }
long labs(long x) { return x < 0 ? -x : x; }
long long llabs(long long x) { return x < 0 ? -x : x; }

long strtol(const char *nptr, char **endptr, int base) {
    const char *s = nptr;
    while (isspace((unsigned char)*s)) s++;
    int neg = 0;
    if (*s == '-') { neg = 1; s++; }
    else if (*s == '+') s++;
    if (base == 0) {
        if (s[0] == '0' && (s[1] == 'x' || s[1] == 'X')) { base = 16; s += 2; }
        else if (s[0] == '0') { base = 8; s++; }
        else base = 10;
    } else if (base == 16 && s[0] == '0' && (s[1] == 'x' || s[1] == 'X')) {
        s += 2;
    }
    unsigned long val = 0;
    while (*s) {
        int d = -1;
        if (*s >= '0' && *s <= '9') d = *s - '0';
        else if (*s >= 'a' && *s <= 'z') d = *s - 'a' + 10;
        else if (*s >= 'A' && *s <= 'Z') d = *s - 'A' + 10;
        if (d < 0 || d >= base) break;
        val = val * (unsigned long)base + (unsigned long)d;
        s++;
    }
    if (endptr) *endptr = (char *)s;
    return neg ? -(long)val : (long)val;
}

unsigned long strtoul(const char *nptr, char **endptr, int base) {
    return (unsigned long)strtol(nptr, endptr, base);
}

int atoi(const char *s) { return (int)strtol(s, NULL, 10); }
long atol(const char *s) { return strtol(s, NULL, 10); }
long long atoll(const char *s) { return (long long)strtol(s, NULL, 10); }

double strtod(const char *nptr, char **endptr) {
    const char *s = nptr;
    while (isspace((unsigned char)*s)) s++;
    int neg = 0;
    if (*s == '-') { neg = 1; s++; }
    else if (*s == '+') s++;
    double val = 0.0;
    while (*s >= '0' && *s <= '9') {
        val = val * 10.0 + (double)(*s - '0');
        s++;
    }
    if (*s == '.') {
        s++;
        double frac = 0.1;
        while (*s >= '0' && *s <= '9') {
            val += (double)(*s - '0') * frac;
            frac *= 0.1;
            s++;
        }
    }
    if (*s == 'e' || *s == 'E') {
        s++;
        int eneg = 0;
        if (*s == '-') { eneg = 1; s++; }
        else if (*s == '+') s++;
        int exp = 0;
        while (*s >= '0' && *s <= '9') { exp = exp * 10 + (*s - '0'); s++; }
        double p10 = 1.0;
        for (int i = 0; i < exp && i < 308; i++) p10 *= 10.0;
        val = eneg ? (val / p10) : (val * p10);
    }
    if (endptr) *endptr = (char *)s;
    return neg ? -val : val;
}

static unsigned int g_rand_state = 1;
void srand(unsigned int seed) { g_rand_state = seed ? seed : 1; }
int rand(void) {
    g_rand_state = g_rand_state * 1103515245U + 12345U;
    return (int)((g_rand_state >> 16) & 0x7FFF);
}

static void swap_bytes(unsigned char *a, unsigned char *b, size_t sz) {
    while (sz--) {
        unsigned char t = *a;
        *a++ = *b;
        *b++ = t;
    }
}

static void qsort_rec(unsigned char *base, size_t n, size_t sz, int (*cmp)(const void *, const void *)) {
    if (n <= 1) return;
    if (n <= 12) {
        for (size_t i = 1; i < n; i++) {
            for (size_t j = i; j > 0 && cmp(base + (j - 1) * sz, base + j * sz) > 0; j--) {
                swap_bytes(base + (j - 1) * sz, base + j * sz, sz);
            }
        }
        return;
    }
    size_t mid = n / 2;
    swap_bytes(base + mid * sz, base + (n - 1) * sz, sz);
    unsigned char *pivot = base + (n - 1) * sz;
    size_t store = 0;
    for (size_t i = 0; i < n - 1; i++) {
        if (cmp(base + i * sz, pivot) < 0) {
            swap_bytes(base + i * sz, base + store * sz, sz);
            store++;
        }
    }
    swap_bytes(base + store * sz, pivot, sz);
    qsort_rec(base, store, sz, cmp);
    qsort_rec(base + (store + 1) * sz, n - store - 1, sz, cmp);
}

void qsort(void *base, size_t nmemb, size_t size, int (*compar)(const void *, const void *)) {
    if (!base || nmemb <= 1 || size == 0 || !compar) return;
    qsort_rec((unsigned char *)base, nmemb, size, compar);
}

void *bsearch(const void *key, const void *base, size_t nmemb, size_t size, int (*compar)(const void *, const void *)) {
    size_t lo = 0, hi = nmemb;
    const unsigned char *p = (const unsigned char *)base;
    while (lo < hi) {
        size_t mid = lo + (hi - lo) / 2;
        int c = compar(key, p + mid * size);
        if (c == 0) return (void *)(p + mid * size);
        if (c < 0) hi = mid;
        else lo = mid + 1;
    }
    return NULL;
}

char *getenv(const char *name) {
    if (!g_envp || !name) return NULL;
    size_t nlen = strlen(name);
    for (size_t i = 0; g_envp[i]; i++) {
        if (strncmp(g_envp[i], name, nlen) == 0 && g_envp[i][nlen] == '=') {
            return g_envp[i] + nlen + 1;
        }
    }
    return NULL;
}

void exit(int status) {
    fflush(NULL);
    __wmos_syscall1(NR_EXIT_GROUP, status);
    for (;;) {}
}

void abort(void) {
    exit(134);
}

/* =========================== stdio (FILE + printf) =========================== */

struct _WMOS_FILE {
    int fd;
    int eof;
    int err;
    int unget;
};

static struct _WMOS_FILE g_stdin_file  = { 0, 0, 0, -1 };
static struct _WMOS_FILE g_stdout_file = { 1, 0, 0, -1 };
static struct _WMOS_FILE g_stderr_file = { 2, 0, 0, -1 };

FILE *stdin  = &g_stdin_file;
FILE *stdout = &g_stdout_file;
FILE *stderr = &g_stderr_file;

FILE *fopen(const char *path, const char *mode) {
    if (!path || !mode) return NULL;
    int flags = O_RDONLY;
    int plus = (strchr(mode, '+') != NULL);
    if (mode[0] == 'r') {
        flags = plus ? O_RDWR : O_RDONLY;
    } else if (mode[0] == 'w') {
        flags = (plus ? O_RDWR : O_WRONLY) | O_CREAT | O_TRUNC;
    } else if (mode[0] == 'a') {
        flags = (plus ? O_RDWR : O_WRONLY) | O_CREAT | O_APPEND;
    } else {
        return NULL;
    }
    int fd = open(path, flags, 0644);
    if (fd < 0) return NULL;
    FILE *f = (FILE *)malloc(sizeof(FILE));
    if (!f) { close(fd); return NULL; }
    f->fd = fd;
    f->eof = 0;
    f->err = 0;
    f->unget = -1;
    return f;
}

int fclose(FILE *f) {
    if (!f) return EOF;
    int r = close(f->fd);
    if (f != stdin && f != stdout && f != stderr) free(f);
    return r < 0 ? EOF : 0;
}

int fflush(FILE *f) { (void)f; return 0; }
int feof(FILE *f) { return f ? f->eof : 1; }
int ferror(FILE *f) { return f ? f->err : 1; }

size_t fread(void *ptr, size_t size, size_t nmemb, FILE *f) {
    if (!f || size == 0 || nmemb == 0) return 0;
    size_t want = size * nmemb;
    unsigned char *dst = (unsigned char *)ptr;
    size_t got = 0;
    if (f->unget >= 0 && got < want) {
        dst[got++] = (unsigned char)f->unget;
        f->unget = -1;
    }
    while (got < want) {
        ssize_t n = read(f->fd, dst + got, want - got);
        if (n < 0) { f->err = 1; break; }
        if (n == 0) { f->eof = 1; break; }
        got += (size_t)n;
    }
    return got / size;
}

size_t fwrite(const void *ptr, size_t size, size_t nmemb, FILE *f) {
    if (!f || size == 0 || nmemb == 0) return 0;
    size_t want = size * nmemb;
    const unsigned char *src = (const unsigned char *)ptr;
    size_t sent = 0;
    while (sent < want) {
        ssize_t n = write(f->fd, src + sent, want - sent);
        if (n <= 0) { f->err = 1; break; }
        sent += (size_t)n;
    }
    return sent / size;
}

int fgetc(FILE *f) {
    unsigned char c = 0;
    if (fread(&c, 1, 1, f) != 1) return EOF;
    return (int)c;
}

int getchar(void) { return fgetc(stdin); }

int fputc(int c, FILE *f) {
    unsigned char ch = (unsigned char)c;
    return fwrite(&ch, 1, 1, f) == 1 ? (int)ch : EOF;
}

int putchar(int c) { return fputc(c, stdout); }

int fputs(const char *s, FILE *f) {
    size_t n = strlen(s);
    return fwrite(s, 1, n, f) == n ? 0 : EOF;
}

int puts(const char *s) {
    if (fputs(s, stdout) == EOF) return EOF;
    return putchar('\n') == EOF ? EOF : 0;
}

char *fgets(char *s, int size, FILE *f) {
    if (!s || size <= 0 || !f) return NULL;
    int i = 0;
    while (i < size - 1) {
        int c = fgetc(f);
        if (c == EOF) break;
        s[i++] = (char)c;
        if (c == '\n') break;
    }
    if (i == 0) return NULL;
    s[i] = '\0';
    return s;
}

int fseek(FILE *f, long offset, int whence) {
    if (!f) return -1;
    f->eof = 0;
    f->unget = -1;
    return lseek(f->fd, (off_t)offset, whence) < 0 ? -1 : 0;
}

long ftell(FILE *f) {
    if (!f) return -1;
    return (long)lseek(f->fd, 0, SEEK_CUR);
}

void rewind(FILE *f) {
    if (f) { fseek(f, 0, SEEK_SET); f->err = 0; }
}

void perror(const char *s) {
    if (s && *s) fprintf(stderr, "%s: error %d\n", s, errno);
    else fprintf(stderr, "error %d\n", errno);
}

/* Formatting engine shared by vsnprintf / snprintf / sprintf / fprintf / printf */
typedef struct {
    char *buf;
    size_t cap;
    size_t pos;
} FmtOut;

static void fmt_ch(FmtOut *o, char c) {
    if (o->buf && o->pos + 1 < o->cap) o->buf[o->pos] = c;
    o->pos++;
}

static void fmt_pad(FmtOut *o, char ch, int count) {
    for (int i = 0; i < count; i++) fmt_ch(o, ch);
}

static void fmt_str_padded(FmtOut *o, const char *s, int len, int width, int left, char pad) {
    int pad_n = width > len ? (width - len) : 0;
    if (!left) fmt_pad(o, pad, pad_n);
    for (int i = 0; i < len; i++) fmt_ch(o, s[i]);
    if (left) fmt_pad(o, ' ', pad_n);
}

static void fmt_uint(FmtOut *o, unsigned long long v, unsigned int base, int upper,
                     int neg, int width, int left, int zero_pad) {
    char tmp[64];
    const char *digits = upper ? "0123456789ABCDEF" : "0123456789abcdef";
    int n = 0;
    if (v == 0) tmp[n++] = '0';
    else {
        while (v > 0 && n < 62) {
            tmp[n++] = digits[v % base];
            v /= base;
        }
    }
    int total = n + (neg ? 1 : 0);
    int pad_n = width > total ? (width - total) : 0;
    if (!left && !zero_pad) fmt_pad(o, ' ', pad_n);
    if (neg) fmt_ch(o, '-');
    if (!left && zero_pad) fmt_pad(o, '0', pad_n);
    for (int i = n - 1; i >= 0; i--) fmt_ch(o, tmp[i]);
    if (left) fmt_pad(o, ' ', pad_n);
}

static void fmt_double(FmtOut *o, double val, int prec, int width, int left, int zero_pad) {
    if (prec < 0) prec = 6;
    if (prec > 12) prec = 12;
    if (val != val) { fmt_str_padded(o, "nan", 3, width, left, ' '); return; }
    int neg = 0;
    if (val < 0.0) { neg = 1; val = -val; }
    if (val > 1e18) { fmt_str_padded(o, neg ? "-inf" : "inf", neg ? 4 : 3, width, left, ' '); return; }
    double scale = 1.0;
    for (int i = 0; i < prec; i++) scale *= 10.0;
    unsigned long long scaled = (unsigned long long)(val * scale + 0.5);
    unsigned long long ipart = (prec > 0) ? (scaled / (unsigned long long)scale) : scaled;
    unsigned long long fpart = (prec > 0) ? (scaled % (unsigned long long)scale) : 0;

    char buf[80];
    int p = 0;
    if (neg) buf[p++] = '-';
    char ibuf[32];
    int in = 0;
    if (ipart == 0) ibuf[in++] = '0';
    else while (ipart > 0 && in < 30) { ibuf[in++] = (char)('0' + (ipart % 10)); ipart /= 10; }
    for (int i = in - 1; i >= 0; i--) buf[p++] = ibuf[i];
    if (prec > 0) {
        buf[p++] = '.';
        char fbuf[16];
        for (int i = prec - 1; i >= 0; i--) {
            fbuf[i] = (char)('0' + (fpart % 10));
            fpart /= 10;
        }
        for (int i = 0; i < prec; i++) buf[p++] = fbuf[i];
    }
    fmt_str_padded(o, buf, p, width, left, zero_pad ? '0' : ' ');
}

int vsnprintf(char *str, size_t size, const char *fmt, va_list ap) {
    FmtOut o;
    o.buf = str;
    o.cap = size;
    o.pos = 0;

    for (const char *p = fmt; *p; p++) {
        if (*p != '%') { fmt_ch(&o, *p); continue; }
        p++;
        int left = 0, zero_pad = 0, width = 0, prec = -1, longs = 0;
        while (*p == '-' || *p == '0' || *p == '+' || *p == ' ') {
            if (*p == '-') left = 1;
            else if (*p == '0') zero_pad = 1;
            p++;
        }
        if (*p == '*') { width = va_arg(ap, int); p++; }
        else while (*p >= '0' && *p <= '9') { width = width * 10 + (*p - '0'); p++; }
        if (*p == '.') {
            p++;
            prec = 0;
            if (*p == '*') { prec = va_arg(ap, int); p++; }
            else while (*p >= '0' && *p <= '9') { prec = prec * 10 + (*p - '0'); p++; }
        }
        while (*p == 'l' || *p == 'z' || *p == 'h') {
            if (*p == 'l') longs++;
            else if (*p == 'z') longs = 2;
            p++;
        }
        char sp = *p;
        if (!sp) break;
        switch (sp) {
            case '%': fmt_ch(&o, '%'); break;
            case 'c': {
                char c = (char)va_arg(ap, int);
                fmt_str_padded(&o, &c, 1, width, left, ' ');
                break;
            }
            case 's': {
                const char *s = va_arg(ap, const char *);
                if (!s) s = "(null)";
                int len = (int)strlen(s);
                if (prec >= 0 && prec < len) len = prec;
                fmt_str_padded(&o, s, len, width, left, ' ');
                break;
            }
            case 'd':
            case 'i': {
                long long v = (longs >= 2) ? va_arg(ap, long long)
                            : (longs == 1) ? (long long)va_arg(ap, long)
                                           : (long long)va_arg(ap, int);
                int neg = v < 0;
                unsigned long long uv = neg ? (unsigned long long)(-(v + 1)) + 1ULL : (unsigned long long)v;
                fmt_uint(&o, uv, 10, 0, neg, width, left, zero_pad);
                break;
            }
            case 'u':
            case 'x':
            case 'X':
            case 'o': {
                unsigned long long v = (longs >= 2) ? va_arg(ap, unsigned long long)
                                     : (longs == 1) ? (unsigned long long)va_arg(ap, unsigned long)
                                                    : (unsigned long long)va_arg(ap, unsigned int);
                unsigned int base = (sp == 'u') ? 10 : (sp == 'o') ? 8 : 16;
                fmt_uint(&o, v, base, sp == 'X', 0, width, left, zero_pad);
                break;
            }
            case 'p': {
                uintptr_t pv = (uintptr_t)va_arg(ap, void *);
                fmt_ch(&o, '0');
                fmt_ch(&o, 'x');
                fmt_uint(&o, (unsigned long long)pv, 16, 0, 0, 0, 0, 0);
                break;
            }
            case 'f':
            case 'F':
            case 'g':
            case 'G': {
                double dv = va_arg(ap, double);
                fmt_double(&o, dv, prec, width, left, zero_pad);
                break;
            }
            default:
                fmt_ch(&o, '%');
                fmt_ch(&o, sp);
                break;
        }
    }
    if (o.buf && o.cap > 0) {
        o.buf[o.pos < o.cap ? o.pos : (o.cap - 1)] = '\0';
    }
    return (int)o.pos;
}

int snprintf(char *str, size_t size, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vsnprintf(str, size, fmt, ap);
    va_end(ap);
    return r;
}

int sprintf(char *str, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vsnprintf(str, 65536, fmt, ap);
    va_end(ap);
    return r;
}

int vfprintf(FILE *f, const char *fmt, va_list ap) {
    char stack_buf[1024];
    va_list ap2;
    va_copy(ap2, ap);
    int need = vsnprintf(stack_buf, sizeof(stack_buf), fmt, ap);
    if (need < 0) { va_end(ap2); return need; }
    if ((size_t)need < sizeof(stack_buf)) {
        va_end(ap2);
        fwrite(stack_buf, 1, (size_t)need, f);
        return need;
    }
    char *dyn = (char *)malloc((size_t)need + 1);
    if (!dyn) { va_end(ap2); return -1; }
    vsnprintf(dyn, (size_t)need + 1, fmt, ap2);
    va_end(ap2);
    fwrite(dyn, 1, (size_t)need, f);
    free(dyn);
    return need;
}

int fprintf(FILE *f, const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vfprintf(f, fmt, ap);
    va_end(ap);
    return r;
}

int printf(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    int r = vfprintf(stdout, fmt, ap);
    va_end(ap);
    return r;
}

/* =========================== SSE2 Math Library =========================== */

double fabs(double x) { return x < 0.0 ? -x : x; }

double floor(double x) {
    long long i = (long long)x;
    return (x < (double)i) ? (double)(i - 1) : (double)i;
}

double ceil(double x) {
    long long i = (long long)x;
    return (x > (double)i) ? (double)(i + 1) : (double)i;
}

double round(double x) {
    return x >= 0.0 ? floor(x + 0.5) : ceil(x - 0.5);
}

double fmod(double x, double y) {
    if (y == 0.0) return 0.0;
    long long q = (long long)(x / y);
    return x - (double)q * y;
}

double sqrt(double x) {
    if (x <= 0.0) return 0.0;
    double g = x > 1.0 ? x * 0.5 : 1.0;
    for (int i = 0; i < 40; i++) {
        double ng = 0.5 * (g + x / g);
        if (fabs(ng - g) <= 1e-15 * fabs(ng)) { g = ng; break; }
        g = ng;
    }
    return g;
}

double exp(double x) {
    if (x > 700.0) return 1e308;
    if (x < -700.0) return 0.0;
    int neg = 0;
    if (x < 0.0) { neg = 1; x = -x; }
    int k = (int)(x / 0.69314718055994530942);
    double r = x - (double)k * 0.69314718055994530942;
    double term = 1.0, sum = 1.0;
    for (int i = 1; i <= 20; i++) {
        term *= r / (double)i;
        sum += term;
    }
    double p2 = 1.0;
    for (int i = 0; i < k; i++) p2 *= 2.0;
    double res = sum * p2;
    return neg ? (1.0 / res) : res;
}

double log(double x) {
    if (x <= 0.0) return -1e308;
    int k = 0;
    while (x >= 2.0) { x *= 0.5; k++; }
    while (x < 0.5)  { x *= 2.0; k--; }
    double t = (x - 1.0) / (x + 1.0);
    double t2 = t * t;
    double term = t, sum = 0.0;
    for (int i = 1; i <= 31; i += 2) {
        sum += term / (double)i;
        term *= t2;
    }
    return 2.0 * sum + (double)k * 0.69314718055994530942;
}

double log10(double x) { return log(x) / 2.30258509299404568402; }

double pow(double x, double y) {
    if (y == 0.0) return 1.0;
    if (x == 0.0) return 0.0;
    long long yi = (long long)y;
    if ((double)yi == y && yi >= -64 && yi <= 64) {
        double base = x, acc = 1.0;
        long long e = yi < 0 ? -yi : yi;
        while (e > 0) {
            if (e & 1) acc *= base;
            base *= base;
            e >>= 1;
        }
        return yi < 0 ? (1.0 / acc) : acc;
    }
    if (x < 0.0) return 0.0;
    return exp(y * log(x));
}

double sin(double x) {
    double two_pi = 2.0 * M_PI;
    x = fmod(x, two_pi);
    if (x > M_PI) x -= two_pi;
    if (x < -M_PI) x += two_pi;
    double term = x, sum = x, x2 = x * x;
    for (int i = 1; i <= 14; i++) {
        term = -term * x2 / (double)((2 * i) * (2 * i + 1));
        sum += term;
    }
    return sum;
}

double cos(double x) { return sin(x + M_PI * 0.5); }
double tan(double x) { double c = cos(x); return c == 0.0 ? 0.0 : sin(x) / c; }
double hypot(double x, double y) { return sqrt(x * x + y * y); }

double atan(double x) {
    int neg = 0, inv = 0;
    if (x < 0.0) { neg = 1; x = -x; }
    if (x > 1.0) { inv = 1; x = 1.0 / x; }
    double r = x / (1.0 + sqrt(1.0 + x * x));
    double r2 = r * r, term = r, sum = r;
    for (int i = 1; i <= 16; i++) {
        term = -term * r2;
        sum += term / (double)(2 * i + 1);
    }
    double res = 2.0 * sum;
    if (inv) res = M_PI * 0.5 - res;
    return neg ? -res : res;
}

double atan2(double y, double x) {
    if (x > 0.0) return atan(y / x);
    if (x < 0.0 && y >= 0.0) return atan(y / x) + M_PI;
    if (x < 0.0 && y < 0.0)  return atan(y / x) - M_PI;
    if (y > 0.0) return M_PI * 0.5;
    if (y < 0.0) return -M_PI * 0.5;
    return 0.0;
}

/* =========================== C Runtime Entry =========================== */

int __wmos_crt_start(int argc, char **argv, char **envp) {
    g_envp = envp;
    int rc = main(argc, argv, envp);
    fflush(NULL);
    return rc;
}
