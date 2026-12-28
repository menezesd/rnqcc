use crate::bitset::BitSet;
use crate::cfg::{Cfg, NodeId};
use crate::types::*;
use std::collections::{BTreeSet, HashMap, HashSet};

use super::alias::{Access, PointsTo};
use super::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};

mod sums;

// ============================================================
// Loop-Invariant Code Motion
// ============================================================

/// Moves invariant computations out of loops, innermost loops first.
///
/// Hoisting moves instructions between existing blocks, so the dominators and
/// the loops themselves are only computed once.
pub(super) fn loop_invariant_code_motion(
    cfg: &mut Cfg,
    types: &indexmap::IndexMap<String, CType>,
    aliased_vars: &HashSet<String>,
    static_vars: &HashSet<String>,
) -> bool {
    // Every cycle in a graph ordered by block number contains an edge to an
    // earlier (or the same) block.  Skip the expensive dominator analysis
    // entirely for acyclic functions, including very large switch tables.
    let has_backward_edge = cfg.blocks.iter().any(|block| {
        block
            .successors
            .iter()
            .any(|successor| matches!(successor, NodeId::Block(id) if *id <= block.id))
    });
    if !has_backward_edge {
        return false;
    }

    let origins = PointsTo::new(cfg, types, aliased_vars, static_vars);
    let loops = find_loops(cfg, &origins, aliased_vars, static_vars);
    let mut licm = Licm {
        origins,
        def_sites: collect_def_sites(cfg),
        types,
        aliased_vars,
        static_vars,
    };

    // Loops that may still contain something to hoist, by position in `loops`.
    let mut pending: BTreeSet<usize> = (0..loops.len()).collect();
    let mut changed = false;
    while let Some(index) = pending.pop_first() {
        let current = &loops[index];
        if licm.hoist_from(current, cfg) {
            changed = true;
            // Only loops containing one of the two edited blocks can now give
            // a different answer.
            let affected = loops.iter().enumerate().filter(|(_, other)| {
                other.contains(current.header) || other.contains(current.preheader)
            });
            pending.extend(affected.map(|(index, _)| index));
        }
    }
    // An operation without side effects or traps, assigned to a unique
    // temporary, can also be speculated on a path that skips it. Keep loads,
    // divisions and floating arithmetic subject to the header dominance rule
    // above. Each hoisted value occupies a register throughout the loop, so
    // stay within what a small loop can afford.
    for target in &loops {
        let mut size = 0;
        let mut has_calls = false;
        target.blocks.for_each(|id| {
            let body = &cfg.blocks[id as usize].instructions;
            size += body.len();
            has_calls |= body
                .iter()
                .any(|i| matches!(i, TackyInstr::FunCall { .. } | TackyInstr::InlineAsm(_)));
        });
        let mut budget = match (size, has_calls) {
            (0..=MAX_SPECULATIVE_LOOP, false) => 10,
            (0..=MAX_SPECULATIVE_LOOP, true) => 3,
            _ => 0,
        };
        let mut speculated = Vec::new();
        target.blocks.for_each(|id| {
            let id = id as usize;
            if id == target.header {
                return;
            }
            cfg.blocks[id].instructions.retain(|instr| {
                let Some(dst) = licm.invariant_dst(instr, target) else {
                    return true;
                };
                let product = matches!(
                    instr,
                    TackyInstr::Binary {
                        op: TackyBinaryOp::Mul,
                        ..
                    }
                ) && types.get(dst) == Some(&CType::UInt);
                let unique = licm
                    .def_sites
                    .get(dst)
                    .is_some_and(|sites| sites.len() == 1);
                if !unique || !(product || budget > 0 && is_speculative(instr, types)) {
                    return true;
                }
                if !product {
                    budget -= 1;
                }
                speculated.push(instr.clone());
                licm.def_sites
                    .insert(dst.to_string(), vec![target.preheader]);
                false
            });
        });
        if !speculated.is_empty() {
            let pre = &mut cfg.blocks[target.preheader].instructions;
            let end = pre.len() - usize::from(matches!(pre.last(), Some(TackyInstr::Jump(_))));
            pre.splice(end..end, speculated);
            changed = true;
        }
    }
    // Run after hoisting so the new recurrence is never mistaken for an
    // invariant. Skip overlapping loops whose definition sites would change.
    let mut visits = vec![0usize; cfg.blocks.len()];
    for target in &loops {
        target.blocks.for_each(|id| visits[id as usize] += 1);
    }
    changed |= sums::balance(cfg, &visits, &licm);
    for target in &loops {
        let mut overlaps = false;
        target
            .blocks
            .for_each(|id| overlaps |= visits[id as usize] > 1);
        if !overlaps {
            changed |= reduce_products(cfg, target, &licm);
        }
    }
    changed
}

// Keep an unsigned scaled induction variable in sync with its base. Restrict
// this to a single latch, a known initial value and one update per trip.
// Unsigned arithmetic wraps identically for multiplication and repeated add.
fn reduce_products(cfg: &mut Cfg, target: &Loop, licm: &Licm<'_>) -> bool {
    use TackyBinaryOp::{Add, Mul};
    use TackyInstr::{Binary, Copy};
    use TackyVal::{Constant, Var};
    let header = &cfg.blocks[target.header];
    let mut tails = header.predecessors.iter().filter_map(|p| match p {
        NodeId::Block(id) if target.contains(*id) => Some(*id),
        _ => None,
    });
    let Some(tail) = tails.next() else {
        return false;
    };
    if tails.next().is_some() || cfg.blocks[tail].successors != [NodeId::Block(target.header)] {
        return false;
    }
    let mut steps = HashMap::new();
    for pair in cfg.blocks[tail].instructions.windows(2) {
        if let [Binary {
            op: Add,
            left: Var(base),
            right: Constant(step),
            dst: Var(tmp),
        }, Copy {
            src: Var(src),
            dst: Var(dst),
        }] = pair
        {
            if src == tmp
                && base == dst
                && !licm.may_change_unseen(base)
                && licm.types.get(base) == Some(&CType::UInt)
                && licm.types.get(tmp) == Some(&CType::UInt)
                && licm.defs_in_loop(base, target) == 1
            {
                steps.insert(base.clone(), *step as u32);
            }
        }
    }
    if steps.is_empty() {
        return false;
    }
    let mut initial = HashMap::new();
    for instr in &cfg.blocks[target.preheader].instructions {
        for_each_instr_defined_var(instr, |name| {
            initial.remove(name);
        });
        if let Copy {
            src: Constant(k),
            dst: Var(name),
        } = instr
        {
            if steps.contains_key(name) {
                initial.insert(name.clone(), *k as u32);
            }
        }
    }
    let mut updates = Vec::new();
    let mut init = Vec::new();
    target.blocks.for_each(|id| {
        let id = id as usize;
        if id == tail {
            return;
        }
        cfg.blocks[id].instructions.retain(|instr| {
            let Binary {
                op: Mul,
                left: Var(base),
                right: Constant(factor),
                dst: Var(name),
            } = instr
            else {
                return true;
            };
            let Some(start) = initial.get(base) else {
                return true;
            };
            let scale = *factor as u32;
            if !is_licm_temporary(name)
                || licm.may_change_unseen(name)
                || licm.types.get(name) != Some(&CType::UInt)
                || licm
                    .def_sites
                    .get(name)
                    .is_none_or(|sites| sites.len() != 1)
                || scale.is_power_of_two()
                || scale == 0
            {
                return true;
            }
            init.push(Copy {
                src: Constant(start.wrapping_mul(scale).into()),
                dst: Var(name.clone()),
            });
            updates.push(Binary {
                op: Add,
                left: Var(name.clone()),
                right: Constant(steps[base].wrapping_mul(scale).into()),
                dst: Var(name.clone()),
            });
            false
        });
    });
    if updates.is_empty() {
        return false;
    }
    for (id, items) in [(target.preheader, init), (tail, updates)] {
        let body = &mut cfg.blocks[id].instructions;
        let end = body.len() - usize::from(matches!(body.last(), Some(TackyInstr::Jump(_))));
        body.splice(end..end, items);
    }
    true
}

/// A natural loop that invariant code can be moved out of.
struct Loop {
    header: usize,
    /// The only way into the loop; ends by falling or jumping into the header.
    preheader: usize,
    blocks: BitSet,
    /// None means an unknown write, synchronization or control barrier.
    writes: Option<Vec<Access>>,
}

impl Loop {
    fn contains(&self, block: usize) -> bool {
        self.blocks.contains(block as u32)
    }
}

/// Hoistable loops from smallest to largest.
fn find_loops(
    cfg: &Cfg,
    origins: &PointsTo<'_>,
    aliased: &HashSet<String>,
    statics: &HashSet<String>,
) -> Vec<Loop> {
    let dominators = Dominators::new(cfg);
    let mut loops = Vec::new();
    for block in &cfg.blocks {
        for successor in &block.successors {
            let NodeId::Block(header) = *successor else {
                continue;
            };
            if dominators.dominates(header, block.id) {
                let blocks = natural_loop_blocks(cfg, header, block.id);
                loops.push((header, blocks.len(), blocks));
            }
        }
    }
    loops.sort_unstable_by_key(|&(_, len, _)| len);

    let hoistable = loops.into_iter().filter_map(|(header, _, blocks)| {
        let preheader = loop_preheader(cfg, header, &blocks)?;
        // Hoisting executes an instruction once before the loop, so the
        // instruction must have executed on every path through the loop
        // originally.  Without this dominance check, an invariant load or
        // conversion in a conditional loop block could be evaluated on
        // iterations that never reached that block.  Only the header can
        // dominate the whole loop, so it is the only block hoisted from.
        let mut header_dominates = true;
        let mut writes = Some(Vec::new());
        blocks.for_each(|id| {
            let id = id as usize;
            header_dominates &= dominators.dominates(header, id);
            if let Some(regions) = &mut writes {
                for instr in &cfg.blocks[id].instructions {
                    if is_memory_write(instr) {
                        if regions.len() < 64 {
                            if let Some(range) = origins.write(instr) {
                                regions.push(range);
                                continue;
                            }
                        }
                        writes = None;
                        break;
                    }
                    // Explicit assignments to escaped variables (including
                    // globals) can be visible through any unknown pointer.
                    let mut escapes = false;
                    for_each_instr_defined_var(instr, |name| {
                        escapes |= aliased.contains(name) || statics.contains(name);
                    });
                    if escapes {
                        writes = None;
                        break;
                    }
                }
            }
        });
        header_dominates.then_some(Loop {
            header,
            preheader,
            blocks,
            writes,
        })
    });
    hoistable.collect()
}

/// By variable: the block of every instruction defining it.
fn collect_def_sites(cfg: &Cfg) -> HashMap<String, Vec<usize>> {
    let mut sites: HashMap<String, Vec<usize>> = HashMap::new();
    for block in &cfg.blocks {
        for instr in &block.instructions {
            for_each_instr_defined_var(instr, |name| match sites.get_mut(name) {
                Some(blocks) => blocks.push(block.id),
                None => {
                    sites.insert(name.to_string(), vec![block.id]);
                }
            });
        }
    }
    sites
}

struct Licm<'a> {
    origins: PointsTo<'a>,
    def_sites: HashMap<String, Vec<usize>>,
    types: &'a indexmap::IndexMap<String, CType>,
    aliased_vars: &'a HashSet<String>,
    static_vars: &'a HashSet<String>,
}

impl Licm<'_> {
    /// Moves the invariant instructions of `target`'s header to its preheader.
    fn hoist_from(&mut self, target: &Loop, cfg: &mut Cfg) -> bool {
        let header = std::mem::take(&mut cfg.blocks[target.header].instructions);
        let mut kept = Vec::with_capacity(header.len());
        let mut hoisted = Vec::new();
        for instr in header {
            match self.invariant_dst(&instr, target) {
                Some(dst) => {
                    // The definition leaves the loop with the instruction, so
                    // later instructions using it can follow.
                    if let Some(sites) = self.def_sites.get_mut(dst) {
                        for site in sites.iter_mut().filter(|site| **site == target.header) {
                            *site = target.preheader;
                        }
                    }
                    hoisted.push(instr);
                }
                None => kept.push(instr),
            }
        }
        cfg.blocks[target.header].instructions = kept;
        if hoisted.is_empty() {
            return false;
        }

        let preheader = &mut cfg.blocks[target.preheader].instructions;
        let end = match preheader.last() {
            Some(TackyInstr::Jump(_)) => preheader.len() - 1,
            _ => preheader.len(),
        };
        preheader.splice(end..end, hoisted);
        true
    }

    fn defs_in_loop(&self, name: &str, target: &Loop) -> usize {
        self.def_sites.get(name).map_or(0, |sites| {
            sites.iter().filter(|&&site| target.contains(site)).count()
        })
    }

    fn may_change_unseen(&self, name: &str) -> bool {
        self.aliased_vars.contains(name) || self.static_vars.contains(name)
    }

    fn stable_read(&self, instr: &TackyInstr, dst: &str, target: &Loop) -> bool {
        if !matches!(
            instr,
            TackyInstr::Load { .. } | TackyInstr::CopyFromOffset { .. }
        ) {
            return true;
        }
        let Some(writes) = &target.writes else {
            return false;
        };
        if writes.is_empty() {
            return true;
        }
        let Some(&ty) = self.types.get(dst) else {
            return false;
        };
        let range = match instr {
            TackyInstr::Load {
                src_ptr: TackyVal::Var(p),
                ..
            } => self.origins.indirect(p, ty),
            TackyInstr::CopyFromOffset {
                src_name, offset, ..
            } => Access::object(src_name, *offset, ty),
            _ => None,
        };
        range.is_some_and(|read| {
            writes
                .iter()
                .all(|w| !read.may_overlap(w, self.static_vars))
        })
    }

    /// The temporary `instr` defines, if it computes the same value on every
    /// iteration of `target`.
    fn invariant_dst<'i>(&self, instr: &'i TackyInstr, target: &Loop) -> Option<&'i str> {
        if !is_pure_licm_instr(instr) {
            return None;
        }
        let dst = licm_candidate_dst(instr).filter(|dst| is_licm_temporary(dst))?;
        if self.may_change_unseen(dst)
            || matches!(
                self.types.get(dst),
                Some(CType::Struct | CType::Void | CType::LongDouble)
            )
            || !self.stable_read(instr, dst, target)
            || self.defs_in_loop(dst, target) != 1
        {
            return None;
        }

        // These depend on where a variable lives, not on what it holds.
        let ignores_sources = matches!(
            instr,
            TackyInstr::GetAddress { .. }
                | TackyInstr::LoadLabelAddress(..)
                | TackyInstr::FrameAddress { .. }
        );
        let mut invariant = true;
        if !ignores_sources {
            for_each_instr_source_var(instr, |src| {
                invariant &= !self.may_change_unseen(src) && self.defs_in_loop(src, target) == 0;
            });
        }
        invariant.then_some(dst)
    }
}

/// Dominator tree, built with the Cooper-Harvey-Kennedy iteration.
///
/// Blocks without predecessors are treated as extra entry points. A block that
/// no entry point reaches is vacuously dominated by every block.
struct Dominators {
    /// Preorder interval of each block in the tree; None if unreachable.
    intervals: Vec<Option<(usize, usize)>>,
}

impl Dominators {
    fn new(cfg: &Cfg) -> Self {
        let block_count = cfg.blocks.len();
        // A virtual root leads to every entry point.
        let root = block_count;
        let block_of = |node: &NodeId| match *node {
            NodeId::Block(id) => Some(id),
            NodeId::Entry | NodeId::Exit => None,
        };
        let is_entry = |id: usize| {
            id == 0
                || !cfg.blocks[id]
                    .predecessors
                    .iter()
                    .any(|p| block_of(p).is_some())
        };

        let successors: Vec<Vec<usize>> = cfg
            .blocks
            .iter()
            .map(|block| block.successors.iter().filter_map(block_of).collect())
            .chain([(0..block_count).filter(|&id| is_entry(id)).collect()])
            .collect();
        let mut postorder = Vec::with_capacity(block_count + 1);
        let mut position = vec![None; block_count + 1];
        walk_tree(
            root,
            &successors,
            |_| {},
            |node| {
                position[node] = Some(postorder.len());
                postorder.push(node);
            },
        );

        let mut idom: Vec<Option<usize>> = vec![None; block_count + 1];
        idom[root] = Some(root);
        let intersect = |idom: &[Option<usize>], mut a: usize, mut b: usize| {
            while a != b {
                while position[a] < position[b] {
                    a = idom[a].unwrap_or(root);
                }
                while position[b] < position[a] {
                    b = idom[b].unwrap_or(root);
                }
            }
            a
        };
        let mut changed = true;
        while changed {
            changed = false;
            for &id in postorder.iter().rev().filter(|&&id| id != root) {
                let new_idom = if is_entry(id) {
                    Some(root)
                } else {
                    let preds = cfg.blocks[id].predecessors.iter().filter_map(block_of);
                    preds
                        .filter(|&pred| idom[pred].is_some())
                        .reduce(|a, b| intersect(&idom, a, b))
                };
                if idom[id] != new_idom {
                    idom[id] = new_idom;
                    changed = true;
                }
            }
        }

        let mut children = vec![Vec::new(); block_count + 1];
        for (id, parent) in idom[..block_count].iter().enumerate() {
            if let Some(parent) = parent {
                children[*parent].push(id);
            }
        }
        let clock = std::cell::Cell::new(0);
        let mut entered = vec![0; block_count + 1];
        let mut intervals = vec![None; block_count + 1];
        walk_tree(
            root,
            &children,
            |node| {
                entered[node] = clock.get();
                clock.set(clock.get() + 1);
            },
            |node| intervals[node] = Some((node, clock.get())),
        );
        for interval in intervals.iter_mut().flatten() {
            interval.0 = entered[interval.0];
        }
        Self { intervals }
    }

    fn dominates(&self, a: usize, b: usize) -> bool {
        match (self.intervals[a], self.intervals[b]) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some((a_start, a_end)), Some((b_start, _))) => a_start <= b_start && b_start < a_end,
        }
    }
}

/// Depth-first walk calling `enter` before and `leave` after a node's subtree.
fn walk_tree(
    root: usize,
    children: &[Vec<usize>],
    mut enter: impl FnMut(usize),
    mut leave: impl FnMut(usize),
) {
    let mut visited = vec![false; children.len()];
    visited[root] = true;
    enter(root);
    let mut stack = vec![(root, 0)];
    while let Some((node, next)) = stack.last_mut() {
        if let Some(&child) = children[*node].get(*next) {
            *next += 1;
            if !std::mem::replace(&mut visited[child], true) {
                enter(child);
                stack.push((child, 0));
            }
        } else {
            leave(*node);
            stack.pop();
        }
    }
}

fn natural_loop_blocks(cfg: &Cfg, header: usize, tail: usize) -> BitSet {
    let mut blocks: BitSet = [header as u32, tail as u32].into_iter().collect();
    let mut worklist = vec![tail];
    while let Some(block) = worklist.pop() {
        if block == header {
            continue;
        }
        for pred in &cfg.blocks[block].predecessors {
            if let NodeId::Block(pred) = *pred {
                if blocks.insert(pred as u32) {
                    worklist.push(pred);
                }
            }
        }
    }
    blocks
}

fn loop_preheader(cfg: &Cfg, header: usize, loop_blocks: &BitSet) -> Option<usize> {
    let mut outside = cfg.blocks[header]
        .predecessors
        .iter()
        .filter(|pred| !matches!(pred, NodeId::Block(id) if loop_blocks.contains(*id as u32)));
    // Function entry reaches a header without passing through any block, so it
    // cannot serve as a preheader; nor can one of several outside blocks.
    let (Some(&NodeId::Block(preheader)), None) = (outside.next(), outside.next()) else {
        return None;
    };
    Some(preheader).filter(|&id| cfg.blocks[id].successors == [NodeId::Block(header)])
}

fn is_licm_temporary(name: &str) -> bool {
    name.starts_with("__rnqcc_tmp.") || name.contains(".__rnqcc_tmp.")
}

fn licm_candidate_dst(instr: &TackyInstr) -> Option<&str> {
    match instr {
        TackyInstr::Copy {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::Unary {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::Binary {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::Truncate {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::SignExtend {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::ZeroExtend {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::DoubleToInt {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::FloatToInt {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::DoubleToUInt {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::FloatToUInt {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::IntToDouble {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::IntToFloat {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::UIntToDouble {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::UIntToFloat {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::FloatToDouble {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::DoubleToFloat {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::GetAddress {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::FrameAddress {
            dst: TackyVal::Var(name),
        }
        | TackyInstr::Load {
            dst: TackyVal::Var(name),
            volatile: false,
            ..
        }
        | TackyInstr::LoadLabelAddress(_, TackyVal::Var(name))
        | TackyInstr::CopyFromOffset {
            dst: TackyVal::Var(name),
            ..
        }
        | TackyInstr::AddPtr {
            dst: TackyVal::Var(name),
            ..
        } => Some(name),
        _ => None,
    }
}

/// Largest loop, in instructions, that computations are speculated out of.
const MAX_SPECULATIVE_LOOP: usize = 120;

/// Integer and address arithmetic that cannot trap or be observed.
fn is_speculative(instr: &TackyInstr, types: &indexmap::IndexMap<String, CType>) -> bool {
    let mut integer = true;
    let mut check = |name: &str| {
        integer &= types
            .get(name)
            .is_some_and(|ty| !ty.is_floating() && !matches!(ty, CType::Struct | CType::Void));
    };
    match instr {
        TackyInstr::GetAddress { .. } => return true,
        TackyInstr::Binary {
            op: TackyBinaryOp::Div | TackyBinaryOp::Mod,
            ..
        } => {
            return false;
        }
        TackyInstr::Binary { .. }
        | TackyInstr::SignExtend { .. }
        | TackyInstr::ZeroExtend { .. }
        | TackyInstr::Truncate { .. }
        | TackyInstr::AddPtr { .. } => {}
        _ => return false,
    }
    for_each_instr_source_var(instr, &mut check);
    for_each_instr_defined_var(instr, &mut check);
    integer
}

fn is_pure_licm_instr(instr: &TackyInstr) -> bool {
    match instr {
        TackyInstr::Copy { .. }
        | TackyInstr::Unary { .. }
        | TackyInstr::Truncate { .. }
        | TackyInstr::SignExtend { .. }
        | TackyInstr::ZeroExtend { .. }
        | TackyInstr::IntToDouble { .. }
        | TackyInstr::IntToFloat { .. }
        | TackyInstr::UIntToDouble { .. }
        | TackyInstr::UIntToFloat { .. }
        | TackyInstr::FloatToDouble { .. }
        | TackyInstr::DoubleToFloat { .. }
        | TackyInstr::GetAddress { .. }
        | TackyInstr::LoadLabelAddress(..)
        | TackyInstr::FrameAddress { .. }
        | TackyInstr::Load {
            volatile: false, ..
        }
        | TackyInstr::CopyFromOffset { .. }
        | TackyInstr::Vector(_)
        | TackyInstr::AddPtr { .. } => true,
        TackyInstr::Binary { op, .. } => !matches!(op, TackyBinaryOp::Div | TackyBinaryOp::Mod),
        _ => false,
    }
}

fn is_memory_write(instr: &TackyInstr) -> bool {
    matches!(
        instr,
        TackyInstr::FunCall { .. }
            | TackyInstr::InlineAsm(_)
            | TackyInstr::Store { .. }
            | TackyInstr::Load { volatile: true, .. }
            | TackyInstr::CopyToOffset { .. }
            | TackyInstr::CopyStruct { .. }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn jump_if(target: &str) -> TackyInstr {
        TackyInstr::JumpIfZero(TackyVal::Var("c".to_string()), target.to_string())
    }

    fn label(name: &str) -> TackyInstr {
        TackyInstr::Label(name.to_string())
    }

    /// Dominator sets by definition: `a` dominates `b` if removing `a` cuts
    /// `b` off from every entry point.
    fn dominates_by_reachability(cfg: &Cfg, a: usize, b: usize) -> bool {
        let entries = cfg.blocks.iter().filter(|block| {
            block.id == 0
                || !block
                    .predecessors
                    .iter()
                    .any(|p| matches!(p, NodeId::Block(_)))
        });
        let mut stack: Vec<usize> = entries.map(|b| b.id).filter(|&id| id != a).collect();
        let mut seen: HashSet<usize> = stack.iter().copied().collect();
        while let Some(id) = stack.pop() {
            for successor in &cfg.blocks[id].successors {
                if let NodeId::Block(next) = *successor {
                    if next != a && seen.insert(next) {
                        stack.push(next);
                    }
                }
            }
        }
        !seen.contains(&b)
    }

    #[test]
    fn dominators_match_their_definition() {
        let programs = [
            // Nested loops with an early exit and a diamond.
            vec![
                label("outer"),
                jump_if("exit"),
                label("inner"),
                jump_if("else"),
                TackyInstr::Jump("join".to_string()),
                label("else"),
                jump_if("exit"),
                label("join"),
                jump_if("inner"),
                TackyInstr::Jump("outer".to_string()),
                label("exit"),
                TackyInstr::Return(TackyVal::Constant(0)),
            ],
            // Two-entry (irreducible) cycle plus an unreachable cycle.
            vec![
                jump_if("b"),
                label("a"),
                jump_if("b"),
                TackyInstr::Return(TackyVal::Constant(0)),
                label("b"),
                jump_if("a"),
                TackyInstr::Return(TackyVal::Constant(1)),
                label("dead"),
                TackyInstr::Jump("dead".to_string()),
            ],
        ];
        for program in programs {
            let cfg = Cfg::build(program);
            let dominators = Dominators::new(&cfg);
            for a in 0..cfg.blocks.len() {
                for b in 0..cfg.blocks.len() {
                    assert_eq!(
                        dominators.dominates(a, b),
                        dominates_by_reachability(&cfg, a, b),
                        "does {a} dominate {b}?"
                    );
                }
            }
        }
    }
}
