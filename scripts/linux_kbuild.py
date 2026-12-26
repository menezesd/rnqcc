"""Replay saved Linux Kbuild preprocessing flags for a separate compiler run."""

import concurrent.futures
import shlex
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def run(*args, cwd=None, timeout=90):
    result = subprocess.run(
        args,
        check=False,
        cwd=cwd,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=timeout,
    )
    if result.returncode:
        raise RuntimeError(
            f"{args[0]} exited {result.returncode}\n{result.stdout[:3000] if args[0] != 'ld.lld' else result.stdout}"
        )
    return result.stdout


def compile_flags(tree, obj, suffix=".c"):
    # Replay the per-file macros and includes, without writing dependencies
    # or replacing any files in the Kbuild tree.
    cmd = tree / obj.with_name(f".{obj.name}.cmd")
    saved = cmd.read_text().splitlines()[0].split(" := ", 1)[1]
    # A Kbuild command can append objtool after the compilation.
    argv = shlex.split(saved.split("; ", 1)[0])
    src = str(obj.with_suffix(suffix))
    if not argv[0].endswith("clang") or argv[-4:] != ["-c", "-o", str(obj), src]:
        raise ValueError(f"unsupported Kbuild invocation in {cmd}")
    return [a for a in argv[1:-4] if not a.startswith("-Wp,-M")]


def preprocess(tree, obj, out, include=None, suffix=".c"):
    flags = compile_flags(tree, obj, suffix)
    src = str(obj.with_suffix(suffix))
    if include:
        flags.insert(0, f"-I{include}")
    run("clang", *flags, "-E", src, "-o", out, cwd=tree)


def build(tree, tmp, cc, objects, jobs, optimize, compile_c, include=None):
    def compile_one(obj):
        out = tmp / obj
        out.parent.mkdir(parents=True, exist_ok=True)
        src = out.with_suffix(".i")
        try:
            preprocess(tree, obj, src, include)
            compile_c(cc, src, out, optimize)
            return obj, None
        except (ValueError, RuntimeError, subprocess.TimeoutExpired) as error:
            return obj, str(error)
        finally:
            src.unlink(missing_ok=True)
            out.with_suffix(".s").unlink(missing_ok=True)

    successes = {}
    with concurrent.futures.ThreadPoolExecutor(max_workers=jobs) as pool:
        for obj, error in pool.map(compile_one, objects):
            if error:
                print(f"FAIL {obj} {error}", flush=True)
            else:
                successes[obj] = tmp / obj
                print(f"PASS {obj}", flush=True)
    print(
        f"Compiled and assembled {len(successes)}/{len(objects)} kernel objects",
        flush=True,
    )
    return successes
