/*
 * WMOS Real Third-Party OSS POSIX Runtime Certification Suite (oss_posix_cert.c)
 *
 * Standalone ISO C99 program (zero floating-point operations, zero Linux-only
 * libc headers) that builds cleanly with both:
 *   - Baseline x86-64-v1 static musl-gcc (for WMOS Ring-3 & Linux x86_64)
 *   - Host gcc -std=c99 -O2 -march=x86-64 -Wall -Wextra -Werror
 *
 * Verifies 5 foundational POSIX runtime invariants required by real upstream
 * Linux/POSIX open-source workloads (shells, build tools, runtimes, codecs):
 *   1. fork() + waitpid()/wait4() exit status reaping & CoW memory isolation
 *   2. Multi-stage pipe() + poll() non-blocking readiness & chunked FNV-1a stream
 *   3. rt_sigaction (SIGUSR1 + SIGUSR2) delivery, nested handler reentrancy,
 *      sigprocmask deferred delivery & clean rt_sigreturn
 *   4. mmap(MAP_PRIVATE | MAP_ANONYMOUS) + mprotect(PROT_READ -> PROT_READ|PROT_WRITE)
 *      + munmap lifecycle (both eager and demand-paged anonymous regions)
 *   5. dup()/dup2() descriptor redirection + lseek() + pread64() random file access
 *
 * Output contract (Linux x86_64 / WMOS Ring-3):
 *   OSS_POSIX_CERT_PASS checks=5 failed=0
 */

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

/* Linux x86_64 syscall numbers (matching Linux UAPI and kernel/src/arch/syscall.rs) */
#define CERT_SYS_READ          0
#define CERT_SYS_WRITE         1
#define CERT_SYS_OPEN          2
#define CERT_SYS_CLOSE         3
#define CERT_SYS_POLL          7
#define CERT_SYS_LSEEK         8
#define CERT_SYS_MMAP          9
#define CERT_SYS_MPROTECT      10
#define CERT_SYS_MUNMAP        11
#define CERT_SYS_RT_SIGACTION  13
#define CERT_SYS_RT_SIGPROCMASK 14
#define CERT_SYS_RT_SIGRETURN  15
#define CERT_SYS_PREAD64       17
#define CERT_SYS_PIPE          22
#define CERT_SYS_DUP           32
#define CERT_SYS_DUP2          33
#define CERT_SYS_GETPID        39
#define CERT_SYS_FORK          57
#define CERT_SYS_EXIT          60
#define CERT_SYS_WAIT4         61
#define CERT_SYS_KILL          62
#define CERT_SYS_UNLINK        87

/* Linux x86_64 ABI constants */
#define CERT_PROT_READ         0x1
#define CERT_PROT_WRITE        0x2
#define CERT_MAP_PRIVATE       0x02
#define CERT_MAP_ANONYMOUS     0x20

#define CERT_O_RDONLY          0x0
#define CERT_O_RDWR            0x2
#define CERT_O_CREAT           0x40
#define CERT_O_TRUNC           0x200

#define CERT_SEEK_SET          0
#define CERT_SEEK_CUR          1
#define CERT_SEEK_END          2

#define CERT_POLLIN            0x0001
#define CERT_POLLOUT           0x0004
#define CERT_POLLHUP           0x0010

#define CERT_SIGUSR1           10
#define CERT_SIGUSR2           12
#define CERT_SA_RESTORER       0x04000000ULL
#define CERT_SIG_BLOCK         0
#define CERT_SIG_UNBLOCK       1

#define CERT_ECHILD            (-10)
#define CERT_PAGE_SIZE         4096ULL
#define CERT_EXPECTED_CHECKS   5
#define CERT_TMP_PATH          "/tmp/oss_posix_cert.tmp"

/* FNV-1a 64-bit integer hash constants */
#define CERT_FNV1A_OFFSET      14695981039346656037ULL
#define CERT_FNV1A_PRIME       1099511628211ULL

/* Linux x86_64 kernel ABI structures */
struct cert_pollfd {
    int32_t fd;
    int16_t events;
    int16_t revents;
};

struct cert_sigaction {
    void (*sa_handler)(int);
    uint64_t sa_flags;
    void (*sa_restorer)(void);
    uint64_t sa_mask;
};

struct cert_ctx {
    int checks;
    int failed;
};

/* Compile-time ISO C99 ABI layout assertions (checked on all platforms) */
#define CERT_STATIC_ASSERT(name, cond) \
    typedef char cert_static_assert_##name[(cond) ? 1 : -1]

CERT_STATIC_ASSERT(pollfd_size, sizeof(struct cert_pollfd) == 8);
CERT_STATIC_ASSERT(pollfd_events_off, offsetof(struct cert_pollfd, events) == 4);
CERT_STATIC_ASSERT(pollfd_revents_off, offsetof(struct cert_pollfd, revents) == 6);
CERT_STATIC_ASSERT(sigaction_size, sizeof(struct cert_sigaction) == 32);
CERT_STATIC_ASSERT(sigaction_flags_off, offsetof(struct cert_sigaction, sa_flags) == 8);
CERT_STATIC_ASSERT(sigaction_restorer_off, offsetof(struct cert_sigaction, sa_restorer) == 16);
CERT_STATIC_ASSERT(sigaction_mask_off, offsetof(struct cert_sigaction, sa_mask) == 24);
CERT_STATIC_ASSERT(u64_size, sizeof(uint64_t) == 8);

static uint64_t cert_fnv1a_update(uint64_t hash, const uint8_t *data, size_t len) {
    size_t i;
    for (i = 0; i < len; i++) {
        hash ^= (uint64_t)data[i];
        hash *= CERT_FNV1A_PRIME;
    }
    return hash;
}

static void cert_fill_chunk(uint8_t *buf, size_t len, uint32_t seq) {
    size_t i;
    for (i = 0; i < len; i++) {
        uint32_t v = (seq * 37U + (uint32_t)i * 13U + 0xA5U) & 0xFFU;
        buf[i] = (uint8_t)v;
    }
}

static void cert_transform_chunk(uint8_t *dst, const uint8_t *src, size_t len, uint32_t stage_key) {
    size_t i;
    for (i = 0; i < len; i++) {
        uint8_t b = (uint8_t)(src[i] ^ (uint8_t)((stage_key + (uint32_t)i) & 0xFFU));
        dst[i] = (uint8_t)((b << 3) | (b >> 5));
    }
}

static void cert_record(struct cert_ctx *ctx, const char *name, int ok, int64_t detail) {
    ctx->checks += 1;
    if (!ok) {
        ctx->failed += 1;
        printf("OSS_POSIX_CERT_CHECK name=%s status=FAIL detail=%d\n", name, (int)detail);
    } else {
        printf("OSS_POSIX_CERT_CHECK name=%s status=OK detail=%d\n", name, (int)detail);
    }
}

#if defined(__linux__) && defined(__x86_64__)

/* Prologue-free x86_64 rt_sigreturn trampoline matching Linux UAPI & WMOS signal.rs */
extern void cert_sig_restorer(void);
__asm__(
    ".text\n"
    ".globl cert_sig_restorer\n"
    ".align 16\n"
    "cert_sig_restorer:\n"
    "    mov $15, %rax\n"
    "    syscall\n"
);

static int64_t cert_syscall0(int64_t n) {
    int64_t ret = n;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        :
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t cert_syscall1(int64_t n, int64_t a1) {
    int64_t ret = n;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(a1)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t cert_syscall2(int64_t n, int64_t a1, int64_t a2) {
    int64_t ret = n;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(a1), "S"(a2)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t cert_syscall3(int64_t n, int64_t a1, int64_t a2, int64_t a3) {
    int64_t ret = n;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(a1), "S"(a2), "d"(a3)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t cert_syscall4(int64_t n, int64_t a1, int64_t a2, int64_t a3, int64_t a4) {
    int64_t ret = n;
    register int64_t r10 __asm__("r10") = a4;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(a1), "S"(a2), "d"(a3), "r"(r10)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t cert_syscall6(int64_t n, int64_t a1, int64_t a2, int64_t a3,
                             int64_t a4, int64_t a5, int64_t a6) {
    int64_t ret = n;
    register int64_t r10 __asm__("r10") = a4;
    register int64_t r8  __asm__("r8")  = a5;
    register int64_t r9  __asm__("r9")  = a6;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(a1), "S"(a2), "d"(a3), "r"(r10), "r"(r8), "r"(r9)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static __attribute__((noreturn)) void cert_sys_exit(int code) {
    (void)cert_syscall1(CERT_SYS_EXIT, (int64_t)code);
    for (;;) {
    }
}

static int64_t cert_ptr(const void *p) {
    return (int64_t)(uintptr_t)p;
}

static int cert_is_err(int64_t rc) {
    return (rc < 0 && rc >= -4095);
}

static int64_t cert_write_all(int32_t fd, const uint8_t *buf, size_t len) {
    size_t done = 0;
    while (done < len) {
        int64_t n = cert_syscall3(CERT_SYS_WRITE, (int64_t)fd,
                                  cert_ptr(buf + done), (int64_t)(len - done));
        if (n <= 0) {
            return (n < 0) ? n : -1;
        }
        done += (size_t)n;
    }
    return (int64_t)done;
}

static int64_t cert_read_all(int32_t fd, uint8_t *buf, size_t len) {
    size_t done = 0;
    while (done < len) {
        int64_t n = cert_syscall3(CERT_SYS_READ, (int64_t)fd,
                                  cert_ptr(buf + done), (int64_t)(len - done));
        if (n <= 0) {
            return (n < 0) ? n : (int64_t)done;
        }
        done += (size_t)n;
    }
    return (int64_t)done;
}

/* --------------------------------------------------------------------------
 * Check 1: fork() + waitpid()/wait4() exit status & CoW memory isolation
 * -------------------------------------------------------------------------- */
#define COW_PARENT_SEED  0x11223344U
#define COW_GUARD_A      0xAABBCCDDU
#define COW_GUARD_B      0x55AA55AAU
#define COW_CHILD1_VAL   0x66778899U
#define COW_CHILD2_VAL   0xDEADBEEFU
#define COW_PARENT_PROMO 0xCAFEBABEU
#define COW_EXIT_1       42
#define COW_EXIT_2       73

static volatile uint32_t g_cow_page[1024] __attribute__((aligned(4096))) = {
    COW_PARENT_SEED,
    COW_GUARD_A
};

static int check_fork_cow_waitpid(int64_t *out_detail) {
    volatile uint32_t stack_token = COW_PARENT_SEED;
    g_cow_page[0] = COW_PARENT_SEED;
    g_cow_page[1] = COW_GUARD_A;
    g_cow_page[512] = COW_PARENT_SEED;
    g_cow_page[1023] = COW_GUARD_B;

    /* Flush libc stdout before fork so children never duplicate buffered output */
    fflush(stdout);

    int64_t pid1 = cert_syscall0(CERT_SYS_FORK);
    if (pid1 < 0) {
        *out_detail = pid1;
        return 0;
    }
    if (pid1 == 0) {
        g_cow_page[0] = COW_CHILD1_VAL;
        g_cow_page[512] = COW_CHILD1_VAL ^ 0xFFU;
        stack_token = COW_CHILD1_VAL;
        if (g_cow_page[0] != COW_CHILD1_VAL ||
            g_cow_page[1] != COW_GUARD_A ||
            g_cow_page[512] != (COW_CHILD1_VAL ^ 0xFFU) ||
            g_cow_page[1023] != COW_GUARD_B ||
            stack_token != COW_CHILD1_VAL) {
            cert_sys_exit(91);
        }
        cert_sys_exit(COW_EXIT_1);
    }

    int32_t status1 = -1;
    int64_t reap1 = cert_syscall4(CERT_SYS_WAIT4, pid1, cert_ptr(&status1), 0, 0);
    if (reap1 != pid1) {
        *out_detail = reap1;
        return 0;
    }
    if ((status1 & 0x7F) != 0 || ((status1 >> 8) & 0xFF) != COW_EXIT_1) {
        *out_detail = (int64_t)status1;
        return 0;
    }
    if (g_cow_page[0] != COW_PARENT_SEED ||
        g_cow_page[1] != COW_GUARD_A ||
        g_cow_page[512] != COW_PARENT_SEED ||
        g_cow_page[1023] != COW_GUARD_B ||
        stack_token != COW_PARENT_SEED) {
        *out_detail = -101;
        return 0;
    }

    /* Second child verifies wildcard waitpid(-1) reaping and independent exit code */
    fflush(stdout);
    int64_t pid2 = cert_syscall0(CERT_SYS_FORK);
    if (pid2 < 0) {
        *out_detail = pid2;
        return 0;
    }
    if (pid2 == 0) {
        g_cow_page[0] = COW_CHILD2_VAL;
        stack_token = COW_CHILD2_VAL;
        if (g_cow_page[0] != COW_CHILD2_VAL ||
            g_cow_page[1] != COW_GUARD_A ||
            stack_token != COW_CHILD2_VAL) {
            cert_sys_exit(92);
        }
        cert_sys_exit(COW_EXIT_2);
    }

    int32_t status2 = -1;
    int64_t reap2 = cert_syscall4(CERT_SYS_WAIT4, -1, cert_ptr(&status2), 0, 0);
    if (reap2 != pid2) {
        *out_detail = reap2;
        return 0;
    }
    if ((status2 & 0x7F) != 0 || ((status2 >> 8) & 0xFF) != COW_EXIT_2) {
        *out_detail = (int64_t)status2;
        return 0;
    }
    if (g_cow_page[0] != COW_PARENT_SEED || stack_token != COW_PARENT_SEED) {
        *out_detail = -102;
        return 0;
    }

    /* Confirm already-reaped PID returns ECHILD and parent post-reap write works */
    int32_t dummy_status = 0;
    int64_t reap_again = cert_syscall4(CERT_SYS_WAIT4, pid1, cert_ptr(&dummy_status), 0, 0);
    if (reap_again != CERT_ECHILD) {
        *out_detail = reap_again;
        return 0;
    }

    g_cow_page[0] = COW_PARENT_PROMO;
    if (g_cow_page[0] != COW_PARENT_PROMO || g_cow_page[1] != COW_GUARD_A) {
        *out_detail = -103;
        return 0;
    }

    *out_detail = COW_EXIT_1 + COW_EXIT_2;
    return 1;
}

/* --------------------------------------------------------------------------
 * Check 2: Multi-stage pipe() + poll() readiness & chunked FNV-1a integrity
 * -------------------------------------------------------------------------- */
#define PIPE_CHUNKS      16U
#define PIPE_CHUNK_BYTES 64U

static int check_pipe_poll_fnv1a(int64_t *out_detail) {
    int32_t stage1[2] = { -1, -1 };
    int32_t stage2[2] = { -1, -1 };
    int ok = 0;
    int64_t err_code = 0;

    int64_t rc1 = cert_syscall1(CERT_SYS_PIPE, cert_ptr(stage1));
    int64_t rc2 = cert_syscall1(CERT_SYS_PIPE, cert_ptr(stage2));
    if (rc1 != 0 || rc2 != 0 || stage1[0] < 3 || stage1[1] < 3 ||
        stage2[0] < 3 || stage2[1] < 3) {
        err_code = (rc1 != 0) ? rc1 : rc2;
        goto cleanup;
    }

    /* Empty pipes: read ends not POLLIN, write ends ready with POLLOUT */
    {
        struct cert_pollfd pfds[4];
        pfds[0].fd = stage1[0]; pfds[0].events = CERT_POLLIN;  pfds[0].revents = 0;
        pfds[1].fd = stage2[0]; pfds[1].events = CERT_POLLIN;  pfds[1].revents = 0;
        pfds[2].fd = stage1[1]; pfds[2].events = CERT_POLLOUT; pfds[2].revents = 0;
        pfds[3].fd = stage2[1]; pfds[3].events = CERT_POLLOUT; pfds[3].revents = 0;
        int64_t pr = cert_syscall3(CERT_SYS_POLL, cert_ptr(pfds), 4, 0);
        if (pr != 2 ||
            (pfds[0].revents & CERT_POLLIN) != 0 ||
            (pfds[1].revents & CERT_POLLIN) != 0 ||
            (pfds[2].revents & CERT_POLLOUT) == 0 ||
            (pfds[3].revents & CERT_POLLOUT) == 0) {
            err_code = (pr < 0) ? pr : -201;
            goto cleanup;
        }
    }

    /* Stream 16 x 64B = 1024B through two cascaded pipe stages with poll() gating */
    {
        uint64_t expected_hash = CERT_FNV1A_OFFSET;
        uint64_t observed_hash = CERT_FNV1A_OFFSET;
        uint32_t chunk;
        uint8_t src_buf[PIPE_CHUNK_BYTES];
        uint8_t mid_buf[PIPE_CHUNK_BYTES];
        uint8_t xform_buf[PIPE_CHUNK_BYTES];
        uint8_t sink_buf[PIPE_CHUNK_BYTES];

        for (chunk = 0; chunk < PIPE_CHUNKS; chunk++) {
            struct cert_pollfd p;
            cert_fill_chunk(src_buf, PIPE_CHUNK_BYTES, chunk);
            cert_transform_chunk(xform_buf, src_buf, PIPE_CHUNK_BYTES, 0x5AU + chunk);
            expected_hash = cert_fnv1a_update(expected_hash, xform_buf, PIPE_CHUNK_BYTES);

            if (cert_write_all(stage1[1], src_buf, PIPE_CHUNK_BYTES) != (int64_t)PIPE_CHUNK_BYTES) {
                err_code = -202;
                goto cleanup;
            }

            p.fd = stage1[0];
            p.events = CERT_POLLIN;
            p.revents = 0;
            if (cert_syscall3(CERT_SYS_POLL, cert_ptr(&p), 1, 0) != 1 ||
                (p.revents & CERT_POLLIN) == 0) {
                err_code = -203;
                goto cleanup;
            }
            if (cert_read_all(stage1[0], mid_buf, PIPE_CHUNK_BYTES) != (int64_t)PIPE_CHUNK_BYTES) {
                err_code = -204;
                goto cleanup;
            }

            cert_transform_chunk(xform_buf, mid_buf, PIPE_CHUNK_BYTES, 0x5AU + chunk);
            p.fd = stage2[1];
            p.events = CERT_POLLOUT;
            p.revents = 0;
            if (cert_syscall3(CERT_SYS_POLL, cert_ptr(&p), 1, 0) != 1 ||
                (p.revents & CERT_POLLOUT) == 0) {
                err_code = -205;
                goto cleanup;
            }
            if (cert_write_all(stage2[1], xform_buf, PIPE_CHUNK_BYTES) != (int64_t)PIPE_CHUNK_BYTES) {
                err_code = -206;
                goto cleanup;
            }

            p.fd = stage2[0];
            p.events = CERT_POLLIN;
            p.revents = 0;
            if (cert_syscall3(CERT_SYS_POLL, cert_ptr(&p), 1, 0) != 1 ||
                (p.revents & CERT_POLLIN) == 0) {
                err_code = -207;
                goto cleanup;
            }
            if (cert_read_all(stage2[0], sink_buf, PIPE_CHUNK_BYTES) != (int64_t)PIPE_CHUNK_BYTES) {
                err_code = -208;
                goto cleanup;
            }
            observed_hash = cert_fnv1a_update(observed_hash, sink_buf, PIPE_CHUNK_BYTES);
        }

        if (observed_hash != expected_hash) {
            err_code = -209;
            goto cleanup;
        }
    }

    /* Closing write ends must surface POLLHUP on both stage read ends */
    (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)stage1[1]);
    stage1[1] = -1;
    (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)stage2[1]);
    stage2[1] = -1;
    {
        struct cert_pollfd hup[2];
        hup[0].fd = stage1[0]; hup[0].events = CERT_POLLIN; hup[0].revents = 0;
        hup[1].fd = stage2[0]; hup[1].events = CERT_POLLIN; hup[1].revents = 0;
        int64_t pr = cert_syscall3(CERT_SYS_POLL, cert_ptr(hup), 2, 0);
        if (pr != 2 ||
            (hup[0].revents & CERT_POLLHUP) == 0 ||
            (hup[1].revents & CERT_POLLHUP) == 0) {
            err_code = (pr < 0) ? pr : -210;
            goto cleanup;
        }
    }

    ok = 1;
    err_code = (int64_t)(PIPE_CHUNKS * PIPE_CHUNK_BYTES);

cleanup:
    if (stage1[0] >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)stage1[0]);
    if (stage1[1] >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)stage1[1]);
    if (stage2[0] >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)stage2[0]);
    if (stage2[1] >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)stage2[1]);
    *out_detail = err_code;
    return ok;
}

/* --------------------------------------------------------------------------
 * Check 3: sigaction (SIGUSR1 + SIGUSR2), reentrancy counter & clean return
 * -------------------------------------------------------------------------- */
static volatile int64_t g_sig_pid = 0;
static volatile int32_t g_sig_depth = 0;
static volatile int32_t g_sig_max_depth = 0;
static volatile int32_t g_sigusr1_hits = 0;
static volatile int32_t g_sigusr2_hits = 0;
static volatile int32_t g_sig_nested_rc = -1;
static volatile int32_t g_sig_trace_len = 0;
static volatile int32_t g_sig_trace[8];

static void cert_sig_handler(int sig) {
    int32_t d = g_sig_depth + 1;
    g_sig_depth = d;
    if (d > g_sig_max_depth) {
        g_sig_max_depth = d;
    }
    if (g_sig_trace_len < 8) {
        g_sig_trace[g_sig_trace_len] = (int32_t)sig;
        g_sig_trace_len = g_sig_trace_len + 1;
    }

    if (sig == CERT_SIGUSR1) {
        g_sigusr1_hits = g_sigusr1_hits + 1;
        /* Trigger nested SIGUSR2 delivery inside SIGUSR1 to verify reentrant frames */
        if (g_sigusr1_hits == 1 && g_sig_pid > 0) {
            int64_t rc = cert_syscall2(CERT_SYS_KILL, g_sig_pid, CERT_SIGUSR2);
            g_sig_nested_rc = (int32_t)rc;
        }
    } else if (sig == CERT_SIGUSR2) {
        g_sigusr2_hits = g_sigusr2_hits + 1;
    }

    g_sig_depth = g_sig_depth - 1;
}

static int check_sigaction_reentrancy(int64_t *out_detail) {
    struct cert_sigaction act1;
    struct cert_sigaction act2;
    struct cert_sigaction old1;
    struct cert_sigaction old2;
    int64_t pid;
    int64_t rc;
    uint64_t mask_usr2;
    uint64_t old_mask;
    volatile uint32_t sentinel_a = 0x13579BDFU;
    volatile uint32_t sentinel_b = 0x2468ACE0U;

    g_sig_depth = 0;
    g_sig_max_depth = 0;
    g_sigusr1_hits = 0;
    g_sigusr2_hits = 0;
    g_sig_nested_rc = -1;
    g_sig_trace_len = 0;

    pid = cert_syscall0(CERT_SYS_GETPID);
    if (pid <= 0) {
        *out_detail = pid;
        return 0;
    }
    g_sig_pid = pid;

    memset(&act1, 0, sizeof(act1));
    memset(&act2, 0, sizeof(act2));
    memset(&old1, 0, sizeof(old1));
    memset(&old2, 0, sizeof(old2));

    act1.sa_handler = cert_sig_handler;
    act1.sa_flags = CERT_SA_RESTORER;
    act1.sa_restorer = cert_sig_restorer;
    act1.sa_mask = 0ULL;

    act2.sa_handler = cert_sig_handler;
    act2.sa_flags = CERT_SA_RESTORER;
    act2.sa_restorer = cert_sig_restorer;
    act2.sa_mask = 0ULL;

    rc = cert_syscall4(CERT_SYS_RT_SIGACTION, CERT_SIGUSR1, cert_ptr(&act1),
                       cert_ptr(&old1), (int64_t)sizeof(uint64_t));
    if (rc != 0) {
        *out_detail = rc;
        return 0;
    }
    rc = cert_syscall4(CERT_SYS_RT_SIGACTION, CERT_SIGUSR2, cert_ptr(&act2),
                       cert_ptr(&old2), (int64_t)sizeof(uint64_t));
    if (rc != 0) {
        *out_detail = rc;
        return 0;
    }

    /* Phase A: Deliver SIGUSR1 which nests SIGUSR2 and unwinds both signal frames */
    rc = cert_syscall2(CERT_SYS_KILL, pid, CERT_SIGUSR1);
    if (rc != 0) {
        *out_detail = rc;
        return 0;
    }
    if (g_sigusr1_hits != 1 || g_sigusr2_hits != 1 || g_sig_nested_rc != 0 ||
        g_sig_max_depth != 2 || g_sig_depth != 0 ||
        g_sig_trace_len != 2 ||
        g_sig_trace[0] != CERT_SIGUSR1 || g_sig_trace[1] != CERT_SIGUSR2) {
        *out_detail = -301;
        return 0;
    }

    /* Phase B: Block SIGUSR2, queue it, confirm deferred, then unblock to deliver */
    mask_usr2 = 1ULL << (CERT_SIGUSR2 - 1);
    old_mask = 0ULL;
    rc = cert_syscall4(CERT_SYS_RT_SIGPROCMASK, CERT_SIG_BLOCK, cert_ptr(&mask_usr2),
                       cert_ptr(&old_mask), (int64_t)sizeof(uint64_t));
    if (rc != 0) {
        *out_detail = rc;
        return 0;
    }
    rc = cert_syscall2(CERT_SYS_KILL, pid, CERT_SIGUSR2);
    if (rc != 0 || g_sigusr2_hits != 1) {
        *out_detail = (rc != 0) ? rc : -302;
        return 0;
    }
    rc = cert_syscall4(CERT_SYS_RT_SIGPROCMASK, CERT_SIG_UNBLOCK, cert_ptr(&mask_usr2),
                       0, (int64_t)sizeof(uint64_t));
    if (rc != 0) {
        *out_detail = rc;
        return 0;
    }

    if (g_sigusr1_hits != 1 || g_sigusr2_hits != 2 || g_sig_depth != 0 ||
        g_sig_trace_len != 3 || g_sig_trace[2] != CERT_SIGUSR2 ||
        sentinel_a != 0x13579BDFU || sentinel_b != 0x2468ACE0U) {
        *out_detail = -303;
        return 0;
    }

    /* Restore previous dispositions cleanly */
    (void)cert_syscall4(CERT_SYS_RT_SIGACTION, CERT_SIGUSR1, cert_ptr(&old1),
                        0, (int64_t)sizeof(uint64_t));
    (void)cert_syscall4(CERT_SYS_RT_SIGACTION, CERT_SIGUSR2, cert_ptr(&old2),
                        0, (int64_t)sizeof(uint64_t));

    *out_detail = (int64_t)(g_sigusr1_hits + g_sigusr2_hits);
    return 1;
}

/* --------------------------------------------------------------------------
 * Check 4: mmap(MAP_PRIVATE|MAP_ANONYMOUS) + mprotect(RO -> RW -> RO) + munmap
 * -------------------------------------------------------------------------- */
static int verify_anon_region_prot(size_t map_len, uint32_t seed, int64_t *out_err) {
    int64_t addr_rc = cert_syscall6(
        CERT_SYS_MMAP,
        0,
        (int64_t)map_len,
        CERT_PROT_READ,
        CERT_MAP_PRIVATE | CERT_MAP_ANONYMOUS,
        -1,
        0
    );
    if (cert_is_err(addr_rc) || addr_rc == 0) {
        *out_err = addr_rc;
        return 0;
    }

    volatile uint8_t *p = (volatile uint8_t *)(uintptr_t)addr_rc;
    size_t pages = map_len / (size_t)CERT_PAGE_SIZE;
    size_t pg;

    /* Newly mapped anonymous memory must read zero under PROT_READ */
    for (pg = 0; pg < pages; pg++) {
        size_t base = pg * (size_t)CERT_PAGE_SIZE;
        if (p[base] != 0U || p[base + 4095U] != 0U) {
            (void)cert_syscall2(CERT_SYS_MUNMAP, addr_rc, (int64_t)map_len);
            *out_err = -401;
            return 0;
        }
    }

    /* Upgrade PROT_READ -> PROT_READ | PROT_WRITE */
    int64_t mp_rw = cert_syscall3(CERT_SYS_MPROTECT, addr_rc, (int64_t)map_len,
                                  CERT_PROT_READ | CERT_PROT_WRITE);
    if (mp_rw != 0) {
        (void)cert_syscall2(CERT_SYS_MUNMAP, addr_rc, (int64_t)map_len);
        *out_err = mp_rw;
        return 0;
    }

    uint64_t written_hash = CERT_FNV1A_OFFSET;
    for (pg = 0; pg < pages; pg++) {
        uint8_t page_sample[64];
        size_t base = pg * (size_t)CERT_PAGE_SIZE;
        size_t i;
        cert_fill_chunk(page_sample, sizeof(page_sample), seed + (uint32_t)pg);
        for (i = 0; i < sizeof(page_sample); i++) {
            p[base + i] = page_sample[i];
        }
        p[base + 4095U] = (uint8_t)((seed + (uint32_t)pg) ^ 0x5AU);
        written_hash = cert_fnv1a_update(written_hash, page_sample, sizeof(page_sample));
    }

    /* Transition back to PROT_READ and verify page data persists unmodified */
    int64_t mp_ro = cert_syscall3(CERT_SYS_MPROTECT, addr_rc, (int64_t)map_len, CERT_PROT_READ);
    if (mp_ro != 0) {
        (void)cert_syscall2(CERT_SYS_MUNMAP, addr_rc, (int64_t)map_len);
        *out_err = mp_ro;
        return 0;
    }

    uint64_t read_hash = CERT_FNV1A_OFFSET;
    for (pg = 0; pg < pages; pg++) {
        uint8_t verify_buf[64];
        size_t base = pg * (size_t)CERT_PAGE_SIZE;
        size_t i;
        for (i = 0; i < sizeof(verify_buf); i++) {
            verify_buf[i] = p[base + i];
        }
        if (p[base + 4095U] != (uint8_t)((seed + (uint32_t)pg) ^ 0x5AU)) {
            (void)cert_syscall2(CERT_SYS_MUNMAP, addr_rc, (int64_t)map_len);
            *out_err = -402;
            return 0;
        }
        read_hash = cert_fnv1a_update(read_hash, verify_buf, sizeof(verify_buf));
    }

    int64_t unmap_rc = cert_syscall2(CERT_SYS_MUNMAP, addr_rc, (int64_t)map_len);
    if (unmap_rc != 0 || read_hash != written_hash) {
        *out_err = (unmap_rc != 0) ? unmap_rc : -403;
        return 0;
    }
    return 1;
}

static int check_mmap_mprotect_munmap(int64_t *out_detail) {
    int64_t err = 0;
    /* 8 KiB eager anonymous mapping + 16 KiB demand-paged anonymous VMA */
    if (!verify_anon_region_prot(2U * (size_t)CERT_PAGE_SIZE, 11U, &err)) {
        *out_detail = err;
        return 0;
    }
    if (!verify_anon_region_prot(4U * (size_t)CERT_PAGE_SIZE, 29U, &err)) {
        *out_detail = err;
        return 0;
    }
    *out_detail = 6;
    return 1;
}

/* --------------------------------------------------------------------------
 * Check 5: dup()/dup2() descriptor redirection + lseek() + pread64() access
 * -------------------------------------------------------------------------- */
static int check_dup_lseek_pread(int64_t *out_detail) {
    const char payload[65] =
        "0123456789ABCDEF"
        "WMOS-POSIX-CERT!"
        "MIDDLE-SLICE-32B"
        "TAIL-PREAD64-END";
    int32_t pfd[2] = { -1, -1 };
    int64_t wfd = -1;
    int64_t rfd = -1;
    int64_t d1 = -1;
    int64_t d2 = -1;
    int64_t pd1 = -1;
    int64_t pd2 = -1;
    int file_created = 0;
    int ok = 0;
    int64_t err_code = 0;

    /* Part A: dup() + dup2() descriptor redirection on a live pipe */
    if (cert_syscall1(CERT_SYS_PIPE, cert_ptr(pfd)) != 0 || pfd[0] < 3 || pfd[1] < 3) {
        err_code = -501;
        goto cleanup;
    }
    pd1 = cert_syscall1(CERT_SYS_DUP, (int64_t)pfd[1]);
    {
        int32_t target_pfd = 24;
        if (target_pfd == pfd[0] || target_pfd == pfd[1] || target_pfd == (int32_t)pd1) {
            target_pfd = 25;
        }
        pd2 = (pd1 >= 3) ? cert_syscall2(CERT_SYS_DUP2, (int64_t)pfd[1], (int64_t)target_pfd) : -1;
        if (pd1 < 3 || pd1 == pfd[1] || pd2 != target_pfd) {
            err_code = -502;
            goto cleanup;
        }
    }
    {
        uint8_t pipe_out[12];
        memset(pipe_out, 0, sizeof(pipe_out));
        if (cert_write_all(pfd[1], (const uint8_t *)"ORIG", 4) != 4 ||
            cert_write_all((int32_t)pd1, (const uint8_t *)"DUP1", 4) != 4 ||
            cert_write_all((int32_t)pd2, (const uint8_t *)"DUP2", 4) != 4) {
            err_code = -503;
            goto cleanup;
        }
        (void)cert_syscall1(CERT_SYS_CLOSE, pd2); pd2 = -1;
        (void)cert_syscall1(CERT_SYS_CLOSE, pd1); pd1 = -1;
        (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)pfd[1]); pfd[1] = -1;
        if (cert_read_all(pfd[0], pipe_out, 12) != 12 ||
            memcmp(pipe_out, "ORIGDUP1DUP2", 12) != 0) {
            err_code = -504;
            goto cleanup;
        }
        (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)pfd[0]); pfd[0] = -1;
    }

    /* Part B: Write regular file, flush via close(), reopen, dup/dup2, lseek & pread64 */
    wfd = cert_syscall3(CERT_SYS_OPEN, cert_ptr(CERT_TMP_PATH),
                        CERT_O_RDWR | CERT_O_CREAT | CERT_O_TRUNC, 0644);
    if (wfd < 3) {
        err_code = wfd;
        goto cleanup;
    }
    file_created = 1;
    if (cert_write_all((int32_t)wfd, (const uint8_t *)payload, 64) != 64) {
        err_code = -505;
        goto cleanup;
    }
    if (cert_syscall1(CERT_SYS_CLOSE, wfd) != 0) {
        wfd = -1;
        err_code = -506;
        goto cleanup;
    }
    wfd = -1;

    rfd = cert_syscall3(CERT_SYS_OPEN, cert_ptr(CERT_TMP_PATH), CERT_O_RDONLY, 0);
    if (rfd < 3) {
        err_code = rfd;
        goto cleanup;
    }
    d1 = cert_syscall1(CERT_SYS_DUP, rfd);
    {
        int32_t target_ffd = 26;
        if (target_ffd == (int32_t)rfd || target_ffd == (int32_t)d1) {
            target_ffd = 27;
        }
        d2 = (d1 >= 3) ? cert_syscall2(CERT_SYS_DUP2, d1, (int64_t)target_ffd) : -1;
        if (d1 < 3 || d2 != target_ffd) {
            err_code = -507;
            goto cleanup;
        }
    }
    /* Close originals to verify redirected descriptor d2 operates independently */
    (void)cert_syscall1(CERT_SYS_CLOSE, rfd); rfd = -1;
    (void)cert_syscall1(CERT_SYS_CLOSE, d1);  d1 = -1;

    {
        uint8_t seq_buf[16];
        uint8_t pread_tail[16];
        uint8_t pread_head[16];
        int64_t end_off = cert_syscall3(CERT_SYS_LSEEK, d2, 0, CERT_SEEK_END);
        int64_t set_off = cert_syscall3(CERT_SYS_LSEEK, d2, 16, CERT_SEEK_SET);
        int64_t rn = cert_read_all((int32_t)d2, seq_buf, 16);
        int64_t cur_mid = cert_syscall3(CERT_SYS_LSEEK, d2, 0, CERT_SEEK_CUR);
        int64_t pt = cert_syscall4(CERT_SYS_PREAD64, d2, cert_ptr(pread_tail), 16, 48);
        int64_t ph = cert_syscall4(CERT_SYS_PREAD64, d2, cert_ptr(pread_head), 16, 0);
        int64_t cur_after = cert_syscall3(CERT_SYS_LSEEK, d2, 0, CERT_SEEK_CUR);
        int64_t cur_back = cert_syscall3(CERT_SYS_LSEEK, d2, -16, CERT_SEEK_CUR);

        if (end_off != 64 || set_off != 16 || rn != 16 || cur_mid != 32 ||
            pt != 16 || ph != 16 || cur_after != 32 || cur_back != 16 ||
            memcmp(seq_buf, "WMOS-POSIX-CERT!", 16) != 0 ||
            memcmp(pread_tail, "TAIL-PREAD64-END", 16) != 0 ||
            memcmp(pread_head, "0123456789ABCDEF", 16) != 0) {
            err_code = -508;
            goto cleanup;
        }
    }

    (void)cert_syscall1(CERT_SYS_CLOSE, d2);
    d2 = -1;

    if (cert_syscall1(CERT_SYS_UNLINK, cert_ptr(CERT_TMP_PATH)) != 0) {
        err_code = -509;
        goto cleanup;
    }
    file_created = 0;

    {
        int64_t reopen = cert_syscall3(CERT_SYS_OPEN, cert_ptr(CERT_TMP_PATH), CERT_O_RDONLY, 0);
        if (reopen >= 3) {
            (void)cert_syscall1(CERT_SYS_CLOSE, reopen);
            err_code = -510;
            goto cleanup;
        }
    }

    ok = 1;
    err_code = 64;

cleanup:
    if (pd2 >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, pd2);
    if (pd1 >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, pd1);
    if (pfd[1] >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)pfd[1]);
    if (pfd[0] >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, (int64_t)pfd[0]);
    if (wfd >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, wfd);
    if (rfd >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, rfd);
    if (d1 >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, d1);
    if (d2 >= 3) (void)cert_syscall1(CERT_SYS_CLOSE, d2);
    if (file_created) (void)cert_syscall1(CERT_SYS_UNLINK, cert_ptr(CERT_TMP_PATH));
    *out_detail = err_code;
    return ok;
}

int main(void) {
    struct cert_ctx ctx;
    int64_t detail = 0;

    ctx.checks = 0;
    ctx.failed = 0;

    cert_record(&ctx, "fork_cow_waitpid", check_fork_cow_waitpid(&detail), detail);
    cert_record(&ctx, "pipe_poll_fnv1a", check_pipe_poll_fnv1a(&detail), detail);
    cert_record(&ctx, "sigaction_reentrancy", check_sigaction_reentrancy(&detail), detail);
    cert_record(&ctx, "mmap_mprotect_munmap", check_mmap_mprotect_munmap(&detail), detail);
    cert_record(&ctx, "dup_lseek_pread", check_dup_lseek_pread(&detail), detail);

    if (ctx.failed == 0 && ctx.checks == CERT_EXPECTED_CHECKS) {
        printf("OSS_POSIX_CERT_PASS checks=%d failed=%d\n", ctx.checks, ctx.failed);
        return 0;
    }
    printf("OSS_POSIX_CERT_FAIL checks=%d failed=%d\n", ctx.checks, ctx.failed);
    return 1;
}

#else

/*
 * Non-Linux host build (e.g. Windows MinGW syntax & ABI invariant smoke check).
 * Exercises the shared pure-C99 FNV-1a stream transform, struct layout assertions,
 * and reporting harness while truthfully reporting that live Linux x86_64 syscalls
 * require an x86_64 Linux host or WMOS Ring-3 runtime.
 */
int main(void) {
    struct cert_ctx ctx;
    uint8_t src[64];
    uint8_t dst[64];
    uint64_t h1;
    uint64_t h2;

    ctx.checks = 0;
    ctx.failed = 0;

    cert_fill_chunk(src, sizeof(src), 0U);
    cert_transform_chunk(dst, src, sizeof(src), 0x5AU);
    h1 = cert_fnv1a_update(CERT_FNV1A_OFFSET, dst, sizeof(dst));
    h2 = cert_fnv1a_update(CERT_FNV1A_OFFSET, dst, sizeof(dst));

    cert_record(&ctx, "host_abi_layout_fnv1a",
                (h1 == h2 && h1 != CERT_FNV1A_OFFSET),
                (int64_t)(sizeof(struct cert_sigaction) + sizeof(struct cert_pollfd)));

    printf("OSS_POSIX_CERT_HOST_SMOKE platform=non-linux abi_structs=ok fnv1a=%08x%08x "
           "(live 5/5 Linux syscalls require x86_64 Linux or WMOS Ring-3)\n",
           (unsigned int)(h1 >> 32), (unsigned int)(h1 & 0xFFFFFFFFU));
    return (ctx.failed == 0) ? 0 : 1;
}

#endif
