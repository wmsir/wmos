/*
 * WMOS v34.0.0 Ring-3 POSIX IPC, Event Loop & Threading Verification Binary (/disk/bin/ipc_test.elf)
 * Compiled with baseline x86-64-v1 static musl-1.2.5 toolchain.
 * Exercises real Linux/POSIX syscalls in WMOS Ring-3:
 *   1. AF_UNIX named stream socket: socket() -> bind("/tmp/wmos_ipc.sock") -> listen() -> connect() -> accept() -> send/recv
 *   2. AF_UNIX socketpair() + poll() (POLLIN/POLLOUT readiness)
 *   3. epoll_create1() + epoll_ctl(EPOLL_CTL_ADD) + epoll_wait() real readiness dispatch
 *   4. SYS_clone (CLONE_VM|CLONE_THREAD) real Ring-3 shared-address-space thread + SYS_futex(FUTEX_WAKE) + SYS_exit
 */

#define _GNU_SOURCE
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <poll.h>
#include <sys/epoll.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <sys/syscall.h>

#ifndef FUTEX_WAIT
#define FUTEX_WAIT 0
#endif
#ifndef FUTEX_WAKE
#define FUTEX_WAKE 1
#endif

#define CLONE_VM_BIT      0x00000100UL
#define CLONE_FS_BIT      0x00000200UL
#define CLONE_FILES_BIT   0x00000400UL
#define CLONE_SIGHAND_BIT 0x00000800UL
#define CLONE_THREAD_BIT  0x00010000UL

static volatile int g_thread_magic = 0;
static volatile int g_futex_word = 0;
static int g_thread_sock_fd = -1;

static void worker_thread_entry(void *arg) {
    int expected = *(int *)arg;
    g_thread_magic = expected * 2;
    if (g_thread_sock_fd >= 0) {
        const char *msg = "THREAD-UNIX-OK";
        (void)write(g_thread_sock_fd, msg, strlen(msg));
    }
    g_futex_word = 1;
    (void)syscall(SYS_futex, &g_futex_word, FUTEX_WAKE, 1, NULL, NULL, 0);
}

static long wmos_clone_thread(void *stack_top, void (*fn)(void *), void *arg) {
    register long r_rax __asm__("rax") = 56;
    register long r_rdi __asm__("rdi") =
        (long)(CLONE_VM_BIT | CLONE_FS_BIT | CLONE_FILES_BIT | CLONE_SIGHAND_BIT | CLONE_THREAD_BIT);
    register long r_rsi __asm__("rsi") = (long)stack_top;
    register long r_rdx __asm__("rdx") = 0;
    register long r_r10 __asm__("r10") = 0;
    register long r_r8  __asm__("r8")  = 0;
    register long r_r12 __asm__("r12") = (long)fn;
    register long r_r13 __asm__("r13") = (long)arg;
    __asm__ volatile(
        "syscall\n\t"
        "test %%rax, %%rax\n\t"
        "jnz 1f\n\t"
        "mov %%r13, %%rdi\n\t"
        "call *%%r12\n\t"
        "xor %%rdi, %%rdi\n\t"
        "mov $60, %%rax\n\t"
        "syscall\n\t"
        "1:\n\t"
        : "+r"(r_rax), "+r"(r_rdi)
        : "r"(r_rsi), "r"(r_rdx), "r"(r_r10), "r"(r_r8), "r"(r_r12), "r"(r_r13)
        : "rcx", "r11", "memory"
    );
    return r_rax;
}

int main(void) {
    /* 1. Named AF_UNIX socket server/client round-trip */
    int srv = socket(AF_UNIX, SOCK_STREAM, 0);
    int cli = socket(AF_UNIX, SOCK_STREAM, 0);
    if (srv < 0 || cli < 0) {
        printf("IPC_TEST_FAIL: socket(AF_UNIX) failed srv=%d cli=%d\n", srv, cli);
        return 1;
    }

    struct sockaddr_un addr;
    memset(&addr, 0, sizeof(addr));
    addr.sun_family = AF_UNIX;
    strcpy(addr.sun_path, "/tmp/wmos_ipc.sock");
    if (bind(srv, (struct sockaddr *)&addr, sizeof(addr)) != 0 || listen(srv, 4) != 0) {
        printf("IPC_TEST_FAIL: bind/listen failed\n");
        return 2;
    }
    if (connect(cli, (struct sockaddr *)&addr, sizeof(addr)) != 0) {
        printf("IPC_TEST_FAIL: connect failed\n");
        return 3;
    }
    int acc = accept(srv, NULL, NULL);
    if (acc < 0) {
        printf("IPC_TEST_FAIL: accept failed\n");
        return 4;
    }

    const char *hello = "UNIX-IPC-V34";
    if (send(cli, hello, strlen(hello), 0) != (ssize_t)strlen(hello)) {
        printf("IPC_TEST_FAIL: send failed\n");
        return 5;
    }
    char buf[64];
    memset(buf, 0, sizeof(buf));
    ssize_t rn = recv(acc, buf, sizeof(buf) - 1, 0);
    if (rn != (ssize_t)strlen(hello) || strcmp(buf, hello) != 0) {
        printf("IPC_TEST_FAIL: recv mismatch (%ld '%s')\n", (long)rn, buf);
        return 6;
    }
    close(acc);
    close(cli);
    close(srv);

    /* 2. socketpair(AF_UNIX) + SYS_clone thread + SYS_futex + poll() + epoll() */
    int sv[2] = { -1, -1 };
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, sv) != 0) {
        printf("IPC_TEST_FAIL: socketpair failed\n");
        return 7;
    }

    g_thread_sock_fd = sv[1];
    int seed = 21;
    unsigned char *tstack = (unsigned char *)malloc(16384);
    if (!tstack) {
        printf("IPC_TEST_FAIL: stack malloc failed\n");
        return 8;
    }
    uintptr_t top = ((uintptr_t)(tstack + 16384)) & ~(uintptr_t)15;
    long tid = wmos_clone_thread((void *)top, worker_thread_entry, &seed);
    if (tid > 0) {
        while (g_futex_word == 0) {
            (void)syscall(SYS_futex, &g_futex_word, FUTEX_WAIT, 0, NULL, NULL, 0);
        }
    }
    free(tstack);
    if (tid <= 0 || g_thread_magic != 42 || g_futex_word != 1) {
        printf("IPC_TEST_FAIL: clone/futex tid=%ld magic=%d futex=%d\n", tid, g_thread_magic, g_futex_word);
        return 9;
    }

    /* Verify FUTEX_WAIT returns EAGAIN when value already changed from 0 to 1 */
    long fw = syscall(SYS_futex, &g_futex_word, FUTEX_WAIT, 0, NULL, NULL, 0);
    if (fw == 0) {
        printf("IPC_TEST_FAIL: expected futex EAGAIN\n");
        return 10;
    }

    /* 3. poll() verifies sv[0] has POLLIN ready */
    struct pollfd pfd;
    pfd.fd = sv[0];
    pfd.events = POLLIN;
    pfd.revents = 0;
    int pr = poll(&pfd, 1, 0);
    if (pr != 1 || !(pfd.revents & POLLIN)) {
        printf("IPC_TEST_FAIL: poll pr=%d revents=0x%x\n", pr, pfd.revents);
        return 11;
    }

    /* 4. epoll_create1() + epoll_ctl() + epoll_wait() */
    int epfd = epoll_create1(0);
    if (epfd < 0) {
        printf("IPC_TEST_FAIL: epoll_create1 failed\n");
        return 12;
    }
    struct epoll_event ev;
    memset(&ev, 0, sizeof(ev));
    ev.events = EPOLLIN;
    ev.data.u64 = 0xCAFE34ULL;
    if (epoll_ctl(epfd, EPOLL_CTL_ADD, sv[0], &ev) != 0) {
        printf("IPC_TEST_FAIL: epoll_ctl failed\n");
        return 13;
    }
    struct epoll_event out_ev[4];
    int er = epoll_wait(epfd, out_ev, 4, 0);
    if (er != 1 || !(out_ev[0].events & EPOLLIN) || out_ev[0].data.u64 != 0xCAFE34ULL) {
        printf("IPC_TEST_FAIL: epoll_wait er=%d events=0x%x data=0x%llx\n",
               er, out_ev[0].events, (unsigned long long)out_ev[0].data.u64);
        return 14;
    }

    memset(buf, 0, sizeof(buf));
    rn = read(sv[0], buf, sizeof(buf) - 1);
    close(epfd);
    close(sv[0]);
    close(sv[1]);
    if (rn <= 0 || strcmp(buf, "THREAD-UNIX-OK") != 0) {
        printf("IPC_TEST_FAIL: thread msg mismatch '%s'\n", buf);
        return 15;
    }

    printf("IPC_TEST_PASS unix=ok poll=ok epoll=ok clone_tid=%ld magic=%d futex=ok msg=%s\n",
           tid, g_thread_magic, buf);
    return 0;
}
