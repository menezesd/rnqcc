# Compatibility roadmap

The following work is ordered by its value for compiling a complete Linux
system. Passing a compile-only probe is distinct from linking and running a
binary. Each milestone should have a reproducible end-to-end test.

| Milestone | Current evidence | Next acceptance test |
| --- | --- | --- |
| Native x86-64 variadic ABI | Mixed Clang/rnqcc callers and receivers passed on macOS and as Linux PID 1 under QEMU, with optimization both enabled and disabled. | Confirm the GCC CI run and extend coverage to vector arguments. |
| Direct kernel Kbuild | Linux 6.6.1 ARM64 built from clean sources with `CC=rnqcc` and passed QEMU device tests. | Validate additional configurations and the x86 boot path. |
| musl libc | musl 1.2.5 static libc and startup objects linked into BusyBox 1.36.1. | Run libc-test, then validate shared libc and dynamic loading. |
| x86 32-bit and 16-bit | Direct ELF for integer leaf functions passed mixed Clang calls in emulation. | Support pointers, data, calls and inline assembly for the 20 Linux setup C objects. |
| Native ELF writer | Relocatable x86 and RV64 objects linked with LLD. | Support code and data relocations and the regular compiler pipeline. |
| RISC-V 64 | RV64IM integer functions passed emulated execution including stack arguments. | Extend to non-leaf functions, freestanding QEMU, then Linux. |
| SIMD and register allocation | Optimized AArch64 integer vector operations use NEON. Array addresses can stay in registers for indexed loads. | Cover vector calling conventions and benchmark larger workloads. |
| DWARF | Direct ELF supports DWARF 4 function lines, parameters and local stack locations. | Add statement positions, prologue-aware locations and debugger tests. |

Further compatibility targets include U-Boot, Doom or Quake, systemd, Mesa
and the GCC C frontend. These projects have separate build and runtime goals.

## ARM64 Linux in QEMU

The [nightly workflow](../.github/workflows/linux-nightly.yml) lists Ubuntu
dependencies and exact download URLs and SHA-256 sums. Use fresh, trusted,
unpacked source directories named `linux-6.6.1`, `musl-1.2.5`,
`compiler-rt-19.1.7.src` and `busybox-1.36.1` in `target/distro`. Builds modify these trees in place.
Use paths without spaces. Start fresh when changing compiler versions since
make may reuse objects. Existing configurations are preserved.

```sh
cargo build --locked --release
export PATH="/usr/lib/llvm-19/bin:$PATH"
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
six compiler-rt files for binary128 operations and the AArch64 floating-point
environment. The guest link needs no libgcc. The driver implements selected
build flags.
The kernel configuration uses `CONFIG_INIT_STACK_NONE`.

The automated boot checks binary128 arithmetic, writes an ext4 file and reads it after remount, exercises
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

## Direct ELF experiments

Use a header-free source with signed int leaf functions. The experimental
path emits machine code directly. It supports integer arithmetic, branches,
loops and local variables. It rejects unsupported operations such as calls
and pointer dereferences. Normal builds still use the external assembler.

```sh
echo 'int twice(int a) { return a * 2; }' > target/twice.c
target/release/rnqcc --experimental-elf=riscv64 -g target/twice.c -o target/twice.o
llvm-dwarfdump --verify target/twice.o
python3 -m venv target/emulator
target/emulator/bin/pip install unicorn==2.1.4 pyelftools==0.33
target/emulator/bin/python scripts/native_elf_smoke.py --cc clang
```

The test links each object to a Clang caller and checks linked function
lines and results in Unicorn. The four modes are `i386-16` (32-bit operations
in a 16-bit segment, three register arguments), `i386` (cdecl), `x86_64`
(System V) and `riscv64` (RV64IM, LP64). Use LLVM with both x86 and RISC-V
targets. On macOS use `--cc /usr/bin/clang` for the host reference and
`--clang` for a cross-capable LLVM Clang.

## Performance and differential tests

Run `python3 scripts/codegen_bench.py` after a release build. On Apple
Silicon the default loop benchmark returned 369858049 with every compiler.
Median process CPU times were 11.20 ms for rnqcc default, 13.47 ms with
`--optimize`, 10.93 ms for GCC 15 -O2 and 11.12 ms for Clang -O2. Executable
sizes were 33544 bytes for both rnqcc variants, 33512 for GCC and 33688 for
Clang. The optimized loop used 21 instructions with no stack references.
This single scalar benchmark shows a slowdown with optimization enabled.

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
`long double`. Vector arguments and the upper 64 bits of XMM save slots
remain outside this coverage.
