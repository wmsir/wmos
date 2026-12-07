#include <stdio.h>
#include <math.h>
#include <string.h>

int main(void) {
    double s2 = sqrt(2.0);
    double h = hypot(3.0, 4.0);
    double rad = M_PI / 6.0;
    printf("SSE2 Math: sqrt(2)=%.6f hypot(3,4)=%.2f sin(30deg)=%.6f\n",
           s2, h, sin(rad));

    const char *path = "/tmp/c_demo_io.txt";
    FILE *w = fopen(path, "w");
    if (!w) {
        fprintf(stderr, "Failed to open %s for writing\n", path);
        return 1;
    }
    fprintf(w, "WMOS_C99_IO_OK pi=%.5f\n", M_PI);
    fclose(w);

    FILE *r = fopen(path, "r");
    if (!r) return 2;
    char line[128];
    if (fgets(line, sizeof(line), r)) {
        printf("ReadBack: %s", line);
    }
    fclose(r);
    return 0;
}
