//! AAPCS64 integer and pointer code. Keep x29 at the saved frame record
//! and reserve x9/x10 for expressions and x15 for large displacements.
use super::*;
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
    let kind = if !load {
        0
    } else if ty.is_signed() && size < 4 {
        3
    } else {
        1
    };
    c.word(
        0x39000000 | (size.trailing_zeros() << 30) | (kind << 22) | (scaled << 10) | (rn << 5) | r,
    );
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
                    reg(r),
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
            Op::Call(symbol, _) => {
                c.fix(abi::R_AARCH64_CALL26, symbol, 0);
                c.word(0x94000000);
            }
            Op::CallThrough(off) => {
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
