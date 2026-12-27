#!/usr/bin/env python3
"""Verify rnqcc DWARF and optionally step through linked binaries with QEMU and GDB."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "tests/fixtures/debug"
TARGETS = {
    "x86_64": ("x86_64", "0x100000"),
    "i386": ("i386", "0x100000"),
    "i386-16": ("i386", "0x7c00"),
    "aarch64": ("aarch64", "0x40080000"),
    "riscv64": ("riscv64", "0x80000000"),
}


def run(*command):
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout


def step(work, args, target, program):
    arch, _ = TARGETS[target]
    socket = work / "gdb"
    cmd = [f"qemu-system-{arch}", "-display", "none", "-serial", "none", "-monitor",
           "none", "-S", "-gdb", f"unix:{socket},server=on,wait=off"]
    if data := os.environ.get("QEMU_DATA_DIR"):
        cmd.extend(["-L", data])
    if arch in ("aarch64", "riscv64"):
        cmd.extend(["-machine", "virt", "-kernel", program])
        if arch == "aarch64":
            cmd.extend(["-cpu", "cortex-a57"])
        else:
            cmd.extend(["-bios", "none"])
    else:
        image = work / "boot.img"
        run("llvm-objcopy", "-O", "binary", "-j", ".text", "-j", ".data*", "-j", ".sdata*", "-j", ".rodata*", program, image)
        if target == "i386-16":
            sector = image.read_bytes()
            if len(sector) > 510:
                raise RuntimeError("16-bit test exceeds one boot sector")
            image.write_bytes(sector.ljust(510, b"\0") + b"\x55\xaa")
            cmd.extend(["-drive", f"file={image},format=raw,if=ide"])
        else:
            cmd.extend(["-kernel", image])
    proc = subprocess.Popen(cmd)
    try:
        for _ in range(250):
            if socket.exists() or proc.poll() is not None:
                break
            time.sleep(0.02)
        if proc.poll() is not None or not socket.exists():
            raise RuntimeError("QEMU did not start its GDB server")
        # GDB's i386 decoder assumes 32-bit instructions in real mode. A
        # second source breakpoint avoids relying on that decoder.
        advance = "hbreak step.c:10\ncontinue" if target == "i386-16" else "next"
        script = work / "check.gdb"
        script.write_text(f"""set pagination off
set confirm off
target remote {socket}
hbreak step.c:9
continue
printf "before=%d,%d\\n", n, value
printf "objects=%d,%d,%d,%d\\n", ptr->key, ptr->next->key, head.key, arr[1]
{advance}
printf "after=%d\\n", value
bt 2
detach
""")
        result = subprocess.run([args.gdb, "-nx", "-batch", program, "-x", script],
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                                text=True, timeout=20)
        log = result.stdout
        if (result.returncode or "before=14,42" not in log or "after=44" not in log
                or "objects=14,20,20,672" not in log
                or not any(line.startswith("#1 ") and "main" in line for line in log.splitlines())):
            raise RuntimeError(f"{target} GDB stepping failed\n{log}")
    finally:
        proc.terminate()
        proc.wait(timeout=5)


def check(work, args, target):
    arch, base = TARGETS[target]
    startup = SRC / ("x86.S" if arch in ("i386", "x86_64") else "virt.S")
    flags = ["-DREAL_MODE"] if target == "i386-16" else []
    cpp = ["--internal-cpp"] if args.internal_cpp else []
    start = work / "start.o"
    run("clang", f"--target={arch}-linux-gnu", *flags, "-c", startup, "-o", start)
    for opt in ("-O0", "-O2"):
        obj = work / f"step{opt}.o"
        program = obj.with_suffix(".elf")
        writer = "--native-elf" if args.native_elf else "-fintegrated-as"
        run(args.rnqcc, "--target", f"{target}-linux", writer, *cpp, "-g", opt,
            "-c", SRC / "step.c", "-o", obj)
        run("ld.lld", "-n", "-static", "--no-relax", f"-Ttext={base}", "-e", "_start",
            start, obj, "-o", program)
        for path in (obj, program):
            run("llvm-dwarfdump", "--verify", path)
            info = run("llvm-dwarfdump", "--debug-info", path)
            if "DW_TAG_subprogram" not in info or "step.c" not in info:
                raise RuntimeError(f"incomplete debug information in {path}")
        if opt == "-O0" and args.run:
            step(work, args, target, program)
    print(f"{target} DWARF verified" + (" and GDB stepped through compute()" if args.run else ""),
          flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--target", choices=TARGETS, action="append")
    parser.add_argument("--native-elf", action="store_true")
    parser.add_argument("--internal-cpp", action="store_true")
    parser.add_argument("--run", action="store_true", help="also run QEMU and GDB")
    parser.add_argument("--gdb", default="gdb", help="multi-architecture GDB")
    args = parser.parse_args()
    errors = []
    for target in args.target or list(TARGETS):
        with tempfile.TemporaryDirectory(prefix="rnq-debug-", dir="/tmp") as tmp:
            try:
                check(Path(tmp), args, target)
            except (RuntimeError, subprocess.SubprocessError) as err:
                print(f"{target}: {err}", flush=True)
                errors.append(target)
    if errors:
        raise SystemExit("debug test failed for " + ", ".join(errors))


if __name__ == "__main__":
    main()
