#!/usr/bin/env python3
"""Audit compiler commands recorded by Linux Kbuild for the boot fixtures."""
import argparse
from collections import Counter
from pathlib import Path
import re


def kernel_commands(tree, target):
    for path in sorted(tree.rglob(".*.cmd")):
        if not path.name.endswith((".o.cmd", ".s.cmd")):
            continue
        with path.open(errors="replace") as stream:
            saved = stream.readline().strip()
        match = re.match(r"(?:saved)?cmd_(\S+)\s*:=\s*(\S+)\s+(.*)", saved)
        if not match:
            continue
        obj, cc, flags = match.groups()
        inputs = re.findall(r"(?:^|\s)([\w+./-]+\.c)(?=\s|$)", flags)
        if not inputs or not re.search(r"(?:^|\s)-(?:S|c)(?:\s|$)", flags):
            continue
        # Kbuild runs these utilities on the build host. scripts/mod/empty.o
        # and the generated offsets still use the target compiler.
        if obj.startswith(("scripts/dtc/", "scripts/kconfig/", "arch/x86/tools/", "tools/")) or obj in {
            "scripts/mod/modpost.o", "scripts/mod/sumversion.o", "scripts/mod/file2alias.o",
            "scripts/mod/symsearch.o", "scripts/selinux/genheaders/genheaders.o",
        }:
            continue
        if Path(cc).name != "rnqcc":
            raise SystemExit(f"{path}: target C input {inputs[-1]} compiled with {cc}")
        mode = target
        if target == "x86_64":
            for width in re.findall(r"(?:^|\s)-m(16|32|64)(?=\s|$)", flags):
                mode = {"16": "code16", "32": "i386", "64": "x86_64"}[width]
        if not (tree / obj).is_file():
            raise SystemExit(f"Missing Kbuild output {obj}")
        yield mode, inputs[-1], obj


def audit(tree, target, report):
    records = list(kernel_commands(tree, target))
    counts = Counter(mode for mode, _, _ in records)
    if not counts[target] or not any(src == "init/main.c" for _, src, _ in records):
        raise SystemExit(f"Missing {target} target compiler records in {tree}")
    if target == "x86_64":
        # A successful bzImage link alone cannot tell us who compiled setup.
        if not any(mode == "code16" and src == "arch/x86/boot/main.c"
                   for mode, src, _ in records):
            raise SystemExit("Missing real-mode setup compiler records")
        if not any(mode == "x86_64" and src == "arch/x86/boot/compressed/error.c"
                   for mode, src, _ in records):
            raise SystemExit("Missing x86-64 decompressor compiler records")
    report.write_text("target\tsource\toutput\n" + "".join(
        "\t".join(record) + "\n" for record in records
    ))
    print(f"Verified {len(records)} rnqcc target C commands in Kbuild, {dict(counts)}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tree", type=Path)
    parser.add_argument("target", choices=("x86_64", "aarch64", "riscv64"))
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    audit(args.tree, args.target, args.report)


if __name__ == "__main__":
    main()
