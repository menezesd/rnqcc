/* Kernels written with intrinsics, checked against plain loops. */
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#if defined(__aarch64__)
#include <arm_neon.h>
#else
#include <immintrin.h>
#endif
#define N 96
static uint8_t a[N * 3], b[N * 3];
static int16_t s[N];
static float x[N], y[N];
static int failures;
static void check(const char *name, const void *p, const void *q, size_t n) {
    if (memcmp(p, q, n)) { printf("%s differs\n", name); failures++; }
}

#if defined(__aarch64__)
__attribute__((noinline)) static uint32_t difference(const uint8_t *p, const uint8_t *q, int n) {
    uint32x4_t sum = vdupq_n_u32(0);
    for (int i = 0; i < n; i += 16)
        sum = vpadalq_u16(sum, vpaddlq_u8(vabdq_u8(vld1q_u8(p + i), vld1q_u8(q + i))));
    return vaddvq_u32(sum);
}
__attribute__((noinline)) static void saturate(uint8_t *d, const int16_t *p, int n) {
    for (int i = 0; i < n; i += 16)
        vst1q_u8(d + i, vcombine_u8(vqmovun_s16(vld1q_s16(p + i)), vqmovun_s16(vld1q_s16(p + i + 8))));
}
__attribute__((noinline)) static void scale(float *d, const float *p, float k, int n) {
    for (int i = 0; i < n; i += 4)
        vst1q_f32(d + i, vaddq_f32(vld1q_f32(d + i), vmulq_n_f32(vld1q_f32(p + i), k)));
}
__attribute__((noinline)) static void reverse(uint8_t *d, const uint8_t *p, int n) {
    static const uint8_t order[16] = {15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0};
    for (int i = 0; i < n; i += 16)
        vst1q_u8(d + n - 16 - i, vqtbl1q_u8(vld1q_u8(p + i), vld1q_u8(order)));
}
__attribute__((noinline)) static void larger(int16_t *d, const int16_t *p, int16_t k, int n) {
    int16x8_t limit = vdupq_n_s16(k);
    for (int i = 0; i < n; i += 8) {
        int16x8_t v = vld1q_s16(p + i);
        vst1q_s16(d + i, vbslq_s16(vcgtq_s16(v, limit), vshrq_n_s16(v, 3), limit));
    }
}
#else
__attribute__((noinline)) static uint32_t difference(const uint8_t *p, const uint8_t *q, int n) {
    __m128i sum = _mm_setzero_si128();
    for (int i = 0; i < n; i += 16)
        sum = _mm_add_epi64(sum, _mm_sad_epu8(_mm_loadu_si128((const __m128i *)(p + i)),
                                              _mm_loadu_si128((const __m128i *)(q + i))));
    return _mm_cvtsi128_si32(_mm_add_epi64(sum, _mm_unpackhi_epi64(sum, sum)));
}
__attribute__((noinline)) static void saturate(uint8_t *d, const int16_t *p, int n) {
    const __m128i *q = (const __m128i *)p;
    for (int i = 0; i < n; i += 16, q += 2)
        _mm_storeu_si128((__m128i *)(d + i), _mm_packus_epi16(_mm_loadu_si128(q), _mm_loadu_si128(q + 1)));
}
__attribute__((noinline)) static void scale(float *d, const float *p, float k, int n) {
    for (int i = 0; i < n; i += 4)
        _mm_storeu_ps(d + i, _mm_add_ps(_mm_loadu_ps(d + i), _mm_mul_ps(_mm_loadu_ps(p + i), _mm_set1_ps(k))));
}
__attribute__((noinline)) static void reverse(uint8_t *d, const uint8_t *p, int n) {
    for (int i = 0; i < n; i += 16) {
        __m128i v = _mm_loadu_si128((const __m128i *)(p + i));
        v = _mm_or_si128(_mm_slli_epi16(v, 8), _mm_srli_epi16(v, 8));
        v = _mm_shufflehi_epi16(_mm_shufflelo_epi16(v, _MM_SHUFFLE(0, 1, 2, 3)), _MM_SHUFFLE(0, 1, 2, 3));
        _mm_storeu_si128((__m128i *)(d + n - 16 - i), _mm_shuffle_epi32(v, _MM_SHUFFLE(1, 0, 3, 2)));
    }
}
__attribute__((noinline)) static void larger(int16_t *d, const int16_t *p, int16_t k, int n) {
    __m128i limit = _mm_set1_epi16(k);
    for (int i = 0; i < n; i += 8) {
        __m128i v = _mm_loadu_si128((const __m128i *)(p + i)), m = _mm_cmpgt_epi16(v, limit);
        v = _mm_or_si128(_mm_and_si128(m, _mm_srai_epi16(v, 3)), _mm_andnot_si128(m, limit));
        _mm_storeu_si128((__m128i *)(d + i), v);
    }
}
#endif

int main(void) {
    uint32_t seed = 1, sum = 0;
    for (int i = 0; i < N * 3; i++) {
        seed = seed * 1103515245 + 12345;
        a[i] = seed >> 16;
        b[i] = seed >> 24;
    }
    for (int i = 0; i < N; i++) {
        s[i] = a[i] * 5 - 400;
        x[i] = a[i] / 4.0f;
        y[i] = b[i] - 100.0f;
        sum += a[i] > b[i] ? a[i] - b[i] : b[i] - a[i];
    }
    if (difference(a, b, N) != sum) { puts("difference differs"); failures++; }

    uint8_t bytes[N], plain[N];
    int16_t words[N], plain_words[N];
    float sums[N], plain_sums[N];
    saturate(bytes, s, N);
    for (int i = 0; i < N; i++) plain[i] = s[i] < 0 ? 0 : s[i] > 255 ? 255 : s[i];
    check("saturate", bytes, plain, N);
    reverse(bytes, a, N);
    for (int i = 0; i < N; i++) plain[i] = a[N - 1 - i];
    check("reverse", bytes, plain, N);
    larger(words, s, 100, N);
    for (int i = 0; i < N; i++) plain_words[i] = s[i] > 100 ? s[i] >> 3 : 100;
    check("larger", words, plain_words, sizeof words);
    memcpy(sums, y, sizeof y);
    scale(sums, x, 2.5f, N);
    for (int i = 0; i < N; i++) plain_sums[i] = y[i] + x[i] * 2.5f;
    check("scale", sums, plain_sums, sizeof sums);
#if defined(__aarch64__)
    /* Structure loads and stores take several registers at once. */
    uint8_t swapped[N * 3], plain_swapped[N * 3];
    for (int i = 0; i < N; i += 16) {
        uint8x16x3_t v = vld3q_u8(a + 3 * i);
        uint8x16_t t = v.val[0];
        v.val[0] = v.val[2];
        v.val[2] = t;
        vst3q_u8(swapped + 3 * i, v);
    }
    for (int i = 0; i < N * 3; i++) plain_swapped[i] = a[i / 3 * 3 + 2 - i % 3];
    check("swapped", swapped, plain_swapped, sizeof swapped);
#endif
    puts(failures ? "failed" : "ok");
    return failures;
}
