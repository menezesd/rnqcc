#!/usr/bin/env python3
"""Compare rnqcc's internal preprocessor against the external one.

Each compile command is replayed twice with -E: once through the external
driver path (`rnqcc -E`) and once with `--internal-cpp`. Both apply rnqcc's
own target macro adjustments, so any difference in the resulting token
streams is an internal-preprocessor parity gap.

Commands come from a JSON-lines log (one {"cwd": ..., "args": [...]} object
per line, as written by a logging compiler wrapper) or from the command line:

  scripts/cpp_parity.py --commands build-commands.jsonl
  scripts/cpp_parity.py --cwd /path/to/project -- -I include -DX=1 src/foo.c
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE_SUFFIXES = (".c", ".i")
# Flags whose value is a separate argument and that only matter to the
# compile/dependency stages being replaced by -E.
DROP_WITH_VALUE = {"-o", "-MF", "-MT", "-MQ", "--MF", "--MT", "--MQ"}
DROP = {"-c", "-S", "-E", "-MD", "-MMD", "-MP", "-M", "-MM", "--MD", "--MMD", "--MP", "-MG"}

TOKEN_RE = re.compile(
    r"""
    (?:u8|[uUL])?"(?:\\.|[^"\\\n])*"         # string literal
  | (?:u8|[uUL])?'(?:\\.|[^'\\\n])*'         # character constant
  | \.?[0-9](?:[eEpP][+-]|[0-9A-Za-z_.])*    # pp-number
  | [A-Za-z_$][A-Za-z0-9_$]*                 # identifier
  | %:%:|\.\.\.|<<=|>>=|->|\+\+|--|<<|>>|<=|>=|==|!=|&&|\|\||[*/%+\-&^|]=|\#\#
  | \S                                       # any other single character
    """,
    re.VERBOSE,
)
LINE_MARKER_RE = re.compile(r'^#\s*(?:line\s+)?(\d+)\s+"((?:\\.|[^"])*)"')


def compile_commands(path: Path) -> list[tuple[str, list[str]]]:
    commands = []
    seen = set()
    for line in path.read_text().splitlines():
        if not line.strip():
            continue
        entry = json.loads(line)
        args = entry["args"]
        if "-c" not in args or not any(arg.endswith(SOURCE_SUFFIXES) for arg in args):
            continue
        key = (entry["cwd"], tuple(args))
        if key not in seen:
            seen.add(key)
            commands.append((entry["cwd"], args))
    return commands


def preprocess_args(args: list[str]) -> list[str]:
    out = []
    skip = False
    for arg in args:
        if skip:
            skip = False
            continue
        if arg in DROP_WITH_VALUE:
            skip = True
            continue
        if arg in DROP or arg.startswith(("-MF", "-MT", "-MQ")) and len(arg) > 3:
            continue
        out.append(arg)
    return out + ["-E", "--line-markers"]


IGNORE_ATTRIBUTES = False


def drop_attributes(tokens: list[str], locations: list[tuple[str, int]]):
    """Remove `__attribute__((...))` groups, which rnqcc ignores and which its
    internal preprocessor deliberately omits for availability annotations."""
    kept_tokens, kept_locations = [], []
    i = 0
    while i < len(tokens):
        if tokens[i] in ("__attribute__", "__attribute") and i + 1 < len(tokens) and tokens[i + 1] == "(":
            depth = 0
            j = i + 1
            while j < len(tokens):
                if tokens[j] == "(":
                    depth += 1
                elif tokens[j] == ")":
                    depth -= 1
                    if depth == 0:
                        break
                j += 1
            i = j + 1
            continue
        kept_tokens.append(tokens[i])
        kept_locations.append(locations[i])
        i += 1
    return kept_tokens, kept_locations


def tokens_with_locations(text: str) -> tuple[list[str], list[tuple[str, int]]]:
    tokens: list[str] = []
    locations: list[tuple[str, int]] = []
    file_name, line_number = "<unknown>", 0
    for raw_line in text.splitlines():
        raw_line = re.sub(r"//.*$", "", raw_line) if '"' not in raw_line else raw_line
        stripped = raw_line.lstrip()
        if stripped.startswith("#") and (IGNORE_ATTRIBUTES or not stripped.startswith("#pragma")):
            marker = LINE_MARKER_RE.match(stripped)
            if marker:
                line_number = int(marker.group(1)) - 1
                file_name = marker.group(2)
            continue
        line_number += 1
        for token in TOKEN_RE.findall(raw_line):
            tokens.append(token)
            locations.append((file_name, line_number))
    if IGNORE_ATTRIBUTES:
        return drop_attributes(tokens, locations)
    return tokens, locations


# Clang identity macros. Undefining them on the external side makes system
# headers take the same (GNU) paths the internal preprocessor takes, so the
# remaining differences are preprocessing differences, not compiler identity.
CLANG_IDENTITY_MACROS = [
    "__clang__", "__clang_major__", "__clang_minor__", "__clang_patchlevel__",
    "__clang_version__", "__llvm__", "__apple_build_version__",
    "__clang_literal_encoding__", "__clang_wide_literal_encoding__",
]
EXTERNAL_EXTRA: list[str] = []


def run(rnqcc: str, cwd: str, args: list[str], internal: bool, timeout: float):
    extra = [] if internal else EXTERNAL_EXTRA
    command = [rnqcc] + (["--internal-cpp"] if internal else []) + extra + args
    try:
        result = subprocess.run(
            command, cwd=cwd, capture_output=True, text=True, errors="replace", timeout=timeout
        )
    except subprocess.TimeoutExpired:
        return None, f"timeout after {timeout:g}s"
    if result.returncode != 0:
        return None, result.stderr.strip().splitlines()[-1:] or ["failed"]
    return result.stdout, None


def compare(rnqcc: str, cwd: str, args: list[str], timeout: float) -> dict:
    pp_args = preprocess_args(args)
    source = next((arg for arg in args if arg.endswith(SOURCE_SUFFIXES)), "?")
    report = {"cwd": cwd, "source": source, "args": pp_args}
    if not os.path.isdir(cwd) or not os.path.exists(os.path.join(cwd, source)):
        # Configure probes delete their scratch directories.
        report["status"] = "skipped"
        return report
    external, external_error = run(rnqcc, cwd, pp_args, False, timeout)
    internal, internal_error = run(rnqcc, cwd, pp_args, True, timeout)
    if external_error:
        report["status"] = "external-error"
        report["detail"] = external_error
        return report
    if internal_error:
        report["status"] = "internal-error"
        report["detail"] = internal_error
        return report
    ext_tokens, ext_locations = tokens_with_locations(external)
    int_tokens, int_locations = tokens_with_locations(internal)
    if ext_tokens == int_tokens:
        report["status"] = "match"
        return report
    index = next(
        (i for i, (a, b) in enumerate(zip(ext_tokens, int_tokens)) if a != b),
        min(len(ext_tokens), len(int_tokens)),
    )
    context = slice(max(0, index - 6), index + 6)
    report["status"] = "mismatch"
    report["detail"] = {
        "token_index": index,
        "external_at": ext_locations[index] if index < len(ext_locations) else None,
        "internal_at": int_locations[index] if index < len(int_locations) else None,
        "external": " ".join(ext_tokens[context]),
        "internal": " ".join(int_tokens[context]),
        "token_counts": [len(ext_tokens), len(int_tokens)],
    }
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--rnqcc", default=str(ROOT / "target" / "release" / "rnqcc"))
    parser.add_argument("--commands", type=Path, help="JSON-lines compile command log")
    parser.add_argument("--cwd", default=os.getcwd(), help="working directory for a single command")
    parser.add_argument("--jobs", type=int, default=os.cpu_count() or 4)
    parser.add_argument("--timeout", type=float, default=120)
    parser.add_argument("--json", type=Path, help="write all reports to this JSON file")
    parser.add_argument("--ignore-attributes", action="store_true",
                        help="ignore __attribute__ groups and #pragma lines")
    parser.add_argument("--external-as-gnu", action="store_true",
                        help="undefine Clang identity macros for the external preprocessor")
    parser.add_argument("compile_args", nargs="*", help="a single compile command's arguments")
    args = parser.parse_args()

    global IGNORE_ATTRIBUTES
    IGNORE_ATTRIBUTES = args.ignore_attributes
    if args.external_as_gnu:
        EXTERNAL_EXTRA.extend(f"-U{name}" for name in CLANG_IDENTITY_MACROS)
    if args.commands:
        commands = compile_commands(args.commands)
    elif args.compile_args:
        commands = [(args.cwd, ["-c"] + args.compile_args)]
    else:
        parser.error("pass --commands or a compile command")

    with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
        reports = list(pool.map(lambda c: compare(args.rnqcc, c[0], c[1], args.timeout), commands))

    counts: dict[str, int] = {}
    for report in reports:
        counts[report["status"]] = counts.get(report["status"], 0) + 1
        if report["status"] in ("match", "skipped"):
            continue
        print(f"{report['status']}: {report['cwd']} :: {report['source']}")
        detail = report.get("detail")
        if isinstance(detail, dict):
            print(f"  external at {detail['external_at']}: {detail['external']}")
            print(f"  internal at {detail['internal_at']}: {detail['internal']}")
        else:
            print(f"  {detail}")
    print("summary: " + ", ".join(f"{key}={value}" for key, value in sorted(counts.items())))
    if args.json:
        args.json.write_text(json.dumps(reports, indent=2))
    checked = len(reports) - counts.get("skipped", 0)
    return 0 if counts.get("match", 0) == checked else 1


if __name__ == "__main__":
    sys.exit(main())
