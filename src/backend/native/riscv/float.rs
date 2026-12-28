//! LP64D uses fa0/fa1 as scratch and return registers. LP64 uses a0/a1
//! with compiler-rt or libgcc for arithmetic. Both ABIs use pairs of
//! integer registers for binary128, with the low word first.
use super::*;

const F0: u32 = 10;
const F1: u32 = 11;

pub(super) fn reg(r: Register, ty: CType) -> u32 {
    if r == Register::B && ty == CType::LongDouble {
        F0 + 2
    } else {
        F0 + u32::from(r.fp_index())
    }
}

fn precision(ty: CType) -> u32 {
    u32::from(ty == CType::Double) << 25
}

pub(super) fn literal(c: &mut Code, r: Register, value: f64, ty: CType, soft: bool) {
    let rd = reg(r, ty);
    if ty == CType::LongDouble {
        let bits = LongDouble::from(value).quad_bits();
        constant(c, rd, bits as i64);
        constant(c, rd + 1, (bits >> 64) as i64);
        return;
    }
    let bits = if ty == CType::Float {
        i64::from((value as f32).to_bits() as i32)
    } else {
        value.to_bits() as i64
    };
    if soft {
        constant(c, rd, bits);
    } else {
        constant(c, TMP, bits);
        c.word(rr(0xf0000053 | precision(ty), rd, TMP, 0)); // fmv.w.x / fmv.d.x
    }
}

pub(super) fn unary(c: &mut Code, op: &TackyUnaryOp, ty: CType, soft: bool) -> Result<(), String> {
    use TackyUnaryOp::*;
    let hardware = !soft && ty != CType::LongDouble;
    match op {
        Negate if hardware => c.word(rr(0x20001053 | precision(ty), F0, F0, F0)), // fsgnjn
        LogicalNot if hardware => {
            c.word(rr(0xf0000053 | precision(ty), F1, 0, 0));
            c.word(rr(0xa0002053 | precision(ty), A, F0, F1)); // feq
        }
        Negate => {
            let hi = if ty == CType::LongDouble { F1 } else { F0 };
            constant(
                c,
                TMP,
                if ty == CType::Float {
                    i64::from(i32::MIN)
                } else {
                    i64::MIN
                },
            );
            c.word(rr(0x4033, hi, hi, TMP));
        }
        LogicalNot => {
            // Ignore the sign bit so both zeros test false.
            if ty == CType::LongDouble {
                c.word(imm(0x1013, A, F1, 1));
                c.word(rr(0x6033, A, A, F0));
            } else {
                c.word(imm(
                    if ty == CType::Float { 0x101b } else { 0x1013 },
                    A,
                    F0,
                    1,
                ));
            }
            c.word(imm(0x3013, A, A, 1)); // seqz
        }
        _ => return Err(format!("invalid floating unary operation {op:?}")),
    }
    Ok(())
}

// GCC runtime mode suffixes, also used by compiler-rt.
fn mode(ty: CType) -> &'static str {
    match ty {
        CType::Float => "sf",
        CType::Double => "df",
        CType::LongDouble => "tf",
        _ if ty.size() == 8 => "di",
        _ => "si",
    }
}

pub(super) fn binary(
    c: &mut Code,
    op: &TackyBinaryOp,
    ty: CType,
    soft: bool,
) -> Result<(), String> {
    use TackyBinaryOp::*;
    if soft || ty == CType::LongDouble {
        let (name, arity) = match op {
            Add => ("add", 3),
            Sub => ("sub", 3),
            Mul => ("mul", 3),
            Div => ("div", 3),
            Equal => ("eq", 2),
            NotEqual => ("ne", 2),
            LessThan => ("lt", 2),
            LessEqual => ("le", 2),
            GreaterThan => ("gt", 2),
            GreaterEqual => ("ge", 2),
            _ => return Err(format!("invalid floating operation {op:?}")),
        };
        call(c, &format!("__{name}{}{arity}", mode(ty)));
        if arity == 2 {
            // Comparison helpers return a signed value to compare with zero.
            c.word(imm(0x1b, A, F0, 0));
            c.word(imm(0x13, B, 0, 0));
            super::binary(c, op, CType::Int);
        }
        return Ok(());
    }
    let opcode = match op {
        Add => 0x00007053,
        Sub => 0x08007053,
        Mul => 0x10007053,
        Div => 0x18007053,
        _ => {
            let (cond, left, right) = match op {
                Equal | NotEqual => (2, F0, F1),
                LessThan => (1, F0, F1),
                LessEqual => (0, F0, F1),
                GreaterThan => (1, F1, F0),
                GreaterEqual => (0, F1, F0),
                _ => return Err(format!("invalid floating operation {op:?}")),
            };
            c.word(rr(
                0xa0000053 | precision(ty) | (cond << 12),
                A,
                left,
                right,
            ));
            if *op == NotEqual {
                c.word(imm(0x4013, A, A, 1));
            }
            return Ok(());
        }
    };
    c.word(rr(opcode | precision(ty), F0, F0, F1));
    Ok(())
}

pub(super) fn convert(c: &mut Code, from: CType, to: CType, soft: bool) {
    if soft || from == CType::LongDouble || to == CType::LongDouble {
        let name = if !from.is_floating() {
            c.word(imm(if from.size() == 8 { 0x13 } else { 0x1b }, F0, A, 0));
            if from.is_signed() {
                "float"
            } else {
                "floatun"
            }
        } else if !to.is_floating() {
            if to.is_signed() {
                "fix"
            } else {
                "fixuns"
            }
        } else if from.size() < to.size() {
            "extend"
        } else {
            "trunc"
        };
        let suffix = if from.is_floating() && to.is_floating() {
            "2"
        } else {
            ""
        };
        call(c, &format!("__{name}{}{}{suffix}", mode(from), mode(to)));
        if !to.is_floating() {
            c.word(imm(0x13, A, F0, 0));
        }
        return;
    }
    // The rs2 field of FCVT selects signed/unsigned word or long.
    let kind = |ty: CType| 2 * u32::from(ty.size() == 8) + u32::from(!ty.is_signed());
    c.word(match (from, to) {
        (CType::Float, CType::Double) => rr(0x42000053, F0, F0, 0),
        (CType::Double, CType::Float) => rr(0x40007053, F0, F0, 1),
        (_, CType::Float | CType::Double) => {
            // Widening 32-bit integers to double is exact (rm=0).
            let rm = if from.size() <= 4 && to == CType::Double {
                0
            } else {
                0x7000
            };
            rr(0xd0000053 | precision(to) | rm, F0, A, kind(from))
        }
        _ => rr(0xc0001053 | precision(from), A, F0, kind(to)), // round towards zero
    });
}
