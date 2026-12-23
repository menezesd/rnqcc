/* Deterministic unsigned arithmetic. Keep setup and I/O outside the hot loop. */
#include <stdio.h>
#include <stdlib.h>

unsigned kernel(const unsigned *a, unsigned n, unsigned seed) {
    unsigned x = seed, y = 0;
    for (unsigned i = 0; i < n; ++i) {
        x = (x ^ a[i]) * 16777619u;
        y += (i * 37u) ^ (x >> 3);
    }
    return x + y;
}

int main(int argc, char **argv) {
    unsigned a[1024], result = 1;
    int rounds = argc > 1 ? atoi(argv[1]) : 10000;
    for (unsigned i = 0; i < 1024; ++i) a[i] = i * i + 31;
    for (int j = 0; j < rounds; ++j) result = kernel(a, 1024, result);
    printf("%u\n", result);
    return 0;
}
