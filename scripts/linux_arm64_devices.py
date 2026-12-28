#!/usr/bin/env python3
"""Exercise PCI devices on an arm64 Linux Image using a static BusyBox in QEMU.

Use a trusted kernel tree and guest binaries. Runs the tree's gen_init_cpio
and connects the guest to QEMU user-mode networking.
"""

import argparse
import concurrent.futures
import json
import re
import shutil
import socket
import subprocess
import tempfile
from pathlib import Path

from linux_arm64_boot import FIXTURE
from linux_arm64_bundle import console_line
from linux_kbuild import run

INIT_LIST = """dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
dir /bin 755 0 0
dir /sys 755 0 0
dir /proc 755 0 0
dir /mnt 755 0 0
file /bin/busybox busybox 755 0 0
slink /bin/sh /bin/busybox 777 0 0
file /init init 755 0 0
"""


def send_key(qmp):
    """Wait for complete QMP replies, including acknowledgement of the key."""
    def expect(field):
        for line in qmp:
            message = json.loads(line)
            if "event" in message:
                continue
            if field not in message:
                raise RuntimeError(f"unexpected QEMU monitor reply: {message}")
            return
        raise RuntimeError("QEMU monitor disconnected")

    expect("QMP")
    for request in (
        {"execute": "qmp_capabilities"},
        {"execute": "send-key", "arguments": {"keys": [{"type": "qcode", "data": "a"}]}},
    ):
        qmp.write(json.dumps(request).encode() + b"\n")
        qmp.flush()
        expect("return")


def interact(proc, tmp, server, runtime=False, shared=False, check_keys=False):
    passed = set()
    for raw in proc.stdout:
        line = console_line(raw.decode(errors="replace"))
        print(line, flush=True)
        if "Kernel panic - " in line:
            raise RuntimeError(f"kernel boot failed: {line}")
        if check_keys and re.search(r"initcall jump_label_test\+\S+ returned 0 ", line):
            passed.add("jump_label_test")
        if line == "READY tcp":
            with server.accept()[0] as client:
                client.settimeout(5)
                if client.recv(6, socket.MSG_WAITALL) != b"rnqcc\n":
                    raise RuntimeError("unexpected TCP request")
                client.sendall(b"acknowledged\n")
        elif line == "READY keyboard":
            with socket.socket(socket.AF_UNIX) as monitor:
                monitor.settimeout(5)
                monitor.connect(str(tmp / "mon"))
                with monitor.makefile("rwb") as qmp:
                    send_key(qmp)
        elif line == "READY shell":
            proc.stdin.write(b'echo PASS "$((6*7))"; /bin/busybox poweroff -f\n')
            proc.stdin.flush()
        elif line.startswith("PASS ") or line == "reboot: Power down":
            passed.add(line)
    expected = {
        "PASS ext4",
        "PASS network",
        "PASS framebuffer",
        "PASS keyboard",
        "PASS 42",
        "reboot: Power down",
    }
    if check_keys:
        expected.add("jump_label_test")
    if runtime:
        expected.add("PASS binary128")
    if shared:
        expected.add("PASS utilities")
        if not any(line.startswith("PASS shared musl ") for line in passed):
            expected.add("PASS shared musl")
    missing = expected - passed
    if missing:
        raise RuntimeError(f"missing guest checks: {sorted(missing)}")


def test_image(args, tmp, server):
    shutil.copyfile(args.busybox, tmp / "busybox")
    shutil.copyfile(FIXTURE / "devices.sh", tmp / "init")
    listing = INIT_LIST
    if args.runtime:
        shutil.copyfile(args.runtime, tmp / "runtime")
        listing += "\nfile /bin/runtime runtime 755 0 0\n"
    if args.shared:
        shutil.copyfile(args.shared / "runtime/dynamic", tmp / "dynamic")
        shutil.copyfile(args.shared / "musl-1.2.5/lib/libc.so", tmp / "libc.so")
        listing += """dir /lib 755 0 0
dir /tmp 1777 0 0
file /bin/dynamic dynamic 755 0 0
file /lib/libc.so libc.so 755 0 0
slink /lib/ld-musl-aarch64.so.1 libc.so 777 0 0
"""
    (tmp / "init.list").write_text(listing)
    with (tmp / "init.cpio").open("wb") as out:
        subprocess.run(
            [args.tree.resolve() / "usr/gen_init_cpio", "init.list"],
            cwd=tmp,
            stdout=out,
            check=True,
        )
    disk = tmp / "disk"
    with disk.open("wb") as out:
        out.truncate(32 * 1024 * 1024)
    run("mke2fs", "-q", "-t", "ext4", "-F", disk)
    server.bind(("127.0.0.1", 0))
    server.listen(1)
    server.settimeout(8)
    port = server.getsockname()[1]
    cmdline = f"earlycon=pl011,mmio32,0x9000000 console=ttyAMA0 panic=1 rdinit=/init test_port={port}"
    if args.check_keys:
        cmdline += " loglevel=8 initcall_debug panic_on_warn=1"
    cmd = [
        args.qemu,
        "-machine",
        "virt",
        "-cpu",
        "cortex-a57",
        "-m",
        args.memory,
        "-smp",
        "2",
        "-display",
        "none",
        "-serial",
        "stdio",
        "-qmp",
        "unix:mon,server=on,wait=off",
        "-no-reboot",
        "-kernel",
        args.image.resolve(),
        "-initrd",
        "init.cpio",
        "-append",
        cmdline,
        "-drive",
        "file=disk,format=raw,if=none,id=disk0",
        "-device",
        "virtio-blk-pci,drive=disk0",
        "-netdev",
        "user,id=n0",
        "-device",
        "virtio-net-pci,netdev=n0",
        "-device",
        "qemu-xhci",
        "-device",
        "usb-kbd",
        "-device",
        "virtio-gpu-pci",
    ]
    with (
        subprocess.Popen(
            cmd,
            cwd=tmp,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        ) as proc,
        concurrent.futures.ThreadPoolExecutor(1) as pool,
    ):
        future = pool.submit(
            interact, proc, tmp, server, bool(args.runtime), bool(args.shared), args.check_keys
        )
        try:
            future.result(timeout=args.timeout)
            if proc.wait(timeout=5):
                raise RuntimeError(f"QEMU exited {proc.returncode}")
        except TimeoutError as error:
            raise RuntimeError("timed out waiting for device tests") from error
        finally:
            proc.kill()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tree", type=Path)
    parser.add_argument("image", type=Path)
    parser.add_argument("busybox", type=Path)
    parser.add_argument("--runtime", type=Path, help="optional binary128 guest check")
    parser.add_argument("--shared", type=Path, help="distribution tree with shared musl and dynamic guest")
    parser.add_argument("--qemu", default="qemu-system-aarch64")
    parser.add_argument("--check-keys", action="store_true", help="require a successful jump_label_test initcall")
    parser.add_argument("--timeout", type=int, default=60, help="total QEMU time limit in seconds")
    parser.add_argument("--memory", default="512M", help="RAM for the QEMU guest")
    args = parser.parse_args()
    with (
        tempfile.TemporaryDirectory(prefix="rnqcc-devices-") as name,
        socket.socket() as server,
    ):
        test_image(args, Path(name), server)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        raise SystemExit(str(error)) from error
