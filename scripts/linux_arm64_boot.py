#!/usr/bin/env python3
"""Rebuild selected C objects from a Clang Linux 6.6.1 arm64 tinyconfig
build with rnqcc, link a separate image, then run an rnqcc PID 1 in QEMU.

Requires an in-tree build with LLVM tools on PATH. Only use trusted kernel
trees, as this runs their sorttable and gen_init_cpio host programs.
"""

import argparse
import contextlib
import subprocess
import tempfile
from pathlib import Path

from linux_kbuild import ROOT, build, preprocess, run

FIXTURE = ROOT / "tests/fixtures/linux_arm64"
TARGET = "--target=aarch64-linux-gnu"


def compile_c(cc, src, out, optimize, *extra):
    asm = out.with_suffix(".s")
    run(
        cc,
        "--target",
        "aarch64-linux",
        "-fshort-wchar",
        "-ffreestanding",
        "-mgeneral-regs-only",
        *extra,
        *(["--optimize"] if optimize else []),
        "-S",
        src,
        "-o",
        asm,
    )
    run("clang", TARGET, "-march=armv8.5-a", "-c", asm, "-o", out)


VDSO = Path("arch/arm64/kernel/vdso")
WRAPPER = VDSO.parent / "vdso-wrap.o"


def vdso_symbols(dso):
    return {
        fields[2]: int(fields[0], 16)
        for line in run("llvm-nm", dso).splitlines()
        if len(fields := line.split()) == 3
        and fields[2] in ("VDSO_sigtramp", "__kernel_clock_gettime")
    }


def build_vdso(tree, tmp, cc, optimize):
    # This DSO is embedded by an assembly object and has its own link.
    # Its signal trampoline offset must agree with the kernel's signal.c.
    src = tree / VDSO
    out = tmp / VDSO
    out.mkdir(parents=True)
    obj = VDSO / "vgettimeofday.o"
    if not build(tree, tmp, cc, [obj], 1, optimize, compile_c):
        raise SystemExit(1)
    dso = out / "vdso.so.dbg"
    run(
        "ld.lld",
        "-EL",
        "-maarch64elf",
        "-z",
        "norelro",
        "-z",
        "noexecstack",
        "-shared",
        "-soname=linux-vdso.so.1",
        "--hash-style=sysv",
        "-Bsymbolic",
        "--no-undefined",
        "--build-id=sha1",
        "-n",
        "-T",
        src / "vdso.lds",
        tmp / obj,
        src / "note.o",
        src / "sigreturn.o",
        "-o",
        dso,
    )
    if " R_AARCH64_" in run("llvm-readelf", "-rW", dso):
        raise RuntimeError("unexpected dynamic relocation in arm64 vDSO")
    run("llvm-objcopy", "-S", dso, out / "vdso.so")
    generated = tmp / "include/generated"
    generated.mkdir(parents=True)
    offset = vdso_symbols(dso)["VDSO_sigtramp"]
    (generated / "vdso-offsets.h").write_text(
        f"#define vdso_offset_sigtramp 0x{offset:x}\n"
    )
    # Resolve the .incbin against the newly built DSO, leaving Kbuild intact.
    wrapped = tmp / WRAPPER.with_suffix(".s")
    preprocess(tree, WRAPPER, wrapped, suffix=".S")
    run("clang", TARGET, "-c", wrapped, "-o", tmp / WRAPPER, cwd=tmp)


def link(tree, tmp, archives, replacements):
    def members(archive):
        return [replacements.get(obj, tree / obj) for obj in archives[archive]]

    libs = []
    for i, lib in enumerate(("arch/arm64/lib/lib.a", "lib/lib.a")):
        out = tmp / f"lib{i}.a"
        run("llvm-ar", "rcs", out, *members(lib))
        libs.append(out)
    kernel = tmp / "vmlinux"
    run(
        "ld.lld",
        "-EL",
        "-maarch64elf",
        "-z",
        "norelro",
        "-z",
        "noexecstack",
        "--no-undefined",
        "--error-limit=0",
        "-X",
        "--build-id=sha1",
        "--orphan-handling=warn",
        "--script=arch/arm64/kernel/vmlinux.lds",
        "-o",
        kernel,
        *members("vmlinux.a"),
        replacements.get(Path("init/version-timestamp.o"), "init/version-timestamp.o"),
        "--start-group",
        *libs,
        "--end-group",
        cwd=tree,
    )
    run(tree / "scripts/sorttable", kernel)
    image = tmp / "Image"
    run(
        "llvm-objcopy",
        "-O",
        "binary",
        "-R",
        ".note",
        "-R",
        ".note.gnu.build-id",
        "-R",
        ".comment",
        "-S",
        kernel,
        image,
    )
    return image


def boot(tree, tmp, cc, image, qemu, smp):
    dso = (
        (tmp if (tmp / VDSO / "vdso.so.dbg").exists() else tree) / VDSO / "vdso.so.dbg"
    )
    offset = vdso_symbols(dso)["__kernel_clock_gettime"]
    compile_c(
        cc,
        FIXTURE / "init.c",
        tmp / "pid.o",
        False,
        f"-DVDSO_CLOCK_GETTIME=0x{offset:x}",
    )
    run("clang", TARGET, "-c", FIXTURE / "init.s", "-o", tmp / "crt.o")
    run(
        "ld.lld", "-m", "aarch64elf", "-static", "-o", "pid1", "crt.o", "pid.o", cwd=tmp
    )
    (tmp / "init.list").write_text("file /init pid1 755 0 0\n")
    with (tmp / "init.cpio").open("wb") as out:
        subprocess.run(
            [tree / "usr/gen_init_cpio", "init.list"], cwd=tmp, stdout=out, check=True
        )
    try:
        log = run(
            qemu,
            "-machine",
            "virt",
            "-cpu",
            "cortex-a57",
            "-smp",
            str(smp),
            "-m",
            "512M",
            "-nographic",
            "-no-reboot",
            "-kernel",
            image,
            "-initrd",
            tmp / "init.cpio",
            "-append",
            "console=ttyAMA0 earlycon=pl011,0x9000000 panic=1 rdinit=/init",
            timeout=30,
        )
    except subprocess.TimeoutExpired as error:
        log = (error.stdout or b"").decode(errors="replace")
        (tmp / "boot.log").write_text(log)
        raise RuntimeError(f"QEMU timed out\n{log[-3000:]}") from error
    (tmp / "boot.log").write_text(log)
    if (
        "rnqcc: reached userspace as PID 1" not in log
        or "rnqcc: vDSO clock_gettime passed" not in log
        or "reboot: Power down" not in log
        or (smp > 1 and f"smp: Brought up 1 node, {smp} CPUs" not in log)
    ):
        raise RuntimeError(log[-3000:])
    print("\n".join(log.splitlines()[-5:]))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tree", type=Path)
    parser.add_argument(
        "objects", nargs="*", type=Path, help="paths such as lib/sort.o"
    )
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--qemu", default="qemu-system-aarch64")
    parser.add_argument(
        "--smp", type=int, default=1, help="number of virtual CPUs to boot and verify"
    )
    parser.add_argument("--optimize", action="store_true")
    parser.add_argument(
        "--all", action="store_true", help="replace every C object in the final link"
    )
    parser.add_argument(
        "--keep-clang",
        type=Path,
        action="append",
        default=[],
        metavar="OBJECT",
        help="replace all C objects except these named Clang objects (repeatable)",
    )
    parser.add_argument(
        "--output", type=Path, help="keep objects and image in a new directory"
    )
    parser.add_argument(
        "--probe", action="store_true", help="compile only, default to all C files"
    )
    parser.add_argument("-j", type=int, default=4)
    args = parser.parse_args()
    if args.j < 1:
        parser.error("-j must be positive")
    if args.smp < 1:
        parser.error("--smp must be positive")
    tree = args.tree.resolve()
    cc = args.rnqcc.resolve()
    archives = {
        a: [Path(p) for p in run("llvm-ar", "t", a, cwd=tree).splitlines()]
        for a in ("vmlinux.a", "arch/arm64/lib/lib.a", "lib/lib.a")
    }
    available = {
        obj
        for members in archives.values()
        for obj in members
        if (tree / obj.with_suffix(".c")).is_file()
    }
    available.add(Path("init/version-timestamp.o"))
    if args.all and args.objects:
        parser.error("--all cannot be combined with individual objects")
    if args.keep_clang and (args.objects or args.all):
        parser.error(
            "--keep-clang selects a mixed build and cannot be combined with --all or objects"
        )
    if set(args.keep_clang) - available:
        parser.error(f"unknown Clang objects: {set(args.keep_clang) - available}")
    if args.keep_clang:
        print("Keeping Clang objects:", *args.keep_clang, flush=True)
        available.difference_update(args.keep_clang)
    objects = args.objects or (
        sorted(available)
        if args.probe or args.all or args.keep_clang
        else [Path(f"lib/{n}.o") for n in ("sort", "list_sort", "bsearch")]
    )
    if set(objects) - available:
        parser.error(f"unknown C objects: {set(objects) - available}")
    if len(set(objects)) != len(objects):
        parser.error("duplicate object")
    if args.output:
        if args.output.exists():
            parser.error("--output must name a new directory")
        args.output.mkdir(parents=True, exist_ok=False)
        workspace = contextlib.nullcontext(args.output.resolve())
    else:
        workspace = tempfile.TemporaryDirectory(prefix="rnqcc-boot-")
    with workspace as directory:
        tmp = Path(directory)
        if args.all or args.keep_clang:
            build_vdso(tree, tmp, cc, args.optimize)
        replacements = build(
            tree,
            tmp,
            cc,
            objects,
            args.j,
            args.optimize,
            compile_c,
            tmp / "include" if args.all or args.keep_clang else None,
        )
        if len(replacements) != len(objects):
            raise SystemExit(1)
        if args.all or args.keep_clang:
            replacements[WRAPPER] = tmp / WRAPPER
        if not args.probe:
            try:
                image = link(tree, tmp, archives, replacements)
            except RuntimeError as error:
                detail = str(error)
                missing = {
                    line.split("undefined symbol: ", 1)[1]
                    for line in detail.splitlines()
                    if "undefined symbol: " in line
                }
                if args.output:
                    (tmp / "link.log").write_text(detail)
                if missing:
                    assertions = sum(
                        name.startswith("__compiletime_assert_") for name in missing
                    )
                    print(
                        f"{len(missing)} unresolved symbols ({assertions} compile-time assertions)",
                        flush=True,
                    )
                raise
            boot(tree, tmp, cc, image, args.qemu, args.smp)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error)) from error
