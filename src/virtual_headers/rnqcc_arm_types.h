/* Cross preprocessing with an x86 host's stdint.h can select the wrong
   glibc ABI. The Arm intrinsic headers need only these exact-width types. */
#ifndef __RNQCC_ARM_TYPES_H
#define __RNQCC_ARM_TYPES_H
typedef __INT8_TYPE__ int8_t;
typedef __INT16_TYPE__ int16_t;
typedef __INT32_TYPE__ int32_t;
typedef __INT64_TYPE__ int64_t;
typedef __UINT8_TYPE__ uint8_t;
typedef __UINT16_TYPE__ uint16_t;
typedef __UINT32_TYPE__ uint32_t;
typedef __UINT64_TYPE__ uint64_t;
#endif
