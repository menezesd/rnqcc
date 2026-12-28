//! Compile-time evaluation of static constant expressions used for static
//! initializers (integer/wide-integer constant folding, init-value conversion).
//! Split out of the main TACKY generator; these are pure functions over the AST
//! and share the parent module's `Static*` value types via `use super::*`.

use super::*;

impl TackyGen {
    /// Evaluate the long double parts before the ordinary scalar evaluator
    /// reduces its result to 64 bits. Other operands keep their C type until
    /// the usual arithmetic conversions (in particular, integer division).
    fn wide_float_value(&self, exp: &Exp) -> Option<LongDouble> {
        match exp {
            Exp::LongDoubleConstant(value) => return Some(*value),
            Exp::ArrayInit(values) if values.len() == 1 => {
                return self.wide_float_value(&values[0])
            }
            Exp::Cast(CType::LongDouble, _, expr) => return self.wide_float_value(expr),
            Exp::Int128Constant(n) => return Some(LongDouble::from_signed(*n)),
            Exp::UInt128Constant(n) => return Some(LongDouble::from_unsigned(*n)),
            _ => {}
        }
        if eval_static_integer_expr_ctype(exp, &self.full_types) == Some(CType::LongDouble) {
            match exp {
                Exp::Unary(UnaryOp::Negate, expr) => {
                    return Some(self.wide_float_value(expr)?.negate())
                }
                Exp::Binary(op, a, b) => {
                    return self.wide_float_value(a)?.binary(
                        op,
                        self.wide_float_value(b)?,
                        self.target,
                    );
                }
                Exp::Conditional(cond, a, b) => {
                    let taken = eval_static_condition(
                        cond,
                        &self.struct_defs,
                        &self.full_types,
                        &self.static_const_values,
                    )?;
                    return self.wide_float_value(if taken { a } else { b });
                }
                _ => {}
            }
        }
        let raw = self.eval_static_constant_init(&Some(exp.clone())).ok()?;
        Some(if raw.source_is_double {
            LongDouble::from(f64::from_bits(raw.value as u64))
        } else if raw.source_is_unsigned {
            LongDouble::from_unsigned(raw.value as u64 as u128)
        } else {
            LongDouble::from_signed(raw.value as i128)
        })
    }

    pub(super) fn wide_float_init(&self, ty: CType, expression: &Exp) -> Option<StaticInit> {
        if ty != CType::LongDouble {
            return None;
        }
        let value = self.wide_float_value(expression)?;
        Some(if value.quad_bits() == 0 {
            StaticInit::ZeroInit(ty.size() as usize)
        } else {
            StaticInit::LongDoubleInit(value)
        })
    }
}

/// The truth of an address can be known even when its numeric value needs a
/// relocation. Reading a pointer variable is different from taking its address.
fn nonnull_address(exp: &Exp, full_types: &IndexMap<String, FullType>) -> bool {
    let name = match exp {
        Exp::Cast(CType::Pointer, _, inner) => return nonnull_address(inner, full_types),
        Exp::Unary(UnaryOp::AddrOf, inner) => match inner.as_ref() {
            Exp::Var(name) => name,
            other => return crate::initializer::is_string(other),
        },
        Exp::Var(name)
            if matches!(
                full_types.get(name),
                Some(FullType::Array { .. } | FullType::Function { .. })
            ) =>
        {
            name
        }
        _ => return crate::initializer::is_string(exp),
    };
    // An unresolved weak definition or weak reference may have address zero.
    full_types.contains_key(name)
        && !full_types.contains_key(&SymbolAttribute::Weak.marker_name(name))
        && !full_types.contains_key(&format!("__rnqcc_toplevel_asm_weakref_{name}"))
}

pub(super) fn eval_static_condition(
    cond: &Exp,
    struct_defs: &IndexMap<String, StructDef>,
    full_types: &IndexMap<String, FullType>,
    static_const_values: &IndexMap<String, StaticScalarValue>,
) -> Option<bool> {
    if nonnull_address(cond, full_types) {
        return Some(true);
    }
    Some(
        if matches!(
            eval_static_integer_expr_ctype(cond, full_types),
            Some(CType::Int128 | CType::UInt128)
        ) {
            !eval_static_wide_integer_constant_exp_with_context_and_values(
                cond,
                struct_defs,
                full_types,
                static_const_values,
                &IndexMap::new(),
            )?
            .is_zero()
        } else {
            static_integer_constant_is_true(
                eval_static_integer_constant_exp_with_context_and_values(
                    cond,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?,
            )
        },
    )
}

fn static_integer_constant_is_true(value: StaticIntegerConstant) -> bool {
    if value.is_double {
        f64::from_bits(value.value as u64) != 0.0
    } else {
        value.value != 0
    }
}

/// Truncate/convert a constant value to the target type's bit width
pub(super) fn convert_init_value(init_value: StaticScalarValue, target: CType) -> i64 {
    let val = init_value.value;
    let source_is_double = init_value.source_is_double;
    let source_is_unsigned = init_value.source_is_unsigned;

    if target == CType::Float && source_is_double {
        let d = f64::from_bits(val as u64) as f32;
        return d.to_bits() as i64;
    }
    if target == CType::Float && !source_is_double {
        let d = if source_is_unsigned {
            (val as u64) as f32
        } else {
            val as f32
        };
        return d.to_bits() as i64;
    }
    if target == CType::Double && !source_is_double {
        let d = if source_is_unsigned {
            (val as u64) as f64
        } else {
            val as f64
        };
        return (d.to_bits()) as i64;
    }
    if target == CType::LongDouble && !source_is_double {
        let d = if source_is_unsigned {
            (val as u64) as f64
        } else {
            val as f64
        };
        return d.to_bits() as i64;
    }
    if !matches!(target, CType::Double | CType::LongDouble) && source_is_double {
        let d = f64::from_bits(val as u64);
        return match target {
            CType::Char | CType::SChar => d as i8 as i64,
            CType::UnsignedPlainChar | CType::UChar => d as u8 as i64,
            CType::Short => d as i16 as i64,
            CType::UShort => d as u16 as i64,
            CType::Bool => (d != 0.0) as i64,
            CType::Int => d as i32 as i64,
            CType::UInt => d as u32 as i64,
            CType::Long => d as i64,
            CType::ULong => d as u64 as i64,
            CType::Float => (d as f32).to_bits() as i64,
            _ => val,
        };
    }
    match target {
        CType::Char | CType::SChar => val as i8 as i64,
        CType::UnsignedPlainChar | CType::UChar => val as u8 as i64,
        CType::Short => val as i16 as i64,
        CType::UShort => val as u16 as i64,
        CType::Bool => (val != 0) as i64,
        CType::Int => val as i32 as i64,
        CType::UInt => val as u32 as i64,
        CType::Long | CType::ULong | CType::Double | CType::LongDouble | CType::Pointer => val,
        CType::Int128 | CType::UInt128 | CType::Vector128 | CType::Vector256 => val,
        CType::Float => (val as f32).to_bits() as i64,
        CType::Void | CType::Struct => val,
    }
}

pub(super) fn static_init_value_to_f64(value: StaticScalarValue) -> f64 {
    if value.source_is_double {
        f64::from_bits(value.value as u64)
    } else if value.source_is_unsigned {
        value.value as u64 as f64
    } else {
        value.value as f64
    }
}

fn static_init_value_to_f32(value: StaticScalarValue) -> f32 {
    if value.source_is_double {
        f64::from_bits(value.value as u64) as f32
    } else if value.source_is_unsigned {
        value.value as u64 as f32
    } else {
        value.value as f32
    }
}

pub(super) fn neg_static_init_value(value: StaticScalarValue) -> StaticScalarValue {
    if value.source_is_double {
        StaticScalarValue::double_bits(-f64::from_bits(value.value as u64))
    } else {
        StaticScalarValue {
            value: value.value.wrapping_neg(),
            source_is_double: false,
            source_is_unsigned: value.source_is_unsigned,
        }
    }
}

pub(super) fn make_static_init(val: i64, t: CType) -> StaticInit {
    if val == 0 {
        StaticInit::ZeroInit(t.size() as usize)
    } else {
        match t {
            CType::Char | CType::SChar => StaticInit::CharInit(val as i8),
            CType::UnsignedPlainChar | CType::UChar => StaticInit::UCharInit(val as u8),
            CType::Short => StaticInit::ShortInit(val as i16),
            CType::UShort => StaticInit::UShortInit(val as u16),
            CType::Bool => StaticInit::UCharInit((val != 0) as u8),
            CType::Int => StaticInit::IntInit(val as i32),
            CType::UInt => StaticInit::UIntInit(val as u32),
            CType::Pointer if pointer_size() == 4 => StaticInit::UIntInit(val as u32),
            CType::Long | CType::Pointer => StaticInit::LongInit(val),
            CType::ULong => StaticInit::ULongInit(val as u64),
            CType::Int128 => StaticInit::Int128Init(val as i128),
            CType::UInt128 => StaticInit::UInt128Init(val as u64 as u128),
            CType::Float => StaticInit::FloatInit(f32::from_bits(val as u32)),
            CType::Double => StaticInit::DoubleInit(f64::from_bits(val as u64)),
            CType::LongDouble => StaticInit::LongDoubleInit(f64::from_bits(val as u64).into()),
            CType::Void | CType::Struct | CType::Vector128 | CType::Vector256 => {
                StaticInit::ZeroInit(0)
            }
        }
    }
}

pub(super) fn make_static_wide_integer_init(
    val: StaticWideIntegerConstant,
    t: CType,
) -> StaticInit {
    if val.is_zero() {
        return StaticInit::ZeroInit(t.size() as usize);
    }
    match t {
        CType::Int128 => StaticInit::Int128Init(val.value),
        CType::UInt128 => StaticInit::UInt128Init(val.value as u128),
        _ => make_static_init(val.value as i64, t),
    }
}

pub(super) fn eval_static_expr_full_type(
    exp: &Exp,
    full_types: &IndexMap<String, FullType>,
) -> Option<FullType> {
    match exp {
        Exp::Var(name) => full_types.get(name).cloned(),
        Exp::FunctionCall(name, _) => full_types.get(name)?.call_result().cloned(),
        Exp::IndirectCall(callee, _) => eval_static_expr_full_type(callee, full_types)?
            .call_result()
            .cloned(),
        Exp::StringLiteral(s) => Some(FullType::Array {
            elem: Box::new(FullType::Scalar(CType::plain_char_for(layout_target()))),
            size: c_string_byte_len(s) + 1,
        }),
        Exp::WideStringLiteral(s) => Some(FullType::Array {
            elem: Box::new(FullType::Scalar(CType::wchar_for(layout_target()))),
            size: s.chars().count() + 1,
        }),
        Exp::Utf16StringLiteral(s) => Some(FullType::Array {
            elem: Box::new(FullType::Scalar(CType::UShort)),
            size: s.encode_utf16().count() + 1,
        }),
        Exp::Utf32StringLiteral(s) => Some(FullType::Array {
            elem: Box::new(FullType::Scalar(CType::UInt)),
            size: s.chars().count() + 1,
        }),
        Exp::Cast(_, Some(ft), _) => Some(ft.clone()),
        Exp::Cast(ctype, None, _) => Some(FullType::Scalar(*ctype)),
        Exp::Unary(UnaryOp::Deref, inner) => match eval_static_expr_full_type(inner, full_types)? {
            FullType::Pointer(pointee) | FullType::Array { elem: pointee, .. } => Some(*pointee),
            _ => None,
        },
        Exp::Unary(UnaryOp::AddrOf, inner) => Some(FullType::Pointer(Box::new(
            eval_static_expr_full_type(inner, full_types)?,
        ))),
        Exp::Subscript(arr, _) => match eval_static_expr_full_type(arr, full_types)? {
            FullType::Array { elem, .. } => Some(*elem),
            FullType::Pointer(pointee) => Some(*pointee),
            _ => None,
        },
        _ => None,
    }
}

/// [`eval_static_expr_full_type`] that also types member accesses, so
/// `sizeof(((T *)0)->member)` (a common field-size idiom) is a constant.
pub(super) fn eval_static_expr_full_type_with_structs(
    exp: &Exp,
    full_types: &IndexMap<String, FullType>,
    struct_defs: &IndexMap<String, StructDef>,
) -> Option<FullType> {
    let member_type = |base: FullType, member: &str| -> Option<FullType> {
        let FullType::Struct(tag) = base else {
            return None;
        };
        struct_defs
            .get(&tag)?
            .members
            .iter()
            .find(|candidate| candidate.name == member)
            .map(|found| found.member_full_type.clone())
    };
    let recurse =
        |inner: &Exp| eval_static_expr_full_type_with_structs(inner, full_types, struct_defs);
    match exp {
        Exp::Comma(_, right) => Some(recurse(right)?.decay()),
        Exp::IndirectCall(callee, _) => recurse(callee)?.call_result().cloned(),
        Exp::Dot(base, member) => member_type(recurse(base)?, member),
        Exp::Arrow(base, member) => match recurse(base)? {
            FullType::Pointer(pointee) | FullType::Array { elem: pointee, .. } => {
                member_type(*pointee, member)
            }
            _ => None,
        },
        Exp::Unary(UnaryOp::Deref, inner) => match recurse(inner)? {
            FullType::Pointer(pointee) | FullType::Array { elem: pointee, .. } => Some(*pointee),
            _ => None,
        },
        Exp::Unary(UnaryOp::AddrOf, inner) => Some(FullType::Pointer(Box::new(recurse(inner)?))),
        Exp::Subscript(arr, _) => match recurse(arr)? {
            FullType::Array { elem, .. } | FullType::Pointer(elem) => Some(*elem),
            _ => None,
        },
        Exp::Constant(_)
        | Exp::UIntConstant(_)
        | Exp::LongConstant(_)
        | Exp::ULongConstant(_)
        | Exp::Int128Constant(_)
        | Exp::UInt128Constant(_)
        | Exp::DoubleConstant(_)
        | Exp::LongDoubleConstant(_)
        | Exp::SizeOf(_)
        | Exp::SizeOfType(..)
        | Exp::AlignOfType(_) => {
            eval_static_integer_expr_ctype(exp, full_types).map(FullType::Scalar)
        }
        Exp::Binary(op, ..) if static_binary_op_yields_int(op) => {
            Some(FullType::Scalar(CType::Int))
        }
        _ => eval_static_expr_full_type(exp, full_types),
    }
}

pub(super) fn eval_static_integer_expr_ctype(
    exp: &Exp,
    full_types: &IndexMap<String, FullType>,
) -> Option<CType> {
    match exp {
        Exp::Constant(_) => Some(CType::Int),
        Exp::LongConstant(_) => Some(CType::Long),
        Exp::UIntConstant(_) => Some(CType::UInt),
        Exp::ULongConstant(_) => Some(CType::ULong),
        Exp::Int128Constant(_) => Some(CType::Int128),
        Exp::UInt128Constant(_) => Some(CType::UInt128),
        Exp::DoubleConstant(_) => Some(CType::Double),
        Exp::LongDoubleConstant(_) => Some(CType::LongDouble),
        Exp::FunctionCall(name, args) if static_floating_builtin(name, args).is_some() => {
            Some(CType::Double)
        }
        Exp::SizeOf(_) | Exp::SizeOfType(_, _) | Exp::AlignOfType(_) => Some(CType::size_type()),
        Exp::Cast(ctype, None, _) => Some(*ctype),
        Exp::Cast(_, Some(ft), _) => Some(ft.to_ctype()),
        Exp::Unary(UnaryOp::Negate | UnaryOp::Complement, inner) => {
            Some(eval_static_integer_expr_ctype(inner, full_types)?.promote())
        }
        Exp::Unary(UnaryOp::LogicalNot, _) => Some(CType::Int),
        Exp::Binary(op, left, right) => {
            if static_binary_op_yields_int(op) {
                return Some(CType::Int);
            }
            let left_type = eval_static_integer_expr_ctype(left, full_types)?;
            let right_type = eval_static_integer_expr_ctype(right, full_types)?;
            if matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight) {
                Some(left_type.promote())
            } else {
                Some(CType::common(left_type, right_type))
            }
        }
        Exp::Conditional(_, then_exp, else_exp) => {
            let then_type = eval_static_integer_expr_ctype(then_exp, full_types)?;
            let else_type = eval_static_integer_expr_ctype(else_exp, full_types)?;
            Some(CType::common(then_type, else_type))
        }
        _ => Some(eval_static_expr_full_type(exp, full_types)?.to_ctype()),
    }
}

pub(super) fn static_binary_op_yields_int(op: &BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::LogicalAnd
            | BinaryOp::LogicalOr
            | BinaryOp::Equal
            | BinaryOp::NotEqual
            | BinaryOp::LessThan
            | BinaryOp::GreaterThan
            | BinaryOp::LessEqual
            | BinaryOp::GreaterEqual
    )
}

pub(super) fn eval_static_integer_binary_operand_ctype(
    op: &BinaryOp,
    left: &Exp,
    right: &Exp,
    full_types: &IndexMap<String, FullType>,
) -> Option<CType> {
    let left_type = eval_static_integer_expr_ctype(left, full_types)?;
    let right_type = eval_static_integer_expr_ctype(right, full_types)?;
    if matches!(op, BinaryOp::ShiftLeft | BinaryOp::ShiftRight) {
        Some(left_type.promote())
    } else {
        Some(CType::common(left_type, right_type))
    }
}

pub(super) fn eval_static_integer_constant_exp_with_context(
    exp: &Exp,
    struct_defs: &IndexMap<String, StructDef>,
    full_types: &IndexMap<String, FullType>,
) -> Option<StaticIntegerConstant> {
    eval_static_integer_constant_exp_with_context_and_values(
        exp,
        struct_defs,
        full_types,
        &IndexMap::new(),
    )
}

/// Value of `__builtin_inf*`, `__builtin_huge_val*`, and `__builtin_nan*`
/// with a string-literal tag, which GCC and Clang fold in constant
/// expressions (`NAN` and `INFINITY` expand to them in system headers).
pub(super) fn static_floating_builtin(name: &str, args: &[Exp]) -> Option<f64> {
    match name {
        "__builtin_inf"
        | "__builtin_inff"
        | "__builtin_infl"
        | "__builtin_huge_val"
        | "__builtin_huge_valf"
        | "__builtin_huge_vall"
            if args.is_empty() =>
        {
            Some(f64::INFINITY)
        }
        "__builtin_nan" | "__builtin_nanf" | "__builtin_nanl"
            if matches!(args, [Exp::StringLiteral(_)]) =>
        {
            Some(f64::NAN)
        }
        "__builtin_nans" | "__builtin_nansf" | "__builtin_nansl"
            if matches!(args, [Exp::StringLiteral(_)]) =>
        {
            Some(f64::from_bits(0x7ff4_0000_0000_0000))
        }
        _ => None,
    }
}

fn eval_static_floating_operand(
    exp: &Exp,
    target: CType,
    struct_defs: &IndexMap<String, StructDef>,
    full_types: &IndexMap<String, FullType>,
    static_const_values: &IndexMap<String, StaticScalarValue>,
) -> Option<StaticIntegerConstant> {
    if matches!(
        eval_static_integer_expr_ctype(exp, full_types),
        Some(CType::Int128 | CType::UInt128)
    ) {
        let cast = Exp::Cast(target, None, Box::new(exp.clone()));
        eval_static_integer_constant_exp_with_context_and_values(
            &cast,
            struct_defs,
            full_types,
            static_const_values,
        )
    } else {
        eval_static_integer_constant_exp_with_context_and_values(
            exp,
            struct_defs,
            full_types,
            static_const_values,
        )
    }
}

pub(super) fn eval_static_integer_constant_exp_with_context_and_values(
    exp: &Exp,
    struct_defs: &IndexMap<String, StructDef>,
    full_types: &IndexMap<String, FullType>,
    static_const_values: &IndexMap<String, StaticScalarValue>,
) -> Option<StaticIntegerConstant> {
    match exp {
        Exp::Constant(c) | Exp::LongConstant(c) => Some(static_integer_constant(*c, false, false)),
        Exp::UIntConstant(c) | Exp::ULongConstant(c) => {
            Some(static_integer_constant(*c, false, true))
        }
        Exp::Int128Constant(c) => Some(static_integer_constant(*c as i64, false, false)),
        Exp::UInt128Constant(c) => Some(static_integer_constant(*c as i64, false, true)),
        Exp::Subscript(..) => {
            let element = eval_static_wide_integer_constant_exp_with_context_and_values(
                exp,
                struct_defs,
                full_types,
                static_const_values,
                &IndexMap::new(),
            )?;
            Some(static_integer_constant(
                element.value as i64,
                false,
                element.is_unsigned,
            ))
        }
        Exp::LongDoubleConstant(d) => Some(static_integer_constant(
            d.to_f64().to_bits() as i64,
            true,
            false,
        )),
        Exp::DoubleConstant(d) => Some(static_integer_constant(d.to_bits() as i64, true, false)),
        Exp::FunctionCall(name, _) if name == "__builtin_constant_p" => {
            Some(static_integer_constant(0, false, false))
        }
        Exp::FunctionCall(name, args) => static_floating_builtin(name, args)
            .map(|value| static_integer_constant(value.to_bits() as i64, true, false)),
        Exp::Var(name) => static_const_values.get(name).map(|value| {
            static_integer_constant(
                value.value,
                value.source_is_double,
                value.source_is_unsigned,
            )
        }),
        Exp::SizeOf(inner) => {
            let ft = eval_static_expr_full_type_with_structs(inner, full_types, struct_defs)?;
            if ft.contains_vla_placeholder_with(struct_defs) {
                return None;
            }
            Some(static_integer_constant(
                i64::try_from(ft.checked_byte_size_with(struct_defs)?).ok()?,
                false,
                true,
            ))
        }
        Exp::SizeOfType(_, ft) if !ft.contains_vla_placeholder_with(struct_defs) => {
            Some(static_integer_constant(
                i64::try_from(ft.checked_byte_size_with(struct_defs)?).ok()?,
                false,
                true,
            ))
        }
        Exp::SizeOfType(_, _) => None,
        Exp::AlignOfType(ft) => Some(static_integer_constant(
            i64::try_from(ft.alignment_with(struct_defs)).ok()?,
            false,
            true,
        )),
        Exp::Cast(target, _, inner) => {
            if target.is_floating()
                && matches!(
                    eval_static_integer_expr_ctype(inner, full_types),
                    Some(CType::Int128 | CType::UInt128)
                )
            {
                let value = eval_static_wide_integer_constant_exp_with_context_and_values(
                    inner,
                    struct_defs,
                    full_types,
                    static_const_values,
                    &IndexMap::new(),
                )?;
                let converted = if *target == CType::Float {
                    if value.is_unsigned {
                        value.value as u128 as f32 as f64
                    } else {
                        value.value as f32 as f64
                    }
                } else if value.is_unsigned {
                    value.value as u128 as f64
                } else {
                    value.value as f64
                };
                return Some(static_integer_constant(
                    converted.to_bits() as i64,
                    true,
                    *target == CType::Float,
                ));
            }
            if !target.is_floating()
                && !matches!(target, CType::Void | CType::Struct | CType::Pointer)
                && matches!(
                    eval_static_integer_expr_ctype(inner, full_types),
                    Some(CType::Int128 | CType::UInt128)
                )
            {
                let value = eval_static_wide_integer_constant_exp_with_context_and_values(
                    inner,
                    struct_defs,
                    full_types,
                    static_const_values,
                    &IndexMap::new(),
                )?;
                return Some(static_wide_integer_as_narrow_constant(value, *target));
            }
            if let Exp::ArrayInit(elems) = inner.as_ref() {
                let [value] = elems.as_slice() else {
                    return None;
                };
                eval_static_integer_constant_exp_with_context_and_values(
                    value,
                    struct_defs,
                    full_types,
                    static_const_values,
                )
            } else {
                let constant = eval_static_integer_constant_exp_with_context_and_values(
                    inner,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?;
                if target.is_floating() {
                    let value = if *target == CType::Float {
                        static_init_value_to_f32(constant.as_scalar_value()) as f64
                    } else {
                        static_init_value_to_f64(constant.as_scalar_value())
                    };
                    Some(static_integer_constant(
                        value.to_bits() as i64,
                        true,
                        *target == CType::Float,
                    ))
                } else if constant.is_double {
                    let value = f64::from_bits(constant.value as u64);
                    let target_unsigned = matches!(
                        target,
                        CType::Bool
                            | CType::UnsignedPlainChar
                            | CType::UChar
                            | CType::UShort
                            | CType::UInt
                            | CType::ULong
                            | CType::UInt128
                    );
                    let raw = if *target == CType::Bool {
                        (value != 0.0) as i64
                    } else if target_unsigned {
                        value as u64 as i64
                    } else {
                        value as i64
                    };
                    Some(static_integer_constant(raw, false, target_unsigned))
                } else {
                    let target_unsigned = matches!(
                        target,
                        CType::Bool
                            | CType::UnsignedPlainChar
                            | CType::UChar
                            | CType::UShort
                            | CType::UInt
                            | CType::ULong
                            | CType::UInt128
                    );
                    Some(static_integer_constant(
                        convert_init_value(
                            StaticScalarValue {
                                value: constant.value,
                                source_is_double: false,
                                source_is_unsigned: constant.is_unsigned,
                            },
                            *target,
                        ),
                        false,
                        target_unsigned,
                    ))
                }
            }
        }
        Exp::Unary(op, inner) => {
            let operand_type = eval_static_integer_expr_ctype(inner, full_types);
            if matches!(operand_type, Some(CType::Int128 | CType::UInt128)) {
                let value = eval_static_wide_integer_constant_exp_with_context_and_values(
                    exp,
                    struct_defs,
                    full_types,
                    static_const_values,
                    &IndexMap::new(),
                )?;
                let result_type = eval_static_integer_expr_ctype(exp, full_types)?;
                return Some(static_wide_integer_as_narrow_constant(value, result_type));
            }
            let constant = eval_static_integer_constant_exp_with_context_and_values(
                inner,
                struct_defs,
                full_types,
                static_const_values,
            )?;
            match op {
                UnaryOp::Negate if constant.is_double => {
                    let d = -f64::from_bits(constant.value as u64);
                    Some(static_integer_constant(
                        d.to_bits() as i64,
                        true,
                        constant.is_unsigned,
                    ))
                }
                UnaryOp::Negate | UnaryOp::Complement if !constant.is_double => {
                    let bits = if matches!(op, UnaryOp::Complement) {
                        !constant.value
                    } else {
                        constant.value.wrapping_neg()
                    };
                    // Finish the operation in the promoted integer type before
                    // an enclosing cast can widen it. Both ~0U and -1U are
                    // UINT_MAX, while -(unsigned char)1 is a signed int.
                    if let Some(ty) = operand_type.map(CType::promote) {
                        let value = convert_init_value(StaticScalarValue::integer(bits), ty);
                        Some(static_integer_constant(value, false, !ty.is_signed()))
                    } else {
                        Some(static_integer_constant(bits, false, constant.is_unsigned))
                    }
                }
                UnaryOp::LogicalNot => Some(static_integer_constant(
                    (!static_integer_constant_is_true(constant)) as i64,
                    false,
                    false,
                )),
                _ => None,
            }
        }
        Exp::Binary(op, left_exp, right_exp) => {
            let op_type =
                eval_static_integer_binary_operand_ctype(op, left_exp, right_exp, full_types);
            if matches!(op_type, Some(CType::Int128 | CType::UInt128)) {
                let value = eval_static_wide_integer_constant_exp_with_context_and_values(
                    exp,
                    struct_defs,
                    full_types,
                    static_const_values,
                    &IndexMap::new(),
                )?;
                let result_type = eval_static_integer_expr_ctype(exp, full_types)?;
                return Some(static_wide_integer_as_narrow_constant(value, result_type));
            }
            let left = if let Some(ctype) = op_type.filter(|ctype| ctype.is_floating()) {
                eval_static_floating_operand(
                    left_exp,
                    ctype,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?
            } else {
                eval_static_integer_constant_exp_with_context_and_values(
                    left_exp,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?
            };
            let left_true = static_integer_constant_is_true(left);
            if (matches!(op, BinaryOp::LogicalAnd) && !left_true)
                || (matches!(op, BinaryOp::LogicalOr) && left_true)
            {
                return Some(static_integer_constant(left_true as i64, false, false));
            }
            let right = if let Some(ctype) = op_type.filter(|ctype| ctype.is_floating()) {
                eval_static_floating_operand(
                    right_exp,
                    ctype,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?
            } else {
                eval_static_integer_constant_exp_with_context_and_values(
                    right_exp,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?
            };
            if left.is_double || right.is_double {
                let use_float = (left.is_unsigned || !left.is_double)
                    && (right.is_unsigned || !right.is_double);
                let left_value = if left.is_double {
                    f64::from_bits(left.value as u64)
                } else if left.is_unsigned && use_float {
                    left.value as u64 as f32 as f64
                } else if left.is_unsigned {
                    left.value as u64 as f64
                } else if use_float {
                    left.value as f32 as f64
                } else {
                    left.value as f64
                };
                let right_value = if right.is_double {
                    f64::from_bits(right.value as u64)
                } else if right.is_unsigned && use_float {
                    right.value as u64 as f32 as f64
                } else if right.is_unsigned {
                    right.value as u64 as f64
                } else if use_float {
                    right.value as f32 as f64
                } else {
                    right.value as f64
                };
                return match op {
                    BinaryOp::Add => {
                        let value = if use_float {
                            (left_value + right_value) as f32 as f64
                        } else {
                            left_value + right_value
                        };
                        Some(static_integer_constant(
                            value.to_bits() as i64,
                            true,
                            use_float,
                        ))
                    }
                    BinaryOp::Sub => {
                        let value = if use_float {
                            (left_value - right_value) as f32 as f64
                        } else {
                            left_value - right_value
                        };
                        Some(static_integer_constant(
                            value.to_bits() as i64,
                            true,
                            use_float,
                        ))
                    }
                    BinaryOp::Mul => {
                        let value = if use_float {
                            (left_value * right_value) as f32 as f64
                        } else {
                            left_value * right_value
                        };
                        Some(static_integer_constant(
                            value.to_bits() as i64,
                            true,
                            use_float,
                        ))
                    }
                    BinaryOp::Div => {
                        let value = if use_float {
                            (left_value / right_value) as f32 as f64
                        } else {
                            left_value / right_value
                        };
                        Some(static_integer_constant(
                            value.to_bits() as i64,
                            true,
                            use_float,
                        ))
                    }
                    BinaryOp::LogicalAnd => Some(static_integer_constant(
                        (left_value != 0.0 && right_value != 0.0) as i64,
                        false,
                        false,
                    )),
                    BinaryOp::LogicalOr => Some(static_integer_constant(
                        (left_value != 0.0 || right_value != 0.0) as i64,
                        false,
                        false,
                    )),
                    BinaryOp::Equal => Some(static_integer_constant(
                        (left_value == right_value) as i64,
                        false,
                        false,
                    )),
                    BinaryOp::NotEqual => Some(static_integer_constant(
                        (left_value != right_value) as i64,
                        false,
                        false,
                    )),
                    BinaryOp::LessThan => Some(static_integer_constant(
                        (left_value < right_value) as i64,
                        false,
                        false,
                    )),
                    BinaryOp::GreaterThan => Some(static_integer_constant(
                        (left_value > right_value) as i64,
                        false,
                        false,
                    )),
                    BinaryOp::LessEqual => Some(static_integer_constant(
                        (left_value <= right_value) as i64,
                        false,
                        false,
                    )),
                    BinaryOp::GreaterEqual => Some(static_integer_constant(
                        (left_value >= right_value) as i64,
                        false,
                        false,
                    )),
                    _ => None,
                };
            }
            let is_unsigned = op_type.map_or(left.is_unsigned || right.is_unsigned, |ctype| {
                !ctype.is_signed()
            });
            if is_unsigned {
                let op_type = op_type.unwrap_or(CType::ULong);
                let narrow = op_type.size() <= CType::UInt.size();
                let left_u = if narrow {
                    left.value as u32 as u64
                } else {
                    left.value as u64
                };
                let right_u = if narrow {
                    right.value as u32 as u64
                } else {
                    right.value as u64
                };
                let value = match op {
                    BinaryOp::BitwiseAnd => left_u & right_u,
                    BinaryOp::BitwiseNand => !(left_u & right_u),
                    BinaryOp::BitwiseOr => left_u | right_u,
                    BinaryOp::BitwiseXor => left_u ^ right_u,
                    BinaryOp::Equal => (left_u == right_u) as u64,
                    BinaryOp::NotEqual => (left_u != right_u) as u64,
                    BinaryOp::LessThan => (left_u < right_u) as u64,
                    BinaryOp::GreaterThan => (left_u > right_u) as u64,
                    BinaryOp::LessEqual => (left_u <= right_u) as u64,
                    BinaryOp::GreaterEqual => (left_u >= right_u) as u64,
                    _ => match op {
                        BinaryOp::Add => left_u.wrapping_add(right_u),
                        BinaryOp::Sub => left_u.wrapping_sub(right_u),
                        BinaryOp::Mul => left_u.wrapping_mul(right_u),
                        BinaryOp::Div => {
                            if right_u == 0 {
                                return None;
                            }
                            left_u / right_u
                        }
                        BinaryOp::Mod => {
                            if right_u == 0 {
                                return None;
                            }
                            left_u % right_u
                        }
                        BinaryOp::ShiftLeft => {
                            let amount = u32::try_from(right.value).ok()?;
                            left_u.checked_shl(amount)?
                        }
                        BinaryOp::ShiftRight => {
                            let amount = u32::try_from(right.value).ok()?;
                            left_u.checked_shr(amount)?
                        }
                        BinaryOp::LogicalAnd => (left_u != 0 && right_u != 0) as u64,
                        BinaryOp::LogicalOr => (left_u != 0 || right_u != 0) as u64,
                        _ => return None,
                    },
                };
                let value = if narrow {
                    value as u32 as i64
                } else {
                    value as i64
                };
                return Some(static_integer_constant(
                    value,
                    false,
                    !static_binary_op_yields_int(op),
                ));
            }
            let value = match op {
                BinaryOp::Add => left.value.wrapping_add(right.value),
                BinaryOp::Sub => left.value.wrapping_sub(right.value),
                BinaryOp::Mul => left.value.wrapping_mul(right.value),
                BinaryOp::Div => {
                    if right.value == 0 {
                        return None;
                    }
                    left.value.checked_div(right.value)?
                }
                BinaryOp::Mod => {
                    if right.value == 0 {
                        return None;
                    }
                    left.value.checked_rem(right.value)?
                }
                BinaryOp::BitwiseAnd => left.value & right.value,
                BinaryOp::BitwiseNand => !(left.value & right.value),
                BinaryOp::BitwiseOr => left.value | right.value,
                BinaryOp::BitwiseXor => left.value ^ right.value,
                BinaryOp::ShiftLeft => {
                    let amount = u32::try_from(right.value).ok()?;
                    left.value.checked_shl(amount)?
                }
                BinaryOp::ShiftRight => {
                    let amount = u32::try_from(right.value).ok()?;
                    left.value.checked_shr(amount)?
                }
                BinaryOp::LogicalAnd => (left.value != 0 && right.value != 0) as i64,
                BinaryOp::LogicalOr => (left.value != 0 || right.value != 0) as i64,
                BinaryOp::Equal => (left.value == right.value) as i64,
                BinaryOp::NotEqual => (left.value != right.value) as i64,
                BinaryOp::LessThan => (left.value < right.value) as i64,
                BinaryOp::GreaterThan => (left.value > right.value) as i64,
                BinaryOp::LessEqual => (left.value <= right.value) as i64,
                BinaryOp::GreaterEqual => (left.value >= right.value) as i64,
            };
            Some(static_integer_constant(
                value,
                false,
                is_unsigned && !static_binary_op_yields_int(op),
            ))
        }
        Exp::Conditional(cond, then_exp, else_exp) => {
            let condition_is_true =
                eval_static_condition(cond, struct_defs, full_types, static_const_values)?;
            let selected = if condition_is_true {
                then_exp
            } else {
                else_exp
            };
            let result_type = eval_static_integer_expr_ctype(exp, full_types);
            let value = if let Some(ctype) = result_type.filter(|ctype| ctype.is_floating()) {
                eval_static_floating_operand(
                    selected,
                    ctype,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?
            } else {
                eval_static_integer_constant_exp_with_context_and_values(
                    selected,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?
            };
            Some(match result_type {
                Some(ctype) if ctype.is_floating() => {
                    let value = if ctype == CType::Float {
                        static_init_value_to_f32(value.as_scalar_value()) as f64
                    } else {
                        static_init_value_to_f64(value.as_scalar_value())
                    };
                    static_integer_constant(value.to_bits() as i64, true, ctype == CType::Float)
                }
                Some(ctype) if !value.is_double && !ctype.is_pointer() => static_integer_constant(
                    convert_init_value(value.as_scalar_value(), ctype),
                    false,
                    !ctype.is_signed(),
                ),
                _ => value,
            })
        }
        _ => None,
    }
}

#[allow(dead_code)]
pub(super) fn eval_static_integer_constant_exp(exp: &Exp) -> Option<StaticIntegerConstant> {
    eval_static_integer_constant_exp_with_context(exp, &IndexMap::new(), &IndexMap::new())
}

pub(super) fn cast_static_wide_integer(
    value: StaticWideIntegerConstant,
    target: CType,
) -> StaticWideIntegerConstant {
    let signed_value = value.value;
    let converted = match target {
        CType::Bool => {
            (if value.is_unsigned {
                value.value as u128 != 0
            } else {
                value.value != 0
            }) as i128
        }
        CType::Char | CType::SChar => signed_value as i8 as i128,
        CType::UnsignedPlainChar | CType::UChar => signed_value as u8 as i128,
        CType::Short => signed_value as i16 as i128,
        CType::UShort => signed_value as u16 as i128,
        CType::Int => signed_value as i32 as i128,
        CType::UInt => signed_value as u32 as i128,
        CType::Long => signed_value as i64 as i128,
        CType::ULong => signed_value as u64 as i128,
        CType::Int128 => signed_value,
        CType::UInt128 => signed_value as u128 as i128,
        _ => signed_value,
    };
    StaticWideIntegerConstant::new(converted, !target.is_signed())
}

pub(super) fn static_wide_integer_as_narrow_constant(
    value: StaticWideIntegerConstant,
    target: CType,
) -> StaticIntegerConstant {
    let converted = cast_static_wide_integer(value, target);
    static_integer_constant(converted.value as i64, false, !target.is_signed())
}

fn static_float_expr_uses_wide_integer(exp: &Exp, full_types: &IndexMap<String, FullType>) -> bool {
    match exp {
        Exp::Int128Constant(_) | Exp::UInt128Constant(_) => true,
        Exp::Var(name) => full_types
            .get(name)
            .is_some_and(|ft| matches!(ft.to_ctype(), CType::Int128 | CType::UInt128)),
        Exp::Cast(ctype, _, inner) => {
            matches!(ctype, CType::Int128 | CType::UInt128)
                || static_float_expr_uses_wide_integer(inner, full_types)
        }
        Exp::Unary(_, inner) => static_float_expr_uses_wide_integer(inner, full_types),
        Exp::Binary(_, left, right) => {
            static_float_expr_uses_wide_integer(left, full_types)
                || static_float_expr_uses_wide_integer(right, full_types)
        }
        Exp::Conditional(cond, left, right) => {
            static_float_expr_uses_wide_integer(cond, full_types)
                || static_float_expr_uses_wide_integer(left, full_types)
                || static_float_expr_uses_wide_integer(right, full_types)
        }
        _ => false,
    }
}

pub(super) fn eval_static_wide_integer_constant_exp_with_context_and_values(
    exp: &Exp,
    struct_defs: &IndexMap<String, StructDef>,
    full_types: &IndexMap<String, FullType>,
    static_const_values: &IndexMap<String, StaticScalarValue>,
    static_wide_const_values: &IndexMap<String, StaticWideIntegerConstant>,
) -> Option<StaticWideIntegerConstant> {
    match exp {
        Exp::Constant(c) | Exp::LongConstant(c) => {
            Some(StaticWideIntegerConstant::new(*c as i128, false))
        }
        Exp::UIntConstant(c) | Exp::ULongConstant(c) => {
            Some(StaticWideIntegerConstant::new(*c as u64 as i128, true))
        }
        Exp::Int128Constant(c) => Some(StaticWideIntegerConstant::new(*c, false)),
        Exp::UInt128Constant(c) => Some(StaticWideIntegerConstant::new(*c as i128, true)),
        // GNU C permits a constant index into a literal in a static initializer.
        // Index execution code units, including exactly one trailing null.
        Exp::Subscript(base, index) => {
            let index = eval_static_wide_integer_constant_exp_with_context_and_values(
                index,
                struct_defs,
                full_types,
                static_const_values,
                static_wide_const_values,
            )?;
            let i = usize::try_from(index.value).ok()?;
            let unit = match base.as_ref() {
                Exp::StringLiteral(s) => {
                    u32::from(c_string_bytes(s).into_iter().chain([0]).nth(i)?)
                }
                Exp::Utf16StringLiteral(s) => u32::from(s.encode_utf16().chain([0]).nth(i)?),
                Exp::WideStringLiteral(s) | Exp::Utf32StringLiteral(s) => {
                    s.chars().map(u32::from).chain([0]).nth(i)?
                }
                _ => return None,
            };
            Some(cast_static_wide_integer(
                StaticWideIntegerConstant::new(i128::from(unit), true),
                eval_static_integer_expr_ctype(exp, full_types)?,
            ))
        }
        Exp::Var(name) => static_wide_const_values.get(name).copied().or_else(|| {
            static_const_values.get(name).and_then(|value| {
                if value.source_is_double {
                    None
                } else if value.source_is_unsigned {
                    Some(StaticWideIntegerConstant::new(
                        value.value as u64 as i128,
                        true,
                    ))
                } else {
                    Some(StaticWideIntegerConstant::new(value.value as i128, false))
                }
            })
        }),
        Exp::SizeOf(inner) => {
            let ft = eval_static_expr_full_type_with_structs(inner, full_types, struct_defs)?;
            if ft.contains_vla_placeholder_with(struct_defs) {
                return None;
            }
            Some(StaticWideIntegerConstant::new(
                i128::try_from(ft.checked_byte_size_with(struct_defs)?).ok()?,
                true,
            ))
        }
        Exp::SizeOfType(_, ft) if !ft.contains_vla_placeholder_with(struct_defs) => {
            Some(StaticWideIntegerConstant::new(
                i128::try_from(ft.checked_byte_size_with(struct_defs)?).ok()?,
                true,
            ))
        }
        Exp::SizeOfType(_, _) => None,
        Exp::AlignOfType(ft) => Some(StaticWideIntegerConstant::new(
            i128::try_from(ft.alignment_with(struct_defs)).ok()?,
            true,
        )),
        Exp::Cast(target, _, inner) => {
            if !target.is_floating()
                && eval_static_integer_expr_ctype(inner, full_types).is_some_and(CType::is_floating)
                && !static_float_expr_uses_wide_integer(inner, full_types)
            {
                let value = eval_static_integer_constant_exp_with_context_and_values(
                    inner,
                    struct_defs,
                    full_types,
                    static_const_values,
                )?;
                if !value.is_double {
                    return None;
                }
                let float = f64::from_bits(value.value as u64);
                let integer = if target.is_signed() {
                    StaticWideIntegerConstant::new(float as i128, false)
                } else {
                    StaticWideIntegerConstant::new(float as u128 as i128, true)
                };
                return Some(cast_static_wide_integer(integer, *target));
            }
            let value = if let Exp::ArrayInit(elems) = inner.as_ref() {
                let [value] = elems.as_slice() else {
                    return None;
                };
                eval_static_wide_integer_constant_exp_with_context_and_values(
                    value,
                    struct_defs,
                    full_types,
                    static_const_values,
                    static_wide_const_values,
                )?
            } else {
                eval_static_wide_integer_constant_exp_with_context_and_values(
                    inner,
                    struct_defs,
                    full_types,
                    static_const_values,
                    static_wide_const_values,
                )?
            };
            if target.is_floating() {
                None
            } else {
                Some(cast_static_wide_integer(value, *target))
            }
        }
        Exp::Unary(op, inner) => {
            let promoted_type =
                eval_static_integer_expr_ctype(inner, full_types).map(CType::promote);
            let value = eval_static_wide_integer_constant_exp_with_context_and_values(
                inner,
                struct_defs,
                full_types,
                static_const_values,
                static_wide_const_values,
            )?;
            let result = match op {
                UnaryOp::Negate => {
                    if value.is_unsigned {
                        Some(StaticWideIntegerConstant::new(
                            (value.value as u128).wrapping_neg() as i128,
                            true,
                        ))
                    } else {
                        Some(StaticWideIntegerConstant::new(
                            value.value.wrapping_neg(),
                            false,
                        ))
                    }
                }
                UnaryOp::Complement => Some(StaticWideIntegerConstant::new(
                    !value.value,
                    value.is_unsigned,
                )),
                UnaryOp::LogicalNot => Some(StaticWideIntegerConstant::new(
                    value.is_zero() as i128,
                    false,
                )),
                _ => None,
            }?;
            Some(if matches!(op, UnaryOp::LogicalNot) {
                result
            } else if let Some(ctype) = promoted_type {
                cast_static_wide_integer(result, ctype)
            } else {
                result
            })
        }
        Exp::Binary(op, left_exp, right_exp) => {
            let op_type =
                eval_static_integer_binary_operand_ctype(op, left_exp, right_exp, full_types);
            let left = eval_static_wide_integer_constant_exp_with_context_and_values(
                left_exp,
                struct_defs,
                full_types,
                static_const_values,
                static_wide_const_values,
            )?;
            if (matches!(op, BinaryOp::LogicalAnd) && left.is_zero())
                || (matches!(op, BinaryOp::LogicalOr) && !left.is_zero())
            {
                return Some(StaticWideIntegerConstant::new(
                    (!left.is_zero()) as i128,
                    false,
                ));
            }
            let right = eval_static_wide_integer_constant_exp_with_context_and_values(
                right_exp,
                struct_defs,
                full_types,
                static_const_values,
                static_wide_const_values,
            )?;
            let unsigned = op_type.map_or(left.is_unsigned || right.is_unsigned, |ctype| {
                !ctype.is_signed()
            });
            let result_unsigned = unsigned && !static_binary_op_yields_int(op);
            if unsigned {
                let operand_type = op_type.unwrap_or(CType::UInt128);
                let l = cast_static_wide_integer(left, operand_type).value as u128;
                let r = cast_static_wide_integer(right, operand_type).value as u128;
                let value = match op {
                    BinaryOp::Add => l.wrapping_add(r),
                    BinaryOp::Sub => l.wrapping_sub(r),
                    BinaryOp::Mul => l.wrapping_mul(r),
                    BinaryOp::Div => l.checked_div(r)?,
                    BinaryOp::Mod => {
                        if r == 0 {
                            return None;
                        }
                        l % r
                    }
                    BinaryOp::BitwiseAnd => l & r,
                    BinaryOp::BitwiseNand => !(l & r),
                    BinaryOp::BitwiseOr => l | r,
                    BinaryOp::BitwiseXor => l ^ r,
                    BinaryOp::ShiftLeft => {
                        let amount = u32::try_from(right.value).ok()?;
                        l.checked_shl(amount)?
                    }
                    BinaryOp::ShiftRight => {
                        let amount = u32::try_from(right.value).ok()?;
                        l.checked_shr(amount)?
                    }
                    BinaryOp::LogicalAnd => (!left.is_zero() && !right.is_zero()) as u128,
                    BinaryOp::LogicalOr => (!left.is_zero() || !right.is_zero()) as u128,
                    BinaryOp::Equal => (l == r) as u128,
                    BinaryOp::NotEqual => (l != r) as u128,
                    BinaryOp::LessThan => (l < r) as u128,
                    BinaryOp::GreaterThan => (l > r) as u128,
                    BinaryOp::LessEqual => (l <= r) as u128,
                    BinaryOp::GreaterEqual => (l >= r) as u128,
                };
                let value = StaticWideIntegerConstant::new(value as i128, result_unsigned);
                return Some(if static_binary_op_yields_int(op) {
                    value
                } else {
                    cast_static_wide_integer(value, operand_type)
                });
            }
            let l = left.value;
            let r = right.value;
            let value = match op {
                BinaryOp::Add => l.wrapping_add(r),
                BinaryOp::Sub => l.wrapping_sub(r),
                BinaryOp::Mul => l.wrapping_mul(r),
                BinaryOp::Div => {
                    if r == 0 {
                        return None;
                    }
                    l.checked_div(r)?
                }
                BinaryOp::Mod => {
                    if r == 0 {
                        return None;
                    }
                    l.checked_rem(r)?
                }
                BinaryOp::BitwiseAnd => l & r,
                BinaryOp::BitwiseNand => !(l & r),
                BinaryOp::BitwiseOr => l | r,
                BinaryOp::BitwiseXor => l ^ r,
                BinaryOp::ShiftLeft => {
                    let amount = u32::try_from(r).ok()?;
                    l.checked_shl(amount)?
                }
                BinaryOp::ShiftRight => {
                    let amount = u32::try_from(r).ok()?;
                    l.checked_shr(amount)?
                }
                BinaryOp::LogicalAnd => (l != 0 && r != 0) as i128,
                BinaryOp::LogicalOr => (l != 0 || r != 0) as i128,
                BinaryOp::Equal => (l == r) as i128,
                BinaryOp::NotEqual => (l != r) as i128,
                BinaryOp::LessThan => (l < r) as i128,
                BinaryOp::GreaterThan => (l > r) as i128,
                BinaryOp::LessEqual => (l <= r) as i128,
                BinaryOp::GreaterEqual => (l >= r) as i128,
            };
            Some(StaticWideIntegerConstant::new(value, result_unsigned))
        }
        Exp::Conditional(cond, then_exp, else_exp) => {
            let cond = eval_static_wide_integer_constant_exp_with_context_and_values(
                cond,
                struct_defs,
                full_types,
                static_const_values,
                static_wide_const_values,
            )?;
            let selected = if !cond.is_zero() { then_exp } else { else_exp };
            let value = eval_static_wide_integer_constant_exp_with_context_and_values(
                selected,
                struct_defs,
                full_types,
                static_const_values,
                static_wide_const_values,
            )?;
            Some(match eval_static_integer_expr_ctype(exp, full_types) {
                Some(ctype) if !ctype.is_floating() && !ctype.is_pointer() => {
                    cast_static_wide_integer(value, ctype)
                }
                _ => value,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignof_rejects_values_that_do_not_fit_the_constant_type() {
        let mut struct_defs = IndexMap::new();
        struct_defs.insert(
            "HugeAlign".to_string(),
            StructDef {
                tag: "HugeAlign".to_string(),
                members: Vec::new(),
                size: 0,
                alignment: i64::MAX as usize + 1,
                is_union: false,
                anonymous: Vec::new(),
            },
        );
        let expression = Exp::AlignOfType(FullType::Struct("HugeAlign".to_string()));

        assert!(eval_static_integer_constant_exp_with_context(
            &expression,
            &struct_defs,
            &IndexMap::new(),
        )
        .is_none());
    }
}
