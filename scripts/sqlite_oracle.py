#!/usr/bin/env python3
"""Build an external SQLite amalgamation with rnqcc and compare real queries.

Pass a SQLite 3.38 or newer amalgamation directory containing sqlite3.c,
sqlite3.h, and shell.c. Both compilers use the same sources; no download occurs.
"""

import argparse
import difflib
import math
import shlex
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "tests" / "fixtures" / "real_project" / "sqlite"


def run(command: list[str], timeout: float, *, stdin: str | None = None) -> str:
    try:
        result = subprocess.run(command, input=stdin, capture_output=True, text=True,
                                timeout=timeout, check=False)
    except subprocess.TimeoutExpired as error:
        raise SystemExit(f"command timed out after {timeout:g}s: {shlex.join(command)}") from error
    if result.returncode:
        raise SystemExit(f"command failed ({result.returncode}): {shlex.join(command)}\n{result.stderr}")
    return result.stdout


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="directory containing SQLite amalgamation and shell.c")
    parser.add_argument("--rnqcc", type=Path, default=ROOT / "target" / "release" / "rnqcc")
    parser.add_argument("--cc", default="cc", help="host C compiler")
    parser.add_argument("--rnqcc-arg", action="append", default=[], help="extra rnqcc argument; repeatable")
    parser.add_argument("--timeout", type=float, default=300, help="per-command timeout in seconds")
    args = parser.parse_args()
    if not math.isfinite(args.timeout) or args.timeout <= 0:
        parser.error("--timeout must be positive and finite")
    source = args.source.resolve()
    compiler = args.rnqcc.resolve()
    for name in ("sqlite3.c", "sqlite3.h", "shell.c"):
        if not (source / name).is_file():
            parser.error(f"missing {source / name}")
    if not compiler.is_file():
        parser.error(f"compiler not found: {compiler}")
    flags = ["-DSQLITE_THREADSAFE=0", "-DSQLITE_OMIT_LOAD_EXTENSION"]
    with tempfile.TemporaryDirectory(prefix="rnqcc-sqlite-oracle-") as directory:
        root = Path(directory)
        host, rn = root / "host-sqlite", root / "rn-sqlite"
        sources = [str(source / "shell.c"), str(source / "sqlite3.c")]
        run([args.cc, "-O2", *flags, *sources, "-o", str(host)], args.timeout)
        run([str(compiler), "--optimize", *args.rnqcc_arg, *flags, *sources, "-o", str(rn)], args.timeout)

        def query(executable: Path, db: str, fixture: str) -> str:
            sql = (FIXTURES / fixture).read_text(encoding="utf-8")
            return run([str(executable), db], args.timeout, stdin=sql)

        def compare(label: str, expected: str, actual: str) -> None:
            if expected != actual:
                difference = "".join(difflib.unified_diff(expected.splitlines(True), actual.splitlines(True),
                                                          fromfile="host", tofile="rnqcc"))
                raise SystemExit(f"{label} output differs:\n{difference}")

        compare("in-memory workload", query(host, ":memory:", "workload.sql"),
                query(rn, ":memory:", "workload.sql"))
        db = str(root / "interoperability.db")
        query(rn, db, "create.sql")
        query(host, db, "update.sql")
        compare("shared database", query(host, db, "query.sql"), query(rn, db, "query.sql"))
    print("SQLite oracle passed: in-memory queries and shared on-disk database")


if __name__ == "__main__":
    main()
