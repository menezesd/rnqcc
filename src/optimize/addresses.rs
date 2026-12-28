//! Follow symbol-plus-offset expressions through compiler temporaries.
mod memory;
mod tables;
use super::constant_folding::fold_with_arguments;
use super::instr_utils::for_each_instr_defined_var;
use super::unreachable::unreachable_code_elimination;
use crate::types::{
    CType, StaticInit, TackyAsmOperandKind as Kind, TackyBinaryOp as Op, TackyFunction,
    TackyInstr as I, TackyProgram, TackyTopLevel as Item, TackyVal as V,
};
use indexmap::IndexMap;
pub(super) use memory::{access_directly, forward};
use std::collections::{HashMap, HashSet};
pub(super) use tables::fold_tables;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Address {
    name: String,
    offset: i64,
}

#[derive(Default)]
struct Addresses(HashMap<String, Address>);

impl Addresses {
    fn get(&self, v: &V) -> Option<&Address> {
        let V::Var(name) = v else { return None };
        self.0.get(name)
    }

    fn set(&mut self, dst: &V, value: Address, types: &IndexMap<String, CType>) {
        if let V::Var(n) = dst {
            if n.starts_with("__rnqcc_tmp.")
                && matches!(
                    types.get(n),
                    Some(CType::Pointer | CType::Long | CType::ULong)
                )
            {
                self.0.insert(n.clone(), value);
            }
        }
    }

    fn offset(&self, v: &V, bytes: i64) -> Option<Address> {
        let base = self.get(v)?;
        Some(Address {
            name: base.name.clone(),
            offset: base.offset.checked_add(bytes)?,
        })
    }

    fn track(&mut self, i: &I, types: &IndexMap<String, CType>) {
        // Do not infer an address at a control-flow merge or through an
        // indirect store. Only exact pointer-width copies preserve the base.
        let next = match i {
            I::GetAddress {
                src: V::Var(n),
                dst,
            } => Some((
                dst,
                Address {
                    name: n.clone(),
                    offset: 0,
                },
            )),
            I::Copy { src, dst } => self.get(src).cloned().map(|a| (dst, a)),
            I::Binary {
                op: Op::Add,
                left,
                right: V::Constant(k),
                dst,
            } => self.offset(left, *k).map(|a| (dst, a)),
            I::Binary {
                op: Op::Sub,
                left,
                right: V::Constant(k),
                dst,
            } => k
                .checked_neg()
                .and_then(|bytes| self.offset(left, bytes))
                .map(|a| (dst, a)),
            I::AddPtr {
                ptr,
                index: V::Constant(k),
                scale,
                dst,
            } => k
                .checked_mul(*scale)
                .and_then(|bytes| self.offset(ptr, bytes))
                .map(|a| (dst, a)),
            I::Label(_)
            | I::FunCall { .. }
            | I::InlineAsm(_)
            | I::Store { .. }
            | I::BuiltinSetjmp { .. } => {
                self.0.clear();
                None
            }
            _ => None,
        };
        for_each_instr_defined_var(i, |n| {
            self.0.remove(n);
        });
        if let Some((dst, a)) = next {
            self.set(dst, a, types);
        }
    }
}

/// Resolve eligible ELF addresses both at an asm operand and at a call to
/// a wrapper. Keep the caller's actual argument and its side effects intact.
pub(super) fn fold_asm_symbols(
    body: &mut [I],
    types: &IndexMap<String, CType>,
    params: &HashMap<String, Address>,
    is_symbol: &impl Fn(&str) -> bool,
) -> HashMap<(usize, usize), Address> {
    let escaped = crate::cfg::find_aliased_vars(body, &HashSet::new());
    let mut known = Addresses(params.clone());
    let mut calls = HashMap::new();
    for (pos, i) in body.iter_mut().enumerate() {
        let resolve = |v: &V| known.get(v).filter(|a| is_symbol(&a.name));
        match i {
            I::InlineAsm(asm) => {
                for op in &mut asm.operands {
                    if op.kind == Kind::Relocatable {
                        if let Some(a) = resolve(&op.val) {
                            op.kind = Kind::Symbol(a.offset);
                            op.val = V::Var(a.name.clone());
                        }
                    }
                }
            }
            I::FunCall {
                args,
                indirect: false,
                ..
            } => {
                for (arg, v) in args.iter().enumerate() {
                    if let Some(a) = resolve(v) {
                        calls.insert((pos, arg), a.clone());
                    }
                }
            }
            _ => {}
        }
        if let I::FunCall { .. } = i {
            // A nested call in a later argument cannot rewrite an
            // unescaped pointer value already saved in a temporary.
            known
                .0
                .retain(|name, _| params.contains_key(name) || !escaped.contains(name));
            for_each_instr_defined_var(i, |n| {
                known.0.remove(n);
            });
        } else {
            known.track(i, types);
        }
        // Immutable parameters are valid on every path, even across a
        // label or a call that invalidates the local expression cache.
        if known.0.is_empty() && !params.is_empty() {
            known.0.clone_from(params);
        }
    }
    calls
}

// Infer a pointer result only when constant propagation on a copy of the
// helper leaves a single straight-line path. The original call still runs.
fn lookup(f: &TackyFunction, index: i64, types: &IndexMap<String, CType>) -> Option<Address> {
    let mut body = f.body.clone();
    let args = HashMap::from([(f.params[0].clone(), index)]);
    for _ in 0..8 {
        let (folded, changed) = fold_with_arguments(body, types, Some(&args));
        let (live, removed) = unreachable_code_elimination(folded, &HashSet::new());
        body = live;
        if !changed && !removed {
            break;
        }
    }
    let mut addresses = Addresses::default();
    for i in &body {
        match i {
            I::Return(v) => return addresses.get(v).cloned(),
            I::Jump(_)
            | I::JumpIfZero(..)
            | I::JumpIfNotZero(..)
            | I::NonlocalJump(_)
            | I::JumpIndirect(_) => return None,
            _ => addresses.track(i, types),
        }
    }
    None
}

fn integer_at(init: &[StaticInit], mut offset: usize, ty: CType) -> Option<i64> {
    use StaticInit::*;
    if !super::constant_folding::is_integer_scalar_type(ty) || ty.size() > 8 {
        return None;
    }
    for item in init {
        let size = item.byte_size();
        if offset >= size {
            offset -= size;
            continue;
        }
        if matches!(item, ZeroInit(_)) && size - offset >= ty.size() as usize {
            return Some(0);
        }
        // Only read an entire scalar of the same width. No padding,
        // type punning, relocated addresses or cross-field reads.
        if offset != 0 || size != ty.size() as usize {
            return None;
        }
        return Some(match item {
            CharInit(n) => i64::from(*n),
            UCharInit(n) => i64::from(*n),
            ShortInit(n) => i64::from(*n),
            UShortInit(n) => i64::from(*n),
            IntInit(n) => i64::from(*n),
            UIntInit(n) => i64::from(*n),
            LongInit(n) => *n,
            ULongInit(n) => *n as i64,
            _ => return None,
        });
    }
    None
}

// Meet direct call-site facts only for internal functions with no escaped
// address and no assignment to the parameter. Unknown callers block folding.
fn callback_arguments(
    program: &TackyProgram,
    private: &HashMap<String, Vec<Option<String>>>,
) -> HashMap<String, HashMap<String, Address>> {
    let mut facts: HashMap<String, HashMap<String, Address>> = HashMap::new();
    for item in &program.top_level {
        let Item::Function(f) = item else {
            continue;
        };
        if !f.body.iter().any(
            |i| matches!(i, I::FunCall { name, indirect: false, .. } if private.contains_key(name)),
        ) {
            continue;
        }
        let mut addresses = Addresses::default();
        for i in &f.body {
            if let I::FunCall {
                name,
                args,
                indirect: false,
                ..
            } = i
            {
                if let Some(params) = private.get(name) {
                    let input: HashMap<_, _> = params
                        .iter()
                        .zip(args)
                        .filter_map(|(p, arg)| {
                            let n = p.as_ref()?;
                            if program.symbol_types.get(n) != Some(&CType::Pointer) {
                                return None;
                            }
                            Some((n.clone(), addresses.get(arg)?.clone()))
                        })
                        .collect();
                    facts
                        .entry(name.clone())
                        .and_modify(|known| known.retain(|p, v| input.get(p) == Some(v)))
                        .or_insert(input);
                }
            }
            addresses.track(i, &program.symbol_types);
        }
    }
    facts
}

pub(super) fn propagate(
    program: &mut TackyProgram,
    constant_arrays: Option<&HashSet<String>>,
) -> HashSet<String> {
    let private = super::ipcp::private_parameters(program);
    let callbacks = callback_arguments(program, &private);
    let types = &program.symbol_types;
    let mut tables = HashMap::new();
    let mut helpers = HashMap::new();
    let mut functions = HashSet::new();
    for item in &program.top_level {
        match item {
            Item::StaticVar(s)
                if !s.global
                    && !s.thread_local
                    && constant_arrays.is_some_and(|set| set.contains(&s.name)) =>
            {
                tables.insert(s.name.as_str(), &s.init_values);
            }
            Item::Function(f) => {
                functions.insert(f.name.as_str());
            }
            _ => {}
        }
    }
    if !tables.is_empty() {
        for item in &program.top_level {
            let Item::Function(f) = item else {
                continue;
            };
            // Bound the work per constant argument. Only specialize a
            // private function that can return a known table address.
            if f.return_type != CType::Pointer
                || f.params.len() != 1
                || f.body.len() > 96
                || !private.get(&f.name).is_some_and(|p| p[0].is_some())
            {
                continue;
            }
            let references_table = f.body.iter().any(|i| {
                matches!(i, I::GetAddress { src: V::Var(n), .. } if tables.contains_key(n.as_str()))
            });
            let unsupported = f.body.iter().any(|i| {
                matches!(
                    i,
                    I::InlineAsm(_)
                        | I::JumpIndirect(_)
                        | I::LoadLabelAddress(..)
                        | I::BuiltinSetjmp { .. }
                        | I::FunCall { .. }
                )
            });
            if references_table && !unsupported {
                helpers.insert(f.name.as_str(), f);
            }
        }
    }
    let mut edits = Vec::new();
    let mut cache = HashMap::new();
    for (slot, item) in program.top_level.iter().enumerate() {
        let Item::Function(f) = item else {
            continue;
        };
        let params = callbacks.get(&f.name);
        let uses_lookup = f.body.iter().any(|i| {
            matches!(i, I::FunCall { name, indirect: false, .. } if helpers.contains_key(name.as_str()))
        });
        if !uses_lookup && params.is_none_or(HashMap::is_empty) {
            continue;
        }
        let analysis = if uses_lookup {
            fold_with_arguments(f.body.clone(), types, Some(&HashMap::new())).0
        } else {
            f.body.clone()
        };
        let mut addresses = Addresses::default();
        for (pos, i) in analysis.iter().enumerate() {
            if let I::FunCall {
                name,
                args,
                dst,
                indirect: false,
                ..
            } = i
            {
                if let (Some(helper), [V::Constant(index)]) =
                    (helpers.get(name.as_str()), args.as_slice())
                {
                    let result = cache
                        .entry((name.clone(), *index))
                        .or_insert_with(|| lookup(helper, *index, types));
                    addresses.track(i, types);
                    if let Some(a) = result {
                        addresses.set(dst, a.clone(), types);
                    }
                    continue;
                }
            }
            let replacement = match i {
                I::Binary {
                    op: op @ (Op::Equal | Op::NotEqual),
                    left: V::Var(lhs),
                    right: V::Var(rhs),
                    dst,
                } => {
                    let resolve =
                        |n: &String| params.and_then(|p| p.get(n)).or_else(|| addresses.0.get(n));
                    match (resolve(lhs), resolve(rhs)) {
                        (Some(a), Some(b))
                            if a == b && a.offset == 0 && functions.contains(a.name.as_str()) =>
                        {
                            Some((dst, i64::from(*op == Op::Equal)))
                        }
                        _ => None,
                    }
                }
                I::Load {
                    volatile: false,
                    src_ptr,
                    dst: dst @ V::Var(n),
                } => addresses.get(src_ptr).and_then(|a| {
                    let init = tables.get(a.name.as_str())?;
                    Some((
                        dst,
                        integer_at(init, a.offset.try_into().ok()?, *types.get(n)?)?,
                    ))
                }),
                _ => None,
            };
            if let Some((dst, n)) = replacement {
                edits.push((slot, pos, dst.clone(), n));
            }
            addresses.track(i, types);
        }
    }
    let mut changed = HashSet::new();
    for (slot, pos, dst, n) in edits {
        if let Item::Function(f) = &mut program.top_level[slot] {
            f.body[pos] = I::Copy {
                src: V::Constant(n),
                dst,
            };
            changed.insert(f.name.clone());
        }
    }
    changed
}
