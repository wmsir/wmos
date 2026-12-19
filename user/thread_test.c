/*
 * WMOS v41.0.0 Ring-3 Shared-Address-Space Pthread & Futex Verification (thread_test.elf)
 *
 * Spawns 2 POSIX threads sharing a global counter protected by pthread_mutex_t
 * (atomic CAS + SYS_FUTEX 202), each incrementing 500 times (total 1000).
 */
#ifdef WMOS_HOST_MUSL
#include "sdk/include/pthread.h"
#else
#include <pthread.h>
#endif
#include <stdint.h>
#include <stdio.h>

#define NUM_THREADS      2
#define ITERS_PER_THREAD 500

static pthread_mutex_t g_counter_lock = PTHREAD_MUTEX_INITIALIZER;
static volatile int g_counter = 0;
static volatile int g_worker_done[NUM_THREADS] = { 0, 0 };

static void *counter_worker(void *arg) {
    int idx = *(int *)arg;
    for (int i = 0; i < ITERS_PER_THREAD; i++) {
        pthread_mutex_lock(&g_counter_lock);
        g_counter = g_counter + 1;
        pthread_mutex_unlock(&g_counter_lock);
    }
    g_worker_done[idx] = 1;
    return (void *)(uintptr_t)(idx + 1);
}

int main(void) {
    pthread_t threads[NUM_THREADS];
    int ids[NUM_THREADS] = { 0, 1 };

    if (pthread_mutex_init(&g_counter_lock, NULL) != 0) {
        printf("THREAD_TEST_FAIL mutex_init\n");
        return 1;
    }

    for (int i = 0; i < NUM_THREADS; i++) {
        int rc = pthread_create(&threads[i], NULL, counter_worker, &ids[i]);
        if (rc != 0) {
            printf("THREAD_TEST_FAIL create idx=%d rc=%d\n", i, rc);
            return 2;
        }
    }

    for (int i = 0; i < NUM_THREADS; i++) {
        void *res = NULL;
        int rc = pthread_join(threads[i], &res);
        if (rc != 0 || (uintptr_t)res != (uintptr_t)(i + 1)) {
            printf("THREAD_TEST_FAIL join idx=%d rc=%d res=%lu\n",
                   i, rc, (unsigned long)(uintptr_t)res);
            return 3;
        }
    }

    (void)pthread_mutex_destroy(&g_counter_lock);

    if (g_worker_done[0] != 1 || g_worker_done[1] != 1 ||
        g_counter != (NUM_THREADS * ITERS_PER_THREAD)) {
        printf("THREAD_TEST_FAIL done=%d,%d counter=%d\n",
               (int)g_worker_done[0], (int)g_worker_done[1], (int)g_counter);
        return 4;
    }

    printf("THREAD_TEST_PASS threads=%d counter=%d futex=ok\n",
           NUM_THREADS, (int)g_counter);
    return 0;
}
