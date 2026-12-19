/*
 * WMOS v41.0.0 Copy-on-Write fork() Verification Program (/disk/bin/fork_test.elf)
 * Exercises direct Linux/WMOS x86_64 syscalls without libc fork/stdio dependencies:
 *   - SYS_WRITE  (1)
 *   - SYS_GETPID (39)
 *   - SYS_FORK   (57)
 *   - SYS_EXIT   (60)
 *   - SYS_WAIT4  (61)
 *
 * Verifies:
 *   1. Real CoW page sharing across fork() on both a dedicated .data page and stack page.
 *   2. Child mutating val from 0x11223344 -> 0x55667788 triggers #PF CoW allocation/copy
 *      without corrupting neighboring data on the copied 4 KiB page.
 *   3. Parent wait4() reaps child exit code 42 and observes parent's val STILL 0x11223344.
 *   4. Parent post-child write exercises ref_count == 1 in-place CoW promotion.
 *
 * Builds cleanly with either:
 *   "${MUSL_GCC}" ${BASELINE_CFLAGS} -static -no-pie user/fork_test.c -o dist/fork_test.elf
 *   gcc ${BASELINE_CFLAGS} -nostdlib -ffreestanding -static -no-pie \
 *       -fno-stack-protector -fno-asynchronous-unwind-tables -mno-sse \
 *       user/fork_test.c -o dist/fork_test.elf
 */

#include <stdint.h>

#define SYS_WRITE  1L
#define SYS_GETPID 39L
#define SYS_FORK   57L
#define SYS_EXIT   60L
#define SYS_WAIT4  61L

#define INITIAL_VAL 0x11223344U
#define CHILD_VAL   0x55667788U
#define GUARD_VAL   0xAABBCCDDU
#define PARENT_MARK 0xCAFEBABEU
#define CHILD_EXIT  42

static volatile uint32_t g_cow_page[1024] __attribute__((aligned(4096))) = {
    INITIAL_VAL,
    GUARD_VAL
};

static long sys_write(int fd, const char *buf, unsigned long len) {
    long ret;
    __asm__ volatile(
        "syscall"
        : "=a"(ret)
        : "a"(SYS_WRITE), "D"((long)fd), "S"(buf), "d"((long)len)
        : "rcx", "r11", "memory");
    return ret;
}

static long sys_getpid(void) {
    long ret;
    __asm__ volatile(
        "syscall"
        : "=a"(ret)
        : "a"(SYS_GETPID)
        : "rcx", "r11", "memory");
    return ret;
}

static long sys_fork(void) {
    long ret;
    __asm__ volatile(
        "syscall"
        : "=a"(ret)
        : "a"(SYS_FORK)
        : "rcx", "r11", "memory");
    return ret;
}

static __attribute__((noreturn)) void sys_exit(int code) {
    __asm__ volatile(
        "syscall"
        :
        : "a"(SYS_EXIT), "D"((long)code)
        : "rcx", "r11", "memory");
    for (;;) {}
}

static long sys_wait4(long pid, int *wstatus, int options, void *rusage) {
    long ret;
    register long r10 __asm__("r10") = (long)(uintptr_t)rusage;
    __asm__ volatile(
        "syscall"
        : "=a"(ret)
        : "a"(SYS_WAIT4), "D"(pid), "S"(wstatus), "d"((long)options), "r"(r10)
        : "rcx", "r11", "memory");
    return ret;
}

static char *append_str(char *p, const char *s) {
    while (*s) {
        *p++ = *s++;
    }
    return p;
}

static char *append_dec(char *p, long v) {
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

static char *append_hex32(char *p, uint32_t v) {
    static const char hex[] = "0123456789abcdef";
    for (int shift = 28; shift >= 0; shift -= 4) {
        *p++ = hex[(v >> shift) & 0xFU];
    }
    return p;
}

static void write_buf(const char *buf, const char *end) {
    (void)sys_write(1, buf, (unsigned long)(end - buf));
}

static int run_fork_cow_test(void) {
    volatile uint32_t stack_val = INITIAL_VAL;
    g_cow_page[0] = INITIAL_VAL;
    g_cow_page[1] = GUARD_VAL;

    long pid = sys_fork();
    if (pid < 0) {
        char out[96];
        char *cur = append_str(out, "FORK_COW_FAIL fork=");
        cur = append_dec(cur, pid);
        *cur++ = '\n';
        write_buf(out, cur);
        return 1;
    }

    if (pid == 0) {
        /* Child: mutate both .data page and stack variable to trigger real CoW faults */
        g_cow_page[0] = CHILD_VAL;
        stack_val = CHILD_VAL;

        uint32_t c_val = g_cow_page[0];
        uint32_t c_guard = g_cow_page[1];
        uint32_t c_stack = stack_val;
        long c_pid = sys_getpid();

        if (c_val != CHILD_VAL || c_guard != GUARD_VAL || c_stack != CHILD_VAL) {
            char err[128];
            char *cur = append_str(err, "FORK_COW_FAIL child_mismatch val=");
            cur = append_hex32(cur, c_val);
            cur = append_str(cur, " stack=");
            cur = append_hex32(cur, c_stack);
            *cur++ = '\n';
            write_buf(err, cur);
            sys_exit(2);
        }

        char msg[128];
        char *cur = append_str(msg, "FORK_COW_CHILD pid=");
        cur = append_dec(cur, c_pid);
        cur = append_str(cur, " val=");
        cur = append_hex32(cur, c_val);
        *cur++ = '\n';
        write_buf(msg, cur);
        sys_exit(CHILD_EXIT);
    }

    /* Parent: touch stack slot before SYS_WAIT4, then wait for child to finish */
    int wstatus = -1;
    long waited = sys_wait4(pid, &wstatus, 0, (void *)0);
    if (waited != pid) {
        char err[128];
        char *cur = append_str(err, "FORK_COW_FAIL wait4=");
        cur = append_dec(cur, waited);
        cur = append_str(cur, " expected=");
        cur = append_dec(cur, pid);
        *cur++ = '\n';
        write_buf(err, cur);
        return 3;
    }

    uint32_t p_val = g_cow_page[0];
    uint32_t p_guard = g_cow_page[1];
    uint32_t p_stack = stack_val;
    int exited_ok = ((wstatus & 0x7F) == 0);
    int child_status = (wstatus >> 8) & 0xFF;

    if (p_val != INITIAL_VAL || p_guard != GUARD_VAL || p_stack != INITIAL_VAL) {
        char err[160];
        char *cur = append_str(err, "FORK_COW_FAIL parent_corrupted val=");
        cur = append_hex32(cur, p_val);
        cur = append_str(cur, " stack=");
        cur = append_hex32(cur, p_stack);
        *cur++ = '\n';
        write_buf(err, cur);
        return 4;
    }

    if (!exited_ok || child_status != CHILD_EXIT) {
        char err[128];
        char *cur = append_str(err, "FORK_COW_FAIL child_status=");
        cur = append_dec(cur, child_status);
        cur = append_str(cur, " raw=");
        cur = append_dec(cur, wstatus);
        *cur++ = '\n';
        write_buf(err, cur);
        return 5;
    }

    /* Exercise ref_count == 1 in-place CoW promotion on parent's untouched .data page */
    g_cow_page[2] = PARENT_MARK;
    if (g_cow_page[0] != INITIAL_VAL || g_cow_page[2] != PARENT_MARK) {
        char err[96];
        char *cur = append_str(err, "FORK_COW_FAIL parent_promote_write\n");
        write_buf(err, cur);
        return 6;
    }

    char pass[128];
    char *cur = append_str(pass, "FORK_COW_PASS parent=");
    cur = append_hex32(cur, p_val);
    cur = append_str(cur, " child_status=");
    cur = append_dec(cur, child_status);
    *cur++ = '\n';
    write_buf(pass, cur);
    return 0;
}

#if defined(__STDC_HOSTED__) && __STDC_HOSTED__ == 1
int main(void) {
    return run_fork_cow_test();
}
#else
void _start(void) {
    sys_exit(run_fork_cow_test());
}
#endif
