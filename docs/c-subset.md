# rnqcc C subset

`rnqcc` is a small C compiler, not a complete hosted C implementation. This file
tracks the implemented language and ABI surface so tests and backend work have a
single target.

## Supported

- integer scalars and decimal/hex/octal/GNU binary integer literals: `char`, `short`,
  `int`, `long`, signed and unsigned variants; `long long` suffixes are
  accepted as aliases for the 64-bit `long` model; C23 digit separators are
  accepted between digits in integer and floating constants
- decimal and hexadecimal floating literals with distinct `float` and `double`
  types; hexadecimal `float` and `double` constants are rounded directly to
  their respective precisions
- `_Bool`, pointers, arrays, inferred first dimensions for initialized arrays,
  string literals with common C byte escapes, and pointer arithmetic
- variable-length arrays with any number of run-time dimensions, pointers to
  them, `[*]` and variably modified parameters, and run-time `sizeof`; each bound
  is evaluated once, where the type is declared; storage is reclaimed after
  its scope ends, at the latest when the function declares its next array
  (AArch64 keeps it until return in a function that also calls `alloca`)
- ordinary, wide, UTF-8, UTF-16, and UTF-32 character literals, including
  target-specific wide-character signedness and typed UTF character constants
- `_Alignas` / `alignas` on objects and struct members; `_Alignof` / `alignof`
  and GNU `__alignof__` for type names and expressions
- local variables, globals, static storage, and static local variables; static
  pointer initializers may reference named objects, arrays, functions, and
  string literals. Constant subscripts of ordinary and wide string literals
  can initialize static integers, including the terminating zero.
- `if`, `while`, `do`, `for`, `break`, `continue`, `goto`, labels, and `switch`
- C11 `_Generic` selections resolved by the frontend for ordinary scalar,
  pointer, array-decayed, function-decayed, and aggregate expression types;
  Clang-style controlling type operands such as `_Generic(int, ...)` are also
  accepted, and a selected function designator can be called directly
  (`_Generic(x, double: f, default: g)(x)`)
- structs and unions, including copies, member access, nested aggregates,
  anonymous aggregate members, aggregate definitions with declarators, and
  aggregate arguments/returns; trailing flexible array members are supported in
  struct layout
- C99 compound literals for automatic objects and static aggregate/scalar
  initializers; array compound literals (including unsized `(int[]){...}`)
  initialize static pointers with the address of their own static storage.
  Static initializers may use a pointer compound literal or its address.
- Clang's `__builtin___CFStringMakeConstantString` (CoreFoundation `CFSTR()`),
  in expressions and static initializers
- integer bit-fields that fit within their declared storage unit, including
  signed reads/writes, zero-width alignment fields, and host-checked mixed
  storage-unit layout cases
- function prototypes, direct calls, indirect calls, function designator decay, and
  direct calls to variadic prototypes
- `double` arithmetic, comparisons, conversions, arrays, arguments, and returns
- preprocessing through either the configured external C driver or the
  self-contained `--internal-cpp` preprocessor for local fixtures, including
  C23 `#embed` and `__has_embed` with `limit`, `prefix`, `suffix`, and
  `if_empty` parameters
- assembly and linking through the configured external C driver, including
  mixed source/object/static-library/shared-library link lines

## Target Backends

- `x86_64-linux`
- `x86_64-macos`
- `aarch64-linux`
- `aarch64-macos`

Cross-target assembly output is supported with `-S`. Object and executable output
goes through the host C compiler driver, so the target must match the host OS for
assembly/linking.

## Accepted With Simplifications

- `float` has distinct 4-byte layout and single-precision arithmetic/conversion
  lowering. `long double` uses x87 extended precision on x86, binary64 on
  AArch64 macOS and binary128 on AArch64 Linux and RISC-V. Its literals
  are parsed at target precision. The `_Float*` names are compatibility aliases.
- `_Atomic(...)`, `_Atomic` qualifiers, and `static_assert` / `_Static_assert`
  are accepted for hosted-header compatibility. `_Thread_local`/`__thread`
  storage is tracked distinctly and lowers to ELF local-exec TLS sections and
  access sequences on Linux targets, and to Mach-O TLV sections/descriptors and
  access sequences on Darwin targets.
- Common GNU/Clang compatibility constructs are accepted where they can be
  folded or ignored safely: `__builtin_expect`, `__builtin_choose_expr` with
  integer constant conditions, `__builtin_types_compatible_p` for scalar,
  struct/union, pointer, function, and fixed/unsized array type names,
  `__builtin_offsetof` for struct/union member designators,
  `__builtin_unreachable`, `__builtin_trap`, `__attribute__`, `__declspec`,
  simple `asm(...)` symbol annotations, and C++-style `[[...]]` attributes.
- GNU basic and extended inline assembly is supported on both backends:
  numbered and `[named]` outputs and inputs, `=`/`+`/`&` modifiers, `r`/`g`
  registers, fixed x86-64 `a`/`b`/`c`/`d`/`S`/`D` registers, FP/SIMD `w`
  (AArch64) and `x` (x86-64) registers (integers in them move bit-for-bit),
  memory (`m`, AArch64 `Q`), x86-64 addresses (`p`), immediates (`i`, `n`, ...), matching (`"0"`)
  constraints, register clobbers (callee-saved ones are saved around the
  template), and template modifiers such as `%w0`, `%x1`, `%k0`, `%b0`, `%h0`, `%c0`,
  `%[name]`, `%=`, and `{att|intel}` alternatives. The optimizer treats an asm
  statement like a call. `asm goto` supports numbered and named destinations
  (`%l0`, `%l[label]`) and commits outputs on both branches and fallthrough.
  Lowering uses one extra integer register to distinguish exits. General
  register inputs preserve the bits of `float` and `double` values.
  Most x87 stack constraints (`t`, `u`, `f`) are rejected. A few x87 idioms
  keep their C lowering.
- GNU packed enums select the smallest supported integer width that covers
  their enumerators. Explicit fixed underlying types take precedence.
- GNU statement expressions of the form `({ ... expr; })` can return a scalar
  or an aggregate. Without a final expression statement the type is `void`.
  A block-local `__label__` can shadow a label in an enclosing block. Repeated
  macro expansions get independent labels, including inside statement expressions.
- In a hosted translation unit, an undeclared call to `malloc`, `calloc`,
  `realloc`, `memchr`, `memcpy`, `memmove` or `memset` uses the library
  signature. This avoids truncating pointers in old C sources. A visible
  declaration takes precedence. Use `-ffreestanding` or `-fno-builtin` to
  suppress this inference. Currently a named `-fno-builtin-...` flag also
  suppresses it for all seven functions. Include the appropriate header in
  new code.
- `__builtin_frame_address` and `__builtin_return_address` take a constant
  depth from 0 through 255. For nonzero depths the caller chain must exist
  and keep its frame links. Compile the whole chain with
  `-fno-omit-frame-pointer -fno-optimize-sibling-calls` and prevent inlining
  of frames you inspect. Reading past the end of the chain can fault.
- `_Noreturn`, C23/C++-style `[[noreturn]]`, GNU
  `__attribute__((noreturn))`, and MSVC `__declspec(noreturn)` are tracked on
  direct function declarations for missing-return and unreachable-statement
  analysis.
- GNU `__attribute__((cleanup(fn)))` runs `fn(&var)` when the variable's block
  ends normally or is left through `return`, `break`, or `continue`; leaving a
  scope with `goto` does not run cleanups.
- GNU `__attribute__((constructor))` / `__attribute__((destructor))` register
  functions in the init/fini sections (Mach-O destructors register through
  `atexit`); priorities are ignored.
- GNU `__attribute__((weak))` makes a function, object, or alias weak.
  `__attribute__((used))` keeps an otherwise unreferenced symbol, including
  under the macOS linker's `-dead_strip`.
- GNU `__attribute__((aligned(n)))` and MSVC `__declspec(align(n))` alignment
  annotations are honored for object declarations and struct/union members when
  `n` is an integer constant expression. GNU function alignment is also
  honored on prototypes and definitions, using the strongest declared alignment.
- GNU `__attribute__((packed))` / `__attribute__((__packed__))` is honored on
  whole struct/union definitions and individual members for layout, including
  dense member placement, aggregate alignment 1, non-recursive nested struct
  layout, and zero-width bit-field alignment barriers. GNU
  `__attribute__((aligned(n)))` on whole struct/union definitions raises the
  aggregate alignment and size padding, including in combination with `packed`.
- Additional GNU builtin compatibility includes `__builtin_constant_p`,
  `__builtin_expect_with_probability`, `__builtin_assume_aligned`,
  `__builtin_prefetch`, `__builtin_bswap16`, `__builtin_bswap32`,
  `__builtin_bswap64`, bit operation helpers including `__builtin_ffs`,
  `__builtin_clz`, `__builtin_ctz`, `__builtin_clrsb`, `__builtin_popcount`,
  and `__builtin_parity` with `l`/`ll` suffix variants, common checked
  arithmetic helpers including `__builtin_add_overflow`,
  `__builtin_sub_overflow`, `__builtin_mul_overflow`, and
  `__builtin_mul_overflow_p`, their typed signed and unsigned add, subtract,
  and multiply forms, floating classification and infinity helpers
  including `__builtin_classify_type`, `__builtin_signbit`, `__builtin_inf`,
  `__builtin_huge_val`, and `__builtin_isinf` families, the current rounding
  mode helper `__builtin_flt_rounds`, address helpers such
  as `__builtin_return_address`, `__builtin_frame_address`, and
  `__builtin_extract_return_addr`, and direct stdarg helpers including
  `__builtin_va_start`, `__builtin_va_end`, `__builtin_va_copy`, `__va_copy`,
  and `__builtin_va_arg`, GNU variadic forwarding helpers including
  `__builtin_apply`, `__builtin_apply_args`, and `__builtin_va_arg_pack`,
  vector helpers including `__builtin_convertvector` and `__builtin_shuffle`,
  libc-style control/allocation helpers including
  `__builtin_abort`, `__builtin_exit`, `__builtin_printf`,
  `__builtin_sprintf`, `__builtin_snprintf`, `__builtin_puts`,
  `__builtin_alloca` (on x86-64 a run-time size is served from the heap and
  freed when the function returns, since frames are addressed from a fixed
  stack pointer; memory abandoned by `longjmp` is not reclaimed),
  `__builtin_malloc`, `__builtin_calloc`, `__builtin_realloc`, `__builtin_free`,
  and standard absolute-value helpers, floating math aliases including
  `__builtin_fabs`, `__builtin_fabsl`, `__builtin_copysignl`, `__builtin_pow`,
  and complex conjugate families,
  `__builtin_object_size`, `__builtin_dynamic_object_size`, and libc-style
  aliases such as `__builtin_memcpy`, `__builtin_memmove`,
  `__builtin_memset`, `__builtin_memcmp`, `__builtin_strlen`, and
  `__builtin_strcmp`, plus common standard lookup helpers such as
  `__builtin_memchr`, `__builtin_strchr`, and `__builtin_strstr`.
  Common fortified libc builtins such as
  `__builtin___memcpy_chk`, `__builtin___memset_chk`, and string `_chk`
  variants lower to the corresponding libc operation. The Darwin
  `__builtin___strlcpy_chk` and `__builtin___strlcat_chk` forms call their
  checked runtime functions, retaining the destination-size check.
- GNU `typeof` / `__typeof__` and C23-style `typeof_unqual` /
  `__typeof_unqual__` are accepted for type-name and expression operands; rnqcc
  does not model C qualifiers, so the unqualified form shares the same internal
  representation as `typeof`.
- C23 `constexpr` objects are treated as const; integer-typed ones with constant
  initializers also act as integer constant expressions (array bounds,
  `static_assert`). `bool` is accepted as `_Bool` unless a typedef or object
  named `bool` is visible.
- C23 `nullptr` and the Clang/GNU-compatible `__nullptr` spelling are accepted
  as null pointer constants when not shadowed by a visible object.
- C23 `_BitInt(N)` is accepted only for widths that map exactly to existing
  storage and lowering paths: signed/unsigned 32, 64, and 128 bits. Other
  widths, duplicate `_BitInt` specifiers, and combinations with another
  arithmetic type specifier are rejected instead of being approximated with a
  wider standard integer type.
- Common `__atomic_*_fetch`, `__atomic_fetch_*`, `__sync_*_and_fetch`,
  `__sync_fetch_and_*`, `__atomic_load_n`, `__atomic_store_n`,
  `__atomic_exchange_n`,
  `__atomic_compare_exchange_n`, `__sync_bool_compare_and_swap`, and
  `__sync_val_compare_and_swap` builtins have backend ordering support for
  scalar objects: load/store forms lower to ordinary accesses preceded by a
  full memory fence, while integer fetch read-modify-write forms, including
  GCC's `nand` variants, lower to
  locked x86-64 instructions or AArch64 acquire/release exclusive loops and
  preserve the requested old-value vs new-value result convention.
  Integer and pointer exchange lowers to x86-64 `xchg` or an AArch64
  acquire/release exclusive loop; compare-exchange updates `*expected` on
  failure, and legacy sync compare-and-swap supports both bool and old-value
  return forms. The pointer-based generic `__atomic_load`, `__atomic_store`,
  `__atomic_exchange`, and `__atomic_compare_exchange` forms support scalar
  objects up to eight bytes; exchange and compare-exchange require integer or
  pointer objects.
  `__atomic_thread_fence`, `__atomic_signal_fence`, and `__sync_synchronize`
  emit full backend memory fences.
- C99 `_Complex` and GNU `__complex__` values store the real component
  followed by the imaginary component. On SysV x86-64 a complex float fits
  in one XMM register and a complex double uses two. Complex long double
  arguments use memory and results use a pair of x87 registers. AArch64
  treats floating complex values like a homogeneous two-member aggregate.
  On binary128 targets compiler-rt can use `__builtin_fabsf128` and
  `__builtin_copysignf128` for long double operations.
- On x86-64 Linux and macOS, `__builtin_va_list` and `__gnuc_va_list` use
  the SysV array of one 24-byte record. Unnamed XMM arguments have 16-byte
  save slots. AArch64 Linux uses a 32-byte record. A complex argument takes
  two SIMD registers if available, otherwise the entire value goes on the
  stack. AArch64 macOS and RISC-V use an 8-byte cursor. Both i386 modes use
  a 4-byte cursor. The internal `stdarg.h` uses `__builtin_va_copy` for both
  `va_copy` and `__va_copy`, including on array-based ABIs.
- The internal preprocessor handles local and `-I` includes,
  object/function/variadic macros, stringification, token pasting,
  `__FILE__`, `__LINE__`, stateful/source builtins, common predefined ABI macros,
  `#undef`, conditional directives including `#elifdef`/`#elifndef`,
  `defined`, `__has_include`, `__is_identifier`, `__has_attribute` /
  `__has_warning` probes for
  common GNU/Clang compatibility attributes and warnings, including supported
  type/codegen attributes such as `alias`, `mode`, `vector_size`,
  `transparent_union`, `no_instrument_function`, `scalar_storage_order`,
  `weak`, `used`, and `gnu_inline`,
  common no-op compatibility attributes such as `section`, `alloc_size`, `alloc_align`, `format_arg`, and `unavailable`,
  accepted double-underscore aliases such as `align`, `__align__`, and
  `__deprecated__`,
  standard C attribute probes such as `__has_c_attribute(nodiscard)`,
  `__has_c_attribute(maybe_unused)`, `__has_c_attribute(reproducible)`, and
  `__has_c_attribute(unsequenced)`, scoped C attribute probes such as
  `__has_c_attribute(gnu::unused)`, `__has_c_attribute(__gnu__::__unused__)`,
  `__has_c_attribute(__gcc__::__unused__)`,
  `__has_c_attribute(gcc::unused)`, `__has_c_attribute(clang::fallthrough)`,
  and `__has_c_attribute(__clang__::__fallthrough__)`,
  declspec probes such as `__has_declspec_attribute(align)` and
  `__has_declspec_attribute(deprecated)`,
  accepted warning probes such as `-Wextra` and `-Wpedantic`,
  `__has_feature(c_variadic_macros)` for variadic macros,
  `__has_feature(c_generic_selections)` for `_Generic`,
  `__has_extension(c_generic_selection_with_controlling_type)` for controlling
  type operands, `__has_feature(c_bitint)` for supported `_BitInt` widths,
  attribute-message feature probes such as
  `__has_feature(attribute_deprecated_with_message)`, and
  `__has_feature(nullability)` for no-op nullability annotations, with
  double-underscore aliases accepted for feature and declspec probe names;
  `__is_identifier` rejects parser-reserved extension type names,
  richer integer `#if` expressions, comments,
  continued lines, `#line`, GCC line markers, `#error`, `#warning`, ignored
  pragmas, `#pragma once`, and common `#pragma pack` push/pop alignments
  for subsequent struct/union definitions. Angle includes search user include paths,
  include-related environment variables, and common system include directories;
  macro-expanded includes, `#include_next`, virtual compatibility headers
  including `alloca.h`, `assert.h`, `arpa/inet.h`, `ctype.h`, `dirent.h`, `dlfcn.h`,
  `errno.h`, `fcntl.h`, `fnmatch.h`, `getopt.h`, `glob.h`, `grp.h`, `ifaddrs.h`,
  `iso646.h`, `libgen.h`, `limits.h`, `linux/limits.h`, `locale.h`, `malloc.h`, `math.h`, `memory.h`, `net/if.h`, `netdb.h`, `netinet/in.h`,
  `netinet/ip.h`, `netinet/tcp.h`, `netinet/udp.h`, `paths.h`, `poll.h`, `pthread.h`, `pwd.h`, `regex.h`, `resolv.h`, `setjmp.h`, `signal.h`,
  `stdalign.h`, `stdatomic.h`, `stdckdint.h`,
  `stdnoreturn.h`, `stdio.h`, `stdlib.h`, `string.h`, `strings.h`,
  `sysexits.h`, `sys/errno.h`, `sys/file.h`, `sys/ioctl.h`, `sys/mman.h`, `sys/param.h`, `sys/poll.h`, `sys/resource.h`, `sys/select.h`,
  `sys/socket.h`, `sys/stat.h`, `sys/sysmacros.h`, `sys/time.h`, `sys/types.h`, `sys/uio.h`,
  `sys/un.h`, `sys/utsname.h`, `sys/wait.h`, `syslog.h`, `termios.h`, `time.h`, `unistd.h`, `utime.h`,
  `wchar.h`, `wctype.h`, and common C library typedef/macro headers, `-D`, `-U`,
  `-iquote`, `-isystem`,
  `-idirafter`, and `-nostdinc` are supported.

## SIMD

- GNU vector types of 8 and 16 bytes, and of 32 bytes with AVX, are held in
  vector registers. Operators on them use vector instructions where the
  processor has them and otherwise work lane by lane.
- `<arm_neon.h>` has the NEON intrinsics for 8 to 64-bit integers, polynomials,
  `float` and `double`, and the AES, SHA, dot product and polynomial
  multiplication ones. `<immintrin.h>` and the headers it stands for cover SSE
  to AVX2, FMA, F16C, AES, PCLMULQDQ, BMI and POPCNT. Each intrinsic becomes the
  instruction it is named after.
- `-msse*`, `-mavx`, `-mavx2`, `-mfma`, `-mbmi*`, `-mpopcnt`, `-mlzcnt`, their
  `-mno-` forms and `-march=` define the feature macros that projects test. The
  default is SSE2 on Linux and SSE4.1 on macOS. They do not make rnqcc use newer
  instructions on its own. On AArch64, `-march=armv8.x-a+crypto` and similar do
  the same.
- The headers come from `scripts/gen_arm_neon.py` and
  `scripts/gen_x86_intrinsics.py`. With `--test DIR N`, these write programs
  that call every intrinsic, to compare rnqcc with another compiler.
- `<arm_acle.h>` provides the CRC32, bit-counting, byte-reversal, rotation,
  hint and barrier intrinsics as inline assembly.

## Unsupported Or Incomplete

- Full source spans are not carried through every diagnostic yet.
- The internal preprocessor intentionally does not exactly mirror every hosted
  compiler predefined macro, compiler-specific header directive, or macro
  expansion corner case yet. It does not claim to be Clang (`__clang__` and
  `__BLOCKS__` stay undefined), so Darwin headers take their GCC paths.
  `scripts/cpp_parity.py` replays logged compile commands through both
  preprocessors and reports the first token difference; `--external-as-gnu`
  and `--ignore-attributes` filter out compiler-identity and availability
  noise.
- SVE, AVX-512 and MMX have no intrinsics, and their feature macros stay
  undefined. Half-precision NEON types are missing.
- Functions with target attributes such as `target("avx2")` may use the
  intrinsics they name, but arguments and results wider than 16 bytes travel in
  memory rather than in `ymm` registers, and AArch64 passes structures of
  vectors in memory. Such functions cannot be called across a boundary with
  code from another compiler.
- Full arbitrary-width `_BitInt(N)` needs a real bit-precise integer type in the
  rich type representation, usual arithmetic conversions that preserve precision
  and signedness, constant folding with unsigned modulo behavior at result
  widths, cast/assignment truncation and sign extension, TACKY value metadata,
  static initializer handling, and backend lowering for non-native widths.
- AArch64 code generation register-allocates integer and pointer values, of any
  width up to 64 bits, in x0-x6 and `float`/`double` values in SIMD registers.
  A register holding a byte or halfword always has the value zero-extended, as
  `ldrb` and `ldrh` leave it. Scalar leaf functions can also use x7, x12 and
  x13 when their instructions leave these registers free. Optimized functions
  can keep values live across calls in x19-x28 and d8-d15. Wide-integer and
  unsplit aggregate values stay in stack slots. `RNQCC_AARCH64_REGALLOC=0`
  disables allocation and `=temps` restricts it to compiler temporaries.

## Optimization coverage

At `-O0`, literal branches and short-circuit expressions can still remove
unreachable calls from the object file. For example, `next() && 0 && missing()`
evaluates `next()` and needs no definition of `missing`. A label reachable
by another path keeps its code. For a plain nonvolatile integer `x`,
`__builtin_constant_p` recognizes results such as `x * 0` and `x && 0`.

Runtime constant folding of `float` and `double` arithmetic keeps inexact
operations and operations that raise floating-point exceptions for execution
on the target. This lets programs observe the corresponding exception flags.
Static initializers are evaluated separately.

With `--optimize`, integer comparisons on direct branches refine the ranges
of local `int` and `unsigned int` values. Control-flow joins combine ranges.
Back edges discard incoming facts. The pass skips nonlocal jumps, inline
assembly and computed gotos. Loop optimizations can move invariant unsigned
products into a preheader and replace a constant multiple of an unsigned
induction variable with repeated addition in single-latch loops. In small
loops, integer and address arithmetic that cannot trap also moves out of
conditional blocks.

- A function that returns the result of calling itself becomes a loop, unless
  it takes the address of a local, which each activation must own. Calls to
  other functions in tail position remain calls.
- Local structures whose address is never needed are split into one variable
  per member, provided that every access agrees on the members. Functions that
  call `setjmp` keep theirs in memory.
- Small `static` functions are inlined, including ones that load from memory or
  that take and return structures in registers.
- `&&`, `||` and `!` in conditions branch directly instead of computing 0 or 1.
- Simple loops test their condition at the bottom.
- On AArch64 a branch around one register move or increment becomes `csel` or
  `csinc`.

## Real Project Compatibility Work

The checked-in `scripts/real_project_smoke.sh` runner is the compatibility
ratchet for project-shaped builds. It covers separate compilation, `-MMD -MP`
dependency files, existing object/static-library inputs, nested response files,
and paths containing spaces. New failures from real C projects should be reduced
into fixtures under `tests/fixtures/smoke` or configure-style probes under
`tests/fixtures/real_project` before broadening the compiler.
`scripts/layout_oracle.py` additionally compares selected aggregate layout
checks against the host C compiler so packing/alignment changes are
regression-tested against the platform ABI.
`scripts/real_project_corpus.py` compiles a manifest of representative
translation units with `--internal-cpp` and supports expected-failure entries so
external project reductions can be tracked as a compatibility ratchet.
`scripts/gcc_torture_smoke.py` exercises deterministic GCC C torture slices.
Known failures and skips are tracked separately in
`tests/fixtures/gcc_torture_expected_failures.txt` and
`tests/fixtures/gcc_torture_expected_skips.txt`; both fixtures should shrink as
the compiler and internal preprocessor improve.

The runner targets x86-64 for the fixed-register `asmgoto-3.c` and
`asmgoto-4.c` tests. For `920520-1.c` and `920521-1.c`, it stops after
assembly generation to match GCC's `dg-do compile` directive. Those tests
intentionally use templates that are invalid assembler instructions.
