#!/usr/bin/env python3
"""Run freestanding AArch64 Linux ABI interoperability checks under QEMU.

Requires Clang with the AArch64 target, an ELF linker (LLD), and QEMU system
emulation. No Linux sysroot, kernel, or network access is needed.
"""

import argparse
import math
import shlex
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests" / "fixtures" / "aarch64_linux_abi"


def run(command: list[str], timeout: float) -> None:
    try:
        result = subprocess.run(command, capture_output=True, text=True, timeout=timeout, check=False)
    except subprocess.TimeoutExpired as error:
        raise SystemExit(f"command timed out after {timeout:g}s: {shlex.join(command)}") from error
    if result.returncode:
        raise SystemExit(f"command failed ({result.returncode}): {shlex.join(command)}\n"
                         f"{result.stdout}{result.stderr}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target" / "release" / "rnqcc")
    parser.add_argument("--clang", default="clang")
    parser.add_argument("--lld", default="ld.lld")
    parser.add_argument("--qemu", default="qemu-system-aarch64")
    parser.add_argument("--timeout", type=float, default=30, help="per-command timeout in seconds")
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be positive and finite")
    compiler = args.rnqcc.resolve()
    if not compiler.is_file():
        parser.error(f"compiler not found: {compiler}")
    with tempfile.TemporaryDirectory(prefix="rnqcc-aarch64-linux-abi-") as directory:
        tmp = Path(directory)
        start, host, rn, asm, elf = (tmp / name for name in
                                     ("start.o", "host.o", "rn.o", "rn.s", "test.elf"))
        target = [args.clang, "-target", "aarch64-linux-gnu"]
        run([*target, "-c", str(FIXTURES / "start.s"), "-o", str(start)], args.timeout)
        # With the MMU off, unaligned vector accesses fault. AAPCS64 only
        # guarantees 8-byte alignment for the three-long struct fixture.
        run([*target, "-O2", "-ffreestanding", "-mstrict-align", "-c", str(FIXTURES / "host.c"), "-o", str(host)], args.timeout)
        for flags in ([], ["-O2"], ["-O2", "-g"]):
            run([str(compiler), "--target", "aarch64-linux", *flags, "-S",
                 str(FIXTURES / "rn.c"), "-o", str(asm)], args.timeout)
            run([*target, "-c", str(asm), "-o", str(rn)], args.timeout)
            run([args.lld, "-flavor", "gnu", "-m", "aarch64elf", "-Ttext=0x40200000",
                 "-e", "_start", str(start), str(rn), str(host), "-o", str(elf)], args.timeout)
            run([args.qemu, "-machine", "virt", "-cpu", "cortex-a57", "-m", "128M", "-nographic",
                 "-semihosting-config", "enable=on,target=native", "-device",
                 f"loader,file={elf},cpu-num=0"], args.timeout)
            print(f"AArch64 Linux ABI oracle passed ({' '.join(flags) or 'unoptimized'})")


if __name__ == "__main__":
    main()
