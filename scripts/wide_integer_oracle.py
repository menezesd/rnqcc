#!/usr/bin/env python3
"""Compare 128-bit static integer expressions with the host C compiler."""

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

    values = [
        "(I)-1", "(I)-3", "(I)1", "((I)1 << 90)", "-((I)1 << 90)",
        "(U)0", "(U)1", "~(U)0", "((U)1 << 100)",
        "(long)-1", "(unsigned long)1", "(unsigned int)0xffffffffU",
    ]
    operators = ["+", "-", "&", "|", "^", "<", ">", "<=", ">=", "==", "!="]
    rng = random.Random(71427)
    expressions = [
        "1UL - 0xffffffffU",
        "~0U",
        "0U - 1U",
        "0xffffffffU == -1",
        "(0U - 1U) >> 31",
        "1 ? -1 : 1UL",
        "0 ? 1UL : -1",
        "(1 ? -1 : 1U) < 0",
    ]
    expressions.extend(f"({rng.choice(values)}) {rng.choice(operators)} ({rng.choice(values)})" for _ in range(args.cases))
    for _ in range(64):
        then_value, else_value = rng.choice(values), rng.choice(values)
        expressions.append(f"({rng.randrange(2)} ? ({then_value}) : ({else_value}))")
    for _ in range(64):
        left = rng.randrange(-(1 << 48), 1 << 48)
        right = rng.choice([rng.randrange(1, 1 << 48), -rng.randrange(1, 1 << 48)])
        expressions.append(f"((I){left}) {rng.choice(['*', '/', '%'])} ((I){right})")
    lines = [
        "extern int printf(const char *, ...);",
        "typedef __int128 I; typedef unsigned __int128 U;",
        "static U array[] = { 0, ((U)1 << 100) | 5, ~(U)0 };",
    ]
    for expr, expected in unary_constants(args.cases):
        lines.append(f'_Static_assert((long long)({expr}) == {expected}LL, "{expr}");')
        expressions.extend([expr, f"(I)({expr}) < 0", f"((U)({expr}) >> 32)"])
    lines.extend(f"static U value_{index} = (U)({expr});" for index, expr in enumerate(expressions))
    lines.append("int main(void) {")
    lines.append('for (int i = 0; i < 3; ++i) printf("%016lx%016lx\\n", (unsigned long)(array[i] >> 64), (unsigned long)array[i]);')
    lines.extend(
        f'printf("%016lx%016lx\\n", (unsigned long)(value_{index} >> 64), (unsigned long)value_{index});'
        for index in range(len(expressions))
    )
    lines.append("return 0; }")

    with tempfile.TemporaryDirectory(prefix="rnqcc-wide-oracle-") as directory:
        root = Path(directory)
        source = root / "wide.c"
        source.write_text("\n".join(lines), encoding="utf-8")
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
                expression = "array initializer" if index < 3 else expressions[index - 3]
                print(f"{expression}: expected {expected}, got {actual}")
        raise SystemExit("wide integer oracle failed")
    print(f"wide integer oracle passed: {len(expressions)} expressions and 3 array elements")


if __name__ == "__main__":
    main()
