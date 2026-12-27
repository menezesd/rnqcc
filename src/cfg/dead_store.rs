//! Dead store elimination driven by backward liveness.
//!
//! Every instruction is lowered once to its liveness effect over interned
//! variable ids; the fixpoint and the filtering pass then run on bitsets.

use super::{get_instr_dst, Cfg, NodeId, VarInterner, Worklist};
use crate::bitset::BitSet;
use crate::types::{TackyInstr, TackyVal};
use std::collections::HashSet;
use std::ops::Range;

/// Removes writes whose result can never be observed, repeating until no more
/// become dead. Returns whether anything was removed.
pub fn dead_store_elimination(
    cfg: &mut Cfg,
    aliased_vars: &HashSet<String>,
    static_vars: &HashSet<String>,
) -> bool {
    let has_setjmp = cfg
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|instr| matches!(instr, TackyInstr::BuiltinSetjmp { .. }));
    if has_setjmp {
        return false;
    }

    let mut analysis = Liveness::new(cfg, aliased_vars, static_vars);
    let mut changed = false;
    while analysis.remove_dead(cfg) {
        changed = true;
    }
    changed
}

/// When an instruction may be dropped, and how it affects its destination.
#[derive(Clone, Copy)]
enum EffectKind {
    /// Has side effects or no destination: always kept.
    Pinned,
    /// Defines a whole variable; dead when that variable is.
    Define(u32),
    /// Writes part of an aggregate, so the rest of it stays live.
    PartialWrite(u32),
    /// Overwrites a whole aggregate.
    StructWrite(u32),
}

struct Effect {
    kind: EffectKind,
    /// Ranges into `Liveness::operands`.
    kills: Range<u32>,
    reads: Range<u32>,
    /// May read any address-taken or static variable.
    reads_memory: bool,
}

impl Effect {
    fn target_mut(&mut self) -> Option<&mut u32> {
        match &mut self.kind {
            EffectKind::Pinned => None,
            EffectKind::Define(var)
            | EffectKind::PartialWrite(var)
            | EffectKind::StructWrite(var) => Some(var),
        }
    }
}

/// By variable: whether some block may read it before defining it.
fn upward_exposed(effects: &[Vec<Effect>], operands: &[u32], var_count: usize) -> Vec<bool> {
    let mut exposed = vec![false; var_count];
    // The last block defining each variable, as seen so far.
    let mut defined_in = vec![usize::MAX; var_count];
    let slice = |range: &Range<u32>| &operands[range.start as usize..range.end as usize];
    for (block, effects) in effects.iter().enumerate() {
        for effect in effects {
            let mut read = |var: u32| {
                if defined_in[var as usize] != block {
                    exposed[var as usize] = true;
                }
            };
            slice(&effect.reads).iter().copied().for_each(&mut read);
            // The rest of a partially written aggregate keeps its old value.
            if let EffectKind::PartialWrite(var) = effect.kind {
                read(var);
            }
            if let EffectKind::StructWrite(var) = effect.kind {
                defined_in[var as usize] = block;
            }
            for &var in slice(&effect.kills) {
                defined_in[var as usize] = block;
            }
        }
    }
    exposed
}

struct Liveness {
    /// Per block, in instruction order.
    effects: Vec<Vec<Effect>>,
    operands: Vec<u32>,
    aliased: BitSet,
    statics: BitSet,
    /// `aliased` and `statics` together: aggregates that must keep their writes.
    observable: BitSet,
}

impl Liveness {
    fn new(cfg: &Cfg, aliased_vars: &HashSet<String>, static_vars: &HashSet<String>) -> Self {
        let mut vars = VarInterner::default();
        let mut operands = Vec::new();
        let mut effects: Vec<Vec<Effect>> = cfg
            .blocks
            .iter()
            .map(|block| {
                block
                    .instructions
                    .iter()
                    .map(|instr| lower_effect(instr, &mut vars, &mut operands))
                    .collect()
            })
            .collect();

        let mut intern_all =
            |names: &HashSet<String>| names.iter().map(|name| vars.intern(name)).collect();
        let mut aliased: Vec<u32> = intern_all(aliased_vars);
        let mut statics: Vec<u32> = intern_all(static_vars);

        // An unknown pointer store or call can alias an aggregate parameter even
        // when this function contains no direct GetAddress for that aggregate.
        // Treat aggregates present in the function as externally observable in
        // that case, while retaining precise elimination for read-only functions.
        let instructions = || cfg.blocks.iter().flat_map(|block| &block.instructions);
        if instructions().any(is_unknown_memory_write) {
            for instr in instructions() {
                if let TackyInstr::CopyToOffset { dst_name, .. }
                | TackyInstr::CopyStruct { dst_name, .. } = instr
                {
                    aliased.push(vars.intern(dst_name));
                }
            }
        }

        // Give variables that can be live between blocks the lowest ids. The
        // sets kept per block then stay small however many block-local
        // temporaries exist.
        let mut crosses_blocks = upward_exposed(&effects, &operands, vars.len());
        for &var in aliased.iter().chain(&statics) {
            crosses_blocks[var as usize] = true;
        }
        let mut new_ids = vec![0; vars.len()];
        let vars_by_locality = (0..vars.len())
            .filter(|&var| crosses_blocks[var])
            .chain((0..vars.len()).filter(|&var| !crosses_blocks[var]));
        for (new_id, var) in vars_by_locality.enumerate() {
            new_ids[var] = new_id as u32;
        }
        let renumber = |var: &mut u32| *var = new_ids[*var as usize];
        let vars_in_effects = effects.iter_mut().flatten().filter_map(Effect::target_mut);
        vars_in_effects
            .chain(&mut operands)
            .chain(&mut aliased)
            .chain(&mut statics)
            .for_each(renumber);

        let aliased: BitSet = aliased.into_iter().collect();
        let statics: BitSet = statics.into_iter().collect();
        let mut observable = aliased.clone();
        observable.union_with(&statics);
        Self {
            effects,
            operands,
            aliased,
            statics,
            observable,
        }
    }

    /// Runs liveness to a fixpoint, then drops each block's dead stores.
    ///
    /// Nothing is removed during the fixpoint: a store that is live across a
    /// loop back-edge looks dead on the first visit (its successors' live-in
    /// sets are still empty) and would be deleted before liveness converges.
    fn remove_dead(&mut self, cfg: &mut Cfg) -> bool {
        let block_count = cfg.blocks.len();
        let mut live_in = vec![BitSet::default(); block_count];
        let mut live = BitSet::default();
        let mut worklist = Worklist::new((0..block_count).rev());

        while let Some(id) = worklist.pop() {
            self.live_out(&cfg.blocks[id].successors, &live_in, &mut live);
            for effect in self.effects[id].iter().rev() {
                self.transfer(effect, &mut live);
            }
            if live_in[id] != live {
                live_in[id].copy_from(&live);
                for pred in &cfg.blocks[id].predecessors {
                    worklist.push(pred);
                }
            }
        }

        let mut changed = false;
        let mut keep = Vec::new();
        for (id, block) in cfg.blocks.iter_mut().enumerate() {
            self.live_out(&block.successors, &live_in, &mut live);
            keep.clear();
            for effect in self.effects[id].iter().rev() {
                let dead = self.is_dead(effect, &live);
                keep.push(!dead);
                if !dead {
                    self.transfer(effect, &mut live);
                }
            }
            if keep.contains(&false) {
                changed = true;
                let mut kept = keep.iter().rev();
                block.instructions.retain(|_| *kept.next().unwrap_or(&true));
                let mut kept = keep.iter().rev();
                self.effects[id].retain(|_| *kept.next().unwrap_or(&true));
            }
        }
        changed
    }

    fn live_out(&self, successors: &[NodeId], live_in: &[BitSet], live: &mut BitSet) {
        live.clear();
        for successor in successors {
            match successor {
                NodeId::Exit => live.union_with(&self.statics),
                NodeId::Block(id) => live.union_with(&live_in[*id]),
                NodeId::Entry => {}
            }
        }
    }

    fn operands(&self, range: &Range<u32>) -> &[u32] {
        &self.operands[range.start as usize..range.end as usize]
    }

    /// Kill destinations, then generate sources.
    fn transfer(&self, effect: &Effect, live: &mut BitSet) {
        match effect.kind {
            // A dead, unobservable aggregate write does not read its source.
            EffectKind::PartialWrite(dst) => {
                if self.aggregate_is_dead(dst, live) {
                    return;
                }
                live.insert(dst);
            }
            EffectKind::StructWrite(dst) => {
                let dead = self.aggregate_is_dead(dst, live);
                live.remove(dst);
                if dead {
                    return;
                }
            }
            EffectKind::Pinned | EffectKind::Define(_) => {
                for &var in self.operands(&effect.kills) {
                    live.remove(var);
                }
            }
        }
        for &var in self.operands(&effect.reads) {
            live.insert(var);
        }
        if effect.reads_memory {
            live.union_with(&self.aliased);
        }
    }

    fn aggregate_is_dead(&self, dst: u32, live: &BitSet) -> bool {
        !live.contains(dst) && !self.observable.contains(dst)
    }

    fn is_dead(&self, effect: &Effect, live: &BitSet) -> bool {
        match effect.kind {
            EffectKind::Pinned => false,
            EffectKind::Define(dst) => !self.statics.contains(dst) && !live.contains(dst),
            EffectKind::PartialWrite(dst) | EffectKind::StructWrite(dst) => {
                self.aggregate_is_dead(dst, live)
            }
        }
    }
}

fn lower_effect(instr: &TackyInstr, vars: &mut VarInterner, operands: &mut Vec<u32>) -> Effect {
    let kills_start = operands.len() as u32;
    if let TackyInstr::InlineAsm(asm) = instr {
        for val in asm.written_vals() {
            if let TackyVal::Var(name) = val {
                operands.push(vars.intern(name));
            }
        }
    }
    let kind = match instr {
        TackyInstr::CopyToOffset { dst_name, .. } => {
            EffectKind::PartialWrite(vars.intern(dst_name))
        }
        TackyInstr::CopyStruct { dst_name, .. } => EffectKind::StructWrite(vars.intern(dst_name)),
        _ => match get_instr_dst(instr) {
            Some(dst) => {
                let dst = vars.intern(dst);
                operands.push(dst);
                if is_unknown_memory_write(instr)
                    || matches!(instr, TackyInstr::Load { volatile: true, .. })
                {
                    EffectKind::Pinned
                } else {
                    EffectKind::Define(dst)
                }
            }
            None => EffectKind::Pinned,
        },
    };
    let reads_start = operands.len() as u32;
    crate::optimize::for_each_instr_source_var(instr, |name| operands.push(vars.intern(name)));

    Effect {
        kind,
        kills: kills_start..reads_start,
        reads: reads_start..operands.len() as u32,
        // Calls, loads, atomics and asm templates may read any addressable
        // object. A plain store only reads its two operands.
        reads_memory: matches!(
            instr,
            TackyInstr::FunCall { .. }
                | TackyInstr::Load { .. }
                | TackyInstr::AtomicFetch { .. }
                | TackyInstr::AtomicExchange { .. }
                | TackyInstr::AtomicCompareExchange { .. }
                | TackyInstr::AtomicCompareSwap { .. }
                | TackyInstr::InlineAsm(_)
        ),
    }
}

/// Instructions that may write memory the analysis cannot name. They are also
/// never removable, whatever happens to their results.
fn is_unknown_memory_write(instr: &TackyInstr) -> bool {
    matches!(
        instr,
        TackyInstr::FunCall { .. }
            | TackyInstr::InlineAsm(_)
            | TackyInstr::Store { .. }
            | TackyInstr::AtomicFence
            | TackyInstr::AtomicFetch { .. }
            | TackyInstr::AtomicExchange { .. }
            | TackyInstr::AtomicCompareExchange { .. }
            | TackyInstr::AtomicCompareSwap { .. }
            | TackyInstr::BuiltinSetjmp { .. }
            | TackyInstr::BuiltinLongjmp { .. }
            | TackyInstr::VaStart { .. }
    )
}
