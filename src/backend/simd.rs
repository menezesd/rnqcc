//! Selection of instructions for vector values.
use crate::types::{Arch, CType, TackyBinaryOp as Op, TackyInstr, TackyVal, TackyVector};

/// Where selected instructions and their temporaries go.
pub(crate) trait Sink {
    fn temp(&mut self, ty: CType) -> TackyVal;
    fn emit(&mut self, instr: TackyInstr);
}

/// Selects instructions on values that live in whole 128-bit registers.
///
/// A method returns None where the target has no short sequence. It may have
/// emitted part of one by then, so the caller must be able to discard it.
pub(crate) struct Lanes<'a> {
    pub arch: Arch,
    pub sink: &'a mut dyn Sink,
}

/// Lane arrangement of a full NEON register, and of its low half.
fn neon_shape(size: i32) -> Option<(&'static str, &'static str)> {
    Some(match size {
        1 => ("16b", "8b"),
        2 => ("8h", "4h"),
        4 => ("4s", "2s"),
        8 => ("2d", "1d"),
        _ => return None,
    })
}

fn sse_suffix(size: i32) -> Option<&'static str> {
    Some(match size {
        1 => "b",
        2 => "w",
        4 => "d",
        8 => "q",
        _ => return None,
    })
}

impl Lanes<'_> {
    fn is_arm(&self) -> bool {
        self.arch == Arch::AArch64
    }

    fn put(&mut self, template: String, tied: bool, args: &[&TackyVal], ty: CType) -> TackyVal {
        let dst = self.sink.temp(ty);
        self.sink.emit(TackyInstr::Vector(Box::new(TackyVector {
            template,
            tied,
            args: args.iter().map(|&arg| arg.clone()).collect(),
            dst: dst.clone(),
        })));
        dst
    }

    /// An instruction with separate operands. SSE overwrites its first one.
    fn op(&mut self, template: String, args: &[&TackyVal]) -> TackyVal {
        let tied = !self.is_arm();
        self.put(template, tied, args, CType::Vector128)
    }

    /// An instruction that reads only its sources on either target.
    fn copy_op(&mut self, template: String, args: &[&TackyVal]) -> TackyVal {
        self.put(template, false, args, CType::Vector128)
    }

    /// A scalar held in a variable of exactly this type.
    fn scalar(&mut self, value: &TackyVal, ty: CType) -> TackyVal {
        if matches!(value, TackyVal::Var(_)) {
            return value.clone();
        }
        let dst = self.sink.temp(ty);
        self.sink.emit(TackyInstr::Copy {
            src: value.clone(),
            dst: dst.clone(),
        });
        dst
    }

    pub fn zero(&mut self) -> TackyVal {
        let template = if self.is_arm() {
            "movi %0.2d, #0"
        } else {
            "pxor %0, %0"
        };
        self.copy_op(template.into(), &[])
    }

    fn ones(&mut self) -> TackyVal {
        let template = if self.is_arm() {
            "movi %0.16b, #255"
        } else {
            "pcmpeqd %0, %0"
        };
        self.copy_op(template.into(), &[])
    }

    /// Both halves of a register from integers.
    pub fn constant(&mut self, bits: u128) -> TackyVal {
        match bits {
            0 => return self.zero(),
            u128::MAX => return self.ones(),
            _ => {}
        }
        let [low, high] = [bits as u64 as i64, (bits >> 64) as u64 as i64]
            .map(|half| self.scalar(&TackyVal::Constant(half), CType::Long));
        if self.is_arm() {
            return self.copy_op("fmov %d0, %x1\nmov %0.d[1], %x2".into(), &[&low, &high]);
        }
        let low = self.copy_op("movq %q1, %0".into(), &[&low]);
        let high = self.copy_op("movq %q1, %0".into(), &[&high]);
        self.op("punpcklqdq %2, %0".into(), &[&low, &high])
    }

    /// Every lane equal to a scalar.
    pub fn splat(&mut self, value: &TackyVal, ty: CType) -> Option<TackyVal> {
        let size = ty.size();
        let bits = match *value {
            TackyVal::Constant(c) if !ty.is_floating() => Some(c as u64),
            TackyVal::DoubleConstant(c) if ty == CType::Double => Some(c.to_bits()),
            TackyVal::DoubleConstant(c) if ty == CType::Float => {
                Some(u64::from((c as f32).to_bits()))
            }
            TackyVal::Var(_) => None,
            _ => return None,
        };
        if let Some(bits) = bits {
            let lane = u128::from(bits) & (u128::MAX >> (128 - 8 * size));
            return Some(
                self.constant((0..16 / size).fold(0, |all, i| all | lane << (8 * size * i))),
            );
        }
        let (full, _) = neon_shape(size)?;
        let letter = full.chars().last()?;
        if self.is_arm() {
            let template = if ty.is_floating() {
                format!("dup %0.{full}, %v1.{letter}[0]")
            } else if size == 8 {
                format!("dup %0.{full}, %x1")
            } else {
                format!("dup %0.{full}, %w1")
            };
            return Some(self.copy_op(template, &[value]));
        }
        Some(match (ty, size) {
            (CType::Float, _) => self.op("shufps $0, %0, %0".into(), &[value]),
            (CType::Double, _) => self.op("unpcklpd %0, %0".into(), &[value]),
            (_, 8) => {
                let low = self.copy_op("movq %q1, %0".into(), &[value]);
                self.op("punpcklqdq %0, %0".into(), &[&low])
            }
            _ => {
                let mut low = self.copy_op("movd %k1, %0".into(), &[value]);
                if size == 1 {
                    low = self.op("punpcklbw %0, %0".into(), &[&low]);
                }
                if size <= 2 {
                    low = self.copy_op("pshuflw $0, %1, %0".into(), &[&low]);
                }
                self.copy_op("pshufd $0, %1, %0".into(), &[&low])
            }
        })
    }

    /// The lowest lane as a scalar.
    pub fn first_lane(&mut self, value: &TackyVal, ty: CType) -> Option<TackyVal> {
        let template = match (self.is_arm(), ty, ty.size()) {
            (true, CType::Float, _) => "fmov %s0, %s1",
            (true, CType::Double, _) => "fmov %d0, %d1",
            (true, _, 4) => "fmov %w0, %s1",
            (true, _, 8) => "fmov %x0, %d1",
            (false, CType::Float | CType::Double, _) => "movaps %1, %0",
            (false, _, 4) => "movd %1, %k0",
            (false, _, 8) => "movq %1, %q0",
            _ => return None,
        };
        Some(self.put(template.into(), false, &[value], ty))
    }

    pub fn binary(&mut self, op: &Op, a: &TackyVal, b: &TackyVal, ty: CType) -> Option<TackyVal> {
        let size = ty.size();
        let float = ty.is_floating();
        let (full, _) = neon_shape(size)?;
        if self.is_arm() {
            let (mnemonic, shape) = match op {
                Op::Add if float => ("fadd", full),
                Op::Sub if float => ("fsub", full),
                Op::Mul if float => ("fmul", full),
                Op::Div if float => ("fdiv", full),
                Op::Add => ("add", full),
                Op::Sub => ("sub", full),
                Op::Mul if size < 8 => ("mul", full),
                Op::BitwiseAnd => ("and", "16b"),
                Op::BitwiseOr => ("orr", "16b"),
                Op::BitwiseXor => ("eor", "16b"),
                _ => return None,
            };
            return Some(self.op(
                format!("{mnemonic} %0.{shape}, %1.{shape}, %2.{shape}"),
                &[a, b],
            ));
        }
        let packed = if size == 4 { "ps" } else { "pd" };
        let suffix = sse_suffix(size)?;
        let mnemonic = match op {
            Op::Add if float => format!("add{packed}"),
            Op::Sub if float => format!("sub{packed}"),
            Op::Mul if float => format!("mul{packed}"),
            Op::Div if float => format!("div{packed}"),
            Op::Add => format!("padd{suffix}"),
            Op::Sub => format!("psub{suffix}"),
            Op::Mul if size == 2 => "pmullw".into(),
            Op::Mul if size == 4 => {
                // SSE2 multiplies only the even 32-bit lanes.
                let even = self.op("pmuludq %2, %0".into(), &[a, b]);
                let [a, b] = [a, b].map(|v| self.copy_op("pshufd $0xf5, %1, %0".into(), &[v]));
                let odd = self.op("pmuludq %2, %0".into(), &[&a, &b]);
                let [even, odd] =
                    [even, odd].map(|v| self.copy_op("pshufd $8, %1, %0".into(), &[&v]));
                return Some(self.op("punpckldq %2, %0".into(), &[&even, &odd]));
            }
            Op::BitwiseAnd => "pand".into(),
            Op::BitwiseOr => "por".into(),
            Op::BitwiseXor => "pxor".into(),
            _ => return None,
        };
        Some(self.op(format!("{mnemonic} %2, %0"), &[a, b]))
    }

    pub fn negate(&mut self, a: &TackyVal, ty: CType) -> Option<TackyVal> {
        if !ty.is_floating() {
            let zero = self.zero();
            return self.binary(&Op::Sub, &zero, a, ty);
        }
        if self.is_arm() {
            let (full, _) = neon_shape(ty.size())?;
            return Some(self.op(format!("fneg %0.{full}, %1.{full}"), &[a]));
        }
        let sign = self.splat(&TackyVal::DoubleConstant(-0.0), ty)?;
        self.binary(&Op::BitwiseXor, a, &sign, ty)
    }

    pub fn complement(&mut self, a: &TackyVal) -> Option<TackyVal> {
        if self.is_arm() {
            return Some(self.op("mvn %v0.16b, %v1.16b".into(), &[a]));
        }
        let ones = self.ones();
        self.binary(&Op::BitwiseXor, a, &ones, CType::Int)
    }

    /// All ones in every lane where the comparison holds, else zero.
    pub fn compare(&mut self, op: &Op, a: &TackyVal, b: &TackyVal, ty: CType) -> Option<TackyVal> {
        let size = ty.size();
        let (full, _) = neon_shape(size)?;
        let (op, a, b) = match op {
            Op::LessThan => (&Op::GreaterThan, b, a),
            Op::LessEqual => (&Op::GreaterEqual, b, a),
            _ => (op, a, b),
        };
        if *op == Op::NotEqual && (self.is_arm() || !ty.is_floating()) {
            let equal = self.compare(&Op::Equal, a, b, ty)?;
            return self.complement(&equal);
        }
        if self.is_arm() {
            let mnemonic = match (op, ty.is_floating(), ty.is_signed()) {
                (Op::Equal, true, _) => "fcmeq",
                (Op::GreaterThan, true, _) => "fcmgt",
                (Op::GreaterEqual, true, _) => "fcmge",
                (Op::Equal, ..) => "cmeq",
                (Op::GreaterThan, _, true) => "cmgt",
                (Op::GreaterEqual, _, true) => "cmge",
                (Op::GreaterThan, ..) => "cmhi",
                (Op::GreaterEqual, ..) => "cmhs",
                _ => return None,
            };
            let template = format!("{mnemonic} %v0.{full}, %v1.{full}, %v2.{full}");
            return Some(self.op(template, &[a, b]));
        }
        if ty.is_floating() {
            let packed = if size == 4 { "ps" } else { "pd" };
            // Only "less than" forms exist.
            let (mnemonic, a, b) = match op {
                Op::Equal => ("cmpeq", a, b),
                Op::NotEqual => ("cmpneq", a, b),
                Op::GreaterThan => ("cmplt", b, a),
                Op::GreaterEqual => ("cmple", b, a),
                _ => return None,
            };
            return Some(self.op(format!("{mnemonic}{packed} %2, %0"), &[a, b]));
        }
        if size == 8 {
            return None;
        }
        let suffix = sse_suffix(size)?;
        match op {
            Op::Equal => Some(self.op(format!("pcmpeq{suffix} %2, %0"), &[a, b])),
            Op::GreaterThan if ty.is_signed() => {
                Some(self.op(format!("pcmpgt{suffix} %2, %0"), &[a, b]))
            }
            Op::GreaterThan => {
                // Move the unsigned range onto the signed one.
                let bits = 8 * size;
                let sign = (0..128 / bits).fold(0, |all, i| all | 1 << (bits * i + bits - 1));
                let sign = self.constant(sign);
                let a = self.binary(&Op::BitwiseXor, a, &sign, ty)?;
                let b = self.binary(&Op::BitwiseXor, b, &sign, ty)?;
                Some(self.op(format!("pcmpgt{suffix} %2, %0"), &[&a, &b]))
            }
            Op::GreaterEqual => {
                let less = self.compare(&Op::GreaterThan, b, a, ty)?;
                self.complement(&less)
            }
            _ => None,
        }
    }

    /// Shift every lane by the same constant.
    pub fn shift(&mut self, left: bool, a: &TackyVal, count: i64, ty: CType) -> Option<TackyVal> {
        let size = ty.size();
        if ty.is_floating() || !(0..i64::from(size) * 8).contains(&count) {
            return None;
        }
        if count == 0 {
            return Some(a.clone());
        }
        let (full, _) = neon_shape(size)?;
        if self.is_arm() {
            let mnemonic = match (left, ty.is_signed()) {
                (true, _) => "shl",
                (false, true) => "sshr",
                (false, false) => "ushr",
            };
            return Some(self.op(format!("{mnemonic} %0.{full}, %1.{full}, #{count}"), &[a]));
        }
        let mnemonic = match (left, ty.is_signed()) {
            (true, _) => "psll",
            (false, true) if size < 8 => "psra",
            (false, false) => "psrl",
            _ => return None,
        };
        if size == 1 {
            return None;
        }
        let suffix = sse_suffix(size)?;
        Some(self.op(format!("{mnemonic}{suffix} ${count}, %0"), &[a]))
    }

    /// Widen integer lanes to twice their size, as a low and a high register.
    pub fn extend(&mut self, a: &TackyVal, size: i32, signed: bool) -> Option<[TackyVal; 2]> {
        let (full, half) = neon_shape(size)?;
        let (wide, _) = neon_shape(size * 2)?;
        if self.is_arm() {
            let sign = if signed { 's' } else { 'u' };
            return Some([
                self.op(format!("{sign}shll %0.{wide}, %1.{half}, #0"), &[a]),
                self.op(format!("{sign}shll2 %0.{wide}, %1.{full}, #0"), &[a]),
            ]);
        }
        let from = sse_suffix(size)?;
        let to = sse_suffix(size * 2)?;
        let pair = match size {
            1 => "bw",
            2 => "wd",
            _ => "dq",
        };
        if signed && size < 4 {
            // Put the lane in the top half and shift its sign down.
            return Some(["l", "h"].map(|end| {
                let top = self.op(format!("punpck{end}{pair} %0, %0"), &[a]);
                self.op(format!("psra{to} ${}, %0", 8 * size), &[&top])
            }));
        }
        let zero = self.zero();
        let upper = if signed {
            self.op(format!("pcmpgt{from} %2, %0"), &[&zero, a])
        } else {
            zero
        };
        Some(["l", "h"].map(|end| self.op(format!("punpck{end}{pair} %2, %0"), &[a, &upper])))
    }

    /// Keep the low half of every integer lane in a pair of registers.
    pub fn truncate(&mut self, pair: [&TackyVal; 2], size: i32) -> Option<TackyVal> {
        let (narrow, _) = neon_shape(size / 2)?;
        if self.is_arm() {
            return Some(self.op(format!("uzp1 %0.{narrow}, %1.{narrow}, %2.{narrow}"), &pair));
        }
        match size {
            8 => Some(self.op("shufps $0x88, %2, %0".into(), &pair)),
            4 => {
                // Sign-extended words survive the saturating pack.
                let [a, b] = pair.map(|v| {
                    let top = self.op("pslld $16, %0".into(), &[v]);
                    self.op("psrad $16, %0".into(), &[&top])
                });
                Some(self.op("packssdw %2, %0".into(), &[&a, &b]))
            }
            2 => {
                let mask = self.constant(u128::MAX / 0xffff * 0xff);
                let [a, b] = pair.map(|v| self.op("pand %2, %0".into(), &[v, &mask]));
                Some(self.op("packuswb %2, %0".into(), &[&a, &b]))
            }
            _ => None,
        }
    }

    /// The double-width products of integer lanes.
    pub fn widening_mul(
        &mut self,
        a: &TackyVal,
        b: &TackyVal,
        size: i32,
        signed: bool,
    ) -> Option<[TackyVal; 2]> {
        let (full, half) = neon_shape(size)?;
        if self.is_arm() {
            if size > 4 {
                return None;
            }
            let (wide, _) = neon_shape(size * 2)?;
            let sign = if signed { 's' } else { 'u' };
            return Some([
                self.op(
                    format!("{sign}mull %0.{wide}, %1.{half}, %2.{half}"),
                    &[a, b],
                ),
                self.op(
                    format!("{sign}mull2 %0.{wide}, %1.{full}, %2.{full}"),
                    &[a, b],
                ),
            ]);
        }
        match size {
            1 => {
                let a = self.extend(a, 1, signed)?;
                let b = self.extend(b, 1, signed)?;
                Some([0, 1].map(|i| self.op("pmullw %2, %0".into(), &[&a[i], &b[i]])))
            }
            2 => {
                let low = self.op("pmullw %2, %0".into(), &[a, b]);
                let sign = if signed { "" } else { "u" };
                let high = self.op(format!("pmulh{sign}w %2, %0"), &[a, b]);
                Some(["l", "h"].map(|end| self.op(format!("punpck{end}wd %2, %0"), &[&low, &high])))
            }
            _ => None,
        }
    }

    /// Convert lanes between a 32- or 64-bit integer and a floating type of
    /// the same size.
    pub fn convert_same_size(&mut self, a: &TackyVal, from: CType, to: CType) -> Option<TackyVal> {
        let (full, _) = neon_shape(to.size())?;
        let mnemonic = match (from.is_floating(), self.is_arm()) {
            (false, true) if from.is_signed() => "scvtf",
            (false, true) => "ucvtf",
            (true, true) if to.is_signed() => "fcvtzs",
            (true, true) => "fcvtzu",
            (false, false) if from == CType::Int && to == CType::Float => "cvtdq2ps",
            (true, false) if from == CType::Float && to == CType::Int => "cvttps2dq",
            _ => return None,
        };
        let template = if self.is_arm() {
            format!("{mnemonic} %0.{full}, %1.{full}")
        } else {
            format!("{mnemonic} %1, %0")
        };
        Some(self.copy_op(template, &[a]))
    }

    /// Convert four 32-bit lanes to two registers of doubles.
    pub fn widen_to_double(&mut self, a: &TackyVal, from: CType) -> Option<[TackyVal; 2]> {
        if self.is_arm() {
            if from == CType::Float {
                return Some([
                    self.op("fcvtl %0.2d, %1.2s".into(), &[a]),
                    self.op("fcvtl2 %0.2d, %1.4s".into(), &[a]),
                ]);
            }
            let wide = self.extend(a, 4, from.is_signed())?;
            let ty = if from.is_signed() {
                CType::Long
            } else {
                CType::ULong
            };
            let [low, high] = wide.map(|v| self.convert_same_size(&v, ty, CType::Double));
            return Some([low?, high?]);
        }
        let mnemonic = match from {
            CType::Float => "cvtps2pd",
            CType::Int => "cvtdq2pd",
            _ => return None,
        };
        let high = self.copy_op("pshufd $0xee, %1, %0".into(), &[a]);
        Some([a, &high].map(|v| self.copy_op(format!("{mnemonic} %1, %0"), &[v])))
    }

    /// Convert two registers of doubles to four 32-bit lanes.
    pub fn narrow_from_double(&mut self, pair: [&TackyVal; 2], to: CType) -> Option<TackyVal> {
        if self.is_arm() {
            if to == CType::Float {
                let low = self.op("fcvtn %0.2s, %1.2d".into(), &[pair[0]]);
                return Some(self.put(
                    "fcvtn2 %0.4s, %2.2d".into(),
                    true,
                    &[&low, pair[1]],
                    CType::Vector128,
                ));
            }
            let wide = if to.is_signed() {
                CType::Long
            } else {
                CType::ULong
            };
            let [low, high] = pair.map(|v| self.convert_same_size(v, CType::Double, wide));
            return self.truncate([&low?, &high?], 8);
        }
        let mnemonic = match to {
            CType::Float => "cvtpd2ps",
            CType::Int => "cvttpd2dq",
            _ => return None,
        };
        let [low, high] = pair.map(|v| self.copy_op(format!("{mnemonic} %1, %0"), &[v]));
        Some(self.op("punpcklqdq %2, %0".into(), &[&low, &high]))
    }

    /// Combine all lanes with an associative operation.
    pub fn reduce(&mut self, op: &Op, a: &TackyVal, ty: CType) -> Option<TackyVal> {
        let mut all = a.clone();
        let mut bytes = 8;
        while bytes >= ty.size() {
            let template = match (self.is_arm(), bytes) {
                (true, _) => format!("ext %0.16b, %1.16b, %1.16b, #{bytes}"),
                (false, 8) => "pshufd $0xee, %1, %0".into(),
                (false, 4) => "pshufd $0x55, %1, %0".into(),
                _ => return None,
            };
            let other = self.copy_op(template, &[&all]);
            all = self.binary(op, &all, &other, ty)?;
            bytes /= 2;
        }
        self.first_lane(&all, ty)
    }
}
