// This binary uses ld-musl and the shared libc built in the same work tree.
#include <complex.h>
#include <dlfcn.h>
#include <math.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static volatile double x = 0x1.0000002p+0;
static volatile double y = 0x1.ffffffcp-1;
static volatile float a = 0x1.0008p+0f;
static volatile float b = 0x1.fffp-1f;
static volatile double input = 8.0;

int main(void) {
    if (__builtin_fma(x, y, -1.0) != -0x1p-54) return 1;
    if (__builtin_fmaf(a, b, -1.0f) != -0x1p-26f) return 2;
    if (log2(input) != 3.0 || pow(input, 2.0) != 64.0) return 3;
    void *self = dlopen(NULL, RTLD_NOW);
    if (!self) return 4;
    size_t (*length)(const char *) = (size_t (*)(const char *))dlsym(self, "strlen");
    if (!length || length("shared") != 6) return 5;
    char text[64];
    int n = snprintf(text, sizeof(text), "PASS shared musl %ld\n", (long)getpid());
    if (n <= 0 || (size_t)n >= sizeof(text)) return 6;
    long double complex z = cpowl(1.0L + 2.0Li, 2.0L);
    if (!(fabsl(creall(z) + 3.0L) < 1e-12L && fabsl(cimagl(z) - 4.0L) < 1e-12L))
        return 7;
    return write(1, text, n) != n;
}
