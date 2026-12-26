#ifndef _WMOS_SDK_H
#define _WMOS_SDK_H
#if defined(__GNUC__) && !defined(__TINYC__) && defined(__x86_64__) && !defined(_WIN32) && !defined(_WMOS_LIBC_BUILD)
#include <errno.h>
#include <stdint.h>
static inline int wmos_spawn(const char *path, char *const argv[]) {
    long ret = 450L;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"((long)(uintptr_t)path), "S"((long)(uintptr_t)argv)
        : "rcx", "r11", "memory"
    );
    if (ret < 0 && ret > -4096) {
        errno = (int)(-ret);
        return -1;
    }
    return (int)ret;
}
static inline long wmos_uptime(void) {
    long ret = 96L;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(0L)
        : "rcx", "r11", "memory"
    );
    return ret;
}
#else
int  wmos_spawn(const char *path, char *const argv[]);
long wmos_uptime(void);
#endif
#endif
