struct pair { float x, y, z; };
struct big { long a, b, c; };

long rn_wide(long, __int128, long);
struct pair rn_hfa(struct pair);
struct big rn_big(struct big, long);
long rn_spill(long, long, long, long, long, long, long, __int128, long);
float rn_hfa_spill(double, double, double, double, double, double, double, double,
                   struct pair, float);
int rn_complex(double, double, double, double, double, double, double, _Complex float, float);
int check_fp_preservation(void);

long host_wide(long a, __int128 x, long y) { return a + (long)(x >> 64) + y; }
struct pair host_hfa(struct pair p) { p.x += 1; p.y += 2; p.z += 3; return p; }
struct big host_big(struct big b, long x) { b.a += x; b.b += 2*x; b.c += 3*x; return b; }
long host_spill(long a, long b, long c, long d, long e, long f, long g,
                __int128 x, long y) {
    return a+b+c+d+e+f+g+(long)(x >> 64)+y;
}
float host_hfa_spill(double a, double b, double c, double d, double e, double f,
                     double g, double h, struct pair p, float tail) {
    return a+b+c+d+e+f+g+h+p.x+p.y+p.z+tail;
}
int host_complex(double a, double b, double c, double d, double e, double f, double g,
                 _Complex float z, float tail) {
    return a+b+c+d+e+f+g == 28 && __real__ z == 8 && __imag__ z == 9 && tail == 10;
}
int host_check(void) {
    __int128 w = ((__int128)1 << 100) | 42;
    struct pair p = {1, 2, 3};
    struct big b = {1, 2, 3};
    struct pair q = rn_hfa(p);
    struct big r = rn_big(b, 4);
    _Complex float z; __real__ z = 8; __imag__ z = 9;
    if (rn_wide(5,w,7) != ((1L<<36)+12)) return 11;
    if (rn_spill(1,2,3,4,5,6,7,w,9) != ((1L<<36)+37)) return 12;
    if (rn_hfa_spill(1,2,3,4,5,6,7,8,p,7) != 49) return 13;
    if (q.x != 2 || q.y != 4 || q.z != 6) return 14;
    if (r.a != 5 || r.b != 10 || r.c != 15 || b.a != 1) return 15;
    if (!check_fp_preservation()) return 16;
    if (!rn_complex(1,2,3,4,5,6,7,z,10)) return 17;
    return 0;
}
