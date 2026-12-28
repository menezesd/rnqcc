use crate::types::*;
use indexmap::IndexMap;
use std::collections::HashMap;

const ARG_REGISTERS: [Reg; 6] = [Reg::DI, Reg::SI, Reg::DX, Reg::CX, Reg::R8, Reg::R9];
const ARG_SSE_REGISTERS: usize = 8;

// ============================================================
// Phase 1: TACKY → Assembly (with pseudo-registers)
// ============================================================

fn convert_val(val: &TackyVal) -> AsmOperand {
    match val {
        TackyVal::Constant(c) => AsmOperand::Imm(*c),
        TackyVal::Int128Constant(c) => AsmOperand::Imm(*c as i64),
        TackyVal::UInt128Constant(c) => AsmOperand::Imm(*c as i64),
        TackyVal::DoubleConstant(d) => {
            // Treat as integer bits when used in non-double context
            AsmOperand::Imm(d.to_bits() as i64)
        }
        TackyVal::Var(name) => AsmOperand::Pseudo(name.clone()),
    }
}

fn val_type(val: &TackyVal, types: &IndexMap<String, CType>) -> AsmType {
    match val {
        TackyVal::Constant(c) => {
            if *c > i32::MAX as i64 || *c < i32::MIN as i64 {
                AsmType::Quadword
            } else {
                AsmType::Longword
            }
        }
        TackyVal::Int128Constant(_) | TackyVal::UInt128Constant(_) => AsmType::Octword,
        TackyVal::DoubleConstant(_) => AsmType::Double,
        TackyVal::Var(name) => {
            let ct = types.get(name).copied().unwrap_or(CType::Int);
            ct.into()
        }
    }
}

fn promoted_cmp_operand(
    out: &mut Vec<AsmInstr>,
    val: &TackyVal,
    cmp_type: AsmType,
    scratch: Reg,
    types: &IndexMap<String, CType>,
) -> AsmOperand {
    if !matches!(cmp_type, AsmType::Longword | AsmType::Quadword) {
        return convert_val(val);
    }
    let TackyVal::Var(name) = val else {
        return convert_val(val);
    };
    let Some(ctype) = types.get(name).copied() else {
        return convert_val(val);
    };
    let src_t: AsmType = ctype.into();
    if !matches!(src_t, AsmType::Byte | AsmType::Word) {
        return convert_val(val);
    }
    let dst = AsmOperand::Reg(scratch);
    if ctype.is_signed() {
        out.push(AsmInstr::Movsx(
            src_t,
            cmp_type,
            convert_val(val),
            dst.clone(),
        ));
    } else {
        out.push(AsmInstr::MovZeroExtend(
            src_t,
            cmp_type,
            convert_val(val),
            dst.clone(),
        ));
    }
    dst
}

/// For doubles, we use unsigned condition codes (above/below) because
/// comisd sets CF/ZF like unsigned comparisons
fn is_comparison(op: &TackyBinaryOp, is_unsigned: bool) -> Option<CondCode> {
    match (op, is_unsigned) {
        (TackyBinaryOp::Equal, _) => Some(CondCode::E),
        (TackyBinaryOp::NotEqual, _) => Some(CondCode::NE),
        (TackyBinaryOp::LessThan, false) => Some(CondCode::L),
        (TackyBinaryOp::LessEqual, false) => Some(CondCode::LE),
        (TackyBinaryOp::GreaterThan, false) => Some(CondCode::G),
        (TackyBinaryOp::GreaterEqual, false) => Some(CondCode::GE),
        (TackyBinaryOp::LessThan, true) => Some(CondCode::B),
        (TackyBinaryOp::LessEqual, true) => Some(CondCode::BE),
        (TackyBinaryOp::GreaterThan, true) => Some(CondCode::A),
        (TackyBinaryOp::GreaterEqual, true) => Some(CondCode::AE),
        _ => None,
    }
}

fn emit_float_comparison_result(
    out: &mut Vec<AsmInstr>,
    op: &TackyBinaryOp,
    dst: AsmOperand,
    result_type: AsmType,
) {
    let cmp_cc = match op {
        TackyBinaryOp::Equal => CondCode::E,
        TackyBinaryOp::NotEqual => CondCode::NE,
        TackyBinaryOp::LessThan => CondCode::B,
        TackyBinaryOp::LessEqual => CondCode::BE,
        TackyBinaryOp::GreaterThan => CondCode::A,
        TackyBinaryOp::GreaterEqual => CondCode::AE,
        _ => unreachable!("not a floating comparison"),
    };
    out.push(AsmInstr::Mov(result_type, AsmOperand::Imm(0), dst.clone()));
    out.push(AsmInstr::SetCC(cmp_cc, dst.clone()));
    out.push(AsmInstr::SetCC(
        if matches!(op, TackyBinaryOp::NotEqual) {
            CondCode::P
        } else {
            CondCode::NP
        },
        AsmOperand::Reg(Reg::R10),
    ));
    out.push(AsmInstr::Binary(
        AsmType::Byte,
        if matches!(op, TackyBinaryOp::NotEqual) {
            AsmBinaryOp::Or
        } else {
            AsmBinaryOp::And
        },
        AsmOperand::Reg(Reg::R10),
        dst,
    ));
}

// Double constants need to be emitted as static data and referenced by label
fn double_const_label(static_doubles: &[(String, f64)]) -> String {
    format!("__double_const_{}", static_doubles.len())
}

fn float_const_label(static_floats: &[(String, f32)]) -> String {
    format!("__float_const_{}", static_floats.len())
}

/// 2^63: cvttsd2si cannot represent larger results.
const UNSIGNED_CONVERSION_LIMIT: f64 = 9_223_372_036_854_775_808.0;

/// Convert to an unsigned 64-bit integer. Values from 2^63 up are converted
/// after subtracting 2^63, which is exact, and the top bit is put back.
fn push_floating_to_u64(
    out: &mut Vec<AsmInstr>,
    ty: AsmType,
    src: AsmOperand,
    limit: String,
    dst: AsmOperand,
    (function_name, label_counter): (&str, &mut usize),
) {
    let convert = |src: AsmOperand, dst: AsmOperand| match ty {
        AsmType::Float => AsmInstr::Cvttss2si(AsmType::Quadword, src, dst),
        _ => AsmInstr::Cvttsd2si(AsmType::Quadword, src, dst),
    };
    let base = *label_counter;
    *label_counter += 1;
    let small = format!("floating_to_u64_small.{function_name}.{base}");
    let end = format!("floating_to_u64_end.{function_name}.{base}");
    let value = AsmOperand::Xmm(XmmReg::XMM14);
    let limit = AsmOperand::Data(limit);
    let result = AsmOperand::Reg(Reg::R10);
    out.push(AsmInstr::Mov(ty, src, value.clone()));
    out.push(AsmInstr::Cmp(ty, limit.clone(), value.clone()));
    // A NaN compares as below, too.
    out.push(AsmInstr::JmpCC(CondCode::B, small.clone()));
    out.push(AsmInstr::Binary(ty, AsmBinaryOp::Sub, limit, value.clone()));
    out.push(convert(value.clone(), result.clone()));
    out.push(AsmInstr::Mov(
        AsmType::Quadword,
        AsmOperand::Imm(i64::MIN),
        AsmOperand::Reg(Reg::R11),
    ));
    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::Xor,
        AsmOperand::Reg(Reg::R11),
        result.clone(),
    ));
    out.push(AsmInstr::Jmp(end.clone()));
    out.push(AsmInstr::Label(small));
    out.push(convert(value, result.clone()));
    out.push(AsmInstr::Label(end));
    out.push(AsmInstr::Mov(AsmType::Quadword, result, dst));
}

fn intern_double_const(static_doubles: &mut Vec<(String, f64)>, value: f64) -> String {
    let bits = value.to_bits();
    if let Some((label, _)) = static_doubles
        .iter()
        .find(|(_, existing)| existing.to_bits() == bits)
    {
        return label.clone();
    }
    let label = double_const_label(static_doubles);
    static_doubles.push((label.clone(), value));
    label
}

fn intern_float_const(static_floats: &mut Vec<(String, f32)>, value: f32) -> String {
    let bits = value.to_bits();
    if let Some((label, _)) = static_floats
        .iter()
        .find(|(_, existing)| existing.to_bits() == bits)
    {
        return label.clone();
    }
    let label = float_const_label(static_floats);
    static_floats.push((label.clone(), value));
    label
}

/// Convert a TackyVal for doubles, emitting a data label for double constants
fn convert_double_val(val: &TackyVal, static_doubles: &mut Vec<(String, f64)>) -> AsmOperand {
    match val {
        TackyVal::DoubleConstant(d) => {
            let label = intern_double_const(static_doubles, *d);
            AsmOperand::Data(label)
        }
        TackyVal::Constant(c) => AsmOperand::Imm(*c),
        TackyVal::Int128Constant(c) => AsmOperand::Imm(*c as i64),
        TackyVal::UInt128Constant(c) => AsmOperand::Imm(*c as i64),
        TackyVal::Var(name) => AsmOperand::Pseudo(name.clone()),
    }
}

fn convert_float_return_val(val: &TackyVal, static_floats: &mut Vec<(String, f32)>) -> AsmOperand {
    match val {
        TackyVal::DoubleConstant(d) => {
            AsmOperand::Data(intern_float_const(static_floats, *d as f32))
        }
        TackyVal::Constant(c) => AsmOperand::Data(intern_float_const(static_floats, *c as f32)),
        TackyVal::Var(name) => AsmOperand::Pseudo(name.clone()),
        TackyVal::Int128Constant(c) => {
            AsmOperand::Data(intern_float_const(static_floats, *c as f32))
        }
        TackyVal::UInt128Constant(c) => {
            AsmOperand::Data(intern_float_const(static_floats, *c as f32))
        }
    }
}

fn convert_double_return_val(
    val: &TackyVal,
    static_doubles: &mut Vec<(String, f64)>,
) -> AsmOperand {
    match val {
        TackyVal::DoubleConstant(d) => AsmOperand::Data(intern_double_const(static_doubles, *d)),
        TackyVal::Constant(c) => AsmOperand::Data(intern_double_const(static_doubles, *c as f64)),
        TackyVal::Var(name) => AsmOperand::Pseudo(name.clone()),
        TackyVal::Int128Constant(c) => {
            AsmOperand::Data(intern_double_const(static_doubles, *c as f64))
        }
        TackyVal::UInt128Constant(c) => {
            AsmOperand::Data(intern_double_const(static_doubles, *c as f64))
        }
    }
}

fn convert_floating_val(
    ty: AsmType,
    val: &TackyVal,
    static_doubles: &mut Vec<(String, f64)>,
    static_floats: &mut Vec<(String, f32)>,
) -> AsmOperand {
    if ty == AsmType::Float {
        convert_float_return_val(val, static_floats)
    } else {
        convert_double_val(val, static_doubles)
    }
}

fn is_positive_float_zero_return(t: AsmType, val: &TackyVal) -> bool {
    match (t, val) {
        (_, TackyVal::Constant(0))
        | (_, TackyVal::Int128Constant(0))
        | (_, TackyVal::UInt128Constant(0)) => true,
        (AsmType::Float, TackyVal::DoubleConstant(d)) => (*d as f32).to_bits() == 0,
        (AsmType::Double, TackyVal::DoubleConstant(d)) => d.to_bits() == 0,
        _ => false,
    }
}

fn x87_load_val(
    out: &mut Vec<AsmInstr>,
    val: &TackyVal,
    types: &IndexMap<String, CType>,
    static_doubles: &mut Vec<(String, f64)>,
) {
    let ty = val_type(val, types);
    match val {
        TackyVal::DoubleConstant(_) => {
            out.push(AsmInstr::X87Load(
                AsmType::Double,
                convert_double_val(val, static_doubles),
            ));
        }
        _ if matches!(ty, AsmType::Float | AsmType::Double | AsmType::LongDouble) => {
            out.push(AsmInstr::X87Load(ty, convert_val(val)));
        }
        _ => {
            out.push(AsmInstr::X87Load(ty, convert_val(val)));
        }
    }
}

fn x87_copy_to_long_double(
    out: &mut Vec<AsmInstr>,
    src: &TackyVal,
    dst: &TackyVal,
    types: &IndexMap<String, CType>,
    static_doubles: &mut Vec<(String, f64)>,
    label_counter: &mut usize,
    function_name: &str,
) {
    let src_t = val_type(src, types);
    if is_unsigned_val(src, types) {
        if matches!(src_t, AsmType::Byte | AsmType::Word | AsmType::Longword) {
            out.push(AsmInstr::MovZeroExtend(
                src_t,
                AsmType::Quadword,
                convert_val(src),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::X87Load(
                AsmType::Quadword,
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::X87Store(convert_val(dst)));
            return;
        }
        if src_t == AsmType::Quadword {
            let base = *label_counter;
            *label_counter += 1;
            let ok_label = format!("uint_to_long_double_ok.{}.{}", function_name, base);
            let end_label = format!("uint_to_long_double_end.{}.{}", function_name, base);
            out.push(AsmInstr::Cmp(
                AsmType::Quadword,
                AsmOperand::Imm(0),
                convert_val(src),
            ));
            out.push(AsmInstr::JmpCC(CondCode::GE, ok_label.clone()));
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                convert_val(src),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Sal,
                AsmOperand::Imm(1),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Shr,
                AsmOperand::Imm(1),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::X87Load(
                AsmType::Quadword,
                AsmOperand::Reg(Reg::R10),
            ));
            let bias = intern_double_const(static_doubles, 9223372036854775808.0);
            out.push(AsmInstr::X87Load(AsmType::Double, AsmOperand::Data(bias)));
            out.push(AsmInstr::X87Binary(AsmX87BinaryOp::Add));
            out.push(AsmInstr::X87Store(convert_val(dst)));
            out.push(AsmInstr::Jmp(end_label.clone()));
            out.push(AsmInstr::Label(ok_label));
            out.push(AsmInstr::X87Load(src_t, convert_val(src)));
            out.push(AsmInstr::X87Store(convert_val(dst)));
            out.push(AsmInstr::Label(end_label));
            return;
        }
    }
    x87_load_val(out, src, types, static_doubles);
    out.push(AsmInstr::X87Store(convert_val(dst)));
}

fn low64_operand(op: AsmOperand) -> Result<AsmOperand, String> {
    match op {
        AsmOperand::Pseudo(name) => Ok(AsmOperand::PseudoMem(name, 0)),
        AsmOperand::PseudoMem(name, offset) => Ok(AsmOperand::PseudoMem(name, offset)),
        AsmOperand::Reg(reg) => Ok(AsmOperand::Reg(reg)),
        AsmOperand::Imm(value) => Ok(AsmOperand::Imm(value)),
        other => Err(format!(
            "x86-64 backend cannot address low half of {:?}",
            other
        )),
    }
}

fn high64_operand(op: AsmOperand) -> Result<AsmOperand, String> {
    match op {
        AsmOperand::Pseudo(name) => Ok(AsmOperand::PseudoMem(name, 8)),
        AsmOperand::PseudoMem(name, offset) => offset
            .checked_add(8)
            .map(|offset| AsmOperand::PseudoMem(name, offset))
            .ok_or_else(|| "x86-64 high 128-bit operand offset overflow".to_string()),
        AsmOperand::Reg(Reg::AX) => Ok(AsmOperand::Reg(Reg::DX)),
        AsmOperand::Reg(reg) => Err(format!(
            "x86-64 backend cannot address high half of 128-bit register {:?}",
            reg
        )),
        AsmOperand::Imm(_) => {
            Err("x86-64 backend cannot address high half of immediate".to_string())
        }
        other => Err(format!(
            "x86-64 backend cannot address high half of {:?}",
            other
        )),
    }
}

fn i128_part_operands(val: &TackyVal) -> Result<(AsmOperand, AsmOperand), String> {
    match val {
        TackyVal::Constant(value) => Ok((
            AsmOperand::Imm(*value),
            AsmOperand::Imm(if *value < 0 { -1 } else { 0 }),
        )),
        TackyVal::Int128Constant(value) => {
            let (low, high) = crate::backend::common::i128_parts_signed(*value);
            Ok((AsmOperand::Imm(low), AsmOperand::Imm(high)))
        }
        TackyVal::UInt128Constant(value) => {
            let (low, high) = crate::backend::common::i128_parts_unsigned(*value);
            Ok((AsmOperand::Imm(low), AsmOperand::Imm(high)))
        }
        _ => {
            let op = convert_val(val);
            Ok((low64_operand(op.clone())?, high64_operand(op)?))
        }
    }
}

fn emit_i128_copy(out: &mut Vec<AsmInstr>, src: &TackyVal, dst: &TackyVal) -> Result<(), String> {
    let (src_low, src_high) = i128_part_operands(src)?;
    let dst_op = convert_val(dst);
    emit_i128_parts_to_operands(
        out,
        src_low,
        src_high,
        low64_operand(dst_op.clone())?,
        high64_operand(dst_op)?,
    );
    Ok(())
}

fn emit_i128_zero(out: &mut Vec<AsmInstr>, dst: &TackyVal) -> Result<(), String> {
    let dst_op = convert_val(dst);
    emit_i128_parts_to_operands(
        out,
        AsmOperand::Imm(0),
        AsmOperand::Imm(0),
        low64_operand(dst_op.clone())?,
        high64_operand(dst_op)?,
    );
    Ok(())
}

fn emit_i128_signed_power_of_two_division_bias(
    out: &mut Vec<AsmInstr>,
    dst: &TackyVal,
    amount: i64,
) -> Result<(), String> {
    debug_assert!((1..127).contains(&amount));

    let dst_op = convert_val(dst);
    let dst_low = low64_operand(dst_op.clone())?;
    let dst_high = high64_operand(dst_op)?;
    out.push(AsmInstr::Mov(
        AsmType::Quadword,
        dst_high.clone(),
        AsmOperand::Reg(Reg::R10),
    ));
    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::Sar,
        AsmOperand::Imm(63),
        AsmOperand::Reg(Reg::R10),
    ));
    match amount {
        1..=31 => {
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::And,
                AsmOperand::Imm(((1u64 << amount) - 1) as i64),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::AddSetFlags,
                AsmOperand::Reg(Reg::R10),
                dst_low,
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Adc,
                AsmOperand::Imm(0),
                dst_high,
            ));
        }
        32..=63 => {
            // A wide immediate `and` is legalized through R10, which holds
            // the sign mask. Materialize the mask in R11 instead.
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Imm(((1u64 << amount) - 1) as i64),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::And,
                AsmOperand::Reg(Reg::R10),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::AddSetFlags,
                AsmOperand::Reg(Reg::R11),
                dst_low,
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Adc,
                AsmOperand::Imm(0),
                dst_high,
            ));
        }
        64 => {
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::AddSetFlags,
                AsmOperand::Reg(Reg::R10),
                dst_low,
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Adc,
                AsmOperand::Imm(0),
                dst_high,
            ));
        }
        65..=126 => {
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Imm(((1u64 << (amount - 64)) - 1) as i64),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::And,
                AsmOperand::Reg(Reg::R10),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::AddSetFlags,
                AsmOperand::Reg(Reg::R10),
                dst_low,
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Adc,
                AsmOperand::Reg(Reg::R11),
                dst_high,
            ));
        }
        _ => unreachable!("signed 128-bit power-of-two division shift is in range"),
    }
    Ok(())
}

fn emit_i128_negate(out: &mut Vec<AsmInstr>, dst: &TackyVal) -> Result<(), String> {
    let dst_op = convert_val(dst);
    let dst_low = low64_operand(dst_op.clone())?;
    let dst_high = high64_operand(dst_op)?;
    out.push(AsmInstr::Unary(
        AsmType::Quadword,
        AsmUnaryOp::Not,
        dst_low.clone(),
    ));
    out.push(AsmInstr::Unary(
        AsmType::Quadword,
        AsmUnaryOp::Not,
        dst_high.clone(),
    ));
    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::AddSetFlags,
        AsmOperand::Imm(1),
        dst_low,
    ));
    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::Adc,
        AsmOperand::Imm(0),
        dst_high,
    ));
    Ok(())
}

fn emit_i128_not(out: &mut Vec<AsmInstr>, dst: &TackyVal) -> Result<(), String> {
    let dst_op = convert_val(dst);
    out.push(AsmInstr::Unary(
        AsmType::Quadword,
        AsmUnaryOp::Not,
        low64_operand(dst_op.clone())?,
    ));
    out.push(AsmInstr::Unary(
        AsmType::Quadword,
        AsmUnaryOp::Not,
        high64_operand(dst_op)?,
    ));
    Ok(())
}

fn emit_i128_zero_cmp(out: &mut Vec<AsmInstr>, value: &TackyVal) -> Result<(), String> {
    let (low, high) = i128_part_operands(value)?;
    out.push(AsmInstr::Mov(
        AsmType::Quadword,
        low,
        AsmOperand::Reg(Reg::R10),
    ));
    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::Or,
        high,
        AsmOperand::Reg(Reg::R10),
    ));
    out.push(AsmInstr::Cmp(
        AsmType::Quadword,
        AsmOperand::Imm(0),
        AsmOperand::Reg(Reg::R10),
    ));
    Ok(())
}

fn is_i128_constant(value: &TackyVal) -> bool {
    matches!(
        value,
        TackyVal::Int128Constant(_) | TackyVal::UInt128Constant(_)
    )
}

fn i128_constant_is_zero(value: &TackyVal) -> bool {
    matches!(
        value,
        TackyVal::Constant(0) | TackyVal::Int128Constant(0) | TackyVal::UInt128Constant(0)
    )
}

fn i128_constant_is_one(value: &TackyVal) -> bool {
    matches!(
        value,
        TackyVal::Constant(1) | TackyVal::Int128Constant(1) | TackyVal::UInt128Constant(1)
    )
}

fn i128_constant_is_all_ones(value: &TackyVal) -> bool {
    matches!(
        value,
        TackyVal::Constant(-1)
            | TackyVal::Int128Constant(-1)
            | TackyVal::UInt128Constant(u128::MAX)
    )
}

fn i128_constant_power_of_two_shift(value: &TackyVal) -> Option<i64> {
    let value = match value {
        TackyVal::Constant(value) if *value > 1 => *value as u128,
        TackyVal::Int128Constant(value) if *value > 1 => *value as u128,
        TackyVal::UInt128Constant(value) if *value > 1 => *value,
        _ => return None,
    };
    value
        .is_power_of_two()
        .then_some(i64::from(value.trailing_zeros()))
}

fn i128_constant_negative_power_of_two_shift(value: &TackyVal) -> Option<i64> {
    let value = match value {
        TackyVal::Constant(value) if *value < -1 => value.unsigned_abs() as u128,
        TackyVal::Int128Constant(value) if *value < -1 => value.unsigned_abs(),
        _ => return None,
    };
    value
        .is_power_of_two()
        .then_some(i64::from(value.trailing_zeros()))
}

fn i128_signed_power_of_two_divisor(value: &TackyVal) -> Option<(i64, bool)> {
    i128_constant_power_of_two_shift(value)
        .map(|amount| (amount, false))
        .or_else(|| i128_constant_negative_power_of_two_shift(value).map(|amount| (amount, true)))
}

fn scalar_signed_power_of_two_divisor(value: i64, width: u32) -> Option<(u32, bool)> {
    let negate_result = value < -1;
    let magnitude = if negate_result {
        value.unsigned_abs()
    } else {
        value as u64
    };
    if magnitude > 1 && magnitude.is_power_of_two() {
        let amount = magnitude.trailing_zeros();
        if amount < width - 1 {
            return Some((amount, negate_result));
        }
    }
    None
}

// Computes floor-toward-zero division by 2^amount via a rounding bias:
// dst_op = (dst_op + ((dst_op >> (width-1)) >>> (width-amount))) >> amount.
// The bias comes from a shift because a wide mask would need a register too.
// dst_op must already hold the dividend; the biased quotient replaces it.
fn push_signed_pow2_biased_quotient(
    out: &mut Vec<AsmInstr>,
    t: AsmType,
    dst_op: &AsmOperand,
    width: u32,
    amount: u32,
) {
    out.push(AsmInstr::Mov(t, dst_op.clone(), AsmOperand::Reg(Reg::R10)));
    out.push(AsmInstr::Binary(
        t,
        AsmBinaryOp::Sar,
        AsmOperand::Imm(i64::from(width - 1)),
        AsmOperand::Reg(Reg::R10),
    ));
    out.push(AsmInstr::Binary(
        t,
        AsmBinaryOp::Shr,
        AsmOperand::Imm(i64::from(width - amount)),
        AsmOperand::Reg(Reg::R10),
    ));
    out.push(AsmInstr::Binary(
        t,
        AsmBinaryOp::Add,
        AsmOperand::Reg(Reg::R10),
        dst_op.clone(),
    ));
    out.push(AsmInstr::Binary(
        t,
        AsmBinaryOp::Sar,
        AsmOperand::Imm(i64::from(amount)),
        dst_op.clone(),
    ));
}

fn emit_i128_parts_to_operands(
    out: &mut Vec<AsmInstr>,
    low: AsmOperand,
    high: AsmOperand,
    dst_low: AsmOperand,
    dst_high: AsmOperand,
) {
    if low != dst_low {
        out.push(AsmInstr::Mov(AsmType::Quadword, low, dst_low));
    }
    if high != dst_high {
        out.push(AsmInstr::Mov(AsmType::Quadword, high, dst_high));
    }
}

fn clamp_floating_to_signed_int_overflow(
    out: &mut Vec<AsmInstr>,
    src_ty: AsmType,
    src: &TackyVal,
    dst: &TackyVal,
    static_doubles: &mut Vec<(String, f64)>,
    label_counter: &mut usize,
    function_name: &str,
) {
    let base = *label_counter;
    *label_counter += 1;
    let end_label = format!("float_to_int_ok.{}.{}", function_name, base);
    let src_op = if src_ty == AsmType::Float {
        let tmp = AsmOperand::Xmm(XmmReg::XMM14);
        out.push(AsmInstr::Cvtss2sd(convert_val(src), tmp.clone()));
        tmp
    } else {
        convert_double_val(src, static_doubles)
    };
    let max_label = intern_double_const(static_doubles, 2147483648.0);
    out.push(AsmInstr::Cmp(
        AsmType::Double,
        AsmOperand::Data(max_label),
        src_op,
    ));
    out.push(AsmInstr::JmpCC(CondCode::B, end_label.clone()));
    out.push(AsmInstr::Mov(
        AsmType::Longword,
        AsmOperand::Imm(i32::MAX as i64),
        convert_val(dst),
    ));
    out.push(AsmInstr::Label(end_label));
}

fn is_unsigned_val(val: &TackyVal, types: &IndexMap<String, CType>) -> bool {
    match val {
        TackyVal::UInt128Constant(_) => true,
        TackyVal::Int128Constant(_) | TackyVal::Constant(_) | TackyVal::DoubleConstant(_) => false,
        TackyVal::Var(name) => types
            .get(name)
            .is_some_and(|ctype| ctype != &CType::Double && !ctype.is_signed()),
    }
}

struct LabelContext<'a> {
    function_name: &'a str,
    counter: &'a mut usize,
}

fn emit_i128_variable_shift(
    out: &mut Vec<AsmInstr>,
    labels: &mut LabelContext<'_>,
    op: &TackyBinaryOp,
    left: &TackyVal,
    right: &TackyVal,
    dst: &TackyVal,
    types: &IndexMap<String, CType>,
) -> Result<(), String> {
    let (left_low, left_high) = i128_part_operands(left)?;
    let dst_op = convert_val(dst);
    let right_ty = val_type(right, types);
    let amount_src = if right_ty == AsmType::Octword {
        low64_operand(convert_val(right))?
    } else {
        convert_val(right)
    };
    let id = *labels.counter;
    *labels.counter += 1;
    let loop_label = format!("i128_shift_loop.{}.{}", labels.function_name, id);
    let end_label = format!("i128_shift_end.{}.{}", labels.function_name, id);

    out.push(AsmInstr::Mov(
        AsmType::Quadword,
        left_low,
        AsmOperand::Reg(Reg::R10),
    ));
    out.push(AsmInstr::Mov(
        AsmType::Quadword,
        left_high,
        AsmOperand::Reg(Reg::R11),
    ));
    out.push(AsmInstr::Mov(
        AsmType::Longword,
        amount_src,
        AsmOperand::Reg(Reg::CX),
    ));
    out.push(AsmInstr::Label(loop_label.clone()));
    out.push(AsmInstr::Cmp(
        AsmType::Quadword,
        AsmOperand::Imm(0),
        AsmOperand::Reg(Reg::CX),
    ));
    out.push(AsmInstr::JmpCC(CondCode::E, end_label.clone()));

    match op {
        TackyBinaryOp::ShiftLeft => {
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Reg(Reg::R10),
                AsmOperand::Reg(Reg::R9),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Shr,
                AsmOperand::Imm(63),
                AsmOperand::Reg(Reg::R9),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Sal,
                AsmOperand::Imm(1),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Sal,
                AsmOperand::Imm(1),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Or,
                AsmOperand::Reg(Reg::R9),
                AsmOperand::Reg(Reg::R11),
            ));
        }
        TackyBinaryOp::ShiftRight => {
            let high_shift = if is_unsigned_val(left, types) {
                AsmBinaryOp::Shr
            } else {
                AsmBinaryOp::Sar
            };
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Reg(Reg::R11),
                AsmOperand::Reg(Reg::R9),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Sal,
                AsmOperand::Imm(63),
                AsmOperand::Reg(Reg::R9),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Shr,
                AsmOperand::Imm(1),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                high_shift,
                AsmOperand::Imm(1),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Binary(
                AsmType::Quadword,
                AsmBinaryOp::Or,
                AsmOperand::Reg(Reg::R9),
                AsmOperand::Reg(Reg::R10),
            ));
        }
        _ => return Err("internal error: expected i128 shift op".to_string()),
    }

    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::Sub,
        AsmOperand::Imm(1),
        AsmOperand::Reg(Reg::CX),
    ));
    out.push(AsmInstr::Jmp(loop_label));
    out.push(AsmInstr::Label(end_label));
    emit_i128_parts_to_operands(
        out,
        AsmOperand::Reg(Reg::R10),
        AsmOperand::Reg(Reg::R11),
        low64_operand(dst_op.clone())?,
        high64_operand(dst_op)?,
    );
    Ok(())
}

fn i128_constant_shift_amount(val: &TackyVal) -> Option<i64> {
    match val {
        TackyVal::Constant(value) => Some(*value),
        TackyVal::Int128Constant(value) => i64::try_from(*value).ok(),
        TackyVal::UInt128Constant(value) => i64::try_from(*value).ok(),
        TackyVal::DoubleConstant(_) | TackyVal::Var(_) => None,
    }
}

fn emit_i128_load(
    out: &mut Vec<AsmInstr>,
    src_ptr: &TackyVal,
    dst: &TackyVal,
) -> Result<(), String> {
    let dst_op = convert_val(dst);
    let src_ptr_op = convert_val(src_ptr);
    out.push(AsmInstr::Mov(
        AsmType::Quadword,
        src_ptr_op.clone(),
        AsmOperand::Reg(Reg::R11),
    ));
    out.push(AsmInstr::LoadIndirect(
        AsmType::Quadword,
        Reg::R11,
        low64_operand(dst_op.clone())?,
    ));
    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::Add,
        AsmOperand::Imm(8),
        AsmOperand::Reg(Reg::R11),
    ));
    out.push(AsmInstr::LoadIndirect(
        AsmType::Quadword,
        Reg::R11,
        high64_operand(dst_op)?,
    ));
    Ok(())
}

fn emit_i128_store(
    out: &mut Vec<AsmInstr>,
    src: &TackyVal,
    dst_ptr: &TackyVal,
) -> Result<(), String> {
    let (src_low, src_high) = i128_part_operands(src)?;
    let dst_ptr_op = convert_val(dst_ptr);
    out.push(AsmInstr::Mov(
        AsmType::Quadword,
        dst_ptr_op,
        AsmOperand::Reg(Reg::R11),
    ));
    out.push(AsmInstr::StoreIndirect(
        AsmType::Quadword,
        src_low,
        Reg::R11,
    ));
    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::Add,
        AsmOperand::Imm(8),
        AsmOperand::Reg(Reg::R11),
    ));
    out.push(AsmInstr::StoreIndirect(
        AsmType::Quadword,
        src_high,
        Reg::R11,
    ));
    Ok(())
}

fn get_struct_def<'a>(
    name: &str,
    var_struct_tags: &HashMap<String, String>,
    struct_defs: &'a IndexMap<String, StructDef>,
) -> Option<&'a StructDef> {
    var_struct_tags
        .get(name)
        .and_then(|tag| struct_defs.get(tag))
}

fn get_struct_classes(
    name: &str,
    var_struct_tags: &HashMap<String, String>,
    struct_defs: &IndexMap<String, StructDef>,
) -> Option<Vec<ParamClass>> {
    if let Some(tag) = var_struct_tags.get(name) {
        if let Some(def) = struct_defs.get(tag) {
            return Some(def.classify_with(struct_defs));
        }
    }
    None
}

#[derive(Clone, Copy)]
struct StackArgLayout {
    align: usize,
    size: usize,
}

impl StackArgLayout {
    fn for_scalar(t: AsmType) -> Self {
        match t {
            AsmType::LongDouble | AsmType::Octword => Self {
                align: 16,
                size: 16,
            },
            _ => Self { align: 8, size: 8 },
        }
    }

    fn for_memory_block(size: usize, align: usize) -> Result<Self, String> {
        let size = size
            .checked_add(7)
            .map(|rounded| rounded / 8 * 8)
            .ok_or_else(|| "x86-64 memory argument size overflow".to_string())?;
        Ok(Self {
            align: align.clamp(1, 16),
            size,
        })
    }

    fn place_at(self, offset: usize) -> Result<usize, String> {
        let remainder = offset % self.align;
        if remainder == 0 {
            Ok(offset)
        } else {
            offset
                .checked_add(self.align - remainder)
                .ok_or_else(|| "x86-64 stack argument offset overflow".to_string())
        }
    }
}

/// The variable `val` names, if it is a `_Complex long double` that a function
/// returns. Other 32-byte objects are returned in memory. SysV returns
/// one with its real part in `%st(0)` and its imaginary part in `%st(1)`.
fn x87_pair<'a>(
    val: &'a TackyVal,
    types: &IndexMap<String, CType>,
    array_sizes: &IndexMap<String, usize>,
) -> Option<&'a String> {
    let TackyVal::Var(name) = val else {
        return None;
    };
    (types.get(name) == Some(&CType::UInt128) && array_sizes.get(name) == Some(&32)).then_some(name)
}

// The x86 emitter uses movsd for an eight-byte raw XMM move and
// movups for a sixteen-byte one. No floating-point conversion is involved.
fn vector_move(size: usize) -> AsmType {
    if size == 16 {
        AsmType::LongDouble
    } else {
        AsmType::Double
    }
}
fn vector_size(v: &TackyVal, vectors: &IndexMap<String, usize>) -> Option<usize> {
    match v {
        TackyVal::Var(name) => vectors.get(name).copied(),
        _ => None,
    }
}

struct InstructionContext<'a> {
    function_name: &'a str,
    return_type: CType,
    types: &'a IndexMap<String, CType>,
    out: &'a mut Vec<AsmInstr>,
    static_doubles: &'a mut Vec<(String, f64)>,
    static_floats: &'a mut Vec<(String, f32)>,
    label_counter: &'a mut usize,
    vectors: &'a IndexMap<String, usize>,
    array_sizes: &'a IndexMap<String, usize>,
    var_struct_tags: &'a HashMap<String, String>,
    struct_defs: &'a IndexMap<String, StructDef>,
    local_function_names: &'a std::collections::HashSet<String>,
}

/// Caller-saved registers given to inline asm operands.
const X86_INLINE_ASM_GP_POOL: [Reg; 13] = [
    Reg::SI,
    Reg::DI,
    Reg::R8,
    Reg::R9,
    Reg::CX,
    Reg::DX,
    Reg::AX,
    Reg::R10,
    Reg::R11,
    // Call-containing asm may clobber all caller-saved registers.
    // Explicit moves make these visible to the prologue save pass.
    Reg::R12,
    Reg::R13,
    Reg::R14,
    Reg::R15,
];
const X86_INLINE_ASM_FP_POOL: [XmmReg; 14] = [
    XmmReg::XMM0,
    XmmReg::XMM1,
    XmmReg::XMM2,
    XmmReg::XMM3,
    XmmReg::XMM4,
    XmmReg::XMM5,
    XmmReg::XMM6,
    XmmReg::XMM7,
    XmmReg::XMM8,
    XmmReg::XMM9,
    XmmReg::XMM10,
    XmmReg::XMM11,
    XmmReg::XMM12,
    XmmReg::XMM13,
];

fn x86_inline_asm_clobber(name: &str) -> Result<crate::backend::common::ClobberedRegister, String> {
    use crate::backend::common::ClobberedRegister;
    let lower = name.to_ascii_lowercase();
    let gp = |reg| Ok(ClobberedRegister::Gp(reg));
    match lower.as_str() {
        "rax" | "eax" | "ax" | "al" | "ah" => gp(Reg::AX),
        "rcx" | "ecx" | "cx" | "cl" | "ch" => gp(Reg::CX),
        "rdx" | "edx" | "dx" | "dl" | "dh" => gp(Reg::DX),
        "rsi" | "esi" | "si" | "sil" => gp(Reg::SI),
        "rdi" | "edi" | "di" | "dil" => gp(Reg::DI),
        "rbx" | "ebx" | "bx" | "bl" | "bh" => Ok(ClobberedRegister::Saved("rbx".to_string())),
        "rbp" | "ebp" | "bp" => Ok(ClobberedRegister::Saved("rbp".to_string())),
        "rsp" | "esp" | "sp" | "st" | "fpcr" | "mxcsr" => Ok(ClobberedRegister::Ignore),
        _ => {
            let digits = lower.trim_start_matches('r');
            let digits = digits.trim_end_matches(['d', 'w', 'b']);
            if lower.starts_with('r') {
                if let Ok(number) = digits.parse::<u32>() {
                    return match number {
                        8 => gp(Reg::R8),
                        9 => gp(Reg::R9),
                        10 => gp(Reg::R10),
                        11 => gp(Reg::R11),
                        12..=15 => Ok(ClobberedRegister::Saved(format!("r{number}"))),
                        _ => Err(format!(
                            "unknown register '{name}' in inline asm clobber list"
                        )),
                    };
                }
            }
            for prefix in ["xmm", "ymm", "zmm"] {
                if let Some(number) = lower.strip_prefix(prefix) {
                    if let Ok(number) = number.parse::<usize>() {
                        return Ok(X86_INLINE_ASM_FP_POOL
                            .get(number)
                            .map(|reg| ClobberedRegister::Xmm(*reg))
                            .unwrap_or(ClobberedRegister::Ignore));
                    }
                }
            }
            if lower.starts_with("st(") {
                return Ok(ClobberedRegister::Ignore);
            }
            Err(format!(
                "unknown register '{name}' in inline asm clobber list"
            ))
        }
    }
}

fn pseudo_mem_offset(offset: i64, extra: i64) -> Result<i32, String> {
    offset
        .checked_add(extra)
        .and_then(|value| i32::try_from(value).ok())
        .ok_or_else(|| "x86-64 pseudo-memory offset overflow".to_string())
}

/// Whole vector registers are copied bit for bit, unlike the `long double`
/// values they share a machine type with.
fn convert_vector_move(
    instr: &TackyInstr,
    types: &IndexMap<String, CType>,
    out: &mut Vec<AsmInstr>,
) -> Result<bool, String> {
    let vector = |val: &TackyVal| match val {
        TackyVal::Var(name) => types
            .get(name)
            .copied()
            .filter(|ty| matches!(ty, CType::Vector128 | CType::Vector256))
            .map(AsmType::from),
        _ => None,
    };
    let address = |ptr: &TackyVal| {
        AsmInstr::Mov(
            AsmType::Quadword,
            convert_val(ptr),
            AsmOperand::Reg(Reg::R11),
        )
    };
    match instr {
        TackyInstr::Copy { src, dst } => {
            let Some(ty) = vector(dst) else {
                return Ok(false);
            };
            out.push(AsmInstr::Mov(ty, convert_val(src), convert_val(dst)));
        }
        TackyInstr::Load { src_ptr, dst, .. } => {
            let Some(ty) = vector(dst) else {
                return Ok(false);
            };
            out.push(address(src_ptr));
            out.push(AsmInstr::LoadIndirect(ty, Reg::R11, convert_val(dst)));
        }
        TackyInstr::Store { src, dst_ptr, .. } => {
            let Some(ty) = vector(src) else {
                return Ok(false);
            };
            out.push(address(dst_ptr));
            out.push(AsmInstr::StoreIndirect(ty, convert_val(src), Reg::R11));
        }
        TackyInstr::CopyToOffset {
            src,
            dst_name,
            offset,
        } => {
            let Some(ty) = vector(src) else {
                return Ok(false);
            };
            let place = AsmOperand::PseudoMem(dst_name.clone(), pseudo_mem_offset(*offset, 0)?);
            out.push(AsmInstr::Mov(ty, convert_val(src), place));
        }
        TackyInstr::CopyFromOffset {
            src_name,
            offset,
            dst,
        } => {
            let Some(ty) = vector(dst) else {
                return Ok(false);
            };
            let place = AsmOperand::PseudoMem(src_name.clone(), pseudo_mem_offset(*offset, 0)?);
            out.push(AsmInstr::Mov(ty, place, convert_val(dst)));
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn convert_instruction(instr: &TackyInstr, ctx: &mut InstructionContext<'_>) -> Result<(), String> {
    let function_name = ctx.function_name;
    let types = ctx.types;
    let out = &mut *ctx.out;
    let static_doubles = &mut *ctx.static_doubles;
    let static_floats = &mut *ctx.static_floats;
    let label_counter = &mut *ctx.label_counter;
    let var_struct_tags = ctx.var_struct_tags;
    let struct_defs = ctx.struct_defs;
    let local_function_names = ctx.local_function_names;
    if convert_vector_move(instr, types, out)? {
        return Ok(());
    }
    match instr {
        TackyInstr::Vector(vector) => {
            crate::backend::common::VectorInstr::lower(
                vector,
                &mut |val| {
                    Ok(match val {
                        TackyVal::DoubleConstant(_) => convert_double_val(val, static_doubles),
                        _ => convert_val(val),
                    })
                },
                &mut |val| Ok(val_type(val, types)),
                XmmReg::XMM15,
                out,
            )?;
        }
        TackyInstr::SourceLine(pos) => out.push(AsmInstr::SourceLine(*pos)),
        TackyInstr::Nop => { /* skip */ }
        TackyInstr::Unreachable => {
            out.push(AsmInstr::Unreachable);
        }
        TackyInstr::AtomicFence => {
            out.push(AsmInstr::AtomicFence);
        }
        TackyInstr::InlineAsm(asm) => {
            let target = crate::backend::common::InlineAsmTarget {
                gp_pool: &X86_INLINE_ASM_GP_POOL,
                fp_pool: &X86_INLINE_ASM_FP_POOL,
                is_x86: true,
                clobber: &x86_inline_asm_clobber,
            };
            crate::backend::common::lower_inline_asm(
                asm,
                &target,
                &mut |val| Ok(convert_val(val)),
                &mut |val| Ok(val_type(val, types)),
                out,
            )?;
        }
        TackyInstr::AtomicFetch {
            op,
            ptr,
            arg,
            return_old,
            dst,
        } => {
            let t = val_type(dst, types);
            if matches!(t, AsmType::Float | AsmType::Double) {
                return Err("x86-64 backend cannot atomic-fetch floating values".to_string());
            }
            let asm_op = match op {
                TackyBinaryOp::Add => AsmBinaryOp::Add,
                TackyBinaryOp::Sub => AsmBinaryOp::Sub,
                TackyBinaryOp::BitwiseAnd => AsmBinaryOp::And,
                TackyBinaryOp::BitwiseNand => AsmBinaryOp::Nand,
                TackyBinaryOp::BitwiseOr => AsmBinaryOp::Or,
                TackyBinaryOp::BitwiseXor => AsmBinaryOp::Xor,
                _ => return Err(format!("unsupported x86-64 atomic fetch op: {:?}", op)),
            };
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                convert_val(ptr),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Mov(
                t,
                convert_val(arg),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::AtomicRmw(
                t,
                asm_op,
                *return_old,
                convert_val(dst),
            ));
        }
        TackyInstr::AtomicExchange { ptr, value, dst } => {
            let t = val_type(dst, types);
            if matches!(t, AsmType::Float | AsmType::Double) {
                return Err("x86-64 backend cannot atomic-exchange floating values".to_string());
            }
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                convert_val(ptr),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Mov(
                t,
                convert_val(value),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::AtomicExchange(t, convert_val(dst)));
        }
        TackyInstr::AtomicCompareExchange {
            ptr,
            expected,
            desired,
            dst,
        } => {
            let desired_ty = val_type(desired, types);
            if matches!(desired_ty, AsmType::Float | AsmType::Double) {
                return Err(
                    "x86-64 backend cannot atomic-compare-exchange floating values".to_string(),
                );
            }
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                convert_val(ptr),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                convert_val(expected),
                AsmOperand::Reg(Reg::R12),
            ));
            out.push(AsmInstr::Mov(
                desired_ty,
                convert_val(desired),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::AtomicCompareExchange(
                desired_ty,
                convert_val(dst),
            ));
        }
        TackyInstr::AtomicCompareSwap {
            ptr,
            expected,
            desired,
            return_old,
            dst,
        } => {
            let desired_ty = val_type(desired, types);
            if matches!(desired_ty, AsmType::Float | AsmType::Double) {
                return Err(
                    "x86-64 backend cannot sync compare-and-swap floating values".to_string(),
                );
            }
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                convert_val(ptr),
                AsmOperand::Reg(Reg::R11),
            ));
            out.push(AsmInstr::Mov(
                desired_ty,
                convert_val(expected),
                AsmOperand::Reg(Reg::R12),
            ));
            out.push(AsmInstr::Mov(
                desired_ty,
                convert_val(desired),
                AsmOperand::Reg(Reg::R10),
            ));
            out.push(AsmInstr::AtomicCompareSwap(
                desired_ty,
                *return_old,
                convert_val(dst),
            ));
        }
        TackyInstr::CopyStruct { src_name, dst_name } => {
            // Emit bytewise copy for struct-to-struct assignment
            let struct_size = get_struct_def(dst_name, var_struct_tags, struct_defs)
                .or_else(|| get_struct_def(src_name, var_struct_tags, struct_defs))
                .map(|d| d.size)
                .or_else(|| ctx.array_sizes.get(dst_name).copied())
                .ok_or_else(|| {
                    format!(
                        "x86-64 backend missing aggregate size for struct copy {} -> {}",
                        src_name, dst_name
                    )
                })?;
            if struct_size > i32::MAX as usize {
                return Err(format!(
                    "x86-64 backend struct copy {} -> {} is too large",
                    src_name, dst_name
                ));
            }
            let mut off = 0i32;
            while (off as usize) + 8 <= struct_size {
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::PseudoMem(src_name.clone(), off),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    AsmOperand::PseudoMem(dst_name.clone(), off),
                ));
                off += 8;
            }
            while (off as usize) + 4 <= struct_size {
                out.push(AsmInstr::Mov(
                    AsmType::Longword,
                    AsmOperand::PseudoMem(src_name.clone(), off),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Longword,
                    AsmOperand::Reg(Reg::R10),
                    AsmOperand::PseudoMem(dst_name.clone(), off),
                ));
                off += 4;
            }
            while (off as usize) < struct_size {
                out.push(AsmInstr::Mov(
                    AsmType::Byte,
                    AsmOperand::PseudoMem(src_name.clone(), off),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Byte,
                    AsmOperand::Reg(Reg::R10),
                    AsmOperand::PseudoMem(dst_name.clone(), off),
                ));
                off += 1;
            }
        }
        TackyInstr::Return(val) => {
            let t = match val {
                TackyVal::Var(_) => val_type(val, types),
                _ => ctx.return_type.into(),
            };
            if let Some(size) = vector_size(val, ctx.vectors) {
                out.push(AsmInstr::Mov(
                    vector_move(size),
                    convert_val(val),
                    AsmOperand::Xmm(XmmReg::XMM0),
                ));
                out.push(AsmInstr::Ret);
                return Ok(());
            }
            // Check if returning a struct
            if let TackyVal::Var(ref name) = val {
                if types.get(name).copied() == Some(CType::Struct) {
                    if let Some(classes) = get_struct_classes(name, var_struct_tags, struct_defs) {
                        let mut int_ret_idx = 0;
                        let mut sse_ret_idx = 0;
                        let int_ret_regs = [Reg::AX, Reg::DX];
                        let sse_ret_regs = [XmmReg::XMM0, XmmReg::XMM1];
                        for (eb_idx, class) in classes.iter().enumerate() {
                            let eb_offset = (eb_idx * 8) as i32;
                            match class {
                                ParamClass::Sse if sse_ret_idx < 2 => {
                                    out.push(AsmInstr::Mov(
                                        AsmType::Double,
                                        AsmOperand::PseudoMem(name.clone(), eb_offset),
                                        AsmOperand::Xmm(sse_ret_regs[sse_ret_idx]),
                                    ));
                                    sse_ret_idx += 1;
                                }
                                ParamClass::Integer if int_ret_idx < 2 => {
                                    out.push(AsmInstr::Mov(
                                        AsmType::Quadword,
                                        AsmOperand::PseudoMem(name.clone(), eb_offset),
                                        AsmOperand::Reg(int_ret_regs[int_ret_idx]),
                                    ));
                                    int_ret_idx += 1;
                                }
                                _ => {}
                            }
                        }
                    }
                    out.push(AsmInstr::Ret);
                    return Ok(());
                }
            }
            if let Some(name) = x87_pair(val, types, ctx.array_sizes) {
                for offset in [16, 0] {
                    out.push(AsmInstr::X87Load(
                        AsmType::LongDouble,
                        AsmOperand::PseudoMem(name.clone(), offset),
                    ));
                }
            } else if t == AsmType::LongDouble {
                x87_load_val(out, val, types, static_doubles);
            } else if matches!(t, AsmType::Float | AsmType::Double) {
                if is_positive_float_zero_return(t, val) {
                    out.push(AsmInstr::Binary(
                        t,
                        AsmBinaryOp::Xor,
                        AsmOperand::Xmm(XmmReg::XMM0),
                        AsmOperand::Xmm(XmmReg::XMM0),
                    ));
                } else {
                    let src = match (t, val) {
                        (AsmType::Float, _) => convert_float_return_val(val, static_floats),
                        (AsmType::Double, _) => convert_double_return_val(val, static_doubles),
                        _ => unreachable!("non-floating return type handled above"),
                    };
                    out.push(AsmInstr::Mov(t, src, AsmOperand::Xmm(XmmReg::XMM0)));
                }
            } else if t == AsmType::Octword {
                let (low, high) = i128_part_operands(val)?;
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    low,
                    AsmOperand::Reg(Reg::AX),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    high,
                    AsmOperand::Reg(Reg::DX),
                ));
            } else {
                out.push(AsmInstr::Mov(t, convert_val(val), AsmOperand::Reg(Reg::AX)));
            }
            out.push(AsmInstr::Ret);
        }
        TackyInstr::SignExtend { src, dst } => {
            let src_t = val_type(src, types);
            let dst_t = val_type(dst, types);
            if dst_t == AsmType::Octword {
                let dst_op = convert_val(dst);
                match src {
                    TackyVal::Constant(c) => {
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            AsmOperand::Imm(*c),
                            low64_operand(dst_op.clone())?,
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            AsmOperand::Imm(if *c < 0 { -1 } else { 0 }),
                            high64_operand(dst_op)?,
                        ));
                    }
                    _ => {
                        if src_t == AsmType::Quadword {
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                convert_val(src),
                                low64_operand(dst_op.clone())?,
                            ));
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                convert_val(src),
                                AsmOperand::Reg(Reg::R10),
                            ));
                        } else {
                            out.push(AsmInstr::Movsx(
                                src_t,
                                AsmType::Quadword,
                                convert_val(src),
                                AsmOperand::Reg(Reg::R10),
                            ));
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                AsmOperand::Reg(Reg::R10),
                                low64_operand(dst_op.clone())?,
                            ));
                        }
                        out.push(AsmInstr::Binary(
                            AsmType::Quadword,
                            AsmBinaryOp::Sar,
                            AsmOperand::Imm(63),
                            AsmOperand::Reg(Reg::R10),
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            AsmOperand::Reg(Reg::R10),
                            high64_operand(dst_op)?,
                        ));
                    }
                }
                return Ok(());
            }
            match src {
                TackyVal::Constant(c) if dst_t != AsmType::Byte => {
                    out.push(AsmInstr::Mov(dst_t, AsmOperand::Imm(*c), convert_val(dst)));
                }
                _ => {
                    out.push(AsmInstr::Movsx(
                        src_t,
                        dst_t,
                        convert_val(src),
                        convert_val(dst),
                    ));
                }
            }
        }
        TackyInstr::ZeroExtend { src, dst } => {
            let src_t = val_type(src, types);
            let dst_t = val_type(dst, types);
            if dst_t == AsmType::Octword {
                let dst_op = convert_val(dst);
                if src_t == AsmType::Quadword {
                    out.push(AsmInstr::Mov(
                        AsmType::Quadword,
                        convert_val(src),
                        low64_operand(dst_op.clone())?,
                    ));
                } else {
                    out.push(AsmInstr::MovZeroExtend(
                        src_t,
                        AsmType::Quadword,
                        convert_val(src),
                        AsmOperand::Reg(Reg::R10),
                    ));
                    out.push(AsmInstr::Mov(
                        AsmType::Quadword,
                        AsmOperand::Reg(Reg::R10),
                        low64_operand(dst_op.clone())?,
                    ));
                }
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Imm(0),
                    high64_operand(dst_op)?,
                ));
                return Ok(());
            }
            match src {
                TackyVal::Constant(c) if dst_t != AsmType::Byte => {
                    out.push(AsmInstr::Mov(dst_t, AsmOperand::Imm(*c), convert_val(dst)));
                }
                _ => {
                    out.push(AsmInstr::MovZeroExtend(
                        src_t,
                        dst_t,
                        convert_val(src),
                        convert_val(dst),
                    ));
                }
            }
        }
        TackyInstr::Truncate { src, dst } => {
            let dst_t = val_type(dst, types);
            let src_t = val_type(src, types);
            if matches!(dst_t, AsmType::Float | AsmType::Double) && src_t == AsmType::LongDouble {
                x87_load_val(out, src, types, static_doubles);
                out.push(AsmInstr::X87StoreFloat(dst_t, convert_val(dst)));
                return Ok(());
            }
            let src_op = if src_t == AsmType::Octword {
                low64_operand(convert_val(src))?
            } else {
                convert_val(src)
            };
            out.push(AsmInstr::Mov(dst_t, src_op, convert_val(dst)));
        }
        TackyInstr::Unary {
            op: TackyUnaryOp::LogicalNot,
            src,
            dst,
        } => {
            let t = val_type(src, types);
            let dst_op = convert_val(dst);
            if t == AsmType::LongDouble {
                x87_load_val(out, &TackyVal::DoubleConstant(0.0), types, static_doubles);
                x87_load_val(out, src, types, static_doubles);
                out.push(AsmInstr::X87Compare);
            } else if matches!(t, AsmType::Float | AsmType::Double) {
                out.push(AsmInstr::Binary(
                    AsmType::Double,
                    AsmBinaryOp::Xor,
                    AsmOperand::Xmm(XmmReg::XMM14),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                let src_op = convert_floating_val(t, src, static_doubles, static_floats);
                out.push(AsmInstr::Cmp(t, src_op, AsmOperand::Xmm(XmmReg::XMM14)));
            } else if t == AsmType::Octword || is_i128_constant(src) {
                emit_i128_zero_cmp(out, src)?;
            } else {
                out.push(AsmInstr::Cmp(t, AsmOperand::Imm(0), convert_val(src)));
            }
            out.push(AsmInstr::Mov(
                val_type(dst, types),
                AsmOperand::Imm(0),
                dst_op.clone(),
            ));
            out.push(AsmInstr::SetCC(CondCode::E, dst_op.clone()));
            if matches!(t, AsmType::Float | AsmType::Double | AsmType::LongDouble) {
                out.push(AsmInstr::SetCC(CondCode::NP, AsmOperand::Reg(Reg::R10)));
                out.push(AsmInstr::Binary(
                    AsmType::Byte,
                    AsmBinaryOp::And,
                    AsmOperand::Reg(Reg::R10),
                    dst_op,
                ));
            }
        }
        TackyInstr::Unary { op, src, dst } => {
            let t = val_type(dst, types);
            if t == AsmType::LongDouble && matches!(op, TackyUnaryOp::Negate) {
                x87_load_val(out, src, types, static_doubles);
                out.push(AsmInstr::X87UnaryNeg);
                out.push(AsmInstr::X87Store(convert_val(dst)));
            } else if matches!(t, AsmType::Float | AsmType::Double)
                && matches!(op, TackyUnaryOp::Negate)
            {
                // Double negation: XOR with sign bit mask (bit 63)
                // Emit a static constant with just the sign bit set
                let sign_bit: u64 = if t == AsmType::Float {
                    (1u32 << 31) as u64
                } else {
                    1u64 << 63
                };
                let sign_mask_label = intern_double_const(static_doubles, f64::from_bits(sign_bit));
                let src_op = convert_double_val(src, static_doubles);
                out.push(AsmInstr::Mov(t, src_op, convert_val(dst)));
                out.push(AsmInstr::Binary(
                    t,
                    AsmBinaryOp::Xor,
                    AsmOperand::Data(sign_mask_label),
                    convert_val(dst),
                ));
            } else {
                let asm_op = match op {
                    TackyUnaryOp::IsConstant | TackyUnaryOp::BitCount(..) => {
                        return Err(format!("unlowered unary intrinsic {op:?}"))
                    }
                    TackyUnaryOp::Negate => AsmUnaryOp::Neg,
                    TackyUnaryOp::Complement => AsmUnaryOp::Not,
                    TackyUnaryOp::LogicalNot => {
                        return Err("logical-not should be lowered before x86-64 unary emission"
                            .to_string())
                    }
                };
                if t == AsmType::Octword {
                    emit_i128_copy(out, src, dst)?;
                    if matches!(op, TackyUnaryOp::Negate) {
                        emit_i128_negate(out, dst)?;
                    } else {
                        emit_i128_not(out, dst)?;
                    }
                    return Ok(());
                }
                out.push(AsmInstr::Mov(t, convert_val(src), convert_val(dst)));
                out.push(AsmInstr::Unary(t, asm_op, convert_val(dst)));
            }
        }
        TackyInstr::Binary {
            op: TackyBinaryOp::Div,
            left,
            right,
            dst,
        } if val_type(dst, types) == AsmType::LongDouble => {
            x87_load_val(out, left, types, static_doubles);
            x87_load_val(out, right, types, static_doubles);
            out.push(AsmInstr::X87Binary(AsmX87BinaryOp::Div));
            out.push(AsmInstr::X87Store(convert_val(dst)));
        }
        TackyInstr::Binary {
            op: TackyBinaryOp::Div,
            left,
            right,
            dst,
        } if matches!(val_type(dst, types), AsmType::Float | AsmType::Double) => {
            let t = val_type(dst, types);
            let left_op = convert_floating_val(t, left, static_doubles, static_floats);
            let right_op = convert_floating_val(t, right, static_doubles, static_floats);
            let dst_op = convert_val(dst);
            out.push(AsmInstr::Mov(t, left_op, dst_op.clone()));
            out.push(AsmInstr::Binary(
                t,
                AsmBinaryOp::DivDouble,
                right_op,
                dst_op,
            ));
        }
        TackyInstr::Binary {
            op: op @ (TackyBinaryOp::Div | TackyBinaryOp::Mod),
            left,
            right,
            dst,
        } => {
            let t = val_type(dst, types);
            if matches!(right, TackyVal::Constant(1)) {
                if matches!(op, TackyBinaryOp::Div) {
                    out.push(AsmInstr::Mov(t, convert_val(left), convert_val(dst)));
                } else {
                    out.push(AsmInstr::Mov(t, AsmOperand::Imm(0), convert_val(dst)));
                }
                return Ok(());
            }
            let dst_ctype = types
                .get(match dst {
                    TackyVal::Var(n) => n.as_str(),
                    _ => "",
                })
                .copied()
                .unwrap_or(CType::Int);
            let is_unsigned = !dst_ctype.is_signed();
            if matches!(op, TackyBinaryOp::Div)
                && is_unsigned
                && matches!(t, AsmType::Longword | AsmType::Quadword)
            {
                if let TackyVal::Constant(value) = right {
                    if *value > 1 && (*value as u64).is_power_of_two() {
                        out.push(AsmInstr::Mov(t, convert_val(left), convert_val(dst)));
                        out.push(AsmInstr::Binary(
                            t,
                            AsmBinaryOp::Shr,
                            AsmOperand::Imm(i64::from((*value as u64).trailing_zeros())),
                            convert_val(dst),
                        ));
                        return Ok(());
                    }
                }
            }
            if matches!(op, TackyBinaryOp::Div)
                && !is_unsigned
                && matches!(t, AsmType::Longword | AsmType::Quadword)
            {
                if let TackyVal::Constant(value) = right {
                    let width = if t == AsmType::Quadword { 64 } else { 32 };
                    let value = if t == AsmType::Quadword {
                        *value
                    } else {
                        *value as i32 as i64
                    };
                    if let Some((amount, negate_result)) =
                        scalar_signed_power_of_two_divisor(value, width)
                    {
                        // C signed division truncates toward zero, whereas an
                        // arithmetic shift rounds negative values down. Add a
                        // sign-dependent bias before shifting to bridge that gap.
                        out.push(AsmInstr::Mov(t, convert_val(left), convert_val(dst)));
                        push_signed_pow2_biased_quotient(out, t, &convert_val(dst), width, amount);
                        if negate_result {
                            out.push(AsmInstr::Unary(t, AsmUnaryOp::Neg, convert_val(dst)));
                        }
                        return Ok(());
                    }
                }
            }
            if matches!(op, TackyBinaryOp::Mod)
                && is_unsigned
                && matches!(t, AsmType::Longword | AsmType::Quadword)
            {
                if let TackyVal::Constant(value) = right {
                    if *value > 1 && (*value as u64).is_power_of_two() {
                        let amount = (*value as u64).trailing_zeros();
                        out.push(AsmInstr::Mov(t, convert_val(left), convert_val(dst)));
                        out.push(AsmInstr::Binary(
                            t,
                            AsmBinaryOp::And,
                            AsmOperand::Imm(((1u64 << amount) - 1) as i64),
                            convert_val(dst),
                        ));
                        return Ok(());
                    }
                }
            }
            if matches!(op, TackyBinaryOp::Mod)
                && !is_unsigned
                && matches!(t, AsmType::Longword | AsmType::Quadword)
            {
                if let TackyVal::Constant(value) = right {
                    let width = if t == AsmType::Quadword { 64 } else { 32 };
                    let value = if t == AsmType::Quadword {
                        *value
                    } else {
                        *value as i32 as i64
                    };
                    if let Some((amount, _)) = scalar_signed_power_of_two_divisor(value, width) {
                        // Compute n - trunc(n / 2^k) * 2^k. The quotient
                        // uses the same sign-dependent bias as division.
                        out.push(AsmInstr::Mov(t, convert_val(left), convert_val(dst)));
                        out.push(AsmInstr::Mov(
                            t,
                            convert_val(dst),
                            AsmOperand::Reg(Reg::R11),
                        ));
                        push_signed_pow2_biased_quotient(out, t, &convert_val(dst), width, amount);
                        out.push(AsmInstr::Binary(
                            t,
                            AsmBinaryOp::Sal,
                            AsmOperand::Imm(i64::from(amount)),
                            convert_val(dst),
                        ));
                        out.push(AsmInstr::Binary(
                            t,
                            AsmBinaryOp::Sub,
                            convert_val(dst),
                            AsmOperand::Reg(Reg::R11),
                        ));
                        out.push(AsmInstr::Mov(
                            t,
                            AsmOperand::Reg(Reg::R11),
                            convert_val(dst),
                        ));
                        return Ok(());
                    }
                }
            }
            if !is_unsigned && matches!(right, TackyVal::Constant(-1)) {
                if matches!(op, TackyBinaryOp::Div) {
                    out.push(AsmInstr::Mov(t, convert_val(left), convert_val(dst)));
                    out.push(AsmInstr::Unary(t, AsmUnaryOp::Neg, convert_val(dst)));
                } else {
                    out.push(AsmInstr::Mov(t, AsmOperand::Imm(0), convert_val(dst)));
                }
                return Ok(());
            }
            if t == AsmType::Octword {
                if matches!(op, TackyBinaryOp::Div) && is_unsigned {
                    if let Some(amount) = i128_constant_power_of_two_shift(right) {
                        let count = TackyVal::Constant(amount);
                        let mut binary_ctx = BinaryContext {
                            types,
                            out,
                            static_doubles,
                            static_floats,
                            label_counter,
                            function_name,
                        };
                        convert_binary(
                            &TackyBinaryOp::ShiftRight,
                            left,
                            &count,
                            dst,
                            &mut binary_ctx,
                        )?;
                        return Ok(());
                    }
                }
                if matches!(op, TackyBinaryOp::Div) && !is_unsigned {
                    if let Some((amount, negate_result)) = i128_signed_power_of_two_divisor(right) {
                        if (1..127).contains(&amount) {
                            // C signed division truncates toward zero, whereas a
                            // 128-bit arithmetic shift rounds negative values down.
                            // Add 2^amount - 1 to negative values before shifting.
                            emit_i128_copy(out, left, dst)?;
                            emit_i128_signed_power_of_two_division_bias(out, dst, amount)?;
                            let count = TackyVal::Constant(amount);
                            let mut binary_ctx = BinaryContext {
                                types,
                                out,
                                static_doubles,
                                static_floats,
                                label_counter,
                                function_name,
                            };
                            convert_binary(
                                &TackyBinaryOp::ShiftRight,
                                dst,
                                &count,
                                dst,
                                &mut binary_ctx,
                            )?;
                            if negate_result {
                                emit_i128_negate(out, dst)?;
                            }
                            return Ok(());
                        }
                    }
                }
                if matches!(op, TackyBinaryOp::Mod) && !is_unsigned {
                    if let Some((amount, _)) = i128_signed_power_of_two_divisor(right) {
                        if (1..127).contains(&amount) {
                            // n % 2^k is n - trunc(n / 2^k) * 2^k. Reuse the
                            // direct signed quotient lowering instead of __modti3.
                            emit_i128_copy(out, left, dst)?;
                            emit_i128_signed_power_of_two_division_bias(out, dst, amount)?;
                            let count = TackyVal::Constant(amount);
                            let mut binary_ctx = BinaryContext {
                                types,
                                out,
                                static_doubles,
                                static_floats,
                                label_counter,
                                function_name,
                            };
                            convert_binary(
                                &TackyBinaryOp::ShiftRight,
                                dst,
                                &count,
                                dst,
                                &mut binary_ctx,
                            )?;
                            convert_binary(
                                &TackyBinaryOp::ShiftLeft,
                                dst,
                                &count,
                                dst,
                                &mut binary_ctx,
                            )?;
                            let dst_op = convert_val(dst);
                            let dst_low = low64_operand(dst_op.clone())?;
                            let dst_high = high64_operand(dst_op)?;
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                dst_low.clone(),
                                // R10/R11 are reserved for the later memory-to-memory
                                // copy fixup. Preserve the product elsewhere until the
                                // original dividend has been restored to `dst`.
                                AsmOperand::Reg(Reg::R8),
                            ));
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                dst_high.clone(),
                                AsmOperand::Reg(Reg::R9),
                            ));
                            let (left_low, left_high) = i128_part_operands(left)?;
                            emit_i128_parts_to_operands(
                                out,
                                left_low,
                                left_high,
                                dst_low.clone(),
                                dst_high.clone(),
                            );
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::SubSetFlags,
                                AsmOperand::Reg(Reg::R8),
                                dst_low,
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Sbb,
                                AsmOperand::Reg(Reg::R9),
                                dst_high,
                            ));
                            return Ok(());
                        }
                    }
                }
                if matches!(op, TackyBinaryOp::Mod) && is_unsigned {
                    if let Some(amount) = i128_constant_power_of_two_shift(right) {
                        emit_i128_copy(out, left, dst)?;
                        let dst_op = convert_val(dst);
                        let dst_low = low64_operand(dst_op.clone())?;
                        let dst_high = high64_operand(dst_op)?;
                        match amount {
                            1..=63 => {
                                out.push(AsmInstr::Binary(
                                    AsmType::Quadword,
                                    AsmBinaryOp::And,
                                    AsmOperand::Imm(((1u64 << amount) - 1) as i64),
                                    dst_low,
                                ));
                                out.push(AsmInstr::Mov(
                                    AsmType::Quadword,
                                    AsmOperand::Imm(0),
                                    dst_high,
                                ));
                            }
                            64 => {
                                out.push(AsmInstr::Mov(
                                    AsmType::Quadword,
                                    AsmOperand::Imm(0),
                                    dst_high,
                                ));
                            }
                            65..=127 => {
                                out.push(AsmInstr::Binary(
                                    AsmType::Quadword,
                                    AsmBinaryOp::And,
                                    AsmOperand::Imm(((1u64 << (amount - 64)) - 1) as i64),
                                    dst_high,
                                ));
                            }
                            _ => unreachable!("128-bit power-of-two remainder shift is in range"),
                        }
                        return Ok(());
                    }
                }
                if matches!(op, TackyBinaryOp::Div) && i128_constant_is_one(right) {
                    emit_i128_copy(out, left, dst)?;
                    return Ok(());
                }
                if matches!(op, TackyBinaryOp::Div)
                    && !is_unsigned
                    && i128_constant_is_all_ones(right)
                {
                    emit_i128_copy(out, left, dst)?;
                    emit_i128_negate(out, dst)?;
                    return Ok(());
                }
                if matches!(op, TackyBinaryOp::Mod)
                    && (i128_constant_is_one(right)
                        || (!is_unsigned && i128_constant_is_all_ones(right)))
                {
                    emit_i128_zero(out, dst)?;
                    return Ok(());
                }
                let helper = match (op, is_unsigned) {
                    (TackyBinaryOp::Div, true) => "__udivti3",
                    (TackyBinaryOp::Div, false) => "__divti3",
                    (TackyBinaryOp::Mod, true) => "__umodti3",
                    (TackyBinaryOp::Mod, false) => "__modti3",
                    _ => return Err("internal error: expected x86-64 i128 div/mod".to_string()),
                };
                let (left_low, left_high) = i128_part_operands(left)?;
                let (right_low, right_high) = i128_part_operands(right)?;
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    left_low,
                    AsmOperand::Reg(Reg::DI),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    left_high,
                    AsmOperand::Reg(Reg::SI),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    right_low,
                    AsmOperand::Reg(Reg::DX),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    right_high,
                    AsmOperand::Reg(Reg::CX),
                ));
                out.push(AsmInstr::Call(helper.to_string(), 4, 0, false, false));
                let dst_op = convert_val(dst);
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::AX),
                    low64_operand(dst_op.clone())?,
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::DX),
                    high64_operand(dst_op)?,
                ));
                return Ok(());
            }
            if matches!(t, AsmType::Byte | AsmType::Word) {
                out.push(AsmInstr::Mov(
                    t,
                    convert_val(left),
                    AsmOperand::Reg(Reg::AX),
                ));
                out.push(AsmInstr::Mov(
                    t,
                    convert_val(right),
                    AsmOperand::Reg(Reg::R10),
                ));
                if is_unsigned {
                    out.push(AsmInstr::MovZeroExtend(
                        t,
                        AsmType::Longword,
                        AsmOperand::Reg(Reg::AX),
                        AsmOperand::Reg(Reg::AX),
                    ));
                    out.push(AsmInstr::MovZeroExtend(
                        t,
                        AsmType::Longword,
                        AsmOperand::Reg(Reg::R10),
                        AsmOperand::Reg(Reg::R10),
                    ));
                    out.push(AsmInstr::Mov(
                        AsmType::Longword,
                        AsmOperand::Imm(0),
                        AsmOperand::Reg(Reg::DX),
                    ));
                    out.push(AsmInstr::Div(AsmType::Longword, AsmOperand::Reg(Reg::R10)));
                } else {
                    out.push(AsmInstr::Movsx(
                        t,
                        AsmType::Longword,
                        AsmOperand::Reg(Reg::AX),
                        AsmOperand::Reg(Reg::AX),
                    ));
                    out.push(AsmInstr::Movsx(
                        t,
                        AsmType::Longword,
                        AsmOperand::Reg(Reg::R10),
                        AsmOperand::Reg(Reg::R10),
                    ));
                    out.push(AsmInstr::Cdq(AsmType::Longword));
                    out.push(AsmInstr::Idiv(AsmType::Longword, AsmOperand::Reg(Reg::R10)));
                }
                let result_reg = if matches!(op, TackyBinaryOp::Mod) {
                    Reg::DX
                } else {
                    Reg::AX
                };
                out.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Reg(result_reg),
                    convert_val(dst),
                ));
                return Ok(());
            }
            out.push(AsmInstr::Mov(
                t,
                convert_val(left),
                AsmOperand::Reg(Reg::AX),
            ));
            if is_unsigned {
                // Zero EDX/RDX for unsigned division
                out.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Imm(0),
                    AsmOperand::Reg(Reg::DX),
                ));
                out.push(AsmInstr::Div(t, convert_val(right)));
            } else {
                out.push(AsmInstr::Cdq(t));
                out.push(AsmInstr::Idiv(t, convert_val(right)));
            }
            let result_reg = if matches!(op, TackyBinaryOp::Mod) {
                Reg::DX
            } else {
                Reg::AX
            };
            out.push(AsmInstr::Mov(
                t,
                AsmOperand::Reg(result_reg),
                convert_val(dst),
            ));
        }
        TackyInstr::Binary {
            op: op @ (TackyBinaryOp::ShiftLeft | TackyBinaryOp::ShiftRight),
            left,
            right,
            dst,
        } => {
            let t = val_type(dst, types);
            if t == AsmType::Octword {
                let mut binary_ctx = BinaryContext {
                    types,
                    out,
                    static_doubles,
                    static_floats,
                    label_counter,
                    function_name,
                };
                convert_binary(op, left, right, dst, &mut binary_ctx)?;
                return Ok(());
            }
            let dst_ctype = match dst {
                TackyVal::Var(n) => types.get(n).copied().unwrap_or(CType::Int),
                _ => CType::Int,
            };
            let asm_op = match op {
                TackyBinaryOp::ShiftLeft => AsmBinaryOp::Sal,
                TackyBinaryOp::ShiftRight => {
                    if dst_ctype.is_signed() {
                        AsmBinaryOp::Sar
                    } else {
                        AsmBinaryOp::Shr
                    }
                }
                _ => return Err(format!("unsupported x86-64 shift op: {:?}", op)),
            };
            out.push(AsmInstr::Mov(t, convert_val(left), convert_val(dst)));
            let shift_amount = match right {
                TackyVal::Constant(_)
                | TackyVal::Int128Constant(_)
                | TackyVal::UInt128Constant(_) => {
                    // x86-64 has an immediate-count encoding for shifts.  Avoid
                    // tying up %rcx when the count is known at compile time.
                    convert_val(right)
                }
                TackyVal::Var(_) => {
                    out.push(AsmInstr::Mov(
                        AsmType::Longword,
                        convert_val(right),
                        AsmOperand::Reg(Reg::CX),
                    ));
                    AsmOperand::Reg(Reg::CX)
                }
                TackyVal::DoubleConstant(_) => {
                    return Err("internal error: floating-point shift count".to_string())
                }
            };
            out.push(AsmInstr::Binary(t, asm_op, shift_amount, convert_val(dst)));
        }
        TackyInstr::Binary {
            op,
            left,
            right,
            dst,
        } => {
            let mut binary_ctx = BinaryContext {
                types,
                out,
                static_doubles,
                static_floats,
                label_counter,
                function_name,
            };
            convert_binary(op, left, right, dst, &mut binary_ctx)?;
        }
        TackyInstr::Copy { src, dst } => {
            let t = val_type(dst, types);
            if t == AsmType::LongDouble {
                x87_copy_to_long_double(
                    out,
                    src,
                    dst,
                    types,
                    static_doubles,
                    label_counter,
                    function_name,
                );
                return Ok(());
            }
            if matches!(t, AsmType::Float | AsmType::Double)
                && val_type(src, types) == AsmType::LongDouble
            {
                x87_load_val(out, src, types, static_doubles);
                out.push(AsmInstr::X87StoreFloat(t, convert_val(dst)));
                return Ok(());
            }
            if t == AsmType::Octword {
                emit_i128_copy(out, src, dst)?;
                return Ok(());
            }
            let src_op = if t == AsmType::Float {
                convert_float_return_val(src, static_floats)
            } else if t == AsmType::Double || matches!(src, TackyVal::DoubleConstant(_)) {
                convert_double_val(src, static_doubles)
            } else {
                convert_val(src)
            };
            out.push(AsmInstr::Mov(t, src_op, convert_val(dst)));
        }
        TackyInstr::IntToDouble { src, dst } => {
            let src_t = val_type(src, types);
            if matches!(src_t, AsmType::Byte | AsmType::Word) {
                // narrow integer→double: extend to int first, then cvtsi2sd
                out.push(AsmInstr::Movsx(
                    src_t,
                    AsmType::Longword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Cvtsi2sd(
                    AsmType::Longword,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else {
                out.push(AsmInstr::Cvtsi2sd(
                    src_t,
                    convert_val(src),
                    convert_val(dst),
                ));
            }
        }
        TackyInstr::IntToFloat { src, dst } => {
            let src_t = val_type(src, types);
            if matches!(src_t, AsmType::Byte | AsmType::Word) {
                out.push(AsmInstr::Movsx(
                    src_t,
                    AsmType::Longword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Cvtsi2ss(
                    AsmType::Longword,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else {
                out.push(AsmInstr::Cvtsi2ss(
                    src_t,
                    convert_val(src),
                    convert_val(dst),
                ));
            }
        }
        TackyInstr::DoubleToInt { src, dst } => {
            let dst_t = val_type(dst, types);
            if val_type(src, types) == AsmType::LongDouble {
                x87_load_val(out, src, types, static_doubles);
                if matches!(dst_t, AsmType::Byte | AsmType::Word) {
                    out.push(AsmInstr::X87StoreInt(
                        AsmType::Longword,
                        AsmOperand::Reg(Reg::R10),
                    ));
                    out.push(AsmInstr::Mov(
                        dst_t,
                        AsmOperand::Reg(Reg::R10),
                        convert_val(dst),
                    ));
                } else {
                    out.push(AsmInstr::X87StoreInt(dst_t, convert_val(dst)));
                }
            } else if matches!(dst_t, AsmType::Byte | AsmType::Word) {
                // double→narrow integer: cvttsd2si to int, then truncate
                out.push(AsmInstr::Cvttsd2si(
                    AsmType::Longword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    dst_t,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else {
                out.push(AsmInstr::Cvttsd2si(
                    dst_t,
                    convert_val(src),
                    convert_val(dst),
                ));
                if dst_t == AsmType::Longword {
                    clamp_floating_to_signed_int_overflow(
                        out,
                        AsmType::Double,
                        src,
                        dst,
                        static_doubles,
                        label_counter,
                        function_name,
                    );
                }
            }
        }
        TackyInstr::FloatToInt { src, dst } => {
            let dst_t = val_type(dst, types);
            if matches!(dst_t, AsmType::Byte | AsmType::Word) {
                out.push(AsmInstr::Cvttss2si(
                    AsmType::Longword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    dst_t,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else {
                out.push(AsmInstr::Cvttss2si(
                    dst_t,
                    convert_val(src),
                    convert_val(dst),
                ));
                if dst_t == AsmType::Longword {
                    clamp_floating_to_signed_int_overflow(
                        out,
                        AsmType::Float,
                        src,
                        dst,
                        static_doubles,
                        label_counter,
                        function_name,
                    );
                }
            }
        }
        TackyInstr::UIntToDouble { src, dst } => {
            let src_t = val_type(src, types);
            if matches!(src_t, AsmType::Byte | AsmType::Word) {
                // narrow unsigned integer→double: zero-extend to int, then cvtsi2sd
                out.push(AsmInstr::MovZeroExtend(
                    src_t,
                    AsmType::Longword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Cvtsi2sd(
                    AsmType::Longword,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else if src_t == AsmType::Longword {
                // Unsigned int (32-bit): zero-extend to R10 (64-bit), then cvtsi2sdq
                out.push(AsmInstr::MovZeroExtend(
                    AsmType::Longword,
                    AsmType::Quadword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Cvtsi2sd(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else {
                // Unsigned long (64-bit): need to handle values > LONG_MAX
                // Algorithm: test if negative (as signed); if not, cvtsi2sdq directly
                // If so: shift right 1, save LSB, OR LSB into shifted value,
                // cvtsi2sdq, then addsd result to itself
                let base = *label_counter;
                *label_counter += 1;
                let ok_label = format!("uint_to_double_ok.{}.{}", function_name, base);
                let end_label = format!("uint_to_double_end.{}.{}", function_name, base);
                out.push(AsmInstr::Cmp(
                    AsmType::Quadword,
                    AsmOperand::Imm(0),
                    convert_val(src),
                ));
                out.push(AsmInstr::JmpCC(CondCode::GE, ok_label.clone()));
                // Negative as signed = >= LONG_MAX as unsigned
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    AsmOperand::Reg(Reg::R11),
                ));
                // R11 = src & 1 (save LSB for rounding)
                out.push(AsmInstr::Binary(
                    AsmType::Quadword,
                    AsmBinaryOp::And,
                    AsmOperand::Imm(1),
                    AsmOperand::Reg(Reg::R11),
                ));
                // R10 = src >> 1
                out.push(AsmInstr::Binary(
                    AsmType::Quadword,
                    AsmBinaryOp::Shr,
                    AsmOperand::Imm(1),
                    AsmOperand::Reg(Reg::R10),
                ));
                // R10 = R10 | R11 (round-to-odd)
                out.push(AsmInstr::Binary(
                    AsmType::Quadword,
                    AsmBinaryOp::Or,
                    AsmOperand::Reg(Reg::R11),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Cvtsi2sd(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
                // Double the result: dst = dst + dst
                out.push(AsmInstr::Binary(
                    AsmType::Double,
                    AsmBinaryOp::Add,
                    convert_val(dst),
                    convert_val(dst),
                ));
                out.push(AsmInstr::Jmp(end_label.clone()));
                out.push(AsmInstr::Label(ok_label));
                out.push(AsmInstr::Cvtsi2sd(
                    AsmType::Quadword,
                    convert_val(src),
                    convert_val(dst),
                ));
                out.push(AsmInstr::Label(end_label));
            }
        }
        TackyInstr::UIntToFloat { src, dst } => {
            let src_t = val_type(src, types);
            if matches!(src_t, AsmType::Byte | AsmType::Word) {
                out.push(AsmInstr::MovZeroExtend(
                    src_t,
                    AsmType::Longword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Cvtsi2ss(
                    AsmType::Longword,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else if src_t == AsmType::Longword {
                out.push(AsmInstr::MovZeroExtend(
                    AsmType::Longword,
                    AsmType::Quadword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Cvtsi2ss(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else {
                let base = *label_counter;
                *label_counter += 1;
                let ok_label = format!("uint_to_float_ok.{}.{}", function_name, base);
                let end_label = format!("uint_to_float_end.{}.{}", function_name, base);
                out.push(AsmInstr::Cmp(
                    AsmType::Quadword,
                    AsmOperand::Imm(0),
                    convert_val(src),
                ));
                out.push(AsmInstr::JmpCC(CondCode::GE, ok_label.clone()));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    AsmOperand::Reg(Reg::R11),
                ));
                out.push(AsmInstr::Binary(
                    AsmType::Quadword,
                    AsmBinaryOp::And,
                    AsmOperand::Imm(1),
                    AsmOperand::Reg(Reg::R11),
                ));
                out.push(AsmInstr::Binary(
                    AsmType::Quadword,
                    AsmBinaryOp::Shr,
                    AsmOperand::Imm(1),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Binary(
                    AsmType::Quadword,
                    AsmBinaryOp::Or,
                    AsmOperand::Reg(Reg::R11),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Cvtsi2ss(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
                out.push(AsmInstr::Binary(
                    AsmType::Float,
                    AsmBinaryOp::Add,
                    convert_val(dst),
                    convert_val(dst),
                ));
                out.push(AsmInstr::Jmp(end_label.clone()));
                out.push(AsmInstr::Label(ok_label));
                out.push(AsmInstr::Cvtsi2ss(
                    AsmType::Quadword,
                    convert_val(src),
                    convert_val(dst),
                ));
                out.push(AsmInstr::Label(end_label));
            }
        }
        TackyInstr::GetAddress { src, dst } => {
            out.push(AsmInstr::Lea(convert_val(src), convert_val(dst)));
        }
        TackyInstr::VaStart { dst } => {
            out.push(AsmInstr::Lea(va_frame(176), convert_val(dst)));
        }
        TackyInstr::Load { src_ptr, dst, .. } => {
            let dst_t = val_type(dst, types);
            if dst_t == AsmType::Octword {
                emit_i128_load(out, src_ptr, dst)?;
            } else if dst_t == AsmType::LongDouble {
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    convert_val(src_ptr),
                    AsmOperand::Reg(Reg::R11),
                ));
                out.push(AsmInstr::X87LoadIndirect(AsmType::LongDouble, Reg::R11));
                out.push(AsmInstr::X87Store(convert_val(dst)));
            } else {
                // Load pointer value into R11, then load indirectly
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    convert_val(src_ptr),
                    AsmOperand::Reg(Reg::R11),
                ));
                out.push(AsmInstr::LoadIndirect(dst_t, Reg::R11, convert_val(dst)));
            }
        }
        TackyInstr::Store { src, dst_ptr, .. } => {
            let src_t = val_type(src, types);
            if src_t == AsmType::Octword {
                emit_i128_store(out, src, dst_ptr)?;
            } else if src_t == AsmType::LongDouble {
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    convert_val(dst_ptr),
                    AsmOperand::Reg(Reg::R11),
                ));
                x87_load_val(out, src, types, static_doubles);
                out.push(AsmInstr::X87StoreIndirect(Reg::R11));
            } else {
                // Load pointer value into R11, then store indirectly
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    convert_val(dst_ptr),
                    AsmOperand::Reg(Reg::R11),
                ));
                let src_op = if src_t == AsmType::Float {
                    convert_float_return_val(src, static_floats)
                } else if src_t == AsmType::Double || matches!(src, TackyVal::DoubleConstant(_)) {
                    convert_double_val(src, static_doubles)
                } else {
                    convert_val(src)
                };
                out.push(AsmInstr::StoreIndirect(src_t, src_op, Reg::R11));
            }
        }
        TackyInstr::CopyToOffset {
            src,
            dst_name,
            offset,
        } => {
            let src_t = val_type(src, types);
            if src_t == AsmType::Octword {
                let (low, high) = i128_part_operands(src)?;
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    low,
                    AsmOperand::PseudoMem(dst_name.clone(), pseudo_mem_offset(*offset, 0)?),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    high,
                    AsmOperand::PseudoMem(dst_name.clone(), pseudo_mem_offset(*offset, 8)?),
                ));
            } else if src_t == AsmType::LongDouble {
                x87_load_val(out, src, types, static_doubles);
                out.push(AsmInstr::X87Store(AsmOperand::PseudoMem(
                    dst_name.clone(),
                    pseudo_mem_offset(*offset, 0)?,
                )));
            } else if matches!(src_t, AsmType::Float | AsmType::Double) {
                let src_op = if src_t == AsmType::Float {
                    convert_float_return_val(src, static_floats)
                } else {
                    convert_double_val(src, static_doubles)
                };
                out.push(AsmInstr::Mov(
                    src_t,
                    src_op,
                    AsmOperand::PseudoMem(dst_name.clone(), pseudo_mem_offset(*offset, 0)?),
                ));
            } else {
                out.push(AsmInstr::Mov(
                    src_t,
                    convert_val(src),
                    AsmOperand::PseudoMem(dst_name.clone(), pseudo_mem_offset(*offset, 0)?),
                ));
            }
        }
        TackyInstr::CopyFromOffset {
            src_name,
            offset,
            dst,
        } => {
            let dst_t = val_type(dst, types);
            if dst_t == AsmType::Octword {
                let dst_op = convert_val(dst);
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::PseudoMem(src_name.clone(), pseudo_mem_offset(*offset, 0)?),
                    low64_operand(dst_op.clone())?,
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::PseudoMem(src_name.clone(), pseudo_mem_offset(*offset, 8)?),
                    high64_operand(dst_op)?,
                ));
            } else if dst_t == AsmType::LongDouble {
                out.push(AsmInstr::X87Load(
                    AsmType::LongDouble,
                    AsmOperand::PseudoMem(src_name.clone(), pseudo_mem_offset(*offset, 0)?),
                ));
                out.push(AsmInstr::X87Store(convert_val(dst)));
            } else {
                out.push(AsmInstr::Mov(
                    dst_t,
                    AsmOperand::PseudoMem(src_name.clone(), pseudo_mem_offset(*offset, 0)?),
                    convert_val(dst),
                ));
            }
        }
        TackyInstr::AddPtr {
            ptr,
            index,
            scale,
            dst,
        } => {
            // ptr + index * scale → dst
            // If index is a constant, compute offset at compile time
            if let TackyVal::Constant(idx) = index {
                let offset = idx.wrapping_mul(*scale);
                if offset == 0 {
                    out.push(AsmInstr::Mov(
                        AsmType::Quadword,
                        convert_val(ptr),
                        convert_val(dst),
                    ));
                } else {
                    out.push(AsmInstr::Mov(
                        AsmType::Quadword,
                        convert_val(ptr),
                        convert_val(dst),
                    ));
                    let (op, imm) = if offset == i64::MIN {
                        (AsmBinaryOp::Add, offset)
                    } else if offset < 0 {
                        (AsmBinaryOp::Sub, -offset)
                    } else {
                        (AsmBinaryOp::Add, offset)
                    };
                    out.push(AsmInstr::Binary(
                        AsmType::Quadword,
                        op,
                        AsmOperand::Imm(imm),
                        convert_val(dst),
                    ));
                }
            } else {
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    convert_val(ptr),
                    AsmOperand::Reg(Reg::AX),
                ));
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    convert_val(index),
                    AsmOperand::Reg(Reg::DX),
                ));
                if *scale == 1 || *scale == 2 || *scale == 4 || *scale == 8 {
                    out.push(AsmInstr::Lea(
                        AsmOperand::Indexed(Reg::AX, Reg::DX, *scale as i32),
                        convert_val(dst),
                    ));
                } else {
                    out.push(AsmInstr::Binary(
                        AsmType::Quadword,
                        AsmBinaryOp::Mul,
                        AsmOperand::Imm(*scale),
                        AsmOperand::Reg(Reg::DX),
                    ));
                    out.push(AsmInstr::Lea(
                        AsmOperand::Indexed(Reg::AX, Reg::DX, 1),
                        convert_val(dst),
                    ));
                }
            }
        }
        TackyInstr::DoubleToUInt { src, dst } => {
            let dst_t = val_type(dst, types);
            if val_type(src, types) == AsmType::LongDouble {
                x87_load_val(out, src, types, static_doubles);
                if matches!(dst_t, AsmType::Byte | AsmType::Word) {
                    out.push(AsmInstr::X87StoreInt(
                        AsmType::Longword,
                        AsmOperand::Reg(Reg::R10),
                    ));
                    out.push(AsmInstr::Mov(
                        dst_t,
                        AsmOperand::Reg(Reg::R10),
                        convert_val(dst),
                    ));
                } else if dst_t == AsmType::Longword {
                    out.push(AsmInstr::X87StoreInt(
                        AsmType::Quadword,
                        AsmOperand::Reg(Reg::R10),
                    ));
                    out.push(AsmInstr::Mov(
                        AsmType::Longword,
                        AsmOperand::Reg(Reg::R10),
                        convert_val(dst),
                    ));
                } else {
                    out.push(AsmInstr::X87StoreInt(dst_t, convert_val(dst)));
                }
            } else if matches!(dst_t, AsmType::Byte | AsmType::Word) {
                // double→narrow unsigned integer: cvttsd2si to int, truncate
                out.push(AsmInstr::Cvttsd2si(
                    AsmType::Longword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    dst_t,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else if dst_t == AsmType::Quadword {
                let limit = intern_double_const(static_doubles, UNSIGNED_CONVERSION_LIMIT);
                let source = convert_double_val(src, static_doubles);
                push_floating_to_u64(
                    out,
                    AsmType::Double,
                    source,
                    limit,
                    convert_val(dst),
                    (ctx.function_name, &mut *ctx.label_counter),
                );
            } else {
                out.push(AsmInstr::Cvttsd2si(
                    AsmType::Quadword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                if dst_t == AsmType::Longword {
                    out.push(AsmInstr::Mov(
                        AsmType::Longword,
                        AsmOperand::Reg(Reg::R10),
                        convert_val(dst),
                    ));
                } else {
                    out.push(AsmInstr::Mov(
                        AsmType::Quadword,
                        AsmOperand::Reg(Reg::R10),
                        convert_val(dst),
                    ));
                }
            }
        }
        TackyInstr::FloatToUInt { src, dst } => {
            let dst_t = val_type(dst, types);
            if matches!(dst_t, AsmType::Byte | AsmType::Word) {
                out.push(AsmInstr::Cvttss2si(
                    AsmType::Longword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    dst_t,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            } else if dst_t == AsmType::Quadword {
                let limit = intern_float_const(static_floats, UNSIGNED_CONVERSION_LIMIT as f32);
                let source = convert_float_return_val(src, static_floats);
                push_floating_to_u64(
                    out,
                    AsmType::Float,
                    source,
                    limit,
                    convert_val(dst),
                    (ctx.function_name, &mut *ctx.label_counter),
                );
            } else {
                out.push(AsmInstr::Cvttss2si(
                    AsmType::Quadword,
                    convert_val(src),
                    AsmOperand::Reg(Reg::R10),
                ));
                out.push(AsmInstr::Mov(
                    dst_t,
                    AsmOperand::Reg(Reg::R10),
                    convert_val(dst),
                ));
            }
        }
        TackyInstr::FloatToDouble { src, dst } => {
            out.push(AsmInstr::Cvtss2sd(
                convert_float_return_val(src, static_floats),
                convert_val(dst),
            ));
        }
        TackyInstr::DoubleToFloat { src, dst } => {
            out.push(AsmInstr::Cvtsd2ss(
                convert_double_val(src, static_doubles),
                convert_val(dst),
            ));
        }
        TackyInstr::Jump(label) => {
            out.push(AsmInstr::Jmp(label.clone()));
        }
        TackyInstr::NonlocalJump(label) => {
            out.push(AsmInstr::NonlocalJmp(label.clone()));
        }
        TackyInstr::JumpIndirect(target) => {
            out.push(AsmInstr::JmpIndirect(convert_val(target)));
        }
        TackyInstr::JumpIfZero(val, label) => {
            let t = val_type(val, types);
            if t == AsmType::Octword || is_i128_constant(val) {
                emit_i128_zero_cmp(out, val)?;
                out.push(AsmInstr::JmpCC(CondCode::E, label.clone()));
                return Ok(());
            }
            if matches!(t, AsmType::Float | AsmType::Double | AsmType::LongDouble) {
                let skip_label = format!(
                    "float_jz_unordered.{}.{}",
                    ctx.function_name, *ctx.label_counter
                );
                *ctx.label_counter += 1;
                if t == AsmType::LongDouble {
                    x87_load_val(out, &TackyVal::DoubleConstant(0.0), types, static_doubles);
                    x87_load_val(out, val, types, static_doubles);
                    out.push(AsmInstr::X87Compare);
                } else {
                    out.push(AsmInstr::Binary(
                        AsmType::Double,
                        AsmBinaryOp::Xor,
                        AsmOperand::Xmm(XmmReg::XMM14),
                        AsmOperand::Xmm(XmmReg::XMM14),
                    ));
                    out.push(AsmInstr::Cmp(
                        t,
                        convert_double_val(val, static_doubles),
                        AsmOperand::Xmm(XmmReg::XMM14),
                    ));
                }
                out.push(AsmInstr::JmpCC(CondCode::P, skip_label.clone()));
                out.push(AsmInstr::JmpCC(CondCode::E, label.clone()));
                out.push(AsmInstr::Label(skip_label));
            } else {
                out.push(AsmInstr::Cmp(t, AsmOperand::Imm(0), convert_val(val)));
                out.push(AsmInstr::JmpCC(CondCode::E, label.clone()));
            }
        }
        TackyInstr::JumpIfNotZero(val, label) => {
            let t = val_type(val, types);
            if t == AsmType::Octword || is_i128_constant(val) {
                emit_i128_zero_cmp(out, val)?;
                out.push(AsmInstr::JmpCC(CondCode::NE, label.clone()));
                return Ok(());
            }
            if matches!(t, AsmType::Float | AsmType::Double | AsmType::LongDouble) {
                if t == AsmType::LongDouble {
                    x87_load_val(out, &TackyVal::DoubleConstant(0.0), types, static_doubles);
                    x87_load_val(out, val, types, static_doubles);
                    out.push(AsmInstr::X87Compare);
                } else {
                    out.push(AsmInstr::Binary(
                        AsmType::Double,
                        AsmBinaryOp::Xor,
                        AsmOperand::Xmm(XmmReg::XMM14),
                        AsmOperand::Xmm(XmmReg::XMM14),
                    ));
                    out.push(AsmInstr::Cmp(
                        t,
                        convert_double_val(val, static_doubles),
                        AsmOperand::Xmm(XmmReg::XMM14),
                    ));
                }
                out.push(AsmInstr::JmpCC(CondCode::P, label.clone()));
                out.push(AsmInstr::JmpCC(CondCode::NE, label.clone()));
            } else {
                out.push(AsmInstr::Cmp(t, AsmOperand::Imm(0), convert_val(val)));
                out.push(AsmInstr::JmpCC(CondCode::NE, label.clone()));
            }
        }
        TackyInstr::Label(label) => {
            out.push(AsmInstr::Label(label.clone()));
        }
        TackyInstr::LoadLabelAddress(label, dst) => {
            out.push(AsmInstr::LoadLabelAddress(label.clone(), convert_val(dst)));
        }
        TackyInstr::FrameAddress { dst } => {
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Reg(Reg::BP),
                convert_val(dst),
            ));
        }
        TackyInstr::BuiltinSetjmp {
            buf,
            dst,
            label,
            end_label,
        } => {
            out.push(AsmInstr::BuiltinSetjmp {
                buf: convert_val(buf),
                dst: convert_val(dst),
                label: label.clone(),
                end_label: end_label.clone(),
            });
        }
        TackyInstr::BuiltinLongjmp { buf, value } => {
            out.push(AsmInstr::BuiltinLongjmp {
                buf: convert_val(buf),
                value: convert_val(value),
            });
        }
        TackyInstr::FunCall {
            name,
            args,
            dst,
            stack_arg_indices,
            memory_arg_blocks,
            struct_arg_groups,
            hfa_arg_groups: _,
            aligned_arg_groups,
            variadic,
            fixed_flat_arg_count: _,
            hidden_return,
            indirect,
        } => {
            let mut ctx = FuncallContext {
                vectors: ctx.vectors,
                array_sizes: ctx.array_sizes,
                types,
                out,
                static_doubles,
                var_struct_tags,
                struct_defs,
                local_function_names,
                variadic: *variadic,
                hidden_return: *hidden_return,
            };
            let call = FuncallArgs {
                name,
                args,
                dst,
                stack_arg_indices,
                memory_arg_blocks,
                struct_arg_groups,
                aligned_arg_groups,
                indirect: *indirect,
            };
            convert_funcall(&call, &mut ctx)?;
        }
    };
    Ok(())
}

struct FuncallContext<'a> {
    types: &'a IndexMap<String, CType>,
    out: &'a mut Vec<AsmInstr>,
    static_doubles: &'a mut Vec<(String, f64)>,
    vectors: &'a IndexMap<String, usize>,
    array_sizes: &'a IndexMap<String, usize>,
    var_struct_tags: &'a HashMap<String, String>,
    struct_defs: &'a IndexMap<String, StructDef>,
    local_function_names: &'a std::collections::HashSet<String>,
    variadic: bool,
    hidden_return: bool,
}

struct FuncallArgs<'a> {
    name: &'a str,
    args: &'a [TackyVal],
    dst: &'a TackyVal,
    stack_arg_indices: &'a std::collections::HashSet<usize>,
    memory_arg_blocks: &'a [(usize, usize, usize)],
    struct_arg_groups: &'a [(usize, usize, Vec<bool>)],
    aligned_arg_groups: &'a [usize],
    indirect: bool,
}

fn convert_funcall(call: &FuncallArgs<'_>, ctx: &mut FuncallContext<'_>) -> Result<(), String> {
    let name = call.name;
    let args = call.args;
    let dst = call.dst;
    let stack_arg_indices = call.stack_arg_indices;
    let memory_arg_blocks = call.memory_arg_blocks;
    let struct_arg_groups = call.struct_arg_groups;
    let indirect = call.indirect;
    let types = ctx.types;
    let out = &mut *ctx.out;
    let static_doubles = &mut *ctx.static_doubles;
    let var_struct_tags = ctx.var_struct_tags;
    let struct_defs = ctx.struct_defs;
    let mut memory_blocks: std::collections::HashMap<usize, (usize, usize)> =
        std::collections::HashMap::with_capacity(memory_arg_blocks.len());
    for (index, size, align) in memory_arg_blocks {
        memory_blocks.insert(*index, (*size, *align));
    }

    {
        // Pre-compute which args must go on stack due to struct group overflow
        let mut force_stack_args: std::collections::HashSet<usize> =
            std::collections::HashSet::with_capacity(args.len());
        {
            let mut sim_int = 0usize;
            let mut sim_xmm = 0usize;
            for (arg_idx, arg) in args.iter().enumerate() {
                if memory_blocks.contains_key(&arg_idx) {
                    continue;
                }
                if stack_arg_indices.contains(&arg_idx) {
                    force_stack_args.insert(arg_idx);
                    continue;
                }
                let group = struct_arg_groups.iter().find(|(start, count, _)| {
                    arg_idx >= *start && arg_idx.saturating_sub(*start) < *count
                });
                if let Some((start, count, is_sse_vec)) = group {
                    if arg_idx == *start {
                        let int_needed: usize =
                            is_sse_vec.iter().filter(|&&is_sse| !is_sse).count();
                        let sse_needed: usize = is_sse_vec.iter().filter(|&&is_sse| is_sse).count();
                        if sim_int + int_needed <= 6 && sim_xmm + sse_needed <= 8 {
                            sim_int += int_needed;
                            sim_xmm += sse_needed;
                        } else {
                            for j in *start..start.saturating_add(*count).min(args.len()) {
                                force_stack_args.insert(j);
                            }
                        }
                    }
                    continue;
                }
                let t = val_type(arg, types);
                if vector_size(arg, ctx.vectors).is_some() {
                    sim_xmm = (sim_xmm + 1).min(8);
                } else if t == AsmType::LongDouble {
                    force_stack_args.insert(arg_idx);
                } else if matches!(t, AsmType::Float | AsmType::Double) {
                    if sim_xmm < 8 {
                        sim_xmm += 1;
                    }
                } else if t == AsmType::Octword {
                    // A 128-bit scalar takes two integer registers, or goes
                    // entirely on the stack if fewer than two remain.
                    if sim_int + 1 < 6 {
                        sim_int += 2;
                    }
                } else {
                    if sim_int < 6 {
                        sim_int += 1;
                    }
                }
            }
        }

        enum StackArg<'a> {
            Scalar(&'a TackyVal),
            /// First eightbyte of a structure aligned to 16 bytes.
            AlignedScalar(&'a TackyVal),
            WideScalar(&'a TackyVal),
            LongDouble(&'a TackyVal),
            MemoryBlock {
                src_ptr: &'a TackyVal,
                size: usize,
                align: usize,
            },
        }

        impl StackArg<'_> {
            fn layout(&self) -> Result<StackArgLayout, String> {
                match self {
                    StackArg::Scalar(_) => Ok(StackArgLayout::for_scalar(AsmType::Quadword)),
                    StackArg::AlignedScalar(_) => Ok(StackArgLayout { align: 16, size: 8 }),
                    StackArg::WideScalar(_) => Ok(StackArgLayout::for_scalar(AsmType::Octword)),
                    StackArg::LongDouble(_) => Ok(StackArgLayout::for_scalar(AsmType::LongDouble)),
                    StackArg::MemoryBlock { size, align, .. } => {
                        StackArgLayout::for_memory_block(*size, *align)
                    }
                }
            }
        }

        // Classify args into int regs, xmm regs, and stack
        let mut int_reg_args = Vec::with_capacity(args.len().min(ARG_REGISTERS.len()));
        let mut wide_int_reg_args = Vec::with_capacity(args.len() / 2);
        let mut xmm_reg_args = Vec::with_capacity(args.len().min(ARG_SSE_REGISTERS));
        let mut stack_args_list = Vec::with_capacity(args.len());
        let mut int_idx = 0usize;
        let mut xmm_idx = 0usize;

        for (arg_idx, arg) in args.iter().enumerate() {
            if let Some((size, align)) = memory_blocks.get(&arg_idx).copied() {
                stack_args_list.push(StackArg::MemoryBlock {
                    src_ptr: arg,
                    size,
                    align,
                });
                continue;
            }
            if force_stack_args.contains(&arg_idx) {
                stack_args_list.push(match val_type(arg, types) {
                    AsmType::LongDouble => StackArg::LongDouble(arg),
                    AsmType::Octword => StackArg::WideScalar(arg),
                    _ if call.aligned_arg_groups.contains(&arg_idx) => StackArg::AlignedScalar(arg),
                    _ => StackArg::Scalar(arg),
                });
                continue;
            }
            let t = val_type(arg, types);
            if let Some(size) = vector_size(arg, ctx.vectors) {
                if xmm_idx < 8 {
                    xmm_reg_args.push((xmm_idx, arg));
                    xmm_idx += 1;
                } else if size == 16 {
                    stack_args_list.push(StackArg::WideScalar(arg));
                } else {
                    stack_args_list.push(StackArg::Scalar(arg));
                }
            } else if t == AsmType::LongDouble {
                stack_args_list.push(StackArg::LongDouble(arg));
            } else if matches!(t, AsmType::Float | AsmType::Double) {
                if xmm_idx < 8 {
                    xmm_reg_args.push((xmm_idx, arg));
                    xmm_idx += 1;
                } else {
                    stack_args_list.push(StackArg::Scalar(arg));
                }
            } else if t == AsmType::Octword {
                if int_idx + 1 < 6 {
                    wide_int_reg_args.push((int_idx, arg));
                    int_idx += 2;
                } else {
                    stack_args_list.push(StackArg::WideScalar(arg));
                }
            } else {
                if int_idx < 6 {
                    int_reg_args.push((int_idx, arg));
                    int_idx += 1;
                } else {
                    stack_args_list.push(StackArg::Scalar(arg));
                }
            }
        }

        let mut stack_bytes = 0usize;
        for item in &stack_args_list {
            let layout = item.layout()?;
            let start = layout.place_at(stack_bytes)?;
            stack_bytes = start
                .checked_add(layout.size)
                .ok_or_else(|| "x86-64 outgoing stack argument size overflow".to_string())?;
        }
        let padding = if !stack_bytes.is_multiple_of(16) {
            8
        } else {
            0
        };
        let outgoing_bytes = stack_bytes
            .checked_add(padding)
            .ok_or_else(|| "x86-64 outgoing stack argument size overflow".to_string())?;
        if outgoing_bytes > 0 {
            out.push(AsmInstr::AllocateStack(
                i64::try_from(outgoing_bytes)
                    .map_err(|_| "x86-64 outgoing stack argument size overflow".to_string())?,
            ));
            let mut stack_offset = 0i32;
            for item in &stack_args_list {
                let layout = item.layout()?;
                stack_offset = layout
                    .place_at(
                        usize::try_from(stack_offset)
                            .map_err(|_| "x86-64 stack argument offset overflow".to_string())?,
                    )?
                    .try_into()
                    .map_err(|_| "x86-64 stack argument offset overflow".to_string())?;
                match item {
                    StackArg::Scalar(arg) | StackArg::AlignedScalar(arg) => {
                        let t = val_type(arg, types);
                        if t == AsmType::Double {
                            let src = convert_double_val(arg, static_doubles);
                            out.push(AsmInstr::Mov(t, src, AsmOperand::StackArg(stack_offset)));
                        } else {
                            out.push(AsmInstr::Mov(
                                t,
                                convert_val(arg),
                                AsmOperand::StackArg(stack_offset),
                            ));
                        }
                        stack_offset = stack_offset
                            .checked_add(
                                i32::try_from(layout.size).map_err(|_| {
                                    "x86-64 stack argument offset overflow".to_string()
                                })?,
                            )
                            .ok_or_else(|| "x86-64 stack argument offset overflow".to_string())?;
                    }
                    StackArg::WideScalar(arg) => {
                        if matches!(arg, TackyVal::Var(name) if types.get(name) == Some(&CType::Vector128))
                        {
                            out.push(AsmInstr::Mov(
                                AsmType::LongDouble,
                                convert_val(arg),
                                AsmOperand::StackArg(stack_offset),
                            ));
                        } else {
                            let (low, high) = i128_part_operands(arg)?;
                            emit_i128_parts_to_operands(
                                out,
                                low,
                                high,
                                AsmOperand::StackArg(stack_offset),
                                AsmOperand::StackArg(stack_offset.checked_add(8).ok_or_else(
                                    || "x86-64 stack argument offset overflow".to_string(),
                                )?),
                            );
                        }
                        stack_offset = stack_offset
                            .checked_add(
                                i32::try_from(layout.size).map_err(|_| {
                                    "x86-64 stack argument offset overflow".to_string()
                                })?,
                            )
                            .ok_or_else(|| "x86-64 stack argument offset overflow".to_string())?;
                    }
                    StackArg::LongDouble(arg) => {
                        x87_load_val(out, arg, types, static_doubles);
                        out.push(AsmInstr::X87Store(AsmOperand::StackArg(stack_offset)));
                        stack_offset = stack_offset
                            .checked_add(
                                i32::try_from(layout.size).map_err(|_| {
                                    "x86-64 stack argument offset overflow".to_string()
                                })?,
                            )
                            .ok_or_else(|| "x86-64 stack argument offset overflow".to_string())?;
                    }
                    StackArg::MemoryBlock { src_ptr, size, .. } => {
                        out.push(AsmInstr::CopyToStackArg {
                            src_ptr: convert_val(src_ptr),
                            dst_offset: stack_offset,
                            size: *size,
                        });
                        stack_offset = stack_offset
                            .checked_add(
                                i32::try_from(layout.size).map_err(|_| {
                                    "x86-64 stack argument offset overflow".to_string()
                                })?,
                            )
                            .ok_or_else(|| "x86-64 stack argument offset overflow".to_string())?;
                    }
                }
            }
        }
        // Move int register args
        for (i, arg) in &int_reg_args {
            let t = val_type(arg, types);
            // For constants going into registers: use Quadword when value is negative
            // (movl zero-extends, which changes the meaning of negative values)
            let t = match arg {
                TackyVal::Constant(v) if *v < 0 && t == AsmType::Longword => AsmType::Quadword,
                _ => t,
            };
            out.push(AsmInstr::Mov(
                t,
                convert_val(arg),
                AsmOperand::Reg(ARG_REGISTERS[*i]),
            ));
        }
        for (i, arg) in &wide_int_reg_args {
            let (low, high) = i128_part_operands(arg)?;
            emit_i128_parts_to_operands(
                out,
                low,
                high,
                AsmOperand::Reg(ARG_REGISTERS[*i]),
                AsmOperand::Reg(ARG_REGISTERS[*i + 1]),
            );
        }
        // Move xmm register args
        for (i, arg) in &xmm_reg_args {
            let t = vector_size(arg, ctx.vectors)
                .map(vector_move)
                .unwrap_or_else(|| val_type(arg, types));
            let src = convert_double_val(arg, static_doubles);
            out.push(AsmInstr::Mov(
                t,
                src,
                AsmOperand::Xmm(XMM_ARG_REGISTERS[*i]),
            ));
        }

        if indirect {
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Pseudo(name.to_string()),
                AsmOperand::Reg(Reg::R10),
            ));
        }
        if ctx.variadic {
            out.push(AsmInstr::X86SetVarargsXmmCount(xmm_reg_args.len()));
        }
        out.push(AsmInstr::Call(
            name.to_string(),
            int_idx,
            xmm_reg_args.len(),
            indirect,
            !indirect && ctx.local_function_names.contains(name),
        ));
        let bytes_to_dealloc = i64::try_from(outgoing_bytes)
            .map_err(|_| "x86-64 outgoing stack argument size overflow".to_string())?;
        if bytes_to_dealloc > 0 {
            out.push(AsmInstr::DeallocateStack(bytes_to_dealloc));
        }
        if ctx.hidden_return {
            return Ok(());
        }
        if let Some(size) = vector_size(dst, ctx.vectors) {
            out.push(AsmInstr::Mov(
                vector_move(size),
                AsmOperand::Xmm(XmmReg::XMM0),
                convert_val(dst),
            ));
            return Ok(());
        }
        let ret_t = val_type(dst, types);
        // Check if return value is a struct
        if let TackyVal::Var(ref dst_name) = dst {
            if types.get(dst_name).copied() == Some(CType::Struct) {
                if let Some(classes) = get_struct_classes(dst_name, var_struct_tags, struct_defs) {
                    let mut int_ret_idx = 0;
                    let mut sse_ret_idx = 0;
                    let int_ret_regs = [Reg::AX, Reg::DX];
                    let sse_ret_regs = [XmmReg::XMM0, XmmReg::XMM1];
                    for (eb_idx, class) in classes.iter().enumerate() {
                        let eb_offset = (eb_idx * 8) as i32;
                        match class {
                            ParamClass::Sse if sse_ret_idx < 2 => {
                                out.push(AsmInstr::Mov(
                                    AsmType::Double,
                                    AsmOperand::Xmm(sse_ret_regs[sse_ret_idx]),
                                    AsmOperand::PseudoMem(dst_name.clone(), eb_offset),
                                ));
                                sse_ret_idx += 1;
                            }
                            ParamClass::Integer if int_ret_idx < 2 => {
                                out.push(AsmInstr::Mov(
                                    AsmType::Quadword,
                                    AsmOperand::Reg(int_ret_regs[int_ret_idx]),
                                    AsmOperand::PseudoMem(dst_name.clone(), eb_offset),
                                ));
                                int_ret_idx += 1;
                            }
                            _ => {}
                        }
                    }
                    return Ok(());
                }
            }
        }
        if let Some(name) = x87_pair(dst, types, ctx.array_sizes) {
            for offset in [0, 16] {
                out.push(AsmInstr::X87Store(AsmOperand::PseudoMem(
                    name.clone(),
                    offset,
                )));
            }
        } else if ret_t == AsmType::LongDouble {
            out.push(AsmInstr::X87Store(convert_val(dst)));
        } else if matches!(ret_t, AsmType::Float | AsmType::Double) {
            out.push(AsmInstr::Mov(
                ret_t,
                AsmOperand::Xmm(XmmReg::XMM0),
                convert_val(dst),
            ));
        } else if ret_t == AsmType::Octword {
            let dst_op = convert_val(dst);
            out.push(AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Reg(Reg::AX),
                low64_operand(dst_op.clone()).unwrap_or_else(|_| convert_val(dst)),
            ));
            if let Ok(high) = high64_operand(dst_op) {
                out.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::DX),
                    high,
                ));
            }
        } else {
            out.push(AsmInstr::Mov(
                ret_t,
                AsmOperand::Reg(Reg::AX),
                convert_val(dst),
            ));
        }
    }
    Ok(())
}

struct BinaryContext<'a> {
    types: &'a IndexMap<String, CType>,
    out: &'a mut Vec<AsmInstr>,
    static_doubles: &'a mut Vec<(String, f64)>,
    static_floats: &'a mut Vec<(String, f32)>,
    label_counter: &'a mut usize,
    function_name: &'a str,
}

fn emit_i128_negative_power_of_two_multiply(
    multiplicand: &TackyVal,
    amount: i64,
    dst: &TackyVal,
    ctx: &mut BinaryContext<'_>,
) -> Result<(), String> {
    let count = TackyVal::Constant(amount);
    convert_binary(&TackyBinaryOp::ShiftLeft, multiplicand, &count, dst, ctx)?;
    emit_i128_negate(ctx.out, dst)
}

fn convert_binary(
    op: &TackyBinaryOp,
    left: &TackyVal,
    right: &TackyVal,
    dst: &TackyVal,
    ctx: &mut BinaryContext<'_>,
) -> Result<(), String> {
    let types = ctx.types;
    let out = &mut *ctx.out;
    let static_doubles = &mut *ctx.static_doubles;
    let static_floats = &mut *ctx.static_floats;
    let left_ctype = match left {
        TackyVal::Var(n) => types.get(n).copied().unwrap_or(CType::Int),
        TackyVal::Constant(_) => CType::Int,
        TackyVal::Int128Constant(_) => CType::Int128,
        TackyVal::UInt128Constant(_) => CType::UInt128,
        TackyVal::DoubleConstant(_) => CType::Double,
    };
    let right_ctype = match right {
        TackyVal::Var(n) => types.get(n).copied().unwrap_or(CType::Int),
        TackyVal::Constant(_) => CType::Int,
        TackyVal::Int128Constant(_) => CType::Int128,
        TackyVal::UInt128Constant(_) => CType::UInt128,
        TackyVal::DoubleConstant(_) => CType::Double,
    };
    let is_unsigned = !left_ctype.is_signed()
        || !right_ctype.is_signed()
        || left_ctype.is_floating()
        || right_ctype.is_floating();

    if let Some(cc) = is_comparison(op, is_unsigned) {
        let var_type = |v: &TackyVal| -> Option<AsmType> {
            match v {
                TackyVal::Var(n) => Some(match types.get(n).copied().unwrap_or(CType::Int) {
                    CType::Long | CType::ULong | CType::Pointer => AsmType::Quadword,
                    CType::Int128 | CType::UInt128 => AsmType::Octword,
                    CType::Float => AsmType::Float,
                    CType::Double => AsmType::Double,
                    CType::LongDouble => AsmType::LongDouble,
                    _ => AsmType::Longword,
                }),
                TackyVal::DoubleConstant(_) => Some(AsmType::Double),
                _ => None,
            }
        };
        let cmp_type = match (var_type(left), var_type(right)) {
            (Some(AsmType::Double), _) | (_, Some(AsmType::Double)) => AsmType::Double,
            (Some(AsmType::Float), _) | (_, Some(AsmType::Float)) => AsmType::Float,
            (Some(AsmType::Quadword), _) | (_, Some(AsmType::Quadword)) => AsmType::Quadword,
            (Some(t), _) => t,
            (_, Some(t)) => t,
            _ => {
                let lt = val_type(left, types);
                let rt = val_type(right, types);
                if lt == AsmType::Quadword || rt == AsmType::Quadword {
                    AsmType::Quadword
                } else {
                    AsmType::Longword
                }
            }
        };
        // An implicit _Bool conversion can write a one-byte spill slot.
        // Clearing a full int before setcc would corrupt the adjacent local.
        let result_type = val_type(dst, types);
        if cmp_type == AsmType::LongDouble {
            x87_load_val(out, right, types, static_doubles);
            x87_load_val(out, left, types, static_doubles);
            out.push(AsmInstr::X87Compare);
        } else if cmp_type == AsmType::Octword {
            if !is_unsigned {
                let (value, condition) = if i128_constant_is_zero(right) {
                    match op {
                        TackyBinaryOp::LessThan => (Some(left), Some(CondCode::L)),
                        TackyBinaryOp::GreaterEqual => (Some(left), Some(CondCode::GE)),
                        _ => (None, None),
                    }
                } else if i128_constant_is_zero(left) {
                    match op {
                        TackyBinaryOp::GreaterThan => (Some(right), Some(CondCode::L)),
                        TackyBinaryOp::LessEqual => (Some(right), Some(CondCode::GE)),
                        _ => (None, None),
                    }
                } else {
                    (None, None)
                };
                if let (Some(value), Some(condition)) = (value, condition) {
                    let (_, high) = i128_part_operands(value)?;
                    out.push(AsmInstr::Cmp(AsmType::Quadword, AsmOperand::Imm(0), high));
                    out.push(AsmInstr::Mov(
                        result_type,
                        AsmOperand::Imm(0),
                        convert_val(dst),
                    ));
                    out.push(AsmInstr::SetCC(condition, convert_val(dst)));
                    return Ok(());
                }
            }
            if is_unsigned && i128_constant_is_zero(right) {
                match op {
                    TackyBinaryOp::LessThan | TackyBinaryOp::GreaterEqual => {
                        out.push(AsmInstr::Mov(
                            result_type,
                            AsmOperand::Imm(if matches!(op, TackyBinaryOp::GreaterEqual) {
                                1
                            } else {
                                0
                            }),
                            convert_val(dst),
                        ));
                        return Ok(());
                    }
                    TackyBinaryOp::GreaterThan | TackyBinaryOp::LessEqual => {
                        emit_i128_zero_cmp(out, left)?;
                        out.push(AsmInstr::Mov(
                            result_type,
                            AsmOperand::Imm(0),
                            convert_val(dst),
                        ));
                        out.push(AsmInstr::SetCC(
                            if matches!(op, TackyBinaryOp::GreaterThan) {
                                CondCode::NE
                            } else {
                                CondCode::E
                            },
                            convert_val(dst),
                        ));
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if is_unsigned && i128_constant_is_zero(left) {
                match op {
                    TackyBinaryOp::GreaterThan | TackyBinaryOp::LessEqual => {
                        out.push(AsmInstr::Mov(
                            result_type,
                            AsmOperand::Imm(if matches!(op, TackyBinaryOp::LessEqual) {
                                1
                            } else {
                                0
                            }),
                            convert_val(dst),
                        ));
                        return Ok(());
                    }
                    TackyBinaryOp::GreaterEqual | TackyBinaryOp::LessThan => {
                        emit_i128_zero_cmp(out, right)?;
                        out.push(AsmInstr::Mov(
                            result_type,
                            AsmOperand::Imm(0),
                            convert_val(dst),
                        ));
                        out.push(AsmInstr::SetCC(
                            if matches!(op, TackyBinaryOp::GreaterEqual) {
                                CondCode::E
                            } else {
                                CondCode::NE
                            },
                            convert_val(dst),
                        ));
                        return Ok(());
                    }
                    _ => {}
                }
            }
            if matches!(op, TackyBinaryOp::Equal | TackyBinaryOp::NotEqual)
                && (i128_constant_is_zero(left) || i128_constant_is_zero(right))
            {
                let value = if i128_constant_is_zero(left) {
                    right
                } else {
                    left
                };
                emit_i128_zero_cmp(out, value)?;
                out.push(AsmInstr::Mov(
                    result_type,
                    AsmOperand::Imm(0),
                    convert_val(dst),
                ));
                out.push(AsmInstr::SetCC(cc, convert_val(dst)));
                return Ok(());
            }
            let (left_low, left_high) = i128_part_operands(left)?;
            let (right_low, right_high) = i128_part_operands(right)?;
            let dst_op = convert_val(dst);
            let base = *ctx.label_counter;
            *ctx.label_counter += 1;
            let true_label = format!("i128_cmp_true.{}.{}", ctx.function_name, base);
            let low_label = format!("i128_cmp_low.{}.{}", ctx.function_name, base);
            let end_label = format!("i128_cmp_end.{}.{}", ctx.function_name, base);
            out.push(AsmInstr::Mov(
                result_type,
                AsmOperand::Imm(0),
                dst_op.clone(),
            ));
            if matches!(op, TackyBinaryOp::Equal | TackyBinaryOp::NotEqual) {
                // Equality depends on both halves; ordering comparisons can decide
                // from the high half before falling through to the low half.
                out.push(AsmInstr::Cmp(AsmType::Quadword, right_high, left_high));
                if matches!(op, TackyBinaryOp::Equal) {
                    out.push(AsmInstr::JmpCC(CondCode::NE, end_label.clone()));
                    out.push(AsmInstr::Cmp(AsmType::Quadword, right_low, left_low));
                    out.push(AsmInstr::JmpCC(CondCode::NE, end_label.clone()));
                } else {
                    out.push(AsmInstr::JmpCC(CondCode::NE, true_label.clone()));
                    out.push(AsmInstr::Cmp(AsmType::Quadword, right_low, left_low));
                    out.push(AsmInstr::JmpCC(CondCode::NE, true_label.clone()));
                    out.push(AsmInstr::Jmp(end_label.clone()));
                }
                out.push(AsmInstr::Label(true_label));
                out.push(AsmInstr::Mov(result_type, AsmOperand::Imm(1), dst_op));
                out.push(AsmInstr::Label(end_label));
                return Ok(());
            }
            let (high_true, high_false, low_true) = match op {
                TackyBinaryOp::LessThan => {
                    if is_unsigned {
                        (CondCode::B, CondCode::A, CondCode::B)
                    } else {
                        (CondCode::L, CondCode::G, CondCode::B)
                    }
                }
                TackyBinaryOp::LessEqual => {
                    if is_unsigned {
                        (CondCode::B, CondCode::A, CondCode::BE)
                    } else {
                        (CondCode::L, CondCode::G, CondCode::BE)
                    }
                }
                TackyBinaryOp::GreaterThan => {
                    if is_unsigned {
                        (CondCode::A, CondCode::B, CondCode::A)
                    } else {
                        (CondCode::G, CondCode::L, CondCode::A)
                    }
                }
                TackyBinaryOp::GreaterEqual => {
                    if is_unsigned {
                        (CondCode::A, CondCode::B, CondCode::AE)
                    } else {
                        (CondCode::G, CondCode::L, CondCode::AE)
                    }
                }
                _ => return Err(format!("unsupported x86-64 i128 comparison op: {:?}", op)),
            };
            out.push(AsmInstr::Cmp(AsmType::Quadword, right_high, left_high));
            out.push(AsmInstr::JmpCC(high_true, true_label.clone()));
            out.push(AsmInstr::JmpCC(high_false, end_label.clone()));
            out.push(AsmInstr::Label(low_label.clone()));
            out.push(AsmInstr::Cmp(AsmType::Quadword, right_low, left_low));
            out.push(AsmInstr::JmpCC(low_true, true_label.clone()));
            out.push(AsmInstr::Jmp(end_label.clone()));
            out.push(AsmInstr::Label(true_label));
            out.push(AsmInstr::Mov(result_type, AsmOperand::Imm(1), dst_op));
            out.push(AsmInstr::Label(end_label));
            return Ok(());
        }
        if cmp_type == AsmType::LongDouble {
        } else if matches!(cmp_type, AsmType::Float | AsmType::Double) {
            let l = convert_floating_val(cmp_type, left, static_doubles, static_floats);
            let r = convert_floating_val(cmp_type, right, static_doubles, static_floats);
            out.push(AsmInstr::Cmp(cmp_type, r, l));
        } else {
            let r = promoted_cmp_operand(out, right, cmp_type, Reg::R10, types);
            let l = promoted_cmp_operand(out, left, cmp_type, Reg::R11, types);
            out.push(AsmInstr::Cmp(cmp_type, r, l));
        }
        if matches!(
            cmp_type,
            AsmType::Float | AsmType::Double | AsmType::LongDouble
        ) {
            emit_float_comparison_result(out, op, convert_val(dst), result_type);
        } else {
            out.push(AsmInstr::Mov(
                result_type,
                AsmOperand::Imm(0),
                convert_val(dst),
            ));
            out.push(AsmInstr::SetCC(cc, convert_val(dst)));
        }
        Ok(())
    } else {
        let t = val_type(dst, types);
        if t == AsmType::LongDouble {
            let asm_op = match op {
                TackyBinaryOp::Add => AsmX87BinaryOp::Add,
                TackyBinaryOp::Sub => AsmX87BinaryOp::Sub,
                TackyBinaryOp::Mul => AsmX87BinaryOp::Mul,
                TackyBinaryOp::Div => AsmX87BinaryOp::Div,
                _ => return Err(format!("Unsupported long double binary op: {:?}", op)),
            };
            x87_load_val(out, left, types, static_doubles);
            x87_load_val(out, right, types, static_doubles);
            out.push(AsmInstr::X87Binary(asm_op));
            out.push(AsmInstr::X87Store(convert_val(dst)));
        } else if matches!(t, AsmType::Float | AsmType::Double) {
            let asm_op = match op {
                TackyBinaryOp::Add => AsmBinaryOp::Add,
                TackyBinaryOp::Sub => AsmBinaryOp::Sub,
                TackyBinaryOp::Mul => AsmBinaryOp::Mul,
                _ => return Err(format!("Unsupported floating binary op: {:?}", op)),
            };
            let l = convert_floating_val(t, left, static_doubles, static_floats);
            let r = convert_floating_val(t, right, static_doubles, static_floats);
            out.push(AsmInstr::Mov(t, l, convert_val(dst)));
            out.push(AsmInstr::Binary(t, asm_op, r, convert_val(dst)));
        } else if t == AsmType::Octword {
            match op {
                TackyBinaryOp::Add
                | TackyBinaryOp::Sub
                | TackyBinaryOp::Mul
                | TackyBinaryOp::BitwiseAnd
                | TackyBinaryOp::BitwiseOr
                | TackyBinaryOp::BitwiseXor
                | TackyBinaryOp::ShiftLeft
                | TackyBinaryOp::ShiftRight => {
                    let dst_op = convert_val(dst);
                    if matches!(op, TackyBinaryOp::ShiftLeft) {
                        let Some(amount) = i128_constant_shift_amount(right) else {
                            let mut labels = LabelContext {
                                function_name: ctx.function_name,
                                counter: ctx.label_counter,
                            };
                            emit_i128_variable_shift(
                                out,
                                &mut labels,
                                op,
                                left,
                                right,
                                dst,
                                types,
                            )?;
                            return Ok(());
                        };
                        if !(0..128).contains(&amount) {
                            let mut labels = LabelContext {
                                function_name: ctx.function_name,
                                counter: ctx.label_counter,
                            };
                            emit_i128_variable_shift(
                                out,
                                &mut labels,
                                op,
                                left,
                                right,
                                dst,
                                types,
                            )?;
                            return Ok(());
                        }
                        emit_i128_copy(out, left, dst)?;
                        if amount == 0 {
                            return Ok(());
                        }
                        if amount == 64 {
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                low64_operand(dst_op.clone())?,
                                high64_operand(dst_op.clone())?,
                            ));
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                AsmOperand::Imm(0),
                                low64_operand(dst_op)?,
                            ));
                            return Ok(());
                        }
                        if (65..128).contains(&amount) {
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                low64_operand(dst_op.clone())?,
                                high64_operand(dst_op.clone())?,
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Sal,
                                AsmOperand::Imm(amount - 64),
                                high64_operand(dst_op.clone())?,
                            ));
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                AsmOperand::Imm(0),
                                low64_operand(dst_op)?,
                            ));
                            return Ok(());
                        }
                        if (1..64).contains(&amount) {
                            let dst_low = low64_operand(dst_op.clone())?;
                            let dst_high = high64_operand(dst_op.clone())?;
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                dst_low.clone(),
                                AsmOperand::Reg(Reg::R10),
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Sal,
                                AsmOperand::Imm(amount),
                                dst_high.clone(),
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Shr,
                                AsmOperand::Imm(64 - amount),
                                AsmOperand::Reg(Reg::R10),
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Or,
                                AsmOperand::Reg(Reg::R10),
                                dst_high,
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Sal,
                                AsmOperand::Imm(amount),
                                dst_low,
                            ));
                            return Ok(());
                        }
                        return Err(format!(
                            "internal error: unhandled 128-bit left shift amount: {}",
                            amount
                        ));
                    }
                    if matches!(op, TackyBinaryOp::ShiftRight) {
                        let Some(amount) = i128_constant_shift_amount(right) else {
                            let mut labels = LabelContext {
                                function_name: ctx.function_name,
                                counter: ctx.label_counter,
                            };
                            emit_i128_variable_shift(
                                out,
                                &mut labels,
                                op,
                                left,
                                right,
                                dst,
                                types,
                            )?;
                            return Ok(());
                        };
                        if !(0..128).contains(&amount) {
                            let mut labels = LabelContext {
                                function_name: ctx.function_name,
                                counter: ctx.label_counter,
                            };
                            emit_i128_variable_shift(
                                out,
                                &mut labels,
                                op,
                                left,
                                right,
                                dst,
                                types,
                            )?;
                            return Ok(());
                        }
                        emit_i128_copy(out, left, dst)?;
                        let dst_low = low64_operand(dst_op.clone())?;
                        let dst_high = high64_operand(dst_op.clone())?;
                        let high_shift = if is_unsigned {
                            AsmBinaryOp::Shr
                        } else {
                            AsmBinaryOp::Sar
                        };
                        if amount == 0 {
                            return Ok(());
                        }
                        if amount == 64 {
                            out.push(AsmInstr::Mov(AsmType::Quadword, dst_high.clone(), dst_low));
                            let fill = if is_unsigned {
                                AsmOperand::Imm(0)
                            } else {
                                out.push(AsmInstr::Mov(
                                    AsmType::Quadword,
                                    dst_high.clone(),
                                    AsmOperand::Reg(Reg::R10),
                                ));
                                out.push(AsmInstr::Binary(
                                    AsmType::Quadword,
                                    AsmBinaryOp::Sar,
                                    AsmOperand::Imm(63),
                                    AsmOperand::Reg(Reg::R10),
                                ));
                                AsmOperand::Reg(Reg::R10)
                            };
                            out.push(AsmInstr::Mov(AsmType::Quadword, fill, dst_high));
                            return Ok(());
                        }
                        if (65..128).contains(&amount) {
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                dst_high.clone(),
                                dst_low.clone(),
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                high_shift.clone(),
                                AsmOperand::Imm(amount - 64),
                                dst_low,
                            ));
                            if is_unsigned {
                                out.push(AsmInstr::Mov(
                                    AsmType::Quadword,
                                    AsmOperand::Imm(0),
                                    dst_high,
                                ));
                            } else {
                                out.push(AsmInstr::Binary(
                                    AsmType::Quadword,
                                    AsmBinaryOp::Sar,
                                    AsmOperand::Imm(63),
                                    dst_high,
                                ));
                            }
                            return Ok(());
                        }
                        if (1..64).contains(&amount) {
                            out.push(AsmInstr::Mov(
                                AsmType::Quadword,
                                dst_high.clone(),
                                AsmOperand::Reg(Reg::R10),
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Shr,
                                AsmOperand::Imm(amount),
                                dst_low.clone(),
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Sal,
                                AsmOperand::Imm(64 - amount),
                                AsmOperand::Reg(Reg::R10),
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                AsmBinaryOp::Or,
                                AsmOperand::Reg(Reg::R10),
                                dst_low,
                            ));
                            out.push(AsmInstr::Binary(
                                AsmType::Quadword,
                                high_shift,
                                AsmOperand::Imm(amount),
                                dst_high,
                            ));
                            return Ok(());
                        }
                        return Err(format!(
                            "internal error: unhandled 128-bit right shift amount: {}",
                            amount
                        ));
                    }
                    if matches!(op, TackyBinaryOp::Add) {
                        if i128_constant_is_zero(left) {
                            emit_i128_copy(out, right, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_zero(right) {
                            emit_i128_copy(out, left, dst)?;
                            return Ok(());
                        }
                    }
                    if matches!(op, TackyBinaryOp::Sub) {
                        if i128_constant_is_zero(right) {
                            emit_i128_copy(out, left, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_zero(left) {
                            emit_i128_copy(out, right, dst)?;
                            emit_i128_negate(out, dst)?;
                            return Ok(());
                        }
                    }
                    if matches!(op, TackyBinaryOp::Mul) {
                        if let Some(amount) = i128_constant_power_of_two_shift(left) {
                            let count = TackyVal::Constant(amount);
                            convert_binary(&TackyBinaryOp::ShiftLeft, right, &count, dst, ctx)?;
                            return Ok(());
                        }
                        if let Some(amount) = i128_constant_power_of_two_shift(right) {
                            let count = TackyVal::Constant(amount);
                            convert_binary(&TackyBinaryOp::ShiftLeft, left, &count, dst, ctx)?;
                            return Ok(());
                        }
                        if let Some(amount) = i128_constant_negative_power_of_two_shift(left) {
                            emit_i128_negative_power_of_two_multiply(right, amount, dst, ctx)?;
                            return Ok(());
                        }
                        if let Some(amount) = i128_constant_negative_power_of_two_shift(right) {
                            emit_i128_negative_power_of_two_multiply(left, amount, dst, ctx)?;
                            return Ok(());
                        }
                        if i128_constant_is_zero(left) || i128_constant_is_zero(right) {
                            emit_i128_zero(out, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_one(left) {
                            emit_i128_copy(out, right, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_one(right) {
                            emit_i128_copy(out, left, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_all_ones(left) {
                            emit_i128_copy(out, right, dst)?;
                            emit_i128_negate(out, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_all_ones(right) {
                            emit_i128_copy(out, left, dst)?;
                            emit_i128_negate(out, dst)?;
                            return Ok(());
                        }
                    }
                    if matches!(op, TackyBinaryOp::BitwiseAnd) {
                        if i128_constant_is_zero(left) || i128_constant_is_zero(right) {
                            emit_i128_zero(out, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_all_ones(left) {
                            emit_i128_copy(out, right, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_all_ones(right) {
                            emit_i128_copy(out, left, dst)?;
                            return Ok(());
                        }
                    }
                    if matches!(op, TackyBinaryOp::BitwiseOr | TackyBinaryOp::BitwiseXor) {
                        if i128_constant_is_zero(left) {
                            emit_i128_copy(out, right, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_zero(right) {
                            emit_i128_copy(out, left, dst)?;
                            return Ok(());
                        }
                    }

                    if matches!(op, TackyBinaryOp::BitwiseOr)
                        && (i128_constant_is_all_ones(left) || i128_constant_is_all_ones(right))
                    {
                        emit_i128_parts_to_operands(
                            out,
                            AsmOperand::Imm(-1),
                            AsmOperand::Imm(-1),
                            low64_operand(dst_op.clone())?,
                            high64_operand(dst_op.clone())?,
                        );
                        return Ok(());
                    }
                    if matches!(op, TackyBinaryOp::BitwiseXor) {
                        if i128_constant_is_all_ones(left) {
                            emit_i128_copy(out, right, dst)?;
                            emit_i128_not(out, dst)?;
                            return Ok(());
                        }
                        if i128_constant_is_all_ones(right) {
                            emit_i128_copy(out, left, dst)?;
                            emit_i128_not(out, dst)?;
                            return Ok(());
                        }
                    }

                    emit_i128_copy(out, left, dst)?;
                    let (right_low, right_high) = i128_part_operands(right)?;
                    if matches!(op, TackyBinaryOp::Mul) {
                        let left_low = low64_operand(dst_op.clone())?;
                        let left_high = high64_operand(dst_op.clone())?;
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            left_low.clone(),
                            AsmOperand::Reg(Reg::R10),
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            left_high.clone(),
                            AsmOperand::Reg(Reg::R11),
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            AsmOperand::Reg(Reg::R10),
                            AsmOperand::Reg(Reg::AX),
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            right_low.clone(),
                            AsmOperand::Reg(Reg::DX),
                        ));
                        out.push(AsmInstr::MulFull(
                            AsmType::Quadword,
                            AsmOperand::Reg(Reg::DX),
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            AsmOperand::Reg(Reg::AX),
                            left_low,
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            AsmOperand::Reg(Reg::DX),
                            left_high.clone(),
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            right_high,
                            AsmOperand::Reg(Reg::DX),
                        ));
                        out.push(AsmInstr::Binary(
                            AsmType::Quadword,
                            AsmBinaryOp::Mul,
                            AsmOperand::Reg(Reg::DX),
                            AsmOperand::Reg(Reg::R10),
                        ));
                        out.push(AsmInstr::Binary(
                            AsmType::Quadword,
                            AsmBinaryOp::Add,
                            AsmOperand::Reg(Reg::R10),
                            left_high.clone(),
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            AsmOperand::Reg(Reg::R11),
                            AsmOperand::Reg(Reg::R10),
                        ));
                        out.push(AsmInstr::Mov(
                            AsmType::Quadword,
                            right_low,
                            AsmOperand::Reg(Reg::DX),
                        ));
                        out.push(AsmInstr::Binary(
                            AsmType::Quadword,
                            AsmBinaryOp::Mul,
                            AsmOperand::Reg(Reg::DX),
                            AsmOperand::Reg(Reg::R10),
                        ));
                        out.push(AsmInstr::Binary(
                            AsmType::Quadword,
                            AsmBinaryOp::Add,
                            AsmOperand::Reg(Reg::R10),
                            left_high,
                        ));
                        return Ok(());
                    }
                    if matches!(
                        op,
                        TackyBinaryOp::BitwiseAnd
                            | TackyBinaryOp::BitwiseOr
                            | TackyBinaryOp::BitwiseXor
                    ) {
                        let asm_op = match op {
                            TackyBinaryOp::BitwiseAnd => AsmBinaryOp::And,
                            TackyBinaryOp::BitwiseOr => AsmBinaryOp::Or,
                            TackyBinaryOp::BitwiseXor => AsmBinaryOp::Xor,
                            _ => {
                                return Err("internal error: expected bitwise binary op".to_string())
                            }
                        };
                        out.push(AsmInstr::Binary(
                            AsmType::Quadword,
                            asm_op.clone(),
                            right_low,
                            low64_operand(dst_op.clone())?,
                        ));
                        out.push(AsmInstr::Binary(
                            AsmType::Quadword,
                            asm_op,
                            right_high,
                            high64_operand(dst_op)?,
                        ));
                        return Ok(());
                    }
                    let asm_op = if matches!(op, TackyBinaryOp::Add) {
                        AsmBinaryOp::AddSetFlags
                    } else {
                        AsmBinaryOp::SubSetFlags
                    };
                    out.push(AsmInstr::Binary(
                        AsmType::Quadword,
                        asm_op.clone(),
                        right_low,
                        low64_operand(dst_op.clone())?,
                    ));
                    out.push(AsmInstr::Binary(
                        AsmType::Quadword,
                        if matches!(op, TackyBinaryOp::Add) {
                            AsmBinaryOp::Adc
                        } else {
                            AsmBinaryOp::Sbb
                        },
                        right_high,
                        high64_operand(dst_op)?,
                    ));
                }
                _ => {
                    return Err(format!(
                        "x86-64 backend does not support 128-bit binary op yet: {:?}",
                        op
                    ));
                }
            }
        } else {
            let asm_op = match op {
                TackyBinaryOp::Add => AsmBinaryOp::Add,
                TackyBinaryOp::Sub => AsmBinaryOp::Sub,
                TackyBinaryOp::Mul => AsmBinaryOp::Mul,
                TackyBinaryOp::BitwiseAnd => AsmBinaryOp::And,
                TackyBinaryOp::BitwiseOr => AsmBinaryOp::Or,
                TackyBinaryOp::BitwiseXor => AsmBinaryOp::Xor,
                _ => return Err(format!("unsupported x86-64 binary op: {:?}", op)),
            };
            out.push(AsmInstr::Mov(t, convert_val(left), convert_val(dst)));
            out.push(AsmInstr::Binary(
                t,
                asm_op,
                convert_val(right),
                convert_val(dst),
            ));
        }
        Ok(())
    }
}

const XMM_ARG_REGISTERS: [XmmReg; 8] = [
    XmmReg::XMM0,
    XmmReg::XMM1,
    XmmReg::XMM2,
    XmmReg::XMM3,
    XmmReg::XMM4,
    XmmReg::XMM5,
    XmmReg::XMM6,
    XmmReg::XMM7,
];

struct X86FunctionContext<'a> {
    general_regs_only: bool,
    alignments: &'a IndexMap<String, usize>,
    types: &'a IndexMap<String, CType>,
    vectors: &'a IndexMap<String, usize>,
    array_sizes: &'a IndexMap<String, usize>,
    var_struct_tags: &'a HashMap<String, String>,
    struct_defs: &'a IndexMap<String, StructDef>,
    local_function_names: &'a std::collections::HashSet<String>,
}

// One aligned frame object holds the register save area and an immutable
// initial va_list. Each va_start copies the latter into the caller's object.
const VA_FRAME: &str = ".sysv.va.frame";
fn va_frame(offset: i32) -> AsmOperand {
    AsmOperand::PseudoMem(VA_FRAME.into(), offset)
}

fn convert_function(
    func: &TackyFunction,
    ctx: &X86FunctionContext<'_>,
    static_doubles: &mut Vec<(String, f64)>,
    static_floats: &mut Vec<(String, f32)>,
) -> Result<AsmFunction, String> {
    let mut instructions = Vec::with_capacity(func.body.len() + func.params.len() * 2 + 8);
    static I128_LABEL_BASE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let mut label_counter = I128_LABEL_BASE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

    // System V ABI: integer args in DI,SI,DX,CX,R8,R9; double args in XMM0-XMM7
    let mut int_reg_idx = 0usize;
    let mut xmm_reg_idx = 0usize;
    let mut stack_arg_offset = 0usize;
    let stack_arg_offset_i32 = |offset: usize| {
        i32::try_from(offset)
            .ok()
            .and_then(|offset| offset.checked_add(16))
            .ok_or_else(|| "x86-64 incoming stack argument offset overflow".to_string())
    };
    let mut memory_param_blocks: HashMap<usize, (&String, usize)> =
        HashMap::with_capacity(func.memory_param_blocks.len());
    for (index, name, size) in &func.memory_param_blocks {
        memory_param_blocks.insert(*index, (name, *size));
    }

    // Pre-compute which params must go on stack due to struct group overflow
    let mut force_stack: std::collections::HashSet<usize> =
        std::collections::HashSet::with_capacity(func.params.len());
    {
        let mut sim_int_idx = 0usize;
        let mut sim_xmm_idx = 0usize;
        // Account for hidden return pointer
        for (i, param) in func.params.iter().enumerate() {
            if memory_param_blocks.contains_key(&i) {
                continue;
            }
            if func.stack_params.contains(param) {
                force_stack.insert(i);
                continue;
            }
            // Check if this param is part of a struct group
            let group = func
                .struct_param_groups
                .iter()
                .find(|(start, count, _)| i >= *start && i.saturating_sub(*start) < *count);
            if let Some((start, count, is_sse_vec)) = group {
                if i == *start {
                    // First eightbyte in group — check if ALL fit
                    let int_needed: usize = is_sse_vec.iter().filter(|&&is_sse| !is_sse).count();
                    let sse_needed: usize = is_sse_vec.iter().filter(|&&is_sse| is_sse).count();
                    if sim_int_idx + int_needed <= 6 && sim_xmm_idx + sse_needed <= 8 {
                        // All fit — consume registers
                        sim_int_idx += int_needed;
                        sim_xmm_idx += sse_needed;
                    } else {
                        // Don't fit — force all to stack
                        for j in *start..start.saturating_add(*count).min(func.params.len()) {
                            force_stack.insert(j);
                        }
                    }
                }
                // Skip non-first eightbytes (already handled)
                continue;
            }
            if ctx.vectors.contains_key(param) {
                if sim_xmm_idx == 8 {
                    force_stack.insert(i);
                } else {
                    sim_xmm_idx += 1;
                }
                continue;
            }
            // Regular param
            let t: AsmType = ctx.types.get(param).copied().unwrap_or(CType::Int).into();
            if t == AsmType::LongDouble {
                force_stack.insert(i);
            } else if matches!(t, AsmType::Float | AsmType::Double) {
                if sim_xmm_idx < 8 {
                    sim_xmm_idx += 1;
                }
                // else overflow
            } else if t == AsmType::Octword {
                if sim_int_idx + 1 < 6 {
                    sim_int_idx += 2;
                }
            } else {
                if sim_int_idx < 6 {
                    sim_int_idx += 1;
                }
            }
        }
    }

    let mut register_param_instructions = Vec::with_capacity(func.params.len());
    let mut stack_param_instructions = Vec::with_capacity(func.params.len());

    for (i, param) in func.params.iter().enumerate() {
        if let Some((dst_name, size)) = memory_param_blocks.get(&i).copied() {
            let align = if ctx.types.get(dst_name) == Some(&CType::UInt128) {
                // Oversized vectors are MEMORY-class values but retain their
                // mandatory 16-byte ABI stack alignment.
                16
            } else {
                get_struct_def(dst_name, ctx.var_struct_tags, ctx.struct_defs)
                    .map(|def| def.alignment.clamp(1, 16))
                    .unwrap_or(8)
            };
            let layout = StackArgLayout::for_memory_block(size, align)?;
            stack_arg_offset = layout.place_at(stack_arg_offset)?;
            let offset = stack_arg_offset_i32(stack_arg_offset)?;
            stack_param_instructions.push(AsmInstr::CopyFromStackArg {
                src_offset: offset,
                dst: AsmOperand::PseudoMem(dst_name.clone(), 0),
                size,
            });
            stack_arg_offset = stack_arg_offset
                .checked_add(layout.size)
                .ok_or_else(|| "x86-64 incoming stack argument offset overflow".to_string())?;
            continue;
        }
        if let Some(&size) = ctx.vectors.get(param) {
            if !force_stack.contains(&i) {
                register_param_instructions.push(AsmInstr::Mov(
                    vector_move(size),
                    AsmOperand::Xmm(XMM_ARG_REGISTERS[xmm_reg_idx]),
                    if ctx.array_sizes.contains_key(param) {
                        AsmOperand::PseudoMem(param.clone(), 0)
                    } else {
                        AsmOperand::Pseudo(param.clone())
                    },
                ));
                xmm_reg_idx += 1;
                continue;
            }
        }
        if force_stack.contains(&i) || func.stack_params.contains(param) {
            let t: AsmType = ctx.types.get(param).copied().unwrap_or(CType::Long).into();
            let mut layout = StackArgLayout::for_scalar(t);
            if ctx.alignments.get(param).is_some_and(|align| *align >= 16)
                && func.struct_param_groups.iter().any(|group| group.0 == i)
            {
                layout.align = 16;
            }
            stack_arg_offset = layout.place_at(stack_arg_offset)?;
            let offset = stack_arg_offset_i32(stack_arg_offset)?;
            if ctx.types.get(param) == Some(&CType::Vector128) {
                stack_param_instructions.push(AsmInstr::Mov(
                    AsmType::LongDouble,
                    AsmOperand::Stack(i64::from(offset)),
                    AsmOperand::Pseudo(param.clone()),
                ));
            } else if t == AsmType::LongDouble {
                stack_param_instructions.push(AsmInstr::X87Load(
                    AsmType::LongDouble,
                    AsmOperand::Stack(i64::from(offset)),
                ));
                stack_param_instructions
                    .push(AsmInstr::X87Store(AsmOperand::Pseudo(param.clone())));
            } else if t == AsmType::Octword {
                stack_param_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Stack(i64::from(offset)),
                    AsmOperand::PseudoMem(param.clone(), 0),
                ));
                stack_param_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Stack(i64::from(offset.checked_add(8).ok_or_else(|| {
                        "x86-64 incoming stack argument offset overflow".to_string()
                    })?)),
                    AsmOperand::PseudoMem(param.clone(), 8),
                ));
            } else {
                stack_param_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Stack(i64::from(offset)),
                    AsmOperand::Pseudo(param.clone()),
                ));
            }
            stack_arg_offset = stack_arg_offset
                .checked_add(layout.size)
                .ok_or_else(|| "x86-64 incoming stack argument offset overflow".to_string())?;
            continue;
        }
        let t: AsmType = ctx.types.get(param).copied().unwrap_or(CType::Int).into();
        if t == AsmType::LongDouble {
            let layout = StackArgLayout::for_scalar(t);
            stack_arg_offset = layout.place_at(stack_arg_offset)?;
            let offset = stack_arg_offset_i32(stack_arg_offset)?;
            stack_param_instructions.push(AsmInstr::X87Load(
                AsmType::LongDouble,
                AsmOperand::Stack(i64::from(offset)),
            ));
            stack_param_instructions.push(AsmInstr::X87Store(AsmOperand::Pseudo(param.clone())));
            stack_arg_offset = stack_arg_offset
                .checked_add(layout.size)
                .ok_or_else(|| "x86-64 incoming stack argument offset overflow".to_string())?;
        } else if matches!(t, AsmType::Float | AsmType::Double) {
            if xmm_reg_idx < 8 {
                register_param_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Xmm(XMM_ARG_REGISTERS[xmm_reg_idx]),
                    AsmOperand::Pseudo(param.clone()),
                ));
                xmm_reg_idx += 1;
            } else {
                let layout = StackArgLayout::for_scalar(t);
                stack_arg_offset = layout.place_at(stack_arg_offset)?;
                let offset = stack_arg_offset_i32(stack_arg_offset)?;
                stack_param_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Stack(i64::from(offset)),
                    AsmOperand::Pseudo(param.clone()),
                ));
                stack_arg_offset = stack_arg_offset
                    .checked_add(layout.size)
                    .ok_or_else(|| "x86-64 incoming stack argument offset overflow".to_string())?;
            }
        } else if t == AsmType::Octword {
            if int_reg_idx + 1 < 6 {
                register_param_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(ARG_REGISTERS[int_reg_idx]),
                    AsmOperand::PseudoMem(param.clone(), 0),
                ));
                register_param_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(ARG_REGISTERS[int_reg_idx + 1]),
                    AsmOperand::PseudoMem(param.clone(), 8),
                ));
                int_reg_idx += 2;
            } else {
                let layout = StackArgLayout::for_scalar(t);
                stack_arg_offset = layout.place_at(stack_arg_offset)?;
                let offset = stack_arg_offset_i32(stack_arg_offset)?;
                stack_param_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Stack(i64::from(offset)),
                    AsmOperand::PseudoMem(param.clone(), 0),
                ));
                stack_param_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Stack(i64::from(offset.checked_add(8).ok_or_else(|| {
                        "x86-64 incoming stack argument offset overflow".to_string()
                    })?)),
                    AsmOperand::PseudoMem(param.clone(), 8),
                ));
                stack_arg_offset = stack_arg_offset
                    .checked_add(layout.size)
                    .ok_or_else(|| "x86-64 incoming stack argument offset overflow".to_string())?;
            }
        } else {
            if int_reg_idx < 6 {
                register_param_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Reg(ARG_REGISTERS[int_reg_idx]),
                    AsmOperand::Pseudo(param.clone()),
                ));
                int_reg_idx += 1;
            } else {
                let layout = StackArgLayout::for_scalar(t);
                stack_arg_offset = layout.place_at(stack_arg_offset)?;
                let offset = stack_arg_offset_i32(stack_arg_offset)?;
                stack_param_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Stack(i64::from(offset)),
                    AsmOperand::Pseudo(param.clone()),
                ));
                stack_arg_offset = stack_arg_offset
                    .checked_add(layout.size)
                    .ok_or_else(|| "x86-64 incoming stack argument offset overflow".to_string())?;
            }
        }
    }
    if func
        .body
        .iter()
        .any(|i| matches!(i, TackyInstr::VaStart { .. }))
    {
        use AsmInstr::{Lea, Mov};
        use AsmType::{Longword, Quadword};
        // Save unnamed registers before parameter moves can clobber them.
        for (i, &reg) in ARG_REGISTERS.iter().enumerate().skip(int_reg_idx) {
            instructions.push(Mov(Quadword, AsmOperand::Reg(reg), va_frame(8 * i as i32)));
        }
        if ctx.general_regs_only {
            xmm_reg_idx = 8;
        }
        if xmm_reg_idx < 8 {
            let skip = format!("va_skip_xmm_{}", func.name);
            instructions.push(AsmInstr::Cmp(
                AsmType::Byte,
                AsmOperand::Imm(0),
                AsmOperand::Reg(Reg::AX),
            ));
            instructions.push(AsmInstr::JmpCC(CondCode::E, skip.clone()));
            for (i, &reg) in XMM_ARG_REGISTERS.iter().enumerate().skip(xmm_reg_idx) {
                instructions.push(Mov(
                    vector_move(16),
                    AsmOperand::Xmm(reg),
                    va_frame(48 + 16 * i as i32),
                ));
            }
            instructions.push(AsmInstr::Label(skip));
        }
        instructions.push(Mov(
            Longword,
            AsmOperand::Imm(8 * int_reg_idx as i64),
            va_frame(176),
        ));
        instructions.push(Mov(
            Longword,
            AsmOperand::Imm(48 + 16 * xmm_reg_idx as i64),
            va_frame(180),
        ));
        instructions.push(Lea(
            AsmOperand::Stack(i64::from(stack_arg_offset_i32(stack_arg_offset)?)),
            va_frame(184),
        ));
        instructions.push(Lea(va_frame(0), va_frame(192)));
    }
    instructions.extend(register_param_instructions);
    instructions.extend(stack_param_instructions);

    for instr in &func.body {
        let mut instruction_ctx = InstructionContext {
            vectors: ctx.vectors,
            array_sizes: ctx.array_sizes,
            function_name: &func.name,
            return_type: func.return_type,
            types: ctx.types,
            out: &mut instructions,
            static_doubles,
            static_floats,
            label_counter: &mut label_counter,
            var_struct_tags: ctx.var_struct_tags,
            struct_defs: ctx.struct_defs,
            local_function_names: ctx.local_function_names,
        };
        convert_instruction(instr, &mut instruction_ctx)?;
    }
    Ok(AsmFunction {
        alignment: ctx.alignments.get(&func.name).copied().unwrap_or(1),
        name: func.name.clone(),
        global: func.global,
        instructions,
    })
}

/// Reuse comparison flags for the branch while retaining the boolean value,
/// which can be live on either successor or a later loop iteration.
fn fuse_setcc_branches(func: &mut AsmFunction) {
    fn invert_condition(cc: CondCode) -> CondCode {
        match cc {
            CondCode::E => CondCode::NE,
            CondCode::NE => CondCode::E,
            CondCode::L => CondCode::GE,
            CondCode::LE => CondCode::G,
            CondCode::G => CondCode::LE,
            CondCode::GE => CondCode::L,
            CondCode::B => CondCode::AE,
            CondCode::BE => CondCode::A,
            CondCode::A => CondCode::BE,
            CondCode::AE => CondCode::B,
            CondCode::P => CondCode::NP,
            CondCode::NP => CondCode::P,
            CondCode::S => CondCode::NS,
            CondCode::NS => CondCode::S,
        }
    }

    let old_instructions = std::mem::take(&mut func.instructions);
    let mut instructions = Vec::with_capacity(old_instructions.len());
    let mut index = 0;
    while index < old_instructions.len() {
        let fused_branch = match (
            old_instructions.get(index),
            old_instructions.get(index + 1),
            old_instructions.get(index + 2),
            old_instructions.get(index + 3),
            old_instructions.get(index + 4),
        ) {
            (
                Some(AsmInstr::Cmp(..)),
                Some(AsmInstr::Mov(
                    AsmType::Longword,
                    AsmOperand::Imm(0),
                    AsmOperand::Pseudo(zeroed),
                )),
                Some(AsmInstr::SetCC(set_cc, AsmOperand::Pseudo(set_dst))),
                Some(AsmInstr::Cmp(
                    AsmType::Longword,
                    AsmOperand::Imm(0),
                    AsmOperand::Pseudo(compared),
                )),
                Some(AsmInstr::JmpCC(branch_cc, label)),
            ) if zeroed == set_dst && zeroed == compared => match branch_cc {
                CondCode::E => Some((invert_condition(*set_cc), label)),
                CondCode::NE => Some((*set_cc, label)),
                _ => None,
            },
            _ => None,
        };
        if let Some((cc, label)) = fused_branch {
            instructions.push(old_instructions[index].clone());
            instructions.push(old_instructions[index + 1].clone());
            instructions.push(old_instructions[index + 2].clone());
            instructions.push(AsmInstr::JmpCC(cc, label.clone()));
            index += 5;
        } else {
            instructions.push(old_instructions[index].clone());
            index += 1;
        }
    }
    func.instructions = instructions;
}

// ============================================================
// Phase 2: Replace pseudo-registers with stack slots
// ============================================================

struct ReplacePseudoContext<'a> {
    statics: &'a std::collections::HashSet<String>,
    externs: &'a std::collections::HashSet<String>,
    tls_vars: &'a std::collections::HashSet<String>,
    types: &'a IndexMap<String, CType>,
    arr_sizes: &'a IndexMap<String, usize>,
    alignments: &'a IndexMap<String, usize>,
    var_struct_tags: &'a HashMap<String, String>,
    struct_defs: &'a IndexMap<String, StructDef>,
}

fn replace_pseudos(
    func: &mut AsmFunction,
    ctx: &ReplacePseudoContext<'_>,
) -> Result<(i64, HashMap<String, i64>), String> {
    let mut pseudo_map: HashMap<String, i64> = HashMap::with_capacity(func.instructions.len());
    let mut stack_offset: i64 = 0;

    fn stack_size_for_name(name: &str, ctx: &ReplacePseudoContext<'_>) -> Result<i64, String> {
        if name == VA_FRAME {
            return Ok(176 + 24);
        }
        if let Some(&arr_size) = ctx.arr_sizes.get(name) {
            return i64::try_from(arr_size)
                .map_err(|_| format!("stack object `{}` is too large", name));
        }
        let ct = ctx.types.get(name).copied().unwrap_or(CType::Int);
        if ct == CType::Void {
            Ok(4)
        } else if ct == CType::Struct {
            let tag = ctx
                .var_struct_tags
                .get(name)
                .ok_or_else(|| format!("missing struct tag for stack object `{name}`"))?;
            let def = ctx
                .struct_defs
                .get(tag)
                .ok_or_else(|| format!("missing struct definition `{tag}` for `{name}`"))?;
            i64::try_from(def.size).map_err(|_| format!("stack object `{}` is too large", name))
        } else {
            Ok(i64::from(std::cmp::max(ct.size(), 1)))
        }
    }

    fn stack_align_for_name(
        name: &str,
        size: i64,
        ctx: &ReplacePseudoContext<'_>,
    ) -> Result<i64, String> {
        let align = if let Some(&decl_align) = ctx.alignments.get(name) {
            decl_align
        } else if let Some(&arr_size) = ctx.arr_sizes.get(name) {
            if arr_size >= 16 {
                16
            } else {
                std::cmp::max(size.min(16) as usize, 1)
            }
        } else {
            std::cmp::max(size.min(16) as usize, 1)
        };
        i64::try_from(align).map_err(|_| format!("stack object `{}` alignment is too large", name))
    }

    fn allocate_stack_slot(
        name: &str,
        map: &mut HashMap<String, i64>,
        offset: &mut i64,
        ctx: &ReplacePseudoContext<'_>,
    ) -> Result<i64, String> {
        if let Some(&o) = map.get(name) {
            return Ok(o);
        }

        let size = stack_size_for_name(name, ctx)?;
        let align = stack_align_for_name(name, size, ctx)?;
        *offset = offset
            .checked_sub(size)
            .ok_or_else(|| format!("stack frame for `{}` is too large", name))?;
        *offset &= -align;
        map.insert(name.to_string(), *offset);
        Ok(*offset)
    }

    fn replace_operand(
        op: &mut AsmOperand,
        map: &mut HashMap<String, i64>,
        offset: &mut i64,
        ctx: &ReplacePseudoContext<'_>,
    ) -> Result<(), String> {
        match op {
            AsmOperand::Pseudo(name) => {
                let name = name.clone();
                if ctx.tls_vars.contains(&name) {
                    *op = AsmOperand::TlsData(name, 0, TlsModel::LocalExec);
                } else if ctx.externs.contains(&name) {
                    *op = AsmOperand::ExternData(name);
                } else if ctx.statics.contains(&name) {
                    *op = AsmOperand::Data(name);
                } else {
                    let off = allocate_stack_slot(&name, map, offset, ctx)?;
                    *op = AsmOperand::Stack(off);
                }
            }
            AsmOperand::PseudoMem(name, mem_offset) => {
                let name = name.clone();
                let mem_off = *mem_offset;
                if ctx.tls_vars.contains(&name) {
                    *op = AsmOperand::TlsData(name, mem_off, TlsModel::LocalExec);
                } else if ctx.externs.contains(&name) {
                    if mem_off != 0 {
                        *op = AsmOperand::ExternData(format!(
                            "{}{}",
                            name,
                            assembly_offset_suffix(i64::from(mem_off))
                        ));
                    } else {
                        *op = AsmOperand::ExternData(name);
                    }
                } else if ctx.statics.contains(&name) {
                    if mem_off != 0 {
                        *op = AsmOperand::Data(format!(
                            "{}{}",
                            name,
                            assembly_offset_suffix(i64::from(mem_off))
                        ));
                    } else {
                        *op = AsmOperand::Data(name);
                    }
                } else {
                    let base_off = allocate_stack_slot(&name, map, offset, ctx)?;
                    let stack_off = base_off
                        .checked_add(i64::from(mem_off))
                        .ok_or_else(|| format!("stack access for `{}` overflows", name))?;
                    *op = AsmOperand::Stack(stack_off);
                }
            }
            AsmOperand::StackArg(_) => {}
            _ => {}
        }
        Ok(())
    }

    for instr in &mut func.instructions {
        match instr {
            AsmInstr::Mov(_, src, dst) | AsmInstr::Cmp(_, src, dst) => {
                replace_operand(src, &mut pseudo_map, &mut stack_offset, ctx)?;
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::Movsx(_, _, src, dst) | AsmInstr::MovZeroExtend(_, _, src, dst) => {
                replace_operand(src, &mut pseudo_map, &mut stack_offset, ctx)?;
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::Binary(_, _, src, dst) => {
                replace_operand(src, &mut pseudo_map, &mut stack_offset, ctx)?;
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::Unary(_, _, op) => {
                replace_operand(op, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::MulFull(_, op) | AsmInstr::Idiv(_, op) | AsmInstr::Div(_, op) => {
                replace_operand(op, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::SetCC(_, op) => {
                replace_operand(op, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::Vector(vector) => {
                for (_, arg) in &mut vector.args {
                    replace_operand(arg, &mut pseudo_map, &mut stack_offset, ctx)?;
                }
                replace_operand(&mut vector.dst.1, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::Push(op) => {
                replace_operand(op, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::JmpIndirect(target) => {
                replace_operand(target, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::Cvtsi2sd(_, src, dst)
            | AsmInstr::Cvtsi2ss(_, src, dst)
            | AsmInstr::Cvttsd2si(_, src, dst)
            | AsmInstr::Cvttss2si(_, src, dst) => {
                replace_operand(src, &mut pseudo_map, &mut stack_offset, ctx)?;
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::Cvtss2sd(src, dst) | AsmInstr::Cvtsd2ss(src, dst) => {
                replace_operand(src, &mut pseudo_map, &mut stack_offset, ctx)?;
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::X87Load(_, src) => {
                replace_operand(src, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::X87Store(dst) => {
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::X87StoreFloat(_, dst) => {
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::X87StoreInt(_, dst) => {
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::X87LoadIndirect(_, _) | AsmInstr::X87StoreIndirect(_) => {}
            AsmInstr::Lea(src, dst) => {
                replace_operand(src, &mut pseudo_map, &mut stack_offset, ctx)?;
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::LoadLabelAddress(_, dst) => {
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::AtomicRmw(_, _, _, dst)
            | AsmInstr::AtomicExchange(_, dst)
            | AsmInstr::AtomicCompareExchange(_, dst)
            | AsmInstr::AtomicCompareSwap(_, _, dst) => {
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::LoadIndirect(_, _, dst) => {
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::CopyToStackArg { src_ptr, .. } => {
                replace_operand(src_ptr, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::CopyFromStackArg { dst, .. } => {
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::StoreIndirect(_, src, _) => {
                replace_operand(src, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::BuiltinSetjmp { buf, dst, .. } => {
                replace_operand(buf, &mut pseudo_map, &mut stack_offset, ctx)?;
                replace_operand(dst, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            AsmInstr::BuiltinLongjmp { buf, value } => {
                replace_operand(buf, &mut pseudo_map, &mut stack_offset, ctx)?;
                replace_operand(value, &mut pseudo_map, &mut stack_offset, ctx)?;
            }
            _ => {}
        }
    }

    Ok((-stack_offset, pseudo_map))
}

// ============================================================
// Phase 3: Fix up invalid instructions
// ============================================================

fn in_vector_register(ty: AsmType) -> bool {
    matches!(
        ty,
        AsmType::Float | AsmType::Double | AsmType::LongDouble | AsmType::Vector256
    )
}

fn is_memory(op: &AsmOperand) -> bool {
    matches!(
        op,
        AsmOperand::Stack(_)
            | AsmOperand::Data(_)
            | AsmOperand::ExternData(_)
            | AsmOperand::Indirect(_, _)
            | AsmOperand::TlsData(..)
            | AsmOperand::StackArg(_)
    )
}

fn stack_offset_exceeds_disp32(op: &AsmOperand) -> Option<i64> {
    match op {
        AsmOperand::Stack(offset)
            if *offset > i64::from(i32::MAX) || *offset < i64::from(i32::MIN) =>
        {
            Some(*offset)
        }
        _ => None,
    }
}

fn materialize_stack_address(out: &mut Vec<AsmInstr>, offset: i64, scratch: Reg) {
    out.push(AsmInstr::Mov(
        AsmType::Quadword,
        AsmOperand::Imm(offset),
        AsmOperand::Reg(scratch),
    ));
    out.push(AsmInstr::Binary(
        AsmType::Quadword,
        AsmBinaryOp::Add,
        AsmOperand::Reg(Reg::BP),
        AsmOperand::Reg(scratch),
    ));
}

fn instruction_has_extern(instr: &AsmInstr) -> bool {
    match instr {
        AsmInstr::Mov(_, src, dst)
        | AsmInstr::Cmp(_, src, dst)
        | AsmInstr::Binary(_, _, src, dst)
        | AsmInstr::And(_, src, dst)
        | AsmInstr::Or(_, src, dst)
        | AsmInstr::Xor(_, src, dst)
        | AsmInstr::Test(_, src, dst)
        | AsmInstr::Shl(_, src, dst)
        | AsmInstr::Shr(_, src, dst)
        | AsmInstr::Sar(_, src, dst)
        | AsmInstr::Ror(_, src, dst)
        | AsmInstr::Rol(_, src, dst)
        | AsmInstr::Lea(src, dst)
        | AsmInstr::Cvtss2sd(src, dst)
        | AsmInstr::Cvtsd2ss(src, dst) => {
            matches!(src, AsmOperand::ExternData(_)) || matches!(dst, AsmOperand::ExternData(_))
        }
        AsmInstr::Movsx(_, _, src, dst) | AsmInstr::MovZeroExtend(_, _, src, dst) => {
            matches!(src, AsmOperand::ExternData(_)) || matches!(dst, AsmOperand::ExternData(_))
        }
        AsmInstr::Unary(_, _, op)
        | AsmInstr::MulFull(_, op)
        | AsmInstr::Idiv(_, op)
        | AsmInstr::Div(_, op)
        | AsmInstr::SetCC(_, op)
        | AsmInstr::Push(op)
        | AsmInstr::JmpIndirect(op)
        | AsmInstr::Fld(_, op)
        | AsmInstr::Fstp(_, op)
        | AsmInstr::Fisttp(_, op)
        | AsmInstr::FldQ(op)
        | AsmInstr::X87Push(_, op)
        | AsmInstr::X87Pop(_, op)
        | AsmInstr::X87Load(_, op)
        | AsmInstr::X87Store(op)
        | AsmInstr::X87StoreFloat(_, op)
        | AsmInstr::X87StoreInt(_, op) => matches!(op, AsmOperand::ExternData(_)),
        AsmInstr::Cvtsi2sd(_, src, dst)
        | AsmInstr::Cvtsi2ss(_, src, dst)
        | AsmInstr::Cvttsd2si(_, src, dst)
        | AsmInstr::Cvttss2si(_, src, dst) => {
            matches!(src, AsmOperand::ExternData(_)) || matches!(dst, AsmOperand::ExternData(_))
        }
        AsmInstr::LoadLabelAddress(_, dst) => matches!(dst, AsmOperand::ExternData(_)),
        AsmInstr::AtomicRmw(_, _, _, dst)
        | AsmInstr::AtomicExchange(_, dst)
        | AsmInstr::AtomicCompareExchange(_, dst)
        | AsmInstr::AtomicCompareSwap(_, _, dst) => matches!(dst, AsmOperand::ExternData(_)),
        AsmInstr::LoadIndirect(_, _, dst) => matches!(dst, AsmOperand::ExternData(_)),
        AsmInstr::CopyToStackArg { src_ptr, .. } => {
            matches!(src_ptr, AsmOperand::ExternData(_))
        }
        AsmInstr::CopyFromStackArg { dst, .. } => matches!(dst, AsmOperand::ExternData(_)),
        AsmInstr::StoreIndirect(_, src, _) => matches!(src, AsmOperand::ExternData(_)),
        AsmInstr::BuiltinSetjmp { buf, dst, .. } => {
            matches!(buf, AsmOperand::ExternData(_)) || matches!(dst, AsmOperand::ExternData(_))
        }
        AsmInstr::BuiltinLongjmp { buf, value } => {
            matches!(buf, AsmOperand::ExternData(_)) || matches!(value, AsmOperand::ExternData(_))
        }
        _ => false,
    }
}

fn materialize_extern_operand(
    op: &mut AsmOperand,
    scratch: Reg,
    pre: &mut Vec<AsmInstr>,
) -> Result<(), String> {
    if let AsmOperand::ExternData(name) = op {
        let (base, offset) =
            split_data_offset(name).map_or((name.clone(), 0), |d| (d.base.to_string(), d.offset));
        pre.push(AsmInstr::Mov(
            AsmType::Quadword,
            AsmOperand::ExternData(base),
            AsmOperand::Reg(scratch),
        ));
        *op = AsmOperand::Indirect(scratch, offset);
    }
    Ok(())
}

/// Holds the GOT address of an extern operand the instruction only reads.
///
/// The fixups move values through R10, so a read may share it: the fixup loads
/// *through* the address (`movq 0(%r10), %r10`) before overwriting the
/// register, so the clobber happens after the last use.
const EXTERN_READ_ADDR: Reg = Reg::R10;

/// Holds the GOT address of an extern operand the instruction writes, of the
/// right operand of a comparison, and of a second read in one instruction.
///
/// A written address must outlive the fixup that computes the stored value, so
/// it cannot be R10: `movq value, %r10` would clobber the address before
/// `movq %r10, 0(%r10)` ever ran. An instruction has at most two operands and
/// a written one is always in destination position, so a read taking R10 and a
/// write taking R11 never collide.
const EXTERN_WRITE_ADDR: Reg = Reg::R11;

fn materialize_externs(instr: &mut AsmInstr) -> Result<Vec<AsmInstr>, String> {
    let mut pre = Vec::new();
    // A load can form the address in its own destination. Multi-instruction
    // sequences keep values in R10 and R11 while loading other operands.
    // Byte and halfword moves leave the upper bits alone, so they cannot.
    match instr {
        AsmInstr::Mov(AsmType::Longword | AsmType::Quadword, src, AsmOperand::Reg(reg))
        | AsmInstr::Movsx(_, _, src, AsmOperand::Reg(reg))
        | AsmInstr::MovZeroExtend(_, _, src, AsmOperand::Reg(reg))
            if matches!(src, AsmOperand::ExternData(_)) =>
        {
            materialize_extern_operand(src, *reg, &mut pre)?;
            return Ok(pre);
        }
        // The destination of a register update is live, so an address in the
        // same register would replace it.
        AsmInstr::Binary(_, _, src, AsmOperand::Reg(Reg::R10))
        | AsmInstr::Cmp(_, src, AsmOperand::Reg(Reg::R10))
        | AsmInstr::Test(_, src, AsmOperand::Reg(Reg::R10))
            if matches!(src, AsmOperand::ExternData(_)) =>
        {
            materialize_extern_operand(src, Reg::R11, &mut pre)?;
            return Ok(pre);
        }
        _ => {}
    }
    // Assign the scratch by operand role, not by the order operands happen to
    // be visited: whether an address survives depends on which side of the
    // instruction it sits on, not on how many externs precede it.
    let mut reads_seen = 0;
    let mut materialize_read = |op: &mut AsmOperand, pre: &mut Vec<AsmInstr>| {
        if matches!(op, AsmOperand::ExternData(_)) {
            let addr = if reads_seen == 0 {
                EXTERN_READ_ADDR
            } else {
                EXTERN_WRITE_ADDR
            };
            reads_seen += 1;
            materialize_extern_operand(op, addr, pre)
        } else {
            Ok(())
        }
    };
    let materialize_write = |op: &mut AsmOperand, pre: &mut Vec<AsmInstr>| {
        if matches!(op, AsmOperand::ExternData(_)) {
            materialize_extern_operand(op, EXTERN_WRITE_ADDR, pre)
        } else {
            Ok(())
        }
    };
    match instr {
        // src is read, dst is read-modify-written.
        AsmInstr::Mov(_, src, dst)
        | AsmInstr::Binary(_, _, src, dst)
        | AsmInstr::And(_, src, dst)
        | AsmInstr::Or(_, src, dst)
        | AsmInstr::Xor(_, src, dst)
        | AsmInstr::Shl(_, src, dst)
        | AsmInstr::Shr(_, src, dst)
        | AsmInstr::Sar(_, src, dst)
        | AsmInstr::Ror(_, src, dst)
        | AsmInstr::Rol(_, src, dst)
        | AsmInstr::Lea(src, dst)
        | AsmInstr::Cvtss2sd(src, dst)
        | AsmInstr::Cvtsd2ss(src, dst) => {
            materialize_read(src, &mut pre)?;
            materialize_write(dst, &mut pre)?;
        }
        // Neither operand is written, but the fixup may load `src` into R10
        // while `dst` stays in memory, so the address of `dst` must be apart.
        AsmInstr::Cmp(_, src, dst) | AsmInstr::Test(_, src, dst) => {
            materialize_read(src, &mut pre)?;
            materialize_write(dst, &mut pre)?;
        }
        AsmInstr::Movsx(_, _, src, dst) | AsmInstr::MovZeroExtend(_, _, src, dst) => {
            materialize_read(src, &mut pre)?;
            materialize_write(dst, &mut pre)?;
        }
        AsmInstr::Unary(_, _, op)
        | AsmInstr::SetCC(_, op)
        | AsmInstr::Fstp(_, op)
        | AsmInstr::Fisttp(_, op)
        | AsmInstr::X87Pop(_, op)
        | AsmInstr::X87Store(op)
        | AsmInstr::X87StoreFloat(_, op)
        | AsmInstr::X87StoreInt(_, op) => {
            materialize_write(op, &mut pre)?;
        }
        AsmInstr::MulFull(_, op)
        | AsmInstr::Idiv(_, op)
        | AsmInstr::Div(_, op)
        | AsmInstr::Push(op)
        | AsmInstr::JmpIndirect(op)
        | AsmInstr::Fld(_, op)
        | AsmInstr::FldQ(op)
        | AsmInstr::X87Push(_, op)
        | AsmInstr::X87Load(_, op) => {
            materialize_read(op, &mut pre)?;
        }
        AsmInstr::Cvtsi2sd(_, src, dst)
        | AsmInstr::Cvtsi2ss(_, src, dst)
        | AsmInstr::Cvttsd2si(_, src, dst)
        | AsmInstr::Cvttss2si(_, src, dst) => {
            materialize_read(src, &mut pre)?;
            materialize_write(dst, &mut pre)?;
        }
        AsmInstr::LoadLabelAddress(_, dst) => {
            materialize_write(dst, &mut pre)?;
        }
        AsmInstr::AtomicRmw(_, _, _, dst)
        | AsmInstr::AtomicExchange(_, dst)
        | AsmInstr::AtomicCompareExchange(_, dst)
        | AsmInstr::AtomicCompareSwap(_, _, dst)
        | AsmInstr::LoadIndirect(_, _, dst) => {
            materialize_write(dst, &mut pre)?;
        }
        AsmInstr::CopyToStackArg { src_ptr, .. } => {
            materialize_read(src_ptr, &mut pre)?;
        }
        AsmInstr::CopyFromStackArg { dst, .. } => {
            materialize_write(dst, &mut pre)?;
        }
        AsmInstr::StoreIndirect(_, src, _) => {
            materialize_read(src, &mut pre)?;
        }
        AsmInstr::BuiltinSetjmp { buf, dst, .. } => {
            materialize_read(buf, &mut pre)?;
            materialize_write(dst, &mut pre)?;
        }
        AsmInstr::BuiltinLongjmp { buf, value } => {
            materialize_read(buf, &mut pre)?;
            materialize_read(value, &mut pre)?;
        }
        _ => {}
    }
    Ok(pre)
}

fn fixup_instructions(
    func: &mut AsmFunction,
    stack_size: i64,
    callee_saved: &[Reg],
) -> Result<(), String> {
    let num_cs = callee_saved.len() as i64;
    let saved_bytes = num_cs
        .checked_mul(8)
        .ok_or_else(|| "x86-64 callee-saved register area overflow".to_string())?;
    let total_aligned = stack_size
        .checked_add(saved_bytes)
        .and_then(|size| size.checked_add(15))
        .map(|size| size & !15)
        .ok_or_else(|| "x86-64 stack frame size overflow".to_string())?;
    let adjusted_stack = total_aligned
        .checked_sub(saved_bytes)
        .ok_or_else(|| "x86-64 stack frame size overflow".to_string())?;
    let old_instructions = std::mem::take(&mut func.instructions);
    let mut new_instructions = Vec::with_capacity(old_instructions.len() + callee_saved.len() + 2);

    // Prologue placeholder
    new_instructions.push(AsmInstr::Push(AsmOperand::Reg(Reg::AX)));
    new_instructions.push(AsmInstr::AllocateStack(adjusted_stack));
    // Push callee-saved registers
    for reg in callee_saved {
        new_instructions.push(AsmInstr::Push(AsmOperand::Reg(*reg)));
    }

    for mut instr in old_instructions {
        if instruction_has_extern(&instr) {
            new_instructions.extend(materialize_externs(&mut instr)?);
        }
        match instr {
            AsmInstr::Lea(AsmOperand::Stack(offset), ref dst)
                if stack_offset_exceeds_disp32(&AsmOperand::Stack(offset)).is_some() =>
            {
                materialize_stack_address(&mut new_instructions, offset, Reg::R10);
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    dst.clone(),
                ));
            }
            AsmInstr::Mov(t, ref src, ref dst)
                if stack_offset_exceeds_disp32(src).is_some()
                    || stack_offset_exceeds_disp32(dst).is_some() =>
            {
                match (
                    stack_offset_exceeds_disp32(src),
                    stack_offset_exceeds_disp32(dst),
                ) {
                    (Some(src_offset), Some(dst_offset)) => {
                        materialize_stack_address(&mut new_instructions, src_offset, Reg::R10);
                        materialize_stack_address(&mut new_instructions, dst_offset, Reg::R11);
                        if in_vector_register(t) {
                            new_instructions.push(AsmInstr::LoadIndirect(
                                t,
                                Reg::R10,
                                AsmOperand::Xmm(XmmReg::XMM14),
                            ));
                            new_instructions.push(AsmInstr::StoreIndirect(
                                t,
                                AsmOperand::Xmm(XmmReg::XMM14),
                                Reg::R11,
                            ));
                        } else {
                            new_instructions.push(AsmInstr::LoadIndirect(
                                t,
                                Reg::R10,
                                AsmOperand::Reg(Reg::R10),
                            ));
                            new_instructions.push(AsmInstr::StoreIndirect(
                                t,
                                AsmOperand::Reg(Reg::R10),
                                Reg::R11,
                            ));
                        }
                    }
                    (Some(src_offset), None) => {
                        materialize_stack_address(&mut new_instructions, src_offset, Reg::R10);
                        if is_memory(dst) {
                            if in_vector_register(t) {
                                new_instructions.push(AsmInstr::LoadIndirect(
                                    t,
                                    Reg::R10,
                                    AsmOperand::Xmm(XmmReg::XMM14),
                                ));
                                new_instructions.push(AsmInstr::Mov(
                                    t,
                                    AsmOperand::Xmm(XmmReg::XMM14),
                                    dst.clone(),
                                ));
                            } else {
                                new_instructions.push(AsmInstr::LoadIndirect(
                                    t,
                                    Reg::R10,
                                    AsmOperand::Reg(Reg::R10),
                                ));
                                new_instructions.push(AsmInstr::Mov(
                                    t,
                                    AsmOperand::Reg(Reg::R10),
                                    dst.clone(),
                                ));
                            }
                        } else {
                            new_instructions.push(AsmInstr::LoadIndirect(t, Reg::R10, dst.clone()));
                        }
                    }
                    (None, Some(dst_offset)) => {
                        materialize_stack_address(&mut new_instructions, dst_offset, Reg::R11);
                        if is_memory(src) {
                            if in_vector_register(t) {
                                new_instructions.push(AsmInstr::Mov(
                                    t,
                                    src.clone(),
                                    AsmOperand::Xmm(XmmReg::XMM14),
                                ));
                                new_instructions.push(AsmInstr::StoreIndirect(
                                    t,
                                    AsmOperand::Xmm(XmmReg::XMM14),
                                    Reg::R11,
                                ));
                            } else {
                                new_instructions.push(AsmInstr::Mov(
                                    t,
                                    src.clone(),
                                    AsmOperand::Reg(Reg::R10),
                                ));
                                new_instructions.push(AsmInstr::StoreIndirect(
                                    t,
                                    AsmOperand::Reg(Reg::R10),
                                    Reg::R11,
                                ));
                            }
                        } else {
                            new_instructions.push(AsmInstr::StoreIndirect(
                                t,
                                src.clone(),
                                Reg::R11,
                            ));
                        }
                    }
                    (None, None) => unreachable!(),
                }
            }
            // mov mem, mem
            AsmInstr::Mov(t, ref src, ref dst)
                if in_vector_register(t) && is_memory(src) && is_memory(dst) =>
            {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    src.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                new_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Xmm(XmmReg::XMM14),
                    dst.clone(),
                ));
            }
            AsmInstr::Mov(t, ref src, ref dst) if is_memory(src) && is_memory(dst) => {
                new_instructions.push(AsmInstr::Mov(t, src.clone(), AsmOperand::Reg(Reg::R10)));
                new_instructions.push(AsmInstr::Mov(t, AsmOperand::Reg(Reg::R10), dst.clone()));
            }
            AsmInstr::Movsx(st, dt, ref src, ref dst) if st == dt => {
                new_instructions.push(AsmInstr::Mov(dt, src.clone(), dst.clone()));
            }
            // movsx with memory dst (movslq can't write to memory)
            AsmInstr::Movsx(st, dt, ref src, ref dst) if is_memory(dst) => {
                new_instructions.push(AsmInstr::Movsx(
                    st,
                    dt,
                    src.clone(),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(dt, AsmOperand::Reg(Reg::R10), dst.clone()));
            }
            // movzx with memory dst
            AsmInstr::MovZeroExtend(st, dt, ref src, ref dst) if is_memory(dst) => {
                new_instructions.push(AsmInstr::MovZeroExtend(
                    st,
                    dt,
                    src.clone(),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(dt, AsmOperand::Reg(Reg::R10), dst.clone()));
            }
            // full multiply / divide cannot use immediate operands
            AsmInstr::MulFull(t, AsmOperand::Imm(val)) => {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::MulFull(t, AsmOperand::Reg(Reg::R10)));
            }
            // idiv imm / div imm
            AsmInstr::Idiv(t, AsmOperand::Imm(val)) => {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Idiv(t, AsmOperand::Reg(Reg::R10)));
            }
            AsmInstr::Div(t, AsmOperand::Imm(val)) => {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Div(t, AsmOperand::Reg(Reg::R10)));
            }
            // mul with memory dst (integer only)
            AsmInstr::Binary(AsmType::Byte, AsmBinaryOp::Mul, ref src, ref dst) => {
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Longword,
                    AsmOperand::Imm(0),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Longword,
                    AsmOperand::Imm(0),
                    AsmOperand::Reg(Reg::R11),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Byte,
                    src.clone(),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Byte,
                    dst.clone(),
                    AsmOperand::Reg(Reg::R11),
                ));
                new_instructions.push(AsmInstr::Binary(
                    AsmType::Longword,
                    AsmBinaryOp::Mul,
                    AsmOperand::Reg(Reg::R10),
                    AsmOperand::Reg(Reg::R11),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Byte,
                    AsmOperand::Reg(Reg::R11),
                    dst.clone(),
                ));
            }
            AsmInstr::Binary(t, AsmBinaryOp::Mul, ref src, ref dst)
                if is_memory(dst) && !matches!(t, AsmType::Float | AsmType::Double) =>
            {
                if is_memory(src) {
                    new_instructions.push(AsmInstr::Mov(t, src.clone(), AsmOperand::Reg(Reg::R10)));
                    new_instructions.push(AsmInstr::Mov(t, dst.clone(), AsmOperand::Reg(Reg::R11)));
                    new_instructions.push(AsmInstr::Binary(
                        t,
                        AsmBinaryOp::Mul,
                        AsmOperand::Reg(Reg::R10),
                        AsmOperand::Reg(Reg::R11),
                    ));
                    new_instructions.push(AsmInstr::Mov(t, AsmOperand::Reg(Reg::R11), dst.clone()));
                } else {
                    new_instructions.push(AsmInstr::Mov(t, dst.clone(), AsmOperand::Reg(Reg::R11)));
                    new_instructions.push(AsmInstr::Binary(
                        t,
                        AsmBinaryOp::Mul,
                        src.clone(),
                        AsmOperand::Reg(Reg::R11),
                    ));
                    new_instructions.push(AsmInstr::Mov(t, AsmOperand::Reg(Reg::R11), dst.clone()));
                }
            }
            // double binary mem, mem
            // double binary: dst must be XMM register
            AsmInstr::Binary(t @ (AsmType::Float | AsmType::Double), ref op, ref src, ref dst)
                if is_memory(dst) || is_memory(src) =>
            {
                // Load dst into XMM14 (for operations like addsd, dst is both src and dest)
                let dst_xmm = AsmOperand::Xmm(XmmReg::XMM14);
                new_instructions.push(AsmInstr::Mov(t, dst.clone(), dst_xmm.clone()));
                let src_op = if is_memory(src) && !matches!(src, AsmOperand::Xmm(_)) {
                    // src can be memory for SSE ops like addsd mem, xmm
                    src.clone()
                } else {
                    src.clone()
                };
                new_instructions.push(AsmInstr::Binary(t, op.clone(), src_op, dst_xmm.clone()));
                new_instructions.push(AsmInstr::Mov(t, dst_xmm, dst.clone()));
            }
            // binary mem, mem (integer)
            AsmInstr::Binary(t, ref op, ref src, ref dst) if is_memory(src) && is_memory(dst) => {
                new_instructions.push(AsmInstr::Mov(t, src.clone(), AsmOperand::Reg(Reg::R10)));
                new_instructions.push(AsmInstr::Binary(
                    t,
                    op.clone(),
                    AsmOperand::Reg(Reg::R10),
                    dst.clone(),
                ));
            }
            // double cmp: comisd src, dst — dst MUST be xmm register
            AsmInstr::Cmp(t @ (AsmType::Float | AsmType::Double), ref src, ref dst)
                if !matches!(dst, AsmOperand::Xmm(_)) =>
            {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    dst.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                new_instructions.push(AsmInstr::Cmp(
                    t,
                    src.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
            }
            AsmInstr::Cvtss2sd(ref src, ref dst) if !matches!(dst, AsmOperand::Xmm(_)) => {
                new_instructions.push(AsmInstr::Cvtss2sd(
                    src.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Double,
                    AsmOperand::Xmm(XmmReg::XMM14),
                    dst.clone(),
                ));
            }
            AsmInstr::Cvtsd2ss(ref src, ref dst) if !matches!(dst, AsmOperand::Xmm(_)) => {
                new_instructions.push(AsmInstr::Cvtsd2ss(
                    src.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Float,
                    AsmOperand::Xmm(XmmReg::XMM14),
                    dst.clone(),
                ));
            }
            // cmp mem, mem
            AsmInstr::Cmp(t, ref src, ref dst) if is_memory(src) && is_memory(dst) => {
                new_instructions.push(AsmInstr::Mov(t, src.clone(), AsmOperand::Reg(Reg::R10)));
                new_instructions.push(AsmInstr::Cmp(t, AsmOperand::Reg(Reg::R10), dst.clone()));
            }
            // cmp src, imm (dst can't be immediate)
            AsmInstr::Cmp(t, ref src, AsmOperand::Imm(val)) => {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R11),
                ));
                new_instructions.push(AsmInstr::Cmp(t, src.clone(), AsmOperand::Reg(Reg::R11)));
            }
            // cmp with large immediate src that doesn't fit in 32 bits
            AsmInstr::Cmp(AsmType::Quadword, AsmOperand::Imm(val), ref dst)
                if (val > i32::MAX as i64 || val < i32::MIN as i64) =>
            {
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Cmp(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    dst.clone(),
                ));
            }
            // binary with large immediate for quadword
            AsmInstr::Binary(AsmType::Quadword, ref op, AsmOperand::Imm(val), ref dst)
                if (val > i32::MAX as i64 || val < i32::MIN as i64) =>
            {
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Binary(
                    AsmType::Quadword,
                    op.clone(),
                    AsmOperand::Reg(Reg::R10),
                    dst.clone(),
                ));
            }
            // mov with large immediate for quadword
            AsmInstr::Mov(AsmType::Quadword, AsmOperand::Imm(val), ref dst)
                if (val > i32::MAX as i64 || val < i32::MIN as i64) && is_memory(dst) =>
            {
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    dst.clone(),
                ));
            }
            // cvtsi2sd with immediate src
            AsmInstr::Cvtsi2sd(t, AsmOperand::Imm(val), ref dst) => {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R10),
                ));
                if is_memory(dst) {
                    new_instructions.push(AsmInstr::Cvtsi2sd(
                        t,
                        AsmOperand::Reg(Reg::R10),
                        AsmOperand::Xmm(XmmReg::XMM14),
                    ));
                    new_instructions.push(AsmInstr::Mov(
                        AsmType::Double,
                        AsmOperand::Xmm(XmmReg::XMM14),
                        dst.clone(),
                    ));
                } else {
                    new_instructions.push(AsmInstr::Cvtsi2sd(
                        t,
                        AsmOperand::Reg(Reg::R10),
                        dst.clone(),
                    ));
                }
            }
            // cvtsi2ss with immediate src
            AsmInstr::Cvtsi2ss(t, AsmOperand::Imm(val), ref dst) => {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Imm(val),
                    AsmOperand::Reg(Reg::R10),
                ));
                if is_memory(dst) {
                    new_instructions.push(AsmInstr::Cvtsi2ss(
                        t,
                        AsmOperand::Reg(Reg::R10),
                        AsmOperand::Xmm(XmmReg::XMM14),
                    ));
                    new_instructions.push(AsmInstr::Mov(
                        AsmType::Float,
                        AsmOperand::Xmm(XmmReg::XMM14),
                        dst.clone(),
                    ));
                } else {
                    new_instructions.push(AsmInstr::Cvtsi2ss(
                        t,
                        AsmOperand::Reg(Reg::R10),
                        dst.clone(),
                    ));
                }
            }
            // cvtsi2sd with memory dst
            AsmInstr::Cvtsi2sd(t, ref src, ref dst) if is_memory(dst) => {
                new_instructions.push(AsmInstr::Cvtsi2sd(
                    t,
                    src.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Double,
                    AsmOperand::Xmm(XmmReg::XMM14),
                    dst.clone(),
                ));
            }
            // cvtsi2ss with memory dst
            AsmInstr::Cvtsi2ss(t, ref src, ref dst) if is_memory(dst) => {
                new_instructions.push(AsmInstr::Cvtsi2ss(
                    t,
                    src.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Float,
                    AsmOperand::Xmm(XmmReg::XMM14),
                    dst.clone(),
                ));
            }
            // cvttsd2si with memory src AND memory dst
            AsmInstr::Cvttsd2si(t, ref src, ref dst) if is_memory(src) && is_memory(dst) => {
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Double,
                    src.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                new_instructions.push(AsmInstr::Cvttsd2si(
                    t,
                    AsmOperand::Xmm(XmmReg::XMM14),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(t, AsmOperand::Reg(Reg::R10), dst.clone()));
            }
            // cvttss2si with memory src AND memory dst
            AsmInstr::Cvttss2si(t, ref src, ref dst) if is_memory(src) && is_memory(dst) => {
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Float,
                    src.clone(),
                    AsmOperand::Xmm(XmmReg::XMM14),
                ));
                new_instructions.push(AsmInstr::Cvttss2si(
                    t,
                    AsmOperand::Xmm(XmmReg::XMM14),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(t, AsmOperand::Reg(Reg::R10), dst.clone()));
            }
            AsmInstr::Cvttsd2si(t, ref src, ref dst) if is_memory(dst) => {
                new_instructions.push(AsmInstr::Cvttsd2si(
                    t,
                    src.clone(),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(t, AsmOperand::Reg(Reg::R10), dst.clone()));
            }
            AsmInstr::Cvttss2si(t, ref src, ref dst) if is_memory(dst) => {
                new_instructions.push(AsmInstr::Cvttss2si(
                    t,
                    src.clone(),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(t, AsmOperand::Reg(Reg::R10), dst.clone()));
            }
            // lea with memory dst
            AsmInstr::Lea(ref src, ref dst) if is_memory(dst) => {
                new_instructions.push(AsmInstr::Lea(src.clone(), AsmOperand::Reg(Reg::R10)));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    dst.clone(),
                ));
            }
            // An x87 load of an immediate stores it on the stack first, and only
            // a register can hold a full 64-bit immediate.
            AsmInstr::X87Load(t @ AsmType::Quadword, AsmOperand::Imm(value))
                if i32::try_from(value).is_err() =>
            {
                new_instructions.push(AsmInstr::Mov(
                    t,
                    AsmOperand::Imm(value),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::X87Load(t, AsmOperand::Reg(Reg::R10)));
            }
            // The address of a label is computed with lea, too
            AsmInstr::LoadLabelAddress(ref label, ref dst) if is_memory(dst) => {
                new_instructions.push(AsmInstr::LoadLabelAddress(
                    label.clone(),
                    AsmOperand::Reg(Reg::R10),
                ));
                new_instructions.push(AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::R10),
                    dst.clone(),
                ));
            }
            AsmInstr::Vector(vector) => {
                vector.legalize(&[XmmReg::XMM14, XmmReg::XMM15], &mut new_instructions);
            }
            // LoadIndirect with memory dst
            AsmInstr::LoadIndirect(t, ref reg, ref dst) if is_memory(dst) => {
                if in_vector_register(t) {
                    new_instructions.push(AsmInstr::LoadIndirect(
                        t,
                        *reg,
                        AsmOperand::Xmm(XmmReg::XMM14),
                    ));
                    new_instructions.push(AsmInstr::Mov(
                        t,
                        AsmOperand::Xmm(XmmReg::XMM14),
                        dst.clone(),
                    ));
                } else {
                    new_instructions.push(AsmInstr::LoadIndirect(
                        t,
                        *reg,
                        AsmOperand::Reg(Reg::R10),
                    ));
                    new_instructions.push(AsmInstr::Mov(t, AsmOperand::Reg(Reg::R10), dst.clone()));
                }
            }
            // StoreIndirect with memory src
            AsmInstr::StoreIndirect(t, ref src, ref reg) if is_memory(src) => {
                if in_vector_register(t) {
                    new_instructions.push(AsmInstr::Mov(
                        t,
                        src.clone(),
                        AsmOperand::Xmm(XmmReg::XMM14),
                    ));
                    new_instructions.push(AsmInstr::StoreIndirect(
                        t,
                        AsmOperand::Xmm(XmmReg::XMM14),
                        *reg,
                    ));
                } else {
                    new_instructions.push(AsmInstr::Mov(t, src.clone(), AsmOperand::Reg(Reg::R10)));
                    new_instructions.push(AsmInstr::StoreIndirect(
                        t,
                        AsmOperand::Reg(Reg::R10),
                        *reg,
                    ));
                }
            }
            // Ret → pop callee-saved registers (reverse order), then epilogue
            instr @ (AsmInstr::Ret | AsmInstr::Unreachable | AsmInstr::NonlocalJmp(_)) => {
                for reg in callee_saved.iter().rev() {
                    new_instructions.push(AsmInstr::Pop(*reg));
                }
                new_instructions.push(instr);
            }
            other => {
                new_instructions.push(other);
            }
        }
    }

    new_instructions.retain(|instr| match instr {
        AsmInstr::Mov(AsmType::Longword, AsmOperand::Reg(src), AsmOperand::Reg(dst))
            if src == dst =>
        {
            true
        }
        AsmInstr::Mov(_, src, dst) => src != dst,
        _ => true,
    });
    func.instructions = new_instructions;
    Ok(())
}

fn assert_no_pseudo_operand(op: &AsmOperand, instr: &AsmInstr) -> Result<(), String> {
    if matches!(op, AsmOperand::Pseudo(_) | AsmOperand::PseudoMem(_, _)) {
        return Err(format!(
            "unlowered pseudo operand in final assembly: {:?} in {:?}",
            op, instr
        ));
    }
    if let Some(offset) = stack_offset_exceeds_disp32(op) {
        return Err(format!(
            "unencodable x86-64 stack displacement {} after fixup: {:?}",
            offset, instr
        ));
    }
    Ok(())
}

fn verify_final_function(func: &AsmFunction) -> Result<(), String> {
    for instr in &func.instructions {
        match instr {
            AsmInstr::Mov(_, src, dst)
            | AsmInstr::Binary(_, _, src, dst)
            | AsmInstr::Cmp(_, src, dst)
            | AsmInstr::Cvtsi2sd(_, src, dst)
            | AsmInstr::Cvttsd2si(_, src, dst)
            | AsmInstr::Lea(src, dst) => {
                assert_no_pseudo_operand(src, instr)?;
                assert_no_pseudo_operand(dst, instr)?;
            }
            AsmInstr::Movsx(_, _, src, dst) | AsmInstr::MovZeroExtend(_, _, src, dst) => {
                assert_no_pseudo_operand(src, instr)?;
                assert_no_pseudo_operand(dst, instr)?;
                if is_memory(dst) {
                    return Err(format!(
                        "extension instruction has memory destination after fixup: {:?}",
                        instr
                    ));
                }
            }
            AsmInstr::Unary(_, _, op)
            | AsmInstr::MulFull(_, op)
            | AsmInstr::Idiv(_, op)
            | AsmInstr::Div(_, op)
            | AsmInstr::SetCC(_, op)
            | AsmInstr::Push(op) => {
                assert_no_pseudo_operand(op, instr)?;
            }
            AsmInstr::LoadIndirect(_, _, dst)
            | AsmInstr::StoreIndirect(_, dst, _)
            | AsmInstr::AtomicRmw(_, _, _, dst)
            | AsmInstr::AtomicExchange(_, dst)
            | AsmInstr::AtomicCompareExchange(_, dst)
            | AsmInstr::AtomicCompareSwap(_, _, dst) => {
                assert_no_pseudo_operand(dst, instr)?;
            }
            AsmInstr::CopyToStackArg { src_ptr, .. } => {
                assert_no_pseudo_operand(src_ptr, instr)?;
            }
            AsmInstr::CopyFromStackArg { dst, .. } => {
                assert_no_pseudo_operand(dst, instr)?;
            }
            AsmInstr::X87Load(_, src)
            | AsmInstr::X87Store(src)
            | AsmInstr::X87StoreFloat(_, src) => {
                assert_no_pseudo_operand(src, instr)?;
            }
            AsmInstr::X87StoreInt(_, dst) => {
                assert_no_pseudo_operand(dst, instr)?;
            }
            AsmInstr::X87LoadIndirect(_, _) | AsmInstr::X87StoreIndirect(_) => {}
            _ => {}
        }

        match instr {
            AsmInstr::Mov(_, src, dst) if is_memory(src) && is_memory(dst) => {
                return Err(format!(
                    "memory-to-memory mov after fixup in {}: {:?}",
                    func.name, instr
                ));
            }
            AsmInstr::Binary(AsmType::Double, _, _, dst) if !matches!(dst, AsmOperand::Xmm(_)) => {
                return Err(format!(
                    "double binary destination is not an XMM register in {}: {:?}",
                    func.name, instr
                ));
            }
            AsmInstr::Binary(_, _, src, dst) if is_memory(src) && is_memory(dst) => {
                return Err(format!(
                    "memory-to-memory binary instruction after fixup in {}: {:?}",
                    func.name, instr
                ));
            }
            AsmInstr::Cmp(_, src, dst) if is_memory(src) && is_memory(dst) => {
                return Err(format!(
                    "memory-to-memory cmp after fixup in {}: {:?}",
                    func.name, instr
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

// ============================================================
// Public API
// ============================================================

fn compute_ret_regs(
    func: &TackyFunction,
    vectors: &IndexMap<String, usize>,
    types: &IndexMap<String, CType>,
    var_struct_tags: &HashMap<String, String>,
    struct_defs: &IndexMap<String, StructDef>,
) -> Vec<crate::backend::regalloc::RegId> {
    use crate::backend::regalloc::RegId;
    for instr in &func.body {
        match instr {
            TackyInstr::Return(TackyVal::DoubleConstant(_)) => {
                return vec![RegId::Xmm(XmmReg::XMM0)];
            }
            TackyInstr::Return(TackyVal::Constant(_)) => {
                return match func.return_type {
                    CType::Float | CType::Double | CType::LongDouble => {
                        vec![RegId::Xmm(XmmReg::XMM0)]
                    }
                    CType::Int128 | CType::UInt128 => vec![RegId::Gp(Reg::AX), RegId::Gp(Reg::DX)],
                    CType::Void => vec![],
                    _ => vec![RegId::Gp(Reg::AX)],
                };
            }
            TackyInstr::Return(TackyVal::Int128Constant(_))
            | TackyInstr::Return(TackyVal::UInt128Constant(_)) => {
                return vec![RegId::Gp(Reg::AX), RegId::Gp(Reg::DX)];
            }
            TackyInstr::Return(TackyVal::Var(name)) if vectors.contains_key(name) => {
                return vec![RegId::Xmm(XmmReg::XMM0)];
            }
            TackyInstr::Return(TackyVal::Var(name)) => {
                let ct = types.get(name).copied().unwrap_or(CType::Int);
                return match ct {
                    CType::Float | CType::Double => vec![RegId::Xmm(XmmReg::XMM0)],
                    CType::Int128 | CType::UInt128 => vec![RegId::Gp(Reg::AX), RegId::Gp(Reg::DX)],
                    CType::Void => vec![],
                    CType::Struct => {
                        let mut regs = Vec::with_capacity(2);
                        if let Some(tag) = var_struct_tags.get(name) {
                            if let Some(def) = struct_defs.get(tag) {
                                let classes = def.classify_with(struct_defs);
                                let int_rets = [Reg::AX, Reg::DX];
                                let sse_rets = [XmmReg::XMM0, XmmReg::XMM1];
                                let (mut ir, mut sr) = (0usize, 0usize);
                                for c in &classes {
                                    match c {
                                        ParamClass::Integer => {
                                            regs.push(RegId::Gp(int_rets[ir]));
                                            ir += 1;
                                        }
                                        ParamClass::Sse => {
                                            regs.push(RegId::Xmm(sse_rets[sr]));
                                            sr += 1;
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                        if regs.is_empty() {
                            vec![RegId::Gp(Reg::AX)]
                        } else {
                            regs
                        }
                    }
                    _ => vec![RegId::Gp(Reg::AX)],
                };
            }
            _ => {}
        }
    }
    vec![] // void function
}

pub fn gen(
    program: &TackyProgram,
    target: &Target,
    no_coalescing: bool,
) -> Result<AsmProgram, String> {
    gen_with_options(program, target, no_coalescing, false)
}

/// Tidy up allocated code. The result is only good for emission.
pub fn optimize(program: &mut AsmProgram) {
    for item in &mut program.top_level {
        if let AsmTopLevel::Function(func) = item {
            super::peephole::run(func);
        }
    }
}

pub fn gen_with_options(
    program: &TackyProgram,
    target: &Target,
    no_coalescing: bool,
    general_regs_only: bool,
) -> Result<AsmProgram, String> {
    let static_vars = &program.global_vars;
    let types = &program.symbol_types;
    let array_sizes = &program.array_sizes;
    let alignments = &program.symbol_alignments;
    // Only Mach-O needs GOT indirection for undefined data symbols: the ELF
    // linker resolves a direct RIP-relative reference with a copy relocation,
    // while ld64 rejects it ("target does not have address"). Leaving the set
    // empty elsewhere keeps every other target's addressing untouched.
    let empty_externs = std::collections::HashSet::new();
    let extern_vars = if target.os == TargetOs::MacOs {
        &program.extern_vars
    } else {
        &empty_externs
    };
    let mut local_function_names: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(program.top_level.len());
    for tl in &program.top_level {
        if let TackyTopLevel::Function(tf) = tl {
            local_function_names.insert(tf.name.clone());
        }
    }
    let mut top_level = Vec::with_capacity(program.top_level.len());
    let mut debug_frames = HashMap::new();
    let mut static_doubles = Vec::with_capacity(program.top_level.len());
    let mut static_floats = Vec::with_capacity(program.top_level.len());
    // Copy propagation may pass a register variable in place of an object.
    let mut vectors = program.short_vectors.clone();
    for (name, ty) in types {
        if *ty == CType::Vector128 {
            vectors.insert(name.clone(), 16);
        }
    }
    let function_ctx = X86FunctionContext {
        vectors: &vectors,
        array_sizes: &program.array_sizes,
        alignments: &program.symbol_alignments,
        general_regs_only,
        types,
        var_struct_tags: &program.var_struct_tags,
        struct_defs: &program.struct_defs,
        local_function_names: &local_function_names,
    };

    for tl in &program.top_level {
        match tl {
            TackyTopLevel::Function(tf) => {
                let mut asm_func =
                    convert_function(tf, &function_ctx, &mut static_doubles, &mut static_floats)?;

                fuse_setcc_branches(&mut asm_func);

                // Compute aliased variables (address-taken + static)
                let aliased = crate::backend::common::AliasedVars::new(&tf.body, static_vars);

                // Compute return value registers for EXIT node liveness
                let ret_regs = compute_ret_regs(
                    tf,
                    &vectors,
                    types,
                    &program.var_struct_tags,
                    &program.struct_defs,
                );

                let debug = tf
                    .body
                    .iter()
                    .any(|i| matches!(i, TackyInstr::SourceLine(_)));
                // Pin user objects in a stable home when requesting line and
                // variable information. Temporaries are still register allocated.
                let allocation = crate::backend::regalloc::allocate_registers(
                    &mut asm_func,
                    |name| aliased.contains(name) || (debug && !name.starts_with("__rnqcc_")),
                    types,
                    array_sizes,
                    &ret_regs,
                    &crate::backend::regalloc::X86_64_REG_ALLOC_PROFILE,
                    no_coalescing,
                );

                // Phase 2: replace remaining pseudos with stack slots
                let replace_ctx = ReplacePseudoContext {
                    statics: static_vars,
                    externs: extern_vars,
                    tls_vars: &program.thread_local_vars,
                    types,
                    arr_sizes: array_sizes,
                    alignments,
                    var_struct_tags: &program.var_struct_tags,
                    struct_defs: &program.struct_defs,
                };
                let (stack_size, slots) = replace_pseudos(&mut asm_func, &replace_ctx)?;
                if debug {
                    debug_frames.insert(tf.name.clone(), DebugFrame { register: 6, slots });
                }

                // Phase 3: fix up instructions + callee-saved register handling
                fixup_instructions(&mut asm_func, stack_size, &allocation.callee_saved)?;
                verify_final_function(&asm_func)?;
                top_level.push(AsmTopLevel::Function(asm_func));
            }
            TackyTopLevel::StaticVar(sv) => {
                top_level.push(AsmTopLevel::StaticVar(AsmStaticVar {
                    name: sv.name.clone(),
                    global: sv.global,
                    thread_local: sv.thread_local,
                    alignment: sv.alignment,
                    init_values: sv.init_values.clone(),
                    tentative: sv.tentative,
                }));
            }
            TackyTopLevel::StaticConstant(sc) => {
                top_level.push(AsmTopLevel::StaticConstant(AsmStaticConstant {
                    name: sc.name.clone(),
                    alignment: sc.alignment,
                    init: sc.init.clone(),
                }));
            }
            TackyTopLevel::Alias { name, target } => {
                top_level.push(AsmTopLevel::Alias {
                    name: name.clone(),
                    target: target.clone(),
                });
            }
        }
    }

    // Emit double constants as static data
    for (label, value) in static_floats {
        top_level.push(AsmTopLevel::StaticVar(AsmStaticVar {
            name: label,
            global: false,
            thread_local: false,
            alignment: 4,
            init_values: vec![StaticInit::FloatInit(value)],
            tentative: false,
        }));
    }

    for (label, value) in static_doubles {
        top_level.push(AsmTopLevel::StaticVar(AsmStaticVar {
            name: label,
            global: false,
            thread_local: false,
            alignment: 16,
            init_values: vec![StaticInit::DoubleInit(value)],
            tentative: false,
        }));
    }

    Ok(AsmProgram {
        top_level,
        debug_frames,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::regalloc::RegId;
    use std::collections::HashSet;

    #[test]
    fn comparison_stores_fit_a_spilled_bool() {
        for input in [CType::Int, CType::Double, CType::Int128] {
            let types = IndexMap::from([
                ("value".to_owned(), input),
                ("result".to_owned(), CType::Bool),
            ]);
            let mut out = Vec::new();
            convert_binary(
                &TackyBinaryOp::NotEqual,
                &TackyVal::Var("value".into()),
                &TackyVal::Constant(0),
                &TackyVal::Var("result".into()),
                &mut BinaryContext {
                    types: &types,
                    out: &mut out,
                    static_doubles: &mut Vec::new(),
                    static_floats: &mut Vec::new(),
                    label_counter: &mut 0,
                    function_name: "test",
                },
            )
            .unwrap();
            assert!(out
                .iter()
                .any(|i| matches!(i, AsmInstr::SetCC(_, AsmOperand::Pseudo(n)) if n == "result")));
            for instr in out {
                if let AsmInstr::Mov(width, _, AsmOperand::Pseudo(name)) = instr {
                    if name == "result" {
                        assert_eq!(width, AsmType::Byte);
                    }
                }
            }
        }
    }

    #[test]
    fn pseudo_memory_offsets_reject_narrowing_and_addition_overflow() {
        assert_eq!(pseudo_mem_offset(12, 8).unwrap(), 20);
        assert!(pseudo_mem_offset(i64::from(i32::MAX) + 1, 0).is_err());
        assert!(pseudo_mem_offset(i64::MAX, 1).is_err());
    }

    fn function_returning(return_type: CType, val: TackyVal) -> TackyFunction {
        TackyFunction {
            name: "f".to_string(),
            return_type,
            params: Vec::new(),
            global: false,
            body: vec![TackyInstr::Return(val)],
            stack_params: HashSet::new(),
            memory_param_blocks: Vec::new(),
            struct_param_groups: Vec::new(),
            hfa_param_groups: Vec::new(),
            return_hfa: None,
            variadic: false,
            hidden_return: false,
        }
    }

    #[test]
    fn stack_memory_argument_layout_rejects_size_rounding_overflow() {
        let error = match StackArgLayout::for_memory_block(usize::MAX, 8) {
            Ok(_) => panic!("overflowing memory argument size should be rejected"),
            Err(error) => error,
        };
        assert!(error.contains("memory argument size overflow"), "{error}");
    }

    #[test]
    fn x86_64_preallocation_fuses_setcc_boolean_branch() {
        let mut function = AsmFunction {
            alignment: 1,
            name: "f".to_string(),
            global: false,
            instructions: vec![
                AsmInstr::Cmp(
                    AsmType::Longword,
                    AsmOperand::Imm(1),
                    AsmOperand::Pseudo("x".to_string()),
                ),
                AsmInstr::Mov(
                    AsmType::Longword,
                    AsmOperand::Imm(0),
                    AsmOperand::Pseudo("boolean".to_string()),
                ),
                AsmInstr::SetCC(CondCode::LE, AsmOperand::Pseudo("boolean".to_string())),
                AsmInstr::Cmp(
                    AsmType::Longword,
                    AsmOperand::Imm(0),
                    AsmOperand::Pseudo("boolean".to_string()),
                ),
                AsmInstr::JmpCC(CondCode::E, "false".to_string()),
                AsmInstr::Label("false".to_string()),
                AsmInstr::Ret,
            ],
        };

        fuse_setcc_branches(&mut function);

        assert_eq!(function.instructions.len(), 6);
        assert!(matches!(
            function.instructions.as_slice(),
            [
                AsmInstr::Cmp(AsmType::Longword, AsmOperand::Imm(1), AsmOperand::Pseudo(_)),
                AsmInstr::Mov(..),
                AsmInstr::SetCC(..),
                AsmInstr::JmpCC(CondCode::G, label),
                AsmInstr::Label(_),
                AsmInstr::Ret,
            ] if label == "false"
        ));
    }

    #[test]
    fn x86_64_ret_regs_include_both_halves_for_int128_constant_returns() {
        let types = IndexMap::new();
        let regs = compute_ret_regs(
            &function_returning(CType::Int128, TackyVal::Int128Constant(1)),
            &IndexMap::new(),
            &types,
            &HashMap::new(),
            &IndexMap::new(),
        );

        assert_eq!(regs, vec![RegId::Gp(Reg::AX), RegId::Gp(Reg::DX)]);
    }

    #[test]
    fn x86_64_ret_regs_include_both_halves_for_int128_variable_returns() {
        let mut types = IndexMap::new();
        types.insert("v".to_string(), CType::UInt128);
        let regs = compute_ret_regs(
            &function_returning(CType::UInt128, TackyVal::Var("v".to_string())),
            &IndexMap::new(),
            &types,
            &HashMap::new(),
            &IndexMap::new(),
        );

        assert_eq!(regs, vec![RegId::Gp(Reg::AX), RegId::Gp(Reg::DX)]);
    }

    #[test]
    fn x86_64_i128_part_moves_skip_exact_self_moves() {
        let mut out = Vec::new();
        emit_i128_parts_to_operands(
            &mut out,
            AsmOperand::Reg(Reg::AX),
            AsmOperand::Reg(Reg::DX),
            AsmOperand::Reg(Reg::AX),
            AsmOperand::Reg(Reg::DX),
        );

        assert!(out.is_empty());
    }

    #[test]
    fn x86_64_variable_i128_shift_skips_redundant_dst_precopy() -> Result<(), String> {
        let mut types = IndexMap::new();
        types.insert("x".to_string(), CType::UInt128);
        types.insert("n".to_string(), CType::Int);
        types.insert("dst".to_string(), CType::UInt128);
        let mut out = Vec::new();
        let mut static_doubles = Vec::new();
        let mut static_floats = Vec::new();
        let mut label_counter = 0;
        let mut ctx = BinaryContext {
            types: &types,
            out: &mut out,
            static_doubles: &mut static_doubles,
            static_floats: &mut static_floats,
            label_counter: &mut label_counter,
            function_name: "f",
        };

        convert_binary(
            &TackyBinaryOp::ShiftLeft,
            &TackyVal::Var("x".to_string()),
            &TackyVal::Var("n".to_string()),
            &TackyVal::Var("dst".to_string()),
            &mut ctx,
        )?;

        let loop_start = out
            .iter()
            .position(|instr| matches!(instr, AsmInstr::Label(label) if label.starts_with("i128_shift_loop.")))
            .expect("missing variable shift loop");
        let writes_dst_before_loop = out[..loop_start].iter().any(|instr| {
            matches!(
                instr,
                AsmInstr::Mov(
                    AsmType::Quadword,
                    _,
                    AsmOperand::PseudoMem(name, 0 | 8)
                ) if name == "dst"
            )
        });

        assert!(!writes_dst_before_loop, "{out:#?}");
        Ok(())
    }

    #[test]
    fn x86_64_out_of_range_constant_i128_shift_uses_variable_fallback() -> Result<(), String> {
        let mut types = IndexMap::new();
        types.insert("x".to_string(), CType::UInt128);
        types.insert("dst".to_string(), CType::UInt128);
        let mut out = Vec::new();
        let mut static_doubles = Vec::new();
        let mut static_floats = Vec::new();
        let mut label_counter = 0;
        let mut ctx = BinaryContext {
            types: &types,
            out: &mut out,
            static_doubles: &mut static_doubles,
            static_floats: &mut static_floats,
            label_counter: &mut label_counter,
            function_name: "f",
        };

        convert_binary(
            &TackyBinaryOp::ShiftLeft,
            &TackyVal::Var("x".to_string()),
            &TackyVal::Constant(128),
            &TackyVal::Var("dst".to_string()),
            &mut ctx,
        )?;

        assert!(
            out.iter()
                .any(|instr| matches!(instr, AsmInstr::Label(label) if label.starts_with("i128_shift_loop."))),
            "{out:#?}"
        );
        Ok(())
    }

    #[test]
    fn x86_64_fixup_removes_non_widening_self_moves() {
        let mut func = AsmFunction {
            alignment: 1,
            name: "f".to_string(),
            global: false,
            instructions: vec![
                AsmInstr::Mov(
                    AsmType::Quadword,
                    AsmOperand::Reg(Reg::AX),
                    AsmOperand::Reg(Reg::AX),
                ),
                AsmInstr::Mov(
                    AsmType::Longword,
                    AsmOperand::Reg(Reg::AX),
                    AsmOperand::Reg(Reg::AX),
                ),
            ],
        };

        fixup_instructions(&mut func, 0, &[]).unwrap();

        assert!(!func.instructions.iter().any(|instr| matches!(
            instr,
            AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Reg(Reg::AX),
                AsmOperand::Reg(Reg::AX)
            )
        )));
        assert!(func.instructions.iter().any(|instr| matches!(
            instr,
            AsmInstr::Mov(
                AsmType::Longword,
                AsmOperand::Reg(Reg::AX),
                AsmOperand::Reg(Reg::AX)
            )
        )));
    }

    #[test]
    fn x86_64_fixup_keeps_longword_register_self_moves_for_zero_extension() {
        let mut func = AsmFunction {
            alignment: 1,
            name: "f".to_string(),
            global: false,
            instructions: vec![AsmInstr::Mov(
                AsmType::Longword,
                AsmOperand::Reg(Reg::AX),
                AsmOperand::Reg(Reg::AX),
            )],
        };

        fixup_instructions(&mut func, 0, &[]).unwrap();

        assert!(func.instructions.iter().any(|instr| matches!(
            instr,
            AsmInstr::Mov(
                AsmType::Longword,
                AsmOperand::Reg(Reg::AX),
                AsmOperand::Reg(Reg::AX)
            )
        )));
    }

    #[test]
    fn x86_64_fixup_removes_longword_memory_self_moves() {
        let mut func = AsmFunction {
            alignment: 1,
            name: "f".to_string(),
            global: false,
            instructions: vec![AsmInstr::Mov(
                AsmType::Longword,
                AsmOperand::Stack(-4),
                AsmOperand::Stack(-4),
            )],
        };

        fixup_instructions(&mut func, 0, &[]).unwrap();

        assert!(!func.instructions.iter().any(|instr| matches!(
            instr,
            AsmInstr::Mov(
                AsmType::Longword,
                AsmOperand::Stack(-4),
                AsmOperand::Stack(-4)
            )
        )));
    }

    #[test]
    fn x86_64_fixup_rejects_stack_frame_size_overflow() {
        let mut func = AsmFunction {
            alignment: 1,
            name: "f".to_string(),
            global: false,
            instructions: Vec::new(),
        };
        let error = fixup_instructions(&mut func, i64::MAX, &[])
            .expect_err("overflowing stack frame size should be rejected");
        assert!(error.contains("stack frame size overflow"), "{error}");
    }
}
