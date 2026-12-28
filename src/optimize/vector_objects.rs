//! Keep vector objects in registers when they are only used whole.
//!
//! The generator gives every vector value an addressable object and moves it
//! with one register-sized load and store. An object that nothing reads or
//! writes in part becomes a variable of the register type itself.
use super::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use crate::types::*;
use std::collections::{HashMap, HashSet};

fn register_type(size: usize) -> Option<CType> {
    match size {
        8 => Some(CType::Double),
        16 => Some(CType::Vector128),
        32 => Some(CType::Vector256),
        _ => None,
    }
}

fn uses_registers(instr: &TackyInstr, program: &TackyProgram) -> bool {
    let (TackyInstr::CopyToOffset { src: value, .. }
    | TackyInstr::CopyFromOffset { dst: value, .. }
    | TackyInstr::Load { dst: value, .. }
    | TackyInstr::Store { src: value, .. }) = instr
    else {
        return false;
    };
    matches!(value, TackyVal::Var(name) if matches!(
        program.symbol_types.get(name),
        Some(CType::Vector128 | CType::Vector256 | CType::Double)))
}

pub(super) fn promote(program: &mut TackyProgram, static_vars: &HashSet<String>) {
    let mut functions = std::mem::take(&mut program.top_level);
    for item in &mut functions {
        if let TackyTopLevel::Function(func) = item {
            if func.body.iter().any(|instr| uses_registers(instr, program)) {
                promote_in_function(func, program, static_vars);
            }
        }
    }
    program.top_level = functions;
}

fn promote_in_function(
    func: &mut TackyFunction,
    program: &mut TackyProgram,
    static_vars: &HashSet<String>,
) {
    if func.body.iter().any(|instr| {
        matches!(
            instr,
            TackyInstr::BuiltinSetjmp { .. } | TackyInstr::BuiltinLongjmp { .. }
        ) || matches!(instr, TackyInstr::FunCall { name, .. } if name.contains("setjmp"))
    }) {
        return;
    }
    super::addresses::access_directly(
        func,
        &program.symbol_types,
        &program.array_sizes,
        static_vars,
    );
    // Objects seen moving through a register of their own size.
    let mut found: HashMap<String, CType> = HashMap::new();
    let mut rejected: HashSet<String> = HashSet::new();
    let value_type = |value: &TackyVal| match value {
        TackyVal::Var(name) => program.symbol_types.get(name).copied(),
        _ => None,
    };
    let object_type = |name: &str| register_type(*program.array_sizes.get(name)?);
    let passed_whole = |value: &TackyVal| matches!(value, TackyVal::Var(name) if program.short_vectors.contains_key(name));
    for instr in &func.body {
        match instr {
            TackyInstr::CopyToOffset {
                src: value,
                dst_name: name,
                offset,
            }
            | TackyInstr::CopyFromOffset {
                src_name: name,
                offset,
                dst: value,
            } => {
                let ty = value_type(value);
                if *offset == 0 && ty.is_some() && ty == object_type(name) {
                    found.insert(name.clone(), ty.unwrap_or(CType::Double));
                } else {
                    rejected.insert(name.clone());
                }
                if let TackyVal::Var(name) = value {
                    rejected.insert(name.clone());
                }
            }
            // Arguments and results travel in the same registers either way.
            TackyInstr::FunCall { args, dst, .. } => {
                for value in args.iter().chain([dst]) {
                    if let (TackyVal::Var(name), false) = (value, passed_whole(value)) {
                        rejected.insert(name.clone());
                    }
                }
                for_each_instr_source_var(instr, |name| {
                    let argument = |arg: &TackyVal| matches!(arg, TackyVal::Var(n) if n == name);
                    if !args.iter().any(argument) {
                        rejected.insert(name.to_owned());
                    }
                });
            }
            TackyInstr::Return(value) if passed_whole(value) => {}
            TackyInstr::InlineAsm(asm) => {
                for operand in &asm.operands {
                    let whole =
                        operand.kind == TackyAsmOperandKind::Fp && passed_whole(&operand.val);
                    if let (TackyVal::Var(name), false) = (&operand.val, whole) {
                        rejected.insert(name.clone());
                    }
                }
            }
            _ => {
                for_each_instr_source_var(instr, |name| {
                    rejected.insert(name.to_owned());
                });
                for_each_instr_defined_var(instr, |name| {
                    rejected.insert(name.to_owned());
                });
            }
        }
    }
    found.retain(|name, _| {
        !rejected.contains(name)
            && !static_vars.contains(name)
            && !func.memory_param_blocks.iter().any(|(_, n, _)| n == name)
            && !func.stack_params.contains(name)
            && (!func.params.contains(name) || program.short_vectors.contains_key(name))
            && !matches!(program.symbol_types.get(name), Some(CType::Struct))
    });
    if found.is_empty() {
        return;
    }
    for instr in &mut func.body {
        let copy = match instr {
            TackyInstr::CopyToOffset { src, dst_name, .. } if found.contains_key(dst_name) => {
                (src.clone(), TackyVal::Var(std::mem::take(dst_name)))
            }
            TackyInstr::CopyFromOffset { src_name, dst, .. } if found.contains_key(src_name) => {
                (TackyVal::Var(std::mem::take(src_name)), dst.clone())
            }
            _ => continue,
        };
        *instr = TackyInstr::Copy {
            src: copy.0,
            dst: copy.1,
        };
    }
    for (name, ty) in found {
        program.array_sizes.shift_remove(&name);
        program.symbol_types.insert(name, ty);
    }
}
