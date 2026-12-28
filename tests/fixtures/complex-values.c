/* _Complex arithmetic, conversions, initializers and calls. */
#include <complex.h>
#include <stdarg.h>
#include <stdio.h>
#define SHOW(e) printf("%s %g %g\n", #e, (double)__real__(e), (double)__imag__(e))
void unprototyped(), unprototyped_float();
#define OPERATIONS(ty, name) \
__attribute__((noinline)) _Complex ty name(_Complex ty a, _Complex ty b, ty r) { \
    _Complex ty list[3] = {a, 2i, 3 + 1i}; struct { int k; _Complex ty z; } s = {1, b}; \
    static _Complex ty fixed[2] = {2i, 1 + 3i}; _Complex ty c = a; \
    SHOW(a + b); SHOW(a - b); SHOW(a * b); SHOW(a / b); SHOW(a + r); SHOW(r - a); SHOW(a * r); \
    SHOW(a / r); SHOW(-a); SHOW(~a); SHOW(list[1]); SHOW(list[2]); SHOW(s.z); SHOW(fixed[1]); \
    c += b; SHOW(c); c -= r; SHOW(c); c *= b; SHOW(c); c /= r; SHOW(c); __imag__ c = r; SHOW(c); \
    printf("%d %d %d %d %d\n", a == b, a != b, a == a, !a, a && b); \
    SHOW(r ? a : b); SHOW((_Complex float)a); SHOW((_Complex double)b); SHOW((ty)a); return a * s.z + list[0]; }
OPERATIONS(float, floats)
OPERATIONS(double, doubles)
OPERATIONS(long double, long_doubles)
OPERATIONS(int, ints)
OPERATIONS(short, shorts)
__attribute__((noinline)) double _Complex sum(int n, ...) {
    va_list ap; double _Complex total = 0; va_start(ap, n);
    for (int i = 0; i < n; i++) { total += va_arg(ap, double _Complex); total += va_arg(ap, int); }
    va_end(ap); return total; }
int main(void) {
    SHOW(floats(1 + 2i, 3 - 4i, 2)); SHOW(doubles(1 + 2i, 3 - 4i, 2)); SHOW(long_doubles(1 + 2i, 3 - 4i, 2));
    SHOW(ints(7 + 2i, 3 - 4i, 2)); SHOW(shorts(7 + 2i, 3 - 4i, 2));
    SHOW(sum(3, 1 + 1.0i, 1, 2 + 2.0i, 2, 3 + 3.0i, 3));
    unprototyped(1, 2 + 3.0i, 4.5); unprototyped_float(5 + 6.0fi, 7); return 0; }
void unprototyped(int k, double _Complex z, double d) { printf("%d %g %g %g\n", k, creal(z), cimag(z), d); }
void unprototyped_float(float _Complex z, int k) { printf("%g %g %d\n", crealf(z), cimagf(z), k); }
