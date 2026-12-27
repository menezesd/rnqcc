#include "api.h"
static int plus_five(int n) { return n + 5; }
int check(void) {
    if (middle != numbers + 2 || *middle != 9) return 1;
    if (numbers - middle != -2 || sizeof(numbers - middle) != WORD) return 2;
    if (narrow(-7, 65530, 50) != 65473) return 3;
    if (ten(1,2,3,4,5,6,7,8,9,10) != 163) return 4;
    if (indirect(plus_five, 36) != 42 || callback(14) != 42) return 5;
    if (variadic(9, 1,2,3,4,5,6,7,8,9, 0x123456789ULL, middle) != 56) return 6;
    struct trio t = {6, -8, 40};
    t = transform(t, 3);
    if (t.first != 9 || t.second != 16 || t.third != 49) return 7;
    struct big b = {4, 7, 8, 1, 6};
    b = rotate(b);
    if (b.x != 6 || b.y != 7 || b.z != 15 || b.w != 1 || b.extra != 4) return 8;
    if (recursive(6) != 720) return 9;
    if (alias_recursive(5) != 120) return 10;
    struct two_words words = {17, 12};
    if (packed_args(words, 1) != 42) return 11;
    return 0;
}
