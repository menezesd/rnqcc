//! Pruned scalar SSA for sparse conditional constant propagation.
//!
//! Names in the emitted TACKY remain C objects. Each eligible assignment gets
//! a distinct SSA value here. A use that precedes its local definition asks for
//! a block parameter (phi). We fill its incoming edges once the last definition
//! in every predecessor is known, including loop back edges. Keeping this as a
//! side table preserves debug locations and avoids introducing phi copies.
mod solve;

use super::constant_folding::{get_dst_name, is_integer_scalar_type};
use super::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use crate::cfg::{Cfg, NodeId};
use crate::types::{CType, TackyInstr as I, TackyVal as V};
use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

type Symbol = usize;
type Version = usize;
type Types = IndexMap<String, CType>;

// Entry arguments and untrackable definitions have no compile-time value.
const INPUT: Version = 0;

struct Incoming {
    predecessor: NodeId,
    value: Version,
}

enum Def {
    Input,
    Phi(Vec<Incoming>),
    Assignment {
        index: usize,
        args: Vec<(Symbol, Version)>,
    },
    Branch(Version),
    Return(Version),
}

struct Value {
    block: usize,
    def: Def,
    users: Vec<Version>,
}

struct Graph {
    values: Vec<Value>,
    blocks: Vec<Vec<Version>>,
}

impl Graph {
    fn add(&mut self, block: usize, def: Def) -> Version {
        let id = self.values.len();
        match &def {
            Def::Branch(v) | Def::Return(v) => self.values[*v].users.push(id),
            Def::Assignment { args, .. } => {
                for &(_, v) in args {
                    self.values[v].users.push(id);
                }
            }
            _ => (),
        }
        self.values.push(Value {
            block,
            def,
            users: Vec::new(),
        });
        self.blocks[block].push(id);
        id
    }
}

struct Builder<'a> {
    types: &'a Types,
    escaped: &'a HashSet<String>,
    graph: Graph,
    outgoing: Vec<HashMap<Symbol, Version>>,
    pending: Vec<(Symbol, Version)>,
}

impl Builder<'_> {
    fn eligible(&self, name: &str) -> Option<Symbol> {
        let (s, _, &ty) = self.types.get_full(name)?;
        (is_integer_scalar_type(ty) && ty.size() <= 8 && !self.escaped.contains(name)).then_some(s)
    }

    fn read(&mut self, block: usize, name: Symbol) -> Version {
        if let Some(&id) = self.outgoing[block].get(&name) {
            return id;
        }
        // Publish the phi before following any predecessors. Cycles thus
        // refer to an existing definition, even in irreducible control flow.
        let id = self.graph.add(block, Def::Phi(Vec::new()));
        self.pending.push((name, id));
        self.outgoing[block].insert(name, id);
        id
    }

    fn record(&mut self, block: usize, index: usize, instr: &I) {
        if matches!(
            instr,
            I::Copy { .. }
                | I::Binary { .. }
                | I::Unary { .. }
                | I::Truncate { .. }
                | I::SignExtend { .. }
                | I::ZeroExtend { .. }
        ) {
            if let Some(dst) = get_dst_name(instr).and_then(|n| self.eligible(n)) {
                let mut args = Vec::new();
                for_each_instr_source_var(instr, |n| {
                    if let Some(sym) = self.eligible(n) {
                        args.push((sym, self.read(block, sym)));
                    }
                });
                let id = self.graph.add(block, Def::Assignment { index, args });
                self.outgoing[block].insert(dst, id);
            }
        } else {
            for_each_instr_defined_var(instr, |n| {
                if let Some(sym) = self.eligible(n) {
                    self.outgoing[block].insert(sym, INPUT);
                }
            });
        }
    }

    fn finish(mut self, cfg: &Cfg) -> Option<Graph> {
        for b in &cfg.blocks {
            for (index, instr) in b.instructions.iter().enumerate() {
                self.record(b.id, index, instr);
            }
            let cond = match b.instructions.last() {
                Some(
                    I::JumpIfZero(V::Var(n), _)
                    | I::JumpIfNotZero(V::Var(n), _)
                    | I::Return(V::Var(n)),
                ) => self.eligible(n).map(|sym| self.read(b.id, sym)),
                _ => None,
            };
            if matches!(b.instructions.last(), Some(I::Return(_))) {
                if let Some(v) = cond {
                    self.graph.add(b.id, Def::Return(v));
                }
            } else if b.successors.iter().any(|n| matches!(n, NodeId::Block(_))) {
                self.graph.add(b.id, Def::Branch(cond.unwrap_or(INPUT)));
            }
        }
        // Bound pathological graphs with many simultaneously live names.
        // The optimization has no observable effect until solving completes.
        let mut budget = 16 * self.graph.values.len() + 4096;
        while let Some((name, id)) = self.pending.pop() {
            let block = self.graph.values[id].block;
            let preds = &cfg.blocks[block].predecessors;
            budget = budget.checked_sub(preds.len() + 1)?;
            let mut incoming = Vec::with_capacity(preds.len());
            for &predecessor in preds {
                let value = match predecessor {
                    NodeId::Block(p) => self.read(p, name),
                    _ => INPUT,
                };
                self.graph.values[value].users.push(id);
                incoming.push(Incoming { predecessor, value });
            }
            self.graph.values[id].def = Def::Phi(incoming);
        }
        Some(self.graph)
    }
}

fn build(cfg: &Cfg, types: &Types, escaped: &HashSet<String>) -> Option<Graph> {
    let count = cfg.blocks.len();
    Builder {
        types,
        escaped,
        graph: Graph {
            blocks: vec![Vec::new(); count],
            values: vec![Value {
                block: 0,
                def: Def::Input,
                users: Vec::new(),
            }],
        },
        outgoing: vec![HashMap::new(); count],
        pending: Vec::new(),
    }
    .finish(cfg)
}

pub(super) fn propagate(cfg: &mut Cfg, types: &Types, escaped: &HashSet<String>) {
    if !cfg.blocks.iter().any(|b| b.predecessors.len() > 1) {
        return;
    }
    if let Some(graph) = build(cfg, types, escaped) {
        solve::run(&graph, cfg, types);
    }
}
