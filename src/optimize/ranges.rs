//! Forward integer intervals for direct branches. A missing fact means the
//! entire type range. A back edge starts a new analysis region so facts from
//! the first iteration never leak into later iterations.
use super::instr_utils::for_each_instr_defined_var;
use crate::cfg::{Cfg, NodeId};
use crate::types::{CType, TackyBinaryOp as Op, TackyInstr as I, TackyVal as V};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

type Range = (i64, i64);
type Facts = HashMap<String, Range>;

fn domain(ty: Option<&CType>) -> Option<Range> {
    match ty {
        Some(CType::Int) => Some((i32::MIN.into(), i32::MAX.into())),
        Some(CType::UInt) => Some((0, u32::MAX.into())),
        _ => None,
    }
}

fn restrict((lo, hi): Range, op: &Op, k: i64, yes: bool) -> Range {
    match (op, yes) {
        (Op::LessThan, true) | (Op::GreaterEqual, false) => (lo, hi.min(k - 1)),
        (Op::LessEqual, true) | (Op::GreaterThan, false) => (lo, hi.min(k)),
        (Op::GreaterThan, true) | (Op::LessEqual, false) => (lo.max(k + 1), hi),
        (Op::GreaterEqual, true) | (Op::LessThan, false) => (lo.max(k), hi),
        (Op::Equal, true) | (Op::NotEqual, false) => (lo.max(k), hi.min(k)),
        (Op::NotEqual, true) | (Op::Equal, false) if lo == k => (lo + 1, hi),
        (Op::NotEqual, true) | (Op::Equal, false) if hi == k => (lo, hi - 1),
        _ => (lo, hi),
    }
}

fn join(dst: &mut Option<Facts>, facts: &Facts) {
    if let Some(old) = dst {
        old.retain(|name, r| {
            if let Some(other) = facts.get(name) {
                *r = (r.0.min(other.0), r.1.max(other.1));
                true
            } else {
                false
            }
        });
    } else {
        *dst = Some(facts.clone());
    }
}

pub(super) fn propagate(cfg: &mut Cfg, types: &IndexMap<String, CType>, escaped: &HashSet<String>) {
    if cfg.blocks.len() < 2 {
        return;
    }
    let mut incoming: Vec<Option<Facts>> = vec![None; cfg.blocks.len()];
    for block in &mut cfg.blocks {
        let mut facts = incoming[block.id].take().unwrap_or_default();
        if block
            .predecessors
            .iter()
            .any(|p| !matches!(p,NodeId::Block(id) if *id<block.id))
        {
            facts.clear();
        }
        let mut comparison = None;
        let mut branch = None;
        for instr in &mut block.instructions {
            let previous = comparison.take();
            let mut assign = None;
            match instr {
                I::Binary {
                    op,
                    left: V::Var(x),
                    right: V::Constant(k),
                    dst: V::Var(out),
                } if x != out && !escaped.contains(x) => {
                    if let Some(bounds) =
                        domain(types.get(x)).filter(|(lo, hi)| (*lo..=*hi).contains(k))
                    {
                        let r = facts.get(x).copied().unwrap_or(bounds);
                        let yes = restrict(r, op, *k, true);
                        let no = restrict(r, op, *k, false);
                        if yes.0 > yes.1 || no.0 > no.1 {
                            *instr = I::Copy {
                                src: V::Constant(i64::from(no.0 > no.1)),
                                dst: V::Var(out.clone()),
                            };
                        } else if yes != no {
                            comparison = Some((out.clone(), x.clone(), yes, no));
                        }
                    }
                }
                I::JumpIfZero(V::Var(t), _) | I::JumpIfNotZero(V::Var(t), _) => {
                    if let Some((result, x, yes, no)) = previous {
                        if result == *t {
                            branch = Some((x, yes, no, matches!(instr, I::JumpIfNotZero(..))));
                        }
                    }
                }
                I::Copy {
                    src,
                    dst: V::Var(x),
                } if !escaped.contains(x) => {
                    if let Some((lo, hi)) = domain(types.get(x)) {
                        let range = match src {
                            V::Constant(k) => Some((*k, *k)),
                            V::Var(n) => facts.get(n).copied(),
                            _ => None,
                        };
                        if let Some(r) = range.filter(|(a, b)| *a >= lo && *b <= hi) {
                            assign = Some((x.clone(), r));
                        }
                    }
                }
                _ => {}
            }
            // Only substitute signed int operands. Bare TACKY constants lose
            // width and signedness, which matters for wider and unsigned ops.
            let substitute = |v: &mut V| {
                if let V::Var(x) = v {
                    if let Some(&(lo, hi)) = facts.get(x) {
                        if lo == hi && types.get(x) == Some(&CType::Int) {
                            *v = V::Constant(lo);
                        }
                    }
                }
            };
            match instr {
                I::Binary { left, right, .. } => {
                    substitute(left);
                    substitute(right);
                }
                I::Copy { src, .. }
                | I::Return(src)
                | I::JumpIfZero(src, _)
                | I::JumpIfNotZero(src, _) => substitute(src),
                _ => {}
            }
            for_each_instr_defined_var(instr, |name| {
                facts.remove(name);
            });
            if let Some((x, r)) = assign {
                if facts.len() < 128 {
                    facts.insert(x, r);
                }
            }
        }
        for (i, succ) in block.successors.iter().enumerate() {
            let NodeId::Block(id) = *succ else { continue };
            if id <= block.id {
                continue;
            }
            if let Some((x, yes, no, jump_on_true)) = &branch {
                // CFG lists the jump destination first, then fallthrough.
                if block.successors.len() == 2 {
                    facts.insert(
                        x.clone(),
                        if (i == 0) == *jump_on_true { *yes } else { *no },
                    );
                }
            }
            join(&mut incoming[id], &facts);
        }
    }
}
