//! Bits which may be set in a scalar, across every definition of the name.
//! Unlike local copy propagation this also handles merges of distinct constants.
use super::constant_folding::fold_with_arguments;
use super::instr_utils::for_each_instr_defined_var;
use crate::types::{
    CType, StaticInit, TackyBinaryOp as Op, TackyFunction, TackyInstr as I, TackyProgram,
    TackyTopLevel as Item, TackyVal as V,
};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

type Masks = HashMap<String, u64>;
fn mask(v: &V, known: &Masks) -> u64 {
    match v {
        V::Constant(c) => *c as u64,
        V::Var(name) => known.get(name).copied().unwrap_or(u64::MAX),
        _ => u64::MAX,
    }
}

fn merge(masks: &mut Masks, name: &str, bits: u64) {
    *masks.entry(name.to_owned()).or_default() |= bits;
}

fn locals(
    f: &TackyFunction,
    types: &IndexMap<String, CType>,
    statics: &HashSet<String>,
    args: &Masks,
) -> Masks {
    let mut result = args.clone();
    let mut blocked = crate::cfg::find_aliased_vars(&f.body, &HashSet::new());
    blocked.extend(f.params.iter().cloned());
    // Only use a fact after considering every assignment, including back
    // edges and asm outputs. A new pass may learn more from the previous one.
    for _ in 0..16 {
        let mut next = args.clone();
        for i in &f.body {
            let bits = match i {
                I::Copy { src, .. } | I::ZeroExtend { src, .. } => mask(src, &result),
                // The retained masks below exclude the sign bit. Only
                // extend a named value whose source width has been checked.
                I::SignExtend {
                    src: src @ V::Var(_),
                    ..
                } => mask(src, &result),
                I::Binary {
                    op: Op::BitwiseOr,
                    left,
                    right,
                    ..
                } => mask(left, &result) | mask(right, &result),
                I::Binary {
                    op: Op::BitwiseAnd,
                    left,
                    right,
                    ..
                } => mask(left, &result) & mask(right, &result),
                _ => u64::MAX,
            };
            for_each_instr_defined_var(i, |name| {
                if !blocked.contains(name) && !statics.contains(name) {
                    merge(&mut next, name, bits);
                }
            });
        }
        next.retain(|name, bits| match types.get(name) {
            Some(CType::Char | CType::UnsignedPlainChar | CType::SChar | CType::UChar) => {
                *bits <= i8::MAX as u64
            }
            Some(CType::Short | CType::UShort) => *bits <= i16::MAX as u64,
            Some(CType::Int | CType::UInt) => *bits <= i32::MAX as u64,
            Some(CType::Bool) => *bits <= 1,
            Some(CType::ULong | CType::Long) => *bits <= i64::MAX as u64,
            _ => false,
        });
        if result == next {
            break;
        }
        result = next;
    }
    result
}

// Only use local statics with an integer initializer and no possible writes.
fn private_constants(
    program: &TackyProgram,
    owners: &HashMap<String, String>,
) -> HashMap<String, i64> {
    let mut known = HashMap::new();
    for item in &program.top_level {
        if let Item::StaticVar(s) = item {
            if owners.contains_key(&s.name) && !s.global && !s.thread_local {
                let value = match &s.init_values[..] {
                    [StaticInit::LongInit(c)] => *c,
                    [StaticInit::ULongInit(c)] => *c as i64,
                    [StaticInit::IntInit(c)] => i64::from(*c),
                    [StaticInit::UIntInit(c)] => i64::from(*c),
                    _ => continue,
                };
                known.insert(s.name.clone(), value);
            }
        }
    }
    for item in &program.top_level {
        match item {
            Item::Function(f) => {
                for i in &f.body {
                    for_each_instr_defined_var(i, |n| {
                        known.remove(n);
                    });
                    if let I::GetAddress { src: V::Var(n), .. } = i {
                        known.remove(n);
                    }
                }
            }
            Item::StaticVar(v) => {
                for init in &v.init_values {
                    if let StaticInit::PointerInit(n) | StaticInit::PointerInitOffset(n, _) = init {
                        known.remove(n);
                    }
                }
            }
            _ => (),
        }
    }
    known
}

pub(super) fn propagate(
    program: &mut TackyProgram,
    statics: &HashSet<String>,
    owners: &HashMap<String, String>,
) -> HashSet<String> {
    let types = &program.symbol_types;
    let mut changed = HashSet::new();
    let constants = private_constants(program, owners);
    let params = super::ipcp::private_parameters(program);
    let mut arguments: HashMap<String, Masks> = HashMap::new();
    for _ in 0..4 {
        let mut next = HashMap::<String, Masks>::new();
        for item in &mut program.top_level {
            let Item::Function(f) = item else { continue };
            if !f
                .body
                .iter()
                .any(|i| matches!(i, I::Binary { .. } | I::FunCall { .. }))
            {
                continue;
            }
            let empty = Masks::new();
            let facts = locals(f, types, statics, arguments.get(&f.name).unwrap_or(&empty));
            let mut literal = HashMap::new();
            for instr in &f.body {
                for_each_instr_defined_var(instr, |name| {
                    if !facts.contains_key(name) || f.params.iter().any(|p| p == name) {
                        return;
                    }
                    let value = match instr {
                        I::Copy {
                            src: V::Constant(c),
                            ..
                        } => Some(*c),
                        _ => None,
                    };
                    literal
                        .entry(name.to_owned())
                        .and_modify(|old| {
                            if *old != value {
                                *old = None
                            }
                        })
                        .or_insert(value);
                });
            }
            let mut known = HashMap::new();
            for (name, bits) in &facts {
                if *bits == 0 {
                    known.insert(name.clone(), 0);
                }
            }
            for name in super::instr_utils::referenced_static_vars(&f.body, statics) {
                if let Some(&c) = constants.get(&name) {
                    known.insert(name, c);
                }
            }
            if !known.is_empty() {
                let (folded, _) = fold_with_arguments(f.body.clone(), types, Some(&known));
                for (old, new) in f.body.iter_mut().zip(folded) {
                    if !matches!(old, I::FunCall { .. } | I::InlineAsm(_)) && *old != new {
                        *old = new;
                        changed.insert(f.name.clone());
                    }
                }
            }
            for i in &mut f.body {
                match i {
                    I::FunCall {
                        name,
                        args,
                        indirect: false,
                        ..
                    } => {
                        if let Some(names) = params.get(name) {
                            for (param, arg) in names.iter().zip(args) {
                                if let Some(param) = param {
                                    merge(
                                        next.entry(name.clone()).or_default(),
                                        param,
                                        mask(arg, &facts),
                                    );
                                }
                            }
                        }
                    }
                    I::Binary {
                        op,
                        left,
                        right,
                        dst,
                    } => {
                        let a = mask(left, &facts);
                        let b = mask(right, &facts);
                        let bound = match right {
                            V::Constant(v) => Some(*v),
                            V::Var(n) => literal.get(n).copied().flatten(),
                            _ => None,
                        };
                        let zero = match op {
                            Op::BitwiseAnd => a & b == 0,
                            Op::GreaterThan => bound.is_some_and(|c| c >= 0 && a <= c as u64),
                            Op::GreaterEqual => bound.is_some_and(|c| c >= 0 && a < c as u64),
                            _ => false,
                        };
                        if zero {
                            *i = I::Copy {
                                src: V::Constant(0),
                                dst: dst.clone(),
                            };
                            changed.insert(f.name.clone());
                        }
                    }
                    _ => (),
                }
            }
        }
        if next == arguments {
            break;
        }
        arguments = next;
    }
    changed
}
