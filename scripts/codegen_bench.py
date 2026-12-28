"""Compare native code generation. Measurements include driver and process startup."""
import argparse
import json
import platform
import re
import resource
import shutil
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def child_cpu_seconds():
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return usage.ru_utime + usage.ru_stime


def measure(cmd, repeat):
    times = []
    cpu_times = []
    result = None
    for _ in range(repeat):
        cpu_start = child_cpu_seconds()
        start = time.perf_counter()
        current = subprocess.check_output(cmd, timeout=180)
        if result is not None and result != current:
            raise SystemExit(f"non-reproducible output from {cmd}")
        result = current
        times.append(time.perf_counter() - start)
        cpu_times.append(child_cpu_seconds() - cpu_start)
    medians = tuple(round(statistics.median(t) * 1000, 2) for t in (times, cpu_times))
    return medians, result


def metrics(source, name="kernel"):
    """Static assembly counts. SP adjustments include paired pre-index stores."""
    match = re.search(rf"^_?{name}:.*$", source, flags=re.MULTILINE)
    if not match:
        raise ValueError(f"function {name} missing from assembly")
    lines = re.split(r"^\s*\.(?:cfi_endproc|size|globl|global|section|text)\b|^_?main:",
                     source[match.end():], flags=re.MULTILINE)[0]
    insns = [s for s in lines.splitlines() if re.match(r"^\s+[a-zA-Z]", s)]
    stack = [s for s in insns if re.search(
        r"\[(?:sp|x29)\b|\(%[er](?:sp|bp)\)|\b(?:pushq|popq)\b", s)]
    # GCC can omit the optional '#' on AArch64. On x86 only count a
    # subtraction from the stack pointer, not arithmetic on other registers.
    frame = sum(map(int, re.findall(r"\bsub\s+sp,\s*sp,\s*#?(\d+)", lines)))
    frame += sum(map(int, re.findall(r"\[sp,\s*#?-(\d+)\]!", lines)))
    frame += sum(map(int, re.findall(r"\bsubq\s+\$(\d+),\s*%rsp\b", lines)))
    frame += 8 * len(re.findall(r"\bpushq\b", lines))
    return len(insns), len(stack), frame


def candidates(args):
    for cc in [args.clang, args.gcc]:
        for flags in (["-O2"] if args.optimized_only else ["-O0", "-O1", "-O2"]):
            yield Path(cc).name, [cc, flags]
    if args.baseline:
        compiler = args.baseline.resolve()
        if not args.optimized_only:
            yield "baseline", [compiler, "-O0"]
        yield "baseline", [compiler, "-O2"]
    compiler = args.rnqcc.resolve()
    if not args.optimized_only:
        yield "rnqcc", [compiler, "-O0"]
    if args.scalar:
        yield "rnqcc", [compiler, "-O2", "-fno-tree-vectorize"]
    yield "rnqcc", [compiler, "-O2"]


def compare(args, tmp):
    exe, asm, obj = (tmp / n for n in ("bench", "bench.s", "bench.o"))
    reference = {}
    suite = args.suite
    workloads = ["arrays", "floating", "pressure", "branch"] if suite else ["kernel"]
    source = ROOT / "benches" / ("workloads.c" if suite else "codegen.c")
    if suite:
        # Separate objects prevent inlining or folding the measurement loop.
        harness = tmp / "driver.o"
        subprocess.run([args.clang, "-O2", "-c", ROOT / "benches/driver.c",
                        "-o", harness], check=True, timeout=60)
    for name, cmd in candidates(args):
        build = [*cmd, source, "-c", "-o", obj] if suite else [*cmd, source, "-o", exe]
        elapsed, _ = measure(build, args.repeat)
        if suite:
            subprocess.run([args.clang, harness, obj, "-o", exe], check=True, timeout=60)
        subprocess.run([*cmd, "-S", source, "-o", asm], check=True, timeout=60)
        assembly = asm.read_text()
        for work in workloads:
            run = [exe, work, str(args.rounds)] if suite else [exe, str(args.rounds)]
            runtime, result = measure(run, args.repeat)
            if result != reference.setdefault(work, result):
                raise SystemExit(f"checksum mismatch for {name} {cmd[1:]} {work}: "
                                 f"{result!r} vs {reference[work]!r}")
            insns, refs, stack = metrics(assembly, work)
            yield {
                "workload": work, "compiler": name, "flags": ",".join(cmd[1:]),
                "compile_ms": elapsed[0], "compile_cpu_ms": elapsed[1],
                "run_ms": runtime[0], "run_cpu_ms": runtime[1], "bytes": exe.stat().st_size,
                "instructions": insns, "stack_refs": refs, "stack_allocated": stack,
                "checksum": result.decode().strip(),
            }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--baseline", type=Path, help="also measure an earlier rnqcc executable")
    parser.add_argument("--gcc", default=shutil.which("gcc-mp-15") or "gcc")
    parser.add_argument("--clang", default="clang")
    parser.add_argument("--suite", action="store_true",
                        help="compare four workloads with a common separately compiled driver")
    parser.add_argument("--scalar", action="store_true", help="also run rnqcc without SIMD")
    parser.add_argument("--optimized-only", action="store_true")
    parser.add_argument("--json", type=Path, help="write machine-readable measurements")
    parser.add_argument("--repeat", type=int, default=5)
    parser.add_argument("--rounds", type=int, default=10000)
    args = parser.parse_args()
    if min(args.repeat, args.rounds) <= 0:
        parser.error("rounds and repeat must be positive")
    version = subprocess.check_output([args.gcc, "--version"], text=True)
    if "clang" in version.lower():
        parser.error("the gcc command is Clang on this system. Select GNU GCC with --gcc PATH")
    rows = []
    with tempfile.TemporaryDirectory() as tmp:
        for row in compare(args, Path(tmp)):
            if not rows:
                print(*row)
            print(*row.values(), flush=True)
            rows.append(row)
    if args.json:
        report = {"system": platform.platform(), "architecture": platform.machine(),
                  "rounds": args.rounds, "repeat": args.repeat, "suite": args.suite, "rows": rows}
        args.json.write_text(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
