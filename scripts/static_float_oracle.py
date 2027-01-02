#!/usr/bin/env python3
"""Compare floating-point constant evaluation and wide conversions with the host C compiler."""

import argparse
import random
import subprocess
import tempfile
from pathlib import Path

from unary_constants import unary_constants


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", default="target/debug/rnqcc")
    parser.add_argument("--cc", default="cc")
    parser.add_argument("--cases", type=int, default=150)
    args = parser.parse_args()
    if args.cases < 1:
        parser.error("--cases must be positive")

    expressions = [
        "18446744073709551615UL + 0.0",
        "0.0f + 18446744073709551615UL",
        "(float)9223372586610589697UL",
        "1 ? 9223372586610589697UL : 0.0f",
        "-16777216.0f - 1.0f",
        "(_Bool)0.5",
        "!-0.0",
        "(double)(unsigned __int128)-1",
        "(float)((unsigned __int128)1 << 100)",
        "(double)-((__int128)1 << 100)",
        "(unsigned __int128)-1 + 0.0",
        "1 ? (unsigned __int128)-1 : 0.0",
        "((unsigned __int128)1 << 100) ? 1.0 : 2.0",
        "(((unsigned __int128)1 << 64) == 0) ? 1.0 : 2.0",
        "!((unsigned __int128)1 << 64)",
        "(_Bool)((unsigned __int128)1 << 64)",
    ]
    rng = random.Random(91631)
    for _ in range(args.cases):
        value = rng.randrange(1 << 63, 1 << 64)
        expressions.append(rng.choice([
            f"(float){value}UL",
            f"(1 ? {value}UL : 0.0f)",
            f"({value}UL + 0.0f)",
            f"(0.0 + {value}UL)",
        ]))
        operand = rng.randrange(1, 1 << 25)
        expressions.append(f"(-{operand}.0f {rng.choice(['+', '-', '*'])} {rng.randrange(1, 10)}.0f)")
        high, low = rng.getrandbits(64), rng.getrandbits(64)
        wide = f"(((unsigned __int128){high}UL << 64) | {low}UL)"
        expressions.append(rng.choice([wide, f"(double){wide}", f"(float){wide}", f"({wide} + 0.0)"]))
        expressions.append(f"({wide} > ((unsigned __int128){rng.getrandbits(64)}UL << 64))")
        signed = f"-(((__int128){high & ((1 << 63) - 1)}UL << 64) | {low}UL)"
        expressions.append(rng.choice([f"(double)({signed})", f"(float)({signed})"]))

    for expr, _ in unary_constants(args.cases):
        expressions.extend([expr, f"(float)({expr})", f"(({expr}) > 0 ? ({expr}) : -0.5)"])

    runtime_values = [(rng.getrandbits(64), rng.getrandbits(64)) for _ in range(min(args.cases, 64))]
    float_values = [
        f"{'-' if rng.randrange(2) else ''}0x1.{rng.getrandbits(52):013x}p{rng.randrange(126)}"
        for _ in range(min(args.cases, 64))
    ]
    labels = expressions + [
        f"runtime {kind} conversion of 0x{high:016x}{low:016x}"
        for high, low in runtime_values
        for kind in ("unsigned double", "unsigned float", "signed double", "signed float")
    ]
    labels.extend(f"runtime {kind} conversion of {value}" for value in float_values for kind in ("signed", "unsigned"))
    source_text = (
        "extern int printf(const char *, ...);\n"
        "union D { double value; unsigned long bits; };\n"
        "static volatile double values[] = {" + ",".join(expressions) + "};\n"
        "static volatile unsigned long words[][2] = {"
        + ",".join(f"{{{high}UL,{low}UL}}" for high, low in runtime_values) + "};\n"
        "static volatile double inputs[] = {" + ",".join(float_values) + "};\n"
        "int main(void) { union D d; "
        "for (int i = 0; i < sizeof values / sizeof values[0]; ++i) { "
        'd.value = values[i]; printf("%016lx\\n", d.bits); } '
        "for (int i = 0; i < sizeof words / sizeof words[0]; ++i) { "
        "unsigned __int128 u = ((unsigned __int128)words[i][0] << 64) | words[i][1]; "
        "__int128 s = (__int128)u; "
        'd.value = (double)u; printf("%016lx\\n", d.bits); '
        'd.value = (float)u; printf("%016lx\\n", d.bits); '
        'd.value = (double)s; printf("%016lx\\n", d.bits); '
        'd.value = (float)s; printf("%016lx\\n", d.bits); } '
        "for (int i = 0; i < sizeof inputs / sizeof inputs[0]; ++i) { "
        "double x = inputs[i]; __int128 s = (__int128)x; "
        "unsigned __int128 u = (unsigned __int128)(x < 0 ? -x : x); "
        'printf("%016lx%016lx\\n", (unsigned long)(s >> 64), (unsigned long)s); '
        'printf("%016lx%016lx\\n", (unsigned long)(u >> 64), (unsigned long)u); } return 0; }\n'
    )
    with tempfile.TemporaryDirectory(prefix="rnqcc-static-float-oracle-") as directory:
        root = Path(directory)
        source = root / "static-float.c"
        source.write_text(source_text, encoding="utf-8")
        outputs = []
        for compiler, flags, name in [
            (args.cc, [], "host"),
            (args.rnqcc, ["--internal-cpp", "-nostdinc", "--optimize"], "rnqcc"),
        ]:
            executable = root / name
            result = subprocess.run([compiler, *flags, str(source), "-o", str(executable)], capture_output=True, text=True, timeout=60, check=False)
            if result.returncode:
                raise SystemExit(f"{name} compilation failed:\n{result.stderr}")
            result = subprocess.run([str(executable)], capture_output=True, text=True, timeout=30, check=False)
            if result.returncode:
                raise SystemExit(f"{name} execution failed: {result.returncode}\n{result.stderr}")
            outputs.append(result.stdout.splitlines())

    if outputs[0] != outputs[1]:
        for index, (expected, actual) in enumerate(zip(*outputs)):
            if expected != actual:
                print(f"{labels[index]}: expected {expected}, got {actual}")
        raise SystemExit("static floating-point oracle failed")
    print(f"floating-point oracle passed: {len(expressions)} static expressions and {len(labels) - len(expressions)} runtime conversions")


if __name__ == "__main__":
    main()
