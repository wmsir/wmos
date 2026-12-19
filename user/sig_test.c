/*
 * WMOS v41.0.0 Ring-3 POSIX Signal Action & Trampoline Verification (sig_test.elf)
 *
 * Uses direct Linux x86_64 syscalls (SYS_RT_SIGACTION=13, SYS_RT_SIGRETURN=15,
 * SYS_GETPID=39, SYS_KILL=62) to install a SIGUSR1 (10) handler with an explicit
 * prologue-free sa_restorer trampoline, deliver SIGUSR1 to self, and verify execution.
 */
#include <stdint.h>
#include <stdio.h>

#define SYS_RT_SIGACTION 13
#define SYS_RT_SIGRETURN 15
#define SYS_GETPID       39
#define SYS_KILL         62

#define SIGUSR1          10
#define SA_RESTORER      0x04000000UL

/* Linux x86_64 rt_sigaction kernel ABI layout (matches kernel/src/user/signal.rs SigAction) */
struct wmos_sigaction {
    void (*sa_handler)(int);
    uint64_t sa_flags;
    void (*sa_restorer)(void);
    uint64_t sa_mask;
};

/*
 * Prologue-free x86_64 signal restorer trampoline invoking SYS_RT_SIGRETURN (15)
 * with %rsp pointing directly at the kernel-pushed signal frame.
 */
extern void wmos_sig_restorer(void);
__asm__(
    ".text\n"
    ".globl wmos_sig_restorer\n"
    ".align 16\n"
    "wmos_sig_restorer:\n"
    "    mov $15, %rax\n"
    "    syscall\n"
);

static inline long sig_syscall0(long n) {
    register long r_rax __asm__("rax") = n;
    __asm__ volatile(
        "syscall"
        : "+r"(r_rax)
        :
        : "rcx", "r11", "memory"
    );
    return r_rax;
}

static inline long sig_syscall2(long n, long a1, long a2) {
    register long r_rax __asm__("rax") = n;
    register long r_rdi __asm__("rdi") = a1;
    register long r_rsi __asm__("rsi") = a2;
    __asm__ volatile(
        "syscall"
        : "+r"(r_rax)
        : "r"(r_rdi), "r"(r_rsi)
        : "rcx", "r11", "memory"
    );
    return r_rax;
}

static inline long sig_syscall4(long n, long a1, long a2, long a3, long a4) {
    register long r_rax __asm__("rax") = n;
    register long r_rdi __asm__("rdi") = a1;
    register long r_rsi __asm__("rsi") = a2;
    register long r_rdx __asm__("rdx") = a3;
    register long r_r10 __asm__("r10") = a4;
    __asm__ volatile(
        "syscall"
        : "+r"(r_rax)
        : "r"(r_rdi), "r"(r_rsi), "r"(r_rdx), "r"(r_r10)
        : "rcx", "r11", "memory"
    );
    return r_rax;
}

static volatile int g_caught = 0;
static volatile int g_caught_sig = 0;

static void sigusr1_handler(int sig) {
    g_caught = g_caught + 1;
    g_caught_sig = sig;
}

int main(void) {
    struct wmos_sigaction act;
    act.sa_handler = sigusr1_handler;
    act.sa_flags = SA_RESTORER;
    act.sa_restorer = wmos_sig_restorer;
    act.sa_mask = 0ULL;

    long rc = sig_syscall4(
        SYS_RT_SIGACTION,
        SIGUSR1,
        (long)&act,
        0,
        (long)sizeof(uint64_t)
    );
    if (rc != 0) {
        printf("SIG_TEST_FAIL rt_sigaction rc=%ld\n", rc);
        return 1;
    }

    long pid = sig_syscall0(SYS_GETPID);
    if (pid <= 0) {
        printf("SIG_TEST_FAIL getpid=%ld\n", pid);
        return 2;
    }

    rc = sig_syscall2(SYS_KILL, pid, SIGUSR1);
    if (rc != 0) {
        printf("SIG_TEST_FAIL kill pid=%ld rc=%ld\n", pid, rc);
        return 3;
    }

    if (g_caught != 1 || g_caught_sig != SIGUSR1) {
        printf("SIG_TEST_FAIL caught=%d sig=%d\n", (int)g_caught, (int)g_caught_sig);
        return 4;
    }

    printf("SIG_TEST_PASS caught=%d sig=%d\n", (int)g_caught, (int)g_caught_sig);
    return 0;
}
