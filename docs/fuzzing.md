# Fuzz Smoke Harness

`scripts/fuzz_smoke.py` is a deterministic, lightweight black-box harness for
rnqcc. It does not use external fuzzing tools and does not call compiler
internals. It generates small preprocessed C inputs from a seed, then invokes the
`rnqcc` command-line interface through the public stages:

- `--stage lex`
- `--stage parse`
- `--stage validate`
- `--stage tacky`
- `--stage codegen`
- `-S` assembly emission

Run it after building rnqcc:

```sh
cargo build --locked
python3 scripts/fuzz_smoke.py --seed 1234 --cases 16
```

Useful options:

```sh
python3 scripts/fuzz_smoke.py --seed 1234 --cases 1 --keep-successes
python3 scripts/fuzz_smoke.py --seed 1234 --cases 4 --target x86_64-linux
python3 scripts/fuzz_smoke.py --seed 1234 --cases 4 --target x86_64-linux --compare-runtime
python3 scripts/fuzz_smoke.py --seed 1234 --emit-only --work-dir /tmp/rnqcc-inputs
RNQCC=/path/to/rnqcc python3 scripts/fuzz_smoke.py --seed 1234
```

`--compare-runtime` builds each generated input with both rnqcc and the
reference C compiler, runs both executables, and compares what they print. Both
have to exit successfully. The programs compute with unsigned integers and use
signed operands only in comparisons, so no input depends on undefined behavior.
The nightly workflow does this on x86-64 and on ARM64 hosts. The reference
compiler defaults to `cc` and can be overridden with `--cc` or `CC`.
Runtime comparison is host-target only, so pass a runnable host target such as
`x86_64-linux` on Linux or the default target on the host.

`python3 scripts/preprocess_oracle.py` separately compares a deterministic
matrix of internal `#if` expressions against the host C preprocessor. Use
`--rnqcc` or `--cc` to select a different compiler executable.

`python3 scripts/wide_integer_oracle.py` compiles deterministic mixed signed
and unsigned 128-bit constant expressions and array initializers with rnqcc and
the host compiler, then compares their full-width results. It accepts `--rnqcc`,
`--cc`, and `--cases` to adjust the compilers and sample size.

`python3 scripts/hex_float_oracle.py` compares the bit patterns of generated
hexadecimal `float` and `double` literals, including rounding boundaries and
subnormals, against the host compiler. It accepts the same options.

`python3 scripts/static_float_oracle.py` compares static floating-point
arithmetic, conversions, and conditional expressions against the host compiler.
It also checks runtime conversions between floating point and 128-bit integers
and accepts `--rnqcc`, `--cc`, and `--cases`.

The wide-integer and static floating-point oracles share boundary values and
seeded cases for unary `+`, `-` and `~`. These check that unsigned bytes and
shorts promote to `int` and that unsigned 32-bit results wrap before widening.
`scripts/differential.py` also checks the high 32 bits of a widened unary
constant and uses its sign in a conditional on each Linux target.

On failure, the harness reports the seed, case number, source path, failed
command, and captured output. Re-run the same seed and case count to reproduce
the generated input.
