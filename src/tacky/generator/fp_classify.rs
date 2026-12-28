//! IEEE-754 classification by representation. All supported targets are
//! little-endian. Read the argument once, without dividing by zero, raising
//! exceptions on a signaling NaN, or rounding wider values to double.

use super::*;
use TackyBinaryOp as Op;
use TackyVal::Constant;

impl TackyGen {
    fn classification_word(&mut self, name: &str, offset: i64, ty: CType) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(TackyInstr::CopyFromOffset {
            src_name: name.to_owned(),
            offset,
            dst: dst.clone(),
        });
        dst
    }

    fn classification_op(&mut self, op: Op, left: TackyVal, right: TackyVal) -> TackyVal {
        let dst = self.fresh_tmp(CType::Int);
        self.emit(TackyInstr::Binary {
            op,
            left,
            right,
            dst: dst.clone(),
        });
        dst
    }

    pub(super) fn fp_classification(
        &mut self,
        name: &str,
        args: Vec<Exp>,
    ) -> TackyResult<(TackyVal, CType)> {
        let mut args = args;
        let arg = args
            .pop()
            .ok_or_else(|| format!("{name} requires a floating argument"))?;
        let codes = if name == "__builtin_fpclassify" {
            let mut codes = [0i64; 5];
            if args.len() != 5 {
                return Err(format!("{name} requires six arguments"));
            }
            for (slot, expr) in codes.iter_mut().zip(&args) {
                *slot = Self::eval_designator_index(expr)
                    .ok_or_else(|| format!("{name} requires integer constant class codes"))?;
            }
            Some(codes)
        } else {
            if !args.is_empty() {
                return Err(format!("{name} requires exactly one argument"));
            }
            None
        };
        let (value, from) = self.emit_exp(arg)?;
        let ty = match name {
            "__builtin_isinff" | "__builtin_isnanf" | "__builtin_signbitf" => CType::Float,
            "__builtin_isinfl" | "__builtin_isnanl" | "__builtin_signbitl" => {
                CType::long_double_for(self.target)
            }
            _ if from == CType::LongDouble => CType::long_double_for(self.target),
            _ if from == CType::Float => from,
            _ => CType::Double,
        };
        let value = self.convert_to(value, from, ty);
        let storage = self.fresh_tmp(ty);
        self.emit(TackyInstr::Copy {
            src: value,
            dst: storage.clone(),
        });
        let TackyVal::Var(storage) = storage else {
            unreachable!()
        };
        // High word offset, exponent and sign. x87's explicit integer
        // bit is excluded from the fraction, as are all padding bytes.
        let x87 = ty == CType::LongDouble && self.target.arch.is_x86();
        let (offset, exponent, sign) = match ty {
            CType::Float => (0, 0x7f80_0000, i32::MIN as i64),
            CType::LongDouble if x87 => (8, 0x7fff, 0x8000),
            CType::LongDouble => (12, 0x7fff_0000, i32::MIN as i64),
            _ => (4, 0x7ff0_0000, i32::MIN as i64),
        };
        let high = self.classification_word(
            &storage,
            offset,
            if x87 { CType::UShort } else { CType::Int },
        );
        let high = if x87 {
            self.convert_to(high, CType::UShort, CType::Int)
        } else {
            high
        };
        let signbit = |gen: &mut Self| {
            let mask = gen.classification_op(Op::BitwiseAnd, high.clone(), Constant(sign));
            gen.classification_op(Op::NotEqual, mask, Constant(0))
        };
        if name.starts_with("__builtin_signbit") {
            return Ok((signbit(self), CType::Int));
        }
        let exp = self.classification_op(Op::BitwiseAnd, high.clone(), Constant(exponent));
        if matches!(name, "__builtin_isfinite" | "__builtin_isnormal") {
            let finite = self.classification_op(Op::NotEqual, exp.clone(), Constant(exponent));
            if name == "__builtin_isfinite" {
                return Ok((finite, CType::Int));
            }
            let nonzero = self.classification_op(Op::NotEqual, exp, Constant(0));
            let normal = self.classification_op(Op::BitwiseAnd, finite, nonzero);
            return Ok((normal, CType::Int));
        }
        let special = self.classification_op(Op::Equal, exp.clone(), Constant(exponent));
        let mask = (exponent & -exponent) - 1;
        let mut fraction = self.classification_op(Op::BitwiseAnd, high.clone(), Constant(mask));
        for off in (0..offset).step_by(4) {
            let mut word = self.classification_word(&storage, off, CType::Int);
            if x87 && off == 4 {
                word = self.classification_op(Op::BitwiseAnd, word, Constant(i32::MAX as i64));
            }
            fraction = self.classification_op(Op::BitwiseOr, fraction, word);
        }
        if let Some([nan, inf, normal, subnormal, zero]) = codes {
            let empty = self.classification_op(Op::Equal, exp, Constant(0));
            let nonzero = self.classification_op(Op::NotEqual, fraction, Constant(0));
            // Choose the result for an all-ones exponent, an all-zero
            // exponent, or a normal finite number, using the caller's codes.
            let mut select = |flag: TackyVal, yes: i64, no: i64| {
                let delta = self.classification_op(Op::Mul, flag, Constant(yes.wrapping_sub(no)));
                self.classification_op(Op::Add, delta, Constant(no))
            };
            let a = select(nonzero.clone(), nan, inf);
            let b = select(nonzero, subnormal, zero);
            let mut pick = |flag, choice| {
                let delta = self.classification_op(Op::Sub, choice, Constant(normal));
                self.classification_op(Op::Mul, flag, delta)
            };
            let a = pick(special, a);
            let b = pick(empty, b);
            let both = self.classification_op(Op::Add, a, b);
            return Ok((
                self.classification_op(Op::Add, both, Constant(normal)),
                CType::Int,
            ));
        }
        let check = if name.starts_with("__builtin_isnan") {
            Op::NotEqual
        } else {
            Op::Equal
        };
        let matches = self.classification_op(check, fraction, Constant(0));
        let mut result = self.classification_op(Op::BitwiseAnd, special, matches);
        if name == "__builtin_isinf_sign" {
            let negative = signbit(self);
            let twice = self.classification_op(Op::Add, negative.clone(), negative);
            let multiplier = self.classification_op(Op::Sub, Constant(1), twice);
            result = self.classification_op(Op::Mul, result, multiplier);
        }
        Ok((result, CType::Int))
    }
}
