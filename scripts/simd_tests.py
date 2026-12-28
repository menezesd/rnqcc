"""C programs that call vector intrinsics on fixed data and print the results.

gen_arm_neon.py and gen_x86_intrinsics.py use this to compare rnqcc's headers
with those of another compiler.
"""
import re

PRELUDE = r"""
#include <stdio.h>
#include <string.h>
#include <stdint.h>
static uint64_t seed = 88172645463325252ull;
static uint64_t next(void) { seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17; return seed; }
/* Mixes small, extreme, and arbitrary lanes. */
static void fill(void *p, int size, int kind) {
    unsigned char *c = p;
    for (int i = 0; i < size; i += kind & 15) {
        union { uint64_t u; float f; double d; unsigned char b[8]; } x;
        uint64_t r = next();
        x.u = r;
        if (kind == 0x14) { x.f = (float)((int)(r % 4001) - 2000) / (float)(1 << (r >> 60)); }
        else if (kind == 0x18) { x.d = (double)((int)(r % 4001) - 2000) / (double)(1 << (r >> 60)); }
        else if (r >> 62 == 0) x.u = (r & 31) - 16;
        else if (r >> 62 == 1) memset(&x, r & 1 ? 255 : 0, 8), x.b[(kind & 15) - 1] ^= r & 2 ? 128 : 0;
        memcpy(c + i, &x, kind & 15);
    }
}
static void show(const char *name, const void *p, int size, int kind) {
    const unsigned char *c = p;
    printf("%s", name);
    for (int i = 0; i < size; i += kind & 15) {
        float f; double d;
        if (kind == 0x14) { memcpy(&f, c + i, 4); if (f != f) printf(" nan"); else printf(" %a", f); }
        else if (kind == 0x18) { memcpy(&d, c + i, 8); if (d != d) printf(" nan"); else printf(" %a", d); }
        else { putchar(' '); for (int j = 0; j < (kind & 15); j++) printf("%02x", c[i + j]); }
    }
    putchar('\n');
}
"""


def kind_of(ctype):
    if re.search(r"float64|\bdouble|__m\d+d", ctype):
        return 0x18
    if re.search(r"float|__m\d+$|__m\d+ ", ctype + " ") and not re.search(r"__m\d+i", ctype):
        return 0x14
    bits = re.search(r"(?:int|poly)(8|16|32|64|128)", ctype)
    if bits:
        return min(int(bits.group(1)) // 8, 8)
    return {"char": 1, "short": 2, "int": 4, "unsigned": 4}.get(ctype.split()[-1].strip("* "), 1 if "__m" in ctype or "void" in ctype else 8)


def call(signature, choice):
    name, result, params, ranges = signature
    before, args, after = [], [], []
    for index, param in enumerate(params):
        if ranges.get(index) == "variable":
            before.append(f"volatile int a{index} = {choice * 9};")
            args.append(f"a{index}")
        elif index in ranges:
            low, high = ranges[index]
            values = sorted({low, high, (low + high) // 2, low + (choice * 7 + index) % (high - low + 1)})
            args.append(str(values[choice % len(values)]))
        elif param.endswith("*"):
            before.append(f"_Alignas(64) unsigned char p{index}[256]; fill(p{index}, 256, {kind_of(param)});")
            args.append(f"({param})p{index}")
            if not param.startswith("const"):
                after.append(f'show("{name}*", p{index}, 256, {kind_of(param)});')
        else:
            before.append(f"{param} a{index}; fill(&a{index}, sizeof a{index}, {kind_of(param)});")
            args.append(f"a{index}")
    expression = f"{name}({', '.join(args)})"
    if result == "void":
        body = f"{expression};"
    else:
        body = f'{result} r = {expression}; show("{name}", &r, sizeof r, {kind_of(result)});'
    return f"{{ {' '.join(before)} {body} {' '.join(after)} }}"


def write(directory, count, header, signatures, skip=()):
    directory.mkdir(parents=True, exist_ok=True)
    chosen = [s for s in signatures if s[0] not in skip]
    for part in range(count):
        functions, calls = [], []
        for number, signature in enumerate(chosen[part::count]):
            tests = "\n    ".join(f"for (int i = 0; i < 3; i++) {call(signature, choice)}"
                                  for choice in range(5 if signature[3] else 2))
            functions.append(f"static void t{number}(void) {{\n    {tests}\n}}")
            calls.append(f"t{number}();")
        text = f"#include <{header}>\n{PRELUDE}\n" + "\n".join(functions)
        text += "\nint main(void) { " + " ".join(calls) + " return 0; }\n"
        (directory / f"t{part}.c").write_text(text)
