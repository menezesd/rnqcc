// The virt machine starts at EL1 with RAM beginning at 0x40000000.
.text
.global _start
_start:
    mov x0, #0x47ff0000
    mov sp, x0
    mov x0, #(3 << 20)
    msr cpacr_el1, x0
    isb
    bl main

    // SYS_EXIT_EXTENDED reports main's return value to the host.
    mov w2, w0
    mov x3, #0x26
    movk x3, #2, lsl #16
    stp x3, x2, [sp, #-16]!
    mov x1, sp
    mov x0, #0x20
    hlt #0xf000
    b .

// AAPCS64 requires the low 64 bits of v8-v15 to survive a call.
.global check_fp_preservation
check_fp_preservation:
    stp x29, x30, [sp, #-80]!
    mov x29, sp
    stp d8, d9, [sp, #16]
    stp d10, d11, [sp, #32]
    stp d12, d13, [sp, #48]
    stp d14, d15, [sp, #64]
    .irp n,8,9,10,11,12,13,14,15
    movi v\n\().8b, #\n
    .endr
    fmov s0, #1.0
    fmov s1, #2.0
    fmov s2, #3.0
    bl rn_hfa
    mov w0, #1
    .irp n,8,9,10,11,12,13,14,15
    movi v0.8b, #\n
    fmov x1, d0
    fmov x2, d\n
    cmp x1, x2
    csel w0, w0, wzr, eq
    .endr
    ldp d8, d9, [sp, #16]
    ldp d10, d11, [sp, #32]
    ldp d12, d13, [sp, #48]
    ldp d14, d15, [sp, #64]
    ldp x29, x30, [sp], #80
    ret
