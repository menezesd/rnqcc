#!/usr/bin/env python3
"""Generate src/virtual_headers/arm_neon.h, the NEON intrinsics.

Nearly every intrinsic is a declaration whose asm label spells its
instructions; src/tacky/generator/simd.rs describes the notation. The ones
that take or return several vectors are inline functions built from these.

    gen_arm_neon.py                 write the header
    gen_arm_neon.py --test DIR N    write N C files that call every intrinsic
                                    on fixed data and print the results, to
                                    compare rnqcc with another compiler
"""
import sys
from pathlib import Path

OUT = Path(__file__).resolve().parents[1] / "src" / "virtual_headers" / "arm_neon.h"

CTYPE = {
    "s8": "int8_t", "s16": "int16_t", "s32": "int32_t", "s64": "int64_t",
    "u8": "uint8_t", "u16": "uint16_t", "u32": "uint32_t", "u64": "uint64_t",
    "f32": "float32_t", "f64": "float64_t",
    "p8": "poly8_t", "p16": "poly16_t", "p64": "poly64_t",
}
STEM = {"s": "int", "u": "uint", "f": "float", "p": "poly"}
SIGNED = ["s8", "s16", "s32", "s64"]
UNSIGNED = ["u8", "u16", "u32", "u64"]
INTS = SIGNED + UNSIGNED
SMALL = [s for s in INTS if s[1:] != "64"]
FLOATS = ["f32", "f64"]
ALL = list(CTYPE)

lines = []
# (name, result, parameters, constant ranges by parameter index)
signatures = []


def bits(s):
    return int(s[1:])


def lanes(s, q):
    return (128 if q else 64) // bits(s)


def vec(s, q, count=1):
    group = f"x{count}" if count > 1 else ""
    return f"{STEM[s[0]]}{bits(s)}x{lanes(s, q)}{group}_t"


def letter(s):
    return {8: "b", 16: "h", 32: "s", 64: "d"}[bits(s)]


def arr(s, q):
    return f"{lanes(s, q)}{letter(s)}"


def v(n, s, q):
    """Operand n as a vector. A single 64-bit lane is a scalar register."""
    return f"%d{n}" if bits(s) == 64 and not q else f"%v{n}.{arr(s, q)}"


def gp(n, s):
    return f"%{'x' if bits(s) == 64 else 'w'}{n}"


def raw(n, q):
    return f"%v{n}.{'16b' if q else '8b'}"


def wider(s):
    return s[0] + str(bits(s) * 2)


def narrower(s):
    return s[0] + str(bits(s) // 2)


def unsigned(s):
    return "u" + s[1:]


def signed(s):
    return "s" + s[1:]


def su(s, op):
    """The signed or unsigned form of an instruction."""
    return ("s" if s[0] == "s" else "u") + op


def q_(q):
    return "q" if q else ""


def declare(name, result, params, label, ranges=None):
    signatures.append((name, result, params, ranges or {}))
    lines.append(f'extern {result} {name}({", ".join(params)}) __asm__("rnqcc.simd:{label}");')


def inline(name, result, params, body, ranges=None):
    """An inline function with parameters named a, b, c..."""
    signatures.append((name, result, params, ranges or {}))
    named = ", ".join(f"{p}{'' if p.endswith('*') else ' '}{n}" for p, n in zip(params, "abcdef"))
    lines.append(f"__RNQCC_NEON {result} {name}({named}) {{ {body} }}")


BOTH = (False, True)


def three_same():
    for q in BOTH:
        def binary(stem, s, op, result=None, swap=False, suffix=None):
            a, b = (2, 1) if swap else (1, 2)
            r = result or s
            declare(f"{stem}{q_(q)}_{suffix or s}", vec(r, q), [vec(s, q)] * 2,
                    f"{op} {v(0, r, q)}, {v(a, s, q)}, {v(b, s, q)}")

        def accumulate(stem, s, op):
            declare(f"{stem}{q_(q)}_{s}", vec(s, q), [vec(s, q)] * 3,
                    f"+{op} {v(0, s, q)}, {v(2, s, q)}, {v(3, s, q)}")

        for s in INTS:
            t = vec(s, q)
            binary("vadd", s, "add")
            binary("vsub", s, "sub")
            for stem, op in (("vqadd", "qadd"), ("vqsub", "qsub")):
                binary(stem, s, su(s, op))
            for stem, op in (("vshl", "shl"), ("vqshl", "qshl"), ("vrshl", "rshl"), ("vqrshl", "qrshl")):
                declare(f"{stem}{q_(q)}_{s}", t, [t, vec(signed(s), q)],
                        f"{su(s, op)} {v(0, s, q)}, {v(1, s, q)}, {v(2, s, q)}")
            for stem, op in (("vand", "and"), ("vorr", "orr"), ("veor", "eor"), ("vbic", "bic"), ("vorn", "orn")):
                declare(f"{stem}{q_(q)}_{s}", t, [t, t], f"{op} {raw(0, q)}, {raw(1, q)}, {raw(2, q)}")
            u = unsigned(s)
            is_signed = s[0] == "s"
            binary("vceq", s, "cmeq", u)
            binary("vcgt", s, "cmgt" if is_signed else "cmhi", u)
            binary("vcge", s, "cmge" if is_signed else "cmhs", u)
            binary("vclt", s, "cmgt" if is_signed else "cmhi", u, swap=True)
            binary("vcle", s, "cmge" if is_signed else "cmhs", u, swap=True)
            binary("vtst", s, "cmtst", u)
            if bits(s) == 64:
                continue
            binary("vmul", s, "mul")
            accumulate("vmla", s, "mla")
            accumulate("vmls", s, "mls")
            for stem in ("abd", "hadd", "rhadd", "hsub", "max", "min"):
                binary("v" + stem, s, su(s, stem))
            accumulate("vaba", s, su(s, "aba"))
            binary("vpmax", s, su(s, "maxp"))
            binary("vpmin", s, su(s, "minp"))
        for s in INTS + FLOATS:
            if bits(s) < 64 or q:
                binary("vpadd", s, "faddp" if s[0] == "f" else "addp")
        for s in ("s16", "s32"):
            binary("vqdmulh", s, "sqdmulh")
            binary("vqrdmulh", s, "sqrdmulh")
        binary("vmul", "p8", "pmul")
        binary("vceq", "p8", "cmeq", "u8")
        binary("vceq", "p64", "cmeq", "u64")
        for s in FLOATS:
            t, u = vec(s, q), unsigned(s)
            for stem in ("add", "sub", "mul", "div", "abd", "max", "min", "maxnm", "minnm", "mulx", "recps", "rsqrts"):
                op = {"recps": "frecps", "rsqrts": "frsqrts"}.get(stem, "f" + stem)
                binary("v" + stem, s, op)
            if q or s == "f32":
                for stem, op in (("vpmax", "fmaxp"), ("vpmin", "fminp"), ("vpmaxnm", "fmaxnmp"), ("vpminnm", "fminnmp")):
                    binary(stem, s, op)
            for stem, op, swap in (("vceq", "fcmeq", 0), ("vcgt", "fcmgt", 0), ("vcge", "fcmge", 0),
                                   ("vclt", "fcmgt", 1), ("vcle", "fcmge", 1), ("vcagt", "facgt", 0),
                                   ("vcage", "facge", 0), ("vcalt", "facgt", 1), ("vcale", "facge", 1)):
                binary(stem, s, op, u, swap=bool(swap))
            for stem, op in (("vmla", "fadd"), ("vmls", "fsub")):
                declare(f"{stem}{q_(q)}_{s}", t, [t] * 3,
                        f"fmul {v(0, s, q)}, {v(2, s, q)}, {v(3, s, q)}|{op} {v(0, s, q)}, {v(1, s, q)}, {v(9, s, q)}")
            for stem, op, scalar in (("vfma", "fmla", "fmadd"), ("vfms", "fmls", "fmsub")):
                label = (f"{scalar} %d0, %d2, %d3, %d1" if s == "f64" and not q
                         else f"+{op} {v(0, s, q)}, {v(2, s, q)}, {v(3, s, q)}")
                declare(f"{stem}{q_(q)}_{s}", t, [t] * 3, label)
        for s in ALL:
            t = vec(s, q)
            declare(f"vbsl{q_(q)}_{s}", t, [vec(unsigned(s), q), t, t],
                    f"+bsl {raw(0, q)}, {raw(2, q)}, {raw(3, q)}")


def one_operand():
    for q in BOTH:
        def unary(stem, s, op, result=None, extra="", suffix=None):
            r = result or s
            declare(f"{stem}{q_(q)}_{suffix or s}", vec(r, q), [vec(s, q)],
                    f"{op} {v(0, r, q)}, {v(1, s, q)}{extra}")

        for s in SIGNED:
            for stem, op in (("vabs", "abs"), ("vneg", "neg"), ("vqabs", "sqabs"), ("vqneg", "sqneg")):
                unary(stem, s, op)
            for stem, op in (("vcgtz", "cmgt"), ("vcgez", "cmge"), ("vcltz", "cmlt"), ("vclez", "cmle")):
                unary(stem, s, op, unsigned(s), ", #0")
        for s in INTS + ["p8", "p64"]:
            unary("vceqz", s, "cmeq", unsigned(s), ", #0")
        for s in SMALL + ["p8"]:
            declare(f"vmvn{q_(q)}_{s}", vec(s, q), [vec(s, q)], f"mvn {raw(0, q)}, {raw(1, q)}")
        for s in SMALL:
            unary("vclz", s, "clz")
            unary("vcls", s, "cls", signed(s))
            wide = wider(s)
            declare(f"vpaddl{q_(q)}_{s}", vec(wide, q), [vec(s, q)],
                    f"{su(s, 'addlp')} %v0.{arr(wide, q)}, {v(1, s, q)}")
            declare(f"vpadal{q_(q)}_{s}", vec(wide, q), [vec(wide, q), vec(s, q)],
                    f"+{su(s, 'adalp')} %v0.{arr(wide, q)}, {v(2, s, q)}")
        for s in ("s8", "u8", "p8"):
            unary("vcnt", s, "cnt")
            unary("vrbit", s, "rbit")
        for s in ALL:
            for width in (64, 32, 16):
                if bits(s) < width:
                    unary(f"vrev{width}", s, f"rev{width}")
        for s in FLOATS:
            for stem, op in (("vabs", "fabs"), ("vneg", "fneg"), ("vsqrt", "fsqrt"), ("vrecpe", "frecpe"),
                             ("vrsqrte", "frsqrte"), ("vrnd", "frintz"), ("vrndn", "frintn"), ("vrndm", "frintm"),
                             ("vrndp", "frintp"), ("vrnda", "frinta"), ("vrndi", "frinti"), ("vrndx", "frintx")):
                unary(stem, s, op)
            for stem, op in (("vceqz", "fcmeq"), ("vcgtz", "fcmgt"), ("vcgez", "fcmge"), ("vcltz", "fcmlt"), ("vclez", "fcmle")):
                unary(stem, s, op, unsigned(s), ", #0.0")
            for kind in "su":
                i = f"{kind}{bits(s)}"
                declare(f"vcvt{q_(q)}_{s}_{i}", vec(s, q), [vec(i, q)], f"{kind}cvtf {v(0, s, q)}, {v(1, s, q)}")
                declare(f"vcvt{q_(q)}_n_{s}_{i}", vec(s, q), [vec(i, q), "const int"],
                        f"{kind}cvtf {v(0, s, q)}, {v(1, s, q)}, #%c2", {1: (1, bits(s))})
                for mode, op in (("", "z"), ("n", "n"), ("m", "m"), ("p", "p"), ("a", "a")):
                    declare(f"vcvt{mode}{q_(q)}_{i}_{s}", vec(i, q), [vec(s, q)], f"fcvt{op}{kind} {v(0, s, q)}, {v(1, s, q)}")
                declare(f"vcvt{q_(q)}_n_{i}_{s}", vec(i, q), [vec(s, q), "const int"],
                        f"fcvtz{kind} {v(0, s, q)}, {v(1, s, q)}, #%c2", {1: (1, bits(s))})
        unary("vrecpe", "u32", "urecpe")
        unary("vrsqrte", "u32", "ursqrte")


def reductions():
    for q in BOTH:
        for s in SMALL + (["s64", "u64"] if q else []):
            get = f"|{'smov' if s[0] == 's' and bits(s) < 32 else 'umov'} {gp(0, s)}, %v9.{letter(s)}[0]"
            source, scalar = v(1, s, q), f"%{letter(s)}0"
            pair = lanes(s, q) == 2
            t, c = vec(s, q), CTYPE[s]
            if pair:
                same = f"{v(0, s, q)}, {source}, {source}"
                declare(f"vaddv{q_(q)}_{s}", c, [t], f"addp {same}{get}")
            else:
                declare(f"vaddv{q_(q)}_{s}", c, [t], f"addv {scalar}, {source}{get}")
            if bits(s) == 64:
                continue
            for op in ("max", "min"):
                label = f"{su(s, op)}p {same}" if pair else f"{su(s, op)}v {scalar}, {source}"
                declare(f"v{op}v{q_(q)}_{s}", c, [t], label + get)
            w = wider(s)
            get = f"|umov {gp(0, w)}, %v9.{letter(w)}[0]"
            if s[0] == "s" and bits(w) < 32:
                get = f"|smov %w0, %v9.{letter(w)}[0]"
            label = (f"{su(s, 'addlp')} %v0.1d, {source}" if pair
                     else f"{su(s, 'addlv')} %{letter(w)}0, {source}")
            declare(f"vaddlv{q_(q)}_{s}", CTYPE[w], [t], label + get)
        for s in FLOATS:
            if lanes(s, q) == 1:
                continue
            t, r = vec(s, q), f"%{letter(s)}0"
            if lanes(s, q) == 2:
                declare(f"vaddv{q_(q)}_{s}", CTYPE[s], [t], f"faddp {r}, {v(1, s, q)}")
            else:
                declare(f"vaddv{q_(q)}_{s}", CTYPE[s], [t], f"faddp %v0.4s, %v1.4s, %v1.4s|faddp %s0, %v9.2s")
            for op in ("max", "min", "maxnm", "minnm"):
                declare(f"v{op}v{q_(q)}_{s}", CTYPE[s], [t],
                        f"f{op}{'p' if lanes(s, q) == 2 else 'v'} {r}, {v(1, s, q)}")
    for s in INTS:
        c = CTYPE[s]
        fp = letter(s)
        if bits(s) >= 32:
            for stem, op in (("vqadd", "qadd"), ("vqsub", "qsub")):
                declare(f"{stem}{fp}_{s}", c, [c, c],
                        f"dup %v0.{lanes(s, True)}{letter(s)}, {gp(1, s)}|+9 ins %v0.{letter(s)}[1], {gp(2, s)}"
                        f"|dup %{fp}0, %v9.{letter(s)}[1];{su(s, op)} %{fp}0, %{fp}9, %{fp}0"
                        f"|umov {gp(0, s)}, %v9.{letter(s)}[0]")
    declare("vaddd_s64", "int64_t", ["int64_t"] * 2, "add %x0, %x1, %x2")
    declare("vaddd_u64", "uint64_t", ["uint64_t"] * 2, "add %x0, %x1, %x2")
    declare("vsubd_s64", "int64_t", ["int64_t"] * 2, "sub %x0, %x1, %x2")
    declare("vsubd_u64", "uint64_t", ["uint64_t"] * 2, "sub %x0, %x1, %x2")
    declare("vpaddd_s64", "int64_t", ["int64x2_t"], "addp %d0, %v1.2d|umov %x0, %v9.d[0]")
    declare("vpaddd_u64", "uint64_t", ["uint64x2_t"], "addp %d0, %v1.2d|umov %x0, %v9.d[0]")
    declare("vpadds_f32", "float32_t", ["float32x2_t"], "faddp %s0, %v1.2s")
    declare("vpaddd_f64", "float64_t", ["float64x2_t"], "faddp %d0, %v1.2d")
    for name, s, op in (("vabds_f32", "f32", "fabd"), ("vabdd_f64", "f64", "fabd"), ("vrecpss_f32", "f32", "frecps"),
                        ("vrsqrtss_f32", "f32", "frsqrts"), ("vmulxs_f32", "f32", "fmulx")):
        r = letter(s)
        declare(name, CTYPE[s], [CTYPE[s]] * 2, f"{op} %{r}0, %{r}1, %{r}2")
    declare("vrecpes_f32", "float32_t", ["float32_t"], "frecpe %s0, %s1")
    declare("vrsqrtes_f32", "float32_t", ["float32_t"], "frsqrte %s0, %s1")
    declare("vrndns_f32", "float32_t", ["float32_t"], "frintn %s0, %s1")
    for a, b in (("f32", "s32"), ("f32", "u32"), ("f64", "s64"), ("f64", "u64")):
        declare(f"vcvt{letter(a)}_{a}_{b}", CTYPE[a], [CTYPE[b]], f"{b[0]}cvtf %{letter(a)}0, {gp(1, b)}")
        for mode, op in (("", "z"), ("n", "n"), ("m", "m"), ("p", "p"), ("a", "a")):
            declare(f"vcvt{mode}{letter(a)}_{b}_{a}", CTYPE[b], [CTYPE[a]], f"fcvt{op}{b[0]} {gp(0, b)}, %{letter(a)}1")


def shifts():
    for q in BOTH:
        for s in INTS:
            t, n = vec(s, q), bits(s)
            left, right = {1: (0, n - 1)}, {1: (1, n)}

            def shift(stem, op, limits, result=None):
                declare(f"{stem}{q_(q)}_n_{s}", vec(result or s, q), [t, "const int"],
                        f"{op} {v(0, s, q)}, {v(1, s, q)}, #%c2", limits)

            def insert(stem, op, limits):
                declare(f"{stem}{q_(q)}_n_{s}", t, [t, t, "const int"],
                        f"+{op} {v(0, s, q)}, {v(2, s, q)}, #%c3", {2: limits[1]})

            shift("vshl", "shl", left)
            shift("vqshl", su(s, "qshl"), left)
            shift("vshr", su(s, "shr"), right)
            shift("vrshr", su(s, "rshr"), right)
            if s[0] == "s":
                shift("vqshlu", "sqshlu", left, unsigned(s))
            insert("vsra", su(s, "sra"), right)
            insert("vrsra", su(s, "rsra"), right)
            insert("vsri", "sri", right)
            insert("vsli", "sli", left)


def widening():
    for s in SMALL + ["p8"]:
        w = wider(s)
        r, d, full = vec(w, True), vec(s, False), vec(s, True)
        out, c = f"%v0.{arr(w, True)}", CTYPE[s]
        for high in BOTH:
            a = full if high else d
            two, tag = ("2" if high else ""), ("_high" if high else "")

            def x(n):
                return v(n, s, high)

            if s == "p8":
                declare(f"vmull{tag}_{s}", r, [a, a], f"pmull{two} {out}, {x(1)}, {x(2)}")
                continue
            for stem, op in (("vaddl", "addl"), ("vsubl", "subl"), ("vmull", "mull"), ("vabdl", "abdl")):
                declare(f"{stem}{tag}_{s}", r, [a, a], f"{su(s, op)}{two} {out}, {x(1)}, {x(2)}")
            for stem, op in (("vaddw", "addw"), ("vsubw", "subw")):
                declare(f"{stem}{tag}_{s}", r, [r, a], f"{su(s, op)}{two} {out}, %v1.{arr(w, True)}, {x(2)}")
            for stem, op in (("vmlal", "mlal"), ("vmlsl", "mlsl"), ("vabal", "abal")):
                declare(f"{stem}{tag}_{s}", r, [r, a, a], f"+{su(s, op)}{two} {out}, {x(2)}, {x(3)}")
            declare(f"vmovl{tag}_{s}", r, [a], f"{su(s, 'shll')}{two} {out}, {x(1)}, #0")
            declare(f"vshll{tag}_n_{s}", r, [a, "const int"], f"{su(s, 'shll')}{two} {out}, {x(1)}, #%c2", {1: (0, bits(s) - 1)})
            if bits(s) == 8:
                continue
            multiplies = [("vmull", su(s, "mull"), 0), ("vmlal", su(s, "mlal"), 1), ("vmlsl", su(s, "mlsl"), 1)]
            if s[0] == "s":
                multiplies += [("vqdmull", "sqdmull", 0), ("vqdmlal", "sqdmlal", 1), ("vqdmlsl", "sqdmlsl", 1)]
                declare(f"vqdmull{tag}_{s}", r, [a, a], f"sqdmull{two} {out}, {x(1)}, {x(2)}")
                for stem, op in (("vqdmlal", "sqdmlal"), ("vqdmlsl", "sqdmlsl")):
                    declare(f"{stem}{tag}_{s}", r, [r, a, a], f"+{op}{two} {out}, {x(2)}, {x(3)}")
            for stem, op, acc in multiplies:
                head, tied, i = ([r], "+1 ", 2) if acc else ([], "", 1)
                product = f"{tied}{op}{two} {out}, {x(i)}, {x(9)}"
                declare(f"{stem}{tag}_n_{s}", r, head + [a, c], f"dup {x(0)}, %w{i + 1}|{product}")
                for lane, source in (("lane", False), ("laneq", True)):
                    declare(f"{stem}{tag}_{lane}_{s}", r, head + [a, vec(s, source), "const int"],
                            f"dup {x(0)}, %v{i + 1}.{letter(s)}[%c{i + 2}]|{product}",
                            {len(head) + 2: (0, lanes(s, source) - 1)})
    # Narrowing, named by the wide type.
    for n in SMALL:
        s = wider(n)
        d, full, wide = vec(n, False), vec(n, True), vec(s, True)
        w = [None, *(f"%v{i}.{arr(s, True)}" for i in (1, 2, 3))]
        low, high = f"%v0.{arr(n, False)}", f"%v0.{arr(n, True)}"
        limit = (1, bits(n))

        def narrow(stem, op, result=n, imm=False):
            tag = "_n" if imm else ""
            const = ["const int"] if imm else []
            declare(f"{stem}{tag}_{s}", vec(result, False), [wide] + const,
                    f"{op} {low}, {w[1]}" + (", #%c2" if imm else ""), {1: limit} if imm else None)
            declare(f"{stem}_high{tag}_{s}", vec(result, True), [vec(result, False), wide] + const,
                    f"+{op}2 {high}, {w[2]}" + (", #%c3" if imm else ""), {2: limit} if imm else None)

        narrow("vmovn", "xtn")
        narrow("vqmovn", su(s, "qxtn"))
        narrow("vshrn", "shrn", imm=True)
        narrow("vrshrn", "rshrn", imm=True)
        narrow("vqshrn", su(s, "qshrn"), imm=True)
        narrow("vqrshrn", su(s, "qrshrn"), imm=True)
        if s[0] == "s":
            narrow("vqmovun", "sqxtun", unsigned(n))
            narrow("vqshrun", "sqshrun", unsigned(n), True)
            narrow("vqrshrun", "sqrshrun", unsigned(n), True)
        for stem, op in (("vaddhn", "addhn"), ("vraddhn", "raddhn"), ("vsubhn", "subhn"), ("vrsubhn", "rsubhn")):
            declare(f"{stem}_{s}", d, [wide, wide], f"{op} {low}, {w[1]}, {w[2]}")
            declare(f"{stem}_high_{s}", full, [d, wide, wide], f"+{op}2 {high}, {w[2]}, {w[3]}")
    for op, name in (("uqrshrn", "vqrshrn"), ("uqshrn", "vqshrn")):
        declare(f"{name}h_n_u16", "uint8_t", ["uint16_t", "const int"],
                f"fmov %s0, %w1|{op} %b0, %h9, #%c2|umov %w0, %v9.b[0]", {1: (1, 8)})
    declare("vcvt_f64_f32", "float64x2_t", ["float32x2_t"], "fcvtl %v0.2d, %v1.2s")
    declare("vcvt_high_f64_f32", "float64x2_t", ["float32x4_t"], "fcvtl2 %v0.2d, %v1.4s")
    declare("vcvt_f32_f64", "float32x2_t", ["float64x2_t"], "fcvtn %v0.2s, %v1.2d")
    declare("vcvt_high_f32_f64", "float32x4_t", ["float32x2_t", "float64x2_t"], "+fcvtn2 %v0.4s, %v2.2d")


def lane_access():
    for s in ALL:
        c, k = CTYPE[s], letter(s)
        flt = s[0] == "f"
        for q in BOTH:
            t, d, full = vec(s, q), vec(s, False), vec(s, True)
            top = lanes(s, q) - 1
            for stem in ("vdup", "vmov"):
                declare(f"{stem}{q_(q)}_n_{s}", t, [c], "splat")
            for lane, source in (("lane", False), ("laneq", True)):
                declare(f"vdup{q_(q)}_{lane}_{s}", t, [vec(s, source), "const int"],
                        f"dup {v(0, s, q)}, %v1.{k}[%c2]", {1: (0, lanes(s, source) - 1)})
                declare(f"vcopy{q_(q)}_{lane}_{s}", t, [t, "const int", vec(s, source), "const int"],
                        f"+ins %v0.{k}[%c2], %v3.{k}[%c4]", {1: (0, top), 3: (0, lanes(s, source) - 1)})
            if flt:
                get = f"dup %{k}0, %v1.{k}[%c2]"
                put = f"+2 ins %v0.{k}[%c3], %v1.{k}[0]"
            else:
                get = f"{'smov' if s in ('s8', 's16') else 'umov'} {gp(0, s)}, %v1.{k}[%c2]"
                put = f"+2 ins %v0.{k}[%c3], {gp(1, s)}"
            declare(f"vget{q_(q)}_lane_{s}", c, [t, "const int"], get, {1: (0, top)})
            declare(f"vset{q_(q)}_lane_{s}", t, [c, t, "const int"], put, {2: (0, top)})
            declare(f"vld1{q_(q)}_{s}", t, [f"const {c} *"], "load")
            declare(f"vst1{q_(q)}_{s}", "void", [f"{c} *", t], "store")
            declare(f"vld1{q_(q)}_dup_{s}", t, [f"const {c} *"], "@splat")
            declare(f"vld1{q_(q)}_lane_{s}", t, [f"const {c} *", t, "const int"], "@" + put, {2: (0, top)})
            declare(f"vst1{q_(q)}_lane_{s}", "void", [f"{c} *", t, "const int"],
                    "=" + get.replace("%c2", "%c3").replace("%v1", "%v2"), {2: (0, top)})
        for lane, source in (("lane", False), ("laneq", True)):
            if s != "p64":
                declare(f"vdup{k}_{lane}_{s}", c, [vec(s, source), "const int"], get, {1: (0, lanes(s, source) - 1)})
        declare(f"vget_low_{s}", vec(s, False), [vec(s, True)], "fmov %d0, %d1")
        declare(f"vget_high_{s}", vec(s, False), [vec(s, True)], "dup %d0, %v1.d[1]")
        declare(f"vcombine_{s}", vec(s, True), [vec(s, False)] * 2, "+ins %v0.d[1], %v2.d[0]")
        declare(f"vcreate_{s}", vec(s, False), ["uint64_t"], "fmov %d0, %x1")
    # Multiplication by one lane or a scalar.
    for s in ("s16", "s32", "u16", "u32", "f32", "f64"):
        flt, c, k = s[0] == "f", CTYPE[s], letter(s)
        for q in BOTH:
            t = vec(s, q)

            def forms(stem, stage, acc):
                """stage(m) is the instruction with multiplier operand m."""
                head = [t, t] if acc else [t]
                n = len(head) + 1
                spread = f"dup {v(0, s, q)}, "
                from_scalar = f"%v{n}.{k}[0]" if flt else gp(n, s)
                name = f"{stem}{q_(q)}"
                if stem not in ("vmulx",):
                    declare(f"{name}_n_{s}", t, head + [c], f"{spread}{from_scalar}|{stage}")
                for lane, source in (("lane", False), ("laneq", True)):
                    declare(f"{name}_{lane}_{s}", t, head + [vec(s, source), "const int"],
                            f"{spread}%v{n}.{k}[%c{n + 1}]|{stage}", {n: (0, lanes(s, source) - 1)})

            z, one, two, nine = (v(i, s, q) for i in (0, 1, 2, 9))
            forms("vmul", f"{'fmul' if flt else 'mul'} {z}, {one}, {nine}", False)
            if flt:
                single = s == "f64" and not q
                for stem, op, scalar in (("vfma", "fmla", "fmadd"), ("vfms", "fmls", "fmsub")):
                    forms(stem, f"{scalar} %d0, %d2, %d9, %d1" if single else f"+1 {op} {z}, {two}, {nine}", True)
                forms("vmulx", f"fmulx {z}, {one}, {nine}", False)
                if s == "f32":
                    for stem, op in (("vmla", "fadd"), ("vmls", "fsub")):
                        forms(stem, f"fmul {z}, {two}, {nine}|{op} {z}, {one}, {nine}", True)
            else:
                forms("vmla", f"+1 mla {z}, {two}, {nine}", True)
                forms("vmls", f"+1 mls {z}, {two}, {nine}", True)
                if s[0] == "s":
                    forms("vqdmulh", f"sqdmulh {z}, {one}, {nine}", False)
                    forms("vqrdmulh", f"sqrdmulh {z}, {one}, {nine}", False)


def permutations():
    for s in ALL:
        for q in BOTH:
            t, x2 = vec(s, q), vec(s, q, 2)
            n = lanes(s, q)
            shape = "16b" if q else "8b"
            declare(f"vext{q_(q)}_{s}", t, [t, t, "const int"],
                    f"ext %v0.{shape}, %v1.{shape}, %v2.{shape}, #(%c3*{bits(s) // 8})", {2: (0, n - 1)})
            if n == 1:
                continue
            for op in ("trn", "zip", "uzp"):
                for half in "12":
                    declare(f"v{op}{half}{q_(q)}_{s}", t, [t, t], f"{op}{half} {v(0, s, q)}, {v(1, s, q)}, {v(2, s, q)}")
                if bits(s) < 64:
                    inline(f"v{op}{q_(q)}_{s}", x2, [t, t],
                           f"{x2} r; r.val[0] = v{op}1{q_(q)}_{s}(a, b); r.val[1] = v{op}2{q_(q)}_{s}(a, b); return r;")
    for s in ALL:
        for other in ALL:
            if s != other:
                for q in BOTH:
                    declare(f"vreinterpret{q_(q)}_{other}_{s}", vec(other, q), [vec(s, q)], "same")


def structures():
    for s in ALL:
        c, k = CTYPE[s], letter(s)
        for q in BOTH:
            t, n, qs = vec(s, q), lanes(s, q), q_(q)
            for count in (2, 3, 4):
                x = vec(s, q, count)
                fields = range(count)
                whole = " ".join(f"r.val[{i}] = vld1{qs}_{s}(a + {n * i});" for i in fields)
                store = " ".join(f"vst1{qs}_{s}(a + {n * i}, b.val[{i}]);" for i in fields)
                inline(f"vld1{qs}_{s}_x{count}", x, [f"const {c} *"], f"{x} r; {whole} return r;")
                inline(f"vst1{qs}_{s}_x{count}", "void", [f"{c} *", x], store)
                if n == 1:
                    inline(f"vld{count}{qs}_{s}", x, [f"const {c} *"], f"{x} r; {whole} return r;")
                    inline(f"vst{count}{qs}_{s}", "void", [f"{c} *", x], store)
                elif count == 2:
                    inline(f"vld2{qs}_{s}", x, [f"const {c} *"],
                           f"{t} l = vld1{qs}_{s}(a), h = vld1{qs}_{s}(a + {n}); {x} r; "
                           f"r.val[0] = vuzp1{qs}_{s}(l, h); r.val[1] = vuzp2{qs}_{s}(l, h); return r;")
                    inline(f"vst2{qs}_{s}", "void", [f"{c} *", x],
                           f"vst1{qs}_{s}(a, vzip1{qs}_{s}(b.val[0], b.val[1])); vst1{qs}_{s}(a + {n}, vzip2{qs}_{s}(b.val[0], b.val[1]));")
                else:
                    regs = ",".join(f"v{16 + i}.{arr(s, q)}" for i in fields)
                    clobbers = ", ".join(f'"v{16 + i}"' for i in fields)
                    shape = "16b" if q else "8b"
                    parts = [f"r{i}" for i in fields]
                    out = "".join(f"\\n\\tmov %{i}.{shape}, v{16 + i}.{shape}" for i in fields)
                    into = "".join(f"mov v{16 + i}.{shape}, %{i + 1}.{shape}\\n\\t" for i in fields)
                    outputs = ", ".join(f'"=w"(r{i})' for i in fields)
                    inputs = ", ".join(f'"w"(b{i})' for i in fields)
                    values = ", ".join(f"b{i} = b.val[{i}]" for i in fields)
                    inline(f"vld{count}{qs}_{s}", x, [f"const {c} *"],
                           f'{t} {", ".join(parts)}; __asm__ volatile("ld{count} {{{regs}}}, [%{count}]{out}" : {outputs} : "r"(a) : "memory", {clobbers}); '
                           f'{x} r; {" ".join(f"r.val[{i}] = {parts[i]};" for i in fields)} return r;')
                    inline(f"vst{count}{qs}_{s}", "void", [f"{c} *", x],
                           f'{t} {values}; __asm__ volatile("{into}st{count} {{{regs}}}, [%0]" : : "r"(a), {inputs} : "memory", {clobbers});')
                inline(f"vld{count}{qs}_dup_{s}", x, [f"const {c} *"],
                       f"{x} r; " + " ".join(f"r.val[{i}] = vdup{qs}_n_{s}(a[{i}]);" for i in fields) + " return r;")
                inline(f"vld{count}{qs}_lane_{s}", x, [f"const {c} *", x, "const int"],
                       " ".join(f"b.val[{i}][c] = a[{i}];" for i in fields) + " return b;", {2: (0, n - 1)})
                inline(f"vst{count}{qs}_lane_{s}", "void", [f"{c} *", x, "const int"],
                       " ".join(f"a[{i}] = b.val[{i}][c];" for i in fields), {2: (0, n - 1)})


def tables():
    for s in ("u8", "s8", "p8"):
        d, full = vec(s, False), vec(s, True)
        for q in BOTH:
            t, i, qs, shape = vec(s, q), vec("u8", q), q_(q), arr(s, q)
            declare(f"vqtbl1{qs}_{s}", t, [full, i], f"tbl %v0.{shape}, {{%v1.16b}}, %v2.{shape}")
            declare(f"vqtbx1{qs}_{s}", t, [t, full, i], f"+tbx %v0.{shape}, {{%v2.16b}}, %v3.{shape}")
            for count in (2, 3, 4):
                x = vec(s, True, count)

                def rest(table, index, first):
                    return " ".join(f"r = vqtbx1{qs}_{s}(r, {table}.val[{j}], vsub{qs}_u8({index}, vdup{qs}_n_u8({16 * j})));"
                                    for j in range(first, count))
                inline(f"vqtbl{count}{qs}_{s}", t, [x, i], f"{t} r = vqtbl1{qs}_{s}(a.val[0], b); {rest('a', 'b', 1)} return r;")
                inline(f"vqtbx{count}{qs}_{s}", t, [t, x, i], f"{t} r = vqtbx1{qs}_{s}(a, b.val[0], c); {rest('b', 'c', 1)} return r;")
        # Tables of eight-byte vectors, joined in pairs.
        index = vec("u8" if s == "p8" else s, False)
        as_u8 = "%s" if s in ("u8", "p8") else "vreinterpret_u8_s8(%s)"
        join = f"vcombine_{s}"
        zero = f"vdup_n_{s}(0)"
        inline(f"vtbl1_{s}", d, [d, index], f"return vqtbl1_{s}({join}(a, {zero}), {as_u8 % 'b'});")
        inline(f"vtbx1_{s}", d, [d, d, index],
               f"uint8x8_t i = {as_u8 % 'c'}; return vbsl_{s}(vclt_u8(i, vdup_n_u8(8)), vqtbl1_{s}({join}(b, {zero}), i), a);")
        for count in (2, 3, 4):
            x = vec(s, False, count)
            pairs = [f"{join}(%s.val[0], %s.val[1])", f"{join}(%s.val[2], {'%s.val[3]' if count == 4 else zero})"]

            def pair(j, table):
                return pairs[j].replace("%s", table)

            def second(table):
                return "" if count == 2 else f"r = vqtbx1_{s}(r, {pair(1, table)}, vsub_u8(i, vdup_n_u8(16)));"

            inline(f"vtbl{count}_{s}", d, [x, index],
                   f"uint8x8_t i = {as_u8 % 'b'}; {d} r = vqtbl1_{s}({pair(0, 'a')}, i); {second('a')} return r;")
            last = f"vbsl_{s}(vclt_u8(i, vdup_n_u8(24)), r, a)" if count == 3 else "r"
            inline(f"vtbx{count}_{s}", d, [d, x, index],
                   f"uint8x8_t i = {as_u8 % 'c'}; {d} r = vqtbx1_{s}(a, {pair(0, 'b')}, i); {second('b')} return {last};")


def extensions():
    def ext(name, instruction):
        return f".arch_extension {name};{instruction}"
    aes, state = "aes", "uint8x16_t"
    declare("vaeseq_u8", state, [state] * 2, "+" + ext(aes, "aese %v0.16b, %v2.16b"))
    declare("vaesdq_u8", state, [state] * 2, "+" + ext(aes, "aesd %v0.16b, %v2.16b"))
    declare("vaesmcq_u8", state, [state], ext(aes, "aesmc %v0.16b, %v1.16b"))
    declare("vaesimcq_u8", state, [state], ext(aes, "aesimc %v0.16b, %v1.16b"))
    declare("__rnqcc_pmull", "uint64x2_t", ["uint64_t"] * 2, "fmov %d0, %x1|+9 ins %v0.d[1], %x2|dup %v0.2d, %v9.d[1];"
            + "pmull %v0.1q, %v9.1d, %v0.1d")
    declare("__rnqcc_pmull_high", "uint64x2_t", ["poly64x2_t"] * 2, ext(aes, "pmull2 %v0.1q, %v1.2d, %v2.2d"))
    signatures[-2:] = []
    inline("vmull_p64", "poly128_t", ["poly64_t"] * 2, "uint64x2_t r = __rnqcc_pmull(a, b); poly128_t t; __builtin_memcpy(&t, &r, 16); return t;")
    inline("vmull_high_p64", "poly128_t", ["poly64x2_t"] * 2, "uint64x2_t r = __rnqcc_pmull_high(a, b); poly128_t t; __builtin_memcpy(&t, &r, 16); return t;")
    inline("vldrq_p128", "poly128_t", ["const poly128_t *"], "return *a;")
    inline("vstrq_p128", "void", ["poly128_t *", "poly128_t"], "*a = b;")
    for s in ALL:
        t = vec(s, True)
        inline(f"vreinterpretq_{s}_p128", t, ["poly128_t"], f"{t} r; __builtin_memcpy(&r, &a, 16); return r;")
        inline(f"vreinterpretq_p128_{s}", "poly128_t", [t], "poly128_t r; __builtin_memcpy(&r, &a, 16); return r;")
    w = "uint32x4_t"
    for name, op in (("vsha1cq_u32", "sha1c"), ("vsha1pq_u32", "sha1p"), ("vsha1mq_u32", "sha1m")):
        declare(name, w, [w, "uint32_t", w], f"fmov %s0, %w2|+1 {ext('sha2', op + ' %q0, %s9, %v3.4s')}")
    declare("vsha1h_u32", "uint32_t", ["uint32_t"], f"fmov %s0, %w1|{ext('sha2', 'sha1h %s0, %s9')}|umov %w0, %v9.s[0]")
    declare("vsha1su0q_u32", w, [w] * 3, "+" + ext("sha2", "sha1su0 %v0.4s, %v2.4s, %v3.4s"))
    declare("vsha1su1q_u32", w, [w] * 2, "+" + ext("sha2", "sha1su1 %v0.4s, %v2.4s"))
    declare("vsha256hq_u32", w, [w] * 3, "+" + ext("sha2", "sha256h %q0, %q2, %v3.4s"))
    declare("vsha256h2q_u32", w, [w] * 3, "+" + ext("sha2", "sha256h2 %q0, %q2, %v3.4s"))
    declare("vsha256su0q_u32", w, [w] * 2, "+" + ext("sha2", "sha256su0 %v0.4s, %v2.4s"))
    declare("vsha256su1q_u32", w, [w] * 3, "+" + ext("sha2", "sha256su1 %v0.4s, %v2.4s, %v3.4s"))
    l = "uint64x2_t"
    declare("vsha512hq_u64", l, [l] * 3, "+" + ext("sha3", "sha512h %q0, %q2, %v3.2d"))
    declare("vsha512h2q_u64", l, [l] * 3, "+" + ext("sha3", "sha512h2 %q0, %q2, %v3.2d"))
    declare("vsha512su0q_u64", l, [l] * 2, "+" + ext("sha3", "sha512su0 %v0.2d, %v2.2d"))
    declare("vsha512su1q_u64", l, [l] * 3, "+" + ext("sha3", "sha512su1 %v0.2d, %v2.2d, %v3.2d"))
    for s in INTS:
        t = vec(s, True)
        declare(f"veor3q_{s}", t, [t] * 3, ext("sha3", "eor3 %v0.16b, %v1.16b, %v2.16b, %v3.16b"))
        declare(f"vbcaxq_{s}", t, [t] * 3, ext("sha3", "bcax %v0.16b, %v1.16b, %v2.16b, %v3.16b"))
    declare("vrax1q_u64", l, [l] * 2, ext("sha3", "rax1 %v0.2d, %v1.2d, %v2.2d"))
    declare("vxarq_u64", l, [l, l, "const int"], ext("sha3", "xar %v0.2d, %v1.2d, %v2.2d, #%c3"), {2: (0, 63)})
    for wide, narrow in (("s32", "s8"), ("u32", "u8")):
        for q in BOTH:
            r, a = vec(wide, q), vec(narrow, q)
            op = f"{su(wide, 'dot')} {v(0, wide, q)}, {v(2, narrow, q)}, "
            declare(f"vdot{q_(q)}_{wide}", r, [r, a, a], "+" + ext("dotprod", op + v(3, narrow, q)))
            for lane, source in (("lane", False), ("laneq", True)):
                declare(f"vdot{q_(q)}_{lane}_{wide}", r, [r, a, vec(narrow, source), "const int"],
                        f"dup {v(0, wide, q)}, %v3.s[%c4]|+1 " + ext("dotprod", op + v(9, narrow, q)),
                        {3: (0, lanes(wide, source) - 1)})


def generate():
    lines.extend([
        "/* Generated by scripts/gen_arm_neon.py: the NEON intrinsics for rnqcc. */",
        "#ifndef __RNQCC_ARM_NEON_H", "#define __RNQCC_ARM_NEON_H", '#include "rnqcc_arm_types.h"',
        "typedef float float32_t; typedef double float64_t;",
        "typedef uint8_t poly8_t; typedef uint16_t poly16_t; typedef uint64_t poly64_t;",
        "typedef unsigned __int128 poly128_t;",
        "#define __RNQCC_NEON static __inline__ __attribute__((__always_inline__, __unused__))",
    ])
    for s in ALL:
        for q in BOTH:
            t = vec(s, q)
            lines.append(f"typedef {CTYPE[s]} {t} __attribute__((__vector_size__({16 if q else 8})));")
            for count in (2, 3, 4):
                lines.append(f"typedef struct {t[:-2]}x{count}_t {{ {t} val[{count}]; }} {vec(s, q, count)};")
    for part in (three_same, one_operand, reductions, shifts, widening, lane_access, permutations,
                 structures, tables, extensions):
        part()
    lines.append("#endif")
    names = [signature[0] for signature in signatures]
    repeated = {name for name in names if names.count(name) > 1} if len(set(names)) != len(names) else set()
    assert not repeated, sorted(repeated)


def write_tests(directory, count):
    from simd_tests import write
    write(directory, count, "arm_neon.h", signatures)


if __name__ == "__main__":
    generate()
    if sys.argv[1:2] == ["--test"]:
        write_tests(Path(sys.argv[2]), int(sys.argv[3]))
    else:
        OUT.write_text("\n".join(lines) + "\n")
        print(f"wrote {len(signatures)} intrinsics to {OUT}")
