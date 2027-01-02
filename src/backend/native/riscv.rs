//! RV64IM and RV64IMFD. The psABI carries 32-bit integers sign-extended to XLEN,
//! including unsigned int. Use word arithmetic and explicit widening casts.
mod float;
use super::*;
const RA: u32 = 1;
const SP: u32 = 2;
const A: u32 = 5;
const B: u32 = 6;
const FP: u32 = 8;
const TMP: u32 = 31;

fn reg(r: Register) -> u32 {
    match r {
        Register::A => A,
        Register::B => B,
        Register::Arg(n) => 10 + n as u32,
        Register::Result => 10,
        Register::Stack => SP,
    }
}

fn imm(op: u32, rd: u32, rs: u32, value: i32) -> u32 {
    ((value as u32) << 20) | (rs << 15) | (rd << 7) | op
}
fn rr(op: u32, rd: u32, rs: u32, rt: u32) -> u32 {
    op | (rt << 20) | (rs << 15) | (rd << 7)
}

fn constant(c: &mut Code, rd: u32, value: i64) {
    let high = ((i128::from(value) + 2048) >> 12) as i64;
    if high == 0 {
        c.word(imm(0x13, rd, 0, value as i32));
        return;
    }
    if i32::try_from(value).is_ok() {
        c.word(((high as u32) << 12) | (rd << 7) | 0x37);
        c.word(imm(0x1b, rd, rd, value as i32));
    } else {
        constant(c, rd, high);
        c.word(imm(0x1013, rd, rd, 12));
        c.word(imm(0x13, rd, rd, value as i32));
    }
}

fn add(c: &mut Code, rd: u32, base: u32, off: i32) {
    if (-2048..2048).contains(&off) {
        c.word(imm(0x13, rd, base, off));
    } else {
        constant(c, TMP, i64::from(off));
        c.word(rr(0x33, rd, base, TMP));
    }
}

fn memory(c: &mut Code, read: bool, r: u32, mut base: u32, mut offset: i32, ct: CType) {
    if !(-2048..2048).contains(&offset) {
        add(c, TMP, base, offset);
        base = TMP;
        offset = 0;
    }
    // LOAD-FP and STORE-FP have the same width and immediate fields.
    let kind = (ct.size().trailing_zeros() << 12) | (u32::from(ct.is_floating()) << 2);
    if read {
        let unsigned = if ct.size() < 4 && !ct.is_signed() {
            0x4000
        } else {
            0
        };
        c.word(imm(kind | unsigned | 0x03, r, base, offset));
    } else {
        let d = offset as u32;
        c.word(((d >> 5) << 25) | (r << 20) | (base << 15) | ((d & 31) << 7) | kind | 0x23);
    }
}

fn binary(c: &mut Code, op: &TackyBinaryOp, ty: CType) {
    use TackyBinaryOp::*;
    let arith = if ty.size() == 8 { 0x33 } else { 0x3b };
    let u = if ty.is_signed() { 0 } else { 0x1000 };
    let opc = match op {
        Add => arith,
        Sub => arith | 0x40000000,
        Mul => arith | 0x02000000,
        Div => arith | 0x02004000 | u,
        Mod => arith | 0x02006000 | u,
        BitwiseAnd | BitwiseNand => 0x7033,
        BitwiseOr => 0x6033,
        BitwiseXor | Equal | NotEqual => 0x4033,
        ShiftLeft => arith | 0x1000,
        ShiftRight => arith | if ty.is_signed() { 0x40005000 } else { 0x5000 },
        LessThan | GreaterEqual | GreaterThan | LessEqual => 0x2033 | u,
    };
    let (lhs, rhs) = if matches!(op, GreaterThan | LessEqual) {
        (B, A)
    } else {
        (A, B)
    };
    c.word(rr(opc, A, lhs, rhs));
    match op {
        Equal => c.word(imm(0x3013, A, A, 1)),
        NotEqual => c.word(rr(0x3033, A, 0, A)),
        LessEqual | GreaterEqual => c.word(imm(0x4013, A, A, 1)),
        BitwiseNand => c.word(imm(0x4013, A, A, -1)),
        _ => (),
    }
}

// Both AUIPC + ADDI and AUIPC + LD pair LO12 with the AUIPC site.
fn pcrel(c: &mut Code, name: &str, symbol: &str, rd: u32, direct_addend: Option<i64>) {
    let (kind, addend, op) = match direct_addend {
        Some(n) => (abi::R_RISCV_PCREL_HI20, n, 0x13),
        None => (abi::R_RISCV_GOT_HI20, 0, 0x3003),
    };
    let anchor = format!(".Lrnq_hi_{name}_{}", c.pc());
    c.anchors.push((anchor.clone(), c.pc()));
    c.fix(kind, symbol, addend);
    c.word((rd << 7) | 0x17);
    c.fix(abi::R_RISCV_PCREL_LO12_I, &anchor, 0);
    c.word(imm(op, rd, rd, 0));
}

fn call(c: &mut Code, symbol: &str) {
    c.fix(abi::R_RISCV_CALL_PLT, symbol, 0);
    c.word((RA << 7) | 0x17);
    c.word(imm(0x67, RA, RA, 0));
}

pub(super) fn encode(f: &Function<'_>, name: &str) -> Result<Code, String> {
    let mut c = Code::default();
    let soft = f.abi.general_regs_only;
    // Variadic functions spill unused a-registers immediately below the
    // caller's SP. Place the frame record below that contiguous area.
    let spill = if f.va_start.is_some() {
        f.abi.arguments(true).va_size() as i32
    } else {
        0
    };
    let record = f.frame - spill;
    add(&mut c, SP, SP, -f.frame);
    c.cfi(Cfi::CfaOffset(f.frame));
    memory(&mut c, false, RA, SP, record - 8, CType::Pointer);
    c.cfi(Cfi::Offset(DwarfReg(1), -spill - 8));
    memory(&mut c, false, FP, SP, record - 16, CType::Pointer);
    c.cfi(Cfi::Offset(DwarfReg(8), -spill - 16));
    add(&mut c, FP, SP, f.frame);
    c.cfi(Cfi::Cfa(DwarfReg(8), 0));
    let mut labels = HashMap::new();
    let mut jumps = Vec::new();
    for op in &f.ops {
        match *op {
            Op::Line(pos) => c.line(pos),
            Op::Label(label) => {
                labels.insert(label, c.pc());
            }
            Op::Jump(label, cond) => {
                if let Some((_, zero)) = cond {
                    // Invert the short branch to skip a JAL with wider reach.
                    c.word((A << 15) | if zero { 0x1463 } else { 0x463 });
                }
                jumps.push((c.bytes.len(), label));
                c.word(0);
            }
            Op::FloatConstant(r, value, ty) => float::literal(&mut c, r, value, ty, soft),
            Op::Convert(from, to) => float::convert(&mut c, from, to, soft),
            Op::Constant(r, value) => constant(&mut c, reg(r), value),
            Op::Address(r, symbol, addend) => {
                pcrel(&mut c, name, symbol, reg(r), Some(addend));
            }
            Op::GotAddress(r, symbol, offset) => {
                let rd = reg(r);
                pcrel(&mut c, name, symbol, rd, None);
                if offset != 0 {
                    add(&mut c, rd, rd, offset);
                }
            }
            Op::StackAddress(r, off) => add(&mut c, reg(r), SP, off),
            Op::Read(r, base, off, ty) | Op::Write(r, base, off, ty) => {
                let read = matches!(op, Op::Read(..));
                let base = reg(base);
                if ty.is_floating() {
                    let n = float::reg(r, ty);
                    if ty == CType::LongDouble {
                        memory(&mut c, read, n, base, off, CType::Long);
                        memory(
                            &mut c,
                            read,
                            n + 1,
                            base,
                            off.checked_add(8).ok_or("RV64 displacement overflow")?,
                            CType::Long,
                        );
                    } else {
                        let access = if !soft {
                            ty
                        } else if ty == CType::Float {
                            CType::Int
                        } else {
                            CType::Long
                        };
                        memory(&mut c, read, n, base, off, access);
                    }
                } else {
                    memory(&mut c, read, reg(r), base, off, ty);
                }
            }
            Op::Extend(ty, signed) => {
                let shift = 64 - ty.size() * 8;
                if shift > 0 {
                    c.word(imm(0x1013, A, A, shift));
                    c.word(imm(0x5013, A, A, shift | if signed { 0x400 } else { 0 }));
                }
            }
            Op::Unary(op, ty) if ty.is_floating() => float::unary(&mut c, op, ty, soft)?,
            Op::Unary(op, ty) => c.word(match op {
                TackyUnaryOp::IsConstant | TackyUnaryOp::BitCount(..) => {
                    return Err(format!("unlowered unary intrinsic {op:?}"))
                }
                TackyUnaryOp::Negate => rr(
                    if ty.size() == 8 {
                        0x40000033
                    } else {
                        0x4000003b
                    },
                    A,
                    0,
                    A,
                ),
                TackyUnaryOp::Complement => imm(0x4013, A, A, -1),
                TackyUnaryOp::LogicalNot => imm(0x3013, A, A, 1),
            }),
            Op::Binary(op, ty) if ty.is_floating() => float::binary(&mut c, op, ty, soft)?,
            Op::Binary(op, ty) => binary(&mut c, op, ty),
            Op::Call(symbol, _) => call(&mut c, symbol),
            Op::CallThrough(off, _) => {
                memory(&mut c, true, A, SP, off, CType::Pointer);
                c.word(imm(0x67, RA, A, 0));
            }
            Op::Return => {
                c.cfi(Cfi::RememberState);
                memory(&mut c, true, RA, SP, record - 8, CType::Pointer);
                c.cfi(Cfi::Restore(DwarfReg(1)));
                memory(&mut c, true, FP, SP, record - 16, CType::Pointer);
                c.cfi(Cfi::Restore(DwarfReg(8)));
                c.cfi(Cfi::Cfa(DwarfReg(2), f.frame));
                add(&mut c, SP, SP, f.frame);
                c.cfi(Cfi::CfaOffset(0));
                c.word(0x8067);
                c.cfi(Cfi::RestoreState);
            }
            Op::Trap => c.word(0x00100073),
        }
    }
    for (at, label) in jumps {
        let target = *labels.get(label).ok_or("undefined branch target")?;
        let delta = target as i64 - at as i64;
        if !(-1048576..1048576).contains(&delta) {
            return Err("RV64 jump out of range".into());
        }
        let d = delta as u32;
        let instruction = 0x6f
            | ((d & 0x100000) << 11)
            | ((d & 0x7fe) << 20)
            | ((d & 0x800) << 9)
            | (d & 0xff000);
        c.bytes[at..at + 4].copy_from_slice(&instruction.to_le_bytes());
    }
    Ok(c)
}
