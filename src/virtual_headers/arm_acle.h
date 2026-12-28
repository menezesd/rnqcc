/* Arm C Language Extensions subset for rnqcc. The CRC32 instructions are an
   optional extension of Armv8-A, so callers test for them at run time. */
#ifndef __rnqcc_arm_acle_h
#define __rnqcc_arm_acle_h
#include "rnqcc_arm_types.h"

#define __rnqcc_acle static __inline__ __attribute__((__always_inline__, __unused__))

#define __rnqcc_crc(name, insn, type, reg)                                    \
    __rnqcc_acle uint32_t name(uint32_t __crc, type __data) {                 \
        uint32_t __out;                                                       \
        __asm__(".arch_extension crc\n\t" insn " %w0, %w1, %" reg "2"         \
                : "=r"(__out) : "r"(__crc), "r"(__data));                     \
        return __out;                                                         \
    }
__rnqcc_crc(__crc32b, "crc32b", uint8_t, "w")
__rnqcc_crc(__crc32h, "crc32h", uint16_t, "w")
__rnqcc_crc(__crc32w, "crc32w", uint32_t, "w")
__rnqcc_crc(__crc32d, "crc32x", uint64_t, "x")
__rnqcc_crc(__crc32cb, "crc32cb", uint8_t, "w")
__rnqcc_crc(__crc32ch, "crc32ch", uint16_t, "w")
__rnqcc_crc(__crc32cw, "crc32cw", uint32_t, "w")
__rnqcc_crc(__crc32cd, "crc32cx", uint64_t, "x")
#undef __rnqcc_crc

#define __rnqcc_unary(name, insn, type, reg, result)                          \
    __rnqcc_acle result name(type __value) {                                  \
        type __out;                                                           \
        __asm__(insn " %" reg "0, %" reg "1" : "=r"(__out) : "r"(__value));   \
        return (result)__out;                                                 \
    }
__rnqcc_unary(__rbit, "rbit", uint32_t, "w", uint32_t)
__rnqcc_unary(__rbitl, "rbit", unsigned long, "x", unsigned long)
__rnqcc_unary(__rbitll, "rbit", uint64_t, "x", uint64_t)
__rnqcc_unary(__rev, "rev", uint32_t, "w", uint32_t)
__rnqcc_unary(__revl, "rev", unsigned long, "x", unsigned long)
__rnqcc_unary(__revll, "rev", uint64_t, "x", uint64_t)
__rnqcc_unary(__rev16, "rev16", uint32_t, "w", uint32_t)
__rnqcc_unary(__rev16l, "rev16", unsigned long, "x", unsigned long)
__rnqcc_unary(__rev16ll, "rev16", uint64_t, "x", uint64_t)
__rnqcc_unary(__clz, "clz", uint32_t, "w", unsigned int)
__rnqcc_unary(__clzl, "clz", unsigned long, "x", unsigned int)
__rnqcc_unary(__clzll, "clz", uint64_t, "x", unsigned int)
__rnqcc_unary(__cls, "cls", uint32_t, "w", unsigned int)
__rnqcc_unary(__clsl, "cls", unsigned long, "x", unsigned int)
__rnqcc_unary(__clsll, "cls", uint64_t, "x", unsigned int)
#undef __rnqcc_unary

__rnqcc_acle int16_t __revsh(int16_t __value) {
    return (int16_t)__builtin_bswap16((uint16_t)__value);
}
__rnqcc_acle uint32_t __ror(uint32_t __value, uint32_t __count) {
    __count &= 31;
    return (__value >> __count) | (__value << (-__count & 31));
}
__rnqcc_acle uint64_t __rorll(uint64_t __value, uint32_t __count) {
    __count &= 63;
    return (__value >> __count) | (__value << (-__count & 63));
}
__rnqcc_acle unsigned long __rorl(unsigned long __value, uint32_t __count) {
    return (unsigned long)__rorll(__value, __count);
}

#define __nop() __asm__ __volatile__("nop")
#define __yield() __asm__ __volatile__("yield" : : : "memory")
#define __wfe() __asm__ __volatile__("wfe" : : : "memory")
#define __wfi() __asm__ __volatile__("wfi" : : : "memory")
#define __sev() __asm__ __volatile__("sev" : : : "memory")
#define __sevl() __asm__ __volatile__("sevl" : : : "memory")
#define __dmb(option) __asm__ __volatile__("dmb %0" : : "i"(option) : "memory")
#define __dsb(option) __asm__ __volatile__("dsb %0" : : "i"(option) : "memory")
#define __isb(option) __asm__ __volatile__("isb %0" : : "i"(option) : "memory")
#define __pld(address) __builtin_prefetch(address)

#endif
