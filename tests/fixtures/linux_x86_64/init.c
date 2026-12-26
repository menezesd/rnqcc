// Check both outcomes of the flag output used by Linux try_cmpxchg().
static int replace(long *ptr, long expected, long value) {
    int success;
    asm volatile("cmpxchgq %3, %1"
                 : "=@ccz"(success), "+m"(*ptr), "+a"(expected)
                 : "r"(value));
    return success;
}

extern long getpid(void);
extern long write(int, const void *, unsigned long);

int main(void) {
    static const char msg[] = "rnqcc: x86_64 PID 1 passed\n";
    long n = 7;
    if (getpid() != 1) return 1;
    if (replace(&n, 6, 42) != 0 || n != 7) return 2;
    if (replace(&n, 7, 42) != 1 || n != 42) return 3;
    return write(1, msg, sizeof(msg) - 1) != sizeof(msg) - 1;
}
