/*
 * WMOS v20.0.0 Ring-3 POSIX Multi-Process & Pipe IPC Verification Binary (/disk/bin/proc_test.elf)
 * Compiled with baseline x86-64-v1 static musl-1.2.5 toolchain.
 * Exercises real Linux/POSIX syscalls in WMOS Ring-3:
 *   - getpid / getppid / getuid / sched_yield
 *   - pipe() + dup() + write() + read() + close() IPC round-trip
 *   - SYS_WMOS_SPAWN (450) child Ring-3 ELF execution (/disk/bin/hello.elf) + waitpid() (wait4)
 */

#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <sys/syscall.h>
#include <sys/wait.h>

#define SYS_WMOS_SPAWN 450

int main(int argc, char **argv) {
    (void)argc;
    (void)argv;

    pid_t my_pid = getpid();
    pid_t my_ppid = getppid();
    uid_t my_uid = getuid();

    /* 1. Verify POSIX pipe() + dup() + write() + read() IPC round-trip */
    int pfd[2] = { -1, -1 };
    if (pipe(pfd) != 0) {
        printf("PROC_TEST_FAIL: pipe() failed\n");
        return 1;
    }

    int dup_w = dup(pfd[1]);
    if (dup_w < 0) {
        printf("PROC_TEST_FAIL: dup() failed\n");
        return 2;
    }

    const char *msg = "WMOS-POSIX-PIPE-V20";
    size_t msg_len = strlen(msg);
    ssize_t wn = write(dup_w, msg, msg_len);
    close(dup_w);
    close(pfd[1]);

    if (wn != (ssize_t)msg_len) {
        printf("PROC_TEST_FAIL: pipe write returned %ld\n", (long)wn);
        close(pfd[0]);
        return 3;
    }

    char rbuf[64];
    memset(rbuf, 0, sizeof(rbuf));
    ssize_t rn = read(pfd[0], rbuf, sizeof(rbuf) - 1);
    close(pfd[0]);

    if (rn != (ssize_t)msg_len || strcmp(rbuf, msg) != 0) {
        printf("PROC_TEST_FAIL: pipe read mismatch (%ld: '%s')\n", (long)rn, rbuf);
        return 4;
    }

    /* 2. Verify sched_yield() syscall */
    syscall(SYS_sched_yield);

    /* 3. Spawn real child Ring-3 ELF (/disk/bin/hello.elf) & reap via POSIX waitpid() (wait4) */
    const char *child_path = "/disk/bin/hello.elf";
    const char *child_argv[2] = { child_path, NULL };
    long child_pid = syscall(SYS_WMOS_SPAWN, child_path, child_argv, 0);
    if (child_pid <= 0) {
        printf("PROC_TEST_FAIL: spawn returned %ld\n", child_pid);
        return 5;
    }

    int wstatus = 0;
    pid_t waited = waitpid((pid_t)child_pid, &wstatus, 0);
    if (waited != (pid_t)child_pid || !WIFEXITED(wstatus) || WEXITSTATUS(wstatus) != 0) {
        printf("PROC_TEST_FAIL: waitpid=%ld status=0x%x\n", (long)waited, wstatus);
        return 6;
    }

    printf("PROC_TEST_PASS pid=%ld ppid=%ld uid=%u pipe=%s child=%ld exit=%d\n",
           (long)my_pid, (long)my_ppid, (unsigned)my_uid, rbuf,
           (long)child_pid, WEXITSTATUS(wstatus));
    return 0;
}
