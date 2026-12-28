//! Finish fixed frames once the allocator knows the preserved registers.
//! Outgoing argument areas are separate SP adjustments and must stay intact.
use crate::backend::regalloc::RegAllocResult;
use crate::types::{AsmInstr as I, AsmOperand as Op, AsmType, Reg};

/// The physical slot is shared by all variables assigned the same storage
/// before register allocation. Keep interior field offsets and alignment even
/// when only one part of a wide integer or an aggregate is used.
#[derive(Debug)]
pub(super) struct Slot {
    pub offset: i32,
    pub size: i32,
    pub align: i32,
}

pub(super) fn compact_locals(body: &mut [I], slots: &[Slot], original: i32) -> i32 {
    use crate::backend::regalloc::for_each_operand_mut;
    // Only ordinary Stack operands denote fixed local storage here. Outgoing
    // areas use offsets relative to the temporary SP in their own instructions.
    let mut refs = std::collections::HashMap::new();
    for instr in body.iter_mut() {
        for_each_operand_mut(instr, |op| {
            if let Op::Stack(offset) = op {
                refs.insert(*offset, 0usize);
            }
        });
    }
    if refs.is_empty() {
        return 0;
    }
    let mut locations = vec![None; slots.len()];
    for (&offset, slot) in &mut refs {
        let Some(index) = slots
            .partition_point(|s| i64::from(s.offset) <= offset)
            .checked_sub(1)
        else {
            return original;
        };
        let layout = &slots[index];
        if offset >= i64::from(layout.offset + layout.size) {
            // No partial remapping when a target-specific operand lies
            // outside our local object layout.
            return original;
        }
        *slot = index;
        locations[index] = Some(0);
    }
    // Repack in original offset order. Removing slots can only move the
    // next aligned address down, so this cannot overflow the initial frame.
    let mut end = 0;
    for (slot, location) in slots.iter().zip(&mut locations) {
        if let Some(new) = location {
            *new = ((end + slot.align - 1) / slot.align) * slot.align;
            end = *new + slot.size;
        }
    }
    let total = (end + 15) & !15;
    if total == original {
        return original;
    }
    for instr in body {
        for_each_operand_mut(instr, |op| {
            if let Op::Stack(offset) = op {
                let index = refs[offset];
                *offset -= i64::from(slots[index].offset - locations[index].unwrap());
            }
        });
    }
    total
}

pub(super) fn finish_frame(
    body: &mut Vec<I>,
    original: i32,
    locals: i32,
    link: bool,
    allocation: RegAllocResult,
) -> Result<(), String> {
    // Keep x30 directly after the last saved GP when the count is odd.
    // AAPCS64 requires the total stack adjustment to be 16-byte aligned.
    let RegAllocResult {
        callee_saved: mut saved,
        mut fp_callee_saved,
    } = allocation;
    fp_callee_saved.sort_unstable_by_key(|reg| *reg as u8);
    saved.sort_unstable_by_key(|reg| match reg {
        Reg::ArmSaved(n) => *n,
        _ => unreachable!("unexpected ARM64 callee-saved register"),
    });
    let count = saved.len() + fp_callee_saved.len();
    let bytes = (count as i32 + i32::from(link)) * 8;
    let frame = locals
        .checked_add((bytes + 15) & !15)
        .ok_or("AArch64 callee-save frame overflow")?;
    if count == 0 && frame == original {
        return Ok(());
    }

    let old = std::mem::take(body);
    let mut code = old.into_iter();
    if !matches!(code.next(), Some(I::AllocateStack(n)) if n == i64::from(original)) {
        return Err("missing fixed AArch64 prologue".into());
    }
    if link
        && !matches!(
            code.next(),
            Some(I::AArch64SaveLink {
                frame_pointer: false,
                ..
            })
        )
    {
        return Err("missing AArch64 link register save".into());
    }
    let offset = |index: usize| locals + index as i32 * 8;
    let slots = || {
        fp_callee_saved
            .iter()
            .map(|r| (AsmType::Double, Op::Xmm(*r)))
            .chain(saved.iter().map(|r| (AsmType::Quadword, Op::Reg(*r))))
            .enumerate()
            .map(|(i, (ty, reg))| (ty, reg, Op::Stack(i64::from(offset(i)))))
    };
    let mut result = Vec::with_capacity(code.len() + 2 * count + 4);
    if frame != 0 {
        result.push(I::AllocateStack(i64::from(frame)));
    }
    for (ty, reg, slot) in slots() {
        result.push(I::Mov(ty, reg, slot));
    }
    if link {
        result.push(I::AArch64SaveLink {
            offset: offset(count),
            frame_pointer: false,
        });
    }
    for instruction in code {
        if matches!(instruction, I::Ret) {
            if !matches!(result.pop(), Some(I::DeallocateStack(n)) if n == i64::from(original)) {
                return Err("missing fixed AArch64 epilogue".into());
            }
            if link && !matches!(result.pop(), Some(I::AArch64RestoreLink(_))) {
                return Err("missing AArch64 link register restore".into());
            }
            for (ty, reg, slot) in slots() {
                result.push(I::Mov(ty, slot, reg));
            }
            if link {
                result.push(I::AArch64RestoreLink(offset(count)));
            }
            if frame != 0 {
                result.push(I::DeallocateStack(i64::from(frame)));
            }
        }
        result.push(instruction);
    }
    *body = result;
    Ok(())
}
