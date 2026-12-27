#!/usr/bin/env python3
"""Check SSE2 and NEON vector loops against sequential memory semantics.

Runs both Linux targets without a sysroot. Requires unicorn, pyelftools and
rnqcc's integrated assembler. The page after the input is deliberately unmapped.
"""
import argparse
import operator
from pathlib import Path
import random
import struct
import subprocess
import tempfile

from elftools.elf.elffile import ELFFile
import unicorn as uc
from unicorn import arm64_const as arm, x86_const as x86

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / "tests/fixtures/simd-loops.c"
TEXT, STOP, MEM, STACK = 0x10000, 0x1ff00, 0x20000, 0x40000
PAGE = 4096
OPS = {
    "add32": ("I", operator.add),
    "xor64": ("Q", operator.xor),
    "mul32": ("f", operator.mul),
    "sub64": ("d", lambda a, b: b - a),
}


def machine(arch, obj):
    if arch == "x86_64":
        cpu = uc.Uc(uc.UC_ARCH_X86, uc.UC_MODE_64)
        cpu.reg_write(x86.UC_X86_REG_CR4, 0x600)
    else:
        cpu = uc.Uc(uc.UC_ARCH_ARM64, uc.UC_MODE_ARM)
        cpu.reg_write(arm.UC_ARM64_REG_CPACR_EL1, 3 << 20)
    cpu.mem_map(TEXT, 0x10000)
    cpu.mem_map(MEM, PAGE)
    cpu.mem_map(STACK - PAGE, PAGE)
    with obj.open("rb") as f:
        elf = ELFFile(f)
        code = elf.get_section_by_name(".text").data()
        if elf.get_section_by_name(".rela.text") or len(code) >= STOP - TEXT:
            raise RuntimeError("expected small self-contained functions")
        cpu.mem_write(TEXT, code)
        names = {s.name: TEXT + s["st_value"] for s in
                 elf.get_section_by_name(".symtab").iter_symbols() if s.name in OPS}
        if names.keys() != OPS.keys():
            raise RuntimeError(f"missing functions: {OPS.keys() - names.keys()}")
    return cpu, names


def execute(cpu, arch, entry, args):
    if arch == "aarch64":
        cpu.reg_write(arm.UC_ARM64_REG_LR, STOP)
        sp, pc = arm.UC_ARM64_REG_SP, arm.UC_ARM64_REG_PC
        cpu.reg_write(sp, STACK)
        regs = [arm.UC_ARM64_REG_X0 + k for k in range(4)]
    else:
        sp, pc = x86.UC_X86_REG_RSP, x86.UC_X86_REG_RIP
        cpu.reg_write(sp, STACK - 8)
        cpu.mem_write(STACK - 8, struct.pack("<Q", STOP))
        regs = [x86.UC_X86_REG_RDI, x86.UC_X86_REG_RSI, x86.UC_X86_REG_RDX, x86.UC_X86_REG_RCX]
    for reg, arg in zip(regs, args):
        cpu.reg_write(reg, arg)
    cpu.emu_start(entry, STOP, count=20000)
    if cpu.reg_read(pc) != STOP or cpu.reg_read(sp) != STACK:
        raise RuntimeError("loop failed to return with a balanced stack")


def check(arch, obj, seed):
    cpu, symbols = machine(arch, obj)
    rng = random.Random(seed)
    passed = 0
    for name, (kind, op) in OPS.items():
        element = struct.Struct("<" + kind)
        width = element.size
        count = PAGE // width
        integer = kind in "IQ"
        mask = (1 << (width * 8)) - 1
        def sample():
            return rng.getrandbits(width * 8) if integer else rng.randrange(-2, 3) / 2
        initial = struct.pack(f"<{count}{kind}", *(sample() for _ in range(count)))
        for n in [*range(18), 31, 32, 33, 63, 67] + ([] if integer else [-1, -17]):
            end = count - max(n, 0)
            layouts = [(end, 0, 100), (0, end, 100), (0, 100, end), (end, end, end)]
            for delta in range(-5, 6):
                layouts.extend([(8 + delta, 8, 100), (8 + delta, 100, 8)])
            for d, a, b in layouts:
                expected = bytearray(initial)
                for i in range(n):
                    left = element.unpack_from(expected, (a+i)*width)[0]
                    right = element.unpack_from(expected, (b+i)*width)[0]
                    result = op(left, right)
                    element.pack_into(expected, (d+i)*width, result & mask if integer else result)
                cpu.mem_write(MEM, initial)
                args = [MEM+d*width, MEM+a*width, MEM+b*width, n]
                detail = f"{arch} {name} n={n} offsets={d},{a},{b} seed={seed}"
                try:
                    execute(cpu, arch, symbols[name], args)
                except (uc.UcError, RuntimeError) as error:
                    raise RuntimeError(detail) from error
                actual = cpu.mem_read(MEM, PAGE)
                if actual != expected:
                    first = next(i for i in range(PAGE) if actual[i] != expected[i])
                    raise RuntimeError(f"{detail} first difference at byte {first}")
                passed += 1
    return passed


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    p.add_argument("--seed", type=int, default=39821)
    args = p.parse_args()
    with tempfile.TemporaryDirectory() as work:
        obj = Path(work) / "simd.o"
        for arch in ("aarch64", "x86_64"):
            for mode in ("-ftree-vectorize", "-fno-tree-vectorize"):
                subprocess.run([args.rnqcc.resolve(), "--target", f"{arch}-linux", "-O2",
                                mode, "--internal-cpp", "-fintegrated-as", "-c", SRC,
                                "-o", obj], check=True, timeout=60)
                print(f"{arch} {mode} passed {check(arch, obj, args.seed)} memory comparisons",
                      flush=True)


if __name__ == "__main__":
    main()

