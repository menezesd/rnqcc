#!/usr/bin/env python3
"""Fetch pinned inputs and extract fresh Linux build trees.

Pass --cache DIR to reuse downloads between architectures or --offline to
require cached archives. Existing source trees are never overwritten.
"""
import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile


SOURCES = {
    "linux": (
        "https://cdn.kernel.org/pub/linux/kernel/v6.x/linux-6.6.1.tar.xz",
        "da1ed7d47c97ed72c9354091628740aa3c40a3c9cd7382871f3cedbd60588234",
    ),
    "musl": (
        "https://musl.libc.org/releases/musl-1.2.5.tar.gz",
        "a9a118bbe84d8764da0ea0d28b3ab3fae8477fc7e4085d90102b8596fc7c75e4",
    ),
    "busybox": (
        "https://busybox.net/downloads/busybox-1.36.1.tar.bz2",
        "b8cc24c9574d809e7279c3be349795c5d5ceb6fdf19ca709f80cde50e47de314",
    ),
    "compiler-rt": (
        "https://github.com/llvm/llvm-project/releases/download/llvmorg-19.1.7/compiler-rt-19.1.7.src.tar.xz",
        "c12b6e764202c615c1a3af9a13d477846878757ae0e29e5f8979215a6958fffc",
    ),
}


UBOOT = (
    "https://codeload.github.com/u-boot/u-boot/tar.gz/refs/tags/v2024.01",
    "a03c3c2ba9d2bea5176c6406f1f3429a79e1147be242f5a07dbd9e89b3cc83c4",
)
LIBC_TEST = (
    "https://codeload.github.com/AssemblyScript/libc-test/tar.gz/a0c28c7673121dcb9305d1ea21aa5a42a5d9929d",
    "226a6ede307448e3d8a51ee65605cbc6999a550423f46a9eb7bac061dafb6267",
)
PROJECTS = {
    "systemd-255.tar.gz": (
        "https://codeload.github.com/systemd/systemd/tar.gz/refs/tags/v255",
        "28854ffb2cb5f9e07fcbdbaf1e03a80b3462a12edeef84893ca2f37b22e4491e",
    ),
    "mesa-26.1.4.tar.xz": (
        "https://archive.mesa3d.org/mesa-26.1.4.tar.xz",
        "072705caa9adf4740f1489194b13e278ad959166863b5271fe423a86353c9ab6",
    ),
    "gcc-4.7.4.tar.bz2": (
        "https://ftp.gnu.org/gnu/gcc/gcc-4.7.4/gcc-4.7.4.tar.bz2",
        "92e61c6dc3a0a449e62d72a38185fda550168a86702dea07125ebd3ec3996282",
    ),
    "DOOM-a77dfb96cb91780ca334d0d4cfd86957558007e0.tar.gz": (
        "https://codeload.github.com/id-Software/DOOM/tar.gz/a77dfb96cb91780ca334d0d4cfd86957558007e0",
        "dc820b68a56cf174750c6c2db27109e4ac62d6694af3bdf6ced0a92cdb80a73b",
    ),
}


def checksum(path):
    sha = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            sha.update(chunk)
    return sha.hexdigest()


def fetch(cache, url, expected, offline, filename=None):
    archive = cache / (filename or url.rsplit("/", 1)[-1])
    if archive.is_file() and checksum(archive) == expected:
        return archive
    if offline:
        raise SystemExit(f"{archive} missing or failed SHA256 check in offline mode")
    with tempfile.TemporaryDirectory(dir=cache) as temp:
        path = Path(temp) / archive.name
        subprocess.run(
            ["curl", "-fLSs", "--retry", "3", "--output", str(path), url], check=True
        )
        if checksum(path) != expected:
            raise SystemExit(f"SHA256 mismatch for {url}")
        os.replace(path, archive)
    return archive


def extract(work, archive, dirname):
    destination = work / dirname
    if destination.exists():
        raise SystemExit(f"{destination} already exists. Choose a fresh work directory.")
    print(f"Extracting verified {archive.name}", flush=True)
    with tempfile.TemporaryDirectory(dir=work) as temp:
        subprocess.run(["tar", "-xf", archive, "-C", temp], check=True)
        (Path(temp) / dirname).rename(destination)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("work", type=Path)
    parser.add_argument("--cache", type=Path, default=Path("target/source-cache"))
    parser.add_argument("--offline", action="store_true")
    parser.add_argument("--kernel-only", action="store_true",
                        help="only Linux and the musl headers used by Darwin host tools")
    parser.add_argument("--uboot", action="store_true", help="add U-Boot for the ext4 disk")
    parser.add_argument("--libc-test", action="store_true", help="add the upstream libc test suite")
    parser.add_argument("--projects", action="store_true", help="add the C compatibility corpus")
    parser.add_argument("--extras-only", action="store_true", help="extract only the specified extras")
    args = parser.parse_args()
    args.work.mkdir(parents=True, exist_ok=True)
    args.cache.mkdir(parents=True, exist_ok=True)
    extras = {}
    if args.uboot:
        extras["u-boot-2024.01.tar.gz"] = UBOOT
    if args.libc_test:
        extras["libc-test-a0c28c7673121dcb9305d1ea21aa5a42a5d9929d.tar.gz"] = LIBC_TEST
    if args.projects:
        extras.update(PROJECTS)
    for filename, (url, expected) in extras.items():
        archive = fetch(args.cache, url, expected, args.offline, filename)
        extract(args.work, archive, filename.split(".tar.")[0])
    if args.extras_only:
        if not extras:
            parser.error("--extras-only needs --uboot, --libc-test or --projects")
        return
    for name, (url, expected) in SOURCES.items():
        if args.kernel_only and name not in ("linux", "musl"):
            continue
        archive = fetch(args.cache, url, expected, args.offline)
        extract(args.work, archive, archive.name.split(".tar.")[0])


if __name__ == "__main__":
    main()
