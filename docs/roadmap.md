# Compatibility roadmap

The following work is ordered by its value for compiling a complete Linux
system. Passing a compile-only probe is distinct from linking and running a
binary. Each milestone should have a reproducible end-to-end test.

| Milestone | Current evidence | Next acceptance test |
| --- | --- | --- |
| Native x86-64 variadic ABI | Mixed rnqcc and Clang calls passed on macOS. Clang and GCC each passed both directions with rnqcc as Linux PID 1, including vectors and complex values. | Extend the matrix to wider vectors with AVX enabled. |
| Direct kernel Kbuild | Linux 6.6.1 ARM64 and [x86-64](codegen-checks.md#linux-661-x86-64) booted under QEMU with `CC=rnqcc`, including x86 real-mode setup. | Validate additional configurations with objtool enabled. |
| musl libc | Static and shared musl 1.2.5 booted with BusyBox 1.36.1. The 370 libc-test runs matched the Clang control, including dynamic loading and TLS. | Expand math coverage and check newer musl releases against the same inputs. |
| x86 32-bit and 16-bit | Direct ELF passed mixed Clang calls, pointer and data probes in both x86 modes. | Check the inline assembly used by the Linux setup objects. |
| Native ELF writer | The standalone path and the regular driver at `-O0` and `-O2` passed mixed calls and data relocations on five targets. | Add TLS and short vector coverage. |
| RISC-V 64 | RV64IM passed mixed calls, recursion, stack arguments and static storage tests in Unicorn. | Exercise these cases under Linux. |
| SIMD and register allocation | The AArch64 array loops use NEON. Balancing the unsigned sum reduced pressure benchmark CPU time by 28%. | Reduce the frame and stack traffic for values live across calls. |
| DWARF | Direct ELF supports DWARF 4 function lines, parameters and local stack locations. | Add statement positions, prologue-aware locations and debugger tests. |

Further compatibility targets include U-Boot, Doom or Quake, systemd, Mesa
and the GCC C frontend. These projects have separate build and runtime goals.

## ARM64 Linux in QEMU

The [nightly workflow](../.github/workflows/linux-nightly.yml) lists the Ubuntu
dependencies. The [source fetcher](../scripts/linux_sources.py) pins the
archives by SHA-256. Use a fresh working directory without spaces when changing
compilers. The build modifies the extracted sources and reuses existing objects.

```sh
cargo build --locked --release
export PATH="/usr/lib/llvm-19/bin:$PATH"
python3 scripts/linux_sources.py target/distro --libc-test
scripts/linux_arm64_distribution.sh target/distro
scripts/run_arm64_distribution.sh target/distro
```

On Apple Silicon the tested PATH prefix was
`/opt/local/libexec/llvm-19/bin:/opt/local/libexec/gnubin` with GNU make,
GNU sed, LLVM 19, QEMU and e2fsprogs installed.
Build rnqcc using the host toolchain before changing PATH.

The build script accepts `kernel`, `userspace` and `boot` as optional second
arguments for separate stages. The kernel stage sets
`RNQCC_LINUX_CC=aarch64-linux` and invokes GNU make with
`ARCH=arm64 LLVM=1 CC=rnqcc KCFLAGS=-ffreestanding`. The driver sends
named C inputs through rnqcc for code generation. Clang handles preprocessing,
dependency output, assembly and flag probes, so the kernel banner identifies
Clang. LLD links the guest and a host compiler builds host tools. rnqcc builds
26 compiler-rt files for binary128 arithmetic and conversions, complex
multiplication and the AArch64 floating-point environment. The guest link needs no libgcc. The driver implements selected
build flags.
The kernel configuration uses `CONFIG_INIT_STACK_NONE`.

The automated boot checks binary128 and complex arithmetic, loads a shared
object, writes an ext4 file and reads it after remount, exercises
ICMP and TCP, writes the framebuffer, receives a USB keyboard event, checks
ash arithmetic and powers down. A second initramfs starts an interactive
shell. Unpack `rnqcc-arm64.tar.gz` and run `./run_arm64_distribution.sh`
on a machine with qemu-system-aarch64. Inside the guest try

```sh
uname -m
ping -c 1 10.0.2.2
echo hello >/tmp/example
cat /tmp/example
poweroff -f
```

The guest has a volatile root, QEMU user networking and a serial console
without shell job control. The ext4 test disk is temporary.

## Static and shared libc-test

After the ARM64 distribution build, run the following command from the
repository root. For an existing distribution without libc-test, first run
`python3 scripts/linux_sources.py target/distro --extras-only --libc-test`.
The fetcher accepts `--offline` with a populated `--cache` directory.

```sh
python3 scripts/linux_arm64_libc_test.py target/distro target/distro/libc-test-*/ \
    --compare-clang
```

The runner builds programs from the pinned libc-test revision
`a0c28c7673121dcb9305d1ea21aa5a42a5d9929d` and boots them in QEMU.
The default selection has 72 functional, 56 regression and 59 math cases.
All 187 run against shared musl. The 183 that can run statically also link
against `libc.a`. Use `--linkage static` or `--linkage shared` to narrow the
run. Repeat `--case` for individual inputs, for example
`--case functional/dlopen --case functional/tls_init_dlopen`.

With `--compare-clang`, the runner rebuilds musl and the test programs with
Clang and boots them separately. On musl 1.2.5 both compilers passed 368
of 370 programs. Both versions of `functional/strptime` reported the same five
parse failures for `%F`, `%s` and `%z`. Only that exact set of diagnostics
and exit status is accepted for those programs, and only when both runs agree.
Without the comparison any failing program fails the command. Missing or
duplicate results and incomplete shutdowns also fail the check.

The nightly job uploads the summary and the guest logs
`target/distro/libc-test.log` and `target/distro/libc-test-clang.log`.
Run `python3 scripts/test_libc_results.py` to test the result checks locally
without booting a guest.

## Direct ELF experiments

The native writer produces little-endian Linux objects directly. Use
`--native-elf -c` for normal preprocessing, target selection, debug info and
optimization. The standalone `--experimental-elf` entry point takes plain C
without preprocessing directives. Both paths currently support a subset of
C and the static small code model. TLS and short vectors are unsupported.

```sh
cargo build --release --locked
echo 'int twice(int a) { return a * 2; }' > target/twice.c
target/release/rnqcc --native-elf -c --target aarch64-linux --internal-cpp \
    -ffreestanding -O2 -g target/twice.c -o target/twice.o
llvm-dwarfdump --verify target/twice.o
python3 -m venv target/emulator
target/emulator/bin/pip install unicorn==2.1.4 pyelftools==0.33
for driver in standalone O0 O2; do
    target/emulator/bin/python scripts/native_elf_smoke.py --cc clang \
        --rnqcc target/release/rnqcc --driver "$driver" || exit 1
done
```

Nightly runs all three modes for `aarch64`, `i386-16`, `i386`, `x86_64` and
`riscv64`. The `arm64-build-log` artifact includes a `native-elf-*.log` file
for each mode. Use `--target` to narrow the test to one or more targets.
The 16-bit case uses three register arguments and the RISC-V case uses
RV64IM with the LP64 ABI. Use LLVM with all three architectures, LLD and
`llvm-dwarfdump`. On macOS use `--cc /usr/bin/clang` for the host reference
and `--clang` for a cross-capable LLVM Clang.

Each run verifies the relocatable and linked objects, checks the DWARF producer,
source file and line of each rnqcc function, then executes mixed Clang and
rnqcc code in Unicorn. The driver probes include a local header that checks
`__OPTIMIZE__` against the requested mode. The 13 entry points and
102 input triples give 1,326 comparisons against host C per target and mode,
or 19,890 overall. Probes cover stack arguments, recursion, pointer arithmetic,
data relocations, 64-byte function alignment and calls in both directions.

For a quick local check without Unicorn or LLVM, run
`cargo test --locked --test cli native_elf_driver`. This checks the driver
on the same targets at both optimization levels without `-g`, including
the preprocessor's selection of the correct `__OPTIMIZE__` branch.

## Performance and differential tests

The previously recorded Apple Silicon slowdown reproduced on the original
integer loop. Disabling vectorization made little difference. A redundant
32-bit register move between the multiply and the next iteration's XOR
extended the dependency chain. After coalescing that copy and folding a
shift, the optimized kernel took 51.01 ms versus 63.67 ms before the fix
and 51.35 ms at `-O0` on an Apple M5 Max (50,000 rounds, 11 runs).
The [benchmark results](codegen-checks.md#integer-loop) include checksums,
the four other workloads and a [follow-up on register pressure](codegen-checks.md#loop-carried-unsigned-sums).

Nightly saves timings and static assembly metrics for both
`scripts/codegen_bench.py` and `scripts/codegen_bench.py --suite --scalar`
in the per-host `codegen-comparison` artifacts. A checksum mismatch fails
the run. Timings on shared runners are for diagnosis.

The nightly job compares 250 generated programs against each of GCC and
Clang and logs the seed. The ARM64 vector regression in `tests/cli.rs`
compares 10,000 in-place updates with host C for each optimization mode.
NEON lowering covers explicit 128-bit integer vectors with matching operand
types for add, subtract, bitwise operations and multiply through 32-bit
lanes. Freestanding and general-register-only builds retain scalar lowering.

## Reproducing the x86-64 variadic checks

Build with `cargo build --locked`. Run the assembly checks on any host.
On x86-64 Linux, add both host compilers to exercise mixed translation units.

```sh
python3 scripts/x86_64_varargs_abi_smoke.py --rnqcc target/debug/rnqcc
python3 scripts/x86_64_varargs_abi_smoke.py --rnqcc target/debug/rnqcc --host-cc gcc --host-cc clang
```

The following command uses an existing x86-64 Linux image with initramfs
support and a serial console. It builds a static test process using Clang,
rnqcc and LLD, creates an initramfs with cpio, and checks the serial log for
success and reboot. The kernel itself is unchanged. Select a versioned LLD
with `--linker` if needed.

```sh
python3 scripts/x86_64_varargs_abi_smoke.py --rnqcc target/debug/rnqcc \
    --kernel target/linux-x86_64-verified/bzImage
```

The probes exercise passing a list across translation units, independent
copies, indirect calls, mixed integer and SSE structs, register exhaustion,
named stack arguments, and aligned stack access for `__int128` and
`long double`. The vector probes check 8-byte and 16-byte arguments in
registers and on the stack. Complex arguments check the case where a
pair spills together and the next scalar still fits in an XMM register.
Use `--cross-gcc x86_64-linux-gnu-gcc` with `--kernel` to use GCC for the
other side of each call.

The AArch64 counterpart is
`python3 scripts/aarch64_linux_abi_oracle.py --rnqcc target/debug/rnqcc`.
It uses Clang, LLD and QEMU without a Linux kernel. The probes include
variadic complex numbers passed in separate SIMD registers and the case
where only one SIMD register remains.
