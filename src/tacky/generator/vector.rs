//! Lower explicit vector builtins, evaluating each input once.

use super::*;
use crate::backend::aarch64::neon;

impl TackyGen {
    pub(super) fn neon_intrinsic(
        &mut self,
        name: &str,
        mut args: Vec<Exp>,
    ) -> TackyResult<(TackyVal, CType)> {
        let constant = |args: &mut Vec<Exp>| {
            args.pop()
                .as_ref()
                .and_then(Self::eval_designator_index)
                .ok_or_else(|| format!("expected immediate argument for __builtin_neon_{name}"))
        };
        let tag = constant(&mut args)?;
        let imm = if neon::has_immediate(name) {
            constant(&mut args)?
        } else {
            0
        };
        let plan = neon::select(name, tag, imm)?;
        if args.len() != plan.inputs.len() {
            return Err(format!(
                "wrong number of operands for __builtin_neon_{name}"
            ));
        }
        let mut operands = Vec::new();
        let mem = |val| TackyAsmOperand {
            name: None,
            kind: TackyAsmOperandKind::Mem,
            val,
            tied_to: None,
            early_clobber: false,
        };
        let result = if plan.result_bytes > 0 {
            let ft = FullType::Vector {
                elem: Box::new(FullType::Scalar(CType::SChar)),
                lanes: plan.result_bytes,
                complex: false,
            };
            let tmp = self.fresh_tmp_full(&ft);
            operands.push(mem(self.get_struct_addr(tmp.clone())));
            (tmp, ft.to_ctype())
        } else {
            (TackyVal::Constant(0), CType::Void)
        };
        for (arg, bytes) in args.into_iter().zip(plan.inputs) {
            let (value, ty) = self.emit_exp(arg)?;
            let ptr = if bytes == 0 {
                if ty != CType::Pointer {
                    return Err(format!(
                        "expected pointer operand for __builtin_neon_{name}"
                    ));
                }
                value
            } else {
                let ft = self.val_full_type(&value);
                if !ft.is_vector() || ft.byte_size_with(&self.struct_defs) != bytes {
                    return Err(format!(
                        "expected {bytes}-byte vector for __builtin_neon_{name}, got {ft:?}"
                    ));
                }
                self.get_struct_addr(value)
            };
            operands.push(mem(ptr));
        }
        let mut clobbers: Vec<_> = (16..16 + plan.registers).map(|n| format!("v{n}")).collect();
        clobbers.push("memory".into());
        self.emit(TackyInstr::InlineAsm(Box::new(TackyInlineAsm {
            precise_clobbers: true,
            template: plan.template,
            operands,
            num_outputs: 1,
            clobbers,
            basic: false,
        })));
        Ok(result)
    }

    pub(super) fn shuffle_vector(&mut self, args: Vec<Exp>) -> TackyResult<(TackyVal, CType)> {
        if args.len() < 3 || !(args.len() - 2).is_power_of_two() {
            return Err(
                "__builtin_shufflevector expects two vectors and a power-of-two number of indices"
                    .into(),
            );
        }
        let mut args = args.into_iter();
        let left = args.next().unwrap();
        let right = args.next().unwrap();
        let ft = self.typeof_exp(&left);
        let FullType::Vector {
            elem,
            lanes,
            complex: false,
        } = &ft
        else {
            return Err("__builtin_shufflevector expects vector inputs".into());
        };
        if self.typeof_exp(&right) != ft {
            return Err("__builtin_shufflevector input types must match".into());
        }
        let elem_size = elem.byte_size_with(&self.struct_defs);
        let (a, _) = self.emit_exp(left)?;
        let (b, _) = self.emit_exp(right)?;
        let result_type = FullType::Vector {
            elem: elem.clone(),
            lanes: args.len(),
            complex: false,
        };
        let result = self.fresh_tmp_full(&result_type);
        let TackyVal::Var(ref dst_name) = result else {
            unreachable!()
        };
        for (out, index) in args.enumerate() {
            let lane = Self::eval_designator_index(&index)
                .ok_or("__builtin_shufflevector indices must be integer constants")?;
            if lane < -1 || lane >= (lanes * 2) as i64 {
                return Err(format!("__builtin_shufflevector lane {lane} out of bounds"));
            }
            // -1 leaves a lane unspecified. Use a deterministic zero.
            let src = if lane == -1 {
                self.convert_to(TackyVal::Constant(0), CType::Int, elem.to_ctype())
            } else {
                let input = if (lane as usize) < *lanes { &a } else { &b };
                let TackyVal::Var(src_name) = input else {
                    return Err("expected addressable vector".into());
                };
                let value = self.fresh_tmp(elem.to_ctype());
                self.emit(TackyInstr::CopyFromOffset {
                    src_name: src_name.clone(),
                    offset: ((lane as usize % lanes) * elem_size) as i64,
                    dst: value.clone(),
                });
                value
            };
            self.emit(TackyInstr::CopyToOffset {
                src,
                dst_name: dst_name.clone(),
                offset: (out * elem_size) as i64,
            });
        }
        Ok((result, elem.to_ctype()))
    }
}
