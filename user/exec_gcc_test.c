/*
 * WMOS v87.0.0 GNU GCC Linux Syscall ABI Verification Program (/disk/bin/exec_gcc_test.elf)
 *
 * Compiled with baseline x86-64-v1 static musl-1.2.5 toolchain (`MUSL_GCC`).
 * Exercises the exact Linux x86_64 syscalls required by real upstream GNU GCC
 * (driver + cc1/libcpp + libiberty/pex-unix + gas + ld) inside WMOS Ring-3:
 *   1. Unique st_ino across distinct files (/tmp/ino_a.h vs /tmp/ino_b.h) for libcpp #pragma once
 *   2. open(..., O_CREAT | O_EXCL, ...) returning -1 with errno == EEXIST on existing files
 *   3. chdir("/tmp") + getcwd() returning "/tmp"
 *   4. readlink("/proc/self/exe", ...) returning a valid absolute path
 *   5. umask(0027) round-trip + getrusage(RUSAGE_SELF, &ru) + times(&tm)
 *   6. pipe2(p, O_CLOEXEC) + vfork() (or fork() fallback) + dup2(out_pipe[1], 1)
 *      + execve("/disk/bin/hello.elf", argv, envp) + wait4(pid, &status, 0, NULL)
 */

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/times.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

#define PATH_INO_A      "/tmp/ino_a.h"
#define PATH_INO_B      "/tmp/ino_b.h"
#define PATH_EXCL_FILE  "/tmp/gcc_excl_test.tmp"
#define CHILD_ELF_PATH  "/disk/bin/hello.elf"

static int write_small_file(const char *path, const char *content) {
    int fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0644);
    if (fd < 0) {
        return -1;
    }
    size_t len = strlen(content);
    ssize_t wn = write(fd, content, len);
    int rc = close(fd);
    if (wn != (ssize_t)len || rc != 0) {
        return -1;
    }
    return 0;
}

static int check_unique_st_ino(void) {
    (void)unlink(PATH_INO_A);
    (void)unlink(PATH_INO_B);

    if (write_small_file(PATH_INO_A, "/* header a */\n") != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=ino create_a errno=%d\n", errno);
        return -1;
    }
    if (write_small_file(PATH_INO_B, "/* header b */\n") != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=ino create_b errno=%d\n", errno);
        return -1;
    }

    struct stat sa;
    struct stat sb;
    memset(&sa, 0, sizeof(sa));
    memset(&sb, 0, sizeof(sb));

    if (stat(PATH_INO_A, &sa) != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=ino stat_a errno=%d\n", errno);
        return -1;
    }
    if (stat(PATH_INO_B, &sb) != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=ino stat_b errno=%d\n", errno);
        return -1;
    }

    if (sa.st_ino == 0 || sb.st_ino == 0 || sa.st_ino == sb.st_ino) {
        printf("EXEC_GCC_TEST_FAIL stage=ino same_inode a=%llu b=%llu\n",
               (unsigned long long)sa.st_ino, (unsigned long long)sb.st_ino);
        return -1;
    }
    return 0;
}

static int check_open_creat_excl(void) {
    (void)unlink(PATH_EXCL_FILE);

    int fd1 = open(PATH_EXCL_FILE, O_RDWR | O_CREAT | O_EXCL, 0600);
    if (fd1 < 0) {
        printf("EXEC_GCC_TEST_FAIL stage=excl initial_create errno=%d\n", errno);
        return -1;
    }
    const char payload[] = "excl";
    ssize_t wn = write(fd1, payload, sizeof(payload) - 1);
    int cr = close(fd1);
    if (wn != (ssize_t)(sizeof(payload) - 1) || cr != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=excl write_close wn=%ld cr=%d\n", (long)wn, cr);
        return -1;
    }

    errno = 0;
    int fd2 = open(PATH_EXCL_FILE, O_RDWR | O_CREAT | O_EXCL, 0600);
    int err2 = errno;
    if (fd2 >= 0) {
        close(fd2);
        printf("EXEC_GCC_TEST_FAIL stage=excl unexpected_success\n");
        return -1;
    }
    if (err2 != EEXIST) {
        printf("EXEC_GCC_TEST_FAIL stage=excl wrong_errno got=%d want=%d\n", err2, EEXIST);
        return -1;
    }

    errno = 0;
    int fd3 = open(PATH_INO_A, O_WRONLY | O_CREAT | O_EXCL, 0644);
    int err3 = errno;
    if (fd3 >= 0) {
        close(fd3);
        printf("EXEC_GCC_TEST_FAIL stage=excl existing_ino_a_opened\n");
        return -1;
    }
    if (err3 != EEXIST) {
        printf("EXEC_GCC_TEST_FAIL stage=excl existing_ino_a_errno got=%d want=%d\n", err3, EEXIST);
        return -1;
    }

    (void)unlink(PATH_EXCL_FILE);
    (void)unlink(PATH_INO_A);
    (void)unlink(PATH_INO_B);
    return 0;
}

static int check_chdir_getcwd(void) {
    if (chdir("/tmp") != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=cwd chdir errno=%d\n", errno);
        return -1;
    }

    char cwd[256];
    memset(cwd, 0, sizeof(cwd));
    if (getcwd(cwd, sizeof(cwd)) == NULL) {
        printf("EXEC_GCC_TEST_FAIL stage=cwd getcwd errno=%d\n", errno);
        return -1;
    }
    if (strcmp(cwd, "/tmp") != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=cwd mismatch got='%s' want='/tmp'\n", cwd);
        return -1;
    }
    return 0;
}

static int check_proc_self_exe(void) {
    char exe_buf[256];
    memset(exe_buf, 0, sizeof(exe_buf));

    ssize_t n = readlink("/proc/self/exe", exe_buf, sizeof(exe_buf) - 1);
    if (n <= 0 || (size_t)n >= sizeof(exe_buf)) {
        printf("EXEC_GCC_TEST_FAIL stage=proc_exe readlink=%ld errno=%d\n", (long)n, errno);
        return -1;
    }
    exe_buf[n] = '\0';

    if (exe_buf[0] != '/') {
        printf("EXEC_GCC_TEST_FAIL stage=proc_exe not_absolute path='%s'\n", exe_buf);
        return -1;
    }
    return 0;
}

static int check_umask_rusage_times(void) {
    mode_t old_mask = umask(0027);
    mode_t verify_mask = umask(old_mask);
    if (verify_mask != 0027) {
        printf("EXEC_GCC_TEST_FAIL stage=umask got=%04o want=0027\n", (unsigned int)verify_mask);
        return -1;
    }

    struct rusage ru;
    memset(&ru, 0, sizeof(ru));
    if (getrusage(RUSAGE_SELF, &ru) != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=getrusage errno=%d\n", errno);
        return -1;
    }
    if (ru.ru_utime.tv_sec < 0 || ru.ru_stime.tv_sec < 0) {
        printf("EXEC_GCC_TEST_FAIL stage=getrusage negative_time\n");
        return -1;
    }

    struct tms tm;
    memset(&tm, 0, sizeof(tm));
    errno = 0;
    clock_t trc = times(&tm);
    if (trc == (clock_t)-1 && errno != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=times errno=%d\n", errno);
        return -1;
    }
    return 0;
}

static int check_vfork_execve_cloexec(void) {
    int cloexec_pipe[2] = { -1, -1 };
    int out_pipe[2] = { -1, -1 };

    if (pipe2(cloexec_pipe, O_CLOEXEC) != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=vfork_execve pipe2_cloexec errno=%d\n", errno);
        return -1;
    }
    if (pipe2(out_pipe, 0) != 0) {
        close(cloexec_pipe[0]);
        close(cloexec_pipe[1]);
        printf("EXEC_GCC_TEST_FAIL stage=vfork_execve pipe2_out errno=%d\n", errno);
        return -1;
    }

    static char *const child_argv[] = { (char *)CHILD_ELF_PATH, NULL };
    static char *const child_envp[] = {
        (char *)"PATH=/gcc/bin:/disk/bin",
        (char *)"WMOS_GCC_TEST=1",
        NULL
    };

    fflush(NULL);

    pid_t pid = vfork();
    if (pid < 0 && errno == ENOSYS) {
        pid = fork();
    }
    if (pid < 0) {
        int err = errno;
        close(cloexec_pipe[0]);
        close(cloexec_pipe[1]);
        close(out_pipe[0]);
        close(out_pipe[1]);
        printf("EXEC_GCC_TEST_FAIL stage=vfork_execve spawn errno=%d\n", err);
        return -1;
    }

    if (pid == 0) {
        /* Child: do not touch parent stack state; keep cloexec_pipe[1] open so execve closes it */
        close(cloexec_pipe[0]);
        close(out_pipe[0]);
        if (dup2(out_pipe[1], STDOUT_FILENO) < 0) {
            int err = errno;
            (void)write(cloexec_pipe[1], &err, sizeof(err));
            _exit(126);
        }
        if (out_pipe[1] != STDOUT_FILENO) {
            close(out_pipe[1]);
        }
        execve(CHILD_ELF_PATH, child_argv, child_envp);
        int err = errno;
        (void)write(cloexec_pipe[1], &err, sizeof(err));
        _exit(127);
    }

    /* Parent: close write ends immediately so EOF is observed cleanly */
    close(cloexec_pipe[1]);
    close(out_pipe[1]);

    int exec_err = 0;
    ssize_t cn = read(cloexec_pipe[0], &exec_err, sizeof(exec_err));
    int cn_errno = errno;
    close(cloexec_pipe[0]);

    char out_buf[512];
    size_t out_len = 0;
    for (;;) {
        if (out_len >= sizeof(out_buf) - 1) {
            break;
        }
        ssize_t rn = read(out_pipe[0], out_buf + out_len, sizeof(out_buf) - 1 - out_len);
        if (rn < 0) {
            if (errno == EINTR) {
                continue;
            }
            break;
        }
        if (rn == 0) {
            break;
        }
        out_len += (size_t)rn;
    }
    out_buf[out_len] = '\0';
    close(out_pipe[0]);

    int status = -1;
    pid_t wpid = wait4(pid, &status, 0, NULL);

    if (cn != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=vfork_execve cloexec_read=%ld exec_err=%d errno=%d\n",
               (long)cn, exec_err, cn_errno);
        return -1;
    }
    if (wpid != pid || !WIFEXITED(status) || WEXITSTATUS(status) != 0) {
        printf("EXEC_GCC_TEST_FAIL stage=vfork_execve wait4=%ld want=%ld status=0x%x\n",
               (long)wpid, (long)pid, status);
        return -1;
    }
    if (out_len == 0 || strstr(out_buf, "Hello from WMOS") == NULL) {
        printf("EXEC_GCC_TEST_FAIL stage=vfork_execve stdout_len=%lu stdout='%s'\n",
               (unsigned long)out_len, out_buf);
        return -1;
    }
    return 0;
}

int main(void) {
    if (check_unique_st_ino() != 0) {
        return 1;
    }
    if (check_open_creat_excl() != 0) {
        return 2;
    }
    if (check_chdir_getcwd() != 0) {
        return 3;
    }
    if (check_proc_self_exe() != 0) {
        return 4;
    }
    if (check_umask_rusage_times() != 0) {
        return 5;
    }
    if (check_vfork_execve_cloexec() != 0) {
        return 6;
    }

    printf("WMOS_EXEC_GCC_ABI_V87_OK ino=ok excl=ok cwd=ok proc_exe=ok vfork_execve=ok\n");
    return 0;
}
