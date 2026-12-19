/*
 * WMOS v37.0.0 Freestanding Dynamically-Linked PIE Executable (dyn_demo.elf)
 * Compiled with: gcc -march=x86-64 -mno-sse3 -fPIC -pie -nostdlib -Wl,--hash-style=both
 *                user/dyn_demo.c -Ldist -lwmos_math -o dist/dyn_demo.elf
 * Proves real ELF64 ET_DYN loading, CSPRNG ASLR, DT_NEEDED lookup of /disk/lib/libwmos_math.so,
 * and GOT/PLT dynamic symbol resolution inside WMOS Ring-3.
 */

extern long wmos_add(long a, long b);
extern long wmos_mul(long a, long b);
extern long wmos_fib(int n);
extern const char *wmos_lib_version(void);

static long sys_write(int fd, const char *buf, unsigned long len) {
    long ret;
    __asm__ volatile(
        "syscall"
        : "=a"(ret)
        : "a"(1L), "D"((long)fd), "S"(buf), "d"((long)len)
        : "rcx", "r11", "memory");
    return ret;
}

static void sys_exit(int code) {
    __asm__ volatile(
        "syscall"
        :
        : "a"(231L), "D"((long)code)
        : "rcx", "r11", "memory");
    for (;;) {}
}

static char *append_str(char *p, const char *s) {
    while (*s) *p++ = *s++;
    return p;
}

static char *append_long(char *p, long v) {
    char tmp[32];
    int n = 0;
    if (v < 0) {
        *p++ = '-';
        v = -v;
    }
    if (v == 0) {
        *p++ = '0';
        return p;
    }
    while (v > 0 && n < 30) {
        tmp[n++] = (char)('0' + (v % 10));
        v /= 10;
    }
    while (n > 0) {
        *p++ = tmp[--n];
    }
    return p;
}

void _start(void) {
    const char *ver = wmos_lib_version();
    long s = wmos_add(17, 25);
    long p = wmos_mul(12, 12);
    long f = wmos_fib(10);

    char out[128];
    char *cur = out;
    if (s != 42 || p != 144 || f != 55) {
        cur = append_str(cur, "DYN_SO_FAIL\n");
        sys_write(1, out, (unsigned long)(cur - out));
        sys_exit(1);
    }

    cur = append_str(cur, "DYN_SO_PASS lib=");
    cur = append_str(cur, ver);
    cur = append_str(cur, " add=");
    cur = append_long(cur, s);
    cur = append_str(cur, " mul=");
    cur = append_long(cur, p);
    cur = append_str(cur, " fib10=");
    cur = append_long(cur, f);
    *cur++ = '\n';
    sys_write(1, out, (unsigned long)(cur - out));
    sys_exit(0);
}
