use super::{Cfg, Def, Graph, NodeId, Types, Version, I, INPUT, V};
use crate::optimize::constant_folding::{evaluate_integer, get_dst_name};
use std::collections::VecDeque;

#[derive(Debug, Copy, Clone, Eq, PartialEq)]
enum Fact {
    Pending,
    Constant(i64),
    Varying,
}

impl Fact {
    fn meet(self, other: Self) -> Self {
        match (self, other) {
            (Self::Pending, fact) | (fact, Self::Pending) => fact,
            (a, b) if a == b => a,
            _ => Self::Varying,
        }
    }

    fn known(self) -> Option<i64> {
        if let Self::Constant(k) = self {
            Some(k)
        } else {
            None
        }
    }
}

struct Solver<'a> {
    graph: &'a Graph,
    facts: Vec<Fact>,
    executable: Vec<bool>,
    edges: Vec<Vec<usize>>,
    queue: VecDeque<Version>,
    queued: Vec<bool>,
}

impl Solver<'_> {
    fn schedule(&mut self, id: Version) {
        if self.executable[self.graph.values[id].block] && !self.queued[id] {
            self.queued[id] = true;
            self.queue.push_back(id);
        }
    }

    fn enter(&mut self, block: usize) {
        let first = !std::mem::replace(&mut self.executable[block], true);
        for &id in &self.graph.blocks[block] {
            if first || matches!(self.graph.values[id].def, Def::Phi(_)) {
                self.schedule(id);
            }
        }
    }

    fn branch(&mut self, cfg: &Cfg, block: usize, condition: Fact) {
        let b = &cfg.blocks[block];
        if condition == Fact::Pending {
            return;
        }
        let taken = match (b.instructions.last(), condition) {
            (Some(I::JumpIfZero(..)), Fact::Constant(k)) => Some(k == 0),
            (Some(I::JumpIfNotZero(..)), Fact::Constant(k)) => Some(k != 0),
            _ => None,
        };
        // Cfg puts the jump target first. The two edges may be identical.
        for (i, successor) in b.successors.iter().enumerate() {
            let NodeId::Block(next) = *successor else {
                continue;
            };
            if b.successors.len() == 2 && taken.is_some_and(|yes| yes != (i == 0)) {
                continue;
            }
            if !self.edges[block].contains(&next) {
                self.edges[block].push(next);
                self.enter(next);
            }
        }
    }

    fn solve(&mut self, cfg: &Cfg, types: &Types) {
        self.facts[INPUT] = Fact::Varying;
        self.enter(0);
        while let Some(id) = self.queue.pop_front() {
            self.queued[id] = false;
            let value = &self.graph.values[id];
            let block = value.block;
            let next = match &value.def {
                Def::Input => Fact::Varying,
                Def::Branch(v) => {
                    self.branch(cfg, block, self.facts[*v]);
                    continue;
                }
                Def::Return(v) => self.facts[*v],
                Def::Phi(inputs) => {
                    let mut result = Fact::Pending;
                    for input in inputs {
                        if let NodeId::Block(pred) = input.predecessor {
                            if !self.edges[pred].contains(&block) {
                                continue;
                            }
                        }
                        result = result.meet(self.facts[input.value]);
                    }
                    result
                }
                Def::Assignment { index, args } => {
                    if args.iter().any(|&(_, v)| self.facts[v] == Fact::Pending) {
                        continue;
                    }
                    let instr = &cfg.blocks[block].instructions[*index];
                    let constant = evaluate_integer(instr, types, |n| {
                        let symbol = types.get_index_of(n)?;
                        let &(_, id) = args.iter().find(|&&(s, _)| s == symbol)?;
                        self.facts[id].known()
                    });
                    constant.map_or(Fact::Varying, |(_, k)| Fact::Constant(k))
                }
            };
            let updated = self.facts[id].meet(next);
            if self.facts[id] != updated {
                self.facts[id] = updated;
                for &user in &value.users {
                    self.schedule(user);
                }
            }
        }
    }

    fn apply(&self, cfg: &mut Cfg) {
        for (id, value) in self.graph.values.iter().enumerate() {
            if !self.executable[value.block] {
                continue;
            }
            let instructions = &mut cfg.blocks[value.block].instructions;
            match &value.def {
                Def::Branch(v) => {
                    if let Some(k) = self.facts[*v].known() {
                        if let Some(I::JumpIfZero(src, _) | I::JumpIfNotZero(src, _)) =
                            instructions.last_mut()
                        {
                            *src = V::Constant(i64::from(k != 0));
                        }
                    }
                }
                Def::Assignment { index, .. } => {
                    let instr = &mut instructions[*index];
                    if let Some(k) = self.facts[id].known() {
                        if let Some(n) = get_dst_name(instr) {
                            *instr = I::Copy {
                                src: V::Constant(k),
                                dst: V::Var(n.to_owned()),
                            };
                        }
                    }
                }
                Def::Return(_) => {
                    if let (Some(k), Some(I::Return(src))) =
                        (self.facts[id].known(), instructions.last_mut())
                    {
                        *src = V::Constant(k);
                    }
                }
                _ => (),
            }
        }
    }
}

pub(super) fn run(graph: &Graph, cfg: &mut Cfg, types: &Types) {
    let mut solver = Solver {
        graph,
        facts: vec![Fact::Pending; graph.values.len()],
        executable: vec![false; cfg.blocks.len()],
        edges: vec![Vec::new(); cfg.blocks.len()],
        queue: VecDeque::new(),
        queued: vec![false; graph.values.len()],
    };
    solver.solve(cfg, types);
    solver.apply(cfg);
}
