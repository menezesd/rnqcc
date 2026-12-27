#!/usr/bin/env python3
"""Build and test a partitioned ARM64 Linux disk booted by U-Boot from ext4."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tarfile
import tempfile

from linux_arm64_bundle import ROOT, console_line, root_entries
from linux_build_report import kernel_commands

LAUNCH = "run_arm64_disk.sh"
FILES = (LAUNCH, "rnqcc.img", "u-boot.bin", "applets.txt", "kernel-commands.tsv",
         "userspace-commands.tsv", "u-boot-commands.tsv")


def report(work):
    build = work / "u-boot-build"
    tree = work / "u-boot-2024.01"
    actual = {}
    for line in (build / "build.tsv").read_text().splitlines():
        target, source, output = line.split("\t")
        actual[Path(output).resolve()] = (target, Path(source).resolve())
    lines = ["target\tsource\toutput\tsha256"]
    for target, source, output in kernel_commands(build, "aarch64"):
        obj = (build / output).resolve()
        src = (build / source).resolve()
        if actual.get(obj) != (target + "-linux", src):
            raise RuntimeError(f"Missing completed rnqcc invocation for {output}")
        path = src.relative_to(tree) if src.is_relative_to(tree) else src.relative_to(build)
        sha = hashlib.sha256(obj.read_bytes()).hexdigest()
        lines.append(f"{target}\t{path}\t{output}\t{sha}")
    if not any("\tcommon/main.c\t" in line for line in lines):
        raise RuntimeError("U-Boot main loop missing from compiler records")
    (work / "u-boot-commands.tsv").write_text("\n".join(lines) + "\n")
    print(f"Verified {len(lines)-1} U-Boot C commands and outputs", flush=True)


def image(work, temp):
    root = temp / "root"
    root.mkdir()
    for entry in root_entries(work):
        kind, name, *args = entry.split()
        path = root / name.lstrip("/")
        if kind == "dir":
            path.mkdir()
            path.chmod(int(args[0], 8))
        elif kind == "file":
            shutil.copyfile(work / args[0], path)
            path.chmod(int(args[1], 8))
        elif kind == "slink":
            path.symlink_to(args[0])
        elif kind != "nod":
            raise RuntimeError(f"Unsupported filesystem entry {entry}")
        # Linux mounts devtmpfs before starting /init on a disk root.
    (root / "boot/extlinux").mkdir(parents=True)
    shutil.copyfile(work / "Image", root / "boot/Image")
    (root / "boot/extlinux/extlinux.conf").write_text(
        "default rnqcc\ntimeout 1\nlabel rnqcc\n  kernel /boot/Image\n"
        "  append console=ttyAMA0 root=/dev/vda1 rootwait rw rootfstype=ext4 init=/init panic=1\n"
    )
    fs = temp / "root.ext4"
    with fs.open("wb") as out:
        out.truncate(128 << 20)
    subprocess.run(["mke2fs", "-q", "-t", "ext4", "-F", "-b", "4096", "-L", "rnqcc",
                    "-O", "^64bit,^metadata_csum", "-E", "root_owner=0:0", "-d", root, fs],
                   check=True)
    # A bootable Linux MBR partition starting at 1 MiB. The QEMU board
    # discovers extlinux.conf on it with an unmodified U-Boot environment.
    with (temp / "rnqcc.img").open("wb") as out, fs.open("rb") as src:
        out.seek(446)
        out.write(struct.pack("<B3sB3sII", 0x80, b"\x20\x21\x00", 0x83, b"\xfe\xff\xff",
                              2048, fs.stat().st_size // 512))
        out.seek(510)
        out.write(b"\x55\xaa")
        out.seek(1 << 20)
        shutil.copyfileobj(src, out)


def console(proc, first):
    lines = []
    for raw in proc.stdout:
        line = console_line(raw.decode(errors="replace"))
        lines.append(line)
        if line == "Use sync and poweroff -f when finished.":
            check = ("echo saved > /root/value" if first else
                     'test "$(cat /root/value)" = saved')
            proc.stdin.write((
                f"echo; mount; {check} && runtime && dynamic && ping -c 1 10.0.2.2 "
                '&& echo PASS "$((6*7))"; sync; mount -o remount,ro /; poweroff -f\n'
            ).encode())
            proc.stdin.flush()
    required = ["U-Boot 2024.01", "with extlinux", "Starting kernel ...",
                "VFS: Mounted root (ext4 filesystem)", " on / type ext4 (rw",
                "PASS binary128", "1 packets received",
                "PASS 42", "reboot: Power down"]
    missing = [text for text in required if not any(text in s for s in lines)]
    if not any(re.fullmatch(r"PASS shared musl [1-9][0-9]*", line) for line in lines):
        missing.append("shared musl PID")
    if missing:
        raise RuntimeError(f"Missing boot messages {missing}\n" + "\n".join(lines[-36:]))


def test_archive(archive):
    with tempfile.TemporaryDirectory(prefix="rnqcc-uboot-") as directory:
        tmp = Path(directory)
        with tarfile.open(archive) as bundle:
            for name in FILES:
                with bundle.extractfile(name) as src, (tmp / name).open("wb") as dst:
                    shutil.copyfileobj(src, dst)
            (tmp / LAUNCH).chmod(bundle.getmember(LAUNCH).mode & 0o755)
        for first in (True, False):
            with (subprocess.Popen([tmp / LAUNCH], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.STDOUT) as proc,
                  ThreadPoolExecutor(1) as pool):
                try:
                    pool.submit(console, proc, first).result(timeout=75)
                    if proc.wait(timeout=5):
                        raise RuntimeError(f"Disk QEMU exited {proc.returncode}")
                finally:
                    proc.kill()
    print("PASS U-Boot extlinux, read-write ext4 root, ash, shared musl, ping and persistence")


def package(work):
    report(work)
    archive = work / "rnqcc-arm64-disk.tar.gz"
    with tempfile.TemporaryDirectory(dir=work) as directory:
        temp = Path(directory)
        image(work, temp)
        shutil.copy2(ROOT / "scripts" / LAUNCH, temp / LAUNCH)
        shutil.copyfile(work / "u-boot-build/u-boot.bin", temp / "u-boot.bin")
        candidate = temp / archive.name
        with tarfile.open(candidate, "w:gz") as bundle:
            for name in FILES:
                bundle.add(temp / name if (temp / name).exists() else work / name, arcname=name)
        test_archive(candidate)
        candidate.replace(archive)
    print(f"Created {archive}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    args = parser.parse_args()
    package(args.work.resolve())
