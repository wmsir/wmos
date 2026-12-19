/*
 * WMOS v41.0.0 Freestanding POSIX Threads & Futex Mutex SDK (<pthread.h>)
 *
 * Self-contained x86_64 header targeting the WMOS Ring-3 Linux-compatible ABI
 * (and standard Linux x86_64):
 *   - pthread_mutex_t: atomic __sync_val_compare_and_swap + SYS_FUTEX (202)
 *   - pthread_create:  SYS_CLONE (56) with CLONE_VM | CLONE_THREAD | CLONE_SETTLS
 *   - pthread_join:    futex-wait / yield on per-thread completion word
 */
#ifndef _WMOS_PTHREAD_H
#define _WMOS_PTHREAD_H

#include <stddef.h>
#include <stdint.h>

#ifndef SYS_MMAP
#define SYS_MMAP        9
#endif
#ifndef SYS_MUNMAP
#define SYS_MUNMAP      11
#endif
#ifndef SYS_SCHED_YIELD
#define SYS_SCHED_YIELD 24
#endif
#ifndef SYS_CLONE
#define SYS_CLONE       56
#endif
#ifndef SYS_EXIT
#define SYS_EXIT        60
#endif
#ifndef SYS_GETTID
#define SYS_GETTID      186
#endif
#ifndef SYS_FUTEX
#define SYS_FUTEX       202
#endif

#ifndef FUTEX_WAIT
#define FUTEX_WAIT      0
#endif
#ifndef FUTEX_WAKE
#define FUTEX_WAKE      1
#endif

#ifndef CLONE_VM
#define CLONE_VM        0x00000100UL
#endif
#ifndef CLONE_FS
#define CLONE_FS        0x00000200UL
#endif
#ifndef CLONE_FILES
#define CLONE_FILES     0x00000400UL
#endif
#ifndef CLONE_SIGHAND
#define CLONE_SIGHAND   0x00000800UL
#endif
#ifndef CLONE_THREAD
#define CLONE_THREAD    0x00010000UL
#endif
#ifndef CLONE_SETTLS
#define CLONE_SETTLS    0x00080000UL
#endif

#define PTHREAD_STACK_DEFAULT 65536UL

#if defined(__TINYC__)
static inline uint32_t __wmos_pt_cas32(volatile uint32_t *ptr, uint32_t oldv, uint32_t newv) {
    uint32_t prev = oldv;
    __asm__ volatile(
        "lock cmpxchgl %2, %1"
        : "+a"(prev), "+m"(*ptr)
        : "r"(newv)
        : "memory"
    );
    return prev;
}
#define __sync_val_compare_and_swap(ptr, oldv, newv) __wmos_pt_cas32((ptr), (oldv), (newv))
#endif

struct __wmos_pthread_ctrl {
    void *self; /* offset 0: x86_64 TLS self-pointer for CLONE_SETTLS (%fs:0) */
    void *(*start_routine)(void *);
    void *arg;
    void *retval;
    volatile uint32_t done; /* 0 = running, 1 = exited (futex word) */
    uint32_t tid;
    void *map_base;
    size_t map_size;
};

typedef struct __wmos_pthread_ctrl *pthread_t;

typedef struct {
    size_t stack_size;
} pthread_attr_t;

typedef struct {
    int type;
} pthread_mutexattr_t;

typedef struct {
    volatile uint32_t state; /* 0 = unlocked, 1 = locked (uncontended), 2 = locked (contended) */
} pthread_mutex_t;

#define PTHREAD_MUTEX_INITIALIZER { 0u }

static inline long __wmos_pt_syscall0(long n) {
    register long r_rax __asm__("rax") = n;
    __asm__ volatile(
        "syscall"
        : "+r"(r_rax)
        :
        : "rcx", "r11", "memory"
    );
    return r_rax;
}

static inline long __wmos_pt_syscall2(long n, long a1, long a2) {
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

static inline long __wmos_pt_syscall6(
    long n, long a1, long a2, long a3, long a4, long a5, long a6
) {
    register long r_rax __asm__("rax") = n;
    register long r_rdi __asm__("rdi") = a1;
    register long r_rsi __asm__("rsi") = a2;
    register long r_rdx __asm__("rdx") = a3;
    register long r_r10 __asm__("r10") = a4;
    register long r_r8  __asm__("r8")  = a5;
    register long r_r9  __asm__("r9")  = a6;
    __asm__ volatile(
        "syscall"
        : "+r"(r_rax)
        : "r"(r_rdi), "r"(r_rsi), "r"(r_rdx), "r"(r_r10), "r"(r_r8), "r"(r_r9)
        : "rcx", "r11", "memory"
    );
    return r_rax;
}

static inline long __wmos_pt_futex(volatile uint32_t *uaddr, long op, uint32_t val) {
    return __wmos_pt_syscall6(SYS_FUTEX, (long)uaddr, op, (long)val, 0, 0, 0);
}

static inline int pthread_mutex_init(pthread_mutex_t *m, const pthread_mutexattr_t *attr) {
    (void)attr;
    if (!m) {
        return 22; /* EINVAL */
    }
    m->state = 0u;
    return 0;
}

static inline int pthread_mutex_destroy(pthread_mutex_t *m) {
    if (!m) {
        return 22; /* EINVAL */
    }
    m->state = 0u;
    return 0;
}

static inline int pthread_mutex_trylock(pthread_mutex_t *m) {
    if (!m) {
        return 22; /* EINVAL */
    }
    if (__sync_val_compare_and_swap(&m->state, 0u, 1u) == 0u) {
        return 0;
    }
    return 16; /* EBUSY */
}

static inline int pthread_mutex_lock(pthread_mutex_t *m) {
    if (!m) {
        return 22; /* EINVAL */
    }
    uint32_t c = __sync_val_compare_and_swap(&m->state, 0u, 1u);
    if (c == 0u) {
        return 0; /* Uncontended fast path */
    }
    do {
        if (c == 2u || __sync_val_compare_and_swap(&m->state, 1u, 2u) != 0u) {
            (void)__wmos_pt_futex(&m->state, FUTEX_WAIT, 2u);
        }
        c = __sync_val_compare_and_swap(&m->state, 0u, 2u);
    } while (c != 0u);
    return 0;
}

static inline int pthread_mutex_unlock(pthread_mutex_t *m) {
    if (!m) {
        return 22; /* EINVAL */
    }
    if (__sync_val_compare_and_swap(&m->state, 1u, 0u) == 1u) {
        return 0; /* Uncontended unlock fast path */
    }
    while (__sync_val_compare_and_swap(&m->state, 2u, 0u) != 2u) {
        if (__sync_val_compare_and_swap(&m->state, 1u, 0u) == 1u) {
            return 0;
        }
        if (m->state == 0u) {
            return 0;
        }
    }
    (void)__wmos_pt_futex(&m->state, FUTEX_WAKE, 1u);
    return 0;
}

static inline volatile uint32_t *__wmos_pthread_trampoline(struct __wmos_pthread_ctrl *ctrl) {
    ctrl->retval = ctrl->start_routine(ctrl->arg);
    return &ctrl->done;
}

/*
 * Invokes SYS_CLONE (56) with child trampoline & control pointer pre-staged on child_stack.
 * After the C trampoline returns &ctrl->done in %rax, the child marks done=1 atomically,
 * issues SYS_FUTEX(FUTEX_WAKE, 1), and exits via SYS_EXIT (60) without touching its stack
 * again (preventing any munmap race with a concurrent pthread_join).
 */
static inline long __wmos_pt_clone_start(
    unsigned long flags,
    void *child_stack,
    void *tls_ptr
) {
    register long r_rax __asm__("rax") = SYS_CLONE;
    register long r_rdi __asm__("rdi") = (long)flags;
    register long r_rsi __asm__("rsi") = (long)child_stack;
    register long r_rdx __asm__("rdx") = 0;
    register long r_r10 __asm__("r10") = 0;
    register long r_r8  __asm__("r8")  = (long)tls_ptr;
    __asm__ volatile(
        "syscall\n\t"
        "test %%rax, %%rax\n\t"
        "jnz 1f\n\t"
        "xor %%rbp, %%rbp\n\t"
        "pop %%rax\n\t"
        "pop %%rdi\n\t"
        "call *%%rax\n\t"
        "mov $1, %%edx\n\t"
        "lock xchgl %%edx, (%%rax)\n\t"
        "mov %%rax, %%rdi\n\t"
        "mov $1, %%esi\n\t"
        "mov $1, %%edx\n\t"
        "xor %%r10, %%r10\n\t"
        "xor %%r8, %%r8\n\t"
        "xor %%r9, %%r9\n\t"
        "mov $202, %%rax\n\t"
        "syscall\n\t"
        "xor %%rdi, %%rdi\n\t"
        "mov $60, %%rax\n\t"
        "syscall\n\t"
        "2:\n\t"
        "pause\n\t"
        "jmp 2b\n\t"
        "1:\n\t"
        : "+r"(r_rax)
        : "r"(r_rdi), "r"(r_rsi), "r"(r_rdx), "r"(r_r10), "r"(r_r8)
        : "rcx", "r11", "memory"
    );
    return r_rax;
}

static inline int pthread_create(
    pthread_t *thread,
    const pthread_attr_t *attr,
    void *(*start_routine)(void *),
    void *arg
) {
    if (!thread || !start_routine) {
        return 22; /* EINVAL */
    }

    size_t map_size = PTHREAD_STACK_DEFAULT;
    if (attr && attr->stack_size >= 16384UL) {
        map_size = (attr->stack_size + 4095UL) & ~4095UL;
    }

    /* PROT_READ|PROT_WRITE (3), MAP_PRIVATE|MAP_ANONYMOUS (0x22) */
    long raw = __wmos_pt_syscall6(SYS_MMAP, 0, (long)map_size, 3, 0x22, -1, 0);
    if (raw < 0 && raw >= -4095) {
        return 12; /* ENOMEM */
    }

    void *mem = (void *)raw;
    struct __wmos_pthread_ctrl *ctrl = (struct __wmos_pthread_ctrl *)mem;
    ctrl->self = ctrl;
    ctrl->start_routine = start_routine;
    ctrl->arg = arg;
    ctrl->retval = (void *)0;
    ctrl->done = 0u;
    ctrl->tid = 0u;
    ctrl->map_base = mem;
    ctrl->map_size = map_size;

    *thread = ctrl;

    /* 16-byte aligned top-of-stack with [entry_fn, ctrl] popped before call */
    uintptr_t *sp = (uintptr_t *)(((uintptr_t)mem + map_size) & ~(uintptr_t)15);
    sp -= 2;
    sp[0] = (uintptr_t)__wmos_pthread_trampoline;
    sp[1] = (uintptr_t)ctrl;

    unsigned long flags =
        CLONE_VM | CLONE_FS | CLONE_FILES | CLONE_SIGHAND | CLONE_THREAD | CLONE_SETTLS;
    long tid = __wmos_pt_clone_start(flags, (void *)sp, (void *)ctrl);
    if (tid < 0) {
        (void)__wmos_pt_syscall2(SYS_MUNMAP, (long)mem, (long)map_size);
        *thread = (pthread_t)0;
        return (int)(-tid);
    }

    ctrl->tid = (uint32_t)tid;
    return 0;
}

static inline int pthread_join(pthread_t thread, void **retval) {
    if (!thread) {
        return 22; /* EINVAL */
    }
    while (__sync_val_compare_and_swap(&thread->done, 1u, 1u) == 0u) {
        (void)__wmos_pt_futex(&thread->done, FUTEX_WAIT, 0u);
        if (__sync_val_compare_and_swap(&thread->done, 1u, 1u) == 0u) {
            (void)__wmos_pt_syscall0(SYS_SCHED_YIELD);
        }
    }
    if (retval) {
        *retval = thread->retval;
    }
    if (thread->map_base && thread->map_size > 0) {
        (void)__wmos_pt_syscall2(SYS_MUNMAP, (long)thread->map_base, (long)thread->map_size);
    }
    return 0;
}

static inline int pthread_equal(pthread_t a, pthread_t b) {
    return a == b;
}

#endif /* _WMOS_PTHREAD_H */
