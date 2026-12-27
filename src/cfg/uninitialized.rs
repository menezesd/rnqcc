//! Forward definite-assignment analysis for automatic scalars.
//! Intersect definitions across paths for "must", union them for "may".
//! An unseen predecessor is unreachable until its first outgoing fact.

use super::{Cfg, NodeId, VarInterner, Worklist};
use crate::bitset::BitSet;
use crate::diagnostic::{Phase, Warning, WarningKind};
use crate::lex::{SourceLocation, SourceSpan};
use crate::optimize::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use crate::types::{
    CType, SourcePosition, TackyInstr as I, TackyProgram, TackyTopLevel as Item, TackyUnaryOp,
    TackyVal as V,
};
use indexmap::IndexSet;
use std::collections::HashSet;

#[derive(Clone, Default, PartialEq)]
struct Initialized {
    must: BitSet,
    may: BitSet,
}

impl Initialized {
    fn define(&mut self, id: u32) {
        self.must.insert(id);
        self.may.insert(id);
    }

    fn merge(&mut self, other: &Self) {
        self.must.intersect_with(&other.must);
        self.may.union_with(&other.may);
    }
}

fn analyze(cfg: &Cfg, vars: &VarInterner) -> Vec<Option<Initialized>> {
    let mut incoming = vec![None; cfg.blocks.len()];
    incoming[0] = Some(Initialized::default());
    let mut work = Worklist::new(0..cfg.blocks.len());
    while let Some(block) = work.pop() {
        let Some(mut out) = incoming[block].clone() else {
            continue;
        };
        let b = &cfg.blocks[block];
        for instr in &b.instructions {
            for_each_instr_defined_var(instr, |n| {
                if let Some(id) = vars.get(n) {
                    out.define(id);
                }
            });
        }
        let taken = match b.instructions.last() {
            Some(I::JumpIfZero(V::Constant(c), _)) => Some(*c == 0),
            Some(I::JumpIfNotZero(V::Constant(c), _)) => Some(*c != 0),
            _ => None,
        };
        for (i, node) in b.successors.iter().enumerate() {
            let NodeId::Block(next) = *node else { continue };
            if b.successors.len() == 2 && taken.is_some_and(|yes| yes != (i == 0)) {
                continue;
            }
            if let Some(old) = &mut incoming[next] {
                let previous = old.clone();
                old.merge(&out);
                if previous == *old {
                    continue;
                }
            } else {
                incoming[next] = Some(out.clone());
            }
            work.push(node);
        }
    }
    incoming
}

fn span(files: &IndexSet<String>, pos: SourcePosition) -> Box<SourceSpan> {
    let location = SourceLocation {
        file: pos
            .file
            .checked_sub(1)
            .and_then(|i| files.get_index(i))
            .cloned(),
        line: pos.line,
        column: pos.column,
    };
    Box::new(SourceSpan {
        start: location.clone(),
        end: location,
        start_offset: 0,
        end_offset: 0,
    })
}

fn source_name(name: &str) -> Option<&str> {
    let (original, suffix) = name.rsplit_once('.')?;
    if original.starts_with("__rnqcc_")
        || original.contains('.')
        || suffix.parse::<usize>().is_err()
    {
        return None;
    }
    Some(original)
}

pub(crate) fn warnings(program: &mut TackyProgram, files: &IndexSet<String>) -> Vec<Warning> {
    let mut warnings = Vec::new();
    let statics: HashSet<_> = program
        .top_level
        .iter()
        .filter_map(|item| {
            if let Item::StaticVar(v) = item {
                Some(v.name.clone())
            } else {
                None
            }
        })
        .collect();
    for item in &mut program.top_level {
        let Item::Function(f) = item else { continue };
        // A returns-twice call or an indirect jump may enter at a point
        // that has no direct CFG predecessor.
        if f.body.iter().any(|i| {
            matches!(
                i,
                I::BuiltinSetjmp { .. }
                    | I::JumpIndirect(_)
                    | I::NonlocalJump(_)
                    | I::LoadLabelAddress(..)
            )
        }) {
            continue;
        }
        let escaped = super::find_aliased_vars(&f.body, &HashSet::new());
        let mut vars = VarInterner::default();
        for instr in &f.body {
            if matches!(
                instr,
                I::Unary {
                    op: TackyUnaryOp::IsConstant,
                    ..
                }
            ) {
                continue;
            }
            for_each_instr_source_var(instr, |n| {
                if source_name(n).is_some()
                    && !escaped.contains(n)
                    && !statics.contains(n)
                    && !program.global_vars.contains(n)
                    && !program.extern_vars.contains(n)
                    && !program.array_sizes.contains_key(n)
                    && !f.params.iter().any(|p| p == n)
                    && !matches!(
                        program.symbol_types.get(n),
                        None | Some(CType::Struct | CType::Void)
                    )
                {
                    vars.intern(n);
                }
            });
        }
        if vars.len() == 0 {
            continue;
        }
        let cfg = Cfg::build(std::mem::take(&mut f.body));
        let incoming = analyze(&cfg, &vars);
        let mut emitted = BitSet::default();
        let mut position = None;
        for (block, mut state) in cfg.blocks.iter().zip(incoming) {
            for instr in &block.instructions {
                if let I::SourceLine(pos) = instr {
                    position = Some(*pos);
                }
                let Some(current) = &mut state else { continue };
                if !matches!(
                    instr,
                    I::Unary {
                        op: TackyUnaryOp::IsConstant,
                        ..
                    }
                ) {
                    for_each_instr_source_var(instr, |name| {
                        let Some(id) = vars.get(name) else { return };
                        if !current.must.contains(id) && emitted.insert(id) {
                            let kind = WarningKind::Uninitialized {
                                name: source_name(name).unwrap().to_owned(),
                                function: f.name.clone(),
                                maybe: current.may.contains(id),
                            };
                            warnings.push(Warning {
                                phase: Phase::Tacky,
                                span: position.map(|p| span(files, p)),
                                ..Warning::resolve(kind)
                            });
                        }
                    });
                }
                for_each_instr_defined_var(instr, |n| {
                    if let Some(id) = vars.get(n) {
                        current.define(id);
                    }
                });
            }
        }
        f.body = cfg.into_instructions();
    }
    warnings
}
