#!/usr/bin/env python3
"""Compare hexadecimal float and double literal bits with the host compiler."""

import argparse
import random
import subprocess
import tempfile
from pathlib import Path


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", default="target/debug/rnqcc")
    parser.add_argument("--cc", default="cc")
    parser.add_argument("--cases", type=int, default=150)
    args = parser.parse_args()
    if args.cases < 1:
        parser.error("--cases must be positive")

    floats = [
        "0x1.000001p0f", "0x1.0000010000000001p0f", "0x1p-149f",
        "0x1p-150f", "0x1.000001p-150f", "0x1.fffffep127f", "0x1.ffffffp127f",
    ]
    doubles = [
        "0x1.00000000000008p0", "0x1.0000000000000800000000000001p0",
        "0x1p-1074", "0x1p-1075", "0x1.00000001p-1075",
        "0x1.fffffffffffffp1023", "0x1.fffffffffffff8p1023",
    ]
    rng = random.Random(44661)
    for _ in range(args.cases):
        digits = "".join(rng.choice("0123456789abcdef") for _ in range(rng.randrange(1, 40)))
        leading = rng.choice("0123456789abcdef")
        floats.append(f"0x{leading}.{digits}p{rng.randrange(-160, 130):+d}f")
        doubles.append(f"0x{leading}.{digits}p{rng.randrange(-1085, 1026):+d}")

    lines = [
        "extern int printf(const char *, ...);",
        "union F { float value; unsigned int bits; };",
        "union D { double value; unsigned long bits; };",
        "static float floats[] = { " + ", ".join(floats) + " };",
        "static double doubles[] = { " + ", ".join(doubles) + " };",
        "int main(void) { union F f; union D d;",
        'for (int i=0; i<sizeof floats/sizeof floats[0]; ++i) { f.value=floats[i]; printf("%08x\\n", f.bits); }',
        'for (int i=0; i<sizeof doubles/sizeof doubles[0]; ++i) { d.value=doubles[i]; printf("%016lx\\n", d.bits); }',
        "return 0; }",
    ]
    with tempfile.TemporaryDirectory(prefix="rnqcc-hex-float-oracle-") as directory:
        root = Path(directory)
        source = root / "hex.c"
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
        literals = floats + doubles
        for index, (expected, actual) in enumerate(zip(*outputs)):
            if expected != actual:
                print(f"{literals[index]}: expected {expected}, got {actual}")
        raise SystemExit("hexadecimal floating literal oracle failed")
    print(f"hexadecimal floating literal oracle passed: {len(floats)} float and {len(doubles)} double literals")


if __name__ == "__main__":
    main()
