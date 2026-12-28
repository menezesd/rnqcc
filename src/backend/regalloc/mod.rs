//! Graph-coloring register allocation shared by every backend.
//!
//! Each register class is allocated separately. The registers taking part get
//! dense node ids, the class's colors first and then the candidate pseudos in
//! order of first appearance, so allocation runs on bitsets and its result
//! depends only on the input. Coalescing merges ids; the instructions
//! themselves are rewritten once, at the end.

use crate::bitset::BitSet;
use crate::types::*;
use indexmap::{IndexMap, IndexSet};
use std::collections::HashSet;
use std::ops::Range;

mod effects;
mod graph;
mod liveness;

pub(crate) use effects::for_each_operand_mut;
pub(crate) use effects::{reg_effects_of, RegRef};
use graph::{Graph, Move};

// ============================================================
// Register Sets
// ============================================================

// Caller-saved colors come first. Callee-saved colors follow these, so a
// function with low register pressure does not need extra prologue saves.
const GP_COLOR_ORDER: [Reg; 7] = [
    Reg::AX,
    Reg::CX,
    Reg::DX,
    Reg::DI,
    Reg::SI,
    Reg::R8,
    Reg::R9,
];

// XMM allocatable registers (k=14): all caller-saved
const XMM_COLOR_ORDER: [XmmReg; 14] = [
    XmmReg::XMM0,
    XmmReg::XMM1,
    XmmReg::XMM2,
    XmmReg::XMM3,
    XmmReg::XMM4,
    XmmReg::XMM5,
    XmmReg::XMM6,
    XmmReg::XMM7,
    XmmReg::XMM8,
    XmmReg::XMM9,
    XmmReg::XMM10,
    XmmReg::XMM11,
    XmmReg::XMM12,
    XmmReg::XMM13,
];
const COALESCING_INSTRUCTION_LIMIT: usize = 50_000;
const COALESCING_MOVE_LIMIT: usize = 20_000;

pub const GP_CALLEE_SAVED: [Reg; 5] = [Reg::BX, Reg::R12, Reg::R13, Reg::R14, Reg::R15];

const ARG_INT_REGS: [Reg; 6] = [Reg::DI, Reg::SI, Reg::DX, Reg::CX, Reg::R8, Reg::R9];
const ARG_SSE_REGS: [XmmReg; 8] = [
    XmmReg::XMM0,
    XmmReg::XMM1,
    XmmReg::XMM2,
    XmmReg::XMM3,
    XmmReg::XMM4,
    XmmReg::XMM5,
    XmmReg::XMM6,
    XmmReg::XMM7,
];

const CALLER_SAVED_GP: [Reg; 9] = [
    Reg::AX,
    Reg::CX,
    Reg::DX,
    Reg::DI,
    Reg::SI,
    Reg::R8,
    Reg::R9,
    Reg::R10,
    Reg::R11,
];

const ALL_XMM: [XmmReg; 16] = [
    XmmReg::XMM0,
    XmmReg::XMM1,
    XmmReg::XMM2,
    XmmReg::XMM3,
    XmmReg::XMM4,
    XmmReg::XMM5,
    XmmReg::XMM6,
    XmmReg::XMM7,
    XmmReg::XMM8,
    XmmReg::XMM9,
    XmmReg::XMM10,
    XmmReg::XMM11,
    XmmReg::XMM12,
    XmmReg::XMM13,
    XmmReg::XMM14,
    XmmReg::XMM15,
];

/// v20-v31. The emitter keeps v16-v19 for itself.
pub(crate) const AARCH64_VECTOR: [XmmReg; 12] = [
    XmmReg::XMM20,
    XmmReg::XMM21,
    XmmReg::XMM22,
    XmmReg::XMM23,
    XmmReg::XMM24,
    XmmReg::XMM25,
    XmmReg::XMM26,
    XmmReg::XMM27,
    XmmReg::XMM28,
    XmmReg::XMM29,
    XmmReg::XMM30,
    XmmReg::XMM31,
];

const AARCH64_XMM: [XmmReg; 20] = {
    let mut regs = [XmmReg::XMM0; 20];
    let mut i = 0;
    while i < 20 {
        regs[i] = if i < 8 {
            ARG_SSE_REGS[i]
        } else {
            AARCH64_VECTOR[i - 8]
        };
        i += 1;
    }
    regs
};

const AARCH64_GP_COLOR_ORDER: [Reg; 7] = [
    Reg::AX,
    Reg::DI,
    Reg::SI,
    Reg::DX,
    Reg::CX,
    Reg::R8,
    Reg::R9,
];

const AARCH64_CALLER_SAVED_GP: [Reg; 13] = [
    Reg::AX,
    Reg::DI,
    Reg::SI,
    Reg::DX,
    Reg::CX,
    Reg::R8,
    Reg::R9,
    Reg::R12,
    Reg::R10,
    Reg::R11,
    Reg::R13,
    Reg::R14,
    Reg::R15,
];

const AARCH64_ARG_INT_REGS: [Reg; 8] = [
    Reg::AX,
    Reg::DI,
    Reg::SI,
    Reg::DX,
    Reg::CX,
    Reg::R8,
    Reg::R9,
    Reg::R12,
];

pub struct RegAllocProfile {
    /// The frame builder can reuse an offset for disjoint original ranges.
    /// A merged spill has a longer lifetime and cannot inherit that offset.
    fixed_spill_slots: bool,
    gp_color_order: &'static [Reg],
    xmm_color_order: &'static [XmmReg],
    gp_callee_saved: &'static [Reg],
    xmm_callee_saved: &'static [XmmReg],
    arg_int_regs: &'static [Reg],
    arg_sse_regs: &'static [XmmReg],
    caller_saved_gp: &'static [Reg],
    caller_saved_xmm: &'static [XmmReg],
}

pub const X86_64_REG_ALLOC_PROFILE: RegAllocProfile = RegAllocProfile {
    fixed_spill_slots: false,
    gp_color_order: &GP_COLOR_ORDER,
    xmm_color_order: &XMM_COLOR_ORDER,
    gp_callee_saved: &GP_CALLEE_SAVED,
    xmm_callee_saved: &[],
    arg_int_regs: &ARG_INT_REGS,
    arg_sse_regs: &ARG_SSE_REGS,
    caller_saved_gp: &CALLER_SAVED_GP,
    caller_saved_xmm: &ALL_XMM,
};

const AARCH64_CALLEE_SAVED: [Reg; 10] = [
    Reg::ArmSaved(19),
    Reg::ArmSaved(20),
    Reg::ArmSaved(21),
    Reg::ArmSaved(22),
    Reg::ArmSaved(23),
    Reg::ArmSaved(24),
    Reg::ArmSaved(25),
    Reg::ArmSaved(26),
    Reg::ArmSaved(27),
    Reg::ArmSaved(28),
];

pub(crate) fn arm_profile(leaf: bool, use_saved: bool, fixed_spill_slots: bool) -> RegAllocProfile {
    let mut profile = if leaf {
        AARCH64_LEAF_PROFILE
    } else {
        AARCH64_REG_ALLOC_PROFILE
    };
    profile.fixed_spill_slots = fixed_spill_slots;
    if use_saved {
        profile.gp_callee_saved = &AARCH64_CALLEE_SAVED;
        // AAPCS64 preserves the low 64 bits of v8-v15. Only f32 and
        // f64 pseudos are eligible for this class (never whole vectors).
        profile.xmm_callee_saved = &ALL_XMM[8..];
    }
    profile
}

pub const AARCH64_REG_ALLOC_PROFILE: RegAllocProfile = RegAllocProfile {
    fixed_spill_slots: true,
    gp_color_order: &AARCH64_GP_COLOR_ORDER,
    xmm_color_order: &AARCH64_XMM,
    gp_callee_saved: &[],
    xmm_callee_saved: &[],
    arg_int_regs: &AARCH64_ARG_INT_REGS,
    arg_sse_regs: &ARG_SSE_REGS,
    caller_saved_gp: &AARCH64_CALLER_SAVED_GP,
    caller_saved_xmm: &AARCH64_XMM,
};

/// Scalar leaf functions do not need the implicit atomic and aggregate
/// scratch registers x7, x12 and x13. All three are caller-saved.
pub const AARCH64_LEAF_PROFILE: RegAllocProfile = RegAllocProfile {
    gp_color_order: &[
        Reg::AX,
        Reg::DI,
        Reg::SI,
        Reg::DX,
        Reg::CX,
        Reg::R8,
        Reg::R9,
        Reg::R12,
        Reg::R14,
        Reg::R15,
    ],
    ..AARCH64_REG_ALLOC_PROFILE
};

// ============================================================
// Allocation
// ============================================================

/// A hard register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegId {
    Gp(Reg),
    Xmm(XmmReg),
}

impl RegId {
    fn operand(self) -> AsmOperand {
        match self {
            Self::Gp(reg) => AsmOperand::Reg(reg),
            Self::Xmm(reg) => AsmOperand::Xmm(reg),
        }
    }
}

#[derive(Default)]
pub struct RegAllocResult {
    pub callee_saved: Vec<Reg>,
    pub fp_callee_saved: Vec<XmmReg>,
}

/// Whether control may come back out of a call in `instructions` a second time.
///
/// Values needed after that second return must still be where they were at the
/// first one, even if they looked dead in between. `__builtin_longjmp` does
/// not restore registers, and a merged spill slot may have been overwritten.
fn returns_twice(instructions: &[AsmInstr]) -> bool {
    instructions.iter().any(|instr| match instr {
        AsmInstr::BuiltinSetjmp { .. } => true,
        AsmInstr::Call(name, ..) => matches!(
            name.trim_start_matches('_'),
            "setjmp" | "sigsetjmp" | "savectx" | "vfork" | "getcontext"
        ),
        _ => false,
    })
}

/// Replaces pseudo-registers with hard registers where they fit. Pseudos that
/// must live in memory, or that could not be colored, are left for the backend
/// to give stack slots. Names for which `is_aliased` holds are never candidates,
/// and neither is anything in a function that a `setjmp` can return to twice.
pub fn allocate_registers(
    func: &mut AsmFunction,
    is_aliased: impl Fn(&str) -> bool,
    types: &IndexMap<String, CType>,
    arr_sizes: &IndexMap<String, usize>,
    ret_regs: &[RegId],
    profile: &RegAllocProfile,
    no_coalescing: bool,
) -> RegAllocResult {
    if returns_twice(&func.instructions) {
        return RegAllocResult::default();
    }
    let x87_stores: HashSet<&str> = func
        .instructions
        .iter()
        .filter_map(|instr| match instr {
            AsmInstr::X87StoreFloat(_, AsmOperand::Pseudo(name)) => Some(name.as_str()),
            _ => None,
        })
        .collect();

    let mut gp_candidates = IndexSet::new();
    let mut xmm_candidates = IndexSet::new();
    for instr in &func.instructions {
        let effects = reg_effects_of(instr, profile);
        for reg in effects.used.into_iter().chain(effects.updated) {
            let RegRef::Pseudo(name) = reg else { continue };
            if gp_candidates.contains(name)
                || xmm_candidates.contains(name)
                || is_aliased(name)
                || arr_sizes.contains_key(name)
                || x87_stores.contains(name)
            {
                continue;
            }
            match types.get(name).copied().unwrap_or(CType::Int) {
                CType::Float | CType::Double | CType::Vector128 | CType::Vector256 => {
                    xmm_candidates.insert(name.to_string());
                }
                // These values occupy more than one general-purpose register.
                // Their target-specific lowering addresses individual limbs
                // from a stack or data operand, so a scalar register
                // allocation would lose the second limb.
                CType::Int128 | CType::UInt128 | CType::LongDouble | CType::Struct => {}
                _ => {
                    gp_candidates.insert(name.to_string());
                }
            }
        }
    }

    let gp_regs: Vec<RegId> = profile
        .gp_color_order
        .iter()
        .chain(profile.gp_callee_saved)
        .map(|&r| RegId::Gp(r))
        .collect();
    let xmm_regs: Vec<RegId> = profile
        .xmm_color_order
        .iter()
        .chain(profile.xmm_callee_saved)
        .map(|&r| RegId::Xmm(r))
        .collect();
    for (hard, candidates) in [(gp_regs, gp_candidates), (xmm_regs, xmm_candidates)] {
        let class = RegClass { hard, candidates };
        class.allocate(
            &mut func.instructions,
            ret_regs,
            profile,
            no_coalescing,
            types,
        );
    }

    // Check the actual assignments, including precolored operands.
    let mut result = RegAllocResult::default();
    for instr in &mut func.instructions {
        for_each_operand_mut(instr, |op| match op {
            AsmOperand::Reg(reg)
                if profile.gp_callee_saved.contains(reg) && !result.callee_saved.contains(reg) =>
            {
                result.callee_saved.push(*reg)
            }
            AsmOperand::Xmm(reg)
                if profile.xmm_callee_saved.contains(reg)
                    && !result.fp_callee_saved.contains(reg) =>
            {
                result.fp_callee_saved.push(*reg)
            }
            _ => (),
        });
    }
    result
}

/// One register class and the pseudos competing for it.
///
/// Node ids `0..hard.len()` are the hard registers in color order; candidates
/// follow. Registers outside the class have no node and are ignored.
struct RegClass {
    hard: Vec<RegId>,
    candidates: IndexSet<String>,
}

impl RegClass {
    fn node_count(&self) -> usize {
        self.hard.len() + self.candidates.len()
    }

    fn node(&self, reg: RegRef) -> Option<u32> {
        let node = match reg {
            RegRef::Gp(reg) => self.hard.iter().position(|&r| r == RegId::Gp(reg)),
            RegRef::Xmm(reg) => self.hard.iter().position(|&r| r == RegId::Xmm(reg)),
            RegRef::Pseudo(name) => {
                let candidate = self.candidates.get_index_of(name);
                candidate.map(|index| self.hard.len() + index)
            }
        };
        node.map(|node| node as u32)
    }

    fn allocate(
        &self,
        instrs: &mut Vec<AsmInstr>,
        ret_regs: &[RegId],
        profile: &RegAllocProfile,
        no_coalescing: bool,
        types: &IndexMap<String, CType>,
    ) {
        if self.candidates.is_empty() {
            return;
        }
        let hard = self.hard.len() as u32;
        let node_count = self.node_count();
        let blocks = liveness::build_asm_cfg(instrs);
        let weights = liveness::execution_weights(&blocks);
        let mut effects = NodeEffects::new(self, instrs, profile);
        let mut moves = self.moves(instrs, types);
        let mut label_dsts = self.label_address_dsts(instrs);
        let mut exit_live = BitSet::with_capacity(node_count);
        for (node, reg) in self.hard.iter().enumerate() {
            if ret_regs.contains(reg) {
                exit_live.insert(node as u32);
            }
        }

        let coalesce = !no_coalescing
            && !coalescing_would_be_too_expensive(instrs.len(), moves.len(), COALESCING_MOVE_LIMIT);
        let early: Vec<bool> = instrs
            .iter()
            .map(|i| matches!(i, AsmInstr::Vector(vector) if vector.early_clobber()))
            .collect();
        // Vectors do not survive a call in a register that is only half
        // saved by the callee.
        let clobbers: Vec<bool> = instrs
            .iter()
            .map(|i| match i {
                AsmInstr::Call(..) => true,
                AsmInstr::InlineAsm(asm) => !asm.precise_clobbers,
                _ => false,
            })
            .collect();
        let half_saved: Vec<u32> = profile
            .xmm_callee_saved
            .iter()
            .filter_map(|&reg| self.node(RegRef::Xmm(reg)))
            .collect();
        let vectors: Vec<u32> = (hard..)
            .zip(&self.candidates)
            .filter(|(_, name)| {
                matches!(types.get(*name), Some(CType::Vector128 | CType::Vector256))
            })
            .map(|(node, _)| node)
            .collect();
        // The node each original node has been merged into so far.
        let mut roots: Vec<u32> = (0..node_count as u32).collect();
        let mut removed = vec![false; instrs.len()];
        let graph = loop {
            let live_out = liveness::block_live_out(&blocks, &effects, &exit_live, node_count);
            let costs = self.spill_costs(&effects, &label_dsts, &weights);
            let mut graph = Graph::new(hard, costs);
            // A whole-value copy can share its source register while the
            // source is live. A narrowing copy of a live long cannot, since
            // a 32-bit write would destroy its upper half.
            let wide: BitSet = vectors.iter().map(|&n| roots[n as usize]).collect();
            let mut copy_at = vec![None; instrs.len()];
            for (id, mov) in moves.iter().enumerate() {
                if !mov.clears_upper {
                    copy_at[mov.index] = Some(id);
                }
            }
            liveness::for_each_live_after(&blocks, &effects, &live_out, |i, live| {
                let source = copy_at[i].map(|id| {
                    let mov = &mut moves[id];
                    mov.live_source = live.contains(mov.src);
                    mov.src
                });
                for &node in effects.updated(i) {
                    graph.add_edges(node, live, source);
                }
                if early[i] {
                    let read: BitSet = effects.used(i).iter().copied().collect();
                    for &node in effects.updated(i) {
                        graph.add_edges(node, &read, None);
                    }
                }
                // A call keeps only the low half of the callee-saved vector
                // registers.
                if clobbers[i] && !vectors.is_empty() {
                    let mut across = live.clone();
                    across.intersect_with(&wide);
                    for &node in &half_saved {
                        graph.add_edges(node, &across, None);
                    }
                }
            });
            if !coalesce {
                break graph;
            }
            let Some(merged) = graph.coalesce(&moves) else {
                break graph;
            };

            for node in roots.iter_mut().chain(&mut label_dsts) {
                *node = merged[*node as usize];
            }
            effects.rename(&merged);
            moves.retain_mut(|mov| {
                mov.src = merged[mov.src as usize];
                mov.dst = merged[mov.dst as usize];
                // Keep a required zero extension even on a hard self-move.
                let redundant = mov.src == mov.dst && !(mov.clears_upper && mov.src < hard);
                if redundant {
                    removed[mov.index] = true;
                    effects.clear(mov.index);
                }
                !redundant
            });
        };

        let live_pseudos = (hard..node_count as u32).filter(|&n| roots[n as usize] == n);
        let colors = graph.color(live_pseudos);
        if profile.fixed_spill_slots {
            // Register coalescing is still profitable. A pair which ends up
            // in memory, however, must keep the original slots and the move.
            for (id, root) in roots.iter_mut().enumerate() {
                if colors[*root as usize].is_none() {
                    *root = id as u32;
                }
            }
        } else if coalesce {
            graph.share_spills(&mut roots, &colors, |node| {
                types.get(&self.candidates[(node - hard) as usize]).copied()
            });
        }
        self.rewrite(instrs, &removed, &roots, &colors);
    }

    fn moves(&self, instrs: &[AsmInstr], types: &IndexMap<String, CType>) -> Vec<Move> {
        // Check the original types before any renaming. Only between two
        // 32-bit integer pseudos is a longword move a known whole-value copy.
        // Hard registers and untyped temporaries may carry wider values.
        let int32 = |op: &AsmOperand| {
            matches!(op, AsmOperand::Pseudo(name)
                if matches!(types.get(name), Some(CType::Int | CType::UInt)))
        };
        let mut moves = Vec::new();
        for (index, instr) in instrs.iter().enumerate() {
            let AsmInstr::Mov(ty, src, dst) = instr else {
                continue;
            };
            let node = |op| RegRef::of_operand(op).and_then(|reg| self.node(reg));
            if let (Some(from), Some(to)) = (node(src), node(dst)) {
                moves.push(Move {
                    index,
                    src: from,
                    dst: to,
                    clears_upper: matches!(ty, AsmType::Longword) && !(int32(src) && int32(dst)),
                    live_source: false,
                });
            }
        }
        moves
    }

    fn label_address_dsts(&self, instrs: &[AsmInstr]) -> Vec<u32> {
        let dsts = instrs.iter().filter_map(|instr| match instr {
            AsmInstr::LoadLabelAddress(_, AsmOperand::Pseudo(name)) => {
                self.node(RegRef::Pseudo(name))
            }
            _ => None,
        });
        dsts.collect()
    }

    /// How much each node is used; hard registers cannot be spilled.
    fn spill_costs(&self, effects: &NodeEffects, label_dsts: &[u32], weights: &[f64]) -> Vec<f64> {
        let mut costs = vec![0.0; self.node_count()];
        for (span, weight) in effects.spans.iter().zip(weights) {
            for &node in &effects.nodes[span.used.start as usize..span.updated.end as usize] {
                costs[node as usize] += weight;
            }
        }
        for &node in label_dsts {
            costs[node as usize] += 1000.0;
        }
        costs[..self.hard.len()].fill(f64::INFINITY);
        costs
    }

    fn rewrite(
        &self,
        instrs: &mut Vec<AsmInstr>,
        removed: &[bool],
        roots: &[u32],
        colors: &[Option<u32>],
    ) {
        let mut index = 0;
        instrs.retain_mut(|instr| {
            index += 1;
            for_each_operand_mut(instr, |op| {
                let AsmOperand::Pseudo(name) = op else { return };
                let Some(node) = self.node(RegRef::Pseudo(name)) else {
                    return;
                };
                let root = roots[node as usize];
                if let Some(color) = colors[root as usize] {
                    *op = self.hard[color as usize].operand();
                } else if root != node {
                    // Spilled, but merged pseudos still share one slot.
                    name.clone_from(&self.candidates[root as usize - self.hard.len()]);
                }
            });
            if removed[index - 1]
                && !matches!(
                    instr,
                    AsmInstr::Mov(_, AsmOperand::Pseudo(_), AsmOperand::Pseudo(_))
                )
            {
                return false;
            }
            should_keep_mov(instr)
        });
    }
}

/// Node ids read and written by each instruction.
struct NodeEffects {
    nodes: Vec<u32>,
    spans: Vec<EffectSpan>,
}

/// Ranges into [`NodeEffects::nodes`]; `updated` starts where `used` ends.
struct EffectSpan {
    used: Range<u32>,
    updated: Range<u32>,
}

impl NodeEffects {
    fn new(class: &RegClass, instrs: &[AsmInstr], profile: &RegAllocProfile) -> Self {
        let mut nodes = Vec::with_capacity(instrs.len() * 3);
        let mut spans = Vec::with_capacity(instrs.len());
        for instr in instrs {
            let effects = reg_effects_of(instr, profile);
            let start = nodes.len() as u32;
            nodes.extend(effects.used.into_iter().filter_map(|reg| class.node(reg)));
            let middle = nodes.len() as u32;
            nodes.extend(
                effects
                    .updated
                    .into_iter()
                    .filter_map(|reg| class.node(reg)),
            );
            spans.push(EffectSpan {
                used: start..middle,
                updated: middle..nodes.len() as u32,
            });
        }
        Self { nodes, spans }
    }

    fn slice(&self, range: &Range<u32>) -> &[u32] {
        &self.nodes[range.start as usize..range.end as usize]
    }

    fn used(&self, instr: usize) -> &[u32] {
        self.slice(&self.spans[instr].used)
    }

    fn updated(&self, instr: usize) -> &[u32] {
        self.slice(&self.spans[instr].updated)
    }

    fn rename(&mut self, merged: &[u32]) {
        for node in &mut self.nodes {
            *node = merged[*node as usize];
        }
    }

    /// Forgets the effects of an instruction that is being removed.
    fn clear(&mut self, instr: usize) {
        let span = &mut self.spans[instr];
        span.updated.end = span.used.start;
        span.updated.start = span.used.start;
        span.used.end = span.used.start;
    }
}

fn coalescing_would_be_too_expensive(
    instr_count: usize,
    move_count: usize,
    move_limit: usize,
) -> bool {
    instr_count > COALESCING_INSTRUCTION_LIMIT || move_count > move_limit
}

fn is_self_move(a: &AsmOperand, b: &AsmOperand) -> bool {
    match (a, b) {
        (AsmOperand::Reg(r1), AsmOperand::Reg(r2)) => r1 == r2,
        (AsmOperand::Xmm(x1), AsmOperand::Xmm(x2)) => x1 == x2,
        (AsmOperand::Pseudo(n1), AsmOperand::Pseudo(n2)) => n1 == n2,
        _ => false,
    }
}

fn should_keep_mov(instr: &AsmInstr) -> bool {
    match instr {
        AsmInstr::Mov(AsmType::Longword, AsmOperand::Reg(src), AsmOperand::Reg(dst))
            if src == dst =>
        {
            true
        }
        AsmInstr::Mov(_, src, dst) => !is_self_move(src, dst),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::liveness::{block_live_out, build_asm_cfg, for_each_live_after};
    use super::*;

    /// The pseudos live after instruction `index`.
    fn live_after(instrs: &[AsmInstr], index: usize) -> HashSet<String> {
        let profile = &X86_64_REG_ALLOC_PROFILE;
        let mut candidates = IndexSet::new();
        for instr in instrs {
            let effects = reg_effects_of(instr, profile);
            for reg in effects.used.into_iter().chain(effects.updated) {
                if let RegRef::Pseudo(name) = reg {
                    candidates.insert(name.to_string());
                }
            }
        }
        let class = RegClass {
            hard: Vec::new(),
            candidates,
        };
        let blocks = build_asm_cfg(instrs);
        let effects = NodeEffects::new(&class, instrs, profile);
        let live_out = block_live_out(&blocks, &effects, &BitSet::default(), class.node_count());
        let mut names = HashSet::new();
        for_each_live_after(&blocks, &effects, &live_out, |i, live| {
            if i == index {
                live.for_each(|node| {
                    names.insert(class.candidates[node as usize].clone());
                });
            }
        });
        names
    }

    #[test]
    fn indirect_jump_terminates_block_and_targets_all_labels() {
        let instrs = vec![
            AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Pseudo("base".to_string()),
                AsmOperand::Pseudo("target".to_string()),
            ),
            AsmInstr::JmpIndirect(AsmOperand::Pseudo("target".to_string())),
            AsmInstr::Mov(
                AsmType::Longword,
                AsmOperand::Imm(0),
                AsmOperand::Reg(Reg::AX),
            ),
            AsmInstr::Label("a".to_string()),
            AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Pseudo("base".to_string()),
                AsmOperand::Pseudo("target_a".to_string()),
            ),
            AsmInstr::JmpIndirect(AsmOperand::Pseudo("target_a".to_string())),
            AsmInstr::Label("b".to_string()),
            AsmInstr::Ret,
        ];

        let blocks = build_asm_cfg(&instrs);
        assert_eq!(blocks[0].end, 2);

        let label_blocks: HashSet<usize> = blocks
            .iter()
            .enumerate()
            .filter_map(|(idx, block)| match &instrs[block.start] {
                AsmInstr::Label(label) if label == "a" || label == "b" => Some(idx),
                _ => None,
            })
            .collect();
        let succs: HashSet<usize> = blocks[0].succs.iter().copied().collect();
        assert!(label_blocks.is_subset(&succs));
    }

    #[test]
    fn indirect_jump_keeps_label_base_live_at_computed_targets() {
        let instrs = vec![
            AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Pseudo("base".to_string()),
                AsmOperand::Pseudo("target".to_string()),
            ),
            AsmInstr::JmpIndirect(AsmOperand::Pseudo("target".to_string())),
            AsmInstr::Label("again".to_string()),
            AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Pseudo("base".to_string()),
                AsmOperand::Pseudo("next".to_string()),
            ),
            AsmInstr::JmpIndirect(AsmOperand::Pseudo("next".to_string())),
        ];
        assert!(live_after(&instrs, 1).contains("base"));
    }

    #[test]
    fn conditional_branch_to_fallthrough_has_one_cfg_edge() {
        let instrs = vec![
            AsmInstr::JmpCC(CondCode::E, "next".to_string()),
            AsmInstr::Label("next".to_string()),
            AsmInstr::Ret,
        ];

        let blocks = build_asm_cfg(&instrs);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].succs, vec![1]);
        assert_eq!(blocks[1].preds, vec![0]);
    }

    #[test]
    fn builtin_longjmp_has_no_fallthrough_cfg_edge() {
        let instrs = vec![
            AsmInstr::BuiltinLongjmp {
                buf: AsmOperand::Stack(0),
                value: AsmOperand::Imm(1),
            },
            AsmInstr::Mov(
                AsmType::Longword,
                AsmOperand::Imm(0),
                AsmOperand::Reg(Reg::AX),
            ),
            AsmInstr::Label("resume".to_string()),
            AsmInstr::Ret,
        ];

        let blocks = build_asm_cfg(&instrs);
        assert_eq!(blocks.len(), 3);
        assert!(blocks[0].succs.contains(&2));
        assert!(!blocks[0].succs.contains(&1));
    }

    #[test]
    fn longword_copy_can_share_a_live_int_but_not_a_live_long() {
        use AsmInstr::{Cmp, Mov, Ret};
        use AsmOperand::{Imm, Pseudo, Reg as Hard};
        use AsmType::{Longword, Quadword};

        let src = Pseudo("source".into());
        let dst = Pseudo("copy".into());
        let class = RegClass {
            hard: vec![RegId::Gp(Reg::AX), RegId::Gp(Reg::CX)],
            candidates: IndexSet::from(["source".into(), "copy".into()]),
        };
        for (ty, width) in [(CType::UInt, Longword), (CType::ULong, Quadword)] {
            let types = IndexMap::from([("source".into(), ty), ("copy".into(), CType::Int)]);
            let mut code = vec![
                Mov(width, Imm(7), src.clone()),
                Mov(Longword, src.clone(), dst.clone()),
                Cmp(width, Imm(0), src.clone()),
                Cmp(Longword, Imm(0), dst.clone()),
                Ret,
            ];
            class.allocate(&mut code, &[], &X86_64_REG_ALLOC_PROFILE, false, &types);
            if width == Longword {
                assert!(
                    matches!(&code[..], [_, Cmp(_, _, Hard(a)), Cmp(_, _, Hard(b)), Ret] if a == b)
                );
            } else {
                assert!(matches!(code[1], Mov(Longword, Hard(a), Hard(b)) if a != b));
            }
        }
    }

    #[test]
    fn coalescing_is_skipped_only_for_huge_functions() {
        let limit = COALESCING_MOVE_LIMIT;
        assert!(!coalescing_would_be_too_expensive(1, 1, limit));
        assert!(coalescing_would_be_too_expensive(
            COALESCING_INSTRUCTION_LIMIT + 1,
            0,
            limit
        ));
        assert!(coalescing_would_be_too_expensive(3, 3, 2));
    }

    #[test]
    fn allocation_does_not_depend_on_hash_order() {
        // Enough interfering values that some must spill.
        let pseudo = |i: usize| AsmOperand::Pseudo(format!("v{i}"));
        let mut instructions = Vec::new();
        for i in 0..40 {
            instructions.push(AsmInstr::Mov(
                AsmType::Quadword,
                AsmOperand::Imm(i as i64),
                pseudo(i),
            ));
        }
        for i in 0..40 {
            instructions.push(AsmInstr::Mov(AsmType::Quadword, pseudo(i), pseudo(i + 40)));
            instructions.push(AsmInstr::Push(pseudo(i + 40)));
        }
        instructions.push(AsmInstr::Ret);
        let types: IndexMap<String, CType> =
            (0..80).map(|i| (format!("v{i}"), CType::Long)).collect();

        let allocate = || {
            let mut func = AsmFunction {
                alignment: 1,
                name: "f".to_string(),
                global: true,
                instructions: instructions.clone(),
            };
            allocate_registers(
                &mut func,
                |_| false,
                &types,
                &IndexMap::new(),
                &[],
                &X86_64_REG_ALLOC_PROFILE,
                false,
            );
            format!("{:?}", func.instructions)
        };
        let first = allocate();
        assert!((0..8).all(|_| allocate() == first));
    }
}
