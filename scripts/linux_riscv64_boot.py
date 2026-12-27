#!/usr/bin/env python3
"""Boot a direct rnqcc RISC-V Linux build with a freestanding PID 1."""
import argparse
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def initramfs(tree, compiler, work):
    source = ROOT / "tests/fixtures/linux_riscv64/init.c"
    subprocess.run([
        compiler, "--target", "riscv64-linux", "--internal-cpp", "-O2",
        "-ffreestanding", "-mgeneral-regs-only", "-c", source, "-o", work / "init.o"
    ], check=True)
    subprocess.run(["ld.lld", "-m", "elf64lriscv", "-static", "--no-relax",
                    work / "init.o", "-o", work / "init"], check=True)
    (work / "init.list").write_text(
        "dir /dev 755 0 0\nnod /dev/console 600 0 0 c 5 1\nfile /init init 755 0 0\n")
    image = work / "init.cpio"
    with image.open("wb") as f:
        subprocess.run([tree / "usr/gen_init_cpio", "init.list"], cwd=work,
                       stdout=f, check=True)
    return image


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tree", type=Path)
    parser.add_argument("--kernel", type=Path)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--qemu", default="qemu-system-riscv64")
    parser.add_argument("--bios", default="default", help="OpenSBI firmware path")
    parser.add_argument("--timeout", type=int, default=90)
    parser.add_argument("--keep", type=Path, help="keep PID 1, initramfs and boot log here")
    args = parser.parse_args()
    tree = args.tree.resolve()
    kernel = args.kernel or tree / "arch/riscv/boot/Image"
    with tempfile.TemporaryDirectory(prefix="rnqcc-rv-") as directory:
        work = args.keep or Path(directory)
        work.mkdir(exist_ok=True, parents=True)
        initrd = initramfs(tree, args.rnqcc.resolve(), work)
        command = [
            args.qemu, "-machine", "virt", "-m", "512M", "-smp", "1",
            "-display", "none", "-serial", "stdio", "-monitor", "none",
            "-no-reboot", "-bios", args.bios, "-kernel", kernel, "-initrd", initrd,
            "-append", "earlycon=sbi console=ttyS0 loglevel=7 panic=1 rdinit=/init",
        ]
        if os.environ.get("QEMU_DATA_DIR"):
            command.extend(["-L", os.environ["QEMU_DATA_DIR"]])
        path = work / "boot.log"
        try:
            with path.open("wb") as f:
                proc = subprocess.run(command, timeout=args.timeout, stdout=f,
                                      stderr=subprocess.STDOUT, check=False)
        finally:
            log = path.read_text(errors="replace")
            print(log, end="", flush=True)
        if proc.returncode or "rnqcc: RV64 PID 1 passed" not in log or "Power down" not in log:
            raise SystemExit("RISC-V Linux did not reach PID 1 and shut down cleanly")


if __name__ == "__main__":
    main()
