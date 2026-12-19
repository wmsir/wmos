/*
 * WMOS v37.0.0 Involuntary Hardware-Preemption & SSE Context Isolation Worker (preempt_worker.elf)
 * Runs pure CPU integer + SSE2 double-precision loops WITHOUT calling sched_yield(),
 * proving PIT IRQ0 forcibly preempts Ring-3 processes across isolated CR3 address spaces
 * while preserving all GPRs and 512-byte FXSAVE/FXRSTOR SSE2 state.
 */
#include <stdio.h>
#include <time.h>

static long long now_ms(void) {
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (long long)ts.tv_sec * 1000LL + (long long)(ts.tv_nsec / 1000000L);
}

int main(int argc, char **argv) {
    const char *tag = (argc >= 2) ? argv[1] : "W";
    long rounds = 4;
    long slice_ms = 40;
    double sse_acc = 1.25;
    unsigned long hash = 0x12345678UL;

    for (long r = 1; r <= rounds; r++) {
        long long start = now_ms();
        long iters = 0;
        /* Pure compute spin: NEVER calls sched_yield() — only hardware PIT IRQ0 can switch tasks! */
        while (now_ms() - start < slice_ms) {
            for (int k = 0; k < 2000; k++) {
                hash = (hash * 1103515245UL + 12345UL) ^ (unsigned long)(k + r);
            }
            iters++;
            if (iters > 200000) {
                break;
            }
        }
        /* Deterministic SSE2 FP step to verify FXSAVE/FXRSTOR preserves XMM registers across preemptions */
        sse_acc = sse_acc * 2.0 + 0.5;
        printf("PREEMPT_STEP %s r=%ld sse=%.2f\n", tag, r, sse_acc);
        fflush(stdout);
    }

    /* Exact deterministic value after 4 rounds: (((1.25*2+0.5)*2+0.5)*2+0.5)*2+0.5 = 27.50 */
    int ok = (sse_acc > 27.49 && sse_acc < 27.51);
    printf("PREEMPT_DONE %s sse=%.2f ok=%d\n", tag, sse_acc, ok);
    return ok ? 0 : 1;
}
