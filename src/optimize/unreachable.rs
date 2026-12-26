use crate::types::TackyInstr;
use std::collections::{HashMap, HashSet, VecDeque};

pub(super) fn unreachable_code_elimination(
    instructions: Vec<TackyInstr>,
    external_labels: &HashSet<String>,
) -> (Vec<TackyInstr>, bool) {
    let mut result = instructions;
    let mut changed = false;
    loop {
        let (next, did_change) = unreachable_code_pass(result, external_labels);
        result = next;
        if !did_change {
            break;
        }
        changed = true;
    }
    (result, changed)
}

fn unreachable_code_pass(
    instructions: Vec<TackyInstr>,
    external_labels: &HashSet<String>,
) -> (Vec<TackyInstr>, bool) {
    let mut addressed = external_labels.clone();
    for instr in &instructions {
        if let TackyInstr::LoadLabelAddress(label, _) = instr {
            addressed.insert(label.clone());
        }
    }
    let (threaded, threaded_changed) = thread_jump_chains(instructions);
    let cfg = crate::cfg::Cfg::build(threaded);
    let mut reachable_blocks = HashSet::with_capacity(cfg.blocks.len());
    let mut worklist = VecDeque::with_capacity(cfg.blocks.len());
    if !cfg.blocks.is_empty() {
        reachable_blocks.insert(0usize);
        worklist.push_back(0usize);
    }
    for block in &cfg.blocks {
        if matches!(block.instructions.first(), Some(TackyInstr::Label(label)) if addressed.contains(label))
            && reachable_blocks.insert(block.id)
        {
            worklist.push_back(block.id);
        }
    }
    while let Some(block_id) = worklist.pop_front() {
        for successor in &cfg.blocks[block_id].successors {
            let crate::cfg::NodeId::Block(successor_id) = successor else {
                continue;
            };
            if reachable_blocks.insert(*successor_id) {
                worklist.push_back(*successor_id);
            }
        }
    }

    let total_instructions: usize = cfg
        .blocks
        .iter()
        .map(|block| block.instructions.len())
        .sum();
    let mut result = Vec::with_capacity(total_instructions);
    let mut changed = false;
    for block in cfg.blocks {
        if !reachable_blocks.contains(&block.id) {
            changed = true;
            continue;
        }
        for instr in block.instructions {
            if !matches!(instr, TackyInstr::Nop) {
                result.push(instr);
            } else {
                changed = true;
            }
        }
    }

    // Fallthrough-only labels needlessly break constant propagation, e.g.
    // the loop header in a do { ... } while (0) assertion macro.
    if !result.iter().any(|i| {
        matches!(
            i,
            TackyInstr::JumpIndirect(_) | TackyInstr::BuiltinSetjmp { .. }
        )
    }) {
        for instr in &result {
            if let TackyInstr::Jump(label)
            | TackyInstr::JumpIfZero(_, label)
            | TackyInstr::JumpIfNotZero(_, label)
            | TackyInstr::NonlocalJump(label) = instr
            {
                addressed.insert(label.clone());
            }
        }
        let before = result.len();
        result.retain(|i| !matches!(i, TackyInstr::Label(label) if !addressed.contains(label)));
        changed |= result.len() != before;
    }
    let (cleaned, cleaned_changed) = remove_redundant_fallthrough_jumps(result);
    (cleaned, changed || cleaned_changed || threaded_changed)
}

fn remove_redundant_fallthrough_jumps(instructions: Vec<TackyInstr>) -> (Vec<TackyInstr>, bool) {
    let mut cleaned = Vec::with_capacity(instructions.len());
    let mut changed = false;
    let mut iter = instructions.into_iter().peekable();
    while let Some(instr) = iter.next() {
        if jump_target(&instr).is_some_and(
            |target| matches!(iter.peek(), Some(TackyInstr::Label(label)) if label == target),
        ) {
            changed = true;
            continue;
        }
        cleaned.push(instr);
    }
    (cleaned, changed)
}

fn thread_jump_chains(instructions: Vec<TackyInstr>) -> (Vec<TackyInstr>, bool) {
    let resolved_targets = resolved_jump_targets(&instructions);
    let mut threaded = Vec::with_capacity(instructions.len());
    let mut changed = false;

    for mut instr in instructions {
        match &mut instr {
            TackyInstr::Jump(target)
            | TackyInstr::NonlocalJump(target)
            | TackyInstr::JumpIfZero(_, target)
            | TackyInstr::JumpIfNotZero(_, target) => {
                if let Some(resolved) = resolved_targets.get(target.as_str()) {
                    if resolved != target {
                        *target = resolved.clone();
                        changed = true;
                    }
                }
            }
            _ => {}
        }
        threaded.push(instr);
    }

    (threaded, changed)
}

fn resolved_jump_targets(instructions: &[TackyInstr]) -> HashMap<String, String> {
    // Record the first non-label instruction after each label in one reverse
    // pass.  Long runs of case labels otherwise cause quadratic rescanning.
    let mut next_instruction: Option<&TackyInstr> = None;
    let mut jumps: HashMap<&str, Option<&str>> = HashMap::new();
    for instr in instructions.iter().rev() {
        if let TackyInstr::Label(label) = instr {
            let target = match next_instruction {
                Some(TackyInstr::Jump(target)) => Some(target.as_str()),
                _ => None,
            };
            // Reverse traversal overwrites duplicate labels with the first
            // occurrence, matching the previous lookup behavior.
            jumps.insert(label.as_str(), target);
        } else {
            next_instruction = Some(instr);
        }
    }

    let mut memo: HashMap<&str, Option<&str>> = HashMap::with_capacity(jumps.len());
    for &label in jumps.keys() {
        if memo.contains_key(label) {
            continue;
        }
        let mut path = Vec::new();
        let mut visited = HashSet::new();
        let mut current = label;
        let target = loop {
            if let Some(&cached) = memo.get(current) {
                break cached;
            }
            if !visited.insert(current) {
                break None;
            }
            path.push(current);
            match jumps.get(current) {
                Some(Some(next)) => current = next,
                Some(None) => break Some(current),
                None => break None,
            }
        };
        for name in path {
            memo.insert(name, target);
        }
    }
    memo.into_iter()
        .filter_map(|(label, target)| target.map(|target| (label.to_string(), target.to_string())))
        .collect()
}

fn jump_target(instr: &TackyInstr) -> Option<&str> {
    match instr {
        TackyInstr::Jump(target)
        | TackyInstr::JumpIfZero(_, target)
        | TackyInstr::JumpIfNotZero(_, target) => Some(target.as_str()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jump_threading_handles_many_consecutive_labels() {
        let mut instructions = vec![TackyInstr::Jump("case.0".to_string())];
        for index in 0..10_000 {
            instructions.push(TackyInstr::Label(format!("case.{index}")));
        }
        instructions.push(TackyInstr::Jump("done".to_string()));
        instructions.push(TackyInstr::Label("done".to_string()));
        instructions.push(TackyInstr::Return(crate::types::TackyVal::Constant(42)));

        let (optimized, changed) = thread_jump_chains(instructions);
        assert!(changed);
        assert!(matches!(&optimized[0], TackyInstr::Jump(label) if label == "done"));
    }

    #[test]
    fn jump_threading_terminates_on_cyclic_label_chain() {
        let instructions = vec![
            TackyInstr::Label("first".to_string()),
            TackyInstr::Jump("second".to_string()),
            TackyInstr::Label("second".to_string()),
            TackyInstr::Jump("first".to_string()),
        ];

        let (optimized, changed) = thread_jump_chains(instructions.clone());

        assert!(!changed);
        assert_eq!(optimized, instructions);
    }
}
