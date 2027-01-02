"""Defined C unary expressions shared by the integer and floating-point oracles."""

import random

WIDTHS = {"unsigned char": 8, "unsigned short": 16, "unsigned int": 32}


def unary(ty, value, op):
    # Narrow unsigned operands promote to signed int. Only unsigned int
    # wraps the result before the surrounding cast or comparison.
    mask = (1 << WIDTHS[ty]) - 1
    operand = value & mask
    result = {"-": -operand, "~": ~operand, "+": operand}[op]
    if ty == "unsigned int":
        result &= mask
    return f"{op}({ty}){value}U", result


def random_unary(rng):
    ty = rng.choice(list(WIDTHS))
    op = rng.choice(["-", "~", "+"])
    return unary(ty, rng.getrandbits(32), op)


def unary_constants(count):
    yield "-1U", 0xffffffff
    yield "~0U", 0xffffffff
    for ty, bits in WIDTHS.items():
        for value in (0, 1, 1 << (bits - 1), (1 << bits) - 1):
            for op in ("-", "~", "+"):
                yield unary(ty, value, op)

    rng = random.Random(15689)
    for _ in range(count):
        yield random_unary(rng)
