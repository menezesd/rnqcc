/* Every benchmark is a separate entry point. The driver lives in another
 * translation unit to keep input generation, calls and checks identical. */
void arrays(unsigned *d, const unsigned *a, const unsigned *b, unsigned n) {
    for (unsigned i = 0; i < n; ++i)
        d[i] = a[i] + b[i];
}

void floating(float *d, const float *a, const float *b, unsigned n) {
    for (unsigned i = 0; i < n; ++i)
        d[i] = a[i] * b[i];
}

extern unsigned adjust(unsigned);

/* Eight distinct values are live across the call. */
unsigned pressure(const unsigned *p, unsigned n, unsigned x) {
    for (unsigned i = 0; i + 7 < n; i += 8) {
        unsigned a = p[i], b = p[i+1], c = p[i+2], d = p[i+3];
        unsigned e = p[i+4], f = p[i+5], g = p[i+6], h = p[i+7];
        x = adjust(x + a + b + c + d + e + f + g + h);
        x = (x + a) ^ (x - b) ^ (x * c) ^ (x | d);
        x = (x - e) ^ (x + f) ^ (x | g) ^ (x & h);
    }
    return x;
}

unsigned branch(const unsigned *p, unsigned n, unsigned seed) {
    unsigned sum = 1, x = seed;
    for (unsigned i = 0; i < n; ++i) {
        unsigned z = p[i] ^ x;
        if (z & 1) {
            sum += (seed * 13u + 29u) ^ z;
            x = (x ^ z) + sum;
        } else {
            sum ^= (seed * 13u + 29u) + z;
            x = (x >> 3) ^ sum;
        }
    }
    return sum + x;
}

