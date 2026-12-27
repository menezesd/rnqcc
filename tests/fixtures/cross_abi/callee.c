#include "api.h"
int numbers[] = {-1, 5, 9, 13};
int *middle = &numbers[2];

static int times_three(int n) { return n * 3; }
int (*callback)(int) = times_three;

int narrow(signed char a, unsigned short b, int c) {
    return a + b - c;
}

int ten(int a, int b, int c, int d, int e, int f, int g, int h, int i, int j) {
    return a - b + c*3 + d*5 - e*7 + f*11 - g*13 + h*17 - i*19 + j*23;
}

int indirect(int (*f)(int), int value) { return f(value) + 1; }

int variadic(int count, ...) {
    __builtin_va_list ap, saved;
    __builtin_va_start(ap, count);
    __builtin_va_copy(saved, ap);
    int sum = 0;
    for (int i = 0; i < count; ++i)
        sum += __builtin_va_arg(ap, int);
    wide last = __builtin_va_arg(ap, wide);
    int *p = __builtin_va_arg(ap, int *);
    int first = __builtin_va_arg(saved, int);
    __builtin_va_end(ap);
    __builtin_va_end(saved);
    return sum + first + (int)(last >> 32) + *p;
}

struct trio transform(struct trio t, int delta) {
    t.first += delta;
    t.second *= -2;
    t.third += t.first;
    return t;
}
struct big rotate(struct big t) {
    long v = t.x;
    t.x = t.extra;
    t.extra = v;
    t.z += t.y;
    return t;
}
int recursive(int n) {
    if (n <= 1) return 1;
    return n * recursive(n - 1);
}

int alias_recursive(int) __attribute__((weak, alias("recursive")));
int packed_args(struct two_words pair, int add) {
    return pair.x + 2 * pair.y + add;
}
