//! Intrinsics that select one instruction, and whole-register moves of
//! vector objects.
//!
//! The built-in `<arm_neon.h>` and `<immintrin.h>` declare each intrinsic as
//! a function whose asm label, after `rnqcc.simd:`, is one of
//!
//! - `load` or `store`, through the first argument;
//! - `same`, for a change of type that keeps the bits;
//! - `splat`, for copies of the argument in every lane;
//! - `lanes`, for a vector of the arguments, lowest lane first, or
//!   `reversed`, highest lane first;
//! - instructions in terms of the result `%0` and the arguments `%1`...,
//!   where `%cN` spells an argument that has to be a constant.
//!
//! `;` separates instructions, and `|` separates steps. A step's result is
//! `%9` in the next one, and `%0` in the last is the value of the intrinsic.
//! `+N` before a step makes `%0` start out holding operand N, or the first
//! argument for a plain `+`.
//!
//! `A?B` stands for `A` if the arguments that have to be constants are, and
//! else for `B`.
//!
//! In front of all this, `@N` replaces argument N, a pointer, by the object
//! it points to, and `=` stores the result through the first argument. A
//! type in brackets, as in `@2[double]`, overrides that of the pointer.
use super::*;
use crate::backend::simd::Lanes;

const LABEL_PREFIX: &str = "rnqcc.simd:";

pub(super) fn template(name: &str) -> Option<String> {
    let label = crate::target::asm_label(name)?;
    label.strip_prefix(LABEL_PREFIX).map(str::to_owned)
}

impl TackyGen {
    /// The register type that holds a whole vector of this type.
    pub(super) fn vector_register(&self, ft: &FullType) -> Option<CType> {
        if !self.registers || !matches!(ft, FullType::Vector { complex: false, .. }) {
            return None;
        }
        match ft.byte_size_with(&self.struct_defs) {
            8 => Some(CType::Double),
            16 => Some(CType::Vector128),
            32 if self.wide_registers => Some(CType::Vector256),
            _ => None,
        }
    }

    /// The register type for an object that `name` stands for or points to.
    pub(super) fn vector_object(&self, name: &str) -> Option<CType> {
        if self.volatile_objects.contains(name) {
            return None;
        }
        let ft = self.full_types.get(name)?;
        self.vector_register(ft)
            .or_else(|| self.vector_addresses.get(name).copied())
    }

    /// The register type that copies a structure of nothing but vectors.
    pub(super) fn vector_members(&self, name: &str, size: usize) -> Option<CType> {
        if !self.registers || size > 128 {
            return None;
        }
        let FullType::Struct(tag) = self.full_types.get(name)? else {
            return None;
        };
        let def = self.struct_defs.get(tag)?;
        let ty = def.vector_member_type(&self.struct_defs)?;
        (def.size == size && size.is_multiple_of(ty.size() as usize)).then_some(ty)
    }

    /// Moves a vector object through a register if `instr` copies all of it.
    /// Otherwise, or if only the source needed one, `instr` is left to emit.
    pub(super) fn emit_vector_move(&mut self, instr: &mut TackyInstr) -> bool {
        let object = |this: &Self, value: &TackyVal| match value {
            TackyVal::Var(name) if this.array_sizes.contains_key(name) => this
                .full_types
                .get(name)
                .and_then(|ft| this.vector_register(ft))
                .filter(|_| !this.volatile_objects.contains(name)),
            _ => None,
        };
        match instr {
            TackyInstr::Store { src, .. } | TackyInstr::CopyToOffset { src, .. } => {
                if object(self, src).is_some() {
                    if let Ok(value) = self.read_vector(src) {
                        *src = value;
                    }
                }
                false
            }
            TackyInstr::Load { dst, .. } | TackyInstr::CopyFromOffset { dst, .. } => {
                let (Some(ty), TackyVal::Var(name)) = (object(self, dst), dst.clone()) else {
                    return false;
                };
                let value = self.fresh_tmp(ty);
                *dst = value.clone();
                self.emit(instr.clone());
                self.emit(TackyInstr::CopyToOffset {
                    src: value,
                    dst_name: name,
                    offset: 0,
                });
                true
            }
            TackyInstr::Copy {
                src,
                dst: TackyVal::Var(name),
            } if object(self, src).is_some()
                && object(self, src) == object(self, &TackyVal::Var(name.clone())) =>
            {
                let Ok(value) = self.read_vector(src) else {
                    return false;
                };
                self.emit(TackyInstr::CopyToOffset {
                    src: value,
                    dst_name: name.clone(),
                    offset: 0,
                });
                true
            }
            _ => false,
        }
    }

    pub(super) fn read_vector(&mut self, object: &TackyVal) -> TackyResult<TackyVal> {
        let ft = self.val_full_type(object);
        let (Some(ty), TackyVal::Var(name)) = (self.vector_register(&ft), object) else {
            return Err(format!("expected a vector in a register, got {ft:?}"));
        };
        let value = self.fresh_tmp(ty);
        self.emit(TackyInstr::CopyFromOffset {
            src_name: name.clone(),
            offset: 0,
            dst: value.clone(),
        });
        Ok(value)
    }

    pub(super) fn write_vector(&mut self, value: TackyVal, ft: &FullType) -> TackyVal {
        let object = self.fresh_tmp_full(ft);
        if let TackyVal::Var(name) = &object {
            self.emit(TackyInstr::CopyToOffset {
                src: value,
                dst_name: name.clone(),
                offset: 0,
            });
        }
        object
    }

    pub(super) fn simd_intrinsic(
        &mut self,
        name: &str,
        template: &str,
        args: Vec<Exp>,
    ) -> TackyResult<(TackyVal, CType)> {
        if !self.registers {
            return Err(format!("{name} needs vector registers"));
        }
        let params = self
            .func_param_full_types
            .get(name)
            .cloned()
            .unwrap_or_default();
        let result_ft = self
            .func_full_types
            .get(name)
            .cloned()
            .ok_or_else(|| format!("{name} is not declared"))?;
        if params.len() != args.len() {
            return Err(format!(
                "{name} called with {} argument(s), but prototype expects {}",
                args.len(),
                params.len()
            ));
        }
        // A caller of 256-bit instructions can use their registers.
        self.wide_registers |= params
            .iter()
            .chain([&result_ft])
            .any(|ft| ft.is_vector() && ft.byte_size_with(&self.struct_defs) == 32);
        let mut template = template;
        if let Some((immediate, general)) = template.split_once('?') {
            let constant = (0..args.len())
                .filter(|index| immediate.contains(&format!("%c{}", index + 1)))
                .all(|index| self.integer_constant(&args[index]).is_some());
            template = if constant { immediate } else { general };
        }
        let access = template.chars().next().filter(|c| matches!(c, '@' | '='));
        let mut pointer = 0;
        let mut pointee = None;
        if access.is_some() {
            template = &template[1..];
            if let Some(number) = template.chars().next().and_then(|c| c.to_digit(10)) {
                pointer = (number as usize).saturating_sub(1);
                template = &template[1..];
            }
            pointee = match params.get(pointer) {
                Some(FullType::Pointer(target)) => Some(target.to_ctype()),
                _ => return Err(format!("{name} needs a pointer")),
            };
            if let Some((ty, rest)) = template
                .strip_prefix('[')
                .and_then(|text| text.split_once(']'))
            {
                template = rest;
                pointee = Some(match ty {
                    "short" => CType::Short,
                    "int" => CType::Int,
                    "long" => CType::Long,
                    "float" => CType::Float,
                    "double" => CType::Double,
                    "v128" => CType::Vector128,
                    _ => return Err(format!("{name} has an unknown type {ty}")),
                });
            }
        }
        if matches!(template, "lanes" | "reversed") {
            return self.vector_of_lanes(args, &result_ft, template == "reversed");
        }
        let mut text = template.replace(';', "\n");
        let mut values = Vec::with_capacity(args.len());
        for (index, (arg, param)) in args.into_iter().zip(&params).enumerate() {
            let placeholder = format!("%c{}", index + 1);
            if text.contains(&placeholder) {
                let constant = self.integer_constant(&arg).ok_or_else(|| {
                    format!("argument {} of {name} must be a constant", index + 1)
                })?;
                text = text.replace(&placeholder, &constant.to_string());
                values.push(TackyVal::Constant(constant));
                continue;
            }
            if text == "splat" && !param.to_ctype().is_floating() {
                if let Some(constant) = self.integer_constant(&arg) {
                    values.push(TackyVal::Constant(constant));
                    continue;
                }
            }
            let (value, ty) = self.emit_exp(arg)?;
            if self.vector_register(param).is_some() {
                let ft = self.val_full_type(&value);
                if ft.byte_size_with(&self.struct_defs) != param.byte_size_with(&self.struct_defs) {
                    return Err(format!("argument {} of {name} has type {ft:?}", index + 1));
                }
                values.push(self.read_vector(&value)?);
                continue;
            }
            let param_type = param.to_ctype();
            let value = self.convert_to(value, ty, param_type);
            values.push(self.widen_operand(value, param_type));
        }
        let mut destination = None;
        if let Some(ty) = pointee {
            if access == Some('=') {
                destination = Some((values[pointer].clone(), ty));
            } else {
                let value = self.fresh_tmp(ty);
                self.emit(TackyInstr::Load {
                    volatile: false,
                    src_ptr: values[pointer].clone(),
                    dst: value.clone(),
                });
                values[pointer] = self.widen_operand(value, ty);
            }
        }
        let result_type = match destination {
            Some((_, ty)) => ty,
            None => result_ft.to_ctype(),
        };
        let register = self.vector_register(&result_ft);
        match text.as_str() {
            "load" => {
                let ty = register.ok_or("a vector load returns a vector")?;
                let value = self.fresh_tmp(ty);
                self.emit(TackyInstr::Load {
                    volatile: false,
                    src_ptr: values.remove(0),
                    dst: value.clone(),
                });
                return Ok((self.write_vector(value, &result_ft), result_type));
            }
            "store" => {
                self.emit(TackyInstr::Store {
                    volatile: false,
                    src: values.remove(1),
                    dst_ptr: values.remove(0),
                });
                return Ok((TackyVal::Constant(0), CType::Void));
            }
            "same" => {
                let value = values.remove(0);
                return Ok((self.write_vector(value, &result_ft), result_type));
            }
            "splat" => {
                let FullType::Vector { elem, .. } = &result_ft else {
                    return Err(format!("{name} has to return a vector"));
                };
                let (arch, mut elem) = (self.target.arch, elem.to_ctype());
                if let Some(param) = params.first().filter(|_| !elem.is_floating()) {
                    // `long long` vectors stand for all integer ones.
                    elem = pointee.unwrap_or(param.to_ctype());
                }
                let mut lanes = Lanes { arch, sink: self };
                let mut value = lanes.splat(&values[0], elem);
                if register == Some(CType::Double) {
                    value = value.and_then(|value| lanes.first_lane(&value, CType::Double));
                }
                let mut value =
                    value.ok_or_else(|| format!("{name} has an unsupported argument"))?;
                if register == Some(CType::Vector256) {
                    value = self.join_halves(&value, &value);
                }
                return Ok((self.write_vector(value, &result_ft), result_type));
            }
            _ => {}
        }
        let narrow = !result_type.is_floating() && result_type.size() < 4;
        let ty = match register {
            Some(ty) => ty,
            None if narrow => CType::Int,
            None => result_type,
        };
        let steps: Vec<&str> = text.split('|').collect();
        let mut previous = None;
        for (index, step) in steps.iter().enumerate() {
            let dst = self.fresh_tmp(if index + 1 == steps.len() {
                ty
            } else if step.contains("%t0") {
                CType::Vector256
            } else {
                CType::Vector128
            });
            self.emit_simd_step(step, &values, previous.as_ref(), dst.clone())?;
            previous = Some(dst);
        }
        let result = previous.ok_or("an intrinsic without instructions")?;
        if let Some((pointer, _)) = destination {
            let value = self.convert_to(result, ty, result_type);
            self.emit(TackyInstr::Store {
                volatile: false,
                src: value,
                dst_ptr: pointer,
            });
            return Ok((TackyVal::Constant(0), CType::Void));
        }
        if register.is_some() {
            return Ok((self.write_vector(result, &result_ft), result_type));
        }
        Ok((self.convert_to(result, ty, result_type), result_type))
    }

    fn join_halves(&mut self, low: &TackyVal, high: &TackyVal) -> TackyVal {
        let dst = self.fresh_tmp(CType::Vector256);
        self.emit(TackyInstr::Vector(Box::new(TackyVector {
            template: "vinsertf128 $1, %2, %t1, %t0".to_owned(),
            tied: false,
            args: vec![low.clone(), high.clone()],
            dst: dst.clone(),
        })));
        dst
    }

    fn vector_of_lanes(
        &mut self,
        mut args: Vec<Exp>,
        ft: &FullType,
        reversed: bool,
    ) -> TackyResult<(TackyVal, CType)> {
        let FullType::Vector { elem, .. } = ft else {
            return Err("expected a vector of lanes".to_string());
        };
        let elem_type = elem.to_ctype();
        // `long long` vectors stand for all integer ones.
        let size = ft.byte_size_with(&self.struct_defs) / args.len().max(1);
        let ty = match size {
            _ if elem_type.is_floating() => elem_type,
            1 => CType::SChar,
            2 => CType::Short,
            4 => CType::Int,
            _ => CType::Long,
        };
        let bits = self.constant_lanes(&args, ty);
        if let Some(mut bits) = bits {
            if reversed {
                bits.reverse();
            }
            let arch = self.target.arch;
            let mut halves = Vec::new();
            for half in bits.chunks(16 / size) {
                let all = half.iter().rev().fold(0u128, |all, &lane| {
                    all.unbounded_shl(8 * size as u32) | u128::from(lane)
                });
                halves.push(Lanes { arch, sink: self }.constant(all));
            }
            let value = match halves.as_slice() {
                [low, high] => self.join_halves(low, high),
                [value] => value.clone(),
                _ => return Err("unexpected vector size".to_string()),
            };
            return Ok((self.write_vector(value, ft), ft.to_ctype()));
        }
        let object = self.fresh_tmp_full(ft);
        let TackyVal::Var(name) = object.clone() else {
            return Err("vector value must be addressable".to_string());
        };
        let count = args.len();
        for (index, arg) in args.drain(..).enumerate() {
            let (value, from) = self.emit_exp(arg)?;
            let src = self.convert_to(value, from, ty);
            let lane = if reversed { count - 1 - index } else { index };
            self.emit(TackyInstr::CopyToOffset {
                src,
                dst_name: name.clone(),
                offset: Self::checked_offset(0, lane * size, "vector lane")?,
            });
        }
        Ok((object, ft.to_ctype()))
    }

    /// The bits of each lane, if all of them are constants.
    fn constant_lanes(&mut self, elems: &[Exp], ty: CType) -> Option<Vec<u64>> {
        let bits = 8 * ty.size() as u32;
        elems
            .iter()
            .map(|elem| {
                let value = self.eval_static_constant_init(&Some(elem.clone())).ok()?;
                let lane = match ty {
                    CType::Float => u64::from((static_init_value_to_f64(value) as f32).to_bits()),
                    CType::Double => static_init_value_to_f64(value).to_bits(),
                    _ if value.source_is_double => return None,
                    _ => value.value as u64,
                };
                Some(lane & (u64::MAX >> (64 - bits)))
            })
            .collect()
    }

    /// Integer operands of an instruction are at least 32 bits wide.
    fn widen_operand(&mut self, value: TackyVal, ty: CType) -> TackyVal {
        if ty.is_floating() || ty.size() >= 4 {
            value
        } else {
            self.convert_to(value, ty, CType::Int)
        }
    }

    /// Emit one step of an intrinsic with only the operands that it uses.
    fn emit_simd_step(
        &mut self,
        step: &str,
        values: &[TackyVal],
        previous: Option<&TackyVal>,
        dst: TackyVal,
    ) -> TackyResult<()> {
        let operand = |number: usize| match number {
            9 => previous.cloned(),
            _ => values.get(number.wrapping_sub(1)).cloned(),
        };
        let mut used: Vec<usize> = Vec::new();
        let mut step = step;
        let tied = step.starts_with('+');
        if tied {
            step = &step[1..];
            let number = step.chars().next().and_then(|c| c.to_digit(10));
            if number.is_some() {
                step = step[1..].trim_start();
            }
            used.push(number.unwrap_or(1) as usize);
        }
        let mut template = String::with_capacity(step.len());
        let mut chars = step.chars().peekable();
        while let Some(c) = chars.next() {
            template.push(c);
            if c != '%' {
                continue;
            }
            if chars.peek() == Some(&'%') {
                template.extend(chars.next());
                continue;
            }
            if chars.peek().is_some_and(char::is_ascii_alphabetic) {
                template.extend(chars.next());
            }
            // A register name, not an operand.
            let Some(number) = chars.peek().and_then(|c| c.to_digit(10)) else {
                continue;
            };
            chars.next();
            let number = number as usize;
            let index = match used.iter().position(|&other| other == number) {
                _ if number == 0 => 0,
                Some(index) => index + 1,
                None => {
                    used.push(number);
                    used.len()
                }
            };
            template.push_str(&index.to_string());
        }
        let args = used
            .iter()
            .map(|&number| operand(number))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| format!("missing operand in {step}"))?;
        self.emit(TackyInstr::Vector(Box::new(TackyVector {
            template,
            tied,
            args,
            dst,
        })));
        Ok(())
    }

    /// Use the instructions that `select` finds for an operation on vectors.
    fn simd_operation(
        &mut self,
        ft: &FullType,
        inputs: &[&TackyVal],
        select: impl FnOnce(&mut Lanes<'_>, CType, &[TackyVal]) -> Option<TackyVal>,
    ) -> TackyResult<Option<TackyVal>> {
        let FullType::Vector { elem, .. } = ft else {
            return Ok(None);
        };
        let ty = elem.to_ctype();
        let register = self.vector_register(ft);
        // The low half of a register holds an eight-byte vector. What an SSE
        // instruction makes of the rest could raise an exception.
        let supported = match register {
            Some(CType::Vector128) => true,
            Some(CType::Double) => !ty.is_floating(),
            _ => false,
        };
        if !self.simd || !supported {
            return Ok(None);
        }
        let start = self.instructions.len();
        let arch = self.target.arch;
        let mut values = Vec::with_capacity(inputs.len());
        for &input in inputs {
            values.push(if self.val_full_type(input).is_vector() {
                self.read_vector(input)?
            } else {
                input.clone()
            });
        }
        let mut lanes = Lanes { arch, sink: self };
        let mut result = select(&mut lanes, ty, &values);
        if register == Some(CType::Double) {
            result = result.and_then(|value| lanes.first_lane(&value, CType::Double));
        }
        let Some(result) = result else {
            self.instructions.truncate(start);
            return Ok(None);
        };
        Ok(Some(self.write_vector(result, ft)))
    }

    pub(super) fn simd_binary(
        &mut self,
        op: &TackyBinaryOp,
        ft: &FullType,
        operands: [&TackyVal; 2],
    ) -> TackyResult<Option<TackyVal>> {
        use TackyBinaryOp as Op;
        let vectors = operands.map(|value| self.val_full_type(value).is_vector());
        let left_shift = matches!(op, Op::ShiftLeft);
        // A scalar operand stands for a vector of copies.
        let mut scalars = operands.map(TackyVal::clone);
        if let (true, FullType::Vector { elem, .. }) = (self.simd && vectors != [true, true], ft) {
            if !matches!(op, Op::ShiftLeft | Op::ShiftRight) {
                for (value, vector) in scalars.iter_mut().zip(vectors) {
                    if !vector {
                        let from = match value {
                            TackyVal::Var(name) => self.symbol_types.get(name).copied(),
                            TackyVal::DoubleConstant(_) => Some(CType::Double),
                            _ => None,
                        }
                        .unwrap_or(CType::Int);
                        *value = self.convert_to(value.clone(), from, elem.to_ctype());
                    }
                }
            }
        }
        let operands = [&scalars[0], &scalars[1]];
        self.simd_operation(ft, &operands, |lanes, ty, values| {
            if matches!(op, Op::ShiftLeft | Op::ShiftRight) {
                let (TackyVal::Constant(count), [true, false]) = (&values[1], vectors) else {
                    return None;
                };
                return lanes.shift(left_shift, &values[0], *count, ty);
            }
            let mut splat = |index: usize| {
                if vectors[index] {
                    Some(values[index].clone())
                } else {
                    lanes.splat(&values[index], ty)
                }
            };
            let values = [splat(0)?, splat(1)?];
            match op {
                Op::Equal
                | Op::NotEqual
                | Op::LessThan
                | Op::LessEqual
                | Op::GreaterThan
                | Op::GreaterEqual => lanes.compare(op, &values[0], &values[1], ty),
                _ => lanes.binary(op, &values[0], &values[1], ty),
            }
        })
    }

    pub(super) fn simd_unary(
        &mut self,
        op: &UnaryOp,
        value: &TackyVal,
        ft: &FullType,
    ) -> TackyResult<Option<TackyVal>> {
        self.simd_operation(ft, &[value], |lanes, ty, values| match op {
            UnaryOp::Negate => lanes.negate(&values[0], ty),
            UnaryOp::Complement => lanes.complement(&values[0]),
            _ => None,
        })
    }

    /// A vector whose lanes are all constants, as its bits.
    pub(super) fn vector_constant(&mut self, elems: &[Exp], ft: &FullType) -> Option<TackyVal> {
        let FullType::Vector { elem, lanes, .. } = ft else {
            return None;
        };
        let ty = elem.to_ctype();
        if !self.simd || self.vector_register(ft) != Some(CType::Vector128) || elems.len() > *lanes
        {
            return None;
        }
        let bits = 8 * ty.size() as usize;
        let mut all = 0u128;
        for (index, lane) in self.constant_lanes(elems, ty)?.into_iter().enumerate() {
            all |= u128::from(lane) << (bits * index);
        }
        let arch = self.target.arch;
        let value = Lanes { arch, sink: self }.constant(all);
        Some(self.write_vector(value, ft))
    }

    fn integer_constant(&mut self, exp: &Exp) -> Option<i64> {
        Self::eval_designator_index(exp).or_else(|| {
            let value = self.eval_static_constant_init(&Some(exp.clone())).ok()?;
            (!value.source_is_double).then_some(value.value)
        })
    }
}

impl crate::backend::simd::Sink for TackyGen {
    fn temp(&mut self, ty: CType) -> TackyVal {
        self.fresh_tmp(ty)
    }

    fn emit(&mut self, instr: TackyInstr) {
        TackyGen::emit(self, instr);
    }
}
