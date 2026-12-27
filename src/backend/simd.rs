//! Selection for 128-bit vector expressions. The operands are addresses:
//! read both inputs before writing the result so an in-place update is safe.
use crate::types::{Arch, CType, TackyBinaryOp as Op};

fn instruction(arch: Arch, op: &Op, ty: CType, lanes: usize) -> Option<String> {
    let (neon, sse) = match (ty, lanes) {
        (CType::Char | CType::UChar | CType::SChar | CType::UnsignedPlainChar, 16) => ("16b", "b"),
        (CType::Short | CType::UShort, 8) => ("8h", "w"),
        (CType::Int | CType::UInt, 4) => ("4s", "d"),
        (CType::Long | CType::ULong, 2) => ("2d", "q"),
        (CType::Float, 4) => ("4s", "ps"),
        (CType::Double, 2) => ("2d", "pd"),
        _ => return None,
    };
    match arch {
        Arch::I386 | Arch::Code16 | Arch::Riscv64 => None,
        Arch::AArch64 => {
            let (mnemonic, shape) = match op {
                Op::Add if ty.is_floating() => ("fadd", neon),
                Op::Sub if ty.is_floating() => ("fsub", neon),
                Op::Mul if ty.is_floating() => ("fmul", neon),
                Op::Div if ty.is_floating() => ("fdiv", neon),
                Op::Add => ("add", neon),
                Op::Sub => ("sub", neon),
                Op::Mul if lanes != 2 => ("mul", neon),
                Op::BitwiseAnd => ("and", "16b"),
                Op::BitwiseOr => ("orr", "16b"),
                Op::BitwiseXor => ("eor", "16b"),
                _ => return None,
            };
            Some(format!("{mnemonic} v16.{shape}, v16.{shape}, v17.{shape}"))
        }
        Arch::X86_64 => {
            // Baseline SSE2 only. Integer 32-bit multiply needs SSE4.1.
            let mnemonic = match op {
                Op::Add if ty.is_floating() => format!("add{sse}"),
                Op::Sub if ty.is_floating() => format!("sub{sse}"),
                Op::Mul if ty.is_floating() => format!("mul{sse}"),
                Op::Div if ty.is_floating() => format!("div{sse}"),
                Op::Add => format!("padd{sse}"),
                Op::Sub => format!("psub{sse}"),
                Op::Mul if lanes == 8 => "pmullw".into(),
                Op::BitwiseAnd => "pand".into(),
                Op::BitwiseOr => "por".into(),
                Op::BitwiseXor => "pxor".into(),
                _ => return None,
            };
            Some(format!("{mnemonic} %%xmm15, %%xmm14"))
        }
    }
}

pub(crate) fn binary(
    arch: Arch,
    op: &Op,
    ty: CType,
    lanes: usize,
) -> Option<(String, [&'static str; 2])> {
    let insn = instruction(arch, op, ty, lanes)?;
    match arch {
        Arch::AArch64 => Some((
            format!("ldr q16, %1\nldr q17, %2\n{insn}\nstr q16, %0"),
            ["v16", "v17"],
        )),
        Arch::X86_64 => Some((
            format!("movdqu %1, %%xmm14\nmovdqu %2, %%xmm15\n{insn}\nmovdqu %%xmm14, %0"),
            ["xmm14", "xmm15"],
        )),
        _ => None,
    }
}

/// Produce a count of completed elements (%0) before the scalar tail.
/// %1 is the destination, %2 and %3 are sources and %4 is the bound.
/// Both loads precede each store. A forward dependence inside one vector
/// is possible precisely when 0 < dst - src < 16 (unsigned byte distance).
/// An in-place update or dependence on an earlier vector is safe.
pub(crate) fn loop_prefix(
    arch: Arch,
    op: &Op,
    elem: CType,
    index: CType,
) -> Option<(String, Vec<String>)> {
    let width = elem.size();
    let lanes = 16 / width;
    let insn = instruction(arch, op, elem, lanes as usize)?;
    let wide = index.size() == 8;
    let (template, regs): (_, &[&str]) = match arch {
        Arch::AArch64 => {
            let reg = if wide { "x" } else { "w" };
            let less = if index.is_signed() { "lt" } else { "lo" };
            let shift = width.trailing_zeros();
            (
                format!(
                    "mov %x0, xzr
                 cmp %{reg}4, #{lanes}
                 b.{less} 98f
                 sub x16, %x1, %x2
                 sub x16, x16, #1
                 cmp x16, #15
                 b.lo 98f
                 sub x16, %x1, %x3
                 sub x16, x16, #1
                 cmp x16, #15
                 b.lo 98f
                 and {reg}17, %{reg}4, #-{lanes}
                 lsl x17, x17, #{shift}
                 97:
                 ldr q16, [%x2, %x0]
                 ldr q17, [%x3, %x0]
                 {insn}
                 str q16, [%x1, %x0]
                 add %x0, %x0, #16
                 cmp %x0, x17
                 b.lo 97b
                 lsr %x0, %x0, #{shift}
                 98:"
                ),
                &["x16", "x17", "v16", "v17"],
            )
        }
        Arch::X86_64 => {
            let (suffix, reg, limit) = if wide {
                ("q", "q", "%%r11")
            } else {
                ("l", "k", "%%r11d")
            };
            let less = if index.is_signed() { "jl" } else { "jb" };
            (
                format!(
                    "xorl %k0, %k0
                 cmp{suffix} ${lanes}, %{reg}4
                 {less} 98f
                 movq %q1, %%r11
                 subq %q2, %%r11
                 decq %%r11
                 cmpq $15, %%r11
                 jb 98f
                 movq %q1, %%r11
                 subq %q3, %%r11
                 decq %%r11
                 cmpq $15, %%r11
                 jb 98f
                 mov{suffix} %{reg}4, {limit}
                 and{suffix} $-{lanes}, {limit}
                 97:
                 movdqu (%q2,%q0,{width}), %%xmm14
                 movdqu (%q3,%q0,{width}), %%xmm15
                 {insn}
                 movdqu %%xmm14, (%q1,%q0,{width})
                 addq ${lanes}, %q0
                 cmpq %%r11, %q0
                 jb 97b
                 98:"
                ),
                &["r11", "xmm14", "xmm15"],
            )
        }
        _ => return None,
    };
    let clobbers = regs
        .iter()
        .copied()
        .chain(["cc", "memory"])
        .map(String::from)
        .collect();
    Some((template, clobbers))
}
