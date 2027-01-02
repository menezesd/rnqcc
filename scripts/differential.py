#!/usr/bin/env python3
"""Compare seeded C programs with host compilers and all Linux backends.

Loop arithmetic is unsigned 32-bit, arrays are initialized and in bounds, and
each loop is bounded independently of its body. A failure keeps the batch,
source, object, linked image and the exact function and inputs to replay.
"""
import argparse
import ctypes
from pathlib import Path
import random
import shutil
import subprocess
import tempfile

from elftools.elf.elffile import ELFFile
import unicorn as uc

from native_elf_smoke import MODES, execute
from unary_constants import random_unary

ROOT = Path(__file__).resolve().parents[1]
LAYOUT = """SECTIONS {
 . = 0x1000;
 .text : { *(.text .text.*) }
 .rodata : { *(.rodata* .srodata*) }
 .data : { *(.data* .sdata*) }
 .bss : { *(.bss* .sbss* COMMON) }
}
"""
PRELUDE = """typedef unsigned int U;
_Static_assert(sizeof(U) == 4, "needs 32-bit unsigned");
static U update(U *p, U *q, U delta) {
    U old = *q;
    *p += delta;
    *q ^= (*p >> 3) + 1u;
    return old ^ *p;
}
static inline U rotate(U v, U n) {
    return (v << (n & 31u)) | (v >> ((0u-n) & 31u));
}
"""
EDGES = [0, 1, 2, 7, 15, 16, 31, 32, 63, 64, 127, 128, 255, 256, 65535, 65536,
         0x7fffffff, 0x80000000, 0x80000001, 0xfffffffe, 0xffffffff]


def expression(rng, depth):
    if not depth or rng.randrange(5) == 0:
        return rng.choice(["x", "y", "z", "a", "b", "c", "i",
                           f"{rng.choice(EDGES)}u", f"{rng.getrandbits(32)}u"])
    op = rng.choice(["+", "-", "*", "&", "|", "^", "<", "==", ">=", "!=", "/", "%",
                     "<<", ">>", "rotate", "byte", "word", "select", "element", "~"])
    left = expression(rng, depth - 1)
    if op in ("byte", "word"):
        ty = "char" if op == "byte" else "short"
        return f"((U)(unsigned {ty})({left}))"
    if op == "element":
        return f"m[({left}) & 3u]"
    if op == "~":
        return f"(~({left}))"
    right = expression(rng, depth - 1)
    if op == "rotate":
        return f"rotate({left}, {right})"
    if op == "select":
        return f"((({left}) & 1u) ? ({right}) : a)"
    if op in ("/", "%"):
        right = f"(({right}) | 1u)"
    if op in ("<<", ">>"):
        right = f"(({right}) & 31u)"
    # Comparison results are int in C. Restore unsigned before composing.
    return f"((U)(({left}) {op} ({right})))"


def generate(seed, case):
    rng = random.Random((seed << 32) + case)
    a, b, c, d, e, f, g = (expression(rng, 3) for _ in range(7))
    salt = rng.getrandbits(32)
    # Observe the high bits before reducing to the common 32-bit runtime ABI.
    # Keep the existing loop generator and replay sequence independent.
    unary, expected = random_unary(random.Random(f"unary:{seed}:{case}"))
    return f"""_Static_assert((long long)({unary}) == {expected}LL, "unary case {case}");
static volatile U high_{case} = (U)((unsigned long long)({unary}) >> 32);
U test_{case}(U x, U y, U z) {{
    U a = x, b = y, c = z, i = 0u;
    U m[4] = {{x, y, z, {salt}u}};
    U *p = &m[x & 3u], *q = &m[y & 3u];
    U join;
    if ((x ^ y) & 16u) join = {salt}u; else join = {salt}u;
    U limit = (z ^ y) & 7u;
    for (; i < limit; ++i) {{
        U t = {a};
        if ((t ^ a) & 1u) {{
            b += {b};
            c = {c};
        }} else {{
            c ^= {d};
            b = {e};
        }}
        a += update(p, q, t);
        m[(i + z) & 3u] ^= c;
        if (b == 17u) continue;
        switch ((b + c) & 3u) {{
        case 0: a ^= rotate(c, {rng.randrange(32)}u); break;
        case 1: b -= {f}; break;
        default: c += a + i; break;
        }}
    }}
    return high_{case} ^ ({unary} > 0 ? x : y) ^ ({g})
        ^ (a + 3u*b + 7u*c) ^ (m[0] + m[1]*19u + m[2]*23u + m[3]*29u) ^ join;
}}
"""


def inputs(seed, case, count):
    rng = random.Random(f"inputs:{seed}:{case}")
    for i in range(count):
        if i < len(EDGES):
            values = EDGES[i], EDGES[-i-1], EDGES[(5*i+1) % len(EDGES)]
        else:
            values = (rng.getrandbits(32) for _ in range(3))
        # The RV64 integer calling convention sign-extends narrow arguments.
        yield tuple(ctypes.c_int32(v).value for v in values)


def reference(args, src, cases):
    answers = {}
    for index, cc in enumerate(args.reference):
        path = src.with_suffix(f".ref{index}.so")
        subprocess.run([cc, "-std=c11", "-O2", "-shared", "-fPIC", src, "-o", path],
                       check=True, timeout=60)
        lib = ctypes.CDLL(str(path))
        for case in cases:
            function = getattr(lib, f"test_{case}")
            function.argtypes = (ctypes.c_uint32,) * 3
            function.restype = ctypes.c_uint32
            for values in inputs(args.seed, case, args.inputs):
                result = function(*values)
                other = answers.setdefault((case, values), result)
                if other != result:
                    raise ValueError(f"reference disagreement {cc} test_{case}{values}: {other} vs {result}")
    return answers


def load_image(arch, image, cases):
    kind, mode, machine = MODES[arch]
    cpu = uc.Uc(kind, mode)
    size = 65536 if arch == "i386-16" else 4 * 1024 * 1024
    stop, stack = size * 3 // 4, size - 1024
    cpu.mem_map(0, size)
    with image.open("rb") as stream:
        elf = ELFFile(stream)
        if elf["e_machine"] != machine:
            raise ValueError(f"incorrect ELF architecture for {arch}")
        for section in elf.iter_sections():
            if section["sh_flags"] & 2 and section["sh_size"]:
                if section["sh_addr"] + section["sh_size"] >= stop:
                    raise ValueError(f"{arch} image exceeds test memory, reduce --batch")
                cpu.mem_write(section["sh_addr"], section.data())
        symbols = elf.get_section_by_name(".symtab")
        entries = {case: symbols.get_symbol_by_name(f"test_{case}")[0]["st_value"] for case in cases}
    return cpu, entries, stop, stack


def compare(args, src, cases, expected, arch, driver):
    flags = [args.rnqcc.resolve(), "--target", arch + "-linux", "--internal-cpp",
             "-ffreestanding", "-c", "-" + driver[-2:]]
    flags.append("--native-elf" if driver.startswith("native") else "-fintegrated-as")
    if arch == "i386-16":
        flags.append("-mregparm=3")
    if arch == "riscv64":
        flags.append("-mgeneral-regs-only")
    obj, image = src.with_suffix(".o"), src.with_suffix(".elf")
    subprocess.run([*flags, src, "-o", obj], check=True, timeout=60)
    subprocess.run(["ld.lld", "--no-relax", "-T", src.parent / "layout.ld",
                    "-e", f"test_{cases.start}", obj, "-o", image], check=True, timeout=30)
    cpu, entries, stop, stack = load_image(arch, image, cases)
    for (case, values), result in expected.items():
        try:
            actual = execute(cpu, arch, entries[case], values, stop=stop, stack=stack) & 0xffffffff
        except RuntimeError as exc:
            raise ValueError(f"{arch} {driver} test_{case}{values}: {exc}") from exc
        if result != actual:
            raise ValueError(f"{arch} {driver} test_{case}{values}: "
                             f"expected {result:#010x}, got {actual:#010x}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--reference", action="append", help="host compiler, repeat for consensus")
    parser.add_argument("--target", choices=MODES, action="append")
    parser.add_argument("--driver", choices=["O0", "O2", "native-O0", "native-O2"], action="append")
    parser.add_argument("--seed", type=int, default=32891)
    parser.add_argument("--first", type=int, default=0)
    parser.add_argument("--cases", type=int, default=32)
    parser.add_argument("--batch", type=int, default=3)
    parser.add_argument("--inputs", type=int, default=48)
    args = parser.parse_args()
    if min(args.cases, args.batch, args.inputs) < 1 or args.first < 0:
        parser.error("case count, input count and batch size must be positive and first non-negative")
    args.target = args.target or list(MODES)
    args.driver = args.driver or ["O0", "O2"]
    args.reference = args.reference or ["cc"]
    count = 0
    for first in range(args.first, args.first + args.cases, args.batch):
        cases = range(first, min(first + args.batch, args.first + args.cases))
        work = Path(tempfile.mkdtemp(prefix="rnqcc-diff-"))
        try:
            (work / "layout.ld").write_text(LAYOUT)
            src = work / f"seed{args.seed}_{first}.c"
            src.write_text(PRELUDE + "\n".join(generate(args.seed, case) for case in cases))
            expected = reference(args, src, cases)
            for arch in args.target:
                for driver in args.driver:
                    compare(args, src, cases, expected, arch, driver)
                    count += len(expected)
        except Exception as exc:
            raise SystemExit(f"FAIL --seed {args.seed} --first {first} --cases {len(cases)} "
                             f"--inputs {args.inputs} in {work}\n{exc}") from exc
        shutil.rmtree(work)
    print(f"PASS {count} executions, {args.cases} programs, seed {args.seed}, "
          f"targets {','.join(args.target)}, modes {','.join(args.driver)}, "
          f"reference {','.join(args.reference)}")


if __name__ == "__main__":
    main()

