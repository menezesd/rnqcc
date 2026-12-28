//! Calls whose result is the caller's result jump to the callee.
//!
//! This runs on finished code. A call qualifies when only copies of its
//! result and the epilogue follow it, so the epilogue can run first.
use crate::types::{
    AsmFunction, AsmInstr as I, AsmOperand as O, AsmProgram, AsmTopLevel, AsmType, CType, Reg,
    TackyFunction, TackyInstr, TackyProgram, TackyTopLevel, TackyVal, XmmReg,
};
use std::collections::HashMap;

/// Largest AArch64 frame released without a scratch register, which an
/// indirect call needs for its target.
const MAX_SIMPLE_FRAME: i64 = 4095;

pub fn run(asm: &mut AsmProgram, program: &TackyProgram) {
    let candidates: HashMap<&str, &TackyFunction> = program
        .top_level
        .iter()
        .filter_map(|item| match item {
            TackyTopLevel::Function(func) if frame_is_private(func, program) => {
                Some((func.name.as_str(), func))
            }
            _ => None,
        })
        .collect();
    for item in &mut asm.top_level {
        if let AsmTopLevel::Function(func) = item {
            if let Some(source) = candidates.get(func.name.as_str()) {
                let returned = if source.hidden_return {
                    Returned::Wide
                } else {
                    match source.return_type {
                        CType::Void => Returned::Nothing,
                        ty if ty != CType::Struct && ty.size() <= 4 => Returned::Narrow,
                        _ => Returned::Wide,
                    }
                };
                rewrite(func, returned);
            }
        }
    }
}

/// How much of the result registers the caller's own result takes.
#[derive(Clone, Copy, PartialEq)]
enum Returned {
    Nothing,
    /// At most the low 32 bits.
    Narrow,
    Wide,
}

/// Nothing a callee could be handed refers to the caller's stack frame.
fn frame_is_private(func: &TackyFunction, program: &TackyProgram) -> bool {
    func.body.iter().all(|instr| match instr {
        TackyInstr::GetAddress {
            src: TackyVal::Var(name),
            ..
        } => {
            program.global_vars.contains(name)
                || program.extern_vars.contains(name)
                // Functions keep their plain name; local variables are numbered.
                || !program.symbol_types.contains_key(name) && !name.contains('.')
        }
        TackyInstr::FrameAddress { .. }
        | TackyInstr::VaStart { .. }
        | TackyInstr::BuiltinSetjmp { .. }
        | TackyInstr::BuiltinLongjmp { .. }
        | TackyInstr::NonlocalJump(_)
        | TackyInstr::InlineAsm(_) => false,
        TackyInstr::FunCall { name, .. } => {
            !name.contains("alloca")
                && !name.contains("setjmp")
                && !name.contains("vfork")
                && !name.starts_with("__builtin_stack")
        }
        _ => true,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Place {
    General(Reg),
    Vector(XmmReg),
    /// Eight bytes of the frame, which is about to be released.
    Slot(i64),
}

fn place(operand: &O) -> Option<Place> {
    match operand {
        O::Reg(reg) => Some(Place::General(*reg)),
        O::Xmm(reg) => Some(Place::Vector(*reg)),
        O::Stack(offset) => Some(Place::Slot(*offset)),
        _ => None,
    }
}

const RESULTS: [Place; 7] = [
    Place::General(Reg::AX),
    Place::General(Reg::DX),
    Place::General(Reg::DI),
    Place::Vector(XmmReg::XMM0),
    Place::Vector(XmmReg::XMM1),
    Place::Vector(XmmReg::XMM2),
    Place::Vector(XmmReg::XMM3),
];

/// Only an epilogue reads the stack into one of these.
fn is_saved(operand: &O) -> bool {
    match operand {
        O::Reg(reg) => matches!(reg, Reg::ArmSaved(_)),
        O::Xmm(reg) => (XmmReg::XMM8 as u8..=XmmReg::XMM15 as u8).contains(&(*reg as u8)),
        _ => false,
    }
}

/// The epilogue to run before the call at `call` becomes a jump.
fn epilogue(
    code: &[I],
    call: usize,
    labels: &HashMap<&str, usize>,
    returned: Returned,
) -> Option<Vec<I>> {
    // Which register's value at the return from the call each one now holds.
    let mut holds: HashMap<Place, Option<Place>> = HashMap::new();
    let mut restores = Vec::new();
    let mut link_restored = false;
    let mut at = call + 1;
    for _ in 0..64 {
        match code.get(at)? {
            I::SourceLine(_) | I::Label(_) => {}
            I::Jmp(label) => {
                at = *labels.get(label.as_str())?;
                continue;
            }
            I::Mov(_, O::Stack(_), dst) if is_saved(dst) => restores.push(code[at].clone()),
            I::Mov(ty, src, dst) if restores.is_empty() => {
                let dst = place(dst)?;
                // Results only pass through whole slots.
                let whole = matches!(ty, AsmType::Quadword | AsmType::Double);
                if let (Some(Place::Slot(_)), _) | (_, Place::Slot(_)) = (place(src), dst) {
                    let overlaps = |known: &Place| {
                        matches!((known, dst), (Place::Slot(a), Place::Slot(b))
                            if *a != b && (a - b).abs() < 8)
                    };
                    if returned != Returned::Nothing && (!whole || holds.keys().any(overlaps)) {
                        return None;
                    }
                }
                let partial = matches!(ty, AsmType::Byte | AsmType::Word | AsmType::Longword);
                let value = match (place(src), src) {
                    (Some(_), _) if partial && returned == Returned::Wide => None,
                    (Some(src), _) => match (holds.get(&src), src) {
                        (Some(value), _) => *value,
                        (None, Place::Slot(_)) => None,
                        (None, _) => Some(src),
                    },
                    (None, O::Imm(_)) => None,
                    _ => return None,
                };
                holds.insert(dst, value);
            }
            I::Pop(_) => restores.push(code[at].clone()),
            I::AArch64RestoreLink(_) => {
                link_restored = true;
                restores.push(code[at].clone());
            }
            I::DeallocateStack(size) => {
                // Before that it would be the arguments' space.
                if *size > MAX_SIMPLE_FRAME || !link_restored {
                    return None;
                }
                restores.push(code[at].clone());
            }
            I::Ret => {
                let intact = RESULTS
                    .iter()
                    .all(|reg| holds.get(reg).is_none_or(|value| *value == Some(*reg)));
                return (returned == Returned::Nothing || intact).then_some(restores);
            }
            _ => return None,
        }
        at += 1;
    }
    None
}

fn rewrite(func: &mut AsmFunction, returned: Returned) {
    let code = &func.instructions;
    let labels: HashMap<&str, usize> = code
        .iter()
        .enumerate()
        .filter_map(|(at, instr)| match instr {
            I::Label(label) => Some((label.as_str(), at)),
            _ => None,
        })
        .collect();
    let mut tails = HashMap::new();
    for (at, instr) in code.iter().enumerate() {
        let I::Call(name, _, _, indirect, local) = instr else {
            continue;
        };
        // Some builtins are expanded where they are called.
        if !indirect && name.starts_with("__builtin") {
            continue;
        }
        if let Some(mut tail) = epilogue(code, at, &labels, returned) {
            tail.push(I::TailCall(name.clone(), *indirect, *local));
            tails.insert(at, tail);
        }
    }
    if tails.is_empty() {
        return;
    }
    let mut unreachable = false;
    let mut result = Vec::with_capacity(func.instructions.len());
    for (at, instr) in std::mem::take(&mut func.instructions)
        .into_iter()
        .enumerate()
    {
        if let Some(tail) = tails.remove(&at) {
            result.extend(tail);
            unreachable = true;
            continue;
        }
        unreachable &= !matches!(instr, I::Label(_));
        if !unreachable {
            result.push(instr);
        }
    }
    func.instructions = result;
    drop_unused_frame(func);
}

/// A function that no longer returns from a call can leave the link register
/// alone, and may not need a frame at all.
fn drop_unused_frame(func: &mut AsmFunction) {
    let simple = |instr: &I| {
        let operand = |op: &O| matches!(op, O::Reg(_) | O::Xmm(_) | O::Imm(_));
        match instr {
            I::Mov(_, a, b)
            | I::Movsx(_, _, a, b)
            | I::MovZeroExtend(_, _, a, b)
            | I::Binary(_, _, a, b)
            | I::Cmp(_, a, b) => operand(a) && operand(b),
            I::AArch64AddPtr(a, b, _, c) => operand(a) && operand(b) && operand(c),
            I::LoadIndirect(_, _, a) | I::StoreIndirect(_, a, _) | I::SetCC(_, a) => operand(a),
            I::AArch64SaveLink {
                frame_pointer: false,
                ..
            }
            | I::AArch64RestoreLink(_)
            | I::AllocateStack(_)
            | I::DeallocateStack(_)
            | I::Label(_)
            | I::Jmp(_)
            | I::JmpCC(..)
            | I::TailCall(..)
            | I::Ret => true,
            _ => false,
        }
    };
    let links = |instr: &I| {
        matches!(
            instr,
            I::AArch64SaveLink {
                frame_pointer: false,
                ..
            } | I::AArch64RestoreLink(_)
        )
    };
    if func.instructions.iter().any(links) && func.instructions.iter().all(simple) {
        func.instructions.retain(|instr| {
            !links(instr) && !matches!(instr, I::AllocateStack(_) | I::DeallocateStack(_))
        });
    }
}
