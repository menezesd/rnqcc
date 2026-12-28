#!/usr/bin/env python3
"""Compile selected upstream libc-test programs with rnqcc and execute them in QEMU.

Use the distro build directory and a trusted, unpacked libc-test tree.
The cases exercise facilities enabled by the ARM64 guest configuration.
"""
import argparse
import os
import re
import shutil
import subprocess
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from linux_arm64_bundle import console_line

ROOT = Path(__file__).resolve().parents[1]
SUITE = {
    "functional": """
        argv basename clocale_mbfuncs clock_gettime crypt dirname dlopen env fcntl fdopen fnmatch
        fscanf fwscanf iconv_open inet_pton ipc_msg ipc_sem ipc_shm mbc memstream
        popen pthread_cancel pthread_cancel-points pthread_cond pthread_mutex pthread_mutex_pi
        pthread_robust pthread_tsd qsort random
        search_hsearch search_insque search_lsearch search_tsearch sem_init sem_open setjmp
        snprintf socket spawn sscanf sscanf_long stat strftime string string_memcpy
        string_memmem string_memset string_strchr string_strcspn string_strstr
        strptime strtod strtod_long strtod_simple strtof strtol strtold swprintf tgmath time
        tls_align tls_align_dlopen tls_init tls_init_dlopen tls_local_exec
        udiv ungetc utime vfork wcsstr wcstol
    """,
    "regression": """
        dn_expand-empty dn_expand-ptr-0 execle-env fflush-exit fgets-eof fgetwc-buffering
        flockfile-list ftello-unflushed-append getpwnam_r-crash getpwnam_r-errno
        iconv-roundtrips inet_ntop-v4mapped
        inet_pton-empty-last-field iswspace-null lrand48-signextend lseek-large
        malloc-0 mbsrtowcs-overflow memmem-oob memmem-oob-read printf-1e9-oob
        printf-fmt-g-round printf-fmt-g-zeros printf-fmt-n pthread-robust-detach
        pthread_cancel-sem_wait pthread_cond_wait-cancel_ignored pthread_condattr_setclock
        pthread_exit-cancel pthread_exit-dtor pthread_once-deadlock pthread_rwlock-ebusy
        putenv-doublefree regex-backref-0 regex-bracket-icase regex-ere-backref
        regex-escaped-high-byte regex-negated-range regexec-nosub rewind-clear-error
        rlimit-open-files scanf-bytes-consumed scanf-match-literal-eof scanf-nullbyte-char
        sem_close-unmap setvbuf-unget sigaltstack sigprocmask-internal sigreturn sscanf-eof
        strverscmp syscall-sign-extend tls_get_new-dtv uselocale-0 wcsncpy-read-overflow
        wcsstr-false-negative
    """,
    "math": """
        ceil ceilf copysign copysignf fabs fabsf fdim fdimf fenv floor floorf fma fmaf
        fmax fmaxf fmin fminf fmod fmodf fpclassify frexp frexpf ilogb ilogbf isless
        ldexp ldexpf llrint llrintf llround llroundf logb logbf lrint lrintf lround
        lroundf modf modff nearbyint nearbyintf nextafter nextafterf remainder remainderf
        remquo remquof rint rintf round roundf scalbln scalblnf scalbn scalbnf sqrt
        sqrtf trunc truncf
    """,
}


# Match the upstream per-test .mk files. Some tests call dlopen with a
# pathname relative to the test directory, others use the loader search path.
DSOS = {
    "functional/dlopen": "functional/dlopen_dso",
    "functional/tls_align": "functional/tls_align_dso",
    "functional/tls_align_dlopen": "functional/tls_align_dso",
    "functional/tls_init_dlopen": "functional/tls_init_dso",
    "regression/tls_get_new-dtv": "regression/tls_get_new-dtv_dso",
}
DYNAMIC_ONLY = DSOS.keys() - {"functional/tls_align"}


def run(*args, **kwargs):
    return subprocess.run(args, check=True, **kwargs)


def read_results(log, expected):
    """Require one complete RUN/RESULT pair per executable and a clean shutdown."""
    failures = {}
    pending = set(expected)
    current, diagnostics = None, []
    shutdown = False
    for raw in log.read_text(errors="replace").splitlines():
        line = console_line(raw)
        if line == "reboot: Power down":
            if pending:
                raise SystemExit(f"Incomplete libc-test run in {log}, missing {sorted(pending)}")
            shutdown = True
        elif line.startswith("RUN /tests/"):
            name = line.removeprefix("RUN /tests/")
            if current is not None or name not in pending:
                raise SystemExit(f"Unexpected test in {log}: {line}")
            current, diagnostics = name, []
        elif line.startswith("RESULT "):
            result = re.fullmatch(r"RESULT (\d+) /tests/(\S+)", line)
            if not result or result[2] != current:
                raise SystemExit(f"Unexpected result in {log}: {line}")
            pending.remove(current)
            if result[1] != "0":
                failures[current] = (result[1], diagnostics)
            current = None
        elif current is not None:
            diagnostics.append(line)
    if not shutdown:
        raise SystemExit(f"No clean shutdown after libc-test in {log}, missing {sorted(pending)}")
    return failures


def compare_results(failures, control):
    if failures != control:
        diff = [name for name in failures.keys() | control.keys()
                if failures.get(name) != control.get(name)]
        raise SystemExit(f"Different results from Clang for {sorted(diff)}")
    # musl 1.2.5 lacks these strptime conversions. Never allow a common
    # timeout, signal, extra diagnostic or failure of a different input.
    expected = [
        '23: "%F": failed to parse "1856-07-10"',
        '23: "%s": failed to parse "683078400"',
        '47: "%z": failed to parse "+0200"',
        '47: "%z": failed to parse "-0530"',
        '47: "%z": failed to parse "-06"',
    ]
    for name, (code, messages) in failures.items():
        if (name not in ("functional-strptime", "functional-strptime-static")
                or code != "1" or len(messages) != len(expected) + 1
                or any(not msg.endswith("/src/functional/strptime.c:" + suffix)
                       for msg, suffix in zip(messages, expected))
                or messages[-1] != f"FAIL /tests/{name} [status 1]"):
            raise SystemExit(f"Unexpected shared failure in {name}")


class Build:
    def __init__(self, args, out, *, reference=False, native_opt=None):
        self.args = args
        self.out = out
        self.reference = reference
        self.native_opt = native_opt
        self.linkage = "static" if native_opt else args.linkage
        self.dsos = {}
        source = args.work / "musl-1.2.5"
        self.musl = out / source.name if reference else source
        self.lib = self.musl / "lib"
        self.compiler = [args.rnqcc]
        if reference:
            shutil.copytree(source, self.musl, ignore=shutil.ignore_patterns("obj", "lib", "config.mak"))
            # Use ELF TLS even on hosts that default to emulation. The math
            # tests observe exception flags, including on untaken branches.
            self.compiler = ["clang", "--target=aarch64-linux-gnu", "-mno-outline-atomics",
                             "-fno-emulated-tls", "-ffp-model=strict", "-w"]
        runtime = out if reference else args.work / "runtime"
        self.rt = [
            runtime / (Path(name).name + ".o")
            for name in (ROOT / "tests/fixtures/linux_arm64/builtins.txt").read_text().split()
        ]
        self.common = args.source / "src/common"
        if native_opt:
            self.compiler += ["--native-elf", "--target", "aarch64-linux", "--internal-cpp"]
        mode = [f"-{native_opt}"] if native_opt else ["-O2", "-fPIC"]
        self.flags = [*mode, "-nostdinc", "-I", self.common]
        for name in ("obj/include", "include", "arch/aarch64", "arch/generic"):
            self.flags.extend(["-isystem", self.musl / name])

    def build_reference(self):
        # Both the reference tests and the entire reference libc are compiled
        # with Clang, in isolation from the distribution and its build audit.
        make = shutil.which("gmake") or "make"
        cmd = [make, f"-j{self.args.jobs}", "ARCH=aarch64", "CC=" + " ".join(self.compiler),
               "AR=llvm-ar", "RANLIB=llvm-ranlib"]
        run(*cmd, "lib/libc.a", "lib/crt1.o", "lib/crti.o", "lib/crtn.o", "lib/Scrt1.o",
            cwd=self.musl, stdout=subprocess.DEVNULL)
        builtins = self.args.work / "compiler-rt-19.1.7.src/lib/builtins"
        for obj in self.rt:
            source = builtins / ("aarch64" if obj.stem == "fp_mode" else "") / (obj.stem + ".c")
            run(*self.compiler, *self.flags, "-ffreestanding", "-I", builtins, "-c", source, "-o", obj)
        if self.linkage == "static":
            return
        run(*cmd, "LDFLAGS=-fuse-ld=lld -Wl,-Bsymbolic,-z,defs",
            "LIBCC=" + " ".join(map(str, self.rt)), "lib/libc.so",
            cwd=self.musl, stdout=subprocess.DEVNULL)

    def compile(self, src):
        obj = self.out / f"{src.parent.name}-{src.stem}.o"
        env = os.environ.copy()
        if self.native_opt:
            # Exercise the ordinary -c driver, including the test harness.
            env.pop("RNQCC_LINUX_CC", None)
        else:
            env["RNQCC_LINUX_CC"] = "aarch64-linux"
        run(*self.compiler, *self.flags, "-c", src, "-o", obj, env=env)
        return obj

    def build_dsos(self, cases):
        for dso in sorted({DSOS[c] for c in cases if c in DSOS}):
            obj = self.compile(self.args.source / "src" / f"{dso}.c")
            if self.linkage == "static":
                self.dsos[dso] = obj, None
                continue
            shared = self.out / (Path(dso).name + ".so")
            run("ld.lld", "-m", "aarch64elf", "-shared", "-z", "defs",
                "-soname", shared.name, "-o", shared, obj, "-L", self.lib, "-lc")
            self.dsos[dso] = obj, shared

    def link(self, case, obj, static=False):
        if static:
            flags = ["-static", self.lib / "crt1.o"]
            libc = [self.lib / "libc.a", *self.rt]
        else:
            flags = ["-pie", "--dynamic-linker", "/lib/ld-musl-aarch64.so.1", self.lib / "Scrt1.o"]
            libc = ["-L", self.lib, "-lc"]
        if case == "functional/dlopen":
            flags.append("--export-dynamic")
        if case == "functional/tls_align":
            flags.append(self.dsos[DSOS[case]][0 if static else 1])
        exe = self.out / (case.replace("/", "-") + ("-static" if static else ""))
        run("ld.lld", "-m", "aarch64elf", "--gc-sections", "-o", exe, *flags, self.lib / "crti.o",
            obj, self.out / "libtest.a", *libc, self.lib / "crtn.o")
        return exe

    def test(self, case):
        obj = self.compile(self.args.source / "src" / f"{case}.c")
        result = []
        for static in (False, True):
            if static and case in DYNAMIC_ONLY:
                continue
            if self.linkage not in ("both", "static" if static else "shared"):
                continue
            result.append(self.link(case, obj, static))
        return result

    def build(self, cases):
        self.build_dsos(cases)
        common = [p for p in sorted(self.common.glob("*.c")) if p.stem != "runtest"]
        with ThreadPoolExecutor(self.args.jobs) as pool:
            run("llvm-ar", "rcs", self.out / "libtest.a", *pool.map(self.compile, common))
            runner = self.link("common/runtest", self.compile(self.common / "runtest.c"), static=True)
            runs = [exe for group in pool.map(self.test, cases) for exe in group]
        if self.native_opt and len(runs) != len(cases):
            raise SystemExit("Incomplete native ELF static test set")
        return runner, runs

    def boot(self, runner, runs):
        listing = [
            "dir /dev 755 0 0", "nod /dev/console 600 0 0 c 5 1",
            "dir /proc 755 0 0", "dir /bin 755 0 0", "dir /etc 755 0 0",
            "dir /tmp 1777 0 0", "dir /lib 755 0 0", "dir /tests 755 0 0",
            f"file /bin/busybox {self.args.work}/busybox 755 0 0",
            "slink /bin/sh busybox 777 0 0", "slink /bin/echo busybox 777 0 0", "file /init init 755 0 0",
            f"file /bin/runtest {runner} 755 0 0",
            *(f"file /tests/{p.name} {p} 755 0 0" for p in runs),
        ]
        if self.linkage != "static":
            listing.extend([
                f"file /lib/libc.so {self.lib}/libc.so 755 0 0",
                "slink /lib/ld-musl-aarch64.so.1 libc.so 777 0 0",
                "dir /tmp/src 755 0 0", "dir /tmp/src/functional 755 0 0",
            ])
        for dso, (_, shared) in self.dsos.items():
            if shared is None:
                continue
            listing.append(f"file /lib/{shared.name} {shared} 755 0 0")
            if dso == "functional/dlopen_dso":
                listing.append(f"slink /tests/{shared.name} /lib/{shared.name} 777 0 0")
            elif dso.startswith("functional/"):
                listing.append(f"slink /tmp/src/{dso}.so /lib/{shared.name} 777 0 0")
        (self.out / "init.list").write_text("\n".join(listing) + "\n")
        (self.out / "init").write_text("""#!/bin/sh
export PATH=/bin
busybox mount -t devtmpfs devtmpfs /dev
busybox mount -t proc proc /proc
busybox mkdir -p /dev/shm
busybox ifconfig lo up
cd /tmp
for exe in /tests/*; do
    case "$exe" in *.so) continue;; esac
    echo "RUN $exe"
    runtest -t @TIMEOUT@ "$exe"
    echo "RESULT $? $exe"
done
busybox poweroff -f
""".replace("@TIMEOUT@", str(self.args.test_timeout)))
        with (self.out / "tests.cpio").open("wb") as stream:
            run(self.args.work / "linux-6.6.1/usr/gen_init_cpio", "init.list",
                cwd=self.out, stdout=stream)
        cmd = [self.args.qemu, "-machine", "virt", "-cpu", "cortex-a57", "-m", "512M",
               "-smp", "2", "-display", "none", "-serial", "stdio", "-monitor", "none",
               "-no-reboot", "-kernel", self.args.work / "Image", "-initrd", "tests.cpio",
               "-append", "quiet console=ttyAMA0 panic=1 rdinit=/init"]
        label = "clang" if self.reference else "rnqcc"
        if self.native_opt:
            label = f"native-{self.native_opt}"
        log = self.args.work / ("libc-test.log" if label == "rnqcc" else f"libc-test-{label}.log")
        with log.open("wb") as output:
            run(*cmd, cwd=self.out, stdout=output, timeout=self.args.timeout)
        failures = read_results(log, (p.name for p in runs))
        print(f"{label} libc-test passed {len(runs) - len(failures)}/{len(runs)} programs")
        for name, (code, _) in failures.items():
            print(f"{label} {name} exited with status {code} (see {log})")
        return failures


def benchmark(args, cases, reference=False, native_opt=None):
    with tempfile.TemporaryDirectory(prefix="rnqcc-libc-") as name:
        build = Build(args, Path(name), reference=reference, native_opt=native_opt)
        if reference:
            build.build_reference()
        return build.boot(*build.build(cases))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("source", type=Path)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--qemu", default="qemu-system-aarch64")
    parser.add_argument("--linkage", choices=["static", "shared", "both"], default="both")
    parser.add_argument("--case", action="append", help="group/test without .c, repeatable")
    parser.add_argument("--compare-clang", action="store_true",
                        help="also build a separate Clang musl and require identical results")
    parser.add_argument("--compare-native-elf", action="store_true",
                        help="also compare static --native-elf builds at -O0 and -O2 with Clang")
    parser.add_argument("--jobs", type=int, default=6)
    parser.add_argument("--timeout", type=int, default=300, help="seconds per complete QEMU boot")
    parser.add_argument("--test-timeout", type=int, default=30,
                        help="seconds per guest program, including emulation overhead")
    args = parser.parse_args()
    if min(args.timeout, args.test_timeout, args.jobs) <= 0:
        parser.error("timeouts and jobs must be positive")
    args.work = args.work.resolve()
    args.source = args.source.resolve()
    cases = args.case or [f"{group}/{name}" for group, items in SUITE.items() for name in items.split()]
    if any(not re.fullmatch(r"[a-z]+/[a-zA-Z0-9_-]+", case) for case in cases):
        parser.error("--case requires a group and basename")
    cases = list(dict.fromkeys(cases))
    static = [case for case in cases if case not in DYNAMIC_ONLY]
    if args.compare_native_elf and args.linkage == "shared":
        parser.error("--compare-native-elf requires --linkage static or both")
    if (args.linkage == "static" or args.compare_native_elf) and not static:
        parser.error("selected cases have no static programs")
    if args.linkage == "static":
        cases = static
    failures = benchmark(args, cases)
    if args.compare_clang or args.compare_native_elf:
        control = benchmark(args, cases, reference=True)
        compare_results(failures, control)
        print("PASS identical rnqcc and Clang results, including all failure diagnostics")
        if args.compare_native_elf:
            # Reuse the same independent Clang run. Never ignore a failed
            # compilation, missing guest result or unexpected diagnostic.
            expected = {k: v for k, v in control.items() if k.endswith("-static")}
            for opt in ("O0", "O2"):
                native = benchmark(args, static, native_opt=opt)
                compare_results(native, expected)
                print(f"PASS identical native ELF -{opt} and Clang static results")
    elif failures:
        raise SystemExit(f"{len(failures)} libc-test failures")


if __name__ == "__main__":
    main()
