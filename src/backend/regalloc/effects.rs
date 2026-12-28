//! Which registers each assembly instruction reads and writes.

use super::RegAllocProfile;
use crate::types::*;

/// A register operand borrowed from an instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum RegRef<'a> {
    Gp(Reg),
    Xmm(XmmReg),
    Pseudo(&'a str),
}

impl<'a> RegRef<'a> {
    /// The register an operand names directly, if it is one.
    pub(super) fn of_operand(op: &'a AsmOperand) -> Option<Self> {
        match op {
            AsmOperand::Reg(r) => Some(Self::Gp(*r)),
            AsmOperand::Xmm(x) => Some(Self::Xmm(*x)),
            AsmOperand::Pseudo(name) => Some(Self::Pseudo(name)),
            _ => None,
        }
    }
}

fn push_operand_reads<'a>(out: &mut Vec<RegRef<'a>>, op: &'a AsmOperand) {
    match op {
        AsmOperand::Reg(r) => out.push(RegRef::Gp(*r)),
        AsmOperand::Xmm(x) => out.push(RegRef::Xmm(*x)),
        AsmOperand::Pseudo(name) => out.push(RegRef::Pseudo(name)),
        AsmOperand::Indexed(base, idx, _) => {
            out.push(RegRef::Gp(*base));
            out.push(RegRef::Gp(*idx));
        }
        AsmOperand::Indirect(base, _) => out.push(RegRef::Gp(*base)),
        _ => {}
    }
}

fn push_operand_writes<'a>(out: &mut Vec<RegRef<'a>>, op: &'a AsmOperand) {
    match op {
        AsmOperand::Reg(r) => out.push(RegRef::Gp(*r)),
        AsmOperand::Xmm(x) => out.push(RegRef::Xmm(*x)),
        AsmOperand::Pseudo(name) => out.push(RegRef::Pseudo(name)),
        _ => {}
    }
}

/// Registers an instruction reads and writes, in operand order.
pub(crate) struct RegEffects<'a> {
    pub(crate) used: Vec<RegRef<'a>>,
    pub(crate) updated: Vec<RegRef<'a>>,
}

fn reg_effects<'a>(used: Vec<RegRef<'a>>, updated: Vec<RegRef<'a>>) -> RegEffects<'a> {
    RegEffects { used, updated }
}

pub(crate) fn reg_effects_of<'a>(instr: &'a AsmInstr, profile: &RegAllocProfile) -> RegEffects<'a> {
    match instr {
        // User templates may make calls. Compiler-selected sequences have
        // complete effects and keep other register values alive.
        AsmInstr::InlineAsm(asm) => {
            let mut used = Vec::with_capacity(asm.reads.len());
            for read in &asm.reads {
                push_operand_reads(&mut used, read);
            }
            let mut updated = Vec::with_capacity(
                asm.writes.len() + profile.caller_saved_gp.len() + profile.caller_saved_xmm.len(),
            );
            for write in &asm.writes {
                push_operand_writes(&mut updated, write);
            }
            if !asm.precise_clobbers {
                updated.extend(profile.caller_saved_gp.iter().map(|reg| RegRef::Gp(*reg)));
                updated.extend(profile.caller_saved_xmm.iter().map(|reg| RegRef::Xmm(*reg)));
            }
            reg_effects(used, updated)
        }
        AsmInstr::Vector(vector) => {
            let mut used = Vec::with_capacity(vector.args.len() + 1);
            for (_, arg) in &vector.args {
                push_operand_reads(&mut used, arg);
            }
            if vector.tied {
                push_operand_reads(&mut used, &vector.dst.1);
            }
            let mut updated = Vec::with_capacity(1);
            push_operand_writes(&mut updated, &vector.dst.1);
            reg_effects(used, updated)
        }
        AsmInstr::Mov(_, src, dst) => {
            let mut used = Vec::with_capacity(3);
            push_operand_reads(&mut used, src);
            // Registers that address a destination in memory are read.
            if matches!(dst, AsmOperand::Indexed(..) | AsmOperand::Indirect(..)) {
                push_operand_reads(&mut used, dst);
            }
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::Movsx(_, _, src, dst) | AsmInstr::MovZeroExtend(_, _, src, dst) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, src);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::Binary(_, _, src, dst) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, src);
            push_operand_reads(&mut used, dst);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::And(_, src, dst)
        | AsmInstr::Or(_, src, dst)
        | AsmInstr::Xor(_, src, dst)
        | AsmInstr::Shl(_, src, dst)
        | AsmInstr::Shr(_, src, dst)
        | AsmInstr::Sar(_, src, dst)
        | AsmInstr::Ror(_, src, dst)
        | AsmInstr::Rol(_, src, dst) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, src);
            push_operand_reads(&mut used, dst);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::Test(_, src, dst) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, src);
            push_operand_reads(&mut used, dst);
            reg_effects(used, vec![])
        }
        AsmInstr::Unary(_, _, dst) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, dst);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::Cmp(_, src, dst) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, src);
            push_operand_reads(&mut used, dst);
            reg_effects(used, vec![])
        }
        AsmInstr::SetCC(_, dst) => {
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(vec![], updated)
        }
        AsmInstr::Push(val) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, val);
            reg_effects(used, vec![])
        }
        AsmInstr::Pop(reg) => reg_effects(vec![], vec![RegRef::Gp(*reg)]),
        AsmInstr::MulFull(_, divisor) | AsmInstr::Idiv(_, divisor) | AsmInstr::Div(_, divisor) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, divisor);
            used.push(RegRef::Gp(Reg::AX));
            used.push(RegRef::Gp(Reg::DX));
            reg_effects(used, vec![RegRef::Gp(Reg::AX), RegRef::Gp(Reg::DX)])
        }
        AsmInstr::Cdq(_) => reg_effects(vec![RegRef::Gp(Reg::AX)], vec![RegRef::Gp(Reg::DX)]),
        AsmInstr::Call(_, int_regs, sse_regs, _, _) => {
            let mut used = Vec::with_capacity(int_regs + sse_regs);
            for reg in profile.arg_int_regs.iter().take(*int_regs) {
                used.push(RegRef::Gp(*reg));
            }
            for reg in profile.arg_sse_regs.iter().take(*sse_regs) {
                used.push(RegRef::Xmm(*reg));
            }
            let mut updated =
                Vec::with_capacity(profile.caller_saved_gp.len() + profile.caller_saved_xmm.len());
            for r in profile.caller_saved_gp {
                updated.push(RegRef::Gp(*r));
            }
            for x in profile.caller_saved_xmm {
                updated.push(RegRef::Xmm(*x));
            }
            reg_effects(used, updated)
        }
        AsmInstr::X86SetVarargsXmmCount(_) => reg_effects(vec![], vec![RegRef::Gp(Reg::AX)]),
        AsmInstr::JmpIndirect(target) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, target);
            reg_effects(used, vec![])
        }
        AsmInstr::LoadLabelAddress(_, dst) => {
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(vec![], updated)
        }
        AsmInstr::Cvtsi2sd(_, src, dst)
        | AsmInstr::Cvtsi2ss(_, src, dst)
        | AsmInstr::Cvttsd2si(_, src, dst)
        | AsmInstr::Cvttss2si(_, src, dst)
        | AsmInstr::AArch64UIntToDouble(_, src, dst)
        | AsmInstr::AArch64UIntToFloat(_, src, dst)
        | AsmInstr::AArch64DoubleToUInt(_, src, dst)
        | AsmInstr::AArch64FloatToUInt(_, src, dst) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, src);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::Cvtss2sd(src, dst)
        | AsmInstr::Cvtsd2ss(src, dst)
        | AsmInstr::AArch64FloatToDouble(src, dst)
        | AsmInstr::AArch64DoubleToFloat(src, dst) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, src);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::X87Load(_, src) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, src);
            reg_effects(used, vec![])
        }
        AsmInstr::X87Store(dst) => {
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(vec![], updated)
        }
        AsmInstr::X87StoreFloat(_, _) => reg_effects(vec![], vec![]),
        AsmInstr::X87StoreInt(_, dst) => {
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(vec![], updated)
        }
        AsmInstr::X87LoadIndirect(_, reg) | AsmInstr::X87StoreIndirect(reg) => {
            reg_effects(vec![RegRef::Gp(*reg)], vec![])
        }
        AsmInstr::X87UnaryNeg | AsmInstr::X87Binary(_) | AsmInstr::X87Compare => {
            reg_effects(vec![], vec![])
        }
        AsmInstr::Lea(src, dst) => {
            // Lea reads address components from src, writes result to dst
            let mut used = Vec::with_capacity(3);
            match src {
                AsmOperand::Pseudo(name) => used.push(RegRef::Pseudo(name)),
                AsmOperand::Indexed(base, idx, _) => {
                    used.push(RegRef::Gp(*base));
                    used.push(RegRef::Gp(*idx));
                }
                AsmOperand::Stack(_) => {}
                _ => push_operand_reads(&mut used, src),
            }
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::LoadIndirect(_, reg, dst) => {
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(vec![RegRef::Gp(*reg)], updated)
        }
        AsmInstr::StoreIndirect(_, src, reg) => {
            let mut used = Vec::with_capacity(3);
            push_operand_reads(&mut used, src);
            used.push(RegRef::Gp(*reg));
            reg_effects(used, vec![])
        }
        AsmInstr::AArch64AddPtr(ptr, index, _, dst) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, ptr);
            push_operand_reads(&mut used, index);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::AArch64Extr(high, low, _, dst) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, high);
            push_operand_reads(&mut used, low);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::AArch64Umulh(left, right, dst) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, left);
            push_operand_reads(&mut used, right);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::AArch64LoadAdjusted(_, src, dst, _) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, src);
            reg_effects(used, vec![RegRef::Gp(*dst)])
        }
        AsmInstr::AArch64StoreOutgoingArg(_, src, _, _) => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, src);
            reg_effects(used, vec![])
        }
        AsmInstr::AArch64Rem(_, _, left, right, dst) => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, left);
            push_operand_reads(&mut used, right);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::CopyToStackArg { src_ptr, .. } => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, src_ptr);
            reg_effects(
                used,
                vec![
                    RegRef::Gp(Reg::SI),
                    RegRef::Gp(Reg::DI),
                    RegRef::Gp(Reg::CX),
                ],
            )
        }
        AsmInstr::CopyFromStackArg { .. } => reg_effects(
            vec![],
            vec![
                RegRef::Gp(Reg::SI),
                RegRef::Gp(Reg::DI),
                RegRef::Gp(Reg::CX),
            ],
        ),
        AsmInstr::BuiltinSetjmp { buf, dst, .. } => {
            let mut used = Vec::with_capacity(2);
            push_operand_reads(&mut used, buf);
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::BuiltinLongjmp { buf, value } => {
            let mut used = Vec::with_capacity(4);
            push_operand_reads(&mut used, buf);
            push_operand_reads(&mut used, value);
            reg_effects(used, vec![])
        }
        AsmInstr::AtomicRmw(_, _, return_old, dst) => {
            let used = vec![RegRef::Gp(Reg::R10), RegRef::Gp(Reg::R11)];
            let mut updated = Vec::with_capacity(3);
            push_operand_writes(&mut updated, dst);
            if *return_old {
                updated.push(RegRef::Gp(Reg::AX));
                updated.push(RegRef::Gp(Reg::R12));
            }
            reg_effects(used, updated)
        }
        AsmInstr::AtomicExchange(_, dst) => {
            let used = vec![RegRef::Gp(Reg::R10), RegRef::Gp(Reg::R11)];
            let mut updated = Vec::with_capacity(2);
            push_operand_writes(&mut updated, dst);
            reg_effects(used, updated)
        }
        AsmInstr::AtomicCompareExchange(ty, dst) => {
            let mut used = vec![
                RegRef::Gp(Reg::R10),
                RegRef::Gp(Reg::R11),
                RegRef::Gp(Reg::R12),
            ];
            if *ty == AsmType::Octword {
                used.push(RegRef::Gp(Reg::R13));
            }
            let mut updated = Vec::with_capacity(3);
            push_operand_writes(&mut updated, dst);
            updated.push(RegRef::Gp(Reg::AX));
            updated.push(RegRef::Gp(Reg::R10));
            reg_effects(used, updated)
        }
        AsmInstr::AtomicCompareSwap(_, return_old, dst) => {
            let used = vec![
                RegRef::Gp(Reg::R10),
                RegRef::Gp(Reg::R11),
                RegRef::Gp(Reg::R12),
            ];
            let mut updated = Vec::with_capacity(4);
            push_operand_writes(&mut updated, dst);
            updated.push(RegRef::Gp(Reg::AX));
            if !return_old {
                updated.push(RegRef::Gp(Reg::R10));
            }
            reg_effects(used, updated)
        }
        // Terminators and others: no register effects for liveness
        AsmInstr::Ret
        | AsmInstr::TailCall(..)
        | AsmInstr::Unreachable
        | AsmInstr::Jmp(_)
        | AsmInstr::NonlocalJmp(_)
        | AsmInstr::JmpCC(_, _)
        | AsmInstr::SourceLine(_)
        | AsmInstr::Label(_)
        | AsmInstr::AllocateStack(_)
        | AsmInstr::DeallocateStack(_)
        | AsmInstr::AArch64SaveLink { .. }
        | AsmInstr::AArch64RestoreLink(..)
        | AsmInstr::AArch64AllocateLargeStack(..)
        | AsmInstr::AArch64DeallocateLargeStack(..)
        | AsmInstr::AArch64StoreLargeLocalBase { .. }
        | AsmInstr::AtomicFence
        | AsmInstr::Fld(_, _)
        | AsmInstr::Fstp(_, _)
        | AsmInstr::Fisttp(_, _)
        | AsmInstr::Fxch
        | AsmInstr::FstpQ
        | AsmInstr::FldQ(_)
        | AsmInstr::X87Push(_, _)
        | AsmInstr::X87Pop(_, _) => reg_effects(vec![], vec![]),
    }
}

/// Visits every operand that allocation may replace with a hard register.
///
/// This is the only list of rewritable operands, so an instruction whose
/// registers are reported by [`reg_effects_of`] must also be covered here.
pub(crate) fn for_each_operand_mut(instr: &mut AsmInstr, mut f: impl FnMut(&mut AsmOperand)) {
    match instr {
        AsmInstr::Vector(vector) => {
            for (_, arg) in &mut vector.args {
                f(arg);
            }
            f(&mut vector.dst.1);
        }
        AsmInstr::Mov(_, src, dst) | AsmInstr::Cmp(_, src, dst) => {
            f(src);
            f(dst);
        }
        AsmInstr::Movsx(_, _, src, dst) | AsmInstr::MovZeroExtend(_, _, src, dst) => {
            f(src);
            f(dst);
        }
        AsmInstr::Binary(_, _, src, dst)
        | AsmInstr::And(_, src, dst)
        | AsmInstr::Or(_, src, dst)
        | AsmInstr::Xor(_, src, dst)
        | AsmInstr::Shl(_, src, dst)
        | AsmInstr::Shr(_, src, dst)
        | AsmInstr::Sar(_, src, dst)
        | AsmInstr::Ror(_, src, dst)
        | AsmInstr::Rol(_, src, dst)
        | AsmInstr::Test(_, src, dst) => {
            f(src);
            f(dst);
        }
        AsmInstr::Unary(_, _, op) => {
            f(op);
        }
        AsmInstr::MulFull(_, op) | AsmInstr::Idiv(_, op) | AsmInstr::Div(_, op) => {
            f(op);
        }
        AsmInstr::SetCC(_, op) => {
            f(op);
        }
        AsmInstr::Push(op) => {
            f(op);
        }
        AsmInstr::JmpIndirect(target) => {
            f(target);
        }
        AsmInstr::Cvtsi2sd(_, src, dst)
        | AsmInstr::Cvtsi2ss(_, src, dst)
        | AsmInstr::Cvttsd2si(_, src, dst)
        | AsmInstr::Cvttss2si(_, src, dst) => {
            f(src);
            f(dst);
        }
        AsmInstr::Cvtss2sd(src, dst) | AsmInstr::Cvtsd2ss(src, dst) => {
            f(src);
            f(dst);
        }
        AsmInstr::X87Load(t, src) if *t != AsmType::LongDouble => {
            f(src);
        }
        AsmInstr::X87StoreInt(_, dst) => {
            f(dst);
        }
        AsmInstr::Lea(src, dst) => {
            f(src);
            f(dst);
        }
        AsmInstr::LoadLabelAddress(_, dst) => {
            f(dst);
        }
        AsmInstr::LoadIndirect(_, _, dst) => {
            f(dst);
        }
        AsmInstr::StoreIndirect(_, src, _) => {
            f(src);
        }
        AsmInstr::AArch64AddPtr(ptr, index, _, dst) => {
            f(ptr);
            f(index);
            f(dst);
        }
        AsmInstr::AArch64Extr(high, low, _, dst) => {
            f(high);
            f(low);
            f(dst);
        }
        AsmInstr::AArch64Umulh(left, right, dst) => {
            f(left);
            f(right);
            f(dst);
        }
        AsmInstr::AArch64LoadAdjusted(_, src, _, _) => {
            f(src);
        }
        AsmInstr::AArch64StoreOutgoingArg(_, src, _, _) => {
            f(src);
        }
        AsmInstr::AArch64Rem(_, _, left, right, dst) => {
            f(left);
            f(right);
            f(dst);
        }
        AsmInstr::AArch64UIntToDouble(_, src, dst)
        | AsmInstr::AArch64UIntToFloat(_, src, dst)
        | AsmInstr::AArch64DoubleToUInt(_, src, dst)
        | AsmInstr::AArch64FloatToUInt(_, src, dst) => {
            f(src);
            f(dst);
        }
        AsmInstr::AArch64FloatToDouble(src, dst) | AsmInstr::AArch64DoubleToFloat(src, dst) => {
            f(src);
            f(dst);
        }
        AsmInstr::CopyToStackArg { src_ptr, .. } => {
            f(src_ptr);
        }
        AsmInstr::CopyFromStackArg { dst, .. } => f(dst),
        AsmInstr::BuiltinSetjmp { buf, dst, .. } => {
            f(buf);
            f(dst);
        }
        AsmInstr::BuiltinLongjmp { buf, value } => {
            f(buf);
            f(value);
        }
        AsmInstr::AtomicRmw(_, _, _, dst)
        | AsmInstr::AtomicExchange(_, dst)
        | AsmInstr::AtomicCompareExchange(_, dst)
        | AsmInstr::AtomicCompareSwap(_, _, dst) => {
            f(dst);
        }
        _ => {}
    }
}
