#!/usr/bin/env bash
# Use disposable, trusted, unpacked source trees. Builds take place in-tree.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
fixture="$root/tests/fixtures/linux_arm64"
work=$(cd "${1:?usage: linux_arm64_distribution.sh WORK [all|kernel|userspace|boot]}" && pwd)
linux="$work/linux-6.6.1"
musl="$work/musl-1.2.5"
bb="$work/busybox-1.36.1"
make_cmd=${MAKE:-$(command -v gmake || command -v make)}
jobs=${JOBS:-6}
export PATH="${RNQCC_BIN_DIR:-$root/target/release}:$PATH"
export RNQCC_LINUX_CC=aarch64-linux
hostcc=${HOSTCC:-cc}

kernel() (
    "$root/scripts/linux_kernel.sh" "$work" aarch64
    if grep -qx CONFIG_STATIC_KEYS_SELFTEST=y "$linux/.config" && grep -qx CONFIG_BUG=y "$linux/.config"; then
        python3 "$root/scripts/aarch64_jump_labels.py" --rnqcc "$(command -v rnqcc)" --kernel "$linux"
    fi
)

userspace() (
    export RNQCC_LINUX_CC_LOG="$work/userspace-build.tsv"
    local builtins="$work/compiler-rt-19.1.7.src/lib/builtins"
    cd "$musl"
    "$make_cmd" -j"$jobs" ARCH=aarch64 CC=rnqcc AR=llvm-ar RANLIB=llvm-ranlib \
        lib/libc.a lib/crt1.o lib/crti.o lib/crtn.o
    cd "$bb"
    if [[ $(uname -s) == Darwin ]]; then hostcc=/usr/bin/clang; fi
    local flags=(ARCH=arm64 HOSTCC="$hostcc" CC=rnqcc AR=llvm-ar LD=ld.lld
        STRIP=llvm-strip NM=llvm-nm OBJCOPY=llvm-objcopy
        HOSTCFLAGS="-O2 -Wno-error=implicit-function-declaration")
    if [[ ! -e .config ]]; then
        cp "$fixture/busybox.config" .config
    fi
    # Ask BusyBox for its configured archives. Bypass its host libc link probes.
    printf 'rn-files: $(busybox-all)\n\t@echo $(busybox-all) > rn-files\n.PHONY: rn-files\n' > "$work/objects.mk"
    local includes="-nostdinc -isystem $musl/obj/include -isystem $musl/include -isystem $musl/arch/aarch64 -isystem $musl/arch/generic"
    "$make_cmd" -j"$jobs" -f Makefile -f "$work/objects.mk" "${flags[@]}" \
        CONFIG_EXTRA_CFLAGS="\"$includes\"" rn-files
    local objects
    read -r -a objects < rn-files
    local a="$musl/lib"
    local name obj runtime=()
    local headers=(-nostdinc -isystem "$musl/obj/include" -isystem "$musl/include"
        -isystem "$musl/arch/aarch64" -isystem "$musl/arch/generic")
    mkdir -p "$work/runtime"
    while read -r name; do
        obj="$work/runtime/${name##*/}.o"
        rnqcc -O2 -ffreestanding -I"$builtins" "${headers[@]}" -c "$builtins/$name.c" -o "$obj"
        runtime+=("$obj")
    done < "$fixture/builtins.txt"
    rnqcc -O2 "${headers[@]}" -c "$fixture/runtime.c" -o "$work/runtime/check.o"
    ld.lld -m aarch64elf -static --gc-sections -o "$work/runtime/check" \
        "$a/crt1.o" "$a/crti.o" "$work/runtime/check.o" "$a/libc.a" "${runtime[@]}" "$a/crtn.o"
    "$make_cmd" -C "$musl" -j"$jobs" ARCH=aarch64 CC=rnqcc AR=llvm-ar RANLIB=llvm-ranlib \
        LDFLAGS="-fuse-ld=lld -Wl,-Bsymbolic,-z,defs" LIBCC="${runtime[*]}" lib/libc.so lib/Scrt1.o
    rnqcc -O2 -fPIC "${headers[@]}" -c "$fixture/dynamic.c" -o "$work/runtime/dynamic.o"
    ld.lld -m aarch64elf -pie --dynamic-linker /lib/ld-musl-aarch64.so.1 \
        -o "$work/runtime/dynamic" "$a/Scrt1.o" "$a/crti.o" "$work/runtime/dynamic.o" \
        -L"$a" -lc "$a/crtn.o"
    ld.lld -m aarch64elf -static --gc-sections -o "$work/busybox" \
        "$a/crt1.o" "$a/crti.o" "${objects[@]}" "$a/libc.a" "${runtime[@]}" "$a/crtn.o"
)

boot() (
    cd "$work"
    python3 "$root/scripts/linux_userspace_report.py" "$work"
    local devices=()
    if grep -qx CONFIG_STATIC_KEYS_SELFTEST=y "$linux/.config" && grep -qx CONFIG_BUG=y "$linux/.config"; then
        devices+=(--check-keys)
    fi
    python3 "$root/scripts/linux_arm64_devices.py" "$linux" Image busybox --runtime runtime/check \
        --shared "$work" "${devices[@]+"${devices[@]}"}"
    python3 "$root/scripts/linux_arm64_bundle.py" "$work"
)

case "${2:-all}" in
    all) kernel; userspace; boot ;;
    kernel) kernel ;;
    userspace)
        userspace
        python3 "$root/scripts/linux_userspace_report.py" "$work"
        ;;
    boot) boot ;;
    *) echo "Expected all, kernel, userspace or boot" >&2; exit 2 ;;
esac
