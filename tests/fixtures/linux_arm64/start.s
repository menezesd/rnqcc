.text
.global _start
_start:
    mov x0, #0x47ff0000
    mov sp, x0
    mov x0, #(3 << 20)
    msr cpacr_el1, x0
    isb
    bl main
    // Semihosting SYS_EXIT_EXTENDED with the test's status.
    mov w2, w0
    mov x3, #0x26
    movk x3, #2, lsl #16
    stp x3, x2, [sp, #-16]!
    mov x1, sp
    mov x0, #0x20
    hlt #0xf000
    b .
