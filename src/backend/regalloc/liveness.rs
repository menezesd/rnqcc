//! Assembly CFG construction and backward register liveness.

use super::NodeEffects;
use crate::bitset::BitSet;
use crate::types::AsmInstr;
use std::collections::{HashMap, HashSet, VecDeque};

/// A basic block of the assembly CFG; edges are block indices.
pub(super) struct AsmBlock {
    pub(super) start: usize,
    /// Exclusive.
    pub(super) end: usize,
    pub(super) succs: Vec<usize>,
    pub(super) preds: Vec<usize>,
    /// Leaves the function after its last instruction.
    pub(super) reaches_exit: bool,
}

/// Approximate execution frequency using backward branch spans. A difference
/// array keeps nested loops linear in the number of blocks and edges. This
/// only influences spill choices, never liveness or interference.
pub(super) fn execution_weights(blocks: &[AsmBlock]) -> Vec<f64> {
    let mut delta = vec![0i32; blocks.len() + 1];
    for (tail, block) in blocks.iter().enumerate() {
        for &head in &block.succs {
            if head <= tail {
                delta[head] += 1;
                delta[tail + 1] -= 1;
            }
        }
    }
    let mut depth = 0;
    let mut weights = Vec::new();
    for (block, change) in blocks.iter().zip(delta) {
        depth += change;
        weights.resize(block.end, 8.0f64.powi(depth.min(3)));
    }
    weights
}

pub(super) fn build_asm_cfg(instrs: &[AsmInstr]) -> Vec<AsmBlock> {
    if instrs.is_empty() {
        return vec![];
    }

    // Identify block boundaries: labels start blocks; jmp/jmpcc/ret end blocks
    let mut leaders: Vec<usize> = Vec::with_capacity(instrs.len() / 2 + 1);
    leaders.push(0); // first instruction is always a leader
    let mut leader_set: HashSet<usize> = HashSet::with_capacity(instrs.len());
    leader_set.insert(0);
    for (i, instr) in instrs.iter().enumerate() {
        match instr {
            AsmInstr::Label(_) if leader_set.insert(i) => {
                leaders.push(i);
            }
            AsmInstr::Jmp(_)
            | AsmInstr::NonlocalJmp(_)
            | AsmInstr::JmpCC(_, _)
            | AsmInstr::JmpIndirect(_)
            | AsmInstr::BuiltinLongjmp { .. }
            | AsmInstr::Ret
            | AsmInstr::TailCall(..)
            | AsmInstr::Unreachable
                if i + 1 < instrs.len() && leader_set.insert(i + 1) =>
            {
                leaders.push(i + 1);
            }
            _ => {}
        }
    }
    leaders.sort();
    leaders.dedup();

    // Create blocks
    let mut blocks: Vec<AsmBlock> = Vec::with_capacity(leaders.len());
    for w in leaders.windows(2) {
        blocks.push(AsmBlock {
            start: w[0],
            end: w[1],
            succs: vec![],
            preds: vec![],
            reaches_exit: false,
        });
    }
    blocks.push(AsmBlock {
        start: leaders.last().copied().unwrap_or(0),
        end: instrs.len(),
        succs: vec![],
        preds: vec![],
        reaches_exit: false,
    });

    // Build label → block index map
    let mut label_to_block: HashMap<&str, usize> = HashMap::with_capacity(blocks.len());
    for (bi, block) in blocks.iter().enumerate() {
        if let AsmInstr::Label(label) = &instrs[block.start] {
            label_to_block.insert(label.as_str(), bi);
        }
    }

    // Add edges
    let num = blocks.len();
    for bi in 0..num {
        let last_idx = blocks[bi].end - 1;
        let last = &instrs[last_idx];
        match last {
            AsmInstr::Ret
            | AsmInstr::TailCall(..)
            | AsmInstr::Unreachable
            | AsmInstr::NonlocalJmp(_) => {
                blocks[bi].reaches_exit = true;
            }
            AsmInstr::Jmp(label) => {
                if let Some(&ti) = label_to_block.get(label.as_str()) {
                    blocks[bi].succs.push(ti);
                    blocks[ti].preds.push(bi);
                }
            }
            AsmInstr::JmpCC(_, label) => {
                if let Some(&ti) = label_to_block.get(label.as_str()) {
                    blocks[bi].succs.push(ti);
                    blocks[ti].preds.push(bi);
                }
                // Fall-through
                if bi + 1 < num {
                    // A conditional branch may target the immediately
                    // following block.  Keep the CFG edge set unique so
                    // liveness worklists and predecessor walks do not repeat
                    // the same block for that common shape.
                    if !blocks[bi].succs.contains(&(bi + 1)) {
                        blocks[bi].succs.push(bi + 1);
                        blocks[bi + 1].preds.push(bi);
                    }
                }
            }
            AsmInstr::JmpIndirect(_) => {
                for ti in label_to_block.values().copied() {
                    blocks[bi].succs.push(ti);
                    blocks[ti].preds.push(bi);
                }
            }
            AsmInstr::BuiltinLongjmp { .. } => {
                // The saved target is produced by BuiltinSetjmp and is not
                // represented as a label operand here.  Conservatively treat
                // every local label as a possible target, while excluding the
                // normal fall-through path just as the frontend CFG does.
                for ti in label_to_block.values().copied() {
                    blocks[bi].succs.push(ti);
                    blocks[ti].preds.push(bi);
                }
            }
            _ => {
                // Fall-through
                if bi + 1 < num {
                    blocks[bi].succs.push(bi + 1);
                    blocks[bi + 1].preds.push(bi);
                }
            }
        }
    }

    blocks
}

/// Registers live on exit from every block.
///
/// Per-instruction live sets are not materialized: [`for_each_live_after`]
/// replays each block backward from its live-out set.
pub(super) fn block_live_out(
    blocks: &[AsmBlock],
    effects: &NodeEffects,
    exit_live: &BitSet,
    node_count: usize,
) -> Vec<BitSet> {
    // Per-block gen (upward-exposed uses) and kill (definitions).
    let empty = BitSet::with_capacity(node_count);
    let mut gen = vec![empty.clone(); blocks.len()];
    let mut kill = vec![empty.clone(); blocks.len()];
    for (id, block) in blocks.iter().enumerate() {
        for i in (block.start..block.end).rev() {
            for &node in effects.updated(i) {
                gen[id].remove(node);
                kill[id].insert(node);
            }
            for &node in effects.used(i) {
                gen[id].insert(node);
            }
        }
    }

    let live_out = |id: usize, live_in: &[BitSet], out: &mut BitSet| {
        out.clear();
        for &succ in &blocks[id].succs {
            out.union_with(&live_in[succ]);
        }
        if blocks[id].reaches_exit {
            out.union_with(exit_live);
        }
    };

    let mut live_in = vec![empty.clone(); blocks.len()];
    let mut worklist: VecDeque<usize> = (0..blocks.len()).rev().collect();
    let mut queued = vec![true; blocks.len()];
    let mut live = empty.clone();
    while let Some(id) = worklist.pop_front() {
        queued[id] = false;
        live_out(id, &live_in, &mut live);
        live.subtract(&kill[id]);
        live.union_with(&gen[id]);
        if live_in[id] != live {
            live_in[id].copy_from(&live);
            for &pred in &blocks[id].preds {
                if !std::mem::replace(&mut queued[pred], true) {
                    worklist.push_back(pred);
                }
            }
        }
    }

    let mut out = vec![empty; blocks.len()];
    for (id, block_out) in out.iter_mut().enumerate() {
        live_out(id, &live_in, block_out);
    }
    out
}

/// Calls `f(instr_index, live_after)` for every instruction, walking each block
/// backward.
pub(super) fn for_each_live_after(
    blocks: &[AsmBlock],
    effects: &NodeEffects,
    live_out: &[BitSet],
    mut f: impl FnMut(usize, &BitSet),
) {
    let mut live = BitSet::default();
    for (block, block_out) in blocks.iter().zip(live_out) {
        live.copy_from(block_out);
        for i in (block.start..block.end).rev() {
            f(i, &live);
            for &node in effects.updated(i) {
                live.remove(node);
            }
            for &node in effects.used(i) {
                live.insert(node);
            }
        }
    }
}
