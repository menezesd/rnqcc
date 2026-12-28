.text
.global _start
_start:
    mov (%rsp),%rdi
    lea 8(%rsp),%rsi
    call main
    test %eax,%eax
    jnz 1f
    mov $169,%eax
    mov $0xfee1dead,%edi
    mov $0x28121969,%esi
    mov $0x1234567,%edx
    syscall
1:
    mov $60,%eax
    mov $1,%edi
    syscall
.global write
write:
    mov $1,%eax
    syscall
    ret
.global getpid
getpid:
    mov $39,%eax
    syscall
    ret
