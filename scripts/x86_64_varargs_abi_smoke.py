#!/usr/bin/env python3
"""Check SysV x86-64 variadic caller lowering and optional mixed-compiler interoperability."""

import argparse
import platform
import re
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE = r'''
extern int printf(const char *, ...);
extern int external(int, ...);
int direct(void) { return external(11, 22, 3.5); }
int many(void) { return external(1, 2, 3, 4, 5, 6, 7, 8, 9); }
int floats(void) { return external(1, 1., 2., 3., 4., 5., 6., 7., 8., 9.); }
int indirect(int (*fn)(int, ...)) { return fn(11, 22, 3.5); }
int formatted(void) { return printf("%d %f", 7, 2.5); }
'''


COMMON = r"""
typedef __builtin_va_list List;
struct Pair { long i; double d; };
typedef int Vec __attribute__((vector_size(16)));
typedef unsigned short Half __attribute__((vector_size(8)));
typedef int (*Callback)(int, double, ...);
int receive(int, double, ...);
int forward(List);
int vectors(Vec, int, ...);
int pairs(double, ...);
Vec sumvec(Vec, Vec);
int fixed(int, int, int, int, int, int, int, ...);
"""

RECEIVER = COMMON + r"""
int pairs(double first, ...) {
    List ap;
    __builtin_va_start(ap, first);
    _Complex float f = __builtin_va_arg(ap, _Complex float);
    _Complex double d = __builtin_va_arg(ap, _Complex double);
    _Complex double e = __builtin_va_arg(ap, _Complex double);
    double middle = __builtin_va_arg(ap, double);
    // The pair spills as a unit. The next scalar can still use XMM7.
    _Complex double spilled = __builtin_va_arg(ap, _Complex double);
    double tail = __builtin_va_arg(ap, double);
    _Complex float last = __builtin_va_arg(ap, _Complex float);
    _Complex long double wide = __builtin_va_arg(ap, _Complex long double);
    __builtin_va_end(ap);
    if (first!=1 || __real__ f!=2 || __imag__ f!=3) return 15;
    if (__real__ d!=4 || __imag__ d!=5 || __real__ e!=4 || __imag__ e!=5) return 16;
    if (middle!=6 || __real__ spilled!=4 || __imag__ spilled!=5 || tail!=7) return 17;
    if (__real__ last!=2 || __imag__ last!=3 || __real__ wide!=8 || __imag__ wide!=9) return 18;
    return 0;
}
int vectors(Vec first, int n, ...) {
    List ap;
    __builtin_va_start(ap, n);
    Vec arg = __builtin_va_arg(ap, Vec);
    Vec sum = sumvec(first, arg);
    if (sum[0]!=6 || sum[1]!=8 || sum[2]!=10 || sum[3]!=12) return 10;
    Half h = __builtin_va_arg(ap, Half);
    if (h[0]!=101 || h[3]!=104) return 11;
    for (int i=0; i<6; ++i)
        if (__builtin_va_arg(ap, double) != i+0.25) return 12;
    // The last double spilled. The following vector must be realigned.
    Vec spilled = __builtin_va_arg(ap, Vec);
    if (spilled[0]!=5 || spilled[1]!=6 || spilled[2]!=7 || spilled[3]!=8) return 13;
    if (__builtin_va_arg(ap, long) != 1001L) return 14;
    __builtin_va_end(ap);
    return 0;
}
int receive(int n, double f, ...) {
    List a, b;
    __builtin_va_start(a, f);
    __builtin_va_copy(b, a);
    if (sizeof a != 24 || n != 7 || f != 0.5) return 1;
    if (forward(b)) return 2;
    if (__builtin_va_arg(b, int) != 12) return 3;
    __builtin_va_end(b);
    struct Pair first = __builtin_va_arg(a, struct Pair);
    if (first.i != 41 || first.d != 1.5) return 4;
    for (int i = 12; i <= 15; i++)
        if (__builtin_va_arg(a, int) != i) return 5;
    // GP exhausted. The mixed pair must spill without consuming an XMM slot.
    struct Pair second = __builtin_va_arg(a, struct Pair);
    if (second.i != 42 || second.d != 2.5) return 6;
    for (int i = 3; i <= 10; i++)
        if (__builtin_va_arg(a, double) != i + 0.5) return 7;
    if (__builtin_va_arg(a, long) != 99L) return 8;
    __builtin_va_end(a);
    return 0;
}
int fixed(int a, int b, int c, int d, int e, int f, int g, ...) {
    List ap;
    __builtin_va_start(ap, g);
    int value = __builtin_va_arg(ap, int);
    __int128 wide = __builtin_va_arg(ap, __int128);
    long double ld = __builtin_va_arg(ap, long double);
    __builtin_va_end(ap);
    return g != 7 || value != 8 || wide != ((__int128)5 << 80) || ld != 4.25L;
}
"""

CALLER = COMMON + r"""
Vec sumvec(Vec left, Vec right) { return left + right; }
int forward(List ap) {
    struct Pair p = __builtin_va_arg(ap, struct Pair);
    return p.i != 41 || p.d != 1.5;
}
int invoke(Callback fn) {
    struct Pair first = {41, 1.5}, second = {42, 2.5};
    return fn(7, 0.5, first, 12, 13, 14, 15, second,
              3.5, 4.5, 5.5, 6.5, 7.5, 8.5, 9.5, 10.5, 99L);
}
int main(void) {
    _Complex float f; __real__ f=2; __imag__ f=3;
    _Complex double d; __real__ d=4; __imag__ d=5;
    _Complex long double wide; __real__ wide=8; __imag__ wide=9;
    int result = pairs(1, f, d, d, 6.0, d, 7.0, f, wide);
    if (result) return result;
    if (fixed(1,2,3,4,5,6,7,8, (__int128)5 << 80, 4.25L)) return 9;
    Vec a = {1,2,3,4}, b = {5,6,7,8};
    Half h = {101,102,103,104};
    int r = vectors(a, 7, b, h, 0.25,1.25,2.25,3.25,4.25,5.25,b,1001L);
    if (r) return r;
    return invoke(receive);
}
"""


def runtime(directory, compiler, host_cc, optimized):
    mac = platform.system() == 'Darwin'
    target = 'x86_64-macos' if mac else 'x86_64-linux'
    host = [host_cc] + (['-arch', 'x86_64'] if mac else ['-m64'])
    rn = [str(compiler.resolve()), '--target', target, '-S']
    if optimized:
        rn.append('--optimize')
    for role, source in [('caller', CALLER), ('receiver', RECEIVER)]:
        path = directory / (role + '.i')
        path.write_text(source)
        subprocess.run(rn + [path, '-o', path.with_suffix('.s')], check=True)
    for caller, receiver in [('s', 'i'), ('i', 's'), ('s', 's')]:
        exe = directory / 'check'
        subprocess.run(host + ['-O2', directory / ('caller.' + caller),
                               directory / ('receiver.' + receiver), '-o', exe], check=True)
        subprocess.run([exe], check=True, timeout=10)
        print(f'{target} {host_cc} caller={caller} receiver={receiver} passed (optimized={optimized})')


def boot_linux(directory, args):
    """Run both compiler directions and optimization modes in one initramfs."""
    def run(*command, **kwargs):
        return subprocess.run(command, cwd=directory, check=True, **kwargs)

    clang = ['clang', '--target=x86_64-linux-gnu', '-c']
    reference = [args.cross_gcc, '-c'] if args.cross_gcc else clang
    flags = ['-ffreestanding', '-fno-stack-protector', '-O2']
    run(*clang, ROOT / 'tests/fixtures/linux_x86_64/init.s', '-o', 'start.o')
    objects = ['start.o', 'entry.o']
    entry = ['extern long write(int, const void *, unsigned long);', 'int main(void) {']
    for index in range(4):
        # Give each pair its own external names so all four can share PID 1.
        for role, source in [('caller', CALLER), ('receiver', RECEIVER)]:
            stem = f'{role}{index}'
            source = re.sub(r'\b(main|invoke|receive|fixed|forward|vectors|pairs|sumvec)\b',
                            rf'\g<1>{index}', source)
            (directory / (stem + '.i')).write_text(source)
            if (index % 2 == 0) == (role == 'receiver'):
                opt = ['--optimize'] if index >= 2 else []
                run(args.rnqcc.resolve(), '--target', 'x86_64-linux', '-ffreestanding',
                    *opt, '-S', stem + '.i', '-o', stem + '.s')
                run(*clang, stem + '.s', '-o', stem + '.o')
            else:
                run(*reference, *flags, stem + '.i', '-o', stem + '.o')
            objects.append(stem + '.o')
        entry.append(f'extern int main{index}(void); if (main{index}()) return {index + 1};')
    entry.append(r'write(1, "VARARGS PASS\n", 13); return 0; }')
    (directory / 'entry.c').write_text('\n'.join(entry))
    run(*clang, *flags, 'entry.c', '-o', 'entry.o')
    run(args.linker, '-m', 'elf_x86_64', '-static', '-o', 'init', *objects)
    with (directory / 'init.cpio').open('wb') as archive:
        run('cpio', '-o', '-H', 'newc', input=b'init\n', stdout=archive)
    log = run('qemu-system-x86_64', '-m', '512M', '-icount', 'shift=3',
              '-display', 'none', '-serial', 'stdio', '-monitor', 'none', '-no-reboot',
              '-kernel', args.kernel.resolve(), '-initrd', 'init.cpio', '-append',
              'console=ttyS0 panic=1 rdinit=/init', stdout=subprocess.PIPE,
              text=True, timeout=90).stdout
    if 'VARARGS PASS' not in log or 'reboot: Restarting system' not in log:
        raise RuntimeError(log)
    print(f'x86-64 Linux mixed {reference[0]}/rnqcc varargs passed under QEMU')


def function_body(assembly, name):
    match = re.search(rf'(?m)^{name}:\s*\n(.*?)(?=^\s*\.size\s+{name}\b|^\s*\.globl\s|\Z)',
                      assembly, re.DOTALL | re.MULTILINE)
    if match is None:
        raise AssertionError(f"missing function {name}")
    return match.group(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--rnqcc', type=Path, default=ROOT / 'target/release/rnqcc')
    parser.add_argument('--host-cc', action='append', default=[],
                        help='link and run x86-64 tests with this compiler (repeatable)')
    parser.add_argument('--kernel', type=Path, help='boot mixed Linux objects with this bzImage')
    parser.add_argument('--cross-gcc', help='x86_64-linux-gnu-gcc for the reference objects in --kernel')
    parser.add_argument('--linker', default='ld.lld', help='ELF linker for --kernel')
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='rnqcc-x86-varargs-') as directory:
        if args.kernel:
            boot_linux(Path(directory), args)
        source = Path(directory) / 'probe.i'
        assembly = Path(directory) / 'probe.s'
        source.write_text(SOURCE)
        for optimized in (False, True):
            command = [str(args.rnqcc.resolve()), '--target', 'x86_64-linux']
            if optimized:
                command.append('--optimize')
            command += ['-S', str(source), '-o', str(assembly)]
            subprocess.run(command, check=True, capture_output=True, text=True)
            asm = assembly.read_text()
            for name, count, callee in (
                ('direct', 1, 'external@PLT'),
                ('many', 0, 'external@PLT'),
                ('floats', 8, 'external@PLT'),
                ('indirect', 1, '*%r10'),
                ('formatted', 1, 'printf@PLT'),
            ):
                body = function_body(asm, name)
                # An optimized sibling call can reuse the incoming return address.
                transfer = re.search(rf'(?m)^\s*(?:call|jmp) {re.escape(callee)}\s*$', body)
                if transfer is None:
                    raise AssertionError(f'{name}: missing call {callee}\n{body}')
                if not re.search(rf'\bmovb \${count}, %al\b', body[:transfer.start()]):
                    raise AssertionError(f'{name}: expected %al={count}\n{body}')
            for cc in args.host_cc:
                runtime(Path(directory), args.rnqcc, cc, optimized)
            print(f'x86-64 variadic caller ABI checks passed (optimized={optimized})')


if __name__ == '__main__':
    main()
