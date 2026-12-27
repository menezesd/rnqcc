// Freestanding PID 1. The RISC-V syscall number is in a7 and a0 is in/out.
static long syscall3(long number, long first, long second, long third) {
    register long a0 asm("a0") = first;
    register long a1 asm("a1") = second;
    register long a2 asm("a2") = third;
    register long a7 asm("a7") = number;
    asm volatile("ecall" : "+r"(a0) : "r"(a1), "r"(a2), "r"(a7) : "memory");
    return a0;
}

static int sum(int count, ...) {
    __builtin_va_list args;
    __builtin_va_start(args, count);
    int result = 0;
    while (count--) result += __builtin_va_arg(args, int);
    __builtin_va_end(args);
    return result;
}

void _start(void) {
    static const char ok[] = "rnqcc: RV64 PID 1 passed\n";
    static const char failed[] = "rnqcc: RV64 PID 1 failed\n";
    if (syscall3(172, 0, 0, 0) == 1 && sum(9, 1,2,3,4,5,6,7,8,6) == 42)
        syscall3(64, 1, (long)ok, sizeof(ok) - 1);
    else
        syscall3(64, 1, (long)failed, sizeof(failed) - 1);
    syscall3(142, 0xfee1dead, 672274793, 0x4321fedc);
    syscall3(93, 1, 0, 0);
    for (;;) {}
}
