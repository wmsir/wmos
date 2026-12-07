#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>

static uint64_t fib(int n) {
    uint64_t a = 0, b = 1;
    for (int i = 0; i < n; i++) {
        uint64_t t = a + b;
        a = b;
        b = t;
    }
    return a;
}

static int cmp_int(const void *a, const void *b) {
    int x = *(const int *)a;
    int y = *(const int *)b;
    return (x > y) - (x < y);
}

int main(void) {
    int n = 10;
    int *arr = (int *)malloc((size_t)n * sizeof(int));
    if (!arr) return 1;
    int seed[10] = { 42, 7, 99, 13, 256, 3, 18, 64, 1, 88 };
    for (int i = 0; i < n; i++) arr[i] = seed[i];

    qsort(arr, (size_t)n, sizeof(int), cmp_int);
    printf("Sorted:");
    for (int i = 0; i < n; i++) printf(" %d", arr[i]);
    printf("\n");
    printf("fib(20)=%llu fib(35)=%llu\n",
           (unsigned long long)fib(20),
           (unsigned long long)fib(35));
    free(arr);
    return 0;
}
