//! Specialize internal inline wrappers for asm immediates or switch selectors.
//! The ABI is unchanged. A dynamic or address-taken use keeps the original
//! wrapper reachable, so its unsatisfied constraint is still diagnosed.
use super::addresses::Address;
use super::constant_folding::fold_with_arguments;
use super::instr_utils::for_each_instr_defined_var;
use super::unreachable::unreachable_code_elimination;
use crate::types::*;
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet, VecDeque};

pub(crate) fn needs_asm_constant(func: &TackyFunction) -> bool {
    func.body.iter().any(|i| {
        matches!(i, TackyInstr::InlineAsm(asm)
        if asm.operands.iter().any(|op| matches!(op.kind,TackyAsmOperandKind::Imm | TackyAsmOperandKind::Relocatable)
            && !matches!(op.val, TackyVal::Constant(_))))
    })
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Argument {
    Integer(i64),
    Symbol(Address),
}

type Arguments = HashMap<String, Argument>;

fn immutable_arguments(func: &TackyFunction, args: &[Option<Argument>]) -> Arguments {
    let mut known: HashMap<_, _> = func
        .params
        .iter()
        .zip(args)
        .filter_map(|(name, value)| Some((name.clone(), value.clone()?)))
        .collect();
    for instr in &func.body {
        for_each_instr_defined_var(instr, |name| {
            known.remove(name);
        });
        if let TackyInstr::GetAddress {
            src: TackyVal::Var(name),
            ..
        } = instr
        {
            known.remove(name);
        }
    }
    known
}

fn direct_call(i: &TackyInstr) -> Option<&str> {
    match i {
        TackyInstr::FunCall {
            name,
            indirect: false,
            ..
        } => Some(name),
        _ => None,
    }
}

/// The mandatory pass follows forwarded asm operands. The optional pass
/// only clones a switch wrapper when its selector is known at the call.
pub(crate) fn specialize_inline(
    items: &mut Vec<TackyTopLevel>,
    inline: &mut HashSet<String>,
    types: &IndexMap<String, CType>,
    selectors: Option<&HashMap<String, String>>,
    is_symbol: impl Fn(&str) -> bool,
) -> bool {
    // An error attribute must be unreachable after optimization. Follow
    // internal forwarding calls to find the constant arguments that decide
    // such branches, even when a wrapper was not explicitly marked inline.
    let diagnostic: HashSet<_> = items
        .iter()
        .filter_map(|item| {
            let TackyTopLevel::StaticVar(s) = item else {
                return None;
            };
            let (SymbolAttribute::Error, name) = SymbolAttribute::from_marker(&s.name)? else {
                return None;
            };
            Some(name)
        })
        .collect();
    let optional = selectors.is_some();
    let mut predicates = HashSet::new();
    let mut required = HashSet::new();
    let mut callers: HashMap<&str, Vec<&str>> = HashMap::new();
    for item in items.iter() {
        if let TackyTopLevel::Function(f) = item {
            if optional {
                if f.global {
                    continue;
                }
                if f.body
                    .iter()
                    .filter_map(direct_call)
                    .any(|name| diagnostic.contains(name))
                    || f.body.iter().any(|i| {
                        matches!(
                            i,
                            TackyInstr::Unary {
                                op: TackyUnaryOp::IsConstant,
                                ..
                            }
                        )
                    })
                {
                    required.insert(f.name.as_str());
                }
                if inline.contains(&f.name)
                    && f.return_type == CType::Bool
                    && f.body.len() <= 32
                    && f.body.iter().any(|i| {
                        matches!(
                            i,
                            TackyInstr::JumpIfZero(..) | TackyInstr::JumpIfNotZero(..)
                        )
                    })
                    && !f
                        .body
                        .iter()
                        .any(|i| matches!(i, TackyInstr::FunCall { .. } | TackyInstr::InlineAsm(_)))
                {
                    predicates.insert(f.name.as_str());
                }
            } else if needs_asm_constant(f) {
                required.insert(f.name.as_str());
            }
            if inline.contains(&f.name) || (optional && !f.params.is_empty()) {
                for callee in f.body.iter().filter_map(direct_call) {
                    callers.entry(callee).or_default().push(&f.name);
                }
            }
        }
    }
    if required.is_empty() && predicates.is_empty() && selectors.is_none_or(|s| s.is_empty()) {
        return false;
    }
    let mut work: Vec<_> = required.iter().copied().collect();
    while let Some(name) = work.pop() {
        for &caller in callers.get(name).into_iter().flatten() {
            if required.insert(caller) {
                work.push(caller);
            }
        }
    }
    let mut templates = HashMap::new();
    for item in items.iter() {
        let TackyTopLevel::Function(f) = item else {
            continue;
        };
        if (required.contains(f.name.as_str())
            || predicates.contains(f.name.as_str())
            || selectors.is_some_and(|s| s.contains_key(&f.name)))
            && (inline.contains(&f.name) || (optional && !f.global))
            && !f.params.is_empty()
            && !f.hidden_return
            && f.struct_param_groups.is_empty()
            && f.memory_param_blocks.is_empty()
            && f.hfa_param_groups.is_empty()
            && !f.body.iter().any(|i| {
                matches!(
                    i,
                    TackyInstr::LoadLabelAddress(..) | TackyInstr::NonlocalJump(_)
                )
            })
        {
            templates.insert(f.name.clone(), f.clone());
        }
    }
    let switch_only: HashSet<_> = selectors
        .into_iter()
        .flat_map(|s| s.keys())
        .filter(|n| !required.contains(n.as_str()))
        .collect();
    let mut cache = HashMap::new();
    // Process clones on a queue. The cache also breaks recursive cycles.
    let mut pending = VecDeque::new();
    let mut process = |f: &mut TackyFunction,
                       known: Option<Arguments>,
                       pending: &mut VecDeque<(TackyFunction, Arguments)>| {
        let specialized = known.is_some();
        if !specialized
            && !needs_asm_constant(f)
            && !f
                .body
                .iter()
                .filter_map(direct_call)
                .any(|n| templates.contains_key(n))
        {
            return;
        }
        let mut integers = HashMap::new();
        let mut symbols = HashMap::new();
        for (name, value) in known.unwrap_or_default() {
            match value {
                Argument::Integer(k) => {
                    integers.insert(name, k);
                }
                Argument::Symbol(address) => {
                    symbols.insert(name, address);
                }
            }
        }
        let (mut analysis, _) = fold_with_arguments(f.body.clone(), types, Some(&integers));
        let mut calls = if optional {
            HashMap::new()
        } else {
            super::addresses::fold_asm_symbols(&mut analysis, types, &symbols, &is_symbol)
        };
        for (pos, (instr, mut folded)) in f.body.iter_mut().zip(analysis).enumerate() {
            match (&mut *instr, &mut folded) {
                (
                    TackyInstr::FunCall {
                        name,
                        indirect: false,
                        ..
                    },
                    TackyInstr::FunCall { args, .. },
                ) => {
                    let Some(template) = templates.get(name) else {
                        continue;
                    };
                    if args.len() != template.params.len() {
                        continue;
                    }
                    let mut values: Vec<_> = args
                        .iter()
                        .enumerate()
                        .map(|(index, v)| match v {
                            TackyVal::Constant(n) => Some(Argument::Integer(*n)),
                            _ if matches!(
                                types.get(&template.params[index]),
                                Some(CType::Pointer | CType::Long | CType::ULong)
                            ) =>
                            {
                                calls.remove(&(pos, index)).map(Argument::Symbol)
                            }
                            _ => None,
                        })
                        .collect();
                    if let Some(selectors) = selectors.filter(|_| switch_only.contains(name)) {
                        for (param, value) in template.params.iter().zip(&mut values) {
                            if selectors.get(name) != Some(param) {
                                *value = None;
                            }
                        }
                    }
                    if values.iter().all(Option::is_none) {
                        continue;
                    }
                    let key = (name.clone(), values);
                    if let Some(existing) = cache.get(&key) {
                        name.clone_from(existing);
                        continue;
                    }
                    // Bound recursion for wrappers called with changing constants.
                    if cache.len() >= 256 {
                        continue;
                    }
                    let params = immutable_arguments(template, &key.1);
                    if params.is_empty() {
                        continue;
                    }
                    let mut clone = template.clone();
                    let id = cache.len() + if optional { 256 } else { 0 };
                    clone.name = format!("{name}.constprop.{id}");
                    for i in &mut clone.body {
                        match i {
                            TackyInstr::Label(l)
                            | TackyInstr::Jump(l)
                            | TackyInstr::JumpIfZero(_, l)
                            | TackyInstr::JumpIfNotZero(_, l) => {
                                *l = format!("spec.{id}.{l}");
                            }
                            _ => {}
                        }
                    }
                    name.clone_from(&clone.name);
                    inline.insert(name.clone());
                    cache.insert(key, name.clone());
                    pending.push_back((clone, params));
                }
                (_, TackyInstr::InlineAsm(_)) => *instr = folded,
                _ if specialized => *instr = folded,
                _ => {}
            }
        }
        // The templates were saved before this pass. A query still
        // unknown in an asm specialization (or its dynamic fallback)
        // must select the runtime path before checking immediates.
        if !optional && super::resolve_constant_queries(f) {
            for _ in 0..super::MAX_CLEANUP_ITERATIONS {
                let (folded, changed) =
                    fold_with_arguments(std::mem::take(&mut f.body), types, None);
                let (body, pruned) = unreachable_code_elimination(folded, &HashSet::new());
                f.body = body;
                if !changed && !pruned {
                    break;
                }
            }
        } else if !optional
            && !specialized
            && !f.body.iter().any(|i| {
                matches!(
                    i,
                    TackyInstr::JumpIndirect(_)
                        | TackyInstr::BuiltinSetjmp { .. }
                        | TackyInstr::LoadLabelAddress(..)
                )
            })
        {
            // An unspecialized inline fallback can refer to an immediate-only
            // helper exclusively in an unreachable constant-predicate branch.
            let (folded, _) = fold_with_arguments(f.body.clone(), types, None);
            f.body = unreachable_code_elimination(folded, &HashSet::new()).0;
        }
        if specialized {
            f.body = unreachable_code_elimination(std::mem::take(&mut f.body), &HashSet::new()).0;
        }
    };
    for item in items.iter_mut() {
        if let TackyTopLevel::Function(f) = item {
            process(f, None, &mut pending);
        }
    }
    while let Some((mut f, args)) = pending.pop_front() {
        process(&mut f, Some(args), &mut pending);
        items.push(TackyTopLevel::Function(f));
    }
    true
}
