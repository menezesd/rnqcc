#!/usr/bin/env python3
"""Compile Linux arm64 library files and run three under QEMU.

Use a prepared arm64 kernel source tree (in-tree defconfig and generated
headers). Clang preprocesses the kernel sources and assembles rnqcc output.
"""

import argparse
import tempfile
from pathlib import Path

from aarch64_linux_abi_oracle import ROOT, run


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("linux", type=Path)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--clang", default="clang")
    parser.add_argument("--lld", default="ld.lld")
    parser.add_argument("--qemu", default="qemu-system-aarch64")
    args = parser.parse_args()
    tree = args.linux.resolve()
    fixture = ROOT / "tests/fixtures/linux_arm64"
    cc = [args.clang, "--target=aarch64-linux-gnu"]
    cpp = ["-nostdinc", "-D__KERNEL__", "-fshort-wchar", "-O2", "-std=gnu11"]
    for suffix in ("", "/generated", "/uapi", "/generated/uapi"):
        for base in ("arch/arm64/include", "include"):
            cpp.append(f"-I{tree}/{base}{suffix}")
    for header in ("compiler-version", "kconfig", "compiler_types"):
        cpp.extend(["-include", f"linux/{header}.h"])
    with tempfile.TemporaryDirectory(prefix="rnqcc-linux-") as d:
        tmp = Path(d)
        run([*cc, "-c", str(fixture / "start.s"), "-o", str(tmp / "start.o")], 30)
        run(
            [
                *cc,
                "-O2",
                "-mstrict-align",
                "-ffreestanding",
                "-c",
                str(fixture / "algorithms.c"),
                "-o",
                str(tmp / "algorithms.o"),
            ],
            30,
        )
        algorithms = ("sort", "list_sort", "bsearch")
        files = (
            *algorithms,
            "string",
            "vsprintf",
            "ctype",
            "cmdline",
            "hexdump",
            "find_bit",
            "rbtree",
            "argv_split",
            "kstrtox",
            "string_helpers",
            "bitmap",
        )
        for name in files:
            run(
                [
                    *cc,
                    *cpp,
                    f'-DKBUILD_MODNAME="{name}"',
                    f'-DKBUILD_MODFILE="lib/{name}"',
                    f"-D__KBUILD_MODNAME=kmod_{name}",
                    "-E",
                    str(tree / f"lib/{name}.c"),
                    "-o",
                    str(tmp / f"{name}.i"),
                ],
                30,
            )
        for flags in ([], ["--optimize"]):
            for name in files:
                asm = str(tmp / f"{name}.s")
                run(
                    [
                        str(args.rnqcc.resolve()),
                        "--target",
                        "aarch64-linux",
                        "-fshort-wchar",
                        *flags,
                        "-S",
                        str(tmp / f"{name}.i"),
                        "-o",
                        asm,
                    ],
                    120,
                )
                run([*cc, "-c", asm, "-o", str(tmp / f"{name}.o")], 30)
            # Link only the algorithms exercised by the freestanding harness.
            objects = [
                str(tmp / f"{n}.o") for n in ("start", "algorithms", *algorithms)
            ]
            elf = tmp / "test.elf"
            run(
                [
                    args.lld,
                    "-flavor",
                    "gnu",
                    "-m",
                    "aarch64elf",
                    "-Ttext=0x40200000",
                    "-e",
                    "_start",
                    *objects,
                    "-o",
                    str(elf),
                ],
                30,
            )
            run(
                [
                    args.qemu,
                    "-machine",
                    "virt",
                    "-cpu",
                    "cortex-a57",
                    "-m",
                    "128M",
                    "-nographic",
                    "-semihosting-config",
                    "enable=on,target=native",
                    "-device",
                    f"loader,file={elf},cpu-num=0",
                ],
                30,
            )
            mode = "optimized" if flags else "default"
            print(
                f"Linux arm64 ({mode}): {len(files)} compiled, {len(algorithms)} passed in QEMU"
            )


if __name__ == "__main__":
    main()
