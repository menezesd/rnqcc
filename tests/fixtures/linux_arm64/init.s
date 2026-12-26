.text
.global _start
_start:
    mov x0, sp
    bl main
    cbnz w0, 1f
    // reboot(LINUX_REBOOT_MAGIC1, LINUX_REBOOT_MAGIC2, POWER_OFF, 0)
    ldr w0, =0xfee1dead
    ldr w1, =0x28121969
    ldr w2, =0x4321fedc
    mov x3, #0
    mov x8, #142
    svc #0
1:  mov x0, #1
    mov x8, #93
    svc #0
.global getpid
getpid:
    mov x8, #172
    svc #0
    ret
.global write
write:
    mov x8, #64
    svc #0
    ret
