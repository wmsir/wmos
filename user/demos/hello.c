#include <stdio.h>
#include <unistd.h>
#include <wmos.h>

int main(int argc, char **argv) {
    printf("Hello from WMOS Native C99 (TinyCC ELF64)!\n");
    printf("PID=%d Uptime=%lds argc=%d\n", getpid(), wmos_uptime(), argc);
    if (argc > 1) {
        printf("Args:");
        for (int i = 1; i < argc; i++) {
            printf(" [%d]=%s", i, argv[i]);
        }
        printf("\n");
    }
    int sum = 0;
    for (int i = 1; i <= 100; i++) sum += i;
    printf("Gauss sum(1..100) = %d\n", sum);
    return 0;
}
