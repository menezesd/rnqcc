//! AMD64 uses SSE2 for scalar float and double, and x87 for long double.
//! The two 32-bit targets use x87 for all floating values. Operands arrive
//! left first, so the right operand is at ST(0) when a binary op begins.
use super::*;

fn prefix(ty: CType) -> u8 {
    if ty == CType::Double {
        0xf2
    } else {
        0xf3
    }
}

impl Encoder {
    fn x87(&self, ty: CType) -> bool {
        self.arch.is_ilp32() || ty == CType::LongDouble
    }

    pub(super) fn float_memory(&mut self, read: bool, r: Register, base: u8, d: i32, ty: CType) {
        if ty == CType::Vector128 {
            // Save a full variadic XMM slot with MOVUPS.
            self.memory(4, &[0x0f, 0x11], r.fp_index(), base, d);
        } else if self.x87(ty) {
            let (opcode, ext) = match ty {
                CType::Float => (0xd9, if read { 0 } else { 3 }),
                CType::Double => (0xdd, if read { 0 } else { 3 }),
                CType::LongDouble => (0xdb, if read { 5 } else { 7 }),
                _ => unreachable!(),
            };
            self.memory(4, &[opcode], ext, base, d);
        } else {
            self.code.bytes.push(prefix(ty));
            self.memory(
                4,
                &[0x0f, if read { 0x10 } else { 0x11 }],
                r.fp_index(),
                base,
                d,
            );
        }
    }

    fn xmm_bits(&mut self, dst: u8, ty: CType, bits: u64) {
        self.constant(0, bits as i64);
        self.code.bytes.push(0x66);
        self.op(ty.size(), &[0x0f, 0x6e, 0xc0 | (dst << 3)]); // movd/movq
    }

    // x87 needs an address for literals and conversions. Leave the frame
    // pointer and the outgoing argument area intact while using scratch space.
    fn scratch(&mut self, reserve: bool) {
        self.op(
            pointer_size() as i32,
            &[0x83, if reserve { 0xec } else { 0xc4 }, 16],
        );
    }

    fn stack_word(&mut self, off: i32, n: u32) {
        self.memory(4, &[0xc7], 0, 4, off);
        self.code.word(n);
    }

    pub(super) fn float_constant(&mut self, r: Register, value: f64, ty: CType) {
        let bits = if ty == CType::Float {
            u64::from((value as f32).to_bits())
        } else {
            value.to_bits()
        };
        if self.x87(ty) {
            // Even a long double immediate here is exactly representable
            // as a double. Wider literals live in the static constant pool.
            self.scratch(true);
            self.stack_word(0, bits as u32);
            if ty != CType::Float {
                self.stack_word(4, (bits >> 32) as u32);
            }
            self.memory(4, &[if ty == CType::Float { 0xd9 } else { 0xdd }], 0, 4, 0);
            self.scratch(false);
        } else {
            self.xmm_bits(r.fp_index(), ty, bits);
        }
    }

    fn float_compare(&mut self, op: &TackyBinaryOp, ty: CType) -> Result<(), String> {
        use TackyBinaryOp::*;
        // Compare in the direction where A/AE are ordered. Unordered sets
        // ZF, PF and CF, so equality and inequality also need the parity flag.
        let swap = matches!(op, LessThan | LessEqual);
        if self.x87(ty) {
            if !swap {
                self.code.bytes.extend([0xd9, 0xc9]); // fxch
            }
            self.code.bytes.extend([0xda, 0xe9, 0xdf, 0xe0, 0x9e]); // fucompp; fnstsw ax; sahf
        } else {
            if ty == CType::Double {
                self.code.bytes.push(0x66);
            }
            self.code
                .bytes
                .extend([0x0f, 0x2e, if swap { 0xc8 } else { 0xc1 }]);
        }
        match op {
            Equal => {
                self.condition(4);
                self.code.bytes.extend([0x0f, 0x9b, 0xc1, 0x20, 0xc8]); // setnp cl; and al,cl
            }
            NotEqual => {
                self.condition(5);
                self.code.bytes.extend([0x0f, 0x9a, 0xc1, 0x08, 0xc8]); // setp cl; or al,cl
            }
            LessThan | GreaterThan => self.condition(7),
            LessEqual | GreaterEqual => self.condition(3),
            _ => return Err(format!("invalid floating comparison {op:?}")),
        }
        Ok(())
    }

    pub(super) fn float_unary(&mut self, op: &TackyUnaryOp, ty: CType) -> Result<(), String> {
        match op {
            TackyUnaryOp::Negate if self.x87(ty) => self.code.bytes.extend([0xd9, 0xe0]),
            TackyUnaryOp::Negate => {
                self.xmm_bits(1, ty, 1u64 << (ty.size() * 8 - 1));
                self.code.bytes.extend([0x0f, 0x57, 0xc1]); // xorps
            }
            TackyUnaryOp::LogicalNot => {
                if self.x87(ty) {
                    self.code.bytes.extend([0xd9, 0xee]); // fldz
                } else {
                    self.code.bytes.extend([0x0f, 0x57, 0xc9]); // xorps xmm1,xmm1
                }
                self.float_compare(&TackyBinaryOp::Equal, ty)?;
            }
            _ => return Err(format!("invalid floating unary operation {op:?}")),
        }
        Ok(())
    }

    pub(super) fn float_binary(&mut self, op: &TackyBinaryOp, ty: CType) -> Result<(), String> {
        use TackyBinaryOp::*;
        let (sse, x87) = match op {
            Add => (0x58, 0xc1),
            Sub => (0x5c, 0xe9),
            Mul => (0x59, 0xc9),
            Div => (0x5e, 0xf9),
            _ => return self.float_compare(op, ty),
        };
        if self.x87(ty) {
            self.code.bytes.extend([0xde, x87]); // operate and pop
        } else {
            self.code.bytes.extend([prefix(ty), 0x0f, sse, 0xc1]);
        }
        Ok(())
    }

    fn short_branch(&mut self, opcode: u8) -> usize {
        self.code.bytes.extend([opcode, 0]);
        self.code.bytes.len() - 1
    }

    fn bind(&mut self, patch: usize) {
        self.code.bytes[patch] = i8::try_from(self.code.bytes.len() - patch - 1)
            .expect("fixed-size conversion sequence fits a short branch")
            as u8;
    }

    fn int_to_sse(&mut self, from: CType, to: CType) {
        let cvt = |e: &mut Self| {
            e.code.bytes.push(prefix(to));
            let width = if from.size() == 8 || !from.is_signed() {
                8
            } else {
                4
            };
            e.op(width, &[0x0f, 0x2a, 0xc0]); // cvtsi2ss/sd
        };
        if from == CType::ULong {
            self.op(8, &[0x85, 0xc0]); // test rax,rax
            let small = self.short_branch(0x79); // jns

            // Halve an unsigned value with the top bit set, retaining
            // a sticky low bit for rounding. The final doubling is exact.
            self.op(8, &[0x89, 0xc1]); // mov rcx,rax
            self.op(4, &[0x83, 0xe0, 1]); // and eax,1
            self.op(8, &[0xd1, 0xe9]); // shr rcx,1
            self.op(8, &[0x09, 0xc8]); // or rax,rcx
            cvt(self);
            self.code.bytes.extend([prefix(to), 0x0f, 0x58, 0xc0]);
            let done = self.short_branch(0xeb);
            self.bind(small);
            cvt(self);
            self.bind(done);
        } else {
            cvt(self);
        }
    }

    fn sse_to_int(&mut self, from: CType, to: CType) {
        let cvt = |e: &mut Self| {
            e.code.bytes.push(prefix(from));
            let width = if to.size() == 8 || !to.is_signed() {
                8
            } else {
                4
            };
            e.op(width, &[0x0f, 0x2c, 0xc0]); // cvttss/sd2si
        };
        if to == CType::ULong {
            self.float_constant(Register::B, (1u64 << 63) as f64, from);
            if from == CType::Double {
                self.code.bytes.push(0x66);
            }
            self.code.bytes.extend([0x0f, 0x2e, 0xc1]); // ucomis{s,d}
            let small = self.short_branch(0x72); // jb
            self.code.bytes.extend([prefix(from), 0x0f, 0x5c, 0xc1]); // subtract 2^63
            cvt(self);
            self.op(8, &[0x0f, 0xba, 0xe8, 63]); // bts rax,63
            let done = self.short_branch(0xeb);
            self.bind(small);
            cvt(self);
            self.bind(done);
        } else {
            cvt(self);
        }
    }

    fn int_to_x87(&mut self, from: CType) {
        self.scratch(true);
        let wide = from.size() == 8 || !from.is_signed();
        self.memory(from.size().max(4), &[0x89], 0, 4, 0);
        if wide && from.size() < 8 {
            self.stack_word(4, 0);
        }
        if wide {
            self.memory(4, &[0xdf], 5, 4, 0); // fildq
        } else {
            self.memory(4, &[0xdb], 0, 4, 0); // fildl
        }
        if from == CType::ULong {
            self.op(8, &[0x85, 0xc0]);
            let small = self.short_branch(0x79); // jns
            self.stack_word(0, ((1u128 << 64) as f32).to_bits());
            self.memory(4, &[0xd8], 0, 4, 0); // fadds 2^64
            self.bind(small);
        }
        self.scratch(false);
    }

    fn x87_to_int(&mut self, to: CType) -> Result<(), String> {
        if to == CType::ULong {
            return Err("unlowered x87 to unsigned long conversion".into());
        }
        // FISTP obeys the x87 control word. Temporarily select truncation
        // and restore the original rounding mode even on pre-SSE3 targets.
        self.scratch(true);
        self.memory(4, &[0xd9], 7, 4, 8); // fnstcw
        self.memory(4, &[0x0f, 0xb7], 0, 4, 8);
        self.op(4, &[0x0d]);
        self.code.word(0xc00);
        self.memory(2, &[0x89], 0, 4, 10);
        self.memory(4, &[0xd9], 5, 4, 10); // fldcw
        self.memory(4, &[0xdf], 7, 4, 0); // fistpq
        self.memory(4, &[0xd9], 5, 4, 8);
        self.memory(to.size().max(4), &[0x8b], 0, 4, 0);
        self.scratch(false);
        Ok(())
    }

    pub(super) fn convert(&mut self, from: CType, to: CType) -> Result<(), String> {
        if !from.is_floating() {
            if self.x87(to) {
                self.int_to_x87(from);
            } else {
                self.int_to_sse(from, to);
            }
        } else if !to.is_floating() {
            if self.x87(from) {
                self.x87_to_int(to)?;
            } else {
                self.sse_to_int(from, to);
            }
        } else if self.arch.is_ilp32() {
            // The following FSTP rounds to the destination width.
        } else if self.x87(from) || self.x87(to) {
            self.scratch(true);
            if self.x87(from) {
                self.memory(4, &[if to == CType::Float { 0xd9 } else { 0xdd }], 3, 4, 0);
                self.float_memory(true, Register::A, 4, 0, to);
            } else {
                self.float_memory(false, Register::A, 4, 0, from);
                self.memory(
                    4,
                    &[if from == CType::Float { 0xd9 } else { 0xdd }],
                    0,
                    4,
                    0,
                );
            }
            self.scratch(false);
        } else {
            self.code.bytes.extend([prefix(from), 0x0f, 0x5a, 0xc0]); // cvtss2sd / cvtsd2ss
        }
        Ok(())
    }
}
