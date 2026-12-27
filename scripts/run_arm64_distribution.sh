#!/usr/bin/env bash
# Launch the serial console from a build directory or an unpacked image bundle.
set -euo pipefail
cd "${1:-$(dirname "$0")}"
append='console=ttyAMA0 panic=1 rdinit=/init'
if [[ ${RNQCC_CHECK_STATIC_KEYS:-0} == 1 ]]; then
    append+=" loglevel=8 initcall_debug panic_on_warn=1"
fi
storage=()
if [[ -f data.ext4 ]]; then
    storage=(-drive file=data.ext4,format=raw,if=none,id=disk0 -device virtio-blk-pci,drive=disk0)
fi
exec "${QEMU:-qemu-system-aarch64}" -machine virt -cpu cortex-a57 -smp 2 -m 512M \
    -nographic -monitor none -no-reboot -netdev user,id=n0 -device virtio-net-pci,netdev=n0 \
    ${storage[@]+"${storage[@]}"} -kernel Image -initrd init.cpio -append "$append"
