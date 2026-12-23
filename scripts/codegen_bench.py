"""Compare native code generation. Measurements include driver and process startup."""
import argparse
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
    for _ in range(repeat):
        cpu_start = child_cpu_seconds()
        start = time.perf_counter()
        result = subprocess.check_output(cmd, timeout=180)
        times.append(time.perf_counter() - start)
        cpu_times.append(child_cpu_seconds() - cpu_start)
    medians = tuple(round(statistics.median(t) * 1000, 2) for t in (times, cpu_times))
    return medians, result


def metrics(source):
    # Static instruction count and explicit stack references in the kernel.
    lines = re.split(r"^_?kernel:.*$", source, flags=re.M)[1]
    lines = re.split(r"^_?main:|^\s*\.cfi_endproc|^\s*\.size\s+_?kernel", lines, flags=re.M)[0]
    insns = [s for s in lines.splitlines() if re.match(r"^\s+[a-zA-Z]", s)]
    stack = [s for s in insns if re.search(r"\[(?:sp|x29)\b|\(%[er](?:sp|bp)\)", s)]
    # Count fixed prologue allocation. A leaf on x86 can use the red zone,
    # so report explicit SP adjustments separately from stack references.
    frame = sum(map(int, re.findall(
        r"(?:sub\s+sp,\s*sp,\s*#|subq\s+\$)([0-9]+)", lines)))
    return len(insns), len(stack), frame


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target/release/rnqcc")
    parser.add_argument("--baseline", type=Path, help="also measure an earlier rnqcc executable")
    parser.add_argument("--gcc", default=shutil.which("gcc-mp-15") or "gcc")
    parser.add_argument("--repeat", type=int, default=5)
    parser.add_argument("--rounds", type=int, default=10000)
    args = parser.parse_args()
    if min(args.repeat, args.rounds) <= 0:
        parser.error("rounds and repeat must be positive")
    version = subprocess.check_output([args.gcc, "--version"], text=True)
    if "clang" in version.lower():
        parser.error("the gcc command is Clang on this system. Select GNU GCC with --gcc PATH")
    source = ROOT / "benches/codegen.c"
    with tempfile.TemporaryDirectory() as tmp:
        exe, asm = Path(tmp) / "bench", Path(tmp) / "bench.s"
        reference = None
        print("compiler flags compile_ms compile_cpu_ms run_ms run_cpu_ms bytes kernel_insns stack_refs fixed_frame_bytes checksum")
        compilers = ["clang", args.gcc]
        if args.baseline:
            compilers.append(args.baseline.resolve())
        compilers.append(args.rnqcc.resolve())
        for cc in compilers:
            levels = ["", "--optimize"] if isinstance(cc, Path) else ["-O0", "-O1", "-O2"]
            for flag in levels:
                cmd = [cc, *([flag] if flag else []), source]
                build, _ = measure([*cmd, "-o", exe], args.repeat)
                runtime, result = measure([exe, str(args.rounds)], args.repeat)
                if reference is None:
                    reference = result
                if result != reference:
                    raise SystemExit(f"checksum mismatch for {cc} {flag}: {result!r}")
                subprocess.run([*cmd, "-S", "-o", asm], check=True)
                print(Path(cc).name, flag or "default", *build, *runtime, exe.stat().st_size,
                      *metrics(asm.read_text()), result.decode().strip(), flush=True)


if __name__ == "__main__":
    main()
