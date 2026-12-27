#!/usr/bin/env python3
"""Compile selected Linux x86-64 objects, probe all C inputs, or boot a bzImage.

Use a trusted, in-tree LLVM build. Kbuild performs the separate bzImage
link. See docs/codegen-checks.md for the steps and configuration.
"""

import argparse
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

from linux_kbuild import ROOT, build, compile_flags, run

FIXTURE = ROOT / "tests/fixtures/linux_x86_64"


def assemble(src, out):
    run("clang", "--target=x86_64-linux-gnu", "-c", src, "-o", out)


def compile_c(cc, src, out, optimize, kernel=False):
    asm = out.with_suffix(".s")
    run(
        cc,
        "--target",
        "x86_64-linux",
        "-ffreestanding",
        "-fshort-wchar",
        *(["-mcmodel=kernel"] if kernel else []),
        *(["--optimize"] if optimize else []),
        "-S",
        src,
        "-o",
        asm,
    )
    assemble(asm, out)


def boot(tree, tmp, cc, image, qemu):
    # Exercise the internal preprocessor and integrated assembler for PID 1
    # as well as for Kbuild. The .s startup file needs no preprocessing.
    for src, obj in (("init.c", "main.o"), ("init.s", "start.o")):
        run(cc, "--target", "x86_64-linux", "--internal-cpp", "-fintegrated-as",
            "-ffreestanding", "-O2", "-c", FIXTURE / src, "-o", tmp / obj)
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


def extra_objects(tree):
    # The timestamp is linked after vmlinux.a. The vDSO and decompressor
    # have their own links. Exclude the -m16 setup program and host tools.
    yield Path("init/version-timestamp.o")
    for directory in ("arch/x86/entry/vdso", "arch/x86/boot/compressed"):
        for path in (tree / directory).glob("*.o"):
            obj = path.relative_to(tree)
            if path.with_suffix(".c").is_file() and "-m64" in compile_flags(tree, obj):
                yield obj


def compile_objects(tree, tmp, cc, objects, jobs):
    def compile_member(cc, src, out, optimize):
        flags = compile_flags(tree, out.relative_to(tmp))
        # vDSO flags can override the earlier kernel model with -mcmodel=small.
        model = next((f for f in reversed(flags) if f.startswith("-mcmodel=")), None)
        compile_c(cc, src, out, optimize, model == "-mcmodel=kernel")

    if len(build(tree, tmp, cc, objects, jobs, True, compile_member)) != len(objects):
        raise SystemExit(1)


def relink(tree, tmp, cc, objects, jobs):
    # The vDSO link regenerates vdso-image-64.c. In turn, vmlinux changes
    # the offsets used by the decompressor. Recompile any replaced objects
    # using the refreshed inputs and verify every final object byte for byte.
    pending = objects
    for attempt in range(4):
        if attempt:
            print("Rebuilding regenerated objects", *pending, flush=True)
            compile_objects(tree, tmp, cc, pending, jobs)
        for obj in pending:
            shutil.copyfile(tmp / obj, tree / obj)
        subprocess.run(
            [
                os.environ.get("MAKE", "make"),
                "ARCH=x86_64",
                "LLVM=1",
                f"-j{jobs}",
                "bzImage",
            ],
            cwd=tree,
            check=True,
        )
        pending = [
            obj
            for obj in objects
            if (tree / obj).read_bytes() != (tmp / obj).read_bytes()
        ]
        if not pending:
            print(f"Verified {len(objects)} rnqcc objects after Kbuild", flush=True)
            return
    raise RuntimeError(
        f"Kbuild keeps replacing {pending}. Check KBUILD_BUILD_TIMESTAMP and KBUILD_BUILD_VERSION."
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tree", type=Path)
    parser.add_argument("objects", nargs="*", type=Path)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--qemu", default="qemu-system-x86_64")
    parser.add_argument("-j", type=int, default=4)
    parser.add_argument(
        "--all",
        action="store_true",
        help="include all kernel, vDSO and compressed boot C objects",
    )
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument(
        "--relink",
        type=Path,
        help="install a previous --all output into a disposable build tree and relink it",
    )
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
    if args.all and (args.objects or args.kernel or args.relink):
        parser.error("--all requires --probe or --output without individual objects")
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
        if args.all or args.relink:
            available.update(extra_objects(tree))
        if args.relink:
            out = args.relink.resolve()
            if out == tree or not all((out / obj).is_file() for obj in available):
                parser.error(
                    "--relink needs a separate complete --all output directory"
                )
            return relink(tree, out, cc, sorted(available), args.j)
        objects = (
            sorted(available)
            if args.probe or args.all
            else args.objects
            or [Path(f"lib/{name}.o") for name in ("sort", "list_sort", "bsearch")]
        )
        if not objects or set(objects) - available or len(set(objects)) != len(objects):
            parser.error("need distinct C objects from the kernel archives")
        if args.output:
            tmp = args.output.resolve()
            tmp.mkdir(parents=True, exist_ok=False)
        compile_objects(tree, tmp, cc, objects, args.j)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error)) from error
