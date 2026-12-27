//! Bounded evaluation of internal helpers that walk immutable integer tables.
//! An unknown input, side effect or exhausted instruction budget leaves the
//! original function intact.
use super::{integer_at, CType, HashMap, HashSet, IndexMap, Item, StaticInit, TackyFunction, I, V};
use crate::optimize::constant_folding::{
    cast_integer_constant, evaluate_integer, is_integer_scalar_type,
};
use crate::optimize::instr_utils::for_each_instr_defined_var;

type Tables<'a> = HashMap<&'a str, &'a [StaticInit]>;

fn evaluate(
    f: &TackyFunction,
    types: &IndexMap<String, CType>,
    tables: &Tables<'_>,
) -> Option<i64> {
    let labels: HashMap<_, _> = f
        .body
        .iter()
        .enumerate()
        .filter_map(|(i, instr)| {
            if let I::Label(label) = instr {
                Some((label, i))
            } else {
                None
            }
        })
        .collect();
    let mut values = HashMap::new();
    let mut pointers = HashMap::new();
    let mut pc = 0;
    for _ in 0..4096 {
        let instr = f.body.get(pc)?;
        pc += 1;
        let integer = |v: &V| match v {
            V::Var(n) => values.get(n).copied(),
            V::Constant(k) => Some(*k),
            _ => None,
        };
        match instr {
            I::Nop | I::Label(_) | I::SourceLine(_) => {}
            I::Jump(target) => pc = *labels.get(target)?,
            I::JumpIfZero(src, target) | I::JumpIfNotZero(src, target) => {
                if (integer(src)? == 0) == matches!(instr, I::JumpIfZero(..)) {
                    pc = *labels.get(target)?;
                }
            }
            I::GetAddress {
                src: V::Var(n),
                dst: V::Var(dst),
            } => {
                pointers.insert(dst, (*tables.get(n.as_str())?, 0_i64));
            }
            I::AddPtr {
                ptr: V::Var(ptr),
                index,
                scale,
                dst: V::Var(dst),
            } => {
                let &(init, offset) = pointers.get(ptr)?;
                let delta = integer(index)?.checked_mul(*scale)?;
                pointers.insert(dst, (init, offset.checked_add(delta)?));
            }
            I::Load {
                volatile: false,
                src_ptr: V::Var(ptr),
                dst: V::Var(dst),
            } => {
                let &(init, offset) = pointers.get(ptr)?;
                let ty = *types.get(dst)?;
                let value = integer_at(init, offset.try_into().ok()?, ty)?;
                values.insert(dst.clone(), cast_integer_constant(value, ty));
            }
            I::Return(src) => return Some(cast_integer_constant(integer(src)?, f.return_type)),
            _ => {
                let (name, value) = evaluate_integer(instr, types, |n| values.get(n).copied())?;
                values.insert(name.to_owned(), value);
            }
        }
    }
    None
}

pub(in crate::optimize) fn fold_tables(
    items: &mut [Item],
    types: &IndexMap<String, CType>,
    arrays: &HashSet<String>,
    statics: &HashSet<String>,
    external_labels: &HashSet<String>,
) {
    if arrays.is_empty() {
        return;
    }
    let mut tables = Tables::new();
    for item in items.iter() {
        if let Item::StaticVar(s) = item {
            if !s.global && !s.thread_local && arrays.contains(&s.name) {
                tables.insert(s.name.as_str(), &s.init_values);
            }
        }
    }
    let mut replacements = Vec::new();
    for (slot, item) in items.iter().enumerate() {
        let Item::Function(f) = item else { continue };
        if f.global || !f.params.is_empty() || f.variadic || f.hidden_return ||
            !is_integer_scalar_type(f.return_type) || f.return_type.size() > 8 ||
            f.body.len() > 128 ||
            !f.body.iter().any(|i| matches!(i, I::GetAddress { src: V::Var(n), .. } if tables.contains_key(n.as_str()))) {
            continue;
        }
        if f.body.iter().any(|i| {
            let mut writes_static = false;
            for_each_instr_defined_var(i, |n| writes_static |= statics.contains(n));
            writes_static || matches!(i, I::Label(l) if external_labels.contains(l))
        }) {
            continue;
        }
        if let Some(result) = evaluate(f, types, &tables) {
            replacements.push((slot, result));
        }
    }
    for (slot, result) in replacements {
        if let Item::Function(f) = &mut items[slot] {
            f.body = vec![I::Return(V::Constant(result))];
        }
    }
}
