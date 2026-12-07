#ifndef _WMOS_TIME_H
#define _WMOS_TIME_H
typedef long time_t;
typedef long clock_t;
#define CLOCKS_PER_SEC 1000000L
#define CLOCK_REALTIME  0
#define CLOCK_MONOTONIC 1
struct timespec {
    time_t tv_sec;
    long   tv_nsec;
};
int     clock_gettime(int clk_id, struct timespec *tp);
time_t  time(time_t *tloc);
clock_t clock(void);
#endif
