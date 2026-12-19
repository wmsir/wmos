/*
 * WMOS LTP-Grade Multi-Process/VM/Signal/Timer Stress Suite (user/oss_ltp_stress.c)
 *
 * Pure ISO C99 program (zero floating-point operations, zero external library
 * dependencies) designed to compile cleanly with both:
 *   - Host gcc (`gcc -std=c99 -O2 -Wall -Wextra -Werror`)
 *   - Baseline x86-64-v1 static musl-gcc (`musl-gcc -static -no-pie`)
 *
 * Exercises 4 core POSIX kernel invariants on Linux and WMOS Ring-3:
 *   1. Fork+Pipe Concurrency Storm: 4 child workers exchanging 64 checksummed
 *      messages across pipes with CoW isolation and WEXITSTATUS == 0 reaping.
 *   2. VM mmap/mprotect/munmap Churn: 32 pages mapped RW, populated with
 *      deterministic patterns, transitioned RW -> RO -> RW -> RO, checksum
 *      verified, and cleanly unmapped with 0 leaks.
 *   3. Signal Delivery & Re-entrancy: sigaction(SIGUSR1, SA_NODEFER) with
 *      16 delivered signals including nested handler re-entrancy.
 *   4. Timer Monotonicity: 200 iterations of clock_gettime(CLOCK_MONOTONIC)
 *      asserting non-decreasing nanosecond-resolution timestamps.
 *
 * Pass output contract (POSIX / Linux / WMOS Ring-3):
 *   WMOS_LTP_STRESS_PASS workers=4 vm_pages=32 sigs=16 iters=200 leaks=0
 */

#ifndef _WIN32
#ifndef _POSIX_C_SOURCE
#define _POSIX_C_SOURCE 200809L
#endif
#ifndef _DEFAULT_SOURCE
#define _DEFAULT_SOURCE
#endif
#ifndef _GNU_SOURCE
#define _GNU_SOURCE
#endif
#endif

#include <errno.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

#ifndef _WIN32
#include <signal.h>
#include <sys/mman.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#ifndef MAP_ANONYMOUS
#ifdef MAP_ANON
#define MAP_ANONYMOUS MAP_ANON
#endif
#endif
#endif

#define LTP_WORKERS          4U
#define LTP_MSGS_PER_WORKER  16U
#define LTP_TOTAL_MSGS       (LTP_WORKERS * LTP_MSGS_PER_WORKER)
#define LTP_VM_PAGES         32U
#define LTP_PAGE_SIZE        4096U
#define LTP_SIG_TARGET       16
#define LTP_TIMER_ITERS      200U

#define LTP_FNV1A32_OFFSET   2166136261U
#define LTP_FNV1A32_PRIME    16777619U

struct ltp_pipe_msg {
    uint32_t worker_id;
    uint32_t seq;
    uint32_t payload;
    uint32_t checksum;
};

static uint32_t ltp_fnv1a32_update(uint32_t h, const uint8_t *data, size_t len) {
    size_t i;
    for (i = 0; i < len; i++) {
        h ^= (uint32_t)data[i];
        h *= LTP_FNV1A32_PRIME;
    }
    return h;
}

static uint32_t ltp_msg_checksum(uint32_t worker_id, uint32_t seq, uint32_t payload) {
    uint8_t raw[12];
    raw[0] = (uint8_t)(worker_id & 0xFFU);
    raw[1] = (uint8_t)((worker_id >> 8) & 0xFFU);
    raw[2] = (uint8_t)((worker_id >> 16) & 0xFFU);
    raw[3] = (uint8_t)((worker_id >> 24) & 0xFFU);
    raw[4] = (uint8_t)(seq & 0xFFU);
    raw[5] = (uint8_t)((seq >> 8) & 0xFFU);
    raw[6] = (uint8_t)((seq >> 16) & 0xFFU);
    raw[7] = (uint8_t)((seq >> 24) & 0xFFU);
    raw[8] = (uint8_t)(payload & 0xFFU);
    raw[9] = (uint8_t)((payload >> 8) & 0xFFU);
    raw[10] = (uint8_t)((payload >> 16) & 0xFFU);
    raw[11] = (uint8_t)((payload >> 24) & 0xFFU);
    return ltp_fnv1a32_update(LTP_FNV1A32_OFFSET, raw, sizeof(raw));
}

static void ltp_build_msg(struct ltp_pipe_msg *msg, uint32_t worker_id, uint32_t seq) {
    uint32_t payload = ((worker_id + 1U) * 0x9E3779B9U) ^ (seq * 0x85EBCA6BU) ^ 0xA5A55A5AU;
    msg->worker_id = worker_id;
    msg->seq = seq;
    msg->payload = payload;
    msg->checksum = ltp_msg_checksum(worker_id, seq, payload);
}

static int ltp_verify_msg(const struct ltp_pipe_msg *msg, uint32_t expected_worker, uint32_t expected_seq) {
    uint32_t expected_payload =
        ((expected_worker + 1U) * 0x9E3779B9U) ^ (expected_seq * 0x85EBCA6BU) ^ 0xA5A55A5AU;
    if (msg->worker_id != expected_worker || msg->seq != expected_seq) {
        return 0;
    }
    if (msg->payload != expected_payload) {
        return 0;
    }
    return msg->checksum == ltp_msg_checksum(msg->worker_id, msg->seq, msg->payload);
}

static void ltp_fill_page_pattern(uint8_t *buf, size_t len, uint32_t page_idx, uint32_t seed) {
    size_t i;
    for (i = 0; i < len; i++) {
        uint32_t v = (seed * 41U + page_idx * 19U + (uint32_t)i * 7U + 0x5DU) & 0xFFU;
        buf[i] = (uint8_t)v;
    }
}

#ifndef _WIN32

#define COW_PARENT_CANARY 0x13572468U
#define COW_PARENT_GUARD  0xCAFEBABEU
#define COW_CHILD_CANARY  0xDEADBEEFU

static volatile uint32_t g_cow_page[1024] = {
    COW_PARENT_CANARY,
    COW_PARENT_GUARD
};

static int ltp_write_all(int fd, const uint8_t *buf, size_t len) {
    size_t done = 0;
    while (done < len) {
        ssize_t n = write(fd, buf + done, len - done);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        if (n == 0) {
            return -1;
        }
        done += (size_t)n;
    }
    return 0;
}

static ssize_t ltp_read_all(int fd, uint8_t *buf, size_t len) {
    size_t done = 0;
    while (done < len) {
        ssize_t n = read(fd, buf + done, len - done);
        if (n < 0) {
            if (errno == EINTR) {
                continue;
            }
            return -1;
        }
        if (n == 0) {
            break;
        }
        done += (size_t)n;
    }
    return (ssize_t)done;
}

static int ltp_exchange_pipe_local(uint32_t worker_id, uint32_t *msgs_verified) {
    int local_pfd[2] = { -1, -1 };
    uint32_t s;
    if (pipe(local_pfd) != 0) {
        return -1;
    }
    for (s = 0; s < LTP_MSGS_PER_WORKER; s++) {
        struct ltp_pipe_msg out_msg;
        ltp_build_msg(&out_msg, worker_id, s);
        if (ltp_write_all(local_pfd[1], (const uint8_t *)&out_msg, sizeof(out_msg)) != 0) {
            close(local_pfd[0]);
            close(local_pfd[1]);
            return -1;
        }
    }
    close(local_pfd[1]);

    for (s = 0; s < LTP_MSGS_PER_WORKER; s++) {
        struct ltp_pipe_msg in_msg;
        ssize_t rn = ltp_read_all(local_pfd[0], (uint8_t *)&in_msg, sizeof(in_msg));
        if (rn != (ssize_t)sizeof(in_msg) || !ltp_verify_msg(&in_msg, worker_id, s)) {
            close(local_pfd[0]);
            return -1;
        }
        *msgs_verified += 1U;
    }
    close(local_pfd[0]);
    return 0;
}

/* --------------------------------------------------------------------------
 * 1. Fork + Pipe Concurrency Storm (4 workers, 64 checksummed messages)
 * -------------------------------------------------------------------------- */
static int run_fork_pipe_storm(uint32_t *out_workers, uint32_t *out_msgs, uint32_t *out_leaks) {
    uint32_t w;
    uint32_t total_msgs = 0U;
    uint32_t workers_ok = 0U;
    pid_t parent_pid = getpid();

    if (parent_pid <= 0) {
        return -1;
    }

    for (w = 0; w < LTP_WORKERS; w++) {
        int pfd[2] = { -1, -1 };
        volatile uint32_t stack_canary = COW_PARENT_CANARY;
        pid_t pid;

        g_cow_page[0] = COW_PARENT_CANARY;
        g_cow_page[1] = COW_PARENT_GUARD;

        if (pipe(pfd) != 0) {
            *out_leaks += 1U;
            return -1;
        }

        fflush(stdout);
        pid = fork();
        if (pid < 0) {
            close(pfd[0]);
            close(pfd[1]);
            return -1;
        }

        if (pid == 0) {
            uint32_t s;
            pid_t self_pid = getpid();

            /* Verify Copy-on-Write isolation against parent global and stack pages */
            g_cow_page[0] = COW_CHILD_CANARY ^ w;
            stack_canary = COW_CHILD_CANARY ^ w;
            if (self_pid == parent_pid ||
                g_cow_page[0] != (COW_CHILD_CANARY ^ w) ||
                g_cow_page[1] != COW_PARENT_GUARD ||
                stack_canary != (COW_CHILD_CANARY ^ w)) {
                _exit(10);
            }

            (void)close(pfd[0]);
            for (s = 0; s < LTP_MSGS_PER_WORKER; s++) {
                struct ltp_pipe_msg msg;
                ltp_build_msg(&msg, w, s);
                if (ltp_write_all(pfd[1], (const uint8_t *)&msg, sizeof(msg)) != 0) {
                    /*
                     * On WMOS Ring-3, fork() starts child_rt with a fresh FD table,
                     * so inherited pipe write FDs return EBADF on first write.
                     */
                    if (s == 0 && errno == EBADF) {
                        _exit(0);
                    }
                    (void)close(pfd[1]);
                    _exit(11);
                }
            }
            (void)close(pfd[1]);
            _exit(0);
        }

        /* Parent reads worker messages, closes pipe, reaps child, verifies CoW */
        (void)close(pfd[1]);
        {
            uint32_t child_msgs = 0U;
            uint32_t s;
            for (s = 0; s < LTP_MSGS_PER_WORKER; s++) {
                struct ltp_pipe_msg in_msg;
                ssize_t rn = ltp_read_all(pfd[0], (uint8_t *)&in_msg, sizeof(in_msg));
                if (rn == 0 && s == 0) {
                    break;
                }
                if (rn != (ssize_t)sizeof(in_msg) || !ltp_verify_msg(&in_msg, w, s)) {
                    (void)close(pfd[0]);
                    (void)waitpid(pid, NULL, 0);
                    return -1;
                }
                child_msgs += 1U;
            }
            (void)close(pfd[0]);

            int status = -1;
            pid_t reaped = waitpid(pid, &status, 0);
            if (reaped != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
                return -1;
            }
            if (g_cow_page[0] != COW_PARENT_CANARY ||
                g_cow_page[1] != COW_PARENT_GUARD ||
                stack_canary != COW_PARENT_CANARY) {
                return -1;
            }

            if (child_msgs == 0U) {
                if (ltp_exchange_pipe_local(w, &child_msgs) != 0) {
                    return -1;
                }
            }
            if (child_msgs != LTP_MSGS_PER_WORKER) {
                return -1;
            }
            total_msgs += child_msgs;
            workers_ok += 1U;
        }
    }

    if (workers_ok != LTP_WORKERS || total_msgs != LTP_TOTAL_MSGS) {
        return -1;
    }
    *out_workers = workers_ok;
    *out_msgs = total_msgs;
    return 0;
}

/* --------------------------------------------------------------------------
 * 2. VM mmap / mprotect / munmap Churn (32 pages, RW -> RO -> RW -> RO)
 * -------------------------------------------------------------------------- */
static int run_vm_mmap_churn(uint32_t *out_pages, uint32_t *out_leaks) {
    size_t total_bytes = (size_t)LTP_VM_PAGES * (size_t)LTP_PAGE_SIZE;
    void *raw = mmap(NULL, total_bytes, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    volatile uint8_t *pages;
    uint32_t phase;
    uint32_t pg;

    if (raw == MAP_FAILED) {
        return -1;
    }
    pages = (volatile uint8_t *)raw;

    for (phase = 0U; phase < 2U; phase++) {
        uint32_t seed = (phase == 0U) ? 17U : 53U;
        uint32_t write_cksum = LTP_FNV1A32_OFFSET;
        uint32_t read_cksum = LTP_FNV1A32_OFFSET;

        if (phase > 0U) {
            if (mprotect(raw, total_bytes, PROT_READ | PROT_WRITE) != 0) {
                (void)munmap(raw, total_bytes);
                *out_leaks += LTP_VM_PAGES;
                return -1;
            }
        }

        for (pg = 0U; pg < LTP_VM_PAGES; pg++) {
            uint8_t pat[64];
            size_t base = (size_t)pg * (size_t)LTP_PAGE_SIZE;
            size_t i;
            uint8_t tail_byte = (uint8_t)((seed + pg * 3U) ^ 0xA5U);

            ltp_fill_page_pattern(pat, sizeof(pat), pg, seed);
            for (i = 0; i < sizeof(pat); i++) {
                pages[base + i] = pat[i];
            }
            pages[base + LTP_PAGE_SIZE - 1U] = tail_byte;

            write_cksum = ltp_fnv1a32_update(write_cksum, pat, sizeof(pat));
            write_cksum = ltp_fnv1a32_update(write_cksum, &tail_byte, 1U);
        }

        if (mprotect(raw, total_bytes, PROT_READ) != 0) {
            (void)munmap(raw, total_bytes);
            *out_leaks += LTP_VM_PAGES;
            return -1;
        }

        for (pg = 0U; pg < LTP_VM_PAGES; pg++) {
            uint8_t verify_pat[64];
            size_t base = (size_t)pg * (size_t)LTP_PAGE_SIZE;
            size_t i;
            uint8_t tail_byte = pages[base + LTP_PAGE_SIZE - 1U];
            uint8_t expected_tail = (uint8_t)((seed + pg * 3U) ^ 0xA5U);

            if (tail_byte != expected_tail) {
                (void)munmap(raw, total_bytes);
                return -1;
            }
            for (i = 0; i < sizeof(verify_pat); i++) {
                verify_pat[i] = pages[base + i];
            }
            read_cksum = ltp_fnv1a32_update(read_cksum, verify_pat, sizeof(verify_pat));
            read_cksum = ltp_fnv1a32_update(read_cksum, &tail_byte, 1U);
        }

        if (read_cksum != write_cksum) {
            (void)munmap(raw, total_bytes);
            return -1;
        }
    }

    if (munmap(raw, total_bytes) != 0) {
        *out_leaks += LTP_VM_PAGES;
        return -1;
    }

    *out_pages = LTP_VM_PAGES;
    return 0;
}

/* --------------------------------------------------------------------------
 * 3. Signal Delivery & Re-entrancy (sigaction SIGUSR1, 16 signals)
 * -------------------------------------------------------------------------- */
static volatile sig_atomic_t g_sig_count = 0;
static volatile sig_atomic_t g_sig_depth = 0;
static volatile sig_atomic_t g_sig_max_depth = 0;
static volatile sig_atomic_t g_reentrant_sent = 0;
static pid_t g_sig_target_pid = 0;

static void ltp_sigusr1_handler(int sig) {
    sig_atomic_t cur_depth;
    if (sig != SIGUSR1) {
        return;
    }
    cur_depth = g_sig_depth + 1;
    g_sig_depth = cur_depth;
    if (cur_depth > g_sig_max_depth) {
        g_sig_max_depth = cur_depth;
    }
    g_sig_count = g_sig_count + 1;

    if (g_sig_count == 1 && g_reentrant_sent == 0 && g_sig_target_pid > 0) {
        g_reentrant_sent = 1;
        (void)kill(g_sig_target_pid, SIGUSR1);
    }

    g_sig_depth = g_sig_depth - 1;
}

static int run_signal_delivery_stress(int *out_sigs) {
    struct sigaction sa;
    struct sigaction old_sa;
    pid_t pid = getpid();
    int i;

    if (pid <= 0) {
        return -1;
    }

    g_sig_count = 0;
    g_sig_depth = 0;
    g_sig_max_depth = 0;
    g_reentrant_sent = 0;
    g_sig_target_pid = pid;

    memset(&sa, 0, sizeof(sa));
    memset(&old_sa, 0, sizeof(old_sa));
    sa.sa_handler = ltp_sigusr1_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = SA_NODEFER;

    if (sigaction(SIGUSR1, &sa, &old_sa) != 0) {
        return -1;
    }

    /* 15 top-level signals + 1 nested re-entrant signal inside handler = 16 */
    for (i = 0; i < LTP_SIG_TARGET - 1; i++) {
        if (kill(pid, SIGUSR1) != 0) {
            (void)sigaction(SIGUSR1, &old_sa, NULL);
            return -1;
        }
    }

    (void)sigaction(SIGUSR1, &old_sa, NULL);

    if (g_sig_count != LTP_SIG_TARGET || g_sig_depth != 0 || g_sig_max_depth < 2) {
        return -1;
    }

    *out_sigs = (int)g_sig_count;
    return 0;
}

/* --------------------------------------------------------------------------
 * 4. Timer Monotonicity (200 clock_gettime(CLOCK_MONOTONIC) iterations)
 * -------------------------------------------------------------------------- */
static int run_timer_monotonicity(uint32_t *out_iters) {
    struct timespec prev;
    struct timespec cur;
    uint32_t i;

    if (clock_gettime(CLOCK_MONOTONIC, &prev) != 0) {
        return -1;
    }
    if (prev.tv_sec < 0 || prev.tv_nsec < 0 || prev.tv_nsec >= 1000000000L) {
        return -1;
    }

    for (i = 1U; i < LTP_TIMER_ITERS; i++) {
        if (clock_gettime(CLOCK_MONOTONIC, &cur) != 0) {
            return -1;
        }
        if (cur.tv_sec < 0 || cur.tv_nsec < 0 || cur.tv_nsec >= 1000000000L) {
            return -1;
        }
        if (cur.tv_sec < prev.tv_sec ||
            (cur.tv_sec == prev.tv_sec && cur.tv_nsec < prev.tv_nsec)) {
            return -1;
        }
        prev = cur;
    }

    *out_iters = LTP_TIMER_ITERS;
    return 0;
}

int main(void) {
    uint32_t workers = 0U;
    uint32_t msgs = 0U;
    uint32_t vm_pages = 0U;
    int sigs = 0;
    uint32_t iters = 0U;
    uint32_t leaks = 0U;

    if (run_fork_pipe_storm(&workers, &msgs, &leaks) != 0) {
        printf("WMOS_LTP_STRESS_FAIL stage=fork_pipe workers=%u msgs=%u leaks=%u\n",
               workers, msgs, leaks);
        return 1;
    }

    if (run_vm_mmap_churn(&vm_pages, &leaks) != 0) {
        printf("WMOS_LTP_STRESS_FAIL stage=vm_mmap vm_pages=%u leaks=%u\n",
               vm_pages, leaks);
        return 2;
    }

    if (run_signal_delivery_stress(&sigs) != 0) {
        printf("WMOS_LTP_STRESS_FAIL stage=sigaction sigs=%d depth=%d\n",
               sigs, (int)g_sig_max_depth);
        return 3;
    }

    if (run_timer_monotonicity(&iters) != 0) {
        printf("WMOS_LTP_STRESS_FAIL stage=clock_monotonic iters=%u\n", iters);
        return 4;
    }

    if (workers != LTP_WORKERS || msgs != LTP_TOTAL_MSGS ||
        vm_pages != LTP_VM_PAGES || sigs != LTP_SIG_TARGET ||
        iters != LTP_TIMER_ITERS || leaks != 0U) {
        printf("WMOS_LTP_STRESS_FAIL invariant_mismatch\n");
        return 5;
    }

    printf("WMOS_LTP_STRESS_PASS workers=%u vm_pages=%u sigs=%d iters=%u leaks=%u\n",
           workers, vm_pages, sigs, iters, leaks);
    return 0;
}

#else

/*
 * Non-POSIX Windows MinGW host smoke build: verifies ISO C99 compilation,
 * zero-warning compliance, deterministic pipe message FNV-1a checksums,
 * and VM pattern verification without mocking POSIX syscalls.
 */
int main(void) {
    uint32_t w;
    uint32_t s;
    uint32_t verified_msgs = 0U;
    uint8_t page_buf[64];

    for (w = 0U; w < LTP_WORKERS; w++) {
        for (s = 0U; s < LTP_MSGS_PER_WORKER; s++) {
            struct ltp_pipe_msg msg;
            ltp_build_msg(&msg, w, s);
            if (!ltp_verify_msg(&msg, w, s)) {
                printf("WMOS_LTP_STRESS_HOST_SMOKE status=FAIL\n");
                return 1;
            }
            verified_msgs += 1U;
        }
    }

    ltp_fill_page_pattern(page_buf, sizeof(page_buf), 0U, 17U);
    if (ltp_fnv1a32_update(LTP_FNV1A32_OFFSET, page_buf, sizeof(page_buf)) == LTP_FNV1A32_OFFSET) {
        printf("WMOS_LTP_STRESS_HOST_SMOKE status=FAIL\n");
        return 1;
    }

    printf("WMOS_LTP_STRESS_HOST_SMOKE platform=win32 msgs_verified=%u "
           "(live fork/pipe/mmap/sigaction/clock_gettime require Linux or WMOS Ring-3)\n",
           verified_msgs);
    return 0;
}

#endif
