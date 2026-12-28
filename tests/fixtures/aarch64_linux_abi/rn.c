struct pair { float x, y, z; };
struct big { long a, b, c; };

long host_wide(long, __int128, long);
struct pair host_hfa(struct pair);
struct big host_big(struct big, long);
long host_spill(long, long, long, long, long, long, long, __int128, long);
float host_hfa_spill(double, double, double, double, double, double, double, double,
                     struct pair, float);
int host_complex(double, double, double, double, double, double, double, _Complex float, float);
int host_check(void);

long rn_wide(long a, __int128 x, long y) { return a + (long)(x >> 64) + y; }
struct pair rn_hfa(struct pair p) { p.x += 1; p.y += 2; p.z += 3; return p; }
struct big rn_big(struct big b, long x) { b.a += x; b.b += 2*x; b.c += 3*x; return b; }
long rn_spill(long a, long b, long c, long d, long e, long f, long g,
              __int128 x, long y) {
    return a+b+c+d+e+f+g+(long)(x >> 64)+y;
}
float rn_hfa_spill(double a, double b, double c, double d, double e, double f,
                   double g, double h, struct pair p, float tail) {
    return a+b+c+d+e+f+g+h+p.x+p.y+p.z+tail;
}
int rn_complex(double a, double b, double c, double d, double e, double f, double g,
               _Complex float z, float tail) {
    return a+b+c+d+e+f+g == 28 && __real__ z == 8 && __imag__ z == 9 && tail == 10;
}
long host_read_list(__builtin_va_list);
int host_variadic(int, ...);

long rn_read_list(__builtin_va_list ap) {
    long sum = 0;
    for (int i = 0; i < 10; ++i) sum += __builtin_va_arg(ap, long);
    return sum;
}

int rn_variadic(int first, ...) {
    __builtin_va_list ap, copy;
    __builtin_va_start(ap, first);
    __builtin_va_copy(copy, ap);
    long sum = host_read_list(ap);
    double d = __builtin_va_arg(ap, double);
    long x = __builtin_va_arg(ap, long);
    long y = __builtin_va_arg(copy, long);
    __builtin_va_end(copy);
    __builtin_va_end(ap);
    return sizeof(ap) == 32 && first == 7 && sum == 55 && x == 1 && y == 1 && d == 2.5;
}

int host_pairs(double, ...);

int rn_pairs(double first, ...) {
    __builtin_va_list ap;
    __builtin_va_start(ap, first);
    _Complex float a = __builtin_va_arg(ap, _Complex float);
    _Complex double b = __builtin_va_arg(ap, _Complex double);
    _Complex float c = __builtin_va_arg(ap, _Complex float);
    // With only v7 free, the whole pair and the following double spill.
    _Complex double d = __builtin_va_arg(ap, _Complex double);
    double tail = __builtin_va_arg(ap, double);
    long word = __builtin_va_arg(ap, long);
    __builtin_va_end(ap);
    return first == 1 && __real__ a == 8 && __imag__ a == 9 &&
           __real__ b == 10 && __imag__ b == 11 &&
           __real__ c == 8 && __imag__ c == 9 &&
           __real__ d == 10 && __imag__ d == 11 && tail == 12 && word == 13;
}

typedef unsigned Vec __attribute__((vector_size(16)));
typedef unsigned short Half __attribute__((vector_size(8)));
Vec host_add(Vec, Vec);
int host_vectors(Vec, int, ...);

Vec rn_add(Vec a, Vec b) { return a + b; }

int rn_vectors(Vec named, int n, ...) {
    __builtin_va_list ap;
    __builtin_va_start(ap, n);
    Vec v = __builtin_va_arg(ap, Vec);
    Half h = __builtin_va_arg(ap, Half);
    Vec sum = host_add(named, v);
    if (sum[0] != 6 || sum[1] != 8 || sum[2] != 10 || sum[3] != 12) return 0;
    if (h[0] != 27 || h[3] != 30) return 0;
    for (int i=0; i<6; i++)
        if (__builtin_va_arg(ap, double) != i+0.5) return 0;
    Vec spilled = __builtin_va_arg(ap, Vec);
    __builtin_va_end(ap);
    return spilled[0] == 5 && spilled[3] == 8;
}

// Keep more GP and FP values live across a call than can fit into the
// preserved registers. The last two arguments also exercise outgoing slots.
long trash_callers(long, long, long, long, long, long, long, long, long, long);
long rn_pressure(const long *p, const double *q) {
    long a=p[0], b=p[1], c=p[2], d=p[3], e=p[4], f=p[5], g=p[6], h=p[7];
    long i=p[8], j=p[9], k=p[10], l=p[11];
    double m=q[0], n=q[1], o=q[2], r=q[3], s=q[4], t=q[5], u=q[6];
    double v=q[7], w=q[8], x=q[9];
    long result = trash_callers(a,b,c,d,e,f,g,h,i,j);
    return result+a+b+c+d+e+f+g+h+i+j+k+l+(long)(m+n+o+r+s+t+u+v+w+x);
}

/* Keep the field address live across a call returning a value of the same
 * width. Reassigning an already shared spill slot can overwrite that address. */
struct tick { long sec, nsec; };
struct sample { long initial; struct tick wall; long real, next; int tai; };
extern void host_normal(struct tick *, long, long);
extern long host_convert(struct tick);
extern long host_shift(int, long);

void rn_assign(struct sample *c, struct tick p) {
    struct tick tmp;
    host_normal(&tmp, -c->wall.sec, -c->wall.nsec);
    if (c->real != host_convert(tmp)) c->initial = 2;
    c->wall = p;
    host_normal(&tmp, -p.sec, -p.nsec);
    c->real = host_convert(tmp);
    c->next = c->real + host_shift(c->tai, 0);
}

int main(void) {
    Vec left = {1,2,3,4}, right = {5,6,7,8};
    Half h = {27,28,29,30};
    if (!host_vectors(left, 1, right, h, 0.5,1.5,2.5,3.5,4.5,5.5,right)) return 19;
    if (!host_variadic(7, 1L, 2.5, 2L, 3L, 4L, 5L, 6L, 7L, 8L, 9L, 10L)) return 27;
    __int128 w = ((__int128)1 << 100) | 42;
    struct pair p = {1, 2, 3};
    struct big b = {1, 2, 3};
    struct pair q = host_hfa(p);
    struct big r = host_big(b, 4);
    _Complex float z; __real__ z = 8; __imag__ z = 9;
    _Complex double w2; __real__ w2 = 10; __imag__ w2 = 11;
    if (!host_pairs(1, z, w2, z, w2, 12.0, 13L)) return 30;
    if (host_wide(5,w,7) != ((1L<<36)+12)) return 21;
    if (host_spill(1,2,3,4,5,6,7,w,9) != ((1L<<36)+37)) return 22;
    if (host_hfa_spill(1,2,3,4,5,6,7,8,p,7) != 49) return 23;
    if (q.x != 2 || q.y != 4 || q.z != 6) return 24;
    if (r.a != 5 || r.b != 10 || r.c != 15 || b.a != 1) return 25;
    if (!host_complex(1,2,3,4,5,6,7,z,10)) return 26;
    return host_check();
}
