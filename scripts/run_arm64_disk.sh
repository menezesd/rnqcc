#!/usr/bin/env bash
# Launch the bootloader with just a persistent virtio disk and user networking.
set -euo pipefail
cd "${1:-$(dirname "$0")}"
exec "${QEMU:-qemu-system-aarch64}" -machine virt -cpu cortex-a57 -smp 2 -m 512M \
    -display none -monitor none -serial stdio -no-reboot -bios u-boot.bin \
    -drive file=rnqcc.img,if=none,format=raw,id=os -device virtio-blk-pci,drive=os \
    -netdev user,id=n0 -device virtio-net-pci,netdev=n0
