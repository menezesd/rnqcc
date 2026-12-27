/* Compiled once with the same host compiler for every candidate. */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

void arrays(unsigned *, const unsigned *, const unsigned *, unsigned);
void floating(float *, const float *, const float *, unsigned);
unsigned pressure(const unsigned *, unsigned, unsigned);
unsigned branch(const unsigned *, unsigned, unsigned);

unsigned adjust(unsigned x) {
    return (x >> 7) ^ (x * 33u);
}

int main(int argc, char **argv) {
    enum { N = 1024 };
    unsigned a[N], b[N], out[N], result = 123;
    float x[N], y[N], z[N];
    if (argc != 3) return 1;
    int rounds = atoi(argv[2]);
    for (unsigned i = 0; i < N; ++i) {
        a[i] = (i * 2654435761u) ^ (i * i);
        b[i] = i * 31u + 5u;
        x[i] = (float)(i % 43u) * 0.5f;
        y[i] = (float)(i % 21u) * 0.25f;
    }
    if (!strcmp(argv[1], "arrays")) {
        for (int i = 0; i < rounds; ++i) {
            arrays(out, a, b, N - 1);
            result += out[i % (N - 1)];
        }
        for (int i = 0; i < N - 1; ++i) result = result * 33u ^ out[i];
    } else if (!strcmp(argv[1], "floating")) {
        for (int i = 0; i < rounds; ++i) {
            floating(z, x, y, N - 1);
            result += (unsigned)(8.0f * z[i % (N - 1)]);
        }
        for (int i = 0; i < N - 1; ++i) result = result * 33u ^ (unsigned)(z[i]*8.0f);
    } else if (!strcmp(argv[1], "pressure")) {
        for (int i = 0; i < rounds; ++i) result = pressure(a, N, result);
    } else if (!strcmp(argv[1], "branch")) {
        for (int i = 0; i < rounds; ++i) result = branch(a, N, result);
    } else {
        return 1;
    }
    printf("%u\n", result);
    return 0;
}

