//! Cleanup of allocated x86-64 code within basic blocks.
//!
//! Lowering computes every address into a register and every comparison into
//! a boolean. This pass moves address arithmetic into the operands that use
//! it, merges loads into the following instruction, and drops results that
//! are never read.
use crate::backend::regalloc::{reg_effects_of, RegRef, X86_64_REG_ALLOC_PROFILE};
use crate::types::{
    AsmBinaryOp, AsmFunction, AsmInstr as I, AsmOperand as O, AsmType, CondCode, Reg, XmmReg,
};
use std::collections::HashMap;

/// One bit per register: general-purpose in the low half, vector in the high.
type Set = u64;

fn gp(reg: Reg) -> Set {
    let index = match reg {
        Reg::AX => 0,
        Reg::BX => 1,
        Reg::CX => 2,
        Reg::DX => 3,
        Reg::DI => 4,
        Reg::SI => 5,
        Reg::R8 => 6,
        Reg::R9 => 7,
        Reg::R10 => 8,
        Reg::R11 => 9,
        Reg::R12 => 10,
        Reg::R13 => 11,
        Reg::R14 => 12,
        Reg::R15 => 13,
        Reg::SP => 14,
        Reg::BP => 15,
        Reg::ArmSaved(_) => 16,
    };
    1 << index
}

fn xmm(reg: XmmReg) -> Set {
    1 << (32 + reg as u32)
}

fn set_of(reg: &RegRef<'_>) -> Set {
    match reg {
        RegRef::Gp(reg) => gp(*reg),
        RegRef::Xmm(reg) => xmm(*reg),
        RegRef::Pseudo(_) => 0,
    }
}

const ALL: Set = Set::MAX;

/// What a caller may look at: results and callee-saved registers.
fn returned() -> Set {
    let general = [
        Reg::AX,
        Reg::DX,
        Reg::BX,
        Reg::R12,
        Reg::R13,
        Reg::R14,
        Reg::R15,
        Reg::SP,
        Reg::BP,
    ];
    general.into_iter().map(gp).fold(0, |a, b| a | b) | xmm(XmmReg::XMM0) | xmm(XmmReg::XMM1)
}

/// Registers read and written. A write to part of a register reads the rest.
fn effects(instr: &I) -> (Set, Set) {
    match instr {
        I::SourceLine(_) | I::Label(_) | I::Jmp(_) | I::JmpCC(..) => return (0, 0),
        I::Ret => return (returned(), 0),
        I::Pop(reg) => return (gp(Reg::SP), gp(*reg)),
        I::AllocateStack(_) | I::DeallocateStack(_) => return (gp(Reg::SP), 0),
        I::Call(..) => {
            // The callee may take any argument register, and the call itself
            // may go through a scratch register.
            let updated = reg_effects_of(instr, &X86_64_REG_ALLOC_PROFILE).updated;
            let clobbered = updated.iter().map(set_of).fold(0, |a, b| a | b);
            return (clobbered | gp(Reg::R10) | gp(Reg::R11), clobbered);
        }
        I::Mov(..)
        | I::Movsx(..)
        | I::MovZeroExtend(..)
        | I::Unary(..)
        | I::Binary(..)
        | I::And(..)
        | I::Or(..)
        | I::Xor(..)
        | I::Shl(..)
        | I::Shr(..)
        | I::Sar(..)
        | I::Ror(..)
        | I::Rol(..)
        | I::Cmp(..)
        | I::Test(..)
        | I::SetCC(..)
        | I::MulFull(..)
        | I::Idiv(..)
        | I::Div(..)
        | I::Cdq(_)
        | I::Cvtsi2sd(..)
        | I::Cvtsi2ss(..)
        | I::Cvttsd2si(..)
        | I::Cvttss2si(..)
        | I::Cvtss2sd(..)
        | I::Cvtsd2ss(..)
        | I::Lea(..)
        | I::LoadIndirect(..)
        | I::StoreIndirect(..)
        | I::Vector(_) => {}
        // Anything else may use registers in ways not described here.
        _ => return (ALL, ALL),
    }
    // The shared table does not cover addresses these write through.
    if let I::Movsx(.., dst)
    | I::MovZeroExtend(.., dst)
    | I::SetCC(_, dst)
    | I::Lea(_, dst)
    | I::Cvtsi2sd(_, _, dst)
    | I::Cvtsi2ss(_, _, dst)
    | I::Cvttsd2si(_, _, dst)
    | I::Cvttss2si(_, _, dst)
    | I::Cvtss2sd(_, dst)
    | I::Cvtsd2ss(_, dst) = instr
    {
        if matches!(dst, O::Indirect(..) | O::Indexed(..)) {
            return (ALL, ALL);
        }
    }
    let effects = reg_effects_of(instr, &X86_64_REG_ALLOC_PROFILE);
    let mut used = effects.used.iter().map(set_of).fold(0, |a, b| a | b);
    let updated = effects.updated.iter().map(set_of).fold(0, |a, b| a | b);
    let partial = match instr {
        I::Mov(ty, ..) | I::LoadIndirect(ty, ..) => {
            matches!(
                ty,
                AsmType::Byte | AsmType::Word | AsmType::Float | AsmType::Double
            )
        }
        I::SetCC(..) | I::Cvtsi2sd(..) | I::Cvtsi2ss(..) | I::Cvtss2sd(..) | I::Cvtsd2ss(..) => {
            true
        }
        I::Movsx(_, to, ..) | I::MovZeroExtend(_, to, ..) => {
            matches!(to, AsmType::Byte | AsmType::Word)
        }
        _ => false,
    };
    // A scalar load clears the rest of a vector register.
    let from_memory = matches!(instr, I::Mov(AsmType::Float | AsmType::Double, src, _) if memory(src))
        || matches!(instr, I::LoadIndirect(AsmType::Float | AsmType::Double, ..));
    if partial && !from_memory {
        used |= updated;
    }
    (used, updated)
}

fn memory(op: &O) -> bool {
    !matches!(op, O::Reg(_) | O::Xmm(_) | O::Imm(_))
}

/// `base + index * scale + offset`
#[derive(Clone, Copy, PartialEq)]
struct Address {
    base: Reg,
    index: Option<(Reg, i32)>,
    offset: i64,
}

impl Address {
    fn registers(&self) -> Set {
        gp(self.base) | self.index.map_or(0, |(reg, _)| gp(reg))
    }

    fn operand(&self) -> Option<O> {
        let offset = i32::try_from(self.offset).ok()?;
        match self.index {
            None => Some(O::Indirect(self.base, offset.into())),
            Some((index, scale)) if offset == 0 => Some(O::Indexed(self.base, index, scale)),
            Some(_) => None,
        }
    }
}

/// Scratch registers hold nothing between instructions.
fn is_scratch(reg: Reg) -> bool {
    matches!(reg, Reg::R10 | Reg::R11)
}

pub(super) fn run(func: &mut AsmFunction) {
    fold_addresses(&mut func.instructions);
    remove_dead(&mut func.instructions);
    fuse_addresses(&mut func.instructions);
    fuse_loads(&mut func.instructions);
    reuse_flags(&mut func.instructions);
}

/// Arithmetic already sets the zero flag for its result.
fn reuse_flags(code: &mut Vec<I>) {
    let mut at = 1;
    while at + 1 < code.len() {
        let redundant = match &code[at - 1..=at + 1] {
            [I::Binary(ty, op, _, O::Reg(result)), I::Cmp(of, O::Imm(0), O::Reg(tested)), I::JmpCC(cc, _)] => {
                ty == of
                    && result == tested
                    && matches!(
                        op,
                        AsmBinaryOp::Add
                            | AsmBinaryOp::Sub
                            | AsmBinaryOp::And
                            | AsmBinaryOp::Or
                            | AsmBinaryOp::Xor
                    )
                    && matches!(cc, CondCode::E | CondCode::NE)
            }
            _ => false,
        };
        if redundant {
            code.remove(at);
        }
        at += 1;
    }
}

fn fold_addresses(code: &mut [I]) {
    let mut known: HashMap<Reg, Address> = HashMap::new();
    for instr in code {
        if matches!(instr, I::Label(_)) {
            known.clear();
            continue;
        }
        let resolve = |reg: Reg| {
            known.get(&reg).copied().or_else(|| {
                (!is_scratch(reg)).then_some(Address {
                    base: reg,
                    index: None,
                    offset: 0,
                })
            })
        };
        let plain = |reg: Reg| match resolve(reg) {
            Some(Address {
                base,
                index: None,
                offset: 0,
            }) => Some(base),
            _ => (!is_scratch(reg)).then_some(reg),
        };
        let folded = match instr {
            I::LoadIndirect(ty, reg, dst) => known
                .get(reg)
                .and_then(Address::operand)
                .map(|place| I::Mov(*ty, place, dst.clone())),
            I::StoreIndirect(ty, src, reg) => known
                .get(reg)
                .and_then(Address::operand)
                .map(|place| I::Mov(*ty, src.clone(), place)),
            _ => None,
        };
        if let Some(folded) = folded {
            *instr = folded;
        }
        let next = match instr {
            I::Mov(AsmType::Quadword, O::Reg(src), O::Reg(dst)) => {
                resolve(*src).map(|address| (*dst, address))
            }
            I::Binary(
                AsmType::Quadword,
                op @ (AsmBinaryOp::Add | AsmBinaryOp::Sub),
                O::Imm(by),
                O::Reg(dst),
            ) => {
                let by = if matches!(op, AsmBinaryOp::Add) {
                    Some(*by)
                } else {
                    by.checked_neg()
                };
                known.get(dst).copied().and_then(|mut address| {
                    address.offset = address.offset.checked_add(by?)?;
                    Some((*dst, address))
                })
            }
            I::Lea(O::Indexed(base, index, scale), O::Reg(dst)) => {
                match (resolve(*base), plain(*index)) {
                    (Some(address), Some(index)) if address.index.is_none() => Some((
                        *dst,
                        Address {
                            index: Some((index, *scale)),
                            ..address
                        },
                    )),
                    _ => None,
                }
            }
            _ => None,
        };
        // Use simpler operands so that the copies feeding them can go.
        if let I::Lea(O::Indexed(base, index, _), _) = instr {
            if let (Some(b), Some(i)) = (plain(*base), plain(*index)) {
                *base = b;
                *index = i;
            }
        }
        let (_, written) = effects(instr);
        known.retain(|reg, address| (gp(*reg) | address.registers()) & written == 0);
        if let Some((dst, address)) = next {
            if address.registers() & gp(dst) == 0 {
                known.insert(dst, address);
            }
        }
    }
}

/// Registers live after each instruction.
fn liveness(code: &[I]) -> Vec<Set> {
    let labels: HashMap<&str, usize> = code
        .iter()
        .enumerate()
        .filter_map(|(at, instr)| match instr {
            I::Label(name) => Some((name.as_str(), at)),
            _ => None,
        })
        .collect();
    let effects: Vec<_> = code.iter().map(effects).collect();
    let mut at_label: HashMap<&str, Set> = HashMap::new();
    let mut after = vec![0; code.len()];
    loop {
        let mut changed = false;
        let mut live = ALL;
        for (at, instr) in code.iter().enumerate().rev() {
            let target = |label: &str| {
                if labels.contains_key(label) {
                    at_label.get(label).copied().unwrap_or(0)
                } else {
                    ALL
                }
            };
            match instr {
                I::Jmp(label) => live = target(label),
                I::JmpCC(_, label) => live |= target(label),
                _ => {}
            }
            after[at] = live;
            let (used, updated) = effects[at];
            live = if matches!(instr, I::Ret) {
                used
            } else if used == ALL {
                ALL
            } else {
                live & !updated | used
            };
            if let I::Label(name) = instr {
                if at_label.insert(name, live) != Some(live) {
                    changed = true;
                }
            }
        }
        if !changed {
            return after;
        }
    }
}

fn remove_dead(code: &mut Vec<I>) {
    // A removal can make the instruction before it dead in turn.
    for _ in 0..4 {
        let after = liveness(code);
        let before = code.len();
        let mut at = 0;
        code.retain(|instr| {
            at += 1;
            let dst = match instr {
                I::Mov(ty, src, dst) => {
                    // Clearing the top half of a register is not a no-op.
                    if src == dst && *ty == AsmType::Quadword {
                        return false;
                    }
                    (!memory(src)).then_some(dst)
                }
                I::Movsx(_, _, src, dst) | I::MovZeroExtend(_, _, src, dst) => {
                    (!memory(src)).then_some(dst)
                }
                I::Lea(_, dst) | I::SetCC(_, dst) | I::Unary(_, _, dst) => Some(dst),
                I::Binary(_, op, src, dst) => {
                    let pure = matches!(
                        op,
                        AsmBinaryOp::Add
                            | AsmBinaryOp::Sub
                            | AsmBinaryOp::Mul
                            | AsmBinaryOp::And
                            | AsmBinaryOp::Or
                            | AsmBinaryOp::Xor
                            | AsmBinaryOp::Sal
                            | AsmBinaryOp::Sar
                            | AsmBinaryOp::Shr
                    );
                    (pure && !memory(src)).then_some(dst)
                }
                _ => None,
            };
            let written = match dst {
                Some(O::Reg(Reg::SP | Reg::BP)) | None => return true,
                Some(O::Reg(reg)) => gp(*reg),
                Some(O::Xmm(reg)) => xmm(*reg),
                Some(_) => return true,
            };
            after[at - 1] & written != 0
        });
        if code.len() == before {
            return;
        }
    }
}

/// Compute an address in the only operand that uses it, also where its
/// register replaces one of its own parts.
fn fuse_addresses(code: &mut Vec<I>) {
    let after = liveness(code);
    let mut removed = vec![false; code.len()];
    for at in 1..code.len() {
        let I::Lea(place @ O::Indexed(..), O::Reg(address)) = &code[at - 1] else {
            continue;
        };
        let (place, address) = (place.clone(), *address);
        let through = O::Indirect(address, 0);
        let live = after[at] & gp(address) != 0;
        let fused = match &code[at] {
            I::LoadIndirect(ty, reg, dst) if *reg == address => {
                (!live || *dst == O::Reg(address)).then(|| I::Mov(*ty, place, dst.clone()))
            }
            I::Mov(ty, src, dst) if *src == through => {
                (!live || *dst == O::Reg(address)).then(|| I::Mov(*ty, place, dst.clone()))
            }
            I::StoreIndirect(ty, src, reg) if *reg == address => {
                (!live && *src != O::Reg(address)).then(|| I::Mov(*ty, src.clone(), place))
            }
            I::Mov(ty, src, dst) if *dst == through => {
                (!live && *src != O::Reg(address)).then(|| I::Mov(*ty, src.clone(), place))
            }
            _ => None,
        };
        // A byte or word load would merge into the old register value.
        let merges = matches!(&fused, Some(I::Mov(AsmType::Byte | AsmType::Word, _, O::Reg(reg))) if *reg == address && live);
        if let Some(fused) = fused.filter(|_| !merges) {
            code[at] = fused;
            removed[at - 1] = true;
        }
    }
    let mut removed = removed.into_iter();
    code.retain(|_| !removed.next().unwrap_or(false));
}

/// Let an instruction read memory that was loaded just for it.
fn fuse_loads(code: &mut Vec<I>) {
    let after = liveness(code);
    let mut removed = vec![false; code.len()];
    for at in 1..code.len() {
        if removed[at - 1] {
            continue;
        }
        let (place, loaded, ty) = match &code[at - 1] {
            I::Mov(ty, src @ (O::Indirect(..) | O::Indexed(..) | O::Stack(_)), dst) => {
                (src.clone(), dst.clone(), *ty)
            }
            I::LoadIndirect(ty, reg, dst) => (O::Indirect(*reg, 0), dst.clone(), *ty),
            _ => continue,
        };
        let loaded_set = match &loaded {
            O::Reg(reg) => gp(*reg),
            O::Xmm(reg) => xmm(*reg),
            _ => continue,
        };
        let dies = |dst: &O| *dst == loaded || after[at] & loaded_set == 0;
        let fused = match &code[at] {
            I::MovZeroExtend(from, to, src, dst @ O::Reg(_))
                if *from == ty
                    && *src == loaded
                    && matches!(ty, AsmType::Byte | AsmType::Word)
                    && dies(dst) =>
            {
                I::MovZeroExtend(*from, *to, place, dst.clone())
            }
            I::Movsx(from, to, src, dst @ O::Reg(_))
                if *from == ty && from != to && *src == loaded && dies(dst) =>
            {
                I::Movsx(*from, *to, place, dst.clone())
            }
            I::Binary(of, op, src, dst @ (O::Reg(_) | O::Xmm(_)))
                if *of == ty
                    && *src == loaded
                    && *dst != loaded
                    && after[at] & loaded_set == 0
                    && fusible(op, ty) =>
            {
                I::Binary(*of, op.clone(), place, dst.clone())
            }
            I::Cmp(of, src, dst @ O::Reg(_))
                if *of == ty
                    && *src == loaded
                    && *dst != loaded
                    && after[at] & loaded_set == 0
                    && matches!(ty, AsmType::Longword | AsmType::Quadword) =>
            {
                I::Cmp(*of, place, dst.clone())
            }
            I::Cmp(of, src @ (O::Reg(_) | O::Imm(_)), dst)
                if *of == ty
                    && *dst == loaded
                    && *src != loaded
                    && after[at] & loaded_set == 0
                    && !matches!(src, O::Imm(v) if i32::try_from(*v).is_err())
                    && matches!(ty, AsmType::Longword | AsmType::Quadword) =>
            {
                I::Cmp(*of, src.clone(), place)
            }
            _ => continue,
        };
        code[at] = fused;
        removed[at - 1] = true;
    }
    let mut removed = removed.into_iter();
    code.retain(|_| !removed.next().unwrap_or(false));
}

fn fusible(op: &AsmBinaryOp, ty: AsmType) -> bool {
    match ty {
        AsmType::Longword | AsmType::Quadword => matches!(
            op,
            AsmBinaryOp::Add
                | AsmBinaryOp::Sub
                | AsmBinaryOp::Mul
                | AsmBinaryOp::And
                | AsmBinaryOp::Or
                | AsmBinaryOp::Xor
        ),
        AsmType::Float | AsmType::Double => matches!(
            op,
            AsmBinaryOp::Add | AsmBinaryOp::Sub | AsmBinaryOp::Mul | AsmBinaryOp::DivDouble
        ),
        _ => false,
    }
}
