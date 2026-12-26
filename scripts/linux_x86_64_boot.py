#!/usr/bin/env python3
"""Compile selected Linux x86-64 objects, probe all C inputs, or boot a bzImage.

Use a trusted, in-tree LLVM build. Kbuild performs the separate bzImage
link. See docs/codegen-checks.md for the steps and configuration.
"""

import argparse
import subprocess
import tempfile
from pathlib import Path

from linux_kbuild import ROOT, build, run

FIXTURE = ROOT / "tests/fixtures/linux_x86_64"


def assemble(src, out):
    run("clang", "--target=x86_64-linux-gnu", "-c", src, "-o", out)


def compile_c(cc, src, out, optimize):
    asm = out.with_suffix(".s")
    run(
        cc,
        "--target",
        "x86_64-linux",
        "-ffreestanding",
        "-fshort-wchar",
        *(["--optimize"] if optimize else []),
        "-S",
        src,
        "-o",
        asm,
    )
    assemble(asm, out)


def boot(tree, tmp, cc, image, qemu):
    compile_c(cc, FIXTURE / "init.c", tmp / "main.o", True)
    assemble(FIXTURE / "init.s", tmp / "start.o")
    run(
        "ld.lld",
        "-m",
        "elf_x86_64",
        "-static",
        "-o",
        "init",
        "start.o",
        "main.o",
        cwd=tmp,
    )
    (tmp / "init.list").write_text("file /init init 755 0 0\n")
    with (tmp / "init.cpio").open("wb") as out:
        subprocess.run(
            [tree / "usr/gen_init_cpio", "init.list"], cwd=tmp, stdout=out, check=True
        )
    log = run(
        qemu,
        "-m",
        "512M",
        "-icount",
        "shift=3",
        "-display",
        "none",
        "-serial",
        "stdio",
        "-monitor",
        "none",
        "-no-reboot",
        "-kernel",
        image,
        "-initrd",
        tmp / "init.cpio",
        "-append",
        "console=ttyS0 earlyprintk=serial,ttyS0,115200 panic=1 rdinit=/init",
        timeout=90,
    )
    print(log, end="")
    if (
        "rnqcc: x86_64 PID 1 passed" not in log
        or "reboot: Restarting system" not in log
    ):
        raise RuntimeError("x86-64 PID 1 or reboot check failed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tree", type=Path)
    parser.add_argument("objects", nargs="*", type=Path)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--qemu", default="qemu-system-x86_64")
    parser.add_argument("-j", type=int, default=4)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--output", type=Path, help="write selected objects to a new directory"
    )
    mode.add_argument(
        "--probe", action="store_true", help="compile all C archive members"
    )
    mode.add_argument("--kernel", type=Path, help="boot an existing bzImage")
    args = parser.parse_args()
    if args.j < 1 or (args.objects and not args.output):
        parser.error("use positive -j and pass object names only with --output")
    tree = args.tree.resolve()
    cc = args.rnqcc.resolve()
    with tempfile.TemporaryDirectory(prefix="rnqcc-x86-") as directory:
        tmp = Path(directory)
        if args.kernel:
            return boot(tree, tmp, cc, args.kernel.resolve(), args.qemu)
        available = {
            Path(p)
            for archive in ("vmlinux.a", "arch/x86/lib/lib.a", "lib/lib.a")
            for p in run("llvm-ar", "t", archive, cwd=tree).splitlines()
            if (tree / Path(p).with_suffix(".c")).is_file()
        }
        objects = (
            sorted(available)
            if args.probe
            else args.objects
            or [Path(f"lib/{name}.o") for name in ("sort", "list_sort", "bsearch")]
        )
        if not objects or set(objects) - available or len(set(objects)) != len(objects):
            parser.error("need distinct C objects from the kernel archives")
        if args.output:
            tmp = args.output.resolve()
            tmp.mkdir(parents=True, exist_ok=False)
        if len(build(tree, tmp, cc, objects, args.j, True, compile_c)) != len(objects):
            raise SystemExit(1)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error)) from error
