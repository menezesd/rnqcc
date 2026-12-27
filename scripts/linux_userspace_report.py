#!/usr/bin/env python3
"""Verify named C outputs against completed rnqcc invocations in a distro tree."""
from collections import Counter
from pathlib import Path
import argparse
import hashlib
import re

ROOT = Path(__file__).resolve().parents[1]


def expected(work):
    musl = work / "musl-1.2.5"
    bb = work / "busybox-1.36.1"
    for obj in sorted((musl / "obj").rglob("*")):
        if obj.suffix in (".o", ".lo"):
            src = (musl / obj.relative_to(musl / "obj")).with_suffix(".c")
            if src.is_file():
                yield "musl-shared" if obj.suffix == ".lo" else "musl-static", src, obj
    for obj in sorted(bb.rglob("*.o")):
        if obj.with_suffix(".c").is_file() and "scripts" not in obj.relative_to(bb).parts:
            yield "busybox", obj.with_suffix(".c"), obj
    lib = work / "compiler-rt-19.1.7.src/lib/builtins"
    for name in (ROOT / "tests/fixtures/linux_arm64/builtins.txt").read_text().splitlines():
        yield "compiler-rt", lib / f"{name}.c", work / "runtime" / f"{Path(name).name}.o"
    for name, obj in (("runtime", "check"), ("dynamic", "dynamic")):
        src = ROOT / "tests/fixtures/linux_arm64" / f"{name}.c"
        yield "guest-tests", src, work / f"runtime/{obj}.o"


def applets(work):
    text = (work / "busybox-1.36.1/include/applet_tables.h").read_text()
    count = int(re.search(r"#define NUM_APPLETS (\d+)", text)[1])
    names = re.findall(r'^"([a-zA-Z0-9_.\[\]-]+)" "\\0"', text, re.MULTILINE)
    if len(names) != count or "sh" not in names:
        raise SystemExit("Cannot read the generated BusyBox applet list")
    return names


def verify(work):
    records = {}
    for line in (work / "userspace-build.tsv").read_text().splitlines():
        target, src, out = line.split("\t")
        records[Path(out).resolve()] = (target, Path(src).resolve())
    counts = Counter()
    lines = ["component\tsource\toutput\tsha256"]
    for group, src, out in expected(work):
        if records.get(out) != ("aarch64-linux", src):
            raise SystemExit(f"No completed rnqcc command for {out} from {src}. "
                             "Use a fresh work directory for a full audit.")
        digest = hashlib.sha256(out.read_bytes()).hexdigest()
        source = src.relative_to(work) if src.is_relative_to(work) else src.relative_to(ROOT)
        lines.append(f"{group}\t{source}\t{out.relative_to(work)}\t{digest}")
        counts[group] += 1
    if not all(counts[x] for x in ("musl-static", "musl-shared", "busybox")):
        raise SystemExit(f"Incomplete userspace output groups {counts}")
    names = applets(work)
    (work / "applets.txt").write_text("\n".join(names) + "\n")
    (work / "userspace-commands.tsv").write_text("\n".join(lines) + "\n")
    print(f"Verified {sum(counts.values())} userspace C outputs, {dict(counts)}")
    print(f"Built {len(names)} BusyBox applets")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    verify(parser.parse_args().work.resolve())
