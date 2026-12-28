#!/usr/bin/env python3
"""Execute native objects in Unicorn and compare with host C (requires pyelftools)."""
import argparse
import ctypes
import random
import subprocess
import tempfile
from pathlib import Path

import unicorn as uc
from elftools.elf.elffile import ELFFile
from unicorn import arm64_const as arm
from unicorn import riscv_const as rv
from unicorn import x86_const as x

SOURCE = """
extern int compare(int, int, int) __attribute__((aligned(64)));
int accumulate(int a, int b, int n) {
    int total = 0;
    for (int i = 0; i < n; i++) {
        if (i & 1) total += a * i;
        else total -= b;
    }
    return total;
}
int compare(int a, int b, int c) {
    return (a == b) + 2*(a < b) + 4*(b > c) + 8*(c >= a)
        + 16*(a <= b) + 32*(b != c) + 64*!a;
}
int bits(int a, int b, int n) {
    return ((a ^ ~b) >> 2) | ((n << 3) & 0x12345);
}
int divide(int a, int b, int n) {
    if (!b) return -a;
    return a / b + (a % b) * n;
}
int ten(int a,int b,int c,int d,int e,int f,int g,int h,int i,int j) {
    return a - b + c*3 + d*5 - e*7 + f*11 - g*13 + h*17 - i*19 + j*23;
}
int wide(int a, int b, int n) {
    return (a * 70001) ^ (b - 1234567) ^ (n + 2147480000);
}
int external(int,int,int,int,int,int,int,int,int,int);
int outbound(int a, int b, int n) {
    return external(a,b,n,a+b,b-n,n-a,7,-8,a*9,b*10) + 2;
}
static int values[4] = {12, -7, 572, -19};
static int scratch[6];
static int *middle = values + 1;
static const char *message = "hello";
extern int shared;
int storage(int a,int b,int n) {
    int local[3] = {a,b,n};
    int *ptr = &scratch[n % 6];
    *ptr = local[n % 3] + middle[(n % 4)-1];
    return *ptr + message[n % 5] + shared;
}
int recursive(int a, int b, int n) {
    if (n == 0) return a-2*b;
    return recursive(b,a-b/3,n-1) + 2*n;
}
int indirect(int a, int b, int n) {
    int (*ptr)(int,int,int) = n%2 ? divide : accumulate;
    return ptr(a,b,n);
}
int narrow(int a, int b, int n) {
    signed char small = a;
    unsigned char mask = b;
    short h = n*2701 + a;
    return small + mask*3 - h;
}
int unsigned_ops(int a, int b, int n) {
    unsigned x = a, y = b;
    return (x>>n) ^ (y/3) ^ (x%931u) ^ (x < y) ^ ((x>=y) << 7);
}
int records(int a,int b,int n) {
    struct item { int id; short val; unsigned char c; };
    struct item first = { a, b, n };
    struct item second = first;
    struct item *p = &second;
    return p->id + p->val + p->c;
}
"""

CALLER = """
int shared = 97;
int external(int a,int b,int c,int d,int e,int f,int g,int h,int i,int j) {
    return a - b + c*3 + d*5 - e*7 + f*11 - g*13 + h*17 - i*19 + j*23;
}
extern int ten(int,int,int,int,int,int,int,int,int,int);
int mixed(int a, int b, int n) {
    return ten(a,b,n,a+b,b-n,n-a,7,-8,a*9,b*10) + 1;
}
"""
NAMES = ["accumulate", "compare", "bits", "divide", "wide", "outbound", "storage",
         "recursive", "indirect", "narrow", "unsigned_ops", "records", "mixed"]
FLAGS = {
    'aarch64': ['--target=aarch64-linux-gnu'],
    'i386-16': ['--target=i386-linux-gnu', '-m16', '-mregparm=3'],
    'i386': ['--target=i386-linux-gnu'],
    'x86_64': ['--target=x86_64-linux-gnu'],
    'riscv64': ['--target=riscv64-linux-gnu', '-march=rv64im', '-mabi=lp64'],
}

BASE, STOP, STACK = 0x1000, 0x9000, 0xe000
MODES = {
    'aarch64': (uc.UC_ARCH_ARM64, uc.UC_MODE_ARM, 'EM_AARCH64'),
    'i386-16': (uc.UC_ARCH_X86, uc.UC_MODE_16, 'EM_386'),
    'i386': (uc.UC_ARCH_X86, uc.UC_MODE_32, 'EM_386'),
    'x86_64': (uc.UC_ARCH_X86, uc.UC_MODE_64, 'EM_X86_64'),
    'riscv64': (uc.UC_ARCH_RISCV, uc.UC_MODE_RISCV64, 'EM_RISCV'),
}


def execute(cpu, arch, start, args, *, stack=STACK, stop=STOP):
    if arch == 'aarch64':
        cpu.reg_write(arm.UC_ARM64_REG_SP, stack)
        cpu.reg_write(arm.UC_ARM64_REG_LR, stop)
        for i, value in enumerate(args):
            cpu.reg_write(arm.UC_ARM64_REG_X0 + i, value)
        result, pc, sp = arm.UC_ARM64_REG_X0, arm.UC_ARM64_REG_PC, arm.UC_ARM64_REG_SP
    elif arch == 'riscv64':
        cpu.reg_write(rv.UC_RISCV_REG_SP, stack)
        cpu.reg_write(rv.UC_RISCV_REG_RA, stop)
        for i, value in enumerate(args):
            cpu.reg_write(rv.UC_RISCV_REG_A0 + i, value)
        result, pc, sp = rv.UC_RISCV_REG_A0, rv.UC_RISCV_REG_PC, rv.UC_RISCV_REG_SP
    else:
        regs = {
            'i386-16': [x.UC_X86_REG_EAX, x.UC_X86_REG_EDX, x.UC_X86_REG_ECX],
            'i386': [],
            'x86_64': [x.UC_X86_REG_EDI, x.UC_X86_REG_ESI, x.UC_X86_REG_EDX],
        }[arch]
        width = 8 if arch == 'x86_64' else 4
        cpu.reg_write(x.UC_X86_REG_ESP, stack - width)
        cpu.mem_write(stack - width, stop.to_bytes(width, 'little'))
        for reg, value in zip(regs, args):
            cpu.reg_write(reg, value)
        for i, value in enumerate(args[len(regs):]):
            cpu.mem_write(stack + i * width, value.to_bytes(width, 'little', signed=True))
        sp = x.UC_X86_REG_RSP if width == 8 else x.UC_X86_REG_ESP
        result = x.UC_X86_REG_EAX
        pc = x.UC_X86_REG_RIP if width == 8 else x.UC_X86_REG_EIP
    try:
        cpu.emu_start(start, stop, count=100000)
    except uc.UcError as exc:
        raise RuntimeError(f"{arch}: {exc} at {cpu.reg_read(pc):#x}, args={args}") from exc
    if cpu.reg_read(pc) != stop or cpu.reg_read(sp) != stack:
        raise RuntimeError(f'{arch}: failed to return')
    return ctypes.c_int(cpu.reg_read(result)).value


def check_locations(elf, starts, source, mode):
    """Check every rnqcc function, including ten, which Clang calls directly."""
    dwarf = elf.get_dwarf_info()
    unit = next(dwarf.iter_CUs())
    producer = unit.get_top_DIE().attributes.get("DW_AT_producer")
    if producer is None or not producer.value.startswith(b"rnqcc"):
        raise ValueError(f"{mode}: expected debug info produced by rnqcc, got {producer}")
    program = dwarf.line_program_for_CU(unit)
    first_file = 1 if unit['version'] < 5 else 0
    files = {i: entry.name.rsplit(b'/', 1)[-1]
             for i, entry in enumerate(program['file_entry'], first_file)}
    locations = {row.state.address: (files.get(row.state.file), row.state.line)
                 for row in program.get_entries() if row.state and not row.state.end_sequence}
    for name, start in starts.items():
        if name == 'mixed':  # Compiled separately by Clang.
            continue
        line = next(i for i, text in enumerate(SOURCE.splitlines(), 1)
                    if text.startswith(f'int {name}('))
        if locations.get(start) != (source.name.encode(), line):
            raise ValueError(f'{mode}: expected {source.name}:{line} for {name}, '
                             f'got {locations.get(start)}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--rnqcc', type=Path, default=Path('target/release/rnqcc'))
    parser.add_argument('--cc', default='cc', help='host C compiler')
    parser.add_argument('--clang', default='clang', help='cross compiler for mixed calls')
    parser.add_argument('--seed', type=int, default=49291)
    parser.add_argument("--target", choices=MODES, action="append")
    parser.add_argument("--driver", choices=["standalone", "O0", "O2"], default="standalone",
                        help="use --experimental-elf or the regular --native-elf -c driver at O0 or O2")
    options = parser.parse_args()
    rng = random.Random(options.seed)
    cases = [(0, 0, 0), (-5, -5, 4)] + [
        (rng.randint(-200, 200), rng.randint(-200, 200), rng.randrange(24)) for _ in range(100)
    ]
    with tempfile.TemporaryDirectory() as directory:
        src = Path(directory) / 'probe.c'
        src.write_text(SOURCE + CALLER)
        lib = src.with_suffix('.so')
        subprocess.run([options.cc, '-shared', '-fPIC', '-O2', src, '-o', lib], check=True)
        oracle = ctypes.CDLL(str(lib))
        if options.driver == "standalone":
            src.write_text(SOURCE)
        else:
            # Exercise header preprocessing and the return to probe.c in
            # the line table. The standalone entry point accepts plain C.
            src.with_name("shared.h").write_text(
                f"#if defined(__OPTIMIZE__) != {int(options.driver == 'O2')}\n"
                '#error "unexpected optimization mode"\n'
                "#endif\n"
                "extern int shared;\n"
            )
            src.write_text(SOURCE.replace("extern int shared;", '#include "shared.h"'))
        caller = src.with_name('caller.c')
        caller.write_text(CALLER)
        driver = caller.with_suffix('.o')
        layout = src.with_name("layout.ld")
        layout.write_text("""SECTIONS {
 . = 0x1000;
 .text : { *(.text .text.*) }
 .rodata : { *(.rodata* .srodata*) }
 .data : { *(.data* .sdata*) }
 .bss : { *(.bss* .sbss* COMMON) }
}
""")
        for arch in options.target or list(MODES):
            kind, mode, machine = MODES[arch]
            obj = src.with_suffix('.o')
            if options.driver == "standalone":
                flags = ["--experimental-elf=" + arch]
            else:
                flags = ["--native-elf", "--target", arch + "-linux", "-c", "--internal-cpp",
                         "-ffreestanding", "-" + options.driver]
                if arch == "riscv64":
                    flags.append("-mgeneral-regs-only")
                if arch == "i386-16":
                    flags.append("-mregparm=3")
            subprocess.run([options.rnqcc.resolve(), *flags, "-g", src, "-o", obj], check=True)
            subprocess.run(['llvm-dwarfdump', '--verify', obj], check=True, stdout=subprocess.DEVNULL)
            subprocess.run([options.clang, *FLAGS[arch], '-O2', '-ffreestanding', '-fno-pic',
                            '-fno-stack-protector', '-c', caller, '-o', driver], check=True)
            linked = src.with_suffix('.elf')
            subprocess.run(['ld.lld', '--no-relax', '-T', layout, '-e', 'accumulate',
                            obj, driver, '-o', linked], check=True)
            subprocess.run(['llvm-dwarfdump', '--verify', linked], check=True, stdout=subprocess.DEVNULL)
            cpu = uc.Uc(kind, mode)
            cpu.mem_map(0, 65536)
            with obj.open('rb') as stream:
                elf = ELFFile(stream)
                if elf['e_machine'] != machine or elf['e_type'] != 'ET_REL':
                    raise ValueError(f'wrong object header for {arch}')
            with linked.open('rb') as stream:
                elf = ELFFile(stream)
                for section in elf.iter_sections():
                    if section['sh_flags'] & 2 and section['sh_size']:
                        if section['sh_addr'] + section['sh_size'] >= STOP:
                            raise ValueError("test image overlaps stack or sentinel")
                        cpu.mem_write(section['sh_addr'], section.data())
                symbols = elf.get_section_by_name('.symtab')
                starts = {name: symbols.get_symbol_by_name(name)[0]['st_value']
                          for name in [*NAMES, 'ten']}
                if starts['compare'] % 64:
                    raise ValueError(f'{options.driver} {arch}: compare lost its 64-byte alignment')
                check_locations(elf, starts, src, f'{options.driver} {arch}')
                for name in NAMES:
                    for args in cases:
                        expected = getattr(oracle, name)(*args)
                        actual = execute(cpu, arch, starts[name], args)
                        if actual != expected:
                            raise AssertionError(f'{arch} {name}{args}: {actual} != {expected}')
            print(f'{options.driver} {arch}: {len(cases) * len(NAMES)} comparisons passed', flush=True)


if __name__ == '__main__':
    main()
