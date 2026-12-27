#!/usr/bin/env python3
"""Compile selected upstream libc-test programs with rnqcc and execute them in QEMU.

Use the distro build directory and a trusted, unpacked libc-test tree.
The cases exercise facilities enabled by the ARM64 guest configuration.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import os
import re
import shutil
from pathlib import Path
import subprocess
import tempfile

from linux_arm64_bundle import console_line

ROOT = Path(__file__).resolve().parents[1]
SUITE = {
    "functional": """
        argv basename clocale_mbfuncs clock_gettime dirname env fcntl fdopen fnmatch
        fscanf fwscanf iconv_open inet_pton ipc_msg ipc_sem ipc_shm mbc memstream
        popen pthread_cond pthread_mutex pthread_robust pthread_tsd qsort random
        search_hsearch search_insque search_lsearch search_tsearch sem_init setjmp
        snprintf socket spawn sscanf sscanf_long stat strftime string string_memcpy
        string_memmem string_memset string_strchr string_strcspn string_strstr
        strptime strtod strtod_simple strtof strtol strtold swprintf time udiv
        ungetc utime vfork wcsstr wcstol
    """,
    "regression": """
        dn_expand-empty dn_expand-ptr-0 fflush-exit fgets-eof fgetwc-buffering
        flockfile-list ftello-unflushed-append iconv-roundtrips inet_ntop-v4mapped
        inet_pton-empty-last-field iswspace-null lrand48-signextend lseek-large
        malloc-0 printf-fmt-g-round printf-fmt-g-zeros printf-fmt-n
        pthread_condattr_setclock pthread_exit-dtor pthread_rwlock-ebusy
        regex-backref-0 regex-bracket-icase regex-ere-backref regex-escaped-high-byte
        regex-negated-range regexec-nosub rewind-clear-error scanf-bytes-consumed
        scanf-match-literal-eof scanf-nullbyte-char setvbuf-unget sscanf-eof
        strverscmp syscall-sign-extend uselocale-0 wcsstr-false-negative
    """,
    "math": """
        copysign copysignf fabs fabsf floor floorf fmax fmin fmod fmodf frexp frexpf
        ldexp ldexpf modf modff nextafter nextafterf round roundf sqrt sqrtf trunc truncf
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


class Build:
    def __init__(self, args, out, *, reference=False):
        self.args = args
        self.out = out
        self.reference = reference
        self.dsos = {}
        source = args.work / "musl-1.2.5"
        self.musl = out / source.name if reference else source
        self.lib = self.musl / "lib"
        self.compiler = [args.rnqcc]
        if reference:
            shutil.copytree(source, self.musl, ignore=shutil.ignore_patterns("obj", "lib", "config.mak"))
            self.compiler = ["clang", "--target=aarch64-linux-gnu", "-mno-outline-atomics", "-w"]
        runtime = out if reference else args.work / "runtime"
        self.rt = [
            runtime / (Path(name).name + ".o")
            for name in (ROOT / "tests/fixtures/linux_arm64/builtins.txt").read_text().split()
        ]
        self.common = args.source / "src/common"
        self.flags = ["-O2", "-fPIC", "-nostdinc", "-I", self.common]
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
        # Clang also emits libcalls for complex multiplication.
        self.rt.extend(self.out / f"{name}.o" for name in ("multc3", "muldc3", "mulsc3"))
        for obj in self.rt:
            source = builtins / ("aarch64" if obj.stem == "fp_mode" else "") / (obj.stem + ".c")
            run(*self.compiler, *self.flags, "-ffreestanding", "-I", builtins, "-c", source, "-o", obj)
        run(*cmd, "LDFLAGS=-fuse-ld=lld -Wl,-Bsymbolic,-z,defs",
            "LIBCC=" + " ".join(map(str, self.rt)), "lib/libc.so",
            cwd=self.musl, stdout=subprocess.DEVNULL)

    def compile(self, src):
        obj = self.out / f"{src.parent.name}-{src.stem}.o"
        run(*self.compiler, *self.flags, "-c", src, "-o", obj,
            env={**os.environ, "RNQCC_LINUX_CC": "aarch64-linux"})
        return obj

    def build_dsos(self, cases):
        for dso in sorted({DSOS[c] for c in cases if c in DSOS}):
            obj = self.compile(self.args.source / "src" / f"{dso}.c")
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
            if self.args.linkage not in ("both", "static" if static else "shared"):
                continue
            result.append(self.link(case, obj, static))
        return result

    def build(self, cases):
        if self.args.linkage != "static":
            self.build_dsos(cases)
        elif "functional/tls_align" in cases:
            self.build_dsos(["functional/tls_align"])
        common = [p for p in sorted(self.common.glob("*.c")) if p.stem != "runtest"]
        with ThreadPoolExecutor(self.args.jobs) as pool:
            run("llvm-ar", "rcs", self.out / "libtest.a", *pool.map(self.compile, common))
            runner = self.link("common/runtest", self.compile(self.common / "runtest.c"), static=True)
            runs = [exe for group in pool.map(self.test, cases) for exe in group]
        if not runs:
            raise SystemExit("Selected cases require --linkage shared or both")
        return runner, runs

    def boot(self, runner, runs):
        listing = [
            "dir /dev 755 0 0", "nod /dev/console 600 0 0 c 5 1",
            "dir /proc 755 0 0", "dir /bin 755 0 0", "dir /etc 755 0 0",
            "dir /tmp 1777 0 0", "dir /lib 755 0 0", "dir /tests 755 0 0",
            f"file /bin/busybox {self.args.work}/busybox 755 0 0",
            "slink /bin/sh busybox 777 0 0", "slink /bin/echo busybox 777 0 0", "file /init init 755 0 0",
            f"file /lib/libc.so {self.lib}/libc.so 755 0 0",
            "slink /lib/ld-musl-aarch64.so.1 libc.so 777 0 0",
            f"file /bin/runtest {runner} 755 0 0",
            *(f"file /tests/{p.name} {p} 755 0 0" for p in runs),
        ]
        listing.extend(["dir /tmp/src 755 0 0", "dir /tmp/src/functional 755 0 0"])
        for dso, (_, shared) in self.dsos.items():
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
        log = self.args.work / ("libc-test-clang.log" if self.reference else "libc-test.log")
        with log.open("wb") as output:
            run(*cmd, cwd=self.out, stdout=output, timeout=self.args.timeout)
        lines = [console_line(s) for s in log.read_text(errors="replace").splitlines()]
        failures = {}
        current, diagnostics = None, []
        results = set()
        for line in lines:
            if line.startswith("RUN /tests/"):
                current, diagnostics = line.removeprefix("RUN /tests/"), []
            elif line.startswith("RESULT "):
                _, code, path = line.split()
                if path != f"/tests/{current}" or current in results:
                    raise SystemExit(f"Unexpected result in {log}: {line}")
                results.add(current)
                if code != "0":
                    failures[current] = (code, diagnostics)
                current = None
            elif current:
                diagnostics.append(line)
        if results != {p.name for p in runs} or "reboot: Power down" not in lines:
            raise SystemExit(f"Incomplete libc-test run in {log}")
        print(f"{label} libc-test passed {len(runs) - len(failures)}/{len(runs)} programs")
        for name in failures:
            print(f"FAIL {label} {name} (see {log})")
        return failures


def benchmark(args, cases, reference=False):
    with tempfile.TemporaryDirectory(prefix="rnqcc-libc-") as name:
        build = Build(args, Path(name), reference=reference)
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
    failures = benchmark(args, list(dict.fromkeys(cases)))
    if args.compare_clang:
        control = benchmark(args, list(dict.fromkeys(cases)), reference=True)
        if failures != control:
            diff = [name for name in failures.keys() | control.keys()
                    if failures.get(name) != control.get(name)]
            raise SystemExit(f"Different results from Clang for {sorted(diff)}")
        # Only the documented, unsupported strptime extensions may fail on
        # both builds. A shared timeout or a common crash is still a failure.
        for name, (code, messages) in failures.items():
            if (name not in ("functional-strptime", "functional-strptime-static")
                    or code != "1" or len(messages) != 6
                    or not all(re.search(r'"%[Fsz]": failed to parse', m) for m in messages[:-1])
                    or messages[-1] != f"FAIL /tests/{name} [status 1]"):
                raise SystemExit(f"Unexpected shared failure in {name}")
        print("PASS identical rnqcc and Clang results, including all failure diagnostics")
    elif failures:
        raise SystemExit(f"{len(failures)} libc-test failures")
if __name__ == "__main__":
    main()
