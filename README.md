# rnqcc

A not-quite-C compiler targeting x86-64 and AArch64 assembly.

See the [compatibility roadmap](docs/roadmap.md) for the ARM64 Linux,
musl and BusyBox build, the QEMU shell, and experimental direct ELF output.
The [libc-test instructions](docs/roadmap.md#static-and-shared-libc-test)
cover static and shared musl programs and comparison with Clang. The
[direct ELF checks](docs/roadmap.md#direct-elf-experiments) also exercise
scalar floating point and mixed calls on five Linux targets.

## Targets

Supported backend targets:

- `x86_64-macos` (`osx`, `macos`, and `x86_64-apple-darwin` are accepted aliases)
- `x86_64-linux` (`linux` and `x86_64-unknown-linux-gnu` are accepted aliases)
- `aarch64-macos` (`arm64-macos` and `aarch64-apple-darwin` are accepted aliases)
- `aarch64-linux` (`arm64-linux` and `aarch64-unknown-linux-gnu` are accepted aliases)

The frontend and TACKY IR are target-independent. Target-specific lowering and
emission live under `src/backend/x86_64` and `src/backend/aarch64`.

Cross-target assembly output is supported with `-S`. Object files and executables are
assembled/linked through the host C compiler driver, so they must target the host OS.
The driver accepts C, preprocessed C, assembly, object, static-library, and
shared-library inputs, so simple build-system link lines can mix rnqcc-compiled
sources with existing `.o`, `.a`, `.so`, and `.dylib` artifacts.

## Support Matrix

| Area | x86_64 SysV/macOS | AArch64 Linux/macOS |
| --- | --- | --- |
| `int`, `long`, signed/unsigned chars | yes | yes |
| pointers, arrays, pointer arithmetic | yes | yes |
| globals, statics, string literals | yes | yes |
| `float`/`double` arithmetic/comparison/conversion | yes | yes |
| `long double` ABI storage/calls | x87 extended | binary128 on Linux, `double` width on macOS |
| direct calls and indirect calls | yes | yes |
| stack arguments | yes | yes |
| struct copies and member access | yes | yes |
| small aggregate args/returns | yes | yes |
| large aggregate arguments/hidden returns | stack args | indirect args |
| GNU extended inline asm | yes | yes |
| cross-target assembly with `-S` | yes | yes |
| object/executable output | host target only | host target only |

Known simplifications:

- `long double` constants use the target precision. The separate `_Float*`
  names are compatibility aliases. See the [C subset](docs/c-subset.md)
  for the supported floating-point and variadic calling conventions.
- The external C driver handles preprocessing, assembly, and linking.
- Direct calls to variadic prototypes and indirect calls through variadic
  function pointers are supported.
- AArch64 code generation allocates integer, pointer, `float` and `double`
  values to registers. With optimization, values live across calls can use the
  callee-saved registers x19-x28 and d8-d15. 128-bit values, `long double` and
  aggregates that cannot be split into members stay in stack slots. Set
  `RNQCC_AARCH64_REGALLOC=0` to keep every value in memory, or `temps` to
  allocate compiler temporaries only.

## Usage

```sh
cargo run -- tests/return_42.c
cargo run -- -E tests/return_42.c
cargo run -- /tmp/return_42.i
cargo run -- -S tests/return_42.c
cargo run -- -c tests/return_42.c
cargo run -- -o /tmp/return_42 tests/return_42.c
cargo run -- --target x86_64-macos tests/return_42.c
cargo run -- --cc clang tests/return_42.c
cargo run -- --print-targets
```

Useful development flags:

```sh
cargo run -- --stage lex tests/return_42.c
cargo run -- --stage parse tests/return_42.c
cargo run -- --stage tacky tests/return_42.c
cargo run -- --stage codegen tests/return_42.c
cargo run -- --keep-temps tests/return_42.c
```

`rnqcc` uses `gcc` as the external compiler driver by default for preprocessing,
assembly, and linking. Override it with `--cc` or the `CC` environment variable.
Inputs may be `.c`, `.h`, already-preprocessed `.i`, assembly `.s`/`.S`, object
`.o`/`.obj`, static library `.a`, or shared library `.so`/`.dylib` files.

For Make-style builds, `rnqcc` accepts common compiler-driver spellings such as
`-I`, `-D`, `-U`, `-MMD`, `-MP`, `-MF`, `-MT`, `-std=...`, `-O2`, `-g`,
`-pthread`, `-L`, `-l`, `-Wl,...`, `-Xlinker`, `-Xassembler`, `-F`,
`-framework`, `--sysroot`, response files, and sanitizer/linker runtime flags.
Unsupported frontend options are generally forwarded to preprocessing when that
is the least surprising behavior.

## Tests

The smoke and corpus scripts require Python 3.10 or newer.

The shell runner expects the Writing a C Compiler test suite next to this repo by default:

```sh
./run_tests.sh
```

Override locations and tool paths with environment variables:

```sh
TESTDIR=/path/to/writing-a-c-compiler-tests/tests COMPILER=target/debug/rnqcc ./run_tests.sh
REF_CC=clang ./run_tests.sh
```

The local real-project smoke runner exercises multi-file builds, dependency
side effects, static-library linking, existing object/library inputs, and nested
response files:

```sh
sh scripts/real_project_smoke.sh
```

Additional deterministic smoke harnesses live under `scripts/`:

```sh
python3 scripts/fuzz_smoke.py --seed 31337 --cases 12 --target x86_64-linux
python3 scripts/fuzz_smoke.py --seed 4242 --cases 6 --target x86_64-linux --compare-runtime
python3 scripts/layout_oracle.py
python3 scripts/gcc_torture_smoke.py --mode compile --limit 100
```

With a local SQLite 3.38 or newer amalgamation (including `shell.c`), the
following builds it with both rnqcc and the host compiler, compares query
results, and checks that they can share an on-disk database:

```sh
python3 scripts/sqlite_oracle.py /path/to/sqlite-amalgamation
```

To compare the internal preprocessor with the external one on a real build,
log compile commands as JSON lines (`{"cwd": ..., "args": [...]}`, for example
from a wrapper used as `CC`) and replay them:

```sh
python3 scripts/cpp_parity.py --commands build-commands.jsonl --external-as-gnu --ignore-attributes
```

The Linux AArch64 ABI oracle runs freestanding programs under QEMU and checks
interoperability with Clang in both directions. It requires `clang`, `ld.lld`,
and `qemu-system-aarch64`; their paths can be supplied with command-line flags:

```sh
python3 scripts/aarch64_linux_abi_oracle.py
```

The GCC torture runner supports expected-failure and expected-skip fixtures
under `tests/fixtures/` so compiler frontiers are ratcheted instead of silently
drifting.

### Native code generation benchmark

Build with `cargo build --release --locked`. The first command times the
original integer loop. The second uses a common driver to compare four
workloads, including a scalar rnqcc build with vectorization disabled.

```sh
python3 scripts/codegen_bench.py --repeat 5 --rounds 25000
python3 scripts/codegen_bench.py --suite --scalar --repeat 5 --rounds 25000 --json target/suite.json
```

Use `--gcc PATH` to select GNU GCC and `--baseline PATH` to include an older
rnqcc binary. The script checks output against Clang and reports median build
and execution times (wall and CPU, including startup), executable size, and static
assembly counts for each measured function. Frame estimates include explicit
stack subtractions, pre-indexed Arm stack stores and x86-64 pushes.
Run on an idle machine for timing comparisons.

See the [sample measurements and project checks](docs/codegen-checks.md) for build options and limitations.
