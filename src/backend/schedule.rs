//! Local scheduling after physical register allocation. No live range can
//! demand another register or spill. Only move independent integer work
//! into a predicted load-use or multiply-use stall in a straight-line run.
//! Keep all memory reads in order. Stores, flags consumers, inline assembly,
//! debug positions, and operations with implicit scratch registers end a run.
use crate::types::{
    Arch, AsmBinaryOp as Bin, AsmInstr as I, AsmOperand as O, AsmProgram, AsmTopLevel,
    AsmType as Ty, Reg,
};

const WINDOW: usize = 16;

struct Op {
    start: usize,
    len: usize,
    reads: [Option<Reg>; 2],
    write: Reg,
    load: bool,
    flags: bool,
    latency: u16,
}

impl Op {
    fn conflicts(&self, earlier: &Self) -> bool {
        (self.flags && earlier.flags)
            || (self.load && earlier.load)
            || self.write == earlier.write
            || self.reads.contains(&Some(earlier.write))
            || earlier.reads.contains(&Some(self.write))
    }
}

fn describe(code: &[I], start: usize, arch: Arch) -> Option<Op> {
    use Bin::{Add, And, Imul, Mul, Or, Sub, Xor};
    use Ty::{Longword, Quadword};
    let arm = arch == Arch::AArch64;
    let mut load = false;
    let mut flags = false;
    let mut latency = 1;
    let mut len = 1;
    // An address in the scratch register belongs to the access after it. The
    // emitter folds the two, and nothing else may use the scratch in between.
    if arm {
        let address = match &code[start] {
            I::Mov(Quadword, O::Reg(base), O::Reg(Reg::R11)) => Some((*base, None)),
            I::AArch64AddPtr(O::Reg(base), O::Imm(_), _, O::Reg(Reg::R11)) => Some((*base, None)),
            I::AArch64AddPtr(O::Reg(base), O::Reg(index), _, O::Reg(Reg::R11)) => {
                Some((*base, Some(*index)))
            }
            _ => None,
        };
        if let Some((base, index)) = address {
            let write = match code.get(start + 1)? {
                I::LoadIndirect(Ty::Byte | Ty::Word | Longword | Quadword, Reg::R11, O::Reg(d))
                | I::Movsx(_, _, O::Indirect(Reg::R11, 0), O::Reg(d)) => *d,
                _ => return None,
            };
            return Some(Op {
                start,
                len: 2,
                reads: [Some(base), index],
                write,
                load: true,
                flags: false,
                latency: 3,
            });
        }
    }
    let (write, first, second) = match &code[start] {
        I::Mov(ty @ (Longword | Quadword), O::Reg(src), O::Reg(dst)) if src != dst => {
            // Preserve the emitter's three-address fusion as one scheduling unit.
            if let Some(I::Binary(
                t,
                op @ (Add | Sub | And | Or | Xor | Mul),
                O::Reg(rhs),
                O::Reg(d),
            )) = code.get(start + 1)
            {
                if arm && ty == t && dst == d && rhs != dst {
                    len = 2;
                    if matches!(op, Mul) {
                        latency = 3;
                    }
                    (*dst, Some(*src), Some(*rhs))
                } else {
                    (*dst, Some(*src), None)
                }
            } else {
                (*dst, Some(*src), None)
            }
        }
        I::Mov(Longword | Quadword, O::Imm(1..=65535), O::Reg(dst)) => (*dst, None, None),
        I::Mov(ty @ (Longword | Quadword), O::Stack(k), O::Reg(dst)) => {
            let width = if *ty == Quadword { 8 } else { 4 };
            if arm
                && (matches!(dst, Reg::ArmSaved(_)) || *k < 0 || k % width != 0 || k / width > 4095)
            {
                return None;
            }
            load = true;
            (*dst, None, None)
        }
        I::Mov(Longword | Quadword, O::Indirect(base, _), O::Reg(dst)) if !arm => {
            load = true;
            (*dst, Some(*base), None)
        }
        I::LoadIndirect(Longword | Quadword, base, O::Reg(dst)) if arm => {
            load = true;
            (*dst, Some(*base), None)
        }
        I::Binary(
            Longword | Quadword,
            op @ (Add | Sub | And | Or | Xor | Mul | Imul),
            O::Reg(src),
            O::Reg(dst),
        ) => {
            flags = !arm;
            if matches!(op, Mul | Imul) {
                latency = 3;
            }
            (*dst, Some(*src), Some(*dst))
        }
        I::Binary(Longword | Quadword, Add | Sub, O::Imm(1..=4095), O::Reg(dst)) => {
            flags = !arm;
            (*dst, Some(*dst), None)
        }
        _ => return None,
    };
    if matches!(write, Reg::BP | Reg::SP) {
        return None;
    }
    if load {
        latency = if arm { 3 } else { 4 };
    }
    Some(Op {
        start,
        len,
        reads: [first, second],
        write,
        load,
        flags,
        latency,
    })
}

// The single-issue model is a local tie breaker, not a cycle prediction for
// a particular CPU. Retain source order unless completion strictly improves.
fn order(ops: &[Op], reorder: bool) -> (u16, [usize; WINDOW]) {
    let mut issued = [false; WINDOW];
    let mut ready = [0; WINDOW];
    let mut order = [0; WINDOW];
    let mut now = 0;
    let mut done = 0;
    for slot in &mut order[..ops.len()] {
        let mut first = None;
        for (i, op) in ops.iter().enumerate() {
            if issued[i] {
                continue;
            }
            if first.is_none() {
                first = Some(i);
                if !reorder || ready[i] <= now {
                    break;
                }
            } else if ready[i] <= now && (0..i).all(|j| issued[j] || !op.conflicts(&ops[j])) {
                first = Some(i);
                break;
            }
        }
        let i = first.expect("unscheduled operation");
        issued[i] = true;
        *slot = i;
        now = now.max(ready[i]);
        let result = now + ops[i].latency;
        done = done.max(result);
        for j in (i + 1)..ops.len() {
            if ops[j].reads.contains(&Some(ops[i].write)) {
                ready[j] = ready[j].max(result);
            }
            if ops[j].write == ops[i].write {
                break;
            }
        }
        now += 1;
    }
    (done, order)
}

fn schedule(code: &mut [I], arch: Arch) {
    let mut ops = Vec::with_capacity(WINDOW);
    let mut start = 0;
    while start < code.len() {
        ops.clear();
        let mut end = start;
        while end < code.len() && ops.len() < WINDOW {
            let Some(op) = describe(code, end, arch) else {
                break;
            };
            end += op.len;
            ops.push(op);
        }
        if ops.len() >= 3 && ops.iter().any(|op| op.latency > 1) {
            let (cost, order) = order(&ops, true);
            if cost < self::order(&ops, false).0 {
                let mut rewritten = Vec::with_capacity(end - start);
                for &i in &order[..ops.len()] {
                    let op = &ops[i];
                    rewritten.extend_from_slice(&code[op.start..op.start + op.len]);
                }
                code[start..end].clone_from_slice(&rewritten);
            }
        }
        start = if ops.len() == WINDOW { end } else { end + 1 };
    }
}

pub(crate) fn run(program: &mut AsmProgram, arch: Arch) {
    for item in &mut program.top_level {
        if let AsmTopLevel::Function(f) = item {
            schedule(&mut f.instructions, arch);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Reg::*;
    use Ty::Longword as Word;
    use O::Reg as R;

    #[test]
    fn independent_work_fills_stalls_without_splitting_fused_pairs() {
        let mut ops = [
            I::Binary(Word, Bin::Mul, R(DI), R(AX)),
            I::Binary(Word, Bin::Add, R(SI), R(AX)),
            I::Mov(Word, R(DX), R(CX)),
            I::Binary(Word, Bin::Mul, R(R8), R(CX)),
            I::Binary(Word, Bin::Add, R(CX), R(AX)),
        ];
        schedule(&mut ops, Arch::AArch64);
        assert!(matches!(
            &ops[..],
            [
                I::Binary(_, Bin::Mul, ..),
                I::Mov(_, O::Reg(DX), O::Reg(CX)),
                I::Binary(_, Bin::Mul, O::Reg(R8), O::Reg(CX)),
                I::Binary(_, Bin::Add, O::Reg(SI), O::Reg(AX)),
                I::Binary(_, Bin::Add, O::Reg(CX), O::Reg(AX))
            ]
        ));
    }

    #[test]
    fn never_move_a_write_above_a_live_input_or_past_a_store() {
        for arch in [Arch::AArch64, Arch::X86_64] {
            let mut ops = [
                I::Mov(Word, O::Stack(0), R(AX)),
                I::Binary(Word, Bin::Add, R(AX), R(DI)),
                I::Mov(Word, R(CX), R(DI)),
                I::Mov(Word, R(DI), O::Stack(4)),
                I::Mov(Word, O::Stack(8), R(SI)),
            ];
            schedule(&mut ops, arch);
            assert!(matches!(ops[1], I::Binary(_, Bin::Add, _, _)));
            assert!(matches!(ops[3], I::Mov(_, _, O::Stack(4))));
        }
    }

    #[test]
    fn loads_keep_order_and_x86_condition_codes_are_preserved() {
        let mut ops = [
            I::Mov(Word, O::Stack(0), R(AX)),
            I::Binary(Word, Bin::Add, R(AX), R(DI)),
            I::Binary(Word, Bin::Sub, R(DX), R(SI)),
            I::Mov(Word, O::Stack(4), R(CX)),
            I::Mov(Word, O::Stack(8), R(R8)),
        ];
        schedule(&mut ops, Arch::X86_64);
        assert!(matches!(ops[0], I::Mov(_, O::Stack(0), _)));
        assert!(matches!(ops[1], I::Mov(_, O::Stack(4), _)));
        assert!(matches!(ops[2], I::Mov(_, O::Stack(8), _)));
        assert!(matches!(ops[3], I::Binary(_, Bin::Add, _, _)));
        assert!(matches!(ops[4], I::Binary(_, Bin::Sub, _, _)));
    }
}
