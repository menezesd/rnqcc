# Native code generation checks

These results come from an Apple Silicon macOS development machine. The project
builds used successive rnqcc builds while reducing compatibility failures.
All third-party sources and generated binaries stayed outside the repository.

## Integer loop

Save the earlier release executable before rebuilding rnqcc, then run

```sh
cargo build --release --locked
python3 scripts/codegen_bench.py --baseline /path/to/baseline --gcc gcc-mp-15 --repeat 7 --rounds 50000
```

All ten executables printed `2215351809`. Each round walks 1,024 unsigned
integers. Times below are median child CPU milliseconds, including startup.
The script also reports wall time. Other builds ran concurrently, so timing
differences need confirmation on an idle machine.

| Compiler | Flags | Build CPU ms | Run CPU ms | Binary bytes | Kernel instructions | Stack references | Frame bytes |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Clang | -O0 | 95.76 | 105.78 | 33688 | 41 | 21 | 32 |
| Clang | -O1 | 101.57 | 87.42 | 33688 | 20 | 0 | 0 |
| Clang | -O2 | 106.67 | 86.9 | 33688 | 20 | 0 | 0 |
| GCC 15 | -O0 | 172.57 | 204.37 | 33512 | 44 | 21 | 32 |
| GCC 15 | -O1 | 182.23 | 86.23 | 33512 | 17 | 0 | 0 |
| GCC 15 | -O2 | 187.46 | 87.01 | 33512 | 19 | 0 | 0 |
| rnqcc before changes | default | 155.97 | 91.02 | 33544 | 34 | 0 | 64 |
| rnqcc before changes | --optimize | 154.79 | 129.94 | 33544 | 33 | 0 | 64 |
| rnqcc | default | 157.47 | 89.55 | 33544 | 26 | 0 | 0 |
| rnqcc | --optimize | 155.79 | 106.38 | 33544 | 23 | 0 | 0 |

The instruction and stack columns describe the emitted `kernel` function.
They count static instructions and explicit stack accesses. The frame column
counts stack subtractions. A reserved frame can have zero accesses.
The optimized kernel uses a scaled load and advances the scaled index by 37
each iteration. The default build still multiplies the index. Its lower run
time in this sample shows why instruction count alone cannot predict speed.

## Project checks

| Project | Configuration and scope | Check |
| --- | --- | --- |
| Git 2.45.2 | Local CLI build with curl, SSL, gettext and Tcl/Tk disabled. Rebuilt the UTF-8 object with iconv for macOS. | Initialized a repository, staged a file, committed, checked status and object integrity, and read back the file. |
| CPython 3.12.4 | Interpreter, shared modules and selected test extensions. | Ten test files succeeded, covering integers, containers, bytes, Unicode, grammar, ranges and builtins. The runner reported 954 tests run and 19 skips. |
| Redis 7.2.5 | libc allocator, TLS disabled, Unix socket only. | Tested PING, SET, INCRBY, Lua execution and SAVE. |
| FFmpeg 6.1.1 | File protocol, WAV muxer and demuxer, signed 16-bit PCM codec, assembly disabled. | Compared all 8,192 samples after a WAV round trip. |
| PostgreSQL 16.3 | No ICU, readline or zlib. Staged the server, initdb, libpq, PL/pgSQL, time zone data and supporting modules locally. | Initialized a cluster. The standalone backend returned 338350 for the sum of squares from 1 to 100, restored 1,000 rows after rollback and produced 999 matches in a self-join. |
| QEMU 9.0.1 | Meson configured with Clang. Ninja used rnqcc for C compilation and Clang for linking. Used the portable paths described below. | `qemu-img` created, inspected and checked an 8 MiB QCOW2 image. The AArch64 system emulator passed the bidirectional ABI checks in both modes. |

### QEMU build details

The AArch64 softmmu configuration disabled default features, downloads,
documentation and warnings as errors, and enabled tools. The local build used
the following QEMU fallbacks. These choices apply to the external build only.

- Used QEMU's generic `aes-round.h` and `clmul.h` in place of the AArch64
  headers that require additional NEON intrinsics.
- Defined `__NO_INLINE__` for `block/mirror.c`, `ui/console.c`,
  `fsdev/qemu-fsdev-throttle.c` and `target/arm/tcg/crypto_helper.c` so
  QEMU uses its runtime assertion path.
- Set `__has_builtin(x)` to zero for `fpu/softfloat.c` because the external
  preprocessor advertised `__builtin_addcll`, which rnqcc does not implement.

The ABI runner loads a freestanding ELF into the virt machine and checks calls
between rnqcc and Clang in both directions, including register preservation.
The Clang fixture uses strict alignment because the MMU is off.

```sh
python3 scripts/aarch64_linux_abi_oracle.py --lld ld.lld-mp-22 --qemu /path/to/qemu-system-aarch64
```

## Differential testing

Csmith seeds 6000 through 6499 used a maximum of six functions and block
depth three, with packed structs disabled. The host compiler and both rnqcc
modes consumed the same preprocessed input. All 442 completed comparisons
matched. The other 58 reference executables timed out even with a 15-second
retry. The runs spanned development builds.

The repository generator also exercised the four target combinations
and compared native executable results with the host compiler.

```sh
python3 scripts/fuzz_smoke.py --rnqcc target/release/rnqcc --rnqcc-arg=--optimize --seed 20261450 --cases 100 --compare-runtime
```


### GCC torture

Both optimized execution runs passed 1,656 of 1,656 cases. The host
preprocessor compile run passed 1,976 cases, with two GCC GIMPLE skips.
The internal preprocessor compile run passed 1,975 cases and also skipped
`pr110386-2.c` (Linux intrinsics). The runs used the same compiler build,
before the final incomplete-array pointer and AArch64 atomic fixes.
See [the runner notes](c-subset.md#real-project-compatibility-work) for cases
that stop after assembly generation.

## Additional Apple Silicon project checks

These are local release-build results on macOS arm64. The source trees and
build products live outside rnqcc. The checks used the host preprocessor and
the default optimization mode unless noted.

| Project | Build and runtime check |
| --- | --- |
| libffi 3.4.6 | Configured with `gcc_cv_as_cfi_pseudo_op=no` and `--disable-shared` because the host assembler rejected CFI directives in `sysv.S`. Built both C and preprocessed assembly through rnqcc. All 33 selected call tests passed with both Clang and rnqcc callers and matching stdout. |
| Box2D 3.1.1 | CMake with `BOX2D_SAMPLES=OFF`, default SIMD and host C++ for enkiTS. All unit tests passed, including determinism. |
| Opus 1.5.2 | CMake with `OPUS_BUILD_TESTING=ON`, NEON sources enabled. All five tests passed with `SEED=12345 ctest -j4 --timeout 900`. A separate build with `OPUS_PRESUME_NEON=ON` and `OPUS_MAY_HAVE_NEON=OFF` encoded and decoded 20 mono frames of 960 samples at 48 kHz. The NEON header implements intrinsics using portable loops. |
| Wren 0.4.0 | 862 tests passed with 3,855 expectations in each of default and optimized builds. |
| Brotli 1.1.0 | Static CMake build, all 14 CTest cases passed. |
| PCRE2 10.44 | CMake with `PCRE2_SUPPORT_JIT=ON`, all four CTest cases passed, including JIT. |
| TinyCC 0.9.28rc (mob snapshot) | rnqcc built tcc. Compiled and ran Hello World and a sum loop. The upstream tests passed with `make -C tests CC=clang all` using Clang for reference programs. Compiling the reference program itself with rnqcc still encounters duplicate block-local labels in `statement_expr_test`. |
| nginx 1.26.2 | Disabled the rewrite and gzip modules. Validated the configuration with `nginx -t` and served a static file on loopback with byte-identical contents. |
| GNU Make 4.4.1 | Disabled NLS and Guile. All 1,418 tests passed in the physical build path with GNU ar. The test compiler wrapper set `CC=/usr/bin/clang` for host tools and `TMPDIR=/tmp` to keep the cached NEON header outside the harness's scratch directory. |
| libxml2 2.12.9 | Static build without Python, zlib, lzma or dynamic modules. `make check` completed, including 288,722 API cases and 1,384 fuzz inputs. |

For the libffi checks, compile each of the following upstream sources separately
against the new static library from its configured build directory, first with
Clang and then with rnqcc. Compare exit status and stdout.

```sh
for source in ../testsuite/libffi.call/struct*.c ../testsuite/libffi.call/float*.c \
              ../testsuite/libffi.call/va_*.c ../testsuite/libffi.call/align_mixed.c \
              ../testsuite/libffi.call/callback.c
do
    clang -I. -Iinclude -I../include "$source" .libs/libffi.a -o caller-clang || exit 1
    "$RNQCC" -I. -Iinclude -I../include "$source" .libs/libffi.a -o caller-rnqcc || exit 1
    ./caller-clang >clang.out && ./caller-rnqcc >rnqcc.out && cmp clang.out rnqcc.out || exit 1
done
```

### Ruby 3.3.6 on arm64 Darwin

The existing build tree was configured with rnqcc as CC and
`--disable-install-doc --disable-yjit --disable-rjit --disable-shared`.
After fixing the compiler, we replayed two configure probes separately.
The C99 stdbool probe now compiles and the file-scope array typedef using
the runtime page size is rejected. We updated the generated config.h to
set `HAVE_STDBOOL_H` to 1 and `HAVE_CONST_PAGE_SIZE` to 0 before rebuilding.
A fresh configure run remains unverified. Ruby sources were unchanged.

`make miniruby`, `make ruby`, `make all` and `make test-basic` passed.
The following subset of bootstrap tests passed all 825 cases in a shell
with brace expansion. The built interpreter also loaded OpenSSL and
round-tripped JSON through zlib.

```sh
/usr/bin/ruby --disable=gems bootstraptest/runner.rb \
  --ruby="$PWD/ruby --disable-gems -I$PWD/lib" \
  bootstraptest/test_{attr,block,class,eval,exception,fiber,flow,insns,jump,literal,marshal}.rb
```

### Linux 6.6.1 arm64

Use an in-tree arm64 defconfig with generated headers, including bounds.h
and timeconst.h. From the rnqcc checkout, with Clang 19, LLD and
qemu-system-aarch64 on PATH, run

```sh
cargo build --release --locked
python3 scripts/linux_arm64_smoke.py /path/to/linux-6.6.1
```

Clang preprocesses the kernel sources and assembles rnqcc output.
In default and optimized modes, 14 library files compiled. A freestanding
QEMU harness ran the kernel's sort, list_sort and bsearch against 257
entries, including stable ordering for duplicate list keys. The other
eleven files are compile-only checks.

With the full defconfig headers, fs/read_write.c also assembled
in a separate probe. Static keys in this configuration still
require symbol-plus-offset immediates in the arm64 jump table.

#### Minimal kernel boot

Start in a separate, trusted Linux 6.6.1 source tree. Use LLVM 19 tools
under their unversioned names on PATH, GNU Make, GNU sed, GNU coreutils
and the normal kernel build dependencies. On macOS we used MacPorts
LLVM and GNU utilities followed by the host PATH. We supplied musl
1.2.5's include/elf.h and a forced include for the host tools to avoid
a conflict between Darwin and modpost's uuid_t. Linux hosts can omit
the Darwin block.

```sh
export ARCH=arm64 LLVM=1
host_cc=clang
if [ "$(uname -s)" = Darwin ]; then
    export PATH=/opt/local/libexec/llvm-19/bin:/opt/local/libexec/gnubin:$PATH
    compat=$(mktemp -d)
    curl -fsSL https://raw.githubusercontent.com/ifduyue/musl/v1.2.5/include/elf.h -o "$compat/elf.h"
    printf '%s\n' '#include <unistd.h>' '#include <uuid/uuid.h>' \
        '#define uuid_t kbuild_uuid_t' > "$compat/prefix.h"
    host_cc=/usr/bin/clang
    export HOSTCFLAGS="-I$compat -include $compat/prefix.h"
fi
make_cmd=$(command -v gmake || command -v make)
"$make_cmd" HOSTCC="$host_cc" tinyconfig
scripts/config -e PRINTK -e SERIAL_8250 -e SERIAL_8250_CONSOLE \
    -e SERIAL_AMBA_PL011 -e SERIAL_AMBA_PL011_CONSOLE -e TTY \
    -e BLK_DEV_INITRD -e BINFMT_ELF -e FUTEX -e DEVTMPFS -e PROC_FS \
    -e SYSFS -e TMPFS -e SHMEM -e EXPERT -d EFI -d RANDOMIZE_BASE \
    -d STACKPROTECTOR -d MODULES -d DEBUG_INFO -d WERROR -d JUMP_LABEL \
    -e ARM64_4K_PAGES -e RD_GZIP
"$make_cmd" HOSTCC="$host_cc" olddefconfig
"$make_cmd" HOSTCC="$host_cc" -j6 Image
export LINUX="$PWD"
```

From rnqcc, run the following commands. The default test replaces three
kernel objects. The probe checks every C file used by the final link.
The last command rebuilds all target C objects, links a separate kernel
and runs it under QEMU. Choose a new output directory for each run.

```sh
cargo build --release --locked
python3 scripts/linux_arm64_boot.py "$LINUX"
python3 scripts/linux_arm64_boot.py "$LINUX" --probe
python3 scripts/linux_arm64_boot.py "$LINUX" --all --optimize --smp 2 --output target/linux-arm64
```

In the optimized run, rnqcc compiled all 554 kernel C inputs (553 archive
members and `init/version-timestamp.c`) plus the arm64 vDSO's
`vgettimeofday.c`. The script links the vDSO first, checks for dynamic
relocations, regenerates the signal trampoline offset and assembles the
wrapper against the new shared object. It leaves the Kbuild tree intact.
No unresolved symbols or substitute definitions are allowed in the link.

This tests rnqcc as the C compiler for the target. Clang preprocesses
each input using Kbuild's saved flags and assembles rnqcc output. The
build reuses Kbuild's generated headers, linker scripts, other assembly
objects and host tools. LLD links the image. The version banner still
identifies the original Kbuild toolchain. The test covers the configuration
above, with LTO, loadable modules and kallsyms disabled. It does not
verify every Kbuild flag or exercise a direct `make CC=rnqcc` build.

The `--smp 2` check requires both CPUs to come online. The default is one
CPU. QEMU boots the saved `Image` with an initramfs containing an rnqcc-compiled
`/init`. PID 1 verifies its process ID, finds the vDSO through the ELF
auxiliary vector, calls its monotonic clock function, and requests power
off. A successful `boot.log` ends with

```text
rnqcc: reached userspace as PID 1
rnqcc: vDSO clock_gettime passed
reboot: Power down
```

To repeat the boot without compiling again, run

```sh
qemu-system-aarch64 -machine virt -cpu cortex-a57 -smp 2 -m 512M -nographic -no-reboot \
    -kernel target/linux-arm64/Image -initrd target/linux-arm64/init.cpio \
    -append 'console=ttyAMA0 earlycon=pl011,0x9000000 panic=1 rdinit=/init'
```

#### Mixed kernel regression

This command uses Bash or Zsh brace expansion. It replaces 45 objects,
including kernel startup, the core scheduler, initramfs unpacking and
filesystem I/O. The remaining kernel objects come from the Clang build.
QEMU reached PID 1 and powered off cleanly. The symbol table placed
`runqueues` between `__per_cpu_start` and `__per_cpu_end`.

```sh
python3 scripts/linux_arm64_boot.py "$LINUX" --optimize --output target/linux-arm64-mixed45 \
    init/main.o init/initramfs.o fs/read_write.o kernel/sched/core.o \
    lib/{bcd,sort,parser,bitmap,list_sort,uuid,clz_ctz,bsearch,find_bit,llist}.o \
    lib/{memweight,kfifo,base64,errseq,string_helpers,hexdump,kstrtox,hweight,bitrev,crc32,xxhash,checksum}.o \
    lib/math/{div64,gcd,lcm,int_log,int_pow,int_sqrt,reciprocal_div,rational}.o \
    lib/zlib_inflate/{inffast,inflate,infutil,inftrees,inflate_syms}.o \
    lib/lzo/lzo1x_decompress_safe.o lib/lz4/lz4_decompress.o \
    lib/xz/{xz_dec_syms,xz_dec_stream,xz_dec_lzma2,xz_dec_bcj}.o
```

#### ARM64 PCI and BusyBox test

Start with a separate copy of the minimal build above. In that Linux tree
enable the following built-in drivers and rebuild with the same host tools.

```sh
scripts/config -e BLOCK -e BLK_DEV -e NET -e NETDEVICES -e NET_CORE \
    -e INET -e PACKET -e UNIX -e PCI -e PCI_HOST_GENERIC -e VIRTIO_MENU \
    -e VIRTIO_PCI -e VIRTIO_MMIO -e VIRTIO_BLK -e VIRTIO_NET -e EXT4_FS \
    -e USB_SUPPORT -e USB -e USB_XHCI_HCD -e USB_XHCI_PCI -e USB_HID \
    -e HID_GENERIC -e DRM -e DRM_VIRTIO_GPU -e DRM_FBDEV_EMULATION \
    -e FB -e FRAMEBUFFER_CONSOLE -e INPUT_EVDEV -e UNIX98_PTYS \
    -e SYSVIPC -e POSIX_TIMERS -e MULTIUSER -e FILE_LOCKING -e EPOLL \
    -e SIGNALFD -e TIMERFD -e EVENTFD -e TUN -e DEVTMPFS_MOUNT \
    -e PROC_SYSCTL -e BINFMT_SCRIPT -d NET_VENDOR_INTEL -d WIRELESS \
    -d WLAN -d ETHERNET -d DRM_PANEL -d DRM_BRIDGE -d SOUND
"$make_cmd" HOSTCC="$host_cc" olddefconfig
"$make_cmd" HOSTCC="$host_cc" -j6 Image
export LINUX_DEVICES="$PWD"
```

Use a static AArch64 BusyBox with `sh` mapped to ash, arithmetic, echo,
test, mount, umount, cat, ifconfig, ping with count and timeout support,
nc, sleep, dd and poweroff. Set `BUSYBOX` to that binary. The run here used
BusyBox 1.36.1 with 174 C files compiled by rnqcc from Clang-preprocessed
inputs, Clang-assembled objects, musl startup files and libc, and libgcc.
The test accepts a prebuilt BusyBox too. Install `mke2fs` and use QEMU
with user networking, PCI, VirtIO, xHCI and USB keyboard support.

All 1,062 kernel C inputs compiled separately. The all-rnqcc link still
has unresolved build assertions in IPv6 ICMP callback registration and
the DRM EDID timing table. The following mixed build explicitly keeps
those two Clang objects. Every other C object and the vDSO must build
with rnqcc. Run from the compiler repository.

```sh
python3 scripts/linux_arm64_boot.py "$LINUX_DEVICES" --optimize --smp 2 \
    --keep-clang net/ipv6/icmp.o --keep-clang drivers/gpu/drm/drm_edid.o \
    --output target/linux-arm64-devices
python3 scripts/linux_arm64_devices.py "$LINUX_DEVICES" \
    target/linux-arm64-devices/Image "$BUSYBOX"
```

The mixed kernel booted on two CPUs with 1,060 rnqcc kernel C objects
plus the vDSO. The second command creates a temporary ext4 disk and listens on an
ephemeral loopback port. The guest verifies data after unmount and remount,
pings the QEMU gateway, exchanges a TCP message with the host, writes a page
to the VirtIO GPU framebuffer and reads a USB key injected by the QEMU
monitor. Finally the harness sends an arithmetic command over the serial
console to interactive ash and checks its answer and the poweroff message.
The disk, device initramfs and monitor socket are temporary.

### Linux 6.6.1 x86-64

Use a separate, disposable in-tree LLVM build. Start with the following
settings on a Linux host with the usual kernel build dependencies.

```sh
export ARCH=x86_64 LLVM=1
make tinyconfig
scripts/config -e 64BIT -e PRINTK -e TTY -e SERIAL_8250 -e SERIAL_8250_CONSOLE \
    -e EARLY_PRINTK -e BLK_DEV_INITRD -e BINFMT_ELF -e BINFMT_SCRIPT \
    -e FUTEX -e DEVTMPFS -e PROC_FS -e SYSFS -e TMPFS -e SHMEM \
    -e EXPERT -e MULTIUSER -e RD_GZIP -d EFI -d RANDOMIZE_BASE \
    -d STACKPROTECTOR -d MODULES -d DEBUG_INFO -d WERROR -d STACK_VALIDATION \
    -d UNWINDER_ORC -d JUMP_LABEL -d RETPOLINE -d RETHUNK -d X86_KERNEL_IBT \
    -d X86_5LEVEL -d CPU_MITIGATIONS -d SMP -d X86_MCE
make olddefconfig
make -j6 bzImage
export LINUX_X86="$PWD"
```

The tested machine ran Darwin. In addition to the ARM64 host adjustments,
we supplied Linux byte-order and integer type headers to the host tools.
We used an alternate Kconfig without the x86-64 `select HAVE_OBJTOOL`
line and `KAFLAGS=-DVALIDATE_UNRET_BEGIN=` for the resulting build without
objtool. This leaves objtool validation untested. Configuration and object
counts can differ on Linux. Keep the same Kbuild settings for the relink.

From rnqcc, use `--probe` to compile and assemble C members of the three
kernel archives. This is a partial port. The probe exits nonzero if any
member fails. It excludes the compressed boot stub and separately linked
vDSO code.

```sh
python3 scripts/linux_x86_64_boot.py "$LINUX_X86" --probe
```

On the Darwin-hosted build, 527 of 585 objects compiled and assembled.
Of the 58 failures, 43 required an inline assembly immediate and 11
required a constant case value. Two static initializers, a range
designator and a named matching asm constraint account for the other four.

To test a mixed kernel, compile selected objects into a fresh directory.
The copy step below replaces generated objects in the disposable tree.
Kbuild relinks the image, then `cmp` checks that Kbuild retained each
replacement. These commands use Bash arrays and brace expansion.

```bash
objects=(init/initramfs.o
    lib/{sort,bsearch,list_sort,base64,bcd,bitmap,bitrev,clz_ctz,cmdline}.o
    lib/{crc32,ctype,earlycpio,errseq,find_bit,hexdump,kfifo,kstrtox,llist}.o
    lib/{memweight,parser,rbtree,string_helpers,uuid,xxhash}.o
    lib/math/{div64,gcd,int_log,int_pow,int_sqrt,lcm,reciprocal_div}.o)
out=target/linux-x86_64
python3 scripts/linux_x86_64_boot.py "$LINUX_X86" "${objects[@]}" --output "$out"
for obj in "${objects[@]}"; do cp "$out/$obj" "$LINUX_X86/$obj" || exit 1; done
make -C "$LINUX_X86" ARCH=x86_64 LLVM=1 -j6 bzImage
for obj in "${objects[@]}"; do cmp "$out/$obj" "$LINUX_X86/$obj" || exit 1; done
python3 scripts/linux_x86_64_boot.py "$LINUX_X86" \
    --kernel "$LINUX_X86/arch/x86/boot/bzImage"
```

The final command compiles the x86-64 PID 1, packs a fresh initramfs and
boots the supplied image under QEMU. It verifies the process ID, both
outcomes of a compare-and-exchange flag output, serial output and reboot.
The 32-object mixed kernel passed twice. The rest of the kernel, including
the compressed boot code, came from the reference build.
