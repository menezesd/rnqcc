//! TACKY lowering for function calls, expressions, and statements.
//! Continuation of `impl TackyGen` (see mod.rs).

use super::*;

// One naturally sized access within a packed field. Offsets count
// bytes in memory and shifts count bits in the field's logical value.
struct FieldPart {
    offset: usize,
    ty: CType,
    skip: u8,
    shift: u8,
    width: u8,
}

fn field_parts(mem: &StructMember, width: u8) -> impl Iterator<Item = FieldPart> + '_ {
    let mut consumed = 0;
    std::iter::from_fn(move || loop {
        if consumed == mem.size {
            return None;
        }
        let ty = match mem.size - consumed {
            1 => CType::UChar,
            2..=3 => CType::UShort,
            4..=7 => CType::UInt,
            _ => CType::ULong,
        };
        let size = ty.size() as usize;
        let offset = if mem.reverse_storage_order {
            mem.size - consumed - size
        } else {
            consumed
        };
        let start = consumed * 8;
        consumed += size;
        let first = start.max(mem.bit_offset as usize);
        let end = (consumed * 8).min(mem.bit_offset as usize + width as usize);
        if end <= first {
            continue;
        }
        return Some(FieldPart {
            offset,
            ty,
            skip: (first - start) as u8,
            shift: (first - mem.bit_offset as usize) as u8,
            width: (end - first) as u8,
        });
    })
}

/// The fallback value of a constant query is valid in a static initializer,
/// but a parameter may become constant after inlining in an ordinary branch.
fn contains_constant_query(exp: &Exp) -> bool {
    match exp {
        Exp::FunctionCall(name, _) | Exp::ImplicitFunctionCall(name, _) => {
            name == "__builtin_constant_p"
        }
        Exp::Cast(_, _, arg) | Exp::Unary(_, arg) => contains_constant_query(arg),
        Exp::Binary(_, a, b) | Exp::Comma(a, b) => {
            contains_constant_query(a) || contains_constant_query(b)
        }
        Exp::Conditional(c, a, b) => {
            contains_constant_query(c) || contains_constant_query(a) || contains_constant_query(b)
        }
        _ => false,
    }
}

impl TackyGen {
    fn emit_frame_address(&mut self, depth: u8, return_address: bool) -> (TackyVal, CType) {
        let ptr = Self::void_pointer_type();
        let mut frame = self.fresh_tmp_full(&ptr);
        self.emit(TackyInstr::FrameAddress { dst: frame.clone() });
        // The saved FP and return PC are consecutive pointer-sized slots.
        // RISC-V points past the pair, x86 and AArch64 point at its start.
        let base = if self.target.arch == Arch::Riscv64 {
            -2
        } else {
            0
        };
        let links = std::iter::repeat_n(base, usize::from(depth));
        for slot in links.chain(return_address.then_some(base + 1)) {
            if slot != 0 {
                let addr = self.fresh_tmp_full(&ptr);
                self.emit(TackyInstr::AddPtr {
                    ptr: frame,
                    index: TackyVal::Constant(slot),
                    scale: crate::target::pointer_size() as i64,
                    dst: addr.clone(),
                });
                frame = addr;
            }
            let next = self.fresh_tmp_full(&ptr);
            self.emit(TackyInstr::Load {
                src_ptr: frame,
                dst: next.clone(),
                volatile: false,
            });
            frame = next;
        }
        (frame, CType::Pointer)
    }

    pub(super) fn emit_function_call(
        &mut self,
        name: String,
        args: Vec<Exp>,
        no_visible_prototype: bool,
    ) -> TackyResult<(TackyVal, CType)> {
        if let Some(template) = super::simd::template(&name) {
            return self.simd_intrinsic(&name, &template, args);
        }
        if name == "__builtin_shufflevector" {
            return self.shuffle_vector(args);
        }
        if self.target.arch == Arch::AArch64 {
            if let Some(op) = name
                .strip_prefix("__builtin_neon_")
                .filter(|op| crate::backend::aarch64::neon::supports(op))
            {
                return self.neon_intrinsic(op, args);
            }
        }
        if name == "__builtin_constant_p" {
            // Retain a query on a plain, nonvolatile parameter without
            // evaluating the operand or materializing any memory access.
            if self.defer_intrinsics {
                if let [Exp::Var(n)] = args.as_slice() {
                    if self.current_function_params.contains(n)
                        && !self.volatile_objects.contains(n)
                        && matches!(
                            self.var_types.get(n),
                            Some(
                                CType::Bool
                                    | CType::Char
                                    | CType::UnsignedPlainChar
                                    | CType::SChar
                                    | CType::UChar
                                    | CType::Short
                                    | CType::UShort
                                    | CType::Int
                                    | CType::UInt
                                    | CType::Long
                                    | CType::ULong
                            )
                        )
                    {
                        let result = self.fresh_tmp(CType::Int);
                        self.emit(TackyInstr::Unary {
                            op: TackyUnaryOp::IsConstant,
                            src: TackyVal::Var(n.clone()),
                            dst: result.clone(),
                        });
                        return Ok((result, CType::Int));
                    }
                }
            }
            return Ok((TackyVal::Constant(0), CType::Int));
        }
        if self.target.arch == Arch::AArch64
            && matches!(name.as_str(), "__builtin_fma" | "__builtin_fmaf")
        {
            if args.len() != 3 {
                return Err(format!("{name} requires three arguments"));
            }
            let ty = if name == "__builtin_fma" {
                CType::Double
            } else {
                CType::Float
            };
            let dst = self.fresh_tmp(ty);
            let fp = |val| TackyAsmOperand {
                name: None,
                kind: TackyAsmOperandKind::Fp,
                val,
                tied_to: None,
                early_clobber: false,
            };
            let mut operands = vec![fp(dst.clone())];
            for arg in args {
                let (value, from) = self.emit_exp(arg)?;
                let value = self.convert_to(value, from, ty);
                operands.push(fp(value));
            }
            // Explicit fma requires a single rounding, including at -O0.
            self.emit(TackyInstr::InlineAsm(Box::new(TackyInlineAsm {
                precise_clobbers: true,
                template: "fmadd %0, %1, %2, %3".into(),
                operands,
                num_outputs: 1,
                clobbers: vec![],
                basic: false,
            })));
            return Ok((dst, ty));
        }
        if name == "__builtin_flt_rounds" && !args.is_empty() {
            return Err("__builtin_flt_rounds requires no arguments".to_string());
        }
        let typed_overflow = name
            .strip_prefix("__builtin_")
            .and_then(|typed| typed.strip_suffix("_overflow"))
            .and_then(|stem| stem.split_at_checked(1))
            .filter(|(signedness, _)| matches!(*signedness, "s" | "u"));
        if let Some((signedness, rest)) = typed_overflow {
            let operation = ["add", "sub", "mul"]
                .into_iter()
                .find_map(|op| rest.strip_prefix(op).map(|suffix| (op, suffix)));
            if let Some((op, suffix @ ("" | "l" | "ll"))) = operation {
                if args.len() != 3 {
                    return Err(format!("{name} requires three arguments"));
                }
                let ty = match (signedness, suffix) {
                    ("s", "") => CType::Int,
                    ("u", "") => CType::UInt,
                    ("s", _) => CType::Long,
                    _ => CType::ULong,
                };
                match self.typeof_exp(&args[2]) {
                    FullType::Pointer(inner) if inner.to_ctype() == ty => {}
                    _ => return Err(format!("{name} requires a pointer to its result type")),
                }
                let mut converted = args;
                for arg in &mut converted[..2] {
                    *arg = Exp::Cast(ty, None, Box::new(arg.clone()));
                }
                return self.emit_function_call(
                    format!("__builtin_{op}_overflow"),
                    converted,
                    false,
                );
            }
        }
        if let Some(inlined) = self.expand_inline_va_arg_pack_call(&name, &args) {
            return self.emit_exp(inlined);
        }
        self.emit_nested_capture_updates(&name);
        if name == "__builtin_apply_args" && args.is_empty() {
            let dst = self.fresh_tmp_full(&Self::void_pointer_type());
            self.emit(TackyInstr::FrameAddress { dst: dst.clone() });
            return Ok((dst, CType::Pointer));
        }
        if name == "__builtin_apply" && args.len() == 3 {
            let Some(target) = Self::builtin_apply_target_name(&args[0]) else {
                return Err("__builtin_apply requires a direct function target".to_string());
            };
            if !matches!(&args[1], Exp::FunctionCall(inner, inner_args) | Exp::ImplicitFunctionCall(inner, inner_args)
                if inner == "__builtin_apply_args" && inner_args.is_empty())
            {
                let dst = self.fresh_tmp_full(&Self::void_pointer_type());
                self.emit(TackyInstr::Copy {
                    src: TackyVal::Constant(0),
                    dst: dst.clone(),
                });
                return Ok((dst, CType::Pointer));
            }
            let forwarded_args = self
                .current_function_params
                .iter()
                .cloned()
                .map(Exp::Var)
                .collect();
            let _ = self.emit_function_call(target, forwarded_args, false)?;
            let dst = self.fresh_tmp_full(&Self::void_pointer_type());
            self.emit(TackyInstr::Copy {
                src: TackyVal::Constant(0),
                dst: dst.clone(),
            });
            return Ok((dst, CType::Pointer));
        }
        if matches!(
            name.as_str(),
            "__builtin_frame_address" | "__builtin_return_address"
        ) {
            let [level] = args.as_slice() else {
                return Err(format!("{name} requires one argument"));
            };
            // Bound the number of loads emitted even for a huge integer literal.
            let depth = eval_static_integer_constant_exp_with_context(
                level,
                &self.struct_defs,
                &self.full_types,
            )
            .and_then(|v| u8::try_from(v.value).ok())
            .ok_or_else(|| format!("{name} requires a constant frame depth in 0..=255"))?;
            return Ok(self.emit_frame_address(depth, name == "__builtin_return_address"));
        }
        if name == "__builtin_extract_return_addr" && args.len() == 1 {
            let Some(arg_exp) = args.into_iter().next() else {
                return Err("__builtin_extract_return_addr requires an argument".to_string());
            };
            let (arg, arg_type) = self.emit_exp(arg_exp)?;
            let converted = self.convert_to(arg, arg_type, CType::Pointer);
            return Ok((converted, CType::Pointer));
        }
        if args.len() == 1 {
            if let Some((kind, width)) = BitBuiltinKind::parse(&name, self.target.arch.is_ilp32()) {
                let Some(arg_exp) = args.into_iter().next() else {
                    return Err(format!("{} requires an argument", name));
                };
                return self.emit_bit_builtin(
                    kind,
                    if width == 32 {
                        CType::UInt
                    } else {
                        CType::ULong
                    },
                    width,
                    arg_exp,
                );
            }
        }
        if matches!(
            name.as_str(),
            "__builtin_conjf" | "__builtin_conj" | "__builtin_conjl"
        ) && args.len() == 1
        {
            let Some(arg_exp) = args.into_iter().next() else {
                return Err(format!("{} requires an argument", name));
            };
            if self.typeof_exp(&arg_exp).is_complex() {
                return self.emit_unary(UnaryOp::Complement, arg_exp);
            }
            return self.emit_exp(arg_exp);
        }
        if matches!(
            name.as_str(),
            "__builtin_inf"
                | "__builtin_inff"
                | "__builtin_infl"
                | "__builtin_huge_val"
                | "__builtin_huge_valf"
                | "__builtin_huge_vall"
        ) && args.is_empty()
        {
            let ret_type = match name.as_str() {
                "__builtin_inff" | "__builtin_huge_valf" => CType::Float,
                "__builtin_infl" | "__builtin_huge_vall" => CType::long_double_for(self.target),
                _ => CType::Double,
            };
            let raw_inf = self.fresh_tmp(CType::Double);
            self.emit(TackyInstr::Copy {
                src: TackyVal::DoubleConstant(f64::INFINITY),
                dst: raw_inf.clone(),
            });
            let dst = self.convert_to(raw_inf, CType::Double, ret_type);
            return Ok((dst, ret_type));
        }
        if matches!(
            name.as_str(),
            "__builtin_nan"
                | "__builtin_nanf"
                | "__builtin_nanl"
                | "__builtin_nans"
                | "__builtin_nansf"
                | "__builtin_nansl"
        ) && args.len() == 1
        {
            let ret_type = match name.as_str() {
                "__builtin_nanf" | "__builtin_nansf" => CType::Float,
                "__builtin_nanl" | "__builtin_nansl" => CType::long_double_for(self.target),
                _ => CType::Double,
            };
            // The tag string only selects a NaN payload; a quiet NaN is returned.
            let raw_nan = self.fresh_tmp(CType::Double);
            self.emit(TackyInstr::Copy {
                src: TackyVal::DoubleConstant(f64::NAN),
                dst: raw_nan.clone(),
            });
            let dst = self.convert_to(raw_nan, CType::Double, ret_type);
            return Ok((dst, ret_type));
        }
        if matches!(
            name.as_str(),
            "__builtin_isinf"
                | "__builtin_isinff"
                | "__builtin_isinfl"
                | "__builtin_isnan"
                | "__builtin_isnanf"
                | "__builtin_isnanl"
                | "__builtin_signbit"
                | "__builtin_signbitf"
                | "__builtin_signbitl"
                | "__builtin_isinf_sign"
                | "__builtin_isnormal"
                | "__builtin_isfinite"
                | "__builtin_fpclassify"
        ) {
            return self.fp_classification(&name, args);
        }
        if name == "__builtin_shuffle" && args.len() == 2 {
            let src_exp = args[0].clone();
            let mask_exp = args[1].clone();
            let src_ft = self.typeof_exp(&src_exp);
            let FullType::Vector { elem, lanes, .. } = src_ft.clone() else {
                return Err("__builtin_shuffle requires a vector source".to_string());
            };
            let elem_type = elem.to_ctype();
            let elem_size = elem.byte_size_with(&self.struct_defs);
            let result = self.fresh_tmp_full(&src_ft);
            let TackyVal::Var(result_name) = result.clone() else {
                return Err("__builtin_shuffle result must be addressable".to_string());
            };
            self.zero_init_local(&result_name, src_ft.byte_size_with(&self.struct_defs));
            for lane in 0..lanes {
                let (mask_val, mask_type) =
                    self.emit_subscript(mask_exp.clone(), Exp::Constant(lane as i64))?;
                let mut index = self.convert_to(mask_val, mask_type, CType::Long);
                if lanes.is_power_of_two() {
                    let masked = self.fresh_tmp(CType::Long);
                    self.emit(TackyInstr::Binary {
                        op: TackyBinaryOp::BitwiseAnd,
                        left: index,
                        right: TackyVal::Constant((lanes - 1) as i64),
                        dst: masked.clone(),
                    });
                    index = masked;
                }
                let index_name = match index {
                    TackyVal::Var(name) => name,
                    other => {
                        let tmp = self.fresh_tmp(CType::Long);
                        self.emit(TackyInstr::Copy {
                            src: other,
                            dst: tmp.clone(),
                        });
                        match tmp {
                            TackyVal::Var(name) => name,
                            _ => {
                                return Err(
                                    "internal error: expected temporary variable".to_string()
                                )
                            }
                        }
                    }
                };
                let (src_ptr, _, _) =
                    self.emit_subscript_addr(src_exp.clone(), Exp::Var(index_name))?;
                let lane_val = self.fresh_tmp(elem_type);
                self.emit(TackyInstr::Load {
                    volatile: false,
                    src_ptr,
                    dst: lane_val.clone(),
                });
                self.emit(TackyInstr::CopyToOffset {
                    src: lane_val,
                    dst_name: result_name.clone(),
                    offset: Self::checked_offset(
                        0,
                        lane.checked_mul(elem_size)
                            .ok_or_else(|| "vector lane offset is too large".to_string())?,
                        "vector lane",
                    )?,
                });
            }
            return Ok((result, src_ft.to_ctype()));
        }
        if name == "__builtin_setjmp" && args.len() == 1 {
            let (buf, buf_ty) = self.emit_exp(args[0].clone())?;
            let buf = self.convert_to(buf, buf_ty, CType::Pointer);
            let dst = self.fresh_tmp(CType::Int);
            let label = self.fresh_label("builtin_setjmp_resume");
            let end_label = self.fresh_label("builtin_setjmp_end");
            self.emit(TackyInstr::BuiltinSetjmp {
                buf,
                dst: dst.clone(),
                label,
                end_label,
            });
            return Ok((dst, CType::Int));
        }
        if name == "__builtin_longjmp" && args.len() == 2 {
            let (buf, buf_ty) = self.emit_exp(args[0].clone())?;
            let buf = self.convert_to(buf, buf_ty, CType::Pointer);
            let (value, value_ty) = self.emit_exp(args[1].clone())?;
            let value = self.convert_to(value, value_ty, CType::Int);
            self.emit(TackyInstr::BuiltinLongjmp { buf, value });
            return Ok((TackyVal::Constant(0), CType::Void));
        }
        if (self.target == Target::aarch64_linux() || self.target.arch == Arch::X86_64)
            && !args.is_empty()
        {
            let source = match name.as_str() {
                "__builtin_va_start" | "__builtin_c23_va_start" => {
                    let dst = self.fresh_tmp(CType::Pointer);
                    self.emit(TackyInstr::VaStart { dst: dst.clone() });
                    Some(dst)
                }
                "__builtin_va_copy" | "__va_copy" if args.len() == 2 => {
                    Some(self.va_address(args[1].clone())?)
                }
                _ => None,
            };
            if let Some(src) = source {
                let dst = self.va_address(args[0].clone())?;
                self.emit_struct_copy_ptr_to_ptr(
                    src,
                    dst,
                    if self.target.arch == Arch::X86_64 {
                        24
                    } else {
                        32
                    },
                );
                return Ok((TackyVal::Constant(0), CType::Void));
            }
        }
        if matches!(
            name.as_str(),
            "__builtin_va_start" | "__builtin_c23_va_start"
        ) && !args.is_empty()
        {
            match &args[0] {
                Exp::Var(ap_name) => {
                    self.emit(TackyInstr::VaStart {
                        dst: TackyVal::Var(ap_name.clone()),
                    });
                }
                _ => {
                    let Some((ap_addr, _, _)) = self.scalar_lvalue_address(args[0].clone())? else {
                        return Err("__builtin_va_start requires a va_list object".to_string());
                    };
                    let current = self.fresh_tmp(CType::Pointer);
                    self.emit(TackyInstr::VaStart {
                        dst: current.clone(),
                    });
                    self.emit(TackyInstr::Store {
                        volatile: false,
                        src: current,
                        dst_ptr: ap_addr,
                    });
                }
            }
            return Ok((TackyVal::Constant(0), CType::Void));
        }
        if matches!(name.as_str(), "__builtin_va_copy" | "__va_copy") && args.len() == 2 {
            let (src, _) = self.emit_exp(args[1].clone())?;
            match &args[0] {
                Exp::Var(dst_name) => {
                    self.emit(TackyInstr::Copy {
                        src,
                        dst: TackyVal::Var(dst_name.clone()),
                    });
                }
                _ => {
                    let Some((dst_addr, _, _)) = self.scalar_lvalue_address(args[0].clone())?
                    else {
                        return Err("__builtin_va_copy requires a va_list destination".to_string());
                    };
                    self.emit(TackyInstr::Store {
                        volatile: false,
                        src,
                        dst_ptr: dst_addr,
                    });
                }
            }
            return Ok((TackyVal::Constant(0), CType::Void));
        }
        if name == "__builtin___CFStringMakeConstantString" {
            let [Exp::StringLiteral(text)] = args.as_slice() else {
                return Err(
                    "__builtin___CFStringMakeConstantString needs a string literal".to_string(),
                );
            };
            let label = self.make_cfstring_constant(text);
            let dst = self.fresh_tmp_full(&Self::void_pointer_type());
            self.emit(TackyInstr::GetAddress {
                src: TackyVal::Var(label),
                dst: dst.clone(),
            });
            return Ok((dst, CType::Pointer));
        }
        if let Some(width) = match name.as_str() {
            "__builtin_bitreverse8" => Some(8u32),
            "__builtin_bitreverse16" => Some(16),
            "__builtin_bitreverse32" => Some(32),
            "__builtin_bitreverse64" => Some(64),
            _ => None,
        } {
            let [arg] = args.as_slice() else {
                return Err(format!("{name} requires one argument"));
            };
            let (value, value_ty) = self.emit_exp(arg.clone())?;
            let mut value = self.convert_to(value, value_ty, CType::ULong);
            // Swap ever larger bit groups across the 64-bit word, then shift the
            // reversed low `width` bits back down.
            const STEPS: [(i64, u64); 6] = [
                (1, 0x5555_5555_5555_5555),
                (2, 0x3333_3333_3333_3333),
                (4, 0x0f0f_0f0f_0f0f_0f0f),
                (8, 0x00ff_00ff_00ff_00ff),
                (16, 0x0000_ffff_0000_ffff),
                (32, 0x0000_0000_ffff_ffff),
            ];
            for (shift, mask) in STEPS {
                let mask = TackyVal::Constant(mask as i64);
                let high = self.fresh_tmp(CType::ULong);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::ShiftRight,
                    left: value.clone(),
                    right: TackyVal::Constant(shift),
                    dst: high.clone(),
                });
                let high_masked = self.fresh_tmp(CType::ULong);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::BitwiseAnd,
                    left: high,
                    right: mask.clone(),
                    dst: high_masked.clone(),
                });
                let low = self.fresh_tmp(CType::ULong);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::BitwiseAnd,
                    left: value,
                    right: mask,
                    dst: low.clone(),
                });
                let low_shifted = self.fresh_tmp(CType::ULong);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::ShiftLeft,
                    left: low,
                    right: TackyVal::Constant(shift),
                    dst: low_shifted.clone(),
                });
                let combined = self.fresh_tmp(CType::ULong);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::BitwiseOr,
                    left: high_masked,
                    right: low_shifted,
                    dst: combined.clone(),
                });
                value = combined;
            }
            if width < 64 {
                let shifted = self.fresh_tmp(CType::ULong);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::ShiftRight,
                    left: value,
                    right: TackyVal::Constant(i64::from(64 - width)),
                    dst: shifted.clone(),
                });
                value = shifted;
            }
            let result_ty = match width {
                8 => CType::UChar,
                16 => CType::UShort,
                32 => CType::UInt,
                _ => CType::ULong,
            };
            return Ok((self.convert_to(value, CType::ULong, result_ty), result_ty));
        }
        if name == "__builtin_bswap16" && args.len() == 1 {
            let (value, value_ty) = self.emit_exp(args[0].clone())?;
            let value = self.convert_to(value, value_ty, CType::UInt);
            let low = self.fresh_tmp(CType::UInt);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::BitwiseAnd,
                left: value.clone(),
                right: TackyVal::Constant(0xff),
                dst: low.clone(),
            });
            let low_shifted = self.fresh_tmp(CType::UInt);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::ShiftLeft,
                left: low,
                right: TackyVal::Constant(8),
                dst: low_shifted.clone(),
            });
            let high = self.fresh_tmp(CType::UInt);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::ShiftRight,
                left: value,
                right: TackyVal::Constant(8),
                dst: high.clone(),
            });
            let high_masked = self.fresh_tmp(CType::UInt);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::BitwiseAnd,
                left: high,
                right: TackyVal::Constant(0xff),
                dst: high_masked.clone(),
            });
            let result = self.fresh_tmp(CType::UInt);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::BitwiseOr,
                left: low_shifted,
                right: high_masked,
                dst: result.clone(),
            });
            return Ok((result, CType::UInt));
        }
        if name == "__builtin___sprintf_chk" && args.len() >= 4 {
            self.func_types.insert(
                "sprintf".to_string(),
                (CType::Int, vec![CType::Pointer, CType::Pointer], None, true),
            );
            self.func_full_types
                .insert("sprintf".to_string(), FullType::Scalar(CType::Int));
            self.func_param_full_types.insert(
                "sprintf".to_string(),
                vec![self.char_pointer_type(), self.char_pointer_type()],
            );
            let mut lowered_args = Vec::with_capacity(args.len() - 2);
            lowered_args.push(args[0].clone());
            lowered_args.push(args[3].clone());
            lowered_args.extend(args.into_iter().skip(4));
            return self.emit_function_call("sprintf".to_string(), lowered_args, false);
        }
        if let Some((real, keep, drop)) = match name.as_str() {
            "__builtin___snprintf_chk" | "__builtin___vsnprintf_chk" => Some((
                &name["__builtin___".len()..name.len() - "_chk".len()],
                2usize,
                2usize,
            )),
            "__builtin___vsprintf_chk" => Some(("vsprintf", 1, 2)),
            "__builtin___fprintf_chk" | "__builtin___vfprintf_chk" => {
                Some((&name["__builtin___".len()..name.len() - "_chk".len()], 1, 1))
            }
            "__builtin___printf_chk" | "__builtin___vprintf_chk" => {
                Some((&name["__builtin___".len()..name.len() - "_chk".len()], 0, 1))
            }
            _ => None,
        } {
            // A fortify wrapper defined in this translation unit (glibc style
            // `extern inline snprintf` calling `__builtin___snprintf_chk`) must
            // not be rewritten back into a call to itself.
            if args.len() > keep + drop
                && !self.inline_va_arg_pack_functions.contains_key(real)
                && self.current_function != real
            {
                let mut lowered_args = Vec::with_capacity(args.len() - drop);
                lowered_args.extend(args[..keep].iter().cloned());
                lowered_args.extend(args.into_iter().skip(keep + drop));
                return self.emit_function_call(real.to_string(), lowered_args, false);
            }
        }
        if name == "mempcpy" && args.len() == 3 {
            self.emit_function_call("memcpy".to_string(), args.clone(), false)?;
            let (dst, dst_ty) = self.emit_exp(args[0].clone())?;
            let (count, count_ty) = self.emit_exp(args[2].clone())?;
            let count = self.convert_to(count, count_ty, CType::Long);
            let dst = self.convert_to(dst, dst_ty, CType::Pointer);
            let result = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: dst,
                right: count,
                dst: result.clone(),
            });
            return Ok((result, CType::Pointer));
        }
        if name == "__builtin_mul_overflow" && args.len() == 3 {
            let out_ft = self.typeof_exp(&args[2]);
            let target_type = match out_ft {
                FullType::Pointer(inner) => inner.to_ctype(),
                _ => CType::Long,
            };
            let (left, left_ty) = self.emit_exp(args[0].clone())?;
            let (right, right_ty) = self.emit_exp(args[1].clone())?;
            let (out_ptr, _) = self.emit_exp(args[2].clone())?;
            if let Some((min, max)) = match target_type {
                CType::Char | CType::SChar => Some((i8::MIN as i128, i8::MAX as i128)),
                CType::Short => Some((i16::MIN as i128, i16::MAX as i128)),
                CType::Int => Some((i32::MIN as i128, i32::MAX as i128)),
                CType::Long => Some((i64::MIN as i128, i64::MAX as i128)),
                CType::UnsignedPlainChar | CType::UChar => Some((0, u8::MAX as i128)),
                CType::UShort => Some((0, u16::MAX as i128)),
                CType::UInt => Some((0, u32::MAX as i128)),
                CType::ULong => Some((0, u64::MAX as i128)),
                _ => None,
            } {
                let left_wide = self.convert_to(left, left_ty, CType::Int128);
                let right_wide = self.convert_to(right, right_ty, CType::Int128);
                let product_wide = self.fresh_tmp(CType::Int128);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Mul,
                    left: left_wide,
                    right: right_wide,
                    dst: product_wide.clone(),
                });
                let high = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::GreaterThan,
                    left: product_wide.clone(),
                    right: TackyVal::Int128Constant(max),
                    dst: high.clone(),
                });
                let low = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::LessThan,
                    left: product_wide.clone(),
                    right: TackyVal::Int128Constant(min),
                    dst: low.clone(),
                });
                let overflow = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::BitwiseOr,
                    left: high,
                    right: low,
                    dst: overflow.clone(),
                });
                let product = self.convert_to(product_wide, CType::Int128, target_type);
                self.emit(TackyInstr::Store {
                    volatile: false,
                    src: product,
                    dst_ptr: out_ptr,
                });
                return Ok((overflow, CType::Int));
            }
            let left = self.convert_to(left, left_ty, target_type);
            let right = self.convert_to(right, right_ty, target_type);
            let product = self.fresh_tmp(target_type);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Mul,
                left: left.clone(),
                right: right.clone(),
                dst: product.clone(),
            });
            self.emit(TackyInstr::Store {
                volatile: false,
                src: product.clone(),
                dst_ptr: out_ptr,
            });

            if matches!(target_type, CType::Int128 | CType::UInt128) {
                return Ok((TackyVal::Constant(0), CType::Int));
            }

            let overflow = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Copy {
                src: TackyVal::Constant(0),
                dst: overflow.clone(),
            });
            let zero = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Equal,
                left: left.clone(),
                right: TackyVal::Constant(0),
                dst: zero.clone(),
            });
            let end_label = self.fresh_label("builtin_mul_overflow_end");
            self.emit(TackyInstr::JumpIfNotZero(zero, end_label.clone()));
            let quotient = self.fresh_tmp(target_type);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Div,
                left: product,
                right: left,
                dst: quotient.clone(),
            });
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::NotEqual,
                left: quotient,
                right,
                dst: overflow.clone(),
            });
            self.emit(TackyInstr::Label(end_label));
            return Ok((overflow, CType::Int));
        }
        if name == "__builtin_add_overflow" && args.len() == 3 {
            let out_ft = self.typeof_exp(&args[2]);
            let target_type = match out_ft {
                FullType::Pointer(inner) => inner.to_ctype(),
                _ => CType::Long,
            };
            let (left, left_ty) = self.emit_exp(args[0].clone())?;
            let (right, right_ty) = self.emit_exp(args[1].clone())?;
            let (out_ptr, _) = self.emit_exp(args[2].clone())?;
            if let Some((min, max)) = match target_type {
                CType::Char | CType::SChar => Some((i8::MIN as i128, i8::MAX as i128)),
                CType::Short => Some((i16::MIN as i128, i16::MAX as i128)),
                CType::Int => Some((i32::MIN as i128, i32::MAX as i128)),
                CType::Long => Some((i64::MIN as i128, i64::MAX as i128)),
                CType::UnsignedPlainChar | CType::UChar => Some((0, u8::MAX as i128)),
                CType::UShort => Some((0, u16::MAX as i128)),
                CType::UInt => Some((0, u32::MAX as i128)),
                CType::ULong => Some((0, u64::MAX as i128)),
                _ => None,
            } {
                let left_wide = self.convert_to(left, left_ty, CType::Int128);
                let right_wide = self.convert_to(right, right_ty, CType::Int128);
                let sum_wide = self.fresh_tmp(CType::Int128);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Add,
                    left: left_wide,
                    right: right_wide,
                    dst: sum_wide.clone(),
                });
                let high = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::GreaterThan,
                    left: sum_wide.clone(),
                    right: TackyVal::Int128Constant(max),
                    dst: high.clone(),
                });
                let low = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::LessThan,
                    left: sum_wide.clone(),
                    right: TackyVal::Int128Constant(min),
                    dst: low.clone(),
                });
                let overflow = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::BitwiseOr,
                    left: high,
                    right: low,
                    dst: overflow.clone(),
                });
                let sum = self.convert_to(sum_wide, CType::Int128, target_type);
                self.emit(TackyInstr::Store {
                    volatile: false,
                    src: sum,
                    dst_ptr: out_ptr,
                });
                return Ok((overflow, CType::Int));
            }
            let left = self.convert_to(left, left_ty, target_type);
            let right = self.convert_to(right, right_ty, target_type);
            let sum = self.fresh_tmp(target_type);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: left.clone(),
                right,
                dst: sum.clone(),
            });
            let overflow = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::LessThan,
                left: sum.clone(),
                right: left,
                dst: overflow.clone(),
            });
            self.emit(TackyInstr::Store {
                volatile: false,
                src: sum,
                dst_ptr: out_ptr,
            });
            return Ok((overflow, CType::Int));
        }
        if name == "__builtin_sub_overflow" && args.len() == 3 {
            let out_ft = if let Exp::Unary(UnaryOp::AddrOf, inner) = &args[2] {
                FullType::Pointer(Box::new(self.typeof_exp(inner)))
            } else {
                self.typeof_exp(&args[2])
            };
            let target_type = match out_ft {
                FullType::Pointer(inner) => inner.to_ctype(),
                _ => CType::Long,
            };
            let (left, left_ty) = self.emit_exp(args[0].clone())?;
            let (right, right_ty) = self.emit_exp(args[1].clone())?;
            let (out_ptr, _) = self.emit_exp(args[2].clone())?;
            if let Some((min, max)) = match target_type {
                CType::Char | CType::SChar => Some((i8::MIN as i128, i8::MAX as i128)),
                CType::Short => Some((i16::MIN as i128, i16::MAX as i128)),
                CType::Int => Some((i32::MIN as i128, i32::MAX as i128)),
                CType::Long => Some((i64::MIN as i128, i64::MAX as i128)),
                CType::UnsignedPlainChar | CType::UChar => Some((0, u8::MAX as i128)),
                CType::UShort => Some((0, u16::MAX as i128)),
                CType::UInt => Some((0, u32::MAX as i128)),
                CType::ULong => Some((0, u64::MAX as i128)),
                _ => None,
            } {
                let left_wide = self.convert_to(left, left_ty, CType::Int128);
                let right_wide = self.convert_to(right, right_ty, CType::Int128);
                let diff_wide = self.fresh_tmp(CType::Int128);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Sub,
                    left: left_wide,
                    right: right_wide,
                    dst: diff_wide.clone(),
                });
                let high = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::GreaterThan,
                    left: diff_wide.clone(),
                    right: TackyVal::Int128Constant(max),
                    dst: high.clone(),
                });
                let low = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::LessThan,
                    left: diff_wide.clone(),
                    right: TackyVal::Int128Constant(min),
                    dst: low.clone(),
                });
                let overflow = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::BitwiseOr,
                    left: high,
                    right: low,
                    dst: overflow.clone(),
                });
                let diff = self.convert_to(diff_wide, CType::Int128, target_type);
                self.emit(TackyInstr::Store {
                    volatile: false,
                    src: diff,
                    dst_ptr: out_ptr,
                });
                return Ok((overflow, CType::Int));
            }
            let left = self.convert_to(left, left_ty, target_type);
            let right = self.convert_to(right, right_ty, target_type);
            let diff = self.fresh_tmp(target_type);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Sub,
                left: left.clone(),
                right: right.clone(),
                dst: diff.clone(),
            });
            let overflow = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::LessThan,
                left: left.clone(),
                right,
                dst: overflow.clone(),
            });
            self.emit(TackyInstr::Store {
                volatile: false,
                src: diff,
                dst_ptr: out_ptr,
            });
            return Ok((overflow, CType::Int));
        }
        if name == "__builtin_mul_overflow_p" && args.len() == 3 {
            let target_type = self.typeof_exp(&args[2]).to_ctype();
            let Some(range) = Self::integer_range_for_type(target_type) else {
                return Ok((TackyVal::Constant(0), CType::Int));
            };
            let (left, left_ty) = self.emit_exp(args[0].clone())?;
            let (right, right_ty) = self.emit_exp(args[1].clone())?;
            let left_wide = self.convert_to(left, left_ty, CType::Int128);
            let right_wide = self.convert_to(right, right_ty, CType::Int128);
            let product_wide = self.fresh_tmp(CType::Int128);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Mul,
                left: left_wide,
                right: right_wide,
                dst: product_wide.clone(),
            });
            let high = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::GreaterThan,
                left: product_wide.clone(),
                right: TackyVal::Int128Constant(range.max),
                dst: high.clone(),
            });
            let low = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::LessThan,
                left: product_wide,
                right: TackyVal::Int128Constant(range.min),
                dst: low.clone(),
            });
            let dst = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::BitwiseOr,
                left: high,
                right: low,
                dst: dst.clone(),
            });
            return Ok((dst, CType::Int));
        }
        let pointer_sig = self
            .full_types
            .get(&name)
            // Direct declarations (including K&R definitions) are checked
            // below using their original prototype information.
            .filter(|ty| matches!(ty, FullType::Pointer(_)))
            .and_then(Self::function_signature_from_full);
        let user_declares_function = self.func_types.contains_key(&name) || pointer_sig.is_some();
        let builtin_info = if user_declares_function && !name.starts_with("__builtin_") {
            None
        } else {
            self.builtin_function_info(&name)
        };
        let call_name = builtin_info
            .as_ref()
            .map(|(call_name, _, _, _, _)| (*call_name).to_string())
            .unwrap_or_else(|| name.clone());
        if matches!(
            name.as_str(),
            "alloca" | "__builtin_alloca" | "__builtin_alloca_uninitialized" | VLA_ALLOCATOR
        ) && args.len() == 1
        {
            let size = eval_static_integer_constant_exp_with_context(
                &args[0],
                &self.struct_defs,
                &self.full_types,
            )
            .and_then(|constant| usize::try_from(constant.value).ok());
            // A fixed stack slot is only right when the call runs once per
            // invocation: in a loop every call needs fresh memory (GNU make
            // links alloca'd list nodes built in a loop).
            let size = size.filter(|_| self.loop_nesting == 0 && !self.function_has_labels);
            let Some(size) = size else {
                return if name == VLA_ALLOCATOR {
                    self.emit_vla_storage(args[0].clone())
                } else {
                    self.emit_dynamic_alloca(args[0].clone())
                };
            };
            if size == 0 {
                let dst = self.fresh_tmp_full(&Self::void_pointer_type());
                self.emit(TackyInstr::FrameAddress { dst: dst.clone() });
                return Ok((dst, CType::Pointer));
            }
            let name = self.fresh_var_name();
            let ft = FullType::Array {
                elem: Box::new(FullType::Scalar(CType::plain_char_for(self.target))),
                size,
            };
            self.register_var(&name, ft);
            self.array_sizes.insert(name.clone(), size);
            let ptr_ft = Self::void_pointer_type();
            let dst = self.fresh_tmp_full(&ptr_ft);
            self.emit(TackyInstr::GetAddress {
                src: TackyVal::Var(name),
                dst: dst.clone(),
            });
            return Ok((dst, CType::Pointer));
        }
        let uses_standard_abs_builtin = builtin_info.is_some()
            || self
                .func_types
                .get(&name)
                .is_some_and(|(ret, params, _, _)| {
                    params.len() == 1
                        && match name.as_str() {
                            "abs" | "__builtin_abs" => {
                                *ret == CType::Int && params[0] == CType::Int
                            }
                            "labs" | "__builtin_labs" | "llabs" | "__builtin_llabs" => {
                                *ret == CType::Long && params[0] == CType::Long
                            }
                            _ => false,
                        }
                });
        if matches!(
            name.as_str(),
            "abs" | "__builtin_abs" | "labs" | "__builtin_labs" | "llabs" | "__builtin_llabs"
        ) && uses_standard_abs_builtin
            && args.len() == 1
        {
            let ret_type = match name.as_str() {
                "abs" | "__builtin_abs" => CType::Int,
                _ => CType::Long,
            };
            let Some(arg_exp) = args.into_iter().next() else {
                return Err(format!("{} requires an argument", name));
            };
            let (arg, arg_type) = self.emit_exp(arg_exp)?;
            let arg = self.convert_to(arg, arg_type, ret_type);
            let dst = self.fresh_tmp(ret_type);
            self.emit(TackyInstr::Copy {
                src: arg,
                dst: dst.clone(),
            });
            let is_negative = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::LessThan,
                left: dst.clone(),
                right: TackyVal::Constant(0),
                dst: is_negative.clone(),
            });
            let end_label = self.fresh_label("abs_end");
            self.emit(TackyInstr::JumpIfZero(is_negative, end_label.clone()));
            self.emit(TackyInstr::Unary {
                op: TackyUnaryOp::Negate,
                src: dst.clone(),
                dst: dst.clone(),
            });
            self.emit(TackyInstr::Label(end_label));
            return Ok((dst, ret_type));
        }
        let (ret_type, param_types, ret_pi, variadic) =
            if no_visible_prototype && builtin_info.is_none() {
                (CType::Int, Vec::new(), None, false)
            } else if let Some((_, ret_type, _, param_types, ret_pi)) = builtin_info.as_ref() {
                (
                    *ret_type,
                    param_types.clone(),
                    *ret_pi,
                    matches!(
                        name.as_str(),
                        "__builtin_printf" | "__builtin_sprintf" | "__builtin_snprintf"
                    ),
                )
            } else {
                self.func_types
                    .get(&name)
                    .cloned()
                    .or_else(|| {
                        pointer_sig.as_ref().map(|signature| {
                            let ret_pi = match &signature.return_type {
                                FullType::Pointer(inner) => Some(Self::ptr_info_from_full(inner)),
                                _ => None,
                            };
                            (
                                signature.return_type.to_ctype(),
                                signature.params.iter().map(FullType::to_ctype).collect(),
                                ret_pi,
                                signature.variadic,
                            )
                        })
                    })
                    .unwrap_or((CType::Int, Vec::new(), None, false))
            };
        let direct_old_style_call = no_visible_prototype
            || (self.old_style_functions.contains(&name)
                && builtin_info.is_none()
                && pointer_sig.is_none());
        let param_types = if direct_old_style_call {
            Vec::new()
        } else {
            param_types
        };
        let has_prototype = !no_visible_prototype
            && (builtin_info.is_some()
                || pointer_sig.is_some()
                || (self.func_types.contains_key(&name) && !direct_old_style_call));
        if has_prototype && !variadic && args.len() != param_types.len() {
            return Err(format!(
                "function '{}' called with {} argument(s), but prototype expects {}",
                name,
                args.len(),
                param_types.len()
            ));
        }
        if has_prototype && variadic && args.len() < param_types.len() {
            return Err(format!(
                "variadic function '{}' called with {} argument(s), but prototype requires at least {}",
                name,
                args.len(),
                param_types.len()
            ));
        }

        let ret_ft = if no_visible_prototype && builtin_info.is_none() {
            None
        } else {
            builtin_info
                .as_ref()
                .map(|(_, _, ret_ft, _, _)| ret_ft.clone())
                .or_else(|| {
                    self.func_full_types.get(&name).cloned().or_else(|| {
                        pointer_sig
                            .as_ref()
                            .map(|signature| signature.return_type.clone())
                    })
                })
        };
        let param_full_types: Vec<FullType> = if direct_old_style_call {
            Vec::new()
        } else {
            self.func_param_full_types
                .get(&name)
                .cloned()
                .or_else(|| {
                    pointer_sig
                        .as_ref()
                        .map(|signature| signature.params.clone())
                })
                .unwrap_or_default()
        };
        let declared_params = param_full_types;
        let param_full_types = self.canonical_param_full_types(&declared_params);
        let param_types = if param_full_types.is_empty() {
            param_types
        } else {
            param_full_types
                .iter()
                .map(FullType::to_ctype)
                .collect::<Vec<_>>()
        };

        let mut tacky_args = Vec::new();
        let stack_arg_indices = std::collections::HashSet::new();
        let mut memory_arg_blocks = Vec::new();
        let mut struct_arg_groups: Vec<(usize, usize, Vec<bool>)> = Vec::new();
        let mut aligned_arg_groups: Vec<usize> = Vec::new();
        let mut hfa_arg_groups: Vec<(usize, usize, CType, usize)> = Vec::new();
        let mut fixed_flat_arg_count = 0usize;
        // An empty parameter list says nothing, while `(...)` really is variadic.
        let unprototyped = param_types.is_empty()
            && !self.zero_fixed_variadic_functions.contains(&name)
            && !pointer_sig
                .as_ref()
                .is_some_and(|sig| sig.zero_fixed_variadic);
        for (i, arg) in args.into_iter().enumerate() {
            let arg_for_type = arg.clone();
            let (mut val, mut val_type) = self.emit_exp(arg)?;
            let mut val_ft = self.val_full_type(&val);
            let mut expected = param_full_types
                .get(i)
                .map(|ft| self.storage_ctype_for_full(ft))
                .or_else(|| param_types.get(i).copied())
                .unwrap_or_else(|| {
                    if val_type == CType::Float {
                        CType::Double
                    } else {
                        val_type.promote()
                    }
                });
            if let Some(expected_ft) = param_full_types.get(i) {
                let context = format!("function call to {} argument {}", name, i + 1);
                self.assert_assignable_exp_full_type(
                    declared_params
                        .get(i)
                        .filter(|declared| **declared == val_ft)
                        .unwrap_or(expected_ft),
                    &val_ft,
                    &arg_for_type,
                    &context,
                )?;
            }

            let source_ft = self.typeof_exp(&arg_for_type);
            let memory_vector_ft = param_full_types
                .get(i)
                .filter(|ft| self.vector_requires_memory_abi(ft))
                .or_else(|| self.vector_requires_memory_abi(&val_ft).then_some(&val_ft))
                .or_else(|| {
                    self.vector_requires_memory_abi(&source_ft)
                        .then_some(&source_ft)
                });
            if let Some(vector_ft) = memory_vector_ft {
                let arg_idx = tacky_args.len();
                tacky_args.push(self.get_struct_addr(val));
                memory_arg_blocks.push((
                    arg_idx,
                    vector_ft.byte_size_with(&self.struct_defs),
                    vector_ft.alignment_with(&self.struct_defs).max(16),
                ));
                if i + 1 == param_types.len() {
                    fixed_flat_arg_count = tacky_args.len();
                }
                continue;
            }
            // A short vector occupies one SIMD argument register, including
            // for unnamed arguments. Do not apply scalar float promotions.
            if matches!(&val_ft, FullType::Vector { complex: false, .. }) {
                tacky_args.push(val);
                if i + 1 == param_types.len() {
                    fixed_flat_arg_count = tacky_args.len();
                }
                continue;
            }
            let expected_ft_is_complex = param_full_types.get(i).is_some_and(FullType::is_complex);
            let is_complex_arg =
                expected_ft_is_complex || val_ft.is_complex() || source_ft.is_complex();
            if is_complex_arg {
                let complex_ft = param_full_types
                    .get(i)
                    .filter(|ft| ft.is_complex())
                    .cloned()
                    .unwrap_or_else(|| {
                        if val_ft.is_complex() {
                            val_ft.clone()
                        } else {
                            source_ft.clone()
                        }
                    });
                let complex = self.convert_to_complex(val, val_type, &complex_ft)?;
                let addr = self.get_struct_addr(complex);
                val = self
                    .complex_to_abi_struct(addr, &complex_ft)?
                    .ok_or_else(|| "internal error: expected complex type".to_string())?;
                val_ft = self.val_full_type(&val);
                val_type = CType::Struct;
                expected = CType::Struct;
            }
            let is_struct_arg =
                source_ft.is_struct() || val_ft.is_struct() || val_type == CType::Struct;
            if is_struct_arg || expected == CType::Struct {
                let tag = match &val_ft {
                    FullType::Struct(t) => t.clone(),
                    FullType::Pointer(inner) => match inner.as_ref() {
                        FullType::Struct(t) => t.clone(),
                        _ => {
                            tacky_args.push(val);
                            if i + 1 == param_types.len() {
                                fixed_flat_arg_count = tacky_args.len();
                            }
                            continue;
                        }
                    },
                    _ => {
                        tacky_args.push(val);
                        if i + 1 == param_types.len() {
                            fixed_flat_arg_count = tacky_args.len();
                        }
                        continue;
                    }
                };

                if let Some(def) = self.struct_defs.get(&tag).cloned() {
                    let classes = self.classify_struct_abi(&def);
                    let is_variadic_extra = variadic
                        && !unprototyped
                        && i >= param_types.len()
                        && self.target.arch == Arch::AArch64
                        && self.target.os == crate::target::TargetOs::MacOs;
                    let is_aarch64_hfa = self.target.arch == Arch::AArch64
                        && def.hfa_fields_with(&self.struct_defs).is_some();
                    if self.target.arch == Arch::AArch64 && !is_aarch64_hfa && def.size > 16 {
                        tacky_args.push(
                            self.emit_aarch64_indirect_struct_arg(val, &val_ft, &tag, def.size),
                        );
                    } else if is_variadic_extra
                        || (!is_aarch64_hfa
                            && classes.len() == 1
                            && classes[0] == ParamClass::Memory)
                    {
                        let struct_addr = self.fresh_tmp(CType::Pointer);
                        if val_ft.is_struct() {
                            self.emit(TackyInstr::GetAddress {
                                src: val,
                                dst: struct_addr.clone(),
                            });
                        } else {
                            self.emit(TackyInstr::Copy {
                                src: val,
                                dst: struct_addr.clone(),
                            });
                        }
                        let arg_idx = tacky_args.len();
                        tacky_args.push(struct_addr);
                        memory_arg_blocks.push((arg_idx, def.size, def.alignment));
                    } else {
                        let struct_var_name = if val_ft.is_struct() {
                            if let TackyVal::Var(ref n) = val {
                                Some(n.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let struct_addr = self.fresh_tmp(CType::Pointer);
                        if val_ft.is_struct() {
                            self.emit(TackyInstr::GetAddress {
                                src: val,
                                dst: struct_addr.clone(),
                            });
                        } else {
                            self.emit(TackyInstr::Copy {
                                src: val,
                                dst: struct_addr.clone(),
                            });
                        }
                        let group_start = tacky_args.len();
                        let hfa_fields = if self.target.arch == Arch::AArch64 {
                            def.hfa_fields_with(&self.struct_defs)
                        } else {
                            None
                        };
                        if let Some(fields) = hfa_fields {
                            let elem = fields[0].1;
                            struct_arg_groups.push((
                                group_start,
                                fields.len(),
                                vec![true; fields.len()],
                            ));
                            hfa_arg_groups.push((group_start, fields.len(), elem, fields.len()));
                            for (offset, ctype) in fields {
                                let offset = i64::try_from(offset).map_err(|_| {
                                    "aggregate argument offset is too large".to_string()
                                })?;
                                let tmp = self.emit_aggregate_member_load(
                                    &struct_var_name,
                                    &struct_addr,
                                    offset,
                                    ctype,
                                )?;
                                tacky_args.push(tmp);
                            }
                        } else {
                            let is_sse_vec: Vec<bool> =
                                classes.iter().map(|c| *c == ParamClass::Sse).collect();
                            if !classes.is_empty() {
                                struct_arg_groups.push((group_start, classes.len(), is_sse_vec));
                                if def.alignment >= 16 {
                                    aligned_arg_groups.push(group_start);
                                }
                            }
                            for (eb_idx, class) in classes.iter().enumerate() {
                                let eb_offset =
                                    i64::try_from(eb_idx.checked_mul(8).ok_or_else(|| {
                                        "aggregate argument offset is too large".to_string()
                                    })?)
                                    .map_err(|_| {
                                        "aggregate argument offset is too large".to_string()
                                    })?;
                                match class {
                                    ParamClass::Sse => {
                                        let tmp = self.emit_aggregate_member_load(
                                            &struct_var_name,
                                            &struct_addr,
                                            eb_offset,
                                            CType::Double,
                                        )?;
                                        tacky_args.push(tmp);
                                    }
                                    ParamClass::Integer => {
                                        let tmp = self.emit_aggregate_member_load(
                                            &struct_var_name,
                                            &struct_addr,
                                            eb_offset,
                                            CType::Long,
                                        )?;
                                        tacky_args.push(tmp);
                                    }
                                    _ => tacky_args.push(TackyVal::Constant(0)),
                                }
                            }
                        }
                    }
                } else if param_full_types.get(i).is_some_and(FullType::is_vector) {
                    tacky_args.push(val);
                } else {
                    tacky_args.push(self.convert_to(val, val_type, expected));
                }
            } else if param_full_types.get(i).is_some_and(FullType::is_vector) {
                tacky_args.push(val);
            } else {
                tacky_args.push(self.convert_to(val, val_type, expected));
            }

            if i + 1 == param_types.len() {
                fixed_flat_arg_count = tacky_args.len();
            }
        }
        if param_types.is_empty() {
            fixed_flat_arg_count = if variadic
                && !self.zero_fixed_variadic_functions.contains(&name)
                && !pointer_sig
                    .as_ref()
                    .is_some_and(|sig| sig.zero_fixed_variadic)
            {
                tacky_args.len()
            } else {
                0
            };
        }

        let uses_hidden_ptr = ret_ft
            .as_ref()
            .is_some_and(|ft| self.return_requires_hidden_pointer(ft));
        let is_indirect = builtin_info.is_none()
            && !self.func_types.contains_key(&name)
            && !self.function_symbols.contains(&name)
            && !name.starts_with("__builtin_");
        if uses_hidden_ptr {
            let rft = ret_ft
                .as_ref()
                .ok_or_else(|| "missing struct return type".to_string())?;
            let tmp = self.fresh_tmp_full(rft);
            if let FullType::Struct(ref tag) = rft {
                if let TackyVal::Var(ref tmp_name) = tmp {
                    if let Some(def) = self.struct_defs.get(tag) {
                        self.array_sizes.insert(tmp_name.clone(), def.size);
                    }
                }
            } else if rft.is_complex() {
                if let TackyVal::Var(ref tmp_name) = tmp {
                    self.array_sizes
                        .insert(tmp_name.clone(), rft.byte_size_with(&self.struct_defs));
                }
            }
            let ret_addr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: tmp.clone(),
                dst: ret_addr.clone(),
            });
            tacky_args.insert(0, ret_addr);
            let shifted_stack = stack_arg_indices.iter().map(|&i| i + 1).collect();
            let shifted_memory_blocks: Vec<(usize, usize, usize)> = memory_arg_blocks
                .iter()
                .map(|(index, size, align)| (index + 1, *size, *align))
                .collect();
            let shifted_groups: Vec<(usize, usize, Vec<bool>)> = struct_arg_groups
                .iter()
                .map(|(start, count, classes)| (start + 1, *count, classes.clone()))
                .collect();
            let shifted_hfa_groups: Vec<(usize, usize, CType, usize)> = hfa_arg_groups
                .iter()
                .map(|(start, count, elem, members)| (start + 1, *count, *elem, *members))
                .collect();
            self.emit(TackyInstr::FunCall {
                name: call_name,
                args: tacky_args,
                dst: tmp.clone(),
                stack_arg_indices: shifted_stack,
                memory_arg_blocks: shifted_memory_blocks,
                struct_arg_groups: shifted_groups,
                hfa_arg_groups: shifted_hfa_groups,
                aligned_arg_groups: aligned_arg_groups.iter().map(|start| start + 1).collect(),
                variadic,
                fixed_flat_arg_count: fixed_flat_arg_count + 1,
                hidden_return: true,
                indirect: is_indirect,
            });
            if let Some(pi) = ret_pi {
                if let TackyVal::Var(ref dst_name) = tmp {
                    self.ptr_info.insert(dst_name.clone(), pi);
                }
            }
            return Ok((tmp, ret_type));
        }

        let complex_abi_ft = ret_ft
            .clone()
            .filter(|rft| rft.is_complex() && !self.returns_in_x87_pair(rft));
        let dst = if let Some(ref rft) = ret_ft {
            let abi_tag = if complex_abi_ft.is_some() {
                self.complex_abi_struct_tag(rft)
            } else {
                None
            };
            let tmp = match abi_tag {
                Some(tag) => self.complex_abi_object(tag),
                None => self.fresh_tmp_full(rft),
            };
            if let FullType::Struct(ref tag) = rft {
                if let TackyVal::Var(ref tmp_name) = tmp {
                    if let Some(def) = self.struct_defs.get(tag) {
                        let classes = self.classify_struct_abi(def);
                        let alloc_size = std::cmp::max(def.size, classes.len() * 8);
                        self.array_sizes.insert(tmp_name.clone(), alloc_size);
                    }
                }
            } else if rft.is_complex() && complex_abi_ft.is_none() {
                if let TackyVal::Var(ref tmp_name) = tmp {
                    self.array_sizes
                        .insert(tmp_name.clone(), rft.byte_size_with(&self.struct_defs));
                }
            }
            tmp
        } else {
            self.fresh_tmp(ret_type)
        };
        self.emit(TackyInstr::FunCall {
            name: call_name,
            args: tacky_args,
            dst: dst.clone(),
            stack_arg_indices,
            memory_arg_blocks,
            struct_arg_groups,
            hfa_arg_groups,
            aligned_arg_groups,
            variadic,
            fixed_flat_arg_count,
            hidden_return: false,
            indirect: is_indirect,
        });
        if let Some(pi) = ret_pi {
            if let TackyVal::Var(ref dst_name) = dst {
                self.ptr_info.insert(dst_name.clone(), pi);
            }
        }
        if let Some(complex_ft) = complex_abi_ft {
            let complex = self.abi_struct_to_complex(dst, &complex_ft)?;
            return Ok((complex, ret_type));
        }
        Ok((dst, ret_type))
    }

    pub(super) fn emit_indirect_call(
        &mut self,
        callee: Exp,
        args: Vec<Exp>,
    ) -> TackyResult<(TackyVal, CType)> {
        let callee_ft = self.typeof_exp(&callee);
        let pointer_sig = Self::function_signature_from_full(&callee_ft);
        let (ret_ft, param_types, variadic) = pointer_sig
            .as_ref()
            .map(|signature| {
                (
                    signature.return_type.clone(),
                    signature
                        .params
                        .iter()
                        .map(FullType::to_ctype)
                        .collect::<Vec<_>>(),
                    signature.variadic,
                )
            })
            .unwrap_or((FullType::Scalar(CType::Int), Vec::new(), false));
        let param_full_types: Vec<FullType> = pointer_sig
            .as_ref()
            .map(|signature| signature.params.clone())
            .unwrap_or_default();
        let declared_params = param_full_types;
        let param_full_types = self.canonical_param_full_types(&declared_params);
        let param_types = if param_full_types.is_empty() {
            param_types
        } else {
            param_full_types
                .iter()
                .map(FullType::to_ctype)
                .collect::<Vec<_>>()
        };
        let has_prototype = pointer_sig.is_some();
        if has_prototype && !variadic && args.len() != param_types.len() {
            return Err(format!(
                "function pointer called with {} argument(s), but prototype expects {}",
                args.len(),
                param_types.len()
            ));
        }
        if has_prototype && variadic && args.len() < param_types.len() {
            return Err(format!(
                "variadic function pointer called with {} argument(s), but prototype requires at least {}",
                args.len(),
                param_types.len()
            ));
        }
        let (ptr_val, _ptr_type) = self.emit_exp(callee)?;
        let ptr_name = if let TackyVal::Var(ref n) = ptr_val {
            n.clone()
        } else {
            let tmp = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Copy {
                src: ptr_val,
                dst: tmp.clone(),
            });
            match tmp {
                TackyVal::Var(n) => n,
                _ => return Err("indirect call callee did not lower to a pointer".to_string()),
            }
        };

        let mut tacky_args = Vec::new();
        let stack_arg_indices = std::collections::HashSet::new();
        let mut memory_arg_blocks = Vec::new();
        let mut struct_arg_groups: Vec<(usize, usize, Vec<bool>)> = Vec::new();
        let mut aligned_arg_groups: Vec<usize> = Vec::new();
        let mut hfa_arg_groups: Vec<(usize, usize, CType, usize)> = Vec::new();
        let mut fixed_flat_arg_count = 0usize;
        let unprototyped = param_types.is_empty()
            && !pointer_sig
                .as_ref()
                .is_some_and(|sig| sig.zero_fixed_variadic);
        for (i, arg) in args.into_iter().enumerate() {
            let arg_for_type = arg.clone();
            let (mut val, mut val_type) = self.emit_exp(arg)?;
            let mut val_ft = self.val_full_type(&val);
            let mut expected = param_full_types
                .get(i)
                .map(|ft| self.storage_ctype_for_full(ft))
                .or_else(|| param_types.get(i).copied())
                .unwrap_or_else(|| {
                    if val_type == CType::Float {
                        CType::Double
                    } else {
                        val_type.promote()
                    }
                });
            if let Some(expected_ft) = param_full_types.get(i) {
                self.assert_assignable_exp_full_type(
                    declared_params
                        .get(i)
                        .filter(|declared| **declared == val_ft)
                        .unwrap_or(expected_ft),
                    &val_ft,
                    &arg_for_type,
                    "function pointer call",
                )?;
            }

            let source_ft = self.typeof_exp(&arg_for_type);
            let memory_vector_ft = param_full_types
                .get(i)
                .filter(|ft| self.vector_requires_memory_abi(ft))
                .or_else(|| self.vector_requires_memory_abi(&val_ft).then_some(&val_ft))
                .or_else(|| {
                    self.vector_requires_memory_abi(&source_ft)
                        .then_some(&source_ft)
                });
            if let Some(vector_ft) = memory_vector_ft {
                let arg_idx = tacky_args.len();
                tacky_args.push(self.get_struct_addr(val));
                memory_arg_blocks.push((
                    arg_idx,
                    vector_ft.byte_size_with(&self.struct_defs),
                    vector_ft.alignment_with(&self.struct_defs).max(16),
                ));
                if i + 1 == param_types.len() {
                    fixed_flat_arg_count = tacky_args.len();
                }
                continue;
            }
            // A short vector occupies one SIMD argument register, including
            // for unnamed arguments. Do not apply scalar float promotions.
            if matches!(&val_ft, FullType::Vector { complex: false, .. }) {
                tacky_args.push(val);
                if i + 1 == param_types.len() {
                    fixed_flat_arg_count = tacky_args.len();
                }
                continue;
            }
            let expected_ft_is_complex = param_full_types.get(i).is_some_and(FullType::is_complex);
            let is_complex_arg =
                expected_ft_is_complex || val_ft.is_complex() || source_ft.is_complex();
            if is_complex_arg {
                let complex_ft = param_full_types
                    .get(i)
                    .filter(|ft| ft.is_complex())
                    .cloned()
                    .unwrap_or_else(|| {
                        if val_ft.is_complex() {
                            val_ft.clone()
                        } else {
                            source_ft.clone()
                        }
                    });
                let complex = self.convert_to_complex(val, val_type, &complex_ft)?;
                let addr = self.get_struct_addr(complex);
                val = self
                    .complex_to_abi_struct(addr, &complex_ft)?
                    .ok_or_else(|| "internal error: expected complex type".to_string())?;
                val_ft = self.val_full_type(&val);
                val_type = CType::Struct;
                expected = CType::Struct;
            }
            let is_struct_arg =
                source_ft.is_struct() || val_ft.is_struct() || val_type == CType::Struct;
            if is_struct_arg || expected == CType::Struct {
                let tag = match &val_ft {
                    FullType::Struct(t) => t.clone(),
                    FullType::Pointer(inner) => match inner.as_ref() {
                        FullType::Struct(t) => t.clone(),
                        _ => {
                            tacky_args.push(val);
                            if i + 1 == param_types.len() {
                                fixed_flat_arg_count = tacky_args.len();
                            }
                            continue;
                        }
                    },
                    _ => {
                        tacky_args.push(val);
                        if i + 1 == param_types.len() {
                            fixed_flat_arg_count = tacky_args.len();
                        }
                        continue;
                    }
                };

                if let Some(def) = self.struct_defs.get(&tag).cloned() {
                    let classes = self.classify_struct_abi(&def);
                    let is_variadic_extra = variadic
                        && !unprototyped
                        && i >= param_types.len()
                        && self.target.arch == Arch::AArch64
                        && self.target.os == crate::target::TargetOs::MacOs;
                    let is_aarch64_hfa = self.target.arch == Arch::AArch64
                        && def.hfa_fields_with(&self.struct_defs).is_some();
                    if self.target.arch == Arch::AArch64 && !is_aarch64_hfa && def.size > 16 {
                        tacky_args.push(
                            self.emit_aarch64_indirect_struct_arg(val, &val_ft, &tag, def.size),
                        );
                    } else if is_variadic_extra
                        || (!is_aarch64_hfa
                            && classes.len() == 1
                            && classes[0] == ParamClass::Memory)
                    {
                        let struct_addr = self.fresh_tmp(CType::Pointer);
                        if val_ft.is_struct() {
                            self.emit(TackyInstr::GetAddress {
                                src: val,
                                dst: struct_addr.clone(),
                            });
                        } else {
                            self.emit(TackyInstr::Copy {
                                src: val,
                                dst: struct_addr.clone(),
                            });
                        }
                        let arg_idx = tacky_args.len();
                        tacky_args.push(struct_addr);
                        memory_arg_blocks.push((arg_idx, def.size, def.alignment));
                    } else {
                        let struct_var_name = if val_ft.is_struct() {
                            if let TackyVal::Var(ref n) = val {
                                Some(n.clone())
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let struct_addr = self.fresh_tmp(CType::Pointer);
                        if val_ft.is_struct() {
                            self.emit(TackyInstr::GetAddress {
                                src: val,
                                dst: struct_addr.clone(),
                            });
                        } else {
                            self.emit(TackyInstr::Copy {
                                src: val,
                                dst: struct_addr.clone(),
                            });
                        }
                        let group_start = tacky_args.len();
                        let hfa_fields = if self.target.arch == Arch::AArch64 {
                            def.hfa_fields_with(&self.struct_defs)
                        } else {
                            None
                        };
                        if let Some(fields) = hfa_fields {
                            let elem = fields[0].1;
                            struct_arg_groups.push((
                                group_start,
                                fields.len(),
                                vec![true; fields.len()],
                            ));
                            hfa_arg_groups.push((group_start, fields.len(), elem, fields.len()));
                            for (offset, ctype) in fields {
                                let offset = i64::try_from(offset).map_err(|_| {
                                    "aggregate argument offset is too large".to_string()
                                })?;
                                let tmp = self.emit_aggregate_member_load(
                                    &struct_var_name,
                                    &struct_addr,
                                    offset,
                                    ctype,
                                )?;
                                tacky_args.push(tmp);
                            }
                        } else {
                            let is_sse_vec: Vec<bool> =
                                classes.iter().map(|c| *c == ParamClass::Sse).collect();
                            if !classes.is_empty() {
                                struct_arg_groups.push((group_start, classes.len(), is_sse_vec));
                                if def.alignment >= 16 {
                                    aligned_arg_groups.push(group_start);
                                }
                            }
                            for (eb_idx, class) in classes.iter().enumerate() {
                                let eb_offset =
                                    i64::try_from(eb_idx.checked_mul(8).ok_or_else(|| {
                                        "aggregate argument offset is too large".to_string()
                                    })?)
                                    .map_err(|_| {
                                        "aggregate argument offset is too large".to_string()
                                    })?;
                                match class {
                                    ParamClass::Sse => {
                                        let tmp = self.emit_aggregate_member_load(
                                            &struct_var_name,
                                            &struct_addr,
                                            eb_offset,
                                            CType::Double,
                                        )?;
                                        tacky_args.push(tmp);
                                    }
                                    ParamClass::Integer => {
                                        let tmp = self.emit_aggregate_member_load(
                                            &struct_var_name,
                                            &struct_addr,
                                            eb_offset,
                                            CType::Long,
                                        )?;
                                        tacky_args.push(tmp);
                                    }
                                    _ => tacky_args.push(TackyVal::Constant(0)),
                                }
                            }
                        }
                    }
                } else {
                    tacky_args.push(self.convert_to(val, val_type, expected));
                }
            } else {
                tacky_args.push(self.convert_to(val, val_type, expected));
            }

            if i + 1 == param_types.len() {
                fixed_flat_arg_count = tacky_args.len();
            }
        }
        // Empty () needs default promotions, but unlike (...) its arguments
        // still use normal registers on Darwin AArch64.
        if param_types.is_empty()
            && variadic
            && !pointer_sig
                .as_ref()
                .is_some_and(|sig| sig.zero_fixed_variadic)
        {
            fixed_flat_arg_count = tacky_args.len();
        }
        let ret_type = ret_ft.to_ctype();
        let uses_hidden_ptr = self.return_requires_hidden_pointer(&ret_ft);
        if uses_hidden_ptr {
            let dst = self.fresh_tmp_full(&ret_ft);
            if let FullType::Struct(ref tag) = ret_ft {
                if let TackyVal::Var(ref dst_name) = dst {
                    if let Some(def) = self.struct_defs.get(tag) {
                        self.array_sizes.insert(dst_name.clone(), def.size);
                    }
                }
            } else if ret_ft.is_complex() {
                if let TackyVal::Var(ref dst_name) = dst {
                    self.array_sizes
                        .insert(dst_name.clone(), ret_ft.byte_size_with(&self.struct_defs));
                }
            }
            let ret_addr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: dst.clone(),
                dst: ret_addr.clone(),
            });
            tacky_args.insert(0, ret_addr);
            let shifted_stack = stack_arg_indices.iter().map(|&i| i + 1).collect();
            let shifted_memory_blocks: Vec<(usize, usize, usize)> = memory_arg_blocks
                .iter()
                .map(|(index, size, align)| (index + 1, *size, *align))
                .collect();
            let shifted_groups: Vec<(usize, usize, Vec<bool>)> = struct_arg_groups
                .iter()
                .map(|(start, count, classes)| (start + 1, *count, classes.clone()))
                .collect();
            let shifted_hfa_groups: Vec<(usize, usize, CType, usize)> = hfa_arg_groups
                .iter()
                .map(|(start, count, elem, members)| (start + 1, *count, *elem, *members))
                .collect();
            self.emit(TackyInstr::FunCall {
                name: ptr_name,
                fixed_flat_arg_count: fixed_flat_arg_count + 1,
                args: tacky_args,
                dst: dst.clone(),
                stack_arg_indices: shifted_stack,
                memory_arg_blocks: shifted_memory_blocks,
                struct_arg_groups: shifted_groups,
                hfa_arg_groups: shifted_hfa_groups,
                aligned_arg_groups: aligned_arg_groups.iter().map(|start| start + 1).collect(),
                variadic,
                hidden_return: true,
                indirect: true,
            });
            return Ok((dst, ret_type));
        }

        let complex_abi = if self.returns_in_x87_pair(&ret_ft) {
            None
        } else {
            self.complex_abi_struct_tag(&ret_ft)
        };
        let dst = match complex_abi {
            Some(ref tag) => self.complex_abi_object(tag.clone()),
            None => self.fresh_tmp_full(&ret_ft),
        };
        if let FullType::Struct(ref tag) = ret_ft {
            if let TackyVal::Var(ref dst_name) = dst {
                if let Some(def) = self.struct_defs.get(tag) {
                    let classes = self.classify_struct_abi(def);
                    let alloc_size = std::cmp::max(def.size, classes.len() * 8);
                    self.array_sizes.insert(dst_name.clone(), alloc_size);
                }
            }
        } else if ret_ft.is_complex() && complex_abi.is_none() {
            if let TackyVal::Var(ref dst_name) = dst {
                self.array_sizes
                    .insert(dst_name.clone(), ret_ft.byte_size_with(&self.struct_defs));
            }
        }
        self.emit(TackyInstr::FunCall {
            name: ptr_name,
            fixed_flat_arg_count,
            args: tacky_args,
            dst: dst.clone(),
            stack_arg_indices,
            memory_arg_blocks,
            struct_arg_groups,
            hfa_arg_groups,
            aligned_arg_groups,
            variadic,
            hidden_return: false,
            indirect: true,
        });
        if complex_abi.is_some() {
            let complex = self.abi_struct_to_complex(dst, &ret_ft)?;
            return Ok((complex, ret_type));
        }
        Ok((dst, ret_type))
    }

    pub(super) fn emit_addr_of(&mut self, inner: Exp) -> TackyResult<(TackyVal, CType)> {
        if matches!(&inner, Exp::Var(name) if self.fixed_pointers.contains_key(name)) {
            return Err("cannot take the address of a register variable".into());
        }
        if let Exp::Unary(UnaryOp::Deref, ptr_exp) = inner {
            return self.emit_exp(*ptr_exp);
        }

        if let Exp::Unary(op @ (UnaryOp::RealPart | UnaryOp::ImagPart), component_inner) = inner {
            return self.emit_complex_lane_address(op, *component_inner);
        }

        if let Exp::StringLiteral(s) = inner {
            let label = self.make_string_constant(&s);
            let str_size = c_string_byte_len(&s) + 1;
            let str_ft = FullType::Array {
                elem: Box::new(FullType::Scalar(CType::plain_char_for(self.target))),
                size: str_size,
            };
            let addr_ft = FullType::Pointer(Box::new(str_ft));
            let dst = self.fresh_tmp_full(&addr_ft);
            self.emit(TackyInstr::GetAddress {
                src: TackyVal::Var(label),
                dst: dst.clone(),
            });
            return Ok((dst, CType::Pointer));
        }

        if matches!(inner, Exp::Dot(_, _) | Exp::Arrow(_, _)) {
            let pointee_ft = self.typeof_exp(&inner);
            let addr = self.emit_dot_address(&inner)?;
            let addr_ft = FullType::Pointer(Box::new(pointee_ft));
            let dst = self.fresh_tmp_full(&addr_ft);
            self.emit(TackyInstr::Copy {
                src: addr,
                dst: dst.clone(),
            });
            return Ok((dst, CType::Pointer));
        }

        if let Exp::Subscript(first, second) = inner {
            let (ptr, _elem_type, _elem_ft) = self.emit_subscript_addr(*first, *second)?;
            return Ok((ptr, CType::Pointer));
        }

        if let Exp::Cast(target_type, Some(ft), boxed) = inner.clone() {
            if ft.is_array() && matches!(boxed.as_ref(), Exp::ArrayInit(_)) {
                // Array compound literal lowering already returns the storage
                // address. Preserve the array type for pointer arithmetic.
                let (ptr, _) =
                    self.emit_compound_literal_cast(target_type, Some(ft.clone()), *boxed)?;
                let dst = self.fresh_tmp_full(&FullType::Pointer(Box::new(ft)));
                self.emit(TackyInstr::Copy {
                    src: ptr,
                    dst: dst.clone(),
                });
                return Ok((dst, CType::Pointer));
            }
            if (ft.is_scalar() || ft.is_pointer()) && matches!(boxed.as_ref(), Exp::ArrayInit(_)) {
                let tmp_name = self.fresh_var_name();
                self.register_var(&tmp_name, ft.clone());
                let (value, value_type) =
                    self.emit_compound_literal_cast(target_type, Some(ft.clone()), *boxed)?;
                let converted = self.convert_to(value, value_type, target_type);
                self.emit(TackyInstr::Copy {
                    src: converted,
                    dst: TackyVal::Var(tmp_name.clone()),
                });
                let dst = self.fresh_tmp_full(&FullType::Pointer(Box::new(ft)));
                self.emit(TackyInstr::GetAddress {
                    src: TackyVal::Var(tmp_name),
                    dst: dst.clone(),
                });
                return Ok((dst, CType::Pointer));
            }
        }

        let is_aggregate_compound_literal = matches!(
            &inner,
            Exp::Cast(_, Some(ft), boxed) if (ft.is_struct() || ft.is_vector()) && matches!(boxed.as_ref(), Exp::ArrayInit(_))
        );
        if is_aggregate_compound_literal {
            let Exp::Cast(target_type, Some(ft), boxed) = inner else {
                return Err("internal error: expected aggregate compound literal".to_string());
            };
            let pointee_ft = ft.clone();
            let (var, _) = self.emit_compound_literal_cast(target_type, Some(ft), *boxed)?;
            let dst = self.fresh_tmp_full(&FullType::Pointer(Box::new(pointee_ft)));
            self.emit(TackyInstr::GetAddress {
                src: var,
                dst: dst.clone(),
            });
            return Ok((dst, CType::Pointer));
        }

        if let Exp::Var(ref name) = inner {
            if self.function_symbols.contains(name) {
                self.emit_nested_capture_updates(name);
                let dst = self.fresh_tmp(CType::Pointer);
                self.emit(TackyInstr::GetAddress {
                    src: TackyVal::Var(name.clone()),
                    dst: dst.clone(),
                });
                self.extern_vars.push(name.clone());
                return Ok((dst, CType::Pointer));
            }
        }

        let pointee_type = self.lvalue_type(&inner);
        let var = self.emit_lvalue(inner)?;
        let var_ft = self.val_full_type(&var);
        let addr_ft = FullType::Pointer(Box::new(var_ft));
        let dst = self.fresh_tmp_full(&addr_ft);
        if let TackyVal::Var(ref dst_name) = dst {
            let info = match &var {
                TackyVal::Var(vname) => {
                    if let Some(&(base, depth)) = self.ptr_info.get(vname) {
                        (base, depth + 1)
                    } else {
                        (pointee_type, 1)
                    }
                }
                _ => (pointee_type, 1),
            };
            self.ptr_info.insert(dst_name.clone(), info);
        }
        self.emit(TackyInstr::GetAddress {
            src: var,
            dst: dst.clone(),
        });
        Ok((dst, CType::Pointer))
    }

    pub(super) fn emit_deref(&mut self, inner: Exp) -> TackyResult<(TackyVal, CType)> {
        let (ptr, ptr_type) = self.emit_exp(inner)?;
        let ptr_full = self.val_full_type(&ptr);
        if ptr_type != CType::Pointer
            && !matches!(
                ptr_full,
                FullType::Pointer(_) | FullType::Array { .. } | FullType::Function { .. }
            )
        {
            return Err("indirection requires a pointer operand".to_string());
        }
        if let FullType::Pointer(ref inner_ft) = ptr_full {
            if matches!(inner_ft.as_ref(), FullType::Function { .. }) {
                return Ok((ptr, CType::Pointer));
            }
            if inner_ft.is_array() {
                let decayed = inner_ft.decay();
                let result = self.fresh_tmp_full(&decayed);
                self.emit(TackyInstr::Copy {
                    src: ptr,
                    dst: result.clone(),
                });
                return Ok((result, decayed.to_ctype()));
            }
            if inner_ft.is_struct() {
                let ptr_ft = FullType::Pointer(Box::new(inner_ft.as_ref().clone()));
                let result = self.fresh_tmp_full(&ptr_ft);
                self.emit(TackyInstr::Copy {
                    src: ptr,
                    dst: result.clone(),
                });
                return Ok((result, CType::Pointer));
            }
            if inner_ft.is_vector() {
                let result = self.fresh_tmp_full(inner_ft);
                if let TackyVal::Var(ref dst_name) = result {
                    self.emit_struct_copy_to(
                        ptr,
                        dst_name,
                        inner_ft.byte_size_with(&self.struct_defs),
                    );
                }
                return Ok((result, inner_ft.to_ctype()));
            }
        }
        let pointee_type = if let TackyVal::Var(ref name) = ptr {
            self.deref_type(name)
        } else {
            CType::Int
        };
        let pointee_full = if let FullType::Pointer(ref inner_ft) = ptr_full {
            inner_ft.as_ref().clone()
        } else {
            FullType::Scalar(pointee_type)
        };
        let dst = self.fresh_tmp_full(&pointee_full);
        self.emit(TackyInstr::Load {
            volatile: false,
            src_ptr: ptr.clone(),
            dst: dst.clone(),
        });
        if pointee_type == CType::Pointer {
            if let TackyVal::Var(ref ptr_name) = ptr {
                if let Some(info) = self.deref_info(ptr_name) {
                    if let TackyVal::Var(ref dst_name) = dst {
                        self.ptr_info.insert(dst_name.clone(), info);
                    }
                }
            }
        }
        Ok((dst, pointee_type))
    }

    pub(super) fn emit_subscript(&mut self, arr: Exp, idx: Exp) -> TackyResult<(TackyVal, CType)> {
        let (ptr, _elem_type, elem_full) = self.emit_subscript_addr(arr, idx)?;

        if elem_full.is_array() {
            let decayed = elem_full.decay();
            let decayed_ptr = self.fresh_tmp_full(&decayed);
            self.emit(TackyInstr::Copy {
                src: ptr,
                dst: decayed_ptr.clone(),
            });
            return Ok((decayed_ptr, decayed.to_ctype()));
        }

        if elem_full.is_struct() {
            let ptr_ft = FullType::Pointer(Box::new(elem_full));
            let result = self.fresh_tmp_full(&ptr_ft);
            self.emit(TackyInstr::Copy {
                src: ptr,
                dst: result.clone(),
            });
            return Ok((result, CType::Pointer));
        }

        if elem_full.is_vector() {
            let result = self.fresh_tmp_full(&elem_full);
            if let TackyVal::Var(ref name) = result {
                self.emit_struct_copy_to(ptr, name, elem_full.byte_size_with(&self.struct_defs));
            }
            return Ok((result, elem_full.to_ctype()));
        }

        let elem_ctype = elem_full.to_ctype();
        let result = self.fresh_tmp_full(&elem_full);
        self.emit(TackyInstr::Load {
            volatile: false,
            src_ptr: ptr,
            dst: result.clone(),
        });
        Ok((result, elem_ctype))
    }

    pub(super) fn emit_conditional(
        &mut self,
        cond: Exp,
        then_exp: Exp,
        else_exp: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        // A struct read through `->`/`*` is carried as a pointer to the object,
        // so decide "struct-valued" from the arms' static types, not the value.
        let then_ft = self.typeof_exp(&then_exp);
        let else_ft = self.typeof_exp(&else_exp);
        let arms_are_struct = then_ft.is_struct() && else_ft.is_struct();
        let null_pointer_type =
            self.conditional_null_pointer_type(&then_exp, &then_ft, &else_exp, &else_ft);
        let cond_val = self.emit_condition_value(cond)?;
        let else_label = self.fresh_label("cond_else");
        let end_label = self.fresh_label("cond_end");
        self.emit(TackyInstr::JumpIfZero(cond_val, else_label.clone()));
        let (then_val, then_type) = self.emit_exp(then_exp)?;

        if then_type == CType::Void {
            self.emit(TackyInstr::Jump(end_label.clone()));
            self.emit(TackyInstr::Label(else_label));
            self.emit_exp(else_exp)?;
            self.emit(TackyInstr::Label(end_label));
            return Ok((TackyVal::Constant(0), CType::Void));
        }

        if then_type == CType::Struct || arms_are_struct {
            let then_ft = self.val_full_type(&then_val);
            let tag = match &then_ft {
                FullType::Struct(t) => t.clone(),
                FullType::Pointer(inner) => match inner.as_ref() {
                    FullType::Struct(t) => t.clone(),
                    _ => return Err("conditional struct arm has invalid type".to_string()),
                },
                _ => return Err("conditional struct arm has invalid type".to_string()),
            };
            let struct_size = self
                .struct_defs
                .get(&tag)
                .map(|d| d.size)
                .ok_or_else(|| format!("missing struct definition `{tag}`"))?;
            let result = self.complex_abi_object(tag.clone());
            if let TackyVal::Var(ref rn) = result {
                self.array_sizes.insert(rn.clone(), struct_size);
            }
            let then_addr = if then_ft.is_struct() {
                if let TackyVal::Var(ref n) = then_val {
                    if self.array_sizes.contains_key(n) {
                        let a = self.fresh_tmp(CType::Pointer);
                        self.emit(TackyInstr::GetAddress {
                            src: then_val,
                            dst: a.clone(),
                        });
                        a
                    } else {
                        then_val
                    }
                } else {
                    then_val
                }
            } else {
                then_val
            };
            if let TackyVal::Var(ref rn) = result {
                self.emit_struct_copy_to(then_addr, rn, struct_size);
            }
            self.emit(TackyInstr::Jump(end_label.clone()));
            self.emit(TackyInstr::Label(else_label));
            let (else_val, _) = self.emit_exp(else_exp)?;
            let else_ft = self.val_full_type(&else_val);
            let else_addr = if else_ft.is_struct() {
                if let TackyVal::Var(ref n) = else_val {
                    if self.array_sizes.contains_key(n) {
                        let a = self.fresh_tmp(CType::Pointer);
                        self.emit(TackyInstr::GetAddress {
                            src: else_val,
                            dst: a.clone(),
                        });
                        a
                    } else {
                        else_val
                    }
                } else {
                    else_val
                }
            } else {
                else_val
            };
            if let TackyVal::Var(ref rn) = result {
                self.emit_struct_copy_to(else_addr, rn, struct_size);
            }
            self.emit(TackyInstr::Label(end_label));
            return Ok((result, CType::Struct));
        }

        if let Some(common) = then_ft.common_complex(&else_ft) {
            // Each arm converts both lanes on its own path. Only the selected
            // arm is evaluated, and a real operand gets an imaginary +0.
            let result = self.fresh_tmp_full(&common);
            let TackyVal::Var(ref name) = result else {
                return Err("complex conditional result must be addressable".to_string());
            };
            self.emit_complex_value_to_offset(name, &common, then_val, then_type, then_ft, 0)?;
            self.emit(TackyInstr::Jump(end_label.clone()));
            self.emit(TackyInstr::Label(else_label));
            let (else_val, else_type) = self.emit_exp(else_exp)?;
            self.emit_complex_value_to_offset(name, &common, else_val, else_type, else_ft, 0)?;
            self.emit(TackyInstr::Label(end_label));
            return Ok((result, common.to_ctype()));
        }
        let then_ft = self.val_full_type(&then_val);
        if then_ft.is_vector() {
            // Copy vector arms byte-wise into the result object.
            let size = then_ft
                .checked_byte_size_with(&self.struct_defs)
                .ok_or_else(|| "conditional arm is too large".to_string())?;
            let result = self.fresh_tmp_full(&then_ft);
            if let TackyVal::Var(ref name) = result {
                self.array_sizes.insert(name.clone(), size);
            }
            let result_addr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: result.clone(),
                dst: result_addr.clone(),
            });
            let then_addr = self.aggregate_operand_addr(then_val, then_type, &then_ft)?;
            self.emit_struct_copy_ptr_to_ptr(then_addr, result_addr.clone(), size);
            self.emit(TackyInstr::Jump(end_label.clone()));
            self.emit(TackyInstr::Label(else_label));
            let (else_val, else_type) = self.emit_exp(else_exp)?;
            let else_addr = self.aggregate_operand_addr(else_val, else_type, &then_ft)?;
            // The then-arm's address temporary is not defined on this path.
            let else_result_addr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: result.clone(),
                dst: else_result_addr.clone(),
            });
            self.emit_struct_copy_ptr_to_ptr(else_addr, else_result_addr, size);
            self.emit(TackyInstr::Label(end_label));
            return Ok((result, then_type));
        }
        if null_pointer_type.is_some() || (then_type == CType::Pointer && then_ft.is_pointer()) {
            let result = self.fresh_tmp_full(null_pointer_type.as_ref().unwrap_or(&then_ft));
            let then_val = self.convert_to(then_val, then_type, CType::Pointer);
            self.emit(TackyInstr::Copy {
                src: then_val,
                dst: result.clone(),
            });
            self.emit(TackyInstr::Jump(end_label.clone()));
            self.emit(TackyInstr::Label(else_label));
            let (else_val, else_type) = self.emit_exp(else_exp)?;
            if else_type != CType::Pointer && null_pointer_type.is_none() {
                return Err(format!(
                    "conditional pointer arm has incompatible type {:?}",
                    else_type
                ));
            }
            let else_val = self.convert_to(else_val, else_type, CType::Pointer);
            self.emit(TackyInstr::Copy {
                src: else_val,
                dst: result.clone(),
            });
            self.emit(TackyInstr::Label(end_label));
            return Ok((result, CType::Pointer));
        }

        let then_tmp = self.fresh_tmp(then_type);
        self.emit(TackyInstr::Copy {
            src: then_val,
            dst: then_tmp.clone(),
        });
        self.emit(TackyInstr::Jump(end_label.clone()));
        self.emit(TackyInstr::Label(else_label));
        let (else_val, else_type) = self.emit_exp(else_exp)?;
        let common = CType::common(then_type, else_type);
        let result = self.fresh_tmp(common);
        let else_conv = self.convert_to(else_val, else_type, common);
        self.emit(TackyInstr::Copy {
            src: else_conv,
            dst: result.clone(),
        });
        let end2_label = self.fresh_label("cond_end2");
        self.emit(TackyInstr::Jump(end2_label.clone()));
        self.emit(TackyInstr::Label(end_label));
        let then_conv = self.convert_to(then_tmp, then_type, common);
        self.emit(TackyInstr::Copy {
            src: then_conv,
            dst: result.clone(),
        });
        self.emit(TackyInstr::Label(end2_label));
        Ok((result, common))
    }

    /// Address of an aggregate (complex/vector) operand of type `target_ft`;
    /// a scalar operand is first widened into a temporary of that type.
    fn aggregate_operand_addr(
        &mut self,
        val: TackyVal,
        val_type: CType,
        target_ft: &FullType,
    ) -> TackyResult<TackyVal> {
        let val_ft = self.val_full_type(&val);
        if val_ft.is_vector() {
            return Ok(self.get_struct_addr(val));
        }
        if matches!(&val_ft, FullType::Pointer(inner) if inner.is_vector()) {
            // Already the address of the aggregate.
            return Ok(val);
        }
        let FullType::Vector { elem, .. } = target_ft.clone() else {
            return Err("internal error: expected vector conditional arm".to_string());
        };
        let tmp = self.fresh_tmp_full(target_ft);
        let TackyVal::Var(ref tmp_name) = tmp else {
            return Err("internal error: conditional arm must be addressable".to_string());
        };
        let size = target_ft
            .checked_byte_size_with(&self.struct_defs)
            .ok_or_else(|| "conditional arm is too large".to_string())?;
        self.array_sizes.insert(tmp_name.clone(), size);
        self.zero_init_local(tmp_name, size);
        let real = self.convert_to(val, val_type, elem.to_ctype());
        self.emit(TackyInstr::CopyToOffset {
            src: real,
            dst_name: tmp_name.clone(),
            offset: 0,
        });
        Ok(self.get_struct_addr(tmp))
    }

    pub(super) fn emit_condition_value(&mut self, condition: Exp) -> TackyResult<TackyVal> {
        let (cond_val, cond_type) = self.emit_exp(condition)?;
        if cond_type == CType::Void {
            return Err("void value not ignored as it ought to be".to_string());
        }
        let ft = self.val_full_type(&cond_val);
        if ft.is_complex() {
            return self.complex_truth(cond_val, ft);
        }
        Ok(cond_val)
    }

    pub(super) fn emit_complex_lane_value(
        &mut self,
        op: UnaryOp,
        inner: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        let lane: usize = match op {
            UnaryOp::RealPart => 0,
            UnaryOp::ImagPart => 1,
            _ => return Err("internal error: expected complex component operator".to_string()),
        };
        let (src, src_type) = self.emit_exp(inner)?;
        let src_ft = self.val_full_type(&src);
        if src_ft.is_complex() {
            let FullType::Vector { elem, .. } = src_ft.clone() else {
                return Err("internal error: expected complex vector type".to_string());
            };
            let elem_type = elem.to_ctype();
            let elem_size = elem.byte_size_with(&self.struct_defs);
            let value =
                self.emit_complex_component_value(src, src_ft, elem_type, elem_size, lane)?;
            Ok((value, elem_type))
        } else if lane == 0 {
            Ok((src, src_type))
        } else {
            Ok((
                self.convert_to(TackyVal::Constant(0), CType::Int, src_type),
                src_type,
            ))
        }
    }

    pub(super) fn emit_complex_lane_assignment(
        &mut self,
        op: UnaryOp,
        inner: Exp,
        right: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        let lane: usize = match op {
            UnaryOp::RealPart => 0,
            UnaryOp::ImagPart => 1,
            _ => return Err("internal error: expected complex component operator".to_string()),
        };
        let lhs_ft = self.typeof_exp(&inner);
        if !lhs_ft.is_complex() {
            if lane == 0 {
                return self.emit_exp(Exp::Assign(Box::new(inner), Box::new(right)));
            }
            return Err("assignment to scalar imaginary component".to_string());
        }
        let FullType::Vector { elem, .. } = lhs_ft.clone() else {
            return Err("internal error: expected complex vector type".to_string());
        };
        let elem_type = elem.to_ctype();
        let elem_size = elem.byte_size_with(&self.struct_defs);
        let right_for_type = right.clone();
        let (rhs, rhs_type) = self.emit_exp(right)?;
        let rhs_ft = self.val_full_type(&rhs);
        self.assert_assignable_exp_full_type(&elem, &rhs_ft, &right_for_type, "assignment")?;
        let rhs_conv = self.convert_to(rhs, rhs_type, elem_type);
        let offset = Self::checked_offset(
            0,
            lane.checked_mul(elem_size)
                .ok_or_else(|| "complex lane offset is too large".to_string())?,
            "complex lane",
        )?;

        if let Exp::Var(name) = inner {
            self.emit(TackyInstr::CopyToOffset {
                src: rhs_conv.clone(),
                dst_name: name,
                offset,
            });
            return Ok((rhs_conv, elem_type));
        }

        let Some((mut ptr, _, _)) = self.scalar_lvalue_address(inner)? else {
            return Err("Expression is not a simple lvalue".to_string());
        };
        if offset != 0 {
            let lane_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: ptr,
                right: TackyVal::Constant(offset),
                dst: lane_ptr.clone(),
            });
            ptr = lane_ptr;
        }
        self.emit(TackyInstr::Store {
            volatile: false,
            src: rhs_conv.clone(),
            dst_ptr: ptr,
        });
        Ok((rhs_conv, elem_type))
    }

    pub(super) fn emit_complex_lane_compound_assignment(
        &mut self,
        component_op: UnaryOp,
        op: BinaryOp,
        inner: Exp,
        right: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        let lane: usize = match component_op {
            UnaryOp::RealPart => 0,
            UnaryOp::ImagPart => 1,
            _ => return Err("internal error: expected complex component operator".to_string()),
        };
        let lhs_ft = self.typeof_exp(&inner);
        if !lhs_ft.is_complex() {
            if lane == 0 {
                return self.emit_exp(Exp::CompoundAssign(op, Box::new(inner), Box::new(right)));
            }
            return Err("compound assignment to scalar imaginary component".to_string());
        }
        let FullType::Vector { elem, .. } = lhs_ft.clone() else {
            return Err("internal error: expected complex vector type".to_string());
        };
        let elem_type = elem.to_ctype();
        let elem_size = elem.byte_size_with(&self.struct_defs);
        let offset = Self::checked_offset(
            0,
            lane.checked_mul(elem_size)
                .ok_or_else(|| "complex lane offset is too large".to_string())?,
            "complex lane",
        )?;

        let (current, dst_ptr, dst_name) = if let Exp::Var(name) = inner {
            let current = self.fresh_tmp(elem_type);
            self.emit(TackyInstr::CopyFromOffset {
                src_name: name.clone(),
                offset,
                dst: current.clone(),
            });
            (current, None, Some(name))
        } else {
            let Some((mut ptr, _, _)) = self.scalar_lvalue_address(inner)? else {
                return Err("Expression is not a simple lvalue".to_string());
            };
            if offset != 0 {
                let lane_ptr = self.fresh_tmp(CType::Pointer);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Add,
                    left: ptr,
                    right: TackyVal::Constant(offset),
                    dst: lane_ptr.clone(),
                });
                ptr = lane_ptr;
            }
            let current = self.fresh_tmp(elem_type);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr.clone(),
                dst: current.clone(),
            });
            (current, Some(ptr), None)
        };

        let (rhs, rhs_type) = self.emit_exp(right)?;
        let common = CType::common(elem_type, rhs_type);
        let lhs_conv = self.convert_to(current, elem_type, common);
        let rhs_conv = self.convert_to(rhs, rhs_type, common);
        let result = self.fresh_tmp(common);
        let tacky_op = Self::convert_binop(op)?;
        self.emit(TackyInstr::Binary {
            op: tacky_op,
            left: lhs_conv,
            right: rhs_conv,
            dst: result.clone(),
        });
        let result_conv = self.convert_to(result, common, elem_type);
        if let Some(ptr) = dst_ptr {
            self.emit(TackyInstr::Store {
                volatile: false,
                src: result_conv.clone(),
                dst_ptr: ptr,
            });
        } else if let Some(name) = dst_name {
            self.emit(TackyInstr::CopyToOffset {
                src: result_conv.clone(),
                dst_name: name,
                offset,
            });
        }
        Ok((result_conv, elem_type))
    }

    pub(super) fn emit_complex_lane_address(
        &mut self,
        op: UnaryOp,
        inner: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        let lane: usize = match op {
            UnaryOp::RealPart => 0,
            UnaryOp::ImagPart => 1,
            _ => return Err("internal error: expected complex component operator".to_string()),
        };
        let inner_ft = self.typeof_exp(&inner);
        if !inner_ft.is_complex() {
            if lane == 0 {
                return self.emit_addr_of(inner);
            }
            return Err("cannot take address of scalar imaginary component".to_string());
        }
        let FullType::Vector { elem, .. } = inner_ft else {
            return Err("internal error: expected complex vector type".to_string());
        };
        let elem_size = elem.byte_size_with(&self.struct_defs);
        let offset = Self::checked_offset(
            0,
            lane.checked_mul(elem_size)
                .ok_or_else(|| "complex lane offset is too large".to_string())?,
            "complex lane",
        )?;
        let ptr_ft = FullType::Pointer(elem);
        let mut ptr = match inner {
            Exp::Var(name) => {
                let base = self.fresh_tmp_full(&ptr_ft);
                self.emit(TackyInstr::GetAddress {
                    src: TackyVal::Var(name),
                    dst: base.clone(),
                });
                base
            }
            other => {
                let Some((base, _, _)) = self.scalar_lvalue_address(other)? else {
                    return Err("Expression is not a simple lvalue".to_string());
                };
                let typed_base = self.fresh_tmp_full(&ptr_ft);
                self.emit(TackyInstr::Copy {
                    src: base,
                    dst: typed_base.clone(),
                });
                typed_base
            }
        };
        if offset != 0 {
            let lane_ptr = self.fresh_tmp_full(&ptr_ft);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: ptr,
                right: TackyVal::Constant(offset),
                dst: lane_ptr.clone(),
            });
            ptr = lane_ptr;
        }
        Ok((ptr, CType::Pointer))
    }

    pub(super) fn emit_complex_value_parts(
        &mut self,
        target_ft: &FullType,
        value: TackyVal,
        value_type: CType,
        value_ft: FullType,
    ) -> TackyResult<(TackyVal, TackyVal, CType, usize)> {
        let FullType::Vector { elem, .. } = target_ft else {
            return Err("internal error: expected complex target type".to_string());
        };
        let elem_type = elem.to_ctype();
        let elem_size = elem.byte_size_with(&self.struct_defs);
        let real = if value_ft.is_complex() {
            self.emit_complex_component_value(
                value.clone(),
                value_ft.clone(),
                elem_type,
                elem_size,
                0,
            )?
        } else {
            self.convert_to(value.clone(), value_type, elem_type)
        };
        let imag = if value_ft.is_complex() {
            self.emit_complex_component_value(value, value_ft, elem_type, elem_size, 1)?
        } else {
            self.convert_to(TackyVal::Constant(0), CType::Int, elem_type)
        };
        Ok((real, imag, elem_type, elem_size))
    }

    pub(super) fn emit_complex_value_to_offset(
        &mut self,
        dst_name: &str,
        target_ft: &FullType,
        value: TackyVal,
        value_type: CType,
        value_ft: FullType,
        offset: i64,
    ) -> TackyResult<()> {
        let (real, imag, _elem_type, elem_size) =
            self.emit_complex_value_parts(target_ft, value, value_type, value_ft)?;
        self.emit(TackyInstr::CopyToOffset {
            src: real,
            dst_name: dst_name.to_string(),
            offset,
        });
        self.emit(TackyInstr::CopyToOffset {
            src: imag,
            dst_name: dst_name.to_string(),
            offset: Self::checked_offset(offset, elem_size, "complex value")?,
        });
        Ok(())
    }

    pub(super) fn emit_complex_value_to_ptr(
        &mut self,
        dst_ptr: TackyVal,
        target_ft: &FullType,
        value: TackyVal,
        value_type: CType,
        value_ft: FullType,
    ) -> TackyResult<()> {
        let (real, imag, _elem_type, elem_size) =
            self.emit_complex_value_parts(target_ft, value, value_type, value_ft)?;
        self.emit(TackyInstr::Store {
            volatile: false,
            src: real,
            dst_ptr: dst_ptr.clone(),
        });
        let imag_ptr = self.fresh_tmp(CType::Pointer);
        self.emit(TackyInstr::Binary {
            op: TackyBinaryOp::Add,
            left: dst_ptr,
            right: TackyVal::Constant(Self::checked_offset(0, elem_size, "complex value")?),
            dst: imag_ptr.clone(),
        });
        self.emit(TackyInstr::Store {
            volatile: false,
            src: imag,
            dst_ptr: imag_ptr,
        });
        Ok(())
    }

    #[allow(dead_code)]
    pub(super) fn emit_scalar_unary(
        &mut self,
        op: UnaryOp,
        inner: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        let (src, src_type) = self.emit_exp(inner)?;
        if src_type.is_floating() && matches!(op, UnaryOp::Negate) {
            let dst = self.fresh_tmp(src_type);
            self.emit(TackyInstr::Unary {
                op: TackyUnaryOp::Negate,
                src,
                dst: dst.clone(),
            });
            return Ok((dst, src_type));
        }

        let promoted = src_type.promote();
        let src_conv = self.convert_to(src, src_type, promoted);
        let dst = self.fresh_tmp(promoted);
        let tacky_op = match op {
            UnaryOp::Negate => TackyUnaryOp::Negate,
            UnaryOp::Complement => TackyUnaryOp::Complement,
            _ => return Err(format!("invalid scalar unary operator: {:?}", op)),
        };
        self.emit(TackyInstr::Unary {
            op: tacky_op,
            src: src_conv,
            dst: dst.clone(),
        });
        Ok((dst, promoted))
    }

    pub(super) fn emit_unary(&mut self, op: UnaryOp, inner: Exp) -> TackyResult<(TackyVal, CType)> {
        let (src, src_type) = self.emit_exp(inner)?;
        let value_ft = self.val_full_type(&src);
        if value_ft.is_complex() {
            let FullType::Vector { elem, .. } = value_ft.clone() else {
                return Err("internal error: expected complex vector type".to_string());
            };
            let elem_type = elem.to_ctype();
            let result = self.fresh_tmp_full(&value_ft);
            let TackyVal::Var(result_name) = result.clone() else {
                return Err("complex unary result must be addressable".to_string());
            };
            self.zero_init_local(&result_name, value_ft.byte_size_with(&self.struct_defs));
            match op {
                UnaryOp::Negate | UnaryOp::Complement => {
                    let (mut real, imag) =
                        self.complex_operand(src, value_ft.clone(), elem_type)?;
                    if matches!(op, UnaryOp::Negate) {
                        real = self.emit_negation(real, elem_type);
                    }
                    let imag = self.emit_negation(
                        imag.ok_or("internal error: expected complex value")?,
                        elem_type,
                    );
                    self.assign_complex_parts(&result, real, imag, &value_ft)?;
                    return Ok((result, value_ft.to_ctype()));
                }
                _ => return Err("invalid complex unary operator".to_string()),
            }
        }
        if !value_ft.is_vector() {
            if src_type.is_floating() && matches!(op, UnaryOp::Negate) {
                let dst = self.fresh_tmp(src_type);
                self.emit(TackyInstr::Unary {
                    op: TackyUnaryOp::Negate,
                    src,
                    dst: dst.clone(),
                });
                return Ok((dst, src_type));
            }

            let promoted = src_type.promote();
            let src_conv = self.convert_to(src, src_type, promoted);
            let dst = self.fresh_tmp(promoted);
            let tacky_op = match op {
                UnaryOp::Negate => TackyUnaryOp::Negate,
                UnaryOp::Complement => TackyUnaryOp::Complement,
                _ => return Err(format!("invalid scalar unary operator: {:?}", op)),
            };
            self.emit(TackyInstr::Unary {
                op: tacky_op,
                src: src_conv,
                dst: dst.clone(),
            });
            return Ok((dst, promoted));
        }

        let FullType::Vector { elem, lanes, .. } = value_ft.clone() else {
            return Err("internal error: expected vector type".to_string());
        };
        let elem_type = elem.to_ctype();
        let calc_type = match elem_type {
            CType::UnsignedPlainChar | CType::UChar | CType::UShort => CType::UInt,
            CType::Char | CType::SChar | CType::Short | CType::Bool => CType::Int,
            _ => elem_type,
        };
        if let Some(result) = self.simd_unary(&op, &src, &value_ft)? {
            return Ok((result, value_ft.to_ctype()));
        }
        let elem_size = elem.byte_size_with(&self.struct_defs);
        let result = self.fresh_tmp_full(&value_ft);
        let TackyVal::Var(result_name) = result.clone() else {
            return Err("vector unary result must be addressable".to_string());
        };
        self.zero_init_local(&result_name, value_ft.byte_size_with(&self.struct_defs));
        let tacky_op = match op {
            UnaryOp::Negate => TackyUnaryOp::Negate,
            UnaryOp::Complement => TackyUnaryOp::Complement,
            _ => return Err(format!("invalid vector unary operator: {:?}", op)),
        };
        for lane in 0..lanes {
            let lane_value = self.emit_vector_lane_value(
                src.clone(),
                value_ft.clone(),
                elem_type,
                elem_size,
                lane,
            )?;
            let lane_value = self.convert_to(lane_value, elem_type, calc_type);
            let dst = self.fresh_tmp(calc_type);
            self.emit(TackyInstr::Unary {
                op: tacky_op.clone(),
                src: lane_value,
                dst: dst.clone(),
            });
            let stored = self.convert_to(dst, calc_type, elem_type);
            self.emit(TackyInstr::CopyToOffset {
                src: stored,
                dst_name: result_name.clone(),
                offset: Self::checked_offset(
                    0,
                    lane.checked_mul(elem_size)
                        .ok_or_else(|| "vector lane offset is too large".to_string())?,
                    "vector lane",
                )?,
            });
        }
        Ok((result, value_ft.to_ctype()))
    }

    pub(super) fn lvalue_type(&self, exp: &Exp) -> CType {
        match exp {
            Exp::Var(name) => self
                .var_types
                .get(name)
                .copied()
                .or_else(|| self.symbol_types.get(name).copied())
                .unwrap_or(CType::Int),
            Exp::Unary(UnaryOp::Deref, inner) => {
                if let Exp::Var(name) = inner.as_ref() {
                    self.deref_type(name)
                } else {
                    CType::Int
                }
            }
            Exp::Subscript(arr, _) => {
                if let Exp::Var(name) = arr.as_ref() {
                    self.deref_type(name)
                } else {
                    CType::Int
                }
            }
            Exp::Dot(_, _) => self.typeof_exp(exp).to_ctype(),
            Exp::Arrow(_, _) => self.typeof_exp(exp).to_ctype(),
            _ => CType::Int,
        }
    }

    pub(super) fn emit_lvalue(&self, exp: Exp) -> TackyResult<TackyVal> {
        match exp {
            Exp::Var(name) if self.fixed_pointers.contains_key(&name) => {
                Err("writing a fixed pointer register is unsupported".into())
            }
            Exp::Var(name) => Ok(TackyVal::Var(name)),
            _ => Err("Expression is not a simple lvalue".to_string()),
        }
    }

    pub(super) fn scalar_lvalue_address(
        &mut self,
        exp: Exp,
    ) -> TackyResult<Option<(TackyVal, CType, FullType)>> {
        match exp {
            Exp::Subscript(arr, idx) => {
                let (ptr, elem_type, elem_ft) = self.emit_subscript_addr(*arr, *idx)?;
                Ok(Some((ptr, elem_type, elem_ft)))
            }
            Exp::Unary(UnaryOp::Deref, ptr_exp) => {
                let (ptr, _) = self.emit_exp(*ptr_exp)?;
                let ptr_ft = self.val_full_type(&ptr);
                let elem_ft = match ptr_ft {
                    FullType::Pointer(inner) => *inner,
                    _ => FullType::Scalar(CType::Int),
                };
                Ok(Some((ptr, elem_ft.to_ctype(), elem_ft)))
            }
            Exp::Dot(_, _) | Exp::Arrow(_, _) => {
                let ft = self.typeof_exp(&exp);
                let ptr = self.emit_dot_address(&exp)?;
                Ok(Some((ptr, ft.to_ctype(), ft)))
            }
            _ => Ok(None),
        }
    }

    pub(super) fn emit_inc_dec(
        &mut self,
        op: UnaryOp,
        inner: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        let is_pre = matches!(op, UnaryOp::PreIncrement | UnaryOp::PreDecrement);
        let binop = if matches!(op, UnaryOp::PreIncrement | UnaryOp::PostIncrement) {
            TackyBinaryOp::Add
        } else {
            TackyBinaryOp::Sub
        };

        let inner_ft = self.typeof_exp(&inner);
        if inner_ft.is_vector() {
            let (ptr, _) = self.emit_addr_of(inner)?;
            let old = self.fresh_tmp_full(&inner_ft);
            if let (false, TackyVal::Var(name)) = (is_pre, &old) {
                let size = inner_ft.byte_size_with(&self.struct_defs);
                self.emit_struct_copy_to(ptr.clone(), name, size);
            }
            let op = if matches!(binop, TackyBinaryOp::Add) {
                BinaryOp::Add
            } else {
                BinaryOp::Sub
            };
            let (new, ty) = self.emit_wide_compound_assign(op, ptr, &inner_ft, Exp::Constant(1))?;
            return Ok((if is_pre { new } else { old }, ty));
        }

        if matches!(inner, Exp::Dot(_, _) | Exp::Arrow(_, _)) {
            let mem = match &inner {
                Exp::Dot(base, member) | Exp::Arrow(base, member) => {
                    let tag = self.dot_inner_tag(base)?;
                    self.struct_member(&tag, member)?
                }
                _ => return Err("internal error: expected dot or arrow expression".to_string()),
            };
            if let Some(width) = mem.bit_width {
                let ptr = self.emit_dot_address(&inner)?;
                let current = self.load_bit_field(FieldLocation::Pointer(ptr.clone()), &mem)?;
                let promoted_type = Self::bit_field_promoted_type(&mem, width);
                let increment = self.convert_to(TackyVal::Constant(1), CType::Int, promoted_type);
                let result = self.fresh_tmp(promoted_type);
                self.emit_increment(binop, current.clone(), increment, result.clone());
                let result_for_store =
                    self.convert_to(result.clone(), promoted_type, mem.member_type);
                let stored = self.store_bit_field_to_ptr(ptr, &mem, result_for_store)?;
                let stored = self.convert_to(stored, mem.member_type, promoted_type);
                if !mem.member_type.is_signed() {
                    self.mark_bit_precision(&stored, width);
                }
                return Ok((if is_pre { stored } else { current }, promoted_type));
            }
        }

        if let Exp::Subscript(arr, idx) = inner {
            let (ptr, pt, pt_ft) = self.emit_subscript_addr(*arr, *idx)?;
            let current = if pt == CType::Pointer {
                self.fresh_tmp_full(&pt_ft)
            } else {
                self.fresh_tmp(pt)
            };
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr.clone(),
                dst: current.clone(),
            });
            let increment = if pt == CType::Pointer {
                self.emit_pointer_stride(&pt_ft)?
            } else {
                self.convert_to(TackyVal::Constant(1), CType::Int, pt)
            };
            let result = if pt == CType::Pointer {
                self.fresh_tmp_full(&pt_ft)
            } else {
                self.fresh_tmp(pt)
            };
            self.emit_increment(binop, current.clone(), increment, result.clone());
            self.emit(TackyInstr::Store {
                volatile: false,
                src: result.clone(),
                dst_ptr: ptr,
            });
            return Ok((if is_pre { result } else { current }, pt));
        }

        if let Exp::Unary(UnaryOp::Deref, ptr_exp) = inner {
            let (ptr, _) = self.emit_exp(*ptr_exp)?;
            let elem_ft = match self.val_full_type(&ptr) {
                FullType::Pointer(inner) => *inner,
                _ => FullType::Scalar(CType::Int),
            };
            let pt = elem_ft.to_ctype();
            let current = if pt == CType::Pointer {
                self.fresh_tmp_full(&elem_ft)
            } else {
                self.fresh_tmp(pt)
            };
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr.clone(),
                dst: current.clone(),
            });
            let increment = if pt == CType::Pointer {
                self.emit_pointer_stride(&elem_ft)?
            } else {
                self.convert_to(TackyVal::Constant(1), CType::Int, pt)
            };
            let result = if pt == CType::Pointer {
                self.fresh_tmp_full(&elem_ft)
            } else {
                self.fresh_tmp(pt)
            };
            self.emit_increment(binop, current.clone(), increment, result.clone());
            self.emit(TackyInstr::Store {
                volatile: false,
                src: result.clone(),
                dst_ptr: ptr,
            });
            return Ok((if is_pre { result } else { current }, pt));
        }

        if let Some((ptr, var_type, var_ft)) = self.scalar_lvalue_address(inner.clone())? {
            let current = self.fresh_tmp_full(&var_ft);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr.clone(),
                dst: current.clone(),
            });
            let increment = if var_type == CType::Pointer {
                self.emit_pointer_stride(&var_ft)?
            } else {
                self.convert_to(TackyVal::Constant(1), CType::Int, var_type)
            };
            let result = self.fresh_tmp_full(&var_ft);
            self.emit_increment(binop, current.clone(), increment, result.clone());
            self.emit(TackyInstr::Store {
                volatile: false,
                src: result.clone(),
                dst_ptr: ptr,
            });
            return Ok((if is_pre { result } else { current }, var_type));
        }

        let var_type = self.lvalue_type(&inner);
        let var = self.emit_lvalue(inner)?;
        let var_ft = self.val_full_type(&var);

        if is_pre {
            let increment = if var_type == CType::Pointer {
                self.emit_value_stride(&var)?
            } else {
                self.convert_to(TackyVal::Constant(1), CType::Int, var_type)
            };
            let dst = if var_type == CType::Pointer {
                self.fresh_tmp_full(&var_ft)
            } else {
                self.fresh_tmp(var_type)
            };
            self.emit_increment(binop, var.clone(), increment, dst.clone());
            if var_type == CType::Pointer {
                if let TackyVal::Var(ref vn) = var {
                    if let Some(&info) = self.ptr_info.get(vn) {
                        if let TackyVal::Var(ref dn) = dst {
                            self.ptr_info.insert(dn.clone(), info);
                        }
                    }
                }
            }
            self.emit(TackyInstr::Copy {
                src: dst.clone(),
                dst: var,
            });
            return Ok((dst, var_type));
        }

        let old_val = if var_type == CType::Pointer {
            self.fresh_tmp_full(&var_ft)
        } else {
            self.fresh_tmp(var_type)
        };
        self.emit(TackyInstr::Copy {
            src: var.clone(),
            dst: old_val.clone(),
        });
        let increment = if var_type == CType::Pointer {
            self.emit_value_stride(&var)?
        } else {
            self.convert_to(TackyVal::Constant(1), CType::Int, var_type)
        };
        let new_val = self.fresh_tmp(var_type);
        self.emit_increment(binop, var.clone(), increment, new_val.clone());
        self.emit(TackyInstr::Copy {
            src: new_val,
            dst: var,
        });
        Ok((old_val, var_type))
    }

    /// Assign `current` plus or minus `increment` to `dst`.
    fn emit_increment(
        &mut self,
        op: TackyBinaryOp,
        current: TackyVal,
        increment: TackyVal,
        dst: TackyVal,
    ) {
        if self.val_full_type(&dst).to_ctype() != CType::Bool {
            self.emit(TackyInstr::Binary {
                op,
                left: current,
                right: increment,
                dst,
            });
            return;
        }
        // The sum is an int, and storing it converts it to 0 or 1.
        let current = self.convert_to(current, CType::Bool, CType::Int);
        let sum = self.fresh_tmp(CType::Int);
        self.emit(TackyInstr::Binary {
            op,
            left: current,
            right: TackyVal::Constant(1),
            dst: sum.clone(),
        });
        let truth = self.convert_to(sum, CType::Int, CType::Bool);
        self.emit(TackyInstr::Copy { src: truth, dst });
    }

    /// Compute the address of a Dot/Arrow lvalue expression
    pub(super) fn emit_dot_address(&mut self, exp: &Exp) -> TackyResult<TackyVal> {
        match exp {
            Exp::Dot(inner, member) => {
                let base_addr = if let Exp::Var(n) = inner.as_ref() {
                    let addr = self.fresh_tmp(CType::Pointer);
                    self.emit(TackyInstr::GetAddress {
                        src: TackyVal::Var(n.clone()),
                        dst: addr.clone(),
                    });
                    addr
                } else if let Exp::Dot(_, _) = inner.as_ref() {
                    self.emit_dot_address(inner)?
                } else if let Exp::Arrow(ptr_exp, mem) = inner.as_ref() {
                    let (ptr, _) = self.emit_exp((**ptr_exp).clone())?;
                    let ptr_ft = self.val_full_type(&ptr);
                    let tag = match &ptr_ft {
                        FullType::Pointer(inner) => match inner.as_ref() {
                            FullType::Struct(t) => t.clone(),
                            _ => {
                                return Err(format!(
                                    "emit_dot_address Arrow: inner is {:?}, expected Struct",
                                    inner
                                ))
                            }
                        },
                        _ => {
                            return Err(format!(
                                "emit_dot_address Arrow: ft is {:?}, expected Pointer",
                                ptr_ft
                            ))
                        }
                    };
                    let m = self.struct_member(&tag, mem)?;
                    let member_offset = i64::try_from(m.offset)
                        .map_err(|_| "struct member offset is too large".to_string())?;
                    let result = self.fresh_tmp(CType::Pointer);
                    if member_offset > 0 {
                        self.emit(TackyInstr::Binary {
                            op: TackyBinaryOp::Add,
                            left: ptr,
                            right: TackyVal::Constant(member_offset),
                            dst: result.clone(),
                        });
                    } else {
                        self.emit(TackyInstr::Copy {
                            src: ptr,
                            dst: result.clone(),
                        });
                    }
                    result
                } else {
                    let (val, _) = self.emit_exp((**inner).clone())?;
                    let val_ft = self.val_full_type(&val);
                    match &val_ft {
                        FullType::Struct(_) => {
                            let addr = self.fresh_tmp(CType::Pointer);
                            self.emit(TackyInstr::GetAddress {
                                src: val,
                                dst: addr.clone(),
                            });
                            addr
                        }
                        FullType::Pointer(_) => val,
                        _ => {
                            let addr = self.fresh_tmp(CType::Pointer);
                            self.emit(TackyInstr::GetAddress {
                                src: val,
                                dst: addr.clone(),
                            });
                            addr
                        }
                    }
                };
                // Get the struct tag using typeof_exp
                let tag = self.dot_inner_tag(inner)?;
                let mem = self.struct_member(&tag, member)?;
                let member_offset = i64::try_from(mem.offset)
                    .map_err(|_| "struct member offset is too large".to_string())?;
                let result = self.fresh_tmp(CType::Pointer);
                if member_offset > 0 {
                    self.emit(TackyInstr::Binary {
                        op: TackyBinaryOp::Add,
                        left: base_addr,
                        right: TackyVal::Constant(member_offset),
                        dst: result.clone(),
                    });
                } else {
                    self.emit(TackyInstr::Copy {
                        src: base_addr,
                        dst: result.clone(),
                    });
                }
                Ok(result)
            }
            Exp::Arrow(inner, member) => {
                let (ptr, _) = self.emit_exp((**inner).clone())?;
                let ptr_ft = self.val_full_type(&ptr);
                // Try to get struct tag from FullType; fall back to looking up ptr_info
                let tag = match &ptr_ft {
                    FullType::Pointer(inner) => match inner.as_ref() {
                        FullType::Struct(t) => t.clone(),
                        _ => {
                            // Fallback: try ptr_info
                            if let TackyVal::Var(ref name) = ptr {
                                if let Some(&(base_t, _)) = self.ptr_info.get(name) {
                                    if base_t == CType::Struct {
                                        // Can't determine tag from ptr_info alone
                                    }
                                }
                            }
                            return Err(format!(
                                "emit_dot_address Arrow: inner is {:?}, expected Struct",
                                inner
                            ));
                        }
                    },
                    _ => {
                        return Err(format!(
                            "emit_dot_address Arrow: ft is {:?}, expected Pointer",
                            ptr_ft
                        ))
                    }
                };
                let mem = self.struct_member(&tag, member)?;
                let member_offset = i64::try_from(mem.offset)
                    .map_err(|_| "struct member offset is too large".to_string())?;
                let result = self.fresh_tmp(CType::Pointer);
                if member_offset > 0 {
                    self.emit(TackyInstr::Binary {
                        op: TackyBinaryOp::Add,
                        left: ptr,
                        right: TackyVal::Constant(member_offset),
                        dst: result.clone(),
                    });
                } else {
                    self.emit(TackyInstr::Copy {
                        src: ptr,
                        dst: result.clone(),
                    });
                }
                Ok(result)
            }
            _ => Err("emit_dot_address called on non-Dot/Arrow expression".to_string()),
        }
    }

    pub(super) fn dot_inner_tag(&self, exp: &Exp) -> TackyResult<String> {
        let ft = self.typeof_exp(exp);
        match ft {
            FullType::Struct(t) => Ok(t),
            FullType::Pointer(inner) | FullType::Array { elem: inner, .. } => match *inner {
                FullType::Struct(t) => Ok(t),
                _ => Err(format!("dot_inner_tag: pointer to non-struct: {:?}", inner)),
            },
            _ => Err(format!(
                "dot_inner_tag: non-struct type {:?} for {:?}",
                ft, exp
            )),
        }
    }

    pub(super) fn struct_member(&self, tag: &str, member: &str) -> TackyResult<StructMember> {
        let def = self
            .struct_defs
            .get(tag)
            .cloned()
            .ok_or_else(|| format!("Undefined struct: {}", tag))?;
        def.find_member(member)
            .cloned()
            .ok_or_else(|| format!("No member '{}' in struct {}", member, tag))
    }

    pub(super) fn bit_mask(width: u8) -> i64 {
        if width >= 64 {
            -1
        } else {
            ((1_u64 << width) - 1) as i64
        }
    }

    pub(super) fn bit_field_storage_type(mem: &StructMember) -> CType {
        if mem.member_type == CType::Bool {
            CType::UChar
        } else {
            mem.member_type
        }
    }

    pub(super) fn bit_field_promoted_type(mem: &StructMember, width: u8) -> CType {
        if width < 32 {
            CType::Int
        } else if width == 32 {
            if mem.member_type.is_signed() {
                CType::Int
            } else {
                CType::UInt
            }
        } else if mem.member_type.is_signed() {
            CType::Long
        } else {
            CType::ULong
        }
    }

    pub(super) fn mark_bit_precision(&mut self, value: &TackyVal, width: u8) {
        if let TackyVal::Var(name) = value {
            if width > 32 && width < 64 {
                self.bit_precisions.insert(name.clone(), width);
            }
        }
    }

    pub(super) fn bit_precision(&self, value: &TackyVal) -> Option<u8> {
        let TackyVal::Var(name) = value else {
            return None;
        };
        self.bit_precisions.get(name).copied()
    }

    pub(super) fn sign_extend_bit_field_value(
        &mut self,
        value: TackyVal,
        mem: &StructMember,
        width: u8,
    ) -> TackyVal {
        if !mem.member_type.is_signed() || width == 0 || width as i32 >= mem.member_type.size() * 8
        {
            return value;
        }
        let sign_bit = 1_i64 << (width - 1);
        let xored = self.fresh_tmp(mem.member_type);
        self.emit(TackyInstr::Binary {
            op: TackyBinaryOp::BitwiseXor,
            left: value,
            right: TackyVal::Constant(sign_bit),
            dst: xored.clone(),
        });
        let extended = self.fresh_tmp(mem.member_type);
        self.emit(TackyInstr::Binary {
            op: TackyBinaryOp::Sub,
            left: xored,
            right: TackyVal::Constant(sign_bit),
            dst: extended.clone(),
        });
        extended
    }

    pub(super) fn extract_bit_field(
        &mut self,
        unit: TackyVal,
        mem: &StructMember,
    ) -> TackyResult<TackyVal> {
        let Some(width) = mem.bit_width else {
            return Ok(unit);
        };
        let mut value = if mem.reverse_storage_order {
            self.byteswap_storage_value(unit, mem.member_type)
        } else {
            unit
        };
        if mem.bit_offset > 0 {
            let shifted = self.fresh_tmp(Self::bit_field_storage_type(mem));
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::ShiftRight,
                left: value,
                right: TackyVal::Constant(mem.bit_offset as i64),
                dst: shifted.clone(),
            });
            value = shifted;
        }
        if width as i32 == mem.member_type.size() * 8 {
            let promoted_type = Self::bit_field_promoted_type(mem, width);
            let value = self.convert_to(value, Self::bit_field_storage_type(mem), promoted_type);
            if !mem.member_type.is_signed() {
                self.mark_bit_precision(&value, width);
            }
            return Ok(value);
        }
        let masked = self.fresh_tmp(Self::bit_field_storage_type(mem));
        self.emit(TackyInstr::Binary {
            op: TackyBinaryOp::BitwiseAnd,
            left: value,
            right: TackyVal::Constant(Self::bit_mask(width)),
            dst: masked.clone(),
        });
        let value = self.sign_extend_bit_field_value(masked, mem, width);
        let promoted_type = Self::bit_field_promoted_type(mem, width);
        let value = self.convert_to(value, Self::bit_field_storage_type(mem), promoted_type);
        if !mem.member_type.is_signed() {
            self.mark_bit_precision(&value, width);
        }
        Ok(value)
    }

    pub(super) fn byteswap_storage_value(&mut self, value: TackyVal, ty: CType) -> TackyVal {
        match ty.size() {
            2 => self.byteswap_2(value, ty),
            4 => self.byteswap_4(value, ty),
            8 => self.byteswap_8(value, ty),
            _ => value,
        }
    }

    pub(super) fn bitwise_and_const(&mut self, value: TackyVal, ty: CType, mask: i64) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(TackyInstr::Binary {
            op: TackyBinaryOp::BitwiseAnd,
            left: value,
            right: TackyVal::Constant(mask),
            dst: dst.clone(),
        });
        dst
    }

    pub(super) fn shift_const(
        &mut self,
        op: TackyBinaryOp,
        value: TackyVal,
        ty: CType,
        bits: i64,
    ) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(TackyInstr::Binary {
            op,
            left: value,
            right: TackyVal::Constant(bits),
            dst: dst.clone(),
        });
        dst
    }

    pub(super) fn bitwise_or(&mut self, left: TackyVal, right: TackyVal, ty: CType) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(TackyInstr::Binary {
            op: TackyBinaryOp::BitwiseOr,
            left,
            right,
            dst: dst.clone(),
        });
        dst
    }

    pub(super) fn byteswap_2(&mut self, value: TackyVal, ty: CType) -> TackyVal {
        let lo = self.bitwise_and_const(value.clone(), ty, 0x00ff);
        let lo = self.shift_const(TackyBinaryOp::ShiftLeft, lo, ty, 8);
        let hi = self.shift_const(TackyBinaryOp::ShiftRight, value, ty, 8);
        let hi = self.bitwise_and_const(hi, ty, 0x00ff);
        self.bitwise_or(lo, hi, ty)
    }

    pub(super) fn byteswap_4(&mut self, value: TackyVal, ty: CType) -> TackyVal {
        let b0 = self.bitwise_and_const(value.clone(), ty, 0x000000ff);
        let b0 = self.shift_const(TackyBinaryOp::ShiftLeft, b0, ty, 24);
        let b1 = self.bitwise_and_const(value.clone(), ty, 0x0000ff00);
        let b1 = self.shift_const(TackyBinaryOp::ShiftLeft, b1, ty, 8);
        let b2 = self.shift_const(TackyBinaryOp::ShiftRight, value.clone(), ty, 8);
        let b2 = self.bitwise_and_const(b2, ty, 0x0000ff00);
        let b3 = self.shift_const(TackyBinaryOp::ShiftRight, value, ty, 24);
        let b3 = self.bitwise_and_const(b3, ty, 0x000000ff);
        let lo = self.bitwise_or(b0, b1, ty);
        let hi = self.bitwise_or(b2, b3, ty);
        self.bitwise_or(lo, hi, ty)
    }

    pub(super) fn byteswap_8(&mut self, value: TackyVal, ty: CType) -> TackyVal {
        let mut out = self.fresh_tmp(ty);
        self.emit(TackyInstr::Copy {
            src: TackyVal::Constant(0),
            dst: out.clone(),
        });
        for byte in 0..8 {
            let shifted = self.shift_const(TackyBinaryOp::ShiftRight, value.clone(), ty, byte * 8);
            let masked = self.bitwise_and_const(shifted, ty, 0xff);
            let moved = self.shift_const(TackyBinaryOp::ShiftLeft, masked, ty, (7 - byte) * 8);
            out = self.bitwise_or(out, moved, ty);
        }
        out
    }

    pub(super) fn store_bit_field_to_offset(
        &mut self,
        dst_name: String,
        mem: &StructMember,
        rhs: TackyVal,
    ) -> TackyResult<TackyVal> {
        let offset = i64::try_from(mem.offset)
            .map_err(|_| "bit-field member offset is too large".to_string())?;
        self.store_bit_field_to_absolute_offset(dst_name, mem, offset, rhs)
    }

    pub(super) fn store_bit_field_to_absolute_offset(
        &mut self,
        dst_name: String,
        mem: &StructMember,
        offset: i64,
        rhs: TackyVal,
    ) -> TackyResult<TackyVal> {
        self.store_bit_field(FieldLocation::Offset(dst_name, offset), mem, rhs)
    }

    pub(super) fn store_bit_field_to_ptr(
        &mut self,
        dst_ptr: TackyVal,
        mem: &StructMember,
        rhs: TackyVal,
    ) -> TackyResult<TackyVal> {
        self.store_bit_field(FieldLocation::Pointer(dst_ptr), mem, rhs)
    }

    fn load_field_unit(&mut self, location: &FieldLocation, ty: CType) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(match location {
            FieldLocation::Offset(name, offset) => TackyInstr::CopyFromOffset {
                src_name: name.clone(),
                offset: *offset,
                dst: dst.clone(),
            },
            FieldLocation::Pointer(ptr) => TackyInstr::Load {
                volatile: false,
                src_ptr: ptr.clone(),
                dst: dst.clone(),
            },
        });
        dst
    }

    fn store_field_unit(&mut self, location: FieldLocation, src: TackyVal) {
        self.emit(match location {
            FieldLocation::Offset(dst_name, offset) => TackyInstr::CopyToOffset {
                dst_name,
                offset,
                src,
            },
            FieldLocation::Pointer(dst_ptr) => TackyInstr::Store {
                volatile: false,
                dst_ptr,
                src,
            },
        });
    }

    fn field_part_location(&mut self, location: &FieldLocation, offset: usize) -> FieldLocation {
        let delta = offset as i64;
        match location {
            FieldLocation::Offset(name, offset) => {
                FieldLocation::Offset(name.clone(), offset + delta)
            }
            FieldLocation::Pointer(ptr) if delta == 0 => FieldLocation::Pointer(ptr.clone()),
            FieldLocation::Pointer(ptr) => {
                let dst = self.fresh_tmp(CType::Pointer);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Add,
                    left: ptr.clone(),
                    right: TackyVal::Constant(delta),
                    dst: dst.clone(),
                });
                FieldLocation::Pointer(dst)
            }
        }
    }

    pub(super) fn load_bit_field(
        &mut self,
        location: FieldLocation,
        mem: &StructMember,
    ) -> TackyResult<TackyVal> {
        let ty = Self::bit_field_storage_type(mem);
        if mem.size == ty.size() as usize {
            let unit = self.load_field_unit(&location, ty);
            return self.extract_bit_field(unit, mem);
        }
        let width = mem.bit_width.ok_or("missing bit-field width")?;
        let mut value = TackyVal::Constant(0);
        for part in field_parts(mem, width) {
            let loc = self.field_part_location(&location, part.offset);
            let mut bits = self.load_field_unit(&loc, part.ty);
            if mem.reverse_storage_order {
                bits = self.byteswap_storage_value(bits, part.ty);
            }
            bits = self.convert_to(bits, part.ty, CType::ULong);
            if part.skip != 0 {
                bits = self.shift_const(
                    TackyBinaryOp::ShiftRight,
                    bits,
                    CType::ULong,
                    part.skip.into(),
                );
            }
            if part.shift != 0 {
                bits = self.shift_const(
                    TackyBinaryOp::ShiftLeft,
                    bits,
                    CType::ULong,
                    part.shift.into(),
                );
            }
            value = self.bitwise_or(value, bits, CType::ULong);
        }
        let value = self.convert_to(value, CType::ULong, ty);
        let aligned = StructMember {
            bit_offset: 0,
            reverse_storage_order: false,
            ..mem.clone()
        };
        self.extract_bit_field(value, &aligned)
    }

    fn store_bit_field(
        &mut self,
        location: FieldLocation,
        mem: &StructMember,
        rhs: TackyVal,
    ) -> TackyResult<TackyVal> {
        let width = mem.bit_width.ok_or("missing bit-field width")?;
        let ty = Self::bit_field_storage_type(mem);
        let rhs_masked = self.bitwise_and_const(rhs, ty, Self::bit_mask(width));
        for part in field_parts(mem, width) {
            let loc = self.field_part_location(&location, part.offset);
            let mut bits = rhs_masked.clone();
            if part.shift != 0 {
                bits = self.shift_const(TackyBinaryOp::ShiftRight, bits, ty, part.shift.into());
            }
            bits = self.convert_to(bits, ty, part.ty);
            if part.skip != 0 {
                bits = self.shift_const(TackyBinaryOp::ShiftLeft, bits, part.ty, part.skip.into());
            }
            if i32::from(part.width) < part.ty.size() * 8 {
                let mask = Self::bit_mask(part.width) << part.skip;
                let mut unit = self.load_field_unit(&loc, part.ty);
                if mem.reverse_storage_order {
                    unit = self.byteswap_storage_value(unit, part.ty);
                }
                let cleared = self.bitwise_and_const(unit, part.ty, !mask);
                bits = self.bitwise_and_const(bits, part.ty, mask);
                bits = self.bitwise_or(cleared, bits, part.ty);
            }
            if mem.reverse_storage_order {
                bits = self.byteswap_storage_value(bits, part.ty);
            }
            self.store_field_unit(loc, bits);
        }
        Ok(self.sign_extend_bit_field_value(rhs_masked, mem, width))
    }

    pub(super) fn access_struct_member(
        &mut self,
        struct_addr: TackyVal,
        tag: String,
        member: &str,
    ) -> TackyResult<(TackyVal, CType)> {
        let mem = self.struct_member(&tag, member)?;
        let mem_type = mem.member_type;
        let mem_offset = i64::try_from(mem.offset)
            .map_err(|_| "struct member offset is too large".to_string())?;
        let mem_ft = mem.member_full_type.clone();

        let mem_ptr = self.fresh_tmp(CType::Pointer);
        if mem_offset > 0 {
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: struct_addr,
                right: TackyVal::Constant(mem_offset),
                dst: mem_ptr.clone(),
            });
        } else {
            self.emit(TackyInstr::Copy {
                src: struct_addr,
                dst: mem_ptr.clone(),
            });
        }

        if mem_ft.is_array() {
            // Array member: return pointer (decayed)
            let result_ft = FullType::Pointer(Box::new(match &mem_ft {
                FullType::Array { elem, .. } => *elem.clone(),
                _ => mem_ft.clone(),
            }));
            let result = self.fresh_tmp_full(&result_ft);
            self.emit(TackyInstr::Copy {
                src: mem_ptr,
                dst: result.clone(),
            });
            Ok((result, CType::Pointer))
        } else if mem_ft.is_struct() {
            // Struct member: return pointer to it (not loaded)
            let result_ft = FullType::Pointer(Box::new(mem_ft));
            let result = self.fresh_tmp_full(&result_ft);
            self.emit(TackyInstr::Copy {
                src: mem_ptr,
                dst: result.clone(),
            });
            Ok((result, CType::Pointer))
        } else {
            // Scalar member: load the value
            let result = if mem.bit_width.is_some() {
                self.load_bit_field(FieldLocation::Pointer(mem_ptr), &mem)?
            } else {
                let result = self.fresh_tmp_full(&mem_ft);
                self.emit(TackyInstr::Load {
                    volatile: false,
                    src_ptr: mem_ptr,
                    dst: result.clone(),
                });
                result
            };
            let result_type = mem
                .bit_width
                .map(|width| Self::bit_field_promoted_type(&mem, width))
                .unwrap_or(mem_type);
            Ok((result, result_type))
        }
    }

    /// Get the address of a struct value, handling deref temps correctly
    pub(super) fn get_struct_addr(&mut self, val: TackyVal) -> TackyVal {
        if let TackyVal::Var(ref n) = val {
            if self.array_sizes.contains_key(n) || self.get_full_type(n).is_vector() {
                // Proper aggregate/vector variable — take its address
                let a = self.fresh_tmp(CType::Pointer);
                self.emit(TackyInstr::GetAddress {
                    src: val,
                    dst: a.clone(),
                });
                return a;
            }
        }
        // Deref temp or pointer — use directly
        val
    }

    /// AAPCS64 passes large composites by pointer to a caller-owned copy.
    fn emit_aarch64_indirect_struct_arg(
        &mut self,
        value: TackyVal,
        value_type: &FullType,
        tag: &str,
        size: usize,
    ) -> TackyVal {
        let src = if value_type.is_struct() {
            let addr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: value,
                dst: addr.clone(),
            });
            addr
        } else {
            value
        };
        let copy = self.fresh_tmp_full(&FullType::Struct(tag.to_string()));
        let TackyVal::Var(copy_name) = &copy else {
            unreachable!()
        };
        self.emit_struct_copy_to(src, copy_name, size);
        let addr = self.fresh_tmp(CType::Pointer);
        self.emit(TackyInstr::GetAddress {
            src: copy,
            dst: addr.clone(),
        });
        addr
    }

    /// Emit a word-by-word struct copy from src address to dst name
    pub(super) fn emit_struct_copy_to(
        &mut self,
        src_addr: TackyVal,
        dst_name: &str,
        struct_size: usize,
    ) {
        if let Some(ty) = self
            .vector_object(dst_name)
            .filter(|ty| ty.size() as usize == struct_size)
        {
            let value = self.fresh_tmp(ty);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: src_addr,
                dst: value.clone(),
            });
            self.emit(TackyInstr::CopyToOffset {
                src: value,
                dst_name: dst_name.to_string(),
                offset: 0,
            });
            return;
        }
        if let Some(ty) = self.vector_members(dst_name, struct_size) {
            for offset in (0..struct_size as i64).step_by(ty.size() as usize) {
                let address = self.fresh_tmp(CType::Pointer);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Add,
                    left: src_addr.clone(),
                    right: TackyVal::Constant(offset),
                    dst: address.clone(),
                });
                let value = self.fresh_tmp(ty);
                self.emit(TackyInstr::Load {
                    volatile: false,
                    src_ptr: address,
                    dst: value.clone(),
                });
                self.emit(TackyInstr::CopyToOffset {
                    src: value,
                    dst_name: dst_name.to_string(),
                    offset,
                });
            }
            return;
        }
        if struct_size > 128 {
            let dst_addr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: TackyVal::Var(dst_name.to_string()),
                dst: dst_addr.clone(),
            });
            self.emit_struct_copy_ptr_to_ptr(src_addr, dst_addr, struct_size);
            return;
        }
        let mut off = 0usize;
        while off + 8 <= struct_size {
            let ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: src_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: ptr.clone(),
            });
            let tmp = self.fresh_tmp(CType::Long);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr,
                dst: tmp.clone(),
            });
            self.emit(TackyInstr::CopyToOffset {
                src: tmp,
                dst_name: dst_name.to_string(),
                offset: off as i64,
            });
            off += 8;
        }
        while off + 4 <= struct_size {
            let ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: src_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: ptr.clone(),
            });
            let tmp = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr,
                dst: tmp.clone(),
            });
            self.emit(TackyInstr::CopyToOffset {
                src: tmp,
                dst_name: dst_name.to_string(),
                offset: off as i64,
            });
            off += 4;
        }
        while off < struct_size {
            let ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: src_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: ptr.clone(),
            });
            let tmp = self.fresh_tmp(CType::Char);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr,
                dst: tmp.clone(),
            });
            self.emit(TackyInstr::CopyToOffset {
                src: tmp,
                dst_name: dst_name.to_string(),
                offset: off as i64,
            });
            off += 1;
        }
    }

    /// Emit struct copy from src address to dst address (both pointers)
    /// Copies a complex object into a fresh temporary of its synthetic ABI
    /// struct type (see `complex_abi_struct_name`).
    /// Load one scalar member of an aggregate argument into a fresh temporary.
    /// `struct_var_name` is the aggregate variable when the value is an lvalue;
    /// otherwise `struct_addr` points at the aggregate bytes.
    fn emit_aggregate_member_load(
        &mut self,
        struct_var_name: &Option<String>,
        struct_addr: &TackyVal,
        offset: i64,
        ty: CType,
    ) -> TackyResult<TackyVal> {
        let tmp = self.fresh_tmp(ty);
        if let Some(sname) = struct_var_name {
            self.emit(TackyInstr::CopyFromOffset {
                src_name: sname.clone(),
                offset,
                dst: tmp.clone(),
            });
        } else {
            let ptr = self.fresh_tmp(CType::Pointer);
            if offset > 0 {
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Add,
                    left: struct_addr.clone(),
                    right: TackyVal::Constant(offset),
                    dst: ptr.clone(),
                });
            } else {
                self.emit(TackyInstr::Copy {
                    src: struct_addr.clone(),
                    dst: ptr.clone(),
                });
            }
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr,
                dst: tmp.clone(),
            });
        }
        Ok(tmp)
    }

    /// Registers are stored and loaded whole, which can exceed the structure.
    fn complex_abi_object(&mut self, tag: String) -> TackyVal {
        let size = self.struct_defs.get(&tag).map_or(0, |def| def.size);
        let object = self.fresh_tmp_full(&FullType::Struct(tag));
        if let TackyVal::Var(name) = &object {
            self.array_sizes
                .insert(name.clone(), size.next_multiple_of(8));
        }
        object
    }

    pub(super) fn complex_to_abi_struct(
        &mut self,
        complex_addr: TackyVal,
        complex_ft: &FullType,
    ) -> TackyResult<Option<TackyVal>> {
        let Some(tag) = self.complex_abi_struct_tag(complex_ft) else {
            return Ok(None);
        };
        let size = complex_ft
            .checked_byte_size_with(&self.struct_defs)
            .ok_or_else(|| "complex object is too large".to_string())?;
        let result = self.complex_abi_object(tag);
        let result_addr = self.fresh_tmp(CType::Pointer);
        self.emit(TackyInstr::GetAddress {
            src: result.clone(),
            dst: result_addr.clone(),
        });
        self.emit_struct_copy_ptr_to_ptr(complex_addr, result_addr, size);
        Ok(Some(result))
    }

    /// Copies a value returned in the synthetic ABI struct into a complex temporary.
    pub(super) fn abi_struct_to_complex(
        &mut self,
        struct_val: TackyVal,
        complex_ft: &FullType,
    ) -> TackyResult<TackyVal> {
        let size = complex_ft
            .checked_byte_size_with(&self.struct_defs)
            .ok_or_else(|| "complex object is too large".to_string())?;
        let result = self.fresh_tmp_full(complex_ft);
        if let TackyVal::Var(ref name) = result {
            self.array_sizes.insert(name.clone(), size);
        }
        let src_addr = self.fresh_tmp(CType::Pointer);
        self.emit(TackyInstr::GetAddress {
            src: struct_val,
            dst: src_addr.clone(),
        });
        let dst_addr = self.fresh_tmp(CType::Pointer);
        self.emit(TackyInstr::GetAddress {
            src: result.clone(),
            dst: dst_addr.clone(),
        });
        self.emit_struct_copy_ptr_to_ptr(src_addr, dst_addr, size);
        Ok(result)
    }

    pub(super) fn emit_struct_copy_ptr_to_ptr(
        &mut self,
        src_addr: TackyVal,
        dst_addr: TackyVal,
        struct_size: usize,
    ) {
        let register = [&src_addr, &dst_addr].into_iter().find_map(|address| {
            let TackyVal::Var(name) = address else {
                return None;
            };
            let ty = *self.vector_addresses.get(name)?;
            (ty.size() as usize == struct_size).then_some(ty)
        });
        if let Some(ty) = register {
            let value = self.fresh_tmp(ty);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: src_addr,
                dst: value.clone(),
            });
            self.emit(TackyInstr::Store {
                volatile: false,
                src: value,
                dst_ptr: dst_addr,
            });
            return;
        }
        let mut off = 0usize;
        if struct_size > 128 {
            let bulk_size = struct_size / 8 * 8;
            let offset = self.fresh_tmp(CType::Long);
            self.emit(TackyInstr::Copy {
                src: TackyVal::Constant(0),
                dst: offset.clone(),
            });
            let loop_label = self.fresh_label("aggregate_copy");
            self.emit(TackyInstr::Label(loop_label.clone()));
            let src_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: src_addr.clone(),
                right: offset.clone(),
                dst: src_ptr.clone(),
            });
            let word = self.fresh_tmp(CType::Long);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr,
                dst: word.clone(),
            });
            let dst_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: dst_addr.clone(),
                right: offset.clone(),
                dst: dst_ptr.clone(),
            });
            self.emit(TackyInstr::Store {
                volatile: false,
                src: word,
                dst_ptr,
            });
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: offset.clone(),
                right: TackyVal::Constant(8),
                dst: offset.clone(),
            });
            let more = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::LessThan,
                left: offset,
                right: TackyVal::Constant(bulk_size as i64),
                dst: more.clone(),
            });
            self.emit(TackyInstr::JumpIfNotZero(more, loop_label));
            off = bulk_size;
        }
        while off + 8 <= struct_size {
            let src_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: src_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: src_ptr.clone(),
            });
            let tmp = self.fresh_tmp(CType::Long);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr,
                dst: tmp.clone(),
            });
            let dst_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: dst_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: dst_ptr.clone(),
            });
            self.emit(TackyInstr::Store {
                volatile: false,
                src: tmp,
                dst_ptr,
            });
            off += 8;
        }
        while off + 4 <= struct_size {
            let src_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: src_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: src_ptr.clone(),
            });
            let tmp = self.fresh_tmp(CType::Int);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr,
                dst: tmp.clone(),
            });
            let dst_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: dst_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: dst_ptr.clone(),
            });
            self.emit(TackyInstr::Store {
                volatile: false,
                src: tmp,
                dst_ptr,
            });
            off += 4;
        }
        while off < struct_size {
            let src_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: src_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: src_ptr.clone(),
            });
            let tmp = self.fresh_tmp(CType::Char);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr,
                dst: tmp.clone(),
            });
            let dst_ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Add,
                left: dst_addr.clone(),
                right: TackyVal::Constant(off as i64),
                dst: dst_ptr.clone(),
            });
            self.emit(TackyInstr::Store {
                volatile: false,
                src: tmp,
                dst_ptr,
            });
            off += 1;
        }
    }

    /// Compute the address for a subscript expression a[i].
    /// Returns (pointer_to_element, element_type)
    /// Returns (pointer_to_element, element_ctype, element_full_type)
    pub(super) fn emit_subscript_addr(
        &mut self,
        arr: Exp,
        idx: Exp,
    ) -> TackyResult<(TackyVal, CType, FullType)> {
        // `arr[j][i]` / `s.val[j][i]` on a vector stored in memory: index
        // from the vector's own address. Evaluating it as a value would copy
        // it, and stores through the copy would be lost.
        if matches!(
            arr,
            Exp::Subscript(_, _)
                | Exp::Dot(_, _)
                | Exp::Arrow(_, _)
                | Exp::Unary(UnaryOp::Deref, _)
        ) {
            if let FullType::Vector { elem, .. } = self.typeof_exp(&arr) {
                let elem_full = elem.as_ref().clone();
                let elem_type = elem_full.to_ctype();
                let (base, _) = self.emit_exp(Exp::Unary(UnaryOp::AddrOf, Box::new(arr)))?;
                let (index, index_type) = self.emit_exp(idx)?;
                let index = self.convert_to(index, index_type, CType::ptrdiff_type());
                let scale = elem_full
                    .checked_byte_size_with(&self.struct_defs)
                    .and_then(|size| i64::try_from(size).ok())
                    .ok_or_else(|| "vector subscript element size is too large".to_string())?;
                let ptr = self.fresh_tmp_full(&FullType::Pointer(Box::new(elem_full.clone())));
                self.emit(TackyInstr::AddPtr {
                    ptr: base,
                    index,
                    scale,
                    dst: ptr.clone(),
                });
                return Ok((ptr, elem_type, elem_full));
            }
        }
        let (first_val, first_type) = self.emit_exp(arr)?;
        let (second_val, second_type) = self.emit_exp(idx)?;

        // Normalize: pointer first, index second
        let first_full = self.val_full_type(&first_val);
        if let FullType::Vector { elem, .. } = first_full.clone() {
            let elem_full = elem.as_ref().clone();
            let elem_type = elem_full.to_ctype();
            let idx_long = self.convert_to(second_val, second_type, CType::ptrdiff_type());
            let scale = elem_full
                .checked_byte_size_with(&self.struct_defs)
                .and_then(|size| i64::try_from(size).ok())
                .ok_or_else(|| "vector subscript element size is too large".to_string())?;
            let base_ptr = self.fresh_tmp_full(&FullType::Pointer(Box::new(elem_full.clone())));
            self.emit(TackyInstr::GetAddress {
                src: first_val,
                dst: base_ptr.clone(),
            });
            let ptr = self.fresh_tmp_full(&FullType::Pointer(Box::new(elem_full.clone())));
            self.emit(TackyInstr::AddPtr {
                ptr: base_ptr,
                index: idx_long,
                scale,
                dst: ptr.clone(),
            });
            return Ok((ptr, elem_type, elem_full));
        }
        let pointer_like = |ty: CType, full: &FullType| {
            ty == CType::Pointer || full.is_pointer() || full.is_array()
        };
        if !pointer_like(first_type, &first_full) {
            let second_full = self.val_full_type(&second_val);
            if !pointer_like(second_type, &second_full) {
                return Err("subscripted value is not an array, pointer, or vector".to_string());
            }
        }
        let (arr_val, idx_val, idx_type, arr_full) =
            if first_full.is_pointer() || first_type == CType::Pointer {
                (first_val, second_val, second_type, first_full)
            } else {
                let second_full = self.val_full_type(&second_val);
                (second_val, first_val, first_type, second_full)
            };
        let (elem_full, stride) = match &arr_full {
            FullType::Pointer(inner) => (inner.as_ref().clone(), self.emit_stride(inner)?),
            _ => {
                // Fallback to old approach
                let elem_type = if let TackyVal::Var(ref name) = arr_val {
                    self.deref_type(name)
                } else {
                    CType::Int
                };
                (
                    FullType::Scalar(elem_type),
                    TackyVal::Constant(elem_type.size() as i64),
                )
            }
        };
        let elem_type = elem_full.to_ctype();

        let idx_long = self.convert_to(idx_val, idx_type, CType::ptrdiff_type());
        // A stride only known at run time cannot be part of an addressing mode.
        let (index, scale) = match stride {
            TackyVal::Constant(scale) => (idx_long, scale),
            stride => (self.emit_scaled_index(idx_long, stride), 1),
        };
        let result_ptr_type = FullType::Pointer(Box::new(elem_full.clone()));
        let ptr = self.fresh_tmp_full(&result_ptr_type);
        self.emit(TackyInstr::AddPtr {
            ptr: arr_val.clone(),
            index,
            scale,
            dst: ptr.clone(),
        });

        // Propagate pointee metadata to the derived pointer value.
        if let TackyVal::Var(ref pname) = ptr {
            if let TackyVal::Var(ref aname) = arr_val {
                if let Some(info) = self.deref_info(aname) {
                    self.ptr_info.insert(pname.clone(), info);
                } else {
                    self.ptr_info.insert(pname.clone(), (elem_type, 1));
                }
            }
        }

        Ok((ptr, elem_type, elem_full))
    }

    pub(super) fn emit_vector_lane_value(
        &mut self,
        value: TackyVal,
        value_ft: FullType,
        elem_type: CType,
        elem_size: usize,
        lane: usize,
    ) -> TackyResult<TackyVal> {
        if value_ft.is_vector() {
            if let TackyVal::Var(name) = value {
                let lane_value = self.fresh_tmp(elem_type);
                self.emit(TackyInstr::CopyFromOffset {
                    src_name: name,
                    offset: Self::checked_offset(
                        0,
                        lane.checked_mul(elem_size)
                            .ok_or_else(|| "vector lane offset is too large".to_string())?,
                        "vector lane",
                    )?,
                    dst: lane_value.clone(),
                });
                return Ok(lane_value);
            }
            let addr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::GetAddress {
                src: value,
                dst: addr.clone(),
            });
            let ptr = self.fresh_tmp(CType::Pointer);
            self.emit(TackyInstr::AddPtr {
                ptr: addr,
                index: TackyVal::Constant(lane as i64),
                scale: i64::try_from(elem_size)
                    .map_err(|_| "vector lane size is too large".to_string())?,
                dst: ptr.clone(),
            });
            let lane_value = self.fresh_tmp(elem_type);
            self.emit(TackyInstr::Load {
                volatile: false,
                src_ptr: ptr,
                dst: lane_value.clone(),
            });
            Ok(lane_value)
        } else {
            Ok(self.convert_to(value, value_ft.to_ctype(), elem_type))
        }
    }

    pub(super) fn emit_complex_component_value(
        &mut self,
        value: TackyVal,
        value_ft: FullType,
        elem_type: CType,
        _elem_size: usize,
        lane: usize,
    ) -> TackyResult<TackyVal> {
        if value_ft.is_complex() {
            let TackyVal::Var(name) = value else {
                return Err("complex values must lower to addressable temporaries".to_string());
            };
            let FullType::Vector { elem, .. } = value_ft.clone() else {
                return Err("internal error: expected complex vector type".to_string());
            };
            let source_elem_type = elem.to_ctype();
            let source_elem_size = elem
                .checked_byte_size_with(&self.struct_defs)
                .ok_or_else(|| "complex component size is too large".to_string())?;
            let dst = self.fresh_tmp(source_elem_type);
            self.emit(TackyInstr::CopyFromOffset {
                src_name: name,
                offset: Self::checked_offset(
                    0,
                    lane.checked_mul(source_elem_size)
                        .ok_or_else(|| "complex component offset is too large".to_string())?,
                    "complex component",
                )?,
                dst: dst.clone(),
            });
            Ok(self.convert_to(dst, source_elem_type, elem_type))
        } else if lane == 0 {
            Ok(self.convert_to(value, value_ft.to_ctype(), elem_type))
        } else {
            Ok(self.convert_to(TackyVal::Constant(0), CType::Int, elem_type))
        }
    }

    // Lower full-width vector operations through the existing memory
    // operand and clobber machinery. Both sources are read before storing.
    /// Real part of `value` as `ty`, and the imaginary part if it has one.
    /// A real operand does not take part in complex arithmetic as `x + 0i`:
    /// that would lose the sign of zeros and turn infinities into NaNs.
    fn complex_operand(
        &mut self,
        value: TackyVal,
        ft: FullType,
        ty: CType,
    ) -> TackyResult<(TackyVal, Option<TackyVal>)> {
        let size = ty.size() as usize;
        let real = self.emit_complex_component_value(value.clone(), ft.clone(), ty, size, 0)?;
        let imag = if ft.is_complex() {
            Some(self.emit_complex_component_value(value, ft, ty, size, 1)?)
        } else {
            None
        };
        Ok((real, imag))
    }

    fn emit_arithmetic(
        &mut self,
        op: TackyBinaryOp,
        left: &TackyVal,
        right: &TackyVal,
        ty: CType,
    ) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(TackyInstr::Binary {
            op,
            left: left.clone(),
            right: right.clone(),
            dst: dst.clone(),
        });
        dst
    }

    fn emit_negation(&mut self, src: TackyVal, ty: CType) -> TackyVal {
        let dst = self.fresh_tmp(ty);
        self.emit(TackyInstr::Unary {
            op: TackyUnaryOp::Negate,
            src,
            dst: dst.clone(),
        });
        dst
    }

    pub(super) fn emit_complex_binary(
        &mut self,
        op: BinaryOp,
        (left, left_ft): (TackyVal, FullType),
        (right, right_ft): (TackyVal, FullType),
        result_ft: &FullType,
    ) -> TackyResult<(TackyVal, CType)> {
        use TackyBinaryOp::{Add, BitwiseAnd, BitwiseOr, Div, Equal, Mul, NotEqual, Sub};
        let FullType::Vector { elem, .. } = result_ft else {
            return Err("internal error: expected complex vector type".to_string());
        };
        let ty = elem.to_ctype();
        let (a, b) = self.complex_operand(left, left_ft, ty)?;
        let (c, d) = self.complex_operand(right, right_ft, ty)?;
        let zero = self.convert_to(TackyVal::Constant(0), CType::Int, ty);
        let (real, imag) = match op {
            BinaryOp::Add => {
                let imag = match (&b, &d) {
                    (Some(b), Some(d)) => self.emit_arithmetic(Add, b, d, ty),
                    (Some(part), None) | (None, Some(part)) => part.clone(),
                    (None, None) => zero,
                };
                (self.emit_arithmetic(Add, &a, &c, ty), imag)
            }
            BinaryOp::Sub => {
                let imag = match (b, d) {
                    (Some(b), Some(d)) => self.emit_arithmetic(Sub, &b, &d, ty),
                    (Some(b), None) => b,
                    (None, Some(d)) => self.emit_negation(d, ty),
                    (None, None) => zero,
                };
                (self.emit_arithmetic(Sub, &a, &c, ty), imag)
            }
            BinaryOp::Mul => match (&b, &d) {
                (Some(b), Some(d)) => return self.emit_complex_product([&a, b, &c, d], result_ft),
                (Some(b), None) => (
                    self.emit_arithmetic(Mul, &a, &c, ty),
                    self.emit_arithmetic(Mul, b, &c, ty),
                ),
                (None, d) => (
                    self.emit_arithmetic(Mul, &a, &c, ty),
                    self.emit_arithmetic(Mul, &a, d.as_ref().unwrap_or(&zero), ty),
                ),
            },
            BinaryOp::Div => {
                let b = b.unwrap_or(zero);
                match d {
                    None => (
                        self.emit_arithmetic(Div, &a, &c, ty),
                        self.emit_arithmetic(Div, &b, &c, ty),
                    ),
                    Some(d) if ty.is_floating() => {
                        // The library avoids overflow in the denominator and
                        // gives the infinities that C Annex G asks for.
                        let quotient =
                            self.emit_complex_library_call("div", [&a, &b, &c, &d], result_ft)?;
                        return Ok((quotient, ty));
                    }
                    Some(d) => {
                        let mut sum = |op, [w, x, y, z]: [&TackyVal; 4]| {
                            let left = self.emit_arithmetic(Mul, w, x, ty);
                            let right = self.emit_arithmetic(Mul, y, z, ty);
                            self.emit_arithmetic(op, &left, &right, ty)
                        };
                        let denominator = sum(Add, [&c, &c, &d, &d]);
                        let real = sum(Add, [&a, &c, &b, &d]);
                        let imag = sum(Sub, [&b, &c, &a, &d]);
                        (
                            self.emit_arithmetic(Div, &real, &denominator, ty),
                            self.emit_arithmetic(Div, &imag, &denominator, ty),
                        )
                    }
                }
            }
            BinaryOp::Equal | BinaryOp::NotEqual => {
                let (compare, combine) = if matches!(op, BinaryOp::Equal) {
                    (Equal, BitwiseAnd)
                } else {
                    (NotEqual, BitwiseOr)
                };
                let (b, d) = (b.unwrap_or(zero.clone()), d.unwrap_or(zero));
                let real = self.emit_arithmetic(compare.clone(), &a, &c, CType::Int);
                let imag = self.emit_arithmetic(compare, &b, &d, CType::Int);
                let both = self.emit_arithmetic(combine, &real, &imag, CType::Int);
                return Ok((both, CType::Int));
            }
            _ => return Err("unsupported complex operator".to_string()),
        };
        Ok((self.new_complex_value(real, imag, result_ft)?, ty))
    }

    fn new_complex_value(
        &mut self,
        real: TackyVal,
        imag: TackyVal,
        ft: &FullType,
    ) -> TackyResult<TackyVal> {
        let result = self.fresh_tmp_full(ft);
        self.assign_complex_parts(&result, real, imag, ft)?;
        Ok(result)
    }

    fn assign_complex_parts(
        &mut self,
        object: &TackyVal,
        real: TackyVal,
        imag: TackyVal,
        ft: &FullType,
    ) -> TackyResult<()> {
        let TackyVal::Var(name) = object else {
            return Err("complex result must be addressable".to_string());
        };
        let size = ft.byte_size_with(&self.struct_defs) / 2;
        for (part, offset) in [(real, 0), (imag, size)] {
            self.emit(TackyInstr::CopyToOffset {
                src: part,
                dst_name: name.clone(),
                offset: Self::checked_offset(0, offset, "complex result")?,
            });
        }
        Ok(())
    }

    /// `(a + bi) * (c + di)`. Infinite operands can make both parts NaN, in
    /// which case the library works out the proper result.
    fn emit_complex_product(
        &mut self,
        [a, b, c, d]: [&TackyVal; 4],
        ft: &FullType,
    ) -> TackyResult<(TackyVal, CType)> {
        let ty = ft.to_ctype();
        let ac = self.emit_arithmetic(TackyBinaryOp::Mul, a, c, ty);
        let bd = self.emit_arithmetic(TackyBinaryOp::Mul, b, d, ty);
        let ad = self.emit_arithmetic(TackyBinaryOp::Mul, a, d, ty);
        let bc = self.emit_arithmetic(TackyBinaryOp::Mul, b, c, ty);
        let real = self.emit_arithmetic(TackyBinaryOp::Sub, &ac, &bd, ty);
        let imag = self.emit_arithmetic(TackyBinaryOp::Add, &ad, &bc, ty);
        let result = self.new_complex_value(real.clone(), imag.clone(), ft)?;
        if ty.is_floating() {
            let done = self.fresh_label("complex_product");
            for part in [&real, &imag] {
                let nan = self.emit_arithmetic(TackyBinaryOp::NotEqual, part, part, CType::Int);
                self.emit(TackyInstr::JumpIfZero(nan, done.clone()));
            }
            let exact = self.emit_complex_library_call("mul", [a, b, c, d], ft)?;
            let (real, imag) = self.complex_operand(exact, ft.clone(), ty)?;
            self.assign_complex_parts(&result, real, imag.unwrap_or(TackyVal::Constant(0)), ft)?;
            self.emit(TackyInstr::Label(done));
        }
        Ok((result, ty))
    }

    /// Call `__muldc3`, `__divdc3` or their variants for other formats.
    fn emit_complex_library_call(
        &mut self,
        operation: &str,
        parts: [&TackyVal; 4],
        ft: &FullType,
    ) -> TackyResult<TackyVal> {
        let ty = ft.to_ctype();
        let mode = match ty {
            CType::Float => "sc3",
            CType::Double => "dc3",
            _ if self.target.arch == crate::target::Arch::AArch64 => "tc3",
            _ => "xc3",
        };
        let name = format!("__{operation}{mode}");
        self.func_types
            .insert(name.clone(), (ty, vec![ty; 4], None, false));
        self.func_full_types.insert(name.clone(), ft.clone());
        self.func_param_full_types
            .insert(name.clone(), vec![FullType::Scalar(ty); 4]);
        let mut args = Vec::with_capacity(4);
        for part in parts {
            let value = self.fresh_tmp(ty);
            self.emit(TackyInstr::Copy {
                src: part.clone(),
                dst: value.clone(),
            });
            let TackyVal::Var(value) = value else {
                return Err("internal error: temporary is not a variable".to_string());
            };
            args.push(Exp::Var(value));
        }
        Ok(self.emit_function_call(name, args, false)?.0)
    }

    /// Whether either part of a complex value is nonzero.
    pub(super) fn complex_truth(&mut self, value: TackyVal, ft: FullType) -> TackyResult<TackyVal> {
        let zero = (TackyVal::Constant(0), FullType::Scalar(CType::Int));
        let common = ft
            .common_complex(&zero.1)
            .ok_or_else(|| "internal error: expected complex type".to_string())?;
        Ok(self
            .emit_complex_binary(BinaryOp::NotEqual, (value, ft), zero, &common)?
            .0)
    }

    /// Convert to a complex type. Values of other types are left alone.
    pub(super) fn convert_to_complex(
        &mut self,
        value: TackyVal,
        value_type: CType,
        target: &FullType,
    ) -> TackyResult<TackyVal> {
        let value_ft = self.val_full_type(&value);
        if !target.is_complex() || &value_ft == target {
            return Ok(value);
        }
        let result = self.fresh_tmp_full(target);
        if let TackyVal::Var(ref name) = result {
            self.emit_complex_value_to_offset(name, target, value, value_type, value_ft, 0)?;
        }
        Ok(result)
    }

    /// `*ptr op= right` for a complex number or vector.
    pub(super) fn emit_wide_compound_assign(
        &mut self,
        op: BinaryOp,
        ptr: TackyVal,
        ft: &FullType,
        right: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        let size = ft.byte_size_with(&self.struct_defs);
        let current = self.fresh_tmp_full(ft);
        let TackyVal::Var(name) = current else {
            return Err("vector compound assignment requires a named temporary".to_string());
        };
        self.emit_struct_copy_to(ptr.clone(), &name, size);
        let (result, result_type) = self.emit_binary(op, Exp::Var(name), right)?;
        let result = self.convert_to_complex(result, result_type, ft)?;
        let source = self.get_struct_addr(result.clone());
        self.emit_struct_copy_ptr_to_ptr(source, ptr, size);
        Ok((result, ft.to_ctype()))
    }

    pub(super) fn emit_binary(
        &mut self,
        op: BinaryOp,
        left: Exp,
        right: Exp,
    ) -> TackyResult<(TackyVal, CType)> {
        let vector_comparison_elem = if is_comparison_op(&op) {
            match (self.typeof_exp(&left), self.typeof_exp(&right)) {
                (FullType::Vector { elem, .. }, _) | (_, FullType::Vector { elem, .. }) => {
                    Some(elem.to_ctype())
                }
                _ => None,
            }
        } else {
            None
        };
        let (l, l_type) = self.emit_exp(left)?;
        let (r, r_type) = self.emit_exp(right)?;
        let bit_precision = self.bit_precision(&l).max(self.bit_precision(&r));
        let l_full = self.val_full_type(&l);
        let r_full = self.val_full_type(&r);

        if let Some(complex_ft) = l_full.common_complex(&r_full) {
            return self.emit_complex_binary(op, (l, l_full), (r, r_full), &complex_ft);
        }

        if is_comparison_op(&op) && (l_full.is_vector() || r_full.is_vector()) {
            let vector_ft = if l_full.is_vector() {
                l_full.clone()
            } else {
                r_full.clone()
            };
            let FullType::Vector { elem, lanes, .. } = vector_ft.clone() else {
                return Err("internal error: expected vector type".to_string());
            };
            let elem_type = elem.to_ctype();
            let elem_size = elem.byte_size_with(&self.struct_defs);
            let compared = Self::convert_binop(op.clone())?;
            if let Some(result) = self.simd_binary(&compared, &vector_ft, [&l, &r])? {
                return Ok((result, vector_ft.to_ctype()));
            }
            let result = self.fresh_tmp_full(&vector_ft);
            let TackyVal::Var(result_name) = result.clone() else {
                return Err("vector comparison result must be addressable".to_string());
            };
            self.zero_init_local(&result_name, vector_ft.byte_size_with(&self.struct_defs));
            let tacky_op = Self::convert_binop(op)?;
            for lane in 0..lanes {
                let left_lane = self.emit_vector_lane_value(
                    l.clone(),
                    l_full.clone(),
                    elem_type,
                    elem_size,
                    lane,
                )?;
                let right_lane = self.emit_vector_lane_value(
                    r.clone(),
                    r_full.clone(),
                    elem_type,
                    elem_size,
                    lane,
                )?;
                // The backends compare whole registers.
                let promoted = elem_type.promote();
                let left_lane = self.convert_to(left_lane, elem_type, promoted);
                let right_lane = self.convert_to(right_lane, elem_type, promoted);
                let cmp = self.fresh_tmp(CType::Int);
                self.emit(TackyInstr::Binary {
                    op: tacky_op.clone(),
                    left: left_lane,
                    right: right_lane,
                    dst: cmp.clone(),
                });
                let bool_as_elem = self.convert_to(cmp, CType::Int, elem_type);
                let lane_mask = self.fresh_tmp(elem_type);
                let zero = self.convert_to(TackyVal::Constant(0), CType::Int, elem_type);
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Sub,
                    left: zero,
                    right: bool_as_elem,
                    dst: lane_mask.clone(),
                });
                self.emit(TackyInstr::CopyToOffset {
                    src: lane_mask,
                    dst_name: result_name.clone(),
                    offset: Self::checked_offset(
                        0,
                        lane.checked_mul(elem_size)
                            .ok_or_else(|| "vector lane offset is too large".to_string())?,
                        "vector lane",
                    )?,
                });
            }
            return Ok((result, vector_ft.to_ctype()));
        }

        if !is_comparison_op(&op) && (l_full.is_vector() || r_full.is_vector()) {
            let vector_ft = if l_full.is_vector() {
                l_full.clone()
            } else {
                r_full.clone()
            };
            let FullType::Vector { elem, lanes, .. } = vector_ft.clone() else {
                return Err("internal error: expected vector type".to_string());
            };
            let elem_type = elem.to_ctype();
            let calc_type = match elem_type {
                CType::UnsignedPlainChar | CType::UChar | CType::UShort => CType::UInt,
                CType::Char | CType::SChar | CType::Short | CType::Bool => CType::Int,
                _ => elem_type,
            };
            let elem_size = elem.byte_size_with(&self.struct_defs);
            let result = self.fresh_tmp_full(&vector_ft);
            let TackyVal::Var(result_name) = result.clone() else {
                return Err("vector binary result must be addressable".to_string());
            };
            let tacky_op = Self::convert_binop(op)?;
            if let Some(result) = self.simd_binary(&tacky_op, &vector_ft, [&l, &r])? {
                return Ok((result, vector_ft.to_ctype()));
            }
            self.zero_init_local(&result_name, vector_ft.byte_size_with(&self.struct_defs));
            for lane in 0..lanes {
                let left_lane = self.emit_vector_lane_value(
                    l.clone(),
                    l_full.clone(),
                    elem_type,
                    elem_size,
                    lane,
                )?;
                let right_lane = self.emit_vector_lane_value(
                    r.clone(),
                    r_full.clone(),
                    elem_type,
                    elem_size,
                    lane,
                )?;
                let left_lane = self.convert_to(left_lane, elem_type, calc_type);
                let right_lane = self.convert_to(right_lane, elem_type, calc_type);
                let dst = self.fresh_tmp(calc_type);
                self.emit(TackyInstr::Binary {
                    op: tacky_op.clone(),
                    left: left_lane,
                    right: right_lane,
                    dst: dst.clone(),
                });
                let stored = self.convert_to(dst, calc_type, elem_type);
                self.emit(TackyInstr::CopyToOffset {
                    src: stored,
                    dst_name: result_name.clone(),
                    offset: Self::checked_offset(
                        0,
                        lane.checked_mul(elem_size)
                            .ok_or_else(|| "vector lane offset is too large".to_string())?,
                        "vector lane",
                    )?,
                });
            }
            return Ok((result, vector_ft.to_ctype()));
        }

        if matches!(op, BinaryOp::Add | BinaryOp::Sub) {
            let (is_ptr_arith, ptr_val, int_val, stride, int_type) =
                if l_type == CType::Pointer && !r_type.is_pointer() {
                    let es = self.emit_value_stride(&l)?;
                    (true, l.clone(), r.clone(), es, r_type)
                } else if r_type == CType::Pointer
                    && !l_type.is_pointer()
                    && matches!(op, BinaryOp::Add)
                {
                    let es = self.emit_value_stride(&r)?;
                    (true, r.clone(), l.clone(), es, l_type)
                } else {
                    (false, l.clone(), r.clone(), TackyVal::Constant(1), r_type)
                };

            if is_ptr_arith && !matches!(stride, TackyVal::Constant(..=1)) {
                let int_long = self.convert_to(int_val, int_type, CType::ptrdiff_type());
                let scaled = self.emit_scaled_index(int_long, stride);
                let ptr_ft = self.val_full_type(&ptr_val);
                let dst = self.fresh_tmp_full(&ptr_ft);
                let tacky_op = Self::convert_binop(op.clone())?;
                self.emit(TackyInstr::Binary {
                    op: tacky_op,
                    left: ptr_val.clone(),
                    right: scaled,
                    dst: dst.clone(),
                });
                if let TackyVal::Var(ref pname) = ptr_val {
                    if let Some(&info) = self.ptr_info.get(pname) {
                        if let TackyVal::Var(ref dname) = dst {
                            self.ptr_info.insert(dname.clone(), info);
                        }
                    }
                }
                return Ok((dst, CType::Pointer));
            } else if is_ptr_arith {
                let int_long = self.convert_to(int_val, int_type, CType::ptrdiff_type());
                let ptr_ft = self.val_full_type(&ptr_val);
                let dst = self.fresh_tmp_full(&ptr_ft);
                let tacky_op = Self::convert_binop(op)?;
                self.emit(TackyInstr::Binary {
                    op: tacky_op,
                    left: ptr_val.clone(),
                    right: int_long,
                    dst: dst.clone(),
                });
                if let TackyVal::Var(ref pname) = ptr_val {
                    if let Some(&info) = self.ptr_info.get(pname) {
                        if let TackyVal::Var(ref dname) = dst {
                            self.ptr_info.insert(dname.clone(), info);
                        }
                    }
                }
                return Ok((dst, CType::Pointer));
            }

            if l_type == CType::Pointer && r_type == CType::Pointer && matches!(op, BinaryOp::Sub) {
                let raw_diff = self.fresh_tmp(CType::ptrdiff_type());
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::Sub,
                    left: l,
                    right: r,
                    dst: raw_diff.clone(),
                });
                let es = self.emit_value_stride(&ptr_val)?;
                if !matches!(es, TackyVal::Constant(..=1)) {
                    let result = self.fresh_tmp(CType::ptrdiff_type());
                    self.emit(TackyInstr::Binary {
                        op: TackyBinaryOp::Div,
                        left: raw_diff,
                        right: es,
                        dst: result.clone(),
                    });
                    return Ok((result, CType::ptrdiff_type()));
                }
                return Ok((raw_diff, CType::ptrdiff_type()));
            }
        }

        let is_shift = matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight);
        if is_shift {
            let promoted = l_type.promote();
            let l_conv = self.convert_to(l, l_type, promoted);
            let r = if matches!(r, TackyVal::Constant(_)) {
                r
            } else {
                self.convert_to(r, r_type, self.shift_count_type(promoted, r_type))
            };
            let dst = self.fresh_tmp(promoted);
            let tacky_op = Self::convert_binop(op)?;
            self.emit(TackyInstr::Binary {
                op: tacky_op,
                left: l_conv,
                right: r,
                dst: dst.clone(),
            });
            if let Some(width) = bit_precision {
                self.emit(TackyInstr::Binary {
                    op: TackyBinaryOp::BitwiseAnd,
                    left: dst.clone(),
                    right: TackyVal::Constant(Self::bit_mask(width)),
                    dst: dst.clone(),
                });
                self.mark_bit_precision(&dst, width);
            }
            return Ok((dst, promoted));
        }

        let common = CType::common(l_type, r_type);
        let l_conv = self.convert_to(l, l_type, common);
        let r_conv = self.convert_to(r, r_type, common);
        if is_comparison_op(&op)
            && Self::should_warn_compare_distinct_pointer_types(&op, &l_full, &r_full)
        {
            self.warn_compare_distinct_pointer_types();
        }
        let result_type = if is_comparison_op(&op) {
            CType::Int
        } else {
            common
        };
        let dst = self.fresh_tmp(result_type);
        let is_comparison = is_comparison_op(&op);
        let tacky_op = Self::convert_binop(op)?;
        self.emit(TackyInstr::Binary {
            op: tacky_op,
            left: l_conv,
            right: r_conv,
            dst: dst.clone(),
        });
        if let Some(elem_type) = vector_comparison_elem {
            let bool_as_elem = self.convert_to(dst, CType::Int, elem_type);
            let result = self.fresh_tmp(elem_type);
            let zero = self.convert_to(TackyVal::Constant(0), CType::Int, elem_type);
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::Sub,
                left: zero,
                right: bool_as_elem,
                dst: result.clone(),
            });
            return Ok((result, elem_type));
        }
        if let Some(width) = bit_precision.filter(|_| !is_comparison) {
            self.emit(TackyInstr::Binary {
                op: TackyBinaryOp::BitwiseAnd,
                left: dst.clone(),
                right: TackyVal::Constant(Self::bit_mask(width)),
                dst: dst.clone(),
            });
        }
        Ok((dst, result_type))
    }

    pub(super) fn emit_logical_and(&mut self, left: Exp, right: Exp) -> TackyResult<TackyVal> {
        let false_label = self.fresh_label("and_false");
        let end_label = self.fresh_label("and_end");
        let result = self.fresh_tmp(CType::Int);
        let l = self.emit_condition_value(left)?;
        self.emit(TackyInstr::JumpIfZero(l, false_label.clone()));
        let r = self.emit_condition_value(right)?;
        self.emit(TackyInstr::JumpIfZero(r, false_label.clone()));
        self.emit(TackyInstr::Copy {
            src: TackyVal::Constant(1),
            dst: result.clone(),
        });
        self.emit(TackyInstr::Jump(end_label.clone()));
        self.emit(TackyInstr::Label(false_label));
        self.emit(TackyInstr::Copy {
            src: TackyVal::Constant(0),
            dst: result.clone(),
        });
        self.emit(TackyInstr::Label(end_label));
        Ok(result)
    }

    pub(super) fn emit_logical_or(&mut self, left: Exp, right: Exp) -> TackyResult<TackyVal> {
        let true_label = self.fresh_label("or_true");
        let end_label = self.fresh_label("or_end");
        let result = self.fresh_tmp(CType::Int);
        let l = self.emit_condition_value(left)?;
        self.emit(TackyInstr::JumpIfNotZero(l, true_label.clone()));
        let r = self.emit_condition_value(right)?;
        self.emit(TackyInstr::JumpIfNotZero(r, true_label.clone()));
        self.emit(TackyInstr::Copy {
            src: TackyVal::Constant(0),
            dst: result.clone(),
        });
        self.emit(TackyInstr::Jump(end_label.clone()));
        self.emit(TackyInstr::Label(true_label));
        self.emit(TackyInstr::Copy {
            src: TackyVal::Constant(1),
            dst: result.clone(),
        });
        self.emit(TackyInstr::Label(end_label));
        Ok(result)
    }

    pub(super) fn convert_binop(op: BinaryOp) -> TackyResult<TackyBinaryOp> {
        match op {
            BinaryOp::LogicalAnd | BinaryOp::LogicalOr => {
                Err(format!("invalid scalar binary operator: {:?}", op))
            }
            BinaryOp::Add => Ok(TackyBinaryOp::Add),
            BinaryOp::Sub => Ok(TackyBinaryOp::Sub),
            BinaryOp::Mul => Ok(TackyBinaryOp::Mul),
            BinaryOp::Div => Ok(TackyBinaryOp::Div),
            BinaryOp::Mod => Ok(TackyBinaryOp::Mod),
            BinaryOp::BitwiseAnd => Ok(TackyBinaryOp::BitwiseAnd),
            BinaryOp::BitwiseNand => Ok(TackyBinaryOp::BitwiseNand),
            BinaryOp::BitwiseOr => Ok(TackyBinaryOp::BitwiseOr),
            BinaryOp::BitwiseXor => Ok(TackyBinaryOp::BitwiseXor),
            BinaryOp::ShiftLeft => Ok(TackyBinaryOp::ShiftLeft),
            BinaryOp::ShiftRight => Ok(TackyBinaryOp::ShiftRight),
            BinaryOp::Equal => Ok(TackyBinaryOp::Equal),
            BinaryOp::NotEqual => Ok(TackyBinaryOp::NotEqual),
            BinaryOp::LessThan => Ok(TackyBinaryOp::LessThan),
            BinaryOp::GreaterThan => Ok(TackyBinaryOp::GreaterThan),
            BinaryOp::LessEqual => Ok(TackyBinaryOp::LessEqual),
            BinaryOp::GreaterEqual => Ok(TackyBinaryOp::GreaterEqual),
        }
    }

    // --------------------------------------------------------
    // Statement emission
    // --------------------------------------------------------

    pub(super) fn emit_statement(&mut self, stmt: Statement) -> TackyResult<()> {
        let is_return = matches!(stmt, Statement::Return(_));
        let start = self.instructions.len();
        self.emit_statement_inner(stmt)?;
        if is_return && self.cleanup_scopes.iter().any(|scope| !scope.is_empty()) {
            // Run pending cleanups after the return value is computed but before
            // each emitted return.
            let tail: Vec<TackyInstr> = self.instructions.split_off(start);
            for instr in tail {
                if matches!(instr, TackyInstr::Return(_)) {
                    self.emit_cleanup_calls(0)?;
                }
                self.instructions.push(instr);
            }
        }
        Ok(())
    }

    fn emit_statement_inner(&mut self, stmt: Statement) -> TackyResult<()> {
        match stmt {
            Statement::InlineAsm(asm) => self.emit_inline_asm(*asm)?,
            Statement::Return(exp) => {
                let ret_type = self
                    .func_types
                    .get(&self.current_function)
                    .map(|(rt, _, _, _)| *rt)
                    .unwrap_or(CType::Int);
                if let Some(exp) = exp {
                    let exp_for_type = exp.clone();
                    let (val, val_type) = self.emit_exp(exp)?;
                    if ret_type == CType::Void {
                        self.emit(TackyInstr::Return(TackyVal::Constant(0)));
                    } else if let Some(ref ret_ptr) = self.hidden_ret_ptr.clone() {
                        // Large struct return via hidden pointer
                        let ret_ptr_val = TackyVal::Var(ret_ptr.clone());
                        let ret_ft = self
                            .func_full_types
                            .get(&self.current_function)
                            .cloned()
                            .ok_or_else(|| {
                                "internal error: missing full type for hidden return".to_string()
                            })?;
                        let val_ft = self.val_full_type(&val);
                        let src_addr = if ret_ft.is_complex() {
                            let result = self.convert_to_complex(val, val_type, &ret_ft)?;
                            self.get_struct_addr(result)
                        } else if val_type == CType::Struct {
                            if let TackyVal::Var(ref name) = val {
                                if self.array_sizes.contains_key(name) {
                                    let a = self.fresh_tmp(CType::Pointer);
                                    self.emit(TackyInstr::GetAddress {
                                        src: val,
                                        dst: a.clone(),
                                    });
                                    a
                                } else {
                                    val
                                }
                            } else {
                                val
                            }
                        } else {
                            if let FullType::Pointer(pointee) = &val_ft {
                                if matches!(pointee.as_ref(), FullType::Struct(_)) {
                                    val
                                } else {
                                    let a = self.fresh_tmp(CType::Pointer);
                                    self.emit(TackyInstr::GetAddress {
                                        src: val,
                                        dst: a.clone(),
                                    });
                                    a
                                }
                            } else {
                                let a = self.fresh_tmp(CType::Pointer);
                                self.emit(TackyInstr::GetAddress {
                                    src: val,
                                    dst: a.clone(),
                                });
                                a
                            }
                        };
                        // Copy aggregate/complex result to hidden return pointer location
                        let ret_size = ret_ft
                            .checked_byte_size_with(&self.struct_defs)
                            .ok_or_else(|| "hidden return object is too large".to_string())?;
                        self.emit_struct_copy_ptr_to_ptr(src_addr, ret_ptr_val.clone(), ret_size);
                        self.emit(TackyInstr::Return(ret_ptr_val));
                    } else {
                        let ret_ft = self
                            .func_full_types
                            .get(&self.current_function)
                            .cloned()
                            .unwrap_or(FullType::Scalar(ret_type));
                        let val_ft = self.val_full_type(&val);
                        if ret_ft.is_complex() {
                            let result = self.convert_to_complex(val.clone(), val_type, &ret_ft)?;
                            if self.returns_in_x87_pair(&ret_ft) {
                                self.emit(TackyInstr::Return(result));
                                return Ok(());
                            }
                            let complex_addr = self.get_struct_addr(result);
                            if let Some(result) =
                                self.complex_to_abi_struct(complex_addr, &ret_ft)?
                            {
                                self.emit(TackyInstr::Return(result));
                                return Ok(());
                            }
                        }
                        if let (FullType::Struct(ref ret_tag), FullType::Pointer(ref pointee)) =
                            (&ret_ft, &val_ft)
                        {
                            if matches!(pointee.as_ref(), FullType::Struct(tag) if tag == ret_tag) {
                                let struct_size = self
                                    .struct_defs
                                    .get(ret_tag)
                                    .map(|def| def.size)
                                    .ok_or_else(|| {
                                        format!("missing struct definition `{ret_tag}`")
                                    })?;
                                let result = self.fresh_tmp_full(&ret_ft);
                                if let TackyVal::Var(ref result_name) = result {
                                    self.array_sizes.insert(result_name.clone(), struct_size);
                                    self.emit_struct_copy_to(val, result_name, struct_size);
                                }
                                self.emit(TackyInstr::Return(result));
                                return Ok(());
                            }
                        }
                        self.assert_assignable_exp_full_type(
                            &ret_ft,
                            &val_ft,
                            &exp_for_type,
                            "return",
                        )?;
                        let val_conv = self.convert_to(val, val_type, ret_type);
                        self.emit(TackyInstr::Return(val_conv));
                    }
                } else {
                    self.emit(TackyInstr::Return(TackyVal::Constant(0)));
                }
            }
            Statement::Expression(exp) => {
                self.emit_exp(exp)?;
            }
            Statement::If(cond, then_stmt, else_stmt) => {
                let branch_has_label = Self::statement_contains_label(then_stmt.as_ref())
                    || else_stmt
                        .as_deref()
                        .is_some_and(Self::statement_contains_label);
                let known = if self.defer_intrinsics && contains_constant_query(&cond) {
                    None
                } else {
                    eval_static_condition(
                        &cond,
                        &self.struct_defs,
                        &self.full_types,
                        &IndexMap::new(),
                    )
                };
                if !branch_has_label {
                    if let Some(value) = known {
                        if value {
                            self.emit_statement(*then_stmt)?;
                        } else if let Some(else_s) = else_stmt {
                            self.emit_statement(*else_s)?;
                        }
                        return Ok(());
                    }
                } else if let Some(value) = known {
                    if !value && else_stmt.is_none() {
                        let end_label = self.fresh_label("if_end");
                        self.emit(TackyInstr::Jump(end_label.clone()));
                        if let Some(pruned_then) =
                            Self::prune_unreachable_prefix_to_label(then_stmt.as_ref().clone())
                        {
                            self.emit_statement(pruned_then)?;
                        }
                        self.emit(TackyInstr::Label(end_label));
                        return Ok(());
                    }
                }
                let cond_val = self.emit_condition_value(cond)?;
                match else_stmt {
                    None => {
                        let end_label = self.fresh_label("if_end");
                        self.emit(TackyInstr::JumpIfZero(cond_val, end_label.clone()));
                        self.emit_statement(*then_stmt)?;
                        self.emit(TackyInstr::Label(end_label));
                    }
                    Some(else_s) => {
                        let else_label = self.fresh_label("if_else");
                        let end_label = self.fresh_label("if_end");
                        self.emit(TackyInstr::JumpIfZero(cond_val, else_label.clone()));
                        self.emit_statement(*then_stmt)?;
                        self.emit(TackyInstr::Jump(end_label.clone()));
                        self.emit(TackyInstr::Label(else_label));
                        self.emit_statement(*else_s)?;
                        self.emit(TackyInstr::Label(end_label));
                    }
                }
            }
            Statement::Block(block) => {
                self.emit_block(block)?;
            }
            Statement::While {
                condition,
                body,
                label,
            } => {
                self.cleanup_loop_depth
                    .insert(label.clone(), self.cleanup_scopes.len());
                let continue_label = format!("continue_{}", label);
                let break_label = format!("break_{}", label);
                self.emit(TackyInstr::Label(continue_label.clone()));
                let cond_val = self.emit_condition_value(condition)?;
                self.emit(TackyInstr::JumpIfZero(cond_val, break_label.clone()));
                self.emit_loop_body(*body)?;
                self.emit(TackyInstr::Jump(continue_label));
                self.emit(TackyInstr::Label(break_label));
            }
            Statement::DoWhile {
                body,
                condition,
                label,
            } => {
                self.cleanup_loop_depth
                    .insert(label.clone(), self.cleanup_scopes.len());
                let start_label = format!("start_{}", label);
                let continue_label = format!("continue_{}", label);
                let break_label = format!("break_{}", label);
                self.emit(TackyInstr::Label(start_label.clone()));
                self.emit_loop_body(*body)?;
                self.emit(TackyInstr::Label(continue_label));
                let cond_val = self.emit_condition_value(condition)?;
                self.emit(TackyInstr::JumpIfNotZero(cond_val, start_label));
                self.emit(TackyInstr::Label(break_label));
            }
            Statement::For {
                init,
                condition,
                post,
                body,
                label,
            } => {
                self.cleanup_loop_depth
                    .insert(label.clone(), self.cleanup_scopes.len());
                let start_label = format!("start_{}", label);
                let continue_label = format!("continue_{}", label);
                let break_label = format!("break_{}", label);
                match *init {
                    ForInit::Declaration(vd) => {
                        // Delegate to emit_var_decl which handles arrays, scalars, etc.
                        self.emit_var_decl(vd)?;
                    }
                    ForInit::Expression(Some(exp)) => {
                        self.emit_exp(exp)?;
                    }
                    ForInit::Expression(None) => {}
                }
                self.emit(TackyInstr::Label(start_label.clone()));
                if let Some(cond) = condition {
                    let cond_val = self.emit_condition_value(cond)?;
                    self.emit(TackyInstr::JumpIfZero(cond_val, break_label.clone()));
                }
                self.emit_loop_body(*body)?;
                self.emit(TackyInstr::Label(continue_label));
                if let Some(post_exp) = post {
                    self.emit_exp(post_exp)?;
                }
                self.emit(TackyInstr::Jump(start_label));
                self.emit(TackyInstr::Label(break_label));
            }
            Statement::Break(label) => {
                if let Some(&depth) = self.cleanup_loop_depth.get(&label) {
                    self.emit_cleanup_calls(depth)?;
                }
                self.emit(TackyInstr::Jump(format!("break_{}", label)));
            }
            Statement::Continue(label) => {
                if let Some(&depth) = self.cleanup_loop_depth.get(&label) {
                    self.emit_cleanup_calls(depth)?;
                }
                self.emit(TackyInstr::Jump(format!("continue_{}", label)));
            }
            Statement::Goto(label) => {
                let local = self
                    .local_label_stack
                    .last()
                    .is_none_or(|labels| labels.contains(&label));
                let target_function = if local {
                    self.current_function.clone()
                } else if let Some(parent) = self.label_address_function.as_ref() {
                    parent.clone()
                } else {
                    self.current_function.clone()
                };
                let target = format!("label.{}.{}", target_function, label);
                if local || target_function == self.current_function {
                    if target_function == self.current_function {
                        if let Some(&target_depth) = self.label_cleanup_depth.get(&label) {
                            let current_depth = self.cleanup_scopes.len();
                            if target_depth < current_depth {
                                self.emit_cleanup_calls(target_depth)?;
                            }
                        }
                    }
                    self.emit(TackyInstr::Jump(target));
                } else if let Some(slot) = self.current_parent_label_env_slots.get(&label) {
                    self.emit(TackyInstr::BuiltinLongjmp {
                        buf: TackyVal::Var(slot.clone()),
                        value: TackyVal::Constant(1),
                    });
                } else {
                    self.emit(TackyInstr::NonlocalJump(target));
                }
            }
            Statement::IndirectGoto(exp) => {
                let (target, _) = self.emit_exp(exp)?;
                self.emit(TackyInstr::JumpIndirect(target));
            }
            Statement::Label(name, body) => {
                self.emit(TackyInstr::Label(format!(
                    "label.{}.{}",
                    self.current_function, name
                )));
                self.emit_statement(*body)?;
            }
            Statement::Switch {
                control,
                body,
                label,
                cases,
            } => {
                self.cleanup_loop_depth
                    .insert(label.clone(), self.cleanup_scopes.len());
                let break_label = format!("break_{}", label);
                let (control_val, ctrl_type) = self.emit_exp(control)?;
                // Integer promotion for switch control
                let promoted_type = ctrl_type.promote();
                let control_val = self.convert_to(control_val, ctrl_type, promoted_type);
                for case in &cases {
                    if let Some(val) = case.value {
                        let cmp_value = self.fresh_tmp(CType::Int);
                        let low = self.switch_case_constant(val, promoted_type);
                        if let Some(end_val) = case.end_value {
                            let ge_low = self.fresh_tmp(CType::Int);
                            let le_high = self.fresh_tmp(CType::Int);
                            let high = self.switch_case_constant(end_val, promoted_type);
                            self.emit(TackyInstr::Binary {
                                op: TackyBinaryOp::GreaterEqual,
                                left: control_val.clone(),
                                right: low,
                                dst: ge_low.clone(),
                            });
                            self.emit(TackyInstr::Binary {
                                op: TackyBinaryOp::LessEqual,
                                left: control_val.clone(),
                                right: high,
                                dst: le_high.clone(),
                            });
                            self.emit(TackyInstr::Binary {
                                op: TackyBinaryOp::BitwiseAnd,
                                left: ge_low,
                                right: le_high,
                                dst: cmp_value.clone(),
                            });
                        } else {
                            self.emit(TackyInstr::Binary {
                                op: TackyBinaryOp::Equal,
                                left: control_val.clone(),
                                right: low,
                                dst: cmp_value.clone(),
                            });
                        }
                        self.emit(TackyInstr::JumpIfNotZero(cmp_value, case.label.clone()));
                    }
                }
                let default_label = cases
                    .iter()
                    .find(|c| c.value.is_none())
                    .map(|c| c.label.clone());
                match default_label {
                    Some(dl) => self.emit(TackyInstr::Jump(dl)),
                    None => self.emit(TackyInstr::Jump(break_label.clone())),
                }
                self.emit_statement(*body)?;
                self.emit(TackyInstr::Label(break_label));
            }
            Statement::Case { body, label, .. } => {
                self.emit(TackyInstr::Label(label));
                self.emit_statement(*body)?;
            }
            Statement::Default { body, label } => {
                self.emit(TackyInstr::Label(label));
                self.emit_statement(*body)?;
            }
            Statement::Null => {}
        }
        Ok(())
    }

    /// Lower a loop body, tracking loop nesting.
    fn emit_loop_body(&mut self, body: Statement) -> TackyResult<()> {
        self.loop_nesting += 1;
        let result = self.emit_statement(body);
        self.loop_nesting -= 1;
        result
    }

    /// Lower runtime-sized alloca. AArch64 uses a stable frame pointer.
    /// The x86 backend still uses a linked chain freed at each return.
    fn emit_dynamic_alloca(&mut self, size: Exp) -> TackyResult<(TackyVal, CType)> {
        let (size_val, size_type) = self.emit_exp(size)?;
        let size_val = self.convert_to(size_val, size_type, CType::ULong);
        if self.target.arch == Arch::AArch64 {
            // Model a call so the allocator accounts for the size in x0 and
            // the pointer result in x0, even without an alloca prototype.
            let dst = self.fresh_tmp_full(&Self::void_pointer_type());
            self.emit(stack_builtin("__builtin_alloca", vec![size_val], &dst));
            return Ok((dst, CType::Pointer));
        }
        let head = match &self.dynamic_alloca_head {
            Some(head) => head.clone(),
            None => {
                let head = format!("__alloca_chain.{}", self.next_tmp_name());
                self.register_var(&head, Self::void_pointer_type());
                self.dynamic_alloca_head = Some(head.clone());
                head
            }
        };
        self.emit_chained_block(head, size_val)
    }

    /// Allocate a variable-length array, first reclaiming every such array
    /// whose scope has ended. The innermost array still in scope marks how much
    /// to keep, so leaving a scope needs no code on any of its exits, and
    /// neither does jumping back to before a declaration.
    fn emit_vla_storage(&mut self, size: Exp) -> TackyResult<(TackyVal, CType)> {
        let (size_val, size_type) = self.emit_exp(size)?;
        let size_val = self.convert_to(size_val, size_type, CType::ULong);
        let kept = self.vlas_in_scope.last().cloned();
        let storage = format!("__vla_storage.{}", self.next_tmp_name());
        self.register_var(&storage, Self::void_pointer_type());
        let (dst, mark) = if self.target.arch == Arch::AArch64 {
            let base = match (kept, &self.vla_stack_base) {
                (Some(kept), _) => kept,
                (None, Some(base)) => base.clone(),
                (None, None) => {
                    let base = format!("__vla_base.{}", self.next_tmp_name());
                    self.register_var(&base, Self::void_pointer_type());
                    self.vla_stack_base = Some(base.clone());
                    base
                }
            };
            let dst = self.fresh_tmp_full(&Self::void_pointer_type());
            let args = vec![size_val, TackyVal::Var(base)];
            self.emit(stack_builtin("__builtin_alloca", args, &dst));
            (dst.clone(), dst)
        } else {
            let head = match &self.dynamic_vla_head {
                Some(head) => head.clone(),
                None => {
                    let head = format!("__vla_chain.{}", self.next_tmp_name());
                    self.register_var(&head, Self::void_pointer_type());
                    self.dynamic_vla_head = Some(head.clone());
                    head
                }
            };
            let kept = kept.map_or(TackyVal::Constant(0), TackyVal::Var);
            self.release_dynamic_allocas(&head, kept)?;
            let (dst, _) = self.emit_chained_block(head.clone(), size_val)?;
            (dst, TackyVal::Var(head))
        };
        self.emit(TackyInstr::Copy {
            src: mark,
            dst: TackyVal::Var(storage.clone()),
        });
        self.vlas_in_scope.push(storage);
        Ok((dst, CType::Pointer))
    }

    /// Capture the entry stack pointer if arrays are reclaimed down to it.
    /// Memory from `alloca` has to survive until the function returns, so a
    /// function that also calls it keeps all of its arrays until then.
    pub(super) fn finish_vla_stack(&mut self) {
        let Some(base) = self.vla_stack_base.clone() else {
            return;
        };
        let is_alloca = |instr: &TackyInstr| {
            matches!(instr, TackyInstr::FunCall { name, args, .. }
                if name == "__builtin_alloca" && args.len() == 1)
        };
        if self.instructions.iter().any(is_alloca) {
            for instr in &mut self.instructions {
                if let TackyInstr::FunCall {
                    name,
                    args,
                    fixed_flat_arg_count,
                    ..
                } = instr
                {
                    if name == "__builtin_alloca" {
                        args.truncate(1);
                        *fixed_flat_arg_count = 1;
                    }
                }
            }
            return;
        }
        let entry = stack_builtin("__builtin_stack_save", vec![], &TackyVal::Var(base));
        self.instructions.insert(0, entry);
    }

    /// Allocate a heap block for `size` bytes and push it onto a chain.
    fn emit_chained_block(
        &mut self,
        head: String,
        size_val: TackyVal,
    ) -> TackyResult<(TackyVal, CType)> {
        const HEADER: i64 = 16;
        let total = self.fresh_tmp(CType::ULong);
        self.emit(TackyInstr::Binary {
            op: TackyBinaryOp::Add,
            left: size_val,
            right: TackyVal::Constant(HEADER),
            dst: total.clone(),
        });
        let TackyVal::Var(total_name) = total else {
            unreachable!("fresh temporaries are variables");
        };
        let (block, _) = self.emit_exp(Exp::FunctionCall(
            "__builtin_malloc".to_string(),
            vec![Exp::Var(total_name)],
        ))?;
        self.emit(TackyInstr::Store {
            volatile: false,
            src: TackyVal::Var(head.clone()),
            dst_ptr: block.clone(),
        });
        self.emit(TackyInstr::Copy {
            src: block.clone(),
            dst: TackyVal::Var(head),
        });
        let dst = self.fresh_tmp_full(&Self::void_pointer_type());
        self.emit(TackyInstr::AddPtr {
            ptr: block,
            index: TackyVal::Constant(HEADER),
            scale: 1,
            dst: dst.clone(),
        });
        Ok((dst, CType::Pointer))
    }

    /// Free the blocks chained from `head` up to but not including `kept`.
    pub(super) fn release_dynamic_allocas(
        &mut self,
        head: &str,
        kept: TackyVal,
    ) -> TackyResult<()> {
        let loop_label = self.fresh_label("alloca_free_loop");
        let done_label = self.fresh_label("alloca_free_done");
        self.emit(TackyInstr::Label(loop_label.clone()));
        let more = self.fresh_tmp(CType::Int);
        self.emit(TackyInstr::Binary {
            op: TackyBinaryOp::NotEqual,
            left: TackyVal::Var(head.to_string()),
            right: kept,
            dst: more.clone(),
        });
        self.emit(TackyInstr::JumpIfZero(more, done_label.clone()));
        let next = self.fresh_tmp_full(&Self::void_pointer_type());
        self.emit(TackyInstr::Load {
            volatile: false,
            src_ptr: TackyVal::Var(head.to_string()),
            dst: next.clone(),
        });
        self.emit_exp(Exp::FunctionCall(
            "__builtin_free".to_string(),
            vec![Exp::Var(head.to_string())],
        ))?;
        self.emit(TackyInstr::Copy {
            src: next,
            dst: TackyVal::Var(head.to_string()),
        });
        self.emit(TackyInstr::Jump(loop_label));
        self.emit(TackyInstr::Label(done_label));
        Ok(())
    }
}

/// A call the backend expands in place. Modelling it as a call lets register
/// allocation account for its argument and result registers.
fn stack_builtin(name: &str, args: Vec<TackyVal>, dst: &TackyVal) -> TackyInstr {
    TackyInstr::FunCall {
        name: name.into(),
        fixed_flat_arg_count: args.len(),
        args,
        dst: dst.clone(),
        stack_arg_indices: Default::default(),
        memory_arg_blocks: vec![],
        struct_arg_groups: vec![],
        hfa_arg_groups: vec![],
        aligned_arg_groups: vec![],
        variadic: false,
        hidden_return: false,
        indirect: false,
    }
}
