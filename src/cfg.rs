use crate::types::*;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

mod copy_prop;
mod dead_store;
pub(crate) mod uninitialized;

pub use copy_prop::copy_propagation;
pub use dead_store::dead_store_elimination;

// ============================================================
// Control-Flow Graph
// ============================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeId {
    Entry,
    Exit,
    Block(usize),
}

#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub id: usize,
    pub instructions: Vec<TackyInstr>,
    pub successors: Vec<NodeId>,
    pub predecessors: Vec<NodeId>,
}

#[derive(Debug)]
pub struct Cfg {
    pub blocks: Vec<BasicBlock>,
}

impl Cfg {
    #[must_use]
    pub fn build(instructions: Vec<TackyInstr>) -> Self {
        Self::build_with_preheader(instructions, false)
    }

    /// Give a loop at the start of the function a place for invariants.
    /// Only the entry edge passes through the new block. All back edges
    /// still target the original label and cannot re-execute its preheader.
    pub(crate) fn build_with_preheader(instructions: Vec<TackyInstr>, split_entry: bool) -> Self {
        let mut partitioned = partition_into_basic_blocks(instructions);
        if split_entry
            && matches!(
                partitioned.first().and_then(|b| b.first()),
                Some(TackyInstr::Label(_))
            )
        {
            partitioned.insert(0, Vec::new());
        }
        let mut blocks: Vec<BasicBlock> = partitioned
            .into_iter()
            .enumerate()
            .map(|(i, instrs)| BasicBlock {
                id: i,
                instructions: instrs,
                successors: Vec::new(),
                predecessors: Vec::new(),
            })
            .collect();

        // Build label → block_id map
        let mut label_to_block: HashMap<String, usize> = HashMap::new();
        for block in &blocks {
            if let Some(TackyInstr::Label(label)) = block.instructions.first() {
                label_to_block.insert(label.clone(), block.id);
            }
        }

        // Add edges
        let num_blocks = blocks.len();

        if num_blocks > 0 {
            blocks[0].predecessors.push(NodeId::Entry);
        }

        for i in 0..num_blocks {
            let last = blocks[i].instructions.last();
            let next_id = if i + 1 < num_blocks {
                NodeId::Block(i + 1)
            } else {
                NodeId::Exit
            };

            match last {
                Some(instr) if exits_cfg(instr) => {
                    blocks[i].successors.push(NodeId::Exit);
                }
                Some(TackyInstr::Jump(target)) => {
                    if let Some(&target_id) = label_to_block.get(target) {
                        blocks[i].successors.push(NodeId::Block(target_id));
                        blocks[target_id].predecessors.push(NodeId::Block(i));
                    }
                }
                Some(TackyInstr::JumpIndirect(_)) => {
                    // Indirect gotos are formed from GNU label addresses, so
                    // only blocks beginning with a label can be targets.
                    // Avoiding edges to ordinary blocks keeps dataflow facts
                    // from being needlessly weakened across the function.
                    for &target_id in label_to_block.values() {
                        blocks[i].successors.push(NodeId::Block(target_id));
                        blocks[target_id].predecessors.push(NodeId::Block(i));
                    }
                }
                Some(TackyInstr::JumpIfZero(_, target))
                | Some(TackyInstr::JumpIfNotZero(_, target)) => {
                    if let Some(&target_id) = label_to_block.get(target) {
                        blocks[i].successors.push(NodeId::Block(target_id));
                        blocks[target_id].predecessors.push(NodeId::Block(i));
                    }
                    // Fall-through to next block
                    if !blocks[i].successors.contains(&next_id) {
                        blocks[i].successors.push(next_id);
                        if let NodeId::Block(j) = next_id {
                            blocks[j].predecessors.push(NodeId::Block(i));
                        }
                    }
                }
                _ => {
                    // Fall-through
                    blocks[i].successors.push(next_id);
                    if let NodeId::Block(j) = next_id {
                        blocks[j].predecessors.push(NodeId::Block(i));
                    }
                }
            }
        }

        Cfg { blocks }
    }

    pub fn to_instructions(&self) -> Vec<TackyInstr> {
        let total_len: usize = self
            .blocks
            .iter()
            .map(|block| block.instructions.len())
            .sum();
        let mut instructions = Vec::with_capacity(total_len);
        for block in &self.blocks {
            instructions.extend(block.instructions.iter().cloned());
        }
        instructions
    }

    pub fn into_instructions(self) -> Vec<TackyInstr> {
        let total_len: usize = self
            .blocks
            .iter()
            .map(|block| block.instructions.len())
            .sum();
        let mut instructions = Vec::with_capacity(total_len);
        for block in self.blocks {
            instructions.extend(block.instructions);
        }
        instructions
    }
}

fn partition_into_basic_blocks(instructions: Vec<TackyInstr>) -> Vec<Vec<TackyInstr>> {
    let mut blocks = Vec::new();
    let mut current = Vec::new();

    for instr in instructions {
        match instr {
            TackyInstr::Label(_) => {
                if !current.is_empty() {
                    blocks.push(current);
                    current = Vec::new();
                }
                current.push(instr);
            }
            instr if ends_basic_block(&instr) => {
                current.push(instr);
                blocks.push(current);
                current = Vec::new();
            }
            _ => {
                current.push(instr);
            }
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks
}

fn ends_basic_block(instr: &TackyInstr) -> bool {
    matches!(
        instr,
        TackyInstr::Jump(_)
            | TackyInstr::NonlocalJump(_)
            | TackyInstr::BuiltinLongjmp { .. }
            | TackyInstr::JumpIndirect(_)
            | TackyInstr::JumpIfZero(_, _)
            | TackyInstr::JumpIfNotZero(_, _)
            | TackyInstr::Return(_)
            | TackyInstr::Unreachable
    )
}

fn exits_cfg(instr: &TackyInstr) -> bool {
    matches!(
        instr,
        TackyInstr::Return(_)
            | TackyInstr::NonlocalJump(_)
            | TackyInstr::BuiltinLongjmp { .. }
            | TackyInstr::Unreachable
    )
}

// ============================================================
// Address-Taken Analysis
// ============================================================

pub fn find_aliased_vars(
    instructions: &[TackyInstr],
    static_vars: &HashSet<String>,
) -> HashSet<String> {
    let mut aliased = static_vars.clone();
    for instr in instructions {
        if let TackyInstr::GetAddress {
            src: TackyVal::Var(name),
            ..
        } = instr
        {
            aliased.insert(name.clone());
        }
    }
    aliased
}
// ============================================================
// Shared Dataflow Helpers
// ============================================================

/// FIFO worklist of block ids that never holds the same block twice.
struct Worklist {
    queue: VecDeque<usize>,
    queued: Vec<bool>,
}

impl Worklist {
    fn new(blocks: impl Iterator<Item = usize>) -> Self {
        let queue: VecDeque<usize> = blocks.collect();
        let queued = vec![true; queue.len()];
        Self { queue, queued }
    }

    fn pop(&mut self) -> Option<usize> {
        let block = self.queue.pop_front()?;
        self.queued[block] = false;
        Some(block)
    }

    fn push(&mut self, node: &NodeId) {
        if let NodeId::Block(block) = *node {
            if !std::mem::replace(&mut self.queued[block], true) {
                self.queue.push_back(block);
            }
        }
    }
}

/// Dense ids for the variable names appearing in one function.
#[derive(Default)]
struct VarInterner {
    ids: HashMap<Rc<str>, u32>,
    names: Vec<Rc<str>>,
}

impl VarInterner {
    fn intern(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = self.names.len() as u32;
        let name: Rc<str> = Rc::from(name);
        self.names.push(Rc::clone(&name));
        self.ids.insert(name, id);
        id
    }

    fn get(&self, name: &str) -> Option<u32> {
        self.ids.get(name).copied()
    }

    fn name(&self, id: u32) -> &str {
        &self.names[id as usize]
    }

    fn len(&self) -> usize {
        self.names.len()
    }
}

/// The variable an instruction defines, if any. Partial aggregate writes count.
fn get_instr_dst(instr: &TackyInstr) -> Option<&str> {
    match instr {
        TackyInstr::Vector(vector) => match &vector.dst {
            TackyVal::Var(name) => Some(name),
            _ => None,
        },
        TackyInstr::Copy {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::Binary {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::Unary {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::Truncate {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::SignExtend {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::ZeroExtend {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::DoubleToInt {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::FloatToInt {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::DoubleToUInt {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::FloatToUInt {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::IntToDouble {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::IntToFloat {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::UIntToDouble {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::UIntToFloat {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::FloatToDouble {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::DoubleToFloat {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::Load {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::GetAddress {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::CopyFromOffset {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::AddPtr {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::FunCall {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::VaStart {
            dst: TackyVal::Var(n),
        }
        | TackyInstr::FrameAddress {
            dst: TackyVal::Var(n),
        }
        | TackyInstr::BuiltinSetjmp {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::LoadLabelAddress(_, TackyVal::Var(n))
        | TackyInstr::AtomicFetch {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::AtomicExchange {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::AtomicCompareExchange {
            dst: TackyVal::Var(n),
            ..
        }
        | TackyInstr::AtomicCompareSwap {
            dst: TackyVal::Var(n),
            ..
        } => Some(n),
        TackyInstr::CopyToOffset { dst_name, .. } | TackyInstr::CopyStruct { dst_name, .. } => {
            Some(dst_name)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests;
