// Compile this translation unit directly to ELF, then link with the system CC.
extern int printf(const char *, ...);
extern _Thread_local double increment;
_Thread_local double total;
static _Thread_local float scale = 1.5f;

__attribute__((constructor)) static void initialize(void) {
    total = scale + increment;
}

double step(int count, ...) {
    __builtin_va_list args;
    __builtin_va_start(args, count);
    for (int i = 0; i < count; i++)
        total += __builtin_va_arg(args, double);
    __builtin_va_end(args);
    scale += 1.0f;
    return total += increment;
}

__attribute__((destructor)) static void report(void) {
    printf("%.2f %.2f\n", total, scale);
}
