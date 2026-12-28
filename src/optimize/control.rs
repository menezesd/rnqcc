//! Control-flow transformations: self tail calls become loops, branches on
//! known booleans go straight to their destination, and loops test at the end.
use super::instr_utils::{for_each_instr_defined_var, for_each_instr_source_var};
use crate::types::*;
use std::collections::{HashMap, HashSet};

/// Longest loop test, in instructions, worth duplicating at the loop's end.
const MAX_ROTATED_TEST: usize = 8;

fn labels(body: &[TackyInstr]) -> HashMap<String, usize> {
    let mut labels = HashMap::new();
    for (i, instr) in body.iter().enumerate() {
        if let TackyInstr::Label(label) = instr {
            labels.entry(label.clone()).or_insert(i);
        }
    }
    labels
}

/// Control can enter such functions at labels that no jump names.
fn has_hidden_control_flow(body: &[TackyInstr]) -> bool {
    body.iter().any(|instr| {
        matches!(
            instr,
            TackyInstr::JumpIndirect(_)
                | TackyInstr::NonlocalJump(_)
                | TackyInstr::LoadLabelAddress(..)
                | TackyInstr::BuiltinSetjmp { .. }
                | TackyInstr::BuiltinLongjmp { .. }
        ) || matches!(instr, TackyInstr::InlineAsm(asm) if !asm.precise_clobbers)
    })
}

/// Replace calls a function makes to itself in tail position by a jump back
/// to its start. Returns the temporaries added, with their types.
pub(super) fn eliminate_tail_recursion(
    func: &mut TackyFunction,
    types: &indexmap::IndexMap<String, CType>,
    static_vars: &HashSet<String>,
) -> Vec<(String, CType)> {
    let mut temporaries = Vec::new();
    let calls_itself = |instr: &TackyInstr| matches!(instr, TackyInstr::FunCall { name, indirect: false, .. } if *name == func.name);
    if !func.body.iter().any(calls_itself)
        || func.variadic
        || func.hidden_return
        || func.return_type == CType::Struct
        || func.return_hfa.is_some()
        || !func.stack_params.is_empty()
        || !func.memory_param_blocks.is_empty()
        || !func.struct_param_groups.is_empty()
        || !func.hfa_param_groups.is_empty()
        || has_hidden_control_flow(&func.body)
    {
        return temporaries;
    }
    // Every activation has its own locals. That is only observable, as is the
    // stack pointer, once an address is taken.
    let needs_own_frame = func.body.iter().any(|instr| match instr {
        TackyInstr::GetAddress {
            src: TackyVal::Var(name),
            ..
        } => !static_vars.contains(name) && types.contains_key(name),
        TackyInstr::FrameAddress { .. } | TackyInstr::VaStart { .. } => true,
        TackyInstr::FunCall { name, .. } => {
            name.contains("alloca")
                || name.starts_with("__builtin_stack")
                || name.contains("setjmp")
        }
        _ => false,
    });
    if needs_own_frame {
        return temporaries;
    }

    let labels = labels(&func.body);
    let returns_void = func.return_type == CType::Void;
    let returned_unchanged = |call: usize, dst: &TackyVal| {
        let mut value = dst;
        // Whether `value` is the result widened to int. Truncating it to the
        // return type again gives back the same result.
        let mut widened = false;
        let mut at = call + 1;
        for _ in 0..32 {
            match func.body.get(at) {
                Some(TackyInstr::SourceLine(_) | TackyInstr::Label(_) | TackyInstr::Nop) => at += 1,
                Some(TackyInstr::Copy { src, dst }) if src == value => {
                    if !matches!(dst, TackyVal::Var(name) if !static_vars.contains(name)) {
                        return false;
                    }
                    value = dst;
                    at += 1;
                }
                Some(TackyInstr::SignExtend { src, dst } | TackyInstr::ZeroExtend { src, dst })
                    if src == value && !widened =>
                {
                    value = dst;
                    widened = true;
                    at += 1;
                }
                Some(TackyInstr::Truncate {
                    src,
                    dst: dst @ TackyVal::Var(name),
                }) if src == value && widened && types.get(name) == Some(&func.return_type) => {
                    value = dst;
                    widened = false;
                    at += 1;
                }
                Some(TackyInstr::Jump(target)) => match labels.get(target) {
                    Some(&index) => at = index,
                    None => return false,
                },
                Some(TackyInstr::Return(result)) => {
                    return returns_void || (result == value && !widened)
                }
                _ => return false,
            }
        }
        false
    };
    let mut entry = String::from("tail_call.");
    entry.push_str(&func.name);
    if labels.contains_key(&entry) {
        return temporaries;
    }

    let mut replacements = HashMap::new();
    for (index, instr) in func.body.iter().enumerate() {
        let TackyInstr::FunCall { args, dst, .. } = instr else {
            continue;
        };
        let same_type = |(param, arg): (&String, &TackyVal)| match arg {
            TackyVal::Var(arg) => types.get(arg) == types.get(param),
            _ => types.contains_key(param),
        };
        if !calls_itself(instr)
            || args.len() != func.params.len()
            || !func.params.iter().zip(args).all(same_type)
            || !returned_unchanged(index, dst)
        {
            continue;
        }
        // The arguments are assigned simultaneously. Order the copies so that
        // none reads an overwritten parameter, breaking cycles by a temporary.
        let mut pending: Vec<(TackyVal, &String)> = args
            .iter()
            .cloned()
            .zip(&func.params)
            .filter(|(arg, param)| !matches!(arg, TackyVal::Var(arg) if arg == *param))
            .collect();
        let mut copies = Vec::new();
        while !pending.is_empty() {
            let is_read = |name: &String| {
                pending
                    .iter()
                    .any(|(arg, _)| matches!(arg, TackyVal::Var(arg) if arg == name))
            };
            if let Some(ready) = pending.iter().position(|(_, param)| !is_read(param)) {
                let (arg, param) = pending.swap_remove(ready);
                copies.push(TackyInstr::Copy {
                    src: arg,
                    dst: TackyVal::Var(param.clone()),
                });
            } else {
                let saved = pending[0].1.clone();
                let temporary = format!("__rnqcc_tmp.tail.{}.{}", func.name, temporaries.len());
                temporaries.push((temporary.clone(), types[&saved]));
                let temporary = TackyVal::Var(temporary);
                copies.push(TackyInstr::Copy {
                    src: TackyVal::Var(saved.clone()),
                    dst: temporary.clone(),
                });
                for (arg, _) in &mut pending {
                    if matches!(arg, TackyVal::Var(arg) if *arg == saved) {
                        *arg = temporary.clone();
                    }
                }
            }
        }
        copies.push(TackyInstr::Jump(entry.clone()));
        replacements.insert(index, copies);
    }
    if replacements.is_empty() {
        return temporaries;
    }
    let body = std::mem::take(&mut func.body);
    func.body.push(TackyInstr::Label(entry));
    for (index, instr) in body.into_iter().enumerate() {
        match replacements.remove(&index) {
            Some(copies) => func.body.extend(copies),
            None => func.body.push(instr),
        }
    }
    temporaries
}

/// Branch on `x` rather than on a temporary holding `!x`.
pub(super) fn invert_negated_branches(
    func: &mut TackyFunction,
    types: &indexmap::IndexMap<String, CType>,
) -> bool {
    let mut changed = false;
    for index in 1..func.body.len() {
        let [negation, branch] = &func.body[index - 1..=index] else {
            continue;
        };
        let TackyInstr::Unary {
            op: TackyUnaryOp::LogicalNot,
            src: TackyVal::Var(source),
            dst,
        } = negation
        else {
            continue;
        };
        if types.get(source).is_none_or(|ty| {
            ty.is_floating() || ty.size() > 8 || matches!(ty, CType::Struct | CType::Void)
        }) || matches!(dst, TackyVal::Var(name) if name == source)
        {
            continue;
        }
        let source = TackyVal::Var(source.clone());
        let inverted = match branch {
            TackyInstr::JumpIfZero(condition, label) if condition == dst => {
                TackyInstr::JumpIfNotZero(source, label.clone())
            }
            TackyInstr::JumpIfNotZero(condition, label) if condition == dst => {
                TackyInstr::JumpIfZero(source, label.clone())
            }
            _ => continue,
        };
        func.body[index] = inverted;
        changed = true;
    }
    changed
}

/// Send a block that sets a temporary to a constant directly to where a
/// following test of that temporary leads, as `if (a && b)` produces.
pub(super) fn thread_constant_branches(func: &mut TackyFunction) -> bool {
    let sets_constant = |instr: &TackyInstr| match instr {
        TackyInstr::Copy {
            src: TackyVal::Constant(value),
            dst: TackyVal::Var(name),
        } if name.starts_with("__rnqcc_tmp.") && (0..=1).contains(value) => {
            Some((name.clone(), *value))
        }
        _ => None,
    };
    if !func.body.iter().any(|i| sets_constant(i).is_some()) || has_hidden_control_flow(&func.body)
    {
        return false;
    }
    let mut labels = labels(&func.body);
    // Labels to add before an instruction, and jumps to add or replace.
    let mut new_labels: HashMap<usize, String> = HashMap::new();
    let mut redirects: HashMap<usize, (Vec<TackyInstr>, bool)> = HashMap::new();
    for index in 0..func.body.len() {
        let Some((name, value)) = sets_constant(&func.body[index]) else {
            continue;
        };
        let mut leave = index + 1;
        while matches!(func.body.get(leave), Some(TackyInstr::SourceLine(_))) {
            leave += 1;
        }
        let (mut at, replaces) = match func.body.get(leave) {
            Some(TackyInstr::Jump(target)) => match labels.get(target) {
                Some(&target) => (target, true),
                None => continue,
            },
            Some(TackyInstr::Label(_)) => (leave, false),
            _ => continue,
        };
        let mut known = HashMap::from([(name, value)]);
        let mut carried = Vec::new();
        let mut target: Option<String> = None;
        // The label a fallthrough position can be named after.
        let mut anchor = (String::new(), 0);
        for _ in 0..24 {
            let constant = |value: &TackyVal| match value {
                TackyVal::Constant(value) => Some(*value),
                TackyVal::Var(name) => known.get(name).copied(),
                _ => None,
            };
            let mut assigned = None;
            match func.body.get(at) {
                Some(TackyInstr::SourceLine(_) | TackyInstr::Nop) => at += 1,
                Some(TackyInstr::Label(label)) => {
                    anchor = (label.clone(), at);
                    if target.is_some() {
                        target = Some(label.clone());
                    }
                    at += 1;
                }
                Some(TackyInstr::Jump(label)) if target.is_some() => {
                    let Some(&next) = labels.get(label) else {
                        break;
                    };
                    target = Some(label.clone());
                    at = next;
                }
                Some(
                    branch @ (TackyInstr::JumpIfZero(condition, label)
                    | TackyInstr::JumpIfNotZero(condition, label)),
                ) => {
                    let Some(value) = constant(condition) else {
                        break;
                    };
                    let taken = (value == 0) == matches!(branch, TackyInstr::JumpIfZero(..));
                    let next = if taken {
                        match labels.get(label) {
                            Some(&next) => next,
                            None => break,
                        }
                    } else {
                        at + 1
                    };
                    let label = if taken {
                        label.clone()
                    } else if let Some(TackyInstr::Label(label)) = func.body.get(next) {
                        label.clone()
                    } else if let Some(label) = new_labels.get(&next) {
                        label.clone()
                    } else {
                        let label = format!("{}.not_taken{}", anchor.0, next - anchor.1);
                        if anchor.0.is_empty() || labels.contains_key(&label) {
                            break;
                        }
                        new_labels.insert(next, label.clone());
                        labels.insert(label.clone(), next);
                        label
                    };
                    target = Some(label);
                    at = next;
                }
                // Look through a test of the boolean before the branch. The
                // values it computes may be used later, so carry them along.
                Some(TackyInstr::Unary {
                    op: TackyUnaryOp::LogicalNot,
                    src,
                    dst: TackyVal::Var(dst),
                }) if target.is_none() => {
                    assigned = constant(src).map(|value| (dst, i64::from(value == 0)));
                }
                Some(TackyInstr::Copy {
                    src: src @ TackyVal::Var(_),
                    dst: TackyVal::Var(dst),
                }) if target.is_none() => assigned = constant(src).map(|value| (dst, value)),
                Some(TackyInstr::Binary {
                    op: op @ (TackyBinaryOp::Equal | TackyBinaryOp::NotEqual),
                    left,
                    right,
                    dst: TackyVal::Var(dst),
                }) if target.is_none() => {
                    let boolean = |value: &i64| (0..=1).contains(value);
                    if let (Some(left), Some(right)) = (
                        constant(left).filter(boolean),
                        constant(right).filter(boolean),
                    ) {
                        let equal = left == right;
                        assigned =
                            Some((dst, i64::from(equal == matches!(op, TackyBinaryOp::Equal))));
                    }
                }
                _ => break,
            }
            if let Some((dst, value)) = assigned {
                if !dst.starts_with("__rnqcc_tmp.") {
                    break;
                }
                known.insert(dst.clone(), value);
                carried.push(func.body[at].clone());
                at += 1;
            } else if matches!(
                func.body.get(at),
                Some(
                    TackyInstr::Unary { .. } | TackyInstr::Copy { .. } | TackyInstr::Binary { .. }
                )
            ) {
                break;
            }
        }
        if let Some(target) = target {
            carried.push(TackyInstr::Jump(target));
            redirects.insert(leave, (carried, replaces));
        }
    }
    if redirects.is_empty() {
        return false;
    }
    let body = std::mem::take(&mut func.body);
    for (index, instr) in body.into_iter().enumerate() {
        if let Some(label) = new_labels.remove(&index) {
            func.body.push(TackyInstr::Label(label));
        }
        let keep = match redirects.remove(&index) {
            Some((jump, replaces)) => {
                func.body.extend(jump);
                !replaces
            }
            None => true,
        };
        if keep {
            func.body.push(instr);
        }
    }
    true
}

/// Give simple loops their test at the bottom, saving a jump per iteration.
/// Runs last: earlier passes recognize the source form of a loop.
pub(crate) fn rotate_loops(program: &mut TackyProgram) {
    for item in &mut program.top_level {
        let TackyTopLevel::Function(func) = item else {
            continue;
        };
        if !has_hidden_control_flow(&func.body) {
            rotate_function_loops(func, &mut program.symbol_types);
        }
    }
}

fn rotate_function_loops(func: &mut TackyFunction, types: &mut indexmap::IndexMap<String, CType>) {
    let positions = labels(&func.body);
    let mut back_edges: HashMap<usize, usize> = HashMap::new();
    for (index, instr) in func.body.iter().enumerate() {
        if let TackyInstr::Jump(target) = instr {
            if let Some(&header) = positions.get(target).filter(|&&header| header < index) {
                back_edges.insert(header, index);
            }
        }
    }
    if back_edges.is_empty() {
        return;
    }
    let mut mentions: HashMap<String, usize> = HashMap::new();
    for instr in &func.body {
        for_each_instr_source_var(instr, |v| *mentions.entry(v.to_string()).or_default() += 1);
        for_each_instr_defined_var(instr, |v| *mentions.entry(v.to_string()).or_default() += 1);
    }

    let mut new_labels: HashMap<usize, String> = HashMap::new();
    let mut tests: HashMap<usize, Vec<TackyInstr>> = HashMap::new();
    for (header, jump) in back_edges {
        let TackyInstr::Label(name) = &func.body[header] else {
            continue;
        };
        let test_len = func.body[header + 1..jump]
            .iter()
            .take_while(|instr| is_duplicable(instr))
            .count();
        let branch = header + 1 + test_len;
        let (condition, exit, exits_on_zero) = match &func.body[branch] {
            TackyInstr::JumpIfZero(condition, exit) if branch < jump => (condition, exit, true),
            TackyInstr::JumpIfNotZero(condition, exit) if branch < jump => (condition, exit, false),
            _ => continue,
        };
        let test = &func.body[header + 1..branch];
        let cost = test
            .iter()
            .filter(|instr| !matches!(instr, TackyInstr::SourceLine(_)))
            .count();
        let label = format!("{name}.rotated");
        // The exit has to leave the loop; otherwise this is not its test.
        let leaves = positions
            .get(exit)
            .is_some_and(|&exit| exit > jump || exit < header);
        if cost > MAX_ROTATED_TEST || !leaves || positions.contains_key(&label) {
            continue;
        }
        // Values private to the test get new names in the copy, so that code
        // generation still sees one definition for each use.
        let mut local: HashMap<String, usize> = HashMap::new();
        for instr in &func.body[header + 1..=branch] {
            for_each_instr_source_var(instr, |v| *local.entry(v.to_string()).or_default() += 1);
            for_each_instr_defined_var(instr, |v| *local.entry(v.to_string()).or_default() += 1);
        }
        let mut renamed = HashMap::new();
        for instr in test {
            for_each_instr_defined_var(instr, |v| {
                if v.starts_with("__rnqcc_tmp.") && local.get(v) == mentions.get(v) {
                    renamed.insert(v.to_string(), format!("{v}.rotated"));
                }
            });
        }
        for (old, new) in &renamed {
            if let Some(&ty) = types.get(old) {
                types.insert(new.clone(), ty);
            }
        }
        let rename = |value: &TackyVal| match value {
            TackyVal::Var(name) => TackyVal::Var(renamed.get(name).unwrap_or(name).clone()),
            other => other.clone(),
        };
        let mut copy: Vec<_> = test.iter().map(|i| rename_duplicable(i, &rename)).collect();
        copy.push(if exits_on_zero {
            TackyInstr::JumpIfNotZero(rename(condition), label.clone())
        } else {
            TackyInstr::JumpIfZero(rename(condition), label.clone())
        });
        let falls_out = func.body[jump + 1..]
            .iter()
            .take_while(|i| matches!(i, TackyInstr::Label(_) | TackyInstr::SourceLine(_)))
            .any(|i| matches!(i, TackyInstr::Label(label) if label == exit));
        if !falls_out {
            copy.push(TackyInstr::Jump(exit.clone()));
        }
        new_labels.insert(branch + 1, label);
        tests.insert(jump, copy);
    }
    if tests.is_empty() {
        return;
    }
    let body = std::mem::take(&mut func.body);
    for (index, instr) in body.into_iter().enumerate() {
        if let Some(label) = new_labels.remove(&index) {
            func.body.push(TackyInstr::Label(label));
        }
        match tests.remove(&index) {
            Some(test) => func.body.extend(test),
            None => func.body.push(instr),
        }
    }
}

fn is_duplicable(instr: &TackyInstr) -> bool {
    matches!(
        instr,
        TackyInstr::SourceLine(_)
            | TackyInstr::Copy { .. }
            | TackyInstr::Unary { .. }
            | TackyInstr::Binary { .. }
            | TackyInstr::SignExtend { .. }
            | TackyInstr::ZeroExtend { .. }
            | TackyInstr::Truncate { .. }
            | TackyInstr::AddPtr { .. }
            | TackyInstr::Load { .. }
            | TackyInstr::CopyFromOffset { .. }
    )
}

fn rename_duplicable(instr: &TackyInstr, rename: &impl Fn(&TackyVal) -> TackyVal) -> TackyInstr {
    let mut instr = instr.clone();
    match &mut instr {
        TackyInstr::Copy { src, dst }
        | TackyInstr::Unary { src, dst, .. }
        | TackyInstr::SignExtend { src, dst }
        | TackyInstr::ZeroExtend { src, dst }
        | TackyInstr::Truncate { src, dst }
        | TackyInstr::Load {
            src_ptr: src, dst, ..
        }
        | TackyInstr::Binary {
            left: src,
            right: dst,
            ..
        }
        | TackyInstr::AddPtr {
            ptr: src,
            index: dst,
            ..
        } => {
            *src = rename(src);
            *dst = rename(dst);
        }
        _ => {}
    }
    if let TackyInstr::Binary { dst, .. }
    | TackyInstr::AddPtr { dst, .. }
    | TackyInstr::CopyFromOffset { dst, .. } = &mut instr
    {
        *dst = rename(dst);
    }
    instr
}
