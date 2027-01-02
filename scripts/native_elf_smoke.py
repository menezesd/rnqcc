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
# Exact dyadic fractions keep the host oracle independent of excess x87
# precision. Ten FP arguments require both registers and stack slots on
# AAPCS64 and SysV AMD64. Mix in integer arguments to exercise both cursors.
FP_SOURCE = """
double receiver(int tag, float a, double b, float c, double d, int bias,
                double e, double f, float g, double h, float i, double j) {
    return tag + (a - b) * c / 2.0 + d + bias + e * f - g + h * i - j;
}
extern double peer(int, float, double, float, double, int, double, double, float, double, float, double);
static double scale = -0.5;
int fp_out(int a, int b, int n) {
    double (*p)(int,float,double,float,double,int,double,double,float,double,float,double) = peer;
    return (int)p(a, b, n + 0.25, -1.5f, a - 0.75, b, scale, n, 4.0f, b, a, n - 0.5);
}
int fp_compare(int a, int b, int n) {
    double x = n == 1 ? -0.0 : (a ? a * 0.5 : __builtin_nan(""));
    double y = b * 0.5;
    int mask = (x < y) + 2*(x <= y) + 4*(x == y) + 8*(x != y)
             + 16*(x >= y) + 32*(x > y) + 64*!x;
    if (x) mask += 128;
    return mask;
}
int fp_arithmetic(int a, int b, int n) {
    if (1.0 + (double)~0u != 4294967296.0 || (double)-1u != 4294967295.0) return -1;
    unsigned u = ~0u - (unsigned)n * 512u;
    float p = (float)a - (float)b / 4.0f;
    double q = -(double)p + (double)(float)n / 8.0;
    return (int)q + (int)((unsigned)((double)u - 0.75) - (u-1)) + (int)((float)u / 65536.0f);
}
double va_receiver(double start, int count, ...) {
    __builtin_va_list ap;
    __builtin_va_start(ap, count);
    for (int i = 1; i <= count; i++)
        start += i * __builtin_va_arg(ap, double);
    int end = __builtin_va_arg(ap, int);
    __builtin_va_end(ap);
    return start + end;
}
extern double va_peer(double, int, ...);
int fp_va_out(int a, int b, int n) {
    double (*p)(double, int, ...) = va_peer;
    return (int)p(n, 9, a * 0.25f, -1.0, 2.5, (double)b, 4.0, 5.5, 6.0, 7.5, (double)a, b);
}
"""
FP_CALLER = """
extern double receiver(int, float, double, float, double, int, double, double, float, double, float, double);
double peer(int tag, float a, double b, float c, double d, int bias,
            double e, double f, float g, double h, float i, double j) {
    return tag + d - a * b + c / 4.0 + bias + e - f * g + h - i * j;
}
int fp_in(int a, int b, int n) {
    return (int)receiver(a, n, b, 0.5f, -a, n, b + 0.25, n, a, b, -3.0f, a - 0.5);
}
extern double va_receiver(double, int, ...);
double va_peer(double start, int count, ...) {
    __builtin_va_list ap;
    __builtin_va_start(ap, count);
    while (count > 0) start -= count-- * __builtin_va_arg(ap, double);
    int end = __builtin_va_arg(ap, int);
    __builtin_va_end(ap);
    return start - end;
}
int fp_va_in(int a, int b, int n) {
    return (int)va_receiver(a, 9, b * 0.25f, 0.5, 1.0, (double)a, 3.0, 4.5, 5.0, 6.5, (double)n, b);
}
"""
FP_NAMES = ["fp_in", "fp_out", "fp_compare", "fp_arithmetic", "fp_va_in", "fp_va_out"]

WIDE_SOURCE = """
int fp_wide(int a, int b, int n) {
    unsigned long u = (1UL << 63) + ((unsigned long)(n+1) << 49)
                    + ((unsigned long)(a+200) << 33) + (b+200);
    double d = (double)u;
    float f = (float)u;
    long v = (long)a * 34359738368L - n;
    return (int)((((unsigned long)d >> 21) ^ ((unsigned long)f >> 47)
               ^ ((long)(double)v >> 15)) & 0x7fffffff);
}
"""

# On RV64 the low word of this named long double is in a7 and the high
# word is on the stack. On x86 the return travels through the x87 stack.
EXTENDED_SOURCE = """
long double ld_receiver(int a, int b, int c, int d, int e, int f, int g,
                        long double value, int tail) {
    return -(value - a) * 0.5L + b + c - d + e - f + g + tail;
}
extern long double ld_peer(int,int,int,int,int,int,int,long double,int);
int fp_ld_out(int a, int b, int n) {
    long double v = ld_peer(n, a, 3, b, 5, a, 7, (long double)b + 0.25L, n);
    return (int)(double)(v / 2.0L) + (v < -0.25L) + 2 * (!v);
}
"""
EXTENDED_CALLER = """
extern long double ld_receiver(int,int,int,int,int,int,int,long double,int);
long double ld_peer(int a, int b, int c, int d, int e, int f, int g,
                    long double value, int tail) {
    return (value + a) * 0.25L - b + c + d - e - f + g - tail;
}
int fp_ld_in(int a, int b, int n) {
    return (int)ld_receiver(a, b, 3, n, 5, b, 7, (long double)a - 0.5L, b);
}
"""

# A homogeneous aggregate crosses the AAPCS64 boundary in both directions.
HFA_DECL = """
struct triple { float x, y, z; };
struct triple transform(struct triple, float);
struct triple peer_hfa(struct triple, float);
"""
HFA_SOURCE = """
struct triple transform(struct triple t, float scale) {
    struct triple r = {t.x - t.z, scale * t.y, t.z + scale};
    return r;
}
int fp_aggregate(int a, int b, int n) {
    struct triple t = {a * 0.5f, b * 0.25f, n};
    t = peer_hfa(t, 0.5f);
    return (int)(t.x + t.y * 8.0f - t.z * 2.0f);
}
"""
HFA_CALLER = """
struct triple peer_hfa(struct triple t, float scale) {
    return transform(t, scale);
}
"""

NAMES = ["accumulate", "compare", "bits", "divide", "wide", "outbound", "storage",
         "recursive", "indirect", "narrow", "unsigned_ops", "records", "mixed"]
FLAGS = {
    'aarch64': ['--target=aarch64-linux-gnu'],
    'i386-16': ['--target=i386-linux-gnu', '-m16', '-mregparm=3', '-mno-sse', '-mno-sse2'],
    'i386': ['--target=i386-linux-gnu', '-mno-sse', '-mno-sse2'],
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


def check_pic(compiler, flags, arch, directory):
    """Load a shared object away from zero and bind its GOT and PLT eagerly."""
    src = directory / "pic.c"
    obj, library = src.with_suffix(".o"), src.with_suffix(".so")
    src.write_text("""
extern int peer(int);
extern int imported;
struct pair { int x, y; } exported = { 1, 2 };
static volatile int local = 4;
__attribute__((visibility("hidden"))) int hidden = 5;
int replacement(int x) { return 3 * x; }
int (*address(void))(int) { return peer; }
int compute(int x) {
    local += x;
    exported.y += imported;
    return peer(exported.y) + local + hidden;
}
""")
    subprocess.run([compiler, *flags, "-fPIC", "-g", src, "-o", obj], check=True)
    subprocess.run(["ld.lld", "-shared", "-z", "text", obj, "-o", library], check=True)
    base, data = 0x100000, 0x180000
    kind, mode, _ = MODES[arch]
    cpu = uc.Uc(kind, mode)
    cpu.mem_map(base, 0x100000)
    with library.open("rb") as stream:
        elf = ELFFile(stream)
        for segment in elf.iter_segments():
            if segment["p_type"] == "PT_LOAD":
                cpu.mem_write(base + segment["p_vaddr"], segment.data())
        symbols = elf.get_section_by_name(".dynsym")
        entries = {s.name: base + s["st_value"] for s in symbols.iter_symbols()}
        # Override the library's exported pair with {0, 7} and import 11.
        cpu.mem_write(data + 4, (7).to_bytes(4, "little") + (11).to_bytes(4, "little"))
        bindings = {"exported": data, "imported": data + 8, "peer": entries["replacement"]}
        for section in elf.iter_sections():
            if section["sh_type"] not in ("SHT_REL", "SHT_RELA"):
                continue
            for reloc in section.iter_relocations():
                name = symbols.get_symbol(reloc["r_info_sym"]).name
                cpu.mem_write(base + reloc["r_offset"],
                              bindings[name].to_bytes(elf.elfclass // 8, "little"))
    for name, args, expected in [("address", (), bindings["peer"]), ("compute", (2,), 65),
                                 ("compute", (1,), 99)]:
        actual = execute(cpu, arch, entries[name], args, stack=0x1ff000, stop=0x1f0000)
        if actual != expected:
            raise AssertionError(f"{arch} PIC {name}{args}: {actual} != {expected}")


def check_locations(elf, starts, source, text, mode):
    """Check the first source line for each function emitted by rnqcc."""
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
        if name in ('mixed', 'fp_in', 'fp_va_in', 'fp_ld_in'):  # Compiled by Clang.
            continue
        types = ('int', 'double', 'long double', 'struct triple')
        line = next(i for i, row in enumerate(text.splitlines(), 1)
                    if any(row.startswith(f'{ty} {name}(') for ty in types) and not row.endswith(';'))
        if locations.get(start) != (source.name.encode(), line):
            raise ValueError(f'{mode}: expected {source.name}:{line} for {name}, '
                             f'got {locations.get(start)}')


def build_runtime(clang, flags, directory, builtins, arch, soft):
    """Build only the pinned compiler-rt helpers used by these freestanding probes."""
    if not builtins or arch not in ('aarch64', 'riscv64'):
        return []
    names = ['addtf3', 'subtf3', 'multf3', 'divtf3', 'comparetf2', 'floatsitf',
             'fixtfsi', 'extenddftf2', 'trunctfdf2', 'clzti2', 'clzdi2', 'clzsi2',
             'multi3', 'aarch64/fp_mode' if arch == 'aarch64' else 'fp_mode']
    if soft:
        names += ['extendsfdf2', 'truncdfsf2']
        for mode in ('sf', 'df'):
            names += [f'{op}{mode}3' for op in ('add', 'sub', 'mul', 'div')]
            names += [f'compare{mode}2']
            for width in ('si', 'di'):
                names += [f'float{width}{mode}', f'floatun{width}{mode}',
                          f'fix{mode}{width}', f'fixuns{mode}{width}']
    sources = [builtins.resolve() / (name + '.c') for name in names]
    subprocess.run([clang, *flags, '-O2', '-ffreestanding', '-fno-pic', '-c', *sources],
                   cwd=directory, check=True)
    lib = Path(directory) / 'libbuiltins.a'
    subprocess.run(['llvm-ar', 'rcs', lib, *(s.with_suffix('.o').name for s in sources)],
                   cwd=directory, check=True)
    return [lib]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--rnqcc', type=Path, default=Path('target/release/rnqcc'))
    parser.add_argument('--cc', default='cc', help='host C compiler')
    parser.add_argument('--clang', default='clang', help='cross compiler for mixed calls')
    parser.add_argument('--builtins', type=Path,
                        help='compiler-rt lib/builtins sources for RV64IM arithmetic and binary128')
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
        src.write_text(SOURCE + CALLER + FP_SOURCE + FP_CALLER + WIDE_SOURCE
                       + EXTENDED_SOURCE + EXTENDED_CALLER + HFA_DECL + HFA_SOURCE + HFA_CALLER)
        lib = src.with_suffix('.so')
        subprocess.run([options.cc, '-shared', '-fPIC', '-O2', src, '-o', lib], check=True)
        oracle = ctypes.CDLL(str(lib))
        if options.driver != "standalone":
            # Exercise header preprocessing and the return to probe.c in
            # the line table. The standalone entry point accepts plain C.
            src.with_name("shared.h").write_text(
                f"#if defined(__OPTIMIZE__) != {int(options.driver == 'O2')}\n"
                '#error "unexpected optimization mode"\n'
                "#endif\n"
                "extern int shared;\n"
            )
        caller = src.with_name('caller.c')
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
        targets = [(arch, arch == 'riscv64') for arch in dict.fromkeys(options.target or MODES)]
        if options.driver != 'standalone' and ('riscv64', True) in targets:
            targets.append(('riscv64', False))
        for arch, soft in targets:
            kind, mode, machine = MODES[arch]
            label = arch
            cross = FLAGS[arch]
            if arch == 'riscv64':
                label += '-lp64' if soft else '-lp64d'
                if not soft:
                    cross = ['--target=riscv64-linux-gnu', '-march=rv64imfd', '-mabi=lp64d']
            runtime = Path(directory) / label
            runtime.mkdir()
            libs = build_runtime(options.clang, cross, runtime, options.builtins, arch, soft)
            text, other, names = SOURCE, CALLER, NAMES.copy()
            receivers = ['ten']
            if not soft or libs:
                text += FP_SOURCE
                other += FP_CALLER
                names += FP_NAMES
                receivers += ['receiver', 'va_receiver']
                if machine != 'EM_386':
                    text += WIDE_SOURCE
                    names.append('fp_wide')
            if kind == uc.UC_ARCH_X86 or libs:
                text += EXTENDED_SOURCE
                other += EXTENDED_CALLER
                names += ['fp_ld_in', 'fp_ld_out']
                receivers.append('ld_receiver')
            if arch == 'aarch64':
                text += HFA_DECL + HFA_SOURCE
                other += HFA_DECL + HFA_CALLER
                names.append('fp_aggregate')
                receivers.append('transform')
            caller.write_text(other)
            if options.driver != "standalone":
                text = text.replace("extern int shared;", '#include "shared.h"')
            src.write_text(text)
            obj = src.with_suffix('.o')
            if options.driver == "standalone":
                flags = ["--experimental-elf=" + arch]
            else:
                flags = ["--native-elf", "--target", arch + "-linux", "-c", "--internal-cpp",
                         "-ffreestanding", "-" + options.driver]
                if arch == "riscv64":
                    flags.append("-mabi=lp64" if soft else "-mabi=lp64d")
                if arch == "i386-16":
                    flags.append("-mregparm=3")
                if arch != "i386-16":
                    check_pic(options.rnqcc.resolve(), flags, arch, runtime)
            subprocess.run([options.rnqcc.resolve(), *flags, "-g", src, "-o", obj], check=True)
            subprocess.run(['llvm-dwarfdump', '--verify', obj], check=True, stdout=subprocess.DEVNULL)
            subprocess.run([options.clang, *cross, '-O2', '-ffreestanding', '-fno-pic',
                            '-fno-stack-protector', '-c', caller, '-o', driver], check=True)
            linked = src.with_suffix('.elf')
            subprocess.run(['ld.lld', '--no-relax', '-T', layout, '-e', 'accumulate',
                            obj, driver, *libs, '-o', linked], check=True)
            subprocess.run(['llvm-dwarfdump', '--verify', linked], check=True, stdout=subprocess.DEVNULL)
            cpu = uc.Uc(kind, mode)
            if kind == uc.UC_ARCH_X86:
                # Unicorn starts with a zero x87 control word (24-bit precision).
                # Use the normal Linux process environment for mixed calls.
                cpu.reg_write(x.UC_X86_REG_FPCW, 0x37f)
                cpu.reg_write(x.UC_X86_REG_FPTAG, 0xffff)
                cpu.reg_write(x.UC_X86_REG_MXCSR, 0x1f80)
            if arch == 'riscv64' and not soft:
                cpu.reg_write(rv.UC_RISCV_REG_MSTATUS, 3 << 13)  # enable F and D
            # Leave space above SP for stack-passed arguments. Real-mode x86
            # needs 16-bit addresses, compiler-rt on RV64 needs a larger image.
            stack, stop = (0x40000, 0x30000) if libs else (STACK, STOP)
            cpu.mem_map(0, stack + 0x2000)
            with obj.open('rb') as stream:
                elf = ELFFile(stream)
                if elf['e_machine'] != machine or elf['e_type'] != 'ET_REL':
                    raise ValueError(f'wrong object header for {arch}')
            with linked.open('rb') as stream:
                elf = ELFFile(stream)
                for section in elf.iter_sections():
                    if section['sh_flags'] & 2 and section['sh_size']:
                        if section['sh_addr'] + section['sh_size'] >= stop:
                            raise ValueError("test image overlaps stack or sentinel")
                        cpu.mem_write(section['sh_addr'], section.data())
                symbols = elf.get_section_by_name('.symtab')
                starts = {name: symbols.get_symbol_by_name(name)[0]['st_value']
                          for name in names + receivers}
                if starts['compare'] % 64:
                    raise ValueError(f'{options.driver} {arch}: compare lost its 64-byte alignment')
                check_locations(elf, starts, src, text, f'{options.driver} {label}')
                for name in names:
                    for args in cases:
                        expected = getattr(oracle, name)(*args)
                        actual = execute(cpu, arch, starts[name], args, stack=stack, stop=stop)
                        if actual != expected:
                            raise AssertionError(f'{label} {name}{args}: {actual} != {expected}')
            print(f'{options.driver} {label}: {len(cases) * len(names)} comparisons passed', flush=True)


if __name__ == '__main__':
    main()
