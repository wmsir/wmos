#ifndef _WMOS_UNISTD_H
#define _WMOS_UNISTD_H
#include <stddef.h>
typedef long ssize_t;
typedef long off_t;
#define STDIN_FILENO  0
#define STDOUT_FILENO 1
#define STDERR_FILENO 2
ssize_t read(int fd, void *buf, size_t count);
ssize_t write(int fd, const void *buf, size_t count);
int     close(int fd);
off_t   lseek(int fd, off_t offset, int whence);
int     unlink(const char *path);
int     getpid(void);
int     getppid(void);
int     getuid(void);
int     usleep(unsigned int usec);
unsigned int sleep(unsigned int seconds);
#endif
