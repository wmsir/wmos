/*
 * WMOS Deep-M5 Comprehensive Linux x86_64 ABI Verification Suite (linux_abi_suite.c)
 *
 * Standalone ISO C99 program compiled with baseline x86-64-v1 static musl-gcc.
 * Directly invokes 34 Linux x86_64 syscalls across 22 end-to-end verification checks
 * so every listed syscall number and kernel ABI layout is verified identically on
 * both real Linux x86_64 and WMOS Ring-3 without vDSO/libc bypasses.
 */

#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* Linux x86_64 syscall numbers (matching Linux UAPI and kernel/src/arch/syscall.rs) */
#define ABI_SYS_READ          0
#define ABI_SYS_WRITE         1
#define ABI_SYS_OPEN          2
#define ABI_SYS_CLOSE         3
#define ABI_SYS_FSTAT         5
#define ABI_SYS_POLL          7
#define ABI_SYS_LSEEK         8
#define ABI_SYS_MMAP          9
#define ABI_SYS_MPROTECT      10
#define ABI_SYS_MUNMAP        11
#define ABI_SYS_BRK           12
#define ABI_SYS_PREAD64       17
#define ABI_SYS_PIPE          22
#define ABI_SYS_SCHED_YIELD   24
#define ABI_SYS_DUP           32
#define ABI_SYS_DUP2          33
#define ABI_SYS_GETPID        39
#define ABI_SYS_SOCKETPAIR    53
#define ABI_SYS_UNAME         63
#define ABI_SYS_GETCWD        79
#define ABI_SYS_UNLINK        87
#define ABI_SYS_GETTIMEOFDAY  96
#define ABI_SYS_SYSINFO       99
#define ABI_SYS_GETUID        102
#define ABI_SYS_GETGID        104
#define ABI_SYS_GETPPID       110
#define ABI_SYS_GETTID        186
#define ABI_SYS_CLOCK_GETTIME 228
#define ABI_SYS_EPOLL_WAIT    232
#define ABI_SYS_EPOLL_CTL     233
#define ABI_SYS_EPOLL_CREATE1 291
#define ABI_SYS_PIPE2         293
#define ABI_SYS_GETCPU        309
#define ABI_SYS_GETRANDOM     318

/* Linux x86_64 ABI constants */
#define ABI_PROT_READ         0x1
#define ABI_PROT_WRITE        0x2
#define ABI_MAP_PRIVATE       0x02
#define ABI_MAP_ANONYMOUS     0x20

#define ABI_O_RDONLY          0x0
#define ABI_O_RDWR            0x2
#define ABI_O_CREAT           0x40
#define ABI_O_TRUNC           0x200

#define ABI_SEEK_SET          0
#define ABI_SEEK_CUR          1
#define ABI_SEEK_END          2

#define ABI_S_IFMT            0170000U
#define ABI_S_IFREG           0100000U

#define ABI_AF_UNIX           1
#define ABI_SOCK_STREAM       1

#define ABI_POLLIN            0x0001
#define ABI_POLLOUT           0x0004

#define ABI_EPOLLIN           0x0001U
#define ABI_EPOLL_CTL_ADD     1
#define ABI_EPOLL_CTL_DEL     2

#define ABI_CLOCK_REALTIME    0
#define ABI_CLOCK_MONOTONIC   1

#define ABI_PAGE_SIZE         4096ULL
#define ABI_TMP_PATH          "/tmp/abi_suite.tmp"
#define ABI_EXPECTED_CHECKS   22

/* Linux x86_64 kernel ABI structures */
struct abi_utsname {
    char sysname[65];
    char nodename[65];
    char release[65];
    char version[65];
    char machine[65];
    char domainname[65];
};

struct abi_timespec {
    int64_t tv_sec;
    int64_t tv_nsec;
};

struct abi_timeval {
    int64_t tv_sec;
    int64_t tv_usec;
};

struct abi_sysinfo {
    int64_t  uptime;
    uint64_t loads[3];
    uint64_t totalram;
    uint64_t freeram;
    uint64_t sharedram;
    uint64_t bufferram;
    uint64_t totalswap;
    uint64_t freeswap;
    uint16_t procs;
    uint16_t pad;
    uint32_t _pad2;
    uint64_t totalhigh;
    uint64_t freehigh;
    uint32_t mem_unit;
    uint32_t _pad3;
};

struct abi_pollfd {
    int32_t fd;
    int16_t events;
    int16_t revents;
};

struct abi_epoll_event {
    uint32_t events;
    uint64_t data;
} __attribute__((packed));

struct abi_stat {
    uint64_t st_dev;
    uint64_t st_ino;
    uint64_t st_nlink;
    uint32_t st_mode;
    uint32_t st_uid;
    uint32_t st_gid;
    uint32_t __pad0;
    uint64_t st_rdev;
    int64_t  st_size;
    int64_t  st_blksize;
    int64_t  st_blocks;
    uint64_t st_atime_sec;
    uint64_t st_atime_nsec;
    uint64_t st_mtime_sec;
    uint64_t st_mtime_nsec;
    uint64_t st_ctime_sec;
    uint64_t st_ctime_nsec;
    int64_t  __unused[3];
};

/* Compile-time ABI layout verification (ISO C99) */
#define ABI_STATIC_ASSERT(name, cond) \
    typedef char abi_static_assert_##name[(cond) ? 1 : -1]

ABI_STATIC_ASSERT(utsname_size, sizeof(struct abi_utsname) == 390);
ABI_STATIC_ASSERT(utsname_machine_off, offsetof(struct abi_utsname, machine) == 260);
ABI_STATIC_ASSERT(timespec_size, sizeof(struct abi_timespec) == 16);
ABI_STATIC_ASSERT(timeval_size, sizeof(struct abi_timeval) == 16);
ABI_STATIC_ASSERT(sysinfo_size, sizeof(struct abi_sysinfo) == 112);
ABI_STATIC_ASSERT(sysinfo_totalram_off, offsetof(struct abi_sysinfo, totalram) == 32);
ABI_STATIC_ASSERT(sysinfo_mem_unit_off, offsetof(struct abi_sysinfo, mem_unit) == 104);
ABI_STATIC_ASSERT(pollfd_size, sizeof(struct abi_pollfd) == 8);
ABI_STATIC_ASSERT(epoll_event_size, sizeof(struct abi_epoll_event) == 12);
ABI_STATIC_ASSERT(epoll_event_data_off, offsetof(struct abi_epoll_event, data) == 4);
ABI_STATIC_ASSERT(stat_size, sizeof(struct abi_stat) == 144);
ABI_STATIC_ASSERT(stat_mode_off, offsetof(struct abi_stat, st_mode) == 24);
ABI_STATIC_ASSERT(stat_size_off, offsetof(struct abi_stat, st_size) == 48);

static int64_t abi_syscall0(int64_t n) {
    int64_t ret = n;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        :
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t abi_syscall1(int64_t n, int64_t a1) {
    int64_t ret = n;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(a1)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t abi_syscall2(int64_t n, int64_t a1, int64_t a2) {
    int64_t ret = n;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(a1), "S"(a2)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t abi_syscall3(int64_t n, int64_t a1, int64_t a2, int64_t a3) {
    int64_t ret = n;
    __asm__ volatile(
        "syscall"
        : "+a"(ret)
        : "D"(a1), "S"(a2), "d"(a3)
        : "rcx", "r11", "memory"
    );
    return ret;
}

static int64_t abi_syscall4(int64_t n, int64_t a1, int64_t a2, int64_t a3, int64_t a4) {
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

static int64_t abi_syscall6(int64_t n, int64_t a1, int64_t a2, int64_t a3,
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

static int abi_is_err(int64_t rc) {
    return (rc < 0 && rc >= -4095);
}

static int64_t ptr_arg(const void *p) {
    return (int64_t)(uintptr_t)p;
}

struct suite_ctx {
    int checks;
    int failed;
};

static void record_check(struct suite_ctx *ctx, const char *name, int ok, int64_t detail) {
    ctx->checks++;
    if (!ok) {
        ctx->failed++;
        printf("LINUX_ABI_FAIL check=%s detail=%lld\n", name, (long long)detail);
    }
}

static int64_t read_all_pipe(int fd, char *dst, size_t expected) {
    size_t got = 0;
    while (got < expected) {
        int64_t n = abi_syscall3(ABI_SYS_READ, fd, ptr_arg(dst + got), (int64_t)(expected - got));
        if (n <= 0) {
            return (got > 0) ? (int64_t)got : n;
        }
        got += (size_t)n;
    }
    return (int64_t)got;
}

int main(void) {
    struct suite_ctx ctx;
    ctx.checks = 0;
    ctx.failed = 0;

    /* 1. getpid (39) & getppid (110) */
    int64_t pid = abi_syscall0(ABI_SYS_GETPID);
    int64_t ppid = abi_syscall0(ABI_SYS_GETPPID);
    record_check(&ctx, "getpid_getppid", (pid > 0 && ppid >= 0), (pid <= 0) ? pid : ppid);

    /* 2. getuid (102) & getgid (104) & gettid (186) */
    int64_t uid = abi_syscall0(ABI_SYS_GETUID);
    int64_t gid = abi_syscall0(ABI_SYS_GETGID);
    int64_t tid = abi_syscall0(ABI_SYS_GETTID);
    record_check(&ctx, "getuid_getgid_gettid",
                 (uid >= 0 && gid >= 0 && tid > 0 && tid == pid), tid);

    /* 3. uname (63): sysname == "Linux" & machine == "x86_64" */
    struct abi_utsname uts;
    memset(&uts, 0, sizeof(uts));
    int64_t rc = abi_syscall1(ABI_SYS_UNAME, ptr_arg(&uts));
    uts.sysname[sizeof(uts.sysname) - 1] = '\0';
    uts.machine[sizeof(uts.machine) - 1] = '\0';
    record_check(&ctx, "uname_linux_x86_64",
                 (rc == 0 && strcmp(uts.sysname, "Linux") == 0 && strcmp(uts.machine, "x86_64") == 0),
                 rc);

    /* 4. getcwd (79) */
    char cwd[256];
    memset(cwd, 0, sizeof(cwd));
    rc = abi_syscall2(ABI_SYS_GETCWD, ptr_arg(cwd), (int64_t)sizeof(cwd));
    cwd[sizeof(cwd) - 1] = '\0';
    record_check(&ctx, "getcwd_valid", (rc >= 2 && cwd[0] == '/'), rc);

    /* 5. clock_gettime (228) on CLOCK_REALTIME & CLOCK_MONOTONIC */
    struct abi_timespec ts_rt;
    struct abi_timespec ts_mono;
    memset(&ts_rt, 0, sizeof(ts_rt));
    memset(&ts_mono, 0, sizeof(ts_mono));
    int64_t rc_rt = abi_syscall2(ABI_SYS_CLOCK_GETTIME, ABI_CLOCK_REALTIME, ptr_arg(&ts_rt));
    int64_t rc_mono = abi_syscall2(ABI_SYS_CLOCK_GETTIME, ABI_CLOCK_MONOTONIC, ptr_arg(&ts_mono));
    int clk_ok = (rc_rt == 0 && rc_mono == 0 &&
                  ts_rt.tv_sec >= 0 && ts_rt.tv_nsec >= 0 && ts_rt.tv_nsec < 1000000000LL &&
                  ts_mono.tv_sec >= 0 && ts_mono.tv_nsec >= 0 && ts_mono.tv_nsec < 1000000000LL);
    record_check(&ctx, "clock_gettime_rt_mono", clk_ok, (rc_rt != 0) ? rc_rt : rc_mono);

    /* 6. gettimeofday (96) */
    struct abi_timeval tv;
    memset(&tv, 0, sizeof(tv));
    rc = abi_syscall2(ABI_SYS_GETTIMEOFDAY, ptr_arg(&tv), 0);
    record_check(&ctx, "gettimeofday_valid",
                 (rc == 0 && tv.tv_sec >= 0 && tv.tv_usec >= 0 && tv.tv_usec < 1000000LL), rc);

    /* 7. getrandom (318) verifying non-all-zero entropy bytes */
    uint8_t rnd[32];
    memset(rnd, 0, sizeof(rnd));
    rc = abi_syscall3(ABI_SYS_GETRANDOM, ptr_arg(rnd), (int64_t)sizeof(rnd), 0);
    uint8_t rnd_or = 0;
    for (size_t i = 0; i < sizeof(rnd); i++) {
        rnd_or |= rnd[i];
    }
    record_check(&ctx, "getrandom_entropy", (rc == (int64_t)sizeof(rnd) && rnd_or != 0), rc);

    /* 8. sysinfo (99) verifying totalram > 0 */
    struct abi_sysinfo si;
    memset(&si, 0, sizeof(si));
    rc = abi_syscall1(ABI_SYS_SYSINFO, ptr_arg(&si));
    record_check(&ctx, "sysinfo_totalram", (rc == 0 && si.totalram > 0 && si.mem_unit > 0), rc);

    /* 9. brk (12) + malloc/free heap expansion */
    int heap_ok = 0;
    uint8_t *hbuf = (uint8_t *)malloc(65536U);
    if (hbuf != NULL) {
        for (size_t i = 0; i < 65536U; i++) {
            hbuf[i] = (uint8_t)((i * 37U + 13U) & 0xFFU);
        }
        int pattern_ok = 1;
        for (size_t i = 0; i < 65536U; i++) {
            if (hbuf[i] != (uint8_t)((i * 37U + 13U) & 0xFFU)) {
                pattern_ok = 0;
                break;
            }
        }
        free(hbuf);
        if (pattern_ok) {
            int64_t b0 = abi_syscall1(ABI_SYS_BRK, 0);
            if (b0 > 0) {
                uint64_t page_base = ((uint64_t)b0 + (ABI_PAGE_SIZE - 1ULL)) & ~(ABI_PAGE_SIZE - 1ULL);
                uint64_t target = page_base + 2ULL * ABI_PAGE_SIZE;
                int64_t b1 = abi_syscall1(ABI_SYS_BRK, (int64_t)target);
                if (!abi_is_err(b1) && (uint64_t)b1 >= target) {
                    volatile uint8_t *probe = (volatile uint8_t *)(uintptr_t)page_base;
                    probe[0] = 0x3CU;
                    probe[ABI_PAGE_SIZE] = 0xC3U;
                    probe[2ULL * ABI_PAGE_SIZE - 1ULL] = 0x5AU;
                    if (probe[0] == 0x3CU &&
                        probe[ABI_PAGE_SIZE] == 0xC3U &&
                        probe[2ULL * ABI_PAGE_SIZE - 1ULL] == 0x5AU) {
                        heap_ok = 1;
                    }
                }
            }
        }
    }
    record_check(&ctx, "brk_malloc_heap", heap_ok, heap_ok ? 0 : -1);

    /* 10. mmap (9) anonymous RW (16 KiB = 4 pages, exercises demand paging on WMOS) */
    const uint64_t map_len = 4ULL * ABI_PAGE_SIZE;
    int64_t map_addr = abi_syscall6(ABI_SYS_MMAP, 0, (int64_t)map_len,
                                    ABI_PROT_READ | ABI_PROT_WRITE,
                                    ABI_MAP_PRIVATE | ABI_MAP_ANONYMOUS, -1, 0);
    int mapped_ok = (!abi_is_err(map_addr) && map_addr != 0 &&
                     (((uint64_t)map_addr & (ABI_PAGE_SIZE - 1ULL)) == 0ULL));
    if (mapped_ok) {
        volatile uint8_t *vp = (volatile uint8_t *)(uintptr_t)map_addr;
        vp[0] = 0xA5U;
        vp[ABI_PAGE_SIZE - 1ULL] = 0x5AU;
        vp[3ULL * ABI_PAGE_SIZE] = 0x3CU;
        vp[map_len - 1ULL] = 0xC3U;
        if (vp[0] != 0xA5U || vp[ABI_PAGE_SIZE - 1ULL] != 0x5AU ||
            vp[3ULL * ABI_PAGE_SIZE] != 0x3CU || vp[map_len - 1ULL] != 0xC3U) {
            mapped_ok = 0;
        }
    }
    record_check(&ctx, "mmap_anon_rw", mapped_ok, mapped_ok ? 0 : map_addr);

    /* 11. mprotect (10) RO -> RW transition */
    int mprot_ok = 0;
    int64_t mprot_rc = -1;
    if (mapped_ok) {
        mprot_rc = abi_syscall3(ABI_SYS_MPROTECT, map_addr, (int64_t)map_len, ABI_PROT_READ);
        if (mprot_rc == 0) {
            volatile uint8_t *vp = (volatile uint8_t *)(uintptr_t)map_addr;
            if (vp[0] == 0xA5U && vp[3ULL * ABI_PAGE_SIZE] == 0x3CU && vp[map_len - 1ULL] == 0xC3U) {
                mprot_rc = abi_syscall3(ABI_SYS_MPROTECT, map_addr, (int64_t)map_len,
                                        ABI_PROT_READ | ABI_PROT_WRITE);
                if (mprot_rc == 0) {
                    vp[0] = 0x5BU;
                    vp[3ULL * ABI_PAGE_SIZE] = 0x99U;
                    if (vp[0] == 0x5BU && vp[3ULL * ABI_PAGE_SIZE] == 0x99U) {
                        mprot_ok = 1;
                    }
                }
            }
        }
    }
    record_check(&ctx, "mprotect_ro_rw", mprot_ok, mprot_rc);

    /* 12. munmap (11) */
    int64_t munmap_rc = mapped_ok ? abi_syscall2(ABI_SYS_MUNMAP, map_addr, (int64_t)map_len) : -1;
    record_check(&ctx, "munmap_release", (mapped_ok && munmap_rc == 0), munmap_rc);

    /* 13. pipe (22) + write (1) + read (0) + close (3) + EOF */
    int32_t pfd[2] = { -1, -1 };
    int pipe_ok = 0;
    int64_t pipe_rc = abi_syscall1(ABI_SYS_PIPE, ptr_arg(pfd));
    if (pipe_rc == 0 && pfd[0] >= 3 && pfd[1] >= 3) {
        const char msg[] = "PIPE-ABI-01";
        char rbuf[32];
        memset(rbuf, 0, sizeof(rbuf));
        int64_t wn = abi_syscall3(ABI_SYS_WRITE, pfd[1], ptr_arg(msg), 11);
        int64_t rn = read_all_pipe(pfd[0], rbuf, 11);
        int64_t c1 = abi_syscall1(ABI_SYS_CLOSE, pfd[1]);
        int64_t eof_n = abi_syscall3(ABI_SYS_READ, pfd[0], ptr_arg(rbuf), 8);
        int64_t c0 = abi_syscall1(ABI_SYS_CLOSE, pfd[0]);
        if (wn == 11 && rn == 11 && memcmp(rbuf, msg, 11) == 0 &&
            c1 == 0 && eof_n == 0 && c0 == 0) {
            pipe_ok = 1;
        }
    }
    record_check(&ctx, "pipe_rw_close", pipe_ok, pipe_rc);

    /* 14. pipe2 (293) + write (1) + read (0) + close (3) */
    int32_t pfd2[2] = { -1, -1 };
    int pipe2_ok = 0;
    int64_t pipe2_rc = abi_syscall2(ABI_SYS_PIPE2, ptr_arg(pfd2), 0);
    if (pipe2_rc == 0 && pfd2[0] >= 3 && pfd2[1] >= 3) {
        const char msg2[] = "PIPE2-ABI-02";
        char rbuf2[32];
        memset(rbuf2, 0, sizeof(rbuf2));
        int64_t wn = abi_syscall3(ABI_SYS_WRITE, pfd2[1], ptr_arg(msg2), 12);
        int64_t rn = read_all_pipe(pfd2[0], rbuf2, 12);
        int64_t c1 = abi_syscall1(ABI_SYS_CLOSE, pfd2[1]);
        int64_t c0 = abi_syscall1(ABI_SYS_CLOSE, pfd2[0]);
        if (wn == 12 && rn == 12 && memcmp(rbuf2, msg2, 12) == 0 && c1 == 0 && c0 == 0) {
            pipe2_ok = 1;
        }
    }
    record_check(&ctx, "pipe2_rw_close", pipe2_ok, pipe2_rc);

    /* 15. dup (32) + dup2 (33) on pipe write end */
    int32_t dpfd[2] = { -1, -1 };
    int dup_ok = 0;
    int64_t dup_rc = abi_syscall1(ABI_SYS_PIPE, ptr_arg(dpfd));
    if (dup_rc == 0 && dpfd[0] >= 3 && dpfd[1] >= 3) {
        int64_t d1 = abi_syscall1(ABI_SYS_DUP, dpfd[1]);
        int target_fd = 28;
        if (target_fd == dpfd[0] || target_fd == dpfd[1] || target_fd == (int)d1) {
            target_fd = 29;
        }
        int64_t d2 = (d1 >= 3) ? abi_syscall2(ABI_SYS_DUP2, dpfd[1], target_fd) : -1;
        if (d1 >= 3 && d1 != dpfd[1] && d2 == target_fd) {
            int64_t w1 = abi_syscall3(ABI_SYS_WRITE, d1, ptr_arg("DUP1"), 4);
            int64_t w2 = abi_syscall3(ABI_SYS_WRITE, d2, ptr_arg("DUP2"), 4);
            (void)abi_syscall1(ABI_SYS_CLOSE, d2);
            (void)abi_syscall1(ABI_SYS_CLOSE, d1);
            (void)abi_syscall1(ABI_SYS_CLOSE, dpfd[1]);
            char dbuf[16];
            memset(dbuf, 0, sizeof(dbuf));
            int64_t rn = read_all_pipe(dpfd[0], dbuf, 8);
            (void)abi_syscall1(ABI_SYS_CLOSE, dpfd[0]);
            if (w1 == 4 && w2 == 4 && rn == 8 && memcmp(dbuf, "DUP1DUP2", 8) == 0) {
                dup_ok = 1;
            }
        } else {
            if (d1 >= 3) (void)abi_syscall1(ABI_SYS_CLOSE, d1);
            if (d2 >= 3) (void)abi_syscall1(ABI_SYS_CLOSE, d2);
            (void)abi_syscall1(ABI_SYS_CLOSE, dpfd[1]);
            (void)abi_syscall1(ABI_SYS_CLOSE, dpfd[0]);
        }
        dup_rc = (d1 < 0) ? d1 : d2;
    }
    record_check(&ctx, "dup_dup2_pipe", dup_ok, dup_ok ? 0 : dup_rc);

    /* 16. socketpair(AF_UNIX, SOCK_STREAM, 0, sv) (53) + write (1) */
    int32_t sv[2] = { -1, -1 };
    const char sp_msg[] = "SOCK-PING";
    int64_t sp_rc = abi_syscall4(ABI_SYS_SOCKETPAIR, ABI_AF_UNIX, ABI_SOCK_STREAM, 0, ptr_arg(sv));
    int sp_ok = 0;
    if (sp_rc == 0 && sv[0] >= 3 && sv[1] >= 3) {
        int64_t wn = abi_syscall3(ABI_SYS_WRITE, sv[1], ptr_arg(sp_msg), 9);
        if (wn == 9) {
            sp_ok = 1;
        }
    }
    record_check(&ctx, "socketpair_unix_write", sp_ok, sp_ok ? 0 : sp_rc);

    /* 17. poll (7) on live socketpair sv[0] */
    int poll_ok = 0;
    int64_t poll_rc = -1;
    if (sp_ok) {
        struct abi_pollfd pfd_ev;
        pfd_ev.fd = sv[0];
        pfd_ev.events = ABI_POLLIN | ABI_POLLOUT;
        pfd_ev.revents = 0;
        poll_rc = abi_syscall3(ABI_SYS_POLL, ptr_arg(&pfd_ev), 1, 0);
        if (poll_rc == 1 && (pfd_ev.revents & ABI_POLLIN) != 0) {
            poll_ok = 1;
        }
    }
    record_check(&ctx, "poll_socketpair_pollin", poll_ok, poll_rc);

    /* 18. epoll_create1 (291) + epoll_ctl (233) + epoll_wait (232) on live socketpair */
    int epoll_ok = 0;
    int64_t epoll_rc = -1;
    if (sp_ok) {
        int64_t epfd = abi_syscall1(ABI_SYS_EPOLL_CREATE1, 0);
        epoll_rc = epfd;
        if (epfd >= 3) {
            const uint64_t tag = 0x574D4F5341424901ULL;
            struct abi_epoll_event ev;
            ev.events = ABI_EPOLLIN;
            ev.data = tag;
            int64_t ctl_add = abi_syscall4(ABI_SYS_EPOLL_CTL, epfd, ABI_EPOLL_CTL_ADD, sv[0], ptr_arg(&ev));
            struct abi_epoll_event out_ev[4];
            memset(out_ev, 0, sizeof(out_ev));
            int64_t er = (ctl_add == 0) ? abi_syscall4(ABI_SYS_EPOLL_WAIT, epfd, ptr_arg(out_ev), 4, 0) : -1;
            int64_t ctl_del = (ctl_add == 0) ? abi_syscall4(ABI_SYS_EPOLL_CTL, epfd, ABI_EPOLL_CTL_DEL, sv[0], 0) : -1;
            char sbuf[16];
            memset(sbuf, 0, sizeof(sbuf));
            int64_t rn = read_all_pipe(sv[0], sbuf, 9);
            (void)abi_syscall1(ABI_SYS_CLOSE, epfd);
            if (ctl_add == 0 && er == 1 && (out_ev[0].events & ABI_EPOLLIN) != 0 &&
                out_ev[0].data == tag && ctl_del == 0 && rn == 9 &&
                memcmp(sbuf, sp_msg, 9) == 0) {
                epoll_ok = 1;
            } else {
                epoll_rc = (ctl_add != 0) ? ctl_add : er;
            }
        }
    }
    if (sv[0] >= 3) (void)abi_syscall1(ABI_SYS_CLOSE, sv[0]);
    if (sv[1] >= 3) (void)abi_syscall1(ABI_SYS_CLOSE, sv[1]);
    record_check(&ctx, "epoll_create_ctl_wait", epoll_ok, epoll_ok ? 0 : epoll_rc);

    /* 19. open (2) + write (1) + fstat (5) on /tmp/abi_suite.tmp */
    const char file_payload[] = "0123456789ABCDEFWMOS-ABI";
    int64_t fd = abi_syscall3(ABI_SYS_OPEN, ptr_arg(ABI_TMP_PATH),
                              ABI_O_RDWR | ABI_O_CREAT | ABI_O_TRUNC, 0644);
    int file_open_ok = 0;
    int64_t file_rc = fd;
    if (fd >= 3) {
        int64_t wn = abi_syscall3(ABI_SYS_WRITE, fd, ptr_arg(file_payload), 24);
        struct abi_stat st;
        memset(&st, 0, sizeof(st));
        int64_t sr = abi_syscall2(ABI_SYS_FSTAT, fd, ptr_arg(&st));
        if (wn == 24 && sr == 0 && st.st_size == 24 && (st.st_mode & ABI_S_IFMT) == ABI_S_IFREG) {
            file_open_ok = 1;
        } else {
            file_rc = (wn != 24) ? wn : sr;
        }
    }
    record_check(&ctx, "file_open_write_fstat", file_open_ok, file_open_ok ? 0 : file_rc);

    /* 20. lseek (8) + read (0) + pread64 (17) preserving cursor offset */
    int seek_pread_ok = 0;
    int64_t seek_rc = -1;
    if (fd >= 3 && file_open_ok) {
        int64_t end_pos = abi_syscall3(ABI_SYS_LSEEK, fd, 0, ABI_SEEK_END);
        int64_t set_pos = abi_syscall3(ABI_SYS_LSEEK, fd, 10, ABI_SEEK_SET);
        char mid[8];
        memset(mid, 0, sizeof(mid));
        int64_t rn = abi_syscall3(ABI_SYS_READ, fd, ptr_arg(mid), 6);
        int64_t cur_back = abi_syscall3(ABI_SYS_LSEEK, fd, -6, ABI_SEEK_CUR);
        char tail[12];
        memset(tail, 0, sizeof(tail));
        int64_t pn = abi_syscall4(ABI_SYS_PREAD64, fd, ptr_arg(tail), 8, 16);
        int64_t cur_after = abi_syscall3(ABI_SYS_LSEEK, fd, 0, ABI_SEEK_CUR);
        if (end_pos == 24 && set_pos == 10 && rn == 6 && memcmp(mid, "ABCDEF", 6) == 0 &&
            cur_back == 10 && pn == 8 && memcmp(tail, "WMOS-ABI", 8) == 0 && cur_after == 10) {
            seek_pread_ok = 1;
        } else {
            seek_rc = pn;
        }
    }
    record_check(&ctx, "file_lseek_pread64", seek_pread_ok, seek_pread_ok ? 0 : seek_rc);

    /* 21. close (3) + unlink (87) on /tmp/abi_suite.tmp (close flushes WMOS RAMFS first) */
    int unlink_ok = 0;
    int64_t unlink_rc = -1;
    if (fd >= 3) {
        int64_t cr = abi_syscall1(ABI_SYS_CLOSE, fd);
        unlink_rc = abi_syscall1(ABI_SYS_UNLINK, ptr_arg(ABI_TMP_PATH));
        int64_t reopen = abi_syscall3(ABI_SYS_OPEN, ptr_arg(ABI_TMP_PATH), ABI_O_RDONLY, 0);
        if (reopen >= 3) {
            (void)abi_syscall1(ABI_SYS_CLOSE, reopen);
        }
        if (cr == 0 && unlink_rc == 0 && reopen < 0) {
            unlink_ok = 1;
        }
    }
    record_check(&ctx, "file_close_unlink", unlink_ok, unlink_ok ? 0 : unlink_rc);

    /* 22. sched_yield (24) & sched_getcpu / getcpu (309) */
    int64_t yrc = abi_syscall0(ABI_SYS_SCHED_YIELD);
    uint32_t cpu_id = 0xFFFFFFFFU;
    uint32_t node_id = 0xFFFFFFFFU;
    int64_t grc = abi_syscall3(ABI_SYS_GETCPU, ptr_arg(&cpu_id), ptr_arg(&node_id), 0);
    record_check(&ctx, "sched_yield_getcpu",
                 (yrc == 0 && grc == 0 && cpu_id != 0xFFFFFFFFU && node_id != 0xFFFFFFFFU),
                 (yrc != 0) ? yrc : grc);

    if (ctx.failed == 0 && ctx.checks == ABI_EXPECTED_CHECKS) {
        printf("LINUX_ABI_PASS checks=%d failed=%d\n", ctx.checks, ctx.failed);
        return 0;
    }
    printf("LINUX_ABI_FAIL checks=%d failed=%d\n", ctx.checks, ctx.failed);
    return 1;
}
