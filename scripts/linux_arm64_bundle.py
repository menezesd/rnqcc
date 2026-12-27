#!/usr/bin/env python3
"""Package the ARM64 distribution and boot the unpacked archive twice."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import os
import re
import shutil
import subprocess
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[1]
LAUNCH = "run_arm64_distribution.sh"
FILES = (
    "Image", "init.cpio", "data.ext4", LAUNCH, "applets.txt",
    "kernel-commands.tsv", "userspace-commands.tsv",
)


def root_entries(work):
    entries = [
        "dir /dev 755 0 0", "nod /dev/console 600 0 0 c 5 1",
        "dir /tmp 1777 0 0", "dir /root 700 0 0",
        *(f"dir /{name} 755 0 0" for name in
          ("bin", "lib", "etc", "mnt", "sys", "proc", "var", "run", "usr")),
        "slink /sbin bin 777 0 0", "slink /usr/bin /bin 777 0 0",
        "slink /usr/sbin /bin 777 0 0", "slink /var/run /run 777 0 0",
        "file /bin/busybox busybox 755 0 0",
        "file /bin/runtime runtime/check 755 0 0",
        "file /bin/dynamic runtime/dynamic 755 0 0",
        "file /lib/libc.so musl-1.2.5/lib/libc.so 755 0 0",
        "slink /lib/ld-musl-aarch64.so.1 libc.so 777 0 0",
        "file /init init 755 0 0",
    ]
    for name in (work / "applets.txt").read_text().splitlines():
        if name != "busybox":
            entries.append(f"slink /bin/{name} busybox 777 0 0")
    for name, contents in {
        "passwd": "root:x:0:0:root:/root:/bin/sh",
        "group": "root:x:0:",
        "hosts": "127.0.0.1 localhost rnqcc\n::1 localhost",
        "resolv.conf": "nameserver 10.0.2.3",
    }.items():
        (work / name).write_text(contents + "\n")
        entries.append(f"file /etc/{name} {name} 644 0 0")
    shutil.copyfile(ROOT / "tests/fixtures/linux_arm64/init.sh", work / "init")
    return entries


def initramfs(work):
    entries = root_entries(work)
    (work / "init.list").write_text("\n".join(entries) + "\n")
    with (work / "init.cpio").open("wb") as stream:
        subprocess.run(["linux-6.6.1/usr/gen_init_cpio", "init.list"],
                       cwd=work, stdout=stream, check=True)


def console_line(line):
    """Accept kernel messages with or without CONFIG_PRINTK_TIME."""
    return re.sub(r"^\[\s*\d+\.\d+\]\s+", "", line.strip())


def console(proc, first, check_keys=False):
    output = []
    for line in proc.stdout:
        line = console_line(line.decode(errors="replace"))
        output.append(line)
        if line == "Use sync and poweroff -f when finished.":
            check = ("echo 42 > /mnt/value && sync" if first else
                     'test "$(cat /mnt/value)" = 42')
            proc.stdin.write((
                f'echo; {check} && test "$(whoami)" = root && dynamic '
                '&& echo PASS "$((6*7))"; umount /mnt; poweroff -f\n'
            ).encode())
            proc.stdin.flush()
    if check_keys and not any(re.search(r"initcall jump_label_test\+\S+ returned 0 ", line)
                              for line in output):
        raise RuntimeError("Missing successful jump_label_test initcall\n" + "\n".join(output[-32:]))
    if ("Persistent storage mounted at /mnt" not in output
            or "PASS 42" not in output or "reboot: Power down" not in output
            or not any(line.startswith("PASS shared musl ") for line in output)):
        raise RuntimeError("Archive boot failed\n" + "\n".join(output[-32:]))


def test_archive(archive, check_keys=False):
    # Use a private copy so the persistent data in the bundle remains pristine.
    with tempfile.TemporaryDirectory(prefix="rnqcc-archive-") as directory:
        tmp = Path(directory)
        with tarfile.open(archive) as bundle:
            for name in FILES:
                with bundle.extractfile(name) as stream, (tmp / name).open("wb") as out:
                    shutil.copyfileobj(stream, out)
            (tmp / LAUNCH).chmod(bundle.getmember(LAUNCH).mode & 0o755)
        for first in (True, False):
            env = os.environ.copy()
            if check_keys:
                env["RNQCC_CHECK_STATIC_KEYS"] = "1"
            with (
                subprocess.Popen([tmp / LAUNCH], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                 stderr=subprocess.STDOUT) as proc,
                ThreadPoolExecutor(1) as pool,
            ):
                try:
                    pool.submit(console, proc, first, check_keys).result(timeout=60)
                    if proc.wait(timeout=5):
                        raise RuntimeError(f"Archive QEMU exited {proc.returncode}")
                finally:
                    proc.kill()
    if check_keys:
        print("PASS kernel jump_label_test with panic_on_warn=1 on both boots")
    print("PASS packaged shell, shared musl and persistent ext4 across two boots")


def package(work):
    initramfs(work)
    shutil.copy2(ROOT / "scripts" / LAUNCH, work / LAUNCH)
    archive = work / "rnqcc-arm64.tar.gz"
    # Never format the user's writable disk when rebuilding the image.
    with tempfile.TemporaryDirectory(dir=work) as temp:
        fresh = Path(temp) / "data.ext4"
        with fresh.open("wb") as stream:
            stream.truncate(32 * 1024 * 1024)
        subprocess.run(["mke2fs", "-q", "-t", "ext4", "-F", fresh], check=True)
        if not (work / "data.ext4").exists():
            shutil.copyfile(fresh, work / "data.ext4")
        candidate = Path(temp) / archive.name
        with tarfile.open(candidate, "w:gz") as bundle:
            for name in FILES:
                bundle.add(fresh if name == fresh.name else work / name, arcname=name)
        config = (work / "linux-6.6.1/.config").read_text().splitlines()
        check_keys = all(f"CONFIG_{name}=y" in config
                         for name in ("STATIC_KEYS_SELFTEST", "KALLSYMS", "BUG"))
        test_archive(candidate, check_keys)
        candidate.replace(archive)
    print(f"Created {archive}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    package(parser.parse_args().work.resolve())
