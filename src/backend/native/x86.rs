//! Shared i386, .code16gcc and AMD64 encodings. Code16 selects operand
//! and address size separately, including for calls and stack operations.
use super::*;

mod float;

struct Encoder {
    arch: Arch,
    code: Code,
}

impl Encoder {
    fn reg(&self, r: Register) -> u8 {
        match r {
            Register::A | Register::Result => 0,
            Register::B => 1,
            Register::Arg(n) if self.arch == Arch::X86_64 => [7, 6, 2, 1, 8, 9][n],
            Register::Arg(n) => [0, 2, 1][n],
            Register::Stack => 4,
        }
    }
    fn prefix(&mut self, size: i32, reg: u8, base: u8, memory: bool) {
        if self.arch == Arch::Code16 && memory {
            self.code.bytes.push(0x67);
        }
        if size != 1 && (size == 2) != (self.arch == Arch::Code16) {
            self.code.bytes.push(0x66);
        }
        if self.arch == Arch::X86_64 {
            let rex = 0x40 | (u8::from(size == 8) << 3) | ((reg >> 3) << 2) | (base >> 3);
            if rex != 0x40 || size == 1 && reg >= 4 {
                self.code.bytes.push(rex);
            }
        }
    }
    fn op(&mut self, size: i32, bytes: &[u8]) {
        self.prefix(size, 0, 0, false);
        self.code.bytes.extend(bytes);
    }
    fn memory(&mut self, size: i32, op: &[u8], reg: u8, base: u8, off: i32) {
        self.prefix(size, reg, base, true);
        self.code.bytes.extend(op);
        let mode = if off == 0 && base & 7 != 5 {
            0
        } else if i8::try_from(off).is_ok() {
            1
        } else {
            2
        };
        self.code
            .bytes
            .push((mode << 6) | ((reg & 7) << 3) | (base & 7));
        if base & 7 == 4 {
            self.code.bytes.push(0x24);
        }
        match mode {
            1 => self.code.bytes.push(off as u8),
            2 => self.code.word(off as u32),
            _ => (),
        }
    }
    fn constant(&mut self, r: u8, n: i64) {
        let wide = self.arch == Arch::X86_64 && u32::try_from(n).is_err();
        self.prefix(if wide { 8 } else { 4 }, 0, r, false);
        self.code.bytes.push(0xb8 + (r & 7));
        if wide {
            self.code.bytes.extend(n.to_le_bytes());
        } else {
            self.code.word(n as u32);
        }
    }
    // SysV AMD64 variadic calls carry the number of vector arguments in AL.
    fn variadic_count(&mut self, n: u8) {
        if self.arch == Arch::X86_64 {
            if n == 0 {
                self.op(4, &[0x31, 0xc0]);
            } else {
                self.code.bytes.extend([0xb0, n]);
            }
        }
    }
    fn condition(&mut self, cc: u8) {
        self.code.bytes.extend([0x0f, 0x90 | cc, 0xc0]);
        self.op(4, &[0x0f, 0xb6, 0xc0]);
    }
    fn binary(&mut self, op: &TackyBinaryOp, ty: CType) {
        use TackyBinaryOp::*;
        let size = ty.size().max(4);
        let signed = ty.is_signed();
        match op {
            Add => self.op(size, &[0x01, 0xc8]),
            Sub => self.op(size, &[0x29, 0xc8]),
            Mul => self.op(size, &[0x0f, 0xaf, 0xc1]),
            Div | Mod => {
                if signed {
                    self.op(size, &[0x99]);
                    self.op(size, &[0xf7, 0xf9]);
                } else {
                    self.op(4, &[0x31, 0xd2]);
                    self.op(size, &[0xf7, 0xf1]);
                }
                if *op == Mod {
                    self.op(size, &[0x89, 0xd0]);
                }
            }
            BitwiseAnd | BitwiseNand => {
                self.op(size, &[0x21, 0xc8]);
                if *op == BitwiseNand {
                    self.op(size, &[0xf7, 0xd0]);
                }
            }
            BitwiseOr => self.op(size, &[0x09, 0xc8]),
            BitwiseXor => self.op(size, &[0x31, 0xc8]),
            ShiftLeft => self.op(size, &[0xd3, 0xe0]),
            ShiftRight => self.op(size, &[0xd3, if signed { 0xf8 } else { 0xe8 }]),
            _ => {
                self.op(size, &[0x39, 0xc8]);
                self.condition(match op {
                    Equal => 4,
                    NotEqual => 5,
                    LessThan => {
                        if signed {
                            12
                        } else {
                            2
                        }
                    }
                    GreaterEqual => {
                        if signed {
                            13
                        } else {
                            3
                        }
                    }
                    LessEqual => {
                        if signed {
                            14
                        } else {
                            6
                        }
                    }
                    GreaterThan => {
                        if signed {
                            15
                        } else {
                            7
                        }
                    }
                    _ => unreachable!(),
                });
            }
        }
    }
}

pub(super) fn encode(f: &Function<'_>) -> Result<Code, String> {
    let mut e = Encoder {
        arch: f.abi.arch,
        code: Code::default(),
    };
    let word = pointer_size() as i32;
    let (sp, bp) = if word == 8 {
        (DwarfReg(7), DwarfReg(6))
    } else {
        (DwarfReg(4), DwarfReg(5))
    };
    e.op(4, &[0x55]);
    e.code.cfi(Cfi::CfaOffset(2 * word));
    e.code.cfi(Cfi::Offset(bp, -2 * word));
    e.op(word, &[0x89, 0xe5]);
    e.code.cfi(Cfi::CfaRegister(bp));
    if f.frame != 0 {
        e.op(word, &[0x81, 0xec]);
        e.code.word(f.frame as u32);
    }
    let got_base = word == 4 && f.abi.pic;
    if got_base {
        // i386 PLT stubs expect EBX to point at the GOT. The popped PC
        // precedes the GOTPC relocation field by three bytes.
        e.memory(4, &[0x89], 3, 5, -4);
        e.code.cfi(Cfi::Offset(DwarfReg(3), -12));
        e.code.bytes.extend([0xe8, 0, 0, 0, 0, 0x5b, 0x81, 0xc3]);
        e.code.fix(abi::R_386_GOTPC, "_GLOBAL_OFFSET_TABLE_", 3);
        e.code.word(0);
    }
    let mut labels = HashMap::new();
    let mut branches = Vec::new();
    for op in &f.ops {
        match *op {
            Op::Line(pos) => e.code.line(pos),
            Op::Label(label) => {
                labels.insert(label, e.code.pc());
            }
            Op::Jump(label, cond) => {
                if let Some((ty, zero)) = cond {
                    e.op(ty.size().max(4), &[0x85, 0xc0]);
                    e.op(4, &[0x0f, if zero { 0x84 } else { 0x85 }]);
                } else {
                    e.op(4, &[0xe9]);
                }
                branches.push((e.code.bytes.len(), label));
                e.code.word(0);
            }
            Op::FloatConstant(r, value, ty) => e.float_constant(r, value, ty),
            Op::Convert(from, to) => e.convert(from, to)?,
            Op::Unary(op, ty) if ty.is_floating() => e.float_unary(op, ty)?,
            Op::Binary(op, ty) if ty.is_floating() => e.float_binary(op, ty)?,
            Op::Read(r, base, d, ct) | Op::Write(r, base, d, ct)
                if ct.is_floating() || ct == CType::Vector128 =>
            {
                e.float_memory(matches!(op, Op::Read(..)), r, e.reg(base), d, ct);
            }
            Op::Constant(r, n) => e.constant(e.reg(r), n),
            Op::Address(r, name, addend) if f.is_tls(name) => {
                let r = e.reg(r);
                e.code.bytes.push(0x64); // movq %fs:0, reg
                e.prefix(8, r, 4, true);
                e.code.bytes.extend([0x8b, 0x04 | ((r & 7) << 3), 0x25]);
                e.code.word(0);
                e.prefix(8, 0, r, false);
                e.code.bytes.extend([0x81, 0xc0 | (r & 7)]);
                e.code.fix(abi::R_X86_64_TPOFF32, name, addend);
                e.code.word(0);
            }
            Op::GotAddress(r, name, offset) => {
                let r = e.reg(r);
                if word == 8 {
                    e.prefix(8, r, 5, true);
                    e.code.bytes.extend([0x8b, 0x05 | ((r & 7) << 3)]);
                    e.code.fix(abi::R_X86_64_GOTPCREL, name, -4);
                } else {
                    e.code.bytes.extend([0x8b, 0x83 | (r << 3)]);
                    e.code.fix(abi::R_386_GOT32, name, 0);
                }
                e.code.word(0);
                if offset != 0 {
                    e.memory(word, &[0x8d], r, r, offset);
                }
            }
            Op::Address(r, name, addend) => {
                let r = e.reg(r);
                if word == 8 {
                    e.prefix(8, r, 5, true);
                    e.code.bytes.extend([0x8d, 0x05 | ((r & 7) << 3)]);
                    e.code.fix(
                        abi::R_X86_64_PC32,
                        name,
                        addend.checked_sub(4).ok_or("address out of range")?,
                    );
                } else if got_base {
                    e.code.bytes.extend([0x8d, 0x83 | (r << 3)]);
                    e.code.fix(abi::R_386_GOTOFF, name, addend);
                } else {
                    e.op(4, &[0xb8 + r]);
                    e.code.fix(abi::R_386_32, name, addend);
                }
                e.code.word(0);
            }
            Op::StackAddress(r, d) => e.memory(word, &[0x8d], e.reg(r), 4, d),
            Op::Read(r, base, d, ct) => {
                let op: &[u8] = match (ct.size(), ct.is_signed()) {
                    (1, true) => &[0x0f, 0xbe],
                    (1, false) => &[0x0f, 0xb6],
                    (2, true) => &[0x0f, 0xbf],
                    (2, false) => &[0x0f, 0xb7],
                    _ => &[0x8b],
                };
                e.memory(ct.size().max(4), op, e.reg(r), e.reg(base), d);
            }
            Op::Write(r, base, d, ct) => e.memory(
                ct.size(),
                &[if ct.size() == 1 { 0x88 } else { 0x89 }],
                e.reg(r),
                e.reg(base),
                d,
            ),
            Op::Extend(ct, signed) => {
                let width = if signed { word } else { 4 };
                match ct.size() {
                    1 => e.op(width, &[0x0f, if signed { 0xbe } else { 0xb6 }, 0xc0]),
                    2 => e.op(width, &[0x0f, if signed { 0xbf } else { 0xb7 }, 0xc0]),
                    4 if word == 8 && signed => e.op(8, &[0x63, 0xc0]),
                    4 if word == 8 => e.op(4, &[0x89, 0xc0]),
                    _ => (),
                }
            }
            Op::Unary(op, ty) => {
                let size = ty.size().max(4);
                match op {
                    TackyUnaryOp::IsConstant | TackyUnaryOp::BitCount(..) => {
                        return Err(format!("unlowered unary intrinsic {op:?}"))
                    }
                    TackyUnaryOp::Complement => e.op(size, &[0xf7, 0xd0]),
                    TackyUnaryOp::Negate => e.op(size, &[0xf7, 0xd8]),
                    TackyUnaryOp::LogicalNot => {
                        e.op(size, &[0x85, 0xc0]);
                        e.condition(4);
                    }
                }
            }
            Op::Binary(op, ty) => e.binary(op, ty),
            Op::Call(name, fp) => {
                if let Some(n) = fp {
                    e.variadic_count(n);
                }
                e.op(4, &[0xe8]);
                e.code.fix(
                    if word == 8 {
                        abi::R_X86_64_PLT32
                    } else if got_base {
                        abi::R_386_PLT32
                    } else {
                        abi::R_386_PC32
                    },
                    name,
                    -4,
                );
                e.code.word(0);
            }
            Op::CallThrough(off, fp) => {
                e.variadic_count(fp);
                e.memory(4, &[0xff], 2, 4, off);
            }
            Op::Return => {
                e.code.cfi(Cfi::RememberState);
                if got_base {
                    e.memory(4, &[0x8b], 3, 5, -4);
                    e.code.cfi(Cfi::Restore(DwarfReg(3)));
                }
                e.op(4, &[0xc9]);
                e.code.cfi(Cfi::Cfa(sp, word));
                e.code.cfi(Cfi::Restore(bp));
                e.op(4, &[0xc3]);
                e.code.cfi(Cfi::RestoreState);
            }
            Op::Trap => e.code.bytes.extend([0x0f, 0x0b]),
        }
    }
    for (at, label) in branches {
        let target = labels.get(label).ok_or("undefined branch target")?;
        let delta =
            i32::try_from(*target as i64 - at as i64 - 4).map_err(|_| "branch out of range")?;
        e.code.bytes[at..at + 4].copy_from_slice(&delta.to_le_bytes());
    }
    Ok(e.code)
}
