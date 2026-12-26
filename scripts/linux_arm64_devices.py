#!/usr/bin/env python3
"""Exercise PCI devices on an arm64 Linux Image using a static BusyBox in QEMU.

Use a trusted kernel tree and guest binaries. Runs the tree's gen_init_cpio
and connects the guest to QEMU user-mode networking.
"""

import argparse
import concurrent.futures
import shutil
import socket
import subprocess
import tempfile
from pathlib import Path

from linux_arm64_boot import FIXTURE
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


def interact(proc, tmp, server):
    passed = set()
    for raw in proc.stdout:
        line = raw.decode(errors="replace").strip()
        print(line, flush=True)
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
                monitor.recv(4096)
                monitor.sendall(b"sendkey a\n")
                response = b""
                while b"(qemu)" not in response:
                    chunk = monitor.recv(4096)
                    if not chunk:
                        raise RuntimeError("QEMU monitor disconnected")
                    response += chunk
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
    missing = expected - passed
    if missing:
        raise RuntimeError(f"missing guest checks: {sorted(missing)}")


def test_image(args, tmp, server):
    shutil.copyfile(args.busybox, tmp / "busybox")
    shutil.copyfile(FIXTURE / "devices.sh", tmp / "init")
    (tmp / "init.list").write_text(INIT_LIST)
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
    cmd = [
        args.qemu,
        "-machine",
        "virt",
        "-cpu",
        "cortex-a57",
        "-m",
        "512M",
        "-smp",
        "2",
        "-display",
        "none",
        "-serial",
        "stdio",
        "-monitor",
        "unix:mon,server=on,wait=off",
        "-no-reboot",
        "-kernel",
        args.image.resolve(),
        "-initrd",
        "init.cpio",
        "-append",
        f"console=ttyAMA0 panic=1 rdinit=/init test_port={port}",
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
        future = pool.submit(interact, proc, tmp, server)
        try:
            future.result(timeout=60)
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
    parser.add_argument("--qemu", default="qemu-system-aarch64")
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
