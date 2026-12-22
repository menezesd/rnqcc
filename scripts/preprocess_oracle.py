#!/usr/bin/env python3
"""Compare internal #if evaluation against the host C preprocessor."""

import argparse
import random
import subprocess
import tempfile
from pathlib import Path


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", default="target/debug/rnqcc")
    parser.add_argument("--cc", default="cc")
    args = parser.parse_args()

    values = [
        "0", "1", "-1", "0xffffffff", "0x80000000", "0xffffffffffffffff",
        "2147483648", "4294967295", "1U", "1UL", "'a'", "u'a'", "U'a'", "L'a'",
        r"'\200'", r"'\377'", r"'\0\377'",
    ]
    operators = ["<", ">", "==", "+", "-", "*", "/", "%", ">>", "&", "|", "^"]
    expressions = []
    for left in values:
        for right in values:
            for operator in operators:
                if operator in ("/", "%") and right == "0":
                    continue
                if operator == ">>" and (left in ("-1", r"'\200'", r"'\377'") or right not in ("0", "1", "1U", "1UL")):
                    continue
                # Large signed arithmetic can overflow intmax_t and is undefined.
                if operator == "*" and left in ("0xffffffff", "4294967295") and right in ("0xffffffff", "4294967295"):
                    continue
                expressions.append(f"({left} {operator} {right})")

    rng = random.Random(20261205)
    leaves = ["0", "1", "-1", "3", "-4", "1U", "0xffffffffffffffffUL", "u'A'", "L'A'"]

    def nested(depth: int) -> str:
        if depth == 0:
            return rng.choice(leaves)
        a, b, c = nested(depth - 1), nested(depth - 1), nested(depth - 1)
        return rng.choice([
            f"(1 ? {a} : {b})", f"(0 ? {a} : {b})", f"({a} ? {b} : {c})",
            f"({a} + {b})", f"({a} & {b})", f"({a} || {b})", f"({a} && {b})",
        ])

    expressions.extend(f"({nested(3)}) < 0" for _ in range(1024))
    expressions.extend([
        "(1 ? -1 : (1U / 0)) < 0",
        "(0 ? (1U / 0) : -1) < 0",
        "(1 ? -1 : (0 ? 1 : (1U / 0))) < 0",
        "(0 && (1 / 0)) || (1 ? 1 : (1 / 0))",
    ])

    source = "".join(
        f"#if {expr}\nint case_{i} = 1;\n#else\nint case_{i} = 0;\n#endif\n"
        for i, expr in enumerate(expressions)
    )
    with tempfile.TemporaryDirectory(prefix="rnqcc-pp-oracle-") as directory:
        path = Path(directory) / "expressions.c"
        path.write_text(source, encoding="utf-8")
        commands = [
            [args.cc, "-E", "-P", str(path)],
            [args.rnqcc, "--internal-cpp", "-nostdinc", "-E", "-P", str(path)],
        ]
        outputs = []
        for command in commands:
            result = subprocess.run(command, capture_output=True, text=True, check=False)
            if result.returncode:
                raise SystemExit(f"{' '.join(command)} failed:\n{result.stderr}")
            outputs.append({line.strip() for line in result.stdout.splitlines() if line.strip()})

    if outputs[0] != outputs[1]:
        differences = sorted(outputs[0] ^ outputs[1])
        for line in differences[:20]:
            index = int(line.split("_")[1].split()[0])
            print(f"{expressions[index]}: {line}")
        raise SystemExit(f"preprocessor oracle failed: {len(differences)} differing lines")
    print(f"preprocessor oracle passed: {len(expressions)} expressions")


if __name__ == "__main__":
    main()
