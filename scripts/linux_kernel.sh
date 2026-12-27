#!/usr/bin/env bash
# Build a Linux 6.6.1 test kernel in a private source tree. Kbuild invokes
# rnqcc for C, including compiler probes, vDSOs and x86 real-mode setup.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
work=$(cd "${1:?usage: linux_kernel.sh WORK aarch64|x86_64|riscv64 [make targets...]}" && pwd)
target=${2:?expected a target architecture}
shift 2
make_cmd=${MAKE:-$(command -v gmake || command -v make)}
export PATH="${RNQCC_BIN_DIR:-$root/target/release}:$PATH"
export RNQCC_LINUX_CC="$target-linux"
export KBUILD_BUILD_TIMESTAMP="${KBUILD_BUILD_TIMESTAMP:-2026-01-01 00:00:00 UTC}"
export KBUILD_BUILD_VERSION="${KBUILD_BUILD_VERSION:-1}"
export KBUILD_BUILD_USER="${KBUILD_BUILD_USER:-rnqcc}"
export KBUILD_BUILD_HOST="${KBUILD_BUILD_HOST:-builder}"
cd "$work/linux-6.6.1"
flags=(LLVM=1 CC=rnqcc KCFLAGS=-ffreestanding)
if [[ $(uname -s) == Darwin ]]; then
    host="$work/host"
    mkdir -p "$host"/asm
    cp "$work/musl-1.2.5/include/elf.h" "$host/"
    printf '%s\n' '#include <unistd.h>' '#include <uuid/uuid.h>' \
        '#define uuid_t kbuild_uuid_t' > "$host/prefix.h"
    cat > "$host/byteswap.h" <<'EOF'
#define bswap_16 __builtin_bswap16
#define bswap_32 __builtin_bswap32
#define bswap_64 __builtin_bswap64
EOF
    cat > "$host/endian.h" <<'EOF'
#include <machine/endian.h>
#define le16toh(v) (v)
#define le32toh(v) (v)
#define le64toh(v) (v)
#define htole16(v) (v)
#define htole32(v) (v)
#define htole64(v) (v)
EOF
    printf '%s\n' 'typedef long __kernel_long_t; typedef unsigned long __kernel_ulong_t;' \
        > "$host/asm/posix_types.h"
    for width in 8 16 32 64; do
        echo "typedef uint${width}_t __u$width; typedef int${width}_t __s$width;"
    done > "$host/asm/types.h"
    flags+=(HOSTCC=/usr/bin/clang HOSTLD=/usr/bin/ld HOSTAR=/usr/bin/ar
        "HOSTCFLAGS=-Wno-error -Wno-undef -D__LIBELF_INTERNAL__=0 -I$host -include $host/prefix.h")
else
    flags+=(HOSTCC="${HOSTCC:-cc}")
fi
case "$target" in
    aarch64) arch=arm64; image=Image; fixture=linux_arm64 ;;
    riscv64) arch=riscv; image=Image; fixture=linux_riscv64 ;;
    x86_64)
        arch=x86; image=bzImage; fixture=linux_x86_64
        # Keep the same tiny no-objtool configuration across hosts. This
        # configuration is for QEMU testing only. Leave the sources intact.
        sed 's|source "init/Kconfig"|source "../rn-init"|' Kconfig > ../rn-Kconfig
        sed 's|source "arch/Kconfig"|source "../rn-arch"|' init/Kconfig > ../rn-init
        sed 's|source "arch/$(SRCARCH)/Kconfig"|source "../rn-x86"|' arch/Kconfig > ../rn-arch
        sed '/select HAVE_OBJTOOL[[:space:]]/d' arch/x86/Kconfig > ../rn-x86
        flags+=(KBUILD_KCONFIG=../rn-Kconfig KAFLAGS=-DVALIDATE_UNRET_BEGIN=)
        ;;
    *) echo "Unsupported Linux architecture $target" >&2; exit 2 ;;
esac
if [[ $target == x86_64 ]]; then flags+=(ARCH=x86_64); else flags+=(ARCH="$arch"); fi
if [[ ! -e .config ]]; then
    if [[ $target == aarch64 && ${RNQCC_ARM64_DEFCONFIG:-0} == 1 ]]; then
        "$make_cmd" "${flags[@]}" defconfig
        # Exercise static keys, tracing, debug locations and the QEMU display.
        # The 32-bit ARM vDSO would require a separate ARM32 compiler.
        scripts/config -d COMPAT_VDSO -e FTRACE -e FTRACE_SYSCALLS \
            -e TRACEPOINT_BENCHMARK -e STATIC_KEYS_SELFTEST \
            -e USB_XHCI_PCI_RENESAS -e USB_XHCI_PCI \
            -e DRM -e DRM_VIRTIO_GPU -e DRM_VIRTIO_GPU_KMS -e DRM_FBDEV_EMULATION
    else
        cp "$root/tests/fixtures/$fixture/linux.config" .config
    fi
fi
if (($#)); then
    exec "$make_cmd" "${flags[@]}" -j"${JOBS:-6}" "$@"
fi
"$make_cmd" "${flags[@]}" olddefconfig
"$make_cmd" "${flags[@]}" -j"${JOBS:-6}" "$image"
python3 "$root/scripts/linux_build_report.py" "$PWD" "$target" "$work/kernel-commands.tsv"
cp "arch/$arch/boot/$image" "$work/$image"
