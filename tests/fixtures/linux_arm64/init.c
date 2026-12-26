// Freestanding PID 1. Exercise the time function in the mapped arm64 vDSO.
extern long getpid(void);
extern long write(int fd, const void *buf, unsigned long size);

struct timespec { long sec, nsec; };
typedef int (*clock_fn)(int, struct timespec *);

int main(unsigned long *stack) {
    static const char message[] = "rnqcc: reached userspace as PID 1\n";
    static const char clock_ok[] = "rnqcc: vDSO clock_gettime passed\n";
    if (getpid() != 1) return 1;
    if (write(1, message, sizeof(message) - 1) != sizeof(message) - 1) return 2;

    // The ELF auxiliary vector follows argc, argv and the environment.
    unsigned long *p = stack + stack[0] + 2;
    while (*p) ++p;
    for (++p; p[0]; p += 2) {
        if (p[0] != 33) continue; // AT_SYSINFO_EHDR
        clock_fn read_clock = (clock_fn)(p[1] + VDSO_CLOCK_GETTIME);
        struct timespec now = { -1, -1 };
        if (read_clock(1, &now) != 0) return 3; // CLOCK_MONOTONIC
        if (now.sec < 0 || now.nsec < 0 || now.nsec >= 1000000000) return 4;
        return write(1, clock_ok, sizeof(clock_ok) - 1) != sizeof(clock_ok) - 1;
    }
    return 5;
}
