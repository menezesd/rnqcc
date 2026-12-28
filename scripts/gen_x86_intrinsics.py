#!/usr/bin/env python3
"""Generate src/virtual_headers/rnqcc_x86_intrinsics.h, the SSE to AVX2
intrinsics and the scalar ones of the same processors.

Nearly every intrinsic is a declaration whose asm label spells its
instructions; src/tacky/generator/simd.rs describes the notation.

    gen_x86_intrinsics.py                 write the header
    gen_x86_intrinsics.py --test DIR N    write N C files that call every
                                          intrinsic, to compare compilers
"""
import re
import sys
from pathlib import Path

OUT = Path(__file__).resolve().parents[1] / "src" / "virtual_headers" / "rnqcc_x86_intrinsics.h"

lines = []
signatures = []
P, D, I = "__m128", "__m128d", "__m128i"
PP, DD, II = "__m256", "__m256d", "__m256i"
IMM8 = (0, 255)


def split_params(text):
    return [p.strip() for p in text.split(",")] if text else []


def declare(result, name, params, label, ranges=None, test=True):
    params = split_params(params)
    if test:
        signatures.append((name, result, params, ranges or {}))
    lines.append(f'extern {result} {name}({", ".join(params) or "void"}) __asm__("rnqcc.simd:{label}");')


def inline(result, name, params, body, ranges=None, test=True):
    """An inline function with parameters named a, b, c..."""
    params = split_params(params)
    if test:
        signatures.append((name, result, params, ranges or {}))
    named = ", ".join(f"{p}{'' if p.endswith('*') else ' '}{n}" for p, n in zip(params, "abcdefgh"))
    lines.append(f"__RNQCC_X86 {result} {name}({named or 'void'}) {{ {body} }}")


def macro(name, params, body, result=None, types=None, ranges=None):
    lines.append(f"#define {name}({params}) {body}")
    if result:
        signatures.append((name, result, split_params(types), ranges or {}))


def binary(name, op, t=I, wide=None, swap=False):
    """The 128-bit form, and the 256-bit one if `wide` is its type."""
    a, b = (2, 1) if swap else (1, 2)
    declare(t, f"_mm_{name}", f"{t}, {t}", f"+{a} {op} %{b}, %0")
    if wide:
        declare(wide, f"_mm256_{name}", f"{wide}, {wide}", f"v{op} %t{b}, %t{a}, %t0")


def with_immediate(name, op, t=I, wide=None, limit=IMM8):
    declare(t, f"_mm_{name}", f"{t}, {t}, int", f"+{op} $%c3, %2, %0", {2: limit})
    if wide:
        declare(wide, f"_mm256_{name}", f"{wide}, {wide}, int", f"v{op} $%c3, %t2, %t1, %t0", {2: limit})


def unary(name, op, t=I, wide=None, source=None, wide_source=None):
    declare(t, f"_mm_{name}", source or t, f"{op} %1, %0")
    if wide:
        declare(wide, f"_mm256_{name}", wide_source or wide, f"v{op} %t1, %t0")


FLOATS = ((P, PP, "ps", "ss"), (D, DD, "pd", "sd"))


def moves():
    for t, wide, p, s in FLOATS:
        c = "float" if p == "ps" else "double"
        for kind in ("load", "loadu"):
            declare(t, f"_mm_{kind}_{p}", f"const {c} *", "load")
            declare(wide, f"_mm256_{kind}_{p}", f"const {c} *", "load")
        for kind in ("store", "storeu", "stream"):
            declare("void", f"_mm_{kind}_{p}", f"{c} *, {t}", "store")
            declare("void", f"_mm256_{kind}_{p}", f"{c} *, {wide}", "store")
        for name in (f"load1_{p}", f"load_{p}1"):
            declare(t, f"_mm_{name}", f"const {c} *", "@splat")
        for name in (f"store1_{p}", f"store_{p}1"):
            inline("void", f"_mm_{name}", f"{c} *, {t}", f"_mm_store_{p}(a, _mm_shuffle_{p}(b, b, 0));")
        declare(t, f"_mm_loadr_{p}", f"const {c} *", f"@[v128]+shuf{p} ${27 if p == 'ps' else 1}, %0, %0")
        inline("void", f"_mm_storer_{p}", f"{c} *, {t}", f"_mm_store_{p}(a, _mm_shuffle_{p}(b, b, {27 if p == 'ps' else 1}));")
        for name in (f"set1_{p}", f"set_{p}1"):
            declare(t, f"_mm_{name}", c, "splat")
        declare(wide, f"_mm256_set1_{p}", c, "splat")
        n = 4 if p == "ps" else 2
        for order, label in (("set", "reversed"), ("setr", "lanes")):
            declare(t, f"_mm_{order}_{p}", ", ".join([c] * n), label)
            declare(wide, f"_mm256_{order}_{p}", ", ".join([c] * n * 2), label)
        declare(t, f"_mm_setzero_{p}", "", "pxor %0, %0")
        declare(wide, f"_mm256_setzero_{p}", "", "vpxor %0, %0, %0")
        declare(t, f"_mm_undefined_{p}", "", "pxor %0, %0", test=False)
        declare(wide, f"_mm256_undefined_{p}", "", "vpxor %0, %0, %0", test=False)
        declare(t, f"_mm_move_{s}", f"{t}, {t}", f"+mov{s} %2, %0")
        # Everything above the loaded lane becomes zero.
        clean = "xorps %0, %0;movss %1, %0" if p == "ps" else "movq %1, %0"
        declare(t, f"_mm_load_{s}", f"const {c} *", f"@{clean}")
        declare(t, f"_mm_set_{s}", c, clean)
        declare("void", f"_mm_store_{s}", f"{c} *, {t}", "=movaps %2, %0")
        declare(c, "_mm_cvtss_f32" if p == "ps" else "_mm_cvtsd_f64", t, "movaps %1, %0")
        declare(c, "_mm256_cvtss_f32" if p == "ps" else "_mm256_cvtsd_f64", wide, "vmovaps %x1, %x0")
        declare(wide, f"_mm256_broadcast_{p}", f"const {t} *", "@[v128]vinsertf128 $1, %1, %t1, %t0")
        declare(wide, f"_mm256_broadcast_{s}", f"const {c} *", "@splat")
    declare(P, "_mm_broadcast_ss", "const float *", "@splat")
    # Halves of a register.
    declare(P, "_mm_movehl_ps", f"{P}, {P}", "+movhlps %2, %0")
    declare(P, "_mm_movelh_ps", f"{P}, {P}", "+movlhps %2, %0")
    declare(D, "_mm_loadh_pd", f"{D}, const double *", "@2+unpcklpd %2, %0")
    declare(D, "_mm_loadl_pd", f"{D}, const double *", "@2+movsd %2, %0")
    declare(P, "_mm_loadh_pi", f"{P}, const __m64 *", "@2[double]+movlhps %2, %0")
    declare(P, "_mm_loadl_pi", f"{P}, const __m64 *", "@2[double]+movsd %2, %0")
    declare("void", "_mm_storel_pd", f"double *, {D}", "=movaps %2, %0")
    declare("void", "_mm_storeh_pd", f"double *, {D}", "=+2 unpckhpd %0, %0|movaps %9, %0")
    declare("void", "_mm_storel_pi", f"__m64 *, {P}", "=[double]movaps %2, %0")
    declare("void", "_mm_storeh_pi", f"__m64 *, {P}", "=[double]+2 unpckhpd %0, %0|movaps %9, %0")
    declare(D, "_mm_loaddup_pd", "const double *", "@splat")
    declare(P, "_mm_movehdup_ps", P, "movshdup %1, %0")
    declare(P, "_mm_moveldup_ps", P, "movsldup %1, %0")
    declare(D, "_mm_movedup_pd", D, "movddup %1, %0")
    declare(PP, "_mm256_movehdup_ps", PP, "vmovshdup %t1, %t0")
    declare(PP, "_mm256_moveldup_ps", PP, "vmovsldup %t1, %t0")
    declare(DD, "_mm256_movedup_pd", DD, "vmovddup %t1, %t0")
    # Integers.
    for kind in ("load", "loadu", "lddqu", "stream_load"):
        declare(I, f"_mm_{kind}_si128", f"const {I} *", "load")
        declare(II, f"_mm256_{kind}_si256", f"const {II} *", "load")
    for kind in ("store", "storeu", "stream"):
        declare("void", f"_mm_{kind}_si128", f"{I} *, {I}", "store")
        declare("void", f"_mm256_{kind}_si256", f"{II} *, {II}", "store")
    inline("void", "_mm_stream_si32", "int *, int", "*a = b;")
    inline("void", "_mm_stream_si64", "long long *, long long", "*a = b;")
    declare(I, "_mm_loadl_epi64", f"const {I} *", "@[double]movq %1, %0")
    declare("void", "_mm_storel_epi64", f"{I} *, {I}", "=[double]movaps %2, %0")
    for width, ty, op in ((16, "short", "pxor %0, %0;pinsrw $0, %k1, %0"), (32, "int", "movd %k1, %0"), (64, "double", "movq %1, %0")):
        declare(I, f"_mm_loadu_si{width}", "const void *", f"@[{ty}]{op}")
        store = "movaps %2, %0" if width == 64 else "movd %2, %k0"
        declare("void", f"_mm_storeu_si{width}", f"void *, {I}", f"=[{ty}]{store}")
    declare(I, "_mm_move_epi64", I, "movq %1, %0")
    declare(I, "_mm_setzero_si128", "", "pxor %0, %0")
    declare(II, "_mm256_setzero_si256", "", "vpxor %0, %0, %0")
    declare(I, "_mm_undefined_si128", "", "pxor %0, %0", test=False)
    declare(II, "_mm256_undefined_si256", "", "vpxor %0, %0, %0", test=False)
    for c, suffix, n in (("char", "epi8", 16), ("short", "epi16", 8), ("int", "epi32", 4), ("long long", "epi64x", 2)):
        for t, prefix, count in ((I, "_mm", n), (II, "_mm256", n * 2)):
            declare(t, f"{prefix}_set1_{suffix}", c, "splat")
            for order, label in (("set", "reversed"), ("setr", "lanes")):
                if suffix == "epi64x" and order == "setr" and t == I:
                    continue
                declare(t, f"{prefix}_{order}_{suffix}", ", ".join([c] * count), label)
    declare(I, "_mm_cvtsi32_si128", "int", "movd %k1, %0")
    declare(I, "_mm_cvtsi64_si128", "long long", "movq %q1, %0")
    declare(I, "_mm_cvtsi64x_si128", "long long", "movq %q1, %0", test=False)
    declare("int", "_mm_cvtsi128_si32", I, "movd %1, %k0")
    declare("int", "_mm256_cvtsi256_si32", II, "vmovd %x1, %k0")
    declare("long long", "_mm_cvtsi128_si64", I, "movq %1, %q0")
    declare("long long", "_mm_cvtsi128_si64x", I, "movq %1, %q0", test=False)
    for wide, half, suffix in ((PP, P, "ps"), (DD, D, "pd"), (II, I, "si")):
        name = {"ps": "ps128_ps256", "pd": "pd128_pd256", "si": "si128_si256"}[suffix]
        back = {"ps": "ps256_ps128", "pd": "pd256_pd128", "si": "si256_si128"}[suffix]
        declare(wide, f"_mm256_cast{name}", half, "vmovaps %x1, %x0")
        declare(wide, f"_mm256_zext{name}", half, "vmovaps %x1, %x0")
        declare(half, f"_mm256_cast{back}", wide, "vmovaps %x1, %x0")
        tail = {"ps": "f128_ps", "pd": "f128_pd", "si": "f128_si256"}[suffix]
        declare(half, f"_mm256_extract{tail}", f"{wide}, int", "vextractf128 $%c2, %t1, %0", {1: (0, 1)})
        declare(wide, f"_mm256_insert{tail}", f"{wide}, {half}, int", "vinsertf128 $%c3, %2, %t1, %t0", {2: (0, 1)})
        declare(wide, f"_mm256_permute2{tail}", f"{wide}, {wide}, int", "vperm2f128 $%c3, %t2, %t1, %t0", {2: IMM8})
        suffix = {"ps": "m128", "pd": "m128d", "si": "m128i"}[suffix]
        declare(wide, f"_mm256_setr_{suffix}", f"{half}, {half}", "vinsertf128 $1, %2, %t1, %t0")
        declare(wide, f"_mm256_set_{suffix}", f"{half}, {half}", "vinsertf128 $1, %1, %t2, %t0")
        element = {"m128": "float", "m128d": "double", "m128i": I}[suffix]
        load = {"m128": "_mm_loadu_ps", "m128d": "_mm_loadu_pd", "m128i": "_mm_loadu_si128"}[suffix]
        inline(wide, f"_mm256_loadu2_{suffix}", f"const {element} *, const {element} *", f"return _mm256_set_{suffix}({load}(a), {load}(b));")
    names = {"ps": (P, PP), "pd": (D, DD), "si": (I, II)}
    for a, (narrow_a, wide_a) in names.items():
        for b, (narrow_b, wide_b) in names.items():
            if a != b:
                sa, sb = (("si128" if x == "si" else x) for x in (a, b))
                declare(narrow_b, f"_mm_cast{sa}_{sb}", narrow_a, "same")
                sa, sb = (("si256" if x == "si" else x) for x in (a, b))
                declare(wide_b, f"_mm256_cast{sa}_{sb}", wide_a, "same")
    lines.append('#define _mm256_zeroupper() __asm__ volatile("vzeroupper" : : : "memory")')
    lines.append('#define _mm256_zeroall() _mm256_zeroupper()')


def floating_point():
    for t, wide, p, s in FLOATS:
        c = "float" if p == "ps" else "double"
        for op in ("add", "sub", "mul", "div", "min", "max"):
            binary(f"{op}_{p}", op + p, t, wide)
            declare(t, f"_mm_{op}_{s}", f"{t}, {t}", f"+{op}{s} %2, %0")
        for name, op in (("and", "and"), ("andnot", "andn"), ("or", "or"), ("xor", "xor"),
                         ("unpacklo", "unpckl"), ("unpackhi", "unpckh"),
                         ("hadd", "hadd"), ("hsub", "hsub"), ("addsub", "addsub")):
            binary(f"{name}_{p}", op + p, t, wide)
        unary(f"sqrt_{p}", "sqrt" + p, t, wide)
        if p == "ps":
            declare(t, "_mm_sqrt_ss", t, "+sqrtss %0, %0")
            for op in ("rcp", "rsqrt"):
                unary(f"{op}_ps", op + "ps", t, wide)
                declare(t, f"_mm_{op}_ss", t, f"+{op}ss %0, %0")
        else:
            declare(t, "_mm_sqrt_sd", f"{t}, {t}", "+sqrtsd %2, %0")
        for name in ("eq", "lt", "le", "neq", "nlt", "nle", "ord", "unord"):
            for x in (p, s):
                declare(t, f"_mm_cmp{name}_{x}", f"{t}, {t}", f"+cmp{name}{x} %2, %0")
        for name, op in (("gt", "lt"), ("ge", "le"), ("ngt", "nlt"), ("nge", "nle")):
            declare(t, f"_mm_cmp{name}_{p}", f"{t}, {t}", f"+2 cmp{op}{p} %1, %0")
            declare(t, f"_mm_cmp{name}_{s}", f"{t}, {t}", f"+2 cmp{op}{s} %1, %0|+1 mov{s} %9, %0")
        declare(t, f"_mm_cmp_{p}", f"{t}, {t}, int", f"vcmp{p} $%c3, %2, %1, %0", {2: (0, 31)})
        declare(t, f"_mm_cmp_{s}", f"{t}, {t}, int", f"vcmp{s} $%c3, %2, %1, %0", {2: (0, 31)})
        declare(wide, f"_mm256_cmp_{p}", f"{wide}, {wide}, int", f"vcmp{p} $%c3, %t2, %t1, %t0", {2: (0, 31)})
        for kind in ("comi", "ucomi"):
            for name, a, b, cc in (("lt", 1, 2, "a"), ("le", 1, 2, "ae"), ("gt", 2, 1, "a"), ("ge", 2, 1, "ae")):
                declare("int", f"_mm_{kind}{name}_{s}", f"{t}, {t}", f"{kind}{s} %{a}, %{b};set{cc} %b0;movzbl %b0, %k0")
            for name in ("eq", "neq"):
                declare("int", f"_mm_{kind}{name}_{s}", f"{t}, {t}", f"+cmp{name}{s} %2, %0|movd %9, %k0;andl $1, %k0")
        declare("int", f"_mm_movemask_{p}", t, f"movmsk{p} %1, %k0")
        declare("int", f"_mm256_movemask_{p}", wide, f"vmovmsk{p} %t1, %k0")
        with_immediate(f"shuffle_{p}", "shuf" + p, t, wide, IMM8 if p == "ps" else (0, 3))
        with_immediate(f"blend_{p}", "blend" + p, t, wide, (0, 15) if p == "ps" else (0, 3))
        with_immediate(f"dp_{p}", "dp" + p, t, wide if p == "ps" else None)
        declare(t, f"_mm_permute_{p}", f"{t}, int", f"vpermil{p} $%c2, %1, %0", {1: IMM8 if p == "ps" else (0, 3)})
        declare(wide, f"_mm256_permute_{p}", f"{wide}, int", f"vpermil{p} $%c2, %t1, %t0", {1: IMM8 if p == "ps" else (0, 15)})
        declare(t, f"_mm_permutevar_{p}", f"{t}, {I}", f"vpermil{p} %2, %1, %0")
        declare(wide, f"_mm256_permutevar_{p}", f"{wide}, {II}", f"vpermil{p} %t2, %t1, %t0")
        declare(t, f"_mm_round_{p}", f"{t}, int", f"round{p} $%c2, %1, %0", {1: (0, 11)})
        declare(wide, f"_mm256_round_{p}", f"{wide}, int", f"vround{p} $%c2, %t1, %t0", {1: (0, 11)})
        declare(t, f"_mm_round_{s}", f"{t}, {t}, int", f"+round{s} $%c3, %2, %0", {2: (0, 11)})
        for name, mode in (("floor", 9), ("ceil", 10)):
            declare(t, f"_mm_{name}_{p}", t, f"round{p} ${mode}, %1, %0")
            declare(t, f"_mm_{name}_{s}", f"{t}, {t}", f"+round{s} ${mode}, %2, %0")
            declare(wide, f"_mm256_{name}_{p}", wide, f"vround{p} ${mode}, %t1, %t0")
        for name in ("fmadd", "fmsub", "fnmadd", "fnmsub", "fmaddsub", "fmsubadd"):
            declare(t, f"_mm_{name}_{p}", f"{t}, {t}, {t}", f"+v{name}213{p} %3, %2, %0")
            declare(wide, f"_mm256_{name}_{p}", f"{wide}, {wide}, {wide}", f"+v{name}213{p} %t3, %t2, %t0")
            if name[-3:] in ("add", "sub") and "addsub" not in name and "subadd" not in name:
                declare(t, f"_mm_{name}_{s}", f"{t}, {t}, {t}", f"+v{name}213{s} %3, %2, %0")
        # A sign bit selects the lane.
        sign = f"_mm_srai_epi32(_mm_cast{p}_si128(c), 31)"
        if p == "pd":
            sign = f"_mm_shuffle_epi32({sign}, 0xF5)"
        inline(t, f"_mm_blendv_{p}", f"{t}, {t}, {t}",
               f"{t} m = _mm_castsi128_{p}({sign}); return _mm_or_{p}(_mm_andnot_{p}(m, a), _mm_and_{p}(m, b));")
        for name, cc in (("testz", "e"), ("testc", "b"), ("testnzc", "a")):
            declare("int", f"_mm_{name}_{p}", f"{t}, {t}", f"vtest{p} %2, %1;set{cc} %b0;movzbl %b0, %k0")
            declare("int", f"_mm256_{name}_{p}", f"{wide}, {wide}", f"vtest{p} %t2, %t1;set{cc} %b0;movzbl %b0, %k0")
    with_immediate("insert_ps", "insertps", P)
    declare("int", "_mm_extract_ps", f"{P}, int", "extractps $%c2, %1, %k0", {1: (0, 3)})
    # Lane selection by sign without the four-operand instruction.
    inline(PP, "_mm256_blendv_ps", f"{PP}, {PP}, {PP}",
           f"{II} s = _mm256_castps_si256(c); {PP} m = _mm256_castsi256_ps(_mm256_set_m128i(_mm_srai_epi32(_mm256_extractf128_si256(s, 1), 31), "
           "_mm_srai_epi32(_mm256_castsi256_si128(s), 31))); return _mm256_or_ps(_mm256_andnot_ps(m, a), _mm256_and_ps(m, b));")
    inline(DD, "_mm256_blendv_pd", f"{DD}, {DD}, {DD}",
           "__m256 s = _mm256_movehdup_ps(_mm256_castpd_ps(c)); return _mm256_castps_pd(_mm256_blendv_ps(_mm256_castpd_ps(a), _mm256_castpd_ps(b), s));")
    macro("_MM_TRANSPOSE4_PS", "r0, r1, r2, r3",
          "do { __m128 t0_ = _mm_unpacklo_ps(r0, r1), t2_ = _mm_unpacklo_ps(r2, r3), t1_ = _mm_unpackhi_ps(r0, r1), t3_ = _mm_unpackhi_ps(r2, r3); "
          "(r0) = _mm_movelh_ps(t0_, t2_); (r1) = _mm_movehl_ps(t2_, t0_); (r2) = _mm_movelh_ps(t1_, t3_); (r3) = _mm_movehl_ps(t3_, t1_); } while (0)")


def conversions():
    for name, result, source, op in (
            ("cvtepi32_ps", P, I, "cvtdq2ps"), ("cvtps_epi32", I, P, "cvtps2dq"), ("cvttps_epi32", I, P, "cvttps2dq"),
            ("cvtepi32_pd", D, I, "cvtdq2pd"), ("cvtpd_ps", P, D, "cvtpd2ps"), ("cvtps_pd", D, P, "cvtps2pd"),
            ("cvtpd_epi32", I, D, "cvtpd2dq"), ("cvttpd_epi32", I, D, "cvttpd2dq")):
        declare(result, f"_mm_{name}", source, f"{op} %1, %0")
    for name, result, source, op, a, r in (
            ("cvtepi32_ps", PP, II, "vcvtdq2ps", "t", "t"), ("cvtps_epi32", II, PP, "vcvtps2dq", "t", "t"),
            ("cvttps_epi32", II, PP, "vcvttps2dq", "t", "t"), ("cvtepi32_pd", DD, I, "vcvtdq2pd", "", "t"),
            ("cvtpd_ps", P, DD, "vcvtpd2ps", "t", ""), ("cvtps_pd", DD, P, "vcvtps2pd", "", "t"),
            ("cvtpd_epi32", I, DD, "vcvtpd2dq", "t", ""), ("cvttpd_epi32", I, DD, "vcvttpd2dq", "t", "")):
        declare(result, f"_mm256_{name}", source, f"{op} %{a}1, %{r}0")
    for t, x, s in ((P, "ss", "s"), (D, "sd", "d")):
        for name in (f"cvtsi32_{x}",) + ((f"cvt_si2{x}",) if x == "ss" else ()):
            declare(t, f"_mm_{name}", f"{t}, int", f"+cvtsi2{x}l %k2, %0")
        declare(t, f"_mm_cvtsi64_{x}", f"{t}, long long", f"+cvtsi2{x}q %q2, %0")
        for kind in ("cvt", "cvtt"):
            for name in (f"{kind}{x}_si32",) + ((f"{kind}_{x}2si",) if x == "ss" else ()):
                declare("int", f"_mm_{name}", t, f"{kind}{x}2si %1, %k0")
            declare("long long", f"_mm_{kind}{x}_si64", t, f"{kind}{x}2si %1, %q0")
    declare(D, "_mm_cvtss_sd", f"{D}, {P}", "+cvtss2sd %2, %0")
    declare(P, "_mm_cvtsd_ss", f"{P}, {D}", "+cvtsd2ss %2, %0")
    order = ["8", "16", "32", "64"]
    letters = {"8": "b", "16": "w", "32": "d", "64": "q"}
    for i, a in enumerate(order):
        for b in order[i + 1:]:
            for sign, op in (("epi", "pmovsx"), ("epu", "pmovzx")):
                name = f"cvt{sign}{a}_epi{b}"
                declare(I, f"_mm_{name}", I, f"{op}{letters[a]}{letters[b]} %1, %0")
                declare(II, f"_mm256_{name}", I, f"v{op}{letters[a]}{letters[b]} %1, %t0")
    declare(P, "_mm_cvtph_ps", I, "vcvtph2ps %1, %0")
    declare(PP, "_mm256_cvtph_ps", I, "vcvtph2ps %1, %t0")
    declare(I, "_mm_cvtps_ph", f"{P}, int", "vcvtps2ph $%c2, %1, %0", {1: (0, 4)})
    declare(I, "_mm256_cvtps_ph", f"{PP}, int", "vcvtps2ph $%c2, %t1, %0", {1: (0, 4)})


def integers():
    ops = """add_epi8 paddb add_epi16 paddw add_epi32 paddd add_epi64 paddq sub_epi8 psubb sub_epi16 psubw sub_epi32 psubd
        sub_epi64 psubq adds_epi8 paddsb adds_epi16 paddsw adds_epu8 paddusb adds_epu16 paddusw subs_epi8 psubsb
        subs_epi16 psubsw subs_epu8 psubusb subs_epu16 psubusw avg_epu8 pavgb avg_epu16 pavgw sad_epu8 psadbw
        madd_epi16 pmaddwd mulhi_epi16 pmulhw mulhi_epu16 pmulhuw mullo_epi16 pmullw mul_epu32 pmuludq mul_epi32 pmuldq
        mullo_epi32 pmulld max_epi16 pmaxsw max_epu8 pmaxub min_epi16 pminsw min_epu8 pminub max_epi8 pmaxsb
        max_epi32 pmaxsd max_epu16 pmaxuw max_epu32 pmaxud min_epi8 pminsb min_epi32 pminsd min_epu16 pminuw
        min_epu32 pminud packs_epi16 packsswb packs_epi32 packssdw packus_epi16 packuswb packus_epi32 packusdw
        unpacklo_epi8 punpcklbw unpacklo_epi16 punpcklwd unpacklo_epi32 punpckldq unpacklo_epi64 punpcklqdq
        unpackhi_epi8 punpckhbw unpackhi_epi16 punpckhwd unpackhi_epi32 punpckhdq unpackhi_epi64 punpckhqdq
        cmpeq_epi8 pcmpeqb cmpeq_epi16 pcmpeqw cmpeq_epi32 pcmpeqd cmpeq_epi64 pcmpeqq
        cmpgt_epi8 pcmpgtb cmpgt_epi16 pcmpgtw cmpgt_epi32 pcmpgtd cmpgt_epi64 pcmpgtq
        hadd_epi16 phaddw hadd_epi32 phaddd hadds_epi16 phaddsw hsub_epi16 phsubw hsub_epi32 phsubd hsubs_epi16 phsubsw
        maddubs_epi16 pmaddubsw mulhrs_epi16 pmulhrsw shuffle_epi8 pshufb
        sign_epi8 psignb sign_epi16 psignw sign_epi32 psignd""".split()
    for name, op in zip(ops[::2], ops[1::2]):
        binary(name, op, I, II)
    for name, op in (("cmplt_epi8", "pcmpgtb"), ("cmplt_epi16", "pcmpgtw"), ("cmplt_epi32", "pcmpgtd")):
        binary(name, op, swap=True)
    for name, op in (("and", "pand"), ("andnot", "pandn"), ("or", "por"), ("xor", "pxor")):
        declare(I, f"_mm_{name}_si128", f"{I}, {I}", f"+{op} %2, %0")
        declare(II, f"_mm256_{name}_si256", f"{II}, {II}", f"v{op} %t2, %t1, %t0")
    for width, letter in ((8, "b"), (16, "w"), (32, "d")):
        unary(f"abs_epi{width}", f"pabs{letter}", I, II)
    # Shifts by a register or an immediate.
    for kind, op in (("sll", "psll"), ("srl", "psrl"), ("sra", "psra")):
        for width, letter in ((16, "w"), (32, "d"), (64, "q")):
            if kind == "sra" and width == 64:
                continue
            x = f"{op}{letter}"
            declare(I, f"_mm_{kind}_epi{width}", f"{I}, {I}", f"+{x} %2, %0")
            declare(II, f"_mm256_{kind}_epi{width}", f"{II}, {I}", f"v{x} %2, %t1, %t0")
            for t, prefix, body, general in (
                    (I, "_mm", f"+{x} $%c2, %0", f"movd %k2, %0|+1 {x} %9, %0"),
                    (II, "_mm256", f"v{x} $%c2, %t1, %t0", f"vmovd %k2, %0|v{x} %9, %t1, %t0")):
                name = f"{prefix}_{kind}i_epi{width}"
                declare(t, name, f"{t}, int", f"{body}?{general}", {1: (0, width + 3)})
                signatures.append((f"{name}", t, [t, "int"], {1: "variable"}))
            if width >= 32:
                for t, prefix, q in ((I, "_mm", ""), (II, "_mm256", "t")):
                    declare(t, f"{prefix}_{kind}v_epi{width}", f"{t}, {t}", f"v{op}v{letter} %{q}2, %{q}1, %{q}0")
    for kind, op in (("slli", "pslldq"), ("srli", "psrldq")):
        for name in (f"_mm_{kind}_si128", f"_mm_b{kind}_si128"):
            declare(I, name, f"{I}, int", f"+{op} $%c2, %0", {1: (0, 16)})
        for name in (f"_mm256_{kind}_si256", f"_mm256_b{kind}_epi128"):
            declare(II, name, f"{II}, int", f"v{op} $%c2, %t1, %t0", {1: (0, 16)})
    for name, op in (("shuffle_epi32", "pshufd"), ("shufflelo_epi16", "pshuflw"), ("shufflehi_epi16", "pshufhw")):
        declare(I, f"_mm_{name}", f"{I}, int", f"{op} $%c2, %1, %0", {1: IMM8})
        declare(II, f"_mm256_{name}", f"{II}, int", f"v{op} $%c2, %t1, %t0", {1: IMM8})
    with_immediate("alignr_epi8", "palignr", I, II, (0, 33))
    with_immediate("blend_epi16", "pblendw", I, II)
    with_immediate("mpsadbw_epu8", "mpsadbw", I, II, (0, 7))
    declare(I, "_mm_blend_epi32", f"{I}, {I}, int", "vpblendd $%c3, %2, %1, %0", {2: (0, 15)})
    declare(II, "_mm256_blend_epi32", f"{II}, {II}, int", "vpblendd $%c3, %t2, %t1, %t0", {2: IMM8})
    for t, w, si in ((I, "_mm", "si128"), (II, "_mm256", "si256")):
        inline(t, f"{w}_blendv_epi8", f"{t}, {t}, {t}",
               f"{t} m = {w}_cmpgt_epi8({w}_setzero_{si}(), c); return {w}_or_{si}({w}_andnot_{si}(m, a), {w}_and_{si}(m, b));")
    declare("int", "_mm_movemask_epi8", I, "pmovmskb %1, %k0")
    declare("int", "_mm256_movemask_epi8", II, "vpmovmskb %t1, %k0")
    unary("minpos_epu16", "phminposuw")
    declare("int", "_mm_extract_epi16", f"{I}, int", "pextrw $%c2, %1, %k0", {1: (0, 7)})
    declare("int", "_mm_extract_epi8", f"{I}, int", "pextrb $%c2, %1, %k0", {1: (0, 15)})
    declare("int", "_mm_extract_epi32", f"{I}, int", "pextrd $%c2, %1, %k0", {1: (0, 3)})
    declare("long long", "_mm_extract_epi64", f"{I}, int", "pextrq $%c2, %1, %q0", {1: (0, 1)})
    for width, letter, c, k, top in ((8, "b", "int", "k", 15), (16, "w", "int", "k", 7), (32, "d", "int", "k", 3), (64, "q", "long long", "q", 1)):
        declare(I, f"_mm_insert_epi{width}", f"{I}, {c}, int", f"+pinsr{letter} $%c3, %{k}2, %0", {2: (0, top)})
        vector, cast = {8: ("__v32qi", "unsigned char"), 16: ("__v16hi", "unsigned short"), 32: ("__v8si", "int"), 64: ("__v4di", "long long")}[width]
        inline(II, f"_mm256_insert_epi{width}", f"{II}, {c}, int", f"{vector} v = ({vector})a; v[c] = b; return ({II})v;", {2: (0, 2 * top + 1)})
        inline(c, f"_mm256_extract_epi{width}", f"{II}, int", f"return ({cast})(({vector})a)[b];", {1: (0, 2 * top + 1)})
    for t, w, q, si in ((I, "_mm", "", "si128"), (II, "_mm256", "t", "si256")):
        for name, cc in (("testz", "e"), ("testc", "b"), ("testnzc", "a")):
            op = "ptest" if t == I else "vptest"
            declare("int", f"{w}_{name}_{si}", f"{t}, {t}", f"{op} %{q}2, %{q}1;set{cc} %b0;movzbl %b0, %k0")
    inline("int", "_mm_test_all_zeros", f"{I}, {I}", "return _mm_testz_si128(b, a);")
    inline("int", "_mm_test_all_ones", I, "return _mm_testc_si128(a, _mm_set1_epi32(-1));")
    inline("int", "_mm_test_mix_ones_zeros", f"{I}, {I}", "return _mm_testnzc_si128(b, a);")
    # AVX2 permutations.
    declare(II, "_mm256_permute4x64_epi64", f"{II}, int", "vpermq $%c2, %t1, %t0", {1: IMM8})
    declare(DD, "_mm256_permute4x64_pd", f"{DD}, int", "vpermpd $%c2, %t1, %t0", {1: IMM8})
    declare(II, "_mm256_permutevar8x32_epi32", f"{II}, {II}", "vpermd %t1, %t2, %t0")
    declare(PP, "_mm256_permutevar8x32_ps", f"{PP}, {II}", "vpermps %t1, %t2, %t0")
    declare(II, "_mm256_permute2x128_si256", f"{II}, {II}, int", "vperm2i128 $%c3, %t2, %t1, %t0", {2: IMM8})
    declare(II, "_mm256_inserti128_si256", f"{II}, {I}, int", "vinserti128 $%c3, %2, %t1, %t0", {2: (0, 1)})
    declare(I, "_mm256_extracti128_si256", f"{II}, int", "vextracti128 $%c2, %t1, %0", {1: (0, 1)})
    for width, letter in ((8, "b"), (16, "w"), (32, "d"), (64, "q")):
        declare(I, f"_mm_broadcast{letter}_epi{width}", I, f"vpbroadcast{letter} %1, %0")
        declare(II, f"_mm256_broadcast{letter}_epi{width}", I, f"vpbroadcast{letter} %1, %t0")
    declare(P, "_mm_broadcastss_ps", P, "vbroadcastss %1, %0")
    declare(PP, "_mm256_broadcastss_ps", P, "vbroadcastss %1, %t0")
    declare(DD, "_mm256_broadcastsd_pd", D, "vbroadcastsd %1, %t0")
    for name in ("_mm256_broadcastsi128_si256", "_mm_broadcastsi128_si256"):
        declare(II, name, I, "vinserti128 $1, %1, %t1, %t0")
    # Masked and gathered memory, one lane at a time.
    for c, suffix, t, w, n, cast, integer in (
            ("int", "epi32", I, "_mm", 4, "__v4si", "int"), ("int", "epi32", II, "_mm256", 8, "__v8si", "int"),
            ("long long", "epi64", I, "_mm", 2, "__v2di", "long long"), ("long long", "epi64", II, "_mm256", 4, "__v4di", "long long"),
            ("float", "ps", P, "_mm", 4, "__v4sf", "int"), ("float", "ps", PP, "_mm256", 8, "__v8sf", "int"),
            ("double", "pd", D, "_mm", 2, "__v2df", "long long"), ("double", "pd", DD, "_mm256", 4, "__v4df", "long long")):
        mask_t = I if w == "_mm" else II
        mask = {4: "__v4si" if w == "_mm" else "__v4di", 8: "__v8si", 2: "__v2di"}[n]
        inline(t, f"{w}_maskload_{suffix}", f"const {c} *, {mask_t}",
               f"{cast} r = {{0}}; {mask} m = ({mask})b; for (int i = 0; i < {n}; i++) if (m[i] < 0) r[i] = a[i]; return ({t})r;")
        inline("void", f"{w}_maskstore_{suffix}", f"{c} *, {mask_t}, {t}",
               f"{mask} m = ({mask})b; {cast} v = ({cast})c; for (int i = 0; i < {n}; i++) if (m[i] < 0) a[i] = v[i];")
        for index, vector, count, index_t in (("i32", "__v4si", 4, I), ("i32", "__v8si", 8, II), ("i64", "__v2di", 2, I), ("i64", "__v4di", 4, II)):
            wanted = {("i32", 8): 8, ("i32", 4): 4, ("i32", 2): 4, ("i64", 2): 2, ("i64", 4): 4}.get((index, n))
            if wanted != count or (c in ("int", "float") and index == "i64"):
                continue
            inline(t, f"{w}_{index}gather_{suffix}", f"const {c} *, {index_t}, const int",
                   f"{cast} r; {vector} x = ({vector})b; for (int i = 0; i < {n}; i++) r[i] = *(const {c} *)((const char *)a + (long long)x[i] * c); return ({t})r;", test=False)


def others():
    for name in ("aesenc", "aesenclast", "aesdec", "aesdeclast"):
        declare(I, f"_mm_{name}_si128", f"{I}, {I}", f"+{name} %2, %0")
    declare(I, "_mm_aesimc_si128", I, "aesimc %1, %0")
    declare(I, "_mm_aeskeygenassist_si128", f"{I}, int", "aeskeygenassist $%c2, %1, %0", {1: IMM8})
    declare(I, "_mm_clmulepi64_si128", f"{I}, {I}, int", "+pclmulqdq $%c3, %2, %0", {2: (0, 17)})
    for width, c, op, k in ((8, "unsigned char", "b", "b"), (16, "unsigned short", "w", "w"), (32, "unsigned int", "l", "k")):
        declare("unsigned int", f"_mm_crc32_u{width}", f"unsigned int, {c}", f"+crc32{op} %{k}2, %k0")
    declare("unsigned long long", "_mm_crc32_u64", "unsigned long long, unsigned long long", "+crc32q %q2, %q0")
    u32, u64, s64 = "unsigned int", "unsigned long long", "long long"
    for names, result, t, op, k in (
            (("_mm_popcnt_u32", "_popcnt32"), "int", u32, "popcntl", "k"), (("_mm_popcnt_u64", "_popcnt64"), s64, u64, "popcntq", "q"),
            (("_lzcnt_u32", "__lzcnt32"), u32, u32, "lzcntl", "k"), (("_lzcnt_u64", "__lzcnt64"), u64, u64, "lzcntq", "q"),
            (("_tzcnt_u32", "__tzcnt_u32"), u32, u32, "tzcntl", "k"), (("_tzcnt_u64", "__tzcnt_u64"), u64, u64, "tzcntq", "q")):
        for name in names:
            declare(result, name, t, f"{op} %{k}1, %{k}0")
    for t, width, s, k in ((u32, 32, "l", "k"), (u64, 64, "q", "q")):
        for name in ("pdep", "pext"):
            declare(t, f"_{name}_u{width}", f"{t}, {t}", f"{name}{s} %{k}2, %{k}1, %{k}0")
        declare(t, f"_bzhi_u{width}", f"{t}, unsigned int", f"bzhi{s} %{k}2, %{k}1, %{k}0")
        for name in (f"__andn_u{width}", f"_andn_u{width}"):
            inline(t, name, f"{t}, {t}", "return ~a & b;")
        for stem, body in (("blsi", "a & -a"), ("blsr", "a & (a - 1)"), ("blsmsk", "a ^ (a - 1)")):
            for name in (f"_{stem}_u{width}", f"__{stem}_u{width}"):
                inline(t, name, t, f"return {body};")
        declare(t, f"__bextr_u{width}", f"{t}, {t}", f"bextr{s} %{k}2, %{k}1, %{k}0")
        inline(t, f"_bextr_u{width}", f"{t}, unsigned int, unsigned int", f"return __bextr_u{width}(a, (b & 255) | (c & 255) << 8);")
    inline(u64, "_mulx_u64", f"{u64}, {u64}, {u64} *", f"unsigned __int128 r = (unsigned __int128)a * b; *c = ({u64})(r >> 64); return ({u64})r;")
    inline(u32, "_mulx_u32", f"{u32}, {u32}, {u32} *", f"{u64} r = ({u64})a * b; *c = ({u32})(r >> 32); return ({u32})r;")
    for t, wide, width in ((u32, u64, 32), (u64, "unsigned __int128", 64)):
        for name in (f"_addcarry_u{width}", f"_addcarryx_u{width}"):
            inline("unsigned char", name, f"unsigned char, {t}, {t}, {t} *",
                   f"{wide} r = ({wide})b + c + (a != 0); *d = ({t})r; return (unsigned char)(r >> {width});")
        inline("unsigned char", f"_subborrow_u{width}", f"unsigned char, {t}, {t}, {t} *",
               f"{wide} r = ({wide})b - c - (a != 0); *d = ({t})r; return (unsigned char)(r >> {width} & 1);")
    lines.extend(r"""
__RNQCC_X86 unsigned long long __rdtsc(void) { unsigned l, h; __asm__ volatile("rdtsc" : "=a"(l), "=d"(h)); return (unsigned long long)h << 32 | l; }
__RNQCC_X86 unsigned long long __rdtscp(unsigned *a) { unsigned l, h, c; __asm__ volatile("rdtscp" : "=a"(l), "=d"(h), "=c"(c)); *a = c; return (unsigned long long)h << 32 | l; }
#define _rdtsc() __rdtsc()
__RNQCC_X86 unsigned long long _xgetbv(unsigned a) { unsigned l, h; __asm__ volatile("xgetbv" : "=a"(l), "=d"(h) : "c"(a)); return (unsigned long long)h << 32 | l; }
__RNQCC_X86 unsigned _mm_getcsr(void) { unsigned r; __asm__ volatile("stmxcsr %0" : "=m"(r)); return r; }
__RNQCC_X86 void _mm_setcsr(unsigned a) { __asm__ volatile("ldmxcsr %0" : : "m"(a)); }
__RNQCC_X86 void _mm_sfence(void) { __asm__ volatile("sfence" : : : "memory"); }
__RNQCC_X86 void _mm_lfence(void) { __asm__ volatile("lfence" : : : "memory"); }
__RNQCC_X86 void _mm_mfence(void) { __asm__ volatile("mfence" : : : "memory"); }
__RNQCC_X86 void _mm_pause(void) { __asm__ volatile("pause" : : : "memory"); }
__RNQCC_X86 void _mm_clflush(const void *a) { __asm__ volatile("clflush (%0)" : : "r"(a) : "memory"); }
extern int posix_memalign(void **, __SIZE_TYPE__, __SIZE_TYPE__);
extern void free(void *);
__RNQCC_X86 void *_mm_malloc(__SIZE_TYPE__ a, __SIZE_TYPE__ b) { void *p; return posix_memalign(&p, b < sizeof(void *) ? sizeof(void *) : b, a) ? (void *)0 : p; }
__RNQCC_X86 void _mm_free(void *a) { free(a); }
#define _mm_prefetch(p, h) __builtin_prefetch((const void *)(p), ((h) >> 2) & 1, (h) & 3)
#define _bswap(a) ((int)__builtin_bswap32((unsigned)(a)))
#define _bswap64(a) ((long long)__builtin_bswap64((unsigned long long)(a)))
#define _MM_HINT_T0 3
#define _MM_HINT_T1 2
#define _MM_HINT_T2 1
#define _MM_HINT_NTA 0
#define _MM_SHUFFLE(d, c, b, a) (((d) << 6) | ((c) << 4) | ((b) << 2) | (a))
#define _MM_SHUFFLE2(b, a) (((b) << 1) | (a))
#define _MM_FROUND_TO_NEAREST_INT 0
#define _MM_FROUND_TO_NEG_INF 1
#define _MM_FROUND_TO_POS_INF 2
#define _MM_FROUND_TO_ZERO 3
#define _MM_FROUND_CUR_DIRECTION 4
#define _MM_FROUND_RAISE_EXC 0
#define _MM_FROUND_NO_EXC 8
#define _MM_FROUND_NINT 0
#define _MM_FROUND_FLOOR 1
#define _MM_FROUND_CEIL 2
#define _MM_FROUND_TRUNC 3
#define _MM_FROUND_RINT 4
#define _MM_FROUND_NEARBYINT 12
#define _MM_EXCEPT_MASK 0x3f
#define _MM_MASK_MASK 0x1f80
#define _MM_ROUND_MASK 0x6000
#define _MM_ROUND_NEAREST 0
#define _MM_ROUND_DOWN 0x2000
#define _MM_ROUND_UP 0x4000
#define _MM_ROUND_TOWARD_ZERO 0x6000
#define _MM_FLUSH_ZERO_MASK 0x8000
#define _MM_FLUSH_ZERO_ON 0x8000
#define _MM_FLUSH_ZERO_OFF 0
#define _MM_DENORMALS_ZERO_MASK 0x40
#define _MM_DENORMALS_ZERO_ON 0x40
#define _MM_DENORMALS_ZERO_OFF 0
#define _MM_SET_FLUSH_ZERO_MODE(x) _mm_setcsr((_mm_getcsr() & ~0x8000u) | (x))
#define _MM_GET_FLUSH_ZERO_MODE() (_mm_getcsr() & 0x8000u)
#define _MM_SET_DENORMALS_ZERO_MODE(x) _mm_setcsr((_mm_getcsr() & ~0x40u) | (x))
#define _MM_GET_DENORMALS_ZERO_MODE() (_mm_getcsr() & 0x40u)
#define _MM_SET_ROUNDING_MODE(x) _mm_setcsr((_mm_getcsr() & ~0x6000u) | (x))
#define _MM_GET_ROUNDING_MODE() (_mm_getcsr() & 0x6000u)
""".strip().split("\n"))
    for number, name in enumerate("EQ_OQ LT_OS LE_OS UNORD_Q NEQ_UQ NLT_US NLE_US ORD_Q EQ_UQ NGE_US NGT_US FALSE_OQ NEQ_OQ GE_OS GT_OS TRUE_UQ "
                                  "EQ_OS LT_OQ LE_OQ UNORD_S NEQ_US NLT_UQ NLE_UQ ORD_S EQ_US NGE_UQ NGT_UQ FALSE_OS NEQ_OS GE_OQ GT_OQ TRUE_US".split()):
        lines.append(f"#define _CMP_{name} {number}")


def string_instructions():
    """Comparisons of strings, whose results are in %ecx, %xmm0, or the flags."""
    lengths = ', "a"(%s), "d"(%s)'
    for kind, params, extra in (("i", "a, b", ""), ("e", "a, la, b, lb", lengths % ("(int)(la)", "(int)(lb)"))):
        types = f"{I}, {I}, int" if kind == "i" else f"{I}, int, {I}, int, int"
        ranges = {len(types.split(",")) - 1: (0, 127)}
        inputs = f'"x"((__m128i)(a)), "x"((__m128i)(b)), "i"(m){extra}'
        for sign in ("", "a", "c", "o", "s", "z"):
            clobber = ' : "cc", "ecx"' if sign else ' : "cc"'
            output, tail = ('"=c"(r_)', "") if not sign else ('"=q"(r_)', "\\n\\tset%s %%b0" % {"a": "a", "c": "b", "o": "o", "s": "s", "z": "e"}[sign])
            kind_ = "int" if not sign else "unsigned char"
            macro(f"_mm_cmp{kind}str{sign or 'i'}", f"{params}, m",
                  f'__extension__({{ {kind_} r_; __asm__("pcmp{kind}stri %3, %2, %1{tail}" : {output} : {inputs}{clobber}); (int)r_; }})',
                  "int", types, ranges)
        macro(f"_mm_cmp{kind}strm", f"{params}, m",
              f'__extension__({{ __m128i r_; __asm__("pcmp{kind}strm %3, %2, %1\\n\\tmovaps %%xmm0, %0" : "=x"(r_) : {inputs} : "cc", "xmm0"); r_; }})',
              I, types, ranges)
    for name, value in (("UBYTE_OPS", 0), ("UWORD_OPS", 1), ("SBYTE_OPS", 2), ("SWORD_OPS", 3), ("CMP_EQUAL_ANY", 0), ("CMP_RANGES", 4),
                        ("CMP_EQUAL_EACH", 8), ("CMP_EQUAL_ORDERED", 12), ("POSITIVE_POLARITY", 0), ("NEGATIVE_POLARITY", 16),
                        ("MASKED_POSITIVE_POLARITY", 32), ("MASKED_NEGATIVE_POLARITY", 48), ("LEAST_SIGNIFICANT", 0), ("MOST_SIGNIFICANT", 64),
                        ("BIT_MASK", 0), ("UNIT_MASK", 64)):
        lines.append(f"#define _SIDD_{name} {value}")


def generate():
    lines.extend([
        "/* Generated by scripts/gen_x86_intrinsics.py: the SSE to AVX2 intrinsics for rnqcc. */",
        "#ifndef __RNQCC_X86_INTRINSICS_H", "#define __RNQCC_X86_INTRINSICS_H",
        "#define __RNQCC_X86 static __inline__ __attribute__((__always_inline__, __unused__))",
        "typedef long long __m64 __attribute__((__vector_size__(8), __aligned__(8)));"])
    for name, c in (("f", "float"), ("d", "double"), ("i", "long long")):
        tail = "" if name == "f" else name
        for size in (16, 32):
            t = f"__m{size * 8}{tail}"
            lines.append(f"typedef {c} {t} __attribute__((__vector_size__({size}), __aligned__({size})));")
            lines.append(f"typedef {c} {t}_u __attribute__((__vector_size__({size}), __aligned__(1)));")
    for short, c, size in (("qi", "char", 1), ("hi", "short", 2), ("si", "int", 4), ("di", "long long", 8), ("sf", "float", 4), ("df", "double", 8),
                           ("qu", "unsigned char", 1), ("hu", "unsigned short", 2), ("su", "unsigned int", 4), ("du", "unsigned long long", 8)):
        for width in (16, 32):
            lines.append(f"typedef {c} __v{width // size}{short} __attribute__((__vector_size__({width})));")
    for part in (moves, integers, floating_point, conversions, string_instructions, others):
        part()
    lines.append("#endif")
    # A name may be tested in two ways but is declared once.
    names = [m.group(1) for line in lines if (m := re.match(r"(?:extern|__RNQCC_X86) .*?\b(_+\w+)\(", line))]
    repeated = {n for n in names if names.count(n) > 1}
    assert not repeated, sorted(repeated)


if __name__ == "__main__":
    generate()
    if sys.argv[1:2] == ["--test"]:
        from simd_tests import write
        write(Path(sys.argv[2]), int(sys.argv[3]), "x86intrin.h", signatures)
    else:
        OUT.write_text("\n".join(lines) + "\n")
        print(f"wrote {len(signatures)} intrinsics to {OUT}")
