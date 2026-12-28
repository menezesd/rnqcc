// Exercise musl startup and the binary128 compiler runtime in the guest.
#include <unistd.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static volatile long double x = 7.5L;
static volatile long double y = 2.5L;

static __attribute__((noinline)) long double _Complex
product(long double _Complex a, _Complex long double b) {
    return a * b;
}

int main(void) {
    if (x + y != 10.0L) return 1;
    if (x - y != 5.0L) return 2;
    if (x * y != 18.75L) return 3;
    if (x / y != 3.0L) return 4;
    if (!(x > y) || x == y || y >= x) return 5;
    volatile int i = -42;
    volatile unsigned long u = 0xfedcba9876543210UL;
    volatile __int128 big = (__int128)1 << 108;
    if ((long double)i != -42.L || (unsigned long)(long double)u != u) return 6;
    if ((__int128)(long double)big != big || (unsigned short)x != 7) return 7;
    volatile double d = -1.25;
    volatile float f = 0.75f;
    if ((double)(long double)d != d || (float)(long double)f != f) return 8;
    char *end;
    if (strtod("42.5xyz", &end) != 42.5 || strcmp(end, "xyz")) return 9;
    if (strtof("5e1", 0) != 50 || strtold("0x1p+1", 0) != 2.0L) return 10;
    char buf[80];
    if (snprintf(buf, sizeof buf, "%.2f %.1Lf", d, x) != 9
        || strcmp(buf, "-1.25 7.5")) return 11;
    volatile long double precise = 1.0L + 0x1p-80L;
    if (__builtin_fabsl(-precise) != precise
        || __builtin_copysignl(precise, -1.0L) != -precise) return 12;
    long double _Complex z = product(x + 1.0Li, y - 2.0Li);
    if (__real__ z != 20.75L || __imag__ z != -12.5L) return 13;
    static const char pass[] = "PASS binary128\n";
    return write(1, pass, sizeof(pass)-1) != sizeof(pass)-1;
}
