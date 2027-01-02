//! AAPCS64 scalar code. Keep x29 at the saved frame record
//! and reserve x9/x10 for expressions and x15 for large displacements.
use super::*;
use crate::backend::common::{long_double_comparison_helper, long_double_helper};
const SP: u32 = 31;
const A: u32 = 9;
const B: u32 = 10;
const TMP: u32 = 15;
const X: u32 = 1 << 31;

fn reg(r: Register) -> u32 {
    match r {
        Register::A => A,
        Register::B => B,
        Register::Arg(n) => n as u32,
        Register::Result => 0,
        Register::Stack => SP,
    }
}

fn width(ty: CType) -> u32 {
    if ty.size() == 8 {
        X
    } else {
        0
    }
}

fn constant(c: &mut Code, r: u32, n: i64) {
    for i in 0..4 {
        let chunk = (n as u64 >> (i * 16)) as u32 & 0xffff;
        if i == 0 || chunk != 0 {
            let op = if i == 0 { 0xd2800000 } else { 0xf2800000 };
            c.word(op | (i << 21) | (chunk << 5) | r);
        }
    }
}

fn add(c: &mut Code, rd: u32, rn: u32, d: i32) {
    let sub = if d < 0 { 0x40000000 } else { 0 };
    let magnitude = d.unsigned_abs();
    let op = if magnitude < 4096 {
        0x91000000 | (magnitude << 10)
    } else {
        constant(c, TMP, magnitude as i64);
        0x8b206000 | (TMP << 16)
    };
    c.word(op | sub | (rn << 5) | rd);
}

fn memory(c: &mut Code, load: bool, r: u32, mut rn: u32, d: i32, ty: CType) {
    let size = ty.size();
    let scaled = if d >= 0 && d % size == 0 && d / size < 4096 {
        (d / size) as u32
    } else {
        add(c, TMP, rn, d);
        rn = TMP;
        0
    };
    let op = if ty.is_floating() || ty == CType::Vector128 {
        match ty {
            CType::Float => 0xbd000000,
            CType::Double => 0xfd000000,
            CType::LongDouble | CType::Vector128 => 0x3d800000,
            _ => unreachable!(),
        }
    } else {
        let signed_load = load && ty.is_signed() && size < 4;
        0x39000000 | (size.trailing_zeros() << 30) | (u32::from(signed_load) << 23)
    };
    c.word(op | (u32::from(load) << 22) | (scaled << 10) | (rn << 5) | r);
}

fn call(c: &mut Code, symbol: &str) {
    c.fix(abi::R_AARCH64_CALL26, symbol, 0);
    c.word(0x94000000);
}

fn float_constant(c: &mut Code, r: Register, value: f64, ty: CType) {
    let rd = u32::from(r.fp_index());
    let bits = match ty {
        CType::Float => (value as f32).to_bits() as u128,
        CType::Double => value.to_bits() as u128,
        CType::LongDouble => LongDouble::from(value).quad_bits(),
        _ => unreachable!(),
    };
    constant(c, TMP, bits as i64);
    let fmov = if ty == CType::Float {
        0x1e270000
    } else {
        0x9e670000
    };
    c.word(fmov | (TMP << 5) | rd);
    if ty == CType::LongDouble {
        constant(c, TMP, (bits >> 64) as i64);
        c.word(0x9eaf0000 | (TMP << 5) | rd); // fmov vD.d[1], x15
    }
}

fn precision(ty: CType) -> u32 {
    u32::from(ty == CType::Double) << 22
}

fn convert(c: &mut Code, from: CType, to: CType) -> Result<(), String> {
    // Binary128 conversions are explicit runtime calls in AArch64 TACKY.
    if matches!(from, CType::LongDouble) || matches!(to, CType::LongDouble) {
        return Err(format!("unlowered conversion {from:?} to {to:?}"));
    }
    c.word(match (from, to) {
        (CType::Float, CType::Double) => 0x1e22c000, // fcvt d0, s0
        (CType::Double, CType::Float) => 0x1e624000, // fcvt s0, d0
        (_, CType::Float | CType::Double) => {
            // scvtf / ucvtf
            0x1e220000
                | width(from)
                | precision(to)
                | (u32::from(!from.is_signed()) << 16)
                | (A << 5)
        }
        (CType::Float | CType::Double, _) => {
            // fcvtzs / fcvtzu truncate towards zero.
            0x1e380000 | width(to) | precision(from) | (u32::from(!to.is_signed()) << 16) | A
        }
        _ => return Err(format!("invalid floating conversion {from:?} to {to:?}")),
    });
    Ok(())
}

fn float_unary(c: &mut Code, op: &TackyUnaryOp, ty: CType) -> Result<(), String> {
    match op {
        TackyUnaryOp::Negate if ty == CType::LongDouble => {
            // Change only the high lane's sign bit, including for signed zero.
            c.word(0x9eae000f); // fmov x15, v0.d[1]
            c.word(0xd24101ef); // eor x15, x15, #1<<63
            c.word(0x9eaf01e0); // fmov v0.d[1], x15
        }
        TackyUnaryOp::Negate => c.word(0x1e214000 | precision(ty)),
        TackyUnaryOp::LogicalNot => {
            if ty == CType::LongDouble {
                c.word(0x4f00e401); // movi v1.16b, #0
                call(c, "__eqtf2");
                c.word(0x7100001f); // cmp w0, #0
            } else {
                c.word(0x1e202008 | precision(ty)); // fcmp s0/d0, #0
            }
            set(c, 0);
        }
        _ => return Err(format!("invalid floating unary operation {op:?}")),
    }
    Ok(())
}

fn float_binary(c: &mut Code, op: &TackyBinaryOp, ty: CType) -> Result<(), String> {
    use TackyBinaryOp::*;
    if ty == CType::LongDouble {
        if let Some(helper) = long_double_helper(op) {
            call(c, helper);
        } else if let Some(cmp) = long_double_comparison_helper(op) {
            call(c, cmp.helper);
            c.word(0x7100001f); // cmp w0, #0
            set(
                c,
                match cmp.condition {
                    CondCode::E => 0,
                    CondCode::NE => 1,
                    CondCode::L => 11,
                    CondCode::LE => 13,
                    CondCode::G => 12,
                    CondCode::GE => 10,
                    _ => unreachable!(),
                },
            );
        } else {
            return Err(format!("invalid binary128 operation {op:?}"));
        }
        return Ok(());
    }
    let bits = precision(ty);
    let opcode = match op {
        Add => 0x1e212800,
        Sub => 0x1e213800,
        Mul => 0x1e210800,
        Div => 0x1e211800,
        _ => {
            c.word(0x1e212000 | bits); // fcmp s0, s1 or fcmp d0, d1
                                       // Unordered sets C and V. Only != may be true in that case.
            set(
                c,
                match op {
                    Equal => 0,
                    NotEqual => 1,
                    LessThan => 4,  // MI
                    LessEqual => 9, // LS
                    GreaterThan => 12,
                    GreaterEqual => 10,
                    _ => return Err(format!("invalid floating operation {op:?}")),
                },
            );
            return Ok(());
        }
    };
    c.word(opcode | bits);
    Ok(())
}

fn set(c: &mut Code, cond: u32) {
    c.word(0x1a9f07e0 | ((cond ^ 1) << 12) | A);
}

fn binary(c: &mut Code, op: &TackyBinaryOp, ty: CType) {
    use TackyBinaryOp::*;
    let sf = width(ty);
    let signed = ty.is_signed();
    let regs = (B << 16) | (A << 5);
    let opcode = match op {
        Add => 0x0b000000,
        Sub => 0x4b000000,
        Mul => 0x1b007c00,
        Div | Mod => {
            let div = if signed { 0x1ac00c00 } else { 0x1ac00800 };
            if *op == Mod {
                c.word(sf | div | regs | TMP);
                c.word(sf | 0x1b008000 | (B << 16) | (A << 10) | (TMP << 5) | A);
                return;
            }
            div
        }
        BitwiseAnd | BitwiseNand => 0x0a000000,
        BitwiseOr => 0x2a000000,
        BitwiseXor => 0x4a000000,
        ShiftLeft => 0x1ac02000,
        ShiftRight => {
            if signed {
                0x1ac02800
            } else {
                0x1ac02400
            }
        }
        _ => {
            c.word(sf | 0x6b00001f | regs);
            set(
                c,
                match op {
                    Equal => 0,
                    NotEqual => 1,
                    LessThan => {
                        if signed {
                            11
                        } else {
                            3
                        }
                    }
                    GreaterEqual => {
                        if signed {
                            10
                        } else {
                            2
                        }
                    }
                    LessEqual => {
                        if signed {
                            13
                        } else {
                            9
                        }
                    }
                    GreaterThan => {
                        if signed {
                            12
                        } else {
                            8
                        }
                    }
                    _ => unreachable!(),
                },
            );
            return;
        }
    };
    c.word(sf | opcode | regs | A);
    if *op == BitwiseNand {
        c.word(sf | 0x2a2003e0 | (A << 16) | A);
    }
}

pub(super) fn encode(f: &Function<'_>) -> Result<Code, String> {
    let mut c = Code::default();
    c.word(0xa9bf7bfd);
    c.cfi(Cfi::CfaOffset(16));
    c.cfi(Cfi::Offset(DwarfReg(29), -16));
    c.cfi(Cfi::Offset(DwarfReg(30), -8));
    c.word(0x910003fd);
    c.cfi(Cfi::CfaRegister(DwarfReg(29)));
    if f.frame != 0 {
        add(&mut c, SP, SP, -f.frame);
    }
    let mut labels = HashMap::new();
    let mut jumps = Vec::new();
    for op in &f.ops {
        match *op {
            Op::Line(pos) => c.line(pos),
            Op::Label(label) => {
                labels.insert(label, c.pc());
            }
            Op::Jump(label, cond) => {
                if let Some((ty, zero)) = cond {
                    // The inverted CB[N]Z skips one unconditional branch.
                    c.word(width(ty) | 0x34000040 | (u32::from(zero) << 24) | A);
                }
                jumps.push((c.bytes.len(), label));
                c.word(0);
            }
            Op::Constant(r, value) => constant(&mut c, reg(r), value),
            Op::FloatConstant(r, value, ty) => float_constant(&mut c, r, value, ty),
            Op::Convert(from, to) => convert(&mut c, from, to)?,
            Op::Unary(op, ty) if ty.is_floating() => float_unary(&mut c, op, ty)?,
            Op::Binary(op, ty) if ty.is_floating() => float_binary(&mut c, op, ty)?,
            Op::Address(r, symbol, offset) if f.is_tls(symbol) => {
                let rd = reg(r);
                c.word(0xd53bd040 | rd); // mrs xD, tpidr_el0
                c.fix(abi::R_AARCH64_TLSLE_ADD_TPREL_HI12, symbol, offset);
                c.word(0x91400000 | (rd << 5) | rd);
                c.fix(abi::R_AARCH64_TLSLE_ADD_TPREL_LO12_NC, symbol, offset);
                c.word(0x91000000 | (rd << 5) | rd);
            }
            Op::GotAddress(r, symbol, offset) => {
                let rd = reg(r);
                c.fix(abi::R_AARCH64_ADR_GOT_PAGE, symbol, 0);
                c.word(0x90000000 | rd);
                c.fix(abi::R_AARCH64_LD64_GOT_LO12_NC, symbol, 0);
                c.word(0xf9400000 | (rd << 5) | rd);
                if offset != 0 {
                    add(&mut c, rd, rd, offset);
                }
            }
            Op::Address(r, symbol, offset) => {
                c.fix(abi::R_AARCH64_ADR_PREL_PG_HI21, symbol, offset);
                c.word(0x90000000 | reg(r));
                c.fix(abi::R_AARCH64_ADD_ABS_LO12_NC, symbol, offset);
                c.word(0x91000000 | (reg(r) << 5) | reg(r));
            }
            Op::StackAddress(r, off) => add(&mut c, reg(r), SP, off),
            Op::Read(r, base, off, ty) | Op::Write(r, base, off, ty) => {
                memory(
                    &mut c,
                    matches!(op, Op::Read(..)),
                    if ty.is_floating() || ty == CType::Vector128 {
                        u32::from(r.fp_index())
                    } else {
                        reg(r)
                    },
                    reg(base),
                    off,
                    ty,
                );
            }
            Op::Extend(ty, signed) => {
                if ty.size() < 8 {
                    let opc = if signed { 0x93400000 } else { 0xd3400000 };
                    c.word(opc | (((ty.size() as u32 * 8) - 1) << 10) | (A << 5) | A);
                }
            }
            Op::Unary(op, ty) => match op {
                TackyUnaryOp::IsConstant | TackyUnaryOp::BitCount(..) => {
                    return Err(format!("unlowered unary intrinsic {op:?}"))
                }
                TackyUnaryOp::Negate => c.word(width(ty) | 0x4b0003e0 | (A << 16) | A),
                TackyUnaryOp::Complement => c.word(width(ty) | 0x2a2003e0 | (A << 16) | A),
                TackyUnaryOp::LogicalNot => {
                    c.word(width(ty) | 0x7100001f | (A << 5));
                    set(&mut c, 0);
                }
            },
            Op::Binary(op, ty) => binary(&mut c, op, ty),
            Op::Call(symbol, _) => call(&mut c, symbol),
            Op::CallThrough(off, _) => {
                memory(&mut c, true, A, SP, off, CType::Pointer);
                c.word(0xd63f0000 | (A << 5));
            }
            Op::Return => {
                if f.frame != 0 {
                    add(&mut c, SP, SP, f.frame);
                }
                c.cfi(Cfi::RememberState);
                c.word(0xa8c17bfd);
                c.cfi(Cfi::Cfa(DwarfReg(31), 0));
                c.cfi(Cfi::Restore(DwarfReg(29)));
                c.cfi(Cfi::Restore(DwarfReg(30)));
                c.word(0xd65f03c0);
                c.cfi(Cfi::RestoreState);
            }
            Op::Trap => c.word(0xd4200000),
        }
    }
    for (at, label) in jumps {
        let target = *labels.get(label).ok_or("undefined branch target")?;
        let delta = (target as i64 - at as i64) / 4;
        if !(-(1 << 25)..(1 << 25)).contains(&delta) {
            return Err("AArch64 jump out of range".into());
        }
        let instruction = 0x14000000 | ((delta as u32) & 0x3ffffff);
        c.bytes[at..at + 4].copy_from_slice(&instruction.to_le_bytes());
    }
    Ok(c)
}
