#!/usr/bin/env python3
"""Link and execute mixed rnqcc/Clang or rnqcc/GCC cross-target ELF objects."""
import argparse
from pathlib import Path
import subprocess
import tempfile

from elftools.elf.elffile import ELFFile
import unicorn as uc
from unicorn import riscv_const as rv, x86_const as x

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "tests/fixtures/cross_abi"
TARGETS = {
    "i386-linux": ("i386-linux-gnu", ["-m32"], uc.UC_ARCH_X86, uc.UC_MODE_32),
    "i386-16-linux": ("i386-linux-gnu", ["-m16", "-mregparm=3"], uc.UC_ARCH_X86, uc.UC_MODE_16),
    "riscv64-linux": ("riscv64-linux-gnu", [], uc.UC_ARCH_RISCV, uc.UC_MODE_RISCV64),
}
SCRIPT = """
SECTIONS {
  . = 0x1000;
  .text : { *(.text*) }
  .rodata : { *(.rodata* .srodata*) }
  .data : { *(.data* .sdata*) }
  .bss : { *(.bss* .sbss* COMMON) }
}
"""
STOP, STACK = 0xc000, 0xf000


def execute(elf, arch, mode):
    cpu = uc.Uc(arch, mode)
    cpu.mem_map(0, 0x10000)
    with elf.open("rb") as f:
        obj = ELFFile(f)
        start = obj.header.e_entry
        for section in obj.iter_sections():
            if section["sh_flags"] & 2 and section["sh_size"]:
                addr = section["sh_addr"]
                if addr + section["sh_size"] > STOP:
                    raise RuntimeError("fixture overlaps the return sentinel")
                cpu.mem_write(addr, section.data())
    if arch == uc.UC_ARCH_RISCV:
        cpu.reg_write(rv.UC_RISCV_REG_SP, STACK)
        cpu.reg_write(rv.UC_RISCV_REG_RA, STOP)
        pc, result, sp = rv.UC_RISCV_REG_PC, rv.UC_RISCV_REG_A0, rv.UC_RISCV_REG_SP
    else:
        cpu.reg_write(x.UC_X86_REG_ESP, STACK - 4)
        cpu.mem_write(STACK - 4, STOP.to_bytes(4, "little"))
        pc, result, sp = x.UC_X86_REG_EIP, x.UC_X86_REG_EAX, x.UC_X86_REG_ESP
    try:
        cpu.emu_start(start, STOP, count=100000)
    except uc.UcError as err:
        raise RuntimeError(f"{err} at {cpu.reg_read(pc):#x}") from err
    if cpu.reg_read(pc) != STOP or cpu.reg_read(sp) != STACK:
        raise RuntimeError(f"invalid return pc={cpu.reg_read(pc):#x}, sp={cpu.reg_read(sp):#x}")
    return cpu.reg_read(result)


def check(args, work, target, opt):
    triple, flags, arch, mode = TARGETS[target]
    ref = [args.cc]
    if not args.gcc:
        ref.append("--target=" + triple)
    if target.startswith("i386"):
        ref.extend(["-march=i386", "-mno-sse"])
    ref.extend([*flags, "-O2", "-ffreestanding", "-fno-pic", "-fno-stack-protector"])
    rn = [args.rnqcc, "--target", target, *flags, opt, "--internal-cpp", "-ffreestanding"]
    for name, compiler in (("ref", ref), ("rn", rn)):
        for role in ("caller", "callee"):
            subprocess.run([*compiler, "-c", SOURCE / f"{role}.c", "-o",
                            work / f"{name}-{role}.o"], check=True)
    with (work / "rn-callee.o").open("rb") as f:
        symbols = ELFFile(f).get_section_by_name(".symtab")
        alias = symbols.get_symbol_by_name("alias_recursive")
        if not alias or alias[0]["st_info"]["bind"] != "STB_WEAK":
            raise RuntimeError("function alias lost its weak ELF binding")
    for caller, callee in (("ref", "ref"), ("rn", "ref"), ("ref", "rn"), ("rn", "rn")):
        image = work / f"{caller}-{callee}.elf"
        subprocess.run(["ld.lld", "--no-relax", "-T", work / "layout.ld", "-e", "check",
                        work / f"{caller}-caller.o", work / f"{callee}-callee.o",
                        "-o", image], check=True)
        result = execute(image, arch, mode)
        if result:
            raise RuntimeError(f"{target} {opt} {caller} -> {callee}: caller.c check {result} failed")
    print(f"{target} {opt}: all four caller/callee combinations passed ({args.cc})", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--cc", default="clang")
    parser.add_argument("--gcc", action="store_true",
                        help="use an architecture-specific GCC instead of Clang")
    parser.add_argument("--target", choices=TARGETS, action="append")
    parser.add_argument("--work", type=Path, help="retain intermediates in this directory")
    args = parser.parse_args()
    errors = []
    with tempfile.TemporaryDirectory(prefix="rnqcc-abi-") as tmp:
        for target in args.target or list(TARGETS):
            for opt in ("-O0", "-O2"):
                work = (args.work or Path(tmp)) / (target + opt)
                work.mkdir(exist_ok=True, parents=True)
                (work / "layout.ld").write_text(SCRIPT)
                try:
                    check(args, work, target, opt)
                except (RuntimeError, subprocess.CalledProcessError) as err:
                    errors.append(f"{target} {opt}: {err}")
    if errors:
        raise SystemExit("\n".join(errors))


if __name__ == "__main__":
    main()
