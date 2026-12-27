#!/usr/bin/env python3
"""Compare cc1 built with a host C compiler and with rnqcc's C frontend objects.

Both cc1 programs target the same machine and use the same backend and
libraries. No assembly produced here is executed. Report and retain diagnostics
for every mismatch. Cases rejected by the reference are counted separately.
"""
import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import tempfile


def run(executable, source, output, opt, includes, defines):
    try:
        result = subprocess.run(
            [str(executable), "-quiet", "-w", opt, "-frandom-seed=rnqcc",
             "-nostdinc", *defines, *[s for path in includes for s in ("-isystem", str(path))],
             str(source), "-o", str(output)],
            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=30,
        )
    except subprocess.TimeoutExpired:
        return "timeout", b"timeout"
    if result.returncode:
        return f"exit {result.returncode}", result.stdout
    return "ok", output.read_bytes()


def compare(args, item):
    opt, source = item
    defines = []
    if args.irix_compat and source.name == "20010724-1.c":
        # The 4.7.4 IRIX test refers to system typedefs and permission
        # constants absent from Linux headers. Use the same values in both cc1s.
        defines = ["-Dushort_t=unsigned short", "-DSEM_R=0400", "-DSEM_A=0200"]
    with tempfile.TemporaryDirectory() as tmp:
        asm = Path(tmp, "output.s")
        reference, expected = run(args.reference, source, asm, opt, args.include, defines)
        if reference != "ok":
            cause = expected.decode(errors="replace").splitlines()[:2]
            print(f"{source.name} {opt} reference {reference}: {cause}", flush=True)
            return "reference rejected"
        asm.unlink()
        candidate, actual = run(args.candidate, source, asm, opt, args.include, defines)
        if candidate == "ok" and actual == expected:
            return "identical"
        prefix = args.failures / f"{source.name}-{opt[1:]}"
        prefix.parent.mkdir(parents=True, exist_ok=True)
        Path(str(prefix) + ".reference.s").write_bytes(expected)
        Path(str(prefix) + ".candidate.txt").write_bytes(actual)
        error = candidate if candidate != "ok" else "different assembly"
        print(f"{source.name} {opt} {error}", flush=True)
        return error


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("suite", type=Path, help="gcc/testsuite/gcc.c-torture/execute")
    parser.add_argument("-I", "--include", type=Path, action="append", default=[],
                        help="include directory for target C headers (repeatable)")
    parser.add_argument("--failures", type=Path, default=Path("cc1-mismatches"))
    parser.add_argument("-j", "--jobs", type=int, default=4)
    parser.add_argument("--optimization", choices=["0", "1", "2", "s"], action="append")
    parser.add_argument("--case", default="*.c", help="glob within the suite")
    parser.add_argument("--irix-compat", action="store_true",
                        help="provide IRIX definitions for 20010724-1.c on Linux")
    parser.add_argument("--require-all", action="store_true",
                        help="treat reference rejections as failures too")
    args = parser.parse_args()
    args.reference = args.reference.resolve(strict=True)
    args.candidate = args.candidate.resolve(strict=True)
    if args.reference.samefile(args.candidate):
        parser.error("supply separate reference and candidate cc1 binaries")
    jobs = [(f"-O{opt}", source) for opt in args.optimization or ("0", "2")
            for source in sorted(args.suite.glob(args.case)) if source.is_file()]
    if not jobs or args.jobs < 1:
        parser.error("provide a non-empty suite and a positive job count")
    with ThreadPoolExecutor(args.jobs) as pool:
        counts = Counter(pool.map(lambda job: compare(args, job), jobs))
    print(f"cc1 comparisons across {len(jobs)} inputs {dict(counts)}")
    if args.require_all:
        return int(counts["identical"] != len(jobs))
    return int(not counts["identical"] or
               counts["identical"] + counts["reference rejected"] != len(jobs))


if __name__ == "__main__":
    raise SystemExit(main())
