#if defined(__i386__)
#define WORD 4
#if defined(__LP64__) || !defined(__ILP32__) || __SIZEOF_LONG__ != 4 || __SIZEOF_POINTER__ != 4
#error wrong i386 predefines
#endif
#elif defined(__riscv) && __riscv_xlen == 64
#define WORD 8
#else
#error unsupported target
#endif

typedef __SIZE_TYPE__ size_type;
typedef __PTRDIFF_TYPE__ difference;
typedef unsigned long long wide;

struct trio {
    unsigned int first;
    int second;
    long third;
};
struct big {
    long x, y, z, w, extra;
};
struct layout {
    unsigned char tag;
    void *cursor;
    wide count;
};

_Static_assert(sizeof(void *) == WORD, "pointer size");
_Static_assert(sizeof(long) == WORD, "long size");
_Static_assert(sizeof(size_type) == WORD, "size_t");
_Static_assert(sizeof(difference) == WORD, "ptrdiff_t");
_Static_assert(sizeof(wide) == 8, "64-bit integer");
_Static_assert(sizeof(struct layout) == 2 * WORD + 8, "aggregate layout");

extern int numbers[];
extern int *middle;
extern int (*callback)(int);
int narrow(signed char a, unsigned short b, int c);
int ten(int, int, int, int, int, int, int, int, int, int);
int indirect(int (*)(int), int);
int variadic(int, ...);
struct trio transform(struct trio, int);
struct big rotate(struct big);
int recursive(int);
int alias_recursive(int);
struct two_words { int x, y; };
int packed_args(struct two_words v, int add);
