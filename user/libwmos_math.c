/*
 * WMOS v37.0.0 Native Position-Independent Shared Library (libwmos_math.so)
 * Built as freestanding x86-64-v1 ELF64 ET_DYN (-fPIC -shared -nostdlib) and loaded
 * dynamically at runtime via kernel ELF64 DT_NEEDED + GOT/PLT relocation.
 */

long wmos_add(long a, long b) {
    return a + b;
}

long wmos_mul(long a, long b) {
    return a * b;
}

long wmos_fib(int n) {
    if (n <= 1) {
        return n;
    }
    long a = 0;
    long b = 1;
    for (int i = 2; i <= n; i++) {
        long c = a + b;
        a = b;
        b = c;
    }
    return b;
}

const char *wmos_lib_version(void) {
    return "libwmos_math.so.1";
}
