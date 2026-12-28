#!/usr/bin/env python3
"""Deterministic black-box fuzz smoke runner for rnqcc.

This intentionally avoids external fuzzing tools. It generates small valid C
programs from a seed and invokes the rnqcc CLI through its public stages.

The programs must not have undefined behavior, or a difference between two
compilers would mean nothing. Arithmetic is therefore unsigned, and signed
operands appear only in comparisons, which cannot overflow.
"""

from __future__ import annotations

import argparse
import atexit
import os
import random
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

try:
    from smoke_utils import env_timeout, is_positive_finite, run_with_timeout
except ModuleNotFoundError as err:
    if err.name != "smoke_utils":
        raise
    from scripts.smoke_utils import env_timeout, is_positive_finite, run_with_timeout


COMPARISONS = ("<", "<=", ">", ">=", "==", "!=")
STAGES = ("lex", "parse", "validate", "tacky", "codegen")


class ProgramGenerator:
    def __init__(self, seed: int, case: int) -> None:
        self.seed = seed
        self.case = case
        self.rng = random.Random((seed << 32) ^ case)

    def const(self) -> str:
        value = self.rng.randint(-20, 20)
        return f"(-{-value}u)" if value < 0 else f"{value}u"

    def expr(self, vars: list[str], depth: int) -> str:
        if depth <= 0 or self.rng.random() < 0.35:
            return self.rng.choice(vars + [self.const()])

        op = self.rng.choice(["+", "-", "*", "&", "|", "^", *COMPARISONS])
        left = self.expr(vars, depth - 1)
        right = self.expr(vars, depth - 1)
        if op in COMPARISONS and self.rng.random() < 0.5:
            return f"((int){left} {op} (int){right})"
        return f"({left} {op} {right})"

    def assignment(self, vars: list[str], depth: int) -> str:
        dst = self.rng.choice(vars)
        return f"{dst} = {self.expr(vars, depth)};"

    def function(self) -> str:
        vars = ["x", "y", "z"]
        lines = [
            "unsigned helper(unsigned x, unsigned y) {",
            f"    unsigned z = {self.expr(['x', 'y'], 2)};",
        ]
        for _ in range(self.rng.randint(1, 3)):
            lines.append(f"    {self.assignment(vars, 2)}")
        lines.extend(
            [
                f"    if ({self.expr(vars, 2)}) {{",
                f"        {self.assignment(vars, 2)}",
                "    } else {",
                f"        {self.assignment(vars, 2)}",
                "    }",
                f"    return {self.expr(vars, 2)};",
                "}",
            ]
        )
        return "\n".join(lines)

    def main(self) -> str:
        vars = ["a", "b", "c", "i"]
        loop_limit = self.rng.randint(1, 5)
        lines = [
            "int main(void) {",
            f"    unsigned a = {self.const()};",
            f"    unsigned b = {self.const()};",
            "    unsigned c = helper(a, b);",
            "    unsigned i = 0u;",
            f"    while (i < {loop_limit}u) {{",
            # Keep the loop-control variable monotonic so runtime differential
            # tests cannot accidentally generate an unbounded loop.
            f"        {self.assignment(['a', 'b', 'c'], 2)}",
            "        i = i + 1u;",
            "    }",
            f"    if ({self.expr(vars, 2)}) {{",
            f"        {self.assignment(vars, 2)}",
            "    } else {",
            f"        {self.assignment(vars, 2)}",
            "    }",
            f'    printf("%u %u %u %u %u\\n", a, b, c, i, (unsigned){self.expr(vars, 3)});',
            "    return 0;",
            "}",
        ]
        return "\n".join(lines)

    def generate(self) -> str:
        return "\n\n".join(
            [
                f"/* rnqcc fuzz smoke seed={self.seed} case={self.case} */",
                "int printf(const char *, ...);",
                self.function(),
                self.main(),
                "",
            ]
        )


def parse_args(argv: list[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Generate deterministic small C programs and compile them through rnqcc stages."
    )
    parser.add_argument("--seed", type=int, required=True, help="integer seed for generated cases")
    parser.add_argument("--cases", type=int, default=8, help="number of cases to generate")
    parser.add_argument(
        "--rnqcc",
        default=os.environ.get("RNQCC", "target/debug/rnqcc"),
        help="path to rnqcc binary, or set RNQCC",
    )
    parser.add_argument(
        "--cc",
        default=os.environ.get("CC", "cc"),
        help="reference C compiler for --compare-runtime, or set CC",
    )
    parser.add_argument(
        "--target",
        action="append",
        dest="targets",
        help="target triple/alias to exercise; repeatable. Defaults to rnqcc --print-targets.",
    )
    parser.add_argument(
        "--rnqcc-arg",
        action="append",
        dest="rnqcc_args",
        default=[],
        help="extra argument to pass to rnqcc for every compile invocation; repeatable.",
    )
    parser.add_argument(
        "--work-dir",
        type=Path,
        help="directory for generated sources and assembly outputs",
    )
    parser.add_argument(
        "--keep-successes",
        action="store_true",
        help="keep generated sources for passing cases",
    )
    parser.add_argument(
        "--emit-only",
        action="store_true",
        help="only write generated C inputs; do not run rnqcc",
    )
    parser.add_argument(
        "--compare-runtime",
        action="store_true",
        help="compile each generated case with rnqcc and cc, run both, and compare their output.",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=env_timeout("FUZZ_SMOKE_TIMEOUT", "10.0"),
        help="seconds to allow each rnqcc invocation, or set FUZZ_SMOKE_TIMEOUT",
    )
    return parser.parse_args(argv)


def run(cmd: list[str], cwd: Path, timeout: float) -> subprocess.CompletedProcess[str]:
    return run_with_timeout(cmd, cwd=cwd, timeout=timeout)


def discover_targets(rnqcc: str, cwd: Path, timeout: float) -> list[str]:
    try:
        result = run([rnqcc, "--print-targets"], cwd, timeout)
    except OSError as exc:
        raise RuntimeError(f"could not run {rnqcc}: {exc}") from exc
    if result.returncode != 0:
        raise RuntimeError(
            "could not discover targets with --print-targets\n"
            + result.stderr.strip()
        )
    targets = [line.strip() for line in result.stdout.splitlines() if line.strip()]
    if not targets:
        raise RuntimeError("rnqcc --print-targets returned no targets")
    return targets


def compile_case(
    rnqcc: str,
    extra_args: list[str],
    src: Path,
    targets: list[str],
    cwd: Path,
    timeout: float,
) -> None:
    for stage in STAGES:
        if stage == "codegen":
            for target in targets:
                check_run(
                    [rnqcc, "--target", target, *extra_args, "--stage", stage, str(src)],
                    cwd,
                    timeout,
                )
        else:
            check_run([rnqcc, *extra_args, "--stage", stage, str(src)], cwd, timeout)

    for target in targets:
        asm = src.with_suffix(f".{target}.s")
        check_run(
            [rnqcc, "--target", target, *extra_args, "-S", "-o", str(asm), str(src)],
            cwd,
            timeout,
        )


def compare_runtime(
    rnqcc: str,
    cc: str,
    extra_args: list[str],
    src: Path,
    work_dir: Path,
    cwd: Path,
    timeout: float,
) -> None:
    host_exe = work_dir / f"{src.stem}.host"
    rnqcc_exe = work_dir / f"{src.stem}.rnqcc"
    check_run([cc, str(src), "-o", str(host_exe)], cwd, timeout)
    check_run([rnqcc, *extra_args, str(src), "-o", str(rnqcc_exe)], cwd, timeout)

    host = run([str(host_exe)], cwd, timeout)
    rnqcc_result = run([str(rnqcc_exe)], cwd, timeout)
    if host.returncode != 0:
        raise RuntimeError(f"reference program failed: cc exited {host.returncode}")
    if rnqcc_result.returncode != 0:
        raise RuntimeError(
            "runtime mismatch: "
            f"cc exited {host.returncode}, rnqcc exited {rnqcc_result.returncode}"
        )
    if host.stdout != rnqcc_result.stdout:
        raise RuntimeError(
            "runtime mismatch: "
            f"cc printed {host.stdout!r}, rnqcc printed {rnqcc_result.stdout!r}"
        )


def check_run(cmd: list[str], cwd: Path, timeout: float) -> None:
    result = run(cmd, cwd, timeout)
    if result.returncode == 0:
        return

    rendered = " ".join(cmd)
    message = [f"command failed: {rendered}"]
    if result.stderr.strip():
        message.append(result.stderr.rstrip())
    if result.stdout.strip():
        message.append(result.stdout.rstrip())
    raise RuntimeError("\n".join(message))


def main(argv: list[str]) -> int:
    args = parse_args(argv)
    if args.cases <= 0:
        print("--cases must be positive", file=sys.stderr)
        return 1
    if not is_positive_finite(args.timeout):
        print("--timeout must be positive", file=sys.stderr)
        return 1
    repo = Path.cwd()
    owns_work_dir = args.work_dir is None
    work_dir = args.work_dir or Path(tempfile.mkdtemp(prefix=f"rnqcc-fuzz-smoke-{args.seed}-"))
    try:
        work_dir.mkdir(parents=True, exist_ok=True)
    except OSError as exc:
        print(f"could not prepare fuzz smoke work directory {work_dir}: {exc}", file=sys.stderr)
        return 1
    if owns_work_dir and not args.keep_successes and not args.emit_only:
        # Register cleanup before target discovery or compilation so failures
        # cannot strand generated sources and binaries in the system temp dir.
        atexit.register(shutil.rmtree, work_dir, ignore_errors=True)

    rnqcc = args.rnqcc
    try:
        targets = args.targets or (
            [] if args.emit_only else discover_targets(rnqcc, repo, args.timeout)
        )
    except RuntimeError as exc:
        print(exc, file=sys.stderr)
        return 1

    for case in range(args.cases):
        src = work_dir / f"seed_{args.seed}_case_{case}.i"
        src.write_text(ProgramGenerator(args.seed, case).generate(), encoding="utf-8")
        generated_paths = [src]
        generated_paths.extend(src.with_suffix(f".{target}.s") for target in targets)
        if args.compare_runtime:
            generated_paths.extend(
                [
                    work_dir / f"{src.stem}.host",
                    work_dir / f"{src.stem}.rnqcc",
                ]
            )

        try:
            if not args.emit_only:
                compile_case(rnqcc, args.rnqcc_args, src, targets, repo, args.timeout)
                if args.compare_runtime:
                    compare_runtime(
                        rnqcc,
                        args.cc,
                        args.rnqcc_args,
                        src,
                        work_dir,
                        repo,
                        args.timeout,
                    )
        except Exception as exc:  # noqa: BLE001 - report the failing seed and continue cleanly
            print(f"FAIL seed={args.seed} case={case} src={src}", file=sys.stderr)
            print(exc, file=sys.stderr)
            return 1

        if not args.keep_successes and not args.emit_only:
            for generated in generated_paths:
                generated.unlink(missing_ok=True)

    print(f"ok seed={args.seed} cases={args.cases} targets={','.join(targets) if targets else 'none'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
