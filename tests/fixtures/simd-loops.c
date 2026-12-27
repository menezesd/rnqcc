/* Exercise signed and unsigned counters, all 128-bit scalar lane sizes
 * enabled by the loop pass, and pointer arguments in different orders. */
void add32(unsigned *d, const unsigned *a, const unsigned *b, unsigned n) {
    for (unsigned i = 0; i < n; ++i) d[i] = a[i] + b[i];
}
void xor64(unsigned long *d, const unsigned long *a, const unsigned long *b, unsigned long n) {
    for (unsigned long i = 0; i < n; ++i) d[i] = a[i] ^ b[i];
}
void mul32(float *d, const float *a, const float *b, int n) {
    for (int i = 0; i < n; ++i) d[i] = a[i] * b[i];
}
void sub64(double *d, const double *a, const double *b, long n) {
    for (long i = 0; i < n; ++i) d[i] = b[i] - a[i];
}

