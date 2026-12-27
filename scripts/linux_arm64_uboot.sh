#!/usr/bin/env bash
# Build the stock qemu_arm64_defconfig using the same CC as the Linux guest.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(cd "$1" && pwd)
tree="$work/u-boot-2024.01"
out="$work/u-boot-build"
mkdir -p "$out"
export PATH="${RNQCC_BIN_DIR:-$root/target/release}:$PATH"
export RNQCC_LINUX_CC=aarch64-linux RNQCC_LINUX_CC_LOG="$out/build.tsv"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-1767225600}"
make_cmd=${MAKE:-$(command -v gmake || command -v make)}
# The stock ARM64 EFI script groups .dynamic and .text, requiring GNU ld.
flags=(O="$out" CC=rnqcc CROSS_COMPILE="${CROSS_COMPILE:-aarch64-linux-gnu-}"
       KCFLAGS=-fintegrated-as KAFLAGS=-fintegrated-as)
if [[ $(uname -s) == Darwin ]]; then
    prefix="${HOST_PREFIX:-/opt/local}"
    flags+=("HOSTCC=/usr/bin/clang -I$prefix/include -Wno-error" HOSTLD=/usr/bin/ld
            "HOSTLDFLAGS=-L$prefix/lib")
else
    flags+=("HOSTCC=${HOSTCC:-cc}")
fi
if [[ ! -f "$out/.config" ]]; then
    "$make_cmd" -C "$tree" "${flags[@]}" qemu_arm64_defconfig
fi
"$make_cmd" -C "$tree" -j"${JOBS:-8}" "${flags[@]}" u-boot.bin
python3 "$root/scripts/linux_arm64_disk.py" "$work"
