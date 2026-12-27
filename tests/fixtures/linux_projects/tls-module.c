/* Built with rnqcc as part of the dlopen test. */
struct counters {
    int count;
    double value;
};

__thread struct counters totals = { 40, 2.5 };
static __thread int calls;

static int check(int first, int second, int third, int fourth) {
    return first == 11 && second == 22 && third == 33 && fourth == 44;
}

int update(int increment, int expected) {
    if (totals.count != expected || totals.value != 2.5 + calls)
        return -1;
    int *p = &totals.count;
    *p += increment;
    totals.value += 1.0;
    if (!check(11, 22, 33, 44 + calls - calls))
        return -2;
    ++calls;
    return totals.count;
}
