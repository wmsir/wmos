/*
 * WMOS v38.0.0 Kernel TCC Syscall Enforcement Test (/disk/bin/tcc_test.elf)
 * Attempts to open a user document (/home/wmos/Documents/notes.txt) to prove
 * real kernel-level TCC syscall gating returns -EACCES (errno=13) when revoked.
 */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

int main(void) {
    int fd = open("/home/wmos/Documents/notes.txt", O_RDONLY);
    if (fd < 0) {
        printf("TCC_TEST_DENIED errno=%d\n", errno);
        return (errno == EACCES) ? 13 : 2;
    }
    char buf[64];
    ssize_t n = read(fd, buf, sizeof(buf));
    close(fd);
    printf("TCC_TEST_ALLOWED bytes=%ld\n", (long)n);
    return 0;
}
