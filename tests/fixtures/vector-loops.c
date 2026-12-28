/* Loops the vectorizer rewrites, over lengths around every boundary and
 * with overlapping operands. The output of a scalar build is the reference. */
#include <stdio.h>
#include <string.h>
#define N 80
#define NI __attribute__((noinline))
NI int sum(const int *a, int n) { int s = 0; for (int i = 0; i < n; i++) s += a[i]; return s; }
NI long bytes(const unsigned char *a, unsigned long n) { long s = 0; for (unsigned long i = 0; i < n; i++) s += a[i]; return s; }
NI int dot(const short *a, const short *b, int n) { int s = 3; for (int i = 0; i < n; i++) s += a[i] * b[i]; return s; }
NI unsigned fold(const unsigned *p, const unsigned *e) { unsigned s = 5; while (p != e) s ^= *p++; return s; }
NI void step(int *d, const int *a, int n) { for (int i = 0; i < n; i++) d[i] = a[i] * 3 - i; }
NI void slope(float *a, const float *b, unsigned n) { for (unsigned i = 1; i < n; i++) a[i] = (b[i] - b[i - 1]) * 0.5f; }
NI void axpy(double *y, const double *x, double k, int n) { for (int i = 0; i < n; i++) y[i] += k * x[i]; }
NI void narrow(signed char *d, const int *a, int n) { for (int i = 0; i < n; i++) d[i] = a[i] >> 3; }
NI void square(int *d, int n) { for (int i = 0; i < n; i++) d[i] = i * i + 200 * i; }
NI void copy(unsigned char *d, const unsigned char *s, int n) { while (n--) *d++ = *s++ ^ 0x55; }
NI unsigned char wraps(const int *a, unsigned char from, unsigned n) { int s = 0; for (unsigned char i = from; n--; i++) s += a[i & 63]; return s; }
static int a[N], b[N]; static short h[N]; static float f[N], g[N]; static double x[N], y[N]; static unsigned char c[N * 4];
static void reset(void) { for (int i = 0; i < N; i++) { a[i] = i * 7919 - 90000; b[i] = -i; h[i] = i * 811; f[i] = i * i; g[i] = 1; x[i] = i / 3.0; y[i] = -i; } for (int i = 0; i < N * 4; i++) c[i] = i * 37; }
static unsigned long hash(const void *p, unsigned long n) { const unsigned char *q = p; unsigned long r = 14695981039346656037ul; while (n--) r = (r ^ *q++) * 1099511628211ul; return r; }
int main(void) {
    for (int n = 0; n < 70; n++) { reset();
        printf("%d: %d %ld %d %u %d", n, sum(a, n), bytes(c, n), dot(h, h + 1, n), fold((unsigned *)a, (unsigned *)a + n), wraps(a, 250, n));
        step(b, a, n); slope(g, f, n); axpy(y, x, 1.5, n); copy(c + 100, c, n); narrow((signed char *)c, a, n);
        printf(" %lx %lx %lx %lx\n", hash(b, sizeof b), hash(g, sizeof g), hash(y, sizeof y), hash(c, sizeof c));
        for (int shift = -5; shift <= 5; shift++) { reset(); step(a + 5 + shift, a + 5, n); copy(c + 9 + shift, c + 9, n); axpy(y + 5 + shift, y + 5, 0.5, n); printf("%lx ", hash(a, sizeof a) ^ hash(c, sizeof c) ^ hash(y, sizeof y)); }
        square(a, n); printf("%lx\n", hash(a, sizeof a)); }
    return 0; }
