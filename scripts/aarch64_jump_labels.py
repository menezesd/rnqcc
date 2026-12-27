#!/usr/bin/env python3
"""Check the arm64 ELF relocations produced by GNU asm goto static keys."""
import argparse
from collections import Counter
from pathlib import Path
import os
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "tests/fixtures/linux_arm64/jump-labels.c"
EXPECTED = Counter([("toggle", -4), ("toggle", 0), ("toggle", 1), ("table", 41)])


def check_object(obj, readelf):
    lines = subprocess.check_output([readelf, "-Wr", obj], text=True).splitlines()
    inside = False
    rows = {}
    for line in lines:
        if line.startswith("Relocation section "):
            inside = "'.rela__jump_table'" in line
        if not inside or "R_AARCH64_" not in line:
            continue
        match = re.fullmatch(
            r"\s*(\w+)\s+\w+\s+(R_AARCH64_\w+)\s+\w+\s+(\S+)\s+([+-])\s+(\w+)\s*", line
        )
        if not match:
            raise ValueError(f"{obj}: unrecognized relocation {line}")
        offset, kind, symbol, sign, addend = match.groups()
        index = int(offset, 16)
        if index in rows:
            raise ValueError(f"{obj}: duplicate relocation at {index:#x}")
        rows[index] = kind, symbol, int(sign + addend, 16)
    keys = []
    sites = set()
    if not rows or len(rows) % 3:
        raise ValueError(f"{obj}: expected three relocations per jump-table entry, got {rows}")
    for base in range(0, len(rows) // 3 * 16, 16):
        code, target, key = (rows[base + off] for off in (0, 4, 8))
        if (code[0], target[0], key[0]) != (
            "R_AARCH64_PREL32", "R_AARCH64_PREL32", "R_AARCH64_PREL64"
        ):
            raise ValueError(f"{obj}: malformed entry at {base:#x}: {code}, {target}, {key}")
        if code == target or code in sites or code[2] % 4 or target[2] % 4:
            raise ValueError(f"{obj}: invalid patch site or target {code}, {target}")
        sites.add(code)
        keys.append(key[1:])
    return Counter(keys)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--clang", default="clang")
    parser.add_argument("--readelf", default="llvm-readelf")
    parser.add_argument("--kernel", type=Path, help="configured Linux build with STATIC_KEYS_SELFTEST")
    args = parser.parse_args()
    # The distribution invokes this script from its Kbuild environment.
    # Exercise the normal driver, including its internal CPP and assembler.
    os.environ.pop("RNQCC_LINUX_CC", None)
    os.environ.pop("RNQCC_LINUX_CC_LOG", None)
    with tempfile.TemporaryDirectory(prefix="rnqcc-jump-") as temp:
        for opt in ("-O0", "-O2"):
            for flags in ([], ["-fintegrated-as", "--internal-cpp"]):
                obj = Path(temp) / "keys.o"
                command = [args.rnqcc, "--target", "aarch64-linux", "-ffreestanding", opt]
                if flags:
                    subprocess.run([*command, *flags, "-c", SOURCE, "-o", obj], check=True)
                else:
                    asm = obj.with_suffix(".s")
                    subprocess.run([*command, "-S", SOURCE, "-o", asm], check=True)
                    subprocess.run([args.clang, "--target=aarch64-linux-gnu", "-c", asm,
                                    "-o", obj], check=True)
                keys = check_object(obj, args.readelf)
                if keys != EXPECTED:
                    raise ValueError(f"wrong static keys or branch bits: {keys} != {EXPECTED}")
                print("PASS arm64 jump labels", opt, *flags)
    if args.kernel:
        config = (args.kernel / ".config").read_text().splitlines()
        for name in ("JUMP_LABEL", "STATIC_KEYS_SELFTEST", "BUG"):
            if f"CONFIG_{name}=y" not in config:
                raise ValueError(f"expected CONFIG_{name}=y")
        keys = check_object(args.kernel / "kernel/jump_label.o", args.readelf)
        for symbol, addend in keys:
            if (symbol, addend ^ 1) in keys:
                break
        else:
            raise ValueError(f"expected both branch bits for a kernel key, got {keys}")
        print(f"PASS Linux static-key self-test object, {sum(keys.values())} entries")


if __name__ == "__main__":
    main()

