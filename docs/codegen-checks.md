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
